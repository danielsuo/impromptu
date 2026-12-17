/** Thin ES2022 loader bridge for `ui/core/workspace/` (`@imp/*`). */
(() => {
  interface WorkspaceFeatureHandle {
    renderStage: (stage: HTMLElement, rawWin: TmuxWindowRef, rawHelpers: TmuxStageHelpers) => void;
    preCaptureStageScroll?: () => void;
    getViewportMode: (width?: number) => ViewportMode;
    optimisticStageWindow: (winId: string) => boolean;
    effectiveWindowId: (rawWinId?: string | null) => string | null | undefined;
    clearExplicitWinGuard: () => void;
    wrapNavHooks: () => void;
    wrapTmuxHooks: () => void;
    drag: ImpPaneDragApi;
    overlay: ImpOverlayApi;
    viewState?: {
      read: () => unknown;
      patch: (patch: Record<string, unknown>) => unknown;
      urlParams: () => unknown;
    };
  }
  interface WorkspaceMod {
    registerWorkspaceFeature: (host: unknown) => WorkspaceFeatureHandle;
  }
  interface WindowWithWorkspaceGlobals extends Window {
    IMP_OPTIMISTIC_STAGE_WINDOW?: (winId: string) => boolean;
    IMP_PRE_CAPTURE_STAGE_SCROLL?: () => void;
    IMP_EFFECTIVE_STAGE_WIN_ID?: (rawWinId?: string | null) => string | null | undefined;
    IMP_CLEAR_EXPLICIT_WIN_GUARD?: () => void;
    IMP_VIEW_STATE?: WorkspaceFeatureHandle['viewState'];
    IMP_BAR_OPTIMISTIC?: { selectWindow?: (winId: string) => () => void };
    IMP_BACK?: {
      register: (handler: () => boolean | void | Promise<boolean | void>) => () => void;
      runTop: () => Promise<boolean>;
      hasHandlers: () => boolean;
      notifyChange: () => void;
    };
    IMP_PENDING_WIN_SLIDE?: {
      targetWinId: string;
      dir: -1 | 1;
      distancePx?: number;
      until: number;
    } | null;
    IMP_SYNC_LAST_EVENT_TEXT?: () => void;
    IMP_RUN_HEADER_DECORATORS?: (paneEl: HTMLElement, pane: TmuxPane, ctx: TmuxWidgetContext) => void;
    IMP_CURRENT_MOUNT_META?: { paneId: string; isUpdate: boolean; signal: AbortSignal } | null;
    IMP_MARK_EXPLICIT_TMUX_ACTION?: (
      snap?: { state?: Record<string, unknown> | null; events?: unknown[] } | null,
    ) => void;
    IMP_PANE_DRAG?: ImpPaneDragApi & { __setWorkspaceDrag?: (impl: ImpPaneDragApi) => void };
  }

  const W = (): WindowWithWorkspaceGlobals => window as unknown as WindowWithWorkspaceGlobals;
  const featureUrl = '/core/workspace/index.js';

  const syncViewportMode = (width?: number): ViewportMode => {
    const w = width ?? window.innerWidth;
    if (w <= 540) return 'phone';
    if (w <= 960) return 'fold';
    return 'desktop';
  };
  document.body.dataset.viewportMode = syncViewportMode();

  let handle: WorkspaceFeatureHandle | null = null;
  let pending: Promise<WorkspaceFeatureHandle> | null = null;
  let queuedRender: {
    stage: HTMLElement;
    win: TmuxWindowRef;
    helpers: TmuxStageHelpers;
  } | null = null;

  const host = {
    state: () => window.IMP?.state?.(),
    tmuxState: () =>
      typeof window.IMP_TMUX_STATE === 'function' ? window.IMP_TMUX_STATE() : undefined,
    getRunCmd: () => window.TMUX_RUN_CMD,
    setRunCmd: (fn: (payload: TmuxCmdPayload | string) => Promise<void>) => {
      window.TMUX_RUN_CMD = fn;
    },
    installRunCmdSetter: (onAssigned: () => void) => {
      let currentRunCmd = window.TMUX_RUN_CMD;
      try {
        Object.defineProperty(window, 'TMUX_RUN_CMD', {
          configurable: true,
          get() {
            return currentRunCmd;
          },
          set(val: Window['TMUX_RUN_CMD']) {
            currentRunCmd = val;
            if (typeof val === 'function') {
              delete (window as unknown as Record<string, unknown>).TMUX_RUN_CMD;
              window.TMUX_RUN_CMD = val;
              onAssigned();
            }
          },
        });
      } catch {
        // Ignore if TMUX_RUN_CMD is non-configurable.
      }
    },
    getRerender: () => window.TMUX_RERENDER,
    setRerender: (fn: () => void) => {
      window.TMUX_RERENDER = fn;
    },
    getOnNav: () => window.TMUX_ON_NAV,
    setOnNav: (
      fn: (eventKind: string, payload: Record<string, unknown>, navCtx?: Partial<TmuxWidgetContext>) => void,
    ) => {
      window.TMUX_ON_NAV = fn;
    },
    mountWidget: (body: HTMLElement, pane: TmuxPane, ctx: TmuxWidgetContext, fallback?: TmuxPane) =>
      typeof window.TMUX_MOUNT_WIDGET === 'function'
        ? Boolean(window.TMUX_MOUNT_WIDGET(body, pane, ctx, fallback))
        : false,
    hasMountWidget: () => typeof window.TMUX_MOUNT_WIDGET === 'function',
    setCurrentMountMeta: (meta: { paneId: string; isUpdate: boolean; signal: AbortSignal } | null) => {
      W().IMP_CURRENT_MOUNT_META = meta;
    },
    runHeaderDecorators: (paneEl: HTMLElement, pane: TmuxPane, ctx: TmuxWidgetContext) => {
      W().IMP_RUN_HEADER_DECORATORS?.(paneEl, pane, ctx);
    },
    splitKinds: () => (Array.isArray(window.TMUX_SPLIT_KINDS) ? window.TMUX_SPLIT_KINDS : []),
    nav: () => window.IMP_NAV,
    backBridge: () => W().IMP_BACK,
    feedback: () => window.IMP_FEEDBACK,
    barOptimisticSelectWindow: (winId: string) => W().IMP_BAR_OPTIMISTIC?.selectWindow?.(winId),
    markExplicitTmuxAction: (
      snap?: { state?: Record<string, unknown> | null; events?: unknown[] } | null,
    ) => {
      W().IMP_MARK_EXPLICIT_TMUX_ACTION?.(snap);
    },
    syncLastEventText: () => {
      W().IMP_SYNC_LAST_EVENT_TEXT?.();
    },
    getPendingWinSlide: () => W().IMP_PENDING_WIN_SLIDE,
    setPendingWinSlide: (slide: WindowWithWorkspaceGlobals['IMP_PENDING_WIN_SLIDE']) => {
      W().IMP_PENDING_WIN_SLIDE = slide ?? null;
    },
    getFloating: () => (Array.isArray(window.TMUX_FLOATING) ? window.TMUX_FLOATING : []),
    setFloating: (items: Array<TmuxFloatingDesc | ((...args: unknown[]) => unknown)>) => {
      window.TMUX_FLOATING = items;
    },
    closePopup: () =>
      window.IMP?.closePopup ? Promise.resolve(window.IMP.closePopup()) : Promise.resolve(),
    emit: (kind: string, payload?: Record<string, unknown>, priority?: number) =>
      window.IMP?.emit
        ? Promise.resolve(window.IMP.emit(kind, payload, priority))
        : Promise.resolve(),
    getDrag: () => handle?.drag || W().IMP_PANE_DRAG,
  };

  const load = (): Promise<WorkspaceFeatureHandle> => {
    if (handle) return Promise.resolve(handle);
    if (!pending) {
      pending = (import(featureUrl) as Promise<WorkspaceMod>)
        .then((mod) => {
          handle = mod.registerWorkspaceFeature(host);
          const dragProxy = W().IMP_PANE_DRAG;
          if (dragProxy && typeof dragProxy.__setWorkspaceDrag === 'function') {
            dragProxy.__setWorkspaceDrag(handle.drag);
          } else {
            W().IMP_PANE_DRAG = handle.drag;
          }
          const stage = document.getElementById('stage');
          if (stage) handle.drag.bindStage(stage);
          handle.wrapNavHooks();
          handle.wrapTmuxHooks();
          window.IMP_OVERLAY = handle.overlay;
          if (handle.viewState) {
            W().IMP_VIEW_STATE = handle.viewState;
          }
          if (queuedRender) {
            const q = queuedRender;
            queuedRender = null;
            if (q.stage.isConnected) {
              handle.renderStage(q.stage, q.win, q.helpers);
            }
          }
          return handle;
        })
        .catch((err) => {
          pending = null;
          throw err;
        });
    }
    return pending;
  };

  window.IMP_VIEWPORT_MODE = () => (handle ? handle.getViewportMode() : syncViewportMode());
  W().IMP_OPTIMISTIC_STAGE_WINDOW = (winId: string) =>
    handle ? handle.optimisticStageWindow(winId) : false;
  W().IMP_PRE_CAPTURE_STAGE_SCROLL = () => {
    handle?.preCaptureStageScroll?.();
  };
  W().IMP_EFFECTIVE_STAGE_WIN_ID = (rawWinId?: string | null) =>
    handle ? handle.effectiveWindowId(rawWinId) : rawWinId;
  W().IMP_CLEAR_EXPLICIT_WIN_GUARD = () => {
    handle?.clearExplicitWinGuard();
  };
  window.TMUX_RENDER_STAGE = (
    stage: HTMLElement,
    rawWin: TmuxWindowRef,
    rawHelpers: TmuxStageHelpers,
  ) => {
    if (handle) {
      handle.renderStage(stage, rawWin, rawHelpers);
      return;
    }
    queuedRender = { stage, win: rawWin, helpers: rawHelpers };
    void load().catch(() => {});
  };

  const initBindings = (): void => {
    void load()
      .then((h) => {
        const stage = document.getElementById('stage');
        if (stage) h.drag.bindStage(stage);
        h.wrapNavHooks();
        h.wrapTmuxHooks();
      })
      .catch(() => {});
  };
  if (document.readyState === 'loading') {
    window.addEventListener('DOMContentLoaded', initBindings);
  } else {
    initBindings();
  }
  void load().catch(() => {});
})();
