import {createPopup, syncTopLayerToasts, type ImpPopup} from '@imp/components';
import {animateDismiss, animateEnter, cancelMotion} from '@imp/motion';
import type {BarDomHelpers} from './shared';
import type {BarHostAdapter, ExtendedFloatingNavApi} from './types';

interface ToastItem {
  id: number;
  text: string;
  level: ToastLevel;
  timerId: number;
}

/** Controller returned by `createFloatingController`. */
export interface FloatingController {
  pushToast: (text: string, level?: ToastLevel, durationMs?: number) => void;
  navApi: ExtendedFloatingNavApi;
  onNav: (
    eventKind: string,
    payload: Record<string, unknown>,
    navCtx?: Partial<TmuxWidgetContext>,
  ) => void;
  refreshWindowBarHosts: () => void;
  jumpToTrailIndex: (idx: number) => Promise<void>;
  floatingCleanupHook: (layer: HTMLElement, ctx?: TmuxWidgetContext) => void;
}

const DEFAULT_SPLIT_KINDS: Array<{kind: string; title: string}> = [
  {kind: 'projects', title: 'Projects'},
  {kind: 'project-detail', title: 'Project Details'},
  {kind: 'conversation', title: 'Thread'},
  {kind: 'node-detail', title: 'Node Detail'},
  {kind: 'agent-detail', title: 'Agent Detail'},
  {kind: 'agent-manager', title: 'Agent Manager'},
  {kind: 'nodes', title: 'Nodes'},
  {kind: 'health', title: 'Code Health'},
  {kind: 'roadmap', title: 'Roadmap'},
  {kind: 'trajectory', title: 'Trajectory'},
  {kind: 'edges', title: 'Edges'},
  {kind: 'tags', title: 'Tags'},
  {kind: 'events', title: 'Events'},
  {kind: 'skills', title: 'Skills'},
  {kind: 'models', title: 'Models'},
  {kind: 'settings', title: 'Settings'},
  {kind: 'tmux-cmd', title: 'tmux Command'},
  {kind: 'refresh', title: 'Refresh Button'},
  {kind: 'info-btn', title: 'Impromptu Info'},
  {kind: 'settings-btn', title: 'Settings Button'},
  {kind: 'header-actions', title: 'Header Actions'},
];

/** Registers `toast`, `popup`, and `window-bar` floating hosts plus `IMP_NAV` history. */
export function createFloatingController(
  host: BarHostAdapter,
  helpers: BarDomHelpers,
  deps: {
    mountRollup: (
      container: HTMLElement,
      items: ImpBarRollupItem[],
      ctx: TmuxWidgetContext,
      opts?: {preserveDom?: boolean},
    ) => void;
  },
): FloatingController {
  const existingSplits = host.getSplitKinds?.() || [];
  host.setSplitKinds?.([
    ...DEFAULT_SPLIT_KINDS,
    ...existingSplits.filter(
      (e) => !DEFAULT_SPLIT_KINDS.some((d) => d.kind === e.kind),
    ),
  ]);

  let toastSeq = 0;
  const MAX_ACTIVE_TOASTS = 8;
  const MIN_TOAST_MS = 400;
  const MAX_TOAST_MS = 30_000;
  const activeToasts: ToastItem[] = [];

  function renderToastInto(hostEl: HTMLElement): void {
    let stack = hostEl.querySelector('.w-toast-stack') as HTMLElement | null;
    if (!stack) {
      hostEl.innerHTML = '';
      stack = host.el('div', {
        class: 'w-toast-stack',
        role: 'status',
        'aria-live': 'polite',
      });
      hostEl.appendChild(stack);
    }
    const stackEl = stack;
    const wantedIds = new Set(activeToasts.map((t) => String(t.id)));
    const existingById = new Map<string, HTMLElement>();
    Array.from(stackEl.children).forEach((child) => {
      const el = child as HTMLElement;
      const tid = el.dataset.toastId || '';
      if (!tid || !wantedIds.has(tid)) {
        if (el.dataset.motionLeaving === '1') return;
        void animateDismiss(el, 'toast', () => {
          el.remove();
        });
      } else {
        existingById.set(tid, el);
      }
    });
    for (const item of activeToasts) {
      const tid = String(item.id);
      let el = existingById.get(tid);
      const isNew = !el;
      if (!el) {
        el = document.createElement('imp-toast');
        el.dataset.toastId = tid;
        el.onclick = () => dismissToast(item.id);
      } else if (el.dataset.motionLeaving === '1') {
        cancelMotion(el);
      }
      const nextClass = `tmux-toast imp-toast ${item.level}`;
      if (el.className !== nextClass) el.className = nextClass;
      if (el.textContent !== item.text) el.textContent = item.text;
      if (el.parentElement !== stackEl) stackEl.appendChild(el);
      if (isNew) animateEnter(el, 'toast');
    }
  }

  function ensureFloatingToastHost(): HTMLElement | null {
    const layer = document.getElementById('floatingLayer');
    if (!layer) return null;
    let hostEl = layer.querySelector<HTMLElement>('[data-widget-kind="toast"]');
    if (!hostEl) {
      hostEl = document.createElement('div');
      hostEl.className = 'tmux-floating-widget';
      hostEl.dataset.floatingId = 'toast';
      hostEl.dataset.widgetKind = 'toast';
      hostEl.dataset.dock = 'bottom-left';
      hostEl.dataset.preserveDom = 'toast';
      layer.appendChild(hostEl);
    }
    return hostEl;
  }

  function renderAllToastHosts(): void {
    const hosts = document.querySelectorAll<HTMLElement>(
      '#floatingLayer [data-widget-kind="toast"]',
    );
    if (hosts.length === 0 && activeToasts.length > 0) {
      const created = ensureFloatingToastHost();
      if (created) renderToastInto(created);
    } else {
      hosts.forEach((body) => renderToastInto(body));
    }
    syncTopLayerToasts();
  }

  function dismissToast(id: number): void {
    const idx = activeToasts.findIndex((t) => t.id === id);
    if (idx < 0) return;
    window.clearTimeout(activeToasts[idx].timerId);
    activeToasts.splice(idx, 1);
    renderAllToastHosts();
  }

  function pushToast(
    text: string,
    level: ToastLevel = 'info',
    durationMs = 3500,
  ): void {
    if (!text) return;
    while (activeToasts.length >= MAX_ACTIVE_TOASTS) {
      const oldest = activeToasts.shift();
      if (oldest) window.clearTimeout(oldest.timerId);
    }
    const id = ++toastSeq;
    const rawMs = Number(durationMs);
    const ms = Number.isFinite(rawMs)
      ? Math.min(MAX_TOAST_MS, Math.max(MIN_TOAST_MS, rawMs))
      : 3500;
    const timerId = window.setTimeout(() => dismissToast(id), ms);
    activeToasts.push({
      id,
      text: String(text),
      level: level || 'info',
      timerId,
    });
    renderAllToastHosts();
  }

  helpers.registerBarWidget(
    'toast',
    'Toast',
    {splitMenu: false, preserveDom: true},
    (body: HTMLElement, pane: TmuxPane) => {
      body.dataset.preserveDom = pane.kind || 'toast';
      renderToastInto(body);
    },
  );

  const MAX_TRAIL = 24;
  let trail: NavTrailEntry[] = [];
  let trailCursor = -1;
  let navSuppressPush = false;
  let latestBarCtx: TmuxWidgetContext | null = null;
  let navJumpSeq = 0;

  function activeTrail(): NavTrailEntry[] {
    return trailCursor >= 0 ? trail.slice(0, trailCursor + 1) : [];
  }

  function collectPaneFocus(
    node: Record<string, unknown> | undefined,
    acc: {
      nodeId?: string;
      projectId?: string;
      agentId?: string;
      tag?: string;
      channelTag?: string;
      threadRootId?: string | null;
      hasSlackPane?: boolean;
    },
  ): void {
    if (!node || typeof node !== 'object') return;
    if (node.type === 'leaf' && node.pane && typeof node.pane === 'object') {
      const pane = node.pane as Record<string, unknown>;
      const kind = typeof pane.kind === 'string' ? pane.kind : '';
      if (kind === 'channels' || kind === 'channel-feed' || kind === 'thread') {
        acc.hasSlackPane = true;
      }
      const spec = (
        pane.spec && typeof pane.spec === 'object' ? pane.spec : {}
      ) as Record<string, unknown>;
      if (!acc.nodeId && typeof spec.node_id === 'string' && spec.node_id) {
        acc.nodeId = spec.node_id;
      }
      if (
        !acc.projectId &&
        typeof spec.project_id === 'string' &&
        spec.project_id
      ) {
        acc.projectId = spec.project_id;
      }
      if (!acc.agentId && typeof spec.agent_id === 'string' && spec.agent_id) {
        acc.agentId = spec.agent_id;
      }
      if (!acc.tag && typeof spec.tag_filter === 'string' && spec.tag_filter) {
        acc.tag = spec.tag_filter;
      }
      if (
        !acc.channelTag &&
        typeof spec.channel_tag === 'string' &&
        spec.channel_tag
      ) {
        acc.channelTag = spec.channel_tag.replace(/^#+/, '').toLowerCase();
      }
      if (
        acc.threadRootId === undefined &&
        typeof spec.thread_root_id === 'string' &&
        spec.thread_root_id
      ) {
        acc.threadRootId = spec.thread_root_id;
      }
      return;
    }
    collectPaneFocus(node.a as Record<string, unknown> | undefined, acc);
    collectPaneFocus(node.b as Record<string, unknown> | undefined, acc);
  }

  function currentFocus(win: TmuxWindowRef | undefined): {
    nodeId?: string;
    projectId?: string;
    agentId?: string;
    tag?: string;
    channelTag?: string;
    threadRootId?: string | null;
    hasSlackPane?: boolean;
  } {
    const acc: {
      nodeId?: string;
      projectId?: string;
      agentId?: string;
      tag?: string;
      channelTag?: string;
      threadRootId?: string | null;
      hasSlackPane?: boolean;
    } = {};
    if (win?.root) collectPaneFocus(win.root, acc);
    return acc;
  }

  function ensureInitialTrail(win: TmuxWindowRef | undefined): void {
    if (trail.length > 0 || !win) return;
    const f = currentFocus(win);
    const entry: NavTrailEntry = {
      label: win.name || win.id,
      windowId: win.id,
      focusNodeId: f.nodeId,
      focusProjectId: f.projectId,
      focusAgentId: f.agentId,
      focusTag: f.tag,
      focusChannelTag: f.channelTag,
      focusThreadRootId: f.threadRootId ?? null,
    };
    const outerNav = host.getNavApi?.();
    if (outerNav && typeof outerNav.push === 'function') {
      outerNav.push(entry);
    } else {
      pushTrail(entry);
    }
  }

  function pushTrail(entry: NavTrailEntry): void {
    if (navSuppressPush || !entry.windowId) return;
    const top = trailCursor >= 0 ? trail[trailCursor] : undefined;
    if (
      top &&
      top.windowId === entry.windowId &&
      top.label === entry.label &&
      top.focusNodeId === entry.focusNodeId &&
      top.focusProjectId === entry.focusProjectId &&
      top.focusAgentId === entry.focusAgentId &&
      top.focusTag === entry.focusTag &&
      (top.focusChannelTag ?? null) === (entry.focusChannelTag ?? null) &&
      (top.focusThreadRootId ?? null) === (entry.focusThreadRootId ?? null)
    ) {
      return;
    }
    if (trailCursor >= 0 && trailCursor < trail.length - 1) {
      trail = trail.slice(0, trailCursor + 1);
    }
    trail.push(entry);
    if (trail.length > MAX_TRAIL) trail = trail.slice(trail.length - MAX_TRAIL);
    trailCursor = trail.length - 1;
    refreshWindowBarHosts();
  }

  function nodeDisplayLabel(nodeId: string): string {
    const nodes = host.getState()?.nodes || [];
    const hit = nodes.find((n) => n.id === nodeId);
    if (hit?.title) {
      const t = String(hit.title);
      return t.length > 26 ? `${t.slice(0, 24)}…` : t;
    }
    return nodeId;
  }

  async function jumpToTrailIndex(idx: number): Promise<void> {
    if (idx < 0 || idx >= trail.length) return;
    const seq = ++navJumpSeq;
    const ctx = latestBarCtx;
    const entry = trail[idx];
    trailCursor = idx;
    if (!ctx) {
      refreshWindowBarHosts();
      return;
    }
    navSuppressPush = true;
    try {
      const liveSt = host.getTmuxState?.()?.state as
        | {
            active_session?: string;
            sessions?: Array<{id?: string; active_window?: string}>;
          }
        | undefined;
      const liveSess =
        liveSt?.sessions?.find(
          (s) => s.id === (liveSt.active_session || ctx.sess?.id),
        ) || liveSt?.sessions?.[0];
      const curActiveWinId = liveSess?.active_window || ctx.win?.id;
      const domActiveWinId =
        typeof document !== 'undefined'
          ? document.querySelector<HTMLElement>('header .w-win-tab.active')
              ?.dataset.windowId || undefined
          : undefined;
      if (
        entry.windowId &&
        (curActiveWinId !== entry.windowId ||
          (domActiveWinId && domActiveWinId !== entry.windowId))
      ) {
        await ctx.runCmd({cmd: 'select-window', target: entry.windowId});
      }
      if (seq !== navJumpSeq) return;
      const targetWin =
        ctx.sess?.windows?.find(
          (w: TmuxWindowRef) => w.id === entry.windowId,
        ) || ctx.win;
      const paneId = targetWin?.active_pane || 'p1';
      await ctx.emit(
        'pane.select',
        {
          window: entry.windowId,
          pane: paneId,
          node_id: entry.focusNodeId ?? null,
          project_id: entry.focusProjectId ?? null,
          agent_id: entry.focusAgentId ?? null,
          tag_filter: entry.focusTag ?? null,
          ...(entry.focusChannelTag !== undefined ||
          entry.focusThreadRootId !== undefined
            ? {
                channel_tag: entry.focusChannelTag ?? null,
                thread_root_id: entry.focusThreadRootId ?? null,
              }
            : {}),
          trail_restore: true,
        },
        10,
      );
    } finally {
      if (seq === navJumpSeq) {
        navSuppressPush = false;
        refreshWindowBarHosts();
      }
    }
  }

  const navApi: ExtendedFloatingNavApi & {cancelJump?: () => void} = {
    trail: () => activeTrail().map((e) => ({...e})),
    allEntries: () => trail.map((e) => ({...e})),
    cursor: () => trailCursor,
    canForward: () => trailCursor >= 0 && trailCursor < trail.length - 1,
    push: (entry: NavTrailEntry) => {
      if (navSuppressPush) {
        navSuppressPush = false;
        navJumpSeq += 1;
      }
      pushTrail(entry);
    },
    replaceInitial: (entry: NavTrailEntry) => {
      if (!entry.windowId) return;
      trail = [{...entry}];
      trailCursor = 0;
      refreshWindowBarHosts();
    },
    back: async () => {
      if (trailCursor > 0) {
        const targetNav = host.getNavApi?.() || navApi;
        await targetNav.jump(trailCursor - 1);
      }
    },
    forward: async () => {
      if (trailCursor >= 0 && trailCursor < trail.length - 1) {
        const targetNav = host.getNavApi?.() || navApi;
        await targetNav.jump(trailCursor + 1);
      }
    },
    jump: jumpToTrailIndex,
    cancelJump: () => {
      if (navSuppressPush) {
        navSuppressPush = false;
        navJumpSeq += 1;
      }
    },
  };

  function onNav(
    eventKind: string,
    payload: Record<string, unknown>,
    navCtx?: Partial<TmuxWidgetContext>,
  ): void {
    const isTrailRestore = payload.trail_restore === true;
    const isExplicitSlackNav =
      !isTrailRestore &&
      eventKind === 'pane.select' &&
      (payload.slack_view !== undefined ||
        payload.channel_tag !== undefined ||
        payload.thread_root_id !== undefined);
    if (navSuppressPush && (isTrailRestore || !isExplicitSlackNav)) return;
    if (navSuppressPush && isExplicitSlackNav) {
      navSuppressPush = false;
      navJumpSeq += 1;
    }
    if (isTrailRestore) return;
    const win = navCtx?.win || latestBarCtx?.win;
    const sess = navCtx?.sess || latestBarCtx?.sess;
    if (win) ensureInitialTrail(win);
    const activeWinId =
      typeof payload.window === 'string' && payload.window
        ? payload.window
        : win?.id || 'w1';
    const cur = currentFocus(win);

    if (eventKind === 'pane.select') {
      const nid =
        typeof payload.node_id === 'string' && payload.node_id
          ? payload.node_id
          : undefined;
      const pid =
        typeof payload.project_id === 'string' && payload.project_id
          ? payload.project_id
          : undefined;
      const aid =
        typeof payload.agent_id === 'string' && payload.agent_id
          ? payload.agent_id
          : undefined;
      const tag =
        typeof payload.tag_filter === 'string' && payload.tag_filter
          ? payload.tag_filter
          : typeof payload.tag === 'string' && payload.tag
            ? payload.tag
            : undefined;
      const threadId =
        typeof payload.thread_id === 'string' && payload.thread_id
          ? payload.thread_id
          : undefined;
      const edgeLabel =
        typeof payload.edge_label === 'string' && payload.edge_label
          ? payload.edge_label
          : undefined;
      const slackView =
        typeof payload.slack_view === 'string' && payload.slack_view
          ? payload.slack_view
          : undefined;
      const channelTag =
        typeof payload.channel_tag === 'string' && payload.channel_tag
          ? payload.channel_tag.replace(/^#+/, '').toLowerCase()
          : undefined;
      const threadRootId =
        typeof payload.thread_root_id === 'string' &&
        payload.thread_root_id.trim()
          ? payload.thread_root_id.trim()
          : undefined;
      const projectLabel = pid
        ? (() => {
            const lbl = nodeDisplayLabel(pid);
            return lbl === pid ? pid.replace(/^(project-|store:)/, '') : lbl;
          })()
        : undefined;
      const slackLabel =
        slackView === 'channels'
          ? 'Channels'
          : threadRootId
            ? nodeDisplayLabel(threadRootId)
            : channelTag
              ? `#${channelTag}`
              : undefined;
      const label = edgeLabel
        ? edgeLabel
        : nid
          ? nodeDisplayLabel(nid)
          : projectLabel
            ? projectLabel
            : aid
              ? `@${aid}`
              : tag
                ? `#${tag}`
                : slackLabel
                  ? slackLabel
                  : threadId
                    ? `thread:${threadId}`
                    : null;
      if (!label) return;
      (host.getNavApi?.() || navApi).push({
        label,
        windowId: activeWinId,
        focusNodeId: nid ?? cur.nodeId,
        focusProjectId: pid ?? cur.projectId,
        focusAgentId: aid ?? cur.agentId,
        focusTag: tag ?? cur.tag,
        ...(channelTag !== undefined ||
        threadRootId !== undefined ||
        slackView !== undefined
          ? {
              focusChannelTag: channelTag,
              focusThreadRootId: threadRootId ?? null,
            }
          : {}),
      });
      return;
    }

    if (eventKind === 'select-window') {
      const targetId = typeof payload.target === 'string' ? payload.target : '';
      const targetWin = sess?.windows?.find(
        (w: TmuxWindowRef) => w.id === targetId,
      );
      if (!targetId) return;
      const f = currentFocus(targetWin);
      const trackSlackFocus =
        Boolean(f.hasSlackPane || cur.hasSlackPane) ||
        f.channelTag !== undefined ||
        f.threadRootId !== undefined ||
        cur.channelTag !== undefined ||
        cur.threadRootId !== undefined;
      (host.getNavApi?.() || navApi).push({
        label: targetWin?.name || targetId,
        windowId: targetId,
        focusNodeId: f.nodeId ?? cur.nodeId,
        focusProjectId: f.projectId ?? cur.projectId,
        focusAgentId: f.agentId ?? cur.agentId,
        focusTag: f.tag,
        ...(trackSlackFocus
          ? {
              focusChannelTag: f.channelTag,
              focusThreadRootId: f.threadRootId ?? null,
            }
          : {}),
      });
      return;
    }

    if (eventKind === 'new-window' || eventKind === 'clone-window') {
      const activeWinAfter =
        sess?.windows?.find(
          (w: TmuxWindowRef) => w.id === sess?.active_window,
        ) || win;
      if (!activeWinAfter) return;
      (host.getNavApi?.() || navApi).push({
        label: activeWinAfter.name || activeWinAfter.id,
        windowId: activeWinAfter.id,
        focusNodeId: cur.nodeId,
        focusProjectId: cur.projectId,
        focusAgentId: cur.agentId,
        focusTag: cur.tag,
      });
      return;
    }

    if (eventKind === 'kill-window') {
      const killedId = typeof payload.target === 'string' ? payload.target : '';
      const liveIds = new Set(
        (sess?.windows || []).map((w: TmuxWindowRef) => w.id).filter(Boolean),
      );
      const isLive = (wid: string): boolean => {
        if (killedId && wid === killedId) return false;
        return liveIds.size === 0 || liveIds.has(wid);
      };
      const filtered: NavTrailEntry[] = [];
      let nextCursor = -1;
      for (let i = 0; i < trail.length; i += 1) {
        const e = trail[i];
        if (!e.windowId || !isLive(e.windowId)) continue;
        const prev = filtered[filtered.length - 1];
        const sameAsPrev =
          prev &&
          prev.windowId === e.windowId &&
          prev.label === e.label &&
          prev.focusNodeId === e.focusNodeId &&
          prev.focusProjectId === e.focusProjectId &&
          prev.focusAgentId === e.focusAgentId &&
          prev.focusTag === e.focusTag &&
          (prev.focusChannelTag ?? null) === (e.focusChannelTag ?? null) &&
          (prev.focusThreadRootId ?? null) === (e.focusThreadRootId ?? null);
        if (!sameAsPrev) filtered.push(e);
        if (i <= trailCursor) nextCursor = filtered.length - 1;
      }
      trail = filtered;
      trailCursor = nextCursor >= 0 ? nextCursor : trail.length - 1;
      const activeWinAfter =
        sess?.windows?.find(
          (w: TmuxWindowRef) => w.id === sess?.active_window,
        ) || win;
      if (activeWinAfter) {
        const curTop = trailCursor >= 0 ? trail[trailCursor] : undefined;
        if (!curTop || curTop.windowId !== activeWinAfter.id) {
          const f = currentFocus(activeWinAfter);
          pushTrail({
            label: activeWinAfter.name || activeWinAfter.id,
            windowId: activeWinAfter.id,
            focusNodeId: f.nodeId,
            focusProjectId: f.projectId,
            focusAgentId: f.agentId,
            focusTag: f.tag,
            focusChannelTag: f.channelTag,
            focusThreadRootId: f.threadRootId ?? null,
          });
          return;
        }
      }
      refreshWindowBarHosts();
      return;
    }

    // Transient modal popups close via Esc / IMP_BACK and are not re-openable via jumpToTrailIndex,
    // so keep nav-trail strictly focused on restorable workspace steps.
  }

  function syncTopDockOffset(): void {
    const layer = document.getElementById('floatingLayer');
    const topBar = layer?.querySelector<HTMLElement>('[data-dock="top"]');
    const hdrEl = document.querySelector<HTMLElement>('header');
    const mainEl = document.querySelector<HTMLElement>('main');
    if (layer && topBar && hdrEl && mainEl) {
      layer.style.setProperty(
        '--top-dock-y',
        `${Math.round(hdrEl.getBoundingClientRect().bottom + 6)}px`,
      );
      mainEl.style.paddingTop = `${Math.max(8, Math.round(topBar.getBoundingClientRect().height + 12))}px`;
    } else if (mainEl) {
      mainEl.style.paddingTop = '';
    }
  }
  if (typeof window !== 'undefined') {
    window.addEventListener('resize', () =>
      window.requestAnimationFrame(syncTopDockOffset),
    );
  }

  function renderWindowBar(
    body: HTMLElement,
    pane: TmuxPane,
    ctx: TmuxWidgetContext,
  ): void {
    latestBarCtx = ctx;
    ensureInitialTrail(ctx.win);

    let bar = body.querySelector('.w-window-bar') as HTMLElement | null;
    if (!bar) {
      body.dataset.preserveDom = 'window-bar';
      body.innerHTML = '';
      bar = host.el('nav', {
        class: 'w-window-bar',
        'aria-label': 'Workspace windows',
      });
      body.appendChild(bar);
    }

    const customItems = Array.isArray(pane.spec?.items)
      ? (pane.spec.items as unknown[])
          .map((x) => String(x || ''))
          .filter(Boolean)
      : ['nav-trail', 'window-tabs', 'layout-picker', 'store-picker'];
    const items: ImpBarRollupItem[] = customItems.map((kind) => ({
      kind,
      id: `wb-${kind}`,
    }));
    if (
      pane.spec?.include_actions === true &&
      !customItems.includes('header-actions')
    ) {
      items.push({
        kind: 'header-actions',
        id: 'wb-header-actions',
        spec: {primary: false},
      });
    }
    deps.mountRollup(bar, items, ctx, {preserveDom: true});
    window.requestAnimationFrame(syncTopDockOffset);
  }

  function ensureHeaderWindowBarHost(): HTMLElement | null {
    const hdr = document.querySelector<HTMLElement>('header');
    if (!hdr) return null;
    const hdrRight = hdr.querySelector<HTMLElement>('#hdrRight');
    let slot = hdr.querySelector<HTMLElement>('#impHeaderWinBar');
    if (!slot) {
      slot = host.el('div', {
        id: 'impHeaderWinBar',
        class: 'w-header-winbar',
        'data-widget-kind': 'window-bar',
        'data-floating-id': 'window-bar',
      });
      if (hdrRight && hdrRight.parentElement === hdr) {
        hdr.insertBefore(slot, hdrRight);
      } else {
        hdr.appendChild(slot);
      }
    }
    return slot;
  }

  function refreshWindowBarHosts(): void {
    if (!latestBarCtx) return;
    document
      .querySelectorAll<HTMLElement>('[data-widget-kind="window-bar"]')
      .forEach((body) => {
        if (body.closest('#floatingLayer')) return;
        renderWindowBar(
          body,
          {
            id: body.dataset.floatingId || 'window-bar',
            kind: 'window-bar',
            spec: {},
          },
          latestBarCtx!,
        );
      });
    syncTopDockOffset();
  }

  helpers.registerBarWidget(
    'window-bar',
    'Window Bar',
    {splitMenu: false, preserveDom: true},
    (body: HTMLElement, pane: TmuxPane, ctx: WidgetMountContext) => {
      if (body.closest('#floatingLayer')) {
        body.remove();
        const hdrHost = ensureHeaderWindowBarHost();
        if (hdrHost) {
          renderWindowBar(hdrHost, pane, ctx);
        }
        return;
      }
      renderWindowBar(body, pane, ctx);
    },
  );

  function floatingCleanupHook(
    layer: HTMLElement,
    ctx?: TmuxWidgetContext,
  ): void {
    layer
      .querySelectorAll<HTMLElement>('[data-widget-kind="window-bar"]')
      .forEach((el) => el.remove());
    const stateFloating = Array.isArray(ctx?.state?.floating)
      ? ctx!.state!.floating
      : [];
    const hasWinBar = stateFloating.some((f) => f && f.kind === 'window-bar');
    if (!hasWinBar) {
      document.getElementById('impHeaderWinBar')?.remove();
    }
    syncTopDockOffset();
  }

  const popupStateMap = new WeakMap<
    HTMLElement,
    {popup: ImpPopup; handleClose: () => void}
  >();

  function mountPopupInner(
    innerBody: HTMLElement,
    innerPane: TmuxPane,
    innerCtx: TmuxWidgetContext,
  ): void {
    if (host.mountWidget) {
      host.mountWidget(innerBody, innerPane, innerCtx);
    } else {
      innerBody.textContent = `No widget registered for ${innerPane.kind}`;
    }
  }

  function renderPopupWidget(
    body: HTMLElement,
    pane: TmuxPane,
    ctx: WidgetMountContext,
  ): void {
    const spec = (pane.spec || {}) as Record<string, unknown>;
    const innerKind =
      typeof spec.kind === 'string' && spec.kind ? spec.kind : 'node-detail';
    const innerTitle =
      (typeof spec.title === 'string' && spec.title) || pane.title || innerKind;
    const rawInnerSpec =
      spec.spec && typeof spec.spec === 'object'
        ? (spec.spec as Record<string, unknown>)
        : {};
    const isFeedbackPopup =
      innerKind === 'feedback' || innerKind === 'feedback-modal';
    const isTopLayerFeedback =
      isFeedbackPopup || innerKind === 'feedback-triage';
    const innerSpec =
      innerKind === 'feedback-modal'
        ? {...rawInnerSpec, mode: 'inline'}
        : rawInnerSpec;
    const rawMode = spec.mode ?? spec.dock;
    const overlayMode: ShellOverlayMode =
      !isFeedbackPopup &&
      (rawMode === 'drawer' ||
        rawMode === 'sheet' ||
        rawMode === 'popout' ||
        rawMode === 'modal')
        ? rawMode
        : 'modal';
    const overlaySide: PopupSide = spec.side === 'left' ? 'left' : 'right';
    const overlayVariant: PopupVariant =
      overlayMode === 'drawer'
        ? 'drawer'
        : overlayMode === 'sheet'
          ? 'sheet'
          : 'modal';
    const overlayMobileSheet =
      typeof spec.mobileSheet === 'boolean'
        ? spec.mobileSheet
        : overlayMode === 'drawer' ||
          overlayMode === 'sheet' ||
          overlayMode === 'popout';
    const allowSplit = !isFeedbackPopup && spec.allowSplit !== false;
    const popupWidth =
      typeof spec.width === 'string' && spec.width
        ? spec.width
        : overlayMode === 'drawer'
          ? 'min(540px, 94vw)'
          : overlayMode === 'popout'
            ? 'min(920px, 94vw)'
            : undefined;
    const popupHeight =
      typeof spec.height === 'string' && spec.height
        ? spec.height
        : overlayMode === 'popout'
          ? 'min(82dvh, 760px)'
          : undefined;
    const popupKey = JSON.stringify({
      id: pane.id,
      innerKind,
      innerTitle,
      innerSpec,
      overlayMode,
      overlaySide,
      width: popupWidth || '',
      height: popupHeight || '',
    });

    const active = document.activeElement as HTMLElement | null;
    const typingInside =
      active &&
      body.contains(active) &&
      (active.tagName === 'INPUT' ||
        active.tagName === 'TEXTAREA' ||
        active.tagName === 'SELECT');
    if (typingInside && body.dataset.popupKey === popupKey) return;

    if (body.dataset.popupClosing === popupKey) return;
    const activePopupState = popupStateMap.get(body);
    const existingInner =
      body.dataset.popupKey === popupKey && activePopupState?.popup.isOpen()
        ? body.querySelector<HTMLElement>('.w-popup-body')
        : null;
    const innerPane: TmuxPane = {
      id: 'popup-inner',
      title: innerTitle,
      kind: innerKind,
      spec: innerSpec,
    };
    const closePopupCmd = (): void => {
      if (ctx.state?.popup) void ctx.runCmd({cmd: 'close-popup'});
      void ctx.runCmd({cmd: 'close-floating', target: pane.id || 'popup'});
    };

    if (existingInner) {
      const innerCtx: TmuxWidgetContext = {
        ...ctx,
        closePopup: popupStateMap.get(body)?.handleClose || closePopupCmd,
      };
      if (!existingInner.dataset.preserveDom) {
        existingInner.innerHTML = '';
        delete existingInner.dataset.impMounted;
      }
      mountPopupInner(existingInner, innerPane, innerCtx);
      return;
    }

    const prevState = popupStateMap.get(body);
    if (prevState) {
      popupStateMap.delete(body);
      prevState.popup.close();
    }

    body.dataset.popupKey = popupKey;
    delete body.dataset.popupClosing;
    const openSeq = body.dataset.popupSeq || '0';
    body.dataset.preserveDom = 'popup';
    body.innerHTML = '';

    let closed = false;
    const handleClose = (): void => {
      if (closed) return;
      closed = true;
      if (popupStateMap.get(body)?.popup === popupEl) {
        popupStateMap.delete(body);
        delete body.dataset.popupKey;
        body.dataset.popupClosing = popupKey;
      }
      const waitClose =
        typeof popupEl.waitForClose === 'function'
          ? () => popupEl.waitForClose()
          : () => Promise.resolve();
      if (popupEl.isOpen()) popupEl.close();
      void waitClose().then(() => {
        if (body.dataset.popupClosing === popupKey) {
          delete body.dataset.popupClosing;
        }
        if (
          popupEl.isConnected &&
          !popupStateMap.has(body) &&
          (body.dataset.popupSeq || '0') === openSeq
        ) {
          closePopupCmd();
        }
      });
    };

    const headerActions: HTMLElement[] = [];
    if (allowSplit) {
      const splitBtn = helpers.mkBtn(
        'Open Pane',
        {
          class: 'imp-btn',
          'data-action': 'popup-split-pane',
          title: 'Open as split pane in active window',
        },
        async () => {
          await ctx.runCmd({
            cmd: 'split-window',
            target: ctx.win?.active_pane || null,
            dir: 'horizontal',
            ratio: 0.45,
            pane_kind: innerKind,
            pane_title: innerTitle,
            pane_spec: innerSpec,
          });
          handleClose();
        },
      );
      headerActions.push(splitBtn);
    }

    const popupEl: ImpPopup = createPopup({
      variant: overlayVariant,
      side: overlaySide,
      mobileSheet: overlayMobileSheet,
      flushBody: overlayMode !== 'modal',
      headerActions,
      className: isTopLayerFeedback
        ? 'w-popup-backdrop w-fb-popup-veil'
        : overlayMode === 'modal'
          ? 'w-popup-backdrop'
          : `w-popup-backdrop w-shell-overlay is-overlay-${overlayMode}`,
      cardClassName:
        overlayMode === 'popout'
          ? 'w-popup-card tmux-popup-card w-shell-overlay-card is-pane-popout'
          : overlayMode === 'modal'
            ? 'w-popup-card tmux-popup-card'
            : 'w-popup-card tmux-popup-card w-shell-overlay-card',
      title: innerTitle,
      width: popupWidth,
      height: popupHeight,
      open: false,
      topLayer: isTopLayerFeedback,
      onClose: handleClose,
    });
    popupEl.dataset.popupKind = innerKind;
    popupEl.dataset.overlayMode = overlayMode;

    const hdr = popupEl.cardEl?.querySelector<HTMLElement>('.imp-popup-hdr');
    const titleEl = hdr?.querySelector<HTMLElement>('.imp-popup-title');
    if (titleEl) titleEl.classList.add('w-popup-title');
    const closeBtn = hdr?.querySelector<HTMLElement>('.imp-popup-close');
    if (closeBtn) {
      closeBtn.dataset.action = 'popup-close';
      closeBtn.title = 'Close (Esc)';
    }
    if (hdr) {
      hdr.classList.add('w-popup-hdr', 'tmux-popup-hdr');
    }

    const innerBody = popupEl.bodyEl!;
    innerBody.classList.add('w-popup-body', 'tmux-popup-body');
    const innerCtx: TmuxWidgetContext = {...ctx, closePopup: handleClose};
    mountPopupInner(innerBody, innerPane, innerCtx);

    popupStateMap.set(body, {popup: popupEl, handleClose});
    body.appendChild(popupEl);
    popupEl.open();

    if (ctx.signal) {
      const cleanupOnAbort = (): void => {
        if (closed) return;
        closed = true;
        popupStateMap.delete(body);
        if (popupEl.isOpen()) popupEl.close();
      };
      if (ctx.signal.aborted) cleanupOnAbort();
      else ctx.signal.addEventListener('abort', cleanupOnAbort, {once: true});
    }
  }

  helpers.registerBarWidget(
    'popup',
    'Popup',
    {splitMenu: false, preserveDom: true},
    renderPopupWidget,
  );

  return {
    pushToast,
    navApi,
    onNav,
    refreshWindowBarHosts,
    jumpToTrailIndex,
    floatingCleanupHook,
  };
}
