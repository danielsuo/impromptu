/** Typed contracts for `ui/widgets/friction/` (`CL-17B` Proactive Learning & Friction Diagnosis UI). */

/** Observed friction signal from `plugins/tape/src/friction.rs`. */
export interface FrictionSignal {
  readonly kind: string;
  readonly occurrences: number;
  readonly confidence: number;
  readonly summary: string;
  readonly turns: readonly number[];
  readonly tool_or_target?: string;
  readonly samples?: readonly string[];
}

/** Actionable learning suggestion emitted by `tape/diagnose_friction`. */
export interface LearningSuggestion {
  readonly key: string;
  readonly kind: 'decision' | 'skill' | 'simplification' | string;
  readonly title: string;
  readonly rationale: string;
  readonly action_hint: string;
  readonly confidence: number;
  readonly signal_kinds: readonly string[];
  readonly dismissed?: boolean;
}

/** Contextual learning tip tied to observed workflow friction. */
export interface ContextualTip {
  readonly key: string;
  readonly category: string;
  readonly title: string;
  readonly body: string;
  readonly trigger_signal: string;
  readonly dismissed?: boolean;
}

/** Full diagnosis report returned by `tape/diagnose_friction`. */
export interface FrictionDiagnosisReport {
  readonly agent_id?: string;
  readonly turns_analyzed: number;
  readonly events_analyzed: number;
  readonly tape_nodes_analyzed: number;
  readonly skills_used_count: number;
  readonly friction_score: number;
  readonly signals: readonly FrictionSignal[];
  readonly suggestions: readonly LearningSuggestion[];
  readonly tips: readonly ContextualTip[];
  readonly summary: string;
}

/** Envelope returned by `GET /api/friction`. */
export interface FrictionApiResponse {
  readonly ok: boolean;
  readonly store_id: string;
  readonly rpc_available: boolean;
  readonly active_count: number;
  readonly dismissed_count: number;
  readonly dismissed_keys: readonly string[];
  readonly report: FrictionDiagnosisReport;
}

/** Public controller handle for the collapsible Friction & Learning Insights drawer. */
export interface FrictionPaneApi {
  readonly open: () => Promise<void>;
  readonly close: () => void;
  readonly toggle: () => void;
  readonly isOpen: () => boolean;
  readonly refresh: () => Promise<void>;
  readonly activeCount: () => number;
}

/** Host adapter injected by `ui/widgets/bar/` (zero direct `window.*` globals). */
export interface FrictionHostAdapter {
  readonly registerWidget: (desc: WidgetDescriptor) => void;
  readonly api: <T = unknown>(
    path: string,
    init?: ApiRequestOptions,
  ) => Promise<T>;
  readonly toast: (msg: string, level?: ToastLevel) => void;
  readonly getStoreId?: () => string | null;
  readonly onCountChange?: (activeCount: number, score: number) => void;
}
