// Capability-driven #/quota view: titlebar, 4-card <imp-kpi> strip, conditional <imp-plot>, unified <imp-table> & <imp-drawer> (todo/WORKBENCH.md §§4.2-4.5).

import type { DrivableSpec, JsonObject } from '@imp/core/drivable';
import { MISSING_VALUE, formatNumber, formatPercent, formatSI } from '@imp/core/format';
import { type ImpBadge, defineBadge } from '@imp/components/badge';
import { type ImpButton, defineButton } from '@imp/components/button';
import { ImpElement, type PropSpec, defineComponent } from '@imp/components/element';
import { defineIcon } from '@imp/components/icon';
import { type ImpInput, type InputValueDetail, defineInput } from '@imp/components/input';
import { type ImpKpi, defineKpi } from '@imp/components/kpi';
import { type ImpMeter, defineMeter } from '@imp/components/meter';
import { type ImpPlot, definePlot } from '@imp/components/plot';
import '@imp/components/select';
import type { ImpSelect, SelectOption } from '@imp/components/select';
import { defineSkeleton } from '@imp/components/skeleton';
import { type ImpStateCard, defineStateCard } from '@imp/components/state_card';
import { type ImpTable, type TableColumn, type TableSortKey, defineTable } from '@imp/components/table';
import { type ImpTabs, type TabsChangeDetail, defineTabs } from '@imp/components/tabs';
import {
  type ImpModelsQuotaDrawer,
  type ModelSetDefaultDetail,
  defineModelsQuotaDrawer,
} from './quota_drawer';
import {
  type ProjectedBucket,
  type ProjectedModel,
  type QuotaDataInput,
  type QuotaScopeFilter,
  type QuotaSnapshot,
  type QuotaWindowId,
  type SlotMetricKey,
  SLOT_METRIC_META,
  UNTRACKED_429_HINT,
  USAGE_5M_DANGER_PCT,
  USAGE_5M_WARN_PCT,
  evaluateQuotaRisk,
  formatShortDuration,
  isSafeRecordKey,
  normalizeScopeFilter,
  normalizeWindowId,
} from './quota_model';
import { computeSlotScopeKpis, renderSlotGuardrailsPanel } from './quota_guardrails';
import { type QuotaPlotMetric, buildQuotaPlotSpec, filterQuotaBuckets } from './quota_query';
import type { QuotaNavigateDetail, QuotaRefreshDetail } from './quota_pill';

export const IMP_MODELS_QUOTA_VIEW_TAG = 'imp-models-quota-view' as const;

export interface QuotaRouteState {
  readonly scope?: QuotaScopeFilter;
  readonly window?: QuotaWindowId;
  readonly query?: string;
  readonly pool?: string | null;
  readonly model?: string | null;
}

export interface QuotaWindowChangeDetail {
  readonly window: QuotaWindowId;
}

interface QuotaGridRow {
  readonly key: string;
  readonly kind: 'pool' | 'model';
  readonly bucket: ProjectedBucket;
  readonly model?: ProjectedModel;
  readonly expanded?: boolean;
  readonly highlighted?: boolean;
}

const WINDOW_OPTIONS: readonly SelectOption[] = [
  { value: '5m', label: '5m' },
  { value: '1h', label: '1h' },
  { value: '6h', label: '6h' },
  { value: '24h', label: '24h' },
  { value: '7d', label: '7d' },
];

const METRIC_LABELS: Readonly<Record<QuotaPlotMetric, string>> = {
  remaining: 'Remaining',
  guardrail: 'Guardrail',
  pool: 'Pool rate',
  usage: 'Usage',
  errors429: '429s',
};

export function parseQuotaParams(params: Readonly<Record<string, unknown>>): QuotaRouteState {
  const str = (k: string): string | null => {
    const v = params[k];
    return typeof v === 'string' && v.length > 0 ? v : null;
  };
  const rawScope = str('scope');
  const rawTab = str('tab');
  const rawView = str('view');
  const scope: QuotaScopeFilter | undefined =
    rawScope !== null
      ? normalizeScopeFilter(rawScope)
      : rawTab === 'guardrails' || rawTab === 'guardrail'
        ? 'guardrails'
        : rawTab === 'slots'
          ? 'shared-slot'
          : rawTab === 'models'
            ? 'all'
            : rawView === 'guardrails'
              ? 'guardrails'
              : undefined;
  const rawWin = str('window');
  const rawStatus = str('status');
  const baseQ = str('q') ?? '';
  const query =
    rawStatus && rawStatus !== 'all' && !/\bstatus:/i.test(baseQ)
      ? `${baseQ ? `${baseQ} ` : ''}status:${rawStatus}`
      : baseQ;
  const pool = str('focus') ?? str('pool');
  const model = str('model');
  return {
    ...(scope !== undefined ? { scope } : {}),
    ...(rawWin !== null ? { window: normalizeWindowId(rawWin) } : {}),
    ...(query ? { query } : {}),
    ...(pool ? { pool } : {}),
    ...(model ? { model } : {}),
  };
}

function searchParamsToRecord(sp: URLSearchParams): Readonly<Record<string, string>> {
  const obj = Object.create(null) as Record<string, string>;
  for (const [k, v] of sp.entries()) {
    if (isSafeRecordKey(k)) obj[k] = v;
  }
  return obj;
}

export function parseQuotaRoute(urlOrHash: string): QuotaRouteState | null {
  const raw = urlOrHash.trim();
  if (!raw) return null;
  if (raw.startsWith('?') || raw.includes('?view=') || raw.includes('&view=')) {
    const qIdx = raw.indexOf('?');
    const sp = new URLSearchParams(qIdx >= 0 ? raw.slice(qIdx + 1) : raw);
    const v = sp.get('view');
    if (v !== 'quota' && v !== 'guardrails') return null;
    return parseQuotaParams(searchParamsToRecord(sp));
  }
  const clean = raw.startsWith('#') ? raw.slice(1) : raw;
  const qIdx = clean.indexOf('?');
  const path = (qIdx >= 0 ? clean.slice(0, qIdx) : clean).replace(/\/+$/, '');
  if (path !== '/quota' && path !== '/guardrails') return null;
  const sp = new URLSearchParams(qIdx >= 0 ? clean.slice(qIdx + 1) : '');
  const rec = searchParamsToRecord(sp);
  if (path === '/guardrails' && rec['scope'] === undefined && rec['tab'] === undefined) {
    return parseQuotaParams({ ...rec, tab: 'guardrails' });
  }
  return parseQuotaParams(rec);
}

export function formatQuotaRoute(route: QuotaRouteState): string {
  const params = new URLSearchParams();
  params.set('view', 'quota');
  if (route.scope === 'guardrails') params.set('tab', 'guardrails');
  else if (route.scope === 'shared-slot') params.set('tab', 'slots');
  else if (route.scope === 'per-user') params.set('scope', 'per-user');
  if (route.window && route.window !== '24h') params.set('window', route.window);
  if (route.query?.trim()) params.set('q', route.query.trim());
  if (route.pool) params.set('focus', route.pool);
  if (route.model) params.set('model', route.model);
  return `?${params.toString()}`;
}

function poolStatusBadge(doc: Document, b: ProjectedBucket): ImpBadge | null {
  let label = '';
  if (b.health === 'blocked') label = 'Blocked';
  else if (b.health === 'exhausted') label = 'Exhausted';
  else if (b.health === 'danger') label = 'Critical';
  else if (b.health === 'warn') label = 'Low';
  else if (b.windowExpired) label = 'Reset passed';
  if (!label) return null;
  const badge = doc.createElement('imp-badge') as ImpBadge;
  badge.setAttribute('size', 'sm');
  badge.setAttribute('tone', b.tone);
  badge.setAttribute('dot', '');
  badge.textContent = label;
  return badge;
}

function comparePoolsBySort(a: ProjectedBucket, b: ProjectedBucket, sort: TableSortKey): number {
  const sign = sort.dir === 'desc' ? -1 : 1;
  const numCmp = (x: number | null, y: number | null): number => {
    if (x === null && y === null) return 0;
    if (x === null) return 1;
    if (y === null) return -1;
    return (x - y) * sign;
  };
  switch (sort.id) {
    case 'pool':
      return a.displayName.localeCompare(b.displayName) * sign;
    case 'scope':
      return a.scopeLabel.localeCompare(b.scopeLabel) * sign;
    case 'remaining':
      return numCmp(a.remainingPct ?? (a.maxProximity !== null ? (1 - a.maxProximity) * 100 : null), b.remainingPct ?? (b.maxProximity !== null ? (1 - b.maxProximity) * 100 : null));
    case 'reset':
      return numCmp(a.resetInMs, b.resetInMs);
    case 'guardrail':
      return numCmp(a.circuitRemainingMs !== null ? 999 : a.maxProximity, b.circuitRemainingMs !== null ? 999 : b.maxProximity);
    case 'errors429':
      return numCmp(a.userQuota429Count1h, b.userQuota429Count1h);
    case 'freshness':
      return numCmp(a.ageMs, b.ageMs);
    default:
      return (a.sortRank - b.sortRank) * sign;
  }
}

export class ImpModelsQuotaView extends ImpElement {
  static override readonly props: Readonly<Record<string, PropSpec>> = Object.freeze({
    loading: { kind: 'boolean' },
    refreshing: { kind: 'boolean' },
    readOnly: { kind: 'boolean', attr: 'read-only' },
    error: { kind: 'string', default: '' },
    window: { kind: 'string', default: '24h', values: ['5m', '1h', '6h', '24h', '7d'] },
    scope: { kind: 'string', default: 'all', values: ['all', 'per-user', 'shared-slot', 'guardrails'] },
  });

  declare loading: boolean;
  declare refreshing: boolean;
  declare readOnly: boolean;
  declare error: string;
  declare window: QuotaWindowId;
  declare scope: QuotaScopeFilter;

  #snapshot: QuotaSnapshot = evaluateQuotaRisk({});
  #hasData = false;
  #query = '';
  #showHidden = false;
  #expanded = new Set<string>();
  #highlightedKey: string | null = null;
  #sort: readonly TableSortKey[] = [];
  #plotMetric: QuotaPlotMetric | undefined = undefined;
  #plotDim: SlotMetricKey = 'input_tps';
  #kpiFocusKey: string | null = null;
  #scopeTabsSig = '';
  #lastInput: QuotaDataInput | null = null;
  #lastNowMs: number | undefined = undefined;
  #rowByKey = new Map<string, QuotaGridRow>();

  #built = false;
  #scopeTabs: ImpTabs | null = null;
  #searchInput: ImpInput | null = null;
  #windowSelect: ImpSelect | null = null;
  #refreshBtn: ImpButton | null = null;
  #refreshLabel: HTMLSpanElement | null = null;
  #inlineErrorEl: HTMLDivElement | null = null;
  #inlineErrorText: HTMLSpanElement | null = null;
  #loadingEl: HTMLDivElement | null = null;
  #stateCard: ImpStateCard | null = null;
  #statePrimaryBtn: ImpButton | null = null;
  #stateSecondaryBtn: ImpButton | null = null;
  #contentEl: HTMLDivElement | null = null;
  #kpiConstrained: ImpKpi | null = null;
  #kpiLowest: ImpKpi | null = null;
  #kpi429: ImpKpi | null = null;
  #kpiFreshness: ImpKpi | null = null;
  #plotSection: HTMLElement | null = null;
  #plotTitle: HTMLHeadingElement | null = null;
  #plotDimTabs: ImpTabs | null = null;
  #plotTabs: ImpTabs | null = null;
  #plotEl: ImpPlot | null = null;
  #slotPanelWrap: HTMLDivElement | null = null;
  #tableWrap: HTMLDivElement | null = null;
  #table: ImpTable<QuotaGridRow> | null = null;
  #filterEmpty: ImpStateCard | null = null;
  #footerEl: HTMLDivElement | null = null;
  #hiddenBtn: ImpButton | null = null;
  #drawer: ImpModelsQuotaDrawer | null = null;
  #pendingDeepLink: { readonly pool?: string; readonly model?: string } | null = null;
  #lastAppliedDeepLinkKey = '';
  #routeHasFocus = false;
  #closingFromRoute = false;

  get snapshot(): QuotaSnapshot {
    return this.#snapshot;
  }

  set snapshot(next: QuotaSnapshot) {
    this.#snapshot = next;
    this.#hasData = true;
    if (this.window !== next.windowId) this.window = next.windowId;
    const pending = next.buckets.length > 0 ? this.#pendingDeepLink : null;
    if (pending) {
      this.#pendingDeepLink = null;
      const handled =
        (pending.model ? this.focusModel(pending.model, { openDrawer: Boolean(pending.pool) }) : false) ||
        (pending.pool ? this.inspectPool(pending.pool) : false);
      if (handled) {
        if (this.isConnected) this.#drawer?.updateSnapshot(next);
        this.bumpEpoch();
        return;
      }
    }
    if (this.isConnected) {
      this.#render();
      this.#drawer?.updateSnapshot(next);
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

  get showHidden(): boolean {
    return this.#showHidden;
  }

  set showHidden(next: boolean) {
    const b = Boolean(next);
    if (this.#showHidden === b) return;
    this.#showHidden = b;
    if (this.isConnected) this.#render();
    this.bumpEpoch();
  }

  get expandedPools(): readonly string[] {
    return [...this.#expanded];
  }

  get highlightedKey(): string | null {
    return this.#highlightedKey;
  }

  get drawerElement(): ImpModelsQuotaDrawer | null {
    return this.#drawer;
  }

  get tableElement(): ImpTable<QuotaGridRow> | null {
    return this.#table;
  }

  setData(input: QuotaDataInput, opts?: { readonly nowMs?: number; readonly window?: QuotaWindowId }): QuotaSnapshot {
    this.#lastInput = input;
    this.#lastNowMs = opts?.nowMs;
    const win = opts?.window ?? this.window;
    if (this.window !== win) this.window = win;
    const snap = evaluateQuotaRisk(input, {
      ...(opts?.nowMs !== undefined ? { nowMs: opts.nowMs } : {}),
      window: win,
      previous: this.#snapshot.hysteresis,
    });
    this.error = '';
    this.loading = false;
    this.snapshot = snap;
    return snap;
  }

  togglePool(bucketKey: string, force?: boolean): boolean {
    const next = force ?? !this.#expanded.has(bucketKey);
    if (next) this.#expanded.add(bucketKey);
    else this.#expanded.delete(bucketKey);
    if (this.isConnected) this.#render();
    this.bumpEpoch();
    return next;
  }

  inspectPool(bucketKey: string, focusModelId: string | null = null, opener: HTMLElement | null = null): boolean {
    const target = this.#snapshot.buckets.find((b) => b.bucketKey === bucketKey || b.bucketId === bucketKey);
    if (!target) return false;
    if (target.hidden) this.#showHidden = true;
    this.#highlightedKey = focusModelId ? `model:${target.bucketKey}:${focusModelId}` : `pool:${target.bucketKey}`;
    this.#pendingDeepLink = null;
    if (focusModelId) this.#expanded.add(target.bucketKey);
    if (this.isConnected) {
      const active = this.ownerDocument.activeElement;
      const pre =
        opener ??
        (active instanceof HTMLElement && this.contains(active) && !this.#drawer?.contains(active) ? active : null);
      this.#render();
      const bSel = `[data-part="inspect-btn"][data-bucket-key="${CSS.escape(target.bucketKey)}"]`;
      const post =
        pre && pre.isConnected
          ? pre
          : (focusModelId
              ? this.querySelector<HTMLElement>(`${bSel}[data-model-id="${CSS.escape(focusModelId)}"]`)
              : null) ??
            this.querySelector<HTMLElement>(`${bSel}:not([data-model-id])`) ??
            this.querySelector<HTMLElement>(bSel);
      this.#table?.scrollToRow(this.#highlightedKey, 'nearest');
      this.#drawer?.inspect(this.#snapshot, target.bucketKey, focusModelId, post);
    }
    this.bumpEpoch();
    return true;
  }

  focusModel(modelId: string, opts?: { readonly openDrawer?: boolean }): boolean {
    const q = modelId.trim();
    if (!q) return false;
    const lower = q.toLowerCase();
    for (const b of this.#snapshot.buckets) {
      const m = b.models.find((cand) => cand.id === q || cand.id.toLowerCase() === lower);
      if (!m) continue;
      this.#pendingDeepLink = null;
      if (b.hidden) this.#showHidden = true;
      if (this.scope !== 'all' && !(this.scope === 'guardrails' && b.scopeCategory === 'shared-slot') && b.scopeCategory !== this.scope) {
        this.scope = 'all';
      }
      this.#expanded.add(b.bucketKey);
      this.#highlightedKey = `model:${b.bucketKey}:${m.id}`;
      if (this.isConnected) {
        this.#render();
        this.#table?.scrollToRow(this.#highlightedKey, 'nearest');
        if (opts?.openDrawer) this.#drawer?.inspect(this.#snapshot, b.bucketKey, m.id);
      }
      this.bumpEpoch();
      return true;
    }
    return false;
  }

  applyRoute(route: QuotaRouteState): void {
    this.#pendingDeepLink = null;
    if (route.scope !== undefined) this.scope = route.scope;
    if (route.window !== undefined && route.window !== this.window) this.#changeWindow(route.window, false);
    if (route.query !== undefined) {
      this.#query = route.query;
      if (this.#searchInput) this.#searchInput.value = route.query;
    }
    const focusKey = route.pool || route.model ? `${route.pool ?? ''}\0${route.model ?? ''}` : '';
    this.#routeHasFocus = Boolean(route.pool || route.model);
    if (!focusKey) {
      this.#lastAppliedDeepLinkKey = '';
      if (this.#drawer?.open) {
        this.#closingFromRoute = true;
        try {
          this.#drawer.close();
        } finally {
          this.#closingFromRoute = false;
        }
      }
      if (this.isConnected) this.#render();
      return;
    }
    // Only open a deep-linked slide-over ONCE per unique focus target; subsequent route/SSE
    // notifications carrying the same focus key never re-open a dismissed slide-over.
    if (focusKey === this.#lastAppliedDeepLinkKey) {
      if (this.isConnected) this.#render();
      return;
    }
    if (route.model) {
      if (this.focusModel(route.model, { openDrawer: Boolean(route.pool) })) {
        this.#lastAppliedDeepLinkKey = focusKey;
        return;
      }
    }
    if (route.pool) {
      if (this.inspectPool(route.pool)) {
        this.#lastAppliedDeepLinkKey = focusKey;
        return;
      }
    }
    if ((route.pool || route.model) && this.#snapshot.buckets.length === 0) {
      this.#pendingDeepLink = {
        ...(route.pool ? { pool: route.pool } : {}),
        ...(route.model ? { model: route.model } : {}),
      };
      this.#lastAppliedDeepLinkKey = focusKey;
    }
    if (this.isConnected) this.#render();
  }

  clearFilters(): void {
    this.#query = '';
    this.scope = 'all';
    if (this.#searchInput) this.#searchInput.value = '';
    if (this.isConnected) this.#render();
    this.#emitRoute();
    this.bumpEpoch();
  }

  protected override setup(signal: AbortSignal): void {
    defineIcon();
    defineBadge();
    defineButton();
    defineInput();
    defineKpi();
    defineMeter();
    definePlot();
    defineSkeleton();
    defineStateCard();
    defineTable();
    defineTabs();
    defineModelsQuotaDrawer();

    if (!this.#built) this.#buildDom();

    this.#scopeTabs!.addEventListener(
      'imp-change',
      (ev) => {
        const val = normalizeScopeFilter((ev as CustomEvent<TabsChangeDetail>).detail.value);
        // Single-action tab switching: always clear any prior `&focus=` / open slide-over so
        // tapping a tab only switches the main Quota tab and never spawns/re-opens a modal.
        this.#pendingDeepLink = null;
        this.#lastAppliedDeepLinkKey = '';
        if (this.#drawer?.open) {
          this.#closingFromRoute = true;
          try {
            this.#drawer.close();
          } finally {
            this.#closingFromRoute = false;
          }
        }
        if (this.scope !== val || this.#routeHasFocus) {
          this.scope = val;
          this.#routeHasFocus = false;
          this.#emitRoute();
        }
      },
      { signal },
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

    this.#windowSelect!.addEventListener(
      'imp-change',
      (ev) => {
        const val = normalizeWindowId((ev as CustomEvent<{ value: string }>).detail.value);
        this.#changeWindow(val, true);
      },
      { signal },
    );

    this.#refreshBtn!.addEventListener('click', () => this.#requestRefresh(), { signal });

    this.#kpiLowest!.addEventListener(
      'click',
      () => {
        const key = this.#kpiFocusKey ?? this.#snapshot.kpi.maxUsage5mBucketKey ?? this.#snapshot.kpi.lowestBucketKey;
        if (key) this.inspectPool(key);
      },
      { signal },
    );
    this.#kpiLowest!.addEventListener(
      'keydown',
      (ev) => {
        if (ev.key !== 'Enter' && ev.key !== ' ') return;
        const key = this.#kpiFocusKey ?? this.#snapshot.kpi.maxUsage5mBucketKey ?? this.#snapshot.kpi.lowestBucketKey;
        if (key) {
          ev.preventDefault();
          this.inspectPool(key);
        }
      },
      { signal },
    );

    this.#plotDimTabs!.addEventListener(
      'imp-change',
      (ev) => {
        this.#plotDim = (ev as CustomEvent<TabsChangeDetail>).detail.value as SlotMetricKey;
        this.#render();
      },
      { signal },
    );

    this.#plotTabs!.addEventListener(
      'imp-change',
      (ev) => {
        const m = (ev as CustomEvent<TabsChangeDetail>).detail.value as QuotaPlotMetric;
        this.#plotMetric = m;
        this.#render();
      },
      { signal },
    );

    this.#table!.addEventListener(
      'imp-sort',
      (ev) => {
        this.#sort = (ev as CustomEvent<{ sort: readonly TableSortKey[] }>).detail.sort;
        this.#render();
      },
      { signal },
    );

    this.#table!.addEventListener(
      'imp-action',
      (ev) => {
        const detail = (ev as CustomEvent<{ id: string; itemKey: string }>).detail;
        if (detail.id === 'activate') this.#activateRow(detail.itemKey);
      },
      { signal },
    );

    // Space toggles inline disclosure on the focused pool row (or opens inspector for model rows).
    this.#table!.addEventListener(
      'keydown',
      (ev) => {
        if (ev.key !== ' ' || ev.defaultPrevented) return;
        const target = ev.target as HTMLElement | null;
        if (target?.closest('button, imp-button, a, input')) return;
        const key = this.#table?.focusedItemKey;
        if (key) {
          ev.preventDefault();
          this.#activateRow(key);
        }
      },
      { signal },
    );

    this.#hiddenBtn!.addEventListener(
      'click',
      () => {
        this.showHidden = !this.#showHidden;
      },
      { signal },
    );

    this.#drawer!.addEventListener(
      'imp-close',
      () => {
        this.#pendingDeepLink = null;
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
      if (this.#drawer) this.#drawer.readOnly = this.readOnly;
      void this.error;
      void this.window;
      void this.scope;
      this.#render();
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
        showHidden: this.#showHidden,
        poolCount: this.#snapshot.visibleBuckets.length,
        hiddenCount: this.#snapshot.hiddenCount,
        constrainedCount: this.#snapshot.kpi.constrainedCount,
        drawerOpen: Boolean(this.#drawer?.open),
      }),
      commands: [
        {
          id: 'quota.filter',
          title: 'Filter quota pools',
          description: 'Sets the quota filter query (free text or pool:/provider:/status:/regime:/model: tokens).',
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
          title: 'Set quota scope filter',
          description: 'Switches the quota scope filter (all, per-user, shared-slot, guardrails).',
          door: 'read',
          capabilities: ['ui.read'],
          argsSchema: {
            type: 'object',
            additionalProperties: false,
            required: ['scope'],
            properties: { scope: { type: 'string', enum: ['all', 'per-user', 'shared-slot', 'guardrails'] } },
          },
          run: (args) => {
            this.scope = normalizeScopeFilter(args['scope']);
            this.#emitRoute();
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
          id: 'quota.inspect',
          title: 'Inspect quota pool',
          description: 'Opens the detail drawer for a quota pool (and optional member model).',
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
          description: 'Resets active search query and scope filter.',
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
            this.#requestRefresh();
          },
        },
      ],
    };
  }

  #requestRefresh(): void {
    if (this.refreshing) return;
    this.emit<QuotaRefreshDetail>('imp-quota-refresh', { source: 'view' });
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

  #emitRoute(opts?: { readonly replace?: boolean }): void {
    const route: QuotaRouteState = { scope: this.scope, window: this.window, query: this.#query };
    const url = formatQuotaRoute(route);
    const params: Record<string, string> = { view: 'quota' };
    if (this.scope === 'guardrails') params['tab'] = 'guardrails';
    else if (this.scope === 'shared-slot') params['tab'] = 'slots';
    else if (this.scope === 'per-user') params['scope'] = 'per-user';
    if (this.window !== '24h') params['window'] = this.window;
    if (this.#query.trim()) params['q'] = this.#query.trim();
    this.#routeHasFocus = false;
    this.emit<QuotaNavigateDetail>('imp-quota-navigate', {
      url,
      view: 'quota',
      params: Object.freeze(params),
      ...(opts?.replace ? { replace: true } : {}),
    });
  }

  #activateRow(key: string): void {
    const row = this.#rowByKey.get(key);
    if (!row) return;
    if (row.kind === 'pool') {
      if (row.bucket.models.length > 0) {
        this.togglePool(row.bucket.bucketKey);
      } else {
        this.inspectPool(row.bucket.bucketKey);
      }
    } else if (row.model) {
      this.inspectPool(row.bucket.bucketKey, row.model.id);
    }
  }

  #buildColumns(): readonly TableColumn<QuotaGridRow>[] {
    const doc = this.ownerDocument;
    return [
      {
        id: 'pool',
        header: 'Pool',
        minWidth: 210,
        sortable: true,
        cell: (row) => this.#renderPoolCell(doc, row),
      },
      {
        id: 'scope',
        header: 'Scope',
        width: 136,
        sortable: true,
        cell: (row) => this.#renderScopeCell(doc, row),
      },
      {
        id: 'remaining',
        header: '5m / Left',
        minWidth: 164,
        sortable: true,
        cell: (row) => this.#renderRemainingCell(doc, row),
      },
      {
        id: 'reset',
        header: 'Reset',
        width: 128,
        align: 'end',
        sortable: true,
        cell: (row) => this.#renderResetCell(doc, row),
      },
      {
        id: 'guardrail',
        header: 'Metrics / Guardrail',
        minWidth: 152,
        sortable: true,
        cell: (row) => this.#renderGuardrailCell(doc, row),
      },
      {
        id: 'errors429',
        header: '429 (1h)',
        width: 112,
        align: 'end',
        sortable: true,
        cell: (row) => this.#render429Cell(doc, row),
      },
      {
        id: 'freshness',
        header: 'Freshness',
        width: 124,
        align: 'end',
        sortable: true,
        cell: (row) => this.#renderFreshnessCell(doc, row),
      },
      {
        id: 'inspect',
        header: '',
        width: 56,
        align: 'end',
        cell: (row) => this.#renderInspectCell(doc, row),
      },
    ];
  }

  #renderPoolCell(doc: Document, row: QuotaGridRow): HTMLElement {
    const wrap = doc.createElement('div');
    wrap.setAttribute('data-part', row.kind === 'pool' ? 'cell-pool' : 'cell-model');
    if (row.highlighted) wrap.setAttribute('data-highlighted', '');

    if (row.kind === 'model' && row.model) {
      const m = row.model;
      wrap.dataset['modelId'] = m.id;
      const btn = doc.createElement('button');
      btn.type = 'button';
      btn.setAttribute('data-part', 'model-row-btn');
      const name = doc.createElement('span');
      name.setAttribute('data-part', 'row-title');
      name.textContent = m.displayName;
      btn.append(name);
      if (m.displayName !== m.id) {
        const idEl = doc.createElement('code');
        idEl.setAttribute('data-part', 'row-code');
        idEl.textContent = m.id;
        btn.append(idEl);
      }
      if (m.isDefault) {
        const b = doc.createElement('imp-badge') as ImpBadge;
        b.setAttribute('size', 'sm');
        b.setAttribute('tone', 'accent');
        b.textContent = 'Default';
        btn.append(b);
      }
      btn.addEventListener('click', (ev) => {
        ev.stopPropagation();
        this.inspectPool(row.bucket.bucketKey, m.id);
      });
      wrap.append(btn);
      return wrap;
    }

    const b = row.bucket;
    wrap.dataset['bucketKey'] = b.bucketKey;
    const hasModels = b.models.length > 0;
    const btn = doc.createElement('button');
    btn.type = 'button';
    btn.setAttribute('data-part', 'pool-toggle');
    if (hasModels) {
      btn.setAttribute('aria-expanded', row.expanded ? 'true' : 'false');
      btn.setAttribute('aria-label', `${row.expanded ? 'Collapse' : 'Expand'} ${b.displayName} (${b.models.length} ${b.models.length === 1 ? 'model' : 'models'})`);
      const chev = doc.createElement('imp-icon');
      chev.setAttribute('name', row.expanded ? 'chevron-down' : 'chevron-right');
      chev.setAttribute('size', 'sm');
      btn.append(chev);
    } else {
      btn.setAttribute('aria-label', `Inspect ${b.displayName}`);
      const spacer = doc.createElement('span');
      spacer.setAttribute('data-part', 'chevron-spacer');
      btn.append(spacer);
    }

    const name = doc.createElement('span');
    name.setAttribute('data-part', 'row-title');
    name.textContent = b.displayName;
    btn.append(name);

    const status = poolStatusBadge(doc, b);
    if (status) btn.append(status);
    if (hasModels) {
      const cnt = doc.createElement('span');
      cnt.setAttribute('data-part', 'model-count');
      cnt.textContent = formatNumber(b.models.length);
      btn.append(cnt);
    }

    btn.addEventListener('click', (ev) => {
      ev.stopPropagation();
      if (hasModels) this.togglePool(b.bucketKey);
      else this.inspectPool(b.bucketKey);
    });

    wrap.append(btn);
    return wrap;
  }

  #renderScopeCell(doc: Document, row: QuotaGridRow): HTMLElement {
    const el = doc.createElement('span');
    el.setAttribute('data-part', 'cell-scope');
    if (row.kind === 'model' && row.model) {
      el.textContent = row.model.provider;
      return el;
    }
    const badge = doc.createElement('imp-badge') as ImpBadge;
    badge.setAttribute('size', 'sm');
    badge.setAttribute('tone', 'neutral');
    badge.setAttribute('variant', 'outline');
    badge.textContent = row.bucket.scopeLabel;
    el.append(badge);
    return el;
  }

  #renderRemainingCell(doc: Document, row: QuotaGridRow): HTMLElement {
    const wrap = doc.createElement('div');
    wrap.setAttribute('data-part', 'cell-remaining');
    if (row.kind === 'model' && row.model) {
      const m = row.model;
      const label = doc.createElement('span');
      label.setAttribute('data-part', 'cell-num');
      label.textContent = m.inCooldown
        ? `Cooldown ${m.cooldownRemainingMs !== null ? formatShortDuration(m.cooldownRemainingMs) : ''}`.trim()
        : !m.available
          ? 'Unavailable'
          : m.noLimit
            ? 'Unmetered'
            : m.maxTokens !== null && m.maxTokens > 0
              ? `${formatSI(m.maxTokens)} ctx`
              : 'Ready';
      wrap.append(label);
      return wrap;
    }

    const b = row.bucket;
    if (b.remainingPct !== null && !b.windowExpired && b.regime !== 'unmetered') {
      const meter = doc.createElement('imp-meter') as ImpMeter;
      meter.min = 0;
      meter.max = 100;
      meter.value = b.remainingPct;
      meter.tone = b.severity === 'danger' ? 'danger' : b.severity === 'warn' ? 'warn' : 'ok';
      meter.label = `${b.displayName} remaining`;
      meter.setAttribute('data-part', 'row-meter');
      wrap.append(meter);
    } else if (b.maxUsage5mPct !== null && b.regime !== 'unmetered') {
      const meter = doc.createElement('imp-meter') as ImpMeter;
      meter.min = 0;
      meter.max = 100;
      meter.value = Math.min(100, Math.max(0, b.maxUsage5mPct));
      meter.warnAt = USAGE_5M_WARN_PCT;
      meter.dangerAt = USAGE_5M_DANGER_PCT;
      meter.label = `${b.displayName} 5m usage of level`;
      meter.setAttribute('data-part', 'row-meter');
      wrap.append(meter);
    } else if (b.regime === 'rate_ceiling' && b.utilizationPct15m !== null) {
      const meter = doc.createElement('imp-meter') as ImpMeter;
      meter.min = 0;
      meter.max = 100;
      meter.value = Math.max(0, 100 - b.utilizationPct15m);
      meter.tone = b.severity === 'danger' ? 'danger' : b.severity === 'warn' ? 'warn' : 'ok';
      meter.label = `${b.displayName} headroom`;
      meter.setAttribute('data-part', 'row-meter');
      wrap.append(meter);
    }

    const text = doc.createElement('span');
    text.setAttribute('data-part', 'cell-num');
    if (b.remainingText === MISSING_VALUE) text.setAttribute('data-muted', '');
    text.textContent = b.remainingText;
    wrap.append(text);
    return wrap;
  }

  #renderResetCell(doc: Document, row: QuotaGridRow): HTMLElement {
    const span = doc.createElement('span');
    span.setAttribute('data-part', 'cell-num');
    if (row.kind === 'model' && row.model) {
      const m = row.model;
      span.textContent = m.requestsWindow > 0 ? `${formatSI(m.requestsWindow)} req` : MISSING_VALUE;
      span.setAttribute('data-muted', '');
      return span;
    }
    span.textContent = row.bucket.resetText;
    if (row.bucket.resetExactText) span.title = row.bucket.resetExactText;
    if (row.bucket.resetText === MISSING_VALUE) span.setAttribute('data-muted', '');
    return span;
  }

  #renderGuardrailCell(doc: Document, row: QuotaGridRow): HTMLElement {
    const span = doc.createElement('span');
    span.setAttribute('data-part', 'cell-text');
    if (row.kind === 'model' && row.model) {
      const m = row.model;
      const parts: string[] = [];
      if (m.costShorthand) parts.push(m.costShorthand);
      if (m.tokensWindow > 0) parts.push(`${formatSI(m.tokensWindow)} tok`);
      if (m.cacheHitPct !== null) parts.push(`${formatPercent(m.cacheHitPct / 100, { maxDecimals: 0 })} cached`);
      if (m.activeAgents > 0) parts.push(`${formatNumber(m.activeAgents)} active`);
      span.textContent = parts.join(' · ') || MISSING_VALUE;
      span.setAttribute('data-muted', '');
      return span;
    }
    const b = row.bucket;
    const freshMetrics = b.metrics5m.filter((m) => m.pctOfLevel !== null);
    if (
      freshMetrics.length > 1 &&
      b.circuitRemainingMs === null &&
      !b.guardrail?.wouldTrigger &&
      !b.poolOverloadIdle
    ) {
      const summary = [...freshMetrics]
        .sort((x, y) => (y.pctOfLevel ?? -1) - (x.pctOfLevel ?? -1))
        .slice(0, 3)
        .map((m) => `${m.label} ${m.pctText}`)
        .join(' · ');
      span.textContent = b.guardrail?.endpointOverloaded ? `Pool overloaded · ${summary}` : summary;
      span.title = b.usage5mDetailText;
      if (b.maxMetric5m && b.maxMetric5m.tone !== 'neutral') span.dataset['tone'] = b.maxMetric5m.tone;
      return span;
    }
    if (b.guardrailText === MISSING_VALUE && b.maxMetric5m !== null) {
      span.textContent = `5m · ${b.maxMetric5m.summaryText}`;
      span.title = b.usage5mDetailText;
      if (b.maxMetric5m.tone !== 'neutral') span.dataset['tone'] = b.maxMetric5m.tone;
      return span;
    }
    if (
      b.maxMetric5m === null &&
      b.metrics5m.length > 0 &&
      b.metrics5m.every((m) => m.state === 'stale') &&
      b.circuitRemainingMs === null &&
      !b.guardrail?.wouldTrigger
    ) {
      span.textContent = b.usage5mDetailText;
      span.setAttribute('data-muted', '');
      return span;
    }
    span.textContent = b.guardrailText;
    if (b.guardrailText === MISSING_VALUE) span.setAttribute('data-muted', '');
    return span;
  }

  #render429Cell(doc: Document, row: QuotaGridRow): HTMLElement {
    const wrap = doc.createElement('div');
    wrap.setAttribute('data-part', 'cell-429');
    if (row.kind === 'model') {
      const s = doc.createElement('span');
      s.setAttribute('data-part', 'cell-num');
      s.setAttribute('data-muted', '');
      s.textContent = MISSING_VALUE;
      wrap.append(s);
      return wrap;
    }
    const b = row.bucket;
    const primary = doc.createElement('span');
    primary.setAttribute('data-part', 'cell-num');
    primary.textContent = b.errors429Text;
    if (!b.errors429Tracked) {
      primary.setAttribute('data-muted', '');
      primary.setAttribute('data-untracked-429', '');
      primary.title = UNTRACKED_429_HINT;
      primary.setAttribute('aria-label', UNTRACKED_429_HINT);
    } else if (b.userQuota429Count1h !== null && b.userQuota429Count1h > 0) {
      primary.dataset['tone'] = b.severity === 'danger' ? 'danger' : 'warn';
    }
    wrap.append(primary);

    if (b.capacity429Text && b.capacity429Pct1h !== null && b.capacity429Pct1h > 0) {
      const cap = doc.createElement('span');
      cap.setAttribute('data-part', 'cell-cap429');
      cap.title = b.capacity429Text;
      cap.textContent = `Cap ${formatPercent(b.capacity429Pct1h / 100, { decimals: 1 })}`;
      wrap.append(cap);
    }
    return wrap;
  }

  #renderFreshnessCell(doc: Document, row: QuotaGridRow): HTMLElement {
    if (row.kind === 'model' && row.model) {
      const m = row.model;
      if (!m.isDefault && m.available && !this.readOnly) {
        const useBtn = doc.createElement('imp-button') as ImpButton;
        useBtn.setAttribute('data-part', 'row-set-default');
        useBtn.variant = 'ghost';
        useBtn.size = 'sm';
        useBtn.textContent = 'Set default';
        useBtn.setAttribute('aria-label', `Set ${m.displayName} as default model`);
        useBtn.addEventListener('click', (ev) => {
          ev.stopPropagation();
          this.emit<ModelSetDefaultDetail>('imp-model-set-default', {
            modelId: m.id,
            previousModelId: this.#snapshot.defaultModel,
          });
        });
        return useBtn;
      }
      const s = doc.createElement('span');
      s.setAttribute('data-part', 'cell-num');
      s.setAttribute('data-muted', '');
      s.textContent = m.isDefault ? 'Default' : MISSING_VALUE;
      return s;
    }

    const b = row.bucket;
    if (b.isStale) {
      const badge = doc.createElement('imp-badge') as ImpBadge;
      badge.setAttribute('size', 'sm');
      badge.setAttribute('tone', 'warn');
      badge.setAttribute('dot', '');
      badge.textContent = b.freshnessText;
      return badge;
    }
    const span = doc.createElement('span');
    span.setAttribute('data-part', 'cell-num');
    span.setAttribute('data-muted', '');
    span.textContent = b.freshnessText;
    return span;
  }

  #renderInspectCell(doc: Document, row: QuotaGridRow): HTMLElement {
    const btn = doc.createElement('imp-button') as ImpButton;
    btn.variant = 'ghost';
    btn.size = 'sm';
    btn.iconOnly = true;
    btn.setAttribute('data-part', 'inspect-btn');
    btn.dataset['bucketKey'] = row.bucket.bucketKey;
    if (row.kind === 'model' && row.model) btn.dataset['modelId'] = row.model.id;
    const targetName = row.kind === 'model' && row.model ? row.model.displayName : row.bucket.displayName;
    btn.setAttribute('aria-label', `Inspect ${targetName}`);
    const ico = doc.createElement('imp-icon');
    ico.setAttribute('name', 'info');
    ico.setAttribute('size', 'sm');
    btn.append(ico);
    btn.addEventListener('click', (ev) => {
      ev.stopPropagation();
      this.inspectPool(row.bucket.bucketKey, row.model?.id ?? null);
    });
    return btn;
  }

  #buildDom(): void {
    const doc = this.ownerDocument;

    // Single-line titlebar: Quota heading + optional scope tabs + search + window select + Refresh.
    const bar = doc.createElement('header');
    bar.setAttribute('data-part', 'titlebar');

    const barLead = doc.createElement('div');
    barLead.setAttribute('data-part', 'titlebar-lead');

    const h1 = doc.createElement('h1');
    h1.setAttribute('data-part', 'heading');
    h1.textContent = 'Quota';

    const scopeTabs = doc.createElement('imp-tabs') as ImpTabs;
    scopeTabs.variant = 'pill';
    scopeTabs.tabs = [
      { id: 'all', label: 'All' },
      { id: 'per-user', label: 'Per-user' },
      { id: 'shared-slot', label: 'Shared slots' },
    ];
    scopeTabs.setAttribute('aria-label', 'Quota pool scope');
    scopeTabs.setAttribute('data-part', 'scope-tabs');
    scopeTabs.hidden = true;
    barLead.append(h1, scopeTabs);

    const barControls = doc.createElement('div');
    barControls.setAttribute('data-part', 'titlebar-controls');

    const search = doc.createElement('imp-input') as ImpInput;
    search.type = 'search';
    search.size = 'sm';
    search.clearable = true;
    search.placeholder = 'Filter pools or models…';
    search.setAttribute('aria-label', 'Filter quota pools and models');
    search.setAttribute('data-part', 'search');

    const winSel = doc.createElement('imp-select') as ImpSelect;
    winSel.size = 'sm';
    winSel.options = WINDOW_OPTIONS;
    winSel.value = this.window;
    winSel.setAttribute('aria-label', 'Time window');
    winSel.setAttribute('data-part', 'window-select');

    const refresh = doc.createElement('imp-button') as ImpButton;
    refresh.variant = 'outline';
    refresh.size = 'sm';
    refresh.setAttribute('data-part', 'refresh');
    const refIcon = doc.createElement('imp-icon');
    refIcon.setAttribute('name', 'refresh-cw');
    refIcon.setAttribute('size', 'sm');
    const refLabel = doc.createElement('span');
    refLabel.textContent = 'Refresh';
    refresh.append(refIcon, refLabel);

    barControls.append(search, winSel, refresh);
    bar.append(barLead, barControls);

    // Non-blocking inline refresh error notice (shown only when existing telemetry stays visible).
    const inlineErr = doc.createElement('div');
    inlineErr.setAttribute('data-part', 'inline-error');
    inlineErr.setAttribute('role', 'status');
    inlineErr.hidden = true;
    const inlineErrTxt = doc.createElement('span');
    const inlineRetry = doc.createElement('imp-button') as ImpButton;
    inlineRetry.variant = 'ghost';
    inlineRetry.size = 'sm';
    inlineRetry.textContent = 'Retry';
    inlineRetry.addEventListener('click', () => this.#requestRefresh());
    inlineErr.append(inlineErrTxt, inlineRetry);

    // Quiet loading skeleton (initial load only).
    const loadingEl = doc.createElement('div');
    loadingEl.setAttribute('data-part', 'loading');
    loadingEl.setAttribute('aria-busy', 'true');
    loadingEl.hidden = true;
    const skGrid = doc.createElement('div');
    skGrid.setAttribute('data-part', 'kpi-strip');
    for (let i = 0; i < 4; i++) {
      const sk = doc.createElement('imp-skeleton');
      sk.setAttribute('variant', 'rect');
      sk.setAttribute('data-part', 'kpi-skeleton');
      skGrid.append(sk);
    }
    const skRows = doc.createElement('imp-skeleton');
    skRows.setAttribute('variant', 'text');
    skRows.setAttribute('lines', '5');
    loadingEl.append(skGrid, skRows);

    // Calm empty / error state card.
    const stateCard = doc.createElement('imp-state-card') as ImpStateCard;
    stateCard.hidden = true;
    const statePrimary = doc.createElement('imp-button') as ImpButton;
    statePrimary.variant = 'primary';
    statePrimary.size = 'sm';
    statePrimary.setAttribute('data-slot', 'actions');
    statePrimary.addEventListener('click', () => this.#requestRefresh());

    const stateSecondary = doc.createElement('imp-button') as ImpButton;
    stateSecondary.variant = 'outline';
    stateSecondary.size = 'sm';
    stateSecondary.setAttribute('data-slot', 'actions');
    stateSecondary.setAttribute('data-part', 'open-settings');
    stateSecondary.textContent = 'Model settings';
    stateSecondary.addEventListener('click', () => {
      this.emit<QuotaNavigateDetail>('imp-quota-navigate', {
        url: '?view=settings&section=models',
        view: 'settings',
        params: Object.freeze({ view: 'settings', section: 'models' }),
      });
    });
    stateCard.append(statePrimary, stateSecondary);

    // Main content: 4-card KPI strip + conditional plot + unified pools table + hidden-pools toggle.
    const content = doc.createElement('div');
    content.setAttribute('data-part', 'content');

    const kpiStrip = doc.createElement('section');
    kpiStrip.setAttribute('data-part', 'kpi-strip');
    kpiStrip.setAttribute('aria-label', 'Quota summary');

    const kpiConstrained = doc.createElement('imp-kpi') as ImpKpi;
    kpiConstrained.label = 'Constrained pools';
    kpiConstrained.format = 'number';
    kpiConstrained.setAttribute('data-kpi', 'constrained');

    const kpiLowest = doc.createElement('imp-kpi') as ImpKpi;
    kpiLowest.label = 'Max 5m / level';
    kpiLowest.setAttribute('data-kpi', 'max5m');

    const kpi429 = doc.createElement('imp-kpi') as ImpKpi;
    kpi429.label = '429 errors (1h)';
    kpi429.format = 'number';
    kpi429.setAttribute('data-kpi', 'errors429');

    const kpiFreshness = doc.createElement('imp-kpi') as ImpKpi;
    kpiFreshness.label = 'Data freshness';
    kpiFreshness.setAttribute('data-kpi', 'freshness');

    kpiStrip.append(kpiConstrained, kpiLowest, kpi429, kpiFreshness);

    const plotSection = doc.createElement('section');
    plotSection.setAttribute('data-part', 'plot-section');
    plotSection.hidden = true;

    const plotBar = doc.createElement('div');
    plotBar.setAttribute('data-part', 'plot-bar');
    const plotTitle = doc.createElement('h2');
    plotTitle.setAttribute('data-part', 'plot-title');
    const plotControls = doc.createElement('div');
    plotControls.setAttribute('data-part', 'plot-controls');
    const plotDimTabs = doc.createElement('imp-tabs') as ImpTabs;
    plotDimTabs.variant = 'pill';
    plotDimTabs.setAttribute('data-part', 'plot-dim-tabs');
    plotDimTabs.setAttribute('aria-label', 'Slot metric dimension');
    plotDimTabs.hidden = true;
    const plotTabs = doc.createElement('imp-tabs') as ImpTabs;
    plotTabs.variant = 'pill';
    plotTabs.setAttribute('aria-label', 'Chart metric');
    plotTabs.hidden = true;
    plotControls.append(plotDimTabs, plotTabs);
    plotBar.append(plotTitle, plotControls);

    const plotEl = doc.createElement('imp-plot') as ImpPlot;
    plotEl.setAttribute('data-part', 'trend-plot');
    plotSection.append(plotBar, plotEl);

    const slotPanelWrap = doc.createElement('div');
    slotPanelWrap.setAttribute('data-part', 'slot-panel-wrap');
    slotPanelWrap.hidden = true;

    const tableWrap = doc.createElement('div');
    tableWrap.setAttribute('data-part', 'table-wrap');
    const table = doc.createElement('imp-table') as ImpTable<QuotaGridRow>;
    table.rowKey = 'key';
    table.selection = 'none';
    table.rowHeight = 44;
    table.emptyLabel = 'No matching pools';
    table.setAttribute('aria-label', 'Quota pools');
    table.columns = this.#buildColumns();
    tableWrap.append(table);

    const filterEmpty = doc.createElement('imp-state-card') as ImpStateCard;
    filterEmpty.kind = 'empty';
    filterEmpty.icon = 'filter';
    filterEmpty.title = 'No matching pools';
    filterEmpty.description = 'No quota pools or models match the current filter.';
    filterEmpty.hidden = true;
    const clearBtn = doc.createElement('imp-button') as ImpButton;
    clearBtn.variant = 'outline';
    clearBtn.size = 'sm';
    clearBtn.setAttribute('data-slot', 'actions');
    clearBtn.textContent = 'Clear filters';
    clearBtn.addEventListener('click', () => this.clearFilters());
    filterEmpty.append(clearBtn);

    const footer = doc.createElement('div');
    footer.setAttribute('data-part', 'hidden-footer');
    footer.hidden = true;
    const hiddenBtn = doc.createElement('imp-button') as ImpButton;
    hiddenBtn.variant = 'ghost';
    hiddenBtn.size = 'sm';
    hiddenBtn.setAttribute('data-part', 'toggle-hidden');
    footer.append(hiddenBtn);

    content.append(kpiStrip, plotSection, slotPanelWrap, tableWrap, filterEmpty, footer);

    const drawer = doc.createElement('imp-models-quota-drawer') as ImpModelsQuotaDrawer;

    this.replaceChildren(bar, inlineErr, loadingEl, stateCard, content, drawer);
    this.#built = true;
    this.#scopeTabs = scopeTabs;
    this.#searchInput = search;
    this.#windowSelect = winSel;
    this.#refreshBtn = refresh;
    this.#refreshLabel = refLabel;
    this.#inlineErrorEl = inlineErr;
    this.#inlineErrorText = inlineErrTxt;
    this.#loadingEl = loadingEl;
    this.#stateCard = stateCard;
    this.#statePrimaryBtn = statePrimary;
    this.#stateSecondaryBtn = stateSecondary;
    this.#contentEl = content;
    this.#kpiConstrained = kpiConstrained;
    this.#kpiLowest = kpiLowest;
    this.#kpi429 = kpi429;
    this.#kpiFreshness = kpiFreshness;
    this.#plotSection = plotSection;
    this.#plotTitle = plotTitle;
    this.#plotDimTabs = plotDimTabs;
    this.#plotTabs = plotTabs;
    this.#plotEl = plotEl;
    this.#slotPanelWrap = slotPanelWrap;
    this.#tableWrap = tableWrap;
    this.#table = table;
    this.#filterEmpty = filterEmpty;
    this.#footerEl = footer;
    this.#hiddenBtn = hiddenBtn;
    this.#drawer = drawer;
  }

  #render(): void {
    if (!this.#built) return;
    const snap = this.#snapshot;
    const busy = this.refreshing || this.loading;
    this.#refreshBtn!.loading = busy;
    this.#refreshBtn!.setAttribute('aria-busy', busy ? 'true' : 'false');
    if (this.#refreshLabel) {
      this.#refreshLabel.textContent = this.refreshing ? 'Refreshing…' : 'Refresh';
    }
    this.#statePrimaryBtn!.loading = this.refreshing;
    if (this.#drawer) this.#drawer.refreshing = this.refreshing;
    if (this.#windowSelect!.value !== this.window) this.#windowSelect!.value = this.window;

    // Scope tabs appear strictly when shared slots/guardrails exist (pure per-user stays uncluttered).
    const multiScope = snap.scopes.availableFilters.length > 1;
    const grCount = snap.scopes.guardrails ?? 0;
    const slotCount = snap.scopes.sharedSlot;
    const showScopeTabs = multiScope || grCount > 0;
    this.#scopeTabs!.hidden = !showScopeTabs;
    let activeScope: QuotaScopeFilter = 'all';
    if (showScopeTabs) {
      const tabs = multiScope
        ? [
            { id: 'all', label: 'All' },
            { id: 'per-user', label: 'Per-user' },
            { id: 'shared-slot', label: `Shared slots (${formatNumber(slotCount)})` },
            ...(grCount > 0 ? [{ id: 'guardrails', label: `Guardrails (${formatNumber(grCount)})` }] : []),
          ]
        : [
            { id: 'shared-slot', label: `Shared slots (${formatNumber(slotCount)})` },
            { id: 'guardrails', label: `Guardrails (${formatNumber(grCount)})` },
          ];
      const sig = tabs.map((t) => `${t.id}:${t.label}`).join('|');
      if (sig !== this.#scopeTabsSig) {
        this.#scopeTabsSig = sig;
        this.#scopeTabs!.tabs = tabs;
      }
      activeScope = tabs.some((t) => t.id === this.scope)
        ? this.scope
        : multiScope
          ? 'all'
          : this.scope === 'guardrails'
            ? 'guardrails'
            : 'shared-slot';
      if (this.#scopeTabs!.value !== activeScope) this.#scopeTabs!.value = activeScope;
    }

    const hasPools = snap.buckets.length > 0;
    const errMsg = this.error.trim();

    // State 1: Initial loading skeleton.
    if (this.loading && (!this.#hasData || !hasPools)) {
      this.dataset['state'] = 'loading';
      this.#loadingEl!.hidden = false;
      this.#stateCard!.hidden = true;
      this.#contentEl!.hidden = true;
      this.#inlineErrorEl!.hidden = true;
      return;
    }
    this.#loadingEl!.hidden = true;

    // State 2: Blocking error when no pools are loaded yet.
    if (errMsg && !hasPools) {
      this.dataset['state'] = 'error';
      this.#stateCard!.hidden = false;
      this.#stateCard!.kind = 'error';
      this.#stateCard!.title = 'Unable to load quota telemetry';
      this.#stateCard!.description = errMsg;
      this.#statePrimaryBtn!.textContent = 'Retry';
      this.#stateSecondaryBtn!.hidden = true;
      this.#contentEl!.hidden = true;
      this.#inlineErrorEl!.hidden = true;
      return;
    }

    // State 3: Calm empty state when loaded with zero pools.
    if (!hasPools) {
      const hasCatalog = this.#snapshot.models.length > 0;
      this.dataset['state'] = 'empty';
      this.#stateCard!.hidden = false;
      this.#stateCard!.kind = 'empty';
      this.#stateCard!.icon = 'gauge';
      this.#stateCard!.title = hasCatalog ? 'No quota telemetry reported yet' : 'No model providers configured';
      this.#stateCard!.description = hasCatalog
        ? 'Configured models have not reported pool or slot quota samples yet. Refresh to poll providers or review model settings.'
        : 'Configure a model provider in Settings, or refresh to check current pool and slot limits.';
      this.#statePrimaryBtn!.textContent = 'Refresh';
      this.#stateSecondaryBtn!.hidden = false;
      this.#contentEl!.hidden = true;
      this.#inlineErrorEl!.hidden = true;
      return;
    }

    // Non-blocking inline error if refresh failed over existing data.
    this.#stateCard!.hidden = true;
    this.#contentEl!.hidden = false;
    if (errMsg) {
      this.#inlineErrorEl!.hidden = false;
      this.#inlineErrorText!.textContent = errMsg;
    } else {
      this.#inlineErrorEl!.hidden = true;
    }

    const allUnmetered = snap.visibleBuckets.length > 0 && snap.visibleBuckets.every((b) => b.regime === 'unmetered');
    this.dataset['state'] = allUnmetered ? 'unmetered' : snap.kpi.stalePools > 0 ? 'stale' : 'ready';

    // Filter & sort pool rows.
    const isSlotScope = activeScope === 'shared-slot' || activeScope === 'guardrails';
    const filtered = [...filterQuotaBuckets(snap, {
      query: this.#query,
      scope: activeScope,
      includeHidden: this.#showHidden,
    })];
    const primarySort = this.#sort[0];
    if (primarySort) {
      filtered.sort((a, b) => comparePoolsBySort(a.bucket, b.bucket, primarySort));
    }

    // 4-card KPI strip: slot/guardrail-contextual when in Shared slots or Guardrails, global otherwise.
    const { kpi } = snap;
    let focusKey: string | null = null;
    if (isSlotScope) {
      const sk = computeSlotScopeKpis(snap, filtered.map((f) => f.bucket), this.window);
      this.#kpiConstrained!.label = sk.statusLabel;
      this.#kpiConstrained!.removeAttribute('format');
      this.#kpiConstrained!.value = sk.statusValue === MISSING_VALUE ? null : sk.statusValue;
      this.#kpiConstrained!.setAttribute('delta-label', sk.statusDetail);
      this.#kpiConstrained!.dataset['tone'] = sk.statusTone;

      this.#kpiLowest!.label = sk.peakLabel;
      this.#kpiLowest!.value = sk.peakValue === MISSING_VALUE ? null : sk.peakValue;
      this.#kpiLowest!.setAttribute('delta-label', sk.peakDetail);
      this.#kpiLowest!.dataset['tone'] = sk.peakTone;
      focusKey = sk.peakBucketKey;

      this.#kpi429!.label = sk.blocksLabel;
      this.#kpi429!.removeAttribute('format');
      this.#kpi429!.value = sk.blocksValue === MISSING_VALUE ? null : sk.blocksValue;
      this.#kpi429!.setAttribute('completeness', 'exact');
      this.#kpi429!.setAttribute('delta-label', sk.blocksDetail);
      this.#kpi429!.dataset['tone'] = sk.blocksTone;

      this.#kpiFreshness!.label = sk.healthLabel;
      this.#kpiFreshness!.value = sk.healthValue === MISSING_VALUE ? null : sk.healthValue;
      this.#kpiFreshness!.setAttribute('completeness', sk.hasStale ? 'stale' : 'exact');
      this.#kpiFreshness!.setAttribute('delta-label', sk.healthDetail);
    } else {
      this.#kpiConstrained!.label = 'Constrained pools';
      this.#kpiConstrained!.format = 'number';
      this.#kpiConstrained!.value = kpi.constrainedCount;
      this.#kpiConstrained!.setAttribute('delta-label', kpi.constrainedDetail);
      delete this.#kpiConstrained!.dataset['tone'];

      this.#kpiLowest!.label = 'Max 5m / level';
      this.#kpiLowest!.value = kpi.maxUsage5mText === MISSING_VALUE ? null : kpi.maxUsage5mText;
      this.#kpiLowest!.setAttribute('delta-label', kpi.maxUsage5mDetail);
      this.#kpiLowest!.dataset['tone'] = kpi.maxUsage5mTone;
      focusKey = kpi.maxUsage5mBucketKey ?? kpi.lowestBucketKey;

      this.#kpi429!.label = '429 errors (1h)';
      this.#kpi429!.format = 'number';
      this.#kpi429!.value = kpi.verified429Count1h;
      this.#kpi429!.setAttribute('completeness', kpi.errors429Completeness);
      this.#kpi429!.setAttribute('delta-label', kpi.errors429Detail);
      delete this.#kpi429!.dataset['tone'];

      this.#kpiFreshness!.label = 'Data freshness';
      this.#kpiFreshness!.value = kpi.freshnessValue === MISSING_VALUE ? null : kpi.freshnessValue;
      this.#kpiFreshness!.setAttribute('completeness', kpi.freshnessCompleteness);
      this.#kpiFreshness!.setAttribute('delta-label', kpi.freshnessDetail);
    }
    this.#kpiFocusKey = focusKey;
    if (focusKey) {
      this.#kpiLowest!.tabIndex = 0;
      this.#kpiLowest!.setAttribute('role', 'button');
      this.#kpiLowest!.setAttribute('data-interactive', '');
    } else {
      this.#kpiLowest!.removeAttribute('tabindex');
      this.#kpiLowest!.removeAttribute('role');
      this.#kpiLowest!.removeAttribute('data-interactive');
    }

    // Conditional <imp-plot>: shown strictly when real time-series points exist.
    const defaultMetric = isSlotScope && !this.#plotMetric ? 'guardrail' : this.#plotMetric;
    const plotSpec = buildQuotaPlotSpec(
      snap,
      filtered.map((f) => f.bucket),
      {
        ...(defaultMetric ? { metric: defaultMetric } : {}),
        dim: this.#plotDim,
        focusBucketKey: this.#drawer?.bucketKey ?? null,
      },
    );
    if (plotSpec) {
      this.#plotSection!.hidden = false;
      this.#plotTitle!.textContent = plotSpec.title;
      const showDims =
        (plotSpec.metric === 'guardrail' || plotSpec.metric === 'pool') &&
        (plotSpec.availableDims?.length ?? 0) > 1;
      if (showDims && plotSpec.availableDims) {
        this.#plotDimTabs!.hidden = false;
        this.#plotDimTabs!.tabs = plotSpec.availableDims.map((id) => ({ id, label: SLOT_METRIC_META[id].shortLabel }));
        this.#plotDimTabs!.value = plotSpec.dim ?? this.#plotDim;
      } else {
        this.#plotDimTabs!.hidden = true;
      }
      if (plotSpec.availableMetrics.length > 1) {
        this.#plotTabs!.hidden = false;
        this.#plotTabs!.tabs = plotSpec.availableMetrics.map((id) => ({ id, label: METRIC_LABELS[id] }));
        this.#plotTabs!.value = plotSpec.metric;
      } else {
        this.#plotTabs!.hidden = true;
      }
      const hasMultiSeries =
        plotSpec.marks.length > 1 ||
        plotSpec.marks.some((m) => 'series' in m && typeof m.series === 'string' && m.series.length > 0);
      this.#plotEl!.setProps({
        marks: plotSpec.marks,
        x: plotSpec.x,
        y: plotSpec.y,
        legend: hasMultiSeries,
        title: plotSpec.title,
      });
    } else {
      this.#plotSection!.hidden = true;
    }

    // Dedicated Shared slots & Guardrails workspace panel (5-metric multi-window cards + guardrail rules/blocks/transitions).
    const slotBuckets = filtered
      .map((f) => f.bucket)
      .filter((b) => b.guardrail !== null || b.slotDetail != null || b.scopeCategory === 'shared-slot');
    if (isSlotScope && slotBuckets.length > 0) {
      this.#slotPanelWrap!.hidden = false;
      this.#slotPanelWrap!.replaceChildren(
        renderSlotGuardrailsPanel(this.ownerDocument, {
          snapshot: snap,
          buckets: slotBuckets,
          scope: activeScope,
          window: this.window,
          readOnly: this.readOnly,
          onChangeWindow: (w) => this.#changeWindow(w, true),
          onChangeScope: (sc) => {
            this.#pendingDeepLink = null;
            this.#lastAppliedDeepLinkKey = '';
            if (this.#drawer?.open) {
              this.#closingFromRoute = true;
              try {
                this.#drawer.close();
              } finally {
                this.#closingFromRoute = false;
              }
            }
            if (this.scope !== sc || this.#routeHasFocus) {
              this.scope = sc;
              this.#routeHasFocus = false;
              this.#emitRoute();
            }
          },
          onInspectPool: (bk, mid, op) => {
            this.inspectPool(bk, mid ?? null, op ?? null);
          },
          onSetDefaultModel: (modelId) => {
            if (this.readOnly) return;
            this.emit<ModelSetDefaultDetail>('imp-model-set-default', {
              modelId,
              previousModelId: snap.defaultModel ?? null,
            });
          },
          onViewAgents: (modelId) => {
            const q = `model:${modelId}`;
            this.emit<QuotaNavigateDetail>('imp-quota-navigate', {
              url: `?view=agents&q=${encodeURIComponent(q)}`,
              view: 'agents',
              params: Object.freeze({ view: 'agents', q }),
              model: modelId,
            });
          },
        }),
      );
    } else {
      this.#slotPanelWrap!.hidden = true;
      this.#slotPanelWrap!.replaceChildren();
    }

    // Build flat pool + disclosed member-model rows for <imp-table>.
    const gridRows: QuotaGridRow[] = [];
    this.#rowByKey.clear();
    const hasModelFilter = this.#query.trim().length > 0;
    for (const { bucket, matchedModelIds } of filtered) {
      const autoExpand = hasModelFilter && matchedModelIds.length > 0 && matchedModelIds.length <= 6;
      const expanded = bucket.models.length > 0 && (this.#expanded.has(bucket.bucketKey) || autoExpand);
      const poolKey = `pool:${bucket.bucketKey}`;
      const poolRow: QuotaGridRow = {
        key: poolKey,
        kind: 'pool',
        bucket,
        expanded,
        highlighted: this.#highlightedKey === poolKey,
      };
      gridRows.push(poolRow);
      this.#rowByKey.set(poolKey, poolRow);

      if (expanded) {
        const matchSet = new Set(matchedModelIds);
        for (const model of bucket.models) {
          const mKey = `model:${bucket.bucketKey}:${model.id}`;
          const mRow: QuotaGridRow = {
            key: mKey,
            kind: 'model',
            bucket,
            model,
            highlighted: this.#highlightedKey === mKey || (hasModelFilter && matchSet.has(model.id)),
          };
          gridRows.push(mRow);
          this.#rowByKey.set(mKey, mRow);
        }
      }
    }

    if (gridRows.length === 0) {
      this.#tableWrap!.hidden = true;
      this.#filterEmpty!.hidden = false;
    } else if (activeScope === 'guardrails' && slotBuckets.length > 0) {
      this.#tableWrap!.hidden = true;
      this.#filterEmpty!.hidden = true;
      this.#table!.rows = [];
    } else {
      this.#tableWrap!.hidden = false;
      this.#filterEmpty!.hidden = true;
      this.#table!.rows = gridRows;
    }

    // Hidden pools progressive disclosure (strictly when hiddenCount > 0).
    if (snap.hiddenCount > 0) {
      this.#footerEl!.hidden = false;
      const noun = snap.hiddenCount === 1 ? 'hidden pool' : 'hidden pools';
      this.#hiddenBtn!.textContent = this.#showHidden
        ? `Hide ${formatNumber(snap.hiddenCount)} ${noun}`
        : `Show ${formatNumber(snap.hiddenCount)} ${noun}`;
    } else {
      this.#footerEl!.hidden = true;
    }
  }
}

export function defineModelsQuotaView(): typeof ImpModelsQuotaView {
  return defineComponent(IMP_MODELS_QUOTA_VIEW_TAG, ImpModelsQuotaView);
}

defineModelsQuotaView();
