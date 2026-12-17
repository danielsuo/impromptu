import {
  createIcon,
  createIconSvg,
  createMenu,
  createTabs,
} from '@imp/components';
import { propose } from '@imp/doors';
import {
  animateFlip,
  animateIconAction,
  animateScroll,
  attachSlidingIndicator,
  attachSwipePager,
  prefersReducedMotion,
} from '@imp/motion';
import { WORKSPACE_DOORS } from './actions';
import {
  applyPaneCollapseUi,
  applyPhoneStackFlex,
  classifyStageCollapseModes,
  collapseKey,
  getPhoneStackWeights,
  getSessionWindows,
  isSlackMobileNav,
  syncChildrenInPlace,
  syncCollapsedSplitAncestors,
} from './layout';
import type {
  CollapseMode,
  PaneSvgKind,
  WorkspaceHostAdapter,
  WorkspaceState,
} from './types';

export interface ChromeCallbacks {
  rerender: () => void;
  activatePane: (
    win: TmuxWindowRef,
    paneId: string,
    helpers: TmuxStageHelpers,
    slideDir?: -1 | 1,
    distancePx?: number,
  ) => void;
  optimisticStageWindow: (winId: string) => boolean;
  syncBrowserHistoryFromTrail: () => void;
  syncViewPersistence?: (win: TmuxWindowRef) => void;
}

/** Creates a crisp stroke SVG icon for pane header and switcher controls. */
export function mkPaneSvg(kind: PaneSvgKind, size = 14): SVGSVGElement {
  const iconMap: Partial<Record<PaneSvgKind, IconName>> = {
    'split-h': 'split-h',
    'split-v': 'split-v',
    zoom: 'zoom',
    unzoom: 'unzoom',
    popout: 'popout',
    feedback: 'bug',
    close: 'close',
    more: 'more',
    'chev-right': 'chevron-right',
    'chev-down': 'chevron-down',
  };
  const iconName = iconMap[kind];
  if (iconName) {
    return createIcon(iconName, size);
  }
  const paths: Record<'grip' | 'chev-left', readonly string[]> = {
    grip: [
      'M9 6h.01',
      'M15 6h.01',
      'M9 12h.01',
      'M15 12h.01',
      'M9 18h.01',
      'M15 18h.01',
    ],
    'chev-left': ['M15 18l-6-6 6-6'],
  };
  return createIconSvg(kind === 'grip' ? paths.grip : paths['chev-left'], { size });
}

/** Replaces a button's SVG child only when the icon kind or size changes. */
export function setButtonSvgIfChanged(
  btn: HTMLButtonElement,
  kind: PaneSvgKind,
  size = 14,
): void {
  if (
    btn.dataset.svgKind === kind &&
    btn.dataset.svgSize === String(size) &&
    btn.firstElementChild?.tagName.toLowerCase() === 'svg'
  ) {
    return;
  }
  btn.dataset.svgKind = kind;
  btn.dataset.svgSize = String(size);
  btn.replaceChildren(mkPaneSvg(kind, size));
}

export function closeAllPaneMoreMenus(except?: HTMLElement | null): void {
  document.querySelectorAll<HTMLElement>('.pane-more-menu').forEach((menu) => {
    if (except && (menu === except || except.contains(menu))) return;
    const maybeMenu = menu as HTMLElement & { close?: (restoreFocus?: boolean) => void };
    if (typeof maybeMenu.close === 'function') {
      maybeMenu.close(false);
    } else {
      menu.hidden = true;
    }
    const wrap = menu.closest('.pane-more-wrap');
    const btn = wrap?.querySelector<HTMLButtonElement>('[data-action="pane-more"]');
    btn?.setAttribute('aria-expanded', 'false');
  });
}

export function openPaneActionMenu(
  anchorBtn: HTMLButtonElement,
  ownerWrap: HTMLElement,
  getItems: () => MenuItemConfig[],
): ImpMenuElement {
  let menu = ownerWrap.querySelector<ImpMenuElement>(':scope > .pane-more-menu');
  if (!menu) {
    menu = createMenu({
      className: 'pane-more-menu',
      ariaLabel: 'Pane actions',
      anchor: anchorBtn,
      positionMode: 'fixed',
      items: getItems(),
    });
    ownerWrap.appendChild(menu);
  }
  anchorBtn.onclick = (ev: MouseEvent) => {
    ev.stopPropagation();
    closeAllPaneMoreMenus(menu);
    menu!.config = {
      className: 'pane-more-menu',
      ariaLabel: 'Pane actions',
      anchor: anchorBtn,
      positionMode: 'fixed',
      items: getItems(),
    };
    menu!.toggle(anchorBtn);
  };
  return menu;
}

function applySwitcherScrollFadeAttrs(
  tabs: HTMLElement,
  maxScroll: number,
  scrollLeft: number,
): void {
  if (maxScroll <= 2) {
    if (tabs.hasAttribute('data-scroll-left')) tabs.removeAttribute('data-scroll-left');
    if (tabs.hasAttribute('data-scroll-right')) tabs.removeAttribute('data-scroll-right');
    return;
  }
  const left = scrollLeft > 2;
  const right = scrollLeft < maxScroll - 2;
  if (left) {
    if (tabs.dataset.scrollLeft !== '1') tabs.dataset.scrollLeft = '1';
  } else if (tabs.hasAttribute('data-scroll-left')) {
    tabs.removeAttribute('data-scroll-left');
  }
  if (right) {
    if (tabs.dataset.scrollRight !== '1') tabs.dataset.scrollRight = '1';
  } else if (tabs.hasAttribute('data-scroll-right')) {
    tabs.removeAttribute('data-scroll-right');
  }
}

/** Updates left/right scroll fade data attributes on a pane-switcher tab strip. */
export function syncSwitcherScrollFade(tabs: HTMLElement): void {
  const maxScroll = Math.max(0, tabs.scrollWidth - tabs.clientWidth);
  const scrollLeft = maxScroll > 2 ? tabs.scrollLeft : 0;
  applySwitcherScrollFadeAttrs(tabs, maxScroll, scrollLeft);
}

export function getOrAttachPaneSwitcherIndicator(
  state: WorkspaceState,
  tabs: HTMLElement,
  bar?: HTMLElement | null,
): SlidingIndicatorHandle {
  const existing = state.paneSwitcherIndicators.get(tabs);
  if (existing) return existing;
  const hostEl = bar || tabs.parentElement || tabs;
  const handle = attachSlidingIndicator({
    container: tabs,
    host: hostEl,
    activeSelector: '.pane-pill.active',
    mode: 'underline',
    indicatorClass: 'pane-switcher-indicator',
  });
  state.paneSwitcherIndicators.set(tabs, handle);
  return handle;
}

export function ensureStageSwipePager(
  state: WorkspaceState,
  host: WorkspaceHostAdapter,
  callbacks: ChromeCallbacks,
  body: HTMLElement,
): void {
  if (state.swipeStageBound.has(body)) return;
  state.swipeStageBound.add(body);
  attachSwipePager({
    surface: body,
    edgeGuardPx: 20,
    isEnabled: () => {
      const ctx = state.swipeStageCtxMap.get(body);
      const drag = host.getDrag();
      if (drag?.isDragging?.() || drag?.isActive?.()) return false;
      return Boolean(ctx && ctx.mode !== 'none' && !body.classList.contains('is-phone-stack'));
    },
    getTrack: () => body.querySelector<HTMLElement>(':scope > .phone-pane-slot') || body,
    canSwipe: (dir: -1 | 1) => {
      const ctx = state.swipeStageCtxMap.get(body);
      if (!ctx) return false;
      if (ctx.mode === 'pane-tabs') {
        const idx = ctx.panes.findIndex((p) => p.id === ctx.activePaneId);
        return idx >= 0 && idx + dir >= 0 && idx + dir < ctx.panes.length;
      }
      if (ctx.mode === 'slack-nav') {
        return dir === -1 && ctx.activePaneKind !== 'channels';
      }
      if (ctx.mode === 'window-tabs') {
        const wins = getSessionWindows(host);
        const idx = wins.findIndex((w) => w.id === ctx.win.id);
        return idx >= 0 && idx + dir >= 0 && idx + dir < wins.length;
      }
      return false;
    },
    onProgress: (fraction: number, dir: -1 | 1) => {
      const ctx = state.swipeStageCtxMap.get(body);
      if (!ctx || ctx.mode !== 'pane-tabs') return;
      const tabs = ctx.shell.querySelector<HTMLElement>(
        ':scope > .pane-switcher > .pane-switcher-tabs',
      );
      if (!tabs) return;
      const ind = getOrAttachPaneSwitcherIndicator(state, tabs);
      const idx = ctx.panes.findIndex((p) => p.id === ctx.activePaneId);
      if (idx < 0) return;
      const curPill = tabs.querySelector<HTMLElement>(
        `.pane-pill[data-pane-id="${CSS.escape(ctx.activePaneId)}"]`,
      );
      const neighbor = ctx.panes[idx + dir];
      const nextPill = neighbor
        ? tabs.querySelector<HTMLElement>(
            `.pane-pill[data-pane-id="${CSS.escape(neighbor.id)}"]`,
          )
        : null;
      ind.setProgress(curPill, nextPill, dir * fraction);
    },
    onCommit: (dir: -1 | 1, remainingPx: number) => {
      const ctx = state.swipeStageCtxMap.get(body);
      if (!ctx) return;
      const runCmd = ctx.helpers?.runCmd || host.getRunCmd();
      if (ctx.mode === 'pane-tabs') {
        const idx = ctx.panes.findIndex((p) => p.id === ctx.activePaneId);
        const nextPane = idx >= 0 ? ctx.panes[idx + dir] : null;
        if (!nextPane || !runCmd) return;
        state.pendingPaneSlide = {
          winId: ctx.win.id,
          targetPaneId: nextPane.id,
          dir,
          distancePx: Math.min(56, Math.round(remainingPx * 0.3)),
          until: Date.now() + 900,
        };
        const trail = host.nav()?.trail() || [];
        if (trail.length > 0 && trail[trail.length - 1].windowId === ctx.win.id) {
          state.trailPanes[trail.length - 1] = { windowId: ctx.win.id, paneId: nextPane.id };
        }
        void propose(WORKSPACE_DOORS.selectPane, { runCmd, target: nextPane.id });
        return;
      }
      if (ctx.mode === 'slack-nav') {
        const nav = host.nav();
        if (nav?.back) {
          void nav.back();
        } else {
          const channelsPane = ctx.panes.find((p) => p.kind === 'channels');
          if (channelsPane && runCmd) {
            void propose(WORKSPACE_DOORS.selectPane, { runCmd, target: channelsPane.id });
          }
        }
        return;
      }
      if (ctx.mode === 'window-tabs') {
        const wins = getSessionWindows(host);
        const idx = wins.findIndex((w) => w.id === ctx.win.id);
        const nextWin = idx >= 0 ? wins[idx + dir] : null;
        if (!nextWin || !runCmd) return;
        host.setPendingWinSlide({
          targetWinId: nextWin.id,
          dir,
          distancePx: Math.min(48, Math.round(remainingPx * 0.25)),
          until: Date.now() + 900,
        });
        const rollback = host.barOptimisticSelectWindow(nextWin.id);
        callbacks.optimisticStageWindow(nextWin.id);
        Promise.resolve(
          propose(WORKSPACE_DOORS.selectWindow, { runCmd, target: nextWin.id }),
        ).catch(() => {
          rollback?.();
        });
      }
    },
    onCancel: () => {
      const ctx = state.swipeStageCtxMap.get(body);
      if (!ctx || ctx.mode !== 'pane-tabs') return;
      const tabs = ctx.shell.querySelector<HTMLElement>(
        ':scope > .pane-switcher > .pane-switcher-tabs',
      );
      if (!tabs) return;
      getOrAttachPaneSwitcherIndicator(state, tabs).sync(false);
    },
  });
}

interface CorePaneActionSpec {
  id: string;
  headerAction: string;
  moreAction: string;
  iconKind: PaneSvgKind;
  menuIcon?: IconName;
  headerTitle: string;
  menuLabel: string;
  danger?: boolean;
  active?: boolean;
  pressed?: boolean;
  headerAttrs?: Record<string, string>;
  menuAttrs?: Record<string, string>;
  onTrigger: () => void;
}

function buildCorePaneActions(
  host: WorkspaceHostAdapter,
  pane: TmuxPane,
  win: TmuxWindowRef,
  helpers: TmuxStageHelpers,
  paneEl?: HTMLElement | null,
  opts?: { includeZoom?: boolean },
): CorePaneActionSpec[] {
  const pid = pane.id;
  const isZoomed = Boolean(pid && win.zoomed_pane === pid);
  const actions: CorePaneActionSpec[] = [
    {
      id: 'split-h',
      headerAction: 'pane-split-h',
      moreAction: 'split-h',
      iconKind: 'split-h',
      menuIcon: 'split-h',
      headerTitle: 'Split horizontal',
      menuLabel: 'Split horizontal',
      onTrigger: () => {
        void propose(WORKSPACE_DOORS.splitWindow, {
          runCmd: helpers.runCmd,
          target: pid,
          dir: 'horizontal',
          ratio: 0.5,
        });
      },
    },
    {
      id: 'split-v',
      headerAction: 'pane-split-v',
      moreAction: 'split-v',
      iconKind: 'split-v',
      menuIcon: 'split-v',
      headerTitle: 'Split vertical',
      menuLabel: 'Split vertical',
      onTrigger: () => {
        void propose(WORKSPACE_DOORS.splitWindow, {
          runCmd: helpers.runCmd,
          target: pid,
          dir: 'vertical',
          ratio: 0.5,
        });
      },
    },
  ];
  if (opts?.includeZoom !== false) {
    actions.push({
      id: 'zoom',
      headerAction: 'pane-zoom-toggle',
      moreAction: 'zoom',
      iconKind: isZoomed ? 'unzoom' : 'zoom',
      menuIcon: isZoomed ? 'unzoom' : 'zoom',
      headerTitle: isZoomed ? 'Restore pane' : 'Maximize pane',
      menuLabel: isZoomed ? 'Unzoom pane' : 'Zoom pane',
      active: isZoomed,
      pressed: isZoomed,
      menuAttrs: { 'data-action': 'pane-zoom-toggle' },
      onTrigger: () => {
        void propose(WORKSPACE_DOORS.zoomPane, { runCmd: helpers.runCmd, target: pid });
      },
    });
  }
  actions.push({
    id: 'popout',
    headerAction: 'pane-popout',
    moreAction: 'popout',
    iconKind: 'popout',
    menuIcon: 'popout',
    headerTitle: 'Pop out pane',
    menuLabel: 'Pop out pane',
    menuAttrs: { 'data-action': 'pane-popout' },
    onTrigger: () => {
      if (typeof window === 'undefined') return;
      const triggerBtn =
        paneEl?.querySelector<HTMLElement>(
          ':scope > .pane-hdr [data-action="pane-popout"]',
        ) ||
        paneEl?.querySelector<HTMLElement>(
          ':scope > .pane-hdr [data-action="pane-more"]',
        ) ||
        paneEl ||
        null;
      window.dispatchEvent(
        new CustomEvent('imp:pane-popout', {
          detail: {
            paneId: pid,
            mode: 'popout',
            focusTrigger: triggerBtn,
          },
        }),
      );
    },
  });
  const fb = host.feedback();
  if (typeof fb?.open === 'function') {
    actions.push({
      id: 'pane-feedback',
      headerAction: 'pane-feedback',
      moreAction: 'pane-feedback',
      iconKind: 'feedback',
      menuIcon: 'bug',
      headerTitle: 'Send feedback on pane',
      menuLabel: 'Send feedback on pane',
      headerAttrs: { 'data-pane-feedback': '1' },
      menuAttrs: { 'data-pane-feedback': '1' },
      onTrigger: () => {
        const fbApi = host.feedback();
        if (typeof fbApi?.open !== 'function') return;
        const targetEl =
          paneEl ||
          document.querySelector<HTMLElement>(`#stage .pane[data-pane-id="${CSS.escape(pid)}"]`);
        const ctx: FeedbackPaneContext =
          (targetEl && fbApi.resolvePaneContext?.(targetEl, win)) || {
            pane_id: pid,
            widget: pane.kind,
            title: pane.title || pane.kind || pid,
            window_id: win.id,
            window: win.name || win.id,
          };
        fbApi.open({ targetEl, pane: ctx });
      },
    });
  }
  actions.push({
    id: 'close',
    headerAction: 'pane-close',
    moreAction: 'close',
    iconKind: 'close',
    menuIcon: 'close',
    headerTitle: 'Close pane',
    menuLabel: 'Close pane',
    danger: true,
    onTrigger: () => {
      void propose(WORKSPACE_DOORS.closePane, { runCmd: helpers.runCmd, target: pid });
    },
  });
  return actions;
}

export function buildPaneMoreMenuItems(
  host: WorkspaceHostAdapter,
  pane: TmuxPane,
  win: TmuxWindowRef,
  helpers: TmuxStageHelpers,
  paneEl?: HTMLElement | null,
  opts?: { includeZoom?: boolean },
): MenuItemConfig[] {
  const pid = pane.id;
  const items: MenuItemConfig[] = buildCorePaneActions(
    host,
    pane,
    win,
    helpers,
    paneEl,
    opts,
  ).map((spec) => ({
    id: spec.id,
    label: spec.menuLabel,
    icon: spec.menuIcon,
    danger: spec.danger,
    attrs: { 'data-more-action': spec.moreAction, ...(spec.menuAttrs || {}) },
    onSelect: spec.onTrigger,
  }));
  const kinds = host.splitKinds();
  if (kinds.length) {
    items.push({
      id: 'split-with-hdr',
      label: 'Split with…',
      disabled: true,
    });
    for (const k of kinds) {
      if (!k?.kind) continue;
      const title = k.title || k.kind;
      items.push({
        id: `split-kind:${k.kind}`,
        label: `+ ${title}`,
        icon: 'split-h',
        attrs: { 'data-more-action': 'split-kind', 'data-split-kind': k.kind },
        onSelect: () => {
          void propose(WORKSPACE_DOORS.splitWindow, {
            runCmd: helpers.runCmd,
            target: pid,
            dir: 'horizontal',
            ratio: 0.45,
            paneKind: k.kind,
            paneTitle: title,
          });
        },
      });
    }
  }
  return items;
}

export function reconcileSwitcher(
  state: WorkspaceState,
  host: WorkspaceHostAdapter,
  callbacks: ChromeCallbacks,
  shell: HTMLElement,
  panes: TmuxPane[],
  activePaneId: string,
  companionId: string | null,
  win: TmuxWindowRef,
  helpers: TmuxStageHelpers,
  isPhone: boolean,
  isStackMode: boolean,
): HTMLElement {
  const showSwitcher =
    (isPhone || state.currentMode === 'fold') &&
    panes.length > 1 &&
    !isSlackMobileNav(panes);
  const existingBar = shell.querySelector<HTMLElement>(':scope > .pane-switcher');
  if (!showSwitcher) {
    if (existingBar) {
      const oldTabs = existingBar.querySelector<HTMLElement>(':scope > .pane-switcher-tabs');
      if (oldTabs) {
        state.paneSwitcherIndicators.get(oldTabs)?.destroy();
        state.paneSwitcherIndicators.delete(oldTabs);
      }
      existingBar.remove();
    }
    return existingBar || document.createElement('div');
  }
  let bar = existingBar;
  let tabs = bar?.querySelector<HTMLElement>(':scope > .pane-switcher-tabs') || null;
  if (!bar || !tabs) {
    bar = document.createElement('div');
    bar.className = 'pane-switcher';
    // Compose the tablist via @imp/components `createTabs` so tablist ARIA stays strictly inside Layer 1.
    const tabsHost = createTabs({ items: [], ariaLabel: 'Window panes' });
    tabsHost.disconnectedCallback();
    const adopted = tabsHost.querySelector<HTMLElement>('.imp-tablist');
    if (adopted) {
      adopted.className = 'pane-switcher-tabs';
      tabs = adopted;
    } else {
      tabs = document.createElement('div');
      tabs.className = 'pane-switcher-tabs';
      tabs.setAttribute('aria-label', 'Window panes');
    }
    tabs.addEventListener(
      'scroll',
      () => {
        if (tabs) syncSwitcherScrollFade(tabs);
      },
      { passive: true },
    );
    if (typeof ResizeObserver === 'function') {
      let rafId = 0;
      let lastRoW = -1;
      const observedTabs = tabs;
      const ro = new ResizeObserver((entries) => {
        const ent = entries[entries.length - 1];
        const w = ent ? Math.round(ent.contentRect.width) : -1;
        if (w >= 0 && w === lastRoW) return;
        lastRoW = w;
        if (observedTabs.dataset.switcherSyncRaf) return;
        if (rafId) cancelAnimationFrame(rafId);
        rafId = requestAnimationFrame(() => {
          rafId = 0;
          if (observedTabs.isConnected) syncSwitcherScrollFade(observedTabs);
        });
      });
      ro.observe(observedTabs);
    }
    tabs.addEventListener('keydown', (ev: KeyboardEvent) => {
      if (!tabs) return;
      const btns = Array.from(tabs.querySelectorAll<HTMLButtonElement>('.pane-pill'));
      if (!btns.length) return;
      const curIdx = btns.indexOf(ev.target as HTMLButtonElement);
      if (curIdx < 0) return;
      let nextIdx = -1;
      if (ev.key === 'ArrowRight') nextIdx = (curIdx + 1) % btns.length;
      else if (ev.key === 'ArrowLeft') nextIdx = (curIdx - 1 + btns.length) % btns.length;
      else if (ev.key === 'Home') nextIdx = 0;
      else if (ev.key === 'End') nextIdx = btns.length - 1;
      if (nextIdx >= 0) {
        ev.preventDefault();
        btns[nextIdx].focus();
        btns[nextIdx].click();
      }
    });
    bar.appendChild(tabs);
  }
  const existingPills = new Map<string, HTMLButtonElement>();
  tabs.querySelectorAll<HTMLButtonElement>(':scope > .pane-pill[data-pane-id]').forEach((b) => {
    const pid = b.dataset.paneId;
    if (pid) existingPills.set(pid, b);
  });
  const desiredTabs: HTMLElement[] = [];
  const activePane = panes.find((p) => p.id === activePaneId) || panes[0];
  for (const p of panes) {
    let btn = existingPills.get(p.id);
    if (!btn) {
      btn = document.createElement('button');
      btn.type = 'button';
      btn.setAttribute('role', 'tab');
      btn.dataset.paneId = p.id;
    }
    const isAct = p.id === activePaneId;
    const isComp = Boolean(companionId && p.id === companionId && p.id !== activePaneId);
    btn.className = `pane-pill${isAct ? ' active' : ''}${isComp ? ' companion' : ''}`;
    btn.setAttribute('aria-selected', isAct ? 'true' : 'false');
    btn.tabIndex = isAct ? 0 : -1;
    const label = p.title || p.kind || p.id;
    if (btn.textContent !== label) btn.textContent = label;
    btn.title = `${label} (${p.kind})`;
    btn.onclick = () => {
      if (isPhone && isStackMode) {
        state.pendingFocusPaneId = p.id;
        void propose(WORKSPACE_DOORS.selectPane, { runCmd: helpers.runCmd, target: p.id });
        const targetEl = shell.querySelector<HTMLElement>(`.pane[data-pane-id="${p.id}"]`);
        const stackEl = shell.querySelector<HTMLElement>('.pane-stage-body.is-phone-stack');
        if (targetEl && stackEl) {
          const dstTop = Math.max(0, targetEl.offsetTop - 4);
          animateScroll(stackEl, { top: dstTop });
        } else {
          targetEl?.scrollIntoView({
            behavior: prefersReducedMotion() ? 'auto' : 'smooth',
            block: 'nearest',
          });
        }
        return;
      }
      if (!isPhone && state.currentMode === 'fold' && p.id !== activePaneId && activePaneId) {
        if (p.id === companionId) {
          state.pinnedCompanionByWin.set(win.id, { activeId: p.id, companionId: activePaneId });
          state.lastCompanionByWin.set(win.id, activePaneId);
          void propose(WORKSPACE_DOORS.selectPane, { runCmd: helpers.runCmd, target: p.id });
          return;
        }
        state.pinnedCompanionByWin.set(win.id, { activeId: activePaneId, companionId: p.id });
        state.lastCompanionByWin.set(win.id, p.id);
        callbacks.rerender();
        return;
      }
      if (p.id !== activePaneId) {
        const curIdx = panes.findIndex((x) => x.id === activePaneId);
        const nxtIdx = panes.findIndex((x) => x.id === p.id);
        const slideDir: -1 | 1 = curIdx >= 0 && nxtIdx >= 0 && nxtIdx < curIdx ? -1 : 1;
        callbacks.activatePane(win, p.id, helpers, slideDir);
      }
    };
    desiredTabs.push(btn);
  }
  const isFreshSwitcher = !existingBar;
  const prevActiveId = bar?.dataset.activePaneId || '';
  if (bar) bar.dataset.activePaneId = activePaneId;
  const indicator = getOrAttachPaneSwitcherIndicator(state, tabs, bar);
  syncChildrenInPlace(tabs, desiredTabs);
  let moreWrap = bar.querySelector<HTMLElement>(':scope > .pane-more-wrap');
  let moreBtn =
    moreWrap?.querySelector<HTMLButtonElement>(':scope > button[data-action="pane-switcher-more"]') ||
    null;
  if (!moreWrap || !moreBtn) {
    moreWrap = document.createElement('span');
    moreWrap.className = 'pane-more-wrap';
    moreBtn = document.createElement('button');
    moreBtn.type = 'button';
    moreBtn.className = 'pane-switcher-more';
    moreBtn.dataset.action = 'pane-switcher-more';
    moreBtn.setAttribute('aria-haspopup', 'menu');
    moreBtn.setAttribute('aria-expanded', 'false');
    moreBtn.title = 'Pane view & actions';
    moreBtn.setAttribute('aria-label', 'Pane view & actions');
    setButtonSvgIfChanged(moreBtn, 'more');
    moreWrap.appendChild(moreBtn);
  }
  if (activePane) {
    const showStackToggle = isPhone && panes.length >= 2 && !win.zoomed_pane;
    const showZoomToggle = !isPhone || !isStackMode;
    openPaneActionMenu(moreBtn, moreWrap, () => {
      const items: MenuItemConfig[] = [];
      if (showStackToggle) {
        items.push({
          id: 'phone-stack-toggle',
          label: isStackMode ? '1-Pane view' : 'Stack panes',
          icon: 'split-v',
          attrs: {
            'data-action': 'phone-stack-toggle',
            'data-more-action': 'phone-stack-toggle',
            'aria-pressed': isStackMode ? 'true' : 'false',
          },
          onSelect: () => {
            state.phoneStackModeByWin.set(win.id, !isStackMode);
            callbacks.rerender();
          },
        });
      }
      const activePaneEl = shell.querySelector<HTMLElement>(
        `.pane[data-pane-id="${CSS.escape(activePane.id)}"]`,
      );
      items.push(
        ...buildPaneMoreMenuItems(host, activePane, win, helpers, activePaneEl, {
          includeZoom: showZoomToggle && panes.length >= 2,
        }),
      );
      return items;
    });
  }
  const barKids: HTMLElement[] = [tabs, moreWrap, indicator.element];
  syncChildrenInPlace(bar, barKids);
  const shouldScrollActive = Boolean(prevActiveId && prevActiveId !== activePaneId);
  const prevRaf = Number(tabs.dataset.switcherSyncRaf || '0');
  if (prevRaf && typeof cancelAnimationFrame === 'function') {
    cancelAnimationFrame(prevRaf);
  }
  const runSwitcherSync = (): void => {
    delete tabs.dataset.switcherSyncRaf;
    if (!tabs.isConnected) return;
    // Phase 1 (read all geometry before any DOM/attribute writes to avoid read->write->read thrash).
    const cw = tabs.clientWidth;
    const sw = tabs.scrollWidth;
    const maxScroll = Math.max(0, sw - cw);
    const curScrollLeft = maxScroll > 2 ? tabs.scrollLeft : 0;
    let targetLeft = -1;
    if (shouldScrollActive && maxScroll > 2) {
      const activePillEl = tabs.querySelector<HTMLElement>('.pane-pill.active');
      if (activePillEl) {
        const centered = Math.round(
          activePillEl.offsetLeft - (cw - activePillEl.offsetWidth) / 2,
        );
        const clamped = Math.max(0, Math.min(maxScroll, centered));
        if (Math.abs(curScrollLeft - clamped) > 2) {
          targetLeft = clamped;
        }
      }
    }
    indicator.sync(isFreshSwitcher);
    // Phase 2 (write attributes & scroll animation after indicator geometry read).
    applySwitcherScrollFadeAttrs(tabs, maxScroll, curScrollLeft);
    if (targetLeft >= 0) {
      void animateScroll(tabs, {
        left: targetLeft,
        durationMs: 180,
        onFinish: () => {
          if (tabs) syncSwitcherScrollFade(tabs);
        },
      });
    }
  };
  if (typeof window.requestAnimationFrame === 'function') {
    tabs.dataset.switcherSyncRaf = String(window.requestAnimationFrame(runSwitcherSync));
  } else {
    runSwitcherSync();
  }
  return bar;
}

/** Reconciles the 5 inline pane header action buttons (Split H/V, Maximize, Feedback, Close). */
export function syncPaneHeaderActions(
  host: WorkspaceHostAdapter,
  hdr: HTMLElement,
  paneEl: HTMLElement,
  pane: TmuxPane,
  win: TmuxWindowRef,
  helpers: TmuxStageHelpers,
): void {
  let actionsEl = hdr.querySelector<HTMLElement>(':scope > .pane-hdr-actions');
  if (!actionsEl) {
    actionsEl = document.createElement('div');
    actionsEl.className = 'pane-hdr-actions';
    actionsEl.setAttribute('role', 'group');
    actionsEl.setAttribute('aria-label', 'Pane actions');
  }
  const existingBtns = new Map<string, HTMLButtonElement>();
  actionsEl.querySelectorAll<HTMLButtonElement>(':scope > button[data-action]').forEach((b) => {
    const act = b.dataset.action;
    if (act) existingBtns.set(act, b);
  });

  const btns = buildCorePaneActions(host, pane, win, helpers, paneEl).map((spec) => {
    let btn = existingBtns.get(spec.headerAction);
    if (!btn) {
      btn = document.createElement('button');
      btn.type = 'button';
      btn.dataset.action = spec.headerAction;
    }
    btn.className = `pane-icon-btn${spec.danger ? ' danger' : ''}${spec.active ? ' active' : ''}`;
    if (btn.title !== spec.headerTitle) btn.title = spec.headerTitle;
    if (btn.getAttribute('aria-label') !== spec.headerTitle) {
      btn.setAttribute('aria-label', spec.headerTitle);
    }
    if (spec.pressed !== undefined) {
      btn.setAttribute('aria-pressed', spec.pressed ? 'true' : 'false');
    } else {
      btn.removeAttribute('aria-pressed');
    }
    if (spec.headerAttrs) {
      for (const [k, v] of Object.entries(spec.headerAttrs)) {
        if (btn.getAttribute(k) !== v) btn.setAttribute(k, v);
      }
    }
    setButtonSvgIfChanged(btn, spec.iconKind, 13);
    btn.onclick = (ev: MouseEvent) => {
      ev.stopPropagation();
      spec.onTrigger();
    };
    return btn;
  });

  syncChildrenInPlace(actionsEl, btns);
  hdr.appendChild(actionsEl);
}

export function decorateSinglePaneHeader(
  state: WorkspaceState,
  host: WorkspaceHostAdapter,
  stage: HTMLElement,
  paneEl: HTMLElement,
  win: TmuxWindowRef,
  helpers: TmuxStageHelpers | undefined,
  mode: CollapseMode,
  isPhoneStack: boolean,
  measuredWidth?: number,
): void {
  const hdr = paneEl.querySelector<HTMLElement>(':scope > .pane-hdr');
  if (!hdr) return;
  const pid = paneEl.dataset.paneId || '';
  if (!pid) return;
  const paneObj: TmuxPane = {
    id: pid,
    kind: paneEl.dataset.paneKind || '',
    title: hdr.querySelector('.pane-title')?.textContent || '',
  };

  if (!hdr.dataset.chromeRevealBound) {
    hdr.dataset.chromeRevealBound = '1';
    hdr.addEventListener('pointerdown', () => {
      stage.querySelectorAll<HTMLElement>('.pane.is-chrome-revealed').forEach((other) => {
        if (other !== paneEl) other.classList.remove('is-chrome-revealed');
      });
      paneEl.classList.add('is-chrome-revealed');
    });
  }

  let grip = hdr.querySelector<HTMLElement>(':scope > .pane-grip');
  if (!grip) {
    grip = document.createElement('span');
    grip.className = 'pane-grip imp-reveal-chrome';
    grip.title = 'Drag to reorder';
    grip.setAttribute('role', 'button');
    grip.setAttribute('aria-label', 'Drag to reorder pane');
    grip.tabIndex = -1;
    grip.replaceChildren(mkPaneSvg('grip'));
    hdr.insertBefore(grip, hdr.firstChild);
  } else {
    grip.classList.add('imp-reveal-chrome');
    if (!grip.firstElementChild || grip.firstElementChild.tagName.toLowerCase() !== 'svg') {
      grip.replaceChildren(mkPaneSvg('grip'));
    }
  }

  const titleEl = hdr.querySelector<HTMLElement>('.pane-title');
  if (titleEl && pid && !titleEl.id) titleEl.id = `imp-pane-title-${pid}`;
  const titleText = titleEl?.textContent?.trim() || '';
  if (titleEl && titleText && titleEl.title !== titleText) {
    titleEl.title = titleText;
  }
  const bodyEl = paneEl.querySelector<HTMLElement>(':scope > .pane-body');
  if (bodyEl) {
    const paneChrome = paneEl.dataset.chrome || 'pane';
    const fallbackLabel = titleText || paneObj.kind || pid;
    if (paneChrome !== 'pane') {
      if (bodyEl.getAttribute('aria-label') !== fallbackLabel) {
        bodyEl.setAttribute('aria-label', fallbackLabel);
      }
      bodyEl.removeAttribute('aria-labelledby');
    } else if (titleEl?.id) {
      if (bodyEl.getAttribute('aria-labelledby') !== titleEl.id) {
        bodyEl.setAttribute('aria-labelledby', titleEl.id);
      }
      bodyEl.removeAttribute('aria-label');
    }
  }

  hdr.querySelector(':scope > button[title="Split horizontal"]')?.remove();
  hdr.querySelector(':scope > button[title="Split vertical"]')?.remove();
  hdr.querySelector(':scope > .pane-split-select')?.remove();
  hdr.querySelector(':scope > button[title="Toggle zoom"]')?.remove();
  hdr.querySelector(':scope > button.danger[title="Close pane"]')?.remove();
  hdr.querySelector(':scope > .pane-more-wrap')?.remove();

  const paneChromeMode = paneEl.dataset.chrome || 'pane';
  const headerHidden =
    paneChromeMode === 'none' && !document.body.classList.contains('is-construction-mode');
  if (typeof measuredWidth === 'number') {
    hdr.classList.toggle('is-narrow-pane', measuredWidth > 0 && measuredWidth < 380);
  } else if (headerHidden) {
    hdr.classList.remove('is-narrow-pane');
  }
  if (helpers) {
    syncPaneHeaderActions(host, hdr, paneEl, paneObj, win, helpers);
  }
  hdr.querySelector<HTMLElement>('.imp-pane-dec-actions')?.classList.add('imp-reveal-chrome');

  let colBtn = hdr.querySelector<HTMLButtonElement>(':scope > [data-action="pane-collapse"]');
  const cKey = collapseKey(win.id, pid);
  if (mode === 'none') {
    state.collapsedPanes.delete(cKey);
    if (colBtn) colBtn.remove();
    applyPaneCollapseUi(paneEl, null, 'none', false, mkPaneSvg);
  } else {
    if (!colBtn) {
      colBtn = document.createElement('button');
      colBtn.type = 'button';
      colBtn.className = 'pane-collapse-btn pane-icon-btn imp-reveal-chrome';
      colBtn.dataset.action = 'pane-collapse';
      const anchorActions = hdr.querySelector(':scope > .pane-hdr-actions');
      if (anchorActions) hdr.insertBefore(colBtn, anchorActions);
      else hdr.appendChild(colBtn);
    }
    colBtn.classList.add('imp-reveal-chrome');
    const isCollapsed = state.collapsedPanes.has(cKey);
    if (isCollapsed) state.collapsedPanes.set(cKey, mode);
    applyPaneCollapseUi(paneEl, colBtn, mode, isCollapsed, mkPaneSvg);
    const toggleCollapse = (ev: Event): void => {
      ev.stopPropagation();
      const willCollapse = !state.collapsedPanes.has(cKey);
      if (willCollapse) state.collapsedPanes.set(cKey, mode);
      else state.collapsedPanes.delete(cKey);
      const skipFlip = paneEl.dataset.skipCollapseFlip === '1';
      if (skipFlip) delete paneEl.dataset.skipCollapseFlip;
      const applyChange = (): void => {
        applyPaneCollapseUi(paneEl, colBtn, mode, willCollapse, mkPaneSvg);
        syncCollapsedSplitAncestors(stage);
        if (isPhoneStack) {
          const stackBody = stage.querySelector<HTMLElement>('.pane-stage-body.is-phone-stack');
          if (stackBody) {
            const slotsCount = stackBody.querySelectorAll(':scope > .phone-pane-slot').length;
            applyPhoneStackFlex(stackBody, getPhoneStackWeights(state, win.id, slotsCount));
          }
        }
      };
      const flipTargets =
        skipFlip || prefersReducedMotion()
          ? []
          : Array.from(stage.querySelectorAll<HTMLElement>('.pane, .phone-pane-slot'));
      if (flipTargets.length > 0) {
        animateFlip(flipTargets, applyChange, { durationMs: 200 });
      } else {
        applyChange();
      }
      if (colBtn && !skipFlip) {
        animateIconAction(colBtn, 'nudge');
      }
    };
    colBtn.onclick = toggleCollapse;
    hdr.onclick = (ev: MouseEvent) => {
      if (!paneEl.classList.contains('is-collapsed')) return;
      if ((ev.target as HTMLElement | null)?.closest('button, select, input, a')) return;
      toggleCollapse(ev);
    };
  }
}

const narrowPaneRafByStage = new WeakMap<HTMLElement, number>();
const narrowPaneObsByStage = new WeakMap<
  HTMLElement,
  { ro: ResizeObserver; observed: Set<HTMLElement> }
>();

export function decoratePaneHeaders(
  state: WorkspaceState,
  host: WorkspaceHostAdapter,
  _callbacks: ChromeCallbacks,
  stage: HTMLElement,
  win: TmuxWindowRef,
  helpers: TmuxStageHelpers | undefined,
  allowCollapse: boolean,
  isPhoneStack: boolean,
): void {
  const modeByPane = classifyStageCollapseModes(stage, allowCollapse, isPhoneStack);
  const paneEls = Array.from(stage.querySelectorAll<HTMLElement>('.pane[data-pane-id]'));
  const constructionMode = document.body.classList.contains('is-construction-mode');
  const deferNarrowMeasure =
    typeof ResizeObserver === 'function' || typeof requestAnimationFrame === 'function';
  const paneWidths = deferNarrowMeasure
    ? null
    : paneEls.map((paneEl) =>
        !constructionMode && (paneEl.dataset.chrome || 'pane') === 'none' ? 0 : paneEl.clientWidth,
      );
  paneEls.forEach((paneEl, idx) => {
    const pid = paneEl.dataset.paneId || '';
    const mode = modeByPane.get(pid) || 'none';
    decorateSinglePaneHeader(
      state,
      host,
      stage,
      paneEl,
      win,
      helpers,
      mode,
      isPhoneStack,
      paneWidths ? paneWidths[idx] : undefined,
    );
  });
  if (typeof ResizeObserver === 'function') {
    let entry = narrowPaneObsByStage.get(stage);
    if (!entry) {
      const observed = new Set<HTMLElement>();
      const ro = new ResizeObserver((entries) => {
        if (!stage.isConnected) return;
        const liveMode = document.body.classList.contains('is-construction-mode');
        for (const ent of entries) {
          const p = ent.target as HTMLElement;
          if (!p.isConnected) {
            ro.unobserve(p);
            observed.delete(p);
            continue;
          }
          const h = p.querySelector<HTMLElement>(':scope > .pane-hdr');
          if (!h) continue;
          const hidden = !liveMode && (p.dataset.chrome || 'pane') === 'none';
          const w = hidden ? 0 : ent.contentRect.width;
          h.classList.toggle('is-narrow-pane', w > 0 && w < 380);
        }
      });
      entry = { ro, observed };
      narrowPaneObsByStage.set(stage, entry);
    }
    const desired = new Set<HTMLElement>(
      paneEls.filter((p) => constructionMode || (p.dataset.chrome || 'pane') !== 'none'),
    );
    for (const prev of entry.observed) {
      if (!desired.has(prev)) {
        entry.ro.unobserve(prev);
        entry.observed.delete(prev);
      }
    }
    for (const p of desired) {
      if (!entry.observed.has(p)) {
        entry.ro.observe(p);
        entry.observed.add(p);
      }
    }
  } else if (typeof requestAnimationFrame === 'function') {
    const prevRaf = narrowPaneRafByStage.get(stage);
    if (prevRaf) cancelAnimationFrame(prevRaf);
    const rafId = requestAnimationFrame(() => {
      if (narrowPaneRafByStage.get(stage) === rafId) {
        narrowPaneRafByStage.delete(stage);
      }
      if (!stage.isConnected) return;
      const liveMode = document.body.classList.contains('is-construction-mode');
      const els = Array.from(stage.querySelectorAll<HTMLElement>('.pane[data-pane-id]'));
      const widths = els.map((p) =>
        !liveMode && (p.dataset.chrome || 'pane') === 'none' ? 0 : p.clientWidth,
      );
      els.forEach((p, idx) => {
        const h = p.querySelector<HTMLElement>(':scope > .pane-hdr');
        if (!h) return;
        const w = widths[idx];
        h.classList.toggle('is-narrow-pane', w > 0 && w < 380);
      });
    });
    narrowPaneRafByStage.set(stage, rafId);
  }
  syncCollapsedSplitAncestors(stage);
  if (isPhoneStack) {
    const stackBody = stage.querySelector<HTMLElement>('.pane-stage-body.is-phone-stack');
    if (stackBody) {
      const slotsCount = stackBody.querySelectorAll(':scope > .phone-pane-slot').length;
      applyPhoneStackFlex(stackBody, getPhoneStackWeights(state, win.id, slotsCount));
    }
  }
  host.feedback()?.decoratePanes?.(stage, win);
}
