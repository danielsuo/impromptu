import {
  createButton,
  createPopup,
  dismissTopPopup,
  getOpenPopupStack,
  type ImpPopup,
  TRANSIENT_POPOVER_SELECTOR,
} from '@imp/components';
import {propose} from '@imp/doors';

import {WORKSPACE_DOORS} from './actions';
import {collectPanes} from './layout';
import type {
  WorkspaceHostAdapter,
  WorkspaceOverlayEntry,
  WorkspaceOverlayHandle,
  WorkspaceOverlaySpec,
  WorkspaceState,
} from './types';

const OVERLAY_LAYER_ID = 'impOverlayLayer';
const DEFAULT_DRAWER_WIDTH = 'min(540px, 94vw)';
const DEFAULT_POPOUT_WIDTH = 'min(920px, 94vw)';
const DEFAULT_POPOUT_HEIGHT = 'min(82dvh, 760px)';

interface ActiveOverlayRecord {
  id: string;
  kind: string;
  title: string;
  spec: Record<string, unknown>;
  mode: ShellOverlayMode;
  side: PopupSide;
  width?: string;
  height?: string;
  mobileSheet?: boolean;
  allowSplit: boolean;
  topLayer: boolean;
  sourcePaneId?: string;
  sourceWindowId?: string;
  popup: ImpPopup;
  innerPaneId: string;
  abort: AbortController;
  unregisterBack: (() => void) | null;
  focusTrigger: HTMLElement | null;
  closing: boolean;
}

function normalizeOverlayMode(raw: unknown): ShellOverlayMode {
  if (
    raw === 'drawer' ||
    raw === 'sheet' ||
    raw === 'popout' ||
    raw === 'modal'
  ) {
    return raw;
  }
  return 'modal';
}

function normalizeSide(raw: unknown): PopupSide {
  return raw === 'left' ? 'left' : 'right';
}

function resolveVariant(mode: ShellOverlayMode): PopupVariant {
  if (mode === 'drawer') return 'drawer';
  if (mode === 'sheet') return 'sheet';
  return 'modal';
}

function cloneDomainPaneSpec(
  raw: Record<string, unknown> | null | undefined,
): Record<string, unknown> {
  if (!raw || typeof raw !== 'object') return {};
  const next: Record<string, unknown> = {};
  for (const [k, v] of Object.entries(raw)) {
    if (k === 'chrome' || k === 'surface') continue;
    next[k] = v;
  }
  return next;
}

function isTypingInContainer(root: HTMLElement): boolean {
  if (typeof document === 'undefined') return false;
  const active = document.activeElement;
  if (!(active instanceof HTMLElement) || !root.contains(active)) return false;
  if (active.isContentEditable) return true;
  return (
    active.tagName === 'INPUT' ||
    active.tagName === 'TEXTAREA' ||
    active.tagName === 'SELECT'
  );
}

function resolveActiveSessionAndWindow(
  state: WorkspaceState,
  host: WorkspaceHostAdapter,
): {
  tmuxRoot: Record<string, unknown>;
  sess: TmuxSessionRef | undefined;
  win: TmuxWindowRef | undefined;
} {
  const snap = host.tmuxState();
  const tmuxRoot =
    snap?.state && typeof snap.state === 'object' ? snap.state : {};
  const sessions = Array.isArray(tmuxRoot.sessions)
    ? (tmuxRoot.sessions as TmuxSessionRef[])
    : [];
  const activeSessId =
    typeof tmuxRoot.active_session === 'string' ? tmuxRoot.active_session : '';
  const sess = sessions.find((s) => s.id === activeSessId) || sessions[0];
  const wins = Array.isArray(sess?.windows) ? sess!.windows : [];
  const win =
    wins.find((w) => w.id === sess?.active_window) ||
    state.latestWin ||
    wins[0] ||
    undefined;
  return {tmuxRoot, sess, win};
}

function resolveFallbackFocusTrigger(
  explicit: HTMLElement | null | undefined,
  sourcePaneId?: string,
): HTMLElement | null {
  if (
    explicit &&
    explicit.isConnected &&
    !explicit.closest(TRANSIENT_POPOVER_SELECTOR)
  ) {
    return explicit;
  }
  if (typeof document === 'undefined') return null;
  const active = document.activeElement;
  if (
    active instanceof HTMLElement &&
    active !== document.body &&
    active !== document.documentElement &&
    !active.closest(TRANSIENT_POPOVER_SELECTOR)
  ) {
    return active;
  }
  if (sourcePaneId) {
    const esc = CSS.escape(sourcePaneId);
    const popBtn = document.querySelector<HTMLElement>(
      `#stage .pane[data-pane-id="${esc}"] [data-action="pane-popout"]`,
    );
    if (popBtn && popBtn.isConnected && popBtn.getClientRects().length > 0) {
      return popBtn;
    }
    const paneActions = document.querySelector<HTMLElement>(
      'header [data-action="window-pane-actions"]:not([hidden])',
    );
    if (paneActions && paneActions.getClientRects().length > 0) {
      return paneActions;
    }
    const layoutsBtn = document.querySelector<HTMLElement>(
      'header [data-action="layouts-menu"]',
    );
    if (layoutsBtn && layoutsBtn.getClientRects().length > 0) {
      return layoutsBtn;
    }
    const paneEl = document.querySelector<HTMLElement>(
      `#stage .pane[data-pane-id="${esc}"]`,
    );
    if (paneEl && paneEl.isConnected) return paneEl;
  }
  return null;
}

/**
 * Create the unified shell Drawer / Sheet / Pane-Popout overlay controller for
 * `ui/core/workspace/`, built directly atop `@imp/components` `createPopup`
 * (zero parallel overlay, backdrop, Escape, or focus-trap stack).
 */
export function createWorkspaceOverlayController(
  state: WorkspaceState,
  host: WorkspaceHostAdapter,
): WorkspaceOverlayHandle {
  let seq = 0;
  let syncRaf = 0;
  let layerEl: HTMLDivElement | null = null;
  const records = new Map<string, ActiveOverlayRecord>();

  const ensureLayer = (): HTMLDivElement | null => {
    if (typeof document === 'undefined' || !document.body) return null;
    if (layerEl && layerEl.isConnected) return layerEl;
    const existing = document.getElementById(OVERLAY_LAYER_ID);
    if (existing instanceof HTMLDivElement) {
      layerEl = existing;
      return layerEl;
    }
    const el = document.createElement('div');
    el.id = OVERLAY_LAYER_ID;
    el.className = 'imp-shell-overlay-layer';
    document.body.appendChild(el);
    layerEl = el;
    return el;
  };

  const buildWidgetContext = (rec: ActiveOverlayRecord): TmuxWidgetContext => {
    const {tmuxRoot, sess, win} = resolveActiveSessionAndWindow(state, host);
    const runCmd = async (payload: TmuxCmdPayload | string): Promise<void> => {
      const fn = host.getRunCmd() || state.latestStageHelpers?.runCmd;
      if (fn) await fn(payload);
    };
    const fallbackWin: TmuxWindowRef = win || {
      id: rec.sourceWindowId || 'w1',
      name: '',
      active_pane: rec.sourcePaneId || '',
    };
    const fallbackSess: TmuxSessionRef = sess || {
      id: 's1',
      name: '',
      active_window: fallbackWin.id,
      windows: [fallbackWin],
    };
    return {
      state: tmuxRoot as unknown as TmuxWidgetContext['state'],
      sess: fallbackSess,
      win: fallbackWin,
      runCmd,
      emit: async (kind, payload, priority) => {
        await host.emit(kind, payload, priority);
      },
      closePopup: () => {
        closeRecord(rec);
      },
    };
  };

  const mountRecordBody = (
    rec: ActiveOverlayRecord,
    isUpdate: boolean,
  ): void => {
    const body = rec.popup.bodyEl;
    if (!body || rec.closing) return;
    if (isUpdate && isTypingInContainer(body) && !body.dataset.preserveDom) {
      return;
    }
    if (isUpdate && !body.dataset.preserveDom) {
      body.innerHTML = '';
      delete body.dataset.impMounted;
    }
    const pane: TmuxPane = {
      id: rec.innerPaneId,
      kind: rec.kind,
      title: rec.title,
      spec: rec.spec,
    };
    const ctx = buildWidgetContext(rec);
    host.setCurrentMountMeta({
      paneId: rec.innerPaneId,
      isUpdate,
      signal: rec.abort.signal,
    });
    try {
      const mounted = host.mountWidget(body, pane, ctx);
      if (!mounted && !host.hasMountWidget()) {
        body.textContent = rec.title || rec.kind;
      }
    } finally {
      host.setCurrentMountMeta(null);
    }
  };

  const closeRecord = (
    rec: ActiveOverlayRecord,
    opts?: {skipFocusRestore?: boolean},
  ): void => {
    if (rec.closing) return;
    rec.closing = true;
    records.delete(rec.id);
    if (rec.unregisterBack) {
      const unreg = rec.unregisterBack;
      rec.unregisterBack = null;
      unreg();
    }
    rec.abort.abort();
    if (opts?.skipFocusRestore) {
      rec.popup.config.restoreFocus = false;
    }
    if (rec.popup.isOpen()) {
      rec.popup.close();
    }
    const popupEl = rec.popup;
    void popupEl.waitForClose().then(() => {
      if (popupEl.isConnected) popupEl.remove();
    });
  };

  const open = (input: WorkspaceOverlaySpec): string => {
    const kind = String(input.kind || '').trim();
    if (!kind) return '';
    const mode = normalizeOverlayMode(input.mode);
    const side = normalizeSide(input.side);
    const id =
      (typeof input.id === 'string' && input.id.trim()) || `overlay-${++seq}`;
    const kindMeta = host.splitKinds().find((k) => k.kind === kind);
    const title =
      (typeof input.title === 'string' && input.title.trim()) ||
      kindMeta?.title ||
      kind;
    const innerSpec = cloneDomainPaneSpec(input.spec);
    const allowSplit = input.allowSplit !== false;
    const topLayer = Boolean(input.topLayer);
    const defaultWidth =
      mode === 'drawer'
        ? DEFAULT_DRAWER_WIDTH
        : mode === 'popout'
          ? DEFAULT_POPOUT_WIDTH
          : undefined;
    const defaultHeight = mode === 'popout' ? DEFAULT_POPOUT_HEIGHT : undefined;
    const width =
      typeof input.width === 'string' && input.width.trim()
        ? input.width.trim()
        : defaultWidth;
    const height =
      typeof input.height === 'string' && input.height.trim()
        ? input.height.trim()
        : defaultHeight;
    const mobileSheet =
      typeof input.mobileSheet === 'boolean'
        ? input.mobileSheet
        : mode === 'drawer' || mode === 'sheet' || mode === 'popout';

    let preservedTrigger: HTMLElement | null = null;
    const prev = records.get(id);
    if (prev) {
      preservedTrigger = prev.focusTrigger;
      closeRecord(prev, {skipFocusRestore: true});
    }

    const focusTrigger =
      preservedTrigger && preservedTrigger.isConnected
        ? preservedTrigger
        : resolveFallbackFocusTrigger(input.focusTrigger, input.sourcePaneId);

    const layer = ensureLayer();
    if (!layer) return '';

    const headerActions: HTMLElement[] = [];
    if (allowSplit && (mode === 'drawer' || mode === 'popout')) {
      const nextMode: ShellOverlayMode =
        mode === 'drawer' ? 'popout' : 'drawer';
      const toggleLabel = mode === 'drawer' ? 'Pop out' : 'Drawer';
      const toggleBtn = createButton({
        label: toggleLabel,
        icon: mode === 'drawer' ? 'popout' : 'drawer',
        variant: 'ghost',
        size: 'sm',
        title:
          mode === 'drawer'
            ? 'Expand drawer into floating pane popout'
            : 'Dock popout as slide-over side drawer',
        onClick: () => {
          open({
            id,
            kind,
            title,
            spec: innerSpec,
            mode: nextMode,
            side,
            allowSplit,
            topLayer,
            sourcePaneId: input.sourcePaneId,
            sourceWindowId: input.sourceWindowId,
            focusTrigger,
          });
        },
      });
      const toggleInner = toggleBtn.buttonElement || toggleBtn;
      toggleInner.setAttribute('data-action', 'overlay-toggle-mode');
      headerActions.push(toggleBtn);
    }

    let recRef: ActiveOverlayRecord | null = null;
    if (allowSplit) {
      const splitBtn = createButton({
        label: 'Open Pane',
        icon: 'split-h',
        variant: 'ghost',
        size: 'sm',
        title: 'Dock as split pane in active window',
        onClick: () => {
          const runCmd = host.getRunCmd() || state.latestStageHelpers?.runCmd;
          const {win} = resolveActiveSessionAndWindow(state, host);
          const panes = collectPanes(win?.root);
          const target =
            (input.sourcePaneId &&
              panes.some((p) => p.id === input.sourcePaneId) &&
              input.sourcePaneId) ||
            win?.active_pane ||
            panes[0]?.id ||
            '';
          if (runCmd) {
            void propose(WORKSPACE_DOORS.splitWindow, {
              runCmd,
              target,
              dir: 'horizontal',
              ratio: 0.45,
              paneKind: kind,
              paneTitle: title,
              paneSpec: innerSpec,
            }).then(() => {
              if (recRef) closeRecord(recRef);
            });
          } else if (recRef) {
            closeRecord(recRef);
          }
        },
      });
      const splitInner = splitBtn.buttonElement || splitBtn;
      splitInner.setAttribute('data-action', 'popup-split-pane');
      headerActions.push(splitBtn);
    }

    const cardClasses = [
      'w-popup-card',
      'tmux-popup-card',
      'w-shell-overlay-card',
      mode === 'popout' ? 'is-pane-popout' : '',
    ]
      .filter(Boolean)
      .join(' ');

    const popup = createPopup({
      variant: resolveVariant(mode),
      side,
      mobileSheet,
      flushBody: true,
      topLayer,
      title,
      width,
      height,
      headerActions,
      focusTrigger,
      className: `w-popup-backdrop w-shell-overlay is-overlay-${mode}`,
      cardClassName: cardClasses,
      open: false,
      onClose: () => {
        if (recRef) closeRecord(recRef);
      },
    });
    popup.dataset.shellOverlay = id;
    popup.dataset.overlayMode = mode;
    popup.dataset.popupKind = kind;
    if (input.sourcePaneId) popup.dataset.sourcePaneId = input.sourcePaneId;
    if (input.sourceWindowId) {
      popup.dataset.sourceWindowId = input.sourceWindowId;
    }

    const hdr = popup.cardEl?.querySelector<HTMLElement>('.imp-popup-hdr');
    hdr?.classList.add('w-popup-hdr', 'tmux-popup-hdr');
    hdr
      ?.querySelector<HTMLElement>('.imp-popup-title')
      ?.classList.add('w-popup-title');
    const closeBtn = hdr?.querySelector<HTMLElement>('.imp-popup-close');
    if (closeBtn) {
      closeBtn.dataset.action = 'popup-close';
    }
    popup.bodyEl?.classList.add(
      'w-popup-body',
      'tmux-popup-body',
      'w-shell-overlay-body',
    );

    const navApi = host.nav();
    const regBack = navApi?.registerBackHandler ?? host.backBridge()?.register;
    const rec: ActiveOverlayRecord = {
      id,
      kind,
      title,
      spec: innerSpec,
      mode,
      side,
      width,
      height,
      mobileSheet,
      allowSplit,
      topLayer,
      sourcePaneId: input.sourcePaneId,
      sourceWindowId: input.sourceWindowId,
      popup,
      innerPaneId: `overlay-${id}`,
      abort: new AbortController(),
      unregisterBack: null,
      focusTrigger,
      closing: false,
    };
    recRef = rec;
    if (regBack) {
      rec.unregisterBack = regBack(() => {
        if (rec.closing) return false;
        closeRecord(rec);
        return true;
      });
    }
    records.set(id, rec);
    layer.appendChild(popup);
    mountRecordBody(rec, false);
    popup.open(undefined, focusTrigger);
    return id;
  };

  const openDrawer = (spec: Omit<WorkspaceOverlaySpec, 'mode'>): string =>
    open({...spec, mode: 'drawer'});

  const openSheet = (spec: Omit<WorkspaceOverlaySpec, 'mode'>): string =>
    open({...spec, mode: 'sheet'});

  const popoutPane = (
    paneId?: string | null,
    opts?: Omit<ShellOverlayOpenOptions, 'sourcePaneId'>,
  ): string | null => {
    const {win} = resolveActiveSessionAndWindow(state, host);
    if (!win) return null;
    const all = collectPanes(win.root);
    if (all.length === 0) return null;
    const wanted =
      typeof paneId === 'string' && paneId.trim()
        ? paneId.trim()
        : win.active_pane;
    const pane = all.find((p) => p.id === wanted) || all[0];
    if (!pane || !pane.kind) return null;
    const mode = opts?.mode ? normalizeOverlayMode(opts.mode) : 'popout';
    const title = pane.title || pane.kind || pane.id;
    const id = open({
      ...opts,
      id: opts?.id || `pane-popout:${pane.id}`,
      kind: pane.kind,
      title,
      spec: (pane.spec as Record<string, unknown> | undefined) || {},
      mode,
      sourcePaneId: pane.id,
      sourceWindowId: opts?.sourceWindowId || win.id,
    });
    return id || null;
  };

  const close = (id?: string): boolean => {
    if (typeof id === 'string' && id.trim()) {
      const rec = records.get(id.trim());
      if (!rec) return false;
      closeRecord(rec);
      return true;
    }
    return dismissTopPopup();
  };

  const closeTop = (): boolean => dismissTopPopup();

  const closeAll = (): void => {
    for (const rec of Array.from(records.values()).reverse()) {
      closeRecord(rec);
    }
  };

  const isOpen = (id?: string): boolean => {
    if (typeof id === 'string' && id.trim()) {
      const rec = records.get(id.trim());
      return Boolean(rec && !rec.closing && rec.popup.isOpen());
    }
    return records.size > 0 || getOpenPopupStack().length > 0;
  };

  const list = (): WorkspaceOverlayEntry[] => {
    const stack = getOpenPopupStack();
    const byPopup = new Map<ImpPopup, ActiveOverlayRecord>();
    for (const rec of records.values()) {
      if (!rec.closing && rec.popup.isOpen()) byPopup.set(rec.popup, rec);
    }
    const ordered: WorkspaceOverlayEntry[] = [];
    for (const pop of stack) {
      const rec = byPopup.get(pop);
      if (rec) {
        ordered.push({
          id: rec.id,
          kind: rec.kind,
          title: rec.title,
          mode: rec.mode,
          side: rec.side,
          sourcePaneId: rec.sourcePaneId,
          sourceWindowId: rec.sourceWindowId,
        });
      }
    }
    return ordered;
  };

  const sync = (): void => {
    if (records.size === 0) return;
    for (const rec of Array.from(records.values())) {
      if (!rec.closing && rec.popup.isConnected && rec.popup.isOpen()) {
        mountRecordBody(rec, true);
      }
    }
  };

  const scheduleSync = (): void => {
    if (records.size === 0 || typeof window === 'undefined') return;
    if (syncRaf) return;
    syncRaf = window.requestAnimationFrame(() => {
      syncRaf = 0;
      sync();
    });
  };

  const onOverlayEvent = (ev: Event): void => {
    const detail = (
      ev as CustomEvent<
        Partial<WorkspaceOverlaySpec> & {
          action?:
            | 'open'
            | 'drawer'
            | 'sheet'
            | 'close'
            | 'close-top'
            | 'close-all';
        }
      >
    ).detail;
    if (!detail || typeof detail !== 'object') return;
    const action = detail.action || 'open';
    if (action === 'close') {
      if (close(detail.id)) ev.preventDefault();
      return;
    }
    if (action === 'close-top') {
      if (closeTop()) ev.preventDefault();
      return;
    }
    if (action === 'close-all') {
      closeAll();
      ev.preventDefault();
      return;
    }
    if (!detail.kind) return;
    const mode: ShellOverlayMode =
      action === 'drawer'
        ? 'drawer'
        : action === 'sheet'
          ? 'sheet'
          : normalizeOverlayMode(detail.mode);
    if (open({...(detail as WorkspaceOverlaySpec), mode})) {
      ev.preventDefault();
    }
  };

  const onPopoutEvent = (ev: Event): void => {
    const detail =
      (
        ev as CustomEvent<
          ShellOverlayOpenOptions & {
            paneId?: string | null;
          }
        >
      ).detail || {};
    if (popoutPane(detail.paneId, detail)) {
      ev.preventDefault();
    }
  };

  if (typeof window !== 'undefined') {
    window.addEventListener('imp:shell-overlay', onOverlayEvent);
    window.addEventListener('imp:pane-popout', onPopoutEvent);
    window.addEventListener('imp-store-state', scheduleSync);
  }

  return {
    open,
    openDrawer,
    openSheet,
    popoutPane,
    close,
    closeTop,
    closeAll,
    isOpen,
    list,
    sync,
    destroy(): void {
      if (syncRaf && typeof window !== 'undefined') {
        window.cancelAnimationFrame(syncRaf);
        syncRaf = 0;
      }
      if (typeof window !== 'undefined') {
        window.removeEventListener('imp:shell-overlay', onOverlayEvent);
        window.removeEventListener('imp:pane-popout', onPopoutEvent);
        window.removeEventListener('imp-store-state', scheduleSync);
      }
      closeAll();
      layerEl?.remove();
      layerEl = null;
    },
  };
}
