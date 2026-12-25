// plugins/views/ui/views_catalog.ts — Primary `views.catalog` widget (`/?view=views`):
// View Class gallery, filters, lifecycle actions, offline IDB banner, and keep-alive Dashboard tab.

import type { BadgeTone, ImpBadge } from '@imp/components/badge';
import type { ImpButton } from '@imp/components/button';
import { type FilterBoxQueryDetail, type FilterBoxToggleDetail, type ImpFilterBox, defineFilterBox } from '@imp/components/filter_box';
import { type PageSearchTag, isPlainEscape, isValidSourceView, registerPageSearch } from '@imp/components/omnibox_search';
import type { ImpTabs } from '@imp/components/tabs';
import { attachDrivable } from '@imp/core/drivable';
import { isEditableElement } from '@imp/core/focus';
import { formatCount } from '@imp/core/format';
import { effect, signal, untrack } from '@imp/core/reactive';
import type { WidgetContext } from '@imp/core/widgets';
import { acquireViewsHub, scheduleViewsCatalogWarm } from './views_api.js';

export { scheduleViewsCatalogWarm as warm };
import type { DashboardPanelHandle } from './views_dashboard.js';
import {
  createViewsActionRunner,
  el,
  ensureViewsComponents,
  mkBadge,
  mkButton,
  mkIcon,
  mkStateCard,
  safeIconName,
  setAttr,
  setBoolAttr,
  setBtnLabel,
  setText,
  syncChildren,
} from './views_dom.js';
import {
  DEFAULT_WORKSPACE_ID,
  ERR_OFFLINE_ONE_WAY,
  type ViewOriginFilter,
  type ViewStatusFilter,
  type ViewsFilterState,
  applyViewsFilterShortcut,
  buildOpenPageIntent,
  buildViewsFilterShortcuts,
  classRowSig,
  describeNavBadge,
  describeNavPinOverride,
  describeOriginBadge,
  filterClasses,
  formatErrorMessage,
  formatViewsFilterQuery,
  isAbortError,
  isClassDeletable,
  isClassTainted,
  isLiveInstance,
  isPageBackedClass,
  isProjectedPageInstance,
  isValidPageSlug,
  pageDefaultsStorageKey,
  parseViewsFilterQuery,
  resolveViewsFilterParams,
} from './views_model.js';
import type {
  JsonObject,
  ViewClassRecord,
  ViewInstanceRecord,
  ViewsCatalogTab,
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
const OFFLINE_TITLE = 'Unavailable offline';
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
  let lastParamSig = filterSig(origin, status, filterText);
  let lastSearchSig = '';
  let lastSearchClasses: readonly ViewClassRecord[] | null = null;
  let shortcutsOpen = false;
  const searchVersion = signal(0);
  const searchActive = signal(Boolean(filterText || origin !== 'all' || status !== 'active'));
  let selectedId = typeof p0['view_id'] === 'string' ? p0['view_id'].trim() : '';
  let workspaceId = typeof p0['workspace'] === 'string' && p0['workspace'].trim() ? p0['workspace'].trim() : DEFAULT_WORKSPACE_ID;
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

  const prefetch = (loader: () => Promise<unknown>): void => {
    if (!hub.isOffline()) void loader().catch(() => undefined);
  };
  let openingDialog = false;
  const withDialogs = (fn: (mod: typeof import('./views_dialogs.js')) => void): void => {
    if (ctx.signal.aborted) return;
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
      workspaceId,
      ...(returnFocus && { returnFocus }),
      getChannel: () => host?.getChannel?.() || new URLSearchParams(doc.defaultView?.location.search ?? '').get('channel') || undefined,
      getSourceView: () => { const raw = host?.view?.peek() ?? ctx.params.peek()['view']; return isValidSourceView(raw) ? raw : undefined; },
      onSaved: (rec) => navigate({ view: 'views', view_id: rec.class.id }),
    }));
  };

  tabs.addEventListener('pointerdown', (ev) => {
    const t = (ev.target as Element | null)?.closest?.('[role="tab"]');
    if (t && t.getAttribute('data-tab-id') === 'dashboard') {
      prefetch(loadDashboard);
    }
  }, { signal: ctx.signal });

  const newBtn: ImpButton = mkButton(doc, '', {
    variant: 'primary',
    icon: 'plus',
    ariaLabel: 'New view',
    action: 'new-class',
    iconOnly: true,
    title: 'New view',
    onAction: () => openNewClass(newBtn),
  });
  const prefetchDialogs = (): void => prefetch(loadDialogs);
  const refreshViews = (): void => { void hub.refresh({ force: true }); };
  setAttr(newBtn, 'aria-haspopup', 'dialog');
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
  const banners = el(doc, 'div', 'vw-banners');
  banners.append(offBanner, errBanner); banners.hidden = true;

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
    const activeNow = Boolean(query || filterText || origin !== 'all' || status !== 'active' || (tab === 'dashboard' && dashPanel?.hasActiveFilter()));
    if (searchActive.peek() !== activeNow) searchActive.value = activeNow;
  };
  const clearAllFilters = (): void => {
    if (tab === 'dashboard') dashPanel?.clearFilters();
    if (query || filterText || origin !== 'all' || status !== 'active') clearFilters();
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

  const listEl = el(doc, 'div', 'vw-list');
  listEl.dataset['part'] = 'catalog-list';
  listEl.setAttribute('role', 'list');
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

  const rows = new Map<string, RowEntry>();

  const makeRow = (rec: ViewClassRecord): RowEntry => {
    const row = el(doc, 'div', 'vw-row'), mainBtn = Object.assign(el(doc, 'button', 'vw-row-main'), { type: 'button' as const });
    row.setAttribute('role', 'listitem'); row.dataset['classId'] = rec.class.id; mainBtn.dataset['action'] = 'select-class';
    const sig = { signal: ctx.signal };
    mainBtn.addEventListener('pointerdown', () => prefetch(loadHost), sig);
    mainBtn.addEventListener('click', () => navigate({ view: 'views', view_id: entry.rec.class.id }), sig);
    const iconWrap = el(doc, 'span', 'vw-row-icon'), textCol = el(doc, 'span', 'vw-row-text');
    const titleEl = el(doc, 'span', 'vw-row-title'), metaEl = el(doc, 'span', 'vw-row-meta');
    const statusEl = mkBadge(doc, ''); statusEl.className = 'vw-row-status'; statusEl.hidden = true;
    textCol.append(titleEl, metaEl); mainBtn.append(iconWrap, textCol, statusEl);

    const pinBtn = mkButton(doc, '', {
      variant: 'ghost', icon: 'pin', ariaLabel: `Pin ${rec.class.title} to nav`, action: 'toggle-page-nav',
      onAction: () => {
        const pid = entry.navPageId;
        if (!pid) return;
        const nextPin = !entry.navPinned;
        if (host?.nav) {
          const res = host.nav.setPinned(pid, nextPin);
          if (res.reason === 'unknown' && entry.navPromo && host.refreshPages) {
            const nav = host.nav;
            void host.refreshPages().then(() => { if (!ctx.signal.aborted) nav.setPinned(pid, nextPin); }, () => {});
          }
          return;
        }
        const promo = entry.navPromo;
        if (!promo) return;
        const nextNav = nextPin ? 'primary' : 'none';
        void runner.run(`nav:${promo.instance.id}`, `Updating ${pid}\u2026`, async () => {
          const r = (await hub.api.moveInstance({
            instance_id: promo.instance.id, expected_version: promo.node_version,
            surface: 'page', page_slug: pid, page_nav: nextNav,
          }, ctx.signal)).record;
          hub.upsertInstance(r); await host?.refreshPages?.().catch(() => {});
          return { value: r, toast: { tone: 'ok', message: `${nextPin ? 'Pinned' : 'Unpinned'} ${pid}` } };
        });
      },
    });
    const openBtn = mkButton(doc, '', {
      variant: 'ghost', icon: 'arrow-right', ariaLabel: `Open ${rec.class.title} view`, action: 'open-view',
      onAction: () => {
        const c = entry.rec.class, intent = buildOpenPageIntent(c, ctx.state.local<JsonObject>('persisted', pageDefaultsStorageKey(c.id), {}).peek());
        if (intent) navigate(intent);
      },
    });
    const delBtn = mkButton(doc, '', {
      variant: 'ghost', icon: 'trash', action: 'delete-class', ariaLabel: `Delete ${rec.class.title}`,
      onAction: () => withDialogs((m) => m.openDeleteClassDialog({
        doc, hub, signal: ctx.signal, target: entry.rec,
        onDeleted: (cid) => {
          void host?.refreshPages?.().catch(() => {});
          if (selectedId === cid || selectedId === entry.rec.class.slug) navigate({ view: 'views', view_id: null, section: null });
        },
      })),
    });
    delBtn.addEventListener('pointerdown', () => prefetch(loadDialogs), sig);
    const restoreBtn = mkButton(doc, 'Restore', {
      action: 'restore-class',
      onAction: () => {
        const c = entry.rec.class;
        void runner.run(`restore:${c.id}`, `Restoring ${c.slug}\u2026`, async () => {
          const r = await hub.api.restoreClass(c.id, entry.rec.node_version, ctx.signal);
          hub.upsertClass(r.record); void host?.refreshPages?.().catch(() => {});
          return { value: r, toast: { tone: 'ok', message: `Restored ${r.record.class.slug}` } };
        });
      },
    });
    const actions = el(doc, 'div', 'vw-row-actions');
    actions.append(pinBtn, openBtn, restoreBtn, delBtn); row.append(mainBtn, actions);
    const entry: RowEntry = {
      el: row, mainBtn, iconWrap, titleEl, metaEl, statusEl, pinBtn, openBtn, delBtn, restoreBtn,
      rec, navPageId: '', navPinned: false, navPromo: null, sig: '',
    };
    return entry;
  };

  const ensureDashboard = (): void => {
    if (dashPanel) { dashPanel.setSelectedId(selectedId); dashPanel.setWorkspaceId(workspaceId); return; }
    if (dashLoading) return;
    dashLoading = true;
    if (!dashPane.firstChild) { const sk = doc.createElement('imp-skeleton'); sk.setAttribute('lines', '4'); sk.setAttribute('delay', '120'); syncChildren(dashPane, [sk]); }
    void loadDashboard().then((m) => {
      dashLoading = false;
      if (ctx.signal.aborted || dashPanel) return;
      dashPanel = m.createDashboardPanel({
        doc, hub, state: ctx.state, ...(host && { host }), signal: ctx.signal, scopeId: `${ctx.paneId}:dash`, workspaceId,
        onSelect: (id) => navigate({ view: 'views', tab: 'dashboard', view_id: id }),
        onOpenCatalog: () => { tab = 'catalog'; navigate({ view: 'views', tab: 'catalog' }, true); render(); },
        onFilterChange: syncSearchActive,
      });
      syncChildren(dashPane, [dashPanel.el]); dashPanel.setSelectedId(selectedId); dashPanel.setWorkspaceId(workspaceId); syncSearchActive(); drv.bumpEpoch();
    }).catch((err: unknown) => {
      dashLoading = false;
      if (ctx.signal.aborted || isAbortError(err)) return;
      syncChildren(dashPane, [mkStateCard(doc, 'error', 'Dashboard error', formatErrorMessage(err), [
        mkButton(doc, 'Retry', { action: 'retry-dashboard', onAction: () => { syncChildren(dashPane, []); ensureDashboard(); } }),
      ])]);
      drv.bumpEpoch();
    });
  };

  let lastSnap: unknown = null;
  const render = (): void => {
    if (ctx.signal.aborted) return;
    const snap = hub.snapshot.peek();
    lastSnap = snap;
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
    banners.hidden = offBanner.hidden && errBanner.hidden;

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
      ensureDashboard();
      drv.bumpEpoch();
      return;
    }

    const counts = new Map<string, number>();
    const promoByClass = new Map<string, ViewInstanceRecord>();
    for (const r of liveInstances) {
      counts.set(r.instance.class_id, (counts.get(r.instance.class_id) ?? 0) + 1);
      const slug = r.instance.placement.page_slug;
      if (r.instance.surface === 'page' && slug && isValidPageSlug(slug) && !isProjectedPageInstance(r, classById.get(r.instance.class_id)) && !promoByClass.has(r.instance.class_id)) {
        promoByClass.set(r.instance.class_id, r);
      }
    }
    const navHost = host?.nav;
    const pinnedSet = navHost ? new Set(navHost.pinned.peek()) : null;
    const canUnpin = navHost ? navHost.canUnpin.peek() : true;
    const filtered = filterClasses(snap.classes, { q: filterText, origin, status });
    const keep = new Set(filtered.map((r) => r.class.id));
    for (const id of rows.keys()) {
      if (!keep.has(id)) rows.delete(id);
    }

    if (filtered.length === 0) {
      listEl.hidden = true;
      syncChildren(listEl, []);
      emptyEl.hidden = false;
      const k = !snap.hydrated
        ? (snap.loading ? 'l' : snap.offline ? 'o' : snap.error ? `e:${snap.error}` : '')
        : '';
      const nextKey = k || (query.trim() || origin !== 'all' || status !== 'active' ? 'f' : `n:${+snap.offline}`);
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
          b.addEventListener('pointerdown', () => prefetch(loadDialogs), { signal: ctx.signal });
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
    const nextEls: HTMLElement[] = [];
    for (const rec of filtered) {
      const c = rec.class;
      const cnt = counts.get(c.id) ?? 0;
      const isSel = selectedId === c.id || selectedId === c.slug;
      const alive = c.lifecycle !== 'trashed' && c.lifecycle !== 'deleted';
      const promo = alive && !c.page ? (promoByClass.get(c.id) ?? null) : null;
      const navPageId = !alive
        ? ''
        : c.page
          ? (navHost ? c.page.page_id.trim() : '')
          : (promo?.instance.placement.page_slug ?? '');
      const navPinned = navPageId
        ? (pinnedSet ? pinnedSet.has(navPageId) : (promo?.instance.placement.page_nav ?? 'none') !== 'none')
        : false;
      const pinLocked = Boolean(navPageId && navPinned && !canUnpin);
      const pinDisabled = pinLocked || Boolean(promo && snap.offline);
      const navSig = navPageId ? `${navPageId}:${+navPinned}:${+pinDisabled}:${+pinLocked}:${promo ? 1 : 0}` : '';
      const sig = classRowSig(rec, cnt, isSel, snap.offline, navSig);
      let entry = rows.get(c.id);
      if (!entry) {
        entry = makeRow(rec);
        rows.set(c.id, entry);
      }
      entry.rec = rec;
      entry.navPageId = navPageId;
      entry.navPinned = navPinned;
      entry.navPromo = promo;
      if (entry.sig !== sig) {
        entry.sig = sig;
        setAttr(entry.el, 'data-selected', isSel ? 'true' : null);
        setAttr(entry.mainBtn, 'aria-current', isSel ? 'true' : null);
        syncChildren(entry.iconWrap, [mkIcon(doc, safeIconName(c.icon), 'md')]);
        setText(entry.titleEl, c.title);
        setAttr(entry.mainBtn, 'title', c.description ? `${c.title} — ${c.description}` : c.title);
        const origB = describeOriginBadge(c.origin), navB = describeNavBadge(c.page?.nav);
        const navOv = c.page && pinnedSet ? describeNavPinOverride(c.page.nav, navPinned) : null;
        const meta: string[] = [origB.label];
        if (navB) meta.push(navB.label);
        if (navOv) meta.push(navOv);
        if ((!c.page && cnt > 0) || cnt > 1) meta.push(`${formatCount(cnt)} placed`);
        const flags: Array<readonly [string, BadgeTone]> = [];
        if (c.lifecycle !== 'active') flags.push([c.lifecycle, c.lifecycle === 'trashed' ? 'danger' : 'warn']);
        if (isClassTainted(c)) flags.push(['tainted', 'warn']);
        if (c.staged_version !== undefined) flags.push([`staged v${c.staged_version}`, 'warn']);
        const [primary, ...rest] = flags;
        for (const [lbl] of rest) meta.push(lbl);
        setText(entry.metaEl, meta.join(' \u00b7 '));
        entry.statusEl.hidden = !primary;
        if (primary) { entry.statusEl.tone = primary[1]; setText(entry.statusEl, primary[0]); }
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
          const pinTitle = pinLocked ? 'Keep at least one view pinned' : (promo && snap.offline ? OFFLINE_TITLE : pinLabel);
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
      nextEls.push(entry.el);
    }
    syncChildren(listEl, nextEls);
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
    workspaceId = typeof p['workspace'] === 'string' ? (p['workspace'].trim() || DEFAULT_WORKSPACE_ID) : DEFAULT_WORKSPACE_ID;
    render();
    // Restore focus to the previously selected catalog row when detail closes.
    if (prevSel && !selectedId && tab === 'catalog') {
      const target = rows.get(prevSel) ?? [...rows.values()].find((r) => r.rec.class.slug === prevSel);
      target?.mainBtn.focus({ preventScroll: true });
    }
  };

  win?.addEventListener('resize', () => {
    const nextMobile = win.innerWidth < MOBILE_VIEWS_BP_PX;
    if (nextMobile === isMobile) return;
    isMobile = nextMobile;
    if (selectedId) syncTopbar();
  }, { passive: true, signal: ctx.signal });
  const unsubParams = ctx.params.subscribe(applyParams);
  let lastPin: unknown = null, lastCanUnpin: unknown = null;
  const stopSnap = effect(() => {
    const s = hub.snapshot.value, p = host?.nav?.pinned.value, u = host?.nav?.canUnpin.value;
    if (s === lastSnap && p === lastPin && u === lastCanUnpin) return;
    lastPin = p; lastCanUnpin = u;
    untrack(render);
  });
  const stopOv = effect(() => {
    void hub.overlayRev.value;
    if (inViews && doc.visibilityState !== 'hidden' && !page.closest?.('[hidden], [inert]') && hub.snapshot.peek() !== lastSnap) {
      untrack(render);
    }
  }, { lane: 'P0' });

  ctx.signal.addEventListener('abort', () => {
    unsubParams();
    stopSnap();
    stopOv();
    cancelQTimer();
    dashPanel?.dispose();
    rows.clear();
    page.remove();
  }, { once: true });
}
