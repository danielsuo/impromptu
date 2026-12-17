/** Thin ES2022 loader bridge for `ui/widgets/impromptu/` (`@imp/*`). */
(() => {
  type ImpWithFmt = ImpApi & { fmtNumber?: (value: unknown, opts?: Intl.NumberFormatOptions) => string };
  interface ImpromptuMod {
    registerImpromptuFeature: (host: unknown) => {
      renderHealth: (body: HTMLElement, pane: TmuxPane) => void;
      renderRoadmap: (body: HTMLElement, pane: TmuxPane, ctx: TmuxWidgetContext) => void;
      jumpToNode: (ctx: TmuxWidgetContext, nodeId: string) => Promise<void>;
    };
  }
  const W = (window.TMUX_WIDGETS = window.TMUX_WIDGETS || {});
  const I = (): ImpWithFmt => window.IMP as ImpWithFmt;
  const regWidget = (desc: {
    kind: string;
    title: string;
    splitMenu?: boolean;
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
    rerender: () => { window.TMUX_RERENDER?.(); },
    registerWidget: (desc: WidgetDescriptor) => I().registerWidget?.(desc),
    registerDecorator: (dec: WidgetDecorator) => I().registerDecorator?.(dec),
    nodeFormatter: () => window.IMP_NODE_FMT || null,
    tagSupport: () => window.IMP_TAGS || null,
  };
  type Handle = ReturnType<ImpromptuMod['registerImpromptuFeature']>;
  let handle: Handle | null = null;
  let pending: Promise<Handle> | null = null;
  const featureUrl = '/widgets/impromptu/index.js';
  const load = (): Promise<Handle> => {
    if (handle) return Promise.resolve(handle);
    if (!pending) {
      pending = (import(featureUrl) as Promise<ImpromptuMod>)
        .then((m) => {
          handle = m.registerImpromptuFeature(host);
          if (
            document.querySelector(
              '#stage [data-pane-kind="nodes"], #stage [data-pane-kind="node-detail"], #stage [data-pane-kind="conversation"]',
            )
          ) {
            window.TMUX_RERENDER?.();
          }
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
    kind: 'health',
    title: 'Code Health',
    splitMenu: true,
    preserveDom: true,
    render: (b, p) => (handle ? handle.renderHealth(b, p) : load().then((h) => h.renderHealth(b, p))),
  });
  regWidget({
    kind: 'roadmap',
    title: 'Roadmap',
    splitMenu: true,
    preserveDom: true,
    render: (b, p, c) => (handle ? handle.renderRoadmap(b, p, c) : load().then((h) => h.renderRoadmap(b, p, c))),
  });
  window.IMP_JUMP_TO_NODE = (ctx: TmuxWidgetContext, nodeId: string) =>
    handle ? handle.jumpToNode(ctx, nodeId) : load().then((h) => h.jumpToNode(ctx, nodeId));
  void load().catch(() => {});
})();
