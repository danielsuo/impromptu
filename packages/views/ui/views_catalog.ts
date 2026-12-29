// packages/views/ui/views_catalog.ts — Primary `views.catalog` widget (`/?view=views`):
// View Class gallery, filters, lifecycle actions, offline IDB banner, and keep-alive Dashboard tab.

import type { BadgeTone, ImpBadge } from '@imp/components/badge';
import type { ImpButton } from '@imp/components/button';
import { type FilterBoxQueryDetail, type FilterBoxToggleDetail, type ImpFilterBox, defineFilterBox } from '@imp/components/filter_box';
import { type PageSearchTag, isPlainEscape, isValidSourceView, registerPageSearch } from '@imp/components/omnibox_search';
import { type ImpSection, attachStickySections, defineSection } from '@imp/components/section';
import type { ImpTabs } from '@imp/components/tabs';
import { attachDrivable } from '@imp/core/drivable';
import { announce, isEditableElement } from '@imp/core/focus';
import { formatCount } from '@imp/core/format';
import { attachDrag, attachLongPress } from '@imp/core/gesture';
import { hapticTick } from '@imp/core/motion';
import {
  createPrefetchScheduler,
  type PrefetchClient,
  type PrefetchIntentSource,
  type PrefetchLoader,
  type PrefetchScheduler,
} from '@imp/core/prefetch';
import { effect, signal, untrack } from '@imp/core/reactive';
import type { WidgetContext } from '@imp/core/widgets';
import { getDefaultImpClient } from '@imp/core/host/client';
import { acquireViewsHub, createViewsApi, isOfflineNow, scheduleViewsCatalogWarm, viewsClassDetailUrl } from './views_api.js';

export { scheduleViewsCatalogWarm as warm };

/** Lazily binds the `views` page's declared `aux_views` summary to the shared `ViewsHub`. */
export function aux(host: ViewsWidgetHost | undefined, ctx: ViewsAuxRenderContext): void {
  if (ctx.signal.aborted) return;
  if (!host?.document || !host.state) {
    ctx.update({ state: 'empty', title: 'Views', emptyText: 'Views catalog unavailable.', actionLabel: 'Open Views' });
    return;
  }
  const hub = acquireViewsHub(host.document, host.state, host, ctx.signal);
  effect(() => {
    const snap = buildViewsAuxSnapshot(hub.snapshot.value);
    untrack(() => ctx.update(snap));
  }, { signal: ctx.signal });
}
import type { DashboardPanelHandle } from './views_dashboard.js';
import {
  attachViewSpaceBadge,
  createViewsActionRunner,
  el,
  ensureViewsComponents,
  mkBadge,
  mkButton,
  mkIcon,
  mkStateCard,
  promoteViewToNav,
  queueViewsOp,
  renderViewsDegradedBar,
  safeIconName,
  scopedViewKey,
  setAttr,
  setBoolAttr,
  setBtnLabel,
  setText,
  syncChildren,
  syncCommitBadge,
} from './views_dom.js';
import {
  CATALOG_SECTIONS_KEY,
  type CatalogSectionId,
  type CatalogSectionsState,
  DEFAULT_WORKBENCH_ID,
  ERR_OFFLINE_ONE_WAY,
  type ViewNavTarget,
  type ViewOriginFilter,
  type ViewStatusFilter,
  type ViewsFilterState,
  applyViewsFilterShortcut,
  buildOpenPageIntent,
  buildViewsAuxSnapshot,
  buildViewsFilterShortcuts,
  classRowSig,
  describeNavBadge,
  describeOriginBadge,
  filterClasses,
  formatErrorMessage,
  formatViewsFilterQuery,
  groupCatalogByPin,
  isAbortError,
  isClassDeletable,
  isClassTainted,
  isLiveInstance,
  isPageBackedClass,
  isProjectedPageInstance,
  isValidPageSlug,
  pageDefaultsStorageKey,
  parseViewsFilterQuery,
  readCatalogSections,
  resolveViewNavTarget,
  resolveViewsFilterParams,
} from './views_model.js';
import type {
  JsonObject,
  NavDropSession,
  ViewClassRecord,
  ViewInstanceRecord,
  ViewsAuxRenderContext,
  ViewsCatalogTab,
  ViewsNavPinResult,
  ViewsWidgetHost,
} from './views_types.js';

const VIEWS_SEARCH_TAGS: readonly PageSearchTag[] = Object.freeze([
  { tag: 'origin:user', description: 'User-created views', alwaysShow: true },
  { tag: 'origin:builtin', description: 'Built-in views', alwaysShow: true },
  { tag: 'origin:plugin', description: 'Plugin views', alwaysShow: true },
  { tag: 'origin:workspace_repo', description: 'Repo views (Ring 3b)', alwaysShow: true },
  { tag: 'status:deprecated', description: 'Deprecated views', alwaysShow: true },
  { tag: 'status:trashed', description: 'Trashed views', alwaysShow: true },
  { tag: 'status:all', description: 'All non-deleted states', alwaysShow: true },
]);

let filterSeq = 0;

interface SectionEntry {
  readonly id: CatalogSectionId;
  readonly label: string;
  readonly sec: ImpSection;
  readonly list: HTMLDivElement;
}

interface RowEntry {
  readonly el: HTMLElement;
  readonly mainBtn: HTMLButtonElement;
  readonly iconWrap: HTMLSpanElement;
  readonly titleEl: HTMLSpanElement;
  readonly metaEl: HTMLSpanElement;
  readonly statusEl: ImpBadge;
  readonly pinBtn: ImpButton;
  readonly openBtn: ImpButton;
  readonly delBtn: ImpButton;
  readonly restoreBtn: ImpButton;
  rec: ViewClassRecord;
  navPageId: string;
  navPinned: boolean;
  navPromo: ViewInstanceRecord | null;
  navTarget: ViewNavTarget | null;
  sig: string;
}

let dialogsMod: typeof import('./views_dialogs.js') | null = null;
let dialogsModP: Promise<typeof import('./views_dialogs.js')> | null = null;
let dashModP: Promise<typeof import('./views_dashboard.js')> | null = null;
let hostModP: Promise<typeof import('./views_host.js')> | null = null;

const loadDialogs = (): Promise<typeof import('./views_dialogs.js')> =>
  (dialogsModP ??= import('./views_dialogs.js').then((m) => (dialogsMod = m), (err: unknown) => { dialogsModP = null; throw err; }));
const loadDashboard = (): Promise<typeof import('./views_dashboard.js')> =>
  (dashModP ??= import('./views_dashboard.js').catch((err: unknown) => { dashModP = null; throw err; }));
const loadHost = (): Promise<typeof import('./views_host.js')> =>
  (hostModP ??= import('./views_host.js').catch((err: unknown) => { hostModP = null; throw err; }));

const MOBILE_VIEWS_BP_PX = 768;
const DRAG_OS_EDGE_PX = 20;
const DRAG_LONG_PRESS_MS = 420;
const DRAG_FINE_SLOP_PX = 6;
const TOUCH_CTX_SUPPRESS_MS = 800;
const OFFLINE_TITLE = 'Unavailable offline';
const inDragOsEdge = (x: number, vw: number): boolean =>
  Number.isFinite(x) && Number.isFinite(vw) && vw > DRAG_OS_EDGE_PX * 2 && (x <= DRAG_OS_EDGE_PX || x >= vw - DRAG_OS_EDGE_PX);
const provTitle = (raw: string, fb: string): string =>
  raw.replace(/\s+/g, ' ').trim().slice(0, 48).trim() || fb;
const isViewsViewParam = (p: JsonObject): boolean =>
  typeof p['view'] !== 'string' || p['view'] === '' || p['view'] === 'views';

export interface ViewsTopbarSyncOptions {
  readonly wrap: HTMLElement;
  readonly actionsEl: HTMLElement;
  readonly newBtn: HTMLElement;
  readonly refreshBtn: HTMLElement;
  readonly signal: AbortSignal;
  readonly onCreate: (trigger?: HTMLElement) => void;
  readonly onRefresh: () => void;
  readonly onPrefetchCreate?: () => void;
}

/** Syncs `views.catalog`'s `new-class` and `refresh-views` actions into `workbench.shell`. */
export function createViewsTopbarSync(opts: ViewsTopbarSyncOptions): {
  readonly sync: (state: {
    readonly inViews: boolean;
    readonly hideTrigger: boolean;
    readonly offline: boolean;
    readonly loading: boolean;
  }) => boolean;
} {
  const { wrap, actionsEl, newBtn, refreshBtn, signal: sig } = opts;
  let lastSig = '';
  const dispatch = (sigKey: string, detail: Record<string, unknown>): void => {
    if (sig.aborted || sigKey === lastSig) return;
    lastSig = sigKey;
    wrap.dispatchEvent(new CustomEvent('imp-workbench-view-actions', { bubbles: true, detail }));
  };
  return {
    sync({ inViews, hideTrigger, offline, loading }): boolean {
      const inShell = Boolean(wrap.closest('[data-widget="workbench.shell"]'));
      wrap.dataset['inShell'] = inShell ? 'true' : 'false';
      const newLabel = offline ? `New view (${OFFLINE_TITLE})` : 'New view';
      const newTitle = offline ? OFFLINE_TITLE : 'New view';
      const refBase = loading ? 'Refreshing views\u2026' : 'Refresh views';
      const refLabel = offline ? `Refresh views (${OFFLINE_TITLE})` : refBase;
      const refTitle = offline ? OFFLINE_TITLE : refBase;
      actionsEl.hidden = inShell;
      newBtn.hidden = inShell;
      refreshBtn.hidden = inShell;
      setBoolAttr(newBtn, 'disabled', offline);
      setBoolAttr(refreshBtn, 'disabled', offline);
      setBoolAttr(refreshBtn, 'loading', loading);
      setAttr(newBtn, 'aria-label', newLabel);
      setAttr(newBtn, 'title', newTitle);
      setAttr(refreshBtn, 'aria-label', refLabel);
      setAttr(refreshBtn, 'title', refTitle);
      if (inShell) {
        delete newBtn.dataset['action'];
        delete refreshBtn.dataset['action'];
      } else {
        newBtn.dataset['action'] = 'new-class';
        refreshBtn.dataset['action'] = 'refresh-views';
        lastSig = '';
        return false;
      }
      if (!inViews || hideTrigger) {
        dispatch('C', { view: 'views', signal: sig, actions: [], tabs: null });
        return true;
      }
      dispatch(`V:${+offline}:${+loading}`, {
        view: 'views',
        signal: sig,
        actions: [
          {
            id: 'new-class',
            role: 'create',
            icon: 'plus',
            action: 'new-class',
            ariaLabel: newLabel,
            title: newTitle,
            disabled: offline,
            hasPopup: 'dialog',
            onActivate: opts.onCreate,
            ...(opts.onPrefetchCreate ? { onPointerDown: opts.onPrefetchCreate } : {}),
          },
          {
            id: 'refresh',
            role: 'refresh',
            icon: 'refresh-cw',
            action: 'refresh-views',
            ariaLabel: refLabel,
            title: refTitle,
            disabled: offline,
            loading,
            onActivate: opts.onRefresh,
          },
        ],
        tabs: null,
      });
      return true;
    },
  };
}

const parseTab = (v: unknown): ViewsCatalogTab => (v === 'dashboard' ? 'dashboard' : 'catalog');
const filterSig = (o: ViewOriginFilter, s: ViewStatusFilter, t: string): string => `${o}\0${s}\0${t}`;

export function mountViewsCatalog(root: HTMLElement, ctx: WidgetContext, host?: ViewsWidgetHost): void {
  ensureViewsComponents();
  defineFilterBox();
  defineSection();
  const doc = root.ownerDocument;
  const hub = acquireViewsHub(doc, ctx.state, host, ctx.signal);
  const runner = createViewsActionRunner(doc, ctx.signal, {
    isOffline: hub.isOffline,
    onConflict: () => { void hub.refresh({ force: true }); },
  });
  const navigate = (next: Record<string, unknown>, replace = false): void => {
    if (host?.navigate) host.navigate(next, { replace });
    else void ctx.dispatch('workbench.navigate', replace ? { ...next, replace: true } : next);
  };

  const p0 = ctx.params.peek();
  const f0 = resolveViewsFilterParams(p0);
  let tab: ViewsCatalogTab = parseTab(p0['tab']);
  let origin: ViewOriginFilter = f0.origin;
  let status: ViewStatusFilter = f0.status;
  let filterText = f0.text;
  let query = f0.query;
  const hasFilter = (): boolean => Boolean(filterText || origin !== 'all' || status !== 'active');
  let lastParamSig = filterSig(origin, status, filterText);
  let lastSearchSig = '';
  let lastSearchClasses: readonly ViewClassRecord[] | null = null;
  let shortcutsOpen = false;
  const searchVersion = signal(0);
  const searchActive = signal(hasFilter());
  let selectedId = typeof p0['view_id'] === 'string' ? p0['view_id'].trim() : '';
  let workbenchId = typeof p0['workbench'] === 'string' && p0['workbench'].trim() ? p0['workbench'].trim() : DEFAULT_WORKBENCH_ID;
  const win = doc.defaultView;
  let inViews = isViewsViewParam(p0);
  let isMobile = Boolean(win && win.innerWidth < MOBILE_VIEWS_BP_PX);

  const page = el(doc, 'section', 'vw-root vw-catalog');
  page.dataset['widget'] = 'views.catalog';
  page.setAttribute('aria-label', 'Views');

  const header = el(doc, 'header', 'vw-header');
  const tabs = doc.createElement('imp-tabs') as ImpTabs;
  tabs.className = 'vw-tabs';
  tabs.setAttribute('variant', 'line');
  tabs.dataset['part'] = 'catalog-tabs';
  tabs.addEventListener('imp-change', (ev) => {
    const val = (ev as CustomEvent<{ value?: string }>).detail?.value;
    if (val !== 'catalog' && val !== 'dashboard') return;
    tab = val;
    navigate({ view: 'views', tab: val }, true);
    render();
  }, { signal: ctx.signal });

  const sharedPf = host?.prefetch ?? ((globalThis as Record<symbol, unknown>)[Symbol.for('imp.prefetch.v1')] as PrefetchScheduler | undefined);
  const pfClient = typeof (host?.client as { fetch?: unknown } | undefined)?.fetch === 'function'
    ? (host!.client as unknown as PrefetchClient)
    : undefined;
  const pf = sharedPf ?? createPrefetchScheduler({ client: pfClient, scope: { storeId: hub.getStoreId() } });
  const hasPfFetch = Boolean(sharedPf || pfClient);
  const pfKeys = new Set<string>();
  let pfPromoted = '';
  const pfIntent = (key: string, loader: PrefetchLoader, source: PrefetchIntentSource, domain?: string): void => {
    if (hub.isOffline() || ctx.signal.aborted) return;
    if (source === 'pointerdown') pfPromoted = key;
    if (pf.intent(key, loader, { source, domain })) pfKeys.add(key);
  };
  const pfCancel = (key: string): void => {
    if (key !== pfPromoted) { pf.cancel(key); pfKeys.delete(key); }
  };
  const pfCancelAll = (): void => {
    const keys = [...pfKeys].reverse();
    pfKeys.clear();
    pfPromoted = '';
    for (const k of keys) pf.cancel(k);
  };
  const pfConsume = (key: string): void => {
    void pf.consume(key);
    pfKeys.delete(key);
    if (pfPromoted === key) pfPromoted = '';
  };
  ctx.signal.addEventListener('abort', () => { pfCancelAll(); if (!sharedPf) pf.dispose(); }, { once: true });
  const classPfKey = (id: string): string => viewsClassDetailUrl(id, hub.getStoreId());
  const prefetchClass = (id: string, source: PrefetchIntentSource): void => {
    if (!id || (id === selectedId && hostModP)) return;
    const cached = Boolean(hub.getCachedDetail(id));
    if (hostModP && (cached || !hasPfFetch)) return;
    const key = classPfKey(id);
    pfIntent(key, (c) => Promise.all([
      loadHost(),
      hasPfFetch && !hub.getCachedDetail(id) ? hub.fetchDetail(id, c.signal, { fetch: c.fetch }) : undefined,
    ]), source, 'views');
  };
  let openingDialog = false;
  const withDialogs = (fn: (mod: typeof import('./views_dialogs.js')) => void): void => {
    if (ctx.signal.aborted) return;
    pfConsume('views:dialogs');
    const report = (err: unknown): void => {
      if (!ctx.signal.aborted) runner.toasts.emit({ tone: 'danger', message: formatErrorMessage(err), durationMs: 5000 });
    };
    const run = (mod: typeof import('./views_dialogs.js')): void => {
      try { fn(mod); } catch (err: unknown) { report(err); }
    };
    if (dialogsMod) { run(dialogsMod); return; }
    if (openingDialog) return;
    openingDialog = true;
    void loadDialogs().then((mod) => {
      openingDialog = false;
      if (!ctx.signal.aborted) run(mod);
    }, (err: unknown) => {
      openingDialog = false;
      report(err);
    });
  };
  const openNewClass = (trigger?: HTMLElement): void => {
    if (ctx.signal.aborted) return;
    if (hub.isOffline()) { runner.warnOffline('Reconnect to create a view.'); return; }
    const ae = doc.activeElement;
    const returnFocus = trigger ?? (typeof HTMLElement === 'function' && ae instanceof HTMLElement ? ae : null);
    withDialogs((mod) => mod.openClassEditorDialog({
      doc,
      hub,
      signal: ctx.signal,
      workbenchId,
      ...(returnFocus && { returnFocus }),
      getChannel: () => host?.getChannel?.() || new URLSearchParams(doc.defaultView?.location.search ?? '').get('channel') || undefined,
      getSourceView: () => { const raw = host?.view?.peek() ?? ctx.params.peek()['view']; return isValidSourceView(raw) ? raw : undefined; },
      onSaved: (rec) => navigate({ view: 'views', view_id: rec.class.id }),
    }));
  };

  const isDashTab = (t: EventTarget | null): boolean =>
    (t as Element | null)?.closest?.('[role="tab"]')?.getAttribute('data-tab-id') === 'dashboard';
  const warmDash = (src: PrefetchIntentSource): void => {
    if (tab !== 'dashboard' && !dashPanel) pfIntent('views:dashboard', () => loadDashboard(), src);
  };
  tabs.addEventListener('pointerover', (ev) => { if (isDashTab(ev.target)) warmDash('hover'); }, { signal: ctx.signal });
  tabs.addEventListener('pointerout', (ev) => { if (isDashTab(ev.target) && !isDashTab((ev as PointerEvent).relatedTarget)) pfCancel('views:dashboard'); }, { signal: ctx.signal });
  tabs.addEventListener('focusin', (ev) => { if (isDashTab(ev.target)) warmDash('keyboard'); }, { signal: ctx.signal });
  tabs.addEventListener('focusout', (ev) => { if (isDashTab(ev.target)) pfCancel('views:dashboard'); }, { signal: ctx.signal });
  tabs.addEventListener('pointerdown', (ev) => { if (isDashTab(ev.target)) warmDash('pointerdown'); }, { signal: ctx.signal });

  const newBtn: ImpButton = mkButton(doc, '', {
    variant: 'primary',
    icon: 'plus',
    ariaLabel: 'New view',
    action: 'new-class',
    iconOnly: true,
    title: 'New view',
    onAction: () => openNewClass(newBtn),
  });
  const warmDialogs = (src: PrefetchIntentSource): void => {
    if (!dialogsMod) pfIntent('views:dialogs', () => loadDialogs(), src);
  };
  const prefetchDialogs = (): void => warmDialogs('pointerdown');
  const refreshViews = (): void => { void hub.refresh({ force: true }); };
  setAttr(newBtn, 'aria-haspopup', 'dialog');
  newBtn.addEventListener('pointerenter', () => warmDialogs('hover'), { signal: ctx.signal });
  newBtn.addEventListener('pointerleave', () => pfCancel('views:dialogs'), { signal: ctx.signal });
  newBtn.addEventListener('focusin', () => warmDialogs('keyboard'), { signal: ctx.signal });
  newBtn.addEventListener('focusout', () => pfCancel('views:dialogs'), { signal: ctx.signal });
  newBtn.addEventListener('pointerdown', prefetchDialogs, { signal: ctx.signal });
  const refreshBtn = mkButton(doc, '', {
    variant: 'ghost',
    icon: 'refresh-cw',
    ariaLabel: 'Refresh views',
    title: 'Refresh views',
    action: 'refresh-views',
    onAction: refreshViews,
  });
  const headActs = el(doc, 'div', 'vw-row-actions');
  headActs.append(newBtn, refreshBtn);
  header.append(tabs, headActs);
  const topbarSync = createViewsTopbarSync({
    wrap: page,
    actionsEl: headActs,
    newBtn,
    refreshBtn,
    signal: ctx.signal,
    onCreate: openNewClass,
    onRefresh: refreshViews,
    onPrefetchCreate: prefetchDialogs,
  });
  const syncTopbar = (snap = hub.snapshot.peek()): void => {
    topbarSync.sync({
      inViews,
      hideTrigger: Boolean(selectedId) && isMobile,
      offline: snap.offline,
      loading: snap.loading && snap.hydrated,
    });
  };

  const offBanner = Object.assign(doc.createElement('imp-callout'), { hidden: true }), offText = el(doc, 'span');
  setAttr(offBanner, 'tone', 'warn'); offBanner.dataset['part'] = 'offline-banner'; offBanner.appendChild(offText);
  const errBanner = Object.assign(doc.createElement('imp-callout'), { title: 'Refresh failed', hidden: true }), errText = el(doc, 'span');
  setAttr(errBanner, 'tone', 'danger'); errBanner.dataset['part'] = 'error-banner'; errBanner.appendChild(errText);
  const degradedWrap = el(doc, 'div', 'vw-degraded-wrap');
  degradedWrap.hidden = true;
  const banners = el(doc, 'div', 'vw-banners');
  banners.append(offBanner, errBanner, degradedWrap); banners.hidden = true;

  const scroller = el(doc, 'div', 'vw-scroll'), catalogPane = el(doc, 'div', 'vw-pane'), filterBar = el(doc, 'div', 'vw-filter-bar');
  catalogPane.dataset['part'] = 'catalog-pane';
  const filterBox = doc.createElement('imp-filter-box') as ImpFilterBox;
  filterBox.className = 'vw-search';
  filterBox.dataset['part'] = 'catalog-search';
  filterBox.size = 'sm';
  filterBox.open = true;
  filterBox.placeholder = 'Filter views, origin:, status:';
  filterBox.setAttribute('aria-label', 'Filter views');
  filterBox.value = query;
  const isEditingFilter = (): boolean => {
    const ae = doc.activeElement;
    return Boolean(ae && filterBox.contains(ae) && isEditableElement(ae));
  };
  let qTimer: ReturnType<typeof setTimeout> | null = null;
  const cancelQTimer = (): void => { if (qTimer !== null) { clearTimeout(qTimer); qTimer = null; } };
  const syncFilterUrl = (toCatalog = false): void => {
    navigate({ view: 'views', ...(toCatalog && { tab: 'catalog' }), q: filterText || null, origin: origin === 'all' ? null : origin, status }, true);
  };
  const commitFilterState = (next: ViewsFilterState, toCatalog = false): void => {
    if (toCatalog) tab = 'catalog';
    origin = next.origin; status = next.status; filterText = next.text;
    query = formatViewsFilterQuery(next);
    cancelQTimer();
    untrack(() => { if (filterBox.value !== query) filterBox.value = query; });
    syncFilterUrl(toCatalog);
    render();
  };
  const clearFilters = (): void => commitFilterState({ origin: 'all', status: 'active', text: '' });
  const syncSearchActive = (): void => {
    const activeNow = Boolean(query || hasFilter() || (tab === 'dashboard' && dashPanel?.hasActiveFilter()));
    if (searchActive.peek() !== activeNow) searchActive.value = activeNow;
  };
  const clearAllFilters = (): void => {
    if (tab === 'dashboard') dashPanel?.clearFilters();
    if (query || hasFilter()) clearFilters();
    else syncSearchActive();
  };
  const shortcutsBtn = mkButton(doc, '', {
    variant: 'ghost',
    icon: 'filter',
    ariaLabel: 'Filter shortcuts',
    action: 'toggle-filter-shortcuts',
    onAction: () => { shortcutsOpen = !shortcutsOpen; syncShortcutsToggle(); },
  });
  const syncShortcutsToggle = (): void => {
    const n = +(origin !== 'all') + +(status !== 'active');
    setAttr(filterBox, 'data-shortcuts-open', shortcutsOpen ? 'true' : null);
    setAttr(shortcutsBtn, 'aria-expanded', String(shortcutsOpen));
    setAttr(shortcutsBtn, 'data-active', n ? 'true' : null);
    setAttr(shortcutsBtn, 'variant', n || shortcutsOpen ? 'secondary' : 'ghost');
    setAttr(shortcutsBtn, 'tone', n ? 'accent' : null);
    setBtnLabel(shortcutsBtn, n ? `Filter shortcuts (${n} active)` : 'Filter shortcuts');
  };
  const attachFilterToggle = (): void => {
    const row = filterBox.querySelector<HTMLElement>(':scope > [data-part="row"]');
    if (row && shortcutsBtn.parentElement !== row) row.appendChild(shortcutsBtn);
    const sc = filterBox.querySelector<HTMLElement>(':scope > [data-part="shortcuts"]');
    if (sc && !sc.id) { sc.id = `vw-filter-shortcuts-${++filterSeq}`; setAttr(shortcutsBtn, 'aria-controls', sc.id); }
  };
  filterBox.addEventListener('imp-input', (ev) => {
    const d = (ev as CustomEvent<FilterBoxQueryDetail>).detail;
    const raw = typeof d?.value === 'string' ? d.value : filterBox.value;
    const parsed = parseViewsFilterQuery(raw);
    query = raw; origin = parsed.origin ?? 'all'; status = parsed.status ?? 'active'; filterText = parsed.text;
    cancelQTimer();
    if (raw === '') syncFilterUrl();
    else qTimer = setTimeout(() => { qTimer = null; if (!ctx.signal.aborted) syncFilterUrl(); }, 150);
    render();
  }, { signal: ctx.signal });
  filterBox.addEventListener('imp-toggle', (ev) => {
    const d = (ev as CustomEvent<FilterBoxToggleDetail>).detail;
    if (d?.id) commitFilterState(applyViewsFilterShortcut({ origin, status, text: filterText }, d.id, Boolean(d.active)), tab !== 'catalog');
  }, { signal: ctx.signal });
  filterBox.addEventListener('imp-clear', clearFilters, { signal: ctx.signal });
  filterBox.addEventListener('imp-close', (ev) => ev.preventDefault(), { signal: ctx.signal });
  filterBar.addEventListener('keydown', (ev) => {
    if (!shortcutsOpen || !isPlainEscape(ev)) return;
    ev.preventDefault();
    ev.stopPropagation();
    const inChips = Boolean(doc.activeElement?.closest?.('[data-part="shortcuts"]'));
    shortcutsOpen = false;
    syncShortcutsToggle();
    if (inChips) shortcutsBtn.focus({ preventScroll: true });
  }, { signal: ctx.signal });
  filterBar.append(filterBox, shortcutsBtn);
  registerPageSearch(page, {
    id: 'views.catalog',
    label: 'Search Views',
    placeholder: 'Search views, origin:, status:\u2026',
    emptyText: 'No matching views',
    version: searchVersion,
    filterActive: searchActive,
    getTags: () => VIEWS_SEARCH_TAGS,
    getFilter: () => filterText,
    applyFilter: (raw) => {
      const parsed = parseViewsFilterQuery(raw);
      commitFilterState(
        { origin: parsed.origin ?? origin, status: parsed.status ?? status, text: parsed.text },
        Boolean(raw.trim()) && tab !== 'catalog',
      );
    },
    clearFilter: clearAllFilters,
    getItems: () => hub.snapshot.peek().classes
      .filter(({ class: c }) => c.lifecycle !== 'deleted')
      .map(({ class: c }) => ({
        id: c.id,
        label: c.title,
        description: c.description || c.slug,
        category: 'Views',
        badge: c.lifecycle !== 'active' ? c.lifecycle : describeOriginBadge(c.origin).label,
        icon: safeIconName(c.icon),
        tags: [`origin:${c.origin}`, `status:${c.lifecycle}`, 'status:all'],
        keywords: [c.slug, c.id, c.paradigm, c.plugin ?? '', c.page?.nav ?? '', describeOriginBadge(c.origin).label, `origin:${c.origin}`, `status:${c.lifecycle}`, ...(c.origin === 'workspace_repo' ? ['origin:repo'] : [])].filter(Boolean),
        onSelect: () => navigate({ view: 'views', view_id: c.id }),
      })),
  }, ctx.signal);

  const secState = ctx.state.local<JsonObject>('persisted', CATALOG_SECTIONS_KEY, {});
  let lastSec: unknown = secState.peek();
  let savedOpen: CatalogSectionsState = readCatalogSections(lastSec);
  let filterOpen: Record<CatalogSectionId, boolean> = { pinned: true, unpinned: true };
  let lastFilterOpenSig = '';
  const mkSec = (id: CatalogSectionId, label: string): SectionEntry => {
    const sec = doc.createElement('imp-section') as ImpSection, list = el(doc, 'div', 'vw-sec-list');
    sec.className = 'vw-sec';
    sec.dataset['part'] = `${id}-section`;
    sec.setAttribute('sticky', '');
    sec.hidden = true;
    setBoolAttr(sec, 'open', hasFilter() || savedOpen[id]);
    list.dataset['part'] = `${id}-list`;
    list.setAttribute('role', 'list');
    sec.appendChild(list);
    sec.addEventListener('imp-open-change', (ev) => {
      if (ev.target !== sec) return;
      const open = (ev as CustomEvent<{ open?: boolean }>).detail?.open;
      if (typeof open !== 'boolean') return;
      if (hasFilter()) filterOpen[id] = open;
      else {
        savedOpen = { ...savedOpen, [id]: open };
        lastSec = savedOpen;
        secState.value = savedOpen;
      }
    }, { signal: ctx.signal });
    return { id, label, sec, list };
  };
  const sections: readonly [SectionEntry, SectionEntry] = [mkSec('pinned', 'Pinned'), mkSec('unpinned', 'Unpinned')];
  const focusInList = (node: HTMLElement | null | undefined, fallback?: SectionEntry): void => {
    const owner = node ? sections.find((s) => s.list.contains(node)) : undefined;
    const canFocus = Boolean(
      node && listEl.contains(node) && !node.hidden && !node.hasAttribute('disabled')
      && !node.closest('[hidden], [inert]') && (!owner || owner.sec.hasAttribute('open')),
    );
    const targetSec = (owner && !owner.sec.hidden ? owner : undefined)
      ?? (fallback && !fallback.sec.hidden ? fallback : sections.find((s) => !s.sec.hidden));
    const dest = canFocus ? node : targetSec?.sec.querySelector<HTMLElement>(':scope > [data-part="header"] [data-part="trigger"]');
    if (dest && doc.activeElement !== dest) dest.focus({ preventScroll: true });
  };

  const listEl = el(doc, 'div', 'vw-list');
  listEl.dataset['part'] = 'catalog-list';
  listEl.append(sections[0].sec, sections[1].sec);
  const emptyEl = el(doc, 'div', 'vw-empty-slot');
  emptyEl.hidden = true;
  catalogPane.append(filterBar, emptyEl, listEl);

  const dashPane = el(doc, 'div', 'vw-pane');
  dashPane.dataset['part'] = 'dashboard-pane';
  dashPane.hidden = true;
  let dashPanel: DashboardPanelHandle | null = null;
  let dashLoading = false;
  let emptyKey = '';

  scroller.append(banners, catalogPane, dashPane);
  page.append(header, scroller);
  syncChildren(root, [page]);
  attachFilterToggle();
  syncShortcutsToggle();
  const sticky = attachStickySections(scroller, { signal: ctx.signal });

  const rows = new Map<string, RowEntry>();
  const knownNavIds = (): Set<string> | null => {
    const nav = host?.nav;
    return nav?.unpinned ? new Set([...nav.pinned.peek(), ...nav.unpinned.peek()]) : null;
  };
  const pinEntry = (entry: RowEntry, nextPin: boolean, index?: number): ViewsNavPinResult | null => {
    const pid = entry.navPageId, nav = host?.nav, t = entry.navTarget;
    if (!pid) return null;
    if (nav) {
      const idxOpt = index !== undefined ? { index } : undefined;
      const c = entry.rec.class;
      const known = knownNavIds();
      const needPromote = nextPin && t && !t.pinned
        && (t.kind === 'promote' || (t.kind === 'promoted' && Boolean(known && !known.has(pid))));
      if (needPromote) {
        return nav.setPinned(pid, true, {
          ...idxOpt,
          provisional: { title: provTitle(c.title, pid), icon: safeIconName(c.icon), widget: 'views.page' },
          commit: (sig) => promoteViewToNav(hub, host, { classId: c.id, pageSlug: pid, workbenchId }, sig),
        });
      }
      const res = nav.setPinned(pid, nextPin, idxOpt);
      if (res.reason === 'unknown' && entry.navPromo && host.refreshPages) {
        void host.refreshPages().then(() => { if (!ctx.signal.aborted) nav.setPinned(pid, nextPin, idxOpt); }, () => {});
      }
      return res;
    }
    const promo = entry.navPromo;
    if (!promo) return null;
    const nextNav = nextPin ? 'primary' : 'none';
    const req = {
      instance_id: promo.instance.id, expected_version: promo.node_version,
      surface: 'page' as const, page_slug: pid, page_nav: nextNav as 'primary' | 'none',
    };
    if (hub.outbox) {
      void queueViewsOp({
        doc, hub, signal: ctx.signal, pending: `Updating ${pid}\u2026`, toasts: runner.toasts,
        enqueue: () => hub.enqueueMove(req, `${nextPin ? 'Pin' : 'Unpin'} ${pid}`),
        done: () => ({ tone: 'ok', message: `${nextPin ? 'Pinned' : 'Unpinned'} ${pid}` }),
        onAcked: () => { void host?.refreshPages?.().catch(() => {}); },
      });
      return null;
    }
    void runner.run(`nav:${promo.instance.id}`, `Updating ${pid}\u2026`, async () => {
      const r = (await hub.api.moveInstance(req, ctx.signal)).record;
      hub.upsertInstance(r); await host?.refreshPages?.().catch(() => {});
      return { value: r, toast: { tone: 'ok', message: `${nextPin ? 'Pinned' : 'Unpinned'} ${pid}` } };
    });
    return null;
  };

  let syncActiveDrag = (): void => {};
  let disposeDrag = (): void => {};
  if (host?.nav?.beginDrop && listEl.style && typeof listEl.getBoundingClientRect === 'function') {
    const nav = host.nav, ptrTarget: EventTarget = win ?? doc;
    interface PendingNavDrag {
      readonly entry: RowEntry;
      readonly target: ViewNavTarget;
      readonly pointerId: number;
      readonly coarse: boolean;
      readonly touch: boolean;
      readonly downX: number;
      readonly downY: number;
      readonly ac: AbortController;
      lastX: number;
      lastY: number;
      armed: boolean;
      locked: boolean;
      ignored: boolean;
    }
    interface ActiveNavDrag {
      readonly entry: RowEntry;
      readonly target: ViewNavTarget;
      readonly touch: boolean;
      readonly rtl: boolean;
      readonly vw: number;
      readonly ghost: HTMLElement;
      readonly session: NavDropSession;
      readonly ac: AbortController;
    }
    let pending: PendingNavDrag | null = null;
    let active: ActiveNavDrag | null = null;
    let suppressClick = false;
    let suppressTimer: ReturnType<typeof setTimeout> | null = null;
    let suppressCtxUntil = 0;
    const clearSuppress = (): void => {
      suppressClick = false;
      if (suppressTimer !== null) { clearTimeout(suppressTimer); suppressTimer = null; }
    };
    const armSuppress = (): void => {
      clearSuppress();
      suppressClick = true;
      suppressTimer = setTimeout(clearSuppress, 400);
    };
    const releaseCap = (pid: number): void => {
      try { if (listEl.hasPointerCapture?.(pid)) listEl.releasePointerCapture(pid); } catch { /* noop */ }
    };
    const clearPending = (): void => {
      const p = pending;
      pending = null;
      p?.ac.abort();
    };
    const teardownActive = (a: ActiveNavDrag): void => {
      active = null;
      a.ac.abort();
      try { if (a.ghost.matches(':popover-open')) a.ghost.hidePopover?.(); } catch { /* noop */ }
      a.ghost.remove();
      delete a.entry.el.dataset['dragging'];
      delete listEl.dataset['dragging'];
    };
    const cancelDrag = (arm = true): void => {
      const p = pending;
      if (p) { p.ignored = true; p.ac.abort(); releaseCap(p.pointerId); }
      const a = active;
      if (!a) return;
      teardownActive(a);
      a.session.cancel();
      if (arm) armSuppress();
    };
    const placeGhost = (a: ActiveNavDrag, x: number, y: number, over: boolean): void => {
      const maxX = Math.max(8, a.vw - 140);
      const tx = a.rtl
        ? Math.min(-8, Math.max(-maxX, Math.round(x - a.vw - 12)))
        : Math.max(8, Math.min(maxX, Math.round(x + 12)));
      const ty = Math.max(8, Math.round(y - (a.touch ? 44 : 18)));
      a.ghost.style.transform = `translate3d(${tx}px, ${ty}px, 0)`;
      setAttr(a.ghost, 'data-over', over ? 'true' : null);
    };
    const moveActive = (x: number, y: number): void => {
      const a = active;
      if (!a) return;
      placeGhost(a, x, y, a.session.move(x, y) !== null);
    };
    const beginActive = (p: PendingNavDrag): boolean => {
      if (active || !doc.body || !nav.beginDrop) return Boolean(active);
      const dir = win?.getComputedStyle?.(doc.documentElement).direction;
      const rtl = dir === 'rtl' || (dir !== 'ltr' && doc.documentElement.getAttribute('dir') === 'rtl');
      const vw = doc.documentElement.clientWidth || win?.innerWidth || 0;
      const aac = new AbortController();
      const session = nav.beginDrop(p.target.pageId, aac.signal);
      if (!session) { aac.abort(); return false; }
      const c = p.entry.rec.class;
      const ghost = el(doc, 'div', 'vw-drag-ghost');
      ghost.dataset['part'] = 'view-drag-preview';
      ghost.dataset['dragging'] = 'true';
      ghost.dataset['hud'] = 'true';
      ghost.setAttribute('popover', 'manual');
      ghost.setAttribute('aria-hidden', 'true');
      ghost.inert = true;
      const lbl = el(doc, 'span');
      setText(lbl, c.title);
      ghost.append(mkIcon(doc, safeIconName(c.icon), 'sm'), lbl);
      const a: ActiveNavDrag = { entry: p.entry, target: p.target, touch: p.touch, rtl, vw, ghost, session, ac: aac };
      active = a;
      p.entry.el.dataset['dragging'] = 'true';
      listEl.dataset['dragging'] = 'true';
      placeGhost(a, p.lastX, p.lastY, session.move(p.lastX, p.lastY) !== null);
      doc.body.appendChild(ghost);
      try { ghost.showPopover?.(); } catch { /* noop */ }
      doc.addEventListener('keydown', (ev) => {
        if (ev.key !== 'Escape') return;
        ev.preventDefault();
        ev.stopImmediatePropagation();
        cancelDrag();
      }, { capture: true, signal: aac.signal });
      return true;
    };
    const finishDrag = (x: number, y: number): void => {
      const a = active;
      if (!a) { clearPending(); return; }
      const hit = a.session.drop(x, y);
      teardownActive(a);
      clearPending();
      if (a.touch) suppressCtxUntil = Date.now() + TOUCH_CTX_SUPPRESS_MS;
      armSuppress();
      if (!hit) return;
      const wasPinned = a.target.pinned;
      const res = pinEntry(a.entry, true, hit.index);
      if (res?.changed && doc.body) {
        const where = hit.overflow ? 'More' : `position ${hit.index + 1}`;
        announce(`${wasPinned ? 'Moved' : 'Pinned'} ${a.entry.rec.class.title} to ${where}`, 'polite', doc);
      }
    };

    listEl.addEventListener('pointerdown', clearSuppress, { capture: true, passive: true, signal: ctx.signal });
    listEl.addEventListener('click', (ev) => {
      if (!suppressClick || ev.detail === 0) return;
      clearSuppress();
      ev.preventDefault();
      ev.stopImmediatePropagation();
    }, { capture: true, signal: ctx.signal });
    listEl.addEventListener('contextmenu', (ev) => {
      if (active || Date.now() < suppressCtxUntil) ev.preventDefault();
    }, { signal: ctx.signal });

    // Seed pan-y so attachDrag('sortable') keeps idle vertical catalog scrolling native.
    listEl.style.touchAction = 'pan-y';
    attachDrag(listEl, {
      signal: ctx.signal,
      role: 'sortable',
      axis: 'both',
      canStart: (ev) => {
        if (active) cancelDrag(false);
        clearPending();
        const elT = ev.target instanceof Element ? ev.target : null;
        if (elT?.closest('[data-imp-sticky-head]')) return false;
        const main = elT?.closest('.vw-row-main');
        if (!main || !listEl.contains(main)) return false;
        const cid = main.closest<HTMLElement>('.vw-row')?.dataset['classId'];
        const entry = cid ? rows.get(cid) : undefined;
        const target = entry?.navTarget;
        if (!entry || !target?.draggable) return false;
        if (!target.pinned && target.kind !== 'page' && hub.isOffline() && !hub.outbox) return false;
        const coarse = ev.pointerType === 'touch' || Boolean(win?.matchMedia?.('(pointer: coarse)').matches);
        const vw = win ? (win.visualViewport?.width ?? win.innerWidth) : 0;
        if (coarse && inDragOsEdge(ev.clientX, vw)) return false;
        const pac = new AbortController();
        const p: PendingNavDrag = {
          entry, target, pointerId: ev.pointerId, coarse, touch: ev.pointerType === 'touch',
          downX: ev.clientX, downY: ev.clientY, lastX: ev.clientX, lastY: ev.clientY,
          ac: pac, armed: !coarse, locked: false, ignored: false,
        };
        pending = p;
        const po = { passive: true, signal: pac.signal };
        ptrTarget.addEventListener('pointermove', (me) => {
          const pe = me as PointerEvent;
          if (pe.pointerId !== p.pointerId) return;
          p.lastX = pe.clientX; p.lastY = pe.clientY;
          if (active && !p.locked) moveActive(p.lastX, p.lastY);
        }, po);
        ptrTarget.addEventListener('pointerup', (me) => {
          const pe = me as PointerEvent;
          if (pe.pointerId !== p.pointerId) return;
          p.lastX = pe.clientX; p.lastY = pe.clientY;
          if (!p.locked) finishDrag(p.lastX, p.lastY);
        }, po);
        ptrTarget.addEventListener('pointercancel', (me) => {
          if ((me as PointerEvent).pointerId === p.pointerId && !p.locked) { cancelDrag(); clearPending(); }
        }, po);
        const onBlur = (): void => { if (active || pending === p) { cancelDrag(); clearPending(); } };
        win?.addEventListener('blur', onBlur, po);
        doc.addEventListener('visibilitychange', () => { if (doc.hidden) onBlur(); }, po);
        scroller.addEventListener('scroll', () => { if (!active && p.coarse) { p.ignored = true; clearPending(); } }, po);
        return true;
      },
      onFrame: (f) => {
        const p = pending;
        if (f.phase === 'start' || f.phase === 'move') {
          if (f.phase === 'start' && p) p.locked = true;
          if (!p || p.ignored || !p.armed) {
            if (p) { p.ignored = true; releaseCap(p.pointerId); clearPending(); }
            return;
          }
          if (!active) {
            if (!p.coarse && Math.hypot(p.lastX - p.downX, p.lastY - p.downY) < DRAG_FINE_SLOP_PX) return;
            if (!beginActive(p)) { p.ignored = true; releaseCap(p.pointerId); clearPending(); }
            return;
          }
          moveActive(p.lastX, p.lastY);
          return;
        }
        if (f.phase === 'cancel') { cancelDrag(); clearPending(); return; }
        if (!p || p.ignored) { cancelDrag(false); clearPending(); return; }
        finishDrag(p.lastX, p.lastY);
      },
    });
    attachLongPress(listEl, {
      signal: ctx.signal,
      delayMs: DRAG_LONG_PRESS_MS,
      onLongPress: (ev) => {
        const p = pending;
        if (!p || p.ignored || !p.coarse || active) return;
        p.armed = true;
        ev.lockScroll(p.ac.signal);
        suppressCtxUntil = Date.now() + TOUCH_CTX_SUPPRESS_MS;
        armSuppress();
        hapticTick('threshold');
        if (!beginActive(p)) { p.ignored = true; clearPending(); }
      },
    });
    syncActiveDrag = () => {
      if (active && (tab !== 'catalog' || !inViews || !rows.has(active.entry.rec.class.id) || !active.entry.navTarget?.draggable)) {
        cancelDrag(false);
        clearPending();
      }
    };
    disposeDrag = () => { cancelDrag(false); clearPending(); clearSuppress(); };
  }

  const makeRow = (rec: ViewClassRecord): RowEntry => {
    const row = el(doc, 'div', 'vw-row'), mainBtn = Object.assign(el(doc, 'button', 'vw-row-main'), { type: 'button' as const });
    row.setAttribute('role', 'listitem'); row.dataset['classId'] = rec.class.id; mainBtn.dataset['action'] = 'select-class';
    const sig = { signal: ctx.signal };
    mainBtn.addEventListener('pointerenter', () => prefetchClass(entry.rec.class.id, 'hover'), sig);
    mainBtn.addEventListener('pointerleave', () => pfCancel(classPfKey(entry.rec.class.id)), sig);
    mainBtn.addEventListener('focusin', () => prefetchClass(entry.rec.class.id, 'keyboard'), sig);
    mainBtn.addEventListener('focusout', () => pfCancel(classPfKey(entry.rec.class.id)), sig);
    mainBtn.addEventListener('pointerdown', () => prefetchClass(entry.rec.class.id, 'pointerdown'), sig);
    mainBtn.addEventListener('click', () => {
      pfConsume(classPfKey(entry.rec.class.id));
      const sid = entry.rec.storeId?.trim();
      navigate({ view: 'views', view_id: entry.rec.class.id, ...(sid ? { store: sid } : {}) });
    }, sig);
    const iconWrap = el(doc, 'span', 'vw-row-icon'), textCol = el(doc, 'span', 'vw-row-text');
    const titleEl = el(doc, 'span', 'vw-row-title'), metaEl = el(doc, 'span', 'vw-row-meta');
    const statusEl = mkBadge(doc, ''); statusEl.className = 'vw-row-status'; statusEl.hidden = true;
    textCol.append(titleEl, metaEl); mainBtn.append(iconWrap, textCol, statusEl);

    const pinBtn = mkButton(doc, '', {
      variant: 'ghost', icon: 'pin', ariaLabel: `Pin ${rec.class.title} to nav`, action: 'toggle-page-nav',
      onAction: () => { pinEntry(entry, !entry.navPinned); },
    });
    const openBtn = mkButton(doc, '', {
      variant: 'ghost', icon: 'arrow-right', ariaLabel: `Open ${rec.class.title} view`, action: 'open-view',
      onAction: () => {
        const c = entry.rec.class, intent = buildOpenPageIntent(c, ctx.state.local<JsonObject>('persisted', pageDefaultsStorageKey(c.id), {}).peek());
        if (intent) {
          const sid = entry.rec.storeId?.trim();
          navigate(sid ? { ...intent, store: sid } : intent);
        }
      },
    });
    const delBtn = mkButton(doc, '', {
      variant: 'ghost', icon: 'trash', action: 'delete-class', ariaLabel: `Delete ${rec.class.title}`,
      onAction: () => withDialogs((m) => m.openDeleteClassDialog({
        doc, hub, signal: ctx.signal, target: entry.rec, returnFocus: delBtn,
        onDeleted: (cid) => {
          void host?.refreshPages?.().catch(() => {});
          if (selectedId === cid || selectedId === entry.rec.class.slug) navigate({ view: 'views', view_id: null, section: null });
        },
      })),
    });
    delBtn.addEventListener('pointerdown', prefetchDialogs, sig);
    const restoreBtn = mkButton(doc, 'Restore', {
      action: 'restore-class',
      onAction: () => {
        const c = entry.rec.class;
        const sid = entry.rec.storeId?.trim();
        const api = sid
          ? createViewsApi(host?.client ?? getDefaultImpClient(), () => sid, () => isOfflineNow(ctx.state, doc), host)
          : hub.api;
        void runner.run(`restore:${c.id}`, `Restoring ${c.slug}\u2026`, async () => {
          const r = await api.restoreClass(c.id, entry.rec.node_version, ctx.signal);
          hub.upsertClass(sid ? { ...r.record, storeId: sid, ...(entry.rec.storeLabel ? { storeLabel: entry.rec.storeLabel } : {}), ...(entry.rec.isShared !== undefined ? { isShared: entry.rec.isShared } : {}) } : r.record);
          void host?.refreshPages?.().catch(() => {});
          return { value: r, toast: { tone: 'ok', message: `Restored ${r.record.class.slug}` } };
        });
      },
    });
    const actions = el(doc, 'div', 'vw-row-actions');
    actions.append(pinBtn, openBtn, restoreBtn, delBtn); row.append(mainBtn, actions);
    const entry: RowEntry = {
      el: row, mainBtn, iconWrap, titleEl, metaEl, statusEl, pinBtn, openBtn, delBtn, restoreBtn,
      rec, navPageId: '', navPinned: false, navPromo: null, navTarget: null, sig: '',
    };
    return entry;
  };

  const ensureDashboard = (): void => {
    pfConsume('views:dashboard');
    if (dashPanel) { dashPanel.setSelectedId(selectedId); dashPanel.setWorkbenchId(workbenchId); return; }
    if (dashLoading) return;
    dashLoading = true;
    if (!dashPane.firstChild) { const sk = doc.createElement('imp-skeleton'); sk.setAttribute('lines', '4'); sk.setAttribute('delay', '120'); syncChildren(dashPane, [sk]); }
    void loadDashboard().then((m) => {
      dashLoading = false;
      if (ctx.signal.aborted || dashPanel) return;
      dashPanel = m.createDashboardPanel({
        doc, hub, state: ctx.state, ...(host && { host }), signal: ctx.signal, scopeId: `${ctx.paneId}:dash`, workbenchId,
        onSelect: (id) => navigate({ view: 'views', tab: 'dashboard', view_id: id }),
        onOpenCatalog: () => { tab = 'catalog'; navigate({ view: 'views', tab: 'catalog' }, true); render(); },
        onFilterChange: syncSearchActive,
      });
      syncChildren(dashPane, [dashPanel.el]); dashPanel.setSelectedId(selectedId); dashPanel.setWorkbenchId(workbenchId); syncSearchActive(); drv.bumpEpoch();
    }).catch((err: unknown) => {
      dashLoading = false;
      if (ctx.signal.aborted || isAbortError(err)) return;
      syncChildren(dashPane, [mkStateCard(doc, 'error', 'Dashboard error', formatErrorMessage(err), [
        mkButton(doc, 'Retry', { action: 'retry-dashboard', onAction: () => { syncChildren(dashPane, []); ensureDashboard(); } }),
      ])]);
      drv.bumpEpoch();
    });
  };

  let lastSnap: unknown = null, lastObRev = -1, lastPin: unknown = null, lastUnpin: unknown = null, lastCanUnpin: unknown = null;
  const render = (): void => {
    if (ctx.signal.aborted) return;
    const snap = hub.snapshot.peek(), canQ = Boolean(hub.outbox);
    const navHost = host?.nav;
    const pinnedOrder = navHost?.pinned.peek();
    lastSnap = snap; lastObRev = hub.outboxRev?.peek() ?? 0;
    lastPin = pinnedOrder;
    lastUnpin = navHost?.unpinned?.peek();
    lastCanUnpin = navHost?.canUnpin.peek();
    const classById = new Map(snap.classes.map((c) => [c.class.id, c]));
    const liveInstances = snap.instances.filter(isLiveInstance);
    const dashTileCount = liveInstances.filter((r) => r.instance.surface === 'grid' && !classById.get(r.instance.class_id)?.class.page).length;
    const activeCount = snap.classes.filter((c) => c.class.lifecycle === 'active').length;
    const tabSig = `${activeCount}|${dashTileCount}`;
    if (tabs.dataset['tabSig'] !== tabSig) {
      tabs.dataset['tabSig'] = tabSig;
      tabs.tabs = [
        { id: 'catalog', label: 'Catalog', badge: activeCount },
        { id: 'dashboard', label: 'Dashboard', badge: dashTileCount },
      ];
    }
    if (tabs.value !== tab) tabs.value = tab;

    syncTopbar(snap);

    if (snap.offline || (snap.stale && snap.hydrated && snap.error)) {
      offBanner.title = snap.offline ? `Offline · ${snap.hydrated ? 'cached' : 'no cache'}` : 'Cached snapshot';
      setText(offText, snap.offline ? `One-way actions blocked offline (${ERR_OFFLINE_ONE_WAY}).` : 'Showing last cached state.');
      offBanner.hidden = false;
    } else offBanner.hidden = true;
    errBanner.hidden = !(snap.error && snap.hydrated);
    if (!errBanner.hidden) setText(errText, snap.error!);
    const degBar = renderViewsDegradedBar(doc, snap.degradedStores ?? []);
    syncChildren(degradedWrap, degBar ? [degBar] : []);
    degradedWrap.hidden = !degBar;
    banners.hidden = offBanner.hidden && errBanner.hidden && degradedWrap.hidden;

    catalogPane.hidden = tab !== 'catalog';
    dashPane.hidden = tab !== 'dashboard';
    if (tab !== 'catalog') shortcutsOpen = false;

    // Preserve active typing inside the filter input across SSE refreshes.
    if (shortcutsBtn.parentElement === filterBar) attachFilterToggle();
    untrack(() => {
      if (!isEditingFilter() && filterBox.value !== query) filterBox.value = query;
      filterBox.shortcuts = buildViewsFilterShortcuts(snap.classes, { origin, status });
      syncSearchActive();
      const nextSearchSig = `${snap.seq}|${origin}|${status}|${filterText}`;
      if (snap.classes !== lastSearchClasses || nextSearchSig !== lastSearchSig) {
        lastSearchClasses = snap.classes;
        lastSearchSig = nextSearchSig;
        searchVersion.value = searchVersion.peek() + 1;
      }
    });
    syncShortcutsToggle();

    if (tab === 'dashboard') {
      syncActiveDrag();
      ensureDashboard();
      drv.bumpEpoch();
      return;
    }

    const counts = new Map<string, number>();
    const promoByClass = new Map<string, ViewInstanceRecord>();
    for (const r of liveInstances) {
      counts.set(r.instance.class_id, (counts.get(r.instance.class_id) ?? 0) + 1);
      const slug = r.instance.placement.page_slug;
      if (r.instance.surface === 'page' && !r.instance.detached_snapshot && slug && isValidPageSlug(slug) && !isProjectedPageInstance(r, classById.get(r.instance.class_id)) && !promoByClass.has(r.instance.class_id)) {
        promoByClass.set(r.instance.class_id, r);
      }
    }
    const pinnedSet = pinnedOrder ? new Set(pinnedOrder) : null;
    const knownSet = knownNavIds();
    const canUnpin = navHost ? Boolean(lastCanUnpin) : true;
    const hasDrop = Boolean(navHost?.beginDrop);
    const rawStore = ctx.params.peek()['store'];
    const activeSpaceId = typeof rawStore === 'string' ? rawStore.trim() : '';
    const filtered = filterClasses(snap.classes, { q: filterText, origin, status });
    const keep = new Set(filtered.map((r) => scopedViewKey(r.storeId, r.class.id)));
    for (const id of rows.keys()) {
      if (!keep.has(id)) rows.delete(id);
    }
    const isFiltered = hasFilter();
    const curFilterSig = isFiltered ? filterSig(origin, status, filterText) : '';
    if (curFilterSig !== lastFilterOpenSig) {
      lastFilterOpenSig = curFilterSig;
      filterOpen = { pinned: true, unpinned: true };
    }

    if (filtered.length === 0) {
      syncActiveDrag();
      listEl.hidden = true;
      for (const s of sections) { s.sec.hidden = true; syncChildren(s.list, []); }
      emptyEl.hidden = false;
      const k = !snap.hydrated
        ? (snap.loading ? 'l' : snap.offline ? 'o' : snap.error ? `e:${snap.error}` : '')
        : '';
      const nextKey = k || (query.trim() || isFiltered ? 'f' : `n:${+snap.offline}`);
      if (emptyKey !== nextKey) {
        emptyKey = nextKey;
        if (nextKey === 'l') {
          const sk = doc.createElement('imp-skeleton'); sk.setAttribute('lines', '5'); sk.setAttribute('delay', '120'); syncChildren(emptyEl, [sk]);
        } else if (nextKey === 'o') {
          syncChildren(emptyEl, [mkStateCard(doc, 'offline', 'Views unavailable offline', 'No cached views stored.')]);
        } else if (nextKey.startsWith('e:')) {
          syncChildren(emptyEl, [mkStateCard(doc, 'error', 'Failed to load Views', snap.error!, [
            mkButton(doc, 'Retry', { action: 'retry-catalog', onAction: () => { void hub.refresh({ force: true }); } }),
          ])]);
        } else if (nextKey === 'f') {
          syncChildren(emptyEl, [mkStateCard(doc, 'empty', 'No matching views', 'Adjust or clear the filter.', [
            mkButton(doc, 'Clear filter', { action: 'clear-filters', onAction: clearFilters }),
          ])]);
        } else {
          const b: ImpButton = mkButton(doc, 'New view', { variant: 'primary', action: 'empty-new-class', disabled: snap.offline, onAction: () => openNewClass(b) });
          b.addEventListener('pointerdown', prefetchDialogs, { signal: ctx.signal });
          syncChildren(emptyEl, [mkStateCard(doc, 'empty', 'No views yet', 'Create a view to get started.', [b])]);
        }
      }
      drv.bumpEpoch();
      return;
    }

    if (emptyKey) {
      emptyKey = '';
      syncChildren(emptyEl, []);
    }
    emptyEl.hidden = true;
    listEl.hidden = false;
    const prevAe = doc.activeElement;
    const focused = prevAe && listEl.contains(prevAe) ? prevAe as HTMLElement : null;
    const focusedSec = focused ? sections.find((s) => s.sec.contains(focused)) : undefined;
    const nextRows: RowEntry[] = [];
    for (const rec of filtered) {
      const c = rec.class;
      const cnt = counts.get(c.id) ?? 0;
      const isSel = selectedId === c.id || selectedId === c.slug;
      const alive = c.lifecycle !== 'trashed' && c.lifecycle !== 'deleted';
      const promo = alive && !c.page ? (promoByClass.get(c.id) ?? null) : null;
      const navTarget = navHost && pinnedSet
        ? resolveViewNavTarget(rec, { promo, pinned: pinnedSet, known: knownSet, offline: snap.offline, canQueue: canQ })
        : null;
      const navPageId = navTarget
        ? (navTarget.kind === 'blocked' ? '' : navTarget.pageId)
        : (promo?.instance.placement.page_slug ?? '');
      const navPinned = navTarget
        ? navTarget.pinned
        : (navPageId ? (promo?.instance.placement.page_nav ?? 'none') !== 'none' : false);
      const needsServer = navTarget ? (navTarget.kind === 'promoted' || navTarget.kind === 'promote') : Boolean(promo);
      const pinLocked = Boolean(navPageId && navPinned && !canUnpin);
      const pinDisabled = pinLocked || (needsServer && snap.offline && !canQ);
      const canDrag = hasDrop && Boolean(navTarget?.draggable);
      const dragBlocked = hasDrop && navTarget && !navTarget.draggable ? (navTarget.reason ?? '') : '';
      const commitB = hub.classCommitBadge?.(c.id) ?? null;
      const rowKey = scopedViewKey(rec.storeId, c.id);
      const navSig = `${navPageId}:${+navPinned}:${+pinDisabled}:${+pinLocked}:${+needsServer}:${+canDrag}:${dragBlocked}:${commitB ? `${commitB.state}:${commitB.tone}:${commitB.label}` : ''}:${rec.storeId ?? ''}:${rec.storeLabel ?? ''}:${+Boolean(rec.isShared)}:${+Boolean(rec.cached)}:${activeSpaceId}`;
      const sig = classRowSig(rec, cnt, isSel, snap.offline, navSig);
      let entry = rows.get(rowKey);
      if (!entry) {
        entry = makeRow(rec);
        rows.set(rowKey, entry);
      }
      entry.rec = rec;
      entry.navPageId = navPageId;
      entry.navPinned = navPinned;
      entry.navPromo = promo;
      entry.navTarget = navTarget;
      if (entry.sig !== sig) {
        entry.sig = sig;
        setAttr(entry.el, 'data-selected', isSel ? 'true' : null);
        setAttr(entry.el, 'data-commit-state', commitB?.state ?? null);
        setAttr(entry.el, 'data-nav-draggable', canDrag ? 'true' : null);
        setAttr(entry.el, 'data-nav-drag-blocked', dragBlocked || null);
        setAttr(entry.mainBtn, 'aria-current', isSel ? 'true' : null);
        syncChildren(entry.iconWrap, [mkIcon(doc, safeIconName(c.icon), 'md')]);
        setText(entry.titleEl, c.title);
        setAttr(entry.mainBtn, 'title', c.description ? `${c.title} — ${c.description}` : c.title);
        const origB = describeOriginBadge(c.origin), navB = describeNavBadge(c.page?.nav);
        const meta: string[] = [origB.label];
        if (navB) meta.push(navB.label);
        if ((!c.page && cnt > 0) || cnt > 1) meta.push(`${formatCount(cnt)} placed`);
        const flags: Array<readonly [string, BadgeTone]> = [];
        if (c.lifecycle !== 'active') flags.push([c.lifecycle, c.lifecycle === 'trashed' ? 'danger' : 'warn']);
        if (isClassTainted(c)) flags.push(['tainted', 'warn']);
        if (c.staged_version !== undefined) flags.push([`staged v${c.staged_version}`, 'warn']);
        const primary = commitB ? undefined : flags[0];
        for (const [lbl] of (commitB ? flags : flags.slice(1))) meta.push(lbl);
        setText(entry.metaEl, meta.join(' \u00b7 '));
        if (commitB) {
          setAttr(entry.statusEl, 'data-part', 'commit-badge');
          syncCommitBadge(entry.statusEl, commitB);
        } else {
          setAttr(entry.statusEl, 'data-part', null);
          setAttr(entry.statusEl, 'data-commit-state', null);
          setAttr(entry.statusEl, 'variant', 'soft');
          entry.statusEl.hidden = !primary;
          if (primary) { entry.statusEl.tone = primary[1]; setText(entry.statusEl, primary[0]); }
        }
        const trashed = c.lifecycle === 'trashed', del = isClassDeletable(c, entry.rec.owner);
        entry.pinBtn.hidden = !navPageId;
        if (navPageId) {
          const pinIcon = mkIcon(doc, navPinned ? 'pin-off' : 'pin');
          const oldIcon = entry.pinBtn.querySelector(':scope > svg');
          if (oldIcon) oldIcon.replaceWith(pinIcon); else entry.pinBtn.appendChild(pinIcon);
          setAttr(entry.pinBtn, 'data-pinned', navPinned ? 'true' : 'false');
          setAttr(entry.pinBtn, 'data-page-id', navPageId);
          setBoolAttr(entry.pinBtn, 'disabled', pinDisabled);
          const pinLabel = navPinned ? `Unpin ${c.title} from nav` : `Pin ${c.title} to nav`;
          const pinTitle = pinLocked ? 'Keep at least one view pinned' : (needsServer && snap.offline && !canQ ? OFFLINE_TITLE : pinLabel);
          setBtnLabel(entry.pinBtn, pinLabel, pinTitle);
        } else {
          setAttr(entry.pinBtn, 'data-pinned', null);
          setAttr(entry.pinBtn, 'data-page-id', null);
        }
        entry.openBtn.hidden = !isPageBackedClass(c) || trashed || c.lifecycle === 'deleted';
        entry.restoreBtn.hidden = !trashed; entry.delBtn.hidden = !del;
        for (const b of [entry.restoreBtn, entry.delBtn]) setBoolAttr(b, 'disabled', snap.offline);
        setBtnLabel(entry.openBtn, `Open ${c.title} view`);
        setBtnLabel(entry.delBtn, `Delete ${c.title}`, snap.offline ? `${ERR_OFFLINE_ONE_WAY}: offline` : undefined);
      }
      attachViewSpaceBadge(doc, entry.el, rec, activeSpaceId);
      nextRows.push(entry);
    }
    const grouped = groupCatalogByPin(nextRows, pinnedOrder);
    for (const s of sections) {
      const items = grouped[s.id];
      s.sec.hidden = !items.length;
      if (items.length) {
        setAttr(s.sec, 'title', `${s.label} (${formatCount(items.length)})`);
        setBoolAttr(s.sec, 'open', isFiltered ? filterOpen[s.id] : savedOpen[s.id]);
      }
      syncChildren(s.list, items.map((r) => r.el));
    }
    if (focused) focusInList(focused, focusedSec);
    syncActiveDrag();
    sticky.measure();
    drv.bumpEpoch();
  };

  const drv = attachDrivable(page, {
    kind: 'views.catalog',
    label: () => 'Views',
    state: () => {
      const s = hub.snapshot.peek();
      return {
        tab,
        origin,
        status,
        query,
        selectedId,
        offline: s.offline,
        fromCache: s.fromCache,
        classCount: s.classes.length,
        instanceCount: s.instances.filter(isLiveInstance).length,
      };
    },
    commands: [
      { id: 'views.set_tab', title: 'Switch tab', description: 'Switch catalog/dashboard.', door: 'read', capabilities: ['ui.navigate'], run: (a) => { tab = parseTab(a['tab']); navigate({ view: 'views', tab }, true); render(); return tab; } },
      { id: 'views.select', title: 'Select view', description: 'Open view detail.', door: 'read', capabilities: ['ui.navigate'], run: (a) => { const id = typeof a['view_id'] === 'string' ? a['view_id'].trim() : ''; navigate({ view: 'views', view_id: id || null }); return id; } },
      { id: 'views.refresh', title: 'Refresh', description: 'Reload views.', door: 'read', capabilities: ['ui.read'], run: async () => { await hub.refresh({ force: true }); return true; } },
    ],
  }, { signal: ctx.signal });

  const applyParams = (p: JsonObject): void => {
    const prevSel = selectedId;
    inViews = isViewsViewParam(p);
    tab = parseTab(p['tab']);
    const next = resolveViewsFilterParams(p);
    const nextSig = filterSig(next.origin, next.status, next.text);
    const paramChanged = nextSig !== lastParamSig;
    lastParamSig = nextSig;
    if (paramChanged && qTimer === null && nextSig !== filterSig(origin, status, filterText)) {
      origin = next.origin; status = next.status; filterText = next.text; query = next.query;
      untrack(() => { if (filterBox.value !== query) filterBox.value = query; });
    }
    selectedId = typeof p['view_id'] === 'string' ? p['view_id'].trim() : '';
    if (selectedId && selectedId !== prevSel) pfConsume(classPfKey(selectedId));
    if (!inViews) pfCancelAll();
    workbenchId = typeof p['workbench'] === 'string' ? (p['workbench'].trim() || DEFAULT_WORKBENCH_ID) : DEFAULT_WORKBENCH_ID;
    render();
    // Restore focus to the previously selected catalog row (or its section trigger if collapsed).
    if (inViews && prevSel && !selectedId && tab === 'catalog') {
      const target = rows.get(prevSel) ?? [...rows.values()].find((r) => r.rec.class.slug === prevSel);
      if (target) focusInList(target.mainBtn);
    }
  };

  win?.addEventListener('resize', () => {
    const nextMobile = win.innerWidth < MOBILE_VIEWS_BP_PX;
    if (nextMobile === isMobile) return;
    isMobile = nextMobile;
    if (selectedId) syncTopbar();
  }, { passive: true, signal: ctx.signal });
  const unsubParams = ctx.params.subscribe(applyParams);
  const syncIfDirty = (s: unknown, ob: number, p: unknown, np: unknown, u: unknown, sc: unknown): void => {
    if (s === lastSnap && ob === lastObRev && p === lastPin && np === lastUnpin && u === lastCanUnpin && sc === lastSec) return;
    if (sc !== lastSec) { lastSec = sc; savedOpen = readCatalogSections(sc); }
    untrack(render);
  };
  const stopSnap = effect(() => {
    syncIfDirty(hub.snapshot.value, hub.outboxRev?.value ?? 0, host?.nav?.pinned.value, host?.nav?.unpinned?.value, host?.nav?.canUnpin.value, secState.value);
  });
  const stopOv = effect(() => {
    void hub.overlayRev.value;
    const ob = hub.outboxRev?.value ?? 0, p = host?.nav?.pinned.value, np = host?.nav?.unpinned?.value, u = host?.nav?.canUnpin.value;
    if (inViews && doc.visibilityState !== 'hidden' && !page.closest?.('[hidden], [inert]')) {
      syncIfDirty(hub.snapshot.peek(), ob, p, np, u, secState.peek());
    }
  }, { lane: 'P0' });

  ctx.signal.addEventListener('abort', () => {
    disposeDrag();
    unsubParams();
    stopSnap();
    stopOv();
    cancelQTimer();
    dashPanel?.dispose();
    rows.clear();
    page.remove();
  }, { once: true });
}

export { mountViewsCatalog as mount };
