import '@imp/components/select';
import type { DrivableSpec, JsonObject } from '@imp/core/drivable';
import type { WidgetRegistry } from '@imp/core/widgets';
import { MISSING_VALUE } from '@imp/core/format';
import { movePaneElement } from '@imp/core/layout';
import { LOADING_DELAY_MS, tierDurationMs } from '@imp/core/motion';
import { signal as createSignal, untrack } from '@imp/core/reactive';
import { defineBadge } from '@imp/components/badge';
import { defineButton } from '@imp/components/button';
import type { ImpButton } from '@imp/components/button';
import { ImpElement, defineComponent } from '@imp/components/element';
import type { PropSpec } from '@imp/components/element';
import { defineIcon } from '@imp/components/icon';
import { defineInput } from '@imp/components/input';
import type { ImpInput, InputValueDetail } from '@imp/components/input';
import { defineMeter } from '@imp/components/meter';
import { isPlainEscape, registerPageSearch } from '@imp/components/omnibox_search';
import type { PageSearchItem } from '@imp/components/omnibox_search';
import { definePlot } from '@imp/components/plot';
import type { ImpPlot } from '@imp/components/plot';
import { type StickySectionsHandle, attachStickySections } from '@imp/components/section';
import type { ImpSelect, SelectOption } from '@imp/components/select';
import { defineSkeleton } from '@imp/components/skeleton';
import { defineStateCard } from '@imp/components/state_card';
import type { ImpStateCard } from '@imp/components/state_card';
import { defineTabs } from '@imp/components/tabs';
import type { ImpTabs, TabsChangeDetail } from '@imp/components/tabs';
import { acquireQuotaDetailDock, defineModelsQuotaDrawer, ImpModelsQuotaDrawer } from './quota_drawer.js';
import { patchSlotGuardrailsAges, renderSlotGuardrailsPanel, slotGuardrailsSignature } from './quota_guardrails.js';
import { DEFAULT_QUOTA_WINDOW, DEFAULT_SLOT_PLOT_DIM, DEFAULT_SLOT_PLOT_SERIES, QUOTA_SEARCH_TAGS, SLOT_METRIC_KEYS, SLOT_PLOT_DIM_KEYS, SLOT_PLOT_DIM_META, buildQuotaPlotSpec, collectSlotSearchTags, evaluateQuotaRisk, filterQuotaBuckets, formatQuotaRoute, isLegacyQuotaTab, normalizeQuotaTabId, normalizeScopeFilter, normalizeSlotPlotDim, normalizeSlotPlotSeries, normalizeWindowId, parseQuotaParams, parseQuotaRoute, sortSharedSlotBuckets } from './quota_model.js';
import type { ProjectedBucket, QuotaDataInput, QuotaPlotSpec, QuotaRouteState, QuotaScopeFilter, QuotaSnapshot, QuotaTabPluginHost, QuotaWindowId, SlotPlotDimKey, SlotPlotSeriesMode } from './quota_model.js';
import { createWorkingToasts, toast } from '@imp/components/toast';
import { defineModelsQuotaPill } from './quota_pill.js';
import type { QuotaNavigateDetail, QuotaRefreshDetail } from './quota_pill.js';
import { _bindModelsDomHooks } from './quota_model.js';
export { type QuotaRouteState, formatQuotaRoute, parseQuotaParams, parseQuotaRoute };

const frz = Object.freeze;

import { IMP_MODELS_QUOTA_VIEW_TAG } from './quota_model.js';
export { IMP_MODELS_QUOTA_VIEW_TAG };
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
  return `${spec.metric}\x01${spec.dim ?? ''}\x01${spec.title}\x01${spec.note ?? ''}\x01${spec.pointCount}\x01${spec.y.unit ?? ''}\x01${spec.y.label ?? ''}\x01${dom}\x01${spec.marks.length}\x01${h.toString(36)}`;
}

const SLOT_DIM_TABS = frz(
  SLOT_METRIC_KEYS.map((id) => ({ id, label: SLOT_PLOT_DIM_META[id].shortLabel })),
);
const SLOT_DIM_TABS_CAP = frz(
  SLOT_PLOT_DIM_KEYS.map((id) => ({ id, label: SLOT_PLOT_DIM_META[id].shortLabel })),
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
  static override readonly props: Readonly<Record<string, PropSpec>> = frz({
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

  #b: QuotaSnapshot = evaluateQuotaRisk({});
  #D = false;
  #x: number | null = null;
  #r: ReturnType<typeof setTimeout> | null = null;
  #al = false;
  #d = '';
  #e: SlotPlotDimKey = DEFAULT_SLOT_PLOT_DIM;
  #g: SlotPlotSeriesMode = DEFAULT_SLOT_PLOT_SERIES;
  #h = '';
  #V: string | null = null;
  #W: QuotaDataInput | null = null;
  #X: number | undefined = undefined;

  readonly #Y = createSignal(0);
  readonly #Z = createSignal('');
  readonly #aa = createSignal(false);

  #y = false;
  #E = false;
  #z: AbortSignal | null = null;
  #F = '';
  #G: HTMLButtonElement | null = null;
  #ab: HTMLElement | null = null;
  #H: HTMLDivElement | null = null;
  #I: HTMLDivElement | null = null;
  #f: ImpInput | null = null;
  #refreshBtn: ImpButton | null = null;
  #ac: HTMLSpanElement | null = null;
  #s: HTMLDivElement | null = null;
  #am: HTMLSpanElement | null = null;
  #A: ImpButton | null = null;
  #J: HTMLDivElement | null = null;
  #t: ImpStateCard | null = null;
  #statePrimaryBtn: ImpButton | null = null;
  #an: HTMLSpanElement | null = null;
  #ao: ImpButton | null = null;
  #u: HTMLDivElement | null = null;
  #pw: HTMLDivElement | null = null;
  #ww: HTMLDivElement | null = null;
  #pt: ImpTabs | null = null;
  #reg: WidgetRegistry | null = null;
  #host: QuotaTabPluginHost | null = null;
  #hostSig = createSignal(0);
  #tab = '';
  #rawTab = '';
  #actTab = '';
  #normKey = '';
  #slotOn = false;
  #tabs: readonly import('./quota_providers.js').ProjectedQuotaProviderTab[] = [];
  #pm: typeof import('./quota_providers.js') | 0 | 1 | 2 = 0;
  #m: HTMLDivElement | null = null;
  #j: HTMLDivElement | null = null;
  #B: SlotHistoryRefs | null = null;
  #K = '';
  #v = '';
  #L = '';
  #n: ImpStateCard | null = null;
  #o: ImpButton | null = null;
  #ad: HTMLSpanElement | null = null;
  #ap: FilterEmptyMode = 'clear';
  #a: ImpModelsQuotaDrawer | null = null;
  #i: { readonly pool?: string; readonly model?: string } | null = null;
  #k = '';
  #p = false;
  #ae = false;
  #M = '';
  #N: QuotaSnapshot | null = null;
  #O: QuotaWindowId | '' = '';
  #P = '';
  #Q = '';
  #C = false;
  #af = false;
  #R: MutationObserver | null = null;
  #S: ResizeObserver | null = null;
  #st: StickySectionsHandle | null = null;

  get snapshot(): QuotaSnapshot {
    return this.#b;
  }

  set snapshot(next: QuotaSnapshot) {
    const unchanged = this.#D && this.#b === next;
    this.#b = next;
    this.#D = true;
    if (this.window !== next.windowId) this.window = next.windowId;
    const pending = this.#i;
    if (pending && (next.buckets.length > 0 || next.models.length > 0)) {
      const handled =
        (pending.model && (!pending.pool || next.buckets.length > 0)
          ? this.focusModel(pending.model, { openDrawer: Boolean(pending.pool) })
          : false) ||
        (pending.pool ? this.inspectPool(pending.pool, null, null, { emitRoute: false }) : false);
      if (handled) {
        this.#i = null;
        if (this.isConnected) this.#a?.updateSnapshot(next);
        this.bumpEpoch();
        return;
      }
      const poolReady = !pending.pool || next.buckets.length > 0;
      const modelReady = !pending.model || (next.models.length > 0 && next.buckets.length > 0);
      if (poolReady && modelReady) this.#i = null;
    }
    if (unchanged) return;
    if (this.isConnected) {
      const hidden = this.#ag();
      const emptied = next.buckets.length === 0 && next.models.length === 0;
      const deferDrawer = hidden && !emptied && (!this.#a?.open || Boolean(this.#a.closest('[hidden]')));
      this.#af = deferDrawer;
      this.#c();
      if (!deferDrawer) {
        this.#a?.updateSnapshot(next);
        if (this.#a?.open && this.#a.currentBucket) {
          this.#q(this.#a.currentBucket, this.#a.focusedModelId);
        }
      }
    }
    this.bumpEpoch();
  }

  get query(): string {
    return this.#d;
  }

  set query(next: string) {
    const v = String(next ?? '');
    if (this.#d === v) return;
    this.#d = v;
    if (this.#f && this.#f.value !== v) this.#f.value = v;
    if (this.isConnected) this.#c();
    this.bumpEpoch();
  }

  get plotMetric(): SlotPlotDimKey {
    return this.#e;
  }

  set plotMetric(next: SlotPlotDimKey) {
    const v = normalizeSlotPlotDim(next);
    if (this.#e === v) return;
    this.#e = v;
    if (this.isConnected) this.#c();
    this.bumpEpoch();
  }

  get plotSeries(): SlotPlotSeriesMode {
    return this.#g;
  }

  set plotSeries(next: SlotPlotSeriesMode) {
    const v = normalizeSlotPlotSeries(next);
    if (this.#g === v) return;
    this.#g = v;
    if (this.isConnected) this.#c();
    this.bumpEpoch();
  }

  get plotSlot(): string {
    return this.#h;
  }

  set plotSlot(next: string) {
    const v = String(next ?? '').trim();
    if (this.#h === v) return;
    this.#h = v;
    if (this.isConnected) this.#c();
    this.bumpEpoch();
  }

  get highlightedKey(): string | null {
    return this.#V;
  }

  get drawerElement(): ImpModelsQuotaDrawer | null {
    return this.#a;
  }

  get activeTab(): string {
    return this.#tab;
  }

  set activeTab(next: string) {
    if (!this.#setReqTab(next)) return;
    if (this.isConnected) this.#c();
    this.bumpEpoch();
  }

  get isSlotTabActive(): boolean {
    if (this.#y && this.isConnected) return this.#slotOn;
    const snap = this.#b;
    if (snap.scopes.sharedSlot <= 0) return false;
    const wantP = this.#hasRegTabs() || snap.visibleBuckets.some((b) => b.meta.providerQuota || b.meta.quotaTab);
    return !wantP;
  }

  setTabRegistry(registry: WidgetRegistry | null, host?: QuotaTabPluginHost | null): void {
    const nextHost = host ?? null;
    if (this.#reg === registry && this.#host === nextHost) return;
    this.#reg = registry;
    this.#host = nextHost;
    this.#hostSig.value += 1;
    if (this.isConnected) this.#c();
  }

  #setReqTab(next: unknown): boolean {
    const raw = typeof next === 'string' ? next.trim() : '';
    const v = isLegacyQuotaTab(raw) ? 'slots' : normalizeQuotaTabId(raw);
    if (this.#tab === v && this.#rawTab === raw) return false;
    this.#tab = v;
    this.#rawTab = raw;
    this.#normKey = '';
    return true;
  }

  #selectSlotBucketTab(b: ProjectedBucket, syncRaw = false): void {
    const hit = this.#tabs.find((t) => t.slotBucketKeys.includes(b.bucketKey));
    const tid = hit?.id ?? (normalizeQuotaTabId(b.meta.quotaTab?.['id']) || 'slots');
    this.#tab = tid;
    if (syncRaw) this.#rawTab = tid;
    this.#normKey = '';
  }

  setData(input: QuotaDataInput, opts?: { readonly nowMs?: number; readonly window?: QuotaWindowId }): QuotaSnapshot {
    this.#W = input;
    this.#X = opts?.nowMs;
    const win = opts?.window !== undefined ? normalizeWindowId(opts.window) : this.window;
    if (this.window !== win) this.window = win;
    const snap = evaluateQuotaRisk(input, {
      ...(opts?.nowMs !== undefined ? { nowMs: opts.nowMs } : {}),
      window: win,
      previous: this.#b.hysteresis,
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
    const target = this.#b.buckets.find(
      (b) => b.scopeCategory === 'shared-slot' && (b.bucketKey === bucketKey || b.bucketId === bucketKey),
    );
    if (!target) return false;
    this.#selectSlotBucketTab(target, opts?.emitRoute !== false);
    this.#V = focusModelId ? `model:${target.bucketKey}:${focusModelId}` : `pool:${target.bucketKey}`;
    this.#i = null;
    if (this.isConnected) {
      const active = this.ownerDocument.activeElement;
      const pre =
        opener ??
        (active instanceof HTMLElement && this.contains(active) && !this.#a?.contains(active) ? active : null);
      this.#c();
      const post =
        pre && pre.isConnected
          ? pre
          : this.querySelector<HTMLElement>(
              `[data-part="slot-card"][data-bucket-key="${cssEsc(target.bucketKey)}"] [data-part="slot-title-btn"]`,
            );
      this.#a?.inspect(this.#b, target.bucketKey, focusModelId, post);
      this.dataset['detailOpen'] = 'true';
      this.#q(target, focusModelId);
      this.dispatchEvent(
        new CustomEvent<{ readonly bucketKey: string; readonly window: QuotaWindowId }>('imp-quota-inspect', {
          bubbles: true,
          composed: true,
          detail: { bucketKey: target.bucketKey, window: this.window },
        }),
      );
      if (this.#a?.dataset['mobileDocked'] === 'true' && this.contains(this.#a)) {
        this.scrollTop = 0;
        this.#st?.measure();
      }
      if (opts?.emitRoute !== false) {
        this.#k = `${target.bucketKey}\0${focusModelId ?? ''}`;
        this.#l({ focus: target.bucketKey, model: focusModelId });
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
    for (const b of this.#b.visibleBuckets) {
      if (b.scopeCategory !== 'shared-slot') continue;
      const m = b.models.find((c) => c.id === q || c.id.toLowerCase() === lower);
      if (m) {
        hitBucket = b;
        hitId = m.id;
        break;
      }
    }
    if (!hitBucket) return false;
    this.#selectSlotBucketTab(hitBucket);
    this.#i = null;
    this.scope = 'shared-slot';
    this.#V = `model:${hitBucket.bucketKey}:${hitId}`;
    if (this.isConnected) {
      this.#c();
      const cardEl = this.querySelector<HTMLElement>(
        `[data-part="slot-card"][data-bucket-key="${cssEsc(hitBucket.bucketKey)}"]`,
      );
      cardEl?.scrollIntoView?.({ block: 'nearest' });
      if (opts?.openDrawer) {
        this.#a?.inspect(this.#b, hitBucket.bucketKey, hitId);
        this.dataset['detailOpen'] = 'true';
        if (this.#a?.dataset['mobileDocked'] === 'true' && this.contains(this.#a)) {
          this.scrollTop = 0;
          this.#st?.measure();
        }
      }
      this.#q(hitBucket, hitId);
    }
    this.bumpEpoch();
    return true;
  }

  applyRoute(route: QuotaRouteState): void {
    if (route.scope !== undefined) this.scope = normalizeScopeFilter(route.scope);
    if (route.tab !== undefined) this.#setReqTab(route.tab);
    else if (route.scope !== undefined) this.#setReqTab('slots');
    if (route.window !== undefined) {
      const nextWin = normalizeWindowId(route.window);
      if (nextWin !== this.window) this.#ah(nextWin, false);
    }
    if (route.metric !== undefined) this.#e = normalizeSlotPlotDim(route.metric);
    if (route.series !== undefined) this.#g = normalizeSlotPlotSeries(route.series);
    if (route.slot !== undefined) this.#h = route.slot.trim();
    if (route.query !== undefined) {
      this.#d = route.query;
      if (this.#f) this.#f.value = route.query;
    }
    const focusKey = route.pool || route.model ? `${route.pool ?? ''}\0${route.model ?? ''}` : '';
    this.#p = Boolean(route.pool || route.model);
    if (!focusKey) {
      this.#i = null;
      this.#k = '';
      delete this.dataset['detailOpen'];
      this.#q(null, null);
      this.#ai();
      if (this.isConnected) this.#c();
      return;
    }
    // Only open a deep-linked slide-over ONCE per unique focus target; subsequent route/SSE
    // notifications carrying the same focus key never re-open a dismissed slide-over.
    if (focusKey === this.#k) {
      if (this.isConnected) this.#c();
      return;
    }
    this.#i = null;
    if (!route.pool && this.#a?.open) {
      delete this.dataset['detailOpen'];
      this.#ai();
    }
    if (route.model && (!route.pool || this.#b.buckets.length > 0)) {
      if (this.focusModel(route.model, { openDrawer: Boolean(route.pool) })) {
        this.#k = focusKey;
        return;
      }
    }
    if (route.pool) {
      if (this.inspectPool(route.pool, null, null, { emitRoute: false })) {
        this.#k = focusKey;
        return;
      }
    }
    if (
      (route.pool && this.#b.buckets.length === 0) ||
      (route.model && (this.#b.models.length === 0 || this.#b.buckets.length === 0))
    ) {
      this.#i = {
        ...(route.pool ? { pool: route.pool } : {}),
        ...(route.model ? { model: route.model } : {}),
      };
      this.#k = focusKey;
    }
    if (this.isConnected) this.#c();
  }

  clearFilters(opts?: { readonly replace?: boolean }): void {
    this.#d = '';
    if (this.#f) this.#f.value = '';
    if (this.isConnected) {
      const active = this.ownerDocument.activeElement;
      const hadSearchFocus = Boolean(active && this.#f?.contains(active));
      this.#c();
      if (hadSearchFocus && this.#f?.hidden) {
        const firstTab = this.querySelector<HTMLElement>('[data-part="slot-window-tabs"] [role="tab"][aria-selected="true"]');
        if (firstTab) firstTab.focus({ preventScroll: true });
        else this.#aj();
      }
    }
    this.#l(opts?.replace ? { replace: true } : undefined);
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

    if (!this.#y) this.#aA();
    this.#st = attachStickySections(this, { signal, maxMobileLevels: 1 });
    this.#z = signal;
    this.#E = false;
    this.#F = '';
    this.#G = null;
    signal.addEventListener('abort', () => {
      this.#st = null;
      this.#T();
      if (this.#ww && typeof this.#pm === 'object') this.#pm.unmountWidgetTab(this.#ww);
      this.#slotOn = false;
      if (this.#z === signal) this.#z = null;
      this.#E = false;
      this.#F = '';
      this.#G = null;
      this.#C = false;
      this.#aq();
    }, { once: true });
    this.dataset['inShell'] = this.closest('[data-widget="workbench.shell"]') ? 'true' : 'false';

    registerPageSearch(this, {
      id: 'models.quota',
      label: 'Search Quota',
      placeholder: 'Search slots or #tag\u2026',
      version: this.#Y,
      filterActive: this.#aa,
      getTags: () => QUOTA_SEARCH_TAGS,
      getFilter: () => this.#Z.value,
      applyFilter: (q) => {
        const next = q.trim();
        this.#d = next;
        if (this.#f) this.#f.value = next;
        if (this.isConnected) this.#c();
        this.#l({ replace: true });
        this.bumpEpoch();
      },
      clearFilter: () => {
        this.clearFilters({ replace: true });
      },
      getItems: () => this.#aC(),
    }, signal);

    this.#f!.addEventListener(
      'keydown',
      (ev) => {
        if (!isPlainEscape(ev, Boolean(this.#f?.composing))) return;
        if (!this.#d) return;
        ev.preventDefault();
        ev.stopPropagation();
        this.clearFilters({ replace: true });
      },
      { capture: true, signal },
    );

    this.#f!.addEventListener(
      'imp-input',
      (ev) => {
        this.#d = (ev as CustomEvent<InputValueDetail>).detail.value;
        this.#c();
        this.bumpEpoch();
      },
      { signal },
    );

    this.#refreshBtn!.addEventListener('imp-action', () => this.#w(), { signal });

    const drw = this.#a!;
    drw.setOwnerView(this);
    const placeDrawer = (host: HTMLElement | null): void => {
      const dest = host ?? this;
      if (drw.parentElement !== dest) movePaneElement(dest, drw);
      drw.syncDocked();
      this.#st?.measure();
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
        this.#i = null;
        delete this.dataset['detailOpen'];
        this.#st?.measure();
        this.#q(null, null);
        if (this.#ae) return;
        this.#k = '';
        if (this.#p) {
          this.#p = false;
          this.#l({ replace: true });
        }
        this.bumpEpoch();
      },
      { signal },
    );

    this.effect(() => {
      void this.loading;
      void this.refreshing;
      void this.offline;
      untrack(() => this.#ar());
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
      void this.#hostSig.value;
      const dp = this.#host?.disabledPlugins;
      if (dp && 'value' in dp) void dp.value;
      untrack(() => {
        if (this.#a) {
          this.#a.readOnly = ro;
          this.#a.offline = off;
        }
        this.#c();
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
        activeTab: this.#actTab || this.#tab || (this.#tabs[0]?.id ?? null),
        tabs: this.#tabs.map((t) => t.id),
        query: this.#d,
        plotMetric: this.#e,
        plotSeries: this.#g,
        plotSlot: this.#h || null,
        historyLoading: this.historyLoading,
        historyError: this.historyError || null,
        slotCount: this.#b.scopes.sharedSlot,
        modelCount: this.#b.models.length,
        poolCount: this.#b.visibleBuckets.length,
        constrainedCount: this.#b.kpi.constrainedCount,
        drawerOpen: Boolean(this.#a?.open),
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
            this.#l();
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
            this.#aD(String(args['scope'] ?? ''));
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
            this.#ah(normalizeWindowId(args['window']), true);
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
              metric: { type: 'string', enum: [...SLOT_PLOT_DIM_KEYS] },
              series: { type: 'string', enum: ['guardrail', 'mine', 'pool', 'remaining'] },
              slot: { type: 'string' },
            },
          },
          run: (args) => {
            if (args['metric'] !== undefined) this.#e = normalizeSlotPlotDim(args['metric']);
            if (args['series'] !== undefined) this.#g = normalizeSlotPlotSeries(args['series']);
            if (typeof args['slot'] === 'string') this.#h = args['slot'].trim();
            if (this.isConnected) this.#c();
            this.#U();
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
            this.#w();
          },
        },
      ],
    };
  }

  readonly #aE = (): void => {
    this.#w();
  };

  readonly #aF = (el: HTMLButtonElement | null): void => {
    this.#G = el;
  };

  readonly #onTabChange = (id: string): void => {
    const clean = normalizeQuotaTabId(id);
    if (!clean) return;
    const prev = this.#actTab || this.#tab || (this.#tabs[0]?.id ?? '');
    if (clean === prev && !this.#p && !this.#a?.open) return;
    this.#tab = clean;
    this.#rawTab = clean;
    this.#normKey = '';
    this.#i = null;
    this.#k = '';
    this.#p = false;
    if (clean !== prev) {
      this.#e = DEFAULT_SLOT_PLOT_DIM;
      this.#g = DEFAULT_SLOT_PLOT_SERIES;
      this.#h = '';
    }
    delete this.dataset['detailOpen'];
    this.#q(null, null);
    this.#ai();
    if (this.isConnected) this.#c();
    this.#l();
    this.bumpEpoch();
  };

  #aj(): void {
    const top = this.#G;
    const target = top && top.isConnected && !top.hidden && !top.disabled ? top : this.#refreshBtn;
    if (target && !target.hidden) target.focus({ preventScroll: true });
  }

  #aD(rawValue: string): void {
    const val = normalizeScopeFilter(rawValue);
    this.#i = null;
    this.#k = '';
    this.#q(null, null);
    this.#ai();
    if (this.scope !== val || this.#p) {
      this.scope = val;
      this.#p = false;
      this.#l();
    }
  }

  #as(inShell: boolean, busy: boolean, refreshing: boolean): void {
    if (!inShell || !this.isConnected) return;
    const off = this.offline;
    const tb =
      typeof this.#pm === 'object'
        ? this.#pm.buildTopbarProviderTabs(this.#tabs, this.#tab, this.#onTabChange, this.#b)
        : { sig: '', tabs: null };
    const sig = `${busy ? 1 : 0}:${refreshing ? 1 : 0}:${off ? 1 : 0}:${tb.sig}`;
    if (sig === this.#F) return;
    this.#F = sig;
    const label = off ? OFF_MSG : refreshing ? 'Refreshing quota…' : 'Refresh quota';
    this.dispatchEvent(new CustomEvent('imp-workbench-view-actions', {
      bubbles: true,
      detail: {
        view: 'quota',
        ...(this.#z ? { signal: this.#z } : {}),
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
            onActivate: this.#aE,
            onTriggerChange: this.#aF,
          },
        ],
        tabs: tb.tabs,
      },
    }));
  }

  #at(inShell: boolean, showSearch: boolean): void {
    this.#f!.hidden = !showSearch;
    if (this.#I) this.#I.hidden = inShell && !showSearch;
    if (this.#ab) {
      this.#ab.hidden = Boolean(this.#H?.hidden && this.#I?.hidden);
    }
  }

  #w(): void {
    if (this.refreshing || this.offline) return;
    if (this.#ww && typeof this.#pm === 'object' && this.#pm.resetFailedWidgetTab(this.#ww)) {
      if (this.isConnected) this.#c();
    }
    this.emit<QuotaRefreshDetail>('imp-quota-refresh', { source: 'view' });
  }

  #au(force: boolean): void {
    if (this.offline) return;
    this.emit<QuotaHistoryRequestDetail>('imp-quota-history-request', { window: this.window, force });
  }

  #ah(next: QuotaWindowId, emit: boolean): void {
    if (this.window === next && this.#b.windowId === next) return;
    this.window = next;
    if (this.#W) {
      this.#b = evaluateQuotaRisk(this.#W, {
        ...(this.#X !== undefined ? { nowMs: this.#X } : {}),
        window: next,
        previous: this.#b.hysteresis,
      });
    }
    if (this.isConnected) {
      this.#c();
      this.#a?.updateSnapshot(this.#b);
    }
    if (emit) {
      this.emit<QuotaWindowChangeDetail>('imp-quota-window-change', { window: next });
      this.#l();
    }
  }

  #q(bucket: ProjectedBucket | null, modelId: string | null): void {
    if (!bucket) {
      if (this.#M === '') return;
      this.#M = '';
      this.dispatchEvent(new CustomEvent('imp-workbench-detail', {
        bubbles: true,
        detail: { view: 'quota', segments: [] },
      }));
      return;
    }
    const cleanModel = (modelId ?? '').trim();
    const matchedModel = cleanModel
      ? bucket.models.find((c) => c.id === cleanModel || c.id.toLowerCase() === cleanModel.toLowerCase()) ??
        this.#b.models.find((c) => c.id === cleanModel || c.id.toLowerCase() === cleanModel.toLowerCase()) ??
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
    if (sig === this.#M) return;
    this.#M = sig;
    this.dispatchEvent(new CustomEvent('imp-workbench-detail', {
      bubbles: true,
      detail: { view: 'quota', keys, model: cleanModel, segments },
    }));
  }

  #U(): void {
    const cur = this.#p && this.#a?.open ? this.#a.currentBucket : null;
    this.#l({
      replace: true,
      ...(cur ? { focus: cur.bucketKey, model: this.#a?.focusedModelId ?? null } : {}),
    });
  }

  #l(opts?: { readonly replace?: boolean; readonly focus?: string; readonly model?: string | null; readonly tab?: string }): void {
    const activeTab =
      opts?.tab ||
      (this.#tabs.length > 0 && typeof this.#pm === 'object'
        ? this.#pm.resolveActiveQuotaTab(this.#tabs, this.#tab, this.#b)?.id ?? ''
        : '');
    const tabParam = activeTab || this.#tab || 'slots';
    const params: Record<string, string> = { view: 'quota', tab: tabParam };
    if (this.window !== DEFAULT_QUOTA_WINDOW) params['window'] = this.window;
    if (this.#e !== DEFAULT_SLOT_PLOT_DIM) params['metric'] = this.#e;
    if (this.#g !== DEFAULT_SLOT_PLOT_SERIES) params['series'] = this.#g;
    if (this.#h) params['slot'] = this.#h;
    if (this.#d.trim()) params['q'] = this.#d.trim();
    if (opts?.focus) params['focus'] = opts.focus;
    if (opts?.model) params['model'] = opts.model;
    const url = `?${new URLSearchParams(params).toString()}`;
    this.#p = Boolean(opts?.focus || opts?.model);
    this.emit<QuotaNavigateDetail>('imp-quota-navigate', {
      url,
      view: 'quota',
      params: frz(params),
      ...(opts?.focus ? { pool: opts.focus } : {}),
      ...(opts?.model ? { model: opts.model } : {}),
      ...(opts?.replace ? { replace: true } : {}),
    });
  }

  #av(icon: string, title: string, description: string, mode: FilterEmptyMode, btnLabel: string, kind: 'empty' | 'error' = 'empty'): void {
    this.#ap = mode;
    this.#n!.kind = kind;
    this.#n!.icon = icon;
    this.#n!.title = title;
    this.#n!.description = description;
    this.#ad!.textContent = btnLabel;
    const offRefresh = mode === 'refresh' && this.offline;
    this.#o!.disabled = offRefresh;
    this.#o!.title = offRefresh ? OFF_MSG : '';
    this.#o!.setAttribute('aria-label', offRefresh ? OFF_MSG : btnLabel);
    this.#o!.hidden = false;
    this.#n!.hidden = false;
  }

  #ai(): void {
    if (!this.#a?.open) return;
    this.#ae = true;
    try {
      this.#a.close();
    } finally {
      this.#ae = false;
    }
  }

  #aw(): void {
    if (!this.#n) return;
    this.#n.hidden = this.#o!.hidden = true;
    this.#ad!.textContent = '';
    this.#o!.removeAttribute('aria-label');
  }

  #ax(): void {
    if (this.#j) {
      this.#j.hidden = true;
      if (this.#j.childElementCount) this.#j.replaceChildren();
    }
    this.#B = null;
    this.#K = this.#v = this.#L = '';
  }

  #ay(): void {
    if (this.#pt) this.#pt.hidden = true;
    if (this.#ww && typeof this.#pm === 'object') this.#pm.unmountWidgetTab(this.#ww);
    if (this.#pw?.childElementCount) { this.#pw.hidden = true; this.#pw.replaceChildren(); }
    if (this.#m?.childElementCount) this.#m.replaceChildren();
    this.#tabs = [];
    this.#actTab = '';
    this.#slotOn = false;
    delete this.dataset['activeTab'];
    this.#N = null;
    this.#O = this.#P = this.#Q = '';
    this.#ax();
    this.#aw();
  }

  #T(): void {
    if (this.#r !== null) {
      clearTimeout(this.#r);
      this.#r = null;
    }
  }

  #az(): void {
    const now = performance.now();
    const rem = LOADING_DELAY_MS - (now - (this.#x ??= now));
    const show = rem <= 0;
    this.#J!.hidden = !show;
    this.toggleAttribute('data-loading-shown', show);
    if (show) this.#T();
    else if (this.#r === null) {
      this.#r = setTimeout(() => {
        this.#r = null;
        if (this.isConnected && this.#y && this.dataset['state'] === 'loading') this.#az();
      }, Math.max(1, Math.ceil(rem)));
    }
  }

  #ak(next: string): void {
    if (this.dataset['state'] !== next) this.dataset['state'] = next;
  }

  #aA(): void {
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
    if (this.#d) search.value = this.#d;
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
    inlineRetry.addEventListener('imp-action', () => this.#w());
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
    statePrimary.addEventListener('imp-action', () => this.#w());

    const stateSecondary = mkActionBtn('open-settings', 'outline');
    stateSecondary.textContent = 'Enable providers';
    stateSecondary.addEventListener('click', () => {
      this.emit<QuotaNavigateDetail>('imp-quota-navigate', {
        url: '?view=settings&section=models',
        view: 'settings',
        params: frz({ view: 'settings', section: 'models' }),
      });
    });
    stateCard.append(statePrimary, stateSecondary);

    // Main content: standalone provider tab bar + active provider tab page (native, shared-slot, or custom widget).
    const content = mk<HTMLDivElement>('div', 'content');
    const providerTabs = mk<ImpTabs>('imp-tabs', 'provider-tabs');
    providerTabs.variant = 'pill';
    providerTabs.setAttribute('aria-label', 'Quota providers');
    providerTabs.hidden = true;
    providerTabs.addEventListener('imp-change', (ev) => {
      this.#onTabChange((ev as CustomEvent<TabsChangeDetail>).detail.value);
    });
    const widgetPanelWrap = mk<HTMLDivElement>('div', 'widget-panel-wrap');
    widgetPanelWrap.hidden = true;
    const providerPanelWrap = mk<HTMLDivElement>('div', 'provider-panel-wrap');
    providerPanelWrap.hidden = true;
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
      if (this.#ap === 'refresh') this.#w();
      else this.clearFilters();
    });
    filterEmpty.append(filterEmptyBtn);

    content.append(providerTabs, widgetPanelWrap, providerPanelWrap, slotPanelWrap, historyWrap, filterEmpty);

    const drawer = doc.createElement('imp-models-quota-drawer') as ImpModelsQuotaDrawer;

    this.replaceChildren(bar, inlineErr, loadingEl, stateCard, content, drawer);
    this.#y = true;
    this.#ab = bar;
    this.#H = barLead;
    this.#I = barControls;
    this.#f = search;
    this.#refreshBtn = refresh;
    this.#ac = refLabel;
    this.#s = inlineErr;
    this.#am = inlineErrTxt;
    this.#A = inlineRetry;
    this.#J = loadingEl;
    this.#t = stateCard;
    this.#statePrimaryBtn = statePrimary;
    this.#an = statePrimaryLabel;
    this.#ao = stateSecondary;
    this.#u = content;
    this.#pt = providerTabs;
    this.#ww = widgetPanelWrap;
    this.#pw = providerPanelWrap;
    this.#m = slotPanelWrap;
    this.#j = historyWrap;
    this.#n = filterEmpty;
    this.#o = filterEmptyBtn;
    this.#ad = filterEmptyLabel;
    this.#a = drawer;
  }

  #aG(): SlotHistoryRefs {
    if (this.#B && this.#B.section.parentElement === this.#j) {
      return this.#B;
    }
    const doc = this.ownerDocument;
    const mk = <T extends HTMLElement>(tag: string, part: string): T => {
      const el = doc.createElement(tag) as T;
      el.setAttribute('data-part', part);
      return el;
    };
    const section = mk<HTMLElement>('section', 'slot-history');
    section.setAttribute('aria-label', 'Shared slot history');
    section.dataset['impStickySection'] = '1';

    const head = mk<HTMLDivElement>('div', 'slot-history-head');
    head.classList.add('imp-section-sticky-head');
    head.dataset['impStickyHead'] = '1';
    head.dataset['impStickyCollapsed'] = 'false';
    const dims = mk<ImpTabs>('imp-tabs', 'slot-history-dims');
    dims.variant = 'pill';
    dims.tabs = SLOT_DIM_TABS;
    dims.value = this.#e;
    dims.setAttribute('aria-label', 'History metric');
    dims.addEventListener('imp-change', (ev) => {
      const next = normalizeSlotPlotDim((ev as CustomEvent<TabsChangeDetail>).detail.value);
      if (next === this.#e) return;
      this.#e = next;
      this.#c();
      this.#U();
      this.bumpEpoch();
    });

    const controls = mk<HTMLDivElement>('div', 'slot-history-controls');
    const mode = mk<ImpSelect>('imp-select', 'slot-history-mode');
    mode.size = 'sm';
    mode.setAttribute('aria-label', 'History series');
    mode.addEventListener('imp-change', (ev) => {
      const next = normalizeSlotPlotSeries((ev as CustomEvent<{ value: string }>).detail.value);
      if (next === this.#g) return;
      this.#g = next;
      this.#c();
      this.#U();
      this.bumpEpoch();
    });

    const slot = mk<ImpSelect>('imp-select', 'slot-history-slot');
    slot.size = 'sm';
    slot.setAttribute('aria-label', 'History slot');
    slot.addEventListener('imp-change', (ev) => {
      const next = String((ev as CustomEvent<{ value: string }>).detail.value ?? '').trim();
      if (next === this.#h) return;
      this.#h = next;
      this.#c();
      this.#U();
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
    retry.addEventListener('imp-action', () => this.#au(true));
    state.append(stateText, retry);

    body.append(plot, state);
    const note = mk<HTMLParagraphElement>('p', 'slot-history-note');
    note.hidden = true;

    section.append(head, body, note);
    this.#j!.replaceChildren(section);
    this.#K = this.#v = this.#L = '';
    const refs: SlotHistoryRefs = { section, dims, mode, slot, plot, state, stateText, retry, note };
    this.#B = refs;
    return refs;
  }

  #aH(snap: QuotaSnapshot, slotBuckets: readonly ProjectedBucket[]): void {
    const sorted = sortSharedSlotBuckets(slotBuckets);
    const refs = this.#aG();
    this.#j!.hidden = false;

    const selected = this.#h
      ? sorted.find((b) => b.bucketKey === this.#h || b.bucketId === this.#h) ?? null
      : null;
    const activeSlotVal = selected ? selected.bucketKey : '';
    const target = selected ? [selected] : sorted;
    const single = target.length === 1;
    const win = this.window;

    const probe = buildQuotaPlotSpec(snap, target, {
      metric: this.#g,
      dim: this.#e,
      window: win,
      strictPct: true,
      ...(selected ? { focusBucketKey: selected.bucketKey } : {}),
    });
    const hasRemaining = Boolean(probe?.availableMetrics.includes('remaining'));
    const hasAnySlotDim = (probe?.availableDims?.length ?? 0) > 0;
    let spec = buildQuotaPlotSpec(snap, target, {
      metric: this.#g,
      dim: this.#e,
      window: win,
      strictDim: true,
      strictMetric: true,
      strictPct: true,
      ...(selected ? { focusBucketKey: selected.bucketKey } : {}),
    });
    if (!spec && !hasAnySlotDim && hasRemaining && this.#g === 'guardrail') {
      spec = buildQuotaPlotSpec(snap, target, {
        metric: 'remaining',
        window: win,
        strictMetric: true,
      });
    }

    const isCap = this.#e === 'capacity_slots';
    const modeOpts: SelectOption[] = [
      { value: 'guardrail', label: isCap ? '% of total' : '% of thr' },
      { value: 'mine', label: isCap ? 'Ours' : single ? 'Mine vs thr' : 'Mine' },
      { value: 'pool', label: isCap ? 'Ours / used / total' : single ? 'Pool vs thr' : 'Pool' },
      ...(hasRemaining || this.#g === 'remaining' ? [{ value: 'remaining', label: 'Remaining %' }] : []),
    ];
    const modeSig = modeOpts.map((o) => `${o.value}:${o.label}`).join('|');
    if (modeSig !== this.#K) {
      this.#K = modeSig;
      refs.mode.options = modeOpts;
    }
    const activeMode: SlotPlotSeriesMode = spec?.metric === 'remaining' ? 'remaining' : this.#g;
    if (refs.mode.value !== activeMode) refs.mode.value = activeMode;

    const showSlotSel = sorted.length > 1;
    refs.slot.hidden = !showSlotSel;
    if (showSlotSel) {
      const slotOpts: SelectOption[] = [
        { value: '', label: 'All slots' },
        ...sorted.map((b) => ({ value: b.bucketKey, label: b.displayName })),
      ];
      const slotSig = slotOpts.map((o) => `${o.value}:${o.label}`).join('|');
      if (slotSig !== this.#v) {
        this.#v = slotSig;
        refs.slot.options = slotOpts;
      }
      if (refs.slot.value !== activeSlotVal) refs.slot.value = activeSlotVal;
    } else if (this.#v) {
      this.#v = '';
      refs.slot.options = [];
    }

    const hasCap =
      isCap ||
      Boolean(probe?.availableDims?.includes('capacity_slots')) ||
      sorted.some((b) => b.slotDetail?.capacitySlotsTotal != null);
    const nextTabs = hasCap ? SLOT_DIM_TABS_CAP : SLOT_DIM_TABS;
    if (refs.dims.tabs.length !== nextTabs.length) refs.dims.tabs = nextTabs;
    refs.dims.hidden = activeMode === 'remaining';
    if (refs.dims.value !== this.#e) refs.dims.value = this.#e;

    const off = this.offline;
    const hLoad = this.historyLoading;
    const hErr = this.historyError.trim();
    const completeness = off ? 'stale-offline' : 'complete';
    const nextSig = `${plotSpecSignature(spec)}\x02${completeness}\x02${spec ? '' : `${hLoad ? 1 : 0}:${off ? 1 : 0}:${hErr}:${this.#e}:${win}:${activeMode}`}`;
    if (nextSig === this.#L) return;
    this.#L = nextSig;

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
      const noteText = [
        singlePt ? '1 sample recorded in this window — line appears once 2+ samples arrive.' : '',
        spec.note ?? '',
      ]
        .filter(Boolean)
        .join(' · ');
      refs.note.textContent = noteText;
      refs.note.hidden = !noteText;
      return;
    }

    refs.section.removeAttribute('data-single-point');
    refs.note.textContent = '';
    refs.note.hidden = true;
    refs.plot.hidden = true;
    refs.state.hidden = false;
    const winLabel = win === '5m' ? '1h' : win;
    const dimLabel = SLOT_PLOT_DIM_META[this.#e].shortLabel;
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

  #ar(emitTopbar = true): void {
    if (!this.#y) return;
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
    if (this.#ac) {
      this.#ac.textContent = refreshing ? 'Refreshing…' : 'Refresh';
    }
    if (this.#A) {
      this.#A.loading = refreshing;
      this.#A.disabled = off;
      this.#A.title = off ? OFF_MSG : '';
    }
    this.#statePrimaryBtn!.loading = refreshing;
    this.#statePrimaryBtn!.disabled = off;
    this.#statePrimaryBtn!.title = off ? OFF_MSG : '';
    if (this.#a) {
      this.#a.refreshing = refreshing;
      this.#a.offline = off;
    }
    if (emitTopbar && this.#E) {
      this.#as(this.dataset['inShell'] === 'true', busy, refreshing);
    }
  }

  #aI(snap: QuotaSnapshot, inShell: boolean): void {
    const q = this.#d.trim();
    const totalSlots = snap.scopes.sharedSlot;
    const pWrap = this.#pw!;
    const wWrap = this.#ww!;
    const pt = this.#pt!;
    const hasRegTabs = this.#hasRegTabs();
    const wantP = hasRegTabs || snap.visibleBuckets.some((b) => b.meta.providerQuota || b.meta.quotaTab);
    if (wantP && !this.#pm) {
      this.#pm = 1;
      void import('./quota_providers.js').then((m) => (this.#pm = m), () => (this.#pm = 2)).then(() => {
        this.#Y.value += 1;
        this.#c();
      });
    }

    const pm = typeof this.#pm === 'object' ? this.#pm : null;
    const hideSlots = (): void => {
      this.#N = null;
      this.#O = this.#P = this.#Q = '';
      this.#m!.hidden = true;
      this.#m!.replaceChildren();
      this.#ax();
      this.toggleAttribute('data-compact-slots', false);
    };

    let tabBucketSet: Set<string> | null = null;
    let provShown = false;
    let provTotal = 0;
    const prevSlotOn = this.#slotOn;
    const setSlotOn = (on: boolean): void => {
      this.#slotOn = on;
      if (on && !prevSlotOn && !this.loading && totalSlots > 0) this.#au(false);
    };
    const maybeNormTab = (resolvedId: string): void => {
      const raw = this.#rawTab;
      if (!raw || !resolvedId || this.loading || !this.#D || raw === resolvedId) return;
      if (isLegacyQuotaTab(raw) && resolvedId === 'slots' && !wantP) {
        this.#tab = 'slots';
        this.#rawTab = 'slots';
        return;
      }
      const key = `${raw}\0${resolvedId}`;
      if (this.#normKey === key) return;
      this.#normKey = key;
      this.#tab = resolvedId;
      this.#rawTab = resolvedId;
      const sig = this.#z;
      queueMicrotask(() => {
        if (!this.isConnected || sig?.aborted || this.#rawTab !== resolvedId) return;
        const cur = this.#p && this.#a?.open ? this.#a.currentBucket : null;
        const [kp, km] = this.#p && this.#k ? this.#k.split('\0') : ['', ''];
        this.#l({
          replace: true,
          tab: resolvedId,
          ...(cur
            ? { focus: cur.bucketKey, model: this.#a?.focusedModelId ?? null }
            : { ...(kp ? { focus: kp } : {}), ...(km ? { model: km } : {}) }),
        });
      });
    };

    if (wantP && pm) {
      const res = pm.syncQuotaViewTabs({
        view: this,
        snap,
        registry: this.#reg,
        host: this.#host,
        requestedTab: this.#tab,
        query: this.#d,
        window: this.window,
        readOnly: this.readOnly,
        inShell,
        tabBar: pt,
        pWrap,
        wWrap,
        onWidgetStateChange: () => { if (this.isConnected) this.#c(); },
      });
      this.#tabs = res.tabs;
      this.#actTab = res.activeTab?.id ?? '';
      if (res.activeTab) maybeNormTab(res.activeTab.id);
      if (res.mode !== 'shared-slot') {
        setSlotOn(false);
        hideSlots();
        this.#at(inShell, res.showSearch);
        if (res.empty) this.#av(res.empty.icon, res.empty.title, res.empty.desc, res.empty.action, res.empty.btn, res.empty.kind);
        else this.#aw();
        return;
      }
      if (res.slotKeys) tabBucketSet = new Set(res.slotKeys);
      provShown = res.providerShown;
      provTotal = res.providerTotal;
    } else {
      this.#tabs = [];
      this.#actTab = '';
      pt.hidden = true;
      if (!pWrap.hidden || pWrap.childElementCount) { pWrap.hidden = true; pWrap.replaceChildren(); }
      if (pm) pm.unmountWidgetTab(wWrap);
      else if (!wWrap.hidden || wWrap.childElementCount) { wWrap.hidden = true; wWrap.replaceChildren(); }
      delete this.dataset['activeTab'];
      if (wantP && this.#pm === 1) {
        // Hold deep-linked tab and avoid flashing another panel or fetching slot history while
        // lazy quota_providers.js is still loading.
        setSlotOn(false);
        hideSlots();
        this.#at(inShell, false);
        this.#aw();
        return;
      }
      if (!wantP && this.#rawTab && this.#rawTab !== 'slots') {
        maybeNormTab('slots');
      }
    }

    const filtered = filterQuotaBuckets(snap, {
      scope: 'shared-slot',
      includeHidden: false,
      ...(q ? { query: q } : {}),
    });
    const slotBuckets = tabBucketSet
      ? filtered.filter((f) => tabBucketSet.has(f.bucket.bucketKey)).map((f) => f.bucket)
      : filtered.map((f) => f.bucket);
    const tabTotalSlots = tabBucketSet ? tabBucketSet.size : totalSlots;
    const hasSlots = slotBuckets.length > 0;
    const showSearch = this.#d.length > 0 && (tabTotalSlots > 0 || provTotal > 0);
    setSlotOn(tabTotalSlots > 0);
    this.toggleAttribute('data-compact-slots', hasSlots);
    this.#at(inShell, showSearch);

    if (!hasSlots) {
      hideSlots();
      if (provShown) {
        this.#aw();
        return;
      }
      if ((tabTotalSlots > 0 || provTotal > 0) && q) {
        this.#av('search', provTotal > 0 ? 'No matching quota' : 'No matching slots', provTotal > 0 ? 'No quota buckets or shared-slot pools match the current filter.' : 'No shared-slot pools match the current filter.', 'clear', 'Clear filters');
      } else {
        const desc = snap.models.length > 0
          ? 'No shared-slot pools are configured for this workspace.'
          : 'No shared-slot pools have been reported yet.';
        this.#av('gauge', 'No shared slots', desc, 'refresh', 'Refresh');
      }
      return;
    }

    this.#aw();
    this.#m!.hidden = false;
    const wrap = this.#m!;
    const qKey = `${this.#actTab}\0${q}`;
    if (
      this.#N !== snap ||
      this.#O !== this.window ||
      this.#P !== qKey ||
      wrap.childElementCount === 0
    ) {
      const { sig: slotSig, ages } = slotGuardrailsSignature(snap, slotBuckets, this.window);
      this.#N = snap;
      this.#O = this.window;
      this.#P = qKey;
      if (slotSig === this.#Q && wrap.childElementCount > 0) {
        patchSlotGuardrailsAges(wrap, ages);
      } else {
        this.#Q = slotSig;
        const doc = this.ownerDocument;
        const nextPanel = renderSlotGuardrailsPanel(doc, {
          snapshot: snap,
          buckets: slotBuckets,
          window: this.window,
          onChangeWindow: (w) => this.#ah(w, true),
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

    this.#aH(snap, slotBuckets);
  }

  #hasRegTabs(): boolean {
    if (typeof this.#pm === 'object') return this.#pm.hasRegisteredQuotaTabs(this.#reg, this.#host);
    if (!this.#reg) return false;
    const dp = this.#host?.disabledPlugins;
    const isDis = (k: string): boolean => {
      if (!dp) return false;
      const p = k.slice(0, k.indexOf('.'));
      if (dp instanceof Set) return dp.has(p);
      const arr = 'peek' in dp ? dp.peek() : Array.isArray(dp) ? dp : null;
      return Array.isArray(arr) && arr.includes(p);
    };
    return this.#reg.list().some((r) => {
      const s = r.slot || r.manifest.slot || '';
      return (s === 'models.quota.tab' || s.startsWith('models.quota.tab:')) && !isDis(r.manifest.kind);
    });
  }

  #aJ(): void {
    const q = this.#d.trim();
    const active = this.#d.length > 0;
    if (this.#Z.peek() !== q) this.#Z.value = q;
    if (this.#aa.peek() !== active) this.#aa.value = active;
    this.#Y.value = this.#Y.peek() + 1;
  }

  #aC(): readonly PageSearchItem[] {
    const out: PageSearchItem[] =
      typeof this.#pm === 'object' ? this.#pm.search(this.#b, this.#pw, (tid) => this.#onTabChange(tid), this.#tabs) : [];
    for (const f of filterQuotaBuckets(this.#b, { scope: 'shared-slot', includeHidden: false })) {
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

  #ag(): boolean {
    return !this.isConnected || Boolean(this.hidden) || Boolean(this.closest('[hidden]'));
  }

  #aq(): void {
    this.#R?.disconnect();
    this.#R = null;
    this.#S?.disconnect();
    this.#S = null;
  }

  #aK(): void {
    if (!this.isConnected || this.#R || this.#S) return;
    const flush = (): void => {
      if (!this.#C || this.#ag()) return;
      this.#c();
      if (this.#b.scopes.sharedSlot > 0 && this.#slotOn) this.#au(false);
    };
    if (typeof MutationObserver === 'function') {
      const obs = new MutationObserver(flush);
      for (let n: Element | null = this; n; n = n.parentElement) {
        obs.observe(n, { attributes: true, attributeFilter: ['hidden'] });
      }
      this.#R = obs;
    }
    if (typeof ResizeObserver === 'function') {
      const ro = new ResizeObserver((entries) => {
        const cr = entries[0]?.contentRect;
        if (cr && cr.width === 0 && cr.height === 0) return;
        flush();
      });
      ro.observe(this);
      this.#S = ro;
    }
  }

  #c(): void {
    if (!this.#y || !this.isConnected) return;
    if (this.#ag()) {
      if (this.#b.buckets.length === 0 && this.#b.models.length === 0 && !this.#hasRegTabs()) {
        this.#ay();
      }
      this.#C = true;
      this.#aK();
      return;
    }
    if (this.#C) {
      this.#C = false;
      this.#aq();
    }
    if (this.#af) {
      this.#af = false;
      this.#a?.updateSnapshot(this.#b);
      if (this.#a?.open && this.#a.currentBucket) {
        this.#q(this.#a.currentBucket, this.#a.focusedModelId);
      }
    }
    const snap = this.#b;
    const busy = this.refreshing || this.loading;
    this.#ar(false);

    const inShell = Boolean(this.closest('[data-widget="workbench.shell"]'));
    this.dataset['inShell'] = inShell ? 'true' : 'false';
    this.#refreshBtn!.hidden = inShell;
    if (this.#H) this.#H.hidden = inShell;

    this.dataset['scope'] = 'shared-slot';
    this.#aJ();

    const hasRegTabs = this.#hasRegTabs();
    const hasAnyData = snap.buckets.length > 0 || snap.models.length > 0 || hasRegTabs;
    const hasActiveData = snap.buckets.length > 0 || hasRegTabs;
    const isInitialLoading = this.loading && (!this.#D || !hasActiveData);
    const errMsg = this.error.trim();

    this.#E = true;

    // State 1: Initial loading (quiet for LOADING_DELAY_MS, then delayed skeleton).
    if (isInitialLoading || !hasAnyData) {
      this.#at(inShell, false);
      if (!hasAnyData) this.#ay();
      else this.#slotOn = false;
      this.#as(inShell, busy, this.refreshing);
      this.#u!.hidden = this.#s!.hidden = true;
      if (isInitialLoading) {
        delete this.#u!.dataset['reveal'];
        this.#ak('loading');
        this.toggleAttribute('data-compact-slots', true);
        this.#az();
        this.#t!.hidden = true;
        return;
      }
      // States 2 & 3: Blocking offline/error card, or calm empty state with zero pools/models.
      this.#T();
      this.removeAttribute('data-loading-shown');
      this.#J!.hidden = true;
      this.#x = null;
      this.removeAttribute('data-compact-slots');
      const isOff = this.offline;
      const isErr = Boolean(errMsg || (isOff && !this.#D));
      const kind = isErr ? (isOff ? 'offline' : 'error') : 'empty';
      this.#ak(kind);
      const card = this.#t!;
      card.hidden = false;
      card.kind = kind;
      card.icon = isErr ? (isOff ? 'wifi-off' : '') : 'gauge';
      card.title = isErr
        ? (isOff ? 'Quota not available offline' : 'Unable to load quota telemetry')
        : 'No model providers configured';
      card.description = isErr
        ? (isOff ? (errMsg || 'Quota telemetry has not been cached on this device yet. Reconnect to load it.') : errMsg)
        : 'Enable a built-in provider package in Settings, or refresh to check current shared slots.';
      this.#an!.textContent = isErr ? 'Retry' : 'Refresh';
      const pb = this.#statePrimaryBtn!;
      pb.variant = isErr ? 'primary' : 'outline';
      pb.disabled = isOff;
      pb.title = isOff ? OFF_MSG : '';
      pb.setAttribute('aria-label', isOff ? OFF_MSG : (isErr ? 'Retry loading quota' : 'Refresh quota'));
      this.#ao!.variant = isErr ? 'outline' : 'primary';
      this.#ao!.hidden = isErr;
      return;
    }
    this.#T();
    this.removeAttribute('data-loading-shown');
    this.#J!.hidden = true;

    // Non-blocking inline error if refresh failed over existing data.
    const activeEl = this.ownerDocument.activeElement;
    if (!this.#t!.hidden && activeEl && this.#t!.contains(activeEl)) {
      this.#aj();
    }
    this.#t!.hidden = true;
    this.#u!.hidden = false;
    if (!this.#al) {
      this.#al = true;
      if (
        this.#x !== null &&
        performance.now() - this.#x >= LOADING_DELAY_MS &&
        tierDurationMs('normal', this.#u!) > 0
      ) {
        const el = this.#u!;
        const sig = this.connectSignal;
        const clear = (): void => { delete el.dataset['reveal']; };
        el.dataset['reveal'] = 'ready';
        el.addEventListener('transitionend', clear, sig ? { once: true, signal: sig } : { once: true });
        el.addEventListener('transitioncancel', clear, sig ? { once: true, signal: sig } : { once: true });
      }
    }
    this.#x = null;
    if (errMsg) {
      this.#s!.hidden = false;
      this.#am!.textContent = errMsg;
    } else {
      if (!this.#s!.hidden && activeEl && this.#s!.contains(activeEl)) {
        this.#aj();
      }
      this.#s!.hidden = true;
    }

    const allUnmetered = snap.visibleBuckets.length > 0 && snap.visibleBuckets.every((b) => b.isUnmetered);
    this.#ak(allUnmetered ? 'unmetered' : snap.kpi.stalePools > 0 ? 'stale' : 'ready');

    this.#aI(snap, inShell);
    this.#as(inShell, busy, this.refreshing);
    this.#st?.measure();
  }
}

export function defineModelsQuotaView(): typeof ImpModelsQuotaView {
  return defineComponent(IMP_MODELS_QUOTA_VIEW_TAG, ImpModelsQuotaView);
}

defineModelsQuotaView();


_bindModelsDomHooks({
  toast,
  createWorkingToasts,
  definePill: defineModelsQuotaPill,
  defineView: defineModelsQuotaView,
});
