/** Mood classification derived from live swarm agent & task state. */
export type PetMood = 'attention' | 'working' | 'calm' | 'sleeping';

/** Severity level when the companion mood is `attention`. */
export type PetSeverity = 'warn' | 'bad' | 'neutral';

/** Persisted user preferences for the Swarm Companion. */
export interface PetPrefs {
  quiet: boolean;
}

/** Highlighted agent row rendered inside the Swarm Companion surface. */
export interface PetHighlight {
  id: string;
  bucket: 'attention' | 'working';
  statusLabel: string;
  detail: string;
}

/** Derived swarm mood snapshot for the topbar pill, popover, and pane. */
export interface SwarmMoodSnapshot {
  mood: PetMood;
  severity: PetSeverity;
  pillText: string;
  pillCount: string;
  headline: string;
  subline: string;
  counts: {
    attention: number;
    working: number;
    idle: number;
    offline: number;
    total: number;
    tasksInProgress: number;
    tasksInReview: number;
    tasksTodo: number;
  };
  highlights: PetHighlight[];
}

/** Public `window.IMP_PET` handle API. */
export interface PetPublicApi {
  open: () => void;
  close: () => void;
  toggle: () => void;
  setQuiet: (quiet: boolean) => void;
  pat: () => void;
  state: () => SwarmMoodSnapshot;
  prefs: () => PetPrefs;
}

/** Motion helpers optionally provided by the UI shell. */
export interface PetMotionApi {
  animateEnter?: (
    el: Element,
    preset: string,
    opts?: { durationMs?: number },
  ) => unknown;
  animateDismiss?: (
    el: Element,
    preset: string,
    onDone?: () => void,
    opts?: { durationMs?: number },
  ) => unknown;
  cancelMotion?: (el: Element) => void;
}

/** Typed host boundary for `ui/widgets/pet/*` (zero direct `window.*` globals). */
export interface PetHostAdapter {
  el: ImpApi['el'];
  state: () => StoreState | null | undefined;
  fmtNumber: (n: number) => string;
  extractPanes: (root: unknown) => TmuxPane[];
  getTmuxState: () => Promise<Record<string, unknown> | null>;
  runCmd: (payload: TmuxCmdPayload) => Promise<void>;
  emit: (kind: string, payload: Record<string, unknown>, priority?: number) => Promise<void>;
  refresh: () => Promise<void>;
  pushNav: (entry: { label: string; windowId: string; focusAgentId?: string }) => void;
  motion: () => PetMotionApi | undefined;
  isFeedbackOverlayActive: () => boolean;
  isFeedbackInteractionTarget: (node: Node) => boolean;
  registerWidget: (desc: WidgetDescriptor) => void;
}

/** Handle returned by `registerPetFeature(host)`. */
export interface PetFeatureHandle {
  api: PetPublicApi;
  mountHost: (hostEl: HTMLElement) => void;
  renderPane: (body: HTMLElement) => void;
  scheduleSync: () => void;
}
