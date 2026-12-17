import { animateIconAction, type MotionIconHandle } from '@imp/motion';
import { ensureFeedbackFabStyles } from './feedback_fab';
import { mountFeedbackTriage } from './feedback_triage';
import { ensureFeedbackHostStyles } from './styles';
import type {
  FeedbackFeatureHandle,
  FeedbackHostAdapter,
  FeedbackRuntimeApi,
} from './types';

/** Event dispatched when developer feedback mode toggles. */
export const DEV_MODE_EVENT = 'imp-dev-mode-change';
/** Event dispatched when the feedback modal opens or closes. */
export const FEEDBACK_OPEN_EVENT = 'imp:feedback-open';

/** Registers the `feedback` widget and creates the `FeedbackFeatureHandle` controller. */
export function createFeedbackHost(host: FeedbackHostAdapter): FeedbackFeatureHandle {
  ensureFeedbackHostStyles();
  ensureFeedbackFabStyles();

  let devModeOverride: boolean | null = null;
  let lastServerDevMode: boolean | undefined;
  let modalRef: ImpFeedbackModalElement | null = null;
  let activeTriagePopupDispose: (() => void) | null = null;

  function readServerDevMode(): boolean | undefined {
    const raw = host.getState()?.feedback?.developer_mode;
    return typeof raw === 'boolean' ? raw : undefined;
  }

  function syncServerDevMode(): void {
    const srv = readServerDevMode();
    if (srv === undefined) return;
    if (lastServerDevMode === undefined) {
      lastServerDevMode = srv;
      return;
    }
    if (srv !== lastServerDevMode) {
      lastServerDevMode = srv;
      devModeOverride = null;
      if (typeof window !== 'undefined') {
        window.dispatchEvent(new CustomEvent(DEV_MODE_EVENT, { detail: { enabled: srv } }));
      }
    }
  }

  function isDevMode(): boolean {
    syncServerDevMode();
    return devModeOverride !== null ? devModeOverride : Boolean(readServerDevMode());
  }

  function setDevMode(enabled: boolean): void {
    const next = Boolean(enabled);
    devModeOverride = next;
    if (typeof window !== 'undefined') {
      window.dispatchEvent(new CustomEvent(DEV_MODE_EVENT, { detail: { enabled: next } }));
    }
  }

  function findPaneModel(win: TmuxWindowRef | null | undefined, paneId: string): TmuxPane | null {
    if (!win?.root || !paneId) return null;
    const panes = host.extractPanes(win.root) || [];
    return panes.find((p) => p.id === paneId) || null;
  }

  function resolvePluginId(widgetKind: string, paneModel: TmuxPane | null): string | undefined {
    const spec = paneModel?.spec;
    if (spec && typeof spec.pluginName === 'string' && spec.pluginName.trim()) {
      return spec.pluginName.trim();
    }
    if (!widgetKind) return undefined;
    const st = host.getState();
    const list = Array.isArray(st?.plugin_widgets) ? st.plugin_widgets : [];
    const hit = list.find(
      (w) => w && (w.kind === widgetKind || (w.plugin && `${w.plugin}:${w.kind}` === widgetKind)),
    );
    return hit?.plugin ? String(hit.plugin) : undefined;
  }

  function resolvePaneContext(
    paneEl: HTMLElement,
    win?: TmuxWindowRef | null,
  ): FeedbackPaneContext {
    const paneId = paneEl.dataset.paneId || '';
    const paneModel = findPaneModel(win, paneId);
    const widget = paneModel?.kind || paneEl.dataset.paneKind || '';
    const domTitle = paneEl.querySelector<HTMLElement>('.pane-title')?.textContent?.trim() || '';
    const title = paneModel?.title || domTitle || paneId;
    const pluginId = resolvePluginId(widget, paneModel);
    const winName = win?.name || '';
    const winId = win?.id || '';
    const out: FeedbackPaneContext = {
      pane_id: paneId,
      widget,
    };
    if (title) out.title = title;
    if (winName || winId) out.window = winName || winId;
    if (winId) out.window_id = winId;
    if (pluginId) out.plugin_id = pluginId;
    return out;
  }

  function renderFloatingFeedbackHost(body: HTMLElement, ctx: TmuxWidgetContext): void {
    if (body.dataset.preserveDom === 'feedback' && body.querySelector('[data-feedback-host="1"]')) {
      if (modalRef) modalRef.config = { ...modalRef.config, context: ctx };
      document.documentElement.style.setProperty('--imp-fab-clearance', '0px');
      return;
    }
    if (typeof host.createFeedbackModal !== 'function') {
      return;
    }
    body.dataset.preserveDom = 'feedback';
    body.innerHTML = '';
    const root = host.el('div', { class: 'w-fb-float-root', 'data-feedback-host': '1' });
    const modalEl = host.createFeedbackModal({
      context: ctx,
      autoCapture: true,
      onOpenChange: (open) => {
        if (!open && modalRef && (modalRef.config.targetEl || modalRef.config.pane)) {
          modalRef.config = { ...modalRef.config, targetEl: null, pane: null };
        }
        document.documentElement.style.setProperty('--imp-fab-clearance', '0px');
      },
    });
    modalRef = modalEl;
    root.append(modalEl);
    body.appendChild(root);
    document.documentElement.style.setProperty('--imp-fab-clearance', '0px');
  }

  function open(opts?: FeedbackOpenOptions): void {
    const scurryHandles: MotionIconHandle[] = [];
    if (typeof document !== 'undefined') {
      document
        .querySelectorAll<HTMLElement>(
          'button[data-action="mobile-feedback"], .w-feedback-btn',
        )
        .forEach((btn) => {
          scurryHandles.push(
            animateIconAction(btn, 'bug-scurry', {
              mode: 'busy',
              minDurationMs: 420,
            }),
          );
        });
    }
    const targetEl = opts?.targetEl ?? null;
    const pane = opts?.pane ?? null;
    if (opts?.mode === 'triage') {
      modalRef?.close();
      void host.popup('feedback-triage', 'Feedback Triage', pane ? { pane } : null);
    } else if (modalRef) {
      modalRef.config = { ...modalRef.config, targetEl, pane };
      modalRef.open();
    } else {
      void host.popup('feedback', 'Send Feedback', pane ? { pane } : null);
    }
    if (typeof requestAnimationFrame === 'function') {
      requestAnimationFrame(() => {
        for (const h of scurryHandles) h.stop();
      });
    } else {
      for (const h of scurryHandles) h.stop();
    }
  }

  function openTriage(): void {
    open({ mode: 'triage' });
  }

  function close(): void {
    modalRef?.close();
    activeTriagePopupDispose?.();
    activeTriagePopupDispose = null;
    if (
      typeof document !== 'undefined' &&
      document.querySelector('imp-popup[data-popup-kind="feedback-triage"]')
    ) {
      void host.closePopup();
    }
  }

  function isOpen(): boolean {
    return Boolean(
      modalRef?.isOpen() ||
        (typeof document !== 'undefined' &&
          document.querySelector('imp-popup[data-popup-kind="feedback-triage"].is-open')),
    );
  }

  host.registerWidget({
    kind: 'feedback',
    title: 'Feedback',
    splitMenu: true,
    render: (body: HTMLElement, pane: TmuxPane, ctx: WidgetMountContext) => {
      if (pane?.floating && pane?.spec?.mode === 'floating') {
        renderFloatingFeedbackHost(body, ctx);
        return;
      }
      if (typeof host.mountFeedbackComposer !== 'function') return;
      body.innerHTML = '';
      const wrap = host.el('div', { class: 'w-fb-pane-wrap', 'data-feedback-pane': '1' });
      body.appendChild(wrap);
      const paneCtx = (pane?.spec?.pane as FeedbackPaneContext | null | undefined) ?? null;
      const targetEl = paneCtx?.pane_id
        ? document.querySelector<HTMLElement>(
            `#stage .pane[data-pane-id="${CSS.escape(paneCtx.pane_id)}"]`,
          )
        : null;
      host.mountFeedbackComposer(wrap, ctx, {
        autoCapture: false,
        targetEl,
        pane: paneCtx,
        onClose: pane?.id === 'popup' ? () => void host.closePopup() : undefined,
      });
    },
  });

  const triageCleanupByBody = new WeakMap<HTMLElement, () => void>();
  host.registerWidget({
    kind: 'feedback-triage',
    title: 'Feedback Triage',
    splitMenu: true,
    render: (body: HTMLElement, pane: TmuxPane, ctx: WidgetMountContext) => {
      triageCleanupByBody.get(body)?.();
      if (body.closest('imp-popup.is-leaving, imp-popup[hidden]')) return;
      const isPopup =
        pane?.id === 'popup' ||
        pane?.id === 'popup-inner' ||
        Boolean(body.closest('.w-popup-body'));
      const dispose = mountFeedbackTriage(body, host, {
        onSwitchToCompose: () => {
          if (isPopup) {
            dispose();
            if (activeTriagePopupDispose === dispose) activeTriagePopupDispose = null;
            void (ctx.closePopup ? ctx.closePopup() : host.closePopup());
          }
          open();
        },
      });
      triageCleanupByBody.set(body, dispose);
      if (isPopup) activeTriagePopupDispose = dispose;
      if (ctx?.signal) {
        const cleanup = (): void => {
          dispose();
          if (activeTriagePopupDispose === dispose) activeTriagePopupDispose = null;
        };
        if (ctx.signal.aborted) cleanup();
        else ctx.signal.addEventListener('abort', cleanup, { once: true });
      }
    },
  });

  const api: FeedbackRuntimeApi = {
    isDevMode,
    setDevMode,
    open,
    openTriage,
    close,
    isOpen,
    decoratePanes: () => {},
    resolvePaneContext,
  };
  host.onApiReady?.(api);

  if (typeof document !== 'undefined') {
    document.addEventListener('imp:state', syncServerDevMode);
    document.addEventListener(
      'mousedown',
      (ev: MouseEvent) => {
        if (ev.button !== 0 || !(ev.target instanceof Element)) return;
        if (
          ev.target.closest(
            'button[data-action="mobile-feedback"], [data-feedback-btn="1"], .w-feedback-btn',
          )
        ) {
          ev.preventDefault();
        }
      },
      true,
    );
  }
  if (typeof window !== 'undefined') {
    window.addEventListener(FEEDBACK_OPEN_EVENT, () => open());
  }

  return {
    api,
    isDevMode,
    setDevMode,
    open,
    openTriage,
    close,
    isOpen,
    resolvePaneContext,
  };
}
