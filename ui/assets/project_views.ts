/** Thin ES2022 loader bridge for `ui/widgets/projects/` (`@imp/*`). */
(() => {
  type ImpWithFmt = ImpApi & { fmtNumber?: (value: unknown, opts?: Intl.NumberFormatOptions) => string };
  interface ProjectsMod {
    registerProjectsFeature: (host: unknown) => {
      renderProjects: (body: HTMLElement, pane: TmuxPane, ctx: TmuxWidgetContext) => void;
      renderProjectDetail: (body: HTMLElement, pane: TmuxPane, ctx: TmuxWidgetContext) => void;
    };
  }
  const W = (window.TMUX_WIDGETS = window.TMUX_WIDGETS || {});
  const I = (): ImpWithFmt => window.IMP as ImpWithFmt;
  const regWidget = (desc: {
    kind: string;
    title: string;
    preserveDom?: boolean;
    render: (body: HTMLElement, pane: TmuxPane, ctx: TmuxWidgetContext) => void | Promise<void>;
  }): void => {
    const reg = I()?.registerWidget;
    if (typeof reg === 'function') reg(desc as unknown as WidgetDescriptor);
    else W[desc.kind] = desc.render as unknown as TmuxWidgetFn;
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
    relTime: (ms: number | null | undefined) => I().relTime(ms),
    fmtNumber: (v: unknown, opts?: Intl.NumberFormatOptions) =>
      I().fmtNumber ? I().fmtNumber!(v, opts) : String(v ?? 0),
    extractPanes: (root: Record<string, unknown> | null | undefined) => I().extractPanes(root || undefined),
    registerWidget: (desc: WidgetDescriptor) => I().registerWidget?.(desc),
    optimisticSelectWindow: (target: string) => {
      const opt = (
        window as unknown as { IMP_BAR_OPTIMISTIC?: { selectWindow?: (id: string) => () => void } }
      ).IMP_BAR_OPTIMISTIC;
      return opt?.selectWindow ? opt.selectWindow(target) : undefined;
    },
    windowsCache: () => (Array.isArray(window.IMP_WINDOWS_CACHE) ? window.IMP_WINDOWS_CACHE : []),
    applySnapshot: (data: unknown, initial?: boolean) => window.TMUX_APPLY_SNAPSHOT?.(data, initial),
    stageEl: () => document.getElementById('stage'),
    nodeFormatter: () => window.IMP_NODE_FMT || null,
    tmuxState: () =>
      (typeof window.IMP_TMUX_STATE === 'function' ? window.IMP_TMUX_STATE()?.state : undefined) as
        | { active_session?: string; sessions?: TmuxSessionRef[] }
        | null
        | undefined,
  };
  type Handle = ReturnType<ProjectsMod['registerProjectsFeature']>;
  let handle: Handle | null = null;
  let pending: Promise<Handle> | null = null;
  const featureUrl = '/widgets/projects/index.js';
  const load = (): Promise<Handle> => {
    if (handle) return Promise.resolve(handle);
    if (!pending) {
      pending = (import(featureUrl) as Promise<ProjectsMod>)
        .then((m) => {
          handle = m.registerProjectsFeature(host);
          return handle;
        })
        .catch((err) => {
          pending = null;
          throw err;
        });
    }
    return pending;
  };
  regWidget({
    kind: 'projects',
    title: 'Projects',
    preserveDom: true,
    render: (b, p, c) => (handle ? handle.renderProjects(b, p, c) : load().then((h) => h.renderProjects(b, p, c))),
  });
  regWidget({
    kind: 'project-detail',
    title: 'Project Details',
    render: (b, p, c) => (handle ? handle.renderProjectDetail(b, p, c) : load().then((h) => h.renderProjectDetail(b, p, c))),
  });
  void load().catch(() => {});
})();
