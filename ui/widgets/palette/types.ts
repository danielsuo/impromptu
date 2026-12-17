/** Typed host boundary for `ui/widgets/palette/*` (zero direct `window.*` globals). */

/** Display group heading for Command Palette results. */
export type OmniGroup = 'Workspaces' | 'Actions' | 'Tags' | 'Nodes';

/** Parsed modifier + key chord returned by `parseChord`. */
export interface ParsedChord {
  mod: boolean;
  ctrl: boolean;
  alt: boolean;
  shift: boolean;
  meta: boolean;
  key: string;
  hasPrimaryMod: boolean;
}

/** Host adapter injected by the shell loader bridge into `registerPaletteFeature`. */
export interface PaletteHostAdapter {
  el: ImpApi['el'];
  getState: () => StoreState;
  api: <T = unknown>(
    path: string,
    opts?: Parameters<ImpApi['api']>[1],
  ) => Promise<ApiResponse<T>>;
  toast: (msg: string, level?: ToastLevel, durationMs?: number) => void;
  refresh: () => Promise<void>;
  emit: (event: string, payload?: unknown, ttlMs?: number) => Promise<void>;
  agentRole: (a: AgentSummary) => string;
  extractPanes: (node: Record<string, unknown> | undefined) => TmuxPane[];
  registerWidget: (desc: WidgetDescriptor) => void;
  runCmd?: (payload: TmuxCmdPayload | string) => Promise<unknown>;
  hardRefresh?: () => Promise<void>;
  closePopup?: () => Promise<void>;
  applySnapshot?: (snapshot: unknown, replace?: boolean) => void;
  openSettings?: () => Promise<boolean>;
  openSettingsSection?: (section: string) => Promise<boolean>;
  getWindowsCache?: () => StoreWindowDesc[] | undefined;
  refreshWindows?: () => Promise<unknown>;
  getSplitKinds?: () => Array<{ kind: string; title: string }>;
  pushNav?: (entry: NavTrailEntry) => void;
  getFeedbackApi?: () => {
    isDevMode?: () => boolean;
    open?: (opts?: FeedbackOpenOptions) => void;
    openTriage?: () => void;
    close?: () => void;
  } | null | undefined;
  tmuxState?: () => {
    state?: { bindings?: Record<string, { chord?: string; command?: string; title?: string }> } | null;
  } | undefined;
  runPaletteCommand?: (id: string, tmuxCtx?: TmuxWidgetContext | null) => Promise<boolean>;
  getOmniPrefill?: () => string | undefined;
  setOmniPrefill?: (prefill: string | undefined) => void;
  registerFloatingHook?: (fn: (layer: HTMLElement, ctx: TmuxWidgetContext) => void) => void;
  mountWidget?: (
    hostEl: HTMLElement,
    pane: TmuxPane,
    ctx: WidgetMountContext,
  ) => void;
  uploadBlob?: (att: ComposerPendingAttachment) => Promise<SlackAttachment>;
  onCoreReady?: (core: ImpCommandPaletteCore, api: CommandPaletteApi) => void;
  onShortcutsReady?: (api: ImpShortcutsApi) => void;
}

/** Handle returned by `registerPaletteFeature`. */
export interface PaletteFeatureHandle {
  core: ImpCommandPaletteCore;
  commands: CommandPaletteApi;
  shortcuts: ImpShortcutsApi;
}
