// plugins/views/ui/views_dashboard.ts — Multi-instance responsive dashboard (`views.dashboard`)
// with isolated PerTierLayoutDeltas move/resize/reorder, MAX_VIEW_SOURCES = 8 per view (OD-6(B)),
// keyboard Alt+Arrow + touch-safe controls, and soft-close instance removal with Undo.

import type { ImpBadge } from '@imp/components/badge';
import type { ImpButton } from '@imp/components/button';
import { type ImpGrid, defineGrid } from '@imp/components/grid';
import { registerPageSearch } from '@imp/components/omnibox_search';
import type { SelectOption } from '@imp/components/select';
import { resolveViewportTier } from '@imp/core/layout';
import type { UiState } from '@imp/core/mount';
import { effect, signal, untrack } from '@imp/core/reactive';
import type { WidgetContext } from '@imp/core/widgets';
import { type ViewsHub, acquireViewsHub } from './views_api.js';
import { addDashboardInstance, openMoveInstanceDialog } from './views_dialogs.js';
import {
  createViewsActionRunner,
  el,
  ensureViewsComponents,
  mkBadge,
  mkButton,
  mkSelect,
  mkStateCard,
  setAttr,
  setBoolAttr,
  setBtnLabel,
  setText,
  syncChildren,
  syncSelect,
} from './views_dom.js';
import { type ViewSurfaceHandle, createViewSurface, restoreInstance, softCloseInstance } from './views_host.js';
import {
  DEFAULT_WORKBENCH_ID,
  MAX_VIEW_SOURCES,
  TIER_COLUMNS,
  VIEW_SURFACES,
  buildReorderMoves,
  countViewSources,
  filterDashboardInstances,
  isAbortError,
  isClassInstantiable,
  isPendingInstance,
  isProjectedPageInstance,
  resolveTierPlacement,
  sortInstancesForTier,
} from './views_model.js';
import type {
  ViewClassRecord,
  ViewInstanceRecord,
  ViewSurface,
  ViewportTier,
  ViewsWidgetHost,
} from './views_types.js';

const MIN_TILE_COL_PX = 240;
const SURFACE_FILTER_OPTS: readonly SelectOption[] = [
  { value: 'grid', label: 'Grid' },
  { value: 'all', label: 'All' },
  ...VIEW_SURFACES.filter((s) => s !== 'grid').map((s) => ({ value: s, label: s[0]!.toUpperCase() + s.slice(1) })),
];

interface TileEntry {
  readonly el: HTMLElement;
  readonly titleBtn: HTMLButtonElement;
  readonly spanBadge: ImpBadge;
  readonly srcBadge: ImpBadge;
  readonly upBtn: ImpButton;
  readonly downBtn: ImpButton;
  readonly moveBtn: ImpButton;
  readonly removeBtn: ImpButton;
  readonly surface: ViewSurfaceHandle;
  rec: ViewInstanceRecord;
  cls: ViewClassRecord | undefined;
  label: string;
}

export interface DashboardPanelHandle {
  readonly el: HTMLElement;
  setSelectedId(id: string): void;
  setWorkbenchId(id: string): void;
  hasActiveFilter(): boolean;
  clearFilters(): boolean;
  dispose(): void;
}

export function createDashboardPanel(opts: {
  readonly doc: Document;
  readonly hub: ViewsHub;
  readonly state: UiState;
  readonly host?: ViewsWidgetHost;
  readonly signal: AbortSignal;
  readonly scopeId: string;
  readonly workbenchId?: string;
  readonly containerId?: string;
  readonly onSelect: (instanceId: string) => void;
  readonly onOpenCatalog?: () => void;
  readonly onFilterChange?: () => void;
}): DashboardPanelHandle {
  const { doc, hub, state, host } = opts;
  ensureViewsComponents();
  defineGrid();
  const ac = new AbortController();
  opts.signal.addEventListener('abort', () => ac.abort(), { once: true });

  const root = el(doc, 'div', 'vw-dashboard'), toolbar = el(doc, 'div', 'vw-toolbar');
  root.dataset['part'] = 'views-dashboard';
  const tierBadge = mkBadge(doc, 'wide', 'neutral', 'outline');
  tierBadge.dataset['part'] = 'tier-badge';
  tierBadge.className = 'vw-wide-only';
  let workbenchId = opts.workbenchId || DEFAULT_WORKBENCH_ID, surfaceFilter: 'grid' | 'all' | ViewSurface = 'grid';
  let addClassId = '', selectedId = '', lastClosed: { rec: ViewInstanceRecord; label: string } | null = null;
  let undoTimer: ReturnType<typeof setTimeout> | null = null, dragId: string | null = null, moving = false;
  const filterActive = signal(false);
  const surfSel = mkSelect(doc, 'Surface', 'dash-surface-filter', (v) => { surfaceFilter = v as 'grid' | 'all' | ViewSurface; render(); syncFilterActive(); });
  syncSelect(surfSel, SURFACE_FILTER_OPTS, surfaceFilter);
  const addSel = mkSelect(doc, 'View', 'dash-add-select', (v) => { addClassId = v; });
  const runner = createViewsActionRunner(doc, ac.signal, { isOffline: hub.isOffline, onConflict: () => { void hub.refresh({ force: true }); } });
  const addBtn = mkButton(doc, 'Add to dashboard', {
    action: 'dash-add-instance',
    onAction: () => {
      const cid = addClassId;
      if (!cid) return;
      const cls = hub.snapshot.peek().classes.find((c) => c.class.id === cid);
      if (!cls) return;
      const prevSurf = surfaceFilter;
      const switched = prevSurf !== 'grid' && prevSurf !== 'all' && !hub.isOffline() && isClassInstantiable(cls.class);
      if (switched) {
        surfaceFilter = 'grid';
        syncSelect(surfSel, SURFACE_FILTER_OPTS, 'grid');
        syncFilterActive();
      }
      void addDashboardInstance({
        doc, hub, cls, workbenchId, ...(opts.containerId && { containerId: opts.containerId }),
        signal: ac.signal,
        onManifestDirty: () => host?.refreshPages?.().catch(() => {}),
      }).then((r) => {
        if (!r && switched && !ac.signal.aborted && surfaceFilter === 'grid') {
          surfaceFilter = prevSurf;
          syncSelect(surfSel, SURFACE_FILTER_OPTS, prevSurf);
          render();
          syncFilterActive();
        }
      });
    },
  });
  const grp = (...kids: HTMLElement[]): HTMLDivElement => { const d = el(doc, 'div', 'vw-toolbar-group'); d.append(...kids); return d; };
  toolbar.append(grp(surfSel, tierBadge), grp(addSel, addBtn));
  const undoBar = el(doc, 'div', 'vw-undo-bar'), undoText = el(doc, 'span', 'vw-muted');
  undoBar.dataset['part'] = 'undo-banner'; setAttr(undoBar, 'role', 'status'); setAttr(undoBar, 'aria-live', 'polite'); undoBar.hidden = true;
  const undoBtn = mkButton(doc, 'Undo', {
    action: 'undo-remove-instance',
    onAction: async () => {
      if (!lastClosed) return;
      if (hub.isOffline()) { runner.warnOffline(); return; }
      const cur = lastClosed; lastClosed = null;
      if (await restoreInstance(doc, hub, cur.rec, cur.label, ac.signal, () => host?.refreshPages?.().catch(() => {}))) {
        if (undoTimer !== null) { clearTimeout(undoTimer); undoTimer = null; }
      } else if (!ac.signal.aborted && !lastClosed) { lastClosed = cur; render(); }
    },
  });
  undoBar.append(undoText, undoBtn);

  const grid = doc.createElement('imp-grid') as ImpGrid;
  grid.className = 'vw-grid';
  grid.dataset['part'] = 'dashboard-grid';
  grid.setAttribute('gap', '2');

  const emptySlot = el(doc, 'div', 'vw-empty-slot');
  emptySlot.hidden = true;
  root.append(toolbar, undoBar, emptySlot, grid);

  const tiles = new Map<string, TileEntry>();
  const hasActiveFilter = (): boolean => {
    if (surfaceFilter !== 'grid') return true;
    for (const e of tiles.values()) if (e.surface.hasActiveFilter()) return true;
    return false;
  };
  const syncFilterActive = (): void => {
    const next = hasActiveFilter();
    if (filterActive.peek() === next) return;
    filterActive.value = next;
    opts.onFilterChange?.();
  };
  const clearFilters = (): boolean => {
    let changed = false;
    for (const e of tiles.values()) if (e.surface.clearFilters()) changed = true;
    if (surfaceFilter !== 'grid') {
      surfaceFilter = 'grid';
      syncSelect(surfSel, SURFACE_FILTER_OPTS, surfaceFilter);
      render();
      changed = true;
    }
    if (changed) syncFilterActive();
    return changed;
  };
  const currentTier = (): ViewportTier => resolveViewportTier(doc.defaultView?.innerWidth ?? 1280);
  let tier: ViewportTier = currentTier();

  const syncGridColumns = (): void => {
    const maxCols = TIER_COLUMNS[tier];
    const width = root.clientWidth;
    const fit = width > 0 ? Math.max(1, Math.floor(width / MIN_TILE_COL_PX)) : maxCols;
    const cols = Math.min(maxCols, fit);
    setAttr(grid, 'columns', String(cols));
    root.dataset['tier'] = tier;
    setText(tierBadge, `tier: ${tier}`);
  };

  const visibleOrdered = (): ViewInstanceRecord[] => {
    const snap = hub.snapshot.peek();
    const list = filterDashboardInstances(snap.instances, {
      workbenchId,
      surface: surfaceFilter,
      ...(opts.containerId ? { containerId: opts.containerId } : {}),
    });
    return sortInstancesForTier(list, tier);
  };

  const reorderTo = async (instanceId: string, targetIdx: number): Promise<void> => {
    if (moving || ac.signal.aborted) return;
    if (hub.isOffline()) { runner.warnOffline('Reconnect to reorder tiles.'); return; }
    const activeTier = currentTier();
    tier = activeTier;
    const ordered = visibleOrdered();
    if (ordered.some(isPendingInstance)) return;
    const moves = buildReorderMoves(ordered, activeTier, instanceId, targetIdx);
    if (!moves.length) return;
    moving = true;
    const pending = new Map(moves.map((mv) => [
      mv.instance_id,
      hub.overlayInstance(mv.instance_id, (cur) => (cur && mv.tier_deltas
        ? {
            ...cur,
            instance: {
              ...cur.instance,
              placement: {
                ...cur.instance.placement,
                tier_deltas: { ...cur.instance.placement.tier_deltas, ...mv.tier_deltas },
              },
            },
          }
        : cur)),
    ]));
    try {
      await runner.run('reorder', 'Saving order\u2026', async () => {
        for (const mv of moves) {
          const r = (await hub.api.moveInstance(mv, ac.signal)).record, ov = pending.get(mv.instance_id);
          pending.delete(mv.instance_id);
          if (ov) ov.commit(r); else hub.upsertInstance(r);
        }
        return { value: true, toast: { tone: 'neutral', message: 'Order saved', durationMs: 2000 } };
      }, (e) => { for (const ov of pending.values()) ov.rollback(); pending.clear(); if (!isAbortError(e)) void hub.refresh({ force: true }); });
    } finally { for (const ov of pending.values()) ov.rollback(); moving = false; }
  };

  const duplicateInstance = async (e: TileEntry): Promise<void> => {
    const i = e.rec.instance;
    await runner.run(`dup:${i.id}`, `Duplicating ${e.label}\u2026`, async () => {
      const r = await hub.api.createInstance({ class_id: i.class_id, clone_from_instance_id: i.id, workbench_id: i.placement.workbench_id, surface: i.surface, order: visibleOrdered().length }, ac.signal);
      hub.upsertInstance(r);
      return { value: r, toast: { tone: 'ok', message: `Duplicated ${e.label}` } };
    });
  };

  const iconAct = (icon: 'arrow-up' | 'arrow-down' | 'settings' | 'x', action: string, ariaLabel: string, onAction: () => void): ImpButton =>
    mkButton(doc, '', { variant: 'ghost', icon, action, ariaLabel, onAction });
  const shiftTile = (id: string, delta: number): void => {
    const list = visibleOrdered(), idx = list.findIndex((r) => r.instance.id === id), next = idx + delta;
    if (idx >= 0 && next >= 0 && next < list.length) void reorderTo(id, next);
  };
  const makeTile = (rec: ViewInstanceRecord, cls: ViewClassRecord | undefined): TileEntry => {
    const id = rec.instance.id, card = el(doc, 'article', 'vw-tile');
    card.dataset['instanceId'] = id; card.draggable = true;
    const head = el(doc, 'div', 'vw-tile-head'), meta = el(doc, 'div', 'vw-tile-meta');
    const titleBtn = Object.assign(el(doc, 'button', 'vw-tile-title'), { type: 'button' as const });
    titleBtn.dataset['action'] = 'open-tile';
    titleBtn.addEventListener('click', () => { if (!isPendingInstance(entry.rec)) opts.onSelect(id); }, { signal: ac.signal });
    const spanBadge = mkBadge(doc, '1×1', 'neutral', 'outline'), srcBadge = mkBadge(doc, '', 'neutral', 'outline');
    spanBadge.dataset['part'] = 'tile-span'; spanBadge.className = 'vw-wide-only';
    srcBadge.dataset['part'] = 'tile-sources'; srcBadge.hidden = true;
    meta.append(titleBtn, spanBadge, srcBadge);
    const upBtn = iconAct('arrow-up', 'move-up', 'Move up', () => shiftTile(id, -1));
    const downBtn = iconAct('arrow-down', 'move-down', 'Move down', () => shiftTile(id, 1));
    const moveBtn = iconAct('settings', 'move-resize', 'Move or resize', () => {
      const prevSurf = entry.rec.instance.surface;
      openMoveInstanceDialog({
        doc, hub, signal: ac.signal, instance: entry.rec, title: entry.label, tier: currentTier(),
        onMoved: (mv) => { if (prevSurf === 'page' || mv.instance.surface === 'page') void host?.refreshPages?.().catch(() => {}); },
        ...(entry.cls && !entry.rec.instance.detached_snapshot && { onDuplicate: () => { void duplicateInstance(entry); } }),
      });
    });
    const removeBtn = iconAct('x', 'remove-tile', 'Remove view', () => {
      const ae = doc.activeElement;
      const list = typeof HTMLElement === 'function' && ae instanceof HTMLElement && card.contains(ae) ? visibleOrdered() : [];
      const idx = list.findIndex((r) => r.instance.id === id), fb = idx >= 0 ? (list[idx + 1] ?? list[idx - 1])?.instance.id : undefined;
      void softCloseInstance(doc, hub, entry.rec, entry.label, ac.signal, (closed) => {
        lastClosed = { rec: closed, label: entry.label };
        if (undoTimer !== null) clearTimeout(undoTimer);
        undoTimer = setTimeout(() => { lastClosed = null; render(); }, Math.max(1000, (closed.instance.soft_close_expires_ms ?? Date.now() + 30_000) - Date.now()));
        render();
      }, () => host?.refreshPages?.().catch(() => {}));
      if (fb && !tiles.has(id)) tiles.get(fb)?.titleBtn.focus({ preventScroll: true });
    });
    const actions = el(doc, 'div', 'vw-tile-actions');
    actions.append(upBtn, downBtn, moveBtn, removeBtn);
    head.append(meta, actions);
    const surface = createViewSurface({ doc, hub, state, ...(host && { host }), scopeId: `${opts.scopeId}:${id}`, compact: true, onFilterChange: syncFilterActive });
    card.append(head, surface.el);
    const sig = { signal: ac.signal };
    card.addEventListener('keydown', (ev) => {
      if (!ev.altKey || ev.ctrlKey || ev.metaKey || ev.shiftKey) return;
      const d = ev.key === 'ArrowUp' || ev.key === 'ArrowLeft' ? -1 : ev.key === 'ArrowDown' || ev.key === 'ArrowRight' ? 1 : 0;
      if (!d) return;
      const list = visibleOrdered(), idx = list.findIndex((r) => r.instance.id === id);
      if (idx >= 0 && idx + d >= 0 && idx + d < list.length) { ev.preventDefault(); void reorderTo(id, idx + d); }
    }, sig);
    card.addEventListener('dragstart', (ev) => {
      if (isProjectedPageInstance(entry.rec, entry.cls) || visibleOrdered().some(isPendingInstance)) { ev.preventDefault(); return; }
      dragId = id; card.dataset['dragging'] = 'true'; ev.dataTransfer?.setData('text/plain', id);
    }, sig);
    card.addEventListener('dragend', () => { dragId = null; delete card.dataset['dragging']; }, sig);
    card.addEventListener('dragover', (ev) => { if (dragId && dragId !== id) ev.preventDefault(); }, sig);
    card.addEventListener('drop', (ev) => {
      if (!dragId || dragId === id) return;
      ev.preventDefault();
      const idx = visibleOrdered().findIndex((r) => r.instance.id === id), src = dragId;
      dragId = null;
      if (idx >= 0) void reorderTo(src, idx);
    }, sig);
    const entry: TileEntry = { el: card, titleBtn, spanBadge, srcBadge, upBtn, downBtn, moveBtn, removeBtn, surface, rec, cls, label: id };
    return entry;
  };

  let lastSnap: unknown = null;
  const render = (): void => {
    if (ac.signal.aborted) return;
    tier = currentTier();
    syncGridColumns();
    const snap = hub.snapshot.peek();
    lastSnap = snap;
    const activeClasses = snap.classes.filter((c) => isClassInstantiable(c.class));
    const addOpts: SelectOption[] = activeClasses.map((c) => ({ value: c.class.id, label: c.class.title }));
    if (!activeClasses.some((c) => c.class.id === addClassId)) {
      addClassId = activeClasses[0]?.class.id ?? '';
    }
    if (!addSel.hasAttribute('open')) syncSelect(addSel, addOpts, addClassId);
    setBoolAttr(addSel, 'disabled', addOpts.length === 0 || snap.offline);
    setBoolAttr(addBtn, 'disabled', !addClassId || snap.offline);
    setAttr(addBtn, 'title', snap.offline ? 'Unavailable offline' : (!addClassId ? 'No views support dashboard tiles' : null));

    undoBar.hidden = !lastClosed;
    if (lastClosed) { setText(undoText, `Removed "${lastClosed.label}".`); setBoolAttr(undoBtn, 'disabled', snap.offline); }
    const ordered = visibleOrdered(), keepIds = new Set(ordered.map((r) => r.instance.id));
    for (const [id, e] of tiles) if (!keepIds.has(id)) { e.surface.dispose(); tiles.delete(id); }
    if (!ordered.length) {
      grid.hidden = true; syncChildren(grid, []); emptySlot.hidden = false;
      syncChildren(emptySlot, [
        snap.loading && !snap.hydrated ? (() => { const s = doc.createElement('imp-skeleton'); s.setAttribute('lines', '4'); return s; })()
          : snap.offline && !snap.hydrated ? mkStateCard(doc, 'offline', 'Dashboard offline', 'No cached dashboard instances.')
            : mkStateCard(doc, 'empty', 'No placed views', 'Add a view to build a dashboard.',
              opts.onOpenCatalog ? [mkButton(doc, 'Browse catalog', { action: 'open-catalog', onAction: () => opts.onOpenCatalog?.() })] : undefined),
      ]);
      return;
    }
    emptySlot.hidden = true; grid.hidden = false;
    const classById = new Map(snap.classes.map((c) => [c.class.id, c])), hasPend = ordered.some(isPendingInstance);
    syncChildren(grid, ordered.map((rec, i) => {
      const id = rec.instance.id, cls = classById.get(rec.instance.class_id);
      let e = tiles.get(id);
      if (!e) tiles.set(id, e = makeTile(rec, cls));
      const label = rec.instance.title_override || cls?.class.title || id, eff = resolveTierPlacement(rec.instance.placement, tier);
      const snap0 = Boolean(rec.instance.detached_snapshot), isV = cls?.class.paradigm === 'imp.view@1', proj = isProjectedPageInstance(rec, cls), pend = isPendingInstance(rec);
      e.rec = rec; e.cls = cls; e.label = label;
      setAttr(e.el, 'data-col-span', String(eff.grid.col_span));
      setAttr(e.el, 'data-row-span', String(eff.grid.row_span));
      setAttr(e.el, 'data-tier-override', eff.hasTierOverride ? 'true' : null);
      setAttr(e.el, 'data-selected', id === selectedId ? 'true' : null);
      setAttr(e.el, 'data-follows', rec.follows_selection_of ?? null);
      setAttr(e.el, 'data-pending', pend ? 'true' : null);
      setAttr(e.el, 'aria-busy', pend ? 'true' : null);
      setAttr(e.el, 'draggable', String(!proj && !hasPend));
      e.titleBtn.disabled = pend;
      setText(e.titleBtn, label);
      setAttr(e.titleBtn, 'title', label);
      setText(e.spanBadge, `${eff.grid.col_span}×${eff.grid.row_span}${eff.hasTierOverride ? ` · ${tier}` : ''}`);
      e.srcBadge.hidden = !snap0 && !isV;
      e.srcBadge.className = snap0 ? '' : 'vw-wide-only';
      if (!e.srcBadge.hidden) { e.srcBadge.tone = snap0 ? 'warn' : 'neutral'; setText(e.srcBadge, snap0 ? 'snapshot' : `${countViewSources(cls!.class.spec)}/${MAX_VIEW_SOURCES} src`); }
      for (const [btn, lbl, dis] of [
        [e.upBtn, `Move ${label} up`, i === 0 || hasPend], [e.downBtn, `Move ${label} down`, i === ordered.length - 1 || hasPend],
        [e.moveBtn, `Move or resize ${label}`, proj], [e.removeBtn, `Remove ${label}`, proj],
      ] as const) {
        btn.hidden = proj; setBtnLabel(btn, lbl); setBoolAttr(btn, 'disabled', dis || pend || snap.offline);
      }
      e.surface.update({ ...(cls && { cls }), ...(!pend && { instance: rec }), offline: snap.offline, mode: 'widget' });
      return e.el;
    }));
  };

  let rafId: number | null = null;
  const onResize = (): void => {
    const win = doc.defaultView;
    if (rafId !== null) return;
    const flush = (): void => {
      rafId = null;
      if (ac.signal.aborted) return;
      const nextTier = currentTier();
      if (nextTier !== tier) render();
      else syncGridColumns();
    };
    if (win?.requestAnimationFrame) rafId = win.requestAnimationFrame(flush);
    else flush();
  };
  doc.defaultView?.addEventListener('resize', onResize, { signal: ac.signal });
  const ro = typeof ResizeObserver === 'function' ? new ResizeObserver(onResize) : null;
  ro?.observe(root);

  const flushSnap = (): void => {
    if (hub.snapshot.peek() === lastSnap) return;
    render();
    syncFilterActive();
  };
  const stopSnap = effect(() => {
    void hub.snapshot.value;
    untrack(flushSnap);
  });
  const stopOv = effect(() => {
    void hub.overlayRev.value;
    if (doc.visibilityState !== 'hidden' && !root.closest?.('[hidden], [inert]')) untrack(flushSnap);
  }, { lane: 'P0' });

  registerPageSearch(root, {
    id: 'views.dashboard',
    label: 'Search Dashboard',
    placeholder: 'Search dashboard tiles\u2026',
    emptyText: 'No matching tiles',
    filterActive,
    getFilter: () => (surfaceFilter !== 'grid' ? `surface:${surfaceFilter}` : ''),
    clearFilter: () => { clearFilters(); },
    getItems: () => [...tiles.values()].filter((e) => !isPendingInstance(e.rec)).map((e) => ({
      id: e.rec.instance.id,
      label: e.label,
      category: 'Dashboard',
      onSelect: () => opts.onSelect(e.rec.instance.id),
    })),
  }, ac.signal);

  const dispose = (): void => {
    stopSnap();
    stopOv();
    ro?.disconnect();
    if (rafId !== null) doc.defaultView?.cancelAnimationFrame?.(rafId);
    if (undoTimer !== null) clearTimeout(undoTimer);
    for (const entry of tiles.values()) entry.surface.dispose();
    tiles.clear();
    ac.abort();
    root.remove();
  };
  ac.signal.addEventListener('abort', () => {
    stopSnap();
    stopOv();
    ro?.disconnect();
  }, { once: true });

  return {
    el: root,
    setSelectedId(id: string) {
      if (selectedId === id) return;
      selectedId = id;
      for (const [tid, entry] of tiles) setAttr(entry.el, 'data-selected', tid === id ? 'true' : null);
    },
    setWorkbenchId(id: string) {
      const next = id.trim() || DEFAULT_WORKBENCH_ID;
      if (workbenchId === next) return;
      workbenchId = next;
      render();
    },
    hasActiveFilter,
    clearFilters,
    dispose,
  };
}

/** Standalone `views.dashboard` widget entry. */
export function mountViewsDashboard(root: HTMLElement, ctx: WidgetContext, host?: ViewsWidgetHost): void {
  ensureViewsComponents();
  const doc = root.ownerDocument;
  const hub = acquireViewsHub(doc, ctx.state, host, ctx.signal);
  const navigate = (next: Record<string, unknown>): void => {
    if (host?.navigate) host.navigate(next);
    else void ctx.dispatch('workbench.navigate', next);
  };
  const wrap = el(doc, 'section', 'vw-root vw-dash-page');
  wrap.dataset['widget'] = 'views.dashboard';
  wrap.setAttribute('aria-label', 'Views dashboard');
  const scroller = el(doc, 'div', 'vw-scroll');
  const p0 = ctx.params.peek();
  const panel = createDashboardPanel({
    doc,
    hub,
    state: ctx.state,
    ...(host ? { host } : {}),
    signal: ctx.signal,
    scopeId: ctx.paneId,
    ...(typeof p0['workbench'] === 'string' && p0['workbench'] ? { workbenchId: p0['workbench'] } : {}),
    ...(typeof p0['container'] === 'string' && p0['container'] ? { containerId: p0['container'] } : {}),
    onSelect: (id) => navigate({ view: 'views', tab: 'dashboard', view_id: id }),
    onOpenCatalog: () => navigate({ view: 'views', tab: 'catalog' }),
  });
  scroller.appendChild(panel.el);
  wrap.appendChild(scroller);
  syncChildren(root, [wrap]);
  const unsub = ctx.params.subscribe((p) => {
    if (typeof p['workbench'] === 'string') panel.setWorkbenchId(p['workbench']);
    panel.setSelectedId(typeof p['view_id'] === 'string' ? p['view_id'] : '');
  });
  ctx.signal.addEventListener('abort', () => { unsub(); panel.dispose(); wrap.remove(); }, { once: true });
}

export { mountViewsDashboard as mount };
