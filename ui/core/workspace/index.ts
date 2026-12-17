import {
  isFeedbackInteractionTarget,
  isFeedbackOverlayActive,
} from '@imp/components';
import { closeAllPaneMoreMenus } from './chrome';
import { createWorkspaceDrag } from './drag';
import {
  collectPanes,
  findTmuxWindow,
  getViewportMode,
  getViewportWidth,
  readPersistedViewState,
  readWorkspaceViewUrlParams,
  resolveActiveStoreId,
  writePersistedViewState,
  type PersistedWorkspaceViewState,
} from './layout';
import { createNavigationController } from './navigation';
import { createWorkspaceOverlayController } from './overlay';
import { preCaptureStageScroll as preCaptureStageScrollImpl, renderStage as renderStageImpl } from './stage';
import { ensureWorkspaceStyles } from './styles';
import type {
  WorkspaceFeatureHandle,
  WorkspaceHostAdapter,
  WorkspaceState,
} from './types';

export { WORKSPACE_DOORS } from './actions';
export { createWorkspaceOverlayController } from './overlay';
export { ensureWorkspaceStyles } from './styles';
export {
  getViewportMode,
  isSlackMobileNav,
  isSlackNavWindow,
  parseChromeMode,
  parsePaneSurface,
  resolvePaneChrome,
  resolvePaneSurface,
  resolveWindowChrome,
} from './layout';
export type {
  ChromeMode,
  PaneSurface,
  WorkspaceDragHandle,
  WorkspaceFeatureHandle,
  WorkspaceHostAdapter,
  WorkspaceOverlayEntry,
  WorkspaceOverlayHandle,
  WorkspaceOverlaySpec,
} from './types';

function createInitialWorkspaceState(): WorkspaceState {
  return {
    currentMode: getViewportMode(),
    lastNarrow768: getViewportWidth() <= 768,
    foldRatios: new Map(),
    phoneStackWeights: new Map(),
    phoneStackModeByWin: new Map(),
    lastCompanionByWin: new Map(),
    pinnedCompanionByWin: new Map(),
    lastVisiblePanes: new Set(),
    savedScroll: new Map(),
    savedStackScroll: new Map(),
    collapsedPanes: new Map(),
    paneAbortControllers: new Map(),
    phoneDetachedPaneCache: new Map(),
    paneSwitcherIndicators: new WeakMap(),
    swipeStageCtxMap: new WeakMap(),
    swipeStageBound: new WeakSet(),
    pendingPaneSlide: null,
    trailPanes: [],
    restoringTrail: false,
    navWrapped: false,
    pendingFocusPaneId: null,
    latestWin: null,
    latestStageHelpers: null,
    optimisticStageConfirmKey: null,
    optimisticStageUntil: 0,
    pendingOptimisticWin: null,
    pendingOptimisticPane: null,
    selectPaneSeq: 0,
    runCmdSeq: 0,
    runCmdBusy: 0,
    runCmdInFlight: Promise.resolve(),
    explicitWinGuard: null,
    tmuxHooksWrapped: false,
    tmuxRunCmdSetterInstalled: false,
    navHistorySession: `imp-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 7)}`,
    trailSeqs: [],
    nextHistorySeq: 1,
    currentHistorySeq: 0,
    nextBackSlotId: 0,
    backHandlerSlots: [],
    unregisterOmniBack: null,
    bridgeWrapped: false,
    historyQueue: [],
    inFlightPop: null,
    handlingPopstate: false,
    popstateListenerAttached: false,
    slackBackCaptureAttached: false,
    activeNavJumpSeq: 0,
    activeJumpTargetWinId: null,
    initialSlackChannel: null,
    lastSyncedTopSig: '',
    bootRestoreDone: false,
    bootRestoring: false,
    bootTargetWinId: null,
    bootHoldUntil: 0,
    lastPersistedViewSig: '',
    suppressedRestoreNav: null,
  };
}

/**
 * Register the pure ES2022 workspace shell feature (responsive stage, pane
 * chrome, keyboard-accessible splitters, drag-and-drop, and history navigation).
 */
export function registerWorkspaceFeature(host: WorkspaceHostAdapter): WorkspaceFeatureHandle {
  ensureWorkspaceStyles();
  const state = createInitialWorkspaceState();
  const drag = createWorkspaceDrag(host);
  const hostWithDrag: WorkspaceHostAdapter = {
    ...host,
    getDrag: () => host.getDrag() || drag,
  };
  const navCtrl = createNavigationController(state, hostWithDrag);
  const overlay = createWorkspaceOverlayController(state, hostWithDrag);

  if (typeof document !== 'undefined') {
    document.body.dataset.viewportMode = state.currentMode;
  }

  let resizeTimer: number | null = null;
  const onResize = (): void => {
    const next = getViewportMode();
    const nextNarrow768 = getViewportWidth() <= 768;
    if (next === state.currentMode && nextNarrow768 === state.lastNarrow768) return;
    state.currentMode = next;
    state.lastNarrow768 = nextNarrow768;
    document.body.dataset.viewportMode = next;
    if (resizeTimer !== null) window.clearTimeout(resizeTimer);
    resizeTimer = window.setTimeout(() => {
      resizeTimer = null;
      hostWithDrag.getRerender()?.();
    }, 60);
  };

  const onDocClick = (ev: MouseEvent): void => {
    const t = ev.target as HTMLElement | null;
    if (isFeedbackInteractionTarget(t) || isFeedbackOverlayActive()) return;
    if (!t || !t.closest('.pane-more-wrap, .pane-more-menu')) {
      closeAllPaneMoreMenus();
    }
  };

  const onDocKeyDown = (ev: KeyboardEvent): void => {
    if (ev.key === 'Escape' && !isFeedbackOverlayActive()) {
      closeAllPaneMoreMenus();
    }
  };

  if (typeof window !== 'undefined') {
    window.addEventListener('resize', onResize);
  }
  if (typeof document !== 'undefined') {
    document.addEventListener('click', onDocClick);
    document.addEventListener('keydown', onDocKeyDown);
  }

  navCtrl.wrapNavHooks();
  navCtrl.wrapTmuxHooks();

  const scrollTrackedStages = new WeakSet<HTMLElement>();
  const ensureStageScrollTracked = (stage: HTMLElement): void => {
    if (scrollTrackedStages.has(stage)) return;
    scrollTrackedStages.add(stage);
    stage.dataset.scrollTracked = '1';
    stage.addEventListener(
      'scroll',
      (ev: Event) => {
        const target = ev.target as HTMLElement | null;
        if (!target || !(target instanceof HTMLElement)) return;
        if (target.classList.contains('is-phone-stack')) {
          const wid = target.dataset.winId;
          if (wid) state.savedStackScroll.set(wid, target.scrollTop);
        } else if (target.classList.contains('pane-body')) {
          const pid = target.closest<HTMLElement>('.pane[data-pane-id]')?.dataset.paneId;
          if (pid) {
            const top = target.scrollTop;
            const left = target.scrollLeft;
            if (top !== 0 || left !== 0) state.savedScroll.set(pid, { top, left });
            else state.savedScroll.delete(pid);
          }
        }
      },
      { capture: true, passive: true },
    );
  };

  return {
    renderStage(stage: HTMLElement, rawWin: TmuxWindowRef, rawHelpers: TmuxStageHelpers): void {
      ensureStageScrollTracked(stage);
      navCtrl.wrapNavHooks();
      navCtrl.wrapTmuxHooks();
      renderStageImpl(state, hostWithDrag, navCtrl.callbacks, stage, rawWin, rawHelpers);
      overlay.sync();
    },
    preCaptureStageScroll(): void {
      const stage = typeof document !== 'undefined' ? document.getElementById('stage') : null;
      if (stage) {
        ensureStageScrollTracked(stage);
        preCaptureStageScrollImpl(state, stage);
      }
    },
    getViewportMode,
    optimisticStageWindow: navCtrl.optimisticStageWindow,
    effectiveWindowId(rawWinId?: string | null): string | null | undefined {
      let winId = rawWinId ?? null;
      const holdBootWin = Boolean(
        state.bootTargetWinId && (state.bootRestoring || Date.now() < state.bootHoldUntil),
      );
      if (holdBootWin && state.bootTargetWinId && winId !== state.bootTargetWinId) {
        const bootWin = findTmuxWindow(hostWithDrag, state.bootTargetWinId);
        if (bootWin) return bootWin.id;
      }
      if (state.pendingOptimisticWin) {
        if (Date.now() >= state.pendingOptimisticWin.until || winId === state.pendingOptimisticWin.id) {
          state.pendingOptimisticWin = null;
        } else {
          const optWin = findTmuxWindow(hostWithDrag, state.pendingOptimisticWin.id);
          if (optWin) winId = optWin.id;
          else state.pendingOptimisticWin = null;
        }
      }
      if (state.explicitWinGuard) {
        const rawWinObj = winId ? findTmuxWindow(hostWithDrag, winId) : null;
        const isOptSettingsMatch =
          state.explicitWinGuard.win.id === '__opt_settings__' &&
          rawWinObj &&
          ((typeof rawWinObj.name === 'string' && rawWinObj.name.trim().toLowerCase() === 'settings') ||
            collectPanes(rawWinObj.root).some((p) => p.kind === 'settings'));
        if (Date.now() >= state.explicitWinGuard.until || isOptSettingsMatch) {
          state.explicitWinGuard = null;
        } else if (winId !== state.explicitWinGuard.win.id) {
          winId = state.explicitWinGuard.win.id;
        }
      }
      return winId;
    },
    clearExplicitWinGuard(): void {
      if (!state.bootRestoring) {
        navCtrl.cancelBootRestore();
      }
      state.explicitWinGuard = null;
      state.pendingOptimisticWin = null;
    },
    wrapNavHooks: navCtrl.wrapNavHooks,
    wrapTmuxHooks: navCtrl.wrapTmuxHooks,
    drag,
    overlay,
    viewState: {
      read: (): PersistedWorkspaceViewState | null =>
        readPersistedViewState(resolveActiveStoreId(hostWithDrag)),
      patch: (patch: Partial<PersistedWorkspaceViewState>): PersistedWorkspaceViewState | null =>
        writePersistedViewState(resolveActiveStoreId(hostWithDrag), patch),
      urlParams: () => readWorkspaceViewUrlParams(),
    },
    destroy(): void {
      if (resizeTimer !== null) {
        window.clearTimeout(resizeTimer);
        resizeTimer = null;
      }
      if (typeof window !== 'undefined') {
        window.removeEventListener('resize', onResize);
      }
      if (typeof document !== 'undefined') {
        document.removeEventListener('click', onDocClick);
        document.removeEventListener('keydown', onDocKeyDown);
      }
      overlay.destroy();
      drag.destroy();
      navCtrl.destroy();
    },
  };
}
