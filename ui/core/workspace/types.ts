/** Declarative chrome mode (`'pane' | 'window' | 'none'`) for windows and panes. */
export type ChromeMode = TmuxChromeMode;
/** Optional tonal surface tier (`'canvas' | 'low' | 'base' | 'high'`) from `tokens.css`. */
export type PaneSurface = TmuxPaneSurface;
export type CollapseMode = 'none' | 'vertical' | 'left' | 'right';
export type ActiveCollapseMode = Exclude<CollapseMode, 'none'>;
export type PaneSvgKind =
  | 'grip'
  | 'split-h'
  | 'split-v'
  | 'zoom'
  | 'unzoom'
  | 'popout'
  | 'feedback'
  | 'close'
  | 'more'
  | 'chev-left'
  | 'chev-right'
  | 'chev-down';

export interface SavedDraft {
  paneId: string;
  tag: 'INPUT' | 'TEXTAREA' | 'CONTENTEDITABLE';
  indexInPane: number;
  value: string;
  selStart: number | null;
  selEnd: number | null;
}

export interface TrailPaneRef {
  windowId: string;
  paneId: string;
}

export interface BackHandlerSlot {
  id: number;
  seq: number | null;
}

export type HistoryOp =
  | { kind: 'push'; seq: number; overlay?: string; cancelId?: number }
  | { kind: 'replace'; seq: number; overlay?: string }
  | { kind: 'go'; delta: number; expectedSeq: number };

export interface SwipeStageCtx {
  mode: 'pane-tabs' | 'slack-nav' | 'window-tabs' | 'none';
  win: TmuxWindowRef;
  panes: TmuxPane[];
  activePaneId: string;
  activePaneKind: string;
  helpers: TmuxStageHelpers | null;
  shell: HTMLElement;
}

export type DragMode = 'pane-multi' | 'pane-to-pill' | 'pill';

export interface SlotRecord {
  id: string;
  label: string;
  rect: DOMRect;
  slotEl: HTMLElement;
  paneEl: HTMLElement;
  originMarker?: Comment;
}

export interface DragSession {
  mode: DragMode;
  inputKind: 'touch' | 'pointer';
  pointerId: number;
  touchId: number | null;
  pointerType: string;
  fromGrip: boolean;
  slopPx: number;
  startX: number;
  startY: number;
  lastClientX: number;
  lastClientY: number;
  dragEl: HTMLElement;
  srcId: string;
  started: boolean;
  captured: boolean;
  allowImmediateTouchDrag: boolean;
  holdTimer: number | null;
  autoScrollRaf: number | null;
  slots: SlotRecord[];
  switcherEl: HTMLElement | null;
  scrollContainer: HTMLElement | null;
  startScrollTop: number;
  srcSlot: HTMLElement | null;
  placeholder: HTMLElement | null;
  hoverTargetId: string | null;
  scale: number;
  transformOrigin: string;
}

export type DragSessionSeed = Pick<
  DragSession,
  | 'mode'
  | 'inputKind'
  | 'pointerId'
  | 'touchId'
  | 'pointerType'
  | 'fromGrip'
  | 'slopPx'
  | 'startX'
  | 'startY'
  | 'dragEl'
  | 'srcId'
  | 'allowImmediateTouchDrag'
  | 'switcherEl'
  | 'scale'
  | 'transformOrigin'
>;

export interface ImpBackBridge {
  register: (handler: () => boolean | void | Promise<boolean | void>) => () => void;
  runTop: () => Promise<boolean>;
  hasHandlers: () => boolean;
  notifyChange: () => void;
}

export interface ExtendedNavApi {
  trail: () => NavTrailEntry[];
  allEntries?: () => NavTrailEntry[];
  cursor?: () => number;
  canForward?: () => boolean;
  forward?: () => Promise<void>;
  push: (entry: NavTrailEntry) => void;
  back: () => Promise<void>;
  jump: (idx: number) => Promise<void>;
  registerBackHandler?: (handler: () => boolean | void | Promise<boolean | void>) => () => void;
  replaceInitial?: (entry: NavTrailEntry) => void;
}

export interface PendingWinSlide {
  targetWinId: string;
  dir: -1 | 1;
  distancePx?: number;
  until: number;
}

export interface PendingPaneSlide {
  winId: string;
  targetPaneId: string;
  dir: -1 | 1;
  distancePx?: number;
  until: number;
}

export interface FeedbackPaneBridge {
  open?: (opts: { targetEl?: HTMLElement | null; pane?: FeedbackPaneContext | null }) => void;
  decoratePanes?: (stage: HTMLElement, win?: TmuxWindowRef | null) => void;
  resolvePaneContext?: (paneEl: HTMLElement, win?: TmuxWindowRef | null) => FeedbackPaneContext | null;
}

export interface DetachedPaneEntry {
  paneEl: HTMLElement;
  kind: string;
  innerScrolls: Array<{ el: HTMLElement; top: number; left: number }>;
}

export interface WorkspaceDragHandle {
  bindStage: (stage: HTMLElement) => void;
  syncContext: (ctx: ImpPaneDragContext) => void;
  isDragging: () => boolean;
  isActive: () => boolean;
  cancelPending: () => void;
  deferRender: () => void;
  destroy: () => void;
}

export interface WorkspaceHostAdapter {
  state: () => StoreState | null | undefined;
  tmuxState: () => { state?: Record<string, unknown> | null; events?: unknown[] } | null | undefined;
  getRunCmd: () => ((payload: TmuxCmdPayload | string) => unknown | Promise<unknown>) | undefined;
  setRunCmd: (fn: (payload: TmuxCmdPayload | string) => Promise<void>) => void;
  installRunCmdSetter: (onAssigned: () => void) => void;
  getRerender: () => (() => void) | undefined;
  setRerender: (fn: () => void) => void;
  getOnNav: () =>
    | ((eventKind: string, payload: Record<string, unknown>, navCtx?: Partial<TmuxWidgetContext>) => void)
    | undefined;
  setOnNav: (
    fn: (eventKind: string, payload: Record<string, unknown>, navCtx?: Partial<TmuxWidgetContext>) => void,
  ) => void;
  mountWidget: (body: HTMLElement, pane: TmuxPane, ctx: TmuxWidgetContext, fallback?: TmuxPane) => boolean;
  hasMountWidget: () => boolean;
  setCurrentMountMeta: (meta: { paneId: string; isUpdate: boolean; signal: AbortSignal } | null) => void;
  runHeaderDecorators: (paneEl: HTMLElement, pane: TmuxPane, ctx: TmuxWidgetContext) => void;
  splitKinds: () => Array<{ kind: string; title?: string }>;
  nav: () => ExtendedNavApi | undefined;
  backBridge: () => ImpBackBridge | undefined;
  feedback: () => FeedbackPaneBridge | undefined;
  barOptimisticSelectWindow: (winId: string) => (() => void) | undefined;
  markExplicitTmuxAction: (
    snap?: { state?: Record<string, unknown> | null; events?: unknown[] } | null,
  ) => void;
  syncLastEventText: () => void;
  getPendingWinSlide: () => PendingWinSlide | null | undefined;
  setPendingWinSlide: (slide: PendingWinSlide | null) => void;
  getFloating: () => Array<TmuxFloatingDesc | ((...args: unknown[]) => unknown)>;
  setFloating: (items: Array<TmuxFloatingDesc | ((...args: unknown[]) => unknown)>) => void;
  closePopup: () => Promise<void>;
  emit: (kind: string, payload?: Record<string, unknown>, priority?: number) => Promise<unknown>;
  getDrag: () => WorkspaceDragHandle | undefined;
}

/** Input specification for opening a shell drawer, bottom sheet, modal, or pane popout. */
export interface WorkspaceOverlaySpec extends ShellOverlayOpenOptions {
  kind: string;
  title?: string;
  spec?: Record<string, unknown> | null;
}

/** Read-only descriptor of an open shell overlay returned by `WorkspaceOverlayHandle.list()`. */
export interface WorkspaceOverlayEntry {
  readonly id: string;
  readonly kind: string;
  readonly title: string;
  readonly mode: ShellOverlayMode;
  readonly side: PopupSide;
  readonly sourcePaneId?: string;
  readonly sourceWindowId?: string;
}

/** Controller handle for the unified workspace drawer, bottom-sheet, and pane-popout stack. */
export interface WorkspaceOverlayHandle {
  open: (spec: WorkspaceOverlaySpec) => string;
  openDrawer: (spec: Omit<WorkspaceOverlaySpec, 'mode'>) => string;
  openSheet: (spec: Omit<WorkspaceOverlaySpec, 'mode'>) => string;
  popoutPane: (
    paneId?: string | null,
    opts?: Omit<ShellOverlayOpenOptions, 'sourcePaneId'>,
  ) => string | null;
  close: (id?: string) => boolean;
  closeTop: () => boolean;
  closeAll: () => void;
  isOpen: (id?: string) => boolean;
  list: () => WorkspaceOverlayEntry[];
  sync: () => void;
  destroy: () => void;
}

export interface WorkspaceFeatureHandle {
  renderStage: (stage: HTMLElement, rawWin: TmuxWindowRef, rawHelpers: TmuxStageHelpers) => void;
  preCaptureStageScroll?: () => void;
  getViewportMode: (width?: number) => ViewportMode;
  optimisticStageWindow: (winId: string) => boolean;
  effectiveWindowId: (rawWinId?: string | null) => string | null | undefined;
  clearExplicitWinGuard: () => void;
  wrapNavHooks: () => void;
  wrapTmuxHooks: () => void;
  drag: WorkspaceDragHandle;
  overlay: WorkspaceOverlayHandle;
  viewState?: {
    read: () => unknown;
    patch: (patch: Record<string, unknown>) => unknown;
    urlParams: () => unknown;
  };
  destroy: () => void;
}

export interface WorkspaceState {
  currentMode: ViewportMode;
  lastNarrow768: boolean;
  readonly foldRatios: Map<string, number>;
  readonly phoneStackWeights: Map<string, number[]>;
  readonly phoneStackModeByWin: Map<string, boolean>;
  readonly lastCompanionByWin: Map<string, string>;
  readonly pinnedCompanionByWin: Map<string, { activeId: string; companionId: string }>;
  readonly lastVisiblePanes: Set<string>;
  readonly savedScroll: Map<string, { top: number; left: number }>;
  readonly savedStackScroll: Map<string, number>;
  readonly collapsedPanes: Map<string, ActiveCollapseMode>;
  readonly paneAbortControllers: Map<string, AbortController>;
  readonly phoneDetachedPaneCache: Map<string, DetachedPaneEntry>;
  readonly paneSwitcherIndicators: WeakMap<HTMLElement, SlidingIndicatorHandle>;
  readonly swipeStageCtxMap: WeakMap<HTMLElement, SwipeStageCtx>;
  readonly swipeStageBound: WeakSet<HTMLElement>;
  pendingPaneSlide: PendingPaneSlide | null;
  trailPanes: TrailPaneRef[];
  restoringTrail: boolean;
  navWrapped: boolean;
  pendingFocusPaneId: string | null;
  latestWin: TmuxWindowRef | null;
  latestStageHelpers: TmuxStageHelpers | null;
  optimisticStageConfirmKey: string | null;
  optimisticStageUntil: number;
  pendingOptimisticWin: { id: string; until: number } | null;
  pendingOptimisticPane: { winId: string; paneId: string; until: number } | null;
  selectPaneSeq: number;
  runCmdSeq: number;
  runCmdBusy: number;
  runCmdInFlight: Promise<unknown>;
  explicitWinGuard: { win: TmuxWindowRef; until: number } | null;
  tmuxHooksWrapped: boolean;
  tmuxRunCmdSetterInstalled: boolean;
  readonly navHistorySession: string;
  trailSeqs: number[];
  nextHistorySeq: number;
  currentHistorySeq: number;
  nextBackSlotId: number;
  readonly backHandlerSlots: BackHandlerSlot[];
  unregisterOmniBack: (() => void) | null;
  bridgeWrapped: boolean;
  readonly historyQueue: HistoryOp[];
  inFlightPop: { expectedSeq: number; timer: number } | null;
  handlingPopstate: boolean;
  popstateListenerAttached: boolean;
  slackBackCaptureAttached: boolean;
  activeNavJumpSeq: number;
  activeJumpTargetWinId: string | null;
  initialSlackChannel: string | null;
  lastSyncedTopSig: string;
  bootRestoreDone: boolean;
  bootRestoring: boolean;
  bootTargetWinId: string | null;
  bootHoldUntil: number;
  lastPersistedViewSig: string;
  suppressedRestoreNav: {
    windowId: string;
    channelTag: string | null;
    threadRootId: string | null;
    until: number;
  } | null;
}
