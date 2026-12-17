/** Thin ES2022 loader bridge for `plugins/feedback/assets/` (`@imp/*`). */
(() => {
  interface FeedbackHandle {
    api: NonNullable<Window['IMP_FEEDBACK']> & {
      resolvePaneContext?: (paneEl: HTMLElement, win?: TmuxWindowRef | null) => FeedbackPaneContext;
    };
  }
  interface FeedbackMod {
    registerFeedbackFeature: (host: unknown) => FeedbackHandle;
  }

  const I = (): ImpApi => window.IMP!;
  const W = (window.TMUX_WIDGETS = window.TMUX_WIDGETS || {});
  const featureUrl = '/widgets/feedback/index.js';

  let handle: FeedbackHandle | null = null;
  let pending: Promise<FeedbackHandle> | null = null;
  let fbImpl: FeedbackHandle['api'] | null = null;

  const fbProxy: FeedbackHandle['api'] = {
    isDevMode: () => (fbImpl ? fbImpl.isDevMode() : Boolean(I().state?.()?.feedback?.developer_mode)),
    setDevMode: (enabled) => {
      if (fbImpl) fbImpl.setDevMode(enabled);
      else void load().then((h) => h.api.setDevMode(enabled));
    },
    open: (opts) => {
      if (fbImpl) fbImpl.open(opts);
      else void load().then((h) => h.api.open(opts));
    },
    openTriage: () => {
      if (fbImpl?.openTriage) fbImpl.openTriage();
      else void load().then((h) => h.api.openTriage?.());
    },
    close: () => {
      fbImpl?.close();
    },
    isOpen: () => Boolean(fbImpl?.isOpen()),
    decoratePanes: () => {},
    resolvePaneContext: (paneEl, win) =>
      fbImpl?.resolvePaneContext
        ? fbImpl.resolvePaneContext(paneEl, win)
        : { pane_id: paneEl.dataset.paneId || '', widget: paneEl.dataset.paneKind || '' },
  };
  window.IMP_FEEDBACK = fbProxy;

  const regStub = (kind: string, title: string): void => {
    const fn = (b: HTMLElement, p: TmuxPane, c: WidgetMountContext): void => {
      void load().then(() => {
        if (b.isConnected && W[kind] && W[kind] !== (fn as unknown as TmuxWidgetFn)) {
          W[kind](b, p, c);
        }
      });
    };
    if (typeof I()?.registerWidget === 'function') {
      I().registerWidget?.({ kind, title, splitMenu: kind !== 'feedback-fab', render: fn });
    } else {
      W[kind] = fn as unknown as TmuxWidgetFn;
    }
  };
  regStub('feedback', 'Feedback');
  regStub('feedback-triage', 'Feedback Triage');
  regStub('feedback-fab', 'Feedback FAB');

  (window.TMUX_FLOATING = window.TMUX_FLOATING || []).push({
    id: 'feedback',
    kind: 'feedback',
    title: 'Feedback',
    spec: { dock: 'overlay', mode: 'floating' },
  });

  const host = {
    el: (...args: Parameters<ImpApi['el']>) => I().el(...args),
    api: <T = Record<string, unknown>>(path: string, opts?: ApiRequestOptions) =>
      I().api<T>(path, opts),
    getState: () => I().state(),
    toast: (text: string, level?: ToastLevel, durationMs?: number) =>
      I().toast(text, level, durationMs),
    extractPanes: (node: Record<string, unknown> | undefined) => I().extractPanes(node),
    popup: (k: string, t: string, s?: Record<string, unknown> | null) => I().popup(k, t, s),
    closePopup: () => I().closePopup(),
    registerWidget: (desc: WidgetDescriptor) => {
      if (typeof I()?.registerWidget === 'function') I().registerWidget?.(desc);
      else W[desc.kind] = desc.render as unknown as TmuxWidgetFn;
    },
    createFeedbackModal: (cfg: FeedbackModalConfig) => window.IMP_COMPONENTS!.createFeedbackModal!(cfg),
    mountFeedbackComposer: (
      el: HTMLElement,
      ctx: TmuxWidgetContext,
      opts?: FeedbackComposerOptions,
    ) => window.IMP_COMPONENTS!.mountFeedbackComposer!(el, ctx, opts),
    onApiReady: (api: FeedbackHandle['api']) => {
      fbImpl = api;
    },
  };

  const load = (): Promise<FeedbackHandle> => {
    if (handle) return Promise.resolve(handle);
    if (!pending) {
      pending = (import(featureUrl) as Promise<FeedbackMod>)
        .then((m) => {
          handle = m.registerFeedbackFeature(host);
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

  window.addEventListener('imp:widget-action', (ev: Event) => {
    const detail = (ev as CustomEvent<{ target?: string }>).detail;
    if (detail?.target === 'feedback:open') {
      ev.preventDefault();
      fbProxy.open();
    } else if (detail?.target === 'feedback:triage') {
      ev.preventDefault();
      fbProxy.openTriage?.();
    }
  });

  void load().catch(() => {});
})();
