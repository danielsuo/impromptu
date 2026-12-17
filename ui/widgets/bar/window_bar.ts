import {
  createButton,
  createIcon,
  createMenu,
  createPopup,
  type ImpMenu,
} from '@imp/components';
import {propose, TwoWay, type TwoWayActionDescriptor} from '@imp/doors';
import {
  animateDismiss,
  animateEnter,
  animateIconAction,
  animateScroll,
  attachSlidingIndicator,
  attachSwipePager,
  cancelMotion,
  type SlidingIndicatorHandle,
} from '@imp/motion';
import type {BarDomHelpers} from './shared';
import type {BarHostAdapter, ExtendedFloatingNavApi} from './types';

/** Controller returned by `createWindowBarController`. */
export interface WindowBarController {
  activateWindowTarget: (id: string, storeId?: string) => Promise<boolean>;
  openAnchoredBarMenu: (anchor: HTMLElement, ariaLabel: string, items: MenuItemConfig[]) => void;
  savedWindowsList: () => StoreWindowDesc[];
  triggerNewWindow: (ctx: TmuxWidgetContext) => void;
  openSaveWindowDialog: (ctx: TmuxWidgetContext) => void;
  selectWindowOptimistic: (wId: string, ctx: TmuxWidgetContext) => void;
  optimisticSelectWindow: (target: string) => () => void;
  distinctOverflowViews: (
    saved: StoreWindowDesc[],
    sessionWindows: Array<{ id?: string; name?: string }> | undefined,
  ) => StoreWindowDesc[];
  getLatestWindowTabsCtx: () => TmuxWidgetContext | null;
  selectWindowDoor: TwoWayActionDescriptor<{ windowId: string; ctx: TmuxWidgetContext }, void>;
}

/** Registers `nav-trail`, `window-tabs`, `layout-picker`, and `store-picker` widgets. */
export function createWindowBarController(
  host: BarHostAdapter,
  helpers: BarDomHelpers,
  deps: {
    getNavApi: () => ExtendedFloatingNavApi | null;
    refreshWindowBarHosts: () => void;
  },
): WindowBarController {
  let activeBarMenu: ImpMenu | null = null;
  let saveWinOpen = false;
  let optimisticWindowId: string | null = null;
  let optimisticWindowUntil = 0;
  let activatingViewId: string | null = null;
  let lastWindowsFetchAt = 0;
  let windowsBooted = false;
  let latestWindowTabsCtx: TmuxWidgetContext | null = null;
  interface WinTabOverflowMemo {
    tabsSig: string;
    paneVis: 'p0' | 'p1';
    fitPaneVis: 'p0' | 'p1';
    activeId: string;
    fitsAll: boolean;
    slackPx: number;
    viewportWidth: number;
    availCw: number;
    availCwByPaneVis?: { p0?: number; p1?: number };
    gapPx: number;
    tabWidths: Map<string, number>;
    tabWidthsByKey?: Map<string, number>;
    hiddenIds: string[];
  }
  const winTabIndicators = new WeakMap<HTMLElement, SlidingIndicatorHandle>();
  const winTabOverflowMemos = new WeakMap<HTMLElement, WinTabOverflowMemo>();
  const winTabLayoutSyncRaf = new WeakMap<HTMLElement, { rafId: number; instant: boolean }>();

  function scheduleWinTabsLayoutSync(winTabs: HTMLElement, instant: boolean): void {
    if (typeof requestAnimationFrame !== 'function') {
      const overflowChanged = syncDesktopTabOverflow(winTabs);
      syncActiveTabScroll(winTabs);
      syncWindowTabIndicator(winTabs, instant || overflowChanged);
      return;
    }
    const prev = winTabLayoutSyncRaf.get(winTabs);
    if (prev) {
      prev.instant = prev.instant && instant;
      return;
    }
    const rec = { rafId: 0, instant };
    rec.rafId = requestAnimationFrame(() => {
      winTabLayoutSyncRaf.delete(winTabs);
      if (!winTabs.isConnected) return;
      const overflowChanged = syncDesktopTabOverflow(winTabs);
      syncActiveTabScroll(winTabs);
      getOrAttachWinTabIndicator(winTabs).sync(rec.instant || overflowChanged);
    });
    winTabLayoutSyncRaf.set(winTabs, rec);
  }

  const selectWindowDoor = TwoWay<{ windowId: string; ctx: TmuxWidgetContext }, void>({
    id: 'bar.select_window',
    label: 'Select Workspace Window',
    run: ({ windowId, ctx }) => {
      selectWindowOptimistic(windowId, ctx);
    },
  });

  const barPaneCmdDoor = TwoWay<{ ctx: TmuxWidgetContext; payload: TmuxCmdPayload }, Promise<void>>({
    id: 'bar.pane_cmd',
    label: 'Run Active Pane Command',
    run: async ({ ctx, payload }) => {
      await ctx.runCmd(payload);
    },
  });

  function parseBarChromeMode(raw: unknown): TmuxChromeMode | null {
    if (typeof raw !== 'string') return null;
    const v = raw.trim();
    return v === 'pane' || v === 'window' || v === 'none' ? v : null;
  }

  function resolveBarPaneChrome(pane: TmuxPane, win: TmuxWindowRef): TmuxChromeMode {
    return parseBarChromeMode(pane.spec?.chrome) ?? parseBarChromeMode(win.params?.chrome) ?? 'pane';
  }

  function resolveActiveWindowChrome(win?: TmuxWindowRef | null): TmuxChromeMode {
    if (!win) return 'pane';
    const panes = host.extractPanes(win.root);
    if (panes.length > 0) {
      const first = resolveBarPaneChrome(panes[0], win);
      if (panes.every((p) => resolveBarPaneChrome(p, win) === first)) return first;
      return (
        parseBarChromeMode(win.params?.chrome) ??
        (panes.some((p) => resolveBarPaneChrome(p, win) === 'pane') ? 'pane' : 'window')
      );
    }
    return parseBarChromeMode(win.params?.chrome) ?? 'pane';
  }

  function resolveActivePaneChrome(win?: TmuxWindowRef | null): TmuxChromeMode {
    if (!win) return 'pane';
    const panes = host.extractPanes(win.root);
    const active = panes.find((p) => p.id === win.active_pane) || panes[0];
    return active ? resolveBarPaneChrome(active, win) : resolveActiveWindowChrome(win);
  }

  function buildActivePaneMenuItems(curCtx: TmuxWidgetContext): MenuItemConfig[] {
    const win = curCtx?.win;
    if (!win) return [];
    const panes = host.extractPanes(win.root);
    const domActivePid = document.querySelector<HTMLElement>('#stage .pane.active[data-pane-id]')?.dataset.paneId;
    const activePane =
      (domActivePid ? panes.find((p) => p.id === domActivePid) : undefined) ||
      panes.find((p) => p.id === win.active_pane) ||
      panes[0];
    if (!activePane) return [];
    const pid = activePane.id;
    const paneEl = document.querySelector<HTMLElement>(
      `#stage .pane[data-pane-id="${CSS.escape(pid)}"]`,
    );
    const isZoomed = win.zoomed_pane === pid;
    const items: MenuItemConfig[] = [
      {
        id: 'bar-pane-split-h',
        label: 'Split right',
        icon: 'split-h',
        attrs: { 'data-action': 'bar-pane-split-h', 'data-pane-id': pid },
        onSelect: () => {
          void propose(barPaneCmdDoor, {
            ctx: curCtx,
            payload: { cmd: 'split-window', target: pid, dir: 'horizontal' },
          });
        },
      },
      {
        id: 'bar-pane-split-v',
        label: 'Split down',
        icon: 'split-v',
        attrs: { 'data-action': 'bar-pane-split-v', 'data-pane-id': pid },
        onSelect: () => {
          void propose(barPaneCmdDoor, {
            ctx: curCtx,
            payload: { cmd: 'split-window', target: pid, dir: 'vertical' },
          });
        },
      },
    ];
    if (panes.length >= 2) {
      items.push({
        id: 'bar-pane-zoom-toggle',
        label: isZoomed ? 'Restore pane' : 'Maximize pane',
        icon: isZoomed ? 'unzoom' : 'zoom',
        attrs: { 'data-action': 'bar-pane-zoom-toggle', 'data-pane-id': pid },
        onSelect: () => {
          void propose(barPaneCmdDoor, {
            ctx: curCtx,
            payload: { cmd: 'resize-pane', target: pid, zoom: true },
          });
        },
      });
    }
    const collapseBtn = paneEl?.querySelector<HTMLButtonElement>(
      ':scope > .pane-hdr > [data-action="pane-collapse"]',
    );
    if (collapseBtn && !isZoomed) {
      const collapsed = paneEl?.classList.contains('is-collapsed') ?? false;
      items.push({
        id: 'bar-pane-collapse',
        label: collapsed ? 'Expand pane' : 'Collapse pane',
        attrs: { 'data-action': 'bar-pane-collapse', 'data-pane-id': pid },
        onSelect: () => collapseBtn.click(),
      });
    }
    items.push(
      {
        id: 'bar-pane-popout',
        label: 'Pop out pane',
        icon: 'popout',
        attrs: { 'data-action': 'bar-pane-popout', 'data-pane-id': pid },
        onSelect: () => {
          if (typeof window === 'undefined') return;
          window.dispatchEvent(
            new CustomEvent('imp:pane-popout', {
              detail: { paneId: pid, mode: 'popout' },
            }),
          );
        },
      },
      {
        id: 'bar-pane-drawer',
        label: 'Open pane in drawer',
        icon: 'drawer',
        attrs: { 'data-action': 'bar-pane-drawer', 'data-pane-id': pid },
        onSelect: () => {
          if (typeof window === 'undefined') return;
          window.dispatchEvent(
            new CustomEvent('imp:pane-popout', {
              detail: { paneId: pid, mode: 'drawer' },
            }),
          );
        },
      },
    );
    if (typeof host.openFeedback === 'function') {
      items.push({
        id: 'bar-pane-feedback',
        label: 'Send feedback on pane',
        icon: 'bug',
        attrs: { 'data-action': 'bar-pane-feedback', 'data-pane-id': pid },
        onSelect: () => {
          const targetEl =
            (paneEl && paneEl.isConnected ? paneEl : null) ||
            document.querySelector<HTMLElement>(
              `#stage .pane[data-pane-id="${CSS.escape(pid)}"]`,
            );
          host.openFeedback?.({
            targetEl,
            pane: {
              pane_id: pid,
              widget: activePane.kind || '',
              title: activePane.title || activePane.kind || pid,
              window: win.name || win.id || '',
              window_id: win.id || '',
            },
          });
        },
      });
    }
    if (panes.length >= 2) {
      items.push({
        id: 'bar-pane-close',
        label: 'Close pane',
        icon: 'close',
        danger: true,
        attrs: { 'data-action': 'bar-pane-close', 'data-pane-id': pid },
        onSelect: () => {
          void propose(barPaneCmdDoor, {
            ctx: curCtx,
            payload: { cmd: 'kill-pane', target: pid },
          });
        },
      });
      for (const p of panes) {
        if (p.id === pid) continue;
        const pLabel = p.title || p.kind || p.id;
        items.push({
          id: `bar-pane-focus-${p.id}`,
          label: `Focus: ${pLabel}`,
          attrs: { 'data-action': 'bar-pane-focus', 'data-pane-id': p.id },
          onSelect: () => {
            void propose(barPaneCmdDoor, {
              ctx: curCtx,
              payload: { cmd: 'select-pane', target: p.id },
            });
          },
        });
      }
    }
    return items;
  }

  async function activateWindowTarget(id: string, storeId?: string): Promise<boolean> {
    const stageEl = document.getElementById('stage');
    stageEl?.classList.add('is-stage-activating');
    const preWin = latestWindowTabsCtx?.win;
    const navBefore = (host.getNavApi?.() || deps.getNavApi()) as
      | { cancelJump?: () => void }
      | null;
    navBefore?.cancelJump?.();
    const snap = host.getTmuxState?.();
    const stBefore = snap?.state as { active_session?: string; sessions?: TmuxSessionRef[] } | undefined;
    const sessBefore = stBefore?.sessions?.find((s) => s.id === stBefore.active_session) || stBefore?.sessions?.[0];
    const winsBefore = sessBefore?.windows || [];
    let optTarget: string | null = null;
    const sameStore = !storeId || storeId === stBefore?.active_session;
    if (id === 'preset:settings' && sameStore) {
      const existingSettings = winsBefore.find(
        (w) =>
          (typeof w.name === 'string' && w.name.trim().toLowerCase() === 'settings') ||
          host.extractPanes(w.root).some((p) => p.kind === 'settings'),
      );
      optTarget = existingSettings ? existingSettings.id : '__opt_settings__';
    } else if (sameStore) {
      const presetSlug = id.startsWith('preset:') ? id.slice('preset:'.length).trim().toLowerCase() : '';
      const resolved = resolveWindowId(id);
      if (resolved !== id) {
        optTarget = resolved;
      } else if (presetSlug) {
        const hit = winsBefore.find((w) => (w.name || '').trim().toLowerCase() === presetSlug);
        if (hit) optTarget = hit.id;
      }
    }
    const rollback = optTarget ? optimisticSelectWindow(optTarget) : null;
    try {
      const r = await host.api<{ state?: unknown; events?: unknown; error?: string }>(
        '/api/windows/activate',
        { body: { id, store_id: storeId || undefined }, skipStateRefresh: true },
      );
      if (!r.ok) {
        rollback?.();
        host.toast(r.data?.error || 'Window activation failed', 'err');
        return false;
      }
      const resolvedTarget = resolveWindowId(id);
      const keepNewerOptimistic =
        Boolean(optimisticWindowId) &&
        Date.now() < optimisticWindowUntil &&
        optimisticWindowId !== id &&
        optimisticWindowId !== resolvedTarget &&
        optimisticWindowId !== optTarget &&
        !(id === 'preset:settings' && optimisticWindowId === '__opt_settings__');
      if (!keepNewerOptimistic) {
        host.clearExplicitWinGuard?.();
        optimisticWindowId = null;
        optimisticWindowUntil = 0;
      }
      host.applySnapshot?.(r.data, true);
      const st = r.data?.state as
        | { active_session?: string; sessions?: TmuxSessionRef[] }
        | undefined;
      const sess = st?.sessions?.find((s) => s.id === st.active_session) || st?.sessions?.[0];
      const activeWin =
        sess?.windows?.find((w) => w.id === sess?.active_window) || sess?.windows?.[0];
      const nav = host.getNavApi?.() || deps.getNavApi();
      if (activeWin && nav?.push) {
        if (nav.trail().length === 0 && preWin && preWin.id !== activeWin.id) {
          nav.push({
            label: preWin.name || preWin.id,
            windowId: preWin.id,
          });
        }
        nav.push({
          label: activeWin.name || activeWin.id,
          windowId: activeWin.id,
        });
        deps.refreshWindowBarHosts();
      }
      if (stageEl) animateEnter(stageEl, 'fade', { durationMs: 140 });
      return true;
    } catch (err) {
      rollback?.();
      throw err;
    } finally {
      stageEl?.classList.remove('is-stage-activating');
    }
  }

  function openAnchoredBarMenu(
    anchor: HTMLElement,
    ariaLabel: string,
    items: MenuItemConfig[],
  ): void {
    if (activeBarMenu && activeBarMenu.isConnected) {
      const prev = activeBarMenu;
      const wasSameAnchor = prev.config?.anchor === anchor && prev.isOpen();
      activeBarMenu = null;
      prev.close(false);
      prev.remove();
      if (wasSameAnchor) return;
    }
    let closed = false;
    const menu = createMenu({
      ariaLabel,
      className: 'w-bar-menu',
      positionMode: 'fixed',
      anchor,
      items,
      onClose: () => {
        if (closed) return;
        closed = true;
        if (activeBarMenu === menu) activeBarMenu = null;
        menu.remove();
      },
    });
    activeBarMenu = menu;
    document.body.appendChild(menu);
    menu.open(anchor);
  }

  function savedWindowsList(): StoreWindowDesc[] {
    const st = host.getState();
    const cache = host.getWindowsCache?.();
    return (Array.isArray(cache) && cache.length ? cache : st.windows) || [];
  }

  function triggerNewWindow(ctx: TmuxWidgetContext): void {
    void ctx.runCmd({
      cmd: 'new-window',
      session: ctx.sess?.id || null,
      name: null,
      pane_kind: null,
      pane_title: null,
      pane_spec: null,
    });
  }

  function collectWindowPanes(node: Record<string, unknown> | undefined): StoreWindowPaneDesc[] {
    return host
      .extractPanes(node)
      .map((p) => ({ kind: p.kind, title: p.title || p.kind, spec: p.spec || undefined }));
  }

  function openSaveWindowDialog(ctx: TmuxWidgetContext): void {
    if (window.innerWidth > 768) {
      saveWinOpen = !saveWinOpen;
      deps.refreshWindowBarHosts();
      return;
    }
    const form = host.el('form', {
      class: 'w-stack',
      'data-save-window-form': '1',
    });
    const titleIn = host.el('input', {
      type: 'text',
      value: ctx.win?.name || ctx.win?.id || 'Workspace',
      placeholder: 'Saved window title...',
      'aria-label': 'Saved window title',
      'data-save-window-title': '1',
      style: 'width:100%;box-sizing:border-box;min-height:36px;',
    });
    const btns = host.el('div', { style: 'display:flex;justify-content:flex-end;gap:8px;' });
    const cancelBtn = helpers.mkBtn('Cancel', { class: 'imp-btn' }, () => popup.close());
    const submitBtn = host.el(
      'button',
      { type: 'submit', class: 'imp-btn', 'data-action': 'confirm-save-window' },
      'Save',
    );
    btns.append(cancelBtn, submitBtn);
    form.append(titleIn, btns);
    const popup = createPopup({
      title: 'Save Current Layout',
      width: 'min(360px, 92vw)',
      content: form,
      open: true,
      onClose: () => popup.remove(),
    });
    form.onsubmit = async (ev: SubmitEvent) => {
      ev.preventDefault();
      const title = titleIn.value.trim();
      if (!title) return;
      const panes = collectWindowPanes(ctx.win?.root);
      if (!panes.length) {
        host.toast('Active window has no panes to save', 'warn');
        return;
      }
      const winChrome = resolveActiveWindowChrome(ctx.win);
      const res = await host.api<{ error?: string }>('/api/windows', {
        body: {
          title,
          panes,
          layout: ctx.win?.layout || undefined,
          chrome: winChrome !== 'pane' ? winChrome : undefined,
        },
      });
      if (!res.ok) {
        host.toast(res.data?.error || 'Save window failed', 'err');
        return;
      }
      await host.refreshWindows?.();
      host.toast(`Saved window: ${title}`, 'ok');
      popup.close();
    };
    document.body.appendChild(popup);
    titleIn.focus();
  }

  function normWinKey(raw: string | undefined): string {
    return (raw || '')
      .trim()
      .toLowerCase()
      .replace(/[^a-z0-9]+/g, '-')
      .replace(/^-|-$/g, '');
  }

  function distinctOverflowViews(
    saved: StoreWindowDesc[],
    sessionWindows: Array<{ id?: string; name?: string }> | undefined,
  ): StoreWindowDesc[] {
    const openList = sessionWindows || [];
    const openKeys = new Set<string>();
    for (const w of openList) {
      const nk = normWinKey(w.name);
      const ik = normWinKey(w.id);
      if (nk) openKeys.add(nk);
      if (ik) openKeys.add(ik);
    }
    return saved.filter((sw) => {
      if (sw.id === 'preset:settings' || sw.id === 'settings') return false;
      if (sw.id === 'preset:default' && openList.length > 1) return false;
      const titleKey = normWinKey(sw.title || sw.name || sw.id);
      if (titleKey && openKeys.has(titleKey)) return false;
      const idKey = normWinKey(sw.id.replace(/^preset:/, ''));
      if (idKey && openKeys.has(idKey)) return false;
      return true;
    });
  }

  function hasActiveBackStep(): boolean {
    const trail = (host.getNavApi?.() || deps.getNavApi())?.trail() || [];
    const back = host.getBackHandlerStatus?.();
    return trail.length > 1 || Boolean(back?.hasHandlers);
  }

  function backButtonTooltip(): string {
    const trail = (host.getNavApi?.() || deps.getNavApi())?.trail() || [];
    if (trail.length > 1) {
      const prev = trail[trail.length - 2];
      return prev?.label ? `Back to ${prev.label}` : 'Step back in navigation history';
    }
    const back = host.getBackHandlerStatus?.();
    return back?.hasHandlers ? 'Close active overlay' : 'No previous step (at root)';
  }

  function navHistoryMeta(): { entries: NavTrailEntry[]; cursor: number; label: string; tip: string } {
    const nav = host.getNavApi?.() || deps.getNavApi();
    const entries = nav?.allEntries?.() || nav?.trail?.() || [];
    const rawCursor = nav?.cursor ? nav.cursor() : entries.length - 1;
    const cursor = entries.length > 0 ? Math.max(0, Math.min(entries.length - 1, rawCursor)) : -1;
    const cur = cursor >= 0 ? entries[cursor] : undefined;
    const label = entries.length > 1 ? `${cursor + 1}/${entries.length}` : '';
    const tip = cur?.label
      ? `Navigation history (${cursor + 1}/${entries.length}): ${cur.label}`
      : 'Navigation history';
    return { entries, cursor, label, tip };
  }

  function openNavHistoryMenu(anchor: HTMLElement): void {
    const nav = host.getNavApi?.() || deps.getNavApi();
    const { entries, cursor } = navHistoryMeta();
    if (!nav || entries.length <= 1) return;
    const items: MenuItemConfig[] = [];
    if (nav.canForward?.() && cursor + 1 < entries.length) {
      const nxt = entries[cursor + 1];
      items.push({
        label: `Forward → ${nxt?.label || 'Next'}`,
        onSelect: () => {
          void nav.forward?.();
        },
      });
    }
    for (let idx = entries.length - 1; idx >= 0; idx -= 1) {
      const e = entries[idx];
      const isCur = idx === cursor;
      const prefix = isCur ? '● ' : `${idx + 1}. `;
      items.push({
        label: `${prefix}${e.label || e.windowId}`,
        onSelect: () => {
          if (!isCur) void nav.jump(idx);
        },
      });
    }
    openAnchoredBarMenu(anchor, 'Navigation history', items);
  }

  function syncNavBackButtons(): void {
    const disabled = !hasActiveBackStep();
    const tip = backButtonTooltip();
    document.querySelectorAll<HTMLButtonElement>('button[data-action="nav-back"]').forEach((btn) => {
      btn.disabled = disabled;
      btn.title = tip;
      btn.setAttribute('aria-label', tip);
      if (disabled) btn.setAttribute('aria-disabled', 'true');
      else btn.removeAttribute('aria-disabled');
    });
    const hist = navHistoryMeta();
    document.querySelectorAll<HTMLButtonElement>('button[data-action="nav-trail-history"]').forEach((btn) => {
      const show = hist.entries.length > 1;
      btn.hidden = !show;
      btn.textContent = hist.label;
      btn.title = hist.tip;
      btn.setAttribute('aria-label', hist.tip);
    });
  }

  if (typeof window !== 'undefined') {
    window.addEventListener('imp:nav-change', syncNavBackButtons);
  }

  helpers.registerBarWidget('nav-trail', 'Navigation Trail', { splitMenu: false }, (body: HTMLElement) => {
    body.innerHTML = '';
    const canBack = hasActiveBackStep();
    const tip = backButtonTooltip();
    const hist = navHistoryMeta();
    const wrap = host.el('div', { class: 'w-nav-trail-group' });
    const backBtn = helpers.mkBtn(
      '',
      {
        class: 'w-nav-back',
        'data-action': 'nav-back',
        'aria-label': tip,
        title: tip,
        disabled: canBack ? null : 'disabled',
        'aria-disabled': canBack ? null : 'true',
      },
      () => {
        animateIconAction(backBtn, 'nudge', { direction: 'left' });
        const nav = host.getNavApi?.() || deps.getNavApi();
        if (nav?.back) {
          void nav.back();
        } else {
          void host.getBackHandlerStatus?.()?.runTop();
        }
      },
    );
    backBtn.append(createIcon('back', 14), host.el('span', { class: 'w-nav-back-txt' }, ' Back'));
    const histBtn = helpers.mkBtn(
      hist.label,
      {
        class: 'w-nav-trail-history',
        'data-action': 'nav-trail-history',
        'aria-label': hist.tip,
        'aria-haspopup': 'menu',
        title: hist.tip,
      },
      () => {
        openNavHistoryMenu(histBtn);
      },
    );
    histBtn.hidden = hist.entries.length <= 1;
    wrap.append(backBtn, histBtn);
    body.appendChild(wrap);
  });

  function getOrAttachWinTabIndicator(winTabs: HTMLElement): SlidingIndicatorHandle {
    const existing = winTabIndicators.get(winTabs);
    if (existing) return existing;
    const handle = attachSlidingIndicator({
      container: winTabs,
      activeSelector: '.w-win-tab.active',
      mode: 'underline',
      indicatorClass: 'w-win-tab-indicator',
    });
    winTabIndicators.set(winTabs, handle);
    return handle;
  }

  function syncTabScrollEdges(winTabs: HTMLElement): void {
    const maxScroll = Math.max(0, winTabs.scrollWidth - winTabs.clientWidth);
    winTabs.dataset.scrollLeft = winTabs.scrollLeft > 2 ? '1' : '0';
    winTabs.dataset.scrollRight = winTabs.scrollLeft < maxScroll - 2 ? '1' : '0';
  }

  function syncActiveTabScroll(winTabs: HTMLElement): void {
    const memo = winTabOverflowMemos.get(winTabs);
    if (memo && memo.viewportWidth > 768 && (memo.fitsAll || memo.hiddenIds.length > 0)) {
      if (winTabs.dataset.scrollLeft !== '0') winTabs.dataset.scrollLeft = '0';
      if (winTabs.dataset.scrollRight !== '0') winTabs.dataset.scrollRight = '0';
      return;
    }
    const act = winTabs.querySelector<HTMLElement>('.w-win-tab.active');
    if (!act || !winTabs.isConnected) {
      syncTabScrollEdges(winTabs);
      return;
    }
    const sw = winTabs.scrollWidth;
    const cw = winTabs.clientWidth;
    const maxScroll = Math.max(0, sw - cw);
    const centered = Math.round(act.offsetLeft - (cw - act.offsetWidth) / 2);
    const targetLeft = Math.max(0, Math.min(maxScroll, centered));
    const curLeft = winTabs.scrollLeft;
    if (Math.abs(curLeft - targetLeft) > 2) {
      void animateScroll(winTabs, {
        left: targetLeft,
        durationMs: 180,
        onFinish: () => syncTabScrollEdges(winTabs),
      });
    } else {
      if (curLeft !== targetLeft) winTabs.scrollLeft = targetLeft;
      winTabs.dataset.scrollLeft = targetLeft > 2 ? '1' : '0';
      winTabs.dataset.scrollRight = targetLeft < maxScroll - 2 ? '1' : '0';
    }
  }

  function setWinMoreButtonCount(moreBtn: HTMLButtonElement, count: number): void {
    const lbl = moreBtn.querySelector<HTMLElement>('.w-win-more-label');
    if (lbl) lbl.textContent = `+${count}`;
    moreBtn.setAttribute('aria-label', `${count} more window${count === 1 ? '' : 's'}`);
    moreBtn.title = `${count} more window${count === 1 ? '' : 's'}`;
  }

  function syncDesktopTabOverflow(
    winTabs: HTMLElement,
    force = false,
    optimistic = false,
  ): boolean {
    const row = winTabs.parentElement;
    const actionsEl = row?.querySelector<HTMLElement>(':scope > .w-win-actions');
    const moreBtn = actionsEl?.querySelector<HTMLButtonElement>(
      ':scope > button[data-action="window-overflow-menu"]',
    );
    const paneBtn = actionsEl?.querySelector<HTMLButtonElement>(
      ':scope > button[data-action="window-pane-actions"]',
    );
    const tabs = Array.from(
      winTabs.querySelectorAll<HTMLButtonElement>(':scope > .w-win-tab[data-window-id]'),
    );
    const beforeHidden = tabs.map((t) => t.hidden);
    const run = (): void => {
      const vw = window.innerWidth;
    if (vw <= 768) {
      let anyHidden = false;
      for (const tab of tabs) {
        if (tab.hidden) {
          tab.hidden = false;
          anyHidden = true;
        }
      }
      if (moreBtn) {
        if (!moreBtn.hidden) moreBtn.hidden = true;
        delete moreBtn.dataset.overflowIds;
      }
      if (!anyHidden) {
        const prevMob = winTabOverflowMemos.get(winTabs);
        if (prevMob && prevMob.viewportWidth === vw && !prevMob.fitsAll && prevMob.hiddenIds.length === 0) {
          return;
        }
      }
      winTabOverflowMemos.set(winTabs, {
        tabsSig: '',
        paneVis: paneBtn && !paneBtn.hidden ? 'p1' : 'p0',
        fitPaneVis: 'p0',
        activeId: '',
        fitsAll: false,
        slackPx: 0,
        viewportWidth: vw,
        availCw: 0,
        gapPx: 0,
        tabWidths: new Map(),
        hiddenIds: [],
      });
      return;
    }
    let activeId = '';
    const paneVis: 'p0' | 'p1' = paneBtn && !paneBtn.hidden ? 'p1' : 'p0';
    const sigParts: string[] = [];
    for (const tab of tabs) {
      const wid = tab.dataset.windowId || '';
      if (tab.classList.contains('active')) activeId = wid;
      sigParts.push(`${wid}:${tab.textContent || ''}`);
    }
    const tabsSig = sigParts.join('\x1f');
    const prev = !force ? winTabOverflowMemos.get(winTabs) : undefined;
    const canTrustMemoWithoutRead = Boolean(
      optimistic &&
        prev &&
        prev.viewportWidth === vw &&
        prev.availCw > 0 &&
        prev.tabsSig === tabsSig &&
        prev.paneVis === paneVis &&
        winTabs.isConnected &&
        moreBtn,
    );
    const liveCw = canTrustMemoWithoutRead ? prev!.availCw : winTabs.clientWidth;
    const liveSw = canTrustMemoWithoutRead ? prev!.availCw : winTabs.scrollWidth;
    const cwFitsPrevAll = Boolean(
      prev &&
        prev.fitsAll &&
        moreBtn?.hidden &&
        liveCw > 0 &&
        liveSw <= liveCw &&
        (liveCw >= prev.availCw || prev.availCw - liveCw <= Math.max(0, prev.slackPx - 8)),
    );
    if (
      prev &&
      prev.viewportWidth === vw &&
      prev.availCw > 0 &&
      (liveCw === prev.availCw || cwFitsPrevAll) &&
      liveSw <= liveCw &&
      winTabs.isConnected &&
      moreBtn
    ) {
      const paneW = 36;
      const fitStillValid =
        prev.fitsAll &&
        moreBtn.hidden &&
        prev.slackPx >= 8 &&
        (cwFitsPrevAll
          ? liveCw >= prev.availCw - Math.max(0, prev.slackPx - 8)
          : prev.fitPaneVis === paneVis ||
            (prev.fitPaneVis === 'p1' && paneVis === 'p0') ||
            (prev.fitPaneVis === 'p0' && paneVis === 'p1' && prev.slackPx >= paneW));
      if (prev.tabsSig === tabsSig) {
        if (fitStillValid || (prev.paneVis === paneVis && prev.activeId === activeId)) {
          prev.slackPx = Math.max(0, prev.slackPx - (prev.availCw - liveCw));
          prev.availCw = liveCw;
          prev.fitPaneVis = paneVis;
          prev.paneVis = paneVis;
          prev.activeId = activeId;
          return;
        }
      } else if (fitStillValid && sigParts.length > 0 && prev.tabsSig) {
        const prevSet = new Set(prev.tabsSig.split('\x1f'));
        if (sigParts.every((p) => prevSet.has(p))) {
          prev.slackPx = Math.max(0, prev.slackPx - (prev.availCw - liveCw));
          prev.availCw = liveCw;
          prev.fitPaneVis = paneVis;
          prev.tabsSig = tabsSig;
          prev.paneVis = paneVis;
          prev.activeId = activeId;
          return;
        }
      }
      if (
        !prev.fitsAll &&
        prev.availCw > 0 &&
        (prev.tabWidthsByKey ? prev.tabWidthsByKey.size > 0 : prev.tabWidths.size === tabs.length)
      ) {
        if (
          prev.tabsSig === tabsSig &&
          prev.paneVis === paneVis &&
          !prev.hiddenIds.includes(activeId) &&
          prev.hiddenIds.length > 0
        ) {
          prev.activeId = activeId;
          return;
        }
        const availMap = prev.availCwByPaneVis || { [prev.paneVis]: prev.availCw };
        const curAvailCw =
          prev.paneVis === paneVis
            ? prev.availCw
            : (availMap[paneVis] ?? (availMap[paneVis] = winTabs.clientWidth));
        if (curAvailCw > 0) {
          const nextHidden = new Set<string>();
          let totalW = 0;
          let visibleCount = tabs.length;
          let allCached = true;
          const nextTabWidths = new Map<string, number>();
          for (let i = 0; i < tabs.length; i++) {
            const wid = tabs[i].dataset.windowId || '';
            const tKey = sigParts[i] || '';
            const w =
              prev.tabWidthsByKey?.get(tKey) ??
              (prev.tabsSig === tabsSig ? prev.tabWidths.get(wid) : undefined);
            if (w === undefined) {
              allCached = false;
              break;
            }
            if (wid) nextTabWidths.set(wid, w);
            totalW += w + (i > 0 ? prev.gapPx : 0);
          }
          if (allCached) {
            const hiddenIds: string[] = [];
            for (let i = tabs.length - 1; i >= 0; i--) {
              if (totalW <= curAvailCw) break;
              const tab = tabs[i];
              if (tab.classList.contains('active')) continue;
              const wid = tab.dataset.windowId || '';
              const w = nextTabWidths.get(wid) ?? 0;
              nextHidden.add(wid);
              totalW -= w + (visibleCount > 1 ? prev.gapPx : 0);
              visibleCount--;
              if (wid) hiddenIds.unshift(wid);
            }
            if (hiddenIds.length > 0) {
              for (const tab of tabs) {
                const wid = tab.dataset.windowId || '';
                const shouldHide = nextHidden.has(wid);
                if (tab.hidden !== shouldHide) tab.hidden = shouldHide;
              }
              if (moreBtn.hidden) moreBtn.hidden = false;
              const nextIdsStr = hiddenIds.join(',');
              if (moreBtn.dataset.overflowIds !== nextIdsStr) {
                moreBtn.dataset.overflowIds = nextIdsStr;
                setWinMoreButtonCount(moreBtn, hiddenIds.length);
              }
              if (canTrustMemoWithoutRead) {
                prev.tabsSig = tabsSig;
                prev.paneVis = paneVis;
                prev.tabWidths = nextTabWidths;
                prev.activeId = activeId;
                prev.hiddenIds = hiddenIds;
                scheduleWinTabsLayoutSync(winTabs, true);
                return;
              }
              if (winTabs.scrollWidth <= winTabs.clientWidth) {
                prev.tabsSig = tabsSig;
                prev.paneVis = paneVis;
                prev.availCw = winTabs.clientWidth;
                availMap[paneVis] = prev.availCw;
                prev.availCwByPaneVis = availMap;
                prev.tabWidths = nextTabWidths;
                prev.activeId = activeId;
                prev.hiddenIds = hiddenIds;
                return;
              }
            }
          }
        }
      }
    }

    const ind = winTabs.querySelector<HTMLElement>(':scope > .imp-sliding-indicator');
    const prevIndHidden = ind ? ind.hidden : false;
    if (ind) ind.hidden = true;
    try {
      for (const tab of tabs) {
        if (tab.hidden) tab.hidden = false;
      }
      winTabs.scrollLeft = 0;
      if (!moreBtn) {
        winTabOverflowMemos.delete(winTabs);
        return;
      }
      if (!moreBtn.hidden) moreBtn.hidden = true;
      delete moreBtn.dataset.overflowIds;

      if (vw <= 768 || tabs.length <= 1 || !winTabs.isConnected) {
        winTabOverflowMemos.set(winTabs, {
          tabsSig,
          paneVis,
          fitPaneVis: paneVis,
          activeId,
          fitsAll: false,
          slackPx: 0,
          viewportWidth: vw,
          availCw: 0,
          gapPx: 0,
          tabWidths: new Map(),
          hiddenIds: [],
        });
        return;
      }
      const initialSw = winTabs.scrollWidth;
      const initialCw = winTabs.clientWidth;
      if (initialCw > 0 && initialSw <= initialCw) {
        winTabOverflowMemos.set(winTabs, {
          tabsSig,
          paneVis,
          fitPaneVis: paneVis,
          activeId,
          fitsAll: true,
          slackPx: initialCw - initialSw,
          viewportWidth: vw,
          availCw: initialCw,
          gapPx: 0,
          tabWidths: new Map(),
          hiddenIds: [],
        });
        return;
      }
      if (initialCw <= 0) {
        winTabOverflowMemos.delete(winTabs);
        return;
      }

      setWinMoreButtonCount(moreBtn, tabs.length - 1);
      moreBtn.hidden = false;

      // Measure available width, gap, and per-tab widths in one layout pass to hide trailing
      // non-active overflow tabs without O(N) write-then-read `scrollWidth` thrashing.
      const availCw = winTabs.clientWidth;
      let totalW = winTabs.scrollWidth;
      if (totalW > availCw) {
        const gapPx =
          tabs.length >= 2
            ? Math.max(0, tabs[1].offsetLeft - (tabs[0].offsetLeft + tabs[0].offsetWidth))
            : 0;
        const widths = tabs.map((t) => t.offsetWidth);
        const tabWidths = new Map<string, number>();
        const tabWidthsByKey = new Map<string, number>(prev?.tabWidthsByKey);
        tabs.forEach((t, idx) => {
          const wid = t.dataset.windowId;
          if (wid) tabWidths.set(wid, widths[idx]);
          if (sigParts[idx]) tabWidthsByKey.set(sigParts[idx], widths[idx]);
        });
        const hiddenIds: string[] = [];
        let visibleCount = tabs.length;
        for (let i = tabs.length - 1; i >= 0; i--) {
          if (totalW <= availCw) break;
          const tab = tabs[i];
          if (tab.classList.contains('active')) continue;
          tab.hidden = true;
          totalW -= widths[i] + (visibleCount > 1 ? gapPx : 0);
          visibleCount--;
          const wid = tab.dataset.windowId;
          if (wid) hiddenIds.unshift(wid);
        }
        // Verify final fit once in case subpixel rounding or flex wrapping left a spill.
        if (winTabs.scrollWidth > winTabs.clientWidth) {
          for (let i = tabs.length - 1; i >= 0; i--) {
            const tab = tabs[i];
            if (tab.hidden || tab.classList.contains('active')) continue;
            tab.hidden = true;
            const wid = tab.dataset.windowId;
            if (wid) hiddenIds.unshift(wid);
            if (winTabs.scrollWidth <= winTabs.clientWidth) break;
          }
        }
        if (hiddenIds.length > 0) {
          moreBtn.dataset.overflowIds = hiddenIds.join(',');
          setWinMoreButtonCount(moreBtn, hiddenIds.length);
          if (winTabs.scrollWidth > winTabs.clientWidth) {
            for (let i = tabs.length - 1; i >= 0; i--) {
              const tab = tabs[i];
              if (tab.hidden || tab.classList.contains('active')) continue;
              tab.hidden = true;
              const wid = tab.dataset.windowId;
              if (wid) hiddenIds.unshift(wid);
              if (winTabs.scrollWidth <= winTabs.clientWidth) break;
            }
            moreBtn.dataset.overflowIds = hiddenIds.join(',');
            setWinMoreButtonCount(moreBtn, hiddenIds.length);
          }
          const finalCw = winTabs.clientWidth;
          const availCwByPaneVis = { ...(prev?.availCwByPaneVis || {}), [paneVis]: finalCw };
          winTabOverflowMemos.set(winTabs, {
            tabsSig,
            paneVis,
            fitPaneVis: paneVis,
            activeId,
            fitsAll: false,
            slackPx: 0,
            viewportWidth: vw,
            availCw: finalCw,
            availCwByPaneVis,
            gapPx,
            tabWidths,
            tabWidthsByKey,
            hiddenIds,
          });
          return;
        }
      }

      moreBtn.hidden = true;
      winTabOverflowMemos.set(winTabs, {
        tabsSig,
        paneVis,
        fitPaneVis: paneVis,
        activeId,
        fitsAll: false,
        slackPx: 0,
        viewportWidth: vw,
        availCw,
        gapPx: 0,
        tabWidths: new Map(),
        hiddenIds: [],
      });
    } finally {
      if (ind) ind.hidden = prevIndHidden;
    }
    };
    run();
    return tabs.some((t, i) => t.hidden !== beforeHidden[i]);
  }

  function syncWindowTabIndicator(winTabs: HTMLElement, instant = false): void {
    getOrAttachWinTabIndicator(winTabs).sync(instant);
  }

  function applyOptimisticTabHighlight(targetWindowId: string): void {
    document.querySelectorAll<HTMLElement>('.w-win-tabs').forEach((winTabs) => {
      let actTab: HTMLButtonElement | null = null;
      for (const tab of winTabs.querySelectorAll<HTMLButtonElement>('.w-win-tab[data-window-id]')) {
        const isAct = tab.dataset.windowId === targetWindowId;
        tab.classList.toggle('active', isAct);
        if (isAct) {
          actTab = tab;
          tab.setAttribute('aria-current', 'page');
        } else {
          tab.removeAttribute('aria-current');
        }
        tab.setAttribute('tabindex', isAct ? '0' : '-1');
      }
      const mobileLbl = winTabs.parentElement?.querySelector<HTMLElement>('.w-win-mobile-label');
      if (mobileLbl && actTab?.textContent) {
        mobileLbl.textContent = actTab.textContent.trim();
      }
      const overflowChanged = syncDesktopTabOverflow(winTabs, false, true);
      if (actTab?.hidden) {
        actTab.hidden = false;
      }
      syncActiveTabScroll(winTabs);
      syncWindowTabIndicator(winTabs, overflowChanged);
    });
  }

  function activeWindowFromState(): string | null {
    const snap = host.getTmuxState?.();
    const st = snap?.state as { active_session?: string; sessions?: TmuxSessionRef[] } | undefined;
    if (!st?.sessions?.length) return null;
    const sess = st.sessions.find((s) => s.id === st.active_session) || st.sessions[0];
    return sess?.active_window || null;
  }

  function resolveWindowId(target: string): string {
    const snap = host.getTmuxState?.();
    const st = snap?.state as { active_session?: string; sessions?: TmuxSessionRef[] } | undefined;
    const sessions = st?.sessions;
    if (!sessions?.length) return target;
    const activeSessId = st?.active_session;
    const activeSess = activeSessId ? sessions.find((s) => s.id === activeSessId) : null;
    const ordered = activeSess ? [activeSess, ...sessions.filter((s) => s !== activeSess)] : sessions;
    for (const s of ordered) {
      const hit = s.windows?.find((w) => w.id === target || w.name === target);
      if (hit) return hit.id;
    }
    return target;
  }

  function optimisticSelectWindow(target: string): () => void {
    const targetWindowId = resolveWindowId(target);
    if (optimisticWindowId === targetWindowId && Date.now() < optimisticWindowUntil) {
      return () => {};
    }
    const prevAct = document.querySelector<HTMLElement>('.w-win-tabs .w-win-tab.active');
    const prevWinId = prevAct?.dataset.windowId || activeWindowFromState();
    optimisticWindowId = targetWindowId;
    optimisticWindowUntil = Date.now() + 2000;
    host.preCaptureStageScroll?.();
    applyOptimisticTabHighlight(targetWindowId);
    host.stageOptimisticWindow?.(targetWindowId);
    return () => {
      if (optimisticWindowId === targetWindowId) {
        optimisticWindowId = null;
        optimisticWindowUntil = 0;
      }
      if (prevWinId && prevWinId !== targetWindowId) {
        host.preCaptureStageScroll?.();
        applyOptimisticTabHighlight(prevWinId);
        host.stageOptimisticWindow?.(prevWinId);
      }
      host.rerender?.();
    };
  }

  function selectWindowOptimistic(wId: string, ctx: TmuxWidgetContext): void {
    const rollback = optimisticSelectWindow(wId);
    void ctx.runCmd({ cmd: 'select-window', target: wId }).then(
      () => {
        const errTxt = document.getElementById('errorText')?.textContent?.trim();
        if (errTxt) {
          rollback();
        } else if (optimisticWindowId === wId && activeWindowFromState() === wId) {
          optimisticWindowId = null;
          optimisticWindowUntil = 0;
        }
      },
      () => rollback(),
    );
  }

  function syncSaveWinForm(body: HTMLElement, ctx: TmuxWidgetContext): void {
    const existing = body.querySelector<HTMLFormElement>(':scope > form[data-save-window-form]');
    if (!saveWinOpen) {
      if (existing && existing.dataset.motionLeaving !== '1') {
        if (existing.isConnected) {
          void animateDismiss(
            existing,
            'fade',
            () => {
              if (!saveWinOpen) existing.remove();
            },
            { durationMs: 120 },
          );
        } else {
          existing.remove();
        }
      }
      return;
    }
    if (existing) {
      if (existing.dataset.motionLeaving === '1') cancelMotion(existing);
      return;
    }
    const saveForm = host.el('form', {
      style:
        'display:flex;align-items:center;gap:6px;width:100%;padding-top:4px;margin-top:4px;border-top:1px solid var(--imp-hairline,var(--bd));',
      'data-save-window-form': '1',
    });
    const titleIn = host.el('input', {
      type: 'text',
      value: ctx.win?.name || ctx.win?.id || 'Workspace',
      placeholder: 'Saved window title...',
      'aria-label': 'Saved window title',
      'data-save-window-title': '1',
      style: 'flex:1;min-width:140px;font-size:12px;',
    });
    const submitBtn = createButton({ label: 'Save', type: 'submit', variant: 'filled', size: 'sm' });
    submitBtn.querySelector('button')?.setAttribute('data-action', 'confirm-save-window');
    const cancelBtn = helpers.mkBtn('Cancel', {}, () => {
      saveWinOpen = false;
      deps.refreshWindowBarHosts();
    });
    saveForm.onsubmit = async (ev: SubmitEvent) => {
      ev.preventDefault();
      const title = titleIn.value.trim();
      if (!title) return;
      const panes = collectWindowPanes(ctx.win?.root);
      if (!panes.length) {
        host.toast('Active window has no panes to save', 'warn');
        return;
      }
      const winChrome = resolveActiveWindowChrome(ctx.win);
      const res = await host.api<{ error?: string }>('/api/windows', {
        body: {
          title,
          panes,
          layout: ctx.win?.layout || undefined,
          chrome: winChrome !== 'pane' ? winChrome : undefined,
        },
      });
      if (!res.ok) {
        host.toast(res.data?.error || 'Save window failed', 'err');
        return;
      }
      saveWinOpen = false;
      await host.refreshWindows?.();
      host.toast(`Saved window: ${title}`, 'ok');
      deps.refreshWindowBarHosts();
    };
    saveForm.append(titleIn, submitBtn, cancelBtn);
    body.appendChild(saveForm);
    animateEnter(saveForm, 'item', { durationMs: 160 });
  }

  function ensureWindowTabsScaffold(body: HTMLElement, ctx: TmuxWidgetContext): {
    winTabs: HTMLElement;
    indicator: HTMLElement;
    mobileLabel: HTMLElement;
    isFresh: boolean;
  } {
    latestWindowTabsCtx = ctx;
    const row = body.querySelector<HTMLElement>(':scope > .w-win-tabs-row');
    const winTabs = row?.querySelector<HTMLElement>(':scope > .w-win-tabs') || null;
    const indicator = winTabs?.querySelector<HTMLElement>(':scope > .w-win-tab-indicator') || null;
    const mobileLabel = row?.querySelector<HTMLElement>(':scope > .w-win-mobile-label') || null;
    const isFresh = !(row && winTabs && indicator && mobileLabel);
    if (isFresh) {
      body.innerHTML = '';
      const createdRow = host.el('div', { class: 'w-win-tabs-row' });
      const createdMobileLabel = host.el(
        'span',
        {
          class: 'w-win-mobile-label',
          'aria-label': `Active window: ${ctx.win?.name || ctx.win?.id || 'Window'}`,
        },
        ctx.win?.name || ctx.win?.id || 'Window',
      );
      const createdWinTabs = host.el('nav', {
        class: 'w-win-tabs',
        'aria-label': 'Workspace windows',
      });
      const indHandle = getOrAttachWinTabIndicator(createdWinTabs);
      const createdIndicator = indHandle.element;
      if (!createdIndicator.parentElement) createdWinTabs.appendChild(createdIndicator);
      createdWinTabs.addEventListener('scroll', () => syncTabScrollEdges(createdWinTabs), {
        passive: true,
      });
      createdWinTabs.addEventListener('keydown', (ev: KeyboardEvent) => {
        const tabBtns = Array.from(
          createdWinTabs.querySelectorAll<HTMLButtonElement>(':scope > .w-win-tab'),
        ).filter((b) => !b.hidden);
        if (!tabBtns.length) return;
        const curIdx = tabBtns.indexOf(ev.target as HTMLButtonElement);
        if (curIdx < 0) return;
        let nextIdx = -1;
        if (ev.key === 'ArrowRight') nextIdx = (curIdx + 1) % tabBtns.length;
        else if (ev.key === 'ArrowLeft') nextIdx = (curIdx - 1 + tabBtns.length) % tabBtns.length;
        else if (ev.key === 'Home') nextIdx = 0;
        else if (ev.key === 'End') nextIdx = tabBtns.length - 1;
        if (nextIdx >= 0) {
          ev.preventDefault();
          tabBtns.forEach((b, i) => b.setAttribute('tabindex', i === nextIdx ? '0' : '-1'));
          tabBtns[nextIdx].focus();
        }
      });
      const actions = host.el('div', { class: 'w-win-actions' });
      const moreBtn = helpers.mkBtn(
        '',
        {
          class: 'w-win-more-btn',
          'data-action': 'window-overflow-menu',
          'aria-haspopup': 'menu',
          'aria-expanded': 'false',
          hidden: '',
          title: 'More windows',
        },
        () => {
          const curCtx = latestWindowTabsCtx || ctx;
          const hiddenIds = (moreBtn.dataset.overflowIds || '').split(',').filter(Boolean);
          const wins = curCtx?.sess?.windows || [];
          const items: MenuItemConfig[] = hiddenIds.map((wid) => {
            const win = wins.find((w) => w.id === wid);
            const tabEl = createdWinTabs.querySelector<HTMLButtonElement>(
              `:scope > .w-win-tab[data-window-id="${CSS.escape(wid)}"]`,
            );
            const label = win?.name || tabEl?.textContent?.trim() || wid;
            return {
              id: `overflow-win-${wid}`,
              label,
              attrs: { 'data-action': 'window-overflow-item', 'data-window-id': wid },
              onSelect: () => {
                void propose(selectWindowDoor, { windowId: wid, ctx: curCtx });
              },
            };
          });
          if (items.length > 0) {
            openAnchoredBarMenu(moreBtn, 'More windows', items);
          }
        },
      );
      moreBtn.append(host.el('span', { class: 'w-win-more-label' }, '+1'), createIcon('chevron-down', 12));
      const paneActionsBtn = helpers.mkBtn(
        '',
        {
          class: 'w-win-pane-btn',
          'data-action': 'window-pane-actions',
          'aria-label': 'Pane actions',
          'aria-haspopup': 'menu',
          'aria-expanded': 'false',
          hidden: '',
          title: 'Active pane actions',
        },
        () => {
          const curCtx = latestWindowTabsCtx || ctx;
          const items = buildActivePaneMenuItems(curCtx);
          if (items.length > 0) {
            openAnchoredBarMenu(paneActionsBtn, 'Pane actions', items);
          }
        },
      );
      paneActionsBtn.appendChild(createIcon('more', 14));
      const layoutsBtn = helpers.mkBtn(
        '',
        {
          class: 'w-win-layouts-btn',
          'data-action': 'layouts-menu',
          'aria-haspopup': 'menu',
          'aria-expanded': 'false',
          title: 'Window and layout actions',
        },
        () => {
          const curCtx = latestWindowTabsCtx || ctx;
          const items: MenuItemConfig[] = [
            {
              id: 'new-window',
              label: '+ New window',
              attrs: { 'data-action': 'new-window' },
              onSelect: () => triggerNewWindow(curCtx),
            },
            {
              id: 'save-window',
              label: 'Save current layout…',
              attrs: { 'data-action': 'save-window' },
              onSelect: () => openSaveWindowDialog(curCtx),
            },
          ];
          const winChrome = resolveActiveWindowChrome(curCtx?.win);
          const paneChrome = resolveActivePaneChrome(curCtx?.win);
          if (winChrome !== 'pane' || paneChrome !== 'pane') {
            const paneItems = buildActivePaneMenuItems(curCtx);
            if (paneItems.length > 0) {
              const panes = host.extractPanes(curCtx?.win?.root);
              const act = panes.find((p) => p.id === curCtx?.win?.active_pane) || panes[0];
              const actName = act?.title || act?.kind || act?.id || 'Pane';
              items.push(
                {
                  id: 'bar-pane-section',
                  label: `Pane · ${actName}`,
                  disabled: true,
                },
                ...paneItems,
              );
            }
          }
          openAnchoredBarMenu(layoutsBtn, 'Layouts & Window actions', items);
        },
      );
      layoutsBtn.append(host.el('span', {}, 'Layouts'), createIcon('chevron-down', 14));
      actions.append(moreBtn, paneActionsBtn, layoutsBtn);
      createdRow.append(createdMobileLabel, createdWinTabs, actions);
      body.appendChild(createdRow);
      createdMobileLabel.style.touchAction = 'pan-y';
      attachSwipePager({
        surface: createdMobileLabel,
        getTrack: () =>
          document.querySelector<HTMLElement>('#stage > .tmux-responsive-shell > .pane-stage-body') ||
          createdMobileLabel,
        edgeGuardPx: 20,
        canSwipe: (dir) => {
          const wins = latestWindowTabsCtx?.sess?.windows || [];
          if (wins.length < 2) return false;
          const curId = optimisticWindowId ?? latestWindowTabsCtx?.win?.id;
          const idx = wins.findIndex((w) => w.id === curId);
          if (idx < 0) return false;
          const nextIdx = idx + dir;
          return nextIdx >= 0 && nextIdx < wins.length;
        },
        onCommit: (dir, remainingPx) => {
          const curCtx = latestWindowTabsCtx;
          const wins = curCtx?.sess?.windows || [];
          const curId = optimisticWindowId ?? curCtx?.win?.id;
          const idx = wins.findIndex((w) => w.id === curId);
          const next = idx >= 0 ? wins[idx + dir] : null;
          if (!next || !curCtx) return;
          host.setPendingWindowSlide?.({
            targetWinId: next.id,
            dir,
            distancePx: Math.min(48, Math.round(remainingPx * 0.25)),
            until: Date.now() + 900,
          });
          selectWindowOptimistic(next.id, curCtx);
        },
      });
      if (typeof ResizeObserver === 'function') {
        let ro: ResizeObserver | null = null;
        let rafId = 0;
        let lastRowW = -1;
        let pendingRowW = -1;
        let lastTabsW = -1;
        let pendingTabsW = -1;
        ro = new ResizeObserver((entries) => {
          for (const ent of entries) {
            if (ent.target === createdRow) pendingRowW = Math.round(ent.contentRect.width);
            else if (ent.target === createdWinTabs) pendingTabsW = Math.round(ent.contentRect.width);
          }
          if (rafId) cancelAnimationFrame(rafId);
          rafId = requestAnimationFrame(() => {
            rafId = 0;
            if (!createdWinTabs.isConnected) {
              ro?.disconnect();
              return;
            }
            const memo = winTabOverflowMemos.get(createdWinTabs);
            const rowChanged = lastRowW >= 0 && pendingRowW >= 0 && Math.abs(pendingRowW - lastRowW) >= 2;
            const tabsChanged = lastTabsW >= 0 && pendingTabsW >= 0 && Math.abs(pendingTabsW - lastTabsW) >= 2;
            const vwChanged = Boolean(memo && memo.viewportWidth !== window.innerWidth);
            const pendingFitsMemo = Boolean(
              memo &&
                memo.fitsAll &&
                !vwChanged &&
                pendingTabsW > 0 &&
                pendingTabsW >= memo.availCw - Math.max(0, memo.slackPx - 8),
            );
            if (memo && !rowChanged && !tabsChanged && !vwChanged && pendingFitsMemo) {
              lastRowW = pendingRowW;
              lastTabsW = pendingTabsW;
              return;
            }
            const actualCw = createdWinTabs.clientWidth;
            const actualSw = createdWinTabs.scrollWidth;
            const cwChanged = Boolean(memo && memo.availCw > 0 && Math.abs(actualCw - memo.availCw) >= 2);
            const spilling = actualCw > 0 && actualSw > actualCw;
            if (memo && !rowChanged && !tabsChanged && !vwChanged && !cwChanged && !spilling) {
              lastRowW = pendingRowW;
              lastTabsW = pendingTabsW;
              return;
            }
            syncDesktopTabOverflow(createdWinTabs, vwChanged || spilling);
            syncActiveTabScroll(createdWinTabs);
            getOrAttachWinTabIndicator(createdWinTabs).sync(true);
            lastRowW = pendingRowW >= 0 ? pendingRowW : Math.round(createdRow.getBoundingClientRect().width);
            lastTabsW = createdWinTabs.clientWidth;
            pendingTabsW = lastTabsW;
          });
        });
        ro.observe(createdRow);
        ro.observe(createdWinTabs);
      }
      return {
        winTabs: createdWinTabs,
        indicator: createdIndicator,
        mobileLabel: createdMobileLabel,
        isFresh: true,
      };
    }
    return { winTabs: winTabs!, indicator: indicator!, mobileLabel: mobileLabel!, isFresh };
  }

  helpers.registerBarWidget(
    'window-tabs',
    'Window Tabs',
    { splitMenu: false, preserveDom: true },
    (body: HTMLElement, _pane: TmuxPane, ctx: TmuxWidgetContext) => {
      body.dataset.preserveDom = 'window-tabs';
      const activeEl = document.activeElement as HTMLElement | null;
      if (saveWinOpen && activeEl && body.contains(activeEl) && activeEl.tagName === 'INPUT') {
        return;
      }
      const isOptSettingsMatch =
        optimisticWindowId === '__opt_settings__' &&
        Boolean(
          ctx.win &&
            ((ctx.win.name || '').trim().toLowerCase() === 'settings' ||
              host.extractPanes(ctx.win.root).some((p) => p.kind === 'settings')),
        );
      if (
        optimisticWindowId &&
        (ctx.win?.id === optimisticWindowId || isOptSettingsMatch || Date.now() > optimisticWindowUntil)
      ) {
        optimisticWindowId = null;
        optimisticWindowUntil = 0;
      }
      const effectiveWinId = optimisticWindowId ?? host.effectiveWindowId?.(ctx.win?.id) ?? ctx.win?.id;
      const { winTabs, indicator, mobileLabel, isFresh } = ensureWindowTabsScaffold(body, ctx);
      const windows = ctx.sess?.windows || [];
      const activeWinObj = windows.find((w) => w.id === effectiveWinId) || ctx.win;
      const activeWinLabel = activeWinObj?.name || activeWinObj?.id || 'Window';
      if (mobileLabel.textContent !== activeWinLabel) {
        mobileLabel.textContent = activeWinLabel;
      }
      mobileLabel.removeAttribute('title');
      mobileLabel.setAttribute('aria-label', `Active window: ${activeWinLabel}`);
      winTabs.dataset.winCount = String(windows.length);
      const existingById = new Map<string, HTMLButtonElement>();
      winTabs.querySelectorAll<HTMLButtonElement>(':scope > .w-win-tab[data-window-id]').forEach((b) => {
        const id = b.dataset.windowId || '';
        if (id) existingById.set(id, b);
      });

      const desiredNodes: Node[] = [];
      const sigParts: string[] = [];
      let activeId = '';
      for (const w of windows) {
        const active = effectiveWinId === w.id;
        const label = w.name || w.id;
        if (active) activeId = w.id;
        sigParts.push(`${w.id}:${label}`);
        let tab = existingById.get(w.id);
        if (!tab) {
          tab = helpers.mkBtn(
            label,
            {
              class: `w-win-tab${active ? ' active' : ''}`,
              'data-window-id': w.id,
              'aria-current': active ? 'page' : null,
              tabindex: active ? '0' : '-1',
              title: label,
            },
            () => {
              if (!tab!.classList.contains('active')) {
                void propose(selectWindowDoor, { windowId: w.id, ctx: latestWindowTabsCtx || ctx });
              }
            },
          );
        } else {
          existingById.delete(w.id);
          if (tab.textContent !== label) tab.textContent = label;
          if (tab.title !== label) tab.title = label;
          tab.classList.toggle('active', active);
          if (active && tab.hidden) tab.hidden = false;
          if (active) tab.setAttribute('aria-current', 'page');
          else tab.removeAttribute('aria-current');
          tab.setAttribute('tabindex', active ? '0' : '-1');
        }
        desiredNodes.push(tab);
      }
      desiredNodes.push(indicator);

      const curChildren = winTabs.children;
      const orderSame =
        curChildren.length === desiredNodes.length && desiredNodes.every((n, i) => curChildren[i] === n);
      if (!orderSame) {
        winTabs.replaceChildren(...desiredNodes);
      }
      const activeChrome = resolveActiveWindowChrome(activeWinObj);
      const activePaneChrome = resolveActivePaneChrome(activeWinObj);
      const paneActionsBtn = body.querySelector<HTMLButtonElement>(
        ':scope > .w-win-tabs-row > .w-win-actions > button[data-action="window-pane-actions"]',
      );
      if (paneActionsBtn) {
        paneActionsBtn.hidden = activeChrome !== 'window' && activePaneChrome !== 'window';
      }
      body.dataset.windowChrome = activeChrome;
      const paneVis: 'p0' | 'p1' = paneActionsBtn && !paneActionsBtn.hidden ? 'p1' : 'p0';
      const tabsSig = sigParts.join('\x1f');
      const prevMemo = !isFresh && orderSame ? winTabOverflowMemos.get(winTabs) : undefined;
      const layoutUnchanged = Boolean(
        prevMemo &&
          prevMemo.availCw > 0 &&
          prevMemo.viewportWidth ===
            (typeof window !== 'undefined' ? window.innerWidth : prevMemo.viewportWidth) &&
          prevMemo.tabsSig === tabsSig &&
          prevMemo.paneVis === paneVis &&
          prevMemo.activeId === activeId,
      );
      if (!layoutUnchanged) {
        scheduleWinTabsLayoutSync(winTabs, isFresh);
      }
      syncSaveWinForm(body, ctx);
    },
  );

  function syncLayoutPickerOptions(
    savedSel: HTMLSelectElement,
    savedWindows: StoreWindowDesc[],
  ): void {
    const key = savedWindows
      .map((sw) => `${sw.id}:${sw.store_id || ''}:${sw.title || sw.name || ''}:${sw.source || ''}`)
      .join('|');
    if (savedSel.dataset.windowsKey === key) return;
    if (document.activeElement === savedSel && savedSel.options.length > 1) return;
    savedSel.dataset.windowsKey = key;
    const prevVal = activatingViewId || savedSel.value || '';
    const opts: HTMLOptionElement[] = [host.el('option', { value: '' }, 'Views')];
    for (const sw of savedWindows) {
      const tag =
        sw.source === 'preset'
          ? 'preset'
          : sw.source === 'plugin' || sw.source === 'oop'
            ? 'plugin'
            : 'saved';
      opts.push(
        host.el(
          'option',
          { value: sw.id, 'data-store-id': sw.store_id || '' },
          `${sw.title || sw.name || sw.id} (${tag})`,
        ),
      );
    }
    savedSel.replaceChildren(...opts);
    savedSel.value = activatingViewId || (opts.some((o) => o.value === prevVal) ? prevVal : '');
  }

  helpers.registerBarWidget(
    'layout-picker',
    'Layout Picker',
    { splitMenu: false, preserveDom: true },
    (body: HTMLElement) => {
      body.dataset.preserveDom = 'layout-picker';
      const savedWindows = savedWindowsList();
      if (savedWindows.length > 0 && !windowsBooted) {
        windowsBooted = true;
        lastWindowsFetchAt = Date.now();
      }

      const wrap = body.querySelector<HTMLElement>(':scope > .w-layout-picker-wrap');
      let savedSel = wrap?.querySelector<HTMLSelectElement>('select[data-action="window-select"]') || null;
      let busyDot = wrap?.querySelector<HTMLElement>('.w-layout-picker-busy') || null;
      if (!wrap || !savedSel || !busyDot) {
        body.innerHTML = '';
        const createdWrap = host.el('div', { class: 'w-layout-picker-wrap' });
        const createdSel = host.el('select', {
          'aria-label': 'Saved Views',
          'data-action': 'window-select',
          title: 'Switch workspace view or preset',
        });
        const createdDot = host.el('span', { class: 'w-layout-picker-busy', 'aria-hidden': 'true', hidden: '' });
        createdSel.onfocus = () => {
          const curCache = host.getWindowsCache?.();
          const stale = Date.now() - lastWindowsFetchAt > 30_000;
          if ((!curCache || curCache.length === 0) || (windowsBooted && stale)) {
            lastWindowsFetchAt = Date.now();
            windowsBooted = true;
            void host.refreshWindows?.();
          }
        };
        createdSel.onchange = async () => {
          const id = createdSel.value;
          const opt = createdSel.selectedOptions[0];
          const sid = opt?.dataset.storeId || undefined;
          if (!id) return;
          activatingViewId = id;
          createdSel.classList.add('is-activating');
          createdSel.setAttribute('aria-busy', 'true');
          createdDot.hidden = false;
          try {
            const ok = await activateWindowTarget(id, sid);
            if (ok) host.toast(`Activated view: ${id}`, 'ok');
          } finally {
            activatingViewId = null;
            createdSel.classList.remove('is-activating');
            createdSel.removeAttribute('aria-busy');
            createdDot.hidden = true;
            createdSel.value = '';
          }
        };
        createdWrap.append(createdSel, createdDot);
        body.appendChild(createdWrap);
        savedSel = createdSel;
        busyDot = createdDot;
      }
      syncLayoutPickerOptions(savedSel, savedWindows);
      savedSel.classList.toggle('is-activating', Boolean(activatingViewId));
      if (activatingViewId) savedSel.setAttribute('aria-busy', 'true');
      else savedSel.removeAttribute('aria-busy');
      busyDot.hidden = !activatingViewId;
    },
  );

  helpers.registerBarWidget('store-picker', 'Workspace Picker', { splitMenu: false }, (body: HTMLElement) => {
    body.innerHTML = '';
    const st = host.getState();
    const mounted = Array.isArray(st.mounted_stores) ? st.mounted_stores : [];
    if (mounted.length <= 1) return;
    const activeStoreId = st.active_store_id || mounted[0].store_id;
    const storeSel = host.el('select', {
      'aria-label': 'Workspace selector',
      'data-action': 'store-select',
      title: `Switch active workspace or view all workspaces (active: ${activeStoreId})`,
    });
    const curFilter = host.storesFilter();
    for (const m of mounted) {
      const suffix = m.primary ? ' (primary)' : '';
      storeSel.appendChild(
        host.el('option', { value: `store:${m.store_id}`, 'data-path': m.path }, `${m.store_id}${suffix}`),
      );
    }
    if (mounted.length > 1) {
      storeSel.appendChild(host.el('option', { value: 'all' }, 'All Workspaces'));
    }
    storeSel.value =
      curFilter === 'all' && mounted.length > 1
        ? 'all'
        : `store:${st.active_store_id || mounted[0].store_id}`;
    storeSel.onchange = async () => {
      const v = storeSel.value;
      if (v === 'all') {
        await host.setStoresFilter('all');
        void host.refreshWindows?.();
        host.toast('Viewing all workspaces', 'info');
        return;
      }
      const opt = storeSel.selectedOptions[0];
      const path = opt?.dataset.path || '';
      if (path) {
        const res = await host.api<{ error?: string }>('/api/store', { body: { path } });
        if (!res.ok) {
          host.toast(res.data?.error || 'Workspace switch failed', 'err');
          return;
        }
      }
      await host.setStoresFilter('active');
      void host.refreshWindows?.();
      host.toast(`Workspace: ${v.replace(/^store:/, '')}`, 'ok');
    };
    body.appendChild(storeSel);
  });

  return {
    activateWindowTarget,
    openAnchoredBarMenu,
    savedWindowsList,
    triggerNewWindow,
    openSaveWindowDialog,
    selectWindowOptimistic,
    optimisticSelectWindow,
    distinctOverflowViews,
    getLatestWindowTabsCtx: () => latestWindowTabsCtx,
    selectWindowDoor,
  };
}
