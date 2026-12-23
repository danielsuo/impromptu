// Capability-driven #/quota view: inline Slots (default) & Models endpoints tabs + <imp-models-quota-drawer>.

import type { DrivableSpec, JsonObject } from '@imp/core/drivable';
import { formatNumber } from '@imp/core/format';
import { LOADING_DELAY_MS, tierDurationMs } from '@imp/core/motion';
import { signal as createSignal, untrack } from '@imp/core/reactive';
import { defineBadge } from '@imp/components/badge';
import { type ImpButton, defineButton } from '@imp/components/button';
import { ImpElement, type PropSpec, defineComponent } from '@imp/components/element';
import { defineIcon } from '@imp/components/icon';
import { type ImpInput, type InputValueDetail, defineInput } from '@imp/components/input';
import { defineMeter } from '@imp/components/meter';
import { type PageSearchItem, registerPageSearch } from '@imp/components/omnibox_search';
import '@imp/components/select';
import type { ImpSelect, SelectOption } from '@imp/components/select';
import { defineSkeleton } from '@imp/components/skeleton';
import { type ImpStateCard, defineStateCard } from '@imp/components/state_card';
import { type ImpTabs, type TabsChangeDetail, defineTabs } from '@imp/components/tabs';
import {
  type ImpModelsQuotaDrawer,
  type ModelSetDefaultDetail,
  defineModelsQuotaDrawer,
} from './quota_drawer';
import {
  type ModelEndpointRow,
  type ModelEndpointsSummary,
  type ModelVisibilityFilter,
  QUOTA_SEARCH_TAGS,
  collectModelEndpointSearchTags,
  filterModelEndpoints,
  modelEndpointsSignature,
  projectModelEndpoints,
  renderModelEndpointsPanel,
  summarizeModelEndpoints,
} from './quota_endpoints';
import { renderSlotGuardrailsPanel } from './quota_guardrails';
import {
  type ProjectedBucket,
  type QuotaDataInput,
  type QuotaScopeFilter,
  type QuotaSnapshot,
  type QuotaWindowId,
  DEFAULT_QUOTA_WINDOW,
  evaluateQuotaRisk,
  isSafeRecordKey,
  normalizeScopeFilter,
  normalizeWindowId,
} from './quota_model';
import { filterQuotaBuckets } from './quota_query';
import type { QuotaNavigateDetail, QuotaRefreshDetail } from './quota_pill';

export const IMP_MODELS_QUOTA_VIEW_TAG = 'imp-models-quota-view' as const;

type FilterEmptyMode = 'clear' | 'show-all' | 'view-models' | 'refresh';

// Structural fingerprint of a disconnected slot panel (all custom-element props used by
// `renderSlotGuardrailsPanel` reflect to attributes, and `imp-tabs` items are constant).
function slotNodeSig(node: Node): string {
  if (node.nodeType === 3) return JSON.stringify(node.nodeValue ?? '');
  if (node.nodeType !== 1) return '';
  const el = node as Element;
  const attrs: string[] = [];
  for (let i = 0; i < el.attributes.length; i += 1) {
    const a = el.attributes[i]!;
    attrs.push(`${a.name}=${JSON.stringify(a.value)}`);
  }
  attrs.sort();
  const kids: string[] = [];
  for (let c = el.firstChild; c; c = c.nextSibling) kids.push(slotNodeSig(c));
  return `${el.tagName}[${attrs.join(',')}](${kids.join(',')})`;
}

function cssEsc(v: string): string {
  return typeof CSS !== 'undefined' && CSS.escape ? CSS.escape(v) : v.replace(/["\\]/g, '\\$&');
}

function normalizeVisibility(raw: unknown): ModelVisibilityFilter {
  if (raw === 'configured' || raw === 'excluded' || raw === 'all') return raw;
  return 'usable';
}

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

const WINDOW_OPTIONS: readonly SelectOption[] = [
  { value: '5m', label: '5m' },
  { value: '1h', label: '1h' },
  { value: '6h', label: '6h' },
  { value: '24h', label: '24h' },
  { value: '7d', label: '7d' },
];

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
      : rawTab !== null
        ? normalizeScopeFilter(rawTab)
        : rawView === 'guardrails'
          ? 'shared-slot'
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
    return parseQuotaParams({ ...rec, tab: 'slots' });
  }
  return parseQuotaParams(rec);
}

export function formatQuotaRoute(route: QuotaRouteState): string {
  const params = new URLSearchParams();
  params.set('view', 'quota');
  if (route.scope === 'models') params.set('tab', 'models');
  else if (route.scope === 'shared-slot') params.set('tab', 'slots');
  if (route.window && route.window !== DEFAULT_QUOTA_WINDOW) params.set('window', route.window);
  if (route.query?.trim()) params.set('q', route.query.trim());
  if (route.pool) params.set('focus', route.pool);
  if (route.model) params.set('model', route.model);
  return `?${params.toString()}`;
}

export class ImpModelsQuotaView extends ImpElement {
  static override readonly props: Readonly<Record<string, PropSpec>> = Object.freeze({
    loading: { kind: 'boolean' },
    refreshing: { kind: 'boolean' },
    readOnly: { kind: 'boolean', attr: 'read-only' },
    offline: { kind: 'boolean' },
    error: { kind: 'string', default: '' },
    window: { kind: 'string', default: DEFAULT_QUOTA_WINDOW, values: ['5m', '1h', '6h', '24h', '7d'] },
    scope: { kind: 'string', default: 'shared-slot', values: ['shared-slot', 'models'] },
  });

  declare loading: boolean;
  declare refreshing: boolean;
  declare readOnly: boolean;
  declare offline: boolean;
  declare error: string;
  declare window: QuotaWindowId;
  declare scope: QuotaScopeFilter;

  #snapshot: QuotaSnapshot = evaluateQuotaRisk({});
  #hasData = false;
  #loadingSince: number | null = null;
  #revealed = false;
  #query = '';
  #provider = '';
  #visibility: ModelVisibilityFilter = 'usable';
  #collapsedProviders = new Set<string>();
  #highlightedKey: string | null = null;
  #highlightedModelId: string | null = null;
  #scopeTabsSig = '';
  #providerOptsSig = '';
  #visibilityOptsSig = '';
  #lastInput: QuotaDataInput | null = null;
  #lastNowMs: number | undefined = undefined;

  #epSnap: QuotaSnapshot | null = null;
  #epRows: readonly ModelEndpointRow[] = [];
  #epSummary: ModelEndpointsSummary | null = null;
  readonly #searchVersion = createSignal(0);
  readonly #searchFilter = createSignal('');
  readonly #searchActive = createSignal(false);

  #built = false;
  #hasRendered = false;
  #setupSignal: AbortSignal | null = null;
  #lastViewActionsSig = '';
  #lastTopbarTabs: { readonly value: string; readonly items: ReadonlyArray<{ readonly id: string; readonly label: string; readonly count?: string }> } | null = null;
  #topbarRefreshBtn: HTMLButtonElement | null = null;
  #barEl: HTMLElement | null = null;
  #barLeadEl: HTMLDivElement | null = null;
  #barControlsEl: HTMLDivElement | null = null;
  #scopeTabs: ImpTabs | null = null;
  #searchInput: ImpInput | null = null;
  #providerSelect: ImpSelect | null = null;
  #visibilitySelect: ImpSelect | null = null;
  #windowSelect: ImpSelect | null = null;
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
  #modelsPanelWrap: HTMLDivElement | null = null;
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
  #lastSlotSig = '';
  #lastSlotDomSig = '';
  #lastModelsSig = '';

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
      const modelReady = !pending.model || next.models.length > 0;
      if (poolReady && modelReady) this.#pendingDeepLink = null;
    }
    if (unchanged) return;
    if (this.isConnected) {
      this.#render();
      this.#drawer?.updateSnapshot(next);
      if (this.#drawer?.open && this.#drawer.currentBucket) {
        this.#emitDetailBreadcrumb(this.#drawer.currentBucket, this.#drawer.focusedModelId);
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

  get provider(): string {
    return this.#provider;
  }

  set provider(next: string) {
    const v = String(next ?? '').trim();
    if (this.#provider === v) return;
    this.#provider = v;
    if (this.#providerSelect && this.#providerSelect.value !== v) this.#providerSelect.value = v;
    if (this.isConnected) this.#render();
    this.bumpEpoch();
  }

  get visibility(): ModelVisibilityFilter {
    return this.#visibility;
  }

  set visibility(next: ModelVisibilityFilter) {
    const v = normalizeVisibility(next);
    if (this.#visibility === v) return;
    this.#visibility = v;
    if (this.#visibilitySelect && this.#visibilitySelect.value !== v) this.#visibilitySelect.value = v;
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
    this.loading = false;
    this.snapshot = snap;
    return snap;
  }

  inspectPool(
    bucketKey: string,
    focusModelId: string | null = null,
    opener: HTMLElement | null = null,
    opts?: { readonly emitRoute?: boolean },
  ): boolean {
    const target = this.#snapshot.buckets.find((b) => b.bucketKey === bucketKey || b.bucketId === bucketKey);
    if (!target) return false;
    this.#highlightedKey = focusModelId ? `model:${target.bucketKey}:${focusModelId}` : `pool:${target.bucketKey}`;
    this.#highlightedModelId = focusModelId;
    this.#pendingDeepLink = null;
    if (this.isConnected) {
      const active = this.ownerDocument.activeElement;
      const pre =
        opener ??
        (active instanceof HTMLElement && this.contains(active) && !this.#drawer?.contains(active) ? active : null);
      this.#render();
      const bSel = `[data-part="inspect-btn"][data-bucket-key="${cssEsc(target.bucketKey)}"]`;
      const post =
        pre && pre.isConnected
          ? pre
          : (focusModelId
              ? this.querySelector<HTMLElement>(`${bSel}[data-model-id="${cssEsc(focusModelId)}"]`) ??
                this.querySelector<HTMLElement>(`[data-part="model-row-btn"][data-model-id="${cssEsc(focusModelId)}"]`)
              : null) ??
            this.querySelector<HTMLElement>(`${bSel}:not([data-model-id])`) ??
            this.querySelector<HTMLElement>(bSel) ??
            this.querySelector<HTMLElement>(`[data-part="slot-card"][data-bucket-key="${cssEsc(target.bucketKey)}"] [data-part="slot-title-btn"]`);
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
      if (this.#drawer?.dataset['mobileDocked'] === 'true') {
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
    const { rows } = this.#getEndpoints(this.#snapshot);
    const hit = rows.find((r) => r.model.id === q || r.model.id.toLowerCase() === lower);
    if (!hit) return false;
    const m = hit.model;
    const b = hit.bucket;
    this.#pendingDeepLink = null;
    this.scope = 'models';
    if (this.#provider && this.#provider.toLowerCase() !== m.provider.toLowerCase()) {
      this.#provider = '';
    }
    this.#collapsedProviders.delete(m.provider);
    if (
      (this.#visibility === 'usable' && hit.status.isExcluded) ||
      (this.#visibility === 'configured' && !m.inConfig) ||
      (this.#visibility === 'excluded' && !hit.status.isExcluded && !hit.status.isDropped)
    ) {
      this.#visibility = 'all';
    }
    this.#highlightedModelId = m.id;
    this.#highlightedKey = b ? `model:${b.bucketKey}:${m.id}` : `model:${m.id}`;
    if (this.isConnected) {
      this.#render();
      const rowEl = this.querySelector<HTMLElement>(`[data-part="ep-row"][data-model-id="${cssEsc(m.id)}"]`);
      rowEl?.scrollIntoView?.({ block: 'nearest' });
      if (opts?.openDrawer && b) {
        this.#drawer?.inspect(this.#snapshot, b.bucketKey, m.id);
        this.dataset['detailOpen'] = 'true';
        if (this.#drawer?.dataset['mobileDocked'] === 'true') {
          this.scrollTop = 0;
        }
      }
      if (b) this.#emitDetailBreadcrumb(b, m.id);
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
    this.#pendingDeepLink = null;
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
      (route.model && this.#snapshot.models.length === 0)
    ) {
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
    this.#provider = '';
    this.#visibility = 'usable';
    if (this.#searchInput) this.#searchInput.value = '';
    if (this.#providerSelect) this.#providerSelect.value = '';
    if (this.#visibilitySelect) this.#visibilitySelect.value = 'usable';
    if (this.isConnected) this.#render();
    this.#emitRoute();
    this.bumpEpoch();
  }

  protected override setup(signal: AbortSignal): void {
    defineIcon();
    defineBadge();
    defineButton();
    defineInput();
    defineMeter();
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
      if (this.#setupSignal === signal) this.#setupSignal = null;
      this.#hasRendered = false;
      this.#lastViewActionsSig = '';
      this.#topbarRefreshBtn = null;
    }, { once: true });
    this.dataset['inShell'] = this.closest('[data-widget="workbench.shell"]') ? 'true' : 'false';

    registerPageSearch(this, {
      id: 'models.quota',
      label: 'Search Quota',
      placeholder: 'Search quota or #tag\u2026',
      version: this.#searchVersion,
      filterActive: this.#searchActive,
      getTags: () => {
        const { summary } = this.#getEndpoints(this.#snapshot);
        if (summary.excluded === 0 && summary.dropped === 0) return QUOTA_SEARCH_TAGS;
        return QUOTA_SEARCH_TAGS.map((t) =>
          (t.tag === 'excluded' && summary.excluded > 0) || (t.tag === 'dropped' && summary.dropped > 0)
            ? { ...t, alwaysShow: true }
            : t,
        );
      },
      getFilter: () => this.#searchFilter.value,
      applyFilter: (q) => {
        const next = q.trim();
        this.#query = next;
        if (this.#searchInput) this.#searchInput.value = next;
        if (next && this.scope !== 'models') this.scope = 'models';
        if (this.isConnected) this.#render();
        this.#emitRoute({ replace: true });
        this.bumpEpoch();
      },
      clearFilter: () => {
        this.clearFilters();
      },
      getItems: () => this.#buildSearchItems(),
    }, signal);

    this.#scopeTabs!.addEventListener(
      'imp-change',
      (ev) => this.#selectScope((ev as CustomEvent<TabsChangeDetail>).detail.value),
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

    this.#providerSelect!.addEventListener(
      'imp-change',
      (ev) => {
        this.#provider = (ev as CustomEvent<{ value: string }>).detail.value;
        this.#render();
        this.bumpEpoch();
      },
      { signal },
    );

    this.#visibilitySelect!.addEventListener(
      'imp-change',
      (ev) => {
        this.#visibility = normalizeVisibility((ev as CustomEvent<{ value: string }>).detail.value);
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

    this.#refreshBtn!.addEventListener('imp-action', () => this.#requestRefresh(), { signal });

    this.#drawer!.addEventListener(
      'imp-close',
      () => {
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
        provider: this.#provider || null,
        visibility: this.#visibility,
        slotCount: this.#snapshot.scopes.sharedSlot,
        modelCount: this.#snapshot.models.length,
        poolCount: this.#snapshot.visibleBuckets.length,
        constrainedCount: this.#snapshot.kpi.constrainedCount,
        drawerOpen: Boolean(this.#drawer?.open),
      }),
      commands: [
        {
          id: 'quota.filter',
          title: 'Filter quota models',
          description: 'Sets the filter query (free text or provider:/status:/tier:/surface:/pool:/model:/config:/dropped: tokens).',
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
          title: 'Set quota tab',
          description: 'Switches the Quota tab (shared-slot or models).',
          door: 'read',
          capabilities: ['ui.read'],
          argsSchema: {
            type: 'object',
            additionalProperties: false,
            required: ['scope'],
            properties: { scope: { type: 'string', enum: ['shared-slot', 'models'] } },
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
          description: 'Resets active search query, provider, and visibility filters.',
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
              throw Object.assign(new Error('Unavailable offline'), { code: 'E_OFFLINE_ONE_WAY' });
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

  readonly #onTopbarScopeChange = (id: string): void => {
    this.#selectScope(id);
  };

  #getEndpoints(snap: QuotaSnapshot): { readonly rows: readonly ModelEndpointRow[]; readonly summary: ModelEndpointsSummary } {
    if (this.#epSnap !== snap || !this.#epSummary) {
      this.#epSnap = snap;
      this.#epRows = projectModelEndpoints(snap);
      this.#epSummary = summarizeModelEndpoints(snap, this.#epRows);
    }
    return { rows: this.#epRows, summary: this.#epSummary };
  }

  #focusRefreshTrigger(): void {
    const top = this.#topbarRefreshBtn;
    const target = top && top.isConnected && !top.hidden && !top.disabled ? top : this.#refreshBtn;
    if (target && !target.hidden) target.focus({ preventScroll: true });
  }

  #selectScope(rawValue: string): void {
    const val = normalizeScopeFilter(rawValue);
    // Single-action tab switching: always clear any prior `&focus=` / open slide-over so
    // tapping a tab only switches the main Quota tab and never spawns/re-opens a modal.
    this.#pendingDeepLink = null;
    this.#lastAppliedDeepLinkKey = '';
    this.#emitDetailBreadcrumb(null, null);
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
  }

  #emitViewActions(
    inShell: boolean,
    busy: boolean,
    refreshing: boolean,
    tabs: { readonly value: string; readonly items: ReadonlyArray<{ readonly id: string; readonly label: string; readonly count?: string }> } | null,
  ): void {
    if (!inShell || !this.isConnected) return;
    const off = this.offline;
    const tabsSig = tabs ? `${tabs.value}:${tabs.items.map((t) => `${t.id}=${t.label}#${t.count ?? ''}`).join('|')}` : '';
    const sig = `${busy ? 1 : 0}:${refreshing ? 1 : 0}:${off ? 1 : 0}:${tabsSig}`;
    if (sig === this.#lastViewActionsSig) return;
    this.#lastViewActionsSig = sig;
    const label = off ? 'Unavailable offline' : refreshing ? 'Refreshing quota…' : 'Refresh quota';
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
        tabs: tabs
          ? {
              ariaLabel: 'Quota view tabs',
              value: tabs.value,
              items: tabs.items,
              onChange: this.#onTopbarScopeChange,
            }
          : null,
      },
    }));
  }

  #setFilterControlsHidden(hidden: boolean, showProvider = false): void {
    this.#searchInput!.hidden = hidden;
    this.#providerSelect!.hidden = hidden || !showProvider;
    this.#visibilitySelect!.hidden = hidden;
    this.#windowSelect!.hidden = hidden;
  }

  #syncTitlebarVisibility(inShell: boolean, hideControlsInShell: boolean): void {
    if (this.#barControlsEl) this.#barControlsEl.hidden = inShell && hideControlsInShell;
    if (this.#barEl) {
      this.#barEl.hidden = Boolean(this.#barLeadEl?.hidden && this.#barControlsEl?.hidden);
    }
  }

  #requestRefresh(): void {
    if (this.refreshing || this.offline) return;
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
      detail: {
        view: 'quota',
        keys,
        model: cleanModel,
        segments,
      },
    }));
  }

  #emitRoute(opts?: { readonly replace?: boolean; readonly focus?: string; readonly model?: string | null }): void {
    const params: Record<string, string> = { view: 'quota' };
    params['tab'] = this.scope === 'models' ? 'models' : 'slots';
    if (this.window !== DEFAULT_QUOTA_WINDOW) params['window'] = this.window;
    if (this.scope === 'models' && this.#query.trim()) params['q'] = this.#query.trim();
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
    this.#filterEmptyBtn!.title = offRefresh ? 'Unavailable offline' : '';
    this.#filterEmptyBtn!.setAttribute('aria-label', offRefresh ? 'Unavailable offline' : btnLabel);
    this.#filterEmpty!.hidden = false;
  }

  #buildDom(): void {
    const doc = this.ownerDocument;

    // Titlebar: heading + Slots/Models tabs (standalone only; hoisted to #pane-topbar in shell)
    // + Models filter controls + Refresh (standalone only).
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
      { id: 'shared-slot', label: 'Slots' },
      { id: 'models', label: 'Models' },
    ];
    scopeTabs.setAttribute('aria-label', 'Quota view tabs');
    scopeTabs.setAttribute('data-part', 'scope-tabs');
    barLead.append(h1, scopeTabs);

    const barControls = doc.createElement('div');
    barControls.setAttribute('data-part', 'titlebar-controls');

    const search = doc.createElement('imp-input') as ImpInput;
    search.type = 'search';
    search.size = 'sm';
    search.clearable = true;
    search.placeholder = 'Filter models or endpoints…';
    search.setAttribute('aria-label', 'Filter models and endpoints');
    search.setAttribute('data-part', 'search');
    search.hidden = true;

    const provSel = doc.createElement('imp-select') as ImpSelect;
    provSel.size = 'sm';
    provSel.options = [{ value: '', label: 'All providers' }];
    provSel.value = '';
    provSel.setAttribute('aria-label', 'Filter by provider');
    provSel.setAttribute('data-part', 'provider-select');
    provSel.hidden = true;

    const visSel = doc.createElement('imp-select') as ImpSelect;
    visSel.size = 'sm';
    visSel.options = [
      { value: 'usable', label: 'Usable' },
      { value: 'configured', label: 'In config' },
      { value: 'excluded', label: 'Excluded' },
      { value: 'all', label: 'All' },
    ];
    visSel.value = this.#visibility;
    visSel.setAttribute('aria-label', 'Model visibility');
    visSel.setAttribute('data-part', 'visibility-select');
    visSel.hidden = true;

    const winSel = doc.createElement('imp-select') as ImpSelect;
    winSel.size = 'sm';
    winSel.options = WINDOW_OPTIONS;
    winSel.value = this.window;
    winSel.setAttribute('aria-label', 'Time window');
    winSel.setAttribute('data-part', 'window-select');
    winSel.hidden = true;

    const refresh = doc.createElement('imp-button') as ImpButton;
    refresh.variant = 'outline';
    refresh.size = 'sm';
    refresh.setAttribute('data-part', 'refresh');
    refresh.setAttribute('aria-label', 'Refresh quota');
    refresh.title = 'Refresh quota';
    const refIcon = doc.createElement('imp-icon');
    refIcon.setAttribute('name', 'refresh-cw');
    refIcon.setAttribute('size', 'sm');
    const refLabel = doc.createElement('span');
    refLabel.setAttribute('data-part', 'refresh-label');
    refLabel.textContent = 'Refresh';
    refresh.append(refIcon, refLabel);

    barControls.append(search, provSel, visSel, winSel, refresh);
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
    inlineRetry.setAttribute('data-part', 'inline-retry');
    inlineRetry.setAttribute('aria-label', 'Retry quota refresh');
    const inlineRetryLabel = doc.createElement('span');
    inlineRetryLabel.textContent = 'Retry';
    inlineRetry.append(inlineRetryLabel);
    inlineRetry.addEventListener('imp-action', () => this.#requestRefresh());
    inlineErr.append(inlineErrTxt, inlineRetry);

    // Quiet loading skeleton (initial load only).
    const loadingEl = doc.createElement('div');
    loadingEl.setAttribute('data-part', 'loading');
    loadingEl.setAttribute('aria-busy', 'true');
    loadingEl.hidden = true;
    const skGrid = doc.createElement('div');
    skGrid.setAttribute('data-part', 'loading-grid');
    for (let i = 0; i < 4; i++) {
      const sk = doc.createElement('imp-skeleton');
      sk.setAttribute('variant', 'rect');
      sk.setAttribute('data-part', 'card-skeleton');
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
    statePrimary.setAttribute('data-part', 'state-primary');
    const statePrimaryLabel = doc.createElement('span');
    statePrimaryLabel.setAttribute('data-part', 'state-primary-label');
    statePrimaryLabel.textContent = 'Refresh';
    statePrimary.append(statePrimaryLabel);
    statePrimary.addEventListener('imp-action', () => this.#requestRefresh());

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

    // Main content: Slots panel + Models endpoints panel + per-tab / filtered empty state.
    const content = doc.createElement('div');
    content.setAttribute('data-part', 'content');

    const slotPanelWrap = doc.createElement('div');
    slotPanelWrap.setAttribute('data-part', 'slot-panel-wrap');
    slotPanelWrap.hidden = true;

    const modelsPanelWrap = doc.createElement('div');
    modelsPanelWrap.setAttribute('data-part', 'models-panel-wrap');
    modelsPanelWrap.hidden = true;

    const filterEmpty = doc.createElement('imp-state-card') as ImpStateCard;
    filterEmpty.kind = 'empty';
    filterEmpty.icon = 'search';
    filterEmpty.title = 'No matching models';
    filterEmpty.description = 'No model endpoints match the current filter.';
    filterEmpty.setAttribute('data-part', 'tab-empty');
    filterEmpty.hidden = true;
    const filterEmptyBtn = doc.createElement('imp-button') as ImpButton;
    filterEmptyBtn.variant = 'outline';
    filterEmptyBtn.size = 'sm';
    filterEmptyBtn.setAttribute('data-slot', 'actions');
    filterEmptyBtn.setAttribute('data-part', 'tab-empty-action');
    const filterEmptyLabel = doc.createElement('span');
    filterEmptyLabel.setAttribute('data-part', 'tab-empty-label');
    filterEmptyLabel.textContent = 'Clear filters';
    filterEmptyBtn.append(filterEmptyLabel);
    filterEmptyBtn.addEventListener('imp-action', () => {
      if (this.#filterEmptyMode === 'show-all') this.visibility = 'all';
      else if (this.#filterEmptyMode === 'view-models') this.#selectScope('models');
      else if (this.#filterEmptyMode === 'refresh') this.#requestRefresh();
      else this.clearFilters();
    });
    filterEmpty.append(filterEmptyBtn);

    content.append(slotPanelWrap, modelsPanelWrap, filterEmpty);

    const drawer = doc.createElement('imp-models-quota-drawer') as ImpModelsQuotaDrawer;

    this.replaceChildren(bar, inlineErr, loadingEl, stateCard, content, drawer);
    this.#built = true;
    this.#barEl = bar;
    this.#barLeadEl = barLead;
    this.#barControlsEl = barControls;
    this.#scopeTabs = scopeTabs;
    this.#searchInput = search;
    this.#providerSelect = provSel;
    this.#visibilitySelect = visSel;
    this.#windowSelect = winSel;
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
    this.#modelsPanelWrap = modelsPanelWrap;
    this.#filterEmpty = filterEmpty;
    this.#filterEmptyBtn = filterEmptyBtn;
    this.#filterEmptyLabel = filterEmptyLabel;
    this.#drawer = drawer;
  }

  #syncRefreshUi(emitTopbar = true): void {
    if (!this.#built) return;
    const refreshing = this.refreshing;
    const off = this.offline;
    const busy = refreshing || this.loading;
    const label = off ? 'Unavailable offline' : refreshing ? 'Refreshing quota…' : 'Refresh quota';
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
      this.#inlineRetryBtn.title = off ? 'Unavailable offline' : '';
    }
    this.#statePrimaryBtn!.loading = refreshing;
    this.#statePrimaryBtn!.disabled = off;
    this.#statePrimaryBtn!.title = off ? 'Unavailable offline' : '';
    if (this.#drawer) {
      this.#drawer.refreshing = refreshing;
      this.#drawer.offline = off;
    }
    if (emitTopbar && this.#hasRendered) {
      this.#emitViewActions(this.dataset['inShell'] === 'true', busy, refreshing, this.#lastTopbarTabs);
    }
  }

  #renderSlotsTab(snap: QuotaSnapshot, inShell: boolean): void {
    this.#modelsPanelWrap!.hidden = true;
    // Slots hides the search input, so ignore any Models-tab filter query (e.g. `config:yes`)
    // and keep rendered slots aligned with the `Slots N` tab badge.
    const filtered = filterQuotaBuckets(snap, {
      scope: 'shared-slot',
      includeHidden: false,
    });
    const slotBuckets = filtered.map((f) => f.bucket);
    const hasSlots = slotBuckets.length > 0;
    this.toggleAttribute('data-compact-slots', hasSlots);
    this.#setFilterControlsHidden(true);
    this.#syncTitlebarVisibility(inShell, true);

    if (!hasSlots) {
      this.#lastSlotSnap = null;
      this.#lastSlotSig = '';
      this.#lastSlotDomSig = '';
      this.#slotPanelWrap!.hidden = true;
      this.#slotPanelWrap!.replaceChildren();
      if (snap.models.length > 0) {
        this.#showFilterEmpty('gauge', 'No shared slots', 'No shared-slot pools are configured for this workspace.', 'view-models', 'View models');
      } else {
        this.#showFilterEmpty('gauge', 'No shared slots', 'No shared-slot pools have been reported yet.', 'refresh', 'Refresh');
      }
      return;
    }

    this.#filterEmpty!.hidden = true;
    this.#slotPanelWrap!.hidden = false;
    const slotSig = `${this.window}|${slotBuckets.map((b) => b.bucketKey).join(',')}`;
    if (this.#lastSlotSnap === snap && this.#lastSlotSig === slotSig) return;
    const sameSig = this.#lastSlotSig === slotSig;
    this.#lastSlotSnap = snap;
    this.#lastSlotSig = slotSig;
    const wrap = this.#slotPanelWrap!;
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
    const domSig = slotNodeSig(nextPanel);
    if (sameSig && domSig === this.#lastSlotDomSig && wrap.childElementCount > 0) return;
    this.#lastSlotDomSig = domSig;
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

  #renderModelsTab(snap: QuotaSnapshot, inShell: boolean): void {
    this.removeAttribute('data-compact-slots');
    this.#slotPanelWrap!.hidden = true;

    const { rows: allRows, summary } = this.#getEndpoints(snap);
    if (summary.total === 0) {
      this.#setFilterControlsHidden(true);
      this.#syncTitlebarVisibility(inShell, true);
      this.#lastModelsSig = '';
      this.#modelsPanelWrap!.hidden = true;
      this.#modelsPanelWrap!.replaceChildren();
      this.#showFilterEmpty('gauge', 'No model endpoints', 'No model endpoints have been discovered yet. Refresh to poll providers.', 'refresh', 'Refresh');
      return;
    }

    const showProvider = summary.providers.length > 1;
    if (this.#provider && !summary.providers.some((p) => p.id.toLowerCase() === this.#provider.toLowerCase())) {
      this.#provider = '';
    }
    if (showProvider) {
      const pOpts: SelectOption[] = [
        { value: '', label: 'All providers' },
        ...summary.providers.map((p) => ({
          value: p.id,
          label: `${p.id} (${formatNumber(this.#visibility === 'usable' ? p.usable : p.total)})`,
        })),
      ];
      const pSig = pOpts.map((o) => `${o.value}:${o.label}`).join('|');
      if (pSig !== this.#providerOptsSig) {
        this.#providerOptsSig = pSig;
        this.#providerSelect!.options = pOpts;
      }
      if (this.#providerSelect!.value !== this.#provider) this.#providerSelect!.value = this.#provider;
    }

    const exclCount = allRows.filter((r) => r.status.isExcluded || r.status.isDropped).length;
    const vOpts: SelectOption[] = [
      { value: 'usable', label: `Usable (${formatNumber(summary.usable)})` },
      { value: 'configured', label: `In config (${formatNumber(summary.configured)})` },
      { value: 'excluded', label: `Excluded (${formatNumber(exclCount)})` },
      { value: 'all', label: `All (${formatNumber(summary.total)})` },
    ];
    const vSig = vOpts.map((o) => `${o.value}:${o.label}`).join('|');
    if (vSig !== this.#visibilityOptsSig) {
      this.#visibilityOptsSig = vSig;
      this.#visibilitySelect!.options = vOpts;
    }
    if (this.#visibilitySelect!.value !== this.#visibility) this.#visibilitySelect!.value = this.#visibility;

    this.#setFilterControlsHidden(false, showProvider);
    this.#syncTitlebarVisibility(inShell, false);

    const filtered = filterModelEndpoints(allRows, {
      query: this.#query,
      provider: this.#provider,
      visibility: this.#visibility,
    });

    this.#modelsPanelWrap!.hidden = false;
    const sig = modelEndpointsSignature(filtered, summary, {
      visibility: this.#visibility,
      readOnly: this.readOnly,
      offline: this.offline,
      highlightedModelId: this.#highlightedModelId,
      collapsedProviders: this.#collapsedProviders,
    });
    const wrap = this.#modelsPanelWrap!;
    if (sig !== this.#lastModelsSig || wrap.childElementCount === 0) {
      this.#lastModelsSig = sig;
      const doc = this.ownerDocument;
      const active = doc.activeElement instanceof HTMLElement && wrap.contains(doc.activeElement)
        ? doc.activeElement
        : null;
      const focusPart = active?.getAttribute('data-part') ?? '';
      const focusModel = active?.dataset['modelId'] ?? '';
      const focusProv = active?.dataset['provider'] ?? '';
      const panel = renderModelEndpointsPanel(doc, {
        rows: filtered,
        summary,
        visibility: this.#visibility,
        readOnly: this.readOnly,
        offline: this.offline,
        highlightedModelId: this.#highlightedModelId,
        collapsedProviders: this.#collapsedProviders,
        onToggleProvider: (prov) => {
          if (this.#collapsedProviders.has(prov)) this.#collapsedProviders.delete(prov);
          else this.#collapsedProviders.add(prov);
          this.#render();
          this.bumpEpoch();
        },
        onInspectModel: (bk, mid, op) => {
          this.inspectPool(bk, mid, op);
        },
        onSetDefaultModel: (modelId) => {
          if (this.readOnly || this.offline) return;
          this.emit<ModelSetDefaultDetail>('imp-model-set-default', {
            modelId,
            previousModelId: this.#snapshot.defaultModel ?? null,
          });
        },
        onShowUnavailableInConfig: () => {
          this.#provider = '';
          this.#visibility = 'excluded';
          this.#query = 'config:yes';
          if (this.#searchInput) this.#searchInput.value = this.#query;
          this.#render();
          this.#emitRoute();
          this.bumpEpoch();
        },
      });
      wrap.replaceChildren(panel);
      if (active && focusPart) {
        const sel = focusModel
          ? `[data-part="${cssEsc(focusPart)}"][data-model-id="${cssEsc(focusModel)}"]`
          : focusProv
            ? `[data-part="${cssEsc(focusPart)}"][data-provider="${cssEsc(focusProv)}"]`
            : `[data-part="${cssEsc(focusPart)}"]`;
        wrap.querySelector<HTMLElement>(sel)?.focus({ preventScroll: true });
      }
    }

    if (filtered.length === 0) {
      const hasNarrowFilter = this.#query.trim().length > 0 || this.#provider.length > 0;
      if (!hasNarrowFilter && this.#visibility === 'usable') {
        this.#showFilterEmpty(
          'search',
          'No usable models',
          `All ${formatNumber(summary.total)} discovered model endpoints are currently dropped or excluded.`,
          'show-all',
          `Show all (${formatNumber(summary.total)})`,
        );
      } else {
        this.#showFilterEmpty('search', 'No matching models', 'No model endpoints match the current filter.', 'clear', 'Clear filters');
      }
    } else {
      this.#filterEmpty!.hidden = true;
    }
  }

  #syncSearchState(activeScope: QuotaScopeFilter): void {
    const inModels = activeScope === 'models';
    const q = inModels ? this.#query.trim() : '';
    const active = inModels && (q.length > 0 || this.#provider.length > 0 || this.#visibility !== 'usable');
    if (this.#searchFilter.peek() !== q) this.#searchFilter.value = q;
    if (this.#searchActive.peek() !== active) this.#searchActive.value = active;
    this.#searchVersion.value = this.#searchVersion.peek() + 1;
  }

  #buildSearchItems(): readonly PageSearchItem[] {
    const snap = this.#snapshot;
    const inModels = this.scope === 'models';
    const out: PageSearchItem[] = [];
    if (!inModels) {
      for (const f of filterQuotaBuckets(snap, { scope: 'shared-slot', includeHidden: false })) {
        const b = f.bucket;
        out.push({
          id: `quota:slot:${b.bucketKey}`,
          label: b.displayName || b.bucketId,
          description: [b.provider, b.freshnessText].filter(Boolean).join(' \u00b7 '),
          category: 'Quota',
          icon: 'gauge',
          badge: 'Slot',
          keywords: [b.bucketId, b.bucketKey, b.provider],
          onSelect: () => { this.inspectPool(b.bucketKey); },
        });
      }
    }
    const { rows } = this.#getEndpoints(snap);
    const vis = filterModelEndpoints(rows, {
      provider: inModels ? this.#provider : '',
      visibility: inModels ? this.#visibility : 'usable',
      query: inModels ? this.#query : '',
    });
    for (const r of vis.slice(0, 200)) {
      const m = r.model;
      out.push({
        id: `quota:model:${m.provider}:${m.id}`,
        label: m.displayName || m.id,
        description: [m.provider, r.headroomText, r.poolLabel].filter(Boolean).join(' \u00b7 '),
        category: 'Quota',
        icon: 'gauge',
        badge: r.status.label,
        keywords: [m.id, m.provider, ...m.aliases],
        tags: collectModelEndpointSearchTags(r),
        onSelect: () => { this.focusModel(m.id); },
      });
    }
    return out;
  }

  #render(): void {
    if (!this.#built) return;
    const snap = this.#snapshot;
    const busy = this.refreshing || this.loading;
    this.#syncRefreshUi(false);
    if (this.#windowSelect!.value !== this.window) this.#windowSelect!.value = this.window;

    const inShell = Boolean(this.closest('[data-widget="workbench.shell"]'));
    this.dataset['inShell'] = inShell ? 'true' : 'false';
    this.#refreshBtn!.hidden = inShell;
    this.#scopeTabs!.hidden = inShell;
    if (this.#barLeadEl) this.#barLeadEl.hidden = inShell;

    const activeScope: QuotaScopeFilter = this.scope === 'models' ? 'models' : 'shared-slot';
    this.dataset['scope'] = activeScope;
    this.#syncSearchState(activeScope);
    const slotCount = snap.scopes.sharedSlot;
    const slotCountLabel = slotCount > 0 ? formatNumber(slotCount) : undefined;
    const tabs = [
      { id: 'shared-slot', label: slotCountLabel ? `Slots (${slotCountLabel})` : 'Slots' },
      { id: 'models', label: 'Models' },
    ];
    const topbarTabs: Array<{ readonly id: string; readonly label: string; readonly count?: string }> = [
      { id: 'shared-slot', label: 'Slots', ...(slotCountLabel ? { count: slotCountLabel } : {}) },
      { id: 'models', label: 'Models' },
    ];
    const sig = tabs.map((t) => `${t.id}:${t.label}`).join('|');
    if (sig !== this.#scopeTabsSig) {
      this.#scopeTabsSig = sig;
      this.#scopeTabs!.tabs = tabs;
    }
    if (this.#scopeTabs!.value !== activeScope) this.#scopeTabs!.value = activeScope;

    const hasAnyData = snap.buckets.length > 0 || snap.models.length > 0;
    const hasActiveData = activeScope === 'models' ? snap.models.length > 0 : snap.buckets.length > 0;
    const isInitialLoading = this.loading && (!this.#hasData || !hasActiveData);
    const errMsg = this.error.trim();

    this.#lastTopbarTabs = isInitialLoading && !hasAnyData ? null : { value: activeScope, items: topbarTabs };
    this.#hasRendered = true;
    this.#emitViewActions(inShell, busy, this.refreshing, this.#lastTopbarTabs);

    // State 1: Initial loading skeleton.
    if (isInitialLoading) {
      this.#loadingSince ??= performance.now();
      delete this.#contentEl!.dataset['reveal'];
      this.dataset['state'] = 'loading';
      this.removeAttribute('data-compact-slots');
      this.#setFilterControlsHidden(true);
      this.#syncTitlebarVisibility(inShell, true);
      this.#loadingEl!.hidden = false;
      this.#stateCard!.hidden = true;
      this.#contentEl!.hidden = true;
      this.#inlineErrorEl!.hidden = true;
      return;
    }
    this.#loadingEl!.hidden = true;

    // State 2: Blocking offline or error card when no pools or models are loaded yet.
    if ((errMsg || (this.offline && !this.#hasData)) && !hasAnyData) {
      this.#loadingSince = null;
      const isOff = this.offline;
      this.dataset['state'] = isOff ? 'offline' : 'error';
      this.removeAttribute('data-compact-slots');
      this.#setFilterControlsHidden(true);
      this.#syncTitlebarVisibility(inShell, true);
      this.#stateCard!.hidden = false;
      this.#stateCard!.kind = isOff ? 'offline' : 'error';
      this.#stateCard!.icon = isOff ? 'wifi-off' : '';
      this.#stateCard!.title = isOff ? 'Quota not available offline' : 'Unable to load quota telemetry';
      this.#stateCard!.description = isOff
        ? (errMsg || 'Quota telemetry has not been cached on this device yet. Reconnect to load it.')
        : errMsg;
      this.#statePrimaryLabel!.textContent = 'Retry';
      this.#statePrimaryBtn!.disabled = isOff;
      this.#statePrimaryBtn!.title = isOff ? 'Unavailable offline' : '';
      this.#statePrimaryBtn!.setAttribute('aria-label', isOff ? 'Unavailable offline' : 'Retry loading quota');
      this.#stateSecondaryBtn!.hidden = true;
      this.#contentEl!.hidden = true;
      this.#inlineErrorEl!.hidden = true;
      return;
    }

    // State 3: Calm empty state when loaded with zero pools and zero models.
    if (!hasAnyData) {
      this.#loadingSince = null;
      this.dataset['state'] = 'empty';
      this.removeAttribute('data-compact-slots');
      this.#setFilterControlsHidden(true);
      this.#syncTitlebarVisibility(inShell, true);
      this.#stateCard!.hidden = false;
      this.#stateCard!.kind = 'empty';
      this.#stateCard!.icon = 'gauge';
      this.#stateCard!.title = 'No model providers configured';
      this.#stateCard!.description = 'Configure a model provider in Settings, or refresh to check current slots and model endpoints.';
      this.#statePrimaryLabel!.textContent = 'Refresh';
      this.#statePrimaryBtn!.disabled = this.offline;
      this.#statePrimaryBtn!.title = this.offline ? 'Unavailable offline' : '';
      this.#statePrimaryBtn!.setAttribute('aria-label', this.offline ? 'Unavailable offline' : 'Refresh quota');
      this.#stateSecondaryBtn!.hidden = false;
      this.#contentEl!.hidden = true;
      this.#inlineErrorEl!.hidden = true;
      return;
    }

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
    this.dataset['state'] = allUnmetered ? 'unmetered' : snap.kpi.stalePools > 0 ? 'stale' : 'ready';

    if (activeScope === 'models') {
      this.#renderModelsTab(snap, inShell);
    } else {
      this.#renderSlotsTab(snap, inShell);
    }
  }
}

export function defineModelsQuotaView(): typeof ImpModelsQuotaView {
  return defineComponent(IMP_MODELS_QUOTA_VIEW_TAG, ImpModelsQuotaView);
}

defineModelsQuotaView();
