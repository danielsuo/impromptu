type StateRefreshScope = 'full' | 'feed' | 'agents' | 'windows' | 'none';

interface ApiRequestOptions {
  skipStateRefresh?: boolean;
  refreshScope?: StateRefreshScope;
}

interface WidgetMountContext extends TmuxWidgetContext {
  viewportMode: ViewportMode;
  isUpdate: boolean;
  signal: AbortSignal;
}

interface WidgetDescriptor {
  kind: string;
  title: string;
  splitMenu?: boolean;
  preserveDom?: boolean;
  ariaLabel?: string;
  minPhoneHeightPx?: number;
  render: (body: HTMLElement, pane: TmuxPane, ctx: WidgetMountContext) => void | (() => void);
}

interface WidgetDecorator {
  id?: string;
  kind: string;
  priority?: number;
  beforeRender?: (body: HTMLElement, pane: TmuxPane, ctx: WidgetMountContext) => TmuxPane | void;
  headerActions?: (pane: TmuxPane, ctx: WidgetMountContext) => HTMLElement[];
  toolbarItems?: (pane: TmuxPane, ctx: WidgetMountContext) => HTMLElement[];
  afterBody?: (body: HTMLElement, pane: TmuxPane, ctx: WidgetMountContext) => void;
}

interface PluginBarState {
  pluginLayouts: PluginLayoutDesc[];
  openableWidgets: PluginWidgetDesc[];
  updateStatus: UpdateStatus | null;
  upgradeEnabled: boolean;
  allowRestart: boolean;
  upgradeBusy: boolean;
  upgradeLogs: string[];
  pendingReloadKey?: string | null;
  pendingReloadSummary?: string | null;
  bootId?: string | null;
  uiVersion?: string | null;
  applyLayout: (id: string) => Promise<void>;
  openWidget: (kind: string) => Promise<void>;
  clickUpdatePill: () => Promise<void>;
  checkForUpdates: () => Promise<UpdateStatus | null>;
  applyUpgrade: () => Promise<{ ok: boolean; restarting?: boolean; error?: string; logs?: string[] }>;
  restartServer: () => Promise<{ ok: boolean; restarting?: boolean; error?: string; logs?: string[] }>;
  hotReloadFrontend: () => Promise<void>;
}

interface ImpApi {
  registerWidget?: (desc: WidgetDescriptor) => void;
  registerDecorator?: (dec: WidgetDecorator) => void;
  ensureSplitKind?: (kind: string, title?: string) => void;
  formatEventSummary?: (ev: { seq?: unknown; kind?: unknown; payload?: unknown } | null | undefined) => string;
  importModule?: <T = unknown>(url: string) => Promise<T>;
}

interface Window {
  TMUX_WIDGET_DECORATORS?: Record<string, WidgetDecorator[]>;
  IMP_REGISTER_WIDGET?: (desc: WidgetDescriptor) => void;
  IMP_REGISTER_DECORATOR?: (dec: WidgetDecorator) => void;
  IMP_RUN_HEADER_DECORATORS?: (paneEl: HTMLElement, pane: TmuxPane, ctx: TmuxWidgetContext) => void;
  IMP_CURRENT_MOUNT_META?: { paneId: string; isUpdate: boolean; signal: AbortSignal } | null;
  IMP_VIEWPORT_MODE?: () => ViewportMode;
  IMP_PLUGIN_BAR_DATA?: () => PluginBarState;
  IMP_REFRESH_HEADER_ACTIONS?: () => void;
  IMP_SYNC_LAST_EVENT_TEXT?: (events?: unknown[]) => void;
  IMP_TMUX_STATE?: () => { state: Record<string, unknown> | null; events: unknown[] };
  IMP_MARK_EXPLICIT_TMUX_ACTION?: (
    snap?: { state?: Record<string, unknown> | null; events?: unknown[] } | null,
  ) => void;
  IMP_CLEAR_EXPLICIT_WIN_GUARD?: () => void;
}

(() => {
  window.TMUX_BASE = '/tmux';
  window.TMUX_FLOATING = window.TMUX_FLOATING || [];
  const css = document.createElement('style');
  css.textContent = `@layer widgets {
    .w-list {
      display: flex; flex-direction: column; gap: 4px; overflow: auto;
      scrollbar-width: thin; scrollbar-color: var(--bd) transparent;
    }
    .w-stack { display: flex; flex-direction: column; gap: 6px; }
    .w-pre { margin: 0; padding: 8px; border-radius: 7px; background: var(--imp-surface-high, var(--soft)); border: 1px solid var(--imp-hairline, var(--bd)); font-family: var(--imp-font-mono, ui-monospace, monospace); font-size: 12px; white-space: pre-wrap; overflow: auto; max-height: 220px; }
    .w-count, .w-muted { font-size: 12px; color: var(--muted); }
    .w-link { background: transparent; border: 0; padding: 0; font-weight: 600; color: var(--accent); text-align: left; }
    .imp-pane-dec-actions { display: inline-flex; align-items: center; gap: 4px; flex-shrink: 0; }
    .imp-decorator-toolbar { display: flex; flex-wrap: wrap; align-items: center; gap: 6px; margin-bottom: 8px; }
    footer { min-height: 32px; overflow: hidden; }
    #lastEventText {
      min-width: 0; max-width: min(32vw, 260px); overflow: hidden; text-overflow: ellipsis;
      white-space: nowrap; flex: 0 1 auto; font-family: var(--imp-font-sans, inherit);
      font-variant-numeric: tabular-nums;
    }
    @media (max-width: 900px) {
      #lastEventText { display: none; }
    }
    header { flex-wrap: nowrap; min-height: 40px; max-height: 48px; padding: 4px 10px; gap: 6px; overflow: hidden; }
    header .brand { font-size: 13px; flex-shrink: 0; }
    header #sessionSelect { max-width: 112px; min-width: 0; min-height: 28px; height: 28px; font-size: 12px; padding: 2px 22px 2px 7px; flex: 0 1 auto; }
    header #newSessionBtn { padding: 3px 7px; font-size: 12px; min-height: 28px; height: 28px; white-space: nowrap; flex-shrink: 0; }
    header #layoutSelect { max-width: 78px; min-width: 0; min-height: 28px; height: 28px; font-size: 12px; padding: 2px 22px 2px 7px; flex: 0 1 auto; }
    header .hdr-right { flex: 0 0 auto; width: auto; min-width: 0; margin-left: auto; }
    header:has([data-widget-kind="window-bar"]) .brand,
    header:has([data-widget-kind="window-bar"]) #sessionSelect,
    header:has([data-widget-kind="window-bar"]) #newSessionBtn,
    header:has([data-widget-kind="window-bar"]) #layoutSelect,
    header:has([data-widget-kind="window-bar"]) #windowTabs,
    header:has([data-widget-kind="window-bar"]) #newWindowBtn,
    header:has([data-widget-kind="window-bar"]) #cloneWindowBtn,
    header:has([data-widget-kind="window-bar"]) > .spacer,
    body.has-window-bar header .brand,
    body.has-window-bar header #sessionSelect,
    body.has-window-bar header #newSessionBtn,
    body.has-window-bar header #layoutSelect,
    body.has-window-bar header #windowTabs,
    body.has-window-bar header #newWindowBtn,
    body.has-window-bar header #cloneWindowBtn,
    body.has-window-bar header > .spacer { display: none; }
    @media (max-width: 768px) {
      header { flex-wrap: nowrap; height: 44px; min-height: 44px; max-height: 44px; padding: 4px 6px; gap: 4px; overflow: hidden; }
      header .brand, header .spacer { display: none; }
      header:has([data-widget-kind="window-bar"]) #sessionSelect,
      header:has([data-widget-kind="window-bar"]) #newSessionBtn,
      header:has([data-widget-kind="window-bar"]) #layoutSelect,
      body.has-window-bar header #sessionSelect,
      body.has-window-bar header #newSessionBtn,
      body.has-window-bar header #layoutSelect { display: none; }
      header .hdr-right { width: auto; flex: 0 0 auto; min-width: 0; margin-left: auto; justify-content: flex-end; flex-wrap: nowrap; gap: 3px; }
      header .hdr-icon-btn { width: 36px; min-width: 36px; height: 36px; min-height: 36px; padding: 0; }
      header #sessionSelect { flex: 1 1 auto; width: auto; min-width: 72px; max-width: 104px; min-height: 36px; height: 36px; font-size: 12px; padding: 4px 22px 4px 8px; background-position: right 6px center; display: inline-block; line-height: 26px; overflow: hidden; text-overflow: ellipsis; }
      header #layoutSelect { flex: 0 1 auto; width: auto; min-width: 60px; max-width: 78px; min-height: 36px; height: 36px; font-size: 12px; padding: 4px 22px 4px 8px; background-position: right 6px center; display: inline-block; line-height: 26px; overflow: hidden; text-overflow: ellipsis; }
      header #newSessionBtn { min-width: 36px; width: 36px; max-width: 36px; min-height: 36px; height: 36px; padding: 0; font-size: 16px; font-weight: 600; display: inline-flex; align-items: center; justify-content: center; flex: 0 0 auto; }
      header #newSessionBtn .imp-new-sess-txt { display: none; }
      .w-omni .imp-composer-input { font-size: 16px; }
    }
  }`;
  document.head.appendChild(css);

  const syncThemeColorScheme = (): void => {
    const root = document.documentElement;
    const explicit = root.getAttribute('data-theme');
    const scheme =
      explicit === 'light' || explicit === 'dark'
        ? explicit
        : window.matchMedia?.('(prefers-color-scheme: dark)').matches
          ? 'dark'
          : 'light';
    root.style.colorScheme = scheme;
    if (document.body) {
      document.body.style.colorScheme = scheme;
      if (explicit === 'light' || explicit === 'dark') {
        document.body.setAttribute('data-theme', explicit);
      } else {
        document.body.removeAttribute('data-theme');
      }
    }
  };
  syncThemeColorScheme();
  if (typeof MutationObserver === 'function') {
    new MutationObserver(() => syncThemeColorScheme()).observe(document.documentElement, {
      attributes: true,
      attributeFilter: ['data-theme'],
    });
  }
  window.matchMedia?.('(prefers-color-scheme: dark)')?.addEventListener?.('change', syncThemeColorScheme);

  const newSessBtn = document.getElementById('newSessionBtn');
  if (newSessBtn && !newSessBtn.querySelector('.imp-new-sess-txt')) {
    const lblSpan = document.createElement('span');
    lblSpan.className = 'imp-new-sess-txt';
    lblSpan.textContent = ' Session';
    newSessBtn.replaceChildren(document.createTextNode('+'), lblSpan);
    newSessBtn.setAttribute('aria-label', 'New session');
    if (!newSessBtn.title) newSessBtn.title = 'New session';
  }

  const widgetDescriptors = new Map<string, WidgetDescriptor>();
  const widgetDecorators: Record<string, WidgetDecorator[]> = (window.TMUX_WIDGET_DECORATORS =
    window.TMUX_WIDGET_DECORATORS || {});
  const bodyCleanups = new WeakMap<HTMLElement, () => void>();
  const bodyAbortControllers = new WeakMap<HTMLElement, AbortController>();

  const wrappedWidgetFns = new WeakMap<TmuxWidgetFn, Map<string, TmuxWidgetFn>>();
  const rawWidgets: Record<string, TmuxWidgetFn> = { ...(window.TMUX_WIDGETS || {}) };

  function currentViewportMode(): ViewportMode {
    if (typeof window.IMP_VIEWPORT_MODE === 'function') return window.IMP_VIEWPORT_MODE();
    const w = window.innerWidth || 1280;
    return w <= 768 ? 'phone' : 'desktop';
  }

  function ensureSplitKind(kind: string, title?: string): void {
    const k = String(kind || '').trim();
    if (!k) return;
    const list = (window.TMUX_SPLIT_KINDS = window.TMUX_SPLIT_KINDS || []);
    const existing = list.find((item) => item && item.kind === k);
    if (existing) {
      if (title && !existing.title) existing.title = title;
      return;
    }
    list.push({ kind: k, title: title || k });
  }

  function removeSplitKind(kind: string): void {
    const list = window.TMUX_SPLIT_KINDS;
    if (!Array.isArray(list)) return;
    const idx = list.findIndex((item) => item && item.kind === kind);
    if (idx >= 0) list.splice(idx, 1);
  }

  function registerDecorator(dec: WidgetDecorator): void {
    if (!dec || !dec.kind) return;
    const bucket = (widgetDecorators[dec.kind] = widgetDecorators[dec.kind] || []);
    if (dec.id) {
      const idx = bucket.findIndex((existing) => existing.id === dec.id);
      if (idx >= 0) bucket.splice(idx, 1);
    }
    bucket.push(dec);
    bucket.sort((a, b) => (a.priority ?? 100) - (b.priority ?? 100));
  }

  function getSortedDecorators(kind: string): WidgetDecorator[] {
    const exact = widgetDecorators[kind] || [];
    const wildcard = kind === '*' ? [] : widgetDecorators['*'] || [];
    if (!wildcard.length) return exact;
    return [...exact, ...wildcard].sort((a, b) => (a.priority ?? 100) - (b.priority ?? 100));
  }

  function setAttrIfChanged(el: Element, name: string, value: string): void {
    if (el.getAttribute(name) !== value) el.setAttribute(name, value);
  }

  function setDatasetIfChanged(el: HTMLElement, key: string, value: string): void {
    if (el.dataset[key] !== value) el.dataset[key] = value;
  }

  function decoratorNodesSig(
    pane: TmuxPane,
    ctx: WidgetMountContext,
    nodes: HTMLElement[],
  ): string {
    const winId = ctx?.win?.id || '';
    const specKey = pane.spec ? JSON.stringify(pane.spec) : '';
    const parts = [`${pane.id}|${pane.kind || ''}|${pane.title || ''}|${winId}|${specKey}`];
    for (const n of nodes) {
      const disabled = (n as HTMLButtonElement).disabled ? '1' : '0';
      const attrs = [
        n.tagName,
        n.className || '',
        n.textContent || '',
        n.getAttribute('title') || '',
        n.getAttribute('aria-label') || '',
        n.getAttribute('aria-pressed') || '',
        n.getAttribute('aria-expanded') || '',
        n.dataset.decId || '',
        n.dataset.decToolbarItem || '',
        n.hidden ? '1' : '0',
        disabled,
      ];
      parts.push(attrs.join('|'));
    }
    return parts.join(';');
  }

  function applyPaneHeaderDecorators(
    paneEl: HTMLElement | null,
    pane: TmuxPane,
    ctx: WidgetMountContext,
  ): void {
    if (!paneEl) return;
    const hdr = paneEl.querySelector<HTMLElement>(':scope > .pane-hdr');
    if (!hdr) return;
    const decs = getSortedDecorators(pane.kind);
    const nodes: HTMLElement[] = [];
    for (const dec of decs) {
      if (typeof dec.headerActions !== 'function') continue;
      const items = dec.headerActions(pane, ctx) || [];
      for (const item of items) {
        if (!item) continue;
        if (dec.id && !item.dataset.decId) item.dataset.decId = dec.id;
        nodes.push(item);
      }
    }
    let container = hdr.querySelector<HTMLElement>(':scope > .imp-pane-dec-actions');
    if (!nodes.length) {
      if (container) container.remove();
      return;
    }
    const nextSig = decoratorNodesSig(pane, ctx, nodes);
    if (container && container.dataset.decActionsSig === nextSig && container.childElementCount === nodes.length) {
      return;
    }
    if (!container) {
      container = document.createElement('span');
      container.className = 'imp-pane-dec-actions';
      const anchor =
        hdr.querySelector(':scope > [data-action="pane-collapse"]') ||
        hdr.querySelector(':scope > button[title="Toggle zoom"]') ||
        hdr.querySelector(':scope > button.danger');
      if (anchor && anchor.parentNode === hdr) hdr.insertBefore(container, anchor);
      else hdr.appendChild(container);
    }
    setDatasetIfChanged(container, 'decActionsSig', nextSig);
    container.replaceChildren(...nodes);
  }

  function applyWidgetDecoratorsAfterBody(
    kind: string,
    body: HTMLElement,
    pane: TmuxPane,
    ctx: WidgetMountContext,
    decs: WidgetDecorator[],
  ): void {
    if (!decs.length) return;
    const toolbarNodes: HTMLElement[] = [];
    for (const dec of decs) {
      if (typeof dec.toolbarItems === 'function' && pane.id !== 'popup-inner' && !ctx.closePopup) {
        const items = dec.toolbarItems(pane, ctx) || [];
        for (const item of items) {
          if (!item) continue;
          item.dataset.decToolbarItem = dec.id || kind;
          toolbarNodes.push(item);
        }
      }
    }
    if (toolbarNodes.length) {
      let tb = body.querySelector<HTMLElement>('.imp-toolbar, [data-imp-toolbar]');
      if (!tb) {
        tb = document.createElement('div');
        tb.className = 'imp-toolbar imp-decorator-toolbar';
        body.prepend(tb);
      }
      const nextTbSig = decoratorNodesSig(pane, ctx, toolbarNodes);
      const existingItems = tb.querySelectorAll('[data-dec-toolbar-item]');
      if (tb.dataset.decToolbarSig !== nextTbSig || existingItems.length !== toolbarNodes.length) {
        setDatasetIfChanged(tb, 'decToolbarSig', nextTbSig);
        existingItems.forEach((node) => node.remove());
        for (const item of toolbarNodes) tb.appendChild(item);
      }
    }
    for (const dec of decs) {
      if (typeof dec.afterBody === 'function') dec.afterBody(body, pane, ctx);
    }
    applyPaneHeaderDecorators(body.closest('.pane'), pane, ctx);
  }

  let latestTmuxState: Record<string, unknown> | null = null;
  let latestTmuxEvents: unknown[] = [];
  let maxTmuxEventSeq = 0;
  let appliedExplicitTmuxAction = false;
  let pendingExplicitSnap: { data: unknown; winId: string } | null = null;
  window.IMP_TMUX_STATE = () => ({ state: latestTmuxState, events: latestTmuxEvents });

  const activeWindowIdOf = (state: Record<string, unknown> | null | undefined): string => {
    const sessions = (state as { sessions?: Array<{ id?: string; active_window?: string }> } | null)
      ?.sessions;
    if (!Array.isArray(sessions) || !sessions.length) return '';
    const activeSessId = (state as { active_session?: string } | null)?.active_session;
    const sess = (activeSessId && sessions.find((s) => s.id === activeSessId)) || sessions[0];
    return typeof sess?.active_window === 'string' ? sess.active_window : '';
  };

  const maxSeqOf = (events: unknown[] | undefined): number => {
    if (!Array.isArray(events)) return 0;
    let m = 0;
    for (const ev of events) {
      const seq = Number((ev as { seq?: unknown } | null)?.seq || 0);
      if (seq > m) m = seq;
    }
    return m;
  };

  let applySnapSetterInstalled = false;
  function ensureApplySnapshotWrapped(): void {
    const origApplySnapshot = window.TMUX_APPLY_SNAPSHOT as
      | (((data: unknown, initial?: boolean) => void) & { __impWrapped?: boolean })
      | undefined;
    if (typeof origApplySnapshot !== 'function') {
      if (!applySnapSetterInstalled) {
        const desc = Object.getOwnPropertyDescriptor(window, 'TMUX_APPLY_SNAPSHOT');
        if (!desc || desc.configurable) {
          applySnapSetterInstalled = true;
          let currentSnapFn = window.TMUX_APPLY_SNAPSHOT;
          Object.defineProperty(window, 'TMUX_APPLY_SNAPSHOT', {
            configurable: true,
            enumerable: true,
            get() {
              return currentSnapFn;
            },
            set(next: typeof window.TMUX_APPLY_SNAPSHOT) {
              delete (window as unknown as Record<string, unknown>).TMUX_APPLY_SNAPSHOT;
              window.TMUX_APPLY_SNAPSHOT = next;
              currentSnapFn = next;
              ensureApplySnapshotWrapped();
            },
          });
        }
      }
      return;
    }
    if (origApplySnapshot.__impWrapped) return;
    const wrapped = (data: unknown, initial = false): void => {
      if (data && typeof data === 'object') {
        const d = data as {
          ok?: unknown;
          id?: unknown;
          __impReplay?: unknown;
          state?: Record<string, unknown> | null;
          events?: unknown[];
        };
        const evSeq = maxSeqOf(d.events);
        const isExplicitAction = Boolean(
          'emitted' in d || (typeof d.id === 'string' && d.id.length > 0) || !initial,
        );
        if (
          !d.__impReplay &&
          evSeq > 0 &&
          evSeq < maxTmuxEventSeq &&
          (!initial || 'emitted' in d)
        ) {
          return;
        }
        if (
          initial &&
          !isExplicitAction &&
          appliedExplicitTmuxAction &&
          evSeq <= maxTmuxEventSeq
        ) {
          return;
        }
        if (isExplicitAction) {
          if (d.ok === true) {
            appliedExplicitTmuxAction = true;
            if (evSeq > maxTmuxEventSeq) maxTmuxEventSeq = evSeq;
            if (!d.__impReplay) {
              window.IMP_CLEAR_EXPLICIT_WIN_GUARD?.();
            }
            const winId = activeWindowIdOf(d.state);
            const stText = document.getElementById('statusText')?.textContent;
            pendingExplicitSnap = winId && stText !== 'live' ? { data, winId } : null;
          } else {
            pendingExplicitSnap = null;
            if (evSeq > maxTmuxEventSeq) maxTmuxEventSeq = evSeq;
          }
        } else if (evSeq > maxTmuxEventSeq) {
          maxTmuxEventSeq = evSeq;
        }
        if (d.state) latestTmuxState = d.state;
        if (Array.isArray(d.events)) latestTmuxEvents = d.events;
      }
      origApplySnapshot(data, initial);
      syncLastEventText(latestTmuxEvents);
    };
    (wrapped as unknown as { __impWrapped?: boolean }).__impWrapped = true;
    window.TMUX_APPLY_SNAPSHOT = wrapped;
  }

  ensureApplySnapshotWrapped();
  if (typeof document !== 'undefined') {
    document.addEventListener('DOMContentLoaded', ensureApplySnapshotWrapped, { once: true });
  }
  queueMicrotask(ensureApplySnapshotWrapped);

  window.IMP_MARK_EXPLICIT_TMUX_ACTION = (
    snapData?: { state?: Record<string, unknown> | null; events?: unknown[] } | null,
  ): void => {
    appliedExplicitTmuxAction = true;
    if (snapData === null) {
      pendingExplicitSnap = null;
      return;
    }
    const state = snapData?.state || latestTmuxState;
    const events = Array.isArray(snapData?.events) ? snapData.events : latestTmuxEvents;
    const evSeq = maxSeqOf(events);
    if (evSeq > maxTmuxEventSeq) maxTmuxEventSeq = evSeq;
    const winId = activeWindowIdOf(state);
    const stText =
      typeof document !== 'undefined' ? document.getElementById('statusText')?.textContent : '';
    if (winId && state && stText !== 'live') {
      pendingExplicitSnap = {
        data: { ok: true, emitted: [], __impReplay: true, state, events },
        winId,
      };
    } else {
      pendingExplicitSnap = null;
    }
  };

  function executeWidget(
    kind: string,
    rawFn: TmuxWidgetFn,
    body: HTMLElement,
    pane: TmuxPane,
    ctx: TmuxWidgetContext,
  ): void | Promise<void> {
    ensureApplySnapshotWrapped();
    const meta =
      window.IMP_CURRENT_MOUNT_META && window.IMP_CURRENT_MOUNT_META.paneId === pane.id
        ? window.IMP_CURRENT_MOUNT_META
        : null;
    if (!meta) {
      const ctxEvSeq = maxSeqOf(ctx?.events);
      const hadGuard = Boolean(pendingExplicitSnap);
      if (pendingExplicitSnap) {
        const stText = document.getElementById('statusText')?.textContent;
        const curWinId =
          ctx?.win?.id ||
          activeWindowIdOf(ctx?.state as unknown as Record<string, unknown> | null);
        if (stText === 'live' && ctxEvSeq < maxTmuxEventSeq) {
          const snap = pendingExplicitSnap;
          pendingExplicitSnap = null;
          queueMicrotask(() => window.TMUX_APPLY_SNAPSHOT?.(snap.data, true));
        } else if (stText === 'live' && curWinId && curWinId !== pendingExplicitSnap.winId) {
          const snap = pendingExplicitSnap;
          pendingExplicitSnap = null;
          if (ctxEvSeq <= maxTmuxEventSeq) {
            queueMicrotask(() => window.TMUX_APPLY_SNAPSHOT?.(snap.data, true));
          }
        } else if (stText === 'live' && ctxEvSeq >= maxTmuxEventSeq) {
          pendingExplicitSnap = null;
          window.IMP_CLEAR_EXPLICIT_WIN_GUARD?.();
        }
      }
      if (ctxEvSeq > maxTmuxEventSeq) {
        maxTmuxEventSeq = ctxEvSeq;
        if (ctx?.state && typeof ctx.state === 'object') {
          latestTmuxState = ctx.state as Record<string, unknown>;
        }
        if (Array.isArray(ctx?.events)) {
          latestTmuxEvents = ctx.events;
        }
        if (!hadGuard) window.IMP_CLEAR_EXPLICIT_WIN_GUARD?.();
      }
    }
    if (ctx?.state && typeof ctx.state === 'object' && 'sessions' in ctx.state) {
      latestTmuxState = ctx.state as unknown as Record<string, unknown>;
    }
    if (Array.isArray(ctx?.events)) {
      latestTmuxEvents = ctx.events;
    }
    const isUpdate = Boolean(meta ? meta.isUpdate : body.dataset.impMounted === '1');
    let signal: AbortSignal;
    if (meta?.signal) {
      signal = meta.signal;
    } else {
      const existingAc = bodyAbortControllers.get(body);
      if (isUpdate && existingAc && !existingAc.signal.aborted) {
        signal = existingAc.signal;
      } else {
        if (existingAc) existingAc.abort();
        const nextAc = new AbortController();
        bodyAbortControllers.set(body, nextAc);
        signal = nextAc.signal;
      }
    }

    const prevCleanup = bodyCleanups.get(body);
    if (prevCleanup && (!isUpdate || !body.dataset.preserveDom)) {
      bodyCleanups.delete(body);
      try {
        prevCleanup();
      } catch {
        // Ignore stale widget cleanup failures during re-mount.
      }
    }

    const desc = widgetDescriptors.get(kind);
    if (desc?.preserveDom && !body.dataset.preserveDom) {
      body.dataset.preserveDom = desc.kind;
    }
    if (!body.getAttribute('role')) body.setAttribute('role', 'region');
    const paneEl = body.closest<HTMLElement>('.pane');
    const headlessChrome = paneEl?.dataset.chrome === 'window' || paneEl?.dataset.chrome === 'none';
    const paneTitleEl = headlessChrome
      ? null
      : paneEl?.querySelector<HTMLElement>(':scope > .pane-hdr > .pane-title');
    if (paneTitleEl) {
      if (!paneTitleEl.id) paneTitleEl.id = `imp-pane-title-${pane.id || kind}`;
      setAttrIfChanged(body, 'aria-labelledby', paneTitleEl.id);
    } else {
      if (body.hasAttribute('aria-labelledby')) body.removeAttribute('aria-labelledby');
      if (!body.getAttribute('aria-label')) {
        body.setAttribute('aria-label', desc?.ariaLabel || pane.title || desc?.title || kind);
      }
    }
    if (desc?.minPhoneHeightPx) {
      const slot = body.closest<HTMLElement>('.phone-pane-slot');
      const minH = `${desc.minPhoneHeightPx}px`;
      if (slot && slot.style.getPropertyValue('--imp-phone-min-h') !== minH) {
        slot.style.setProperty('--imp-phone-min-h', minH);
      }
    }

    const enrichedCtx: WidgetMountContext = {
      ...ctx,
      runCmd:
        ctx && typeof ctx.runCmd === 'function'
          ? async (payload: TmuxCmdPayload | string): Promise<void> => {
              if (typeof window.TMUX_RUN_CMD === 'function') {
                await window.TMUX_RUN_CMD(payload);
              } else {
                await ctx.runCmd(payload);
              }
            }
          : ctx?.runCmd,
      viewportMode: currentViewportMode(),
      isUpdate,
      signal,
    };
    const decs = getSortedDecorators(kind);
    let effPane = pane;
    for (const dec of decs) {
      if (typeof dec.beforeRender === 'function') {
        const nextPane = dec.beforeRender(body, effPane, enrichedCtx);
        if (nextPane) effPane = nextPane;
      }
    }

    const res = (rawFn as unknown as (
      b: HTMLElement,
      p: TmuxPane,
      c: WidgetMountContext,
    ) => void | (() => void) | Promise<void>)(body, effPane, enrichedCtx);
    setDatasetIfChanged(body, 'impMounted', '1');

    if (typeof res === 'function') {
      bodyCleanups.set(body, res);
      signal.addEventListener(
        'abort',
        () => {
          if (bodyCleanups.get(body) === res) bodyCleanups.delete(body);
          try {
            res();
          } catch {
            // Ignore cleanup errors on abort.
          }
        },
        { once: true },
      );
      applyWidgetDecoratorsAfterBody(kind, body, effPane, enrichedCtx, decs);
      return;
    }
    if (res && typeof (res as Promise<void>).then === 'function') {
      return (res as Promise<void>).then(() => {
        applyWidgetDecoratorsAfterBody(kind, body, effPane, enrichedCtx, decs);
      });
    }
    applyWidgetDecoratorsAfterBody(kind, body, effPane, enrichedCtx, decs);
  }

  function getWrappedWidget(kind: string, rawFn: TmuxWidgetFn): TmuxWidgetFn {
    let byKind = wrappedWidgetFns.get(rawFn);
    if (!byKind) {
      byKind = new Map<string, TmuxWidgetFn>();
      wrappedWidgetFns.set(rawFn, byKind);
    }
    let wrapped = byKind.get(kind);
    if (!wrapped) {
      wrapped = (body: HTMLElement, pane: TmuxPane, ctx: TmuxWidgetContext) =>
        executeWidget(kind, rawFn, body, pane, ctx);
      byKind.set(kind, wrapped);
    }
    return wrapped;
  }

  window.TMUX_WIDGETS = new Proxy(rawWidgets, {
    get(target, prop, receiver) {
      if (typeof prop === 'string' && typeof target[prop] === 'function') {
        return getWrappedWidget(prop, target[prop]);
      }
      return Reflect.get(target, prop, receiver);
    },
    set(target, prop, value) {
      if (typeof prop === 'string' && typeof value === 'function') {
        target[prop] = value as TmuxWidgetFn;
        return true;
      }
      return Reflect.set(target, prop, value);
    },
    deleteProperty(target, prop) {
      return Reflect.deleteProperty(target, prop);
    },
  });

  function registerWidget(desc: WidgetDescriptor): void {
    if (!desc || !desc.kind || typeof desc.render !== 'function') return;
    widgetDescriptors.set(desc.kind, desc);
    if (desc.splitMenu !== false) {
      ensureSplitKind(desc.kind, desc.title || desc.kind);
    }
    rawWidgets[desc.kind] = desc.render as unknown as TmuxWidgetFn;
  }

  window.IMP_REGISTER_WIDGET = registerWidget;
  window.IMP_REGISTER_DECORATOR = registerDecorator;
  window.IMP_RUN_HEADER_DECORATORS = (
    paneEl: HTMLElement,
    pane: TmuxPane,
    ctx: TmuxWidgetContext,
  ) => {
    const meta =
      window.IMP_CURRENT_MOUNT_META && window.IMP_CURRENT_MOUNT_META.paneId === pane.id
        ? window.IMP_CURRENT_MOUNT_META
        : null;
    const body = paneEl.querySelector<HTMLElement>(':scope > .pane-body');
    const signal =
      meta?.signal || (body ? bodyAbortControllers.get(body)?.signal : undefined) || new AbortController().signal;
    const enrichedCtx: WidgetMountContext = {
      ...ctx,
      viewportMode: currentViewportMode(),
      isUpdate: true,
      signal,
    };
    applyPaneHeaderDecorators(paneEl, pane, enrichedCtx);
  };
  ensureSplitKind('agent-manager', 'Agent Manager');

  function emptyStoreState(): StoreState {
    return {
      agents: [],
      nodes: [],
      edges: [],
      events: [],
      conversation: [],
      models: [],
      skills: [],
      role_skills: [],
      agent_skills: [],
      tags: [],
      node_tags: [],
      plugin_widgets: [],
      plugin_layouts: [],
      plugin_objects: [],
      plugin_statuses: {},
      plugin_host_lock_held: false,
      update_status: null,
      upgrade_enabled: true,
      allow_restart: true,
      hot_reload: true,
      construction_mode: true,
      is_warm_snapshot: true,
    };
  }

  let storeState: StoreState = emptyStoreState();
  let initialBootId: string | null = null;
  let initialUiVersion: string | null = null;
  let hotReload = true;

  const updates = window.IMP_INIT_UPDATES!({
    getStoreState: () => storeState,
    getInitialUiVersion: () => initialUiVersion,
    refreshStoreState: () => refreshStoreState(),
    closeStoreEvents: () => closeStoreEvents(),
    clearWarmStateCache: () => clearWarmStateCache(),
    connectStoreEvents: () => {
      storeEsClosed = false;
      connectStoreEvents();
    },
    api: <T = unknown>(path: string, opts?: ApiRequestOptions) => api<T>(path, opts),
    toast: (text: string, level?: ToastLevel, durationMs?: number) => toast(text, level, durationMs),
  });

  const sandbox = window.IMP_INIT_SANDBOX!({
    getStoreState: () => storeState,
    getHotReload: () => hotReload,
    api: <T = unknown>(path: string, opts?: ApiRequestOptions) => api<T>(path, opts),
    widgetDescriptors,
    ensureSplitKind,
    removeSplitKind,
    triggerHotReload: (msg: string, reloadKey?: string) => updates.triggerHotReload(msg, reloadKey),
    sseRefreshDebounceMs: 120,
  });
  delete window.IMP_INIT_UPDATES;
  delete window.IMP_INIT_SANDBOX;

  const MAX_IMPORT_RETRIES = 4;
  const IMPORT_RETRY_BASE_MS = 200;
  const IMPORT_COOLDOWN_MS = 5_000;
  const IMPORT_READYZ_WAIT_MS = 10_000;
  const moduleResolved = new Map<string, unknown>();
  const moduleInFlight = new Map<string, Promise<unknown>>();
  const moduleRetrySeq = new Map<string, number>();
  const moduleCooldownUntil = new Map<string, { until: number; err: unknown }>();

  function importModule<T = unknown>(url: string): Promise<T> {
    if (moduleResolved.has(url)) {
      return Promise.resolve(moduleResolved.get(url) as T);
    }
    const existing = moduleInFlight.get(url);
    if (existing) return existing as Promise<T>;
    const cd = moduleCooldownUntil.get(url);
    if (cd && Date.now() < cd.until) {
      return Promise.reject(cd.err);
    }
    if (cd) moduleCooldownUntil.delete(url);

    const run = (async (): Promise<T> => {
      let lastErr: unknown;
      for (let attempt = 0; attempt <= MAX_IMPORT_RETRIES; attempt += 1) {
        const seq = moduleRetrySeq.get(url) || 0;
        // Browsers cache a failed dynamic import() in the document module map by exact URL,
        // so retries after a failure must append a distinct query parameter to recover.
        const targetUrl =
          seq === 0 ? url : `${url}${url.includes('?') ? '&' : '?'}_imp_retry=${seq}`;
        try {
          const mod = (await import(targetUrl)) as T;
          moduleResolved.set(url, mod);
          moduleCooldownUntil.delete(url);
          return mod;
        } catch (err) {
          lastErr = err;
          moduleRetrySeq.set(url, seq + 1);
          if (attempt >= MAX_IMPORT_RETRIES) break;
          if (updates.isReloadBusy() && !updates.getPendingFrontendReload()) break;
          const delayMs = IMPORT_RETRY_BASE_MS * Math.pow(2, attempt);
          await new Promise<void>((r) => window.setTimeout(r, delayMs));
          if (updates.isReloadBusy() && !updates.getPendingFrontendReload()) break;
          if (updates.waitForServerReady) {
            const ready = await updates.waitForServerReady(IMPORT_READYZ_WAIT_MS);
            if (!ready) break;
          }
        }
      }
      moduleCooldownUntil.set(url, { until: Date.now() + IMPORT_COOLDOWN_MS, err: lastErr });
      throw lastErr;
    })().finally(() => {
      if (moduleInFlight.get(url) === run) moduleInFlight.delete(url);
    });
    moduleInFlight.set(url, run);
    return run;
  }

  let refreshSeq = 0;
  let storesFilter = 'active';
  let windowsCache: StoreWindowDesc[] = [];

  async function refreshWindowsCache(): Promise<StoreWindowDesc[]> {
    try {
      const q = storesFilter && storesFilter !== 'active' ? `?stores=${encodeURIComponent(storesFilter)}` : '';
      const r = await fetch(`/api/windows${q}`, { cache: 'no-store' });
      if (!r.ok) return windowsCache;
      const d = (await r.json()) as { windows?: StoreWindowDesc[] };
      if (Array.isArray(d.windows)) {
        const prev = JSON.stringify(windowsCache);
        windowsCache = d.windows;
        window.IMP_WINDOWS_CACHE = windowsCache;
        if (JSON.stringify(windowsCache) !== prev && typeof window.TMUX_RERENDER === 'function') {
          window.TMUX_RERENDER();
        }
      }
    } catch {
      // Ignore transient /api/windows errors.
    }
    return windowsCache;
  }
  window.IMP_REFRESH_WINDOWS = refreshWindowsCache;
  window.IMP_WINDOWS_CACHE = windowsCache;

  interface ImpBackApi {
    register: (handler: () => boolean | void | Promise<boolean | void>) => () => void;
    runTop: () => Promise<boolean>;
    hasHandlers: () => boolean;
    notifyChange: () => void;
  }

  interface WindowWithImpBack extends Window {
    IMP_BACK?: ImpBackApi;
  }

  const impBackHandlers: Array<{
    id: number;
    fn: () => boolean | void | Promise<boolean | void>;
  }> = [];
  let nextImpBackId = 1;

  function notifyImpNavChange(): void {
    try {
      window.dispatchEvent(new CustomEvent('imp:nav-change'));
    } catch {
      // Ignore custom event errors in minimal DOM harnesses.
    }
  }

  (window as unknown as WindowWithImpBack).IMP_BACK = {
    register: (handler: () => boolean | void | Promise<boolean | void>): (() => void) => {
      const id = nextImpBackId++;
      impBackHandlers.push({ id, fn: handler });
      notifyImpNavChange();
      return (): void => {
        const idx = impBackHandlers.findIndex((entry) => entry.id === id);
        if (idx >= 0) {
          impBackHandlers.splice(idx, 1);
          notifyImpNavChange();
        }
      };
    },
    runTop: async (): Promise<boolean> => {
      const top = impBackHandlers[impBackHandlers.length - 1];
      if (!top) return false;
      const handled = await top.fn();
      return handled !== false;
    },
    hasHandlers: (): boolean => impBackHandlers.length > 0,
    notifyChange: notifyImpNavChange,
  };

  try {
    const hist = window.history;
    if (hist && typeof hist.replaceState === 'function') {
      const origReplaceState = hist.replaceState.bind(hist);
      hist.replaceState = (data: unknown, unused: string, url?: string | URL | null): void => {
        let nextData = data;
        const cur = hist.state as Record<string, unknown> | null | undefined;
        if (
          (data === null || data === undefined) &&
          cur &&
          typeof cur === 'object' &&
          typeof cur.impNavSession === 'string'
        ) {
          nextData = { ...cur };
        }
        origReplaceState(nextData, unused, url);
      };
    }
  } catch {
    // Ignore history restrictions in non-browser harnesses.
  }

  try {
    const u = new URL(window.location.href);
    if (u.searchParams.has('_r')) {
      u.searchParams.delete('_r');
      const clean =
        u.pathname +
        (u.searchParams.toString() ? '?' + u.searchParams.toString() : '') +
        u.hash;
      window.history.replaceState(null, '', clean || '/');
    }
  } catch {
    // Ignore malformed URL edge cases.
  }

  const DEFAULT_API_TIMEOUT_MS = 10_000;
  const DEFAULT_STATE_TIMEOUT_MS = 8_000;
  const SSE_REFRESH_DEBOUNCE_MS = 120;

  interface WarmStateEnvelope {
    v: number;
    ui_version: string;
    store_id: string;
    store_path: string;
    saved_at: number;
    state: StoreState;
    windows?: StoreWindowDesc[];
  }

  const WARM_STATE_CACHE_PREFIX = 'imp_warm_state_v1:';
  const WARM_STATE_ACTIVE_KEY = 'imp_warm_state_active_v1';
  const WARM_STATE_MAX_AGE_MS = 24 * 60 * 60 * 1000;
  const WARM_STATE_MAX_BYTES = 180_000;

  async function fetchWithTimeout(
    input: RequestInfo | URL,
    init: RequestInit,
    timeoutMs: number,
    externalSignal?: AbortSignal,
    timeoutState?: { timedOut: boolean },
  ): Promise<Response> {
    const useTimeout = timeoutMs > 0 && Number.isFinite(timeoutMs);
    if (!useTimeout && !externalSignal) {
      return fetch(input, init);
    }
    const ac = new AbortController();
    let timerId: number | null = null;
    const onExternalAbort = (): void => ac.abort();
    if (externalSignal) {
      if (externalSignal.aborted) {
        ac.abort();
      } else {
        externalSignal.addEventListener('abort', onExternalAbort, { once: true });
      }
    }
    if (useTimeout) {
      timerId = window.setTimeout(() => {
        if (timeoutState) timeoutState.timedOut = true;
        ac.abort();
      }, timeoutMs);
    }
    try {
      return await fetch(input, { ...init, signal: ac.signal });
    } finally {
      if (timerId !== null) window.clearTimeout(timerId);
      if (externalSignal) externalSignal.removeEventListener('abort', onExternalAbort);
    }
  }

  window.IMP_PLUGIN_BAR_DATA = (): PluginBarState => {
    const pluginWidgets = Array.isArray(storeState?.plugin_widgets) ? storeState.plugin_widgets : [];
    const pluginLayouts = Array.isArray(storeState?.plugin_layouts) ? storeState.plugin_layouts : [];
    const openableWidgets = pluginWidgets.filter(
      (w) => w && w.kind && (w.script_url || w.html_payload_url || w.url),
    );
    const liveLogs = updates.getUpgradeLogs();
    const serverLogs =
      (storeState && storeState.update_status && Array.isArray(storeState.update_status.logs)
        ? storeState.update_status.logs
        : []) || [];
    return {
      pluginLayouts,
      openableWidgets,
      updateStatus: (storeState && storeState.update_status) || null,
      upgradeEnabled: storeState ? storeState.upgrade_enabled !== false : true,
      allowRestart: storeState ? storeState.allow_restart !== false : true,
      upgradeBusy: updates.getUpgradeBusy(),
      upgradeLogs: liveLogs.length > 0 ? liveLogs : serverLogs,
      pendingReloadKey: updates.getPendingFrontendReload()?.key || null,
      pendingReloadSummary: updates.getPendingFrontendReload()?.reason || null,
      bootId: (storeState && storeState.boot_id) || initialBootId || null,
      uiVersion: (storeState && storeState.ui_version) || initialUiVersion || updates.readMetaUiVersion() || null,
      applyLayout: async (id: string) => {
        if (!id) return;
        const r = await api<{ error?: string }>('/api/tmux/layout', { method: 'POST', body: { id } });
        if (r && r.ok && r.data && typeof window.TMUX_APPLY_SNAPSHOT === 'function') {
          window.TMUX_APPLY_SNAPSHOT(r.data, true);
        } else if (r && !r.ok) {
          toast((r.data && r.data.error) || 'Layout switch failed', 'err', 4000);
        }
      },
      openWidget: async (kind: string) => {
        if (!kind || typeof window.TMUX_RUN_CMD !== 'function') return;
        const desc = openableWidgets.find((x) => x.kind === kind);
        await window.TMUX_RUN_CMD({
          cmd: 'split-window',
          target: null,
          dir: 'horizontal',
          ratio: 0.45,
          pane_kind: kind,
          pane_title: (desc && desc.title) || kind,
        });
      },
      clickUpdatePill: updates.clickUpdatePill,
      checkForUpdates: updates.checkForUpdates,
      applyUpgrade: updates.applyUpgrade,
      restartServer: updates.restartServer,
      hotReloadFrontend: updates.hotReloadFrontend,
    };
  };

  interface WarmStateEnvelope {
    v: number;
    ui_version: string;
    store_id: string;
    store_path: string;
    saved_at: number;
    state: StoreState;
    windows?: StoreWindowDesc[];
  }

  function normalizeStoreId(raw: unknown): string {
    return typeof raw === 'string' && raw.trim() ? raw.trim() : 'default';
  }

  function buildWarmStoreKey(storeId?: unknown, storePath?: unknown, filter = storesFilter): string {
    const sid = normalizeStoreId(storeId);
    const sp = typeof storePath === 'string' && storePath.trim() ? storePath.trim() : '';
    const flt = filter && filter.trim() ? filter.trim() : 'active';
    return `${sid}|${sp}|${flt}`;
  }

  function clearWarmStateCache(): void {
    try {
      if (typeof window.localStorage === 'undefined') return;
      const toRemove: string[] = [WARM_STATE_ACTIVE_KEY];
      for (let i = 0; i < window.localStorage.length; i++) {
        const k = window.localStorage.key(i);
        if (k && k.startsWith(WARM_STATE_CACHE_PREFIX)) toRemove.push(k);
      }
      for (const k of toRemove) window.localStorage.removeItem(k);
    } catch {
      // Ignore storage access errors.
    }
  }

  function buildSlimStoreSnapshot(
    next: StoreState,
    nodeCap: number,
    modelCap: number,
    convCap: number,
    bucketCap: number,
  ): StoreState {
    const base = emptyStoreState();
    return {
      ...base,
      store_path: typeof next.store_path === 'string' ? next.store_path : undefined,
      available_stores: Array.isArray(next.available_stores) ? next.available_stores.slice(0, 32) : undefined,
      active_store_id: normalizeStoreId(next.active_store_id),
      mounted_stores: Array.isArray(next.mounted_stores) ? next.mounted_stores.slice(0, 16) : undefined,
      swarm_online: next.swarm_online,
      live_agents: next.live_agents,
      server_now_ms: next.server_now_ms,
      ui_version: typeof next.ui_version === 'string' ? next.ui_version : undefined,
      hot_reload: next.hot_reload,
      upgrade_enabled: next.upgrade_enabled,
      allow_restart: next.allow_restart,
      construction_mode: next.construction_mode,
      update_status: next.update_status || null,
      default_model: next.default_model,
      quota_buckets:
        Array.isArray(next.quota_buckets) && bucketCap > 0
          ? next.quota_buckets.slice(0, bucketCap).map((b) => {
              if (!b || typeof b !== 'object') return b;
              const { meta: _meta, ...rest } = b as QuotaBucketItem & { meta?: unknown };
              return rest as QuotaBucketItem;
            })
          : undefined,
      switch_plan:
        Array.isArray(next.switch_plan) && bucketCap > 0 ? next.switch_plan.slice(0, 32) : undefined,
      usage_summary: next.usage_summary,
      plugins: Array.isArray(next.plugins) ? next.plugins.slice(0, 32) : undefined,
      shortcuts: next.shortcuts,
      commands: next.commands,
      feedback: next.feedback,
      plugin_widgets: Array.isArray(next.plugin_widgets) ? next.plugin_widgets : [],
      plugin_layouts: Array.isArray(next.plugin_layouts) ? next.plugin_layouts : [],
      plugin_objects: Array.isArray(next.plugin_objects)
        ? (() => {
            const perSource = new Map<string, number>();
            const capped: PluginOmniboxObjectView[] = [];
            for (const o of next.plugin_objects) {
              if (!o || typeof o !== 'object') continue;
              const k = `${o.plugin || ''}:${o.source_id || ''}`;
              const n = perSource.get(k) || 0;
              if (n >= 24) continue;
              perSource.set(k, n + 1);
              capped.push(o);
              if (capped.length >= 240) break;
            }
            return capped;
          })()
        : [],
      plugin_statuses: next.plugin_statuses || {},
      plugin_host_lock_held: Boolean(next.plugin_host_lock_held),
      agents: Array.isArray(next.agents) ? next.agents.slice(0, 64) : [],
      nodes: Array.isArray(next.nodes) && nodeCap > 0 ? next.nodes.slice(0, nodeCap) : [],
      conversation:
        Array.isArray(next.conversation) && convCap > 0 ? next.conversation.slice(-convCap) : [],
      models:
        Array.isArray(next.models) && modelCap > 0
          ? next.models.slice(0, modelCap).map((m) => {
              if (!m || typeof m !== 'object') return m;
              const obj = { ...(m as Record<string, unknown>) };
              delete obj.source_links;
              delete obj.aggregate_samples;
              delete obj.endpoints;
              return obj;
            })
          : [],
      tags: Array.isArray(next.tags) ? next.tags.slice(0, 150) : [],
      windows: Array.isArray(next.windows) ? next.windows.slice(0, 64) : undefined,
      is_warm_snapshot: true,
    };
  }

  let warmPersistTimer: number | null = null;
  let warmPersistPending: StoreState | null = null;

  function schedulePersistWarmStateShell(next: StoreState): void {
    warmPersistPending = next;
    if (warmPersistTimer !== null) return;
    const run = (): void => {
      warmPersistTimer = null;
      const pending = warmPersistPending;
      warmPersistPending = null;
      if (pending) persistWarmStateShell(pending);
    };
    const ric = (window as unknown as { requestIdleCallback?: (cb: () => void, opts?: { timeout: number }) => number }).requestIdleCallback;
    if (typeof ric === 'function') {
      warmPersistTimer = ric(run, { timeout: 250 });
    } else {
      warmPersistTimer = window.setTimeout(run, 120);
    }
  }

  function persistWarmStateShell(next: StoreState): void {
    try {
      if (typeof window.localStorage === 'undefined' || !next || typeof next !== 'object') return;
      const storeId = normalizeStoreId(next.active_store_id);
      const storePath = typeof next.store_path === 'string' ? next.store_path : '';
      const uiVersion = (typeof next.ui_version === 'string' && next.ui_version.trim()) || updates.readMetaUiVersion();
      const storeKey = buildWarmStoreKey(storeId, storePath, storesFilter);
      const savedAt = Date.now();
      const windows = Array.isArray(windowsCache) ? windowsCache.slice(0, 64) : undefined;
      const caps: Array<[number, number, number, number]> = [
        [60, 100, 30, 64],
        [20, 40, 10, 32],
        [0, 0, 0, 0],
      ];
      for (const [nCap, mCap, cCap, bCap] of caps) {
        const envelope: WarmStateEnvelope = {
          v: 1,
          ui_version: uiVersion,
          store_id: storeId,
          store_path: storePath,
          saved_at: savedAt,
          state: buildSlimStoreSnapshot(next, nCap, mCap, cCap, bCap),
          ...(windows ? { windows } : {}),
        };
        const raw = JSON.stringify(envelope);
        if (raw.length <= WARM_STATE_MAX_BYTES) {
          window.localStorage.setItem(`${WARM_STATE_CACHE_PREFIX}${storeKey}`, raw);
          window.localStorage.setItem(WARM_STATE_ACTIVE_KEY, storeKey);
          return;
        }
      }
    } catch {
      // Strictly non-blocking: ignore quota or storage access errors.
    }
  }

  function isValidStoreArrays(s: Record<string, unknown>): boolean {
    return 'agents,nodes,edges,events,conversation,models,skills,role_skills,agent_skills,tags,node_tags,plugin_widgets,plugin_layouts,plugin_objects'
      .split(',')
      .every((k) => s[k] === undefined || Array.isArray(s[k]));
  }

  function validateWarmStateEnvelope(
    raw: string | null,
    expectedUiVersion: string,
  ): { state: StoreState; windows?: StoreWindowDesc[] } | null {
    if (!raw) return null;
    let parsed: unknown;
    try {
      parsed = JSON.parse(raw);
    } catch {
      return null;
    }
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return null;
    const env = parsed as Record<string, unknown>;
    if (env.v !== 1) return null;
    const savedAt = env.saved_at;
    const now = Date.now();
    if (
      typeof savedAt !== 'number' ||
      !Number.isFinite(savedAt) ||
      now - savedAt > WARM_STATE_MAX_AGE_MS ||
      savedAt > now + 60_000
    ) {
      return null;
    }
    const cachedVer = typeof env.ui_version === 'string' ? env.ui_version.trim() : '';
    if (expectedUiVersion && cachedVer !== expectedUiVersion) return null;
    if (!env.state || typeof env.state !== 'object' || Array.isArray(env.state)) return null;
    const stObj = env.state as Record<string, unknown>;
    if (!isValidStoreArrays(stObj)) return null;
    if (stObj.active_store_id !== undefined && typeof stObj.active_store_id !== 'string') {
      return null;
    }
    const envId = typeof env.store_id === 'string' ? env.store_id.trim() : '';
    const stId = typeof stObj.active_store_id === 'string' ? stObj.active_store_id.trim() : '';
    if (envId && stId && envId !== stId) return null;
    const stateStoreId = stId || envId || 'default';
    const merged: StoreState = {
      ...emptyStoreState(),
      ...(stObj as Partial<StoreState>),
      active_store_id: stateStoreId,
    };
    const windows = Array.isArray(env.windows) ? (env.windows as StoreWindowDesc[]) : undefined;
    return { state: merged, windows };
  }

  function syncConstructionModeToComponents(): void {
    if (typeof storeState.construction_mode === 'boolean') {
      window.IMP_COMPONENTS?.construction?.syncFromConfig(storeState.construction_mode);
    }
  }
  window.addEventListener('imp-components-ready', syncConstructionModeToComponents);

  let lastLiveStateJson = '';
  const lastLiveSliceJson = new Map<string, string>();
  const STRUCTURAL_SLICE_KEYS = [
    'agents',
    'nodes',
    'edges',
    'events',
    'conversation',
    'models',
    'quota_buckets',
    'slot_rollups',
    'endpoint_rollups',
    'switch_plan',
    'usage_summary',
    'mine_usage_summary',
    'tags',
    'node_tags',
    'skills',
    'role_skills',
    'agent_skills',
    'plugins',
    'plugin_widgets',
    'plugin_layouts',
    'plugin_objects',
    'mounted_stores',
    'available_stores',
    'commands',
    'shortcuts',
    'diagnostics',
    'usage_backfill',
  ] as const;

  function isInternalUiTmuxStateEvent(ev: unknown): boolean {
    if (!ev || typeof ev !== 'object') return false;
    const rec = ev as Record<string, unknown>;
    if (rec.target === 'ui_tmux_state_default') return true;
    const payload = rec.payload;
    if (payload && typeof payload === 'object') {
      const p = payload as Record<string, unknown>;
      if (p.kind === 'ui_tmux_state' || p.id === 'ui_tmux_state_default') return true;
    }
    return false;
  }

  function sanitizeStoreEvents(events: unknown): unknown {
    if (!Array.isArray(events)) return events;
    let filtered: unknown[] | null = null;
    for (let i = 0; i < events.length; i += 1) {
      if (isInternalUiTmuxStateEvent(events[i])) {
        if (!filtered) filtered = events.slice(0, i);
      } else if (filtered) {
        filtered.push(events[i]);
      }
    }
    return filtered ?? events;
  }

  function stripVolatileAgentFields(agents: unknown): unknown {
    if (!Array.isArray(agents)) return agents;
    return agents.map((a) => {
      if (!a || typeof a !== 'object' || !('last_seen_age_secs' in (a as Record<string, unknown>))) {
        return a;
      }
      const { last_seen_age_secs: _age, ...rest } = a as Record<string, unknown>;
      return rest;
    });
  }

  function serializeStateSlice(key: string, value: unknown, preStrippedAgents?: unknown): string {
    if (key === 'agents') return JSON.stringify(preStrippedAgents ?? stripVolatileAgentFields(value));
    return JSON.stringify(value);
  }

  function reuseUnchangedSlices(
    prev: StoreState,
    next: StoreState,
    preStrippedAgents?: unknown,
  ): StoreState {
    const out: Record<string, unknown> = { ...next };
    const prevRec: Record<string, unknown> = prev as unknown as Record<string, unknown>;
    for (const key of STRUCTURAL_SLICE_KEYS) {
      if (!(key in out)) {
        lastLiveSliceJson.delete(key);
        continue;
      }
      const serialized = serializeStateSlice(
        key,
        out[key],
        key === 'agents' ? preStrippedAgents : undefined,
      );
      if (serialized === lastLiveSliceJson.get(key) && prevRec[key] !== undefined) {
        out[key] = prevRec[key];
      } else {
        lastLiveSliceJson.set(key, serialized);
      }
    }
    return out as unknown as StoreState;
  }

  function applyStoreStateSnapshot(next: StoreState, fromLive: boolean, force = false): void {
    const cleanNext =
      Array.isArray(next.events)
        ? ({ ...next, events: sanitizeStoreEvents(next.events) } as StoreState)
        : next;
    let strippedAgents: unknown;
    if (fromLive) {
      strippedAgents = stripVolatileAgentFields(cleanNext.agents);
      const raw = JSON.stringify({
        ...cleanNext,
        agents: strippedAgents,
        server_now_ms: 0,
      });
      if (!force && raw === lastLiveStateJson) return;
      lastLiveStateJson = raw;
    }
    const merged = fromLive ? reuseUnchangedSlices(storeState, cleanNext, strippedAgents) : cleanNext;
    storeState = fromLive
      ? { ...merged, is_warm_snapshot: false }
      : { ...merged, is_warm_snapshot: true };
    if (typeof storeState.hot_reload === 'boolean') {
      hotReload = storeState.hot_reload;
    }
    syncConstructionModeToComponents();
    if (storeState.shortcuts && window.IMP_SHORTCUTS) {
      window.IMP_SHORTCUTS.set(storeState.shortcuts);
    }
    if (fromLive) {
      const uiChanged = Boolean(
        initialUiVersion && storeState.ui_version && storeState.ui_version !== initialUiVersion,
      );
      if (!initialUiVersion && storeState.ui_version) {
        initialUiVersion = storeState.ui_version;
      }
      const bootChanged = Boolean(
        initialBootId && storeState.boot_id && storeState.boot_id !== initialBootId,
      );
      if (initialBootId === null && storeState.boot_id) {
        initialBootId = storeState.boot_id;
      }
      if (uiChanged || ((hotReload || updates.getPendingUpgradeReload()) && bootChanged)) {
        updates.setUpgradeBusy(false);
        updates.triggerHotReload(
          'Updated — reloading...',
          updates.formatReloadKey(storeState.ui_version, storeState.boot_id),
        );
      }
      schedulePersistWarmStateShell(next);
    }
    updates.renderUpdatePill();
    sandbox.syncPluginWidgetsAndLayouts();
    window.IMP_MODEL_PICKER?.refresh();
    window.dispatchEvent(new CustomEvent('imp-store-state'));
    document.dispatchEvent(new CustomEvent('imp:state'));
    if (typeof window.TMUX_RERENDER === 'function') window.TMUX_RERENDER();
  }

  function hydrateWarmStateShell(): boolean {
    try {
      if (typeof window.localStorage === 'undefined') return false;
      const activeKey = window.localStorage.getItem(WARM_STATE_ACTIVE_KEY) || 'default||active';
      const storageKey = `${WARM_STATE_CACHE_PREFIX}${activeKey}`;
      const raw = window.localStorage.getItem(storageKey);
      if (!raw) return false;
      const hydrated = validateWarmStateEnvelope(raw, updates.readMetaUiVersion());
      if (!hydrated) {
        window.localStorage.removeItem(storageKey);
        return false;
      }
      if (hydrated.windows && hydrated.windows.length && !windowsCache.length) {
        windowsCache = hydrated.windows;
        window.IMP_WINDOWS_CACHE = windowsCache;
      }
      applyStoreStateSnapshot(hydrated.state, false);
      return true;
    } catch {
      return false;
    }
  }

  let inFlightRefresh: Promise<void> | null = null;
  let queuedRefresh = false;
  let forceRefresh = false;
  let refreshDebounceTimer: number | null = null;
  const refreshWaiters: Array<() => void> = [];

  function flushRefreshWaiters(): void {
    for (const resolve of refreshWaiters.splice(0)) resolve();
  }

  async function runRefreshLoop(initialForce: boolean): Promise<void> {
    let nextForce = initialForce;
    try {
      do {
        const force = nextForce || forceRefresh;
        queuedRefresh = forceRefresh = nextForce = false;
        const seq = ++refreshSeq;
        try {
          const r = await fetchWithTimeout('/api/state', { cache: 'no-store' }, DEFAULT_STATE_TIMEOUT_MS);
          if (r.status === 401) {
            location.reload();
            return;
          }
          if (r.ok) {
            const next = (await r.json()) as StoreState;
            if (seq === refreshSeq) applyStoreStateSnapshot(next, true, force);
          }
        } catch {
          // Ignore transient network poll errors.
        }
      } while (queuedRefresh);
    } finally {
      inFlightRefresh = null;
      flushRefreshWaiters();
    }
  }

  function startRefresh(force: boolean): Promise<void> {
    if (inFlightRefresh) {
      queuedRefresh = true;
      if (force) forceRefresh = true;
      return new Promise<void>((r) => refreshWaiters.push(r));
    }
    inFlightRefresh = runRefreshLoop(force);
    return inFlightRefresh;
  }

  function refreshStoreState(): Promise<void> {
    if (refreshDebounceTimer !== null) {
      window.clearTimeout(refreshDebounceTimer);
      refreshDebounceTimer = null;
    }
    return startRefresh(true);
  }

  function scheduleRefreshStoreState(delayMs = SSE_REFRESH_DEBOUNCE_MS): void {
    if (refreshDebounceTimer !== null) window.clearTimeout(refreshDebounceTimer);
    refreshDebounceTimer = window.setTimeout(() => {
      refreshDebounceTimer = null;
      void startRefresh(false);
    }, delayMs);
  }

  function el<K extends keyof HTMLElementTagNameMap>(
    tag: K,
    attrs: Record<string, string> = {},
    ...children: Array<Node | string | null | undefined>
  ): HTMLElementTagNameMap[K] {
    const node = document.createElement(tag);
    for (const [k, v] of Object.entries(attrs || {})) {
      if (k === 'style') node.setAttribute('style', v);
      else if (k === 'class') node.className = v;
      else node.setAttribute(k, v);
    }
    for (const c of children) {
      if (c == null) continue;
      node.appendChild(typeof c === 'string' ? document.createTextNode(c) : c);
    }
    return node;
  }

  async function api<T = Record<string, unknown>>(
    path: string,
    opts: ApiRequestOptions = {},
  ): Promise<ApiResponse<T>> {
    const method = opts.method || (opts.body !== undefined ? 'POST' : 'GET');
    const headers: Record<string, string> = {};
    const init: RequestInit = { method, headers };
    if (opts.body !== undefined) {
      headers['Content-Type'] = 'application/json';
      init.body = JSON.stringify(opts.body);
    }
    const timeoutMs =
      opts.timeoutMs === undefined ? DEFAULT_API_TIMEOUT_MS : Number(opts.timeoutMs);
    const timeoutState = { timedOut: false };
    let r: Response;
    try {
      r = await fetchWithTimeout(path, init, timeoutMs, opts.signal, timeoutState);
    } catch (err) {
      if (timeoutState.timedOut && !(opts.signal && opts.signal.aborted)) {
        return { ok: false, status: 408, data: { error: 'Request timed out' } as T };
      }
      const msg =
        opts.signal && opts.signal.aborted
          ? 'Request cancelled'
          : err instanceof Error && err.message
            ? err.message
            : 'Network request failed';
      return { ok: false, status: 0, data: { error: msg } as T };
    }
    let data: T = {} as T;
    let rawText = '';
    try {
      rawText = await r.text();
      if (rawText) {
        data = JSON.parse(rawText) as T;
      }
    } catch {
      if (!r.ok) {
        const trimmed = rawText.trim();
        data = {
          error: trimmed || `HTTP ${r.status}${r.statusText ? ` ${r.statusText}` : ''}`,
        } as T;
      }
    }
    if (!r.ok && (!data || typeof data !== 'object' || !('error' in data) || !(data as Record<string, unknown>).error)) {
      data = {
        ...(data && typeof data === 'object' ? data : {}),
        error: `HTTP ${r.status}${r.statusText ? ` ${r.statusText}` : ''}`,
      } as T;
    }
    if (r.ok && method !== 'GET' && !shouldSkipStateRefresh(path, opts)) {
      const cleanPath = path.split(/[?#]/, 1)[0];
      if (cleanPath === '/api/windows' || cleanPath.startsWith('/api/windows/')) {
        void refreshWindowsCache();
      }
      if (opts.refreshScope === 'windows') {
        void refreshWindowsCache();
      } else {
        scheduleRefreshStoreState(SSE_REFRESH_DEBOUNCE_MS);
      }
    }
    return { ok: r.ok, status: r.status, data };
  }

  function shouldSkipStateRefresh(path: string, opts: ApiRequestOptions): boolean {
    if (opts.skipStateRefresh === true || opts.refreshScope === 'none') return true;
    const cleanPath = path.split(/[?#]/, 1)[0];
    if (
      cleanPath === '/api/windows/activate' ||
      /^\/api\/windows\/[^/]+\/activate$/.test(cleanPath) ||
      cleanPath === '/api/tmux/layout' ||
      cleanPath.startsWith('/api/tmux/') ||
      cleanPath.startsWith('/tmux/') ||
      /^\/api\/plugins\/widgets\/[^/]+\/[^/]+\/(action|store)$/.test(cleanPath)
    ) {
      return true;
    }
    if (
      cleanPath === '/api/config' &&
      opts.body &&
      typeof opts.body === 'object' &&
      (opts.body as { validate_only?: unknown }).validate_only === true
    ) {
      return true;
    }
    return false;
  }

  function agentRole(a: AgentSummary | Record<string, unknown> | null | undefined): string {
    const hs = a && Array.isArray(a.handles) ? a.handles : [];
    for (const h of hs) {
      const s = String(h || '');
      if (s.startsWith('role:') && s.length > 5) return s.slice(5);
    }
    return '';
  }

  function relTime(ms: number | null | undefined): string {
    if (!ms) return 'never';
    const s = Math.max(0, Math.round((Date.now() - Number(ms)) / 1000));
    return s < 60 ? `${s}s ago` : `${Math.round(s / 60)}m ago`;
  }

  function toast(text: string, level: ToastLevel = 'info', durationMs = 3500): void {
    if (window.IMP_COMPONENTS && window.IMP_COMPONENTS.showToast) {
      window.IMP_COMPONENTS.showToast(text, level, durationMs);
    } else if (typeof window.TMUX_TOAST === 'function') {
      window.TMUX_TOAST(text, level, durationMs);
    }
  }

  async function tmuxCmd(body: TmuxCmdPayload | string): Promise<Response> {
    return fetch(`${window.TMUX_BASE || ''}/api/cmd`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(typeof body === 'string' ? { cmd: body } : body),
    });
  }

  async function runOrCmd(body: TmuxCmdPayload | string): Promise<void | Response> {
    if (typeof window.TMUX_RUN_CMD === 'function') {
      await window.TMUX_RUN_CMD(body);
      return;
    }
    return tmuxCmd(body);
  }

  async function tmuxEmit(
    kind: string,
    payload: Record<string, unknown> = {},
    priority = 10,
  ): Promise<void> {
    await fetch(`${window.TMUX_BASE || ''}/api/event`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ kind, payload, priority }),
    });
  }

  function formatSyncTimestampPt(tsMs?: unknown): string {
    const rawNum = Number(tsMs);
    const ms = Number.isFinite(rawNum) && rawNum > 0
      ? (rawNum < 1e11 ? rawNum * 1000 : rawNum)
      : (typeof storeState?.server_now_ms === 'number' && storeState.server_now_ms > 0
          ? storeState.server_now_ms
          : Date.now());
    try {
      const hhmm = new Intl.DateTimeFormat('en-US', {
        timeZone: 'America/Los_Angeles',
        hour: '2-digit',
        minute: '2-digit',
        hour12: false,
      }).format(new Date(ms));
      return `Live · Synced ${hhmm} PT`;
    } catch {
      const d = new Date(ms);
      const hh = String(d.getHours()).padStart(2, '0');
      const mm = String(d.getMinutes()).padStart(2, '0');
      return `Live · Synced ${hh}:${mm} PT`;
    }
  }

  function formatEventSummary(
    ev: { seq?: unknown; kind?: unknown; payload?: unknown; ts?: unknown } | null | undefined,
  ): string {
    if (!ev || typeof ev !== 'object') return '';
    return formatSyncTimestampPt(ev.ts);
  }

  function syncFooterStatusAttrs(): void {
    const footer = document.querySelector<HTMLElement>('.app > footer');
    if (!footer) return;
    const stText = (document.getElementById('statusText')?.textContent || '').trim();
    const errText = (document.getElementById('errorText')?.textContent || '').trim();
    const conn = stText === 'live' ? 'live' : stText === 'connecting...' ? 'connecting' : 'reconnecting';
    footer.dataset.impConn = conn;
    if (errText) footer.dataset.impHasError = '1';
    else delete footer.dataset.impHasError;
    const syncText = (document.getElementById('lastEventText')?.textContent || '').trim();
    window.dispatchEvent(new CustomEvent('imp-sync-status', { detail: { conn, error: errText, syncText } }));
  }

  let formattingLastEvent = false;
  function formatLastEventNode(elNode: HTMLElement | null): void {
    if (!elNode || formattingLastEvent) return;
    const raw = (elNode.textContent || '').trim();
    if (!raw) {
      elNode.title = '';
      if (storeState) {
        formattingLastEvent = true;
        try {
          elNode.textContent = formatSyncTimestampPt(storeState.server_now_ms);
        } finally {
          formattingLastEvent = false;
        }
      }
      syncFooterStatusAttrs();
      return;
    }
    if (raw.startsWith('Live · Synced')) {
      syncFooterStatusAttrs();
      return;
    }
    const match = /^#(\d+)\s+([^\s]+)(?:\s+(\{.*\}))?$/.exec(raw);
    if (!match) return;
    let payload: Record<string, unknown> | null = null;
    if (match[3]) {
      try {
        payload = JSON.parse(match[3]) as Record<string, unknown>;
      } catch {
        payload = null;
      }
    }
    const formatted = formatEventSummary({
      seq: Number(match[1]),
      kind: match[2],
      payload,
    });
    if (!formatted || formatted === raw) return;
    formattingLastEvent = true;
    try {
      elNode.title = raw;
      elNode.textContent = formatted;
    } finally {
      formattingLastEvent = false;
    }
    syncFooterStatusAttrs();
  }

  function syncLastEventText(events?: unknown[]): void {
    const elNode = document.getElementById('lastEventText');
    if (!elNode) return;
    if (Array.isArray(events) && events.length) {
      const last = events[events.length - 1] as { seq?: unknown; kind?: unknown; payload?: unknown; ts?: unknown };
      const formatted = formatEventSummary(last);
      if (formatted) {
        formattingLastEvent = true;
        try {
          elNode.title = `#${last?.seq ?? ''} ${last?.kind ?? ''} ${JSON.stringify(last?.payload ?? {})}`.trim();
          elNode.textContent = formatted;
        } finally {
          formattingLastEvent = false;
        }
        syncFooterStatusAttrs();
        return;
      }
    }
    formatLastEventNode(elNode);
  }
  window.IMP_SYNC_LAST_EVENT_TEXT = syncLastEventText;

  const lastEventEl = document.getElementById('lastEventText');
  if (lastEventEl && typeof MutationObserver === 'function') {
    new MutationObserver(() => formatLastEventNode(lastEventEl)).observe(lastEventEl, {
      characterData: true,
      childList: true,
      subtree: true,
    });
    formatLastEventNode(lastEventEl);
  }
  const statusEl = document.getElementById('statusText');
  const errorEl = document.getElementById('errorText');
  if (typeof MutationObserver === 'function') {
    if (statusEl) {
      new MutationObserver(() => syncFooterStatusAttrs()).observe(statusEl, {
        characterData: true,
        childList: true,
        subtree: true,
      });
    }
    if (errorEl) {
      new MutationObserver(() => syncFooterStatusAttrs()).observe(errorEl, {
        characterData: true,
        childList: true,
        subtree: true,
      });
    }
  }
  syncFooterStatusAttrs();

  window.IMP = {
    state: () => storeState,
    refresh: refreshStoreState,
    api,
    el,
    agentRole,
    relTime,
    toast,
    popup: (
      kind: string,
      title: string,
      spec: Record<string, unknown> | null = null,
      opts?: ShellOverlayOpenOptions,
    ) => {
      const mode: ShellOverlayMode = opts?.mode || 'modal';
      const floatingSpec: Record<string, unknown> = {
        kind,
        title,
        spec: spec || {},
        dock: mode === 'drawer' || mode === 'sheet' ? mode : 'modal',
        mode,
      };
      if (opts?.side) floatingSpec.side = opts.side;
      if (opts?.width) floatingSpec.width = opts.width;
      if (opts?.height) floatingSpec.height = opts.height;
      if (typeof opts?.mobileSheet === 'boolean') floatingSpec.mobileSheet = opts.mobileSheet;
      if (typeof opts?.allowSplit === 'boolean') floatingSpec.allowSplit = opts.allowSplit;
      if (typeof document !== 'undefined') {
        document
          .querySelectorAll<HTMLElement>(
            '#floatingLayer .tmux-floating-widget[data-widget-kind="popup"]',
          )
          .forEach((hostEl) => {
            delete hostEl.dataset.popupClosing;
            hostEl.dataset.popupSeq = String((Number(hostEl.dataset.popupSeq || '0') || 0) + 1);
          });
      }
      return runOrCmd({
        cmd: 'display-floating',
        id: opts?.id || 'popup',
        kind: 'popup',
        title,
        spec: floatingSpec,
      });
    },
    drawer: (
      kind: string,
      title: string,
      spec: Record<string, unknown> | null = null,
      opts?: Omit<ShellOverlayOpenOptions, 'mode'>,
    ) => {
      if (window.IMP_OVERLAY) {
        return window.IMP_OVERLAY.openDrawer({ ...(opts || {}), kind, title, spec: spec || {} });
      }
      window.dispatchEvent(
        new CustomEvent('imp:shell-overlay', {
          detail: { ...(opts || {}), action: 'drawer', kind, title, spec: spec || {} },
        }),
      );
      return opts?.id || '';
    },
    sheet: (
      kind: string,
      title: string,
      spec: Record<string, unknown> | null = null,
      opts?: Omit<ShellOverlayOpenOptions, 'mode'>,
    ) => {
      if (window.IMP_OVERLAY) {
        return window.IMP_OVERLAY.openSheet({ ...(opts || {}), kind, title, spec: spec || {} });
      }
      window.dispatchEvent(
        new CustomEvent('imp:shell-overlay', {
          detail: { ...(opts || {}), action: 'sheet', kind, title, spec: spec || {} },
        }),
      );
      return opts?.id || '';
    },
    popoutPane: (
      paneId?: string | null,
      opts?: Omit<ShellOverlayOpenOptions, 'sourcePaneId'>,
    ) => {
      if (window.IMP_OVERLAY) {
        return window.IMP_OVERLAY.popoutPane(paneId, opts);
      }
      window.dispatchEvent(
        new CustomEvent('imp:pane-popout', {
          detail: { ...(opts || {}), paneId },
        }),
      );
      return null;
    },
    closeOverlay: (id?: string) => (window.IMP_OVERLAY ? window.IMP_OVERLAY.close(id) : false),
    closePopup: async () => {
      await runOrCmd({ cmd: 'close-floating', target: 'popup' });
      await runOrCmd({ cmd: 'close-popup' });
    },
    storesFilter: () => storesFilter,
    setStoresFilter: async (filter: string) => {
      storesFilter = filter || 'active';
      await refreshStoreState();
    },
    runCmd: runOrCmd,
    emit: tmuxEmit,
    extractPanes: extractWindowPanes,
    ui: () => window.IMP_COMPONENTS || {},
    uploadBlob: async (att: ComposerPendingAttachment) => {
      const q = new URLSearchParams({ filename: att.name });
      const res = await fetch(`/api/blobs?${q.toString()}`, {
        method: 'POST',
        headers: { 'Content-Type': att.mimeType || 'application/octet-stream' },
        body: att.file,
      });
      let data: Partial<SlackAttachment> & { error?: string } = {};
      try {
        data = (await res.json()) as Partial<SlackAttachment> & { error?: string };
      } catch {
        // Ignore parse error.
      }
      if (!res.ok || !data.url || !data.id) {
        return { ok: false as const, error: data.error || `Failed to upload ${att.name} (${res.status})` };
      }
      return {
        ok: true as const,
        item: {
          id: data.id,
          url: data.url,
          filename: data.filename || att.name,
          mime_type: data.mime_type || att.mimeType,
          size_bytes: data.size_bytes ?? att.size,
          is_image: Boolean(data.is_image),
        },
      };
    },
    registerWidget,
    registerDecorator,
    ensureSplitKind,
    formatEventSummary,
    importModule,
  };

  let sawInitialSseReady = false;

  initialUiVersion = updates.readMetaUiVersion() || null;
  hydrateWarmStateShell();
  void refreshStoreState();
  void refreshWindowsCache();
  let storeEs: EventSource | null = null;
  let storeEsTimer: number | null = null;
  let storeEsAttempt = 0;
  let storeEsClosed = false;

  function closeStoreEvents(): void {
    storeEsClosed = true;
    if (storeEsTimer !== null) {
      window.clearTimeout(storeEsTimer);
      storeEsTimer = null;
    }
    if (storeEs) {
      try {
        storeEs.close();
      } catch {
        // Ignore EventSource close errors on unload/reload.
      }
      storeEs = null;
    }
  }

  async function checkAuthRequiredReload(): Promise<boolean> {
    try {
      const r = await fetch('/api/auth/status', { cache: 'no-store' });
      if (r.ok) {
        const d = (await r.json()) as { auth_required?: boolean; authenticated?: boolean };
        if (d.auth_required && !d.authenticated) {
          location.reload();
          return true;
        }
      }
    } catch {
      // Network offline / server restarting; fall through to backoff reconnect.
    }
    return false;
  }

  function scheduleStoreEventsReconnect(): void {
    if (storeEsClosed || storeEsTimer !== null || updates.isReloadBusy()) return;
    const delayMs = Math.min(15000, 1000 * Math.pow(2, storeEsAttempt++));
    storeEsTimer = window.setTimeout(() => {
      storeEsTimer = null;
      connectStoreEvents();
    }, delayMs);
  }

  let uiConstructReady = false;
  const pendingUiConstructEvents: Array<Record<string, unknown>> = [];
  function dispatchUiConstructEvent(detail: Record<string, unknown>): void {
    if (!uiConstructReady) {
      pendingUiConstructEvents.push(detail);
      return;
    }
    window.dispatchEvent(new CustomEvent('imp-ui-construct', { detail }));
  }

  let storeEsGen = 0;
  function connectStoreEvents(): void {
    if (storeEsClosed || updates.isReloadBusy()) return;
    const gen = ++storeEsGen;
    if (storeEsTimer !== null) { window.clearTimeout(storeEsTimer); storeEsTimer = null; }
    if (storeEs) { try { storeEs.close(); } catch {} storeEs = null; }
    const u = '/core/sse_mux/index.js';
    const postPresence = (p: Record<string, unknown>, k: boolean) => {
      void fetch('/api/presence', { method: 'POST', credentials: 'same-origin', keepalive: k, headers: { 'content-type': 'application/json' }, body: JSON.stringify(p) }).catch(() => {});
    };
    void (import(u) as Promise<{ openMuxEventSource: (o: unknown) => EventSource }>)
      .then((m) => { if (gen === storeEsGen && !storeEsClosed && !updates.isReloadBusy()) attachStoreEvents(m.openMuxEventSource({ disableSharedWorker: !!window.IMP_DISABLE_SHARED_WORKER, postPresence, onStatus: (st: NonNullable<Window['IMP_SSE_MUX']>) => { window.IMP_SSE_MUX = st; } })); })
      .catch(() => { if (gen === storeEsGen && !storeEsClosed && !updates.isReloadBusy()) attachStoreEvents(new EventSource('/api/events')); });
  }

  function attachStoreEvents(es: EventSource): void {
    if (storeEs) { try { storeEs.close(); } catch {} }
    storeEs = es;
    es.onerror = () => {
      if (storeEs !== es || storeEsClosed || updates.isReloadBusy()) return;
      if (es.readyState === EventSource.CLOSED) {
        try { es.close(); } catch {}
        storeEs = null;
        void checkAuthRequiredReload().then((r) => { if (!r && !storeEs && !storeEsClosed) scheduleStoreEventsReconnect(); });
      }
    };
    es.addEventListener('resync', () => {
      if (storeEs === es) scheduleRefreshStoreState(0);
    });
    es.addEventListener('ready', (e: MessageEvent<string>) => {
      if (storeEs !== es) return;
      storeEsAttempt = 0;
      let d: {
        hot_reload?: boolean;
        upgrade_enabled?: boolean;
        allow_restart?: boolean;
        construction_mode?: boolean;
        update_status?: UpdateStatus | null;
        boot_id?: string | null;
        ui_version?: string | null;
        plugin_statuses?: Record<string, PluginRuntimeStatus>;
        plugin_host_lock_held?: boolean;
      } = {};
      try {
        d = JSON.parse(e.data || '{}') as typeof d;
      } catch {
        // Ignore malformed ready payload.
      }
      if (typeof d.hot_reload === 'boolean') hotReload = d.hot_reload;
      if (typeof d.upgrade_enabled === 'boolean') storeState.upgrade_enabled = d.upgrade_enabled;
      if (typeof d.allow_restart === 'boolean') storeState.allow_restart = d.allow_restart;
      if (typeof d.construction_mode === 'boolean') {
        storeState.construction_mode = d.construction_mode;
        syncConstructionModeToComponents();
      }
      if (d.plugin_statuses) storeState.plugin_statuses = d.plugin_statuses;
      if (typeof d.plugin_host_lock_held === 'boolean') {
        storeState.plugin_host_lock_held = d.plugin_host_lock_held;
      }
      if (d.update_status) {
        storeState.update_status = d.update_status;
        updates.syncFromServerStatus(d.update_status);
        updates.renderUpdatePill();
        window.dispatchEvent(new CustomEvent('imp-update-status', { detail: d.update_status }));
      }
      const uiChanged = Boolean(
        initialUiVersion && d.ui_version && d.ui_version !== initialUiVersion,
      );
      const isFirstReady = !sawInitialSseReady;
      sawInitialSseReady = true;
      const bootChanged = Boolean(
        initialBootId && d.boot_id && d.boot_id !== initialBootId,
      );
      if (initialBootId === null && d.boot_id) {
        initialBootId = d.boot_id;
      }
      if (!initialUiVersion && d.ui_version) {
        initialUiVersion = d.ui_version;
      }
      if (uiChanged || ((hotReload || updates.getPendingUpgradeReload()) && bootChanged)) {
        updates.setUpgradeBusy(false);
        updates.triggerHotReload('Updated — reloading...', updates.formatReloadKey(d.ui_version, d.boot_id));
        return;
      }
      if (isFirstReady) return;
      moduleCooldownUntil.clear();
      window.dispatchEvent(new CustomEvent('imp-server-ready'));
      void refreshStoreState();
      if (typeof window.TMUX_TRACE_RESET === 'function') window.TMUX_TRACE_RESET();
    });
    es.addEventListener('plugin_status', (e: MessageEvent<string>) => {
      if (storeEs !== es) return;
      interface PluginStatusSsePayload {
        statuses?: Record<string, PluginRuntimeStatus>;
        lock_held?: boolean;
      }
      let d: PluginStatusSsePayload | null = null;
      try {
        d = JSON.parse(e.data || 'null') as PluginStatusSsePayload | null;
      } catch {
        // Ignore malformed plugin_status payload.
      }
      if (!d) return;
      if (d.statuses) storeState.plugin_statuses = d.statuses;
      if (typeof d.lock_held === 'boolean') storeState.plugin_host_lock_held = d.lock_held;
      if (Array.isArray(storeState.plugins) && d.statuses) {
        for (const p of storeState.plugins) {
          if (p && p.name && d.statuses[p.name]) {
            p.runtime = d.statuses[p.name];
          }
        }
      }
      window.dispatchEvent(new CustomEvent('imp-plugin-status', { detail: d }));
      if (d.statuses) scheduleRefreshStoreState(50);
    });
    for (const ev of ['refresh', 'store_changed', 'store_event']) {
      es.addEventListener(ev, (e: MessageEvent<string>) => {
        if (storeEs !== es) return;
        let evData: Record<string, unknown> | null = null;
        if (e && typeof e.data === 'string' && e.data.trim().startsWith('{')) {
          try {
            evData = JSON.parse(e.data) as Record<string, unknown>;
          } catch {
            // Ignore non-JSON SSE payloads.
          }
        }
        if (ev === 'store_event' && isInternalUiTmuxStateEvent(evData)) {
          return;
        }
        if (evData) {
          window.dispatchEvent(new CustomEvent('imp-store-event', { detail: evData }));
        }
        const ek = String(evData?.kind || evData?.table || '');
        if (ev === 'store_changed' && (!ek || ek.startsWith('window') || ek === 'nodes')) {
          void refreshWindowsCache();
        }
        scheduleRefreshStoreState(SSE_REFRESH_DEBOUNCE_MS);
        sandbox.scheduleBroadcastPluginWidgetUpdates(evData);
      });
    }
    es.addEventListener('trace_delta', (e: MessageEvent<string>) => {
      if (storeEs !== es) return;
      let d: TraceRow | null = null;
      try {
        d = JSON.parse(e.data || 'null') as TraceRow | null;
      } catch {
        // Ignore malformed trace_delta payload.
      }
      if (d) {
        window.dispatchEvent(new CustomEvent('imp-trace-delta', { detail: d }));
        if (typeof window.TMUX_TRACE_DELTA === 'function') {
          window.TMUX_TRACE_DELTA(d);
        }
      }
    });
    es.addEventListener('trace_reset', () => {
      if (storeEs !== es) return;
      window.dispatchEvent(new CustomEvent('imp-trace-reset'));
      if (typeof window.TMUX_TRACE_RESET === 'function') window.TMUX_TRACE_RESET();
    });
    es.addEventListener('ui_construct', (e: MessageEvent<string>) => {
      if (storeEs !== es) return;
      let d: Record<string, unknown> | null = null;
      try {
        d = JSON.parse(e.data || 'null') as Record<string, unknown> | null;
      } catch {
        // Ignore malformed ui_construct payload.
      }
      if (!d) return;
      dispatchUiConstructEvent(d);
    });
    es.addEventListener('update_available', (e: MessageEvent<string>) => {
      if (storeEs !== es) return;
      let d: UpdateStatus | null = null;
      try {
        d = JSON.parse(e.data || '{}') as UpdateStatus;
      } catch {
        // Ignore malformed update_available payload.
      }
      if (!d) return;
      storeState.update_status = d;
      updates.syncFromServerStatus(d);
      updates.renderUpdatePill();
      window.dispatchEvent(new CustomEvent('imp-update-status', { detail: d }));
      if (d.available) {
        const key = `${d.latest || ''}|${d.channel || ''}`;
        if (key !== updates.getNotifiedUpdateKey()) {
          updates.setNotifiedUpdateKey(key);
          toast(
            d.summary
              ? `Update available (${d.latest || d.channel}): ${d.summary}`
              : `Update available: ${d.latest || d.channel}`,
            'info',
            6000,
          );
        }
      } else {
        updates.setNotifiedUpdateKey(null);
      }
    });
    es.addEventListener('upgrade_log', (e: MessageEvent<string>) => {
      if (storeEs !== es) return;
      let d: { line?: string } = {};
      try {
        d = JSON.parse(e.data || '{}') as { line?: string };
      } catch {
        // Ignore malformed upgrade_log payload.
      }
      if (d.line) updates.pushUpgradeLog(d.line);
    });
    es.addEventListener('upgrade_done', (e: MessageEvent<string>) => {
      if (storeEs !== es) return;
      let d: { restarting?: boolean; logs?: string[] } = {};
      try {
        d = JSON.parse(e.data || '{}') as { restarting?: boolean; logs?: string[] };
      } catch {
        // Ignore malformed upgrade_done payload.
      }
      if (d.restarting) {
        updates.setPendingUpgradeReload(true);
      } else {
        updates.setUpgradeBusy(false);
        updates.renderUpdatePill();
      }
      window.dispatchEvent(new CustomEvent('imp-upgrade-done', { detail: d }));
    });
    es.addEventListener('upgrade_failed', (e: MessageEvent<string>) => {
      if (storeEs !== es) return;
      updates.setUpgradeBusy(false);
      updates.renderUpdatePill();
      let d: { error?: string; logs?: string[] } = {};
      try {
        d = JSON.parse(e.data || '{}') as { error?: string; logs?: string[] };
      } catch {
        // Ignore malformed upgrade_failed payload.
      }
      if (d.error) updates.pushUpgradeLog(`Failed: ${d.error}`);
      window.dispatchEvent(new CustomEvent('imp-upgrade-failed', { detail: d }));
      toast(d.error || 'Upgrade failed', 'err', 6000);
    });
    es.addEventListener('frontend_reload', (e: MessageEvent<string>) => {
      if (storeEs !== es) return;
      let d: { hot_reload?: boolean; generation?: number; ui_version?: string } = {};
      try {
        d = JSON.parse(e.data || '{}') as {
          hot_reload?: boolean;
          generation?: number;
          ui_version?: string;
        };
      } catch {
        // Ignore malformed frontend_reload payload.
      }
      if (typeof d.hot_reload === 'boolean') hotReload = d.hot_reload;
      const uiChanged = Boolean(
        initialUiVersion && d.ui_version && d.ui_version !== initialUiVersion,
      );
      if (hotReload || uiChanged) {
        const key =
          d.ui_version || (d.generation != null ? `gen:${d.generation}` : undefined);
        updates.triggerHotReload('Frontend updated — reloading...', key);
      }
    });
  }

  const onStoreWake = (): void => {
    if (
      !storeEsClosed &&
      !updates.isReloadBusy() &&
      document.visibilityState !== 'hidden' &&
      (!storeEs || storeEs.readyState === EventSource.CLOSED)
    ) {
      storeEsAttempt = 0;
      void refreshStoreState();
      connectStoreEvents();
    }
  };
  let lastKbActive = false;
  let lastVvTop = '';
  let lastVvHeight = '';
  let vvSyncRaf = 0;
  const syncAppVisualViewport = (): void => {
    const r = document.documentElement.style;
    const vv = window.visualViewport;
    if (!vv) {
      if (lastKbActive) {
        r.removeProperty('--vv-top');
        r.removeProperty('--vv-height');
        lastKbActive = false;
        lastVvTop = '';
        lastVvHeight = '';
      }
      return;
    }
    const vb = Math.max(0, window.innerHeight - (vv.offsetTop + vv.height));
    const kb = vb > 40 || vv.height < window.innerHeight - 40;
    if (kb) {
      const nextTop = `${Math.max(0, Math.round(vv.offsetTop))}px`;
      const nextH = `${Math.max(120, Math.round(vv.height))}px`;
      if (!lastKbActive || lastVvTop !== nextTop) {
        r.setProperty('--vv-top', nextTop);
        lastVvTop = nextTop;
      }
      if (!lastKbActive || lastVvHeight !== nextH) {
        r.setProperty('--vv-height', nextH);
        lastVvHeight = nextH;
      }
      lastKbActive = true;
    } else if (lastKbActive) {
      r.removeProperty('--vv-top');
      r.removeProperty('--vv-height');
      lastKbActive = false;
      lastVvTop = '';
      lastVvHeight = '';
    }
  };
  const scheduleSyncAppVisualViewport = (): void => {
    if (typeof requestAnimationFrame !== 'function') {
      syncAppVisualViewport();
      return;
    }
    if (vvSyncRaf) return;
    vvSyncRaf = requestAnimationFrame(() => {
      vvSyncRaf = 0;
      syncAppVisualViewport();
    });
  };
  const onAppFocusVv = (): void => {
    scheduleSyncAppVisualViewport();
    window.setTimeout(scheduleSyncAppVisualViewport, 120);
  };
  if (window.visualViewport) {
    window.visualViewport.addEventListener('resize', syncAppVisualViewport);
    window.visualViewport.addEventListener('scroll', syncAppVisualViewport);
  }
  window.addEventListener('resize', syncAppVisualViewport);
  window.addEventListener('focusin', onAppFocusVv);
  window.addEventListener('focusout', onAppFocusVv);
  syncAppVisualViewport();

  window.addEventListener('online', onStoreWake);
  document.addEventListener('visibilitychange', onStoreWake);
  window.addEventListener('beforeunload', closeStoreEvents);
  connectStoreEvents();
  ensureApplySnapshotWrapped();
  void importModule<{
    registerLiveConstructionBuilder?: (host: unknown) => void;
    handleUiConstructSnapshot?: (snap: Record<string, unknown>, opts?: { autoOpen?: boolean }) => void;
  }>('/widgets/construction/index.js')
    .then((mod) => {
      const impApi = window.IMP;
      if (!impApi) return;
      mod.registerLiveConstructionBuilder?.({
        el,
        registerWidget: impApi.registerWidget,
        ensureSplitKind,
        runCmd: (payload: TmuxCmdPayload) =>
          typeof window.TMUX_RUN_CMD === 'function'
            ? window.TMUX_RUN_CMD(payload)
            : runOrCmd(payload),
        state: () => storeState,
      });
      uiConstructReady = true;
      const queued = pendingUiConstructEvents.splice(0, pendingUiConstructEvents.length);
      for (const item of queued) {
        if (typeof mod.handleUiConstructSnapshot === 'function') {
          mod.handleUiConstructSnapshot(item, { autoOpen: true });
        } else {
          window.dispatchEvent(new CustomEvent('imp-ui-construct', { detail: item }));
        }
      }
    })
    .catch(() => {});
  void importModule<{
    initSelectionHost?: (imp: unknown) => void;
  }>('/core/selection_bus/index.js')
    .then((m) => m.initSelectionHost?.(window.IMP))
    .catch(() => {});

  function extractWindowPanes(node: Record<string, unknown> | undefined): TmuxPane[] {
    if (!node || typeof node !== 'object') return [];
    if (node.node === 'pane' && typeof node.kind === 'string') {
      return [node as unknown as TmuxPane];
    }
    if (node.type === 'leaf' && node.pane && typeof node.pane === 'object') {
      return [node.pane as TmuxPane];
    }
    return [
      ...extractWindowPanes(node.a as Record<string, unknown> | undefined),
      ...extractWindowPanes(node.b as Record<string, unknown> | undefined),
    ];
  }

})();
