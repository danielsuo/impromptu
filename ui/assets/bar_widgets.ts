/** Thin ES2022 loader bridge for `ui/widgets/bar/` (`@imp/*`). */
(() => {
  interface BarHandle {
    barApi: NonNullable<Window['IMP_BAR']> & {
      refreshWindowBarHosts?: () => void;
      jumpTrail?: (idx: number) => Promise<void>;
    };
    auxApi: NonNullable<Window['IMP_AUX']>;
    inboxApi: NonNullable<Window['IMP_INBOX']>;
    branchesApi: NonNullable<Window['IMP_BRANCHES']>;
    navApi: NonNullable<Window['IMP_NAV']> & {
      allEntries?: () => NavTrailEntry[];
      cursor?: () => number;
      canForward?: () => boolean;
      forward?: () => Promise<void>;
      replaceInitial?: (entry: NavTrailEntry) => void;
      cancelJump?: () => void;
    };
    pushToast: (text: string, level?: ToastLevel, durationMs?: number) => void;
    openUpdateDialog: (opts?: { mode?: 'inspect' | 'upgrade' | 'restart'; view?: 'info' | 'update'; anchor?: HTMLElement }) => void;
    refreshHeaderActions: () => void;
    refreshWindowBarHosts: () => void;
  }
  interface BarMod {
    registerBarFeature: (host: unknown) => BarHandle;
  }

  interface WindowWithBarRuntime extends Window {
    IMP_BAR_OPTIMISTIC?: { selectWindow: (winId: string) => () => void };
    IMP_OPTIMISTIC_STAGE_WINDOW?: (winId: string) => boolean;
    IMP_PRE_CAPTURE_STAGE_SCROLL?: () => void;
    IMP_EFFECTIVE_STAGE_WIN_ID?: (rawWinId?: string | null) => string | null | undefined;
    IMP_CLEAR_EXPLICIT_WIN_GUARD?: () => void;
    IMP_BACK?: {
      hasHandlers?: () => boolean;
      runTop?: () => Promise<boolean>;
    };
    IMP_PET_MOUNT_HOST?: (host: HTMLElement) => void;
  }

  const I = (): ImpApi => window.IMP!;
  const RW = (): WindowWithBarRuntime => window as unknown as WindowWithBarRuntime;
  const W = (window.TMUX_WIDGETS = window.TMUX_WIDGETS || {});
  const featureUrl = '/widgets/bar/index.js';

  let handle: BarHandle | null = null;
  let pending: Promise<BarHandle> | null = null;
  const registeredKinds = new Set<string>();
  const pendingMounts = new Map<
    HTMLElement,
    { kind: string; pane: TmuxPane; ctx: TmuxWidgetContext }
  >();
  type TaggedBarCleanup = ((layer: HTMLElement, ctx?: TmuxWidgetContext) => void) & {
    __impBarCleanup?: boolean;
  };
  let barImpl: BarHandle['barApi'] | null = null;
  let navImpl: BarHandle['navApi'] | null = null;
  let navHandler: ((k: string, p: Record<string, unknown>, c?: Partial<TmuxWidgetContext>) => void) | null = null;
  let optimisticHandler: { selectWindow: (winId: string) => () => void } | null = null;
  let floatingCleanup: ((layer: HTMLElement, ctx?: TmuxWidgetContext) => void) | null = null;

  const queuedToasts: Array<[string, ToastLevel, number]> = [];
  const queuedNavs: Array<[string, Record<string, unknown>, Partial<TmuxWidgetContext> | undefined]> = [];
  const queuedTrailPushes: NavTrailEntry[] = [];
  let queuedUpdateDialog: { mode?: 'inspect' | 'upgrade' | 'restart'; anchor?: HTMLElement } | null = null;

  const syncMkBtn = (
    label: string,
    attrs: Record<string, string | null | undefined>,
    onClick: (e: MouseEvent) => void,
  ): HTMLButtonElement => {
    if (barImpl) return barImpl.mkBtn(label, attrs, onClick);
    const clean: Record<string, string> = { type: 'button' };
    for (const [k, v] of Object.entries(attrs)) if (v != null) clean[k] = v;
    const btn = I().el('button', clean, label);
    btn.onclick = onClick;
    return btn;
  };

  const syncSvgEl = (pathAttrs: Array<Record<string, string>>, viewBox = '0 0 24 24'): SVGSVGElement => {
    if (barImpl?.svgEl) return barImpl.svgEl(pathAttrs, viewBox);
    const ns = 'http://www.w3.org/2000/svg';
    const svg = document.createElementNS(ns, 'svg');
    for (const [k, v] of Object.entries({ viewBox, width: '16', height: '16', fill: 'none', stroke: 'currentColor', 'stroke-width': '1.75', 'stroke-linecap': 'round', 'stroke-linejoin': 'round', 'aria-hidden': 'true' })) svg.setAttribute(k, v);
    for (const attrs of pathAttrs) {
      const node = document.createElementNS(ns, attrs.tag || 'path');
      for (const [k, v] of Object.entries(attrs)) if (k !== 'tag') node.setAttribute(k, v);
      svg.appendChild(node);
    }
    return svg;
  };

  const keepOnlyChild = (body: HTMLElement, keep: Element): void => {
    if (keep.parentElement !== body || body.childElementCount <= 1) return;
    for (const ch of Array.from(body.children)) {
      if (ch !== keep) ch.remove();
    }
  };

  const queuePendingMount = (
    b: HTMLElement,
    kind: string,
    pane: TmuxPane,
    ctx: TmuxWidgetContext,
  ): void => {
    if (pendingMounts.size > 64) {
      for (const el of pendingMounts.keys()) {
        if (!el.isConnected) pendingMounts.delete(el);
      }
    }
    pendingMounts.set(b, { kind, pane, ctx });
    void load().catch(() => {});
  };

  const syncMountRollup = (
    container: HTMLElement,
    items: ImpBarRollupItem[],
    ctx: TmuxWidgetContext,
    opts?: { preserveDom?: boolean },
  ): void => {
    if (barImpl) return barImpl.mountRollup(container, items, ctx, opts);
    const preserve = opts?.preserveDom !== false;
    const deduped: ImpBarRollupItem[] = [];
    const keep = new Set<string>();
    for (const it of items) {
      if (!it || !it.kind) continue;
      const key = `${it.id || it.kind}:${it.kind}`;
      if (keep.has(key)) continue;
      keep.add(key);
      deduped.push(it);
    }
    const seen = new Set<string>();
    for (const ch of Array.from(container.children) as HTMLElement[]) {
      const key = `${ch.dataset.slotId || ''}:${ch.dataset.widgetKind || ''}`;
      if (!ch.classList.contains('w-rollup-slot') || !keep.has(key) || seen.has(key)) {
        ch.remove();
      } else {
        seen.add(key);
      }
    }
    for (let idx = 0; idx < deduped.length; idx++) {
      const item = deduped[idx];
      const slotId = item.id || item.kind;
      let slot = Array.from(container.children).find(
        (el): el is HTMLElement =>
          el instanceof HTMLElement && el.classList.contains('w-rollup-slot') && el.dataset.slotId === slotId && el.dataset.widgetKind === item.kind,
      );
      if (!slot) slot = I().el('div', { class: `w-rollup-slot${item.className ? ` ${item.className}` : ''}`, 'data-slot-id': slotId, 'data-widget-kind': item.kind });
      if ((container.children[idx] || null) !== slot) container.insertBefore(slot, container.children[idx] || null);
      const childPane: TmuxPane = { id: slotId, title: item.title || item.kind, kind: item.kind, spec: item.spec || {} };
      if (!preserve || slot.dataset.preserveDom !== item.kind) slot.innerHTML = '';
      window.TMUX_MOUNT_WIDGET?.(slot, childPane, ctx, childPane);
    }
  };

  const barProxy: BarHandle['barApi'] = {
    mountRollup: syncMountRollup,
    mkBtn: syncMkBtn,
    svgEl: syncSvgEl,
    activateWindow: async (id, storeId) => {
      const fn = (await load()).barApi.activateWindow;
      return fn ? fn(id, storeId) : false;
    },
    refreshWindowBarHosts: () => barImpl?.refreshWindowBarHosts?.(),
    jumpTrail: async (idx) => {
      const fn = (await load()).barApi.jumpTrail;
      if (fn) await fn(idx);
    },
  };
  window.IMP_BAR = barProxy;
  window.IMP_AUX = {
    open: (id, ver) => load().then((h) => h.auxApi.open(id, ver)),
    close: () => handle?.auxApi.close(),
    toggle: () => {
      if (handle) handle.auxApi.toggle();
      else void load().then((h) => h.auxApi.open()).catch(() => {});
    },
    isOpen: () => Boolean(handle?.auxApi.isOpen()),
    openArtifact: (id, ver) => load().then((h) => h.auxApi.openArtifact(id, ver)),
    openBlob: (sha, label) => load().then((h) => h.auxApi.openBlob(sha, label)),
    refresh: () => (handle ? handle.auxApi.refresh() : Promise.resolve()),
  };
  window.IMP_INBOX = {
    open: (id) => load().then((h) => h.inboxApi.open(id)),
    close: () => handle?.inboxApi.close(),
    toggle: () => {
      if (handle) handle.inboxApi.toggle();
      else void load().then((h) => h.inboxApi.open()).catch(() => {});
    },
    isOpen: () => Boolean(handle?.inboxApi.isOpen()),
    refresh: () => (handle ? handle.inboxApi.refresh() : Promise.resolve()),
    pendingCount: () => handle?.inboxApi.pendingCount() ?? 0,
  };
  window.IMP_BRANCHES = {
    open: (o) => load().then((h) => h.branchesApi.open(o)),
    close: () => handle?.branchesApi.close(),
    toggle: () =>
      handle
        ? handle.branchesApi.toggle()
        : void load().then((h) => h.branchesApi.open()).catch(() => {}),
    isOpen: () => Boolean(handle?.branchesApi.isOpen()),
    refresh: () => (handle ? handle.branchesApi.refresh() : Promise.resolve()),
    activeId: () => handle?.branchesApi.activeId() ?? null,
  };

  const navProxy: BarHandle['navApi'] = {
    trail: () => (navImpl ? navImpl.trail() : [...queuedTrailPushes]),
    allEntries: () => (navImpl ? navImpl.allEntries?.() || [] : [...queuedTrailPushes]),
    cursor: () => (navImpl ? navImpl.cursor?.() ?? -1 : queuedTrailPushes.length - 1),
    canForward: () => Boolean(navImpl?.canForward?.()),
    push: (entry) => {
      if (navImpl) navImpl.push(entry);
      else queuedTrailPushes.push(entry);
    },
    replaceInitial: (entry) => {
      if (navImpl?.replaceInitial) navImpl.replaceInitial(entry);
      else queuedTrailPushes.splice(0, queuedTrailPushes.length, entry);
    },
    back: () => (navImpl ? navImpl.back() : load().then((h) => h.navApi.back())),
    forward: () =>
      navImpl?.forward ? navImpl.forward() : load().then((h) => h.navApi.forward?.()),
    jump: (idx) => (navImpl ? navImpl.jump(idx) : load().then((h) => h.navApi.jump(idx))),
    cancelJump: () => {
      navImpl?.cancelJump?.();
    },
  };
  window.IMP_NAV = navProxy;

  window.TMUX_ON_NAV = (eventKind, payload, navCtx) => {
    if (navHandler) navHandler(eventKind, payload, navCtx);
    else queuedNavs.push([eventKind, payload, navCtx]);
  };

  window.TMUX_TOAST = (text, level = 'info', durationMs = 3500) => {
    if (handle) handle.pushToast(text, level, durationMs);
    else queuedToasts.push([text, level, durationMs]);
  };

  window.IMP_OPEN_UPDATE_DIALOG = (opts) => {
    const cleanOpts = opts
      ? { mode: opts.mode, view: opts.view, anchor: opts.anchor ?? undefined }
      : undefined;
    if (handle) handle.openUpdateDialog(cleanOpts);
    else queuedUpdateDialog = cleanOpts || {};
  };

  window.IMP_REFRESH_HEADER_ACTIONS = () => {
    handle?.refreshHeaderActions();
  };

  RW().IMP_BAR_OPTIMISTIC = {
    selectWindow: (winId) => (optimisticHandler ? optimisticHandler.selectWindow(winId) : () => {}),
  };

  const fl = (window.TMUX_FLOATING = (window.TMUX_FLOATING || []).filter(
    (h) => typeof h !== 'function' || !(h as TaggedBarCleanup).__impBarCleanup,
  ));
  const ensureFloatingSpec = (entry: {
    id: string;
    kind: string;
    title: string;
    spec: Record<string, unknown>;
  }): void => {
    const exists = fl.some(
      (h) =>
        Boolean(h) &&
        typeof h === 'object' &&
        (h as { id?: string; kind?: string }).kind === entry.kind &&
        ((h as { id?: string; kind?: string }).id || (h as { kind?: string }).kind) === entry.id,
    );
    if (!exists) fl.push(entry);
  };
  ensureFloatingSpec({ id: 'toast', kind: 'toast', title: 'Toast', spec: { dock: 'bottom-left' } });
  ensureFloatingSpec({
    id: 'update-pill',
    kind: 'update-pill',
    title: 'Update Pill',
    spec: { dock: 'bottom' },
  });
  const barCleanupHook: TaggedBarCleanup = (layer, ctx) => {
    floatingCleanup?.(layer, ctx);
  };
  barCleanupHook.__impBarCleanup = true;
  fl.push(barCleanupHook);

  const regWidget = (
    kind: string,
    title: string,
    opts: { splitMenu?: boolean; preserveDom?: boolean } = {},
  ): void => {
    const fn = (b: HTMLElement, p: TmuxPane, c: WidgetMountContext): void => {
      if (handle && registeredKinds.has(kind) && typeof W[kind] === 'function') {
        W[kind](b, p, c);
        return;
      }
      queuePendingMount(b, kind, p, c);
    };
    if (typeof I()?.registerWidget === 'function') {
      I().registerWidget?.({ kind, title, ...opts, render: fn });
    } else {
      W[kind] = fn as unknown as TmuxWidgetFn;
    }
  };

  for (const [kind, title, preserveDom] of [
    ['tmux-cmd', 'tmux Command', true],
    ['refresh', 'Refresh Button', true],
    ['plugin-controls', 'Plugin Controls', true],
    ['update-pill', 'Update Pill', true],
    ['info-btn', 'Impromptu Info', true],
    ['chat-btn', 'Chat / Channels', true],
    ['quota-btn', 'Quota Guardrails', true],
    ['friction-toggle', 'Learning & Friction Toggle', true],
    ['inbox-toggle', 'Inbox Prompts Toggle', true],
    ['aux-toggle', 'Aux Pane Toggle', true],
    ['mobile-feedback', 'Send Feedback', true],
    ['pet-pill', 'Swarm Companion', true],
    ['nav-trail', 'Navigation Trail', false],
    ['window-tabs', 'Window Tabs', true],
    ['layout-picker', 'Layout Picker', true],
    ['store-picker', 'Workspace Picker', false],
    ['toast', 'Toast', true],
    ['popup', 'Popup', true],
  ] as Array<[string, string, boolean]>) {
    regWidget(kind, title, { splitMenu: false, preserveDom });
  }

  const syncHeaderActions = (body: HTMLElement, pane: TmuxPane, ctx: TmuxWidgetContext): void => {
    if (handle && registeredKinds.has('header-actions') && typeof W['header-actions'] === 'function') {
      W['header-actions'](body, pane, ctx);
      return;
    }
    const primary = pane.spec?.primary === true;
    const rawItems = Array.from(
      new Set(
        Array.isArray(pane.spec?.items)
          ? (pane.spec.items as unknown[])
              .map((x) => String(x || ''))
              .filter((x) => Boolean(x) && x !== 'update-pill')
          : [
              'plugin-controls',
              'pet-pill',
              'omni-btn',
              'friction-toggle',
              'inbox-toggle',
              'aux-toggle',
              'chat-btn',
              'quota-btn',
              'theme-toggle',
              'refresh',
              'info-btn',
              'settings-btn',
              'mobile-feedback',
            ],
      ),
    );
    body.dataset.preserveDom = 'header-actions';
    let row = body.querySelector(':scope > .w-header-actions') as HTMLElement | null;
    if (!row) {
      body.innerHTML = '';
      row = I().el('div', { class: 'w-header-actions', 'data-widget': 'header-actions' });
      body.appendChild(row);
    } else {
      keepOnlyChild(body, row);
    }
    syncMountRollup(
      row,
      rawItems.map((kind) => ({ kind, id: `${pane.id || 'hdr'}-${kind}`, spec: { primary } })),
      ctx,
      { preserveDom: true },
    );
    void load().catch(() => {});
  };
  const syncWindowBar = (body: HTMLElement, pane: TmuxPane, ctx: TmuxWidgetContext): void => {
    if (handle && registeredKinds.has('window-bar') && typeof W['window-bar'] === 'function') {
      W['window-bar'](body, pane, ctx);
      return;
    }
    if (!body.closest('#floatingLayer')) {
      body.dataset.preserveDom = 'window-bar';
      let bar = body.querySelector(':scope > .w-window-bar') as HTMLElement | null;
      if (!bar) {
        body.innerHTML = '';
        bar = I().el('nav', { class: 'w-window-bar', 'aria-label': 'Workspace windows' });
        body.appendChild(bar);
      } else {
        keepOnlyChild(body, bar);
      }
      const items = Array.from(
        new Set(
          Array.isArray(pane.spec?.items)
            ? (pane.spec.items as unknown[]).map((x) => String(x || '')).filter(Boolean)
            : ['nav-trail', 'window-tabs', 'layout-picker', 'store-picker'],
        ),
      ).map((kind) => ({ kind, id: `wb-${kind}` }));
      syncMountRollup(bar, items, ctx, { preserveDom: true });
    }
    queuePendingMount(body, 'window-bar', pane, ctx);
  };
  if (typeof I()?.registerWidget === 'function') {
    I().registerWidget?.({ kind: 'header-actions', title: 'Header Actions', preserveDom: true, render: syncHeaderActions });
    I().registerWidget?.({ kind: 'window-bar', title: 'Window Bar', splitMenu: false, preserveDom: true, render: syncWindowBar });
  } else {
    W['header-actions'] = syncHeaderActions as unknown as TmuxWidgetFn;
    W['window-bar'] = syncWindowBar as unknown as TmuxWidgetFn;
  }

  const host = {
    el: (...args: Parameters<ImpApi['el']>) => I().el(...args),
    getState: () => I().state(),
    api: (...args: Parameters<ImpApi['api']>) => I().api(...args),
    uploadBlob: async (file: File, storeId: string | null) => {
      const qs = new URLSearchParams({ filename: file.name || 'attachment' });
      if (storeId) qs.set('store', storeId);
      const r = await fetch(`/api/blobs?${qs.toString()}`, {
        method: 'POST',
        credentials: 'same-origin',
        headers: { 'content-type': file.type || 'application/octet-stream' },
        body: file,
      });
      if (!r.ok) throw new Error(await r.text().catch(() => `HTTP ${r.status}`));
      const d = (await r.json()) as { id: string; mime_type: string; filename?: string; url?: string };
      return {
        blob_sha256: d.id,
        mime_type: d.mime_type || file.type || 'application/octet-stream',
        filename: d.filename || file.name || 'attachment',
        uri: d.url || `/api/blobs/${d.id}`,
      };
    },
    toast: (m: string, l?: ToastLevel, d?: number) => I().toast(m, l, d),
    popup: (k: string, t: string, s?: Record<string, unknown> | null) => I().popup(k, t, s),
    extractPanes: (node: Record<string, unknown> | undefined) => I().extractPanes(node),
    storesFilter: () => I().storesFilter(),
    setStoresFilter: (f: 'active' | 'all') => I().setStoresFilter(f),
    registerWidget: (desc: WidgetDescriptor) => {
      registeredKinds.add(desc.kind);
      if (typeof I()?.registerWidget === 'function') I().registerWidget?.(desc);
      else W[desc.kind] = desc.render as unknown as TmuxWidgetFn;
    },
    registerDecorator: (dec: WidgetDecorator) => I().registerDecorator?.(dec),
    mountWidget: (h: HTMLElement, p: TmuxPane, c: TmuxWidgetContext, fb?: TmuxPane) => window.TMUX_MOUNT_WIDGET?.(h, p, c, fb),
    runCmd: (payload: TmuxCmdPayload | string) => window.TMUX_RUN_CMD!(payload),
    hardRefresh: () => window.TMUX_HARD_REFRESH?.(),
    applySnapshot: (snap: unknown, replace?: boolean) => window.TMUX_APPLY_SNAPSHOT?.(snap as Record<string, unknown>, replace),
    rerender: () => window.TMUX_RERENDER?.(),
    getTmuxState: () => (typeof window.IMP_TMUX_STATE === 'function' ? window.IMP_TMUX_STATE() : window.IMP_TMUX_STATE),
    stageOptimisticWindow: (id: string) => RW().IMP_OPTIMISTIC_STAGE_WINDOW?.(id) ?? false,
    preCaptureStageScroll: () => RW().IMP_PRE_CAPTURE_STAGE_SCROLL?.(),
    effectiveWindowId: (rawWinId?: string | null) => RW().IMP_EFFECTIVE_STAGE_WIN_ID?.(rawWinId) ?? rawWinId,
    clearExplicitWinGuard: () => RW().IMP_CLEAR_EXPLICIT_WIN_GUARD?.(),
    setPendingWindowSlide: (s: Window['IMP_PENDING_WIN_SLIDE']) => { window.IMP_PENDING_WIN_SLIDE = s; },
    getPluginBarData: () => window.IMP_PLUGIN_BAR_DATA?.(),
    getWindowsCache: () => window.IMP_WINDOWS_CACHE,
    refreshWindows: () => window.IMP_REFRESH_WINDOWS?.(),
    openSettings: () => window.IMP_OPEN_SETTINGS?.() ?? Promise.resolve(false),
    openSettingsSection: (sec: string) => window.IMP_OPEN_SETTINGS_SECTION?.(sec) ?? Promise.resolve(false),
    openFeedback: (opts?: FeedbackOpenOptions) => window.IMP_FEEDBACK?.open(opts),
    createBugIconSvg: (opts?: BugIconOptions) => window.IMP_COMPONENTS?.createBugIconSvg?.(opts),
    getShortcuts: () => window.IMP_SHORTCUTS,
    getNavApi: () => window.IMP_NAV as BarHandle['navApi'] | undefined,
    getBackHandlerStatus: () => ({
      hasHandlers: Boolean(RW().IMP_BACK?.hasHandlers?.()),
      runTop: () => RW().IMP_BACK?.runTop?.() ?? Promise.resolve(false),
    }),
    mountPetSlot: (body: HTMLElement) => RW().IMP_PET_MOUNT_HOST?.(body),
    registerCommandProvider: (p: CommandProvider) => window.IMP_COMMANDS?.registerProvider(p) || (() => {}),
    getSplitKinds: () => window.TMUX_SPLIT_KINDS || [],
    setSplitKinds: (kinds: Array<{ kind: string; title: string }>) => { window.TMUX_SPLIT_KINDS = kinds; },
    onBarReady: (api: BarHandle['barApi']) => { barImpl = api; },
    onOptimisticReady: (opt: { selectWindow: (winId: string) => () => void }) => { optimisticHandler = opt; },
    onNavReady: (nav: BarHandle['navApi'], onNavFn: NonNullable<typeof navHandler>) => {
      navImpl = nav;
      navHandler = onNavFn;
      for (const entry of queuedTrailPushes.splice(0)) navProxy.push(entry);
      for (const [k, p, c] of queuedNavs.splice(0)) onNavFn(k, p, c);
    },
    onFloatingHooksReady: (fn: NonNullable<typeof floatingCleanup>) => { floatingCleanup = fn; },
  };

  const load = (): Promise<BarHandle> => {
    if (handle) return Promise.resolve(handle);
    if (!pending) {
      const imp = I()?.importModule;
      const modPromise = imp
        ? imp<BarMod>(featureUrl)
        : (import(featureUrl) as Promise<BarMod>);
      pending = modPromise
        .then((m) => {
          handle = m.registerBarFeature(host);
          for (const [t, l, d] of queuedToasts.splice(0)) handle.pushToast(t, l, d);
          if (queuedUpdateDialog) {
            const opts = queuedUpdateDialog;
            queuedUpdateDialog = null;
            handle.openUpdateDialog(opts);
          }
          const entries = Array.from(pendingMounts.entries());
          pendingMounts.clear();
          for (const [b, entry] of entries) {
            if (b.isConnected && registeredKinds.has(entry.kind) && typeof W[entry.kind] === 'function') {
              W[entry.kind](b, entry.pane, entry.ctx);
            }
          }
          window.TMUX_RERENDER?.();
          return handle;
        })
        .catch((err) => {
          pending = null;
          throw err;
        });
    }
    return pending;
  };

  window.addEventListener('imp-server-ready', () => {
    if (!handle && !pending) void load().catch(() => {});
  });

  void load().catch(() => {});
})();
