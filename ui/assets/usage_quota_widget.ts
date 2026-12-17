/** Thin ES2022 loader bridge for `ui/widgets/usage/` (`usage-quota`). */
(() => {
  interface UsageHandle {
    renderUsageQuota: (body: HTMLElement) => void;
    unmountUsageQuota: (body: HTMLElement) => void;
  }
  interface UsageFeatureMod {
    registerUsageQuotaFeature: (h: unknown) => UsageHandle;
  }
  type ImpWithFmt = ImpApi & {
    fmtNumber?: (v: unknown, opts?: Intl.NumberFormatOptions) => string;
    fmtCompact?: (v: unknown) => string;
    fmtPct?: (v: unknown, digits?: number) => string;
  };
  const I = (): ImpWithFmt => window.IMP! as ImpWithFmt;
  const regWidget = (desc: WidgetDescriptor): void => {
    const reg = I()?.registerWidget;
    if (typeof reg === 'function') {
      reg(desc);
    } else {
      window.TMUX_WIDGETS = window.TMUX_WIDGETS || {};
      window.TMUX_WIDGETS[desc.kind] = desc.render as unknown as TmuxWidgetFn;
    }
  };

  function findWindowByName(pattern: RegExp): { id: string; name: string } | null {
    const rawState =
      typeof window.IMP_TMUX_STATE === 'function'
        ? window.IMP_TMUX_STATE()
        : window.IMP_TMUX_STATE;
    const stateObj = (
      (rawState as { state?: unknown } | null)?.state ?? rawState
    ) as {
      sessions?: Array<{ windows?: Array<{ id?: string; name?: string }> }>;
    } | null;
    const sessions = stateObj?.sessions;
    if (!Array.isArray(sessions)) return null;
    for (const s of sessions) {
      for (const w of s.windows || []) {
        const name = String(w.name || '');
        if (w.id && pattern.test(name)) {
          return { id: w.id, name };
        }
      }
    }
    return null;
  }

  async function selectWindowByPattern(pattern: RegExp, presetFallback?: string): Promise<void> {
    const win = findWindowByName(pattern);
    if (win && typeof window.TMUX_RUN_CMD === 'function') {
      await window.TMUX_RUN_CMD({ cmd: 'select-window', target: win.id });
      return;
    }
    if (presetFallback) {
      const r = await I().api<{ state?: Record<string, unknown> }>('/api/windows/activate', {
        body: { id: presetFallback },
      });
      if (r.ok && r.data?.state && typeof window.TMUX_APPLY_SNAPSHOT === 'function') {
        window.TMUX_APPLY_SNAPSHOT(r.data.state, true);
      }
    }
  }

  function openModelsWindow(query?: string): Promise<void> {
    if (query && typeof window !== 'undefined' && window.history?.replaceState) {
      const url = new URL(window.location.href);
      url.searchParams.set('mobsQ', query);
      window.history.replaceState(
        null,
        '',
        `${url.pathname}?${url.searchParams.toString()}${url.hash}`,
      );
    }
    return selectWindowByPattern(/^models$/i, 'preset:models');
  }

  const host = {
    state: () => (I().state?.() || {}) as unknown as Record<string, unknown>,
    el: <K extends keyof HTMLElementTagNameMap>(
      tag: K,
      attrs?: Record<string, string>,
      ...children: Array<Node | string | null | undefined>
    ) => I().el(tag, attrs, ...children),
    api: <T = Record<string, unknown>>(
      path: string,
      opts?: { signal?: AbortSignal; method?: string; body?: unknown },
    ) => I().api<T>(path, opts as ApiRequestOptions),
    toast: (text: string, level?: ToastLevel, ms?: number) => I().toast(text, level, ms),
    fmtNumber: (v: unknown, opts?: Intl.NumberFormatOptions) =>
      I().fmtNumber ? I().fmtNumber!(v, opts) : String(v ?? 0),
    fmtCompact: (v: unknown) => (I().fmtCompact ? I().fmtCompact!(v) : String(v ?? 0)),
    fmtPct: (v: unknown, digits = 1) =>
      I().fmtPct ? I().fmtPct!(v, digits) : `${Number(v ?? 0).toFixed(digits)}%`,
    fmtRelTime: (ms: number | null | undefined) => I().relTime(ms),
    openModelsWindow,
    openAgentSwitch: (slotOrModel?: string) => openModelsWindow(slotOrModel),
  };

  let handle: UsageHandle | null = null;
  let pending: Promise<UsageHandle> | null = null;
  const featureUrl = '/widgets/usage/index.js';

  const load = (): Promise<UsageHandle> => {
    if (handle) return Promise.resolve(handle);
    if (!pending) {
      pending = (import(featureUrl) as Promise<UsageFeatureMod>)
        .then((m) => {
          handle = m.registerUsageQuotaFeature(host);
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
    kind: 'usage-quota',
    title: 'Usage & Quota',
    splitMenu: true,
    preserveDom: true,
    render: (body, _pane, ctx) => {
      if (handle) handle.renderUsageQuota(body);
      else {
        void load().then((h) => {
          if (body.isConnected && body.dataset.preserveDom === 'usage-quota') {
            h.renderUsageQuota(body);
          }
        });
      }
      if (!ctx?.isUpdate) {
        return () => handle?.unmountUsageQuota(body);
      }
      return undefined;
    },
  });

  if (typeof window !== 'undefined') {
    const sp = new URLSearchParams(window.location.search);
    const reqWin = (sp.get('window') || '').trim();
    const isUsageDeepLink =
      /^(?:usage(?:\s*&\s*quota(?:\s*explorer)?)?)$/i.test(reqWin) ||
      (!reqWin &&
        Boolean(
          sp.get('mode') ||
            sp.get('slot') ||
            sp.get('pool') ||
            sp.get('agent') ||
            sp.get('slots') ||
            sp.get('focus') ||
            sp.get('metric') ||
            sp.get('group') ||
            sp.get('tw'),
        ));
    if (isUsageDeepLink) {
      void load();
    } else {
      const ric = (window as Window & { requestIdleCallback?: (cb: () => void, opts?: { timeout: number }) => void }).requestIdleCallback;
      if (typeof ric === 'function') {
        ric(() => void load(), { timeout: 1500 });
      } else {
        window.setTimeout(() => void load(), 600);
      }
    }
  }
})();
