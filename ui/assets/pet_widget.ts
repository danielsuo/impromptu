/** Thin ES2022 loader bridge for `ui/widgets/pet/` (Swarm Companion). */
(() => {
  interface PetFeatureHandle {
    api: {
      open: () => void;
      close: () => void;
      toggle: () => void;
      setQuiet: (quiet: boolean) => void;
      pat: () => void;
      state: () => unknown;
      prefs: () => { quiet: boolean };
    };
    mountHost: (hostEl: HTMLElement) => void;
    renderPane: (body: HTMLElement) => void;
    scheduleSync: () => void;
  }
  interface PetFeatureMod {
    registerPetFeature: (host: Record<string, unknown>) => PetFeatureHandle;
  }

  const I = (): ImpApi => window.IMP!;
  const featureUrl = '/widgets/pet/index.js';
  let handle: PetFeatureHandle | null = null;
  let pending: Promise<PetFeatureHandle> | null = null;
  let queuedHostEl: HTMLElement | null = null;

  const regWidget = (desc: WidgetDescriptor): void => {
    const reg = I()?.registerWidget;
    if (typeof reg === 'function') {
      reg(desc);
    } else {
      window.TMUX_WIDGETS = window.TMUX_WIDGETS || {};
      window.TMUX_WIDGETS[desc.kind] = desc.render as unknown as TmuxWidgetFn;
      I()?.ensureSplitKind?.(desc.kind, desc.title || desc.kind);
    }
  };

  const host = {
    el: (...args: Parameters<ImpApi['el']>) => I().el(...args),
    state: () => I()?.state?.(),
    fmtNumber: (n: number): string => {
      const api = window.IMP as (ImpApi & { fmtNumber?: (v: unknown) => string }) | undefined;
      if (api && typeof api.fmtNumber === 'function') return api.fmtNumber(n);
      try {
        return new Intl.NumberFormat(undefined).format(n);
      } catch {
        return String(n);
      }
    },
    extractPanes: (root: unknown): TmuxPane[] =>
      I()?.extractPanes?.(root as Parameters<NonNullable<ImpApi['extractPanes']>>[0]) || [],
    getTmuxState: async (): Promise<Record<string, unknown> | null> => {
      const tmuxHost = window as Window & {
        IMP_TMUX_STATE?: () => { state?: Record<string, unknown> | null } | null;
      };
      const local = tmuxHost.IMP_TMUX_STATE?.()?.state ?? null;
      if (local) return local;
      const rawResp = await fetch('/tmux/api/state', { cache: 'no-store' }).catch(() => null);
      if (rawResp && rawResp.ok) {
        return (await rawResp.json().catch(() => null)) as Record<string, unknown> | null;
      }
      return null;
    },
    runCmd: async (payload: TmuxCmdPayload): Promise<void> => {
      await I()?.runCmd?.(payload);
    },
    emit: async (kind: string, payload: Record<string, unknown>, priority?: number): Promise<void> => {
      await I()?.emit?.(kind, payload, priority);
    },
    refresh: async (): Promise<void> => {
      await I()?.refresh?.();
    },
    pushNav: (entry: { label: string; windowId: string; focusAgentId?: string }): void => {
      window.IMP_NAV?.push(entry);
    },
    motion: () => window.IMP_COMPONENTS?.motion || I()?.ui?.()?.motion,
    isFeedbackOverlayActive: (): boolean => Boolean(I()?.ui?.()?.isFeedbackOverlayActive?.()),
    isFeedbackInteractionTarget: (node: Node): boolean =>
      Boolean(I()?.ui?.()?.isFeedbackInteractionTarget?.(node)),
    registerWidget: regWidget,
  };

  const load = (): Promise<PetFeatureHandle> => {
    if (handle) return Promise.resolve(handle);
    if (!pending) {
      pending = (import(featureUrl) as Promise<PetFeatureMod>)
        .then((m) => {
          handle = m.registerPetFeature(host);
          if (queuedHostEl) {
            const target = queuedHostEl;
            queuedHostEl = null;
            handle.mountHost(target);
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
    kind: 'pet',
    title: 'Companion',
    splitMenu: true,
    preserveDom: true,
    ariaLabel: 'Swarm Companion',
    render: (body: HTMLElement) => {
      if (handle) handle.renderPane(body);
      else void load().then((h) => h.renderPane(body));
    },
  });

  const origRerender = window.TMUX_RERENDER;
  if (typeof origRerender === 'function') {
    window.TMUX_RERENDER = () => {
      origRerender();
      handle?.scheduleSync();
    };
  }

  (window as unknown as { IMP_PET_MOUNT_HOST?: (hostEl: HTMLElement) => void }).IMP_PET_MOUNT_HOST = (
    hostEl: HTMLElement,
  ) => {
    if (handle) {
      handle.mountHost(hostEl);
    } else {
      queuedHostEl = hostEl;
      void load().catch(() => {});
    }
  };

  (window as unknown as { IMP_PET?: PetFeatureHandle['api'] }).IMP_PET = {
    open: () => {
      if (handle) handle.api.open();
      else void load().then((h) => h.api.open());
    },
    close: () => {
      if (handle) handle.api.close();
      else void load().then((h) => h.api.close());
    },
    toggle: () => {
      if (handle) handle.api.toggle();
      else void load().then((h) => h.api.toggle());
    },
    setQuiet: (quiet: boolean) => {
      if (handle) handle.api.setQuiet(quiet);
      else void load().then((h) => h.api.setQuiet(quiet));
    },
    pat: () => {
      if (handle) handle.api.pat();
      else void load().then((h) => h.api.pat());
    },
    state: () => (handle ? handle.api.state() : null),
    prefs: () => (handle ? handle.api.prefs() : { quiet: false }),
  };

  void load().catch(() => {});
})();
