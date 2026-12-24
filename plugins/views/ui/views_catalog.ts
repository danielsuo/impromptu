// plugins/views/ui/views_catalog.ts — Primary `views.catalog` widget (`/?view=views`):
// View Class gallery, filters, lifecycle actions, offline IDB banner, and keep-alive Dashboard tab.

import type { ImpButton } from '@imp/components/button';
import type { SelectOption } from '@imp/components/select';
import type { ImpTabs } from '@imp/components/tabs';
import { toast } from '@imp/components/toast';
import { attachDrivable } from '@imp/core/drivable';
import { isEditableElement } from '@imp/core/focus';
import { formatCount } from '@imp/core/format';
import { effect } from '@imp/core/reactive';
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
  mkInput,
  mkSelect,
  mkStateCard,
  safeIconName,
  setAttr,
  setBoolAttr,
  setText,
  syncChildren,
  syncSelect,
} from './views_dom.js';
import {
  DEFAULT_WORKSPACE_ID,
  ERR_OFFLINE_ONE_WAY,
  MAX_VIEW_SOURCES,
  classRowSig,
  countViewSources,
  filterClasses,
  formatErrorMessage,
  isAbortError,
  isClassDeletable,
  isClassTainted,
  isLiveInstance,
} from './views_model.js';
import type {
  JsonObject,
  ViewClassLifecycle,
  ViewClassRecord,
  ViewOrigin,
  ViewsCatalogTab,
  ViewsWidgetHost,
} from './views_types.js';

const ORIGIN_OPTS: readonly SelectOption[] = [
  { value: 'all', label: 'All origins' },
  { value: 'user', label: 'User' },
  { value: 'builtin', label: 'Built-in' },
  { value: 'plugin', label: 'Plugin' },
  { value: 'workspace_repo', label: 'Repo (Ring 3b)' },
];

const STATUS_OPTS: readonly SelectOption[] = [
  { value: 'active', label: 'Active' },
  { value: 'all', label: 'All states' },
  { value: 'deprecated', label: 'Deprecated' },
  { value: 'trashed', label: 'Trashed' },
];

interface RowEntry {
  readonly el: HTMLElement;
  readonly mainBtn: HTMLButtonElement;
  readonly iconWrap: HTMLSpanElement;
  readonly titleEl: HTMLSpanElement;
  readonly slugEl: HTMLSpanElement;
  readonly descEl: HTMLSpanElement;
  readonly badgesEl: HTMLDivElement;
  readonly addBtn: ImpButton;
  readonly delBtn: ImpButton;
  readonly restoreBtn: ImpButton;
  rec: ViewClassRecord;
  sig: string;
}

let dialogsModP: Promise<typeof import('./views_dialogs.js')> | null = null;
let dashModP: Promise<typeof import('./views_dashboard.js')> | null = null;
let hostModP: Promise<typeof import('./views_host.js')> | null = null;

const loadDialogs = (): Promise<typeof import('./views_dialogs.js')> =>
  (dialogsModP ??= import('./views_dialogs.js').catch((err: unknown) => { dialogsModP = null; throw err; }));
const loadDashboard = (): Promise<typeof import('./views_dashboard.js')> =>
  (dashModP ??= import('./views_dashboard.js').catch((err: unknown) => { dashModP = null; throw err; }));
const loadHost = (): Promise<typeof import('./views_host.js')> =>
  (hostModP ??= import('./views_host.js').catch((err: unknown) => { hostModP = null; throw err; }));

const parseTab = (v: unknown): ViewsCatalogTab => (v === 'dashboard' ? 'dashboard' : 'catalog');
const parseOrigin = (v: unknown): 'all' | ViewOrigin =>
  v === 'user' || v === 'builtin' || v === 'plugin' || v === 'workspace_repo' ? v : 'all';
const parseStatus = (v: unknown): 'all' | ViewClassLifecycle =>
  v === 'all' || v === 'deprecated' || v === 'trashed' || v === 'active' ? v : 'active';

export function mountViewsCatalog(root: HTMLElement, ctx: WidgetContext, host?: ViewsWidgetHost): void {
  ensureViewsComponents();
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
  let tab: ViewsCatalogTab = parseTab(p0['tab']);
  let origin: 'all' | ViewOrigin = parseOrigin(p0['origin']);
  let status: 'all' | ViewClassLifecycle = parseStatus(p0['status']);
  let query = typeof p0['q'] === 'string' ? p0['q'] : '';
  let selectedId = typeof p0['view_id'] === 'string' ? p0['view_id'].trim() : '';
  let workspaceId = typeof p0['workspace'] === 'string' && p0['workspace'].trim() ? p0['workspace'].trim() : DEFAULT_WORKSPACE_ID;

  const page = el(doc, 'section', 'vw-root vw-catalog');
  page.dataset['widget'] = 'views.catalog';
  page.setAttribute('aria-label', 'Views');

  const header = el(doc, 'header', 'vw-header');
  const tabs = doc.createElement('imp-tabs') as ImpTabs;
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
    if (openingDialog || ctx.signal.aborted) return;
    openingDialog = true;
    void loadDialogs().then((mod) => {
      openingDialog = false;
      if (!ctx.signal.aborted) fn(mod);
    }).catch((err: unknown) => {
      openingDialog = false;
      if (!ctx.signal.aborted && !isAbortError(err)) {
        toast({ document: doc, tone: 'danger', message: formatErrorMessage(err) });
      }
    });
  };
  const openNewClass = (): void => withDialogs((mod) => mod.openClassEditorDialog({
    doc,
    hub,
    signal: ctx.signal,
    onSaved: (rec) => navigate({ view: 'views', view_id: rec.class.id }),
  }));

  tabs.addEventListener('pointerdown', (ev) => {
    const t = (ev.target as Element | null)?.closest?.('[role="tab"]');
    if (t && t.getAttribute('data-tab-id') === 'dashboard') {
      prefetch(loadDashboard);
    }
  }, { signal: ctx.signal });

  const newBtn = mkButton(doc, 'New view', {
    variant: 'primary',
    icon: 'plus',
    action: 'new-class',
    onAction: openNewClass,
  });
  newBtn.addEventListener('pointerdown', () => prefetch(loadDialogs), { signal: ctx.signal });
  const refreshBtn = mkButton(doc, '', {
    variant: 'ghost',
    icon: 'refresh-cw',
    iconOnly: true,
    ariaLabel: 'Refresh views',
    action: 'refresh-views',
    onAction: () => { void hub.refresh({ force: true }); },
  });
  const headActs = el(doc, 'div', 'vw-row-actions');
  headActs.append(refreshBtn, newBtn);
  header.append(tabs, headActs);

  const offBanner = doc.createElement('imp-callout');
  offBanner.setAttribute('tone', 'warn');
  offBanner.dataset['part'] = 'offline-banner';
  const offText = el(doc, 'span');
  offBanner.appendChild(offText);
  offBanner.hidden = true;

  const errBanner = doc.createElement('imp-callout');
  errBanner.setAttribute('tone', 'danger');
  errBanner.setAttribute('title', 'Unable to refresh views');
  errBanner.dataset['part'] = 'error-banner';
  const errText = el(doc, 'span');
  errBanner.appendChild(errText);
  errBanner.hidden = true;

  const banners = el(doc, 'div', 'vw-banners');
  banners.append(offBanner, errBanner);
  banners.hidden = true;

  const scroller = el(doc, 'div', 'vw-scroll');
  const catalogPane = el(doc, 'div', 'vw-pane');
  catalogPane.dataset['part'] = 'catalog-pane';

  const filterBar = el(doc, 'div', 'vw-filter-bar');
  const searchInp = mkInput(doc, {
    label: 'Filter views',
    part: 'catalog-search',
    value: query,
    placeholder: 'Filter by title, slug, or paradigm…',
  });
  searchInp.setAttribute('clearable', '');
  searchInp.className = 'vw-search';
  const searchIc = mkIcon(doc, 'search', 'sm');
  searchIc.setAttribute('data-slot', 'leading');
  searchInp.appendChild(searchIc);
  let qTimer: ReturnType<typeof setTimeout> | null = null;
  searchInp.addEventListener('imp-input', () => {
    query = searchInp.value;
    render();
    if (qTimer !== null) clearTimeout(qTimer);
    qTimer = setTimeout(() => {
      qTimer = null;
      if (!ctx.signal.aborted) navigate({ view: 'views', q: query || null }, true);
    }, 150);
  }, { signal: ctx.signal });

  const originSel = mkSelect(doc, 'Filter by origin', 'catalog-origin', (v) => {
    origin = parseOrigin(v);
    navigate({ view: 'views', origin: origin === 'all' ? null : origin }, true);
    render();
  });
  const statusSel = mkSelect(doc, 'Filter by lifecycle', 'catalog-status', (v) => {
    status = parseStatus(v);
    navigate({ view: 'views', status }, true);
    render();
  });
  filterBar.append(searchInp, originSel, statusSel);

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

  scroller.append(catalogPane, dashPane);
  page.append(header, banners, scroller);
  syncChildren(root, [page]);

  const rows = new Map<string, RowEntry>();

  const makeRow = (rec: ViewClassRecord): RowEntry => {
    const row = el(doc, 'div', 'vw-row');
    row.setAttribute('role', 'listitem');
    row.dataset['classId'] = rec.class.id;

    const mainBtn = el(doc, 'button', 'vw-row-main');
    mainBtn.type = 'button';
    mainBtn.dataset['action'] = 'select-class';
    mainBtn.addEventListener('pointerdown', () => prefetch(loadHost), { signal: ctx.signal });
    mainBtn.addEventListener('click', () => {
      navigate({ view: 'views', view_id: entry.rec.class.id });
    }, { signal: ctx.signal });

    const iconWrap = el(doc, 'span', 'vw-row-icon');
    const textCol = el(doc, 'span', 'vw-row-text');
    const topLine = el(doc, 'span', 'vw-row-top');
    const titleEl = el(doc, 'span', 'vw-row-title');
    const slugEl = el(doc, 'span', 'vw-row-slug vw-mono');
    slugEl.setAttribute('translate', 'no');
    topLine.append(titleEl, slugEl);
    const descEl = el(doc, 'span', 'vw-row-desc');
    textCol.append(topLine, descEl);
    mainBtn.append(iconWrap, textCol);

    const badgesEl = el(doc, 'div', 'vw-badges');
    const leftCol = el(doc, 'div', 'vw-row-body');
    leftCol.append(mainBtn, badgesEl);

    const addBtn = mkButton(doc, 'Add', {
      icon: 'plus',
      action: 'add-instance',
      onAction: async () => {
        const c = entry.rec.class;
        await runner.run(`add:${c.id}`, `Adding ${c.title}\u2026`, async () => {
          const created = await hub.api.createInstance({
            class_id: c.id,
            workspace_id: workspaceId,
            surface: 'grid',
            order: hub.snapshot.peek().instances.filter(isLiveInstance).length,
          }, ctx.signal);
          hub.upsertInstance(created);
          return { value: created, toast: { tone: 'ok', message: `Added ${c.title} to dashboard` } };
        });
      },
    });
    const delBtn = mkButton(doc, '', {
      variant: 'ghost',
      icon: 'trash',
      iconOnly: true,
      action: 'delete-class',
      ariaLabel: `Delete ${rec.class.title}`,
      onAction: () => withDialogs((mod) => mod.openDeleteClassDialog({
        doc,
        hub,
        signal: ctx.signal,
        target: entry.rec,
        onDeleted: (cid) => {
          void host?.refreshPages?.().catch(() => undefined);
          if (selectedId === cid || selectedId === entry.rec.class.slug) {
            navigate({ view: 'views', view_id: null, section: null });
          }
        },
      })),
    });
    delBtn.addEventListener('pointerdown', () => prefetch(loadDialogs), { signal: ctx.signal });
    const restoreBtn = mkButton(doc, 'Restore', {
      action: 'restore-class',
      onAction: async () => {
        const c = entry.rec.class;
        await runner.run(`restore:${c.id}`, `Restoring ${c.slug}\u2026`, async () => {
          const r = await hub.api.restoreClass(c.id, entry.rec.node_version, ctx.signal);
          hub.upsertClass(r.record);
          void host?.refreshPages?.().catch(() => undefined);
          return { value: r, toast: { tone: 'ok', message: `Restored ${r.record.class.slug}` } };
        });
      },
    });
    const actions = el(doc, 'div', 'vw-row-actions');
    actions.append(addBtn, restoreBtn, delBtn);
    row.append(leftCol, actions);

    const entry: RowEntry = {
      el: row, mainBtn, iconWrap, titleEl, slugEl, descEl, badgesEl, addBtn, delBtn, restoreBtn,
      rec, sig: '',
    };
    return entry;
  };

  const ensureDashboard = (): void => {
    if (dashPanel) {
      dashPanel.setSelectedId(selectedId);
      dashPanel.setWorkspaceId(workspaceId);
      return;
    }
    if (dashLoading) return;
    dashLoading = true;
    if (!dashPane.firstChild) {
      const sk = doc.createElement('imp-skeleton');
      sk.setAttribute('lines', '4');
      sk.setAttribute('delay', '120');
      syncChildren(dashPane, [sk]);
    }
    void loadDashboard().then((mod) => {
      dashLoading = false;
      if (ctx.signal.aborted || dashPanel) return;
      dashPanel = mod.createDashboardPanel({
        doc,
        hub,
        state: ctx.state,
        ...(host ? { host } : {}),
        signal: ctx.signal,
        scopeId: `${ctx.paneId}:dash`,
        workspaceId,
        onSelect: (id) => navigate({ view: 'views', tab: 'dashboard', view_id: id }),
        onOpenCatalog: () => { tab = 'catalog'; navigate({ view: 'views', tab: 'catalog' }, true); render(); },
      });
      syncChildren(dashPane, [dashPanel.el]);
      dashPanel.setSelectedId(selectedId);
      dashPanel.setWorkspaceId(workspaceId);
      drv.bumpEpoch();
    }).catch((err: unknown) => {
      dashLoading = false;
      if (ctx.signal.aborted || isAbortError(err)) return;
      syncChildren(dashPane, [mkStateCard(doc, 'error', 'Failed to load Dashboard', formatErrorMessage(err), [
        mkButton(doc, 'Retry', {
          icon: 'refresh-cw',
          action: 'retry-dashboard',
          onAction: () => { syncChildren(dashPane, []); ensureDashboard(); },
        }),
      ])]);
      drv.bumpEpoch();
    });
  };

  const render = (): void => {
    if (ctx.signal.aborted) return;
    const snap = hub.snapshot.peek();
    const liveInstances = snap.instances.filter(isLiveInstance);
    const activeCount = snap.classes.filter((c) => c.class.lifecycle === 'active').length;
    const tabSig = `${activeCount}|${liveInstances.length}`;
    if (tabs.dataset['tabSig'] !== tabSig) {
      tabs.dataset['tabSig'] = tabSig;
      tabs.tabs = [
        { id: 'catalog', label: 'Catalog', badge: activeCount },
        { id: 'dashboard', label: 'Dashboard', badge: liveInstances.length },
      ];
    }
    if (tabs.value !== tab) tabs.value = tab;

    setBoolAttr(newBtn, 'disabled', snap.offline);
    setBoolAttr(refreshBtn, 'disabled', snap.offline);
    setBoolAttr(refreshBtn, 'loading', snap.loading && snap.hydrated);

    if (snap.offline) {
      offBanner.title = `Offline · ${snap.hydrated ? 'cached snapshot' : 'no cache'}`;
      setText(offText, `One-way actions such as deleting a View Class are blocked offline (${ERR_OFFLINE_ONE_WAY}).`);
      offBanner.hidden = false;
    } else if (snap.stale && snap.hydrated && snap.error) {
      offBanner.title = 'Showing cached snapshot';
      setText(offText, 'Showing the last cached Views state until refresh succeeds.');
      offBanner.hidden = false;
    } else {
      offBanner.hidden = true;
    }
    if (snap.error && snap.hydrated) {
      setText(errText, snap.error);
      errBanner.hidden = false;
    } else {
      errBanner.hidden = true;
    }
    banners.hidden = offBanner.hidden && errBanner.hidden;

    catalogPane.hidden = tab !== 'catalog';
    dashPane.hidden = tab !== 'dashboard';
    if (tab === 'dashboard') {
      ensureDashboard();
      drv.bumpEpoch();
      return;
    }

    // Preserve active typing inside the filter input across SSE refreshes.
    const activeEl = doc.activeElement;
    if (!(activeEl && searchInp.contains(activeEl) && isEditableElement(activeEl)) && searchInp.value !== query) {
      searchInp.value = query;
    }
    if (!originSel.hasAttribute('open')) syncSelect(originSel, ORIGIN_OPTS, origin);
    if (!statusSel.hasAttribute('open')) syncSelect(statusSel, STATUS_OPTS, status);

    const counts = new Map<string, number>();
    for (const r of liveInstances) {
      counts.set(r.instance.class_id, (counts.get(r.instance.class_id) ?? 0) + 1);
    }
    const filtered = filterClasses(snap.classes, { q: query, origin, status });
    const keep = new Set(filtered.map((r) => r.class.id));
    for (const id of rows.keys()) {
      if (!keep.has(id)) rows.delete(id);
    }

    if (filtered.length === 0) {
      listEl.hidden = true;
      syncChildren(listEl, []);
      emptyEl.hidden = false;
      const isFiltered = Boolean(query.trim() || origin !== 'all' || status !== 'active');
      const nextEmptyKey = snap.loading && !snap.hydrated
        ? 'loading'
        : snap.offline && !snap.hydrated
          ? 'offline'
          : snap.error && !snap.hydrated
            ? `error:${snap.error}`
            : isFiltered
              ? 'filtered'
              : `empty:${snap.offline ? 1 : 0}`;
      if (emptyKey !== nextEmptyKey) {
        emptyKey = nextEmptyKey;
        if (snap.loading && !snap.hydrated) {
          const sk = doc.createElement('imp-skeleton');
          sk.setAttribute('lines', '5');
          sk.setAttribute('delay', '120');
          syncChildren(emptyEl, [sk]);
        } else if (snap.offline && !snap.hydrated) {
          syncChildren(emptyEl, [mkStateCard(doc, 'offline', 'Views unavailable offline', 'No cached View Classes are stored in this browser yet.')]);
        } else if (snap.error && !snap.hydrated) {
          syncChildren(emptyEl, [mkStateCard(doc, 'error', 'Failed to load Views', snap.error, [
            mkButton(doc, 'Retry', { icon: 'refresh-cw', action: 'retry-catalog', onAction: () => { void hub.refresh({ force: true }); } }),
          ])]);
        } else if (isFiltered) {
          syncChildren(emptyEl, [mkStateCard(doc, 'empty', 'No matching views', 'Adjust or clear the active filters to see registered View Classes.', [
            mkButton(doc, 'Clear filters', {
              action: 'clear-filters',
              onAction: () => {
                query = ''; origin = 'all'; status = 'active';
                searchInp.value = '';
                navigate({ view: 'views', q: null, origin: null, status: 'active' }, true);
                render();
              },
            }),
          ])]);
        } else {
          const emptyNewBtn = mkButton(doc, 'New view', {
            variant: 'primary',
            icon: 'plus',
            action: 'empty-new-class',
            disabled: snap.offline,
            onAction: openNewClass,
          });
          emptyNewBtn.addEventListener('pointerdown', () => prefetch(loadDialogs), { signal: ctx.signal });
          syncChildren(emptyEl, [mkStateCard(doc, 'empty', 'No View Classes yet', 'Create a versioned declarative, Markdown, or sandboxed frame view to get started.', [
            emptyNewBtn,
          ])]);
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
      const sig = classRowSig(rec, cnt, isSel, snap.offline);
      let entry = rows.get(c.id);
      if (!entry) {
        entry = makeRow(rec);
        rows.set(c.id, entry);
      }
      entry.rec = rec;
      if (entry.sig !== sig) {
        entry.sig = sig;
        setAttr(entry.el, 'data-selected', isSel ? 'true' : null);
        setAttr(entry.mainBtn, 'aria-current', isSel ? 'true' : null);
        syncChildren(entry.iconWrap, [mkIcon(doc, safeIconName(c.icon), 'md')]);
        setText(entry.titleEl, c.title);
        setText(entry.slugEl, c.slug);
        setText(entry.descEl, c.description);
        entry.descEl.hidden = !c.description;

        const bs: HTMLElement[] = [
          mkBadge(doc, c.paradigm, 'neutral', 'outline'),
          mkBadge(doc, `v${c.class_version}`, 'neutral'),
          mkBadge(doc, `${formatCount(cnt)} placed`, cnt > 0 ? 'accent' : 'neutral', 'soft'),
        ];
        if (c.paradigm === 'imp.view@1') bs.push(mkBadge(doc, `${countViewSources(c.spec)}/${MAX_VIEW_SOURCES} src`, 'neutral', 'outline'));
        if (c.staged_version !== undefined) bs.push(mkBadge(doc, `staged v${c.staged_version}`, 'warn'));
        if (isClassTainted(c)) bs.push(mkBadge(doc, 'tainted', 'warn'));
        if (c.lifecycle !== 'active') bs.push(mkBadge(doc, c.lifecycle, c.lifecycle === 'trashed' ? 'danger' : 'warn'));
        syncChildren(entry.badgesEl, bs);

        const isTrashed = c.lifecycle === 'trashed';
        const deletable = isClassDeletable(c);
        entry.addBtn.hidden = isTrashed || c.lifecycle === 'deleted';
        setBoolAttr(entry.addBtn, 'disabled', snap.offline);
        setAttr(entry.addBtn, 'aria-label', `Add ${c.title} to dashboard`);
        entry.restoreBtn.hidden = !isTrashed;
        setBoolAttr(entry.restoreBtn, 'disabled', snap.offline);
        entry.delBtn.hidden = !deletable;
        setBoolAttr(entry.delBtn, 'disabled', snap.offline);
        setAttr(entry.delBtn, 'aria-label', `Delete ${c.title}`);
        setAttr(entry.delBtn, 'title', snap.offline ? `${ERR_OFFLINE_ONE_WAY}: reconnect to delete a View Class` : `Delete ${c.title}`);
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
      {
        id: 'views.set_tab',
        title: 'Switch Views tab',
        description: 'Switch between catalog and dashboard tabs.',
        door: 'read',
        capabilities: ['ui.navigate'],
        run: (args) => {
          tab = parseTab(args['tab']);
          navigate({ view: 'views', tab }, true);
          render();
          return tab;
        },
      },
      {
        id: 'views.select',
        title: 'Select view',
        description: 'Open a View Class or Instance in the detail host.',
        door: 'read',
        capabilities: ['ui.navigate'],
        run: (args) => {
          const id = typeof args['view_id'] === 'string' ? args['view_id'].trim() : '';
          navigate({ view: 'views', view_id: id || null });
          return id;
        },
      },
      {
        id: 'views.refresh',
        title: 'Refresh views',
        description: 'Reload View Classes and Instances from the server.',
        door: 'read',
        capabilities: ['ui.read'],
        run: async () => { await hub.refresh({ force: true }); return true; },
      },
    ],
  }, { signal: ctx.signal });

  const applyParams = (p: JsonObject): void => {
    const prevSel = selectedId;
    tab = parseTab(p['tab']);
    origin = parseOrigin(p['origin']);
    status = parseStatus(p['status']);
    const ae = doc.activeElement;
    if (!(ae && searchInp.contains(ae) && isEditableElement(ae))) {
      query = typeof p['q'] === 'string' ? p['q'] : '';
    }
    selectedId = typeof p['view_id'] === 'string' ? p['view_id'].trim() : '';
    if (typeof p['workspace'] === 'string') workspaceId = p['workspace'].trim() || DEFAULT_WORKSPACE_ID;
    render();
    // Restore focus to the previously selected catalog row when detail closes.
    if (prevSel && !selectedId && tab === 'catalog') {
      const target = rows.get(prevSel) ?? [...rows.values()].find((r) => r.rec.class.slug === prevSel);
      target?.mainBtn.focus({ preventScroll: true });
    }
  };

  const unsubParams = ctx.params.subscribe(applyParams);
  const stopSnap = effect(() => {
    void hub.snapshot.value;
    render();
  });

  ctx.signal.addEventListener('abort', () => {
    unsubParams();
    stopSnap();
    if (qTimer !== null) clearTimeout(qTimer);
    dashPanel?.dispose();
    rows.clear();
    page.remove();
  }, { once: true });
}
