/** Thin ES2022 loader bridge for `ui/widgets/models/` (`models`, `model-agents`). */
(() => {
  interface Handle {
    renderModels: (body: HTMLElement, pane?: TmuxPane, ctx?: TmuxWidgetContext) => void;
    renderModelAgents: (body: HTMLElement, pane?: TmuxPane, ctx?: TmuxWidgetContext) => void;
    openModelAgents: (modelId?: string, ctx?: TmuxWidgetContext) => Promise<void>;
    rerenderCurrent: () => void;
  }
  interface ObsWidgetMod {
    registerObsModelsFeature: () => Handle;
  }

  const I = (): ImpApi => window.IMP!;
  const C = (): Partial<ImpComponentApi> => I().ui?.() || {};

  let handle: Handle | null = null;
  let pending: Promise<Handle> | null = null;
  const featureUrl = '/widgets/models/obs_widget.js';

  const load = (): Promise<Handle> => {
    if (handle) return Promise.resolve(handle);
    if (!pending) {
      pending = (import(featureUrl) as Promise<ObsWidgetMod>)
        .then((m) => {
          handle = m.registerObsModelsFeature();
          return handle;
        })
        .catch((err) => {
          pending = null;
          throw err;
        });
    }
    return pending;
  };

  // Expose a lazy __IMP_MODELS_DATA proxy until obs_widget.js populates the full API.
  const win = window as unknown as {
    __IMP_MODELS_DATA?: Record<string, unknown>;
  };
  if (!win.__IMP_MODELS_DATA) {
    win.__IMP_MODELS_DATA = {
      openModelAgents: (modelId?: string, ctx?: TmuxWidgetContext) =>
        load().then((h) => h.openModelAgents(modelId, ctx)),
      rerenderCurrent: () => handle?.rerenderCurrent(),
    };
  }

  function mountLazy(
    kind: 'models' | 'model-agents',
    body: HTMLElement,
    pane?: TmuxPane,
    ctx?: TmuxWidgetContext,
  ): void {
    const nextPreserve = kind === 'models' ? 'models' : 'model-agents';
    if (body.dataset.preserveDom !== nextPreserve) {
      body.dataset.preserveDom = nextPreserve;
    }
    if (handle) {
      if (kind === 'models') handle.renderModels(body, pane, ctx);
      else handle.renderModelAgents(body, pane, ctx);
      return;
    }
    if (!body.firstElementChild && typeof C().createSkeleton === 'function') {
      body.appendChild(C().createSkeleton!({ variant: 'list', lines: 4 }));
    }
    void load()
      .then((h) => {
        if (!body.isConnected) return;
        const mount = (): void => {
          if (!body.isConnected) return;
          if (kind === 'models') h.renderModels(body, pane, ctx);
          else h.renderModelAgents(body, pane, ctx);
        };
        // Yield a frame after cold ESM evaluation/registration so module init
        // and the first render do not coalesce into a single long frame.
        if (typeof requestAnimationFrame === 'function') {
          requestAnimationFrame(mount);
        } else {
          mount();
        }
      })
      .catch(() => {
        if (!body.isConnected) return;
        const msg = I().el('div', { class: 'w-muted' }, 'Failed to load Models Observatory module.');
        const retry = I().el(
          'button',
          { type: 'button', class: 'imp-btn imp-btn-sm' },
          'Retry',
        );
        retry.addEventListener('click', () => {
          body.replaceChildren();
          mountLazy(kind, body, pane, ctx);
        });
        body.replaceChildren(I().el('div', { class: 'w-stack' }, msg, retry));
      });
  }

  const regWidget = (desc: WidgetDescriptor): void => {
    const reg = I()?.registerWidget;
    if (typeof reg === 'function') {
      reg(desc);
    } else {
      window.TMUX_WIDGETS = window.TMUX_WIDGETS || {};
      window.TMUX_WIDGETS[desc.kind] = desc.render as unknown as TmuxWidgetFn;
    }
  };

  regWidget({
    kind: 'models',
    title: 'Models & Quota',
    splitMenu: true,
    preserveDom: true,
    ariaLabel: 'Models and Quota Observatory',
    render: (body: HTMLElement, pane: TmuxPane, ctx: TmuxWidgetContext) => {
      mountLazy('models', body, pane, ctx);
    },
  });

  regWidget({
    kind: 'model-agents',
    title: 'Agents & Model Switch',
    splitMenu: true,
    preserveDom: true,
    ariaLabel: 'Agents & Bulk Model Switch',
    render: (body: HTMLElement, pane: TmuxPane, ctx: TmuxWidgetContext) => {
      mountLazy('model-agents', body, pane, ctx);
    },
  });

  if (typeof window !== 'undefined') {
    const sp = new URLSearchParams(window.location.search);
    const reqWin = (sp.get('window') || '').trim();
    if (
      /^(?:models(?:\s*&\s*quota)?|model[\s-]*agents)$/i.test(reqWin) ||
      Boolean(sp.get('mobsQ') || sp.get('mobsView') || sp.get('model'))
    ) {
      void load().catch(() => {});
    } else {
      const ric = (
        window as Window & {
          requestIdleCallback?: (cb: () => void, opts?: { timeout: number }) => void;
        }
      ).requestIdleCallback;
      if (typeof ric === 'function') {
        ric(() => void load().catch(() => {}), { timeout: 150 });
      } else {
        window.setTimeout(() => void load().catch(() => {}), 100);
      }
    }
  }
})();
