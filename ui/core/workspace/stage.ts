import { setAttrIfChanged, setDatasetIfChanged } from '@imp/components';
import { propose } from '@imp/doors';
import {
  animateConstructionFlip,
  animateConstructionStage,
  animateEnter,
  prefersReducedMotion,
} from '@imp/motion';
import { WORKSPACE_DOORS } from './actions';
import {
  decoratePaneHeaders,
  ensureStageSwipePager,
  reconcileSwitcher,
  type ChromeCallbacks,
} from './chrome';
import {
  applyPhoneStackFlex,
  buildTmuxCtx,
  captureScrollAndFocus,
  clearForeignWindowQueryParams,
  collectPanes,
  ensureStageInnerScrollTracker,
  findTmuxWindow,
  getPhoneStackWeights,
  getViewportMode,
  getViewportWidth,
  isPaneNode,
  isSlackMobileNav,
  isSplitBranch,
  pickCompanionPane,
  pruneBlankPanesFromWin,
  resolvePaneChrome,
  resolvePaneSurface,
  resolveWindowChrome,
  restoreScrollAndFocus,
  snapshotInnerScrolls,
  stageWinConfirmKey,
  syncChildrenInPlace,
  syncCollapsedSplitAncestors,
} from './layout';
import type { WorkspaceHostAdapter, WorkspaceState } from './types';

function normalizeSlackTag(raw: unknown): string {
  return typeof raw === 'string' ? raw.trim().replace(/^#+/, '').toLowerCase() : '';
}

function setStyleFlexIfChanged(el: HTMLElement, value: string): void {
  if (el.style.flex === value) return;
  const num = Number(value);
  if (
    Number.isFinite(num) &&
    el.style.flexGrow !== '' &&
    Math.abs(Number(el.style.flexGrow) - num) < 1e-6 &&
    el.style.flexShrink === '1' &&
    (el.style.flexBasis === '0%' || el.style.flexBasis === '0px')
  ) {
    return;
  }
  el.style.flex = value;
}

function applyPaneChromeDatasets(
  el: HTMLElement,
  pane: TmuxPane,
  win: TmuxWindowRef,
): void {
  setDatasetIfChanged(el, 'chrome', resolvePaneChrome(pane, win));
  const surface = resolvePaneSurface(pane);
  if (surface) {
    setDatasetIfChanged(el, 'surface', surface);
  } else if (el.dataset.surface !== undefined) {
    delete el.dataset.surface;
  }
}

function makePaneElement(
  host: WorkspaceHostAdapter,
  pane: TmuxPane,
  win: TmuxWindowRef,
  helpers: TmuxStageHelpers,
): HTMLElement {
  if (typeof helpers.renderPane === 'function') {
    const el = helpers.renderPane(pane, win);
    el.dataset.paneKind = pane.kind || '';
    el.dataset.buildKey = `pane:${pane.id}`;
    applyPaneChromeDatasets(el, pane, win);
    return el;
  }
  const el = document.createElement('div');
  el.className = `pane${pane.id === win.active_pane ? ' active' : ''}`;
  el.dataset.paneId = pane.id;
  el.dataset.paneKind = pane.kind || '';
  el.dataset.buildKey = `pane:${pane.id}`;
  applyPaneChromeDatasets(el, pane, win);
  const body = document.createElement('div');
  body.className = 'pane-body';
  host.mountWidget(body, pane, buildTmuxCtx(host, win, helpers), pane);
  el.appendChild(body);
  return el;
}

export function createPaneReconciler(
  state: WorkspaceState,
  host: WorkspaceHostAdapter,
  win: TmuxWindowRef,
  helpers: TmuxStageHelpers,
  existingPanes: Map<string, HTMLElement>,
  skipNonPreserveRemount: boolean,
  preDetachScrolls?: Map<string, ReturnType<typeof snapshotInnerScrolls>>,
): {
  reconcile: (pane: TmuxPane) => HTMLElement;
  cleanupUnused: () => void;
  createdPanes: HTMLElement[];
} {
  const usedIds = new Set<string>();
  const createdPanes: HTMLElement[] = [];
  const ctx = buildTmuxCtx(host, win, helpers);

  const pendingInnerScrollRestores: Array<ReturnType<typeof snapshotInnerScrolls>> = [];
  const reconcile = (pane: TmuxPane): HTMLElement => {
    usedIds.add(pane.id);
    const cacheKey = `${win.id}:${pane.id}`;
    let el = existingPanes.get(pane.id);
    const cached = state.phoneDetachedPaneCache.get(cacheKey);
    if (!el && cached && cached.kind === (pane.kind || '')) {
      el = cached.paneEl;
    }
    if (cached && el === cached.paneEl) {
      state.phoneDetachedPaneCache.delete(cacheKey);
      if (cached.innerScrolls.length) {
        pendingInnerScrollRestores.push(cached.innerScrolls);
      }
    }
    const prevKind = el?.dataset.paneKind || '';
    const nextKind = pane.kind || '';
    if (el && prevKind === nextKind) {
      el.classList.toggle('active', pane.id === win.active_pane);
      setDatasetIfChanged(el, 'paneKind', nextKind);
      setDatasetIfChanged(el, 'paneTitle', pane.title || pane.id);
      setDatasetIfChanged(el, 'buildKey', `pane:${pane.id}`);
      applyPaneChromeDatasets(el, pane, win);
      el.onclick = () => {
        if (pane.id !== win.active_pane) {
          void propose(WORKSPACE_DOORS.selectPane, { runCmd: helpers.runCmd, target: pane.id });
        }
      };
      const hdr = el.querySelector<HTMLElement>(':scope > .pane-hdr');
      if (hdr) {
        const titleEl = hdr.querySelector<HTMLElement>(':scope > .pane-title');
        const nextTitle = pane.title || pane.kind || pane.id;
        if (titleEl && titleEl.textContent !== nextTitle) titleEl.textContent = nextTitle;
        const pillEl = hdr.querySelector<HTMLElement>(':scope > .pill');
        const nextPill = `${pane.id} · ${pane.kind || ''}`;
        if (pillEl && pillEl.textContent !== nextPill) pillEl.textContent = nextPill;
        hdr.querySelectorAll<HTMLButtonElement>(':scope > button').forEach((b) => {
          if (b.title === 'Toggle zoom') {
            b.classList.toggle('active', win.zoomed_pane === pane.id);
          }
        });
      }
      const body = el.querySelector<HTMLElement>(':scope > .pane-body');
      const preserveDom = Boolean(body?.dataset.preserveDom);
      const blankSig =
        pane.kind === 'blank'
          ? JSON.stringify([pane.id, pane.title || '', pane.spec ?? null])
          : '';
      const canSkipBlankRemount = Boolean(
        pane.kind === 'blank' &&
          body &&
          body.dataset.impBlankSig === blankSig &&
          body.childElementCount > 0,
      );
      const canSkipNonPreserve = Boolean(
        (skipNonPreserveRemount || canSkipBlankRemount) &&
          !preserveDom &&
          body &&
          body.childElementCount > 0,
      );
      let ranMountWidget = false;
      if (body && host.hasMountWidget() && !canSkipNonPreserve) {
        let ac = state.paneAbortControllers.get(cacheKey);
        if (!preserveDom || !ac || ac.signal.aborted) {
          if (ac) ac.abort();
          ac = new AbortController();
          state.paneAbortControllers.set(cacheKey, ac);
        }
        if (!preserveDom) {
          body.replaceChildren();
          delete body.dataset.impMounted;
        }
        if (pane.kind === 'blank') body.dataset.impBlankSig = blankSig;
        else if ('impBlankSig' in body.dataset) delete body.dataset.impBlankSig;
        host.setCurrentMountMeta({ paneId: pane.id, isUpdate: preserveDom, signal: ac.signal });
        try {
          host.mountWidget(body, pane, ctx, pane);
          ranMountWidget = true;
        } finally {
          host.setCurrentMountMeta(null);
        }
      }
      if (!ranMountWidget || body?.dataset.impMounted !== '1') {
        host.runHeaderDecorators(el, pane, ctx);
      }
      return el;
    }
    const prevAc = state.paneAbortControllers.get(cacheKey);
    if (prevAc) prevAc.abort();
    const freshAc = new AbortController();
    state.paneAbortControllers.set(cacheKey, freshAc);
    host.setCurrentMountMeta({ paneId: pane.id, isUpdate: false, signal: freshAc.signal });
    let created: HTMLElement;
    try {
      created = makePaneElement(host, pane, win, helpers);
    } finally {
      host.setCurrentMountMeta(null);
    }
    created.dataset.paneKind = nextKind;
    created.dataset.buildKey = `pane:${pane.id}`;
    createdPanes.push(created);
    host.runHeaderDecorators(created, pane, ctx);
    return created;
  };

  const flushPendingInnerScrolls = (): void => {
    if (!pendingInnerScrollRestores.length) return;
    const batches = pendingInnerScrollRestores.splice(0);
    let hasAny = false;
    for (let i = 0; i < batches.length; i++) {
      if (batches[i].length > 0) {
        hasAny = true;
        break;
      }
    }
    if (!hasAny) return;
    const apply = (): void => {
      for (const snaps of batches) {
        for (const s of snaps) {
          if (s.el.isConnected) {
            if (Math.abs(s.el.scrollTop - s.top) >= 1) s.el.scrollTop = s.top;
            if (Math.abs(s.el.scrollLeft - s.left) >= 1) s.el.scrollLeft = s.left;
          }
        }
      }
    };
    apply();
    window.requestAnimationFrame(apply);
  };

  const cleanupUnused = (): void => {
    flushPendingInnerScrolls();
    const winPaneIds = new Set(collectPanes(win.root).map((p) => p.id));
    for (const [pid, el] of existingPanes.entries()) {
      if (usedIds.has(pid)) continue;
      const cacheKey = `${win.id}:${pid}`;
      if (winPaneIds.has(pid) && el.dataset.paneKind) {
        const existingCached = state.phoneDetachedPaneCache.get(cacheKey);
        const innerScrolls =
          preDetachScrolls?.get(pid) ??
          (el.isConnected ? snapshotInnerScrolls(el) : existingCached?.innerScrolls ?? []);
        state.phoneDetachedPaneCache.set(cacheKey, {
          paneEl: el,
          kind: el.dataset.paneKind,
          innerScrolls,
        });
      } else {
        const ac = state.paneAbortControllers.get(cacheKey);
        if (ac) {
          ac.abort();
          state.paneAbortControllers.delete(cacheKey);
        }
      }
    }
  };

  return { reconcile, cleanupUnused, createdPanes };
}

function serializePaneTopology(node: unknown): unknown {
  if (isPaneNode(node)) return node.id;
  if (isSplitBranch(node)) {
    const ratio = typeof node.ratio === 'number' ? Math.round(node.ratio * 1000) / 1000 : 0.5;
    return [node.dir === 'vertical' ? 'v' : 'h', ratio, serializePaneTopology(node.a), serializePaneTopology(node.b)];
  }
  return null;
}

function buildStageTopologySig(win: TmuxWindowRef, mode: string, stack = false): string {
  return JSON.stringify({
    w: win.id,
    m: mode,
    s: stack ? 1 : 0,
    z: win.zoomed_pane || '',
    r: serializePaneTopology(win.root),
  });
}

export function reconcileFoldSplit(
  state: WorkspaceState,
  stageBody: HTMLElement,
  win: TmuxWindowRef,
  paneA: TmuxPane,
  paneB: TmuxPane,
  reconcilePane: (pane: TmuxPane) => HTMLElement,
): HTMLElement {
  const key = `${win.id}:${paneA.id}:${paneB.id}`;
  let ratio = state.foldRatios.get(key) ?? 0.48;
  let split = stageBody.querySelector<HTMLElement>(':scope > .split.horizontal.fold-split');
  let c1: HTMLElement | null = null;
  let gutter: HTMLElement | null = null;
  let c2: HTMLElement | null = null;
  if (split && split.children.length === 3) {
    c1 = split.children[0] as HTMLElement;
    gutter = split.children[1] as HTMLElement;
    c2 = split.children[2] as HTMLElement;
  } else {
    split = document.createElement('div');
    split.className = 'split horizontal fold-split';
    c1 = document.createElement('div');
    c1.className = 'split-child';
    gutter = document.createElement('div');
    gutter.className = 'gutter horizontal';
    gutter.setAttribute('role', 'separator');
    gutter.setAttribute('aria-orientation', 'vertical');
    gutter.setAttribute('aria-label', 'Resize split panes');
    gutter.setAttribute('aria-valuemin', '38');
    gutter.setAttribute('aria-valuemax', '62');
    gutter.tabIndex = 0;
    c2 = document.createElement('div');
    c2.className = 'split-child';
    split.append(c1, gutter, c2);
  }
  const applyRatio = (next: number): void => {
    ratio = Math.max(0.38, Math.min(0.62, next));
    state.foldRatios.set(key, ratio);
    setStyleFlexIfChanged(c1!, String(ratio));
    setStyleFlexIfChanged(c2!, String(1 - ratio));
    setAttrIfChanged(gutter!, 'aria-valuenow', String(Math.round(ratio * 100)));
  };
  applyRatio(ratio);
  syncChildrenInPlace(c1, [reconcilePane(paneA)]);
  syncChildrenInPlace(c2, [reconcilePane(paneB)]);
  gutter.onpointerdown = (ev: PointerEvent) => {
    ev.preventDefault();
    gutter!.setPointerCapture(ev.pointerId);
    gutter!.classList.add('dragging');
    const rect = split!.getBoundingClientRect();
    const move = (e: PointerEvent): void => {
      applyRatio((e.clientX - rect.left) / Math.max(1, rect.width));
    };
    const up = (): void => {
      gutter!.classList.remove('dragging');
      gutter!.removeEventListener('pointermove', move);
      gutter!.removeEventListener('pointerup', up);
    };
    gutter!.addEventListener('pointermove', move);
    gutter!.addEventListener('pointerup', up);
  };
  gutter.onkeydown = (ev: KeyboardEvent) => {
    if (ev.key === 'ArrowLeft') {
      ev.preventDefault();
      applyRatio(ratio - 0.04);
    } else if (ev.key === 'ArrowRight') {
      ev.preventDefault();
      applyRatio(ratio + 0.04);
    } else if (ev.key === 'Home') {
      ev.preventDefault();
      applyRatio(0.38);
    } else if (ev.key === 'End') {
      ev.preventDefault();
      applyRatio(0.62);
    } else if (ev.key === 'Enter' || ev.key === ' ') {
      ev.preventDefault();
      applyRatio(0.48);
    }
  };
  return split;
}

export function renderTiledNode(
  node: unknown,
  reconcilePane: (pane: TmuxPane) => HTMLElement,
  helpers: TmuxStageHelpers,
  existingEl?: Element | null,
): HTMLElement {
  if (isPaneNode(node)) {
    return reconcilePane({
      id: node.id,
      kind: node.kind,
      title: node.title,
      spec: node.spec,
    });
  }
  if (!isSplitBranch(node)) {
    return document.createElement('div');
  }
  const dir = node.dir === 'vertical' ? 'vertical' : 'horizontal';
  const baseRatio = typeof node.ratio === 'number' ? node.ratio : 0.5;

  const canReuse =
    existingEl instanceof HTMLElement &&
    existingEl.classList.contains('split') &&
    existingEl.classList.contains(dir) &&
    !existingEl.classList.contains('fold-split') &&
    existingEl.children.length === 3 &&
    existingEl.children[0].classList.contains('split-child') &&
    existingEl.children[1].classList.contains('gutter') &&
    existingEl.children[2].classList.contains('split-child');

  const wrap = canReuse ? existingEl : document.createElement('div');
  if (!canReuse) wrap.className = `split ${dir}`;

  const c1 = canReuse ? (wrap.children[0] as HTMLElement) : document.createElement('div');
  const gutter = canReuse ? (wrap.children[1] as HTMLElement) : document.createElement('div');
  const c2 = canReuse ? (wrap.children[2] as HTMLElement) : document.createElement('div');

  if (!canReuse) {
    c1.className = 'split-child';
    gutter.className = `gutter ${dir}`;
    c2.className = 'split-child';
  }
  setAttrIfChanged(gutter, 'role', 'separator');
  setAttrIfChanged(gutter, 'aria-orientation', dir === 'horizontal' ? 'vertical' : 'horizontal');
  setAttrIfChanged(gutter, 'aria-label', dir === 'horizontal' ? 'Resize columns' : 'Resize rows');
  setAttrIfChanged(gutter, 'aria-valuemin', '15');
  setAttrIfChanged(gutter, 'aria-valuemax', '85');
  if (gutter.tabIndex !== 0) gutter.tabIndex = 0;

  const targetPane = collectPanes(node.a)[0];
  const peerPane = collectPanes(node.b)[0];
  const pairKey = `${targetPane?.id || ''}:${peerPane?.id || ''}`;
  if (canReuse && gutter.dataset.splitPair !== pairKey) {
    if ('pendingRatio' in gutter.dataset) delete gutter.dataset.pendingRatio;
    if ('pendingUntil' in gutter.dataset) delete gutter.dataset.pendingUntil;
    if ('dragRatio' in gutter.dataset) delete gutter.dataset.dragRatio;
  }
  setDatasetIfChanged(gutter, 'splitPair', pairKey);

  const pendingUntil = Number(gutter.dataset.pendingUntil || '0');
  const pendingRaw = gutter.dataset.pendingRatio;
  const pendingVal = pendingRaw !== undefined ? Number(pendingRaw) : NaN;
  const isDragging = canReuse && gutter.classList.contains('dragging');
  const hasPending =
    canReuse &&
    !isDragging &&
    Number.isFinite(pendingVal) &&
    pendingUntil > Date.now() &&
    Math.abs(baseRatio - pendingVal) > 0.005;
  if (!hasPending) {
    if ('pendingRatio' in gutter.dataset) delete gutter.dataset.pendingRatio;
    if ('pendingUntil' in gutter.dataset) delete gutter.dataset.pendingUntil;
  }
  const dragVal = Number(gutter.dataset.dragRatio);
  const activeRatio =
    isDragging && Number.isFinite(dragVal)
      ? dragVal
      : hasPending
        ? pendingVal
        : baseRatio;

  if (!isDragging && !hasPending) {
    setAttrIfChanged(gutter, 'aria-valuenow', String(Math.round(baseRatio * 100)));
    if ('impBaseFlex' in c1.dataset) {
      setDatasetIfChanged(c1, 'impBaseFlex', String(baseRatio));
    } else if ('slackPrevFlex' in c1.dataset) {
      setDatasetIfChanged(c1, 'slackPrevFlex', String(baseRatio));
    } else {
      setStyleFlexIfChanged(c1, String(baseRatio));
    }
    if ('impBaseFlex' in c2.dataset) {
      setDatasetIfChanged(c2, 'impBaseFlex', String(1 - baseRatio));
    } else if ('slackPrevFlex' in c2.dataset) {
      setDatasetIfChanged(c2, 'slackPrevFlex', String(1 - baseRatio));
    } else {
      setStyleFlexIfChanged(c2, String(1 - baseRatio));
    }
  }

  const childA = renderTiledNode(node.a, reconcilePane, helpers, c1.firstElementChild);
  const childB = renderTiledNode(node.b, reconcilePane, helpers, c2.firstElementChild);
  syncChildrenInPlace(c1, [childA]);
  syncChildrenInPlace(c2, [childB]);

  let lastRatio = activeRatio;
  const submitRatio = (committed: number): void => {
    const rounded = Number(committed.toFixed(3));
    const seq = Number(gutter.dataset.resizeSeq || '0') + 1;
    gutter.dataset.resizeSeq = String(seq);
    gutter.dataset.pendingRatio = String(rounded);
    gutter.dataset.pendingUntil = String(Date.now() + 1500);
    if (!targetPane) return;
    void Promise.resolve(
      propose(WORKSPACE_DOORS.resizePane, {
        runCmd: helpers.runCmd,
        target: targetPane.id,
        ...(peerPane ? { peer: peerPane.id } : {}),
        ratio: rounded,
      }),
    ).catch(() => {
      if (gutter.dataset.resizeSeq === String(seq)) {
        delete gutter.dataset.pendingRatio;
        delete gutter.dataset.pendingUntil;
      }
    });
  };
  const commitRatio = (next: number): void => {
    lastRatio = Math.max(0.15, Math.min(0.85, next));
    if ('slackPrevFlex' in c1.dataset) c1.dataset.slackPrevFlex = String(lastRatio);
    else c1.style.flex = String(lastRatio);
    if ('slackPrevFlex' in c2.dataset) c2.dataset.slackPrevFlex = String(1 - lastRatio);
    else c2.style.flex = String(1 - lastRatio);
    gutter.setAttribute('aria-valuenow', String(Math.round(lastRatio * 100)));
    submitRatio(lastRatio);
  };
  gutter.onpointerdown = (ev: PointerEvent) => {
    ev.preventDefault();
    delete gutter.dataset.pendingRatio;
    delete gutter.dataset.pendingUntil;
    gutter.dataset.dragRatio = String(lastRatio);
    gutter.classList.add('dragging');
    document.body.classList.add('is-gutter-dragging');
    const rect = wrap.getBoundingClientRect();
    const move = (e: PointerEvent): void => {
      const raw =
        dir === 'horizontal'
          ? (e.clientX - rect.left) / Math.max(1, rect.width)
          : (e.clientY - rect.top) / Math.max(1, rect.height);
      lastRatio = Math.max(0.15, Math.min(0.85, raw));
      gutter.dataset.dragRatio = String(lastRatio);
      c1.style.flex = String(lastRatio);
      c2.style.flex = String(1 - lastRatio);
      gutter.setAttribute('aria-valuenow', String(Math.round(lastRatio * 100)));
    };
    const up = (): void => {
      delete gutter.dataset.dragRatio;
      gutter.classList.remove('dragging');
      document.body.classList.remove('is-gutter-dragging');
      window.removeEventListener('pointermove', move);
      window.removeEventListener('pointerup', up);
      window.removeEventListener('pointercancel', up);
      submitRatio(lastRatio);
    };
    window.addEventListener('pointermove', move);
    window.addEventListener('pointerup', up);
    window.addEventListener('pointercancel', up);
  };
  gutter.onkeydown = (ev: KeyboardEvent) => {
    const decKey = dir === 'horizontal' ? 'ArrowLeft' : 'ArrowUp';
    const incKey = dir === 'horizontal' ? 'ArrowRight' : 'ArrowDown';
    if (ev.key === decKey) {
      ev.preventDefault();
      commitRatio(lastRatio - 0.05);
    } else if (ev.key === incKey) {
      ev.preventDefault();
      commitRatio(lastRatio + 0.05);
    } else if (ev.key === 'Home') {
      ev.preventDefault();
      commitRatio(0.15);
    } else if (ev.key === 'End') {
      ev.preventDefault();
      commitRatio(0.85);
    } else if (ev.key === 'Enter' || ev.key === ' ') {
      ev.preventDefault();
      commitRatio(0.5);
    }
  };
  if (!canReuse) wrap.append(c1, gutter, c2);
  return wrap;
}

function ensureResponsiveShell(stage: HTMLElement): HTMLElement {
  let shell = stage.querySelector<HTMLElement>(':scope > .tmux-responsive-shell');
  if (!shell) {
    shell = document.createElement('div');
    shell.className = 'tmux-responsive-shell';
  }
  return shell;
}

function ensureStageBody(
  state: WorkspaceState,
  host: WorkspaceHostAdapter,
  callbacks: ChromeCallbacks,
  shell: HTMLElement,
  winId?: string,
  hasSwitcher?: boolean,
): HTMLElement {
  let body = shell.querySelector<HTMLElement>(':scope > .pane-stage-body');
  const prevWinId = body?.dataset.winId || '';
  const prevHadSwitcher = Boolean(shell.querySelector(':scope > .pane-switcher'));
  if (
    body &&
    winId &&
    prevWinId &&
    prevWinId !== winId &&
    typeof hasSwitcher === 'boolean' &&
    prevHadSwitcher !== hasSwitcher
  ) {
    body = null;
  }
  if (!body) {
    body = document.createElement('div');
    body.className = 'pane-stage-body';
  }
  ensureStageSwipePager(state, host, callbacks, body);
  return body;
}

function bindPhoneStackGutter(
  gutter: HTMLElement,
  body: HTMLElement,
  weights: number[],
  index: number,
): void {
  setAttrIfChanged(gutter, 'aria-label', 'Resize stacked panes');
  gutter.tabIndex = 0;
  const equalize = (): void => {
    for (let k = 0; k < weights.length; k += 1) weights[k] = 1;
    applyPhoneStackFlex(body, weights);
  };
  gutter.ondblclick = equalize;
  gutter.onkeydown = (ev: KeyboardEvent) => {
    const pairTotal = (weights[index] ?? 1) + (weights[index + 1] ?? 1);
    const minW = Math.max(0.18, pairTotal * 0.14);
    if (ev.key === 'ArrowUp') {
      ev.preventDefault();
      const nextA = Math.max(minW, (weights[index] ?? 1) - pairTotal * 0.08);
      weights[index] = nextA;
      weights[index + 1] = pairTotal - nextA;
      applyPhoneStackFlex(body, weights);
    } else if (ev.key === 'ArrowDown') {
      ev.preventDefault();
      const nextA = Math.min(pairTotal - minW, (weights[index] ?? 1) + pairTotal * 0.08);
      weights[index] = nextA;
      weights[index + 1] = pairTotal - nextA;
      applyPhoneStackFlex(body, weights);
    } else if (ev.key === 'Enter' || ev.key === ' ') {
      ev.preventDefault();
      equalize();
    }
  };
  gutter.onpointerdown = (ev: PointerEvent) => {
    ev.preventDefault();
    ev.stopPropagation();
    const slots = Array.from(body.querySelectorAll<HTMLElement>(':scope > .phone-pane-slot'));
    const topSlot = slots[index];
    const botSlot = slots[index + 1];
    if (!topSlot || !botSlot) return;
    if (
      topSlot.classList.contains('is-slot-collapsed') ||
      botSlot.classList.contains('is-slot-collapsed')
    ) {
      return;
    }
    const topH = topSlot.getBoundingClientRect().height;
    const botH = botSlot.getBoundingClientRect().height;
    const pairPx = Math.max(1, topH + botH);
    const pairWeight = (weights[index] ?? 1) + (weights[index + 1] ?? 1);
    const minPx = Math.min(96, Math.max(48, Math.floor(pairPx * 0.25)));
    const startY = ev.clientY;
    topSlot.dataset.stackResized = '1';
    botSlot.dataset.stackResized = '1';
    gutter.setPointerCapture(ev.pointerId);
    gutter.classList.add('dragging');
    const move = (e: PointerEvent): void => {
      const nextTopPx = Math.max(minPx, Math.min(pairPx - minPx, topH + (e.clientY - startY)));
      const frac = nextTopPx / pairPx;
      weights[index] = pairWeight * frac;
      weights[index + 1] = pairWeight * (1 - frac);
      applyPhoneStackFlex(body, weights);
    };
    const up = (): void => {
      gutter.classList.remove('dragging');
      gutter.removeEventListener('pointermove', move);
      gutter.removeEventListener('pointerup', up);
      gutter.removeEventListener('pointercancel', up);
    };
    gutter.addEventListener('pointermove', move);
    gutter.addEventListener('pointerup', up);
    gutter.addEventListener('pointercancel', up);
  };
}

function renderSinglePhoneSlot(
  body: HTMLElement,
  pane: TmuxPane,
  reconcilePane: (pane: TmuxPane) => HTMLElement,
): HTMLElement {
  let slot = body.querySelector<HTMLElement>(':scope > .phone-pane-slot.is-single');
  if (!slot) {
    slot = document.createElement('div');
    slot.className = 'phone-pane-slot is-single';
  }
  syncChildrenInPlace(slot, [reconcilePane(pane)]);
  return slot;
}

function reconcilePhoneStage(
  state: WorkspaceState,
  host: WorkspaceHostAdapter,
  callbacks: ChromeCallbacks,
  stage: HTMLElement,
  win: TmuxWindowRef,
  helpers: TmuxStageHelpers,
  panes: TmuxPane[],
  activePane: TmuxPane,
  zoomedPane: TmuxPane | null,
  reconcilePane: (pane: TmuxPane) => HTMLElement,
  isStackMode: boolean,
): HTMLElement {
  const shell = ensureResponsiveShell(stage);
  const effectiveStack = isStackMode && !zoomedPane && panes.length > 1;
  const showBar = panes.length > 1 && !zoomedPane;
  const body = ensureStageBody(state, host, callbacks, shell, win.id, showBar);
  setDatasetIfChanged(body, 'winId', win.id);
  setDatasetIfChanged(body, 'paneCount', String(panes.length));
  body.classList.toggle('is-phone-stack', effectiveStack);

  const switcher = reconcileSwitcher(
    state,
    host,
    callbacks,
    shell,
    panes,
    activePane.id,
    null,
    win,
    helpers,
    true,
    effectiveStack,
  );
  if (zoomedPane) {
    syncChildrenInPlace(body, [renderSinglePhoneSlot(body, zoomedPane, reconcilePane)]);
  } else if (effectiveStack) {
    const existingSlots = new Map<string, HTMLElement>();
    body.querySelectorAll<HTMLElement>(':scope > .phone-pane-slot[data-pane-id]').forEach((s) => {
      const pid = s.dataset.paneId;
      if (pid) existingSlots.set(pid, s);
    });
    const existingGutters = Array.from(
      body.querySelectorAll<HTMLElement>(':scope > .phone-stack-gutter'),
    );
    const weights = getPhoneStackWeights(state, win.id, panes.length);
    const desired: HTMLElement[] = [];
    panes.forEach((p, idx) => {
      let slot = existingSlots.get(p.id);
      if (!slot) {
        slot = document.createElement('div');
        slot.className = 'phone-pane-slot';
        slot.dataset.paneId = p.id;
      }
      slot.classList.remove('is-single');
      syncChildrenInPlace(slot, [reconcilePane(p)]);
      desired.push(slot);
      if (idx < panes.length - 1) {
        const gutter = existingGutters[idx] || document.createElement('div');
        if (gutter.className !== 'phone-stack-gutter') gutter.className = 'phone-stack-gutter';
        setAttrIfChanged(gutter, 'role', 'separator');
        setAttrIfChanged(gutter, 'aria-orientation', 'horizontal');
        setAttrIfChanged(gutter, 'title', 'Drag to resize stacked panes (double-click to equalize)');
        bindPhoneStackGutter(gutter, body, weights, idx);
        desired.push(gutter);
      }
    });
    syncChildrenInPlace(body, desired);
    applyPhoneStackFlex(body, weights);
  } else {
    syncChildrenInPlace(body, [renderSinglePhoneSlot(body, activePane, reconcilePane)]);
  }
  syncChildrenInPlace(shell, showBar ? [switcher, body] : [body]);
  state.swipeStageCtxMap.set(body, {
    mode:
      !zoomedPane && !effectiveStack && panes.length > 1
        ? 'pane-tabs'
        : !zoomedPane && !effectiveStack && panes.length <= 1
          ? 'window-tabs'
          : 'none',
    win,
    panes,
    activePaneId: activePane.id,
    activePaneKind: activePane.kind,
    helpers,
    shell,
  });
  return shell;
}

function reconcileFoldStage(
  state: WorkspaceState,
  host: WorkspaceHostAdapter,
  callbacks: ChromeCallbacks,
  stage: HTMLElement,
  win: TmuxWindowRef,
  helpers: TmuxStageHelpers,
  panes: TmuxPane[],
  activePane: TmuxPane,
  zoomedPane: TmuxPane | null,
  reconcilePane: (pane: TmuxPane) => HTMLElement,
): HTMLElement {
  const shell = ensureResponsiveShell(stage);
  const body = ensureStageBody(state, host, callbacks, shell, win.id, panes.length > 1);
  setDatasetIfChanged(body, 'winId', win.id);
  body.classList.remove('is-phone-stack');
  if (zoomedPane || panes.length <= 1) {
    const sole = zoomedPane || activePane;
    const switcher = reconcileSwitcher(
      state,
      host,
      callbacks,
      shell,
      panes,
      sole.id,
      null,
      win,
      helpers,
      false,
      false,
    );
    syncChildrenInPlace(body, [reconcilePane(sole)]);
    syncChildrenInPlace(shell, panes.length > 1 ? [switcher, body] : [body]);
    state.swipeStageCtxMap.set(body, {
      mode: !zoomedPane && panes.length <= 1 ? 'window-tabs' : 'none',
      win,
      panes,
      activePaneId: sole.id,
      activePaneKind: sole.kind,
      helpers,
      shell,
    });
    return shell;
  }
  const companion = pickCompanionPane(state, win, panes, activePane);
  const activeIdx = panes.findIndex((p) => p.id === activePane.id);
  const compIdx = panes.findIndex((p) => p.id === companion.id);
  const leftPane = compIdx >= 0 && compIdx < activeIdx ? companion : activePane;
  const rightPane = leftPane.id === activePane.id ? companion : activePane;
  const switcher = reconcileSwitcher(
    state,
    host,
    callbacks,
    shell,
    panes,
    activePane.id,
    companion.id,
    win,
    helpers,
    false,
    false,
  );
  syncChildrenInPlace(body, [reconcileFoldSplit(state, body, win, leftPane, rightPane, reconcilePane)]);
  syncChildrenInPlace(shell, [switcher, body]);
  state.swipeStageCtxMap.set(body, {
    mode: 'none',
    win,
    panes,
    activePaneId: activePane.id,
    activePaneKind: activePane.kind,
    helpers,
    shell,
  });
  return shell;
}

function reconcileSlackNavStage(
  state: WorkspaceState,
  host: WorkspaceHostAdapter,
  callbacks: ChromeCallbacks,
  stage: HTMLElement,
  win: TmuxWindowRef,
  helpers: TmuxStageHelpers,
  panes: TmuxPane[],
  activePane: TmuxPane,
  zoomedPane: TmuxPane | null,
  reconcilePane: (pane: TmuxPane) => HTMLElement,
): HTMLElement {
  const viewPane =
    zoomedPane || activePane || panes.find((p) => p.kind === 'channel-feed') || panes[0] || null;
  const shell = ensureResponsiveShell(stage);
  const body = ensureStageBody(state, host, callbacks, shell, win.id, false);
  body.classList.remove('is-phone-stack');
  setDatasetIfChanged(body, 'winId', win.id);
  if (viewPane) {
    let slot = body.querySelector<HTMLElement>(':scope > .slack-nav-slot');
    if (!slot) {
      slot = document.createElement('div');
      slot.className = 'slack-nav-slot';
    }
    syncChildrenInPlace(slot, [reconcilePane(viewPane)]);
    syncChildrenInPlace(body, [slot]);
  } else {
    syncChildrenInPlace(body, []);
  }
  syncChildrenInPlace(shell, [body]);
  state.swipeStageCtxMap.set(body, {
    mode: viewPane && !zoomedPane ? 'slack-nav' : 'none',
    win,
    panes,
    activePaneId: viewPane?.id || activePane.id,
    activePaneKind: viewPane?.kind || activePane.kind,
    helpers,
    shell,
  });
  return shell;
}

function finishStageRender(
  state: WorkspaceState,
  host: WorkspaceHostAdapter,
  callbacks: ChromeCallbacks,
  stage: HTMLElement,
  win: TmuxWindowRef,
  helpers: TmuxStageHelpers,
  panes: TmuxPane[],
  allowCollapse: boolean,
  isPhoneStack: boolean,
  draft: ReturnType<typeof captureScrollAndFocus>,
  onFinalize: () => void,
  chromeSig: string | null,
): void {
  setDatasetIfChanged(stage, 'renderedWinId', win.id);
  if (chromeSig !== null) {
    decoratePaneHeaders(state, host, callbacks, stage, win, helpers, allowCollapse, isPhoneStack);
    setDatasetIfChanged(stage, 'chromeSig', chromeSig);
  } else if (stage.querySelector('.pane.is-collapsed')) {
    syncCollapsedSplitAncestors(stage);
  }
  stage.classList.toggle('is-phone-stack', isPhoneStack);
  state.lastVisiblePanes.clear();
  stage.querySelectorAll<HTMLElement>('.pane[data-pane-id]').forEach((el) => {
    if (el.dataset.paneId) state.lastVisiblePanes.add(el.dataset.paneId);
  });
  document.body.classList.toggle('has-single-pane-win', panes.length <= 1);
  document.body.classList.toggle(
    'has-zoomed-pane',
    Boolean(win.zoomed_pane && panes.some((p) => p.id === win.zoomed_pane)),
  );
  document.body.classList.toggle('has-multi-pane', state.lastVisiblePanes.size >= 2);
  document.body.classList.toggle(
    'has-reorderable-panes',
    state.lastVisiblePanes.size >= 2 ||
      (panes.length >= 2 && Boolean(stage.querySelector('.pane-switcher .pane-pill[data-pane-id]'))),
  );
  onFinalize();
  restoreScrollAndFocus(state, stage, win.id, draft);
  host.syncLastEventText();
  callbacks.syncViewPersistence?.(win);
}

const observedStageWidths = new WeakMap<HTMLElement, { width: number; winWidth: number }>();
const observedStageResize = new WeakSet<HTMLElement>();

function readCachedStageWidth(stage: HTMLElement): number {
  const curWinWidth = Math.round(getViewportWidth());
  if (typeof ResizeObserver === 'function' && !observedStageResize.has(stage)) {
    observedStageResize.add(stage);
    const ro = new ResizeObserver((entries) => {
      const vw = Math.round(getViewportWidth());
      for (const entry of entries) {
        const w = Math.round(entry.contentRect.width);
        if (w > 0) observedStageWidths.set(stage, { width: w, winWidth: vw });
      }
    });
    ro.observe(stage);
  }
  const cached = observedStageWidths.get(stage);
  if (cached && cached.width > 0 && cached.winWidth === curWinWidth) return cached.width;
  return curWinWidth;
}

let pendingPreCapture: {
  stage: HTMLElement;
  draft: ReturnType<typeof captureScrollAndFocus>;
  ts: number;
} | null = null;

/** Captures stage scroll and focus before tmux header/tab DOM writes can invalidate layout. */
export function preCaptureStageScroll(state: WorkspaceState, stage: HTMLElement): void {
  pendingPreCapture = {
    stage,
    draft: captureScrollAndFocus(state, stage),
    ts: Date.now(),
  };
}

export function renderStage(
  state: WorkspaceState,
  host: WorkspaceHostAdapter,
  callbacks: ChromeCallbacks,
  stage: HTMLElement,
  rawWin: TmuxWindowRef,
  rawHelpers: TmuxStageHelpers,
): void {
  ensureStageInnerScrollTracker(stage);
  const helpers: TmuxStageHelpers = {
    ...rawHelpers,
    runCmd: async (payload) => {
      const hostRun = host.getRunCmd();
      if (typeof hostRun === 'function') {
        await hostRun(payload);
      } else {
        await rawHelpers.runCmd(payload);
      }
    },
  };
  state.latestStageHelpers = helpers;
  let win = rawWin;
  let overrodeToBootWin = false;
  const holdBootWin = Boolean(
    state.bootTargetWinId && (state.bootRestoring || Date.now() < state.bootHoldUntil),
  );
  if (holdBootWin && state.bootTargetWinId) {
    if (win.id !== state.bootTargetWinId) {
      const bootWin = findTmuxWindow(host, state.bootTargetWinId);
      if (bootWin) {
        win = bootWin;
        overrodeToBootWin = true;
      }
    }
  } else if (state.bootTargetWinId && !state.bootRestoring && Date.now() >= state.bootHoldUntil) {
    state.bootTargetWinId = null;
    state.bootHoldUntil = 0;
  }
  if (state.pendingOptimisticWin) {
    if (Date.now() >= state.pendingOptimisticWin.until || win.id === state.pendingOptimisticWin.id) {
      state.pendingOptimisticWin = null;
    } else {
      const optWin = findTmuxWindow(host, state.pendingOptimisticWin.id);
      if (optWin) win = optWin;
      else state.pendingOptimisticWin = null;
    }
  }
  if (state.explicitWinGuard) {
    const isOptSettingsMatch =
      state.explicitWinGuard.win.id === '__opt_settings__' &&
      ((typeof win.name === 'string' && win.name.trim().toLowerCase() === 'settings') ||
        collectPanes(win.root).some((p) => p.kind === 'settings'));
    if (Date.now() >= state.explicitWinGuard.until || isOptSettingsMatch) {
      state.explicitWinGuard = null;
    } else if (
      win.id !== state.explicitWinGuard.win.id ||
      JSON.stringify(win.root || null) !== JSON.stringify(state.explicitWinGuard.win.root || null)
    ) {
      win = state.explicitWinGuard.win;
    }
  }
  if (state.pendingOptimisticPane) {
    if (Date.now() >= state.pendingOptimisticPane.until || win.id !== state.pendingOptimisticPane.winId) {
      state.pendingOptimisticPane = null;
    } else if (win.active_pane === state.pendingOptimisticPane.paneId) {
      state.pendingOptimisticPane = null;
    } else if (collectPanes(win.root).some((p) => p.id === state.pendingOptimisticPane!.paneId)) {
      win = {
        ...win,
        active_pane: state.pendingOptimisticPane.paneId,
        zoomed_pane: win.zoomed_pane ? state.pendingOptimisticPane.paneId : win.zoomed_pane,
      };
    } else {
      state.pendingOptimisticPane = null;
    }
  }
  win = pruneBlankPanesFromWin(state, win);
  const drag = host.getDrag();
  drag?.bindStage(stage);
  state.latestWin = win;
  drag?.syncContext({
    stage,
    win,
    helpers,
    onSwapPinned: (winId, activeId, companionId) => {
      state.pinnedCompanionByWin.set(winId, { activeId, companionId });
    },
    onRequestRerender: () => {
      renderStage(state, host, callbacks, stage, win, helpers);
    },
  });
  drag?.cancelPending();
  if (drag?.isActive()) {
    drag.deferRender();
    return;
  }

  const confirmKey = stageWinConfirmKey(host, win);
  const skipNonPreserveRemount = Boolean(
    state.optimisticStageConfirmKey &&
      state.optimisticStageConfirmKey === confirmKey &&
      Date.now() < state.optimisticStageUntil &&
      stage.dataset.renderedWinId === win.id,
  );
  if (skipNonPreserveRemount) {
    state.optimisticStageUntil = Math.min(state.optimisticStageUntil, Date.now() + 250);
  } else if (state.optimisticStageConfirmKey) {
    state.optimisticStageConfirmKey = null;
    state.optimisticStageUntil = 0;
  }

  const prevWinId = stage.dataset.renderedWinId || '';
  if (prevWinId && prevWinId !== win.id) {
    if (!state.bootRestoring && !overrodeToBootWin) {
      clearForeignWindowQueryParams(win);
    }
    for (const ac of state.paneAbortControllers.values()) ac.abort();
    state.paneAbortControllers.clear();
    state.phoneDetachedPaneCache.clear();
  }

  const mode = getViewportMode();
  state.currentMode = mode;
  state.lastNarrow768 = getViewportWidth() <= 768;
  setDatasetIfChanged(document.body, 'viewportMode', mode);

  const stageWidth = readCachedStageWidth(stage);
  const pre =
    pendingPreCapture &&
    pendingPreCapture.stage === stage &&
    Date.now() - pendingPreCapture.ts < 50
      ? pendingPreCapture
      : null;
  pendingPreCapture = null;
  const draft = pre ? pre.draft : captureScrollAndFocus(state, stage);
  const panes = collectPanes(win.root);
  const windowChrome = resolveWindowChrome(win, panes);
  setDatasetIfChanged(stage, 'windowChrome', windowChrome);
  setDatasetIfChanged(document.body, 'windowChrome', windowChrome);
  if (state.initialSlackChannel === null) {
    const slackPane = panes.find(
      (p) => p.kind === 'channels' || p.kind === 'channel-feed' || p.kind === 'thread',
    );
    if (slackPane) {
      const ch = normalizeSlackTag(slackPane.spec?.channel_tag);
      state.initialSlackChannel = ch || 'general';
    }
  }
  const slackMobile = isSlackMobileNav(panes);
  document.body.classList.toggle('is-slack-mobile-nav', slackMobile);
  const activePane = panes.find((p) => p.id === win.active_pane) || panes[0] || null;
  const zoomedPane = win.zoomed_pane ? panes.find((p) => p.id === win.zoomed_pane) || null : null;

  const trail = host.nav()?.trail() || [];
  if (trail.length > 0 && activePane && !state.trailPanes[trail.length - 1]) {
    state.trailPanes[trail.length - 1] = { windowId: win.id, paneId: activePane.id };
  }
  callbacks.syncBrowserHistoryFromTrail();

  const existingPanes = new Map<string, HTMLElement>();
  if (prevWinId === win.id) {
    stage.querySelectorAll<HTMLElement>('.pane[data-pane-id]').forEach((el) => {
      const pid = el.dataset.paneId || '';
      if (pid) existingPanes.set(pid, el);
    });
    const validIds = new Set(panes.map((p) => p.id));
    for (const [cacheKey, cached] of Array.from(state.phoneDetachedPaneCache.entries())) {
      const pid = cacheKey.startsWith(`${win.id}:`) ? cacheKey.slice(win.id.length + 1) : '';
      if (!pid || !validIds.has(pid)) {
        state.phoneDetachedPaneCache.delete(cacheKey);
        state.paneAbortControllers.get(cacheKey)?.abort();
        state.paneAbortControllers.delete(cacheKey);
        continue;
      }
      if (!existingPanes.has(pid)) existingPanes.set(pid, cached.paneEl);
    }
  }

  const preDetachScrolls = new Map<string, ReturnType<typeof snapshotInnerScrolls>>();
  if (mode !== 'desktop' || Boolean(zoomedPane)) {
    for (const [pid, el] of existingPanes.entries()) {
      if (el.isConnected) {
        preDetachScrolls.set(pid, snapshotInnerScrolls(el));
      }
    }
  }
  const { reconcile, cleanupUnused, createdPanes } = createPaneReconciler(
    state,
    host,
    win,
    helpers,
    existingPanes,
    skipNonPreserveRemount,
    preDetachScrolls,
  );

  const pendingWinSlide = host.getPendingWinSlide();
  let stageSlideDir: -1 | 1 | 0 = 0;
  let stageSlideDistPx: number | undefined;
  if (
    pendingWinSlide &&
    pendingWinSlide.targetWinId === win.id &&
    Date.now() < pendingWinSlide.until
  ) {
    stageSlideDir = pendingWinSlide.dir;
    stageSlideDistPx = pendingWinSlide.distancePx;
    host.setPendingWinSlide(null);
  }
  let paneSlideDir: -1 | 1 | 0 = 0;
  let paneSlideDistPx: number | undefined;
  if (
    state.pendingPaneSlide &&
    state.pendingPaneSlide.winId === win.id &&
    activePane &&
    state.pendingPaneSlide.targetPaneId === activePane.id &&
    Date.now() < state.pendingPaneSlide.until
  ) {
    paneSlideDir = state.pendingPaneSlide.dir;
    paneSlideDistPx = state.pendingPaneSlide.distancePx;
    state.pendingPaneSlide = null;
  }

  const runStageSlide = (targetEl: HTMLElement | null): void => {
    if (!targetEl || prefersReducedMotion()) return;
    if (stageSlideDir !== 0) {
      void animateEnter(targetEl, stageSlideDir > 0 ? 'slide-forward' : 'slide-back', {
        distancePx: stageSlideDistPx,
      });
    } else if (paneSlideDir !== 0) {
      void animateEnter(targetEl, paneSlideDir > 0 ? 'slide-forward' : 'slide-back', {
        distancePx: paneSlideDistPx,
      });
    }
  };

  const prevTopoSig = stage.dataset.buildTopoSig || '';
  const prevMode = stage.dataset.buildMode || '';
  const effMode = slackMobile ? 'slack-nav' : mode;
  const isStackMode = mode === 'phone' && Boolean(state.phoneStackModeByWin.get(win.id));
  const nextTopoSig = buildStageTopologySig(win, effMode, isStackMode);
  const canFlipPanes =
    prevWinId === win.id &&
    prevMode === effMode &&
    !stageSlideDir &&
    !paneSlideDir &&
    Boolean(prevTopoSig) &&
    prevTopoSig !== nextTopoSig;
  const survivingPanes = canFlipPanes
    ? Array.from(existingPanes.values()).filter((p) => p.isConnected)
    : [];

  const applyStageLayout = (mutate: () => void): void => {
    if (canFlipPanes && survivingPanes.length > 0) {
      void animateConstructionFlip(survivingPanes, mutate, { durationMs: 130, scale: false });
    } else {
      mutate();
    }
    setDatasetIfChanged(stage, 'buildTopoSig', nextTopoSig);
    setDatasetIfChanged(stage, 'buildMode', effMode);
    if (prevTopoSig && !stageSlideDir && createdPanes.length > 0) {
      createdPanes.forEach((paneEl, idx) => {
        void animateConstructionStage(paneEl, 'shell', {
          durationMs: 130,
          delayMs: Math.min(idx, 3) * 16,
        });
      });
    }
  };

  const nextChromeSig = `${win.id}|${win.name || ''}|${win.zoomed_pane || ''}|${effMode}|${windowChrome}|${nextTopoSig}|${stageWidth}|${panes
    .map(
      (p) =>
        `${p.id}:${p.kind || ''}:${p.title || ''}:${resolvePaneChrome(p, win)}:${resolvePaneSurface(p) || ''}`,
    )
    .join(',')}`;
  const computeChromeSigToApply = (): string | null => {
    const canSkip =
      prevWinId === win.id &&
      !canFlipPanes &&
      createdPanes.length === 0 &&
      stage.dataset.chromeSig === nextChromeSig;
    return canSkip ? null : nextChromeSig;
  };

  if (slackMobile && activePane) {
    let slideTarget: HTMLElement | null = null;
    applyStageLayout(() => {
      const shell = reconcileSlackNavStage(
        state,
        host,
        callbacks,
        stage,
        win,
        helpers,
        panes,
        activePane,
        zoomedPane,
        reconcile,
      );
      syncChildrenInPlace(stage, [shell]);
      slideTarget = shell.querySelector<HTMLElement>(':scope > .pane-stage-body');
    });
    runStageSlide(slideTarget);
    finishStageRender(
      state,
      host,
      callbacks,
      stage,
      win,
      helpers,
      panes,
      false,
      false,
      draft,
      cleanupUnused,
      computeChromeSigToApply(),
    );
    return;
  }

  if (mode === 'desktop' || !activePane) {
    applyStageLayout(() => {
      if (zoomedPane) {
        syncChildrenInPlace(stage, [reconcile(zoomedPane)]);
      } else if (win.root) {
        const existingRoot = prevWinId === win.id ? stage.firstElementChild : null;
        syncChildrenInPlace(stage, [renderTiledNode(win.root, reconcile, helpers, existingRoot)]);
      } else {
        syncChildrenInPlace(stage, []);
      }
    });
    runStageSlide(stage.firstElementChild as HTMLElement | null);
    finishStageRender(
      state,
      host,
      callbacks,
      stage,
      win,
      helpers,
      panes,
      !zoomedPane && panes.length >= 2,
      false,
      draft,
      cleanupUnused,
      computeChromeSigToApply(),
    );
    return;
  }

  if (mode === 'phone') {
    const effectiveStack = isStackMode && !zoomedPane && panes.length > 1;
    let slideTarget: HTMLElement | null = null;
    applyStageLayout(() => {
      const shell = reconcilePhoneStage(
        state,
        host,
        callbacks,
        stage,
        win,
        helpers,
        panes,
        activePane,
        zoomedPane,
        reconcile,
        isStackMode,
      );
      syncChildrenInPlace(stage, [shell]);
      slideTarget = shell.querySelector<HTMLElement>(':scope > .pane-stage-body');
    });
    runStageSlide(slideTarget);
    finishStageRender(
      state,
      host,
      callbacks,
      stage,
      win,
      helpers,
      panes,
      effectiveStack,
      effectiveStack,
      draft,
      cleanupUnused,
      computeChromeSigToApply(),
    );
    return;
  }

  let slideTarget: HTMLElement | null = null;
  applyStageLayout(() => {
    const shell = reconcileFoldStage(
      state,
      host,
      callbacks,
      stage,
      win,
      helpers,
      panes,
      activePane,
      zoomedPane,
      reconcile,
    );
    syncChildrenInPlace(stage, [shell]);
    slideTarget = shell.querySelector<HTMLElement>(':scope > .pane-stage-body');
  });
  runStageSlide(slideTarget);
  finishStageRender(
    state,
    host,
    callbacks,
    stage,
    win,
    helpers,
    panes,
    !zoomedPane,
    false,
    draft,
    cleanupUnused,
    computeChromeSigToApply(),
  );
}
