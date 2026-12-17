/** Typed contracts for `ui/widgets/onboarding/` (Getting Started tour & interactive checklist). */

/** Canonical onboarding checklist step identifier. */
export type OnboardingStepId = 'palette' | 'inspector' | 'windows' | 'plugins';

/** Persisted onboarding state returned by `GET/POST /api/onboarding`. */
export interface OnboardingState {
  readonly ok?: boolean;
  readonly store_id?: string;
  readonly dismissed: boolean;
  readonly completed_steps: readonly OnboardingStepId[];
  readonly total_steps: number;
  readonly updated_ms: number;
}

/** Public controller handle for the collapsible Getting Started drawer & dockable widget. */
export interface OnboardingPaneApi {
  readonly open: () => Promise<void>;
  readonly close: () => void;
  readonly toggle: () => void;
  readonly isOpen: () => boolean;
  readonly refresh: () => Promise<void>;
  readonly reset: () => Promise<void>;
  readonly dismiss: () => Promise<void>;
  readonly getState: () => OnboardingState;
}

/** Host adapter injected by `ui/widgets/bar/` (zero direct `window.IMP*` globals). */
export interface OnboardingHostAdapter {
  readonly registerWidget: (desc: WidgetDescriptor) => void;
  readonly api: <T = unknown>(
    path: string,
    init?: ApiRequestOptions,
  ) => Promise<T>;
  readonly toast: (msg: string, level?: ToastLevel) => void;
  readonly getStoreId?: () => string | null;
  readonly openCommandPalette?: (prefill?: string) => void;
  readonly openInspector?: (section?: string) => void;
  readonly openPlugins?: () => void;
  readonly onStateChange?: (state: OnboardingState) => void;
  readonly onOpenChange?: (isOpen: boolean) => void;
}
