import {
  createBadge,
  createBanner,
  createDetailKV,
  createFilterBar,
  createSkeleton,
  createStateCard,
  isSafeHttpUrl,
} from '@imp/components';
import type {
  ModelsImpApi,
  ObsEndpointInfo,
  ObsFlatRowEntry,
  ObsGroupDim,
  ObsModel,
  ObsModelGroup,
  ObsModelsDataApi,
  ObsModelsExplorerApi,
  ObsModelsUiPrimitives,
  ObsNormalizedSnapshot,
  ObsQuotaBucket,
  ObsQuotaRegime,
  ObsQuotaSample,
  ObsSortDir,
  ObsSortKey,
  ObsStoreState,
  ObsUsageQuotaDeepLinkOpts,
} from './obs_types';

/** Registers the Models & Quota Observatory explorer table and section cards. */
export function initObsExplorer(): void {
  const I = (): ModelsImpApi => window.IMP! as ModelsImpApi;
  const D = (): ObsModelsDataApi =>
    (window as unknown as { __IMP_MODELS_DATA: ObsModelsDataApi }).__IMP_MODELS_DATA;
  const U = (): ObsModelsUiPrimitives =>
    (window as unknown as { __IMP_MODELS_UI: ObsModelsUiPrimitives }).__IMP_MODELS_UI;
  const mkChip = (text: string, extraCls = '', title?: string): HTMLElement => {
    const b = createBadge(text, { variant: 'pill', title });
    b.classList.add('mobs-chip');
    if (extraCls) {
      for (const c of extraCls.split(/\s+/)) {
        if (c) b.classList.add(c);
      }
    }
    return b;
  };

  let searchDebounceTimer: number | null = null;
  const SEARCH_DEBOUNCE_MS = 85;
  const flatChunkCancelByTbody = new WeakMap<HTMLTableSectionElement, () => void>();
  const deferredChunkStarterByTbody = new WeakMap<HTMLTableSectionElement, (target: HTMLTableSectionElement) => void>();

  function cancelFlatChunkRender(tbody?: HTMLTableSectionElement | null): void {
    if (!tbody) return;
    const cancel = flatChunkCancelByTbody.get(tbody);
    if (cancel) {
      flatChunkCancelByTbody.delete(tbody);
      cancel();
    }
  }

  interface ImpFilterOptionItem {
    id: string;
    label: string;
  }

  interface ObsFlatBridge {
    getFlatTableModel: (snap: ObsNormalizedSnapshot) => {
      allEntries: ObsFlatRowEntry[];
      matchedEntries: ObsFlatRowEntry[];
      matchedByKey: Map<string, ObsFlatRowEntry>;
    };
    computeFlatRowKey: (entry: ObsFlatRowEntry) => string;
    countUniqueModels?: (entries: ObsFlatRowEntry[]) => number;
    buildModelFilterFacets?: (snap: ObsNormalizedSnapshot) => ImpFilterFacetDef[];
  }

  const getFlatBridge = (): ObsFlatBridge | undefined =>
    (window as unknown as { __IMP_MODELS_FLAT?: ObsFlatBridge }).__IMP_MODELS_FLAT;

  const rowKeyToModelId = new Map<string, string>();
  const facetsBySnapCache = new WeakMap<ObsNormalizedSnapshot, ImpFilterFacetDef[]>();
  let lastFilterBarSortId = '';
  let lastFilterBarGroupId = '';

  const MODEL_GROUP_OPTIONS: ImpFilterOptionItem[] = [
    { id: 'flat', label: 'None' },
    { id: 'bucket', label: 'Pool' },
    { id: 'slot', label: 'Slot' },
    { id: 'provider', label: 'Provider' },
    { id: 'regime', label: 'Regime' },
  ];

  const GROUP_ALIAS_MAP: Record<string, ObsGroupDim> = {
    none: 'flat',
    flat: 'flat',
    pool: 'bucket',
    bucket: 'bucket',
    slot: 'slot',
    provider: 'provider',
    regime: 'regime',
  };

  const MODEL_SORT_OPTIONS: ImpFilterOptionItem[] = [
    { id: 'status', label: 'Sort: Status' },
    { id: 'name', label: 'Sort: Name' },
    { id: 'usage', label: 'Sort: Mine 24h' },
    { id: 'quota', label: 'Sort: Headroom' },
    { id: 'agents', label: 'Sort: Active Agents' },
  ];

  function countVisibleUniqueModels(visibleRowKeys: string[], totalModels: number): number {
    const ids = new Set<string>();
    for (const rk of visibleRowKeys) {
      const mapped = rowKeyToModelId.get(rk);
      if (mapped) {
        ids.add(mapped);
      } else {
        const atIdx = rk.indexOf('@');
        ids.add(atIdx > 0 ? rk.slice(0, atIdx) : rk);
      }
    }
    return totalModels > 0 ? Math.min(ids.size, totalModels) : ids.size;
  }

  function cancelPendingSearch(): void {
    if (searchDebounceTimer !== null) {
      window.clearTimeout(searchDebounceTimer);
      searchDebounceTimer = null;
    }
  }

  function computeToggleAllState(): { isFlat: boolean; hasExpandTargets: boolean; allExpanded: boolean } {
    const { uiState } = D();
    const isFlat = uiState.groupBy.length === 1 && uiState.groupBy[0] === 'flat';
    const hasExpandTargets = isFlat ? uiState.visibleRowKeys.length > 0 : uiState.visibleBucketKeys.length > 0;
    const allExpanded = isFlat
      ? (uiState.visibleRowKeys.length > 0 && uiState.visibleRowKeys.every((k) => uiState.rowOpen.has(k)))
      : (uiState.visibleBucketKeys.length > 0 && uiState.visibleBucketKeys.every((k) => Boolean(uiState.bucketOpen.get(k))));
    return { isFlat, hasExpandTargets, allExpanded };
  }

  function buildToggleAllToolbarBtn(): HTMLElement | null {
    const { setManyBucketsOpen, setManyRowsOpen, rerenderCurrent } = D();
    const { mkBtn } = U();
    const { hasExpandTargets, allExpanded } = computeToggleAllState();
    if (!hasExpandTargets) return null;
    const btn = mkBtn(
      allExpanded ? 'Collapse All' : 'Expand All',
      () => {
        const { uiState } = D();
        const cur = computeToggleAllState();
        if (!cur.hasExpandTargets) return;
        cancelPendingSearch();
        if (cur.isFlat) {
          setManyRowsOpen(uiState.visibleRowKeys, !cur.allExpanded);
        } else {
          setManyBucketsOpen(uiState.visibleBucketKeys, !cur.allExpanded, { persist: true });
          if (cur.allExpanded) setManyRowsOpen(uiState.visibleRowKeys, false);
        }
        rerenderCurrent();
      },
      'mobs-btn mobs-btn-xs',
    );
    btn.setAttribute('data-mobs-toggle-all', '1');
    return btn;
  }

  function buildModelFilterChips(): ImpFilterOptionItem[] {
    const starredCount = D().uiState.starredModels.size;
    return [
      { id: 'starred', label: starredCount > 0 ? `Starred (${starredCount})` : 'Starred' },
      { id: 'in_use', label: 'In Use' },
      { id: 'in_config', label: 'Configured' },
      { id: 'low_headroom', label: 'Low Headroom' },
    ];
  }

  function buildModelFilterBarConfig(snap: ObsNormalizedSnapshot): ImpFilterBarConfig {
    const { uiState, syncModelsUrlParams, resetModelFilters, toggleSortKey, normalizeSnapshot, rerenderCurrent } = D();
    let facets = facetsBySnapCache.get(snap);
    if (!facets) {
      facets = getFlatBridge()?.buildModelFilterFacets?.(snap) || [];
      facetsBySnapCache.set(snap, facets);
    }
    const curGroup = uiState.groupBy.length === 1 && MODEL_GROUP_OPTIONS.some((g) => g.id === uiState.groupBy[0])
      ? uiState.groupBy[0]
      : 'flat';
    const curSort = uiState.sortBy[0]?.key && MODEL_SORT_OPTIONS.some((s) => s.id === uiState.sortBy[0].key)
      ? uiState.sortBy[0].key
      : 'status';
    lastFilterBarSortId = curSort;
    lastFilterBarGroupId = curGroup;
    const visModels = countVisibleUniqueModels(uiState.visibleRowKeys, uiState.totalModels);

    return {
      query: uiState.query,
      placeholder: 'Filter: (provider:alpha OR slot:slot1) -status:low',
      facets,
      chips: buildModelFilterChips(),
      selectedChips: [...uiState.selectedChips],
      groupOptions: MODEL_GROUP_OPTIONS,
      groupId: curGroup,
      sortOptions: MODEL_SORT_OPTIONS,
      sortId: curSort,
      resultCount: visModels,
      enableOperators: true,
      enableAutocomplete: true,
      onChange: (fs) => {
        const prevKey = uiState.sortBy[0]?.key || 'status';
        const prevDir = uiState.sortBy[0]?.dir || 'desc';
        const prevGroup = uiState.groupBy[0] || 'flat';
        const queryChanged = fs.query !== uiState.query;
        const chipsChanged =
          fs.selectedChips.length !== uiState.selectedChips.length ||
          fs.selectedChips.some((c, i) => c !== uiState.selectedChips[i]);
        const sortDropdownChanged = Boolean(fs.sortId && fs.sortId !== lastFilterBarSortId);
        const groupDropdownChanged = Boolean(fs.groupId && fs.groupId !== lastFilterBarGroupId);
        lastFilterBarSortId = fs.sortId || lastFilterBarSortId;
        lastFilterBarGroupId = fs.groupId || lastFilterBarGroupId;

        let appliedDirectiveSort = false;
        let nextGroup = groupDropdownChanged ? ((fs.groupId || 'flat') as ObsGroupDim) : prevGroup;
        if (queryChanged) {
          const parsedGroupMatch = fs.query.match(/(?:^|\s)(?:by|group|groupby):([a-z_]+)(?=\s|$)/i);
          if (parsedGroupMatch) {
            const mapped = GROUP_ALIAS_MAP[parsedGroupMatch[1].toLowerCase()];
            if (mapped) nextGroup = mapped;
          } else if (fs.groupId && GROUP_ALIAS_MAP[fs.groupId.toLowerCase()] && groupDropdownChanged) {
            nextGroup = GROUP_ALIAS_MAP[fs.groupId.toLowerCase()];
          }
          const parsedSortMatch = fs.query.match(/(?:^|\s)sort:([a-z_]+)(?::(asc|desc))?(?=\s|$)/i);
          if (parsedSortMatch) {
            const sk = parsedSortMatch[1].toLowerCase() as ObsSortKey;
            const sd = parsedSortMatch[2]?.toLowerCase() as ObsSortDir | undefined;
            const meta = D().SORT_KEY_META.find((m) => m.key === sk);
            if (meta) {
              const sameKey = uiState.sortBy[0]?.key === sk;
              const nextDir = sd || (sameKey ? uiState.sortBy[0].dir : meta.defaultDir);
              uiState.sortBy = [
                { key: sk, dir: nextDir },
                ...uiState.sortBy.filter((s) => s.key !== sk),
              ];
              appliedDirectiveSort = true;
            }
          }
        }

        const groupChanged = nextGroup !== prevGroup || uiState.groupBy.length !== 1;
        const nextSort = fs.sortId as ObsSortKey | undefined;
        if (!appliedDirectiveSort && sortDropdownChanged && nextSort && nextSort !== prevKey) {
          toggleSortKey(nextSort, true);
        }
        const sortChanged = uiState.sortBy[0]?.key !== prevKey || uiState.sortBy[0]?.dir !== prevDir;

        uiState.query = fs.query;
        uiState.selectedChips = [...fs.selectedChips];
        if (groupChanged) uiState.groupBy = [nextGroup];
        syncModelsUrlParams();

        const runApply = () => {
          const liveSnap = normalizeSnapshot(uiState.cachedRaw || (I().state() as unknown as ObsStoreState));
          if (!groupChanged && !sortChanged && applyFlatFilterInPlace(liveSnap)) {
            return;
          }
          rerenderCurrent();
        };

        if (queryChanged && !chipsChanged && !groupChanged && !sortChanged && fs.query.trim()) {
          cancelPendingSearch();
          searchDebounceTimer = window.setTimeout(() => {
            searchDebounceTimer = null;
            runApply();
          }, SEARCH_DEBOUNCE_MS);
        } else {
          cancelPendingSearch();
          runApply();
        }
      },
      onReset: () => {
        cancelPendingSearch();
        const wasFlat = uiState.groupBy.length === 1 && uiState.groupBy[0] === 'flat';
        const prevKey = uiState.sortBy[0]?.key;
        const prevDir = uiState.sortBy[0]?.dir;
        resetModelFilters();
        const stillFlat = uiState.groupBy.length === 1 && uiState.groupBy[0] === 'flat';
        const sortSame = uiState.sortBy[0]?.key === prevKey && uiState.sortBy[0]?.dir === prevDir;
        if (wasFlat && stillFlat && sortSame) {
          const liveSnap = D().normalizeSnapshot(uiState.cachedRaw || (I().state() as unknown as ObsStoreState));
          if (applyFlatFilterInPlace(liveSnap)) return;
        }
        rerenderCurrent();
      },
    };
  }

  function activeMobileFilterCount(): number {
    const { uiState } = D();
    let n = uiState.selectedChips.length;
    if (uiState.groupBy.length !== 1 || uiState.groupBy[0] !== 'flat') n += 1;
    if (uiState.sortBy.length > 0 && uiState.sortBy[0]?.key !== 'status') n += 1;
    return n;
  }

  function syncMobileFiltersToggleBtn(btn: HTMLElement): void {
    const { uiState } = D();
    const count = activeMobileFilterCount();
    const open = uiState.mobileFiltersOpen;
    const nextLabel = open
      ? (count > 0 ? `Filters (${count}) ▴` : 'Filters ▴')
      : (count > 0 ? `Filters (${count}) ▾` : 'Filters ▾');
    if (btn.textContent !== nextLabel) btn.textContent = nextLabel;
    btn.classList.toggle('active', count > 0 || open);
    const nextExpanded = open ? 'true' : 'false';
    if (btn.getAttribute('aria-expanded') !== nextExpanded) {
      btn.setAttribute('aria-expanded', nextExpanded);
    }
  }

  function buildMobileFiltersToggleBtn(): HTMLButtonElement {
    const { uiState } = D();
    const btn = I().el(
      'button',
      {
        type: 'button',
        class: 'mobs-btn mobs-mobile-filters-btn',
        'data-mobs-filters-toggle': '1',
      },
    ) as HTMLButtonElement;
    syncMobileFiltersToggleBtn(btn);
    btn.onclick = () => {
      uiState.mobileFiltersOpen = !uiState.mobileFiltersOpen;
      syncMobileFiltersToggleBtn(btn);
      const card = btn.closest<HTMLElement>('.mobs-toolbar-card');
      if (card) card.dataset.mobileFiltersOpen = uiState.mobileFiltersOpen ? '1' : '0';
    };
    return btn;
  }

  function buildToolbar(snap: ObsNormalizedSnapshot): HTMLElement {
    const { uiState } = D();
    uiState.totalModels = snap.models.length;
    const wrap = I().el('div', {
      class: 'mobs-toolbar-card',
      'data-rkey': 'toolbar',
      'data-mobile-filters-open': uiState.mobileFiltersOpen ? '1' : '0',
    });
    const row = I().el('div', { class: 'mobs-filter-shell' });
    const fbCfg = buildModelFilterBarConfig(snap);
    const fb = createFilterBar(fbCfg);
    fb.setAttribute('data-mobs-filter-bar', '1');
    fb.dataset.mobsFbSig = filterBarConfigSig(fbCfg);
    row.appendChild(fb);
    row.appendChild(buildMobileFiltersToggleBtn());
    const toggleAllBtn = buildToggleAllToolbarBtn();
    if (toggleAllBtn) row.appendChild(toggleAllBtn);
    const outCue = buildOutOfFilterCue(snap);
    wrap.append(row, ...(outCue ? [outCue] : []));
    return wrap;
  }

  function buildOutOfFilterCue(snap: ObsNormalizedSnapshot): HTMLElement | null {
    const { uiState, resolveSelectedModelId, resetModelFilters, rerenderCurrent } = D();
    const selId = resolveSelectedModelId(snap);
    if (!selId) return null;
    if (!snap.models.some((m) => m.id === selId)) return null;
    const isVisible = uiState.visibleRowKeys.some((rk) => rowKeyToModelId.get(rk) === selId || rk === selId || rk.startsWith(`${selId}@`));
    if (isVisible) return null;
    const resetFn = () => {
      cancelPendingSearch();
      resetModelFilters();
      rerenderCurrent();
    };
    const banner = createBanner({
      tone: 'warn',
      message: `Selected model "${selId}" is outside current filter`,
      actionLabel: 'Reset filters',
      onAction: resetFn,
    });
    banner.classList.add('mobs-out-of-filter');
    banner.setAttribute('data-mobs-out-of-filter', '1');
    return banner;
  }

  function baseProviderName(raw: string): string {
    const t = raw.trim();
    const colon = t.indexOf(':');
    return colon > 0 ? t.slice(0, colon) : t;
  }

  function endpointsForSurface(m: ObsModel, surfaceFilter?: string): ObsEndpointInfo[] {
    if (!m.endpoints.length) return [];
    if (!surfaceFilter) return m.endpoints;
    const sf = surfaceFilter.trim().toLowerCase();
    const colon = sf.indexOf(':');
    const sfProv = colon > 0 ? sf.slice(0, colon) : '';
    const sfLane = colon > 0 ? sf.slice(colon + 1) : '';
    const sfParts = sfLane ? sfLane.split('+').map((s) => s.trim()).filter(Boolean) : [];
    const matched = m.endpoints.filter((ep) => {
      const es = ep.surface.trim().toLowerCase();
      if (!es) return false;
      if (sfLane) {
        return (
          es === sf ||
          es === sfLane ||
          sfParts.includes(es) ||
          sfParts.some((p) => es === `${sfProv}:${p}`)
        );
      }
      return es === sf || sf.startsWith(`${es}:`) || es.startsWith(`${sf}:`);
    });
    return matched.length ? matched : m.endpoints;
  }

  function copyTextToClipboard(text: string, btn: HTMLButtonElement): void {
    const done = () => {
      btn.textContent = 'Copied';
      window.setTimeout(() => { btn.textContent = 'Copy'; }, 1400);
    };
    if (navigator.clipboard && typeof navigator.clipboard.writeText === 'function') {
      navigator.clipboard.writeText(text).then(done, () => {
        btn.textContent = 'Copy';
      });
    } else {
      done();
    }
  }

  function buildEndpointBlock(ep: ObsEndpointInfo): HTMLElement {
    const item = I().el('div', { class: 'mobs-ep-item' });
    const hdr = I().el('div', { class: 'mobs-chip-row' });
    if (ep.surface) hdr.appendChild(mkChip(ep.surface));
    if (ep.transport) hdr.appendChild(mkChip(ep.transport));
    if (ep.targetId) hdr.appendChild(mkChip(ep.targetId));
    if (ep.backingModel) hdr.appendChild(mkChip(ep.backingModel));
    if (ep.project) hdr.appendChild(mkChip(ep.project));
    if (ep.status) {
      const cls = ep.status === 'resolved' ? 'is-live' : ep.status === 'unverified' ? 'is-bad' : 'is-warn';
      hdr.appendChild(U().mkStatus(ep.status, `mobs-status ${cls}`));
    }
    if (hdr.childElementCount > 0) item.appendChild(hdr);
    if (ep.url) {
      const urlRow = I().el('div', { class: 'mobs-ep-url-row' }, I().el('code', { class: 'mobs-ep-url' }, ep.url));
      const copyWrap = U().mkBtn('Copy', (evt?: MouseEvent) => {
        evt?.stopPropagation();
        const inner = (copyWrap.querySelector('button') || copyWrap) as HTMLButtonElement;
        copyTextToClipboard(ep.url, inner);
      }, 'mobs-btn mobs-btn-xs');
      const innerBtn = copyWrap.querySelector('button') || copyWrap;
      innerBtn.setAttribute('data-mobs-copy-url', ep.url);
      urlRow.appendChild(copyWrap);
      item.appendChild(urlRow);
    }
    if (ep.servingPath) {
      item.appendChild(I().el('div', { class: 'mobs-muted mobs-mono' }, `Serving: ${ep.servingPath}`));
    }
    if (ep.configPath) {
      const loc = ep.configLine != null ? `${ep.configPath}:${ep.configLine}` : ep.configPath;
      const cfgLine = I().el('div', { class: 'mobs-muted' }, 'Config: ');
      if (ep.configUrl && isSafeHttpUrl(ep.configUrl)) {
        cfgLine.appendChild(I().el('a', {
          class: 'mobs-ep-link',
          href: ep.configUrl,
          target: '_blank',
          rel: 'noopener noreferrer',
        }, loc));
      } else {
        cfgLine.appendChild(I().el('code', { class: 'mobs-mono' }, loc));
      }
      item.appendChild(cfgLine);
    }
    if (ep.detail) item.appendChild(I().el('div', { class: 'mobs-muted' }, ep.detail));
    return item;
  }

  function buildStatusDetails(m: ObsModel, statusKey: string, surfaceFilter?: string): HTMLElement {
    const { uiState } = D();
    const eps = endpointsForSurface(m, surfaceFilter);
    const det = document.createElement('details');
    det.className = 'mobs-status-details';
    det.setAttribute('data-rkey', `status:${statusKey}`);
    det.open = uiState.statusDetailOpen.has(statusKey);
    det.ontoggle = () => {
      if (det.open) uiState.statusDetailOpen.add(statusKey);
      else uiState.statusDetailOpen.delete(statusKey);
    };
    det.appendChild(I().el('summary', {}, eps.length > 0 ? `Status & Endpoints (${eps.length})` : 'Status Detail'));
    const box = I().el('div', { class: 'mobs-status-box' });
    if (m.probeDetail) box.appendChild(I().el('div', {}, `Detail: ${m.probeDetail}`));
    if (m.lastError) box.appendChild(I().el('div', { class: 'mobs-bad' }, `Error: ${m.lastError}`));
    for (const ep of eps) box.appendChild(buildEndpointBlock(ep));
    det.appendChild(box);
    return det;
  }

  function formatQuotaHeadline(b: ObsQuotaBucket | undefined, effNoLimit: boolean): string {
    if (effNoLimit || !b || b.capacity == null) return '';
    const { fmtCompact } = D();
    const unit = b.capacityUnit || 'units';
    if (b.usedUnitsEst != null) {
      return `${fmtCompact(b.usedUnitsEst)} / ${fmtCompact(b.capacity)} ${unit}${b.window ? ` · ${b.window}` : ''}`;
    }
    return `cap ${fmtCompact(b.capacity)} ${unit}${b.window ? ` · ${b.window}` : ''}`;
  }

  function dedupeCostParts(effM: ObsModel): string[] {
    const out: string[] = [];
    const seen = new Set<string>();
    const rawList = effM.costSummary.trim()
      ? [effM.costSummary, effM.weightsText]
      : [effM.costShorthand, effM.weightsText];
    for (const raw of rawList) {
      const s = raw.trim();
      if (!s || /^no[_\s-]*limit$/i.test(s)) continue;
      const norm = s.toLowerCase().replace(/\s+/g, '');
      if (seen.has(norm)) continue;
      seen.add(norm);
      out.push(s);
    }
    return out;
  }

  function formatModelLimits(effM: ObsModel): string {
    if (!effM.maxTokens) return '';
    const { fmtCompact } = D();
    return effM.maxOutputTokens
      ? `Context: ${fmtCompact(effM.maxTokens)} ctx / ${fmtCompact(effM.maxOutputTokens)} max out`
      : `Context: ${fmtCompact(effM.maxTokens)} ctx`;
  }

  function isSheddablePool(m: ObsModel, b?: ObsQuotaBucket): boolean {
    return Boolean(m.sheddable || b?.sheddable || (b?.sharingScope || '').toLowerCase().includes('shared'));
  }

  function appendQuotaHeadroom(
    target: HTMLElement,
    pct: number | null,
    noLimit: boolean,
    fillColor: string,
    emptyText: string,
    headline?: string,
    unavailable = false,
    sheddable = false,
  ): void {
    const { fmtPct } = D();
    const { mkStatus } = U();
    if (headline && !noLimit) {
      target.appendChild(I().el('span', { class: 'mobs-quota-headline imp-num' }, headline));
    }
    if (noLimit) {
      const label = unavailable
        ? 'Unmetered (bucket)'
        : sheddable
          ? 'Unmetered · Sheddable'
          : 'Unmetered';
      const title = unavailable
        ? 'Unmetered (model currently unavailable)'
        : sheddable
          ? 'Unmetered per-user quota; shared/sheddable backend capacity can still 429'
          : 'Unmetered per-user quota; subject to backend limits';
      target.appendChild(
        mkStatus(
          label,
          unavailable ? 'mobs-status' : 'mobs-status is-live',
          title,
        ),
      );
    } else if (pct != null) {
      const barScale = Math.max(0.02, Math.min(1, pct / 100));
      const label = unavailable ? `Unavailable · bucket ${fmtPct(pct, 1)} left` : `${fmtPct(pct, 1)} left`;
      target.appendChild(
        I().el(
          'span',
          {
            class: unavailable ? 'mobs-muted imp-num' : 'mobs-quota-pct imp-num',
            ...(unavailable ? {} : { style: `color:${fillColor}` }),
          },
          label,
        ),
      );
      target.appendChild(
        I().el(
          'span',
          { class: 'mobs-mini-bar' },
          I().el('span', {
            class: `mobs-bar-fill${unavailable ? ' is-muted' : ''}`,
            style: `transform: scaleX(${barScale.toFixed(3)}); background: ${unavailable ? 'var(--muted)' : fillColor}`,
          }),
        ),
      );
    } else {
      target.appendChild(I().el('span', { class: 'mobs-muted' }, unavailable ? 'Unavailable' : emptyText));
    }
  }

  function expandModelFromExplorer(modelId: string, model?: ObsModel): void {
    D().expandAndScrollModel(modelId);
    window.dispatchEvent(new CustomEvent('imp:inspect-model', { detail: { modelId, model } }));
  }

  function buildModelSummaryCell(
    effM: ObsModel,
    bMatch: ObsQuotaBucket | undefined,
    isMultiLane: boolean,
  ): HTMLTableCellElement {
    const { effectiveProvider } = D();
    const td = document.createElement('td');
    td.className = 'mobs-td-model';
    const nameBtn = I().el(
      'button',
      {
        type: 'button',
        class: 'mobs-model-name-btn mobs-mono mobs-model-id',
        'data-mobs-open-detail': effM.id,
        title: `Expand ${effM.id} details`,
      },
      effM.id,
    );
    nameBtn.onclick = (evt) => {
      evt.stopPropagation();
      expandModelFromExplorer(effM.id, effM);
    };
    const line = I().el(
      'div',
      { class: 'mobs-model-summary-line' },
      nameBtn,
    );
    const effProv = effectiveProvider(effM, bMatch);
    const surfLabel = isMultiLane
      ? baseProviderName(effProv).toLowerCase()
      : effM.surface
        ? (effM.surface === effProv || effM.surface.startsWith(`${effProv}:`) || effM.surface.startsWith(`${effM.provider}:`)
          ? effM.surface
          : effM.surface === effM.provider
            ? effM.provider
            : `${effProv}:${effM.surface}`)
        : effProv;
    if (surfLabel) line.appendChild(I().el('span', { class: 'mobs-chip mobs-prov-chip', title: surfLabel }, surfLabel));
    if (effM.blocked) line.appendChild(U().mkStatus('blocked', 'mobs-status is-bad'));
    td.appendChild(line);
    return td;
  }

  function isUnavailableModel(effM: ObsModel): boolean {
    return !effM.available || effM.blocked || D().isUnavailableStatus(effM.status);
  }

  function formatLaneSummaryChip(
    m: ObsModel,
    b: ObsQuotaBucket | undefined,
    nowMs: number,
  ): { label: string; shortLabel?: string; tone: 'is-live' | 'is-warn' | 'is-bad' | ''; title: string } {
    const { fmtDurationMs, fmtPct, statusTone, describeUnavailableStatus, effectiveDisjoint5xxPct } = D();
    const effNoLimit = b && !b.isFallback ? b.noLimit : m.noLimit;
    const sheddable = isSheddablePool(m, b);
    const pct = effNoLimit ? 100 : (b?.remainingPct ?? m.quotaPct);
    const stLow = m.status.toLowerCase();
    const err5xx = effectiveDisjoint5xxPct(m);
    const isExhausted = stLow === 'exhausted' || stLow === '429_exhausted' || stLow === '429';
    const unavailable = !isExhausted && isUnavailableModel(m);
    const guardrailSharePct = m.guardrailBounds
      ? Math.round((m.guardrailBounds.bounds?.maxQpsShare ?? 0.25) * 100)
      : null;
    const pctStr = guardrailSharePct != null
      ? `${guardrailSharePct}% share cap`
      : effNoLimit
        ? 'Unmetered'
        : pct != null
          ? (Math.abs(pct - Math.round(pct)) < 0.05 ? `${Math.round(pct)}% left` : `${fmtPct(pct, 1)} left`)
          : '';

    if (unavailable) {
      return describeUnavailableStatus(m);
    }

    if (err5xx >= 1.0) {
      const errLabel = `${Math.round(err5xx)}% 5xx`;
      const prefix = stLow === 'live' || stLow === 'healthy' || stLow === 'ok'
        ? (err5xx >= 50 ? 'Outage' : 'Degraded')
        : (m.status || 'Error');
      return {
        label: `${prefix} · ${errLabel}`,
        tone: 'is-bad',
        title: `Disjoint 5xx error rate (1h): ${err5xx.toFixed(2)}%${m.lastError ? ` · ${m.lastError}` : ''}`,
      };
    }

    if (stLow === '429_exhausted' || stLow === '429' || stLow === 'transient') {
      const cd = m.cooldownUntil != null && m.cooldownUntil > nowMs
        ? `Cooldown ${fmtDurationMs(m.cooldownUntil - nowMs)}`
        : '429';
      return {
        label: pctStr ? `${cd} · ${pctStr}` : cd,
        tone: 'is-warn',
        title: m.lastError || m.probeDetail || `Status: ${m.status}`,
      };
    }

    if (stLow === 'exhausted') {
      return {
        label: pctStr ? `Exhausted · ${pctStr}` : 'Exhausted',
        tone: 'is-bad',
        title: m.lastError || 'Quota exhausted',
      };
    }

    if (stLow === 'low') {
      return {
        label: pctStr ? `Low · ${pctStr}` : 'Low',
        tone: 'is-warn',
        title: b?.displayName ? `${b.displayName} (${pctStr} remaining)` : `Low quota (${pctStr})`,
      };
    }

    if (stLow === 'live' || stLow === 'healthy' || stLow === 'ok') {
      const gbBounds = m.guardrailBounds?.bounds;
      const gbLatest = m.guardrailBounds?.latest;
      const guardrailCapQps = gbBounds && gbLatest && gbLatest.endpointQps > 0
        ? Math.max(gbBounds.maxQps, gbLatest.endpointQps * gbBounds.maxQpsShare)
        : 0;
      const isHeadlessCli =
        m.interactive === false ||
        (m.interactive == null &&
          (m.surface.endsWith('_cli') ||
            m.surface === 'cli_harness' ||
            Boolean(m.runtimeMode && /headless|non-interactive/i.test(m.runtimeMode))));
      if (isHeadlessCli && !pctStr) {
        return {
          label: 'Live · Headless CLI',
          tone: 'is-live',
          title:
            m.runtimeMode ||
            'Headless CLI runner (non-interactive mode); cannot answer interactive prompts and flattens tools as text.',
        };
      }
      return {
        label: pctStr ? `Live · ${pctStr}` : 'Live',
        tone: 'is-live',
        title: guardrailSharePct != null
          ? `Shared guardrail: ${guardrailSharePct}% share cap${guardrailCapQps > 0 ? ` (~${guardrailCapQps.toFixed(2)} QPS)` : ''} (no per-user windowed quota)`
          : effNoLimit
            ? (sheddable
              ? 'NO_LIMIT (unmetered per-user; shared/sheddable backend capacity can still 429)'
              : 'NO_LIMIT (unmetered per-user; subject to backend limits)')
            : b?.displayName
              ? `${b.displayName} (${pctStr || 'unmeasured'})`
              : 'Live',
      };
    }

    return {
      label: pctStr ? `${m.status || 'Unknown'} · ${pctStr}` : (m.status || 'Unknown'),
      tone: statusTone(m.status),
      title: m.probeDetail || m.status || 'Unknown status',
    };
  }

  function shortLaneLabel(m: ObsModel, b: ObsQuotaBucket | undefined): string {
    const prov = baseProviderName(D().effectiveProvider(m, b)).toLowerCase();
    const raw = (b?.surface || m.surface || b?.bucketId || prov || 'default').trim();
    if (prov && raw.toLowerCase().startsWith(`${prov}:`)) return raw.slice(prov.length + 1);
    const colon = raw.indexOf(':');
    return colon > 0 ? raw.slice(colon + 1) : raw;
  }

  function formatCompactLaneQuotaText(summaryLabel: string): string {
    if (summaryLabel.startsWith('Live · ')) return summaryLabel.slice('Live · '.length);
    return summaryLabel;
  }

  function buildSummaryQuotaCell(
    effM: ObsModel,
    bMatch: ObsQuotaBucket | undefined,
    lanes: Array<{ model: ObsModel; bucket: ObsQuotaBucket | undefined }>,
    nowMs: number,
  ): HTMLTableCellElement {
    const { mkStatus } = U();
    const { effectiveProvider } = D();
    const td = document.createElement('td');
    td.className = 'mobs-td-quota';

    if (lanes.length > 1) {
      const wrap = I().el('div', { class: 'mobs-quota-lanes-summary' });
      const laneSummaries: Array<{ label: string; shortLabel?: string }> = [];
      for (const l of lanes) {
        const surf = l.bucket?.surface || effectiveProvider(l.model, l.bucket);
        const laneName = shortLaneLabel(l.model, l.bucket);
        const laneSummary = formatLaneSummaryChip(l.model, l.bucket, nowMs);
        laneSummaries.push(laneSummary);
        const chipVal = formatCompactLaneQuotaText(laneSummary.shortLabel || laneSummary.label);
        const item = I().el('span', {
          class: `mobs-status mobs-lane-summary ${laneSummary.tone}`.trim(),
          title: `${surf}: ${laneSummary.title || laneSummary.label}`,
        });
        item.append(
          I().el('span', { class: 'mobs-status-dot', 'aria-hidden': 'true' }),
          I().el('span', { class: 'mobs-lane-name' }, laneName),
          document.createTextNode(chipVal),
        );
        wrap.appendChild(item);
      }
      const firstUnavail = lanes.every((l) => isUnavailableModel(l.model)) ? laneSummaries[0] : undefined;
      if (firstUnavail && firstUnavail.shortLabel && firstUnavail.label !== firstUnavail.shortLabel) {
        const suffix = firstUnavail.label.startsWith(`${firstUnavail.shortLabel} · `)
          ? firstUnavail.label.slice(`${firstUnavail.shortLabel} · `.length)
          : firstUnavail.label;
        const alreadyShown = laneSummaries.some((s) => (s.shortLabel || s.label).toLowerCase().includes(suffix.toLowerCase()));
        if (suffix && !alreadyShown) {
          wrap.appendChild(I().el('span', { class: 'mobs-muted', title: effM.lastError || effM.probeDetail || '' }, suffix));
        }
      }
      td.appendChild(wrap);
      return td;
    }

    const summary = formatLaneSummaryChip(effM, bMatch, nowMs);
    td.appendChild(
      mkStatus(
        summary.label,
        `mobs-status mobs-summary-status ${summary.tone}`.trim(),
        summary.title,
      ),
    );
    return td;
  }

  function formatCompactCostSummary(effM: ObsModel): string {
    const { fmtCompact } = D();
    const cost = dedupeCostParts(effM)[0] || '';
    const ctx = effM.maxTokens ? `${fmtCompact(effM.maxTokens)} ctx` : '';
    if (cost && ctx) return `${cost} · ${ctx}`;
    return cost || ctx || '—';
  }

  function appendInlineStatusRow(
    target: HTMLElement,
    effM: ObsModel,
    nowMs: number,
    statusKey: string,
    surfaceFilter: string,
    skipStatusPill = false,
  ): void {
    const { fmtDurationMs, statusTone } = D();
    const { mkStatus } = U();
    const stRow = I().el('div', { class: 'mobs-chip-row mobs-inline-status' });
    if (!skipStatusPill) {
      stRow.appendChild(mkStatus(effM.status.toUpperCase(), `mobs-status ${statusTone(effM.status)}`.trim()));
    }
    if (effM.cooldownUntil != null && effM.cooldownUntil > nowMs) {
      stRow.appendChild(mkStatus(`Cooldown ${fmtDurationMs(effM.cooldownUntil - nowMs)}`, 'mobs-status is-warn'));
    }
    if (effM.latencyMs != null) {
      stRow.appendChild(I().el('span', { class: 'mobs-muted imp-num' }, `${Math.round(effM.latencyMs)}ms`));
    }
    if (stRow.childElementCount > 0) target.appendChild(stRow);
    if (effM.probeDetail || effM.lastError || endpointsForSurface(effM, surfaceFilter).length > 0) {
      target.appendChild(buildStatusDetails(effM, statusKey, surfaceFilter));
    }
  }

  function buildQuotaLaneBody(
    target: HTMLElement,
    effM: ObsModel,
    bMatch: ObsQuotaBucket | undefined,
    sparkCache: Map<string, SVGSVGElement>,
    nowMs: number,
    statusKey: string,
    laneLabel?: string,
  ): void {
    const { uiState, fmtResetText, barColor, statusTone } = D();
    const { mkStatus, renderSparklineSvg } = U();
    const effNoLimit = bMatch && !bMatch.isFallback ? bMatch.noLimit : effM.noLimit;
    const pct = effNoLimit ? 100 : (bMatch?.remainingPct ?? effM.quotaPct);
    const stLow = effM.status.toLowerCase();
    const isExhausted = stLow === 'exhausted' || stLow === '429_exhausted' || stLow === '429';
    const unavailable = !isExhausted && isUnavailableModel(effM);
    const fillColor = unavailable ? 'var(--muted)' : isExhausted ? 'var(--bad)' : barColor(pct, effNoLimit);
    const samples = bMatch ? (uiState.historyByBucket.get(bMatch.bucketKey) || []) : [];
    const sparkKey = `${bMatch?.bucketKey || '__none__'}|${effNoLimit ? 1 : 0}|${pct == null ? 'n' : pct.toFixed(1)}|${samples.length}|${unavailable ? 1 : 0}`;
    let spark = sparkCache.get(sparkKey);
    if (!spark) {
      spark = renderSparklineSvg(samples, pct, effNoLimit, unavailable);
      sparkCache.set(sparkKey, spark);
    }

    if (laneLabel) {
      const hdr = I().el('div', { class: 'mobs-surface-lane-hdr' }, mkChip(laneLabel));
      if (bMatch?.sharingScope) {
        const isShared = bMatch.sharingScope.toLowerCase().includes('shared');
        hdr.appendChild(mkStatus(bMatch.sharingScope, isShared ? 'mobs-status is-warn' : 'mobs-status is-live'));
      }
      hdr.appendChild(mkStatus(effM.status.toUpperCase(), `mobs-status ${statusTone(effM.status)}`.trim()));
      target.appendChild(hdr);
    }

    const headline = formatQuotaHeadline(bMatch, effNoLimit);
    const headroom = I().el('div', { class: 'mobs-quota-headroom' });
    appendQuotaHeadroom(
      headroom,
      pct,
      effNoLimit,
      fillColor,
      bMatch ? 'Unmeasured' : 'Unbucketed',
      headline,
      unavailable,
      isSheddablePool(effM, bMatch),
    );
    target.appendChild(I().el('div', { class: 'mobs-quota-top' }, spark.cloneNode(true) as SVGSVGElement, headroom));

    const detail = I().el('div', { class: 'mobs-quota-detail' });
    if (bMatch) {
      const bLine = I().el('div', { class: 'mobs-chip-row' }, I().el('span', { class: 'mobs-mono' }, bMatch.displayName || bMatch.bucketId));
      if (!laneLabel && bMatch.sharingScope) {
        const isShared = bMatch.sharingScope.toLowerCase().includes('shared');
        bLine.appendChild(mkStatus(bMatch.sharingScope, isShared ? 'mobs-status is-warn' : 'mobs-status is-live'));
      }
      detail.appendChild(bLine);
    }

    const resetText = fmtResetText(bMatch, effM);
    const rateBits = [
      bMatch?.burnPctPerHr != null ? `burn ${bMatch.burnPctPerHr.toFixed(1)}%/hr` : '',
      bMatch?.deltaPct != null ? `Δ ${bMatch.deltaPct >= 0 ? '+' : ''}${bMatch.deltaPct.toFixed(1)}%` : '',
      resetText && resetText !== '—' ? resetText : '',
      samples.length ? `24h remaining % (${samples.length})` : 'No 24h history',
    ].filter(Boolean);
    const rAttrs: Record<string, string> = { class: 'mobs-muted' };
    if (resetText && resetText !== '—') rAttrs['data-mobs-reset'] = '1';
    detail.appendChild(I().el('div', rAttrs, rateBits.join(' · ')));

    if (bMatch && bMatch.rules.length > 0) detail.appendChild(I().el('div', { class: 'mobs-quota-rules' }, bMatch.rules.join(' · ')));
    appendInlineStatusRow(
      detail,
      effM,
      nowMs,
      laneLabel ? `${effM.id}@${laneLabel}` : statusKey,
      laneLabel || effM.surface || '',
      Boolean(laneLabel),
    );
    target.appendChild(detail);
  }

  function buildUsageCompareBlock(
    effM: ObsModel,
    bMatch: ObsQuotaBucket | undefined,
    snap: ObsNormalizedSnapshot,
  ): HTMLElement {
    const { fmtCompact, buildMineVsAllTable, resolveLocalUsage, resolveMineVsAllInput } = D();
    const loc = resolveLocalUsage(effM, snap);
    const cmpInput = resolveMineVsAllInput(effM, bMatch, snap);

    const noteParts: string[] = [];
    if (loc.agents.length) {
      noteParts.push(`Agents: ${loc.agents.slice(0, 4).join(', ')}${loc.agents.length > 4 ? ` +${loc.agents.length - 4}` : ''}`);
    }
    if (effM.myUsage && Object.keys(effM.myUsage.endpoints).length > 0) {
      const epStr = Object.entries(effM.myUsage.endpoints)
        .filter(([, ew]) => ew.w24h.requests > 0 || ew.wall.requests > 0)
        .map(([ek, ew]) => `${ek} (${fmtCompact(ew.w1h.requests)} reqs 1h / ${fmtCompact(ew.w24h.requests)} reqs 24h)`)
        .join(' · ');
      if (epStr) noteParts.push(`Endpoints: ${epStr}`);
    }
    if (bMatch && effM.aggregateRpm == null && effM.aggregateReqs1h == null && (bMatch.aggregateRpm != null || bMatch.aggregateReqs1h != null)) {
      noteParts.push('All Users column shows shared pool aggregate.');
    } else if (!cmpInput.allUsers1h) {
      noteParts.push(
        effM.noLimit || bMatch?.noLimit
          ? 'Remote All-Users telemetry not exposed for this backend.'
          : 'Remote telemetry offline or unmeasured.',
      );
    }

    const wrap = I().el('div', { class: 'mobs-usage-compare', 'data-mobs-usage-compare': effM.id });
    wrap.append(
      I().el('div', { class: 'mobs-usage-compare-hdr' }, 'Usage Comparison · Mine vs All Users'),
      buildMineVsAllTable({
        ...cmpInput,
        scopeNote: noteParts.join(' · ') || undefined,
        compact: true,
      }),
    );
    return wrap;
  }

  function buildWhatItIsSection(
    effM: ObsModel,
    bMatch: ObsQuotaBucket | undefined,
    regime: ObsQuotaRegime,
  ): HTMLElement {
    const { fmtCompact, rerenderCurrent } = D();
    const { mkBtn, mkStatus } = U();
    const sec = I().el('section', { class: 'mobs-exp-sec', 'data-mobs-section': 'what-it-is' });
    const hdr = I().el(
      'div',
      { class: 'mobs-exp-sec-hdr' },
      I().el('h4', { class: 'mobs-exp-sec-title' }, '1. What it is'),
    );

    const probeBtn = mkBtn('Test Probe', async () => {
      const btnEl = probeBtn.querySelector('button') || (probeBtn as HTMLButtonElement);
      if (btnEl instanceof HTMLButtonElement) btnEl.disabled = true;
      try {
        const res = await I().api('/api/models/refresh', { body: { model: effM.id } });
        if (res.ok) {
          I().toast(`Probed ${effM.id}`, 'ok');
          await I().refresh();
          rerenderCurrent();
        } else {
          I().toast(res.data && typeof res.data === 'object' && 'error' in res.data ? String((res.data as { error?: unknown }).error) : 'Probe failed', 'err');
        }
      } catch (err) {
        I().toast(err instanceof Error ? err.message : 'Probe failed', 'err');
      } finally {
        if (btnEl instanceof HTMLButtonElement) btnEl.disabled = false;
      }
    }, 'mobs-btn mobs-btn-xs');
    (probeBtn.querySelector('button') || probeBtn).setAttribute('data-mobs-test-probe', effM.id);
    hdr.appendChild(probeBtn);
    sec.appendChild(hdr);

    const eps = endpointsForSurface(effM);
    const primaryEp = eps.find((e) => e.backingModel || e.servingPath) || eps[0];
    const regimeLabels: Record<ObsQuotaRegime, string> = {
      shared_guardrail: 'Shared Guardrail',
      windowed_pool: 'Windowed Pool',
      rate_ceiling: 'Rate Ceiling',
      unmetered: 'Unmetered',
      unknown: 'Quota Unknown',
    };
    const kvItems: Array<{ label: string; value: string; mono?: boolean }> = [];
    const backing = primaryEp?.backingModel || (effM.slug && effM.slug !== effM.id ? effM.slug : '');
    if (backing) kvItems.push({ label: 'Backing Model', value: backing, mono: true });
    if (primaryEp?.servingPath) kvItems.push({ label: 'Serving Path', value: primaryEp.servingPath, mono: true });
    const isCliSurface = effM.surface.endsWith('_cli') || effM.surface === 'cli_harness';
    if (effM.runtimeMode || effM.interactive === false || (effM.interactive == null && isCliSurface)) {
      kvItems.push({
        label: 'Runtime Mode',
        value:
          effM.runtimeMode ||
          'Headless CLI (non-interactive stream-json; interactive prompts & native tool loop unsupported)',
      });
    }
    const tierLimits = [effM.tier, formatModelLimits(effM), dedupeCostParts(effM).join(' · ')].filter(Boolean).join(' · ');
    if (tierLimits) kvItems.push({ label: 'Tier / Context', value: tierLimits });
    kvItems.push({
      label: 'Quota Regime',
      value: [regimeLabels[regime], effM.slotFamily ? `Slot ${effM.slotFamily}` : bMatch?.displayName].filter(Boolean).join(' · '),
    });
    const cfgParts = [
      effM.inConfig ? 'Configured' : 'Discovered only',
      effM.configSource || primaryEp?.configPath || '',
      effM.aliases.length ? `aliases: ${effM.aliases.join(', ')}` : '',
      effM.rewrites.length ? `rewrites: ${effM.rewrites.join(', ')}` : '',
      effM.droppedFrom.length ? `dropped: ${effM.droppedFrom.join(', ')}` : '',
    ].filter(Boolean);
    if (cfgParts.length) kvItems.push({ label: 'Config', value: cfgParts.join(' · ') });

    sec.appendChild(createDetailKV(kvItems));

    if (eps.length > 0) {
      const seenEp = new Set<string>();
      const epList = I().el('div', { class: 'mobs-exp-ep-list' });
      for (const ep of eps) {
        const epKey = `${ep.targetId}|${ep.url}|${ep.servingPath}|${ep.surface}`;
        if (seenEp.has(epKey)) continue;
        seenEp.add(epKey);
        const stTone = ep.status.toLowerCase().includes('err') || ep.status.toLowerCase().includes('down')
          ? 'is-bad'
          : ep.status.toLowerCase().includes('warn') || ep.status.toLowerCase().includes('429')
            ? 'is-warn'
            : 'is-live';
        const left = I().el('div', { class: 'mobs-exp-ep-meta' });
        left.appendChild(mkStatus(ep.surface || ep.targetId || 'endpoint', `mobs-status ${stTone}`));
        if (ep.targetId && ep.targetId !== ep.surface) {
          left.appendChild(mkChip(ep.targetId));
        }
        if (ep.backingModel) {
          left.appendChild(mkChip(ep.backingModel));
        }
        if (ep.servingPath) {
          left.appendChild(mkChip(ep.servingPath));
        }
        if (ep.url) {
          left.appendChild(I().el('span', { class: 'mobs-exp-ep-host', title: ep.url }, ep.url));
        }
        if (ep.configUrl && isSafeHttpUrl(ep.configUrl)) {
          const cfgText = ep.configPath
            ? `${ep.configPath}${ep.configLine != null ? `:${ep.configLine}` : ''}`
            : 'config';
          left.appendChild(
            I().el(
              'a',
              {
                class: 'mobs-ep-link mobs-mono',
                href: ep.configUrl,
                target: '_blank',
                rel: 'noopener noreferrer',
              },
              cfgText,
            ),
          );
        } else if (ep.configPath) {
          const cfgText = `${ep.configPath}${ep.configLine != null ? `:${ep.configLine}` : ''}`;
          left.appendChild(mkChip(cfgText, '', cfgText));
        }
        const right = I().el('div', { class: 'mobs-exp-ep-meta' });
        if (ep.detail) {
          right.appendChild(I().el('span', { class: 'mobs-muted' }, ep.detail));
        }
        if (ep.url) {
          const copyBtn = mkBtn('Copy', () => {
            if (navigator.clipboard?.writeText) {
              void navigator.clipboard.writeText(ep.url).then(() => I().toast('Copied endpoint URL', 'ok')).catch(() => {});
            }
          }, 'mobs-btn mobs-btn-xs');
          (copyBtn.querySelector('button') || copyBtn).setAttribute('data-mobs-copy-url', ep.url);
          right.appendChild(copyBtn);
        }
        epList.appendChild(I().el('div', { class: 'mobs-exp-ep-row' }, left, right));
      }
      if (epList.childElementCount > 0) sec.appendChild(epList);
    }

    const sourcesCount = (bMatch?.sourceLinks.length ?? 0) + (effM.probeDetail ? 1 : 0) + (effM.lastError ? 1 : 0);
    if (sourcesCount > 0) {
      const det = I().el('details', { class: 'mobs-exp-sources' });
      det.appendChild(I().el('summary', {}, `Sources (${sourcesCount})`));
      const body = I().el('div', { class: 'mobs-exp-health-lines' });
      if (effM.lastError) body.appendChild(I().el('div', { class: 'mobs-bad' }, `Last error: ${effM.lastError}`));
      if (effM.probeDetail) body.appendChild(I().el('div', { class: 'mobs-muted' }, `Probe: ${effM.probeDetail}`));
      for (const sl of bMatch?.sourceLinks || []) {
        const line = I().el('div', { class: 'mobs-muted' }, `${sl.label}: `);
        if (sl.url && isSafeHttpUrl(sl.url)) {
          line.appendChild(I().el('a', { href: sl.url, target: '_blank', rel: 'noopener noreferrer', class: 'mobs-mono' }, sl.url));
        } else if (sl.detail || sl.url) {
          line.appendChild(document.createTextNode(sl.detail || sl.url || ''));
        }
        body.appendChild(line);
      }
      det.appendChild(body);
      sec.appendChild(det);
    } else if (effM.rpmLimit || effM.tpmLimit) {
      sec.appendChild(
        I().el(
          'div',
          { class: 'mobs-muted imp-num' },
          [effM.rpmLimit ? `${fmtCompact(effM.rpmLimit)} RPM` : '', effM.tpmLimit ? `${fmtCompact(effM.tpmLimit)} TPM` : ''].filter(Boolean).join(' · '),
        ),
      );
    }
    return sec;
  }

  function buildWhatsGoingOnSection(
    effM: ObsModel,
    bMatch: ObsQuotaBucket | undefined,
    lanes: Array<{ model: ObsModel; bucket: ObsQuotaBucket | undefined }>,
    sparkCache: Map<string, SVGSVGElement>,
    snap: ObsNormalizedSnapshot,
    statusKey: string,
    regime: ObsQuotaRegime,
  ): HTMLElement {
    const { fmtCompact, fmtDurationMs, fmtResetText, effectiveProvider, effectiveDisjoint5xxPct, effectiveCapacity429Pct } = D();
    const { mkBtn } = U();
    const nowMs = snap.nowMs;
    const sec = I().el('section', { class: 'mobs-exp-sec', 'data-mobs-section': 'whats-going-on' });
    const hdr = I().el(
      'div',
      { class: 'mobs-exp-sec-hdr' },
      I().el('h4', { class: 'mobs-exp-sec-title' }, "2. What's going on"),
    );

    if (regime === 'shared_guardrail') {
      const linkBtn = mkBtn('View in Slot Pools & Guardrails →', () => {
        void D().openUsageQuota(effM.slotFamily ? { mode: 'slots', slot: effM.slotFamily } : { model: effM.id }, D().uiState.lastMount?.ctx);
      }, 'mobs-btn mobs-btn-xs');
      hdr.appendChild(linkBtn);
      sec.appendChild(hdr);
      const lines = I().el('div', { class: 'mobs-exp-health-lines' });
      const lt = effM.guardrailBounds?.latest;
      if (lt) {
        const fmtPair = (mine: number, total: number): string =>
          `${mine < 10 && mine > 0 ? mine.toFixed(2) : fmtCompact(Math.round(mine))} / ${total < 10 && total > 0 ? total.toFixed(2) : fmtCompact(Math.round(total))}`;
        lines.appendChild(
          I().el(
            'div',
            { class: 'imp-num' },
            `Live slot rates (Mine / Total): QPS ${fmtPair(lt.mineQps, lt.endpointQps)} · ITPS ${fmtPair(lt.mineInputTps, lt.endpointInputTps)} · OTPS ${fmtPair(lt.mineOutputTps, lt.endpointOutputTps)}`,
          ),
        );
      }
      const statusChip = formatLaneSummaryChip(effM, bMatch, nowMs);
      const cd = effM.cooldownUntil != null && effM.cooldownUntil > nowMs && !statusChip.label.includes('Cooldown')
        ? ` · Cooldown ${fmtDurationMs(effM.cooldownUntil - nowMs)}`
        : '';
      const lat = effM.latencyMs != null ? ` · ${Math.round(effM.latencyMs)}ms` : '';
      lines.appendChild(I().el('div', { class: statusChip.tone ? `mobs-status ${statusChip.tone}` : 'mobs-muted' }, `${statusChip.label}${cd}${lat}`));
      sec.appendChild(lines);
      return sec;
    }

    sec.appendChild(hdr);

    if (regime === 'windowed_pool') {
      if (lanes.length > 1) {
        const activeLanes = lanes.filter(
          (l) =>
            (l.bucket && !l.bucket.noLimit) ||
            (l.model.myUsage?.w24h.requests ?? 0) > 0 ||
            (l.model.aggregateReqs1h ?? 0) > 0 ||
            effectiveDisjoint5xxPct(l.model) > 0 ||
            l.model.blocked,
        );
        const primaryLanes = activeLanes.length > 0 ? activeLanes : [lanes[0]];
        const inactiveCount = lanes.length - primaryLanes.length;
        const stack = I().el('div', { class: 'mobs-surface-lanes' });
        for (const lane of primaryLanes) {
          const laneBox = I().el('div', { class: 'mobs-surface-lane' });
          const lbl = lane.bucket?.surface || effectiveProvider(lane.model, lane.bucket);
          buildQuotaLaneBody(laneBox, lane.model, lane.bucket, sparkCache, nowMs, statusKey, lbl);
          stack.appendChild(laneBox);
        }
        sec.appendChild(stack);
        if (inactiveCount > 0) {
          sec.appendChild(I().el('div', { class: 'mobs-muted' }, `${inactiveCount} idle secondary ${inactiveCount === 1 ? 'surface' : 'surfaces'} (0 reqs, 0 errors)`));
        }
      } else {
        const laneBox = I().el('div', { class: 'mobs-detail-lane' });
        buildQuotaLaneBody(laneBox, effM, bMatch, sparkCache, nowMs, statusKey);
        sec.appendChild(laneBox);
      }
      return sec;
    }

    // `rate_ceiling` or `unmetered`: strictly concise <= 3 lines, zero repeated NO_LIMIT boilerplate or fake 100% bar.
    const lines = I().el('div', { class: 'mobs-exp-health-lines' });
    const summary = formatLaneSummaryChip(effM, bMatch, nowMs);
    const cd = effM.cooldownUntil != null && effM.cooldownUntil > nowMs && !summary.label.includes('Cooldown')
      ? ` · Cooldown ${fmtDurationMs(effM.cooldownUntil - nowMs)}`
      : '';
    const lat = effM.latencyMs != null ? ` · ${Math.round(effM.latencyMs)}ms` : '';
    lines.appendChild(I().el('div', { class: summary.tone ? `mobs-status ${summary.tone}` : 'mobs-muted' }, `${summary.label}${cd}${lat}`));
    if (regime === 'rate_ceiling') {
      const cap429 = effectiveCapacity429Pct(effM);
      const err5xx = effectiveDisjoint5xxPct(effM);
      const rpm = effM.rpmLimit || bMatch?.rpmLimit || null;
      const tpm = effM.tpmLimit || bMatch?.tpmLimit || null;
      const capStr = bMatch?.capacity != null && Number.isFinite(bMatch.capacity) && bMatch.capacity > 0
        ? `${fmtCompact(bMatch.capacity)}${bMatch.capacityUnit ? ` ${bMatch.capacityUnit}` : ''}${bMatch.window ? ` / ${bMatch.window}` : ''}`
        : '';
      const ceilBits = [
        capStr,
        rpm ? `${fmtCompact(rpm)} RPM` : '',
        tpm ? `${fmtCompact(tpm)} TPM` : '',
        cap429 != null ? `${cap429.toFixed(1)}% cap-429` : '',
        err5xx >= 1 ? `${err5xx.toFixed(1)}% 5xx` : '',
      ].filter(Boolean);
      if (ceilBits.length) lines.appendChild(I().el('div', { class: 'mobs-muted imp-num' }, ceilBits.join(' · ')));
    } else if (isSheddablePool(effM, bMatch)) {
      lines.appendChild(I().el('div', { class: 'mobs-muted' }, 'Shared sheddable capacity (unmetered per-user quota).'));
    } else if (bMatch) {
      const resetText = fmtResetText(bMatch, effM);
      const bMeta = [bMatch.displayName || bMatch.bucketId, resetText !== '—' ? resetText : ''].filter(Boolean).join(' · ');
      if (bMeta) lines.appendChild(I().el('div', { class: 'mobs-muted' }, bMeta));
    }
    if (effM.lastError) lines.appendChild(I().el('div', { class: 'mobs-bad' }, effM.lastError));
    sec.appendChild(lines);
    return sec;
  }

  function buildModelDetailRow(
    effM: ObsModel,
    bMatch: ObsQuotaBucket | undefined,
    lanes: Array<{ model: ObsModel; bucket: ObsQuotaBucket | undefined }>,
    sparkCache: Map<string, SVGSVGElement>,
    snap: ObsNormalizedSnapshot,
    statusKey: string,
    starred: boolean,
  ): HTMLTableRowElement {
    const { resolveQuotaRegime, openUsageQuota, openModelAgents, uiState } = D();
    const { mkBtn } = U();
    const regime = resolveQuotaRegime(effM, bMatch);
    const tr = document.createElement('tr');
    tr.className = `mobs-model-detail-row${starred ? ' is-starred' : ''}`;
    tr.setAttribute('data-rkey', `md:${statusKey}`);

    const td = document.createElement('td');
    td.colSpan = 6;
    td.className = 'mobs-td-detail';

    const sections = I().el('div', { class: 'mobs-exp-sections' });
    sections.appendChild(buildWhatItIsSection(effM, bMatch, regime));
    sections.appendChild(buildWhatsGoingOnSection(effM, bMatch, lanes, sparkCache, snap, statusKey, regime));

    const sec3 = I().el('section', { class: 'mobs-exp-sec', 'data-mobs-section': 'how-used' });
    sec3.appendChild(
      I().el(
        'div',
        { class: 'mobs-exp-sec-hdr' },
        I().el('h4', { class: 'mobs-exp-sec-title' }, "3. How we've used it"),
      ),
    );
    sec3.appendChild(buildUsageCompareBlock(effM, bMatch, snap));

    const actions = I().el('div', { class: 'mobs-exp-actions' });
    const switchBtn = mkBtn('Switch Agents…', () => {
      void openModelAgents(effM.id, uiState.lastMount?.ctx);
    }, 'mobs-btn mobs-btn-xs');
    (switchBtn.querySelector('button') || switchBtn).setAttribute('data-mobs-switch-agents', effM.id);

    const deepOpts: ObsUsageQuotaDeepLinkOpts =
      regime === 'shared_guardrail' && effM.slotFamily
        ? { mode: 'slots', slot: effM.slotFamily }
        : regime === 'windowed_pool' && bMatch
          ? { mode: 'pools', pool: bMatch.bucketKey }
          : { mode: 'explore', model: effM.id };
    const usageBtn = mkBtn('Open in Usage & Quota →', () => {
      void openUsageQuota(deepOpts, uiState.lastMount?.ctx);
    }, 'mobs-btn mobs-btn-xs');
    (usageBtn.querySelector('button') || usageBtn).setAttribute('data-mobs-open-usage-row', effM.id);
    actions.append(switchBtn, usageBtn);
    sec3.appendChild(actions);
    sections.appendChild(sec3);

    td.appendChild(sections);
    tr.appendChild(td);
    return tr;
  }

  function computeModelRowSig(
    effM: ObsModel,
    bMatch: ObsQuotaBucket | undefined,
    lanes: Array<{ model: ObsModel; bucket: ObsQuotaBucket | undefined }>,
    starred: boolean,
    expanded: boolean,
    isMultiLane: boolean,
    snap: ObsNormalizedSnapshot,
    isSelected = false,
    historyRev = 0,
  ): string {
    const laneSig = lanes
      .map((l) => `${l.bucket?.bucketKey || l.model.surface}:${l.model.status}:${l.model.quotaPct ?? ''}:${l.bucket?.remainingPct ?? ''}:${l.model.cooldownUntil ?? ''}`)
      .join(',');
    const localU = D().resolveLocalUsage(effM, snap);
    return [
      starred ? 1 : 0,
      expanded ? 1 : 0,
      isSelected ? 1 : 0,
      expanded ? historyRev : 0,
      isMultiLane ? 1 : 0,
      effM.id,
      effM.status,
      effM.available ? 1 : 0,
      effM.blocked ? 1 : 0,
      effM.noLimit ? 1 : 0,
      effM.quotaPct ?? '',
      effM.cooldownUntil ?? '',
      bMatch?.bucketKey || '',
      bMatch?.remainingPct ?? '',
      bMatch?.noLimit ? 1 : 0,
      laneSig,
      localU.requests,
      localU.totalTokens,
      localU.errors429,
      effM.myUsage?.w1h.requests ?? 0,
      effM.aggregateReqs1h ?? '',
      effM.aggregateReqs24h ?? '',
      effM.aggregateTokens24h ?? '',
      effM.aggregateRpm ?? '',
      effM.aggregateThrottlePct ?? '',
      bMatch?.aggregateRpm ?? '',
      formatCompactCostSummary(effM),
    ].join('|');
  }

  function resolveModelRowMeta(
    entry: ObsFlatRowEntry,
    bucketByKey: Map<string, ObsQuotaBucket>,
    bucketById: Map<string, ObsQuotaBucket>,
    snap: ObsNormalizedSnapshot,
    sectionBucket?: ObsQuotaBucket,
  ): {
    effM: ObsModel;
    bMatch: ObsQuotaBucket | undefined;
    lanes: Array<{ model: ObsModel; bucket: ObsQuotaBucket | undefined }>;
    isMultiLane: boolean;
    starred: boolean;
    statusKey: string;
    rowOpenKey: string;
    expanded: boolean;
    isSelected: boolean;
    rowSig: string;
  } {
    const { uiState, resolveBucketForModel, resolveModelForBucket, isStarredModel, resolveSelectedModelId } = D();
    const effM = sectionBucket ? resolveModelForBucket(entry.model, sectionBucket, snap.nowMs) : entry.model;
    const bMatch = sectionBucket || entry.bucket || resolveBucketForModel(effM, bucketByKey, bucketById);
    const lanes = sectionBucket ? [] : (entry.lanes || []);
    const isMultiLane = lanes.length > 1;
    const starred = isStarredModel(effM.id);
    let rowSuffix = '';
    if (!sectionBucket) {
      if (lanes.length > 0) {
        const laneProv = baseProviderName(D().effectiveProvider(lanes[0].model, lanes[0].bucket)).toLowerCase();
        const hasOtherProvider =
          entry.model.buckets.some((bk) => baseProviderName(bk).toLowerCase() !== laneProv) ||
          entry.model.surfaces.some((s) => baseProviderName(s).toLowerCase() !== laneProv);
        if (hasOtherProvider && laneProv) rowSuffix = `@${laneProv}`;
      } else if (entry.model.buckets.length > 1 || entry.model.surfaces.length > 1) {
        const t = bMatch?.surface || bMatch?.bucketKey || effM.surface || '';
        if (t) rowSuffix = `@${t}`;
      }
    }
    const statusKey = `${effM.id}${rowSuffix}`;
    const rowOpenKey = sectionBucket ? `${statusKey}@${sectionBucket.bucketKey}` : statusKey;
    const expanded = uiState.rowOpen.has(rowOpenKey) || uiState.rowOpen.has(effM.id);
    const isSelected = resolveSelectedModelId(snap) === effM.id;
    const rowSig = computeModelRowSig(
      effM,
      bMatch,
      lanes,
      starred,
      expanded,
      isMultiLane,
      snap,
      isSelected,
      uiState.historyRev,
    );
    return { effM, bMatch, lanes, isMultiLane, starred, statusKey, rowOpenKey, expanded, isSelected, rowSig };
  }

  function makeStarSvgTemplate(filled: boolean): SVGSVGElement {
    const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
    svg.setAttribute('width', '14');
    svg.setAttribute('height', '14');
    svg.setAttribute('viewBox', '0 0 16 16');
    svg.setAttribute('aria-hidden', 'true');
    const path = document.createElementNS('http://www.w3.org/2000/svg', 'path');
    path.setAttribute('d', 'M8 1.5l1.95 3.95 4.36.63-3.15 3.07.74 4.35L8 11.45 4.1 13.5l.74-4.35L1.69 6.08l4.36-.63z');
    path.setAttribute('fill', filled ? 'currentColor' : 'none');
    path.setAttribute('stroke', 'currentColor');
    path.setAttribute('stroke-width', '1.4');
    path.setAttribute('stroke-linejoin', 'round');
    svg.appendChild(path);
    return svg;
  }

  function makeChevSvgTemplate(open: boolean): SVGSVGElement {
    const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
    svg.setAttribute('width', '14');
    svg.setAttribute('height', '14');
    svg.setAttribute('viewBox', '0 0 16 16');
    svg.setAttribute('fill', 'none');
    svg.setAttribute('stroke', 'currentColor');
    svg.setAttribute('stroke-width', '1.75');
    svg.setAttribute('stroke-linecap', 'round');
    svg.setAttribute('stroke-linejoin', 'round');
    svg.setAttribute('aria-hidden', 'true');
    const path = document.createElementNS('http://www.w3.org/2000/svg', 'path');
    path.setAttribute('d', open ? 'M4 6l4 4 4-4' : 'M6 4l4 4-4 4');
    svg.appendChild(path);
    return svg;
  }

  const STAR_SVG_ON = typeof document !== 'undefined' ? makeStarSvgTemplate(true) : null;
  const STAR_SVG_OFF = typeof document !== 'undefined' ? makeStarSvgTemplate(false) : null;
  const CHEV_SVG_OPEN = typeof document !== 'undefined' ? makeChevSvgTemplate(true) : null;
  const CHEV_SVG_CLOSED = typeof document !== 'undefined' ? makeChevSvgTemplate(false) : null;

  function buildModelTableRows(
    entry: ObsFlatRowEntry,
    bucketByKey: Map<string, ObsQuotaBucket>,
    bucketById: Map<string, ObsQuotaBucket>,
    snap: ObsNormalizedSnapshot,
    sparkCache: Map<string, SVGSVGElement>,
    sectionBucket?: ObsQuotaBucket,
    isHidden = false,
  ): { statusKey: string; rows: HTMLTableRowElement[] } {
    const { setRowOpen, toggleStarModel, rerenderCurrent } = D();
    const {
      effM,
      bMatch,
      lanes,
      isMultiLane,
      starred,
      statusKey,
      rowOpenKey,
      expanded,
      isSelected,
      rowSig,
    } = resolveModelRowMeta(entry, bucketByKey, bucketById, snap, sectionBucket);
    rowKeyToModelId.set(statusKey, effM.id);

    const tr = document.createElement('tr');
    tr.className = `mobs-model-row${starred ? ' is-starred' : ''}${expanded ? ' is-expanded' : ''}${isSelected ? ' is-selected' : ''}${isHidden ? ' hidden' : ''}`;
    if (isHidden) tr.hidden = true;
    tr.setAttribute('data-rkey', `m:${statusKey}`);
    tr.setAttribute('data-expanded', expanded ? 'true' : 'false');
    if (isSelected) {
      tr.setAttribute('data-selected', '1');
      tr.setAttribute('aria-selected', 'true');
    } else {
      tr.removeAttribute('data-selected');
      tr.removeAttribute('aria-selected');
    }
    tr.dataset.rowSig = rowSig;
    tr.onclick = (evt) => {
      const tgt = evt.target;
      if (tgt instanceof Element && tgt.closest('button, a, summary, .mobs-status-details, input, select')) return;
      setRowOpen(rowOpenKey, !expanded);
      if (expanded) {
        if (effM.id !== rowOpenKey) setRowOpen(effM.id, false);
        if (statusKey !== rowOpenKey) setRowOpen(statusKey, false);
      }
      rerenderCurrent();
    };

    const tdStar = document.createElement('td');
    tdStar.className = 'mobs-td-star';
    tdStar.dataset.cellSig = starred ? '1' : '0';
    tdStar.onpointerdown = (evt) => { evt.stopPropagation(); };
    tdStar.onmousedown = (evt) => { evt.preventDefault(); evt.stopPropagation(); };
    tdStar.onclick = (evt) => {
      evt.preventDefault();
      evt.stopPropagation();
      if (evt.target === tdStar) {
        toggleStarModel(effM.id);
        rerenderCurrent();
      }
    };
    const starBtn = document.createElement('button');
    starBtn.type = 'button';
    starBtn.className = `imp-btn imp-btn-ghost imp-btn-sm mobs-star-btn${starred ? ' is-starred' : ''}`;
    starBtn.setAttribute('aria-label', `${starred ? 'Unstar' : 'Star'} ${effM.id}`);
    starBtn.title = starred ? 'Unstar (remove from top)' : 'Star (pin to top)';
    starBtn.setAttribute('data-mobs-star', effM.id);
    starBtn.setAttribute('aria-pressed', starred ? 'true' : 'false');
    const starTpl = starred ? STAR_SVG_ON : STAR_SVG_OFF;
    if (starTpl) starBtn.appendChild(starTpl.cloneNode(true));
    starBtn.onpointerdown = (evt) => { evt.stopPropagation(); };
    starBtn.onmousedown = (evt) => { evt.preventDefault(); evt.stopPropagation(); };
    starBtn.onclick = (evt) => { evt.preventDefault(); evt.stopPropagation(); toggleStarModel(effM.id); rerenderCurrent(); };
    tdStar.appendChild(starBtn);

    const tdModel = buildModelSummaryCell(effM, bMatch, isMultiLane);
    tdModel.dataset.cellSig = `${effM.id}|${bMatch?.surface || ''}|${effM.surface}|${effM.blocked ? 1 : 0}|${isMultiLane ? 1 : 0}`;

    const tdQuota = buildSummaryQuotaCell(effM, bMatch, lanes, snap.nowMs);
    tdQuota.dataset.cellSig = lanes.length > 1
      ? lanes.map((l) => `${l.bucket?.bucketKey || l.model.surface}:${l.model.status}:${l.model.quotaPct ?? ''}:${l.bucket?.remainingPct ?? ''}:${l.model.cooldownUntil ?? ''}:${D().effectiveDisjoint5xxPct(l.model)}`).join(',')
      : `${effM.status}:${effM.available ? 1 : 0}:${effM.blocked ? 1 : 0}:${effM.quotaPct ?? ''}:${bMatch?.remainingPct ?? ''}:${effM.cooldownUntil ?? ''}:${D().effectiveDisjoint5xxPct(effM)}`;

    const {
      effectiveDisjoint5xxPct, effectiveCapacity429Pct,
      fmtCompact, formatUsageLine,
    } = D();
    const tdUsage = document.createElement('td');
    tdUsage.className = 'mobs-td-usage';
    const localU = D().resolveLocalUsage(effM, snap);
    const hasCollectorUsage = Boolean(effM.myUsage);
    const req1h = effM.myUsage?.w1h.requests ?? 0;

    const allReqs1h = effM.aggregateReqs1h != null
      ? effM.aggregateReqs1h
      : (effM.aggregateRpm != null ? Math.round(effM.aggregateRpm * 60) : null);
    const allRpm1h = effM.aggregateRpm != null
      ? effM.aggregateRpm
      : (effM.aggregateReqs1h != null ? effM.aggregateReqs1h / 60 : null);
    const hasModelAll = !effM.aggregatePoolLevel && (allRpm1h != null || allReqs1h != null);
    const poolReqs1h = effM.aggregatePoolLevel
      ? allReqs1h
      : (bMatch?.aggregateReqs1h ?? (bMatch?.aggregateRpm != null ? Math.round(bMatch.aggregateRpm * 60) : null));
    const poolRpm1h = effM.aggregatePoolLevel
      ? allRpm1h
      : (bMatch?.aggregateRpm ?? (bMatch?.aggregateReqs1h != null ? bMatch.aggregateReqs1h / 60 : null));
    const hasPoolAll = !hasModelAll && (effM.aggregatePoolLevel || poolRpm1h != null || poolReqs1h != null);

    const cap429Val = hasModelAll ? effectiveCapacity429Pct(effM) : null;
    const err5xxVal = hasModelAll ? effectiveDisjoint5xxPct(effM) : 0;
    const all5xxBadge = err5xxVal >= 1.0 ? ` · ${err5xxVal.toFixed(0)}% 5xx` : '';
    const cap429Badge = cap429Val != null && cap429Val >= 1.0 ? ` · ${cap429Val.toFixed(0)}% cap-429` : '';

    const mine1hTxt = hasCollectorUsage ? fmtCompact(req1h) : '—';
    const all1hTxt = hasModelAll && allReqs1h != null ? fmtCompact(allReqs1h) : '—';
    const pair1hTxt = `${mine1hTxt} / ${all1hTxt} reqs${cap429Badge}`;

    const mine24hTxt = fmtCompact(localU.requests);
    const all24hReqs = effM.aggregateReqs24h != null ? fmtCompact(effM.aggregateReqs24h) : '—';
    const hasMineTok = localU.totalTokens > 0;
    const hasAllTok = effM.aggregateTokens24h != null;
    const tok24hTxt = hasMineTok || hasAllTok
      ? ` · ${hasMineTok ? fmtCompact(localU.totalTokens) : '—'} / ${hasAllTok ? fmtCompact(effM.aggregateTokens24h!) : '—'} tok`
      : '';
    const pair24hTxt = `${mine24hTxt} / ${all24hReqs} reqs${tok24hTxt}`;

    const lt = effM.guardrailBounds?.latest;
    const fmtRate = (v: number): string => (v < 10 && v > 0 ? v.toFixed(1) : fmtCompact(Math.round(v)));
    const ratePairTxt = lt
      ? `ITPS ${fmtRate(lt.mineInputTps)}/${fmtRate(lt.endpointInputTps)} · OTPS ${fmtRate(lt.mineOutputTps)}/${fmtRate(lt.endpointOutputTps)}`
      : '';

    tdUsage.title = [
      `1h (Mine / Total): ${pair1hTxt}`,
      `24h (Mine / Total): ${pair24hTxt}`,
      ratePairTxt,
      hasPoolAll
        ? `Shared pool 1h: ${formatUsageLine({ scope: 'All', window: '1h', requests: poolReqs1h, rpm: poolRpm1h })}`
        : !hasModelAll
          ? 'All Users telemetry unavailable'
          : '',
    ].filter(Boolean).join(' · ');

    tdUsage.dataset.cellSig = `${pair1hTxt}|${all5xxBadge}|${pair24hTxt}|${ratePairTxt}`;
    const cellBox = document.createElement('div');
    cellBox.className = 'mobs-mine-total-cell';
    const has1hSignal = (hasCollectorUsage && req1h > 0) || hasModelAll || Boolean(all5xxBadge);
    const has24hSignal = localU.requests > 0 || hasMineTok || effM.aggregateReqs24h != null || hasAllTok;
    if (has1hSignal || !has24hSignal) {
      const r1 = document.createElement('div');
      r1.className = 'mobs-mine-total-row';
      if (all5xxBadge) {
        const lbl = document.createElement('span');
        lbl.className = 'mobs-mine-total-lbl';
        lbl.textContent = '1h';
        const val = document.createElement('span');
        val.className = 'mobs-mine-total-val';
        val.append(document.createTextNode(pair1hTxt), I().el('span', { class: 'mobs-bad' }, all5xxBadge));
        r1.append(lbl, val);
      } else {
        r1.textContent = `1h ${pair1hTxt}`;
      }
      cellBox.appendChild(r1);
    }
    if (ratePairTxt) {
      const rRate = document.createElement('div');
      rRate.className = 'mobs-mine-total-row mobs-muted';
      rRate.textContent = ratePairTxt;
      cellBox.appendChild(rRate);
    }
    if (has24hSignal) {
      const display24h = has1hSignal || hasAllTok || effM.aggregateReqs24h != null
        ? pair24hTxt
        : `${mine24hTxt} reqs${hasMineTok ? ` · ${fmtCompact(localU.totalTokens)} tok` : ''}`;
      const r24 = document.createElement('div');
      r24.className = has1hSignal ? 'mobs-mine-total-row mobs-muted' : 'mobs-mine-total-row';
      r24.textContent = `24h ${display24h}`;
      cellBox.appendChild(r24);
    }
    tdUsage.appendChild(cellBox);

    const tdCost = document.createElement('td');
    tdCost.className = 'mobs-td-cost';
    const usageTip = [
      localU.requests > 0 || localU.errors429 > 0
        ? `My Local (24h): ${localU.requests} reqs${localU.errors429Tracked ? ` / ${localU.errors429} 429s` : ' (429 untracked)'}`
        : '',
      hasModelAll && effM.aggregateRpm != null
        ? `All Users (1h): ${effM.aggregateRpm.toFixed(1)} RPM (${cap429Val ?? 0}% cap-429${err5xxVal >= 1 ? `, ${err5xxVal.toFixed(1)}% 5xx` : ''})`
        : '',
    ].filter(Boolean).join(' · ');
    const costSummary = formatCompactCostSummary(effM);
    const limitParts: { primary: string; sub: string; tone: string } = (() => {
      if (effM.guardrailBounds) {
        const theta = effM.guardrailBounds.bounds?.maxQpsShare ?? 0.25;
        const thetaPct = Math.round(theta * 100);
        const capQps = effM.guardrailBounds.latest?.endpointQps != null
          ? effM.guardrailBounds.latest.endpointQps * theta
          : null;
        return {
          primary: `${thetaPct}% share cap`,
          sub: capQps != null && capQps > 0 ? `~${capQps.toFixed(2)} QPS cap` : 'Shared guardrail',
          tone: '',
        };
      }
      if (bMatch && !bMatch.noLimit && bMatch.remainingPct != null) {
        const rem = Math.round(bMatch.remainingPct);
        const resetTxt = D().fmtResetText(bMatch);
        const burnTxt = bMatch.burnPctPerHr != null && bMatch.burnPctPerHr > 0.05 ? `${bMatch.burnPctPerHr.toFixed(1)}%/hr` : '';
        return {
          primary: `${rem}% left`,
          sub: [burnTxt, resetTxt && resetTxt !== '—' ? resetTxt : ''].filter(Boolean).join(' · ') || bMatch.displayName,
          tone: rem <= 15 ? 'is-bad' : rem <= 35 ? 'is-warn' : 'is-live',
        };
      }
      if (costSummary !== '—') {
        return { primary: costSummary, sub: formatModelLimits(effM), tone: '' };
      }
      const effNoLimit = Boolean((bMatch && !bMatch.isFallback ? bMatch.noLimit : effM.noLimit) || effM.noLimit);
      const lim = formatModelLimits(effM);
      if (lim) {
        return {
          primary: lim,
          sub: effNoLimit ? 'No quota cap' : (bMatch?.displayName || 'Quota telemetry unmeasured'),
          tone: '',
        };
      }
      if (effNoLimit) {
        return { primary: 'Unmetered', sub: bMatch?.displayName || 'No hard cap', tone: '' };
      }
      return { primary: 'Quota unknown', sub: bMatch?.displayName || 'No quota telemetry', tone: '' };
    })();
    const costTitle = [dedupeCostParts(effM).join(' · '), formatModelLimits(effM), usageTip].filter(Boolean).join(' · ') || 'Limits & headroom';
    tdCost.dataset.cellSig = `${limitParts.primary}|${limitParts.sub}|${costTitle}`;
    const limitCell = document.createElement('div');
    limitCell.className = 'mobs-limit-cell mobs-cost-compact';
    limitCell.title = costTitle;
    if (limitParts.tone) {
      const primEl = document.createElement('span');
      primEl.className = `mobs-limit-primary ${limitParts.tone}`;
      primEl.textContent = limitParts.primary;
      limitCell.appendChild(primEl);
    } else {
      limitCell.textContent = limitParts.primary;
    }
    if (limitParts.sub) {
      const subEl = document.createElement('span');
      subEl.className = 'mobs-limit-sub';
      subEl.textContent = limitParts.sub;
      limitCell.appendChild(subEl);
    }
    tdCost.appendChild(limitCell);

    const tdToggle = document.createElement('td');
    tdToggle.className = 'mobs-td-toggle';
    tdToggle.dataset.cellSig = expanded ? '1' : '0';
    const expandBtn = document.createElement('button');
    expandBtn.type = 'button';
    expandBtn.className = 'imp-btn imp-btn-ghost imp-btn-sm mobs-expand-btn';
    expandBtn.setAttribute('aria-label', `${expanded ? 'Collapse' : 'Expand'} details for ${effM.id}`);
    expandBtn.title = expanded ? 'Collapse details' : 'Expand details';
    expandBtn.setAttribute('data-mobs-expand', rowOpenKey);
    expandBtn.setAttribute('aria-expanded', expanded ? 'true' : 'false');
    const chevTpl = expanded ? CHEV_SVG_OPEN : CHEV_SVG_CLOSED;
    if (chevTpl) expandBtn.appendChild(chevTpl.cloneNode(true));
    expandBtn.onclick = (evt: MouseEvent) => {
      evt.stopPropagation();
      setRowOpen(rowOpenKey, !expanded);
      if (expanded) {
        if (effM.id !== rowOpenKey) setRowOpen(effM.id, false);
        if (statusKey !== rowOpenKey) setRowOpen(statusKey, false);
      }
      rerenderCurrent();
    };
    tdToggle.appendChild(expandBtn);

    tr.append(
      tdStar,
      tdModel,
      tdQuota,
      tdUsage,
      tdCost,
      tdToggle,
    );

    const rows: HTMLTableRowElement[] = [tr];
    if (expanded) {
      const detTr = buildModelDetailRow(effM, bMatch, lanes, sparkCache, snap, statusKey, starred);
      if (isHidden) {
        detTr.classList.add('hidden');
        detTr.hidden = true;
      }
      detTr.dataset.rowSig = rowSig;
      rows.push(detTr);
    }
    return { statusKey: rowOpenKey, rows };
  }

  function buildFlatEmptyCard(): HTMLElement {
    const { resetModelFilters, rerenderCurrent } = D();
    return createStateCard({
      state: 'empty',
      title: 'No matching models',
      message: 'No models match the active filters or search query.',
      actionLabel: 'Reset Filters',
      onAction: () => {
        cancelPendingSearch();
        resetModelFilters();
        rerenderCurrent();
      },
    });
  }

  function buildModelTable(
    entries: ObsFlatRowEntry[],
    bucketByKey: Map<string, ObsQuotaBucket>,
    bucketById: Map<string, ObsQuotaBucket>,
    snap: ObsNormalizedSnapshot,
    rkey: string,
    sectionBucket?: ObsQuotaBucket,
    matchedByKey?: Map<string, ObsFlatRowEntry>,
  ): HTMLElement {
    const { uiState, toggleSortKey, resetModelFilters, rerenderCurrent } = D();
    const { mkBtn } = U();
    const wrap = I().el('div', { class: 'mobs-table-wrap', 'data-rkey': rkey });
    const table = document.createElement('table');
    table.className = 'mobs-table';

    const thead = document.createElement('thead');
    const primarySort = uiState.sortBy[0];
    thead.dataset.headSig = primarySort ? `${primarySort.key}:${primarySort.dir}` : 'none';
    const hdrTr = document.createElement('tr');
    const mkTh = (label: string, sortKey?: ObsSortKey, cls?: string, title?: string): HTMLTableCellElement => {
      const th = document.createElement('th');
      th.scope = 'col';
      if (cls) th.className = cls;
      if (title) th.title = title;
      if (!sortKey) {
        th.textContent = label;
        return th;
      }
      const isPrimary = primarySort?.key === sortKey;
      th.setAttribute('aria-sort', isPrimary ? (primarySort.dir === 'asc' ? 'ascending' : 'descending') : 'none');
      const arrow = isPrimary ? (primarySort.dir === 'asc' ? ' ↑' : ' ↓') : '';
      const btn = I().el(
        'button',
        {
          type: 'button',
          class: `mobs-th-btn${isPrimary ? ' is-sorted' : ''}`,
          'data-th-sort': sortKey,
          ...(title ? { title } : {}),
        },
        `${label}${arrow}`,
      );
      btn.onclick = () => {
        cancelPendingSearch();
        toggleSortKey(sortKey, true);
        rerenderCurrent();
      };
      th.appendChild(btn);
      return th;
    };

    const thStar = mkTh('★', undefined, 'mobs-th-star');
    thStar.setAttribute('aria-label', 'Starred');
    const thToggle = mkTh('', undefined, 'mobs-th-toggle');
    thToggle.setAttribute('aria-label', 'Details');
    hdrTr.append(
      thStar,
      mkTh('Model', 'name', 'mobs-th-model', 'Visible model ID (sorted lexicographically)'),
      mkTh('Quota & Status', 'quota', 'mobs-th-quota'),
      mkTh(
        'Usage (Mine / Total)',
        'usage',
        'mobs-th-usage',
        'Paired Mine / Total requests, ITPS/OTPS rates, and 24h tokens on matching windows.',
      ),
      mkTh('Limits & Headroom', undefined, 'mobs-th-cost', 'Quota headroom, guardrail share cap, or cost/context limits'),
      thToggle,
    );
    thead.appendChild(hdrTr);

    const tbody = document.createElement('tbody');
    const flatApi = rkey === 'flat-table' ? getFlatBridge() : undefined;
    let visibleCount = 0;

    if (entries.length === 0 && !matchedByKey) {
      const emptyTr = document.createElement('tr');
      const td = document.createElement('td');
      td.colSpan = 6;
      td.className = 'mobs-muted mobs-empty-td';
      const hasFilters = uiState.selectedChips.length > 0 || Boolean(uiState.query.trim());
      const msg = I().el(
        'div',
        { class: 'mobs-chip-row' },
        I().el(
          'span',
          {},
          hasFilters
            ? 'No models match the active filters in this bucket. Clear filters or switch back to All to inspect every model.'
            : 'No models mapped to this quota bucket yet. Click Refresh to discover models.',
        ),
        hasFilters
          ? mkBtn('Reset Filters', () => {
              cancelPendingSearch();
              resetModelFilters();
              rerenderCurrent();
            }, 'mobs-btn mobs-btn-xs')
          : null,
      );
      td.appendChild(msg);
      emptyTr.appendChild(td);
      tbody.appendChild(emptyTr);
    } else {
      const sparkCache = new Map<string, SVGSVGElement>();
      const existingFlatBody =
        rkey === 'flat-table'
          ? uiState.lastMount?.body?.querySelector<HTMLTableSectionElement>('[data-rkey="flat-table"] > table.mobs-table > tbody') || null
          : null;
      const existingRowsByKey = existingFlatBody ? new Map<string, HTMLTableRowElement>() : null;
      if (existingFlatBody && existingRowsByKey) {
        for (const tr of Array.from(existingFlatBody.children)) {
          if (tr instanceof HTMLTableRowElement) {
            const trKey = tr.getAttribute('data-rkey');
            if (trKey) existingRowsByKey.set(trKey, tr);
          }
        }
      }
      const isMidChunk = existingFlatBody?.dataset.mobsChunking === '1';
      const canChunkFlat =
        rkey === 'flat-table' &&
        entries.length > 14 &&
        typeof window !== 'undefined' &&
        typeof requestAnimationFrame === 'function' &&
        (!existingFlatBody || isMidChunk);
      const syncLimit = canChunkFlat ? 8 : entries.length;
      const deferred: Array<{ effEntry: ObsFlatRowEntry; isHidden: boolean }> = [];
      let builtSyncCount = 0;

      for (let ei = 0; ei < entries.length; ei += 1) {
        const entry = entries[ei];
        const rk = flatApi ? flatApi.computeFlatRowKey(entry) : '';
        const matchedEntry = matchedByKey ? matchedByKey.get(rk) : entry;
        const isHidden = Boolean(matchedByKey && !matchedEntry);
        const effEntry = matchedEntry || entry;
        if (!isHidden) {
          visibleCount += 1;
          const rowKey = rk || effEntry.model.id;
          rowKeyToModelId.set(rowKey, effEntry.model.id);
          uiState.visibleRowKeys.push(rowKey);
        }
        if (existingRowsByKey && deferred.length === 0) {
          const meta = resolveModelRowMeta(effEntry, bucketByKey, bucketById, snap, sectionBucket);
          const prevTr = existingRowsByKey.get(`m:${meta.statusKey}`);
          const prevDet = meta.expanded ? existingRowsByKey.get(`md:${meta.statusKey}`) : undefined;
          const hasDetMismatch = meta.expanded
            ? !prevDet || prevDet.dataset.rowSig !== meta.rowSig || prevDet.hidden !== isHidden
            : existingRowsByKey.has(`md:${meta.statusKey}`);
          if (
            prevTr &&
            prevTr.dataset.rowSig === meta.rowSig &&
            prevTr.hidden === isHidden &&
            !hasDetMismatch
          ) {
            const stub = document.createElement('tr');
            stub.setAttribute('data-rkey', `m:${meta.statusKey}`);
            stub.dataset.rowSig = meta.rowSig;
            stub.dataset.reuseExisting = '1';
            tbody.appendChild(stub);
            if (meta.expanded) {
              const detStub = document.createElement('tr');
              detStub.setAttribute('data-rkey', `md:${meta.statusKey}`);
              detStub.dataset.rowSig = meta.rowSig;
              detStub.dataset.reuseExisting = '1';
              tbody.appendChild(detStub);
            }
            continue;
          }
        }
        if (deferred.length > 0) {
          deferred.push({ effEntry, isHidden });
          continue;
        }
        if (builtSyncCount < syncLimit) {
          const built = buildModelTableRows(effEntry, bucketByKey, bucketById, snap, sparkCache, sectionBucket, isHidden);
          for (const row of built.rows) tbody.appendChild(row);
          builtSyncCount += 1;
        } else {
          deferred.push({ effEntry, isHidden });
        }
      }

      if (deferred.length > 0) {
        const startFlatChunker = (targetBody: HTMLTableSectionElement) => {
          cancelFlatChunkRender(targetBody);
          targetBody.dataset.mobsChunking = '1';
          targetBody.style.minHeight = visibleCount > 0 ? `${Math.min(visibleCount, 24) * 54}px` : '';
          let offset = 0;
          let rafId = 0;
          let cancelled = false;
          const cancelFn = () => {
            cancelled = true;
            if (rafId) cancelAnimationFrame(rafId);
            rafId = 0;
            delete targetBody.dataset.mobsChunking;
            targetBody.style.minHeight = '';
            if (flatChunkCancelByTbody.get(targetBody) === cancelFn) {
              flatChunkCancelByTbody.delete(targetBody);
            }
          };
          flatChunkCancelByTbody.set(targetBody, cancelFn);
          const step = () => {
            rafId = 0;
            if (cancelled || !targetBody.isConnected) {
              if (flatChunkCancelByTbody.get(targetBody) === cancelFn) flatChunkCancelByTbody.delete(targetBody);
              delete targetBody.dataset.mobsChunking;
              targetBody.style.minHeight = '';
              return;
            }
            const tStart = performance.now();
            const frag = document.createDocumentFragment();
            let count = 0;
            while (offset < deferred.length && (count < 10 || (count < 16 && performance.now() - tStart < 3.5))) {
              const item = deferred[offset++];
              const built = buildModelTableRows(item.effEntry, bucketByKey, bucketById, snap, sparkCache, sectionBucket, item.isHidden);
              for (const row of built.rows) frag.appendChild(row);
              count += 1;
            }
            if (frag.childNodes.length) targetBody.appendChild(frag);
            if (offset < deferred.length) {
              rafId = requestAnimationFrame(step);
            } else {
              if (flatChunkCancelByTbody.get(targetBody) === cancelFn) flatChunkCancelByTbody.delete(targetBody);
              delete targetBody.dataset.mobsChunking;
              targetBody.style.minHeight = '';
            }
          };
          // Yield the initial transition paint frame (rAF1) before appending deferred rows.
          rafId = requestAnimationFrame(() => {
            if (!cancelled && targetBody.isConnected) {
              rafId = requestAnimationFrame(step);
            } else {
              cancelFn();
            }
          });
        };
        if (existingFlatBody) {
          deferredChunkStarterByTbody.set(tbody, startFlatChunker);
        } else {
          startFlatChunker(tbody);
        }
      }
    }
    table.append(thead, tbody);
    if (rkey === 'flat-table') {
      const hasAnyVisible = visibleCount > 0;
      if (!hasAnyVisible) {
        table.classList.add('hidden');
        table.hidden = true;
      }
      const emptyBox = I().el('div', {
        class: `mobs-flat-empty${hasAnyVisible ? ' hidden' : ''}`,
        'data-rkey': 'flat-empty',
      }, buildFlatEmptyCard());
      if (hasAnyVisible) emptyBox.hidden = true;
      wrap.append(table, emptyBox);
    } else {
      wrap.appendChild(table);
    }
    return wrap;
  }

  function buildBucketStrip(
    b: ObsQuotaBucket,
    pct: number | null,
    fillColor: string,
    spark: SVGSVGElement,
    sampleCount: number,
  ): HTMLElement {
    const { fmtCompact, fmtPct, fmtResetText } = D();
    const strip = I().el('div', { class: 'mobs-bucket-strip' });
    const isSharedScope = b.sheddable || (b.sharingScope || '').toLowerCase().includes('shared');
    const meterLabel = b.noLimit
      ? (isSharedScope
        ? 'Unmetered · Shared / Sheddable (no per-user cap; backend may throttle)'
        : 'Unmetered (no per-user cap; subject to backend limits)')
      : pct != null
        ? `${fmtPct(b.usedPct ?? 100 - pct, 1)} used · ${fmtPct(pct, 1)} remaining`
        : 'Quota headroom unmeasured';
    const unitsBit =
      b.capacity != null && b.usedUnitsEst != null
        ? ` (${fmtCompact(b.usedUnitsEst)} / ${fmtCompact(b.capacity)} ${b.capacityUnit || 'units'})`
        : b.capacity != null
          ? ` (cap ${fmtCompact(b.capacity)} ${b.capacityUnit || ''}/${b.window || '-'})`
          : '';
    const resetStr = fmtResetText(b);
    const rateBit = [
      b.burnPctPerHr != null ? `burn ${b.burnPctPerHr.toFixed(1)}%/hr` : '',
      b.deltaPct != null ? `Δ ${b.deltaPct >= 0 ? '+' : ''}${b.deltaPct.toFixed(1)}%` : '',
      resetStr !== '—' ? resetStr : '',
    ].filter(Boolean).join(' · ');

    const barScale = pct != null ? Math.max(0.02, Math.min(1, pct / 100)) : 0;
    const meter = I().el(
      'div',
      { class: 'mobs-bucket-strip-meter' },
      I().el('div', { class: 'mobs-bucket-meter-hdr' }, I().el('strong', { class: 'imp-num' }, `${meterLabel}${unitsBit}`), I().el('span', { class: 'mobs-muted imp-num' }, rateBit)),
      pct != null ? I().el('div', { class: 'mobs-bar-wrap' }, I().el('span', { class: 'mobs-bar-fill', style: `transform: scaleX(${barScale.toFixed(3)}); background: ${fillColor}` })) : null,
    );
    const sparkBox = I().el(
      'div',
      { class: 'mobs-spark-wrap' },
      spark,
      I().el('span', { class: 'mobs-spark-cap imp-num' }, sampleCount ? `24h remaining % (${sampleCount})` : 'No 24h history'),
    );
    strip.appendChild(I().el('div', { class: 'mobs-bucket-strip-top' }, meter, sparkBox));

    const metaBits: string[] = [];
    if (b.provider) metaBits.push(`Backend: ${b.surface ? `${b.provider}:${b.surface}` : b.provider}`);
    if (b.sharingScope) metaBits.push(`Scope: ${b.sharingScope}`);
    if (b.aggregateRpm != null) {
      const shedTxt = b.aggregateThrottlePct ? ` · ${b.aggregateThrottlePct.toFixed(2)}% cap-429` : '';
      metaBits.push(`${D().formatUsageLine({ scope: 'All', window: '1h', requests: b.aggregateReqs1h ?? 0, rpm: b.aggregateRpm })}${shedTxt}`);
    }
    if (metaBits.length || b.rules.length) {
      const rulesEl = I().el('div', { class: 'mobs-bucket-rules' });
      for (const mb of metaBits) rulesEl.appendChild(I().el('span', {}, mb));
      for (const r of b.rules) rulesEl.appendChild(I().el('span', {}, `• ${r}`));
      strip.appendChild(rulesEl);
    }
    return strip;
  }

  function buildSkeletonSection(): HTMLElement {
    const wrap = I().el('div', { class: 'mobs-skeleton-wrap', 'data-rkey': 'skeleton' });
    wrap.append(
      createSkeleton({ variant: 'kv', lines: 3 }),
      createSkeleton({ variant: 'list', lines: 5 }),
    );
    return wrap;
  }

  function buildSectionCard(grp: ObsModelGroup, snap: ObsNormalizedSnapshot): HTMLElement {
    const { uiState, setBucketOpen, fmtResetText, isIssueStatus, barColor } = D();
    const { mkStatus, renderSparklineSvg } = U();
    if (grp.key === '__skeleton__') {
      return buildSkeletonSection();
    }
    const bucketByKey = new Map(snap.buckets.map((b) => [b.bucketKey, b]));
    const bucketById = new Map<string, ObsQuotaBucket>();
    for (const b of snap.buckets) if (b.bucketId && !bucketById.has(b.bucketId)) bucketById.set(b.bucketId, b);

    if (grp.key === '__flat__') {
      const flatApi = getFlatBridge();
      if (flatApi) {
        const { allEntries, matchedByKey } = flatApi.getFlatTableModel(snap);
        return buildModelTable(allEntries, bucketByKey, bucketById, snap, 'flat-table', undefined, matchedByKey);
      }
      const entries: ObsFlatRowEntry[] =
        grp.entries || grp.models.map((m) => ({ model: m, bucket: grp.bucket || undefined }));
      return buildModelTable(entries, bucketByKey, bucketById, snap, 'flat-table');
    }

    const entries: ObsFlatRowEntry[] =
      grp.entries || grp.models.map((m) => ({ model: m, bucket: grp.bucket || undefined }));

    const b = grp.bucket;
    const models = grp.models;
    const det = document.createElement('details');
    const scopeCls = b ? (b.sharingScope === 'shared' ? 'is-shared' : b.sharingScope === 'isolated' || b.noLimit ? 'is-iso' : '') : '';
    det.className = `mobs-bucket ${scopeCls}`.trim();
    det.setAttribute('data-rkey', `b:${grp.key}`);
    det.dataset.bucketKey = grp.key;

    const liveCnt = models.filter((m) => m.status.toLowerCase() === 'live' && m.available).length;
    const issueCnt = models.filter((m) => isIssueStatus(m, snap.nowMs)).length;

    const desiredOpen = Boolean(uiState.bucketOpen.get(grp.key));
    det.dataset.syncedOpen = desiredOpen ? '1' : '0';
    det.dataset.syncedRev = String(uiState.bucketOpenRev);
    if (desiredOpen) det.open = true;
    det.ontoggle = (evt: Event) => {
      const el = evt.currentTarget;
      if (!(el instanceof HTMLDetailsElement) || !el.isConnected) return;
      const isOpen = el.open;
      const openFlag = isOpen ? '1' : '0';
      if (el.dataset.syncedOpen === openFlag) return;
      el.dataset.syncedOpen = openFlag;
      setBucketOpen(grp.key, isOpen, { persist: true, bumpRev: false });
    };

    const modelPlural = `${models.length} ${models.length === 1 ? 'model' : 'models'}`;
    const countSummary = `${modelPlural} · ${liveCnt} live${issueCnt ? ` · ${issueCnt} issues` : ''}`;
    let grpMine1h = 0;
    let grpMine24h = 0;
    let grpMax5xx = 0;
    const seenGroupModels = new Set<string>();
    for (const ent of entries) {
      const em = ent.model;
      if (!seenGroupModels.has(em.id)) {
        seenGroupModels.add(em.id);
        grpMine1h += em.myUsage?.w1h.requests ?? 0;
        grpMine24h += D().resolveLocalUsage(em, snap).requests;
        grpMax5xx = Math.max(grpMax5xx, D().effectiveDisjoint5xxPct(em));
      }
    }
    const groupUsageSpan = (!b || b.isFallback)
      ? I().el(
          'span',
          { class: 'mobs-muted imp-num', 'data-mobs-group-usage': '1' },
          D().formatUsageSubtotal({ mine1hReqs: grpMine1h, mine24hReqs: grpMine24h }),
        )
      : null;
    const group5xxBadge = grpMax5xx >= 1.0
      ? mkStatus(`${Math.round(grpMax5xx)}% 5xx`, 'mobs-status is-bad')
      : null;
    const headLeft = I().el(
      'div',
      { class: 'mobs-bucket-title' },
      I().el('span', { class: 'mobs-bucket-chev' }, '▶'),
      I().el('strong', {}, grp.title),
      grp.subtitle ? mkChip(grp.subtitle) : null,
      mkStatus(countSummary, 'mobs-status', '', false),
      groupUsageSpan,
      group5xxBadge,
      b && !b.isFallback ? mkStatus(b.sharingScope, b.sharingScope === 'shared' ? 'mobs-status is-warn' : 'mobs-status is-live') : null,
    );

    const headRight = I().el('div', { class: 'mobs-bucket-rem' });
    let spark: SVGSVGElement | null = null;
    let pct: number | null = null;
    let fillColor = 'var(--muted)';
    let samples: ObsQuotaSample[] = [];
    if (b) {
      pct = b.noLimit ? 100 : b.remainingPct;
      fillColor = barColor(pct, b.noLimit);
      samples = uiState.historyByBucket.get(b.bucketKey) || [];
      spark = renderSparklineSvg(samples, pct, b.noLimit);
      appendQuotaHeadroom(
        headRight,
        pct,
        b.noLimit,
        fillColor,
        b.isFallback ? 'Unbucketed' : 'Unmeasured',
        formatQuotaHeadline(b, b.noLimit),
      );
      const resetTxt = fmtResetText(b);
      if (resetTxt !== '—' && !b.noLimit) headRight.appendChild(I().el('span', { class: 'mobs-muted imp-num' }, resetTxt));
      headRight.appendChild(spark.cloneNode(true));
    } else {
      headRight.appendChild(I().el('span', { class: 'mobs-muted imp-num' }, modelPlural));
    }

    const sumEl = I().el('summary', { class: 'mobs-bucket-head' }, headLeft, headRight);
    sumEl.dataset.sumSig = `${grp.title}|${countSummary}|${b?.sharingScope || ''}|${pct ?? ''}|${samples.length}`;

    const body = I().el('div', { class: 'mobs-bucket-body' });
    if (b && !b.isFallback && spark) {
      const stripEl = buildBucketStrip(b, pct, fillColor, spark, samples.length);
      stripEl.dataset.stripSig = `${b.bucketKey}|${pct ?? ''}|${b.usedUnitsEst ?? ''}|${b.resetInMs ?? ''}|${samples.length}|${b.aggregateRpm ?? ''}`;
      body.appendChild(stripEl);
    }
    const sectionBucket = b && !b.isFallback ? b : undefined;
    body.appendChild(buildModelTable(entries, bucketByKey, bucketById, snap, `tbl:${grp.key}`, sectionBucket));
    det.append(sumEl, body);
    return det;
  }

  function syncOptionalAttr(target: Element, source: Element, name: string): void {
    if (source.hasAttribute(name)) {
      const val = source.getAttribute(name)!;
      if (target.getAttribute(name) !== val) target.setAttribute(name, val);
    } else if (target.hasAttribute(name)) {
      target.removeAttribute(name);
    }
  }

  function patchSummaryRowInPlace(pr: HTMLTableRowElement, nr: HTMLTableRowElement): void {
    if (pr.className !== nr.className) pr.className = nr.className;
    if (pr.hidden !== nr.hidden) pr.hidden = nr.hidden;
    pr.onclick = nr.onclick;
    syncOptionalAttr(pr, nr, 'data-expanded');
    syncOptionalAttr(pr, nr, 'data-selected');
    syncOptionalAttr(pr, nr, 'aria-selected');

    const prevSig = pr.dataset.rowSig;
    const nextSig = nr.dataset.rowSig;
    if (prevSig && nextSig && prevSig === nextSig) {
      return;
    }
    if (
      pr.classList.contains('mobs-model-row') &&
      nr.classList.contains('mobs-model-row') &&
      pr.children.length === 6 &&
      nr.children.length === 6
    ) {
      const pCells = Array.from(pr.children) as HTMLElement[];
      const nCells = Array.from(nr.children) as HTMLElement[];
      for (let ci = 0; ci < 6; ci++) {
        const pc = pCells[ci];
        const nc = nCells[ci];
        if (!pc || !nc) continue;
        const pCellSig = pc.dataset.cellSig;
        const nCellSig = nc.dataset.cellSig;
        if (!pCellSig || !nCellSig || pCellSig !== nCellSig) {
          pr.replaceChild(nc, pc);
        }
      }
      pr.dataset.rowSig = nextSig || '';
      return;
    }
    pr.dataset.rowSig = nextSig || '';
    pr.replaceChildren(...Array.from(nr.childNodes));
  }

  function updateToolbarControlsInPlace(root: HTMLElement, snap?: ObsNormalizedSnapshot): void {
    const { uiState } = D();
    const oldBar = root.querySelector<HTMLElement>('[data-rkey="toolbar"]');
    if (!oldBar) return;

    const fb = oldBar.querySelector<HTMLElement & { config?: ImpFilterBarConfig; setResultCount?: (n: number) => void }>('[data-mobs-filter-bar="1"]');
    const visModels = countVisibleUniqueModels(uiState.visibleRowKeys, uiState.totalModels);
    if (fb) {
      if (snap) {
        const nextCfg = buildModelFilterBarConfig(snap);
        fb.config = nextCfg;
        fb.dataset.mobsFbSig = filterBarConfigSig(nextCfg);
      } else {
        fb.setResultCount?.(visModels);
        if (fb.config) {
          const nextCfg = {
            ...fb.config,
            chips: buildModelFilterChips(),
            selectedChips: [...uiState.selectedChips],
            resultCount: visModels,
          };
          fb.config = nextCfg;
          fb.dataset.mobsFbSig = filterBarConfigSig(nextCfg);
        }
      }
    }

    const shell = oldBar.querySelector<HTMLElement>('.mobs-filter-shell');
    if (shell) {
      const mobToggle = shell.querySelector<HTMLElement>('[data-mobs-filters-toggle="1"]');
      if (mobToggle) syncMobileFiltersToggleBtn(mobToggle);
      const existingToggle = shell.querySelector<HTMLElement>('[data-mobs-toggle-all="1"]');
      const nextToggle = buildToggleAllToolbarBtn();
      if (!nextToggle && existingToggle) existingToggle.remove();
      else if (nextToggle && !existingToggle) shell.appendChild(nextToggle);
      else if (nextToggle && existingToggle && existingToggle.textContent !== nextToggle.textContent) {
        shell.replaceChild(nextToggle, existingToggle);
      }
    }
  }

  function applyFlatFilterInPlace(snap: ObsNormalizedSnapshot): boolean {
    const { uiState, isStarredModel } = D();
    if (!(uiState.groupBy.length === 1 && uiState.groupBy[0] === 'flat')) return false;
    const mount = uiState.lastMount;
    const root = mount?.body?.firstElementChild;
    if (!(root instanceof HTMLElement)) return false;
    const flatWrap = root.querySelector<HTMLElement>('[data-rkey="flat-table"]');
    if (!flatWrap) return false;
    const table = flatWrap.querySelector<HTMLTableElement>(':scope > table.mobs-table');
    const emptyBox = flatWrap.querySelector<HTMLElement>(':scope > [data-rkey="flat-empty"]');
    const tbody = table?.querySelector('tbody');
    if (!table || !tbody || !emptyBox) return false;

    const flatApi = getFlatBridge();
    if (!flatApi) return false;

    const { allEntries, matchedByKey } = flatApi.getFlatTableModel(snap);
    const existingCount = tbody.querySelectorAll(':scope > tr.mobs-model-row').length;
    if (existingCount !== allEntries.length) return false;

    const bucketByKey = new Map(snap.buckets.map((b) => [b.bucketKey, b]));
    const bucketById = new Map<string, ObsQuotaBucket>();
    for (const b of snap.buckets) if (b.bucketId && !bucketById.has(b.bucketId)) bucketById.set(b.bucketId, b);
    const sparkCache = new Map<string, SVGSVGElement>();

    const visibleKeys: string[] = [];
    const rows = Array.from(tbody.children).filter((n): n is HTMLTableRowElement => n instanceof HTMLTableRowElement);
    for (let i = 0; i < rows.length; i++) {
      const tr = rows[i];
      const rk = tr.getAttribute('data-rkey') || '';
      if (!rk.startsWith('m:')) continue;
      const statusKey = rk.slice(2);
      const matchedEntry = matchedByKey.get(statusKey);
      const shouldHide = !matchedEntry;
      const nextSibling = rows[i + 1];
      const detailTr =
        nextSibling && nextSibling.getAttribute('data-rkey') === `md:${statusKey}` ? nextSibling : null;

      if (shouldHide) {
        if (!tr.classList.contains('hidden')) tr.classList.add('hidden');
        if (!tr.hidden) tr.hidden = true;
        if (detailTr) {
          if (!detailTr.classList.contains('hidden')) detailTr.classList.add('hidden');
          if (!detailTr.hidden) detailTr.hidden = true;
        }
      } else {
        rowKeyToModelId.set(statusKey, matchedEntry.model.id);
        visibleKeys.push(statusKey);
        if (tr.classList.contains('hidden')) tr.classList.remove('hidden');
        if (tr.hidden) tr.hidden = false;

        const effM = matchedEntry.model;
        const bMatch = matchedEntry.bucket || D().resolveBucketForModel(effM, bucketByKey, bucketById);
        const lanes = matchedEntry.lanes || [];
        const expanded = uiState.rowOpen.has(statusKey);
        const starred = isStarredModel(effM.id);
        const isSelected = D().resolveSelectedModelId(snap) === effM.id;
        const nextRowSig = computeModelRowSig(effM, bMatch, lanes, starred, expanded, lanes.length > 1, snap, isSelected, uiState.historyRev);

        if (tr.dataset.rowSig !== nextRowSig) {
          const rebuilt = buildModelTableRows(matchedEntry, bucketByKey, bucketById, snap, sparkCache, undefined, false);
          patchSummaryRowInPlace(tr, rebuilt.rows[0]);
          if (detailTr && rebuilt.rows[1]) {
            patchSummaryRowInPlace(detailTr, rebuilt.rows[1]);
          }
        } else if (detailTr) {
          if (detailTr.classList.contains('hidden')) detailTr.classList.remove('hidden');
          if (detailTr.hidden) detailTr.hidden = false;
        }
      }
    }

    uiState.visibleRowKeys = visibleKeys;
    const hasVisible = visibleKeys.length > 0;
    table.classList.toggle('hidden', !hasVisible);
    table.hidden = !hasVisible;
    emptyBox.classList.toggle('hidden', hasVisible);
    emptyBox.hidden = hasVisible;

    const oldBar = root.querySelector<HTMLElement>('[data-rkey="toolbar"]');
    if (oldBar) {
      const prevCue = oldBar.querySelector<HTMLElement>('[data-mobs-out-of-filter="1"]');
      const nextCue = buildOutOfFilterCue(snap);
      if (prevCue && !nextCue) prevCue.remove();
      else if (!prevCue && nextCue) oldBar.appendChild(nextCue);
      else if (prevCue && nextCue && prevCue.textContent !== nextCue.textContent) oldBar.replaceChild(nextCue, prevCue);
    }

    updateToolbarControlsInPlace(root, snap);
    root.dataset.mobsFilterInPlaceRev = String((Number(root.dataset.mobsFilterInPlaceRev || '0') || 0) + 1);
    return true;
  }

  function reconcileTableElement(oldWrap: HTMLElement, nextWrap: HTMLElement): void {
    const oldTable = oldWrap.querySelector<HTMLTableElement>(':scope > table.mobs-table');
    const nextTable = nextWrap.querySelector<HTMLTableElement>(':scope > table.mobs-table');
    if (!oldTable || !nextTable) {
      oldWrap.replaceChildren(...Array.from(nextWrap.childNodes));
      return;
    }

    if (oldTable.className !== nextTable.className) oldTable.className = nextTable.className;
    if (oldTable.hidden !== nextTable.hidden) oldTable.hidden = nextTable.hidden;

    const oldEmpty = oldWrap.querySelector<HTMLElement>(':scope > [data-rkey="flat-empty"]');
    const nextEmpty = nextWrap.querySelector<HTMLElement>(':scope > [data-rkey="flat-empty"]');
    if (oldEmpty && nextEmpty) {
      if (oldEmpty.className !== nextEmpty.className) oldEmpty.className = nextEmpty.className;
      if (oldEmpty.hidden !== nextEmpty.hidden) oldEmpty.hidden = nextEmpty.hidden;
    } else if (nextEmpty && !oldEmpty) {
      oldWrap.appendChild(nextEmpty);
    } else if (oldEmpty && !nextEmpty) {
      oldEmpty.remove();
    }

    const oldHead = oldTable.querySelector('thead');
    const nextHead = nextTable.querySelector('thead');
    if (oldHead && nextHead && oldHead.dataset.headSig !== nextHead.dataset.headSig) {
      oldTable.replaceChild(nextHead, oldHead);
    }

    const oldBody = oldTable.querySelector('tbody');
    const nextBody = nextTable.querySelector('tbody');
    if (!oldBody || !nextBody) {
      if (nextBody) oldTable.appendChild(nextBody);
      return;
    }
    if (oldBody.dataset.mobsChunking === '1') {
      cancelFlatChunkRender(oldBody);
    }

    const active = document.activeElement;
    const focusedStarId =
      active instanceof HTMLElement && oldBody.contains(active) ? active.getAttribute('data-mobs-star') : null;
    const focusedExpandKey =
      active instanceof HTMLElement && oldBody.contains(active) ? active.getAttribute('data-mobs-expand') : null;

    const oldRows = new Map<string, HTMLTableRowElement>();
    for (const tr of Array.from(oldBody.children)) {
      if (tr instanceof HTMLTableRowElement) {
        const rk = tr.getAttribute('data-rkey');
        if (rk) oldRows.set(rk, tr);
      }
    }
    const nextRows = Array.from(nextBody.children).filter((n): n is HTMLTableRowElement => n instanceof HTMLTableRowElement);
    const keepKeys = new Set<string>();
    nextRows.forEach((nr, ni) => {
      const rk = nr.getAttribute('data-rkey');
      if (rk) keepKeys.add(rk);
      const pr = rk ? oldRows.get(rk) : undefined;
      if (pr) {
        if (nr.dataset.reuseExisting !== '1') {
          patchSummaryRowInPlace(pr, nr);
        }
        if (oldBody.children[ni] !== pr) oldBody.insertBefore(pr, oldBody.children[ni] || null);
      } else {
        oldBody.insertBefore(nr, oldBody.children[ni] || null);
      }
    });
    for (const tr of Array.from(oldBody.children)) {
      if (tr instanceof HTMLTableRowElement) {
        const rk = tr.getAttribute('data-rkey') || '';
        if (!rk || !keepKeys.has(rk)) tr.remove();
      }
    }
    const deferredStarter = deferredChunkStarterByTbody.get(nextBody);
    if (deferredStarter) {
      deferredChunkStarterByTbody.delete(nextBody);
      deferredStarter(oldBody);
    }
    if (focusedStarId) {
      const btn = oldBody.querySelector<HTMLButtonElement>(`[data-mobs-star="${CSS.escape(focusedStarId)}"]`);
      if (btn && document.activeElement !== btn) btn.focus({ preventScroll: true });
    } else if (focusedExpandKey) {
      const btn = oldBody.querySelector<HTMLButtonElement>(`[data-mobs-expand="${CSS.escape(focusedExpandKey)}"]`);
      if (btn && document.activeElement !== btn) btn.focus({ preventScroll: true });
    }
  }

  function reconcileBucketsWrap(oldWrap: HTMLElement, sec: HTMLElement): void {
    const { setBucketOpen } = D();
    const nextChildren = Array.from(sec.children);
    if (!nextChildren.some((c) => c instanceof HTMLElement && Boolean(c.getAttribute('data-rkey')))) {
      oldWrap.replaceChildren(...nextChildren);
      return;
    }
    const oldMap = new Map<string, HTMLElement>();
    for (const ch of Array.from(oldWrap.children)) {
      if (ch instanceof HTMLElement && ch.getAttribute('data-rkey')) oldMap.set(ch.getAttribute('data-rkey')!, ch);
    }
    nextChildren.forEach((nc, ni) => {
      if (!(nc instanceof HTMLElement)) return;
      const bk = nc.getAttribute('data-rkey');
      const prevB = bk ? oldMap.get(bk) : undefined;
      if (prevB && bk === 'flat-table') {
        reconcileTableElement(prevB, nc);
        if (oldWrap.children[ni] !== prevB) oldWrap.insertBefore(prevB, oldWrap.children[ni] || null);
      } else if (prevB && bk === 'skeleton') {
        if (oldWrap.children[ni] !== prevB) oldWrap.insertBefore(prevB, oldWrap.children[ni] || null);
      } else if (prevB && prevB instanceof HTMLDetailsElement && nc instanceof HTMLDetailsElement) {
        if (prevB.className !== nc.className) prevB.className = nc.className;
        if (prevB.dataset.syncedRev !== nc.dataset.syncedRev) {
          if (prevB.open !== nc.open) prevB.open = nc.open;
        } else if (prevB.open !== nc.open) {
          const grpKey = nc.dataset.bucketKey || prevB.dataset.bucketKey || '';
          if (grpKey) setBucketOpen(grpKey, prevB.open, { persist: true, bumpRev: false });
        }
        const nextBucketKey = nc.dataset.bucketKey || '';
        const nextSyncedRev = nc.dataset.syncedRev || '';
        const nextSyncedOpen = prevB.open ? '1' : '0';
        if (prevB.dataset.bucketKey !== nextBucketKey) prevB.dataset.bucketKey = nextBucketKey;
        if (prevB.dataset.syncedRev !== nextSyncedRev) prevB.dataset.syncedRev = nextSyncedRev;
        if (prevB.dataset.syncedOpen !== nextSyncedOpen) prevB.dataset.syncedOpen = nextSyncedOpen;
        prevB.ontoggle = nc.ontoggle;
        nc.ontoggle = null;
        const nextSum = nc.querySelector<HTMLElement>(':scope > summary');
        const prevSum = prevB.querySelector<HTMLElement>(':scope > summary');
        if (nextSum && prevSum && prevSum.dataset.sumSig !== nextSum.dataset.sumSig) {
          prevB.replaceChild(nextSum, prevSum);
        }
        const nextBody = nc.querySelector(':scope > .mobs-bucket-body');
        const prevBody = prevB.querySelector(':scope > .mobs-bucket-body');
        if (nextBody && prevBody) {
          const prevStrip = prevBody.querySelector<HTMLElement>(':scope > .mobs-bucket-strip');
          const nextStrip = nextBody.querySelector<HTMLElement>(':scope > .mobs-bucket-strip');
          if (prevStrip && nextStrip) {
            if (prevStrip.dataset.stripSig !== nextStrip.dataset.stripSig) {
              prevBody.replaceChild(nextStrip, prevStrip);
            }
          } else if (nextStrip && !prevStrip) {
            prevBody.insertBefore(nextStrip, prevBody.firstChild);
          } else if (prevStrip && !nextStrip) {
            prevStrip.remove();
          }
          const prevTbl = prevBody.querySelector<HTMLElement>(':scope > .mobs-table-wrap');
          const nextTbl = nextBody.querySelector<HTMLElement>(':scope > .mobs-table-wrap');
          if (prevTbl && nextTbl) {
            reconcileTableElement(prevTbl, nextTbl);
          } else {
            prevB.replaceChild(nextBody, prevBody);
          }
        }
        if (oldWrap.children[ni] !== prevB) oldWrap.insertBefore(prevB, oldWrap.children[ni] || null);
      } else {
        oldWrap.insertBefore(nc, oldWrap.children[ni] || null);
      }
    });
    const keepKeys = new Set(nextChildren.filter((c): c is HTMLElement => c instanceof HTMLElement && Boolean(c.getAttribute('data-rkey'))).map((c) => c.getAttribute('data-rkey')!));
    for (const ch of Array.from(oldWrap.children)) {
      if (ch instanceof HTMLElement && !keepKeys.has(ch.getAttribute('data-rkey') || '')) ch.remove();
    }
  }

  function filterBarConfigSig(cfg: ImpFilterBarConfig): string {
    return JSON.stringify({
      query: cfg.query,
      placeholder: cfg.placeholder,
      resultCount: cfg.resultCount,
      groupId: cfg.groupId,
      groupOptions: cfg.groupOptions,
      sortId: cfg.sortId,
      sortOptions: cfg.sortOptions,
      chips: cfg.chips,
      selectedChips: cfg.selectedChips,
      facets: cfg.facets,
      className: cfg.className,
    });
  }

  function reconcileToolbar(oldBar: HTMLElement, toolbarEl: HTMLElement): void {
    const nextMobileFiltersOpen = toolbarEl.dataset.mobileFiltersOpen || '0';
    if (oldBar.dataset.mobileFiltersOpen !== nextMobileFiltersOpen) {
      oldBar.dataset.mobileFiltersOpen = nextMobileFiltersOpen;
    }
    const oldFb = oldBar.querySelector<HTMLElement & { config?: ImpFilterBarConfig }>('[data-mobs-filter-bar="1"]');
    const nextFb = toolbarEl.querySelector<HTMLElement & { config?: ImpFilterBarConfig }>('[data-mobs-filter-bar="1"]');
    if (oldFb && nextFb && nextFb.config) {
      const nextCfgSig = filterBarConfigSig(nextFb.config);
      if (oldFb.dataset.mobsFbSig !== nextCfgSig) {
        oldFb.dataset.mobsFbSig = nextCfgSig;
        oldFb.config = nextFb.config;
      }
    }

    const oldShell = oldBar.querySelector<HTMLElement>('.mobs-filter-shell');
    const nextShell = toolbarEl.querySelector<HTMLElement>('.mobs-filter-shell');
    if (oldShell && nextShell) {
      const oldMob = oldShell.querySelector<HTMLButtonElement>('[data-mobs-filters-toggle="1"]');
      const nextMob = nextShell.querySelector<HTMLButtonElement>('[data-mobs-filters-toggle="1"]');
      if (oldMob && nextMob) {
        if (oldMob.textContent !== nextMob.textContent) oldMob.textContent = nextMob.textContent;
        if (oldMob.className !== nextMob.className) oldMob.className = nextMob.className;
        const nextExp = nextMob.getAttribute('aria-expanded') || 'false';
        if (oldMob.getAttribute('aria-expanded') !== nextExp) oldMob.setAttribute('aria-expanded', nextExp);
      } else if (nextMob && !oldMob) {
        oldShell.appendChild(nextMob);
      }
      const oldToggle = oldShell.querySelector<HTMLElement>('[data-mobs-toggle-all="1"]');
      const nextToggle = nextShell.querySelector<HTMLElement>('[data-mobs-toggle-all="1"]');
      if (!nextToggle && oldToggle) oldToggle.remove();
      else if (nextToggle && !oldToggle) oldShell.appendChild(nextToggle);
      else if (nextToggle && oldToggle && oldToggle.textContent !== nextToggle.textContent) {
        oldShell.replaceChild(nextToggle, oldToggle);
      }
    }

    const prevCue = oldBar.querySelector<HTMLElement>('[data-mobs-out-of-filter="1"]');
    const nextCue = toolbarEl.querySelector<HTMLElement>('[data-mobs-out-of-filter="1"]');
    if (prevCue && !nextCue) prevCue.remove();
    else if (!prevCue && nextCue) oldBar.appendChild(nextCue);
    else if (prevCue && nextCue && prevCue.textContent !== nextCue.textContent) oldBar.replaceChild(nextCue, prevCue);
  }

  function patchRootInPlace(root: HTMLElement, nextSections: HTMLElement[], toolbarEl: HTMLElement): void {
    const active = document.activeElement;
    const isSearchFocused =
      active instanceof HTMLInputElement &&
      root.contains(active) &&
      active.classList.contains('imp-filter-input');
    const selStart = isSearchFocused ? active.selectionStart : null;
    const selEnd = isSearchFocused ? active.selectionEnd : null;

    const existingByKey = new Map<string, HTMLElement>();
    for (const ch of Array.from(root.children)) {
      if (ch instanceof HTMLElement && ch.getAttribute('data-rkey')) existingByKey.set(ch.getAttribute('data-rkey')!, ch);
    }

    nextSections.forEach((sec, idx) => {
      const k = sec.getAttribute('data-rkey') || '';
      const prev = existingByKey.get(k);
      if (k === 'advisor' && prev && active instanceof HTMLSelectElement && prev.contains(active)) {
        if (root.children[idx] !== prev) root.insertBefore(prev, root.children[idx] || null);
      } else if (k === 'buckets' && prev) {
        reconcileBucketsWrap(prev, sec);
        if (root.children[idx] !== prev) root.insertBefore(prev, root.children[idx] || null);
      } else if (k === 'toolbar' && prev && prev.querySelector('[data-mobs-filter-bar="1"]')) {
        reconcileToolbar(prev, toolbarEl);
        if (root.children[idx] !== prev) root.insertBefore(prev, root.children[idx] || null);
      } else if (prev && prev !== sec) {
        const prevSig = prev.getAttribute('data-sec-sig');
        const nextSig = sec.getAttribute('data-sec-sig');
        if (prevSig && nextSig && prevSig === nextSig) {
          if (root.children[idx] !== prev) root.insertBefore(prev, root.children[idx] || null);
          return;
        }
        root.replaceChild(sec, prev);
      } else if (!prev) {
        root.insertBefore(sec, root.children[idx] || null);
      }
    });

    const wantedKeys = new Set(nextSections.map((s) => s.getAttribute('data-rkey') || ''));
    for (const ch of Array.from(root.children)) {
      if (ch instanceof HTMLElement && !wantedKeys.has(ch.getAttribute('data-rkey') || '')) ch.remove();
    }

    if (isSearchFocused) {
      const curSearch = root.querySelector<HTMLInputElement>('input.imp-filter-input');
      if (curSearch && document.activeElement !== curSearch) {
        curSearch.focus({ preventScroll: true });
        if (selStart !== null && selEnd !== null) {
          try { curSearch.setSelectionRange(selStart, selEnd); } catch { /* ignore */ }
        }
      }
    }
  }

  const g = window as unknown as { __IMP_MODELS_EXPLORER?: ObsModelsExplorerApi };
  g.__IMP_MODELS_EXPLORER = {
    buildToolbar,
    buildSectionCard,
    patchRootInPlace,
    onInspectModel: expandModelFromExplorer,
  };

}
