// plugins/views/ui/views_dashboard.ts — Multi-instance responsive dashboard (`views.dashboard`)
// with isolated PerTierLayoutDeltas move/resize/reorder, MAX_VIEW_SOURCES = 1 per widget (OD-6(A)),
// keyboard Alt+Arrow + touch-safe controls, and soft-close instance removal with Undo.

import type { ImpBadge } from '@imp/components/badge';
import type { ImpButton } from '@imp/components/button';
import { type ImpGrid, defineGrid } from '@imp/components/grid';
import type { SelectOption } from '@imp/components/select';
import { resolveViewportTier } from '@imp/core/layout';
import type { UiState } from '@imp/core/mount';
import { effect } from '@imp/core/reactive';
import type { WidgetContext } from '@imp/core/widgets';
import { type ViewsHub, acquireViewsHub } from './views_api.js';
import { openMoveInstanceDialog } from './views_dialogs.js';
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
  setText,
  syncChildren,
  syncSelect,
} from './views_dom.js';
import { type ViewSurfaceHandle, createViewSurface, restoreInstance, softCloseInstance } from './views_host.js';
import {
  DEFAULT_WORKSPACE_ID,
  MAX_VIEW_SOURCES,
  TIER_COLUMNS,
  VIEW_SURFACES,
  buildReorderMoves,
  countViewSources,
  filterDashboardInstances,
  isAbortError,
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
  { value: 'grid', label: 'Grid surface' },
  { value: 'all', label: 'All surfaces' },
  ...VIEW_SURFACES.filter((s) => s !== 'grid').map((s) => ({ value: s, label: `${s} surface` })),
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
  setWorkspaceId(id: string): void;
  dispose(): void;
}

export function createDashboardPanel(opts: {
  readonly doc: Document;
  readonly hub: ViewsHub;
  readonly state: UiState;
  readonly host?: ViewsWidgetHost;
  readonly signal: AbortSignal;
  readonly scopeId: string;
  readonly workspaceId?: string;
  readonly containerId?: string;
  readonly onSelect: (instanceId: string) => void;
  readonly onOpenCatalog?: () => void;
}): DashboardPanelHandle {
  const { doc, hub, state, host } = opts;
  ensureViewsComponents();
  defineGrid();
  const ac = new AbortController();
  opts.signal.addEventListener('abort', () => ac.abort(), { once: true });

  const root = el(doc, 'div', 'vw-dashboard');
  root.dataset['part'] = 'views-dashboard';

  const toolbar = el(doc, 'div', 'vw-toolbar');
  const tierBadge = mkBadge(doc, 'wide', 'neutral', 'outline');
  tierBadge.dataset['part'] = 'tier-badge';

  let workspaceId = opts.workspaceId || DEFAULT_WORKSPACE_ID;
  let surfaceFilter: 'grid' | 'all' | ViewSurface = 'grid';
  let addClassId = '';
  let selectedId = '';
  let lastClosed: { rec: ViewInstanceRecord; label: string } | null = null;
  let undoTimer: ReturnType<typeof setTimeout> | null = null;
  let dragId: string | null = null;
  let moving = false;

  const surfSel = mkSelect(doc, 'Filter surface', 'dash-surface-filter', (v) => {
    surfaceFilter = v as 'grid' | 'all' | ViewSurface;
    render();
  });
  syncSelect(surfSel, SURFACE_FILTER_OPTS, surfaceFilter);

  const addSel = mkSelect(doc, 'Choose view class to add', 'dash-add-select', (v) => { addClassId = v; });
  const runner = createViewsActionRunner(doc, ac.signal, {
    isOffline: hub.isOffline,
    onConflict: () => { void hub.refresh({ force: true }); },
  });
  const addBtn = mkButton(doc, 'Add tile', {
    icon: 'plus',
    action: 'dash-add-instance',
    onAction: async () => {
      if (!addClassId) return;
      const cid = addClassId;
      const snap = hub.snapshot.peek();
      const cls = snap.classes.find((c) => c.class.id === cid);
      const count = filterDashboardInstances(snap.instances, { workspaceId, surface: 'grid' }).length;
      await runner.run(`add:${cid}`, `Adding ${cls?.class.title ?? 'tile'}\u2026`, async () => {
        const created = await hub.api.createInstance({
          class_id: cid,
          workspace_id: workspaceId,
          surface: 'grid',
          ...(opts.containerId ? { container_id: opts.containerId } : {}),
          order: count,
        }, ac.signal);
        hub.upsertInstance(created);
        return { value: created, toast: { tone: 'ok', message: `Added ${cls?.class.title ?? created.instance.id}` } };
      });
    },
  });

  const left = el(doc, 'div', 'vw-toolbar-group');
  left.append(surfSel, tierBadge);
  const right = el(doc, 'div', 'vw-toolbar-group');
  right.append(addSel, addBtn);
  toolbar.append(left, right);

  const undoBar = el(doc, 'div', 'vw-undo-bar');
  undoBar.dataset['part'] = 'undo-banner';
  undoBar.setAttribute('role', 'status');
  undoBar.setAttribute('aria-live', 'polite');
  undoBar.hidden = true;
  const undoText = el(doc, 'span', 'vw-muted');
  const undoBtn = mkButton(doc, 'Undo', {
    action: 'undo-remove-instance',
    onAction: async () => {
      if (!lastClosed) return;
      const cur = lastClosed;
      if (hub.isOffline()) { runner.warnOffline(); return; }
      lastClosed = null;
      const restored = await restoreInstance(doc, hub, cur.rec, cur.label, ac.signal, () => opts.host?.refreshPages?.().catch(() => undefined));
      if (restored) {
        if (undoTimer !== null) { clearTimeout(undoTimer); undoTimer = null; }
      } else if (!ac.signal.aborted && !lastClosed) {
        lastClosed = cur;
        render();
      }
    },
  });
  undoBar.append(undoText, undoBtn);

  const grid = doc.createElement('imp-grid') as ImpGrid;
  grid.className = 'vw-grid';
  grid.dataset['part'] = 'dashboard-grid';
  grid.setAttribute('gap', '3');

  const emptySlot = el(doc, 'div', 'vw-empty-slot');
  emptySlot.hidden = true;
  root.append(toolbar, undoBar, emptySlot, grid);

  const tiles = new Map<string, TileEntry>();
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
      workspaceId,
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
    const moves = buildReorderMoves(visibleOrdered(), activeTier, instanceId, targetIdx);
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
      await runner.run('reorder', 'Saving tile order\u2026', async () => {
        for (const mv of moves) {
          const resp = await hub.api.moveInstance(mv, ac.signal);
          const ov = pending.get(mv.instance_id);
          pending.delete(mv.instance_id);
          if (ov) ov.commit(resp.record); else hub.upsertInstance(resp.record);
        }
        return { value: true, toast: { tone: 'neutral', message: 'Tile order saved', durationMs: 2000 } };
      }, (err) => {
        for (const ov of pending.values()) ov.rollback();
        pending.clear();
        if (!isAbortError(err)) void hub.refresh({ force: true });
      });
    } finally {
      for (const ov of pending.values()) ov.rollback();
      moving = false;
    }
  };

  const duplicateInstance = async (entry: TileEntry): Promise<void> => {
    const id = entry.rec.instance.id;
    await runner.run(`dup:${id}`, `Duplicating ${entry.label}\u2026`, async () => {
      const created = await hub.api.createInstance({
        class_id: entry.rec.instance.class_id,
        clone_from_instance_id: id,
        workspace_id: entry.rec.instance.placement.workspace_id,
        surface: entry.rec.instance.surface,
        order: visibleOrdered().length,
      }, ac.signal);
      hub.upsertInstance(created);
      return { value: created, toast: { tone: 'ok', message: `Duplicated ${entry.label}` } };
    });
  };

  const makeTile = (rec: ViewInstanceRecord, cls: ViewClassRecord | undefined): TileEntry => {
    const id = rec.instance.id;
    const card = el(doc, 'article', 'vw-tile');
    card.dataset['instanceId'] = id;
    card.setAttribute('draggable', 'true');

    const head = el(doc, 'div', 'vw-tile-head');
    const meta = el(doc, 'div', 'vw-tile-meta');
    const titleBtn = el(doc, 'button', 'vw-tile-title');
    titleBtn.type = 'button';
    titleBtn.dataset['action'] = 'open-tile';
    titleBtn.addEventListener('click', () => opts.onSelect(id), { signal: ac.signal });
    const spanBadge = mkBadge(doc, '1×1', 'neutral', 'outline');
    spanBadge.dataset['part'] = 'tile-span';
    const srcBadge = mkBadge(doc, '', 'neutral', 'outline');
    srcBadge.dataset['part'] = 'tile-sources';
    srcBadge.hidden = true;
    meta.append(titleBtn, spanBadge, srcBadge);

    const actions = el(doc, 'div', 'vw-tile-actions');
    const upBtn = mkButton(doc, '', {
      variant: 'ghost',
      icon: 'arrow-up',
      iconOnly: true,
      action: 'move-up',
      ariaLabel: 'Move up',
      onAction: () => {
        const idx = visibleOrdered().findIndex((r) => r.instance.id === id);
        if (idx > 0) void reorderTo(id, idx - 1);
      },
    });
    const downBtn = mkButton(doc, '', {
      variant: 'ghost',
      icon: 'arrow-down',
      iconOnly: true,
      action: 'move-down',
      ariaLabel: 'Move down',
      onAction: () => {
        const list = visibleOrdered();
        const idx = list.findIndex((r) => r.instance.id === id);
        if (idx >= 0 && idx < list.length - 1) void reorderTo(id, idx + 1);
      },
    });
    const moveBtn = mkButton(doc, '', {
      variant: 'ghost',
      icon: 'settings',
      iconOnly: true,
      action: 'move-resize',
      ariaLabel: 'Move or resize',
      onAction: () => {
        const prevSurf = entry.rec.instance.surface;
        openMoveInstanceDialog({
          doc,
          hub,
          signal: ac.signal,
          instance: entry.rec,
          title: entry.label,
          tier: currentTier(),
          onMoved: (moved) => {
            if (prevSurf === 'page' || moved.instance.surface === 'page') {
              void opts.host?.refreshPages?.().catch(() => undefined);
            }
          },
          ...(entry.cls && !entry.rec.instance.detached_snapshot ? { onDuplicate: () => { void duplicateInstance(entry); } } : {}),
        });
      },
    });
    const removeBtn = mkButton(doc, '', {
      variant: 'ghost',
      icon: 'x',
      iconOnly: true,
      action: 'remove-tile',
      ariaLabel: 'Remove view',
      onAction: () => {
        const active = doc.activeElement;
        const hadFocus = typeof HTMLElement === 'function' && active instanceof HTMLElement && card.contains(active);
        const list = hadFocus ? visibleOrdered() : [];
        const idx = hadFocus ? list.findIndex((r) => r.instance.id === id) : -1;
        const fallbackId = idx >= 0 ? (list[idx + 1] ?? list[idx - 1])?.instance.id : undefined;
        void softCloseInstance(doc, hub, entry.rec, entry.label, ac.signal, (closed) => {
          lastClosed = { rec: closed, label: entry.label };
          if (undoTimer !== null) clearTimeout(undoTimer);
          const ttl = Math.max(1000, (closed.instance.soft_close_expires_ms ?? Date.now() + 30_000) - Date.now());
          undoTimer = setTimeout(() => { lastClosed = null; render(); }, ttl);
          render();
        }, () => opts.host?.refreshPages?.().catch(() => undefined));
        if (fallbackId && !tiles.has(id)) {
          tiles.get(fallbackId)?.el.querySelector<HTMLElement>('[data-action="open-tile"]')?.focus({ preventScroll: true });
        }
      },
    });
    actions.append(upBtn, downBtn, moveBtn, removeBtn);
    head.append(meta, actions);

    const surface = createViewSurface({
      doc,
      hub,
      state,
      ...(host ? { host } : {}),
      scopeId: `${opts.scopeId}:${id}`,
      compact: true,
    });
    card.append(head, surface.el);

    card.addEventListener('keydown', (ev) => {
      if (!ev.altKey || ev.ctrlKey || ev.metaKey || ev.shiftKey) return;
      if (ev.key !== 'ArrowUp' && ev.key !== 'ArrowLeft' && ev.key !== 'ArrowDown' && ev.key !== 'ArrowRight') return;
      const list = visibleOrdered();
      const idx = list.findIndex((r) => r.instance.id === id);
      if (idx < 0) return;
      const delta = ev.key === 'ArrowUp' || ev.key === 'ArrowLeft' ? -1 : 1;
      const target = idx + delta;
      if (target < 0 || target >= list.length) return;
      ev.preventDefault();
      void reorderTo(id, target);
    }, { signal: ac.signal });

    card.addEventListener('dragstart', (ev) => {
      dragId = id;
      card.dataset['dragging'] = 'true';
      ev.dataTransfer?.setData('text/plain', id);
    }, { signal: ac.signal });
    card.addEventListener('dragend', () => {
      dragId = null;
      delete card.dataset['dragging'];
    }, { signal: ac.signal });
    card.addEventListener('dragover', (ev) => {
      if (dragId && dragId !== id) ev.preventDefault();
    }, { signal: ac.signal });
    card.addEventListener('drop', (ev) => {
      if (!dragId || dragId === id) return;
      ev.preventDefault();
      const idx = visibleOrdered().findIndex((r) => r.instance.id === id);
      const src = dragId;
      dragId = null;
      if (idx >= 0) void reorderTo(src, idx);
    }, { signal: ac.signal });

    const entry: TileEntry = {
      el: card, titleBtn, spanBadge, srcBadge, upBtn, downBtn, moveBtn, removeBtn, surface,
      rec, cls, label: id,
    };
    return entry;
  };

  const render = (): void => {
    if (ac.signal.aborted) return;
    tier = currentTier();
    syncGridColumns();
    const snap = hub.snapshot.peek();
    const activeClasses = snap.classes.filter((c) => c.class.lifecycle === 'active');
    const addOpts: SelectOption[] = activeClasses.map((c) => ({ value: c.class.id, label: c.class.title }));
    if (!activeClasses.some((c) => c.class.id === addClassId)) {
      addClassId = activeClasses[0]?.class.id ?? '';
    }
    if (!addSel.hasAttribute('open')) syncSelect(addSel, addOpts, addClassId);
    setBoolAttr(addSel, 'disabled', addOpts.length === 0 || snap.offline);
    setBoolAttr(addBtn, 'disabled', !addClassId || snap.offline);

    if (lastClosed) {
      setText(undoText, `Removed "${lastClosed.label}" (soft-closed; class and shared data untouched).`);
      setBoolAttr(undoBtn, 'disabled', snap.offline);
      undoBar.hidden = false;
    } else {
      undoBar.hidden = true;
    }

    const ordered = visibleOrdered();
    const keepIds = new Set(ordered.map((r) => r.instance.id));
    for (const [id, entry] of tiles) {
      if (!keepIds.has(id)) {
        entry.surface.dispose();
        tiles.delete(id);
      }
    }

    if (ordered.length === 0) {
      grid.hidden = true;
      syncChildren(grid, []);
      emptySlot.hidden = false;
      if (snap.loading && !snap.hydrated) {
        const sk = doc.createElement('imp-skeleton');
        sk.setAttribute('lines', '4');
        syncChildren(emptySlot, [sk]);
      } else if (snap.offline && !snap.hydrated) {
        syncChildren(emptySlot, [mkStateCard(doc, 'offline', 'Dashboard offline', 'No cached dashboard instances are stored yet.')]);
      } else {
        const acts = opts.onOpenCatalog
          ? [mkButton(doc, 'Browse catalog', { action: 'open-catalog', onAction: () => opts.onOpenCatalog?.() })]
          : undefined;
        syncChildren(emptySlot, [mkStateCard(doc, 'empty', 'No placed views', 'Add a View Class above or from the catalog to compose a multi-view dashboard.', acts)]);
      }
      return;
    }

    emptySlot.hidden = true;
    grid.hidden = false;
    const classById = new Map(snap.classes.map((c) => [c.class.id, c]));
    const nextEls: HTMLElement[] = [];
    for (let i = 0; i < ordered.length; i++) {
      const rec = ordered[i]!;
      const cls = classById.get(rec.instance.class_id);
      let entry = tiles.get(rec.instance.id);
      if (!entry) {
        entry = makeTile(rec, cls);
        tiles.set(rec.instance.id, entry);
      }
      entry.rec = rec;
      entry.cls = cls;
      const label = rec.instance.title_override || cls?.class.title || rec.instance.id;
      entry.label = label;
      const eff = resolveTierPlacement(rec.instance.placement, tier);
      setAttr(entry.el, 'data-col-span', String(eff.grid.col_span));
      setAttr(entry.el, 'data-row-span', String(eff.grid.row_span));
      setAttr(entry.el, 'data-tier-override', eff.hasTierOverride ? 'true' : null);
      setAttr(entry.el, 'data-selected', rec.instance.id === selectedId ? 'true' : null);
      setText(entry.titleBtn, label);
      setText(entry.spanBadge, `${eff.grid.col_span}×${eff.grid.row_span}${eff.hasTierOverride ? ` · ${tier}` : ''}`);
      if (rec.instance.detached_snapshot) {
        entry.srcBadge.hidden = false;
        entry.srcBadge.tone = 'warn';
        setText(entry.srcBadge, 'snapshot');
      } else if (cls?.class.paradigm === 'imp.view@1') {
        entry.srcBadge.hidden = false;
        entry.srcBadge.tone = 'neutral';
        setText(entry.srcBadge, `${countViewSources(cls.class.spec)}/${MAX_VIEW_SOURCES} src`);
      } else {
        entry.srcBadge.hidden = true;
      }
      setAttr(entry.upBtn, 'aria-label', `Move ${label} up`);
      setAttr(entry.downBtn, 'aria-label', `Move ${label} down`);
      setAttr(entry.moveBtn, 'aria-label', `Move or resize ${label}`);
      setAttr(entry.removeBtn, 'aria-label', `Remove ${label}`);
      setBoolAttr(entry.upBtn, 'disabled', i === 0 || snap.offline);
      setBoolAttr(entry.downBtn, 'disabled', i === ordered.length - 1 || snap.offline);
      setBoolAttr(entry.moveBtn, 'disabled', snap.offline);
      setBoolAttr(entry.removeBtn, 'disabled', snap.offline);
      entry.surface.update({ ...(cls ? { cls } : {}), instance: rec, offline: snap.offline, mode: 'widget' });
      nextEls.push(entry.el);
    }
    syncChildren(grid, nextEls);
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

  const stopSnap = effect(() => {
    void hub.snapshot.value;
    render();
  });

  const dispose = (): void => {
    stopSnap();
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
    ro?.disconnect();
  }, { once: true });

  return {
    el: root,
    setSelectedId(id: string) {
      if (selectedId === id) return;
      selectedId = id;
      for (const [tid, entry] of tiles) setAttr(entry.el, 'data-selected', tid === id ? 'true' : null);
    },
    setWorkspaceId(id: string) {
      const next = id.trim() || DEFAULT_WORKSPACE_ID;
      if (workspaceId === next) return;
      workspaceId = next;
      render();
    },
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
    ...(typeof p0['workspace'] === 'string' && p0['workspace'] ? { workspaceId: p0['workspace'] } : {}),
    ...(typeof p0['container'] === 'string' && p0['container'] ? { containerId: p0['container'] } : {}),
    onSelect: (id) => navigate({ view: 'views', tab: 'dashboard', view_id: id }),
    onOpenCatalog: () => navigate({ view: 'views', tab: 'catalog' }),
  });
  scroller.appendChild(panel.el);
  wrap.appendChild(scroller);
  syncChildren(root, [wrap]);
  const unsub = ctx.params.subscribe((p) => {
    if (typeof p['workspace'] === 'string') panel.setWorkspaceId(p['workspace']);
    panel.setSelectedId(typeof p['view_id'] === 'string' ? p['view_id'] : '');
  });
  ctx.signal.addEventListener('abort', () => { unsub(); panel.dispose(); wrap.remove(); }, { once: true });
}
