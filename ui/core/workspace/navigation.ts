import { propose } from '@imp/doors';
import { WORKSPACE_DOORS } from './actions';
import type { ChromeCallbacks } from './chrome';
import {
  clearForeignWindowQueryParams,
  collectPanes,
  extractSlackSpecFromPanes,
  findChannelWindow,
  findTmuxWindow,
  findUsageWindow,
  getViewportMode,
  isSlackMobileNav,
  isSlackWindowRef,
  pruneBlankPanesFromWin,
  readPersistedViewState,
  readWorkspaceViewUrlParams,
  recordStaleBlankPanesForWindow,
  resolveActiveStoreId,
  stageWinConfirmKey,
  syncSlackUrlParams,
  writePersistedViewState,
} from './layout';
import { renderStage } from './stage';
import type {
  BackHandlerSlot,
  ImpBackBridge,
  WorkspaceHostAdapter,
  WorkspaceState,
} from './types';

const MAX_NAV_TRAIL = 24;

function normalizeSlackChannelTag(raw: unknown): string {
  return typeof raw === 'string' ? raw.trim().replace(/^#+/, '').toLowerCase() : '';
}

function notifyNavChanged(host: WorkspaceHostAdapter): void {
  const bridge = host.backBridge();
  if (bridge) {
    bridge.notifyChange();
    return;
  }
  try {
    window.dispatchEvent(new CustomEvent('imp:nav-change'));
  } catch {
    // Ignore custom event errors in minimal DOM harnesses.
  }
}

function lastActiveHistorySeq(state: WorkspaceState, host: WorkspaceHostAdapter): number {
  for (let i = state.backHandlerSlots.length - 1; i >= 0; i -= 1) {
    const s = state.backHandlerSlots[i].seq;
    if (s !== null) return s;
  }
  const navApi = host.nav();
  const idx = navApi?.cursor ? navApi.cursor() : Math.max(0, (navApi?.trail().length ?? 1) - 1);
  return state.trailSeqs[idx] ?? state.trailSeqs[state.trailSeqs.length - 1] ?? 0;
}

function trailEntrySig(entry: NavTrailEntry | undefined): string {
  if (!entry) return '';
  return [
    entry.windowId,
    entry.label,
    entry.focusNodeId || '',
    entry.focusProjectId || '',
    entry.focusAgentId || '',
    entry.focusTag || '',
    entry.focusChannelTag || '',
    entry.focusThreadRootId || '',
  ].join('|');
}

function hasServerFloatingOmni(host: WorkspaceHostAdapter): boolean {
  const snap = host.tmuxState();
  const st = snap?.state as { floating?: TmuxFloatingDesc[] } | undefined;
  return Boolean(st?.floating?.some((f) => f.kind === 'omni' || f.id === 'omni'));
}

function setClientFloatingOmni(
  host: WorkspaceHostAdapter,
  open: boolean,
  payload?: TmuxCmdPayload,
): void {
  const cur = host.getFloating();
  const filtered = cur.filter(
    (entry) => typeof entry === 'function' || (entry.kind !== 'omni' && entry.id !== 'omni'),
  );
  if (open && !hasServerFloatingOmni(host)) {
    filtered.push({
      id: payload?.id || 'omni',
      kind: 'omni',
      title: payload?.title || 'Omni',
      spec: payload?.spec || { dock: 'modal' },
    });
  }
  host.setFloating(filtered);
}

function pickDetailPaneForSelect(
  win: TmuxWindowRef,
  srcPaneId: string,
  payload: Record<string, unknown>,
): string | null {
  const panes = collectPanes(win.root);
  const srcPane = panes.find((p) => p.id === srcPaneId);
  const hasThread = typeof payload.thread_id === 'string' && payload.thread_id.length > 0;
  const hasThreadRoot =
    typeof payload.thread_root_id === 'string' && payload.thread_root_id.trim().length > 0;
  const hasChannelTag =
    typeof payload.channel_tag === 'string' && payload.channel_tag.trim().length > 0;
  const slackView = typeof payload.slack_view === 'string' ? payload.slack_view : '';
  const hasNode = typeof payload.node_id === 'string' && payload.node_id.length > 0;
  const hasProject = typeof payload.project_id === 'string' && payload.project_id.length > 0;
  const hasAgent = typeof payload.agent_id === 'string' && payload.agent_id.length > 0;
  const hasModel = typeof payload.model_id === 'string' && payload.model_id.length > 0;
  const hasTag = typeof payload.tag === 'string' && payload.tag.length > 0;

  let order: string[] = [];
  if (slackView === 'channels') {
    order = ['channels'];
  } else if (slackView === 'channel-feed') {
    order = ['channel-feed'];
  } else if (hasThreadRoot) {
    order = ['thread'];
  } else if (hasChannelTag && (srcPane?.kind === 'channels' || srcPane?.kind === 'thread')) {
    order = ['channel-feed'];
  } else if (srcPane?.kind === 'thread' && payload.thread_root_id === null) {
    order = ['channel-feed'];
  } else if (hasThread && srcPane?.kind !== 'conversation') {
    order = ['conversation', 'node-detail'];
  } else if (srcPane?.kind === 'projects' || hasProject) {
    order = ['project-detail', 'node-detail', 'nodes'];
  } else if (srcPane?.kind === 'models' || hasModel) {
    order = ['model-agents', 'usage-quota'];
  } else if (srcPane?.kind === 'nodes') {
    order = ['node-detail', 'conversation', 'agent-detail'];
  } else if (srcPane?.kind === 'agents') {
    order = ['agent-detail', 'trajectory', 'conversation'];
  } else if (srcPane?.kind === 'edges') {
    order = hasNode ? ['node-detail', 'conversation', 'agent-detail'] : ['agent-detail', 'node-detail'];
  } else if (srcPane?.kind === 'tags' || hasTag) {
    order = ['nodes', 'node-detail'];
  } else if (srcPane?.kind === 'node-detail' && hasAgent) {
    order = ['agent-detail', 'conversation'];
  } else if (srcPane?.kind === 'agent-detail' && hasNode) {
    order = ['node-detail', 'conversation'];
  } else if (hasNode) {
    order = ['node-detail', 'conversation'];
  } else if (hasAgent) {
    order = ['agent-detail', 'conversation'];
  }

  for (const k of order) {
    const hit = panes.find((p) => p.kind === k && p.id !== srcPaneId);
    if (hit) return hit.id;
  }
  return null;
}

export function createNavigationController(
  state: WorkspaceState,
  host: WorkspaceHostAdapter,
): {
  callbacks: ChromeCallbacks;
  cancelBootRestore: () => void;
  optimisticStageWindow: (winId: string) => boolean;
  activatePane: ChromeCallbacks['activatePane'];
  wrapNavHooks: () => void;
  wrapTmuxHooks: () => void;
  destroy: () => void;
} {
  let popstateHandler: ((ev: PopStateEvent) => void) | null = null;
  let slackBackClickHandler: ((ev: MouseEvent) => void) | null = null;
  let internalRestoreCmdDepth = 0;
  let bootRestoreCancelled = false;
  if (typeof window !== 'undefined') {
    window.setTimeout(() => {
      const url = '/widgets/settings/index.js';
      void (import(url) as Promise<unknown>).catch(() => undefined);
    }, 0);
  }

  const rerender = (): void => {
    host.getRerender()?.();
  };

  function applyHistoryWrite(seq: number, push: boolean, overlay?: string): void {
    try {
      const cur =
        window.history.state && typeof window.history.state === 'object'
          ? (window.history.state as Record<string, unknown>)
          : {};
      const topSlot = state.backHandlerSlots[state.backHandlerSlots.length - 1];
      const replaceBuriedSlot = Boolean(
        push &&
          !overlay &&
          topSlot &&
          topSlot.seq !== null &&
          cur.impNavSession === state.navHistorySession &&
          cur.impNavSeq === topSlot.seq,
      );
      if (push && !overlay) {
        for (const slot of state.backHandlerSlots) {
          slot.seq = null;
        }
      }
      const nextState: Record<string, unknown> = {
        ...cur,
        impNavSession: state.navHistorySession,
        impNavSeq: seq,
      };
      if (overlay) nextState.impNavOverlay = overlay;
      else delete nextState.impNavOverlay;
      if (push && !replaceBuriedSlot) {
        window.history.pushState(nextState, '');
      } else if (
        cur.impNavSession !== state.navHistorySession ||
        cur.impNavSeq !== seq ||
        (overlay ? cur.impNavOverlay !== overlay : 'impNavOverlay' in cur)
      ) {
        window.history.replaceState(nextState, '', window.location.href);
      }
    } catch {
      // Ignore history restrictions in non-browser harnesses.
    }
  }

  function drainHistoryQueue(): void {
    while (!state.inFlightPop && state.historyQueue.length > 0) {
      const op = state.historyQueue.shift()!;
      if (op.kind === 'push' || op.kind === 'replace') {
        applyHistoryWrite(op.seq, op.kind === 'push', op.overlay);
      } else if (op.delta !== 0) {
        const timer = window.setTimeout(() => {
          state.inFlightPop = null;
          drainHistoryQueue();
        }, 120);
        state.inFlightPop = { expectedSeq: op.expectedSeq, timer };
        try {
          window.history.go(op.delta);
        } catch {
          window.clearTimeout(timer);
          state.inFlightPop = null;
        }
      }
    }
  }

  function enqueueHistoryWrite(
    seq: number,
    push: boolean,
    overlay?: string,
    cancelId?: number,
  ): void {
    state.historyQueue.push(
      push ? { kind: 'push', seq, overlay, cancelId } : { kind: 'replace', seq, overlay },
    );
    drainHistoryQueue();
  }

  function enqueueHistoryGo(delta: number, expectedSeq: number): void {
    if (delta === 0) return;
    state.currentHistorySeq = expectedSeq;
    state.historyQueue.push({ kind: 'go', delta, expectedSeq });
    drainHistoryQueue();
  }

  function cancelOrPopOverlaySlot(slot: BackHandlerSlot): void {
    const seq = slot.seq;
    slot.seq = null;
    if (seq === null || state.handlingPopstate) return;

    const queuedIdx = state.historyQueue.findIndex(
      (op) => op.kind === 'push' && op.cancelId === slot.id,
    );
    if (queuedIdx >= 0) {
      state.historyQueue.splice(queuedIdx, 1);
      if (state.currentHistorySeq === seq) {
        state.currentHistorySeq = lastActiveHistorySeq(state, host);
      }
      return;
    }

    if (state.currentHistorySeq !== seq) return;
    enqueueHistoryGo(-1, lastActiveHistorySeq(state, host));
  }

  function syncBrowserHistoryFromTrail(): void {
    const navApi = host.nav();
    if (!navApi) return;
    const trail = navApi.trail();
    if (trail.length === 0) return;
    const topSig = trailEntrySig(trail[trail.length - 1]);

    if (state.trailSeqs.length === 0) {
      const rootSeq = 0;
      state.trailSeqs.push(rootSeq);
      state.currentHistorySeq = rootSeq;
      enqueueHistoryWrite(rootSeq, false);
      for (let i = 1; i < trail.length; i += 1) {
        const seq = state.nextHistorySeq++;
        state.trailSeqs.push(seq);
        state.currentHistorySeq = seq;
        enqueueHistoryWrite(seq, true);
      }
      state.lastSyncedTopSig = topSig;
      notifyNavChanged(host);
      return;
    }

    if (state.restoringTrail || state.handlingPopstate) {
      state.lastSyncedTopSig = topSig;
      notifyNavChanged(host);
      return;
    }

    if (trail.length > state.trailSeqs.length) {
      while (state.trailSeqs.length < trail.length) {
        const seq = state.nextHistorySeq++;
        state.trailSeqs.push(seq);
        state.currentHistorySeq = seq;
        enqueueHistoryWrite(seq, true);
      }
      state.lastSyncedTopSig = topSig;
      notifyNavChanged(host);
      return;
    }

    if (
      trail.length === MAX_NAV_TRAIL &&
      state.trailSeqs.length === MAX_NAV_TRAIL &&
      topSig !== state.lastSyncedTopSig
    ) {
      const seq = state.nextHistorySeq++;
      state.trailSeqs = [...state.trailSeqs.slice(1), seq];
      state.currentHistorySeq = seq;
      state.lastSyncedTopSig = topSig;
      enqueueHistoryWrite(seq, true);
      notifyNavChanged(host);
    }
  }

  function registerTrackedBackHandler(
    origRegister: ImpBackBridge['register'] | undefined,
    handler: () => boolean | void | Promise<boolean | void>,
  ): () => void {
    const unregInner = origRegister ? origRegister(handler) : (): void => {};
    const slot: BackHandlerSlot = { id: state.nextBackSlotId++, seq: null };
    state.backHandlerSlots.push(slot);
    if (!state.handlingPopstate) {
      const seq = state.nextHistorySeq++;
      slot.seq = seq;
      state.currentHistorySeq = seq;
      enqueueHistoryWrite(seq, true, 'handler', slot.id);
    }
    notifyNavChanged(host);

    let done = false;
    return (): void => {
      if (done) return;
      done = true;
      unregInner();
      const idx = state.backHandlerSlots.findIndex((s) => s.id === slot.id);
      if (idx >= 0) state.backHandlerSlots.splice(idx, 1);
      cancelOrPopOverlaySlot(slot);
      notifyNavChanged(host);
    };
  }

  async function closeOmniFromBack(): Promise<void> {
    const unreg = state.unregisterOmniBack;
    state.unregisterOmniBack = null;
    unreg?.();
    const onServer = hasServerFloatingOmni(host);
    setClientFloatingOmni(host, false);
    const run = host.getRunCmd();
    if (onServer && typeof run === 'function') {
      await propose(WORKSPACE_DOORS.closeFloating, { runCmd: run, target: 'omni' });
    } else {
      rerender();
    }
  }

  async function restoreSlackTrailSelection(
    targetEntry: NavTrailEntry | undefined,
    targetWinId: string | undefined,
    savedPaneId: string | undefined,
    isCurrentSeq: () => boolean,
  ): Promise<void> {
    if (!targetEntry || !isCurrentSeq()) return;
    const win = findTmuxWindow(host, targetWinId || targetEntry.windowId) || state.latestWin;
    const panes = win ? collectPanes(win.root) : [];
    const isSlackWin = panes.some(
      (p) => p.kind === 'channels' || p.kind === 'channel-feed' || p.kind === 'thread',
    );
    if (!isSlackWin || targetEntry.focusChannelTag !== undefined) return;

    const curSpecCh =
      panes
        .map((p) => normalizeSlackChannelTag(p.spec?.channel_tag))
        .find((v) => v.length > 0) || undefined;
    const curSpecTr =
      panes
        .map((p) =>
          p.spec && typeof p.spec.thread_root_id === 'string' ? p.spec.thread_root_id.trim() : '',
        )
        .find((v) => v.length > 0) || null;

    const nonDefaultInitial =
      state.initialSlackChannel && state.initialSlackChannel !== 'general'
        ? state.initialSlackChannel
        : undefined;
    const desiredCh =
      targetEntry.focusChannelTag ??
      (nonDefaultInitial || (curSpecCh ? 'general' : undefined));
    const desiredTr = targetEntry.focusThreadRootId ?? null;
    if (curSpecCh === desiredCh && curSpecTr === desiredTr) return;

    const paneId = savedPaneId || win?.active_pane || panes[0]?.id || 'p1';
    const payload: Record<string, unknown> = {
      window: targetEntry.windowId,
      pane: paneId,
      thread_root_id: desiredTr,
      trail_restore: true,
    };
    if (desiredCh !== undefined) payload.channel_tag = desiredCh;
    state.suppressedRestoreNav = {
      windowId: targetEntry.windowId,
      channelTag: desiredCh ?? null,
      threadRootId: desiredTr,
      until: Date.now() + 2000,
    };

    if (state.latestStageHelpers?.emitUiEvent) {
      await state.latestStageHelpers.emitUiEvent('pane.select', payload, 10);
    } else {
      await host.emit('pane.select', payload, 10);
    }
  }

  async function handleBrowserPopstate(ev: PopStateEvent): Promise<void> {
    const st = ev.state as Record<string, unknown> | null | undefined;
    if (st && st.__impDeepLink) return;
    const evSession = st && typeof st.impNavSession === 'string' ? st.impNavSession : null;
    const evSeq = st && typeof st.impNavSeq === 'number' ? st.impNavSeq : null;

    if (state.inFlightPop) {
      const matched =
        evSession === state.navHistorySession && evSeq === state.inFlightPop.expectedSeq;
      window.clearTimeout(state.inFlightPop.timer);
      state.inFlightPop = null;
      drainHistoryQueue();
      if (matched) {
        notifyNavChanged(host);
        return;
      }
    }

    const topSlot = state.backHandlerSlots[state.backHandlerSlots.length - 1];
    const consumedSlot = Boolean(topSlot && topSlot.seq !== null && evSeq !== topSlot.seq);
    if (consumedSlot && topSlot) {
      topSlot.seq = null;
    }

    let cancelled = false;
    try {
      cancelled = !window.dispatchEvent(
        new CustomEvent('imp:popstate', { cancelable: true, detail: { state: st ?? null } }),
      );
    } catch {
      cancelled = false;
    }
    if (cancelled) {
      if (evSession === state.navHistorySession && evSeq !== null) {
        state.currentHistorySeq = evSeq;
      }
      notifyNavChanged(host);
      return;
    }

    const navApi = host.nav();
    state.handlingPopstate = true;
    try {
      const bridge = host.backBridge();
      if (bridge && (await bridge.runTop())) {
        state.currentHistorySeq =
          evSession === state.navHistorySession && evSeq !== null
            ? evSeq
            : lastActiveHistorySeq(state, host);
        return;
      }
      if (!navApi) return;
      if (
        !consumedSlot &&
        evSession === state.navHistorySession &&
        evSeq !== null &&
        evSeq === state.currentHistorySeq
      ) {
        return;
      }
      const trail = navApi.trail();
      const curIdx = navApi.cursor ? navApi.cursor() : Math.max(0, trail.length - 1);
      if (evSession === state.navHistorySession && evSeq !== null) {
        state.currentHistorySeq = evSeq;
        const targetIdx = state.trailSeqs.indexOf(evSeq);
        if (targetIdx >= 0 && targetIdx !== curIdx) {
          await navApi.jump(targetIdx);
        }
      } else if ((!st || evSession === null) && trail.length > 1) {
        await navApi.jump(trail.length - 2);
      }
    } finally {
      state.handlingPopstate = false;
      notifyNavChanged(host);
    }
  }

  let explicitWinGuardSeq = 0;

  function cancelBootRestore(): void {
    bootRestoreCancelled = true;
    state.bootTargetWinId = null;
    state.bootHoldUntil = 0;
  }

  function optimisticStageWindow(winId: string, internalBoot = false): boolean {
    if (!internalBoot && internalRestoreCmdDepth === 0) {
      cancelBootRestore();
    }
    const stage = document.getElementById('stage');
    if (!stage || !state.latestStageHelpers) return false;
    const isOptSettings = winId === '__opt_settings__';
    const targetWin =
      findTmuxWindow(host, winId) ||
      (isOptSettings
        ? {
            id: '__opt_settings__',
            name: 'Settings',
            active_pane: '__opt_settings_pane__',
            root: {
              node: 'pane' as const,
              id: '__opt_settings_pane__',
              kind: 'settings',
              title: 'Settings',
              spec: {},
            },
          }
        : null);
    if (!targetWin) return false;
    if (stage.dataset.renderedWinId !== targetWin.id) {
      state.pendingOptimisticWin = null;
      if (isOptSettings) {
        explicitWinGuardSeq += 1;
        state.explicitWinGuard = { win: targetWin, until: Date.now() + 2500 };
      } else {
        state.explicitWinGuard = null;
      }
      renderStage(state, host, callbacks, stage, targetWin, state.latestStageHelpers);
      state.optimisticStageConfirmKey = stageWinConfirmKey(host, targetWin);
      state.optimisticStageUntil = Date.now() + 2000;
      if (!isOptSettings) {
        state.pendingOptimisticWin = { id: targetWin.id, until: Date.now() + 2000 };
      }
      const isSettingsTarget =
        isOptSettings ||
        (typeof targetWin.name === 'string' && targetWin.name.trim().toLowerCase() === 'settings') ||
        collectPanes(targetWin.root).some((p) => p.kind === 'settings');
      document
        .querySelectorAll<HTMLButtonElement>('#settingsBtn, [data-widget="settings-btn"] button, button.w-settings-btn')
        .forEach((btn) => {
          btn.classList.toggle('active', isSettingsTarget);
          btn.setAttribute('aria-pressed', isSettingsTarget ? 'true' : 'false');
        });
    }
    return true;
  }

  function activatePane(
    win: TmuxWindowRef,
    paneId: string,
    helpers: TmuxStageHelpers,
    slideDir?: -1 | 1,
    distancePx?: number,
  ): void {
    if (slideDir) {
      state.pendingPaneSlide = {
        winId: win.id,
        targetPaneId: paneId,
        dir: slideDir,
        distancePx,
        until: Date.now() + 900,
      };
    }
    const trail = host.nav()?.trail() || [];
    if (trail.length > 0 && trail[trail.length - 1].windowId === win.id) {
      state.trailPanes[trail.length - 1] = { windowId: win.id, paneId };
    }
    void propose(WORKSPACE_DOORS.selectPane, { runCmd: helpers.runCmd, target: paneId });
  }

  function persistCurrentView(
    win: TmuxWindowRef,
    slackOverrides?: {
      channelTag?: string | null;
      threadRootId?: string | null;
      slackView?: 'channels' | 'channel-feed' | 'thread' | null;
      forceWindowParam?: boolean;
    },
  ): void {
    const storeId = resolveActiveStoreId(host);
    const panes = collectPanes(win.root);
    const isSlack = isSlackWindowRef(win);
    if (isSlack) {
      const srv = extractSlackSpecFromPanes(panes);
      const activePane = panes.find((p) => p.id === win.active_pane);
      const mobileActiveView =
        isSlackMobileNav(panes) &&
        activePane &&
        (activePane.kind === 'channels' ||
          activePane.kind === 'channel-feed' ||
          activePane.kind === 'thread')
          ? activePane.kind
          : null;
      const channelTag =
        slackOverrides && slackOverrides.channelTag !== undefined
          ? slackOverrides.channelTag
          : srv.channelTag || 'general';
      const threadRootId =
        slackOverrides && slackOverrides.threadRootId !== undefined
          ? slackOverrides.threadRootId
          : srv.threadRootId;
      const slackView =
        slackOverrides && slackOverrides.slackView !== undefined
          ? slackOverrides.slackView
          : srv.slackView || mobileActiveView;
      const sig = `${storeId}|${win.id}|${win.name || ''}|${channelTag || ''}|${threadRootId || ''}|${slackView || ''}`;
      if (sig !== state.lastPersistedViewSig) {
        state.lastPersistedViewSig = sig;
        writePersistedViewState(storeId, {
          windowId: win.id,
          windowName: win.name,
          channelTag: channelTag || 'general',
          threadRootId: threadRootId ?? null,
          slackView: slackView ?? null,
        });
      }
      syncSlackUrlParams(win, {
        channelTag: channelTag || 'general',
        threadRootId: threadRootId ?? null,
        slackView: slackView ?? null,
        forceWindowParam: slackOverrides?.forceWindowParam,
      });
      return;
    }
    const sig = `${storeId}|${win.id}|${win.name || ''}`;
    if (sig !== state.lastPersistedViewSig) {
      state.lastPersistedViewSig = sig;
      writePersistedViewState(storeId, {
        windowId: win.id,
        windowName: win.name,
      });
    }
  }

  function syncViewPersistence(win: TmuxWindowRef): void {
    if (!state.bootRestoreDone) {
      const runCmd = host.getRunCmd();
      const tmuxSt = host.tmuxState()?.state as { sessions?: TmuxSessionRef[] } | undefined;
      if (typeof runCmd !== 'function' || !tmuxSt?.sessions?.length) return;
      state.bootRestoreDone = true;

      for (const s of tmuxSt.sessions) {
        for (const w of s.windows || []) {
          for (const stalePid of recordStaleBlankPanesForWindow(state, w)) {
            void Promise.resolve(runCmd({ cmd: 'kill-pane', target: stalePid })).catch(() => {});
          }
        }
      }

      const urlParams = readWorkspaceViewUrlParams();
      const storeId = resolveActiveStoreId(host);
      const persisted = readPersistedViewState(storeId);
      const isUsageWinName = Boolean(
        urlParams.window && /^usage(?:\s*&\s*quota(?:\s*explorer)?)?$/i.test(urlParams.window),
      );
      const isUsageTarget = Boolean(
        isUsageWinName || (!urlParams.window && urlParams.hasUsage),
      );
      const hasUrlTarget = Boolean(
        urlParams.window ||
          isUsageTarget ||
          urlParams.channel ||
          urlParams.thread ||
          urlParams.slackView,
      );
      if (!hasUrlTarget && !persisted) {
        persistCurrentView(win);
        return;
      }

      const persistedWin =
        (persisted?.windowId ? findTmuxWindow(host, persisted.windowId) : null) ||
        (persisted?.windowName ? findTmuxWindow(host, persisted.windowName) : null);
      const hasChannelUrlParams = Boolean(
        urlParams.channel || urlParams.thread || urlParams.slackView,
      );
      const fallbackChannelWin = hasChannelUrlParams
        ? isSlackWindowRef(win)
          ? win
          : !urlParams.window && isSlackWindowRef(persistedWin)
            ? persistedWin
            : findChannelWindow(host)
        : null;
      const targetWin = urlParams.window
        ? findTmuxWindow(host, urlParams.window) ||
          (isUsageTarget ? findUsageWindow(host) : null) ||
          fallbackChannelWin
        : (isUsageTarget ? findUsageWindow(host) : null) || fallbackChannelWin || persistedWin;
      const effWin = pruneBlankPanesFromWin(state, targetWin || win);
      const effPanes = collectPanes(effWin.root);
      const effHasSlack = isSlackWindowRef(effWin);
      const needWinSwitch = Boolean(targetWin && targetWin.id !== win.id);
      const needPresetUsage = Boolean(isUsageTarget && !targetWin);

      let desiredCh: string | null = null;
      let desiredThread: string | null = null;
      let desiredSlackView: 'channels' | 'channel-feed' | 'thread' | null = null;
      let needSlackSelect = false;

      if (effHasSlack) {
        const srv = extractSlackSpecFromPanes(effPanes);
        desiredCh =
          urlParams.channel ||
          (!srv.channelTag && persisted?.channelTag ? persisted.channelTag : srv.channelTag) ||
          null;
        if (urlParams.thread !== undefined) {
          desiredThread = urlParams.thread || null;
        } else if (urlParams.channel && urlParams.channel !== srv.channelTag) {
          desiredThread = null;
        } else if (!srv.threadRootId && persisted?.threadRootId) {
          if (!desiredCh || !persisted.channelTag || desiredCh === persisted.channelTag) {
            desiredThread = persisted.threadRootId;
          } else {
            desiredThread = null;
          }
        } else {
          desiredThread = srv.threadRootId;
        }
        desiredSlackView =
          urlParams.slackView ||
          (!srv.slackView && persisted?.slackView ? persisted.slackView : srv.slackView) ||
          null;
        needSlackSelect = Boolean(
          (desiredCh && desiredCh !== srv.channelTag) ||
            (desiredThread !== srv.threadRootId &&
              (desiredThread !== null ||
                urlParams.channel !== undefined ||
                urlParams.thread !== undefined)) ||
            (desiredSlackView && desiredSlackView !== srv.slackView),
        );
      }

      if (!needWinSwitch && !needSlackSelect && !needPresetUsage) {
        if ((urlParams.window && !targetWin) || (!effHasSlack && hasChannelUrlParams)) {
          clearForeignWindowQueryParams(effWin);
        }
        persistCurrentView(
          effWin,
          effHasSlack
            ? {
                channelTag: desiredCh || 'general',
                threadRootId: desiredThread ?? null,
                slackView: desiredSlackView ?? null,
                forceWindowParam: Boolean(urlParams.window && targetWin && isSlackWindowRef(effWin)),
              }
            : undefined,
        );
        return;
      }

      state.bootRestoring = true;
      bootRestoreCancelled = false;
      state.bootTargetWinId = targetWin ? targetWin.id : null;
      state.bootHoldUntil = Date.now() + 2500;
      const callRestoreCmd = (cmdPayload: TmuxCmdPayload | string): Promise<void> => {
        internalRestoreCmdDepth += 1;
        try {
          return Promise.resolve(runCmd(cmdPayload)).then(() => undefined);
        } finally {
          internalRestoreCmdDepth = Math.max(0, internalRestoreCmdDepth - 1);
        }
      };
      void (async () => {
        let restoreSucceeded = false;
        try {
          if (needPresetUsage) {
            await callRestoreCmd({
              cmd: 'new-window',
              name: 'Usage',
              pane_kind: 'usage-quota',
              pane_title: 'Usage & Quota',
              pane_spec: { chrome: 'window', surface: 'base' },
            });
            if (bootRestoreCancelled) return;
            const activatedWin = findUsageWindow(host);
            if (activatedWin) {
              state.bootTargetWinId = activatedWin.id;
              optimisticStageWindow(activatedWin.id, true);
              host.nav()?.replaceInitial?.({
                label: activatedWin.name || activatedWin.id,
                windowId: activatedWin.id,
              });
              clearForeignWindowQueryParams(activatedWin);
            }
          } else if (needWinSwitch && targetWin) {
            optimisticStageWindow(targetWin.id, true);
            await callRestoreCmd({ cmd: 'select-window', target: targetWin.id });
            if (bootRestoreCancelled) return;
            host.nav()?.replaceInitial?.({
              label: targetWin.name || targetWin.id,
              windowId: targetWin.id,
              ...(effHasSlack && desiredCh
                ? {
                    focusChannelTag: desiredCh,
                    focusThreadRootId: desiredThread ?? null,
                  }
                : {}),
            });
            clearForeignWindowQueryParams(targetWin);
          }
          if (effHasSlack && needSlackSelect) {
            const targetPane =
              effPanes.find((p) => p.kind === 'channel-feed') ||
              effPanes.find((p) => p.kind === 'channels') ||
              effPanes[0];
            if (targetPane) {
              const ch = desiredCh || 'general';
              state.suppressedRestoreNav = {
                windowId: effWin.id,
                channelTag: ch,
                threadRootId: desiredThread ?? null,
                until: Date.now() + 2500,
              };
              const payload: Record<string, unknown> = {
                window: effWin.id,
                pane: targetPane.id,
                channel_tag: ch,
                thread_root_id: desiredThread ?? null,
              };
              if (desiredSlackView) payload.slack_view = desiredSlackView;
              if (desiredCh) state.initialSlackChannel = desiredCh;
              await host.emit('pane.select', payload, 10);
              if (bootRestoreCancelled) return;
              if (
                isSlackMobileNav(effPanes) &&
                (urlParams.slackView ||
                  (persisted?.windowId === effWin.id && desiredSlackView))
              ) {
                const targetKind =
                  desiredSlackView === 'thread' || (!desiredSlackView && desiredThread)
                    ? 'thread'
                    : desiredSlackView === 'channels'
                      ? 'channels'
                      : 'channel-feed';
                const viewPane = effPanes.find((p) => p.kind === targetKind);
                if (viewPane && effWin.active_pane !== viewPane.id) {
                  await callRestoreCmd({ cmd: 'select-pane', target: viewPane.id });
                }
              }
            }
          }
          restoreSucceeded = true;
        } catch {
          // Non-fatal: keep live server state if restore RPC fails.
        } finally {
          const bootWinId = state.bootTargetWinId;
          state.bootRestoring = false;
          if (!restoreSucceeded || bootRestoreCancelled) {
            if (!bootRestoreCancelled) {
              state.bootTargetWinId = null;
              state.bootHoldUntil = 0;
            }
          } else {
            const curSt = host.tmuxState()?.state as
              | { active_session?: string; sessions?: TmuxSessionRef[] }
              | undefined;
            const curSess =
              curSt?.sessions?.find((s) => s.id === curSt.active_session) || curSt?.sessions?.[0];
            const bootWin = bootWinId ? findTmuxWindow(host, bootWinId) : null;
            const curWin = curSess?.active_window ? findTmuxWindow(host, curSess.active_window) : null;
            const finalWin =
              bootWin ||
              curWin ||
              findTmuxWindow(host, effWin.id) ||
              effWin;
            if (needWinSwitch || (needPresetUsage && bootWin)) {
              state.bootTargetWinId = finalWin.id;
              state.bootHoldUntil = Date.now() + 1500;
            } else {
              state.bootTargetWinId = null;
              state.bootHoldUntil = 0;
            }
            persistCurrentView(
              finalWin,
              finalWin.id === effWin.id && effHasSlack
                ? {
                    channelTag: desiredCh || 'general',
                    threadRootId: desiredThread ?? null,
                    slackView: desiredSlackView ?? null,
                    forceWindowParam: Boolean(
                      urlParams.window && targetWin && isSlackWindowRef(finalWin),
                    ),
                  }
                : undefined,
            );
          }
        }
      })();
      return;
    }

    if (state.bootRestoring) return;
    persistCurrentView(win);
  }

  const callbacks: ChromeCallbacks = {
    rerender,
    activatePane,
    optimisticStageWindow,
    syncBrowserHistoryFromTrail,
    syncViewPersistence,
  };

  function wrapNavHooks(): void {
    if (state.navWrapped) return;
    const origOnNav = host.getOnNav();
    const navApi = host.nav();
    if (typeof origOnNav !== 'function' || !navApi) return;
    state.navWrapped = true;

    const origPush = navApi.push.bind(navApi);
    const origBack = navApi.back.bind(navApi);
    const origForward = navApi.forward ? navApi.forward.bind(navApi) : null;
    const origJump = navApi.jump.bind(navApi);

    if (!state.popstateListenerAttached) {
      state.popstateListenerAttached = true;
      popstateHandler = (ev: PopStateEvent) => {
        void handleBrowserPopstate(ev);
      };
      window.addEventListener('popstate', popstateHandler);
    }

    if (!state.slackBackCaptureAttached) {
      state.slackBackCaptureAttached = true;
      slackBackClickHandler = (ev: MouseEvent) => {
        const btn = (ev.target as Element | null)?.closest<HTMLButtonElement>('button.w-slack-back');
        if (!btn) return;
        const act = btn.dataset.action || '';
        if (act !== 'channel-nav-channels' && act !== 'channel-nav-back') return;
        const curNav = host.nav();
        if (!curNav || typeof curNav.trail !== 'function') return;
        const t = curNav.trail();
        const cur = t[t.length - 1];
        const prev = t[t.length - 2];
        if (!cur || !prev || cur.windowId !== prev.windowId) return;
        const matchChannels =
          act === 'channel-nav-channels' && prev.label === 'Channels' && !prev.focusThreadRootId;
        const matchThreadBack =
          act === 'channel-nav-back' && Boolean(cur.focusThreadRootId) && !prev.focusThreadRootId;
        if (!matchChannels && !matchThreadBack) return;
        ev.preventDefault();
        ev.stopPropagation();
        ev.stopImmediatePropagation();
        void curNav.back();
      };
      document.addEventListener('click', slackBackClickHandler, true);
    }

    const bridge = host.backBridge();
    if (bridge && !state.bridgeWrapped) {
      state.bridgeWrapped = true;
      const origBridgeRegister = bridge.register;
      bridge.register = (handler) => registerTrackedBackHandler(origBridgeRegister, handler);
    }

    navApi.registerBackHandler = (handler) =>
      bridge ? bridge.register(handler) : registerTrackedBackHandler(undefined, handler);

    navApi.push = (entry: NavTrailEntry): void => {
      if (state.restoringTrail) {
        state.activeNavJumpSeq += 1;
        state.activeJumpTargetWinId = null;
        state.restoringTrail = false;
      }
      const prevCursor = navApi.cursor ? navApi.cursor() : Math.max(0, navApi.trail().length - 1);
      origPush(entry);
      const nextLen = navApi.trail().length;
      if (nextLen > prevCursor + 1) {
        state.trailSeqs = state.trailSeqs.slice(0, prevCursor + 1);
        state.trailPanes = state.trailPanes.slice(0, prevCursor + 1);
      }
      syncBrowserHistoryFromTrail();
    };

    syncBrowserHistoryFromTrail();

    navApi.jump = async (idx: number): Promise<void> => {
      state.pendingOptimisticPane = null;
      bootRestoreCancelled = true;
      state.bootTargetWinId = null;
      state.bootHoldUntil = 0;
      const seq = ++state.activeNavJumpSeq;
      const allEntries = navApi.allEntries ? navApi.allEntries() : navApi.trail();
      const targetEntry = allEntries[idx];
      if (!targetEntry) return;
      const targetWinId = targetEntry.windowId;
      state.activeJumpTargetWinId = targetWinId || null;
      const saved = state.trailPanes[idx];
      const prevIdx = navApi.cursor ? navApi.cursor() : Math.max(0, state.trailSeqs.length - 1);
      state.lastSyncedTopSig = trailEntrySig(targetEntry);
      if (!state.handlingPopstate && idx >= 0 && idx !== prevIdx) {
        enqueueHistoryGo(idx - prevIdx, state.trailSeqs[idx] ?? 0);
      }
      state.handlingPopstate = false;
      state.restoringTrail = true;
      notifyNavChanged(host);
      try {
        if (document.querySelector('#floatingLayer [data-widget-kind="popup"]')) {
          await host.closePopup();
        }
        await origJump(idx);
        if (seq !== state.activeNavJumpSeq) return;
        if (targetWinId) {
          clearForeignWindowQueryParams(findTmuxWindow(host, targetWinId) || state.latestWin);
        }
        await restoreSlackTrailSelection(
          targetEntry,
          targetWinId,
          saved?.paneId,
          () => seq === state.activeNavJumpSeq,
        );
        if (seq !== state.activeNavJumpSeq) return;
        const runCmd = host.getRunCmd();
        if (
          saved &&
          saved.paneId &&
          (!targetWinId || (saved.windowId === targetWinId && state.latestWin?.id === targetWinId)) &&
          typeof runCmd === 'function'
        ) {
          if (getViewportMode() === 'phone') {
            state.pendingFocusPaneId = saved.paneId;
          }
          await propose(WORKSPACE_DOORS.selectPane, { runCmd, target: saved.paneId });
        }
      } finally {
        if (seq === state.activeNavJumpSeq) {
          state.activeJumpTargetWinId = null;
          state.restoringTrail = false;
          notifyNavChanged(host);
        }
      }
    };

    const origCancelJump = (navApi as { cancelJump?: () => void }).cancelJump?.bind(navApi);
    (navApi as { cancelJump?: () => void }).cancelJump = (): void => {
      state.activeNavJumpSeq += 1;
      state.activeJumpTargetWinId = null;
      state.restoringTrail = false;
      origCancelJump?.();
    };

    navApi.back = async (): Promise<void> => {
      const curBridge = host.backBridge();
      if (curBridge && curBridge.hasHandlers()) {
        const topSlot = state.backHandlerSlots[state.backHandlerSlots.length - 1];
        if (await curBridge.runTop()) {
          if (topSlot && state.backHandlerSlots.includes(topSlot) && topSlot.seq !== null) {
            cancelOrPopOverlaySlot(topSlot);
          }
          notifyNavChanged(host);
          return;
        }
      }
      const t = navApi.trail();
      if (t.length > 1) {
        await navApi.jump(t.length - 2);
      } else {
        await origBack();
      }
    };

    navApi.forward = async (): Promise<void> => {
      if (navApi.canForward?.()) {
        await navApi.jump(navApi.trail().length);
      } else if (origForward) {
        await origForward();
      }
    };

    host.setOnNav(
      (
        eventKind: string,
        payload: Record<string, unknown>,
        navCtx?: Partial<TmuxWidgetContext>,
      ): void => {
        if (
          state.bootRestoring &&
          (eventKind === 'window.selected' || eventKind === 'select-window')
        ) {
          return;
        }
        if (state.suppressedRestoreNav) {
          if (Date.now() >= state.suppressedRestoreNav.until) {
            state.suppressedRestoreNav = null;
          } else if (eventKind === 'pane.select') {
            const evWin =
              typeof payload.window === 'string' ? payload.window : navCtx?.win?.id || '';
            const evCh = normalizeSlackChannelTag(payload.channel_tag) || null;
            const evTr =
              typeof payload.thread_root_id === 'string' && payload.thread_root_id
                ? payload.thread_root_id.trim()
                : null;
            if (
              evWin === state.suppressedRestoreNav.windowId &&
              evCh === state.suppressedRestoreNav.channelTag &&
              evTr === state.suppressedRestoreNav.threadRootId
            ) {
              state.suppressedRestoreNav = null;
              return;
            }
          }
        }
        if (
          state.explicitWinGuard &&
          navCtx?.win &&
          eventKind !== 'pane.select' &&
          eventKind !== 'selection.changed' &&
          !(
            state.explicitWinGuard.win.id === '__opt_settings__' &&
            (state.runCmdBusy > 0 || eventKind === 'kill-window' || eventKind === 'select-window')
          )
        ) {
          const heldBack =
            state.latestWin?.id !== navCtx.win.id ||
            JSON.stringify(state.latestWin?.root || null) !== JSON.stringify(navCtx.win.root || null);
          state.explicitWinGuard = null;
          if (heldBack) {
            rerender();
          }
        }
        const beforeTrail = navApi.trail();
        const beforeAll = navApi.allEntries ? navApi.allEntries() : beforeTrail;
        const win =
          state.latestWin && (!navCtx?.win || state.latestWin.id === navCtx.win.id)
            ? state.latestWin
            : navCtx?.win || state.latestWin || undefined;
        const srcPaneId =
          (typeof payload.pane === 'string' && payload.pane) || win?.active_pane || '';

        if (
          beforeTrail.length > 0 &&
          win &&
          srcPaneId &&
          beforeTrail[beforeTrail.length - 1].windowId === win.id
        ) {
          state.trailPanes[beforeTrail.length - 1] = {
            windowId: win.id,
            paneId: srcPaneId,
          };
        }

        const isTrailRestore = payload.trail_restore === true;
        const isExplicitSlackNav =
          !isTrailRestore &&
          eventKind === 'pane.select' &&
          (payload.slack_view !== undefined ||
            payload.channel_tag !== undefined ||
            payload.thread_root_id !== undefined);
        if (state.restoringTrail && isExplicitSlackNav) {
          state.activeNavJumpSeq += 1;
          state.activeJumpTargetWinId = null;
          state.restoringTrail = false;
        }
        origOnNav(eventKind, payload, navCtx);
        if (state.restoringTrail || isTrailRestore) return;

        if (eventKind === 'kill-window') {
          const afterAll = navApi.allEntries ? navApi.allEntries() : navApi.trail();
          const afterCursor = navApi.cursor
            ? navApi.cursor()
            : Math.max(0, afterAll.length - 1);
          const used = new Set<number>();
          const nextSeqs: number[] = [];
          const nextPanes: Array<(typeof state.trailPanes)[number]> = [];
          let scanFrom = 0;
          for (const entry of afterAll) {
            const sig = trailEntrySig(entry);
            let matchedIdx = -1;
            for (let i = scanFrom; i < beforeAll.length; i += 1) {
              if (!used.has(i) && trailEntrySig(beforeAll[i]) === sig) {
                matchedIdx = i;
                break;
              }
            }
            if (matchedIdx >= 0) {
              used.add(matchedIdx);
              scanFrom = matchedIdx + 1;
              nextSeqs.push(state.trailSeqs[matchedIdx] ?? state.nextHistorySeq++);
              nextPanes.push(
                state.trailPanes[matchedIdx] ?? { windowId: entry.windowId, paneId: '' },
              );
            } else {
              nextSeqs.push(state.nextHistorySeq++);
              nextPanes.push({ windowId: entry.windowId, paneId: '' });
            }
          }
          const targetSeq = nextSeqs[afterCursor] ?? 0;
          const curHistIdx = state.trailSeqs.indexOf(state.currentHistorySeq);
          const nextHistIdx = nextSeqs.indexOf(targetSeq);
          let curPosInSurviving = -1;
          if (curHistIdx >= 0) {
            for (let i = 0; i <= curHistIdx && i < beforeAll.length; i += 1) {
              if (used.has(i)) {
                const s = state.trailSeqs[i];
                const ni = s !== undefined ? nextSeqs.indexOf(s) : -1;
                if (ni >= 0) curPosInSurviving = ni;
              }
            }
          }
          state.trailSeqs = nextSeqs;
          state.trailPanes = nextPanes;
          state.lastSyncedTopSig = trailEntrySig(afterAll[afterCursor]);
          if (targetSeq !== state.currentHistorySeq && curHistIdx >= 0 && nextHistIdx >= 0) {
            const curWasKilled = !used.has(curHistIdx);
            const delta = nextHistIdx - (curPosInSurviving + (curWasKilled ? 1 : 0));
            if (delta !== 0) {
              enqueueHistoryGo(delta, targetSeq);
            } else {
              state.currentHistorySeq = targetSeq;
              enqueueHistoryWrite(targetSeq, false);
            }
          }
          notifyNavChanged(host);
          return;
        }

        let afterTrail = navApi.trail();
        if (
          eventKind === 'pane.select' &&
          win &&
          state.bootRestoreDone &&
          !state.bootRestoring &&
          isSlackWindowRef(win) &&
          (payload.channel_tag !== undefined ||
            payload.thread_root_id !== undefined ||
            payload.slack_view !== undefined)
        ) {
          const ch =
            payload.channel_tag !== undefined
              ? normalizeSlackChannelTag(payload.channel_tag) || 'general'
              : undefined;
          const tr =
            payload.thread_root_id === null
              ? null
              : typeof payload.thread_root_id === 'string' && payload.thread_root_id.trim()
                ? payload.thread_root_id.trim()
                : undefined;
          const sv =
            payload.slack_view === 'channels' ||
            payload.slack_view === 'channel-feed' ||
            payload.slack_view === 'thread'
              ? payload.slack_view
              : undefined;
          persistCurrentView(win, {
            ...(ch !== undefined ? { channelTag: ch } : {}),
            ...(tr !== undefined ? { threadRootId: tr } : {}),
            ...(sv !== undefined ? { slackView: sv } : {}),
          });
        }
        if (eventKind === 'pane.select' && win) {
          const targetPaneId = pickDetailPaneForSelect(win, srcPaneId, payload);
          const mode = getViewportMode();
          const isSlackMobile = isSlackMobileNav(collectPanes(win.root));
          const shouldAutoFocus =
            Boolean(targetPaneId && targetPaneId !== srcPaneId) &&
            (mode === 'phone' ||
              isSlackMobile ||
              (mode === 'fold' && !state.lastVisiblePanes.has(targetPaneId!)));

          if (shouldAutoFocus && targetPaneId) {
            if (afterTrail.length === beforeTrail.length) {
              const targetPane = collectPanes(win.root).find((p) => p.id === targetPaneId);
              navApi.push({
                label: targetPane?.title || targetPaneId,
                windowId: win.id,
                focusNodeId: typeof payload.node_id === 'string' ? payload.node_id : undefined,
                focusAgentId: typeof payload.agent_id === 'string' ? payload.agent_id : undefined,
              });
              afterTrail = navApi.trail();
            }
            if (afterTrail.length > 0) {
              state.trailPanes[afterTrail.length - 1] = {
                windowId: win.id,
                paneId: targetPaneId,
              };
            }
            syncBrowserHistoryFromTrail();
            const runCmd = host.getRunCmd();
            if (typeof runCmd === 'function') {
              if (mode === 'phone' && !isSlackMobile) {
                state.pendingFocusPaneId = targetPaneId;
              }
              void propose(WORKSPACE_DOORS.selectPane, { runCmd, target: targetPaneId });
            }
            return;
          }
        }

        if (afterTrail.length > 0 && win) {
          const top = afterTrail[afterTrail.length - 1];
          state.trailPanes[afterTrail.length - 1] = {
            windowId: top.windowId,
            paneId: win.active_pane || srcPaneId,
          };
        }
        syncBrowserHistoryFromTrail();
      },
    );
  }

  function noteExplicitCommandComplete(): void {
    host.markExplicitTmuxAction(host.tmuxState());
    if (state.latestWin) {
      state.explicitWinGuard = { win: state.latestWin, until: Date.now() + 2000 };
    }
  }

  function wrapTmuxHooks(): void {
    if (state.tmuxHooksWrapped) return;
    const origRunCmd = host.getRunCmd();
    const origRerender = host.getRerender();
    if (typeof origRunCmd !== 'function') {
      if (!state.tmuxRunCmdSetterInstalled) {
        state.tmuxRunCmdSetterInstalled = true;
        host.installRunCmdSetter(() => {
          wrapTmuxHooks();
        });
      }
      return;
    }
    state.tmuxHooksWrapped = true;

    if (typeof origRerender === 'function') {
      host.setRerender(() => {
        state.optimisticStageConfirmKey = null;
        state.optimisticStageUntil = 0;
        origRerender();
      });
    }

    const enqueueServerCmd = (fn: (isLatest: () => boolean) => Promise<void>): Promise<void> => {
      const myCmdSeq = ++state.runCmdSeq;
      const isLatest = (): boolean => myCmdSeq === state.runCmdSeq;
      const prev = state.runCmdBusy > 0 ? state.runCmdInFlight : null;
      state.runCmdBusy += 1;
      const run = async (): Promise<void> => {
        try {
          if (prev) {
            await prev.catch(() => undefined);
          }
          host.markExplicitTmuxAction(null);
          await fn(isLatest);
        } finally {
          state.runCmdBusy -= 1;
        }
      };
      const next = run();
      state.runCmdInFlight = next;
      return next;
    };

    host.setRunCmd(async (payload: TmuxCmdPayload | string): Promise<void> => {
      const cmdVerb =
        payload && typeof payload === 'object'
          ? String(payload.cmd || '').trim().toLowerCase()
          : typeof payload === 'string'
            ? (payload.trim().split(/\s+/)[0] || '').toLowerCase()
            : '';
      const isWindowChangingCmd =
        cmdVerb === 'select-window' ||
        cmdVerb === 'new-window' ||
        cmdVerb === 'next-window' ||
        cmdVerb === 'previous-window' ||
        cmdVerb === 'last-window' ||
        cmdVerb === 'kill-window' ||
        cmdVerb === 'switch-client';
      if (isWindowChangingCmd && internalRestoreCmdDepth === 0) {
        cancelBootRestore();
      }
      if (payload && typeof payload === 'object') {
        if (
          payload.cmd === 'display-floating' &&
          (payload.kind === 'omni' || payload.id === 'omni')
        ) {
          setClientFloatingOmni(host, true, payload);
          if (!state.unregisterOmniBack) {
            const navApi = host.nav();
            const regFn = navApi?.registerBackHandler ?? host.backBridge()?.register;
            state.unregisterOmniBack = regFn
              ? regFn(async () => {
                  await closeOmniFromBack();
                  return true;
                })
              : null;
          }
          (origRerender ?? rerender)();
          return;
        }
        if (
          payload.cmd === 'close-floating' &&
          (payload.target === 'omni' || !payload.target)
        ) {
          if (state.unregisterOmniBack) {
            const unreg = state.unregisterOmniBack;
            state.unregisterOmniBack = null;
            unreg();
          }
          const onServer = hasServerFloatingOmni(host);
          setClientFloatingOmni(host, false);
          notifyNavChanged(host);
          if (!onServer) {
            (origRerender ?? rerender)();
            return;
          }
          await enqueueServerCmd(async (isLatest) => {
            state.explicitWinGuard = null;
            await origRunCmd(payload);
            if (isLatest()) noteExplicitCommandComplete();
          });
          return;
        }
        if (payload.cmd === 'select-window' && typeof payload.target === 'string' && payload.target) {
          state.pendingOptimisticPane = null;
          if (internalRestoreCmdDepth === 0) {
            bootRestoreCancelled = true;
            state.bootTargetWinId = null;
            state.bootHoldUntil = 0;
          }
          const selectTarget = payload.target;
          const preWin = findTmuxWindow(host, selectTarget);
          const targetWinId = preWin?.id || selectTarget;
          if (targetWinId !== state.activeJumpTargetWinId) {
            if (state.restoringTrail) {
              state.activeNavJumpSeq += 1;
              state.activeJumpTargetWinId = null;
              state.restoringTrail = false;
            }
            (host.nav() as { cancelJump?: () => void } | null)?.cancelJump?.();
          }
          const guardSeqAtEnqueue = explicitWinGuardSeq;
          const rollback = host.barOptimisticSelectWindow(targetWinId);
          try {
            await enqueueServerCmd(async (isLatest) => {
              if (guardSeqAtEnqueue === explicitWinGuardSeq) {
                state.explicitWinGuard = null;
              }
              await origRunCmd(payload);
              if (!isLatest()) return;
              const snap = host.tmuxState();
              const st = snap?.state as { active_session?: string; sessions?: TmuxSessionRef[] } | undefined;
              const sess = st?.sessions?.find((s) => s.id === st.active_session) || st?.sessions?.[0];
              const resolvedPost = findTmuxWindow(host, selectTarget);
              const expectedWinId = resolvedPost?.id || targetWinId;
              if (sess?.active_window && sess.active_window !== expectedWinId) {
                rollback?.();
              } else {
                if (expectedWinId) {
                  clearForeignWindowQueryParams(resolvedPost || preWin);
                }
                noteExplicitCommandComplete();
              }
            });
          } catch (err) {
            rollback?.();
            throw err;
          }
          return;
        }
        if (payload.cmd === 'select-pane' && typeof payload.target === 'string' && payload.target) {
          const stage = document.getElementById('stage');
          const targetPaneId = payload.target;
          const mySeq = ++state.selectPaneSeq;
          if (
            stage &&
            state.latestStageHelpers &&
            state.latestWin &&
            state.latestWin.active_pane !== targetPaneId &&
            collectPanes(state.latestWin.root).some((p) => p.id === targetPaneId)
          ) {
            const optWin: TmuxWindowRef = {
              ...state.latestWin,
              active_pane: targetPaneId,
              zoomed_pane: state.latestWin.zoomed_pane ? targetPaneId : state.latestWin.zoomed_pane,
            };
            state.pendingOptimisticPane = null;
            renderStage(state, host, callbacks, stage, optWin, state.latestStageHelpers);
            state.pendingOptimisticPane = {
              winId: optWin.id,
              paneId: targetPaneId,
              until: Date.now() + 1500,
            };
          }
          const runCurrent = enqueueServerCmd(async (isLatest) => {
            if (mySeq !== state.selectPaneSeq) return;
            state.explicitWinGuard = null;
            await origRunCmd(payload);
            if (mySeq !== state.selectPaneSeq || !isLatest()) return;
            const snapWin = state.latestWin?.id ? findTmuxWindow(host, state.latestWin.id) : null;
            if (
              snapWin &&
              snapWin.active_pane !== targetPaneId &&
              state.pendingOptimisticPane?.paneId === targetPaneId
            ) {
              state.pendingOptimisticPane = null;
              rerender();
            } else {
              noteExplicitCommandComplete();
            }
          });
          try {
            await runCurrent;
          } catch (err) {
            if (mySeq === state.selectPaneSeq && state.pendingOptimisticPane?.paneId === targetPaneId) {
              state.pendingOptimisticPane = null;
              rerender();
            }
            throw err;
          }
          return;
        }
      }
      const guardSeqAtEnqueue = explicitWinGuardSeq;
      await enqueueServerCmd(async (isLatest) => {
        if (guardSeqAtEnqueue === explicitWinGuardSeq) {
          state.explicitWinGuard = null;
        }
        await origRunCmd(payload);
        if (isLatest()) noteExplicitCommandComplete();
      });
    });
  }

  return {
    callbacks,
    cancelBootRestore,
    optimisticStageWindow: (winId: string) => optimisticStageWindow(winId, false),
    activatePane,
    wrapNavHooks,
    wrapTmuxHooks,
    destroy(): void {
      if (popstateHandler) {
        window.removeEventListener('popstate', popstateHandler);
        popstateHandler = null;
      }
      if (slackBackClickHandler) {
        document.removeEventListener('click', slackBackClickHandler, true);
        slackBackClickHandler = null;
      }
    },
  };
}
