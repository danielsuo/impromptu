// packages/views/ui/views_dashboard.ts — Multi-instance responsive dashboard (`views.dashboard`)
// with isolated PerTierLayoutDeltas move/resize/reorder, MAX_VIEW_SOURCES = 8 per view (OD-6(B)),
// keyboard Alt+Arrow + touch-safe controls, and soft-close instance removal with Undo.

import type { ImpBadge } from '@imp/components/badge';
import type { ImpButton } from '@imp/components/button';
import { type ImpGrid, defineGrid } from '@imp/components/grid';
import { registerPageSearch } from '@imp/components/omnibox_search';
import type { SelectOption } from '@imp/components/select';
import { mintClientOpId } from '@imp/core/dispatch';
import { resolveViewportTier } from '@imp/core/layout';
import type { UiState } from '@imp/core/mount';
import { batch, effect, signal, untrack } from '@imp/core/reactive';
import type { WidgetContext } from '@imp/core/widgets';
import type { ImpClient } from '@imp/core/host/client';
import { ViewsApiError, type ViewsApi, type ViewsHub, acquireViewsHub, createViewsApi, isOfflineNow } from './views_api.js';
import { awaitViewsOp } from './views_dom.js';
import type {
  PageNavMode,
  ViewClassListResp,
  ViewClassRecord,
  ViewInstanceListResp,
  ViewInstanceMoveReq,
  ViewInstanceRecord,
  ViewSpaceItemMeta,
  ViewSurface,
  ViewportTier,
  ViewsDegradedStore,
  ViewsWidgetHost,
} from './views_types.js';
import { addDashboardInstance, openMoveInstanceDialog } from './views_dialogs.js';
import {
  createViewsActionRunner,
  el,
  ensureViewsComponents,
  mkBadge,
  mkButton,
  mkSelect,
  mkStateCard,
  queueViewsOp,
  setAttr,
  setBoolAttr,
  setBtnLabel,
  setText,
  syncChildren,
  syncCommitBadge,
  syncSelect,
  watchViewsOp,
} from './views_dom.js';
import { type ViewSurfaceHandle, createViewSurface, restoreInstance, softCloseInstance } from './views_host.js';
import {
  DEFAULT_WORKBENCH_ID,
  ERR_OFFLINE,
  ERR_TAINT_BLOCKED,
  MAX_VIEW_SOURCES,
  TIER_COLUMNS,
  VIEW_SURFACES,
  buildReorderMoves,
  countViewSources,
  filterDashboardInstances,
  formatErrorMessage,
  isAbortError,
  isClassInstantiable,
  isLiveInstance,
  isPendingInstance,
  isProjectedPageInstance,
  isValidPageSlug,
  isViewConflictError,
  parseViewsOp,
  resolveTierPlacement,
  sortInstancesForTier,
  viewErrorStatus,
  viewsTempId,
} from './views_model.js';

const MIN_TILE_COL_PX = 240;
const SURFACE_FILTER_OPTS: readonly SelectOption[] = [
  { value: 'grid', label: 'Grid' },
  { value: 'all', label: 'All' },
  ...VIEW_SURFACES.filter((s) => s !== 'grid').map((s) => ({ value: s, label: s[0]!.toUpperCase() + s.slice(1) })),
];

interface TileEntry {
  readonly el: HTMLElement;
  readonly titleBtn: HTMLButtonElement;
  readonly commitBadge: ImpBadge;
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
  let addClassId = '', selectedId = '', lastClosed: { rec: ViewInstanceRecord; label: string; undo?: () => Promise<boolean> } | null = null;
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
      const switched = prevSurf !== 'grid' && prevSurf !== 'all' && (Boolean(hub.outbox) || !hub.isOffline()) && isClassInstantiable(cls.class);
      if (switched) {
        surfaceFilter = 'grid';
        syncSelect(surfSel, SURFACE_FILTER_OPTS, 'grid');
        syncFilterActive();
      }
      const restoreSurf = (): void => {
        if (switched && !ac.signal.aborted && surfaceFilter === 'grid') {
          surfaceFilter = prevSurf;
          syncSelect(surfSel, SURFACE_FILTER_OPTS, prevSurf);
          render();
          syncFilterActive();
        }
      };
      void addDashboardInstance({
        doc, hub, cls, workbenchId, ...(opts.containerId && { containerId: opts.containerId }),
        signal: ac.signal,
        onManifestDirty: () => host?.refreshPages?.().catch(() => {}),
        onFailed: restoreSurf,
      }).then((r) => {
        if (!r) restoreSurf();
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
      if (!hub.outbox && hub.isOffline()) { runner.warnOffline(); return; }
      const cur = lastClosed; lastClosed = null;
      const ok = cur.undo
        ? await cur.undo()
        : Boolean(await restoreInstance(doc, hub, cur.rec, cur.label, ac.signal, () => host?.refreshPages?.().catch(() => {})));
      if (ok) {
        if (undoTimer !== null) { clearTimeout(undoTimer); undoTimer = null; }
        render();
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
    if (!hub.outbox && hub.isOffline()) { runner.warnOffline('Reconnect to reorder tiles.'); return; }
    const activeTier = currentTier();
    tier = activeTier;
    const ordered = visibleOrdered();
    if (!hub.outbox && ordered.some(isPendingInstance)) return;
    const moves = buildReorderMoves(ordered, activeTier, instanceId, targetIdx);
    if (!moves.length) return;
    moving = true;
    if (hub.outbox) {
      const ob = hub.outbox, wt = runner.toasts.open('Saving order\u2026');
      const priorIds = new Set(ob.outbox.peek().map((e) => e.clientOpId));
      const cancelFresh = (ids: readonly string[]): void => {
        const rem = ids.filter((id) => !priorIds.has(id)).reverse();
        if (!rem.length) return;
        void (async () => {
          for (let a = 0; a < 8 && !ac.signal.aborted; a++) {
            let retry = false;
            for (const id of rem) {
              const cur = ob.outbox.peek().find((e) => e.clientOpId === id);
              if (!cur || cur.status !== 'queued' || cur.attempts || cur.needsProbe) continue;
              if (!(await hub.cancelPendingOp(id, false))) retry = true;
            }
            if (!retry) return;
            await new Promise((r) => setTimeout(r, 25));
          }
        })();
      };
      try {
        const jobs = batch(() => {
          const sid = hub.getStoreId();
          let prevId: string | undefined;
          return moves.map((mv) => {
            const p = hub.enqueueMove(mv, 'Reorder tiles', prevId ? [prevId] : undefined);
            const rid = hub.resolveInstanceId(mv.instance_id), list = ob.outbox.peek();
            for (let i = list.length - 1; i >= 0; i--) {
              const e = list[i]!, op = e.storeId === sid && e.status === 'queued' ? parseViewsOp(e) : null;
              if (op?.op === 'inst.move' && (op.targetId === mv.instance_id || hub.resolveInstanceId(op.targetId) === rid)) {
                prevId = e.clientOpId;
                break;
              }
            }
            return p;
          });
        });
        const settled = await Promise.allSettled(jobs);
        const ids = [...new Set(settled.flatMap((r) => (r.status === 'fulfilled' && r.value ? [r.value.clientOpId] : [])))];
        const rej = settled.find((r): r is PromiseRejectedResult => r.status === 'rejected');
        if (rej) { cancelFresh(ids); throw rej.reason; }
        if (!ids.length || ac.signal.aborted) { runner.toasts.dismiss(wt); return; }
        const onBad = (_msg: string, badId: string): void => cancelFresh(ids.filter((id) => id !== badId));
        watchViewsOp({
          outbox: ob, opId: ids[0]!, opIds: ids, toasts: runner.toasts, wt, signal: ac.signal, isOffline: hub.isOffline,
          done: { tone: 'neutral', message: 'Order saved', durationMs: 2000 },
          onConflict: onBad,
          onFailed: onBad,
        });
      } catch (err) {
        if (ac.signal.aborted || isAbortError(err) || viewErrorStatus(err) === 401) runner.toasts.dismiss(wt);
        else {
          const tone = (err as { code?: string })?.code === ERR_TAINT_BLOCKED || isViewConflictError(err) ? 'warn' : 'danger';
          runner.toasts.settle(wt, { tone, message: formatErrorMessage(err), durationMs: 5000 });
        }
      } finally { moving = false; }
      return;
    }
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
    const i = e.rec.instance, order = visibleOrdered().length;
    if (hub.outbox) {
      const opId = mintClientOpId(), tempId = viewsTempId('vi_pending_', opId);
      const snapRec: ViewInstanceRecord = {
        node_version: 0, owner: '', updated_at_ms: Date.now(),
        instance: { ...i, id: tempId, lifecycle: 'constructing', placement: { ...i.placement, order } },
      };
      await queueViewsOp({
        doc, hub, signal: ac.signal, pending: `Duplicating ${e.label}\u2026`, toasts: runner.toasts,
        enqueue: () => hub.enqueueCreate({
          class_id: i.class_id, clone_from_instance_id: i.id, workbench_id: i.placement.workbench_id, surface: i.surface, order,
        }, snapRec, `Duplicate ${e.label}`, opId),
        done: () => ({ tone: 'ok', message: `Duplicated ${e.label}` }),
      });
      return;
    }
    await runner.run(`dup:${i.id}`, `Duplicating ${e.label}\u2026`, async () => {
      const r = await hub.api.createInstance({ class_id: i.class_id, clone_from_instance_id: i.id, workbench_id: i.placement.workbench_id, surface: i.surface, order }, ac.signal);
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
    titleBtn.addEventListener('click', () => { if (hub.outbox || !isPendingInstance(entry.rec)) opts.onSelect(entry.rec.instance.id); }, { signal: ac.signal });
    const commitBadge = mkBadge(doc, '');
    commitBadge.dataset['part'] = 'commit-badge'; commitBadge.hidden = true;
    const spanBadge = mkBadge(doc, '1×1', 'neutral', 'outline'), srcBadge = mkBadge(doc, '', 'neutral', 'outline');
    spanBadge.dataset['part'] = 'tile-span'; spanBadge.className = 'vw-wide-only';
    srcBadge.dataset['part'] = 'tile-sources'; srcBadge.hidden = true;
    meta.append(titleBtn, commitBadge, spanBadge, srcBadge);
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
      void softCloseInstance(doc, hub, entry.rec, entry.label, ac.signal, (closed, undo) => {
        lastClosed = { rec: closed, label: entry.label, ...(undo && { undo }) };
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
      if (isProjectedPageInstance(entry.rec, entry.cls) || (!hub.outbox && visibleOrdered().some(isPendingInstance))) { ev.preventDefault(); return; }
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
    const entry: TileEntry = { el: card, titleBtn, commitBadge, spanBadge, srcBadge, upBtn, downBtn, moveBtn, removeBtn, surface, rec, cls, label: id };
    return entry;
  };

  let lastSnap: unknown = null, lastObRev = -1;
  const render = (): void => {
    if (ac.signal.aborted) return;
    tier = currentTier();
    syncGridColumns();
    const snap = hub.snapshot.peek(), canQ = Boolean(hub.outbox);
    lastSnap = snap; lastObRev = hub.outboxRev?.peek() ?? 0;
    const activeClasses = snap.classes.filter((c) => isClassInstantiable(c.class));
    const addOpts: SelectOption[] = activeClasses.map((c) => ({ value: c.class.id, label: c.class.title }));
    if (!activeClasses.some((c) => c.class.id === addClassId)) {
      addClassId = activeClasses[0]?.class.id ?? '';
    }
    if (!addSel.hasAttribute('open')) syncSelect(addSel, addOpts, addClassId);
    setBoolAttr(addSel, 'disabled', addOpts.length === 0 || (!canQ && snap.offline));
    setBoolAttr(addBtn, 'disabled', !addClassId || (!canQ && snap.offline));
    setAttr(addBtn, 'title', !canQ && snap.offline ? 'Unavailable offline' : (!addClassId ? 'No views support dashboard tiles' : null));

    const ordered = visibleOrdered(), keepIds = new Set(ordered.map((r) => r.instance.id));
    if (lastClosed && (keepIds.has(lastClosed.rec.instance.id) || keepIds.has(hub.resolveInstanceId(lastClosed.rec.instance.id)))) {
      lastClosed = null;
      if (undoTimer !== null) { clearTimeout(undoTimer); undoTimer = null; }
    }
    undoBar.hidden = !lastClosed;
    if (lastClosed) { setText(undoText, `Removed "${lastClosed.label}".`); setBoolAttr(undoBtn, 'disabled', !canQ && snap.offline); }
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
    const classById = new Map(snap.classes.map((c) => [c.class.id, c])), hasPend = !canQ && ordered.some(isPendingInstance);
    syncChildren(grid, ordered.map((rec, i) => {
      const id = rec.instance.id, cls = classById.get(rec.instance.class_id);
      let e = tiles.get(id);
      if (!e) tiles.set(id, e = makeTile(rec, cls));
      const label = rec.instance.title_override || cls?.class.title || id, eff = resolveTierPlacement(rec.instance.placement, tier);
      const snap0 = Boolean(rec.instance.detached_snapshot), isV = cls?.class.paradigm === 'imp.view@1', proj = isProjectedPageInstance(rec, cls), pend = isPendingInstance(rec);
      const badge = hub.commitBadgeFor?.(id) ?? null;
      e.rec = rec; e.cls = cls; e.label = label;
      setAttr(e.el, 'data-col-span', String(eff.grid.col_span));
      setAttr(e.el, 'data-row-span', String(eff.grid.row_span));
      setAttr(e.el, 'data-tier-override', eff.hasTierOverride ? 'true' : null);
      setAttr(e.el, 'data-selected', id === selectedId ? 'true' : null);
      setAttr(e.el, 'data-follows', rec.follows_selection_of ?? null);
      setAttr(e.el, 'data-pending', pend ? 'true' : null);
      setAttr(e.el, 'data-commit-state', badge?.state ?? null);
      setAttr(e.el, 'aria-busy', pend && !canQ ? 'true' : null);
      setAttr(e.el, 'draggable', String(!proj && !hasPend));
      e.titleBtn.disabled = pend && !canQ;
      setText(e.titleBtn, label);
      setAttr(e.titleBtn, 'title', label);
      syncCommitBadge(e.commitBadge, badge);
      setText(e.spanBadge, `${eff.grid.col_span}×${eff.grid.row_span}${eff.hasTierOverride ? ` · ${tier}` : ''}`);
      e.srcBadge.hidden = !snap0 && !isV;
      e.srcBadge.className = snap0 ? '' : 'vw-wide-only';
      if (!e.srcBadge.hidden) { e.srcBadge.tone = snap0 ? 'warn' : 'neutral'; setText(e.srcBadge, snap0 ? 'snapshot' : `${countViewSources(cls!.class.spec)}/${MAX_VIEW_SOURCES} src`); }
      for (const [btn, lbl, dis] of [
        [e.upBtn, `Move ${label} up`, i === 0 || hasPend], [e.downBtn, `Move ${label} down`, i === ordered.length - 1 || hasPend],
        [e.moveBtn, `Move or resize ${label}`, proj], [e.removeBtn, `Remove ${label}`, proj],
      ] as const) {
        btn.hidden = proj; setBtnLabel(btn, lbl); setBoolAttr(btn, 'disabled', dis || (!canQ && (pend || snap.offline)));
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
    if (hub.snapshot.peek() === lastSnap && (hub.outboxRev?.peek() ?? 0) === lastObRev) return;
    render();
    syncFilterActive();
  };
  const stopSnap = effect(() => {
    void hub.snapshot.value;
    void hub.outboxRev?.value;
    untrack(flushSnap);
  });
  const stopOv = effect(() => {
    void hub.overlayRev.value;
    void hub.outboxRev?.value;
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

export type ViewSpaceHealthState = 'live' | 'syncing' | 'offline' | 'auth_expired' | 'revoked' | 'schema_mismatch';

export interface ViewSpaceDescriptor {
  readonly id: string;
  readonly displayName: string;
  readonly isShared: boolean;
  readonly isPrimary: boolean;
  readonly storeUid?: string;
  readonly url?: string;
  readonly health: ViewSpaceHealthState;
  readonly error?: string;
}

const VIEW_SPACE_ID_RE = /^[a-z0-9][a-z0-9._-]{0,63}$/;
const isRecObj = (v: unknown): v is Record<string, unknown> => Boolean(v && typeof v === 'object' && !Array.isArray(v));
const asTrimStr = (v: unknown): string => (typeof v === 'string' ? v.trim() : '');
const titleViewSp = (id: string): string => id.split(/[-_]+/).filter(Boolean).map((p) => p.charAt(0).toUpperCase() + p.slice(1)).join(' ') || id;

export function classifyViewSpaces(rawStores: readonly unknown[]): readonly ViewSpaceDescriptor[] {
  const out: ViewSpaceDescriptor[] = [];
  const seen = new Set<string>();
  const total = rawStores.length;
  for (let i = 0; i < total; i++) {
    const raw = rawStores[i];
    if (!isRecObj(raw)) continue;
    const id = (asTrimStr(raw['id']) || asTrimStr(raw['store_id']) || asTrimStr(raw['storeId'])).toLowerCase();
    if (!id || !VIEW_SPACE_ID_RE.test(id) || seen.has(id)) continue;
    seen.add(id);
    const isPrimary = raw['isPrimary'] === true || raw['is_primary'] === true || id === 'personal' || id === 'default';
    const isShared = typeof raw['isShared'] === 'boolean' ? raw['isShared']
      : typeof raw['is_shared'] === 'boolean' ? raw['is_shared']
      : (isPrimary ? false : total > 1 || i > 0);
    const displayName = asTrimStr(raw['displayName']) || asTrimStr(raw['display_name']) || asTrimStr(raw['label']) || (isShared ? titleViewSp(id) : 'Personal');
    const url = asTrimStr(raw['url']).replace(/\/+$/, '');
    const storeUid = asTrimStr(raw['storeUid']) || asTrimStr(raw['store_uid']);
    const rh = asTrimStr(raw['health']) || asTrimStr(raw['status']);
    const health: ViewSpaceHealthState = rh === 'syncing' || rh === 'offline' || rh === 'auth_expired' || rh === 'revoked' || rh === 'schema_mismatch' ? rh : 'live';
    const err = asTrimStr(raw['error']);
    out.push({ id, displayName, isShared, isPrimary: isPrimary || (!isShared && out.every((s) => !s.isPrimary)), ...(storeUid ? { storeUid } : {}), ...(url ? { url } : {}), health, ...(err ? { error: err } : {}) });
  }
  return Object.freeze(out);
}

export async function discoverViewSpaces(opts: {
  readonly client?: Pick<ImpClient, 'fetch'> & { readonly directStore?: unknown };
  readonly stateSpaces?: readonly unknown[] | null;
  readonly signal?: AbortSignal;
}): Promise<readonly ViewSpaceDescriptor[]> {
  if (Array.isArray(opts.stateSpaces) && opts.stateSpaces.length > 0) return classifyViewSpaces(opts.stateSpaces);
  const gCfg = (globalThis as Record<string, unknown>)['__impDirectStoreConfig'];
  if (isRecObj(gCfg) && Array.isArray(gCfg['stores'])) return classifyViewSpaces(gCfg['stores']);
  if (!opts.client) return [];
  const hasStatic = Boolean(opts.client.directStore)
    || (typeof document !== 'undefined' && Boolean(document.querySelector?.('meta[name="imp-static-shell"][content="1"]')));
  if (!hasStatic) return [];
  try {
    const resp = await opts.client.fetch('/config.json', { cache: 'no-store', credentials: 'same-origin', ...(opts.signal ? { signal: opts.signal } : {}) });
    if (!resp.ok) return [];
    const raw: unknown = await resp.json().catch(() => null);
    if (isRecObj(raw) && Array.isArray(raw['stores'])) return classifyViewSpaces(raw['stores']);
  } catch { /* ignore */ }
  return [];
}

function normViewOwner(raw: string): string {
  return raw.trim().replace(/^(?:human:|@)/i, '').toLowerCase();
}

function shouldIncludeSharedClass(rec: ViewClassRecord, instances: readonly ViewInstanceRecord[], viewerId: string): boolean {
  if (rec.class.federated_store_badge) return true;
  const matched = instances.filter((i) => i.instance.class_id === rec.class.id);
  if (matched.length === 0 || matched.some((i) => (i.instance.placement.workbench_scope ?? 'shared') === 'shared')) return true;
  const v = normViewOwner(viewerId);
  return Boolean(v && (normViewOwner(rec.owner) === v || matched.some((i) => normViewOwner(i.owner) === v)));
}

function tagViewSpaceRec<T extends object>(rec: T, space: ViewSpaceDescriptor, cached: boolean): T & ViewSpaceItemMeta {
  return { ...rec, storeId: space.id, storeLabel: space.displayName, isShared: space.isShared, ...(space.storeUid ? { storeUid: space.storeUid } : {}), ...(cached ? { cached: true } : {}) };
}

export async function fetchMultiSpaceViews(opts: {
  readonly spaces: readonly ViewSpaceDescriptor[];
  readonly activeSpaceId?: string;
  readonly viewerId?: string;
  readonly perStoreTimeoutMs?: number;
  readonly cachedByStore?: ReadonlyMap<string, { readonly classes: readonly ViewClassRecord[]; readonly instances: readonly ViewInstanceRecord[] }>;
  readonly onRevokeStore?: (storeId: string) => void;
  readonly fetchSpace: (space: ViewSpaceDescriptor, signal: AbortSignal) => Promise<readonly [ViewClassListResp, ViewInstanceListResp]>;
  readonly signal?: AbortSignal;
}): Promise<{
  readonly classes: readonly ViewClassRecord[];
  readonly instances: readonly ViewInstanceRecord[];
  readonly degradedStores: readonly ViewsDegradedStore[];
}> {
  const s = (opts.activeSpaceId ?? '').trim().toLowerCase();
  const active = s && s !== 'all' && VIEW_SPACE_ID_RE.test(s) ? s : '';
  const visible = active ? opts.spaces.filter((sp) => sp.id === active) : opts.spaces;
  const timeoutMs = opts.perStoreTimeoutMs ?? 1_500;
  const viewerId = opts.viewerId ?? '';

  const settled = await Promise.all(
    visible.map(async (space) => {
      const fromCache = (status: ViewSpaceHealthState, error?: string) => {
        const hit = opts.cachedByStore?.get(space.id);
        return {
          classes: (hit?.classes ?? []).map((c) => tagViewSpaceRec(c, space, true)),
          instances: (hit?.instances ?? []).map((i) => tagViewSpaceRec(i, space, true)),
          degraded: { storeId: space.id, storeLabel: space.displayName, status, ...(error ? { error } : {}) },
        };
      };
      if (space.health === 'revoked') {
        opts.onRevokeStore?.(space.id);
        return { classes: [] as ViewClassRecord[], instances: [] as ViewInstanceRecord[], degraded: { storeId: space.id, storeLabel: space.displayName, status: 'revoked' as const, ...(space.error ? { error: space.error } : {}) } };
      }
      if (space.health === 'offline' || space.health === 'auth_expired' || space.health === 'schema_mismatch') return fromCache(space.health, space.error);
      const ac = new AbortController();
      const onP = () => ac.abort();
      opts.signal?.addEventListener('abort', onP, { once: true });
      const timer = setTimeout(() => ac.abort(), timeoutMs);
      try {
        const [cR, iR] = await opts.fetchSpace(space, ac.signal);
        const cls = space.isShared && !active ? cR.classes.filter((c) => shouldIncludeSharedClass(c, iR.instances, viewerId)) : cR.classes;
        return { classes: cls.map((c) => tagViewSpaceRec(c, space, false)), instances: iR.instances.map((i) => tagViewSpaceRec(i, space, false)), degraded: null };
      } catch (err) {
        if (opts.signal?.aborted) return { classes: [] as ViewClassRecord[], instances: [] as ViewInstanceRecord[], degraded: null };
        const st = isRecObj(err) && typeof err['status'] === 'number' ? err['status'] : 0;
        if (st === 401) return fromCache('auth_expired', 'HTTP 401');
        if (st === 403) {
          opts.onRevokeStore?.(space.id);
          return { classes: [] as ViewClassRecord[], instances: [] as ViewInstanceRecord[], degraded: { storeId: space.id, storeLabel: space.displayName, status: 'revoked' as const, error: 'HTTP 403' } };
        }
        return fromCache('offline', err instanceof Error ? err.message : String(err));
      } finally {
        clearTimeout(timer);
        opts.signal?.removeEventListener('abort', onP);
      }
    }),
  );

  const classes: ViewClassRecord[] = [];
  const instances: ViewInstanceRecord[] = [];
  const degradedStores: ViewsDegradedStore[] = [];
  for (const r of settled) {
    classes.push(...r.classes);
    instances.push(...r.instances);
    if (r.degraded) degradedStores.push(r.degraded);
  }
  return { classes, instances, degradedStores };
}

const viewsMultiCache = new Map<string, { readonly classes: readonly ViewClassRecord[]; readonly instances: readonly ViewInstanceRecord[] }>();

export async function maybeFetchMultiSpaceViewsFromApi(opts: {
  readonly doc: Document;
  readonly state: UiState;
  readonly client: Parameters<typeof createViewsApi>[0];
  readonly isOffline: () => boolean;
  readonly host?: Parameters<typeof createViewsApi>[3];
  readonly force: boolean;
  readonly signal: AbortSignal;
}): Promise<{
  readonly classes: readonly ViewClassRecord[];
  readonly instances: readonly ViewInstanceRecord[];
  readonly degradedStores: readonly ViewsDegradedStore[];
} | null> {
  const stSpaces = (opts.state as { readonly spaces?: { readonly peek?: () => readonly unknown[] } }).spaces?.peek?.();
  const spaces = await discoverViewSpaces({ client: opts.client as unknown as Pick<ImpClient, 'fetch'>, stateSpaces: stSpaces ?? null, signal: opts.signal });
  if (spaces.length < 2) return null;
  const routeStore = new URLSearchParams(opts.doc.defaultView?.location?.search ?? '').get('store')?.trim() || '';
  const authUser = (opts.state as { readonly auth?: { readonly peek?: () => { readonly principal?: string; readonly user?: string } } }).auth?.peek?.();
  const viewerId = authUser?.principal ?? authUser?.user ?? '';
  return fetchMultiSpaceViews({
    spaces,
    ...(routeStore ? { activeSpaceId: routeStore } : {}),
    viewerId,
    cachedByStore: viewsMultiCache,
    onRevokeStore: (sid) => { viewsMultiCache.delete(sid); },
    signal: opts.signal,
    fetchSpace: async (sp, spSig) => {
      const spApi: ViewsApi = createViewsApi(opts.client, () => sp.id, opts.isOffline, { ...opts.host, ...(sp.url ? { directStoreUrl: sp.url } : {}) });
      const pair = await Promise.all([
        spApi.listClasses({ includeTrashed: true, limit: 200, ...(opts.force && { force: true }) }, spSig),
        spApi.listInstances({ includeClosed: false, limit: 200, ...(opts.force && { force: true }) }, spSig),
      ]);
      viewsMultiCache.set(sp.id, { classes: pair[0].classes, instances: pair[1].instances });
      return pair;
    },
  });
}

const OFFLINE_NAV_MSG = 'Unavailable offline. Reconnect to update page navigation.';

export async function syncNavImpl(
  host: ViewsWidgetHost,
  pageId: string,
  pinned: boolean,
  sig: AbortSignal,
  getHub: (doc: Document | undefined, sid: string) => ViewsHub | undefined,
  getDefaultClient: () => Parameters<typeof createViewsApi>[0],
): Promise<boolean> {
  if (!isValidPageSlug(pageId) || sig.aborted) return false;
  const doc = host.document ?? (typeof document !== 'undefined' ? document : undefined);
  const getSid = (): string => host.getStoreId?.() || host.state?.sync?.peek().storeId || 'default';
  const hub = getHub(doc, getSid());
  const isOff = (): boolean => hub ? hub.isOffline() : (host.state ? isOfflineNow(host.state, doc) : (doc?.defaultView?.navigator ?? globalThis.navigator)?.onLine === false);
  const api = hub?.api ?? createViewsApi(host.client ?? getDefaultClient(), getSid, isOff, host);
  const findPromoted = (list: readonly ViewInstanceRecord[]) =>
    list.find((r) => isLiveInstance(r) && !isProjectedPageInstance(r) && r.instance.surface === 'page' && r.instance.placement.page_slug === pageId);
  let rec = hub ? findPromoted(hub.snapshot.peek().instances) : undefined;
  if (!rec && !isOff()) rec = findPromoted((await api.listInstances({ limit: 200 }, sig)).instances);
  if (!rec || sig.aborted) { if (isOff() && !hub?.outbox) throw new ViewsApiError(ERR_OFFLINE, OFFLINE_NAV_MSG); return false; }
  const curNav = rec.instance.placement.page_nav ?? 'none', nextNav: PageNavMode = pinned ? 'primary' : 'none';
  if (pinned ? curNav !== 'none' : curNav === 'none') return false;
  const req: ViewInstanceMoveReq = { instance_id: rec.instance.id, expected_version: rec.node_version, surface: 'page', page_slug: pageId, page_nav: nextNav };
  if (hub?.outbox) {
    const op = await hub.enqueueMove(req, `${pinned ? 'Pin' : 'Unpin'} ${pageId}`);
    const st = await awaitViewsOp(hub, op, sig, true);
    if (st === 'acked' && !sig.aborted && !isOff()) await host.refreshPages?.();
    return st !== 'aborted';
  }
  if (isOff()) throw new ViewsApiError(ERR_OFFLINE, OFFLINE_NAV_MSG);
  const ov = hub?.overlayInstance(rec.instance.id, (cur) => cur ? { ...cur, instance: { ...cur.instance, placement: { ...cur.instance.placement, page_nav: nextNav } } } : null);
  try {
    const rec2 = (await api.moveInstance(req, sig)).record;
    ov?.commit(rec2);
    if (!sig.aborted) await host.refreshPages?.();
    return true;
  } catch (e) {
    ov?.rollback();
    if (hub && isViewConflictError(e)) void hub.refresh({ force: true });
    throw e;
  }
}
