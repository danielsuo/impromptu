/** Thin ES2022 loader bridge for `ui/widgets/store/` (`tags` + node/edge tag decorators). */
(() => {
  interface StoreFeatureMod {
    registerTagsWidgetsFeature: (h: unknown) => NonNullable<Window['IMP_TAGS']>;
  }
  type ImpNumHost = ImpApi & { fmtNumber?: (v: unknown, opts?: Intl.NumberFormatOptions) => string };
  const W = (window.TMUX_WIDGETS = window.TMUX_WIDGETS || {});
  const I = (): ImpNumHost => window.IMP! as ImpNumHost;
  const C = (): Partial<ImpComponentApi> => I().ui();

  const host = {
    state: () => I().state(),
    el: ((...args: Parameters<ImpApi['el']>) => I().el(...args)) as ImpApi['el'],
    api: <T = unknown>(path: string, opts?: ApiRequestOptions) => I().api<T>(path, opts),
    emit: (kind: string, payload?: unknown, ttlMs?: number) =>
      I().emit(kind, payload as Record<string, unknown> | undefined, ttlMs),
    toast: (msg: string, level?: ToastLevel, ms?: number) => I().toast(msg, level, ms),
    relTime: (ts: number | null | undefined) => I().relTime(ts ?? undefined),
    uploadBlob: (att: ComposerPendingAttachment) => I().uploadBlob!(att),
    fmtNumber: (v: unknown, opts?: Intl.NumberFormatOptions) =>
      typeof I().fmtNumber === 'function' ? I().fmtNumber!(v, opts) : String(v ?? ''),
    rerender: () => {
      if (typeof window.TMUX_RERENDER === 'function') window.TMUX_RERENDER();
    },
    registerWidget: (desc: WidgetDescriptor) => {
      const reg = I()?.registerWidget;
      if (typeof reg === 'function') {
        reg(desc);
      } else {
        W[desc.kind] = desc.render as unknown as TmuxWidgetFn;
      }
    },
    registerDecorator: (dec: WidgetDecorator) => {
      const reg = I()?.registerDecorator ?? window.IMP_REGISTER_DECORATOR;
      if (typeof reg === 'function') reg(dec);
    },
  };

  const featureUrl = '/widgets/store/index.js';
  let loaded = false;
  let pending: Promise<void> | null = null;
  const load = (): Promise<void> => {
    if (loaded) return Promise.resolve();
    if (!pending) {
      pending = (import(featureUrl) as Promise<StoreFeatureMod>)
        .then((m) => {
          if (!loaded) {
            loaded = true;
            window.IMP_TAGS = m.registerTagsWidgetsFeature(host);
            host.rerender();
          }
        })
        .catch((err) => {
          pending = null;
          throw err;
        });
    }
    return pending;
  };

  host.registerWidget({
    kind: 'tags',
    title: 'Tags',
    render: (body: HTMLElement) => {
      if (!loaded) {
        const sk = C().createSkeleton?.({ lines: 3 });
        if (sk) body.replaceChildren(sk);
        void load().catch(() => {});
      }
    },
  });

  void load().catch(() => {});
})();
