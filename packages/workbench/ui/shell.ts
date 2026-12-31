// workbench.shell — Canonical Workbench shell (`/`, `specs/workbench.md`).
import { type EventSourceLike, type ImpClient, createImpClient, getDefaultImpClient } from '@imp/core/host/client';
import { type CommandSpec, type Dispatcher, createDispatcher, mintClientOpId } from '@imp/core/dispatch';
import { type ConfirmIntent, type ConfirmSeal, createConfirmSeal } from '@imp/core/doors';
import { type DrivableRegistry, createDrivableRegistry } from '@imp/core/drivable';
import { type FocusLayer, getActiveModalRoot, getTopFocusLayer, hasOpenOverlay, isEditableElement, isElementInert, isElementVisible } from '@imp/core/focus';
import { type IdbStorage, createIdbStorage, createLeaderLock, formatIdbName, getIdbFactory, getWebStorage, onCrossTabPurge } from '@imp/core/idb';
import { parseOptionalSourceView } from '@imp/components/omnibox_search';
import {
  DEFAULT_CHORD_TIMEOUT_MS,
  type KeyBinding,
  type KeyEngine,
  type KeyPlatform,
  type KeymapPresetId,
  KEYMAP_PRESET_IDS,
  applyAutoSafetyGuard,
  canonicalizeChord,
  createKeyEngine,
  detectPlatform,
  expandChord,
  formatChord,
  whenMayOverlap,
} from '@imp/core/key';
import { type ViewportTier, resolveViewportTier } from '@imp/core/layout';
import { isHydrating, withHydrating } from '@imp/core/motion';
import {
  createPrefetchScheduler,
  type HostConstraintHint,
  type PrefetchContext,
  type PrefetchIntentSource,
  type PrefetchLoader,
  type PrefetchScheduler,
  type PrefetchStats,
} from '@imp/core/prefetch';
import {
  type ChromeSummarySnapshot,
  type EdgeItem,
  type JsonObject,
  type NavDropSession,
  type NavHost,
  type NavPinHandler,
  type NavPinOptions,
  type NavPinResult,
  type NavPinUndo,
  type PluginUiState,
  type UiState,
  createPluginSyncSignal,
  hasProtoKey,
  isProtoKey,
} from '@imp/core/mount';
import { type PlatformAdapter, type StagedDeltaRecord, createPlatformAdapter, getPlatformAdapter, isValidSpaceId, isWebViewNavigator, normalizeStagedDelta } from '@imp/core/host/platform';
import type { NativeOutboxBridge, PushController } from './push_client';
import { type IdleDeadlineLike, type Queue, type QueueStats, createQueue } from '@imp/core/queue';
import {
  type EffectScheduler,
  type ReadonlySignal,
  type RunnableEffect,
  type Signal,
  batch,
  computed,
  createScope,
  effect,
  setEffectScheduler,
  signal,
  untrack,
} from '@imp/core/reactive';
import {
  type JsonValue,
  type OutboxActionExecutor,
  type OutboxEntry,
  type StateController,
  type StateStorage,
  type SyncDeltaOp,
  type SyncTransport,
  type InboundSyncEvent,
  type TableQuerySpec,
  type TableRowRecord,
  type TransportReadResult,
  collectParkedOpIds,
  createState,
} from '@imp/core/state';
import {
  LEGACY_SW_CACHE_PREFIX,
  SW_OUTBOX_SYNC_TAG,
  SW_STAGED_DELTA_KEY,
  type SwHandle,
  type SwPushContext,
  type SwVersionMiss,
  instanceCachePrefix,
  isNativeZoneAOrigin,
  registerServiceWorker,
} from '@imp/core/host/sw';
import {
  type ReadResultFor,
  type StoreTransport,
  type SyncTransport as FrameSyncTransport,
  type TransportReadQuery,
  type TransportReadResult as FrameTransportReadResult,
  createStoreTransport,
  parseLastEventId,
} from '@imp/core/host/store';
import { type WebMcpRegistry, createWebMcpRegistry } from '@imp/core/webmcp/registry';
import {
  type MountWidgetRequest,
  type MountedWidget,
  type RegisterWidgetOptions,
  type ScopedDeltaFilter,
  type ScopedDeltaOp,
  type SubscribeScopedDelta,
  type WidgetManifest,
  type WidgetRegistry,
  createWidgetRegistry,
} from '@imp/core/widgets';
import {
  type ColorSchemePref,
  type ContrastPref,
  DENSITY_PRESETS,
  type DensityPreset,
  type ResolvedTheme,
  getResolvedTheme,
  listThemes,
  onThemeChange,
  setTheme,
  setUserPrefs,
} from '@imp/theme';
import { defineBadge } from '@imp/components/badge';
import { type ImpButton, defineButton } from '@imp/components/button';
import { type ImpConfirmGate, defineConfirmGate } from '@imp/components/confirm_gate';
import type { FeedScrollState } from '@imp/components/feed';
import { type FrameChordEventDetail, type FrameHostBridge, type ImpFrame } from '@imp/components/frame';
import { defineIcon } from '@imp/components/icon';
import { defineMarkdown } from '@imp/components/markdown';
import { isInHorizontalScroller } from '@imp/components/nav_stack';
import { findPageSearch, installComposerFocusRestoreGuard, isImeComposing, prefersEnterNewline, registerPageSearchHost, resolveEnterKeyAction, shouldSuppressAutoFocus } from '@imp/components/omnibox';
import { createScopeFilterOps, recoverFilterFocus } from '@imp/components/omnibox_search';
import type { OmniboxItem, OmniboxProvider } from '@imp/components/omnibox';
import { type ImpPane, definePane, slidePane } from '@imp/components/pane';
import { defineScroll } from '@imp/components/scroll';
import { KB_INSET_THRESHOLD_PX, attachKeyboardScrollDismiss } from '@imp/components/scroll_helpers';
import { type ImpShell, defineShell } from '@imp/components/shell';
import { type ImpSplit, defineSplit } from '@imp/components/split';
import { type ImpStateCard, defineStateCard } from '@imp/components/state_card';
import { type ImpToast, type WorkingToastScope, createWorkingToasts, toast } from '@imp/components/toast';

import type {
  ApprovalDecision,
  ApprovalFetchResult,
  ApprovalNodeHint,
  ApprovalRefreshOptions,
  ApprovalRespondInput,
  ApprovalRespondOutcome,
  ToolAccessApprovalItem,
  ToolAccessSyncEventDetail,
  WorkbenchApprovalsController,
} from './approvals';
import {
  MAX_THUMB_BLOBS_BYTES,
  PREFETCH_SYMBOL,
  createReadCache,
  resolveBootViewName,
  resolveChannelHeadUrl,
  resolveViewProjectionUrl,
  wrapImpClientWithReadCache,
  type BootResponsePayload,
  type DomainInvalidationEvent,
  type ReadCache,
  type ReadCacheStats,
} from './offline_cache';
import {
  RAIL_BREAKPOINT_PX,
  RAIL_EXPAND_BREAKPOINT_PX,
  type MountedWorkbenchBottombar,
  type WorkbenchPageChordHint,
  type WorkbenchPageUnreadState,
  mountWorkbenchBottombar,
  resolveRailExpanded,
} from './bottombar';
import type {
  DispatchConfirmTracker,
  UiConstructIngestOutcome,
  UiConstructIngestSource,
  UiConstructNodeInput,
  UiConstructSessionInfo,
  UiConstructTarget,
  WorkbenchCallActionInput,
  WorkbenchConstructHost,
} from './construct_host';
import type {
  CapturedViewport,
  FeedbackSubmitOutcome,
  FeedbackSubmitRequest,
  WorkbenchFeedbackController,
} from './feedback';
import type { SyncEngine, SyncEngineStats } from './sync_engine';

const cid = (s: string): string => (s.startsWith('node:') ? s.slice(5) : s), fr = Object.freeze;

/**
 * Returns the target table name for a hydrated table delta op or an unhydrated
 * `table.put` / `table.patch` / `table.deleted` `emit_event` emitted when
 * `shouldHydrate` skips fetching the row body (zero extra `/api/read` calls).
 */
export function deltaOpTableName(op: ScopedDeltaOp): string {
  if (op.kind === 'table_put') return op.row.table;
  if (op.kind === 'table_patch' || op.kind === 'table_delete') return op.table;
  if (
    op.kind === 'emit_event'
    && (op.eventKind === 'table.put' || op.eventKind === 'table.patch' || op.eventKind === 'table.deleted')
    && typeof op.payload?.['table'] === 'string'
    && (typeof op.payload['pk'] === 'string' || typeof op.payload['pk'] === 'number')
  ) {
    return op.payload['table'];
  }
  return '';
}

export function normalizeScopedDeltaFilter(f: ScopedDeltaFilter): ScopedDeltaFilter {
  const out: Record<string, unknown> = { includeResync: f.includeResync !== false };
  let n = 0;
  for (const [k, m, c] of [['prefixes', cid, 1], ['excludePrefixes', cid, 0], ['tags', 1, 1], ['excludeTags', 1, 0], ['tables', 0, 1], ['edgeKinds', 0, 1], ['eventKinds', 0, 1]] as const) {
    const raw = f[k], a = raw ? [...new Set(raw.map((x) => (typeof x === 'string' ? (m === cid ? cid(x.trim()) : m ? x.trim().toLowerCase() : x.trim()) : '')).filter(Boolean))] : [];
    if (a.length) { out[k] = fr(a); if (c) n++; }
  }
  if (!n) throw new TypeError('ScopedDeltaFilter requires a positive selector');
  return fr(out) as ScopedDeltaFilter;
}

export function filterScopedDeltaOps(ops: readonly ScopedDeltaOp[], f: ScopedDeltaFilter): ScopedDeltaOp[] {
  const pf = (s: string, a?: readonly string[]): boolean => !!s && !!a?.some((x) => cid(s).startsWith(x)),
    tg = (s: readonly string[] | undefined, a?: readonly string[]): boolean => !!s?.length && !!a?.some((p) => { const q = p.toLowerCase(); return s.some((t) => (q.endsWith(':') ? t.toLowerCase().startsWith(q) : t.toLowerCase() === q)); }),
    nk = (id: string, ts?: readonly string[], dt?: readonly string[], ul?: boolean): boolean =>
      !pf(id, f.excludePrefixes) && !tg(ts, f.excludeTags) && !tg(dt, f.excludeTags) && (pf(id, f.prefixes) || tg(ts, f.tags) || tg(dt, f.tags) || !!(ul && f.tags?.length)),
    ek = (a: string, b: string, k?: string, w?: 1): boolean =>
      !pf(a, f.excludePrefixes) && !pf(b, f.excludePrefixes) && (pf(a, f.prefixes) || pf(b, f.prefixes) || !!(f.edgeKinds?.length && (k ? f.edgeKinds.includes(k) : w)));
  return ops.filter((o) => o.kind === 'put_node' ? nk(o.node.id, o.node.tags)
    : o.kind === 'set_tags' ? nk(o.id, o.tags, o.delta)
    : o.kind === 'patch_node' ? nk(o.id, undefined, undefined, true)
    : o.kind === 'delete_node' ? nk(o.id, o.tags, undefined, !o.tags)
    : o.kind === 'put_edge' ? ek(o.edge.src, o.edge.dst, o.edge.kind)
    : o.kind === 'delete_edge' ? ek(o.src, o.dst, o.edgeKind, 1)
    : o.kind === 'emit_event' ? !!(f.tables?.length && f.tables.includes(deltaOpTableName(o))) || (!pf(o.target, f.excludePrefixes) && (!!(o.eventKind && f.eventKinds?.some((p) => (/[.:]$/.test(p) ? o.eventKind.startsWith(p) : o.eventKind === p))) || pf(o.target, f.prefixes)))
    : !!f.tables?.includes(o.kind === 'table_put' ? o.row.table : o.table));
}
import {
  type BlockKindDescriptor,
  type PluginTrustRing,
  type WorkbenchFrameHost,
  createWorkbenchFrameHost,
  ensureFrameComponentDefined,
  filterSandboxedPrecacheUrls,
  isFirstPartyPluginEntry,
  isPluginSha16,
  isPluginTrustRing,
  isSandboxedPluginEntry,
  isValidPluginIdent,
  parsePluginBlocks,
  parsePluginEmitAllow,
  resolveFrameApprover,
  resolveFrameCommitPolicy,
  resolveFramePageCapabilities,
  resolveFrameDoor,
  serializePluginBlocksForCache,
} from './frame_host';
import {
  type MentionCandidate,
  normalizeMentionCandidates,
} from './mentions';
import type {
  AttachmentPreviewItem,
  AttachmentPreviewLease,
  AttachmentPreviewOptions,
  AttachmentSourceListResult,
  CommitReplyOutcome,
  DraftChangeReason,
  DraftPersistence,
  DraftStore,
  FocusStepChoice,
  MountedWorkbenchOmnibox,
  OmniboxAttachment,
  OmniboxAttachmentSource,
  OmniboxDraft,
  OmniboxDraftOrigin,
  OmniboxRecentAttachment,
  OmniboxSpaceContext,
  PrefetchNetworkEnv,
  SlashAliasSpec,
  WorkbenchAttachmentSourceContribution,
  WorkbenchOmniboxTarget,
  WorkbenchPageSearchController,
  WorkbenchPageSearchMeta,
  WorkbenchPageSearchOptions,
  WorkbenchPageSearchRequest,
  WorkbenchPageSearchScope,
} from './omnibox';
import {
  AttachmentSourceError,
  DEFAULT_DRAFT_LIMIT,
  EMPTY_DRAFT,
  type LazyOmniboxModule,
  MAX_ATTACHMENT_BYTES,
  MAX_RECENT_ATTACHMENTS,
  PAGE_SEARCH_PROVIDER_ID,
  PAGE_TAGS_PROVIDER_ID,
  PRIMARY_SPACE_ID,
  RECENT_ATTACHMENTS_SNAP_KEY,
  canPrefetchRecentAttachments,
  draftBlobPinRef,
  formatThreadShortId,
  getLoadedOmniboxModule,
  loadOmniboxModule,
  mergeAttachmentSources,
  mountLazyWorkbenchOmnibox,
  parseAttachmentSourceDescriptor,
  parseSpaceDraftKey,
  resolveOmniboxTarget,
  scopeDraftKey,
  targetKey as omniboxTargetKey,
} from './omnibox_bar';
import type {
  MountedWorkbenchSettings,
  RawSettingsResponse,
  SettingDiagnostic,
  SettingFieldView,
  SettingsDefaultViewOption,
  SettingsPatchOp,
  SettingsPatchOptions,
  SettingsPatchOutcome,
  SettingsSchemaResponse,
  SettingsSnapshot,
  SettingsValuesResponse,
  ShortcutDiagnostic,
  ShortcutOverrideValue,
  ShortcutOverrides,
  StructuredShortcutOverride,
  WorkbenchDeviceAuthApi,
  WorkbenchSettingsApi,
  WorkbenchSwShellState,
} from './settings';
import type {
  IosShellWarmer,
  NativePlatformBridge,
} from './ios_shell_warm';
import type {
  DirectStoreBinding,
  DirectStoreInput,
  UserNavRailSyncMsg,
} from './direct_store';
import {
  ACTION_BLOB_UPLOAD,
  ACTION_FEEDBACK_SUBMIT,
  FEEDBACK_DRAFT_KEY,
  ACTION_REPLY_SEND,
  BLOB_ID_RE,
  OFFLINE_CACHE_SYMBOL,
  UNAVAILABLE_OFFLINE,
  type OfflineCache,
  type OfflineCacheOptions,
  computePrincipalHash,
  createOfflineCache,
  createWorkbenchIdbStateStorage,
  draftsChannelName,
  feedChannelPageKey,
  feedThreadPageKey,
  isFirstInstanceDb,
  isMobileBlobEnvironment,
  makeOfflineOneWayError,
  normalizeInstanceId,
  parseRetryAfterMs,
  performInstanceSignOut,
  readBootSession,
  SAFE_INLINE_IMAGE_MIMES,
  redactSettingsForCache,
  registerInstanceDb,
  resolveMobileOfflineCacheOptions,
  snapPageKey,
  wbStorageKey,
  writeBootSession,
} from './offline_cache';
import {
  DEFAULT_COMPOSER_CHANNEL,
  DRAFTS_PAGE_DESCRIPTOR,
  DRAFTS_PAGE_ID,
  type LinkedWorkbenchInfo,
  SETTINGS_PAGE_DESCRIPTOR,
  SETTINGS_PAGE_ID,
  type SpaceHealthState,
  type SpaceInfo,
  WORKBENCH_VIEW_LIFECYCLE_EVENT,
  type WorkbenchAuxViewContext,
  type WorkbenchComposerContribution,
  type WorkbenchFieldDraftSnapshot,
  type WorkbenchNavLayout,
  type WorkbenchPageDescriptor,
  type WorkbenchPageInput,
  type WorkbenchPageRegistry,
  type WorkbenchPageRuntimeHook,
  type WorkbenchViewLifecycleEventDetail,
  type WorkbenchViewLifecycleSnapshot,
  type WorkbenchViewLifecycleState,
  type WorkbenchViewSnapshot,
  type WorkbenchViewSnapshotInput,
  type WorkbenchViewTransition,
  type WorkbenchViewportStamp,
  MAX_WARM_FROZEN_VIEWS,
  MAX_WARM_FROZEN_VIEWS_MOBILE,
  WARM_FROZEN_HEAP_LIMIT_BYTES,
  WARM_FROZEN_HEAP_LIMIT_MOBILE_BYTES,
  WARM_FROZEN_IDLE_TTL_MS,
  WARM_FROZEN_NODE_LIMIT,
  WARM_FROZEN_NODE_LIMIT_MOBILE,
  buildWorkbenchPageRegistry,
  compactWorkbenchNavLayout,
  createWorkbenchViewLifecycle,
  formatDraftsNavIndicator,
  hasOnlySettingsPage,
  isPageDetailOpen,
  isValidPageId,
  isValidPageParamKey,
  moveWorkbenchNavItem,
  normalizeChannelId,
  normalizeSpaceId,
  normalizeWorkbenchNavLayout,
  normalizeWorkbenchPageInput,
  pageDetailPaneId,
  pageParamDefault,
  pagePrimaryPaneId,
  parseOptionalChannelId,
  parseWorkbenchPageDescriptor,
  reorderWorkbenchNav,
  resolveActiveRoutePage,
  resolveDefaultPage,
  resolveDefaultPageId,
  resolvePageSearchScope,
  resolveWorkbenchNav,
  resolveWorkbenchPages,
  sameWorkbenchNavLayout,
  sanitizeLinkedWorkbenchUrl,
  serializeWorkbenchPageForCache,
  setWorkbenchNavPinned,
  shouldShowSpaceFilter,
  stepWorkbenchNavItem,
} from './pages';
import {
  type ActiveFilterBar,
  type ActiveFilterItem,
  type BreadcrumbAction,
  type BreadcrumbBadgeAction,
  type BreadcrumbPopupKind,
  type BreadcrumbSegment,
  type ChromeRegion,
  type ChromeSlotContribution,
  type TopbarActionLayout,
  type TopbarViewAction,
  type TopbarViewActionRole,
  type TopbarViewTabItem,
  type TopbarViewTabs,
  DEFAULT_CREATE_PLACEMENT,
  FEEDBACK_BUTTON_ID,
  createActiveFilterBar,
  formatDialPctNumber,
  isTopbarCreatePlacement,
  mountWorkbenchTopbar,
  type ChromeIndicator,
  type ChromeIndicatorTone,
  normalizeTopbarActionLayout,
  sameTopbarActionLayout,
  setTopbarCreatePlacement,
} from './topbar';

export type WorkbenchViewId = string;

const TRACE_PROGRESS_KINDS = new Set<string>([
  'turn.start',
  'step.start',
  'model.thought',
  'tool.call',
  'tool.done',
  'step.done',
  'model.error',
  'turn.done',
  'turn.preempted',
]);

/** Projects a server-sanitized `trace_delta` object to the compact, model-agnostic `imp-trace-progress` payload. */
export function projectTraceProgressDetail(raw: JsonObject): Record<string, unknown> | null {
  const kind = typeof raw['kind'] === 'string' ? raw['kind'] : '';
  if (!TRACE_PROGRESS_KINDS.has(kind)) return null;
  const rawAgent = trimStr(raw['agent_id']);
  const agentId = rawAgent.startsWith('agent:') ? rawAgent.slice(6).trim() : rawAgent;
  if (!agentId) return null;
  const pl = isRecord(raw['payload']) ? raw['payload'] : {};
  const detail: Record<string, unknown> = {
    seq: typeof raw['seq'] === 'number' && Number.isSafeInteger(raw['seq']) && raw['seq'] >= 0 ? raw['seq'] : 0,
    agentId,
    turn: typeof raw['turn'] === 'number' && Number.isSafeInteger(raw['turn']) && raw['turn'] >= 0 ? raw['turn'] : 0,
    step: typeof raw['step'] === 'number' && Number.isSafeInteger(raw['step']) && raw['step'] >= 0 ? raw['step'] : 0,
    kind,
    createdAt: typeof raw['created_at'] === 'number' ? raw['created_at'] : 0,
  };
  if (kind === 'model.thought' && typeof pl['text'] === 'string' && pl['text']) {
    detail['text'] = pl['text'].slice(0, 2048);
  } else if (kind === 'step.done' && typeof pl['thought'] === 'string' && pl['thought'].trim()) {
    detail['text'] = pl['thought'].slice(0, 1024);
  } else if (kind === 'tool.call' || kind === 'tool.done') {
    if (typeof pl['name'] === 'string' && pl['name'].trim()) detail['tool'] = pl['name'].trim().slice(0, 64);
    if (typeof pl['id'] === 'string' && pl['id'].trim()) detail['callId'] = pl['id'].trim().slice(0, 96);
    if (kind === 'tool.done' && typeof pl['ok'] === 'boolean') detail['ok'] = pl['ok'];
  } else if ((kind === 'turn.done' || kind === 'turn.preempted') && typeof pl['status'] === 'string' && pl['status'].trim()) {
    detail['status'] = pl['status'].trim().slice(0, 32);
  }
  return detail;
}

/** Single segment published by a detail view to enrich the Workbench top-bar breadcrumb. */
export interface WorkbenchDetailBreadcrumbSegment {
  readonly label: string;
  readonly title?: string;
  readonly meta?: string;
  readonly badge?: number;
  readonly badgeIcon?: string;
  readonly mentionBadge?: number;
  readonly waitingBadge?: number;
  readonly badgeAction?: BreadcrumbBadgeAction;
  readonly mentionBadgeAction?: BreadcrumbBadgeAction;
  readonly waitingBadgeAction?: BreadcrumbBadgeAction;
  readonly patch?: Partial<WorkbenchParams>;
  readonly action?: BreadcrumbAction;
}

/** CustomEvent detail dispatched via `imp-workbench-detail` to resolve human-readable breadcrumb titles. */
export interface WorkbenchDetailBreadcrumbEventDetail {
  readonly view: WorkbenchViewId;
  readonly keys?: readonly string[];
  readonly model?: string;
  readonly rootLabel?: string;
  readonly rootTitle?: string;
  readonly segments: readonly WorkbenchDetailBreadcrumbSegment[];
}

/** Bubbling CustomEvent name allowing a mounted view widget to bind its root topbar breadcrumb button. */
export const WORKBENCH_VIEW_ACTION_EVENT = 'imp-workbench-view-action' as const;

/** CustomEvent detail dispatched via `imp-workbench-view-action` to register or clear a root view action. */
export interface WorkbenchViewActionEventDetail {
  readonly view: WorkbenchViewId;
  readonly action: BreadcrumbAction | null;
  readonly signal?: AbortSignal;
}

/** Bubbling CustomEvent name allowing a mounted view widget to publish inline `#pane-topbar` actions and depth-1 tabs. */
export const WORKBENCH_VIEW_ACTIONS_EVENT = 'imp-workbench-view-actions' as const;

/** Normalized per-view topbar toolbar state (right-aligned icon actions + optional inline depth-1 tabs). */
export interface WorkbenchViewToolbar {
  readonly actions: readonly TopbarViewAction[];
  readonly tabs: TopbarViewTabs | null;
}

/** CustomEvent detail dispatched via `imp-workbench-view-actions` to register or clear per-view topbar controls. */
export interface WorkbenchViewActionsEventDetail {
  readonly view: WorkbenchViewId;
  readonly actions?: readonly TopbarViewAction[] | null;
  readonly tabs?: TopbarViewTabs | null;
  readonly signal?: AbortSignal;
}

/** Bubbling CustomEvent name allowing a mounted view widget to publish its unread item count for navigation chrome. */
export const WORKBENCH_VIEW_UNREAD_EVENT = 'imp-workbench-view-unread' as const;

/** Cancelable document-level CustomEvent letting the active view cancel transient inline state before `Escape` unwinds detail. */
export const WORKBENCH_ESCAPE_EVENT = 'imp-workbench-escape' as const;

/** Document-level CustomEvent name emitted by plugin mark-read commands so mounted view widgets clear unread badges. */
export const WORKBENCH_MARK_READ_EVENT = 'imp-workbench-mark-read' as const;

/** Bubbling CustomEvent name allowing a task detail widget to publish its active task's discussion thread ID. */
export const WORKBENCH_TASK_TARGET_EVENT = 'imp-workbench-task-target' as const;

/** CustomEvent detail dispatched via `imp-workbench-task-target`. */
export interface WorkbenchTaskTargetEventDetail {
  readonly taskId: string;
  readonly threadId?: string | null;
  readonly label?: string;
  readonly signal?: AbortSignal;
}

/** CustomEvent detail dispatched via `imp-workbench-view-unread` to set or clear a view's unread count badge. */
export interface WorkbenchViewUnreadEventDetail {
  readonly view: WorkbenchViewId;
  readonly count: number | null;
  readonly mentions?: number | null;
  readonly waiting?: number | null;
  readonly signal?: AbortSignal;
}

/** Validates an untrusted `imp-workbench-view-unread` `count` (`number` >= 0 floored, `null` to clear, `undefined` if invalid). */
export function parseWorkbenchViewUnreadCount(raw: unknown): number | null | undefined {
  if (raw === null || raw === undefined) return null;
  if (typeof raw !== 'number' || !Number.isFinite(raw) || raw < 0) return undefined;
  return Math.floor(raw);
}

export interface WorkbenchParams {
  readonly view: WorkbenchViewId;
  readonly [key: string]: string;
}

export const DEFAULT_WORKBENCH_PARAMS: WorkbenchParams = Object.freeze({
  view: SETTINGS_PAGE_ID,
  channel: '',
  thread: '',
  task: '',
  change: '',
  rev: '',
  base: '',
  tab: '',
  scope: '',
  executor: '',
  source: '',
  window: '',
  focus: '',
  agent: '',
  human: '',
  pool: '',
  model: '',
  section: '',
  status: '',
  q: '',
  filter: '',
  modified: '',
  store: '',
});

/** Default Workbench-owned global keymap (`specs/workbench.md`, `specs/keyboard-shortcuts.md`). */
export const SHORTCUTS_SECTION_ID = 'ui.shortcuts';
export const PLUGIN_SHORTCUTS_SECTION_ID = 'ui.shortcuts.plugins';
export const DEFAULT_FOCUS_OMNI_CHORD = 'Mod+Shift+p';
export const DEFAULT_FOCUS_OMNI_INPUT_CHORD = 'Mod+p';
export const DEFAULT_OPEN_FEEDBACK_CHORD = 'Mod+Shift+f';
export const DEFAULT_OPEN_SETTINGS_CHORD = 'Mod+Comma';
const SETTINGS_VIEW_WHEN = "!focus.capture && !(focus.layer in ['modal', 'confirm'])";
const PRESET_SLOT_NUMBERS = [1, 2, 3, 4, 5, 6, 7, 8, 9] as const;
const VIEW_SLOT_NUMBERS = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10] as const;
const VIEW_SLOT_CMD = 'layout.switch_view';
const VIEW_SLOT_CMD_PREFIX = 'layout.switch_view_';
const OMNI_FOCUS_CMD = 'workbench.omnibox.focus';
const OMNI_INPUT_CMD = 'workbench.omnibox.input';
const FEEDBACK_OPEN_CMD = 'workbench.feedback.open';
const SHORTCUTS_HELP_CMD = 'workbench.shortcuts.help';
const SETTINGS_VIEW_CMD = 'workbench.view.settings';
const LEGACY_SHORTCUT_CMD_MAP: Readonly<Record<string, string>> = {
  'omnibox.focus': OMNI_INPUT_CMD,
  'ui.open_settings': SETTINGS_VIEW_CMD,
  'ui.report_issue': FEEDBACK_OPEN_CMD,
  'key.show_help': SHORTCUTS_HELP_CMD,
};
/** Default `Mod+1`..`Mod+9` chords declared for 1-based pinned navigation view slots. */
export const DEFAULT_VIEW_SLOT_CHORDS: readonly string[] = Object.freeze(
  PRESET_SLOT_NUMBERS.map((slot) => `Mod+${slot}`),
);
export const BUILTIN_DEFAULT_CHORDS: readonly string[] = Object.freeze([
  DEFAULT_OPEN_SETTINGS_CHORD,
  DEFAULT_OPEN_FEEDBACK_CHORD,
  DEFAULT_FOCUS_OMNI_CHORD,
  DEFAULT_FOCUS_OMNI_INPUT_CHORD,
]);

export type ShortcutPlatform = 'all' | KeyPlatform;
export type ShortcutDoor = 'read' | 'two-way' | 'one-way';
export interface WorkbenchPluginShortcutDecl {
  readonly plugin: string;
  readonly command: string;
  readonly chord: string;
  readonly when?: string;
  readonly effectiveWhen?: string;
  readonly args?: Readonly<Record<string, unknown>>;
  readonly title?: string;
  readonly description?: string;
  readonly platform?: ShortcutPlatform;
  readonly presets?: readonly KeymapPresetId[];
  readonly door?: ShortcutDoor;
  readonly firstParty?: boolean;
}

const mkWbSc = (
  command: string,
  chord: string,
  title: string,
  description: string,
  when?: string,
  presets?: readonly KeymapPresetId[],
): WorkbenchPluginShortcutDecl =>
  Object.freeze({
    plugin: 'workbench', command, chord,
    ...(when ? { when } : {}),
    ...(presets ? { presets: Object.freeze([...presets]) } : {}),
    title, description, door: 'two-way' as const, firstParty: true,
  });
export const DEFAULT_WORKBENCH_SHORTCUTS: readonly WorkbenchPluginShortcutDecl[] = Object.freeze([
  mkWbSc(OMNI_FOCUS_CMD, DEFAULT_FOCUS_OMNI_CHORD, 'Open Omnibox palette', 'Focus the Omnibox and open command and search browse.'),
  mkWbSc(OMNI_INPUT_CMD, DEFAULT_FOCUS_OMNI_INPUT_CHORD, 'Focus Omnibox input', 'Focus the Omnibox composer input without opening browse.'),
  mkWbSc(FEEDBACK_OPEN_CMD, DEFAULT_OPEN_FEEDBACK_CHORD, 'Send feedback', 'Open the Send Feedback dialog.'),
  mkWbSc(SETTINGS_VIEW_CMD, DEFAULT_OPEN_SETTINGS_CHORD, 'Open Settings', 'Open rolled-up core and plugin Settings.', SETTINGS_VIEW_WHEN),
  mkWbSc(SHORTCUTS_HELP_CMD, '', 'Keyboard shortcuts', 'Open the Keyboard Shortcuts panel in Settings.'),
  mkWbSc('workbench.space.filter', '', 'Filter by space', 'Open the Shared Spaces filter.', undefined, ['minimal']),
  mkWbSc('workbench.space.filter', 'Mod+Shift+s', 'Filter by space', 'Open the Shared Spaces filter.', undefined, ['standard', 'vim', 'emacs']),
  mkWbSc('workbench.space.clear', '', 'Show all spaces', 'Clear the active space filter and show All spaces.'),
  mkWbSc('workbench.space.next', '', 'Next space', 'Cycle to the next attached space.'),
  mkWbSc('workbench.space.personal', '', 'Switch to Personal space', 'Narrow the Workbench to Personal.'),
]);

export const MAX_RECENT_ERRORS = 25;
const MOBILE_BREAKPOINT_PX = 768;
const DRAWER_BREAKPOINT_PX = 1120;
const VK_HEIGHT_THRESHOLD_PX = 120;

export interface WorkbenchWidgetContext {
  readonly widgetId: string;
  readonly params: ReadonlySignal<WorkbenchParams>;
  readonly setParams: (patch: Partial<WorkbenchParams>, opts?: { readonly history?: 'push' | 'replace' }) => void;
  readonly openThread: (threadId: string, opts?: { readonly focusOmnibox?: boolean }) => void;
  readonly closeThread: () => void;
  readonly dispatcher: Dispatcher;
  readonly state: StateController;
  readonly signal: AbortSignal;
  readonly workbench: WorkbenchHandle;
}

export type WorkbenchWidgetMount = (root: HTMLElement, ctx: WorkbenchWidgetContext) => void | (() => void);

/** Domain-free plugin UI contribution contract (`specs/workbench.md` §7.2). */
export interface WorkbenchPluginContribution {
  readonly plugin: string;
  readonly widgets?: Readonly<Record<string, WorkbenchWidgetMount>>;
  readonly chrome?: readonly ChromeSlotContribution[];
  readonly pageHooks?: readonly WorkbenchPageRuntimeHook[];
  readonly composer?: WorkbenchComposerContribution;
  readonly commands?: readonly CommandSpec[];
  readonly slashAliases?: readonly SlashAliasSpec[];
  readonly omniboxProviders?: readonly OmniboxProvider[];
  readonly attachmentSources?: readonly WorkbenchAttachmentSourceContribution[];
}

export interface WorkbenchPluginOmniboxConfig {
  readonly enabled: boolean;
  readonly nodeTags?: readonly string[];
  readonly excludeTags?: readonly string[];
  readonly excludeTagPrefixes?: readonly string[];
}

export interface WorkbenchPluginLayoutDecl {
  readonly id: string;
  readonly title?: string;
  readonly description?: string;
  readonly command?: string;
  readonly args?: Readonly<Record<string, unknown>>;
  readonly icon?: string;
}

export interface WorkbenchPluginEntry {
  readonly name: string;
  readonly sha16?: string;
  readonly trust?: 'first-party' | 'sandboxed';
  readonly ring?: PluginTrustRing;
  readonly tainted?: boolean;
  readonly emitAllow?: readonly string[];
  readonly entryUrl?: string;
  readonly bootUrl?: string;
  readonly styleUrls?: readonly string[];
  readonly styleBundleUrl?: string;
  readonly assetUrls?: readonly string[];
  readonly omnibox?: WorkbenchPluginOmniboxConfig;
  readonly pages?: readonly WorkbenchPageDescriptor[];
  readonly shortcuts?: readonly WorkbenchPluginShortcutDecl[];
  readonly layouts?: readonly WorkbenchPluginLayoutDecl[];
  readonly blocks?: readonly BlockKindDescriptor[];
}

const ownsScCmd = (plugin: string, cmd: string): boolean => {
  const i = cmd.indexOf('.');
  if (i <= 0 || cmd.length > 128) return false;
  const p = cmd.slice(0, i);
  return (p === plugin || p === plugin.replace(/-/g, '_')) && /^[a-z][a-z0-9_-]*(\.[a-z][a-z0-9_-]*)+$/.test(cmd);
};
const safeScArgs = (v: unknown): Readonly<Record<string, unknown>> | undefined =>
  isRecord(v) && !hasProtoKey(v, 3) ? Object.freeze({ ...v }) : undefined;
const trimStr = (v: unknown): string => (typeof v === 'string' ? v.trim() : '');
const optStr = (v: unknown): string | undefined => trimStr(v) || undefined;
const errStr = (e: unknown): string => (e instanceof Error ? e.message : String(e));
const isScPlat = (v: unknown): v is KeyPlatform => v === 'mac' || v === 'other';
const isScDoor = (v: unknown): v is ShortcutDoor => v === 'read' || v === 'two-way' || v === 'one-way';

function parsePluginShortcuts(raw: unknown, plugin: string, firstParty: boolean): readonly WorkbenchPluginShortcutDecl[] {
  if (!Array.isArray(raw)) return [];
  const out: WorkbenchPluginShortcutDecl[] = [];
  for (const r of raw) {
    if (out.length >= 32 || !isRecord(r)) continue;
    const command = typeof r['command'] === 'string' ? r['command'] : '';
    const rc = r['chord'];
    if (!ownsScCmd(plugin, command) || typeof rc !== 'string') continue;
    const chord = rc === '' ? '' : canonicalizeChord(rc);
    if (chord === null) continue;
    const when = optStr(r['when']), effectiveWhen = optStr(r['effectiveWhen']);
    const title = optStr(r['title']), description = optStr(r['description']);
    const args = safeScArgs(r['args']);
    const presets = Array.isArray(r['presets'])
      ? r['presets'].filter((x): x is KeymapPresetId => typeof x === 'string' && (KEYMAP_PRESET_IDS as readonly string[]).includes(x))
      : undefined;
    out.push(Object.freeze({
      plugin, command, chord, firstParty,
      ...(when ? { when } : {}),
      ...(effectiveWhen ? { effectiveWhen } : {}),
      ...(args ? { args } : {}),
      ...(title ? { title } : {}),
      ...(description ? { description } : {}),
      ...(isScPlat(r['platform']) ? { platform: r['platform'] } : {}),
      ...(presets?.length ? { presets: Object.freeze(presets) } : {}),
      ...(isScDoor(r['door']) ? { door: r['door'] } : {}),
    }));
  }
  return Object.freeze(out);
}

export function collectPluginShortcuts(
  entries: readonly WorkbenchPluginEntry[],
  disabledNames: readonly string[] = [],
): readonly WorkbenchPluginShortcutDecl[] {
  const dis = new Set(disabledNames), out: WorkbenchPluginShortcutDecl[] = [];
  let hasWb = false;
  for (const e of entries) {
    if ((e.name !== 'workbench' && dis.has(e.name)) || e.tainted || e.ring === 'ring3b' || !e.shortcuts?.length) continue;
    if (e.name === 'workbench') hasWb = true;
    out.push(...e.shortcuts);
  }
  return Object.freeze(hasWb ? out : [...DEFAULT_WORKBENCH_SHORTCUTS, ...out]);
}

export function parseWorkbenchPluginManifest(
  json: unknown,
  client: ImpClient = getDefaultImpClient(),
): WorkbenchPluginManifest {
  if (!isRecord(json)) return { enabled: [], disabled: [] };
  const strArr = (v: unknown): readonly string[] | undefined =>
    Array.isArray(v) ? v.filter((x): x is string => typeof x === 'string' && x.trim().length > 0) : undefined;
  const enabled: WorkbenchPluginEntry[] = Array.isArray(json['enabled'])
    ? json['enabled'].filter(isRecord).flatMap((p): WorkbenchPluginEntry[] => {
        const name = isValidPluginIdent(p['name']) ? p['name'] : '';
        if (!name) return [];
        const sha16 = isPluginSha16(p['sha16']) ? p['sha16'] : undefined;
        const trust: 'first-party' | 'sandboxed' | undefined =
          p['trust'] === 'first-party' || p['trust'] === 'sandboxed'
            ? p['trust']
            : undefined;
        const ring = isPluginTrustRing(p['ring']) ? p['ring'] : undefined;
        const tainted = p['tainted'] === true ? true : undefined;
        // Enforce G1 (`specs/blocks.md`, `OD-5(A)`): fail closed on missing/mismatched
        // provenance and strip main-frame `entryUrl`, `bootUrl`, `styleUrls`, `styleBundleUrl`,
        // `omnibox`, `layouts`, and `mode = "module"` pages whenever `!isFirstPartyPluginEntry(...)`.
        const provenance: Pick<WorkbenchPluginEntry, 'trust' | 'ring' | 'tainted'> = {
          ...(trust ? { trust } : {}),
          ...(ring ? { ring } : {}),
          ...(tainted ? { tainted } : {}),
        };
        const firstParty = isFirstPartyPluginEntry(provenance);
        const sandboxed = !firstParty && isSandboxedPluginEntry(provenance);
        if (!firstParty && !sandboxed) return [];
        const blocks = parsePluginBlocks(p['blocks'], name, {
          firstParty,
          ...(ring ? { ring } : {}),
          ...(tainted ? { tainted } : {}),
        });
        const rawAssetUrls = Array.isArray(p['assetUrls'])
          ? p['assetUrls'].filter((u): u is string => typeof u === 'string' && u.length > 0)
          : undefined;
        const emitAllow = parsePluginEmitAllow(p['emit_allow'], name);
        if (!firstParty) {
          const effectiveTainted = tainted === true || ring === 'ring3b';
          const sbxPages: readonly WorkbenchPageDescriptor[] | undefined =
            !effectiveTainted && Array.isArray(p['pages'])
              ? Object.freeze(
                  p['pages'].flatMap((rawPage) => {
                    const parsed = parseWorkbenchPageDescriptor(rawPage, {
                      plugin: name,
                      client,
                      hasEntryUrl: false,
                      pluginOmniboxEnabled: true,
                      builtin: false,
                    });
                    if (!parsed || parsed.mode !== 'frame' || !parsed.frameUrl) return [];
                    return [parsed];
                  }),
                )
              : undefined;
          const hasFramePages = Boolean(sbxPages?.length);
          if (blocks.length === 0 && !hasFramePages) return [];
          const safeAssets = filterSandboxedPrecacheUrls(
            { name, ...(sha16 ? { sha16 } : {}), blocks },
            rawAssetUrls,
            client.baseUrl,
          );
          const sbxShortcuts = effectiveTainted ? [] : parsePluginShortcuts(p['shortcuts'], name, false);
          return [{
            name,
            ...(sha16 ? { sha16 } : {}),
            trust: 'sandboxed' as const,
            ring: ring!,
            ...(effectiveTainted ? { tainted: true } : {}),
            ...(!effectiveTainted && emitAllow ? { emitAllow } : {}),
            ...(safeAssets.length > 0 ? { assetUrls: safeAssets } : {}),
            ...(sbxPages?.length ? { pages: sbxPages } : {}),
            ...(sbxShortcuts.length ? { shortcuts: sbxShortcuts } : {}),
            ...(blocks.length > 0 ? { blocks } : {}),
          }];
        }
        const entryUrl =
          typeof p['entryUrl'] === 'string' && client.isPluginAssetUrl(p['entryUrl'])
            ? p['entryUrl']
            : undefined;
        const bootUrl =
          typeof p['bootUrl'] === 'string' && client.isPluginAssetUrl(p['bootUrl'])
            ? p['bootUrl']
            : undefined;
        const styleUrls = Array.isArray(p['styleUrls'])
          ? p['styleUrls'].filter((u): u is string => typeof u === 'string' && client.isPluginAssetUrl(u))
          : [];
        const styleBundleUrl =
          typeof p['styleBundleUrl'] === 'string' && client.isPluginAssetUrl(p['styleBundleUrl'])
            ? p['styleBundleUrl']
            : undefined;
        const rawOmni = isRecord(p['omnibox']) ? p['omnibox'] : null;
        const nodeTags = rawOmni ? strArr(rawOmni['nodeTags']) : undefined;
        const excludeTags = rawOmni ? strArr(rawOmni['excludeTags']) : undefined;
        const excludeTagPrefixes = rawOmni ? strArr(rawOmni['excludeTagPrefixes']) : undefined;
        const omnibox: WorkbenchPluginOmniboxConfig | undefined = rawOmni
          ? {
              enabled: rawOmni['enabled'] === true,
              ...(nodeTags ? { nodeTags } : {}),
              ...(excludeTags ? { excludeTags } : {}),
              ...(excludeTagPrefixes ? { excludeTagPrefixes } : {}),
            }
          : undefined;
        const hasEntryUrl = Boolean(entryUrl) || name === 'workbench';
        const pluginOmniboxEnabled = omnibox ? omnibox.enabled : true;
        const pages: readonly WorkbenchPageDescriptor[] | undefined = Array.isArray(p['pages'])
          ? Object.freeze(
              p['pages'].flatMap((rawPage) => {
                const parsed = parseWorkbenchPageDescriptor(rawPage, {
                  plugin: name,
                  client,
                  hasEntryUrl,
                  pluginOmniboxEnabled,
                  builtin: true,
                });
                return parsed ? [parsed] : [];
              }),
            )
          : undefined;
        const hasFramePages = Boolean(pages?.some((pg) => pg.mode === 'frame' && Boolean(pg.frameUrl)));
        const shortcuts = parsePluginShortcuts(p['shortcuts'], name, true);
        if (
          !entryUrl
          && !bootUrl
          && blocks.length === 0
          && !hasFramePages
          && !shortcuts.length
          && !(name === 'workbench' && pages?.length)
        ) {
          return [];
        }
        const layouts: readonly WorkbenchPluginLayoutDecl[] | undefined =
          Array.isArray(p['layouts'])
            ? p['layouts'].filter(isRecord).flatMap((l) => {
                const id = trimStr(l['id']);
                if (!id) return [];
                const title = optStr(l['title']);
                const description = optStr(l['description']);
                const command = optStr(l['command']);
                const args = isRecord(l['args']) ? { ...l['args'] } : undefined;
                const icon = optStr(l['icon']);
                return [{
                  id,
                  ...(title ? { title } : {}),
                  ...(description ? { description } : {}),
                  ...(command ? { command } : {}),
                  ...(args ? { args } : {}),
                  ...(icon ? { icon } : {}),
                }];
              })
            : undefined;
        return [{
          name,
          ...(sha16 ? { sha16 } : {}),
          trust: 'first-party' as const,
          ring: ring!,
          ...(emitAllow ? { emitAllow } : {}),
          ...(entryUrl ? { entryUrl } : {}),
          ...(bootUrl ? { bootUrl } : {}),
          styleUrls,
          ...(styleBundleUrl ? { styleBundleUrl } : {}),
          ...(rawAssetUrls ? { assetUrls: rawAssetUrls } : {}),
          ...(omnibox ? { omnibox } : {}),
          ...(pages?.length ? { pages } : {}),
          ...(shortcuts.length ? { shortcuts } : {}),
          ...(layouts?.length ? { layouts } : {}),
          ...(blocks.length > 0 ? { blocks } : {}),
        }];
      })
    : [];
  const disabled = Array.isArray(json['disabled'])
    ? json['disabled'].filter((x): x is string => typeof x === 'string')
    : [];
  const userName = optStr(json['user_name']) ?? (isRecord(json['viewer']) && typeof json['viewer']['user_name'] === 'string' ? json['viewer']['user_name'].trim() : undefined);
  const attachmentSources: readonly OmniboxAttachmentSource[] | undefined = Array.isArray(json['attachmentSources'])
    ? Object.freeze(
        json['attachmentSources'].flatMap((raw) => {
          const parsed = parseAttachmentSourceDescriptor(raw);
          return parsed ? [parsed] : [];
        }),
      )
    : undefined;
  const uiVersion = optStr(json['ui_version']);
  const assetManifestHash = optStr(json['asset_manifest_hash']);
  const shellUrl = optStr(json['shell_url']);
  const uiAssets = strArr(json['ui_assets']);
  const authRequired = typeof json['auth_required'] === 'boolean' ? json['auth_required'] : undefined;
  const feedbackDestination =
    typeof json['feedback_destination'] === 'boolean' ? json['feedback_destination'] : undefined;
  const viewerPrincipal = optStr(json['viewer_principal'])
    ?? (isRecord(json['viewer']) && typeof json['viewer']['principal'] === 'string' ? json['viewer']['principal'].trim() : undefined);
  return {
    enabled,
    disabled,
    ...(attachmentSources !== undefined ? { attachmentSources } : {}),
    ...(userName ? { userName } : {}),
    ...(viewerPrincipal ? { viewerPrincipal } : {}),
    ...(uiVersion ? { uiVersion } : {}),
    ...(assetManifestHash ? { assetManifestHash } : {}),
    ...(shellUrl ? { shellUrl } : {}),
    ...(uiAssets ? { uiAssets } : {}),
    ...(authRequired !== undefined ? { authRequired } : {}),
    ...(feedbackDestination !== undefined ? { feedbackDestination } : {}),
  };
}

export function serializePluginManifestForCache(mf: WorkbenchPluginManifest, basePath = ''): JsonValue {
  return {
    enabled: mf.enabled.flatMap((e) => {
      const firstParty = isFirstPartyPluginEntry(e);
      const sandboxed = !firstParty && isSandboxedPluginEntry(e);
      if (!firstParty && !sandboxed) return [];
      const effectiveTainted = !firstParty && Boolean(e.tainted || e.ring === 'ring3b');
      const safePages = e.pages
        ?.filter((pg) => firstParty || (!effectiveTainted && pg.mode === 'frame' && Boolean(pg.frameUrl)))
        .map((pg) => serializeWorkbenchPageForCache(pg));
      return [{
        name: e.name,
        ...(e.sha16 ? { sha16: e.sha16 } : {}),
        trust: e.trust!,
        ring: e.ring!,
        ...(effectiveTainted ? { tainted: true } : {}),
        ...(!effectiveTainted && e.emitAllow?.length ? { emit_allow: [...e.emitAllow] } : {}),
        ...(firstParty && e.entryUrl ? { entryUrl: e.entryUrl } : {}),
        ...(firstParty && e.bootUrl ? { bootUrl: e.bootUrl } : {}),
        ...(firstParty && e.styleUrls ? { styleUrls: [...e.styleUrls] } : {}),
        ...(firstParty && e.styleBundleUrl ? { styleBundleUrl: e.styleBundleUrl } : {}),
        ...(e.assetUrls
          ? {
              assetUrls: firstParty
                ? [...e.assetUrls]
                : [...filterSandboxedPrecacheUrls(e, e.assetUrls, basePath)],
            }
          : {}),
        ...(firstParty && e.omnibox ? { omnibox: e.omnibox } : {}),
        ...(safePages?.length ? { pages: safePages } : {}),
        ...(!effectiveTainted && e.shortcuts?.length
          ? { shortcuts: e.shortcuts.map(({ plugin: _p, firstParty: _f, ...rest }) => rest) }
          : {}),
        ...(firstParty && e.layouts?.length ? { layouts: e.layouts } : {}),
        ...(e.blocks?.length ? { blocks: serializePluginBlocksForCache(e.blocks) } : {}),
      }];
    }),
    disabled: [...mf.disabled],
    ...(mf.attachmentSources !== undefined ? { attachmentSources: mf.attachmentSources } : {}),
    ...(mf.userName ? { user_name: mf.userName } : {}),
    ...(mf.uiVersion ? { ui_version: mf.uiVersion } : {}),
    ...(mf.assetManifestHash ? { asset_manifest_hash: mf.assetManifestHash } : {}),
    ...(mf.shellUrl ? { shell_url: mf.shellUrl } : {}),
    ...(mf.uiAssets ? { ui_assets: [...mf.uiAssets] } : {}),
    ...(mf.authRequired !== undefined ? { auth_required: mf.authRequired } : {}),
    ...(mf.feedbackDestination !== undefined ? { feedback_destination: mf.feedbackDestination } : {}),
  } as unknown as JsonValue;
}

function readInlinePluginManifest(doc: Document, client: ImpClient): WorkbenchPluginManifest | null {
  const el = doc.getElementById('imp-mvp-plugins');
  if (el && el.tagName === 'SCRIPT') {
    const raw = el.textContent?.trim() ?? '';
    if (raw) {
      try {
        return parseWorkbenchPluginManifest(JSON.parse(raw) as unknown, client);
      } catch {
        /* fall through to static-shell boot payload */
      }
    }
  }
  const win = doc.defaultView as (Window & { __impBootPlugins?: unknown }) | null;
  if (win && win.__impBootPlugins !== undefined) {
    const boot = win.__impBootPlugins;
    try { delete win.__impBootPlugins; } catch { /* ignore */ }
    if (isRecord(boot)) return parseWorkbenchPluginManifest(boot, client);
  }
  return null;
}

export interface WorkbenchPluginManifest {
  readonly enabled: readonly WorkbenchPluginEntry[];
  readonly disabled: readonly string[];
  readonly attachmentSources?: readonly OmniboxAttachmentSource[];
  readonly userName?: string;
  readonly viewerPrincipal?: string;
  readonly uiVersion?: string;
  readonly assetManifestHash?: string;
  readonly shellUrl?: string;
  readonly uiAssets?: readonly string[];
  readonly authRequired?: boolean;
  readonly feedbackDestination?: boolean;
  readonly ok?: boolean;
}

export interface FeedMessageItem {
  readonly id: string;
  readonly threadId: string;
  readonly replyTo: string;
  readonly author: string;
  readonly body: string;
  readonly createdMs: number;
  readonly clientOpId?: string;
  readonly streaming?: boolean;
}

export interface WorkbenchStreamEvent {
  readonly seq?: number;
  readonly kind?: string;
  readonly target?: string;
  readonly payload?: Readonly<Record<string, unknown>>;
}

export interface ResolvedWorkbenchKeymap {
  readonly preset: KeymapPresetId;
  readonly focusOmniChord: string;
  readonly focusOmniInputChord: string;
  readonly openFeedbackChord: string;
  readonly openSettingsChord: string;
  readonly viewSlotChords: readonly string[];
  readonly slotCommands: readonly string[];
  readonly builtinChords: readonly string[];
  readonly userChords: readonly string[];
  readonly allChords: readonly string[];
  readonly needsSingleKeyPrefix: boolean;
  readonly registrations: readonly KeyBinding[];
}

function chordHasPrimaryMod(canonChord: string): boolean {
  return /(?:^|\+)(?:Mod|Ctrl|Meta|Alt)\+/.test(canonChord.split(' ')[0] ?? '');
}

function parseViewSlotCommand(cmd: string): number | null {
  if (!cmd.startsWith(VIEW_SLOT_CMD_PREFIX)) return null;
  const tail = cmd.slice(VIEW_SLOT_CMD_PREFIX.length);
  return /^(?:[1-9]|10)$/.test(tail) ? Number(tail) : null;
}

function shortcutNavSlot(sc: WorkbenchPluginShortcutDecl): number | null {
  const s = sc.firstParty !== false && isRecord(sc.args) ? sc.args['slot'] : null;
  return typeof s === 'number' && Number.isInteger(s) && s >= 1 && s <= 10 && sc.command.endsWith(`.switch_slot_${s}`) ? s : null;
}

const parseOneScOv = (v: unknown): StructuredShortcutOverride | null => {
  if (typeof v === 'string') {
    const t = v.trim();
    if (!t) return { chord: '' };
    const c = canonicalizeChord(t);
    return c ? { chord: c } : null;
  }
  if (!isRecord(v) || typeof v['chord'] !== 'string') return null;
  const t = v['chord'].trim(), c = t ? canonicalizeChord(t) : '';
  if (c === null) return null;
  const rw = v['when'], ra = v['args'], rp = v['platform'];
  if (rw !== undefined && typeof rw !== 'string') return null;
  if (rp !== undefined && rp !== 'all' && !isScPlat(rp)) return null;
  const args = ra === undefined ? undefined : safeScArgs(ra);
  if (ra !== undefined && !args) return null;
  return {
    chord: c,
    ...(rw !== undefined ? { when: rw.trim() } : {}),
    ...(args ? { args } : {}),
    ...(isScPlat(rp) ? { platform: rp } : {}),
  };
};

/** Parses a sparse `[ui.shortcuts.plugins.<p>]` override value, retaining scoped `chord: ""` entries (`[]` = unconditional unbind). */
export function parseShortcutOverrideEntries(val: unknown): readonly StructuredShortcutOverride[] | null {
  const items = Array.isArray(val) ? val : [val];
  if (items.length > 4) return null;
  const out: StructuredShortcutOverride[] = [];
  for (const it of items) {
    const e = parseOneScOv(it);
    if (!e) return null;
    out.push(e);
  }
  return out;
}

const scPlatOk = (p: ShortcutPlatform | undefined, cur: KeyPlatform): boolean => !p || p === 'all' || p === cur;
const safeWhenOverlap = (a?: string, b?: string): boolean => { try { return whenMayOverlap(a, b); } catch { return true; } };
const scValEq = (a: unknown, b: unknown): boolean => {
  if (a === b) return true;
  if (Array.isArray(a) && Array.isArray(b)) return a.length === b.length && a.every((x, i) => scValEq(x, b[i]));
  if (!isRecord(a) || !isRecord(b)) return false;
  const ka = Object.keys(a);
  return ka.length === Object.keys(b).length && ka.every((k) => Object.hasOwn(b, k) && scValEq(a[k], b[k]));
};
const scEntryTargets = (e: StructuredShortcutOverride, d: WorkbenchPluginShortcutDecl, plat: KeyPlatform): boolean =>
  scPlatOk(e.platform, plat) && (!e.args || scValEq(e.args, d.args));

/** Returns `true` when `entries` unconditionally unbinds all slots on `plat` (for `<p>.switch_slot`). */
export const isShortcutWholesaleUnbind = (entries: readonly StructuredShortcutOverride[], plat: KeyPlatform): boolean =>
  !entries.length || entries.some((e) => !e.chord && !e.when && !e.args && scPlatOk(e.platform, plat));

/** Mirrors K1 `is_default_muted`: returns `true` when `entries` fully mutes default `d` on `plat`. */
export const isShortcutDefaultMuted = (
  d: WorkbenchPluginShortcutDecl,
  entries: readonly StructuredShortcutOverride[],
  plat: KeyPlatform,
): boolean => {
  if (!entries.length) return true;
  const defWhen = d.effectiveWhen ?? d.when;
  return entries.some((e) =>
    scEntryTargets(e, d, plat) && (Boolean(e.chord) || !e.when || !safeWhenOverlap(defWhen, `!(${e.when})`)));
};

function formatAriaKeyShortcut(canonChord: string, platform: KeyPlatform): string {
  // WAI-ARIA separates alternative shortcuts by space, so omit multi-stroke sequences.
  if (!canonChord || canonChord.includes(' ')) return '';
  const parts = canonChord === '+'
    ? ['+']
    : canonChord.endsWith('++')
      ? [...canonChord.slice(0, -2).split('+'), '+']
      : canonChord.split('+');
  const mods = new Set<string>();
  for (const m of parts.slice(0, -1)) {
    if (m === 'Mod') mods.add(platform === 'mac' ? 'Meta' : 'Control');
    else if (m === 'Ctrl') mods.add('Control');
    else mods.add(m);
  }
  const rawKey = parts[parts.length - 1]!;
  const key = rawKey === '+' ? 'Plus' : (rawKey.length === 1 && mods.size > 0 ? rawKey.toUpperCase() : rawKey);
  return [...(['Control', 'Alt', 'Shift', 'Meta'] as const).filter((m) => mods.has(m)), key].join('+');
}

/**
 * Resolves the unified plugin-owned Workbench keymap (`[[ui.shortcuts]]` < `[ui.shortcuts.plugins.<p>]`,
 * with lossless legacy `[ui.shortcuts].bindings` / `layout.switch_view*` compatibility).
 */
export function resolveWorkbenchKeymap(
  overrides?: ShortcutOverrides,
  platform: KeyPlatform = detectPlatform(),
  pluginShortcuts: readonly WorkbenchPluginShortcutDecl[] = DEFAULT_WORKBENCH_SHORTCUTS,
  disabledPlugins?: readonly string[],
): ResolvedWorkbenchKeymap {
  const preset: KeymapPresetId = overrides?.preset ?? 'minimal';
  const dis = new Set(disabledPlugins ?? []);
  const activeDecls = pluginShortcuts.filter(
    (d) => (d.plugin === 'workbench' || !dis.has(d.plugin)) && (!d.presets || d.presets.includes(preset)),
  );
  const declsByCmd = new Map<string, WorkbenchPluginShortcutDecl[]>();
  const slotCmds = VIEW_SLOT_NUMBERS.map(() => '');
  const slotOwners = new Set<string>();
  for (const d of activeDecls) {
    const list = declsByCmd.get(d.command);
    if (list) list.push(d); else declsByCmd.set(d.command, [d]);
    const sl = shortcutNavSlot(d);
    if (sl !== null && !slotCmds[sl - 1]) {
      slotCmds[sl - 1] = d.command;
      slotOwners.add(d.command.slice(0, -String(sl).length - 1));
    }
  }

  const userOv = new Map<string, readonly StructuredShortcutOverride[]>();
  let unbindAllSlots = false;
  const setStr = (cmd: string, raw: string | undefined): void => {
    if (raw === undefined) return;
    const e = parseShortcutOverrideEntries(raw);
    if (e) userOv.set(cmd, e);
  };
  setStr(OMNI_FOCUS_CMD, overrides?.focusOmni);
  setStr(FEEDBACK_OPEN_CMD, overrides?.openFeedback);
  setStr(SETTINGS_VIEW_CMD, overrides?.openSettings);
  for (const [cmd, raw] of Object.entries(overrides?.bindings ?? {})) {
    if (typeof raw !== 'string') continue;
    const t = raw.trim();
    if (cmd === VIEW_SLOT_CMD && !t) { unbindAllSlots = true; continue; }
    const sl = parseViewSlotCommand(cmd);
    if (sl !== null) {
      const target = slotCmds[sl - 1];
      if (target) setStr(target, t);
      continue;
    }
    const mapped = Object.hasOwn(LEGACY_SHORTCUT_CMD_MAP, cmd) ? LEGACY_SHORTCUT_CMD_MAP[cmd]! : cmd;
    setStr(mapped, t);
  }
  if (overrides?.plugins) {
    for (const [plugin, tbl] of Object.entries(overrides.plugins)) {
      if ((plugin !== 'workbench' && dis.has(plugin)) || !isRecord(tbl)) continue;
      for (const [cmd, val] of Object.entries(tbl)) {
        if (!ownsScCmd(plugin, cmd)) continue;
        const e = parseShortcutOverrideEntries(val);
        if (!e) continue;
        if (slotOwners.has(cmd)) {
          unbindAllSlots = isShortcutWholesaleUnbind(e, platform);
          if (e.every((x) => !x.chord)) continue;
        }
        if (cmd.startsWith('workbench.')) userOv.delete(cmd.slice(10));
        userOv.set(cmd, e);
      }
    }
  }
  if (unbindAllSlots) {
    for (const sc of slotCmds) {
      if (!sc) continue;
      const cur = userOv.get(sc);
      if (!cur || !cur.some((e) => e.chord && scPlatOk(e.platform, platform))) userOv.set(sc, []);
      else if (cur.every((e) => e.args || !scPlatOk(e.platform, platform))) userOv.set(sc, [{ chord: '' }, ...cur]);
    }
  }
  for (const [cmd, entries] of [...userOv]) {
    const defs = (declsByCmd.get(cmd) ?? []).filter((d) => d.chord && scPlatOk(d.platform, platform));
    if (!defs.length && !entries.some((e) => e.chord && scPlatOk(e.platform, platform))) { userOv.delete(cmd); continue; }
    const e0 = entries[0], d0 = defs[0];
    if (entries.length === 1 && defs.length === 1 && e0 && d0 && e0.chord === d0.chord
      && e0.when === undefined && !e0.args && (!e0.platform || e0.platform === 'all')) {
      userOv.delete(cmd);
    }
  }

  interface URow { chord: string; command: string; when?: string; args?: Readonly<Record<string, unknown>>; seq: string[] }
  const userRows: URow[] = [];
  for (const [cmd, entries] of userOv) {
    const defs = declsByCmd.get(cmd) ?? [];
    const base = defs.find((d) => scPlatOk(d.platform, platform)) ?? defs[0];
    for (const e of entries) {
      if (!e.chord || !scPlatOk(e.platform, platform)) continue;
      const exp = expandChord(e.chord, platform);
      if (!exp) continue;
      const rawWhen = e.when !== undefined ? e.when : base?.when;
      const when = applyAutoSafetyGuard(e.chord, rawWhen);
      const args = e.args ?? base?.args;
      userRows.push({ chord: e.chord, command: cmd, ...(when ? { when } : {}), ...(args ? { args } : {}), seq: exp.split(' ') });
    }
  }

  const regs: KeyBinding[] = [];
  for (const c of [...BUILTIN_DEFAULT_CHORDS, ...DEFAULT_VIEW_SLOT_CHORDS]) {
    regs.push({ chord: c, command: null, layer: 'plugin' });
  }
  if (unbindAllSlots && preset !== 'minimal') {
    for (const slot of PRESET_SLOT_NUMBERS) regs.push({ chord: `g ${slot}`, command: null, layer: 'user' });
  }

  const builtins: string[] = [], users: string[] = [], firstByCmd = new Map<string, string>();
  let needsSingleKeyPrefix = preset !== 'minimal';
  const pushReg = (
    chord: string,
    command: string,
    layer: 'plugin' | 'user',
    when: string | undefined,
    args: Readonly<Record<string, unknown>> | undefined,
    out: string[],
  ): void => {
    if (!chordHasPrimaryMod(chord)) needsSingleKeyPrefix = true;
    out.push(chord);
    if (!firstByCmd.has(command)) firstByCmd.set(command, chord);
    regs.push({ chord, command, layer, ...(when ? { when } : {}), ...(args ? { args } : {}) });
  };
  for (const d of activeDecls) {
    const ov = userOv.get(d.command);
    if (!d.chord || !scPlatOk(d.platform, platform) || (ov && isShortcutDefaultMuted(d, ov, platform))) continue;
    const exp = expandChord(d.chord, platform);
    if (!exp) continue;
    const seq = exp.split(' '), defWhen = d.effectiveWhen ?? d.when;
    const displaced = userRows.some((u) => {
      const n = Math.min(seq.length, u.seq.length);
      if (!seq.slice(0, n).every((v, i) => v === u.seq[i]) || !safeWhenOverlap(defWhen, u.when)) return false;
      return seq.length !== u.seq.length || !u.when || u.when === defWhen || !safeWhenOverlap(defWhen, `!(${u.when})`);
    });
    if (displaced) continue;
    pushReg(d.chord, d.command, 'plugin', defWhen, d.args, builtins);
    if (ov) {
      for (const e of ov) {
        if (!e.chord && e.when && scEntryTargets(e, d, platform) && safeWhenOverlap(defWhen, e.when)) {
          regs.push({ chord: d.chord, command: null, layer: 'user', when: defWhen ? `(${defWhen}) && (${e.when})` : e.when });
        }
      }
    }
  }
  for (const u of userRows) pushReg(u.chord, u.command, 'user', u.when, u.args, users);

  const uniqSort = (xs: string[]): readonly string[] => Object.freeze([...new Set(xs)].sort());
  const builtinChords = uniqSort(builtins);
  const userChords = uniqSort(users);
  const allChords = uniqSort([...builtinChords, ...userChords]);
  return Object.freeze({
    preset,
    focusOmniChord: firstByCmd.get(OMNI_FOCUS_CMD) ?? '',
    focusOmniInputChord: firstByCmd.get(OMNI_INPUT_CMD) ?? '',
    openFeedbackChord: firstByCmd.get(FEEDBACK_OPEN_CMD) ?? '',
    openSettingsChord: firstByCmd.get(SETTINGS_VIEW_CMD) ?? '',
    viewSlotChords: Object.freeze(slotCmds.map((c) => (c ? (firstByCmd.get(c) ?? '') : ''))),
    slotCommands: Object.freeze(slotCmds),
    builtinChords,
    userChords,
    allChords,
    needsSingleKeyPrefix,
    registrations: Object.freeze(regs),
  });
}

export interface WorkbenchBackend {
  readonly settings: WorkbenchSettingsApi;
  commitReply(input: {
    readonly clientOpId: string;
    readonly target: WorkbenchOmniboxTarget;
    readonly body: string;
    readonly mentions: readonly string[];
    readonly attachments: readonly OmniboxAttachment[];
    readonly channel?: string;
    readonly sourceView?: string;
    readonly storeId?: string;
    readonly storeUid?: string;
  }, signal?: AbortSignal): Promise<CommitReplyOutcome>;
  uploadBlob(file: File, signal?: AbortSignal): Promise<OmniboxAttachment>;
  fetchRecentAttachments?(opts?: {
    readonly limit?: number;
    readonly storeId?: string;
    readonly priority?: 'auto' | 'high' | 'low';
    readonly signal?: AbortSignal;
  }): Promise<readonly OmniboxRecentAttachment[]>;
  checkBlobExists?(blobId: string, signal?: AbortSignal, storeId?: string): Promise<boolean>;
  fetchAttachmentSources(): Promise<readonly OmniboxAttachmentSource[]>;
  listAttachmentSourceItems(
    source: { readonly plugin: string; readonly id: string },
    query: { readonly path: string; readonly query: string; readonly limit: number; readonly signal?: AbortSignal },
  ): Promise<AttachmentSourceListResult>;
  attachSourceItem(
    source: { readonly plugin: string; readonly id: string },
    itemId: string,
    signal?: AbortSignal,
  ): Promise<OmniboxAttachment>;
  uploadSourceAttachment(
    source: { readonly plugin: string; readonly id: string },
    file: File,
    signal?: AbortSignal,
  ): Promise<OmniboxAttachment>;
  submitFeedback(req: FeedbackSubmitRequest, signal?: AbortSignal): Promise<FeedbackSubmitOutcome>;
  fetchBootstrap(opts?: { readonly includeMessages?: boolean; readonly viewerUserName?: string }): Promise<{
    readonly uiVersion?: string;
    readonly lastSeq?: number;
    readonly mentions: readonly MentionCandidate[];
    readonly messages: readonly FeedMessageItem[];
    readonly hasMoreMessages?: boolean;
    readonly uiConstructions?: readonly unknown[];
  }>;
  fetchUiConstructions?(opts: { readonly storeId: string; readonly signal: AbortSignal }): Promise<readonly unknown[]>;
  callAction?(input: WorkbenchCallActionInput): Promise<unknown>;
  fetchOlderMessages?(opts: {
    readonly channel?: string;
    readonly threadRootId?: string;
    readonly cursor: WorkbenchFeedCursor | null;
    readonly limit?: number;
    readonly viewerUserName?: string;
    readonly signal?: AbortSignal;
  }): Promise<WorkbenchFeedPage>;
  fetchPluginManifest(): Promise<WorkbenchPluginManifest>;
  fetchPendingApprovals?(opts: { readonly storeId: string; readonly signal: AbortSignal }): Promise<ApprovalFetchResult>;
  respondApproval?(input: ApprovalRespondInput): Promise<ApprovalRespondOutcome>;
  subscribeEvents(handlers: {
    readonly onOpen: () => void;
    readonly onError: () => void;
    readonly onEvent: (evt: WorkbenchStreamEvent) => void;
  }, signal: AbortSignal): void;
}

export interface WorkbenchFeedCursor {
  readonly beforeTs: number;
  readonly beforeId: string;
}

export interface WorkbenchFeedPage {
  readonly messages: readonly FeedMessageItem[];
  readonly hasMore: boolean;
  readonly nextCursor: WorkbenchFeedCursor | null;
}

export interface WorkbenchStoreEventDetail {
  readonly kind: string;
  readonly seq: number;
  readonly payload?: JsonObject;
  readonly syncRead?: Promise<void>;
}

export interface WorkbenchUrlDriver {
  read(): URLSearchParams;
  write(params: URLSearchParams, mode: 'push' | 'replace'): void;
  subscribe(onPop: () => void, signal: AbortSignal): void;
  href(): string;
}

export interface MountWorkbenchOptions {
  readonly client?: ImpClient;
  readonly backend?: Partial<WorkbenchBackend>;
  readonly url?: WorkbenchUrlDriver;
  readonly draftPersistence?: DraftPersistence;
  readonly platform?: KeyPlatform;
  readonly platformAdapter?: PlatformAdapter;
  readonly annotatorCssUrl?: string;
  readonly uiVersion?: string;
  readonly connectEvents?: boolean;
  readonly loadPlugins?: boolean;
  readonly initialPages?: readonly WorkbenchPageInput[];
  readonly initialPlugins?: readonly WorkbenchPluginContribution[];
  readonly initialMentions?: readonly MentionCandidate[];
  readonly initialSpaces?: readonly SpaceInfo[];
  readonly initialLinkedWorkbenches?: readonly LinkedWorkbenchInfo[];
  readonly resolveTargetSpaceId?: (target: WorkbenchOmniboxTarget, params: WorkbenchParams) => string | undefined;
  readonly attemptTimeoutMs?: number;
  readonly directStore?: DirectStoreInput | boolean;
  readonly demoMode?: boolean;
  readonly showWelcome?: boolean;
  readonly onTryDemo?: () => void | Promise<void>;
  readonly onResetDemo?: () => void | Promise<void>;
}

export interface WorkbenchInspectSnapshot {
  readonly view: WorkbenchViewId;
  readonly thread: string;
  readonly pages: readonly string[];
  readonly target: WorkbenchOmniboxTarget;
  readonly canGoBack: boolean;
  readonly builtinBindings: readonly string[];
  readonly userBindings: Readonly<Record<string, string>>;
  readonly pendingOutbox: number;
  readonly pendingRestartKeys: readonly string[];
  readonly disabledPlugins: readonly string[];
  readonly drivables: ReturnType<DrivableRegistry['enumerate']>;
  readonly queue: QueueStats;
  readonly viewLifecycle: WorkbenchViewLifecycleSnapshot;
  readonly readCache: ReadCacheStats | null;
  readonly syncEngine?: SyncEngineStats | null;
  readonly prefetch: PrefetchStats;
}

/** Store sync delta or resync event broadcast to workbench plugin subscribers. */
export type WorkbenchStoreDeltaEvent = Extract<InboundSyncEvent, { readonly kind: 'delta' | 'resync' }>;
/** Subscribes to live Store sync delta/resync events over the shared workbench stream. */
export type SubscribeStoreDelta = (
  listener: (ev: WorkbenchStoreDeltaEvent) => void,
  signal?: AbortSignal,
  tables?: readonly string[],
) => () => void;

const AGENT_QUOTA_BODY_KEYS = [
  'model',
  'model_id',
  'default_model',
  'resolved_model',
  'runtime_model',
  'active_model',
  'provider',
  'backend',
  'surface',
  'slot',
  'pool',
  'bucket',
  'bucket_key',
  'quota_profile',
  'parent_agent_id',
  'role',
  'status',
  'live_status',
  'state',
  'lifecycle',
  'online',
  'offline',
  'stale',
  'ephemeral',
  'retired',
  'disabled',
  'archived',
] as const;

const AGENT_QUOTA_META_KEYS = [
  'model',
  'model_id',
  'resolved_model',
  'runtime_model',
  'active_model',
  'last_model',
  'provider',
  'slot',
  'pool',
  'bucket_key',
  'parent_agent_id',
  'parent_actor_id',
  'status',
  'state',
  'lifecycle',
  'offline',
  'manually_stopped',
  'paged_out',
  'ephemeral',
  'retired',
] as const;

const AGENT_QUOTA_SPEC_KEYS = [
  'model',
  'provider',
  'role',
  'token_job',
] as const;

const AGENT_NON_QUOTA_EVENTS: ReadonlySet<string> = new Set([
  'agent.event',
  'agent.heartbeat',
  'agent.ping',
  'agent.message',
  'agent.reply',
  'agent.progress',
  'agent.step',
  'agent.turn',
]);

/**
 * Computes a stable digest over the quota/routing-relevant fields of an `agent:*` / `actor` node,
 * ignoring ephemeral heartbeat timestamps and progress text (`last_seen`, `heartbeat_ms`,
 * `updated_at`, `active_form`, `consumed_wake_seq`, etc.) so routine liveness ticks do not
 * trigger `/api/quota/summary` refetch storms.
 */
export function computeAgentQuotaDigest(
  tags: readonly string[],
  body?: Readonly<Record<string, unknown>> | null,
  deleted?: boolean,
): string {
  if (deleted) return 'deleted';
  const parts: string[] = [[...tags].sort().join('\x01')];
  const push = (obj: unknown, keys: readonly string[], prefix: string): void => {
    if (!isRecord(obj)) return;
    for (const key of keys) {
      const v = obj[key];
      if (typeof v === 'string' || typeof v === 'number' || typeof v === 'boolean') {
        parts.push(`${prefix}${key}=${String(v)}`);
      }
    }
  };
  if (body && isRecord(body)) {
    push(body, AGENT_QUOTA_BODY_KEYS, '');
    push(body['meta'], AGENT_QUOTA_META_KEYS, 'meta.');
    push(body['spec'], AGENT_QUOTA_SPEC_KEYS, 'spec.');
  }
  return parts.join('\x02');
}

/** Returns `true` when an `agent.*` Store event may change quota bucket assignment or counts. */
export function isAgentQuotaRelevantEvent(eventKind: string): boolean {
  if (!eventKind.startsWith('agent.')) return false;
  if (AGENT_NON_QUOTA_EVENTS.has(eventKind)) return false;
  if (eventKind.startsWith('agent.hook.')) return false;
  return true;
}

export type WorkbenchNavPinHandler = NavPinHandler;

export interface WorkbenchNavMutationOptions {
  readonly silent?: boolean;
}

export type WorkbenchNavPinOptions = NavPinOptions;
export type WorkbenchNavPinResult = NavPinResult;

export interface WorkbenchNavController extends NavHost {
  readonly layout: ReadonlySignal<WorkbenchNavLayout | null>;
  readonly pinned: ReadonlySignal<readonly string[]>;
  readonly unpinned: ReadonlySignal<readonly string[]>;
  readonly customized: ReadonlySignal<boolean>;
  readonly canUnpin: ReadonlySignal<boolean>;
  setPinned(pageId: string, pinned: boolean, opts?: WorkbenchNavPinOptions): WorkbenchNavPinResult;
  move(pageId: string, toIndex: number, opts?: WorkbenchNavMutationOptions): boolean;
  step(pageId: string, delta: -1 | 1, opts?: WorkbenchNavMutationOptions): boolean;
  reorder(order: readonly string[], opts?: WorkbenchNavMutationOptions): boolean;
  reset(opts?: WorkbenchNavMutationOptions): boolean;
  switchSlot(slot: number, target?: Element | null): { readonly switched: boolean; readonly view: string };
  openCustomize(anchor?: HTMLElement | null): Promise<boolean>;
  beginDrop(pageId: string, signal?: AbortSignal): NavDropSession | null;
  onPin(fn: WorkbenchNavPinHandler, signal?: AbortSignal): () => void;
}
export type WorkbenchNavHandle = WorkbenchNavController;

export interface WorkbenchHandle {
  readonly client: ImpClient;
  readonly platformAdapter: PlatformAdapter;
  readonly shell: ImpShell;
  readonly document: Document;
  readonly params: ReadonlySignal<WorkbenchParams>;
  readonly view: ReadonlySignal<WorkbenchViewId>;
  readonly thread: ReadonlySignal<string>;
  readonly pages: ReadonlySignal<readonly WorkbenchPageDescriptor[]>;
  readonly nav: WorkbenchNavController;
  readonly canGoBack: ReadonlySignal<boolean>;
  readonly viewportMode: ReadonlySignal<ViewportTier>;
  readonly keyboardOpen: ReadonlySignal<boolean>;
  readonly dispatcher: Dispatcher;
  readonly keyEngine: KeyEngine;
  readonly drivables: DrivableRegistry;
  readonly webmcp: WebMcpRegistry;
  readonly widgets: WidgetRegistry;
  readonly constructions: WorkbenchConstructHost;
  readonly frameBridge: FrameHostBridge;
  readonly queue: Queue;
  readonly state: StateController;
  readonly bottombar: MountedWorkbenchBottombar;
  readonly omnibox: MountedWorkbenchOmnibox;
  readonly drafts: DraftStore;
  readonly feedback: WorkbenchFeedbackController;
  readonly settingsSnapshot: Signal<SettingsSnapshot | null>;
  readonly pluginsSettled: ReadonlySignal<boolean>;
  readonly disabledPlugins: ReadonlySignal<readonly string[]>;
  readonly attachmentSources: ReadonlySignal<readonly OmniboxAttachmentSource[]>;
  readonly spaces: ReadonlySignal<readonly SpaceInfo[]>;
  readonly linkedWorkbenches: ReadonlySignal<readonly LinkedWorkbenchInfo[]>;
  readonly activeSpaceId: ReadonlySignal<string>;
  readonly targetSpace: ReadonlySignal<OmniboxSpaceContext>;
  setActiveSpace(spaceId: string, opts?: { readonly history?: 'push' | 'replace' }): void;
  setSpaces(spaces: readonly SpaceInfo[]): void;
  setSpaceHealth(spaceId: string, health: SpaceHealthState, error?: string): void;
  getSpaceCache(spaceId?: string): OfflineCache | null;
  refreshAttachmentSources(): Promise<void>;
  refreshPluginManifest(): Promise<void>;
  setParams(patch: Partial<WorkbenchParams>, opts?: { readonly history?: 'push' | 'replace' }): void;
  navigateView(view: WorkbenchViewId, extra?: Partial<WorkbenchParams>): void;
  openCloudLauncher(step?: 1 | 2 | 3 | 4): Promise<void>;
  goBack(): boolean;
  openDetail(value: string, opts?: { readonly pageId?: string; readonly focusOmnibox?: boolean }): boolean;
  closeDetail(pageId?: string): boolean;
  openThread(threadId: string, opts?: { readonly focusOmnibox?: boolean }): boolean;
  closeThread(): boolean;
  notifyThreadRemoved(threadId: string): void;
  registerPage(page: WorkbenchPageInput, signal?: AbortSignal): () => void;
  registerWidget(widgetId: string, mount: WorkbenchWidgetMount): () => void;
  registerChromeSlot(slot: ChromeSlotContribution): () => void;
  registerPlugin(contribution: WorkbenchPluginContribution): () => void;
  mountAuxView(
    container: HTMLElement,
    pageId: string,
    context: WorkbenchAuxViewContext,
    opts?: {
      readonly signal?: AbortSignal;
      readonly close?: () => void;
      readonly hideFooter?: boolean;
      readonly onLayout?: () => void;
    },
  ): () => void;
  readonly chromeSummary: ReadonlySignal<ChromeSummarySnapshot | null>;
  subscribeStoreDelta: SubscribeStoreDelta;
  subscribeScopedDelta: SubscribeScopedDelta;
  subscribeTraces(scopes: readonly string[], signal?: AbortSignal): () => void;
  setMentionCandidates(candidates: readonly MentionCandidate[]): void;
  activeBindings(layer?: 'builtin' | 'user' | 'all'): readonly string[];
  applyShortcutOverrides(overrides: ShortcutOverrides): void;
  isOffline(): boolean;
  setOnline(online: boolean): void;
  persistSetting(
    path: string,
    value: unknown,
    opts?: { readonly reset?: boolean },
  ): Promise<{
    readonly ok: boolean;
    readonly error?: string;
    readonly prevModified?: boolean;
    readonly prevValue?: unknown;
  }>;
  refreshTables(tables: readonly string[]): Promise<void>;
  subscribeStoreEvents(listener: (ev: WorkbenchStoreEventDetail) => void, signal?: AbortSignal): () => void;
  readonly offlineCache: OfflineCache | null;
  readonly readCache: ReadCache | null;
  readonly prefetch: PrefetchScheduler;
  readonly stagedDelta: ReadonlySignal<StagedDeltaRecord | null>;
  hydrateSettings(): Promise<SettingsSnapshot | null>;
  signOut(opts?: { readonly disconnect?: boolean; readonly navigate?: boolean }): Promise<void>;
  inspect(): WorkbenchInspectSnapshot;
  destroy(): void;
}

function isRecord(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null && !Array.isArray(v);
}

/** Projects a `chrome_summary` `quota_top` headline into a radial `ChromeIndicator.gauge` (never a count badge). */
export function formatQuotaSummaryIndicator(q: unknown, t: string): ChromeIndicator {
  const base: ChromeIndicator = { tone: 'neutral', gauge: null, tooltip: t, ariaLabel: t };
  if (!isRecord(q) || typeof q['health'] !== 'string' || !q['health']) return base;
  const h = q['health'];
  const w = h !== 'unmetered' && typeof q['window'] === 'string' && q['window'].trim() ? ` (${q['window'].trim()})` : '';
  const full = h === 'blocked' || h === 'exhausted';
  const stale = h === 'stale';
  const raw = q['pct'];
  const gauge = stale || h === 'unmetered' ? null : full ? 100 : typeof raw === 'number' && Number.isFinite(raw) ? Math.max(0, Math.min(100, raw)) : null;
  const tone: ChromeIndicatorTone = full || h === 'danger' ? 'danger' : h === 'warn' ? 'warn' : gauge !== null ? 'ok' : 'neutral';
  if (h === 'ok' && gauge === null) return base;
  const glyph = stale ? 'ring' : tone === 'danger' ? 'dot' : tone === 'warn' ? 'triangle' : undefined;
  const d = `${!full && gauge !== null ? `${formatDialPctNumber(gauge)}% used` : h}${w}`;
  return { tone, gauge, ...(glyph ? { glyph } : {}), tooltip: `${t}: ${d}`, ariaLabel: `${t} — ${d}` };
}

function toAttachmentSourceError(status: number, obj: Record<string, unknown>, fallback: string): AttachmentSourceError {
  const message = optStr(obj['error']) ?? fallback;
  const code = optStr(obj['code']);
  const reason = optStr(obj['reason']);
  return new AttachmentSourceError(message, {
    status,
    ...(code ? { code } : {}),
    ...(reason ? { reason } : {}),
  });
}

function isNetworkError(err: unknown): boolean {
  return err instanceof TypeError
    || (err instanceof DOMException && err.name === 'NetworkError')
    || (isRecord(err) && err['code'] === 'network_error');
}

const SETTINGS_ONLY_REGISTRY: WorkbenchPageRegistry = buildWorkbenchPageRegistry([SETTINGS_PAGE_DESCRIPTOR]);

function asPageRegistry(
  pagesOrRegistry?: readonly WorkbenchPageDescriptor[] | WorkbenchPageRegistry,
): WorkbenchPageRegistry {
  if (!pagesOrRegistry) return SETTINGS_ONLY_REGISTRY;
  return Array.isArray(pagesOrRegistry)
    ? buildWorkbenchPageRegistry(pagesOrRegistry as readonly WorkbenchPageDescriptor[])
    : (pagesOrRegistry as WorkbenchPageRegistry);
}

/** Validates a canonical Workbench page ID (`^[a-z][a-z0-9_-]{0,31}$`), optionally checked against `registry`. */
export function isWorkbenchViewId(
  raw: string,
  pagesOrRegistry?: readonly WorkbenchPageDescriptor[] | WorkbenchPageRegistry,
): raw is WorkbenchViewId {
  if (!isValidPageId(raw)) return false;
  if (!pagesOrRegistry) return true;
  return asPageRegistry(pagesOrRegistry).byId.has(raw);
}

function formatPrincipalCrumbLabel(raw: string): string {
  const clean = raw.trim().replace(/^@+/, '').replace(/^(?:agent|human):/i, '').trim().replace(/^@+/, '');
  return clean ? `@${clean}` : raw.trim();
}

function formatSettingsSectionLabel(sectionId: string, snap: SettingsSnapshot | null): string {
  const clean = sectionId.trim();
  if (!clean) return '';
  const lower = clean.toLowerCase();
  const matched = snap?.sections.find((s) => s.id.toLowerCase() === lower);
  if (matched?.title) return matched.title;
  return clean.replace(/[-_]+/g, ' ').replace(/\b[a-z]/g, (c) => c.toUpperCase());
}

const optTrimStr = (raw: Record<string, unknown>, k: string): string | undefined => optStr(raw[k]);
const optBool = (raw: Record<string, unknown>, k: string): boolean | undefined =>
  typeof raw[k] === 'boolean' ? (raw[k] as boolean) : undefined;
const optFloorInt = (v: unknown, min = 1): number | undefined =>
  typeof v === 'number' && Number.isFinite(v) && v >= min ? Math.floor(v) : undefined;
const optPopup = (v: unknown): BreadcrumbPopupKind | undefined =>
  v === 'dialog' || v === 'menu' || v === 'listbox' ? v : undefined;
const freezeDefined = <T extends object>(obj: Record<string, unknown>): T => {
  const out: Record<string, unknown> = {};
  for (const [k, v] of Object.entries(obj)) if (v !== undefined) out[k] = v;
  return Object.freeze(out) as T;
};

function parseBreadcrumbBadgeAction(raw: unknown): BreadcrumbBadgeAction | undefined {
  if (!isRecord(raw) || typeof raw['onActivate'] !== 'function') return undefined;
  return freezeDefined<BreadcrumbBadgeAction>({
    onActivate: raw['onActivate'],
    pressed: optBool(raw, 'pressed'),
    ariaLabel: optTrimStr(raw, 'ariaLabel'),
    title: optTrimStr(raw, 'title'),
    focusKey: optTrimStr(raw, 'focusKey'),
    filterKey: optTrimStr(raw, 'filterKey'),
  });
}

function sameBadgeAction(a: BreadcrumbBadgeAction | undefined, b: BreadcrumbBadgeAction | undefined): boolean {
  if (!a || !b) return a === b;
  return a.onActivate === b.onActivate
    && a.pressed === b.pressed
    && a.ariaLabel === b.ariaLabel
    && a.title === b.title
    && a.focusKey === b.focusKey
    && a.filterKey === b.filterKey;
}

/** Validates and normalizes an untrusted `imp-workbench-view-action` `action` payload at the shell boundary. */
export function parseWorkbenchViewAction(raw: unknown): BreadcrumbAction | null {
  if (!isRecord(raw) || typeof raw['onActivate'] !== 'function') return null;
  const indicatorCount = optFloorInt(raw['indicatorCount'], 0);
  const parsedIndM = optFloorInt(raw['indicatorMentions']);
  const clampedIndM = parsedIndM !== undefined && indicatorCount !== undefined ? Math.min(parsedIndM, indicatorCount) : parsedIndM;
  const badgeCount = optFloorInt(raw['badgeCount']);
  const rawMent = badgeCount !== undefined ? optFloorInt(raw['mentionBadgeCount']) : undefined;
  return freezeDefined<BreadcrumbAction>({
    onActivate: raw['onActivate'],
    hasPopup: optPopup(raw['hasPopup']),
    expanded: optBool(raw, 'expanded'),
    pressed: optBool(raw, 'pressed'),
    controls: optTrimStr(raw, 'controls'),
    ariaLabel: optTrimStr(raw, 'ariaLabel'),
    title: optTrimStr(raw, 'title'),
    indicator: optBool(raw, 'indicator'),
    indicatorCount,
    indicatorMentions: clampedIndM && clampedIndM >= 1 ? clampedIndM : undefined,
    badgeCount,
    badgeIcon: optTrimStr(raw, 'badgeIcon'),
    mentionBadgeCount: rawMent !== undefined && badgeCount !== undefined ? Math.min(badgeCount, rawMent) : undefined,
    waitingBadgeCount: optFloorInt(raw['waitingBadgeCount']),
    badgeAction: parseBreadcrumbBadgeAction(raw['badgeAction']),
    mentionBadgeAction: parseBreadcrumbBadgeAction(raw['mentionBadgeAction']),
    waitingBadgeAction: parseBreadcrumbBadgeAction(raw['waitingBadgeAction']),
    focusKey: optTrimStr(raw, 'focusKey'),
    onTriggerChange: typeof raw['onTriggerChange'] === 'function' ? raw['onTriggerChange'] : undefined,
  });
}

function sameViewAction(a: BreadcrumbAction | undefined, b: BreadcrumbAction): boolean {
  return Boolean(
    a
    && a.onActivate === b.onActivate
    && a.hasPopup === b.hasPopup
    && a.expanded === b.expanded
    && a.pressed === b.pressed
    && a.controls === b.controls
    && a.ariaLabel === b.ariaLabel
    && a.title === b.title
    && a.indicator === b.indicator
    && a.indicatorCount === b.indicatorCount
    && a.indicatorMentions === b.indicatorMentions
    && a.badgeCount === b.badgeCount
    && a.badgeIcon === b.badgeIcon
    && a.mentionBadgeCount === b.mentionBadgeCount
    && a.waitingBadgeCount === b.waitingBadgeCount
    && sameBadgeAction(a.badgeAction, b.badgeAction)
    && sameBadgeAction(a.mentionBadgeAction, b.mentionBadgeAction)
    && sameBadgeAction(a.waitingBadgeAction, b.waitingBadgeAction)
    && a.focusKey === b.focusKey
    && a.onTriggerChange === b.onTriggerChange,
  );
}

const EMPTY_VIEW_ACTIONS: readonly TopbarViewAction[] = Object.freeze([]);

/** Validates and normalizes an untrusted `imp-workbench-view-actions` payload at the shell boundary. */
export function parseWorkbenchViewActions(raw: unknown): WorkbenchViewToolbar | null {
  if (!isRecord(raw)) return null;
  const rawActions = raw['actions'];
  const actions: TopbarViewAction[] = [];
  if (rawActions !== undefined && rawActions !== null) {
    if (!Array.isArray(rawActions)) return null;
    const seen = new Set<string>();
    for (const item of rawActions) {
      if (!isRecord(item) || typeof item['onActivate'] !== 'function') continue;
      const id = optTrimStr(item, 'id');
      const rawRole = item['role'];
      const role: TopbarViewActionRole | undefined =
        rawRole === 'create' || rawRole === 'refresh' ? rawRole : undefined;
      const icon = role === 'create'
        ? 'plus'
        : (optTrimStr(item, 'icon') ?? (role === 'refresh' ? 'refresh-cw' : undefined));
      const ariaLabel = optTrimStr(item, 'ariaLabel');
      if (!id || !icon || !ariaLabel || seen.has(id)) continue;
      seen.add(id);
      const rawPopup = item['hasPopup'];
      actions.push(freezeDefined<TopbarViewAction>({
        id,
        role,
        icon,
        ariaLabel,
        onActivate: item['onActivate'],
        title: optTrimStr(item, 'title'),
        action: optTrimStr(item, 'action'),
        part: optTrimStr(item, 'part'),
        disabled: optBool(item, 'disabled'),
        loading: optBool(item, 'loading'),
        active: optBool(item, 'active'),
        pressed: optBool(item, 'pressed'),
        hasPopup: optPopup(rawPopup) ?? (role === 'create' && rawPopup === undefined ? 'dialog' : undefined),
        expanded: optBool(item, 'expanded'),
        controls: optTrimStr(item, 'controls'),
        indicator: optBool(item, 'indicator'),
        onPointerDown: typeof item['onPointerDown'] === 'function' ? item['onPointerDown'] : undefined,
        onTriggerChange: typeof item['onTriggerChange'] === 'function' ? item['onTriggerChange'] : undefined,
      }));
    }
  }

  let tabs: TopbarViewTabs | null = null;
  const rawTabs = raw['tabs'];
  if (rawTabs !== undefined && rawTabs !== null) {
    if (!isRecord(rawTabs) || typeof rawTabs['onChange'] !== 'function' || !Array.isArray(rawTabs['items'])) {
      return null;
    }
    const ariaLabel = optStr(rawTabs['ariaLabel']) ?? 'View sections';
    const value = typeof rawTabs['value'] === 'string' ? rawTabs['value'] : '';
    const items: TopbarViewTabItem[] = [];
    const seenTabs = new Set<string>();
    for (const t of rawTabs['items']) {
      if (!isRecord(t)) continue;
      const id = trimStr(t['id']);
      const label = trimStr(t['label']);
      if (!id || !label || seenTabs.has(id)) continue;
      seenTabs.add(id);
      const count = optStr(t['count']);
      items.push(Object.freeze({ id, label, ...(count !== undefined ? { count } : {}) }));
    }
    if (items.length > 0) {
      tabs = Object.freeze({
        ariaLabel,
        value,
        items: Object.freeze(items),
        onChange: rawTabs['onChange'] as (id: string) => void,
      });
    }
  }

  return Object.freeze({
    actions: actions.length > 0 ? Object.freeze(actions) : EMPTY_VIEW_ACTIONS,
    tabs,
  });
}

function sameViewToolbar(a: WorkbenchViewToolbar | undefined, b: WorkbenchViewToolbar): boolean {
  if (!a || a.actions.length !== b.actions.length) return false;
  for (let i = 0; i < a.actions.length; i++) {
    const x = a.actions[i]!;
    const y = b.actions[i]!;
    if (
      x.id !== y.id
      || x.role !== y.role
      || x.icon !== y.icon
      || x.ariaLabel !== y.ariaLabel
      || x.title !== y.title
      || x.action !== y.action
      || x.part !== y.part
      || x.disabled !== y.disabled
      || x.loading !== y.loading
      || x.active !== y.active
      || x.pressed !== y.pressed
      || x.hasPopup !== y.hasPopup
      || x.expanded !== y.expanded
      || x.controls !== y.controls
      || x.indicator !== y.indicator
      || x.onActivate !== y.onActivate
      || x.onPointerDown !== y.onPointerDown
      || x.onTriggerChange !== y.onTriggerChange
    ) {
      return false;
    }
  }
  const ta = a.tabs;
  const tb = b.tabs;
  if (ta === null || tb === null) return ta === tb;
  if (
    ta.ariaLabel !== tb.ariaLabel
    || ta.value !== tb.value
    || ta.onChange !== tb.onChange
    || ta.items.length !== tb.items.length
  ) {
    return false;
  }
  for (let i = 0; i < ta.items.length; i++) {
    const x = ta.items[i]!;
    const y = tb.items[i]!;
    if (x.id !== y.id || x.label !== y.label || x.count !== y.count) return false;
  }
  return true;
}

/** Responsive presentation mode for a Workbench list-detail `<imp-split>` page. */
export type WorkbenchPageSplitMode = 'closed' | 'split' | 'drawer' | 'stack';

/** Resolves a list-detail page's mode across canonical (or page-configured) stack/drawer breakpoints. */
export function resolvePageSplitMode(
  hasDetail: boolean,
  viewportWidth: number,
  stackBelowPx = MOBILE_BREAKPOINT_PX,
  drawerBelowPx = DRAWER_BREAKPOINT_PX,
): WorkbenchPageSplitMode {
  if (!hasDetail) return 'closed';
  if (viewportWidth < stackBelowPx) return 'stack';
  if (viewportWidth < drawerBelowPx) return 'drawer';
  return 'split';
}

/** Clamps a persisted or dragged primary split ratio into `[0.28, 0.82]` rounded to 3 decimals. */
export function clampPageSplitRatio(n: unknown, fallback: number): number {
  const v = typeof n === 'number' && Number.isFinite(n) ? n : fallback;
  return Math.round(Math.min(0.82, Math.max(0.28, v)) * 1000) / 1000;
}

/** Parses a stored `{"ratio": number}` split payload, falling back cleanly on missing or invalid JSON. */
export function parseStoredSplitRatio(raw: string | null | undefined, fallback: number): number {
  if (!raw) return fallback;
  try {
    const parsed: unknown = JSON.parse(raw);
    if (!isRecord(parsed)) return fallback;
    return clampPageSplitRatio(parsed['ratio'], fallback);
  } catch {
    return fallback;
  }
}

/** Checks whether pane `index` is collapsed in either `ImpSplit`'s `boolean[]` or legacy `number[]` payloads. */
export function isSplitPaneCollapsed(collapsed: unknown, index: number): boolean {
  if (!Array.isArray(collapsed)) return false;
  if (typeof collapsed[index] === 'boolean') return collapsed[index];
  return collapsed.includes(index);
}

export type WorkbenchEscapeAction =
  | { readonly kind: 'none' }
  | { readonly kind: 'close_page_search' }
  | { readonly kind: 'dismiss_construct' }
  | { readonly kind: 'blur_editable' }
  | { readonly kind: 'clear_filter'; readonly scope: 'detail' | 'primary' }
  | { readonly kind: 'unwind_detail'; readonly keys: readonly string[] };

export interface WorkbenchEscapeInput {
  readonly topLayer: FocusLayer;
  readonly hasOverlay: boolean;
  readonly omniboxPopupOpen: boolean;
  readonly pageSearchOpen: boolean;
  readonly constructOpen: boolean;
  readonly constructFocused: boolean;
  readonly constructTarget: 'split' | 'tab' | null;
  readonly nonEmptyEditable: boolean;
  readonly page?: WorkbenchPageDescriptor | undefined;
  readonly params: Readonly<Record<string, string>>;
  readonly splitDetailOpen?: boolean | undefined;
  readonly headlessDetailOpen?: boolean | undefined;
  readonly detailFocused?: boolean | undefined;
  readonly detailFilterActive?: boolean | undefined;
  readonly primaryFilterActive?: boolean | undefined;
  readonly filterInputFocused?: boolean | undefined;
}

const ESCAPE_OVERLAY_SELECTOR = [
  'imp-dialog[open]',
  'imp-confirm-gate[open]',
  'imp-popover[open]',
  'imp-menu[open]',
  'imp-select[open]',
  'imp-sheet[open]',
  'imp-drawer[open]:not([pin="docked"])',
  'dialog[open]',
].join(',');

const VIEW_SWITCH_MODAL_SELECTOR =
  'dialog[open],imp-dialog[open],imp-confirm-gate[open],imp-sheet[open][aria-modal="true"],imp-drawer[open][aria-modal="true"]';
const VIEW_SWITCH_BLOCK_TARGET_SELECTOR =
  '[data-focus-capture]:not([data-focus-capture="false"]),[data-shortcut-capture]:not([data-shortcut-capture="false"]),[aria-modal="true"],dialog[open],imp-confirm-gate';

/** Returns active non-filter `detailParam` / `unwindParams` keys for a `[[ui.pages]]` route (or headless `thread`). */
export function collectPageEscapeUnwindKeys(
  page: WorkbenchPageDescriptor | undefined,
  params: Readonly<Record<string, string>>,
): readonly string[] {
  if (!page) {
    return (params['thread'] ?? '').length > 0 ? Object.freeze(['thread']) : Object.freeze([]);
  }
  const filters = new Set(page.filterParams);
  const out: string[] = [];
  const add = (key: string | undefined): void => {
    if (!key || filters.has(key) || out.includes(key)) return;
    const val = params[key] ?? '';
    if (val !== '' && val !== pageParamDefault(page, key)) out.push(key);
  };
  add(page.detailParam);
  for (const key of page.unwindParams) add(key);
  return Object.freeze(out);
}

const ESCAPE_NON_FILTER_PARAMS = new Set([
  'view', 'layout', 'channel', 'tab', 'workbench', 'change', 'rev', 'base', 'window',
]);

/** Returns active clearable route filter keys for a `[[ui.pages]]` route, preserving navigation/window context. */
export function collectPageEscapeFilterKeys(
  page: WorkbenchPageDescriptor | undefined,
  params: Readonly<Record<string, string>>,
): readonly string[] {
  const out: string[] = [];
  const add = (key: string): void => {
    if (!key || ESCAPE_NON_FILTER_PARAMS.has(key) || out.includes(key)) return;
    if (page && (key === page.scopeParam || key === page.detailParam)) return;
    const val = params[key] ?? '';
    const def = page ? pageParamDefault(page, key) : '';
    if (val === '' || val === def) return;
    if (key !== 'q' && def === '' && val === 'all') return;
    if (key === 'modified' && (val === '0' || val === 'false')) return;
    out.push(key);
  };
  if (!page) {
    add('q');
    add('filter');
    return Object.freeze(out);
  }
  for (const key of page.filterParams) add(key);
  if (page.params.includes('q')) add('q');
  if (page.params.includes('filter')) add('filter');
  return Object.freeze(out);
}

/** Pure layered `Escape` resolver across overlays, page search, `ui_construct`, detail routes, and active filters. */
export function resolveWorkbenchEscapeAction(input: WorkbenchEscapeInput): WorkbenchEscapeAction {
  if (input.hasOverlay) return { kind: 'none' };
  if (input.topLayer !== 'base' && input.topLayer !== 'pane') return { kind: 'none' };
  if (input.pageSearchOpen) return { kind: 'close_page_search' };
  if (input.omniboxPopupOpen) return { kind: 'none' };

  const rawKeys = collectPageEscapeUnwindKeys(input.page, input.params);
  const splitOpen = input.splitDetailOpen ?? isPageDetailOpen(input.page, input.params);
  const headlessOpen = Boolean(input.headlessDetailOpen);
  const keys = rawKeys.length > 0 ? rawKeys : (headlessOpen ? Object.freeze(['thread']) : rawKeys);
  const hasDetail = splitOpen || keys.length > 0 || headlessOpen;
  const detailFocused = Boolean(input.detailFocused);
  const detailFilterActive = Boolean(input.detailFilterActive);
  const primaryFilterActive = Boolean(input.primaryFilterActive);
  const filterInputFocused = Boolean(input.filterInputFocused);

  let next: WorkbenchEscapeAction = { kind: 'none' };
  if (input.constructOpen && (input.constructFocused || input.constructTarget === 'tab')) {
    next = { kind: 'dismiss_construct' };
  } else if (detailFocused && detailFilterActive) {
    next = { kind: 'clear_filter', scope: 'detail' };
  } else if (filterInputFocused && !detailFocused && primaryFilterActive) {
    next = { kind: 'clear_filter', scope: 'primary' };
  } else if (hasDetail) {
    next = { kind: 'unwind_detail', keys };
  } else if (input.constructOpen) {
    next = { kind: 'dismiss_construct' };
  } else if (primaryFilterActive) {
    next = { kind: 'clear_filter', scope: 'primary' };
  }
  if (next.kind !== 'none' && input.nonEmptyEditable && !(filterInputFocused && next.kind === 'clear_filter')) {
    return { kind: 'blur_editable' };
  }
  return next;
}

function buildPageSearchMeta(page: WorkbenchPageDescriptor | undefined, detail = false): WorkbenchPageSearchMeta {
  if (!page) {
    return Object.freeze({
      view: SETTINGS_PAGE_ID,
      label: SETTINGS_PAGE_DESCRIPTOR.search.label,
      placeholder: SETTINGS_PAGE_DESCRIPTOR.search.placeholder,
      icon: SETTINGS_PAGE_DESCRIPTOR.search.icon,
    });
  }
  if (detail && page.layout === 'split') {
    const label = page.search.detailLabel || page.detailTitle || page.search.label;
    return Object.freeze({
      view: page.detailParam || `${page.id}-detail`,
      label,
      placeholder: page.search.detailPlaceholder || `Search ${label}\u2026`,
      icon: page.search.icon,
    });
  }
  return Object.freeze({
    view: page.id,
    label: page.search.label,
    placeholder: page.search.placeholder,
    icon: page.search.icon,
  });
}

function detailSearchActionId(page: WorkbenchPageDescriptor): string {
  return page.search.detailActionId || `search-${page.id}-detail`;
}

/** Strips dedicated topbar `icon: 'search'` actions (unified under omnibox `?`) while preserving all other actions. */
export function stripSearchViewActions(
  actions: readonly TopbarViewAction[],
): readonly TopbarViewAction[] {
  if (actions.length === 0 || !actions.some((a) => a.icon === 'search')) return actions;
  return Object.freeze(actions.filter((act) => act.icon !== 'search'));
}

/** Pure domain-free breadcrumb resolver for `#pane-topbar` driven strictly by `WorkbenchPageDescriptor`. */
export function buildWorkbenchBreadcrumbs(
  p: WorkbenchParams,
  overrides: Readonly<Partial<Record<WorkbenchViewId, WorkbenchDetailBreadcrumbEventDetail>>>,
  settingsSnap: SettingsSnapshot | null,
  actions: {
    readonly onPopDetail: (view: WorkbenchViewId) => void;
    readonly onPatchParams: (patch: Partial<WorkbenchParams>) => void;
  },
  viewActions?: Readonly<Partial<Record<WorkbenchViewId, BreadcrumbAction>>>,
  pagesOrRegistry?: readonly WorkbenchPageDescriptor[] | WorkbenchPageRegistry,
): readonly BreadcrumbSegment[] {
  const reg = asPageRegistry(pagesOrRegistry);
  const page = reg.byId.get(p.view);
  if (!page) return [{ label: 'Impromptu' }];

  const rootAction = viewActions?.[page.id];
  const makeRoot = (label: string, fallbackActivate?: () => void, title?: string): BreadcrumbSegment => {
    if (rootAction) return { label, ...(title ? { title } : {}), action: rootAction };
    return fallbackActivate
      ? { label, ...(title ? { title } : {}), onActivate: fallbackActivate }
      : { label, ...(title ? { title } : {}) };
  };
  const matchOverride = (
    routeKeys: readonly string[],
    subKey = '',
  ): WorkbenchDetailBreadcrumbEventDetail | null => {
    const ov = overrides[page.id];
    if (!ov || ov.segments.length === 0) return null;
    if (ov.keys && ov.keys.length > 0 && routeKeys.length > 0) {
      const ovKeys = new Set(ov.keys.map((k) => k.trim().toLowerCase()).filter(Boolean));
      const matched = routeKeys.some((rk) => ovKeys.has(rk.trim().toLowerCase()));
      if (!matched) return null;
    }
    if (subKey && ov.model !== undefined && ov.model.trim().toLowerCase() !== subKey.trim().toLowerCase()) {
      return null;
    }
    return ov;
  };
  const mapTail = (segs: readonly WorkbenchDetailBreadcrumbSegment[]): readonly BreadcrumbSegment[] =>
    segs.map((seg, idx) => {
      const badge = typeof seg.badge === 'number' && Number.isFinite(seg.badge) && seg.badge >= 1 ? Math.floor(seg.badge) : undefined;
      const badgeIcon = optStr(seg.badgeIcon);
      const rawM = typeof seg.mentionBadge === 'number' && Number.isFinite(seg.mentionBadge) && seg.mentionBadge >= 1
        ? Math.floor(seg.mentionBadge)
        : undefined;
      const mentionBadge = rawM !== undefined ? (badge !== undefined ? Math.min(badge, rawM) : rawM) : undefined;
      const waitingBadge = optFloorInt(seg.waitingBadge);
      const isLast = idx === segs.length - 1;
      return {
        label: seg.label,
        ...(seg.title ? { title: seg.title } : {}),
        ...(seg.meta ? { meta: seg.meta } : {}),
        ...(badge !== undefined ? { badge } : {}),
        ...(badgeIcon !== undefined ? { badgeIcon } : {}),
        ...(mentionBadge !== undefined ? { mentionBadge } : {}),
        ...(waitingBadge !== undefined ? { waitingBadge } : {}),
        ...(!isLast && seg.patch
          ? { onActivate: () => actions.onPatchParams(seg.patch!) }
          : {}),
        ...(isLast && seg.badgeAction ? { badgeAction: seg.badgeAction } : {}),
        ...(isLast && seg.mentionBadgeAction ? { mentionBadgeAction: seg.mentionBadgeAction } : {}),
        ...(isLast && seg.waitingBadgeAction ? { waitingBadgeAction: seg.waitingBadgeAction } : {}),
        ...(isLast && seg.action ? { action: seg.action } : {}),
      };
    });
  const buildPrincipalCrumbs = (rawVal: string, isHuman: boolean): readonly BreadcrumbSegment[] => {
    const clean = rawVal.replace(/^@+/, '').replace(isHuman ? /^human:/i : /^agent:/i, '').trim().replace(/^@+/, '') || rawVal;
    const ov = matchOverride(isHuman ? [`human:${clean}`] : [rawVal, clean, `@${clean}`]);
    const rootLabel = ov?.rootLabel || (isHuman ? 'Profile' : page.title);
    const rootTitle = ov?.rootTitle || (isHuman ? 'previous view' : undefined);
    const rootNode: BreadcrumbSegment = isHuman && !ov?.rootLabel
      ? { label: rootLabel, ...(rootTitle ? { title: rootTitle } : {}), onActivate: () => actions.onPopDetail(page.id) }
      : makeRoot(rootLabel, () => actions.onPopDetail(page.id), rootTitle);
    return [rootNode, ...mapTail(ov?.segments ?? [{ label: formatPrincipalCrumbLabel(rawVal) }])];
  };

  if (page.id === SETTINGS_PAGE_ID) {
    const sec = p['section'] ?? '';
    if (!sec) return [makeRoot(page.title)];
    const label = formatSettingsSectionLabel(sec, settingsSnap);
    return [makeRoot(page.title, () => actions.onPopDetail(page.id)), { label }];
  }

  const scopeKey = page.scopeParam;
  const scopeVal = scopeKey ? (p[scopeKey] ?? '') : '';
  const detailKey = page.detailParam;
  const detailVal = detailKey && isPageDetailOpen(page, p) ? (p[detailKey] ?? '') : '';
  const filterSet = new Set(page.filterParams);
  const activeUnwinds: Array<{ readonly key: string; readonly value: string }> = [];
  for (const key of page.unwindParams) {
    if (key === detailKey || filterSet.has(key)) continue;
    const val = p[key] ?? '';
    if (val && val !== pageParamDefault(page, key)) {
      activeUnwinds.push({ key, value: val });
    }
  }

  if (page.layout === 'split' && detailKey) {
    if (scopeKey) {
      const clearScopePatch: Record<string, string> = {
        [scopeKey]: pageParamDefault(page, scopeKey),
        [detailKey]: pageParamDefault(page, detailKey),
      };
      if (!detailVal) {
        const ov = matchOverride([`${scopeKey}:${scopeVal || 'main'}`, ...(scopeVal ? [scopeVal] : [])]);
        const tail = ov?.segments ?? (scopeVal ? [{ label: scopeVal }] : null);
        if (!tail) return [makeRoot(page.title)];
        return [
          makeRoot(ov?.rootLabel || page.title, () => actions.onPatchParams(clearScopePatch), ov?.rootTitle),
          ...mapTail(tail),
        ];
      }
      const ov = matchOverride([detailVal]);
      const leafLabel = page.detailTitle || detailVal;
      const tail: readonly WorkbenchDetailBreadcrumbSegment[] = ov?.segments ?? (scopeVal
        ? [{ label: scopeVal, patch: { [scopeKey]: scopeVal, [detailKey]: pageParamDefault(page, detailKey) } }, { label: leafLabel }]
        : [{ label: leafLabel }]);
      const onRoot = scopeVal
        ? () => actions.onPatchParams(clearScopePatch)
        : () => actions.onPopDetail(page.id);
      return [makeRoot(ov?.rootLabel || page.title, onRoot, ov?.rootTitle), ...mapTail(tail)];
    }

    const parent = activeUnwinds[0];
    if (!detailVal && !parent) return [makeRoot(page.title)];
    const principalKey = parent?.key === 'human' ? 'human' : (detailVal && detailKey === 'agent' ? 'agent' : '');
    if (principalKey) {
      return buildPrincipalCrumbs(principalKey === 'human' ? parent!.value : detailVal, principalKey === 'human');
    }
    const keys = [
      ...(detailVal ? [detailVal, `${detailKey}:${detailVal}`] : []),
      ...activeUnwinds.flatMap((u) => [u.value, `${u.key}:${u.value}`]),
    ];
    const subKey = activeUnwinds.find((u) => u.key === 'model')?.value ?? '';
    const ov = matchOverride(keys, subKey);
    const fallback: readonly WorkbenchDetailBreadcrumbSegment[] =
      parent && detailVal && parent.value !== detailVal
        ? [
            { label: parent.value, patch: { [parent.key]: parent.value, [detailKey]: pageParamDefault(page, detailKey) } },
            { label: detailVal },
          ]
        : [{ label: detailVal || parent!.value }];
    return [
      makeRoot(ov?.rootLabel || page.title, () => actions.onPopDetail(page.id), ov?.rootTitle),
      ...mapTail(ov?.segments ?? fallback),
    ];
  }

  // Single-pane plugin page: unwind params (plus scope fallback when non-filter) drive detail crumbs.
  if (activeUnwinds.length === 0) {
    const scopeFallback =
      page.unwindParams.find((k) => {
        const v = p[k] ?? '';
        return Boolean(v && v !== pageParamDefault(page, k));
      });
    if (!scopeFallback) return [makeRoot(page.title)];
    const val = p[scopeFallback]!;
    const ov = matchOverride([val]);
    return [
      makeRoot(ov?.rootLabel || page.title, () => actions.onPopDetail(page.id), ov?.rootTitle),
      ...mapTail(ov?.segments ?? [{ label: val }]),
    ];
  }

  const primary = activeUnwinds[0]!;
  if (primary.key === 'human' || primary.key === 'agent') {
    return buildPrincipalCrumbs(primary.value, primary.key === 'human');
  }

  const secondary = activeUnwinds.length > 1 ? activeUnwinds[activeUnwinds.length - 1]! : undefined;
  const subKey = secondary && secondary.value !== primary.value ? secondary.value : '';
  const ov = matchOverride(activeUnwinds.map((u) => u.value), subKey);
  const fallback: readonly WorkbenchDetailBreadcrumbSegment[] =
    secondary && secondary.value !== primary.value
      ? [
          {
            label: primary.value,
            patch: { [primary.key]: primary.value, [secondary.key]: pageParamDefault(page, secondary.key) },
          },
          { label: secondary.value },
        ]
      : [{ label: primary.value }];
  return [
    makeRoot(ov?.rootLabel || page.title, () => actions.onPopDetail(page.id), ov?.rootTitle),
    ...mapTail(ov?.segments ?? fallback),
  ];
}

export interface WorkbenchRouteResolution {
  readonly params: WorkbenchParams;
  readonly defaultPageId: string;
  /** True when the incoming URL used a stale/unknown `?view=`, an alias slug, unowned managed params, or a redundant default `view`. */
  readonly shouldReplaceUrl: boolean;
}

function normalizePageParamValue(
  page: WorkbenchPageDescriptor | undefined,
  key: string,
  raw: string | null | undefined,
): string {
  const def = pageParamDefault(page, key);
  if (raw === null || raw === undefined) return def;
  if (key === 'q') return raw;
  const trimmed = raw.trim();
  if (page?.scopeParam === key && key === 'channel' && trimmed.toLowerCase() === 'main') return '';
  return trimmed || def;
}

function buildNormalizedWorkbenchParams(
  view: WorkbenchViewId,
  page: WorkbenchPageDescriptor | undefined,
  values: Readonly<Record<string, string | undefined>>,
  registry: WorkbenchPageRegistry,
  extraKeys?: Iterable<string>,
): WorkbenchParams {
  const out: Record<string, string> = { ...DEFAULT_WORKBENCH_PARAMS, view };
  for (const key of registry.managedParams) {
    if (!(key in out)) out[key] = '';
  }
  if (page) {
    for (const key of page.params) {
      out[key] = normalizePageParamValue(page, key, values[key]);
    }
  }
  if (extraKeys) {
    for (const key of extraKeys) {
      if (key !== 'store' && !isValidPageParamKey(key)) continue;
      if (page && page.params.includes(key)) continue;
      const v = values[key];
      if (v !== undefined) {
        out[key] = key === 'q' ? v : (key === 'store' ? normalizeSpaceId(v) : (key === 'channel' && v.trim().toLowerCase() === 'main' ? '' : v.trim()));
      }
    }
  }
  return Object.freeze(out as WorkbenchParams);
}

/** Resolves `URLSearchParams` against active `[[ui.pages]]` (aliases, defaults, and stale deep-link fallback; `specs/workbench.md` §7.3 #2–#3). */
export function parseWorkbenchRoute(
  search: URLSearchParams,
  opts?: {
    readonly pages?: readonly WorkbenchPageDescriptor[] | WorkbenchPageRegistry;
    readonly defaultView?: string;
    readonly allowUnownedView?: string;
  },
): WorkbenchRouteResolution {
  const reg = asPageRegistry(opts?.pages);
  const def = resolveDefaultPage(reg, opts?.defaultView ?? '');
  const fallbackId = def.pageId || SETTINGS_PAGE_ID;
  const hasView = search.has('view');
  const rawView = (search.get('view') ?? '').trim().toLowerCase();

  let page: WorkbenchPageDescriptor | undefined;
  let resolvedView: string;
  let aliasParams: Readonly<Record<string, string>> = {};
  let shouldReplaceUrl = false;
  let staleFallback = false;

  if (!hasView || !rawView) {
    resolvedView = fallbackId;
    page = reg.byId.get(resolvedView);
    aliasParams = def.aliasParams;
    if (hasView) shouldReplaceUrl = true;
  } else if (reg.byId.has(rawView)) {
    page = reg.byId.get(rawView);
    resolvedView = rawView;
    if (rawView === fallbackId && Object.keys(def.aliasParams).length === 0) {
      shouldReplaceUrl = true;
    }
  } else if (reg.aliasById.has(rawView)) {
    const hit = reg.aliasById.get(rawView)!;
    page = hit.page;
    resolvedView = hit.page.id;
    aliasParams = hit.alias.params;
    shouldReplaceUrl = true;
  } else if (opts?.allowUnownedView && rawView === opts.allowUnownedView) {
    resolvedView = rawView;
    page = undefined;
  } else {
    resolvedView = fallbackId;
    page = reg.byId.get(resolvedView);
    aliasParams = def.aliasParams;
    shouldReplaceUrl = true;
    staleFallback = true;
  }

  const owned = new Set<string>(page?.params ?? []);
  const values: Record<string, string> = { ...aliasParams };
  const passthroughKeys: string[] = [];
  for (const [k, v] of search.entries()) {
    if (k === 'view') continue;
    if (k === 'layout' && v === 'mvp') {
      shouldReplaceUrl = true;
      continue;
    }
    if (k === 'store') {
      const ns = normalizeSpaceId(v);
      if (ns) {
        values['store'] = ns;
        if (!passthroughKeys.includes('store')) passthroughKeys.push('store');
      } else {
        shouldReplaceUrl = true;
      }
      continue;
    }
    if (page) {
      if (!staleFallback && owned.has(k)) {
        const trimmed = k === 'q' ? v : v.trim();
        if (trimmed || !(k in aliasParams)) values[k] = v;
      } else if (owned.has(k) || reg.managedParams.has(k) || Object.hasOwn(DEFAULT_WORKBENCH_PARAMS, k)) {
        shouldReplaceUrl = true;
      }
    } else if (isValidPageParamKey(k)) {
      values[k] = v;
      passthroughKeys.push(k);
    }
  }

  const params = buildNormalizedWorkbenchParams(
    resolvedView,
    page,
    values,
    reg,
    page ? (passthroughKeys.length > 0 ? passthroughKeys : undefined) : passthroughKeys,
  );
  return Object.freeze({ params, defaultPageId: fallbackId, shouldReplaceUrl });
}

export function parseWorkbenchParams(
  search: URLSearchParams,
  fallbackOrPages?: WorkbenchViewId | readonly WorkbenchPageDescriptor[] | WorkbenchPageRegistry,
  defaultView = '',
): WorkbenchParams {
  if (typeof fallbackOrPages === 'string') {
    return parseWorkbenchRoute(search, { defaultView: fallbackOrPages }).params;
  }
  if (fallbackOrPages !== undefined) {
    return parseWorkbenchRoute(search, { pages: fallbackOrPages, defaultView }).params;
  }
  return parseWorkbenchRoute(search, { defaultView }).params;
}

function stripStaleMvpLayoutParam(search: URLSearchParams): URLSearchParams {
  let hasStale = false;
  for (const [k, v] of search.entries()) {
    if (k === 'layout' && v === 'mvp') {
      hasStale = true;
      break;
    }
  }
  if (!hasStale) return search;
  const next = new URLSearchParams();
  for (const [k, v] of search.entries()) {
    if (k === 'layout' && v === 'mvp') continue;
    next.append(k, v);
  }
  return next;
}

/**
 * Rewrites a single-segment static-shell navigation path (`${basePath}/<id>`) to
 * `${basePath}/?view=<id>` so server-side 303 view-alias routes swallowed by a
 * Service Worker cached `shell.html` still resolve through `parseWorkbenchRoute`
 * (or fall back cleanly when the owning plugin is disabled).
 */
export function normalizeStaticShellViewPath(
  pathname: string,
  search: string,
  hash: string,
  basePath = '',
): string | null {
  const rootPath = `${basePath.trim().replace(/\/+$/, '')}/`;
  if (!pathname.startsWith(rootPath)) return null;
  const seg = pathname.slice(rootPath.length);
  if (!isValidPageId(seg)) return null;
  const next = new URLSearchParams();
  next.set('view', seg);
  for (const [k, v] of new URLSearchParams(search).entries()) {
    if (k === 'view' || k === 'token' || (k === 'layout' && v === 'mvp')) continue;
    next.append(k, v);
  }
  return `${rootPath}?${next.toString()}${hash}`;
}

const VIEW_CMD_PREFIX = 'workbench.view.';

export interface BuildWorkbenchGoItemsOptions {
  readonly activeView: string;
  readonly activeSection?: string;
  readonly query: string;
  readonly layouts: readonly OmniboxItem[];
  readonly disabledPlugins: readonly string[];
  readonly sections: readonly {
    readonly id: string;
    readonly category: string;
    readonly title: string;
    readonly description?: string;
    readonly order: number;
    readonly plugin?: string;
  }[];
}

/** Projects enabled views, layouts (active-view sub-views first), and Settings sections for `>` Go. */
export function buildWorkbenchGoItems(opts: BuildWorkbenchGoItemsOptions): readonly OmniboxItem[] {
  const disabled = new Set(opts.disabledPlugins);
  const active = opts.activeView.trim().toLowerCase();
  const activeSec = (opts.activeSection ?? '').trim().toLowerCase();
  const hasQuery = opts.query.trim().length > 0;
  const items: OmniboxItem[] = [];
  const seenViews = new Set<string>();
  let viewIdx = 0;
  let subIdx = 0;
  let layoutIdx = 0;

  for (const it of opts.layouts) {
    if (it.id.startsWith('layout:')) {
      const rest = it.id.slice('layout:'.length);
      const sep = rest.indexOf(':');
      const owner = sep >= 0 ? rest.slice(0, sep) : '';
      if (owner && disabled.has(owner)) continue;
    }
    const cmd = it.commandId ?? '';
    const hasArgs = Boolean(it.args && Object.keys(it.args).length > 0);
    if (cmd.startsWith(VIEW_CMD_PREFIX)) {
      const vid = cmd.slice(VIEW_CMD_PREFIX.length).toLowerCase();
      if (!hasArgs) {
        if (!vid || seenViews.has(vid)) continue;
        seenViews.add(vid);
        const isCur = vid === active;
        items.push({
          ...it,
          id: `go:view:${vid}`,
          category: 'Views',
          badge: isCur ? 'Current' : 'View',
          keywords: [...(it.keywords ?? []), 'view', 'page', 'go', vid],
          scoreBoost: isCur ? 310 : 340 - Math.min(20, viewIdx++),
        });
        continue;
      }
      if (vid === active) {
        items.push({
          ...it,
          id: `go:${it.id}`,
          category: 'This view',
          badge: 'View',
          keywords: [...(it.keywords ?? []), 'view', 'go', vid],
          scoreBoost: 540 - Math.min(20, subIdx++),
        });
        continue;
      }
    }
    items.push({
      ...it,
      id: `go:${it.id}`,
      category: 'Layouts',
      badge: 'Layout',
      scoreBoost: (cmd.startsWith(VIEW_CMD_PREFIX) ? 170 : 160) - Math.min(20, layoutIdx++),
    });
  }

  if (!seenViews.has('settings') && !disabled.has('workbench')) {
    const isCur = active === 'settings';
    items.push({
      id: 'go:view:settings',
      label: 'Settings',
      description: 'Open rolled-up core & plugin Settings.',
      category: 'Views',
      icon: 'settings',
      badge: isCur ? 'Current' : 'View',
      keywords: ['settings', 'view', 'page', 'go'],
      door: 'two-way',
      scoreBoost: isCur ? 310 : 340 - Math.min(20, viewIdx),
      commandId: 'workbench.view.settings',
    });
  }

  if (!disabled.has('workbench')) {
    items.push({
      id: 'go:workbench.nav.customize',
      label: 'Customize navigation',
      description: 'Reorder, pin, unpin, or reset navigation bar views.',
      category: 'Layouts',
      icon: 'sliders',
      badge: 'Layout',
      keywords: ['customize', 'navigation', 'nav', 'bar', 'rail', 'pin', 'unpin', 'reorder', 'reset'],
      door: 'two-way',
      scoreBoost: 150 - Math.min(20, layoutIdx++),
      commandId: 'workbench.nav.customize',
    });
  }

  const inSettings = active === 'settings';
  if ((inSettings || hasQuery) && opts.sections.length > 0) {
    if (inSettings && activeSec) {
      items.push({
        id: 'go:settings:all',
        label: 'All settings',
        description: 'Show every Settings section',
        category: 'Settings',
        icon: 'settings',
        badge: 'Section',
        keywords: ['settings', 'all', 'sections'],
        door: 'two-way',
        scoreBoost: 565,
        commandId: 'workbench.view.settings',
        args: { section: '', q: '' },
      });
    }
    const sorted = [...opts.sections].sort((a, b) => a.order - b.order || a.id.localeCompare(b.id)).slice(0, 48);
    sorted.forEach((sec, idx) => {
      const id = sec.id.trim();
      if (!id) return;
      const title = sec.title.trim() || id;
      items.push({
        id: `go:settings:${id}`,
        label: title,
        description: sec.description?.trim() || `Settings \u00b7 ${sec.category}`,
        category: 'Settings',
        icon: 'settings',
        badge: inSettings && activeSec === id.toLowerCase() ? 'Current' : 'Section',
        keywords: [id, title, sec.category, ...(sec.plugin ? [sec.plugin] : []), 'settings', 'section'],
        door: 'two-way',
        scoreBoost: (inSettings ? (hasQuery ? 300 : 560) : 120) - Math.min(40, idx),
        commandId: 'workbench.view.settings',
        args: { section: id, q: '' },
      });
    });
  }

  return items;
}

export function serializeWorkbenchParams(
  base: URLSearchParams,
  p: WorkbenchParams,
  pagesOrRegistry?: readonly WorkbenchPageDescriptor[] | WorkbenchPageRegistry,
  defaultView = '',
): URLSearchParams {
  const reg = asPageRegistry(pagesOrRegistry);
  const def = resolveDefaultPage(reg, defaultView);
  const defaultPageId = def.pageId || SETTINGS_PAGE_ID;
  const page = reg.byId.get(p.view);
  const next = new URLSearchParams();
  const managed = new Set<string>([...Object.keys(DEFAULT_WORKBENCH_PARAMS), ...reg.managedParams]);
  for (const [k, v] of base.entries()) {
    if (k === 'layout' && v === 'mvp') continue;
    if (!managed.has(k)) next.append(k, v);
  }
  const elideView = p.view === defaultPageId && Object.keys(def.aliasParams).length === 0;
  if (p.view && !elideView) next.set('view', p.view);
  if (page) {
    for (const key of page.params) {
      const val = p[key] ?? '';
      const defVal = pageParamDefault(page, key);
      if (val && val !== defVal) next.set(key, val);
    }
    const storeVal = normalizeSpaceId(p['store']);
    if (storeVal) next.set('store', storeVal);
  } else {
    for (const [key, val] of Object.entries(p)) {
      if (key === 'view' || (key !== 'store' && !isValidPageParamKey(key))) continue;
      if (val) next.set(key, val);
    }
  }
  return next;
}

export function createBrowserUrlDriver(win: Window): WorkbenchUrlDriver {
  return {
    read: () => new URLSearchParams(win.location.search),
    write(params, mode) {
      const qs = params.toString();
      const target = `${win.location.pathname}${qs ? `?${qs}` : ''}${win.location.hash}`;
      const current = `${win.location.pathname}${win.location.search}${win.location.hash}`;
      if (target === current) return;
      if (mode === 'push') win.history.pushState(null, '', target);
      else win.history.replaceState(null, '', target);
    },
    subscribe(onPop, sig) {
      win.addEventListener('popstate', onPop, { signal: sig });
    },
    href: () => win.location.href,
  };
}

export interface AuthRequiredHandlerOptions {
  readonly signal: AbortSignal;
  readonly client?: ImpClient;
  readonly fetchFn?: typeof fetch;
  readonly reload?: (() => void) | null;
  readonly resumeAuth: () => void;
  /** Optional single-flight cookie refresh (rejects on offline/transport error; `false` = confirmed expiry). */
  readonly refreshSession?: () => Promise<boolean>;
  readonly onReconnecting?: () => void;
  readonly onAuthExpired?: () => void | Promise<void>;
}

/**
 * Guards `StoreTransport.onAuthRequired` with `GET /api/auth/status` so:
 * 1. Only a genuinely unauthenticated session (`401` or `auth_required && !authenticated`) reloads `/` to the login wall.
 * 2. Non-auth `403`s (e.g. CSRF / `Origin` mismatch) never trigger a reload loop and never loop `resumeAuth()`.
 * 3. A stale `auth = true` latch in `SharedWorker('imp-sse-v2')` after re-login clears via a single `resumeAuth()` with zero reload.
 */
export function createAuthRequiredHandler(opts: AuthRequiredHandlerOptions): () => void {
  let probeInflight = false;
  let resumeUsed = false;
  let reloaded = false;
  return () => {
    opts.onReconnecting?.();
    if (opts.signal.aborted || probeInflight || reloaded) return;
    const cl = opts.client ?? (opts.fetchFn ? createImpClient({ fetch: opts.fetchFn }) : (typeof globalThis.fetch === 'function' ? getDefaultImpClient() : null));
    if (!cl) return;
    probeInflight = true;
    void (async () => {
      try {
        let r: Response;
        if (hasStaticOrGlobalDirectStore(typeof document !== 'undefined' ? document : null)) {
          const ds = await loadDirectStoreModule().catch(() => null);
          const b = ds?.getDirectStoreBinding(cl) ?? null;
          r = b
            ? await ds!.storeFetch(cl, b, undefined, '/api/auth/status', { cache: 'no-store', signal: opts.signal })
            : await cl.fetch('/api/auth/status', { cache: 'no-store', signal: opts.signal });
        } else {
          r = await cl.fetch('/api/auth/status', {
            cache: 'no-store',
            signal: opts.signal,
          });
        }
        if (opts.signal.aborted) return;
        let unauthenticated = r.status === 401;
        let authenticated = false;
        if (!unauthenticated && r.ok) {
          const d: unknown = await r.json().catch(() => null);
          if (isRecord(d)) {
            unauthenticated = d['auth_required'] === true && d['authenticated'] === false;
            authenticated = d['authenticated'] === true;
          }
        }
        if (unauthenticated && opts.refreshSession && (r.status !== 401 || !opts.client)) {
          // Propagate rejections to the outer catch so offline/transport errors never trigger expiry/wipe.
          const refreshed = await opts.refreshSession();
          if (opts.signal.aborted) return;
          if (refreshed) {
            opts.resumeAuth();
            return;
          }
        }
        if (unauthenticated) {
          if (!reloaded) {
            reloaded = true;
            try { await opts.onAuthExpired?.(); } catch { /* ignore cleanup failure */ }
            if (opts.signal.aborted) return;
            if (opts.reload) {
              try { opts.reload(); } catch { /* ignore non-navigable harnesses */ }
            }
          }
        } else if (authenticated && !resumeUsed) {
          resumeUsed = true;
          opts.resumeAuth();
        }
      } catch {
        // Transient network failure or abort: remain reconnecting without reloading.
      } finally {
        probeInflight = false;
      }
    })();
  };
}

export const DISMISSED_UPDATE_STORAGE_KEY = 'imp.ui.dismissedUpdateBuildId';
const HOT_RELOAD_SW_CACHE_PREFIX = 'imp-sw-v1:';
const RESUME_VERSION_CHECK_MIN_MS = 1_500;

export interface HotReloadVersionInfo {
  readonly uiBuildId: string;
  readonly cssBuildId?: string;
}

export interface HotReloadServerChangeInfo {
  readonly cssOnly?: boolean;
  readonly cssBuildId?: string;
}

export type HotReloadOutcome = 'noop' | 'css_swapped' | 'prompted' | 'dismissed';

export interface HotReloadControllerOptions {
  readonly loadedBuildId: string;
  readonly hasExplicitLoadedId: boolean;
  readonly flushDraft: () => void;
  readonly swapStylesheets: (cssBuildId: string) => void;
  readonly performReload: () => Promise<boolean | void>;
  readonly updateAvailable: Signal<string | null>;
  readonly storage?: Pick<Storage, 'getItem' | 'setItem' | 'removeItem'> | null;
  readonly fetchVersion?: () => Promise<HotReloadVersionInfo | null>;
  readonly now?: () => number;
  readonly storageKey?: string;
  readonly isOffline?: () => boolean;
  readonly onServerBuild?: (serverBuildId: string) => void;
  readonly onPromptUpdate?: (buildId: string) => void;
  readonly onClearUpdatePrompt?: () => void;
}

export interface HotReloadController {
  readonly loadedBuildId: () => string;
  handleServerBuild(serverBuildId: string, info?: HotReloadServerChangeInfo): HotReloadOutcome;
  notifyStagedUpdate(buildId: string): HotReloadOutcome;
  dismissUpdate(buildId?: string): void;
  handleOffline(): void;
  manualReload(): Promise<void>;
  checkVersionOnResume(force?: boolean): Promise<HotReloadOutcome>;
}

function readStorageKey(
  storage: Pick<Storage, 'getItem'> | null | undefined,
  key: string,
): string | null {
  try {
    return storage?.getItem(key) ?? null;
  } catch {
    return null;
  }
}

function writeStorageKey(
  storage: Pick<Storage, 'setItem'> | null | undefined,
  key: string,
  val: string,
): void {
  try {
    storage?.setItem(key, val);
  } catch {
    // Ignore private-mode / sandboxed storage errors.
  }
}

function removeStorageKey(
  storage: Pick<Storage, 'removeItem'> | null | undefined,
  key: string,
): void {
  try {
    storage?.removeItem(key);
  } catch {
    // Ignore private-mode / sandboxed storage errors.
  }
}

export const WORKBENCH_LOCAL_STORAGE_KEY = 'imp.wb.local.v1' as const;
const LOCAL_STORAGE_PROTO_KEYS = new Set(['__proto__', 'constructor', 'prototype']);

/**
 * Lightweight `StateStorage` adapter persisting only `state.local('persisted', ...)` entries
 * (such as widget read watermarks and UI preferences) to synchronous Web Storage across reloads,
 * without caching remote Store snapshots or outbox rows.
 */
export function createWorkbenchLocalStateStorage(
  storage: Pick<Storage, 'getItem' | 'setItem' | 'removeItem'> | null | undefined,
  storageKey: string = WORKBENCH_LOCAL_STORAGE_KEY,
): StateStorage {
  const readMap = (): Record<string, JsonValue> => {
    const out: Record<string, JsonValue> = {};
    const raw = readStorageKey(storage, storageKey);
    if (!raw) return out;
    try {
      const parsed: unknown = JSON.parse(raw);
      if (!isRecord(parsed)) return out;
      for (const k of Object.keys(parsed)) {
        if (!k || LOCAL_STORAGE_PROTO_KEYS.has(k)) continue;
        const v = parsed[k];
        if (v !== undefined) out[k] = v as JsonValue;
      }
    } catch {
      // Ignore malformed persisted JSON and start clean.
    }
    return out;
  };
  let closed = false;
  return {
    async load() {
      return {
        meta: null,
        nodes: [],
        rows: [],
        edges: [],
        outbox: [],
        localPersisted: closed ? {} : readMap(),
      };
    },
    async saveCheckpoint() {},
    async saveOutbox() {},
    async saveLocal(key, value) {
      if (closed || !key || LOCAL_STORAGE_PROTO_KEYS.has(key)) return;
      const next = readMap();
      if (value === undefined) delete next[key];
      else next[key] = value;
      if (Object.keys(next).length === 0) removeStorageKey(storage, storageKey);
      else writeStorageKey(storage, storageKey, JSON.stringify(next));
    },
    async clearRemoteCache() {},
    async purge() {
      removeStorageKey(storage, storageKey);
    },
    close() {
      closed = true;
    },
  };
}

/** Persisted `state.local('persisted', ...)` key storing the desktop navigation rail collapse preference. */
export const WORKBENCH_RAIL_COLLAPSED_KEY = 'workbench.nav.rail_collapsed.v1' as const;

export interface WorkbenchRailPrefStoreOptions {
  readonly state: Pick<StateController, 'local'>;
  readonly instanceId?: string;
  /** Optional synchronous instance-scoped boot-hint storage (via `wbStorageKey`) for 0-CLS collapsed reloads. */
  readonly bootStorage?: Pick<Storage, 'getItem' | 'setItem' | 'removeItem'> | null;
}

export interface WorkbenchRailPrefStore {
  readonly desktopCollapsed: ReadonlySignal<boolean>;
  readonly compactExpanded: ReadonlySignal<boolean>;
  hydrate(): void;
  setDesktopCollapsed(collapsed: boolean): void;
  /** Toggles (or sets) rail expansion for `viewportWidth`; returns the resulting expanded state. */
  toggle(viewportWidth: number, expanded?: boolean): boolean;
  clear(opts?: { readonly persist?: boolean }): void;
  dispose(): void;
}

/**
 * Manages the desktop (`>= 1024px`) navigation rail collapse preference via `@imp/core/state`
 * `state.local('persisted', WORKBENCH_RAIL_COLLAPSED_KEY, null)` paired with a synchronous
 * `wbStorageKey(instanceId, 'rail')` boot hint so collapsed reloads paint at their final width
 * on frame 0 (`CLS <= 0.01`). Tablet (`600..1023px`) expansion stays session-local so crossing
 * or toggling on narrow viewports never overwrites the desktop preference.
 */
export function createWorkbenchRailPrefStore(
  opts: WorkbenchRailPrefStoreOptions,
): WorkbenchRailPrefStore {
  const persisted = opts.state.local<JsonValue>('persisted', WORKBENCH_RAIL_COLLAPSED_KEY, null);
  const hintKey = wbStorageKey(opts.instanceId ?? 'default', 'rail');
  const syncHint = (collapsed: boolean): void => {
    if (collapsed) writeStorageKey(opts.bootStorage, hintKey, '1');
    else removeStorageKey(opts.bootStorage, hintKey);
  };
  const seeded = persisted.peek();
  const desktopCollapsed = signal<boolean>(
    typeof seeded === 'boolean' ? seeded : readStorageKey(opts.bootStorage, hintKey) === '1',
  );
  const compactExpanded = signal<boolean>(false);
  let hydrated = false;
  let touchedBeforeHydrate = false;
  let clearedBeforeHydrate = false;

  const stopSync = effect(() => {
    const val = persisted.value;
    if (!hydrated || typeof val !== 'boolean') return;
    if (desktopCollapsed.peek() !== val) desktopCollapsed.value = val;
    syncHint(val);
  });

  const setDesktopCollapsed = (collapsed: boolean): void => {
    const next = Boolean(collapsed);
    clearedBeforeHydrate = false;
    if (!hydrated) touchedBeforeHydrate = true;
    if (desktopCollapsed.peek() !== next) desktopCollapsed.value = next;
    syncHint(next);
    if (persisted.peek() !== next && (next || persisted.peek() === true || !hydrated)) {
      persisted.value = next;
    }
  };

  return {
    desktopCollapsed,
    compactExpanded,
    hydrate(): void {
      if (hydrated) return;
      hydrated = true;
      if (clearedBeforeHydrate || touchedBeforeHydrate) {
        const cur = clearedBeforeHydrate ? null : desktopCollapsed.peek();
        clearedBeforeHydrate = touchedBeforeHydrate = false;
        if (persisted.peek() !== cur) persisted.value = cur;
        syncHint(cur === true);
        return;
      }
      const stored = persisted.peek();
      if (typeof stored === 'boolean') {
        if (desktopCollapsed.peek() !== stored) withHydrating(() => { desktopCollapsed.value = stored; });
        syncHint(stored);
      } else if (desktopCollapsed.peek()) {
        persisted.value = true;
      }
    },
    setDesktopCollapsed,
    toggle(viewportWidth: number, expanded?: boolean): boolean {
      if (!Number.isFinite(viewportWidth) || viewportWidth < RAIL_BREAKPOINT_PX) return false;
      const current = resolveRailExpanded(viewportWidth, desktopCollapsed.peek(), compactExpanded.peek());
      const nextExpanded = typeof expanded === 'boolean' ? expanded : !current;
      if (viewportWidth >= RAIL_EXPAND_BREAKPOINT_PX) {
        setDesktopCollapsed(!nextExpanded);
      } else if (compactExpanded.peek() !== nextExpanded) {
        compactExpanded.value = nextExpanded;
      }
      return nextExpanded;
    },
    clear(clearOpts?: { readonly persist?: boolean }): void {
      desktopCollapsed.value = false;
      compactExpanded.value = false;
      touchedBeforeHydrate = false;
      syncHint(false);
      if (clearOpts?.persist !== false) {
        if (hydrated) {
          if (persisted.peek() !== null) persisted.value = null;
        } else {
          clearedBeforeHydrate = true;
        }
      } else if (!hydrated) {
        hydrated = true;
      }
    },
    dispose(): void {
      stopSync();
    },
  };
}

/** Persisted `state.local('persisted', ...)` key storing scoped `#pane-topbar` action layouts. */
export const WORKBENCH_ACTION_LAYOUT_KEY = 'workbench.topbar.action_layout.v1' as const;

export type WorkbenchActionLayoutMap = Readonly<Record<string, TopbarActionLayout>>;

export interface WorkbenchActionLayoutStoreOptions {
  readonly state: Pick<StateController, 'local'>;
  readonly instanceId?: string;
  readonly principalHash?: string;
  readonly storeId?: string;
  /** Optional synchronous `(instanceId, principalHash, storeId)` boot-hint storage for 0-CLS reloads. */
  readonly bootStorage?: Pick<Storage, 'getItem' | 'setItem' | 'removeItem'> | null;
}

export interface WorkbenchActionLayoutStore {
  readonly hintKey: string;
  readonly layouts: ReadonlySignal<WorkbenchActionLayoutMap>;
  hydrate(): void;
  get(viewId: string): TopbarActionLayout | null;
  set(viewId: string, next: TopbarActionLayout | null): boolean;
  replaceAll(next: WorkbenchActionLayoutMap): void;
  clear(opts?: { readonly persist?: boolean }): void;
  dispose(): void;
}

const EMPTY_ACTION_LAYOUTS: WorkbenchActionLayoutMap = Object.freeze({});
const MAX_ACTION_LAYOUT_VIEWS = 64;
const MAX_ACTION_LAYOUT_SCOPES = 16;
function isSafeActionLayoutKey(k: string): boolean {
  return !LOCAL_STORAGE_PROTO_KEYS.has(k);
}

function parseActionLayoutMap(raw: unknown): WorkbenchActionLayoutMap {
  if (!isRecord(raw)) return EMPTY_ACTION_LAYOUTS;
  const out: Record<string, TopbarActionLayout> = {};
  let count = 0;
  for (const [k, v] of Object.entries(raw)) {
    if (!isSafeActionLayoutKey(k) || !isValidPageId(k)) continue;
    const clean = normalizeTopbarActionLayout(v);
    if (!clean) continue;
    out[k] = clean;
    if (++count >= MAX_ACTION_LAYOUT_VIEWS) break;
  }
  return count > 0 ? Object.freeze(out) : EMPTY_ACTION_LAYOUTS;
}

function sameActionLayoutMap(a: WorkbenchActionLayoutMap, b: WorkbenchActionLayoutMap): boolean {
  if (a === b) return true;
  const ka = Object.keys(a);
  const kb = Object.keys(b);
  return ka.length === kb.length && ka.every((k) => sameTopbarActionLayout(a[k], b[k]));
}

function readActionLayoutScopes(raw: unknown): Record<string, JsonObject> {
  if (!isRecord(raw) || raw['v'] !== 1 || !isRecord(raw['scopes'])) return {};
  const out: Record<string, JsonObject> = {};
  let count = 0;
  for (const [k, v] of Object.entries(raw['scopes'])) {
    if (!isSafeActionLayoutKey(k) || !isRecord(v)) continue;
    out[k] = v as JsonObject;
    if (++count >= MAX_ACTION_LAYOUT_SCOPES) break;
  }
  return out;
}

function putBoundedRecord<V>(rec: Record<string, V>, key: string, val: V, max: number): void {
  delete rec[key];
  const keys = Object.keys(rec);
  while (keys.length >= max) delete rec[keys.shift()!];
  rec[key] = val;
}

function createScopedLayoutStore<T>(
  opts: WorkbenchActionLayoutStoreOptions,
  storageKey: string,
  hintPrefix: string,
  empty: T,
  parse: (raw: unknown) => T,
  same: (a: T, b: T) => boolean,
  toJson: (val: T) => JsonObject | null,
  markHydrating = false,
) {
  const persisted = opts.state.local<JsonValue>('persisted', storageKey, null);
  const iid = normalizeInstanceId(opts.instanceId ?? 'default');
  const ph = encodeURIComponent((opts.principalHash ?? '').trim() || 'anon').slice(0, 64);
  const sid = encodeURIComponent((opts.storeId ?? '').trim() || 'default').slice(0, 64);
  const scopeKey = `${encodeURIComponent(iid)}:${ph}:${sid}`;
  const hintKey = wbStorageKey(iid, `${hintPrefix}:${ph}:${sid}`);

  const readScope = (raw: JsonValue): { readonly has: boolean; readonly value: T } => {
    const scopes = readActionLayoutScopes(raw);
    return Object.hasOwn(scopes, scopeKey)
      ? { has: true, value: parse(scopes[scopeKey]) }
      : { has: false, value: empty };
  };
  const parseHint = (raw: string | null): T => {
    if (!raw) return empty;
    try { return parse(JSON.parse(raw)); } catch { return empty; }
  };
  const syncHint = (val: T): void => {
    if (!toJson(val)) removeStorageKey(opts.bootStorage, hintKey);
    else writeStorageKey(opts.bootStorage, hintKey, JSON.stringify(val));
  };
  const writeScope = (val: T): void => {
    const scopes = readActionLayoutScopes(persisted.peek());
    const encoded = toJson(val);
    if (!encoded) {
      if (!Object.hasOwn(scopes, scopeKey)) return;
      delete scopes[scopeKey];
    } else {
      putBoundedRecord(scopes, scopeKey, encoded, MAX_ACTION_LAYOUT_SCOPES);
    }
    persisted.value = Object.keys(scopes).length === 0 ? null : { v: 1, scopes };
  };

  const seeded = readScope(persisted.peek());
  const sig = signal<T>(seeded.has ? seeded.value : parseHint(readStorageKey(opts.bootStorage, hintKey)));
  let hydrated = false;
  let touchedBeforeHydrate = false;
  let clearedBeforeHydrate = false;

  const setIfChanged = (next: T, hydrating = false): void => {
    if (same(sig.peek(), next)) return;
    if (hydrating) withHydrating(() => { sig.value = next; });
    else sig.value = next;
  };

  const stopSync = effect(() => {
    const val = persisted.value;
    if (!hydrated) return;
    const next = readScope(val).value;
    setIfChanged(next);
    syncHint(next);
  });

  const commit = (next: T): void => {
    clearedBeforeHydrate = false;
    if (!hydrated) touchedBeforeHydrate = true;
    setIfChanged(next);
    syncHint(next);
    if (hydrated) writeScope(next);
  };

  return {
    hintKey,
    sig,
    commit,
    parseHint,
    setIfChanged,
    hydrate(): void {
      if (hydrated) return;
      hydrated = true;
      if (clearedBeforeHydrate || touchedBeforeHydrate) {
        const cur = clearedBeforeHydrate ? empty : sig.peek();
        if (clearedBeforeHydrate) clearedBeforeHydrate = false;
        else touchedBeforeHydrate = false;
        writeScope(cur);
        syncHint(cur);
        return;
      }
      const stored = readScope(persisted.peek());
      if (stored.has) {
        setIfChanged(stored.value, markHydrating);
        syncHint(stored.value);
      } else if (toJson(sig.peek())) {
        writeScope(sig.peek());
      }
    },
    clear(clearOpts?: { readonly persist?: boolean }): void {
      sig.value = empty;
      touchedBeforeHydrate = false;
      syncHint(empty);
      if (clearOpts?.persist !== false) {
        if (hydrated) writeScope(empty);
        else clearedBeforeHydrate = true;
      } else if (!hydrated) {
        hydrated = true;
      }
    },
    dispose(): void {
      stopSync();
    },
  };
}

/**
 * Manages per-view `#pane-topbar` action placement/order preferences partitioned by
 * `(instanceId, principalHash, storeId)` in `state.local('persisted', ...)` plus a
 * synchronous `wbStorageKey(instanceId, 'actions:<ph>:<sid>')` boot hint wiped on `purgeInstance`.
 */
export function createWorkbenchActionLayoutStore(
  opts: WorkbenchActionLayoutStoreOptions,
): WorkbenchActionLayoutStore {
  const s = createScopedLayoutStore<WorkbenchActionLayoutMap>(
    opts,
    WORKBENCH_ACTION_LAYOUT_KEY,
    'actions',
    EMPTY_ACTION_LAYOUTS,
    parseActionLayoutMap,
    sameActionLayoutMap,
    (m) => (Object.keys(m).length ? (m as unknown as JsonObject) : null),
  );
  return {
    hintKey: s.hintKey,
    layouts: s.sig,
    hydrate: s.hydrate,
    get(viewId: string): TopbarActionLayout | null {
      return isSafeActionLayoutKey(viewId) && Object.hasOwn(s.sig.peek(), viewId)
        ? (s.sig.peek()[viewId] ?? null)
        : null;
    },
    set(viewId: string, next: TopbarActionLayout | null): boolean {
      if (!isSafeActionLayoutKey(viewId) || !isValidPageId(viewId)) return false;
      const cur = s.sig.peek();
      const prev = Object.hasOwn(cur, viewId) ? (cur[viewId] ?? null) : null;
      const clean = normalizeTopbarActionLayout(next);
      if (sameTopbarActionLayout(prev, clean)) return false;
      const copy: Record<string, TopbarActionLayout> = { ...cur };
      if (!clean) delete copy[viewId];
      else putBoundedRecord(copy, viewId, clean, MAX_ACTION_LAYOUT_VIEWS);
      s.commit(Object.keys(copy).length === 0 ? EMPTY_ACTION_LAYOUTS : Object.freeze(copy));
      return true;
    },
    replaceAll(next: WorkbenchActionLayoutMap): void {
      s.commit(parseActionLayoutMap(next));
    },
    clear: s.clear,
    dispose: s.dispose,
  };
}

/** Persisted `state.local('persisted', ...)` key storing scoped shared desktop/mobile nav layouts. */
export const WORKBENCH_NAV_LAYOUT_KEY = 'workbench.nav.layout.v1' as const;

export interface WorkbenchNavLayoutStoreOptions {
  readonly state: Pick<StateController, 'local'>;
  readonly instanceId?: string;
  readonly principalHash?: string;
  readonly storeId?: string;
  /** Optional synchronous `(instanceId, principalHash, storeId)` boot-hint storage for 0-flash reloads. */
  readonly bootStorage?: Pick<Storage, 'getItem' | 'setItem' | 'removeItem'> | null;
}

export interface WorkbenchNavLayoutStore {
  readonly hintKey: string;
  readonly layout: ReadonlySignal<WorkbenchNavLayout | null>;
  hydrate(): void;
  set(next: WorkbenchNavLayout | null): boolean;
  /** Applies a server-backed `ui.nav_rail` user config without clobbering diverged local edits unless `force` is true. */
  applyConfigured(next: WorkbenchNavLayout | null, force?: boolean): boolean;
  applyExternalHint(raw: string | null): void;
  clear(opts?: { readonly persist?: boolean }): void;
  dispose(): void;
}

/**
 * Manages the shared desktop/mobile nav bar layout partitioned by `(instanceId, principalHash, storeId)`
 * in `state.local('persisted', ...)` plus a synchronous `wbStorageKey(instanceId, 'nav:<ph>:<sid>')`
 * boot hint wiped on `purgeInstance`.
 */
export function createWorkbenchNavLayoutStore(
  opts: WorkbenchNavLayoutStoreOptions,
): WorkbenchNavLayoutStore {
  const s = createScopedLayoutStore<WorkbenchNavLayout | null>(
    opts,
    WORKBENCH_NAV_LAYOUT_KEY,
    'nav',
    null,
    normalizeWorkbenchNavLayout,
    sameWorkbenchNavLayout,
    (v) => (v ? { pinned: [...v.pinned], unpinned: [...v.unpinned] } : null),
    true,
  );
  const cfgKey = `${s.hintKey}:cfg`;
  let lastCfg = s.parseHint(readStorageKey(opts.bootStorage, cfgKey));
  let hydrated = false;
  let pendingCfg: WorkbenchNavLayout | null | undefined;
  const applyConfigured = (next: WorkbenchNavLayout | null, force = false): boolean => {
    const clean = normalizeWorkbenchNavLayout(next);
    if (!hydrated && !force) { pendingCfg = clean; return false; }
    pendingCfg = undefined;
    if (!force && sameWorkbenchNavLayout(clean, lastCfg)) return false;
    const prevCfg = lastCfg;
    lastCfg = clean;
    if (!clean) removeStorageKey(opts.bootStorage, cfgKey);
    else writeStorageKey(opts.bootStorage, cfgKey, JSON.stringify(clean));
    const cur = s.sig.peek();
    if ((force || cur === null || sameWorkbenchNavLayout(cur, prevCfg)) && !sameWorkbenchNavLayout(cur, clean)) {
      s.commit(clean);
      return true;
    }
    return false;
  };
  return {
    hintKey: s.hintKey,
    layout: s.sig,
    hydrate(): void {
      s.hydrate();
      hydrated = true;
      if (pendingCfg !== undefined) applyConfigured(pendingCfg);
    },
    set(next: WorkbenchNavLayout | null): boolean {
      const clean = normalizeWorkbenchNavLayout(next);
      if (sameWorkbenchNavLayout(s.sig.peek(), clean)) return false;
      s.commit(clean);
      return true;
    },
    applyConfigured,
    applyExternalHint(raw: string | null): void {
      s.setIfChanged(s.parseHint(raw), true);
    },
    clear(clearOpts): void {
      lastCfg = null;
      pendingCfg = undefined;
      removeStorageKey(opts.bootStorage, cfgKey);
      removeStorageKey(opts.bootStorage, `${s.hintKey}:rcfg`);
      s.clear(clearOpts);
    },
    dispose: s.dispose,
  };
}

/** Persisted `state.local('persisted', ...)` key storing scoped per-page filter params. */
export const WORKBENCH_VIEW_FILTERS_KEY = 'workbench.view_filters.v1' as const;

export type WorkbenchFilterParamKey = string;

const EMPTY_VIEW_FILTER_PATCH: WorkbenchViewFilterPatch = Object.freeze({});

const MAX_VIEW_FILTER_SCOPES = 8;
const MAX_VIEW_FILTER_BUCKETS = 64;
const MAX_VIEW_FILTER_SUBSCOPE_LEN = 64;
const MAX_VIEW_FILTER_SCOPE_PART_LEN = 127;
const MAX_VIEW_FILTER_SCOPE_KEY_LEN = 256;
const MAX_VIEW_FILTER_STORE_UID_LEN = 128;

export type WorkbenchViewFilterPatch = Readonly<Record<string, string>>;

export interface WorkbenchParamsTransition {
  readonly next: WorkbenchParams;
  readonly explicitFilter: boolean;
  readonly restored: boolean;
  readonly bucketChanged: boolean;
}

export interface WorkbenchViewFilterStoreOptions {
  readonly state: Pick<StateController, 'local'>;
  readonly instanceId?: string;
  readonly getPrincipal?: () => string;
  readonly pages?: readonly WorkbenchPageDescriptor[] | WorkbenchPageRegistry;
  readonly getPages?: () => readonly WorkbenchPageDescriptor[] | WorkbenchPageRegistry;
  readonly getDefaultView?: () => string;
  readonly getAllowUnownedView?: () => string | undefined;
  readonly getComposerTarget?: () => { readonly pageId: string; readonly detailParam: string } | null;
}

export interface WorkbenchViewFilterStore {
  get(view: WorkbenchViewId, scopeValue?: string): WorkbenchViewFilterPatch;
  record(params: WorkbenchParams): void;
  resolveInitial(initialParams: WorkbenchParams, initialSearch: URLSearchParams): void;
  resolveTransition(
    prev: WorkbenchParams,
    patch: Partial<WorkbenchParams>,
    opts?: { readonly resetDetail?: boolean },
  ): WorkbenchParamsTransition;
  commit(next: WorkbenchParams, transition: Pick<WorkbenchParamsTransition, 'explicitFilter' | 'restored' | 'bucketChanged'>): void;
  hydrate(current: WorkbenchParams): WorkbenchParams | null;
  reconcilePages(current: WorkbenchParams): WorkbenchParams | null;
  syncPrincipal(current: WorkbenchParams): WorkbenchParams | null;
  bindStoreUid(storeUid: string, current: WorkbenchParams): WorkbenchParams | null;
  clearScope(current?: WorkbenchParams): WorkbenchParams | null;
  clearAll(opts?: { readonly persist?: boolean }): void;
  projectWidgetParams(params: WorkbenchParams, widgetKind?: string, viewerUserName?: string): JsonObject;
}

function sameWorkbenchParams(a: WorkbenchParams, b: WorkbenchParams): boolean {
  if (a === b) return true;
  const keys = new Set<string>([...Object.keys(a), ...Object.keys(b)]);
  for (const k of keys) {
    if ((a[k] ?? '') !== (b[k] ?? '')) return false;
  }
  return true;
}

function normalizePageScopeValue(page: WorkbenchPageDescriptor | undefined, raw: string | undefined): string {
  const trimmed = (raw ?? '').trim();
  if (!trimmed) return '';
  if (page?.scopeParam === 'channel' && trimmed.toLowerCase() === 'main') return '';
  if (page?.scopeParam && trimmed === pageParamDefault(page, page.scopeParam)) return '';
  return trimmed;
}

function pageScopeFromParams(page: WorkbenchPageDescriptor | undefined, p: Readonly<Record<string, string | undefined>>): string {
  if (!page?.scopeParam) return '';
  return normalizePageScopeValue(page, p[page.scopeParam]);
}

export interface WorkbenchComposerRouteScope {
  readonly onComposerPage: boolean;
  readonly thread: string;
  readonly scopeParam: string;
  readonly scopeValue: string;
  readonly omniDraftKey: string;
  readonly defaultChannel: string;
}

const isThreadSplitPage = (pg: WorkbenchPageDescriptor): boolean =>
  pg.layout === 'split' && pg.detailParam === 'thread';

const isComposerCandidatePage = (pg: WorkbenchPageDescriptor): boolean =>
  pg.mode === 'module' && (isThreadSplitPage(pg) || pg.scopeParam === 'channel');

const isEligibleDeferredModule = (
  e: WorkbenchPluginEntry,
  dis: ReadonlySet<string>,
  isAssetUrl: (url: string) => boolean,
): e is WorkbenchPluginEntry & { readonly entryUrl: string } =>
  e.name !== 'workbench' && !dis.has(e.name) && isFirstPartyPluginEntry(e) && !!e.entryUrl && isAssetUrl(e.entryUrl);

function resolveDeferredPlugins(
  entries: readonly WorkbenchPluginEntry[],
  disabled: readonly string[],
  settled: ReadonlySet<string>,
  isAssetUrl: (url: string) => boolean,
  match: (entry: WorkbenchPluginEntry) => boolean,
): readonly string[] {
  const ds = new Set(disabled);
  return Object.freeze(
    entries
      .filter((e) => !settled.has(e.name) && isEligibleDeferredModule(e, ds, isAssetUrl) && match(e))
      .map((e) => e.name)
      .sort((a, b) => a.localeCompare(b)),
  );
}

/** Lists unsettled, enabled first-party plugins declaring composer-capable module page metadata. */
export function resolveDeferredComposerPlugins(
  entries: readonly WorkbenchPluginEntry[],
  disabled: readonly string[],
  settled: ReadonlySet<string>,
  isAssetUrl: (url: string) => boolean,
): readonly string[] {
  return resolveDeferredPlugins(entries, disabled, settled, isAssetUrl, (e) =>
    Boolean(e.pages?.some(isComposerCandidatePage)),
  );
}

/** Lists unsettled, enabled first-party plugins opted into `[ui.omnibox].enabled = true`. */
export function resolveDeferredOmniboxPlugins(
  entries: readonly WorkbenchPluginEntry[],
  disabled: readonly string[],
  settled: ReadonlySet<string>,
  isAssetUrl: (url: string) => boolean,
): readonly string[] {
  return resolveDeferredPlugins(entries, disabled, settled, isAssetUrl, (e) => e.omnibox?.enabled === true);
}

/** Scopes omnibox thread, draft key, and default channel strictly to the active composer's page. */
export function resolveComposerRouteScope(
  p: Readonly<Record<string, string | undefined>> & { readonly view: string },
  reg: WorkbenchPageRegistry,
  comp: Pick<WorkbenchComposerContribution, 'targetPageId' | 'detailParam' | 'scopeParam'> | null | undefined,
): WorkbenchComposerRouteScope {
  const cpg = (comp ? reg.byId.get(comp.targetPageId) : undefined)
    ?? reg.pages.find(isThreadSplitPage);
  const targetPageId = comp?.targetPageId ?? cpg?.id ?? '';
  const onComposerPage = Boolean(targetPageId) && p.view === targetPageId;
  const dk = comp?.detailParam ?? cpg?.detailParam ?? '';
  const sk = comp?.scopeParam ?? cpg?.scopeParam ?? '';
  const thread = onComposerPage && dk ? (p[dk] ?? '').trim() : '';
  const rawScope = onComposerPage && sk ? normalizePageScopeValue(cpg, p[sk]) : '';
  const scopeValue = sk === 'channel' && rawScope.toLowerCase() === DEFAULT_COMPOSER_CHANNEL ? '' : rawScope;
  const omniDraftKey = scopeValue ? (sk === 'channel' ? `channel:${scopeValue}` : `omni:${sk}:${scopeValue}`) : 'omni';
  const defaultChannel = sk === 'channel' && scopeValue
    ? (normalizeChannelId(scopeValue) ?? DEFAULT_COMPOSER_CHANNEL)
    : DEFAULT_COMPOSER_CHANNEL;
  return Object.freeze({ onComposerPage, thread, scopeParam: sk, scopeValue, omniDraftKey, defaultChannel });
}

export interface MobileComposerNavCheck {
  readonly prev: WorkbenchParams;
  readonly next: WorkbenchParams;
  readonly page: WorkbenchPageDescriptor | undefined;
  readonly headlessActive?: boolean;
  readonly composer?: Pick<WorkbenchComposerContribution, 'targetPageId' | 'scopeParam' | 'detailParam'> | null;
  readonly detailParam?: string;
}

/** Decides whether a route transition should blur a focused mobile composer. */
export function shouldDismissMobileComposerOnNav(input: MobileComposerNavCheck): boolean {
  const { prev, next, page: pg, headlessActive = false, composer, detailParam } = input;
  if (prev.view !== next.view) return true;
  if (detailParam && (prev[detailParam] ?? '') !== (next[detailParam] ?? '')) return true;
  if (headlessActive || !pg) {
    if ((prev['channel'] ?? '') !== (next['channel'] ?? '') || (prev['thread'] ?? '') !== (next['thread'] ?? '')) {
      return true;
    }
    if (!pg) return false;
  }
  if (pg.scopeParam && (prev[pg.scopeParam] ?? '') !== (next[pg.scopeParam] ?? '')) return true;
  if (pg.detailParam && (prev[pg.detailParam] ?? '') !== (next[pg.detailParam] ?? '')) return true;
  if (composer && composer.targetPageId === next.view) {
    if (composer.scopeParam && (prev[composer.scopeParam] ?? '') !== (next[composer.scopeParam] ?? '')) return true;
    if (composer.detailParam && (prev[composer.detailParam] ?? '') !== (next[composer.detailParam] ?? '')) return true;
  }
  if (pg.params.includes('tab') && (prev['tab'] ?? '') !== (next['tab'] ?? '')) return true;
  for (const key of pg.unwindParams) {
    if ((prev[key] ?? '') !== (next[key] ?? '')) return true;
  }
  return false;
}

function viewFilterBucketKey(page: WorkbenchPageDescriptor | undefined, view: WorkbenchViewId, scopeValue = ''): string {
  if (!page?.scopeParam) return view;
  const sc = normalizePageScopeValue(page, scopeValue).toLowerCase();
  return sc ? `${page.id}:${sc}` : page.id;
}

function parseRawFilterBucketKey(bucket: string): { readonly pageId: string; readonly subScope: string } | null {
  if (!bucket || LOCAL_STORAGE_PROTO_KEYS.has(bucket)) return null;
  const colon = bucket.indexOf(':');
  if (colon < 0) {
    return isValidPageId(bucket) ? { pageId: bucket, subScope: '' } : null;
  }
  const pageId = bucket.slice(0, colon);
  const subScope = bucket.slice(colon + 1);
  if (!isValidPageId(pageId)) return null;
  if (
    !subScope
    || subScope.length > MAX_VIEW_FILTER_SUBSCOPE_LEN
    || subScope !== subScope.trim().toLowerCase()
    || subScope === 'main'
  ) {
    return null;
  }
  return { pageId, subScope };
}

function maxFilterValueLen(key: string): number {
  if (key === 'q') return 512;
  if (key === 'filter') return 64;
  return 128;
}

function normalizePersistedFilterValue(
  page: WorkbenchPageDescriptor | undefined,
  key: string,
  raw: unknown,
): string | null {
  if (typeof raw !== 'string' || !isValidPageParamKey(key) || LOCAL_STORAGE_PROTO_KEYS.has(key)) return null;
  if (key === 'q') {
    if (!raw.trim() || raw.length > maxFilterValueLen(key)) return null;
    return raw;
  }
  const val = raw.trim();
  if (!val || val.length > maxFilterValueLen(key)) return null;
  if (page && val === pageParamDefault(page, key)) return null;
  if ((key === 'status' || key === 'executor' || key === 'source') && val.toLowerCase() === 'all') return null;
  if (key === 'modified' && val !== '1' && val !== 'true') return null;
  return val;
}

function extractPageFilterPatch(
  page: WorkbenchPageDescriptor | undefined,
  source: Readonly<Record<string, unknown>>,
): WorkbenchViewFilterPatch {
  if (!page || page.filterParams.length === 0) return EMPTY_VIEW_FILTER_PATCH;
  const out: Record<string, string> = {};
  for (const key of page.filterParams) {
    if (!Object.hasOwn(source, key)) continue;
    const norm = normalizePersistedFilterValue(page, key, source[key]);
    if (norm !== null) out[key] = norm;
  }
  return Object.freeze(out);
}

function sanitizeStoredBucketPatch(
  page: WorkbenchPageDescriptor | undefined,
  source: Readonly<Record<string, unknown>>,
): WorkbenchViewFilterPatch {
  if (page) return extractPageFilterPatch(page, source);
  // Preserve bounded, sanitized filter patches for pages whose plugin manifest has not loaded yet.
  const out: Record<string, string> = {};
  let count = 0;
  for (const key of Object.keys(source)) {
    if (count >= 16) break;
    const norm = normalizePersistedFilterValue(undefined, key, source[key]);
    if (norm !== null) {
      out[key] = norm;
      count += 1;
    }
  }
  return Object.freeze(out);
}

function hasFilterEntries(patch: WorkbenchViewFilterPatch): boolean {
  return Object.keys(patch).length > 0;
}

function sameFilterPatch(a: WorkbenchViewFilterPatch | undefined, b: WorkbenchViewFilterPatch | undefined): boolean {
  const ak = a ? Object.keys(a) : [];
  const bk = b ? Object.keys(b) : [];
  if (ak.length !== bk.length) return false;
  return ak.every((k) => a?.[k] === b?.[k]);
}

function hasExplicitPatchFilter(page: WorkbenchPageDescriptor | undefined, patch: Partial<WorkbenchParams>): boolean {
  return Boolean(page && page.filterParams.some((k) => patch[k] !== undefined));
}

function hasExplicitSearchFilter(page: WorkbenchPageDescriptor | undefined, search: URLSearchParams): boolean {
  return Boolean(page && page.filterParams.some((k) => search.has(k)));
}

function extractExplicitSearchFilterPatch(
  page: WorkbenchPageDescriptor | undefined,
  search: URLSearchParams,
): Partial<WorkbenchParams> | undefined {
  if (!page) return undefined;
  const out: Record<string, string> = {};
  let any = false;
  for (const key of page.filterParams) {
    if (!search.has(key)) continue;
    out[key] = search.get(key) ?? '';
    any = true;
  }
  return any ? out : undefined;
}

/** Returns `params` with the active page's remembered `filterParams` reset to their declared defaults. */
export function stripWorkbenchViewFilters(
  params: WorkbenchParams,
  pagesOrRegistry?: readonly WorkbenchPageDescriptor[] | WorkbenchPageRegistry,
): WorkbenchParams {
  const reg = asPageRegistry(pagesOrRegistry);
  return applyFilterPatchToParams(params, reg.byId.get(params.view), EMPTY_VIEW_FILTER_PATCH);
}

function applyFilterPatchToParams(
  params: WorkbenchParams,
  page: WorkbenchPageDescriptor | undefined,
  patch: WorkbenchViewFilterPatch,
): WorkbenchParams {
  if (!page || page.filterParams.length === 0) return params;
  const next: Record<string, string> = { ...params };
  let changed = false;
  for (const key of page.filterParams) {
    const val = patch[key] ?? pageParamDefault(page, key);
    if ((params[key] ?? '') !== val) {
      next[key] = val;
      changed = true;
    }
  }
  return changed ? Object.freeze(next as WorkbenchParams) : params;
}

interface ViewFilterScopeRecord {
  storeUid: string;
  readonly buckets: Map<string, WorkbenchViewFilterPatch>;
}

function parsePersistedViewFilters(raw: unknown, reg: WorkbenchPageRegistry): Map<string, ViewFilterScopeRecord> {
  const scopes = new Map<string, ViewFilterScopeRecord>();
  if (!isRecord(raw) || raw['v'] !== 1 || !isRecord(raw['s'])) return scopes;
  const rawScopes = raw['s'];
  for (const scopeKey of Object.keys(rawScopes)) {
    if (!scopeKey || scopeKey.length > MAX_VIEW_FILTER_SCOPE_KEY_LEN || LOCAL_STORAGE_PROTO_KEYS.has(scopeKey)) {
      continue;
    }
    const entry = rawScopes[scopeKey];
    if (!isRecord(entry) || !isRecord(entry['b'])) continue;
    const rawUid = trimStr(entry['u']);
    const storeUid = rawUid.length <= MAX_VIEW_FILTER_STORE_UID_LEN ? rawUid : '';
    const buckets = new Map<string, WorkbenchViewFilterPatch>();
    const rawBuckets = entry['b'];
    for (const bk of Object.keys(rawBuckets)) {
      const parsedBk = parseRawFilterBucketKey(bk);
      if (!parsedBk) continue;
      const page = reg.byId.get(parsedBk.pageId);
      if (page && parsedBk.subScope && !page.scopeParam) continue;
      const rawPatch = rawBuckets[bk];
      if (!isRecord(rawPatch)) continue;
      const patch = sanitizeStoredBucketPatch(page, rawPatch);
      if (!hasFilterEntries(patch)) continue;
      buckets.set(bk, patch);
      if (buckets.size >= MAX_VIEW_FILTER_BUCKETS) break;
    }
    if (buckets.size === 0) continue;
    scopes.set(scopeKey, { storeUid, buckets });
    if (scopes.size >= MAX_VIEW_FILTER_SCOPES) break;
  }
  return scopes;
}

function serializePersistedViewFilters(scopes: ReadonlyMap<string, ViewFilterScopeRecord>): JsonValue {
  const s: Record<string, JsonValue> = {};
  let count = 0;
  for (const [scopeKey, rec] of scopes) {
    if (rec.buckets.size === 0) continue;
    const b: Record<string, JsonValue> = {};
    for (const [bk, patch] of rec.buckets) {
      if (!hasFilterEntries(patch)) continue;
      const clean: Record<string, string> = {};
      for (const [k, v] of Object.entries(patch)) {
        if (typeof v === 'string') clean[k] = v;
      }
      b[bk] = clean;
    }
    if (Object.keys(b).length === 0) continue;
    s[scopeKey] = rec.storeUid ? { u: rec.storeUid, b } : { b };
    count += 1;
  }
  return count === 0 ? null : { v: 1, s };
}

function evictOldestBucket(buckets: Map<string, WorkbenchViewFilterPatch>): void {
  while (buckets.size > MAX_VIEW_FILTER_BUCKETS) {
    let victim: string | undefined;
    for (const k of buckets.keys()) {
      if (k.includes(':')) {
        victim = k;
        break;
      }
      if (victim === undefined) victim = k;
    }
    if (victim === undefined) break;
    buckets.delete(victim);
  }
}

/**
 * Shared declarative per-page (and per-`scopeParam`) filter persistence and route-transition
 * controller backed by `state.local('persisted', WORKBENCH_VIEW_FILTERS_KEY, null)`.
 */
export function createWorkbenchViewFilterStore(
  opts: WorkbenchViewFilterStoreOptions,
): WorkbenchViewFilterStore {
  const persisted = opts.state.local<JsonValue>('persisted', WORKBENCH_VIEW_FILTERS_KEY, null);
  const staticReg = opts.pages ? asPageRegistry(opts.pages) : undefined;
  const readRegistry = (): WorkbenchPageRegistry => {
    if (opts.getPages) return asPageRegistry(opts.getPages());
    return staticReg ?? SETTINGS_ONLY_REGISTRY;
  };
  const instancePart = encodeURIComponent((opts.instanceId ?? '').trim() || 'default')
    .slice(0, MAX_VIEW_FILTER_SCOPE_PART_LEN);
  const computeScopeKey = (): string => {
    const principal = (opts.getPrincipal?.() ?? '').trim().toLowerCase() || 'anon';
    return `${instancePart}:${encodeURIComponent(principal).slice(0, MAX_VIEW_FILTER_SCOPE_PART_LEN)}`;
  };

  const anonScopeKey = `${instancePart}:anon`;
  let hydrated = false;
  let purgedBeforeHydrate = false;
  let clearedScopeBeforeHydrate = false;
  let activeScopeKey = computeScopeKey();
  let activeStoreUid = '';
  let autoRestoredBucket: string | null = null;
  let lastPersisted: JsonValue = null;
  let scopes = new Map<string, ViewFilterScopeRecord>();
  const pendingTouched = new Map<string, WorkbenchViewFilterPatch>();
  const touched = new Set<string>();
  const persistentScopeValues = new Map<string, string>();

  const syncExternal = (): void => {
    if (!hydrated) return;
    const cur = persisted.peek();
    if (cur === lastPersisted) return;
    lastPersisted = cur;
    scopes = parsePersistedViewFilters(cur, readRegistry());
  };

  const flush = (): void => {
    if (!hydrated) return;
    const next = serializePersistedViewFilters(scopes);
    if (next === null && persisted.peek() === null) {
      lastPersisted = null;
      return;
    }
    persisted.value = next;
    lastPersisted = persisted.peek();
  };

  const putBucket = (scopeKey: string, bk: string, patch: WorkbenchViewFilterPatch): boolean => {
    if (parseRawFilterBucketKey(bk) === null) return false;
    const existing = scopes.get(scopeKey);
    const prevPatch = existing?.buckets.get(bk);
    const nonEmpty = hasFilterEntries(patch);
    if (!nonEmpty) {
      if (!existing || prevPatch === undefined) return false;
      existing.buckets.delete(bk);
      if (existing.buckets.size === 0) scopes.delete(scopeKey);
      return true;
    }
    const unchanged = sameFilterPatch(prevPatch, patch) && (!activeStoreUid || existing?.storeUid === activeStoreUid);
    if (unchanged) return false;
    let rec = existing;
    if (!rec) {
      rec = { storeUid: activeStoreUid, buckets: new Map() };
    } else if (activeStoreUid && !rec.storeUid) {
      rec.storeUid = activeStoreUid;
    }
    rec.buckets.delete(bk);
    rec.buckets.set(bk, patch);
    evictOldestBucket(rec.buckets);
    scopes.delete(scopeKey);
    scopes.set(scopeKey, rec);
    while (scopes.size > MAX_VIEW_FILTER_SCOPES) {
      const oldest = scopes.keys().next().value;
      if (oldest === undefined) break;
      scopes.delete(oldest);
    }
    return true;
  };

  const get = (view: WorkbenchViewId, scopeValue = ''): WorkbenchViewFilterPatch => {
    const reg = readRegistry();
    const page = reg.byId.get(view);
    if (!page) return EMPTY_VIEW_FILTER_PATCH;
    const bk = viewFilterBucketKey(page, page.id, scopeValue);
    const raw = !hydrated
      ? (pendingTouched.get(bk) ?? EMPTY_VIEW_FILTER_PATCH)
      : (syncExternal(), scopes.get(activeScopeKey)?.buckets.get(bk) ?? EMPTY_VIEW_FILTER_PATCH);
    return hasFilterEntries(raw) ? extractPageFilterPatch(page, raw) : EMPTY_VIEW_FILTER_PATCH;
  };

  const record = (p: WorkbenchParams): void => {
    const reg = readRegistry();
    const page = reg.byId.get(p.view);
    if (!page) return;
    if (page.scopeParam) {
      persistentScopeValues.set(page.id, pageScopeFromParams(page, p));
    }
    const bk = viewFilterBucketKey(page, page.id, pageScopeFromParams(page, p));
    touched.add(bk);
    if (autoRestoredBucket === bk) autoRestoredBucket = null;
    const patch = extractPageFilterPatch(page, p as Readonly<Record<string, unknown>>);
    if (!hydrated) {
      pendingTouched.set(bk, patch);
      return;
    }
    syncExternal();
    if (putBucket(activeScopeKey, bk, patch)) flush();
  };

  const restoreInto = (current: WorkbenchParams, replaceAutoRestored: boolean): WorkbenchParams | null => {
    const reg = readRegistry();
    const page = reg.byId.get(current.view);
    if (!page) return null;
    const scopeVal = pageScopeFromParams(page, current);
    const bk = viewFilterBucketKey(page, page.id, scopeVal);
    if (touched.has(bk)) return null;
    const saved = get(page.id, scopeVal);
    const hasSaved = hasFilterEntries(saved);
    if (!replaceAutoRestored) {
      if (!hasSaved) return null;
      const curPatch = extractPageFilterPatch(page, current as Readonly<Record<string, unknown>>);
      if (hasFilterEntries(curPatch)) return null;
    }
    const next = applyFilterPatchToParams(current, page, saved);
    autoRestoredBucket = hasSaved ? bk : (autoRestoredBucket === bk ? null : autoRestoredBucket);
    return sameWorkbenchParams(current, next) ? null : next;
  };

  const dropStaleScopeForUid = (scopeKey: string, uid: string, keepTouched: boolean): boolean => {
    const rec = scopes.get(scopeKey);
    if (!rec || !rec.storeUid || rec.storeUid === uid) return false;
    if (!keepTouched) {
      scopes.delete(scopeKey);
      return true;
    }
    for (const bk of [...rec.buckets.keys()]) {
      if (!touched.has(bk)) rec.buckets.delete(bk);
    }
    if (rec.buckets.size === 0) scopes.delete(scopeKey);
    else rec.storeUid = uid;
    return true;
  };

  return {
    get,
    record,
    resolveInitial(initialParams, initialSearch) {
      const page = readRegistry().byId.get(initialParams.view);
      if (page?.scopeParam) {
        persistentScopeValues.set(page.id, pageScopeFromParams(page, initialParams));
      }
      if (hasExplicitSearchFilter(page, initialSearch)) {
        record(initialParams);
      }
    },
    resolveTransition(prev, patch, trOpts) {
      const reg = readRegistry();
      const prevPage = reg.byId.get(prev.view);
      if (prevPage?.scopeParam) {
        persistentScopeValues.set(prevPage.id, pageScopeFromParams(prevPage, prev));
      }
      const allowUnowned = opts.getAllowUnownedView?.();
      let nextView: WorkbenchViewId = prev.view;
      let aliasParams: Readonly<Record<string, string>> = {};
      if (patch.view !== undefined) {
        const rawTarget = patch.view.trim().toLowerCase();
        if (reg.byId.has(rawTarget)) {
          nextView = rawTarget;
        } else if (reg.aliasById.has(rawTarget)) {
          const hit = reg.aliasById.get(rawTarget)!;
          nextView = hit.page.id;
          aliasParams = hit.alias.params;
        } else if (allowUnowned && rawTarget === allowUnowned) {
          nextView = rawTarget;
        } else if (trOpts?.resetDetail) {
          const def = resolveDefaultPage(reg, opts.getDefaultView?.() ?? '');
          nextView = def.pageId || SETTINGS_PAGE_ID;
          aliasParams = def.aliasParams;
        }
      }

      const nextPage = reg.byId.get(nextView);
      const viewChanged = nextView !== prev.view;
      const resetDetail = trOpts?.resetDetail === true;

      if (!nextPage) {
        // Headless ad-hoc stage (`loadPlugins: false` without `initialPages`): domain-free param passthrough.
        const values: Record<string, string | undefined> = viewChanged ? {} : { ...prev };
        const extraKeys: string[] = [];
        for (const k of Object.keys(values)) {
          if (k !== 'view' && isValidPageParamKey(k)) extraKeys.push(k);
        }
        for (const [k, v] of Object.entries(patch)) {
          if (k === 'view' || v === undefined || !isValidPageParamKey(k)) continue;
          values[k] = v;
          if (!extraKeys.includes(k)) extraKeys.push(k);
        }
        const next = buildNormalizedWorkbenchParams(nextView, undefined, values, reg, extraKeys);
        return { next, explicitFilter: false, restored: false, bucketChanged: viewChanged };
      }

      const prevScope = pageScopeFromParams(prevPage, prev);
      const scopeKey = nextPage.scopeParam;
      const nextScope = scopeKey
        ? (patch[scopeKey] !== undefined
            ? normalizePageScopeValue(nextPage, patch[scopeKey])
            : (viewChanged
                ? (persistentScopeValues.get(nextPage.id) ?? normalizePageScopeValue(nextPage, prev[scopeKey]))
                : normalizePageScopeValue(nextPage, prev[scopeKey])))
        : '';
      if (scopeKey) persistentScopeValues.set(nextPage.id, nextScope);

      const prevBk = viewFilterBucketKey(prevPage, prev.view, prevScope);
      const nextBk = viewFilterBucketKey(nextPage, nextPage.id, nextScope);
      const bucketChanged = prevBk !== nextBk;
      const mergedPatch: Partial<WorkbenchParams> = Object.keys(aliasParams).length > 0
        ? { ...aliasParams, ...Object.fromEntries(Object.entries(patch).filter(([, v]) => v !== undefined)) }
        : patch;
      const explicitFilter = hasExplicitPatchFilter(nextPage, mergedPatch);
      const filterSet = new Set<string>(nextPage.filterParams);

      const values: Record<string, string | undefined> = {};
      if (!viewChanged && !resetDetail) {
        for (const key of nextPage.params) {
          if (bucketChanged && filterSet.has(key)) {
            values[key] = pageParamDefault(nextPage, key);
          } else {
            values[key] = prev[key];
          }
        }
      } else if (!viewChanged && resetDetail) {
        for (const key of nextPage.params) {
          if (!bucketChanged && filterSet.has(key)) {
            values[key] = prev[key];
          } else {
            values[key] = pageParamDefault(nextPage, key);
          }
        }
      } else {
        for (const key of nextPage.params) {
          values[key] = pageParamDefault(nextPage, key);
        }
      }
      if (scopeKey) values[scopeKey] = nextScope;

      let restored = false;
      if (bucketChanged && !explicitFilter) {
        const saved = get(nextPage.id, nextScope);
        if (hasFilterEntries(saved)) {
          for (const key of nextPage.filterParams) {
            const val = saved[key];
            if (val !== undefined) values[key] = val;
          }
          restored = true;
        }
      }

      for (const key of nextPage.params) {
        if (key === scopeKey) continue;
        const pv = mergedPatch[key];
        if (pv !== undefined) {
          values[key] = normalizePageParamValue(nextPage, key, pv);
        }
      }

      // Preserve (and accept explicit updates to) sibling page sub-scope values across cross-page visits.
      const extraScopeKeys: string[] = [];
      for (const p of reg.pages) {
        if (p.id === nextPage.id || !p.scopeParam || nextPage.params.includes(p.scopeParam)) continue;
        if (patch[p.scopeParam] !== undefined) {
          const updated = normalizePageScopeValue(p, patch[p.scopeParam]);
          persistentScopeValues.set(p.id, updated);
          if (updated) {
            values[p.scopeParam] = updated;
            extraScopeKeys.push(p.scopeParam);
          }
          continue;
        }
        const remembered = persistentScopeValues.get(p.id) ?? (prevPage?.id === p.id ? prevScope : (prev[p.scopeParam] ?? ''));
        if (remembered) {
          values[p.scopeParam] = remembered;
          extraScopeKeys.push(p.scopeParam);
        }
      }

      // Preserve the active composer's open `detailParam` (e.g. `thread`) across in-session
      // cross-page transitions while `serializeWorkbenchParams` omits unowned params from
      // non-owner URLs and `resolveComposerRouteScope` keeps omnibox targeting scoped to
      // `composerTarget.pageId`. Navigating back clears it above unless explicitly patched.
      const composerTarget = opts.getComposerTarget?.();
      if (
        composerTarget
        && composerTarget.pageId !== nextPage.id
        && !nextPage.params.includes(composerTarget.detailParam)
      ) {
        const compPage = reg.byId.get(composerTarget.pageId);
        const dk = composerTarget.detailParam;
        if (compPage && compPage.params.includes(dk)) {
          const rawVal = patch[dk] !== undefined ? patch[dk] : prev[dk];
          const normVal = normalizePageParamValue(compPage, dk, rawVal);
          if (normVal !== pageParamDefault(compPage, dk)) {
            values[dk] = normVal;
            if (!extraScopeKeys.includes(dk)) extraScopeKeys.push(dk);
          }
        }
      }

      const nextStore = patch['store'] !== undefined ? normalizeSpaceId(patch['store']) : normalizeSpaceId(prev['store']);
      if (nextStore) {
        values['store'] = nextStore;
        if (!extraScopeKeys.includes('store')) extraScopeKeys.push('store');
      }
      const next = buildNormalizedWorkbenchParams(nextPage.id, nextPage, values, reg, extraScopeKeys);
      return { next, explicitFilter, restored, bucketChanged };
    },
    commit(next, tr) {
      const page = readRegistry().byId.get(next.view);
      if (!page) return;
      if (page.scopeParam) persistentScopeValues.set(page.id, pageScopeFromParams(page, next));
      const bk = viewFilterBucketKey(page, page.id, pageScopeFromParams(page, next));
      if (tr.explicitFilter) {
        record(next);
      } else if (tr.bucketChanged) {
        autoRestoredBucket = tr.restored && !touched.has(bk) ? bk : null;
      }
    },
    hydrate(current) {
      if (hydrated) return null;
      hydrated = true;
      activeScopeKey = computeScopeKey();
      let dirty = false;
      lastPersisted = persisted.peek();
      if (!purgedBeforeHydrate) {
        scopes = parsePersistedViewFilters(lastPersisted, readRegistry());
        if (clearedScopeBeforeHydrate && scopes.delete(activeScopeKey)) {
          dirty = true;
        }
        if (activeStoreUid) {
          if (dropStaleScopeForUid(activeScopeKey, activeStoreUid, false)) {
            dirty = true;
          } else {
            const rec = scopes.get(activeScopeKey);
            if (rec && !rec.storeUid) {
              rec.storeUid = activeStoreUid;
              dirty = true;
            }
          }
        }
      }
      purgedBeforeHydrate = false;
      clearedScopeBeforeHydrate = false;
      for (const [bk, patch] of pendingTouched) {
        if (putBucket(activeScopeKey, bk, patch)) dirty = true;
      }
      pendingTouched.clear();
      if (dirty) flush();
      return restoreInto(current, false);
    },
    reconcilePages(current) {
      const reg = readRegistry();
      const allowUnowned = opts.getAllowUnownedView?.();
      if (!reg.byId.has(current.view) && (!allowUnowned || current.view !== allowUnowned)) {
        if (hydrated) syncExternal();
        const def = resolveDefaultPage(reg, opts.getDefaultView?.() ?? '');
        const fallbackId = def.pageId || SETTINGS_PAGE_ID;
        const fallbackPage = reg.byId.get(fallbackId);
        const values: Record<string, string | undefined> = { ...def.aliasParams };
        if (fallbackPage) {
          for (const key of fallbackPage.params) {
            if (!(key in values)) values[key] = pageParamDefault(fallbackPage, key);
          }
          if (fallbackPage.scopeParam) {
            const remembered = persistentScopeValues.get(fallbackPage.id);
            if (remembered && !(fallbackPage.scopeParam in def.aliasParams)) {
              values[fallbackPage.scopeParam] = remembered;
            }
          }
        }
        const base = buildNormalizedWorkbenchParams(fallbackId, fallbackPage, values, reg);
        const restored = hydrated ? restoreInto(base, false) : null;
        return restored ?? base;
      }
      if (!hydrated) return null;
      syncExternal();
      return restoreInto(current, false);
    },
    syncPrincipal(current) {
      const nextScope = computeScopeKey();
      if (!hydrated) {
        activeScopeKey = nextScope;
        return null;
      }
      if (nextScope === activeScopeKey) return null;
      syncExternal();
      const prevWasAnon = activeScopeKey === anonScopeKey;
      const page = readRegistry().byId.get(current.view);
      const bk = page ? viewFilterBucketKey(page, page.id, pageScopeFromParams(page, current)) : current.view;
      const wasTouched = touched.has(bk);
      const wasAutoRestored = autoRestoredBucket === bk;
      let dirty = false;
      if (prevWasAnon) {
        for (const tbk of touched) {
          if (putBucket(anonScopeKey, tbk, EMPTY_VIEW_FILTER_PATCH)) dirty = true;
        }
      }
      activeScopeKey = nextScope;
      touched.clear();
      autoRestoredBucket = null;
      if (activeStoreUid && dropStaleScopeForUid(activeScopeKey, activeStoreUid, false)) {
        dirty = true;
      }
      if (wasTouched) {
        if (prevWasAnon && page) {
          touched.add(bk);
          const patch = extractPageFilterPatch(page, current as Readonly<Record<string, unknown>>);
          if (putBucket(activeScopeKey, bk, patch)) dirty = true;
        }
        if (dirty) flush();
        return null;
      }
      if (dirty) flush();
      return restoreInto(current, wasAutoRestored);
    },
    bindStoreUid(rawUid, current) {
      const uid = rawUid.trim();
      if (!uid || uid.length > MAX_VIEW_FILTER_STORE_UID_LEN) return null;
      const prevUid = activeStoreUid;
      activeStoreUid = uid;
      if (!hydrated) return null;
      syncExternal();
      const reg = readRegistry();
      const page = reg.byId.get(current.view);
      const midSessionRotation = Boolean(prevUid && prevUid !== uid);
      if (midSessionRotation) {
        const hadScope = scopes.delete(activeScopeKey);
        touched.clear();
        autoRestoredBucket = null;
        if (hadScope) flush();
        const stripped = applyFilterPatchToParams(current, page, EMPTY_VIEW_FILTER_PATCH);
        return sameWorkbenchParams(current, stripped) ? null : stripped;
      }
      if (dropStaleScopeForUid(activeScopeKey, uid, true)) {
        flush();
        const bk = page ? viewFilterBucketKey(page, page.id, pageScopeFromParams(page, current)) : current.view;
        if (autoRestoredBucket === bk && !touched.has(bk)) {
          autoRestoredBucket = null;
          const stripped = applyFilterPatchToParams(current, page, EMPTY_VIEW_FILTER_PATCH);
          return sameWorkbenchParams(current, stripped) ? null : stripped;
        }
        return null;
      }
      const rec = scopes.get(activeScopeKey);
      if (rec && !rec.storeUid) {
        rec.storeUid = uid;
        flush();
      }
      return null;
    },
    clearScope(current) {
      pendingTouched.clear();
      touched.clear();
      persistentScopeValues.clear();
      autoRestoredBucket = null;
      if (!hydrated) clearedScopeBeforeHydrate = true;
      else {
        syncExternal();
        if (scopes.delete(activeScopeKey)) flush();
      }
      if (!current) return null;
      const stripped = applyFilterPatchToParams(current, readRegistry().byId.get(current.view), EMPTY_VIEW_FILTER_PATCH);
      return sameWorkbenchParams(current, stripped) ? null : stripped;
    },
    clearAll(clearOpts) {
      scopes.clear();
      pendingTouched.clear();
      touched.clear();
      persistentScopeValues.clear();
      autoRestoredBucket = null;
      if (!hydrated) purgedBeforeHydrate = true;
      if (clearOpts?.persist !== false && (!hydrated || persisted.peek() !== null)) {
        persisted.value = null;
      }
      lastPersisted = persisted.peek();
    },
    projectWidgetParams(p, widgetKind, viewerUserName) {
      const reg = readRegistry();
      const ownerPage = widgetKind ? reg.byWidgetKind.get(widgetKind) : undefined;
      const out: Record<string, string> = { view: p.view };
      if (ownerPage) {
        if (ownerPage.id === p.view) {
          for (const key of ownerPage.params) {
            const val = p[key] ?? '';
            if (val) out[key] = val;
            else if (key === ownerPage.scopeParam || key === ownerPage.detailParam) out[key] = '';
          }
        } else {
          if (ownerPage.scopeParam) {
            out[ownerPage.scopeParam] = persistentScopeValues.get(ownerPage.id) ?? (p[ownerPage.scopeParam] ?? '');
          }
          if (ownerPage.detailParam) {
            out[ownerPage.detailParam] = '';
          }
          if (ownerPage.keepInactiveFilters && widgetKind === ownerPage.widget) {
            const scopeVal = ownerPage.scopeParam ? (out[ownerPage.scopeParam] ?? '') : '';
            const saved = get(ownerPage.id, scopeVal);
            for (const key of ownerPage.filterParams) {
              const val = saved[key] ?? pageParamDefault(ownerPage, key);
              if (val) out[key] = val;
            }
          }
        }
      } else {
        const activePage = reg.byId.get(p.view);
        if (activePage) {
          for (const key of activePage.params) {
            const val = p[key] ?? '';
            if (val) out[key] = val;
          }
        } else {
          for (const [key, val] of Object.entries(p)) {
            if (key !== 'view' && val) out[key] = val;
          }
        }
      }
      const st = normalizeSpaceId(p['store']);
      if (st) out['store'] = st;
      if (viewerUserName) out['selfId'] = viewerUserName;
      return out;
    },
  };
}

const STYLESHEET_LOAD_TIMEOUT_MS = 8_000;
const STYLESHEET_BOOT_WAIT_MS = 2_500;
const STYLESHEET_BOOT_HOLD_MS = 1_500;
const STYLESHEET_RETRY_DELAYS_MS: readonly number[] = Object.freeze([250, 750, 2_000, 5_000, 10_000]);
const UI_ASSET_PATH_RE = /^(.*\/assets\/)([0-9a-f]{16})(\/.*)$/;
const UI_STYLESHEET_PATH_RE = /^.*\/assets\/[0-9a-f]{16}\/ui\/.+\.css$/;
const PLUGIN_ASSET_PATH_RE = /^(.*\/plugin-assets\/)([A-Za-z0-9._-]+)\/([0-9a-f]{16})(\/.*)$/;
const TRANSIENT_CSS_ATTRS: ReadonlySet<string> = new Set([
  'data-imp-css-swapping',
  'data-imp-css-pending',
  'data-imp-css-state',
]);

interface PendingStylesheetSwap {
  readonly targetKey: string;
  readonly promise: Promise<boolean>;
  readonly cancel: () => void;
}

interface PluginStyleSpec {
  readonly href: string;
  readonly path: string;
  readonly relKey: string;
  readonly bundle: boolean;
}

const pendingStylesheetSwaps = new WeakMap<HTMLLinkElement, PendingStylesheetSwap>();
const pendingLinkLoads = new WeakMap<HTMLLinkElement, Promise<boolean>>();

export interface SwapStylesheetsOptions {
  /** Fresh server `asset_manifest_hash` used to rewrite `/assets/<sha16>/...` stylesheet URLs. */
  readonly assetManifestHash?: string;
  /** Fresh enabled plugin entries used to rewrite `/plugin-assets/<name>/<sha16>/...` URLs. */
  readonly plugins?: readonly WorkbenchPluginEntry[];
  /** Optional validator for plugin stylesheet URLs (defaults to same-origin check). */
  readonly isPluginAssetUrl?: (url: string) => boolean;
  /** Max wait before discarding a pending replacement stylesheet and keeping the active one. */
  readonly timeoutMs?: number;
  /** Cancels pending replacement links while preserving active stylesheets intact. */
  readonly signal?: AbortSignal;
  /** Invoked once all initiated swaps finish (or are cancelled). */
  readonly onSettled?: (result: { readonly swapped: number; readonly applied: number; readonly failed: number }) => void;
}

export interface StylesheetRecoveryOptions {
  readonly doc: Document;
  readonly isPluginAssetUrl: (url: string) => boolean;
  readonly fetchManifest?: () => Promise<WorkbenchPluginManifest>;
  readonly onServerBuild?: (uiVersion: string, manifest: WorkbenchPluginManifest) => HotReloadOutcome | void;
  readonly isOffline?: () => boolean;
  /** When false (e.g. native cold-offline static shell), refuses cross-version manifest CSS. */
  readonly allowCrossVersionManifest?: boolean;
  readonly expectedUiVersion?: string;
  readonly expectedManifestHash?: string;
  readonly onError?: (message: string) => void;
  readonly onCriticalReady?: () => void;
  readonly signal?: AbortSignal;
  readonly bootWaitMs?: number;
  readonly loadTimeoutMs?: number;
  readonly retryDelaysMs?: readonly number[];
}

export interface StylesheetRecoveryController {
  setManifest(manifest: WorkbenchPluginManifest): void;
  ensurePluginStyles(entry: WorkbenchPluginEntry): Promise<boolean>;
  hasUnloadedCriticalStyles(): boolean;
  hasUnloadedStyles(): boolean;
  recover(opts?: { readonly resetBackoff?: boolean; readonly refreshManifest?: boolean }): Promise<boolean>;
  swapForCssBuild(cssBuildId: string): Promise<boolean>;
  handleLinkError(target: EventTarget | null): void;
  dispose(): void;
}

function isStylesheetLinkEl(value: unknown): value is HTMLLinkElement {
  if (typeof value !== 'object' || value === null) return false;
  const candidate = value as { readonly tagName?: unknown; readonly rel?: unknown; readonly dataset?: unknown };
  if (typeof candidate.tagName === 'string' && candidate.tagName.toUpperCase() !== 'LINK') return false;
  return typeof candidate.rel === 'string'
    && candidate.rel.toLowerCase() === 'stylesheet'
    && typeof candidate.dataset === 'object'
    && candidate.dataset !== null;
}

type StylesheetState = 'missing' | 'unreadable' | 'empty' | 'ok';

function requiresNonEmptySheet(link: HTMLLinkElement, origin: string): boolean {
  if (link.dataset['impUiBundle'] === '1' || link.dataset['impPluginBundle'] === '1') return true;
  const rawHref = typeof link.getAttribute === 'function' ? (link.getAttribute('href')?.trim() ?? '') : '';
  return Boolean(rawHref && UI_STYLESHEET_PATH_RE.test(stylesheetPathname(rawHref, origin)));
}

/**
 * Classifies a `<link rel="stylesheet">`'s attached `CSSStyleSheet`.
 * Chromium attaches a non-null `CSSStyleSheet` even to failed same-origin stylesheet fetches:
 * network resets throw `SecurityError` on `cssRules`, while 404s, empty bodies, and truncated
 * (plain or gzip) responses expose `cssRules.length === 0`. Valid same-origin sheets (including
 * those served with `Content-Security-Policy: default-src 'none'; sandbox`) expose readable rules.
 */
function inspectStylesheet(link: HTMLLinkElement, origin = '', allowEmptyNonBundle = false): StylesheetState {
  if (link.disabled || !link.sheet) return 'missing';
  const effOrigin = origin || link.ownerDocument?.defaultView?.location?.origin || '';
  const rawHref = typeof link.getAttribute === 'function' ? (link.getAttribute('href')?.trim() ?? '') : '';
  if (effOrigin && rawHref && !parseSameOriginUrl(rawHref, effOrigin)) return 'ok';
  let rules: CSSRuleList | undefined;
  try {
    rules = link.sheet.cssRules;
  } catch {
    return 'unreadable';
  }
  if (rules && rules.length === 0) {
    if (requiresNonEmptySheet(link, effOrigin)) return 'empty';
    if (allowEmptyNonBundle || link.dataset['impCssState'] === 'loaded') return 'ok';
    return 'empty';
  }
  return 'ok';
}

/**
 * Returns true when a `<link rel="stylesheet">` has a usable parsed `CSSStyleSheet`.
 * Same-origin sheets whose `cssRules` throw (e.g. Chromium `SecurityError` after a reset) or are
 * empty (404/truncated/empty response) are treated as unloaded rather than stranding the UI.
 */
export function isStylesheetLinkLoaded(link: HTMLLinkElement): boolean {
  if (link.disabled || link.dataset['impCssState'] === 'error') return false;
  return inspectStylesheet(link) === 'ok';
}

function parseSameOriginUrl(rawHref: string, origin: string): URL | null {
  const trimmed = rawHref.trim();
  if (!trimmed) return null;
  try {
    const u = new URL(trimmed, origin || 'http://localhost');
    if (origin && u.origin !== origin) return null;
    return u;
  } catch {
    return null;
  }
}

function formatSameOriginHref(rawHref: string, u: URL): string {
  return rawHref.startsWith('http://') || rawHref.startsWith('https://')
    ? u.href
    : `${u.pathname}${u.search}${u.hash}`;
}

function stylesheetPathname(rawHref: string, origin: string): string {
  const parsed = parseSameOriginUrl(rawHref, origin);
  return parsed ? parsed.pathname : (rawHref.trim().split(/[?#]/, 1)[0] ?? '');
}

function withQueryParam(rawHref: string, origin: string, key: string, value: string): string | null {
  const u = parseSameOriginUrl(rawHref, origin);
  if (!u) return null;
  u.searchParams.set(key, value);
  return formatSameOriginHref(rawHref.trim(), u);
}

function listActiveStylesheetLinks(doc: Document): HTMLLinkElement[] {
  if (!doc.head || typeof doc.head.querySelectorAll !== 'function') return [];
  return Array.from(doc.head.querySelectorAll<HTMLLinkElement>('link[rel="stylesheet"]')).filter(
    (el) => isStylesheetLinkEl(el)
      && !el.disabled
      && !el.dataset['impLazy']
      && el.dataset['impCssPending'] !== '1',
  );
}

function isManagedUiStylesheet(link: HTMLLinkElement, origin: string): boolean {
  if (link.dataset['impPluginCss'] || link.dataset['impLazy'] || link.dataset['impCssPending'] === '1' || link.disabled) {
    return false;
  }
  const rawHref = link.getAttribute('href')?.trim() ?? '';
  const u = parseSameOriginUrl(rawHref, origin);
  if (!u) return false;
  return link.dataset['impUiBundle'] === '1' || UI_STYLESHEET_PATH_RE.test(u.pathname);
}

function isManagedPluginStylesheet(link: HTMLLinkElement, origin: string): boolean {
  if (!link.dataset['impPluginCss'] || link.dataset['impLazy'] || link.dataset['impCssPending'] === '1' || link.disabled) {
    return false;
  }
  const rawHref = link.getAttribute('href')?.trim() ?? '';
  return parseSameOriginUrl(rawHref, origin) !== null;
}

function pluginStyleRelKey(pathname: string): string {
  const m = PLUGIN_ASSET_PATH_RE.exec(pathname);
  return m?.[4] ?? pathname;
}

function resolvePluginStyleSpecs(
  entry: WorkbenchPluginEntry,
  origin: string,
  isAllowed: (url: string) => boolean,
): PluginStyleSpec[] {
  if (!isFirstPartyPluginEntry(entry)) return [];
  const bundleUrl = entry.styleBundleUrl && isAllowed(entry.styleBundleUrl) ? entry.styleBundleUrl : '';
  const urls = bundleUrl
    ? [bundleUrl]
    : (entry.styleUrls ?? []).filter((u) => isAllowed(u));
  const out: PluginStyleSpec[] = [];
  for (const href of urls) {
    const u = parseSameOriginUrl(href, origin);
    if (!u) continue;
    out.push({
      href,
      path: u.pathname,
      relKey: pluginStyleRelKey(u.pathname),
      bundle: Boolean(bundleUrl && href === bundleUrl),
    });
  }
  return out;
}

function copyImpLinkAttrs(from: HTMLLinkElement, to: HTMLLinkElement): void {
  if (!from.attributes) return;
  for (const attr of Array.from(from.attributes)) {
    if (attr.name.startsWith('data-imp-') && !TRANSIENT_CSS_ATTRS.has(attr.name)) {
      to.setAttribute(attr.name, attr.value);
    }
  }
}

function createPluginStyleLink(
  doc: Document,
  pluginName: string,
  href: string,
  isBundle: boolean,
): HTMLLinkElement {
  const link = doc.createElement('link');
  link.rel = 'stylesheet';
  link.setAttribute('href', href);
  link.dataset['impPluginCss'] = pluginName;
  if (isBundle) link.dataset['impPluginBundle'] = '1';
  link.dataset['impCssState'] = 'loading';
  return link;
}

function insertLinkAfter(doc: Document, anchor: HTMLLinkElement, link: HTMLLinkElement): void {
  if (typeof anchor.after === 'function') anchor.after(link);
  else doc.head.append(link);
}

function insertPluginStyleLink(doc: Document, pluginName: string, link: HTMLLinkElement): void {
  if (pluginName === 'workbench') {
    const firstOther = listActiveStylesheetLinks(doc).find(
      (el) => Boolean(el.dataset['impPluginCss']) && el.dataset['impPluginCss'] !== 'workbench',
    );
    if (firstOther && typeof firstOther.before === 'function') {
      firstOther.before(link);
      return;
    }
  }
  doc.head.append(link);
}

function hasFailedResourceTiming(doc: Document, link: HTMLLinkElement, origin: string): boolean {
  const perf = doc.defaultView?.performance;
  if (!perf || typeof perf.getEntriesByName !== 'function') return false;
  const rawHref = link.getAttribute('href')?.trim() ?? '';
  const u = parseSameOriginUrl(rawHref, origin);
  if (!u) return false;
  try {
    const entries = perf.getEntriesByName(u.href, 'resource');
    const last = entries[entries.length - 1] as (PerformanceResourceTiming & { readonly responseStatus?: number }) | undefined;
    return Boolean(
      last && typeof last.responseStatus === 'number'
      && (last.responseStatus >= 400 || last.responseStatus === 0),
    );
  } catch {
    return false;
  }
}

function isLinkDefinitelyFailed(doc: Document, link: HTMLLinkElement, origin: string): boolean {
  if (isStylesheetLinkLoaded(link)) return false;
  if (link.dataset['impCssState'] === 'error') return true;
  if (inspectStylesheet(link, origin) !== 'missing') return true;
  if (link.dataset['impCssState'] === 'loading') return false;
  if (doc.readyState === 'complete') return true;
  return hasFailedResourceTiming(doc, link, origin);
}

function observeStylesheetLink(
  doc: Document,
  link: HTMLLinkElement,
  timeoutMs: number,
  signal?: AbortSignal,
  onLoaded?: () => void,
): Promise<boolean> {
  if (isStylesheetLinkLoaded(link)) return Promise.resolve(true);
  const existing = pendingLinkLoads.get(link);
  if (existing) return existing;
  const origin = doc.defaultView?.location?.origin || '';
  if (isLinkDefinitelyFailed(doc, link, origin) || signal?.aborted) {
    if (!signal?.aborted) link.dataset['impCssState'] = 'error';
    return Promise.resolve(false);
  }
  const win = doc.defaultView;
  if (!win) return Promise.resolve(false);
  const watchWindowLoad = link.dataset['impCssState'] !== 'loading'
    && doc.readyState !== 'complete'
    && typeof win.addEventListener === 'function';
  const promise = new Promise<boolean>((resolve) => {
    let settled = false;
    const finish = (ok: boolean, aborted = false): void => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      link.removeEventListener('load', onLoad);
      link.removeEventListener('error', onError);
      if (watchWindowLoad && typeof win.removeEventListener === 'function') {
        win.removeEventListener('load', onWinLoad);
      }
      signal?.removeEventListener('abort', onAbort);
      if (pendingLinkLoads.get(link) === promise) pendingLinkLoads.delete(link);
      if (!aborted) {
        link.dataset['impCssState'] = ok ? 'loaded' : 'error';
        if (ok) onLoaded?.();
      }
      resolve(ok);
    };
    const onLoad = (): void => finish(inspectStylesheet(link, origin, true) === 'ok');
    const onError = (): void => finish(false);
    const onWinLoad = (): void => finish(isStylesheetLinkLoaded(link));
    const onAbort = (): void => finish(false, true);
    const timer = setTimeout(() => finish(isStylesheetLinkLoaded(link)), Math.max(1, timeoutMs));
    link.addEventListener('load', onLoad, { once: true });
    link.addEventListener('error', onError, { once: true });
    if (watchWindowLoad) win.addEventListener('load', onWinLoad, { once: true });
    signal?.addEventListener('abort', onAbort, { once: true });
  });
  pendingLinkLoads.set(link, promise);
  return promise;
}

/**
 * Atomic make-before-break replacement for one or more `<link rel="stylesheet">` nodes.
 * `oldLinks` remain mounted until every link in `newLinks` fires `load` with a valid sheet;
 * on any `error`, timeout, abort, or superseding swap, `newLinks` are removed and `oldLinks` stay.
 */
function swapStylesheetGroup(opts: {
  readonly doc: Document;
  readonly oldLinks: readonly HTMLLinkElement[];
  readonly newLinks: readonly HTMLLinkElement[];
  readonly targetKey: string;
  readonly timeoutMs: number;
  readonly signal?: AbortSignal;
  readonly onDone?: (outcome: 'applied' | 'failed' | 'cancelled') => void;
}): Promise<boolean> {
  const { doc, oldLinks, newLinks, targetKey, timeoutMs, signal, onDone } = opts;
  if (newLinks.length === 0 || oldLinks.length === 0 || signal?.aborted) {
    onDone?.('cancelled');
    return Promise.resolve(false);
  }
  const prior = new Set<PendingStylesheetSwap>();
  for (const oldLink of oldLinks) {
    const p = pendingStylesheetSwaps.get(oldLink);
    if (p) prior.add(p);
  }
  for (const p of prior) p.cancel();

  for (const oldLink of oldLinks) oldLink.dataset['impCssSwapping'] = '1';
  let cancelFn: () => void = () => {};
  let entryRef: PendingStylesheetSwap | null = null;
  const promise = new Promise<boolean>((resolve) => {
    let settled = false;
    const loaded = new Set<HTMLLinkElement>();
    const handlers: Array<{ readonly link: HTMLLinkElement; readonly onLoad: () => void; readonly onError: () => void }> = [];
    const finish = (outcome: 'applied' | 'failed' | 'cancelled'): void => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      for (const h of handlers) {
        h.link.removeEventListener('load', h.onLoad);
        h.link.removeEventListener('error', h.onError);
      }
      signal?.removeEventListener('abort', onAbort);
      for (const oldLink of oldLinks) {
        if (entryRef && pendingStylesheetSwaps.get(oldLink) === entryRef) {
          pendingStylesheetSwaps.delete(oldLink);
        }
      }
      if (outcome === 'applied') {
        for (const nl of newLinks) {
          delete nl.dataset['impCssPending'];
          nl.dataset['impCssState'] = 'loaded';
        }
        for (const oldLink of oldLinks) oldLink.remove();
      } else {
        for (const nl of newLinks) nl.remove();
        for (const oldLink of oldLinks) delete oldLink.dataset['impCssSwapping'];
      }
      onDone?.(outcome);
      resolve(outcome === 'applied');
    };
    const onAbort = (): void => finish('cancelled');
    cancelFn = () => finish('cancelled');
    const timer = setTimeout(() => {
      finish(newLinks.every((nl) => isStylesheetLinkLoaded(nl)) ? 'applied' : 'failed');
    }, Math.max(1, timeoutMs));
    const swapOrigin = doc.defaultView?.location?.origin || '';
    for (const nl of newLinks) {
      nl.dataset['impCssPending'] = '1';
      nl.dataset['impCssState'] = 'loading';
      const onLoad = (): void => {
        if (inspectStylesheet(nl, swapOrigin, true) !== 'ok') {
          finish('failed');
          return;
        }
        loaded.add(nl);
        if (loaded.size === newLinks.length) finish('applied');
      };
      const onError = (): void => finish('failed');
      handlers.push({ link: nl, onLoad, onError });
      nl.addEventListener('load', onLoad, { once: true });
      nl.addEventListener('error', onError, { once: true });
    }
    signal?.addEventListener('abort', onAbort, { once: true });
    let anchor = oldLinks[oldLinks.length - 1]!;
    for (const nl of newLinks) {
      insertLinkAfter(doc, anchor, nl);
      anchor = nl;
    }
  });
  entryRef = { targetKey, promise, cancel: cancelFn };
  for (const oldLink of oldLinks) {
    if (oldLink.dataset['impCssSwapping'] === '1') pendingStylesheetSwaps.set(oldLink, entryRef);
  }
  return promise;
}

function hasLoadedPluginStylesheet(doc: Document, pluginName: string): boolean {
  return listActiveStylesheetLinks(doc).some(
    (el) => el.dataset['impPluginCss'] === pluginName && isStylesheetLinkLoaded(el),
  );
}

/**
 * Atomically swaps same-origin `<link rel="stylesheet">` tags in `doc.head` in-place
 * (make-before-break). When `opts.assetManifestHash` / `opts.plugins` are provided, rewrites
 * rotated immutable `<sha16>` paths (including plugin bundle <-> unbundled transitions) and skips
 * already-loaded unchanged immutable sheets; otherwise appends `?v=<cssBuildId>`. Superseded links
 * are removed strictly after replacements load with a valid sheet — never on error or timeout.
 */
export function swapStylesheetsInPlace(
  doc: Document,
  cssBuildId: string,
  opts?: SwapStylesheetsOptions,
): number {
  const token = cssBuildId.trim();
  if (!token || !doc.head || opts?.signal?.aborted) {
    opts?.onSettled?.({ swapped: 0, applied: 0, failed: 0 });
    return 0;
  }
  const origin = doc.defaultView?.location?.origin || '';
  const timeoutMs = opts?.timeoutMs ?? STYLESHEET_LOAD_TIMEOUT_MS;
  const rawHash = opts?.assetManifestHash?.trim().toLowerCase() ?? '';
  const nextManifestHash = HEX16_RE.test(rawHash) ? rawHash : '';
  const isAllowedPluginUrl = opts?.isPluginAssetUrl ?? ((u: string) => parseSameOriginUrl(u, origin) !== null);
  const pluginMap = new Map<string, WorkbenchPluginEntry>();
  for (const entry of opts?.plugins ?? []) pluginMap.set(entry.name, entry);

  const links = listActiveStylesheetLinks(doc).filter(
    (el) => el.dataset['impCssSwapping'] !== '1' || pendingStylesheetSwaps.has(el),
  );
  const groups: Array<{ readonly oldLinks: HTMLLinkElement[]; readonly newLinks: HTMLLinkElement[]; readonly targetKey: string }> = [];
  const handledPlugins = new Set<string>();

  for (const oldLink of links) {
    const pluginName = oldLink.dataset['impPluginCss'];
    if (pluginName && pluginMap.has(pluginName)) {
      if (handledPlugins.has(pluginName)) continue;
      handledPlugins.add(pluginName);
      const oldGroup = links.filter((el) => el.dataset['impPluginCss'] === pluginName);
      const specs = resolvePluginStyleSpecs(pluginMap.get(pluginName)!, origin, isAllowedPluginUrl);
      if (specs.length === 0) continue;
      const oldPaths = oldGroup.map((el) => stylesheetPathname(el.getAttribute('href') ?? '', origin));
      const sameShape = oldGroup.length === specs.length && specs.every((s, i) => oldPaths[i] === s.path);
      const allImmutable = specs.every((s) => PLUGIN_ASSET_PATH_RE.test(s.path));
      if (sameShape && allImmutable && oldGroup.every((el) => isStylesheetLinkLoaded(el))) {
        for (const el of oldGroup) pendingStylesheetSwaps.get(el)?.cancel();
        continue;
      }
      const newLinks: HTMLLinkElement[] = [];
      const keyParts: string[] = [];
      for (const spec of specs) {
        const unchangedPath = oldPaths.includes(spec.path);
        const href = unchangedPath
          ? (withQueryParam(spec.href, origin, 'v', token) ?? spec.href)
          : spec.href;
        newLinks.push(createPluginStyleLink(doc, pluginName, href, spec.bundle));
        keyParts.push(href);
      }
      groups.push({ oldLinks: oldGroup, newLinks, targetKey: keyParts.join('\n') });
      continue;
    }

    const rawHref = oldLink.getAttribute('href')?.trim();
    if (!rawHref) continue;
    const u = parseSameOriginUrl(rawHref, origin);
    if (!u) continue;
    const uiMatch = nextManifestHash ? UI_ASSET_PATH_RE.exec(u.pathname) : null;
    if (uiMatch) {
      if (uiMatch[2] === nextManifestHash && isStylesheetLinkLoaded(oldLink)) {
        pendingStylesheetSwaps.get(oldLink)?.cancel();
        continue;
      }
      if (uiMatch[2] !== nextManifestHash) {
        u.pathname = `${uiMatch[1]}${nextManifestHash}${uiMatch[3]}`;
        u.searchParams.delete('v');
        u.searchParams.delete('_imp_css_r');
      } else {
        u.searchParams.set('v', token);
      }
    } else {
      u.searchParams.set('v', token);
    }
    const nextHref = formatSameOriginHref(rawHref, u);
    if (nextHref === rawHref && isStylesheetLinkLoaded(oldLink)) {
      pendingStylesheetSwaps.get(oldLink)?.cancel();
      continue;
    }
    const nextLink = doc.createElement('link');
    nextLink.rel = 'stylesheet';
    nextLink.setAttribute('href', nextHref);
    copyImpLinkAttrs(oldLink, nextLink);
    groups.push({ oldLinks: [oldLink], newLinks: [nextLink], targetKey: nextHref });
  }

  const swapped = groups.length;
  if (swapped === 0) {
    opts?.onSettled?.({ swapped: 0, applied: 0, failed: 0 });
    return 0;
  }
  let remaining = swapped;
  let applied = 0;
  let failed = 0;
  for (const g of groups) {
    void swapStylesheetGroup({
      doc,
      oldLinks: g.oldLinks,
      newLinks: g.newLinks,
      targetKey: g.targetKey,
      timeoutMs,
      ...(opts?.signal ? { signal: opts.signal } : {}),
      onDone: (outcome) => {
        if (outcome === 'applied') applied += 1;
        else if (outcome === 'failed') failed += 1;
        remaining -= 1;
        if (remaining === 0) opts?.onSettled?.({ swapped, applied, failed });
      },
    });
  }
  return swapped;
}

/**
 * Ensures `workbench`, shell UI, and enabled plugin stylesheets are loaded and deterministically
 * recovered across interrupted restarts, UI overlay hash rotations, static-shell boots, and
 * CSS-only hot-reloads. Performs zero DOM mutations or network calls when all sheets are healthy.
 */
export function createStylesheetRecoveryController(
  opts: StylesheetRecoveryOptions,
): StylesheetRecoveryController {
  const { doc, isPluginAssetUrl } = opts;
  const bootWaitMs = opts.bootWaitMs ?? STYLESHEET_BOOT_WAIT_MS;
  const loadTimeoutMs = opts.loadTimeoutMs ?? STYLESHEET_LOAD_TIMEOUT_MS;
  const retryDelays = opts.retryDelaysMs ?? STYLESHEET_RETRY_DELAYS_MS;
  const allowCrossVersion = opts.allowCrossVersionManifest !== false;
  const expectedVer = opts.expectedUiVersion?.trim() ?? '';
  const expectedHash = opts.expectedManifestHash?.trim().toLowerCase() ?? '';
  const isOffline = (): boolean => opts.isOffline?.() === true;
  const getOrigin = (): string => doc.defaultView?.location?.origin || '';

  const knownPlugins = new Map<string, WorkbenchPluginEntry>();
  const disabledPluginNames = new Set<string>();
  let knownManifestHash = HEX16_RE.test(expectedHash) ? expectedHash : '';
  const triedExactPaths = new Set<string>();
  const reportedErrors = new Set<string>();
  let retrySeq = 0;
  let backoffIdx = 0;
  let retryTimer: ReturnType<typeof setTimeout> | null = null;
  let recoverInflight: Promise<boolean> | null = null;
  let pendingRerun = false;
  let pendingRefresh = false;
  let pendingCssSwapToken: string | null = null;
  let swapGen = 0;
  let disposed = Boolean(opts.signal?.aborted);
  const localAc = new AbortController();

  const clearRetryTimer = (): void => {
    if (retryTimer !== null) {
      clearTimeout(retryTimer);
      retryTimer = null;
    }
  };

  const dispose = (): void => {
    if (disposed) return;
    disposed = true;
    clearRetryTimer();
    localAc.abort();
  };
  if (opts.signal) {
    if (opts.signal.aborted) localAc.abort();
    else opts.signal.addEventListener('abort', dispose, { once: true });
  }

  const reportErrorOnce = (path: string): void => {
    if (!path || reportedErrors.has(path)) return;
    reportedErrors.add(path);
    opts.onError?.(`stylesheet failed to load: ${path}`);
  };

  const isManifestCompatible = (mf: WorkbenchPluginManifest): boolean => {
    if (allowCrossVersion) return true;
    if (expectedVer && mf.uiVersion && mf.uiVersion !== expectedVer) return false;
    const mh = mf.assetManifestHash?.trim().toLowerCase() ?? '';
    if (expectedHash && mh && mh !== expectedHash) return false;
    return true;
  };

  const isPluginEntryLoaded = (
    entry: WorkbenchPluginEntry,
    active: readonly HTMLLinkElement[],
    origin: string,
  ): boolean => {
    const specs = resolvePluginStyleSpecs(entry, origin, isPluginAssetUrl);
    if (specs.length === 0) return true;
    const own = active.filter((el) => el.dataset['impPluginCss'] === entry.name);
    if (own.some((el) => el.dataset['impPluginBundle'] === '1' && isStylesheetLinkLoaded(el))) {
      return true;
    }
    return specs.every((spec) =>
      own.some((el) => {
        if (!isStylesheetLinkLoaded(el)) return false;
        const p = stylesheetPathname(el.getAttribute('href') ?? '', origin);
        return p === spec.path || (!spec.bundle && pluginStyleRelKey(p) === spec.relKey);
      }),
    );
  };

  const hasUnloadedCriticalStyles = (): boolean => {
    const origin = getOrigin();
    const active = listActiveStylesheetLinks(doc);
    for (const el of active) {
      if ((isManagedUiStylesheet(el, origin) || el.dataset['impPluginCss'] === 'workbench')
        && !isStylesheetLinkLoaded(el)) {
        return true;
      }
    }
    const wb = knownPlugins.get('workbench');
    return wb ? !isPluginEntryLoaded(wb, active, origin) : false;
  };

  const isTrackedPluginLink = (link: HTMLLinkElement, origin: string): boolean =>
    isManagedPluginStylesheet(link, origin) && !disabledPluginNames.has(link.dataset['impPluginCss'] ?? '');

  const hasUnloadedDomStyles = (): boolean => {
    const origin = getOrigin();
    const active = listActiveStylesheetLinks(doc);
    for (const el of active) {
      if ((isManagedUiStylesheet(el, origin) || isTrackedPluginLink(el, origin))
        && !isStylesheetLinkLoaded(el)) {
        return true;
      }
    }
    for (const entry of knownPlugins.values()) {
      if (!isPluginEntryLoaded(entry, active, origin)) return true;
    }
    return false;
  };

  const hasFailedManagedLink = (): boolean => {
    const origin = getOrigin();
    return listActiveStylesheetLinks(doc).some(
      (el) => (isManagedUiStylesheet(el, origin) || isTrackedPluginLink(el, origin))
        && isLinkDefinitelyFailed(doc, el, origin),
    );
  };

  const hasUnloadedStyles = (): boolean => pendingCssSwapToken !== null || hasUnloadedDomStyles();

  const notifyIfCriticalReady = (): void => {
    if (!disposed && !hasUnloadedCriticalStyles()) opts.onCriticalReady?.();
  };

  const setManifest = (mf: WorkbenchPluginManifest): void => {
    if (mf.ok === false || !isManifestCompatible(mf)) return;
    const mh = mf.assetManifestHash?.trim().toLowerCase() ?? '';
    if (HEX16_RE.test(mh)) knownManifestHash = mh;
    if (mf.enabled.length > 0 || mf.disabled.length > 0) {
      disabledPluginNames.clear();
      for (const name of mf.disabled) disabledPluginNames.add(name);
    }
    if (mf.enabled.length > 0) {
      knownPlugins.clear();
      for (const entry of mf.enabled) knownPlugins.set(entry.name, entry);
    }
    notifyIfCriticalReady();
  };

  const pickRetryHref = (baseHref: string, path: string, forceBust: boolean, origin: string): string => {
    const offline = isOffline();
    if (!offline && (forceBust || triedExactPaths.has(path))) {
      retrySeq += 1;
      return withQueryParam(baseHref, origin, '_imp_css_r', String(retrySeq)) ?? baseHref;
    }
    triedExactPaths.add(path);
    return baseHref;
  };

  const replaceUnloadedLinks = async (
    oldLinks: readonly HTMLLinkElement[],
    targetHref: string,
    targetPath: string,
    buildLink: (href: string) => HTMLLinkElement,
    waitBudgetMs: number,
  ): Promise<boolean> => {
    if (disposed || !doc.head || !doc.defaultView) return false;
    const origin = getOrigin();
    const existingSwap = oldLinks
      .map((el) => pendingStylesheetSwaps.get(el))
      .find((s): s is PendingStylesheetSwap => Boolean(s && stylesheetPathname(s.targetKey, origin) === targetPath));
    const swapPromise = existingSwap
      ? existingSwap.promise
      : (() => {
          const forceBust = oldLinks.some(
            (el) => inspectStylesheet(el, origin) === 'empty' && !hasFailedResourceTiming(doc, el, origin),
          );
          const href = pickRetryHref(targetHref, targetPath, forceBust, origin);
          return swapStylesheetGroup({
            doc,
            oldLinks,
            newLinks: [buildLink(href)],
            targetKey: href,
            timeoutMs: loadTimeoutMs,
            signal: localAc.signal,
            onDone: (outcome) => {
              if (outcome === 'applied') {
                triedExactPaths.delete(targetPath);
                reportedErrors.delete(targetPath);
                notifyIfCriticalReady();
              } else if (outcome === 'failed') {
                for (const el of oldLinks) {
                  if (!isStylesheetLinkLoaded(el)) el.dataset['impCssState'] = 'error';
                }
                reportErrorOnce(targetPath);
              }
            },
          });
        })();
    if (waitBudgetMs < loadTimeoutMs) {
      return boundedWait(swapPromise, waitBudgetMs, false);
    }
    return swapPromise;
  };

  const ensureSingleLink = async (
    existing: HTMLLinkElement | undefined,
    targetHref: string,
    targetPath: string,
    buildLink: (href: string) => HTMLLinkElement,
    insertNew: (link: HTMLLinkElement) => void,
    waitBudgetMs: number,
  ): Promise<boolean> => {
    if (disposed || !doc.head) return false;
    if (!existing) {
      const link = buildLink(targetHref);
      insertNew(link);
      if (!doc.defaultView) return true;
      const loadP = observeStylesheetLink(doc, link, loadTimeoutMs, localAc.signal, notifyIfCriticalReady).then((ok) => {
        if (!ok && !disposed) reportErrorOnce(targetPath);
        return ok;
      });
      return waitBudgetMs < loadTimeoutMs ? boundedWait(loadP, waitBudgetMs, false) : loadP;
    }
    if (isStylesheetLinkLoaded(existing)) return true;
    if (!doc.defaultView) return true;
    const origin = getOrigin();
    const inFlightSwap = pendingStylesheetSwaps.get(existing);
    if (inFlightSwap && stylesheetPathname(inFlightSwap.targetKey, origin) === targetPath) {
      return waitBudgetMs < loadTimeoutMs ? boundedWait(inFlightSwap.promise, waitBudgetMs, false) : inFlightSwap.promise;
    }
    const existingPath = stylesheetPathname(existing.getAttribute('href') ?? '', origin);
    if (!isLinkDefinitelyFailed(doc, existing, origin) && existingPath === targetPath) {
      const obsTimeout = existing.dataset['impCssState'] === 'loading' ? loadTimeoutMs : bootWaitMs;
      const obsP = observeStylesheetLink(doc, existing, obsTimeout, localAc.signal, notifyIfCriticalReady);
      const settled = waitBudgetMs < obsTimeout ? await boundedWait(obsP, waitBudgetMs, false) : await obsP;
      if (settled || disposed) return settled;
      if (existing.dataset['impCssState'] === 'loading') return false;
    } else if (!isStylesheetLinkLoaded(existing)) {
      existing.dataset['impCssState'] = 'error';
    }
    reportErrorOnce(existingPath || targetPath);
    return replaceUnloadedLinks([existing], targetHref, targetPath, buildLink, waitBudgetMs);
  };

  const ensurePluginStylesOnce = async (
    entry: WorkbenchPluginEntry,
    waitBudgetMs: number,
  ): Promise<boolean> => {
    if (disposed || !doc.head) return false;
    if (!isFirstPartyPluginEntry(entry)) return true;
    const origin = getOrigin();
    const specs = resolvePluginStyleSpecs(entry, origin, isPluginAssetUrl);
    if (specs.length === 0) return true;
    const own = listActiveStylesheetLinks(doc).filter((el) => el.dataset['impPluginCss'] === entry.name);
    const loadedBundle = own.find((el) => el.dataset['impPluginBundle'] === '1' && isStylesheetLinkLoaded(el));
    if (loadedBundle) {
      for (const el of own) {
        if (el !== loadedBundle && isLinkDefinitelyFailed(doc, el, origin)) el.remove();
      }
      return true;
    }
    const results = await Promise.all(
      specs.map(async (spec) => {
        const match = spec.bundle
          ? (own.find((el) => el.dataset['impPluginBundle'] === '1')
            ?? own.find((el) => stylesheetPathname(el.getAttribute('href') ?? '', origin) === spec.path))
          : (own.find((el) => stylesheetPathname(el.getAttribute('href') ?? '', origin) === spec.path)
            ?? own.find((el) => el.dataset['impPluginBundle'] !== '1'
              && pluginStyleRelKey(stylesheetPathname(el.getAttribute('href') ?? '', origin)) === spec.relKey));
        const ok = await ensureSingleLink(
          match,
          spec.href,
          spec.path,
          (href) => createPluginStyleLink(doc, entry.name, href, spec.bundle),
          (link) => insertPluginStyleLink(doc, entry.name, link),
          waitBudgetMs,
        );
        return ok;
      }),
    );
    const allOk = results.every(Boolean);
    if (allOk && !disposed) {
      // Prune any leftover failed sibling links (e.g. a failed bundle superseded by unbundled sheets).
      for (const el of listActiveStylesheetLinks(doc)) {
        if (el.dataset['impPluginCss'] === entry.name && isLinkDefinitelyFailed(doc, el, origin)) {
          el.remove();
        }
      }
      notifyIfCriticalReady();
    }
    return allOk;
  };

  const repairManagedUiLink = (link: HTMLLinkElement): Promise<boolean> => {
    const origin = getOrigin();
    const rawHref = link.getAttribute('href')?.trim() ?? '';
    const u = parseSameOriginUrl(rawHref, origin);
    if (!u) return Promise.resolve(true);
    const m = knownManifestHash ? UI_ASSET_PATH_RE.exec(u.pathname) : null;
    if (m && m[2] !== knownManifestHash) {
      u.pathname = `${m[1]}${knownManifestHash}${m[3]}`;
    }
    u.searchParams.delete('v');
    u.searchParams.delete('_imp_css_r');
    const targetHref = formatSameOriginHref(rawHref, u);
    return ensureSingleLink(
      link,
      targetHref,
      u.pathname,
      (href) => {
        const next = doc.createElement('link');
        next.rel = 'stylesheet';
        next.setAttribute('href', href);
        copyImpLinkAttrs(link, next);
        next.dataset['impCssState'] = 'loading';
        return next;
      },
      (next) => doc.head.append(next),
      loadTimeoutMs,
    );
  };

  const scheduleRetry = (): void => {
    if (disposed || isOffline() || retryTimer !== null || backoffIdx >= retryDelays.length) return;
    const delay = retryDelays[backoffIdx]!;
    backoffIdx += 1;
    retryTimer = setTimeout(() => {
      retryTimer = null;
      if (!disposed && hasUnloadedStyles()) {
        void recover({ refreshManifest: true });
      }
    }, Math.max(0, delay));
  };

  const runCssSwapOnce = async (cssBuildId: string): Promise<'ok' | 'retry' | 'superseded' | 'deferred'> => {
    const token = cssBuildId.trim();
    if (!token || disposed) return 'ok';
    const gen = ++swapGen;
    let swapOpts: SwapStylesheetsOptions = {
      isPluginAssetUrl,
      timeoutMs: loadTimeoutMs,
      signal: localAc.signal,
    };
    if (opts.fetchManifest) {
      if (isOffline()) {
        pendingCssSwapToken = token;
        return 'retry';
      }
      let mf: WorkbenchPluginManifest | null = null;
      try {
        mf = await opts.fetchManifest();
      } catch {
        mf = null;
      }
      if (disposed || gen !== swapGen) return 'superseded';
      if (!mf || mf.ok === false || (mf.enabled.length === 0 && !mf.assetManifestHash)) {
        pendingCssSwapToken = token;
        return 'retry';
      }
      if (!isManifestCompatible(mf)) {
        pendingCssSwapToken = null;
        return 'deferred';
      }
      if (mf.uiVersion) {
        const outcome = opts.onServerBuild?.(mf.uiVersion, mf);
        if (disposed || gen !== swapGen || outcome === 'css_swapped') return 'superseded';
        if (outcome === 'prompted' || outcome === 'dismissed') {
          // A newer non-CSS build is awaiting user-initiated refresh: keep already-loaded CSS
          // intact and only use the fresh manifest to repair stylesheets that failed to load.
          setManifest(mf);
          pendingCssSwapToken = null;
          return 'deferred';
        }
      }
      setManifest(mf);
      swapOpts = {
        ...swapOpts,
        ...(mf.assetManifestHash ? { assetManifestHash: mf.assetManifestHash } : {}),
        ...(mf.enabled.length > 0 ? { plugins: mf.enabled } : {}),
      };
    }
    const res = await new Promise<{ readonly swapped: number; readonly applied: number; readonly failed: number }>((resolve) => {
      swapStylesheetsInPlace(doc, token, { ...swapOpts, onSettled: resolve });
    });
    if (disposed || gen !== swapGen) return 'superseded';
    if (res.failed > 0) {
      pendingCssSwapToken = token;
      return 'retry';
    }
    if (pendingCssSwapToken === token) pendingCssSwapToken = null;
    notifyIfCriticalReady();
    return 'ok';
  };

  const recover = (req?: { readonly resetBackoff?: boolean; readonly refreshManifest?: boolean }): Promise<boolean> => {
    if (disposed) return Promise.resolve(false);
    if (req?.resetBackoff) {
      backoffIdx = 0;
      clearRetryTimer();
    }
    if (recoverInflight) {
      pendingRerun = true;
      if (req?.refreshManifest) pendingRefresh = true;
      return recoverInflight;
    }
    if (!hasUnloadedStyles()) {
      backoffIdx = 0;
      clearRetryTimer();
      return Promise.resolve(true);
    }
    clearRetryTimer();
    let wantRefresh = Boolean(req?.refreshManifest);
    const run = (async (): Promise<boolean> => {
      try {
        while (!disposed) {
          pendingRerun = false;
          const doRefresh = wantRefresh;
          wantRefresh = false;

          if (pendingCssSwapToken !== null && !isOffline()) {
            await runCssSwapOnce(pendingCssSwapToken);
            if (disposed) return false;
          }

          if (hasUnloadedDomStyles()) {
            if (doRefresh && opts.fetchManifest && !isOffline() && hasFailedManagedLink()) {
              let mf: WorkbenchPluginManifest | null = null;
              try {
                mf = await opts.fetchManifest();
              } catch {
                mf = null;
              }
              if (disposed) return false;
              if (mf && mf.ok !== false && isManifestCompatible(mf) && (mf.enabled.length > 0 || mf.assetManifestHash)) {
                setManifest(mf);
                if (mf.uiVersion) {
                  opts.onServerBuild?.(mf.uiVersion, mf);
                  if (disposed) return false;
                }
              }
            }

            const origin = getOrigin();
            const active = listActiveStylesheetLinks(doc);
            const tasks: Promise<boolean>[] = [];
            for (const el of active) {
              if (isManagedUiStylesheet(el, origin) && !isStylesheetLinkLoaded(el)) {
                tasks.push(repairManagedUiLink(el));
              }
            }
            const orderedEntries = [
              ...Array.from(knownPlugins.values()).filter((e) => e.name === 'workbench'),
              ...Array.from(knownPlugins.values()).filter((e) => e.name !== 'workbench'),
            ];
            for (const entry of orderedEntries) {
              if (!isPluginEntryLoaded(entry, active, origin)
                || active.some((el) => el.dataset['impPluginCss'] === entry.name && !isStylesheetLinkLoaded(el))) {
                tasks.push(ensurePluginStylesOnce(entry, loadTimeoutMs));
              }
            }
            for (const el of active) {
              const pname = el.dataset['impPluginCss'];
              if (pname && !knownPlugins.has(pname) && isTrackedPluginLink(el, origin) && !isStylesheetLinkLoaded(el)) {
                const rawHref = el.getAttribute('href')?.trim() ?? '';
                const u = parseSameOriginUrl(rawHref, origin);
                if (!u) continue;
                u.searchParams.delete('v');
                u.searchParams.delete('_imp_css_r');
                const targetHref = formatSameOriginHref(rawHref, u);
                const isBundle = el.dataset['impPluginBundle'] === '1';
                tasks.push(ensureSingleLink(
                  el,
                  targetHref,
                  u.pathname,
                  (href) => createPluginStyleLink(doc, pname, href, isBundle),
                  (next) => insertPluginStyleLink(doc, pname, next),
                  loadTimeoutMs,
                ));
              }
            }
            if (tasks.length > 0) await Promise.all(tasks);
          }

          notifyIfCriticalReady();
          if (!hasUnloadedStyles()) {
            backoffIdx = 0;
            clearRetryTimer();
            return true;
          }
          if (pendingRerun && !disposed) {
            wantRefresh = pendingRefresh;
            pendingRefresh = false;
            continue;
          }
          scheduleRetry();
          return false;
        }
        return false;
      } finally {
        recoverInflight = null;
        pendingRerun = false;
        pendingRefresh = false;
      }
    })();
    recoverInflight = run;
    return run;
  };

  const swapForCssBuild = async (cssBuildId: string): Promise<boolean> => {
    if (disposed) return false;
    backoffIdx = 0;
    clearRetryTimer();
    const status = await runCssSwapOnce(cssBuildId);
    if (disposed || status === 'superseded') return false;
    if (hasUnloadedDomStyles()) {
      return recover({ refreshManifest: status === 'retry' });
    }
    if (status === 'retry') {
      scheduleRetry();
      return false;
    }
    return status === 'ok';
  };

  const ensurePluginStyles = async (entry: WorkbenchPluginEntry): Promise<boolean> => {
    if (!knownPlugins.has(entry.name)) knownPlugins.set(entry.name, entry);
    return ensurePluginStylesOnce(entry, bootWaitMs);
  };

  const handleLinkError = (target: EventTarget | null): void => {
    if (disposed || !isStylesheetLinkEl(target)) return;
    const origin = getOrigin();
    if (!isManagedUiStylesheet(target, origin) && !isTrackedPluginLink(target, origin)) return;
    target.dataset['impCssState'] = 'error';
    reportErrorOnce(stylesheetPathname(target.getAttribute('href') ?? '', origin));
    if (!recoverInflight) void recover();
  };

  return {
    setManifest,
    ensurePluginStyles,
    hasUnloadedCriticalStyles,
    hasUnloadedStyles,
    recover,
    swapForCssBuild,
    handleLinkError,
    dispose,
  };
}

const boundedWait = <T>(p: Promise<T>, ms: number, fallback: T): Promise<T> =>
  new Promise<T>((resolve) => {
    let settled = false;
    const done = (v: T): void => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      resolve(v);
    };
    const timer = setTimeout(() => done(fallback), ms);
    p.then(done, () => done(fallback));
  });

const sendSwClearCaches = (sw: ServiceWorker | null | undefined, ms = 120): Promise<void> =>
  new Promise((resolve) => {
    if (!sw) {
      resolve();
      return;
    }
    const mc = new MessageChannel();
    const timer = setTimeout(() => {
      mc.port1.close();
      resolve();
    }, ms);
    mc.port1.onmessage = () => {
      clearTimeout(timer);
      mc.port1.close();
      resolve();
    };
    try {
      sw.postMessage({ type: 'CLEAR_CACHES' }, [mc.port2]);
    } catch {
      clearTimeout(timer);
      mc.port1.close();
      resolve();
    }
  });

/**
 * Updates any registered ServiceWorkers, clears stale `imp-sw-v1:` runtime caches (if present),
 * and reloads the current URL cleanly. Safe with or without ServiceWorker / CacheStorage support.
 */
export async function clearSwCachesAndReload(opts: {
  readonly serviceWorker?: ServiceWorkerContainer | null;
  readonly caches?: CacheStorage | null;
  readonly reload: () => void;
  readonly offline?: boolean;
  readonly onOffline?: () => Promise<void> | void;
  readonly stagedVersion?: string | null;
  readonly activateVersion?: (version: string) => Promise<unknown>;
  readonly preserveV2?: boolean;
  readonly instanceId?: string;
}): Promise<void> {
  if (opts.offline) {
    if (opts.onOffline) await opts.onOffline();
    else opts.reload();
    return;
  }
  const swc = opts.serviceWorker;
  const cs = opts.caches;
  const staged = opts.stagedVersion?.trim() || '';
  const clearV2 = !staged && !opts.preserveV2;
  const v2Prefix = opts.instanceId ? instanceCachePrefix(opts.instanceId) : null;
  const tasks: Promise<unknown>[] = [];
  if (staged && opts.activateVersion) {
    tasks.push(boundedWait(opts.activateVersion(staged).catch(() => undefined), 300, undefined));
  }
  if (swc) {
    if (clearV2) tasks.push(sendSwClearCaches(swc.controller, 120));
    if (typeof swc.getRegistrations === 'function') {
      tasks.push(
        boundedWait(swc.getRegistrations(), 250, [] as readonly ServiceWorkerRegistration[]).then(
          (regs) =>
            boundedWait(
              Promise.all(
                regs.map((r) => {
                  const updates: Promise<unknown>[] = [r.update().catch(() => undefined)];
                  if (clearV2 && r.active && r.active !== swc.controller) {
                    updates.push(sendSwClearCaches(r.active, 100));
                  }
                  return Promise.all(updates);
                }),
              ),
              350,
              undefined,
            ),
        ),
      );
    }
  }
  if (cs && typeof cs.keys === 'function') {
    tasks.push(
      boundedWait(cs.keys(), 200, [] as string[]).then((keys) =>
        boundedWait(
          Promise.all(
            keys
              .filter((k) => k.startsWith(HOT_RELOAD_SW_CACHE_PREFIX) || (clearV2 && v2Prefix !== null && k.startsWith(v2Prefix)))
              .map((k) => cs.delete(k).catch(() => false)),
          ),
          250,
          undefined,
        ),
      ),
    );
  }
  await boundedWait(Promise.all(tasks), 550, undefined);
  opts.reload();
}

export interface ObserveServiceWorkerUpdatesOptions {
  readonly serviceWorker?: ServiceWorkerContainer | null;
  readonly isCurrentVersion?: (version: string) => boolean;
  readonly onUpdateReady: (version: string) => void;
  readonly signal?: AbortSignal;
}

/**
 * Passively observes an existing ServiceWorkerContainer (without registering a worker) for
 * `UPDATE_READY` broadcasts (from `clients/web/core/sw.ts`) and waiting/newly-installed registrations so
 * the Workbench surfaces its single upper-right reload icon when an updated worker is ready.
 */
export function observeServiceWorkerUpdates(opts: ObserveServiceWorkerUpdatesOptions): void {
  const swc = opts.serviceWorker;
  const sig = opts.signal;
  if (!swc || sig?.aborted) return;
  const listenerOpts = sig ? { signal: sig } : undefined;
  const notify = (raw: string): void => {
    if (sig?.aborted) return;
    const version = raw.trim();
    if (!version || opts.isCurrentVersion?.(version)) return;
    opts.onUpdateReady(version);
  };
  if (typeof swc.addEventListener === 'function') {
    swc.addEventListener(
      'message',
      (ev: MessageEvent) => {
        const data: unknown = ev.data;
        if (isRecord(data) && data['type'] === 'UPDATE_READY' && typeof data['uiVersion'] === 'string') {
          notify(data['uiVersion']);
        }
      },
      listenerOpts,
    );
  }
  if (typeof swc.getRegistrations !== 'function') return;
  const watchWorker = (worker: ServiceWorker | null | undefined): void => {
    if (!worker || sig?.aborted) return;
    const check = (): void => {
      if (worker.state === 'installed' && swc.controller) {
        notify('sw-waiting');
      }
    };
    check();
    if (
      worker.state !== 'installed' &&
      worker.state !== 'activated' &&
      worker.state !== 'redundant' &&
      typeof worker.addEventListener === 'function'
    ) {
      worker.addEventListener('statechange', check, listenerOpts);
    }
  };
  const watchRegistration = (reg: ServiceWorkerRegistration): void => {
    if (sig?.aborted) return;
    if (reg.waiting && swc.controller) {
      notify('sw-waiting');
    }
    watchWorker(reg.installing);
    if (typeof reg.addEventListener === 'function') {
      reg.addEventListener('updatefound', () => watchWorker(reg.installing), listenerOpts);
    }
  };
  void Promise.resolve()
    .then(() => swc.getRegistrations())
    .then((regs) => {
      if (sig?.aborted) return;
      for (const reg of regs) watchRegistration(reg);
    })
    .catch(() => undefined);
}

type LazyFeedbackModule = typeof import('./feedback');
type LazySettingsModule = typeof import('./settings');
type LazyVersionsModule = typeof import('./versions');
type LazyProviderOnboardingModule = typeof import('./provider_onboarding');
type LazyAuxViewsModule = typeof import('./aux_views');
type LazyIosShellWarmModule = typeof import('./ios_shell_warm');
type LazyApprovalsModule = typeof import('./approvals');
type LazyConstructHostModule = typeof import('./construct_host');

const TOOL_ACCESS_REQUESTED_EVENT = 'tool_access.requested' as const;
const TOOL_ACCESS_RESOLVED_EVENT = 'tool_access.resolved' as const;
const WORKBENCH_TOOL_ACCESS_EVENT = 'imp-tool-access-sync' as const;
const UI_CONSTRUCT_EVENT_KIND = 'ui.construct';
const UI_CONSTRUCT_SSE_EVENT = 'ui_construct';
const UI_CONSTRUCT_NODE_KIND = 'ui_construction';
const UI_CONSTRUCT_SNAP_KEY = snapPageKey('ui_constructions');
const MAX_UI_CONSTRUCTIONS = 50;

const SHELL_WARM_CAPABILITY = 'offline.shell_warm_v1';
const AUTH_SESSION_CAPABILITY = 'auth.session_v1';
const SWITCHER_CAPABILITY = 'switcher.v1';

let loadedFeedbackModule: LazyFeedbackModule | null = null;
let loadedSettingsModule: LazySettingsModule | null = null;
let loadedProviderModule: LazyProviderOnboardingModule | null = null;
let auxMod: LazyAuxViewsModule | null = null;
const loadAux = mkLazy(() => import('./aux_views'), (m) => { auxMod = m; });
let iosWarmMod: LazyIosShellWarmModule | null = null;
let lazyApprovalsModP: Promise<LazyApprovalsModule> | null = null;
let lazyConstructModP: Promise<LazyConstructHostModule> | null = null;

function loadApprovalsModule(): Promise<LazyApprovalsModule> {
  if (!lazyApprovalsModP) {
    const p = import('./approvals').catch((err: unknown) => {
      if (lazyApprovalsModP === p) lazyApprovalsModP = null;
      throw err;
    });
    lazyApprovalsModP = p;
  }
  return lazyApprovalsModP;
}

function loadConstructHostModule(): Promise<LazyConstructHostModule> {
  if (!lazyConstructModP) {
    const p = import('./construct_host').catch((err: unknown) => {
      if (lazyConstructModP === p) lazyConstructModP = null;
      throw err;
    });
    lazyConstructModP = p;
  }
  return lazyConstructModP;
}

function extractUiConstructionsLocal(raw: unknown): readonly unknown[] | null {
  if (Array.isArray(raw)) return raw;
  if (!isRecord(raw)) return null;
  if (Array.isArray(raw['ui_constructions'])) return raw['ui_constructions'];
  if (Array.isArray(raw['Nodes'])) return raw['Nodes'];
  return null;
}

function attachUiConstructSseListenerLocal(
  es: EventSourceLike,
  onFrame: (payload: Record<string, unknown>, seq: number | undefined) => void,
  getStoreId: () => string = () => 'default',
): void {
  es.addEventListener(UI_CONSTRUCT_SSE_EVENT, (ev: MessageEvent) => {
    const raw = ev?.data;
    if (typeof raw !== 'string' || !raw) return;
    try {
      const parsed: unknown = JSON.parse(raw);
      if (!isRecord(parsed)) return;
      const sid = trimStr(parsed['store_id']) || getStoreId();
      const rawId = trimStr(ev.lastEventId);
      let seq: number | undefined;
      if (rawId) {
        const p = parseLastEventId(rawId);
        seq = p.sinceSeq !== undefined ? p.sinceSeq : p.cursors.find((c) => c.storeId === sid)?.sinceSeq;
      }
      onFrame(parsed, seq);
    } catch {
      // Ignore malformed non-JSON SSE frames.
    }
  });
}

function createLocalConfirmTracker(dispatcher: Dispatcher, sig: AbortSignal): DispatchConfirmTracker {
  const active = new Set<string>();
  dispatcher.onDispatch((ev) => {
    if (ev.phase === 'confirm') active.add(ev.clientOpId);
    else if (ev.phase === 'after') active.delete(ev.clientOpId);
  }, sig);
  sig.addEventListener('abort', () => active.clear(), { once: true });
  return { consume: (clientOpId: string) => active.delete(clientOpId) };
}

function mkLazy<T>(load: () => Promise<T>, onLoad?: (m: T) => void): () => Promise<T> {
  let cur: Promise<T> | null = null;
  return () => {
    if (!cur) {
      const p = load().then(
        (m) => { onLoad?.(m); return m; },
        (e: unknown) => { if (cur === p) cur = null; throw e; },
      );
      cur = p;
    }
    return cur;
  };
}

const loadIosShellWarmModule = mkLazy(() => import('./ios_shell_warm'), (m) => { iosWarmMod = m; });
const loadDraftsModule = mkLazy(() => import('./drafts'));
const loadFeedbackModule = mkLazy(() => import('./feedback'), (m) => { loadedFeedbackModule = m; });
const UPDATE_SSE_EVENTS = [
  'update_available', 'update_stage', 'update.stage', 'upgrade_log',
  'upgrade_done', 'upgrade_failed', 'server_restarting', 'update.rolled_back', 'system_maintenance',
] as const;
const UPDATE_SSE_SET: ReadonlySet<string> = new Set(UPDATE_SSE_EVENTS);
const isUpdateNode = (id: string, tags?: readonly string[]): boolean =>
  id === 'system_update_status' || id === 'system:maintenance' ||
  Boolean(tags?.some((t) => t === 'system_update_status' || t === 'system_maintenance' || t === 'attention:update_rolled_back' || t === 'update_rolled_back'));
let loadedVersionsModule: LazyVersionsModule | null = null;
const loadVersionsModule = mkLazy(() => import('./versions'), (m) => { loadedVersionsModule = m; });
const loadSettingsModule = mkLazy(
  () => Promise.all([import('./settings'), loadVersionsModule().catch(() => null)]).then(([m, v]) => {
    if (v) m.bindVersionsModule(v);
    return m;
  }),
  (m) => { loadedSettingsModule = m; },
);
const loadProviderOnboardingModule = mkLazy(() => import('./provider_onboarding'), (m) => { loadedProviderModule = m; });
const loadPushClientModule = mkLazy(() => import('./push_client'));
const loadDirectStoreModule = mkLazy(() => import('./direct_store'));
const loadSyncEngineModule = mkLazy(() => import('./sync_engine'));

function createLazyDraftStore(cfg: {
  readonly custom?: DraftPersistence;
  readonly cache: OfflineCache;
  readonly instanceId: string;
  readonly principalHash: string;
  readonly storeId: string;
  readonly ready: Promise<void>;
  readonly liveSync: boolean;
  readonly limit: number;
  readonly isKeyLocked: (key: string) => boolean;
  readonly onRemoteUpdate: (key: string) => void;
  readonly onNonEmpty?: () => void;
}): DraftStore {
  const build = (m: LazyOmniboxModule, limit: number, reuseChan: BroadcastChannel | null = null): DraftStore => m.createDraftStore(
    cfg.custom ?? m.createBrowserDraftPersistence({
      cache: cfg.cache,
      instanceId: cfg.instanceId,
      principalHash: cfg.principalHash,
      storeId: cfg.storeId,
      ready: cfg.ready,
      ...(cfg.liveSync
        ? (reuseChan ? { channelFactory: () => reuseChan } : {})
        : { channelFactory: null }),
    }),
    { limit, isKeyLocked: cfg.isKeyLocked, onRemoteUpdate: cfg.onRemoteUpdate },
  );
  const initMod = getLoadedOmniboxModule();
  if (initMod) return build(initMod, cfg.limit);
  let real: DraftStore | null = null;
  let disposed = false;
  let limit = cfg.limit;
  let clearEpoch = 0;
  let clearedBeforeAttach = false;
  let wantFlush = false;
  const mem = new Map<string, OmniboxDraft>();
  const ops: Array<readonly [string, OmniboxDraft | null]> = [];
  const subs = new Set<(reason: DraftChangeReason, key?: string) => void>();
  const notify = (reason: DraftChangeReason, key?: string): void => {
    for (const fn of [...subs]) { try { fn(reason, key); } catch { /* ignore listener error */ } }
  };
  let unsubReal: (() => void) | null = null;
  let earlyChan: BroadcastChannel | null = null;
  let earlyHandler: ((ev: MessageEvent) => void) | null = null;
  const pendingRemote = new Map<string, unknown>();
  if (cfg.custom) {
    for (const [k, v] of Object.entries(cfg.custom.loadSync())) {
      if (v && (v.text || v.attachments.length > 0)) mem.set(k, v);
    }
  }
  const attach = (m: LazyOmniboxModule): DraftStore | null => {
    if (disposed) return null;
    if (!real) {
      const replayChan = earlyChan;
      if (earlyChan && earlyHandler) earlyChan.removeEventListener('message', earlyHandler);
      earlyChan = null;
      earlyHandler = null;
      real = build(m, limit, replayChan);
      if (clearedBeforeAttach) { clearedBeforeAttach = false; real.clearMemory(); }
      for (const [k, v] of ops.splice(0)) {
        if (v) real.set(k, v); else real.clear(k);
      }
      if (wantFlush) { wantFlush = false; real.flush(); }
      mem.clear();
      unsubReal = real.subscribe(notify);
      notify('hydrate');
      if (replayChan && pendingRemote.size > 0 && typeof MessageEvent === 'function') {
        const queued = [...pendingRemote.values()];
        pendingRemote.clear();
        for (const data of queued) {
          replayChan.dispatchEvent(new MessageEvent('message', { data }));
        }
      } else {
        pendingRemote.clear();
      }
    }
    return real;
  };
  const syncReal = (): DraftStore | null => {
    if (real) return real;
    const m = getLoadedOmniboxModule();
    return m ? attach(m) : null;
  };
  const ensure = (): Promise<DraftStore | null> => {
    const r = syncReal();
    return r ? Promise.resolve(r) : loadOmniboxModule().then(attach);
  };
  const checkSaved = async (): Promise<boolean> => {
    if (cfg.custom) return mem.size > 0 || Boolean(cfg.custom.loadAsync);
    await cfg.ready.catch(() => undefined);
    if (disposed) return false;
    const rows = await cfg.cache.listDrafts().catch(() => ({} as Record<string, unknown>));
    return Object.entries(rows).some(([k, v]) => {
      if (k === 'feedback:active' || !isRecord(v)) return false;
      return (typeof v['text'] === 'string' && v['text'].length > 0)
        || (Array.isArray(v['attachments']) && v['attachments'].length > 0);
    });
  };
  if (!cfg.custom && cfg.liveSync && typeof BroadcastChannel === 'function') {
    try {
      const ch = new BroadcastChannel(draftsChannelName(cfg.instanceId, cfg.principalHash, cfg.storeId));
      earlyHandler = (ev: MessageEvent): void => {
        if (disposed || !isRecord(ev.data) || typeof ev.data['key'] !== 'string' || ev.data['key'] === FEEDBACK_DRAFT_KEY) return;
        const key = ev.data['key'];
        if (ev.data['draft'] === null && mem.size === 0 && ops.length === 0 && !pendingRemote.has(key)) return;
        if (pendingRemote.has(key) || pendingRemote.size < DEFAULT_DRAFT_LIMIT) pendingRemote.set(key, ev.data);
        void ensure().catch(() => undefined);
      };
      ch.addEventListener('message', earlyHandler);
      earlyChan = ch;
    } catch { /* ignore unavailable BroadcastChannel */ }
  }
  const bootEpoch = clearEpoch;
  void checkSaved().then((has) => {
    if (has && !disposed && clearEpoch === bootEpoch) {
      void ensure().then(() => { if (!disposed && clearEpoch === bootEpoch) cfg.onNonEmpty?.(); }).catch(() => undefined);
    }
  });
  return {
    get: (k) => syncReal()?.get(k) ?? mem.get(k) ?? EMPTY_DRAFT,
    set: (k, d) => {
      if (disposed) return;
      const r = syncReal();
      if (r) { r.set(k, d); return; }
      mem.set(k, d); ops.push([k, d]); notify('set', k); void ensure().catch(() => undefined);
    },
    clear: (k) => {
      if (disposed) return;
      const r = syncReal();
      if (r) { r.clear(k); return; }
      mem.delete(k); ops.push([k, null]); notify('clear', k); void ensure().catch(() => undefined);
    },
    snapshot: () => syncReal()?.snapshot() ?? Object.freeze(Object.fromEntries(mem)),
    setLimit: (n) => { limit = n; real?.setLimit(n); },
    flush: () => {
      const r = syncReal();
      if (r) r.flush();
      else if (ops.length > 0) { wantFlush = true; void ensure().catch(() => undefined); }
    },
    clearMemory: () => {
      clearEpoch += 1;
      pendingRemote.clear();
      const r = syncReal();
      if (r) { r.clearMemory(); return; }
      const had = mem.size > 0 || ops.length > 0;
      mem.clear(); ops.length = 0; wantFlush = false; clearedBeforeAttach = true;
      if (had) notify('purge');
    },
    subscribe: (fn) => {
      subs.add(fn);
      return () => { subs.delete(fn); };
    },
    hydrateAsync: async (fn) => {
      if (disposed) return;
      const ep = clearEpoch;
      if (syncReal() || await checkSaved()) {
        if (disposed || clearEpoch !== ep) return;
        const r = await ensure();
        if (!r || disposed || clearEpoch !== ep) return;
        await r.hydrateAsync(fn);
      }
    },
    dispose: () => {
      disposed = true;
      ops.length = 0;
      pendingRemote.clear();
      mem.clear();
      if (earlyChan) {
        if (earlyHandler) earlyChan.removeEventListener('message', earlyHandler);
        try { earlyChan.close(); } catch { /* ignore */ }
        earlyChan = null;
        earlyHandler = null;
      }
      unsubReal?.();
      unsubReal = null;
      subs.clear();
      real?.dispose();
    },
  };
}

function createLazyWorkbenchPageSearch(
  opts: WorkbenchPageSearchOptions,
  hasActiveFilter?: ReadonlySignal<boolean>,
): WorkbenchPageSearchController {
  const initMod = getLoadedOmniboxModule();
  if (initMod) return initMod.createWorkbenchPageSearch(opts);
  let real: WorkbenchPageSearchController | null = null;
  let pending: Promise<WorkbenchPageSearchController | null> | null = null;
  let stopWatch: (() => void) | null = null;
  const ops: Array<(r: WorkbenchPageSearchController) => void> = [];
  const watchAc = new AbortController();
  opts.signal.addEventListener('abort', () => { watchAc.abort(); ops.length = 0; }, { once: true, signal: watchAc.signal });
  const openSig = signal<boolean>(false);
  const activeSig = signal<string | null>(null);
  let pendingBar: ActiveFilterBar | null = null;
  const clearPendingStrip = (): void => { pendingBar?.reset(); };
  watchAc.signal.addEventListener('abort', clearPendingStrip, { once: true });
  const ensure = (): Promise<WorkbenchPageSearchController | null> => {
    if (real) return Promise.resolve(real);
    if (opts.signal.aborted) return Promise.resolve(null);
    if (!pending) {
      const p = loadOmniboxModule().then((m) => {
        if (opts.signal.aborted) { ops.length = 0; return null; }
        if (!real) {
          stopWatch?.();
          stopWatch = null;
          clearPendingStrip();
          watchAc.abort();
          real = m.createWorkbenchPageSearch(opts);
          const stop = effect(() => { openSig.value = real!.open.value; activeSig.value = real!.activeActionId.value; }, { lane: 'P0' });
          opts.signal.addEventListener('abort', stop, { once: true });
          for (const fn of ops.splice(0)) fn(real);
        }
        return real;
      }, (e: unknown) => { ops.length = 0; if (pending === p) pending = null; throw e; });
      pending = p;
    }
    return pending;
  };
  const defer = (fn: (r: WorkbenchPageSearchController) => void): void => {
    if (real) fn(real);
    else if (!opts.signal.aborted) { ops.push(fn); void ensure().catch(() => undefined); }
  };
  // Paint a 0 ms active-filter pill (or merge into pressed header badges) while lazy omnibox.js loads.
  const syncPendingStrip = (active: boolean): void => {
    const host = opts.filterBarHost;
    if (!active || real || !host || opts.signal.aborted) {
      clearPendingStrip();
      return;
    }
    const items: ActiveFilterItem[] = [];
    for (const sc of opts.getScopes?.() ?? []) {
      const src = sc.root ? findPageSearch(sc.root) : null;
      const fb = sc.filterBox !== undefined ? sc.filterBox : (sc.root?.querySelector?.('imp-filter-box') ?? null);
      if (!fb && !src?.clearFilter && !src?.applyFilter) continue;
      const fromSrc = src?.getFilter?.();
      const q = trimStr(fromSrc);
      const fbLabel = sc.fallbackFilterLabel?.().trim() || '';
      const summary = q || fbLabel;
      if (!summary && !src?.filterActive?.value) continue;
      const text = summary || 'Filtered';
      items.push({
        id: sc.id,
        scopeLabel: sc.label,
        display: text,
        summary: text,
        count: text.split(' \u00b7 ').length,
        ...(!q && fbLabel ? { mergeIds: fbLabel.split(',') } : {}),
      });
    }
    if (!items.length && !pendingBar) return;
    if (!pendingBar) {
      const findBtn = (act: string, id: string): HTMLButtonElement | undefined =>
        Array.from(host.querySelectorAll<HTMLButtonElement>(`[data-action="${act}-active-filter"]`))
          .find((b) => b.dataset['scopeId'] === id);
      pendingBar = createActiveFilterBar(host, opts.filterBarBefore ?? opts.omnibox, (id, edit) => {
        const sc = opts.getScopes?.().find((s) => s.id === id);
        if (!sc) return;
        defer((r) => r.toggle({
          trigger: findBtn('edit', id) ?? edit,
          actionId: sc.actionId ?? `filter:${id}`,
          scopeId: id,
          scopeRoot: sc.root,
          ...(sc.filterBox !== undefined ? { filterBox: sc.filterBox } : {}),
          meta: sc.meta,
          syncTriggerAria: true,
        }));
      }, (id) => {
        void ensure().then(() => { if (real) findBtn('clear', id)?.click(); }, () => undefined);
      }, watchAc.signal);
    }
    pendingBar.sync(items);
  };
  if (hasActiveFilter) {
    stopWatch = effect(() => {
      const active = hasActiveFilter.value;
      if (active && opts.filterKey) void opts.filterKey.value;
      if (active && !real) void ensure().catch(() => undefined);
      untrack(() => syncPendingStrip(active));
    }, { lane: 'P0' });
    watchAc.signal.addEventListener('abort', () => { stopWatch?.(); stopWatch = null; }, { once: true });
  }
  if (opts.shell) {
    const onFilterBoxEv = (e: Event): void => {
      if (!real && (e.target as Element | null)?.closest?.('imp-filter-box')) {
        void ensure().catch(() => undefined);
        untrack(() => syncPendingStrip(true));
      }
    };
    opts.shell.addEventListener('imp-input', onFilterBoxEv, { signal: watchAc.signal, passive: true });
    opts.shell.addEventListener('imp-change', onFilterBoxEv, { signal: watchAc.signal, passive: true });
  }
  const fallbackFilters = createScopeFilterOps(opts, () => opts.getScopes?.() ?? []);
  return {
    provider: {
      id: PAGE_SEARCH_PROVIDER_ID,
      triggers: ['?'],
      pageSearch: true,
      query: (ctx) => real ? real.provider.query(ctx) : ensure().then((r) => (r ? r.provider.query(ctx) : [])),
    },
    tagProvider: {
      id: PAGE_TAGS_PROVIDER_ID,
      triggers: ['#'],
      query: (ctx) => real ? real.tagProvider.query(ctx) : ensure().then((r) => (r ? r.tagProvider.query(ctx) : [])),
    },
    open: openSig as ReadonlySignal<boolean>,
    activeActionId: activeSig as ReadonlySignal<string | null>,
    openFor: (req?: WorkbenchPageSearchRequest) => defer((r) => r.openFor(req)),
    toggle: (req?: WorkbenchPageSearchRequest) => defer((r) => r.toggle(req)),
    close: (rf) => { if (real) real.close(rf); else if (pending) ops.push((r) => r.close(rf)); },
    refresh: () => { if (real) real.refresh(); else if (pending) ops.push((r) => r.refresh()); },
    hasFilterController: (root) => (real ? real.hasFilterController(root) : fallbackFilters.hasFilterController(root)),
    hasActiveFilter: (root) => (real ? real.hasActiveFilter(root) : fallbackFilters.hasActiveFilter(root)),
    clearFilter: (root, clearOpts) => (real ? real.clearFilter(root, clearOpts) : fallbackFilters.clearFilter(root, clearOpts)),
  };
}

const SHELL_PEM_BLOCK_RE = /-----BEGIN [A-Z0-9 ]+-----[\s\S]*?-----END [A-Z0-9 ]+-----/g;
const SHELL_URL_CRED_RE = /([a-z][a-z0-9+.-]*:\/\/[^/\s:@]+:)[^@\s/]+(@)/gi;
const SHELL_QUERY_SECRET_RE = /([?&](?:token|auth|auth_token|access_token|refresh_token|id_token|api_key|apikey|key|secret|password|passwd|sig|signature|x-goog-signature|cap)=)[^&#\s]*/gi;
const SHELL_AUTH_HEADER_RE = /\b((?:authorization|proxy-authorization|x-api-key|x-goog-api-key|cookie|set-cookie)\s*[=:]\s*)(?:(?:Bearer|Basic|Digest|Token)\s+)?[^\s,;}\]]+/gi;
const SHELL_BEARER_RE = /\b(Bearer|Basic)\s+[A-Za-z0-9._~+/=-]{6,}/gi;
const SHELL_KV_SECRET_RE = /\b([a-z0-9_.-]*(?:api[_-]?key|auth[_-]?token|access[_-]?token|refresh[_-]?token|client[_-]?secret|private[_-]?key|password|passwd|secret|token))\s*([=:])\s*(?:"[^"]*"|'[^']*'|[^\s,;}\]]+)/gi;
const SHELL_PREFIXED_KEY_RE = /\b(?:(?:sk|pk|rk|ghp|gho|ghs|ghu|ghr|github_pat|glpat|xox[baprs])[-_][A-Za-z0-9_-]{7,}|AIza[A-Za-z0-9_-]{8,}|ya29\.[0-9A-Za-z_-]{16,}|AKIA[0-9A-Z]{16}|imp_(?:live|test|sess|tok|dev)_[A-Za-z0-9_-]{12,})\b/g;

/** Scrubs credentials, bearer tokens, prefixed API keys, PEM blocks, and secret query/KV values. */
export function scrubSecrets(raw: string): string {
  if (!raw) return '';
  return raw
    .replace(SHELL_PEM_BLOCK_RE, '[REDACTED_PRIVATE_KEY]')
    .replace(SHELL_URL_CRED_RE, '$1[REDACTED]$2')
    .replace(SHELL_QUERY_SECRET_RE, '$1[REDACTED]')
    .replace(SHELL_AUTH_HEADER_RE, '$1[REDACTED]')
    .replace(SHELL_BEARER_RE, '$1 [REDACTED]')
    .replace(SHELL_KV_SECRET_RE, '$1$2[REDACTED]')
    .replace(SHELL_PREFIXED_KEY_RE, '[REDACTED]');
}

export function findSettingField(snapshot: SettingsSnapshot, path: string): SettingFieldView | null {
  for (const sec of snapshot.sections) {
    if (sec.enabledField?.path === path) return sec.enabledField;
    for (const f of sec.fields) {
      if (f.path === path) return f;
    }
  }
  return null;
}

export function hasConfiguredFeedbackDestination(snapshot: SettingsSnapshot): boolean {
  const scriptVal = findSettingField(snapshot, 'ui.feedback.script')?.effectiveValue;
  if (typeof scriptVal === 'string' && scriptVal.trim().length > 0) return true;
  const chanVal = findSettingField(snapshot, 'ui.feedback.channel')?.effectiveValue;
  return typeof chanVal === 'string' && chanVal.trim().length > 0;
}

export function resolveFeedbackEnabled(
  snapshot: SettingsSnapshot | null,
  opts: {
    readonly pluginEnabled: boolean;
    readonly configEnabled?: boolean;
    readonly cachedDestination?: boolean;
  },
): boolean {
  if (!snapshot) {
    return Boolean(opts.cachedDestination) || ((opts.configEnabled ?? true) && opts.pluginEnabled);
  }
  if (hasConfiguredFeedbackDestination(snapshot)) return true;
  if (opts.configEnabled !== undefined) return opts.configEnabled && opts.pluginEnabled;
  const fbGroup = findSettingField(snapshot, 'plugins.feedback.enabled');
  if (fbGroup && fbGroup.effectiveValue === false) return false;
  return opts.pluginEnabled;
}

export interface ShellLogoColors {
  readonly fg: string;
  readonly bg: string;
  readonly accent: string;
}

export interface ShellLogoOverrides {
  readonly fg?: string | null;
  readonly bg?: string | null;
  readonly accent?: string | null;
}

const SHELL_LOGO_HEX_RE = /^#([0-9a-fA-F]{3}|[0-9a-fA-F]{6})$/;
const SHELL_LOGO_P3_RE = /^color\(\s*display-p3\s+([+-]?(?:\d+\.?\d*|\.\d+))\s+([+-]?(?:\d+\.?\d*|\.\d+))\s+([+-]?(?:\d+\.?\d*|\.\d+))\s*(?:\/\s*[^)]+)?\)$/i;
const SHELL_CTRL_RE = /[\u0000-\u001f\u007f]/;
const SHELL_LOGO_PNG_PATHS: ReadonlySet<string> = new Set([
  '/icon-192.png',
  '/icon-512.png',
  '/icon-512-maskable.png',
]);
function shellRgbHex(r: number, g: number, b: number): string {
  const h = (v: number): string => v.toString(16).padStart(2, '0');
  return `#${h(r)}${h(g)}${h(b)}`;
}
export const SHELL_LOGO_DEFAULT_FG = shellRgbHex(0xfa, 0xfa, 0xf9);
export const SHELL_LOGO_DEFAULT_BG = shellRgbHex(0x18, 0x18, 0x1b);
export const SHELL_LOGO_REV = 'r3';
const SHELL_LOGO_OVERRIDE_ATTRS = {
  fg: 'data-logo-override-fg',
  bg: 'data-logo-override-bg',
  accent: 'data-logo-override-accent',
} as const;

export function normalizeShellLogoHex(raw: string): string | null {
  if (typeof raw !== 'string' || SHELL_CTRL_RE.test(raw)) return null;
  const m = SHELL_LOGO_HEX_RE.exec(raw.replace(/^ +| +$/g, ''));
  if (!m) return null;
  const d = m[1]!.toLowerCase();
  return d.length === 3 ? `#${d[0]}${d[0]}${d[1]}${d[1]}${d[2]}${d[2]}` : `#${d}`;
}

export function shellThemeTokenToHex(raw: string | undefined): string | null {
  if (!raw) return null;
  const direct = normalizeShellLogoHex(raw);
  if (direct) return direct;
  const p3 = SHELL_LOGO_P3_RE.exec(raw.trim());
  if (!p3) return null;
  const toLin = (c: number): number => {
    const s = Math.min(1, Math.max(0, c));
    return s <= 0.04045 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
  };
  const toByte = (lin: number): string => {
    const c = Math.min(1, Math.max(0, lin));
    const s = c <= 0.0031308 ? 12.92 * c : 1.055 * (c ** (1 / 2.4)) - 0.055;
    return Math.round(Math.min(1, Math.max(0, s)) * 255).toString(16).padStart(2, '0');
  };
  const lr = toLin(Number(p3[1]));
  const lg = toLin(Number(p3[2]));
  const lb = toLin(Number(p3[3]));
  return `#${toByte(1.2249401 * lr - 0.2249404 * lg)}${toByte(-0.0420569 * lr + 1.0420571 * lg)}${toByte(-0.0196376 * lr - 0.0786361 * lg + 1.0982735 * lb)}`;
}

export function readShellLogoOverrides(d: Document): ShellLogoOverrides {
  const root = d.documentElement;
  const read = (attr: string): string | null => {
    if (!root || typeof root.getAttribute !== 'function') return null;
    const raw = root.getAttribute(attr);
    return raw ? normalizeShellLogoHex(raw) : null;
  };
  return {
    fg: read(SHELL_LOGO_OVERRIDE_ATTRS.fg),
    bg: read(SHELL_LOGO_OVERRIDE_ATTRS.bg),
    accent: read(SHELL_LOGO_OVERRIDE_ATTRS.accent),
  };
}

export function writeShellLogoOverrides(d: Document, ov: ShellLogoOverrides): ShellLogoOverrides {
  const norm: ShellLogoOverrides = {
    fg: ov.fg ? normalizeShellLogoHex(ov.fg) : null,
    bg: ov.bg ? normalizeShellLogoHex(ov.bg) : null,
    accent: ov.accent ? normalizeShellLogoHex(ov.accent) : null,
  };
  const root = d.documentElement;
  if (root && typeof root.setAttribute === 'function' && typeof root.removeAttribute === 'function') {
    for (const k of ['fg', 'bg', 'accent'] as const) {
      const v = norm[k];
      const attr = SHELL_LOGO_OVERRIDE_ATTRS[k];
      if (v) {
        if (root.getAttribute(attr) !== v) root.setAttribute(attr, v);
      } else if (root.getAttribute(attr) !== null) {
        root.removeAttribute(attr);
      }
    }
  }
  return norm;
}

function readMetaContent(d: Document, name: string): string {
  return typeof d.querySelector === 'function'
    ? (d.querySelector(`meta[name="${name}"]`)?.getAttribute('content')?.trim() ?? '')
    : '';
}

export function syncShellLogoLinks(
  d: Document,
  live: ShellLogoColors,
  stat: ShellLogoColors | null,
  createIfMissing: boolean,
): void {
  if (typeof d.querySelectorAll !== 'function') return;
  const liveKey = `${live.fg.slice(1)}-${live.bg.slice(1)}-${live.accent.slice(1)}-${SHELL_LOGO_REV}`;
  const staticKey = stat ? `${stat.fg.slice(1)}-${stat.bg.slice(1)}-${stat.accent.slice(1)}-${SHELL_LOGO_REV}` : null;
  const rawMeta = readMetaContent(d, 'imp-base-path');
  const prefix = rawMeta && rawMeta !== '/' && rawMeta.startsWith('/') && !rawMeta.includes('..')
    ? (rawMeta.endsWith('/') ? rawMeta.slice(0, -1) : rawMeta)
    : '';
  const setAttr = (el: Element, name: string, value: string): void => {
    if (el.getAttribute(name) !== value) el.setAttribute(name, value);
  };
  const liveSvgHref = `${prefix}/favicon.svg?v=${liveKey}`;
  let sawSvg = false;
  for (const link of d.querySelectorAll('link[rel="icon"]')) {
    const type = (link.getAttribute('type') ?? '').toLowerCase();
    const href = link.getAttribute('href') ?? '';
    const rawBase = href.split('?')[0] ?? '';
    const relPath = prefix && rawBase.startsWith(prefix) ? rawBase.slice(prefix.length) : rawBase;
    if (type === 'image/x-icon' || relPath === '/favicon.ico' || href.includes('favicon.ico')) {
      if (staticKey) setAttr(link, 'href', `${prefix}/favicon.ico?v=${staticKey}`);
    } else if (type === 'image/png' && SHELL_LOGO_PNG_PATHS.has(relPath)) {
      if (staticKey) setAttr(link, 'href', `${rawBase}?v=${staticKey}`);
    } else if (type === 'image/svg+xml' || relPath === '/favicon.svg' || staticKey !== null) {
      sawSvg = true;
      setAttr(link, 'type', 'image/svg+xml');
      setAttr(link, 'sizes', 'any');
      setAttr(link, 'href', liveSvgHref);
    }
  }
  if (!sawSvg && createIfMissing && d.head) {
    const link = d.createElement('link');
    link.setAttribute('rel', 'icon');
    link.setAttribute('type', 'image/svg+xml');
    link.setAttribute('sizes', 'any');
    link.setAttribute('href', liveSvgHref);
    d.head.append(link);
  }
  if (staticKey) {
    for (const link of d.querySelectorAll('link[rel="apple-touch-icon"]')) {
      setAttr(link, 'href', `${prefix}/apple-touch-icon.png?v=${staticKey}`);
    }
  }
  for (const img of d.querySelectorAll('img[data-imp-logo-mark]')) {
    setAttr(img, 'src', liveSvgHref);
  }
}

export function resolveShellThemeLogo(
  theme: Pick<ResolvedTheme, 'id' | 'scheme' | 'contrast' | 'colors'>,
  ov: ShellLogoOverrides = {},
): ShellLogoColors {
  const fallbackFg = theme.scheme === 'light' ? SHELL_LOGO_DEFAULT_BG : SHELL_LOGO_DEFAULT_FG;
  const fallbackBg = theme.scheme === 'light' ? SHELL_LOGO_DEFAULT_FG : SHELL_LOGO_DEFAULT_BG;
  const useDefault = theme.id === 'default' && theme.contrast === 'normal';
  const baseFg = useDefault ? fallbackFg : (shellThemeTokenToHex(theme.colors['--imp-fg']) ?? fallbackFg);
  const baseBg = useDefault ? fallbackBg : (shellThemeTokenToHex(theme.colors['--imp-bg']) ?? fallbackBg);
  const fg = (ov.fg && normalizeShellLogoHex(ov.fg)) || baseFg;
  const bg = (ov.bg && normalizeShellLogoHex(ov.bg)) || baseBg;
  return { fg, bg, accent: (ov.accent && normalizeShellLogoHex(ov.accent)) || fg };
}

export function attachShellThemeLogoSync(d: Document, signal?: AbortSignal): () => void {
  const sync = (resolved: ResolvedTheme): void => {
    syncShellLogoLinks(d, resolveShellThemeLogo(resolved, readShellLogoOverrides(d)), null, false);
  };
  sync(getResolvedTheme());
  const unsub = onThemeChange(sync);
  if (signal) {
    if (signal.aborted) unsub();
    else signal.addEventListener('abort', unsub, { once: true });
  }
  return unsub;
}

function resolveShellLogoOverride(field: SettingFieldView | null): string | null {
  if (!field || (field.source === 'default' && !field.modified && field.userValue == null)) return null;
  if (typeof field.effectiveValue === 'string') return normalizeShellLogoHex(field.effectiveValue);
  if (typeof field.userValue === 'string') return normalizeShellLogoHex(field.userValue);
  return null;
}

export function extractShellShortcutOverrides(snapshot: SettingsSnapshot): ShortcutOverrides {
  const bindings: Record<string, string> = Object.create(null) as Record<string, string>;
  for (const mapPath of ['ui.shortcuts.custom', 'ui.shortcuts.bindings']) {
    const val = findSettingField(snapshot, mapPath)?.effectiveValue;
    if (isRecord(val)) {
      for (const [cmd, chord] of Object.entries(val)) {
        if (typeof chord === 'string' && cmd.trim().length > 0) {
          bindings[cmd.trim()] = chord.trim();
        }
      }
    }
  }
  const pickBuiltin = (primary: string, legacy: string): string | undefined => {
    for (const p of [primary, legacy]) {
      const f = findSettingField(snapshot, p);
      if (f && f.source !== 'default' && f.source !== 'bundle' && typeof f.effectiveValue === 'string') {
        return f.effectiveValue.trim();
      }
    }
    return undefined;
  };
  const rawPreset = findSettingField(snapshot, 'ui.shortcuts.preset')?.effectiveValue;
  const trimmedPreset = trimStr(rawPreset);
  const preset = (KEYMAP_PRESET_IDS as readonly string[]).includes(trimmedPreset)
    ? (trimmedPreset as KeymapPresetId)
    : undefined;
  const focusOmni = pickBuiltin('ui.shortcuts.focus_omni', 'ui.shortcuts.toggle_omni');
  const openFeedback = pickBuiltin('ui.shortcuts.open_feedback', 'ui.shortcuts.toggle_feedback');
  const openSettings = pickBuiltin('ui.shortcuts.open_settings', 'ui.shortcuts.open_settings');
  const rawTo = findSettingField(snapshot, 'ui.shortcuts.chord_timeout_ms')?.effectiveValue;
  const chordTimeoutMs: number | 'none' | undefined = rawTo === 'none'
    ? 'none'
    : (typeof rawTo === 'number' && Number.isInteger(rawTo) && rawTo >= 100 && rawTo <= 15000 ? rawTo : undefined);
  const inactive = new Set((snapshot.inactiveShortcutOverrides ?? []).map((x) => x.plugin));
  const pfx = `${PLUGIN_SHORTCUTS_SECTION_ID}.`;
  const plugins: Record<string, Readonly<Record<string, ShortcutOverrideValue>>> = Object.create(null) as Record<string, Readonly<Record<string, ShortcutOverrideValue>>>;
  let hasPlugins = false;
  for (const sec of snapshot.sections) {
    for (const f of sec.fields) {
      if (!f.path.startsWith(pfx) || !isRecord(f.effectiveValue)) continue;
      const pname = f.path.slice(pfx.length);
      if (!pname || pname.includes('.') || inactive.has(pname) || isProtoKey(pname)) continue;
      const tbl: Record<string, ShortcutOverrideValue> = Object.create(null) as Record<string, ShortcutOverrideValue>;
      let any = false;
      for (const [cmd, v] of Object.entries(f.effectiveValue)) {
        if (!isProtoKey(cmd) && parseShortcutOverrideEntries(v) !== null) {
          tbl[cmd] = v as ShortcutOverrideValue;
          any = true;
        }
      }
      if (any) { plugins[pname] = Object.freeze(tbl); hasPlugins = true; }
    }
  }
  return Object.freeze({
    ...(preset !== undefined ? { preset } : {}),
    ...(chordTimeoutMs !== undefined ? { chordTimeoutMs } : {}),
    ...(focusOmni !== undefined ? { focusOmni } : {}),
    ...(openFeedback !== undefined ? { openFeedback } : {}),
    ...(openSettings !== undefined ? { openSettings } : {}),
    bindings: Object.freeze(bindings),
    ...(hasPlugins ? { plugins: Object.freeze(plugins) } : {}),
  });
}

export function applyShellSnapshotEffects(
  snapshot: SettingsSnapshot,
  hooks: {
    readonly doc?: Document;
    readonly initialHydrate: boolean;
    readonly changedPaths?: readonly string[];
    readonly applyShortcuts: (overrides: ShortcutOverrides) => void;
    readonly setPendingRestart: (keys: readonly string[]) => void;
    readonly setFeedbackEnabled: (enabled: boolean) => void;
    readonly setFeedbackIncludeScreenshot: (include: boolean) => void;
    readonly setDraftLimit: (limit: number) => void;
  },
  skipPath?: (path: string) => boolean,
): void {
  if (!skipPath && loadedSettingsModule) {
    loadedSettingsModule.applyLiveSnapshotEffects(snapshot, hooks);
    return;
  }
  const touched = new Set(hooks.changedPaths ?? []);
  const shouldApply = (field: SettingFieldView | null): field is SettingFieldView => {
    if (!field || skipPath?.(field.path)) return false;
    if (touched.has(field.path)) return true;
    if (!hooks.initialHydrate) return true;
    return field.source !== 'default' && field.source !== 'bundle';
  };
  const themeField = findSettingField(snapshot, 'ui.theme');
  if (shouldApply(themeField) && typeof themeField.effectiveValue === 'string') {
    try { setTheme({ theme: themeField.effectiveValue }); } catch { /* ignore unknown custom theme */ }
  }
  const prefs: { colorScheme?: ColorSchemePref; contrast?: ContrastPref; density?: number } = {};
  const schemeField = findSettingField(snapshot, 'ui.color_scheme');
  if (shouldApply(schemeField) && (schemeField.effectiveValue === 'system' || schemeField.effectiveValue === 'light' || schemeField.effectiveValue === 'dark')) {
    prefs.colorScheme = schemeField.effectiveValue;
  }
  const contrastField = findSettingField(snapshot, 'ui.contrast');
  if (shouldApply(contrastField) && (contrastField.effectiveValue === 'system' || contrastField.effectiveValue === 'normal' || contrastField.effectiveValue === 'more')) {
    prefs.contrast = contrastField.effectiveValue;
  }
  const densityField = findSettingField(snapshot, 'ui.density');
  if (shouldApply(densityField) && (densityField.effectiveValue === 'compact' || densityField.effectiveValue === 'default' || densityField.effectiveValue === 'comfortable')) {
    prefs.density = DENSITY_PRESETS[densityField.effectiveValue as DensityPreset];
  }
  if (prefs.colorScheme !== undefined || prefs.contrast !== undefined || prefs.density !== undefined) {
    setUserPrefs(prefs);
  }
  const logoFg = findSettingField(snapshot, 'ui.logo_fg');
  const logoBg = findSettingField(snapshot, 'ui.logo_bg');
  const logoAccent = findSettingField(snapshot, 'ui.logo_accent');
  const logoDoc = hooks.doc ?? (typeof document !== 'undefined' ? document : undefined);
  if (logoDoc && (logoFg || logoBg || logoAccent)) {
    const norm = writeShellLogoOverrides(logoDoc, {
      fg: resolveShellLogoOverride(logoFg),
      bg: resolveShellLogoOverride(logoBg),
      accent: resolveShellLogoOverride(logoAccent),
    });
    const live = resolveShellThemeLogo(getResolvedTheme(), norm);
    const statFg = norm.fg ?? SHELL_LOGO_DEFAULT_FG;
    const stat: ShellLogoColors = {
      fg: statFg,
      bg: norm.bg ?? SHELL_LOGO_DEFAULT_BG,
      accent: norm.accent ?? statFg,
    };
    syncShellLogoLinks(logoDoc, live, stat, true);
  }
  hooks.applyShortcuts(extractShellShortcutOverrides(snapshot));
  hooks.setPendingRestart(snapshot.pendingRestartKeys);
  const fbGroup = findSettingField(snapshot, 'plugins.feedback.enabled');
  const hasDestination = hasConfiguredFeedbackDestination(snapshot);
  if (fbGroup && typeof fbGroup.effectiveValue === 'boolean') {
    hooks.setFeedbackEnabled(fbGroup.effectiveValue || hasDestination);
  } else if (hasDestination) {
    hooks.setFeedbackEnabled(true);
  }
  const fbShot = findSettingField(snapshot, 'plugins.workbench.feedback_include_screenshot');
  if (fbShot && typeof fbShot.effectiveValue === 'boolean') {
    hooks.setFeedbackIncludeScreenshot(fbShot.effectiveValue);
  }
  const draftLimit = findSettingField(snapshot, 'plugins.workbench.draft_limit');
  if (draftLimit && typeof draftLimit.effectiveValue === 'number' && Number.isFinite(draftLimit.effectiveValue)) {
    hooks.setDraftLimit(draftLimit.effectiveValue);
  }
}

function createInlineHttpDeviceAuthApi(client: ImpClient): WorkbenchDeviceAuthApi {
  let api: Promise<WorkbenchDeviceAuthApi> | null = null;
  const get = (): Promise<WorkbenchDeviceAuthApi> =>
    (api ??= loadSettingsModule().then(
      (m) => m.createHttpDeviceAuthApi(client),
      (err: unknown) => { api = null; throw err; },
    ));
  return {
    getHello: async (sig) => (await get()).getHello(sig),
    listDevices: async (sig) => (await get()).listDevices(sig),
    startPairing: async (req, sig) => (await get()).startPairing(req, sig),
    revokeDevice: async (id, sig) => (await get()).revokeDevice(id, sig),
  };
}

/** Transient URL parameter carrying the single-reload VERSION_MISS loop guard (zero localStorage). */
export const SW_VERSION_MISS_PARAM = '_imp_vmiss';
const SW_VERSION_ID_RE = /^[A-Za-z0-9._-]{1,96}$/;

/** Minimum hover/focus/highlight dwell before firing low-priority nav-chunk intent prefetch. */
export const NAV_INTENT_DWELL_MS = 80;
const EXPENSIVE_NAV_EFFECTIVE_TYPES: ReadonlySet<string> = new Set(['slow-2g', '2g', '3g']);

export interface NavChunkPrefetchConnection {
  readonly saveData?: boolean;
  readonly effectiveType?: string;
  readonly type?: string;
}

export interface NavChunkPrefetchEnv extends PrefetchNetworkEnv {
  readonly authRequired?: boolean;
  readonly signedOut?: boolean;
  readonly aborted?: boolean;
  readonly connection?: NavChunkPrefetchConnection | null;
}

/** Returns true when ambient network, visibility, and auth gates allow speculative nav-chunk prefetch. */
export function canPrefetchNavChunk(env: NavChunkPrefetchEnv = {}): boolean {
  if (env.aborted || env.signedOut || env.authRequired) return false;
  if (!canPrefetchRecentAttachments(env)) return false;
  const conn = env.connection ?? env.navigator?.connection ?? null;
  if (conn) {
    if (conn.saveData === true || conn.type === 'none') return false;
    const eff = conn.effectiveType?.trim().toLowerCase() ?? '';
    if (eff && EXPENSIVE_NAV_EFFECTIVE_TYPES.has(eff)) return false;
  }
  return true;
}

export interface IdleWarmTargetInput {
  readonly activeView: string;
  readonly activeChannel: string;
  readonly mruRouteKey?: string | null | undefined;
  readonly topUnreadChannel?: string | null | undefined;
  readonly topNeedsYouUrl?: string | null | undefined;
  readonly storeId?: string | undefined;
}

/** Selects at most 3 post-boot idleWarm keys: MRU secondary route, top unread channel, top needs_you item. */
export function selectIdleWarmTargets(i: IdleWarmTargetInput): string[] {
  const out: string[] = [];
  const add = (k: string): void => { if (k && !out.includes(k) && out.length < 3) out.push(k); };
  const mru = i.mruRouteKey?.trim() ?? '';
  if (mru && mru !== `view:${i.activeView.trim().toLowerCase()}`) add(mru);
  const ch = i.topUnreadChannel?.trim().toLowerCase() ?? '';
  if (ch && ch !== (i.activeChannel.trim().toLowerCase() || 'main')) add(resolveChannelHeadUrl(ch, i.storeId));
  const ny = i.topNeedsYouUrl?.trim() ?? '';
  if (/^\/api\/(?!\/)[^\s\\]+$/.test(ny) && !/\/(log|sign)-?out(\/|\?|$)/i.test(ny)) add(ny);
  return out;
}

export interface VersionMissReloadGuard {
  claim(uiVersion: string, currentHref: string): string | null;
  hasSeen(uiVersion: string): boolean;
}

/** Strips incoming `_imp_vmiss=<uiVersion>` into a URL + in-memory single-reload guard (zero localStorage). */
export function createVersionMissReloadGuard(opts: {
  readonly initialHref?: string;
  readonly replaceUrl?: (cleanRelativeUrl: string) => void;
} = {}): VersionMissReloadGuard {
  const seen = new Set<string>();
  const startHref = opts.initialHref?.trim() ?? '';
  if (startHref) {
    try {
      const parsed = new URL(startHref, 'https://imp.invalid');
      const raw = parsed.searchParams.get(SW_VERSION_MISS_PARAM)?.trim() ?? '';
      if (raw) {
        if (SW_VERSION_ID_RE.test(raw)) seen.add(raw);
        parsed.searchParams.delete(SW_VERSION_MISS_PARAM);
        opts.replaceUrl?.(`${parsed.pathname}${parsed.search}${parsed.hash}`);
      }
    } catch {
      // Ignore malformed href.
    }
  }
  return {
    hasSeen(uiVersion: string): boolean {
      const v = uiVersion.trim();
      return Boolean(v) && seen.has(v);
    },
    claim(uiVersion: string, currentHref: string): string | null {
      const v = uiVersion.trim();
      if (!SW_VERSION_ID_RE.test(v) || seen.has(v)) return null;
      seen.add(v);
      try {
        const next = new URL(currentHref || '/', 'https://imp.invalid');
        next.searchParams.set(SW_VERSION_MISS_PARAM, v);
        return next.origin === 'https://imp.invalid'
          ? `${next.pathname}${next.search}${next.hash}`
          : next.href;
      } catch {
        return null;
      }
    },
  };
}

const HEX16_RE = /^[0-9a-f]{16}$/;

/**
 * Returns true when both IDs are 16-hex composite `<non_css_8hex><css_8hex>` fingerprints whose
 * non-CSS prefix is identical and only the CSS suffix changed.
 */
export function isCssOnlyBuildChange(loadedBuildId: string, serverBuildId: string): boolean {
  return (
    HEX16_RE.test(loadedBuildId) &&
    HEX16_RE.test(serverBuildId) &&
    loadedBuildId.slice(0, 8) === serverBuildId.slice(0, 8) &&
    loadedBuildId.slice(8, 16) !== serverBuildId.slice(8, 16)
  );
}

/**
 * Coordinates live UI update handling on server/SW `ui_build_id` changes without automatic
 * full-page reloads:
 * 1. Silent in-place stylesheet `<link>` swap on `cssOnly` updates (zero reload, zero toast).
 * 2. Persistent, dismissible `"Update available"` prompt + topbar update-ready indicator on
 *    non-CSS updates (whether idle or busy, even when `[ui].hot_reload = true`).
 * 3. Sticky per-build dismissal in memory and `sessionStorage` (`DISMISSED_UPDATE_STORAGE_KEY`)
 *    that keeps the topbar indicator active and re-prompts only on a newer `ui_build_id`.
 * 4. Automatic rollback cleanup when the server reverts to the loaded build, offline suppression,
 *    and throttled `/api/version` checks on foreground resume.
 */
export function createHotReloadController(opts: HotReloadControllerOptions): HotReloadController {
  let currentBuildId = opts.loadedBuildId.trim();
  let latched = opts.hasExplicitLoadedId && currentBuildId.length > 0;
  let reloading = false;
  let resumeInflight = false;
  let lastResumeCheckMs = 0;
  let serverPendingBuildId: string | null = null;
  let promptedBuildId: string | null = null;
  const dismissedInMem = new Set<string>();
  const nowFn = opts.now ?? (() => Date.now());
  const dismissedKey = opts.storageKey?.trim() || DISMISSED_UPDATE_STORAGE_KEY;

  const isBuildDismissed = (buildId: string): boolean =>
    dismissedInMem.has(buildId) || readStorageKey(opts.storage, dismissedKey) === buildId;

  const clearPrompt = (): void => {
    if (promptedBuildId !== null) {
      promptedBuildId = null;
      opts.onClearUpdatePrompt?.();
    }
  };

  if (latched && readStorageKey(opts.storage, dismissedKey) === currentBuildId) {
    removeStorageKey(opts.storage, dismissedKey);
  }

  const surfaceUpdate = (buildId: string, fromServer: boolean): HotReloadOutcome => {
    if (opts.isOffline?.()) {
      clearPrompt();
      return 'noop';
    }
    if (!fromServer && serverPendingBuildId !== null) {
      if (buildId === 'sw-waiting') {
        return isBuildDismissed(serverPendingBuildId) ? 'dismissed' : 'prompted';
      }
      if (buildId !== serverPendingBuildId) {
        return 'noop';
      }
    }
    if (fromServer) serverPendingBuildId = buildId;
    opts.updateAvailable.value = buildId;
    if (isBuildDismissed(buildId)) {
      if (promptedBuildId !== null && promptedBuildId !== buildId) clearPrompt();
      return 'dismissed';
    }
    if (promptedBuildId !== buildId) {
      promptedBuildId = buildId;
      opts.onPromptUpdate?.(buildId);
    }
    return 'prompted';
  };

  const handleServerBuild = (
    rawServerBuildId: string,
    info?: HotReloadServerChangeInfo,
  ): HotReloadOutcome => {
    const serverBuildId = rawServerBuildId.trim();
    if (!serverBuildId || reloading) return 'noop';
    if (!latched) {
      currentBuildId = serverBuildId;
      latched = true;
      if (readStorageKey(opts.storage, dismissedKey) === currentBuildId) {
        removeStorageKey(opts.storage, dismissedKey);
      }
      return 'noop';
    }
    if (serverBuildId === currentBuildId) {
      if (readStorageKey(opts.storage, dismissedKey) === currentBuildId) {
        removeStorageKey(opts.storage, dismissedKey);
      }
      if (serverPendingBuildId !== null && opts.updateAvailable.peek() === serverPendingBuildId) {
        opts.updateAvailable.value = null;
        clearPrompt();
      } else if (promptedBuildId !== null && promptedBuildId === serverPendingBuildId) {
        clearPrompt();
      }
      serverPendingBuildId = null;
      return 'noop';
    }
    if (opts.isOffline?.()) {
      clearPrompt();
      return 'noop';
    }
    const cssOnly = info?.cssOnly ?? isCssOnlyBuildChange(currentBuildId, serverBuildId);
    if (cssOnly && opts.updateAvailable.peek() === null) {
      opts.swapStylesheets(info?.cssBuildId?.trim() || serverBuildId);
      currentBuildId = serverBuildId;
      return 'css_swapped';
    }
    opts.onServerBuild?.(serverBuildId);
    return surfaceUpdate(serverBuildId, true);
  };

  const notifyStagedUpdate = (rawBuildId: string): HotReloadOutcome => {
    const buildId = rawBuildId.trim();
    if (!buildId || reloading) return 'noop';
    if (latched && buildId === currentBuildId) return 'noop';
    if (latched && isCssOnlyBuildChange(currentBuildId, buildId) && opts.updateAvailable.peek() === null) {
      if (opts.isOffline?.()) return 'noop';
      opts.swapStylesheets(buildId);
      currentBuildId = buildId;
      return 'css_swapped';
    }
    return surfaceUpdate(buildId, false);
  };

  const dismissUpdate = (rawBuildId?: string): void => {
    const target = (rawBuildId ?? promptedBuildId ?? opts.updateAvailable.peek() ?? '').trim();
    if (!target) return;
    dismissedInMem.add(target);
    writeStorageKey(opts.storage, dismissedKey, target);
    if (promptedBuildId === target) {
      promptedBuildId = null;
      opts.onClearUpdatePrompt?.();
    }
  };

  const handleOffline = (): void => {
    clearPrompt();
  };

  const manualReload = async (): Promise<void> => {
    if (reloading) return;
    reloading = true;
    clearPrompt();
    opts.flushDraft();
    let res: boolean | void = undefined;
    try {
      res = await opts.performReload();
    } finally {
      if (res === false || opts.isOffline?.()) reloading = false;
    }
  };

  const checkVersionOnResume = async (force = false): Promise<HotReloadOutcome> => {
    if (reloading || resumeInflight || !opts.fetchVersion || opts.isOffline?.()) return 'noop';
    const t = nowFn();
    if (!force && t - lastResumeCheckMs < RESUME_VERSION_CHECK_MIN_MS) return 'noop';
    lastResumeCheckMs = t;
    resumeInflight = true;
    try {
      const ver = await opts.fetchVersion();
      if (!ver || !ver.uiBuildId || opts.isOffline?.()) return 'noop';
      return handleServerBuild(
        ver.uiBuildId,
        ver.cssBuildId ? { cssBuildId: ver.cssBuildId } : undefined,
      );
    } catch {
      return 'noop';
    } finally {
      resumeInflight = false;
    }
  };

  return {
    loadedBuildId: () => currentBuildId,
    handleServerBuild,
    notifyStagedUpdate,
    dismissUpdate,
    handleOffline,
    manualReload,
    checkVersionOnResume,
  };
}

export function createMemoryUrlDriver(initialSearch = ''): WorkbenchUrlDriver {
  let current = new URLSearchParams(initialSearch.startsWith('?') ? initialSearch.slice(1) : initialSearch);
  const stack: string[] = [current.toString()];
  let idx = 0;
  const listeners = new Set<() => void>();
  return {
    read: () => new URLSearchParams(current),
    write(params, mode) {
      current = new URLSearchParams(params);
      const s = current.toString();
      if (mode === 'push') {
        stack.splice(idx + 1);
        stack.push(s);
        idx = stack.length - 1;
      } else {
        stack[idx] = s;
      }
    },
    subscribe(onPop, sig) {
      listeners.add(onPop);
      sig.addEventListener('abort', () => listeners.delete(onPop), { once: true });
    },
    href: () => {
      const qs = current.toString();
      return `http://localhost/${qs ? `?${qs}` : ''}`;
    },
  };
}

function createPassiveSyncTransport(
  isOffline: () => boolean,
  bindStatus: (emit: ((state: 'live' | 'offline') => void) | null) => void,
): FrameSyncTransport {
  const statusSubs = new Set<(state: 'live' | 'offline') => void>();
  const fanStatus = (next: 'live' | 'offline'): void => {
    for (const fn of [...statusSubs]) fn(next);
  };
  const emptyRead = (q: TransportReadQuery): FrameTransportReadResult => {
    if (q.kind === 'table' || q.kind === 'table_get') {
      return { kind: 'table', items: [], totalExact: 0, hasMore: false, nextCursor: null, asOfSeq: 0 };
    }
    if (q.kind === 'node') return { kind: 'node', node: null, asOfSeq: 0 };
    if (q.kind === 'edges') return { kind: 'edges', edges: [], asOfSeq: 0 };
    if (q.kind === 'tag_counts') return { kind: 'tag_counts', counts: {}, asOfSeq: 0 };
    if (q.kind === 'sync_meta') {
      return { kind: 'sync_meta', storeUid: '', schemaVersion: 1, asOfSeq: 0, eventsFloorSeq: 0 };
    }
    if (q.kind === 'snapshot') {
      return {
        kind: 'snapshot',
        storeUid: '',
        schemaVersion: 1,
        asOfSeq: 0,
        eventsFloorSeq: 0,
        results: q.reads.map(emptyRead),
      };
    }
    return { kind: 'nodes', items: [], totalExact: 0, hasMore: false, nextCursor: null, asOfSeq: 0 };
  };
  return {
    connect(cursor, onEvent, sig) {
      if (sig.aborted) return;
      const emit = (next: 'live' | 'offline'): void => {
        if (!sig.aborted) onEvent({ kind: 'status', state: next });
      };
      if (statusSubs.size === 0) bindStatus(fanStatus);
      statusSubs.add(emit);
      sig.addEventListener('abort', () => {
        statusSubs.delete(emit);
        if (statusSubs.size === 0) bindStatus(null);
      }, { once: true });
      if (isOffline()) {
        onEvent({ kind: 'status', state: 'offline' });
      } else {
        onEvent({
          kind: 'hello',
          storeId: cursor.storeId,
          storeUid: cursor.storeUid ?? '',
          headSeq: cursor.sinceSeq,
          eventsFloorSeq: 0,
          schemaVersion: cursor.schemaVersion ?? 1,
        });
      }
    },
    read: async <Q extends TransportReadQuery>(_sid: string, q: Q): Promise<ReadResultFor<Q>> =>
      emptyRead(q) as ReadResultFor<Q>,
    commit: async () => ({ ok: true, headSeq: 0 }),
    probeOp: async () => ({ status: 'not_found', committed: false, notFound: true }),
  };
}

function resolveUiAssetBase(doc: Document, fallbackBase = ''): string {
  const href = doc.querySelector('link[data-imp-ui-bundle]')?.getAttribute('href')?.trim() ?? '';
  const m = /^(.*)\/assets\/[0-9a-f]{16}\//.exec(href);
  return (m ? (m[1] ?? '') : fallbackBase).replace(/\/+$/, '');
}

function resolveAnnotatorCssUrl(doc: Document, explicit?: string, assetBase = ''): string {
  if (explicit !== undefined) return explicit;
  const hash = readMetaContent(doc, 'imp-asset-manifest');
  return HEX16_RE.test(hash) ? `${assetBase}/assets/${hash}/ui/components/canvas_annotator.css` : '';
}

const GENERIC_HUMAN_AUTHORS: ReadonlySet<string> = new Set([
  '',
  'human',
  'owner',
  'local',
  'user',
  'you',
]);

function resolveViewerAuthorFallback(viewerUserName?: string): string {
  const trimmed = trimStr(viewerUserName);
  if (!trimmed || /^(?:agent|role|system|store|node):/i.test(trimmed)) return 'user';
  const noPrefix = trimmed.replace(/^human:/i, '').trim().replace(/^@+/, '').trim();
  const handle = (noPrefix.includes('@') ? (noPrefix.split('@')[0] ?? '') : noPrefix).trim();
  return !handle || GENERIC_HUMAN_AUTHORS.has(handle.toLowerCase()) ? 'user' : handle;
}

function resolveFeedMessageAuthor(rawAuthor: string, viewerUserName?: string): {
  readonly author: string;
  readonly isGenericHuman: boolean;
} {
  const fallback = resolveViewerAuthorFallback(viewerUserName);
  const trimmed = rawAuthor.trim();
  if (!trimmed) return { author: fallback, isGenericHuman: true };
  if (/^(?:agent|system|store):/i.test(trimmed)) {
    const idx = trimmed.indexOf(':');
    const stripped = trimmed.slice(idx + 1).trim();
    return {
      author: stripped || trimmed.slice(0, idx).toLowerCase(),
      isGenericHuman: false,
    };
  }
  if (/^human:/i.test(trimmed)) {
    const handle = trimmed.replace(/^human:/i, '').trim().replace(/^@+/, '').trim();
    const generic = !handle || GENERIC_HUMAN_AUTHORS.has(handle.toLowerCase());
    return { author: generic ? fallback : handle, isGenericHuman: generic };
  }
  const generic = GENERIC_HUMAN_AUTHORS.has(trimmed.toLowerCase());
  return { author: generic ? fallback : trimmed, isGenericHuman: generic };
}

const genericHumanFeedMessages = new WeakSet<FeedMessageItem>();

function parseAgentMention(n: unknown): MentionCandidate | null {
  if (!isRecord(n) || n['deleted'] === true) return null;
  const body = isRecord(n['body']) ? n['body'] : {};
  const meta = isRecord(body['meta']) ? body['meta'] : {};
  const spec = isRecord(body['spec']) ? body['spec'] : {};
  const tags = Array.isArray(n['tags']) ? n['tags'].filter((t): t is string => typeof t === 'string') : [];
  if ((typeof n['id'] === 'string' && n['id'].startsWith('human:')) || tags.includes('human')) return null;
  const rawId =
    (typeof n['id'] === 'string' && n['id'])
    || (typeof body['name'] === 'string' ? body['name'] : '');
  const id = rawId.trim().replace(/^(?:@+|agent:|human:)+/i, '').trim();
  if (!id) return null;
  const roleTag = tags.find((t) => t.startsWith('role:'))?.slice(5) ?? '';
  const role = (
    (typeof body['role'] === 'string' && body['role'])
    || (typeof meta['role'] === 'string' && meta['role'])
    || (typeof spec['role'] === 'string' && spec['role'])
    || roleTag
  ).trim();
  const status = (
    (typeof body['status'] === 'string' && body['status'])
    || (typeof meta['status'] === 'string' ? meta['status'] : '')
  ).trim();
  const offline = Boolean(body['offline'])
    || Boolean(meta['offline'])
    || Boolean(meta['manually_stopped'])
    || status === 'offline'
    || status === 'stopped'
    || tags.includes('offline')
    || tags.includes('stopped');
  const storeId = trimStr(n['store_id']);
  const controller = trimStr(body['controller']) || trimStr(meta['controller']);
  const readOnly = body['mode'] === 'ro' || meta['mode'] === 'ro' || tags.includes('mode:ro');
  return {
    id,
    kind: 'agent',
    online: !offline,
    ...(role ? { role } : {}),
    ...(status ? { status } : {}),
    ...(storeId ? { storeId } : {}),
    ...(controller ? { controller } : {}),
    ...(readOnly ? { readOnly: true } : {}),
  };
}

function parseHumanMention(n: unknown): MentionCandidate | null {
  if (!isRecord(n) || n['deleted'] === true) return null;
  const body = isRecord(n['body']) ? n['body'] : {};
  const tags = Array.isArray(n['tags']) ? n['tags'].filter((t): t is string => typeof t === 'string') : [];
  const rawId = typeof n['id'] === 'string' ? n['id'] : '';
  if (!rawId.startsWith('human:') && !tags.includes('human')) return null;
  const id = rawId.trim().replace(/^(?:@+|human:)+/i, '').trim();
  if (!id || id === 'owner') return null;
  const displayName = trimStr(body['display_name']) || trimStr(body['name']);
  const role = (
    (typeof body['role'] === 'string' && body['role'])
    || tags.find((t) => t.startsWith('role:'))?.slice(5)
    || ''
  ).trim();
  const status = trimStr(body['status']);
  const offline = Boolean(body['offline']) || status === 'offline' || tags.includes('offline');
  const storeId = trimStr(n['store_id']);
  return {
    id,
    kind: 'human',
    online: !offline,
    ...(displayName ? { displayName } : {}),
    ...(role ? { role } : {}),
    ...(status ? { status } : {}),
    ...(storeId ? { storeId } : {}),
  };
}

function withRoleMentions(rawAgents: readonly MentionCandidate[]): readonly MentionCandidate[] {
  const dedupedAgents = normalizeMentionCandidates(rawAgents);
  const roleMentions: MentionCandidate[] = [];
  for (const a of dedupedAgents) {
    if (a.kind === 'agent' && a.role) {
      roleMentions.push({
        id: `role:${a.role.toLowerCase()}`,
        kind: 'role',
        role: a.role.toLowerCase(),
        online: a.online !== false,
        ...(a.storeId ? { storeId: a.storeId } : {}),
      });
    }
  }
  return normalizeMentionCandidates([...dedupedAgents, ...roleMentions]);
}

function compareFeedMessages(a: FeedMessageItem, b: FeedMessageItem): number {
  return (a.createdMs - b.createdMs) || (a.id < b.id ? -1 : a.id > b.id ? 1 : 0);
}

/**
 * Parses a raw Store message node into a normalized solo-fallback feed item,
 * resolving agent/system/store/human attribution and viewer fallback handles.
 */
export function parseFeedMessage(raw: unknown, viewerUserName?: string): FeedMessageItem | null {
  if (!isRecord(raw) || typeof raw['id'] !== 'string') return null;
  const body = isRecord(raw['body']) ? raw['body'] : raw;
  const text =
    (typeof body['body'] === 'string' && body['body']) ||
    (typeof body['text'] === 'string' && body['text']) ||
    (typeof body['content'] === 'string' && body['content']) ||
    '';
  if (!text.trim()) return null;
  const replyTo =
    (typeof body['reply_to'] === 'string' && body['reply_to']) ||
    (typeof body['parent_id'] === 'string' && body['parent_id']) ||
    '';
  const threadId =
    (typeof body['thread_id'] === 'string' && body['thread_id']) ||
    replyTo ||
    '';
  const rawAuthor = trimStr(body['from']) || trimStr(body['author']) || trimStr(raw['created_by']) || trimStr(raw['owner']) || 'user';
  const createdMs =
    typeof raw['created_at'] === 'number'
      ? raw['created_at']
      : typeof body['created_at'] === 'number'
        ? body['created_at']
        : typeof body['created_ms'] === 'number'
          ? body['created_ms']
          : (typeof raw['updated_at'] === 'number' ? raw['updated_at'] : 0);
  const resolved = resolveFeedMessageAuthor(rawAuthor, viewerUserName);
  const streaming = body['streaming'] === true || body['status'] === 'streaming';
  const item: FeedMessageItem = Object.freeze({
    id: raw['id'],
    threadId,
    replyTo,
    author: resolved.author,
    body: text,
    createdMs,
    ...(streaming ? { streaming: true } : {}),
  });
  if (resolved.isGenericHuman) genericHumanFeedMessages.add(item);
  return item;
}

/** Minimal Store node inspected by shell-level live agent-mention updates. */
export interface ShellUnreadNodeInput {
  readonly id: string;
  readonly tags: readonly string[];
  readonly body: unknown;
  readonly owner?: string;
  readonly version?: number;
  readonly deleted?: boolean;
}

const httpBackendClients = new WeakMap<object, ImpClient>();

const hasStaticOrGlobalDirectStore = (doc?: Document | null): boolean =>
  Boolean((globalThis as Record<string, unknown>)['__impDirectStoreConfig'])
  || Boolean(doc && readMetaContent(doc, 'imp-static-shell') === '1');

export function createHttpWorkbenchBackend(
  clientOrFetch?: ImpClient | typeof fetch,
  directStoreInput?: DirectStoreInput | boolean | Promise<DirectStoreBinding | null>,
): WorkbenchBackend {
  const client: ImpClient = typeof clientOrFetch === 'function'
    ? createImpClient({ fetch: clientOrFetch })
    : (clientOrFetch ?? getDefaultImpClient());
  const fetchImpl = client.fetch.bind(client);
  const deviceAuth = createInlineHttpDeviceAuthApi(client);
  httpBackendClients.set(deviceAuth.getHello, client);
  const dsReady = async () => {
    if (directStoreInput === false) return null;
    const isStatic = typeof document !== 'undefined' && readMetaContent(document, 'imp-static-shell') === '1';
    if (!directStoreInput && !isStatic && !hasStaticOrGlobalDirectStore(typeof document !== 'undefined' ? document : null)) {
      return null;
    }
    const m = await loadDirectStoreModule();
    const isPromise = directStoreInput !== undefined && typeof (directStoreInput as Promise<unknown>).then === 'function';
    const b = isPromise
      ? await (directStoreInput as Promise<DirectStoreBinding | null>)
      : await m.resolveDirectStoreBinding(
          client,
          directStoreInput === undefined
            ? { probe: isStatic, basePath: client.baseUrl }
            : directStoreInput === true
              ? { probe: true, basePath: client.baseUrl }
              : (directStoreInput as DirectStoreInput),
        );
    return b ? { m, b } : null;
  };
  const JSON_CT = 'application/json';
  const readObj = async (res: Response): Promise<Record<string, unknown>> => {
    const j: unknown = await res.json().catch(() => ({}));
    return isRecord(j) ? j : {};
  };
  const isSnap = (j: unknown): j is SettingsSnapshot => isRecord(j) && isRecord(j['file']) && Array.isArray(j['sections']);
  const toSnap = (j: unknown): SettingsSnapshot => {
    if (isSnap(j)) return j;
    throw new Error('Settings unavailable.');
  };
  const getSettingsJson = async (url: string, noCache = true): Promise<unknown> => {
    const res = await fetchImpl(url, {
      method: 'GET',
      ...(noCache ? { cache: 'no-cache' as const } : {}),
      headers: { accept: JSON_CT },
    });
    const j: unknown = await res.json().catch(() => ({}));
    if (!res.ok) {
      const err = new Error(isRecord(j) && typeof j['error'] === 'string' ? j['error'] : `HTTP ${res.status}`);
      throw noCache ? Object.assign(err, { status: res.status }) : err;
    }
    return j;
  };
  const postIdem = async <T>(
    url: string,
    opId: string,
    body: unknown,
    pending: string,
    fail: (s: number) => string,
    onOk: (obj: Record<string, unknown>, meta: { seq?: number; deduped?: boolean }) => T,
    sig?: AbortSignal,
    seqOf: (obj: Record<string, unknown>) => unknown = (o) => o['seq'],
    extraHeaders?: Record<string, string>,
  ) => {
    try {
      const res = await fetchImpl(url, {
        method: 'POST',
        headers: { 'content-type': JSON_CT, 'idempotency-key': opId, ...extraHeaders },
        body: JSON.stringify(body),
        ...(sig ? { signal: sig } : {}),
      });
      const obj = await readObj(res);
      const retryAfterMs = parseRetryAfterMs(res.headers.get('retry-after'));
      const ra = retryAfterMs !== undefined ? { retryAfterMs } : {};
      if (res.status === 202) return { ok: false as const, retryable: true, status: 202, message: pending, ...ra };
      if (res.ok) {
        const rs = seqOf(obj);
        return onOk(obj, {
          ...(typeof rs === 'number' && Number.isSafeInteger(rs) ? { seq: rs } : {}),
          ...(typeof obj['deduped'] === 'boolean' ? { deduped: obj['deduped'] } : {}),
        });
      }
      const code = typeof obj['code'] === 'string' ? obj['code'] : undefined;
      return {
        ok: false as const,
        retryable: res.status === 408 || res.status === 429 || res.status >= 500,
        status: res.status,
        message: typeof obj['error'] === 'string' ? obj['error'] : fail(res.status),
        ...(code ? { code } : {}),
        ...ra,
      };
    } catch (err) {
      return { ok: false as const, retryable: isNetworkError(err), status: 0, message: errStr(err) };
    }
  };
  const settings: WorkbenchSettingsApi = {
    ...deviceAuth,
    getSettings: async (): Promise<SettingsSnapshot> => {
      const ds = await dsReady();
      if (ds) return ds.m.fetchSettingsSnapshotDirect(client, ds.b) as unknown as SettingsSnapshot;
      return toSnap(await getSettingsJson('/api/settings'));
    },
    async getSettingsValues(): Promise<SettingsValuesResponse | SettingsSnapshot> {
      const ds = await dsReady();
      if (ds) return ds.m.fetchSettingsValuesDirect(client, ds.b) as Promise<SettingsValuesResponse>;
      const j = await getSettingsJson('/api/settings?view=values');
      return isRecord(j) && j['view'] === 'values' && typeof j['schemaHash'] === 'string' && isRecord(j['file']) && isRecord(j['values'])
        ? j as unknown as SettingsValuesResponse
        : toSnap(j);
    },
    async getSettingsSchema(): Promise<SettingsSchemaResponse | SettingsSnapshot> {
      const ds = await dsReady();
      if (ds) return ds.m.fetchSettingsSnapshotDirect(client, ds.b) as unknown as SettingsSnapshot;
      const j = await getSettingsJson('/api/settings?view=schema');
      return isRecord(j) && j['view'] === 'schema' && typeof j['schemaHash'] === 'string' && Array.isArray(j['sections'])
        ? j as unknown as SettingsSchemaResponse
        : toSnap(j);
    },
    getRawSettings: async (): Promise<RawSettingsResponse> => {
      const ds = await dsReady();
      if (ds) ds.m.rejectRawSettingsDirect();
      return (await getSettingsJson('/api/settings/raw', false)) as RawSettingsResponse;
    },
    async patchSettings(baseHash: string, ops: readonly SettingsPatchOp[], patchOpts?: SettingsPatchOptions): Promise<SettingsPatchOutcome> {
      const ds = await dsReady();
      if (ds) return ds.m.patchSettingsOutcomeDirect(client, ds.b, baseHash, ops, patchOpts) as unknown as SettingsPatchOutcome;
      const res = await fetchImpl('/api/settings', {
        method: 'PATCH',
        headers: { 'content-type': JSON_CT, accept: JSON_CT },
        body: JSON.stringify({ clientOpId: mintClientOpId(), baseHash, ops, ...(patchOpts?.validateOnly ? { validateOnly: true } : {}) }),
        ...(patchOpts?.signal ? { signal: patchOpts.signal } : {}),
      });
      const obj = await readObj(res);
      if (res.ok && obj['ok'] !== false) {
        const snap = isRecord(obj['snapshot']) ? obj['snapshot'] : obj;
        if (isSnap(snap)) {
          return {
            ok: true,
            changedPaths: Array.isArray(obj['changedPaths'])
              ? obj['changedPaths'].filter((x): x is string => typeof x === 'string')
              : [],
            wrote: Boolean(obj['wrote']),
            ...(obj['validatedOnly'] === true ? { validatedOnly: true } : {}),
            snapshot: snap as unknown as SettingsSnapshot,
          };
        }
      }
      const diagnostics: SettingDiagnostic[] = Array.isArray(obj['diagnostics'])
        ? obj['diagnostics'].filter(isRecord).map((d) => ({
            path: typeof d['path'] === 'string' ? d['path'] : '',
            code: typeof d['code'] === 'string' ? d['code'] : '',
            message: typeof d['message'] === 'string' ? d['message'] : '',
            ...(typeof d['lockReason'] === 'string' ? { lockReason: d['lockReason'] } : {}),
            ...(typeof d['detailCode'] === 'string' ? { detailCode: d['detailCode'] } : {}),
            ...(isRecord(d['shortcut']) ? { shortcut: d['shortcut'] as unknown as ShortcutDiagnostic } : {}),
          }))
        : [];
      return {
        ok: false,
        status: res.status,
        code: typeof obj['code'] === 'string' ? obj['code'] : `HTTP_${res.status}`,
        error: typeof obj['error'] === 'string' ? obj['error'] : `Settings update failed (${res.status})`,
        diagnostics,
        ...(typeof obj['currentBaseHash'] === 'string' ? { currentBaseHash: obj['currentBaseHash'] } : {}),
        ...(isRecord(obj['snapshot']) ? { snapshot: obj['snapshot'] as unknown as SettingsSnapshot } : {}),
      };
    },
    async requestRestart(): Promise<boolean> {
      try {
        const ds = await dsReady();
        if (ds) {
          await ds.m.dispatchAgentCommand(client, ds.b, { op: 'host.restart', door: 'one_way', params: {} });
          return true;
        }
        const res = await fetchImpl('/api/restart', {
          method: 'POST',
          headers: { 'content-type': 'application/json' },
          body: '{}',
        });
        return res.ok;
      } catch {
        return false;
      }
    },
  };

  return {
    settings,
    async commitReply(input, sig): Promise<CommitReplyOutcome> {
      let sourceView: string | undefined;
      try {
        sourceView = parseOptionalSourceView(input.sourceView);
      } catch (err) {
        return { ok: false, retryable: false, status: 400, message: err instanceof Error ? err.message : 'Invalid source_view' };
      }
      let channel: string | undefined;
      try {
        channel = parseOptionalChannelId(input.channel);
      } catch (err) {
        return { ok: false, retryable: false, status: 400, message: err instanceof Error ? err.message : 'Invalid channel' };
      }
      const ds = await dsReady();
      if (ds) {
        return ds.m.commitReplyDirect(client, ds.b, { ...input, ...(channel !== undefined ? { channel } : {}), ...(sourceView !== undefined ? { sourceView } : {}) }, sig);
      }
      const attLines = input.attachments.map((a) => {
        const url = `/api/blobs/${a.blobId}`;
        const mime = a.mime.split(';')[0]?.trim().toLowerCase() ?? '';
        return SAFE_INLINE_IMAGE_MIMES.has(mime) ? `[![${a.name}](${url}?w=640)](${url})` : `[${a.name}](${url})`;
      });
      const payload: Record<string, unknown> = {
        body: [input.body, ...attLines].filter((s) => s.length > 0).join('\n\n'),
        to: [...input.mentions],
        client_op_id: input.clientOpId,
        ...(channel !== undefined ? { channel } : {}),
        ...(sourceView !== undefined ? { source_view: sourceView } : {}),
      };
      if (input.target.kind === 'thread') {
        payload['thread_id'] = input.target.threadId;
      } else if (input.target.kind === 'task') {
        payload['node_id'] = input.target.taskId;
        if (input.target.threadId) payload['thread_id'] = input.target.threadId;
      }
      const sid = normalizeSpaceId(input.storeId);
      const replyUrl = sid && sid !== PRIMARY_SPACE_ID ? `/api/reply?store_id=${encodeURIComponent(sid)}` : '/api/reply';
      const extraHdr = input.storeUid ? { 'x-imp-store-uid': input.storeUid } : undefined;
      return postIdem(
        replyUrl,
        input.clientOpId,
        payload,
        'Reply pending',
        (s) => `HTTP ${s}`,
        (obj, meta) => {
          const msgObj = isRecord(obj['message']) ? obj['message'] : {};
          return { ok: true as const, messageId: typeof msgObj['id'] === 'string' ? msgObj['id'] : input.clientOpId, ...meta };
        },
        sig,
        (obj) => (typeof obj['seq'] === 'number' ? obj['seq'] : (isRecord(obj['event']) ? obj['event']['seq'] : undefined)),
        extraHdr,
      );
    },
    uploadBlob: async (f, sig): Promise<OmniboxAttachment> => {
      const ds = await dsReady();
      if (ds) {
        const m = await ds.m.uploadBlobDirect(client, ds.b, f, { contentType: f.type || 'application/octet-stream', ...(sig ? { signal: sig } : {}) });
        return { blobId: m.sha256, name: f.name || m.sha256.slice(0, 12), mime: m.mime_type, size: m.size_bytes || f.size };
      }
      return (await loadOmniboxModule()).uploadBlobHttp(fetchImpl, f, parseRetryAfterMs, sig);
    },
    fetchRecentAttachments: async (o): Promise<readonly OmniboxRecentAttachment[]> => {
      const ds = await dsReady();
      if (ds) {
        const items = await ds.m.fetchRecentAttachmentsDirect(client, ds.b, o);
        return items.map((x) => ({
          blobId: x.blobId,
          name: x.name,
          mime: x.mime,
          size: x.sizeBytes,
          createdMs: x.updatedAtMs ?? 0,
          ...(x.mime.startsWith('image/') ? { thumbUrl: x.url } : {}),
        }));
      }
      return (await loadOmniboxModule()).fetchRecentAttachmentsHttp(fetchImpl, o);
    },
    checkBlobExists: async (id, sig, sid) => {
      const ds = await dsReady();
      if (ds) return ds.m.checkBlobExistsDirect(client, ds.b, id, { ...(sid ? { storeId: sid } : {}), ...(sig ? { signal: sig } : {}) });
      return (await loadOmniboxModule()).checkBlobExistsHttp(fetchImpl, id, sig, sid);
    },
    async fetchAttachmentSources(): Promise<readonly OmniboxAttachmentSource[]> {
      const ds = await dsReady();
      if (ds) {
        const raw = await ds.m.fetchAttachmentSourcesDirect(client, ds.b);
        return Object.freeze(raw.flatMap((x) => {
          const parsed = parseAttachmentSourceDescriptor(x);
          return parsed ? [parsed] : [];
        }));
      }
      const res = await fetchImpl('/api/attachments/sources', {
        method: 'GET',
        headers: { accept: 'application/json' },
      });
      const obj = await readObj(res);
      if (!res.ok || !Array.isArray(obj['sources'])) {
        throw toAttachmentSourceError(res.status, obj, `Failed to load attachment sources (${res.status}).`);
      }
      return Object.freeze(obj['sources'].flatMap((raw) => {
        const parsed = parseAttachmentSourceDescriptor(raw);
        return parsed ? [parsed] : [];
      }));
    },
    listAttachmentSourceItems: async (s, q) => {
      const ds = await dsReady();
      if (ds) return ds.m.listAttachmentSourceItemsDirect(client, ds.b, s, q) as Promise<AttachmentSourceListResult>;
      return (await loadOmniboxModule()).listAttachmentSourceItemsHttp(fetchImpl, s, q);
    },
    attachSourceItem: async (s, id, sig) => {
      const ds = await dsReady();
      if (ds) return ds.m.attachSourceItemDirect(client, ds.b, s, id, sig) as Promise<OmniboxAttachment>;
      return (await loadOmniboxModule()).attachSourceItemHttp(fetchImpl, s, id, sig);
    },
    uploadSourceAttachment: async (s, f, sig) => {
      const ds = await dsReady();
      if (ds) return ds.m.uploadSourceAttachmentDirect(client, ds.b, s, f, sig) as Promise<OmniboxAttachment>;
      return (await loadOmniboxModule()).uploadSourceAttachmentHttp(fetchImpl, s, f, sig);
    },
    submitFeedback: async (req: FeedbackSubmitRequest, sig?: AbortSignal): Promise<FeedbackSubmitOutcome> => {
      const ds = await dsReady();
      if (ds) return ds.m.submitFeedbackDirect(client, ds.b, req, undefined, sig);
      return postIdem(
        '/api/feedback',
        req.clientOpId,
        {
          title: req.title,
          body: req.body,
          images: req.images,
          client_op_id: req.clientOpId,
          ...(req.context !== null ? { context: req.context } : {}),
        },
        'Feedback pending',
        (s) => `Feedback failed (${s})`,
        (obj, meta) => {
          const taskId = typeof obj['task_id'] === 'string' ? obj['task_id'] : undefined;
          return { ok: true as const, id: typeof obj['id'] === 'string' ? obj['id'] : 'saved', ...(taskId ? { taskId } : {}), ...meta };
        },
        sig,
      );
    },
    async fetchBootstrap(bootOpts) {
      const ds = await dsReady();
      if (ds) {
        const b = await ds.m.fetchBootstrapDirect(client, ds.b, bootOpts);
        const rawMentions: MentionCandidate[] = [];
        for (const n of b.nodesAgents) {
          const p = parseAgentMention(n);
          if (p) rawMentions.push(p);
        }
        const messages: FeedMessageItem[] = [];
        for (const n of b.nodesMessages) {
          if (!isRecord(n)) continue;
          const p = parseFeedMessage(n, bootOpts?.viewerUserName);
          if (p) messages.push(p);
        }
        messages.sort(compareFeedMessages);
        return {
          ...(b.lastSeq !== undefined ? { lastSeq: b.lastSeq } : {}),
          mentions: withRoleMentions(rawMentions),
          messages,
          ...(b.nodesMessages.length >= 200 ? { hasMoreMessages: true } : {}),
          uiConstructions: b.uiConstructions,
        };
      }
      const includeMessages = bootOpts?.includeMessages !== false;
      const reads: Record<string, unknown>[] = [{ Nodes: { tags: ['actor', 'agent'] } }];
      if (includeMessages) reads.push({ Nodes: { tags: ['message'], limit: 500 } });
      const constructIdx = reads.length;
      reads.push({ Nodes: { tags: [UI_CONSTRUCT_NODE_KIND], limit: MAX_UI_CONSTRUCTIONS } });
      const res = await fetchImpl('/api/read', {
        method: 'POST',
        cache: 'no-store',
        headers: { 'content-type': 'application/json', accept: 'application/json' },
        body: JSON.stringify({ Snapshot: { reads } }),
      });
      if (!res.ok) return { mentions: [], messages: [] };
      const seqHdr = res.headers.get('x-imp-store-seq')?.trim() ?? '';
      const lastSeq = /^\d+$/.test(seqHdr) && Number.isSafeInteger(Number(seqHdr)) ? Number(seqHdr) : undefined;
      const json = await readObj(res);
      const snap = isRecord(json['Snapshot']) ? json['Snapshot'] : null;
      const results = snap && Array.isArray(snap['results']) ? snap['results'] : [];

      const rawMentions: MentionCandidate[] = [];
      const r0 = isRecord(results[0]) ? results[0] : null;
      const rawAgents = r0 && Array.isArray(r0['Nodes']) ? r0['Nodes'] : [];
      for (const n of rawAgents) {
        const parsed = parseAgentMention(n);
        if (parsed) rawMentions.push(parsed);
      }
      const mentions = withRoleMentions(rawMentions);

      const messages: FeedMessageItem[] = [];
      let hasMoreMessages = false;
      if (includeMessages) {
        const r1 = isRecord(results[1]) ? results[1] : null;
        const rawNodes = r1 && Array.isArray(r1['Nodes']) ? r1['Nodes'] : [];
        hasMoreMessages = rawNodes.length >= 500;
        for (const n of rawNodes) {
          if (!isRecord(n)) continue;
          const parsed = parseFeedMessage(n, bootOpts?.viewerUserName);
          if (parsed) messages.push(parsed);
        }
        messages.sort(compareFeedMessages);
      }

      const rc = isRecord(results[constructIdx]) ? results[constructIdx] : null;
      const uiConstructions = rc && Array.isArray(rc['Nodes'])
        ? rc['Nodes']
        : (isRecord(json) && Array.isArray(json['ui_constructions']) ? json['ui_constructions'] : undefined);

      return {
        ...(lastSeq !== undefined ? { lastSeq } : {}),
        mentions,
        messages,
        ...(hasMoreMessages ? { hasMoreMessages: true } : {}),
        ...(uiConstructions !== undefined ? { uiConstructions } : {}),
      };
    },
    async fetchUiConstructions(req) {
      const ds = await dsReady();
      if (ds) return ds.m.fetchUiConstructionsDirect(client, ds.b, req);
      return loadConstructHostModule().then((m) => m.fetchUiConstructionsFromState(client, req));
    },
    async callAction(input) {
      const ds = await dsReady();
      if (ds) return ds.m.callPluginWidgetActionDirect(client, ds.b, input);
      return loadConstructHostModule().then((m) => m.callPluginWidgetActionHttp(client, input));
    },
    async fetchOlderMessages(req): Promise<WorkbenchFeedPage> {
      const ds = await dsReady();
      if (ds) {
        const res = await ds.m.fetchOlderMessagesDirect(client, ds.b, req);
        const messages: FeedMessageItem[] = [];
        if (res.root && isRecord(res.root)) {
          const rm = parseFeedMessage(res.root, req.viewerUserName);
          if (rm) messages.push(rm);
        }
        for (const n of res.items) {
          const p = parseFeedMessage(n, req.viewerUserName);
          if (!p) continue;
          if (req.threadRootId && p.id !== req.threadRootId && (!p.threadId || !p.replyTo)) {
            const linked = Object.freeze({ ...p, threadId: p.threadId || req.threadRootId, replyTo: p.replyTo || req.threadRootId });
            if (genericHumanFeedMessages.has(p)) genericHumanFeedMessages.add(linked);
            messages.push(linked);
          } else {
            messages.push(p);
          }
        }
        return {
          messages,
          hasMore: res.hasMore,
          nextCursor: res.nextCursor ? Object.freeze(res.nextCursor) : null,
        };
      }
      const sp = new URLSearchParams();
      if (req.threadRootId) sp.set('thread_root_id', req.threadRootId);
      else sp.set('channel', req.channel?.trim() || 'main');
      sp.set('limit', String(Math.max(1, Math.min(100, Math.trunc(req.limit ?? 75)))));
      if (req.cursor) {
        sp.set('before_ts', String(req.cursor.beforeTs));
        sp.set('before_id', req.cursor.beforeId);
      }
      const res = await fetchImpl(`/api/feed?${sp.toString()}`, {
        method: 'GET',
        cache: 'no-store',
        headers: { accept: 'application/json' },
        ...(req.signal ? { signal: req.signal } : {}),
      });
      if (res.status === 404 && req.threadRootId) return { messages: [], hasMore: false, nextCursor: null };
      if (!res.ok) throw new Error(`GET /api/feed failed (${res.status})`);
      const data: unknown = await res.json();
      if (!isRecord(data)) throw new Error('Invalid /api/feed payload');
      const rawList = req.threadRootId ? data['replies'] : data['posts'];
      const messages: FeedMessageItem[] = [];
      if (req.threadRootId && isRecord(data['root'])) {
        const rootMsg = parseFeedMessage(data['root'], req.viewerUserName);
        if (rootMsg) messages.push(rootMsg);
      }
      if (Array.isArray(rawList)) {
        for (const n of rawList) {
          const parsed = parseFeedMessage(n, req.viewerUserName);
          if (!parsed) continue;
          if (req.threadRootId && parsed.id !== req.threadRootId && (!parsed.threadId || !parsed.replyTo)) {
            const linked = Object.freeze({
              ...parsed,
              threadId: parsed.threadId || req.threadRootId,
              replyTo: parsed.replyTo || req.threadRootId,
            });
            if (genericHumanFeedMessages.has(parsed)) genericHumanFeedMessages.add(linked);
            messages.push(linked);
          } else {
            messages.push(parsed);
          }
        }
      }
      const rc = isRecord(data['next_cursor']) ? data['next_cursor'] : null;
      const bts = rc && typeof rc['before_ts'] === 'number' && Number.isFinite(rc['before_ts']) ? Math.trunc(rc['before_ts']) : null;
      const bid = rc && trimStr(rc['before_id']);
      const nextCursor = bts !== null && bid ? Object.freeze({ beforeTs: bts, beforeId: bid }) : null;
      const hasMore = data['has_more'] === true && nextCursor !== null;
      return { messages, hasMore, nextCursor: hasMore ? nextCursor : null };
    },
    async fetchPluginManifest(): Promise<WorkbenchPluginManifest> {
      try {
        const res = await fetchImpl('/api/mvp/plugins', {
          method: 'GET',
          cache: 'no-store',
          headers: { accept: 'application/json' },
        });
        if (!res.ok) {
          const ds = res.status === 404 ? await dsReady().catch(() => null) : null;
          return { enabled: [], disabled: [], ok: Boolean(ds) };
        }
        const json: unknown = await res.json().catch(() => null);
        if (!isRecord(json)) return { enabled: [], disabled: [], ok: false };
        return { ...parseWorkbenchPluginManifest(json, client), ok: true };
      } catch {
        return { enabled: [], disabled: [], ok: false };
      }
    },
    async fetchPendingApprovals(opts): Promise<ApprovalFetchResult> {
      const ds = await dsReady();
      if (ds) {
        const r = await ds.m.fetchPendingApprovalsDirect(client, ds.b, opts.storeId, opts.signal);
        if (!r.ok || !r.items.length) return { ok: r.ok, status: r.ok ? 200 : r.status, items: [] };
        const mod = await loadApprovalsModule();
        return { ok: true, status: 200, items: mod.parsePendingApprovalsPayload({ items: r.items }) };
      }
      return loadApprovalsModule().then((m) => m.fetchPendingApprovalsHttp(client, opts));
    },
    async respondApproval(input): Promise<ApprovalRespondOutcome> {
      const ds = await dsReady();
      if (ds) {
        const r = await ds.m.respondApprovalDirect(client, ds.b, input);
        if (!r.ok) {
          return { ok: false, status: r.status, conflict: r.status === 409, retryable: Boolean(r.retryable), error: r.message ?? 'Approval failed' };
        }
        const mod = await loadApprovalsModule();
        const rawNode = (r.nodes ?? []).find((n) => isRecord(n) && n['id'] === input.id);
        const item = isRecord(rawNode) && isRecord(rawNode['body']) ? mod.parseToolAccessApprovalItem({ ...rawNode['body'], id: rawNode['id'] }) : null;
        return { ok: true, item };
      }
      return loadApprovalsModule().then((m) => m.respondApprovalHttp(fetchImpl, input));
    },
    subscribeEvents(handlers, sig): void {
      if (sig.aborted) return;
      const attachEs = (sseUrl: string): void => {
        if (sig.aborted) return;
        const es = client.openSse(sseUrl, { signal: sig });
        es.onopen = () => handlers.onOpen();
        es.onerror = () => handlers.onError();
        const handleFrame = (ev: Event): void => {
          const raw = (ev as MessageEvent<unknown>).data;
          if (typeof raw !== 'string' || !raw) return;
          try {
            const parsed: unknown = JSON.parse(raw);
            if (!isRecord(parsed)) return;
            handlers.onEvent({
              ...(typeof parsed['seq'] === 'number' ? { seq: parsed['seq'] } : {}),
              ...(typeof parsed['kind'] === 'string' ? { kind: parsed['kind'] } : {}),
              ...(typeof parsed['target'] === 'string' ? { target: parsed['target'] } : {}),
              ...(isRecord(parsed['payload']) ? { payload: parsed['payload'] } : {}),
            });
          } catch {
            // Ignore non-JSON frames.
          }
        };
        es.addEventListener('store_event', handleFrame);
        attachUiConstructSseListenerLocal(es, (payload, seq) => {
          handlers.onEvent({
            kind: UI_CONSTRUCT_SSE_EVENT,
            ...(seq !== undefined ? { seq } : {}),
            payload,
          });
        });
        es.addEventListener('plugin_status', () => {
          handlers.onEvent({ kind: 'plugin_status' });
        });
        es.addEventListener('resync', (ev: Event) => {
          const raw = (ev as MessageEvent<unknown>).data;
          let seq: number | undefined;
          if (typeof raw === 'string' && raw) {
            try {
              const parsed: unknown = JSON.parse(raw);
              if (isRecord(parsed) && typeof parsed['head_seq'] === 'number') seq = parsed['head_seq'];
            } catch {
              // Ignore malformed resync payload.
            }
          }
          handlers.onEvent({ kind: 'resync', ...(seq !== undefined ? { seq } : {}) });
        });
      };
      if (directStoreInput === false || (!directStoreInput && !hasStaticOrGlobalDirectStore(typeof document !== 'undefined' ? document : null))) {
        attachEs('/api/events');
        return;
      }
      void dsReady().catch(() => null).then((ds) => {
        attachEs(ds ? `${ds.m.resolveStoreEntry(ds.b).storeBase}${'/api' + '/v1/events'}` : '/api/events');
      });
    },
  };
}

function readInsetKbPx(doc: Document, win: Window | null, el: HTMLElement): number {
  const elInline = Number.parseFloat(el.style.getPropertyValue('--imp-inset-kb'));
  const rootInline = Number.parseFloat(doc.documentElement.style.getPropertyValue('--imp-inset-kb'));
  const inlineMax = Math.max(Number.isFinite(elInline) ? elInline : 0, Number.isFinite(rootInline) ? rootInline : 0);
  if (inlineMax > 0) return inlineMax;
  if (win) {
    // `--imp-inset-kb` defaults to `0px` in tokens.css and is written inline by `<imp-shell>` /
    // host adapters; only fall back to getComputedStyle when `data-kb-open` is set without inline px.
    if (el.hasAttribute('data-kb-open') && !Number.isFinite(elInline)) {
      const parsed = Number.parseFloat(win.getComputedStyle(el).getPropertyValue('--imp-inset-kb').trim());
      if (Number.isFinite(parsed) && parsed > 0) return parsed;
    }
    const vv = win.visualViewport;
    if (vv && win.innerWidth < MOBILE_BREAKPOINT_PX && Math.abs((vv.scale || 1) - 1) < 0.05) {
      const delta = Math.round(win.innerHeight - vv.height);
      if (delta >= VK_HEIGHT_THRESHOLD_PX) return delta;
    }
  }
  return 0;
}

const parseValueArg = (raw: string): Readonly<Record<string, string>> => (raw ? { value: raw.toLowerCase() } : {});
const CORE_SLASH_ALIASES: readonly SlashAliasSpec[] = [
  { slash: 'back', title: '/back', commandId: 'workbench.nav.back', description: 'Navigate back or close detail', icon: 'arrow-left' },
  { slash: 'feedback', title: '/feedback', commandId: 'workbench.feedback.open', description: 'Send feedback with masked screenshot', icon: 'message-square-warning', requiresPlugin: 'feedback' },
  { slash: 'theme', title: '/theme', commandId: 'workbench.theme.set', description: 'Switch theme or color scheme (default, warm-paper, terminal, terminal-one-dark, light, dark, system)', icon: 'sun', parseArgs: parseValueArg },
  { slash: 'focus', title: '/focus', commandId: 'workbench.focus.set', description: 'Focus an enabled page or the Omnibox', icon: 'eye', parseArgs: (raw: string) => (raw ? { target: raw.toLowerCase() } : {}) },
  { slash: 'contrast', title: '/contrast', commandId: 'workbench.contrast.set', description: 'Switch contrast (normal, more, system)', icon: 'info', parseArgs: parseValueArg },
  { slash: 'density', title: '/density', commandId: 'workbench.density.set', description: 'Switch density (compact, default, comfortable)', icon: 'code', parseArgs: parseValueArg },
  { slash: 'motion', title: '/motion', commandId: 'workbench.motion.set', description: 'Switch motion (system, reduce, full)', icon: 'refresh-cw', parseArgs: parseValueArg },
  {
    slash: 'layout',
    title: '/layout reset',
    commandId: 'workbench.layout.command',
    description: 'Manage workbench layout (reset, swap, float, rail)',
    icon: 'edit',
    parseArgs: (raw: string) => {
      const t = raw.trim().toLowerCase();
      if (t === '' || t === 'reset' || t === 'swap' || t === 'float' || t === 'rail') return { action: t || 'reset' };
      return null;
    },
  },
  { slash: 'swap', title: '/swap', commandId: 'workbench.layout.swap', description: 'Swap active split panes', icon: 'arrow-right' },
  { slash: 'float', title: '/float', commandId: 'workbench.layout.float', description: 'Toggle floating detail pane', icon: 'edit' },
  { slash: 'refresh', title: '/refresh', commandId: 'workbench.refresh', description: 'Refresh active surface', icon: 'refresh-cw' },
  { slash: 'reload', title: '/reload', commandId: 'workbench.reload', description: 'Reload UI and clear stale caches', icon: 'refresh-cw' },
  { slash: 'undo', title: '/undo', commandId: 'ui.undo', description: 'Undo last reversible change', icon: 'arrow-left' },
  { slash: 'redo', title: '/redo', commandId: 'ui.redo', description: 'Redo last undone change', icon: 'arrow-right' },
];

const CORE_SLASH_SET: ReadonlySet<string> = new Set(CORE_SLASH_ALIASES.map((s) => s.slash));

function isPluginOmniboxEnabled(page: WorkbenchPageDescriptor): boolean {
  return page.pluginOmniboxEnabled !== false;
}

function isPageOmniboxEnabled(page: WorkbenchPageDescriptor): boolean {
  return page.omnibox && isPluginOmniboxEnabled(page);
}

export function buildWorkbenchSlashAliases(
  registry: WorkbenchPageRegistry,
  hooks: ReadonlyMap<string, WorkbenchPageRuntimeHook>,
  pluginAliases: readonly { readonly plugin: string; readonly spec: SlashAliasSpec }[],
  disabled: readonly string[],
): readonly SlashAliasSpec[] {
  const disabledSet = new Set(disabled);
  const claimed = new Set<string>(CORE_SLASH_SET);
  const pageSpecs: SlashAliasSpec[] = [];
  for (const page of registry.pages) {
    if (page.plugin !== 'workbench' && disabledSet.has(page.plugin)) continue;
    if (!isPluginOmniboxEnabled(page)) continue;
    const cmdId = `workbench.view.${page.id}`;
    const hook = hooks.get(page.id);
    if (page.omnibox && page.slash && !claimed.has(page.slash)) {
      claimed.add(page.slash);
      const argParam = page.slashArgParam;
      const hookParse = hook?.parseSlashArgs;
      pageSpecs.push({
        slash: page.slash,
        title: `/${page.slash}`,
        commandId: cmdId,
        description: page.description || `Open ${page.title}`,
        icon: page.icon,
        ...(page.plugin !== 'workbench' ? { requiresPlugin: page.plugin } : {}),
        ...(hookParse
          ? { parseArgs: (raw: string) => hookParse(raw) }
          : argParam
            ? {
                parseArgs: (raw: string) => {
                  const v = raw.trim();
                  return v ? { [argParam]: v } : {};
                },
              }
            : {}),
      });
    }
    for (const alias of page.aliases) {
      if (!alias.omnibox || !alias.slash || claimed.has(alias.slash)) continue;
      claimed.add(alias.slash);
      const baseParams = alias.params;
      const argParam = alias.slashArgParam;
      pageSpecs.push({
        slash: alias.slash,
        title: `/${alias.slash}`,
        commandId: cmdId,
        description: alias.description || `Open ${alias.title || page.title}`,
        icon: alias.icon || page.icon,
        ...(page.plugin !== 'workbench' ? { requiresPlugin: page.plugin } : {}),
        parseArgs: (raw: string) => {
          const v = raw.trim();
          return argParam && v ? { ...baseParams, [argParam]: v } : { ...baseParams };
        },
      });
    }
  }
  const extraSpecs: SlashAliasSpec[] = [];
  for (const { plugin, spec } of pluginAliases) {
    const slug = spec.slash.trim().toLowerCase();
    if (!slug || claimed.has(slug)) continue;
    if (plugin !== 'workbench' && disabledSet.has(plugin)) continue;
    claimed.add(slug);
    extraSpecs.push(
      spec.requiresPlugin || plugin === 'workbench' ? spec : { ...spec, requiresPlugin: plugin },
    );
  }
  return Object.freeze([...pageSpecs, ...CORE_SLASH_ALIASES, ...extraSpecs]);
}

export interface NavPinFlightToastOptions {
  readonly toasts: WorkingToastScope;
  readonly title: string;
  readonly pinned: boolean;
  readonly silent: boolean;
  readonly provisional: boolean;
  readonly signal: AbortSignal;
  readonly isCurrent: () => boolean;
  readonly isOffline: (track?: boolean) => boolean;
  readonly getOutbox: (track?: boolean) => readonly OutboxEntry[];
  readonly getStoreId: () => string;
  readonly initialOutbox?: readonly OutboxEntry[];
  readonly undo: () => void;
  readonly redo: () => void;
  readonly pushUndo: (label: string, undo: () => void, redo: () => void) => void;
}

export interface NavPinFlightToastHandle {
  refreshBaseline(): void;
  settle(results: readonly unknown[]): void;
  fail(err: unknown): void;
  dismiss(): void;
}

const navPinOutboxSig = (e: OutboxEntry): string =>
  `${e.label ?? ''}:${JSON.stringify(e.action?.payload ?? null)}:${JSON.stringify(e.ops)}`;

/** Manages the 0 ms working -> queued / committed / error toast lifecycle for a Workbench nav pin/unpin flight. */
export function createNavPinFlightToast(opts: NavPinFlightToastOptions): NavPinFlightToastHandle {
  const {
    toasts, title, pinned, silent, provisional, signal,
    isCurrent, isOffline, getOutbox, getStoreId, undo, redo, pushUndo,
  } = opts;
  const doneLabel = pinned ? `Pinned ${title} to nav` : `Unpinned ${title} from nav`;
  const queuedLabel = pinned ? `Queued pin for ${title}` : `Queued unpin for ${title}`;
  const snapQueued = (list: readonly OutboxEntry[]): Map<string, string> => {
    const sid = getStoreId();
    const m = new Map<string, string>();
    for (const e of list) {
      if (e.storeId === sid && e.status === 'queued') m.set(e.clientOpId, navPinOutboxSig(e));
    }
    return m;
  };
  let baseline = snapQueued(opts.initialOutbox ?? getOutbox(false));
  let ended = false;
  let wt: ImpToast | null = null;
  let queuedToast: ImpToast | null = null;
  let stopWatch: (() => void) | null = null;

  const hasQueuedDelta = (list: readonly OutboxEntry[], off: boolean): boolean => {
    const sid = getStoreId();
    let parked: ReadonlySet<string> | null = null;
    for (const e of list) {
      if (e.storeId !== sid || e.status !== 'queued') continue;
      if (baseline.get(e.clientOpId) === navPinOutboxSig(e)) continue;
      if (off) return true;
      parked ??= collectParkedOpIds(list);
      if (parked.has(e.clientOpId)) return true;
    }
    return false;
  };

  const cleanup = (): void => {
    ended = true;
    stopWatch?.();
    stopWatch = null;
    signal.removeEventListener('abort', dismiss);
  };

  const dismiss = (): void => {
    if (ended) return;
    cleanup();
    if (wt) { const t = wt; wt = null; toasts.dismiss(t); }
    if (queuedToast) { const t = queuedToast; queuedToast = null; toasts.dismiss(t); }
  };

  const showQueued = (): void => {
    if (silent || ended || queuedToast || !isCurrent()) return;
    const qOpts = { title: queuedLabel, tone: 'neutral' as const, durationMs: 4000 };
    if (wt) {
      const t = wt; wt = null; queuedToast = t;
      toasts.settle(t, qOpts);
    } else {
      queuedToast = toasts.emit(qOpts);
    }
    stopWatch?.();
    stopWatch = null;
  };

  if (!silent) {
    signal.addEventListener('abort', dismiss, { once: true });
    if (provisional && isOffline(false)) {
      queuedToast = toasts.emit({ title: queuedLabel, tone: 'neutral', durationMs: 4000 });
    } else {
      wt = toasts.open(`${pinned ? 'Pinning' : 'Unpinning'} ${title}\u2026`);
      if (provisional) {
        stopWatch = effect(() => {
          const off = isOffline(true);
          const list = getOutbox(true);
          if (ended || queuedToast) return;
          if (!isCurrent()) { untrack(dismiss); return; }
          if (off || hasQueuedDelta(list, false)) untrack(showQueued);
        }, { signal, lane: 'P0' });
        if (ended || queuedToast) { stopWatch?.(); stopWatch = null; }
      }
    }
  }

  return {
    refreshBaseline() {
      baseline = snapQueued(getOutbox(false));
    },
    settle(results) {
      if (ended) return;
      if (!isCurrent()) { dismiss(); return; }
      cleanup();
      if (silent) return;
      const queued = results.some((r) => r === 'queued')
        || (!provisional && hasQueuedDelta(getOutbox(false), isOffline(false)));
      const label = queued ? queuedLabel : doneLabel;
      const finalOpts = {
        title: label,
        tone: queued ? ('neutral' as const) : ('ok' as const),
        durationMs: 4000,
        undo,
        undoLabel: 'Undo',
      };
      pushUndo(label, undo, redo);
      if (wt) {
        const t = wt; wt = null;
        toasts.settle(t, finalOpts);
      } else if (queuedToast) {
        const t = queuedToast; queuedToast = null;
        if (!t.dismissed && t.isConnected) toasts.settle(t, finalOpts);
        else toasts.emit(finalOpts);
      } else {
        toasts.emit(finalOpts);
      }
    },
    fail(err) {
      if (ended) return;
      if (!isCurrent()) { dismiss(); return; }
      cleanup();
      if (silent) return;
      const rec = isRecord(err) ? err : null;
      const code = typeof rec?.['code'] === 'string' ? rec['code'] : '';
      const warn = rec?.['status'] === 409
        || code === 'E_CONFLICT'
        || code === 'E_VERSION_CONFLICT'
        || code === 'E_CAS_CONFLICT'
        || code === 'E_OP_UNKNOWN';
      const msg = err instanceof Error && err.message.trim()
        ? err.message.trim()
        : `Could not update ${title} navigation`;
      const target = wt ?? queuedToast;
      wt = null;
      queuedToast = null;
      toasts.settle(target, { title: msg, tone: warn ? 'warn' : 'danger', durationMs: 5000 });
    },
    dismiss,
  };
}

export function mountWorkbench(root: HTMLElement, options: MountWorkbenchOptions = {}): WorkbenchHandle {
  defineShell();
  definePane();
  defineScroll();
  defineSplit();
  defineStateCard();
  defineConfirmGate();
  defineButton();
  defineBadge();
  defineIcon();
  defineMarkdown();

  const doc = root.ownerDocument;
  const win = doc.defaultView;
  const ac = new AbortController();
  installComposerFocusRestoreGuard();
  root.dataset['impShell'] = 'mvp';

  const platformAdapter = options.platformAdapter
    ?? (win && win !== globalThis.window
      ? createPlatformAdapter({ window: win, document: doc })
      : getPlatformAdapter());
  const isNativeHost = platformAdapter.kind !== 'web';
  const isMobileEnv = isNativeHost || isMobileBlobEnvironment({ window: win });
  const hasNativeAuth = isNativeHost && platformAdapter.capabilities.has(AUTH_SESSION_CAPABILITY);
  const hasShellWarm = platformAdapter.capabilities.has(SHELL_WARM_CAPABILITY);
  const hasSwitcher = platformAdapter.capabilities.has(SWITCHER_CAPABILITY);
  let signedOut = false;
  let refreshInflight: Promise<boolean> | null = null;
  const nativeRefreshSession = hasNativeAuth
    ? (): Promise<boolean> => {
        if (signedOut) return Promise.resolve(false);
        return (refreshInflight ??= Promise.resolve().then(() => platformAdapter.auth.refreshSession()).finally(() => { refreshInflight = null; }));
      }
    : undefined;
  const metaBasePath = readMetaContent(doc, 'imp-base-path').replace(/\/+$/, '');
  const metaInstanceId = readMetaContent(doc, 'imp-instance-id');
  const rawClient = options.client ?? (nativeRefreshSession || isNativeHost || metaBasePath || metaInstanceId
    ? createImpClient({
        ...(metaBasePath ? { baseUrl: metaBasePath } : {}),
        ...(metaInstanceId ? { instanceId: metaInstanceId } : {}),
        ...(isNativeHost ? { useSharedWorker: false } : {}),
        auth: nativeRefreshSession
          ? { kind: 'cookie', refreshSession: nativeRefreshSession }
          : { kind: 'cookie' },
      })
    : getDefaultImpClient());
  const isStaticShell = readMetaContent(doc, 'imp-static-shell') === '1';
  const explicitDirectStore = options.directStore !== false && (Boolean(options.directStore) || hasStaticOrGlobalDirectStore(null));
  const wantDirectStore = options.directStore !== false && (explicitDirectStore || isStaticShell);
  let syncSwPushContextRef: ((seq?: number) => void) | null = null;
  let dsBinding: DirectStoreBinding | null = null, dsActive = explicitDirectStore;
  let triggerAuthRequired: (() => void) | null = null, pendingAuthReq = false;
  const directStoreReady: Promise<DirectStoreBinding | null> | null = wantDirectStore
    ? loadDirectStoreModule()
        .then((m) =>
          m.resolveWorkbenchDirectStore(
            rawClient,
            directAwareClient,
            options.directStore,
            isStaticShell,
            rawClient.baseUrl || metaBasePath,
            () => { if (triggerAuthRequired) triggerAuthRequired(); else pendingAuthReq = true; },
            ac.signal,
          ),
        )
        .then((b) => (dsBinding = b, dsActive = !!b, b && readCache?.setStoreBases(b.config.stores), b && syncSwPushContextRef?.(), b))
        .catch(() => (dsActive = false, null))
    : null;
  const enableReadCache = options.connectEvents !== false && options.backend === undefined;
  let checkClientOffline: (() => boolean) | null = null;
  let scheduleReadCacheP2: ((cb: () => void) => () => void) | null = null;
  let handleReadCacheBoot: ((payload: BootResponsePayload, sid: string) => void) | null = null;
  let handleReadCacheInvalidated: ((ev: DomainInvalidationEvent) => void) | null = null;
  let syncEng: SyncEngine | null = null, syncEngP: Promise<SyncEngine | null> | null = null, syncStartTimer: ReturnType<typeof setTimeout> | null = null;
  const isInputPending = (): boolean => {
    try { return Boolean((win as { navigator?: { scheduling?: { isInputPending?: () => boolean } } } | null)?.navigator?.scheduling?.isInputPending?.()); }
    catch { return false; }
  };
  let readCache: ReadCache | null = enableReadCache
    ? createReadCache({
        client: rawClient,
        ...((rawClient.baseUrl || metaBasePath) ? { baseUrl: rawClient.baseUrl || metaBasePath } : {}),
        ...(!/^https?:\/\//i.test(rawClient.baseUrl ?? '') && win?.location?.origin && /^https?:/.test(win.location.origin) ? { baseOrigin: win.location.origin } : {}),
        defaultStoreId: 'default',
        isOnline: () => (checkClientOffline ? !checkClientOffline() : true),
        isInputPending,
        scheduleIdle: (cb) => {
          if (scheduleReadCacheP2) return scheduleReadCacheP2(cb);
          const id = setTimeout(cb, 16);
          return () => clearTimeout(id);
        },
        onBootPayload: (payload, sid) => handleReadCacheBoot?.(payload, sid),
        onDomainInvalidated: (ev) => handleReadCacheInvalidated?.(ev),
        onAuthPurged: () => syncEng?.purge(),
      })
    : null;
  const client: ImpClient = readCache ? wrapImpClientWithReadCache(rawClient, readCache) : rawClient;
  const directAwareClient: ImpClient = directStoreReady
    ? {
        ...rawClient,
        fetch: async (path: string, init?: RequestInit): Promise<Response> => {
          const b = await directStoreReady;
          if (!b) return client.fetch(path, init);
          const m = await loadDirectStoreModule();
          const blobPrefix = '/api/blobs/';
          if (path.startsWith(blobPrefix)) {
            return m.storeFetch(rawClient, b, undefined, `${'/api' + '/v1/blobs/'}${path.slice(blobPrefix.length)}`, init);
          }
          if (path === '/api/hello' || path.startsWith('/api/push/') || path.startsWith('/api/auth/')) {
            return m.storeFetch(rawClient, b, undefined, path, init);
          }
          return rawClient.fetch(path, init);
        },
      }
    : client;
  const httpBackend = createHttpWorkbenchBackend(
    client,
    directStoreReady ?? (options.directStore === false ? false : undefined),
  );
  const backend: WorkbenchBackend = {
    ...httpBackend,
    ...options.backend,
    settings: options.backend?.settings ?? httpBackend.settings,
  };
  const versionMissGuard = createVersionMissReloadGuard({
    ...(win?.location?.href ? { initialHref: win.location.href } : {}),
    ...(win && !options.url
      ? {
          replaceUrl: (cleanUrl: string) => {
            try { win.history?.replaceState?.(win.history.state, '', cleanUrl); } catch { /* ignore */ }
          },
        }
      : {}),
  });
  if (isStaticShell && win && !options.url) {
    const rewritten = normalizeStaticShellViewPath(
      win.location?.pathname ?? '',
      win.location?.search ?? '',
      win.location?.hash ?? '',
      metaBasePath,
    );
    if (rewritten !== null) {
      try { win.history?.replaceState?.(win.history.state, '', rewritten); } catch { /* ignore */ }
    }
  }
  const urlDriver = options.url ?? (win ? createBrowserUrlDriver(win) : createMemoryUrlDriver());
  const rawInitialSearch = urlDriver.read();
  const initialSearch = stripStaleMvpLayoutParam(rawInitialSearch);
  if (initialSearch !== rawInitialSearch) {
    urlDriver.write(initialSearch, 'replace');
  }
  const hadExplicitView = initialSearch.has('view');
  const explicitSettingsBoot = (initialSearch.get('view') ?? '').trim().toLowerCase() === SETTINGS_PAGE_ID;

  const sanitizeViewerUserName = (raw: string | null | undefined): string => {
    const clean = (raw ?? '').trim().replace(/^@+/, '').replace(/^(?:human|agent):/i, '').trim();
    return clean;
  };
  const safeLocalStorage = getWebStorage('local', win ?? null);
  const safeSessionStorage = getWebStorage('session', win ?? null);
  const instanceId = normalizeInstanceId(metaInstanceId || client.instanceId);
  const basePath = metaBasePath;
  const isHotReload = readMetaContent(doc, 'imp-hot-reload') === '1';
  const rawSchemaMeta = Number(readMetaContent(doc, 'imp-schema-version'));
  const initialSchemaMeta = !isStaticShell && Number.isSafeInteger(rawSchemaMeta) && rawSchemaMeta > 0
    ? rawSchemaMeta
    : undefined;
  const bootSession = readBootSession(safeLocalStorage, instanceId);
  const inlinePluginManifest =
    options.loadPlugins !== false && !options.backend?.fetchPluginManifest
      ? readInlinePluginManifest(doc, client)
      : null;
  const initialDisabledMeta = readMetaContent(doc, 'imp-disabled-plugins')
    .split(',')
    .map((s) => s.trim())
    .filter((s) => s.length > 0);
  const disabledPlugins = signal<readonly string[]>(
    Object.freeze(inlinePluginManifest ? [...inlinePluginManifest.disabled] : initialDisabledMeta),
  );
  const includeImplicitDeviceApi =
    options.loadPlugins !== false || options.backend?.settings?.getHello !== undefined;
  const hasImplicitProviderSetup = Boolean(
    includeImplicitDeviceApi && backend.settings.getHello && httpBackendClients.has(backend.settings.getHello),
  );
  if (explicitSettingsBoot && !disabledPlugins.peek().includes('workbench')) {
    void loadSettingsModule().catch(() => undefined);
    if (hasImplicitProviderSetup) void loadProviderOnboardingModule().catch(() => undefined);
  }

  const collectManifestPages = (
    entries: readonly WorkbenchPluginEntry[],
    disabledNames: readonly string[],
  ): readonly WorkbenchPageDescriptor[] => {
    const disabledSet = new Set(disabledNames);
    const out: WorkbenchPageDescriptor[] = [];
    for (const entry of entries) {
      if (entry.name !== 'workbench' && disabledSet.has(entry.name)) continue;
      for (const pg of entry.pages ?? []) out.push(pg);
    }
    return Object.freeze(out);
  };
  const normalizeInitialPages = (inputs: readonly WorkbenchPageInput[] | undefined): readonly WorkbenchPageDescriptor[] => {
    if (!inputs) return Object.freeze([]);
    const out: WorkbenchPageDescriptor[] = [];
    for (const raw of inputs) {
      const norm = normalizeWorkbenchPageInput(raw);
      if (norm) out.push(norm);
    }
    return Object.freeze(out);
  };
  const initialExplicitPages = normalizeInitialPages(options.initialPages);
  const manifestEntries = signal<readonly WorkbenchPluginEntry[]>(
    Object.freeze(inlinePluginManifest ? [...inlinePluginManifest.enabled] : []),
  );
  const manifestPages = signal<readonly WorkbenchPageDescriptor[]>(
    inlinePluginManifest
      ? collectManifestPages(inlinePluginManifest.enabled, inlinePluginManifest.disabled)
      : Object.freeze([]),
  );
  const runtimeRegisteredPages = signal<readonly WorkbenchPageDescriptor[]>(Object.freeze([]));
  const hasSyncManifest = inlinePluginManifest !== null || options.initialPages !== undefined || options.loadPlugins === false;
  const manifestHydrated = signal<boolean>(hasSyncManifest);

  const computePageRegistry = (
    mfPages: readonly WorkbenchPageDescriptor[],
    rtPages: readonly WorkbenchPageDescriptor[],
    disabled: readonly string[],
  ): WorkbenchPageRegistry => {
    const disabledSet = new Set(disabled);
    const candidates: WorkbenchPageDescriptor[] = [];
    let hasSettings = false;
    let hasDrafts = false;
    for (const pg of [...mfPages, ...initialExplicitPages, ...rtPages]) {
      if (pg.plugin !== 'workbench' && disabledSet.has(pg.plugin)) continue;
      if (pg.id === SETTINGS_PAGE_ID && pg.plugin === 'workbench') hasSettings = true;
      if (pg.id === DRAFTS_PAGE_ID && pg.plugin === 'workbench') hasDrafts = true;
      candidates.push(pg);
    }
    if (!hasSettings) candidates.push(SETTINGS_PAGE_DESCRIPTOR);
    if (!hasDrafts) candidates.push(DRAFTS_PAGE_DESCRIPTOR);
    return buildWorkbenchPageRegistry(resolveWorkbenchPages(candidates));
  };
  const pageRegistry = signal<WorkbenchPageRegistry>(
    computePageRegistry(manifestPages.peek(), runtimeRegisteredPages.peek(), disabledPlugins.peek()),
  );
  const enabledPages = computed<readonly WorkbenchPageDescriptor[]>(() => pageRegistry.value.pages);
  const emptyWorkbench = computed<boolean>(
    () => manifestHydrated.value && hasOnlySettingsPage(pageRegistry.value),
  );
  const configuredDefaultView = signal<string>(
    (() => {
      const raw = readMetaContent(doc, 'imp-default-view').toLowerCase();
      return raw && isValidPageId(raw) ? raw : '';
    })(),
  );

  // Strictly scoped headless ad-hoc stage (only when loadPlugins === false && initialPages === undefined && 0 registered pages).
  interface HeadlessStageState {
    readonly prefix: string;
    readonly primaryWidget: string;
    readonly detailWidget?: string;
    readonly adoptedView?: string;
  }
  const headlessStageEligible = (): boolean =>
    options.loadPlugins === false
    && options.initialPages === undefined
    && runtimeRegisteredPages.peek().length === 0;
  const headlessStage = signal<HeadlessStageState | null>(null);
  const headlessBootSettled = signal<boolean>(
    !(options.loadPlugins === false && options.initialPages === undefined && !hadExplicitView),
  );
  if (!headlessBootSettled.peek()) {
    queueMicrotask(() => {
      if (!ac.signal.aborted && !headlessBootSettled.peek()) headlessBootSettled.value = true;
    });
  }
  const getHeadlessAdoptedView = (): string | undefined => {
    const hs = headlessStage.peek();
    return hs && headlessStageEligible() ? hs.adoptedView : undefined;
  };
  const HEADLESS_STAGE_VIEW = '__headless__';
  const getActiveDetailParam = (p: WorkbenchParams): string => {
    const pg = pageRegistry.peek().byId.get(p.view);
    if (pg?.layout === 'split' && pg.detailParam) return pg.detailParam;
    const comp = activeComposer.peek();
    if (comp && comp.targetPageId === p.view && comp.detailParam) return comp.detailParam;
    const hs = headlessStage.peek();
    if (hs?.detailWidget && (p.view === hs.adoptedView || (!hadExplicitView && p.view === SETTINGS_PAGE_ID))) {
      return 'thread';
    }
    return '';
  };
  const findComposerOrThreadPage = (): { readonly pageId: string; readonly detailParam: string } | null => {
    const reg = pageRegistry.peek();
    const comp = activeComposer.peek();
    if (comp?.detailParam && reg.byId.has(comp.targetPageId)) {
      return { pageId: comp.targetPageId, detailParam: comp.detailParam };
    }
    const pg = reg.pages.find(isThreadSplitPage);
    return pg ? { pageId: pg.id, detailParam: 'thread' } : null;
  };
  const findTaskDetailPage = (): { readonly pageId: string; readonly detailParam: 'task' } | null => {
    const disabledSet = new Set(disabledPlugins.peek());
    for (const pg of pageRegistry.peek().pages) {
      if (
        pg.layout === 'split'
        && pg.detailParam === 'task'
        && (pg.plugin === 'workbench' || !disabledSet.has(pg.plugin))
      ) {
        return { pageId: pg.id, detailParam: 'task' };
      }
    }
    return null;
  };

  const asNum = (v: unknown): number => (typeof v === 'number' && v > 0 && Number.isFinite(v) ? v | 0 : 0);
  const mkInd = (tone: ChromeIndicatorTone, t: string, d: string, count?: number, cap = 99): ChromeIndicator => ({
    tone,
    ...(count ? { count, cap } : { glyph: tone === 'warn' ? 'triangle' : 'dot' }),
    tooltip: `${t}: ${d}`,
    ariaLabel: `${t} — ${d}`,
  });
  const warnInd = (n: number, t: string, one: string, many: string): ChromeIndicator | null =>
    n > 0 ? mkInd('warn', t, `${n} ${n === 1 ? one : many}`, n) : null;
  const summaryBadges: Record<string, (s: ChromeSummarySnapshot | null, t: string) => ChromeIndicator | null> = {
    tasks: (s, t) => {
      const k = s?.tasks ?? null;
      if (k?.['preset'] === 'none') return null;
      const count = asNum(k ? (k['hidden'] === true ? 0 : k['count']) : s?.activeTasks);
      if (!count) return null;
      const cap = asNum(k?.['cap']) || 99;
      const rt = String(k?.['tone'] ?? '');
      const tone = (/^(neutral|accent|ok|warn|danger)$/.test(rt) ? rt : 'accent') as ChromeIndicatorTone;
      const lb = trimStr(k?.['aria_label']) || `${t} · ${count} active`;
      return { tone, count, cap, tooltip: lb, ariaLabel: lb };
    },
    quota: (s, t) => formatQuotaSummaryIndicator(s?.extras?.['quota_top'], t),
    agents: (s, t) => {
      const c = s?.extras?.['agents_counts'];
      if (!isRecord(c)) return null;
      const w = asNum(c['working']);
      const on = asNum(c['online']);
      return w || on ? mkInd(w ? 'ok' : 'neutral', t, `${w} working, ${asNum(c['idle'])} idle (${on} online)`, w || on) : null;
    },
    diff: (s, t) => warnInd(asNum(s?.extras?.['diff_attention']), t, 'change needs review', 'changes need review'),
  };
  const badgeCache = new Map<string, { readonly title: string; readonly indicator: ReadonlySignal<ChromeIndicator | null> }>();
  const draftsCount = signal(0);
  const draftsIndicator = computed(() => formatDraftsNavIndicator(draftsCount.value));
  const pageHookStacks = signal<readonly { readonly plugin: string; readonly hook: WorkbenchPageRuntimeHook }[]>(
    Object.freeze([
      Object.freeze({
        plugin: 'workbench',
        hook: Object.freeze({ id: DRAFTS_PAGE_ID, indicator: draftsIndicator }),
      }),
    ]),
  );
  const rawPluginPageHooks = computed<ReadonlyMap<string, WorkbenchPageRuntimeHook>>(() => {
    const disabledSet = new Set(disabledPlugins.value);
    const reg = pageRegistry.value;
    const map = new Map<string, WorkbenchPageRuntimeHook>();
    for (const { plugin, hook } of pageHookStacks.value) {
      if (plugin !== 'workbench' && disabledSet.has(plugin)) continue;
      const owner = reg.byId.get(hook.id);
      if (owner && owner.plugin === plugin) map.set(hook.id, hook);
    }
    return map;
  });
  const readPageBadge = (s: ChromeSummarySnapshot | null, id: string, t: string): ChromeIndicator | null => {
    const pb = s?.extras?.['page_badges'];
    const ent = isRecord(pb) && Object.prototype.hasOwnProperty.call(pb, id) ? pb[id] : null;
    if (!isRecord(ent)) return null;
    const lbl = trimStr(ent['label']) || 'pending';
    return warnInd(asNum(ent['count']), t, lbl, lbl);
  };
  const pageHooks = computed<ReadonlyMap<string, WorkbenchPageRuntimeHook>>(() => {
    const disabledSet = new Set(disabledPlugins.value);
    const map = new Map<string, WorkbenchPageRuntimeHook>(rawPluginPageHooks.value);
    for (const pg of pageRegistry.value.pages) {
      if (pg.plugin === 'workbench' || disabledSet.has(pg.plugin)) continue;
      const reader = summaryBadges[pg.id];
      if (!reader && pg.nav === 'none') continue;
      let cached = badgeCache.get(pg.id);
      if (!cached || cached.title !== pg.title) {
        const id = pg.id, title = pg.title;
        cached = {
          title,
          indicator: computed(() => {
            const h = rawPluginPageHooks.value.get(id);
            if (h) return h.indicator ? h.indicator.value : null;
            return reader
              ? reader(chromeSummary.value, title)
              : readPageBadge(chromeSummary.value, id, title);
          }),
        };
        badgeCache.set(id, cached);
      }
      map.set(pg.id, { ...(map.get(pg.id) ?? { id: pg.id }), indicator: cached.indicator });
    }
    return map;
  });
  const composerStack = signal<readonly { readonly plugin: string; readonly composer: WorkbenchComposerContribution }[]>(Object.freeze([]));
  const activeComposer = computed<WorkbenchComposerContribution | null>(() => {
    const disabledSet = new Set(disabledPlugins.value);
    const reg = pageRegistry.value;
    for (let i = composerStack.value.length - 1; i >= 0; i--) {
      const entry = composerStack.value[i]!;
      if (entry.plugin !== 'workbench' && disabledSet.has(entry.plugin)) continue;
      if (reg.byId.get(entry.composer.targetPageId)?.plugin !== entry.plugin) continue;
      return entry.composer;
    }
    return null;
  });
  const pluginSlashAliases = signal<readonly { readonly plugin: string; readonly spec: SlashAliasSpec }[]>(Object.freeze([]));
  const activeSlashAliases = computed<readonly SlashAliasSpec[]>(() =>
    buildWorkbenchSlashAliases(pageRegistry.value, pageHooks.value, pluginSlashAliases.value, disabledPlugins.value),
  );
  const activeFocusChoices = computed<readonly FocusStepChoice[]>(() => {
    const reg = pageRegistry.value;
    const out: FocusStepChoice[] = [];
    for (const pg of reg.pages) {
      if (!pg.focus) continue;
      out.push({
        target: pg.id,
        desc: pg.description || `Focus ${pg.title}`,
      });
      if (!isPluginOmniboxEnabled(pg)) continue;
      for (const alias of pg.aliases) {
        if (!alias.omnibox) continue;
        out.push({
          target: alias.id,
          desc: alias.description || `Focus ${alias.title || pg.title}`,
        });
      }
    }
    out.push({
      target: 'omnibox',
      desc: 'Focus the bottom Omnibox input',
    });
    return Object.freeze(out);
  });
  const defaultViewOptions = computed<readonly SettingsDefaultViewOption[]>(() => {
    const reg = pageRegistry.value;
    const out: SettingsDefaultViewOption[] = [];
    for (const pg of reg.pages) {
      out.push({ value: pg.id, label: pg.title });
      for (const alias of pg.aliases) {
        if (!alias.omnibox) continue;
        out.push({ value: alias.id, label: alias.title || `${pg.title} (${alias.id})` });
      }
    }
    return Object.freeze(out);
  });

  const initialRoute = parseWorkbenchRoute(initialSearch, {
    pages: pageRegistry.peek(),
    defaultView: configuredDefaultView.peek(),
  });
  // Defer URL cleanup when plugins are still loading asynchronously without inline `#imp-mvp-plugins`
  // (including when `initialPages` is seeded but the requested `?view=` comes from `/api/mvp/plugins`)
  // so valid deep links resolve once `fetchPluginManifest()` arrives; rewrite immediately when hydrated.
  const deferAsyncManifestRoute =
    !hasSyncManifest
    || (options.loadPlugins !== false && inlinePluginManifest === null && initialRoute.shouldReplaceUrl && hadExplicitView);
  const pendingAsyncManifestSearch = deferAsyncManifestRoute ? new URLSearchParams(initialSearch) : null;
  if (!deferAsyncManifestRoute && initialRoute.shouldReplaceUrl) {
    const cleaned = serializeWorkbenchParams(
      initialSearch,
      initialRoute.params,
      pageRegistry.peek(),
      configuredDefaultView.peek(),
    );
    if (cleaned.toString() !== initialSearch.toString()) {
      urlDriver.write(cleaned, 'replace');
    }
  }

  const params = signal<WorkbenchParams>(initialRoute.params);
  const view = computed<WorkbenchViewId>(() => params.value.view);
  const thread = computed<string>(() => {
    const p = params.value;
    const comp = activeComposer.value;
    if (comp?.detailParam) return p[comp.detailParam] ?? '';
    const pg = pageRegistry.value.byId.get(p.view);
    if (pg?.detailParam === 'thread') return p['thread'] ?? '';
    return p['thread'] ?? '';
  });
  interface FeedScrollHost extends HTMLElement {
    saveScroll?: () => FeedScrollState | null;
    restoreScroll?: (state?: FeedScrollState | null) => boolean;
  }
  interface NavStackEntry {
    readonly params: WorkbenchParams;
    readonly scrollTop: number | null;
    readonly feedState: FeedScrollState | null;
    readonly focusEl: HTMLElement | null;
  }
  const navStack = signal<readonly NavStackEntry[]>([]);
  const isSplitDetailOpen = (
    pg: WorkbenchPageDescriptor | undefined,
    p: WorkbenchParams,
    hooks: ReadonlyMap<string, WorkbenchPageRuntimeHook> = pageHooks.peek(),
  ): boolean => {
    if (!pg || pg.layout !== 'split' || !pg.detailParam) return false;
    const hook = hooks.get(pg.id);
    if (hook?.isDetailOpen) return Boolean(hook.isDetailOpen(p));
    return isPageDetailOpen(pg, p);
  };
  const hasDetailRoute = (p: WorkbenchParams, reg: WorkbenchPageRegistry = pageRegistry.peek()): boolean => {
    const pg = reg.byId.get(p.view);
    if (!pg) {
      return Boolean((p['thread'] ?? '').length > 0);
    }
    if (isSplitDetailOpen(pg, p)) return true;
    for (const key of pg.unwindParams) {
      const val = p[key] ?? '';
      if (val !== '' && val !== pageParamDefault(pg, key)) return true;
    }
    return false;
  };
  const canGoBack = computed<boolean>(
    () => navStack.value.length > 0 || hasDetailRoute(params.value, pageRegistry.value),
  );
  const chipDismissed = signal<boolean>(false);
  const pageUnreadEvents = signal<ReadonlyMap<string, WorkbenchPageUnreadState>>(new Map());
  const pageUnread = computed<ReadonlyMap<string, WorkbenchPageUnreadState>>(() => {
    const reg = pageRegistry.value;
    const disabledSet = new Set(disabledPlugins.value);
    const evMap = pageUnreadEvents.value;
    const out = new Map<string, WorkbenchPageUnreadState>();
    for (const [pageId, st] of evMap) {
      const pg = reg.byId.get(pageId);
      if (!pg || (pg.plugin !== 'workbench' && disabledSet.has(pg.plugin))) continue;
      out.set(pageId, st);
    }
    return out;
  });
  const feedbackEnabled = signal<boolean>(true);
  const feedbackIncludeShot = signal<boolean>(true);
  const pendingRestartKeys = signal<readonly string[]>([]);
  const pendingRestartCount = computed<number>(() => pendingRestartKeys.value.length);
  const settingsSnapshot = signal<SettingsSnapshot | null>(null);
  const sparseSettingsSnapshots = new WeakSet<SettingsSnapshot>();
  const isFullSettingsSnapshot = (snap: SettingsSnapshot | null): snap is SettingsSnapshot =>
    snap !== null && !sparseSettingsSnapshots.has(snap);
  const settingsFullSnapshot = signal<SettingsSnapshot | null>(null);
  const stopSyncFullSettings = effect(() => {
    const cur = settingsSnapshot.value;
    if (cur === null || isFullSettingsSnapshot(cur)) {
      if (settingsFullSnapshot.peek() !== cur) settingsFullSnapshot.value = cur;
    }
  }, { lane: 'P0' });
  const stopSyncFullSettingsBack = effect(() => {
    const full = settingsFullSnapshot.value;
    if (full !== null && settingsSnapshot.peek() !== full && isFullSettingsSnapshot(settingsSnapshot.peek())) {
      settingsSnapshot.value = full;
    }
  }, { lane: 'P0' });
  ac.signal.addEventListener('abort', () => { stopSyncFullSettings(); stopSyncFullSettingsBack(); }, { once: true });
  const userNameMetaEl = doc.querySelector('meta[name="imp-user-name"]');
  const viewerPrincipalMetaEl = doc.querySelector('meta[name="imp-viewer-principal"]');
  const metaViewerPrincipal = trimStr(viewerPrincipalMetaEl?.getAttribute('content'));
  const initialViewerPrincipal = metaViewerPrincipal || trimStr(inlinePluginManifest?.viewerPrincipal);
  let viewerPrincipal = initialViewerPrincipal;
  const viewerFromHeader = userNameMetaEl?.getAttribute('data-source') === 'header';
  const initialUserNameMeta = sanitizeViewerUserName(userNameMetaEl?.getAttribute('content'))
    || sanitizeViewerUserName(inlinePluginManifest?.userName)
    || (isStaticShell ? sanitizeViewerUserName(bootSession?.userName) : '');
  const viewerUserName = signal<string>(initialUserNameMeta);
  let authRequired = inlinePluginManifest?.authRequired ?? bootSession?.authRequired ?? false;
  const authRequiredSig = signal<boolean>(authRequired);
  const setAuthRequired = (next: boolean): void => {
    const changed = authRequired !== next;
    authRequired = next;
    if (changed && prefetch.setScope({ principal: computePrincipalHash(viewerUserName.peek(), next, initialViewerPrincipal) })) {
      resetPrefetchHints();
      mruRoute = '';
    }
    if (next && !sseLive) {
      cancelNavIntentPrefetch?.();
      prefetch.setAuthState('unverified');
    } else if (!next && changed && !signedOut && !edgeAuthPaused && state.sync.peek().authRequired !== true) {
      prefetch.setAuthState('authenticated');
    }
    if (authRequiredSig.peek() !== next) authRequiredSig.value = next;
  };
  const swShellState = signal<WorkbenchSwShellState>(
    (
      options.connectEvents === false
      || options.backend !== undefined
      || !win?.navigator?.serviceWorker
      || isNativeZoneAOrigin(win.location?.origin)
    )
      ? { phase: 'skipped', uiVersion: null, reason: 'unsupported' }
      : { phase: 'idle', uiVersion: null },
  );
  let persistRequested = false;
  const requestStoragePersist = async (): Promise<boolean> => {
    try {
      const fn = win?.navigator?.storage?.persist;
      if (typeof fn !== 'function') return false;
      return Boolean(await fn.call(win!.navigator.storage));
    } catch {
      return false;
    }
  };
  const requestStoragePersistOnce = (): void => {
    if (!liveSync || persistRequested || signedOut || ac.signal.aborted) return;
    persistRequested = true;
    void requestStoragePersist();
  };
  const storeId = 'default';
  const principalHash = isStaticShell && !userNameMetaEl && !viewerPrincipalMetaEl && !inlinePluginManifest?.userName && !inlinePluginManifest?.viewerPrincipal && bootSession?.principalHash
    ? bootSession.principalHash
    : computePrincipalHash(initialUserNameMeta, authRequired, initialViewerPrincipal);
  const gSym = globalThis as Record<symbol, unknown>;
  const prefetch = createPrefetchScheduler({
    client,
    cache: readCache ?? undefined,
    scope: { instanceId, principal: principalHash, storeId },
    authState: authRequired ? 'unverified' : 'authenticated',
    hostConstraints: gSym[Symbol.for('imp.prefetch.hint.v1')] as HostConstraintHint | undefined,
    bootQuiescent: false,
  });
  gSym[PREFETCH_SYMBOL] = prefetch;
  doc.addEventListener('pointermove', (ev: PointerEvent) => {
    if (ev.pointerType !== 'touch') prefetch.recordPointer(ev.clientX, ev.clientY);
  }, { passive: true, signal: ac.signal });
  const mruKey = (): string => `imp-ui-v2:mru:${instanceId}:${prefetch.scope.principal}:${prefetch.scope.storeId}`;
  const idleHints = { unread_channel: '', needs_you: '' };
  let mruRoute = '', lastIdleWarmSig = '', bootQuiescentDone = false;
  const bootFetchDone = signal<boolean>(true);
  let scheduleIdleWarm: (() => void) | null = null;
  if (enableReadCache) {
    try {
      const raw = safeLocalStorage?.getItem(mruKey())?.trim().toLowerCase() ?? '';
      if (/^[a-z0-9][a-z0-9_-]{0,47}$/.test(raw)) mruRoute = raw;
    } catch { /* ignore */ }
  }
  const resetPrefetchHints = (): void => { idleHints.unread_channel = idleHints.needs_you = lastIdleWarmSig = ''; };
  const pfExpire = (out?: boolean): void => {
    cancelNavIntentPrefetch?.();
    resetPrefetchHints();
    if (out) prefetch.setScope({ principal: '', storeId: '' });
    prefetch.setAuthState('expired');
  };
  const pfAuth = (): void => { if (!signedOut) { prefetch.setAuthState('authenticated'); scheduleIdleWarm?.(); } };
  const setIdleWarmHint = (kind: 'unread_channel' | 'needs_you', value: string | null): void => {
    const v = (value ?? '').trim();
    if (idleHints[kind] !== v) { idleHints[kind] = v; scheduleIdleWarm?.(); }
  };
  let bottombarRef: MountedWorkbenchBottombar | null = null;
  let clearLiveUnreadEventsRef: (() => void) | null = null;
  let badgeCacheDisabled = false;
  const badgeCacheKey = `imp-ui-v2:badges:${instanceId}:${principalHash}:${storeId}`;
  const clearBadgeCache = (clearOpts?: { readonly disable?: boolean }): void => {
    if (clearOpts?.disable) badgeCacheDisabled = true;
    clearLiveUnreadEventsRef?.();
    bottombarRef?.clearSeededBadges(clearOpts);
    mruRoute = '';
    try { safeLocalStorage?.removeItem(badgeCacheKey); safeLocalStorage?.removeItem(mruKey()); } catch { /* ignore */ }
  };
  let knownSchemaVersion = initialSchemaMeta ?? bootSession?.schemaVersion ?? 1;
  let coldUnboundSchema = initialSchemaMeta === undefined && bootSession?.schemaVersion === undefined;
  let adoptColdSchemaPages = false;
  let knownBootUrl = bootSession?.bootUrl ?? '';
  let swHandle: SwHandle | null = null;
  let stagedSwVersion: string | null = null;
  let triggerSwPrecache: ((forceFetch?: boolean) => Promise<void>) | null = null;
  let iosWarmer: IosShellWarmer<WorkbenchPluginManifest> | null = null;
  let nativeBridge: NativePlatformBridge | null = null;
  let approvals: WorkbenchApprovalsController | null = null;
  let constructHostRef: WorkbenchConstructHost | null = null;
  let constructBootstrapHydrated = false;
  let bootstrapFailed = false;
  let stopApprovalsLink: (() => void) | null = null;
  let stopQueuedCountEffect: (() => void) | null = null;
  let lastReloadTriggered = false;
  let offlineCache: OfflineCache | null = null;
  let idbStorage: IdbStorage | null = null;
  let pushCtrl: PushController | null = null;
  let pushCtrlPromise: Promise<PushController> | null = null;
  let nativeOutboxBridge: NativeOutboxBridge | null = null;
  let nativeOutboxPromise: Promise<NativeOutboxBridge | null> | null = null;
  let nativeOutboxBootDrain: Promise<unknown> | null = null;
  let ensureNativeOutboxBridgeRef: (() => Promise<NativeOutboxBridge | null>) | null = null;
  let dispatchStateTabMsg: ((data: unknown) => void) | null = null;
  const stagedDelta = signal<StagedDeltaRecord | null>(null);
  let stagedDeltaHeadSeq = 0;
  let drainSwStagedDeltaRef: (() => void) | null = null;
  let stopBgOutboxSyncEffect: (() => void) | null = null;
  let unsubNativeStagedDelta: (() => void) | null = null;
  const clearStagedDelta = (persist: boolean): void => {
    stagedDelta.value = null;
    stagedDeltaHeadSeq = 0;
    if (persist && idbStorage) void idbStorage.saveLocal(SW_STAGED_DELTA_KEY, undefined).catch(() => undefined);
  };
  let destroySelf: (() => void) | null = null;
  const renderSignedOutScreen = (): void => {
    root.replaceChildren();
    const box = doc.createElement('main');
    box.dataset['impSignedOut'] = '1';
    const p = doc.createElement('p');
    p.textContent = 'Signed out. Connect to sign in again.';
    const btn = doc.createElement('button');
    btn.type = 'button';
    btn.textContent = 'Sign in';
    btn.addEventListener('click', () => {
      if (win && !options.url) {
        try { win.location.replace(`${basePath}/`); } catch { /* ignore */ }
      }
    });
    box.append(p, btn);
    root.appendChild(box);
  };
  const FEEDBACK_DESTINATION_STORAGE_KEY = 'imp.wb.feedback_destination.v1';
  const FEEDBACK_CHECKED_STORAGE_KEY = 'imp.wb.feedback_checked.v1';
  const readCachedFeedbackDestination = (): boolean => {
    try { return getWebStorage('local', win ?? null)?.getItem(FEEDBACK_DESTINATION_STORAGE_KEY) === '1'; } catch { return false; }
  };
  const hasCheckedFeedbackDestination = (): boolean => {
    try { return getWebStorage('local', win ?? null)?.getItem(FEEDBACK_CHECKED_STORAGE_KEY) === '1'; } catch { return false; }
  };
  const writeCachedFeedbackDestination = (hasDestination: boolean): void => {
    try {
      const ls = getWebStorage('local', win ?? null);
      if (hasDestination) ls?.setItem(FEEDBACK_DESTINATION_STORAGE_KEY, '1');
      else ls?.removeItem(FEEDBACK_DESTINATION_STORAGE_KEY);
      ls?.setItem(FEEDBACK_CHECKED_STORAGE_KEY, '1');
      ls?.removeItem('imp.wb.feedback_script.v1');
    } catch { /* storage unavailable */ }
  };
  let feedbackPluginEnabled = inlinePluginManifest
    ? !inlinePluginManifest.disabled.includes('feedback')
    : !initialDisabledMeta.includes('feedback');
  let manifestFeedbackDestination: boolean | undefined = inlinePluginManifest?.feedbackDestination;
  const resolvePreSettingsFeedbackDestination = (): boolean =>
    manifestFeedbackDestination !== undefined ? manifestFeedbackDestination : readCachedFeedbackDestination();
  if (!feedbackPluginEnabled) feedbackEnabled.value = resolvePreSettingsFeedbackDestination();
  const feedbackSlotReserved = signal<boolean>(
    options.connectEvents !== false && options.backend === undefined
    && !feedbackEnabled.peek()
    && manifestFeedbackDestination === undefined
    && !hasCheckedFeedbackDestination(),
  );
  const syncPhase = signal<'live' | 'reconnecting' | 'offline'>(
    win?.navigator && win.navigator.onLine === false ? 'offline' : 'live',
  );
  let sseLive = false;
  let lastBootId = '';
  const lastRevEpoch = new Map<string, string>();
  let forcedOffline = false;
  const isClientOffline = (): boolean => {
    if (forcedOffline || syncPhase.peek() === 'offline') return true;
    if (sseLive) return false;
    return win?.navigator ? win.navigator.onLine === false : false;
  };
  const lastSeq = signal<number>(0);
  const viewportWidth = signal<number>(win?.innerWidth ?? 1440);
  const viewportMode = signal<ViewportTier>(resolveViewportTier(win?.innerWidth ?? 1440));
  const keyboardOpen = signal<boolean>(false);
  const initialBuildMeta = readMetaContent(doc, 'imp-ui-build-id');
  const initialManifestMeta = readMetaContent(doc, 'imp-asset-manifest');
  const hasExplicitLoadedBuildId = Boolean(options.uiVersion || initialBuildMeta || initialManifestMeta);
  const loadedUiBuildId = options.uiVersion ?? (initialBuildMeta || initialManifestMeta || 'mvp');
  let uiVersion = loadedUiBuildId;
  const initialManifestHash = HEX16_RE.test(initialManifestMeta) ? initialManifestMeta : '';
  let latestAssetManifestHash = initialManifestHash;
  let latestManifestBuildId = loadedUiBuildId;
  const fetchServerVersion = async (
    timeoutMs = 0,
  ): Promise<(HotReloadVersionInfo & { readonly assetManifestHash?: string }) | null> => {
    if (ac.signal.aborted || (!options.client && typeof globalThis.fetch !== 'function')) return null;
    const reqAc = timeoutMs > 0 ? new AbortController() : null;
    const onAbort = (): void => reqAc?.abort();
    const timer = reqAc ? setTimeout(onAbort, timeoutMs) : undefined;
    if (reqAc) ac.signal.addEventListener('abort', onAbort, { once: true });
    try {
      const r = await client.fetch('/api/version', {
        cache: 'no-store',
        signal: reqAc ? reqAc.signal : ac.signal,
      });
      if (!r.ok) return null;
      const d: unknown = await r.json().catch(() => null);
      if (!isRecord(d)) return null;
      const suSt = isRecord(d['server_update']) ? d['server_update']['status'] : '';
      if (
        isRecord(d['catalog']) || isRecord(d['maintenance']) || isRecord(d['rollback_alert']) ||
        'lkg_slot' in d || isRecord(d['slots']) || suSt === 'update_available' || suSt === 'updating' ||
        (Array.isArray(d['plugins']) && d['plugins'].some((p) => isRecord(p) && p['enabled'] !== false && p['status'] === 'update_available')) ||
        (unifiedUpdates && unifiedUpdates.state.peek().catalog !== null)
      ) {
        withUnifiedUpdates((u) => u.applyVersionPayload(d));
      }
      const manifestHashRaw =
        typeof d['asset_manifest_hash'] === 'string' ? d['asset_manifest_hash'].trim().toLowerCase() : '';
      const manifestHash = HEX16_RE.test(manifestHashRaw) ? manifestHashRaw : '';
      const id =
        (typeof d['ui_build_id'] === 'string' && d['ui_build_id'].trim()) ||
        manifestHash ||
        '';
      if (!id) return null;
      uiVersion = id;
      if (manifestHash) {
        latestAssetManifestHash = manifestHash;
        latestManifestBuildId = id;
      }
      const cssId = trimStr(d['css_build_id']);
      return {
        uiBuildId: id,
        ...(cssId ? { cssBuildId: cssId } : {}),
        ...(manifestHash ? { assetManifestHash: manifestHash } : {}),
      };
    } finally {
      if (timer !== undefined) clearTimeout(timer);
      if (reqAc) ac.signal.removeEventListener('abort', onAbort);
    }
  };
  const updateAvailableBuildId = signal<string | null>(null);
  const catalogUpdateCount = signal<number>(0);
  const serverUpdatingSig = signal<boolean>(false);
  let unifiedUpdates: ReturnType<LazyVersionsModule['createUnifiedUpdateController']> | null = null;
  let stopUnifiedUpdates: (() => void) | null = null;
  let inUnifiedSync = false;
  let openUpdatesSettings: () => void = () => {};
  let updateToastEl: ImpToast | null = null;
  let updateToastBuildId: string | null = null;
  let flushDraftStore: (() => void) | null = null;
  const shortRev = (v: string): string => (/^[0-9a-f]{12,}$/i.test(v) ? v.slice(0, 8) : v);
  const getUpdateApprover = (): string | null => initialViewerPrincipal || viewerUserName.peek() || null;

  const clearUpdateToast = (): void => {
    const el = updateToastEl;
    updateToastEl = null;
    updateToastBuildId = null;
    if (el) {
      delete el.dataset['impUpdateToast'];
      if (!el.dismissed) {
        try { el.dismiss('programmatic'); } catch { /* ignore disconnected toast */ }
      }
    }
  };

  const initUnifiedUpdates = (mod: LazyVersionsModule): ReturnType<LazyVersionsModule['createUnifiedUpdateController']> | null => {
    if (unifiedUpdates) return unifiedUpdates;
    if (ac.signal.aborted || signedOut) return null;
    const api = mod.createHttpVersionsApi(client);
    const ctrl = mod.createUnifiedUpdateController({
      getLoadedUiBuildId: () => hotReload.loadedBuildId(),
      storage: safeSessionStorage,
      persistentStorage: safeLocalStorage,
      storageKey: wbStorageKey(instanceId, 'dismissedUpdateRevision'),
      skipStorageKey: wbStorageKey(instanceId, 'skippedUpdateRevision'),
      isOffline: isClientOffline,
      onDismissUiBuild: (id) => {
        if (inUnifiedSync) return;
        inUnifiedSync = true;
        try { hotReload.dismissUpdate(id); } finally { inUnifiedSync = false; }
      },
      onServerBuild: (id, cssOnly) => {
        if (inUnifiedSync) return;
        inUnifiedSync = true;
        try { hotReload.handleServerBuild(id, { cssOnly }); } finally { inUnifiedSync = false; }
      },
      onPrompt: (spec) => {
        if (ac.signal.aborted || signedOut || isClientOffline()) return;
        updateToastBuildId = spec.uiBuildId;
        updateToastEl = mod.showUnifiedUpdateToast({
          document: doc,
          spec,
          existing: updateToastEl,
          signal: ac.signal,
          onAction: (s) => {
            updateToastEl = null;
            updateToastBuildId = null;
            if (s.actionKind === 'refresh_ui') { void hotReload.manualReload(); return; }
            const cat = ctrl.state.peek().catalog;
            if (s.actionKind === 'review_server' && cat) {
              void mod.runConfirmedServerUpdate({ api, updates: ctrl, mode: cat.mode, server: cat.server, approvedBy: getUpdateApprover(), ...(doc.body ? { host: doc.body } : {}), signal: ac.signal });
              return;
            }
            if (s.actionKind === 'update_package' && s.packageName && cat) {
              const pkg = cat.packages.find((p) => p.name === s.packageName);
              if (pkg) { void mod.runConfirmedPackageUpdate({ api, updates: ctrl, pkg, approvedBy: getUpdateApprover(), ...(doc.body ? { host: doc.body } : {}), signal: ac.signal }); return; }
            }
            openUpdatesSettings();
          },
          onDismiss: (s, skip) => {
            updateToastEl = null;
            updateToastBuildId = null;
            ctrl.dismissPrompt({ revisionKey: s.revisionKey, skip });
          },
        });
      },
      onClearPrompt: clearUpdateToast,
    });
    unifiedUpdates = ctrl;
    const pendingUi = updateAvailableBuildId.peek();
    if (pendingUi) {
      if (readStorageKey(safeSessionStorage, wbStorageKey(instanceId, 'dismissedUpdateBuildId')) === pendingUi) {
        ctrl.dismissPrompt({ revisionKey: `${pendingUi}||` });
      }
      ctrl.setUiUpdate(pendingUi);
    }
    stopUnifiedUpdates = effect(() => {
      const st = ctrl.state.value;
      const cnt = st.hasNonUiUpdate ? st.totalUpdates : 0;
      if (catalogUpdateCount.peek() !== cnt) catalogUpdateCount.value = cnt;
      if (serverUpdatingSig.peek() !== st.reconnecting) serverUpdatingSig.value = st.reconnecting;
    });
    return ctrl;
  };

  const withUnifiedUpdates = (fn: (u: ReturnType<LazyVersionsModule['createUnifiedUpdateController']>) => void): void => {
    if (ac.signal.aborted || signedOut) return;
    const ready = unifiedUpdates ?? (loadedVersionsModule ? initUnifiedUpdates(loadedVersionsModule) : null);
    if (ready) { fn(ready); return; }
    void loadVersionsModule().then((m) => {
      const u = initUnifiedUpdates(m);
      if (u) fn(u);
    }).catch(() => undefined);
  };

  const showUpdateToast = (buildId: string): void => {
    if (ac.signal.aborted || signedOut || isClientOffline() || !doc.body) return;
    if (unifiedUpdates) {
      if (!inUnifiedSync) unifiedUpdates.setUiUpdate(buildId);
      return;
    }
    const cur = shortRev(hotReload.loadedBuildId());
    const desc = cur ? `${cur} -> ${shortRev(buildId)} (instant refresh, chats stay live)` : 'Instant refresh, chats stay live';
    if (updateToastEl && !updateToastEl.dismissed && updateToastEl.isConnected) {
      updateToastBuildId = buildId;
      updateToastEl.description = desc;
      updateToastEl.dataset['impUpdateBuildId'] = buildId;
      return;
    }
    clearUpdateToast();
    updateToastBuildId = buildId;
    let el: ImpToast;
    try {
      el = toast({
        title: 'UI update available',
        description: desc,
        tone: 'info',
        durationMs: 0,
        action: {
          label: 'Refresh UI',
          onAction: () => {
            delete el.dataset['impUpdateToast'];
            if (updateToastEl === el) {
              updateToastEl = null;
              updateToastBuildId = null;
            }
            void hotReload.manualReload();
          },
        },
        document: doc,
      });
    } catch {
      updateToastBuildId = null;
      return;
    }
    el.dataset['impUpdateToast'] = 'true';
    el.dataset['impUpdateTier'] = 'seamless_ui_reload';
    el.dataset['impUpdateBuildId'] = buildId;
    const acts = el.querySelector<HTMLElement>('.imp-toast-actions');
    if (acts) {
      const later = doc.createElement('button');
      later.type = 'button';
      later.className = 'imp-toast-btn';
      later.dataset['kind'] = 'later';
      later.dataset['action'] = 'dismiss-update-later';
      later.textContent = 'Later';
      later.addEventListener('click', () => el.dismiss('close-button'), { signal: ac.signal });
      acts.insertBefore(later, acts.querySelector('[data-kind="action"]'));
    }
    updateToastEl = el;
    el.addEventListener(
      'imp-dismiss',
      (ev: Event) => {
        delete el.dataset['impUpdateToast'];
        if (updateToastEl !== el || unifiedUpdates) return;
        const reason = (ev as CustomEvent<{ readonly reason?: string }>).detail?.reason;
        const dismissedBuild = updateToastBuildId ?? buildId;
        updateToastEl = null;
        updateToastBuildId = null;
        if (reason !== 'action' && reason !== 'evict') {
          hotReload.dismissUpdate(dismissedBuild);
        }
      },
      { once: true, signal: ac.signal },
    );
  };

  let stylesheetRecovery: StylesheetRecoveryController | null = null;
  let releaseCssBootHold: () => void = () => {};
  let manifestLoadedForCss = Boolean(inlinePluginManifest) || options.loadPlugins === false;
  const triggerStylesheetRecovery = (refreshManifest = true): void => {
    if (win && stylesheetRecovery?.hasUnloadedStyles()) {
      void stylesheetRecovery.recover({ resetBackoff: true, refreshManifest });
    }
  };

  const hotReload = createHotReloadController({
    loadedBuildId: loadedUiBuildId,
    hasExplicitLoadedId: hasExplicitLoadedBuildId,
    flushDraft: () => {
      omniboxRef?.flushActiveDraft();
      flushDraftStore?.();
    },
    swapStylesheets: (cssBuildId) => {
      if (stylesheetRecovery) {
        void stylesheetRecovery.swapForCssBuild(cssBuildId);
      } else {
        swapStylesheetsInPlace(doc, cssBuildId, { signal: ac.signal });
      }
    },
    performReload: async () => {
      lastReloadTriggered = false;
      const doReload = (): void => {
        lastReloadTriggered = true;
        if (win && !options.url) {
          try {
            if (hasShellWarm) win.location.replace(`${basePath}/`);
            else win.location.reload();
          } catch {
            /* ignore non-navigable harnesses */
          }
        }
      };
      let offlineNow = isClientOffline();
      let newerUnstaged = false;
      let effectiveStaged = stagedSwVersion;
      if (!offlineNow && (swHandle?.supported || (hasShellWarm && !isHotReload))) {
        try {
          const r = await client.fetch('/api/version', { cache: 'no-store', signal: ac.signal });
          if (r.ok) {
            const d: unknown = await r.json().catch(() => null);
            const srv = isRecord(d) && trimStr(d['ui_build_id']);
            if (srv && srv !== effectiveStaged) {
              if (effectiveStaged) {
                effectiveStaged = null;
                stagedSwVersion = null;
              }
              if (srv !== hotReload.loadedBuildId()) newerUnstaged = true;
            }
          } else if (!effectiveStaged) {
            offlineNow = true;
          }
        } catch {
          if (!effectiveStaged) offlineNow = true;
        }
      }
      await clearSwCachesAndReload({
        serviceWorker: win?.navigator?.serviceWorker ?? null,
        caches: win?.caches ?? null,
        offline: offlineNow,
        onOffline: async () => {
          try {
            const r = await client.fetch('/api/version', { cache: 'no-store', signal: ac.signal });
            if (r.ok) {
              syncPhase.value = 'live';
              doReload();
            }
          } catch {
            /* stay on cached offline shell without clearing SW caches */
          }
        },
        stagedVersion: effectiveStaged,
        ...(swHandle ? { activateVersion: (v: string) => swHandle!.activate(v) } : {}),
        preserveV2: !newerUnstaged && Boolean(swHandle?.supported),
        instanceId,
        reload: doReload,
      });
      return lastReloadTriggered;
    },
    storageKey: wbStorageKey(instanceId, 'dismissedUpdateBuildId'),
    isOffline: isClientOffline,
    onServerBuild: (ver) => {
      if (stagedSwVersion && stagedSwVersion !== ver) stagedSwVersion = null;
      if (triggerSwPrecache) void triggerSwPrecache(true);
      iosWarmer?.schedule({ reason: 'version_change', forceFetch: true, hintUiVersion: ver });
    },
    onPromptUpdate: showUpdateToast,
    onClearUpdatePrompt: () => {
      if (unifiedUpdates) {
        if (!inUnifiedSync && updateAvailableBuildId.peek() === null) unifiedUpdates.setUiUpdate(null);
      } else {
        clearUpdateToast();
      }
    },
    updateAvailable: updateAvailableBuildId,
    storage: safeSessionStorage,
    fetchVersion: async () => {
      const info = await fetchServerVersion();
      if (!info) return null;
      return info.cssBuildId ? { uiBuildId: info.uiBuildId, cssBuildId: info.cssBuildId } : { uiBuildId: info.uiBuildId };
    },
  });

  const stopUpdateOfflineEffect = effect(() => {
    if (syncPhase.value === 'offline') {
      untrack(() => { hotReload.handleOffline(); unifiedUpdates?.handleOffline(); });
    }
  });

  const isCurrentUiVersion = (ver: string): boolean =>
    ver === hotReload.loadedBuildId() ||
    (initialBuildMeta.length > 0 && ver === initialBuildMeta) ||
    (initialManifestMeta.length > 0 && ver === initialManifestMeta);

  observeServiceWorkerUpdates({
    serviceWorker: win?.navigator?.serviceWorker ?? null,
    isCurrentVersion: isCurrentUiVersion,
    onUpdateReady: (ver) => {
      if (ver === 'sw-waiting') {
        if (isClientOffline()) return;
        if (liveSync) {
          // `/sw.js` uses `skipWaiting()` and embeds `__IMP_UI_VERSION__`, so CSS-only
          // edits transiently fire `installed` -> `sw-waiting`. Verify `/api/version` so
          // CSS-only swaps stay silent and non-CSS updates prompt with their real build ID.
          void hotReload.checkVersionOnResume(true);
          return;
        }
      }
      const outcome = hotReload.notifyStagedUpdate(ver);
      if (outcome === 'prompted' || outcome === 'dismissed') stagedSwVersion = ver;
    },
    signal: ac.signal,
  });

  const widgetRegistry = signal<Readonly<Record<string, WorkbenchWidgetMount>>>(Object.freeze({}));
  const pluginsSettled = signal<boolean>(options.loadPlugins === false);
  const activePluginsSettled = signal<boolean>(options.loadPlugins === false);
  const settledPluginNames = signal<ReadonlySet<string>>(new Set());
  const isPluginAssetUrl = (u: string): boolean => client.isPluginAssetUrl(u);
  const deferredComposerPlugins = computed<readonly string[]>(() =>
    options.loadPlugins === false
      ? Object.freeze([])
      : resolveDeferredComposerPlugins(
          manifestEntries.value,
          disabledPlugins.value,
          settledPluginNames.value,
          isPluginAssetUrl,
        ),
  );
  const composerPending = computed<boolean>(
    () => activeComposer.value === null && deferredComposerPlugins.value.length > 0,
  );
  let promotePluginForView: ((viewId: string) => void) | null = null;
  let ensurePluginLoadedRef: ((pluginName: string) => Promise<boolean>) | null = null;
  let retryPluginByNameRef: ((pluginName: string) => Promise<boolean>) | null = null;
  const retryActiveFailedPlugin = (): void => {
    const pg = pageRegistry.peek().byId.get(params.peek().view);
    if (pg && pg.plugin !== 'workbench' && failedPluginNames.peek().includes(pg.plugin)) void retryPluginByNameRef?.(pg.plugin);
  };
  let ensureComposerRef: (() => Promise<boolean>) | null = null;
  let ensureOmniboxPluginsRef: (() => Promise<boolean>) | null = null;
  let lazyComposerPromoted = false;
  let channelsReadyDone = false;
  let channelsReadyInflight: Promise<void> | null = null;
  const kickComposer = (): void => {
    if (composerPending.peek() || (options.loadPlugins !== false && !manifestHydrated.peek())) {
      void ensureComposerRef?.();
    }
  };
  let isPluginLoadedRef: ((pluginName: string) => boolean) | null = null;
  let cancelNavIntentPrefetch: (() => void) | null = null;
  let promotePluginForCommand: ((commandId: string) => Promise<boolean> | null) | null = null;
  let ensureSettingsHydratedRef: (() => Promise<SettingsSnapshot | null>) | null = null;
  let refreshSettingsVersionsRef: ((force?: boolean) => void) | null = null;
  let versionsDirty = false;
  let resetSettingsRemoteStateRef: ((wipeLive: boolean) => void) | null = null;
  let invalidateProvidersCacheRef: ((clearEntry: boolean) => void) | null = null;
  let reconcileManifestRef: (() => Promise<void>) | null = null;
  let primeSettingsAuxRef: (() => Promise<void>) | null = null;
  let resetKeepAliveDetailsRef: ((remountActive?: boolean) => void) | null = null;
  let resetAttachmentRecentsRef: (() => void) | null = null;
  let wipeComputerRef: (() => void) | null = null;
  let resolveComputerConfirmRef: ((intent: ConfirmIntent) => ConfirmIntent | null) | null = null;
  let abortComputerConfirm: (() => void) | null = null;
  let cuFrameBridgeRef: FrameHostBridge | null = null;
  let releaseWarmAttachmentPreviewsRef: (() => void) | null = null;
  let cancelDeferredRecents: (() => void) | null = null;
  let recentScopeEpoch = 0;
  let recentIdlePrefetched = false;
  let pendingRecentSnap: readonly OmniboxRecentAttachment[] | null = null;
  const bootstrapSettled = signal<boolean>(false);
  const chromeSlots = signal<readonly ChromeSlotContribution[]>([]);
  const extraProviders = signal<readonly OmniboxProvider[]>([]);
  const explicitMentions = signal<boolean>(options.initialMentions !== undefined);
  const manifestAttachmentSources = signal<readonly OmniboxAttachmentSource[]>(Object.freeze([]));
  const storeAttachmentSources = signal<readonly OmniboxAttachmentSource[]>(Object.freeze([]));
  const pluginAttachmentSources = signal<readonly OmniboxAttachmentSource[]>(Object.freeze([]));
  const attachmentSources = computed(() =>
    mergeAttachmentSources(
      storeAttachmentSources.value.length > 0
        ? [...manifestAttachmentSources.value, ...storeAttachmentSources.value]
        : manifestAttachmentSources.value,
      pluginAttachmentSources.value,
      disabledPlugins.value,
    ),
  );
  let attSourcesSeq = 0;
  const hasCustomFetchAttachmentSources = typeof options.backend?.fetchAttachmentSources === 'function';
  const canFetchAttachmentSources = options.loadPlugins !== false || hasCustomFetchAttachmentSources;
  const refreshAttachmentSources = async (): Promise<void> => {
    if (!canFetchAttachmentSources || ac.signal.aborted) return;
    const seq = ++attSourcesSeq;
    try {
      if (directStoreReady) await directStoreReady.catch(() => null);
      if (ac.signal.aborted || seq !== attSourcesSeq) return;
      const isDirectStoreSources = dsActive && !hasCustomFetchAttachmentSources;
      const next = await backend.fetchAttachmentSources();
      if (ac.signal.aborted || seq !== attSourcesSeq) return;
      if (isDirectStoreSources) {
        // Direct-store reads only dynamic `attachment_source` nodes; keep manifest-declared
        // sources (e.g. `fs:files` from /api/mvp/plugins) intact and never un-disable plugins.
        storeAttachmentSources.value = Object.freeze([...next]);
        return;
      }
      let nextDisabled: readonly string[] | null = null;
      if (pluginAttachmentSources.peek().length > 0 && options.loadPlugins !== false && !hasCustomFetchAttachmentSources) {
        const manifest = await backend.fetchPluginManifest();
        if (ac.signal.aborted || seq !== attSourcesSeq) return;
        if (manifest.attachmentSources !== undefined) {
          nextDisabled = Object.freeze([...manifest.disabled]);
        }
      }
      batch(() => {
        const baseDisabled = nextDisabled ?? disabledPlugins.peek();
        if (next.length > 0 && baseDisabled.length > 0) {
          const activeNames = new Set<string>();
          for (const s of next) {
            activeNames.add(s.plugin);
            if (s.group) activeNames.add(s.group);
          }
          const filtered = baseDisabled.filter((name) => !activeNames.has(name));
          if (filtered.length !== disabledPlugins.peek().length || nextDisabled !== null) {
            disabledPlugins.value = Object.freeze(filtered);
          }
        } else if (nextDisabled !== null) {
          disabledPlugins.value = nextDisabled;
        }
        manifestAttachmentSources.value = Object.freeze([...next]);
      });
    } catch {
      // Preserve last known attachment sources on transient refresh failure.
    }
  };
  const mentionCandidates = signal<readonly MentionCandidate[]>(options.initialMentions ?? []);
  const agentMentionNodeIds = new Map<string, string>();
  const sameMentions = (a: readonly MentionCandidate[], b: readonly MentionCandidate[]): boolean =>
    a.length === b.length && a.every((x, i) => {
      const y = b[i]!;
      return x.id === y.id && x.kind === y.kind && x.online === y.online && x.role === y.role && x.status === y.status;
    });
  const removeAgentMention = (nodeId: string): void => {
    const mapped = agentMentionNodeIds.get(nodeId);
    agentMentionNodeIds.delete(nodeId);
    if (explicitMentions.peek()) return;
    const targetId = (mapped ?? nodeId.trim().replace(/^(?:@+|agent:|human:)+/i, '').trim()).toLowerCase();
    if (!targetId) return;
    const cur = mentionCandidates.peek();
    const agents = cur.filter((m) => m.kind === 'agent');
    const kept = agents.filter((m) => m.id.toLowerCase() !== targetId);
    if (kept.length === agents.length) return;
    const next = withRoleMentions(kept);
    if (!sameMentions(cur, next)) mentionCandidates.value = next;
  };
  const applyNodeToShellSignals = (
    node: ShellUnreadNodeInput,
  ): void => {
    if (node.deleted) {
      removeAgentMention(node.id);
      return;
    }
    if (node.tags.includes('actor') && node.tags.includes('agent')) {
      if (!explicitMentions.peek()) {
        const parsed = parseAgentMention(node);
        if (!parsed) {
          removeAgentMention(node.id);
        } else {
          const prevMapped = agentMentionNodeIds.get(node.id)?.toLowerCase();
          agentMentionNodeIds.set(node.id, parsed.id);
          const cur = mentionCandidates.peek();
          const key = parsed.id.toLowerCase();
          const agents = cur.filter((m) => m.kind === 'agent' && m.id.toLowerCase() !== key && m.id.toLowerCase() !== prevMapped);
          const next = withRoleMentions([...agents, parsed]);
          if (!sameMentions(cur, next)) mentionCandidates.value = next;
        }
      }
    } else if (agentMentionNodeIds.has(node.id) || node.id.startsWith('agent:')) {
      removeAgentMention(node.id);
    }
  };
  const detailOriginButtons = new Map<string, HTMLElement>();

  const pluginShortcuts = computed<readonly WorkbenchPluginShortcutDecl[]>(() =>
    collectPluginShortcuts(manifestEntries.value, disabledPlugins.value),
  );
  const openFeedbackChord = signal<string>(DEFAULT_OPEN_FEEDBACK_CHORD);
  const openSettingsChord = signal<string>(DEFAULT_OPEN_SETTINGS_CHORD);
  const viewSlotChords = signal<readonly string[]>(Object.freeze(VIEW_SLOT_NUMBERS.map(() => '')));
  const userBindings = signal<Readonly<Record<string, string>>>(Object.freeze({}));
  const frameEscapeChords = signal<readonly string[]>(Object.freeze([...BUILTIN_DEFAULT_CHORDS]));
  const cuFrameEscapeChords = signal<readonly string[]>(Object.freeze([...BUILTIN_DEFAULT_CHORDS]));

  const recentErrors: string[] = [];
  const pushError = (msg: string): void => {
    const clean = scrubSecrets(msg.trim()).slice(0, 512);
    if (!clean) return;
    if (recentErrors.length >= MAX_RECENT_ERRORS) recentErrors.shift();
    recentErrors.push(clean);
  };

  // Global P0/P1/P2 frame scheduler & 3-state view lifecycle (specs/instant-local-ui.md M1.4).
  const sw = win as (Window & {
    requestIdleCallback?: (cb: (d: IdleDeadlineLike) => void, opts?: { readonly timeout: number }) => number;
    cancelIdleCallback?: (id: number) => void;
    navigator?: Navigator & { scheduling?: { isInputPending?: () => boolean } };
  }) | null;
  const frameQueue = createQueue({
    idleSliceMs: 8, idleFallbackMs: 48, idleTimeoutMs: 1_200,
    host: {
      ...(win?.requestAnimationFrame ? { requestAnimationFrame: (cb) => win.requestAnimationFrame(cb) } : {}),
      ...(win?.cancelAnimationFrame ? { cancelAnimationFrame: (id) => win.cancelAnimationFrame(id) } : {}),
      requestIdleCallback: sw?.requestIdleCallback
        ? (cb, o) => (sw.requestIdleCallback ? sw.requestIdleCallback(cb, o) : (setTimeout(() => cb({ didTimeout: false, timeRemaining: () => 8 }), 48) as unknown as number))
        : undefined,
      cancelIdleCallback: sw?.cancelIdleCallback
        ? (id) => (sw.cancelIdleCallback ? sw.cancelIdleCallback(id) : clearTimeout(id))
        : undefined,
      isHidden: () => doc.visibilityState === 'hidden',
      onVisibilityChange: (cb) => (doc.addEventListener ? (doc.addEventListener('visibilitychange', cb), () => doc.removeEventListener('visibilitychange', cb)) : () => {}),
      isInputPending,
    },
    onError: (e, l, p) => pushError(`queue ${l}${p ? ` (${p})` : ''}: ${errStr(e)}`),
  });
  scheduleReadCacheP2 = (cb) => {
    if (ac.signal.aborted) return () => {};
    let d = 0, t: ReturnType<typeof setTimeout> | undefined, cQ: (() => void) | undefined;
    const l = new AbortController(),
      run = () => { if (!d) { d = 1; l.abort(); cb(); } },
      can = () => { if (!d) { d = 1; l.abort(); cQ?.(); clearTimeout(t); } },
      q = () => { if (!d && t === undefined && doc.visibilityState === 'hidden') { cQ?.(); t = setTimeout(run, 16); } };
    ac.signal.addEventListener('abort', can, { once: true, signal: l.signal });
    q();
    if (!d && t === undefined) {
      cQ = frameQueue.schedule('P2', run, { key: 'wb:read-cache-p2', signal: ac.signal });
      if (!d) doc.addEventListener?.('visibilitychange', q, { signal: l.signal });
    }
    return can;
  };
  handleReadCacheInvalidated = (ev) => {
    if (ac.signal.aborted || signedOut) return;
    try { doc.dispatchEvent(new CustomEvent('imp-domain-rev', { detail: ev })); } catch { /* ignore */ }
  };
  const viewLifecycle = createWorkbenchViewLifecycle({
    maxWarm: isMobileEnv || Boolean(win && win.innerWidth > 0 && win.innerWidth < MOBILE_BREAKPOINT_PX)
      ? MAX_WARM_FROZEN_VIEWS_MOBILE
      : MAX_WARM_FROZEN_VIEWS,
    pinned: ['chat'],
  });
  let trimWarmViewsRef: ((force?: boolean) => void) | null = null;
  const paneToPage = new Map<string, string>();
  const pageToPanes = new Map<string, Set<string>>();
  const pausedFx = new Map<string, Map<string | RunnableEffect, RunnableEffect>>();
  const inflightFx = new Map<string, Set<RunnableEffect>>();
  const wrappedFx = new WeakMap<RunnableEffect, RunnableEffect>();
  const pausedAnims = new Map<string, Animation[]>();
  const frozenSnapshots = new Map<string, WorkbenchViewSnapshotInput>();
  const lastExtra = new Map<string, JsonValue>();
  const lastActiveParamsByPage = new Map<string, WorkbenchParams>();
  const dirtyParamPanes = new Set<string>();
  const leavingPages = new Set<string>();
  const pendingResume = new Set<string>();
  let curLifecycleActive: string | null = null;
  let activeMountPageId: string | null = null;
  let activeMountSignal: AbortSignal | null = null;
  let p0Depth = 0;
  let p0Input = false;
  let inResizeSync = false;

  const runP0 = <T,>(fn: () => T): T => {
    p0Depth++;
    try { return fn(); } finally { if (!--p0Depth && leavingPages.size) leavingPages.clear(); }
  };
  const onP0Input = (): void => {
    if (ac.signal.aborted || p0Input) return;
    p0Input = true;
    queueMicrotask(() => { p0Input = false; });
  };
  for (const ev of ['keydown', 'beforeinput', 'input', 'click', 'change', 'submit']) {
    doc.addEventListener?.(ev, onP0Input, { capture: true, passive: true, signal: ac.signal });
  }
  const slotPids = (w: string): [string, string] => [`slot:${w}`, `slot:${w}:${w}`];
  const registerSlotPanes = (pg: string, w: string): void => {
    let s = pageToPanes.get(pg);
    if (!s) pageToPanes.set(pg, (s = new Set()));
    for (const pid of slotPids(w)) {
      const prev = paneToPage.get(pid);
      if (prev && prev !== pg) pageToPanes.get(prev)?.delete(pid);
      paneToPage.set(pid, pg); s.add(pid);
    }
  };
  const unregisterSlotPanes = (w: string): void => {
    for (const pid of slotPids(w)) {
      frameQueue.cancelPane(pid); dirtyParamPanes.delete(pid);
      const prev = paneToPage.get(pid);
      if (!prev) continue;
      paneToPage.delete(pid);
      const s = pageToPanes.get(prev);
      s?.delete(pid);
      if (s && !s.size) pageToPanes.delete(prev);
    }
  };
  const runInViewSlotScope = <T,>(pg: string | null, id: string, sig: AbortSignal, fn: () => T): T => {
    const pp = activeMountPageId;
    const ps = activeMountSignal;
    activeMountPageId = pg; activeMountSignal = pg ? sig : null;
    try {
      return !pg || sig.aborted ? fn() : createScope({
        signal: sig, owner: { id, onError: (e) => pushError(`slot ${id}: ${errStr(e)}`) },
      }).run(fn);
    } finally { activeMountPageId = pp; activeMountSignal = ps; }
  };
  const deferFx = (pg: string, e: RunnableEffect): void => {
    if (e.disposed) return;
    let b = pausedFx.get(pg);
    if (!b) pausedFx.set(pg, (b = new Map()));
    b.set(e.key !== undefined ? `${e.paneId ?? ''}\0${e.key}` : e, e);
    viewLifecycle.markDirty(pg);
  };
  const wrapFx = (e: RunnableEffect): RunnableEffect => {
    let w = wrappedFx.get(e);
    if (!w) {
      wrappedFx.set(e, (w = {
        lane: e.lane, paneId: e.paneId, key: e.key,
        get disposed() { return e.disposed; },
        run() {
          const pg = e.paneId ? paneToPage.get(e.paneId) : undefined;
          if (pg) { inflightFx.get(pg)?.delete(e); if (viewLifecycle.isWarmFrozen(pg)) { deferFx(pg, e); return; } }
          e.run();
        },
      }));
    }
    return w;
  };
  const baseSched = frameQueue.createEffectScheduler({ install: false });
  const wbSched: EffectScheduler = {
    schedule(e) {
      if (ac.signal.aborted || e.disposed) return;
      const pg = e.paneId ? paneToPage.get(e.paneId) : undefined;
      if (pg && viewLifecycle.isWarmFrozen(pg) && !leavingPages.has(pg)) { deferFx(pg, e); return; }
      if (e.lane === 'P0' || ((p0Depth || p0Input) && e.lane !== 'P2')) {
        frameQueue.schedule('P0', () => { if (!e.disposed) e.run(); }, e.key !== undefined ? { paneId: e.paneId, key: e.key } : { paneId: e.paneId });
        return;
      }
      if (pg) {
        let s = inflightFx.get(pg);
        if (!s) inflightFx.set(pg, (s = new Set()));
        s.add(e);
        baseSched.schedule(wrapFx(e));
      } else baseSched.schedule(e);
    },
  };
  const prevSched = setEffectScheduler(wbSched);
  let schedOff = false;
  const detachEffectScheduler = (): void => {
    if (schedOff) return;
    schedOff = true;
    const c = setEffectScheduler(prevSched);
    if (c !== wbSched) setEffectScheduler(c);
    baseSched.detach();
  };

  interface BufferedViewDelta {
    resync: Extract<WorkbenchStoreDeltaEvent, { readonly kind: 'resync' }> | null;
    storeId: string | undefined;
    txSeq: number;
    lastSeq: number;
    ops: Map<string, SyncDeltaOp>;
    seq: number;
    echoed: Set<string>;
  }
  const MAX_BUFFERED_VIEW_OPS = 256;
  const bufferedDeltaFlushers = new Map<() => void, { readonly pageOf: () => string | null; readonly clear: () => void }>();
  const recordBufferedDelta = (cur: BufferedViewDelta | null, ev: WorkbenchStoreDeltaEvent): BufferedViewDelta => {
    const mkR = (r: Extract<WorkbenchStoreDeltaEvent, { readonly kind: 'resync' }>): BufferedViewDelta => ({
      resync: r, storeId: r.storeId, txSeq: 0, lastSeq: 0, ops: new Map(), seq: 0, echoed: new Set(),
    });
    const gap = (): BufferedViewDelta => mkR({ kind: 'resync', ...(ev.storeId !== undefined ? { storeId: ev.storeId } : {}), reason: 'gap_exceeded' });
    if (ev.kind === 'resync') return mkR(ev);
    if (cur?.resync) return cur;
    if (cur && cur.storeId !== ev.storeId) return gap();
    const b: BufferedViewDelta = cur ?? { resync: null, storeId: ev.storeId, txSeq: ev.txSeq, lastSeq: ev.lastSeq, ops: new Map(), seq: 0, echoed: new Set() };
    b.txSeq = Math.max(b.txSeq, ev.txSeq); b.lastSeq = Math.max(b.lastSeq, ev.lastSeq);
    for (const o of ev.echoedOpIds ?? []) if (b.echoed.size < MAX_BUFFERED_VIEW_OPS) b.echoed.add(o);
    const put = (k: string, op: SyncDeltaOp, pfx?: string): void => {
      b.ops.delete(k);
      if (pfx) for (const x of b.ops.keys()) if (x.startsWith(pfx)) b.ops.delete(x);
      b.ops.set(k, op);
    };
    for (const op of ev.ops) {
      if (op.kind === 'put_node' || op.kind === 'delete_node') {
        const id = op.kind === 'put_node' ? op.node.id : op.id;
        b.ops.delete(`nt:${id}`); put(`n:${id}`, op, `np:${id}\0`);
      } else if (op.kind === 'set_tags') put(`nt:${op.id}`, op);
      else if (op.kind === 'patch_node') b.ops.set(`np:${op.id}\0${++b.seq}`, op);
      else if (op.kind === 'put_edge') put(`e:${op.edge.src}\0${op.edge.dst}\0${op.edge.kind}`, op);
      else if (op.kind === 'delete_edge') put(`e:${op.src}\0${op.dst}\0${op.edgeKind ?? '*'}`, op);
      else if (op.kind === 'table_put' || op.kind === 'table_delete') {
        const tk = op.kind === 'table_put' ? `${op.row.table}\0${op.row.pk}` : `${op.table}\0${op.pk}`;
        put(`t:${tk}`, op, `tp:${tk}\0`);
      } else b.ops.set(op.kind === 'table_patch' ? `tp:${op.table}\0${op.pk}\0${++b.seq}` : `ev:${++b.seq}`, op);
      if (b.ops.size > MAX_BUFFERED_VIEW_OPS) return gap();
    }
    return b;
  };
  const clearBufferedViewEvents = (pg?: string): void => {
    for (const m of bufferedDeltaFlushers.values()) if (pg === undefined || m.pageOf() === pg) m.clear();
  };
  const clearViewSnaps = (): void => {
    viewLifecycle.clearSnapshots();
    frozenSnapshots.clear(); lastExtra.clear(); lastActiveParamsByPage.clear();
    clearBufferedViewEvents();
  };

  const confirmSeal: ConfirmSeal = createConfirmSeal();
  const confirmGate = doc.createElement('imp-confirm-gate') as ImpConfirmGate;
  confirmGate.id = 'imp-wb-confirm-gate';
  confirmSeal.seal((intent, sig) => new Promise<boolean>((resolve) => {
    if (sig.aborted) { resolve(false); return; }
    const isCu = intent.commandId === 'computer.approve' || intent.commandId === 'computer.stop_session';
    const shown = intent.commandId === 'computer.approve' ? resolveComputerConfirmRef?.(intent) ?? null : intent;
    if (!shown) { resolve(false); return; }
    confirmGate.reversibility = 'one-way';
    confirmGate.title = shown.title;
    confirmGate.description = shown.summary;
    confirmGate.confirmLabel = shown.actionLabel ?? 'Confirm';
    confirmGate.cancelLabel = 'Cancel';
    confirmGate.tone = shown.tone === 'danger' ? 'danger' : 'warn';
    confirmGate.intent = shown;
    const clear = (): void => {
      if (abortComputerConfirm === onAbort) abortComputerConfirm = null;
      confirmGate.intent = null;
      confirmGate.title = '';
      confirmGate.description = '';
    };
    const onAbort = (): void => {
      sig.removeEventListener('abort', onAbort);
      confirmGate.removeEventListener('imp-close', onClose);
      confirmGate.open = false;
      clear();
      resolve(false);
    };
    const onClose = (ev: Event): void => {
      sig.removeEventListener('abort', onAbort);
      clear();
      resolve(Boolean((ev as CustomEvent<{ confirmed?: boolean }>).detail?.confirmed));
    };
    if (isCu) abortComputerConfirm = onAbort;
    confirmGate.addEventListener('imp-close', onClose, { once: true });
    sig.addEventListener('abort', onAbort, { once: true });
    confirmGate.open = true;
  }));

  const settingsVersion = signal<number>(0);
  const quotaVersion = signal<number>(0);
  const catalogVersion = signal<number>(0);
  const failedPluginNames = signal<readonly string[]>(Object.freeze([]));
  const themeSig = signal<ResolvedTheme>(getResolvedTheme());
  const stopThemeSub = onThemeChange((next) => {
    themeSig.value = next;
  });

  const liveSync = options.connectEvents !== false && options.backend === undefined;
  const canFetchManifestForCss =
    options.loadPlugins !== false && (liveSync || typeof options.backend?.fetchPluginManifest === 'function');
  const cssRecovery = createStylesheetRecoveryController({
    doc,
    isPluginAssetUrl: (u) => client.isPluginAssetUrl(u),
    ...(canFetchManifestForCss ? { fetchManifest: () => backend.fetchPluginManifest() } : {}),
    onServerBuild: (ver, mf) => {
      uiVersion = ver;
      const mh = mf.assetManifestHash?.trim().toLowerCase() ?? '';
      if (HEX16_RE.test(mh)) {
        latestAssetManifestHash = mh;
        latestManifestBuildId = ver;
      }
      return hotReload.handleServerBuild(ver);
    },
    isOffline: isClientOffline,
    allowCrossVersionManifest: !(hasShellWarm && isStaticShell),
    expectedUiVersion: initialBuildMeta,
    expectedManifestHash: initialManifestMeta,
    onError: pushError,
    onCriticalReady: () => {
      if (!isStaticShell || manifestLoadedForCss || hasLoadedPluginStylesheet(doc, 'workbench')) {
        releaseCssBootHold();
      }
    },
    signal: ac.signal,
  });
  stylesheetRecovery = cssRecovery;
  if (inlinePluginManifest) {
    cssRecovery.setManifest({
      ...inlinePluginManifest,
      enabled: inlinePluginManifest.enabled.filter((e) => e.name === 'workbench'),
    });
  }
  let storeTransport: StoreTransport | null = null;
  let emitTransportResync: (() => void) | null = null;
  let emitTransportStatus: ((state: 'live' | 'offline') => void) | null = null;
  let emitQuotaTableOps: ((ops: readonly SyncDeltaOp[]) => boolean) | null = null;
  const QUOTA_SYNC_TABLES = Object.freeze([
    'models',
    'quota_profiles',
    'quota_snapshots',
    'usage_events',
  ]);
  const USAGE_SYNC_TABLES = Object.freeze(['usage_events']);
  const QUOTA_TABLE_SET = new Set<string>(QUOTA_SYNC_TABLES);
  const quotaRowDigests = new Map<string, Map<string | number, string>>();
  const agentQuotaDigests = new Map<string, string>();
  const storeDeltaListeners = new Set<(ev: WorkbenchStoreDeltaEvent) => void>();
  const storeDeltaTables = new Map<string, number>();
  const subscribeStoreDeltaScoped = (
    listener: (ev: WorkbenchStoreDeltaEvent) => void,
    sig: AbortSignal | undefined,
    tables: readonly string[] | undefined,
    paneId?: string,
  ): (() => void) => {
    if (ac.signal.aborted || sig?.aborted) return () => {};
    const boundPage = !paneId && sig && (sig === activeMountSignal || sig !== ac.signal) ? activeMountPageId : null;
    const pageOf = (): string | null => (paneId ? (paneToPage.get(paneId) ?? null) : boundPage);
    let pending: BufferedViewDelta | null = null;
    const flush = (): void => {
      const buf = pending;
      pending = null;
      if (!buf || ac.signal.aborted || sig?.aborted) return;
      try {
        if (buf.resync) {
          listener(buf.resync);
        } else if (buf.ops.size > 0 || buf.echoed.size > 0) {
          listener({
            kind: 'delta',
            ...(buf.storeId !== undefined ? { storeId: buf.storeId } : {}),
            txSeq: buf.txSeq,
            lastSeq: buf.lastSeq,
            ops: [...buf.ops.values()],
            ...(buf.echoed.size > 0 ? { echoedOpIds: [...buf.echoed] } : {}),
          });
        }
      } catch {
        // Keep plugin delta subscribers isolated from the shell transport loop.
      }
    };
    const wrapped = (ev: WorkbenchStoreDeltaEvent): void => {
      const pg = pageOf();
      if (pg && viewLifecycle.isWarmFrozen(pg)) {
        pending = recordBufferedDelta(pending, ev);
        viewLifecycle.markDirty(pg);
        return;
      }
      listener(ev);
    };
    if (paneId || boundPage) {
      bufferedDeltaFlushers.set(flush, { pageOf, clear: () => { pending = null; } });
    }
    storeDeltaListeners.add(wrapped);
    const watched = tables?.length ? [...new Set(tables)] : [];
    for (const tb of watched) storeDeltaTables.set(tb, (storeDeltaTables.get(tb) ?? 0) + 1);
    let done = false;
    const remove = (): void => {
      if (done) return;
      done = true;
      pending = null;
      bufferedDeltaFlushers.delete(flush);
      storeDeltaListeners.delete(wrapped);
      for (const tb of watched) {
        const n = (storeDeltaTables.get(tb) ?? 1) - 1;
        if (n <= 0) storeDeltaTables.delete(tb);
        else storeDeltaTables.set(tb, n);
      }
      sig?.removeEventListener('abort', remove);
      ac.signal.removeEventListener('abort', remove);
    };
    sig?.addEventListener('abort', remove, { once: true });
    ac.signal.addEventListener('abort', remove, { once: true });
    return remove;
  };
  const subscribeStoreDelta: SubscribeStoreDelta = (listener, sig, tables) =>
    subscribeStoreDeltaScoped(listener, sig, tables);
  const notifyStoreDeltaListeners = (ev: WorkbenchStoreDeltaEvent): void => {
    if (ev.kind === 'resync' || ev.ops.length > 0) viewLifecycle.markHibernatedDirty();
    if (storeDeltaListeners.size === 0) return;
    for (const fn of Array.from(storeDeltaListeners)) {
      try {
        fn(ev);
      } catch {
        // Keep plugin delta subscribers isolated from the shell transport loop.
      }
    }
  };
  const isAgentQuotaNode = (id: string, tags: readonly string[]): boolean =>
    id.startsWith('agent:') || tags.includes('actor') || tags.includes('agent');
  const noteAgentQuotaNode = (
    id: string,
    tags: readonly string[],
    body: Readonly<Record<string, unknown>> | null | undefined,
    deleted: boolean | undefined,
    seedOnly: boolean,
  ): boolean => {
    if (deleted) {
      const existed = agentQuotaDigests.delete(id);
      return !seedOnly && existed;
    }
    const next = computeAgentQuotaDigest(tags, body, false);
    const prev = agentQuotaDigests.get(id);
    if (prev === next) return false;
    agentQuotaDigests.set(id, next);
    return !seedOnly;
  };
  const chromeSummary = signal<ChromeSummarySnapshot | null>(null);
  let hasChromeSummary = false;
  let lastChromeSeq = -1;
  let lastChromeApprovals: number | null = null;
  let lastChromeTasksJson = '';
  let lastChromeExtrasJson = '';
  let approvalsFallbackTimer: ReturnType<typeof setTimeout> | null = null;
  let approvalsFallbackForce = false;
  const clearApprovalsFallbackTimer = (): void => {
    if (approvalsFallbackTimer !== null) {
      clearTimeout(approvalsFallbackTimer);
      approvalsFallbackTimer = null;
    }
    approvalsFallbackForce = false;
  };
  const resetChromeSummary = (): void => {
    clearApprovalsFallbackTimer();
    approvalsInitialRefreshSent = false;
    hasChromeSummary = false;
    lastChromeSeq = -1;
    lastChromeApprovals = null;
    lastChromeTasksJson = '';
    lastChromeExtrasJson = '';
    chromeSummary.value = null;
  };
  const scheduleApprovalsInitialOrFallback = (forceProbe = false): void => {
    if (hasChromeSummary) return;
    if (typeof options.backend?.fetchPendingApprovals === 'function') {
      approvalsInitialRefreshSent = true;
      void approvals?.refresh({ forceProbe });
      return;
    }
    const nextForce = approvalsFallbackForce || forceProbe;
    clearApprovalsFallbackTimer();
    approvalsFallbackForce = nextForce;
    approvalsFallbackTimer = setTimeout(() => {
      const force = approvalsFallbackForce;
      approvalsFallbackTimer = null;
      approvalsFallbackForce = false;
      if (ac.signal.aborted || hasChromeSummary || doc.visibilityState === 'hidden') return;
      approvalsInitialRefreshSent = true;
      void approvals?.refresh({ forceProbe: force });
    }, 1_500);
  };
  ac.signal.addEventListener('abort', resetChromeSummary, { once: true });
  const subscribeScopedDeltaForPane = (
    filter: ScopedDeltaFilter,
    listener: Parameters<SubscribeScopedDelta>[1],
    sig?: AbortSignal,
    paneId?: string,
  ): (() => void) => {
    const nf = normalizeScopedDeltaFilter(filter);
    return subscribeStoreDeltaScoped((ev) => {
      const evSid = ev.storeId ?? (state.sync.peek().storeId || storeId);
      if (ev.kind === 'resync') {
        if (nf.includeResync !== false) {
          listener({
            kind: 'resync',
            storeId: evSid,
            reason: ev.reason ?? 'resync',
          });
        }
        return;
      }
      const matched = filterScopedDeltaOps(ev.ops, nf);
      if (matched.length > 0) {
        listener({ kind: 'delta', storeId: evSid, ops: matched });
      }
    }, sig, undefined, paneId);
  };
  const subscribeScopedDelta: SubscribeScopedDelta = (filter, listener, sig) =>
    subscribeScopedDeltaForPane(filter, listener, sig);
  let approvalsInitialRefreshSent = false;
  const queriedQuotaTables = new Set<string>();
  let initialHeadSeq: number | null = null;

  // Coalesced, seq-fenced scoped incident-edge cache via `StoreRead::Snapshot`.
  // Queries triggered by `widgetUiState.edges(nodeId, dir, kind)` coalesce per microtask into
  // bounded `Snapshot` batches (never dumping full-store `Edges`), track per-scope loaded `seq`
  // to skip warm repeat reads, persist a bounded LRU `snap:edges` page for frame-0/offline
  // hydration, and replay concurrent SSE edge/node deltas arriving while a batch is in flight.
  type EdgeScopeDir = 'out' | 'in';
  interface EdgeScopeReq {
    readonly key: string;
    readonly dir: EdgeScopeDir;
    readonly target: string;
    readonly kind?: string;
  }
  const EDGE_SNAPSHOT_BATCH_SIZE = 64;
  const EDGE_MAX_CACHED_SCOPES = 256;
  const EDGE_MAX_CACHED_EDGES = 512;
  const EDGE_PERSIST_DEBOUNCE_MS = 80;
  const canonicalEdgeDst = (id: string): string =>
    /^(?:human|agent|role|node):/.test(id) ? id : `node:${id}`;
  const makeEdgeScopeKey = (dir: EdgeScopeDir, target: string, kind?: string): string =>
    `${dir}\0${target}\0${kind === undefined ? '*' : `=${kind}`}`;
  const edgeSnapOut = new Map<string, Map<string, EdgeItem>>();
  const edgeSnapIn = new Map<string, Map<string, EdgeItem>>();
  const edgeScopeSeq = new Map<string, number>();
  const edgeActiveScopes = new Map<string, EdgeScopeReq>();
  const edgePendingScopes = new Map<string, EdgeScopeReq>();
  const edgeInflightScopes = new Map<string, number>();
  const edgeSnapVersion = signal<number>(0);
  let edgeSnapTotal = 0;
  let edgeFetchGen = 0;
  let edgeFetchInflight = 0;
  let edgeFlushQueued = false;
  let edgeFlushRunning = false;
  let edgeFetchAc: AbortController | null = null;
  let edgePersistTimer: ReturnType<typeof setTimeout> | null = null;
  let edgeStoreUid = '';
  let edgeSnapUid = '';
  let edgeLoadedSeq = -1;
  let edgeRequiredSeq = 0;
  let edgeHydratedFromCache = false;
  let edgeAuthPaused = false;
  let bootHelloState: 'pending' | 'awaiting_catchup' | 'done' = 'pending';
  let bootHelloSeq = -1;
  let bootHelloUid = '';
  let bootHelloSchema = 0;
  let bootHelloSchemaSync = false;
  const edgeInflightOps: Array<{ readonly seq: number; readonly apply: () => boolean }> = [];
  const cancelEdgePersist = (): void => {
    if (edgePersistTimer !== null) {
      clearTimeout(edgePersistTimer);
      edgePersistTimer = null;
    }
  };
  const edgeItemKey = (e: EdgeItem): string => `${e.src}\0${e.kind}\0${e.dst}`;
  const touchEdgeScopeSeq = (key: string, seq: number): void => {
    edgeScopeSeq.delete(key);
    edgeScopeSeq.set(key, seq);
    while (edgeScopeSeq.size > EDGE_MAX_CACHED_SCOPES) {
      const oldest = edgeScopeSeq.keys().next().value;
      if (oldest === undefined) break;
      edgeScopeSeq.delete(oldest);
    }
  };
  const recordActiveEdgeScope = (req: EdgeScopeReq): void => {
    if (req.kind !== undefined) {
      const wild = makeEdgeScopeKey(req.dir, req.target);
      if (edgeActiveScopes.has(wild)) return;
    } else {
      const prefix = `${req.dir}\0${req.target}\0=`;
      for (const k of [...edgeActiveScopes.keys()]) {
        if (k.startsWith(prefix)) edgeActiveScopes.delete(k);
      }
    }
    edgeActiveScopes.delete(req.key);
    edgeActiveScopes.set(req.key, req);
    while (edgeActiveScopes.size > EDGE_MAX_CACHED_SCOPES) {
      const oldest = edgeActiveScopes.keys().next().value;
      if (oldest === undefined) break;
      edgeActiveScopes.delete(oldest);
    }
  };
  const isEdgeScopeLoaded = (dir: EdgeScopeDir, target: string, kind: string | undefined, minSeq: number): boolean => {
    const wildSeq = edgeScopeSeq.get(makeEdgeScopeKey(dir, target));
    if (wildSeq !== undefined && wildSeq >= minSeq) return true;
    if (kind !== undefined) {
      const kindSeq = edgeScopeSeq.get(makeEdgeScopeKey(dir, target, kind));
      if (kindSeq !== undefined && kindSeq >= minSeq) return true;
    }
    return false;
  };
  const isEdgeScopeInflight = (dir: EdgeScopeDir, target: string, kind: string | undefined, minSeq: number): boolean => {
    const wildSeq = edgeInflightScopes.get(makeEdgeScopeKey(dir, target));
    if (wildSeq !== undefined && wildSeq >= minSeq) return true;
    if (kind !== undefined) {
      const kindSeq = edgeInflightScopes.get(makeEdgeScopeKey(dir, target, kind));
      if (kindSeq !== undefined && kindSeq >= minSeq) return true;
    }
    return false;
  };
  const putSnapEdge = (e: EdgeItem): boolean => {
    const k = edgeItemKey(e);
    let om = edgeSnapOut.get(e.src);
    if (!om) { om = new Map(); edgeSnapOut.set(e.src, om); }
    const prev = om.get(k);
    om.set(k, e);
    let im = edgeSnapIn.get(e.dst);
    if (!im) { im = new Map(); edgeSnapIn.set(e.dst, im); }
    im.set(k, e);
    if (!prev) edgeSnapTotal += 1;
    return !prev || prev.created_at !== e.created_at;
  };
  const delSnapEdge = (src: string, dst?: string, kind?: string): boolean => {
    let changed = false;
    const om = edgeSnapOut.get(src);
    if (om) {
      for (const [k, e] of [...om]) {
        if ((dst === undefined || e.dst === dst) && (kind === undefined || e.kind === kind)) {
          om.delete(k);
          const im = edgeSnapIn.get(e.dst);
          if (im) {
            im.delete(k);
            if (im.size === 0) edgeSnapIn.delete(e.dst);
          }
          edgeSnapTotal -= 1;
          changed = true;
        }
      }
      if (om.size === 0) edgeSnapOut.delete(src);
    }
    if (dst === undefined && kind === undefined) {
      const target = canonicalEdgeDst(src);
      const im = edgeSnapIn.get(target);
      if (im) {
        for (const [k, e] of [...im]) {
          im.delete(k);
          const srcMap = edgeSnapOut.get(e.src);
          if (srcMap) {
            srcMap.delete(k);
            if (srcMap.size === 0) edgeSnapOut.delete(e.src);
          }
          edgeSnapTotal -= 1;
          changed = true;
        }
        edgeSnapIn.delete(target);
      }
    }
    return changed;
  };
  const replaceSnapScopeEdges = (scope: EdgeScopeReq, incoming: readonly EdgeItem[]): boolean => {
    const bucket = scope.dir === 'out' ? edgeSnapOut.get(scope.target) : edgeSnapIn.get(scope.target);
    const nextKeys = new Map<string, EdgeItem>();
    for (const e of incoming) {
      if (scope.dir === 'out' ? e.src !== scope.target : e.dst !== scope.target) continue;
      if (scope.kind !== undefined && e.kind !== scope.kind) continue;
      nextKeys.set(edgeItemKey(e), e);
    }
    let changed = false;
    if (bucket) {
      for (const [k, e] of [...bucket]) {
        if (scope.kind !== undefined && e.kind !== scope.kind) continue;
        if (!nextKeys.has(k)) {
          bucket.delete(k);
          const mirror = scope.dir === 'out' ? edgeSnapIn.get(e.dst) : edgeSnapOut.get(e.src);
          if (mirror) {
            mirror.delete(k);
            if (mirror.size === 0) {
              if (scope.dir === 'out') edgeSnapIn.delete(e.dst);
              else edgeSnapOut.delete(e.src);
            }
          }
          edgeSnapTotal -= 1;
          changed = true;
        }
      }
      if (bucket.size === 0) {
        if (scope.dir === 'out') edgeSnapOut.delete(scope.target);
        else edgeSnapIn.delete(scope.target);
      }
    }
    for (const e of nextKeys.values()) {
      if (putSnapEdge(e)) changed = true;
    }
    return changed;
  };
  const parseScopeKey = (key: string): EdgeScopeReq | null => {
    const p1 = key.indexOf('\0');
    const p2 = p1 > 0 ? key.indexOf('\0', p1 + 1) : -1;
    if (p2 <= p1 + 1) return null;
    const dir = key.slice(0, p1);
    if (dir !== 'out' && dir !== 'in') return null;
    const target = key.slice(p1 + 1, p2);
    const tail = key.slice(p2 + 1);
    if (tail === '*') return { key, dir, target };
    if (tail.startsWith('=') && tail.length > 1) return { key, dir, target, kind: tail.slice(1) };
    return null;
  };
  const persistEdgeSnapshotNow = (): void => {
    edgePersistTimer = null;
    if (!offlineCache || !liveSync || signedOut || ac.signal.aborted) return;
    const recentScopeKeys = [...edgeScopeSeq.keys()].slice(-EDGE_MAX_CACHED_SCOPES);
    const keptScopes: EdgeScopeReq[] = [];
    const keptOut = new Set<string>();
    const keptIn = new Set<string>();
    const keptOutKind = new Set<string>();
    const keptInKind = new Set<string>();
    for (const sk of recentScopeKeys) {
      if ((edgeScopeSeq.get(sk) ?? -1) < edgeRequiredSeq) continue;
      const parsed = parseScopeKey(sk);
      if (!parsed) continue;
      keptScopes.push(parsed);
      if (parsed.dir === 'out') {
        if (parsed.kind === undefined) keptOut.add(parsed.target);
        else keptOutKind.add(`${parsed.target}\0${parsed.kind}`);
      } else if (parsed.kind === undefined) {
        keptIn.add(parsed.target);
      } else {
        keptInKind.add(`${parsed.target}\0${parsed.kind}`);
      }
    }
    const allEdges: EdgeItem[] = [];
    for (const om of edgeSnapOut.values()) {
      for (const e of om.values()) allEdges.push(e);
    }
    allEdges.sort((a, b) => (b.created_at - a.created_at) || edgeItemKey(a).localeCompare(edgeItemKey(b)));
    const preferred: EdgeItem[] = [];
    const overflow: EdgeItem[] = [];
    for (const e of allEdges) {
      const inKept = keptOut.has(e.src)
        || keptIn.has(e.dst)
        || keptOutKind.has(`${e.src}\0${e.kind}`)
        || keptInKind.has(`${e.dst}\0${e.kind}`);
      (inKept ? preferred : overflow).push(e);
    }
    const selected: EdgeItem[] = [];
    let truncatedPreferred = false;
    for (const e of preferred) {
      if (selected.length >= EDGE_MAX_CACHED_EDGES) { truncatedPreferred = true; break; }
      selected.push(e);
    }
    for (const e of overflow) {
      if (selected.length >= EDGE_MAX_CACHED_EDGES) break;
      selected.push(e);
    }
    const serializedScopes = truncatedPreferred
      ? []
      : keptScopes.map((sc) => (sc.kind === undefined ? [sc.dir, sc.target] : [sc.dir, sc.target, sc.kind]));
    const seq = Math.max(0, edgeLoadedSeq);
    const payload: JsonObject = {
      v: 2,
      seq,
      ...(edgeStoreUid ? { storeUid: edgeStoreUid } : {}),
      scopes: serializedScopes,
      edges: selected.map((e) => ({
        src: e.src,
        dst: e.dst,
        kind: e.kind,
        created_at: e.created_at,
      })),
    };
    void offlineCache.putPage({
      key: snapPageKey('edges'),
      scopeKey: 'snap',
      kind: 'snap',
      ...(edgeStoreUid ? { storeUid: edgeStoreUid } : {}),
      payload,
      asOfSeq: seq,
    }).catch(() => false);
  };
  const scheduleEdgeSnapshotPersist = (): void => {
    if (!offlineCache || !liveSync || signedOut || ac.signal.aborted) return;
    if (edgePersistTimer !== null) return;
    edgePersistTimer = setTimeout(() => {
      edgePersistTimer = null;
      if (!offlineCache || !liveSync || signedOut || ac.signal.aborted) return;
      frameQueue.schedule('P2', persistEdgeSnapshotNow, { key: 'wb:edge-snapshot', signal: ac.signal });
    }, EDGE_PERSIST_DEBOUNCE_MS);
  };
  const applyCachedEdgePage = (hit: {
    readonly payload: unknown;
    readonly asOfSeq: number;
    readonly storeUid: string | null;
    readonly stale?: boolean;
  }): void => {
    if (ac.signal.aborted || signedOut || edgeHydratedFromCache || edgeScopeSeq.size > 0 || edgeSnapTotal > 0) return;
    const hitUid = typeof hit.storeUid === 'string' && hit.storeUid ? hit.storeUid : '';
    if (edgeStoreUid && hitUid && hitUid !== edgeStoreUid) return;
    let rawEdges: unknown[] = [];
    let rawScopes: unknown[] = [];
    let snapSeq = Number.isSafeInteger(hit.asOfSeq) && hit.asOfSeq >= 0 ? hit.asOfSeq : 0;
    if (Array.isArray(hit.payload)) {
      rawEdges = hit.payload.slice(0, EDGE_MAX_CACHED_EDGES);
    } else if (isRecord(hit.payload) && hit.payload['v'] === 2 && Array.isArray(hit.payload['edges'])) {
      const payloadUid = typeof hit.payload['storeUid'] === 'string' ? hit.payload['storeUid'] : '';
      if (edgeStoreUid && payloadUid && payloadUid !== edgeStoreUid) return;
      rawEdges = hit.payload['edges'].slice(0, EDGE_MAX_CACHED_EDGES);
      if (Array.isArray(hit.payload['scopes'])) {
        rawScopes = hit.payload['scopes'].slice(0, EDGE_MAX_CACHED_SCOPES);
      }
      const pSeq = hit.payload['seq'];
      if (typeof pSeq === 'number' && Number.isSafeInteger(pSeq) && pSeq >= 0) {
        snapSeq = Math.max(snapSeq, pSeq);
      }
    } else {
      return;
    }
    edgeHydratedFromCache = true;
    if (hitUid && !edgeSnapUid) edgeSnapUid = hitUid;
    let added = false;
    for (const item of rawEdges) {
      if (!isRecord(item) || typeof item['src'] !== 'string' || typeof item['dst'] !== 'string') continue;
      if (putSnapEdge({
        src: item['src'],
        dst: item['dst'],
        kind: typeof item['kind'] === 'string' ? item['kind'] : '',
        created_at: typeof item['created_at'] === 'number' ? item['created_at'] : 0,
      })) added = true;
    }
    if (hit.stale !== true && rawScopes.length > 0 && snapSeq >= edgeRequiredSeq) {
      for (const sc of rawScopes) {
        if (!Array.isArray(sc) || sc.length < 2) continue;
        const dir = sc[0];
        const target = sc[1];
        const kind = sc.length >= 3 && typeof sc[2] === 'string' && sc[2].length > 0 ? sc[2] : undefined;
        if ((dir !== 'out' && dir !== 'in') || typeof target !== 'string' || !target) continue;
        touchEdgeScopeSeq(makeEdgeScopeKey(dir, target, kind), snapSeq);
      }
      if (edgeScopeSeq.size > 0 && snapSeq > edgeLoadedSeq) {
        edgeLoadedSeq = snapSeq;
      }
    }
    if (added) edgeSnapVersion.value = edgeSnapVersion.peek() + 1;
  };
  const wipeEdgeCache = (opts?: { readonly keepActiveScopes?: boolean; readonly deletePersisted?: boolean }): void => {
    edgeFetchGen += 1;
    edgeFetchAc?.abort();
    edgeFetchAc = null;
    cancelEdgePersist();
    const hadEdges = edgeSnapTotal > 0;
    edgeSnapOut.clear();
    edgeSnapIn.clear();
    edgeSnapTotal = 0;
    edgeScopeSeq.clear();
    edgePendingScopes.clear();
    edgeInflightScopes.clear();
    edgeInflightOps.length = 0;
    if (!opts?.keepActiveScopes) edgeActiveScopes.clear();
    edgeStoreUid = '';
    edgeSnapUid = '';
    edgeLoadedSeq = -1;
    edgeRequiredSeq = 0;
    edgeHydratedFromCache = false;
    if (opts?.deletePersisted && offlineCache && !signedOut) {
      void offlineCache.deletePage(snapPageKey('edges')).catch(() => undefined);
    }
    if (hadEdges) edgeSnapVersion.value = edgeSnapVersion.peek() + 1;
  };
  const queueEdgeScope = (req: EdgeScopeReq): void => {
    if (isEdgeScopeLoaded(req.dir, req.target, req.kind, edgeRequiredSeq)) return;
    if (isEdgeScopeInflight(req.dir, req.target, req.kind, edgeRequiredSeq)) return;
    if (req.kind !== undefined) {
      if (edgePendingScopes.has(makeEdgeScopeKey(req.dir, req.target))) return;
    } else {
      const prefix = `${req.dir}\0${req.target}\0=`;
      for (const k of [...edgePendingScopes.keys()]) {
        if (k.startsWith(prefix)) edgePendingScopes.delete(k);
      }
    }
    if (!edgePendingScopes.has(req.key)) edgePendingScopes.set(req.key, req);
  };
  const flushEdgeScopes = async (): Promise<void> => {
    if (edgeFlushRunning || !liveSync || signedOut || edgeAuthPaused || ac.signal.aborted || isClientOffline()) return;
    if (edgePendingScopes.size === 0) return;
    edgeFlushRunning = true;
    try {
      while (
        edgePendingScopes.size > 0
        && !signedOut
        && !edgeAuthPaused
        && !ac.signal.aborted
        && !isClientOffline()
      ) {
        const g = edgeFetchGen;
        const targetSeq = edgeRequiredSeq;
        const chunk: EdgeScopeReq[] = [];
        for (const [k, req] of edgePendingScopes) {
          edgePendingScopes.delete(k);
          if (isEdgeScopeLoaded(req.dir, req.target, req.kind, targetSeq)) continue;
          if (isEdgeScopeInflight(req.dir, req.target, req.kind, targetSeq)) continue;
          chunk.push(req);
          if (chunk.length >= EDGE_SNAPSHOT_BATCH_SIZE) break;
        }
        if (chunk.length === 0) continue;
        for (const req of chunk) edgeInflightScopes.set(req.key, targetSeq);
        const opsStart = edgeInflightOps.length;
        const reqAc = new AbortController();
        edgeFetchAc = reqAc;
        edgeFetchInflight += 1;
        let failed = false;
        try {
          const reads = chunk.map((sc) => ({
            Edges: {
              src: sc.dir === 'out' ? sc.target : null,
              dst: sc.dir === 'in' ? sc.target : null,
              kind: sc.kind ?? null,
            },
          }));
          const ds = directStoreReady ? await directStoreReady : null;
          const res = ds
            ? await (await loadDirectStoreModule()).storeFetch(rawClient, ds, storeId, `${'/api' + '/v1'}/read`, {
                method: 'POST',
                cache: 'no-store',
                signal: reqAc.signal,
                headers: { 'content-type': 'application/json' },
                body: JSON.stringify({ op: 'read', read: { Snapshot: { reads } } }),
              })
            : await client.fetch('/api/read', {
                method: 'POST',
                cache: 'no-store',
                signal: reqAc.signal,
                headers: { 'content-type': 'application/json' },
                body: JSON.stringify({ Snapshot: { reads } }),
              });
          if (!res.ok || reqAc.signal.aborted || ac.signal.aborted || signedOut || g !== edgeFetchGen) {
            if (res.status === 401 && !reqAc.signal.aborted && !ac.signal.aborted && !signedOut && g === edgeFetchGen) {
              edgeAuthPaused = true;
              if (!(hasNativeAuth && hasShellWarm)) wipeEdgeCache();
              triggerAuthRequired?.();
            }
            failed = !res.ok;
            break;
          }
          const raw: unknown = await res.json();
          const snapPayload = ds && isRecord(raw) ? raw['result'] : raw;
          const snap = isRecord(snapPayload) && isRecord(snapPayload['Snapshot']) ? snapPayload['Snapshot'] : null;
          const results = snap && Array.isArray(snap['results']) ? snap['results'] : null;
          if (!snap || !results || results.length !== chunk.length || ac.signal.aborted || signedOut || g !== edgeFetchGen) {
            failed = true;
            break;
          }
          const snapUid = typeof snap['store_uid'] === 'string' ? snap['store_uid'] : '';
          if (edgeStoreUid && snapUid && snapUid !== edgeStoreUid) break;
          if (snapUid) edgeSnapUid = snapUid;
          const rawSeq = snap['seq'];
          const rawHdr = res.headers.get('x-imp-store-seq');
          const hdrSeq = rawHdr !== null && rawHdr.trim() !== '' ? Number(rawHdr) : NaN;
          const hasRawSeq = typeof rawSeq === 'number' && Number.isSafeInteger(rawSeq) && rawSeq >= 0;
          const hasHdrSeq = Number.isSafeInteger(hdrSeq) && hdrSeq >= 0;
          const hasSnapSeq = hasRawSeq || hasHdrSeq;
          const snapSeq = hasRawSeq ? rawSeq : (hasHdrSeq ? hdrSeq : targetSeq);
          const replay = edgeInflightOps.slice(opsStart);
          let appliedSnapSeq = Math.max(snapSeq, targetSeq);
          for (const item of replay) {
            if ((!hasSnapSeq || item.seq > snapSeq) && item.seq > appliedSnapSeq) appliedSnapSeq = item.seq;
          }
          let changed = false;
          for (let i = 0; i < chunk.length; i += 1) {
            const sc = chunk[i]!;
            const entry = results[i];
            const rows = isRecord(entry) && Array.isArray(entry['Edges']) ? entry['Edges'] : null;
            if (!rows) continue;
            const parsed: EdgeItem[] = [];
            for (const item of rows) {
              if (!isRecord(item) || typeof item['src'] !== 'string' || typeof item['dst'] !== 'string') continue;
              parsed.push({
                src: item['src'],
                dst: item['dst'],
                kind: typeof item['kind'] === 'string' ? item['kind'] : '',
                created_at: typeof item['created_at'] === 'number' ? item['created_at'] : 0,
              });
            }
            if (replaceSnapScopeEdges(sc, parsed)) changed = true;
            touchEdgeScopeSeq(sc.key, appliedSnapSeq);
            if (sc.kind === undefined) {
              const prefix = `${sc.dir}\0${sc.target}\0=`;
              for (const k of [...edgeScopeSeq.keys()]) {
                if (k.startsWith(prefix)) edgeScopeSeq.delete(k);
              }
            }
          }
          for (const item of replay) {
            if ((!hasSnapSeq || item.seq > snapSeq) && item.apply()) changed = true;
          }
          edgeLoadedSeq = Math.max(edgeLoadedSeq, appliedSnapSeq);
          if (changed) edgeSnapVersion.value = edgeSnapVersion.peek() + 1;
          scheduleEdgeSnapshotPersist();
        } catch {
          failed = true;
        } finally {
          edgeFetchInflight -= 1;
          if (edgeFetchAc === reqAc) edgeFetchAc = null;
          for (const req of chunk) {
            if (edgeInflightScopes.get(req.key) === targetSeq) edgeInflightScopes.delete(req.key);
          }
          if (edgeFetchInflight === 0) edgeInflightOps.length = 0;
        }
        if (failed) {
          if (g === edgeFetchGen && !signedOut && !ac.signal.aborted && isClientOffline()) {
            for (const req of chunk) queueEdgeScope(req);
          }
          break;
        }
      }
    } finally {
      edgeFlushRunning = false;
      if (
        edgePendingScopes.size > 0
        && !edgeFlushQueued
        && !signedOut
        && !edgeAuthPaused
        && !ac.signal.aborted
        && !isClientOffline()
      ) {
        scheduleEdgeScopeFlush();
      }
    }
  };
  const scheduleEdgeScopeFlush = (): void => {
    if (edgeFlushQueued || !liveSync || signedOut || ac.signal.aborted) return;
    edgeFlushQueued = true;
    queueMicrotask(() => {
      edgeFlushQueued = false;
      void flushEdgeScopes();
    });
  };
  const ensureEdgeScope = (nodeId: string, dir: EdgeScopeDir, kind?: string): void => {
    if (!liveSync || !nodeId || signedOut || ac.signal.aborted) return;
    const target = dir === 'in' ? canonicalEdgeDst(nodeId) : nodeId;
    const key = makeEdgeScopeKey(dir, target, kind);
    const req: EdgeScopeReq = kind === undefined ? { key, dir, target } : { key, dir, target, kind };
    recordActiveEdgeScope(req);
    if (isEdgeScopeLoaded(dir, target, kind, edgeRequiredSeq)) return;
    queueEdgeScope(req);
    if (!isClientOffline()) scheduleEdgeScopeFlush();
  };
  const refreshActiveEdgeScopes = (targetSeq = 0, force = false): Promise<void> => {
    if (!liveSync || ac.signal.aborted || signedOut) return Promise.resolve();
    const cleanSeq = Number.isSafeInteger(targetSeq) && targetSeq > 0 ? targetSeq : 0;
    if (force) {
      edgeFetchGen += 1;
      edgeFetchAc?.abort();
      edgeFetchAc = null;
      edgeScopeSeq.clear();
      edgeInflightScopes.clear();
      edgeInflightOps.length = 0;
      edgeLoadedSeq = -1;
      edgeHydratedFromCache = false;
      edgeRequiredSeq = cleanSeq;
      for (const req of edgeActiveScopes.values()) queueEdgeScope(req);
    } else {
      if (cleanSeq > 0 && edgeLoadedSeq >= cleanSeq && edgePendingScopes.size === 0) {
        return Promise.resolve();
      }
      if (cleanSeq > edgeRequiredSeq) edgeRequiredSeq = cleanSeq;
      for (const req of edgeActiveScopes.values()) {
        if (!isEdgeScopeLoaded(req.dir, req.target, req.kind, edgeRequiredSeq)) {
          queueEdgeScope(req);
        }
      }
    }
    if (edgePendingScopes.size > 0 && !isClientOffline()) {
      scheduleEdgeScopeFlush();
    }
    return Promise.resolve();
  };
  const resetEdgeSeqWatermark = (clearCachedEdges = false): void => {
    edgeFetchGen += 1;
    edgeFetchAc?.abort();
    edgeFetchAc = null;
    cancelEdgePersist();
    edgeScopeSeq.clear();
    if (clearCachedEdges) edgePendingScopes.clear();
    edgeInflightScopes.clear();
    edgeInflightOps.length = 0;
    edgeLoadedSeq = -1;
    edgeRequiredSeq = 0;
    edgeHydratedFromCache = false;
    if (clearCachedEdges) edgeSnapUid = '';
    if (clearCachedEdges && edgeSnapTotal > 0) {
      edgeSnapOut.clear();
      edgeSnapIn.clear();
      edgeSnapTotal = 0;
      edgeSnapVersion.value = edgeSnapVersion.peek() + 1;
    }
  };

  const resolveSseWorkerUrl = (): string | undefined => {
    try {
      const resolveFn = (import.meta as ImportMeta & { resolve?: (s: string) => string }).resolve;
      const url = typeof resolveFn === 'function' ? resolveFn.call(import.meta, '@imp/core/host/sse_worker.js') : '';
      return url && (url.startsWith('/') || url.startsWith('http://') || url.startsWith('https://')) ? url : undefined;
    } catch {
      return undefined;
    }
  };

  let onClearFilters: ((persist?: boolean) => void) | null = null;
  let onStoreUidEvent: ((uid: string, forceClear: boolean) => void) | null = null;
  let startSyncRef: ((sid?: string) => void) | null = null;
  const syncRcFence = (sid: string, ev: { readonly storeUid?: string; readonly schemaVersion?: number }): void => {
    readCache?.syncFence({
      storeId: sid,
      ...(ev.storeUid ? { storeUid: ev.storeUid } : {}),
      ...(ev.schemaVersion && ev.schemaVersion > 0 ? { schemaVersion: ev.schemaVersion } : {}),
      skipL2: true,
    });
  };
  const catchupReadCache = (sid: string, rc = readCache): Promise<unknown> => {
    if (!rc || ac.signal.aborted || signedOut || forcedOffline || isClientOffline()) return Promise.resolve();
    if (dsActive) { startSyncRef?.(sid); return Promise.resolve(); }
    const ch = (params.peek().channel ?? (win ? new URLSearchParams(win.location?.search ?? '').get('channel') : ''))?.trim() || 'main';
    return rc.handleSseReconnect({ storeId: sid, view: 'none', channel: ch, signal: ac.signal }).catch(() => undefined);
  };

  const createLiveSyncTransport = (): SyncTransport => {
    const workerUrl = resolveSseWorkerUrl();
    const onAuthRequired = createAuthRequiredHandler({
      signal: ac.signal,
      client: directAwareClient,
      ...(nativeRefreshSession ? { refreshSession: nativeRefreshSession } : {}),
      reload: hasNativeAuth ? null : () => {
        if (isStaticShell || dsActive) {
          void loadDirectStoreModule().then((m) => { if (!ac.signal.aborted) void m.handleDirectStoreAuthExpired({
            root, client: rawClient, binding: dsBinding, basePath, win,
            teardown: () => { signedOut = true; destroySelf?.(); },
            navigate: win && !options.url ? (u) => win.location.replace(u) : null,
          }); });
        } else if (win && !options.url) win.location.reload();
      },
      resumeAuth: () => {
        edgeAuthPaused = false;
        storeTransport?.resumeAuth();
        state.resumeAuth();
        pfAuth();
        if (edgePendingScopes.size > 0) scheduleEdgeScopeFlush();
      },
      onReconnecting: () => { sseLive = false; if (!edgeAuthPaused) syncPhase.value = 'reconnecting'; },
      onAuthExpired: async () => {
        sseLive = false;
        edgeAuthPaused = true;
        pfExpire();
        resetChromeSummary();
        approvals?.reset();
        storeTransport?.pauseAuth();
        iosWarmer?.cancel();
        if (hasNativeAuth && hasShellWarm) return;
        try { wipeEdgeCache(); } catch { /* ignore cleanup failure */ }
        clearBadgeCache();
        try { resetAttachmentRecentsRef?.(); } catch { /* ignore cleanup failure */ }
        try { wipeComputerRef?.(); } catch { /* ignore cleanup failure */ }
        try { void readCache?.purgeAuth().catch(() => undefined); } catch { /* ignore cleanup failure */ }
        try { void offlineCache?.handleAuthRequired().catch(() => undefined); } catch { /* ignore cleanup failure */ }
        try { onClearFilters?.(); } catch { /* ignore cleanup failure */ }
        clearStagedDelta(true);
        try { resetKeepAliveDetailsRef?.(false); } catch { /* ignore cleanup failure */ }
        if (swHandle?.supported) {
          await swHandle.authExpired();
          return;
        }
        const ctrl = win?.navigator?.serviceWorker?.controller;
        if (ctrl && typeof MessageChannel === 'function') {
          await new Promise<void>((ok) => {
            const mc = new MessageChannel();
            const done = (): void => { clearTimeout(t); mc.port1.close(); ok(); };
            const t = setTimeout(done, 150);
            mc.port1.onmessage = done;
            try { ctrl.postMessage({ type: 'AUTH_EXPIRED' }, [mc.port2]); } catch { done(); }
          });
        }
        const cs = win?.caches;
        if (cs) {
          const pfx = instanceCachePrefix(instanceId);
          await cs.keys().then((ks) => Promise.all(
            ks.filter((k) => k.startsWith(pfx) || k.startsWith(LEGACY_SW_CACHE_PREFIX))
              .map((k) => cs.delete(k).catch(() => false)),
          )).catch(() => undefined);
        }
      },
    });
    const isMobileWebView = isNativeHost || isWebViewNavigator(win?.navigator);
    const transportClient: ImpClient = {
      ...client,
      openSse(path, sseOpts) {
        const es = client.openSse(path, sseOpts);
        attachUiConstructSseListenerLocal(
          es,
          (payload, seq) => {
            if (ac.signal.aborted || forcedOffline) return;
            constructHostRef?.handleEvent(payload, {
              ...(seq !== undefined ? { seq } : {}),
              source: 'sse',
            });
          },
          () => state.sync.peek().storeId || storeId,
        );
        for (const kind of UPDATE_SSE_EVENTS) {
          es.addEventListener(kind, (ev: MessageEvent) => {
            if (ac.signal.aborted || forcedOffline || typeof ev?.data !== 'string' || !ev.data) return;
            try {
              const p: unknown = JSON.parse(ev.data);
              withUnifiedUpdates((u) => u.handleEvent(kind, p));
            } catch { /* ignore malformed SSE frame */ }
          });
        }
        return es;
      },
    };
    triggerAuthRequired = onAuthRequired;
    if (pendingAuthReq) { pendingAuthReq = false; onAuthRequired(); }
    let sawSseDrop = false;
    let applyChromeSummaryRef: ((sum: {
      readonly seq: number;
      readonly storeId: string;
      readonly waitingCount: number;
      readonly waitingForMeCount: number;
      readonly openApprovals: number;
      readonly activeTasks: number;
      readonly tasks: Readonly<Record<string, unknown>> | null;
      readonly extras?: Readonly<Record<string, unknown>>;
    }) => void) | null = null;
    handleReadCacheBoot = (payload, sid) => {
      if (ac.signal.aborted || signedOut) return;
      if (payload.as_of_seq > lastSeq.peek()) lastSeq.value = payload.as_of_seq;
      if (payload.schema_version > 0 && payload.schema_version !== knownSchemaVersion) {
        knownSchemaVersion = payload.schema_version;
        persistBootSession();
      }
      if (payload.store_uid && offlineCache) {
        void offlineCache.syncStoreFence({
          storeUid: payload.store_uid,
          ...(payload.schema_version > 0 ? { schemaVersion: payload.schema_version } : {}),
          pagesAndBlobsOnly: true,
        }).catch(() => false);
      }
      const cs = payload.chrome_summary;
      if (isRecord(cs)) {
        const w = cs['waiting_count'], a = cs['open_approvals'], t = cs['active_tasks'];
        if (typeof w === 'number' && typeof a === 'number' && typeof t === 'number') {
          // Match sse_worker.ts: splice_chrome_summary_frame emits rail extras at top level.
          const ex: Record<string, unknown> = {};
          let hx = false;
          for (const k of Object.keys(cs)) {
            if (!isProtoKey(k) && !/^(seq|store_id|waiting_(for_me_)?count|open_approvals|active_tasks|tasks)$/.test(k)) {
              ex[k] = cs[k];
              hx = true;
            }
          }
          const sq = cs['seq'];
          applyChromeSummaryRef?.({
            seq: typeof sq === 'number' && Number.isFinite(sq) && sq >= 0 ? sq : payload.as_of_seq,
            storeId: typeof cs['store_id'] === 'string' && cs['store_id'] ? cs['store_id'] : sid,
            waitingCount: w,
            waitingForMeCount: typeof cs['waiting_for_me_count'] === 'number' ? cs['waiting_for_me_count'] : 0,
            openApprovals: a,
            activeTasks: t,
            tasks: isRecord(cs['tasks']) ? cs['tasks'] : null,
            ...(hx ? { extras: ex } : {}),
          });
        }
      }
    };
    const onConnState = (connState: 'live' | 'reconnecting' | 'offline' | 'auth_required'): void => {
        if (ac.signal.aborted || signedOut) return;
        if (connState === 'auth_required') pfExpire();
        else if (connState === 'live' && !edgeAuthPaused) {
          if (!forcedOffline) sseLive = true;
          pfAuth();
        }
        if (!readCache) return;
        const activeSid = state.sync.peek().storeId || storeId;
        readCache.noteSseConnectionState(connState, activeSid);
        if (connState === 'reconnecting' || connState === 'offline') sawSseDrop = true;
        else if (connState === 'live' && sawSseDrop) { sawSseDrop = false; void catchupReadCache(activeSid); }
    };
    const makeHttpTr = (): StoreTransport => createStoreTransport({
      client: transportClient,
      instanceId,
      signal: ac.signal,
      ...(options.attemptTimeoutMs !== undefined ? { attemptTimeoutMs: options.attemptTimeoutMs } : {}),
      ...(workerUrl && !isMobileWebView ? { workerUrl } : { useSharedWorker: false }),
      onAuthRequired,
      onUiVersion: (ver) => {
        uiVersion = ver;
        hotReload.handleServerBuild(ver);
      },
      onDomainRev: (delta) => {
        if (ac.signal.aborted || signedOut || forcedOffline) return;
        readCache?.applyDomainRevEvent(delta);
      },
      onConnectionState: onConnState,
      onTrace: (raw) => {
        if (!raw) {
          doc.dispatchEvent(new CustomEvent('imp-trace-reset'));
          return;
        }
        const detail = projectTraceProgressDetail(raw);
        if (detail) doc.dispatchEvent(new CustomEvent('imp-trace-progress', { detail }));
      },
      onChromeSummary: (sum) => {
        applyChromeSummaryRef?.(sum);
      },
    });
    let resolvedTr: StoreTransport | null = null;
    let ensureTrPromise: Promise<StoreTransport> | null = null;
    let pendingPaused = false;
    let pendingAuthPaused = false;
    let pendingClosed = false;
    const ensureTr = (): Promise<StoreTransport> => {
      if (resolvedTr) return Promise.resolve(resolvedTr);
      ensureTrPromise ??= (async () => {
        const b = directStoreReady ? await directStoreReady : null;
        if (resolvedTr) return resolvedTr;
        const created = b
          ? (await loadDirectStoreModule()).createDirectStoreSyncTransport({
              client: transportClient,
              binding: b,
              signal: ac.signal,
              onAuthRequired,
              onConnectionState: onConnState,
              onStoreEvent: (sid, ev) => {
                if (ac.signal.aborted || signedOut || forcedOffline) return;
                void readCache?.applyStoreEvents([ev], { storeId: sid });
                syncEng?.onStoreEvent(sid, ev);
              },
            })
          : makeHttpTr();
        if (pendingPaused) created.pause();
        if (pendingAuthPaused) created.pauseAuth();
        if (pendingClosed) created.close();
        resolvedTr = created;
        return created;
      })();
      return ensureTrPromise;
    };
    const tr: StoreTransport = directStoreReady
      ? {
          tabId: `ds-${instanceId}`,
          mode: 'direct',
          uiVersion: null,
          connect: (c, f, s) => {
            void ensureTr().then((t) => {
              if (!s.aborted && !pendingClosed) t.connect(c, f, s);
            });
          },
          connectMany: (cs, f, s) => {
            void ensureTr().then((t) => {
              if (!s.aborted && !pendingClosed) t.connectMany(cs, f, s);
            });
          },
          read: (sid, q, s) => ensureTr().then((t) => t.read(sid, q, s)),
          commit: (r, s) => ensureTr().then((t) => t.commit(r, s)),
          probeOp: (sid, id, s) => ensureTr().then((t) => t.probeOp ? t.probeOp(sid, id, s) : { status: 'unknown' as const, committed: false }),
          subscribeTraces: (cb, sig) => {
            let unsub: (() => void) | null = null;
            let canceled = false;
            void ensureTr().then((t) => {
              if (!canceled && !pendingClosed && !sig?.aborted && t.subscribeTraces) {
                unsub = t.subscribeTraces(cb, sig);
              }
            });
            return () => {
              canceled = true;
              unsub?.();
            };
          },
          pause: () => { pendingPaused = true; resolvedTr?.pause(); },
          pauseAuth: () => { pendingAuthPaused = true; resolvedTr?.pauseAuth(); },
          reopen: () => { pendingPaused = false; resolvedTr?.reopen(); },
          resumeAuth: () => { pendingAuthPaused = false; resolvedTr?.resumeAuth(); },
          close: () => { pendingClosed = true; resolvedTr?.close(); },
        }
      : makeHttpTr();
    applyChromeSummaryRef = (sum) => {
        if (ac.signal.aborted || forcedOffline) return;
        const curSync = state.sync.peek();
        if (curSync.authRequired === true || (curSync.phase as string) === 'paused_auth') return;
        const activeSid = curSync.storeId || storeId;
        if (sum.storeId && sum.storeId !== activeSid) return;
        const prev = chromeSummary.peek();
        const sameStore = Boolean(prev && prev.storeId === sum.storeId);
        // Drop stale slow /api/boot frames while allowing equal-seq telemetry refreshes.
        if (sameStore && sum.seq < lastChromeSeq) return;
        lastChromeSeq = sameStore ? Math.max(lastChromeSeq, sum.seq) : sum.seq;
        hasChromeSummary = true;
        clearApprovalsFallbackTimer();
        const tasksObj = sum.tasks ? (sum.tasks as JsonObject) : null;
        const tasksJson = tasksObj ? JSON.stringify(tasksObj) : '';
        const extrasObj = sum.extras ? (sum.extras as JsonObject) : null;
        const extrasJson = extrasObj ? JSON.stringify(extrasObj) : '';
        if (
          !prev ||
          prev.storeId !== sum.storeId ||
          prev.waitingCount !== sum.waitingCount ||
          prev.waitingForMeCount !== sum.waitingForMeCount ||
          prev.openApprovals !== sum.openApprovals ||
          prev.activeTasks !== sum.activeTasks ||
          tasksJson !== lastChromeTasksJson ||
          extrasJson !== lastChromeExtrasJson
        ) {
          lastChromeTasksJson = tasksJson;
          lastChromeExtrasJson = extrasJson;
          chromeSummary.value = Object.freeze<ChromeSummarySnapshot>({
            seq: sum.seq,
            storeId: sum.storeId,
            waitingCount: sum.waitingCount,
            waitingForMeCount: sum.waitingForMeCount,
            openApprovals: sum.openApprovals,
            activeTasks: sum.activeTasks,
            tasks: tasksObj,
            ...(extrasObj ? { extras: extrasObj } : {}),
          });
        }
        const prevAppr = lastChromeApprovals;
        lastChromeApprovals = sum.openApprovals;
        if (approvalsEnabled && sum.openApprovals !== prevAppr) {
          if (sum.openApprovals > 0) {
            approvalsInitialRefreshSent = true;
            void approvals?.refresh({
              invalidate: prevAppr !== null,
              expectedCount: sum.openApprovals,
            });
          } else if (prevAppr !== null && prevAppr > 0) {
            approvals?.reset();
          }
        }
    };
    storeTransport = tr;
    let injectedAt: { storeUid: string; seq: number } | null = null;
    let clearActiveSuppress: (() => void) | null = null;
    return {
      read: async (storeId, req, sig) => {
        let res;
        try {
          res = await tr.read(storeId, req, sig);
        } catch (err) {
          clearActiveSuppress?.();
          throw err;
        }
        if (
          req.kind === 'table' &&
          res.kind === 'table' &&
          QUOTA_TABLE_SET.has(req.table) &&
          !req.filters?.length &&
          !req.cursor
        ) {
          queriedQuotaTables.add(req.table);
          const map = new Map<string | number, string>();
          for (const item of res.items) {
            const row = item as TableRowRecord;
            map.set(row.pk, JSON.stringify(row.fields));
          }
          quotaRowDigests.set(req.table, map);
        } else if (res.kind === 'nodes') {
          for (const node of res.items) {
            if (!node.deleted && isAgentQuotaNode(node.id, node.tags)) {
              noteAgentQuotaNode(node.id, node.tags, node.body, false, true);
            }
          }
        } else if (res.kind === 'node' && res.node && !res.node.deleted) {
          if (isAgentQuotaNode(res.node.id, res.node.tags)) {
            noteAgentQuotaNode(res.node.id, res.node.tags, res.node.body, false, true);
          }
        }
        return res;
      },
      commit: async (req, sig) => {
        if (ensureNativeOutboxBridgeRef) {
          if (nativeOutboxBootDrain) await nativeOutboxBootDrain.catch(() => undefined);
          const b = nativeOutboxBridge ?? await ensureNativeOutboxBridgeRef();
          const hit = b ? await b.interceptCommit(req.clientOpId, req.storeId, tr.probeOp ? (sid, id, s) => tr.probeOp!(sid, id, s) : undefined, sig) : null;
          if (hit) return hit;
        }
        return tr.commit(req, sig);
      },
      ...(tr.probeOp ? { probeOp: (sid, clientOpId, sig) => tr.probeOp!(sid, clientOpId, sig) } : {}),
      connect(cursor, onEvent, sig) {
        if (
          injectedAt !== null &&
          (cursor.sinceSeq !== injectedAt.seq ||
            (Boolean(cursor.storeUid) &&
              Boolean(injectedAt.storeUid) &&
              cursor.storeUid !== injectedAt.storeUid))
        ) {
          injectedAt = null;
        }
        let txOffset = 0;
        let appliedSeq = cursor.sinceSeq;
        let hasHello = false;
        let suppressUntilResync = false;
        let latestMeta = {
          storeUid: cursor.storeUid ?? '',
          schemaVersion: cursor.schemaVersion ?? 0,
          headSeq: cursor.sinceSeq,
          eventsFloorSeq: 0,
        };
        const resyncThis = (): void => {
          if (sig.aborted) return;
          quotaRowDigests.clear();
          const ev: WorkbenchStoreDeltaEvent = {
            kind: 'resync',
            storeId: cursor.storeId,
            reason: 'gap_exceeded',
            ...(latestMeta.storeUid ? { storeUid: latestMeta.storeUid } : {}),
            ...(latestMeta.schemaVersion ? { schemaVersion: latestMeta.schemaVersion } : {}),
            headSeq: latestMeta.headSeq,
            eventsFloorSeq: latestMeta.eventsFloorSeq,
          };
          onEvent(ev);
          notifyStoreDeltaListeners(ev);
        };
        const injectOps = (ops: readonly SyncDeltaOp[]): boolean => {
          if (sig.aborted || !hasHello || suppressUntilResync || ops.length === 0) return false;
          txOffset += 1;
          injectedAt = { storeUid: latestMeta.storeUid, seq: appliedSeq };
          onEvent({
            kind: 'delta',
            storeId: cursor.storeId,
            txSeq: appliedSeq + txOffset,
            lastSeq: appliedSeq,
            ops,
          });
          return true;
        };
        const clearSuppress = (): void => { suppressUntilResync = false; };
        const emitStatus = (next: 'live' | 'offline'): void => {
          if (!sig.aborted) onEvent({ kind: 'status', state: next });
        };
        clearActiveSuppress = clearSuppress;
        emitTransportResync = resyncThis;
        emitTransportStatus = emitStatus;
        emitQuotaTableOps = injectOps;
        sig.addEventListener('abort', () => {
          sseLive = false;
          if (clearActiveSuppress === clearSuppress) clearActiveSuppress = null;
          if (emitTransportResync === resyncThis) emitTransportResync = null;
          if (emitTransportStatus === emitStatus) emitTransportStatus = null;
          if (emitQuotaTableOps === injectOps) emitQuotaTableOps = null;
        }, { once: true });
        const unboundColdBoot = !cursor.storeUid && cursor.sinceSeq === 0;
        const initSchema = cursor.schemaVersion ?? 0;
        let streamSeq = cursor.sinceSeq;
        let streamUid = cursor.storeUid ?? '';
        let streamSchema = initSchema;
        let helloTriggeredSync: { reason: 'gap_exceeded' | 'schema_changed'; headSeq: number; schemaVersion: number } | null = null;
        const wrappedCursor = cursor.shouldHydrate
          ? {
              ...cursor,
              shouldHydrate: (h: Parameters<NonNullable<typeof cursor.shouldHydrate>>[0]) =>
                cursor.shouldHydrate!(h) || (!!h.table && !!storeDeltaTables.get(h.table) && (!unboundColdBoot || (hasHello && (h.seq == null || h.seq > bootHelloSeq)))),
            }
          : cursor;
        tr.connect(wrappedCursor, (ev) => {
          if (ev.kind === 'hello') {
            const isInitialConnectHello = !hasHello;
            suppressUntilResync = false;
            if (isInitialConnectHello && unboundColdBoot) appliedSeq = ev.headSeq;
            const prevAppliedSeq = appliedSeq;
            const willResync =
              (Boolean(latestMeta.storeUid) && ev.storeUid !== latestMeta.storeUid) ||
              (latestMeta.schemaVersion > 0 && ev.schemaVersion !== latestMeta.schemaVersion) ||
              appliedSeq > ev.headSeq ||
              (ev.headSeq > 0 && appliedSeq < ev.eventsFloorSeq);
            hasHello = true;
            if (willResync) {
              txOffset = 0;
              appliedSeq = ev.headSeq;
              quotaRowDigests.clear();
            }
            if (ev.uiVersion) uiVersion = ev.uiVersion;
            if (unifiedUpdates) unifiedUpdates.handleReconnectHello(ev.uiVersion);
            if (typeof ev.schemaVersion === 'number' && ev.schemaVersion > 0 && ev.schemaVersion !== knownSchemaVersion) {
              knownSchemaVersion = ev.schemaVersion;
              persistBootSession();
              void iosWarmer?.reportSchemaVersion(knownSchemaVersion);
            }
            edgeAuthPaused = false;
            const uidRotated = Boolean(ev.storeUid && edgeStoreUid && ev.storeUid !== edgeStoreUid);
            const edgeUidMismatch = Boolean(ev.storeUid && edgeSnapUid && ev.storeUid !== edgeSnapUid);
            if (initialHeadSeq === null || uidRotated) initialHeadSeq = ev.headSeq;
            if (uidRotated) {
              resetEdgeSeqWatermark(true);
              coldUnboundSchema = false;
              adoptColdSchemaPages = false;
            } else if (edgeUidMismatch) {
              resetEdgeSeqWatermark(true);
            }
            if (ev.storeUid) {
              onStoreUidEvent?.(ev.storeUid, uidRotated);
              edgeStoreUid = ev.storeUid;
            }
            const isFirstHello = bootHelloState === 'pending';
            const isColdSchemaHandshake = isFirstHello
              && unboundColdBoot
              && !uidRotated
              && initSchema > 0
              && ev.schemaVersion > initSchema;
            if (isFirstHello) {
              if (
                isColdSchemaHandshake
                && (coldUnboundSchema
                  || (initialSchemaMeta === undefined && bootSession?.schemaVersion === ev.schemaVersion))
              ) {
                if (!signedOut && !ac.signal.aborted && offlineCache) {
                  adoptColdSchemaPages = false;
                  void offlineCache
                    .syncStoreFence({
                      ...(ev.storeUid ? { storeUid: ev.storeUid } : {}),
                      schemaVersion: ev.schemaVersion,
                      pagesAndBlobsOnly: false,
                      adoptUnboundPages: true,
                    })
                    .catch(() => false);
                } else {
                  adoptColdSchemaPages = true;
                }
              } else if (
                isColdSchemaHandshake
                && initialSchemaMeta === undefined
                && !signedOut
                && !ac.signal.aborted
                && offlineCache
              ) {
                void offlineCache
                  .syncStoreFence({
                    ...(ev.storeUid ? { storeUid: ev.storeUid } : {}),
                    schemaVersion: ev.schemaVersion,
                    pagesAndBlobsOnly: false,
                  })
                  .catch(() => false);
              }
              coldUnboundSchema = false;
              bootHelloState = 'awaiting_catchup';
              bootHelloSeq = ev.headSeq;
              bootHelloUid = ev.storeUid;
              bootHelloSchema = ev.schemaVersion;
              bootHelloSchemaSync = isColdSchemaHandshake;
            } else {
              bootHelloState = 'done';
              bootHelloSchemaSync = false;
            }
            latestMeta = {
              storeUid: ev.storeUid,
              schemaVersion: ev.schemaVersion,
              headSeq: ev.headSeq,
              eventsFloorSeq: ev.eventsFloorSeq,
            };
            sseLive = !forcedOffline;
            const helloSid = ev.storeId || storeId;
            if (ev.bootId) lastBootId = ev.bootId;
            const helloRevEpoch = ev.revEpoch?.trim() || '';
            if (helloRevEpoch) lastRevEpoch.set(helloSid, helloRevEpoch);
            else lastRevEpoch.delete(helloSid);
            if (readCache && !forcedOffline) {
              syncRcFence(helloSid, ev);
              const needCatchup = readCache.noteSseConnected(helloSid, {
                headSeq: ev.headSeq,
                ...(ev.bootId ? { bootId: ev.bootId } : {}),
                ...(helloRevEpoch ? { revEpoch: helloRevEpoch } : {}),
              });
              if (needCatchup) void catchupReadCache(helloSid);
            }
            if (!isNativeHost && swHandle?.supported && ev.headSeq > 0 && (ev.storeId || storeId) === storeId) {
              syncSwPushContextRef?.(ev.headSeq);
            }
            batch(() => {
              if (!forcedOffline) syncPhase.value = 'live';
              if (ev.headSeq > lastSeq.peek() || uidRotated) lastSeq.value = ev.headSeq;
            });
            if (uidRotated) {
              agentQuotaDigests.clear();
              resetChromeSummary();
              clearBadgeCache();
              approvals?.reset();
              constructBootstrapHydrated = false;
              constructHostRef?.reset();
              clearStagedDelta(true);
            }
            if (!forcedOffline) {
              state.retryNow();
              triggerStylesheetRecovery(true);
              if (!hasChromeSummary && (uidRotated || !approvalsInitialRefreshSent || bootHelloState === 'done')) {
                scheduleApprovalsInitialOrFallback(uidRotated);
              }
              if (uidRotated) void hydrateBootstrap();
            }
            const maxGap = typeof ev.maxGap === 'number' && ev.maxGap > 0 ? ev.maxGap : 0;
            const gapFloor = maxGap > 0 && ev.headSeq > maxGap ? ev.headSeq - maxGap : 0;
            const sameStreamUid = !streamUid || !ev.storeUid || streamUid === ev.storeUid;
            const sameStreamSchema = !streamSchema || !ev.schemaVersion || streamSchema === ev.schemaVersion;
            const isHelloGap = sameStreamUid
              && sameStreamSchema
              && gapFloor > ev.eventsFloorSeq
              && streamSeq >= ev.eventsFloorSeq
              && streamSeq < gapFloor;
            const edgeSeqGap = uidRotated
              || (!isColdSchemaHandshake && willResync)
              || isHelloGap
              || (edgeLoadedSeq >= 0 && ev.eventsFloorSeq > edgeLoadedSeq);
            if (edgeSeqGap) {
              void refreshActiveEdgeScopes(ev.headSeq, uidRotated || (edgeLoadedSeq >= 0 && ev.headSeq <= edgeLoadedSeq));
            } else if (ev.headSeq > 0 || edgePendingScopes.size > 0) {
              if (edgeLoadedSeq < 0 || ev.headSeq > edgeLoadedSeq || edgePendingScopes.size > 0) {
                const warmContiguous = !isFirstHello && edgeLoadedSeq >= 0 && prevAppliedSeq === edgeLoadedSeq;
                if (!warmContiguous) {
                  void refreshActiveEdgeScopes(ev.headSeq, false);
                } else if (edgePendingScopes.size > 0 && !isClientOffline()) {
                  scheduleEdgeScopeFlush();
                }
              }
            }
            // Coalesce `hello` + its immediately trailing same-head initial catch-up `resync` so
            // `createState` runs one snapshot batch instead of two:
            //  - same-store/same-schema gap (`headSeq - streamSeq > maxGap`): lift `eventsFloorSeq`
            //    on `hello` and swallow the trailing same-head `gap_exceeded` frame.
            //  - cold unbound boot where server `schemaVersion` exceeds default `initSchema = 1`:
            //    `createState` already resyncs and adopts `ev.schemaVersion` on `hello`, while
            //    keeping `schema_version` on the request preserves live mid-stream schema fencing;
            //    swallow only the single trailing same-head/same-schema `schema_changed` echo.
            if (ev.storeUid) streamUid = ev.storeUid;
            if (ev.schemaVersion) streamSchema = ev.schemaVersion;
            if (isColdSchemaHandshake) {
              helloTriggeredSync = { reason: 'schema_changed', headSeq: ev.headSeq, schemaVersion: ev.schemaVersion };
              streamSeq = ev.headSeq;
              txOffset = 0;
              appliedSeq = ev.headSeq;
              quotaRowDigests.clear();
              onEvent(ev);
              return;
            }
            if (isHelloGap) {
              helloTriggeredSync = { reason: 'gap_exceeded', headSeq: ev.headSeq, schemaVersion: ev.schemaVersion };
              streamSeq = ev.headSeq;
              txOffset = 0;
              appliedSeq = ev.headSeq;
              quotaRowDigests.clear();
              onEvent({ ...ev, eventsFloorSeq: gapFloor });
              return;
            }
            if (
              !willResync
              && isInitialConnectHello
              && injectedAt !== null
              && sameStreamUid
              && sameStreamSchema
              && prevAppliedSeq < ev.headSeq
            ) {
              // A prior connection injected table-delta ops (advancing `ingestor.lastTxSeq` to
              // `prevAppliedSeq + K`), and `createState` reconnected (e.g. `online` / `resumeAuth`)
              // behind `headSeq` without resetting `ingestor`. Force a single `gap_exceeded`
              // resync so `ingestor` resets at `>= headSeq` and never silently drops replayed
              // deltas `prevAppliedSeq + 1 .. prevAppliedSeq + K`.
              helloTriggeredSync = null;
              suppressUntilResync = true;
              streamSeq = ev.headSeq;
              txOffset = 0;
              appliedSeq = ev.headSeq;
              quotaRowDigests.clear();
              onEvent({ ...ev, eventsFloorSeq: ev.headSeq });
              return;
            }
            if (!sameStreamUid || !sameStreamSchema || streamSeq < ev.eventsFloorSeq) {
              streamSeq = ev.headSeq;
            }
            helloTriggeredSync = null;
            if (!willResync && appliedSeq === ev.headSeq) {
              if (txOffset === 0) injectedAt = null;
              onEvent({ ...ev, lastTxSeq: ev.headSeq + txOffset });
            } else {
              onEvent(ev);
            }
            return;
          } else if (ev.kind === 'resync') {
            const uidRotated = Boolean(ev.storeUid && edgeStoreUid && ev.storeUid !== edgeStoreUid);
            const resetWatermark = uidRotated || ev.reason === 'store_changed' || ev.reason === 'cursor_ahead';
            if (resetWatermark) {
              resetEdgeSeqWatermark(true);
              coldUnboundSchema = false;
              adoptColdSchemaPages = false;
            }
            if (uidRotated && typeof ev.headSeq === 'number') initialHeadSeq = ev.headSeq;
            if (uidRotated || ev.reason === 'store_changed' || ev.storeUid) {
              onStoreUidEvent?.(ev.storeUid ?? '', uidRotated || ev.reason === 'store_changed');
            }
            if (ev.storeUid) {
              edgeStoreUid = ev.storeUid;
              streamUid = ev.storeUid;
            }
            if (ev.schemaVersion) {
              streamSchema = ev.schemaVersion;
              if (ev.schemaVersion > 0 && ev.schemaVersion !== knownSchemaVersion) {
                knownSchemaVersion = ev.schemaVersion;
                persistBootSession();
                void iosWarmer?.reportSchemaVersion(knownSchemaVersion);
              }
            }
            if (ev.reason === 'schema_changed') {
              void iosWarmer?.reportSchemaVersion(knownSchemaVersion);
            }
            if (typeof ev.headSeq === 'number') {
              latestMeta = {
                ...latestMeta,
                ...(ev.storeUid ? { storeUid: ev.storeUid } : {}),
                ...(ev.schemaVersion ? { schemaVersion: ev.schemaVersion } : {}),
                headSeq: resetWatermark ? ev.headSeq : Math.max(latestMeta.headSeq, ev.headSeq),
              };
              if (resetWatermark || ev.headSeq > lastSeq.peek()) lastSeq.value = ev.headSeq;
              streamSeq = ev.headSeq;
            }
            const rSeq = typeof ev.headSeq === 'number' ? ev.headSeq : latestMeta.headSeq;
            const isBootReason = ev.reason === 'gap_exceeded'
              || (
                ev.reason === 'schema_changed'
                && bootHelloSchemaSync
                && typeof ev.schemaVersion === 'number'
                && ev.schemaVersion === bootHelloSchema
              );
            const isBootCatchup = bootHelloState === 'awaiting_catchup'
              && isBootReason
              && !uidRotated
              && (!ev.storeUid || !bootHelloUid || ev.storeUid === bootHelloUid)
              && typeof ev.headSeq === 'number'
              && ev.headSeq === bootHelloSeq;
            bootHelloState = 'done';
            bootHelloSchemaSync = false;
            if (!isBootCatchup) {
              coldUnboundSchema = false;
              adoptColdSchemaPages = false;
            }
            const rsSid = ev.storeId || storeId;
            const rsRevEpoch = ev.revEpoch?.trim() || '';
            if (rsRevEpoch) lastRevEpoch.set(rsSid, rsRevEpoch);
            else if (!isBootCatchup && (ev.reason === 'store_changed' || ev.reason === 'schema_changed')) {
              lastRevEpoch.delete(rsSid);
            }
            if (readCache) {
              syncRcFence(rsSid, ev);
              let needCatchup = !isBootCatchup;
              if (!isBootCatchup) {
                readCache.noteSseResync(rsSid, ev.headSeq);
              } else if (typeof ev.headSeq === 'number' && !forcedOffline) {
                needCatchup = readCache.noteSseConnected(rsSid, {
                  headSeq: ev.headSeq,
                  ...(rsRevEpoch ? { revEpoch: rsRevEpoch } : {}),
                });
              }
              if (needCatchup) void catchupReadCache(rsSid);
            }
            if (rSeq > 0 || !isBootCatchup) {
              void refreshActiveEdgeScopes(rSeq, !isBootCatchup);
            }
            if (ev.reason === 'gap_exceeded' || ev.reason === 'cursor_ahead') {
              void offlineCache?.markPagesStale().catch(() => 0);
            }
            if (!isBootCatchup) {
              void refreshSettingsFromEvent([]);
              void hydrateBootstrap();
              void refreshAttachmentSources();
              quotaVersion.value = quotaVersion.peek() + 1;
              catalogVersion.value = catalogVersion.peek() + 1;
            }
            const swallowTrailingSync = helloTriggeredSync !== null
              && ev.reason === helloTriggeredSync.reason
              && !uidRotated
              && typeof ev.headSeq === 'number'
              && ev.headSeq === helloTriggeredSync.headSeq
              && (
                helloTriggeredSync.reason !== 'schema_changed'
                || (typeof ev.schemaVersion === 'number' && ev.schemaVersion === helloTriggeredSync.schemaVersion)
              );
            helloTriggeredSync = null;
            if (swallowTrailingSync) return;
            suppressUntilResync = false;
            txOffset = 0;
            if (typeof ev.headSeq === 'number') appliedSeq = ev.headSeq;
            quotaRowDigests.clear();
            if (resetWatermark) {
              agentQuotaDigests.clear();
              resetChromeSummary();
              approvals?.reset();
              constructBootstrapHydrated = false;
              constructHostRef?.reset();
              clearStagedDelta(true);
            }
            if (!forcedOffline && !hasChromeSummary && (!isBootCatchup || resetWatermark || !approvalsInitialRefreshSent)) {
              scheduleApprovalsInitialOrFallback(resetWatermark);
            }
            if (!isBootCatchup || resetWatermark) {
              notifyStoreDeltaListeners(ev);
            }
          } else if (ev.kind === 'status') {
            if (ev.state !== 'live') {
              bootHelloState = 'done';
              bootHelloSchemaSync = false;
              helloTriggeredSync = null;
            }
            if (ev.state === 'offline' || ev.state === 'auth_required') {
              sseLive = false;
              syncPhase.value = 'offline';
            } else if (ev.state === 'live') {
              if (forcedOffline) return;
              sseLive = true;
              const wasLive = syncPhase.peek() === 'live';
              syncPhase.value = 'live';
              if (!wasLive) {
                triggerStylesheetRecovery(true);
                if (edgePendingScopes.size > 0) scheduleEdgeScopeFlush();
                if (!hasChromeSummary && !approvalsInitialRefreshSent) {
                  scheduleApprovalsInitialOrFallback(false);
                }
                if (bootstrapFailed) void hydrateBootstrap();
              }
            } else {
              sseLive = false;
              syncPhase.value = forcedOffline || (win?.navigator && win.navigator.onLine === false) ? 'offline' : 'reconnecting';
            }
          } else if (ev.kind === 'delta') {
            if (suppressUntilResync) return;
            bootHelloState = 'done';
            bootHelloSchemaSync = false;
            helloTriggeredSync = null;
            if (ev.lastSeq > streamSeq) streamSeq = ev.lastSeq;
            if (ev.lastSeq > latestMeta.headSeq) latestMeta = { ...latestMeta, headSeq: ev.lastSeq };
            if (ev.lastSeq > lastSeq.peek()) lastSeq.value = ev.lastSeq;
            if (!forcedOffline) {
              sseLive = true;
              if (syncPhase.peek() !== 'live') syncPhase.value = 'live';
            }
            let edgeTouched = false;
            let quotaTouched = false;
            let catalogTouched = false;
            let manifestDirty = false;
            for (const op of ev.ops) {
              const opTable = deltaOpTableName(op);
              if (op.kind === 'put_node') {
                applyNodeToShellSignals(op.node);
                if (
                  isAgentQuotaNode(op.node.id, op.node.tags) &&
                  noteAgentQuotaNode(op.node.id, op.node.tags, op.node.body, op.node.deleted, false)
                ) {
                  quotaTouched = true;
                }
                approvals?.handleNode({
                  id: op.node.id,
                  tags: op.node.tags,
                  body: op.node.body,
                  ...(op.node.deleted !== undefined ? { deleted: op.node.deleted } : {}),
                });
                constructHostRef?.handleNode(op.node, { seq: ev.lastSeq, source: 'node' });
                if (isUpdateNode(op.node.id, op.node.tags)) withUnifiedUpdates((u) => u.handleNode(op.node));
              } else if (op.kind === 'patch_node' && isUpdateNode(op.id)) {
                const cached = state.node(op.id).peek();
                const body = isRecord(cached?.body) ? { ...cached.body, ...op.patch } : op.patch;
                withUnifiedUpdates((u) => u.handleNode({ id: op.id, ...(cached ? { tags: cached.tags } : {}), body }));
              } else if (
                op.kind === 'patch_node' &&
                (op.id.startsWith('agent:') || agentQuotaDigests.has(op.id))
              ) {
                const cached = state.node(op.id).peek();
                if (cached) {
                  const baseBody = isRecord(cached.body) ? cached.body : {};
                  const merged: Record<string, unknown> = {
                    ...baseBody,
                    ...op.patch,
                    ...(isRecord(baseBody['meta']) && isRecord(op.patch['meta'])
                      ? { meta: { ...baseBody['meta'], ...op.patch['meta'] } }
                      : {}),
                    ...(isRecord(baseBody['spec']) && isRecord(op.patch['spec'])
                      ? { spec: { ...baseBody['spec'], ...op.patch['spec'] } }
                      : {}),
                  };
                  if (noteAgentQuotaNode(op.id, cached.tags, merged, cached.deleted, false)) {
                    quotaTouched = true;
                  }
                } else if (
                  AGENT_QUOTA_BODY_KEYS.some((k) => k in op.patch) ||
                  'meta' in op.patch ||
                  'spec' in op.patch
                ) {
                  quotaTouched = true;
                }
              } else if (op.kind === 'set_tags') {
                const isAgent = op.tags.includes('actor') && op.tags.includes('agent');
                const wasAgent = agentMentionNodeIds.has(op.id) || op.id.startsWith('agent:');
                if (!isAgent && wasAgent) {
                  removeAgentMention(op.id);
                }
                const cached = state.node(op.id).peek();
                if (isAgent || wasAgent || op.tags.includes('actor') || op.tags.includes('agent')) {
                  const changed = cached
                    ? noteAgentQuotaNode(op.id, op.tags, cached.body, cached.deleted, false)
                    : (agentQuotaDigests.delete(op.id), true);
                  if (changed) quotaTouched = true;
                }
                if (cached) {
                  applyNodeToShellSignals({ ...cached, tags: op.tags });
                } else if (!explicitMentions.peek() && isAgent) {
                  void hydrateBootstrap();
                }
                approvals?.handleNode({
                  id: op.id,
                  tags: op.tags,
                  ...(cached ? { body: cached.body } : {}),
                });
                constructHostRef?.handleNode(
                  {
                    id: op.id,
                    tags: op.tags,
                    version: op.version,
                    updated_at: op.updated_at,
                    ...(cached ? { body: cached.body } : {}),
                  },
                  { seq: ev.lastSeq, source: 'node' },
                );
              } else if (op.kind === 'delete_node') {
                const nid = op.id;
                const wasAgent =
                  agentMentionNodeIds.has(nid) ||
                  nid.startsWith('agent:') ||
                  agentQuotaDigests.has(nid);
                if (edgeFetchInflight > 0) edgeInflightOps.push({ seq: ev.lastSeq, apply: () => delSnapEdge(nid) });
                if (delSnapEdge(nid)) edgeTouched = true;
                removeAgentMention(nid);
                notifyThreadRemoved(nid);
                approvals?.handleNodeDeleted(nid);
                constructHostRef?.handleNodeDeleted(nid);
                unifiedUpdates?.handleNodeDeleted(nid);
                if (wasAgent) {
                  agentQuotaDigests.delete(nid);
                  quotaTouched = true;
                }
                if (offlineCache) {
                  const oc = offlineCache;
                  const runStrip = (): void => { if (!ac.signal.aborted) void oc.stripDeletedNode(nid).catch(() => 0); };
                  frameQueue.schedule('P2', runStrip, { key: `wb:strip-node:${nid}`, signal: ac.signal });
                }
              } else if (op.kind === 'delete_edge') {
                const { src, dst, edgeKind } = op;
                if (edgeFetchInflight > 0) edgeInflightOps.push({ seq: ev.lastSeq, apply: () => delSnapEdge(src, dst, edgeKind) });
                if (delSnapEdge(src, dst, edgeKind)) edgeTouched = true;
              } else if (op.kind === 'put_edge') {
                const edge = op.edge;
                if (edgeFetchInflight > 0) edgeInflightOps.push({ seq: ev.lastSeq, apply: () => putSnapEdge(edge) });
                if (putSnapEdge(edge)) edgeTouched = true;
              } else if (
                op.kind === 'emit_event' &&
                (op.eventKind === 'config.updated' || op.eventKind.startsWith('settings.'))
              ) {
                const rawPaths = op.payload?.['changed_paths'];
                const changed = Array.isArray(rawPaths)
                  ? rawPaths.filter((x: unknown): x is string => typeof x === 'string')
                  : [];
                if (changed.some((p) => p.startsWith('plugins.') || p.startsWith('providers'))) {
                  invalidateProvidersCacheRef?.(true);
                }
                void refreshSettingsFromEvent(changed);
                void refreshAttachmentSources();
                if (
                  changed.length === 0 ||
                  changed.some((p) => p === 'models' || p.startsWith('models.') || p.startsWith('providers'))
                ) {
                  catalogTouched = true;
                  quotaTouched = true;
                }
              } else if (opTable === 'models') {
                catalogTouched = true;
                quotaTouched = true;
              } else if (opTable === 'quota_profiles' || opTable === 'agents') {
                quotaTouched = true;
              } else if (
                (op.kind === 'emit_event' && (op.eventKind.startsWith('plugin.') || op.eventKind.startsWith('plugins.'))) ||
                opTable === 'plugins'
              ) {
                const isStatusPulse = op.kind === 'emit_event' && op.eventKind === 'plugin.status';
                invalidateProvidersCacheRef?.(!isStatusPulse);
                if (!isStatusPulse) void refreshAttachmentSources();
                if (!isStatusPulse) manifestDirty = true;
                refreshSettingsVersionsRef?.();
                catalogTouched = true;
              } else if (op.kind === 'emit_event' && UPDATE_SSE_SET.has(op.eventKind)) {
                withUnifiedUpdates((u) => u.handleEvent(op.eventKind, op.payload, op.target));
              } else if (op.kind === 'emit_event' && op.eventKind === 'models.refresh') {
                catalogTouched = true;
                quotaTouched = true;
              } else if (op.kind === 'emit_event' && isAgentQuotaRelevantEvent(op.eventKind)) {
                quotaTouched = true;
              } else if (
                op.kind === 'emit_event' &&
                (op.eventKind === 'quota.updated' ||
                  op.eventKind === 'usage.synced' ||
                  op.eventKind === 'quota.refresh.started' ||
                  op.eventKind === 'quota.refresh.failed')
              ) {
                handleQuotaSyncEvent(op.eventKind, ev.lastSeq, op.payload);
              } else if (
                op.kind === 'emit_event' &&
                (op.eventKind === TOOL_ACCESS_REQUESTED_EVENT || op.eventKind === TOOL_ACCESS_RESOLVED_EVENT)
              ) {
                approvals?.handleEvent(op.eventKind, op.target, op.payload);
              } else if (op.kind === 'emit_event' && op.eventKind === UI_CONSTRUCT_EVENT_KIND) {
                constructHostRef?.handleEvent(op.payload, { seq: ev.lastSeq, source: 'sse' });
              } else if (
                op.kind === 'emit_event' &&
                (op.eventKind === 'view.class.deleted' ||
                  op.eventKind === 'view.class.restored' ||
                  (op.eventKind === 'view.instance.created' && isRecord(op.payload) && op.payload['surface'] === 'page') ||
                  op.eventKind === 'view.instance.deleted' ||
                  op.eventKind === 'view.instance.restored' ||
                  op.eventKind === 'view.instance.moved' ||
                  op.eventKind === 'view.journal.recovered')
              ) {
                manifestDirty = true;
              }
            }
            if (manifestDirty && activePluginsSettled.peek() && reconcileManifestRef) void reconcileManifestRef();
            if (catalogTouched) catalogVersion.value = catalogVersion.peek() + 1;
            if (quotaTouched) quotaVersion.value = quotaVersion.peek() + 1;
            if (edgeLoadedSeq >= 0 && ev.lastSeq > edgeLoadedSeq) {
              edgeLoadedSeq = ev.lastSeq;
              for (const [k, s] of edgeScopeSeq) {
                if (s >= edgeRequiredSeq) edgeScopeSeq.set(k, ev.lastSeq);
              }
            }
            if (edgeTouched) {
              edgeSnapVersion.value = edgeSnapVersion.peek() + 1;
              scheduleEdgeSnapshotPersist();
            }
            if (ev.lastSeq > appliedSeq) appliedSeq = ev.lastSeq;
            if (txOffset > 0) {
              injectedAt = { storeUid: latestMeta.storeUid, seq: appliedSeq };
            }
            const forwarded = txOffset ? { ...ev, txSeq: ev.txSeq + txOffset } : ev;
            onEvent(forwarded);
            notifyStoreDeltaListeners(forwarded);
            return;
          }
          onEvent(ev);
        }, sig);
      },
    };
  };

  const persistBootSession = (override?: { readonly uiVersion?: string; readonly bootUrl?: string }): void => {
    if (!liveSync || signedOut || !safeLocalStorage) return;
    if (override?.bootUrl) knownBootUrl = override.bootUrl;
    writeBootSession(safeLocalStorage, instanceId, {
      principalHash,
      userName: viewerUserName.peek(),
      storeId,
      schemaVersion: knownSchemaVersion,
      uiVersion: override?.uiVersion || loadedUiBuildId,
      authRequired,
      bootUrl: knownBootUrl,
    });
  };
  const pickManifestBootUrl = (mf: WorkbenchPluginManifest): string =>
    mf.enabled.find((e) => e.name === 'workbench' && isFirstPartyPluginEntry(e) && e.bootUrl)?.bootUrl
    ?? mf.enabled.find((e) => isFirstPartyPluginEntry(e) && e.bootUrl)?.bootUrl
    ?? '';
  const persistPluginManifest = async (
    mf: WorkbenchPluginManifest,
    updateSession = true,
    preserveVersions?: readonly (string | null | undefined)[],
  ): Promise<boolean> => {
    if (!liveSync || signedOut || mf.ok === false || mf.enabled.length === 0) return false;
    if (mf.authRequired !== undefined) setAuthRequired(mf.authRequired);
    const bootUrl = pickManifestBootUrl(mf);
    if (updateSession) {
      persistBootSession({
        ...(mf.uiVersion ? { uiVersion: mf.uiVersion } : {}),
        ...(bootUrl ? { bootUrl } : {}),
      });
    }
    if (!offlineCache) return false;
    const preserveKeys = preserveVersions
      ?.filter((v): v is string => typeof v === 'string' && v.length > 0)
      .map((v) => snapPageKey(`mvp_plugins:${v}`));
    const preserveOpt = preserveKeys?.length ? { preserveKeys } : {};
    const payload = serializePluginManifestForCache(mf, basePath);
    let ok = true;
    if (mf.uiVersion) {
      ok = await offlineCache.putPage({
        key: snapPageKey(`mvp_plugins:${mf.uiVersion}`),
        scopeKey: 'snap',
        kind: 'snap',
        pinned: 1,
        schemaVersion: knownSchemaVersion,
        payload,
        ...preserveOpt,
      }).catch(() => false);
    }
    if (ok && (updateSession || !mf.uiVersion)) {
      const snapOk = await offlineCache.putPage({
        key: snapPageKey('mvp_plugins'),
        scopeKey: 'snap',
        kind: 'snap',
        pinned: 1,
        schemaVersion: knownSchemaVersion,
        payload,
        ...preserveOpt,
      }).catch(() => false);
      ok = ok && snapOk;
    }
    return ok;
  };
  const handleRemotePurge = (): void => {
    cancelNavIntentPrefetch?.();
    if (signedOut || ac.signal.aborted) return;
    signedOut = true;
    viewerPrincipal = '';
    catalogUpdateCount.value = 0;
    serverUpdatingSig.value = false;
    clearBadgeCache({ disable: true });
    pfExpire(true);
    wipeEdgeCache();
    resetSettingsRemoteStateRef?.(true);
    onClearFilters?.(false);
    void readCache?.purgeAuth().catch(() => undefined);
    offlineCache?.clearMemory();
    clearStagedDelta(false);
    destroySelf?.();
    renderSignedOutScreen();
  };
  const persistConstructSnapshot = async (serialized: readonly JsonObject[]): Promise<void> => {
    if (!offlineCache || signedOut || ac.signal.aborted) return;
    if (serialized.length === 0) {
      await offlineCache.deletePage(UI_CONSTRUCT_SNAP_KEY).catch(() => undefined);
      return;
    }
    await offlineCache.putPage({
      key: UI_CONSTRUCT_SNAP_KEY,
      scopeKey: 'snap',
      kind: 'snap',
      schemaVersion: knownSchemaVersion,
      payload: { ui_constructions: serialized } as unknown as JsonValue,
    }).catch(() => false);
  };
  const offlineCacheHooks = {
    maxBlobsBytes: MAX_THUMB_BLOBS_BYTES,
    // Seed the SSR (or persisted warm-session) store schema fence up front so genuine
    // cross-boot schema bumps always wipe remote pages, while leaving a brand-new cold boot
    // unbound so `adoptUnboundPages` preserves fresh same-boot `snap:*` pages on first `hello`.
    ...(initialSchemaMeta !== undefined
      ? { schemaVersion: initialSchemaMeta }
      : (bootSession?.schemaVersion !== undefined ? { schemaVersion: bootSession.schemaVersion } : {})),
    onRemoteClear: (info: { readonly includePinnedPages: boolean; readonly includeBlobs: boolean }): void => {
      if (info.includeBlobs || edgeHydratedFromCache) {
        resetEdgeSeqWatermark(true);
      } else {
        cancelEdgePersist();
        if (edgeSnapTotal > 0 && sseLive && !signedOut && !ac.signal.aborted) {
          scheduleEdgeSnapshotPersist();
        }
      }
      resetSettingsRemoteStateRef?.(info.includeBlobs);
      if (info.includeBlobs) {
        edgeStoreUid = '';
        resetAttachmentRecentsRef?.();
      } else {
        recentScopeEpoch += 1;
        pendingRecentSnap = null;
      }
    },
    onMemoryWarning: (): void => {
      releaseWarmAttachmentPreviewsRef?.();
      trimWarmViewsRef?.(true);
    },
  };
  const mkOfflineCache = (opts: OfflineCacheOptions): OfflineCache =>
    createOfflineCache(isMobileEnv ? resolveMobileOfflineCacheOptions(opts) : opts);
  const stateStorage: StateStorage | null = (() => {
    if (!liveSync || !win) {
      idbStorage = createIdbStorage({
        instanceId,
        principalHash,
        storeId,
        indexedDB: null,
        signal: ac.signal,
      });
      offlineCache = mkOfflineCache({
        idb: idbStorage,
        client: directAwareClient,
        isOnline: () => !isClientOffline(),
        ...offlineCacheHooks,
      });
      return createWorkbenchIdbStateStorage({
        idb: idbStorage,
        offlineCache,
        storeId,
        getActiveViewId: () => params.peek().view,
        getOfflineHint: (vid) => pageRegistry.peek().byId.get(vid)?.offline,
      });
    }
    try {
      const idbFactory = getIdbFactory(win);
      const cacheStorage = (() => { try { return win.caches ?? null; } catch { return null; } })();
      idbStorage = createIdbStorage({
        instanceId,
        principalHash,
        storeId,
        ...(initialSchemaMeta !== undefined ? { schemaVersion: initialSchemaMeta } : {}),
        indexedDB: idbFactory,
        signal: ac.signal,
        onPurge: handleRemotePurge,
        scheduleIdle: (fn) => { frameQueue.schedule('P2', fn, { signal: ac.signal }); },
        isInputPending: () => {
          try { return Boolean((win as { navigator?: { scheduling?: { isInputPending?: () => boolean } } }).navigator?.scheduling?.isInputPending?.()); } catch { return false; }
        },
      });
      const firstDb = isFirstInstanceDb(safeLocalStorage, instanceId, idbStorage.dbName);
      registerInstanceDb(safeLocalStorage, instanceId, idbStorage.dbName);
      offlineCache = mkOfflineCache({
        idb: idbStorage,
        client: directAwareClient,
        isOnline: () => !isClientOffline(),
        onDurableWrite: requestStoragePersistOnce,
        ...offlineCacheHooks,
      });
      (globalThis as Record<symbol, unknown>)[OFFLINE_CACHE_SYMBOL] = offlineCache;
      const idbStateStorage = createWorkbenchIdbStateStorage({
        idb: idbStorage,
        indexedDB: idbFactory,
        caches: cacheStorage,
        offlineCache,
        localStorage: safeLocalStorage,
        storeId,
        authRequired,
        allowLegacyMigration: !authRequired || firstDb,
        getActiveViewId: () => params.peek().view,
        getOfflineHint: (vid) => pageRegistry.peek().byId.get(vid)?.offline,
        onDurableWrite: requestStoragePersistOnce,
        signal: ac.signal,
      });
      return {
        ...idbStateStorage,
        get degraded(): boolean {
          return Boolean(idbStateStorage.degraded);
        },
        async saveCheckpoint(cp): Promise<void> {
          if (adoptColdSchemaPages && cp.meta.schemaVersion !== knownSchemaVersion) return;
          return idbStateStorage.saveCheckpoint(cp);
        },
        async clearRemoteCache(includeBlobs?: boolean): Promise<void> {
          if (
            adoptColdSchemaPages
            && !includeBlobs
            && !signedOut
            && !ac.signal.aborted
            && offlineCache
          ) {
            adoptColdSchemaPages = false;
            // Clear meta/records/boot_snapshot via syncStoreFence (not idbStorage.clearRemoteCache,
            // which trims unpinned IDB pages) so fresh same-boot snap:* pages survive warm F5.
            await offlineCache
              .syncStoreFence({
                ...(edgeStoreUid ? { storeUid: edgeStoreUid } : {}),
                schemaVersion: knownSchemaVersion,
                pagesAndBlobsOnly: false,
                adoptUnboundPages: true,
              })
              .catch(() => false);
            return;
          }
          adoptColdSchemaPages = false;
          await idbStateStorage.clearRemoteCache(includeBlobs);
          if (
            !signedOut
            && !ac.signal.aborted
            && offlineCache
            && (initialSchemaMeta !== undefined || !includeBlobs)
          ) {
            await offlineCache
              .syncStoreFence({ schemaVersion: knownSchemaVersion, pagesAndBlobsOnly: true })
              .catch(() => false);
          }
          // Re-persist live `ui_constructions` under the updated `knownSchemaVersion` after a
          // `createState` resync (`schema_changed`, or `store_changed` once re-bootstrapped)
          // clears unpinned IDB pages, avoiding a race when `hydrateBootstrap()` settled first.
          if (
            !signedOut
            && !ac.signal.aborted
            && constructHostRef
            && (constructBootstrapHydrated || (!includeBlobs && sseLive))
          ) {
            const snap = constructHostRef.serializeForCache();
            if (snap.length > 0) await persistConstructSnapshot(snap);
          }
        },
      };
    } catch {
      const memIdb = createIdbStorage({ instanceId, principalHash, storeId, indexedDB: null, signal: ac.signal });
      idbStorage = memIdb;
      offlineCache = mkOfflineCache({
        idb: memIdb,
        client,
        isOnline: () => !isClientOffline(),
        ...offlineCacheHooks,
      });
      const base = safeLocalStorage ? createWorkbenchLocalStateStorage(safeLocalStorage) : null;
      return base
        ? {
            ...base,
            degraded: true,
            getBlob: (id) => offlineCache!.getBlob(id),
            saveOutbox: async (entries, saveOpts) => {
              offlineCache!.reconcileOutboxBlobPins(entries, saveOpts);
            },
          }
        : createWorkbenchIdbStateStorage({
            idb: memIdb,
            offlineCache,
            storeId,
            getActiveViewId: () => params.peek().view,
            getOfflineHint: (vid) => pageRegistry.peek().byId.get(vid)?.offline,
          });
    }
  })();
  const activeOfflineCache = offlineCache!;
  checkClientOffline = isClientOffline;
  let legacyBootP: Promise<void> | null = null;
  if (readCache && liveSync) {
    readCache.attachL2(activeOfflineCache, storeId);
    if (initialSchemaMeta !== undefined) {
      readCache.syncFence({ storeId, schemaVersion: initialSchemaMeta });
    }
    if (!isClientOffline()) {
      const initViewRaw = explicitSettingsBoot ? 'settings' : ((initialSearch.get('view') ?? '').trim() || 'chat');
      const initChannel = (initialSearch.get('channel') ?? '').trim() || 'main';
      bootFetchDone.value = false;
      const runLegacyBoot = async (): Promise<void> => {
        if (directStoreReady && (await directStoreReady)) return;
        if (!readCache || ac.signal.aborted || signedOut || forcedOffline || isClientOffline()) return;
        const bootRes = await readCache.fetchBoot({
          storeId,
          view: resolveBootViewName(initViewRaw),
          channel: initChannel,
          signal: ac.signal,
        });
        if (bootRes.ok && sseLive && !readCache.stats(storeId).revConfirmed) {
          await catchupReadCache(storeId);
        }
      };
      legacyBootP = runLegacyBoot().catch(() => undefined).finally(() => {
        legacyBootP = null;
        bootFetchDone.value = true;
      });
    }
  }
  let bootPageWarm: Promise<void> | null = null;
  if (offlineCache && liveSync) {
    const oc = offlineCache;
    const warmTasks: Promise<unknown>[] = [];
    const edgesKey = snapPageKey('edges');
    const l1Hit = oc.peekPage<unknown>(edgesKey);
    if (l1Hit) {
      applyCachedEdgePage(l1Hit);
    } else {
      const initEdgeGen = edgeFetchGen;
      warmTasks.push(oc.getPage<unknown>(edgesKey).then((hit) => {
        if (hit && initEdgeGen === edgeFetchGen) applyCachedEdgePage(hit);
      }).catch(() => undefined));
    }
    // Pre-warm the active channel/thread head page from IDB into the sync L1 mirror
    // in parallel with active-plugin import so frame-0 peekPage hits on warm reload.
    if (!explicitSettingsBoot) {
      const bootChannel = (initialSearch.get('channel') ?? '').trim() || 'main';
      warmTasks.push(oc.getPage<unknown>(feedChannelPageKey(bootChannel, 75)).catch(() => null));
      const bootThread = (initialSearch.get('thread') ?? '').trim();
      if (bootThread) {
        warmTasks.push(oc.getPage<unknown>(feedThreadPageKey(bootThread, 75)).catch(() => null));
      }
    }
    if (warmTasks.length > 0) {
      bootPageWarm = Promise.all(warmTasks).then(() => { bootPageWarm = null; });
    }
  }
  const leaderLock = liveSync && win
    ? createLeaderLock({
        locks: (() => { try { return win.navigator?.locks ?? null; } catch { return null; } })(),
        storage: safeLocalStorage,
      })
    : createLeaderLock({ locks: null, storage: null });

  const passiveTransport = liveSync
    ? null
    : createPassiveSyncTransport(isClientOffline, (fn) => { emitTransportStatus = fn; });
  const syncTransport: SyncTransport = liveSync ? createLiveSyncTransport() : passiveTransport!;
  // Live `StoreTransport` (created inside `createLiveSyncTransport`) multiplexes independent frame
  // subscriptions/reads/commits/probes without mutating the shell's single-consumer `createState`
  // watermark or `sseLive` flag on `unsub`.
  const frameSyncTransport: FrameSyncTransport = storeTransport ?? passiveTransport!;

  const state = createState({
    storeId,
    instanceId,
    principalHash,
    viewId: params.peek().view,
    ...(initialSchemaMeta !== undefined ? { schemaVersion: initialSchemaMeta } : {}),
    transport: syncTransport,
    queue: frameQueue,
    ...(stateStorage ? { storage: stateStorage, checkpointDebounceMs: 1_500 } : {}),
    ...(options.attemptTimeoutMs !== undefined ? { attemptTimeoutMs: options.attemptTimeoutMs } : {}),
    locks: leaderLock,
    channelFactory: liveSync || isNativeHost
      ? (name) => {
          const bc = liveSync && typeof BroadcastChannel === 'function' ? new BroadcastChannel(name) : null;
          let handler: ((ev: { readonly data: unknown }) => void) | null = null;
          dispatchStateTabMsg = (data) => { handler?.({ data }); };
          return {
            get onmessage() { return handler; },
            set onmessage(fn) { handler = fn; if (bc) bc.onmessage = fn ? (ev) => fn({ data: ev.data }) : null; },
            postMessage: (data: unknown) => { bc?.postMessage(data); },
            close: () => { dispatchStateTabMsg = null; bc?.close(); },
          };
        }
      : null,
    onPurge: () => {
      wipeEdgeCache();
      onClearFilters?.(!liveSync || !idbStorage);
      resetKeepAliveDetailsRef?.(false);
      constructHostRef?.reset({ clearDismissed: true });
    },
  });
  // Optimistic local mutations commit synchronously in the P0 lane.
  {
    const rawMutate = state.mutate.bind(state);
    const rawEnqueue = state.enqueue.bind(state);
    const rawEditQueued = state.editQueued.bind(state);
    const rawCancelQueued = state.cancelQueued.bind(state);
    state.mutate = (tx) => runP0(() => rawMutate(tx));
    state.enqueue = (tx) => runP0(() => rawEnqueue(tx));
    state.editQueued = (id, patch) => runP0(() => rawEditQueued(id, patch));
    state.cancelQueued = (id, opts) => runP0(() => rawCancelQueued(id, opts));
  }
  const isStateSyncOffline = (s: { readonly phase: string; readonly authRequired?: boolean }): boolean =>
    s.phase === 'offline' || s.phase === 'reconnecting' || s.authRequired === true;
  const isActionOffline = (): boolean =>
    isClientOffline() || syncPhase.peek() !== 'live' || isStateSyncOffline(state.sync.peek());
  const settingsOffline = computed<boolean>(
    () => syncPhase.value !== 'live' || isStateSyncOffline(state.sync.value),
  );
  const outboxCountSig = computed<number>(() => state.outbox.value.length);
  if (liveSync) {
    persistBootSession();
  }

  const QUOTA_RESUME_STALE_MS = 300_000;
  type QuotaSyncEventKind = 'quota.updated' | 'usage.synced' | 'quota.refresh.started' | 'quota.refresh.failed';
  const storeEventListeners = new Set<(ev: WorkbenchStoreEventDetail) => void>();
  const emitStoreEventDetail = (ev: WorkbenchStoreEventDetail): void => {
    for (const listener of [...storeEventListeners]) {
      try {
        listener(ev);
      } catch {
        // Isolate plugin store event listeners.
      }
    }
  };
  const subscribeStoreEvents = (
    listener: (ev: WorkbenchStoreEventDetail) => void,
    sig?: AbortSignal,
  ): (() => void) => {
    if (sig?.aborted || ac.signal.aborted) return () => {};
    const boundPage = sig && (sig === activeMountSignal || sig !== ac.signal) ? activeMountPageId : null;
    let queued: WorkbenchStoreEventDetail[] = [];
    const flush = (): void => {
      const items = queued;
      queued = [];
      if (!items.length || ac.signal.aborted || sig?.aborted) return;
      for (const ev of items) {
        try { listener(ev); } catch { /* isolate plugin store event listeners */ }
      }
    };
    const wrapped = (ev: WorkbenchStoreEventDetail): void => {
      if (boundPage && viewLifecycle.isWarmFrozen(boundPage)) {
        if (queued.length >= MAX_BUFFERED_VIEW_OPS) queued.shift();
        queued.push(ev);
        viewLifecycle.markDirty(boundPage);
        return;
      }
      listener(ev);
    };
    if (boundPage) {
      bufferedDeltaFlushers.set(flush, { pageOf: () => boundPage, clear: () => { queued = []; } });
    }
    storeEventListeners.add(wrapped);
    const remove = (): void => {
      queued = [];
      bufferedDeltaFlushers.delete(flush);
      storeEventListeners.delete(wrapped);
      sig?.removeEventListener('abort', remove);
      ac.signal.removeEventListener('abort', remove);
    };
    sig?.addEventListener('abort', remove, { once: true });
    ac.signal.addEventListener('abort', remove, { once: true });
    return remove;
  };
  const quotaTableInflight = new Map<string, Promise<TransportReadResult | undefined>>();
  const quotaTableTrailing = new Map<string, Promise<TransportReadResult | undefined>>();

  function quotaTableSpec(table: string): TableQuerySpec {
    return table === 'quota_snapshots' || table === 'usage_events'
      ? { kind: 'table', table, orderBy: [{ col: 'ts_ms', dir: 'desc' }], limit: 2000 }
      : { kind: 'table', table };
  }

  function fetchQuotaTableFresh(table: string): Promise<TransportReadResult | undefined> {
    if (!storeTransport || ac.signal.aborted) return Promise.resolve(undefined);
    const start = (): Promise<TransportReadResult | undefined> => {
      if (!storeTransport || ac.signal.aborted) return Promise.resolve(undefined);
      const p = storeTransport
        .read('default', quotaTableSpec(table), ac.signal)
        .catch(() => undefined)
        .finally(() => {
          if (quotaTableInflight.get(table) === p) quotaTableInflight.delete(table);
        });
      quotaTableInflight.set(table, p);
      return p;
    };
    const cur = quotaTableInflight.get(table);
    if (!cur) return start();
    let nxt = quotaTableTrailing.get(table);
    if (!nxt) {
      nxt = cur.then(() => {
        quotaTableTrailing.delete(table);
        return start();
      });
      quotaTableTrailing.set(table, nxt);
    }
    return nxt;
  }

  async function refreshQuotaTables(tables: readonly string[]): Promise<void> {
    if (!storeTransport || ac.signal.aborted) return;
    const targets = tables.filter((t) => QUOTA_TABLE_SET.has(t) && queriedQuotaTables.has(t));
    if (targets.length === 0) return;
    const results = await Promise.all(targets.map((t) => fetchQuotaTableFresh(t)));
    if (ac.signal.aborted || !emitQuotaTableOps) return;
    const ops: SyncDeltaOp[] = [];
    const stagedDigests: Array<[string, Map<string | number, string>]> = [];
    for (let i = 0; i < targets.length; i += 1) {
      const table = targets[i]!;
      const res = results[i];
      if (!res || res.kind !== 'table') continue;
      const prev = quotaRowDigests.get(table) ?? new Map<string | number, string>();
      const next = new Map<string | number, string>();
      for (const item of res.items) {
        const row = item as TableRowRecord;
        const digest = JSON.stringify(row.fields);
        next.set(row.pk, digest);
        if (prev.get(row.pk) !== digest) {
          // Pair delete+put in the same atomic delta batch so unfiltered table queries
          // (whose `watched` column set is empty) re-publish updated row fields without flash.
          if (prev.has(row.pk)) ops.push({ kind: 'table_delete', table, pk: row.pk });
          ops.push({ kind: 'table_put', row });
        }
      }
      for (const pk of prev.keys()) {
        if (!next.has(pk)) {
          ops.push({ kind: 'table_delete', table, pk });
        }
      }
      stagedDigests.push([table, next]);
    }
    if (ops.length > 0 && !emitQuotaTableOps(ops)) return;
    for (const [table, next] of stagedDigests) {
      quotaRowDigests.set(table, next);
    }
  }

  // Quota & usage tables stay live via the shared `/api/events` SSE stream (`table.*`, `quota.updated`,
  // `usage.synced`, `usage.recorded`) — never via a steady-state `setInterval` poll. Revalidate
  // only when resuming a foreground tab after a long background suspension.
  if (liveSync && !ac.signal.aborted) {
    let lastResumePollMs = Date.now();
    doc.addEventListener(
      'visibilitychange',
      () => {
        if (doc.visibilityState === 'visible') {
          void hotReload.checkVersionOnResume();
          triggerStylesheetRecovery(true);
          drainSwStagedDeltaRef?.();
          if (
            !ac.signal.aborted &&
            syncPhase.peek() === 'live' &&
            state.sync.peek().phase === 'live' &&
            Date.now() - lastResumePollMs >= QUOTA_RESUME_STALE_MS
          ) {
            lastResumePollMs = Date.now();
            void refreshQuotaTables(QUOTA_SYNC_TABLES);
            quotaVersion.value = quotaVersion.peek() + 1;
          }
        }
      },
      { signal: ac.signal },
    );
  }

  function handleQuotaSyncEvent(kind: QuotaSyncEventKind, seq: number, payload?: JsonObject): void {
    let syncRead: Promise<void> | undefined;
    if (kind === 'quota.updated') {
      syncRead = refreshQuotaTables(QUOTA_SYNC_TABLES);
      quotaVersion.value = quotaVersion.peek() + 1;
      catalogVersion.value = catalogVersion.peek() + 1;
    } else if (kind === 'usage.synced') {
      void refreshQuotaTables(USAGE_SYNC_TABLES);
      quotaVersion.value = quotaVersion.peek() + 1;
    }
    emitStoreEventDetail({
      kind,
      seq,
      ...(payload ? { payload } : {}),
      ...(syncRead ? { syncRead } : {}),
    });
  }

  const refreshTables = async (tables: readonly string[]): Promise<void> => {
    await refreshQuotaTables(tables);
    if (!liveSync) emitTransportResync?.();
  };

  let keyEngineRef: KeyEngine | null = null;
  const dispatcher = createDispatcher({
    confirmSeal,
    evaluateWhen: (expr, target) => (keyEngineRef ? keyEngineRef.evaluateWhen(expr, target) : true),
    isOffline: isActionOffline,
  });
  {
    const rawDispatch = dispatcher.dispatch.bind(dispatcher);
    dispatcher.dispatch = (cmd, args, ctx) => runP0(() => rawDispatch(cmd, args, ctx));
  }
  const drivables = createDrivableRegistry(dispatcher);
  const webmcp = createWebMcpRegistry({
    dispatcher,
    drivables,
    document: doc,
    ...(storeTransport ? { getTabId: () => storeTransport!.tabId } : {}),
    getView: () => params.peek().view,
    getSync: () => {
      const s = state.sync.peek();
      return {
        storeId: s.storeId,
        phase: s.phase,
        lastSeq: s.lastSeq,
        pendingCount: s.pendingCount,
        conflictCount: s.conflictCount,
        unknownCount: s.unknownCount,
      };
    },
    evaluateWhen: (expr, target) => (keyEngineRef ? keyEngineRef.evaluateWhen(expr, target) : true),
  });

  const platform: KeyPlatform = options.platform ?? detectPlatform();
  const findScDecl = (id: string): WorkbenchPluginShortcutDecl | undefined =>
    pluginShortcuts.peek().find((d) => d.command === id);
  const keyEngine = createKeyEngine({
    preset: 'minimal',
    platform,
    singleKeyPrefixesEnabled: false,
    target: doc,
    signal: ac.signal,
    getDoor: (id, t) => dispatcher.getDoor(id, t) ?? findScDecl(id)?.door,
    getCommandTitle: (id, t?: Element | null) => dispatcher.resolveCommand(id, t)?.spec.title ?? findScDecl(id)?.title,
    onDispatch: (req) => {
      let command = req.command;
      let args: Readonly<Record<string, unknown>> = req.args ?? {};
      const dOpts = {
        source: 'keyboard' as const,
        target: req.target,
        ...(req.paneId ? { paneId: req.paneId } : {}),
        ...(req.coalesceKey ? { coalesceKey: req.coalesceKey } : {}),
        ...(req.coalesceWindowMs !== undefined ? { coalesceWindowMs: req.coalesceWindowMs } : {}),
      };
      if (!dispatcher.resolveCommand(command, req.target)) {
        if (Object.hasOwn(LEGACY_SHORTCUT_CMD_MAP, command)) {
          command = LEGACY_SHORTCUT_CMD_MAP[command]!;
        } else if (command === 'focus.primary_input') {
          command = OMNI_FOCUS_CMD;
        } else if (command === 'theme.cycle_scheme') {
          command = 'workbench.theme.set';
          args = {};
        } else if (command.startsWith('workbench.') && dispatcher.resolveCommand(command.slice(10), req.target)) {
          command = command.slice(10);
        } else {
          const decl = findScDecl(command);
          if (decl && decl.firstParty !== false && decl.plugin !== 'workbench' && ensurePluginLoadedRef) {
            void ensurePluginLoadedRef(decl.plugin).then(() => {
              if (!ac.signal.aborted && dispatcher.resolveCommand(command, req.target)) {
                void dispatcher.dispatch(command, args, dOpts);
              }
            });
            return;
          }
        }
      }
      void dispatcher.dispatch(command, args, dOpts);
    },
  });
  keyEngineRef = keyEngine;
  keyEngine.setContext('view.id', params.peek().view);

  const filterInstanceId =
    client.instanceId
    || metaInstanceId
    || resolveUiAssetBase(doc, client.baseUrl)
    || 'default';
  const viewFilters = createWorkbenchViewFilterStore({
    state,
    instanceId: filterInstanceId,
    getPrincipal: () => viewerUserName.peek(),
    getPages: () => pageRegistry.peek(),
    getDefaultView: () => configuredDefaultView.peek(),
    getAllowUnownedView: getHeadlessAdoptedView,
    getComposerTarget: findComposerOrThreadPage,
  });
  viewFilters.resolveInitial(params.peek(), initialSearch);

  const paramsToJsonObject = (p: WorkbenchParams, widgetKind?: string): JsonObject =>
    viewFilters.projectWidgetParams(p, widgetKind, viewerUserName.peek());

  const activeWidgetHandles = new Map<string, MountedWidget>();
  const activeFrameHandles = new Map<string, { readonly pageId: string; readonly frame: ImpFrame }>();
  let captureClosingDetailScrollRef: ((next: WorkbenchParams) => void) | null = null;
  const syncMountedWidgetParams = (p: WorkbenchParams): void => {
    captureClosingDetailScrollRef?.(p);
    const viewer = viewerUserName.peek();
    const reg = pageRegistry.peek();
    const active: MountedWidget[] = [];
    const send = (mw: MountedWidget): void => {
      try {
        mw.setParams(viewFilters.projectWidgetParams(p, mw.kind, viewer));
      } catch (err) {
        pushError(`widget ${mw.kind} params: ${errStr(err)}`);
      }
    };
    // Deliver inactive widgets first inside one batch so the active view wins any shared route bus.
    // Already warm-frozen views skip unrelated sibling navigations and receive fresh params on resume.
    batch(() => {
      for (const mw of activeWidgetHandles.values()) {
        const ownerPage = paneToPage.get(mw.paneId) ?? reg.byWidgetKind.get(mw.kind)?.id;
        if (ownerPage === p.view) {
          dirtyParamPanes.delete(mw.paneId);
          active.push(mw);
        } else if (ownerPage && viewLifecycle.isWarmFrozen(ownerPage)) {
          dirtyParamPanes.add(mw.paneId);
        } else {
          send(mw);
        }
      }
      for (const mw of active) send(mw);
    });
    for (const fh of activeFrameHandles.values()) {
      if (fh.pageId !== p.view) continue;
      try {
        fh.frame.sendParams(viewFilters.projectWidgetParams(p, undefined, viewer));
      } catch {
        // Ignore disconnected frame param sends.
      }
    }
  };

  const normalizeSpaceList = (raw: readonly SpaceInfo[]): readonly SpaceInfo[] => {
    const out: SpaceInfo[] = [], seen = new Set<string>();
    let hasPrimary = false;
    for (const s of raw) {
      const id = normalizeSpaceId(s.id);
      if (!id || seen.has(id)) continue;
      seen.add(id);
      const isPrimary = !!(s.isPrimary || id === PRIMARY_SPACE_ID);
      if (isPrimary) hasPrimary = true;
      out.push(fr({
        ...s,
        id,
        isPrimary,
        isShared: !isPrimary && !!s.isShared,
        displayName: isPrimary ? 'Personal' : (s.displayName.trim() || id),
        waitingForMe: Math.max(0, s.waitingForMe || 0),
        openApprovals: Math.max(0, s.openApprovals || 0),
      }));
    }
    if (!hasPrimary) {
      out.unshift(fr({
        id: PRIMARY_SPACE_ID,
        displayName: 'Personal',
        isShared: false,
        isPrimary: true,
        health: 'live',
        waitingForMe: 0,
        openApprovals: 0,
      }));
    }
    return fr(out);
  };
  const normalizeLinkedWorkbenches = (raw: unknown): readonly LinkedWorkbenchInfo[] => {
    if (!Array.isArray(raw)) return fr([]);
    const out: LinkedWorkbenchInfo[] = [], seen = new Set<string>();
    for (let i = 0; i < raw.length; i++) {
      const item = raw[i];
      if (!isRecord(item)) continue;
      const url = sanitizeLinkedWorkbenchUrl(item['url']);
      if (!url) continue;
      const id = normalizeSpaceId(item['id']) || `link-${i + 1}`;
      if (seen.has(id)) continue;
      seen.add(id);
      const label = trimStr(item['label']) || new URL(url).host;
      const uc = item['unreadCount'];
      out.push(fr({ id, label, url, ...(typeof uc === 'number' && Number.isFinite(uc) && uc > 0 ? { unreadCount: Math.trunc(uc) } : {}) }));
    }
    return fr(out);
  };
  const spacesSignal = signal<readonly SpaceInfo[]>(normalizeSpaceList(options.initialSpaces ?? []));
  const linkedWorkbenchesSignal = signal<readonly LinkedWorkbenchInfo[]>(normalizeLinkedWorkbenches(options.initialLinkedWorkbenches ?? []));
  const activeSpaceId = computed<string>(() => {
    if (!shouldShowSpaceFilter(spacesSignal.value, linkedWorkbenchesSignal.value)) return '';
    const sid = normalizeSpaceId(params.value['store']);
    if (!sid) return '';
    return spacesSignal.value.some((s) => s.id === sid) ? sid : '';
  });
  const spaceCaches = new Map<string, [OfflineCache, IdbStorage]>();
  const getSpaceCache = (spaceId = PRIMARY_SPACE_ID): OfflineCache | null => {
    const sid = normalizeSpaceId(spaceId) || PRIMARY_SPACE_ID;
    if (sid === storeId || sid === PRIMARY_SPACE_ID) return offlineCache;
    let sc = spaceCaches.get(sid);
    if (!sc) {
      const idb = createIdbStorage({
        instanceId,
        principalHash,
        storeId: sid,
        indexedDB: liveSync && win ? getIdbFactory(win) : null,
        signal: ac.signal,
      });
      const cache = mkOfflineCache({
        idb,
        client: directAwareClient,
        isOnline: () => !isClientOffline(),
      });
      spaceCaches.set(sid, sc = [cache, idb]);
      ac.signal.addEventListener('abort', () => { cache.dispose(); }, { once: true });
    }
    return sc[0];
  };
  const isRevoked = (list: readonly SpaceInfo[], sid: string): boolean =>
    list.some((s) => s.id === sid && s.health === 'revoked');
  const purgeRevokedSpace = (sid: string): void => {
    if (!isValidSpaceId(sid) || sid === PRIMARY_SPACE_ID) return;
    const sc = spaceCaches.get(sid);
    if (sc) {
      void sc[0].clearRemoteCache({ includePinnedPages: true, includeBlobs: true }).catch(() => undefined);
      void sc[1].saveLocal(SW_STAGED_DELTA_KEY, undefined).catch(() => undefined);
    } else if (sid !== storeId && liveSync && win && principalHash) {
      try { getIdbFactory(win)?.deleteDatabase(formatIdbName(principalHash, sid, instanceId)); } catch {}
    }
    readCache?.clearStore(sid);
    syncEng?.purge(sid);
    if (stagedDelta.peek()?.storeId.toLowerCase() === sid) clearStagedDelta(true);
    if (pushCtrl) void pushCtrl.purgeSpace(sid).catch(() => undefined);
    else if (isNativeHost) void platformAdapter.background.clearStagedDeltas(sid).catch(() => undefined);
    else if (swHandle?.supported) void ensurePushController().then((c) => c.purgeSpace(sid)).catch(() => undefined);
  };
  const setSpaces = (next: readonly SpaceInfo[]): void => {
    const prev = spacesSignal.peek(), list = normalizeSpaceList(next);
    spacesSignal.value = list;
    for (const s of list) if (s.health === 'revoked' && !isRevoked(prev, s.id)) purgeRevokedSpace(s.id);
  };
  const setSpaceHealth = (spaceId: string, health: SpaceHealthState, error?: string): void => {
    const sid = normalizeSpaceId(spaceId) || PRIMARY_SPACE_ID;
    spacesSignal.value = fr(spacesSignal.peek().map((s) =>
      s.id !== sid ? s : fr({ ...s, health, ...(error !== undefined ? { error } : {}) }),
    ));
    if (health === 'revoked') purgeRevokedSpace(sid);
  };
  const openLinkedWorkbench = (link: LinkedWorkbenchInfo): void => {
    const safeUrl = sanitizeLinkedWorkbenchUrl(link.url);
    if (!safeUrl || !win?.open) return;
    win.open(safeUrl, '_blank', 'noopener,noreferrer');
  };

  const serializeCurrentParams = (base: URLSearchParams, next: WorkbenchParams): URLSearchParams => {
    const clean = shouldShowSpaceFilter(spacesSignal.peek(), linkedWorkbenchesSignal.peek()) || !next['store']
      ? next
      : Object.freeze({ ...next, store: '' } as WorkbenchParams);
    return serializeWorkbenchParams(base, clean, pageRegistry.peek(), configuredDefaultView.peek());
  };

  const sameParams = sameWorkbenchParams;

  const applySilentParams = (next: WorkbenchParams): void => {
    const prev = params.peek();
    if (ac.signal.aborted || sameParams(prev, next)) return;
    if (next.view !== prev.view) lastActiveParamsByPage.set(prev.view, prev);
    runP0(() => batch(() => {
      params.value = next;
      keyEngine.setContext('view.id', next.view);
      urlDriver.write(serializeCurrentParams(urlDriver.read(), next), 'replace');
      syncMountedWidgetParams(next);
    }));
  };

  const layoutOpts = { state, instanceId, principalHash, storeId, bootStorage: liveSync ? safeLocalStorage : null };
  const actionLayouts = createWorkbenchActionLayoutStore(layoutOpts);
  const navLayouts = createWorkbenchNavLayoutStore(layoutOpts);
  const navPending = signal<readonly WorkbenchPageDescriptor[]>([]);
  const navPages = computed<readonly WorkbenchPageDescriptor[]>(() => {
    const base = enabledPages.value, pend = navPending.value;
    return pend.length ? [...base, ...pend.filter((p) => !base.some((b) => b.id === p.id))] : base;
  });
  const setNavLayout = (next: WorkbenchNavLayout | null): boolean => runP0(() => navLayouts.set(next));
  const resolvedNav = computed(() => resolveWorkbenchNav(navPages.value, navLayouts.layout.value));
  const navPinnedIds = computed<readonly string[]>(() => Object.freeze(resolvedNav.value.pinned.map((p) => p.id)));
  const navUnpinnedIds = computed<readonly string[]>(() => Object.freeze(resolvedNav.value.unpinned.map((p) => p.id)));
  const navCustomized = computed<boolean>(() => resolvedNav.value.customized);
  const navCanUnpin = computed<boolean>(() => resolvedNav.value.canUnpin);
  const navToasts = createWorkingToasts(doc, ac.signal);
  const navPinHandlers = new Map<string, Set<WorkbenchNavPinHandler>>();
  const navPinFlights = new Map<string, AbortController>();
  const navPinSeq = new Map<string, number>();
  const navRemoving = new Set<string>();
  let navScopeEpoch = 0;
  const abortNavPinFlights = (): void => {
    navScopeEpoch += 1;
    pushNav(null);
    for (const fl of navPinFlights.values()) fl.abort();
    navPinFlights.clear();
    navRemoving.clear();
    if (navPending.peek().length) runP0(() => { navPending.value = []; });
  };
  const railPrefs = createWorkbenchRailPrefStore(layoutOpts);
  const pushNav = (m: UserNavRailSyncMsg | null): void => {
    if (!liveSync || !directStoreReady) return;
    const ep = navScopeEpoch;
    void directStoreReady.then((b) => b && loadDirectStoreModule().then((d) =>
      (!m || (!ac.signal.aborted && !signedOut && ep === navScopeEpoch))
        ? d.syncShellNavRail(rawClient, b, ac.signal, isClientOffline, safeLocalStorage, navLayouts, railPrefs, settingsFullSnapshot, cacheSettingsSnapshot, runP0, state.ready, m)
        : undefined,
    )).catch(() => {});
  };
  let clearDraftsMemoryRef: (() => void) | null = null;
  const clearNavLayouts = (persist: boolean, all = false, clearToasts = true): void => {
    const o = { persist };
    if (all) { viewFilters.clearAll(o); railPrefs.clear(o); }
    actionLayouts.clear(o);
    abortNavPinFlights();
    if (clearToasts) navToasts.clear();
    navLayouts.clear(o);
  };
  const clearPersistedAndActiveFilters = (persist = true): void => {
    clearBadgeCache();
    clearDraftsMemoryRef?.();
    clearNavLayouts(persist, true);
    resetAttachmentRecentsRef?.();
    resetKeepAliveDetailsRef?.(false);
    applySilentParams(stripWorkbenchViewFilters(params.peek(), pageRegistry.peek()));
  };
  onClearFilters = clearPersistedAndActiveFilters;
  let lastBoundStoreUid = '';
  onStoreUidEvent = (uid, forceClear) => {
    if (ac.signal.aborted) return;
    const cleanUid = uid.trim();
    const uidRotated = Boolean(cleanUid && lastBoundStoreUid && cleanUid !== lastBoundStoreUid);
    if (cleanUid) lastBoundStoreUid = cleanUid;
    if (cleanUid && stagedDelta.peek()?.storeUid && stagedDelta.peek()!.storeUid !== cleanUid) {
      clearStagedDelta(true);
    }
    let next: WorkbenchParams | null = null;
    if (forceClear) {
      next = viewFilters.clearScope(params.peek());
      if (cleanUid) viewFilters.bindStoreUid(cleanUid, next ?? params.peek());
    } else if (cleanUid) {
      next = viewFilters.bindStoreUid(cleanUid, params.peek());
    }
    const syncUid = (): void => {
      if (cleanUid) void offlineCache?.syncStoreFence({ storeUid: cleanUid, pagesAndBlobsOnly: true }).catch(() => false);
    };
    if (forceClear || uidRotated) {
      clearNavLayouts(true);
      cancelNavIntentPrefetch?.();
      resetPrefetchHints();
      prefetch.setAuthState('unverified');
      if (!signedOut && !edgeAuthPaused && state.sync.peek().authRequired !== true && (!authRequired || sseLive)) {
        prefetch.setAuthState('authenticated');
      }
      resetAttachmentRecentsRef?.();
      recentIdlePrefetched = false;
      if (cleanUid && uidRotated) {
        readCache?.syncFence({ storeId, storeUid: cleanUid });
      } else {
        readCache?.clearStore(storeId);
        void offlineCache?.clearRemoteCache({ includeBlobs: true }).catch(() => undefined);
      }
      syncUid();
      syncEng?.purge();
      resetKeepAliveDetailsRef?.(true);
    } else syncUid();
    if (next) applySilentParams(next);
  };
  onCrossTabPurge((target) => {
    if (ac.signal.aborted) return;
    const matches = target === null
      || (idbStorage !== null && target === idbStorage.dbName)
      || (typeof target === 'object' && target.instanceId === instanceId);
    if (matches) {
      wipeEdgeCache();
      clearPersistedAndActiveFilters(!idbStorage);
    }
  }, ac.signal);
  win?.addEventListener('storage', (ev: StorageEvent) => {
    if (ev.key === null || (!idbStorage && ev.key === WORKBENCH_LOCAL_STORAGE_KEY && ev.newValue === null)) {
      clearNavLayouts(false, true, false);
    } else if (ev.key === actionLayouts.hintKey && ev.newValue === null) {
      actionLayouts.clear({ persist: false });
    } else if (ev.key === navLayouts.hintKey) {
      navLayouts.applyExternalHint(ev.newValue);
    }
  }, { signal: ac.signal });
  void state.ready.then(() => {
    if (ac.signal.aborted) return;
    railPrefs.hydrate();
    actionLayouts.hydrate();
    navLayouts.hydrate();
    const restored = viewFilters.hydrate(params.peek());
    if (restored) applySilentParams(restored);
  });

  interface PageDomEntry {
    readonly key: string;
    readonly page: WorkbenchPageDescriptor;
    readonly container: ImpPane | ImpSplit;
    readonly primaryPane: ImpPane;
    readonly primarySlot: HTMLDivElement;
    readonly detailPane: ImpPane | null;
    readonly detailSlot: HTMLDivElement | null;
    readonly abort: AbortController;
    lastActive: boolean;
    lastTier: 'stack' | 'drawer' | 'split' | '';
    lastFeedHidden: boolean;
    lastDetailHidden: boolean;
    lastDesktopSplit: boolean;
    lastSwapped: boolean;
    lastOpenSplitWidth: number;
    lastVisibleFeedKey: string | null;
    lastHiddenFeedKey: string | null;
    savedPrimaryScrollTop: number | null;
    savedDetailScrollTop: number | null;
    savedDetailValue: string;
    detailScrollCaptured: boolean;
  }
  const pageDom = new Map<string, PageDomEntry>();
  let headlessDom: {
    readonly split: ImpSplit;
    readonly primaryPane: ImpPane;
    readonly primarySlot: HTMLDivElement;
    readonly detailPane: ImpPane;
    readonly detailSlot: HTMLDivElement;
  } | null = null;

  const getActiveHostPane = (p: WorkbenchParams): HTMLElement | null => {
    if (p.view === SETTINGS_PAGE_ID) {
      const hs = headlessStage.peek();
      if (hs && headlessDom && !headlessDom.split.hidden) {
        return (p['thread'] ?? '') ? headlessDom.detailPane : headlessDom.primaryPane;
      }
      return root.querySelector<HTMLElement>(`#${SETTINGS_PAGE_ID}`);
    }
    const entry = pageDom.get(p.view);
    if (entry) {
      if (entry.detailPane && isSplitDetailOpen(entry.page, p)) return entry.detailPane;
      return entry.primaryPane;
    }
    const hs = headlessStage.peek();
    if (hs && headlessDom && p.view === hs.adoptedView) {
      return (p['thread'] ?? '') ? headlessDom.detailPane : headlessDom.primaryPane;
    }
    return null;
  };

  const findPaneScrollElement = (host: HTMLElement | null): HTMLElement | null => {
    if (!host) return null;
    if (host.id === SETTINGS_PAGE_ID) {
      return host.querySelector<HTMLElement>('.imp-wb-settings');
    }
    const scrollEl = host.querySelector<HTMLElement>(
      '[data-part="scroll"]:not([hidden]), imp-virtual-list:not([hidden]), imp-scroll:not([hidden])',
    );
    if (scrollEl) return scrollEl;
    const slotChild = host.querySelector<HTMLElement>('.imp-wb-slot > *:not([hidden])');
    if (slotChild && slotChild.scrollHeight > slotChild.clientHeight) return slotChild;
    const dockedDrawer = slotChild?.querySelector<HTMLElement>('imp-drawer[pin="docked"]:not([hidden])');
    if (dockedDrawer && dockedDrawer.scrollHeight > dockedDrawer.clientHeight) return dockedDrawer;
    return slotChild;
  };

  const setDataFlag = (el: HTMLElement, key: string, val: string): void => {
    if (el.dataset[key] !== val) el.dataset[key] = val;
  };

  const setPaneInactive = (el: HTMLElement, inactive: boolean): void => {
    if (el.inert !== inactive) el.inert = inactive;
    if (inactive) {
      if (el.dataset['paneInactive'] !== 'true') el.dataset['paneInactive'] = 'true';
    } else if (el.dataset['paneInactive'] !== undefined) {
      delete el.dataset['paneInactive'];
    }
  };

  captureClosingDetailScrollRef = (next: WorkbenchParams): void => {
    const hooks = pageHooks.peek();
    for (const entry of pageDom.values()) {
      if (entry.lastDetailHidden || entry.detailScrollCaptured || !entry.detailPane) continue;
      if (next.view === entry.page.id && isSplitDetailOpen(entry.page, next, hooks)) continue;
      const dsc = findPaneScrollElement(entry.detailPane);
      if (dsc && dsc.clientHeight > 0) {
        entry.savedDetailScrollTop = dsc.scrollTop;
        entry.detailScrollCaptured = true;
      }
    }
  };

  const findViewScrollContainer = (p: WorkbenchParams): HTMLElement | null =>
    findPaneScrollElement(getActiveHostPane(p));

  const findViewFeed = (p: WorkbenchParams): FeedScrollHost | null => {
    const host = getActiveHostPane(p);
    return host?.querySelector<FeedScrollHost>('imp-feed') ?? null;
  };

  const captureNavEntry = (p: WorkbenchParams): NavStackEntry => {
    const ae = doc.activeElement;
    const focusEl = ae instanceof HTMLElement && ae !== doc.body ? ae : null;
    const feed = findViewFeed(p);
    if (feed && typeof feed.saveScroll === 'function') {
      return Object.freeze({ params: p, scrollTop: null, feedState: feed.saveScroll(), focusEl });
    }
    const sc = findViewScrollContainer(p);
    const scrollTop = sc && sc.clientHeight > 0 ? sc.scrollTop : null;
    return Object.freeze({ params: p, scrollTop, feedState: null, focusEl });
  };

  const pageFeedStreamKey = (pg: WorkbenchPageDescriptor, p: WorkbenchParams): string => {
    const parts: string[] = [pg.scopeParam ? (p[pg.scopeParam] ?? '') : ''];
    for (const fk of pg.filterParams) {
      parts.push(p.view === pg.id ? (p[fk] ?? '') : '');
    }
    return parts.join('\0');
  };

  const samePageNonDetailParams = (pg: WorkbenchPageDescriptor, a: WorkbenchParams, b: WorkbenchParams): boolean => {
    if (a.view !== pg.id || b.view !== pg.id) return false;
    const filters = new Set(pg.filterParams);
    const unwinds = new Set(pg.unwindParams);
    for (const key of pg.params) {
      if (key === pg.detailParam || (unwinds.has(key) && !filters.has(key))) continue;
      if ((a[key] ?? '') !== (b[key] ?? '')) return false;
    }
    return true;
  };

  const restoreViewScroll = (p: WorkbenchParams, entry: NavStackEntry, from: WorkbenchParams): void => {
    const domEntry = pageDom.get(p.view);
    const pg = domEntry?.page;
    const feed = findViewFeed(p);
    if (domEntry && pg && feed && typeof feed.restoreScroll === 'function') {
      const detailKey = pg.detailParam ?? '';
      const pDetail = detailKey ? (p[detailKey] ?? '') : '';
      const fromDetail = detailKey ? (from[detailKey] ?? '') : '';
      const stackBelow = pg.split?.stackBelowPx ?? MOBILE_BREAKPOINT_PX;
      const feedStayedVisible =
        !pDetail && from.view === pg.id && !(fromDetail && viewportWidth.peek() < stackBelow);
      const pKey = pageFeedStreamKey(pg, p);
      const sameStream = pDetail
        ? (from.view !== pg.id && fromDetail === pDetail)
        : (pageFeedStreamKey(pg, from) === pKey && (feedStayedVisible || domEntry.lastHiddenFeedKey === pKey));
      if (sameStream) return;
      const st = entry.feedState;
      if (!st || (pDetail && st.pinned)) return;
      const applyFeed = (): boolean => {
        if (!sameParams(params.peek(), p)) return true;
        const curFeed = findViewFeed(p);
        return Boolean(curFeed?.restoreScroll?.(st));
      };
      queueMicrotask(() => {
        if (!applyFeed() && win && typeof win.requestAnimationFrame === 'function') {
          win.requestAnimationFrame(() => { applyFeed(); });
        }
      });
      return;
    }
    if (
      pg?.layout === 'split'
      && p.view === pg.id && from.view === pg.id
      && !isSplitDetailOpen(pg, p) && !hasDetailRoute(p)
      && isSplitDetailOpen(pg, from)
      && viewportWidth.peek() >= (pg.split?.stackBelowPx ?? MOBILE_BREAKPOINT_PX)
      && samePageNonDetailParams(pg, p, from)
    ) {
      return;
    }
    const scrollTop = entry.scrollTop;
    if (scrollTop === null) return;
    const apply = (): void => {
      if (!sameParams(params.peek(), p)) return;
      const sc = findViewScrollContainer(p);
      if (sc && sc.clientHeight > 0 && sc.scrollTop !== scrollTop) {
        sc.scrollTop = scrollTop;
      }
    };
    queueMicrotask(apply);
    if (win && typeof win.requestAnimationFrame === 'function') {
      win.requestAnimationFrame(apply);
    }
  };

  const isComposerFocus = (el: Element | null): el is HTMLElement =>
    el instanceof HTMLElement && (isEditableElement(el) || Boolean(el.closest('imp-omnibox, imp-composer')));

  const blurMobileComposer = (): void => {
    const box = omniboxRef?.element;
    box?.closeModal();
    const ae = doc.activeElement;
    if (ae instanceof HTMLElement && (box?.contains(ae) || ae.closest('imp-omnibox, imp-composer'))) {
      ae.blur();
    }
  };

  const isHeadlessViewActive = (viewId: string): boolean => {
    const hs = headlessStage.peek();
    if (!hs || !headlessStageEligible()) return false;
    return hs.adoptedView !== undefined
      ? viewId === hs.adoptedView
      : !hadExplicitView && viewId === SETTINGS_PAGE_ID;
  };

  const dismissMobileComposerOnPageNav = (
    prev: WorkbenchParams,
    next: WorkbenchParams,
    detailParam?: string,
  ): void => {
    if (!shouldSuppressAutoFocus(win)) return;
    if (shouldDismissMobileComposerOnNav({
      prev,
      next,
      page: pageRegistry.peek().byId.get(next.view),
      headlessActive: isHeadlessViewActive(next.view) || isHeadlessViewActive(prev.view),
      composer: activeComposer.peek(),
      ...(detailParam ? { detailParam } : {}),
    })) {
      blurMobileComposer();
    }
  };

  const restoreNavFocus = (
    target: HTMLElement | null,
    expected: WorkbenchParams,
    beforeFocus: Element | null,
  ): boolean => {
    if (!target || !target.isConnected) return false;
    if (shouldSuppressAutoFocus(win) && isComposerFocus(target)) return false;
    queueMicrotask(() => {
      if (ac.signal.aborted || !sameParams(params.peek(), expected)) return;
      if (!target.isConnected || isElementInert(target) || !isElementVisible(target)) return;
      if (shouldSuppressAutoFocus(win) && isComposerFocus(target)) return;
      const ae = doc.activeElement;
      if (!ae || ae === doc.body || ae === beforeFocus || !isElementVisible(ae)) {
        target.focus({ preventScroll: true });
      }
    });
    return true;
  };

  const restoreDetailOrigin = (
    originKey: string,
    expected: WorkbenchParams,
    beforeFocus: Element | null,
  ): boolean => {
    const origin = detailOriginButtons.get(originKey) ?? null;
    detailOriginButtons.delete(originKey);
    return restoreNavFocus(origin, expected, beforeFocus);
  };

  const maybeAdoptHeadlessView = (patch: Partial<WorkbenchParams>, resetDetail?: boolean): void => {
    if (resetDetail || !headlessStageEligible()) return;
    const hs = headlessStage.peek();
    if (!hs || hs.adoptedView) return;
    const raw = typeof patch.view === 'string' ? patch.view.trim().toLowerCase() : '';
    if (!raw || !isValidPageId(raw)) return;
    const reg = pageRegistry.peek();
    if (reg.byId.has(raw) || reg.aliasById.has(raw)) return;
    headlessStage.value = Object.freeze({ ...hs, adoptedView: raw });
  };

  const didDraftContextChange = (prev: WorkbenchParams, next: WorkbenchParams): boolean => {
    if (next.view !== prev.view) return true;
    const pg = pageRegistry.peek().byId.get(next.view);
    const scopeKey = pg?.scopeParam ?? 'channel';
    const detailKey = getActiveDetailParam(next) || getActiveDetailParam(prev) || 'thread';
    const compDetailKey = findComposerOrThreadPage()?.detailParam;
    return (
      (next[detailKey] ?? '') !== (prev[detailKey] ?? '')
      || (next[scopeKey] ?? '') !== (prev[scopeKey] ?? '')
      || Boolean(compDetailKey && (next[compDetailKey] ?? '') !== (prev[compDetailKey] ?? ''))
    );
  };

  const applyParamsTransition = (
    patch: Partial<WorkbenchParams>,
    opts?: { readonly history?: 'push' | 'replace'; readonly resetDetail?: boolean },
  ): void => {
    maybeAdoptHeadlessView(patch, opts?.resetDetail);
    const prev = params.peek();
    const tr = viewFilters.resolveTransition(prev, patch, opts?.resetDetail ? { resetDetail: true } : undefined);
    const { next } = tr;
    if (next.view === SETTINGS_PAGE_ID) void ensureSettingsHydratedRef?.();
    else promotePluginForView?.(next.view);
    const detailKey = getActiveDetailParam(next);
    if (sameParams(prev, next)) {
      if (tr.explicitFilter) viewFilters.commit(next, tr);
      if (detailKey && patch[detailKey] !== undefined && next[detailKey]) chipDismissed.value = false;
      return;
    }
    const prevDetailKey = getActiveDetailParam(prev);
    const prevDetailVal = prevDetailKey ? (prev[prevDetailKey] ?? '') : '';
    const nextDetailVal = detailKey ? (next[detailKey] ?? '') : '';
    if (prevDetailKey && prevDetailVal && !(next[prevDetailKey] ?? '')) {
      detailOriginButtons.delete(`${prev.view}:${prevDetailKey}:${prevDetailVal}`);
    }
    if (detailKey && nextDetailVal && (next.view !== prev.view || nextDetailVal !== prevDetailVal)) {
      const originKey = `${next.view}:${detailKey}:${nextDetailVal}`;
      if (!detailOriginButtons.has(originKey)) {
        const ae = doc.activeElement;
        if (ae instanceof HTMLElement && ae !== doc.body && !ae.closest('[data-page-role="detail"]')) {
          detailOriginButtons.set(originKey, ae);
        }
      }
    }
    const mode = opts?.history ?? 'push';
    const prevEntry = mode === 'push' ? captureNavEntry(prev) : null;
    const pfSid = state.sync.peek().storeId || storeId;
    if (next.view !== prev.view) {
      void prefetch.consume(`view:${next.view}`);
      const np = resolveViewProjectionUrl(next.view, { channel: next.channel || 'main', storeId: pfSid });
      if (np) void prefetch.consume(np);
      cancelNavIntentPrefetch?.();
      const defId = resolveActiveRoutePage(pageRegistry.peek(), '', configuredDefaultView.peek())?.id;
      if (next.view && next.view !== defId) {
        mruRoute = next.view;
        if (!badgeCacheDisabled) try { safeLocalStorage?.setItem(mruKey(), mruRoute); } catch { /* ignore */ }
      }
      lastActiveParamsByPage.set(prev.view, prev);
      omniboxRef?.element.closeModal();
    }
    if ((next.channel ?? '') !== (prev.channel ?? '')) {
      void prefetch.consume(resolveChannelHeadUrl(next.channel || 'main', pfSid));
    }
    if (didDraftContextChange(prev, next)) {
      omniboxRef?.flushActiveDraft();
      omniboxRef?.clearDraftOverride();
    } else if (next.view !== prev.view) {
      omniboxRef?.flushActiveDraft();
    }
    dismissMobileComposerOnPageNav(prev, next);
    viewFilters.commit(next, tr);
    runP0(() => batch(() => {
      if (prevEntry) {
        navStack.value = [...navStack.peek().slice(-47), prevEntry];
      } else {
        const stack = navStack.peek();
        const top = stack[stack.length - 1];
        if (top && sameParams(top.params, next)) {
          navStack.value = stack.slice(0, -1);
        }
      }
      if (next.view !== prev.view || (detailKey && (next[detailKey] ?? '') !== (prev[detailKey] ?? ''))) {
        chipDismissed.value = false;
      }
      params.value = next;
      keyEngine.setContext('view.id', next.view);
      urlDriver.write(serializeCurrentParams(urlDriver.read(), next), mode);
      syncMountedWidgetParams(next);
    }));
  };

  const setParams = (patch: Partial<WorkbenchParams>, opts?: { readonly history?: 'push' | 'replace' }): void => {
    applyParamsTransition(patch, opts);
  };

  const navigateView = (
    nextView: WorkbenchViewId,
    extra?: Partial<WorkbenchParams>,
    opts?: { readonly history?: 'push' | 'replace' },
  ): void => {
    applyParamsTransition({ ...extra, view: nextView }, { history: opts?.history ?? 'push', resetDetail: !extra });
  };

  const resolveDetailTarget = (
    explicitPageId?: string,
  ): { readonly pageId: string; readonly detailParam: string } | null => {
    const reg = pageRegistry.peek();
    if (explicitPageId) {
      const pg = reg.byId.get(explicitPageId);
      if (pg?.layout === 'split' && pg.detailParam) {
        return { pageId: pg.id, detailParam: pg.detailParam };
      }
      const hs = headlessStage.peek();
      if (hs?.detailWidget && headlessStageEligible() && hs.adoptedView === explicitPageId) {
        return { pageId: explicitPageId, detailParam: 'thread' };
      }
      return null;
    }
    const cur = params.peek();
    const curPg = reg.byId.get(cur.view);
    if (curPg?.layout === 'split' && curPg.detailParam) {
      return { pageId: curPg.id, detailParam: curPg.detailParam };
    }
    const hs = headlessStage.peek();
    if (hs?.detailWidget && headlessStageEligible()) {
      if (hs.adoptedView && cur.view === hs.adoptedView) {
        return { pageId: hs.adoptedView, detailParam: 'thread' };
      }
      if (!hs.adoptedView && !hadExplicitView && cur.view === SETTINGS_PAGE_ID) {
        return { pageId: SETTINGS_PAGE_ID, detailParam: 'thread' };
      }
    }
    return null;
  };

  const openDetailOnTarget = (
    pageId: string,
    detailParam: string,
    rawValue: string,
    focusOmnibox?: boolean,
  ): boolean => {
    const id = rawValue.trim();
    if (!id) return false;
    if (doc.activeElement instanceof HTMLElement) {
      detailOriginButtons.set(`${pageId}:${detailParam}:${id}`, doc.activeElement);
    }
    omniboxRef?.flushActiveDraft();
    chipDismissed.value = false;
    ensureSplitUncollapsed(pageId);
    setParams({ view: pageId, [detailParam]: id }, { history: 'push' });
    if (focusOmnibox) {
      queueMicrotask(() => {
        omniboxRef?.element.closeModal();
        if (shouldSuppressAutoFocus(win)) blurMobileComposer();
        else omniboxRef?.focus(false);
      });
    }
    return true;
  };

  const openDetail = (
    value: string,
    opts?: { readonly pageId?: string; readonly focusOmnibox?: boolean },
  ): boolean => {
    const target = resolveDetailTarget(opts?.pageId);
    if (!target) return false;
    return openDetailOnTarget(target.pageId, target.detailParam, value, opts?.focusOmnibox);
  };

  const closeDetailOnTarget = (pageId: string, detailParam: string): boolean => {
    const cur = params.peek();
    if (cur.view !== pageId) return false;
    const pg = pageRegistry.peek().byId.get(pageId);
    const defVal = pageParamDefault(pg, detailParam);
    const closingId = cur[detailParam] ?? '';
    if (!closingId || closingId === defVal) return false;
    const beforeFocus = doc.activeElement;
    omniboxRef?.flushActiveDraft();
    const nextParams: WorkbenchParams = Object.freeze({ ...cur, [detailParam]: defVal });
    dismissMobileComposerOnPageNav(cur, nextParams, detailParam);
    const stack = navStack.peek();
    const top = stack[stack.length - 1];
    let restoreEntry: NavStackEntry | null = null;
    runP0(() => batch(() => {
      chipDismissed.value = false;
      if (top && top.params.view === cur.view && (top.params[detailParam] ?? '') === defVal) {
        navStack.value = stack.slice(0, -1);
        const sameContext = pg
          ? pageFeedStreamKey(pg, top.params) === pageFeedStreamKey(pg, cur)
          : (top.params['channel'] ?? '') === (cur['channel'] ?? '');
        if (sameContext) restoreEntry = top;
      }
      params.value = nextParams;
      urlDriver.write(serializeCurrentParams(urlDriver.read(), nextParams), 'push');
      syncMountedWidgetParams(nextParams);
    }));
    if (restoreEntry) {
      restoreViewScroll(nextParams, restoreEntry, cur);
    }
    if (!restoreDetailOrigin(`${pageId}:${detailParam}:${closingId}`, nextParams, beforeFocus) && restoreEntry) {
      restoreNavFocus((restoreEntry as NavStackEntry).focusEl, nextParams, beforeFocus);
    }
    return true;
  };

  const closeDetail = (explicitPageId?: string): boolean => {
    const target = resolveDetailTarget(explicitPageId);
    if (!target) return false;
    return closeDetailOnTarget(target.pageId, target.detailParam);
  };

  const openThread = (threadId: string, opts?: { readonly focusOmnibox?: boolean }): boolean => {
    const id = threadId.trim();
    if (!id) return false;
    const target = findComposerOrThreadPage();
    if (target) {
      return openDetailOnTarget(target.pageId, target.detailParam, id, opts?.focusOmnibox);
    }
    const hs = headlessStage.peek();
    if (hs?.detailWidget && headlessStageEligible()) {
      const stageView = hs.adoptedView ?? (!hadExplicitView ? HEADLESS_STAGE_VIEW : '');
      if (!stageView) return false;
      if (stageView === HEADLESS_STAGE_VIEW) {
        // Headless stage without an adopted view slug yet: set `thread` directly on the current stage route.
        const cur = params.peek();
        if (cur.view !== SETTINGS_PAGE_ID) return false;
        if (doc.activeElement instanceof HTMLElement) {
          detailOriginButtons.set(`${cur.view}:thread:${id}`, doc.activeElement);
        }
        omniboxRef?.flushActiveDraft();
        chipDismissed.value = false;
        const prevEntry = captureNavEntry(cur);
        const next: WorkbenchParams = Object.freeze({ ...cur, thread: id });
        dismissMobileComposerOnPageNav(cur, next, 'thread');
        runP0(() => batch(() => {
          navStack.value = [...navStack.peek().slice(-47), prevEntry];
          params.value = next;
          urlDriver.write(serializeCurrentParams(urlDriver.read(), next), 'push');
          syncMountedWidgetParams(next);
        }));
        if (opts?.focusOmnibox) {
          queueMicrotask(() => {
            omniboxRef?.element.closeModal();
            if (shouldSuppressAutoFocus(win)) blurMobileComposer();
            else omniboxRef?.focus(false);
          });
        }
        return true;
      }
      return openDetailOnTarget(stageView, 'thread', id, opts?.focusOmnibox);
    }
    return false;
  };

  const closeThread = (): boolean => {
    const cur = params.peek();
    const target = findComposerOrThreadPage();
    if (target && cur.view === target.pageId) {
      return closeDetailOnTarget(target.pageId, target.detailParam);
    }
    const curPg = pageRegistry.peek().byId.get(cur.view);
    if (curPg?.layout === 'split' && curPg.detailParam === 'thread') {
      return closeDetailOnTarget(curPg.id, 'thread');
    }
    if (target && !curPg?.params.includes(target.detailParam)) {
      const targetPg = pageRegistry.peek().byId.get(target.pageId);
      const defVal = pageParamDefault(targetPg, target.detailParam);
      const closingId = cur[target.detailParam] ?? '';
      if (closingId && closingId !== defVal) {
        omniboxRef?.flushActiveDraft();
        const nextParams: WorkbenchParams = Object.freeze({ ...cur, [target.detailParam]: defVal });
        dismissMobileComposerOnPageNav(cur, nextParams, target.detailParam);
        runP0(() => batch(() => {
          chipDismissed.value = false;
          params.value = nextParams;
          urlDriver.write(serializeCurrentParams(urlDriver.read(), nextParams), 'replace');
          syncMountedWidgetParams(nextParams);
        }));
        return true;
      }
    }
    const hs = headlessStage.peek();
    if (hs?.detailWidget && headlessStageEligible() && (cur['thread'] ?? '')) {
      return closeDetailOnTarget(cur.view, 'thread');
    }
    return false;
  };

  const unwindPageDetail = (
    cur: WorkbenchParams,
    pg: WorkbenchPageDescriptor,
    opts: { readonly popAll?: boolean; readonly preserveFilters?: boolean; readonly allowStackBack?: boolean } = {},
  ): boolean => {
    const { popAll = false, preserveFilters = false, allowStackBack = false } = opts;
    const beforeFocus = doc.activeElement;
    const stack = navStack.peek();
    const top = stack[stack.length - 1];
    const commitUnwind = (next: WorkbenchParams, tr?: WorkbenchParamsTransition): boolean => {
      if (sameParams(cur, next)) return false;
      if (allowStackBack && top && sameParams(top.params, next)) {
        return goBack();
      }
      omniboxRef?.flushActiveDraft();
      dismissMobileComposerOnPageNav(cur, next);
      if (tr) viewFilters.commit(next, tr);
      else viewFilters.record(next);
      const dk = pg.detailParam;
      const closingDetail =
        dk && (cur[dk] ?? '') !== pageParamDefault(pg, dk) && (next[dk] ?? '') === pageParamDefault(pg, dk)
          ? `${pg.id}:${dk}:${cur[dk]}`
          : '';
      if (next.view !== cur.view) lastActiveParamsByPage.set(cur.view, cur);
      runP0(() => batch(() => {
        if (!tr || next.view !== cur.view || (dk && (next[dk] ?? '') !== (cur[dk] ?? ''))) {
          chipDismissed.value = false;
        }
        params.value = next;
        keyEngine.setContext('view.id', next.view);
        urlDriver.write(serializeCurrentParams(urlDriver.read(), next), 'push');
        syncMountedWidgetParams(next);
      }));
      if (closingDetail && restoreDetailOrigin(closingDetail, next, beforeFocus)) {
        return true;
      }
      if (top && top.params.view === next.view && !hasDetailRoute(top.params)) {
        restoreNavFocus(top.focusEl, next, beforeFocus);
      }
      return true;
    };
    const hook = pageHooks.peek().get(pg.id);
    if (hook?.onUnwindDetail) {
      const hookPatch = hook.onUnwindDetail(cur, { state });
      if (hookPatch) {
        const targetView = typeof hookPatch['view'] === 'string' && hookPatch['view'] ? hookPatch['view'] : pg.id;
        const viewSwitch = targetView !== pg.id;
        if (viewSwitch && allowStackBack && stack.length > 0) {
          return goBack();
        }
        if (viewSwitch && !pageRegistry.peek().byId.has(targetView) && !pageRegistry.peek().aliasById.has(targetView)) {
          // Hook targeted a disabled/omitted page — fall through to local param unwind.
        } else {
          const tr = viewFilters.resolveTransition(
            cur,
            { ...hookPatch, view: targetView },
            viewSwitch ? { resetDetail: true } : undefined,
          );
          if (commitUnwind(tr.next, tr)) return true;
        }
      }
    }
    if (!popAll && pg.layout === 'split' && pg.detailParam && isSplitDetailOpen(pg, cur) && isPageDetailOpen(pg, cur)) {
      const cleared: WorkbenchParams = { ...cur, [pg.detailParam]: pageParamDefault(pg, pg.detailParam) };
      if (!isSplitDetailOpen(pg, cleared)) {
        return closeDetailOnTarget(pg.id, pg.detailParam);
      }
    }
    const filters = preserveFilters ? new Set(pg.filterParams) : null;
    const patch: Record<string, string> = {};
    let changed = false;
    if (pg.detailParam && !filters?.has(pg.detailParam)) {
      const defVal = pageParamDefault(pg, pg.detailParam);
      if ((cur[pg.detailParam] ?? '') !== defVal) {
        patch[pg.detailParam] = defVal;
        changed = true;
      }
    }
    for (const key of pg.unwindParams) {
      if (filters?.has(key)) continue;
      const defVal = pageParamDefault(pg, key);
      if ((cur[key] ?? '') !== defVal) {
        patch[key] = defVal;
        changed = true;
      }
    }
    if (!changed) return false;
    return commitUnwind(Object.freeze({ ...cur, ...patch }));
  };

  const goBack = (): boolean => {
    const stack = navStack.peek();
    const cur = params.peek();
    if (stack.length > 0) {
      const prevEntry = stack[stack.length - 1]!;
      const reg = pageRegistry.peek();
      // Skip/normalize stale stack entries whose page was disabled after being pushed.
      const rawPrev = prevEntry.params;
      const prevValid =
        reg.byId.has(rawPrev.view) || (getHeadlessAdoptedView() !== undefined && rawPrev.view === getHeadlessAdoptedView());
      const prev = prevValid
        ? rawPrev
        : viewFilters.resolveTransition(cur, { view: resolveDefaultPageId(reg, configuredDefaultView.peek()) }, { resetDetail: true }).next;
      const beforeFocus = doc.activeElement;
      omniboxRef?.flushActiveDraft();
      dismissMobileComposerOnPageNav(cur, prev);
      const curDetailKey = getActiveDetailParam(cur);
      const closingDetail =
        curDetailKey && (cur[curDetailKey] ?? '') && !(prev[curDetailKey] ?? '')
          ? `${cur.view}:${curDetailKey}:${cur[curDetailKey]}`
          : '';
      if (prev.view !== cur.view) lastActiveParamsByPage.set(cur.view, cur);
      viewFilters.record(prev);
      runP0(() => batch(() => {
        navStack.value = stack.slice(0, -1);
        if (prev.view !== cur.view || (curDetailKey && (prev[curDetailKey] ?? '') !== (cur[curDetailKey] ?? ''))) {
          chipDismissed.value = false;
        }
        params.value = prev;
        keyEngine.setContext('view.id', prev.view);
        urlDriver.write(serializeCurrentParams(urlDriver.read(), prev), 'push');
        syncMountedWidgetParams(prev);
      }));
      if (prevValid) restoreViewScroll(prev, prevEntry, cur);
      if (!(closingDetail && restoreDetailOrigin(closingDetail, prev, beforeFocus)) && prevValid && hasDetailRoute(cur, reg)) {
        restoreNavFocus(prevEntry.focusEl, prev, beforeFocus);
      }
      return true;
    }
    const pg = pageRegistry.peek().byId.get(cur.view);
    if (pg) {
      if (unwindPageDetail(cur, pg)) return true;
      if (headlessStageEligible() && (cur['thread'] ?? '')) {
        return closeDetailOnTarget(cur.view, 'thread');
      }
      return false;
    }
    if ((cur['thread'] ?? '').length > 0) {
      return closeDetailOnTarget(cur.view, 'thread');
    }
    return false;
  };

  const detailBreadcrumbOverrides = signal<Partial<Record<WorkbenchViewId, WorkbenchDetailBreadcrumbEventDetail>>>({});
  const viewActions = signal<Partial<Record<WorkbenchViewId, BreadcrumbAction>>>({});
  const viewToolbars = signal<Partial<Record<WorkbenchViewId, WorkbenchViewToolbar>>>({});

  const popDetailView = (targetView: WorkbenchViewId): void => {
    const cur = params.peek();
    if (cur.view !== targetView) {
      navigateView(targetView);
      return;
    }
    const pg = pageRegistry.peek().byId.get(targetView);
    const stack = navStack.peek();
    const top = stack[stack.length - 1];
    const keepFilters = !pg || (top !== undefined && samePageNonDetailParams(pg, top.params, cur));
    if (top && top.params.view === targetView && !hasDetailRoute(top.params) && keepFilters) {
      goBack();
      return;
    }
    if (pg) {
      if (pg.layout === 'split' && pg.detailParam && isSplitDetailOpen(pg, cur) && pg.unwindParams.length <= 1) {
        closeDetailOnTarget(pg.id, pg.detailParam);
        return;
      }
      unwindPageDetail(cur, pg, { popAll: true, allowStackBack: true });
    }
  };

  const closeSplitDetail = (pg: WorkbenchPageDescriptor): boolean => {
    const cur = params.peek();
    if (!pg.detailParam || !isSplitDetailOpen(pg, cur)) return false;
    return unwindPageDetail(cur, pg, { preserveFilters: true, allowStackBack: true });
  };

  const breadcrumbs = computed<readonly BreadcrumbSegment[]>(() =>
    buildWorkbenchBreadcrumbs(
      params.value,
      detailBreadcrumbOverrides.value,
      settingsFullSnapshot.value,
      {
        onPopDetail: popDetailView,
        onPatchParams: (patch) => setParams(patch, { history: 'push' }),
      },
      viewActions.value,
      pageRegistry.value,
    ),
  );

  urlDriver.subscribe(() => {
    const prev = params.peek();
    const rawSearch = urlDriver.read();
    const cleanSearch = stripStaleMvpLayoutParam(rawSearch);
    const route = parseWorkbenchRoute(cleanSearch, {
      pages: pageRegistry.peek(),
      defaultView: configuredDefaultView.peek(),
      ...(getHeadlessAdoptedView() ? { allowUnownedView: getHeadlessAdoptedView()! } : {}),
    });
    const parsed = route.params;
    if (cleanSearch !== rawSearch || route.shouldReplaceUrl) {
      urlDriver.write(serializeCurrentParams(cleanSearch, parsed), 'replace');
    }
    omniboxRef?.flushActiveDraft();
    if (didDraftContextChange(prev, parsed)) omniboxRef?.clearDraftOverride();
    dismissMobileComposerOnPageNav(prev, parsed);
    if (parsed.view !== prev.view) lastActiveParamsByPage.set(prev.view, prev);
    viewFilters.record(parsed);
    const detailKey = getActiveDetailParam(parsed) || getActiveDetailParam(prev);
    let popped: NavStackEntry | null = null;
    runP0(() => batch(() => {
      const stack = navStack.peek();
      if (stack.length > 0) {
        const top = stack[stack.length - 1]!;
        navStack.value = stack.slice(0, -1);
        if (sameParams(top.params, parsed)) popped = top;
      }
      if (parsed.view !== prev.view || (detailKey && (parsed[detailKey] ?? '') !== (prev[detailKey] ?? ''))) {
        chipDismissed.value = false;
      }
      params.value = parsed;
      keyEngine.setContext('view.id', parsed.view);
      syncMountedWidgetParams(parsed);
    }));
    if (popped) restoreViewScroll(parsed, popped, prev);
  }, ac.signal);

  let omniboxRef: MountedWorkbenchOmnibox | null = null;
  const drafts = createLazyDraftStore({
    ...(options.draftPersistence ? { custom: options.draftPersistence } : {}),
    cache: activeOfflineCache,
    instanceId,
    principalHash,
    storeId,
    ready: state.ready,
    liveSync,
    limit: DEFAULT_DRAFT_LIMIT,
    isKeyLocked: (key) => omniboxRef?.isKeyFocused(key) ?? false,
    onRemoteUpdate: (key) => { omniboxRef?.syncRemoteDraft(key); },
    onNonEmpty: () => {
      if (omniboxRef) omniboxRef.syncRemoteDraft(omniboxRef.getActiveDraftKey());
      syncDraftsCount();
    },
  });
  flushDraftStore = () => drafts.flush();
  const syncDraftsCount = (): void => {
    const next = signedOut || ac.signal.aborted
      ? 0
      : (getLoadedOmniboxModule()?.countOmniboxDrafts(drafts.snapshot()) ?? 0);
    if (draftsCount.peek() !== next) runP0(() => { draftsCount.value = next; });
  };
  const offDraftsCount = drafts.subscribe(syncDraftsCount);
  ac.signal.addEventListener('abort', offDraftsCount, { once: true });
  syncDraftsCount();
  const clearDraftsMemory = (): void => {
    channelsReadyDone = false;
    runP0(() => {
      drafts.clearMemory();
      if (draftsCount.peek() !== 0) draftsCount.value = 0;
      omniboxRef?.resetActiveDraft();
      clearViewSnaps();
    });
  };
  clearDraftsMemoryRef = clearDraftsMemory;
  const composerRouteScope = computed(() =>
    resolveComposerRouteScope(params.value, pageRegistry.value, activeComposer.value),
  );
  const omniDraftKey = computed<string>(() => composerRouteScope.value.omniDraftKey);
  const omniboxThread = computed<string>(() => composerRouteScope.value.thread);
  const omniboxDefaultChannel = computed<string>(() => composerRouteScope.value.defaultChannel);
  const draftPinKey = (t: WorkbenchOmniboxTarget): string =>
    t.kind === 'omni' ? omniDraftKey.peek() : omniboxTargetKey(t);
  const pinDraftAttachments = async (draftKey: string, atts: readonly OmniboxAttachment[]): Promise<void> => {
    const pinRef = draftBlobPinRef(draftKey);
    for (const att of atts) {
      await activeOfflineCache.addBlobPin(att.blobId, pinRef).catch(() => false);
    }
  };
  const dismissReplyWhenFailed = (clientOpId: string): void => {
    const tryDismiss = (): boolean => {
      const hit = state.outbox.peek().find((e) => e.clientOpId === clientOpId);
      if (!hit) return true;
      if (hit.status === 'failed' || hit.status === 'unknown') {
        state.dismissOp(clientOpId);
        return true;
      }
      return false;
    };
    if (tryDismiss() || ac.signal.aborted) return;
    const stop = effect(() => {
      void state.outbox.value;
      if (untrack(tryDismiss)) queueMicrotask(stop);
    }, { signal: ac.signal });
  };
  const isAttachmentOffline = (): boolean => isClientOffline() || settingsOffline.peek();
  const makeOfflineAttachmentError = (): AttachmentSourceError =>
    new AttachmentSourceError('Unavailable offline', {
      code: 'E_OFFLINE_ONE_WAY',
      reason: 'offline',
    });
  const canFetchRecentAttachments =
    options.loadPlugins !== false || typeof options.backend?.fetchRecentAttachments === 'function';
  const getActiveAttachmentStoreId = (): string => state.sync.peek().storeId || storeId;
  const isAttachmentCacheStoreMatched = (): boolean =>
    getActiveAttachmentStoreId() === activeOfflineCache.partition.storeId;
  const canPrefetchAttachments = (): boolean =>
    !signedOut
    && !ac.signal.aborted
    && canFetchRecentAttachments
    && !isAttachmentOffline()
    && state.sync.peek().authRequired !== true
    && isAttachmentCacheStoreMatched()
    && canPrefetchRecentAttachments({
      online: true,
      hidden: doc.hidden === true,
      navigator: (win?.navigator ?? null) as PrefetchNetworkEnv['navigator'],
    });
  const activeVideoPreviews = new Map<string, () => void>();
  const revokeAllVideoPreviews = (): void => {
    for (const revoke of [...activeVideoPreviews.values()]) {
      try { revoke(); } catch { /* ignore */ }
    }
    activeVideoPreviews.clear();
  };
  let resettingAttachmentRecents = false;
  const resetAttachmentRecents = (): void => {
    recentScopeEpoch += 1;
    pendingRecentSnap = null;
    cancelDeferredRecents?.();
    cancelDeferredRecents = null;
    if (resettingAttachmentRecents) return;
    resettingAttachmentRecents = true;
    try {
      omniboxRef?.resetAttachmentRecents();
      revokeAllVideoPreviews();
      wipeComputerRef?.();
    } finally {
      resettingAttachmentRecents = false;
    }
  };
  resetAttachmentRecentsRef = resetAttachmentRecents;
  releaseWarmAttachmentPreviewsRef = () => {
    omniboxRef?.releaseWarmAttachmentPreviews();
  };
  let lastAttachmentStoreId = getActiveAttachmentStoreId();
  effect(() => {
    const nextStoreId = state.sync.value.storeId || storeId;
    if (nextStoreId === lastAttachmentStoreId) return;
    lastAttachmentStoreId = nextStoreId;
    untrack(() => {
      clearBadgeCache({ disable: true });
      resetPrefetchHints();
      mruRoute = '';
      prefetch.setScope({ storeId: nextStoreId });
      clearDraftsMemory();
      resetAttachmentRecents();
      recentIdlePrefetched = false;
      refreshSettingsVersionsRef?.(true);
    });
  }, { signal: ac.signal });
  ac.signal.addEventListener('abort', () => {
    cancelDeferredRecents?.();
    cancelDeferredRecents = null;
    pendingRecentSnap = null;
    revokeAllVideoPreviews();
  }, { once: true });
  const handleAttachmentAuthError = (err: unknown): void => {
    const status = typeof (err as { status?: unknown } | null)?.status === 'number'
      ? (err as { status: number }).status
      : 0;
    if (status === 401 && !ac.signal.aborted) {
      pfExpire();
      resetAttachmentRecents();
      void activeOfflineCache.handleAuthRequired().catch(() => undefined);
    }
  };
  let recentWriteChain: Promise<void> = Promise.resolve();
  let recentWriteSeq = 0;
  const enqueueRecentWrite = (fn: () => Promise<void>): Promise<void> => {
    const next = recentWriteChain.then(fn, fn).catch(() => undefined);
    recentWriteChain = next;
    return next;
  };
  const recentPeekScope = () => ({
    instanceId,
    principalHash,
    storeId: getActiveAttachmentStoreId(),
    ...(lastBoundStoreUid ? { storeUid: lastBoundStoreUid } : {}),
  });
  const recentOff = (ep?: number): boolean =>
    signedOut || ac.signal.aborted || (ep !== undefined && ep !== recentScopeEpoch) || !isAttachmentCacheStoreMatched();
  const parseRecentPayload = (payload: unknown): readonly OmniboxRecentAttachment[] =>
    getLoadedOmniboxModule()?.parseRecentPayloadLazy(payload) ?? Object.freeze([]);
  const peekRawCachedRecents = (): readonly OmniboxRecentAttachment[] | null => {
    if (recentOff()) return null;
    if (pendingRecentSnap !== null) return pendingRecentSnap;
    const hit = activeOfflineCache.peekPage<unknown>(RECENT_ATTACHMENTS_SNAP_KEY, recentPeekScope());
    return hit && Array.isArray(hit.payload) ? parseRecentPayload(hit.payload) : null;
  };
  const peekCachedRecents = (): readonly OmniboxRecentAttachment[] | null => {
    const om = getLoadedOmniboxModule();
    const raw = om ? peekRawCachedRecents() : null;
    if (!om || !raw || !raw.length) return raw;
    return om.mergeRecentAttachments(
      raw.map((it) => Object.freeze({ ...it, cached: activeOfflineCache.peekBlobMeta(it.blobId) !== null })),
      [],
      MAX_RECENT_ATTACHMENTS,
    );
  };
  const readRawCachedRecents = async (): Promise<readonly OmniboxRecentAttachment[]> => {
    if (recentOff()) return Object.freeze([]);
    const peeked = peekRawCachedRecents();
    if (peeked !== null) return peeked;
    const myEpoch = recentScopeEpoch;
    const hit = await activeOfflineCache.getPage<unknown>(RECENT_ATTACHMENTS_SNAP_KEY).catch(() => null);
    if (!hit || !Array.isArray(hit.payload) || recentOff(myEpoch)
      || (lastBoundStoreUid && hit.storeUid !== null && hit.storeUid !== lastBoundStoreUid)) {
      return Object.freeze([]);
    }
    return parseRecentPayload(hit.payload);
  };
  const persistCachedRecents = async (
    items: readonly OmniboxRecentAttachment[],
    expectedEpoch: number,
  ): Promise<void> => {
    try {
      if (recentOff(expectedEpoch)) return;
      const om = await loadOmniboxModule();
      if (recentOff(expectedEpoch)) return;
      await om.persistRecentAttachmentsLazy(activeOfflineCache, items, recentPeekScope(), lastBoundStoreUid);
    } finally {
      if (pendingRecentSnap === items) pendingRecentSnap = null;
    }
  };
  const loadCachedRecents = async (): Promise<readonly OmniboxRecentAttachment[]> => {
    const myEpoch = recentScopeEpoch;
    const om = await loadOmniboxModule();
    const raw = await readRawCachedRecents();
    if (!raw.length || myEpoch !== recentScopeEpoch) return Object.freeze([]);
    const items = await om.mergeRecentsWithCacheLazy(recentOff() ? null : activeOfflineCache, raw, [], MAX_RECENT_ATTACHMENTS);
    return signedOut || ac.signal.aborted || myEpoch !== recentScopeEpoch ? Object.freeze([]) : items;
  };
  const listRecentAttachments = async (
    q: { readonly limit: number; readonly signal?: AbortSignal; readonly prefetch?: boolean },
  ): Promise<readonly OmniboxRecentAttachment[]> => {
    const limit = Math.max(1, Math.min(MAX_RECENT_ATTACHMENTS, Math.floor(q.limit)));
    if (isAttachmentOffline() || !canFetchRecentAttachments || !backend.fetchRecentAttachments) {
      return loadCachedRecents();
    }
    recentIdlePrefetched = true;
    cancelDeferredRecents?.();
    cancelDeferredRecents = null;
    const myEpoch = recentScopeEpoch;
    const myWriteSeq = recentWriteSeq;
    const targetStoreId = getActiveAttachmentStoreId();
    const cachedPeek = peekRawCachedRecents();
    let remote: readonly OmniboxRecentAttachment[];
    let cachedRaw: readonly OmniboxRecentAttachment[];
    try {
      [remote, cachedRaw] = await Promise.all([
        backend.fetchRecentAttachments({
          limit,
          ...(targetStoreId !== 'default' ? { storeId: targetStoreId } : {}),
          ...(q.prefetch ? { priority: 'low' as const } : {}),
          ...(q.signal ? { signal: q.signal } : {}),
        }),
        cachedPeek !== null ? Promise.resolve(cachedPeek) : readRawCachedRecents(),
      ]);
    } catch (err) {
      if (myEpoch === recentScopeEpoch) handleAttachmentAuthError(err);
      throw err;
    }
    const stale = (): boolean => !!q.signal?.aborted || ac.signal.aborted || signedOut
      || myEpoch !== recentScopeEpoch || getActiveAttachmentStoreId() !== targetStoreId;
    if (stale()) return Object.freeze([]);
    const om = await loadOmniboxModule();
    if (stale()) return Object.freeze([]);
    const items = await om.mergeRecentsWithCacheLazy(recentOff() ? null : activeOfflineCache, remote, cachedRaw, limit);
    if (stale()) return Object.freeze([]);
    if (myWriteSeq === recentWriteSeq && isAttachmentCacheStoreMatched()) {
      pendingRecentSnap = items;
      void enqueueRecentWrite(() => persistCachedRecents(items, myEpoch));
    }
    return items;
  };
  const recordRecentAttachment = async (att: OmniboxAttachment, createdMs = Date.now()): Promise<void> => {
    if (recentOff()) return;
    const myEpoch = recentScopeEpoch;
    const targetStoreId = getActiveAttachmentStoreId();
    const om = await loadOmniboxModule();
    if (recentOff(myEpoch) || getActiveAttachmentStoreId() !== targetStoreId) return;
    const parsed = om.parseRecentAttachment({
      blobId: att.blobId,
      name: att.name,
      mime: att.mime,
      size: att.size,
      createdMs,
    });
    if (!parsed) return;
    recentWriteSeq += 1;
    return enqueueRecentWrite(async () => {
      if (signedOut || ac.signal.aborted || myEpoch !== recentScopeEpoch) return;
      const prev = await readRawCachedRecents();
      if (signedOut || ac.signal.aborted || myEpoch !== recentScopeEpoch) return;
      const next = om.mergeRecentAttachments([parsed], prev, MAX_RECENT_ATTACHMENTS);
      pendingRecentSnap = next;
      await persistCachedRecents(next, myEpoch);
    });
  };
  const pruneRecentAttachment = (blobId: string): Promise<void> => {
    if (!BLOB_ID_RE.test(blobId) || recentOff()) return Promise.resolve();
    const myEpoch = recentScopeEpoch;
    recentWriteSeq += 1;
    return enqueueRecentWrite(async () => {
      if (signedOut || ac.signal.aborted || myEpoch !== recentScopeEpoch) return;
      const prev = await readRawCachedRecents();
      if (signedOut || ac.signal.aborted || myEpoch !== recentScopeEpoch) return;
      const next = Object.freeze(prev.filter((it) => it.blobId !== blobId));
      if (next.length !== prev.length) {
        pendingRecentSnap = next;
        await persistCachedRecents(next, myEpoch);
      }
    });
  };
  const verifyRecentAttachment = async (
    item: OmniboxRecentAttachment,
    draftKey: string,
    sig?: AbortSignal,
  ): Promise<OmniboxAttachment> => {
    const myEpoch = recentScopeEpoch, targetStoreId = getActiveAttachmentStoreId(), cacheMatched = isAttachmentCacheStoreMatched();
    const canCheck = canFetchRecentAttachments || typeof options.backend?.checkBlobExists === 'function';
    return (await loadOmniboxModule()).verifyRecentAttachmentLazy({
      item, draftKey, sig, storeId: targetStoreId, cacheMatched, cache: activeOfflineCache,
      sameEpoch: () => myEpoch === recentScopeEpoch,
      isOffline: isAttachmentOffline, offlineErr: makeOfflineAttachmentError,
      checkExists: canCheck && backend.checkBlobExists ? (id, s, sid) => backend.checkBlobExists!(id, s, sid) : undefined,
      onAuthErr: handleAttachmentAuthError,
    });
  };
  const acquireAttachmentPreview = async (
    item: AttachmentPreviewItem,
    sig?: AbortSignal,
    pOpts?: AttachmentPreviewOptions,
  ): Promise<AttachmentPreviewLease | null> => {
    if (!BLOB_ID_RE.test(item.blobId) || sig?.aborted || signedOut || ac.signal.aborted || !isAttachmentCacheStoreMatched()) return null;
    const myEpoch = recentScopeEpoch, targetStoreId = getActiveAttachmentStoreId();
    const sameEpoch = () => myEpoch === recentScopeEpoch;
    const isStale = () => Boolean(sig?.aborted || signedOut || ac.signal.aborted || !sameEpoch());
    const om = await loadOmniboxModule();
    if (isStale() || getActiveAttachmentStoreId() !== targetStoreId || !isAttachmentCacheStoreMatched()) return null;
    return om.acquireAttachmentPreviewLazy({
      item, sig, opts: pOpts, storeId: targetStoreId, cache: activeOfflineCache,
      fetchImpl: (p, i) => client.fetch(p, i), activeVideos: activeVideoPreviews,
      isStale, sameEpoch, isCacheMatched: isAttachmentCacheStoreMatched,
      isOffline: isAttachmentOffline, offlineErr: makeOfflineAttachmentError,
      canPrefetch: canPrefetchAttachments, onAuthErr: handleAttachmentAuthError,
    });
  };
  const uploadOrStageAttachment = async (
    file: File,
    draftKey: string,
    tryUpload: () => Promise<OmniboxAttachment>,
    sig?: AbortSignal,
  ): Promise<OmniboxAttachment> => {
    if (sig?.aborted) throw new DOMException('Aborted', 'AbortError');
    if (file.size > MAX_ATTACHMENT_BYTES) {
      throw new Error(`${file.name || 'File'} exceeds 8 MiB attachment limit.`);
    }
    if (isAttachmentOffline()) {
      return (await loadOmniboxModule()).stageDraftAttachment({ state, cache: activeOfflineCache, file, draftKey });
    }
    try {
      const uploaded = await tryUpload();
      if (
        !sig?.aborted
        && !signedOut
        && !ac.signal.aborted
        && BLOB_ID_RE.test(uploaded.blobId)
        && file.size > 0
        && file.size <= MAX_ATTACHMENT_BYTES
      ) {
        void activeOfflineCache.putBlob(uploaded.blobId, file, {
          mime: uploaded.mime,
          filename: uploaded.name,
          state: 'cached',
          pinned: 0,
        }).catch(() => false);
      }
      return uploaded;
    } catch (err) {
      if (sig?.aborted || ac.signal.aborted) throw err;
      const om = await loadOmniboxModule();
      if (om.isRetryableUploadError(err)) {
        return om.stageDraftAttachment({ state, cache: activeOfflineCache, file, draftKey });
      }
      throw err;
    }
  };
  state.registerActionExecutor(
    ACTION_BLOB_UPLOAD,
    async (entry, ctx) => {
      if (ensureNativeOutboxBridgeRef) {
        if (nativeOutboxBootDrain) await nativeOutboxBootDrain.catch(() => undefined);
        const b = nativeOutboxBridge ?? await ensureNativeOutboxBridgeRef();
        const hit = b ? await b.interceptCommit(entry.clientOpId, ctx.storeId, undefined, ctx.signal, true) : null;
        if (hit) return hit;
      }
      return (await loadOmniboxModule()).createBlobUploadExecutor({
        uploadBlob: (file, sig) => backend.uploadBlob(file, sig),
        getLastSeq: () => state.sync.peek().lastSeq,
      })(entry, ctx);
    },
    ac.signal,
  );
  state.registerActionExecutor(
    ACTION_REPLY_SEND,
    async (entry, ctx) => (await loadOmniboxModule()).createReplySendExecutor({
      getLastSeq: () => state.sync.peek().lastSeq,
      commit: async (rec, sig) => {
        const sid = normalizeSpaceId(rec.storeId) || PRIMARY_SPACE_ID;
        const sp = spacesSignal.peek().find((s) => s.id === sid);
        if (rec.storeUid && (!sp || !sp.storeUid || sp.health === 'revoked' || rec.storeUid !== sp.storeUid)) {
          return {
            ok: false,
            retryable: false,
            status: 409,
            code: 'store_uid_mismatch',
            message: 'Space identity mismatch (store_uid_mismatch).',
          };
        }
        return backend.commitReply({
          clientOpId: rec.clientOpId,
          target: rec.target,
          body: rec.body,
          mentions: rec.mentions,
          attachments: rec.attachments,
          ...(rec.channel !== undefined ? { channel: rec.channel } : {}),
          ...(rec.sourceView !== undefined ? { sourceView: rec.sourceView } : {}),
          ...(rec.storeId !== undefined ? { storeId: rec.storeId } : {}),
          ...(rec.storeUid !== undefined ? { storeUid: rec.storeUid } : {}),
        }, sig);
      },
      onFailed: (rec) => {
        if (ac.signal.aborted) return;
        const restoreAndDismiss = (): void => {
          const key = scopeDraftKey(rec.storeId, draftPinKey(rec.target), PRIMARY_SPACE_ID);
          const chOv = rec.target.kind === 'omni' && rec.channel && rec.channel !== omniboxDefaultChannel.peek()
            ? rec.channel
            : undefined;
          omniboxRef?.restoreDraft(rec.target, rec.body, rec.attachments, chOv);
          void pinDraftAttachments(key, rec.attachments).finally(() => dismissReplyWhenFailed(rec.clientOpId));
        };
        if (rec.attachments.length > 0) {
          restoreAndDismiss();
          toast({
            title: `Send failed: ${rec.error ?? 'rejected'}`,
            description: 'Draft and attachments preserved.',
            tone: 'danger',
            durationMs: 6000,
            document: doc,
          });
          return;
        }
        toast({
          title: `Send failed: ${rec.error ?? 'rejected'}`,
          tone: 'danger',
          durationMs: 6000,
          action: {
            label: 'Restore draft',
            onAction: restoreAndDismiss,
          },
          document: doc,
        });
      },
    })(entry, ctx),
    ac.signal,
  );

  // --- Minimal 4-slot DOM (`default.layout.json`: `pane-topbar`, `pane-rail`, `views`, `pane-bottombar`) ---
  const shell = doc.createElement('imp-shell') as ImpShell;
  shell.id = 'shell';
  shell.dataset['widget'] = 'workbench.shell';
  // Brief bounded hold ONLY when a critical UI/workbench stylesheet is missing or failed at boot,
  // avoiding an unstyled flash while recovery runs without ever trapping the user on a blank screen.
  const needsCssBootHold = Boolean(
    win && (
      cssRecovery.hasUnloadedCriticalStyles()
      || (isStaticShell && options.loadPlugins !== false && !hasLoadedPluginStylesheet(doc, 'workbench'))
    ),
  );
  if (needsCssBootHold) {
    let cssBootHoldTimer: ReturnType<typeof setTimeout> | null = null;
    shell.dataset['stylesPending'] = 'true';
    shell.style.visibility = 'hidden';
    releaseCssBootHold = () => {
      if (cssBootHoldTimer !== null) {
        clearTimeout(cssBootHoldTimer);
        cssBootHoldTimer = null;
      }
      if (shell.dataset['stylesPending']) {
        delete shell.dataset['stylesPending'];
        shell.style.removeProperty('visibility');
        shell.scheduleMeasure();
      }
    };
    cssBootHoldTimer = setTimeout(releaseCssBootHold, STYLESHEET_BOOT_HOLD_MS);
    ac.signal.addEventListener('abort', releaseCssBootHold, { once: true });
  }
  let pluginsPendingTimer: ReturnType<typeof setTimeout> | null = null;
  if (!pluginsSettled.peek()) {
    shell.dataset['pluginsPending'] = 'true';
    pluginsPendingTimer = setTimeout(() => {
      pluginsPendingTimer = null;
      delete shell.dataset['pluginsPending'];
    }, 1500);
    ac.signal.addEventListener('abort', () => {
      if (pluginsPendingTimer !== null) { clearTimeout(pluginsPendingTimer); pluginsPendingTimer = null; }
    }, { once: true });
  }

  const topbarPane = doc.createElement('imp-pane') as ImpPane;
  topbarPane.id = 'pane-topbar';
  topbarPane.setAttribute('slot', 'topbar');
  topbarPane.dataset['slot'] = 'topbar';
  topbarPane.setAttribute('widget', 'workbench.topbar');
  topbarPane.chrome = 'none';

  const railPane = doc.createElement('imp-pane') as ImpPane;
  railPane.id = 'pane-rail';
  railPane.setAttribute('slot', 'rail');
  railPane.dataset['slot'] = 'rail';
  railPane.setAttribute('widget', 'workbench.rail');
  railPane.chrome = 'none';

  const viewsEl = doc.createElement('div');
  viewsEl.id = 'views';
  viewsEl.setAttribute('slot', 'main');
  viewsEl.dataset['slot'] = 'main';
  viewsEl.className = 'imp-wb-views';

  const settingsPane = doc.createElement('imp-pane') as ImpPane;
  settingsPane.id = SETTINGS_PAGE_ID;
  settingsPane.className = 'imp-wb-page-pane';
  settingsPane.dataset['wbView'] = SETTINGS_PAGE_ID;
  settingsPane.setAttribute('widget', 'workbench.settings');
  settingsPane.chrome = 'none';
  settingsPane.hidden = true;
  setPaneInactive(settingsPane, true);
  const settingsSlot = doc.createElement('div');
  settingsSlot.className = 'imp-wb-slot';
  settingsSlot.dataset['widgetSlot'] = 'workbench.settings';
  settingsPane.append(settingsSlot);

  interface SplitLayoutState {
    readonly primaryRatio: number;
    readonly swapped: boolean;
    readonly floating: boolean;
    readonly detailCollapsed: boolean;
  }
  const LEGACY_LAYOUT_STORAGE_KEY = 'imp.wb.layout.v1';
  const legacyScopedLayoutKey = wbStorageKey(instanceId, 'layout');
  const defaultSplitLayout = (page: WorkbenchPageDescriptor): SplitLayoutState =>
    Object.freeze({
      primaryRatio: page.split?.ratios[0] ?? 0.64,
      swapped: false,
      floating: false,
      detailCollapsed: false,
    });
  const clampPrimaryRatio = (n: unknown, fallback = 0.64): number => clampPageSplitRatio(n, fallback);
  const splitStorageKey = (page: WorkbenchPageDescriptor): string =>
    wbStorageKey(instanceId, `split.${page.split?.persistKey || `${page.id}.split`}`);
  const readStoredSplitLayout = (page: WorkbenchPageDescriptor): SplitLayoutState => {
    const def = defaultSplitLayout(page);
    if (!win || options.connectEvents === false) return def;
    try {
      const key = splitStorageKey(page);
      const ls = getWebStorage('local', win);
      const raw = ls?.getItem(key)
        ?? (page.split?.allowSwapFloat
          ? (ls?.getItem(legacyScopedLayoutKey) ?? ls?.getItem(LEGACY_LAYOUT_STORAGE_KEY))
          : null);
      if (!raw) return def;
      const parsed: unknown = JSON.parse(raw);
      if (!isRecord(parsed)) return def;
      const rawRatio = parsed['primaryRatio'] ?? parsed['feedRatio'] ?? parsed['ratio'];
      const allowSF = Boolean(page.split?.allowSwapFloat);
      return Object.freeze({
        primaryRatio: clampPrimaryRatio(rawRatio, def.primaryRatio),
        swapped: allowSF && parsed['swapped'] === true,
        floating: allowSF && parsed['floating'] === true,
        detailCollapsed: allowSF && (parsed['detailCollapsed'] ?? parsed['threadCollapsed']) === true,
      });
    } catch {
      return def;
    }
  };
  const writeStoredSplitLayout = (page: WorkbenchPageDescriptor, next: SplitLayoutState): void => {
    if (!win || options.connectEvents === false) return;
    const def = defaultSplitLayout(page);
    try {
      const key = splitStorageKey(page);
      const isDefault =
        Math.abs(next.primaryRatio - def.primaryRatio) < 0.001 &&
        !next.swapped &&
        !next.floating &&
        !next.detailCollapsed;
      const ls = getWebStorage('local', win);
      if (isDefault) {
        ls?.removeItem(key);
        if (page.split?.allowSwapFloat) {
          ls?.removeItem(legacyScopedLayoutKey);
          ls?.removeItem(LEGACY_LAYOUT_STORAGE_KEY);
        }
      } else {
        ls?.setItem(key, JSON.stringify(next));
      }
    } catch {
      // Ignore storage quota/security errors.
    }
  };
  const splitLayouts = signal<Readonly<Record<string, SplitLayoutState>>>(Object.freeze({}));
  const getSplitLayout = (page: WorkbenchPageDescriptor, track = false): SplitLayoutState => {
    const map = track ? splitLayouts.value : splitLayouts.peek();
    const hit = map[page.id];
    if (hit) return hit;
    const loaded = readStoredSplitLayout(page);
    if (!track) {
      splitLayouts.value = Object.freeze({ ...splitLayouts.peek(), [page.id]: loaded });
    }
    return loaded;
  };
  let applyingLayoutAttr = false;
  let undoSeq = 0;
  const applySplitLayout = (
    page: WorkbenchPageDescriptor,
    next: SplitLayoutState,
    undoOpts?: { readonly label: string; readonly coalesceKey?: string },
  ): void => {
    if (page.layout !== 'split') return;
    const prev = getSplitLayout(page, false);
    const def = defaultSplitLayout(page);
    const allowSF = Boolean(page.split?.allowSwapFloat);
    const clean: SplitLayoutState = Object.freeze({
      primaryRatio: clampPrimaryRatio(next.primaryRatio, def.primaryRatio),
      swapped: allowSF && Boolean(next.swapped),
      floating: allowSF && Boolean(next.floating),
      detailCollapsed: allowSF && Boolean(next.detailCollapsed),
    });
    if (
      Math.abs(prev.primaryRatio - clean.primaryRatio) < 0.001 &&
      prev.swapped === clean.swapped &&
      prev.floating === clean.floating &&
      prev.detailCollapsed === clean.detailCollapsed
    ) {
      return;
    }
    splitLayouts.value = Object.freeze({ ...splitLayouts.peek(), [page.id]: clean });
    writeStoredSplitLayout(page, clean);
    if (undoOpts) {
      dispatcher.undoStack.push(
        {
          id: `wb-layout-${++undoSeq}`,
          commandId: 'workbench.layout',
          label: undoOpts.label,
          timestamp: Date.now(),
          source: 'omnibox',
          undo: () => {
            splitLayouts.value = Object.freeze({ ...splitLayouts.peek(), [page.id]: prev });
            writeStoredSplitLayout(page, prev);
          },
          redo: () => {
            splitLayouts.value = Object.freeze({ ...splitLayouts.peek(), [page.id]: clean });
            writeStoredSplitLayout(page, clean);
          },
        },
        undoOpts.coalesceKey ? { coalesceKey: undoOpts.coalesceKey, coalesceWindowMs: 400 } : undefined,
      );
    }
  };
  const resolveActiveSplitPage = (requireSwapFloat = false): WorkbenchPageDescriptor | undefined => {
    const reg = pageRegistry.peek();
    const cur = reg.byId.get(params.peek().view);
    if (cur?.layout === 'split' && (!requireSwapFloat || cur.split?.allowSwapFloat)) return cur;
    return reg.pages.find((pg) => pg.layout === 'split' && (!requireSwapFloat || pg.split?.allowSwapFloat));
  };
  function ensureSplitUncollapsed(pageId: string): void {
    const pg = pageRegistry.peek().byId.get(pageId);
    if (!pg || pg.layout !== 'split') return;
    const cur = getSplitLayout(pg, false);
    if (cur.detailCollapsed) applySplitLayout(pg, { ...cur, detailCollapsed: false });
  }

  const peekEdgeBtn = doc.createElement('button');
  peekEdgeBtn.type = 'button';
  peekEdgeBtn.className = 'imp-wb-peek-edge';
  peekEdgeBtn.dataset['part'] = 'peek-edge';
  peekEdgeBtn.setAttribute('aria-label', 'Restore collapsed detail pane');
  peekEdgeBtn.title = 'Restore detail pane';
  peekEdgeBtn.hidden = true;
  peekEdgeBtn.addEventListener('click', () => {
    const pg = pageRegistry.peek().byId.get(params.peek().view);
    if (!pg || pg.layout !== 'split') return;
    applySplitLayout(pg, { ...getSplitLayout(pg, false), detailCollapsed: false }, { label: 'Restore detail pane' });
  }, { signal: ac.signal });

  const attachMobileEdgeSwipeBack = (
    pane: HTMLElement,
    sig: AbortSignal,
    isActive: () => boolean,
  ): void => {
    let swipeStart: { readonly x: number; readonly y: number; readonly id: number } | null = null;
    pane.addEventListener('pointerdown', (ev: PointerEvent) => {
      if (!isActive()) return;
      if (ev.pointerType && !ev.isPrimary) return;
      if (isInHorizontalScroller(pane, ev.target)) return;
      const rect = pane.getBoundingClientRect();
      if (ev.clientX - rect.left <= 28) {
        swipeStart = { x: ev.clientX, y: ev.clientY, id: ev.pointerId };
      }
    }, { signal: sig, passive: true });
    pane.addEventListener('pointerup', (ev: PointerEvent) => {
      if (!swipeStart || swipeStart.id !== ev.pointerId) return;
      const dx = ev.clientX - swipeStart.x;
      const dy = Math.abs(ev.clientY - swipeStart.y);
      swipeStart = null;
      if (dx >= 56 && dy <= 48 && isActive()) {
        goBack();
      }
    }, { signal: sig, passive: true });
    pane.addEventListener('pointercancel', (ev: PointerEvent) => {
      if (swipeStart && swipeStart.id === ev.pointerId) swipeStart = null;
    }, { signal: sig, passive: true });
  };

  const pageDomKey = (pg: WorkbenchPageDescriptor): string =>
    [
      pg.id,
      pg.plugin,
      pg.mode,
      pg.layout,
      pg.widget ?? '',
      pg.detailWidget ?? '',
      pg.frameUrl ?? '',
      pg.detailFrameUrl ?? '',
      pg.detailParam ?? '',
      pg.split ? `${pg.split.ratios[0]}:${pg.split.minSizesPx[0]}:${pg.split.minSizesPx[1]}:${pg.split.allowSwapFloat}` : '',
    ].join('|');

  const pageDescriptorKey = (pg: WorkbenchPageDescriptor): string =>
    JSON.stringify([
      pg.plugin,
      pg.builtin !== false,
      isPluginOmniboxEnabled(pg),
      serializeWorkbenchPageForCache(pg),
    ]);

  const pageSplitCfg = (pg: WorkbenchPageDescriptor) => pg.split ?? {
    ratios: [0.64, 0.36] as const,
    minSizesPx: [360, 300] as const,
    persistKey: `${pg.id}.split`,
    allowSwapFloat: false,
    drawerBelowPx: DRAWER_BREAKPOINT_PX,
    stackBelowPx: MOBILE_BREAKPOINT_PX,
  };
  const createPageDomEntry = (pg: WorkbenchPageDescriptor): PageDomEntry => {
    const pac = new AbortController();
    const primSlotId = pg.mode === 'frame' ? `frame:${pg.id}:primary` : (pg.widget ?? `page:${pg.id}`);
    if (pg.layout === 'split') {
      const sp = pageSplitCfg(pg);
      const split = doc.createElement('imp-split') as ImpSplit;
      split.id = pg.id;
      split.className = 'imp-wb-page-split';
      split.dataset['wbView'] = pg.id;
      split.dataset['wbPlugin'] = pg.plugin;
      split.orientation = 'horizontal';
      split.setAttribute('sizes', `${sp.ratios[0]} ${sp.ratios[1]}`);
      split.setAttribute('min-px', `${sp.minSizesPx[0]} ${sp.minSizesPx[1]}`);
      split.collapsible = [false, true];
      split.setAttribute('collapsed', '1');
      split.hidden = true;
      setPaneInactive(split, true);

      const primaryPane = doc.createElement('imp-pane') as ImpPane;
      primaryPane.id = pagePrimaryPaneId(pg);
      primaryPane.dataset['pageRole'] = 'primary';
      primaryPane.setAttribute('widget', primSlotId);
      primaryPane.chrome = 'none';
      const primarySlot = doc.createElement('div');
      primarySlot.className = 'imp-wb-slot';
      primarySlot.dataset['widgetSlot'] = primSlotId;
      primaryPane.append(primarySlot);

      const detSlotId = pg.mode === 'frame' ? `frame:${pg.id}:detail` : (pg.detailWidget ?? `page:${pg.id}:detail`);
      const detailPane = doc.createElement('imp-pane') as ImpPane;
      detailPane.id = pageDetailPaneId(pg);
      detailPane.dataset['pageRole'] = 'detail';
      detailPane.dataset['slideSide'] = 'end';
      detailPane.setAttribute('widget', detSlotId);
      detailPane.chrome = 'none';
      detailPane.hidden = true;
      detailPane.inert = true;
      detailPane.dataset['detailHidden'] = 'true';
      detailPane.dataset['paneInactive'] = 'true';
      const detailSlot = doc.createElement('div');
      detailSlot.className = 'imp-wb-slot';
      detailSlot.dataset['widgetSlot'] = detSlotId;
      detailPane.append(detailSlot);

      split.append(primaryPane, detailPane);
      split.addEventListener('imp-change', (ev: Event) => {
        if (ev.target !== split || applyingLayoutAttr || !isSplitDetailOpen(pg, params.peek())) return;
        if (!sp.allowSwapFloat && viewportWidth.peek() < sp.drawerBelowPx) return;
        const detail = (ev as CustomEvent<{ sizes?: readonly number[]; collapsed?: readonly (boolean | number)[] }>).detail;
        if (!detail) return;
        const cur = getSplitLayout(pg, false);
        const detIdx = cur.swapped ? 0 : 1;
        const primIdx = cur.swapped ? 1 : 0;
        const nextCollapsed = isSplitPaneCollapsed(detail.collapsed, detIdx);
        if (nextCollapsed && !sp.allowSwapFloat) {
          closeSplitDetail(pg);
          return;
        }
        let rawPrim = cur.primaryRatio;
        if (Array.isArray(detail.sizes) && typeof detail.sizes[primIdx] === 'number') {
          const s0 = detail.sizes[primIdx]!;
          const s1 = typeof detail.sizes[detIdx] === 'number' ? detail.sizes[detIdx]! : Number.NaN;
          rawPrim = Number.isFinite(s1) && s0 >= 0 && s1 >= 0 && s0 + s1 > 0 ? s0 / (s0 + s1) : s0;
        }
        const nextRatio = nextCollapsed ? cur.primaryRatio : clampPrimaryRatio(rawPrim, sp.ratios[0]);
        applySplitLayout(
          pg,
          { ...cur, primaryRatio: nextRatio, detailCollapsed: nextCollapsed },
          {
            label: nextCollapsed !== cur.detailCollapsed ? `Toggle ${pg.detailTitle || 'detail'} collapse` : `Resize ${pg.title} split`,
            ...(nextCollapsed === cur.detailCollapsed ? { coalesceKey: `wb.split.resize.${pg.id}` } : {}),
          },
        );
      }, { signal: pac.signal });

      attachMobileEdgeSwipeBack(
        detailPane,
        pac.signal,
        () => viewportWidth.peek() < sp.stackBelowPx && params.peek().view === pg.id && isSplitDetailOpen(pg, params.peek()),
      );

      return {
        key: pageDomKey(pg),
        page: pg,
        container: split,
        primaryPane,
        primarySlot,
        detailPane,
        detailSlot,
        abort: pac,
        lastActive: false,
        lastTier: '',
        lastFeedHidden: true,
        lastDetailHidden: true,
        lastDesktopSplit: false,
        lastSwapped: false,
        lastOpenSplitWidth: 0,
        lastVisibleFeedKey: null,
        lastHiddenFeedKey: null,
        savedPrimaryScrollTop: null,
        savedDetailScrollTop: null,
        savedDetailValue: '',
        detailScrollCaptured: false,
      };
    }

    const pane = doc.createElement('imp-pane') as ImpPane;
    pane.id = pagePrimaryPaneId(pg);
    pane.className = 'imp-wb-page-pane';
    pane.dataset['wbView'] = pg.id;
    pane.dataset['wbPlugin'] = pg.plugin;
    pane.setAttribute('widget', primSlotId);
    pane.chrome = 'none';
    pane.hidden = true;
    setPaneInactive(pane, true);
    const slot = doc.createElement('div');
    slot.className = 'imp-wb-slot';
    slot.dataset['widgetSlot'] = primSlotId;
    pane.append(slot);
    return {
      key: pageDomKey(pg),
      page: pg,
      container: pane,
      primaryPane: pane,
      primarySlot: slot,
      detailPane: null,
      detailSlot: null,
      abort: pac,
      lastActive: false,
      lastTier: '',
      lastFeedHidden: true,
      lastDetailHidden: true,
      lastDesktopSplit: false,
      lastSwapped: false,
      lastOpenSplitWidth: 0,
      lastVisibleFeedKey: null,
      lastHiddenFeedKey: null,
      savedPrimaryScrollTop: null,
      savedDetailScrollTop: null,
      savedDetailValue: '',
      detailScrollCaptured: false,
    };
  };

  const ensureHeadlessDom = (hs: HeadlessStageState): NonNullable<typeof headlessDom> => {
    if (!headlessDom) {
      const split = doc.createElement('imp-split') as ImpSplit;
      split.className = 'imp-wb-page-split';
      split.dataset['wbHeadlessStage'] = 'true';
      split.orientation = 'horizontal';
      split.setAttribute('sizes', '0.64 0.36');
      split.setAttribute('min-px', '360 300');
      split.collapsible = [false, true];
      split.setAttribute('collapsed', '1');

      const primaryPane = doc.createElement('imp-pane') as ImpPane;
      primaryPane.dataset['pageRole'] = 'primary';
      primaryPane.chrome = 'none';
      const primarySlot = doc.createElement('div');
      primarySlot.className = 'imp-wb-slot';
      primaryPane.append(primarySlot);

      const detailPane = doc.createElement('imp-pane') as ImpPane;
      detailPane.dataset['pageRole'] = 'detail';
      detailPane.dataset['slideSide'] = 'end';
      detailPane.chrome = 'none';
      detailPane.hidden = true;
      detailPane.inert = true;
      detailPane.dataset['detailHidden'] = 'true';
      detailPane.dataset['paneInactive'] = 'true';
      const detailSlot = doc.createElement('div');
      detailSlot.className = 'imp-wb-slot';
      detailPane.append(detailSlot);

      split.append(primaryPane, detailPane);
      attachMobileEdgeSwipeBack(
        detailPane,
        ac.signal,
        () => viewportWidth.peek() < MOBILE_BREAKPOINT_PX && Boolean(params.peek()['thread']),
      );
      viewsEl.insertBefore(split, peekEdgeBtn);
      headlessDom = { split, primaryPane, primarySlot, detailPane, detailSlot };
    }
    headlessDom.primaryPane.setAttribute('widget', hs.primaryWidget);
    headlessDom.primarySlot.dataset['widgetSlot'] = hs.primaryWidget;
    if (hs.detailWidget) {
      headlessDom.detailPane.setAttribute('widget', hs.detailWidget);
      headlessDom.detailSlot.dataset['widgetSlot'] = hs.detailWidget;
    }
    return headlessDom;
  };

  const resolveTaskApprovalPage = (): WorkbenchPageDescriptor | undefined => {
    const reg = pageRegistry.peek();
    return reg.pages.find((pg) => pg.detailParam === 'task')
      ?? reg.pages.find((pg) => pg.nav !== 'none' && pg.params.includes('task'));
  };

  const approvalsEnabled = liveSync || typeof options.backend?.fetchPendingApprovals === 'function';
  const approvalsPlaceholder = doc.createElement('aside');
  approvalsPlaceholder.id = 'imp-wb-approval';
  approvalsPlaceholder.className = 'imp-wb-approval';
  approvalsPlaceholder.hidden = true;
  const approvalsItemsSig = signal<readonly ToolAccessApprovalItem[]>(Object.freeze([]));
  const approvalsActiveIdSig = signal<string | null>(null);
  let approvalsReal: WorkbenchApprovalsController | null = null;
  let approvalsLoadP: Promise<WorkbenchApprovalsController | null> | null = null;
  let approvalsDisposed = false;
  let stopApprovalsBridge: (() => void) | null = null;
  const approvalsPendingOps: Array<(ctrl: WorkbenchApprovalsController) => void> = [];

  const getApprovalsStoreId = () => shouldShowSpaceFilter(spacesSignal.peek(), linkedWorkbenchesSignal.peek())
    ? (activeSpaceId.peek() || 'all')
    : (state.sync.peek().storeId || storeId);
  const ensureApprovalsController = (): Promise<WorkbenchApprovalsController | null> => {
    if (approvalsReal) return Promise.resolve(approvalsReal);
    if (approvalsDisposed || ac.signal.aborted) return Promise.resolve(null);
    return (approvalsLoadP ??= loadApprovalsModule().then(
      (mod) => {
        if (approvalsDisposed || ac.signal.aborted) return null;
        if (!approvalsReal) {
          const real = mod.createWorkbenchApprovals({
            doc,
            signal: ac.signal,
            enabled: approvalsEnabled,
            getStoreId: getApprovalsStoreId,
            getSpaceMeta: (sid) => {
              const hit = spacesSignal.peek().find((s) => s.id === sid);
              return hit
                ? { displayName: hit.displayName, isShared: hit.isShared, ...(hit.storeUid ? { storeUid: hit.storeUid } : {}) }
                : undefined;
            },
            isFilteredToSpace: (sid) => activeSpaceId.peek() === sid,
            isOffline: isClientOffline,
            shouldRefreshOnVisible: () => !hasChromeSummary || (lastChromeApprovals ?? 0) > 0,
            canOpenTask: () => {
              const pg = resolveTaskApprovalPage();
              return Boolean(pg && !disabledPlugins.peek().includes(pg.plugin));
            },
            onOpenTask: (taskId) => {
              const pg = resolveTaskApprovalPage();
              if (pg) navigateView(pg.id, { task: taskId }, { history: 'push' });
            },
            fetchPending: (req) => (backend.fetchPendingApprovals ?? httpBackend.fetchPendingApprovals!)(req),
            respond: (input) => (backend.respondApproval ?? httpBackend.respondApproval!)(input),
          });
          approvalsReal = real;
          if (approvalsPlaceholder.parentNode === viewsEl) viewsEl.insertBefore(real.element, approvalsPlaceholder);
          else viewsEl.appendChild(real.element);
          approvalsPlaceholder.remove();
          stopApprovalsBridge = effect(() => {
            approvalsItemsSig.value = real.items.value;
            approvalsActiveIdSig.value = real.activeId.value;
          }, { lane: 'P0' });
          for (const fn of approvalsPendingOps.splice(0)) fn(real);
        }
        return approvalsReal;
      },
      (err: unknown) => {
        approvalsLoadP = null;
        pushError(`approvals: ${err instanceof Error ? err.message : String(err)}`);
        return null;
      },
    ));
  };

  approvals = {
    get element() { return approvalsReal?.element ?? approvalsPlaceholder; },
    items: approvalsItemsSig,
    activeId: approvalsActiveIdSig,
    async refresh(opts?: ApprovalRefreshOptions) {
      if (approvalsDisposed || !approvalsEnabled || ac.signal.aborted) return;
      if (!approvalsReal && !approvalsLoadP && dsBinding && !options.backend?.fetchPendingApprovals && !isClientOffline()) {
        const probe = await httpBackend.fetchPendingApprovals!({ storeId: getApprovalsStoreId(), signal: ac.signal }).catch(() => null);
        if (approvalsDisposed || ac.signal.aborted || (!probe?.items.length && !approvalsReal && !approvalsLoadP)) return;
      }
      const real = approvalsReal ?? await ensureApprovalsController();
      if (real && !approvalsDisposed) await real.refresh(opts);
    },
    handleEvent(kind: string, target?: string, payload?: Readonly<Record<string, unknown>>) {
      if (approvalsDisposed) return;
      if (approvalsReal) { approvalsReal.handleEvent(kind, target, payload); return; }
      approvalsPendingOps.push((r) => r.handleEvent(kind, target, payload));
      void ensureApprovalsController();
    },
    handleNode(node: ApprovalNodeHint) {
      if (approvalsDisposed || !node.id) return;
      if (approvalsReal) { approvalsReal.handleNode(node); return; }
      const rawK = node.body
        ? (typeof node.body['inbox_kind'] === 'string' && node.body['inbox_kind'].trim())
          || (typeof node.body['kind'] === 'string' && node.body['kind'].trim())
          || ''
        : '';
      const bk = rawK.toLowerCase();
      if (!approvalsLoadP && (!node.tags.includes('inbox') || node.deleted || (bk && bk !== 'tool_access_request'))) return;
      approvalsPendingOps.push((r) => r.handleNode(node));
      void ensureApprovalsController();
    },
    handleNodeDeleted(id: string) {
      if (approvalsDisposed || !id) return;
      if (approvalsReal) approvalsReal.handleNodeDeleted(id);
      else if (approvalsLoadP) approvalsPendingOps.push((r) => r.handleNodeDeleted(id));
    },
    reset() {
      if (approvalsDisposed) return;
      if (approvalsReal) { approvalsReal.reset(); return; }
      approvalsPendingOps.length = 0;
      if (approvalsLoadP) approvalsPendingOps.push((r) => r.reset());
    },
    syncTaskLink: () => { approvalsReal?.syncTaskLink(); },
    step: (d: -1 | 1) => { approvalsReal?.step(d); },
    submit: (d: ApprovalDecision, t?: string) => (approvalsReal ? approvalsReal.submit(d, t) : Promise.resolve()),
    dispose() {
      if (approvalsDisposed) return;
      approvalsDisposed = true;
      approvalsPendingOps.length = 0;
      stopApprovalsBridge?.();
      stopApprovalsBridge = null;
      approvalsReal?.dispose();
      approvalsReal = null;
      approvalsPlaceholder.remove();
    },
  };
  if (typeof doc.addEventListener === 'function') {
    doc.addEventListener(WORKBENCH_TOOL_ACCESS_EVENT, (ev: Event) => {
      if (approvalsDisposed || approvalsReal) return;
      const detail = (ev as CustomEvent<ToolAccessSyncEventDetail | undefined>).detail;
      if (!detail || detail.source === 'workbench') return;
      const curSid = state.sync.peek().storeId || storeId;
      if (detail.storeId && detail.storeId !== curSid) return;
      if (detail.kind === 'resolved' && detail.id && !approvalsLoadP) return;
      void approvals?.refresh({
        invalidate: true,
        ...(detail.kind === 'requested' && detail.id ? { expectedId: detail.id } : {}),
      });
    }, { signal: ac.signal });
    if (approvalsEnabled) {
      doc.addEventListener('visibilitychange', () => {
        if (approvalsDisposed || approvalsReal) return;
        if (doc.visibilityState === 'visible' && (!hasChromeSummary || (lastChromeApprovals ?? 0) > 0)) {
          void approvals?.refresh();
        }
      }, { signal: ac.signal });
    }
  }
  stopApprovalsLink = effect(() => {
    void disabledPlugins.value;
    void pageRegistry.value;
    const s = state.sync.value;
    if (s.authRequired === true || (s.phase as string) === 'paused_auth') {
      pfExpire();
      resetChromeSummary();
      approvals?.reset();
    }
    approvals?.syncTaskLink();
  }, { lane: 'P0' });

  viewsEl.append(peekEdgeBtn, settingsPane, approvals.element);

  const bottombarPane = doc.createElement('imp-pane') as ImpPane;
  bottombarPane.id = 'pane-bottombar';
  bottombarPane.setAttribute('slot', 'bottombar');
  bottombarPane.dataset['slot'] = 'bottombar';
  bottombarPane.setAttribute('widget', 'workbench.bottombar');
  bottombarPane.chrome = 'none';

  shell.append(topbarPane, railPane, viewsEl, bottombarPane);
  root.replaceChildren(shell, confirmGate);

  const uiAssetBase = resolveUiAssetBase(doc, client.baseUrl);
  const feedbackOpenSig = signal(false);
  const feedbackOpeningSig = signal(false);
  const feedbackLastCaptureSig = signal<CapturedViewport | null>(null);
  const countQueuedFeedback = (): number =>
    state.outbox.peek().filter((e) => e.action?.kind === ACTION_FEEDBACK_SUBMIT && e.status !== 'acked').length;
  const feedbackQueuedCountSig = signal(countQueuedFeedback());
  let feedbackCtrl: WorkbenchFeedbackController | null = null;
  let feedbackCtrlPromise: Promise<WorkbenchFeedbackController | null> | null = null;
  let stopFeedbackSync: (() => void) | null = null;
  const stopLazyFeedbackCount = effect(() => {
    if (!feedbackCtrl) feedbackQueuedCountSig.value = countQueuedFeedback();
  });
  const instantiateFeedbackController = (mod: LazyFeedbackModule): WorkbenchFeedbackController | null => {
    if (feedbackCtrl) return feedbackCtrl;
    if (ac.signal.aborted || signedOut) return null;
    const ctrl = mod.createWorkbenchFeedback({
      doc,
      annotatorCssUrl: resolveAnnotatorCssUrl(doc, options.annotatorCssUrl, uiAssetBase),
      isAnnotatorBundleStale: () =>
        (Boolean(initialManifestHash) && Boolean(latestAssetManifestHash) && latestAssetManifestHash !== initialManifestHash) ||
        (hasExplicitLoadedBuildId && uiVersion !== loadedUiBuildId) ||
        updateAvailableBuildId.peek() !== null,
      resolveAssetManifestHash: async (force) => {
        if (!force && latestAssetManifestHash && latestManifestBuildId === uiVersion && uiVersion !== loadedUiBuildId) {
          return latestAssetManifestHash;
        }
        const info = await fetchServerVersion(4_000);
        return info?.assetManifestHash ?? null;
      },
      onError: (msg) => {
        pushError(msg);
        if (msg.startsWith('feedback annotator load failed:')) {
          void iosWarmer?.reportNeedsRewarm('missing_asset');
        }
      },
      getUiVersion: () => (hasExplicitLoadedBuildId ? loadedUiBuildId : uiVersion),
      enabled: feedbackEnabled,
      defaultIncludeScreenshot: feedbackIncludeShot,
      getSnapshotMeta: () => {
        const p = params.peek();
        const pg = pageRegistry.peek().byId.get(p.view);
        const detailKey = getActiveDetailParam(p);
        const detailId = detailKey ? (p[detailKey] ?? '') : (p['thread'] ?? '');
        const focusedPane = pg
          ? (isSplitDetailOpen(pg, p) ? pageDetailPaneId(pg) : pagePrimaryPaneId(pg))
          : p.view;
        return {
          url: urlDriver.href(),
          view: p.view,
          threadId: detailId,
          focusedPane,
          viewportMode: viewportMode.peek(),
          syncPhase: syncPhase.peek(),
          lastSeq: lastSeq.peek(),
          pendingCount: state.sync.peek().visiblePendingCount ?? state.sync.peek().pendingCount,
        };
      },
      getRecentErrors: () => recentErrors,
      submit: (req, sig) => backend.submitFeedback(req, sig),
      state,
      offlineCache: activeOfflineCache,
      openSettings: () => navigateView(SETTINGS_PAGE_ID, { q: 'feedback' }),
      signal: ac.signal,
    });
    feedbackCtrl = ctrl;
    stopFeedbackSync = effect(() => {
      feedbackOpenSig.value = ctrl.open.value;
      feedbackOpeningSig.value = ctrl.opening.value;
      feedbackQueuedCountSig.value = ctrl.queuedCount.value;
      feedbackLastCaptureSig.value = ctrl.lastCapture.value;
    }, { lane: 'P0' });
    return ctrl;
  };
  const ensureFeedbackController = (): Promise<WorkbenchFeedbackController | null> => {
    void prefetch.consume('feedback');
    if (feedbackCtrl) return Promise.resolve(feedbackCtrl);
    if (ac.signal.aborted || signedOut) return Promise.resolve(null);
    if (loadedFeedbackModule) return Promise.resolve(instantiateFeedbackController(loadedFeedbackModule));
    if (feedbackCtrlPromise) return feedbackCtrlPromise;
    const pending = loadFeedbackModule().then(
      (mod) => {
        if (feedbackCtrlPromise === pending) feedbackCtrlPromise = null;
        return instantiateFeedbackController(mod);
      },
      (err: unknown) => {
        if (feedbackCtrlPromise === pending) feedbackCtrlPromise = null;
        if (!ac.signal.aborted) {
          pushError(`feedback: ${errStr(err)}`);
        }
        return null;
      },
    );
    feedbackCtrlPromise = pending;
    return pending;
  };
  let lazyFeedbackExec: OutboxActionExecutor | null = null;
  state.registerActionExecutor(ACTION_FEEDBACK_SUBMIT, async (entry, ctx) => {
    const mod = await loadFeedbackModule();
    lazyFeedbackExec ??= mod.createFeedbackSubmitExecutor({
      submit: (payload, sig) => backend.submitFeedback(payload, sig),
      getLastSeq: () => state.sync.peek().lastSeq,
      onCommitted: (_clientOpId, outcome) => {
        if (ac.signal.aborted) return;
        toast({
          title: `Feedback submitted \u00b7 ${outcome.id}`,
          tone: 'ok',
          durationMs: 4000,
          document: doc,
        });
      },
      onFailed: (_clientOpId, message) => {
        if (ac.signal.aborted) return;
        toast({
          title: 'Feedback failed to send',
          message,
          tone: 'danger',
          durationMs: 8000,
          document: doc,
        });
      },
    });
    return lazyFeedbackExec(entry, ctx);
  });
  const feedback: WorkbenchFeedbackController = {
    open: feedbackOpenSig,
    opening: feedbackOpeningSig,
    queuedCount: feedbackQueuedCountSig,
    lastCapture: feedbackLastCaptureSig,
    async openDialog(trigger?: HTMLElement | null): Promise<boolean> {
      if (ac.signal.aborted || signedOut) return false;
      if (!feedbackEnabled.peek()) {
        toast({
          title: 'Feedback disabled',
          tone: 'neutral',
          durationMs: 4000,
          action: { label: 'Open Settings', onAction: () => navigateView(SETTINGS_PAGE_ID, { q: 'feedback' }) },
          document: doc,
        });
        return false;
      }
      if (!feedbackCtrl && loadedFeedbackModule) instantiateFeedbackController(loadedFeedbackModule);
      if (feedbackCtrl) return feedbackCtrl.openDialog(trigger);
      const ctrl = await ensureFeedbackController();
      return ctrl ? ctrl.openDialog(trigger) : false;
    },
    async flushQueue(): Promise<void> {
      if (feedbackCtrl) {
        await feedbackCtrl.flushQueue();
        return;
      }
      if (countQueuedFeedback() === 0) return;
      state.retryNow();
    },
    async restoreFromOutbox(entry: OutboxEntry, restoreOpts?: { readonly open?: boolean }): Promise<boolean> {
      const ctrl = await ensureFeedbackController();
      return ctrl ? ctrl.restoreFromOutbox(entry, restoreOpts) : false;
    },
    async clearDraft(): Promise<void> {
      if (feedbackCtrl) {
        await feedbackCtrl.clearDraft();
        return;
      }
      const raw = await activeOfflineCache.getDraft<JsonObject>(FEEDBACK_DRAFT_KEY).catch(() => null);
      await activeOfflineCache.deleteDraft(FEEDBACK_DRAFT_KEY).catch(() => undefined);
      if (isRecord(raw)) {
        const pin = `draft:${FEEDBACK_DRAFT_KEY}`;
        const cap = raw['capture'];
        if (isRecord(cap) && typeof cap['blobId'] === 'string') {
          await activeOfflineCache.releaseBlobPin(cap['blobId'], pin).catch(() => undefined);
        }
        if (Array.isArray(raw['extraImages'])) {
          for (const ex of raw['extraImages']) {
            if (isRecord(ex) && typeof ex['blobId'] === 'string') {
              await activeOfflineCache.releaseBlobPin(ex['blobId'], pin).catch(() => undefined);
            }
          }
        }
      }
    },
  };
  ac.signal.addEventListener('abort', () => {
    stopLazyFeedbackCount();
    stopFeedbackSync?.();
    stopFeedbackSync = null;
    feedbackCtrl = null;
    feedbackCtrlPromise = null;
  }, { once: true });

  const feedbackChordLabel = computed<string>(() => {
    const c = openFeedbackChord.value;
    return c ? formatChord(c, platform) : '';
  });
  const pageChords = computed<ReadonlyMap<string, WorkbenchPageChordHint>>(() => {
    const pinned = resolvedNav.value.pinned;
    const chords = viewSlotChords.value;
    const out = new Map<string, WorkbenchPageChordHint>();
    const limit = Math.min(pinned.length, chords.length);
    for (let i = 0; i < limit; i++) {
      const chord = chords[i]!;
      if (!chord) continue;
      out.set(pinned[i]!.id, Object.freeze({
        chord,
        label: formatChord(chord, platform),
        aria: formatAriaKeyShortcut(chord, platform),
      }));
    }
    const sc = openSettingsChord.value;
    if (sc) {
      out.set(SETTINGS_PAGE_ID, Object.freeze({
        chord: sc,
        label: formatChord(sc, platform),
        aria: formatAriaKeyShortcut(sc, platform),
      }));
    } else {
      out.delete(SETTINGS_PAGE_ID);
    }
    return out;
  });

  viewsEl.addEventListener(
    'imp-workbench-detail',
    (ev) => {
      const raw = (ev as CustomEvent<unknown>).detail;
      if (!isRecord(raw) || typeof raw['view'] !== 'string' || !isValidPageId(raw['view'])) return;
      const targetView = raw['view'];
      const rawSegs = Array.isArray(raw['segments']) ? raw['segments'] : [];
      const segments: WorkbenchDetailBreadcrumbSegment[] = [];
      for (const item of rawSegs) {
        if (!isRecord(item)) continue;
        const label = optTrimStr(item, 'label');
        if (!label) continue;
        const title = optStr(item['title']);
        const meta = optStr(item['meta']);
        const badge = typeof item['badge'] === 'number' && Number.isFinite(item['badge']) && item['badge'] >= 1
          ? Math.floor(item['badge'])
          : undefined;
        const badgeIcon = optStr(item['badgeIcon']);
        const rawMentionBadge = typeof item['mentionBadge'] === 'number'
          && Number.isFinite(item['mentionBadge'])
          && item['mentionBadge'] >= 1
          ? Math.floor(item['mentionBadge'])
          : undefined;
        const mentionBadge = rawMentionBadge !== undefined
          ? (badge !== undefined ? Math.min(badge, rawMentionBadge) : rawMentionBadge)
          : undefined;
        const waitingBadge = optFloorInt(item['waitingBadge']);
        const patch = isRecord(item['patch']) ? (item['patch'] as Partial<WorkbenchParams>) : undefined;
        const badgeAction = parseBreadcrumbBadgeAction(item['badgeAction']);
        const mentionBadgeAction = parseBreadcrumbBadgeAction(item['mentionBadgeAction']);
        const waitingBadgeAction = parseBreadcrumbBadgeAction(item['waitingBadgeAction']);
        const action = parseWorkbenchViewAction(item['action']) ?? undefined;
        segments.push({
          label,
          ...(title ? { title } : {}),
          ...(meta ? { meta } : {}),
          ...(badge !== undefined ? { badge } : {}),
          ...(badgeIcon !== undefined ? { badgeIcon } : {}),
          ...(mentionBadge !== undefined ? { mentionBadge } : {}),
          ...(waitingBadge !== undefined ? { waitingBadge } : {}),
          ...(badgeAction ? { badgeAction } : {}),
          ...(mentionBadgeAction ? { mentionBadgeAction } : {}),
          ...(waitingBadgeAction ? { waitingBadgeAction } : {}),
          ...(patch ? { patch } : {}),
          ...(action ? { action } : {}),
        });
      }
      const keys = Array.isArray(raw['keys'])
        ? raw['keys'].filter((k): k is string => typeof k === 'string' && k.trim().length > 0)
        : undefined;
      const model = typeof raw['model'] === 'string' ? raw['model'].trim() : undefined;
      const nextEntry: WorkbenchDetailBreadcrumbEventDetail = Object.freeze({
        view: targetView,
        ...(keys ? { keys: Object.freeze(keys) } : {}),
        ...(model !== undefined ? { model } : {}),
        segments: Object.freeze(segments),
      });
      const prev = detailBreadcrumbOverrides.peek()[targetView];
      const sameActions = Boolean(
        prev
        && prev.segments.length === segments.length
        && segments.every((s, i) => {
          const ps = prev.segments[i]!;
          return (s.action ? sameViewAction(ps.action, s.action) : !ps.action)
            && sameBadgeAction(ps.badgeAction, s.badgeAction)
            && sameBadgeAction(ps.mentionBadgeAction, s.mentionBadgeAction)
            && sameBadgeAction(ps.waitingBadgeAction, s.waitingBadgeAction);
        }),
      );
      if (sameActions && JSON.stringify(prev) === JSON.stringify(nextEntry)) return;
      detailBreadcrumbOverrides.value = {
        ...detailBreadcrumbOverrides.peek(),
        [targetView]: nextEntry,
      };
    },
    { signal: ac.signal },
  );

  const createScopedSignalMap = <K>(onExpired: (key: K) => void) => {
    const regs = new Map<K, { readonly signal: AbortSignal; readonly onAbort: () => void }>();
    const clear = (key: K): void => {
      const prev = regs.get(key);
      if (!prev) return;
      prev.signal.removeEventListener('abort', prev.onAbort);
      regs.delete(key);
    };
    const bind = (key: K, regSignal?: AbortSignal): void => {
      if (regs.get(key)?.signal === regSignal) return;
      clear(key);
      if (!regSignal) return;
      const onAbort = (): void => {
        if (regs.get(key)?.signal !== regSignal) return;
        onExpired(key);
      };
      regs.set(key, { signal: regSignal, onAbort });
      regSignal.addEventListener('abort', onAbort, { once: true });
    };
    const canClear = (key: K, regSignal?: AbortSignal): boolean => {
      const bound = regs.get(key)?.signal;
      return !regSignal || !bound || bound === regSignal;
    };
    const clearAll = (): void => {
      for (const k of [...regs.keys()]) clear(k);
    };
    ac.signal.addEventListener('abort', clearAll, { once: true });
    return { clear, clearAll, bind, canClear };
  };

  const viewActionRegs = createScopedSignalMap<WorkbenchViewId>((v) => setViewAction(v, null));
  const setViewAction = (targetView: WorkbenchViewId, next: BreadcrumbAction | null, regSignal?: AbortSignal): void => {
    if (next && regSignal?.aborted) return;
    const curMap = viewActions.peek();
    const prev = curMap[targetView];
    if (!next) {
      if (!viewActionRegs.canClear(targetView, regSignal)) return;
      viewActionRegs.clear(targetView);
      if (!prev) return;
      const copy = { ...curMap };
      delete copy[targetView];
      viewActions.value = copy;
      return;
    }
    viewActionRegs.bind(targetView, regSignal);
    if (sameViewAction(prev, next)) return;
    viewActions.value = { ...curMap, [targetView]: next };
  };

  viewsEl.addEventListener(
    WORKBENCH_VIEW_ACTION_EVENT,
    (ev) => {
      const raw = (ev as CustomEvent<unknown>).detail;
      if (!isRecord(raw) || typeof raw['view'] !== 'string' || !isValidPageId(raw['view'])) return;
      const targetView = raw['view'];
      const rawAction = raw['action'];
      const regSignal = raw['signal'] instanceof AbortSignal ? raw['signal'] : undefined;
      if (rawAction === null || rawAction === undefined) {
        setViewAction(targetView, null, regSignal);
        return;
      }
      const parsed = parseWorkbenchViewAction(rawAction);
      if (!parsed) return;
      setViewAction(targetView, parsed, regSignal);
    },
    { signal: ac.signal },
  );

  const viewToolbarRegs = createScopedSignalMap<WorkbenchViewId>((v) => setViewToolbar(v, null));
  const setViewToolbar = (targetView: WorkbenchViewId, next: WorkbenchViewToolbar | null, regSignal?: AbortSignal): void => {
    const isEmpty = !next || (next.actions.length === 0 && next.tabs === null);
    if (!isEmpty && regSignal?.aborted) return;
    const curMap = viewToolbars.peek();
    const prev = curMap[targetView];
    if (isEmpty) {
      if (!viewToolbarRegs.canClear(targetView, regSignal)) return;
      viewToolbarRegs.clear(targetView);
      if (!prev) return;
      const copy = { ...curMap };
      delete copy[targetView];
      viewToolbars.value = copy;
      return;
    }
    viewToolbarRegs.bind(targetView, regSignal);
    if (sameViewToolbar(prev, next)) return;
    viewToolbars.value = { ...curMap, [targetView]: next };
  };

  viewsEl.addEventListener(
    WORKBENCH_VIEW_ACTIONS_EVENT,
    (ev) => {
      const raw = (ev as CustomEvent<unknown>).detail;
      if (!isRecord(raw) || typeof raw['view'] !== 'string' || !isValidPageId(raw['view'])) return;
      const targetView = raw['view'];
      const regSignal = raw['signal'] instanceof AbortSignal ? raw['signal'] : undefined;
      const parsed = parseWorkbenchViewActions(raw);
      if (!parsed) return;
      setViewToolbar(targetView, parsed, regSignal);
    },
    { signal: ac.signal },
  );

  const activeTaskTarget = signal<{ readonly taskId: string; readonly threadId: string | null; readonly label: string } | null>(null);
  const taskTargetRegs = createScopedSignalMap<number>(() => {
    taskTargetRegs.clear(0);
    activeTaskTarget.value = null;
  });
  viewsEl.addEventListener(
    WORKBENCH_TASK_TARGET_EVENT,
    (ev) => {
      const raw = (ev as CustomEvent<unknown>).detail;
      if (!isRecord(raw)) return;
      const regSignal = raw['signal'] instanceof AbortSignal ? raw['signal'] : undefined;
      const taskId = trimStr(raw['taskId']);
      if (!taskId) {
        if (!taskTargetRegs.canClear(0, regSignal)) return;
        taskTargetRegs.clear(0);
        activeTaskTarget.value = null;
        return;
      }
      if (regSignal?.aborted) return;
      const threadId = trimStr(raw['threadId']) || null;
      const label = trimStr(raw['label']);
      const prev = activeTaskTarget.peek();
      if (!prev || prev.taskId !== taskId || prev.threadId !== threadId || prev.label !== label) {
        activeTaskTarget.value = Object.freeze({ taskId, threadId, label });
      }
      taskTargetRegs.bind(0, regSignal);
    },
    { signal: ac.signal },
  );

  const pageUnreadRegs = createScopedSignalMap<string>((pid) => setPluginPageUnread(pid, null, null, null));
  const setPluginPageUnread = (
    pageId: string,
    next: number | null,
    nextMentions: number | null,
    nextWaiting: number | null,
    regSignal?: AbortSignal,
  ): void => {
    if (next !== null && regSignal?.aborted) return;
    if (next === null) {
      if (!pageUnreadRegs.canClear(pageId, regSignal)) return;
      pageUnreadRegs.clear(pageId);
      const cur = pageUnreadEvents.peek();
      if (!cur.has(pageId)) return;
      const copy = new Map(cur);
      copy.delete(pageId);
      pageUnreadEvents.value = copy;
      return;
    }
    pageUnreadRegs.bind(pageId, regSignal);
    const clampedMentions = Math.min(next, Math.max(0, nextMentions ?? 0));
    const clampedWaiting = Math.max(0, nextWaiting ?? 0);
    const cur = pageUnreadEvents.peek();
    const prev = cur.get(pageId);
    if (prev && prev.count === next && (prev.mentions ?? 0) === clampedMentions && (prev.waiting ?? 0) === clampedWaiting) return;
    const copy = new Map(cur);
    copy.set(pageId, Object.freeze({
      count: next,
      mentions: clampedMentions,
      ...(clampedWaiting > 0 ? { waiting: clampedWaiting } : {}),
    }));
    pageUnreadEvents.value = copy;
  };
  clearLiveUnreadEventsRef = (): void => {
    pageUnreadRegs.clearAll();
    if (pageUnreadEvents.peek().size > 0) pageUnreadEvents.value = new Map();
  };

  const onViewUnread = (ev: Event): void => {
    const raw = (ev as CustomEvent<unknown>).detail;
    if (!isRecord(raw) || typeof raw['view'] !== 'string' || !isValidPageId(raw['view'])) return;
    const parsed = parseWorkbenchViewUnreadCount(raw['count']);
    if (parsed === undefined) return;
    const parsedMentions = parsed === null ? null : (parseWorkbenchViewUnreadCount(raw['mentions']) ?? 0);
    const parsedWaiting = parsed === null ? null : (parseWorkbenchViewUnreadCount(raw['waiting']) ?? 0);
    const regSignal = raw['signal'] instanceof AbortSignal ? raw['signal'] : undefined;
    setPluginPageUnread(raw['view'], parsed, parsedMentions, parsedWaiting, regSignal);
  };
  viewsEl.addEventListener(WORKBENCH_VIEW_UNREAD_EVENT, onViewUnread, { signal: ac.signal });
  doc.addEventListener(
    WORKBENCH_VIEW_UNREAD_EVENT,
    (ev) => { if (ev.target === doc) onViewUnread(ev); },
    { signal: ac.signal },
  );

  const isMobileDetail = computed<boolean>(() => {
    const p = params.value;
    const pg = pageRegistry.value.byId.get(p.view);
    return resolvePageSearchScope({
      page: pg,
      params: p,
      viewportWidth: viewportWidth.value,
    }) === 'detail';
  });
  const isMobileDetailWithDedicatedAction = computed<boolean>(() => {
    const pg = pageRegistry.value.byId.get(params.value.view);
    return Boolean(isMobileDetail.value && pg?.search.enabled && pg.search.detailActionId);
  });
  const isSplitDetailHidden = (pg: WorkbenchPageDescriptor, track = false): boolean => {
    if (pg.layout !== 'split') return true;
    const layout = getSplitLayout(pg, track);
    const drawerBelow = pg.split?.drawerBelowPx ?? DRAWER_BREAKPOINT_PX;
    const w = track ? viewportWidth.value : viewportWidth.peek();
    return w >= drawerBelow && !layout.floating && layout.detailCollapsed;
  };
  const pageSearchRouteKey = computed<string>(() => {
    const p = params.value;
    const pg = pageRegistry.value.byId.get(p.view);
    const detailMode = pg && isSplitDetailOpen(pg, p, pageHooks.value)
      ? (isMobileDetail.value ? 'm' : (isSplitDetailHidden(pg, true) ? 'c' : 'd'))
      : '';
    const parts: string[] = [p.view, detailMode];
    for (const k of pg?.params ?? []) {
      if (k !== 'q' && k !== 'filter') parts.push(`${k}=${p[k] ?? ''}`);
    }
    return parts.join('\0');
  });
  const pageSearchSyncVersion = computed<number>(() => state.sync.value.lastSeq);
  const pageSearchFilterKey = computed<string>(() => {
    const p = params.value;
    const pg = pageRegistry.value.byId.get(p.view);
    const tbKeys = Object.keys(viewToolbars.value).join(',');
    const wCount = Object.keys(widgetRegistry.value).length;
    const parts: string[] = [p.q ?? '', p.filter ?? ''];
    for (const k of pg?.filterParams ?? []) {
      if (k !== 'q' && k !== 'filter') parts.push(p[k] ?? '');
    }
    parts.push(tbKeys, String(wCount));
    return parts.join('\0');
  });
  const pageSearchHasActiveFilter = computed<boolean>(() => {
    const p = params.value;
    if ((p.q ?? '').trim().length > 0 || (p.filter ?? '').trim().length > 0) return true;
    const pg = pageRegistry.value.byId.get(p.view);
    for (const k of pg?.filterParams ?? []) {
      if (k === 'q' || k === 'filter') continue;
      const v = (p[k] ?? '').trim();
      if (v && v !== pageParamDefault(pg, k)) return true;
    }
    return false;
  });

  const activeViewActions = computed<readonly TopbarViewAction[]>(() => {
    if (isMobileDetailWithDedicatedAction.value) return EMPTY_VIEW_ACTIONS;
    const base = stripSearchViewActions(viewToolbars.value[view.value]?.actions ?? EMPTY_VIEW_ACTIONS);
    if (!isMobileDetail.value || !base.some((a) => a.role === 'create')) return base;
    return Object.freeze(base.filter((a) => a.role !== 'create'));
  });
  const activeActionLayout = computed<TopbarActionLayout | null>(() => {
    const m = actionLayouts.layouts.value;
    const v = view.value;
    return Object.hasOwn(m, v) ? (m[v] ?? null) : null;
  });
  const recordActionLayoutUndo = (
    commandId: string,
    label: string,
    undo: () => void,
    redo: () => void,
  ): void => {
    pushNavUndo(commandId, label, undo, redo, 'actions', 'omnibox');
    if (doc.body) {
      toast({ title: label, tone: 'neutral', durationMs: 4000, undo, document: doc });
    }
  };
  const applyActionLayout = (
    viewId: string,
    next: TopbarActionLayout | null,
    reason: 'move' | 'reset',
  ): boolean => {
    const prev = actionLayouts.get(viewId);
    const clean = normalizeTopbarActionLayout(next);
    if (!actionLayouts.set(viewId, clean)) return false;
    recordActionLayoutUndo(
      reason === 'reset' ? 'workbench.actions.reset' : 'workbench.actions.move_create',
      reason === 'reset' ? 'Page actions reset to default' : 'Page action moved',
      () => { actionLayouts.set(viewId, prev); },
      () => { actionLayouts.set(viewId, clean); },
    );
    return true;
  };
  const activeViewTabs = computed<TopbarViewTabs | null>(
    () => viewToolbars.value[view.value]?.tabs ?? null,
  );

  const registerNavPinHandler = (
    owner: string | null,
    fn: WorkbenchNavPinHandler,
    sig?: AbortSignal,
  ): (() => void) => {
    const targetSig = sig ?? ac.signal;
    if (targetSig.aborted || typeof fn !== 'function') return () => {};
    const key = owner && owner.trim() ? owner.trim() : '*';
    let set = navPinHandlers.get(key);
    if (!set) {
      set = new Set();
      navPinHandlers.set(key, set);
    }
    set.add(fn);
    const off = (): void => {
      const cur = navPinHandlers.get(key);
      if (!cur) return;
      cur.delete(fn);
      if (cur.size === 0) navPinHandlers.delete(key);
      targetSig.removeEventListener('abort', off);
    };
    targetSig.addEventListener('abort', off, { once: true });
    return off;
  };

  const pushNavUndo = (
    commandId: string,
    label: string,
    undo: () => void,
    redo: () => void,
    kind = 'nav',
    source: 'pointer' | 'omnibox' = 'pointer',
  ): void => {
    dispatcher.undoStack.push({
      id: `wb-${kind}-${++undoSeq}`,
      commandId,
      label,
      timestamp: Date.now(),
      source,
      undo,
      redo,
    });
  };

  const recordNavEdit = (
    commandId: string,
    label: string,
    layout: WorkbenchNavLayout | null,
    undo: () => void,
    redo: () => void,
  ): void => {
    pushNav({ l: layout });
    pushNavUndo(commandId, label, undo, redo);
    navToasts.emit({ title: label, tone: 'neutral', durationMs: 4000, undo, undoLabel: 'Undo' });
  };

  const commitNavLayout = (
    commandId: string,
    label: string,
    prev: WorkbenchNavLayout | null,
    next: WorkbenchNavLayout | null,
    silent = false,
  ): boolean => {
    if (!setNavLayout(next)) return false;
    if (!silent) {
      const go = (v: WorkbenchNavLayout | null) => (): void => { if (setNavLayout(v)) pushNav({ l: v }); };
      recordNavEdit(commandId, label, next, go(prev), go(next));
    }
    return true;
  };

  const invokeNavPinHandlers = (
    pluginName: string,
    pageId: string,
    pinned: boolean,
    sig: AbortSignal,
  ): Promise<unknown>[] => {
    const jobs: Promise<unknown>[] = [];
    for (const key of [pluginName, '*']) {
      const set = navPinHandlers.get(key);
      if (!set) continue;
      for (const fn of [...set]) {
        try {
          const ret = fn(pageId, pinned, sig);
          if (ret && typeof (ret as Promise<unknown>).then === 'function') {
            jobs.push(ret as Promise<unknown>);
          }
        } catch (err) {
          jobs.push(Promise.reject(err));
        }
      }
    }
    return jobs;
  };

  const applyNavSetPinned = (
    pageId: string,
    pinned: boolean,
    opts?: WorkbenchNavPinOptions & { readonly restoreLayout?: WorkbenchNavLayout | null; readonly undoFn?: () => void },
    owner?: string | null,
  ): WorkbenchNavPinResult => {
    const cleanId = typeof pageId === 'string' ? pageId.trim().toLowerCase() : '';
    const prev = navLayouts.layout.peek();
    const silent = opts?.silent === true;
    const commit = opts?.commit;
    const prov = opts?.provisional;
    const provPage = pinned && commit && prov && !(owner && disabledPlugins.peek().includes(owner))
      && !enabledPages.peek().some((p) => p.id === cleanId)
      ? normalizeWorkbenchPageInput({
          id: cleanId, ...(owner ? { plugin: owner } : {}),
          title: prov.title, icon: prov.icon, widget: prov.widget,
          nav: 'none', navOrder: 80, defaultPriority: 920,
        })
      : null;
    const dropProv = (): void => {
      if (provPage && navPending.peek().includes(provPage)) {
        navPending.value = navPending.peek().filter((p) => p !== provPage);
      }
    };
    const curPages = navPages.peek();
    const pages = provPage && !curPages.some((p) => p.id === cleanId) ? [...curPages, provPage] : curPages;
    const wasPinned = navPinnedIds.peek().includes(cleanId);
    const mut = setWorkbenchNavPinned(pages, prev, cleanId, pinned, opts?.index);
    if (!mut.changed) {
      if (mut.reason === 'last_pinned' && !silent) {
        navToasts.emit({ title: 'Keep at least one view pinned', tone: 'warn', durationMs: 3000 });
      }
      return { changed: false, pinned: wasPinned, ...(mut.reason ? { reason: mut.reason } : {}) };
    }
    const page = pages.find((p) => p.id === cleanId)!;
    if (commit && owner && page.plugin !== owner) return { changed: false, pinned: wasPinned, reason: 'unknown' };
    const hasRestore = Boolean(opts && 'restoreLayout' in opts);
    if (pinned && wasPinned && !commit && !hasRestore) {
      commitNavLayout('workbench.nav.move', `Moved ${page.title}`, prev, mut.layout, silent);
      return { changed: true, pinned: true };
    }
    let applied = mut.layout;
    if (hasRestore) {
      const target = compactWorkbenchNavLayout(pages, opts!.restoreLayout ?? null);
      applied = resolveWorkbenchNav(pages, target).pinned.some((p) => p.id === cleanId) === pinned
        ? target
        : setWorkbenchNavPinned(pages, target, cleanId, pinned).layout;
    }
    runP0(() => batch(() => {
      if (provPage) navPending.value = [...navPending.peek().filter((p) => p.id !== cleanId), provPage];
      navLayouts.set(applied);
    }));

    navPinFlights.get(cleanId)?.abort();
    navPinFlights.delete(cleanId);
    const seq = (navPinSeq.get(cleanId) ?? 0) + 1;
    navPinSeq.set(cleanId, seq);
    const ep = navScopeEpoch;
    const fac = new AbortController();
    const onShellAbort = (): void => fac.abort();
    ac.signal.addEventListener('abort', onShellAbort, { once: true });

    let customUndo: NavPinUndo | undefined;
    const doneLabel = pinned ? `Pinned ${page.title} to nav` : `Unpinned ${page.title} from nav`;
    const redo = (): void => {
      applyNavSetPinned(cleanId, pinned, { ...(prov ? { provisional: prov } : {}), ...(commit ? { commit } : {}), restoreLayout: applied }, owner);
    };
    const undo = opts?.undoFn ?? ((): void => {
      applyNavSetPinned(cleanId, !pinned, { restoreLayout: prev, ...(customUndo ? { commit: customUndo, undoFn: redo } : {}) }, owner);
    });

    const needLazyOwner = !commit
      && page.mode === 'module'
      && page.plugin !== 'workbench'
      && cleanId.startsWith('v_')
      && Boolean(ensurePluginLoadedRef)
      && !(isPluginLoadedRef?.(page.plugin) ?? true);
    const initialOutbox = state.outbox.peek();
    const syncTasks = commit
      ? [Promise.resolve().then(() => commit(fac.signal)).then((u) => { if (typeof u === 'function') customUndo = u; return u; })]
      : (needLazyOwner ? [] : invokeNavPinHandlers(page.plugin, cleanId, pinned, fac.signal));
    if (!needLazyOwner && syncTasks.length === 0) {
      ac.signal.removeEventListener('abort', onShellAbort);
      if (!silent) recordNavEdit('workbench.nav.set_pinned', doneLabel, applied, undo, redo);
      return { changed: true, pinned };
    }

    if (!pinned && commit) navRemoving.add(cleanId);
    else navRemoving.delete(cleanId);
    navPinFlights.set(cleanId, fac);
    const isCurrent = (): boolean =>
      !ac.signal.aborted && !fac.signal.aborted && navScopeEpoch === ep && navPinSeq.get(cleanId) === seq;
    const isNavOffline = (track?: boolean): boolean => {
      const sp = track ? syncPhase.value : syncPhase.peek();
      const ss = track ? state.sync.value : state.sync.peek();
      return isClientOffline() || sp === 'offline' || ss.phase === 'offline' || ss.authRequired === true;
    };
    const flight = createNavPinFlightToast({
      toasts: navToasts,
      title: page.title,
      pinned,
      silent,
      provisional: Boolean(provPage),
      signal: fac.signal,
      isCurrent,
      isOffline: isNavOffline,
      getOutbox: (track) => (track ? state.outbox.value : state.outbox.peek()),
      getStoreId: () => state.sync.peek().storeId || storeId,
      initialOutbox,
      undo,
      redo,
      pushUndo: (lbl, u, r) => pushNavUndo('workbench.nav.set_pinned', lbl, u, r),
    });
    const settled = (async (): Promise<boolean> => {
      try {
        let pendingTasks = syncTasks;
        if (needLazyOwner) {
          await ensurePluginLoadedRef!(page.plugin);
          if (!isCurrent()) {
            flight.dismiss();
            return false;
          }
          flight.refreshBaseline();
          pendingTasks = invokeNavPinHandlers(page.plugin, cleanId, pinned, fac.signal);
        }
        const results = pendingTasks.length > 0 ? await Promise.all(pendingTasks) : [];
        if (!isCurrent()) {
          flight.dismiss();
          return false;
        }
        if (provPage && !enabledPages.peek().some((p) => p.id === cleanId)) {
          try { await customUndo?.(fac.signal); } catch { /* rollback below */ }
          throw new Error(`Could not add ${page.title} to navigation`);
        }
        runP0(() => batch(() => {
          dropProv();
          const cur = navLayouts.layout.peek();
          const compacted = compactWorkbenchNavLayout(enabledPages.peek(), cur);
          if (!sameWorkbenchNavLayout(cur, compacted)) navLayouts.set(compacted);
        }));
        if (!silent) pushNav({ l: navLayouts.layout.peek() });
        flight.settle(results);
        return true;
      } catch (err) {
        if (!isCurrent()) {
          flight.dismiss();
          return false;
        }
        runP0(() => batch(() => {
          const cur = navLayouts.layout.peek();
          const rollback = sameWorkbenchNavLayout(cur, applied)
            ? prev
            : setWorkbenchNavPinned(navPages.peek(), cur, cleanId, !pinned).layout;
          dropProv();
          navLayouts.set(rollback);
        }));
        flight.fail(err);
        return false;
      } finally {
        ac.signal.removeEventListener('abort', onShellAbort);
        if (navPinFlights.get(cleanId) === fac) {
          navPinFlights.delete(cleanId);
          navRemoving.delete(cleanId);
        }
        if (provPage) runP0(dropProv);
      }
    })();
    return { changed: true, pinned, settled };
  };

  const applyNavShift = (pageId: string, arg: number, isStep: boolean, opts?: WorkbenchNavMutationOptions): boolean => {
    const pages = navPages.peek();
    const prev = navLayouts.layout.peek();
    const cleanId = typeof pageId === 'string' ? pageId.trim().toLowerCase() : '';
    const mut = isStep ? stepWorkbenchNavItem(pages, prev, cleanId, arg as -1 | 1) : moveWorkbenchNavItem(pages, prev, cleanId, arg);
    if (!mut.changed) return false;
    const title = pages.find((p) => p.id === cleanId)?.title ?? cleanId;
    return commitNavLayout('workbench.nav.move', `Moved ${title}`, prev, mut.layout, opts?.silent);
  };
  const applyNavMove = (pageId: string, toIndex: number, opts?: WorkbenchNavMutationOptions): boolean =>
    applyNavShift(pageId, toIndex, false, opts);
  const applyNavStep = (pageId: string, delta: -1 | 1, opts?: WorkbenchNavMutationOptions): boolean =>
    applyNavShift(pageId, delta, true, opts);

  const applyNavReorder = (order: readonly string[], opts?: WorkbenchNavMutationOptions): boolean => {
    const prev = navLayouts.layout.peek();
    const mut = reorderWorkbenchNav(navPages.peek(), prev, order);
    if (!mut.changed) return false;
    return commitNavLayout('workbench.nav.reorder', 'Navigation reordered', prev, mut.layout, opts?.silent);
  };

  const applyNavReset = (opts?: WorkbenchNavMutationOptions): boolean => {
    const prev = navLayouts.layout.peek();
    if (prev === null) return false;
    return commitNavLayout('workbench.nav.reset', 'Navigation reset to default', prev, null, opts?.silent);
  };

  const makeNavController = (
    owner: string | null,
    defaultSig?: AbortSignal,
    trackCleanup?: (off: () => void, sig?: AbortSignal) => () => void,
  ): WorkbenchNavController => Object.freeze<WorkbenchNavController>({
    layout: navLayouts.layout,
    pinned: navPinnedIds,
    unpinned: navUnpinnedIds,
    customized: navCustomized,
    canUnpin: navCanUnpin,
    setPinned: (pageId, pinned, opts) => applyNavSetPinned(pageId, pinned, opts, owner),
    move: applyNavMove,
    step: applyNavStep,
    reorder: applyNavReorder,
    reset: applyNavReset,
    switchSlot: (slot, target) => switchViewSlot(slot, target),
    openCustomize: (anchor) => (bottombarRef ? bottombarRef.openCustomize(anchor) : Promise.resolve(false)),
    beginDrop: (pageId, sig) => {
      if (defaultSig?.aborted) return null;
      const s = bottombarRef?.beginDrop(pageId, sig ?? defaultSig) ?? null;
      if (s && defaultSig && sig && sig !== defaultSig) {
        defaultSig.addEventListener('abort', () => s.cancel(), { once: true, signal: sig });
      }
      return s;
    },
    onPin: (fn, sig) => {
      const off = registerNavPinHandler(owner, fn, sig ?? defaultSig);
      return trackCleanup ? trackCleanup(off, sig) : off;
    },
  });
  const navController = makeNavController(null);

  const isViewSwitchBlocked = (target?: Element | null): boolean => {
    const layer = getTopFocusLayer(doc);
    if (layer === 'modal' || layer === 'confirm' || getActiveModalRoot(doc) !== null) return true;
    if (isElementInert(shell) || isElementInert(viewsEl)) return true;
    const modals = doc.querySelectorAll?.(VIEW_SWITCH_MODAL_SELECTOR);
    if (modals) {
      for (const el of modals) {
        if (isElementVisible(el)) return true;
      }
    }
    return Boolean(
      target?.closest?.(VIEW_SWITCH_BLOCK_TARGET_SELECTOR)
      || doc.activeElement?.closest?.(VIEW_SWITCH_BLOCK_TARGET_SELECTOR),
    );
  };
  // Forward escaped chords from sandboxed `<imp-frame>` elements into the shell dispatcher (deduped against frameHost).
  const handledFrameChords = new WeakSet<object>();
  const handleFrameChord = (detail: FrameChordEventDetail | undefined, target: Element | null): void => {
    if (!detail?.chord || handledFrameChords.has(detail)) return;
    handledFrameChords.add(detail);
    const chord = canonicalizeChord(detail.chord);
    if (!chord || chord === 'F6' || chord === 'Shift+F6') return;
    if (chord === 'Escape') {
      handleWorkbenchEscape(true, target);
      return;
    }
    const esc = cuFrameBridgeRef && (target as { hostBridge?: unknown } | null)?.hostBridge === cuFrameBridgeRef
      ? cuFrameEscapeChords : frameEscapeChords;
    if (!esc.peek().includes(chord)) return;
    const hit = keyEngine.inspectKey(chord).find((entry) => entry.active && entry.binding.command);
    const cmd = hit?.binding.command;
    if (!cmd || (cmd !== OMNI_FOCUS_CMD && cmd !== FEEDBACK_OPEN_CMD && cmd !== OMNI_INPUT_CMD && cmd !== 'agent.stop_driving' && cmd !== 'computer.pause' && isViewSwitchBlocked(target))) return;
    void dispatcher.dispatch(cmd, hit.binding.args ?? {}, {
      source: 'keyboard',
      ...(target ? { target } : {}),
    });
  };
  doc.addEventListener('imp-frame-chord', (ev: Event) => {
    if (ev.defaultPrevented) return;
    handleFrameChord(
      (ev as CustomEvent<FrameChordEventDetail | undefined>).detail,
      ev.target instanceof Element ? ev.target : null,
    );
  }, { signal: ac.signal });

  attachShellThemeLogoSync(doc, ac.signal);
  const extractOutboxAttachments = (raw: unknown): OmniboxAttachment[] => {
    if (!Array.isArray(raw)) return [];
    const out: OmniboxAttachment[] = [];
    for (const it of raw) {
      if (!isRecord(it)) continue;
      const blobId = typeof it['blobId'] === 'string'
        ? it['blobId']
        : typeof it['blob_id'] === 'string' ? it['blob_id'] : '';
      if (!blobId) continue;
      out.push({
        blobId,
        name: typeof it['name'] === 'string' && it['name'] ? it['name'] : 'attachment',
        mime: typeof it['mime'] === 'string' && it['mime'] ? it['mime'] : 'application/octet-stream',
        size: typeof it['size'] === 'number' && Number.isFinite(it['size']) ? it['size'] : 0,
      });
    }
    return out;
  };
  const findMessagePutOp = (entry: OutboxEntry): Record<string, unknown> | null => {
    if (entry.action) return null;
    for (const op of entry.ops) {
      if ('PutNode' in op && typeof op.PutNode.body['body'] === 'string') {
        const tags = op.PutNode.tags;
        if (!tags || tags.includes('message')) return op.PutNode.body;
      }
    }
    return null;
  };
  const canRestoreOutboxDraft = (entry: OutboxEntry): boolean =>
    entry.action?.kind === ACTION_FEEDBACK_SUBMIT
    || entry.action?.kind === ACTION_REPLY_SEND
    || findMessagePutOp(entry) !== null;
  const restoreOutboxDraft = async (entry: OutboxEntry): Promise<boolean> => {
    if (entry.action?.kind === ACTION_FEEDBACK_SUBMIT) {
      return feedback.restoreFromOutbox(entry);
    }
    if (!omniboxRef) return false;
    let body = '';
    let replyTo = '';
    let taskId = '';
    let channel: string | null = null;
    let atts: OmniboxAttachment[] = [];
    if (entry.action?.kind === ACTION_REPLY_SEND) {
      const p = entry.action.payload;
      body = typeof p['body'] === 'string' ? p['body'] : '';
      channel = normalizeChannelId(p['channel']);
      const t = isRecord(p['target']) ? p['target'] : null;
      if (t?.['kind'] === 'thread' && typeof t['threadId'] === 'string') replyTo = t['threadId'].trim();
      else if (t?.['kind'] === 'task' && typeof t['taskId'] === 'string') {
        taskId = t['taskId'].trim();
        if (typeof t['threadId'] === 'string') replyTo = t['threadId'].trim();
      }
      atts = extractOutboxAttachments(p['attachments']);
    } else {
      const mb = findMessagePutOp(entry);
      if (!mb) return false;
      body = typeof mb['body'] === 'string' ? mb['body'] : '';
      channel = normalizeChannelId(mb['channel']);
      replyTo = trimStr(mb['reply_to']) || trimStr(mb['thread_id']);
      atts = extractOutboxAttachments(mb['attachments']);
    }
    const target: WorkbenchOmniboxTarget = taskId
      ? Object.freeze({ kind: 'task', taskId, threadId: replyTo || null, shortId: formatThreadShortId(taskId) })
      : replyTo
        ? Object.freeze({ kind: 'thread', threadId: replyTo, shortId: formatThreadShortId(replyTo) })
        : Object.freeze({ kind: 'omni' });
    const key = draftPinKey(target);
    const chOv = target.kind === 'omni' && channel && channel !== omniboxDefaultChannel.peek() ? channel : undefined;
    if (atts.length > 0) await pinDraftAttachments(key, atts);
    omniboxRef.restoreDraft(target, body, atts, chOv);
    return true;
  };

  const navWidgetsVersion = signal<number>(0);
  let resolveNavWidgetImpl: (
    widgetKind: string,
    page: WorkbenchPageDescriptor,
  ) => ((host: HTMLElement, signal: AbortSignal) => void | (() => void)) | undefined = () => undefined;

  let navDwellKey = '';
  let navPromotedKey = '';
  const warmedNavTargets = new Set<string>();
  const clearNavDwell = (): void => {
    if (navDwellKey && navDwellKey !== navPromotedKey) prefetch.cancel(navDwellKey);
    navDwellKey = '';
  };
  const resetNavIntentPrefetch = (): void => {
    if (navDwellKey) prefetch.cancel(navDwellKey);
    if (navPromotedKey) prefetch.cancel(navPromotedKey);
    navDwellKey = navPromotedKey = '';
  };
  cancelNavIntentPrefetch = resetNavIntentPrefetch;
  const isNavPrefetchAllowed = (): boolean => {
    const nav = win?.navigator as (Navigator & {
      connection?: { readonly saveData?: boolean; readonly effectiveType?: string } | null;
    }) | undefined;
    return canPrefetchNavChunk({
      aborted: ac.signal.aborted,
      signedOut,
      authRequired: (authRequiredSig.peek() && !sseLive) || state.sync.peek().authRequired === true || edgeAuthPaused,
      online: !isClientOffline() && (nav?.onLine ?? true),
      hidden: doc.hidden || doc.visibilityState === 'hidden',
      connection: nav?.connection ?? null,
    });
  };
  const warmChunk = (k: string, fn: () => Promise<unknown>): Promise<unknown> | undefined =>
    warmedNavTargets.has(k) ? undefined : (warmedNavTargets.add(k), fn().catch((e: unknown) => { warmedNavTargets.delete(k); throw e; }));
  const warmSettingsChunkOnce = (): Promise<unknown> =>
    disabledPlugins.peek().includes('workbench')
      ? Promise.resolve()
      : (void primeSettingsAuxRef?.(), Promise.all([
          warmChunk('s', loadSettingsModule),
          hasImplicitProviderSetup ? warmChunk('p', loadProviderOnboardingModule) : undefined,
        ]));
  const findPage = (id: string) => {
    const r = pageRegistry.peek();
    return id ? (r.byId.get(id) ?? r.aliasById.get(id)?.page) : undefined;
  };
  const buildNavIntent = (t: string): [string, PrefetchLoader, (string | undefined)?] | null => {
    if (!t) return null;
    const sid = state.sync.peek().storeId || storeId;
    const mk = (k: string, fn: PrefetchLoader, d?: string): [string, PrefetchLoader, (string | undefined)?] =>
      [k, (c) => (isNavPrefetchAllowed() ? fn(c) : undefined), d];
    if (t === 'feedback') {
      return feedbackEnabled.peek() && !warmedNavTargets.has('f') ? mk(t, () => warmChunk('f', loadFeedbackModule)) : null;
    }
    if (t.startsWith('ch:')) {
      const ch = t.slice(3);
      if (!ch || !enableReadCache || dsActive) return null;
      const k = resolveChannelHeadUrl(ch, sid);
      return mk(k, (c) => c.fetch(k), `feed:${ch}`);
    }
    if (t.startsWith('view:')) {
      const pg = findPage(t.slice(5).trim().toLowerCase()), p = params.peek();
      if (!pg || pg.mode !== 'module' || pg.id === p.view || disabledPlugins.peek().includes(pg.plugin)) return null;
      const ch = (p.channel || 'main').trim();
      const proj = enableReadCache && !dsActive ? resolveViewProjectionUrl(pg.id, { channel: ch, storeId: sid }) : '';
      const dom = proj ? (proj.startsWith('/api/feed?') ? `feed:${ch}` : resolveBootViewName(pg.id)) : undefined;
      const fp = (c: PrefetchContext) => (proj && !readCache?.peek(proj)?.fresh ? c.fetch(proj) : undefined);
      const warm: (() => Promise<unknown> | undefined) | null =
        pg.id === SETTINGS_PAGE_ID ? (warmedNavTargets.has('s') ? null : warmSettingsChunkOnce)
        : pg.id === DRAFTS_PAGE_ID ? (warmedNavTargets.has('d') ? null : () => warmChunk('d', loadDraftsModule))
        : pg.plugin === 'workbench' || isPluginLoadedRef?.(pg.plugin) ? null
        : () => ensurePluginLoadedRef?.(pg.plugin);
      if (warm) return mk(`view:${pg.id}`, (c) => Promise.all([warm(), fp(c)]), dom);
      return proj && (pg.id === SETTINGS_PAGE_ID || pg.plugin !== 'workbench') ? mk(proj, (c) => c.fetch(proj), dom) : null;
    }
    if (t.startsWith('cmd:')) {
      const cmd = t.slice(4).trim();
      if (!cmd) return null;
      if (cmd === 'workbench.feedback.open') return buildNavIntent('feedback');
      if (cmd.startsWith(VIEW_CMD_PREFIX)) return buildNavIntent(`view:${cmd.slice(VIEW_CMD_PREFIX.length)}`);
      return mk(`cmd:${cmd}`, () => promotePluginForCommand?.(cmd));
    }
    return null;
  };
  const scheduleNavIntentDwell = (target: string, source: PrefetchIntentSource = 'hover'): void => {
    if (target && liveSync && !signedOut && !ac.signal.aborted && !authRequiredSig.peek()) {
      void offlineCache?.prewarmL1?.({ signal: ac.signal }).catch(() => 0);
    }
    const sp = buildNavIntent(target);
    if (!sp) { clearNavDwell(); return; }
    if (source !== 'pointerdown' && navDwellKey === sp[0]) return;
    if (navDwellKey !== sp[0]) clearNavDwell();
    if (!isNavPrefetchAllowed()) return;
    if (source === 'pointerdown') { navPromotedKey = sp[0]; navDwellKey = ''; }
    if (prefetch.intent(sp[0], sp[1], { source, domain: sp[2] }) && source !== 'pointerdown') navDwellKey = sp[0];
  };
  const triggerNavIntentNow = (target: string): void => scheduleNavIntentDwell(target, 'pointerdown');
  scheduleIdleWarm = (): void => {
    if (!enableReadCache || dsActive || !bootQuiescentDone || !isNavPrefetchAllowed()) return;
    const p = params.peek(), sid = state.sync.peek().storeId || storeId;
    let nyUrl = idleHints.needs_you;
    const s = nyUrl ? null : chromeSummary.peek();
    if (s) {
      const ex = s.extras, nc = s.tasks?.['needs_you_counts'], dis = disabledPlugins.peek(), byId = pageRegistry.peek().byId;
      const ny = isRecord(nc) ? Object.values(nc).reduce<number>((a, b) => a + asNum(b), 0) : 0;
      const hit = ([
        ['waiting', s.waitingForMeCount], ['tasks', ny],
        ['diff', asNum(ex?.['diff_attention'])],
      ] as const).find(([id, n]) => { const q = byId.get(id); return n > 0 && !!q && q.id !== p.view && q.mode === 'module' && !dis.includes(q.plugin); });
      if (hit) nyUrl = resolveViewProjectionUrl(hit[0], { storeId: sid });
    }
    const keys = selectIdleWarmTargets({
      activeView: p.view,
      activeChannel: p.channel || 'main',
      mruRouteKey: mruRoute && mruRoute !== p.view ? buildNavIntent(`view:${mruRoute}`)?.[0] : '',
      topUnreadChannel: idleHints.unread_channel,
      topNeedsYouUrl: nyUrl,
      storeId: sid,
    });
    const sig = keys.join('\0');
    if (sig === lastIdleWarmSig) return;
    const sf = prefetch.stats().skippedFresh;
    const n = prefetch.idleWarm(keys, (c) => !isNavPrefetchAllowed() ? undefined : c.key.startsWith('view:') ? buildNavIntent(c.key)?.[1](c) : c.fetch(c.key));
    if (!keys.length || n > 0 || prefetch.stats().skippedFresh > sf) lastIdleWarmSig = sig;
  };
  const resolveNavSlotIntentTarget = (slotId: string): string => {
    const clean = slotId.trim();
    if (!clean || clean === 'back') return '';
    const pg = findPage(clean.toLowerCase());
    if (pg) return pg.mode === 'module' ? `view:${pg.id}` : '';
    const a = chromeSlots.peek().find((s) => s.id === clean)?.action;
    return a?.kind === 'view' ? `view:${a.viewId}` : a?.kind === 'command' ? `cmd:${a.commandId}` : '';
  };
  const resolveOmniboxGoOptionTarget = (opt: Element | null): string => {
    if (!opt || opt.getAttribute('aria-disabled') === 'true') return '';
    const id = (opt.getAttribute('data-item-id') ?? '').trim();
    if (id) {
      if (id.startsWith('go:view:')) return `view:${id.slice(8)}`;
      if (id.startsWith('go:settings:')) return `view:${SETTINGS_PAGE_ID}`;
      const chm = /(?:^workbench\.target:|^go:|\.go:)channel:([a-z0-9](?:[a-z0-9_-]|::){0,63})$/i.exec(id);
      if (chm) return `ch:${chm[1]!.toLowerCase()}`;
      if (id.startsWith('go:layout:')) {
        const [p0 = '', p1 = ''] = id.slice(10).split(':');
        const pg = findPage(p1.trim().toLowerCase());
        if (pg) return pg.mode === 'module' ? `view:${pg.id}` : '';
        const plug = p0.trim();
        return plug && plug !== 'workbench' ? `cmd:${plug}.open` : '';
      }
      const rawId = id.startsWith('go:') ? id.slice(3) : id;
      if (rawId === 'workbench.feedback.open') return 'feedback';
      if (rawId.startsWith(VIEW_CMD_PREFIX)) return `view:${rawId.slice(VIEW_CMD_PREFIX.length)}`;
      if (rawId.includes('.')) return `cmd:${rawId}`;
    }
    const label = (opt.querySelector('.imp-omnibox-option-label, .imp-omnibox-label, [data-omnibox-label]')?.textContent ?? '').trim().toLowerCase();
    if (!label) return '';
    for (const pg of pageRegistry.peek().pages) {
      if (pg.id === label || pg.title.trim().toLowerCase() === label || pg.aliases.some((a) => (a.title || a.id).trim().toLowerCase() === label)) {
        return pg.mode === 'module' ? `view:${pg.id}` : '';
      }
    }
    return '';
  };
  if (win) {
    win.addEventListener('offline', resetNavIntentPrefetch, { signal: ac.signal });
  }
  doc.addEventListener('visibilitychange', () => {
    if (doc.hidden || doc.visibilityState === 'hidden') resetNavIntentPrefetch();
  }, { signal: ac.signal });
  ac.signal.addEventListener('abort', resetNavIntentPrefetch, { once: true });

  const setActiveSpace = (nextSpaceId: string, navOpts?: { readonly history?: 'push' | 'replace' }): void => {
    const ns = normalizeSpaceId(nextSpaceId);
    const valid = ns && spacesSignal.peek().some((s) => s.id === ns) ? ns : '';
    setParams({ store: valid }, { history: navOpts?.history ?? 'replace' });
  };

  const topbar = mountWorkbenchTopbar(topbarPane, {
    view,
    canGoBack,
    breadcrumbs,
    viewActions: activeViewActions,
    viewTabs: activeViewTabs,
    spaces: {
      spaces: spacesSignal,
      linkedWorkbenches: linkedWorkbenchesSignal,
      activeSpaceId,
      onSelectSpace: (sid) => setActiveSpace(sid, { history: 'replace' }),
      onOpenLinkedWorkbench: openLinkedWorkbench,
      onManageSpaces: () => navigateView(SETTINGS_PAGE_ID, { section: 'spaces' }),
      onWillOpenOverlay: () => bottombarRef?.closeOverlays(),
    },
    actionLayout: {
      layout: activeActionLayout,
      onChange: (vid, next, reason) => { applyActionLayout(vid, next, reason); },
    },
    slots: chromeSlots,
    navigateView: (vid) => {
      if (isWorkbenchViewId(vid, pageRegistry.peek())) navigateView(vid);
    },
    dispatcher,
    signal: ac.signal,
    updateAvailable: updateAvailableBuildId,
    updateCount: catalogUpdateCount,
    onOpenUpdates: () => { openUpdatesSettings(); },
    onReload: async () => {
      await hotReload.manualReload();
      return lastReloadTriggered;
    },
    ...(hasSwitcher ? { onOpenSwitcher: () => platformAdapter.openInstanceSwitcher() } : {}),
    sync: {
      state,
      hideReview: isMobileDetail,
      serverUpdating: serverUpdatingSig,
      canRestoreDraft: canRestoreOutboxDraft,
      onRestoreDraft: restoreOutboxDraft,
      onNotify: (message, tone) => {
        toast({ title: message, tone, durationMs: 2500, document: doc });
      },
    },
    feedback: {
      enabled: feedbackEnabled,
      reserveSlot: feedbackSlotReserved,
      open: feedback.open,
      opening: feedback.opening,
      queuedCount: feedback.queuedCount,
      chord: feedbackChordLabel,
      onOpen: (trigger, source) =>
        dispatcher.dispatch('workbench.feedback.open', undefined, { source, target: trigger }),
      onPointerDown: () => { triggerNavIntentNow('feedback'); },
    },
  });

  openUpdatesSettings = () => navigateView(SETTINGS_PAGE_ID, { section: 'updates' });
  const isDemoMode = options.demoMode === true || Boolean(doc.querySelector?.('meta[name="imp-demo-mode"][content="1"]'));
  let cloudDrawer: import('./cloud_launcher').MountedCloudLauncher | null = null;
  let pendingCloudAct: import('./cloud_launcher').CloudSettingsAction | undefined;
  let pendingCloudCtx: { targetUrl: string; transferSecrets: boolean } | null = null;
  const loadCloud = () => import('./cloud_launcher.js');
  const openCloudLauncher = async (step?: 1 | 2 | 3 | 4): Promise<void> => {
    if (ac.signal.aborted) return;
    if (!cloudDrawer) {
      const m = await loadCloud();
      if (ac.signal.aborted) return;
      cloudDrawer ??= m.mountCloudLauncherDrawer(doc.body ?? shell, {
        client,
        demoMode: isDemoMode,
        onOpenProviders: () => navigateView(SETTINGS_PAGE_ID, { section: 'providers' }),
        onOpenMigration: (c) => { pendingCloudCtx = c; navigateView(SETTINGS_PAGE_ID, { section: 'cloud' }); },
        signal: ac.signal,
      });
    }
    cloudDrawer.open(step);
  };
  const runCloudCmd = (a: string): void => {
    if (a === 'launch') { void openCloudLauncher(1); return; }
    if (a === 'providers') { navigateView(SETTINGS_PAGE_ID, { section: 'providers' }); return; }
    navigateView(SETTINGS_PAGE_ID, { section: 'cloud' });
    if (a && a !== 'settings') {
      const act = a as import('./cloud_launcher').CloudSettingsAction;
      if (mountedSettings) void mountedSettings.runCloudAction(act);
      else pendingCloudAct = act;
    }
  };
  if (isDemoMode || options.showWelcome) {
    void loadCloud().then((m) => m.mountCloudWelcomeChrome({
      topbarHost: topbarPane,
      viewsHost: viewsEl,
      demoMode: isDemoMode,
      showWelcome: options.showWelcome === true,
      onOpenCloudLauncher: () => openCloudLauncher(1),
      ...(options.onTryDemo ? { onTryDemo: options.onTryDemo } : {}),
      ...(options.onResetDemo ? { onResetDemo: options.onResetDemo } : {}),
      signal: ac.signal,
    })).catch(() => {});
  }
  const mountAuxView: WorkbenchHandle['mountAuxView'] = (container, pageId, context, o) => {
    const os = o?.signal;
    if (ac.signal.aborted || os?.aborted || container.closest?.('[data-imp-aux-host]')) return () => {};
    const mac = new AbortController(), s = mac.signal, stop = (): void => mac.abort();
    ac.signal.addEventListener('abort', stop, { once: true, signal: s });
    os?.addEventListener('abort', stop, { once: true, signal: s });
    const run = (m: LazyAuxViewsModule): void => {
      if (!s.aborted) m.mountWorkbenchAuxView({
        ...o, container, pageId, context, pages: enabledPages, pageHooks, disabledPlugins, syncPhase, client, signal: s,
        navigate: (id, ex) => { if (isWorkbenchViewId(id, pageRegistry.peek())) navigateView(id, ex as Partial<WorkbenchParams> | undefined); },
        ensurePlugin: (id) => { promotePluginForView?.(id); },
        settingsSignals: { theme: themeSig, entries: manifestEntries, failed: failedPluginNames, snap: settingsSnapshot, restart: pendingRestartCount },
        isFirstPartyPlugin: (p) => { const e = manifestEntries.peek().find((x) => x.name === p); return p === 'workbench' || !e || isFirstPartyPluginEntry(e); },
      });
    };
    if (auxMod) run(auxMod);
    else {
      const pg = pageRegistry.peek().byId.get(pageId), ph = doc.createElement('div'), em = doc.createElement('p');
      ph.dataset['impAux'] = context === 'hover' ? '' : context;
      ph.dataset['auxState'] = 'loading';
      em.dataset['aux'] = 'empty';
      em.textContent = `Loading ${pg?.title || pageId}…`;
      ph.append(em);
      container.replaceChildren(ph);
      void loadAux().then(run, () => {
        if (s.aborted) return;
        const off = isClientOffline();
        ph.dataset['auxState'] = off ? 'offline' : 'error';
        em.textContent = off ? 'Unavailable offline.' : 'Unavailable.';
      });
    }
    return stop;
  };

  const bottombar = mountWorkbenchBottombar(bottombarPane, {
    view,
    pendingRestartCount,
    keyboardOpen,
    pages: navPages,
    pageHooks,
    pageUnread,
    pageChords,
    resolveNavWidget: (kind, pg) => resolveNavWidgetImpl(kind, pg),
    navWidgetsVersion,
    renderPageAuxHover: (pg) => (h, c) => { mountAuxView(h, pg.id, 'hover', c); },
    slots: chromeSlots,
    navLayout: {
      layout: navLayouts.layout,
      onSetPinned: (pageId, pinned) => applyNavSetPinned(pageId, pinned).changed,
      onStep: (pageId, delta) => applyNavStep(pageId, delta),
      onReorder: (order) => applyNavReorder(order),
      onReset: () => applyNavReset(),
    },
    railCollapsed: railPrefs.desktopCollapsed,
    compactRailExpanded: railPrefs.compactExpanded,
    navigateView: (vid) => {
      if (isWorkbenchViewId(vid, pageRegistry.peek()) || pageRegistry.peek().aliasById.has(vid)) {
        navigateView(vid);
      }
    },
    dispatcher,
    signal: ac.signal,
    railRoot: railPane,
    onModeChange: () => {
      shell.scheduleMeasure();
    },
    onExpandedChange: () => {
      shell.scheduleMeasure();
    },
    onWillOpenOverlay: () => {
      topbar.closeSpaceFilter();
    },
    ...(liveSync && safeLocalStorage && !badgeCacheDisabled
      ? {
          badgeCache: {
            storage: safeLocalStorage,
            key: badgeCacheKey,
            settled: activePluginsSettled,
          },
        }
      : {}),
  });
  bottombarRef = bottombar;

  const contextPrefill = computed<string>(() => {
    const p = params.value;
    if (!activeComposer.value && !composerPending.value) return '';
    const hook = pageHooks.value.get(p.view);
    return hook?.getContextPrefill ? hook.getContextPrefill(p) : '';
  });

  const omniboxTask = computed<string>(() => {
    const p = params.value;
    const pg = pageRegistry.value.byId.get(p.view);
    const dp = pg?.detailParam;
    if (!pg || pg.layout !== 'split' || !dp) return '';
    if (pg.plugin !== 'workbench' && disabledPlugins.value.includes(pg.plugin)) return '';
    const hook = pageHooks.value.get(p.view);
    if (dp !== 'task' && !hook?.detailReplyCommandId?.trim()) return '';
    if (hook?.canReplyDetail && !hook.canReplyDetail(p)) return '';
    return (p[dp] ?? '').trim();
  });
  const omniboxTaskThreadId = computed<string | null>(() => {
    const tid = omniboxTask.value;
    if (!tid) return null;
    const cur = activeTaskTarget.value;
    return cur && cur.taskId === tid ? cur.threadId : null;
  });
  const omniboxTaskLabel = computed<string>(() => {
    const tid = omniboxTask.value;
    if (!tid) return '';
    const cur = activeTaskTarget.value;
    if (cur?.taskId === tid && cur.label) return cur.label;
    const ov = detailBreadcrumbOverrides.value[params.value.view];
    return (!ov?.keys || ov.keys[0] === tid ? ov?.segments.at(-1)?.label : '') || '';
  });
  const omniboxTaskReplyCommandId = computed<string>(() => {
    if (!omniboxTask.value) return '';
    const hook = pageHooks.value.get(params.value.view);
    return hook?.detailReplyCommandId?.trim() ?? '';
  });
  const inlineDrawerOpen = signal(false);
  const syncInlineDrawer = (): void => {
    if (ac.signal.aborted) return;
    const open = Array.from(viewsEl.querySelectorAll?.('imp-drawer[open]') ?? [])
      .some((el) => !el.closest('[hidden],[data-pane-hidden="true"],[data-pane-inactive="true"],[data-slide-state="exiting"]'));
    if (inlineDrawerOpen.peek() !== open) inlineDrawerOpen.value = open;
  };
  viewsEl.addEventListener('imp-open-change', syncInlineDrawer, { signal: ac.signal });
  const omniboxDrawerOpen = computed<boolean>(() => {
    const p = params.value;
    const pg = pageRegistry.value.byId.get(p.view);
    const splitOpen = !composerRouteScope.value.onComposerPage
      && !!pg && isSplitDetailOpen(pg, p, pageHooks.value) && !isSplitDetailHidden(pg, true);
    return splitOpen || inlineDrawerOpen.value;
  });
  ac.signal.addEventListener('abort', effect(() => {
    void params.value;
    const d = omniboxDrawerOpen.value;
    const ch = shell.hasAttribute('data-omnibox-docked') !== d;
    if (ch) shell.toggleAttribute('data-omnibox-docked', d);
    queueMicrotask(() => {
      syncInlineDrawer();
      if (ch && !ac.signal.aborted && shell.isConnected) shell.measure?.();
    });
  }, { lane: 'P0' }), { once: true });

  const getDraftOrigin = (t: WorkbenchOmniboxTarget, key: string): OmniboxDraftOrigin | undefined => {
    const p = params.peek();
    if (p.view === DRAFTS_PAGE_ID) return undefined;
    const pg = pageRegistry.peek().byId.get(p.view);
    if (!pg) return undefined;
    const raw: Record<string, string> = {};
    for (const k of pg.params) {
      const v = p[k] ?? '';
      if (v && v !== pageParamDefault(pg, k)) raw[k] = v;
    }
    if (
      t.kind === 'task'
      && pg.detailParam
      && (pg.detailParam === 'task' || Boolean(pageHooks.peek().get(pg.id)?.detailReplyCommandId?.trim()))
    ) {
      raw[pg.detailParam] = t.taskId;
    }
    const parts: string[] = [];
    if (pg.scopeParam && raw[pg.scopeParam]) parts.push(raw[pg.scopeParam]!);
    for (const k of ['tab', 'section']) {
      if (k !== pg.scopeParam && k !== pg.detailParam && raw[k]) parts.push(raw[k]!);
    }
    if (pg.detailParam && raw[pg.detailParam]) parts.push(formatThreadShortId(raw[pg.detailParam]!));
    const targetLabel = t.kind === 'thread'
      ? `Thread #${t.shortId}`
      : t.kind === 'task'
        ? `${pg.detailParam === 'task' ? 'Task' : (pg.detailTitle || pg.title)} ${t.shortId}`
        : (key.startsWith('channel:') ? key.slice(8) : 'Omni');
    return getLoadedOmniboxModule()?.normalizeDraftOrigin({
      view: pg.id,
      params: raw,
      chipDismissedToOmni: t.kind === 'omni' && chipDismissed.peek(),
      viewLabel: pg.title,
      ...(parts.length ? { contextLabel: parts.join(' \u00b7 ') } : {}),
      targetLabel,
    }, new Set(pg.params));
  };
  const dropDraftAttachment = async (att: OmniboxAttachment, draftKey: string): Promise<void> => {
    const before = BLOB_ID_RE.test(att.blobId)
      ? await activeOfflineCache.getBlobMeta(att.blobId).catch(() => null)
      : null;
    await (await loadOmniboxModule()).removeStagedDraftAttachment(state, activeOfflineCache, drafts, draftKey, att.blobId);
    if (before?.state === 'staged') {
      const after = await activeOfflineCache.hasBlob(att.blobId).catch(() => false);
      if (!after) await pruneRecentAttachment(att.blobId);
    }
  };

  const ensureChannelsReady = (): Promise<void> | null => {
    if (!liveSync || !lazyComposerPromoted || channelsReadyDone || ac.signal.aborted || settingsOffline.peek() || !activeComposer.peek()?.getChannels) return null;
    if (channelsReadyInflight) return channelsReadyInflight;
    const qac = new AbortController();
    const q = state.query({ kind: 'nodes', anyTags: ['plugin_channel', 'user_channel'], limit: 200 }, { signal: qac.signal });
    const isDone = (c: string): boolean => c === 'complete' || c === 'stale-offline';
    const initComp = q.peek().completeness;
    if (isDone(initComp)) {
      qac.abort();
      if (initComp === 'complete') channelsReadyDone = true;
      return null;
    }
    const run = new Promise<void>((resolve) => {
      let done = false;
      let stop: (() => void) | null = null;
      const finish = (markDone: boolean): void => {
        if (done) return;
        done = true;
        clearTimeout(timer);
        stop?.();
        stop = null;
        qac.abort();
        ac.signal.removeEventListener('abort', onAbort);
        if (markDone) channelsReadyDone = true;
        if (channelsReadyInflight === run) channelsReadyInflight = null;
        resolve();
      };
      const onAbort = (): void => finish(false);
      const timer = setTimeout(() => finish(false), 2_000);
      ac.signal.addEventListener('abort', onAbort, { once: true });
      stop = effect(() => {
        const c = q.value.completeness;
        if (isDone(c)) queueMicrotask(() => finish(c === 'complete'));
      });
    });
    channelsReadyInflight = run;
    return run;
  };

  const targetSpace = computed<OmniboxSpaceContext>(() => {
    const list = spacesSignal.value;
    const primary = list.find((s) => s.isPrimary || s.id === PRIMARY_SPACE_ID) ?? {
      id: PRIMARY_SPACE_ID,
      displayName: 'Personal',
      isShared: false,
      isPrimary: true,
      health: 'live' as const,
      waitingForMe: 0,
      openApprovals: 0,
    };
    const p = params.value;
    const comp = activeComposer.value;
    const onCompPage = !comp || p.view === comp.targetPageId;
    const t = resolveOmniboxTarget(
      onCompPage ? omniboxThread.value : '',
      chipDismissed.value,
      omniboxTask.value,
      omniboxTaskThreadId.value,
    );
    const resolvedByHook = t.kind !== 'omni' ? normalizeSpaceId(options.resolveTargetSpaceId?.(t, p)) : '';
    const candidateId = resolvedByHook || activeSpaceId.value;
    if (candidateId) {
      const hit = list.find((s) => s.id === candidateId);
      if (hit) {
        return Object.freeze({
          id: hit.id,
          displayName: hit.displayName,
          isShared: hit.isShared,
          ...(hit.storeUid ? { storeUid: hit.storeUid } : {}),
          health: hit.health,
        });
      }
    }
    return Object.freeze({
      id: primary.id,
      displayName: primary.displayName,
      isShared: false,
      ...(primary.storeUid ? { storeUid: primary.storeUid } : {}),
      health: primary.health,
    });
  });

  const omnibox = mountLazyWorkbenchOmnibox(bottombar.omniboxHost, {
    view,
    thread: omniboxThread,
    defaultChannel: omniboxDefaultChannel,
    task: omniboxTask,
    taskThreadId: omniboxTaskThreadId,
    taskLabel: omniboxTaskLabel,
    taskReplyCommandId: omniboxTaskReplyCommandId,
    drawerOpen: omniboxDrawerOpen,
    contextPrefill,
    chipDismissed,
    drafts,
    omniDraftKey,
    getDraftOrigin,
    offline: settingsOffline,
    dispatcher,
    keyEngine,
    state,
    slashAliases: activeSlashAliases,
    focusChoices: activeFocusChoices,
    composer: activeComposer,
    composerPending,
    ensureComposer: () => ensureComposerRef?.() ?? Promise.resolve(Boolean(activeComposer.peek())),
    ensureChannelsReady,
    getPageTitle: (pid) => pageRegistry.peek().byId.get(pid)?.title,
    isPluginDisabled: (plugin) => disabledPlugins.value.includes(plugin),
    getMentionCandidates: () => {
      const list = mentionCandidates.value;
      // Yield passive one-shot bootstrap mentions once a live plugin '@' provider registers.
      if (!explicitMentions.value && extraProviders.value.some((p) => p.triggers?.includes('@'))) {
        return [];
      }
      return list;
    },
    extraProviders,
    attachmentSources,
    attachmentClient: {
      listItems: (source, query) =>
        isAttachmentOffline()
          ? Promise.reject(makeOfflineAttachmentError())
          : backend.listAttachmentSourceItems(source, query),
      attachItem: (source, itemId, sig) =>
        isAttachmentOffline()
          ? Promise.reject(makeOfflineAttachmentError())
          : backend.attachSourceItem(source, itemId, sig),
      uploadFile: (source, file, sig) => {
        if (isAttachmentOffline()) return Promise.reject(makeOfflineAttachmentError());
        const key = omniboxRef ? omniboxRef.getActiveDraftKey() : 'omni';
        return uploadOrStageAttachment(file, key, () => backend.uploadSourceAttachment(source, file, sig), sig);
      },
      peekCachedRecents,
      loadCachedRecents,
      listRecents: listRecentAttachments,
      canPrefetch: canPrefetchAttachments,
      recordRecent: recordRecentAttachment,
      pruneRecent: pruneRecentAttachment,
      verifyRecent: verifyRecentAttachment,
      acquirePreview: acquireAttachmentPreview,
    },
    uploadAttachment: (file, draftKey, sig) => {
      const key = draftKey || (omniboxRef ? omniboxRef.getActiveDraftKey() : 'omni');
      return uploadOrStageAttachment(file, key, () => backend.uploadBlob(file, sig), sig);
    },
    onRemoveAttachment: (att, draftKey) => { void dropDraftAttachment(att, draftKey); },
    onPrepareSendAttachments: async (atts, draftKey) => {
      const sid = parseSpaceDraftKey(draftKey, PRIMARY_SPACE_ID).storeId;
      const cache = getSpaceCache(sid) ?? activeOfflineCache;
      return (await loadOmniboxModule()).prepareStagedAttachmentsForSend(state, cache, atts);
    },
    onSentAttachments: (atts, draftKey) => {
      const sid = parseSpaceDraftKey(draftKey, PRIMARY_SPACE_ID).storeId;
      const cache = getSpaceCache(sid) ?? activeOfflineCache;
      void loadOmniboxModule()
        .then((om) => om.releaseDraftAttachmentPins(cache, drafts, draftKey, atts))
        .catch(() => undefined);
    },
    onRestoreAttachments: (atts, draftKey) => {
      void pinDraftAttachments(draftKey, atts);
    },
    spaces: spacesSignal,
    linkedWorkbenches: linkedWorkbenchesSignal,
    activeSpaceId,
    targetSpace,
    primaryStoreId: PRIMARY_SPACE_ID,
    onSwitchSpace: (sid) => setActiveSpace(sid, { history: 'replace' }),
    onOpenSpacePicker: (anchor) => topbar.toggleSpaceFilter(anchor),
    onOpenLinkedWorkbench: openLinkedWorkbench,
    onCloudAction: runCloudCmd,
    onSharePromote: async (req) => {
      const dest = spacesSignal.peek().find((s) => s.id === req.toSpaceId);
      if (!dest) return;
      const mod = await import('./spaces_settings.js');
      const api = mod.createHttpSpacesSettingsApi(client.fetch.bind(client) as typeof fetch);
      mod.openSharePromoteGate({
        doc,
        request: {
          fromStore: PRIMARY_SPACE_ID,
          toStore: dest.id,
          toSpaceLabel: dest.displayName,
          ...(dest.storeUid ? { toStoreUid: dest.storeUid } : {}),
          nodeId: 'draft',
          artifactKind: 'draft',
          ...(req.channel ? { channel: req.channel } : {}),
          body: req.body,
          attachments: req.attachments.map((a) => ({ id: a.blobId, name: a.name, size: a.size })),
        },
        executePromote: (input) => api.executePromote!(input),
      });
    },
    jumpToTarget: (pageId, detailId, channel) => {
      const pg = pageRegistry.peek().byId.get(pageId);
      if (!pg) return;
      const sk = activeComposer.peek()?.scopeParam ?? pg.scopeParam;
      if (detailId && pg.detailParam) {
        ensureSplitUncollapsed(pg.id);
        setParams({ view: pg.id, [pg.detailParam]: detailId }, { history: 'push' });
      } else if (channel && sk === 'channel' && pg.params.includes(sk)) {
        setParams({
          view: pg.id,
          [sk]: channel === DEFAULT_COMPOSER_CHANNEL ? '' : channel,
          ...(pg.detailParam ? { [pg.detailParam]: pageParamDefault(pg, pg.detailParam) } : {}),
        }, { history: 'push' });
      } else {
        navigateView(pg.id);
      }
      queueMicrotask(() => {
        if (!shouldSuppressAutoFocus(win)) omnibox.focus(false);
      });
    },
    signal: ac.signal,
  });
  omniboxRef = omnibox;
  if (options.loadPlugins !== false) {
    for (const ev of ['focusin', 'pointerdown', 'keydown', 'input', 'imp-input', 'imp-open-change', 'paste', 'dragenter', 'drop'] as const) {
      bottombar.omniboxHost.addEventListener(ev, kickComposer, { capture: true, passive: true, signal: ac.signal });
    }
    bottombar.omniboxHost.addEventListener('keydown', (ev: KeyboardEvent) => {
      if (ev.key !== 'Enter' || (!activeComposer.peek() && !composerPending.peek())) return;
      if (bottombar.omniboxHost.querySelector('.imp-wb-omnibox-meta')) return;
      const box = omnibox.element, inp = box.inputElement;
      if (!inp || ev.target !== inp || box.loading) return;
      if (resolveEnterKeyAction(ev, { enterNewline: prefersEnterNewline(win) }) !== 'submit') return;
      const val = inp.value;
      const m = /^>([^\s>]\S*)[ \t]+/.exec(val);
      if (!m) return;
      const hasSel = box.popupOpen && inp.hasAttribute('aria-activedescendant');
      if (hasSel && !normalizeChannelId(m[1])) return;
      ev.preventDefault();
      ev.stopPropagation();
      if (box.dispatchEvent(new CustomEvent('imp-action', {
        bubbles: true, composed: true, cancelable: true,
        detail: { id: 'submit', value: val, ...(hasSel ? { goFallback: true } : {}) },
      }))) {
        box.value = '';
      }
    }, { capture: true, signal: ac.signal });
  }

  let lastSplitPaneFocus: 'detail' | 'page' | null = null;
  let lastSplitFocusKey = '';
  const splitFocusKey = (pg: WorkbenchPageDescriptor, p: WorkbenchParams): string =>
    pg.detailParam ? `${pg.id}\0${p[pg.detailParam] ?? ''}` : '';
  viewsEl.addEventListener('focusin', (ev) => {
    const t = ev.target as Node | null;
    if (!t) return;
    const p = params.peek();
    const pg = pageRegistry.peek().byId.get(p.view);
    const entry = pg ? pageDom.get(pg.id) : undefined;
    if (!pg || !entry?.detailPane || !pg.search.detailActionId) return;
    if (entry.detailPane.contains(t)) {
      lastSplitPaneFocus = 'detail';
      lastSplitFocusKey = splitFocusKey(pg, p);
    } else if (entry.primaryPane.contains(t)) {
      lastSplitPaneFocus = 'page';
      lastSplitFocusKey = splitFocusKey(pg, p);
    }
  }, { signal: ac.signal });
  const hasDedicatedDetailScope = (pg: WorkbenchPageDescriptor | undefined): boolean =>
    Boolean(pg && pg.layout === 'split' && pg.detailParam && pg.search.enabled && pg.search.detailActionId);
  const getActiveSplitSearchScope = (pg: WorkbenchPageDescriptor, p: WorkbenchParams): 'detail' | 'page' => {
    if (!hasDedicatedDetailScope(pg)) return 'page';
    const key = splitFocusKey(pg, p);
    if (key !== lastSplitFocusKey) {
      lastSplitPaneFocus = null;
      lastSplitFocusKey = key;
    }
    const entry = pageDom.get(pg.id);
    const detailPane = entry?.detailPane ?? null;
    const ae = doc.activeElement;
    const comp = activeComposer.peek();
    const detailTargeted =
      omnibox.target.peek().kind === 'thread' &&
      comp?.targetPageId === pg.id &&
      (comp.detailParam ?? 'thread') === pg.detailParam;
    return resolvePageSearchScope({
      page: pg,
      params: p,
      viewportWidth: viewportWidth.peek(),
      detailHidden: !detailPane || isSplitDetailHidden(pg, false),
      detailFocused: Boolean(ae && detailPane?.contains(ae)) || lastSplitPaneFocus === 'detail',
      detailTargeted,
    });
  };
  const fallbackRouteFilterLabel = (): string => {
    const p = params.peek();
    const pg = pageRegistry.peek().byId.get(p.view);
    const parts: string[] = [];
    if ((p.modified === '1' || p.modified === 'true') && (pg?.filterParams.includes('modified') ?? false)) {
      parts.push('Modified');
    }
    for (const k of pg?.filterParams ?? []) {
      if (k === 'modified' || k === 'filter' || k === 'q') continue;
      const v = p[k] ?? '';
      const def = pageParamDefault(pg, k);
      if (v && v !== def) parts.push(v);
    }
    if (p.filter) parts.push(p.filter);
    if (p.q) parts.push(p.q);
    return parts.join(' \u00b7 ');
  };
  const getPrimaryViewRoot = (viewId: WorkbenchViewId): HTMLElement => {
    if (viewId === SETTINGS_PAGE_ID) return settingsPane;
    const entry = pageDom.get(viewId);
    if (!entry) return settingsPane;
    if (
      entry.detailPane
      && !entry.detailPane.hidden
      && entry.detailPane.dataset['slideState'] !== 'exiting'
      && (
        entry.primaryPane.hidden
        || (
          !hasDedicatedDetailScope(entry.page)
          && isSplitDetailOpen(entry.page, params.peek())
          && viewportWidth.peek() < (entry.page.split?.stackBelowPx ?? MOBILE_BREAKPOINT_PX)
        )
      )
    ) {
      return entry.detailPane;
    }
    return entry.primaryPane;
  };
  const navEl = bottombar.navElement, omniHost = bottombar.omniboxHost, navSig = { signal: ac.signal }, navCap = { capture: true, signal: ac.signal };
  const inNode = (el: Node, r: EventTarget | null): boolean => r instanceof Node && el.contains(r);
  const findNavBtn = (t: EventTarget | null): HTMLButtonElement | null => {
    const b = t instanceof Element ? t.closest('button[data-slot-id]') : null;
    return b instanceof HTMLButtonElement && navEl.contains(b) && !b.disabled && !b.hidden && b.getAttribute('aria-disabled') !== 'true' ? b : null;
  };
  const navBtnTarget = (b: HTMLButtonElement): string => resolveNavSlotIntentTarget(b.dataset['slotId'] ?? '');
  const onNavLeave = (ev: PointerEvent | FocusEvent): void => { const b = findNavBtn(ev.target); if (b && !inNode(b, ev.relatedTarget)) clearNavDwell(); };
  navEl.addEventListener('pointerover', (ev: PointerEvent) => {
    const b = findNavBtn(ev.target);
    if (!b) clearNavDwell();
    else if (!inNode(b, ev.relatedTarget)) scheduleNavIntentDwell(navBtnTarget(b));
  }, navSig);
  navEl.addEventListener('pointerout', onNavLeave, navSig);
  navEl.addEventListener('pointerleave', clearNavDwell, navSig);
  navEl.addEventListener('focusin', (ev: FocusEvent) => { const b = findNavBtn(ev.target); if (b) scheduleNavIntentDwell(navBtnTarget(b), 'keyboard'); }, navSig);
  navEl.addEventListener('focusout', onNavLeave, navSig);
  navEl.addEventListener('pointerdown', (ev: PointerEvent) => {
    if (ev.isPrimary === false || ev.button > 0) return;
    const b = findNavBtn(ev.target), t = b ? navBtnTarget(b) : '';
    if (t) triggerNavIntentNow(t);
  }, navCap);
  const fbBtn = shell.querySelector<HTMLButtonElement>(`#${FEEDBACK_BUTTON_ID}`);
  if (fbBtn) {
    const armFb = (s: PrefetchIntentSource) => () => { if (!fbBtn.hidden && !fbBtn.disabled && feedbackEnabled.peek()) scheduleNavIntentDwell('feedback', s); };
    fbBtn.addEventListener('pointerenter', armFb('hover'), navSig);
    fbBtn.addEventListener('pointerleave', clearNavDwell, navSig);
    fbBtn.addEventListener('focusin', armFb('keyboard'), navSig);
    fbBtn.addEventListener('focusout', clearNavDwell, navSig);
  }
  const omniGoOpen = (): boolean => { const b = omnibox.element; return b.popupOpen && (b.value ?? '').trimStart().startsWith('>'); };
  const syncOmniboxGoHighlightDwell = (): void => {
    if (!omniGoOpen()) { if (navDwellKey) clearNavDwell(); return; }
    const b = omnibox.element, ad = b.inputElement?.getAttribute('aria-activedescendant') ?? '';
    const opt = (ad ? doc.getElementById(ad) : null) ?? b.querySelector('[role="option"][data-active], [role="option"][aria-selected="true"]');
    scheduleNavIntentDwell(resolveOmniboxGoOptionTarget(opt), 'keyboard');
  };
  let observedOmniInput: HTMLElement | null = null, omniMo: MutationObserver | null = null;
  if (typeof MutationObserver === 'function') {
    const attachOmni = (): void => {
      const inp = omnibox.element.inputElement;
      if (!inp || inp === observedOmniInput) return;
      omniMo?.disconnect();
      (omniMo = new MutationObserver(syncOmniboxGoHighlightDwell)).observe(observedOmniInput = inp, { attributes: true, attributeFilter: ['aria-activedescendant', 'aria-expanded'] });
    };
    attachOmni();
    omniHost.addEventListener('focusin', attachOmni, navSig);
    omniHost.addEventListener('input', attachOmni, navSig);
    ac.signal.addEventListener('abort', () => { omniMo?.disconnect(); omniMo = null; observedOmniInput = null; }, { once: true });
  }
  const omniOpt = (t: EventTarget | null): Element | null => t instanceof Element && omniGoOpen() ? t.closest('[role="option"]') : null;
  omniHost.addEventListener('pointerover', (ev: PointerEvent) => {
    const o = omniOpt(ev.target), t = o && !inNode(o, ev.relatedTarget) ? resolveOmniboxGoOptionTarget(o) : '';
    if (t) scheduleNavIntentDwell(t);
  }, navSig);
  omniHost.addEventListener('pointerdown', (ev: PointerEvent) => {
    if (ev.isPrimary === false || ev.button > 0) return;
    const t = resolveOmniboxGoOptionTarget(omniOpt(ev.target));
    if (t) triggerNavIntentNow(t);
  }, navCap);
  omniHost.addEventListener('imp-close', clearNavDwell, navSig);

  const pageSearch = createLazyWorkbenchPageSearch({
    omnibox: omnibox.element,
    shell,
    filterBarHost: topbar.filterBarHost,
    filterBarBefore: topbar.filterBarBefore,
    getViewRoot: () => {
      const p = params.peek();
      const pg = pageRegistry.peek().byId.get(p.view);
      if (pg && hasDedicatedDetailScope(pg)) {
        const entry = pageDom.get(pg.id);
        if (entry?.detailPane && getActiveSplitSearchScope(pg, p) === 'detail') {
          return entry.detailPane;
        }
      }
      return getPrimaryViewRoot(p.view);
    },
    getViewMeta: () => {
      const p = params.peek();
      const pg = pageRegistry.peek().byId.get(p.view);
      const inDetail = Boolean(pg && getActiveSplitSearchScope(pg, p) === 'detail');
      return buildPageSearchMeta(pg, inDetail);
    },
    getScopes: (): readonly WorkbenchPageSearchScope[] => {
      const p = params.peek();
      const pg = pageRegistry.peek().byId.get(p.view);
      const entry = pg ? pageDom.get(pg.id) : undefined;
      if (pg && hasDedicatedDetailScope(pg) && entry?.detailPane && isSplitDetailOpen(pg, p) && !isSplitDetailHidden(pg, false)) {
        const detailMeta = buildPageSearchMeta(pg, true);
        const detailScope: WorkbenchPageSearchScope = {
          id: detailMeta.view,
          label: detailMeta.label,
          root: entry.detailPane,
          meta: detailMeta,
          actionId: detailSearchActionId(pg),
          filterBox: null,
        };
        if (isMobileDetail.peek()) return [detailScope];
        const pageMeta = buildPageSearchMeta(pg, false);
        return [
          detailScope,
          {
            id: pageMeta.view,
            label: pageMeta.label,
            root: entry.primaryPane,
            meta: pageMeta,
            actionId: 'filter',
            fallbackFilterLabel: fallbackRouteFilterLabel,
          },
        ];
      }
      const meta = buildPageSearchMeta(pg, false);
      return [{
        id: meta.view,
        label: meta.label,
        root: getPrimaryViewRoot(p.view),
        meta,
        actionId: 'filter',
        fallbackFilterLabel: fallbackRouteFilterLabel,
      }];
    },
    routeKey: pageSearchRouteKey,
    filterKey: computed(() => `${pageSearchFilterKey.value}\0${topbar.filterBadgeKey.value}`),
    syncVersion: pageSearchSyncVersion,
    signal: ac.signal,
  }, pageSearchHasActiveFilter);
  const wrapSettingsAwareProvider = (prov: OmniboxProvider): OmniboxProvider => ({
    ...prov,
    query: (ctx) => {
      if (!isFullSettingsSnapshot(settingsSnapshot.peek()) && ensureSettingsHydratedRef) {
        const pending = ensureSettingsHydratedRef();
        if (params.peek().view === SETTINGS_PAGE_ID) {
          return pending.then(() => (ctx.signal?.aborted ? [] : prov.query(ctx)));
        }
      }
      return prov.query(ctx);
    },
  });
  extraProviders.value = Object.freeze([
    wrapSettingsAwareProvider(pageSearch.provider),
    wrapSettingsAwareProvider(pageSearch.tagProvider),
    ...extraProviders.peek(),
  ]);
  shell.scheduleMeasure();

  registerPageSearchHost(shell, (req) => {
    const pg = pageRegistry.peek().byId.get(view.peek());
    const entry = pg ? pageDom.get(pg.id) : undefined;
    const inDetail = Boolean(entry?.detailPane?.contains(req.scopeRoot));
    const meta = buildPageSearchMeta(pg, inDetail);
    pageSearch.toggle({
      trigger: req.trigger ?? null,
      actionId: req.actionId ?? (inDetail && pg ? detailSearchActionId(pg) : 'search-scope'),
      scopeId: meta.view,
      ...(inDetail ? { filterBox: null } : {}),
      scopeRoot: req.scopeRoot,
      meta,
      syncTriggerAria: true,
    });
  }, ac.signal);

  // Flush any debounced draft write before tab reload/close so F5 restores 100% of keystrokes;
  // preserve the live DraftStore & BroadcastChannel listener when entering bfcache (`ev.persisted`).
  win?.addEventListener('pagehide', (ev: PageTransitionEvent) => {
    omnibox.flushActiveDraft();
    if (!ev.persisted) drafts.dispose();
    else drafts.flush();
  }, { signal: ac.signal });

  let settingsPersistChain: Promise<unknown> = Promise.resolve();
  let pendingSettingWrites = 0;
  let deferredSnapshot: SettingsSnapshot | null = null;
  const deferredChangedPaths = new Set<string>();
  const persistSettingOnce = async (
    path: string,
    value: unknown,
    reset = false,
  ): Promise<{
    readonly ok: boolean;
    readonly error?: string;
    readonly prevModified?: boolean;
    readonly prevValue?: unknown;
  }> => {
    try {
      if (isActionOffline()) return { ok: false, error: UNAVAILABLE_OFFLINE };
      const curFull = settingsSnapshot.peek();
      const snap = isFullSettingsSnapshot(curFull) ? curFull : (await hydrateSettings());
      if (isActionOffline()) return { ok: false, error: UNAVAILABLE_OFFLINE };
      if (!snap) return { ok: false, error: 'Settings unavailable.' };
      if (!snap.file.writable) return { ok: false, error: 'config.toml is read-only.' };
      const field = findSettingField(snap, path);
      if (!field) return { ok: false, error: `Unknown setting ${path}.` };
      if (field.locked) return { ok: false, error: field.lockReason || `${field.title} is locked.` };
      const prevModified = Boolean(field.modified);
      const prevValue = field.effectiveValue;
      const op = reset ? ({ op: 'unset', path } as const) : ({ op: 'set', path, value } as const);
      const res = await backend.settings.patchSettings(snap.file.baseHash, [op]);
      if (res.ok) {
        latestSettingsValues = null;
        settingsCommitGen += 1;
        settingsSnapshot.value = res.snapshot;
        cacheSettingsSnapshot(res.snapshot);
        if (res.changedPaths.some((p) => p.startsWith('plugins.') || p.startsWith('providers'))) {
          invalidateProvidersCache(true);
        }
        // Defer intermediate snapshots until the serialized write queue drains so newer optimistic
        // appearance changes never flash back, while still flushing if a trailing write fails.
        deferredSnapshot = res.snapshot;
        for (const cp of res.changedPaths) deferredChangedPaths.add(cp);
        return { ok: true, prevModified, prevValue };
      }
      return { ok: false, error: res.error || `Could not update ${field.title}.`, prevModified, prevValue };
    } catch (err) {
      return { ok: false, error: err instanceof Error ? err.message : 'Network error updating setting.' };
    } finally {
      pendingSettingWrites = Math.max(0, pendingSettingWrites - 1);
      if (pendingSettingWrites === 0 && deferredSnapshot) {
        const snapToApply = deferredSnapshot;
        const pathsToApply = [...deferredChangedPaths];
        deferredSnapshot = null;
        deferredChangedPaths.clear();
        applySnapshot(snapToApply, false, pathsToApply);
      }
    }
  };
  const persistSettingIfAvailable = (
    path: string,
    value: unknown,
    reset = false,
  ): Promise<{
    readonly ok: boolean;
    readonly error?: string;
    readonly prevModified?: boolean;
    readonly prevValue?: unknown;
  }> => {
    pendingSettingWrites += 1;
    const run = settingsPersistChain.then(
      () => persistSettingOnce(path, value, reset),
      () => persistSettingOnce(path, value, reset),
    );
    settingsPersistChain = run;
    return run;
  };

  let autoBrowseTargetKey: string | null = null;
  omnibox.element.addEventListener('imp-input', () => {
    autoBrowseTargetKey = null;
  }, { signal: ac.signal });
  const closeTransientOmniboxPopup = (): void => {
    if (pageSearch.open.peek()) pageSearch.close(false);
    const curKey = omniboxTargetKey(omnibox.target.peek());
    const isAutoBrowse = autoBrowseTargetKey !== null && autoBrowseTargetKey === curKey;
    autoBrowseTargetKey = null;
    if (omnibox.getDraftValue() === '?' && (omnibox.element.popupOpen || isAutoBrowse)) {
      omnibox.restoreTransientDraft();
    }
    omnibox.element.closeModal(false);
  };
  const focusOmniboxPlain = (): void => {
    if (isElementInert(omnibox.element)) return;
    closeTransientOmniboxPopup();
    omnibox.focus(false);
  };
  const switchViewSlot = (rawSlot: unknown, target?: Element | null): { readonly switched: boolean; readonly view: string } => {
    const curView = params.peek().view;
    if (isViewSwitchBlocked(target)) return { switched: false, view: curView };
    const slot = typeof rawSlot === 'number' ? rawSlot : Number(rawSlot);
    if (!Number.isInteger(slot) || slot < 1) return { switched: false, view: curView };
    const slotPage = resolvedNav.peek().pinned[slot - 1];
    if (!slotPage || slotPage.id === curView || !pageRegistry.peek().byId.has(slotPage.id)) return { switched: false, view: curView };
    closeTransientOmniboxPopup();
    navigateView(slotPage.id);
    return { switched: params.peek().view === slotPage.id, view: params.peek().view };
  };

  const cmd = (
    id: string,
    title: string,
    description: string,
    run: CommandSpec['run'],
    extra: Partial<Omit<CommandSpec, 'id' | 'title' | 'description' | 'run'>> = {},
  ): CommandSpec => ({
    id,
    title,
    description,
    category: 'Workbench',
    door: 'two-way',
    capabilities: [],
    ...extra,
    run,
  });
  const openFeedbackCmd: CommandSpec['run'] = (_args, ctx) =>
    feedback.openDialog(ctx.target instanceof HTMLElement && ctx.target.id === FEEDBACK_BUTTON_ID ? ctx.target : null);
  const NO_EXPOSE = { omnibox: false, webmcp: 'never' } as const;
  const INSPECT_EXPOSE = { omnibox: false, webmcp: 'inspect' } as const;
  const coreCommands: readonly CommandSpec[] = [
    cmd(
      'workbench.omnibox.focus',
      'Focus Omnibox',
      'Open the Omnibox command palette or focus the bottom Omnibox input.',
      () => {
        if (pageSearch.open.peek()) pageSearch.close(false);
        if (!omnibox.getDraftValue().trim()) {
          omnibox.element.openBrowse('?');
          autoBrowseTargetKey = omniboxTargetKey(omnibox.target.peek());
        } else {
          omnibox.focus(true);
        }
      },
    ),
    cmd(OMNI_INPUT_CMD, 'Focus Omnibox input', 'Focus the Omnibox input without opening the browse palette.', focusOmniboxPlain),
    cmd('omnibox.focus', 'Focus Omnibox', 'Focus the Omnibox input without opening the browse palette.', focusOmniboxPlain, { expose: NO_EXPOSE }),
    cmd('workbench.feedback.open', 'Send feedback', 'Capture a secret-masked screenshot and open Send Feedback.', openFeedbackCmd),
    cmd('ui.report_issue', 'Send feedback', 'Open Send Feedback dialog.', openFeedbackCmd, { expose: NO_EXPOSE }),
    cmd(VIEW_SLOT_CMD, 'Switch navigation view', 'Switch to the 1-based Nth pinned view in the navigation bar.', (args, ctx) => switchViewSlot(args['slot'], ctx.target), { category: 'Navigation', capabilities: ['ui.navigate'], expose: NO_EXPOSE }),
    ...VIEW_SLOT_NUMBERS.map((slot): CommandSpec =>
      cmd(`${VIEW_SLOT_CMD_PREFIX}${slot}`, `Switch to navigation view ${slot}`, `Switch to pinned navigation view ${slot}.`, (_args, ctx) => switchViewSlot(slot, ctx.target), { category: 'Navigation', capabilities: ['ui.navigate'], expose: NO_EXPOSE }),
    ),
    cmd('workbench.nav.back', 'Back', 'Return to the previous page or close the open detail view.', () => goBack(), { category: 'Navigation' }),
    cmd('workbench.space.filter', 'Filter by space', 'Open the Shared Spaces filter.', () => {
      if (!shouldShowSpaceFilter(spacesSignal.peek(), linkedWorkbenchesSignal.peek())) return { open: false };
      topbar.toggleSpaceFilter();
      return { open: topbar.isSpaceFilterOpen() };
    }, { category: 'Spaces', icon: 'users' }),
    cmd('workbench.space.clear', 'Show all spaces', 'Clear the active space filter and show All spaces.', () => {
      setActiveSpace('', { history: 'replace' });
      return { store: '' };
    }, { category: 'Spaces', icon: 'layers' }),
    cmd('workbench.space.personal', 'Switch to Personal space', 'Narrow the Workbench to Personal.', () => {
      setActiveSpace(PRIMARY_SPACE_ID, { history: 'replace' });
      return { store: PRIMARY_SPACE_ID };
    }, { category: 'Spaces', icon: 'user' }),
    cmd('workbench.space.next', 'Next space', 'Cycle to the next attached space.', () => {
      const list = spacesSignal.peek();
      if (!shouldShowSpaceFilter(list, linkedWorkbenchesSignal.peek())) return { store: '' };
      const order = ['', ...list.map((s) => s.id)];
      const cur = activeSpaceId.peek();
      const idx = order.indexOf(cur);
      const next = order[(idx + 1) % order.length] ?? '';
      setActiveSpace(next, { history: 'replace' });
      return { store: next };
    }, { category: 'Spaces', icon: 'users' }),
    cmd('workbench.space.set', 'Set active space', 'Filter the Workbench to a specific space.', (args) => {
      const raw = typeof args['store'] === 'string' ? args['store'] : '';
      setActiveSpace(raw, { history: 'replace' });
      return { store: activeSpaceId.peek() };
    }, { category: 'Spaces', expose: NO_EXPOSE }),
    cmd(
      'workbench.nav.toggle_rail',
      'Toggle navigation rail',
      'Expand or collapse the vertical navigation rail.',
      (args) => {
        const expandedArg = typeof args['expanded'] === 'boolean' ? args['expanded'] : undefined;
        const vw = win?.innerWidth ?? viewportWidth.peek();
        const prevC = railPrefs.desktopCollapsed.peek();
        const expanded = railPrefs.toggle(vw, expandedArg);
        const nextC = railPrefs.desktopCollapsed.peek();
        if (nextC !== prevC) pushNav({ c: nextC });
        return { expanded };
      },
      { category: 'Navigation', icon: 'chevron-left' },
    ),
    cmd(
      'workbench.nav.customize',
      'Customize navigation',
      'Reorder, pin, unpin, or reset navigation bar views.',
      async (_args, ctx) => {
        const anchor = ctx.target instanceof HTMLElement && ctx.target === bottombar.customizeButton
          ? ctx.target
          : bottombar.customizeButton;
        return { open: await bottombar.openCustomize(anchor) };
      },
      { category: 'Navigation', icon: 'sliders' },
    ),
    cmd('workbench.nav.reset', 'Reset navigation to default', 'Restore default navigation bar order and pinned views.', (args) => ({ reset: applyNavReset({ silent: args['silent'] === true }) }), { category: 'Navigation' }),
    cmd(
      'workbench.nav.set_pinned',
      'Pin or unpin navigation view',
      'Pin or unpin an enabled page in the shared navigation bar.',
      async (args) => {
        const id = typeof args['pageId'] === 'string' ? args['pageId'] : (typeof args['id'] === 'string' ? args['id'] : '');
        const pinned = args['pinned'] !== false;
        const res = applyNavSetPinned(id, pinned, {
          silent: args['silent'] === true,
          ...(typeof args['index'] === 'number' ? { index: args['index'] } : {}),
        });
        const ok = res.settled ? await res.settled : res.changed;
        return { changed: res.changed, pinned: navPinnedIds.peek().includes(id.trim().toLowerCase()), ok, ...(res.reason ? { reason: res.reason } : {}) };
      },
      { category: 'Navigation', expose: INSPECT_EXPOSE },
    ),
    cmd(
      'workbench.nav.move',
      'Move navigation view',
      'Move a pinned page to a new index or step it earlier/later.',
      (args) => {
        const id = typeof args['pageId'] === 'string' ? args['pageId'] : (typeof args['id'] === 'string' ? args['id'] : '');
        const silent = args['silent'] === true;
        if (args['delta'] === -1 || args['delta'] === 1) {
          return { changed: applyNavStep(id, args['delta'], { silent }) };
        }
        const toIndex = typeof args['toIndex'] === 'number' ? args['toIndex'] : Number.NaN;
        return { changed: applyNavMove(id, toIndex, { silent }) };
      },
      { category: 'Navigation', expose: INSPECT_EXPOSE },
    ),
    cmd(
      'workbench.nav.reorder',
      'Reorder navigation views',
      'Apply a new ordered list of pinned navigation page IDs.',
      (args) => {
        const order = Array.isArray(args['order'])
          ? args['order'].filter((x): x is string => typeof x === 'string')
          : [];
        return { changed: applyNavReorder(order, { silent: args['silent'] === true }) };
      },
      { category: 'Navigation', expose: INSPECT_EXPOSE },
    ),
    cmd(
      'workbench.view.settings',
      'Open Settings',
      SETTINGS_PAGE_DESCRIPTOR.description,
      (args, ctx) => {
        if (ctx.source === 'keyboard' && isViewSwitchBlocked(ctx.target)) return;
        const section = typeof args['section'] === 'string' ? args['section'] : undefined;
        const q = typeof args['q'] === 'string' ? args['q'] : undefined;
        const modified = typeof args['modified'] === 'string' ? args['modified'] : undefined;
        const hasExtra = section !== undefined || q !== undefined || modified !== undefined;
        if (ctx.source === 'keyboard') {
          if (!hasExtra && params.peek().view === SETTINGS_PAGE_ID) return;
          closeTransientOmniboxPopup();
        }
        navigateView(
          SETTINGS_PAGE_ID,
          hasExtra
            ? {
                ...(section !== undefined ? { section } : {}),
                ...(q !== undefined ? { q } : {}),
                ...(modified !== undefined ? { modified } : {}),
              }
            : undefined,
        );
      },
      { category: 'Navigation' },
    ),
    cmd(SHORTCUTS_HELP_CMD, 'Keyboard shortcuts', 'Open the Keyboard Shortcuts panel in Settings.', () => { navigateView(SETTINGS_PAGE_ID, { section: SHORTCUTS_SECTION_ID }); }),
    cmd('workbench.cloud.open', 'Set up on Cloud (Free Tier)', 'Open cloud setup or migration.', (args) => { runCloudCmd(typeof args['action'] === 'string' ? args['action'] : 'launch'); }, { category: 'Navigation', expose: INSPECT_EXPOSE }),
    cmd(
      'workbench.settings.open',
      'Open Settings',
      'Open Settings.',
      (args) => {
        const section = typeof args['section'] === 'string' ? args['section'] : undefined;
        const q = typeof args['q'] === 'string' ? args['q'] : undefined;
        navigateView(SETTINGS_PAGE_ID, {
          ...(section !== undefined ? { section } : {}),
          ...(q !== undefined ? { q } : {}),
        });
      },
      { category: 'Navigation', expose: INSPECT_EXPOSE },
    ),
    cmd(
      'workbench.navigate',
      'Navigate Workbench',
      'Navigate across enabled Workbench pages and deep-link parameters.',
      (args) => {
        const cur = params.peek();
        const reg = pageRegistry.peek();
        const rawView = typeof args['view'] === 'string' ? args['view'].trim().toLowerCase() : '';
        const hasTarget = rawView.length > 0 && isValidPageId(rawView);
        const aliasHit = hasTarget ? reg.aliasById.get(rawView) : undefined;
        const targetView: WorkbenchViewId = hasTarget
          ? (reg.byId.has(rawView)
              ? rawView
              : (aliasHit ? aliasHit.page.id : resolveDefaultPageId(reg, configuredDefaultView.peek())))
          : cur.view;
        const targetPage = reg.byId.get(targetView);
        const siblingScopeParams = !hasTarget
          ? new Set(reg.pages.flatMap((p) => (p.scopeParam ? [p.scopeParam] : [])))
          : null;
        const patch: Record<string, string> = aliasHit ? { ...aliasHit.alias.params } : {};
        for (const [key, val] of Object.entries(args)) {
          if (key === 'view' || key === 'replace' || !isValidPageParamKey(key)) continue;
          const isSiblingScope = Boolean(siblingScopeParams?.has(key));
          if (targetPage && !targetPage.params.includes(key) && !isSiblingScope) continue;
          if (typeof val === 'string') patch[key] = val;
          else if (val === null) patch[key] = isSiblingScope ? '' : pageParamDefault(targetPage, key);
        }
        const history: 'push' | 'replace' = args['replace'] === true ? 'replace' : 'push';
        if (targetPage?.detailParam && patch[targetPage.detailParam]) {
          ensureSplitUncollapsed(targetPage.id);
        }
        const hasPatchKeys = Object.keys(patch).length > 0;
        if (targetView !== cur.view) {
          navigateView(targetView, hasPatchKeys ? patch : undefined, { history });
        } else {
          setParams({ ...patch, view: targetView }, { history });
        }
      },
      { category: 'Navigation', expose: INSPECT_EXPOSE },
    ),
    cmd(
      'workbench.omnibox.insert',
      'Insert mention in Omnibox',
      'Insert text or an @mention into the bottom Omnibox and focus it.',
      (args) => {
        const raw = typeof args['mention'] === 'string'
          ? args['mention']
          : (typeof args['text'] === 'string' ? args['text'] : '');
        const handleText = raw.trim().replace(/^@+/, '');
        if (!handleText) {
          omnibox.focus(false);
          return;
        }
        omnibox.insertMention(handleText);
      },
      { expose: NO_EXPOSE },
    ),
    cmd(
      'workbench.draft.restore',
      'Restore message draft',
      'Restore a draft message and optional attachments into the Omnibox.',
      (args) => {
        const text = typeof args['text'] === 'string' ? args['text'] : '';
        const key = typeof args['key'] === 'string' ? args['key'] : '';
        const replyTo = optStr(args['replyTo']) ?? (key.startsWith('thread:') ? key.slice(7).trim() : '');
        const taskId = optStr(args['taskId']) ?? (key.startsWith('task:') ? key.slice(5).trim() : '');
        const attachments = Array.isArray(args['attachments'])
          ? (args['attachments'] as readonly OmniboxAttachment[])
          : [];
        const restoreTarget: WorkbenchOmniboxTarget = taskId
          ? Object.freeze({ kind: 'task', taskId, threadId: replyTo || null, shortId: formatThreadShortId(taskId) })
          : replyTo
            ? Object.freeze({ kind: 'thread', threadId: replyTo, shortId: formatThreadShortId(replyTo) })
            : Object.freeze({ kind: 'omni' });
        const taskTarget = taskId ? findTaskDetailPage() : null;
        const compTarget = !taskId && replyTo ? findComposerOrThreadPage() : null;
        if (
          taskId
          && taskTarget
          && (params.peek().view !== taskTarget.pageId || (params.peek()[taskTarget.detailParam] ?? '') !== taskId)
        ) {
          setParams({ view: taskTarget.pageId, [taskTarget.detailParam]: taskId }, { history: 'replace' });
        } else if (
          !taskId
          && replyTo
          && compTarget
          && (params.peek().view !== compTarget.pageId || (params.peek()[compTarget.detailParam] ?? '') !== replyTo)
        ) {
          setParams({ view: compTarget.pageId, [compTarget.detailParam]: replyTo }, { history: 'replace' });
        }
        if (attachments.length > 0) {
          return pinDraftAttachments(draftPinKey(restoreTarget), attachments).then(() => {
            omnibox.restoreDraft(restoreTarget, text, attachments);
          });
        }
        omnibox.restoreDraft(restoreTarget, text, attachments);
        return undefined;
      },
      { expose: NO_EXPOSE },
    ),
    cmd(
      'workbench.theme.set',
      'Switch theme',
      'Change theme (default, warm-paper, terminal, terminal-one-dark) or color scheme (light, dark, system).',
      (args) => {
        const val = typeof args['value'] === 'string' ? args['value'].trim().toLowerCase() : '';
        if (val === 'light' || val === 'dark' || val === 'system') {
          setUserPrefs({ colorScheme: val });
          void persistSettingIfAvailable('ui.color_scheme', val);
          return;
        }
        if (val) {
          if (listThemes().some((t) => t.id === val)) {
            setTheme({ theme: val });
            void persistSettingIfAvailable('ui.theme', val);
            return;
          }
          toast({ title: `Unknown theme "${val}"`, tone: 'warn', durationMs: 3000, document: doc });
          return;
        }
        const toggled = getResolvedTheme().scheme === 'dark' ? 'light' : 'dark';
        setUserPrefs({ colorScheme: toggled });
        void persistSettingIfAvailable('ui.color_scheme', toggled);
      },
      { category: 'Appearance', expose: { omnibox: false } },
    ),
    cmd(
      'workbench.focus.set',
      'Focus page or pane',
      'Jump focus to any enabled page, alias, or the Omnibox.',
      (args) => {
        const target = typeof args['target'] === 'string' ? args['target'].trim().toLowerCase() : '';
        if (target === 'omnibox' || !target) {
          omniboxRef?.focus(false);
          return;
        }
        const reg = pageRegistry.peek();
        const pg = reg.byId.get(target);
        if (pg && pg.focus) {
          navigateView(pg.id);
          return;
        }
        const aliasHit = reg.aliasById.get(target);
        if (aliasHit && aliasHit.page.focus && aliasHit.alias.omnibox && isPluginOmniboxEnabled(aliasHit.page)) {
          navigateView(aliasHit.page.id, { ...aliasHit.alias.params });
        }
      },
      { category: 'Navigation', door: 'read', expose: { omnibox: false } },
    ),
    cmd(
      'workbench.contrast.set',
      'Switch contrast',
      'Set contrast preference (normal, more, system).',
      (args) => {
        const val = typeof args['value'] === 'string' ? args['value'].trim().toLowerCase() : '';
        const next = (val === 'normal' || val === 'more' || val === 'system')
          ? val
          : (getResolvedTheme().contrast === 'more' ? 'normal' : 'more');
        setUserPrefs({ contrast: next });
        void persistSettingIfAvailable('ui.contrast', next);
      },
      { category: 'Appearance' },
    ),
    cmd(
      'workbench.density.set',
      'Switch density',
      'Set interface density (compact, default, comfortable).',
      (args) => {
        const val = typeof args['value'] === 'string' ? args['value'].trim().toLowerCase() : 'default';
        if (val === 'compact' || val === 'default' || val === 'comfortable') {
          setUserPrefs({ density: DENSITY_PRESETS[val as DensityPreset] });
          void persistSettingIfAvailable('ui.density', val);
        }
      },
      { category: 'Appearance' },
    ),
    cmd(
      'workbench.motion.set',
      'Switch motion',
      'Set animation motion mode (system, reduce, full).',
      (args) => {
        const val = typeof args['value'] === 'string' ? args['value'].trim().toLowerCase() : 'system';
        if (val === 'reduce') setUserPrefs({ motionScale: 0 });
        else if (val === 'full') setUserPrefs({ motionScale: 1 });
        else setUserPrefs({ motionScale: 'system' });
      },
      { category: 'Appearance', expose: { omnibox: false } },
    ),
    cmd(
      'workbench.layout.reset',
      'Reset layout',
      'Restore default split ratio, dock order, and floating state.',
      () => {
        const activeSplit = resolveActiveSplitPage(false);
        for (const pg of pageRegistry.peek().pages) {
          if (pg.layout !== 'split') continue;
          const def = defaultSplitLayout(pg);
          applySplitLayout(pg, def, pg.id === activeSplit?.id ? { label: 'Reset layout' } : undefined);
          const domEntry = pageDom.get(pg.id);
          if (domEntry && pg.split) {
            applyingLayoutAttr = true;
            try {
              domEntry.lastOpenSplitWidth = 0;
              domEntry.container.setAttribute('sizes', `${pg.split.ratios[0]} ${pg.split.ratios[1]}`);
            } finally {
              applyingLayoutAttr = false;
            }
          }
        }
        toast({ title: 'Layout reset', tone: 'neutral', durationMs: 2000, document: doc });
      },
    ),
    cmd(
      'workbench.layout.swap',
      'Swap panes',
      'Swap primary and detail split pane positions.',
      () => {
        const pg = resolveActiveSplitPage(true);
        if (!pg) return;
        const cur = getSplitLayout(pg, false);
        applySplitLayout(pg, { ...cur, swapped: !cur.swapped }, { label: `Swap ${pg.title} panes` });
      },
    ),
    cmd(
      'workbench.layout.float',
      'Float detail pane',
      'Toggle floating overlay mode for the split detail pane.',
      () => {
        const pg = resolveActiveSplitPage(true);
        if (!pg) return;
        const cur = getSplitLayout(pg, false);
        applySplitLayout(pg, { ...cur, floating: !cur.floating, detailCollapsed: false }, { label: `Toggle floating ${pg.detailTitle || 'detail'}` });
      },
    ),
    cmd(
      'workbench.layout.command',
      'Layout command',
      'Run layout action (reset, swap, float, rail).',
      async (args) => {
        const action = typeof args['action'] === 'string' ? args['action'].trim().toLowerCase() : 'reset';
        if (action === 'swap') await dispatcher.dispatch('workbench.layout.swap', {}, { source: 'omnibox' });
        else if (action === 'float') await dispatcher.dispatch('workbench.layout.float', {}, { source: 'omnibox' });
        else if (action === 'rail') await dispatcher.dispatch('workbench.nav.toggle_rail', {}, { source: 'omnibox' });
        else await dispatcher.dispatch('workbench.layout.reset', {}, { source: 'omnibox' });
      },
      { expose: NO_EXPOSE },
    ),
    cmd(
      'workbench.actions.move_create',
      'Move create button',
      'Reposition or reorder the active page create button (default: before refresh).',
      (args) => {
        const targetView = typeof args['view'] === 'string' && isValidPageId(args['view'])
          ? args['view']
          : view.peek();
        const rawPlacement = args['placement'];
        const placement = isTopbarCreatePlacement(rawPlacement) ? rawPlacement : undefined;
        const hasOrder = Array.isArray(args['order']);
        if (rawPlacement !== undefined && !placement) {
          return { changed: false, placement: actionLayouts.get(targetView)?.createPlacement ?? DEFAULT_CREATE_PLACEMENT };
        }
        if (!placement && !hasOrder) {
          return { opened: topbar.openActionMenu() };
        }
        const cur = actionLayouts.get(targetView);
        const list = stripSearchViewActions(viewToolbars.peek()[targetView]?.actions ?? EMPTY_VIEW_ACTIONS);
        const next = hasOrder
          ? normalizeTopbarActionLayout({
              createPlacement: placement ?? cur?.createPlacement,
              order: args['order'],
            })
          : placement
            ? setTopbarCreatePlacement(list, cur, placement)
            : cur;
        const changed = applyActionLayout(
          targetView,
          next,
          placement === DEFAULT_CREATE_PLACEMENT && next === null ? 'reset' : 'move',
        );
        return { changed, placement: next?.createPlacement ?? DEFAULT_CREATE_PLACEMENT };
      },
      { icon: 'plus' },
    ),
    cmd(
      'workbench.actions.reset',
      'Reset page actions',
      'Restore default page action order with create before refresh.',
      (args) => {
        if (args['all'] === true) {
          const prev = actionLayouts.layouts.peek();
          if (Object.keys(prev).length === 0) return { reset: false };
          actionLayouts.clear();
          recordActionLayoutUndo(
            'workbench.actions.reset',
            'Page actions reset to default',
            () => { actionLayouts.replaceAll(prev); },
            () => { actionLayouts.clear(); },
          );
          return { reset: true };
        }
        const targetView = typeof args['view'] === 'string' && isValidPageId(args['view'])
          ? args['view']
          : view.peek();
        return { reset: applyActionLayout(targetView, null, 'reset') };
      },
    ),
    cmd(
      'workbench.refresh',
      'Refresh',
      'Refresh the active Workbench surface.',
      async () => {
        readCache?.noteSseResync(state.sync.peek().storeId || storeId);
        const cur = params.peek().view;
        if (cur === SETTINGS_PAGE_ID) {
          await hydrateSettings();
          return;
        }
        const hook = pageHooks.peek().get(cur);
        if (hook?.onRefresh) {
          await hook.onRefresh();
          return;
        }
        if (!isClientOffline()) {
          await Promise.all([
            hydrateBootstrap(),
            liveSync ? refreshActiveEdgeScopes(lastSeq.peek(), true) : Promise.resolve(),
          ]);
          emitTransportResync?.();
        }
      },
    ),
    cmd('workbench.reload', 'Reload UI', 'Clear stale caches and reload the latest Impromptu UI.', async () => { await hotReload.manualReload(); }),
    cmd('ui.undo', 'Undo', 'Undo the last reversible action.', async () => { await dispatcher.undoStack.undo(); }),
    cmd('ui.redo', 'Redo', 'Redo the last undone action.', async () => { await dispatcher.undoStack.redo(); }),
  ];
  for (const spec of coreCommands) {
    dispatcher.registerCommand(null, spec, ac.signal);
  }
  const pageCommandAborts = new Map<string, { readonly key: string; readonly abort: AbortController }>();
  const syncDynamicPageCommands = (reg: WorkbenchPageRegistry): void => {
    const want = new Set<string>();
    for (const pg of reg.pages) {
      if (pg.id === SETTINGS_PAGE_ID) continue;
      want.add(pg.id);
      const exposeOmnibox = isPageOmniboxEnabled(pg);
      const key = `${pg.id}|${pg.title}|${pg.description}|${exposeOmnibox}|${pg.params.join(',')}|${pg.unwindParams.join(',')}|${pg.scopeParam ?? ''}|${pg.detailParam ?? ''}|${JSON.stringify(pg.paramDefaults)}`;
      const existing = pageCommandAborts.get(pg.id);
      if (existing && existing.key === key) continue;
      existing?.abort.abort();
      const cac = new AbortController();
      dispatcher.registerCommand(
        null,
        {
          id: `workbench.view.${pg.id}`,
          title: `Go to ${pg.title}`,
          description: pg.description || `Open ${pg.title}.`,
          category: 'Navigation',
          door: 'two-way',
          capabilities: [],
          ...(exposeOmnibox ? {} : { expose: { omnibox: false } }),
          run: (args) => {
            const extra: Record<string, string> = {};
            let hasExtra = false;
            for (const pk of pg.params) {
              const v = args[pk];
              if (typeof v === 'string') {
                extra[pk] = pk === 'q' ? v : v.trim();
                hasExtra = true;
              }
            }
            if (hasExtra) {
              // Switching primary `tab` or opening via explicit args clears stale sub-detail unwind params not explicitly supplied.
              for (const uk of pg.unwindParams) {
                if (extra[uk] === undefined) extra[uk] = pageParamDefault(pg, uk);
              }
              if (pg.scopeParam === undefined && extra['tab'] && pg.params.includes('scope') && extra['scope'] === undefined) {
                extra['scope'] = pageParamDefault(pg, 'scope');
              }
              if (pg.detailParam && extra[pg.detailParam]) ensureSplitUncollapsed(pg.id);
            }
            navigateView(pg.id, hasExtra ? extra : undefined);
          },
        },
        cac.signal,
      );
      pageCommandAborts.set(pg.id, { key, abort: cac });
    }
    for (const [id, entry] of [...pageCommandAborts]) {
      if (!want.has(id)) {
        entry.abort.abort();
        pageCommandAborts.delete(id);
      }
    }
  };
  syncDynamicPageCommands(pageRegistry.peek());
  ac.signal.addEventListener('abort', () => {
    for (const entry of pageCommandAborts.values()) entry.abort.abort();
    pageCommandAborts.clear();
  }, { once: true });
  if (hasSwitcher) {
    dispatcher.registerCommand(null, {
      id: 'workbench.switch_server',
      title: 'Switch server',
      description: 'Open the companion app server switcher.',
      category: 'Workbench',
      door: 'two-way',
      capabilities: [],
      run: () => {
        platformAdapter.openInstanceSwitcher();
      },
    }, ac.signal);
  }

  // --- Human-only Computer Use host command stubs; runner loads lazily from aux_views (specs/computer-use.md) ---
  const CU_ID = 'computer', CU_EXP = { omnibox: false, webmcp: 'never' } as const,
    CU_SC_KEYS = 'pause toggle_takeover stop_session toggle_a11y_inspector refresh_frame'.split(' '),
    cuEnabled = (): boolean => !disabledPlugins.peek().includes(CU_ID) && manifestEntries.peek().some((e) => e.name === CU_ID),
    cuPid = (): string | undefined => pageRegistry.peek().pages.find((p) => p.plugin === CU_ID)?.id,
    cuChords = (): JsonObject => Object.fromEntries(CU_SC_KEYS.map((k) => [k, keyEngine.chordsFor(`${CU_ID}.${k}`)[0] ?? ''])),
    cuBlocks = (): Iterable<ImpFrame> => doc.querySelectorAll?.<ImpFrame>(`imp-frame[data-block-kind="${CU_ID}.watch"]`) ?? [],
    cuPush = (b: boolean, s?: JsonObject): void => {
      const p = cuPid(), cur = params.peek(),
        ex: JsonObject = { _chords: cuChords(), ...(b && { _rev: ++cuRev }), ...(s && { _snap: s }) },
        m: JsonObject = p && cur.view === p ? { ...paramsToJsonObject(cur), ...ex } : ex;
      if (p) for (const f of activeFrameHandles.values()) if (f.pageId === p) try { f.frame.sendParams(m); } catch { /* ignore */ }
      for (const f of cuBlocks()) if (f.hostBridge === cuFrameBridgeRef && !f.capabilities?.tainted) try { f.sendParams(ex); } catch { /* ignore */ }
    },
    wipeComputer = (rm = true): void => {
      cuH?.wipe(); abortComputerConfirm?.(); cuOff = false;
      const p = cuPid() ?? CU_ID;
      for (const [k, f] of [...activeFrameHandles]) if (f.pageId === p) {
        try { f.frame.sendParams({ _wipe: true }); } catch { /* ignore */ }
        if (rm) { unmountSlot(k); activeFrameHandles.delete(k); f.frame.remove(); }
      }
      for (const f of cuBlocks()) {
        try { f.sendParams({ _wipe: true }); } catch { /* ignore */ }
        if (rm) f.remove();
      }
    },
    getCu = async () => {
      const m = await loadAux();
      return (cuH ??= m.createComputerHost({
        client: rawClient, basePath: basePath || client.baseUrl, rpcBase: `/api/${CU_ID}`, toasts: navToasts,
        off: () => signedOut || isActionOffline(),
        params: () => params.peek() as Record<string, unknown>,
        setParams: (p) => { if (params.peek().view === cuPid()) setParams(p, { history: 'replace' }); },
        chords: cuChords, push: cuPush,
        onUnauth: () => { wipeComputer(); void activeOfflineCache.handleAuthRequired().catch(() => {}); },
      }));
    },
    syncComputerCommands = (): void => {
      if (!cuEnabled()) { if (cuAc) { cuAc.abort(); cuAc = null; wipeComputer(); } return; }
      if (cuAc) return;
      const cac = (cuAc = new AbortController()), ds = pluginShortcuts.peek();
      for (const k of [...CU_SC_KEYS, 'resume', 'takeover_input', 'approve', 'deny']) {
        const id = `${CU_ID}.${k}`, title = ds.find((d) => d.command === id)?.title || k,
          ow = k === 'stop_session' || k === 'approve';
        dispatcher.registerCommand(null, {
          id, title, description: title, category: 'Computer',
          door: k === 'refresh_frame' ? 'read' : ow ? 'one-way' : 'two-way',
          capabilities: ['plugin.action:computer'], expose: CU_EXP,
          ...(ow && { confirm: (a, c) => { if (!cuH) throw new Error('Not cached'); return cuH.confirm(k, a, c); } }),
          run: async (a, c) => (await getCu()).run(k, a, c),
        }, cac.signal);
      }
    };
  let cuAc: AbortController | null = null, cuH: ReturnType<LazyAuxViewsModule['createComputerHost']> | null = null, cuRev = 0, cuOff = false;
  wipeComputerRef = () => wipeComputer();
  resolveComputerConfirmRef = (intent) => cuH?.resolveConfirm(intent) ?? null;
  dispatcher.registerCommand(null, {
    id: 'agent.stop_driving', title: 'Stop agent driving', description: 'Stop agent driving',
    category: 'Workbench', door: 'two-way', capabilities: [], expose: CU_EXP,
    run: async (_a, c) => {
      if (c.source !== 'pointer' && c.source !== 'keyboard' && c.source !== 'omnibox') throw new Error('Forbidden source');
      const aborted = dispatcher.stopAgentDriving();
      if (cuEnabled() && !isActionOffline()) await getCu().then((h) => h.run('pause_all', {}, c), () => {});
      return { aborted };
    },
  }, ac.signal);
  ac.signal.addEventListener('abort', () => { cuAc?.abort(); cuAc = null; wipeComputer(false); }, { once: true });

  // --- Unified plugin-owned keymap (`[[ui.shortcuts]]` < `[ui.shortcuts.plugins.<p>]`) ---
  let bindingAbort: AbortController | null = null;
  let slotCmdAbort: AbortController | null = null;
  let lastSlotCmdSig = '';
  let lastKeymapSig = '';
  let lastShortcutOverrides: ShortcutOverrides | undefined;
  let currentKeymap!: ResolvedWorkbenchKeymap;
  const syncManifestSlotCommands = (decls: readonly WorkbenchPluginShortcutDecl[]): void => {
    const slots = decls.flatMap((d) => {
      const sl = shortcutNavSlot(d);
      return sl === null ? [] : [[d, sl] as const];
    });
    const sig = slots.map(([d, sl]) => `${d.command}:${sl}:${d.title ?? ''}`).join('\0');
    if (sig === lastSlotCmdSig) return;
    lastSlotCmdSig = sig;
    slotCmdAbort?.abort();
    if (!slots.length) { slotCmdAbort = null; return; }
    const sac = (slotCmdAbort = new AbortController());
    for (const [d, sl] of slots) {
      const title = d.title || `Switch to view ${sl}`;
      dispatcher.registerCommand(null, {
        id: d.command,
        title,
        description: d.description || title,
        category: 'Navigation',
        door: 'two-way',
        capabilities: ['ui.navigate'],
        expose: { webmcp: 'never' },
        run: (_a, ctx) => navController.switchSlot(sl, ctx.target),
      }, sac.signal);
    }
  };
  ac.signal.addEventListener('abort', () => { bindingAbort?.abort(); slotCmdAbort?.abort(); }, { once: true });
  const applyShortcutOverrides = (overrides?: ShortcutOverrides): void => {
    lastShortcutOverrides = overrides;
    const decls = pluginShortcuts.peek();
    syncManifestSlotCommands(decls);
    syncComputerCommands();
    bindingAbort?.abort();
    const bac = (bindingAbort = new AbortController());
    const resolved = resolveWorkbenchKeymap(overrides, platform, decls, disabledPlugins.peek());
    currentKeymap = resolved;
    keyEngine.setPreset(resolved.preset);
    keyEngine.setChordTimeout(overrides?.chordTimeoutMs ?? DEFAULT_CHORD_TIMEOUT_MS);
    keyEngine.setSingleKeyPrefixesEnabled(resolved.needsSingleKeyPrefix);
    keyEngine.register(resolved.registrations, { signal: bac.signal });
    const arrDiff = (a: readonly string[], b: readonly string[]): boolean => a.length !== b.length || a.some((c, i) => c !== b[i]);
    const liveSlots = resolved.slotCommands.map((cmd) => (cmd ? (keyEngine.chordsFor(cmd)[0] ?? '') : ''));
    const escSet = new Set<string>(['Mod+Period']);
    const addEsc = (set: Set<string>, cmds: readonly string[]): void => {
      for (const cmd of cmds) {
        if (!cmd) continue;
        for (const c of keyEngine.chordsFor(cmd)) {
          if (c && !c.includes(' ') && chordHasPrimaryMod(c)) set.add(c);
        }
      }
    };
    addEsc(escSet, [OMNI_FOCUS_CMD, OMNI_INPUT_CMD, FEEDBACK_OPEN_CMD, SETTINGS_VIEW_CMD, SHORTCUTS_HELP_CMD, 'agent.stop_driving', ...resolved.slotCommands]);
    const cuOn = cuEnabled(), cuSet = new Set<string>(escSet);
    if (cuOn) addEsc(cuSet, CU_SC_KEYS.map((k) => `${CU_ID}.${k}`));
    const nextEsc = [...escSet].sort(), nextCuEsc = cuOn ? [...cuSet].sort() : nextEsc;
    batch(() => {
      openFeedbackChord.value = keyEngine.chordsFor(FEEDBACK_OPEN_CMD)[0] ?? '';
      openSettingsChord.value = keyEngine.chordsFor(SETTINGS_VIEW_CMD)[0] ?? '';
      if (arrDiff(liveSlots, viewSlotChords.peek())) viewSlotChords.value = Object.freeze(liveSlots);
      if (arrDiff(nextEsc, frameEscapeChords.peek())) frameEscapeChords.value = Object.freeze(nextEsc);
      if (arrDiff(nextCuEsc, cuFrameEscapeChords.peek())) cuFrameEscapeChords.value = Object.freeze(nextCuEsc);
      userBindings.value = overrides?.bindings ?? Object.freeze({});
    });
    const kmSig = JSON.stringify([resolved.preset, resolved.needsSingleKeyPrefix, resolved.registrations]);
    if (kmSig !== lastKeymapSig) {
      lastKeymapSig = kmSig;
      try { doc.dispatchEvent(new CustomEvent('imp-workbench-keymap')); } catch { /* ignore */ }
      if (cuOn) cuPush(false);
    }
  };
  applyShortcutOverrides();

  const activeBindings = (layer: 'builtin' | 'user' | 'all' = 'all'): readonly string[] =>
    layer === 'builtin' ? currentKeymap.builtinChords : layer === 'user' ? currentKeymap.userChords : currentKeymap.allChords;

  const isNonEmptyEditable = (el: Element | null): el is HTMLElement => {
    if (!el || !isEditableElement(el)) return false;
    const tag = el.tagName.toLowerCase();
    if (tag === 'select') return true;
    if (tag === 'input' || tag === 'textarea') {
      const inp = el as HTMLInputElement | HTMLTextAreaElement;
      return !inp.readOnly && (inp.value ?? '').length > 0;
    }
    if ((el as HTMLElement).isContentEditable || el.hasAttribute('contenteditable')) {
      return (el.textContent ?? '').length > 0;
    }
    return false;
  };

  const dismissActiveDetailOnEscape = (): boolean => {
    const p = params.peek();
    const reg = pageRegistry.peek();
    const pg = reg.byId.get(p.view);
    if (pg) {
      if (isSplitDetailOpen(pg, p) && closeSplitDetail(pg)) return true;
      if (collectPageEscapeUnwindKeys(pg, p).length > 0 && unwindPageDetail(p, pg, { preserveFilters: true, allowStackBack: true })) {
        return true;
      }
    }
    const hs = headlessStage.peek();
    if (hs?.detailWidget && headlessStageEligible() && (p['thread'] ?? '')) {
      return closeDetailOnTarget(p.view, 'thread');
    }
    if (!pg && (p['thread'] ?? '').length > 0) {
      return closeDetailOnTarget(p.view, 'thread');
    }
    return false;
  };

  const isFilterInputElement = (el: Element | null): boolean => {
    if (!el) return false;
    if (el.closest?.('imp-filter-box, imp-input[type="search"], [data-imp-filter-input]')) return true;
    return el.tagName.toLowerCase() === 'input' && (el as HTMLInputElement).type === 'search';
  };

  function handleWorkbenchEscape(fromFrame = false, sourceEl: Element | null = null): boolean {
    if (topbar.isSpaceFilterOpen()) {
      topbar.closeSpaceFilter();
      return true;
    }
    const activeEl = fromFrame ? sourceEl : doc.activeElement;
    const hasOverlay = hasOpenOverlay(doc) || Boolean(doc.querySelector?.(ESCAPE_OVERLAY_SELECTOR));
    const topLayer = getTopFocusLayer(doc);
    const omniboxPopupOpen = Boolean(
      omnibox.element.popupOpen
      || omnibox.element.hasAttribute('open')
      || omnibox.element.querySelector?.('[data-part="input"][aria-expanded="true"]'),
    );
    const pageSearchOpen = pageSearch.open.peek();
    const constructOpen = Boolean(constructHostRef?.isOpen());
    const constructFocused = Boolean(constructOpen && activeEl && constructHostRef?.element.contains(activeEl));
    const constructTarget = constructOpen ? (constructHostRef?.activeTarget() ?? null) : null;
    const nonEmptyEditable = !fromFrame && isNonEmptyEditable(activeEl);
    const filterInputFocused = !fromFrame && isFilterInputElement(activeEl);
    const p = params.peek();
    const pg = pageRegistry.peek().byId.get(p.view);
    const hs = headlessStage.peek();
    const entry = pg ? pageDom.get(pg.id) : undefined;
    const splitDetailOpen = isSplitDetailOpen(pg, p);
    const detailRoot = pg && entry?.detailPane && splitDetailOpen && !isSplitDetailHidden(pg, false) && !entry.detailPane.hidden
      ? entry.detailPane
      : null;
    const primaryRoot = p.view === SETTINGS_PAGE_ID ? settingsPane : (entry?.primaryPane ?? getPrimaryViewRoot(p.view));
    const detailScopeId = pg && pg.layout === 'split' ? buildPageSearchMeta(pg, true).view : null;
    const detailPillFocused = Boolean(
      detailScopeId && activeEl?.closest?.('[data-part="active-filter"]')?.getAttribute('data-scope-id') === detailScopeId,
    );
    const detailStacked = isMobileDetail.peek() || viewportWidth.peek() < (pg?.split?.stackBelowPx ?? MOBILE_BREAKPOINT_PX);
    const detailFocused = Boolean(detailRoot && (detailStacked || detailPillFocused || (activeEl && detailRoot.contains(activeEl))));
    const detailFilterActive = Boolean(detailRoot && pageSearch.hasActiveFilter(detailRoot));
    const primaryCtrlActive = pageSearch.hasActiveFilter(primaryRoot);
    const routeFilterKeys = pageSearch.hasFilterController(primaryRoot)
      ? ([] as readonly string[])
      : collectPageEscapeFilterKeys(pg, p);
    const primaryFilterActive = primaryCtrlActive || routeFilterKeys.length > 0;
    const action = resolveWorkbenchEscapeAction({
      topLayer,
      hasOverlay,
      omniboxPopupOpen,
      pageSearchOpen,
      constructOpen,
      constructFocused,
      constructTarget,
      nonEmptyEditable,
      filterInputFocused,
      page: pg,
      params: p,
      splitDetailOpen,
      headlessDetailOpen: Boolean(hs?.detailWidget && headlessStageEligible() && (p['thread'] ?? '')),
      detailFocused,
      detailFilterActive,
      primaryFilterActive,
    });
    if (hasOverlay || (topLayer !== 'base' && topLayer !== 'pane')) return false;
    if (action.kind === 'close_page_search') {
      pageSearch.close(true);
      return true;
    }
    if (omniboxPopupOpen) {
      if (fromFrame) {
        omnibox.element.closeModal();
        return true;
      }
      return false;
    }
    if (constructOpen && (constructFocused || constructTarget === 'tab')) {
      if (action.kind === 'blur_editable') {
        if (activeEl instanceof HTMLElement) activeEl.blur();
        return true;
      }
      return Boolean(constructHostRef?.dismissActive());
    }
    const escEv = new CustomEvent(WORKBENCH_ESCAPE_EVENT, {
      cancelable: true,
      detail: { view: p.view, nonEmptyEditable: nonEmptyEditable && !filterInputFocused },
    });
    doc.dispatchEvent(escEv);
    if (escEv.defaultPrevented) {
      if (!fromFrame) recoverFilterFocus(doc, activeEl, detailFocused && detailRoot ? detailRoot : primaryRoot);
      return true;
    }
    if (action.kind === 'blur_editable') {
      if (activeEl instanceof HTMLElement) activeEl.blur();
      return true;
    }
    if (action.kind === 'clear_filter') {
      const targetRoot = action.scope === 'detail' ? detailRoot : primaryRoot;
      if (targetRoot && pageSearch.clearFilter(targetRoot, { restoreFocus: !fromFrame, reason: 'escape' })) {
        return true;
      }
      if (action.scope === 'primary' && routeFilterKeys.length > 0) {
        const patch: Record<string, string> = {};
        for (const k of routeFilterKeys) patch[k] = pg ? pageParamDefault(pg, k) : '';
        setParams(patch, { history: 'replace' });
        if (!fromFrame) recoverFilterFocus(doc, activeEl, primaryRoot);
        return true;
      }
      return false;
    }
    if (action.kind === 'unwind_detail') return dismissActiveDetailOnEscape();
    if (action.kind === 'dismiss_construct') return Boolean(constructHostRef?.dismissActive());
    if (
      !fromFrame
      && !nonEmptyEditable
      && activeEl instanceof HTMLElement
      && isEditableElement(activeEl)
      && activeEl.closest('imp-omnibox, imp-composer')
    ) {
      activeEl.blur();
      return true;
    }
    if (activeSpaceId.peek()) {
      setActiveSpace('', { history: 'replace' });
      return true;
    }
    return false;
  }

  doc.addEventListener('keydown', (ev: KeyboardEvent) => {
    if (
      ev.key !== 'Escape'
      || ev.defaultPrevented
      || isImeComposing(ev)
      || ev.metaKey
      || ev.ctrlKey
      || ev.altKey
      || ev.shiftKey
    ) {
      return;
    }
    if (handleWorkbenchEscape(false)) ev.preventDefault();
  }, { signal: ac.signal });

  const refreshViewport = (): void => {
    const w = win?.innerWidth ?? 1440;
    const kbThr = typeof shell.kbThreshold === 'number' ? shell.kbThreshold : KB_INSET_THRESHOLD_PX;
    const kbOn = Boolean(shell.keyboardOpen?.peek?.()) || shell.hasAttribute('data-kb-open') || readInsetKbPx(doc, win, shell) >= kbThr;
    batch(() => {
      viewportWidth.value = w;
      viewportMode.value = resolveViewportTier(w);
      keyboardOpen.value = kbOn;
    });
  };
  refreshViewport();
  if (shell.keyboardOpen) {
    effect(() => {
      void shell.keyboardOpen.value;
      untrack(refreshViewport);
    }, { signal: ac.signal });
  }
  attachKeyboardScrollDismiss(shell, { signal: ac.signal });

  if (win) {
    win.addEventListener('resize', refreshViewport, { signal: ac.signal, passive: true });
    win.visualViewport?.addEventListener('resize', refreshViewport, { signal: ac.signal, passive: true });
    win.visualViewport?.addEventListener('scroll', refreshViewport, { signal: ac.signal, passive: true });
    win.addEventListener('error', (ev: ErrorEvent) => {
      pushError(ev.message || String(ev.error ?? 'Error'));
    }, { signal: ac.signal });
    win.addEventListener('unhandledrejection', (ev: PromiseRejectionEvent) => {
      const r: unknown = ev.reason;
      pushError(r instanceof Error ? r.message : String(r ?? 'Unhandled rejection'));
    }, { signal: ac.signal });
    win.addEventListener('offline', () => {
      sseLive = false;
      syncPhase.value = 'offline';
    }, { signal: ac.signal });
    win.addEventListener('online', () => {
      if (forcedOffline) return;
      syncPhase.value = 'live';
      state.retryNow();
      triggerStylesheetRecovery(true);
      if (liveSync) void hotReload.checkVersionOnResume();
      if (bootstrapFailed) void hydrateBootstrap();
      retryActiveFailedPlugin();
    }, { signal: ac.signal });
    // `<link>` resource load errors do not bubble; capture them so failed stylesheets are recorded
    // and recovered (and native iOS shell warming is notified when active).
    win.addEventListener('error', (ev: Event) => {
      cssRecovery.handleLinkError(ev.target);
      if (!hasShellWarm) return;
      const target = ev.target;
      if (!(target instanceof Element)) return;
      const tag = target.tagName;
      if (tag !== 'SCRIPT' && tag !== 'LINK' && tag !== 'IMG') return;
      const rawUrl = tag === 'LINK' ? target.getAttribute('href') : target.getAttribute('src');
      if (!rawUrl) return;
      void loadIosShellWarmModule().then((m) => {
        if (!ac.signal.aborted && m.classifyWarmAssetUrl(rawUrl, win.location?.origin ?? '', basePath, 'ui')) {
          void iosWarmer?.reportNeedsRewarm('missing_asset');
        }
      }).catch(() => undefined);
    }, { capture: true, signal: ac.signal });
    if (isNativeHost) {
      void loadIosShellWarmModule().catch(() => undefined);
      doc.addEventListener('click', (ev: MouseEvent) => {
        if (ev.defaultPrevented || ev.button !== 0) return;
        const anchor = ev.target instanceof Element ? ev.target.closest('a[href]') : null;
        if (!(anchor instanceof HTMLAnchorElement)) return;
        const href = anchor.getAttribute('href') ?? '';
        const tgt = anchor.getAttribute('target') ?? '';
        const dl = anchor.hasAttribute('download');
        const orig = win.location?.origin ?? '';
        const trusted = ev.isTrusted;
        if (iosWarmMod) {
          const decision = iosWarmMod.classifyNativeLinkClick(href, tgt, dl, orig, basePath);
          if (decision.action === 'allow') return;
          ev.preventDefault();
          if (decision.action === 'open' && trusted) void platformAdapter.openExternal(decision.url);
          return;
        }
        if (href.startsWith('#')) return;
        ev.preventDefault();
        void loadIosShellWarmModule().then((m) => {
          if (ac.signal.aborted) return;
          const decision = m.classifyNativeLinkClick(href, tgt, dl, orig, basePath);
          if (decision.action === 'open' && trusted) void platformAdapter.openExternal(decision.url);
        }).catch(() => undefined);
      }, { signal: ac.signal });
    }
  }

  if (typeof MutationObserver === 'function') {
    const readKbAttrKey = (): string =>
      `${doc.documentElement.style.getPropertyValue('--imp-inset-kb')}|${shell.style.getPropertyValue('--imp-inset-kb')}|${shell.hasAttribute('data-kb-open') ? '1' : '0'}`;
    let lastKbAttrKey = readKbAttrKey();
    const mo = new MutationObserver(() => {
      const next = readKbAttrKey();
      if (next === lastKbAttrKey) return;
      lastKbAttrKey = next;
      refreshViewport();
    });
    mo.observe(doc.documentElement, { attributes: true, attributeFilter: ['style'] });
    mo.observe(shell, { attributes: true, attributeFilter: ['style', 'data-kb-open'] });
    ac.signal.addEventListener('abort', () => mo.disconnect(), { once: true });
  }

  const mountPageStateCard = (
    host: HTMLElement,
    kind: 'empty' | 'offline' | 'error',
    title: string,
    description: string,
    action?: { readonly label: string; readonly ariaLabel?: string; readonly onActivate: () => void | Promise<unknown> },
  ): void => {
    const wrap = doc.createElement('div');
    wrap.className = 'imp-wb-placeholder';
    const sc = doc.createElement('imp-state-card') as ImpStateCard;
    sc.kind = kind;
    sc.title = title;
    sc.description = description;
    if (action) {
      const btn = doc.createElement('imp-button') as ImpButton;
      btn.variant = 'primary';
      btn.size = 'sm';
      btn.dataset['slot'] = 'actions';
      btn.dataset['action'] = 'retry-plugin';
      btn.setAttribute('aria-label', action.ariaLabel ?? action.label);
      btn.textContent = action.label;
      btn.addEventListener('imp-action', () => {
        if (btn.loading) return;
        btn.loading = true;
        void Promise.resolve(action.onActivate()).finally(() => {
          if (btn.isConnected) btn.loading = false;
        });
      });
      sc.append(btn);
    }
    wrap.append(sc);
    host.replaceChildren(wrap);
  };

  const mountPageSlotFallback = (
    pg: WorkbenchPageDescriptor,
    title: string,
    host: HTMLElement,
    pluginFailed: boolean,
    offline: boolean,
  ): void => {
    if (pluginFailed && pg.plugin !== 'workbench') {
      mountPageStateCard(
        host,
        offline ? 'offline' : 'error',
        offline ? `${title} unavailable offline` : `Unable to load ${title}`,
        offline ? 'Reconnect and retry.' : 'Plugin module failed to load. Retry to load in place.',
        {
          label: 'Retry',
          ariaLabel: `Retry loading ${title}`,
          onActivate: () => retryPluginByNameRef?.(pg.plugin),
        },
      );
      return;
    }
    mountPageStateCard(host, 'empty', title, `No ${title} widget registered yet.`);
  };

  interface SlotMountState {
    abort: AbortController;
    cleanup: (() => void) | null;
    customFn: WorkbenchWidgetMount | undefined;
    fallbackKey: string;
    pageId?: string | null;
    host?: HTMLElement;
  }
  const mountedSlots = new Map<string, SlotMountState>();
  let mountedSettings: MountedWorkbenchSettings | null = null;
  refreshSettingsVersionsRef = (force) => {
    if (!mountedSettings || ac.signal.aborted) return;
    if (params.peek().view === SETTINGS_PAGE_ID) {
      versionsDirty = false;
      void mountedSettings.refreshVersions(force);
    } else {
      versionsDirty = true;
    }
  };
  const settingsQuery = computed(() => (params.value.view === SETTINGS_PAGE_ID ? (params.value['q'] ?? '') : ''));
  const settingsModified = computed(() => params.value['modified'] === '1' || params.value['modified'] === 'true');
  const settingsSection = computed(() => params.value['section'] ?? '');

  const unmountSlot = (id: string): void => {
    const prev = mountedSlots.get(id);
    if (!prev) return;
    mountedSlots.delete(id);
    unregisterSlotPanes(id);
    try { prev.cleanup?.(); } catch { /* ignore */ }
    prev.abort.abort();
  };

  const lacksDirectFeedbackFields = (snap: SettingsSnapshot | null): boolean =>
    !snap || (
      snap.file?.path === 'policy:store.settings'
      && !hasConfiguredFeedbackDestination(snap)
      && !findSettingField(snap, 'ui.feedback.channel')
    );

  const computeFeedbackAllowed = (snap: SettingsSnapshot | null, configEnabled?: boolean): boolean => {
    const pluginEnabled = feedbackPluginEnabled && !disabledPlugins.peek().includes('feedback');
    if (!snap || lacksDirectFeedbackFields(snap)) {
      return resolveFeedbackEnabled(null, {
        pluginEnabled,
        cachedDestination: resolvePreSettingsFeedbackDestination(),
        ...(configEnabled !== undefined ? { configEnabled } : {}),
      });
    }
    const hasDestination = hasConfiguredFeedbackDestination(snap);
    manifestFeedbackDestination = hasDestination;
    writeCachedFeedbackDestination(hasDestination);
    return resolveFeedbackEnabled(snap, {
      pluginEnabled,
      ...(configEnabled !== undefined ? { configEnabled } : {}),
    });
  };

  let appliedInitialSearch = pendingAsyncManifestSearch;
  const pruneNavStack = (reg: WorkbenchPageRegistry, activeParams: WorkbenchParams): void => {
    const stack = navStack.peek();
    if (stack.length === 0) return;
    const allowUnowned = getHeadlessAdoptedView();
    const pruned: NavStackEntry[] = [];
    for (const entry of stack) {
      const v = entry.params.view;
      if (!reg.byId.has(v) && !(allowUnowned !== undefined && v === allowUnowned)) continue;
      const prev = pruned[pruned.length - 1];
      if (prev && sameParams(prev.params, entry.params)) continue;
      pruned.push(entry);
    }
    if (pruned.length > 0 && sameParams(pruned[pruned.length - 1]!.params, activeParams)) {
      pruned.pop();
    }
    if (pruned.length !== stack.length) {
      navStack.value = pruned;
    }
  };
  const reconcilePageRegistry = (opts?: { readonly applyPendingSearch?: boolean; readonly fromSettingsDefault?: boolean }): void => {
    const nextReg = computePageRegistry(manifestPages.peek(), runtimeRegisteredPages.peek(), disabledPlugins.peek());
    const prevReg = pageRegistry.peek();
    const regChanged =
      nextReg.pages.length !== prevReg.pages.length ||
      nextReg.pages.some((pg, i) => pageDescriptorKey(pg) !== pageDescriptorKey(prevReg.pages[i]!));
    if (regChanged) {
      pageRegistry.value = nextReg;
      syncDynamicPageCommands(nextReg);
      registerManifestLayouts(manifestEntries.peek(), disabledPlugins.peek(), nextReg);
    }
    if (opts?.applyPendingSearch && appliedInitialSearch) {
      const search = appliedInitialSearch;
      appliedInitialSearch = null;
      const route = parseWorkbenchRoute(search, {
        pages: nextReg,
        defaultView: configuredDefaultView.peek(),
      });
      viewFilters.resolveInitial(route.params, search);
      const restored = viewFilters.hydrate(route.params) ?? route.params;
      const cur = params.peek();
      const cleaned = serializeWorkbenchParams(urlDriver.read(), restored, nextReg, configuredDefaultView.peek());
      runP0(() => batch(() => {
        if (!sameParams(cur, restored)) {
          if (restored.view !== cur.view) lastActiveParamsByPage.set(cur.view, cur);
          params.value = restored;
          keyEngine.setContext('view.id', restored.view);
          syncMountedWidgetParams(restored);
        }
        if (route.shouldReplaceUrl || cleaned.toString() !== urlDriver.read().toString()) {
          urlDriver.write(cleaned, 'replace');
        }
        if (regChanged) pruneNavStack(nextReg, restored);
      }));
      return;
    }
    if (opts?.fromSettingsDefault && !hadExplicitView && navStack.peek().length === 0) {
      const def = resolveDefaultPage(nextReg, configuredDefaultView.peek());
      const cur = params.peek();
      if (def.pageId !== cur.view || Object.keys(def.aliasParams).length > 0) {
        const initExtra = extractExplicitSearchFilterPatch(nextReg.byId.get(def.pageId), initialSearch);
        const merged = { ...def.aliasParams, ...initExtra };
        navigateView(def.pageId, Object.keys(merged).length > 0 ? merged : undefined, { history: 'replace' });
        return;
      }
    }
    const cur = params.peek();
    const removedPage = regChanged && !nextReg.byId.has(cur.view) ? prevReg.byId.get(cur.view) : undefined;
    const ownerFallback = removedPage && removedPage.plugin !== 'workbench' && !disabledPlugins.peek().includes(removedPage.plugin)
      ? nextReg.pages.find((pg) => pg.plugin === removedPage.plugin)
      : undefined;
    if (ownerFallback) {
      const redirected = viewFilters.resolveTransition(cur, { view: ownerFallback.id }, { resetDetail: true }).next;
      viewFilters.reconcilePages(redirected);
      if (!sameParams(cur, redirected)) applySilentParams(redirected);
    } else {
      const reconciled = viewFilters.reconcilePages(cur);
      if (reconciled && !sameParams(cur, reconciled)) {
        applySilentParams(reconciled);
      } else if (regChanged) {
        const cleaned = serializeWorkbenchParams(urlDriver.read(), cur, nextReg, configuredDefaultView.peek());
        if (cleaned.toString() !== urlDriver.read().toString()) {
          urlDriver.write(cleaned, 'replace');
        }
      }
    }
    if (regChanged) {
      const disabledNow = disabledPlugins.peek();
      const removedIds = new Set<string>();
      for (const pg of prevReg.pages) {
        if (!nextReg.byId.has(pg.id) && !disabledNow.includes(pg.plugin)) {
          removedIds.add(pg.id);
          if (!navRemoving.has(pg.id)) {
            navPinFlights.get(pg.id)?.abort();
            navPinFlights.delete(pg.id);
          }
          if (actionLayouts.get(pg.id) !== null) actionLayouts.set(pg.id, null);
        }
      }
      const curNav = navLayouts.layout.peek();
      if (curNav) {
        const dropOrphanPromoted = manifestHydrated.peek() && disabledNow.length === 0;
        const pend = navPending.peek();
        const dropId = (id: string): boolean =>
          removedIds.has(id) || (dropOrphanPromoted && id.startsWith('v_') && !nextReg.byId.has(id) && !pend.some((p) => p.id === id));
        const dropUnpin = (id: string): boolean => dropId(id) || nextReg.byId.get(id)?.nav === 'none';
        if (curNav.pinned.some(dropId) || curNav.unpinned.some(dropUnpin)) {
          const pruned = compactWorkbenchNavLayout(nextReg.pages, {
            pinned: curNav.pinned.filter((id) => !dropId(id)),
            unpinned: curNav.unpinned.filter((id) => !dropUnpin(id)),
          });
          if (!sameWorkbenchNavLayout(curNav, pruned)) navLayouts.set(pruned);
        }
      }
      pruneNavStack(nextReg, params.peek());
    }
  };

  const computeDisabledFromSettings = (snap: SettingsSnapshot, baseDisabled: readonly string[]): readonly string[] => {
    const set = new Set(baseDisabled);
    for (const sec of snap.sections) {
      const ef = sec.enabledField;
      if (!ef || !ef.path.startsWith('plugins.') || !ef.path.endsWith('.enabled')) continue;
      const pluginName = ef.path.slice('plugins.'.length, -'.enabled'.length);
      if (!pluginName || pluginName.includes('.') || pluginName === 'workbench') continue;
      if (ef.effectiveValue === false) set.add(pluginName);
      else if (ef.effectiveValue === true) set.delete(pluginName);
    }
    return Object.freeze([...set]);
  };

  const applySnapshot = (snap: SettingsSnapshot, initialHydrate: boolean, changedPaths?: readonly string[], fromCache = false): void => {
    settingsVersion.value = settingsVersion.peek() + 1;
    let feedbackSynced = false;
    applyShellSnapshotEffects(snap, {
      doc,
      initialHydrate,
      ...(changedPaths ? { changedPaths } : {}),
      applyShortcuts: applyShortcutOverrides,
      setPendingRestart: (keys) => { pendingRestartKeys.value = keys; },
      setFeedbackEnabled: (on) => {
        feedbackSynced = true;
        feedbackEnabled.value = computeFeedbackAllowed(snap, on);
      },
      setFeedbackIncludeScreenshot: (on) => { feedbackIncludeShot.value = on; },
      setDraftLimit: (n) => { drafts.setLimit(n); },
    });
    if (!feedbackSynced) {
      feedbackEnabled.value = computeFeedbackAllowed(snap);
    }
    feedbackSlotReserved.value = false;
    const pluginToggleChanged = Boolean(
      !initialHydrate && changedPaths?.some((p) => p.startsWith('plugins.')),
    );
    if (pluginToggleChanged) {
      const nextDisabled = computeDisabledFromSettings(snap, disabledPlugins.peek());
      const curDisabled = disabledPlugins.peek();
      if (nextDisabled.length !== curDisabled.length || nextDisabled.some((d, i) => d !== curDisabled[i])) {
        disabledPlugins.value = nextDisabled;
        feedbackPluginEnabled = !nextDisabled.includes('feedback');
        feedbackEnabled.value = computeFeedbackAllowed(snap);
        reconcilePageRegistry();
        applyShortcutOverrides(lastShortcutOverrides);
      }
      void refreshAttachmentSources();
      if (reconcileManifestRef) void reconcileManifestRef();
    }
    const userNameField = findSettingField(snap, 'ui.user_name');
    const userNameChanged = Boolean(changedPaths?.includes('ui.user_name'));
    if (userNameField && (!viewerFromHeader || userNameChanged)) {
      const eff = typeof userNameField.effectiveValue === 'string'
        ? sanitizeViewerUserName(userNameField.effectiveValue)
        : '';
      const nextUser = eff || initialUserNameMeta;
      const prevUser = viewerUserName.peek();
      if (nextUser !== prevUser) {
        viewerUserName.value = nextUser;
        if (!metaViewerPrincipal && (!viewerPrincipal || viewerPrincipal.startsWith('human:'))) {
          viewerPrincipal = nextUser ? `human:${nextUser}` : '';
        }
        doc.querySelector('meta[name="imp-user-name"]')?.setAttribute('content', nextUser);
        const nextPrincipal = computePrincipalHash(nextUser, authRequired);
        if (prevUser !== '' || !initialHydrate) {
          clearBadgeCache({ disable: true });
          resetPrefetchHints();
          clearDraftsMemory();
          wipeEdgeCache({ keepActiveScopes: true, deletePersisted: true });
          if (readCache) {
            const rc = readCache;
            const rcSid = state.sync.peek().storeId || storeId;
            void rc.purgeAuth().then(() => {
              if (ac.signal.aborted || signedOut || viewerUserName.peek() !== nextUser) return;
              if (liveSync && sseLive && !forcedOffline) {
                const rcRevEpoch = lastRevEpoch.get(rcSid) || '';
                rc.noteSseConnected(
                  rcSid,
                  lastBootId || rcRevEpoch
                    ? {
                        ...(lastBootId ? { bootId: lastBootId } : {}),
                        ...(rcRevEpoch ? { revEpoch: rcRevEpoch } : {}),
                      }
                    : undefined,
                );
                void catchupReadCache(rcSid, rc);
              }
            }).catch(() => undefined);
          }
          syncEng?.setScope({ principalHash: nextPrincipal });
          void swHandle?.setMode?.({ authScope: nextPrincipal });
          if (liveSync && !isClientOffline()) void refreshActiveEdgeScopes(lastSeq.peek(), true);
          resetAttachmentRecentsRef?.();
          void activeOfflineCache.deletePage(RECENT_ATTACHMENTS_SNAP_KEY).catch(() => undefined);
          resetKeepAliveDetailsRef?.(true);
        }
        if (prefetch.setScope({ principal: nextPrincipal })) {
          resetPrefetchHints();
          mruRoute = '';
        }
        const scopedParams = viewFilters.syncPrincipal(params.peek());
        if (scopedParams) applySilentParams(scopedParams);
        else syncMountedWidgetParams(params.peek());
      }
    }
    const nrKey = 'ui.nav_rail';
    const nrField = findSettingField(snap, nrKey);
    const nrUi = isRecord(snap.values) && isRecord(snap.values['ui']) ? snap.values['ui'] : null;
    const nrForce = Boolean(changedPaths?.includes(nrKey));
    if (!fromCache && (nrField || nrForce || (isRecord(snap.meta) && Object.hasOwn(snap.meta, nrKey)) || (nrUi && Object.hasOwn(nrUi, 'nav_rail')))) {
      const rawNr = nrField ? nrField.effectiveValue : nrUi?.['nav_rail'];
      if (nrForce || !liveSync || !dsBinding) {
        const nextNr = isRecord(rawNr) ? normalizeWorkbenchNavLayout({ pinned: rawNr['order'], unpinned: rawNr['unpinned'] }) : null;
        runP0(() => navLayouts.applyConfigured(nextNr, nrForce));
      }
      pushNav({ s: rawNr ?? null, f: nrForce });
    }
    const defView = findSettingField(snap, 'plugins.workbench.default_view');
    const linkedField = findSettingField(snap, 'ui.linked_workbenches') ?? findSettingField(snap, 'linked_workbenches');
    if (linkedField && Array.isArray(linkedField.effectiveValue)) {
      linkedWorkbenchesSignal.value = normalizeLinkedWorkbenches(linkedField.effectiveValue);
    }
    const rawDef = defView && typeof defView.effectiveValue === 'string'
      ? defView.effectiveValue.trim().toLowerCase()
      : '';
    const nextDef = rawDef && isValidPageId(rawDef) ? rawDef : '';
    if (nextDef !== configuredDefaultView.peek()) {
      configuredDefaultView.value = nextDef;
    }
    if (initialHydrate && !hadExplicitView && nextDef) {
      reconcilePageRegistry({ fromSettingsDefault: true });
    }
  };

  const layoutIndexItems = signal<readonly OmniboxItem[]>([]);
  const registerManifestLayouts = (
    entries: readonly WorkbenchPluginEntry[],
    disabledNames: readonly string[] = [],
    reg: WorkbenchPageRegistry = pageRegistry.peek(),
  ): void => {
    const disabledSet = new Set(disabledNames);
    const items: OmniboxItem[] = [];
    const seenIds = new Set<string>();
    for (const pg of reg.pages) {
      if (!isPluginOmniboxEnabled(pg)) continue;
      if (pg.plugin !== 'workbench' && disabledSet.has(pg.plugin)) continue;
      const pid = `layout:${pg.plugin}:${pg.id}`;
      if (pg.omnibox && !seenIds.has(pid)) {
        seenIds.add(pid);
        items.push({
          id: pid,
          label: pg.title,
          description: pg.description || `Open ${pg.title}`,
          category: 'Layouts',
          icon: pg.icon,
          badge: 'Layout',
          keywords: ['layout', 'page', pg.id, pg.title, pg.plugin],
          door: 'two-way',
          scoreBoost: 95,
          commandId: `workbench.view.${pg.id}`,
        });
      }
      for (const alias of pg.aliases) {
        if (!alias.omnibox) continue;
        const aid = `layout:${pg.plugin}:${alias.id}`;
        if (seenIds.has(aid)) continue;
        seenIds.add(aid);
        const label = alias.title || alias.id;
        items.push({
          id: aid,
          label,
          description: alias.description || pg.description || `Open ${label}`,
          category: 'Layouts',
          icon: alias.icon || pg.icon,
          badge: 'Layout',
          keywords: ['layout', 'page', alias.id, label, pg.id, pg.plugin],
          door: 'two-way',
          scoreBoost: 95,
          commandId: `workbench.view.${pg.id}`,
          ...(Object.keys(alias.params).length > 0 ? { args: { ...alias.params } } : {}),
        });
      }
    }
    for (const entry of entries) {
      if (!isFirstPartyPluginEntry(entry)) continue;
      if (entry.omnibox?.enabled !== true) continue;
      if (entry.name !== 'workbench' && disabledSet.has(entry.name)) continue;
      for (const l of entry.layouts ?? []) {
        const idLower = l.id.toLowerCase();
        const lid = `layout:${entry.name}:${idLower}`;
        if (seenIds.has(lid)) continue;
        const title = l.title ?? l.id;
        const aliasHit = reg.aliasById.get(idLower);
        const cmd = l.command ?? (
          idLower === 'default'
            ? 'workbench.layout.reset'
            : reg.byId.has(idLower)
              ? `workbench.view.${idLower}`
              : aliasHit
                ? `workbench.view.${aliasHit.page.id}`
                : undefined
        );
        if (!cmd) continue;
        seenIds.add(lid);
        const args = l.args ?? (aliasHit && Object.keys(aliasHit.alias.params).length > 0 ? { ...aliasHit.alias.params } : undefined);
        items.push({
          id: lid,
          label: title,
          description: l.description ?? `${entry.name} layout`,
          category: 'Layouts',
          icon: l.icon ?? 'eye',
          badge: 'Layout',
          keywords: ['layout', l.id, title, entry.name],
          door: 'two-way',
          scoreBoost: 95,
          commandId: cmd,
          ...(args ? { args } : {}),
        });
      }
    }
    layoutIndexItems.value = Object.freeze(items);
  };
  registerManifestLayouts(manifestEntries.peek(), disabledPlugins.peek(), pageRegistry.peek());
  if (inlinePluginManifest) {
    if (!viewerUserName.peek() && inlinePluginManifest.userName) {
      const cleanInlineUser = sanitizeViewerUserName(inlinePluginManifest.userName);
      if (cleanInlineUser) viewerUserName.value = cleanInlineUser;
    }
    if (inlinePluginManifest.attachmentSources !== undefined) {
      manifestAttachmentSources.value = Object.freeze([...inlinePluginManifest.attachmentSources]);
    }
    feedbackPluginEnabled = !inlinePluginManifest.disabled.includes('feedback');
    if (inlinePluginManifest.feedbackDestination !== undefined) {
      manifestFeedbackDestination = inlinePluginManifest.feedbackDestination;
      writeCachedFeedbackDestination(inlinePluginManifest.feedbackDestination);
      feedbackSlotReserved.value = false;
    }
    feedbackEnabled.value = computeFeedbackAllowed(settingsSnapshot.peek());
  }
  const layoutOmniboxProvider: OmniboxProvider = {
    id: 'workbench.omnibox.layouts',
    triggers: ['?'],
    query: () => layoutIndexItems.value,
  };
  const goOmniboxProvider: OmniboxProvider = {
    id: 'workbench.omnibox.go',
    triggers: ['>'],
    query: ({ query, signal: qSig }) => {
      if (!qSig?.aborted) {
        kickComposer();
        if (query.trim().length > 0) void ensureOmniboxPluginsRef?.();
      }
      const buildGo = (snap: SettingsSnapshot | null): readonly OmniboxItem[] =>
        buildWorkbenchGoItems({
          activeView: params.peek().view,
          activeSection: params.peek().section ?? '',
          query,
          layouts: layoutIndexItems.peek(),
          disabledPlugins: disabledPlugins.peek(),
          sections: snap?.sections ?? [],
        });
      const curSnap = settingsFullSnapshot.peek();
      if (curSnap === null && ensureSettingsHydratedRef) {
        const needsSections = params.peek().view === SETTINGS_PAGE_ID || query.trim().length > 0;
        if (needsSections) {
          return ensureSettingsHydratedRef().then((snap) =>
            qSig?.aborted ? [] : buildGo(isFullSettingsSnapshot(snap) ? snap : settingsFullSnapshot.peek()),
          );
        }
      }
      return buildGo(curSnap);
    },
  };
  extraProviders.value = Object.freeze([layoutOmniboxProvider, goOmniboxProvider, ...extraProviders.peek()]);

  const onEscChords = (s: ReadonlySignal<readonly string[]>) => (fn: (chords: readonly string[]) => void, sig: AbortSignal): void => {
    let first = true;
    effect(() => {
      const next = s.value;
      if (first) { first = false; return; }
      untrack(() => fn(next));
    }, { signal: sig });
  };
  const frameBridge: FrameHostBridge = {
    client,
    dispatcher,
    webmcp,
    transport: frameSyncTransport,
    platform,
    getEscapeChords: () => frameEscapeChords.peek(),
    onEscapeChords: onEscChords(frameEscapeChords),
    approvedBy: () =>
      signedOut || edgeAuthPaused || state.sync.peek().authRequired === true || (authRequired && !sseLive)
        ? undefined
        : resolveFrameApprover(viewerPrincipal, viewerUserName.peek()),
    storeUid: (sid) =>
      spacesSignal.peek().find((s) => s.id === sid)?.storeUid
      || (!sid || sid === (state.sync.peek().storeId || storeId) ? (lastBoundStoreUid || edgeStoreUid || undefined) : undefined),
    resolveCommandDoor: (op, kind) => {
      if (kind !== 'command') return undefined;
      const sc = findScDecl(op);
      return resolveFrameDoor(dispatcher.getDoor(op), sc && (sc.firstParty || sc.door === 'one-way') ? sc.door : undefined);
    },
    confirm: (intent, sig) =>
      isActionOffline()
        ? Promise.reject(makeOfflineOneWayError())
        : intent.commandId.replace(/[\x00-\x1f\x7f]/g, ' ').trim() === 'computer.approve'
          ? Promise.resolve(false)
          : confirmSeal.request(intent, sig),
  };
  const cuFrameBridge: FrameHostBridge = {
    ...frameBridge,
    getEscapeChords: () => cuFrameEscapeChords.peek(),
    onEscapeChords: onEscChords(cuFrameEscapeChords),
  };
  cuFrameBridgeRef = cuFrameBridge;

  let v2WidgetsRef: WidgetRegistry | null = null;
  let frameHostRef: WorkbenchFrameHost | null = null;
  let refreshPluginManifestImpl: () => Promise<void> = async () => {};
  const refreshPluginManifest = (): Promise<void> => refreshPluginManifestImpl();

  let settingsInflight: Promise<SettingsSnapshot | null> | null = null;
  let settingsInflightGen = 0;
  let bootstrapInflight: Promise<void> | null = null;
  let bootstrapInflightGen = 0;

  const SETTINGS_SNAP_KEY = snapPageKey('settings');
  const SETTINGS_AUX_SNAP_KEY = snapPageKey('settings_aux');
  const SETTINGS_IDB_PRIME_TIMEOUT_MS = 100;
  let settingsScopeEpoch = 0;
  let settingsAuxMem: { providers?: unknown; devices?: unknown } | null = null;
  let settingsAuxWriteChain: Promise<void> = Promise.resolve();
  let settingsAuxPrimed = false;
  let settingsAuxPrimePromise: Promise<void> | null = null;
  let settingsCachePrimed = false;
  let settingsCachePrimePromise: Promise<SettingsSnapshot | null> | null = null;
  let providersRefreshTimer: ReturnType<typeof setTimeout> | null = null;
  let providersStaleWhileHidden = false;
  let cancelSettingsIdleWarm: (() => void) | null = null;

  const isSettingsScopeActive = (): boolean =>
    !signedOut && !ac.signal.aborted && getActiveAttachmentStoreId() === activeOfflineCache.partition.storeId;
  const parseCachedSettings = (payload: unknown): SettingsSnapshot | null => {
    if (!isRecord(payload) || !Array.isArray(payload['sections'])) return null;
    return redactSettingsForCache(payload) as unknown as SettingsSnapshot;
  };
  const handleSettingsAuthError = (err: unknown): boolean => {
    const status = typeof (err as { status?: unknown } | null)?.status === 'number'
      ? (err as { status: number }).status
      : 0;
    if (status === 401 && !ac.signal.aborted) {
      pfExpire();
      void activeOfflineCache.handleAuthRequired().catch(() => undefined);
      return true;
    }
    return status === 403;
  };
  const cacheSettingsSnapshot = (snap: SettingsSnapshot): void => {
    if (!offlineCache || !isSettingsScopeActive()) return;
    void offlineCache.putPage({
      key: SETTINGS_SNAP_KEY,
      scopeKey: 'snap',
      kind: 'snap',
      schemaVersion: knownSchemaVersion,
      ...(lastBoundStoreUid ? { storeUid: lastBoundStoreUid } : {}),
      payload: redactSettingsForCache(snap) as unknown as JsonValue,
    }).catch(() => false);
  };
  const peekCachedSettings = (): SettingsSnapshot | null => {
    if (!isSettingsScopeActive()) return null;
    const hit = activeOfflineCache.peekPage<unknown>(SETTINGS_SNAP_KEY, recentPeekScope());
    return hit ? parseCachedSettings(hit.payload) : null;
  };
  const applyCachedSettings = (cached: SettingsSnapshot): void => {
    if (settingsSnapshot.peek() === null) {
      settingsSnapshot.value = cached;
      applySnapshot(cached, true, undefined, true);
    } else {
      settingsFullSnapshot.value = cached;
    }
  };
  const seedSettingsFromL1 = (): SettingsSnapshot | null => {
    const curFull = settingsFullSnapshot.peek();
    if (curFull !== null) return curFull;
    const cached = peekCachedSettings();
    if (cached) {
      settingsCachePrimed = true;
      applyCachedSettings(cached);
    }
    return cached;
  };
  const readCachedSettings = (): Promise<SettingsSnapshot | null> => {
    if (!offlineCache || !isSettingsScopeActive()) return Promise.resolve(null);
    const l1 = peekCachedSettings();
    if (l1) {
      settingsCachePrimed = true;
      return Promise.resolve(l1);
    }
    if (settingsCachePrimePromise) return settingsCachePrimePromise;
    const ep = settingsScopeEpoch;
    const run = activeOfflineCache.getPage<unknown>(SETTINGS_SNAP_KEY).then(
      (hit) => {
        if (ep !== settingsScopeEpoch || !isSettingsScopeActive()) return null;
        settingsCachePrimed = true;
        if (!hit || (lastBoundStoreUid && hit.storeUid !== null && hit.storeUid !== lastBoundStoreUid)) return null;
        return parseCachedSettings(hit.payload);
      },
      () => {
        if (ep === settingsScopeEpoch) settingsCachePrimed = true;
        return null;
      },
    ).finally(() => {
      if (settingsCachePrimePromise === run) settingsCachePrimePromise = null;
    });
    settingsCachePrimePromise = run;
    return run;
  };
  const peekSettingsAux = (): { providers?: unknown; devices?: unknown } | null => {
    if (!isSettingsScopeActive()) return null;
    if (settingsAuxMem !== null) return settingsAuxMem;
    const hit = activeOfflineCache.peekPage<unknown>(SETTINGS_AUX_SNAP_KEY, recentPeekScope());
    if (!hit || !isRecord(hit.payload)) return null;
    const out: { providers?: unknown; devices?: unknown } = {};
    if (hit.payload['providers'] !== undefined) out.providers = hit.payload['providers'];
    if (hit.payload['devices'] !== undefined) out.devices = hit.payload['devices'];
    settingsAuxMem = out;
    settingsAuxPrimed = true;
    return out;
  };
  const primeSettingsAux = (): Promise<void> => {
    if (!offlineCache || !isSettingsScopeActive() || settingsAuxPrimed) return Promise.resolve();
    if (peekSettingsAux() !== null && settingsAuxPrimed) return Promise.resolve();
    if (settingsAuxPrimePromise) return settingsAuxPrimePromise;
    const ep = settingsScopeEpoch;
    const run = activeOfflineCache.getPage<unknown>(SETTINGS_AUX_SNAP_KEY).then(
      (hit) => {
        if (ep !== settingsScopeEpoch || !isSettingsScopeActive()) return;
        settingsAuxPrimed = true;
        if (!hit || !isRecord(hit.payload)) return;
        if (lastBoundStoreUid && hit.storeUid !== null && hit.storeUid !== lastBoundStoreUid) return;
        const cur = settingsAuxMem ?? {};
        const merged: { providers?: unknown; devices?: unknown } = { ...cur };
        if (!('providers' in merged) && hit.payload['providers'] !== undefined) {
          merged.providers = hit.payload['providers'];
        }
        if (!('devices' in merged) && hit.payload['devices'] !== undefined) {
          merged.devices = hit.payload['devices'];
        }
        settingsAuxMem = merged;
      },
      () => {
        if (ep === settingsScopeEpoch) settingsAuxPrimed = true;
      },
    ).finally(() => {
      if (settingsAuxPrimePromise === run) settingsAuxPrimePromise = null;
    });
    settingsAuxPrimePromise = run;
    return run;
  };
  const primeSettingsCaches = (): Promise<void> => {
    seedSettingsFromL1();
    const ep = settingsScopeEpoch;
    const snapP = settingsFullSnapshot.peek() === null && !settingsCachePrimed
      ? readCachedSettings().then((cached) => {
          if (cached && ep === settingsScopeEpoch && isSettingsScopeActive() && settingsFullSnapshot.peek() === null) {
            applyCachedSettings(cached);
          }
        })
      : Promise.resolve();
    const auxP = settingsAuxPrimed ? Promise.resolve() : primeSettingsAux();
    return Promise.all([snapP, auxP]).then(() => undefined);
  };
  primeSettingsAuxRef = primeSettingsCaches;
  const updateSettingsAux = (field: 'providers' | 'devices', value: unknown): void => {
    if (!isSettingsScopeActive()) return;
    const ep = settingsScopeEpoch;
    const cur = peekSettingsAux();
    const next: { providers?: unknown; devices?: unknown } = cur ? { ...cur } : {};
    next[field] = value;
    settingsAuxMem = next;
    const hadPrimed = settingsAuxPrimed;
    if (hadPrimed && next.providers === undefined && next.devices === undefined) {
      void activeOfflineCache.deletePage(SETTINGS_AUX_SNAP_KEY).catch(() => undefined);
    }
    const persist = async (): Promise<void> => {
      if (ep !== settingsScopeEpoch || !isSettingsScopeActive()) return;
      if (!settingsAuxPrimed) {
        await primeSettingsAux();
        if (ep !== settingsScopeEpoch || !isSettingsScopeActive()) return;
      }
      const snap = settingsAuxMem;
      const payload: Record<string, unknown> = {};
      if (snap?.providers !== undefined) payload['providers'] = snap.providers;
      if (snap?.devices !== undefined) payload['devices'] = snap.devices;
      if (Object.keys(payload).length === 0) {
        await activeOfflineCache.deletePage(SETTINGS_AUX_SNAP_KEY).catch(() => undefined);
        return;
      }
      await activeOfflineCache.putPage({
        key: SETTINGS_AUX_SNAP_KEY,
        scopeKey: 'snap',
        kind: 'snap',
        schemaVersion: knownSchemaVersion,
        ...(lastBoundStoreUid ? { storeUid: lastBoundStoreUid } : {}),
        payload: payload as unknown as JsonValue,
      }).catch(() => false);
    };
    settingsAuxWriteChain = settingsAuxWriteChain.then(persist, persist).catch(() => undefined);
  };
  const makeSettingsAuxSlot = (field: 'providers' | 'devices') => ({
    peek: (): unknown => peekSettingsAux()?.[field] ?? null,
    save: (val: unknown): void => { updateSettingsAux(field, val); },
    clear: (status?: number): void => {
      if (status === 401 && !ac.signal.aborted) {
        pfExpire();
        void activeOfflineCache.handleAuthRequired().catch(() => undefined);
        return;
      }
      updateSettingsAux(field, undefined);
    },
  });
  const providerAuxCache = makeSettingsAuxSlot('providers');
  const devicesAuxCache = makeSettingsAuxSlot('devices');
  const clearProvidersRefreshTimer = (): void => {
    if (providersRefreshTimer !== null) {
      clearTimeout(providersRefreshTimer);
      providersRefreshTimer = null;
    }
  };
  const invalidateProvidersCache = (clearEntry: boolean): void => {
    if (clearEntry) updateSettingsAux('providers', undefined);
    if (!mountedSettings || ac.signal.aborted || signedOut) return;
    if (params.peek().view !== SETTINGS_PAGE_ID || isClientOffline()) {
      providersStaleWhileHidden = true;
      return;
    }
    if (providersRefreshTimer !== null) return;
    const ep = settingsScopeEpoch;
    providersRefreshTimer = setTimeout(() => {
      providersRefreshTimer = null;
      if (ac.signal.aborted || signedOut || ep !== settingsScopeEpoch || !mountedSettings) return;
      if (params.peek().view !== SETTINGS_PAGE_ID || isClientOffline()) {
        providersStaleWhileHidden = true;
        return;
      }
      providersStaleWhileHidden = false;
      void mountedSettings.refreshProviders();
    }, 50);
  };
  invalidateProvidersCacheRef = invalidateProvidersCache;
  ac.signal.addEventListener('abort', () => {
    clearProvidersRefreshTimer();
    cancelSettingsIdleWarm?.();
    cancelSettingsIdleWarm = null;
    settingsAuxMem = null;
  }, { once: true });
  const { getHello: rawGetHello, listDevices: rawListDevices, ...restSettingsApi } = backend.settings;
  const settingsApi: WorkbenchSettingsApi = {
    ...restSettingsApi,
    ...(includeImplicitDeviceApi && rawGetHello ? { getHello: rawGetHello } : {}),
    ...(includeImplicitDeviceApi && rawListDevices ? { listDevices: rawListDevices } : {}),
    async getSettings(): Promise<SettingsSnapshot> {
      if (isClientOffline()) {
        const cached = await readCachedSettings();
        if (cached) return cached;
        throw makeOfflineOneWayError();
      }
      if (settingsInflight) {
        const shared = await settingsInflight;
        if (shared) return shared;
      }
      const ep = settingsScopeEpoch;
      try {
        const snap = await fetchFullSettings(true);
        if (ep === settingsScopeEpoch) cacheSettingsSnapshot(snap);
        return snap;
      } catch (err) {
        if (handleSettingsAuthError(err)) throw err;
        const cached = await readCachedSettings();
        if (cached) return cached;
        throw err;
      }
    },
    async patchSettings(baseHash, ops, patchOpts) {
      if (isActionOffline()) throw makeOfflineOneWayError();
      return backend.settings.patchSettings(baseHash, ops, patchOpts);
    },
    async requestRestart() {
      if (isActionOffline()) throw makeOfflineOneWayError();
      return backend.settings.requestRestart();
    },
    ...(backend.settings.startPairing
      ? {
          async startPairing(req, sig) {
            if (isActionOffline()) throw makeOfflineOneWayError();
            return backend.settings.startPairing!(req, sig);
          },
        }
      : {}),
    ...(backend.settings.revokeDevice
      ? {
          async revokeDevice(deviceId, sig) {
            if (isActionOffline()) throw makeOfflineOneWayError();
            const devSnap = peekSettingsAux()?.devices;
            const isSelf = isRecord(devSnap) && Array.isArray(devSnap['devices'])
              && devSnap['devices'].some((d) => isRecord(d) && d['device_id'] === deviceId && d['current'] === true);
            const out = await backend.settings.revokeDevice!(deviceId, sig);
            if (isSelf) {
              void activeOfflineCache.deletePage(SETTINGS_SNAP_KEY).catch(() => undefined);
            }
            return out;
          },
        }
      : {}),
  };

  let settingsHydratedLive = false;
  let settingsHydrateRequested = false;
  let settingsLiveEpoch = 0;
  let settingsValuesHydratedLive = false;
  let settingsValuesRequested = false;
  let settingsValuesInflight: Promise<SettingsSnapshot | null> | null = null;
  let settingsValuesInflightGen = 0;
  let latestSettingsValues: SettingsValuesResponse | null = null;
  let settingsSchemaCache: SettingsSchemaResponse | null = null;
  let settingsInflightFresh = false;
  let settingsCommitGen = 0;
  let cancelDeferredSettings: (() => void) | null = null;
  const resetSettingsRemoteState = (wipeLive: boolean): void => {
    settingsScopeEpoch++;
    settingsAuxMem = null;
    settingsAuxPrimed = false;
    settingsAuxPrimePromise = null;
    settingsCachePrimed = false;
    settingsCachePrimePromise = null;
    providersStaleWhileHidden = false;
    clearProvidersRefreshTimer();
    if (wipeLive) {
      settingsLiveEpoch++;
      settingsInflightGen++;
      settingsInflight = null;
      settingsInflightFresh = false;
      settingsHydratedLive = false;
      settingsValuesInflightGen++;
      settingsValuesInflight = null;
      settingsValuesHydratedLive = false;
      latestSettingsValues = null;
      settingsSchemaCache = null;
      cancelSettingsIdleWarm?.();
      cancelSettingsIdleWarm = null;
      settingsSnapshot.value = null;
      settingsFullSnapshot.value = null;
      mountedSettings?.resetRemoteState();
    }
  };
  resetSettingsRemoteStateRef = resetSettingsRemoteState;
  const isValuesPayload = (v: unknown): v is SettingsValuesResponse =>
    isRecord(v) && v['view'] === 'values' && typeof v['schemaHash'] === 'string' && isRecord(v['file']) && isRecord(v['values']);
  const isSchemaPayload = (v: unknown): v is SettingsSchemaResponse =>
    isRecord(v) && v['view'] === 'schema' && typeof v['schemaHash'] === 'string' && Array.isArray(v['sections']);
  const buildSparseValuesSnapshot = (vals: SettingsValuesResponse): SettingsSnapshot => {
    const metaMap = isRecord(vals.meta) ? vals.meta : {};
    const fields: SettingFieldView[] = [];
    const seen = new Set<string>();
    for (const [pref, group] of Object.entries(vals.values)) {
      if (!isRecord(group)) continue;
      for (const [leaf, effectiveValue] of Object.entries(group)) {
        const path = pref ? `${pref}.${leaf}` : leaf;
        seen.add(path);
        const m = Object.hasOwn(metaMap, path) ? metaMap[path] : undefined;
        const source = m?.source ?? 'user';
        fields.push({
          path,
          title: path,
          effectiveValue,
          ...(source === 'user' ? { userValue: effectiveValue } : {}),
          source,
          modified: m?.modified ?? true,
          locked: m?.locked === true,
          pendingRestart: m?.pendingRestart === true,
          ...(m?.sourceLabel !== undefined ? { sourceLabel: m.sourceLabel } : {}),
          ...(m?.lockReason !== undefined ? { lockReason: m.lockReason } : {}),
          ...(m?.secretState !== undefined ? { secretState: m.secretState } : {}),
        } as unknown as SettingFieldView);
      }
    }
    const cachedFull = settingsFullSnapshot.peek();
    for (const [path, m] of Object.entries(metaMap)) {
      if (seen.has(path) || !m) continue;
      seen.add(path);
      const cf = cachedFull && !m.secretState ? findSettingField(cachedFull, path) : null;
      fields.push({
        path,
        title: path,
        ...(cf && cf.defaultValue !== undefined ? { effectiveValue: cf.defaultValue } : {}),
        source: m.source ?? 'default',
        modified: m.modified ?? false,
        locked: m.locked === true,
        pendingRestart: m.pendingRestart === true,
        ...(m.secretState !== undefined ? { secretState: m.secretState } : {}),
      } as unknown as SettingFieldView);
    }
    if (cachedFull) {
      // Carry defaults for omitted boot appearance fields so resetting a previously L1-cached
      // theme/scheme/contrast/density/logo override elsewhere reverts it immediately on reload.
      for (const path of [
        'ui.theme', 'ui.color_scheme', 'ui.contrast', 'ui.density',
        'ui.logo_fg', 'ui.logo_bg', 'ui.logo_accent',
      ] as const) {
        if (seen.has(path)) continue;
        const cf = findSettingField(cachedFull, path);
        if (!cf || cf.defaultValue === undefined) continue;
        fields.push({
          path,
          title: path,
          effectiveValue: cf.defaultValue,
          source: 'default',
          modified: false,
          locked: false,
          pendingRestart: false,
        } as unknown as SettingFieldView);
      }
    }
    const snap: SettingsSnapshot = {
      file: vals.file,
      pendingRestartKeys: Array.isArray(vals.pendingRestartKeys) ? vals.pendingRestartKeys : [],
      allowRestart: Boolean(vals.allowRestart),
      sections: [{ id: '__values__', title: '', fields }] as unknown as SettingsSnapshot['sections'],
      unmodeledSections: Array.isArray(vals.unmodeledSections) ? vals.unmodeledSections : [],
      ...(Array.isArray(vals.warnings) ? { warnings: vals.warnings } : {}),
      ...(Array.isArray(vals.inactiveShortcutOverrides) ? { inactiveShortcutOverrides: vals.inactiveShortcutOverrides } : {}),
    };
    sparseSettingsSnapshots.add(snap);
    return snap;
  };
  const fetchFullSettings = async (forceFreshValues: boolean): Promise<SettingsSnapshot> => {
    const getVals = backend.settings.getSettingsValues;
    const getSchema = backend.settings.getSettingsSchema;
    if (!getVals || !getSchema) {
      return backend.settings.getSettings();
    }
    const liveEp = settingsLiveEpoch;
    const commitGen = settingsCommitGen;
    const canStore = (): boolean => !ac.signal.aborted && !signedOut && liveEp === settingsLiveEpoch;
    const knownSplit = latestSettingsValues !== null || settingsValuesInflight !== null || settingsSchemaCache !== null;
    const valsPromise: Promise<SettingsValuesResponse | SettingsSnapshot> = (async () => {
      if (!forceFreshValues) {
        if (legacyBootP) await legacyBootP.catch(() => null);
        if (settingsValuesInflight) await settingsValuesInflight.catch(() => null);
        if (latestSettingsValues && canStore()) return latestSettingsValues;
      }
      return getVals.call(backend.settings);
    })();
    const hadCachedSchema = settingsSchemaCache !== null;
    let valsRes: SettingsValuesResponse | SettingsSnapshot;
    let schemaRes: SettingsSchemaResponse | SettingsSnapshot;
    let mod: LazySettingsModule;
    if (knownSplit) {
      const schemaPromise: Promise<SettingsSchemaResponse | SettingsSnapshot> = settingsSchemaCache
        ? Promise.resolve(settingsSchemaCache)
        : getSchema.call(backend.settings);
      [valsRes, schemaRes, mod] = await Promise.all([valsPromise, schemaPromise, loadSettingsModule()]);
      if (!isValuesPayload(valsRes)) return valsRes;
    } else {
      // Reuse the same `?view=values` HTTP cache key on direct `/?view=settings` reloads so warm
      // visits revalidate with 304, and stop after 1 GET when a legacy server returns a full snapshot.
      valsRes = await valsPromise;
      if (!isValuesPayload(valsRes)) return valsRes;
      [schemaRes, mod] = await Promise.all([getSchema.call(backend.settings), loadSettingsModule()]);
    }
    if (canStore() && pendingSettingWrites === 0 && commitGen === settingsCommitGen) {
      latestSettingsValues = valsRes;
      settingsValuesHydratedLive = true;
    }
    if (!isSchemaPayload(schemaRes)) return schemaRes;
    let schema = schemaRes;
    let merged = mod.mergeSettingsSchemaAndValues(schema, valsRes);
    if (!merged && hadCachedSchema) {
      const freshSchema = await getSchema.call(backend.settings);
      if (!isSchemaPayload(freshSchema)) return freshSchema;
      schema = freshSchema;
      merged = mod.mergeSettingsSchemaAndValues(schema, valsRes);
    }
    if (!merged) return backend.settings.getSettings();
    if (canStore()) settingsSchemaCache = schema;
    return merged;
  };
  const seedCachedSettings = async (ep: number, liveEp: number): Promise<boolean> => {
    if (settingsFullSnapshot.peek() === null && offlineCache) {
      const cached = await readCachedSettings();
      if (ac.signal.aborted || signedOut || liveEp !== settingsLiveEpoch) return false;
      if (cached && ep === settingsScopeEpoch && settingsFullSnapshot.peek() === null) {
        applyCachedSettings(cached);
      }
    }
    return true;
  };
  const hydrateSettingsValues = (): Promise<SettingsSnapshot | null> => {
    const getVals = backend.settings.getSettingsValues;
    if (!getVals) return hydrateSettings(false);
    cancelDeferredSettings?.();
    cancelDeferredSettings = null;
    settingsValuesRequested = true;
    seedSettingsFromL1();
    if (settingsInflight) return settingsInflight;
    if (settingsValuesInflight) return settingsValuesInflight;
    if ((settingsHydratedLive || settingsValuesHydratedLive) && settingsSnapshot.peek() !== null) {
      return Promise.resolve(settingsSnapshot.peek());
    }
    const vg = ++settingsValuesInflightGen;
    const ep = settingsScopeEpoch;
    const liveEp = settingsLiveEpoch;
    const commitGen = settingsCommitGen;
    const run = (async (): Promise<SettingsSnapshot | null> => {
      try {
        if (!(await seedCachedSettings(ep, liveEp))) return null;
        if (isClientOffline()) return settingsSnapshot.peek();
        const res = await getVals.call(backend.settings);
        if (ac.signal.aborted || signedOut || liveEp !== settingsLiveEpoch) return settingsSnapshot.peek();
        if (isValuesPayload(res)) {
          if (settingsHydratedLive && isFullSettingsSnapshot(settingsSnapshot.peek())) {
            return settingsSnapshot.peek();
          }
          if (pendingSettingWrites !== 0 || commitGen !== settingsCommitGen) return settingsSnapshot.peek();
          latestSettingsValues = res;
          settingsValuesHydratedLive = true;
          const first = settingsSnapshot.peek() === null;
          if (settingsSchemaCache && settingsSchemaCache.schemaHash === res.schemaHash && loadedSettingsModule) {
            const merged = loadedSettingsModule.mergeSettingsSchemaAndValues(settingsSchemaCache, res);
            if (merged) {
              settingsHydratedLive = true;
              cacheSettingsSnapshot(merged);
              settingsSnapshot.value = merged;
              applySnapshot(merged, first);
              return merged;
            }
          }
          const sparse = buildSparseValuesSnapshot(res);
          settingsSnapshot.value = sparse;
          applySnapshot(sparse, first);
          return sparse;
        }
        if (!isRecord(res) || !Array.isArray(res['sections'])) return settingsSnapshot.peek();
        settingsHydratedLive = true;
        settingsValuesHydratedLive = true;
        settingsHydrateRequested = true;
        if (pendingSettingWrites === 0 && commitGen === settingsCommitGen) {
          cacheSettingsSnapshot(res);
          const first = settingsSnapshot.peek() === null;
          settingsSnapshot.value = res;
          applySnapshot(res, first);
        }
        return res;
      } catch (err) {
        handleSettingsAuthError(err);
        return settingsSnapshot.peek();
      } finally {
        feedbackSlotReserved.value = false;
        if (settingsValuesInflightGen === vg) settingsValuesInflight = null;
      }
    })();
    settingsValuesInflight = run;
    return run;
  };
  const hydrateSettings = (forceFreshValues = true): Promise<SettingsSnapshot | null> => {
    cancelDeferredSettings?.();
    cancelDeferredSettings = null;
    settingsHydrateRequested = true;
    settingsValuesRequested = true;
    seedSettingsFromL1();
    const effFresh = forceFreshValues
      || !backend.settings.getSettingsValues
      || !backend.settings.getSettingsSchema
      || (!latestSettingsValues && !settingsValuesInflight);
    if (settingsInflight && (!forceFreshValues || settingsInflightFresh)) return settingsInflight;
    const g = ++settingsInflightGen;
    const ep = settingsScopeEpoch;
    const liveEp = settingsLiveEpoch;
    const commitGen = settingsCommitGen;
    settingsInflightFresh = effFresh;
    const run = (async (): Promise<SettingsSnapshot | null> => {
      try {
        if (!(await seedCachedSettings(ep, liveEp))) return null;
        if (isClientOffline()) return settingsFullSnapshot.peek();
        const snap = await fetchFullSettings(forceFreshValues);
        if (ac.signal.aborted || signedOut || liveEp !== settingsLiveEpoch || settingsInflightGen !== g || !isRecord(snap) || !Array.isArray(snap['sections'])) {
          return settingsFullSnapshot.peek();
        }
        settingsHydratedLive = true;
        settingsValuesHydratedLive = true;
        if (pendingSettingWrites === 0 && commitGen === settingsCommitGen) {
          cacheSettingsSnapshot(snap);
          const first = !isFullSettingsSnapshot(settingsSnapshot.peek());
          settingsSnapshot.value = snap;
          applySnapshot(snap, first);
        }
        return snap;
      } catch (err) {
        handleSettingsAuthError(err);
        return settingsFullSnapshot.peek();
      } finally {
        feedbackSlotReserved.value = false;
        if (settingsInflightGen === g) {
          settingsInflight = null;
          settingsInflightFresh = false;
        }
      }
    })();
    settingsInflight = run;
    return run;
  };

  const refreshSettingsFromEvent = async (changed: readonly string[]): Promise<void> => {
    if (pendingSettingWrites > 0 || signedOut) return;
    if (changed.length === 0 && !settingsHydrateRequested && !settingsValuesRequested) {
      if (cancelDeferredSettings !== null || !activePluginsSettled.peek()) return;
      await hydrateSettingsValues();
      return;
    }
    if (changed.length === 0 && settingsInflight) {
      await settingsInflight;
      return;
    }
    if (changed.length === 0 && !settingsHydrateRequested && settingsValuesInflight) {
      await settingsValuesInflight;
      return;
    }
    const ep = settingsScopeEpoch;
    try {
      if (!settingsHydrateRequested && !mountedSettings && backend.settings.getSettingsValues && changed.length === 0) {
        settingsValuesHydratedLive = false;
        await hydrateSettingsValues();
        return;
      }
      latestSettingsValues = null;
      const snap = await fetchFullSettings(true);
      if (ac.signal.aborted || signedOut || ep !== settingsScopeEpoch || pendingSettingWrites > 0) return;
      settingsHydratedLive = true;
      settingsValuesHydratedLive = true;
      cacheSettingsSnapshot(snap);
      settingsSnapshot.value = snap;
      applySnapshot(snap, false, changed);
      void mountedSettings?.refreshRawIfOpen();
      void mountedSettings?.refreshDevices({
        reprobe: changed.length === 0 || changed.includes('ui.device_auth'),
        silent: true,
      });
      if (changed.length === 0) invalidateProvidersCache(false);
    } catch (err) {
      handleSettingsAuthError(err);
      // Ignore transient error; keep cached snapshot rendered.
    }
  };

  const hydrateBootstrap = (): Promise<void> => {
    if (liveSync) {
      if (!ac.signal.aborted && !bootstrapSettled.peek()) bootstrapSettled.value = true;
      return Promise.resolve();
    }
    if (bootstrapInflight) return bootstrapInflight;
    const g = ++bootstrapInflightGen;
    const run = (async (): Promise<void> => {
      try {
        const viewer = viewerUserName.peek();
        const data = await backend.fetchBootstrap(
          viewer ? { includeMessages: false, viewerUserName: viewer } : { includeMessages: false },
        );
        if (ac.signal.aborted) return;
        bootstrapFailed = false;
        if (data.uiVersion) uiVersion = data.uiVersion;
        const prevSeq = lastSeq.peek();
        if (typeof data.lastSeq === 'number' && data.lastSeq > prevSeq) lastSeq.value = data.lastSeq;
        if (!explicitMentions.peek()) mentionCandidates.value = data.mentions;
        if (data.uiConstructions !== undefined) {
          constructBootstrapHydrated = true;
          constructHostRef?.hydrateSnapshot(data.uiConstructions, {
            authoritative: true,
            ...(typeof data.lastSeq === 'number' ? { asOfSeq: data.lastSeq } : {}),
            source: 'snapshot',
          });
        }
      } catch {
        bootstrapFailed = true;
        // Tolerate offline bootstrap cleanly.
      } finally {
        if (bootstrapInflightGen === g) {
          bootstrapInflight = null;
        }
        if (!ac.signal.aborted && !bootstrapSettled.peek()) {
          bootstrapSettled.value = true;
        }
      }
    })();
    bootstrapInflight = run;
    return run;
  };

  const notifyThreadRemoved = (threadId: string): void => {
    const id = threadId.trim();
    if (!id) return;
    const cur = params.peek();
    const detailKey = getActiveDetailParam(cur) || 'thread';
    if ((cur[detailKey] ?? '') !== id) return;
    const pg = pageRegistry.peek().byId.get(cur.view);
    const savedText = drafts.get(`thread:${id}`).text;
    setParams({ [detailKey]: pageParamDefault(pg, detailKey) }, { history: 'replace' });
    toast({
      title: `${pg?.detailTitle || 'Thread'} removed \u2014 switched to ${pg?.title || 'root'}`,
      tone: 'neutral',
      durationMs: 4000,
      ...(savedText
        ? {
            action: {
              label: 'Copy draft',
              onAction: () => { void win?.navigator.clipboard?.writeText(savedText).catch(() => {}); },
            },
          }
        : {}),
      document: doc,
    });
  };

  const registerPage = (pageInput: WorkbenchPageInput, sig?: AbortSignal): (() => void) => {
    if (sig?.aborted || ac.signal.aborted) return () => {};
    const parsed = normalizeWorkbenchPageInput(pageInput);
    if (!parsed) return () => {};
    runP0(() => {
      if (headlessStage.peek()) headlessStage.value = null;
      runtimeRegisteredPages.value = Object.freeze([...runtimeRegisteredPages.peek(), parsed]);
      reconcilePageRegistry();
    });
    let removed = false;
    const remove = (): void => {
      if (removed) return;
      removed = true;
      sig?.removeEventListener('abort', remove);
      const next = runtimeRegisteredPages.peek().filter((p) => p !== parsed);
      if (next.length !== runtimeRegisteredPages.peek().length) {
        runP0(() => {
          runtimeRegisteredPages.value = Object.freeze(next);
          reconcilePageRegistry();
        });
      }
    };
    sig?.addEventListener('abort', remove, { once: true });
    return remove;
  };

  const registerWidget = (widgetId: string, mount: WorkbenchWidgetMount): (() => void) => {
    runP0(() => {
      widgetRegistry.value = Object.freeze({ ...widgetRegistry.peek(), [widgetId]: mount });
      navWidgetsVersion.value = navWidgetsVersion.peek() + 1;
      // Headless ad-hoc stage (strictly when loadPlugins === false && initialPages === undefined && 0 registered pages).
      if (headlessStageEligible() && !pageRegistry.peek().byWidgetKind.has(widgetId)) {
        const dot = widgetId.indexOf('.');
        if (dot > 0 && dot < widgetId.length - 1) {
          const prefix = widgetId.slice(0, dot);
          if (prefix !== 'workbench') {
            const cur = headlessStage.peek();
            if (!cur) {
              headlessStage.value = Object.freeze({ prefix, primaryWidget: widgetId });
            } else if (cur.prefix === prefix && !cur.detailWidget && cur.primaryWidget !== widgetId) {
              headlessStage.value = Object.freeze({ ...cur, detailWidget: widgetId });
            }
          }
        }
      }
    });
    return () => {
      const next = { ...widgetRegistry.peek() };
      if (next[widgetId] === mount) {
        delete next[widgetId];
        runP0(() => {
          widgetRegistry.value = Object.freeze(next);
          navWidgetsVersion.value = navWidgetsVersion.peek() + 1;
        });
      }
    };
  };

  const registerChromeSlot = (slot: ChromeSlotContribution): (() => void) => {
    runP0(() => {
      chromeSlots.value = [...chromeSlots.peek().filter((s) => s.id !== slot.id), slot];
    });
    return () => {
      runP0(() => {
        chromeSlots.value = chromeSlots.peek().filter((s) => s !== slot);
      });
    };
  };

  const registerPlugin = (c: WorkbenchPluginContribution): (() => void) => runP0(() => {
    const offs: (() => void)[] = [];
    const pushAll = <T,>(sig: { value: readonly T[]; peek(): readonly T[] }, added: readonly T[]): void => {
      if (!added.length) return;
      sig.value = Object.freeze([...sig.peek(), ...added]);
      offs.push(() => { sig.value = Object.freeze(sig.peek().filter((x) => !added.includes(x))); });
    };
    const plugin = trimStr(c.plugin);
    if (c.widgets) for (const [wid, fn] of Object.entries(c.widgets)) offs.push(registerWidget(wid, fn));
    if (c.chrome) for (const slot of c.chrome) offs.push(registerChromeSlot(slot));
    if (c.pageHooks?.length && plugin) pushAll(pageHookStacks, c.pageHooks.map((hook) => Object.freeze({ plugin, hook })));
    if (c.composer && plugin) pushAll(composerStack, [Object.freeze({ plugin, composer: c.composer })]);
    if (c.commands?.length) {
      const cac = new AbortController();
      for (const spec of c.commands) dispatcher.registerCommand(null, spec, cac.signal);
      offs.push(() => cac.abort());
    }
    if (c.slashAliases?.length && plugin) pushAll(pluginSlashAliases, c.slashAliases.map((spec) => Object.freeze({ plugin, spec })));
    if (c.omniboxProviders?.length) pushAll(extraProviders, [...c.omniboxProviders]);
    if (c.attachmentSources?.length) {
      pushAll(pluginAttachmentSources, c.attachmentSources.flatMap((raw) => {
        const p = (raw.plugin ?? c.plugin).trim();
        const id = raw.id.trim();
        const label = raw.label.trim();
        return p && id && label ? [Object.freeze({ ...raw, plugin: p, id, label, key: `${p}:${id}` })] : [];
      }));
    }
    return () => { runP0(() => { for (const fn of offs) fn(); }); };
  });

  const readQueuedCount = (track: boolean): number => {
    const sync = track ? state.sync.value : state.sync.peek();
    const vis = sync.visiblePendingCount;
    return typeof vis === 'number' && Number.isFinite(vis)
      ? vis
      : (track ? state.outbox.value : state.outbox.peek())
          .filter((e) => (e.status === 'queued' || e.status === 'inflight') && e.quiet !== true).length;
  };

  const applyDeepLinkRoute = (patch: { readonly view: string; readonly store?: string; readonly channel?: string; readonly thread?: string }): void => {
    const { view: targetView, ...extra } = patch;
    if (extra.store != null) {
      if (!isValidSpaceId(extra.store) || isRevoked(spacesSignal.peek(), extra.store)) return;
    } else delete extra.store;
    const extraRec = extra as Readonly<Record<string, string | undefined>>;
    const pg = pageRegistry.peek().byId.get(targetView), sp = pg?.scopeParam, dp = pg?.detailParam;
    if (Object.keys(extra).length) {
      setParams(
        {
          ...extra,
          ...(pg && sp && dp && extraRec[sp] !== undefined && extraRec[dp] === undefined
            ? { [dp]: pageParamDefault(pg, dp) }
            : {}),
          view: targetView,
        },
        { history: 'push' },
      );
    } else navigateView(targetView);
  };
  const hasNativeBg = (cap: string): boolean =>
    isNativeHost && (platformAdapter.capabilities.has('background.v1') || platformAdapter.capabilities.has(cap));
  const hasNativeBgDelta = hasNativeBg('background.delta_v1');
  const hasNativeBgOutbox = hasNativeBg('background.outbox_v1');
  const SW_TREE_QUERY = fr({ edge_kinds: fr(['replies_to']), exclusion: fr({ exclude_tags: fr(['superseded']) }), limit: 75 });
  const resolveDirectStoreBase = (): string => {
    const b = dsBinding;
    const entry = b && (b.config.stores.find((s) => s.id === (storeId !== 'default' ? storeId : b.activeStoreId)) ?? b.config.stores[0]);
    const raw = entry?.url.trim().replace(/\/+$/, '') ?? '';
    return raw && b && raw.startsWith('/') && b.basePath && !raw.startsWith(`${b.basePath}/`) && raw !== b.basePath
      ? `${b.basePath}${raw}`
      : raw;
  };
  const syncFence = () => {
    const re = lastRevEpoch.get(storeId);
    return {
      storeId,
      ...(lastBoundStoreUid ? { storeUid: lastBoundStoreUid } : {}),
      ...(knownSchemaVersion > 0 ? { schemaVersion: knownSchemaVersion } : {}),
      ...(re ? { revEpoch: re } : {}),
    };
  };
  const buildSwSyncContext = (seq?: number): SwPushContext => {
    const sb = resolveDirectStoreBase();
    return {
      principalHash: prefetch.scope.principal || principalHash,
      ...syncFence(),
      lastSeq: typeof seq === 'number' && seq > 0 ? seq : lastSeq.peek(),
      storeApiBase: sb,
      treeQuery: sb ? SW_TREE_QUERY : null,
    };
  };
  const syncSwPushContext = (seq?: number): void => {
    if (isNativeHost || !swHandle?.supported || signedOut || ac.signal.aborted) return;
    void swHandle.setPushContext?.(buildSwSyncContext(seq)).catch(() => false);
  };
  syncSwPushContextRef = syncSwPushContext;
  const ingestStagedDelta = (raw: unknown, persist: boolean): boolean => {
    if (signedOut || ac.signal.aborted || !principalHash) return false;
    const d = normalizeStagedDelta(raw);
    if (!d || d.instanceId !== instanceId || d.storeId !== storeId || d.principalHash !== principalHash) return false;
    if (d.storeUid && lastBoundStoreUid && d.storeUid !== lastBoundStoreUid) return false;
    const cur = Math.max(lastSeq.peek(), stagedDeltaHeadSeq);
    const prev = stagedDelta.peek();
    if (!d.resyncRequired && (d.headSeq <= cur || (prev !== null && d.headSeq < prev.headSeq))) return false;
    if (prev && prev.headSeq === d.headSeq && prev.sinceSeq === d.sinceSeq
      && prev.hasMore === d.hasMore && prev.truncated === d.truncated && prev.resyncRequired === d.resyncRequired) {
      return false;
    }
    const complete = !d.resyncRequired && d.hasMore !== true && d.truncated !== true;
    const compact: StagedDeltaRecord = d.stagedSyncJson !== undefined
      ? (() => { const { stagedSyncJson: _s, ...rest } = d; return Object.freeze(rest); })()
      : d;
    stagedDelta.value = compact;
    if (d.resyncRequired) {
      stagedDeltaHeadSeq = 0;
    } else if (complete && d.sinceSeq <= cur && d.headSeq > cur) {
      stagedDeltaHeadSeq = d.headSeq;
    }
    const hadRawSyncJson = isRecord(raw) && ('stagedSyncJson' in raw || 'staged_sync_json' in raw);
    const saveCompact = (): void => { void idbStorage?.saveLocal(SW_STAGED_DELTA_KEY, compact as unknown as JsonValue).catch(() => undefined); };
    if (persist || (hadRawSyncJson && d.stagedSyncJson === undefined)) saveCompact();
    if (d.stagedSyncJson !== undefined || (d.events && d.events.length > 0 && readCache)) {
      const targetSeq = d.headSeq;
      const shouldStripIdb = !persist && d.stagedSyncJson !== undefined;
      void (async () => {
        if (directStoreReady) await directStoreReady.catch(() => null);
        if (signedOut || ac.signal.aborted) return;
        const m = await loadPushClientModule();
        if (signedOut || ac.signal.aborted) return;
        if (readCache) {
          const sb = resolveDirectStoreBase();
          await m.ingestStagedSyncIntoReadCache(d, readCache, {
            ...syncFence(),
            ...(sb ? { storeBase: sb } : {}),
            currentHeadSeq: Math.max(cur, lastSeq.peek()),
          }).catch(() => undefined);
        }
        if (shouldStripIdb && !signedOut && !ac.signal.aborted && stagedDelta.peek()?.headSeq === targetSeq) saveCompact();
      })().catch(() => undefined);
    }
    const badgeTotal = d.badges.unread + (d.badges.needsYou ?? Math.max(d.badges.waiting, d.badges.decide));
    void (badgeTotal > 0 ? platformAdapter.background.setBadge(badgeTotal) : platformAdapter.background.clearBadge()).catch(() => false);
    return true;
  };
  const drainNativeStagedDeltas = (): void => {
    if (!hasNativeBgDelta || signedOut || ac.signal.aborted) return;
    void platformAdapter.background.drainStagedDeltas().then(async (list) => {
      if (signedOut || ac.signal.aborted || !list.length) return;
      const all = list.some((d) => Boolean(d.stagedSyncJson))
        ? await loadPushClientModule().then((m) => m.drainNativeStagedDeltaPages(platformAdapter, list)).catch(() => list)
        : list;
      if (signedOut || ac.signal.aborted) return;
      for (const d of all) ingestStagedDelta(d, true);
    }).catch(() => undefined);
  };
  const drainSwStagedDelta = (): void => {
    if (isNativeHost || !swHandle?.supported || signedOut || ac.signal.aborted) return;
    void swHandle.drainStagedDeltas?.(principalHash, storeId).then((raw) => {
      if (raw) ingestStagedDelta(raw, false);
    }).catch(() => undefined);
  };
  drainSwStagedDeltaRef = drainSwStagedDelta;
  const ensurePushController = (): Promise<PushController> =>
    pushCtrl ? Promise.resolve(pushCtrl) : (pushCtrlPromise ??= loadPushClientModule().then((m) => (pushCtrl = m.attachShellPushController([
      platformAdapter, directAwareClient, instanceId, principalHash, storeId, basePath,
      () => swHandle, () => buildSwSyncContext(), win ?? null, safeLocalStorage,
      stagedDelta.peek(), stagedDeltaHeadSeq, (d) => { ingestStagedDelta(d, true); },
    ]))));
  const ensureNativeOutboxBridge = (): Promise<NativeOutboxBridge | null> => {
    const isStopped = () => signedOut || ac.signal.aborted;
    if (!hasNativeBgOutbox || isStopped()) return Promise.resolve(null);
    if (nativeOutboxBridge) return Promise.resolve(nativeOutboxBridge);
    return nativeOutboxPromise ??= loadPushClientModule().then((m) => isStopped() ? null : (nativeOutboxBridge = m.attachShellNativeOutbox([
      platformAdapter, storeId, state.ready, () => state.outbox.peek(), () => lastSeq.peek(),
      (id) => activeOfflineCache.getBlob(id), stateStorage, (msg) => dispatchStateTabMsg?.(msg), isStopped,
    ])));
  };
  const drainNativeOutboxReceipts = (): Promise<void> =>
    !hasNativeBgOutbox || signedOut || ac.signal.aborted
      ? Promise.resolve()
      : ensureNativeOutboxBridge().then((b) => b?.drainAndReconcile()).then(() => undefined, () => undefined);
  if (hasNativeBgOutbox) {
    ensureNativeOutboxBridgeRef = ensureNativeOutboxBridge;
    nativeOutboxBootDrain = drainNativeOutboxReceipts();
  }
  if (hasNativeBgDelta) {
    drainNativeStagedDeltas();
    unsubNativeStagedDelta = platformAdapter.background.onStagedDelta((d) => { ingestStagedDelta(d, true); });
  }
  stopBgOutboxSyncEffect = effect(() => {
    const entries = state.outbox.value;
    const off = isClientOffline();
    if (signedOut || ac.signal.aborted || !entries.length) return;
    const isPending = (e: OutboxEntry): boolean => e.storeId === storeId && (e.status === 'queued' || e.status === 'inflight');
    if (isNativeHost) {
      if (hasNativeBgOutbox && entries.some(isPending)) {
        void ensureNativeOutboxBridge().then((b) => b?.handoff(entries)).catch(() => false);
      }
      return;
    }
    if (off && swHandle?.supported && entries.some((e) => isPending(e) && e.door === 'two-way' && !e.action && !e.blobRefs?.length)) {
      const reg = swHandle.getRegistration?.() as (ServiceWorkerRegistration & { sync?: { register?(tag: string): Promise<void> } }) | null | undefined;
      if (reg?.sync?.register) {
        syncSwPushContext();
        void reg.sync.register(SW_OUTBOX_SYNC_TAG).catch(() => undefined);
      }
    }
  });

  let iosWarmInit: Promise<void> | null = null;
  if (isNativeHost || hasShellWarm) {
    const initNativeWarm = (m: LazyIosShellWarmModule): void => {
      if (ac.signal.aborted || signedOut) return;
      iosWarmer = m.createIosShellWarmer<WorkbenchPluginManifest>({
      platform: platformAdapter,
      origin: win?.location?.origin ?? '',
      basePath,
      instanceId,
      liveUiVersion: loadedUiBuildId,
      hotReload: isHotReload,
      getSchemaVersion: () => knownSchemaVersion,
      isOnline: () => !isClientOffline(),
      fetch: (url, init) => client.fetch(url, init),
      fetchManifest: () => backend.fetchPluginManifest(),
      persistManifest: (mf, ctx) =>
        persistPluginManifest(mf, true, [ctx.priorWarmedVersion, ctx.liveVersion, mf.uiVersion]),
      pruneManifests: (keep) => (!signedOut && offlineCache ? offlineCache.prunePluginManifests(keep) : Promise.resolve(0)),
      onUpdateReady: (ver) => {
        hotReload.notifyStagedUpdate(ver);
      },
      signal: ac.signal,
    });
    stopQueuedCountEffect = effect(() => {
      iosWarmer?.reportQueuedCount(readQueuedCount(true));
    });
    nativeBridge = m.attachNativePlatformBridge({
      platform: platformAdapter,
      warmer: iosWarmer,
      rootStyle: doc.documentElement?.style ?? null,
      rootElement: doc.documentElement ?? null,
      onInsetsApplied: () => {
        shell.measure?.();
        refreshViewport();
      },
      prefetch,
      touchTarget: doc,
      resolveTouchIntent: (ev) => {
        const tgt = ev.target ?? null, b = findNavBtn(tgt);
        const t = b ? navBtnTarget(b) : resolveOmniboxGoOptionTarget(omniOpt(tgt));
        const sp = t && isNavPrefetchAllowed() ? buildNavIntent(t) : null;
        return sp ? { key: sp[0], loader: sp[1], ...(sp[2] ? { opts: { domain: sp[2] } } : {}) } : null;
      },
      ...(win?.matchMedia ? { matchMedia: win.matchMedia.bind(win) } : {}),
      ...(offlineCache ? { offlineCache } : {}),
      getQueuedCount: () => readQueuedCount(false),
      isOnline: () => (win?.navigator ? win.navigator.onLine !== false : true),
      ...(nativeRefreshSession ? { refreshSession: nativeRefreshSession } : {}),
      onFlushState: () => {
        omniboxRef?.flushActiveDraft();
        void state.flushCheckpoint().catch(() => undefined);
        if (hasNativeBgOutbox) void ensureNativeOutboxBridge().then((b) => b?.handoff(state.outbox.peek(), true)).catch(() => false);
      },
      onPauseSse: () => {
        sseLive = false;
        storeTransport?.pause();
      },
      onNetworkState: (online) => {
        if (online) {
          if (syncPhase.peek() === 'offline') syncPhase.value = 'reconnecting';
          void drainNativeOutboxReceipts().finally(() => { if (!signedOut && !ac.signal.aborted) state.retryNow(); });
        } else {
          sseLive = false;
          syncPhase.value = 'offline';
          emitTransportStatus?.('offline');
        }
      },
      onReopenSse: (sessionRefreshed) => {
        if (sessionRefreshed || (hasNativeAuth && state.sync.peek().authRequired)) {
          storeTransport?.resumeAuth();
          state.resumeAuth();
          pfAuth();
        } else {
          storeTransport?.reopen();
        }
      },
      onDrainOutbox: () => {
        void drainNativeOutboxReceipts().finally(() => {
          if (signedOut || ac.signal.aborted) return;
          for (const entry of state.outbox.peek()) {
            if (entry.status === 'unknown') {
              void state.checkUnknown(entry.clientOpId).catch(() => undefined);
            }
          }
          state.retryNow();
        });
      },
      onResumeWarm: () => {
        drainNativeStagedDeltas();
        void drainNativeOutboxReceipts();
        void hotReload.checkVersionOnResume();
        if (liveSync && win) iosWarmer?.schedule({ reason: 'resume', forceFetch: true });
      },
      onDeepLink: applyDeepLinkRoute,
      signal: ac.signal,
    });
    };
    if (iosWarmMod) {
      initNativeWarm(iosWarmMod);
    } else {
      iosWarmInit = loadIosShellWarmModule().then(initNativeWarm, () => undefined);
    }
  }

  const handle: WorkbenchHandle = {
    client,
    platformAdapter,
    shell,
    document: doc,
    params,
    view,
    thread,
    pages: enabledPages,
    nav: navController,
    canGoBack,
    viewportMode,
    keyboardOpen,
    dispatcher,
    keyEngine,
    drivables,
    webmcp,
    get widgets(): WidgetRegistry {
      return v2WidgetsRef!;
    },
    get constructions(): WorkbenchConstructHost {
      return constructHostRef!;
    },
    frameBridge,
    queue: frameQueue,
    state,
    bottombar,
    omnibox,
    drafts,
    feedback,
    settingsSnapshot,
    pluginsSettled,
    disabledPlugins,
    attachmentSources,
    spaces: spacesSignal,
    linkedWorkbenches: linkedWorkbenchesSignal,
    activeSpaceId,
    targetSpace,
    setActiveSpace,
    setSpaces,
    setSpaceHealth,
    getSpaceCache,
    refreshAttachmentSources,
    refreshPluginManifest,
    setParams,
    navigateView,
    openCloudLauncher,
    goBack,
    openDetail,
    closeDetail,
    openThread,
    closeThread,
    notifyThreadRemoved,
    registerPage,
    registerWidget,
    registerChromeSlot,
    registerPlugin,
    mountAuxView,
    chromeSummary,
    subscribeStoreDelta,
    subscribeScopedDelta,
    subscribeTraces: (scopes, sig) => storeTransport?.subscribeTraces(scopes, sig) ?? (() => {}),
    setMentionCandidates: (c) => {
      runP0(() => batch(() => {
        explicitMentions.value = true;
        mentionCandidates.value = [...c];
      }));
    },
    activeBindings,
    applyShortcutOverrides: (overrides) => runP0(() => applyShortcutOverrides(overrides)),
    isOffline: isActionOffline,
    setOnline: (online) => runP0(() => {
      forcedOffline = !online;
      if (!online) sseLive = false;
      syncPhase.value = online ? 'live' : 'offline';
      if (online && hasNativeBgOutbox) {
        void drainNativeOutboxReceipts().finally(() => {
          if (signedOut || ac.signal.aborted || forcedOffline) return;
          emitTransportStatus?.('live');
          state.retryNow();
        });
      } else {
        emitTransportStatus?.(online ? 'live' : 'offline');
        if (online) state.retryNow();
      }
      if (online) {
        if (liveSync) void hotReload.checkVersionOnResume();
        if (bootstrapFailed) void hydrateBootstrap();
        retryActiveFailedPlugin();
      }
    }),
    persistSetting: (path, value, pOpts) => persistSettingIfAvailable(path, value, pOpts?.reset === true),
    refreshTables,
    subscribeStoreEvents,
    hydrateSettings: () => hydrateSettings(true),
    inspect: () => Object.freeze({
      view: params.peek().view,
      thread: thread.peek(),
      pages: pageRegistry.peek().pages.map((pg) => pg.id),
      target: omnibox.target.peek(),
      canGoBack: canGoBack.peek(),
      builtinBindings: activeBindings('builtin'),
      userBindings: userBindings.peek(),
      pendingOutbox: state.outbox.peek().filter((e) => e.status !== 'acked').length,
      pendingRestartKeys: [...pendingRestartKeys.peek()],
      disabledPlugins: [...disabledPlugins.peek()],
      drivables: drivables.enumerate(),
      queue: frameQueue.stats(),
      viewLifecycle: viewLifecycle.inspect(),
      readCache: readCache ? readCache.stats(state.sync.peek().storeId || storeId) : null,
      syncEngine: syncEng ? syncEng.stats() : null,
      prefetch: prefetch.stats(),
    }),
    offlineCache,
    readCache,
    prefetch,
    stagedDelta,
    async signOut(soOpts) {
      if (signedOut) return;
      signedOut = true;
      viewerPrincipal = '';
      catalogUpdateCount.value = 0;
      serverUpdatingSig.value = false;
      clearBadgeCache({ disable: true });
      clearDraftsMemory();
      wipeComputer(true);
      pfExpire(true);
      wipeEdgeCache();
      clearStagedDelta(false);
      nativeOutboxBridge?.dispose();
      nativeOutboxBridge = null;
      nativeOutboxPromise = null;
      nativeOutboxBootDrain = null;
      ensureNativeOutboxBridgeRef = null;
      const wasOffline = isClientOffline();
      const idbFactory = getIdbFactory(win ?? null);
      const pushPurgeP: Promise<unknown> = pushCtrl
        ? pushCtrl.purgeOnSignOut().catch(() => undefined)
        : isNativeHost
          ? boundedWait(Promise.all([
              platformAdapter.background.clearBadge().catch(() => false),
              platformAdapter.background.clearStagedDeltas().catch(() => undefined),
            ]), 60, undefined)
          : (() => {
              const nv = win?.navigator as (Navigator & { clearAppBadge?(): Promise<void> }) | undefined;
              const sid = readStorageKey(safeLocalStorage, wbStorageKey(instanceId, 'push_sub_id'))?.trim() ?? '';
              const delP = !wasOffline && /^[A-Za-z0-9._-]{1,64}$/.test(sid)
                ? Promise.resolve().then(() => directAwareClient.fetch(`/api/push/subscriptions/${encodeURIComponent(sid)}`, { method: 'DELETE' })).catch(() => undefined)
                : Promise.resolve();
              return boundedWait(Promise.all([
                Promise.resolve().then(() => nv?.clearAppBadge?.()).catch(() => undefined),
                delP,
              ]), 40, undefined);
            })();
      await Promise.all([
        performInstanceSignOut({
          instanceId,
          basePath,
          unregisterSw: soOpts?.disconnect === true,
          indexedDB: idbFactory,
          localStorage: safeLocalStorage,
          sessionStorage: safeSessionStorage,
          serviceWorker: win?.navigator?.serviceWorker ?? null,
          caches: win?.caches ?? null,
          offlineCache,
          onFenceAndClear: () => {
            // Use destroy() (state.dispose() -> wipe()) rather than state.purgeAll() so sibling
            // subpath instances' sessionStorage keys are preserved; purgeInstance wipes this instance.
            cancelSettingsIdleWarm?.();
            cancelSettingsIdleWarm = null;
            resetSettingsRemoteState(true);
            resetChromeSummary();
            clearBadgeCache({ disable: true });
            approvals?.reset();
            storeTransport?.pauseAuth();
            void readCache?.purgeAuth().catch(() => undefined);
            clearPersistedAndActiveFilters(!idbStorage);
            handle.destroy();
          },
          logoutFetch: (sig) => pushPurgeP.then(() => directAwareClient.fetch('/api/auth/logout', { method: 'POST', signal: sig })),
          waitForLogout: !wasOffline,
          ...(hasNativeAuth ? { platformSignOut: () => platformAdapter.auth.signOut() } : {}),
        }),
        pushPurgeP,
      ]);
      if (soOpts?.navigate === false) return;
      if (!hasNativeAuth && !wasOffline && win && !options.url) {
        try { win.location.replace(`${basePath}/`); return; } catch { /* fall through */ }
      }
      renderSignedOutScreen();
    },
    destroy() {
      if (ac.signal.aborted) return;
      for (const id of [...mountedSlots.keys()]) unmountSlot(id);
      for (const entry of pageDom.values()) {
        entry.abort.abort();
        entry.container.remove();
      }
      pageDom.clear();
      if (headlessDom) {
        headlessDom.split.remove();
        headlessDom = null;
      }
      constructHostRef?.dispose();
      constructHostRef = null;
      frameHostRef?.dispose();
      frameHostRef = null;
      mountedSettings = null;
      stopLayoutEffect();
      railPrefs.dispose();
      actionLayouts.dispose();
      abortNavPinFlights();
      navToasts.clear();
      clearUpdateToast();
      stopUpdateOfflineEffect();
      stopUnifiedUpdates?.();
      navPinHandlers.clear();
      navLayouts.dispose();
      stopQueuedCountEffect?.();
      stopQueuedCountEffect = null;
      stopBgOutboxSyncEffect?.();
      stopBgOutboxSyncEffect = null;
      unsubNativeStagedDelta?.();
      unsubNativeStagedDelta = null;
      pushCtrl?.dispose();
      pushCtrl = null;
      pushCtrlPromise = null;
      nativeOutboxBridge?.dispose();
      nativeOutboxBridge = null;
      nativeOutboxPromise = null;
      nativeOutboxBootDrain = null;
      ensureNativeOutboxBridgeRef = null;
      drainSwStagedDeltaRef = null;
      syncSwPushContextRef = null;
      clearStagedDelta(false);
      stopApprovalsLink?.();
      stopApprovalsLink = null;
      approvals?.dispose();
      approvals = null;
      nativeBridge?.dispose();
      nativeBridge = null;
      iosWarmer?.dispose();
      iosWarmer = null;
      bindingAbort?.abort();
      drafts.dispose();
      stopThemeSub();
      swHandle?.dispose();
      swHandle = null;
      wipeEdgeCache();
      resetAttachmentRecents();
      prefetch.dispose();
      if (gSym[PREFETCH_SYMBOL] === prefetch) gSym[PREFETCH_SYMBOL] = undefined;
      clearTimeout(syncStartTimer ?? undefined);
      readCache?.dispose();
      if (offlineCache) {
        offlineCache.revokeAllBlobUrls();
        const g = globalThis as Record<symbol, unknown>;
        if (g[OFFLINE_CACHE_SYMBOL] === offlineCache) delete g[OFFLINE_CACHE_SYMBOL];
      }
      state.dispose();
      clearViewSnaps();
      viewLifecycle.clear();
      curLifecycleActive = null;
      for (const c of [pausedFx, inflightFx, pausedAnims, paneToPage, pageToPanes, dirtyParamPanes, pendingResume, bufferedDeltaFlushers, detailOriginButtons]) c.clear();
      detachEffectScheduler();
      frameQueue.dispose();
      idbStorage?.close();
      storeTransport?.close();
      ac.abort();
      shell.remove();
      confirmGate.remove();
    },
  };
  destroySelf = () => handle.destroy();

  drivables.attachDrivable(shell, {
    kind: 'workbench',
    key: 'workbench.shell',
    label: 'Workbench',
    state: () => ({
      view: params.peek().view,
      thread: thread.peek(),
      pages: pageRegistry.peek().pages.map((pg) => pg.id),
      canGoBack: canGoBack.peek(),
      pendingOutbox: state.outbox.peek().filter((e) => e.status !== 'acked').length,
      pendingRestartCount: pendingRestartCount.peek(),
    }),
  }, { signal: ac.signal });

  let initialSettingsPromise: Promise<SettingsSnapshot | null> | null = null;
  const ensureSettingsHydrated = (): Promise<SettingsSnapshot | null> => {
    cancelDeferredSettings?.();
    cancelDeferredSettings = null;
    if (settingsInflight) return settingsInflight;
    if (settingsHydratedLive && isFullSettingsSnapshot(settingsSnapshot.peek())) {
      return Promise.resolve(settingsSnapshot.peek());
    }
    if (params.peek().view === SETTINGS_PAGE_ID && !disabledPlugins.peek().includes('workbench')) {
      void loadSettingsModule().catch(() => undefined);
      if (hasImplicitProviderSetup) void loadProviderOnboardingModule().catch(() => undefined);
      void primeSettingsAux();
    }
    const run = hydrateSettings(false);
    if (!initialSettingsPromise) initialSettingsPromise = run;
    return run;
  };
  ensureSettingsHydratedRef = ensureSettingsHydrated;

  const scheduleP2Idle = (task: () => void, delayMs = 48, _idleTimeoutMs = 1_200): (() => void) => {
    if (ac.signal.aborted) return () => {};
    let cancelled = false;
    let rafId: number | null = null;
    let timerId: ReturnType<typeof setTimeout> | null = null;
    let cancelP2: (() => void) | null = null;
    const cancel = (): void => {
      if (cancelled) return;
      cancelled = true;
      ac.signal.removeEventListener('abort', cancel);
      if (rafId !== null && win && typeof win.cancelAnimationFrame === 'function') {
        win.cancelAnimationFrame(rafId);
        rafId = null;
      }
      if (timerId !== null) {
        clearTimeout(timerId);
        timerId = null;
      }
      if (cancelP2) {
        const stopP2 = cancelP2;
        cancelP2 = null;
        stopP2();
      }
    };
    const fire = (): void => {
      cancelP2 = null;
      timerId = null;
      if (cancelled || ac.signal.aborted) return;
      cancelled = true;
      ac.signal.removeEventListener('abort', cancel);
      task();
    };
    const queueIdle = (): void => {
      rafId = null;
      timerId = null;
      if (cancelled || ac.signal.aborted) return;
      cancelP2 = frameQueue.schedule('P2', fire, { signal: ac.signal });
    };
    ac.signal.addEventListener('abort', cancel, { once: true });
    if (win && typeof win.requestAnimationFrame === 'function') {
      rafId = win.requestAnimationFrame(() => {
        rafId = null;
        if (cancelled || ac.signal.aborted) return;
        timerId = setTimeout(queueIdle, 0);
      });
    } else {
      timerId = setTimeout(queueIdle, delayMs);
    }
    return cancel;
  };

  const restorePaneScrollTop = (host: HTMLElement, scrollTop: number, guard: () => boolean): void => {
    const apply = (): void => {
      if (ac.signal.aborted || !guard()) return;
      const sc = findPaneScrollElement(host);
      if (sc && sc.clientHeight > 0 && sc.scrollTop !== scrollTop) {
        sc.scrollTop = scrollTop;
      }
    };
    // Restore in rAF (before paint) instead of forcing synchronous layout inside openDetail/view switches.
    if (win && typeof win.requestAnimationFrame === 'function') {
      win.requestAnimationFrame(apply);
    } else {
      queueMicrotask(apply);
    }
  };

  const ensureSlotMounted = (
    widgetId: string,
    host: HTMLElement,
    fallback: (host: HTMLElement, sig: AbortSignal) => void | (() => void),
    fallbackKey = 'default',
    explicitPageId?: string,
  ): void => {
    const customFn = widgetRegistry.peek()[widgetId];
    const effectiveFallbackKey = customFn ? 'custom' : fallbackKey;
    const existing = mountedSlots.get(widgetId);
    if (
      existing
      && existing.customFn === customFn
      && existing.fallbackKey === effectiveFallbackKey
      && (!existing.host || existing.host === host)
    ) {
      return;
    }
    const pageId = explicitPageId
      ?? (typeof host.closest === 'function' ? host.closest('[data-wb-view]')?.getAttribute('data-wb-view') ?? null : null);
    unmountSlot(widgetId);
    host.replaceChildren();
    if (pageId) registerSlotPanes(pageId, widgetId);
    const sac = new AbortController();
    const slotPaneId = `slot:${widgetId}`;
    let cleanup: (() => void) | null = null;
    runInViewSlotScope(pageId, slotPaneId, sac.signal, () => {
      if (customFn) {
        const ret = customFn(host, {
          widgetId,
          params,
          setParams,
          openThread,
          closeThread,
          dispatcher,
          state,
          signal: sac.signal,
          workbench: handle,
        });
        if (typeof ret === 'function') cleanup = ret;
      } else {
        const ret = fallback(host, sac.signal);
        if (typeof ret === 'function') cleanup = ret;
      }
    });
    mountedSlots.set(widgetId, { abort: sac, cleanup, customFn, fallbackKey: effectiveFallbackKey, pageId, host });
  };

  const unmountPageDomEntry = (entry: PageDomEntry): void => {
    const pg = entry.page;
    const primSlotId = pg.mode === 'frame' ? `frame:${pg.id}:primary` : (pg.widget ?? `page:${pg.id}`);
    unmountSlot(primSlotId);
    entry.primarySlot.replaceChildren();
    if (entry.detailSlot) {
      const detSlotId = pg.mode === 'frame' ? `frame:${pg.id}:detail` : (pg.detailWidget ?? `page:${pg.id}:detail`);
      unmountSlot(detSlotId);
      entry.detailSlot.replaceChildren();
    }
    entry.abort.abort();
    entry.container.remove();
  };

  const syncPageDomContainers = (reg: WorkbenchPageRegistry): void => {
    const want = new Set<string>();
    for (const pg of reg.pages) {
      if (pg.id === SETTINGS_PAGE_ID) continue;
      want.add(pg.id);
      const key = pageDomKey(pg);
      const prev = pageDom.get(pg.id);
      if (prev && prev.key === key) {
        if (prev.page !== pg) pageDom.set(pg.id, { ...prev, page: pg });
        continue;
      }
      if (prev) {
        unmountPageDomEntry(prev);
        pageDom.delete(pg.id);
      }
      const created = createPageDomEntry(pg);
      pageDom.set(pg.id, created);
      viewsEl.insertBefore(created.container, peekEdgeBtn);
    }
    for (const [id, entry] of [...pageDom]) {
      if (!want.has(id)) {
        unmountPageDomEntry(entry);
        pageDom.delete(id);
        cleanupRemovedView(id);
      }
    }
  };

  const mountFramePageSlot = (
    slotId: string,
    page: WorkbenchPageDescriptor,
    frameUrl: string,
    title: string,
    host: HTMLElement,
    offline: boolean,
  ): void => {
    if (offline) {
      const livePrev = mountedSlots.get(slotId);
      const liveFh = activeFrameHandles.get(slotId);
      if (page.plugin === CU_ID && !state.sync.peek().authRequired && !signedOut && livePrev?.fallbackKey?.startsWith('frame-live:') && liveFh) {
        if (!cuOff) { cuOff = true; liveFh.frame.sendAvailability?.({ status: 'unavailable', reason: 'offline', reload_pending: false, host_message: '' }); }
        return;
      }
      const offKey = `frame-offline:${frameUrl}`;
      ensureSlotMounted(
        slotId,
        host,
        (h) => {
          mountPageStateCard(
            h,
            'offline',
            `${title} unavailable offline`,
            'Reconnect to load this sandboxed plugin page.',
          );
        },
        offKey,
      );
      return;
    }
    if (page.plugin === CU_ID && signedOut) return;
    const pageEntry = manifestEntries.peek().find((e) => e.name === page.plugin);
    const pageCaps = resolveFramePageCapabilities(pageEntry, frameUrl);
    const pagePolicy = resolveFrameCommitPolicy(pageEntry, pageCaps, page.plugin);
    const liveKey = `frame-live:${frameUrl}:${title}:${JSON.stringify([pageCaps, pagePolicy])}`;
    const existing = mountedSlots.get(slotId);
    if (existing && existing.fallbackKey === liveKey) {
      if (page.plugin === CU_ID && cuOff) {
        cuOff = false;
        activeFrameHandles.get(slotId)?.frame.sendAvailability?.({ status: 'ready', reason: 'online', reload_pending: false, host_message: '' });
      }
      return;
    }
    unmountSlot(slotId);
    if (page.plugin === CU_ID) cuOff = false;
    host.replaceChildren();
    const sac = new AbortController();
    void ensureFrameComponentDefined().catch((err: unknown) => {
      if (!sac.signal.aborted) pushError(`frame ${page.id}: ${errStr(err)}`);
    });
    const frame = doc.createElement('imp-frame') as ImpFrame;
    frame.className = 'imp-wb-frame-host';
    frame.title = title;
    frame.maxHeight = 'fill';
    if (pageCaps) frame.capabilities = pageCaps;
    frame.commitPolicy = pagePolicy;
    frame.hostBridge = page.plugin === CU_ID ? cuFrameBridge : frameBridge;
    frame.srcUrl = frameUrl;
    frame.addEventListener('imp-ready', () => {
      if (sac.signal.aborted) return;
      const cur = params.peek(), base = paramsToJsonObject(cur), act = cur.view === page.id;
      frame.sendParams(page.plugin === CU_ID ? { ...(act ? base : {}), _chords: cuChords(), _active: act } : base);
    }, { signal: sac.signal });
    frame.addEventListener('imp-error', (ev: Event) => {
      const d = (ev as CustomEvent<{ code?: string; detail?: string } | undefined>).detail;
      if (d?.detail) pushError(`frame ${page.id}: ${d.detail}`);
    }, { signal: sac.signal });
    host.append(frame);
    activeFrameHandles.set(slotId, { pageId: page.id, frame });
    const cleanup = (): void => {
      activeFrameHandles.delete(slotId);
      frame.remove();
    };
    mountedSlots.set(slotId, { abort: sac, cleanup, customFn: undefined, fallbackKey: liveKey });
  };

  let bootDetailValue = (() => {
    const p = params.peek();
    const dk = getActiveDetailParam(p);
    return dk ? (p[dk] ?? '') : (p['thread'] ?? '');
  })();
  const SKIP_IN_RE = /^(password|hidden|file|checkbox|radio|button|submit|reset|image|range|color)$/;
  const SKIP_AC_RE = /^(current-password|new-password|one-time-code)$/;
  const readViewportStamp = (w: number): WorkbenchViewportStamp => {
    const t = themeSig.peek();
    return { width: w, height: win?.innerHeight ?? 900, themeKey: `${t.id}:${t.scheme}:${t.contrast}:${t.density}:${t.textScale}:${+t.forcedColors}` };
  };
  const viewTargets = (id: string): { c: HTMLElement; s: Array<[string, HTMLElement]> } | null => {
    if (id === SETTINGS_PAGE_ID) return { c: settingsPane, s: [['p', settingsSlot]] };
    const e = pageDom.get(id);
    return e ? { c: e.container, s: e.detailSlot ? [['p', e.primarySlot], ['d', e.detailSlot]] : [['p', e.primarySlot]] } : null;
  };
  const setViewState = (el: HTMLElement, st: WorkbenchViewLifecycleState): void => {
    setDataFlag(el, 'viewState', st);
    const cv = st === 'active' ? '' : 'hidden';
    if (el.style && el.style.contentVisibility !== cv) el.style.contentVisibility = cv;
  };
  const emitLc = (pageId: string, state: WorkbenchViewLifecycleState, dirty = false, tr?: WorkbenchViewTransition): void => {
    const detail: WorkbenchViewLifecycleEventDetail = Object.freeze({
      pageId, state, dirty,
      viewportChanged: tr?.viewportChanged ?? false,
      themeChanged: tr?.themeChanged ?? false,
      needsLayoutSync: tr?.needsLayoutSync ?? false,
    });
    const tg = viewTargets(pageId);
    if (tg && typeof CustomEvent === 'function') {
      for (const el of [tg.c, ...tg.s.map((x) => x[1])]) {
        try { el.dispatchEvent(new CustomEvent(WORKBENCH_VIEW_LIFECYCLE_EVENT, { detail })); } catch { /* isolate */ }
      }
    }
    const fn = pageHooks.peek().get(pageId)?.onViewStateChange;
    if (fn) try { fn(state, detail); } catch (e) { pushError(`lifecycle ${pageId}: ${errStr(e)}`); }
  };
  const snapKey = (r: string, el: HTMLElement, i: number, field: boolean): string => {
    const g = (e: Element | null, a: string): string | null => e?.getAttribute(a) ?? null;
    const p = field ? `${r}:${el.tagName.toLowerCase()}` : r;
    const part = g(el, 'data-part'), pe = el.parentElement;
    // Key custom-element inner [data-part="control"] fields (e.g. <imp-input>) by their host so
    // hibernating Settings/views never replays one field's value into an empty sibling filter.
    const h = field && part === 'control' && pe?.tagName.includes('-') ? pe : null;
    const mk = g(h, 'data-setting-map-key'), mv = g(h, 'data-setting-map-value');
    const k = (field && (g(el, 'data-draft-key') || g(h, 'data-draft-key')))
      || el.id || h?.id || g(el, field ? 'name' : 'data-key')
      || (h ? (g(h, 'name') || g(h, 'data-setting-input') || g(h, 'data-part')
        || (mk ? `mk:${mk}` : mv ? `mv:${mv}` : g(h, 'aria-label'))) : part);
    return k ? `${p}:${k}` : `${p}#${i}`;
  };
  const okField = (el: Element): el is HTMLInputElement | HTMLTextAreaElement => {
    const tag = el.tagName.toLowerCase();
    if (tag !== 'textarea' && tag !== 'input') return false;
    const f = el as HTMLInputElement | HTMLTextAreaElement;
    if (f.disabled || f.readOnly || f.hasAttribute('data-secret') || f.hasAttribute('data-no-snapshot')) return false;
    if (f.closest?.('[data-secret],[data-no-snapshot]')) return false;
    if (SKIP_AC_RE.test((f.getAttribute('autocomplete') ?? '').trim().toLowerCase())) return false;
    return tag !== 'input' || !SKIP_IN_RE.test(((f as HTMLInputElement).type || f.getAttribute('type') || 'text').toLowerCase());
  };
  const readScroll = (h: HTMLElement | null): number | null => {
    const sc = findPaneScrollElement(h);
    return sc && sc.clientHeight > 0 ? sc.scrollTop : null;
  };
  const captureViewSnapshotInput = (pageId: string, viewport: WorkbenchViewportStamp, dirty = false): WorkbenchViewSnapshotInput => {
    const tg = viewTargets(pageId);
    const sp = lastActiveParamsByPage.get(pageId) ?? params.peek();
    let streamKey = '';
    let detailValue = '';
    let primaryScrollTop: number | null = null;
    let detailScrollTop: number | null = null;
    let feedState: JsonValue | null = null;
    const pp: Record<string, string> = {};
    if (pageId === SETTINGS_PAGE_ID) {
      primaryScrollTop = readScroll(settingsPane) ?? savedSettingsScrollTop;
      if (primaryScrollTop !== null) savedSettingsScrollTop = primaryScrollTop;
    } else {
      const en = pageDom.get(pageId);
      if (en) {
        const pg = en.page;
        streamKey = pageFeedStreamKey(pg, sp);
        for (const k of pg.params) if (sp[k]) pp[k] = sp[k]!;
        const fh = en.primarySlot.querySelector<FeedScrollHost>('imp-feed');
        if (fh?.saveScroll) try { feedState = (fh.saveScroll() as unknown as JsonValue) ?? null; } catch { /* ignore */ }
        primaryScrollTop = readScroll(en.primaryPane) ?? en.savedPrimaryScrollTop;
        if (primaryScrollTop !== null && !fh) en.savedPrimaryScrollTop = primaryScrollTop;
        if (en.detailPane) {
          const ds = readScroll(en.detailPane);
          detailScrollTop = ds ?? en.savedDetailScrollTop;
          if (ds !== null && !en.lastDetailHidden && !en.detailScrollCaptured) { en.savedDetailScrollTop = ds; en.detailScrollCaptured = true; }
          detailValue = (pg.detailParam ? (sp[pg.detailParam] ?? '') : '') || en.savedDetailValue;
        }
      }
    }
    const fields: WorkbenchFieldDraftSnapshot[] = [];
    const openDetails: string[] = [];
    const ae = doc.activeElement;
    let focusKey: string | null = null;
    for (const [r, sl] of tg?.s ?? []) {
      if (!sl.querySelectorAll) continue;
      const fs = sl.querySelectorAll('textarea, input');
      for (let i = 0; i < fs.length && fields.length < 64; i++) {
        const n = fs[i]!;
        if (!okField(n)) continue;
        const value = n.value ?? '';
        const foc = ae === n;
        if (!value && !foc) continue;
        const key = snapKey(r, n, i, true);
        if (foc) focusKey = key;
        let ss: number | undefined;
        let se: number | undefined;
        try { if (typeof n.selectionStart === 'number') ss = n.selectionStart; if (typeof n.selectionEnd === 'number') se = n.selectionEnd; } catch { /* ignore */ }
        fields.push({ key, value, ...(ss !== undefined ? { selectionStart: ss } : {}), ...(se !== undefined ? { selectionEnd: se } : {}) });
      }
      const ds = sl.querySelectorAll('details');
      for (let i = 0; i < ds.length && openDetails.length < 64; i++) {
        if ((ds[i] as HTMLDetailsElement).open) openDetails.push(snapKey(r, ds[i] as HTMLElement, i, false));
      }
    }
    let extra: JsonValue | null = lastExtra.get(pageId) ?? null;
    const cap = pageHooks.peek().get(pageId)?.captureSnapshot;
    if (cap) {
      const t0 = performance.now();
      try {
        const v = cap();
        if (performance.now() - t0 <= 16) { extra = v ?? null; if (extra !== null) lastExtra.set(pageId, extra); else lastExtra.delete(pageId); }
      } catch { /* keep last good snapshot */ }
    }
    return { pageId, streamKey, primaryScrollTop, detailScrollTop, detailValue, feedState, openDetails, fields, focusKey, extra, params: pp, dirty, viewport, capturedAtMs: Date.now() };
  };
  const restoreViewSnapshot = (id: string, snap: WorkbenchViewSnapshot): void => {
    const rest = pageHooks.peek().get(id)?.restoreSnapshot;
    let done = snap.extra === undefined || !rest;
    const apply = (n: number): void => {
      const tg = !ac.signal.aborted && params.peek().view === id ? viewTargets(id) : null;
      if (!tg) return;
      if (!tg.s[0]?.[1].childNodes.length && n < 2) {
        (win?.requestAnimationFrame ? (f: () => void) => win.requestAnimationFrame(f) : queueMicrotask)(() => apply(n + 1));
        return;
      }
      if (!done && rest && snap.extra !== undefined) {
        done = true;
        try { rest(snap.extra); } catch (e) { pushError(`restore ${id}: ${errStr(e)}`); }
      }
      const os = snap.openDetails?.length ? new Set(snap.openDetails) : null;
      const fm = snap.fields?.length ? new Map(snap.fields.map((f) => [f.key, f])) : null;
      if (os || fm) {
        for (const [r, sl] of tg.s) {
          if (!sl.querySelectorAll) continue;
          if (os) sl.querySelectorAll('details').forEach((d, i) => { if (os.has(snapKey(r, d, i, false))) d.open = true; });
          if (fm) {
            sl.querySelectorAll('textarea, input').forEach((el, i) => {
              if (!okField(el)) return;
              const sv = fm.get(snapKey(r, el, i, true));
              if (!sv) return;
              if (!el.value && sv.value) { el.value = sv.value; try { el.dispatchEvent(new Event('input', { bubbles: true })); } catch { /* ignore */ } }
              if (el.value === sv.value && sv.selectionStart !== undefined && sv.selectionEnd !== undefined) {
                try { el.setSelectionRange?.(sv.selectionStart, sv.selectionEnd); } catch { /* ignore */ }
              }
            });
          }
        }
      }
      const pt = snap.primaryScrollTop;
      const dt = snap.detailScrollTop;
      if (id === SETTINGS_PAGE_ID) {
        if (pt && pt > 0) { savedSettingsScrollTop = pt; restorePaneScrollTop(settingsPane, pt, () => params.peek().view === SETTINGS_PAGE_ID); }
        return;
      }
      const en = pageDom.get(id);
      if (!en) return;
      const pg = en.page;
      if (pageFeedStreamKey(pg, params.peek()) === snap.streamKey) {
        const fh = en.primarySlot.querySelector<FeedScrollHost>('imp-feed');
        if (fh?.restoreScroll && snap.feedState !== undefined) fh.restoreScroll(snap.feedState as unknown as FeedScrollState);
        else if (pt && pt > 0) {
          en.savedPrimaryScrollTop = pt;
          restorePaneScrollTop(en.primaryPane, pt, () => params.peek().view === pg.id && pageFeedStreamKey(pg, params.peek()) === snap.streamKey);
        }
      }
      if (en.detailPane && dt && dt > 0 && snap.detailValue && pg.detailParam && (params.peek()[pg.detailParam] ?? '') === snap.detailValue) {
        en.savedDetailScrollTop = dt; en.savedDetailValue = snap.detailValue;
        restorePaneScrollTop(en.detailPane, dt, () => params.peek().view === pg.id && (params.peek()[pg.detailParam!] ?? '') === snap.detailValue);
      }
    };
    apply(0);
  };
  const pauseViewAnimations = (id: string): void => {
    const c = viewTargets(id)?.c;
    if (!c?.getAnimations) return;
    const list: Animation[] = [];
    try { for (const a of c.getAnimations({ subtree: true })) if (a.playState === 'running') { a.pause(); list.push(a); } } catch { /* ignore */ }
    if (list.length) pausedAnims.set(id, list); else pausedAnims.delete(id);
  };
  const clearOwnedSlot = (sid: string, host: HTMLElement): void => {
    const ex = mountedSlots.get(sid);
    if (ex && (!ex.host || ex.host === host)) unmountSlot(sid);
    host.replaceChildren();
  };
  const dropStaleSlot = (wid: string | undefined, host: HTMLElement, reg: ReturnType<typeof widgetRegistry.peek>, reqCustom: boolean): void => {
    if (!wid) return;
    const m = mountedSlots.get(wid);
    if (m && (reqCustom ? (m.customFn === undefined || reg[wid] !== m.customFn) : (m.customFn !== undefined && reg[wid] !== m.customFn))) {
      clearOwnedSlot(wid, host);
    }
  };
  const dropViewRuntime = (id: string, cancelAnims: boolean): void => {
    pausedFx.delete(id); inflightFx.delete(id); pendingResume.delete(id);
    frameQueue.cancelPane(`wb-lifecycle:${id}`);
    const as = pausedAnims.get(id);
    pausedAnims.delete(id);
    if (cancelAnims && as) for (const a of as) try { a.cancel(); } catch { /* ignore */ }
    clearBufferedViewEvents(id);
  };
  const freezeViewRuntime = (id: string): void => {
    if (p0Depth) leavingPages.add(id);
    frameQueue.cancelPane(`wb-lifecycle:${id}`);
    if (pendingResume.delete(id)) viewLifecycle.markDirty(id);
    for (const pid of pageToPanes.get(id) ?? []) frameQueue.cancelPane(pid);
    const pend = inflightFx.get(id);
    if (pend) { inflightFx.delete(id); for (const e of pend) deferFx(id, e); }
    const tg = viewTargets(id);
    if (tg) setViewState(tg.c, 'warm-frozen');
  };
  const hibernateView = (id: string, dirty: boolean, vp: WorkbenchViewportStamp): void => {
    const raw = frozenSnapshots.get(id) ?? captureViewSnapshotInput(id, vp, dirty);
    frozenSnapshots.delete(id);
    viewLifecycle.storeSnapshot(id, dirty ? { ...raw, dirty: true } : raw);
    if (id === SETTINGS_PAGE_ID) {
      unmountSlot('workbench.settings'); settingsSlot.replaceChildren();
    } else {
      const en = pageDom.get(id);
      if (en) {
        const pg = en.page;
        const fr = pg.mode === 'frame';
        clearOwnedSlot(fr ? `frame:${pg.id}:primary` : (pg.widget ?? `page:${pg.id}`), en.primarySlot);
        if (en.detailSlot) clearOwnedSlot(fr ? `frame:${pg.id}:detail` : (pg.detailWidget ?? `page:${pg.id}:detail`), en.detailSlot);
        en.lastOpenSplitWidth = 0;
      }
    }
    for (const pid of pageToPanes.get(id) ?? []) { frameQueue.cancelPane(pid); dirtyParamPanes.delete(pid); paneToPage.delete(pid); }
    pageToPanes.delete(id);
    dropViewRuntime(id, true);
    const tg = viewTargets(id);
    if (tg) { tg.c.hidden = true; setPaneInactive(tg.c, true); setViewState(tg.c, 'hibernated'); }
    for (const [k, el] of detailOriginButtons) if (!el.isConnected) detailOriginButtons.delete(k);
    const st = navStack.peek();
    if (st.some((it) => it.focusEl && !it.focusEl.isConnected)) {
      navStack.value = st.map((it) => (it.focusEl && !it.focusEl.isConnected ? Object.freeze({ ...it, focusEl: null }) : it));
    }
    emitLc(id, 'hibernated', dirty);
  };
  const trimWarmViews = (force = false): void => {
    if (ac.signal.aborted) return;
    const mob = isMobileEnv || viewportWidth.peek() < MOBILE_BREAKPOINT_PX;
    const perf = win?.performance as { memory?: { usedJSHeapSize?: number } } | undefined;
    const heap = typeof perf?.memory?.usedJSHeapSize === 'number' ? perf.memory.usedJSHeapSize : null;
    const r = viewLifecycle.evictWarm(force ? { maxWarm: 0 } : {
      maxWarm: mob ? MAX_WARM_FROZEN_VIEWS_MOBILE : MAX_WARM_FROZEN_VIEWS,
      maxIdleMs: WARM_FROZEN_IDLE_TTL_MS,
      maxNodes: mob ? WARM_FROZEN_NODE_LIMIT_MOBILE : WARM_FROZEN_NODE_LIMIT,
      countNodes: (id) => viewTargets(id)?.c.getElementsByTagName('*').length ?? 0,
      heapBytes: heap,
      maxHeapBytes: mob ? WARM_FROZEN_HEAP_LIMIT_MOBILE_BYTES : WARM_FROZEN_HEAP_LIMIT_BYTES,
    });
    if (!r.evict.length) return;
    const vp = readViewportStamp(viewportWidth.peek());
    for (const id of r.evict) hibernateView(id, r.evictedDirty.has(id), vp);
  };
  trimWarmViewsRef = trimWarmViews;
  const resumeWarmView = (id: string, tr: WorkbenchViewTransition): void => {
    frozenSnapshots.delete(id);
    const as = pausedAnims.get(id);
    if (as) { pausedAnims.delete(id); for (const a of as) try { if (a.playState === 'paused') a.play(); } catch { /* ignore */ } }
    const panes = pageToPanes.get(id);
    if (panes && dirtyParamPanes.size) {
      const cp = params.peek();
      const vw = viewerUserName.peek();
      for (const pid of panes) {
        if (!dirtyParamPanes.delete(pid)) continue;
        const mw = activeWidgetHandles.get(pid);
        if (mw) try { mw.setParams(viewFilters.projectWidgetParams(cp, mw.kind, vw)); } catch { /* ignore */ }
      }
    }
    const hasBuf = tr.wasDirty || Boolean(pausedFx.get(id)?.size) || pendingResume.has(id);
    if (hasBuf || tr.needsLayoutSync) {
      if (hasBuf) pendingResume.add(id);
      frameQueue.schedule('P1', () => {
        if (ac.signal.aborted || viewLifecycle.getState(id) !== 'active') return;
        pendingResume.delete(id);
        if (hasBuf) {
          batch(() => { for (const [fl, m] of [...bufferedDeltaFlushers]) if (m.pageOf() === id) fl(); });
          const b = pausedFx.get(id);
          if (b) { pausedFx.delete(id); for (const e of b.values()) if (!e.disposed) e.run(); }
        }
        if (tr.needsLayoutSync) {
          if (tr.viewportChanged && win?.dispatchEvent && !inResizeSync) {
            inResizeSync = true;
            try { win.dispatchEvent(new Event('resize')); } finally { inResizeSync = false; }
          }
          pageDom.get(id)?.primarySlot.querySelector<FeedScrollHost>('imp-feed')?.restoreScroll?.();
        }
      }, { paneId: `wb-lifecycle:${id}`, key: 'resume', signal: ac.signal });
    }
    emitLc(id, 'active', tr.wasDirty, tr);
  };
  function cleanupRemovedView(id: string): void {
    viewLifecycle.remove(id);
    if (curLifecycleActive === id) curLifecycleActive = null;
    frozenSnapshots.delete(id); lastExtra.delete(id); lastActiveParamsByPage.delete(id);
    dropViewRuntime(id, false);
  }

  resetKeepAliveDetailsRef = (remountActive = false): void => {
    clearViewSnaps();
    const cur = params.peek();
    const hooks = pageHooks.peek();
    const reg = widgetRegistry.peek();
    for (const entry of pageDom.values()) {
      entry.savedDetailScrollTop = null;
      entry.savedDetailValue = '';
      entry.detailScrollCaptured = false;
      const pg = entry.page;
      if (pg.mode === 'frame') {
        if (remountActive && pg.plugin === CU_ID && pg.frameUrl && cuEnabled() && !ac.signal.aborted && !signedOut && !state.sync.peek().authRequired && cur.view === pg.id) {
          mountFramePageSlot(`frame:${pg.id}:primary`, pg, pg.frameUrl, pg.title, entry.primarySlot, isClientOffline());
        }
        continue;
      }
      if (pg.layout !== 'split' || !pg.detailWidget || !entry.detailSlot) continue;
      const detWid = pg.detailWidget;
      if (!mountedSlots.has(detWid)) continue;
      unmountSlot(detWid);
      entry.detailSlot.replaceChildren();
      if (remountActive && !ac.signal.aborted && !signedOut && cur.view === pg.id && isSplitDetailOpen(pg, cur, hooks) && reg[detWid]) {
        const detTitle = pg.detailTitle || pg.title;
        ensureSlotMounted(detWid, entry.detailSlot, (h) => {
          mountPageStateCard(h, 'empty', detTitle, `No ${detTitle} widget registered yet.`);
        });
      }
    }
  };

  let lastSettingsHidden = true;
  let savedSettingsScrollTop: number | null = null;
  let lastLayoutView = '';
  let lastHsActive = false;
  let lastHsDetail = false;
  let lastHsTier: 'stack' | 'drawer' | 'split' | '' = '';
  const stopLayoutEffect = effect(() => {
    const p = params.value;
    const prevLayoutView = lastLayoutView;
    lastLayoutView = p.view;
    const w = viewportWidth.value;
    const mode = viewportMode.value;
    const pageReg = pageRegistry.value;
    const hooks = pageHooks.value;
    const layouts = splitLayouts.value;
    const reg = widgetRegistry.value;
    const pluginsDone = pluginsSettled.value;
    const activeBootDone = activePluginsSettled.value;
    const settledPlugins = settledPluginNames.value;
    const failedPlugins = failedPluginNames.value;
    const offline = settingsOffline.value;
    const hs = headlessStage.value;
    const hsBootDone = headlessBootSettled.value;
    const mfHydrated = manifestHydrated.value;
    void disabledPlugins.value;

    untrack(() => {
      syncPageDomContainers(pageReg);
      const hsStageOk = headlessStageEligible();
      const hsEligible = hs !== null && hsStageOk;
      const hsActive = hsEligible && (
        (hs.adoptedView !== undefined && p.view === hs.adoptedView)
        || (hs.adoptedView === undefined && !hadExplicitView && p.view === SETTINGS_PAGE_ID)
      );
      const awaitingAsyncRoute = !mfHydrated && appliedInitialSearch !== null && !explicitSettingsBoot;
      const showSettings = !hsActive && !awaitingAsyncRoute && p.view === SETTINGS_PAGE_ID && (hsBootDone || !hsStageOk);
      const activeLifecycleId = hsActive || awaitingAsyncRoute
        ? null
        : showSettings
          ? SETTINGS_PAGE_ID
          : pageDom.has(p.view)
            ? p.view
            : null;
      const curVp = readViewportStamp(w);
      // Read outgoing scroll/drafts/animations before mutating shell attributes to avoid forced sync layout.
      let justCapturedId: string | null = null;
      if (activeLifecycleId !== null && curLifecycleActive && curLifecycleActive !== activeLifecycleId) {
        frozenSnapshots.set(curLifecycleActive, captureViewSnapshotInput(curLifecycleActive, curVp));
        pauseViewAnimations(curLifecycleActive);
        justCapturedId = curLifecycleActive;
      }

      setDataFlag(shell, 'view', p.view);
      setDataFlag(shell, 'viewportMode', mode);
      if ((activeBootDone || pluginsDone) && shell.dataset['activePluginReady'] !== 'true') {
        shell.dataset['activePluginReady'] = 'true';
      }
      if (pluginsDone && shell.dataset['pluginsPending']) {
        if (pluginsPendingTimer !== null) { clearTimeout(pluginsPendingTimer); pluginsPendingTimer = null; }
        delete shell.dataset['pluginsPending'];
      }

      // Reconcile headless ad-hoc stage when active.
      if (hsEligible && hs) {
        const hdom = ensureHeadlessDom(hs);
        hdom.split.hidden = !hsActive;
        setPaneInactive(hdom.split, !hsActive);
        const hasDetail = Boolean(hs.detailWidget && (p['thread'] ?? '').length > 0);
        const hsTier: 'stack' | 'drawer' | 'split' = w < MOBILE_BREAKPOINT_PX ? 'stack' : w < DRAWER_BREAKPOINT_PX ? 'drawer' : 'split';
        const mobileDetail = hasDetail && hsTier === 'stack';
        const drawerDetail = hasDetail && hsTier === 'drawer';
        const hsCanSlide = hsActive && lastHsActive && lastHsTier === hsTier && !hdom.split.dragging && !isHydrating();
        const hsClosing = lastHsDetail && !hasDetail;
        const hsOpening = !lastHsDetail && hasDetail;
        const hsPrevW = hsCanSlide && hsClosing ? hdom.detailPane.offsetWidth : 0;
        const hsHide = (): void => {
          hdom.detailPane.dataset['detailHidden'] = 'true';
          hdom.detailPane.hidden = true;
          setPaneInactive(hdom.detailPane, true);
          syncInlineDrawer();
        };
        setPaneInactive(hdom.primaryPane, !hsActive || mobileDetail);
        hdom.split.dataset['detailHidden'] = hasDetail ? 'false' : 'true';
        hdom.split.dataset['mobileDetail'] = mobileDetail ? 'true' : 'false';
        hdom.split.dataset['drawerDetail'] = drawerDetail ? 'true' : 'false';
        hdom.detailPane.dataset['wbPeeking'] = drawerDetail ? 'true' : 'false';
        if (hasDetail) {
          hdom.detailPane.dataset['detailHidden'] = 'false';
          hdom.detailPane.hidden = false;
          setPaneInactive(hdom.detailPane, !hsActive);
          if (hsOpening || hdom.detailPane.dataset['slideState'] === 'exiting') {
            slidePane(hdom.detailPane, true, { side: 'end', instant: !hsCanSlide, signal: ac.signal });
          } else if (!hsCanSlide && hdom.detailPane.dataset['slideState']) {
            slidePane(hdom.detailPane, true, { side: 'end', instant: true });
          }
          const applyCol = (): void => hdom.split.setAttribute('collapsed', '');
          if (hsCanSlide) applyCol(); else withHydrating(applyCol);
        } else {
          if (hsClosing) {
            slidePane(hdom.detailPane, false, { side: 'end', sizePx: hsPrevW, instant: !hsCanSlide, signal: ac.signal, onSettled: hsHide });
          } else if (hdom.detailPane.dataset['slideState'] === 'exiting') {
            if (!hsCanSlide) slidePane(hdom.detailPane, false, { side: 'end', instant: true, onSettled: hsHide });
          } else {
            hsHide();
          }
          const applyCol = (): void => hdom.split.setAttribute('collapsed', '1');
          if (hsCanSlide) applyCol(); else withHydrating(applyCol);
        }
        lastHsActive = hsActive;
        lastHsDetail = hsActive && hasDetail;
        lastHsTier = hsTier;
        if (hsActive) {
          if (reg[hs.primaryWidget]) {
            ensureSlotMounted(hs.primaryWidget, hdom.primarySlot, () => {});
          }
          if (hs.detailWidget) {
            if (hasDetail && reg[hs.detailWidget]) {
              ensureSlotMounted(hs.detailWidget, hdom.detailSlot, () => {});
            } else if (!hasDetail && mountedSlots.has(hs.detailWidget)) {
              unmountSlot(hs.detailWidget);
              hdom.detailSlot.replaceChildren();
            }
          }
        }
      } else if (headlessDom) {
        for (const wid of [headlessDom.primarySlot.dataset['widgetSlot'], headlessDom.detailSlot.dataset['widgetSlot']]) {
          if (wid && mountedSlots.has(wid)) unmountSlot(wid);
        }
        headlessDom.split.remove();
        headlessDom = null;
        lastHsActive = false;
        lastHsDetail = false;
        lastHsTier = '';
      }

      let lcTransition: WorkbenchViewTransition | null = null;
      if (activeLifecycleId !== null) {
        const prevPg = curLifecycleActive ? pageDom.get(curLifecycleActive)?.page : undefined;
        const prevCanWarm = !prevPg || prevPg.mode !== 'frame';
        lcTransition = viewLifecycle.activate(activeLifecycleId, curVp, { prevCanWarm });
        curLifecycleActive = activeLifecycleId;
        if (lcTransition.freeze) freezeViewRuntime(lcTransition.freeze);
      }

      let showPeek = false;
      let peekSide: 'start' | 'end' = 'end';

      for (const entry of pageDom.values()) {
        const pg = entry.page;
        const isActive = !hsActive && p.view === pg.id;
        const pluginFailed = pg.plugin !== 'workbench' && failedPlugins.includes(pg.plugin);
        const pluginDone =
          (options.loadPlugins === false && pluginsDone)
          || pg.plugin === 'workbench'
          || settledPlugins.has(pg.plugin);
        const slotFallbackKey = pluginFailed ? (offline ? 'plugin-offline' : 'plugin-error') : 'default';
        if (isActive && pg.mode === 'module' && pg.plugin !== 'workbench' && !pluginDone) {
          promotePluginForView?.(pg.id);
        }

        if (pg.layout === 'split' && entry.detailPane && entry.detailSlot) {
          const split = entry.container as ImpSplit;
          const detailPane = entry.detailPane;
          const detailSlot = entry.detailSlot;
          if (!isActive && !entry.lastActive && entry.lastTier !== '' && entry.container.hidden) {
            const streamKey = pageFeedStreamKey(pg, p);
            if (entry.lastFeedHidden && entry.lastHiddenFeedKey !== null && entry.lastHiddenFeedKey !== streamKey) {
              entry.lastHiddenFeedKey = '';
              entry.savedPrimaryScrollTop = null;
            }
            if (pg.mode !== 'frame') {
              dropStaleSlot(pg.widget, entry.primarySlot, reg, false);
              dropStaleSlot(pg.detailWidget, detailSlot, reg, true);
            }
            continue;
          }
          const needsResumeLayoutSync = Boolean(isActive && lcTransition?.active === pg.id && lcTransition.needsLayoutSync);
          if (needsResumeLayoutSync) entry.lastOpenSplitWidth = 0;
          const sp = pageSplitCfg(pg);
          const layout = layouts[pg.id] ?? getSplitLayout(pg, false);
          const detailVal = pg.detailParam ? (p[pg.detailParam] ?? '') : '';
          const hasDetail = isSplitDetailOpen(pg, p, hooks);
          if (bootDetailValue && isActive && hasDetail && detailVal === bootDetailValue) {
            detailPane.dataset['bootDetail'] = 'true';
          } else if (detailPane.dataset['bootDetail']) {
            if (isActive) bootDetailValue = '';
            delete detailPane.dataset['bootDetail'];
          }

          const splitMode = resolvePageSplitMode(hasDetail, w, sp.stackBelowPx, sp.drawerBelowPx);
          const mobileDetail = splitMode === 'stack';
          const drawerDetail = splitMode === 'drawer';
          const desktopSplit = splitMode === 'split';
          const primaryHidden = !isActive || mobileDetail;
          const streamKey = pageFeedStreamKey(pg, p);
          const feedHost = entry.primarySlot.querySelector<FeedScrollHost>('imp-feed');
          if (!entry.lastFeedHidden && (primaryHidden || desktopSplit !== entry.lastDesktopSplit)) {
            if (justCapturedId !== pg.id) feedHost?.saveScroll?.();
            if (primaryHidden) {
              if (!feedHost && justCapturedId !== pg.id) {
                const sc = findPaneScrollElement(entry.primaryPane);
                if (sc && sc.clientHeight > 0) entry.savedPrimaryScrollTop = sc.scrollTop;
              }
              entry.lastHiddenFeedKey = entry.lastVisibleFeedKey === streamKey ? entry.lastVisibleFeedKey : '';
            }
          } else if (entry.lastFeedHidden && primaryHidden && entry.lastHiddenFeedKey !== null && entry.lastHiddenFeedKey !== streamKey) {
            entry.lastHiddenFeedKey = '';
            entry.savedPrimaryScrollTop = null;
          }

          const swapped = sp.allowSwapFloat && desktopSplit && !layout.floating && layout.swapped;
          const floating = sp.allowSwapFloat && desktopSplit && layout.floating;
          const collapsedByUser = desktopSplit && !floating && layout.detailCollapsed;
          const hideDetail = !hasDetail || collapsedByUser;
          const detailInactive = !isActive || hideDetail;
          const tier: 'stack' | 'drawer' | 'split' = w < sp.stackBelowPx ? 'stack' : w < sp.drawerBelowPx ? 'drawer' : 'split';
          const canSlide = isActive && entry.lastActive && prevLayoutView === pg.id && entry.lastTier === tier
            && detailPane.dataset['bootDetail'] !== 'true' && !split.dragging && !isHydrating();
          const wasExiting = detailPane.dataset['slideState'] === 'exiting';
          const openingDetail = !detailInactive && (entry.lastDetailHidden || wasExiting);
          const closingDetail = hideDetail && !entry.lastDetailHidden;
          const slideSide: 'start' | 'end' = (closingDetail ? entry.lastSwapped : swapped) ? 'start' : 'end';
          const prevDetailW = canSlide && closingDetail && !wasExiting ? detailPane.offsetWidth : 0;
          const finalizeHideDetail = (): void => {
            setDataFlag(detailPane, 'detailHidden', 'true');
            if (!detailPane.hidden) detailPane.hidden = true;
            setPaneInactive(detailPane, true);
            syncInlineDrawer();
          };

          if (!entry.lastDetailHidden && detailInactive && !entry.detailScrollCaptured && justCapturedId !== pg.id) {
            const dsc = findPaneScrollElement(detailPane);
            if (dsc && dsc.clientHeight > 0) {
              entry.savedDetailScrollTop = dsc.scrollTop;
              entry.detailScrollCaptured = true;
            }
          }

          if (entry.container.hidden !== !isActive) entry.container.hidden = !isActive;
          if (isActive) setViewState(entry.container, 'active');
          setPaneInactive(entry.container, !isActive);
          setPaneInactive(entry.primaryPane, primaryHidden);

          if (swapped) {
            if (split.firstElementChild !== detailPane) split.insertBefore(detailPane, entry.primaryPane);
          } else if (split.firstElementChild !== entry.primaryPane) {
            const swapSnap = feedHost?.saveScroll?.() ?? null;
            split.insertBefore(entry.primaryPane, detailPane);
            if (swapSnap) feedHost?.restoreScroll?.(swapSnap);
          }

          const detIdx = swapped ? 0 : 1;
          const a = swapped ? Math.round((1 - layout.primaryRatio) * 1000) / 1000 : layout.primaryRatio;
          const b = Math.round((1 - a) * 1000) / 1000;
          applyingLayoutAttr = true;
          let detailExiting = false;
          try {
            setDataFlag(split, 'swapped', swapped ? 'true' : 'false');
            setDataFlag(split, 'floating', floating ? 'true' : 'false');
            setDataFlag(split, 'detailHidden', hasDetail ? 'false' : 'true');
            setDataFlag(split, 'mobileDetail', mobileDetail ? 'true' : 'false');
            setDataFlag(split, 'drawerDetail', drawerDetail ? 'true' : 'false');
            setDataFlag(detailPane, 'wbFloating', floating ? 'true' : 'false');
            setDataFlag(detailPane, 'wbPeeking', drawerDetail ? 'true' : 'false');
            if (!detailPane.dataset['slideState']) setDataFlag(detailPane, 'slideSide', slideSide);
            const wasDetailDomHidden = detailPane.hidden;
            const nextCollapsed = hasDetail && !collapsedByUser ? '' : String(detIdx);
            const runSplit = (fn: () => void): void => { if (canSlide) fn(); else withHydrating(fn); };
            if (hideDetail) {
              if (closingDetail) {
                detailExiting = slidePane(detailPane, false, {
                  side: slideSide, sizePx: prevDetailW, instant: !canSlide, signal: entry.abort.signal, onSettled: finalizeHideDetail,
                });
              } else if (wasExiting) {
                detailExiting = canSlide
                  ? true
                  : slidePane(detailPane, false, { side: slideSide, instant: true, onSettled: finalizeHideDetail });
              } else {
                finalizeHideDetail();
              }
            } else {
              setDataFlag(detailPane, 'detailHidden', 'false');
              if (detailInactive) {
                if (detailPane.dataset['slideState']) slidePane(detailPane, true, { side: slideSide, instant: true });
                setPaneInactive(detailPane, true);
              }
              if (isActive && wasDetailDomHidden && split.getAttribute('collapsed') !== nextCollapsed) {
                runSplit(() => split.setAttribute('collapsed', nextCollapsed));
              }
              if (detailPane.hidden) detailPane.hidden = hideDetail;
              if (isActive && wasExiting) {
                slidePane(detailPane, true, { side: slideSide, instant: !canSlide, signal: entry.abort.signal });
              }
            }
            if (isActive) {
              runSplit(() => {
                let splitMutated = false;
                if (entry.lastSwapped !== swapped) {
                  entry.lastSwapped = swapped;
                  split.collapsible = swapped ? [true, false] : [false, true];
                  splitMutated = true;
                }
                const nextMinPx = swapped ? `${sp.minSizesPx[1]} ${sp.minSizesPx[0]}` : `${sp.minSizesPx[0]} ${sp.minSizesPx[1]}`;
                if (split.getAttribute('min-px') !== nextMinPx) {
                  split.setAttribute('min-px', nextMinPx);
                  splitMutated = true;
                }
                if (!hideDetail) {
                  const curSizes = split.sizes;
                  const hasWarmSep = split.querySelector(':scope > [data-part="separator"]:not([hidden])') !== null;
                  const anyCollapsed = split.collapsed.some(Boolean);
                  const splitWidthKey = railPrefs.desktopCollapsed.peek() ? -w : w;
                  const reuseWarmTracks = (wasDetailDomHidden || wasExiting)
                    && !splitMutated
                    && hasWarmSep
                    && !anyCollapsed
                    && split.getAttribute('collapsed') === ''
                    && split.style.gridTemplateColumns !== 'minmax(0, 1fr)'
                    && split.style.gridTemplateColumns !== 'minmax(0px, 1fr)'
                    && entry.lastOpenSplitWidth === splitWidthKey
                    && curSizes.length === 2
                    && curSizes[0] === a
                    && curSizes[1] === b;
                  if (!reuseWarmTracks && (needsResumeLayoutSync || wasDetailDomHidden || wasExiting || curSizes.length !== 2 || curSizes[0] !== a || curSizes[1] !== b)) {
                    split.sizes = [a, b];
                  }
                  if (anyCollapsed) {
                    split.collapsed = [];
                  }
                  if (split.getAttribute('collapsed') !== nextCollapsed) {
                    split.setAttribute('collapsed', nextCollapsed);
                  }
                  entry.lastOpenSplitWidth = splitWidthKey;
                } else if (collapsedByUser || entry.lastOpenSplitWidth === 0) {
                  const nextSizes = `${a} ${b}`;
                  if (split.getAttribute('sizes') !== nextSizes) split.setAttribute('sizes', nextSizes);
                  if (split.getAttribute('collapsed') !== nextCollapsed) {
                    split.setAttribute('collapsed', nextCollapsed);
                  }
                  entry.lastOpenSplitWidth = 0;
                }
              });
            }
            // Re-apply after ImpSplit layout (and drop detail containment only after split sizing)
            // so reopening does not force a synchronous layout of the warm detail subtree.
            setPaneInactive(entry.primaryPane, primaryHidden);
            if (!detailExiting) setPaneInactive(detailPane, detailInactive);
            if (openingDetail && !wasExiting) {
              slidePane(detailPane, true, { side: slideSide, instant: !canSlide, signal: entry.abort.signal });
            } else if (!hideDetail && !canSlide && detailPane.dataset['slideState']) {
              slidePane(detailPane, true, { side: slideSide, instant: true });
            }
          } finally {
            applyingLayoutAttr = false;
          }
          if (isActive && collapsedByUser) {
            showPeek = true;
            peekSide = swapped ? 'start' : 'end';
          }
          if (
            (entry.lastFeedHidden && !primaryHidden && (entry.lastHiddenFeedKey === null || entry.lastHiddenFeedKey === streamKey)) ||
            (!entry.lastFeedHidden && !primaryHidden && desktopSplit !== entry.lastDesktopSplit && entry.lastVisibleFeedKey === streamKey)
          ) {
            if (feedHost) {
              feedHost.restoreScroll?.();
            } else if (entry.lastFeedHidden && entry.savedPrimaryScrollTop !== null && entry.savedPrimaryScrollTop > 0) {
              restorePaneScrollTop(
                entry.primaryPane,
                entry.savedPrimaryScrollTop,
                () => params.peek().view === pg.id && pageFeedStreamKey(pg, params.peek()) === streamKey,
              );
            }
          }
          const reopenSameDetail = entry.lastDetailHidden && !detailInactive && detailVal !== '' && detailVal === entry.savedDetailValue;
          entry.lastActive = isActive;
          entry.lastTier = tier;
          entry.lastFeedHidden = primaryHidden;
          entry.lastDetailHidden = detailInactive;
          entry.lastDesktopSplit = !primaryHidden && desktopSplit;
          if (!primaryHidden) entry.lastVisibleFeedKey = streamKey;
          if (!detailInactive) {
            entry.detailScrollCaptured = false;
            if (detailVal !== '') {
              if (detailVal !== entry.savedDetailValue) entry.savedDetailScrollTop = null;
              entry.savedDetailValue = detailVal;
            }
          }

          if (isActive) {
            if (pg.mode === 'frame' && pg.frameUrl) {
              mountFramePageSlot(`frame:${pg.id}:primary`, pg, pg.frameUrl, pg.title, entry.primarySlot, offline);
              const detSlotId = `frame:${pg.id}:detail`;
              if (hasDetail && pg.detailFrameUrl) {
                mountFramePageSlot(detSlotId, pg, pg.detailFrameUrl, pg.detailTitle || pg.title, detailSlot, offline);
              } else if (mountedSlots.has(detSlotId)) {
                unmountSlot(detSlotId);
                detailSlot.replaceChildren();
              }
            } else {
              const primWid = pg.widget;
              if (primWid) {
                if (reg[primWid] !== undefined || pluginDone) {
                  ensureSlotMounted(primWid, entry.primarySlot, (h) => {
                    mountPageSlotFallback(pg, pg.title, h, pluginFailed, offline);
                  }, slotFallbackKey, pg.id);
                } else if (mountedSlots.has(primWid)) {
                  unmountSlot(primWid);
                  entry.primarySlot.replaceChildren();
                }
              }
              const detWid = pg.detailWidget;
              if (detWid) {
                const mountedDet = mountedSlots.get(detWid);
                if (hasDetail) {
                  if (reg[detWid] !== undefined || pluginDone) {
                    const detTitle = pg.detailTitle || pg.title;
                    ensureSlotMounted(detWid, detailSlot, (h) => {
                      mountPageSlotFallback(pg, detTitle, h, pluginFailed, offline);
                    }, slotFallbackKey, pg.id);
                  } else if (mountedDet) {
                    unmountSlot(detWid);
                    detailSlot.replaceChildren();
                  }
                } else if (mountedDet) {
                  // Keep live `mode === 'module'` detailWidget instances warm while closed (`hidden` + `inert`
                  // + `data-detail-hidden="true"` + `data-pane-inactive="true"`); tear down placeholders and
                  // unregistered/reloaded widgets immediately.
                  const keepWarm = mountedDet.customFn !== undefined && reg[detWid] === mountedDet.customFn;
                  if (!keepWarm) {
                    unmountSlot(detWid);
                    detailSlot.replaceChildren();
                  }
                }
              }
            }
          } else if (pg.mode !== 'frame') {
            dropStaleSlot(pg.widget, entry.primarySlot, reg, false);
            dropStaleSlot(pg.detailWidget, detailSlot, reg, true);
          }

          if (reopenSameDetail && entry.savedDetailScrollTop !== null && entry.savedDetailScrollTop > 0) {
            const targetDetailVal = detailVal;
            restorePaneScrollTop(
              detailPane,
              entry.savedDetailScrollTop,
              () => params.peek().view === pg.id && Boolean(pg.detailParam && (params.peek()[pg.detailParam] ?? '') === targetDetailVal),
            );
          }
        } else {
          if (!entry.lastFeedHidden && !isActive && justCapturedId !== pg.id) {
            const sc = findPaneScrollElement(entry.primaryPane);
            if (sc && sc.clientHeight > 0) entry.savedPrimaryScrollTop = sc.scrollTop;
          }
          const wasHidden = entry.lastFeedHidden;
          entry.lastFeedHidden = !isActive;
          if (entry.container.hidden !== !isActive) entry.container.hidden = !isActive;
          if (isActive) setViewState(entry.container, 'active');
          setPaneInactive(entry.container, !isActive);
          if (isActive) {
            if (pg.mode === 'frame' && pg.frameUrl) {
              const sid = `frame:${pg.id}:primary`;
              mountFramePageSlot(sid, pg, pg.frameUrl, pg.title, entry.primarySlot, offline);
              if (wasHidden && pg.plugin === CU_ID) {
                try { activeFrameHandles.get(sid)?.frame.sendParams({ _active: true }); } catch { /* ignore */ }
              }
            } else if (pg.widget) {
              if (reg[pg.widget] !== undefined || pluginDone) {
                ensureSlotMounted(pg.widget, entry.primarySlot, (h) => {
                  mountPageSlotFallback(pg, pg.title, h, pluginFailed, offline);
                }, slotFallbackKey, pg.id);
              } else if (mountedSlots.has(pg.widget)) {
                unmountSlot(pg.widget);
                entry.primarySlot.replaceChildren();
              }
            }
            if (wasHidden && entry.savedPrimaryScrollTop !== null && entry.savedPrimaryScrollTop > 0) {
              restorePaneScrollTop(entry.primaryPane, entry.savedPrimaryScrollTop, () => params.peek().view === pg.id);
            }
          } else if (pg.mode !== 'frame') {
            dropStaleSlot(pg.widget, entry.primarySlot, reg, false);
          } else if (!wasHidden && pg.plugin === CU_ID) {
            try { activeFrameHandles.get(`frame:${pg.id}:primary`)?.frame.sendParams({ _active: false }); } catch { /* ignore */ }
          }
        }
      }

      peekEdgeBtn.hidden = !showPeek;
      peekEdgeBtn.dataset['side'] = peekSide;

      if (!lastSettingsHidden && !showSettings && justCapturedId !== SETTINGS_PAGE_ID) {
        const ssc = findPaneScrollElement(settingsPane);
        if (ssc && ssc.clientHeight > 0) savedSettingsScrollTop = ssc.scrollTop;
      }
      const settingsWasHidden = lastSettingsHidden;
      lastSettingsHidden = !showSettings;
      if (settingsPane.hidden !== !showSettings) settingsPane.hidden = !showSettings;
      if (showSettings) setViewState(settingsPane, 'active');
      setPaneInactive(settingsPane, !showSettings);
      if (showSettings) {
        cancelSettingsIdleWarm?.();
        cancelSettingsIdleWarm = null;
        seedSettingsFromL1();
        if (!settingsHydrateRequested) {
          initialSettingsPromise = ensureSettingsHydrated();
        }
        if (!mountedSlots.has('workbench.settings')) {
        const sac = new AbortController();
        const initialLoad = initialSettingsPromise ?? ensureSettingsHydrated();
        initialSettingsPromise = initialLoad;
        let settingsDisposed = false;
        registerSlotPanes(SETTINGS_PAGE_ID, 'workbench.settings');
        mountedSlots.set('workbench.settings', {
          abort: sac,
          cleanup: () => {
            settingsDisposed = true;
            mountedSettings = null;
          },
          customFn: undefined,
          fallbackKey: 'settings',
          pageId: SETTINGS_PAGE_ID,
          host: settingsSlot,
        });
        const mountSettingsNow = (
          mod: LazySettingsModule,
          provMod: LazyProviderOnboardingModule | null,
        ): void => {
            if (settingsDisposed || sac.signal.aborted || ac.signal.aborted) return;
            seedSettingsFromL1();
            if (backend.settings.getHello) {
              const boundClient = httpBackendClients.get(backend.settings.getHello);
              if (boundClient) mod.bindDeviceAuthClient(backend.settings.getHello, boundClient);
            }
            settingsSlot.replaceChildren();
            providersStaleWhileHidden = false;
            mountedSettings = runInViewSlotScope(SETTINGS_PAGE_ID, 'slot:workbench.settings', sac.signal, () => mod.mountWorkbenchSettings(settingsSlot, {
            api: settingsApi,
            snapshot: settingsFullSnapshot,
            query: settingsQuery,
            modifiedOnly: settingsModified,
            section: settingsSection,
            syncPhase,
            drivables,
            defaultViewOptions,
            navigation: { pages: navPages, nav: navController },
            emptyWorkbench,
            pluginShortcuts,
            platform,
          initialLoad,
          offline: settingsOffline,
          versions: {
            ...(hasExplicitLoadedBuildId ? { getLoadedUiVersion: () => hotReload.loadedBuildId() } : {}),
            getStagedUiVersion: () => stagedSwVersion,
            loadedManifestHash: initialManifestHash || null,
            updateAvailable: updateAvailableBuildId,
            reloadUi: async () => { await hotReload.manualReload(); return lastReloadTriggered; },
            peekCached: () => (
              !signedOut && !ac.signal.aborted && isAttachmentCacheStoreMatched()
                ? activeOfflineCache.peekPage<unknown>(snapPageKey('version'), recentPeekScope())?.payload ?? null
                : null
            ),
            readCached: async () => {
              if (!offlineCache || signedOut || ac.signal.aborted || !isAttachmentCacheStoreMatched()) return null;
              return (await offlineCache.getPage<unknown>(snapPageKey('version')).catch(() => null))?.payload ?? null;
            },
            writeCached: (raw) => {
              if (!offlineCache || signedOut || ac.signal.aborted || !isAttachmentCacheStoreMatched() || !isRecord(raw)) return;
              void offlineCache.putPage({
                key: snapPageKey('version'),
                scopeKey: 'snap',
                kind: 'snap',
                schemaVersion: knownSchemaVersion,
                payload: raw as JsonValue,
              }).catch(() => false);
            },
            onAuthRequired: () => {
              if (!ac.signal.aborted) void activeOfflineCache.handleAuthRequired().catch(() => undefined);
            },
            getUpdates: () => unifiedUpdates ?? (loadedVersionsModule ? initUnifiedUpdates(loadedVersionsModule) : null),
            getApprovedBy: getUpdateApprover,
          },
          providerModule: provMod,
          providerCache: providerAuxCache,
          onboarding: {
            storage: safeLocalStorage,
            storageKey: wbStorageKey(instanceId, 'firstRunOnboardingDone'),
            policyStorageKey: wbStorageKey(instanceId, 'updatePolicy'),
            onOpenCloudLauncher: () => { void openCloudLauncher(1); },
            ...(options.onTryDemo ? { onTryDemo: () => { void options.onTryDemo?.(); } } : {}),
          },
          devicesCache: devicesAuxCache,
          ...(hasShellWarm && iosWarmer ? {
            offlineShell: {
              state: iosWarmer.state,
              clearShellCache: async () => {
                if (isClientOffline()) {
                  throw Object.assign(new Error('Online connection required to clear the app shell cache.'), { code: 'online_required' });
                }
                iosWarmer?.cancel();
                await platformAdapter.offline.clearShellCache();
                iosWarmer?.resetAfterClear();
                if (win && !options.url && !ac.signal.aborted) {
                  try { win.location.replace(`${basePath}/`); } catch { /* ignore */ }
                }
              },
            },
          } : {}),
          offlineStorage: {
            swState: swShellState,
            authRequired: authRequiredSig,
            outboxVersion: outboxCountSig,
            loadSnapshot: async () => {
              const stats = await activeOfflineCache.stats();
              let usageBytes: number | null = null;
              let quotaBytes: number | null = null;
              let persisted: boolean | null = null;
              const sm = win?.navigator?.storage;
              if (sm && typeof sm.estimate === 'function') {
                try {
                  const est = await sm.estimate();
                  if (typeof est?.usage === 'number' && Number.isFinite(est.usage)) usageBytes = est.usage;
                  if (typeof est?.quota === 'number' && Number.isFinite(est.quota)) quotaBytes = est.quota;
                } catch { /* graceful Unavailable fallback */ }
              }
              if (sm && typeof sm.persisted === 'function') {
                try {
                  persisted = Boolean(await sm.persisted());
                } catch { /* graceful Unavailable fallback */ }
              }
              const s = state.sync.peek();
              const visibleOutboxCount = state.outbox.peek().filter((e) => e.status !== 'acked' && !e.quiet).length;
              return {
                stats,
                usageBytes,
                quotaBytes,
                persisted,
                visibleOutboxCount,
                lastSyncedAt: s.lastSyncedAt ?? null,
                storageDegraded: Boolean(s.storageDegraded || idbStorage?.degraded),
              };
            },
            ...(win?.navigator?.storage && typeof win.navigator.storage.persist === 'function'
              ? { requestPersist: requestStoragePersist }
              : {}),
            clearOfflineCache: async () => {
              const off = isActionOffline();
              await activeOfflineCache.clearRemoteCache({ includePinnedPages: !off });
              clearBadgeCache();
              latestSettingsValues = null;
              settingsSchemaCache = null;
              if (!off && !ac.signal.aborted) {
                emitTransportResync?.();
                if (liveSync) void refreshActiveEdgeScopes(lastSeq.peek(), true);
                void hydrateSettings(true);
                void mountedSettings?.refreshDevices({ reprobe: true });
                void mountedSettings?.refreshProviders();
                void hydrateBootstrap();
                if (triggerSwPrecache) void triggerSwPrecache(false);
                iosWarmer?.schedule({ reason: 'resume', forceFetch: true });
              }
            },
            ...(!hasShellWarm && liveSync && win?.navigator?.serviceWorker ? {
              clearAppShell: async () => {
                if (isActionOffline()) throw makeOfflineOneWayError();
                await clearSwCachesAndReload({
                  serviceWorker: win.navigator.serviceWorker,
                  caches: win.caches ?? null,
                  offline: false,
                  preserveV2: false,
                  instanceId,
                  reload: () => {
                    swShellState.value = { phase: 'idle', uiVersion: null };
                    if (!options.url && !ac.signal.aborted) {
                      try { win.location.reload(); } catch { /* ignore */ }
                    }
                  },
                });
              },
            } : {}),
            discardQueueAndDrafts: async () => {
              const cancelQueuedPass = async (): Promise<void> => {
                const queued = state.outbox.peek().filter((e) => e.status === 'queued').reverse();
                for (const e of queued) {
                  await state.cancelQueued(e.clientOpId, { cascade: true, force: true }).catch(() => undefined);
                }
              };
              await cancelQueuedPass();
              for (const e of [...state.outbox.peek()].reverse()) {
                if (e.status === 'conflict') {
                  await state.resolveConflict(e.clientOpId, 'take-server').catch(() => undefined);
                } else if (e.status === 'failed' || e.status === 'unknown') {
                  state.dismissOp(e.clientOpId);
                }
              }
              await cancelQueuedPass();
              for (const key of Object.keys(drafts.snapshot())) drafts.clear(key);
              clearDraftsMemory();
              await feedback.clearDraft();
              const keepBlobIds = new Set<string>();
              for (const e of state.outbox.peek()) {
                if (e.status !== 'acked') {
                  for (const b of e.blobRefs ?? []) keepBlobIds.add(b);
                  if (e.action?.kind === ACTION_BLOB_UPLOAD && typeof e.action.payload['blobId'] === 'string') {
                    keepBlobIds.add(e.action.payload['blobId']);
                  }
                }
              }
              await activeOfflineCache.clearDraftsAndStagedBlobs({ keepBlobIds });
            },
            signOut: () => handle.signOut(),
          },
          notifications: {
            loadSnapshot: async () => (await ensurePushController()).refresh(),
            enable: (mode) => pushCtrl ? pushCtrl.enable(mode) : ensurePushController().then((c) => c.enable(mode)),
            disable: async () => (await ensurePushController()).disable(),
            setMode: async (mode) => (await ensurePushController()).setMode(mode),
          },
          spaces: {
            spaces: spacesSignal,
            linkedWorkbenches: linkedWorkbenchesSignal,
            ...(initialViewerPrincipal || viewerUserName.peek() ? { viewerHandle: initialViewerPrincipal || viewerUserName.peek() } : {}),
            onSpacesChange: setSpaces,
            onLinkedWorkbenchesChange: (links) => { linkedWorkbenchesSignal.value = normalizeLinkedWorkbenches(links); },
            onSelectSpace: (sid) => setActiveSpace(sid, { history: 'replace' }),
          },
          cloud: {
            getApprovedBy: getUpdateApprover,
            onOpenLauncher: (s) => { void openCloudLauncher(s); },
            ...(pendingCloudCtx ? { initialTargetUrl: pendingCloudCtx.targetUrl, initialTransferSecrets: pendingCloudCtx.transferSecrets } : {}),
            ...(pendingCloudAct ? { initialAction: pendingCloudAct } : {}),
          },
          setQuery: (q) => { if (params.peek().view === 'settings') setParams({ q }, { history: 'replace' }); },
          setModifiedOnly: (on) => { if (params.peek().view === 'settings') setParams({ modified: on ? '1' : '' }, { history: 'replace' }); },
          setSection: (section) => { if (params.peek().view === 'settings') setParams({ section }, { history: 'replace' }); },
          onSnapshotCommitted: (snap, changedPaths) => {
            latestSettingsValues = null;
            settingsCommitGen += 1;
            if (!isFullSettingsSnapshot(settingsSnapshot.peek())) settingsSnapshot.value = snap;
            cacheSettingsSnapshot(snap);
            applySnapshot(snap, false, changedPaths);
            if (changedPaths.some((cp) => cp.startsWith('plugins.') || cp.startsWith('providers'))) {
              invalidateProvidersCache(true);
            }
          },
          signal: sac.signal,
        }));
        pendingCloudAct = undefined;
        };
        const cachesReady = (settingsFullSnapshot.peek() !== null || settingsCachePrimed)
          && (settingsAuxPrimed || peekSettingsAux() !== null);
        if (loadedSettingsModule && (!hasImplicitProviderSetup || loadedProviderModule) && cachesReady) {
          mountSettingsNow(loadedSettingsModule, loadedProviderModule);
        } else {
          const provP = hasImplicitProviderSetup
            ? loadProviderOnboardingModule().catch(() => null)
            : Promise.resolve(null);
          let primeTimer: ReturnType<typeof setTimeout> | null = null;
          const primeP = cachesReady
            ? Promise.resolve()
            : Promise.race([
                primeSettingsCaches(),
                new Promise<void>((res) => {
                  primeTimer = setTimeout(() => { primeTimer = null; res(); }, SETTINGS_IDB_PRIME_TIMEOUT_MS);
                }),
              ]).finally(() => {
                if (primeTimer !== null) { clearTimeout(primeTimer); primeTimer = null; }
              });
          void Promise.all([loadSettingsModule(), provP, primeP]).then(
            ([mod, provMod]) => { mountSettingsNow(mod, provMod); },
            (err: unknown) => {
              if (settingsDisposed || sac.signal.aborted || ac.signal.aborted) return;
              mountedSlots.delete('workbench.settings');
              unregisterSlotPanes('workbench.settings');
              pushError(`settings: ${errStr(err)}`);
            },
          );
        }
      } else if (prevLayoutView !== SETTINGS_PAGE_ID) {
        if (!settingsHydratedLive && !isClientOffline() && !signedOut) {
          void ensureSettingsHydrated();
        }
        if (providersStaleWhileHidden && !isClientOffline() && !signedOut) {
          providersStaleWhileHidden = false;
          void mountedSettings?.refreshProviders();
        }
        void mountedSettings?.refreshOfflineStorage();
        if (versionsDirty) {
          versionsDirty = false;
          void mountedSettings?.refreshVersions(true);
        }
      }
        if (settingsWasHidden && savedSettingsScrollTop !== null && savedSettingsScrollTop > 0) {
          restorePaneScrollTop(settingsPane, savedSettingsScrollTop, () => params.peek().view === SETTINGS_PAGE_ID);
        }
      }
      if (!showSettings) {
        mountedSettings?.closePairingDialog();
      }
      if (lcTransition) {
        if (lcTransition.freeze) emitLc(lcTransition.freeze, 'warm-frozen', viewLifecycle.isDirty(lcTransition.freeze));
        for (const evId of lcTransition.evict) hibernateView(evId, lcTransition.evictedDirty.has(evId), curVp);
        if (lcTransition.freeze) frameQueue.schedule('P2', () => trimWarmViews(false), { key: 'wb:warm-trim', signal: ac.signal });
        if (lcTransition.fromState === 'warm-frozen') resumeWarmView(lcTransition.active, lcTransition);
        else if (lcTransition.fromState === 'hibernated') {
          if (lcTransition.snapshot) restoreViewSnapshot(lcTransition.active, lcTransition.snapshot);
          emitLc(lcTransition.active, 'active', lcTransition.wasDirty, lcTransition);
        } else if (lcTransition.fromState === 'cold') emitLc(lcTransition.active, 'active');
      }
    });
  }, { lane: 'P0' });

  const draftsQuery = computed<string>(() => (params.value.view === DRAFTS_PAGE_ID ? (params.value['q'] ?? '') : ''));
  registerWidget('workbench.drafts', (host, ctx) => {
    void loadDraftsModule().then(
      (mod) => {
        if (ctx.signal.aborted || ac.signal.aborted) return;
        runInViewSlotScope(DRAFTS_PAGE_ID, 'slot:workbench.drafts', ctx.signal, () => mod.mountWorkbenchDrafts(host, {
          drafts,
          pages: pageRegistry,
          query: draftsQuery,
          setQuery: (q) => { if (params.peek().view === DRAFTS_PAGE_ID) setParams({ q }, { history: 'replace' }); },
          spaces: spacesSignal,
          activeSpaceId,
          primaryStoreId: PRIMARY_SPACE_ID,
          onResume: (key) => {
            kickComposer();
            omnibox.flushActiveDraft();
            drafts.flush();
            const cur = drafts.get(key);
            if (!getLoadedOmniboxModule()?.isVisibleOmniboxDraft(key, cur)) return;
            const nav = mod.resolveDraftNavigation(key, cur, pageRegistry.peek(), {
              composerTarget: findComposerOrThreadPage(),
              defaultView: configuredDefaultView.peek(),
              primaryStoreId: PRIMARY_SPACE_ID,
            });
            if (pageSearch.open.peek()) pageSearch.close(false);
            if (nav.uncollapseDetail) ensureSplitUncollapsed(nav.patch.view);
            batch(() => {
              applyParamsTransition(nav.patch, { history: 'push', resetDetail: true });
              chipDismissed.value = nav.chipDismissed;
            });
            omnibox.activateDraft(key, true);
            if (nav.fallback) {
              toast({
                title: `${nav.missingLabel || 'Original view'} is unavailable`,
                description: 'Draft loaded here and kept intact.',
                tone: 'warn',
                durationMs: 4500,
                document: doc,
              });
            }
          },
          onDraftCleared: (key) => { omnibox.resetActiveDraft(key); },
          onRestoreDraft: (key, d: OmniboxDraft) => {
            kickComposer();
            if (d.attachments.length) void pinDraftAttachments(key, d.attachments);
            omnibox.syncRemoteDraft(key);
          },
          onFinalizeDiscard: (key, d: OmniboxDraft) => {
            const held = new Set(drafts.get(key).attachments.map((a) => a.blobId));
            for (const att of d.attachments) if (!held.has(att.blobId)) void dropDraftAttachment(att, key);
          },
          isPurged: () => signedOut,
          signal: ctx.signal,
        }));
      },
      (err: unknown) => {
        if (ctx.signal.aborted || ac.signal.aborted) return;
        mountedSlots.delete('workbench.drafts');
        unregisterSlotPanes('workbench.drafts');
        pushError(`drafts: ${errStr(err)}`);
      },
    );
  });

  for (const contrib of options.initialPlugins ?? []) {
    registerPlugin(contrib);
  }

  // Defer compact `/api/settings?view=values` to post-paint P2 idle on non-settings routes;
  // booting/opening/searching `settings` promotes `ensureSettingsHydrated()` (fetching `?view=schema`
  // on demand) immediately via single-flight `settingsInflight`.
  if (liveSync && offlineCache) {
    let l1Prewarmed = false;
    let cancelL1Prewarm: (() => void) | null = null;
    const queueL1Prewarm = (): void => {
      if (l1Prewarmed || signedOut || ac.signal.aborted) return;
      l1Prewarmed = true;
      cancelL1Prewarm = scheduleP2Idle(() => {
        cancelL1Prewarm = null;
        if (!signedOut && !ac.signal.aborted && !authRequiredSig.peek()) {
          void offlineCache?.prewarmL1?.({ signal: ac.signal }).catch(() => 0);
        }
      }, 48, 800);
    };
    if (activePluginsSettled.peek()) {
      queueL1Prewarm();
    } else {
      let stopPrewarm: (() => void) | null = null;
      const cancelWait = (): void => {
        const fn = stopPrewarm;
        stopPrewarm = null;
        fn?.();
        cancelL1Prewarm?.();
        cancelL1Prewarm = null;
      };
      ac.signal.addEventListener('abort', cancelWait, { once: true });
      stopPrewarm = effect(() => {
        if (!activePluginsSettled.value) return;
        untrack(() => {
          const fn = stopPrewarm;
          stopPrewarm = null;
          if (fn) queueMicrotask(fn);
          queueL1Prewarm();
        });
      });
    }
  }
  if (!settingsHydrateRequested && !settingsValuesRequested) {
    const bootOnSettings = params.peek().view === SETTINGS_PAGE_ID
      && (headlessBootSettled.peek() || !headlessStageEligible())
      && (manifestHydrated.peek() || appliedInitialSearch === null || explicitSettingsBoot);
    if (bootOnSettings) {
      initialSettingsPromise = ensureSettingsHydrated();
    } else {
      const queueDeferredSettings = (): void => {
        if (ac.signal.aborted || signedOut || settingsHydrateRequested || settingsValuesRequested || cancelDeferredSettings !== null) return;
        cancelDeferredSettings = scheduleP2Idle(() => {
          cancelDeferredSettings = null;
          if (!ac.signal.aborted && !signedOut && !settingsHydrateRequested && !settingsValuesRequested) {
            void hydrateSettingsValues();
            void primeSettingsAux();
          }
        });
      };
      if (activePluginsSettled.peek()) {
        queueDeferredSettings();
      } else {
        let stopWait: (() => void) | null = null;
        const cancelWait = (): void => {
          const fn = stopWait;
          stopWait = null;
          fn?.();
        };
        cancelDeferredSettings = cancelWait;
        ac.signal.addEventListener('abort', cancelWait, { once: true });
        stopWait = effect(() => {
          if (!activePluginsSettled.value) return;
          untrack(() => {
            ac.signal.removeEventListener('abort', cancelWait);
            if (cancelDeferredSettings === cancelWait) cancelDeferredSettings = null;
            queueMicrotask(cancelWait);
            queueDeferredSettings();
          });
        });
      }
    }
  }
  // Co-warm lazy Settings + Providers chunks once after active-view settle at P2 idle (0 eager
  // requests on cold non-settings boot; respects offline, saveData, slow links, and hidden tabs).
  if (options.loadPlugins !== false && !explicitSettingsBoot) {
    let settingsIdleWarmed = false;
    effect(() => {
      const settled = activePluginsSettled.value && bootFetchDone.value;
      const off = settingsOffline.value;
      untrack(() => {
        if (!settled || off || signedOut || ac.signal.aborted || settingsIdleWarmed) {
          cancelSettingsIdleWarm?.();
          cancelSettingsIdleWarm = null;
          return;
        }
        if (cancelSettingsIdleWarm !== null || !isNavPrefetchAllowed()) return;
        let stopIdle: (() => void) | null = null;
        let delayTimer: ReturnType<typeof setTimeout> | null = setTimeout(() => {
          delayTimer = null;
          if (ac.signal.aborted || signedOut || settingsIdleWarmed) return;
          stopIdle = scheduleP2Idle(() => {
            stopIdle = null;
            cancelSettingsIdleWarm = null;
            if (!isNavPrefetchAllowed() || settingsIdleWarmed) return;
            settingsIdleWarmed = true;
            void warmSettingsChunkOnce().catch(() => undefined);
          }, 120, 2_000);
        }, 5_000);
        cancelSettingsIdleWarm = () => {
          if (delayTimer !== null) { clearTimeout(delayTimer); delayTimer = null; }
          stopIdle?.();
          stopIdle = null;
        };
      });
    }, { signal: ac.signal });
  }
  startSyncRef = (sid?: string): void => {
    if (ac.signal.aborted || signedOut || !enableReadCache) return;
    if (syncEng) { if (sid) syncEng.onReconnect(sid); return; }
    syncEngP ??= loadSyncEngineModule().then((m) =>
      ac.signal.aborted || signedOut ? null : (syncEng = m.attachShellSyncEngine([
        instanceId, prefetch.scope.principal || principalHash, storeId, client, readCache, offlineCache, leaderLock,
        doc, ac.signal, params, enabledPages, resolvedNav, manifestEntries,
        disabledPlugins, state.sync, () => dsBinding, (n) => !!isPluginLoadedRef?.(n), isClientOffline,
      ]))).catch(() => (syncEngP = null));
    if (sid) void syncEngP.then((e) => e?.onReconnect(sid));
  };
  effect(() => {
    const ready = activePluginsSettled.value && bootFetchDone.value;
    const off = settingsOffline.value;
    void chromeSummary.value;
    void state.sync.value.storeId;
    if (!ready || ac.signal.aborted || signedOut) return;
    untrack(() => {
      if (!bootQuiescentDone) { bootQuiescentDone = true; prefetch.setBootQuiescent(); }
      if (!off) {
        scheduleIdleWarm?.();
        if (enableReadCache && !syncEngP && syncStartTimer === null && (options.loadPlugins !== false || dsActive)) {
          syncStartTimer = setTimeout(() => { syncStartTimer = null; if (!isClientOffline()) startSyncRef?.(); }, 3_500);
        }
      }
    });
  }, { signal: ac.signal });
  // Warm recent attachments + leading thumbnails once per scope at post-paint P2 idle when
  // attachment sources are visible, online, and not on a saveData/2g connection.
  if (canFetchRecentAttachments) {
    effect(() => {
      const hasSources = attachmentSources.value.length > 0;
      const settled = activePluginsSettled.value;
      const off = settingsOffline.value;
      const curStoreId = state.sync.value.storeId || storeId;
      untrack(() => {
        if (
          !hasSources
          || !settled
          || off
          || signedOut
          || ac.signal.aborted
          || curStoreId !== activeOfflineCache.partition.storeId
        ) {
          cancelDeferredRecents?.();
          cancelDeferredRecents = null;
          return;
        }
        if (recentIdlePrefetched || cancelDeferredRecents !== null || !canPrefetchAttachments()) return;
        const scheduledEpoch = recentScopeEpoch;
        cancelDeferredRecents = scheduleP2Idle(() => {
          cancelDeferredRecents = null;
          if (
            ac.signal.aborted
            || signedOut
            || recentIdlePrefetched
            || scheduledEpoch !== recentScopeEpoch
            || attachmentSources.peek().length === 0
            || !canPrefetchAttachments()
          ) {
            return;
          }
          recentIdlePrefetched = true;
          omniboxRef?.prefetchAttachmentRecents();
        }, 120, 1_500);
      });
    }, { signal: ac.signal });
  }
  let prevSettingsLive = !settingsOffline.peek() && state.sync.peek().phase === 'live';
  const stopSettingsRehydrate = effect(() => {
    const nowLive = !settingsOffline.value && state.sync.value.phase === 'live';
    const wasLive = prevSettingsLive;
    prevSettingsLive = nowLive;
    if (nowLive && !wasLive && (
      (settingsHydrateRequested && (!settingsHydratedLive || !isFullSettingsSnapshot(settingsSnapshot.peek())))
      || (settingsValuesRequested && !settingsHydrateRequested && (!settingsValuesHydratedLive || settingsSnapshot.peek() === null))
    )) {
      untrack(() => {
        const rerun = (): void => {
          if (settingsHydrateRequested) void hydrateSettings(!settingsValuesHydratedLive);
          else void hydrateSettingsValues();
        };
        const pending = settingsInflight ?? settingsValuesInflight;
        if (pending) {
          void pending.then(() => {
            if (!ac.signal.aborted && !settingsOffline.peek() && state.sync.peek().phase === 'live'
              && (settingsHydrateRequested
                ? (!settingsHydratedLive || !isFullSettingsSnapshot(settingsSnapshot.peek()))
                : (!settingsValuesHydratedLive || settingsSnapshot.peek() === null))) {
              rerun();
            }
          });
        } else {
          rerun();
        }
      });
    }
  });
  ac.signal.addEventListener('abort', stopSettingsRehydrate, { once: true });
  const bootQ = (tags: string[], limit?: number) =>
    state.query({ kind: 'nodes', tags, ...(limit ? { limit } : {}) }, { signal: ac.signal });
  if (liveSync) {
    // Shares the exact query key & projection with swarm actor queries so boot issues one read;
    // keeps scalar spec fields (role/model/keep_alive/target/host/cwd) and omits bulky payloads.
    const mQ = state.query({
      kind: 'nodes',
      anyTags: ['actor', 'agent'],
      limit: 200,
      omitBody: [
        'spec.allowed_peers', 'spec.description', 'spec.env', 'spec.meta',
        'spec.prompt', 'spec.skills', 'spec.system_prompt', 'spec.tools',
      ],
    }, { signal: ac.signal });
    ac.signal.addEventListener('abort', effect(() => {
      const q = mQ.value;
      if (ac.signal.aborted) return;
      if (q.asOfSeq > lastSeq.peek()) lastSeq.value = q.asOfSeq;
      if (explicitMentions.peek() || (q.completeness !== 'complete' && !q.items.length)) return;
      agentMentionNodeIds.clear();
      const raw: MentionCandidate[] = [];
      const includeHumans = spacesSignal.peek().some((s) => s.isShared);
      for (const n of q.items) {
        if (!n.deleted && n.tags.includes('actor') && n.tags.includes('agent')) {
          const p = parseAgentMention(n);
          if (p) { agentMentionNodeIds.set(n.id, p.id); raw.push(p); }
        } else if (includeHumans && !n.deleted && n.tags.includes('actor') && n.tags.includes('human')) {
          const h = parseHumanMention(n);
          if (h) raw.push(h);
        }
      }
      const next = withRoleMentions(raw);
      if (!sameMentions(mentionCandidates.peek(), next)) mentionCandidates.value = next;
    }), { once: true });
    bootstrapSettled.value = true;
  } else void hydrateBootstrap();

  const ensurePluginStylesLoaded = (entry: WorkbenchPluginEntry): Promise<boolean> =>
    cssRecovery.ensurePluginStyles(entry);

  const rawUiState = state as unknown as UiState;
  const widgetUiState: UiState = liveSync
    ? Object.freeze({
        ...rawUiState,
        edges(nodeId: string, dir: 'out' | 'in' = 'out', kind?: string): ReadonlySignal<readonly EdgeItem[]> {
          const base = state.edges(nodeId, dir, kind);
          const filterPendingDeletes = (merged: Map<string, EdgeItem>, track: boolean): void => {
            if (merged.size === 0) return;
            const outbox = track ? state.outbox.value : state.outbox.peek();
            for (const entry of outbox) {
              if (entry.door === 'one-way') continue;
              const isPending = entry.status === 'queued'
                || entry.status === 'inflight'
                || (entry.status === 'acked' && typeof entry.ackSeq === 'number' && lastSeq.peek() < entry.ackSeq);
              if (!isPending) continue;
              for (const op of entry.ops) {
                if ('DeleteEdge' in op) {
                  const de = op.DeleteEdge;
                  for (const [k, e] of [...merged]) {
                    if (e.src === de.src && (de.dst === undefined || e.dst === de.dst) && (de.kind === undefined || e.kind === de.kind)) {
                      merged.delete(k);
                    }
                  }
                } else if ('DeleteNode' in op) {
                  const delId = op.DeleteNode.id;
                  const delDst = canonicalEdgeDst(delId);
                  for (const [k, e] of [...merged]) {
                    if (e.src === delId || e.dst === delDst) merged.delete(k);
                  }
                }
              }
            }
          };
          const readMerged = (track: boolean): readonly EdgeItem[] => {
            const live = track ? base.value : base.peek();
            if (track) void edgeSnapVersion.value;
            if (nodeId) ensureEdgeScope(nodeId, dir, kind);
            const bucket = dir === 'in'
              ? edgeSnapIn.get(canonicalEdgeDst(nodeId))
              : edgeSnapOut.get(nodeId);
            if (!bucket || bucket.size === 0) return live;
            const merged = new Map<string, EdgeItem>();
            for (const [k, e] of bucket) {
              if (kind === undefined || e.kind === kind) merged.set(k, e);
            }
            filterPendingDeletes(merged, track);
            for (const e of live) merged.set(edgeItemKey(e), e);
            return [...merged.values()];
          };
          return {
            get value() { return readMerged(true); },
            peek: () => readMerged(false),
          };
        },
      })
    : rawUiState;

  const bindBridgedViewWidget = (kind: string, bindSig?: AbortSignal): (() => void) => {
    let lastHost: HTMLElement | null = null;
    const mountFn: WorkbenchWidgetMount = (slotHost, ctx) => {
      lastHost = slotHost;
      let mounted: MountedWidget | null = null;
      const paneId = `slot:${kind}`;
      const startMount = (): Promise<void> => v2Widgets.mount({
        kind,
        paneId,
        root: slotHost,
        signal: ctx.signal,
        params: paramsToJsonObject(params.peek(), kind),
      }).then((mw) => {
        if (ctx.signal.aborted) {
          mw.unmount();
          return;
        }
        mounted = mw;
        activeWidgetHandles.set(paneId, mw);
        const ownerPage = paneToPage.get(paneId);
        if (ownerPage && viewLifecycle.isWarmFrozen(ownerPage)) {
          dirtyParamPanes.add(paneId);
        } else {
          mw.setParams(paramsToJsonObject(params.peek(), mw.kind));
        }
      }).catch((err: unknown) => {
        pushError(`widget ${kind}: ${errStr(err)}`);
        if (ctx.signal.aborted || !slotHost.isConnected) return;
        const ownerPg = pageRegistry.peek().byWidgetKind.get(kind);
        const label = ownerPg ? (ownerPg.detailWidget === kind ? (ownerPg.detailTitle || ownerPg.title) : ownerPg.title) : kind;
        mountPageStateCard(
          slotHost,
          'error',
          `Unable to render ${label}`,
          'This view failed to render. Retry to remount in place.',
          {
            label: 'Retry',
            ariaLabel: `Retry rendering ${label}`,
            onActivate: () => startMount(),
          },
        );
      });
      void startMount();
      return () => {
        if (lastHost === slotHost) lastHost = null;
        activeWidgetHandles.delete(paneId);
        mounted?.unmount();
        mounted = null;
      };
    };
    const unregisterSlot = registerWidget(kind, mountFn);
    let cleaned = false;
    const cleanup = (): void => {
      if (cleaned) return;
      cleaned = true;
      unregisterSlot();
      if (mountedSlots.get(kind)?.customFn === mountFn) {
        unmountSlot(kind);
        lastHost?.replaceChildren();
      }
      lastHost = null;
    };
    bindSig?.addEventListener('abort', cleanup, { once: true });
    return cleanup;
  };

  const frameHost = createWorkbenchFrameHost({
    document: doc,
    client,
    basePath: basePath || client.baseUrl,
    signal: ac.signal,
    getRegistry: () => v2Widgets,
    getBridge: (kind) => kind === `${CU_ID}.watch` ? cuFrameBridge : frameBridge,
    isOffline: isClientOffline,
    onFrameChord: (detail, frame) => handleFrameChord(detail, frame),
    onBlockRegistered: (kind, _rec, blockSig) => bindBridgedViewWidget(kind, blockSig),
    onError: (msg) => pushError(msg),
  });
  frameHostRef = frameHost;

  const confirmTracker = createLocalConfirmTracker(dispatcher, ac.signal);
  const executeDeclarativeAction = (input: WorkbenchCallActionInput): Promise<unknown> =>
    options.backend?.callAction
      ? options.backend.callAction(input)
      : loadConstructHostModule().then((m) =>
        m.callPluginWidgetActionHttp(client, input, (prefix) => frameHostRef?.getPluginRecord(prefix)?.name),
      );
  const requestSealedConfirm = frameBridge.confirm!;

  const pluginSync = createPluginSyncSignal(state.sync);
  const pluginUiState: PluginUiState = Object.freeze({
    ...widgetUiState,
    sync: pluginSync,
  });

  const onWidgetErr = (err: unknown, paneId: string, kind: string): void => pushError(`widget ${kind} (${paneId}): ${errStr(err)}`);
  const isSurfaceTainted = (el: Element | null): boolean => drivables.isSurfaceTainted(el);
  const getStoreId = (): string => state.sync.peek().storeId || storeId;
  const declBase = { state: widgetUiState, dispatcher, webmcp, isOffline: isActionOffline, offlineSignal: settingsOffline, isSurfaceTainted, getStoreId, confirmTracker, confirm: requestSealedConfirm, executeAction: executeDeclarativeAction };
  const baseWidgets = createWidgetRegistry({
    state: widgetUiState,
    theme: themeSig,
    dispatcher,
    webmcp,
    frameFactory: frameHost.frameFactory,
    allowFirstParty: true,
    isSurfaceTainted: (el) => drivables.isSurfaceTainted(el),
    chromeSummary,
    subscribeScopedDelta: subscribeScopedDeltaForPane,
    onError: onWidgetErr,
  });
  let declarativeWidgetsReal: WidgetRegistry | null = null;
  let declarativeWidgetsP: Promise<WidgetRegistry> | null = null;
  const specRegTokens = new Map<string, symbol>();
  const specLiveMounts = new Map<string, Set<() => void>>();
  const unmountSpecKind = (kind: string): void => {
    const live = specLiveMounts.get(kind);
    if (!live) return;
    specLiveMounts.delete(kind);
    for (const fn of [...live]) fn();
  };
  const ensureDeclarativeWidgets = (): Promise<WidgetRegistry> => {
    if (declarativeWidgetsReal) return Promise.resolve(declarativeWidgetsReal);
    if (!declarativeWidgetsP) {
      declarativeWidgetsP = loadConstructHostModule().then(
        (mod) => {
          declarativeWidgetsReal ??= mod.wrapWidgetRegistryWithDeclarativeHost(baseWidgets, {
            ...declBase,
            onDispatchFailure: ({ code, message }) => {
              const title = code === 'E_OFFLINE_ONE_WAY' ? UNAVAILABLE_OFFLINE : (message || code);
              toast({ title, tone: code === 'E_OFFLINE_ONE_WAY' ? 'warn' : 'danger', durationMs: 3000, document: doc });
            },
            onError: onWidgetErr,
          });
          return declarativeWidgetsReal;
        },
        (err: unknown) => {
          declarativeWidgetsP = null;
          throw err;
        },
      );
    }
    return declarativeWidgetsP;
  };
  const v2Widgets: WidgetRegistry = {
    register(manifest: WidgetManifest, ro: RegisterWidgetOptions): void {
      baseWidgets.register(manifest, ro);
      if (ro.signal?.aborted || !isRecord(manifest) || typeof manifest.kind !== 'string' || manifest.mode !== 'spec') return;
      const kind = manifest.kind;
      const tok = Symbol(kind);
      specRegTokens.set(kind, tok);
      ro.signal?.addEventListener('abort', () => {
        if (specRegTokens.get(kind) !== tok) return;
        specRegTokens.delete(kind);
        unmountSpecKind(kind);
      }, { once: true });
    },
    unregister(kind: string): boolean {
      const removed = baseWidgets.unregister(kind);
      if (removed) {
        specRegTokens.delete(kind);
        unmountSpecKind(kind);
      }
      return removed;
    },
    has: (kind) => baseWidgets.has(kind),
    get: (kind) => baseWidgets.get(kind),
    list: (slot) => baseWidgets.list(slot),
    async mount(req: MountWidgetRequest): Promise<MountedWidget> {
      const rec = typeof req.kind === 'string' && !isProtoKey(req.kind) ? baseWidgets.get(req.kind) : undefined;
      if (!rec || rec.manifest.mode !== 'spec') return baseWidgets.mount(req);
      const wrapped = await ensureDeclarativeWidgets();
      const mw = await wrapped.mount(req);
      let set = specLiveMounts.get(req.kind);
      if (!set) { set = new Set(); specLiveMounts.set(req.kind, set); }
      const origUnmount = mw.unmount.bind(mw);
      let done = false;
      const cleanup = (): void => {
        if (done) return;
        done = true;
        specLiveMounts.get(req.kind)?.delete(cleanup);
        origUnmount();
      };
      set.add(cleanup);
      req.signal.addEventListener('abort', () => { specLiveMounts.get(req.kind)?.delete(cleanup); }, { once: true });
      return { ...mw, unmount: cleanup };
    },
    async reload(kind: string): Promise<number> {
      return declarativeWidgetsReal ? declarativeWidgetsReal.reload(kind) : baseWidgets.reload(kind);
    },
  };
  v2WidgetsRef = v2Widgets;

  const constructPlaceholder = doc.createElement('aside');
  constructPlaceholder.id = 'imp-wb-construct';
  constructPlaceholder.className = 'imp-wb-construct';
  constructPlaceholder.setAttribute('role', 'region');
  constructPlaceholder.setAttribute('aria-label', 'Constructed view');
  constructPlaceholder.setAttribute('data-trust', 'sandboxed');
  constructPlaceholder.hidden = true;
  let constructReal: WorkbenchConstructHost | null = null;
  let constructLoadP: Promise<WorkbenchConstructHost | null> | null = null;
  let constructDisposed = false;
  const constructPendingOps: Array<(host: WorkbenchConstructHost) => void> = [];

  const ensureConstructHost = (): Promise<WorkbenchConstructHost | null> => {
    if (constructReal) return Promise.resolve(constructReal);
    if (constructDisposed || ac.signal.aborted) return Promise.resolve(null);
    return (constructLoadP ??= loadConstructHostModule().then(
      (mod) => {
        if (constructDisposed || ac.signal.aborted) return null;
        if (!constructReal) {
          const real = mod.createWorkbenchConstructHost({
            doc,
            container: viewsEl,
            ...declBase,
            signal: ac.signal,
            storage: options.connectEvents === false ? null : safeLocalStorage,
            dismissedStorageKey: wbStorageKey(instanceId, `constructDismissed:${storeId}`),
            onPersistSnapshot: (serialized) => {
              frameQueue.schedule('P2', () => {
                void persistConstructSnapshot(serialized);
              }, { key: 'wb:construct-snapshot', signal: ac.signal });
            },
            onNotify: ({ title, tone }) => {
              toast({ title, tone, durationMs: 3000, document: doc });
            },
            onError: (msg) => pushError(msg),
            fetchState: (sig) => (backend.fetchUiConstructions ?? httpBackend.fetchUiConstructions!)({
              storeId: state.sync.peek().storeId || storeId,
              signal: sig,
            }),
          });
          constructReal = real;
          const anchor = constructPlaceholder.parentNode === viewsEl ? constructPlaceholder : (approvals?.element ?? null);
          viewsEl.insertBefore(real.element, anchor);
          constructPlaceholder.remove();
          for (const fn of constructPendingOps.splice(0)) fn(real);
        }
        return constructReal;
      },
      (err: unknown) => {
        constructLoadP = null;
        pushError(`construct_host: ${err instanceof Error ? err.message : String(err)}`);
        return null;
      },
    ));
  };

  const qConstruct = (fn: (h: WorkbenchConstructHost) => void): boolean => {
    if (constructLoadP && !constructDisposed) constructPendingOps.push(fn);
    return false;
  };
  const constructHost: WorkbenchConstructHost = {
    get element() { return constructReal?.element ?? constructPlaceholder; },
    isOpen: () => constructReal?.isOpen() ?? false,
    activeSessionId: () => constructReal?.activeSessionId() ?? null,
    activeTarget: () => constructReal?.activeTarget() ?? null,
    listSessions: (): readonly UiConstructSessionInfo[] => constructReal?.listSessions() ?? Object.freeze([]),
    getSession: (id: string) => constructReal?.getSession(id),
    selectSession: (id: string) => (constructReal ? constructReal.selectSession(id) : qConstruct((h) => h.selectSession(id))),
    setTarget: (id: string, t: UiConstructTarget) => (constructReal ? constructReal.setTarget(id, t) : qConstruct((h) => h.setTarget(id, t))),
    dismiss: (id: string) => (constructReal ? constructReal.dismiss(id) : qConstruct((h) => h.dismiss(id))),
    dismissActive: () => (constructReal ? constructReal.dismissActive() : qConstruct((h) => h.dismissActive())),
    reopen: (id: string) => (constructReal ? constructReal.reopen(id) : qConstruct((h) => h.reopen(id))),
    handleEvent(payload: unknown, evOpts?: { readonly seq?: number; readonly source?: UiConstructIngestSource }): UiConstructIngestOutcome {
      if (constructDisposed) return 'ignored';
      if (constructReal) return constructReal.handleEvent(payload, evOpts);
      constructPendingOps.push((h) => { h.handleEvent(payload, evOpts); });
      void ensureConstructHost();
      return 'applied';
    },
    handleNode(node: UiConstructNodeInput, nOpts?: { readonly seq?: number; readonly source?: UiConstructIngestSource }): UiConstructIngestOutcome {
      if (constructDisposed || !node || typeof node.id !== 'string') return 'ignored';
      if (constructReal) return constructReal.handleNode(node, nOpts);
      if (!constructLoadP && (node.deleted || !Array.isArray(node.tags) || !node.tags.includes(UI_CONSTRUCT_NODE_KIND))) return 'ignored';
      constructPendingOps.push((h) => { h.handleNode(node, nOpts); });
      void ensureConstructHost();
      return 'applied';
    },
    handleNodeDeleted(nodeId: string) {
      if (constructDisposed || !nodeId) return false;
      return constructReal ? constructReal.handleNodeDeleted(nodeId) : qConstruct((h) => h.handleNodeDeleted(nodeId));
    },
    hydrateSnapshot(raw: unknown, hOpts?: { readonly authoritative?: boolean; readonly asOfSeq?: number; readonly source?: 'cache' | 'snapshot' }) {
      if (constructDisposed) return 0;
      if (constructReal) return constructReal.hydrateSnapshot(raw, hOpts);
      const items = extractUiConstructionsLocal(raw);
      if (!constructLoadP && (!items || items.length === 0)) return 0;
      constructPendingOps.push((h) => { h.hydrateSnapshot(raw, hOpts); });
      void ensureConstructHost();
      return items?.length ?? 0;
    },
    async hydrateFromState() {
      if (constructDisposed || isActionOffline()) return 0;
      const real = constructReal ?? await ensureConstructHost();
      return real && !constructDisposed ? real.hydrateFromState() : 0;
    },
    serializeForCache: (): readonly JsonObject[] => constructReal?.serializeForCache() ?? Object.freeze([]),
    syncOffline: () => { constructReal?.syncOffline(); },
    reset(rOpts?: { readonly clearDismissed?: boolean }) {
      if (constructDisposed) return;
      if (constructReal) { constructReal.reset(rOpts); return; }
      constructPendingOps.length = 0;
      if (constructLoadP) constructPendingOps.push((h) => { h.reset(rOpts); });
    },
    dispose() {
      if (constructDisposed) return;
      constructDisposed = true;
      constructPendingOps.length = 0;
      constructReal?.dispose();
      constructReal = null;
      constructPlaceholder.remove();
    },
  };
  constructHostRef = constructHost;
  viewsEl.insertBefore(constructHost.element, approvals.element);

  if (offlineCache) {
    const oc = offlineCache;
    void oc.getPage<unknown>(UI_CONSTRUCT_SNAP_KEY).then((hit) => {
      if (ac.signal.aborted || !hit) return;
      if (constructBootstrapHydrated) {
        if (!signedOut && (!constructLoadP || constructReal) && constructHost.listSessions().length === 0) {
          void oc.deletePage(UI_CONSTRUCT_SNAP_KEY).catch(() => undefined);
        }
        return;
      }
      const items = extractUiConstructionsLocal(hit.payload);
      if (items && items.length > 0) {
        constructHost.hydrateSnapshot(items, { source: 'cache' });
      }
    }).catch(() => undefined);
  }
  if (liveSync) {
    let wasDone = false, prevLen = 0;
    const cQ = bootQ([UI_CONSTRUCT_NODE_KIND], MAX_UI_CONSTRUCTIONS);
    ac.signal.addEventListener('abort', effect(() => {
      const q = cQ.value;
      if (ac.signal.aborted) return;
      const items = q.items.filter((n) => !n.deleted);
      if (q.completeness === 'complete') {
        const auth = !constructBootstrapHydrated || !wasDone || (!q.hasMore && items.length < prevLen);
        wasDone = constructBootstrapHydrated = true; prevLen = items.length;
        constructHost.hydrateSnapshot(items, { ...(auth ? { authoritative: true } : {}), ...(q.asOfSeq > 0 ? { asOfSeq: q.asOfSeq } : {}), source: 'snapshot' });
      } else {
        wasDone = false;
        if (!constructBootstrapHydrated && items.length) constructHost.hydrateSnapshot(items, { source: 'cache' });
      }
    }), { once: true });
  } else {
    void state.ready.then(() => {
      if (ac.signal.aborted || constructBootstrapHydrated) return;
      // Read-only peek of IDB-hydrated Store records (already-aborted signal skips network fetch).
      const peekAc = new AbortController();
      peekAc.abort();
      const cached = state.query(
        { kind: 'nodes', tags: [UI_CONSTRUCT_NODE_KIND], limit: MAX_UI_CONSTRUCTIONS },
        { signal: peekAc.signal },
      ).peek();
      if (cached.items.length > 0) {
        constructHost.hydrateSnapshot(cached.items, { source: 'cache' });
      }
    }).catch(() => undefined);
  }
  if (typeof options.backend?.fetchUiConstructions === 'function') {
    void constructHost.hydrateFromState().catch(() => undefined);
  }

  const stopDisabledBlocksSync = effect(() => {
    frameHost.reconcileDisabled(disabledPlugins.value);
    syncComputerCommands();
  }, { lane: 'P0' });
  ac.signal.addEventListener('abort', stopDisabledBlocksSync, { once: true });

  const mountV2Slot = (kind: string, paneId: string, tag: string, paramKind?: string) =>
    (root: HTMLElement, signal: AbortSignal): (() => void) => {
      let mw: MountedWidget | null = null;
      void v2Widgets.mount({ kind, paneId, root, signal, params: paramsToJsonObject(params.peek(), paramKind) }).then(
        (m) => { if (signal.aborted) m.unmount(); else { mw = m; activeWidgetHandles.set(paneId, m); } },
        (e: unknown) => pushError(`${tag} ${kind}: ${errStr(e)}`),
      );
      return () => { activeWidgetHandles.delete(paneId); mw?.unmount(); mw = null; };
    };

  resolveNavWidgetImpl = (widgetKind, page) => {
    const customMount = widgetRegistry.peek()[widgetKind];
    if (customMount) {
      return (slotHost, signal) =>
        customMount(slotHost, { widgetId: widgetKind, params, setParams, openThread, closeThread, dispatcher, state, signal, workbench: handle });
    }
    return v2Widgets.get(widgetKind) ? mountV2Slot(widgetKind, `nav:${page.id}:${widgetKind}`, 'navWidget', widgetKind) : undefined;
  };

  // Stack per provider.id so chrome + view widgets registering the same provider id never clobber on unmount.
  const pluginProviderStacks = new Map<string, OmniboxProvider[]>();
  const rebuildExtraProviders = (base: readonly OmniboxProvider[], droppedId?: string): void => {
    const pluginIds = new Set(pluginProviderStacks.keys());
    const kept = base.filter((p) => p.id !== droppedId && !pluginIds.has(p.id));
    const active: OmniboxProvider[] = [];
    for (const stack of pluginProviderStacks.values()) {
      const top = stack[stack.length - 1];
      if (top) active.push(top);
    }
    extraProviders.value = Object.freeze([...kept, ...active]);
  };
  const registerPluginOmniboxProvider = (provider: OmniboxProvider, sig?: AbortSignal): (() => void) => {
    if (sig?.aborted) return () => {};
    const stack = pluginProviderStacks.get(provider.id) ?? [];
    stack.push(provider);
    pluginProviderStacks.set(provider.id, stack);
    rebuildExtraProviders(extraProviders.peek());
    let removed = false;
    const remove = (): void => {
      if (removed) return;
      removed = true;
      const cur = pluginProviderStacks.get(provider.id);
      if (!cur) return;
      const idx = cur.lastIndexOf(provider);
      if (idx >= 0) cur.splice(idx, 1);
      if (cur.length === 0) pluginProviderStacks.delete(provider.id);
      rebuildExtraProviders(extraProviders.peek(), provider.id);
    };
    sig?.addEventListener('abort', remove, { once: true });
    return remove;
  };

  const getSettingEffectiveValue = (path: string): unknown => {
    const snap = settingsSnapshot.peek();
    if (!snap) return undefined;
    const direct = findSettingField(snap, path);
    if (direct) return direct.effectiveValue;
    const pfx = `${path}.`;
    let group: Record<string, unknown> | undefined;
    for (const sec of snap.sections) {
      for (const f of sec.enabledField ? [sec.enabledField, ...sec.fields] : sec.fields) {
        if (!f.path.startsWith(pfx)) continue;
        const segs = f.path.slice(pfx.length).split('.').filter(Boolean);
        if (!segs.length) continue;
        let cur = (group ??= Object.create(null) as Record<string, unknown>);
        for (let i = 0; i < segs.length - 1; i++) {
          const s = segs[i]!;
          cur = (isRecord(cur[s]) ? cur[s] : (cur[s] = Object.create(null))) as Record<string, unknown>;
        }
        cur[segs[segs.length - 1]!] = f.effectiveValue;
      }
    }
    return group;
  };

  const chromeRegisteredKinds = new Set<string>();
  const pluginHost = Object.freeze({
    signal: ac.signal,
    document: doc,
    view,
    client,
    state: pluginUiState,
    offlineCache: activeOfflineCache,
    prefetch,
    setIdleWarmHint,
    settingsVersion,
    routingVersion: settingsVersion,
    quotaVersion,
    catalogVersion,
    chromeSummary,
    subscribeStoreDelta,
    subscribeScopedDelta,
    getStoreId: () => 'default',
    getSetting: getSettingEffectiveValue,
    getViewerUserName: () => viewerUserName.peek(),
    frameBridge,
    keyEngine: (({ chordsFor, formatChord, handleKeyDown, attachContext }) => Object.freeze({ chordsFor, formatChord, handleKeyDown, attachContext }))(keyEngine),
    nav: navController,
    pages: enabledPages,
    disabledPlugins,
    ensurePlugin: (n: string) => ensurePluginLoadedRef?.(n),
    mountAuxView,
    navigate(next: Readonly<Record<string, unknown>>, opts?: { readonly replace?: boolean }): void {
      const args: Record<string, unknown> = { ...next };
      if (opts?.replace === true) args['replace'] = true;
      void dispatcher.dispatch('workbench.navigate', args);
    },
    registerCommand(spec: CommandSpec, sig?: AbortSignal): () => void {
      const cac = new AbortController();
      const targetSig = sig ?? ac.signal;
      if (targetSig.aborted) return () => {};
      const onAbort = (): void => cac.abort();
      targetSig.addEventListener('abort', onAbort, { once: true });
      dispatcher.registerCommand(null, spec, cac.signal);
      return () => {
        targetSig.removeEventListener('abort', onAbort);
        cac.abort();
      };
    },
    registerOmniboxProvider: registerPluginOmniboxProvider,
    registerActionExecutor(kind: string, fn: OutboxActionExecutor, sig?: AbortSignal): () => void {
      return state.registerActionExecutor(kind, fn, sig ?? ac.signal);
    },
    registerChromeWidget(d: {
      readonly kind?: string; readonly widgetId?: string; readonly id?: string; readonly slot?: string;
      readonly order?: number; readonly icon?: string; readonly label?: string; readonly ariaLabel?: string; readonly viewId?: string;
    }, sig?: AbortSignal): () => void {
      const kind = ((typeof d?.kind === 'string' && d.kind.trim()) || (typeof d?.widgetId === 'string' ? d.widgetId.trim() : ''));
      if (!kind || !kind.includes('.') || sig?.aborted) return () => {};
      chromeRegisteredKinds.add(kind);
      const rec = v2Widgets.get(kind);
      const rv = typeof d.viewId === 'string' ? d.viewId.trim().toLowerCase() : '';
      const rr = typeof d.slot === 'string' ? d.slot.trim().toLowerCase() : '';
      const region: ChromeRegion = rr === 'bottom-nav' || rr === 'bottom-actions' || rr === 'top-status'
        ? rr
        : (rr === 'topbar.right' || rr === 'chrome' ? 'top-status' : 'bottom-nav');
      const lbl = trimStr(d.label);
      const remove = registerChromeSlot({
        id: kind as `${string}.${string}`,
        plugin: kind.slice(0, kind.indexOf('.')),
        region,
        order: typeof d.order === 'number' && Number.isFinite(d.order) ? d.order : (rec?.order ?? 50),
        icon: (typeof d.icon === 'string' && d.icon.trim()) || rec?.manifest.icon || 'circle',
        ...(lbl ? { label: lbl } : {}),
        ariaLabel: d.ariaLabel ?? d.label ?? rec?.manifest.title ?? kind,
        action: { kind: 'view', viewId: rv && isValidPageId(rv) ? rv : resolveDefaultPageId(pageRegistry.peek(), configuredDefaultView.peek()) },
        mountWidget: mountV2Slot(kind, `chrome:${kind}`, 'chrome'),
      });
      sig?.addEventListener('abort', remove, { once: true });
      return () => { sig?.removeEventListener('abort', remove); remove(); };
    },
    getDraft(key: string): string {
      return drafts.get(key).text;
    },
    setDraft(key: string, text: string): void {
      const prev = drafts.get(key);
      drafts.set(key, {
        text,
        attachments: prev.attachments,
        selectionStart: text.length,
        selectionEnd: text.length,
        updatedMs: Date.now(),
        ...(prev.origin ? { origin: prev.origin } : {}),
      });
    },
    clearDraft(key: string): void {
      const prevAtts = drafts.get(key).attachments;
      drafts.clear(key);
      for (const att of prevAtts) {
        void loadOmniboxModule()
          .then((om) => om.removeStagedDraftAttachment(state, activeOfflineCache, drafts, key, att.blobId))
          .catch(() => undefined);
      }
    },
    insertMention(agentId: string): void {
      const clean = agentId.trim().replace(/^@+/, '');
      if (clean) omnibox.insertMention(clean);
    },
    notifyError(message: string): void {
      pushError(message);
    },
  });

  const origDispatch = dispatcher.dispatch.bind(dispatcher);
  (dispatcher as { dispatch: Dispatcher['dispatch'] }).dispatch = (id, args, ctx) => {
    void prefetch.consume(`cmd:${id}`);
    const pending = promotePluginForCommand?.(id) ?? null;
    if (pending && !dispatcher.resolveCommand(id, ctx?.target)) {
      return pending.then(() => origDispatch(id, args, ctx));
    }
    return origDispatch(id, args, ctx);
  };

  const bridgeRegisteredWidgets = (beforeKinds: ReadonlySet<string>, pluginSig?: AbortSignal, pluginName?: string): (() => void) => {
    const cleanups: (() => void)[] = [];
    const pfxs = pluginName ? [`${pluginName}.`, `${pluginName.replace(/-/g, '_')}.`] : [];
    const pages = pageRegistry.peek().pages;
    let chromeN = 0;
    for (const rec of v2Widgets.list()) {
      const kind = rec.manifest.kind;
      if (beforeKinds.has(kind) && !(pfxs.some((p) => kind.startsWith(p)) && !widgetRegistry.peek()[kind])) continue;
      if (chromeRegisteredKinds.has(kind) || /^(bottom-nav|top-status|topbar\.right|chrome)$/.test(rec.slot)) {
        chromeN += 1;
        if (!pages.some((pg) => pg.navWidget === kind) && !chromeSlots.peek().some((s) => s.id === kind)) {
          cleanups.push(pluginHost.registerChromeWidget({ kind, slot: rec.slot, order: rec.order, label: rec.manifest.title }, pluginSig ?? ac.signal));
        }
      } else {
        cleanups.push(bindBridgedViewWidget(kind, pluginSig));
      }
    }
    if (chromeN) navWidgetsVersion.value = navWidgetsVersion.peek() + 1;
    return () => { for (const fn of cleanups.splice(0)) fn(); };
  };

  if (storeTransport) {
    let curScope = '', rel: (() => void) | null = null;
    const stop = effect(() => {
      const p = params.value, pg = pageRegistry.value.byId.get(p.view);
      const raw = !signedOut && !authRequiredSig.value && pg?.layout === 'split' && pg.detailParam === 'agent'
        && isSplitDetailOpen(pg, p, pageHooks.value) ? (p['agent'] ?? '').trim() : '';
      const id = raw.startsWith('agent:') ? raw.slice(6).trim() : raw;
      const next = id && !id.startsWith('pool:') && /^[\w.-]{1,128}$/.test(id) && !/^\.\.?$/.test(id) ? `agent:${id}` : '';
      if (next === curScope) return;
      curScope = next;
      rel?.();
      rel = next && !ac.signal.aborted ? (storeTransport?.subscribeTraces([next], ac.signal) ?? null) : null;
    });
    ac.signal.addEventListener('abort', () => { stop(); rel?.(); rel = null; curScope = ''; }, { once: true });
  }

  if (options.loadPlugins !== false) {
    type EligibleFirstPartyEntry = WorkbenchPluginEntry & { readonly entryUrl: string };
    const loadedPlugins = new Set<string>();
    const loadedPluginUrls = new Map<string, string>();
    const pluginInflight = new Map<string, Promise<boolean>>();
    const activePluginDisposers = new Map<string, AbortController>();
    const pluginRefreshedOnFail = new Set<string>();
    let pluginRetrySeq = 0;
    let cancelDeferredSiblings: (() => void) | null = null;
    let deferredBatchSeq = 0;
    let latestManifestOk = true;
    let anyPluginFailed = false;
    let latestCssManifest: WorkbenchPluginManifest | null = null;
    const syncCssRecoveryManifest = (mf: WorkbenchPluginManifest | null, extra?: Iterable<string>): void => {
      if (!mf) return;
      latestCssManifest = mf;
      const allow = new Set<string>(['workbench', ...loadedPlugins, ...pluginInflight.keys(), ...(extra ?? [])]);
      cssRecovery.setManifest({ ...mf, enabled: mf.enabled.filter((e) => allow.has(e.name)) });
    };
    const setSettled = (name: string, add: boolean): void => {
      const cur = settledPluginNames.peek();
      if (cur.has(name) === add) return;
      const next = new Set(cur);
      if (add) next.add(name); else next.delete(name);
      settledPluginNames.value = next;
    };
    const markPluginSettled = (n: string): void => setSettled(n, true);
    const isEligibleFirstPartyModule = (e: WorkbenchPluginEntry, dis: ReadonlySet<string>): e is EligibleFirstPartyEntry =>
      isEligibleDeferredModule(e, dis, isPluginAssetUrl);
    const isRouteOwned = (e: EligibleFirstPartyEntry): boolean => Boolean(e.pages?.some((p) => p.mode === 'module'));
    const listPending = (entries: readonly WorkbenchPluginEntry[], dis: readonly string[], amb = false): EligibleFirstPartyEntry[] => {
      const ds = new Set(dis);
      return entries
        .filter((e): e is EligibleFirstPartyEntry => isEligibleFirstPartyModule(e, ds) && !loadedPlugins.has(e.name) && (!amb || !isRouteOwned(e)))
        .sort((a, b) => a.name.localeCompare(b.name));
    };
    const resolveActiveBootPluginName = (entries: readonly WorkbenchPluginEntry[], dis: readonly string[], view: string): string | null => {
      const t = resolveActiveRoutePage(pageRegistry.peek(), view, configuredDefaultView.peek());
      const o = t && t.plugin !== 'workbench' && t.mode === 'module' ? entries.find((e) => e.name === t.plugin) : undefined;
      return o && isEligibleFirstPartyModule(o, new Set(dis)) ? o.name : null;
    };
    const setPluginFailed = (name: string, failed: boolean): void => {
      const fp = failedPluginNames.peek();
      const has = fp.includes(name);
      if (failed === has) return;
      failedPluginNames.value = failed ? [...fp, name] : fp.filter((x) => x !== name);
    };
    const unloadDisabledPlugins = (names: Iterable<string>): void => {
      for (const n of names) {
        const pac = activePluginDisposers.get(n);
        if (pac) { activePluginDisposers.delete(n); pac.abort(); }
        loadedPlugins.delete(n);
        loadedPluginUrls.delete(n);
        pluginInflight.delete(n);
        pluginRefreshedOnFail.delete(n);
        setPluginFailed(n, false);
        setSettled(n, false);
      }
    };
    const applyLoadedManifest = (manifest: WorkbenchPluginManifest, applyPendingSearch: boolean): Set<string> => {
      const rotatedLoaded = new Set<string>();
      batch(() => {
        if (manifest.authRequired !== undefined) setAuthRequired(manifest.authRequired);
        if (manifest.viewerPrincipal) viewerPrincipal = manifest.viewerPrincipal;
        if (!viewerUserName.peek() && manifest.userName) {
          const cleanUser = sanitizeViewerUserName(manifest.userName);
          if (cleanUser) viewerUserName.value = cleanUser;
        }
        const disabledSet = new Set<string>(manifest.disabled);
        const prevByName = new Map(manifestEntries.peek().map((e) => [e.name, e]));
        const enabledByName = new Map(manifest.enabled.map((e) => [e.name, e]));
        const toUnload = new Set<string>(manifest.disabled);
        for (const name of loadedPlugins) {
          const next = enabledByName.get(name);
          if (!next || !isFirstPartyPluginEntry(next) || next.entryUrl !== loadedPluginUrls.get(name)) {
            toUnload.add(name);
            if (next && isEligibleFirstPartyModule(next, disabledSet)) {
              rotatedLoaded.add(name);
            }
          }
        }
        unloadDisabledPlugins(toUnload);
        for (const name of settledPluginNames.peek()) {
          if (!loadedPlugins.has(name) && enabledByName.get(name)?.entryUrl !== prevByName.get(name)?.entryUrl) {
            setSettled(name, false);
            pluginRefreshedOnFail.delete(name);
            setPluginFailed(name, false);
          }
        }
        manifestEntries.value = Object.freeze([...manifest.enabled]);
        manifestPages.value = collectManifestPages(manifest.enabled, manifest.disabled);
        disabledPlugins.value = Object.freeze([...manifest.disabled]);
        manifestHydrated.value = true;
        reconcilePageRegistry({ applyPendingSearch });
        registerManifestLayouts(manifest.enabled, manifest.disabled, pageRegistry.peek());
        applyShortcutOverrides(lastShortcutOverrides);
        if (manifest.attachmentSources !== undefined) {
          manifestAttachmentSources.value = Object.freeze([...manifest.attachmentSources]);
        } else {
          void refreshAttachmentSources();
        }
        feedbackPluginEnabled = !manifest.disabled.includes('feedback');
        if (manifest.feedbackDestination !== undefined) {
          manifestFeedbackDestination = manifest.feedbackDestination;
          if (lacksDirectFeedbackFields(settingsSnapshot.peek())) {
            writeCachedFeedbackDestination(manifest.feedbackDestination);
          }
          feedbackSlotReserved.value = false;
        }
        feedbackEnabled.value = computeFeedbackAllowed(settingsSnapshot.peek());
      });
      return rotatedLoaded;
    };

    const registerLoadedPluginModule = (entry: EligibleFirstPartyEntry, mod: Record<string, unknown>): boolean => {
      const pac = new AbortController();
      const onRootAbort = (): void => pac.abort();
      ac.signal.addEventListener('abort', onRootAbort, { once: true });
      pac.signal.addEventListener('abort', () => ac.signal.removeEventListener('abort', onRootAbort), { once: true });
      activePluginDisposers.set(entry.name, pac);
      const pluginCleanups = new Set<() => void>();
      pac.signal.addEventListener('abort', () => {
        const fns = [...pluginCleanups];
        pluginCleanups.clear();
        for (const fn of fns) {
          try { fn(); } catch { /* ignore */ }
        }
      }, { once: true });
      const track = (off: () => void, sig?: AbortSignal): (() => void) => {
        let fn: (() => void) | null = off;
        const drop = (): void => { pluginCleanups.delete(run); fn = null; };
        const run = (): void => { const f = fn; if (!f) return; drop(); f(); };
        if (sig?.aborted || pac.signal.aborted) { run(); return run; }
        pluginCleanups.add(run);
        if (sig && sig !== pac.signal) sig.addEventListener('abort', drop, { once: true, signal: pac.signal });
        return run;
      };
      const muteCmd = (c: CommandSpec): CommandSpec => ({ ...c, expose: { ...c.expose, omnibox: false } });
      try {
        const optedIn = entry.omnibox?.enabled === true;
        const scopedNav = makeNavController(entry.name, pac.signal, track);
        if (typeof mod['registerWidgets'] === 'function') {
          const before = new Set(v2Widgets.list().map((r) => r.manifest.kind));
          const scopedHost = Object.freeze({
            ...pluginHost,
            signal: pac.signal,
            nav: scopedNav,
            omniboxConfig: entry.omnibox ?? { enabled: false },
            registerCommand: (spec: CommandSpec, sig?: AbortSignal) =>
              track(pluginHost.registerCommand(optedIn ? spec : muteCmd(spec), sig ?? pac.signal), sig),
            registerOmniboxProvider: optedIn
              ? (prov: OmniboxProvider, sig?: AbortSignal) =>
                  track(registerPluginOmniboxProvider(
                    { ...prov, query: (ctx) => (disabledPlugins.peek().includes(entry.name) ? [] : prov.query(ctx)) },
                    sig ?? pac.signal,
                  ), sig)
              : () => () => {},
            registerChromeWidget: (desc: Parameters<typeof pluginHost.registerChromeWidget>[0], sig?: AbortSignal) =>
              track(pluginHost.registerChromeWidget(desc, sig ?? pac.signal), sig),
            registerActionExecutor: (kind: string, fn: OutboxActionExecutor, sig?: AbortSignal) =>
              track(pluginHost.registerActionExecutor(kind, fn, sig ?? pac.signal), sig),
          });
          (mod['registerWidgets'] as (reg: typeof v2Widgets, host: typeof scopedHost) => void)(v2Widgets, scopedHost);
          track(bridgeRegisteredWidgets(before, pac.signal, entry.name));
          track(() => { chromeSlots.value = chromeSlots.peek().filter((s) => s.plugin !== entry.name); });
        }
        const wrapRegisterPlugin = (contrib: WorkbenchPluginContribution): (() => void) =>
          track(registerPlugin(
            optedIn
              ? contrib
              : {
                  ...contrib,
                  ...(contrib.commands ? { commands: contrib.commands.map(muteCmd) } : {}),
                  slashAliases: [],
                  omniboxProviders: [],
                },
          ));
        if (typeof mod['registerWorkbenchPlugin'] === 'function') {
          const gatedHandle: WorkbenchHandle = Object.freeze({
            ...handle,
            state: Object.freeze({ ...handle.state, sync: pluginSync }) as unknown as WorkbenchHandle['state'],
            nav: scopedNav,
            registerPlugin: wrapRegisterPlugin,
          });
          const cleanup = (mod['registerWorkbenchPlugin'] as (wb: WorkbenchHandle) => unknown)(gatedHandle);
          if (typeof cleanup === 'function') track(cleanup as () => void);
          else if (isRecord(cleanup) && typeof cleanup['dispose'] === 'function') {
            track(() => { (cleanup['dispose'] as () => void)(); });
          }
        } else if (isRecord(mod['workbenchPlugin'])) {
          wrapRegisterPlugin(mod['workbenchPlugin'] as unknown as WorkbenchPluginContribution);
        }
        return true;
      } catch (regErr: unknown) {
        if (activePluginDisposers.get(entry.name) === pac) activePluginDisposers.delete(entry.name);
        pac.abort();
        pushError(`plugin ${entry.name}: ${errStr(regErr)}`);
        return false;
      }
    };

    const maybeFinalizeAllPluginsSettled = (): void => {
      if (ac.signal.aborted || pluginsSettled.peek() || !activePluginsSettled.peek()) return;
      const disabledSet = new Set(disabledPlugins.peek());
      const settled = settledPluginNames.peek();
      const entries = manifestEntries.peek();
      const activeName = resolveActiveBootPluginName(entries, disabledPlugins.peek(), params.peek().view);
      for (const e of entries) {
        if (!isEligibleFirstPartyModule(e, disabledSet)) continue;
        if (isRouteOwned(e) && e.name !== activeName) continue;
        if (!loadedPlugins.has(e.name) && !settled.has(e.name)) return;
      }
      cancelDeferredSiblings?.();
      cancelDeferredSiblings = null;
      pluginsSettled.value = true;
      if (latestManifestOk && !anyPluginFailed) {
        state.setActionsSettled(true);
      }
    };

    const refreshRotatedEntry = async (name: string, prevUrl: string | undefined): Promise<EligibleFirstPartyEntry | null> => {
      if (isClientOffline() || ac.signal.aborted) return null;
      const mf = await backend.fetchPluginManifest().catch(() => null);
      if (!mf || mf.ok === false || ac.signal.aborted) return null;
      const fresh = mf.enabled.find((e) => e.name === name);
      if (!fresh || !isEligibleFirstPartyModule(fresh, new Set(mf.disabled)) || fresh.entryUrl === prevUrl) return null;
      const rotated = applyLoadedManifest(mf, false);
      syncCssRecoveryManifest(mf, new Set([name, ...rotated]));
      latestRefreshedManifest = mf;
      void persistPluginManifest(mf, true);
      return fresh;
    };

    // Single-flight 1P plugin loader: concurrent active boot, lazy sibling navigation/command
    // promotion, P2 idle ambient warmup, and manifest refreshes share one `import()` with zero races.
    const ensurePluginEntryLoaded = (
      initialEntry: EligibleFirstPartyEntry,
      forceBust = false,
    ): Promise<boolean> => {
      let entry = initialEntry;
      if (ac.signal.aborted || disabledPlugins.peek().includes(entry.name)) return Promise.resolve(true);
      if (loadedPlugins.has(entry.name)) return Promise.resolve(true);
      if (!isFirstPartyPluginEntry(entry) || !client.isPluginAssetUrl(entry.entryUrl)) {
        pushError(`plugin ${entry.name}: refused non-first-party main-frame import`);
        return Promise.resolve(false);
      }
      const existing = pluginInflight.get(entry.name);
      if (existing) return existing;
      syncCssRecoveryManifest(latestCssManifest, [entry.name]);
      const loadMod = async (e: EligibleFirstPartyEntry, bust: boolean): Promise<{ mod: unknown; err: unknown }> => {
        const css = ensurePluginStylesLoaded(e);
        const rawUrl = e.entryUrl;
        const origin = win?.location?.origin && win.location.origin !== 'null' ? win.location.origin : 'http://localhost';
        const url = bust ? (withQueryParam(rawUrl, origin, '_imp_r', String(++pluginRetrySeq)) ?? rawUrl) : rawUrl;
        try {
          const [mod] = await Promise.all([import(url) as Promise<unknown>, css]);
          return { mod, err: null };
        } catch (err: unknown) {
          await css;
          return { mod: null, err };
        }
      };
      let tracked: Promise<boolean> | null = null;
      const run = (async (): Promise<boolean> => {
        let { mod, err } = await loadMod(entry, forceBust);
        if (err !== null && !forceBust && !pluginRefreshedOnFail.has(entry.name)) {
          pluginRefreshedOnFail.add(entry.name);
          const fresh = await refreshRotatedEntry(entry.name, entry.entryUrl);
          if (fresh) {
            entry = fresh;
            ({ mod, err } = await loadMod(entry, false));
          }
        }
        if (err === null && bootPageWarm && !activePluginsSettled.peek() && !ac.signal.aborted) await boundedWait(bootPageWarm, 200, undefined);
        const cur = tracked !== null && pluginInflight.get(entry.name) === tracked;
        if (cur) pluginInflight.delete(entry.name);
        if (ac.signal.aborted) return true;
        if (!cur || disabledPlugins.peek().includes(entry.name)) { maybeFinalizeAllPluginsSettled(); return true; }
        if (loadedPlugins.has(entry.name)) return true;
        let ok = err === null;
        batch(() => {
          if (err !== null) {
            anyPluginFailed = true;
            setPluginFailed(entry.name, true);
            pushError(`plugin ${entry.name}: ${errStr(err)}`);
            void iosWarmer?.reportNeedsRewarm('missing_asset');
          } else if (!isRecord(mod) || registerLoadedPluginModule(entry, mod)) {
            setPluginFailed(entry.name, false);
            pluginRefreshedOnFail.delete(entry.name);
            loadedPlugins.add(entry.name);
            loadedPluginUrls.set(entry.name, entry.entryUrl);
          } else {
            ok = false;
            anyPluginFailed = true;
            setPluginFailed(entry.name, true);
          }
          markPluginSettled(entry.name);
        });
        maybeFinalizeAllPluginsSettled();
        return ok;
      })();
      tracked = run;
      pluginInflight.set(entry.name, run);
      return run;
    };

    const findCmdOwner = (cmdId: string): string | null => {
      const dot = cmdId.indexOf('.');
      const pfx = dot > 0 ? cmdId.slice(0, dot) : '';
      if (!pfx || pfx === 'workbench') return null;
      const o = manifestEntries.peek().find((e) => e.name === pfx || e.name.replace(/-/g, '_') === pfx);
      return o && !loadedPlugins.has(o.name) ? o.name : null;
    };
    const promotePluginByName = (name: string): Promise<boolean> => {
      if (!name || name === 'workbench' || ac.signal.aborted || loadedPlugins.has(name)) return Promise.resolve(true);
      const ds = new Set(disabledPlugins.peek());
      const entry = !ds.has(name) ? manifestEntries.peek().find((e) => e.name === name) : undefined;
      return entry && isEligibleFirstPartyModule(entry, ds) ? ensurePluginEntryLoaded(entry) : Promise.resolve(true);
    };
    const retryPluginByName = async (name: string): Promise<boolean> => {
      if (!name || name === 'workbench' || ac.signal.aborted || loadedPlugins.has(name)) return true;
      pluginRefreshedOnFail.delete(name);
      const prevUrl = manifestEntries.peek().find((e) => e.name === name)?.entryUrl;
      const rotated = await refreshRotatedEntry(name, prevUrl);
      if (ac.signal.aborted || loadedPlugins.has(name)) return true;
      const ds = new Set(disabledPlugins.peek());
      const entry = rotated ?? (!ds.has(name) ? manifestEntries.peek().find((e) => e.name === name) : undefined);
      return entry && isEligibleFirstPartyModule(entry, ds) ? ensurePluginEntryLoaded(entry, !rotated) : false;
    };
    retryPluginByNameRef = retryPluginByName;
    let resolveManifestReady: () => void = () => {};
    const manifestReady = new Promise<void>((res) => { resolveManifestReady = res; });
    const promoteDeferred = (names: readonly string[]): Promise<boolean> =>
      ac.signal.aborted || !names.length
        ? Promise.resolve(false)
        : Promise.all(names.map(promotePluginByName)).then((r) => !r.includes(false));
    ensurePluginLoadedRef = promotePluginByName;
    ensureComposerRef = (): Promise<boolean> => {
      const run = (): Promise<boolean> => {
        if (ac.signal.aborted) return Promise.resolve(false);
        if (activeComposer.peek()) return Promise.resolve(true);
        const names = deferredComposerPlugins.peek();
        if (!names.length) return Promise.resolve(false);
        if (!lazyComposerPromoted || names.some((n) => !pluginInflight.has(n))) {
          lazyComposerPromoted = true;
          channelsReadyDone = false;
        }
        return promoteDeferred(names).then(() => Boolean(activeComposer.peek()));
      };
      return manifestHydrated.peek() ? run() : manifestReady.then(run);
    };
    ensureOmniboxPluginsRef = (): Promise<boolean> => {
      const run = (): Promise<boolean> =>
        promoteDeferred(resolveDeferredOmniboxPlugins(
          manifestEntries.peek(),
          disabledPlugins.peek(),
          settledPluginNames.peek(),
          isPluginAssetUrl,
        ));
      return manifestHydrated.peek() ? run() : manifestReady.then(run);
    };
    isPluginLoadedRef = (name: string): boolean => loadedPlugins.has(name);
    promotePluginForView = (rawView: string): void => {
      if (ac.signal.aborted) return;
      const v = rawView.trim().toLowerCase();
      const reg = pageRegistry.peek();
      const pg = v ? (reg.byId.get(v) ?? reg.aliasById.get(v)?.page) : resolveActiveRoutePage(reg, '', configuredDefaultView.peek());
      if (pg?.mode === 'module' && pg.plugin !== 'workbench') void promotePluginByName(pg.plugin);
    };
    promotePluginForCommand = (cmdId: string): Promise<boolean> | null => {
      if (ac.signal.aborted) return null;
      if (cmdId.startsWith(VIEW_CMD_PREFIX)) { promotePluginForView?.(cmdId.slice(VIEW_CMD_PREFIX.length)); return null; }
      const name = findCmdOwner(cmdId);
      return name ? promotePluginByName(name) : null;
    };

    const markAllSettled = (): void => {
      pluginsSettled.value = true;
      if (latestManifestOk && !anyPluginFailed) state.setActionsSettled(true);
    };

    const scheduleDeferredSiblings = (
      entries: readonly WorkbenchPluginEntry[],
      disabled: readonly string[],
    ): void => {
      cancelDeferredSiblings?.();
      cancelDeferredSiblings = null;
      if (!listPending(entries, disabled, true).length) { markAllSettled(); return; }
      const seq = ++deferredBatchSeq;
      cancelDeferredSiblings = scheduleP2Idle(() => {
        cancelDeferredSiblings = null;
        if (ac.signal.aborted || seq !== deferredBatchSeq) return;
        const ambient = listPending(manifestEntries.peek(), disabledPlugins.peek(), true);
        void Promise.all(ambient.map((e) => ensurePluginEntryLoaded(e))).then((res) => {
          if (ac.signal.aborted || seq !== deferredBatchSeq) return;
          if (res.includes(false)) anyPluginFailed = true;
          markAllSettled();
        });
      });
    };

    const loadAndRegisterEntries = async (
      entries: readonly WorkbenchPluginEntry[],
      disabled: readonly string[] = [],
      requestedView?: string,
      reloadNames?: ReadonlySet<string>,
    ): Promise<{ readonly failedPrimary: boolean; readonly failedSecondary: boolean; readonly deferredCount: number }> => {
      if (ac.signal.aborted) return { failedPrimary: false, failedSecondary: false, deferredCount: 0 };
      const disabledSet = new Set(disabled);
      const blocksReady = frameHost.reconcileManifest(entries, disabled);
      const wbEntry = entries.find(
        (e) => e.name === 'workbench' && !disabledSet.has(e.name) && isFirstPartyPluginEntry(e),
      );
      const wbCssReady = wbEntry ? ensurePluginStylesLoaded(wbEntry) : Promise.resolve(true);
      const reqView = requestedView ?? (urlDriver.read().get('view') ?? params.peek().view);
      const activeName = resolveActiveBootPluginName(entries, disabled, reqView);
      const eager = listPending(entries, disabled).filter(
        (e) => e.name === activeName || Boolean(reloadNames?.has(e.name)),
      );
      const [, , res] = await Promise.all([
        wbCssReady,
        blocksReady,
        Promise.all(eager.map((e) => ensurePluginEntryLoaded(e))),
      ]);
      if (ac.signal.aborted) return { failedPrimary: false, failedSecondary: false, deferredCount: 0 };
      let failedPrimary = eager.some((e, i) => !res[i] && e.name === activeName);
      const failedSecondary = eager.some((e, i) => !res[i] && e.name !== activeName);
      const postName = resolveActiveBootPluginName(entries, disabledPlugins.peek(), params.peek().view);
      if (postName && postName !== activeName && !loadedPlugins.has(postName)) {
        if (!(await promotePluginByName(postName))) failedPrimary = true;
        if (ac.signal.aborted) return { failedPrimary: false, failedSecondary: false, deferredCount: 0 };
      }
      return {
        failedPrimary,
        failedSecondary,
        deferredCount: listPending(entries, disabledPlugins.peek(), true).length,
      };
    };

    let manifestRefreshSeq = 0;
    let manifestAppliedSeq = 0;
    let latestRefreshedManifest: WorkbenchPluginManifest | null = null;
    let manifestRefreshLatest: Promise<void> | null = null;
    refreshPluginManifestImpl = (): Promise<void> => {
      if (ac.signal.aborted || isClientOffline()) return Promise.resolve();
      const seq = ++manifestRefreshSeq;
      const run = (async (): Promise<void> => {
        try {
          const mf = await backend.fetchPluginManifest();
          if (ac.signal.aborted) return;
          if (seq !== manifestRefreshSeq) {
            if (manifestRefreshLatest) await manifestRefreshLatest;
            return;
          }
          if (mf.ok === false) return;
          const rotated = applyLoadedManifest(mf, false);
          syncCssRecoveryManifest(mf, rotated);
          manifestAppliedSeq = seq;
          latestRefreshedManifest = mf;
          void persistPluginManifest(mf, true);
          latestManifestOk = true;
          const loadRes = await loadAndRegisterEntries(mf.enabled, mf.disabled, undefined, rotated);
          syncCssRecoveryManifest(mf);
          if (!ac.signal.aborted) {
            activePluginsSettled.value = true;
            if (loadRes.deferredCount > 0) scheduleDeferredSiblings(mf.enabled, disabledPlugins.peek());
            else {
              maybeFinalizeAllPluginsSettled();
              pluginsSettled.value = true;
            }
          }
        } finally {
          if (seq === manifestRefreshSeq) manifestRefreshLatest = null;
        }
      })();
      if (seq === manifestRefreshSeq) manifestRefreshLatest = run;
      return run;
    };
    reconcileManifestRef = async (): Promise<void> => {
      try {
        await refreshPluginManifestImpl();
      } catch {
        // Keep last applied manifest on transient refresh failure.
      }
    };

    const collectPrecacheAssets = (mf: WorkbenchPluginManifest): string[] => [
      ...new Set([
        ...(mf.uiAssets ?? []),
        ...mf.enabled.flatMap((e) => isFirstPartyPluginEntry(e) ? (e.assetUrls ?? []) : filterSandboxedPrecacheUrls(e, e.assetUrls, basePath)),
      ]),
    ];
    let missReloading = false;
    const handleSwVersionMiss = (miss: SwVersionMiss): void => {
      if (missReloading || !liveSync || !win || signedOut || ac.signal.aborted || authRequiredSig.peek() || isClientOffline() || options.url) return;
      const mv = miss.uiVersion.trim();
      const url = mv && (!loadedUiBuildId || mv === loadedUiBuildId) ? versionMissGuard.claim(mv, win.location?.href ?? '/') : null;
      if (!url) return;
      missReloading = true;
      omniboxRef?.flushActiveDraft();
      const tgt = miss.stagedVersion?.trim() || stagedSwVersion?.trim() || '';
      void (tgt && swHandle?.supported ? boundedWait(swHandle.activate(tgt).catch(() => false), 250, false) : (swHandle?.releaseClient(), Promise.resolve(false))).then(() => {
        if (signedOut || ac.signal.aborted || authRequiredSig.peek()) { missReloading = false; return; }
        lastReloadTriggered = true;
        try { win.location.replace(url); } catch { try { win.location.reload(); } catch { missReloading = false; } }
      });
    };
    const ensureSwAndPrecache = async (seed: WorkbenchPluginManifest | null, forceFetch = false): Promise<void> => {
      if (!liveSync || !win || signedOut || ac.signal.aborted || authRequiredSig.peek()) return;
      let preAppliedSeq = manifestAppliedSeq;
      if (isNativeZoneAOrigin(win.location?.origin)) {
        swShellState.value = { phase: 'skipped', uiVersion: null, reason: 'unsupported' };
        return;
      }
      const restoreOfflineSw = async (): Promise<boolean> => {
        if (!isClientOffline()) return false;
        const verPfx = `${instanceCachePrefix(instanceId)}ver:`;
        const keys = await win.caches?.keys().catch(() => []) ?? [];
        const hit = keys.find((k) => k === `${verPfx}${loadedUiBuildId}`) ?? keys.find((k) => k.startsWith(verPfx));
        if (hit && !ac.signal.aborted) swShellState.value = { phase: 'ready', uiVersion: hit.slice(verPfx.length) };
        return Boolean(hit);
      };
      const swImmutableOnly = readMetaContent(doc, 'imp-sw-immutable-only') === '1';
      if (!swHandle) {
        try {
          swHandle = await registerServiceWorker({
            scriptUrl: `${basePath}/sw.js`,
            scope: `${basePath}/`,
            instanceId,
            origin: win.location?.origin,
            hotReload: isHotReload,
            allowHotReload: true,
            immutableOnly: swImmutableOnly,
            authScope: principalHash,
            ...(loadedUiBuildId ? { uiVersion: loadedUiBuildId } : {}),
            serviceWorker: win.navigator?.serviceWorker ?? null,
            caches: win.caches ?? null,
            signal: ac.signal,
            onUpdateReady: (ver) => {
              const clean = ver.trim();
              if (!clean || isCurrentUiVersion(clean)) return;
              const outcome = hotReload.notifyStagedUpdate(clean);
              if (outcome === 'prompted' || outcome === 'dismissed') stagedSwVersion = clean;
            },
            onVersionMiss: handleSwVersionMiss,
            onAuthPurged: handleRemotePurge,
            onDeepLink: (msg) => { if (msg.route) applyDeepLinkRoute(msg.route); },
            onStagedDeltaReady: (info) => { if (info.storeId === storeId) drainSwStagedDelta(); },
          });
          if (!isNativeHost && swHandle.supported && !signedOut && !ac.signal.aborted) {
            if (lastSeq.peek() > 0 || dsBinding) syncSwPushContext();
            drainSwStagedDelta();
          }
        } catch {
          if (!(await restoreOfflineSw())) {
            swShellState.value = { phase: 'failed', uiVersion: swShellState.peek().uiVersion, reason: 'error' };
          }
          return;
        }
      }
      if (!swHandle.supported || signedOut || ac.signal.aborted) {
        if (!swHandle.supported) swShellState.value = { phase: 'skipped', uiVersion: null, reason: 'unsupported' };
        return;
      }
      let mf = !forceFetch && seed?.uiAssets?.length ? seed : null;
      if (!mf) {
        if (isClientOffline()) { await restoreOfflineSw(); return; }
        preAppliedSeq = manifestAppliedSeq;
        const fetched = await backend.fetchPluginManifest();
        if (signedOut || ac.signal.aborted || fetched.ok === false || !fetched.uiAssets?.length) return;
        mf = fetched;
      }
      const ver = mf.uiVersion || loadedUiBuildId;
      const shellUrl = swImmutableOnly ? null : (mf.shellUrl || `${basePath}/shell.html`);
      const assets = collectPrecacheAssets(mf);
      if (!assets.length) return;
      const isCurrent = ver === loadedUiBuildId;
      swShellState.value = { phase: 'warming', uiVersion: swShellState.peek().uiVersion };
      const ok = await swHandle.precache(ver, assets, shellUrl, isCurrent);
      if (ok && !signedOut && !ac.signal.aborted) {
        swShellState.value = { phase: 'ready', uiVersion: isCurrent ? ver : (swShellState.peek().uiVersion ?? ver) };
        if (!isCurrent || preAppliedSeq === manifestAppliedSeq) await persistPluginManifest(mf, isCurrent);
      } else if (!ok && !signedOut && !ac.signal.aborted) {
        swShellState.value = { phase: 'failed', uiVersion: swShellState.peek().uiVersion, reason: 'error' };
      }
    };
    triggerSwPrecache = (forceFetch = false) => ensureSwAndPrecache(null, forceFetch);

    const manifestPromise = inlinePluginManifest
      ? Promise.resolve(inlinePluginManifest)
      : backend.fetchPluginManifest().then(async (mf) => {
          if (mf.ok !== false || !offlineCache) return mf;
          const hit = (loadedUiBuildId && await offlineCache.getPage<unknown>(snapPageKey(`mvp_plugins:${loadedUiBuildId}`)).catch(() => null))
            || await offlineCache.getPage<unknown>(snapPageKey('mvp_plugins')).catch(() => null);
          const p = hit && isRecord(hit.payload) ? parseWorkbenchPluginManifest(hit.payload, client) : null;
          return p && (!initialBuildMeta || p.uiVersion === initialBuildMeta) && (!initialManifestMeta || p.assetManifestHash === initialManifestMeta) ? p : mf;
        });
    void manifestPromise
      .then(async (manifest) => {
        if (ac.signal.aborted) return;
        const mismatch = isStaticShell && (
          Boolean(initialBuildMeta && manifest.uiVersion && manifest.uiVersion !== initialBuildMeta)
          || Boolean(initialManifestMeta && manifest.assetManifestHash && manifest.assetManifestHash !== initialManifestMeta)
        );
        if (hasShellWarm && mismatch) { await iosWarmInit; await iosWarmer?.reportFailed('version_mismatch', loadedUiBuildId); return; }
        manifestLoadedForCss = true;
        syncCssRecoveryManifest(manifest);
        if (hasShellWarm && !isStaticShell && liveSync) {
          void platformAdapter.offline.getWarmPolicy().then(
            (pol) => {
              void persistPluginManifest(manifest, true, [pol.warmedUiVersion, manifest.uiVersion]);
              if (pol.warmedSchemaVersion !== null && knownSchemaVersion > pol.warmedSchemaVersion) void iosWarmer?.reportSchemaVersion(knownSchemaVersion);
            },
            () => persistPluginManifest(manifest, true),
          );
        } else void persistPluginManifest(manifest, true);
        latestManifestOk = manifest.ok !== false;
        applyLoadedManifest(manifest, manifest !== inlinePluginManifest);
        resolveManifestReady();
        const loadRes = await loadAndRegisterEntries(manifest.enabled, manifest.disabled, hadExplicitView ? (initialSearch.get('view') ?? '') : '');
        if (ac.signal.aborted) return;
        activePluginsSettled.value = true;
        const failedAny = loadRes.failedPrimary || loadRes.failedSecondary;
        if (!loadRes.deferredCount) {
          pluginsSettled.value = true;
          if (latestManifestOk && !failedAny && !anyPluginFailed) state.setActionsSettled(true);
        } else scheduleDeferredSiblings(manifest.enabled, disabledPlugins.peek());
        if (iosWarmInit) await iosWarmInit;
        if (iosWarmer || nativeBridge) {
          await state.ready.catch(() => undefined);
          if (ac.signal.aborted) return;
          const fail = hasShellWarm
            ? (isStaticShell && !bootSession && !latestManifestOk ? 'no_session'
              : mismatch ? 'version_mismatch'
              : isStaticShell && (!latestManifestOk || loadRes.failedPrimary) ? 'missing_asset'
              : null)
            : null;
          if (fail) await iosWarmer?.reportFailed(fail, loadedUiBuildId);
          else {
            if (hasShellWarm) {
              await iosWarmer?.reportReady(loadedUiBuildId);
              if (failedAny) void iosWarmer?.reportNeedsRewarm('missing_asset');
            }
            nativeBridge?.markReady();
          }
        }
        if (liveSync && win && !ac.signal.aborted) {
          const schedule = (): void => {
            void ensureSwAndPrecache(latestRefreshedManifest ?? manifest, false);
            iosWarmer?.schedule({
              reason: 'idle',
              manifest,
              hintUiVersion: manifest.uiVersion || loadedUiBuildId,
            });
          };
          frameQueue.schedule('P2', schedule, { key: 'wb:sw-precache', signal: ac.signal });
        }
      })
      .catch((e: unknown) => {
        if (ac.signal.aborted) return;
        pushError(`plugins: ${errStr(e)}`);
        if (hasShellWarm && isStaticShell) void Promise.resolve(iosWarmInit).then(() => iosWarmer?.reportFailed('boot_error', loadedUiBuildId));
        else if (iosWarmInit || nativeBridge) void Promise.resolve(iosWarmInit).then(() => nativeBridge?.markReady());
      })
      .finally(() => {
        if (ac.signal.aborted) { resolveManifestReady(); return; }
        manifestLoadedForCss = manifestHydrated.value = activePluginsSettled.value = true;
        resolveManifestReady();
        if (!cssRecovery.hasUnloadedCriticalStyles()) releaseCssBootHold();
        if (win && cssRecovery.hasUnloadedStyles()) void cssRecovery.recover({ refreshManifest: true });
        if (!cancelDeferredSiblings && !pluginInflight.size) pluginsSettled.value = true;
      });
  } else {
    queueMicrotask(() => { if (!ac.signal.aborted) state.setActionsSettled(true); });
    if (typeof options.backend?.fetchAttachmentSources === 'function') void refreshAttachmentSources();
    if (iosWarmInit || iosWarmer || nativeBridge) {
      void Promise.all([state.ready.catch(() => undefined), iosWarmInit]).then(async () => {
        if (ac.signal.aborted) return;
        if (hasShellWarm) await iosWarmer?.reportReady(loadedUiBuildId);
        nativeBridge?.markReady();
      });
    }
  }
  if (win && cssRecovery.hasUnloadedStyles()) void cssRecovery.recover();

  const hasCustomFetchApprovals = typeof options.backend?.fetchPendingApprovals === 'function';
  if (approvalsEnabled && !isClientOffline() && (!liveSync || hasCustomFetchApprovals)) {
    approvalsInitialRefreshSent = true;
    void approvals?.refresh();
  }

  if (options.connectEvents !== false && !liveSync) {
    let legacySseOpenedOnce = false;
    backend.subscribeEvents({
      onOpen: () => {
        if (forcedOffline) return;
        const isReconnect = legacySseOpenedOnce;
        legacySseOpenedOnce = true;
        sseLive = true;
        if (!edgeAuthPaused) pfAuth();
        syncPhase.value = 'live';
        emitTransportStatus?.('live');
        state.retryNow();
        triggerStylesheetRecovery(true);
        if (isReconnect || !approvalsInitialRefreshSent) {
          approvalsInitialRefreshSent = true;
          void approvals?.refresh();
        }
      },
      onError: () => {
        sseLive = false;
        const offline = forcedOffline || (win?.navigator && win.navigator.onLine === false);
        syncPhase.value = offline ? 'offline' : 'reconnecting';
        if (offline) emitTransportStatus?.('offline');
      },
      onEvent: (evt) => {
        if (typeof evt.seq === 'number' && evt.seq > lastSeq.peek()) {
          lastSeq.value = evt.seq;
        }
        if (
          evt.kind === 'config.updated' ||
          (typeof evt.kind === 'string' && evt.kind.startsWith('settings.')) ||
          evt.kind === 'resync'
        ) {
          const changed = Array.isArray(evt.payload?.['changed_paths'])
            ? evt.payload['changed_paths'].filter((x): x is string => typeof x === 'string')
            : [];
          if (changed.some((p) => p.startsWith('plugins.') || p.startsWith('providers'))) {
            invalidateProvidersCache(true);
          } else if (evt.kind === 'resync') {
            invalidateProvidersCache(false);
          }
          const ep = settingsScopeEpoch;
          void backend.settings.getSettings().then((snap) => {
            if (ac.signal.aborted || signedOut || ep !== settingsScopeEpoch || pendingSettingWrites > 0) return;
            latestSettingsValues = null;
            settingsCommitGen += 1;
            settingsHydratedLive = true;
            cacheSettingsSnapshot(snap);
            settingsSnapshot.value = snap;
            applySnapshot(snap, false, changed);
            void mountedSettings?.refreshRawIfOpen();
            void mountedSettings?.refreshDevices({
              reprobe: evt.kind === 'resync' || changed.includes('ui.device_auth'),
              silent: true,
            });
          }).catch((err: unknown) => { handleSettingsAuthError(err); });
          if (evt.kind === 'resync') {
            void hydrateBootstrap();
            void approvals?.refresh();
          }
          void refreshAttachmentSources();
        } else if (evt.kind === TOOL_ACCESS_REQUESTED_EVENT || evt.kind === TOOL_ACCESS_RESOLVED_EVENT) {
          approvals?.handleEvent(evt.kind, evt.target, evt.payload);
        } else if (typeof evt.kind === 'string' && UPDATE_SSE_SET.has(evt.kind)) {
          const ek = evt.kind;
          withUnifiedUpdates((u) => u.handleEvent(ek, evt.payload, evt.target));
        } else if (evt.kind === UI_CONSTRUCT_EVENT_KIND || evt.kind === UI_CONSTRUCT_SSE_EVENT) {
          constructHostRef?.handleEvent(evt.payload, {
            ...(typeof evt.seq === 'number' ? { seq: evt.seq } : {}),
            source: 'sse',
          });
        } else if (
          evt.kind === 'plugin_status' ||
          (typeof evt.kind === 'string' && (evt.kind.startsWith('plugin.') || evt.kind.startsWith('plugins.'))) ||
          ((evt.kind === 'table.put' || evt.kind === 'table.patch' || evt.kind === 'table.deleted') &&
            evt.payload?.['table'] === 'plugins')
        ) {
          const notStatusPulse = evt.kind !== 'plugin_status' && evt.kind !== 'plugin.status';
          invalidateProvidersCache(notStatusPulse);
          if (notStatusPulse) void refreshAttachmentSources();
          refreshSettingsVersionsRef?.();
          if (reconcileManifestRef) void reconcileManifestRef();
        } else if (
          evt.kind === 'quota.updated' ||
          evt.kind === 'usage.synced' ||
          evt.kind === 'quota.refresh.started' ||
          evt.kind === 'quota.refresh.failed'
        ) {
          emitStoreEventDetail({
            kind: evt.kind,
            seq: typeof evt.seq === 'number' ? evt.seq : lastSeq.peek(),
            ...(evt.payload ? { payload: evt.payload as JsonObject } : {}),
          });
        } else if (evt.kind === 'node.put' && isRecord(evt.payload)) {
          const id = typeof evt.payload['id'] === 'string' && evt.payload['id']
            ? evt.payload['id']
            : (typeof evt.target === 'string' ? evt.target : '');
          const tags = Array.isArray(evt.payload['tags'])
            ? evt.payload['tags'].filter((t): t is string => typeof t === 'string')
            : [];
          if (id && isRecord(evt.payload['body'])) {
            applyNodeToShellSignals({
              id,
              tags,
              body: evt.payload['body'],
              ...(typeof evt.payload['owner'] === 'string' ? { owner: evt.payload['owner'] } : {}),
              ...(typeof evt.payload['version'] === 'number' ? { version: evt.payload['version'] } : {}),
            });
          } else if (!explicitMentions.peek() && tags.includes('actor') && tags.includes('agent')) {
            void hydrateBootstrap();
          }
          if (id) {
            approvals?.handleNode({
              id,
              tags,
              ...(isRecord(evt.payload['body']) ? { body: evt.payload['body'] } : {}),
            });
            constructHostRef?.handleNode(
              {
                id,
                tags,
                ...(isRecord(evt.payload['body']) ? { body: evt.payload['body'] } : {}),
                ...(typeof evt.payload['version'] === 'number' ? { version: evt.payload['version'] } : {}),
                ...(typeof evt.payload['updated_at'] === 'number' ? { updated_at: evt.payload['updated_at'] } : {}),
              },
              { ...(typeof evt.seq === 'number' ? { seq: evt.seq } : {}), source: 'node' },
            );
            if (isUpdateNode(id, tags)) {
              const body = isRecord(evt.payload['body']) ? evt.payload['body'] : undefined;
              withUnifiedUpdates((u) => u.handleNode({ id, tags, ...(body ? { body } : {}) }));
            }
          }
        } else if ((evt.kind === 'node.tags_added' || evt.kind === 'node.tags_removed') && isRecord(evt.payload)) {
          const id = typeof evt.payload['id'] === 'string' ? evt.payload['id'] : '';
          const tags = Array.isArray(evt.payload['tags'])
            ? evt.payload['tags'].filter((t): t is string => typeof t === 'string')
            : [];
          const isAgent = tags.includes('actor') && tags.includes('agent');
          if (id && !isAgent && (agentMentionNodeIds.has(id) || id.startsWith('agent:'))) {
            removeAgentMention(id);
          }
          if (!explicitMentions.peek() && isAgent) {
            void hydrateBootstrap();
          }
          if (id) {
            approvals?.handleNode({ id, tags });
            if (!tags.includes(UI_CONSTRUCT_NODE_KIND)) {
              constructHostRef?.handleNodeDeleted(id);
            }
          }
        } else if (evt.kind === 'node.deleted') {
          const deletedId =
            typeof evt.payload?.['id'] === 'string' && evt.payload['id']
              ? evt.payload['id']
              : (typeof evt.target === 'string' ? evt.target : '');
          if (deletedId) {
            removeAgentMention(deletedId);
            notifyThreadRemoved(deletedId);
            approvals?.handleNodeDeleted(deletedId);
            constructHostRef?.handleNodeDeleted(deletedId);
            unifiedUpdates?.handleNodeDeleted(deletedId);
          }
        }
      },
    }, ac.signal);
  }

  return handle;
}
