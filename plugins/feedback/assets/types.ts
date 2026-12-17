/** Typed host boundary for `plugins/feedback/assets/*` (zero direct `window.*` globals). */

/** Public `IMP_FEEDBACK` runtime API exposed by `plugins/feedback/assets/`. */
export type FeedbackRuntimeApi = NonNullable<Window['IMP_FEEDBACK']> & {
  resolvePaneContext: (
    paneEl: HTMLElement,
    win?: TmuxWindowRef | null,
  ) => FeedbackPaneContext;
  openTriage: () => void;
};

/** Host adapter injected by the shell loader bridge into `registerFeedbackFeature`. */
export interface FeedbackHostAdapter {
  el: ImpApi['el'];
  api: ImpApi['api'];
  getState: () => StoreState;
  toast?: (text: string, level?: ToastLevel, durationMs?: number) => void;
  extractPanes: (node: Record<string, unknown> | undefined) => TmuxPane[];
  popup: (
    kind: string,
    title: string,
    spec?: Record<string, unknown> | null,
  ) => Promise<void> | void;
  closePopup: () => Promise<void> | void;
  registerWidget: (desc: WidgetDescriptor) => void;
  createFeedbackModal?: (cfg: FeedbackModalConfig) => ImpFeedbackModalElement;
  mountFeedbackComposer?: (
    host: HTMLElement,
    ctx: TmuxWidgetContext,
    opts?: FeedbackComposerOptions,
  ) => FeedbackComposerController;
  onApiReady?: (api: FeedbackRuntimeApi) => void;
}

/** Handle returned by `registerFeedbackFeature`. */
export interface FeedbackFeatureHandle {
  api: FeedbackRuntimeApi;
  isDevMode: () => boolean;
  setDevMode: (enabled: boolean) => void;
  open: (opts?: FeedbackOpenOptions) => void;
  openTriage: () => void;
  close: () => void;
  isOpen: () => boolean;
  resolvePaneContext: (
    paneEl: HTMLElement,
    win?: TmuxWindowRef | null,
  ) => FeedbackPaneContext;
}
