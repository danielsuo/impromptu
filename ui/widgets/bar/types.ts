/** Typed host boundary for `ui/widgets/bar/*` (zero direct `window.*` globals). */

/** Mode for the topbar Update & Hot-Restart dialog. */
export type UpdateDialogMode = 'inspect' | 'upgrade' | 'restart';

/** Presentation view for the topbar Info / Update dialog. */
export type UpdateDialogView = 'info' | 'update';

/** Server update status snapshot exposed by `IMP_PLUGIN_BAR_DATA`. */
export interface BarUpdateStatus {
  available?: boolean;
  current?: string | null;
  latest?: string | null;
  channel?: string | null;
  summary?: string | null;
  can_apply?: boolean;
  status?: string | null;
  stage?: string | null;
  started_at_ms?: number | null;
  error?: string | null;
  logs?: string[];
  disabled_reason?: string | null;
}

/** Plugin & upgrade snapshot consumed by `ui/widgets/bar/*`. */
export interface PluginBarSnapshot {
  pluginLayouts: Array<{ id: string; plugin: string; name: string }>;
  openableWidgets: Array<{ kind: string; title?: string; plugin: string }>;
  applyLayout: (id: string) => Promise<void>;
  openWidget: (kind: string) => Promise<void>;
  updateStatus?: BarUpdateStatus | null;
  upgradeEnabled?: boolean;
  allowRestart?: boolean;
  upgradeBusy?: boolean;
  upgradeLogs?: string[];
  pendingReloadKey?: string | null;
  pendingReloadSummary?: string | null;
  bootId?: string | null;
  uiVersion?: string | null;
  checkForUpdates: () => Promise<void>;
  applyUpgrade: () => Promise<{ ok: boolean; restarting?: boolean; error?: string; logs?: string[] }>;
  restartServer: () => Promise<{ ok: boolean; restarting?: boolean; error?: string; logs?: string[] }>;
  hotReloadFrontend: () => Promise<void>;
}

/** Public `IMP_BAR` API exposed by the bar feature slice. */
export interface BarWindowApi {
  mountRollup: (
    container: HTMLElement,
    items: ImpBarRollupItem[],
    ctx: TmuxWidgetContext,
    opts?: { preserveDom?: boolean },
  ) => void;
  mkBtn: (
    label: string,
    attrs: Record<string, string | null | undefined>,
    onClick: (e: MouseEvent) => void,
  ) => HTMLButtonElement;
  svgEl: (pathAttrs: Array<Record<string, string>>, viewBox?: string) => SVGSVGElement;
  activateWindow: (id: string, storeId?: string) => Promise<boolean>;
  refreshWindowBarHosts?: () => void;
  jumpTrail?: (idx: number) => Promise<void>;
}

/** Extended `IMP_NAV` history API exposed by `ui/widgets/bar/floating.ts`. */
export interface ExtendedFloatingNavApi extends NonNullable<Window['IMP_NAV']> {
  allEntries?: () => NavTrailEntry[];
  cursor?: () => number;
  canForward?: () => boolean;
  forward?: () => Promise<void>;
  replaceInitial?: (entry: NavTrailEntry) => void;
}

/** Host adapter injected by the shell loader bridge into `registerBarFeature`. */
export interface BarHostAdapter {
  el: ImpApi['el'];
  getState: () => StoreState;
  api: <T = unknown>(
    path: string,
    opts?: Parameters<ImpApi['api']>[1],
  ) => Promise<ApiResponse<T>>;
  uploadBlob?: (
    file: File,
    storeId: string | null,
  ) => Promise<{ blob_sha256: string; mime_type: string; filename: string; uri: string }>;
  toast: (msg: string, level?: ToastLevel, durationMs?: number) => void;
  popup: (
    kind: string,
    title: string,
    spec?: Record<string, unknown> | null,
    opts?: ShellOverlayOpenOptions,
  ) => Promise<void> | void;
  extractPanes: (node: Record<string, unknown> | undefined) => TmuxPane[];
  storesFilter: () => 'active' | 'all';
  setStoresFilter: (filter: 'active' | 'all') => Promise<void>;
  registerWidget: (desc: WidgetDescriptor) => void;
  registerDecorator?: (dec: WidgetDecorator) => void;
  mountWidget?: (
    host: HTMLElement,
    pane: TmuxPane,
    ctx: TmuxWidgetContext,
    fallbackPane?: TmuxPane,
  ) => void;
  runCmd?: (payload: TmuxCmdPayload | string) => Promise<unknown>;
  hardRefresh?: () => Promise<void>;
  applySnapshot?: (snapshot: unknown, replace?: boolean) => void;
  rerender?: () => void;
  getTmuxState?: () => { state?: unknown } | null | undefined;
  stageOptimisticWindow?: (winId: string) => boolean;
  preCaptureStageScroll?: () => void;
  effectiveWindowId?: (rawWinId?: string | null) => string | null | undefined;
  clearExplicitWinGuard?: () => void;
  setPendingWindowSlide?: (slide: Window['IMP_PENDING_WIN_SLIDE']) => void;
  getPluginBarData?: () => PluginBarSnapshot | null | undefined;
  getWindowsCache?: () => StoreWindowDesc[] | undefined;
  refreshWindows?: () => Promise<unknown>;
  openSettings?: () => Promise<boolean>;
  openSettingsSection?: (section: string) => Promise<boolean>;
  openFeedback?: (opts?: FeedbackOpenOptions) => void;
  createBugIconSvg?: (opts?: BugIconOptions) => SVGSVGElement | null | undefined;
  getShortcuts?: () => ImpShortcutsApi | null | undefined;
  getNavApi?: () => ExtendedFloatingNavApi | null | undefined;
  getBackHandlerStatus?: () => {
    hasHandlers: boolean;
    runTop: () => Promise<boolean>;
  };
  mountPetSlot?: (host: HTMLElement) => void;
  registerCommandProvider?: (provider: CommandProvider) => () => void;
  getSplitKinds?: () => Array<{ kind: string; title: string }>;
  setSplitKinds?: (kinds: Array<{ kind: string; title: string }>) => void;
  onBarReady?: (barApi: BarWindowApi) => void;
  onOptimisticReady?: (api: { selectWindow: (winId: string) => () => void }) => void;
  onNavReady?: (
    navApi: ExtendedFloatingNavApi,
    onNav: (
      eventKind: string,
      payload: Record<string, unknown>,
      navCtx?: Partial<TmuxWidgetContext>,
    ) => void,
  ) => void;
  onFloatingHooksReady?: (
    cleanupFn: (layer: HTMLElement, ctx?: TmuxWidgetContext) => void,
  ) => void;
}

/** Handle returned by `registerBarFeature`. */
export interface BarFeatureHandle {
  barApi: BarWindowApi;
  auxApi: NonNullable<Window['IMP_AUX']>;
  inboxApi: NonNullable<Window['IMP_INBOX']>;
  branchesApi: NonNullable<Window['IMP_BRANCHES']>;
  navApi: ExtendedFloatingNavApi;
  pushToast: (text: string, level?: ToastLevel, durationMs?: number) => void;
  openUpdateDialog: (opts?: { mode?: UpdateDialogMode; view?: UpdateDialogView; anchor?: HTMLElement }) => void;
  refreshHeaderActions: () => void;
  refreshWindowBarHosts: () => void;
}
