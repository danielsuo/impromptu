/** Thin ES2022 loader bridge for `ui/widgets/palette/` (`@imp/*`). */
(() => {
  interface PaletteHandle {
    core: ImpCommandPaletteCore;
    commands: CommandPaletteApi;
    shortcuts: ImpShortcutsApi;
  }
  interface PaletteMod {
    registerPaletteFeature: (host: unknown) => PaletteHandle;
  }

  const I = (): ImpApi => window.IMP!;
  const W = (window.TMUX_WIDGETS = window.TMUX_WIDGETS || {});
  const featureUrl = '/widgets/palette/index.js';

  let handle: PaletteHandle | null = null;
  let pending: Promise<PaletteHandle> | null = null;
  const registeredKinds = new Set<string>();
  const pendingMounts = new Map<
    HTMLElement,
    { kind: string; pane: TmuxPane; ctx: WidgetMountContext }
  >();
  type TaggedFloatingHook = ((layer: HTMLElement, ctx: TmuxWidgetContext) => void) & {
    __impPaletteHook?: boolean;
  };
  const queuedCmds: CommandItem[] = [];
  const queuedProviders: CommandProvider[] = [];
  const queuedFallbacks: CommandFallbackHandler[] = [];
  let cachedShortcuts: UiShortcutsMap = {
    toggle_omni: 'Mod+Shift+p',
    toggle_feedback: 'Mod+Shift+f',
    toggle_aux: 'Mod+Shift+a',
    focus_tmux_cmd: 'Mod+;',
    refresh: 'Mod+Shift+r',
    open_settings: 'Mod+,',
    next_window: 'Mod+]',
    prev_window: 'Mod+[',
    dismiss: 'Escape',
  };

  const cmdProxy: CommandPaletteApi = {
    registerCommand: (cmd) => {
      if (handle) return handle.commands.registerCommand(cmd);
      queuedCmds.push(cmd);
      return () => {
        const i = queuedCmds.indexOf(cmd);
        if (i >= 0) queuedCmds.splice(i, 1);
      };
    },
    unregisterCommand: (id) => (handle ? handle.commands.unregisterCommand(id) : false),
    registerProvider: (p) => {
      if (handle) return handle.commands.registerProvider(p);
      queuedProviders.push(p);
      return () => {
        const i = queuedProviders.indexOf(p);
        if (i >= 0) queuedProviders.splice(i, 1);
      };
    },
    unregisterProvider: (id) => (handle ? handle.commands.unregisterProvider(id) : false),
    listCommands: async (q, ctx) => (await load()).commands.listCommands(q, ctx),
    runCommand: async (idOrQ, ctx) => (await load()).commands.runCommand(idOrQ, ctx),
    onFallback: (fn) => {
      if (handle) return handle.commands.onFallback(fn);
      queuedFallbacks.push(fn);
      return () => {
        const i = queuedFallbacks.indexOf(fn);
        if (i >= 0) queuedFallbacks.splice(i, 1);
      };
    },
    runFallback: async (p, ctx) => (await load()).commands.runFallback(p, ctx),
    buildContext: (q, ctx) =>
      handle
        ? handle.commands.buildContext(q, ctx)
        : { query: q, trimmed: q.trim(), rawQuery: q, tmuxCtx: ctx || null, state: I().state() },
    open: async () => (await load()).commands.open(),
    close: async () => (await load()).commands.close(),
    toggle: async () => (await load()).commands.toggle(),
    sources: undefined,
  };

  const fallbackTargetFor = (ctx: CommandContext): string =>
    handle ? handle.core.resolveFallbackTarget(ctx) : 'role:lead';

  const coreProxy: ImpCommandPaletteCore = {
    api: cmdProxy,
    collectCommands: (q, ctx) =>
      handle ? handle.core.collectCommands(q, ctx) : { syncItems: [], asyncBatch: null },
    setLatestCtx: (ctx) => handle?.core.setLatestCtx(ctx),
    getLatestCtx: () => handle?.core.getLatestCtx() || null,
    resolveFallbackTarget: fallbackTargetFor,
    buildFallbackContext: (p, ctx) =>
      handle
        ? handle.core.buildFallbackContext(p, ctx)
        : {
            prompt: p,
            target: fallbackTargetFor(ctx),
            uiContext: {
              windowId: ctx.windowId,
              windowTitle: ctx.windowTitle,
              paneId: ctx.paneId,
              paneKind: ctx.paneKind,
              selectedAgent: ctx.selectedAgent,
              selectedModel: ctx.selectedModel,
              selectedNodeId: ctx.selectedNodeId,
              selectedProjectId: ctx.selectedProjectId,
              storePath: ctx.state?.store_path,
            },
            commandCtx: ctx,
          },
    buildFallbackItem: (p, ctx) =>
      handle
        ? handle.core.buildFallbackItem(p, ctx)
        : {
            id: 'llm:fallback',
            kind: 'llm',
            title: `Ask ${fallbackTargetFor(ctx)}: "${p.length > 48 ? `${p.slice(0, 46)}…` : p}"`,
            subtitle: 'LLM fallback',
            keywords: [p],
            priority: -100,
            run: async () => (await load()).commands.runFallback(p, ctx.tmuxCtx),
          },
    setDefaultFallback: (fn) => handle?.core.setDefaultFallback(fn),
    findPaneByKinds: (wins, kinds) => handle?.core.findPaneByKinds(wins, kinds) || null,
    saveActiveWindowToStore: async (ctx, title) =>
      (await load()).core.saveActiveWindowToStore(ctx, title),
  };

  const shortcutsProxy: ImpShortcutsApi = {
    get: () => (handle ? handle.shortcuts.get() : { ...cachedShortcuts }),
    set: (next) => {
      if (next && typeof next === 'object') {
        cachedShortcuts = { ...cachedShortcuts, ...next };
      }
      return handle ? handle.shortcuts.set(next) : { ...cachedShortcuts };
    },
    format: (raw) => (handle ? handle.shortcuts.format(raw) : String(raw || '')),
    isOmniOpen: () => Boolean(handle?.shortcuts.isOmniOpen()),
    openOmni: async (prefill) => (await load()).shortcuts.openOmni(prefill),
    closeOmni: async () => (await load()).shortcuts.closeOmni(),
    toggleOmni: async () => (await load()).shortcuts.toggleOmni(),
    runAction: async (action) => (await load()).shortcuts.runAction(action),
  };

  window.IMP_COMMANDS = cmdProxy;
  window.IMP_COMMAND_PALETTE_CORE = coreProxy;
  window.IMP_SHORTCUTS = shortcutsProxy;
  if (window.IMP) window.IMP.commands = cmdProxy;
  const initSt = I()?.state?.();
  if (initSt?.shortcuts) shortcutsProxy.set(initSt.shortcuts);

  const regStub = (
    kind: string,
    title: string,
    opts: { splitMenu?: boolean; preserveDom?: boolean } = {},
  ): TmuxWidgetFn => {
    const fn = (b: HTMLElement, p: TmuxPane, c: WidgetMountContext): void => {
      if (handle && registeredKinds.has(kind) && typeof W[kind] === 'function') {
        W[kind](b, p, c);
        return;
      }
      if (pendingMounts.size > 32) {
        for (const el of pendingMounts.keys()) {
          if (!el.isConnected) pendingMounts.delete(el);
        }
      }
      pendingMounts.set(b, { kind, pane: p, ctx: c });
      void load().catch(() => {});
    };
    if (typeof I()?.registerWidget === 'function') {
      I().registerWidget?.({ kind, title, ...opts, render: fn });
    } else {
      W[kind] = fn as unknown as TmuxWidgetFn;
    }
    return fn as unknown as TmuxWidgetFn;
  };
  const omniBtnStub = regStub('omni-btn', 'Command Palette Button', { splitMenu: false });
  if (!W['omni-btn']) W['omni-btn'] = omniBtnStub;
  regStub('omni', 'Command Palette', { splitMenu: true, preserveDom: true });

  const host = {
    el: (...args: Parameters<ImpApi['el']>) => I().el(...args),
    getState: () => I().state(),
    api: (...args: Parameters<ImpApi['api']>) => I().api(...args),
    toast: (m: string, l?: ToastLevel, d?: number) => I().toast(m, l, d),
    refresh: () => I().refresh(),
    emit: (e: string, p?: unknown, t?: number) =>
      I().emit(e, p as Record<string, unknown> | undefined, t),
    agentRole: (a: AgentSummary) => I().agentRole(a),
    extractPanes: (node: unknown) =>
      I().extractPanes(node as Record<string, unknown> | undefined),
    registerWidget: (desc: WidgetDescriptor) => {
      registeredKinds.add(desc.kind);
      if (typeof I()?.registerWidget === 'function') I().registerWidget?.(desc);
      else W[desc.kind] = desc.render as unknown as TmuxWidgetFn;
    },
    runCmd: (payload: TmuxCmdPayload | string) => window.TMUX_RUN_CMD!(payload),
    hardRefresh: () => window.TMUX_HARD_REFRESH?.(),
    closePopup: () => I().closePopup(),
    applySnapshot: (snap: unknown, replace?: boolean) =>
      window.TMUX_APPLY_SNAPSHOT?.(snap as Record<string, unknown>, replace),
    openSettings: () => window.IMP_OPEN_SETTINGS?.() ?? Promise.resolve(false),
    openSettingsSection: (sec: string) =>
      window.IMP_OPEN_SETTINGS_SECTION
        ? window.IMP_OPEN_SETTINGS_SECTION(sec)
        : (window.IMP_OPEN_SETTINGS?.() ?? Promise.resolve(false)),
    getWindowsCache: () => window.IMP_WINDOWS_CACHE,
    refreshWindows: () => window.IMP_REFRESH_WINDOWS?.(),
    getSplitKinds: () => window.TMUX_SPLIT_KINDS || [],
    pushNav: (entry: NavTrailEntry) => window.IMP_NAV?.push(entry),
    getFeedbackApi: () => window.IMP_FEEDBACK,
    tmuxState: () =>
      window.IMP_TMUX_STATE?.() as {
        state?: { bindings?: Record<string, { chord?: string; command?: string; title?: string }> } | null;
      } | undefined,
    runPaletteCommand: async (id: string, tmuxCtx?: TmuxWidgetContext | null) =>
      Boolean(await window.IMP_COMMANDS?.runCommand?.(id, tmuxCtx || undefined)),
    getOmniPrefill: () => window.IMP_OMNI_PREFILL,
    setOmniPrefill: (prefill: string | undefined) => {
      window.IMP_OMNI_PREFILL = prefill;
    },
    registerFloatingHook: (fn: (layer: HTMLElement, ctx: TmuxWidgetContext) => void) => {
      const arr = (window.TMUX_FLOATING = window.TMUX_FLOATING || []);
      const tagged = fn as TaggedFloatingHook;
      tagged.__impPaletteHook = true;
      if (!arr.includes(tagged)) arr.push(tagged);
    },
    mountWidget: (hostEl: HTMLElement, pane: TmuxPane, ctx: WidgetMountContext) => {
      const fn = W[pane.kind];
      if (typeof fn === 'function') fn(hostEl, pane, ctx);
    },
    uploadBlob: (att: ComposerPendingAttachment) => I().uploadBlob!(att),
    onCoreReady: (core: ImpCommandPaletteCore, api: CommandPaletteApi) => {
      for (const c of queuedCmds.splice(0)) api.registerCommand(c);
      for (const p of queuedProviders.splice(0)) api.registerProvider(p);
      for (const f of queuedFallbacks.splice(0)) api.onFallback(f);
      Object.assign(coreProxy, core);
      Object.assign(cmdProxy, api);
    },
    onShortcutsReady: (sc: ImpShortcutsApi) => {
      sc.set(cachedShortcuts);
      Object.assign(shortcutsProxy, sc);
    },
  };

  const load = (): Promise<PaletteHandle> => {
    if (handle) return Promise.resolve(handle);
    if (!pending) {
      const imp = I()?.importModule;
      const modPromise = imp
        ? imp<PaletteMod>(featureUrl)
        : (import(featureUrl) as Promise<PaletteMod>);
      pending = modPromise
        .then((m) => {
          if (Array.isArray(window.TMUX_FLOATING)) {
            window.TMUX_FLOATING = window.TMUX_FLOATING.filter(
              (h) => typeof h !== 'function' || !(h as TaggedFloatingHook).__impPaletteHook,
            );
          }
          handle = m.registerPaletteFeature(host);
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
