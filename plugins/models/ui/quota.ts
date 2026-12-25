// Capability-driven shared-slot Quota view: compact 5-metric slot cards, historical <imp-plot> & <imp-models-quota-drawer>.

import type { DrivableSpec, JsonObject } from '@imp/core/drivable';
import { MISSING_VALUE } from '@imp/core/format';
import { movePaneElement } from '@imp/core/layout';
import { LOADING_DELAY_MS, tierDurationMs } from '@imp/core/motion';
import { signal as createSignal, untrack } from '@imp/core/reactive';
import { defineBadge } from '@imp/components/badge';
import { type ImpButton, defineButton } from '@imp/components/button';
import { ImpElement, type PropSpec, defineComponent } from '@imp/components/element';
import { defineIcon } from '@imp/components/icon';
import { type ImpInput, type InputValueDetail, defineInput } from '@imp/components/input';
import { defineMeter } from '@imp/components/meter';
import { type PageSearchItem, isPlainEscape, registerPageSearch } from '@imp/components/omnibox_search';
import { type ImpPlot, definePlot } from '@imp/components/plot';
import '@imp/components/select';
import type { ImpSelect, SelectOption } from '@imp/components/select';
import { defineSkeleton } from '@imp/components/skeleton';
import { type ImpStateCard, defineStateCard } from '@imp/components/state_card';
import { type ImpTabs, type TabsChangeDetail, defineTabs } from '@imp/components/tabs';
import {
  type ImpModelsQuotaDrawer,
  acquireQuotaDetailDock,
  defineModelsQuotaDrawer,
} from './quota_drawer';
import {
  patchSlotGuardrailsAges,
  renderSlotGuardrailsPanel,
  slotGuardrailsSignature,
} from './quota_guardrails';
import {
  type ProjectedBucket,
  type QuotaDataInput,
  type QuotaScopeFilter,
  type QuotaSnapshot,
  type QuotaWindowId,
  type SlotMetricKey,
  DEFAULT_QUOTA_WINDOW,
  SLOT_METRIC_KEYS,
  SLOT_METRIC_META,
  evaluateQuotaRisk,
  normalizeScopeFilter,
  normalizeWindowId,
} from './quota_model';
import {
  type QuotaPlotSpec,
  type QuotaRouteState,
  type SlotPlotSeriesMode,
  DEFAULT_SLOT_PLOT_DIM,
  DEFAULT_SLOT_PLOT_SERIES,
  QUOTA_SEARCH_TAGS,
  buildQuotaPlotSpec,
  collectSlotSearchTags,
  filterQuotaBuckets,
  formatQuotaRoute,
  normalizeSlotMetricKey,
  normalizeSlotPlotSeries,
  parseQuotaParams,
  parseQuotaRoute,
  sortSharedSlotBuckets,
} from './quota_query';
import type { QuotaNavigateDetail, QuotaRefreshDetail } from './quota_pill';

export { type QuotaRouteState, formatQuotaRoute, parseQuotaParams, parseQuotaRoute };

export const IMP_MODELS_QUOTA_VIEW_TAG = 'imp-models-quota-view' as const;
const OFF_MSG = 'Unavailable offline';

type FilterEmptyMode = 'clear' | 'refresh';

function cssEsc(v: string): string {
  return typeof CSS !== 'undefined' && CSS.escape ? CSS.escape(v) : v.replace(/["\\]/g, '\\$&');
}

function hashStr(h: number, s: string): number {
  for (let i = 0; i < s.length; i++) h = Math.imul(h ^ s.charCodeAt(i), 16_777_619);
  return h >>> 0;
}

function hashCol(h: number, col: unknown): number {
  if (!Array.isArray(col)) return h;
  h = Math.imul(h ^ col.length, 16_777_619);
  for (let i = 0; i < col.length; i++) {
    const v: unknown = col[i];
    if (typeof v === 'number') {
      const lo = Math.trunc(v) | 0;
      const hi = Math.trunc(v / 4_294_967_296) | 0;
      const fr = Math.round((v - Math.trunc(v)) * 10_000) | 0;
      h = Math.imul(Math.imul(Math.imul(h ^ lo, 16_777_619) ^ hi, 16_777_619) ^ fr, 16_777_619);
    } else if (typeof v === 'string') {
      h = hashStr(h, v);
    }
  }
  return h >>> 0;
}

function plotSpecSignature(spec: QuotaPlotSpec | null): string {
  if (!spec) return 'none';
  let h = 2_166_136_261;
  for (const m of spec.marks) {
    h = hashStr(h, `${m.type}\x01${m.label ?? ''}\x01${m.tone ?? ''}\x01${m.gapMs ?? ''}`);
    const d = m.data as Readonly<Record<string, unknown>>;
    if (m.x) h = hashCol(h, d[m.x]);
    if (m.y) h = hashCol(h, d[m.y]);
    if (m.series) h = hashCol(h, d[m.series]);
  }
  const dom = spec.y.domain ? spec.y.domain.join(',') : '';
  return `${spec.metric}\x01${spec.dim ?? ''}\x01${spec.title}\x01${spec.pointCount}\x01${spec.y.unit ?? ''}\x01${spec.y.label ?? ''}\x01${dom}\x01${spec.marks.length}\x01${h.toString(36)}`;
}

const SLOT_DIM_TABS = Object.freeze(
  SLOT_METRIC_KEYS.map((id) => ({ id, label: SLOT_METRIC_META[id].shortLabel })),
);

export interface QuotaWindowChangeDetail {
  readonly window: QuotaWindowId;
}

export interface QuotaHistoryRequestDetail {
  readonly window: QuotaWindowId;
  readonly force: boolean;
}

interface SlotHistoryRefs {
  readonly section: HTMLElement;
  readonly dims: ImpTabs;
  readonly mode: ImpSelect;
  readonly slot: ImpSelect;
  readonly plot: ImpPlot;
  readonly state: HTMLDivElement;
  readonly stateText: HTMLSpanElement;
  readonly retry: ImpButton;
  readonly note: HTMLParagraphElement;
}

export class ImpModelsQuotaView extends ImpElement {
  static override readonly props: Readonly<Record<string, PropSpec>> = Object.freeze({
    loading: { kind: 'boolean' },
    refreshing: { kind: 'boolean' },
    readOnly: { kind: 'boolean', attr: 'read-only' },
    offline: { kind: 'boolean' },
    error: { kind: 'string', default: '' },
    window: { kind: 'string', default: DEFAULT_QUOTA_WINDOW, values: ['5m', '1h', '6h', '24h', '7d'] },
    scope: { kind: 'string', default: 'shared-slot', values: ['shared-slot'] },
    historyLoading: { kind: 'boolean', attr: 'history-loading' },
    historyError: { kind: 'string', attr: 'history-error', default: '' },
  });

  declare loading: boolean;
  declare refreshing: boolean;
  declare readOnly: boolean;
  declare offline: boolean;
  declare error: string;
  declare window: QuotaWindowId;
  declare scope: QuotaScopeFilter;
  declare historyLoading: boolean;
  declare historyError: string;

  #snapshot: QuotaSnapshot = evaluateQuotaRisk({});
  #hasData = false;
  #loadingSince: number | null = null;
  #loadingTimer: ReturnType<typeof setTimeout> | null = null;
  #revealed = false;
  #query = '';
  #plotDim: SlotMetricKey = DEFAULT_SLOT_PLOT_DIM;
  #plotSeries: SlotPlotSeriesMode = DEFAULT_SLOT_PLOT_SERIES;
  #plotSlot = '';
  #highlightedKey: string | null = null;
  #lastInput: QuotaDataInput | null = null;
  #lastNowMs: number | undefined = undefined;

  readonly #searchVersion = createSignal(0);
  readonly #searchFilter = createSignal('');
  readonly #searchActive = createSignal(false);

  #built = false;
  #hasRendered = false;
  #setupSignal: AbortSignal | null = null;
  #lastViewActionsSig = '';
  #topbarRefreshBtn: HTMLButtonElement | null = null;
  #barEl: HTMLElement | null = null;
  #barLeadEl: HTMLDivElement | null = null;
  #barControlsEl: HTMLDivElement | null = null;
  #searchInput: ImpInput | null = null;
  #refreshBtn: ImpButton | null = null;
  #refreshLabel: HTMLSpanElement | null = null;
  #inlineErrorEl: HTMLDivElement | null = null;
  #inlineErrorText: HTMLSpanElement | null = null;
  #inlineRetryBtn: ImpButton | null = null;
  #loadingEl: HTMLDivElement | null = null;
  #stateCard: ImpStateCard | null = null;
  #statePrimaryBtn: ImpButton | null = null;
  #statePrimaryLabel: HTMLSpanElement | null = null;
  #stateSecondaryBtn: ImpButton | null = null;
  #contentEl: HTMLDivElement | null = null;
  #slotPanelWrap: HTMLDivElement | null = null;
  #historyWrap: HTMLDivElement | null = null;
  #historyRefs: SlotHistoryRefs | null = null;
  #lastHistoryModeSig = '';
  #lastHistorySlotSig = '';
  #lastHistoryPlotSig = '';
  #filterEmpty: ImpStateCard | null = null;
  #filterEmptyBtn: ImpButton | null = null;
  #filterEmptyLabel: HTMLSpanElement | null = null;
  #filterEmptyMode: FilterEmptyMode = 'clear';
  #drawer: ImpModelsQuotaDrawer | null = null;
  #pendingDeepLink: { readonly pool?: string; readonly model?: string } | null = null;
  #lastAppliedDeepLinkKey = '';
  #routeHasFocus = false;
  #closingFromRoute = false;
  #lastDetailCrumbSig = '';
  #lastSlotSnap: QuotaSnapshot | null = null;
  #lastSlotWindow: QuotaWindowId | '' = '';
  #lastSlotQuery = '';
  #lastSlotSig = '';
  #pendingHiddenRender = false;
  #pendingDrawerSync = false;
  #hiddenObs: MutationObserver | null = null;
  #hiddenRo: ResizeObserver | null = null;

  get snapshot(): QuotaSnapshot {
    return this.#snapshot;
  }

  set snapshot(next: QuotaSnapshot) {
    const unchanged = this.#hasData && this.#snapshot === next;
    this.#snapshot = next;
    this.#hasData = true;
    if (this.window !== next.windowId) this.window = next.windowId;
    const pending = this.#pendingDeepLink;
    if (pending && (next.buckets.length > 0 || next.models.length > 0)) {
      const handled =
        (pending.model && (!pending.pool || next.buckets.length > 0)
          ? this.focusModel(pending.model, { openDrawer: Boolean(pending.pool) })
          : false) ||
        (pending.pool ? this.inspectPool(pending.pool, null, null, { emitRoute: false }) : false);
      if (handled) {
        this.#pendingDeepLink = null;
        if (this.isConnected) this.#drawer?.updateSnapshot(next);
        this.bumpEpoch();
        return;
      }
      const poolReady = !pending.pool || next.buckets.length > 0;
      const modelReady = !pending.model || (next.models.length > 0 && next.buckets.length > 0);
      if (poolReady && modelReady) this.#pendingDeepLink = null;
    }
    if (unchanged) return;
    if (this.isConnected) {
      const hidden = this.#isHiddenOrDetached();
      const emptied = next.buckets.length === 0 && next.models.length === 0;
      const deferDrawer = hidden && !emptied && (!this.#drawer?.open || Boolean(this.#drawer.closest('[hidden]')));
      this.#pendingDrawerSync = deferDrawer;
      this.#render();
      if (!deferDrawer) {
        this.#drawer?.updateSnapshot(next);
        if (this.#drawer?.open && this.#drawer.currentBucket) {
          this.#emitDetailBreadcrumb(this.#drawer.currentBucket, this.#drawer.focusedModelId);
        }
      }
    }
    this.bumpEpoch();
  }

  get query(): string {
    return this.#query;
  }

  set query(next: string) {
    const v = String(next ?? '');
    if (this.#query === v) return;
    this.#query = v;
    if (this.#searchInput && this.#searchInput.value !== v) this.#searchInput.value = v;
    if (this.isConnected) this.#render();
    this.bumpEpoch();
  }

  get plotMetric(): SlotMetricKey {
    return this.#plotDim;
  }

  set plotMetric(next: SlotMetricKey) {
    const v = normalizeSlotMetricKey(next);
    if (this.#plotDim === v) return;
    this.#plotDim = v;
    if (this.isConnected) this.#render();
    this.bumpEpoch();
  }

  get plotSeries(): SlotPlotSeriesMode {
    return this.#plotSeries;
  }

  set plotSeries(next: SlotPlotSeriesMode) {
    const v = normalizeSlotPlotSeries(next);
    if (this.#plotSeries === v) return;
    this.#plotSeries = v;
    if (this.isConnected) this.#render();
    this.bumpEpoch();
  }

  get plotSlot(): string {
    return this.#plotSlot;
  }

  set plotSlot(next: string) {
    const v = String(next ?? '').trim();
    if (this.#plotSlot === v) return;
    this.#plotSlot = v;
    if (this.isConnected) this.#render();
    this.bumpEpoch();
  }

  get highlightedKey(): string | null {
    return this.#highlightedKey;
  }

  get drawerElement(): ImpModelsQuotaDrawer | null {
    return this.#drawer;
  }

  setData(input: QuotaDataInput, opts?: { readonly nowMs?: number; readonly window?: QuotaWindowId }): QuotaSnapshot {
    this.#lastInput = input;
    this.#lastNowMs = opts?.nowMs;
    const win = opts?.window !== undefined ? normalizeWindowId(opts.window) : this.window;
    if (this.window !== win) this.window = win;
    const snap = evaluateQuotaRisk(input, {
      ...(opts?.nowMs !== undefined ? { nowMs: opts.nowMs } : {}),
      window: win,
      previous: this.#snapshot.hysteresis,
    });
    this.error = '';
    this.snapshot = snap;
    this.loading = false;
    return snap;
  }

  inspectPool(
    bucketKey: string,
    focusModelId: string | null = null,
    opener: HTMLElement | null = null,
    opts?: { readonly emitRoute?: boolean },
  ): boolean {
    const target = this.#snapshot.buckets.find(
      (b) => b.scopeCategory === 'shared-slot' && (b.bucketKey === bucketKey || b.bucketId === bucketKey),
    );
    if (!target) return false;
    this.#highlightedKey = focusModelId ? `model:${target.bucketKey}:${focusModelId}` : `pool:${target.bucketKey}`;
    this.#pendingDeepLink = null;
    if (this.isConnected) {
      const active = this.ownerDocument.activeElement;
      const pre =
        opener ??
        (active instanceof HTMLElement && this.contains(active) && !this.#drawer?.contains(active) ? active : null);
      this.#render();
      const post =
        pre && pre.isConnected
          ? pre
          : this.querySelector<HTMLElement>(
              `[data-part="slot-card"][data-bucket-key="${cssEsc(target.bucketKey)}"] [data-part="slot-title-btn"]`,
            );
      this.#drawer?.inspect(this.#snapshot, target.bucketKey, focusModelId, post);
      this.dataset['detailOpen'] = 'true';
      this.#emitDetailBreadcrumb(target, focusModelId);
      this.dispatchEvent(
        new CustomEvent<{ readonly bucketKey: string; readonly window: QuotaWindowId }>('imp-quota-inspect', {
          bubbles: true,
          composed: true,
          detail: { bucketKey: target.bucketKey, window: this.window },
        }),
      );
      if (this.#drawer?.dataset['mobileDocked'] === 'true' && this.contains(this.#drawer)) {
        this.scrollTop = 0;
      }
      if (opts?.emitRoute !== false) {
        this.#lastAppliedDeepLinkKey = `${target.bucketKey}\0${focusModelId ?? ''}`;
        this.#emitRoute({ focus: target.bucketKey, model: focusModelId });
      }
    }
    this.bumpEpoch();
    return true;
  }

  focusModel(modelId: string, opts?: { readonly openDrawer?: boolean }): boolean {
    const q = modelId.trim();
    if (!q) return false;
    const lower = q.toLowerCase();
    let hitBucket: ProjectedBucket | null = null;
    let hitId = '';
    for (const b of this.#snapshot.visibleBuckets) {
      if (b.scopeCategory !== 'shared-slot') continue;
      const m = b.models.find((c) => c.id === q || c.id.toLowerCase() === lower);
      if (m) {
        hitBucket = b;
        hitId = m.id;
        break;
      }
    }
    if (!hitBucket) return false;
    this.#pendingDeepLink = null;
    this.scope = 'shared-slot';
    this.#highlightedKey = `model:${hitBucket.bucketKey}:${hitId}`;
    if (this.isConnected) {
      this.#render();
      const cardEl = this.querySelector<HTMLElement>(
        `[data-part="slot-card"][data-bucket-key="${cssEsc(hitBucket.bucketKey)}"]`,
      );
      cardEl?.scrollIntoView?.({ block: 'nearest' });
      if (opts?.openDrawer) {
        this.#drawer?.inspect(this.#snapshot, hitBucket.bucketKey, hitId);
        this.dataset['detailOpen'] = 'true';
        if (this.#drawer?.dataset['mobileDocked'] === 'true' && this.contains(this.#drawer)) {
          this.scrollTop = 0;
        }
      }
      this.#emitDetailBreadcrumb(hitBucket, hitId);
    }
    this.bumpEpoch();
    return true;
  }

  applyRoute(route: QuotaRouteState): void {
    if (route.scope !== undefined) this.scope = normalizeScopeFilter(route.scope);
    if (route.window !== undefined) {
      const nextWin = normalizeWindowId(route.window);
      if (nextWin !== this.window) this.#changeWindow(nextWin, false);
    }
    if (route.metric !== undefined) this.#plotDim = normalizeSlotMetricKey(route.metric);
    if (route.series !== undefined) this.#plotSeries = normalizeSlotPlotSeries(route.series);
    if (route.slot !== undefined) this.#plotSlot = route.slot.trim();
    if (route.query !== undefined) {
      this.#query = route.query;
      if (this.#searchInput) this.#searchInput.value = route.query;
    }
    const focusKey = route.pool || route.model ? `${route.pool ?? ''}\0${route.model ?? ''}` : '';
    this.#routeHasFocus = Boolean(route.pool || route.model);
    if (!focusKey) {
      this.#pendingDeepLink = null;
      this.#lastAppliedDeepLinkKey = '';
      delete this.dataset['detailOpen'];
      this.#emitDetailBreadcrumb(null, null);
      this.#closeDrawerQuietly();
      if (this.isConnected) this.#render();
      return;
    }
    // Only open a deep-linked slide-over ONCE per unique focus target; subsequent route/SSE
    // notifications carrying the same focus key never re-open a dismissed slide-over.
    if (focusKey === this.#lastAppliedDeepLinkKey) {
      if (this.isConnected) this.#render();
      return;
    }
    this.#pendingDeepLink = null;
    if (!route.pool && this.#drawer?.open) {
      delete this.dataset['detailOpen'];
      this.#closeDrawerQuietly();
    }
    if (route.model && (!route.pool || this.#snapshot.buckets.length > 0)) {
      if (this.focusModel(route.model, { openDrawer: Boolean(route.pool) })) {
        this.#lastAppliedDeepLinkKey = focusKey;
        return;
      }
    }
    if (route.pool) {
      if (this.inspectPool(route.pool, null, null, { emitRoute: false })) {
        this.#lastAppliedDeepLinkKey = focusKey;
        return;
      }
    }
    if (
      (route.pool && this.#snapshot.buckets.length === 0) ||
      (route.model && (this.#snapshot.models.length === 0 || this.#snapshot.buckets.length === 0))
    ) {
      this.#pendingDeepLink = {
        ...(route.pool ? { pool: route.pool } : {}),
        ...(route.model ? { model: route.model } : {}),
      };
      this.#lastAppliedDeepLinkKey = focusKey;
    }
    if (this.isConnected) this.#render();
  }

  clearFilters(opts?: { readonly replace?: boolean }): void {
    this.#query = '';
    if (this.#searchInput) this.#searchInput.value = '';
    if (this.isConnected) {
      const active = this.ownerDocument.activeElement;
      const hadSearchFocus = Boolean(active && this.#searchInput?.contains(active));
      this.#render();
      if (hadSearchFocus && this.#searchInput?.hidden) {
        const firstTab = this.querySelector<HTMLElement>('[data-part="slot-window-tabs"] [role="tab"][aria-selected="true"]');
        if (firstTab) firstTab.focus({ preventScroll: true });
        else this.#focusRefreshTrigger();
      }
    }
    this.#emitRoute(opts?.replace ? { replace: true } : undefined);
    this.bumpEpoch();
  }

  protected override setup(signal: AbortSignal): void {
    defineIcon();
    defineBadge();
    defineButton();
    defineInput();
    defineMeter();
    definePlot();
    defineSkeleton();
    defineStateCard();
    defineTabs();
    defineModelsQuotaDrawer();

    if (!this.#built) this.#buildDom();
    this.#setupSignal = signal;
    this.#hasRendered = false;
    this.#lastViewActionsSig = '';
    this.#topbarRefreshBtn = null;
    signal.addEventListener('abort', () => {
      this.#clearLoadingTimer();
      if (this.#setupSignal === signal) this.#setupSignal = null;
      this.#hasRendered = false;
      this.#lastViewActionsSig = '';
      this.#topbarRefreshBtn = null;
      this.#pendingHiddenRender = false;
      this.#disarmRevealObserver();
    }, { once: true });
    this.dataset['inShell'] = this.closest('[data-widget="workbench.shell"]') ? 'true' : 'false';

    registerPageSearch(this, {
      id: 'models.quota',
      label: 'Search Quota',
      placeholder: 'Search slots or #tag\u2026',
      version: this.#searchVersion,
      filterActive: this.#searchActive,
      getTags: () => QUOTA_SEARCH_TAGS,
      getFilter: () => this.#searchFilter.value,
      applyFilter: (q) => {
        const next = q.trim();
        this.#query = next;
        if (this.#searchInput) this.#searchInput.value = next;
        if (this.isConnected) this.#render();
        this.#emitRoute({ replace: true });
        this.bumpEpoch();
      },
      clearFilter: () => {
        this.clearFilters({ replace: true });
      },
      getItems: () => this.#buildSearchItems(),
    }, signal);

    this.#searchInput!.addEventListener(
      'keydown',
      (ev) => {
        if (!isPlainEscape(ev, Boolean(this.#searchInput?.composing))) return;
        if (!this.#query) return;
        ev.preventDefault();
        ev.stopPropagation();
        this.clearFilters({ replace: true });
      },
      { capture: true, signal },
    );

    this.#searchInput!.addEventListener(
      'imp-input',
      (ev) => {
        this.#query = (ev as CustomEvent<InputValueDetail>).detail.value;
        this.#render();
        this.bumpEpoch();
      },
      { signal },
    );

    this.#refreshBtn!.addEventListener('imp-action', () => this.#requestRefresh(), { signal });

    const drw = this.#drawer!;
    drw.setOwnerView(this);
    const placeDrawer = (host: HTMLElement | null): void => {
      const dest = host ?? this;
      if (drw.parentElement !== dest) movePaneElement(dest, drw);
      drw.syncDocked();
    };
    acquireQuotaDetailDock(this).attachSource({
      onHostChange: placeDrawer,
      release: () => placeDrawer(null),
    }, signal);
    for (const evName of ['imp-quota-refresh', 'imp-quota-navigate', 'imp-model-set-default', 'imp-quota-drawer-close'] as const) {
      drw.addEventListener(evName, (ev) => {
        if (!this.contains(drw)) {
          ev.stopPropagation();
          this.emit(evName, (ev as CustomEvent<unknown>).detail);
        }
      }, { signal });
    }
    drw.addEventListener(
      'imp-close',
      (ev) => {
        const t = ev.target as Element | null;
        if (drw.open || (t !== null && t.parentElement !== drw)) return;
        this.#pendingDeepLink = null;
        delete this.dataset['detailOpen'];
        this.#emitDetailBreadcrumb(null, null);
        if (this.#closingFromRoute) return;
        this.#lastAppliedDeepLinkKey = '';
        if (this.#routeHasFocus) {
          this.#routeHasFocus = false;
          this.#emitRoute({ replace: true });
        }
        this.bumpEpoch();
      },
      { signal },
    );

    this.effect(() => {
      void this.loading;
      void this.refreshing;
      void this.offline;
      untrack(() => this.#syncRefreshUi());
    });

    this.effect(() => {
      void this.loading;
      const ro = this.readOnly;
      const off = this.offline;
      void this.error;
      void this.window;
      void this.scope;
      void this.historyLoading;
      void this.historyError;
      untrack(() => {
        if (this.#drawer) {
          this.#drawer.readOnly = ro;
          this.#drawer.offline = off;
        }
        this.#render();
      });
    });
  }

  protected override drivable(): DrivableSpec<JsonObject> {
    return {
      kind: 'quota-view',
      label: 'Quota',
      tainted: () => this.readOnly,
      state: () => ({
        loading: this.loading,
        refreshing: this.refreshing,
        readOnly: this.readOnly,
        error: this.error || null,
        window: this.window,
        scope: this.scope,
        query: this.#query,
        plotMetric: this.#plotDim,
        plotSeries: this.#plotSeries,
        plotSlot: this.#plotSlot || null,
        historyLoading: this.historyLoading,
        historyError: this.historyError || null,
        slotCount: this.#snapshot.scopes.sharedSlot,
        modelCount: this.#snapshot.models.length,
        poolCount: this.#snapshot.visibleBuckets.length,
        constrainedCount: this.#snapshot.kpi.constrainedCount,
        drawerOpen: Boolean(this.#drawer?.open),
      }),
      commands: [
        {
          id: 'quota.filter',
          title: 'Filter shared slots',
          description: 'Sets the shared-slot filter query (free text, #tag, or provider:/status:/pool:/model: tokens).',
          door: 'read',
          capabilities: ['ui.read'],
          argsSchema: {
            type: 'object',
            additionalProperties: false,
            required: ['query'],
            properties: { query: { type: 'string' } },
          },
          run: (args) => {
            this.query = typeof args['query'] === 'string' ? args['query'] : '';
            this.#emitRoute();
          },
        },
        {
          id: 'quota.set_scope',
          title: 'Set quota scope',
          description: 'Focuses the shared-slot Quota view (legacy scope values normalize to shared-slot).',
          door: 'read',
          capabilities: ['ui.read'],
          argsSchema: {
            type: 'object',
            additionalProperties: false,
            required: ['scope'],
            properties: { scope: { type: 'string', enum: ['shared-slot'] } },
          },
          run: (args) => {
            this.#selectScope(String(args['scope'] ?? ''));
          },
        },
        {
          id: 'quota.set_window',
          title: 'Set quota time window',
          description: 'Switches the quota telemetry lookback window (5m, 1h, 6h, 24h, 7d).',
          door: 'read',
          capabilities: ['ui.read'],
          argsSchema: {
            type: 'object',
            additionalProperties: false,
            required: ['window'],
            properties: { window: { type: 'string', enum: ['5m', '1h', '6h', '24h', '7d'] } },
          },
          run: (args) => {
            this.#changeWindow(normalizeWindowId(args['window']), true);
          },
        },
        {
          id: 'quota.set_plot',
          title: 'Configure slot history plot',
          description: 'Selects the plotted slot metric, series mode, or focused slot.',
          door: 'read',
          capabilities: ['ui.read'],
          argsSchema: {
            type: 'object',
            additionalProperties: false,
            properties: {
              metric: { type: 'string', enum: [...SLOT_METRIC_KEYS] },
              series: { type: 'string', enum: ['guardrail', 'mine', 'pool', 'remaining'] },
              slot: { type: 'string' },
            },
          },
          run: (args) => {
            if (args['metric'] !== undefined) this.#plotDim = normalizeSlotMetricKey(args['metric']);
            if (args['series'] !== undefined) this.#plotSeries = normalizeSlotPlotSeries(args['series']);
            if (typeof args['slot'] === 'string') this.#plotSlot = args['slot'].trim();
            if (this.isConnected) this.#render();
            this.#emitPlotRoute();
            this.bumpEpoch();
          },
        },
        {
          id: 'quota.inspect',
          title: 'Inspect shared slot',
          description: 'Opens the detail drawer for a shared-slot pool (and optional member model).',
          door: 'read',
          capabilities: ['ui.read'],
          argsSchema: {
            type: 'object',
            additionalProperties: false,
            required: ['pool'],
            properties: {
              pool: { type: 'string' },
              model: { type: 'string' },
            },
          },
          run: (args) => {
            const pool = typeof args['pool'] === 'string' ? args['pool'] : '';
            const model = typeof args['model'] === 'string' ? args['model'] : null;
            if (!this.inspectPool(pool, model)) {
              throw Object.assign(new Error(`Unknown quota pool: ${pool}`), { code: 'E_INVALID_ARGS' });
            }
          },
        },
        {
          id: 'quota.clear_filters',
          title: 'Clear quota filters',
          description: 'Resets the active shared-slot search query.',
          door: 'read',
          capabilities: ['ui.read'],
          run: () => {
            this.clearFilters();
          },
        },
        {
          id: 'quota.refresh',
          title: 'Refresh quota telemetry',
          description: 'Triggers a model catalog and quota telemetry refresh.',
          door: 'two-way',
          capabilities: ['plugin.action:models'],
          run: () => {
            if (this.offline) {
              throw Object.assign(new Error(OFF_MSG), { code: 'E_OFFLINE_ONE_WAY' });
            }
            this.#requestRefresh();
          },
        },
      ],
    };
  }

  readonly #onTopbarRefresh = (): void => {
    this.#requestRefresh();
  };

  readonly #onTopbarRefreshTrigger = (el: HTMLButtonElement | null): void => {
    this.#topbarRefreshBtn = el;
  };

  #focusRefreshTrigger(): void {
    const top = this.#topbarRefreshBtn;
    const target = top && top.isConnected && !top.hidden && !top.disabled ? top : this.#refreshBtn;
    if (target && !target.hidden) target.focus({ preventScroll: true });
  }

  #selectScope(rawValue: string): void {
    const val = normalizeScopeFilter(rawValue);
    this.#pendingDeepLink = null;
    this.#lastAppliedDeepLinkKey = '';
    this.#emitDetailBreadcrumb(null, null);
    this.#closeDrawerQuietly();
    if (this.scope !== val || this.#routeHasFocus) {
      this.scope = val;
      this.#routeHasFocus = false;
      this.#emitRoute();
    }
  }

  #emitViewActions(inShell: boolean, busy: boolean, refreshing: boolean): void {
    if (!inShell || !this.isConnected) return;
    const off = this.offline;
    const sig = `${busy ? 1 : 0}:${refreshing ? 1 : 0}:${off ? 1 : 0}`;
    if (sig === this.#lastViewActionsSig) return;
    this.#lastViewActionsSig = sig;
    const label = off ? OFF_MSG : refreshing ? 'Refreshing quota…' : 'Refresh quota';
    this.dispatchEvent(new CustomEvent('imp-workbench-view-actions', {
      bubbles: true,
      detail: {
        view: 'quota',
        ...(this.#setupSignal ? { signal: this.#setupSignal } : {}),
        actions: [
          {
            id: 'refresh',
            icon: 'refresh-cw',
            action: 'refresh-quota',
            part: 'refresh',
            ariaLabel: label,
            title: label,
            ...(off ? { disabled: true } : {}),
            loading: busy,
            onActivate: this.#onTopbarRefresh,
            onTriggerChange: this.#onTopbarRefreshTrigger,
          },
        ],
        tabs: null,
      },
    }));
  }

  #syncTitlebar(inShell: boolean, showSearch: boolean): void {
    this.#searchInput!.hidden = !showSearch;
    if (this.#barControlsEl) this.#barControlsEl.hidden = inShell && !showSearch;
    if (this.#barEl) {
      this.#barEl.hidden = Boolean(this.#barLeadEl?.hidden && this.#barControlsEl?.hidden);
    }
  }

  #requestRefresh(): void {
    if (this.refreshing || this.offline) return;
    this.emit<QuotaRefreshDetail>('imp-quota-refresh', { source: 'view' });
  }

  #requestHistory(force: boolean): void {
    if (this.offline) return;
    this.emit<QuotaHistoryRequestDetail>('imp-quota-history-request', { window: this.window, force });
  }

  #changeWindow(next: QuotaWindowId, emit: boolean): void {
    if (this.window === next && this.#snapshot.windowId === next) return;
    this.window = next;
    if (this.#lastInput) {
      this.#snapshot = evaluateQuotaRisk(this.#lastInput, {
        ...(this.#lastNowMs !== undefined ? { nowMs: this.#lastNowMs } : {}),
        window: next,
        previous: this.#snapshot.hysteresis,
      });
    }
    if (this.isConnected) {
      this.#render();
      this.#drawer?.updateSnapshot(this.#snapshot);
    }
    if (emit) {
      this.emit<QuotaWindowChangeDetail>('imp-quota-window-change', { window: next });
      this.#emitRoute();
    }
  }

  #emitDetailBreadcrumb(bucket: ProjectedBucket | null, modelId: string | null): void {
    if (!bucket) {
      if (this.#lastDetailCrumbSig === '') return;
      this.#lastDetailCrumbSig = '';
      this.dispatchEvent(new CustomEvent('imp-workbench-detail', {
        bubbles: true,
        detail: { view: 'quota', segments: [] },
      }));
      return;
    }
    const cleanModel = (modelId ?? '').trim();
    const matchedModel = cleanModel
      ? bucket.models.find((c) => c.id === cleanModel || c.id.toLowerCase() === cleanModel.toLowerCase()) ??
        this.#snapshot.models.find((c) => c.id === cleanModel || c.id.toLowerCase() === cleanModel.toLowerCase()) ??
        null
      : null;
    const modelLabel = matchedModel ? (matchedModel.displayName || matchedModel.id) : cleanModel;
    const hasDistinctModel =
      modelLabel.length > 0 && modelLabel.toLowerCase() !== bucket.displayName.toLowerCase();
    const segments = hasDistinctModel
      ? [
          { label: bucket.displayName, patch: { focus: bucket.bucketKey, model: '' } },
          { label: modelLabel },
        ]
      : [{ label: bucket.displayName }];
    const keys = [bucket.bucketKey, bucket.bucketId].filter((k, idx, arr) => k.length > 0 && arr.indexOf(k) === idx);
    const sig = `${keys.join('\0')}\x01${cleanModel}\x01${segments.map((s) => s.label).join('\0')}`;
    if (sig === this.#lastDetailCrumbSig) return;
    this.#lastDetailCrumbSig = sig;
    this.dispatchEvent(new CustomEvent('imp-workbench-detail', {
      bubbles: true,
      detail: { view: 'quota', keys, model: cleanModel, segments },
    }));
  }

  #emitPlotRoute(): void {
    const cur = this.#routeHasFocus && this.#drawer?.open ? this.#drawer.currentBucket : null;
    this.#emitRoute({
      replace: true,
      ...(cur ? { focus: cur.bucketKey, model: this.#drawer?.focusedModelId ?? null } : {}),
    });
  }

  #emitRoute(opts?: { readonly replace?: boolean; readonly focus?: string; readonly model?: string | null }): void {
    const params: Record<string, string> = { view: 'quota', tab: 'slots' };
    if (this.window !== DEFAULT_QUOTA_WINDOW) params['window'] = this.window;
    if (this.#plotDim !== DEFAULT_SLOT_PLOT_DIM) params['metric'] = this.#plotDim;
    if (this.#plotSeries !== DEFAULT_SLOT_PLOT_SERIES) params['series'] = this.#plotSeries;
    if (this.#plotSlot) params['slot'] = this.#plotSlot;
    if (this.#query.trim()) params['q'] = this.#query.trim();
    if (opts?.focus) params['focus'] = opts.focus;
    if (opts?.model) params['model'] = opts.model;
    const url = `?${new URLSearchParams(params).toString()}`;
    this.#routeHasFocus = Boolean(opts?.focus || opts?.model);
    this.emit<QuotaNavigateDetail>('imp-quota-navigate', {
      url,
      view: 'quota',
      params: Object.freeze(params),
      ...(opts?.focus ? { pool: opts.focus } : {}),
      ...(opts?.model ? { model: opts.model } : {}),
      ...(opts?.replace ? { replace: true } : {}),
    });
  }

  #showFilterEmpty(icon: string, title: string, description: string, mode: FilterEmptyMode, btnLabel: string): void {
    this.#filterEmptyMode = mode;
    this.#filterEmpty!.icon = icon;
    this.#filterEmpty!.title = title;
    this.#filterEmpty!.description = description;
    this.#filterEmptyLabel!.textContent = btnLabel;
    const offRefresh = mode === 'refresh' && this.offline;
    this.#filterEmptyBtn!.disabled = offRefresh;
    this.#filterEmptyBtn!.title = offRefresh ? OFF_MSG : '';
    this.#filterEmptyBtn!.setAttribute('aria-label', offRefresh ? OFF_MSG : btnLabel);
    this.#filterEmptyBtn!.hidden = false;
    this.#filterEmpty!.hidden = false;
  }

  #closeDrawerQuietly(): void {
    if (!this.#drawer?.open) return;
    this.#closingFromRoute = true;
    try {
      this.#drawer.close();
    } finally {
      this.#closingFromRoute = false;
    }
  }

  #hideFilterEmpty(): void {
    if (!this.#filterEmpty) return;
    this.#filterEmpty.hidden = this.#filterEmptyBtn!.hidden = true;
    this.#filterEmptyLabel!.textContent = '';
    this.#filterEmptyBtn!.removeAttribute('aria-label');
  }

  #clearHistory(): void {
    if (this.#historyWrap) {
      this.#historyWrap.hidden = true;
      if (this.#historyWrap.childElementCount) this.#historyWrap.replaceChildren();
    }
    this.#historyRefs = null;
    this.#lastHistoryModeSig = this.#lastHistorySlotSig = this.#lastHistoryPlotSig = '';
  }

  #clearPanels(): void {
    if (this.#slotPanelWrap?.childElementCount) this.#slotPanelWrap.replaceChildren();
    this.#lastSlotSnap = null;
    this.#lastSlotWindow = this.#lastSlotQuery = this.#lastSlotSig = '';
    this.#clearHistory();
    this.#hideFilterEmpty();
  }

  #clearLoadingTimer(): void {
    if (this.#loadingTimer !== null) {
      clearTimeout(this.#loadingTimer);
      this.#loadingTimer = null;
    }
  }

  #syncLoadingDelay(): void {
    const now = performance.now();
    const rem = LOADING_DELAY_MS - (now - (this.#loadingSince ??= now));
    const show = rem <= 0;
    this.#loadingEl!.hidden = !show;
    this.toggleAttribute('data-loading-shown', show);
    if (show) this.#clearLoadingTimer();
    else if (this.#loadingTimer === null) {
      this.#loadingTimer = setTimeout(() => {
        this.#loadingTimer = null;
        if (this.isConnected && this.#built && this.dataset['state'] === 'loading') this.#syncLoadingDelay();
      }, Math.max(1, Math.ceil(rem)));
    }
  }

  #setState(next: string): void {
    if (this.dataset['state'] !== next) this.dataset['state'] = next;
  }

  #buildDom(): void {
    const doc = this.ownerDocument;
    const mk = <T extends HTMLElement>(tag: string, part?: string): T => {
      const el = doc.createElement(tag) as T;
      if (part) el.setAttribute('data-part', part);
      return el;
    };

    // Titlebar: standalone heading + Refresh, plus active slot filter input when filtering.
    const bar = mk<HTMLElement>('header', 'titlebar');
    const barLead = mk<HTMLDivElement>('div', 'titlebar-lead');
    const h1 = mk<HTMLHeadingElement>('h1', 'heading');
    h1.textContent = 'Quota';
    barLead.append(h1);

    const barControls = mk<HTMLDivElement>('div', 'titlebar-controls');
    const search = mk<ImpInput>('imp-input', 'search');
    search.type = 'search';
    search.size = 'sm';
    search.clearable = true;
    search.placeholder = 'Filter shared slots…';
    search.setAttribute('aria-label', 'Filter shared slots');
    if (this.#query) search.value = this.#query;
    search.hidden = true;

    const refresh = mk<ImpButton>('imp-button', 'refresh');
    refresh.variant = 'outline';
    refresh.size = 'sm';
    refresh.setAttribute('aria-label', 'Refresh quota');
    refresh.title = 'Refresh quota';
    const refIcon = mk('imp-icon');
    refIcon.setAttribute('name', 'refresh-cw');
    refIcon.setAttribute('size', 'sm');
    const refLabel = mk<HTMLSpanElement>('span', 'refresh-label');
    refLabel.textContent = 'Refresh';
    refresh.append(refIcon, refLabel);

    barControls.append(search, refresh);
    bar.append(barLead, barControls);

    // Non-blocking inline refresh error notice (shown only when existing telemetry stays visible).
    const inlineErr = mk<HTMLDivElement>('div', 'inline-error');
    inlineErr.setAttribute('role', 'status');
    inlineErr.hidden = true;
    const inlineErrTxt = mk<HTMLSpanElement>('span');
    const inlineRetry = mk<ImpButton>('imp-button', 'inline-retry');
    inlineRetry.variant = 'ghost';
    inlineRetry.size = 'sm';
    inlineRetry.setAttribute('aria-label', 'Retry quota refresh');
    const inlineRetryLabel = mk<HTMLSpanElement>('span');
    inlineRetryLabel.textContent = 'Retry';
    inlineRetry.append(inlineRetryLabel);
    inlineRetry.addEventListener('imp-action', () => this.#requestRefresh());
    inlineErr.append(inlineErrTxt, inlineRetry);

    // Quiet loading skeleton (initial load only).
    const loadingEl = mk<HTMLDivElement>('div', 'loading');
    loadingEl.setAttribute('aria-busy', 'true');
    loadingEl.hidden = true;
    const skGrid = mk<HTMLDivElement>('div', 'loading-grid');
    for (let i = 0; i < 4; i++) {
      const sk = mk('imp-skeleton', 'card-skeleton');
      sk.setAttribute('variant', 'rect');
      sk.setAttribute('delay', '0');
      skGrid.append(sk);
    }
    const skRows = mk('imp-skeleton');
    skRows.setAttribute('variant', 'text');
    skRows.setAttribute('lines', '5');
    skRows.setAttribute('delay', '0');
    loadingEl.append(skGrid, skRows);

    // Calm empty / error state card.
    const stateCard = mk<ImpStateCard>('imp-state-card');
    stateCard.hidden = true;
    const mkActionBtn = (part: string, variant: 'primary' | 'outline'): ImpButton => {
      const b = mk<ImpButton>('imp-button', part);
      b.variant = variant;
      b.size = 'sm';
      b.setAttribute('data-slot', 'actions');
      return b;
    };
    const statePrimary = mkActionBtn('state-primary', 'primary');
    const statePrimaryLabel = mk<HTMLSpanElement>('span', 'state-primary-label');
    statePrimaryLabel.textContent = 'Refresh';
    statePrimary.append(statePrimaryLabel);
    statePrimary.addEventListener('imp-action', () => this.#requestRefresh());

    const stateSecondary = mkActionBtn('open-settings', 'outline');
    stateSecondary.textContent = 'Model settings';
    stateSecondary.addEventListener('click', () => {
      this.emit<QuotaNavigateDetail>('imp-quota-navigate', {
        url: '?view=settings&section=models',
        view: 'settings',
        params: Object.freeze({ view: 'settings', section: 'models' }),
      });
    });
    stateCard.append(statePrimary, stateSecondary);

    // Main content: compact shared-slot cards + historical line plot + empty/filtered state.
    const content = mk<HTMLDivElement>('div', 'content');
    const slotPanelWrap = mk<HTMLDivElement>('div', 'slot-panel-wrap');
    slotPanelWrap.hidden = true;
    const historyWrap = mk<HTMLDivElement>('div', 'slot-history-wrap');
    historyWrap.hidden = true;

    const filterEmpty = mk<ImpStateCard>('imp-state-card', 'tab-empty');
    filterEmpty.kind = 'empty';
    filterEmpty.hidden = true;
    const filterEmptyBtn = mkActionBtn('tab-empty-action', 'outline');
    filterEmptyBtn.hidden = true;
    const filterEmptyLabel = mk<HTMLSpanElement>('span', 'tab-empty-label');
    filterEmptyBtn.append(filterEmptyLabel);
    filterEmptyBtn.addEventListener('imp-action', () => {
      if (this.#filterEmptyMode === 'refresh') this.#requestRefresh();
      else this.clearFilters();
    });
    filterEmpty.append(filterEmptyBtn);

    content.append(slotPanelWrap, historyWrap, filterEmpty);

    const drawer = doc.createElement('imp-models-quota-drawer') as ImpModelsQuotaDrawer;

    this.replaceChildren(bar, inlineErr, loadingEl, stateCard, content, drawer);
    this.#built = true;
    this.#barEl = bar;
    this.#barLeadEl = barLead;
    this.#barControlsEl = barControls;
    this.#searchInput = search;
    this.#refreshBtn = refresh;
    this.#refreshLabel = refLabel;
    this.#inlineErrorEl = inlineErr;
    this.#inlineErrorText = inlineErrTxt;
    this.#inlineRetryBtn = inlineRetry;
    this.#loadingEl = loadingEl;
    this.#stateCard = stateCard;
    this.#statePrimaryBtn = statePrimary;
    this.#statePrimaryLabel = statePrimaryLabel;
    this.#stateSecondaryBtn = stateSecondary;
    this.#contentEl = content;
    this.#slotPanelWrap = slotPanelWrap;
    this.#historyWrap = historyWrap;
    this.#filterEmpty = filterEmpty;
    this.#filterEmptyBtn = filterEmptyBtn;
    this.#filterEmptyLabel = filterEmptyLabel;
    this.#drawer = drawer;
  }

  #ensureHistoryDom(): SlotHistoryRefs {
    if (this.#historyRefs && this.#historyRefs.section.parentElement === this.#historyWrap) {
      return this.#historyRefs;
    }
    const doc = this.ownerDocument;
    const mk = <T extends HTMLElement>(tag: string, part: string): T => {
      const el = doc.createElement(tag) as T;
      el.setAttribute('data-part', part);
      return el;
    };
    const section = mk<HTMLElement>('section', 'slot-history');
    section.setAttribute('aria-label', 'Shared slot history');

    const head = mk<HTMLDivElement>('div', 'slot-history-head');
    const dims = mk<ImpTabs>('imp-tabs', 'slot-history-dims');
    dims.variant = 'pill';
    dims.tabs = SLOT_DIM_TABS;
    dims.value = this.#plotDim;
    dims.setAttribute('aria-label', 'History metric');
    dims.addEventListener('imp-change', (ev) => {
      const next = normalizeSlotMetricKey((ev as CustomEvent<TabsChangeDetail>).detail.value);
      if (next === this.#plotDim) return;
      this.#plotDim = next;
      this.#render();
      this.#emitPlotRoute();
      this.bumpEpoch();
    });

    const controls = mk<HTMLDivElement>('div', 'slot-history-controls');
    const mode = mk<ImpSelect>('imp-select', 'slot-history-mode');
    mode.size = 'sm';
    mode.setAttribute('aria-label', 'History series');
    mode.addEventListener('imp-change', (ev) => {
      const next = normalizeSlotPlotSeries((ev as CustomEvent<{ value: string }>).detail.value);
      if (next === this.#plotSeries) return;
      this.#plotSeries = next;
      this.#render();
      this.#emitPlotRoute();
      this.bumpEpoch();
    });

    const slot = mk<ImpSelect>('imp-select', 'slot-history-slot');
    slot.size = 'sm';
    slot.setAttribute('aria-label', 'History slot');
    slot.addEventListener('imp-change', (ev) => {
      const next = String((ev as CustomEvent<{ value: string }>).detail.value ?? '').trim();
      if (next === this.#plotSlot) return;
      this.#plotSlot = next;
      this.#render();
      this.#emitPlotRoute();
      this.bumpEpoch();
    });

    controls.append(mode, slot);
    head.append(dims, controls);

    const body = mk<HTMLDivElement>('div', 'slot-history-body');
    const plot = mk<ImpPlot>('imp-plot', 'slot-history-plot');
    plot.hidden = true;

    const state = mk<HTMLDivElement>('div', 'slot-history-state');
    state.setAttribute('role', 'status');
    state.hidden = true;
    const stateText = mk<HTMLSpanElement>('span', 'slot-history-state-text');
    const retry = mk<ImpButton>('imp-button', 'slot-history-retry');
    retry.variant = 'outline';
    retry.size = 'sm';
    retry.textContent = 'Retry';
    retry.setAttribute('aria-label', 'Retry loading slot history');
    retry.hidden = true;
    retry.addEventListener('imp-action', () => this.#requestHistory(true));
    state.append(stateText, retry);

    body.append(plot, state);
    const note = mk<HTMLParagraphElement>('p', 'slot-history-note');
    note.hidden = true;

    section.append(head, body, note);
    this.#historyWrap!.replaceChildren(section);
    this.#lastHistoryModeSig = this.#lastHistorySlotSig = this.#lastHistoryPlotSig = '';
    const refs: SlotHistoryRefs = { section, dims, mode, slot, plot, state, stateText, retry, note };
    this.#historyRefs = refs;
    return refs;
  }

  #renderSlotHistory(snap: QuotaSnapshot, slotBuckets: readonly ProjectedBucket[]): void {
    const sorted = sortSharedSlotBuckets(slotBuckets);
    const refs = this.#ensureHistoryDom();
    this.#historyWrap!.hidden = false;

    const selected = this.#plotSlot
      ? sorted.find((b) => b.bucketKey === this.#plotSlot || b.bucketId === this.#plotSlot) ?? null
      : null;
    const activeSlotVal = selected ? selected.bucketKey : '';
    const target = selected ? [selected] : sorted;
    const single = target.length === 1;
    const win = this.window;

    const probe = buildQuotaPlotSpec(snap, target, {
      metric: this.#plotSeries,
      dim: this.#plotDim,
      window: win,
      strictPct: true,
      ...(selected ? { focusBucketKey: selected.bucketKey } : {}),
    });
    const hasRemaining = Boolean(probe?.availableMetrics.includes('remaining'));
    const hasAnySlotDim = (probe?.availableDims?.length ?? 0) > 0;
    let spec = buildQuotaPlotSpec(snap, target, {
      metric: this.#plotSeries,
      dim: this.#plotDim,
      window: win,
      strictDim: true,
      strictMetric: true,
      strictPct: true,
      ...(selected ? { focusBucketKey: selected.bucketKey } : {}),
    });
    if (!spec && !hasAnySlotDim && hasRemaining && this.#plotSeries === 'guardrail') {
      spec = buildQuotaPlotSpec(snap, target, {
        metric: 'remaining',
        window: win,
        strictMetric: true,
      });
    }

    const modeOpts: SelectOption[] = [
      { value: 'guardrail', label: '% of thr' },
      { value: 'mine', label: single ? 'Mine vs thr' : 'Mine' },
      { value: 'pool', label: single ? 'Pool vs thr' : 'Pool' },
      ...(hasRemaining || this.#plotSeries === 'remaining' ? [{ value: 'remaining', label: 'Remaining %' }] : []),
    ];
    const modeSig = modeOpts.map((o) => `${o.value}:${o.label}`).join('|');
    if (modeSig !== this.#lastHistoryModeSig) {
      this.#lastHistoryModeSig = modeSig;
      refs.mode.options = modeOpts;
    }
    const activeMode: SlotPlotSeriesMode = spec?.metric === 'remaining' ? 'remaining' : this.#plotSeries;
    if (refs.mode.value !== activeMode) refs.mode.value = activeMode;

    const showSlotSel = sorted.length > 1;
    refs.slot.hidden = !showSlotSel;
    if (showSlotSel) {
      const slotOpts: SelectOption[] = [
        { value: '', label: 'All slots' },
        ...sorted.map((b) => ({ value: b.bucketKey, label: b.displayName })),
      ];
      const slotSig = slotOpts.map((o) => `${o.value}:${o.label}`).join('|');
      if (slotSig !== this.#lastHistorySlotSig) {
        this.#lastHistorySlotSig = slotSig;
        refs.slot.options = slotOpts;
      }
      if (refs.slot.value !== activeSlotVal) refs.slot.value = activeSlotVal;
    } else if (this.#lastHistorySlotSig) {
      this.#lastHistorySlotSig = '';
      refs.slot.options = [];
    }

    refs.dims.hidden = activeMode === 'remaining';
    if (refs.dims.value !== this.#plotDim) refs.dims.value = this.#plotDim;

    const off = this.offline;
    const hLoad = this.historyLoading;
    const hErr = this.historyError.trim();
    const completeness = off ? 'stale-offline' : 'complete';
    const nextSig = `${plotSpecSignature(spec)}\x02${completeness}\x02${spec ? '' : `${hLoad ? 1 : 0}:${off ? 1 : 0}:${hErr}:${this.#plotDim}:${win}:${activeMode}`}`;
    if (nextSig === this.#lastHistoryPlotSig) return;
    this.#lastHistoryPlotSig = nextSig;

    if (spec && spec.pointCount > 0) {
      refs.state.hidden = true;
      refs.retry.hidden = true;
      refs.plot.hidden = false;
      const singlePt = spec.pointCount === 1;
      refs.section.toggleAttribute('data-single-point', singlePt);
      refs.plot.setProps({
        marks: spec.marks,
        x: spec.x,
        y: spec.y,
        legend: true,
        title: spec.title,
        completeness,
      });
      if (singlePt) {
        refs.note.textContent = '1 sample recorded in this window — line appears once 2+ samples arrive.';
        refs.note.hidden = false;
      } else {
        refs.note.textContent = '';
        refs.note.hidden = true;
      }
      return;
    }

    refs.section.removeAttribute('data-single-point');
    refs.note.textContent = '';
    refs.note.hidden = true;
    refs.plot.hidden = true;
    refs.state.hidden = false;
    const winLabel = win === '5m' ? '1h' : win;
    const dimLabel = SLOT_METRIC_META[this.#plotDim].shortLabel;
    if (hLoad) {
      refs.state.dataset['state'] = 'loading';
      refs.state.setAttribute('aria-busy', 'true');
      refs.stateText.textContent = 'Loading slot history…';
      refs.retry.hidden = true;
    } else if (off) {
      refs.state.dataset['state'] = 'offline';
      refs.state.removeAttribute('aria-busy');
      refs.stateText.textContent = `${MISSING_VALUE} Slot history unavailable offline.`;
      refs.retry.hidden = true;
    } else if (hErr) {
      refs.state.dataset['state'] = 'error';
      refs.state.removeAttribute('aria-busy');
      refs.stateText.textContent = `Unable to load slot history: ${hErr}`;
      refs.retry.hidden = false;
    } else {
      refs.state.dataset['state'] = 'empty';
      refs.state.removeAttribute('aria-busy');
      refs.stateText.textContent =
        activeMode === 'remaining'
          ? `${MISSING_VALUE} No historical quota snapshots (${winLabel}).`
          : `${MISSING_VALUE} No historical ${dimLabel} samples (${winLabel}).`;
      refs.retry.hidden = true;
    }
  }

  #syncRefreshUi(emitTopbar = true): void {
    if (!this.#built) return;
    const refreshing = this.refreshing;
    const off = this.offline;
    const busy = refreshing || this.loading;
    const label = off ? OFF_MSG : refreshing ? 'Refreshing quota…' : 'Refresh quota';
    this.#refreshBtn!.loading = busy;
    this.#refreshBtn!.disabled = off;
    if (busy) this.#refreshBtn!.setAttribute('aria-busy', 'true');
    else this.#refreshBtn!.removeAttribute('aria-busy');
    this.#refreshBtn!.setAttribute('aria-label', label);
    this.#refreshBtn!.title = label;
    if (this.#refreshLabel) {
      this.#refreshLabel.textContent = refreshing ? 'Refreshing…' : 'Refresh';
    }
    if (this.#inlineRetryBtn) {
      this.#inlineRetryBtn.loading = refreshing;
      this.#inlineRetryBtn.disabled = off;
      this.#inlineRetryBtn.title = off ? OFF_MSG : '';
    }
    this.#statePrimaryBtn!.loading = refreshing;
    this.#statePrimaryBtn!.disabled = off;
    this.#statePrimaryBtn!.title = off ? OFF_MSG : '';
    if (this.#drawer) {
      this.#drawer.refreshing = refreshing;
      this.#drawer.offline = off;
    }
    if (emitTopbar && this.#hasRendered) {
      this.#emitViewActions(this.dataset['inShell'] === 'true', busy, refreshing);
    }
  }

  #renderSlots(snap: QuotaSnapshot, inShell: boolean): void {
    const q = this.#query.trim();
    const totalSlots = snap.scopes.sharedSlot;
    const filtered = filterQuotaBuckets(snap, {
      scope: 'shared-slot',
      includeHidden: false,
      ...(q ? { query: q } : {}),
    });
    const slotBuckets = filtered.map((f) => f.bucket);
    const hasSlots = slotBuckets.length > 0;
    const showSearch = this.#query.length > 0 && totalSlots > 0;
    this.toggleAttribute('data-compact-slots', hasSlots);
    this.#syncTitlebar(inShell, showSearch);

    if (!hasSlots) {
      this.#lastSlotSnap = null;
      this.#lastSlotWindow = '';
      this.#lastSlotQuery = '';
      this.#lastSlotSig = '';
      this.#slotPanelWrap!.hidden = true;
      this.#slotPanelWrap!.replaceChildren();
      this.#clearHistory();
      if (totalSlots > 0 && q) {
        this.#showFilterEmpty('search', 'No matching slots', 'No shared-slot pools match the current filter.', 'clear', 'Clear filters');
      } else {
        const desc = snap.models.length > 0
          ? 'No shared-slot pools are configured for this workspace.'
          : 'No shared-slot pools have been reported yet.';
        this.#showFilterEmpty('gauge', 'No shared slots', desc, 'refresh', 'Refresh');
      }
      return;
    }

    this.#hideFilterEmpty();
    this.#slotPanelWrap!.hidden = false;
    const wrap = this.#slotPanelWrap!;
    if (
      this.#lastSlotSnap !== snap ||
      this.#lastSlotWindow !== this.window ||
      this.#lastSlotQuery !== q ||
      wrap.childElementCount === 0
    ) {
      const { sig: slotSig, ages } = slotGuardrailsSignature(snap, slotBuckets, this.window);
      this.#lastSlotSnap = snap;
      this.#lastSlotWindow = this.window;
      this.#lastSlotQuery = q;
      if (slotSig === this.#lastSlotSig && wrap.childElementCount > 0) {
        patchSlotGuardrailsAges(wrap, ages);
      } else {
        this.#lastSlotSig = slotSig;
        const doc = this.ownerDocument;
        const nextPanel = renderSlotGuardrailsPanel(doc, {
          snapshot: snap,
          buckets: slotBuckets,
          window: this.window,
          onChangeWindow: (w) => this.#changeWindow(w, true),
          onInspectPool: (bk, mid, op) => {
            this.inspectPool(bk, mid ?? null, op ?? null);
          },
        });
        const active = doc.activeElement instanceof HTMLElement && wrap.contains(doc.activeElement)
          ? doc.activeElement
          : null;
        const focusPart = active?.getAttribute('data-part') ?? '';
        const focusBucket = active?.closest<HTMLElement>('[data-bucket-key]')?.dataset['bucketKey'] ?? '';
        const focusTabId = active?.getAttribute('role') === 'tab' ? (active.dataset['tabId'] ?? active.textContent?.trim() ?? '') : '';
        wrap.replaceChildren(nextPanel);
        if (active) {
          let restore: HTMLElement | null = null;
          if (focusTabId) {
            restore = [...wrap.querySelectorAll<HTMLElement>('[role="tab"]')].find(
              (t) => (t.dataset['tabId'] ?? t.textContent?.trim() ?? '') === focusTabId,
            ) ?? null;
          } else if (focusPart) {
            const scopeEl = focusBucket
              ? wrap.querySelector<HTMLElement>(`[data-bucket-key="${cssEsc(focusBucket)}"]`)
              : wrap;
            restore = scopeEl?.querySelector<HTMLElement>(`[data-part="${cssEsc(focusPart)}"]`) ?? null;
          }
          restore?.focus({ preventScroll: true });
        }
      }
    }

    this.#renderSlotHistory(snap, slotBuckets);
  }

  #syncSearchState(): void {
    const q = this.#query.trim();
    const active = this.#query.length > 0;
    if (this.#searchFilter.peek() !== q) this.#searchFilter.value = q;
    if (this.#searchActive.peek() !== active) this.#searchActive.value = active;
    this.#searchVersion.value = this.#searchVersion.peek() + 1;
  }

  #buildSearchItems(): readonly PageSearchItem[] {
    const out: PageSearchItem[] = [];
    for (const f of filterQuotaBuckets(this.#snapshot, { scope: 'shared-slot', includeHidden: false })) {
      const b = f.bucket;
      out.push({
        id: `quota:slot:${b.bucketKey}`,
        label: b.displayName || b.bucketId,
        description: [b.provider, b.freshnessText].filter(Boolean).join(' \u00b7 '),
        category: 'Quota',
        icon: 'gauge',
        badge: 'Slot',
        keywords: [b.bucketId, b.bucketKey, b.provider, ...b.models.map((m) => m.id)],
        tags: collectSlotSearchTags(b),
        onSelect: () => { this.inspectPool(b.bucketKey); },
      });
    }
    return out;
  }

  #isHiddenOrDetached(): boolean {
    return !this.isConnected || Boolean(this.hidden) || Boolean(this.closest('[hidden]'));
  }

  #disarmRevealObserver(): void {
    this.#hiddenObs?.disconnect();
    this.#hiddenObs = null;
    this.#hiddenRo?.disconnect();
    this.#hiddenRo = null;
  }

  #armRevealObserver(): void {
    if (!this.isConnected || this.#hiddenObs || this.#hiddenRo) return;
    const flush = (): void => {
      if (!this.#pendingHiddenRender || this.#isHiddenOrDetached()) return;
      this.#render();
      if (this.#snapshot.scopes.sharedSlot > 0) this.#requestHistory(false);
    };
    if (typeof MutationObserver === 'function') {
      const obs = new MutationObserver(flush);
      for (let n: Element | null = this; n; n = n.parentElement) {
        obs.observe(n, { attributes: true, attributeFilter: ['hidden'] });
      }
      this.#hiddenObs = obs;
    }
    if (typeof ResizeObserver === 'function') {
      const ro = new ResizeObserver((entries) => {
        const cr = entries[0]?.contentRect;
        if (cr && cr.width === 0 && cr.height === 0) return;
        flush();
      });
      ro.observe(this);
      this.#hiddenRo = ro;
    }
  }

  #render(): void {
    if (!this.#built || !this.isConnected) return;
    if (this.#isHiddenOrDetached()) {
      if (this.#snapshot.buckets.length === 0 && this.#snapshot.models.length === 0) {
        this.#clearPanels();
      }
      this.#pendingHiddenRender = true;
      this.#armRevealObserver();
      return;
    }
    if (this.#pendingHiddenRender) {
      this.#pendingHiddenRender = false;
      this.#disarmRevealObserver();
    }
    if (this.#pendingDrawerSync) {
      this.#pendingDrawerSync = false;
      this.#drawer?.updateSnapshot(this.#snapshot);
      if (this.#drawer?.open && this.#drawer.currentBucket) {
        this.#emitDetailBreadcrumb(this.#drawer.currentBucket, this.#drawer.focusedModelId);
      }
    }
    const snap = this.#snapshot;
    const busy = this.refreshing || this.loading;
    this.#syncRefreshUi(false);

    const inShell = Boolean(this.closest('[data-widget="workbench.shell"]'));
    this.dataset['inShell'] = inShell ? 'true' : 'false';
    this.#refreshBtn!.hidden = inShell;
    if (this.#barLeadEl) this.#barLeadEl.hidden = inShell;

    this.dataset['scope'] = 'shared-slot';
    this.#syncSearchState();

    const hasAnyData = snap.buckets.length > 0 || snap.models.length > 0;
    const hasActiveData = snap.buckets.length > 0;
    const isInitialLoading = this.loading && (!this.#hasData || !hasActiveData);
    const errMsg = this.error.trim();

    this.#hasRendered = true;
    this.#emitViewActions(inShell, busy, this.refreshing);

    // State 1: Initial loading (quiet for LOADING_DELAY_MS, then delayed skeleton).
    if (isInitialLoading || !hasAnyData) {
      this.#syncTitlebar(inShell, false);
      if (!hasAnyData) this.#clearPanels();
      this.#contentEl!.hidden = this.#inlineErrorEl!.hidden = true;
      if (isInitialLoading) {
        delete this.#contentEl!.dataset['reveal'];
        this.#setState('loading');
        this.toggleAttribute('data-compact-slots', true);
        this.#syncLoadingDelay();
        this.#stateCard!.hidden = true;
        return;
      }
      // States 2 & 3: Blocking offline/error card, or calm empty state with zero pools/models.
      this.#clearLoadingTimer();
      this.removeAttribute('data-loading-shown');
      this.#loadingEl!.hidden = true;
      this.#loadingSince = null;
      this.removeAttribute('data-compact-slots');
      const isOff = this.offline;
      const isErr = Boolean(errMsg || (isOff && !this.#hasData));
      const kind = isErr ? (isOff ? 'offline' : 'error') : 'empty';
      this.#setState(kind);
      const card = this.#stateCard!;
      card.hidden = false;
      card.kind = kind;
      card.icon = isErr ? (isOff ? 'wifi-off' : '') : 'gauge';
      card.title = isErr
        ? (isOff ? 'Quota not available offline' : 'Unable to load quota telemetry')
        : 'No model providers configured';
      card.description = isErr
        ? (isOff ? (errMsg || 'Quota telemetry has not been cached on this device yet. Reconnect to load it.') : errMsg)
        : 'Configure a model provider in Settings, or refresh to check current shared slots.';
      this.#statePrimaryLabel!.textContent = isErr ? 'Retry' : 'Refresh';
      const pb = this.#statePrimaryBtn!;
      pb.disabled = isOff;
      pb.title = isOff ? OFF_MSG : '';
      pb.setAttribute('aria-label', isOff ? OFF_MSG : (isErr ? 'Retry loading quota' : 'Refresh quota'));
      this.#stateSecondaryBtn!.hidden = isErr;
      return;
    }
    this.#clearLoadingTimer();
    this.removeAttribute('data-loading-shown');
    this.#loadingEl!.hidden = true;

    // Non-blocking inline error if refresh failed over existing data.
    const activeEl = this.ownerDocument.activeElement;
    if (!this.#stateCard!.hidden && activeEl && this.#stateCard!.contains(activeEl)) {
      this.#focusRefreshTrigger();
    }
    this.#stateCard!.hidden = true;
    this.#contentEl!.hidden = false;
    if (!this.#revealed) {
      this.#revealed = true;
      if (
        this.#loadingSince !== null &&
        performance.now() - this.#loadingSince >= LOADING_DELAY_MS &&
        tierDurationMs('normal', this.#contentEl!) > 0
      ) {
        const el = this.#contentEl!;
        const sig = this.connectSignal;
        const clear = (): void => { delete el.dataset['reveal']; };
        el.dataset['reveal'] = 'ready';
        el.addEventListener('transitionend', clear, sig ? { once: true, signal: sig } : { once: true });
        el.addEventListener('transitioncancel', clear, sig ? { once: true, signal: sig } : { once: true });
      }
    }
    this.#loadingSince = null;
    if (errMsg) {
      this.#inlineErrorEl!.hidden = false;
      this.#inlineErrorText!.textContent = errMsg;
    } else {
      if (!this.#inlineErrorEl!.hidden && activeEl && this.#inlineErrorEl!.contains(activeEl)) {
        this.#focusRefreshTrigger();
      }
      this.#inlineErrorEl!.hidden = true;
    }

    const allUnmetered = snap.visibleBuckets.length > 0 && snap.visibleBuckets.every((b) => b.isUnmetered);
    this.#setState(allUnmetered ? 'unmetered' : snap.kpi.stalePools > 0 ? 'stale' : 'ready');

    this.#renderSlots(snap, inShell);
  }
}

export function defineModelsQuotaView(): typeof ImpModelsQuotaView {
  return defineComponent(IMP_MODELS_QUOTA_VIEW_TAG, ImpModelsQuotaView);
}

defineModelsQuotaView();
