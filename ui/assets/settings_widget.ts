/** Thin ES2022 loader bridge for `ui/widgets/settings/` (`@imp/*`). */
(() => {
  interface SettingsMod {
    registerSettingsFeature: (host: unknown) => {
      openSettingsLayout: (force?: boolean) => Promise<boolean>;
      openSettingsSection: (section: string) => Promise<boolean>;
      renderSettingsButton: (body: HTMLElement, pane: TmuxPane, ctx: TmuxWidgetContext) => void;
      renderSettingsPane: (body: HTMLElement, pane?: TmuxPane) => void;
    };
  }
  const W = (window.TMUX_WIDGETS = window.TMUX_WIDGETS || {});
  const I = (): ImpApi => window.IMP!;
  const register = (
    kind: string,
    title: string,
    opts: { splitMenu?: boolean; preserveDom?: boolean; ariaLabel?: string },
    render: (body: HTMLElement, pane: TmuxPane, ctx: TmuxWidgetContext) => void | Promise<void>,
  ): void => {
    const reg = I()?.registerWidget;
    if (typeof reg === 'function') reg({ kind, title, ...opts, render: render as unknown as WidgetDescriptor['render'] });
    else W[kind] = render as unknown as TmuxWidgetFn;
  };
  const host = {
    state: () => I().state(),
    el: <K extends keyof HTMLElementTagNameMap>(
      tag: K,
      attrs?: Record<string, string>,
      ...children: Array<Node | string | null | undefined>
    ) => I().el(tag, attrs, ...children),
    api: <T = Record<string, unknown>>(path: string, opts?: ApiRequestOptions) => I().api<T>(path, opts),
    toast: (text: string, level?: ToastLevel, ms?: number) => I().toast(text, level, ms),
    refresh: () => I().refresh(),
    extractPanes: (root: Record<string, unknown> | null | undefined) => I().extractPanes(root || undefined),
    registerWidget: (desc: WidgetDescriptor) => I().registerWidget?.(desc),
    tmuxState: () => window.IMP_TMUX_STATE?.() as { state?: { active_session?: string; sessions?: TmuxSessionRef[] } } | undefined,
    runTmuxCmd: (payload: TmuxCmdPayload) =>
      window.TMUX_RUN_CMD ? window.TMUX_RUN_CMD(payload) : Promise.resolve(),
    activateWindow: (id: string) =>
      window.IMP_BAR?.activateWindow ? window.IMP_BAR.activateWindow(id) : Promise.resolve(false),
    optimisticSelectWindow: (winId: string) => {
      const opt = (
        window as unknown as { IMP_BAR_OPTIMISTIC?: { selectWindow?: (id: string) => () => void } }
      ).IMP_BAR_OPTIMISTIC;
      return opt?.selectWindow ? opt.selectWindow(winId) : () => {};
    },
    applySnapshot: (data: unknown, initial?: boolean) => window.TMUX_APPLY_SNAPSHOT?.(data, initial),
    isDevMode: () => (window.IMP_FEEDBACK ? window.IMP_FEEDBACK.isDevMode() : Boolean(I().state()?.feedback?.developer_mode)),
    setDevMode: (next: boolean) => window.IMP_FEEDBACK?.setDevMode(next),
    setShortcuts: (next: Partial<UiShortcutsMap>) => window.IMP_SHORTCUTS?.set(next),
    openSettingsChordHint: () =>
      window.IMP_SHORTCUTS ? window.IMP_SHORTCUTS.format(window.IMP_SHORTCUTS.get().open_settings) : '',
    openUpdateDialog: (opts: { mode?: 'inspect' | 'upgrade' | 'restart'; anchor?: HTMLElement | null }) =>
      window.IMP_OPEN_UPDATE_DIALOG?.(opts),
    skillsPaths: () => window.IMP_SKILLS_PATHS || null,
    pluginGraph: () => window.IMP_PLUGIN_GRAPH || null,
  };

  type Handle = ReturnType<SettingsMod['registerSettingsFeature']>;
  let handle: Handle | null = null;
  let pending: Promise<Handle> | null = null;
  const featureUrl = '/widgets/settings/index.js';
  const load = (): Promise<Handle> => {
    if (handle) return Promise.resolve(handle);
    if (!pending) {
      pending = (import(featureUrl) as Promise<SettingsMod>)
        .then((m) => {
          handle = m.registerSettingsFeature(host);
          return handle;
        })
        .catch((err) => {
          pending = null;
          throw err;
        });
    }
    return pending;
  };
  const openLayout = (force = false): Promise<boolean> =>
    handle ? handle.openSettingsLayout(force) : load().then((h) => h.openSettingsLayout(force));
  window.IMP_OPEN_SETTINGS = openLayout;
  window.IMP_OPEN_SETTINGS_SECTION = (section: string) =>
    handle ? handle.openSettingsSection(section) : load().then((h) => h.openSettingsSection(section));

  register('settings-btn', 'Settings', { splitMenu: false, preserveDom: true, ariaLabel: 'Settings' }, (body, pane, ctx) => {
    if (handle) {
      handle.renderSettingsButton(body, pane, ctx);
      return;
    }
    const primary = pane.spec?.primary === true;
    const active = Boolean(
      ctx.win &&
        ((typeof ctx.win.name === 'string' && ctx.win.name.trim().toLowerCase() === 'settings') ||
          (ctx.win.root && I().extractPanes(ctx.win.root).some((p) => p.kind === 'settings'))),
    );
    let btn = body.querySelector('button.w-settings-btn') as HTMLButtonElement | null;
    if (!btn) {
      body.dataset.preserveDom = 'settings-btn';
      body.innerHTML = '';
      btn = I().el('button', {
        type: 'button',
        class: 'hdr-icon-btn w-settings-btn',
        'data-widget': 'settings-btn',
        'data-action': 'open-settings',
        'aria-label': 'Settings',
        title: 'Open Settings (combined editable config)',
        ...(primary ? { id: 'settingsBtn' } : {}),
      });
      if (window.IMP_BAR?.svgEl) {
        btn.appendChild(
          window.IMP_BAR.svgEl([
            { tag: 'circle', cx: '12', cy: '12', r: '3', fill: 'none', stroke: 'currentColor', 'stroke-width': '2' },
            {
              tag: 'path',
              d: 'M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 0 1-4 0v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 0 1 0-4h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33H9a1.65 1.65 0 0 0 1-1.51V3a2 2 0 0 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82V9a1.65 1.65 0 0 0 1.51 1H21a2 2 0 0 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1Z',
              fill: 'none',
              stroke: 'currentColor',
              'stroke-width': '1.8',
              'stroke-linecap': 'round',
              'stroke-linejoin': 'round',
            },
          ]),
        );
      }
      btn.onclick = () => { void openLayout(); };
      body.appendChild(btn);
    } else if (primary) {
      btn.id = 'settingsBtn';
    }
    btn.classList.toggle('active', active);
    btn.setAttribute('aria-pressed', active ? 'true' : 'false');
  });

  register('settings', 'Settings', { splitMenu: true, preserveDom: true }, (b, p) =>
    handle ? handle.renderSettingsPane(b, p) : load().then((h) => h.renderSettingsPane(b, p)),
  );
})();
