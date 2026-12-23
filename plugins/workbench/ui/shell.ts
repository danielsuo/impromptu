// workbench.shell — Canonical Workbench shell (`/`, `specs/workbench.md` §§1–3.4, §6).
import { type ImpClient, createImpClient, getDefaultImpClient } from '@imp/core/client';
import { type CommandSpec, type Dispatcher, createDispatcher, mintClientOpId } from '@imp/core/dispatch';
import { type ConfirmSeal, createConfirmSeal } from '@imp/core/doors';
import { type DrivableRegistry, createDrivableRegistry } from '@imp/core/drivable';
import { getTopFocusLayer, hasOpenOverlay, isEditableElement, isElementInert } from '@imp/core/focus';
import { type IdbStorage, createIdbStorage, createLeaderLock, onCrossTabPurge } from '@imp/core/idb';
import {
  type KeyBinding,
  type KeyEngine,
  type KeyPlatform,
  type KeymapPresetId,
  canonicalizeChord,
  createKeyEngine,
  detectPlatform,
  formatChord,
} from '@imp/core/key';
import { type ViewportTier, resolveViewportTier } from '@imp/core/layout';
import type { EdgeItem, JsonObject, UiState } from '@imp/core/mount';
import { type PlatformAdapter, createPlatformAdapter, getPlatformAdapter } from '@imp/core/platform';
import { type ReadonlySignal, type Signal, batch, computed, effect, signal, untrack } from '@imp/core/reactive';
import {
  type JsonValue,
  type OutboxActionExecutor,
  type OutboxEntry,
  type StateController,
  type StateStorage,
  type SyncDeltaOp,
  type SyncTransport,
  type TableQuerySpec,
  type TableRowRecord,
  type TransportReadResult,
  createState,
} from '@imp/core/state';
import { LEGACY_SW_CACHE_PREFIX, type SwHandle, instanceCachePrefix, registerServiceWorker } from '@imp/core/sw';
import {
  type ReadResultFor,
  type StoreTransport,
  type SyncTransport as FrameSyncTransport,
  type TransportReadQuery,
  type TransportReadResult as FrameTransportReadResult,
  createStoreTransport,
} from '@imp/core/transports/store';
import { type WebMcpRegistry, createWebMcpRegistry } from '@imp/core/webmcp/registry';
import { type MountedWidget, type WidgetRegistry, createWidgetRegistry } from '@imp/core/widgets';
import {
  DENSITY_PRESETS,
  type DensityPreset,
  type ResolvedTheme,
  getResolvedTheme,
  listThemes,
  onThemeChange,
  setTheme,
  setUserPrefs,
} from '@imp/theme';
import { type ImpBadge, defineBadge } from '@imp/components/badge';
import { type ImpButton, defineButton } from '@imp/components/button';
import { type ImpConfirmGate, defineConfirmGate } from '@imp/components/confirm_gate';
import type { FeedScrollState } from '@imp/components/feed';
import type { FrameHostBridge } from '@imp/components/frame';
import { defineIcon } from '@imp/components/icon';
import { type ImpMarkdown, defineMarkdown } from '@imp/components/markdown';
import { isInHorizontalScroller } from '@imp/components/nav_stack';
import { installComposerFocusRestoreGuard, registerPageSearchHost, shouldSuppressAutoFocus } from '@imp/components/omnibox';
import type { OmniboxItem, OmniboxProvider } from '@imp/components/omnibox';
import { type ImpPane, definePane } from '@imp/components/pane';
import { type ImpScroll, defineScroll } from '@imp/components/scroll';
import { KB_INSET_THRESHOLD_PX } from '@imp/components/scroll_helpers';
import { type ImpShell, defineShell } from '@imp/components/shell';
import { type ImpSplit, defineSplit } from '@imp/components/split';
import { type ImpStateCard, defineStateCard } from '@imp/components/state_card';
import { toast } from '@imp/components/toast';

import {
  TOOL_ACCESS_REQUESTED_EVENT,
  TOOL_ACCESS_RESOLVED_EVENT,
  type ApprovalFetchResult,
  type ApprovalRespondInput,
  type ApprovalRespondOutcome,
  type WorkbenchApprovalsController,
  createWorkbenchApprovals,
  fetchPendingApprovalsHttp,
  respondApprovalHttp,
} from './approvals';
import { type MountedWorkbenchBottombar, mountWorkbenchBottombar } from './bottombar';
import {
  FEEDBACK_BUTTON_ID,
  type FeedbackSubmitOutcome,
  type FeedbackSubmitRequest,
  type WorkbenchFeedbackController,
  createWorkbenchFeedback,
  scrubSecrets,
} from './feedback';
import {
  type BlockKindDescriptor,
  type PluginTrustRing,
  type WorkbenchFrameHost,
  createWorkbenchFrameHost,
  filterSandboxedPrecacheUrls,
  isFirstPartyPluginEntry,
  isPluginSha16,
  isPluginTrustRing,
  isSandboxedPluginEntry,
  isValidPluginIdent,
  parsePluginBlocks,
  serializePluginBlocksForCache,
} from './frame_host';
import {
  type AttachmentPreviewLease,
  AttachmentSourceError,
  type AttachmentSourceItem,
  type AttachmentSourceListResult,
  type CommitReplyOutcome,
  DEFAULT_DRAFT_LIMIT,
  type DraftPersistence,
  type DraftStore,
  MAX_ATTACHMENT_BYTES,
  MAX_RECENT_ATTACHMENTS,
  MAX_SOURCE_ATTACHMENT_BYTES,
  type MentionCandidate,
  type MountedWorkbenchOmnibox,
  type OmniboxAttachment,
  type OmniboxAttachmentSource,
  type OmniboxRecentAttachment,
  RECENT_ATTACHMENTS_SNAP_KEY,
  type SlashAliasSpec,
  type WorkbenchAttachmentSourceContribution,
  type WorkbenchOmniboxTarget,
  type WorkbenchPageSearchMeta,
  type WorkbenchPageSearchScope,
  classifyAttachmentPreviewKind,
  createBlobUploadExecutor,
  createBrowserDraftPersistence,
  createDraftStore,
  createReplySendExecutor,
  createWorkbenchPageSearch,
  draftBlobPinRef,
  enqueueReplySend,
  extractMentions,
  formatThreadShortId,
  isRetryableUploadError,
  mergeAttachmentSources,
  mergeRecentAttachments,
  mountWorkbenchOmnibox,
  normalizeMentionCandidates,
  parseAttachmentSourceDescriptor,
  parseRecentAttachment,
  prepareStagedAttachmentsForSend,
  projectReplyOutbox,
  releaseDraftAttachmentPins,
  removeStagedDraftAttachment,
  resolveAgentMentionPrefill,
  stageDraftAttachment,
  targetKey as omniboxTargetKey,
} from './omnibox';
import {
  type MountedWorkbenchSettings,
  type RawSettingsResponse,
  type SettingDiagnostic,
  type SettingsPatchOp,
  type SettingsPatchOutcome,
  type SettingsSnapshot,
  type ShortcutOverrides,
  type WorkbenchSettingsApi,
  type WorkbenchSwShellState,
  applyLiveSnapshotEffects,
  attachThemeLogoSync,
  createHttpDeviceAuthApi,
  findSettingField,
  hasConfiguredFeedbackDestination,
  mountWorkbenchSettings,
  resolveFeedbackEnabled,
} from './settings';
import {
  AUTH_SESSION_CAPABILITY,
  SHELL_WARM_CAPABILITY,
  SWITCHER_CAPABILITY,
  type IosShellWarmer,
  type NativePlatformBridge,
  attachNativePlatformBridge,
  classifyNativeLinkClick,
  classifyWarmAssetUrl,
  createIosShellWarmer,
  createSingleFlightRefresh,
} from './ios_shell_warm';
import {
  ACTION_BLOB_UPLOAD,
  ACTION_FEEDBACK_SUBMIT,
  ACTION_REPLY_SEND,
  BLOB_ID_RE,
  OFFLINE_CACHE_SYMBOL,
  UNAVAILABLE_OFFLINE,
  type OfflineCache,
  computePrincipalHash,
  createOfflineCache,
  createWorkbenchIdbStateStorage,
  isFirstInstanceDb,
  makeOfflineOneWayError,
  normalizeInstanceId,
  parseRetryAfterMs,
  performInstanceSignOut,
  readBootSession,
  redactSettingsForCache,
  registerInstanceDb,
  snapPageKey,
  wbStorageKey,
  writeBootSession,
} from './offline_cache';
import {
  type BreadcrumbAction,
  type BreadcrumbBadgeAction,
  type BreadcrumbPopupKind,
  type BreadcrumbSegment,
  type ChromeRegion,
  type ChromeSlotContribution,
  type TopbarViewAction,
  type TopbarViewTabItem,
  type TopbarViewTabs,
  mountWorkbenchTopbar,
} from './topbar';

export type WorkbenchViewId = 'chat' | 'tasks' | 'flywheel' | 'quota' | 'agents' | 'settings';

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
  const rawAgent = typeof raw['agent_id'] === 'string' ? raw['agent_id'].trim() : '';
  const agentId = rawAgent.startsWith('agent:') ? rawAgent.slice(6).trim() : rawAgent;
  if (!agentId) return null;
  const pl = raw['payload'] && typeof raw['payload'] === 'object' && !Array.isArray(raw['payload'])
    ? (raw['payload'] as Record<string, unknown>)
    : {};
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
  readonly mentionBadge?: number;
  readonly badgeAction?: BreadcrumbBadgeAction;
  readonly mentionBadgeAction?: BreadcrumbBadgeAction;
  readonly patch?: Partial<WorkbenchParams>;
  readonly action?: BreadcrumbAction;
}

/** CustomEvent detail dispatched via `imp-workbench-breadcrumb` to resolve human-readable leaf titles. */
export interface WorkbenchDetailBreadcrumbEventDetail {
  readonly view: WorkbenchViewId;
  readonly keys?: readonly string[];
  readonly model?: string;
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

/** Document-level CustomEvent name emitted by `workbench.chat.mark_read` so mounted view widgets clear unread badges. */
export const WORKBENCH_MARK_READ_EVENT = 'imp-workbench-mark-read' as const;

/** CustomEvent detail dispatched via `imp-workbench-view-unread` to set or clear a view's unread count badge. */
export interface WorkbenchViewUnreadEventDetail {
  readonly view: WorkbenchViewId;
  readonly count: number | null;
  readonly mentions?: number | null;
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
  readonly channel: string;
  readonly thread: string;
  readonly task: string;
  readonly tab: string;
  readonly scope: string;
  readonly executor: string;
  readonly source: string;
  readonly window: string;
  readonly focus: string;
  readonly agent: string;
  readonly human: string;
  readonly pool: string;
  readonly model: string;
  readonly section: string;
  readonly status: string;
  readonly q: string;
  readonly filter: string;
  readonly modified: string;
}

export const WORKBENCH_VIEW_IDS: readonly WorkbenchViewId[] = Object.freeze(['chat', 'tasks', 'flywheel', 'agents', 'quota', 'settings']);

export const DEFAULT_WORKBENCH_PARAMS: WorkbenchParams = Object.freeze({
  view: 'chat',
  channel: '',
  thread: '',
  task: '',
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
  status: 'all',
  q: '',
  filter: '',
  modified: '',
});

/** Strict 3-shortcut built-in keymap (`specs/workbench.md` §2.5 & §6.2 #2). */
export const DEFAULT_FOCUS_OMNI_CHORD = 'Mod+Shift+p';
export const DEFAULT_FOCUS_OMNI_INPUT_CHORD = 'Mod+p';
export const DEFAULT_OPEN_FEEDBACK_CHORD = 'Mod+Shift+f';
export const BUILTIN_DEFAULT_CHORDS: readonly string[] = Object.freeze([
  DEFAULT_OPEN_FEEDBACK_CHORD,
  DEFAULT_FOCUS_OMNI_CHORD,
  DEFAULT_FOCUS_OMNI_INPUT_CHORD,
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

/** Domain-free plugin UI contribution contract consumed by parallel `W3` (`models`) and `W4` (`swarm`). */
export interface WorkbenchPluginContribution {
  readonly plugin: string;
  readonly widgets?: Readonly<Record<string, WorkbenchWidgetMount>>;
  readonly chrome?: readonly ChromeSlotContribution[];
  readonly commands?: readonly CommandSpec[];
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
  readonly requiresPlugin?: string;
  readonly icon?: string;
}

export interface WorkbenchPluginEntry {
  readonly name: string;
  readonly sha16?: string;
  readonly trust?: 'first-party' | 'sandboxed';
  readonly ring?: PluginTrustRing;
  readonly tainted?: boolean;
  readonly entryUrl?: string;
  readonly bootUrl?: string;
  readonly styleUrls?: readonly string[];
  readonly styleBundleUrl?: string;
  readonly assetUrls?: readonly string[];
  readonly omnibox?: WorkbenchPluginOmniboxConfig;
  readonly layouts?: readonly WorkbenchPluginLayoutDecl[];
  readonly blocks?: readonly BlockKindDescriptor[];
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
        // Enforce G1 (`specs/blocks.md` §6.1, `OD-5(A)`): fail closed on missing/mismatched
        // provenance and strip main-frame `entryUrl`, `bootUrl`, `styleUrls`, `styleBundleUrl`,
        // and `layouts` whenever `!isFirstPartyPluginEntry(...)`.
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
        if (!firstParty) {
          if (blocks.length === 0) return [];
          const effectiveTainted = tainted === true || ring === 'ring3b';
          const safeAssets = filterSandboxedPrecacheUrls(
            { name, ...(sha16 ? { sha16 } : {}), blocks },
            rawAssetUrls,
            client.baseUrl,
          );
          return [{
            name,
            ...(sha16 ? { sha16 } : {}),
            trust: 'sandboxed' as const,
            ring: ring!,
            ...(effectiveTainted ? { tainted: true } : {}),
            ...(safeAssets.length > 0 ? { assetUrls: safeAssets } : {}),
            blocks,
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
        if (!entryUrl && !bootUrl && blocks.length === 0) return [];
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
        const layouts: readonly WorkbenchPluginLayoutDecl[] | undefined = Array.isArray(p['layouts'])
          ? p['layouts'].filter(isRecord).flatMap((l) => {
              const id = typeof l['id'] === 'string' ? l['id'].trim() : '';
              if (!id) return [];
              const title = typeof l['title'] === 'string' && l['title'].trim() ? l['title'].trim() : undefined;
              const description = typeof l['description'] === 'string' && l['description'].trim() ? l['description'].trim() : undefined;
              const command = typeof l['command'] === 'string' && l['command'].trim() ? l['command'].trim() : undefined;
              const args = isRecord(l['args']) ? { ...l['args'] } : undefined;
              const requiresPlugin = typeof l['requiresPlugin'] === 'string' && l['requiresPlugin'].trim() ? l['requiresPlugin'].trim() : undefined;
              const icon = typeof l['icon'] === 'string' && l['icon'].trim() ? l['icon'].trim() : undefined;
              return [{
                id,
                ...(title ? { title } : {}),
                ...(description ? { description } : {}),
                ...(command ? { command } : {}),
                ...(args ? { args } : {}),
                ...(requiresPlugin ? { requiresPlugin } : {}),
                ...(icon ? { icon } : {}),
              }];
            })
          : undefined;
        return [{
          name,
          ...(sha16 ? { sha16 } : {}),
          trust: 'first-party' as const,
          ring: ring!,
          ...(entryUrl ? { entryUrl } : {}),
          ...(bootUrl ? { bootUrl } : {}),
          styleUrls,
          ...(styleBundleUrl ? { styleBundleUrl } : {}),
          ...(rawAssetUrls ? { assetUrls: rawAssetUrls } : {}),
          ...(omnibox ? { omnibox } : {}),
          ...(layouts?.length ? { layouts } : {}),
          ...(blocks.length > 0 ? { blocks } : {}),
        }];
      })
    : [];
  const disabled = Array.isArray(json['disabled'])
    ? json['disabled'].filter((x): x is string => typeof x === 'string')
    : [];
  const userName = typeof json['user_name'] === 'string' && json['user_name'].trim()
    ? json['user_name'].trim()
    : (isRecord(json['viewer']) && typeof json['viewer']['user_name'] === 'string'
      ? json['viewer']['user_name'].trim()
      : undefined);
  const attachmentSources: readonly OmniboxAttachmentSource[] | undefined = Array.isArray(json['attachmentSources'])
    ? Object.freeze(
        json['attachmentSources'].flatMap((raw) => {
          const parsed = parseAttachmentSourceDescriptor(raw);
          return parsed ? [parsed] : [];
        }),
      )
    : undefined;
  const uiVersion = typeof json['ui_version'] === 'string' && json['ui_version'].trim()
    ? json['ui_version'].trim()
    : undefined;
  const assetManifestHash = typeof json['asset_manifest_hash'] === 'string' && json['asset_manifest_hash'].trim()
    ? json['asset_manifest_hash'].trim()
    : undefined;
  const shellUrl = typeof json['shell_url'] === 'string' && json['shell_url'].trim()
    ? json['shell_url'].trim()
    : undefined;
  const uiAssets = strArr(json['ui_assets']);
  const authRequired = typeof json['auth_required'] === 'boolean' ? json['auth_required'] : undefined;
  return {
    enabled,
    disabled,
    ...(attachmentSources !== undefined ? { attachmentSources } : {}),
    ...(userName ? { userName } : {}),
    ...(uiVersion ? { uiVersion } : {}),
    ...(assetManifestHash ? { assetManifestHash } : {}),
    ...(shellUrl ? { shellUrl } : {}),
    ...(uiAssets ? { uiAssets } : {}),
    ...(authRequired !== undefined ? { authRequired } : {}),
  };
}

export function serializePluginManifestForCache(mf: WorkbenchPluginManifest, basePath = ''): JsonValue {
  return {
    enabled: mf.enabled.flatMap((e) => {
      const firstParty = isFirstPartyPluginEntry(e);
      const sandboxed = !firstParty && isSandboxedPluginEntry(e);
      if (!firstParty && !sandboxed) return [];
      return [{
        name: e.name,
        ...(e.sha16 ? { sha16: e.sha16 } : {}),
        trust: e.trust!,
        ring: e.ring!,
        ...(!firstParty && (e.tainted || e.ring === 'ring3b') ? { tainted: true } : {}),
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
        ...(firstParty && e.layouts ? { layouts: e.layouts } : {}),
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
  readonly uiVersion?: string;
  readonly assetManifestHash?: string;
  readonly shellUrl?: string;
  readonly uiAssets?: readonly string[];
  readonly authRequired?: boolean;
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
  readonly builtinChords: readonly string[];
  readonly userChords: readonly string[];
  readonly allChords: readonly string[];
  readonly needsSingleKeyPrefix: boolean;
  readonly registrations: readonly KeyBinding[];
}

function chordHasPrimaryMod(canonChord: string): boolean {
  const firstStroke = canonChord.split(' ')[0] ?? '';
  return /(?:^|\+)(?:Mod|Ctrl|Meta|Alt)\+/.test(firstStroke);
}

/**
 * Resolves the active v2 Workbench keymap from optional user `ShortcutOverrides`.
 * With empty overrides, binds strictly `Mod+Shift+f`, `Mod+Shift+p`, and `Mod+p` (`preset: 'minimal'`).
 */
export function resolveWorkbenchKeymap(overrides?: ShortcutOverrides): ResolvedWorkbenchKeymap {
  const preset: KeymapPresetId = overrides?.preset ?? 'minimal';
  const resolveBuiltin = (raw: string | undefined, def: string): string => {
    if (raw === undefined) return def;
    if (raw === '') return '';
    return canonicalizeChord(raw) ?? def;
  };
  let nextOmni = resolveBuiltin(overrides?.focusOmni, DEFAULT_FOCUS_OMNI_CHORD);
  let nextOmniInput = DEFAULT_FOCUS_OMNI_INPUT_CHORD;
  let nextFb = resolveBuiltin(overrides?.openFeedback, DEFAULT_OPEN_FEEDBACK_CHORD);
  const custom: Record<string, string> = Object.create(null) as Record<string, string>;
  for (const [cmd, raw] of Object.entries(overrides?.bindings ?? {})) {
    const trimmed = raw.trim();
    if (cmd === 'workbench.omnibox.focus') {
      nextOmni = trimmed === '' ? '' : (canonicalizeChord(trimmed) ?? nextOmni);
    } else if (cmd === 'omnibox.focus') {
      nextOmniInput = trimmed === '' ? '' : (canonicalizeChord(trimmed) ?? nextOmniInput);
    } else if (cmd === 'workbench.feedback.open') {
      nextFb = trimmed === '' ? '' : (canonicalizeChord(trimmed) ?? nextFb);
    } else if (trimmed !== '') {
      const canon = canonicalizeChord(trimmed);
      if (canon) custom[cmd] = canon;
    }
  }

  const regs: KeyBinding[] = [];
  const builtins: string[] = [];
  const users: string[] = [];
  let needsSingleKeyPrefix = preset !== 'minimal';

  const pushUserBinding = (chord: string, command: string): void => {
    const hasMod = chordHasPrimaryMod(chord);
    if (!hasMod) needsSingleKeyPrefix = true;
    users.push(chord);
    regs.push({
      chord,
      command,
      layer: 'user',
      ...(hasMod ? {} : { when: '!focus.editable && !focus.capture' }),
    });
  };

  for (const [next, def, cmd] of [
    [nextOmni, DEFAULT_FOCUS_OMNI_CHORD, 'workbench.omnibox.focus'],
    [nextOmniInput, DEFAULT_FOCUS_OMNI_INPUT_CHORD, 'omnibox.focus'],
    [nextFb, DEFAULT_OPEN_FEEDBACK_CHORD, 'workbench.feedback.open'],
  ] as const) {
    if (next !== def) {
      regs.push({ chord: def, command: null, layer: 'user' });
      if (next) pushUserBinding(next, cmd);
    } else {
      builtins.push(def);
      regs.push({ chord: def, command: cmd, layer: 'plugin' });
    }
  }

  for (const [cmdId, canon] of Object.entries(custom)) {
    pushUserBinding(canon, cmdId);
  }

  const builtinChords = Object.freeze([...new Set(builtins)].sort());
  const userChords = Object.freeze([...new Set(users)].sort());
  const allChords = Object.freeze([...new Set([...builtinChords, ...userChords])].sort());
  return Object.freeze({
    preset,
    focusOmniChord: nextOmni,
    focusOmniInputChord: nextOmniInput,
    openFeedbackChord: nextFb,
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
  }): Promise<CommitReplyOutcome>;
  uploadBlob(file: File, signal?: AbortSignal): Promise<OmniboxAttachment>;
  fetchRecentAttachments?(opts?: { readonly limit?: number; readonly signal?: AbortSignal }): Promise<readonly OmniboxRecentAttachment[]>;
  checkBlobExists?(blobId: string, signal?: AbortSignal): Promise<boolean>;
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
  submitFeedback(req: FeedbackSubmitRequest): Promise<FeedbackSubmitOutcome>;
  fetchBootstrap(opts?: { readonly includeMessages?: boolean; readonly viewerUserName?: string }): Promise<{
    readonly uiVersion?: string;
    readonly lastSeq?: number;
    readonly mentions: readonly MentionCandidate[];
    readonly messages: readonly FeedMessageItem[];
    readonly hasMoreMessages?: boolean;
  }>;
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
  refreshModels(): Promise<boolean | ModelsRefreshEnqueueResult>;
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

export interface ModelsRefreshEnqueueResult {
  readonly ok: boolean;
  readonly seq?: number;
  readonly error?: string;
}

export interface ModelsRefreshCommandResult {
  readonly ok: true;
  readonly status: 'updated' | 'partial' | 'no_collector';
  readonly updated: boolean;
  readonly warnings?: readonly string[];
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
  readonly initialPlugins?: readonly WorkbenchPluginContribution[];
  readonly initialMentions?: readonly MentionCandidate[];
}

export interface WorkbenchInspectSnapshot {
  readonly view: WorkbenchViewId;
  readonly thread: string;
  readonly target: WorkbenchOmniboxTarget;
  readonly canGoBack: boolean;
  readonly builtinBindings: readonly string[];
  readonly userBindings: Readonly<Record<string, string>>;
  readonly pendingOutbox: number;
  readonly pendingRestartKeys: readonly string[];
  readonly disabledPlugins: readonly string[];
  readonly drivables: ReturnType<DrivableRegistry['enumerate']>;
}

export interface WorkbenchHandle {
  readonly client: ImpClient;
  readonly platformAdapter: PlatformAdapter;
  readonly shell: ImpShell;
  readonly params: ReadonlySignal<WorkbenchParams>;
  readonly view: ReadonlySignal<WorkbenchViewId>;
  readonly thread: ReadonlySignal<string>;
  readonly canGoBack: ReadonlySignal<boolean>;
  readonly viewportMode: ReadonlySignal<ViewportTier>;
  readonly keyboardOpen: ReadonlySignal<boolean>;
  readonly dispatcher: Dispatcher;
  readonly keyEngine: KeyEngine;
  readonly drivables: DrivableRegistry;
  readonly webmcp: WebMcpRegistry;
  readonly widgets: WidgetRegistry;
  readonly frameBridge: FrameHostBridge;
  readonly state: StateController;
  readonly bottombar: MountedWorkbenchBottombar;
  readonly omnibox: MountedWorkbenchOmnibox;
  readonly drafts: DraftStore;
  readonly feedback: WorkbenchFeedbackController;
  readonly settingsSnapshot: Signal<SettingsSnapshot | null>;
  readonly disabledPlugins: ReadonlySignal<readonly string[]>;
  readonly attachmentSources: ReadonlySignal<readonly OmniboxAttachmentSource[]>;
  refreshAttachmentSources(): Promise<void>;
  refreshPluginManifest(): Promise<void>;
  setParams(patch: Partial<WorkbenchParams>, opts?: { readonly history?: 'push' | 'replace' }): void;
  navigateView(view: WorkbenchViewId, extra?: Partial<WorkbenchParams>): void;
  goBack(): boolean;
  openThread(threadId: string, opts?: { readonly focusOmnibox?: boolean }): void;
  closeThread(): boolean;
  notifyThreadRemoved(threadId: string): void;
  registerWidget(widgetId: string, mount: WorkbenchWidgetMount): () => void;
  registerChromeSlot(slot: ChromeSlotContribution): () => void;
  registerPlugin(contribution: WorkbenchPluginContribution): () => void;
  setMentionCandidates(candidates: readonly MentionCandidate[]): void;
  activeBindings(layer?: 'builtin' | 'user' | 'all'): readonly string[];
  applyShortcutOverrides(overrides: ShortcutOverrides): void;
  setOnline(online: boolean): void;
  readonly offlineCache: OfflineCache | null;
  hydrateSettings(): Promise<SettingsSnapshot | null>;
  signOut(opts?: { readonly disconnect?: boolean; readonly navigate?: boolean }): Promise<void>;
  inspect(): WorkbenchInspectSnapshot;
  destroy(): void;
}

function isRecord(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null && !Array.isArray(v);
}

function toAttachmentSourceError(status: number, obj: Record<string, unknown>, fallback: string): AttachmentSourceError {
  const message = typeof obj['error'] === 'string' && obj['error'].trim() ? obj['error'].trim() : fallback;
  const code = typeof obj['code'] === 'string' && obj['code'].trim() ? obj['code'].trim() : undefined;
  const reason = typeof obj['reason'] === 'string' && obj['reason'].trim() ? obj['reason'].trim() : undefined;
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

export function isWorkbenchViewId(raw: string): raw is WorkbenchViewId {
  return raw === 'chat' || raw === 'tasks' || raw === 'flywheel' || raw === 'quota' || raw === 'agents' || raw === 'settings';
}

function formatAgentCrumbLabel(raw: string): string {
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

function parseBreadcrumbBadgeAction(raw: unknown): BreadcrumbBadgeAction | undefined {
  if (!isRecord(raw) || typeof raw['onActivate'] !== 'function') return undefined;
  const pressed = typeof raw['pressed'] === 'boolean' ? raw['pressed'] : undefined;
  const str = (k: string): string | undefined => {
    const v = raw[k];
    return typeof v === 'string' && v.trim() ? v.trim() : undefined;
  };
  const ariaLabel = str('ariaLabel');
  const title = str('title');
  const focusKey = str('focusKey');
  return Object.freeze({
    onActivate: raw['onActivate'] as (trigger: HTMLButtonElement) => void,
    ...(pressed !== undefined ? { pressed } : {}),
    ...(ariaLabel !== undefined ? { ariaLabel } : {}),
    ...(title !== undefined ? { title } : {}),
    ...(focusKey !== undefined ? { focusKey } : {}),
  });
}

function sameBadgeAction(a: BreadcrumbBadgeAction | undefined, b: BreadcrumbBadgeAction | undefined): boolean {
  if (!a || !b) return a === b;
  return a.onActivate === b.onActivate
    && a.pressed === b.pressed
    && a.ariaLabel === b.ariaLabel
    && a.title === b.title
    && a.focusKey === b.focusKey;
}

/** Validates and normalizes an untrusted `imp-workbench-view-action` `action` payload at the shell boundary. */
export function parseWorkbenchViewAction(raw: unknown): BreadcrumbAction | null {
  if (!isRecord(raw) || typeof raw['onActivate'] !== 'function') return null;
  const rawPopup = raw['hasPopup'];
  const hasPopup: BreadcrumbPopupKind | undefined =
    rawPopup === 'dialog' || rawPopup === 'menu' || rawPopup === 'listbox' ? rawPopup : undefined;
  const expanded = typeof raw['expanded'] === 'boolean' ? raw['expanded'] : undefined;
  const pressed = typeof raw['pressed'] === 'boolean' ? raw['pressed'] : undefined;
  const str = (k: string): string | undefined => {
    const v = raw[k];
    return typeof v === 'string' && v.trim() ? v.trim() : undefined;
  };
  const controls = str('controls');
  const ariaLabel = str('ariaLabel');
  const title = str('title');
  const focusKey = str('focusKey');
  const indicator = typeof raw['indicator'] === 'boolean' ? raw['indicator'] : undefined;
  const rawCount = raw['indicatorCount'];
  const indicatorCount = typeof rawCount === 'number' && Number.isFinite(rawCount) && rawCount >= 0
    ? Math.floor(rawCount)
    : undefined;
  const rawIndMentions = raw['indicatorMentions'];
  const parsedIndMentions = typeof rawIndMentions === 'number' && Number.isFinite(rawIndMentions) && rawIndMentions >= 1
    ? Math.floor(rawIndMentions)
    : undefined;
  const clampedIndMentions = parsedIndMentions !== undefined && indicatorCount !== undefined
    ? Math.min(parsedIndMentions, indicatorCount)
    : parsedIndMentions;
  const indicatorMentions = clampedIndMentions && clampedIndMentions >= 1 ? clampedIndMentions : undefined;
  const rawBadge = raw['badgeCount'];
  const badgeCount = typeof rawBadge === 'number' && Number.isFinite(rawBadge) && rawBadge >= 1
    ? Math.floor(rawBadge)
    : undefined;
  const rawMentionBadge = raw['mentionBadgeCount'];
  const mentionBadgeCount = badgeCount !== undefined
    && typeof rawMentionBadge === 'number'
    && Number.isFinite(rawMentionBadge)
    && rawMentionBadge >= 1
    ? Math.min(badgeCount, Math.floor(rawMentionBadge))
    : undefined;
  const badgeAction = parseBreadcrumbBadgeAction(raw['badgeAction']);
  const mentionBadgeAction = parseBreadcrumbBadgeAction(raw['mentionBadgeAction']);
  const onTriggerChange = typeof raw['onTriggerChange'] === 'function'
    ? (raw['onTriggerChange'] as (trigger: HTMLButtonElement | null) => void)
    : undefined;
  return Object.freeze({
    onActivate: raw['onActivate'] as (trigger: HTMLButtonElement) => void,
    ...(hasPopup !== undefined ? { hasPopup } : {}),
    ...(expanded !== undefined ? { expanded } : {}),
    ...(pressed !== undefined ? { pressed } : {}),
    ...(controls !== undefined ? { controls } : {}),
    ...(ariaLabel !== undefined ? { ariaLabel } : {}),
    ...(title !== undefined ? { title } : {}),
    ...(indicator !== undefined ? { indicator } : {}),
    ...(indicatorCount !== undefined ? { indicatorCount } : {}),
    ...(indicatorMentions !== undefined ? { indicatorMentions } : {}),
    ...(badgeCount !== undefined ? { badgeCount } : {}),
    ...(mentionBadgeCount !== undefined ? { mentionBadgeCount } : {}),
    ...(badgeAction !== undefined ? { badgeAction } : {}),
    ...(mentionBadgeAction !== undefined ? { mentionBadgeAction } : {}),
    ...(focusKey !== undefined ? { focusKey } : {}),
    ...(onTriggerChange !== undefined ? { onTriggerChange } : {}),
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
    && a.mentionBadgeCount === b.mentionBadgeCount
    && sameBadgeAction(a.badgeAction, b.badgeAction)
    && sameBadgeAction(a.mentionBadgeAction, b.mentionBadgeAction)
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
      const str = (k: string): string | undefined => {
        const v = item[k];
        return typeof v === 'string' && v.trim() ? v.trim() : undefined;
      };
      const id = str('id');
      const icon = str('icon');
      const ariaLabel = str('ariaLabel');
      if (!id || !icon || !ariaLabel || seen.has(id)) continue;
      seen.add(id);
      const rawPopup = item['hasPopup'];
      const hasPopup: BreadcrumbPopupKind | undefined =
        rawPopup === 'dialog' || rawPopup === 'menu' || rawPopup === 'listbox' ? rawPopup : undefined;
      const title = str('title');
      const action = str('action');
      const part = str('part');
      const controls = str('controls');
      const disabled = typeof item['disabled'] === 'boolean' ? item['disabled'] : undefined;
      const loading = typeof item['loading'] === 'boolean' ? item['loading'] : undefined;
      const active = typeof item['active'] === 'boolean' ? item['active'] : undefined;
      const pressed = typeof item['pressed'] === 'boolean' ? item['pressed'] : undefined;
      const expanded = typeof item['expanded'] === 'boolean' ? item['expanded'] : undefined;
      const indicator = typeof item['indicator'] === 'boolean' ? item['indicator'] : undefined;
      const onTriggerChange = typeof item['onTriggerChange'] === 'function'
        ? (item['onTriggerChange'] as (trigger: HTMLButtonElement | null) => void)
        : undefined;
      actions.push(Object.freeze({
        id,
        icon,
        ariaLabel,
        onActivate: item['onActivate'] as (trigger: HTMLButtonElement) => void,
        ...(title !== undefined ? { title } : {}),
        ...(action !== undefined ? { action } : {}),
        ...(part !== undefined ? { part } : {}),
        ...(disabled !== undefined ? { disabled } : {}),
        ...(loading !== undefined ? { loading } : {}),
        ...(active !== undefined ? { active } : {}),
        ...(pressed !== undefined ? { pressed } : {}),
        ...(hasPopup !== undefined ? { hasPopup } : {}),
        ...(expanded !== undefined ? { expanded } : {}),
        ...(controls !== undefined ? { controls } : {}),
        ...(indicator !== undefined ? { indicator } : {}),
        ...(onTriggerChange !== undefined ? { onTriggerChange } : {}),
      }));
    }
  }

  let tabs: TopbarViewTabs | null = null;
  const rawTabs = raw['tabs'];
  if (rawTabs !== undefined && rawTabs !== null) {
    if (!isRecord(rawTabs) || typeof rawTabs['onChange'] !== 'function' || !Array.isArray(rawTabs['items'])) {
      return null;
    }
    const ariaLabel = typeof rawTabs['ariaLabel'] === 'string' && rawTabs['ariaLabel'].trim()
      ? rawTabs['ariaLabel'].trim()
      : 'View sections';
    const value = typeof rawTabs['value'] === 'string' ? rawTabs['value'] : '';
    const items: TopbarViewTabItem[] = [];
    const seenTabs = new Set<string>();
    for (const t of rawTabs['items']) {
      if (!isRecord(t)) continue;
      const id = typeof t['id'] === 'string' && t['id'].trim() ? t['id'].trim() : '';
      const label = typeof t['label'] === 'string' && t['label'].trim() ? t['label'].trim() : '';
      if (!id || !label || seenTabs.has(id)) continue;
      seenTabs.add(id);
      const count = typeof t['count'] === 'string' && t['count'].trim() ? t['count'].trim() : undefined;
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

const PAGE_SEARCH_META: Readonly<Record<WorkbenchViewId, WorkbenchPageSearchMeta>> = Object.freeze({
  chat: Object.freeze({ view: 'chat', label: 'Chat', placeholder: 'Search messages on this page\u2026', icon: 'message-circle' }),
  tasks: Object.freeze({ view: 'tasks', label: 'Tasks', placeholder: 'Search tasks on this page\u2026', icon: 'check-square' }),
  flywheel: Object.freeze({ view: 'flywheel', label: 'Flywheel', placeholder: 'Search Flywheel\u2026', icon: 'pinwheel' }),
  agents: Object.freeze({ view: 'agents', label: 'Agents', placeholder: 'Search agents on this page\u2026', icon: 'bot' }),
  quota: Object.freeze({ view: 'quota', label: 'Quota', placeholder: 'Search quota on this page\u2026', icon: 'gauge' }),
  settings: Object.freeze({ view: 'settings', label: 'Settings', placeholder: 'Search settings, keys, values\u2026', icon: 'settings' }),
});

/** Action id shared by the mobile topbar and desktop/drawer pane-header thread search triggers. */
export const THREAD_PAGE_SEARCH_ACTION_ID = 'search-thread' as const;

const THREAD_PAGE_SEARCH_META: WorkbenchPageSearchMeta = Object.freeze({
  view: 'thread',
  label: 'Thread',
  placeholder: 'Search this thread\u2026',
  icon: 'message-circle',
});

/** Resolves whether Chat's omnibox `?` page search targets the open thread pane or the channel feed. */
export function resolveChatPageSearchScope(opts: {
  readonly thread: string;
  readonly viewportWidth: number;
  readonly threadHidden?: boolean;
  readonly threadFocused?: boolean;
  readonly threadTargeted?: boolean;
}): 'thread' | 'feed' {
  if (opts.thread.length === 0 || opts.threadHidden) return 'feed';
  return opts.viewportWidth < MOBILE_BREAKPOINT_PX || opts.threadFocused || opts.threadTargeted
    ? 'thread'
    : 'feed';
}

/** Strips dedicated topbar `icon: 'search'` actions (unified under omnibox `?`) while preserving all other actions. */
export function stripSearchViewActions(
  actions: readonly TopbarViewAction[],
): readonly TopbarViewAction[] {
  if (actions.length === 0 || !actions.some((a) => a.icon === 'search')) return actions;
  return Object.freeze(actions.filter((act) => act.icon !== 'search'));
}

/** Pure breadcrumb resolver for `#pane-topbar` across list and detail routes. */
export function buildWorkbenchBreadcrumbs(
  p: WorkbenchParams,
  overrides: Readonly<Partial<Record<WorkbenchViewId, WorkbenchDetailBreadcrumbEventDetail>>>,
  settingsSnap: SettingsSnapshot | null,
  actions: {
    readonly onPopDetail: (view: WorkbenchViewId) => void;
    readonly onPatchParams: (patch: Partial<WorkbenchParams>) => void;
  },
  viewActions?: Readonly<Partial<Record<WorkbenchViewId, BreadcrumbAction>>>,
): readonly BreadcrumbSegment[] {
  const rootAction = viewActions?.[p.view];
  const makeRoot = (label: string, fallbackActivate?: () => void): BreadcrumbSegment => {
    if (rootAction) return { label, action: rootAction };
    return fallbackActivate ? { label, onActivate: fallbackActivate } : { label };
  };
  const matchOverride = (
    v: WorkbenchViewId,
    routeKeys: readonly string[],
    modelKey = '',
  ): readonly WorkbenchDetailBreadcrumbSegment[] | null => {
    const ov = overrides[v];
    if (!ov || ov.segments.length === 0) return null;
    if (ov.keys && ov.keys.length > 0 && routeKeys.length > 0) {
      const ovKeys = new Set(ov.keys.map((k) => k.trim().toLowerCase()).filter(Boolean));
      const matched = routeKeys.some((rk) => ovKeys.has(rk.trim().toLowerCase()));
      if (!matched) return null;
    }
    if (modelKey && ov.model !== undefined && ov.model.trim().toLowerCase() !== modelKey.trim().toLowerCase()) {
      return null;
    }
    return ov.segments;
  };

  const mapTail = (segs: readonly WorkbenchDetailBreadcrumbSegment[]): readonly BreadcrumbSegment[] =>
    segs.map((seg, idx) => {
      const badge = typeof seg.badge === 'number' && Number.isFinite(seg.badge) && seg.badge >= 1 ? Math.floor(seg.badge) : undefined;
      const rawM = typeof seg.mentionBadge === 'number' && Number.isFinite(seg.mentionBadge) && seg.mentionBadge >= 1
        ? Math.floor(seg.mentionBadge)
        : undefined;
      const mentionBadge = rawM !== undefined ? (badge !== undefined ? Math.min(badge, rawM) : rawM) : undefined;
      const isLast = idx === segs.length - 1;
      return {
        label: seg.label,
        ...(seg.title ? { title: seg.title } : {}),
        ...(seg.meta ? { meta: seg.meta } : {}),
        ...(badge !== undefined ? { badge } : {}),
        ...(mentionBadge !== undefined ? { mentionBadge } : {}),
        ...(!isLast && seg.patch
          ? { onActivate: () => actions.onPatchParams(seg.patch!) }
          : {}),
        ...(isLast && seg.badgeAction ? { badgeAction: seg.badgeAction } : {}),
        ...(isLast && seg.mentionBadgeAction ? { mentionBadgeAction: seg.mentionBadgeAction } : {}),
        ...(isLast && seg.action ? { action: seg.action } : {}),
      };
    });

  if (p.view === 'agents') {
    if (p.human) {
      const raw = p.human;
      const clean = raw.replace(/^@+/, '').replace(/^human:/i, '').trim().replace(/^@+/, '') || raw;
      const ov = matchOverride('agents', [`human:${clean}`]);
      const tail = ov ?? [{ label: formatAgentCrumbLabel(raw) }];
      return [{ label: 'Profile', title: 'previous view', onActivate: () => actions.onPopDetail('agents') }, ...mapTail(tail)];
    }
    const raw = p.agent || p.focus;
    if (!raw) return [makeRoot('Agents')];
    const clean = raw.replace(/^@+/, '').replace(/^agent:/i, '').trim().replace(/^@+/, '') || raw;
    const ov = matchOverride('agents', [raw, clean, `@${clean}`]);
    const tail = ov ?? [{ label: formatAgentCrumbLabel(raw) }];
    return [makeRoot('Agents', () => actions.onPopDetail('agents')), ...mapTail(tail)];
  }

  if (p.view === 'tasks') {
    const rawFocus = p.focus;
    const rawTask = p.task;
    if (!rawFocus && !rawTask) return [makeRoot('Tasks')];
    const keys = [rawTask, rawFocus].filter(Boolean);
    const ov = matchOverride('tasks', keys);
    const fallback: readonly WorkbenchDetailBreadcrumbSegment[] =
      rawFocus && rawTask && rawFocus !== rawTask
        ? [{ label: rawFocus, patch: { focus: rawFocus, task: '' } }, { label: rawTask }]
        : [{ label: rawTask || rawFocus }];
    return [makeRoot('Tasks', () => actions.onPopDetail('tasks')), ...mapTail(ov ?? fallback)];
  }

  if (p.view === 'flywheel') {
    const rawFocus = p.focus || p.scope;
    if (!rawFocus) return [makeRoot('Flywheel')];
    const ov = matchOverride('flywheel', [rawFocus]);
    const tail = ov ?? [{ label: rawFocus }];
    return [makeRoot('Flywheel', () => actions.onPopDetail('flywheel')), ...mapTail(tail)];
  }

  if (p.view === 'quota') {
    const rawPool = p.focus || p.pool;
    const rawModel = p.model;
    if (!rawPool && !rawModel) return [makeRoot('Quota')];
    const ov = matchOverride('quota', rawPool ? [rawPool] : [], rawModel);
    const fallback: readonly WorkbenchDetailBreadcrumbSegment[] =
      rawPool && rawModel && rawPool !== rawModel
        ? [{ label: rawPool, patch: { focus: rawPool, model: '' } }, { label: rawModel }]
        : [{ label: rawModel || rawPool }];
    return [makeRoot('Quota', () => actions.onPopDetail('quota')), ...mapTail(ov ?? fallback)];
  }

  if (p.view === 'chat') {
    if (!p.thread) {
      const ov = matchOverride('chat', [`channel:${p.channel || 'main'}`]);
      const tail = ov ?? (p.channel ? [{ label: p.channel }] : null);
      if (!tail) return [makeRoot('Chat')];
      return [
        makeRoot('Chat', () => actions.onPatchParams({ channel: '', thread: '' })),
        ...mapTail(tail),
      ];
    }
    const ov = matchOverride('chat', [p.thread]);
    const tail = ov ?? (p.channel
      ? [{ label: p.channel, patch: { channel: p.channel, thread: '' } }, { label: 'Thread' }]
      : [{ label: 'Thread' }]);
    const onRoot = p.channel
      ? () => actions.onPatchParams({ channel: '', thread: '' })
      : () => actions.onPopDetail('chat');
    return [makeRoot('Chat', onRoot), ...mapTail(tail)];
  }

  if (p.view === 'settings') {
    if (!p.section) return [makeRoot('Settings')];
    const label = formatSettingsSectionLabel(p.section, settingsSnap);
    return [makeRoot('Settings', () => actions.onPopDetail('settings')), { label }];
  }

  return [{ label: 'Impromptu' }];
}

export function parseWorkbenchParams(
  search: URLSearchParams,
  fallbackView: WorkbenchViewId = DEFAULT_WORKBENCH_PARAMS.view,
): WorkbenchParams {
  const rawView = (search.get('view') ?? '').trim().toLowerCase();
  const isGuardrailsAlias = rawView === 'guardrails';
  const view: WorkbenchViewId = isGuardrailsAlias ? 'quota' : isWorkbenchViewId(rawView) ? rawView : fallbackView;
  const rawTab = (search.get('tab') ?? '').trim();
  const rawChannel = (search.get('channel') ?? DEFAULT_WORKBENCH_PARAMS.channel).trim();
  const channel = rawChannel.toLowerCase() === 'main' ? '' : rawChannel;
  return Object.freeze({
    view,
    channel,
    thread: (search.get('thread') ?? DEFAULT_WORKBENCH_PARAMS.thread).trim(),
    task: (search.get('task') ?? DEFAULT_WORKBENCH_PARAMS.task).trim(),
    tab: rawTab || (isGuardrailsAlias ? 'guardrails' : DEFAULT_WORKBENCH_PARAMS.tab),
    scope: (search.get('scope') ?? DEFAULT_WORKBENCH_PARAMS.scope).trim(),
    executor: (search.get('executor') ?? DEFAULT_WORKBENCH_PARAMS.executor).trim(),
    source: (search.get('source') ?? DEFAULT_WORKBENCH_PARAMS.source).trim(),
    window: (search.get('window') ?? DEFAULT_WORKBENCH_PARAMS.window).trim() || DEFAULT_WORKBENCH_PARAMS.window,
    focus: (search.get('focus') ?? DEFAULT_WORKBENCH_PARAMS.focus).trim(),
    agent: (search.get('agent') ?? DEFAULT_WORKBENCH_PARAMS.agent).trim(),
    human: (search.get('human') ?? DEFAULT_WORKBENCH_PARAMS.human).trim(),
    pool: (search.get('pool') ?? DEFAULT_WORKBENCH_PARAMS.pool).trim(),
    model: (search.get('model') ?? DEFAULT_WORKBENCH_PARAMS.model).trim(),
    section: (search.get('section') ?? DEFAULT_WORKBENCH_PARAMS.section).trim(),
    status: (search.get('status') ?? DEFAULT_WORKBENCH_PARAMS.status).trim() || DEFAULT_WORKBENCH_PARAMS.status,
    q: search.get('q') ?? DEFAULT_WORKBENCH_PARAMS.q,
    filter: (search.get('filter') ?? DEFAULT_WORKBENCH_PARAMS.filter).trim(),
    modified: (search.get('modified') ?? DEFAULT_WORKBENCH_PARAMS.modified).trim(),
  });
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

export function serializeWorkbenchParams(base: URLSearchParams, p: WorkbenchParams): URLSearchParams {
  const next = new URLSearchParams();
  const managed = new Set(Object.keys(DEFAULT_WORKBENCH_PARAMS));
  for (const [k, v] of base.entries()) {
    if (k === 'layout' && v === 'mvp') continue;
    if (!managed.has(k)) next.append(k, v);
  }
  (Object.keys(DEFAULT_WORKBENCH_PARAMS) as (keyof WorkbenchParams)[]).forEach((key) => {
    const val = p[key];
    if (val !== DEFAULT_WORKBENCH_PARAMS[key]) next.set(key, val);
  });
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
        const r = await cl.fetch('/api/auth/status', {
          cache: 'no-store',
          signal: opts.signal,
        });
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

export const AUTO_RELOAD_STORAGE_KEY = 'imp.ui.lastAutoReloadBuildId';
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

export type HotReloadOutcome = 'noop' | 'css_swapped' | 'reloading' | 'deferred' | 'loop_guarded';

export interface HotReloadControllerOptions {
  readonly loadedBuildId: string;
  readonly hasExplicitLoadedId: boolean;
  readonly isBusy: () => boolean;
  readonly flushDraft: () => void;
  readonly swapStylesheets: (cssBuildId: string) => void;
  readonly performReload: () => Promise<void>;
  readonly updateAvailable: Signal<string | null>;
  readonly storage?: Pick<Storage, 'getItem' | 'setItem' | 'removeItem'> | null;
  readonly fetchVersion?: () => Promise<HotReloadVersionInfo | null>;
  readonly now?: () => number;
  readonly storageKey?: string;
  readonly isOffline?: () => boolean;
  readonly onServerBuild?: (serverBuildId: string) => void;
}

export interface HotReloadController {
  readonly loadedBuildId: () => string;
  handleServerBuild(serverBuildId: string, info?: HotReloadServerChangeInfo): HotReloadOutcome;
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

/** Persisted `state.local('persisted', ...)` key storing scoped per-view filter params. */
export const WORKBENCH_VIEW_FILTERS_KEY = 'workbench.view_filters.v1' as const;

export type WorkbenchFilterParamKey =
  | 'tab'
  | 'scope'
  | 'executor'
  | 'source'
  | 'window'
  | 'status'
  | 'q'
  | 'filter'
  | 'modified';

/**
 * Filter URL params remembered independently per Workbench view (`chat` is further bucketed per
 * channel). `quota` intentionally remembers only `window` so bare Quota navigation continues to
 * honor the default-Slots landing contract instead of forcing the Models tab via stale `tab`/`q`.
 */
export const WORKBENCH_VIEW_FILTER_KEYS: Readonly<Record<WorkbenchViewId, readonly WorkbenchFilterParamKey[]>> =
  Object.freeze({
    chat: Object.freeze(['q', 'filter'] as const),
    tasks: Object.freeze(['tab', 'scope', 'status', 'q'] as const),
    agents: Object.freeze(['status', 'q'] as const),
    flywheel: Object.freeze(['window', 'executor', 'source'] as const),
    quota: Object.freeze(['window'] as const),
    settings: Object.freeze(['q', 'modified'] as const),
  });

const WORKBENCH_TRANSIENT_PARAM_KEYS = Object.freeze([
  'task', 'tab', 'scope', 'executor', 'source', 'window', 'focus',
  'agent', 'human', 'pool', 'model', 'section', 'status', 'q', 'filter', 'modified',
] as const);

const WORKBENCH_OPTIONAL_WIDGET_PARAM_KEYS = Object.freeze([
  'task', 'tab', 'scope', 'executor', 'source', 'window', 'focus',
  'pool', 'model', 'section', 'status', 'q', 'filter', 'modified',
] as const);

const VIEW_WIDGET_OWNERS: Readonly<Record<string, WorkbenchViewId>> = Object.freeze({
  'swarm.feed': 'chat',
  'swarm.thread': 'chat',
  'tasks.board': 'tasks',
  'tasks.detail': 'tasks',
  'flywheel.dashboard': 'flywheel',
  'models.quota': 'quota',
  'swarm.agents': 'agents',
});

// Kept-alive view widgets that do not mirror `ctx.params` into a shared cross-view route bus keep
// their own remembered filter keys while hidden to avoid spurious background reloads or resets.
const KEEP_INACTIVE_FILTER_WIDGETS = new Set(['tasks.board', 'flywheel.dashboard', 'models.quota']);
// Matches `swarm.agents`'s strict `paramsSchema.properties.status.enum` so a malformed deep link
// cannot persist and trigger `E_INVALID_PARAMS` on future Agents visits.
const VALID_AGENT_STATUS_FILTERS = new Set(['attention', 'working', 'idle', 'offline']);
const EMPTY_VIEW_FILTER_PATCH: WorkbenchViewFilterPatch = Object.freeze({});

const MAX_VIEW_FILTER_SCOPES = 8;
const MAX_VIEW_FILTER_BUCKETS = 64;
const MAX_VIEW_FILTER_CHANNEL_LEN = 64;
const MAX_VIEW_FILTER_SCOPE_PART_LEN = 127;
const MAX_VIEW_FILTER_SCOPE_KEY_LEN = 256;
const MAX_VIEW_FILTER_STORE_UID_LEN = 128;

export type WorkbenchViewFilterPatch = Readonly<Partial<Record<WorkbenchFilterParamKey, string>>>;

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
}

export interface WorkbenchViewFilterStore {
  get(view: WorkbenchViewId, channel?: string): WorkbenchViewFilterPatch;
  record(params: WorkbenchParams): void;
  resolveInitial(initialParams: WorkbenchParams, initialSearch: URLSearchParams): void;
  resolveTransition(
    prev: WorkbenchParams,
    patch: Partial<WorkbenchParams>,
    opts?: { readonly resetDetail?: boolean },
  ): WorkbenchParamsTransition;
  commit(next: WorkbenchParams, transition: Pick<WorkbenchParamsTransition, 'explicitFilter' | 'restored' | 'bucketChanged'>): void;
  hydrate(current: WorkbenchParams): WorkbenchParams | null;
  syncPrincipal(current: WorkbenchParams): WorkbenchParams | null;
  bindStoreUid(storeUid: string, current: WorkbenchParams): WorkbenchParams | null;
  clearScope(current?: WorkbenchParams): WorkbenchParams | null;
  clearAll(opts?: { readonly persist?: boolean }): void;
  projectWidgetParams(params: WorkbenchParams, widgetKind?: string, viewerUserName?: string): JsonObject;
}

function sameWorkbenchParams(a: WorkbenchParams, b: WorkbenchParams): boolean {
  return (Object.keys(DEFAULT_WORKBENCH_PARAMS) as Array<keyof WorkbenchParams>).every((k) => a[k] === b[k]);
}

function normalizeWorkbenchChannel(raw: string): string {
  const trimmed = raw.trim();
  return trimmed.toLowerCase() === 'main' ? '' : trimmed;
}

function viewFilterBucketKey(view: WorkbenchViewId, channel = ''): string {
  if (view !== 'chat') return view;
  const ch = normalizeWorkbenchChannel(channel).toLowerCase();
  return ch ? `chat:${ch}` : 'chat';
}

function parseViewFilterBucket(bucket: string): WorkbenchViewId | null {
  if (!bucket || LOCAL_STORAGE_PROTO_KEYS.has(bucket)) return null;
  if (isWorkbenchViewId(bucket)) return bucket;
  if (!bucket.startsWith('chat:')) return null;
  const ch = bucket.slice('chat:'.length);
  if (!ch || ch.length > MAX_VIEW_FILTER_CHANNEL_LEN || ch !== ch.trim().toLowerCase() || ch === 'main') {
    return null;
  }
  return 'chat';
}

function maxFilterValueLen(view: WorkbenchViewId, key: WorkbenchFilterParamKey): number {
  if (key === 'q') return view === 'agents' ? 256 : 512;
  if (key === 'filter') return 64;
  return 128;
}

function normalizePersistedFilterValue(
  view: WorkbenchViewId,
  key: WorkbenchFilterParamKey,
  raw: unknown,
): string | null {
  if (typeof raw !== 'string') return null;
  if (key === 'q') {
    if (!raw.trim() || raw.length > maxFilterValueLen(view, key)) return null;
    return raw;
  }
  const val = raw.trim();
  if (!val || val.length > maxFilterValueLen(view, key)) return null;
  if (val === DEFAULT_WORKBENCH_PARAMS[key]) return null;
  if ((key === 'status' || key === 'executor' || key === 'source') && val.toLowerCase() === 'all') return null;
  if (view === 'agents' && key === 'status' && !VALID_AGENT_STATUS_FILTERS.has(val)) return null;
  if (key === 'modified' && val !== '1' && val !== 'true') return null;
  return val;
}

function extractViewFilterPatch(
  view: WorkbenchViewId,
  source: Readonly<Record<string, unknown>>,
): WorkbenchViewFilterPatch {
  const out: Partial<Record<WorkbenchFilterParamKey, string>> = {};
  for (const key of WORKBENCH_VIEW_FILTER_KEYS[view]) {
    if (!Object.hasOwn(source, key)) continue;
    const norm = normalizePersistedFilterValue(view, key, source[key]);
    if (norm !== null) out[key] = norm;
  }
  return Object.freeze(out);
}

function hasFilterEntries(patch: WorkbenchViewFilterPatch): boolean {
  return Object.keys(patch).length > 0;
}

function sameFilterPatch(a: WorkbenchViewFilterPatch | undefined, b: WorkbenchViewFilterPatch | undefined): boolean {
  const ak = a ? (Object.keys(a) as WorkbenchFilterParamKey[]) : [];
  const bk = b ? (Object.keys(b) as WorkbenchFilterParamKey[]) : [];
  if (ak.length !== bk.length) return false;
  return ak.every((k) => a?.[k] === b?.[k]);
}

function hasExplicitPatchFilter(view: WorkbenchViewId, patch: Partial<WorkbenchParams>): boolean {
  return WORKBENCH_VIEW_FILTER_KEYS[view].some((k) => patch[k] !== undefined);
}

function hasExplicitSearchFilter(view: WorkbenchViewId, search: URLSearchParams): boolean {
  return WORKBENCH_VIEW_FILTER_KEYS[view].some((k) => search.has(k));
}

function extractExplicitSearchFilterPatch(
  view: WorkbenchViewId,
  search: URLSearchParams,
): Partial<WorkbenchParams> | undefined {
  const out: Partial<Record<WorkbenchFilterParamKey, string>> = {};
  let any = false;
  for (const key of WORKBENCH_VIEW_FILTER_KEYS[view]) {
    if (!search.has(key)) continue;
    out[key] = search.get(key) ?? '';
    any = true;
  }
  return any ? out : undefined;
}

/** Returns `params` with the active view's remembered filter keys reset to defaults. */
export function stripWorkbenchViewFilters(params: WorkbenchParams): WorkbenchParams {
  return applyFilterPatchToParams(params, EMPTY_VIEW_FILTER_PATCH);
}

function applyFilterPatchToParams(params: WorkbenchParams, patch: WorkbenchViewFilterPatch): WorkbenchParams {
  const next: Record<string, string> = { ...params };
  let changed = false;
  for (const key of WORKBENCH_VIEW_FILTER_KEYS[params.view]) {
    const val = patch[key] ?? DEFAULT_WORKBENCH_PARAMS[key];
    if (params[key] !== val) {
      next[key] = val;
      changed = true;
    }
  }
  return changed ? Object.freeze(next as unknown as WorkbenchParams) : params;
}

interface ViewFilterScopeRecord {
  storeUid: string;
  readonly buckets: Map<string, WorkbenchViewFilterPatch>;
}

function parsePersistedViewFilters(raw: unknown): Map<string, ViewFilterScopeRecord> {
  const scopes = new Map<string, ViewFilterScopeRecord>();
  if (!isRecord(raw) || raw['v'] !== 1 || !isRecord(raw['s'])) return scopes;
  const rawScopes = raw['s'];
  for (const scopeKey of Object.keys(rawScopes)) {
    if (!scopeKey || scopeKey.length > MAX_VIEW_FILTER_SCOPE_KEY_LEN || LOCAL_STORAGE_PROTO_KEYS.has(scopeKey)) {
      continue;
    }
    const entry = rawScopes[scopeKey];
    if (!isRecord(entry) || !isRecord(entry['b'])) continue;
    const rawUid = typeof entry['u'] === 'string' ? entry['u'].trim() : '';
    const storeUid = rawUid.length <= MAX_VIEW_FILTER_STORE_UID_LEN ? rawUid : '';
    const buckets = new Map<string, WorkbenchViewFilterPatch>();
    const rawBuckets = entry['b'];
    for (const bk of Object.keys(rawBuckets)) {
      const view = parseViewFilterBucket(bk);
      if (!view) continue;
      const rawPatch = rawBuckets[bk];
      if (!isRecord(rawPatch)) continue;
      const patch = extractViewFilterPatch(view, rawPatch);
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
      if (k.startsWith('chat:')) {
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
 * Shared per-view (and per-Chat-channel) filter persistence and route-transition controller backed
 * by `state.local('persisted', WORKBENCH_VIEW_FILTERS_KEY, null)`. Writes are deferred until
 * `hydrate()` runs after `state.ready` so an initial deep link never overwrites sibling views.
 */
export function createWorkbenchViewFilterStore(
  opts: WorkbenchViewFilterStoreOptions,
): WorkbenchViewFilterStore {
  const persisted = opts.state.local<JsonValue>('persisted', WORKBENCH_VIEW_FILTERS_KEY, null);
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

  const syncExternal = (): void => {
    if (!hydrated) return;
    const cur = persisted.peek();
    if (cur === lastPersisted) return;
    lastPersisted = cur;
    scopes = parsePersistedViewFilters(cur);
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
    if (parseViewFilterBucket(bk) === null) return false;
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
    // Refresh insertion order for bounded LRU eviction.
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

  const get = (view: WorkbenchViewId, channel = ''): WorkbenchViewFilterPatch => {
    const bk = viewFilterBucketKey(view, channel);
    if (!hydrated) return pendingTouched.get(bk) ?? EMPTY_VIEW_FILTER_PATCH;
    syncExternal();
    return scopes.get(activeScopeKey)?.buckets.get(bk) ?? EMPTY_VIEW_FILTER_PATCH;
  };

  const record = (p: WorkbenchParams): void => {
    const bk = viewFilterBucketKey(p.view, p.channel);
    touched.add(bk);
    if (autoRestoredBucket === bk) autoRestoredBucket = null;
    const patch = extractViewFilterPatch(p.view, p as unknown as Readonly<Record<string, unknown>>);
    if (!hydrated) {
      pendingTouched.set(bk, patch);
      return;
    }
    syncExternal();
    if (putBucket(activeScopeKey, bk, patch)) flush();
  };

  const restoreInto = (current: WorkbenchParams, replaceAutoRestored: boolean): WorkbenchParams | null => {
    const bk = viewFilterBucketKey(current.view, current.channel);
    if (touched.has(bk)) return null;
    const saved = get(current.view, current.channel);
    const hasSaved = hasFilterEntries(saved);
    if (!replaceAutoRestored) {
      if (!hasSaved) return null;
      const curPatch = extractViewFilterPatch(current.view, current as unknown as Readonly<Record<string, unknown>>);
      if (hasFilterEntries(curPatch)) return null;
    }
    const next = applyFilterPatchToParams(current, saved);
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
      if (hasExplicitSearchFilter(initialParams.view, initialSearch)) {
        record(initialParams);
      }
    },
    resolveTransition(prev, patch, trOpts) {
      const nextView: WorkbenchViewId =
        patch.view !== undefined && isWorkbenchViewId(patch.view) ? patch.view : prev.view;
      const nextChannel = patch.channel !== undefined ? normalizeWorkbenchChannel(patch.channel) : prev.channel;
      const viewChanged = nextView !== prev.view;
      const bucketChanged = viewFilterBucketKey(prev.view, prev.channel) !== viewFilterBucketKey(nextView, nextChannel);
      const resetDetail = trOpts?.resetDetail === true;
      const explicitFilter = hasExplicitPatchFilter(nextView, patch);
      const filterKeys = WORKBENCH_VIEW_FILTER_KEYS[nextView];

      const base: Record<string, string> = { ...prev, view: nextView, channel: nextChannel };
      let restored = false;

      if (viewChanged || resetDetail) {
        if (!viewChanged && resetDetail && nextView === 'chat') base['thread'] = '';
        for (const key of WORKBENCH_TRANSIENT_PARAM_KEYS) {
          if (!viewChanged && !bucketChanged && (filterKeys as readonly string[]).includes(key)) continue;
          base[key] = DEFAULT_WORKBENCH_PARAMS[key];
        }
      } else if (bucketChanged) {
        for (const key of filterKeys) base[key] = DEFAULT_WORKBENCH_PARAMS[key];
      }

      if (bucketChanged && !explicitFilter) {
        const saved = get(nextView, nextChannel);
        if (hasFilterEntries(saved)) {
          for (const key of filterKeys) {
            const val = saved[key];
            if (val !== undefined) base[key] = val;
          }
          restored = true;
        }
      }

      const b = base as unknown as WorkbenchParams;
      const next: WorkbenchParams = Object.freeze({
        view: nextView,
        channel: nextChannel,
        thread: patch.thread !== undefined ? patch.thread.trim() : b.thread,
        task: patch.task !== undefined ? patch.task.trim() : b.task,
        tab: patch.tab !== undefined ? (patch.tab.trim() || DEFAULT_WORKBENCH_PARAMS.tab) : b.tab,
        scope: patch.scope !== undefined ? patch.scope.trim() : b.scope,
        executor: patch.executor !== undefined ? patch.executor.trim() : b.executor,
        source: patch.source !== undefined ? patch.source.trim() : b.source,
        window: patch.window !== undefined ? (patch.window.trim() || DEFAULT_WORKBENCH_PARAMS.window) : b.window,
        focus: patch.focus !== undefined ? patch.focus.trim() : b.focus,
        agent: patch.agent !== undefined ? patch.agent.trim() : b.agent,
        human: patch.human !== undefined ? patch.human.trim() : b.human,
        pool: patch.pool !== undefined ? patch.pool.trim() : b.pool,
        model: patch.model !== undefined ? patch.model.trim() : b.model,
        section: patch.section !== undefined ? patch.section.trim() : b.section,
        status: patch.status !== undefined ? (patch.status.trim() || DEFAULT_WORKBENCH_PARAMS.status) : b.status,
        q: patch.q !== undefined ? patch.q : b.q,
        filter: patch.filter !== undefined ? patch.filter.trim() : b.filter,
        modified: patch.modified !== undefined ? patch.modified.trim() : b.modified,
      });
      return { next, explicitFilter, restored, bucketChanged };
    },
    commit(next, tr) {
      const bk = viewFilterBucketKey(next.view, next.channel);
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
        scopes = parsePersistedViewFilters(lastPersisted);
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
    syncPrincipal(current) {
      const nextScope = computeScopeKey();
      if (!hydrated) {
        activeScopeKey = nextScope;
        return null;
      }
      if (nextScope === activeScopeKey) return null;
      syncExternal();
      const prevWasAnon = activeScopeKey === anonScopeKey;
      const bk = viewFilterBucketKey(current.view, current.channel);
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
        // Carry only an explicit current-session filter when late settings resolve `anon` -> user.
        if (prevWasAnon) {
          touched.add(bk);
          const patch = extractViewFilterPatch(current.view, current as unknown as Readonly<Record<string, unknown>>);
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
      const midSessionRotation = Boolean(prevUid && prevUid !== uid);
      if (midSessionRotation) {
        const hadScope = scopes.delete(activeScopeKey);
        touched.clear();
        autoRestoredBucket = null;
        if (hadScope) flush();
        const stripped = stripWorkbenchViewFilters(current);
        return sameWorkbenchParams(current, stripped) ? null : stripped;
      }
      if (dropStaleScopeForUid(activeScopeKey, uid, true)) {
        flush();
        const bk = viewFilterBucketKey(current.view, current.channel);
        if (autoRestoredBucket === bk && !touched.has(bk)) {
          autoRestoredBucket = null;
          const stripped = stripWorkbenchViewFilters(current);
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
      autoRestoredBucket = null;
      if (!hydrated) clearedScopeBeforeHydrate = true;
      else {
        syncExternal();
        if (scopes.delete(activeScopeKey)) flush();
      }
      if (!current) return null;
      const stripped = stripWorkbenchViewFilters(current);
      return sameWorkbenchParams(current, stripped) ? null : stripped;
    },
    clearAll(clearOpts) {
      scopes.clear();
      pendingTouched.clear();
      touched.clear();
      autoRestoredBucket = null;
      if (!hydrated) purgedBeforeHydrate = true;
      if (clearOpts?.persist !== false && (!hydrated || persisted.peek() !== null)) {
        persisted.value = null;
      }
      lastPersisted = persisted.peek();
    },
    projectWidgetParams(p, widgetKind, viewerUserName) {
      const out: Record<string, string> = {
        view: p.view,
        channel: p.channel,
        thread: p.thread,
        agent: p.agent,
        human: p.human,
      };
      const owner = widgetKind ? VIEW_WIDGET_OWNERS[widgetKind] : undefined;
      if (owner === undefined || owner === p.view) {
        for (const key of WORKBENCH_OPTIONAL_WIDGET_PARAM_KEYS) {
          const val = p[key];
          if (val) out[key] = val;
        }
      } else if (widgetKind && KEEP_INACTIVE_FILTER_WIDGETS.has(widgetKind)) {
        const saved = get(owner, p.channel);
        for (const key of WORKBENCH_VIEW_FILTER_KEYS[owner]) {
          const val = saved[key];
          if (val) out[key] = val;
        }
      }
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

  const runCssSwapOnce = async (cssBuildId: string): Promise<'ok' | 'retry' | 'reloading' | 'superseded' | 'deferred'> => {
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
        if (outcome === 'reloading') {
          pendingCssSwapToken = null;
          return 'reloading';
        }
        if (outcome === 'deferred' || outcome === 'loop_guarded') {
          // A newer non-CSS build is awaiting reload: keep already-loaded CSS intact and only
          // use the fresh manifest to repair stylesheets that failed to load.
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
            const swapStatus = await runCssSwapOnce(pendingCssSwapToken);
            if (disposed || swapStatus === 'reloading') return false;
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
                  const outcome = opts.onServerBuild?.(mf.uiVersion, mf);
                  if (disposed || outcome === 'reloading') return false;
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
    if (disposed || status === 'reloading' || status === 'superseded') return false;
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
 * `UPDATE_READY` broadcasts (from `ui/core/sw.ts`) and waiting/newly-installed registrations so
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
 * Coordinates automatic live hot-reload on server `ui_build_id` change with:
 * 1. `sessionStorage` loop-guard (`AUTO_RELOAD_STORAGE_KEY`) preventing infinite reload loops.
 * 2. In-place stylesheet `<link>` swap on `cssOnly` updates (zero reload, zero focus loss).
 * 3. Busy-state deferral when typing in omnibox/inputs or inside open dialogs/feedback annotator,
 *    persisting drafts and surfacing a subtle one-tap `Reload` indicator.
 * 4. Throttled `/api/version` check on `visibilitychange` when resuming a backgrounded mobile PWA.
 */
export function createHotReloadController(opts: HotReloadControllerOptions): HotReloadController {
  let currentBuildId = opts.loadedBuildId.trim();
  let latched = opts.hasExplicitLoadedId && currentBuildId.length > 0;
  let reloading = false;
  let resumeInflight = false;
  let lastResumeCheckMs = 0;
  let serverPendingBuildId: string | null = null;
  const attemptedInMem = new Set<string>();
  const nowFn = opts.now ?? (() => Date.now());
  const autoReloadKey = opts.storageKey?.trim() || AUTO_RELOAD_STORAGE_KEY;

  if (latched && readStorageKey(opts.storage, autoReloadKey) === currentBuildId) {
    removeStorageKey(opts.storage, autoReloadKey);
  }

  const handleServerBuild = (
    rawServerBuildId: string,
    info?: HotReloadServerChangeInfo,
  ): HotReloadOutcome => {
    const serverBuildId = rawServerBuildId.trim();
    if (!serverBuildId || reloading) return 'noop';
    if (!latched) {
      currentBuildId = serverBuildId;
      latched = true;
      return 'noop';
    }
    if (serverBuildId === currentBuildId) {
      if (readStorageKey(opts.storage, autoReloadKey) === currentBuildId) {
        removeStorageKey(opts.storage, autoReloadKey);
      }
      if (serverPendingBuildId !== null && opts.updateAvailable.peek() === serverPendingBuildId) {
        opts.updateAvailable.value = null;
      }
      serverPendingBuildId = null;
      return 'noop';
    }
    opts.onServerBuild?.(serverBuildId);
    const cssOnly = info?.cssOnly ?? isCssOnlyBuildChange(currentBuildId, serverBuildId);
    if (cssOnly && opts.updateAvailable.peek() === null) {
      opts.swapStylesheets(info?.cssBuildId?.trim() || serverBuildId);
      currentBuildId = serverBuildId;
      return 'css_swapped';
    }
    const lastAuto = readStorageKey(opts.storage, autoReloadKey);
    if (lastAuto === serverBuildId || attemptedInMem.has(serverBuildId)) {
      serverPendingBuildId = serverBuildId;
      opts.updateAvailable.value = serverBuildId;
      return 'loop_guarded';
    }
    if (opts.isBusy()) {
      opts.flushDraft();
      serverPendingBuildId = serverBuildId;
      opts.updateAvailable.value = serverBuildId;
      return 'deferred';
    }
    attemptedInMem.add(serverBuildId);
    writeStorageKey(opts.storage, autoReloadKey, serverBuildId);
    reloading = true;
    opts.flushDraft();
    void opts.performReload();
    return 'reloading';
  };

  const manualReload = async (): Promise<void> => {
    if (reloading) return;
    reloading = true;
    removeStorageKey(opts.storage, autoReloadKey);
    opts.flushDraft();
    try {
      await opts.performReload();
    } finally {
      if (opts.isOffline?.()) reloading = false;
    }
  };

  const checkVersionOnResume = async (force = false): Promise<HotReloadOutcome> => {
    if (reloading || resumeInflight || !opts.fetchVersion) return 'noop';
    const t = nowFn();
    if (!force && t - lastResumeCheckMs < RESUME_VERSION_CHECK_MIN_MS) return 'noop';
    lastResumeCheckMs = t;
    resumeInflight = true;
    try {
      const ver = await opts.fetchVersion();
      if (!ver || !ver.uiBuildId) return 'noop';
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
  const hash = doc.querySelector('meta[name="imp-asset-manifest"]')?.getAttribute('content')?.trim() ?? '';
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
  const trimmed = typeof viewerUserName === 'string' ? viewerUserName.trim() : '';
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
  return {
    id,
    kind: 'agent',
    online: !offline,
    ...(role ? { role } : {}),
    ...(status ? { status } : {}),
  };
}

function withRoleMentions(rawAgents: readonly MentionCandidate[]): readonly MentionCandidate[] {
  const dedupedAgents = normalizeMentionCandidates(rawAgents);
  const roleMentions: MentionCandidate[] = [];
  for (const a of dedupedAgents) {
    if (a.kind === 'agent' && a.role) {
      roleMentions.push({ id: `role:${a.role.toLowerCase()}`, kind: 'role', role: a.role.toLowerCase(), online: a.online !== false });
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
  const rawAuthor =
    (typeof body['from'] === 'string' && body['from'].trim()) ||
    (typeof body['author'] === 'string' && body['author'].trim()) ||
    (typeof raw['created_by'] === 'string' && raw['created_by'].trim()) ||
    (typeof raw['owner'] === 'string' && raw['owner'].trim()) ||
    'user';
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

const MAX_TRACKED_UNREAD_IDS = 2048;

function addBoundedId(set: Set<string>, id: string): void {
  if (!id || set.has(id)) return;
  if (set.size >= MAX_TRACKED_UNREAD_IDS) {
    const oldest = set.values().next().value;
    if (oldest !== undefined) set.delete(oldest);
  }
  set.add(id);
}

/** Minimal Store message node inspected by the shell-level fallback unread tracker. */
export interface ShellUnreadNodeInput {
  readonly id: string;
  readonly tags: readonly string[];
  readonly body: unknown;
  readonly owner?: string;
  readonly version?: number;
  readonly deleted?: boolean;
}

/** Shell-level unread message tracker used before a Chat widget publishes `imp-workbench-view-unread` (e.g. cold boot off-Chat or fallback feed). */
export interface ShellUnreadTracker {
  readonly count: number;
  readonly mentionCount: number;
  noteOutbound(clientOpId?: string, messageId?: string): number;
  observe(node: ShellUnreadNodeInput, ctx: {
    readonly activeChannel: string;
    readonly activeThread?: string;
    readonly viewerUserName?: string;
    readonly isReadingAtBottom: boolean;
    readonly alreadyExisted?: boolean;
    readonly isChannelVisible?: (channel: string) => boolean;
  }): number;
  remove(id: string): number;
  clearChannel(channel: string, activeThread?: string): number;
  clear(): number;
  reset(): number;
}

function isOwnUnreadAuthor(rawAuthor: string, viewerUserName?: string): boolean {
  const trimmed = rawAuthor.trim();
  if (/^(?:agent|system|store):/i.test(trimmed)) return false;
  const resolved = resolveFeedMessageAuthor(trimmed, viewerUserName);
  if (resolved.isGenericHuman) return true;
  return resolved.author.toLowerCase() === resolveViewerAuthorFallback(viewerUserName).toLowerCase();
}

function resolveShellUnreadChannel(tags: readonly string[], body: Readonly<Record<string, unknown>>): string {
  let tagCh = '';
  for (const t of tags) {
    if (!t.toLowerCase().startsWith('channel:')) continue;
    const name = t.slice('channel:'.length).trim().toLowerCase();
    if (name.startsWith('imp::')) { tagCh = name; break; }
    if (!tagCh && name) tagCh = name;
  }
  const bodyCh = typeof body['channel'] === 'string' ? body['channel'].trim().toLowerCase() : '';
  const ch = tagCh.startsWith('imp::') ? tagCh : (bodyCh.startsWith('imp::') ? bodyCh : (tagCh || bodyCh));
  return ch || 'main';
}

function resolveShellUnreadReplyRoot(id: string, body: Readonly<Record<string, unknown>>): string {
  for (const k of ['reply_to', 'replyTo', 'parent_id', 'parentId', 'thread_id', 'threadId'] as const) {
    const v = body[k];
    if (typeof v !== 'string') continue;
    const ref = v.trim().replace(/^node:/, '');
    if (ref && ref !== id) return ref;
  }
  return '';
}

function isShellSelfMentionTarget(raw: string, selfLower: string): boolean {
  const s = raw.trim().replace(/^@+/, '').trim();
  if (!selfLower || !s || /^(?:agent|role|system|store|node):/i.test(s)) return false;
  if (/^human:/i.test(s)) {
    const h = (s.slice(6).trim().replace(/^@+/, '').split('@')[0] ?? '').toLowerCase().replace(/[^a-z0-9._-]/g, '');
    return Boolean(h) && (h === selfLower || GENERIC_HUMAN_AUTHORS.has(h));
  }
  return !/[@:]/.test(s) && s.toLowerCase() === selfLower;
}

function isShellDirectMention(
  tags: readonly string[],
  body: Readonly<Record<string, unknown>>,
  rawAuthor: string,
  text: string,
  viewerUserName?: string,
): boolean {
  if (/^(?:system|store)(?::|$)/i.test(rawAuthor.trim())) return false;
  if (body['audit'] === true || body['kind'] === 'audit') return false;
  if (tags.some((t) => t === 'audit' || t === 'system' || t === 'lifecycle')) return false;
  const selfLower = resolveViewerAuthorFallback(viewerUserName).toLowerCase();
  if (Array.isArray(body['to'])) {
    for (const t of body['to']) {
      if (typeof t === 'string' && isShellSelfMentionTarget(t, selfLower)) return true;
    }
  }
  if (!text.includes('@')) return false;
  const lower = text.toLowerCase();
  const prose = lower.includes('<html-inline') || lower.includes('<html-widget')
    ? text.replace(/<(html-inline|html-widget)(?:\s[^>]*)?>[\s\S]*?<\/\1>/gi, ' ')
    : text;
  return extractMentions(prose).some((m) => isShellSelfMentionTarget(m, selfLower));
}

/** Creates a deduplicating, bounded unread message tracker for live SSE arrivals outside a mounted Chat widget. */
export function createShellUnreadTracker(): ShellUnreadTracker {
  const unread = new Set<string>();
  const unreadMentions = new Set<string>();
  const unreadMeta = new Map<string, { readonly ch: string; readonly replyRoot: string }>();
  const seen = new Set<string>();
  const ownIds = new Set<string>();
  const ownOps = new Set<string>();
  const dropUnread = (id: string): void => {
    unread.delete(id);
    unreadMentions.delete(id);
    unreadMeta.delete(id);
  };
  return {
    get count() { return unread.size; },
    get mentionCount() { return unreadMentions.size; },
    noteOutbound(clientOpId, messageId) {
      if (clientOpId) addBoundedId(ownOps, clientOpId);
      if (messageId) {
        addBoundedId(ownIds, messageId);
        addBoundedId(seen, messageId);
        dropUnread(messageId);
      }
      return unread.size;
    },
    observe(node, ctx) {
      const id = node.id.trim();
      if (!id) return unread.size;
      const isMsg = node.tags.includes('message') || node.tags.includes('post');
      if (node.deleted || !isMsg) {
        dropUnread(id);
        return unread.size;
      }
      if (seen.has(id) || ownIds.has(id) || ctx.alreadyExisted) {
        addBoundedId(seen, id);
        return unread.size;
      }
      if (typeof node.version === 'number' && node.version > 1) {
        addBoundedId(seen, id);
        return unread.size;
      }
      const body = isRecord(node.body) ? node.body : {};
      const status = typeof body['status'] === 'string' ? body['status'] : '';
      if (status === 'failed' || body['pending'] === true) return unread.size;
      const text =
        (typeof body['body'] === 'string' && body['body']) ||
        (typeof body['text'] === 'string' && body['text']) ||
        (typeof body['content'] === 'string' && body['content']) ||
        '';
      const hasAttachments = Array.isArray(body['attachments']) && body['attachments'].length > 0;
      if (!text.trim() && !hasAttachments) return unread.size;
      const opId =
        (typeof body['client_op_id'] === 'string' && body['client_op_id'].trim()) ||
        (typeof body['clientOpId'] === 'string' && body['clientOpId'].trim()) ||
        '';
      if (opId && ownOps.has(opId)) {
        addBoundedId(ownIds, id);
        addBoundedId(seen, id);
        return unread.size;
      }
      const rawAuthor =
        (typeof body['from'] === 'string' && body['from'].trim()) ||
        (typeof body['author'] === 'string' && body['author'].trim()) ||
        (typeof node.owner === 'string' && node.owner.trim()) ||
        'user';
      addBoundedId(seen, id);
      if (isOwnUnreadAuthor(rawAuthor, ctx.viewerUserName)) return unread.size;
      const ch = resolveShellUnreadChannel(node.tags, body);
      if (ctx.isChannelVisible && !ctx.isChannelVisible(ch)) return unread.size;
      const want = ctx.activeChannel.trim().toLowerCase() || 'main';
      const replyRoot = resolveShellUnreadReplyRoot(id, body);
      const readingThis = ctx.isReadingAtBottom
        && (replyRoot ? (ctx.activeThread ?? '').trim() === replyRoot : ch === want);
      if (readingThis) return unread.size;
      const prevOldest = unread.values().next().value;
      const prevSize = unread.size;
      addBoundedId(unread, id);
      if (prevOldest !== undefined && unread.size === prevSize && !unread.has(prevOldest)) {
        unreadMentions.delete(prevOldest);
        unreadMeta.delete(prevOldest);
      }
      unreadMeta.set(id, { ch, replyRoot });
      if (isShellDirectMention(node.tags, body, rawAuthor, text, ctx.viewerUserName)) {
        unreadMentions.add(id);
      }
      return unread.size;
    },
    remove(id) {
      if (id) dropUnread(id);
      return unread.size;
    },
    clearChannel(channel, activeThread) {
      const want = channel.trim().toLowerCase() || 'main';
      const wantThread = (activeThread ?? '').trim();
      for (const [id, meta] of unreadMeta) {
        if (meta.replyRoot ? (wantThread && meta.replyRoot === wantThread) : meta.ch === want) {
          dropUnread(id);
        }
      }
      return unread.size;
    },
    clear() {
      unread.clear();
      unreadMentions.clear();
      unreadMeta.clear();
      return 0;
    },
    reset() {
      unread.clear();
      unreadMentions.clear();
      unreadMeta.clear();
      seen.clear();
      return 0;
    },
  };
}

export function createHttpWorkbenchBackend(
  clientOrFetch?: ImpClient | typeof fetch,
): WorkbenchBackend {
  const client: ImpClient = typeof clientOrFetch === 'function'
    ? createImpClient({ fetch: clientOrFetch })
    : (clientOrFetch ?? getDefaultImpClient());
  const fetchImpl = client.fetch.bind(client);
  const settings: WorkbenchSettingsApi = {
    ...createHttpDeviceAuthApi(client),
    async getSettings(): Promise<SettingsSnapshot> {
      const res = await fetchImpl('/api/settings', {
        method: 'GET',
        headers: { accept: 'application/json' },
      });
      const json: unknown = await res.json().catch(() => ({}));
      if (!res.ok) {
        const msg = isRecord(json) && typeof json['error'] === 'string' ? json['error'] : `HTTP ${res.status}`;
        throw new Error(msg);
      }
      return json as SettingsSnapshot;
    },
    async getRawSettings(): Promise<RawSettingsResponse> {
      const res = await fetchImpl('/api/settings/raw', {
        method: 'GET',
        headers: { accept: 'application/json' },
      });
      const json: unknown = await res.json().catch(() => ({}));
      if (!res.ok) {
        const msg = isRecord(json) && typeof json['error'] === 'string' ? json['error'] : `HTTP ${res.status}`;
        throw new Error(msg);
      }
      return json as RawSettingsResponse;
    },
    async patchSettings(baseHash: string, ops: readonly SettingsPatchOp[]): Promise<SettingsPatchOutcome> {
      const res = await fetchImpl('/api/settings', {
        method: 'PATCH',
        headers: { 'content-type': 'application/json', accept: 'application/json' },
        body: JSON.stringify({ clientOpId: mintClientOpId(), baseHash, ops }),
      });
      const json: unknown = await res.json().catch(() => ({}));
      const obj = isRecord(json) ? json : {};
      if (res.ok && obj['ok'] !== false) {
        const snap = isRecord(obj['snapshot']) ? obj['snapshot'] : obj;
        if (isRecord(snap['file']) && Array.isArray(snap['sections'])) {
          return {
            ok: true,
            changedPaths: Array.isArray(obj['changedPaths'])
              ? obj['changedPaths'].filter((x): x is string => typeof x === 'string')
              : [],
            wrote: Boolean(obj['wrote']),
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
    async commitReply(input): Promise<CommitReplyOutcome> {
      const attLines = input.attachments.map((a) => {
        const url = `/api/blobs/${a.blobId}`;
        return a.mime.startsWith('image/') ? `![${a.name}](${url})` : `[${a.name}](${url})`;
      });
      const fullBody = [input.body, ...attLines].filter((s) => s.length > 0).join('\n\n');
      const payload: Record<string, unknown> = {
        body: fullBody,
        to: [...input.mentions],
        client_op_id: input.clientOpId,
      };
      if (input.target.kind === 'thread') {
        payload['thread_id'] = input.target.threadId;
      }
      try {
        const res = await fetchImpl('/api/reply', {
          method: 'POST',
          headers: {
            'content-type': 'application/json',
            'idempotency-key': input.clientOpId,
          },
          body: JSON.stringify(payload),
        });
        const json: unknown = await res.json().catch(() => ({}));
        const obj = isRecord(json) ? json : {};
        const retryAfterMs = parseRetryAfterMs(res.headers.get('retry-after'));
        if (res.status === 202) {
          return {
            ok: false,
            retryable: true,
            status: 202,
            message: 'Reply pending',
            ...(retryAfterMs !== undefined ? { retryAfterMs } : {}),
          };
        }
        if (res.ok) {
          const msgObj = isRecord(obj['message']) ? obj['message'] : {};
          const evObj = isRecord(obj['event']) ? obj['event'] : {};
          const messageId = typeof msgObj['id'] === 'string' ? msgObj['id'] : input.clientOpId;
          const rawSeq = typeof obj['seq'] === 'number' ? obj['seq'] : evObj['seq'];
          const seq = typeof rawSeq === 'number' && Number.isSafeInteger(rawSeq) ? rawSeq : undefined;
          return {
            ok: true,
            messageId,
            ...(seq !== undefined ? { seq } : {}),
            ...(typeof obj['deduped'] === 'boolean' ? { deduped: obj['deduped'] } : {}),
          };
        }
        const message = typeof obj['error'] === 'string' ? obj['error'] : `HTTP ${res.status}`;
        const code = typeof obj['code'] === 'string' ? obj['code'] : undefined;
        const retryable = res.status === 408 || res.status === 429 || res.status >= 500;
        return {
          ok: false,
          retryable,
          status: res.status,
          message,
          ...(code ? { code } : {}),
          ...(retryAfterMs !== undefined ? { retryAfterMs } : {}),
        };
      } catch (err) {
        return {
          ok: false,
          retryable: isNetworkError(err),
          status: 0,
          message: err instanceof Error ? err.message : String(err),
        };
      }
    },
    async uploadBlob(file: File, sig?: AbortSignal): Promise<OmniboxAttachment> {
      if (file.size > MAX_ATTACHMENT_BYTES) {
        throw new Error(`${file.name} exceeds 8 MiB attachment limit.`);
      }
      const qs = new URLSearchParams({ filename: file.name || 'attachment' });
      const res = await fetchImpl(`/api/blobs?${qs.toString()}`, {
        method: 'POST',
        headers: { 'content-type': file.type || 'application/octet-stream' },
        body: file,
        ...(sig ? { signal: sig } : {}),
      });
      const json: unknown = await res.json().catch(() => ({}));
      const obj = isRecord(json) ? json : {};
      if (!res.ok || typeof obj['id'] !== 'string') {
        const msg = typeof obj['error'] === 'string' ? obj['error'] : `Upload failed (${res.status})`;
        const retryAfterMs = parseRetryAfterMs(res.headers.get('retry-after'));
        throw Object.assign(new Error(msg), {
          status: res.status,
          ...(retryAfterMs !== undefined ? { retryAfterMs } : {}),
        });
      }
      return Object.freeze({
        blobId: obj['id'],
        name: typeof obj['filename'] === 'string' ? obj['filename'] : (file.name || 'attachment'),
        mime: typeof obj['mime_type'] === 'string' ? obj['mime_type'] : (file.type || 'application/octet-stream'),
        size: typeof obj['size_bytes'] === 'number' ? obj['size_bytes'] : file.size,
      });
    },
    async fetchRecentAttachments(opts): Promise<readonly OmniboxRecentAttachment[]> {
      const limit = opts?.limit && opts.limit > 0 ? Math.floor(opts.limit) : MAX_RECENT_ATTACHMENTS;
      const qs = new URLSearchParams({ limit: String(limit) });
      const res = await fetchImpl(`/api/attachments/recent?${qs.toString()}`, {
        method: 'GET',
        headers: { accept: 'application/json' },
        cache: 'no-store',
        ...(opts?.signal ? { signal: opts.signal } : {}),
      });
      const json: unknown = await res.json().catch(() => ({}));
      const obj = isRecord(json) ? json : {};
      if (!res.ok || !Array.isArray(obj['items'])) {
        throw toAttachmentSourceError(res.status, obj, `Failed to load recent attachments (${res.status}).`);
      }
      return Object.freeze(
        obj['items'].flatMap((raw) => {
          const parsed = parseRecentAttachment(raw);
          return parsed ? [parsed] : [];
        }),
      );
    },
    async checkBlobExists(blobId: string, sig?: AbortSignal): Promise<boolean> {
      if (!BLOB_ID_RE.test(blobId)) return false;
      const res = await fetchImpl(`/api/blobs/${blobId}`, {
        method: 'HEAD',
        cache: 'no-store',
        ...(sig ? { signal: sig } : {}),
      });
      if (res.status === 404 || res.status === 410) return false;
      if (!res.ok) {
        throw new AttachmentSourceError(`Could not verify attachment (${res.status}).`, {
          status: res.status,
          code: 'unavailable',
        });
      }
      return true;
    },
    async fetchAttachmentSources(): Promise<readonly OmniboxAttachmentSource[]> {
      const res = await fetchImpl('/api/attachments/sources', {
        method: 'GET',
        headers: { accept: 'application/json' },
      });
      const json: unknown = await res.json().catch(() => ({}));
      const obj = isRecord(json) ? json : {};
      if (!res.ok || !Array.isArray(obj['sources'])) {
        throw toAttachmentSourceError(res.status, obj, `Failed to load attachment sources (${res.status}).`);
      }
      return Object.freeze(
        obj['sources'].flatMap((raw) => {
          const parsed = parseAttachmentSourceDescriptor(raw);
          return parsed ? [parsed] : [];
        }),
      );
    },
    async listAttachmentSourceItems(source, query): Promise<AttachmentSourceListResult> {
      const qs = new URLSearchParams();
      if (query.path) qs.set('path', query.path);
      if (query.query) qs.set('q', query.query);
      if (query.limit > 0) qs.set('limit', String(query.limit));
      const base = `/api/attachments/sources/${encodeURIComponent(source.plugin)}/${encodeURIComponent(source.id)}/items`;
      const url = qs.size > 0 ? `${base}?${qs.toString()}` : base;
      const res = await fetchImpl(url, {
        method: 'GET',
        headers: { accept: 'application/json' },
        ...(query.signal ? { signal: query.signal } : {}),
      });
      const json: unknown = await res.json().catch(() => ({}));
      const obj = isRecord(json) ? json : {};
      if (!res.ok || obj['ok'] === false) {
        throw toAttachmentSourceError(res.status, obj, `Could not list items (${res.status}).`);
      }
      const items: AttachmentSourceItem[] = Array.isArray(obj['items'])
        ? obj['items'].filter(isRecord).flatMap((it) => {
            const id = typeof it['id'] === 'string' ? it['id'] : '';
            const label = typeof it['label'] === 'string' ? it['label'] : id;
            const kind = it['kind'] === 'dir' ? 'dir' : (it['kind'] === 'file' ? 'file' : null);
            if (!id || !kind) return [];
            const subtitle = typeof it['subtitle'] === 'string' && it['subtitle'] ? it['subtitle'] : undefined;
            const sizeBytes = typeof it['size_bytes'] === 'number' && Number.isFinite(it['size_bytes'])
              ? it['size_bytes']
              : (typeof it['sizeBytes'] === 'number' && Number.isFinite(it['sizeBytes']) ? it['sizeBytes'] : undefined);
            const mimeType = typeof it['mime_type'] === 'string' && it['mime_type']
              ? it['mime_type']
              : (typeof it['mimeType'] === 'string' && it['mimeType'] ? it['mimeType'] : undefined);
            return [Object.freeze({
              id,
              label,
              ...(subtitle ? { subtitle } : {}),
              kind,
              ...(sizeBytes !== undefined ? { sizeBytes } : {}),
              ...(mimeType ? { mimeType } : {}),
            })];
          })
        : [];
      const parentPath = typeof obj['parentPath'] === 'string'
        ? obj['parentPath']
        : (typeof obj['parent_path'] === 'string' ? obj['parent_path'] : null);
      return Object.freeze({
        path: typeof obj['path'] === 'string' ? obj['path'] : '',
        parentPath,
        items: Object.freeze(items),
        truncated: obj['truncated'] === true,
      });
    },
    async attachSourceItem(source, itemId, sig): Promise<OmniboxAttachment> {
      const url = `/api/attachments/sources/${encodeURIComponent(source.plugin)}/${encodeURIComponent(source.id)}/attach`;
      const res = await fetchImpl(url, {
        method: 'POST',
        headers: { 'content-type': 'application/json', accept: 'application/json' },
        body: JSON.stringify({ item_id: itemId }),
        ...(sig ? { signal: sig } : {}),
      });
      const json: unknown = await res.json().catch(() => ({}));
      const obj = isRecord(json) ? json : {};
      const blobId = typeof obj['id'] === 'string' ? obj['id'] : (typeof obj['blobId'] === 'string' ? obj['blobId'] : '');
      if (!res.ok || !blobId) {
        throw toAttachmentSourceError(res.status, obj, `Could not attach item (${res.status}).`);
      }
      return Object.freeze({
        blobId,
        name: typeof obj['filename'] === 'string' ? obj['filename'] : (itemId.split('/').pop() || 'attachment'),
        mime: typeof obj['mime_type'] === 'string' ? obj['mime_type'] : 'application/octet-stream',
        size: typeof obj['size_bytes'] === 'number' ? obj['size_bytes'] : 0,
      });
    },
    async uploadSourceAttachment(source, file, sig): Promise<OmniboxAttachment> {
      if (file.size > MAX_SOURCE_ATTACHMENT_BYTES) {
        throw new AttachmentSourceError(`${file.name || 'File'} exceeds 2 MiB attachment limit.`, {
          status: 413,
          code: 'too_large',
          reason: 'too_large',
        });
      }
      const qs = new URLSearchParams({ filename: file.name || 'attachment' });
      const url = `/api/attachments/sources/${encodeURIComponent(source.plugin)}/${encodeURIComponent(source.id)}/upload?${qs.toString()}`;
      const res = await fetchImpl(url, {
        method: 'POST',
        headers: {
          'content-type': file.type || 'application/octet-stream',
          accept: 'application/json',
        },
        body: file,
        ...(sig ? { signal: sig } : {}),
      });
      const json: unknown = await res.json().catch(() => ({}));
      const obj = isRecord(json) ? json : {};
      const blobId = typeof obj['id'] === 'string' ? obj['id'] : (typeof obj['blobId'] === 'string' ? obj['blobId'] : '');
      if (!res.ok || !blobId) {
        throw toAttachmentSourceError(res.status, obj, `Upload failed (${res.status}).`);
      }
      return Object.freeze({
        blobId,
        name: typeof obj['filename'] === 'string' ? obj['filename'] : (file.name || 'attachment'),
        mime: typeof obj['mime_type'] === 'string' ? obj['mime_type'] : (file.type || 'application/octet-stream'),
        size: typeof obj['size_bytes'] === 'number' ? obj['size_bytes'] : file.size,
      });
    },
    async submitFeedback(req: FeedbackSubmitRequest): Promise<FeedbackSubmitOutcome> {
      try {
        const res = await fetchImpl('/api/feedback', {
          method: 'POST',
          headers: {
            'content-type': 'application/json',
            'idempotency-key': req.clientOpId,
          },
          body: JSON.stringify({
            title: req.title,
            body: req.body,
            images: req.images,
            client_op_id: req.clientOpId,
            ...(req.context !== null ? { context: req.context } : {}),
          }),
        });
        const json: unknown = await res.json().catch(() => ({}));
        const obj = isRecord(json) ? json : {};
        const retryAfterMs = parseRetryAfterMs(res.headers.get('retry-after'));
        if (res.status === 202) {
          return {
            ok: false,
            retryable: true,
            status: 202,
            message: 'Feedback pending',
            ...(retryAfterMs !== undefined ? { retryAfterMs } : {}),
          };
        }
        if (res.ok) {
          const id = typeof obj['id'] === 'string' ? obj['id'] : 'saved';
          const taskId = typeof obj['task_id'] === 'string' ? obj['task_id'] : undefined;
          const seq = typeof obj['seq'] === 'number' && Number.isSafeInteger(obj['seq']) ? obj['seq'] : undefined;
          return {
            ok: true,
            id,
            ...(taskId ? { taskId } : {}),
            ...(seq !== undefined ? { seq } : {}),
            ...(typeof obj['deduped'] === 'boolean' ? { deduped: obj['deduped'] } : {}),
          };
        }
        const message = typeof obj['error'] === 'string' ? obj['error'] : `Feedback failed (${res.status})`;
        const code = typeof obj['code'] === 'string' ? obj['code'] : undefined;
        const retryable = res.status === 408 || res.status === 429 || res.status >= 500;
        return {
          ok: false,
          retryable,
          status: res.status,
          message,
          ...(code ? { code } : {}),
          ...(retryAfterMs !== undefined ? { retryAfterMs } : {}),
        };
      } catch (err) {
        return {
          ok: false,
          retryable: isNetworkError(err),
          status: 0,
          message: err instanceof Error ? err.message : String(err),
        };
      }
    },
    async fetchBootstrap(bootOpts) {
      const includeMessages = bootOpts?.includeMessages !== false;
      const reads: Record<string, unknown>[] = [{ Nodes: { tags: ['actor', 'agent'] } }];
      if (includeMessages) reads.push({ Nodes: { tags: ['message'], limit: 500 } });
      const res = await fetchImpl('/api/read', {
        method: 'POST',
        cache: 'no-store',
        headers: { 'content-type': 'application/json', accept: 'application/json' },
        body: JSON.stringify({ Snapshot: { reads } }),
      });
      if (!res.ok) return { mentions: [], messages: [] };
      const seqHdr = res.headers.get('x-imp-store-seq')?.trim() ?? '';
      const lastSeq = /^\d+$/.test(seqHdr) && Number.isSafeInteger(Number(seqHdr)) ? Number(seqHdr) : undefined;
      const json: unknown = await res.json().catch(() => ({}));
      const snap = isRecord(json) && isRecord(json['Snapshot']) ? json['Snapshot'] : null;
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

      return {
        ...(lastSeq !== undefined ? { lastSeq } : {}),
        mentions,
        messages,
        ...(hasMoreMessages ? { hasMoreMessages: true } : {}),
      };
    },
    async fetchOlderMessages(req): Promise<WorkbenchFeedPage> {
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
      const bid = rc && typeof rc['before_id'] === 'string' && rc['before_id'].trim() ? rc['before_id'].trim() : '';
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
        if (!res.ok) return { enabled: [], disabled: [], ok: false };
        const json: unknown = await res.json().catch(() => null);
        if (!isRecord(json)) return { enabled: [], disabled: [], ok: false };
        return { ...parseWorkbenchPluginManifest(json, client), ok: true };
      } catch {
        return { enabled: [], disabled: [], ok: false };
      }
    },
    fetchPendingApprovals(opts): Promise<ApprovalFetchResult> {
      return fetchPendingApprovalsHttp(fetchImpl, opts);
    },
    respondApproval(input): Promise<ApprovalRespondOutcome> {
      return respondApprovalHttp(fetchImpl, input);
    },
    async refreshModels(): Promise<ModelsRefreshEnqueueResult> {
      try {
        const res = await fetchImpl('/api/models/refresh', {
          method: 'POST',
          headers: { 'content-type': 'application/json' },
          body: JSON.stringify({ force: true }),
        });
        const json: unknown = await res.json().catch(() => ({}));
        if (!res.ok) {
          const msg =
            isRecord(json) && typeof json['error'] === 'string' && json['error'].trim()
              ? json['error'].trim()
              : `Could not refresh model quota (HTTP ${res.status}).`;
          return { ok: false, error: msg };
        }
        const ev = isRecord(json) && isRecord(json['event']) ? json['event'] : null;
        const seq = ev && typeof ev['seq'] === 'number' && Number.isFinite(ev['seq']) ? ev['seq'] : undefined;
        return seq !== undefined ? { ok: true, seq } : { ok: true };
      } catch (err) {
        return { ok: false, error: err instanceof Error && err.message ? err.message : 'Could not refresh model quota.' };
      }
    },
    subscribeEvents(handlers, sig): void {
      if (sig.aborted) return;
      const es = client.openSse('/api/events', { signal: sig });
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
      // `ui/src/sse.rs` emits named `store_event`, `plugin_status`, and `resync` SSE frames (never unnamed default events).
      es.addEventListener('store_event', handleFrame);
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
    },
  };
}

function readInsetKbPx(doc: Document, win: Window | null, el: HTMLElement): number {
  const elInline = Number.parseFloat(el.style.getPropertyValue('--imp-inset-kb'));
  const rootInline = Number.parseFloat(doc.documentElement.style.getPropertyValue('--imp-inset-kb'));
  const inlineMax = Math.max(Number.isFinite(elInline) ? elInline : 0, Number.isFinite(rootInline) ? rootInline : 0);
  if (inlineMax > 0) return inlineMax;
  if (win) {
    const computedVal = win.getComputedStyle(el).getPropertyValue('--imp-inset-kb').trim();
    const parsed = Number.parseFloat(computedVal);
    if (Number.isFinite(parsed) && parsed > 0) return parsed;
    const vv = win.visualViewport;
    if (vv && win.innerWidth < MOBILE_BREAKPOINT_PX && Math.abs((vv.scale || 1) - 1) < 0.05) {
      const delta = Math.round(win.innerHeight - vv.height);
      if (delta >= VK_HEIGHT_THRESHOLD_PX) return delta;
    }
  }
  return 0;
}

const CORE_SLASH_ALIASES: readonly SlashAliasSpec[] = [
  { slash: 'chat', title: '/chat', commandId: 'workbench.view.chat', description: 'Switch to Omni-Chat', icon: 'message-circle', requiresPlugin: 'swarm' },
  {
    slash: 'tasks',
    title: '/tasks',
    commandId: 'workbench.view.tasks',
    description: 'Open Tasks view',
    icon: 'check-square',
    requiresPlugin: 'tasks',
    parseArgs: (raw: string) => {
      const focus = raw.trim();
      return focus ? { focus } : {};
    },
  },
  { slash: 'back', title: '/back', commandId: 'workbench.nav.back', description: 'Navigate back or close thread', icon: 'arrow-left' },
  {
    slash: 'flywheel',
    title: '/flywheel',
    commandId: 'workbench.view.flywheel',
    description: 'Open Flywheel pipeline dashboard',
    icon: 'pinwheel',
    requiresPlugin: 'flywheel',
    parseArgs: (raw: string) => {
      const arg = raw.trim().toLowerCase();
      if (arg === '6h' || arg === '24h' || arg === '4d' || arg === '7d') return { window: arg };
      return arg ? { scope: arg } : {};
    },
  },
  {
    slash: 'quota',
    title: '/quota',
    commandId: 'workbench.view.quota',
    description: 'Open Quota view',
    icon: 'gauge',
    requiresPlugin: 'models',
    parseArgs: (raw: string) => {
      const arg = raw.trim().toLowerCase();
      if (arg === 'models' || arg === 'all' || arg === 'slots' || arg === 'guardrails') return { tab: arg };
      if (arg === 'guardrail') return { tab: 'guardrails' };
      return {};
    },
  },
  {
    slash: 'guardrails',
    title: '/guardrails',
    commandId: 'workbench.view.quota',
    description: 'Open shared-slot Guardrails view',
    icon: 'shield-alert',
    requiresPlugin: 'models',
    parseArgs: (raw: string) => {
      const focus = raw.trim();
      return focus ? { tab: 'guardrails', focus } : { tab: 'guardrails' };
    },
  },
  {
    slash: 'agents',
    title: '/agents',
    commandId: 'workbench.view.agents',
    description: 'Open Agents view',
    icon: 'cat',
    requiresPlugin: 'swarm',
    parseArgs: (raw: string) => (raw ? { status: raw.toLowerCase() } : {}),
  },
  {
    slash: 'settings',
    title: '/settings',
    commandId: 'workbench.view.settings',
    description: 'Open Settings',
    icon: 'settings',
    parseArgs: (raw: string) => (raw ? { section: raw } : {}),
  },
  { slash: 'feedback', title: '/feedback', commandId: 'workbench.feedback.open', description: 'Send feedback with masked screenshot', icon: 'message-square-warning', requiresPlugin: 'feedback' },
  {
    slash: 'find',
    title: '/find',
    commandId: 'workbench.chat.find',
    description: 'Filter Omni-Chat messages',
    icon: 'search',
    requiresPlugin: 'swarm',
    parseArgs: (raw: string) => ({ q: raw }),
  },
  {
    slash: 'theme',
    title: '/theme',
    commandId: 'workbench.theme.set',
    description: 'Switch theme or color scheme (default, warm-paper, terminal, terminal-one-dark, light, dark, system)',
    icon: 'sun',
    parseArgs: (raw: string) => (raw ? { value: raw.toLowerCase() } : {}),
  },
  {
    slash: 'focus',
    title: '/focus',
    commandId: 'workbench.focus.set',
    description: 'Focus a view or pane (chat, quota, guardrails, agents, settings, omnibox)',
    icon: 'eye',
    parseArgs: (raw: string) => (raw ? { target: raw.toLowerCase() } : {}),
  },
  {
    slash: 'contrast',
    title: '/contrast',
    commandId: 'workbench.contrast.set',
    description: 'Switch contrast (normal, more, system)',
    icon: 'info',
    parseArgs: (raw: string) => (raw ? { value: raw.toLowerCase() } : {}),
  },
  {
    slash: 'density',
    title: '/density',
    commandId: 'workbench.density.set',
    description: 'Switch density (compact, default, comfortable)',
    icon: 'code',
    parseArgs: (raw: string) => (raw ? { value: raw.toLowerCase() } : {}),
  },
  {
    slash: 'motion',
    title: '/motion',
    commandId: 'workbench.motion.set',
    description: 'Switch motion (system, reduce, full)',
    icon: 'refresh-cw',
    parseArgs: (raw: string) => (raw ? { value: raw.toLowerCase() } : {}),
  },
  {
    slash: 'model',
    title: '/model',
    commandId: 'workbench.model.set',
    description: 'Set default model or open model settings',
    icon: 'terminal',
    requiresPlugin: 'models',
    parseArgs: (raw: string) => (raw ? { model: raw } : {}),
  },
  {
    slash: 'layout',
    title: '/layout reset',
    commandId: 'workbench.layout.command',
    description: 'Manage workspace layout (reset, swap, float)',
    icon: 'edit',
    parseArgs: (raw: string) => {
      const t = raw.trim().toLowerCase();
      if (t === '' || t === 'reset' || t === 'swap' || t === 'float') return { action: t || 'reset' };
      return null;
    },
  },
  { slash: 'swap', title: '/swap', commandId: 'workbench.layout.swap', description: 'Swap Chat feed and thread panes', icon: 'arrow-right' },
  { slash: 'float', title: '/float', commandId: 'workbench.layout.float', description: 'Toggle floating thread pane', icon: 'edit' },
  { slash: 'refresh', title: '/refresh', commandId: 'workbench.refresh', description: 'Refresh active surface', icon: 'refresh-cw' },
  { slash: 'reload', title: '/reload', commandId: 'workbench.reload', description: 'Reload UI and clear stale caches', icon: 'refresh-cw' },
  { slash: 'mark-read', title: '/mark-read', commandId: 'workbench.chat.mark_read', description: 'Clear unread mention indicator', icon: 'check', requiresPlugin: 'swarm' },
  { slash: 'undo', title: '/undo', commandId: 'ui.undo', description: 'Undo last reversible change', icon: 'arrow-left' },
  { slash: 'redo', title: '/redo', commandId: 'ui.redo', description: 'Redo last undone change', icon: 'arrow-right' },
];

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
  const hasNativeAuth = isNativeHost && platformAdapter.capabilities.has(AUTH_SESSION_CAPABILITY);
  const hasShellWarm = platformAdapter.capabilities.has(SHELL_WARM_CAPABILITY);
  const hasSwitcher = platformAdapter.capabilities.has(SWITCHER_CAPABILITY);
  let signedOut = false;
  const nativeRefreshSession = hasNativeAuth
    ? createSingleFlightRefresh(() => (signedOut ? Promise.resolve(false) : platformAdapter.auth.refreshSession()))
    : undefined;
  const metaBasePath = (doc.querySelector('meta[name="imp-base-path"]')?.getAttribute('content') ?? '')
    .trim()
    .replace(/\/+$/, '');
  const metaInstanceId = doc.querySelector('meta[name="imp-instance-id"]')?.getAttribute('content')?.trim() ?? '';
  const client = options.client ?? (nativeRefreshSession || metaBasePath
    ? createImpClient({
        ...(metaBasePath ? { baseUrl: metaBasePath } : {}),
        ...(metaInstanceId ? { instanceId: metaInstanceId } : {}),
        auth: nativeRefreshSession
          ? { kind: 'cookie', refreshSession: nativeRefreshSession }
          : { kind: 'cookie' },
      })
    : getDefaultImpClient());
  const httpBackend = createHttpWorkbenchBackend(client);
  const backend: WorkbenchBackend = {
    ...httpBackend,
    ...options.backend,
    settings: options.backend?.settings ?? httpBackend.settings,
  };
  const urlDriver = options.url ?? (win ? createBrowserUrlDriver(win) : createMemoryUrlDriver());
  const rawInitialSearch = urlDriver.read();
  const initialSearch = stripStaleMvpLayoutParam(rawInitialSearch);
  if (initialSearch !== rawInitialSearch) {
    urlDriver.write(initialSearch, 'replace');
  }
  const hadExplicitView = initialSearch.has('view');

  const params = signal<WorkbenchParams>(parseWorkbenchParams(initialSearch));
  const view = computed<WorkbenchViewId>(() => params.value.view);
  const thread = computed<string>(() => params.value.thread);
  interface FeedScrollHost extends HTMLElement {
    saveScroll?: () => FeedScrollState | null;
    restoreScroll?: (state?: FeedScrollState | null) => boolean;
  }
  interface NavStackEntry {
    readonly params: WorkbenchParams;
    readonly scrollTop: number | null;
    readonly feedState: FeedScrollState | null;
  }
  const navStack = signal<readonly NavStackEntry[]>([]);
  const hasDetailRoute = (p: WorkbenchParams): boolean =>
    (p.view === 'chat' && p.thread.length > 0)
    || (p.view === 'tasks' && (p.task.length > 0 || p.focus.length > 0))
    || (p.view === 'flywheel' && (p.focus.length > 0 || p.scope.length > 0))
    || (p.view === 'agents' && (p.agent.length > 0 || p.human.length > 0 || p.focus.length > 0))
    || (p.view === 'quota' && (p.focus.length > 0 || p.pool.length > 0 || p.model.length > 0))
    || (p.view === 'settings' && p.section.length > 0);
  const canGoBack = computed<boolean>(
    () => navStack.value.length > 0 || hasDetailRoute(params.value),
  );
  const chipDismissed = signal<boolean>(false);
  const unreadMention = signal<boolean>(false);
  const shellUnread = createShellUnreadTracker();
  const shellUnreadCount = signal<number>(0);
  const shellUnreadMentionCount = signal<number>(0);
  const pluginChatUnread = signal<number | null>(null);
  const pluginChatMentions = signal<number | null>(null);
  const chatUnreadCount = computed<number>(() => (
    disabledPlugins.value.includes('swarm') ? 0 : (pluginChatUnread.value ?? shellUnreadCount.value)
  ));
  const chatUnreadMentionCount = computed<number>(() => (
    disabledPlugins.value.includes('swarm')
      ? 0
      : (pluginChatUnread.value !== null ? (pluginChatMentions.value ?? 0) : shellUnreadMentionCount.value)
  ));
  let fallbackFeedScroll: HTMLElement | null = null;
  let fallbackFeedAtBottom = true;
  const isFallbackFeedAtBottom = (): boolean => {
    const sc = fallbackFeedScroll;
    if (!sc || !sc.isConnected) return true;
    if (sc.clientHeight <= 0) return fallbackFeedAtBottom;
    return sc.scrollHeight - sc.clientHeight - sc.scrollTop <= 24;
  };
  const syncShellUnread = (next: number): void => {
    if (shellUnreadCount.peek() !== next) shellUnreadCount.value = next;
    const nextMentions = shellUnread.mentionCount;
    if (shellUnreadMentionCount.peek() !== nextMentions) shellUnreadMentionCount.value = nextMentions;
  };
  const clearShellUnreadIfReading = (targetView: WorkbenchViewId): void => {
    if (targetView === 'chat' && isFallbackFeedAtBottom()) {
      const p = params.peek();
      syncShellUnread(shellUnread.clearChannel(p.channel, p.thread));
    }
  };
  const feedbackEnabled = signal<boolean>(true);
  const feedbackIncludeShot = signal<boolean>(true);
  const pendingRestartKeys = signal<readonly string[]>([]);
  const pendingRestartCount = computed<number>(() => pendingRestartKeys.value.length);
  const settingsSnapshot = signal<SettingsSnapshot | null>(null);
  const sanitizeViewerUserName = (raw: string | null | undefined): string => {
    const clean = (raw ?? '').trim().replace(/^@+/, '').replace(/^(?:human|agent):/i, '').trim();
    return clean;
  };
  const safeLocalStorage = (() => { try { return win?.localStorage ?? null; } catch { return null; } })();
  const safeSessionStorage = (() => { try { return win?.sessionStorage ?? null; } catch { return null; } })();
  const instanceId = normalizeInstanceId(metaInstanceId || client.instanceId);
  const basePath = metaBasePath;
  const isHotReload = doc.querySelector('meta[name="imp-hot-reload"]')?.getAttribute('content')?.trim() === '1';
  const isStaticShell = doc.querySelector('meta[name="imp-static-shell"]')?.getAttribute('content')?.trim() === '1';
  const rawSchemaMeta = Number(doc.querySelector('meta[name="imp-schema-version"]')?.getAttribute('content') ?? '');
  const initialSchemaMeta = !isStaticShell && Number.isSafeInteger(rawSchemaMeta) && rawSchemaMeta > 0
    ? rawSchemaMeta
    : undefined;
  const bootSession = readBootSession(safeLocalStorage, instanceId);
  const inlinePluginManifest =
    options.loadPlugins !== false && !options.backend?.fetchPluginManifest
      ? readInlinePluginManifest(doc, client)
      : null;
  const userNameMetaEl = doc.querySelector('meta[name="imp-user-name"]');
  const viewerFromHeader = userNameMetaEl?.getAttribute('data-source') === 'header';
  const initialUserNameMeta = sanitizeViewerUserName(userNameMetaEl?.getAttribute('content'))
    || sanitizeViewerUserName(inlinePluginManifest?.userName)
    || (isStaticShell ? sanitizeViewerUserName(bootSession?.userName) : '');
  const viewerUserName = signal<string>(initialUserNameMeta);
  let authRequired = inlinePluginManifest?.authRequired ?? bootSession?.authRequired ?? false;
  const authRequiredSig = signal<boolean>(authRequired);
  const setAuthRequired = (next: boolean): void => {
    authRequired = next;
    if (authRequiredSig.peek() !== next) authRequiredSig.value = next;
  };
  const swShellState = signal<WorkbenchSwShellState>(
    isHotReload
      ? { phase: 'skipped', uiVersion: null, reason: 'hot_reload' }
      : (options.connectEvents === false || options.backend !== undefined || !win?.navigator?.serviceWorker)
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
  const principalHash = isStaticShell && !userNameMetaEl && !inlinePluginManifest?.userName && bootSession?.principalHash
    ? bootSession.principalHash
    : computePrincipalHash(initialUserNameMeta, authRequired);
  let knownSchemaVersion = initialSchemaMeta ?? bootSession?.schemaVersion ?? 1;
  let knownBootUrl = bootSession?.bootUrl ?? '';
  let swHandle: SwHandle | null = null;
  let stagedSwVersion: string | null = null;
  let triggerSwPrecache: ((forceFetch?: boolean) => Promise<void>) | null = null;
  let iosWarmer: IosShellWarmer<WorkbenchPluginManifest> | null = null;
  let nativeBridge: NativePlatformBridge | null = null;
  let approvals: WorkbenchApprovalsController | null = null;
  let stopApprovalsLink: (() => void) | null = null;
  let stopQueuedCountEffect: (() => void) | null = null;
  let lastReloadTriggered = false;
  let offlineCache: OfflineCache | null = null;
  let idbStorage: IdbStorage | null = null;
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
  const initialDisabledMeta = (doc.querySelector('meta[name="imp-disabled-plugins"]')?.getAttribute('content') ?? '')
    .split(',')
    .map((s) => s.trim())
    .filter((s) => s.length > 0);
  const disabledPlugins = signal<readonly string[]>(Object.freeze(initialDisabledMeta));
  const FEEDBACK_DESTINATION_STORAGE_KEY = 'imp.wb.feedback_destination.v1';
  const readCachedFeedbackDestination = (): boolean => {
    try { return win?.localStorage?.getItem(FEEDBACK_DESTINATION_STORAGE_KEY) === '1'; } catch { return false; }
  };
  let feedbackPluginEnabled = !initialDisabledMeta.includes('feedback');
  if (!feedbackPluginEnabled) feedbackEnabled.value = readCachedFeedbackDestination();
  const syncPhase = signal<'live' | 'reconnecting' | 'offline'>(
    win?.navigator && win.navigator.onLine === false ? 'offline' : 'live',
  );
  let sseLive = false;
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
  const initialBuildMeta = doc.querySelector('meta[name="imp-ui-build-id"]')?.getAttribute('content')?.trim() ?? '';
  const initialManifestMeta = doc.querySelector('meta[name="imp-asset-manifest"]')?.getAttribute('content')?.trim() ?? '';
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
      const cssId = typeof d['css_build_id'] === 'string' ? d['css_build_id'].trim() : '';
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
  let feedbackOpenPeek: () => boolean = () => false;
  let omniboxHostEl: HTMLElement | null = null;

  const isUserBusyForReload = (): boolean => {
    // On native iOS, stage newer ui_versions in the background and light the refresh pip
    // instead of force-reloading mid-drain or mid-edit (specs/mobile-native.md §3.3).
    if (hasShellWarm && !isHotReload) return true;
    if (feedbackOpenPeek()) return true;
    const openModal = doc.querySelector(
      'dialog[open], imp-dialog[open], imp-confirm-gate[open], imp-drawer[open], [role="dialog"]:not([hidden])',
    );
    if (openModal) return true;
    const ae = doc.activeElement;
    if (ae instanceof HTMLElement) {
      if (omniboxHostEl?.contains(ae)) return true;
      const tag = ae.tagName;
      if (tag === 'INPUT' || tag === 'TEXTAREA' || ae.isContentEditable) return true;
    }
    const omniInput = omniboxHostEl?.querySelector<HTMLInputElement | HTMLTextAreaElement>('textarea, input');
    if (omniInput && omniInput.value.trim().length > 0) return true;
    return false;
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
    isBusy: isUserBusyForReload,
    flushDraft: () => {
      omniboxRef?.flushActiveDraft();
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
      if (!offlineNow && ((swHandle?.supported && !stagedSwVersion) || hasShellWarm) && !isHotReload) {
        try {
          const r = await client.fetch('/api/version', { cache: 'no-store', signal: ac.signal });
          if (r.ok) {
            const d: unknown = await r.json().catch(() => null);
            const srv = isRecord(d) && typeof d['ui_build_id'] === 'string' ? d['ui_build_id'].trim() : '';
            if (srv && srv !== hotReload.loadedBuildId()) newerUnstaged = true;
          } else {
            offlineNow = true;
          }
        } catch {
          offlineNow = true;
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
        stagedVersion: stagedSwVersion,
        ...(swHandle ? { activateVersion: (v: string) => swHandle!.activate(v) } : {}),
        preserveV2: !isHotReload && !newerUnstaged && Boolean(swHandle?.supported),
        instanceId,
        reload: doReload,
      });
    },
    storageKey: wbStorageKey(instanceId, 'lastAutoReloadBuildId'),
    isOffline: isClientOffline,
    onServerBuild: (ver) => {
      if (triggerSwPrecache) void triggerSwPrecache(true);
      iosWarmer?.schedule({ reason: 'version_change', forceFetch: true, hintUiVersion: ver });
    },
    updateAvailable: updateAvailableBuildId,
    storage: safeSessionStorage,
    fetchVersion: async () => {
      const info = await fetchServerVersion();
      if (!info) return null;
      return info.cssBuildId ? { uiBuildId: info.uiBuildId, cssBuildId: info.cssBuildId } : { uiBuildId: info.uiBuildId };
    },
  });

  observeServiceWorkerUpdates({
    serviceWorker: win?.navigator?.serviceWorker ?? null,
    isCurrentVersion: (ver) =>
      ver === hotReload.loadedBuildId() ||
      (initialBuildMeta.length > 0 && ver === initialBuildMeta) ||
      (initialManifestMeta.length > 0 && ver === initialManifestMeta),
    onUpdateReady: (ver) => {
      stagedSwVersion = ver;
      updateAvailableBuildId.value = ver;
    },
    signal: ac.signal,
  });

  const widgetRegistry = signal<Readonly<Record<string, WorkbenchWidgetMount>>>(Object.freeze({}));
  const pluginsSettled = signal<boolean>(options.loadPlugins === false);
  const bootstrapSettled = signal<boolean>(false);
  const chromeSlots = signal<readonly ChromeSlotContribution[]>([]);
  const extraProviders = signal<readonly OmniboxProvider[]>([]);
  const explicitMentions = signal<boolean>(options.initialMentions !== undefined);
  const manifestAttachmentSources = signal<readonly OmniboxAttachmentSource[]>(Object.freeze([]));
  const pluginAttachmentSources = signal<readonly OmniboxAttachmentSource[]>(Object.freeze([]));
  const attachmentSources = computed(() =>
    mergeAttachmentSources(manifestAttachmentSources.value, pluginAttachmentSources.value, disabledPlugins.value),
  );
  let attSourcesSeq = 0;
  const canFetchAttachmentSources =
    options.loadPlugins !== false || typeof options.backend?.fetchAttachmentSources === 'function';
  const refreshAttachmentSources = async (): Promise<void> => {
    if (!canFetchAttachmentSources || ac.signal.aborted) return;
    const seq = ++attSourcesSeq;
    try {
      const next = await backend.fetchAttachmentSources();
      if (ac.signal.aborted || seq !== attSourcesSeq) return;
      let nextDisabled: readonly string[] | null = null;
      if (pluginAttachmentSources.peek().length > 0 && options.loadPlugins !== false && !options.backend?.fetchAttachmentSources) {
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
  const feedMessages = signal<readonly FeedMessageItem[]>([]);
  const feedHasMore = signal<boolean>(false);
  const feedBootstrapCapped = signal<boolean>(false);
  let feedOlderCursor: WorkbenchFeedCursor | null = null;
  let feedOlderGen = 0;
  let feedOlderAc: AbortController | null = null;
  const mergeOlderFeedMessages = (incoming: readonly FeedMessageItem[]): number => {
    if (incoming.length === 0) return 0;
    const cur = feedMessages.peek();
    const seen = new Set(cur.map((m) => m.id));
    const added: FeedMessageItem[] = [];
    for (const m of incoming) {
      if (!seen.has(m.id)) { seen.add(m.id); added.push(m); }
    }
    if (added.length === 0) return 0;
    const next = [...added, ...cur];
    next.sort(compareFeedMessages);
    feedMessages.value = next;
    return added.length;
  };
  const agentMentionNodeIds = new Map<string, string>();
  const removeFeedMessage = (id: string): void => {
    const cur = feedMessages.peek();
    if (cur.length === 0 || !cur.some((m) => m.id === id)) return;
    feedMessages.value = cur.filter((m) => m.id !== id);
  };
  const upsertFeedMessage = (raw: unknown): void => {
    const parsed = parseFeedMessage(raw, viewerUserName.peek() || undefined);
    if (!parsed) {
      if (isRecord(raw) && typeof raw['id'] === 'string') removeFeedMessage(raw['id']);
      return;
    }
    const cur = feedMessages.peek();
    const idx = cur.findIndex((m) => m.id === parsed.id);
    if (idx >= 0) {
      const prev = cur[idx]!;
      const nextItem = parsed.createdMs === 0 && prev.createdMs > 0
        ? Object.freeze({ ...parsed, createdMs: prev.createdMs })
        : parsed;
      if (nextItem !== parsed && genericHumanFeedMessages.has(parsed)) {
        genericHumanFeedMessages.add(nextItem);
      }
      if (
        prev.author === nextItem.author &&
        prev.body === nextItem.body &&
        prev.threadId === nextItem.threadId &&
        prev.replyTo === nextItem.replyTo &&
        prev.createdMs === nextItem.createdMs &&
        Boolean(prev.streaming) === Boolean(nextItem.streaming)
      ) {
        return;
      }
      const next = [...cur];
      next[idx] = nextItem;
      next.sort(compareFeedMessages);
      feedMessages.value = next;
      return;
    }
    const next = [...cur, parsed];
    next.sort(compareFeedMessages);
    feedMessages.value = next;
  };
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
    liveOpts?: { readonly isLive: boolean; readonly alreadyExisted?: boolean },
  ): void => {
    if (node.deleted) {
      removeFeedMessage(node.id);
      removeAgentMention(node.id);
      syncShellUnread(shellUnread.remove(node.id));
      return;
    }
    if (liveOpts?.isLive && pluginChatUnread.peek() === null && !disabledPlugins.peek().includes('swarm')) {
      const p = params.peek();
      const viewer = viewerUserName.peek();
      syncShellUnread(shellUnread.observe(node, {
        activeChannel: p.channel,
        ...(p.thread ? { activeThread: p.thread } : {}),
        ...(viewer ? { viewerUserName: viewer } : {}),
        isReadingAtBottom: p.view === 'chat' && isFallbackFeedAtBottom(),
        ...(liveOpts.alreadyExisted !== undefined ? { alreadyExisted: liveOpts.alreadyExisted } : {}),
        isChannelVisible: (ch) => {
          if (!ch.startsWith('imp::')) return true;
          const chNode = state.node(`channel:${ch}`).peek();
          if (!chNode || chNode.deleted || !isRecord(chNode.body)) return false;
          const b = chNode.body;
          return b['enabled'] === true && b['show_in_chat'] !== false && b['visible'] !== false;
        },
      }));
    }
    if (node.tags.includes('message')) {
      if (!hasSwarmPlugin()) upsertFeedMessage(node);
    } else {
      removeFeedMessage(node.id);
      if (!node.tags.includes('post')) syncShellUnread(shellUnread.remove(node.id));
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
  const threadOriginButtons = new Map<string, HTMLElement>();

  const focusOmniChord = signal<string>(DEFAULT_FOCUS_OMNI_CHORD);
  const focusOmniInputChord = signal<string>(DEFAULT_FOCUS_OMNI_INPUT_CHORD);
  const openFeedbackChord = signal<string>(DEFAULT_OPEN_FEEDBACK_CHORD);
  const userBindings = signal<Readonly<Record<string, string>>>(Object.freeze({}));

  const recentErrors: string[] = [];
  const pushError = (msg: string): void => {
    const clean = scrubSecrets(msg.trim()).slice(0, 512);
    if (!clean) return;
    if (recentErrors.length >= MAX_RECENT_ERRORS) recentErrors.shift();
    recentErrors.push(clean);
  };

  const confirmSeal: ConfirmSeal = createConfirmSeal();
  const confirmGate = doc.createElement('imp-confirm-gate') as ImpConfirmGate;
  confirmGate.id = 'imp-wb-confirm-gate';
  confirmSeal.seal((intent, sig) => new Promise<boolean>((resolve) => {
    if (sig.aborted) { resolve(false); return; }
    confirmGate.reversibility = 'one-way';
    confirmGate.title = intent.title;
    confirmGate.description = intent.summary;
    confirmGate.confirmLabel = intent.actionLabel ?? 'Confirm';
    confirmGate.cancelLabel = 'Cancel';
    confirmGate.tone = intent.tone === 'danger' ? 'danger' : 'warn';
    const onAbort = (): void => {
      confirmGate.removeEventListener('imp-close', onClose);
      confirmGate.open = false;
      resolve(false);
    };
    const onClose = (ev: Event): void => {
      sig.removeEventListener('abort', onAbort);
      resolve(Boolean((ev as CustomEvent<{ confirmed?: boolean }>).detail?.confirmed));
    };
    confirmGate.addEventListener('imp-close', onClose, { once: true });
    sig.addEventListener('abort', onAbort, { once: true });
    confirmGate.open = true;
  }));

  const settingsVersion = signal<number>(0);
  const quotaVersion = signal<number>(0);
  const catalogVersion = signal<number>(0);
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
  if (inlinePluginManifest) cssRecovery.setManifest(inlinePluginManifest);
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
  const queriedQuotaTables = new Set<string>();
  let initialHeadSeq: number | null = null;

  // O(degree) graph-edge snapshot cache so historical & compacted Store edges (`reply_to`,
  // `mentions`, `about`, `cites`, `produces`, `working_on`) hydrate on first paint and F5 reload
  // and merge cleanly with `state.edges(...)` live & optimistic outbox deltas.
  const edgeSnapOut = new Map<string, Map<string, EdgeItem>>();
  const edgeSnapIn = new Map<string, Map<string, EdgeItem>>();
  const edgeSnapVersion = signal<number>(0);
  let edgeSnapTotal = 0;
  let edgeFetchGen = 0;
  let edgeFetchInflight = 0;
  let edgeStoreUid = '';
  let edgeLoadedSeq = -1;
  let edgeInflightSeq = -2;
  let edgeInflightPromise: Promise<void> | null = null;
  let bootHelloState: 'pending' | 'awaiting_catchup' | 'done' = 'pending';
  let bootHelloSeq = -1;
  let bootHelloUid = '';
  let bootHelloSchema = 0;
  let bootHelloSchemaSync = false;
  const edgeInflightOps: (() => void)[] = [];
  const resetEdgeSeqWatermark = (): void => {
    edgeLoadedSeq = -1;
    edgeInflightSeq = -2;
    edgeInflightPromise = null;
    edgeFetchGen += 1;
  };
  const edgeItemKey = (e: EdgeItem): string => `${e.src}\0${e.kind}\0${e.dst}`;
  const putSnapEdge = (e: EdgeItem): boolean => {
    const k = edgeItemKey(e);
    let om = edgeSnapOut.get(e.src);
    if (!om) { om = new Map(); edgeSnapOut.set(e.src, om); }
    const had = om.has(k);
    om.set(k, e);
    let im = edgeSnapIn.get(e.dst);
    if (!im) { im = new Map(); edgeSnapIn.set(e.dst, im); }
    im.set(k, e);
    if (!had) edgeSnapTotal += 1;
    return !had;
  };
  const delSnapEdge = (src: string, dst?: string, kind?: string): boolean => {
    let changed = false;
    const om = edgeSnapOut.get(src);
    if (om) {
      for (const [k, e] of [...om]) {
        if ((dst === undefined || e.dst === dst) && (kind === undefined || e.kind === kind)) {
          om.delete(k);
          edgeSnapIn.get(e.dst)?.delete(k);
          edgeSnapTotal -= 1;
          changed = true;
        }
      }
      if (om.size === 0) edgeSnapOut.delete(src);
    }
    if (dst === undefined && kind === undefined) {
      const target = /^(?:human|agent|role|node):/.test(src) ? src : `node:${src}`;
      const im = edgeSnapIn.get(target);
      if (im) {
        for (const [k, e] of [...im]) {
          im.delete(k);
          edgeSnapOut.get(e.src)?.delete(k);
          edgeSnapTotal -= 1;
          changed = true;
        }
        edgeSnapIn.delete(target);
      }
    }
    return changed;
  };
  const hydrateEdgeSnapshot = (targetSeq = 0, force = false): Promise<void> => {
    if (ac.signal.aborted) return Promise.resolve();
    if (!force && targetSeq > 0) {
      if (edgeLoadedSeq >= targetSeq) return Promise.resolve();
      if (edgeInflightPromise && edgeInflightSeq >= targetSeq) return edgeInflightPromise;
    } else if (!force && edgeInflightPromise) {
      return edgeInflightPromise;
    }
    const g = ++edgeFetchGen;
    edgeFetchInflight += 1;
    edgeInflightSeq = targetSeq;
    const opsStart = edgeInflightOps.length;
    const run = (async (): Promise<void> => {
      try {
        const res = await client.fetch('/api/read', {
          method: 'POST',
          cache: 'no-store',
          signal: ac.signal,
          headers: { 'content-type': 'application/json' },
          body: JSON.stringify({ Edges: { src: null, dst: null, kind: null } }),
        });
        if (!res.ok || ac.signal.aborted || g !== edgeFetchGen) return;
        const raw: unknown = await res.json();
        if (!isRecord(raw) || !Array.isArray(raw['Edges']) || ac.signal.aborted || g !== edgeFetchGen) return;
        const replay = edgeInflightOps.slice(opsStart);
        const prevByKey = new Map<string, number>();
        for (const om of edgeSnapOut.values()) {
          for (const [k, e] of om) prevByKey.set(k, e.created_at);
        }
        const prevTotal = edgeSnapTotal;
        edgeSnapOut.clear();
        edgeSnapIn.clear();
        edgeSnapTotal = 0;
        for (const item of raw['Edges']) {
          if (!isRecord(item) || typeof item['src'] !== 'string' || typeof item['dst'] !== 'string') continue;
          putSnapEdge({
            src: item['src'],
            dst: item['dst'],
            kind: typeof item['kind'] === 'string' ? item['kind'] : '',
            created_at: typeof item['created_at'] === 'number' ? item['created_at'] : 0,
          });
        }
        for (const fn of replay) fn();
        edgeLoadedSeq = force ? targetSeq : Math.max(edgeLoadedSeq, targetSeq);
        let diff = edgeSnapTotal !== prevTotal;
        if (!diff) {
          for (const om of edgeSnapOut.values()) {
            for (const [k, e] of om) {
              if (prevByKey.get(k) !== e.created_at) { diff = true; break; }
            }
            if (diff) break;
          }
        }
        if (diff) edgeSnapVersion.value = edgeSnapVersion.peek() + 1;
        if (offlineCache) {
          void offlineCache.putPage({
            key: snapPageKey('edges'),
            scopeKey: 'snap',
            kind: 'snap',
            payload: raw['Edges'] as unknown as JsonValue,
            asOfSeq: edgeLoadedSeq,
          }).catch(() => false);
        }
      } catch {
        // Offline or aborted; next hello/resync retries.
      } finally {
        edgeFetchInflight -= 1;
        if (g === edgeFetchGen) {
          edgeInflightPromise = null;
          edgeInflightSeq = -2;
        }
        if (edgeFetchInflight === 0) edgeInflightOps.length = 0;
      }
    })();
    edgeInflightPromise = run;
    return run;
  };

  const resolveSseWorkerUrl = (): string | undefined => {
    try {
      const resolveFn = (import.meta as ImportMeta & { resolve?: (s: string) => string }).resolve;
      const url = typeof resolveFn === 'function' ? resolveFn.call(import.meta, '@imp/core/transports/sse_worker.js') : '';
      return url && (url.startsWith('/') || url.startsWith('http://') || url.startsWith('https://')) ? url : undefined;
    } catch {
      return undefined;
    }
  };

  let onClearFilters: ((persist?: boolean) => void) | null = null;
  let onStoreUidEvent: ((uid: string, forceClear: boolean) => void) | null = null;

  const createLiveSyncTransport = (): SyncTransport => {
    const workerUrl = resolveSseWorkerUrl();
    const onAuthRequired = createAuthRequiredHandler({
      signal: ac.signal,
      client,
      ...(nativeRefreshSession ? { refreshSession: nativeRefreshSession } : {}),
      reload: win && !options.url && !hasNativeAuth ? () => win.location.reload() : null,
      resumeAuth: () => {
        storeTransport?.resumeAuth();
        state.resumeAuth();
      },
      onReconnecting: () => { sseLive = false; syncPhase.value = 'reconnecting'; },
      onAuthExpired: async () => {
        sseLive = false;
        iosWarmer?.cancel();
        if (hasNativeAuth && hasShellWarm) return;
        try { onClearFilters?.(); } catch { /* ignore cleanup failure */ }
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
    const ua = win?.navigator?.userAgent ?? '';
    const isMobileWebView = isNativeHost || /\bwv\b|Capacitor/i.test(ua);
    const tr = createStoreTransport({
      client,
      instanceId,
      signal: ac.signal,
      ...(workerUrl && !isMobileWebView ? { workerUrl } : { useSharedWorker: false }),
      onAuthRequired,
      onUiVersion: (ver) => {
        uiVersion = ver;
        hotReload.handleServerBuild(ver);
      },
      onTrace: (raw) => {
        if (!raw) {
          doc.dispatchEvent(new CustomEvent('imp-trace-reset'));
          return;
        }
        const detail = projectTraceProgressDetail(raw);
        if (detail) doc.dispatchEvent(new CustomEvent('imp-trace-progress', { detail }));
      },
    });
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
        }
        return res;
      },
      commit: (req, sig) => tr.commit(req, sig),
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
          onEvent({
            kind: 'resync',
            storeId: cursor.storeId,
            reason: 'gap_exceeded',
            ...(latestMeta.storeUid ? { storeUid: latestMeta.storeUid } : {}),
            ...(latestMeta.schemaVersion ? { schemaVersion: latestMeta.schemaVersion } : {}),
            headSeq: latestMeta.headSeq,
            eventsFloorSeq: latestMeta.eventsFloorSeq,
          });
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
        tr.connect(cursor, (ev) => {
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
            if (typeof ev.schemaVersion === 'number' && ev.schemaVersion > 0 && ev.schemaVersion !== knownSchemaVersion) {
              knownSchemaVersion = ev.schemaVersion;
              persistBootSession();
              void iosWarmer?.reportSchemaVersion(knownSchemaVersion);
            }
            const uidRotated = Boolean(ev.storeUid && edgeStoreUid && ev.storeUid !== edgeStoreUid);
            if (initialHeadSeq === null || uidRotated) initialHeadSeq = ev.headSeq;
            if (uidRotated) {
              resetEdgeSeqWatermark();
              syncShellUnread(shellUnread.reset());
            }
            if (ev.storeUid) {
              edgeStoreUid = ev.storeUid;
              onStoreUidEvent?.(ev.storeUid, uidRotated);
            }
            const isFirstHello = bootHelloState === 'pending';
            const isColdSchemaHandshake = isFirstHello
              && unboundColdBoot
              && !uidRotated
              && initSchema > 0
              && ev.schemaVersion > initSchema;
            if (isFirstHello) {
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
            batch(() => {
              if (!forcedOffline) syncPhase.value = 'live';
              if (ev.headSeq > lastSeq.peek() || uidRotated) lastSeq.value = ev.headSeq;
            });
            if (uidRotated) approvals?.reset();
            if (!forcedOffline) {
              state.retryNow();
              triggerStylesheetRecovery(true);
              void approvals?.refresh({ forceProbe: uidRotated });
            }
            if (ev.headSeq > 0 || edgeSnapTotal > 0 || uidRotated) {
              void hydrateEdgeSnapshot(ev.headSeq, uidRotated);
            }
            // Coalesce `hello` + its immediately trailing same-head initial catch-up `resync` so
            // `createState` runs one snapshot batch instead of two:
            //  - same-store/same-schema gap (`headSeq - streamSeq > maxGap`): lift `eventsFloorSeq`
            //    on `hello` and swallow the trailing same-head `gap_exceeded` frame.
            //  - cold unbound boot where server `schemaVersion` exceeds default `initSchema = 1`:
            //    `createState` already resyncs and adopts `ev.schemaVersion` on `hello`, while
            //    keeping `schema_version` on the request preserves live mid-stream schema fencing;
            //    swallow only the single trailing same-head/same-schema `schema_changed` echo.
            const sameStreamUid = !streamUid || !ev.storeUid || streamUid === ev.storeUid;
            const sameStreamSchema = !streamSchema || !ev.schemaVersion || streamSchema === ev.schemaVersion;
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
            const maxGap = typeof ev.maxGap === 'number' && ev.maxGap > 0 ? ev.maxGap : 0;
            const gapFloor = maxGap > 0 && ev.headSeq > maxGap ? ev.headSeq - maxGap : 0;
            if (
              sameStreamUid
              && sameStreamSchema
              && gapFloor > ev.eventsFloorSeq
              && streamSeq >= ev.eventsFloorSeq
              && streamSeq < gapFloor
            ) {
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
              resetEdgeSeqWatermark();
              syncShellUnread(shellUnread.reset());
            }
            if (uidRotated && typeof ev.headSeq === 'number') initialHeadSeq = ev.headSeq;
            if (ev.storeUid) {
              edgeStoreUid = ev.storeUid;
              streamUid = ev.storeUid;
            }
            if (uidRotated || ev.reason === 'store_changed' || ev.storeUid) {
              onStoreUidEvent?.(ev.storeUid ?? '', uidRotated || ev.reason === 'store_changed');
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
            if (rSeq > 0 || !isBootCatchup) {
              void hydrateEdgeSnapshot(rSeq, !isBootCatchup);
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
            if (resetWatermark) approvals?.reset();
            if (!forcedOffline) void approvals?.refresh({ forceProbe: resetWatermark });
          } else if (ev.kind === 'status') {
            if (ev.state !== 'live') {
              bootHelloState = 'done';
              bootHelloSchemaSync = false;
              helloTriggeredSync = null;
            }
            if (ev.state === 'offline') {
              sseLive = false;
              syncPhase.value = 'offline';
            } else if (ev.state === 'live') {
              if (forcedOffline) return;
              sseLive = true;
              const wasLive = syncPhase.peek() === 'live';
              syncPhase.value = 'live';
              if (!wasLive) {
                triggerStylesheetRecovery(true);
                void approvals?.refresh();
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
            const isLiveDelta = initialHeadSeq !== null && ev.lastSeq > initialHeadSeq;
            for (const op of ev.ops) {
              if (op.kind === 'put_node') {
                const checkUnread =
                  isLiveDelta &&
                  pluginChatUnread.peek() === null &&
                  (op.node.tags.includes('message') || op.node.tags.includes('post'));
                const prevCached = checkUnread ? state.node(op.node.id).peek() : null;
                applyNodeToShellSignals(
                  op.node,
                  checkUnread ? { isLive: true, alreadyExisted: Boolean(prevCached && !prevCached.deleted) } : undefined,
                );
                if (
                  op.node.id.startsWith('agent:') ||
                  op.node.tags.includes('actor') ||
                  op.node.tags.includes('agent')
                ) {
                  quotaTouched = true;
                }
                approvals?.handleNode({
                  id: op.node.id,
                  tags: op.node.tags,
                  body: op.node.body,
                  ...(op.node.deleted !== undefined ? { deleted: op.node.deleted } : {}),
                });
              } else if (op.kind === 'set_tags') {
                if (!op.tags.includes('message')) {
                  removeFeedMessage(op.id);
                  if (!op.tags.includes('post')) syncShellUnread(shellUnread.remove(op.id));
                }
                const isAgent = op.tags.includes('actor') && op.tags.includes('agent');
                const wasAgent = agentMentionNodeIds.has(op.id) || op.id.startsWith('agent:');
                if (!isAgent && wasAgent) {
                  removeAgentMention(op.id);
                }
                if (isAgent || wasAgent || op.tags.includes('actor') || op.tags.includes('agent')) {
                  quotaTouched = true;
                }
                const cached = state.node(op.id).peek();
                if (cached) {
                  applyNodeToShellSignals({ ...cached, tags: op.tags });
                } else if (
                  (!hasSwarmPlugin() && op.tags.includes('message')) ||
                  (!explicitMentions.peek() && isAgent)
                ) {
                  void hydrateBootstrap();
                }
                approvals?.handleNode({
                  id: op.id,
                  tags: op.tags,
                  ...(cached ? { body: cached.body } : {}),
                });
              } else if (op.kind === 'delete_node') {
                const nid = op.id;
                const wasAgent = agentMentionNodeIds.has(nid) || nid.startsWith('agent:');
                if (edgeFetchInflight > 0) edgeInflightOps.push(() => { delSnapEdge(nid); });
                if (delSnapEdge(nid)) edgeTouched = true;
                removeFeedMessage(nid);
                syncShellUnread(shellUnread.remove(nid));
                removeAgentMention(nid);
                notifyThreadRemoved(nid);
                approvals?.handleNodeDeleted(nid);
                if (wasAgent) quotaTouched = true;
                if (offlineCache) {
                  const oc = offlineCache;
                  const runStrip = (): void => { if (!ac.signal.aborted) void oc.stripDeletedNode(nid).catch(() => 0); };
                  const ric = (win as (Window & { requestIdleCallback?: (cb: () => void) => number }) | null)?.requestIdleCallback;
                  if (typeof ric === 'function') ric.call(win, runStrip);
                  else setTimeout(runStrip, 0);
                }
              } else if (op.kind === 'delete_edge') {
                const { src, dst, edgeKind } = op;
                if (edgeFetchInflight > 0) edgeInflightOps.push(() => { delSnapEdge(src, dst, edgeKind); });
                if (delSnapEdge(src, dst, edgeKind)) edgeTouched = true;
              } else if (op.kind === 'put_edge') {
                const edge = op.edge;
                if (edgeFetchInflight > 0) edgeInflightOps.push(() => { putSnapEdge(edge); });
                if (putSnapEdge(edge)) edgeTouched = true;
                if (
                  (op.edge.kind === 'mentions' || op.edge.kind === 'mention') &&
                  initialHeadSeq !== null &&
                  ev.lastSeq > initialHeadSeq &&
                  params.peek().view !== 'chat' &&
                  (op.edge.dst.startsWith('human:') || op.edge.dst === 'agent:you' || op.edge.dst === 'agent:user')
                ) {
                  unreadMention.value = true;
                }
              } else if (
                op.kind === 'emit_event' &&
                (op.eventKind === 'config.updated' || op.eventKind === 'settings.changed')
              ) {
                const rawPaths = op.payload?.['changed_paths'];
                const changed = Array.isArray(rawPaths)
                  ? rawPaths.filter((x: unknown): x is string => typeof x === 'string')
                  : [];
                void refreshSettingsFromEvent(changed);
                void refreshAttachmentSources();
                if (
                  changed.length === 0 ||
                  changed.some((p) => p === 'models' || p.startsWith('models.') || p.startsWith('providers'))
                ) {
                  catalogTouched = true;
                  quotaTouched = true;
                }
              } else if (
                (op.kind === 'table_put' && op.row.table === 'models') ||
                ((op.kind === 'table_patch' || op.kind === 'table_delete') && op.table === 'models')
              ) {
                catalogTouched = true;
                quotaTouched = true;
              } else if (
                (op.kind === 'table_put' &&
                  (op.row.table === 'quota_profiles' || op.row.table === 'agents')) ||
                ((op.kind === 'table_patch' || op.kind === 'table_delete') &&
                  (op.table === 'quota_profiles' || op.table === 'agents'))
              ) {
                quotaTouched = true;
              } else if (
                (op.kind === 'emit_event' && op.eventKind.startsWith('plugin.')) ||
                (op.kind === 'table_put' && op.row.table === 'plugins') ||
                ((op.kind === 'table_patch' || op.kind === 'table_delete') && op.table === 'plugins')
              ) {
                void refreshAttachmentSources();
                catalogTouched = true;
              } else if (op.kind === 'emit_event' && op.eventKind === 'models.refresh') {
                catalogTouched = true;
                quotaTouched = true;
              } else if (op.kind === 'emit_event' && op.eventKind.startsWith('agent.')) {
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
              }
            }
            if (catalogTouched) catalogVersion.value = catalogVersion.peek() + 1;
            if (quotaTouched) quotaVersion.value = quotaVersion.peek() + 1;
            if (edgeTouched) edgeSnapVersion.value = edgeSnapVersion.peek() + 1;
            if (ev.lastSeq > appliedSeq) appliedSeq = ev.lastSeq;
            if (txOffset > 0) {
              injectedAt = { storeUid: latestMeta.storeUid, seq: appliedSeq };
            }
            onEvent(txOffset ? { ...ev, txSeq: ev.txSeq + txOffset } : ev);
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
    if (signedOut || ac.signal.aborted) return;
    signedOut = true;
    onClearFilters?.(false);
    offlineCache?.clearMemory();
    destroySelf?.();
    renderSignedOutScreen();
  };
  const stateStorage: StateStorage | null = (() => {
    if (!liveSync || !win) {
      idbStorage = createIdbStorage({
        instanceId,
        principalHash,
        storeId,
        indexedDB: null,
        signal: ac.signal,
      });
      offlineCache = createOfflineCache({
        idb: idbStorage,
        client,
        isOnline: () => !isClientOffline(),
      });
      return createWorkbenchIdbStateStorage({
        idb: idbStorage,
        offlineCache,
        storeId,
        getActiveViewId: () => params.peek().view,
      });
    }
    try {
      const idbFactory = (() => { try { return win.indexedDB ?? null; } catch { return null; } })();
      const cacheStorage = (() => { try { return win.caches ?? null; } catch { return null; } })();
      idbStorage = createIdbStorage({
        instanceId,
        principalHash,
        storeId,
        ...(initialSchemaMeta !== undefined ? { schemaVersion: initialSchemaMeta } : {}),
        indexedDB: idbFactory,
        signal: ac.signal,
        onPurge: handleRemotePurge,
      });
      const firstDb = isFirstInstanceDb(safeLocalStorage, instanceId, idbStorage.dbName);
      registerInstanceDb(safeLocalStorage, instanceId, idbStorage.dbName);
      offlineCache = createOfflineCache({
        idb: idbStorage,
        client,
        isOnline: () => !isClientOffline(),
        onDurableWrite: requestStoragePersistOnce,
      });
      (globalThis as Record<symbol, unknown>)[OFFLINE_CACHE_SYMBOL] = offlineCache;
      return createWorkbenchIdbStateStorage({
        idb: idbStorage,
        indexedDB: idbFactory,
        caches: cacheStorage,
        offlineCache,
        localStorage: safeLocalStorage,
        storeId,
        authRequired,
        allowLegacyMigration: !authRequired || firstDb,
        getActiveViewId: () => params.peek().view,
        onDurableWrite: requestStoragePersistOnce,
      });
    } catch {
      const memIdb = createIdbStorage({ instanceId, principalHash, storeId, indexedDB: null, signal: ac.signal });
      idbStorage = memIdb;
      offlineCache = createOfflineCache({ idb: memIdb, client, isOnline: () => !isClientOffline() });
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
        : createWorkbenchIdbStateStorage({ idb: memIdb, offlineCache, storeId, getActiveViewId: () => params.peek().view });
    }
  })();
  const activeOfflineCache = offlineCache!;
  if (offlineCache) {
    void offlineCache.getPage<unknown>(snapPageKey('edges')).then((hit) => {
      if (ac.signal.aborted || edgeLoadedSeq > 0 || edgeSnapTotal > 0 || !hit || !Array.isArray(hit.payload)) return;
      let added = false;
      for (const item of hit.payload) {
        if (!isRecord(item) || typeof item['src'] !== 'string' || typeof item['dst'] !== 'string') continue;
        if (putSnapEdge({
          src: item['src'],
          dst: item['dst'],
          kind: typeof item['kind'] === 'string' ? item['kind'] : '',
          created_at: typeof item['created_at'] === 'number' ? item['created_at'] : 0,
        })) added = true;
      }
      if (added) edgeSnapVersion.value = edgeSnapVersion.peek() + 1;
    }).catch(() => undefined);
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
    ...(stateStorage ? { storage: stateStorage, checkpointDebounceMs: 1_500 } : {}),
    locks: leaderLock,
    channelFactory: liveSync
      ? (name) => {
          if (typeof BroadcastChannel !== 'function') return null;
          const bc = new BroadcastChannel(name);
          let handler: ((ev: { readonly data: unknown }) => void) | null = null;
          return {
            get onmessage() { return handler; },
            set onmessage(fn) { handler = fn; bc.onmessage = fn ? (ev) => fn({ data: ev.data }) : null; },
            postMessage: (data: unknown) => bc.postMessage(data),
            close: () => bc.close(),
          };
        }
      : null,
    onPurge: () => { onClearFilters?.(!liveSync || !idbStorage); },
  });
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

  const QUOTA_REFRESH_ACK_MS = 4_000;
  const QUOTA_REFRESH_TIMEOUT_MS = 180_000;
  const QUOTA_BG_POLL_MS = 60_000;
  type QuotaSyncEventKind = 'quota.updated' | 'usage.synced' | 'quota.refresh.started' | 'quota.refresh.failed';
  let onQuotaRefreshEvent:
    | ((kind: QuotaSyncEventKind, seq: number, payload?: JsonObject, syncRead?: Promise<void>) => void)
    | null = null;
  let modelsRefreshInflight: Promise<ModelsRefreshCommandResult> | null = null;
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

  if (liveSync && win && typeof win.setInterval === 'function' && !ac.signal.aborted) {
    let lastBgPollMs = Date.now();
    const runBgPoll = (): void => {
      if (ac.signal.aborted || syncPhase.peek() !== 'live' || state.sync.peek().phase !== 'live') return;
      if (doc.visibilityState === 'hidden') return;
      lastBgPollMs = Date.now();
      void refreshQuotaTables(QUOTA_SYNC_TABLES);
      quotaVersion.value = quotaVersion.peek() + 1;
    };
    const bgTimer = win.setInterval(runBgPoll, QUOTA_BG_POLL_MS);
    ac.signal.addEventListener('abort', () => win.clearInterval(bgTimer), { once: true });
    doc.addEventListener(
      'visibilitychange',
      () => {
        if (doc.visibilityState === 'visible') {
          void hotReload.checkVersionOnResume();
          triggerStylesheetRecovery(true);
          if (Date.now() - lastBgPollMs >= QUOTA_BG_POLL_MS) {
            runBgPoll();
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
    onQuotaRefreshEvent?.(kind, seq, payload, syncRead);
  }

  function runModelsRefresh(): Promise<ModelsRefreshCommandResult> {
    if (isActionOffline()) return Promise.reject(makeOfflineOneWayError());
    if (modelsRefreshInflight) return modelsRefreshInflight;
    const job = (async (): Promise<ModelsRefreshCommandResult> => {
      type RefreshWaitOutcome =
        | { kind: 'updated'; warnings: string[]; syncRead?: Promise<void> }
        | { kind: 'failed'; error: string }
        | { kind: 'no_collector' };
      const minSeq = state.sync.peek().lastSeq;
      const buffered: Array<{
        kind: QuotaSyncEventKind;
        seq: number;
        payload?: JsonObject;
        syncRead?: Promise<void>;
      }> = [];
      let requestSeq: number | null = null;
      let sawTaggedAck = false;
      let finishWait: ((outcome: RefreshWaitOutcome) => void) | null = null;
      let timer: ReturnType<typeof setTimeout> | undefined;
      const armTimer = (ms: number, onExpire: () => void): void => {
        if (timer !== undefined) clearTimeout(timer);
        timer = setTimeout(onExpire, ms);
      };
      const consume = (
        kind: QuotaSyncEventKind,
        seq: number,
        payload?: JsonObject,
        syncRead?: Promise<void>,
      ): void => {
        if (requestSeq === null) {
          if (seq > minSeq) {
            buffered.push({
              kind,
              seq,
              ...(payload ? { payload } : {}),
              ...(syncRead ? { syncRead } : {}),
            });
          }
          return;
        }
        const taggedSeq =
          payload && typeof payload['request_seq'] === 'number' && Number.isFinite(payload['request_seq'])
            ? payload['request_seq']
            : null;
        if (taggedSeq !== null ? taggedSeq < requestSeq : seq <= requestSeq) return;
        if (kind === 'quota.refresh.started') {
          if (taggedSeq !== null) sawTaggedAck = true;
          armTimer(QUOTA_REFRESH_TIMEOUT_MS, () =>
            finishWait?.({ kind: 'failed', error: 'Quota refresh timed out; keeping last recorded telemetry.' }),
          );
          return;
        }
        // Once a collector explicitly ACKs `requestSeq`, ignore any earlier in-flight untagged
        // scheduled-cycle completion so the promise waits for the forced `request_seq` pass.
        if (sawTaggedAck && taggedSeq === null) return;
        if (kind === 'quota.updated') {
          const rawW = payload?.['warnings'];
          const warnings = Array.isArray(rawW)
            ? rawW.filter((w): w is string => typeof w === 'string' && w.trim().length > 0)
            : [];
          finishWait?.({ kind: 'updated', warnings, ...(syncRead ? { syncRead } : {}) });
        } else if (kind === 'quota.refresh.failed') {
          const msg =
            payload && typeof payload['error'] === 'string' && payload['error'].trim()
              ? payload['error'].trim()
              : 'Quota refresh failed; keeping last recorded telemetry.';
          finishWait?.({ kind: 'failed', error: msg });
        }
      };
      onQuotaRefreshEvent = consume;
      try {
        const raw = await backend.refreshModels();
        const enq: ModelsRefreshEnqueueResult = typeof raw === 'boolean' ? { ok: raw } : raw;
        if (!enq.ok) {
          throw new Error(enq.error || 'Could not refresh model quota.');
        }
        if (!liveSync || enq.seq === undefined || ac.signal.aborted) {
          await refreshQuotaTables(QUOTA_SYNC_TABLES);
          if (!liveSync) emitTransportResync?.();
          return { ok: true, status: 'updated', updated: true };
        }
        const outcome = await new Promise<RefreshWaitOutcome>((resolve) => {
          let settled = false;
          const settle = (val: RefreshWaitOutcome): void => {
            if (settled) return;
            settled = true;
            if (timer !== undefined) {
              clearTimeout(timer);
              timer = undefined;
            }
            ac.signal.removeEventListener('abort', onAbort);
            resolve(val);
          };
          const onAbort = (): void => settle({ kind: 'no_collector' });
          ac.signal.addEventListener('abort', onAbort, { once: true });
          finishWait = settle;
          requestSeq = enq.seq!;
          armTimer(QUOTA_REFRESH_ACK_MS, () => settle({ kind: 'no_collector' }));
          for (const b of buffered.splice(0)) {
            consume(b.kind, b.seq, b.payload, b.syncRead);
            if (settled) return;
          }
        });
        await (outcome.kind === 'updated' && outcome.syncRead
          ? outcome.syncRead
          : refreshQuotaTables(QUOTA_SYNC_TABLES));
        if (outcome.kind === 'failed') {
          throw new Error(outcome.error);
        }
        if (outcome.kind === 'no_collector') {
          return {
            ok: true,
            status: 'no_collector',
            updated: false,
            warnings: ['No active quota collector responded; showing stored telemetry.'],
          };
        }
        return outcome.warnings.length > 0
          ? { ok: true, status: 'partial', updated: true, warnings: outcome.warnings }
          : { ok: true, status: 'updated', updated: true };
      } finally {
        if (timer !== undefined) clearTimeout(timer);
        if (onQuotaRefreshEvent === consume) onQuotaRefreshEvent = null;
      }
    })().finally(() => {
      if (modelsRefreshInflight === job) modelsRefreshInflight = null;
    });
    modelsRefreshInflight = job;
    return job;
  }

  let keyEngineRef: KeyEngine | null = null;
  const dispatcher = createDispatcher({
    confirmSeal,
    evaluateWhen: (expr, target) => (keyEngineRef ? keyEngineRef.evaluateWhen(expr, target) : true),
    isOffline: isActionOffline,
  });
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
  const keyEngine = createKeyEngine({
    preset: 'minimal',
    platform,
    singleKeyPrefixesEnabled: false,
    target: doc,
    signal: ac.signal,
    getDoor: (id, t) => dispatcher.getDoor(id, t),
    getCommandTitle: (id, t?: Element | null) => dispatcher.resolveCommand(id, t)?.spec.title,
    onDispatch: (req) => {
      let command = req.command;
      let args: Readonly<Record<string, unknown>> = req.args ?? {};
      if (!dispatcher.resolveCommand(command, req.target)) {
        if (command === 'ui.open_settings') {
          command = 'workbench.view.settings';
        } else if (command === 'omnibox.focus' || command === 'focus.primary_input') {
          command = 'workbench.omnibox.focus';
        } else if (command === 'ui.report_issue') {
          command = 'workbench.feedback.open';
        } else if (command === 'theme.cycle_scheme') {
          command = 'workbench.theme.set';
          args = {};
        } else if (command === 'layout.switch_view') {
          const slotView = WORKBENCH_VIEW_IDS[(Number(args['slot']) || 0) - 1];
          if (slotView) {
            command = `workbench.view.${slotView}`;
            args = {};
          }
        }
      }
      void dispatcher.dispatch(command, args, {
        source: 'keyboard',
        target: req.target,
        ...(req.paneId ? { paneId: req.paneId } : {}),
        ...(req.coalesceKey ? { coalesceKey: req.coalesceKey } : {}),
        ...(req.coalesceWindowMs !== undefined ? { coalesceWindowMs: req.coalesceWindowMs } : {}),
      });
    },
  });
  keyEngineRef = keyEngine;

  const filterInstanceId =
    client.instanceId
    || doc.querySelector('meta[name="imp-instance-id"]')?.getAttribute('content')?.trim()
    || resolveUiAssetBase(doc, client.baseUrl)
    || 'default';
  const viewFilters = createWorkbenchViewFilterStore({
    state,
    instanceId: filterInstanceId,
    getPrincipal: () => viewerUserName.peek(),
  });
  viewFilters.resolveInitial(params.peek(), initialSearch);

  const paramsToJsonObject = (p: WorkbenchParams, widgetKind?: string): JsonObject =>
    viewFilters.projectWidgetParams(p, widgetKind, viewerUserName.peek());

  const activeWidgetHandles = new Map<string, MountedWidget>();
  const syncMountedWidgetParams = (p: WorkbenchParams): void => {
    const viewer = viewerUserName.peek();
    const active: MountedWidget[] = [];
    const send = (mw: MountedWidget): void => {
      try {
        mw.setParams(viewFilters.projectWidgetParams(p, mw.kind, viewer));
      } catch (err) {
        pushError(`widget ${mw.kind} params: ${err instanceof Error ? err.message : String(err)}`);
      }
    };
    // Deliver inactive widgets first inside one batch so the active view wins any shared route bus.
    batch(() => {
      for (const mw of activeWidgetHandles.values()) {
        if (VIEW_WIDGET_OWNERS[mw.kind] === p.view) active.push(mw);
        else send(mw);
      }
      for (const mw of active) send(mw);
    });
  };

  const sameParams = sameWorkbenchParams;

  const applySilentParams = (next: WorkbenchParams): void => {
    if (ac.signal.aborted || sameParams(params.peek(), next)) return;
    batch(() => {
      params.value = next;
      urlDriver.write(serializeWorkbenchParams(urlDriver.read(), next), 'replace');
      syncMountedWidgetParams(next);
    });
  };

  const clearPersistedAndActiveFilters = (persist = true): void => {
    viewFilters.clearAll({ persist });
    applySilentParams(stripWorkbenchViewFilters(params.peek()));
  };
  onClearFilters = clearPersistedAndActiveFilters;
  onStoreUidEvent = (uid, forceClear) => {
    if (ac.signal.aborted) return;
    let next: WorkbenchParams | null = null;
    if (forceClear) {
      next = viewFilters.clearScope(params.peek());
      if (uid) viewFilters.bindStoreUid(uid, next ?? params.peek());
    } else if (uid) {
      next = viewFilters.bindStoreUid(uid, params.peek());
    }
    if (next) applySilentParams(next);
  };
  onCrossTabPurge((target) => {
    if (ac.signal.aborted) return;
    const matches = target === null
      || (idbStorage !== null && target === idbStorage.dbName)
      || (typeof target === 'object' && target.instanceId === instanceId);
    if (matches) clearPersistedAndActiveFilters(!idbStorage);
  }, ac.signal);
  win?.addEventListener('storage', (ev: StorageEvent) => {
    if (ev.key === null || (!idbStorage && ev.key === WORKBENCH_LOCAL_STORAGE_KEY && ev.newValue === null)) {
      viewFilters.clearAll({ persist: false });
    }
  }, { signal: ac.signal });
  void state.ready.then(() => {
    if (ac.signal.aborted) return;
    const restored = viewFilters.hydrate(params.peek());
    if (restored) applySilentParams(restored);
  });

  const findViewScrollContainer = (p: WorkbenchParams): HTMLElement | null => {
    if (p.view === 'chat') {
      const host = p.thread ? root.querySelector('#pane-thread') : root.querySelector('#pane-feed');
      return host?.querySelector<HTMLElement>('imp-virtual-list, .imp-wb-solo-scroll, imp-scroll, [data-part="scroll"]') ?? null;
    }
    if (p.view === 'agents') {
      const host = root.querySelector('#agents');
      if (p.agent || p.human || p.focus) {
        return host?.querySelector<HTMLElement>('.swarm-agent-detail') ?? null;
      }
      return host?.querySelector<HTMLElement>(
        '.swarm-agents-list:not([hidden]), .swarm-agents-table:not([hidden]), imp-virtual-list:not([hidden]), imp-scroll:not([hidden])',
      ) ?? null;
    }
    if (p.view === 'tasks') {
      const host = p.task ? root.querySelector('#pane-task-detail') : root.querySelector('#pane-tasks');
      return host?.querySelector<HTMLElement>('imp-virtual-list, imp-scroll, [data-part="scroll"]') ?? null;
    }
    if (p.view === 'flywheel') {
      return root.querySelector<HTMLElement>('#flywheel .fw-scroll, #flywheel imp-flywheel-view');
    }
    if (p.view === 'quota') {
      return root.querySelector<HTMLElement>('#quota imp-models-quota-view');
    }
    if (p.view === 'settings') {
      return root.querySelector<HTMLElement>('#settings .imp-wb-settings');
    }
    return null;
  };

  const findViewFeed = (p: WorkbenchParams): FeedScrollHost | null => {
    if (p.view !== 'chat') return null;
    const host = p.thread ? root.querySelector('#pane-thread') : root.querySelector('#pane-feed');
    return host?.querySelector<FeedScrollHost>('imp-feed') ?? null;
  };

  const captureNavEntry = (p: WorkbenchParams): NavStackEntry => {
    const feed = findViewFeed(p);
    if (feed && typeof feed.saveScroll === 'function') {
      return Object.freeze({ params: p, scrollTop: null, feedState: feed.saveScroll() });
    }
    const sc = findViewScrollContainer(p);
    const scrollTop = sc && sc.clientHeight > 0 ? sc.scrollTop : null;
    return Object.freeze({ params: p, scrollTop, feedState: null });
  };

  let lastFeedHidden = true;
  let lastDesktopSplit = false;
  let lastVisibleFeedKey: string | null = null;
  let lastHiddenFeedKey: string | null = null;
  const chatFeedKey = (p: WorkbenchParams): string =>
    `${p.channel}\0${p.view === 'chat' ? p.q : ''}\0${p.view === 'chat' ? p.filter : ''}`;

  const restoreViewScroll = (p: WorkbenchParams, entry: NavStackEntry, from: WorkbenchParams): void => {
    if (p.view === 'chat') {
      const feedStayedVisible = !p.thread && from.view === 'chat' && !(from.thread && viewportWidth.peek() < MOBILE_BREAKPOINT_PX);
      const pKey = chatFeedKey(p);
      const sameStream = p.thread
        ? (from.view !== 'chat' && from.thread === p.thread)
        : (chatFeedKey(from) === pKey && (feedStayedVisible || lastHiddenFeedKey === pKey));
      const feed = findViewFeed(p);
      if (feed && typeof feed.restoreScroll === 'function') {
        if (sameStream) return;
        const st = entry.feedState;
        if (!st || (p.thread && st.pinned)) return;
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

  const dismissMobileComposerOnChatNav = (prev: WorkbenchParams, next: WorkbenchParams): void => {
    if (!shouldSuppressAutoFocus(win)) return;
    if (
      next.view === 'agents'
      && (next.agent || next.human)
      && (prev.view !== 'agents' || prev.agent !== next.agent || prev.human !== next.human)
    ) {
      blurMobileComposer();
      return;
    }
    if (next.view !== 'chat') return;
    if (prev.view === 'chat' && prev.channel === next.channel && prev.thread === next.thread) return;
    blurMobileComposer();
  };

  const restoreThreadOrigin = (closingId: string): void => {
    const origin = threadOriginButtons.get(closingId);
    threadOriginButtons.delete(closingId);
    if (!origin || !origin.isConnected) return;
    if (shouldSuppressAutoFocus(win) && isComposerFocus(origin)) return;
    queueMicrotask(() => {
      if (origin.isConnected && !(shouldSuppressAutoFocus(win) && isComposerFocus(origin))) {
        origin.focus({ preventScroll: true });
      }
    });
  };

  const applyParamsTransition = (
    patch: Partial<WorkbenchParams>,
    opts?: { readonly history?: 'push' | 'replace'; readonly resetDetail?: boolean },
  ): void => {
    const prev = params.peek();
    const tr = viewFilters.resolveTransition(prev, patch, opts?.resetDetail ? { resetDetail: true } : undefined);
    const { next } = tr;
    if (sameParams(prev, next)) {
      if (tr.explicitFilter) viewFilters.commit(next, tr);
      if (patch.thread !== undefined && next.thread) chipDismissed.value = false;
      return;
    }
    const mode = opts?.history ?? 'push';
    const prevEntry = mode === 'push' ? captureNavEntry(prev) : null;
    if (next.view !== prev.view) {
      omniboxRef?.element.closeModal();
    }
    if (next.thread !== prev.thread || next.view !== prev.view || next.channel !== prev.channel) {
      omniboxRef?.flushActiveDraft();
    }
    dismissMobileComposerOnChatNav(prev, next);
    viewFilters.commit(next, tr);
    batch(() => {
      if (prevEntry) {
        navStack.value = [...navStack.peek().slice(-47), prevEntry];
      } else {
        const stack = navStack.peek();
        const top = stack[stack.length - 1];
        if (top && sameParams(top.params, next)) {
          navStack.value = stack.slice(0, -1);
        }
      }
      if (next.thread !== prev.thread || next.view !== prev.view) chipDismissed.value = false;
      params.value = next;
      if (next.view === 'chat') {
        unreadMention.value = false;
        clearShellUnreadIfReading('chat');
      }
      keyEngine.setContext('view.id', next.view);
      urlDriver.write(serializeWorkbenchParams(urlDriver.read(), next), mode);
      syncMountedWidgetParams(next);
    });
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

  const openThread = (threadId: string, opts?: { readonly focusOmnibox?: boolean }): void => {
    const id = threadId.trim();
    if (!id) return;
    if (doc.activeElement instanceof HTMLElement) {
      threadOriginButtons.set(id, doc.activeElement);
    }
    omnibox.flushActiveDraft();
    chipDismissed.value = false;
    setParams({ view: 'chat', thread: id }, { history: 'push' });
    if (opts?.focusOmnibox) {
      queueMicrotask(() => {
        omnibox.element.closeModal();
        if (shouldSuppressAutoFocus(win)) blurMobileComposer();
        else omnibox.focus(false);
      });
    }
  };

  const closeThread = (): boolean => {
    const cur = params.peek();
    if (!cur.thread) return false;
    const closingId = cur.thread;
    omnibox.flushActiveDraft();
    const nextParams = Object.freeze({ ...cur, thread: '' });
    dismissMobileComposerOnChatNav(cur, nextParams);
    const stack = navStack.peek();
    const top = stack[stack.length - 1];
    let restoreEntry: NavStackEntry | null = null;
    batch(() => {
      chipDismissed.value = false;
      if (top && top.params.view === cur.view && top.params.thread === '') {
        navStack.value = stack.slice(0, -1);
        if (top.params.channel === cur.channel && top.params.q === cur.q && top.params.filter === cur.filter) {
          restoreEntry = top;
        }
      }
      params.value = nextParams;
      urlDriver.write(serializeWorkbenchParams(urlDriver.read(), nextParams), 'push');
      syncMountedWidgetParams(nextParams);
    });
    if (restoreEntry) {
      restoreViewScroll(nextParams, restoreEntry, cur);
    }
    restoreThreadOrigin(closingId);
    return true;
  };

  const goBack = (): boolean => {
    const stack = navStack.peek();
    const cur = params.peek();
    if (stack.length > 0) {
      const prevEntry = stack[stack.length - 1]!;
      const prev = prevEntry.params;
      omnibox.flushActiveDraft();
      dismissMobileComposerOnChatNav(cur, prev);
      const closingThread = cur.thread && !prev.thread ? cur.thread : '';
      viewFilters.record(prev);
      batch(() => {
        navStack.value = stack.slice(0, -1);
        if (prev.thread !== cur.thread) chipDismissed.value = false;
        params.value = prev;
        if (prev.view === 'chat') {
          unreadMention.value = false;
          clearShellUnreadIfReading('chat');
        }
        keyEngine.setContext('view.id', prev.view);
        urlDriver.write(serializeWorkbenchParams(urlDriver.read(), prev), 'push');
        syncMountedWidgetParams(prev);
      });
      restoreViewScroll(prev, prevEntry, cur);
      if (closingThread) restoreThreadOrigin(closingThread);
      return true;
    }
    if (cur.view === 'chat' && cur.thread) {
      return closeThread();
    }
    if (cur.view === 'tasks' && (cur.task || cur.focus)) {
      let next: WorkbenchParams;
      if (cur.task) {
        next = Object.freeze({ ...cur, task: '' });
      } else {
        const rawDst = state.edges(cur.focus, 'out', 'subtask_of').peek()[0]?.dst ?? '';
        const parentId = rawDst.startsWith('node:') ? rawDst.slice(5) : rawDst;
        const nextFocus = parentId && parentId !== cur.focus ? parentId : '';
        next = Object.freeze({ ...cur, focus: nextFocus });
      }
      params.value = next;
      urlDriver.write(serializeWorkbenchParams(urlDriver.read(), next), 'push');
      syncMountedWidgetParams(next);
      return true;
    }
    if (cur.view === 'agents' && cur.human) {
      const tr = viewFilters.resolveTransition(
        cur,
        { view: 'chat', agent: '', human: '', focus: '' },
        { resetDetail: true },
      );
      const { next } = tr;
      viewFilters.commit(next, tr);
      batch(() => {
        params.value = next;
        unreadMention.value = false;
        clearShellUnreadIfReading('chat');
        keyEngine.setContext('view.id', 'chat');
        urlDriver.write(serializeWorkbenchParams(urlDriver.read(), next), 'push');
        syncMountedWidgetParams(next);
      });
      return true;
    }
    if (cur.view === 'agents' && (cur.agent || cur.focus)) {
      const next = Object.freeze({ ...cur, agent: '', human: '', focus: '' });
      params.value = next;
      urlDriver.write(serializeWorkbenchParams(urlDriver.read(), next), 'push');
      syncMountedWidgetParams(next);
      return true;
    }
    if (cur.view === 'flywheel' && (cur.focus || cur.scope || cur.executor || cur.source)) {
      const next = Object.freeze({ ...cur, focus: '', scope: '', executor: '', source: '' });
      viewFilters.record(next);
      params.value = next;
      urlDriver.write(serializeWorkbenchParams(urlDriver.read(), next), 'push');
      syncMountedWidgetParams(next);
      return true;
    }
    if (cur.view === 'quota' && (cur.focus || cur.pool || cur.model)) {
      const next = Object.freeze({ ...cur, focus: '', pool: '', model: '' });
      params.value = next;
      urlDriver.write(serializeWorkbenchParams(urlDriver.read(), next), 'push');
      syncMountedWidgetParams(next);
      return true;
    }
    if (cur.view === 'settings' && cur.section) {
      const next = Object.freeze({ ...cur, section: '' });
      params.value = next;
      urlDriver.write(serializeWorkbenchParams(urlDriver.read(), next), 'push');
      syncMountedWidgetParams(next);
      return true;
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
    const stack = navStack.peek();
    const top = stack[stack.length - 1];
    if (top && top.params.view === targetView && !hasDetailRoute(top.params)) {
      goBack();
      return;
    }
    if (targetView === 'chat') {
      closeThread();
      return;
    }
    if (targetView === 'tasks') {
      setParams({ task: '', focus: '' }, { history: 'push' });
      return;
    }
    if (targetView === 'agents') {
      if (cur.human) {
        goBack();
        return;
      }
      setParams({ agent: '', human: '', focus: '' }, { history: 'push' });
      return;
    }
    if (targetView === 'flywheel') {
      setParams({ focus: '', scope: '', executor: '', source: '' }, { history: 'push' });
      return;
    }
    if (targetView === 'quota') {
      setParams({ focus: '', pool: '', model: '' }, { history: 'push' });
      return;
    }
    if (targetView === 'settings') {
      setParams({ section: '' }, { history: 'push' });
    }
  };

  const breadcrumbs = computed<readonly BreadcrumbSegment[]>(() =>
    buildWorkbenchBreadcrumbs(
      params.value,
      detailBreadcrumbOverrides.value,
      settingsSnapshot.value,
      {
        onPopDetail: popDetailView,
        onPatchParams: (patch) => setParams(patch, { history: 'push' }),
      },
      viewActions.value,
    ),
  );

  urlDriver.subscribe(() => {
    const prev = params.peek();
    const rawSearch = urlDriver.read();
    const cleanSearch = stripStaleMvpLayoutParam(rawSearch);
    if (cleanSearch !== rawSearch) {
      urlDriver.write(cleanSearch, 'replace');
    }
    const parsed = parseWorkbenchParams(cleanSearch);
    omnibox.flushActiveDraft();
    dismissMobileComposerOnChatNav(prev, parsed);
    viewFilters.record(parsed);
    let popped: NavStackEntry | null = null;
    batch(() => {
      const stack = navStack.peek();
      if (stack.length > 0) {
        const top = stack[stack.length - 1]!;
        navStack.value = stack.slice(0, -1);
        if (sameParams(top.params, parsed)) popped = top;
      }
      if (parsed.thread !== prev.thread) chipDismissed.value = false;
      params.value = parsed;
      if (parsed.view === 'chat') {
        unreadMention.value = false;
        clearShellUnreadIfReading('chat');
      }
      keyEngine.setContext('view.id', parsed.view);
      syncMountedWidgetParams(parsed);
    });
    if (popped) restoreViewScroll(parsed, popped, prev);
  }, ac.signal);

  let omniboxRef: MountedWorkbenchOmnibox | null = null;
  const drafts = createDraftStore(
    options.draftPersistence ?? createBrowserDraftPersistence({
      cache: activeOfflineCache,
      instanceId,
      principalHash,
      storeId,
      ready: state.ready,
      ...(liveSync ? {} : { channelFactory: null }),
    }),
    {
      limit: DEFAULT_DRAFT_LIMIT,
      isKeyLocked: (key) => omniboxRef?.isKeyFocused(key) ?? false,
      onRemoteUpdate: (key) => { omniboxRef?.syncRemoteDraft(key); },
    },
  );
  const pendingReplyItems = computed(() => projectReplyOutbox(state.outbox.value));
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
  const activeVideoPreviewUrls = new Set<string>();
  ac.signal.addEventListener('abort', () => {
    for (const url of activeVideoPreviewUrls) {
      try { URL.revokeObjectURL(url); } catch { /* ignore */ }
    }
    activeVideoPreviewUrls.clear();
  }, { once: true });
  let recentWriteChain: Promise<void> = Promise.resolve();
  const enqueueRecentWrite = (fn: () => Promise<void>): Promise<void> => {
    const next = recentWriteChain.then(fn, fn).catch(() => undefined);
    recentWriteChain = next;
    return next;
  };
  const readRawCachedRecents = async (): Promise<readonly OmniboxRecentAttachment[]> => {
    const hit = await activeOfflineCache.getPage<unknown>(RECENT_ATTACHMENTS_SNAP_KEY).catch(() => null);
    if (!hit || !Array.isArray(hit.payload)) return Object.freeze([]);
    return Object.freeze(
      hit.payload.flatMap((raw) => {
        const parsed = parseRecentAttachment(raw);
        return parsed ? [parsed] : [];
      }),
    );
  };
  const persistCachedRecents = async (items: readonly OmniboxRecentAttachment[]): Promise<void> => {
    if (signedOut || ac.signal.aborted) return;
    const payload = items.slice(0, MAX_RECENT_ATTACHMENTS).map((it) => ({
      blobId: it.blobId,
      name: it.name,
      mime: it.mime,
      size: it.size,
      createdMs: it.createdMs,
    }));
    await activeOfflineCache.putPage({
      key: RECENT_ATTACHMENTS_SNAP_KEY,
      scopeKey: 'snap',
      kind: 'snap',
      payload,
    }).catch(() => false);
  };
  const annotateCachedRecents = async (
    items: readonly OmniboxRecentAttachment[],
  ): Promise<{
    readonly items: readonly OmniboxRecentAttachment[];
    readonly staged: readonly OmniboxRecentAttachment[];
  }> => {
    const staged: OmniboxRecentAttachment[] = [];
    const out = await Promise.all(
      items.map(async (it) => {
        const rec = await activeOfflineCache.getBlob(it.blobId).catch(() => null);
        const annotated = Object.freeze({ ...it, cached: rec !== null });
        if (rec?.state === 'staged') staged.push(annotated);
        return annotated;
      }),
    );
    return { items: Object.freeze(out), staged: Object.freeze(staged) };
  };
  const loadCachedRecents = async (): Promise<readonly OmniboxRecentAttachment[]> => {
    const raw = await readRawCachedRecents();
    if (raw.length === 0) return raw;
    const { items } = await annotateCachedRecents(raw);
    return mergeRecentAttachments(items, [], MAX_RECENT_ATTACHMENTS);
  };
  const listRecentAttachments = async (
    q: { readonly limit: number; readonly signal?: AbortSignal },
  ): Promise<readonly OmniboxRecentAttachment[]> => {
    const limit = Math.max(1, Math.min(MAX_RECENT_ATTACHMENTS, Math.floor(q.limit)));
    if (isAttachmentOffline() || !canFetchRecentAttachments || !backend.fetchRecentAttachments) {
      return loadCachedRecents();
    }
    const [remote, cachedRaw] = await Promise.all([
      backend.fetchRecentAttachments({ limit, ...(q.signal ? { signal: q.signal } : {}) }),
      readRawCachedRecents(),
    ]);
    if (q.signal?.aborted || ac.signal.aborted || signedOut) return Object.freeze([]);
    const cachedStaged = cachedRaw.length > 0 ? (await annotateCachedRecents(cachedRaw)).staged : [];
    const merged = mergeRecentAttachments(remote, cachedStaged, limit);
    const { items } = await annotateCachedRecents(merged);
    if (!q.signal?.aborted && !ac.signal.aborted && !signedOut) {
      await enqueueRecentWrite(() => persistCachedRecents(items));
    }
    return items;
  };
  const recordRecentAttachment = (att: OmniboxAttachment, createdMs = Date.now()): Promise<void> => {
    const parsed = parseRecentAttachment({
      blobId: att.blobId,
      name: att.name,
      mime: att.mime,
      size: att.size,
      createdMs,
    });
    if (!parsed || signedOut || ac.signal.aborted) return Promise.resolve();
    return enqueueRecentWrite(async () => {
      const prev = await readRawCachedRecents();
      await persistCachedRecents(mergeRecentAttachments([parsed], prev, MAX_RECENT_ATTACHMENTS));
    });
  };
  const pruneRecentAttachment = (blobId: string): Promise<void> => {
    if (!BLOB_ID_RE.test(blobId) || signedOut || ac.signal.aborted) return Promise.resolve();
    return enqueueRecentWrite(async () => {
      const prev = await readRawCachedRecents();
      const next = prev.filter((it) => it.blobId !== blobId);
      if (next.length !== prev.length) await persistCachedRecents(next);
    });
  };
  const verifyRecentAttachment = async (
    item: OmniboxRecentAttachment,
    draftKey: string,
    sig?: AbortSignal,
  ): Promise<OmniboxAttachment> => {
    const missingErr = () => new AttachmentSourceError(`'${item.name}' is no longer available.`, {
      status: 404,
      code: 'not_found',
      reason: 'blob_missing',
    });
    if (!BLOB_ID_RE.test(item.blobId)) throw missingErr();
    const local = await activeOfflineCache.getBlob(item.blobId).catch(() => null);
    if (sig?.aborted) throw new DOMException('Aborted', 'AbortError');
    const att: OmniboxAttachment = Object.freeze({
      blobId: item.blobId,
      name: item.name,
      mime: item.mime,
      size: item.size,
    });
    if (isAttachmentOffline()) {
      if (!local) throw makeOfflineAttachmentError();
      await activeOfflineCache.addBlobPin(item.blobId, draftBlobPinRef(draftKey)).catch(() => false);
      return att;
    }
    if (local?.state === 'staged') {
      await activeOfflineCache.addBlobPin(item.blobId, draftBlobPinRef(draftKey)).catch(() => false);
      return att;
    }
    const canCheck = canFetchRecentAttachments || typeof options.backend?.checkBlobExists === 'function';
    if (canCheck && backend.checkBlobExists) {
      const exists = await backend.checkBlobExists(item.blobId, sig);
      if (sig?.aborted) throw new DOMException('Aborted', 'AbortError');
      if (!exists) throw missingErr();
    }
    if (local) {
      await activeOfflineCache.addBlobPin(item.blobId, draftBlobPinRef(draftKey)).catch(() => false);
    }
    return att;
  };
  const acquireAttachmentPreview = async (
    item: Pick<OmniboxAttachment, 'blobId' | 'name' | 'mime'>,
    sig?: AbortSignal,
  ): Promise<AttachmentPreviewLease | null> => {
    if (!BLOB_ID_RE.test(item.blobId) || signedOut || ac.signal.aborted) return null;
    const kind = classifyAttachmentPreviewKind(item.mime);
    if (!kind) return null;
    if (kind === 'image') {
      if (isAttachmentOffline()) {
        const cachedImg = await activeOfflineCache.getBlob(item.blobId).catch(() => null);
        if (sig?.aborted || ac.signal.aborted || signedOut) return null;
        if (!cachedImg) throw makeOfflineAttachmentError();
      }
      const lease = await activeOfflineCache.acquireBlobUrl(item.blobId, {
        ...(sig ? { signal: sig } : {}),
        filename: item.name,
      });
      if (!lease.safeInline || sig?.aborted || ac.signal.aborted || signedOut) {
        lease.release();
        return null;
      }
      return { url: lease.url, kind: 'image', release: () => lease.release() };
    }
    if (typeof URL?.createObjectURL !== 'function') return null;
    const safeMime = item.mime.split(';')[0]?.trim().toLowerCase() ?? '';
    const cached = await activeOfflineCache.getBlob(item.blobId).catch(() => null);
    if (sig?.aborted || ac.signal.aborted || signedOut) return null;
    let data: Blob;
    if (cached) {
      data = cached.data;
    } else {
      if (isAttachmentOffline()) throw makeOfflineAttachmentError();
      const res = await client.fetch(`/api/blobs/${item.blobId}`, {
        method: 'GET',
        ...(sig ? { signal: sig } : {}),
      });
      if (!res.ok) {
        throw Object.assign(new Error(`Blob fetch failed (${res.status})`), { status: res.status });
      }
      data = await res.blob();
      if (sig?.aborted || ac.signal.aborted || signedOut) return null;
      if (data.size > 0 && data.size <= MAX_ATTACHMENT_BYTES) {
        void activeOfflineCache.putBlob(item.blobId, data, {
          mime: safeMime,
          filename: item.name,
          state: 'cached',
          pinned: 0,
        }).catch(() => false);
      }
    }
    const typed = data.type === safeMime ? data : new Blob([data], { type: safeMime });
    const url = URL.createObjectURL(typed);
    activeVideoPreviewUrls.add(url);
    let released = false;
    const release = (): void => {
      if (released) return;
      released = true;
      sig?.removeEventListener('abort', release);
      activeVideoPreviewUrls.delete(url);
      try { URL.revokeObjectURL(url); } catch { /* ignore */ }
    };
    if (sig?.aborted) {
      release();
      return null;
    }
    sig?.addEventListener('abort', release, { once: true });
    return { url, kind: 'video', release };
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
      return stageDraftAttachment({ state, cache: activeOfflineCache, file, draftKey });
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
      if (isRetryableUploadError(err)) {
        return stageDraftAttachment({ state, cache: activeOfflineCache, file, draftKey });
      }
      throw err;
    }
  };
  state.registerActionExecutor(
    ACTION_BLOB_UPLOAD,
    createBlobUploadExecutor({
      uploadBlob: (file) => backend.uploadBlob(file),
      getLastSeq: () => state.sync.peek().lastSeq,
    }),
    ac.signal,
  );
  state.registerActionExecutor(
    ACTION_REPLY_SEND,
    createReplySendExecutor({
      getLastSeq: () => state.sync.peek().lastSeq,
      commit: async (rec) => {
        syncShellUnread(shellUnread.noteOutbound(rec.clientOpId));
        return backend.commitReply({
          clientOpId: rec.clientOpId,
          target: rec.target,
          body: rec.body,
          mentions: rec.mentions,
          attachments: rec.attachments,
        });
      },
      onCommitted: (rec, messageId) => {
        syncShellUnread(shellUnread.noteOutbound(rec.clientOpId, messageId));
        const tid = rec.target.kind === 'thread' ? rec.target.threadId : '';
        const existing = feedMessages.peek();
        if (!existing.some((m) => m.id === messageId || m.clientOpId === rec.clientOpId)) {
          feedMessages.value = [
            ...existing,
            Object.freeze({
              id: messageId,
              threadId: tid,
              replyTo: tid,
              author: viewerUserName.peek() || 'you',
              body: rec.body,
              createdMs: rec.createdMs,
              clientOpId: rec.clientOpId,
            }),
          ];
        }
      },
      onFailed: (rec) => {
        if (ac.signal.aborted) return;
        const restoreAndDismiss = (): void => {
          const key = omniboxTargetKey(rec.target);
          omniboxRef?.restoreDraft(rec.target, rec.body, rec.attachments);
          void pinDraftAttachments(key, rec.attachments).finally(() => dismissReplyWhenFailed(rec.clientOpId));
        };
        if (rec.attachments.length > 0) {
          restoreAndDismiss();
          toast({
            title: `Send failed: ${rec.error ?? 'rejected'}`,
            message: 'Draft and attachments preserved.',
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
    }),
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
      }
    };
    cssBootHoldTimer = setTimeout(releaseCssBootHold, STYLESHEET_BOOT_HOLD_MS);
    ac.signal.addEventListener('abort', releaseCssBootHold, { once: true });
  }
  let bootThreadId = params.peek().thread;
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

  const chatSplit = doc.createElement('imp-split') as ImpSplit;
  chatSplit.id = 'chat';
  chatSplit.className = 'imp-wb-chat-split';
  chatSplit.dataset['wbView'] = 'chat';
  chatSplit.orientation = 'horizontal';
  chatSplit.setAttribute('sizes', '0.64 0.36');
  chatSplit.setAttribute('min-px', '360 300');
  chatSplit.collapsible = [false, true];

  const feedPane = doc.createElement('imp-pane') as ImpPane;
  feedPane.id = 'pane-feed';
  feedPane.setAttribute('widget', 'swarm.feed');
  feedPane.chrome = 'none';
  const feedSlot = doc.createElement('div');
  feedSlot.className = 'imp-wb-slot';
  feedSlot.dataset['widgetSlot'] = 'swarm.feed';
  feedPane.append(feedSlot);

  const threadPane = doc.createElement('imp-pane') as ImpPane;
  threadPane.id = 'pane-thread';
  threadPane.setAttribute('widget', 'swarm.thread');
  threadPane.chrome = 'none';
  const threadSlot = doc.createElement('div');
  threadSlot.className = 'imp-wb-slot';
  threadSlot.dataset['widgetSlot'] = 'swarm.thread';
  threadPane.append(threadSlot);

  chatSplit.append(feedPane, threadPane);

  const tasksSplit = doc.createElement('imp-split') as ImpSplit;
  tasksSplit.id = 'tasks';
  tasksSplit.className = 'imp-wb-tasks-split';
  tasksSplit.dataset['wbView'] = 'tasks';
  tasksSplit.orientation = 'horizontal';
  tasksSplit.setAttribute('sizes', '0.58 0.42');
  tasksSplit.setAttribute('min-px', '340 320');
  tasksSplit.collapsible = [false, true];
  tasksSplit.hidden = true;

  const tasksPane = doc.createElement('imp-pane') as ImpPane;
  tasksPane.id = 'pane-tasks';
  tasksPane.setAttribute('widget', 'tasks.board');
  tasksPane.chrome = 'none';
  const tasksSlot = doc.createElement('div');
  tasksSlot.className = 'imp-wb-slot';
  tasksSlot.dataset['widgetSlot'] = 'tasks.board';
  tasksPane.append(tasksSlot);

  const taskDetailPane = doc.createElement('imp-pane') as ImpPane;
  taskDetailPane.id = 'pane-task-detail';
  taskDetailPane.setAttribute('widget', 'tasks.detail');
  taskDetailPane.chrome = 'none';
  const taskDetailSlot = doc.createElement('div');
  taskDetailSlot.className = 'imp-wb-slot';
  taskDetailSlot.dataset['widgetSlot'] = 'tasks.detail';
  taskDetailPane.append(taskDetailSlot);

  tasksSplit.append(tasksPane, taskDetailPane);

  const flywheelPane = doc.createElement('imp-pane') as ImpPane;
  flywheelPane.id = 'flywheel';
  flywheelPane.dataset['wbView'] = 'flywheel';
  flywheelPane.setAttribute('widget', 'flywheel.dashboard');
  flywheelPane.chrome = 'none';
  flywheelPane.hidden = true;
  const flywheelSlot = doc.createElement('div');
  flywheelSlot.className = 'imp-wb-slot';
  flywheelSlot.dataset['widgetSlot'] = 'flywheel.dashboard';
  flywheelPane.append(flywheelSlot);

  const quotaPane = doc.createElement('imp-pane') as ImpPane;
  quotaPane.id = 'quota';
  quotaPane.dataset['wbView'] = 'quota';
  quotaPane.setAttribute('widget', 'models.quota');
  quotaPane.chrome = 'none';
  quotaPane.hidden = true;
  const quotaSlot = doc.createElement('div');
  quotaSlot.className = 'imp-wb-slot';
  quotaSlot.dataset['widgetSlot'] = 'models.quota';
  quotaPane.append(quotaSlot);

  const agentsPane = doc.createElement('imp-pane') as ImpPane;
  agentsPane.id = 'agents';
  agentsPane.dataset['wbView'] = 'agents';
  agentsPane.setAttribute('widget', 'swarm.agents');
  agentsPane.chrome = 'none';
  agentsPane.hidden = true;
  const agentsSlot = doc.createElement('div');
  agentsSlot.className = 'imp-wb-slot';
  agentsSlot.dataset['widgetSlot'] = 'swarm.agents';
  agentsPane.append(agentsSlot);

  const settingsPane = doc.createElement('imp-pane') as ImpPane;
  settingsPane.id = 'settings';
  settingsPane.dataset['wbView'] = 'settings';
  settingsPane.setAttribute('widget', 'workbench.settings');
  settingsPane.chrome = 'none';
  settingsPane.hidden = true;
  const settingsSlot = doc.createElement('div');
  settingsSlot.className = 'imp-wb-slot';
  settingsSlot.dataset['widgetSlot'] = 'workbench.settings';
  settingsPane.append(settingsSlot);

  interface ChatLayoutState {
    readonly feedRatio: number;
    readonly swapped: boolean;
    readonly floating: boolean;
    readonly threadCollapsed: boolean;
  }
  const LAYOUT_STORAGE_KEY = wbStorageKey(instanceId, 'layout');
  const LEGACY_LAYOUT_STORAGE_KEY = 'imp.wb.layout.v1';
  const DEFAULT_CHAT_LAYOUT: ChatLayoutState = Object.freeze({
    feedRatio: 0.64,
    swapped: false,
    floating: false,
    threadCollapsed: false,
  });
  const clampFeedRatio = (n: unknown): number => {
    const v = typeof n === 'number' && Number.isFinite(n) ? n : DEFAULT_CHAT_LAYOUT.feedRatio;
    return Math.round(Math.min(0.82, Math.max(0.28, v)) * 1000) / 1000;
  };
  const readStoredLayout = (): ChatLayoutState => {
    if (!win || options.connectEvents === false) return DEFAULT_CHAT_LAYOUT;
    try {
      const raw = win.localStorage?.getItem(LAYOUT_STORAGE_KEY)
        ?? win.localStorage?.getItem(LEGACY_LAYOUT_STORAGE_KEY);
      if (!raw) return DEFAULT_CHAT_LAYOUT;
      const parsed: unknown = JSON.parse(raw);
      if (!isRecord(parsed)) return DEFAULT_CHAT_LAYOUT;
      return Object.freeze({
        feedRatio: clampFeedRatio(parsed['feedRatio']),
        swapped: parsed['swapped'] === true,
        floating: parsed['floating'] === true,
        threadCollapsed: parsed['threadCollapsed'] === true,
      });
    } catch {
      return DEFAULT_CHAT_LAYOUT;
    }
  };
  const writeStoredLayout = (next: ChatLayoutState): void => {
    if (!win || options.connectEvents === false) return;
    try {
      const isDefault =
        Math.abs(next.feedRatio - DEFAULT_CHAT_LAYOUT.feedRatio) < 0.001 &&
        !next.swapped &&
        !next.floating &&
        !next.threadCollapsed;
      if (isDefault) win.localStorage?.removeItem(LAYOUT_STORAGE_KEY);
      else win.localStorage?.setItem(LAYOUT_STORAGE_KEY, JSON.stringify(next));
    } catch {
      // Ignore storage quota/security errors.
    }
  };
  const chatLayout = signal<ChatLayoutState>(readStoredLayout());
  let applyingLayoutAttr = false;
  let undoSeq = 0;
  const applyChatLayout = (next: ChatLayoutState, undoOpts?: { readonly label: string; readonly coalesceKey?: string }): void => {
    const prev = chatLayout.peek();
    const clean: ChatLayoutState = Object.freeze({
      feedRatio: clampFeedRatio(next.feedRatio),
      swapped: Boolean(next.swapped),
      floating: Boolean(next.floating),
      threadCollapsed: Boolean(next.threadCollapsed),
    });
    if (
      Math.abs(prev.feedRatio - clean.feedRatio) < 0.001 &&
      prev.swapped === clean.swapped &&
      prev.floating === clean.floating &&
      prev.threadCollapsed === clean.threadCollapsed
    ) {
      return;
    }
    chatLayout.value = clean;
    writeStoredLayout(clean);
    if (undoOpts) {
      dispatcher.undoStack.push(
        {
          id: `wb-layout-${++undoSeq}`,
          commandId: 'workbench.layout',
          label: undoOpts.label,
          timestamp: Date.now(),
          source: 'omnibox',
          undo: () => {
            chatLayout.value = prev;
            writeStoredLayout(prev);
          },
          redo: () => {
            chatLayout.value = clean;
            writeStoredLayout(clean);
          },
        },
        undoOpts.coalesceKey ? { coalesceKey: undoOpts.coalesceKey, coalesceWindowMs: 400 } : undefined,
      );
    }
  };

  const peekEdgeBtn = doc.createElement('button');
  peekEdgeBtn.type = 'button';
  peekEdgeBtn.className = 'imp-wb-peek-edge';
  peekEdgeBtn.dataset['part'] = 'peek-edge';
  peekEdgeBtn.setAttribute('aria-label', 'Restore collapsed thread pane');
  peekEdgeBtn.title = 'Restore thread pane';
  peekEdgeBtn.hidden = true;
  peekEdgeBtn.addEventListener('click', () => {
    applyChatLayout({ ...chatLayout.peek(), threadCollapsed: false }, { label: 'Restore thread pane' });
  }, { signal: ac.signal });

  chatSplit.addEventListener('imp-change', (ev: Event) => {
    if (ev.target !== chatSplit || applyingLayoutAttr || !params.peek().thread) return;
    const detail = (ev as CustomEvent<{ sizes?: readonly number[]; collapsed?: readonly number[] }>).detail;
    if (!detail) return;
    const cur = chatLayout.peek();
    const threadIdx = cur.swapped ? 0 : 1;
    const feedIdx = cur.swapped ? 1 : 0;
    const collapsedSet = Array.isArray(detail.collapsed) ? detail.collapsed : [];
    const nextCollapsed = collapsedSet.includes(threadIdx);
    const rawFeed = Array.isArray(detail.sizes) && typeof detail.sizes[feedIdx] === 'number'
      ? detail.sizes[feedIdx]!
      : cur.feedRatio;
    const nextRatio = nextCollapsed ? cur.feedRatio : clampFeedRatio(rawFeed);
    applyChatLayout(
      { ...cur, feedRatio: nextRatio, threadCollapsed: nextCollapsed },
      {
        label: nextCollapsed !== cur.threadCollapsed ? 'Toggle thread collapse' : 'Resize Chat split',
        ...(nextCollapsed === cur.threadCollapsed ? { coalesceKey: 'wb.split.resize' } : {}),
      },
    );
  }, { signal: ac.signal });

  // Mobile left-edge swipe-back on the focused thread pane (yields to horizontal scrollers & frames).
  let swipeStart: { readonly x: number; readonly y: number; readonly id: number } | null = null;
  threadPane.addEventListener('pointerdown', (ev: PointerEvent) => {
    if (viewportWidth.peek() >= MOBILE_BREAKPOINT_PX || !params.peek().thread) return;
    if (ev.pointerType && !ev.isPrimary) return;
    if (isInHorizontalScroller(threadPane, ev.target)) return;
    const rect = threadPane.getBoundingClientRect();
    if (ev.clientX - rect.left <= 28) {
      swipeStart = { x: ev.clientX, y: ev.clientY, id: ev.pointerId };
    }
  }, { signal: ac.signal, passive: true });
  threadPane.addEventListener('pointerup', (ev: PointerEvent) => {
    if (!swipeStart || swipeStart.id !== ev.pointerId) return;
    const dx = ev.clientX - swipeStart.x;
    const dy = Math.abs(ev.clientY - swipeStart.y);
    swipeStart = null;
    if (dx >= 56 && dy <= 48 && viewportWidth.peek() < MOBILE_BREAKPOINT_PX && params.peek().thread) {
      goBack();
    }
  }, { signal: ac.signal, passive: true });
  threadPane.addEventListener('pointercancel', (ev: PointerEvent) => {
    if (swipeStart && swipeStart.id === ev.pointerId) swipeStart = null;
  }, { signal: ac.signal, passive: true });

  let taskSwipeStart: { readonly x: number; readonly y: number; readonly id: number } | null = null;
  taskDetailPane.addEventListener('pointerdown', (ev: PointerEvent) => {
    if (viewportWidth.peek() >= MOBILE_BREAKPOINT_PX || !params.peek().task) return;
    if (ev.pointerType && !ev.isPrimary) return;
    if (isInHorizontalScroller(taskDetailPane, ev.target)) return;
    const rect = taskDetailPane.getBoundingClientRect();
    if (ev.clientX - rect.left <= 28) {
      taskSwipeStart = { x: ev.clientX, y: ev.clientY, id: ev.pointerId };
    }
  }, { signal: ac.signal, passive: true });
  taskDetailPane.addEventListener('pointerup', (ev: PointerEvent) => {
    if (!taskSwipeStart || taskSwipeStart.id !== ev.pointerId) return;
    const dx = ev.clientX - taskSwipeStart.x;
    const dy = Math.abs(ev.clientY - taskSwipeStart.y);
    taskSwipeStart = null;
    if (dx >= 56 && dy <= 48 && viewportWidth.peek() < MOBILE_BREAKPOINT_PX && params.peek().task) {
      goBack();
    }
  }, { signal: ac.signal, passive: true });
  taskDetailPane.addEventListener('pointercancel', (ev: PointerEvent) => {
    if (taskSwipeStart && taskSwipeStart.id === ev.pointerId) taskSwipeStart = null;
  }, { signal: ac.signal, passive: true });

  const approvalsEnabled = liveSync || typeof options.backend?.fetchPendingApprovals === 'function';
  approvals = createWorkbenchApprovals({
    doc,
    signal: ac.signal,
    enabled: approvalsEnabled,
    getStoreId: () => state.sync.peek().storeId || storeId,
    isOffline: isClientOffline,
    canOpenTask: () => !disabledPlugins.peek().includes('tasks'),
    onOpenTask: (taskId) => {
      navigateView('tasks', { task: taskId }, { history: 'push' });
    },
    fetchPending: (req) => (backend.fetchPendingApprovals ?? httpBackend.fetchPendingApprovals!)(req),
    respond: (input) => (backend.respondApproval ?? httpBackend.respondApproval!)(input),
  });
  stopApprovalsLink = effect(() => {
    void disabledPlugins.value;
    approvals?.syncTaskLink();
  });

  viewsEl.append(chatSplit, peekEdgeBtn, tasksSplit, flywheelPane, quotaPane, agentsPane, settingsPane, approvals.element);

  const bottombarPane = doc.createElement('imp-pane') as ImpPane;
  bottombarPane.id = 'pane-bottombar';
  bottombarPane.setAttribute('slot', 'bottombar');
  bottombarPane.dataset['slot'] = 'bottombar';
  bottombarPane.setAttribute('widget', 'workbench.bottombar');
  bottombarPane.chrome = 'none';

  shell.append(topbarPane, railPane, viewsEl, bottombarPane);
  root.replaceChildren(shell, confirmGate);

  const uiAssetBase = resolveUiAssetBase(doc, client.baseUrl);
  const feedback = createWorkbenchFeedback({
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
      return {
        url: urlDriver.href(),
        view: p.view,
        threadId: p.thread,
        focusedPane: p.view === 'chat' ? (p.thread ? 'pane-thread' : 'pane-feed') : p.view,
        viewportMode: viewportMode.peek(),
        syncPhase: syncPhase.peek(),
        lastSeq: lastSeq.peek(),
        pendingCount: state.sync.peek().visiblePendingCount ?? state.sync.peek().pendingCount,
      };
    },
    getRecentErrors: () => recentErrors,
    submit: (req) => backend.submitFeedback(req),
    state,
    offlineCache: activeOfflineCache,
    openSettings: () => navigateView('settings', { q: 'feedback' }),
    signal: ac.signal,
  });
  feedbackOpenPeek = () => feedback.open.peek();

  const feedbackChordLabel = computed<string>(() => {
    const c = openFeedbackChord.value;
    return c ? formatChord(c, platform) : '';
  });

  viewsEl.addEventListener(
    'imp-workbench-detail',
    (ev) => {
      const raw = (ev as CustomEvent<unknown>).detail;
      if (!isRecord(raw) || typeof raw['view'] !== 'string' || !isWorkbenchViewId(raw['view'])) return;
      const targetView = raw['view'];
      const rawSegs = Array.isArray(raw['segments']) ? raw['segments'] : [];
      const segments: WorkbenchDetailBreadcrumbSegment[] = [];
      for (const item of rawSegs) {
        if (!isRecord(item) || typeof item['label'] !== 'string') continue;
        const label = item['label'].trim();
        if (!label) continue;
        const title = typeof item['title'] === 'string' && item['title'].trim() ? item['title'].trim() : undefined;
        const meta = typeof item['meta'] === 'string' && item['meta'].trim() ? item['meta'].trim() : undefined;
        const badge = typeof item['badge'] === 'number' && Number.isFinite(item['badge']) && item['badge'] >= 1
          ? Math.floor(item['badge'])
          : undefined;
        const rawMentionBadge = typeof item['mentionBadge'] === 'number'
          && Number.isFinite(item['mentionBadge'])
          && item['mentionBadge'] >= 1
          ? Math.floor(item['mentionBadge'])
          : undefined;
        const mentionBadge = rawMentionBadge !== undefined
          ? (badge !== undefined ? Math.min(badge, rawMentionBadge) : rawMentionBadge)
          : undefined;
        const patch = isRecord(item['patch']) ? (item['patch'] as Partial<WorkbenchParams>) : undefined;
        const badgeAction = parseBreadcrumbBadgeAction(item['badgeAction']);
        const mentionBadgeAction = parseBreadcrumbBadgeAction(item['mentionBadgeAction']);
        const action = parseWorkbenchViewAction(item['action']) ?? undefined;
        segments.push({
          label,
          ...(title ? { title } : {}),
          ...(meta ? { meta } : {}),
          ...(badge !== undefined ? { badge } : {}),
          ...(mentionBadge !== undefined ? { mentionBadge } : {}),
          ...(badgeAction ? { badgeAction } : {}),
          ...(mentionBadgeAction ? { mentionBadgeAction } : {}),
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
            && sameBadgeAction(ps.mentionBadgeAction, s.mentionBadgeAction);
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

  const viewActionSignals = new Map<WorkbenchViewId, { readonly signal: AbortSignal; readonly onAbort: () => void }>();
  const clearViewActionSignal = (targetView: WorkbenchViewId): void => {
    const prev = viewActionSignals.get(targetView);
    if (!prev) return;
    prev.signal.removeEventListener('abort', prev.onAbort);
    viewActionSignals.delete(targetView);
  };
  const setViewAction = (targetView: WorkbenchViewId, next: BreadcrumbAction | null, regSignal?: AbortSignal): void => {
    if (next && regSignal?.aborted) return;
    const curMap = viewActions.peek();
    const prev = curMap[targetView];
    if (!next) {
      const bound = viewActionSignals.get(targetView)?.signal;
      if (regSignal && bound && bound !== regSignal) return;
      clearViewActionSignal(targetView);
      if (!prev) return;
      const copy = { ...curMap };
      delete copy[targetView];
      viewActions.value = copy;
      return;
    }
    if (viewActionSignals.get(targetView)?.signal !== regSignal) {
      clearViewActionSignal(targetView);
      if (regSignal) {
        const onAbort = (): void => {
          if (viewActionSignals.get(targetView)?.signal !== regSignal) return;
          setViewAction(targetView, null);
        };
        viewActionSignals.set(targetView, { signal: regSignal, onAbort });
        regSignal.addEventListener('abort', onAbort, { once: true });
      }
    }
    if (sameViewAction(prev, next)) return;
    viewActions.value = { ...curMap, [targetView]: next };
  };
  ac.signal.addEventListener('abort', () => {
    for (const v of [...viewActionSignals.keys()]) clearViewActionSignal(v);
  }, { once: true });

  viewsEl.addEventListener(
    WORKBENCH_VIEW_ACTION_EVENT,
    (ev) => {
      const raw = (ev as CustomEvent<unknown>).detail;
      if (!isRecord(raw) || typeof raw['view'] !== 'string' || !isWorkbenchViewId(raw['view'])) return;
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

  const viewToolbarSignals = new Map<WorkbenchViewId, { readonly signal: AbortSignal; readonly onAbort: () => void }>();
  const clearViewToolbarSignal = (targetView: WorkbenchViewId): void => {
    const prev = viewToolbarSignals.get(targetView);
    if (!prev) return;
    prev.signal.removeEventListener('abort', prev.onAbort);
    viewToolbarSignals.delete(targetView);
  };
  const setViewToolbar = (targetView: WorkbenchViewId, next: WorkbenchViewToolbar | null, regSignal?: AbortSignal): void => {
    const isEmpty = !next || (next.actions.length === 0 && next.tabs === null);
    if (!isEmpty && regSignal?.aborted) return;
    const curMap = viewToolbars.peek();
    const prev = curMap[targetView];
    if (isEmpty) {
      const bound = viewToolbarSignals.get(targetView)?.signal;
      if (regSignal && bound && bound !== regSignal) return;
      clearViewToolbarSignal(targetView);
      if (!prev) return;
      const copy = { ...curMap };
      delete copy[targetView];
      viewToolbars.value = copy;
      return;
    }
    if (viewToolbarSignals.get(targetView)?.signal !== regSignal) {
      clearViewToolbarSignal(targetView);
      if (regSignal) {
        const onAbort = (): void => {
          if (viewToolbarSignals.get(targetView)?.signal !== regSignal) return;
          setViewToolbar(targetView, null);
        };
        viewToolbarSignals.set(targetView, { signal: regSignal, onAbort });
        regSignal.addEventListener('abort', onAbort, { once: true });
      }
    }
    if (sameViewToolbar(prev, next)) return;
    viewToolbars.value = { ...curMap, [targetView]: next };
  };
  ac.signal.addEventListener('abort', () => {
    for (const v of [...viewToolbarSignals.keys()]) clearViewToolbarSignal(v);
  }, { once: true });

  viewsEl.addEventListener(
    WORKBENCH_VIEW_ACTIONS_EVENT,
    (ev) => {
      const raw = (ev as CustomEvent<unknown>).detail;
      if (!isRecord(raw) || typeof raw['view'] !== 'string' || !isWorkbenchViewId(raw['view'])) return;
      const targetView = raw['view'];
      const regSignal = raw['signal'] instanceof AbortSignal ? raw['signal'] : undefined;
      const parsed = parseWorkbenchViewActions(raw);
      if (!parsed) return;
      setViewToolbar(targetView, parsed, regSignal);
    },
    { signal: ac.signal },
  );

  let chatUnreadReg: { readonly signal: AbortSignal; readonly onAbort: () => void } | null = null;
  const clearChatUnreadReg = (): void => {
    if (!chatUnreadReg) return;
    chatUnreadReg.signal.removeEventListener('abort', chatUnreadReg.onAbort);
    chatUnreadReg = null;
  };
  const setPluginChatUnread = (next: number | null, nextMentions: number | null, regSignal?: AbortSignal): void => {
    if (next !== null && regSignal?.aborted) return;
    if (next === null) {
      if (regSignal && chatUnreadReg && chatUnreadReg.signal !== regSignal) return;
      clearChatUnreadReg();
      if (pluginChatUnread.peek() !== null) pluginChatUnread.value = null;
      if (pluginChatMentions.peek() !== null) pluginChatMentions.value = null;
      return;
    }
    if (chatUnreadReg?.signal !== regSignal) {
      clearChatUnreadReg();
      if (regSignal) {
        const onAbort = (): void => {
          if (chatUnreadReg?.signal !== regSignal) return;
          setPluginChatUnread(null, null);
        };
        chatUnreadReg = { signal: regSignal, onAbort };
        regSignal.addEventListener('abort', onAbort, { once: true });
      }
    }
    if (shellUnreadCount.peek() !== 0 || shellUnreadMentionCount.peek() !== 0) syncShellUnread(shellUnread.clear());
    const clampedMentions = Math.min(next, Math.max(0, nextMentions ?? 0));
    if (next === 0 && unreadMention.peek()) unreadMention.value = false;
    if (pluginChatUnread.peek() !== next) pluginChatUnread.value = next;
    if (pluginChatMentions.peek() !== clampedMentions) pluginChatMentions.value = clampedMentions;
  };
  ac.signal.addEventListener('abort', clearChatUnreadReg, { once: true });

  const onViewUnread = (ev: Event): void => {
    const raw = (ev as CustomEvent<unknown>).detail;
    if (!isRecord(raw) || raw['view'] !== 'chat') return;
    const parsed = parseWorkbenchViewUnreadCount(raw['count']);
    if (parsed === undefined) return;
    const parsedMentions = parsed === null ? null : (parseWorkbenchViewUnreadCount(raw['mentions']) ?? 0);
    const regSignal = raw['signal'] instanceof AbortSignal ? raw['signal'] : undefined;
    setPluginChatUnread(parsed, parsedMentions, regSignal);
  };
  viewsEl.addEventListener(WORKBENCH_VIEW_UNREAD_EVENT, onViewUnread, { signal: ac.signal });
  doc.addEventListener(
    WORKBENCH_VIEW_UNREAD_EVENT,
    (ev) => { if (ev.target === doc) onViewUnread(ev); },
    { signal: ac.signal },
  );

  const isMobileThread = computed<boolean>(() => {
    const p = params.value;
    return p.view === 'chat' && resolveChatPageSearchScope({
      thread: p.thread,
      viewportWidth: viewportWidth.value,
    }) === 'thread';
  });
  const pageSearchRouteKey = computed<string>(() => {
    const p = params.value;
    const layout = chatLayout.value;
    const threadMode = p.view === 'chat' && p.thread
      ? (isMobileThread.value ? 'm' : (viewportWidth.value >= DRAWER_BREAKPOINT_PX && !layout.floating && layout.threadCollapsed ? 'c' : 'd'))
      : '';
    return [
      p.view, p.channel, p.thread, threadMode, p.task, p.tab,
      p.agent, p.human, p.pool, p.model, p.section, p.focus,
    ].join('\0');
  });
  const pageSearchSyncVersion = computed<number>(() => state.sync.value.lastSeq);
  const pageSearchFilterKey = computed<string>(() => {
    const p = params.value;
    const tbKeys = Object.keys(viewToolbars.value).join(',');
    const wCount = Object.keys(widgetRegistry.value).length;
    return [p.q, p.filter, p.status, p.modified, p.scope, p.executor, p.source, tbKeys, wCount].join('\0');
  });

  const activeViewActions = computed<readonly TopbarViewAction[]>(() => {
    if (isMobileThread.value) return EMPTY_VIEW_ACTIONS;
    return stripSearchViewActions(viewToolbars.value[view.value]?.actions ?? EMPTY_VIEW_ACTIONS);
  });
  const activeViewTabs = computed<TopbarViewTabs | null>(
    () => viewToolbars.value[view.value]?.tabs ?? null,
  );

  attachThemeLogoSync(doc, ac.signal);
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
    let atts: OmniboxAttachment[] = [];
    if (entry.action?.kind === ACTION_REPLY_SEND) {
      const p = entry.action.payload;
      body = typeof p['body'] === 'string' ? p['body'] : '';
      const t = isRecord(p['target']) ? p['target'] : null;
      if (t?.['kind'] === 'thread' && typeof t['threadId'] === 'string') replyTo = t['threadId'].trim();
      atts = extractOutboxAttachments(p['attachments']);
    } else {
      const mb = findMessagePutOp(entry);
      if (!mb) return false;
      body = typeof mb['body'] === 'string' ? mb['body'] : '';
      replyTo = (typeof mb['reply_to'] === 'string' && mb['reply_to'].trim())
        || (typeof mb['thread_id'] === 'string' && mb['thread_id'].trim())
        || '';
      atts = extractOutboxAttachments(mb['attachments']);
    }
    const target: WorkbenchOmniboxTarget = replyTo
      ? Object.freeze({ kind: 'thread', threadId: replyTo, shortId: formatThreadShortId(replyTo) })
      : Object.freeze({ kind: 'omni' });
    const key = omniboxTargetKey(target);
    if (atts.length > 0) await pinDraftAttachments(key, atts);
    omniboxRef.restoreDraft(target, body, atts);
    return true;
  };

  mountWorkbenchTopbar(topbarPane, {
    view,
    breadcrumbs,
    viewActions: activeViewActions,
    viewTabs: activeViewTabs,
    slots: chromeSlots,
    navigateView: (vid) => {
      if (isWorkbenchViewId(vid)) navigateView(vid);
    },
    dispatcher,
    signal: ac.signal,
    updateAvailable: updateAvailableBuildId,
    onReload: async () => {
      await hotReload.manualReload();
      return lastReloadTriggered;
    },
    ...(hasSwitcher ? { onOpenSwitcher: () => platformAdapter.openInstanceSwitcher() } : {}),
    sync: {
      state,
      hideReview: isMobileThread,
      canRestoreDraft: canRestoreOutboxDraft,
      onRestoreDraft: restoreOutboxDraft,
      onNotify: (message, tone) => {
        toast({ title: message, tone, durationMs: 2500, document: doc });
      },
    },
    feedback: {
      enabled: feedbackEnabled,
      open: feedback.open,
      opening: feedback.opening,
      queuedCount: feedback.queuedCount,
      chord: feedbackChordLabel,
      onOpen: (trigger, source) =>
        dispatcher.dispatch('workbench.feedback.open', undefined, { source, target: trigger }),
    },
  });

  const bottombar = mountWorkbenchBottombar(bottombarPane, {
    view,
    canGoBack,
    unreadMention,
    unreadCount: chatUnreadCount,
    unreadMentionCount: chatUnreadMentionCount,
    pendingRestartCount,
    keyboardOpen,
    slots: chromeSlots,
    navigateView: (vid) => {
      if (isWorkbenchViewId(vid)) navigateView(vid);
    },
    dispatcher,
    signal: ac.signal,
    railRoot: railPane,
    onModeChange: () => {
      shell.measure();
    },
  });
  omniboxHostEl = bottombar.omniboxHost;

  const contextPrefill = computed<string>(() => {
    const p = params.value;
    if (p.view !== 'agents' || p.human || disabledPlugins.value.includes('swarm')) return '';
    return resolveAgentMentionPrefill(p.agent || p.focus);
  });

  const omnibox = mountWorkbenchOmnibox(bottombar.omniboxHost, {
    view,
    thread,
    contextPrefill,
    chipDismissed,
    drafts,
    offline: settingsOffline,
    dispatcher,
    keyEngine,
    state,
    slashAliases: CORE_SLASH_ALIASES,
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
        const key = omniboxRef ? omniboxTargetKey(omniboxRef.target.peek()) : 'omni';
        return uploadOrStageAttachment(file, key, () => backend.uploadSourceAttachment(source, file, sig), sig);
      },
      loadCachedRecents,
      listRecents: listRecentAttachments,
      recordRecent: recordRecentAttachment,
      pruneRecent: pruneRecentAttachment,
      verifyRecent: verifyRecentAttachment,
      acquirePreview: acquireAttachmentPreview,
    },
    uploadAttachment: (file, draftKey, sig) => {
      const key = draftKey || (omniboxRef ? omniboxTargetKey(omniboxRef.target.peek()) : 'omni');
      return uploadOrStageAttachment(file, key, () => backend.uploadBlob(file, sig), sig);
    },
    onRemoveAttachment: (att, draftKey) => {
      void (async () => {
        const before = BLOB_ID_RE.test(att.blobId)
          ? await activeOfflineCache.getBlob(att.blobId).catch(() => null)
          : null;
        await removeStagedDraftAttachment(state, activeOfflineCache, drafts, draftKey, att.blobId);
        if (before?.state === 'staged') {
          const after = await activeOfflineCache.getBlob(att.blobId).catch(() => null);
          if (!after) await pruneRecentAttachment(att.blobId);
        }
      })();
    },
    onPrepareSendAttachments: (atts) => prepareStagedAttachmentsForSend(state, activeOfflineCache, atts),
    onSentAttachments: (atts, draftKey) => {
      void releaseDraftAttachmentPins(activeOfflineCache, drafts, draftKey, atts);
    },
    onRestoreAttachments: (atts, draftKey) => {
      void pinDraftAttachments(draftKey, atts);
    },
    jumpToChat: (tid) => {
      if (tid) {
        setParams({ view: 'chat', thread: tid }, { history: 'push' });
      } else {
        navigateView('chat');
      }
      queueMicrotask(() => {
        if (!shouldSuppressAutoFocus(win)) omnibox.focus(false);
      });
    },
    signal: ac.signal,
  });
  omniboxRef = omnibox;

  let lastChatPaneFocus: 'thread' | 'feed' | null = null;
  let lastChatFocusThread = params.peek().thread;
  viewsEl.addEventListener('focusin', (ev) => {
    const t = ev.target as Node | null;
    if (!t) return;
    if (threadPane.contains(t)) {
      lastChatPaneFocus = 'thread';
      lastChatFocusThread = params.peek().thread;
    } else if (feedPane.contains(t)) {
      lastChatPaneFocus = 'feed';
      lastChatFocusThread = params.peek().thread;
    }
  }, { signal: ac.signal });
  const isChatThreadHidden = (): boolean => {
    const layout = chatLayout.peek();
    return viewportWidth.peek() >= DRAWER_BREAKPOINT_PX && !layout.floating && layout.threadCollapsed;
  };
  const getActiveChatSearchScope = (): 'thread' | 'feed' => {
    const tid = params.peek().thread;
    if (tid !== lastChatFocusThread) {
      lastChatPaneFocus = null;
      lastChatFocusThread = tid;
    }
    const ae = doc.activeElement;
    return resolveChatPageSearchScope({
      thread: tid,
      viewportWidth: viewportWidth.peek(),
      threadHidden: isChatThreadHidden(),
      threadFocused: Boolean(ae && threadPane.contains(ae)) || lastChatPaneFocus === 'thread',
      threadTargeted: omnibox.target.peek().kind === 'thread',
    });
  };
  const fallbackRouteFilterLabel = (): string => {
    const p = params.peek();
    const parts: string[] = [];
    if (p.modified === '1' || p.modified === 'true') parts.push('Modified');
    if (p.status && p.status !== 'all') parts.push(p.status);
    if (p.filter) parts.push(p.filter);
    if (p.q) parts.push(p.q);
    return parts.join(' \u00b7 ');
  };
  const getPrimaryViewRoot = (v: WorkbenchViewId): HTMLElement => {
    if (v === 'chat') return feedPane;
    if (v === 'tasks') return tasksPane.hidden ? taskDetailPane : tasksPane;
    if (v === 'flywheel') return flywheelPane;
    if (v === 'agents') return agentsPane;
    if (v === 'quota') return quotaPane;
    return settingsPane;
  };
  const pageSearch = createWorkbenchPageSearch({
    omnibox: omnibox.element,
    shell,
    filterBarHost: omnibox.element.parentElement ?? bottombar.omniboxHost,
    getViewRoot: () => {
      const v = params.peek().view;
      if (v === 'chat') return getActiveChatSearchScope() === 'thread' ? threadPane : feedPane;
      return getPrimaryViewRoot(v);
    },
    getViewMeta: () => {
      const v = view.peek();
      return v === 'chat' && getActiveChatSearchScope() === 'thread'
        ? THREAD_PAGE_SEARCH_META
        : PAGE_SEARCH_META[v];
    },
    getScopes: (): readonly WorkbenchPageSearchScope[] => {
      const p = params.peek();
      if (p.view === 'chat' && p.thread && !isChatThreadHidden()) {
        const threadScope: WorkbenchPageSearchScope = {
          id: 'thread',
          label: THREAD_PAGE_SEARCH_META.label,
          root: threadPane,
          meta: THREAD_PAGE_SEARCH_META,
          actionId: THREAD_PAGE_SEARCH_ACTION_ID,
          filterBox: null,
        };
        if (isMobileThread.peek()) return [threadScope];
        return [
          threadScope,
          {
            id: 'chat',
            label: PAGE_SEARCH_META.chat.label,
            root: feedPane,
            meta: PAGE_SEARCH_META.chat,
            actionId: 'filter',
            fallbackFilterLabel: fallbackRouteFilterLabel,
          },
        ];
      }
      const meta = PAGE_SEARCH_META[p.view];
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
    filterKey: pageSearchFilterKey,
    syncVersion: pageSearchSyncVersion,
    signal: ac.signal,
  });
  extraProviders.value = Object.freeze([pageSearch.provider, pageSearch.tagProvider, ...extraProviders.peek()]);

  registerPageSearchHost(shell, (req) => {
    const inThread = threadPane.contains(req.scopeRoot);
    const meta = inThread ? THREAD_PAGE_SEARCH_META : PAGE_SEARCH_META[view.peek()];
    pageSearch.toggle({
      trigger: req.trigger ?? null,
      actionId: req.actionId ?? (inThread ? THREAD_PAGE_SEARCH_ACTION_ID : 'search-scope'),
      scopeId: meta.view,
      ...(inThread ? { filterBox: null } : {}),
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
  }, { signal: ac.signal });

  let settingsPersistChain: Promise<unknown> = Promise.resolve();
  let pendingSettingWrites = 0;
  let deferredSnapshot: SettingsSnapshot | null = null;
  const deferredChangedPaths = new Set<string>();
  const persistSettingOnce = async (
    path: string,
    value: unknown,
    reset = false,
  ): Promise<{ readonly ok: boolean; readonly error?: string }> => {
    try {
      if (isActionOffline()) return { ok: false, error: UNAVAILABLE_OFFLINE };
      const snap = settingsSnapshot.peek() ?? (await hydrateSettings());
      if (isActionOffline()) return { ok: false, error: UNAVAILABLE_OFFLINE };
      if (!snap) return { ok: false, error: 'Settings unavailable.' };
      if (!snap.file.writable) return { ok: false, error: 'config.toml is read-only.' };
      const field = findSettingField(snap, path);
      if (!field) return { ok: false, error: `Unknown setting ${path}.` };
      if (field.locked) return { ok: false, error: field.lockReason || `${field.title} is locked.` };
      const op = reset ? ({ op: 'unset', path } as const) : ({ op: 'set', path, value } as const);
      const res = await backend.settings.patchSettings(snap.file.baseHash, [op]);
      if (res.ok) {
        settingsSnapshot.value = res.snapshot;
        // Defer intermediate snapshots until the serialized write queue drains so newer optimistic
        // appearance changes never flash back, while still flushing if a trailing write fails.
        deferredSnapshot = res.snapshot;
        for (const cp of res.changedPaths) deferredChangedPaths.add(cp);
        return { ok: true };
      }
      return { ok: false, error: res.error || `Could not update ${field.title}.` };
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
  ): Promise<{ readonly ok: boolean; readonly error?: string }> => {
    pendingSettingWrites += 1;
    const run = settingsPersistChain.then(
      () => persistSettingOnce(path, value, reset),
      () => persistSettingOnce(path, value, reset),
    );
    settingsPersistChain = run;
    return run;
  };

  const applyDefaultModel = async (
    model: string,
    opts?: { readonly reset?: boolean; readonly recordUndo?: boolean },
  ): Promise<{ readonly ok: boolean; readonly error?: string }> => {
    if (isActionOffline()) throw makeOfflineOneWayError();
    const snap = settingsSnapshot.peek() ?? (await hydrateSettings());
    const prevField = snap ? findSettingField(snap, 'models.default') : null;
    const prevModified = Boolean(prevField?.modified);
    const prevValue = typeof prevField?.effectiveValue === 'string' ? prevField.effectiveValue : '';
    const doReset = opts?.reset === true || model.length === 0;
    const res = await persistSettingIfAvailable('models.default', model, doReset);
    if (res.ok && opts?.recordUndo !== false && (doReset ? prevModified : prevValue !== model)) {
      dispatcher.undoStack.push({
        id: `wb-model-${++undoSeq}`,
        commandId: 'models.set_default',
        label: doReset ? 'Reset default model' : `Set default model to ${model}`,
        timestamp: Date.now(),
        source: 'omnibox',
        undo: async () => {
          if (prevModified && prevValue) await persistSettingIfAvailable('models.default', prevValue, false);
          else await persistSettingIfAvailable('models.default', '', true);
        },
        redo: async () => {
          await persistSettingIfAvailable('models.default', model, doReset);
        },
      });
    }
    return res;
  };

  let autoBrowseTargetKey: string | null = null;
  omnibox.element.addEventListener('imp-input', () => {
    autoBrowseTargetKey = null;
  }, { signal: ac.signal });
  const focusOmniboxPlain = (): void => {
    if (isElementInert(omnibox.element)) return;
    if (pageSearch.open.peek()) pageSearch.close(false);
    const curKey = omniboxTargetKey(omnibox.target.peek());
    const isAutoBrowse = autoBrowseTargetKey !== null && autoBrowseTargetKey === curKey;
    autoBrowseTargetKey = null;
    if (omnibox.getDraftValue() === '?' && (omnibox.element.popupOpen || isAutoBrowse)) {
      omnibox.restoreTransientDraft();
    }
    omnibox.element.closeModal();
    omnibox.focus(false);
  };

  const coreCommands: readonly CommandSpec[] = [
    {
      id: 'workbench.omnibox.focus',
      title: 'Focus Omnibox',
      description: 'Open the Omnibox command palette or focus the bottom Omnibox input.',
      category: 'Workbench',
      door: 'two-way',
      capabilities: [],
      run: () => {
        if (pageSearch.open.peek()) pageSearch.close(false);
        if (!omnibox.getDraftValue().trim()) {
          omnibox.element.openBrowse('?');
          autoBrowseTargetKey = omniboxTargetKey(omnibox.target.peek());
        } else {
          omnibox.focus(true);
        }
      },
    },
    {
      id: 'omnibox.focus',
      title: 'Focus Omnibox',
      description: 'Focus the Omnibox input without opening the browse palette.',
      category: 'Workbench',
      door: 'two-way',
      capabilities: [],
      expose: { omnibox: false, webmcp: 'never' },
      run: focusOmniboxPlain,
    },
    {
      id: 'workbench.feedback.open',
      title: 'Send feedback',
      description: 'Capture a secret-masked screenshot and open Send Feedback.',
      category: 'Workbench',
      door: 'two-way',
      capabilities: [],
      run: async (_args, ctx) => {
        const trigger = ctx.target instanceof HTMLElement && ctx.target.id === FEEDBACK_BUTTON_ID
          ? ctx.target
          : null;
        return feedback.openDialog(trigger);
      },
    },
    {
      id: 'ui.report_issue',
      title: 'Send feedback',
      description: 'Open Send Feedback dialog.',
      category: 'Workbench',
      door: 'two-way',
      capabilities: [],
      expose: { omnibox: false, webmcp: 'never' },
      run: async (_args, ctx) => {
        const trigger = ctx.target instanceof HTMLElement && ctx.target.id === FEEDBACK_BUTTON_ID
          ? ctx.target
          : null;
        return feedback.openDialog(trigger);
      },
    },
    {
      id: 'workbench.nav.back',
      title: 'Back',
      description: 'Return to the previous view or close the open reply thread.',
      category: 'Navigation',
      door: 'two-way',
      capabilities: [],
      run: () => goBack(),
    },
    {
      id: 'workbench.view.chat',
      title: 'Go to Chat',
      description: 'Open the chronological Omni-Chat stream.',
      category: 'Navigation',
      door: 'two-way',
      capabilities: [],
      run: () => { navigateView('chat'); },
    },
    {
      id: 'workbench.view.tasks',
      title: 'Go to Tasks',
      description: 'Open the Tasks board and decision queue.',
      category: 'Navigation',
      door: 'two-way',
      capabilities: [],
      run: (args) => {
        const focus = typeof args['focus'] === 'string' ? args['focus'].trim() : '';
        const task = typeof args['task'] === 'string' ? args['task'].trim() : '';
        navigateView('tasks', focus || task ? { focus, task } : undefined);
      },
    },
    {
      id: 'workbench.view.flywheel',
      title: 'Go to Flywheel',
      description: 'Open the Flywheel queueing pressure & throughput dashboard.',
      category: 'Navigation',
      door: 'two-way',
      capabilities: [],
      run: (args) => {
        const winArg = typeof args['window'] === 'string' ? args['window'].trim() : '';
        const scope = typeof args['scope'] === 'string' ? args['scope'].trim() : '';
        const executor = typeof args['executor'] === 'string' ? args['executor'].trim() : '';
        const source = typeof args['source'] === 'string' ? args['source'].trim() : '';
        navigateView(
          'flywheel',
          winArg || scope || executor || source
            ? {
                ...(winArg ? { window: winArg } : {}),
                ...(scope ? { scope } : {}),
                ...(executor ? { executor } : {}),
                ...(source ? { source } : {}),
              }
            : undefined,
        );
      },
    },
    {
      id: 'workbench.view.quota',
      title: 'Go to Quota',
      description: 'Open the model & provider Quota view.',
      category: 'Navigation',
      door: 'two-way',
      capabilities: [],
      run: (args) => {
        const tab = typeof args['tab'] === 'string' ? args['tab'].trim() : '';
        const focus = typeof args['focus'] === 'string' ? args['focus'].trim() : '';
        navigateView(
          'quota',
          tab || focus
            ? { ...(tab ? { tab, scope: '' } : {}), focus, pool: '', model: '' }
            : undefined,
        );
      },
    },
    {
      id: 'workbench.view.agents',
      title: 'Go to Agents',
      description: 'Open the live Agents roster view.',
      category: 'Navigation',
      door: 'two-way',
      capabilities: [],
      run: (args) => {
        const status = typeof args['status'] === 'string' ? args['status'] : undefined;
        navigateView('agents', status ? { status } : undefined);
      },
    },
    {
      id: 'workbench.view.settings',
      title: 'Open Settings',
      description: 'Open rolled-up core & plugin Settings.',
      category: 'Navigation',
      door: 'two-way',
      capabilities: [],
      run: (args) => {
        const section = typeof args['section'] === 'string' ? args['section'] : undefined;
        const q = typeof args['q'] === 'string' ? args['q'] : undefined;
        navigateView('settings', {
          ...(section !== undefined ? { section } : {}),
          ...(q !== undefined ? { q } : {}),
        });
      },
    },
    {
      id: 'workbench.settings.open',
      title: 'Open Settings',
      description: 'Open Settings.',
      category: 'Navigation',
      door: 'two-way',
      capabilities: [],
      expose: { omnibox: false, webmcp: 'inspect' },
      run: (args) => {
        const section = typeof args['section'] === 'string' ? args['section'] : undefined;
        const q = typeof args['q'] === 'string' ? args['q'] : undefined;
        navigateView('settings', {
          ...(section !== undefined ? { section } : {}),
          ...(q !== undefined ? { q } : {}),
        });
      },
    },
    {
      id: 'workbench.navigate',
      title: 'Navigate Workbench',
      description: 'Navigate across Workbench views and deep-link parameters.',
      category: 'Navigation',
      door: 'two-way',
      capabilities: [],
      expose: { omnibox: false, webmcp: 'inspect' },
      run: (args) => {
        const cur = params.peek();
        const rawView = typeof args['view'] === 'string' ? args['view'].trim().toLowerCase() : '';
        const targetView: WorkbenchViewId = isWorkbenchViewId(rawView) ? rawView : cur.view;
        const patch: Partial<Record<keyof WorkbenchParams, string>> = {};
        for (const key of [
          'channel', 'thread', 'task', 'tab', 'scope', 'executor', 'source', 'window', 'focus', 'agent', 'human', 'pool', 'model', 'section', 'status', 'q', 'filter', 'modified',
        ] as const) {
          const val = args[key];
          if (typeof val === 'string') patch[key] = val;
          else if (val === null) patch[key] = '';
        }
        const history: 'push' | 'replace' = args['replace'] === true ? 'replace' : 'push';
        if (patch.thread && chatLayout.peek().threadCollapsed) {
          applyChatLayout({ ...chatLayout.peek(), threadCollapsed: false });
        }
        if (targetView !== cur.view) {
          navigateView(targetView, patch as Partial<WorkbenchParams>, { history });
        } else {
          setParams({ ...patch, view: targetView } as Partial<WorkbenchParams>, { history });
        }
      },
    },
    {
      id: 'workbench.omnibox.insert',
      title: 'Insert mention in Omnibox',
      description: 'Insert text or an @mention into the bottom Omnibox and focus it.',
      category: 'Workbench',
      door: 'two-way',
      capabilities: [],
      expose: { omnibox: false, webmcp: 'never' },
      run: (args) => {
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
    },
    {
      id: 'workbench.draft.restore',
      title: 'Restore message draft',
      description: 'Restore a draft message and optional attachments into the Omnibox.',
      category: 'Chat',
      door: 'two-way',
      capabilities: [],
      expose: { omnibox: false, webmcp: 'never' },
      run: (args) => {
        const text = typeof args['text'] === 'string' ? args['text'] : '';
        const key = typeof args['key'] === 'string' ? args['key'] : '';
        const replyTo = typeof args['replyTo'] === 'string' && args['replyTo'].trim()
          ? args['replyTo'].trim()
          : (key.startsWith('thread:') ? key.slice('thread:'.length).trim() : '');
        const attachments = Array.isArray(args['attachments'])
          ? (args['attachments'] as readonly OmniboxAttachment[])
          : [];
        const restoreTarget: WorkbenchOmniboxTarget = replyTo
          ? Object.freeze({ kind: 'thread', threadId: replyTo, shortId: formatThreadShortId(replyTo) })
          : Object.freeze({ kind: 'omni' });
        if (replyTo && params.peek().thread !== replyTo) {
          setParams({ view: 'chat', thread: replyTo }, { history: 'replace' });
        }
        if (attachments.length > 0) {
          return pinDraftAttachments(omniboxTargetKey(restoreTarget), attachments).then(() => {
            omnibox.restoreDraft(restoreTarget, text, attachments);
          });
        }
        omnibox.restoreDraft(restoreTarget, text, attachments);
        return undefined;
      },
    },
    {
      id: 'workbench.chat.find',
      title: 'Find in Chat',
      description: 'Filter Omni-Chat messages by text, @agent, or tag.',
      category: 'Chat',
      door: 'two-way',
      capabilities: [],
      run: (args) => {
        const q = typeof args['q'] === 'string' ? args['q'] : '';
        navigateView('chat', { q });
      },
    },
    {
      id: 'workbench.chat.mark_read',
      title: 'Mark Chat as read',
      description: 'Clear unread Chat indicator.',
      category: 'Chat',
      door: 'two-way',
      capabilities: [],
      run: () => {
        unreadMention.value = false;
        syncShellUnread(shellUnread.clear());
        doc.dispatchEvent(new CustomEvent(WORKBENCH_MARK_READ_EVENT, { detail: { view: 'chat' } }));
      },
    },
    {
      id: 'swarm.message.send',
      title: 'Send message',
      description: 'Send a message to the active Omni feed or focused thread via the durable outbox.',
      category: 'Chat',
      door: 'two-way',
      capabilities: [],
      run: async (args) => {
        const body = typeof args['body'] === 'string' ? args['body'] : '';
        const mentions = Array.isArray(args['mentions'])
          ? args['mentions'].filter((x): x is string => typeof x === 'string')
          : [];
        const attachments = Array.isArray(args['attachments'])
          ? (args['attachments'] as readonly OmniboxAttachment[])
          : [];
        const replyTo = typeof args['replyTo'] === 'string' ? args['replyTo'].trim() : '';
        const sendTarget: WorkbenchOmniboxTarget = replyTo
          ? Object.freeze({ kind: 'thread', threadId: replyTo, shortId: formatThreadShortId(replyTo) })
          : Object.freeze({ kind: 'omni' });
        if (body.trim().length === 0 && attachments.length === 0) return null;
        const clientOpId = typeof args['clientOpId'] === 'string' && args['clientOpId'].trim()
          ? args['clientOpId'].trim()
          : undefined;
        const channel = typeof args['channel'] === 'string' && args['channel'].trim()
          ? args['channel'].trim()
          : undefined;
        return await enqueueReplySend(state, {
          target: sendTarget,
          body,
          mentions,
          attachments,
          ...(clientOpId ? { clientOpId } : {}),
          ...(channel ? { channel } : {}),
        });
      },
    },
    {
      id: 'swarm.thread.open',
      title: 'Open reply thread',
      description: 'Open a message reply thread in the Chat split pane.',
      category: 'Chat',
      door: 'two-way',
      capabilities: [],
      expose: { omnibox: false, webmcp: 'inspect' },
      run: (args) => {
        const tid = typeof args['threadId'] === 'string' ? args['threadId'] : '';
        if (tid) openThread(tid, { focusOmnibox: Boolean(args['focusOmnibox']) });
      },
    },
    {
      id: 'swarm.thread.close',
      title: 'Close thread',
      description: 'Close the active reply thread pane.',
      category: 'Chat',
      door: 'two-way',
      capabilities: [],
      run: () => closeThread(),
    },
    {
      id: 'workbench.theme.set',
      title: 'Switch theme',
      description: 'Change theme (default, warm-paper, terminal, terminal-one-dark) or color scheme (light, dark, system).',
      category: 'Appearance',
      door: 'two-way',
      capabilities: [],
      expose: { omnibox: false },
      run: (args) => {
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
    },
    {
      id: 'workbench.focus.set',
      title: 'Focus view or pane',
      description: 'Jump focus to Chat, Tasks, Quota, Guardrails, Agents, Settings, or Omnibox.',
      category: 'Navigation',
      door: 'read',
      capabilities: [],
      expose: { omnibox: false },
      run: (args) => {
        const target = typeof args['target'] === 'string' ? args['target'].trim().toLowerCase() : '';
        if (target === 'omnibox' || !target) {
          omniboxRef?.focus(false);
        } else if (target === 'guardrails') {
          navigateView('quota', { tab: 'guardrails' });
        } else if (isWorkbenchViewId(target)) {
          navigateView(target);
        }
      },
    },
    {
      id: 'workbench.contrast.set',
      title: 'Switch contrast',
      description: 'Set contrast preference (normal, more, system).',
      category: 'Appearance',
      door: 'two-way',
      capabilities: [],
      run: (args) => {
        const val = typeof args['value'] === 'string' ? args['value'].trim().toLowerCase() : '';
        const next = (val === 'normal' || val === 'more' || val === 'system')
          ? val
          : (getResolvedTheme().contrast === 'more' ? 'normal' : 'more');
        setUserPrefs({ contrast: next });
        void persistSettingIfAvailable('ui.contrast', next);
      },
    },
    {
      id: 'workbench.density.set',
      title: 'Switch density',
      description: 'Set interface density (compact, default, comfortable).',
      category: 'Appearance',
      door: 'two-way',
      capabilities: [],
      run: (args) => {
        const val = typeof args['value'] === 'string' ? args['value'].trim().toLowerCase() : 'default';
        if (val === 'compact' || val === 'default' || val === 'comfortable') {
          setUserPrefs({ density: DENSITY_PRESETS[val as DensityPreset] });
          void persistSettingIfAvailable('ui.density', val);
        }
      },
    },
    {
      id: 'workbench.motion.set',
      title: 'Switch motion',
      description: 'Set animation motion mode (system, reduce, full).',
      category: 'Appearance',
      door: 'two-way',
      capabilities: [],
      expose: { omnibox: false },
      run: (args) => {
        const val = typeof args['value'] === 'string' ? args['value'].trim().toLowerCase() : 'system';
        if (val === 'reduce') setUserPrefs({ motionScale: 0 });
        else if (val === 'full') setUserPrefs({ motionScale: 1 });
        else setUserPrefs({ motionScale: 'system' });
      },
    },
    {
      id: 'workbench.model.set',
      title: 'Set default model',
      description: 'Update models.default or open Models & Routing in Settings.',
      category: 'Models',
      door: 'two-way',
      capabilities: ['plugin.action:models'],
      expose: { omnibox: false },
      run: async (args) => {
        const model = typeof args['model'] === 'string' ? args['model'].trim() : '';
        if (!model) {
          navigateView('settings', { section: 'models', q: '' });
          return;
        }
        const res = await applyDefaultModel(model);
        if (res.ok) {
          toast({ title: `Default model: ${model}`, tone: 'ok', durationMs: 2500, document: doc });
        } else {
          toast({
            title: res.error || `Could not set default model to ${model}`,
            tone: 'danger',
            durationMs: 4000,
            document: doc,
          });
        }
      },
    },
    {
      id: 'models.set_default',
      title: 'Set default model',
      description: 'Persist models.default via /api/settings with full undo support.',
      category: 'Models',
      door: 'two-way',
      capabilities: ['plugin.action:models'],
      expose: { omnibox: false, webmcp: 'direct' },
      run: async (args) => {
        const model = typeof args['model'] === 'string' ? args['model'].trim() : '';
        const reset = args['reset'] === true;
        if (!model && !reset) {
          throw new Error('Model id is required.');
        }
        const res = await applyDefaultModel(model, { reset });
        if (!res.ok) {
          throw new Error(res.error || `Could not set default model to ${model}`);
        }
        return { model, reset };
      },
    },
    {
      id: 'models.refresh',
      title: 'Refresh model quota',
      description: 'Refresh model catalog and live quota telemetry.',
      category: 'Models',
      door: 'two-way',
      capabilities: ['plugin.action:models'],
      expose: { omnibox: false, webmcp: 'direct' },
      run: async () => runModelsRefresh(),
    },
    {
      id: 'workbench.layout.reset',
      title: 'Reset layout',
      description: 'Restore default Chat split ratio, dock order, and floating state.',
      category: 'Workbench',
      door: 'two-way',
      capabilities: [],
      run: () => {
        applyChatLayout(DEFAULT_CHAT_LAYOUT, { label: 'Reset layout' });
        applyingLayoutAttr = true;
        try {
          chatSplit.setAttribute('sizes', '0.64 0.36');
        } finally {
          applyingLayoutAttr = false;
        }
        toast({ title: 'Layout reset', tone: 'neutral', durationMs: 2000, document: doc });
      },
    },
    {
      id: 'workbench.layout.swap',
      title: 'Swap panes',
      description: 'Swap Chat feed and thread pane positions.',
      category: 'Workbench',
      door: 'two-way',
      capabilities: [],
      run: () => {
        const cur = chatLayout.peek();
        applyChatLayout({ ...cur, swapped: !cur.swapped }, { label: 'Swap Chat panes' });
      },
    },
    {
      id: 'workbench.layout.float',
      title: 'Float thread pane',
      description: 'Toggle floating overlay mode for the reply thread pane.',
      category: 'Workbench',
      door: 'two-way',
      capabilities: [],
      run: () => {
        const cur = chatLayout.peek();
        applyChatLayout({ ...cur, floating: !cur.floating, threadCollapsed: false }, { label: 'Toggle floating thread' });
      },
    },
    {
      id: 'workbench.layout.command',
      title: 'Layout command',
      description: 'Run layout action (reset, swap, float).',
      category: 'Workbench',
      door: 'two-way',
      capabilities: [],
      expose: { omnibox: false, webmcp: 'never' },
      run: async (args) => {
        const action = typeof args['action'] === 'string' ? args['action'].trim().toLowerCase() : 'reset';
        if (action === 'swap') await dispatcher.dispatch('workbench.layout.swap', {}, { source: 'omnibox' });
        else if (action === 'float') await dispatcher.dispatch('workbench.layout.float', {}, { source: 'omnibox' });
        else await dispatcher.dispatch('workbench.layout.reset', {}, { source: 'omnibox' });
      },
    },
    {
      id: 'workbench.refresh',
      title: 'Refresh',
      description: 'Refresh the active Workbench surface.',
      category: 'Workbench',
      door: 'two-way',
      capabilities: [],
      run: async () => {
        const cur = params.peek().view;
        if (cur === 'settings') await hydrateSettings();
        else if (cur === 'quota') {
          await runModelsRefresh();
        } else if (!isClientOffline()) {
          await Promise.all([
            hydrateBootstrap(),
            liveSync ? hydrateEdgeSnapshot(lastSeq.peek(), true) : Promise.resolve(),
          ]);
          emitTransportResync?.();
        }
      },
    },
    {
      id: 'workbench.reload',
      title: 'Reload UI',
      description: 'Clear stale caches and reload the latest Impromptu UI.',
      category: 'Workbench',
      door: 'two-way',
      capabilities: [],
      run: async () => {
        await hotReload.manualReload();
      },
    },
    {
      id: 'ui.undo',
      title: 'Undo',
      description: 'Undo the last reversible action.',
      category: 'Workbench',
      door: 'two-way',
      capabilities: [],
      run: async () => { await dispatcher.undoStack.undo(); },
    },
    {
      id: 'ui.redo',
      title: 'Redo',
      description: 'Redo the last undone action.',
      category: 'Workbench',
      door: 'two-way',
      capabilities: [],
      run: async () => { await dispatcher.undoStack.redo(); },
    },
  ];
  for (const spec of coreCommands) {
    dispatcher.registerCommand(null, spec, ac.signal);
  }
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

  // --- Strict 3-shortcut keymap (`{ 'Mod+Shift+f', 'Mod+Shift+p', 'Mod+p' }` ONLY by default) ---
  let bindingAbort: AbortController | null = null;
  let currentKeymap: ResolvedWorkbenchKeymap = resolveWorkbenchKeymap();
  const applyShortcutOverrides = (overrides?: ShortcutOverrides): void => {
    bindingAbort?.abort();
    const bac = new AbortController();
    bindingAbort = bac;
    const resolved = resolveWorkbenchKeymap(overrides);
    currentKeymap = resolved;
    batch(() => {
      focusOmniChord.value = resolved.focusOmniChord;
      focusOmniInputChord.value = resolved.focusOmniInputChord;
      openFeedbackChord.value = resolved.openFeedbackChord;
      userBindings.value = overrides?.bindings ?? Object.freeze({});
    });
    keyEngine.setPreset(resolved.preset);
    keyEngine.setSingleKeyPrefixesEnabled(resolved.needsSingleKeyPrefix);
    keyEngine.register(resolved.registrations, { signal: bac.signal });
  };
  applyShortcutOverrides();

  const activeBindings = (layer: 'builtin' | 'user' | 'all' = 'all'): readonly string[] => {
    if (layer === 'builtin') return currentKeymap.builtinChords;
    if (layer === 'user') return currentKeymap.userChords;
    return currentKeymap.allChords;
  };

  doc.addEventListener('keydown', (ev: KeyboardEvent) => {
    if (ev.key !== 'Escape' || ev.defaultPrevented || ev.metaKey || ev.ctrlKey || ev.altKey) return;
    if (hasOpenOverlay(doc) || getTopFocusLayer(doc) !== 'base') return;
    if (pageSearch.open.peek()) {
      ev.preventDefault();
      pageSearch.close(true);
      return;
    }
    const p = params.peek();
    if (p.view === 'chat' && p.thread) {
      ev.preventDefault();
      closeThread();
    } else if (
      (p.view === 'tasks' && (p.task || p.focus))
      || (p.view === 'agents' && (p.agent || p.human || p.focus))
      || (p.view === 'quota' && (p.focus || p.pool || p.model))
    ) {
      ev.preventDefault();
      goBack();
    }
  }, { signal: ac.signal });

  doc.addEventListener('imp-frame-key', (ev: Event) => {
    const detail = (ev as CustomEvent<{ chord?: string; key?: string }>).detail;
    const chord = detail?.chord ? canonicalizeChord(detail.chord) : null;
    if (chord && chord === focusOmniChord.peek()) {
      omnibox.focus(true);
    } else if (chord && chord === focusOmniInputChord.peek()) {
      focusOmniboxPlain();
    } else if (chord && chord === openFeedbackChord.peek()) {
      void feedback.openDialog();
    } else if (detail?.key === 'Escape' && pageSearch.open.peek()) {
      pageSearch.close(true);
    } else if (detail?.key === 'Escape' && params.peek().view === 'chat' && params.peek().thread) {
      closeThread();
    }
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
      if (rawUrl && classifyWarmAssetUrl(rawUrl, win.location?.origin ?? '', basePath, 'ui')) {
        void iosWarmer?.reportNeedsRewarm('missing_asset');
      }
    }, { capture: true, signal: ac.signal });
    if (isNativeHost) {
      doc.addEventListener('click', (ev: MouseEvent) => {
        if (ev.defaultPrevented || ev.button !== 0) return;
        const anchor = ev.target instanceof Element ? ev.target.closest('a[href]') : null;
        if (!(anchor instanceof HTMLAnchorElement)) return;
        const decision = classifyNativeLinkClick(
          anchor.getAttribute('href') ?? '',
          anchor.getAttribute('target') ?? '',
          anchor.hasAttribute('download'),
          win.location?.origin ?? '',
          basePath,
        );
        if (decision.action === 'allow') return;
        ev.preventDefault();
        if (decision.action === 'open' && ev.isTrusted) {
          void platformAdapter.openExternal(decision.url);
        }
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

  const mountPlaceholder = (host: HTMLElement, title: string, description: string, isDisabled: boolean): void => {
    const wrap = doc.createElement('div');
    wrap.className = 'imp-wb-placeholder';
    const sc = doc.createElement('imp-state-card') as ImpStateCard;
    sc.kind = 'empty';
    sc.title = title;
    sc.description = description;
    if (isDisabled) {
      const btn = doc.createElement('imp-button') as ImpButton;
      btn.size = 'sm';
      btn.variant = 'ghost';
      btn.textContent = 'Open Settings';
      btn.addEventListener('click', () => navigateView('settings', { section: 'plugins', q: '' }));
      sc.append(btn);
    }
    wrap.append(sc);
    host.replaceChildren(wrap);
  };

  const loadOlderSoloPage = async (
    scope: { readonly channel?: string; readonly threadRootId?: string },
    startCursor: WorkbenchFeedCursor | null,
    reqSignal: AbortSignal,
    isCurrent: () => boolean,
  ): Promise<{ readonly cursor: WorkbenchFeedCursor | null; readonly hasMore: boolean } | null> => {
    const fetchOlder = backend.fetchOlderMessages;
    if (!fetchOlder) return { cursor: null, hasMore: false };
    const viewer = viewerUserName.peek() || undefined;
    const known = new Set(feedMessages.peek().map((m) => m.id));
    const collected: FeedMessageItem[] = [];
    let cursor = startCursor;
    let hasMore = true;
    for (let hop = 0; hop < 8; hop++) {
      const page = await fetchOlder({
        ...scope,
        cursor,
        limit: 75,
        ...(viewer ? { viewerUserName: viewer } : {}),
        signal: reqSignal,
      });
      if (reqSignal.aborted || ac.signal.aborted || !isCurrent()) return null;
      let fresh = 0;
      for (const m of page.messages) {
        if (!known.has(m.id)) { known.add(m.id); collected.push(m); fresh += 1; }
      }
      const nextCur = page.hasMore ? page.nextCursor : null;
      const stalled = Boolean(cursor && nextCur && cursor.beforeTs === nextCur.beforeTs && cursor.beforeId === nextCur.beforeId);
      if (!nextCur || stalled) { cursor = null; hasMore = false; break; }
      cursor = nextCur;
      hasMore = true;
      if (fresh > 0) break;
    }
    if (reqSignal.aborted || ac.signal.aborted || !isCurrent()) return null;
    if (collected.length > 0) mergeOlderFeedMessages(collected);
    return { cursor, hasMore };
  };

  const mountFallbackFeed = (host: HTMLElement, sig: AbortSignal): (() => void) => {
    const scroll = doc.createElement('imp-scroll') as ImpScroll;
    scroll.className = 'imp-wb-solo-scroll';
    scroll.pin = 'bottom';
    scroll.loadDir = 'start';
    scroll.onLoadMore = async () => {
      if (sig.aborted || !feedHasMore.peek()) return;
      const myGen = ++feedOlderGen;
      feedOlderAc?.abort();
      const reqAc = new AbortController();
      feedOlderAc = reqAc;
      try {
        const res = await loadOlderSoloPage({ channel: 'main' }, feedOlderCursor, reqAc.signal, () => myGen === feedOlderGen && !sig.aborted);
        if (!res) return;
        feedOlderCursor = res.cursor;
        feedHasMore.value = res.hasMore;
      } catch (err) {
        if (reqAc.signal.aborted || sig.aborted || myGen !== feedOlderGen) return;
        throw err;
      } finally {
        if (feedOlderAc === reqAc) feedOlderAc = null;
      }
    };
    const stream = doc.createElement('div');
    stream.className = 'imp-wb-solo-stream';
    stream.dataset['part'] = 'omni-feed';
    scroll.append(stream);
    host.replaceChildren(scroll);
    fallbackFeedScroll = scroll;
    fallbackFeedAtBottom = true;
    scroll.addEventListener('scroll', () => {
      if (scroll.clientHeight <= 0) return;
      fallbackFeedAtBottom = scroll.scrollHeight - scroll.clientHeight - scroll.scrollTop <= 24;
      if (fallbackFeedAtBottom && params.peek().view === 'chat') {
        syncShellUnread(shellUnread.clearChannel(params.peek().channel));
      }
    }, { passive: true, signal: sig });

    const stop = effect(() => {
      const isSwarmDisabled = disabledPlugins.value.includes('swarm');
      const q = (params.value.view === 'chat' ? params.value.q : '').trim().toLowerCase();
      const roots = feedMessages.value.filter(
        (m) => !m.replyTo && (!q || m.body.toLowerCase().includes(q) || m.author.toLowerCase().includes(q)),
      );
      const pending = pendingReplyItems.value.filter((r) => r.target.kind === 'omni');
      const bootDone = bootstrapSettled.value;
      const moreAvail = feedHasMore.value;
      scroll.hasMore = !isSwarmDisabled && !q && bootDone && moreAvail && Boolean(backend.fetchOlderMessages);

      if (!isSwarmDisabled && roots.length === 0 && pending.length === 0 && !bootDone) {
        untrack(() => { stream.replaceChildren(); });
        return;
      }

      if (isSwarmDisabled || (roots.length === 0 && pending.length === 0)) {
        untrack(() => {
          const wrap = doc.createElement('div');
          wrap.className = 'imp-wb-placeholder';
          const sc = doc.createElement('imp-state-card') as ImpStateCard;
          sc.kind = 'empty';
          sc.title = isSwarmDisabled ? 'Swarm disabled' : (q ? 'No matching messages' : 'Impromptu');
          sc.description = isSwarmDisabled
            ? 'Enable the swarm plugin in Settings to view Chat and active agents.'
            : (q ? 'Clear the filter or try another search.' : 'Send a message below, mention @agent, or type / for commands.');
          if (isSwarmDisabled) {
            sc.dataset['disabledPlugin'] = 'true';
            sc.setAttribute('aria-label', 'Swarm disabled');
          }
          wrap.append(sc);
          stream.replaceChildren(wrap);
        });
        return;
      }

      untrack(() => {
        const prevTop = scroll.scrollTop;
        const atBottom = scroll.scrollHeight - scroll.clientHeight - prevTop <= 24;
        const existingMsgs = new Map<string, HTMLElement>();
        const existingPending = new Map<string, HTMLElement>();
        for (const child of Array.from(stream.children)) {
          const el = child as HTMLElement;
          const mid = el.dataset['messageId'];
          const pid = el.dataset['pendingOp'];
          if (mid) existingMsgs.set(mid, el);
          else if (pid) existingPending.set(pid, el);
        }
        const desired: HTMLElement[] = [];
        for (const msg of roots) {
          let row = existingMsgs.get(msg.id);
          if (row) {
            const authorEl = row.querySelector('.imp-wb-solo-msg-author');
            if (authorEl && authorEl.textContent !== msg.author) authorEl.textContent = msg.author;
            const bodyEl = row.querySelector('.imp-wb-solo-msg-body') as ImpMarkdown | null;
            if (bodyEl) {
              bodyEl.streaming = Boolean(msg.streaming);
              if (bodyEl.src !== msg.body) bodyEl.src = msg.body;
            }
          } else {
            row = doc.createElement('article');
            row.className = 'imp-wb-solo-msg';
            row.dataset['messageId'] = msg.id;
            row.dataset['key'] = msg.id;

            const head = doc.createElement('div');
            head.className = 'imp-wb-solo-msg-head';
            const author = doc.createElement('span');
            author.className = 'imp-wb-solo-msg-author';
            author.textContent = msg.author;

            const replyBtn = doc.createElement('imp-button') as ImpButton;
            replyBtn.size = 'sm';
            replyBtn.variant = 'ghost';
            replyBtn.dataset['replyTo'] = msg.id;
            replyBtn.setAttribute('aria-label', 'Reply in thread');
            replyBtn.textContent = 'Reply';
            replyBtn.addEventListener('click', () => openThread(msg.id, { focusOmnibox: true }));

            head.append(author, replyBtn);
            const body = doc.createElement('imp-markdown') as ImpMarkdown;
            body.className = 'imp-wb-solo-msg-body';
            if (msg.streaming) body.streaming = true;
            body.src = msg.body;
            row.append(head, body);
          }
          desired.push(row);
        }

        const pendingAuthor = viewerUserName.value || 'you';
        for (const rec of pending) {
          const tone = rec.status === 'failed' ? 'danger' : 'neutral';
          const label = rec.status === 'failed' ? 'Failed' : 'Queued';
          let row = existingPending.get(rec.clientOpId);
          if (row) {
            const authorEl = row.querySelector('.imp-wb-solo-msg-author');
            if (authorEl && authorEl.textContent !== pendingAuthor) authorEl.textContent = pendingAuthor;
            const badgeEl = row.querySelector('imp-badge') as ImpBadge | null;
            if (badgeEl) {
              if (badgeEl.tone !== tone) badgeEl.tone = tone;
              if (badgeEl.textContent !== label) badgeEl.textContent = label;
            }
            const bodyEl = row.querySelector('.imp-wb-solo-msg-body') as ImpMarkdown | null;
            if (bodyEl && bodyEl.src !== rec.body) bodyEl.src = rec.body;
          } else {
            row = doc.createElement('article');
            row.className = 'imp-wb-solo-msg';
            row.dataset['pendingOp'] = rec.clientOpId;
            row.dataset['pending'] = 'true';
            const head = doc.createElement('div');
            head.className = 'imp-wb-solo-msg-head';
            const author = doc.createElement('span');
            author.className = 'imp-wb-solo-msg-author';
            author.textContent = pendingAuthor;
            const b = doc.createElement('imp-badge') as ImpBadge;
            b.size = 'sm';
            b.tone = tone;
            b.textContent = label;
            head.append(author, b);
            const body = doc.createElement('imp-markdown') as ImpMarkdown;
            body.className = 'imp-wb-solo-msg-body';
            body.src = rec.body;
            row.append(head, body);
          }
          desired.push(row);
        }

        const keep = new Set(desired);
        for (const child of Array.from(stream.children)) {
          if (!keep.has(child as HTMLElement)) child.remove();
        }
        for (let i = 0; i < desired.length; i++) {
          const want = desired[i]!;
          const cur = stream.children[i];
          if (cur !== want) stream.insertBefore(want, cur ?? null);
        }
        if (!scroll.loadingMore.peek()) {
          if (atBottom && scroll.scrollHeight > scroll.clientHeight) {
            scroll.scrollToBottom();
          } else if (prevTop > 0 && scroll.scrollTop !== prevTop) {
            scroll.scrollToOffset(prevTop);
          }
        }
        if (scroll.clientHeight > 0) {
          fallbackFeedAtBottom = scroll.scrollHeight - scroll.clientHeight - scroll.scrollTop <= 24;
        }
      });
    });
    const cleanup = (): void => {
      stop();
      feedOlderGen += 1;
      feedOlderAc?.abort();
      feedOlderAc = null;
      if (fallbackFeedScroll === scroll) {
        fallbackFeedScroll = null;
        fallbackFeedAtBottom = true;
      }
    };
    sig.addEventListener('abort', cleanup, { once: true });
    return cleanup;
  };

  const mountFallbackThread = (host: HTMLElement, sig: AbortSignal): (() => void) => {
    const wrap = doc.createElement('div');
    wrap.className = 'imp-wb-solo-thread';
    const head = doc.createElement('div');
    head.className = 'imp-wb-solo-thread-head';
    const title = doc.createElement('span');
    title.className = 'imp-wb-solo-thread-title';
    const closeBtn = doc.createElement('imp-button') as ImpButton;
    closeBtn.size = 'sm';
    closeBtn.variant = 'ghost';
    closeBtn.dataset['action'] = 'close-thread';
    closeBtn.setAttribute('aria-label', 'Close thread');
    closeBtn.textContent = '\u00d7';
    closeBtn.addEventListener('click', () => { closeThread(); });
    head.append(title, closeBtn);

    const scroll = doc.createElement('imp-scroll') as ImpScroll;
    scroll.className = 'imp-wb-solo-scroll';
    scroll.pin = 'bottom';
    scroll.loadDir = 'start';
    let activeTid = '';
    let threadCursor: WorkbenchFeedCursor | null = null;
    let threadGen = 0;
    let threadAc: AbortController | null = null;
    const threadExhausted = signal<boolean>(false);
    scroll.onLoadMore = async () => {
      const tid = activeTid;
      if (!tid || sig.aborted || threadExhausted.peek()) return;
      const myGen = ++threadGen;
      threadAc?.abort();
      const reqAc = new AbortController();
      threadAc = reqAc;
      try {
        const res = await loadOlderSoloPage({ threadRootId: tid }, threadCursor, reqAc.signal, () => myGen === threadGen && activeTid === tid && !sig.aborted);
        if (!res) return;
        threadCursor = res.cursor;
        if (!res.hasMore) threadExhausted.value = true;
      } catch (err) {
        if (reqAc.signal.aborted || sig.aborted || myGen !== threadGen || activeTid !== tid) return;
        throw err;
      } finally {
        if (threadAc === reqAc) threadAc = null;
      }
    };
    const list = doc.createElement('div');
    list.className = 'imp-wb-solo-stream';
    scroll.append(list);
    wrap.append(head, scroll);
    host.replaceChildren(wrap);

    const stop = effect(() => {
      const tid = params.value.thread;
      const capped = feedBootstrapCapped.value;
      const exhausted = threadExhausted.value;
      const threadChanged = tid !== activeTid;
      if (threadChanged) {
        activeTid = tid;
        threadCursor = null;
        threadGen += 1;
        threadAc?.abort();
        threadAc = null;
        if (exhausted) threadExhausted.value = false;
      }
      scroll.hasMore = Boolean(tid && capped && !(threadChanged ? false : exhausted) && backend.fetchOlderMessages);
      title.textContent = 'Thread';
      const items = feedMessages.value.filter((m) => m.id === tid || m.replyTo === tid || m.threadId === tid);
      const pending = pendingReplyItems.value.filter((r) => r.target.kind === 'thread' && r.target.threadId === tid);
      untrack(() => {
        const prevTop = scroll.scrollTop;
        const atBottom = scroll.scrollHeight - scroll.clientHeight - prevTop <= 24;
        const existingMsgs = new Map<string, HTMLElement>();
        const existingPending = new Map<string, HTMLElement>();
        for (const child of Array.from(list.children)) {
          const el = child as HTMLElement;
          const mid = el.dataset['messageId'];
          const pid = el.dataset['pendingOp'];
          if (mid) existingMsgs.set(mid, el);
          else if (pid) existingPending.set(pid, el);
        }
        const desired: HTMLElement[] = [];
        for (const m of items) {
          let row = existingMsgs.get(m.id);
          if (row) {
            const bodyEl = row.querySelector('.imp-wb-solo-msg-body') as ImpMarkdown | null;
            if (bodyEl) {
              bodyEl.streaming = Boolean(m.streaming);
              if (bodyEl.src !== m.body) bodyEl.src = m.body;
            }
          } else {
            row = doc.createElement('article');
            row.className = 'imp-wb-solo-msg';
            row.dataset['messageId'] = m.id;
            row.dataset['key'] = m.id;
            const body = doc.createElement('imp-markdown') as ImpMarkdown;
            body.className = 'imp-wb-solo-msg-body';
            if (m.streaming) body.streaming = true;
            body.src = m.body;
            row.append(body);
          }
          desired.push(row);
        }
        for (const rec of pending) {
          let row = existingPending.get(rec.clientOpId);
          if (row) {
            const bodyEl = row.querySelector('.imp-wb-solo-msg-body') as ImpMarkdown | null;
            if (bodyEl && bodyEl.src !== rec.body) bodyEl.src = rec.body;
          } else {
            row = doc.createElement('article');
            row.className = 'imp-wb-solo-msg';
            row.dataset['pendingOp'] = rec.clientOpId;
            row.dataset['pending'] = 'true';
            const body = doc.createElement('imp-markdown') as ImpMarkdown;
            body.className = 'imp-wb-solo-msg-body';
            body.src = rec.body;
            row.append(body);
          }
          desired.push(row);
        }
        const keep = new Set(desired);
        for (const child of Array.from(list.children)) {
          if (!keep.has(child as HTMLElement)) child.remove();
        }
        for (let i = 0; i < desired.length; i++) {
          const want = desired[i]!;
          const cur = list.children[i];
          if (cur !== want) list.insertBefore(want, cur ?? null);
        }
        if (threadChanged) {
          scroll.scrollToBottom();
        } else if (!scroll.loadingMore.peek()) {
          if (atBottom && scroll.scrollHeight > scroll.clientHeight) {
            scroll.scrollToBottom();
          } else if (prevTop > 0 && scroll.scrollTop !== prevTop) {
            scroll.scrollToOffset(prevTop);
          }
        }
      });
    });
    const cleanup = (): void => {
      stop();
      threadGen += 1;
      threadAc?.abort();
      threadAc = null;
    };
    sig.addEventListener('abort', cleanup, { once: true });
    return cleanup;
  };

  interface SlotMountState {
    abort: AbortController;
    cleanup: (() => void) | null;
    customFn: WorkbenchWidgetMount | undefined;
    fallbackKey: string;
  }
  const mountedSlots = new Map<string, SlotMountState>();
  let mountedSettings: MountedWorkbenchSettings | null = null;
  const settingsQuery = computed(() => (params.value.view === 'settings' ? params.value.q : ''));
  const settingsModified = computed(() => params.value.modified === '1' || params.value.modified === 'true');
  const settingsSection = computed(() => params.value.section);

  const unmountSlot = (id: string): void => {
    const prev = mountedSlots.get(id);
    if (!prev) return;
    mountedSlots.delete(id);
    try { prev.cleanup?.(); } catch { /* ignore */ }
    prev.abort.abort();
  };

  const computeFeedbackAllowed = (snap: SettingsSnapshot | null, configEnabled?: boolean): boolean => {
    const pluginEnabled = feedbackPluginEnabled && !disabledPlugins.peek().includes('feedback');
    if (!snap) {
      return resolveFeedbackEnabled(null, {
        pluginEnabled,
        cachedDestination: readCachedFeedbackDestination(),
        ...(configEnabled !== undefined ? { configEnabled } : {}),
      });
    }
    const hasDestination = hasConfiguredFeedbackDestination(snap);
    try {
      if (hasDestination) win?.localStorage?.setItem(FEEDBACK_DESTINATION_STORAGE_KEY, '1');
      else win?.localStorage?.removeItem(FEEDBACK_DESTINATION_STORAGE_KEY);
      win?.localStorage?.removeItem('imp.wb.feedback_script.v1');
    } catch { /* storage unavailable */ }
    return resolveFeedbackEnabled(snap, {
      pluginEnabled,
      ...(configEnabled !== undefined ? { configEnabled } : {}),
    });
  };

  const applySnapshot = (snap: SettingsSnapshot, initialHydrate: boolean, changedPaths?: readonly string[]): void => {
    settingsVersion.value = settingsVersion.peek() + 1;
    let feedbackSynced = false;
    applyLiveSnapshotEffects(snap, {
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
    if (!initialHydrate && changedPaths?.some((p) => p.startsWith('plugins.'))) {
      void refreshAttachmentSources();
      if (options.loadPlugins !== false) {
        void refreshPluginManifest();
      }
    }
    const userNameField = findSettingField(snap, 'ui.user_name');
    const userNameChanged = Boolean(changedPaths?.includes('ui.user_name'));
    if (userNameField && (!viewerFromHeader || userNameChanged)) {
      const eff = typeof userNameField.effectiveValue === 'string'
        ? sanitizeViewerUserName(userNameField.effectiveValue)
        : '';
      const nextUser = eff || initialUserNameMeta;
      if (nextUser !== viewerUserName.peek()) {
        viewerUserName.value = nextUser;
        const curMsgs = feedMessages.peek();
        if (curMsgs.some((m) => genericHumanFeedMessages.has(m))) {
          const nextFallback = resolveViewerAuthorFallback(nextUser);
          feedMessages.value = curMsgs.map((m) => {
            if (!genericHumanFeedMessages.has(m) || m.author === nextFallback) return m;
            const updated: FeedMessageItem = Object.freeze({ ...m, author: nextFallback });
            genericHumanFeedMessages.add(updated);
            return updated;
          });
        }
        doc.querySelector('meta[name="imp-user-name"]')?.setAttribute('content', nextUser);
        const scopedParams = viewFilters.syncPrincipal(params.peek());
        if (scopedParams) applySilentParams(scopedParams);
        else syncMountedWidgetParams(params.peek());
      }
    }
    if (initialHydrate && !hadExplicitView) {
      const defView = findSettingField(snap, 'plugins.workbench.default_view');
      if (
        defView &&
        typeof defView.effectiveValue === 'string' &&
        isWorkbenchViewId(defView.effectiveValue) &&
        defView.effectiveValue !== 'chat'
      ) {
        const initExtra = extractExplicitSearchFilterPatch(defView.effectiveValue, initialSearch);
        navigateView(defView.effectiveValue, initExtra, { history: 'replace' });
      }
    }
  };

  const layoutIndexItems = signal<readonly OmniboxItem[]>([]);
  const registerManifestLayouts = (
    entries: readonly WorkbenchPluginEntry[],
    disabledNames: readonly string[] = [],
  ): void => {
    const disabledSet = new Set(disabledNames);
    const enabledSet = new Set(entries.filter((e) => !disabledSet.has(e.name)).map((e) => e.name));
    const items: OmniboxItem[] = [];
    for (const entry of entries) {
      if (!isFirstPartyPluginEntry(entry)) continue;
      if (entry.omnibox?.enabled !== true) continue;
      if (disabledSet.has(entry.name)) continue;
      for (const l of entry.layouts ?? []) {
        if (l.requiresPlugin && (!enabledSet.has(l.requiresPlugin) || disabledSet.has(l.requiresPlugin))) continue;
        const idLower = l.id.toLowerCase();
        const title = l.title ?? l.id;
        const cmd = l.command ?? (
          idLower === 'default'
            ? 'workbench.layout.reset'
            : idLower === 'guardrails'
              ? 'workbench.view.quota'
              : isWorkbenchViewId(idLower)
                ? `workbench.view.${idLower}`
                : undefined
        );
        if (!cmd) continue;
        const args = l.args ?? (idLower === 'guardrails' ? { tab: 'guardrails' } : undefined);
        items.push({
          id: `layout:${entry.name}:${idLower}`,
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
  if (inlinePluginManifest) {
    if (!viewerUserName.peek() && inlinePluginManifest.userName) {
      const cleanInlineUser = sanitizeViewerUserName(inlinePluginManifest.userName);
      if (cleanInlineUser) viewerUserName.value = cleanInlineUser;
    }
    registerManifestLayouts(inlinePluginManifest.enabled, inlinePluginManifest.disabled);
    disabledPlugins.value = Object.freeze([...inlinePluginManifest.disabled]);
    if (inlinePluginManifest.attachmentSources !== undefined) {
      manifestAttachmentSources.value = Object.freeze([...inlinePluginManifest.attachmentSources]);
    }
    feedbackPluginEnabled = !inlinePluginManifest.disabled.includes('feedback');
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
    query: ({ query }) => buildWorkbenchGoItems({
      activeView: params.peek().view,
      activeSection: params.peek().section,
      query,
      layouts: layoutIndexItems.peek(),
      disabledPlugins: disabledPlugins.peek(),
      sections: settingsSnapshot.peek()?.sections ?? [],
    }),
  };
  extraProviders.value = Object.freeze([layoutOmniboxProvider, goOmniboxProvider, ...extraProviders.peek()]);
  const hasInlineSwarmEntry = Boolean(
    inlinePluginManifest?.enabled.some(
      (e) =>
        e.name === 'swarm'
        && isFirstPartyPluginEntry(e)
        && typeof e.entryUrl === 'string'
        && client.isPluginAssetUrl(e.entryUrl),
    ),
  );
  const hasSwarmPlugin = (): boolean =>
    Boolean(widgetRegistry.peek()['swarm.feed']) || (!pluginsSettled.peek() && hasInlineSwarmEntry);

  const frameBridge: FrameHostBridge = {
    client,
    dispatcher,
    webmcp,
    transport: frameSyncTransport,
    confirm: (intent, sig) =>
      isActionOffline() ? Promise.reject(makeOfflineOneWayError()) : confirmSeal.request(intent, sig),
  };

  let v2WidgetsRef: WidgetRegistry | null = null;
  let frameHostRef: WorkbenchFrameHost | null = null;
  let refreshPluginManifestImpl: () => Promise<void> = async () => {};
  const refreshPluginManifest = (): Promise<void> => refreshPluginManifestImpl();

  let settingsInflight: Promise<SettingsSnapshot | null> | null = null;
  let settingsInflightGen = 0;
  let bootstrapInflight: Promise<void> | null = null;
  let bootstrapInflightGen = 0;
  let bootstrapInflightMessages = false;
  let bootstrapNeedsMessagesRetry = false;
  let bootstrapIncludedMessages = false;

  const cacheSettingsSnapshot = (snap: SettingsSnapshot): void => {
    if (!offlineCache || signedOut) return;
    void offlineCache.putPage({
      key: snapPageKey('settings'),
      scopeKey: 'snap',
      kind: 'snap',
      schemaVersion: knownSchemaVersion,
      payload: redactSettingsForCache(snap) as unknown as JsonValue,
    }).catch(() => false);
  };
  const readCachedSettings = async (): Promise<SettingsSnapshot | null> => {
    if (!offlineCache) return null;
    const hit = await offlineCache.getPage<unknown>(snapPageKey('settings')).catch(() => null);
    if (!hit || !isRecord(hit.payload) || !Array.isArray(hit.payload['sections'])) return null;
    return hit.payload as unknown as SettingsSnapshot;
  };
  const settingsApi: WorkbenchSettingsApi = {
    ...backend.settings,
    async getSettings(): Promise<SettingsSnapshot> {
      if (isClientOffline()) {
        const cached = await readCachedSettings();
        if (cached) return cached;
        throw makeOfflineOneWayError();
      }
      try {
        const snap = await backend.settings.getSettings();
        cacheSettingsSnapshot(snap);
        return snap;
      } catch (err) {
        const cached = await readCachedSettings();
        if (cached) return cached;
        throw err;
      }
    },
    async patchSettings(baseHash, ops) {
      if (isActionOffline()) throw makeOfflineOneWayError();
      return backend.settings.patchSettings(baseHash, ops);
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
            return backend.settings.revokeDevice!(deviceId, sig);
          },
        }
      : {}),
  };

  let settingsHydratedLive = false;
  const hydrateSettings = (): Promise<SettingsSnapshot | null> => {
    if (settingsInflight) return settingsInflight;
    const g = ++settingsInflightGen;
    const run = (async (): Promise<SettingsSnapshot | null> => {
      try {
        if (settingsSnapshot.peek() === null && offlineCache) {
          const cached = await readCachedSettings();
          if (ac.signal.aborted) return null;
          if (cached && settingsSnapshot.peek() === null) {
            settingsSnapshot.value = cached;
            applySnapshot(cached, true);
          }
        }
        if (isClientOffline()) return settingsSnapshot.peek();
        const snap = await backend.settings.getSettings();
        if (ac.signal.aborted) return null;
        settingsHydratedLive = true;
        cacheSettingsSnapshot(snap);
        const first = settingsSnapshot.peek() === null;
        settingsSnapshot.value = snap;
        applySnapshot(snap, first);
        return snap;
      } catch {
        return settingsSnapshot.peek();
      } finally {
        if (settingsInflightGen === g) settingsInflight = null;
      }
    })();
    settingsInflight = run;
    return run;
  };

  const refreshSettingsFromEvent = async (changed: readonly string[]): Promise<void> => {
    if (pendingSettingWrites > 0) return;
    if (changed.length === 0 && settingsInflight) {
      await settingsInflight;
      return;
    }
    try {
      const snap = await backend.settings.getSettings();
      if (ac.signal.aborted || pendingSettingWrites > 0) return;
      cacheSettingsSnapshot(snap);
      settingsSnapshot.value = snap;
      applySnapshot(snap, false, changed);
      void mountedSettings?.refreshRawIfOpen();
      void mountedSettings?.refreshDevices({
        reprobe: changed.length === 0 || changed.includes('ui.device_auth'),
        silent: true,
      });
    } catch {
      // Ignore transient error; keep cached snapshot rendered.
    }
  };

  const hydrateBootstrap = (): Promise<void> => {
    const includeMessages = !hasSwarmPlugin();
    if (bootstrapInflight) {
      if (includeMessages && !bootstrapInflightMessages && !bootstrapIncludedMessages) {
        bootstrapNeedsMessagesRetry = true;
        return bootstrapInflight.then(() =>
          !ac.signal.aborted && !bootstrapIncludedMessages && !hasSwarmPlugin()
            ? hydrateBootstrap()
            : undefined,
        );
      }
      return bootstrapInflight;
    }
    const g = ++bootstrapInflightGen;
    bootstrapInflightMessages = includeMessages;
    bootstrapNeedsMessagesRetry = false;
    const run = (async (): Promise<void> => {
      try {
        const viewer = viewerUserName.peek();
        const data = await backend.fetchBootstrap(
          viewer ? { includeMessages, viewerUserName: viewer } : { includeMessages },
        );
        if (ac.signal.aborted) return;
        if (includeMessages) bootstrapIncludedMessages = true;
        if (data.uiVersion) uiVersion = data.uiVersion;
        const prevSeq = lastSeq.peek();
        if (typeof data.lastSeq === 'number' && data.lastSeq > prevSeq) lastSeq.value = data.lastSeq;
        if (!explicitMentions.peek()) mentionCandidates.value = data.mentions;
        if (data.messages.length > 0 || (includeMessages && typeof data.lastSeq === 'number' && data.lastSeq >= prevSeq)) {
          feedOlderGen += 1;
          feedOlderAc?.abort();
          feedOlderAc = null;
          feedOlderCursor = null;
          const capped = Boolean(data.hasMoreMessages);
          batch(() => {
            feedMessages.value = data.messages;
            feedBootstrapCapped.value = capped;
            feedHasMore.value = capped;
          });
        }
      } catch {
        // Tolerate offline bootstrap cleanly.
      } finally {
        const retryWithMessages =
          bootstrapNeedsMessagesRetry && !ac.signal.aborted && !bootstrapIncludedMessages && !hasSwarmPlugin();
        if (bootstrapInflightGen === g) {
          bootstrapInflight = null;
          bootstrapInflightMessages = false;
          bootstrapNeedsMessagesRetry = false;
        }
        if (retryWithMessages) {
          void hydrateBootstrap();
        } else if (!ac.signal.aborted && !bootstrapSettled.peek()) {
          bootstrapSettled.value = true;
        }
      }
    })();
    bootstrapInflight = run;
    return run;
  };

  const notifyThreadRemoved = (threadId: string): void => {
    const id = threadId.trim();
    if (!id || params.peek().thread !== id) return;
    const savedText = drafts.get(`thread:${id}`).text;
    setParams({ thread: '' }, { history: 'replace' });
    toast({
      title: 'Thread removed \u2014 switched to Chat',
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

  const registerWidget = (widgetId: string, mount: WorkbenchWidgetMount): (() => void) => {
    widgetRegistry.value = Object.freeze({ ...widgetRegistry.peek(), [widgetId]: mount });
    return () => {
      const next = { ...widgetRegistry.peek() };
      if (next[widgetId] === mount) {
        delete next[widgetId];
        widgetRegistry.value = Object.freeze(next);
      }
    };
  };

  const registerChromeSlot = (slot: ChromeSlotContribution): (() => void) => {
    chromeSlots.value = [...chromeSlots.peek().filter((s) => s.id !== slot.id), slot];
    return () => {
      chromeSlots.value = chromeSlots.peek().filter((s) => s !== slot);
    };
  };

  const registerPlugin = (contribution: WorkbenchPluginContribution): (() => void) => {
    const cleanups: (() => void)[] = [];
    if (contribution.widgets) {
      for (const [wid, fn] of Object.entries(contribution.widgets)) {
        cleanups.push(registerWidget(wid, fn));
      }
    }
    if (contribution.chrome) {
      for (const slot of contribution.chrome) {
        cleanups.push(registerChromeSlot(slot));
      }
    }
    if (contribution.commands && contribution.commands.length > 0) {
      const cac = new AbortController();
      for (const spec of contribution.commands) {
        dispatcher.registerCommand(null, spec, cac.signal);
      }
      cleanups.push(() => cac.abort());
    }
    if (contribution.omniboxProviders && contribution.omniboxProviders.length > 0) {
      const added = [...contribution.omniboxProviders];
      extraProviders.value = [...extraProviders.peek(), ...added];
      cleanups.push(() => {
        extraProviders.value = extraProviders.peek().filter((p) => !added.includes(p));
      });
    }
    if (contribution.attachmentSources && contribution.attachmentSources.length > 0) {
      const added: OmniboxAttachmentSource[] = [];
      for (const raw of contribution.attachmentSources) {
        const plugin = (raw.plugin ?? contribution.plugin).trim();
        const id = raw.id.trim();
        const label = raw.label.trim();
        if (!plugin || !id || !label) continue;
        added.push(Object.freeze({ ...raw, plugin, id, label, key: `${plugin}:${id}` }));
      }
      if (added.length > 0) {
        pluginAttachmentSources.value = Object.freeze([...pluginAttachmentSources.peek(), ...added]);
        cleanups.push(() => {
          pluginAttachmentSources.value = Object.freeze(
            pluginAttachmentSources.peek().filter((s) => !added.includes(s)),
          );
        });
      }
    }
    return () => {
      for (const fn of cleanups) fn();
    };
  };

  const readQueuedCount = (track: boolean): number => {
    const sync = track ? state.sync.value : state.sync.peek();
    const vis = sync.visiblePendingCount;
    return typeof vis === 'number' && Number.isFinite(vis)
      ? vis
      : (track ? state.outbox.value : state.outbox.peek())
          .filter((e) => (e.status === 'queued' || e.status === 'inflight') && e.quiet !== true).length;
  };

  if (isNativeHost || hasShellWarm) {
    iosWarmer = createIosShellWarmer<WorkbenchPluginManifest>({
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
        updateAvailableBuildId.value = ver;
      },
      signal: ac.signal,
    });
    stopQueuedCountEffect = effect(() => {
      iosWarmer?.reportQueuedCount(readQueuedCount(true));
    });
    nativeBridge = attachNativePlatformBridge({
      platform: platformAdapter,
      warmer: iosWarmer,
      rootStyle: doc.documentElement?.style ?? null,
      onInsetsApplied: () => {
        shell.measure();
        refreshViewport();
      },
      getQueuedCount: () => readQueuedCount(false),
      isOnline: () => (win?.navigator ? win.navigator.onLine !== false : true),
      ...(nativeRefreshSession ? { refreshSession: nativeRefreshSession } : {}),
      onFlushState: () => {
        omniboxRef?.flushActiveDraft();
        void state.flushCheckpoint().catch(() => undefined);
      },
      onPauseSse: () => {
        sseLive = false;
        storeTransport?.pause();
      },
      onNetworkState: (online) => {
        if (online) {
          if (syncPhase.peek() === 'offline') syncPhase.value = 'reconnecting';
          state.retryNow();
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
        } else {
          storeTransport?.reopen();
        }
      },
      onDrainOutbox: () => {
        for (const entry of state.outbox.peek()) {
          if (entry.status === 'unknown') {
            void state.checkUnknown(entry.clientOpId).catch(() => undefined);
          }
        }
        state.retryNow();
      },
      onResumeWarm: () => {
        void hotReload.checkVersionOnResume();
        if (liveSync && win) iosWarmer?.schedule({ reason: 'resume', forceFetch: true });
      },
      onDeepLink: (patch) => {
        const { view: targetView, ...extra } = patch;
        if (Object.keys(extra).length > 0) {
          setParams(
            {
              ...extra,
              ...(targetView === 'chat' && patch.channel !== undefined && patch.thread === undefined ? { thread: '' } : {}),
              view: targetView,
            },
            { history: 'push' },
          );
        } else {
          navigateView(targetView);
        }
      },
      signal: ac.signal,
    });
  }

  const handle: WorkbenchHandle = {
    client,
    platformAdapter,
    shell,
    params,
    view,
    thread,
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
    frameBridge,
    state,
    bottombar,
    omnibox,
    drafts,
    feedback,
    settingsSnapshot,
    disabledPlugins,
    attachmentSources,
    refreshAttachmentSources,
    refreshPluginManifest,
    setParams,
    navigateView,
    goBack,
    openThread,
    closeThread,
    notifyThreadRemoved,
    registerWidget,
    registerChromeSlot,
    registerPlugin,
    setMentionCandidates: (c) => {
      batch(() => {
        explicitMentions.value = true;
        mentionCandidates.value = [...c];
      });
    },
    activeBindings,
    applyShortcutOverrides,
    setOnline: (online) => {
      forcedOffline = !online;
      if (!online) sseLive = false;
      syncPhase.value = online ? 'live' : 'offline';
      emitTransportStatus?.(online ? 'live' : 'offline');
      if (online) {
        state.retryNow();
      }
    },
    hydrateSettings,
    inspect: () => Object.freeze({
      view: params.peek().view,
      thread: params.peek().thread,
      target: omnibox.target.peek(),
      canGoBack: canGoBack.peek(),
      builtinBindings: activeBindings('builtin'),
      userBindings: userBindings.peek(),
      pendingOutbox: state.outbox.peek().filter((e) => e.status !== 'acked').length,
      pendingRestartKeys: [...pendingRestartKeys.peek()],
      disabledPlugins: [...disabledPlugins.peek()],
      drivables: drivables.enumerate(),
    }),
    offlineCache,
    async signOut(soOpts) {
      if (signedOut) return;
      signedOut = true;
      const wasOffline = isClientOffline();
      const idbFactory = (() => { try { return win?.indexedDB ?? null; } catch { return null; } })();
      await performInstanceSignOut({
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
          clearPersistedAndActiveFilters(!idbStorage);
          handle.destroy();
        },
        logoutFetch: (sig) => client.fetch('/api/auth/logout', { method: 'POST', signal: sig }),
        waitForLogout: !wasOffline,
        ...(hasNativeAuth ? { platformSignOut: () => platformAdapter.auth.signOut() } : {}),
      });
      if (soOpts?.navigate === false) return;
      if (!hasNativeAuth && !wasOffline && win && !options.url) {
        try { win.location.replace(`${basePath}/`); return; } catch { /* fall through */ }
      }
      renderSignedOutScreen();
    },
    destroy() {
      if (ac.signal.aborted) return;
      for (const id of [...mountedSlots.keys()]) unmountSlot(id);
      frameHostRef?.dispose();
      frameHostRef = null;
      mountedSettings = null;
      stopLayoutEffect();
      stopQueuedCountEffect?.();
      stopQueuedCountEffect = null;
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
      if (offlineCache) {
        offlineCache.revokeAllBlobUrls();
        const g = globalThis as Record<symbol, unknown>;
        if (g[OFFLINE_CACHE_SYMBOL] === offlineCache) delete g[OFFLINE_CACHE_SYMBOL];
      }
      state.dispose();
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
      thread: params.peek().thread,
      canGoBack: canGoBack.peek(),
      pendingOutbox: state.outbox.peek().filter((e) => e.status !== 'acked').length,
      pendingRestartCount: pendingRestartCount.peek(),
    }),
  }, { signal: ac.signal });

  let initialSettingsPromise: Promise<SettingsSnapshot | null> | null = null;

  const ensureSlotMounted = (
    widgetId: string,
    host: HTMLElement,
    fallback: (host: HTMLElement, sig: AbortSignal) => void | (() => void),
    fallbackKey = 'default',
  ): void => {
    const customFn = widgetRegistry.peek()[widgetId];
    const effectiveFallbackKey = customFn ? 'custom' : fallbackKey;
    const existing = mountedSlots.get(widgetId);
    if (existing && existing.customFn === customFn && existing.fallbackKey === effectiveFallbackKey) return;
    unmountSlot(widgetId);
    host.replaceChildren();
    const sac = new AbortController();
    let cleanup: (() => void) | null = null;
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
    mountedSlots.set(widgetId, { abort: sac, cleanup, customFn, fallbackKey: effectiveFallbackKey });
  };

  let lastLayoutView = '';
  const stopLayoutEffect = effect(() => {
    const p = params.value;
    const prevLayoutView = lastLayoutView;
    lastLayoutView = p.view;
    const w = viewportWidth.value;
    const mode = viewportMode.value;
    const disabled = disabledPlugins.value;
    const layout = chatLayout.value;
    const reg = widgetRegistry.value;
    const pluginsDone = pluginsSettled.value;

    untrack(() => {
    shell.dataset['view'] = p.view;
    shell.dataset['viewportMode'] = mode;
    if (pluginsDone && shell.dataset['pluginsPending']) {
      if (pluginsPendingTimer !== null) { clearTimeout(pluginsPendingTimer); pluginsPendingTimer = null; }
      delete shell.dataset['pluginsPending'];
    }
    if (bootThreadId && p.thread === bootThreadId) {
      threadPane.dataset['bootThread'] = 'true';
    } else if (bootThreadId) {
      bootThreadId = '';
      delete threadPane.dataset['bootThread'];
    }

    const hasThread = p.thread.length > 0;
    const mobileThread = hasThread && w < MOBILE_BREAKPOINT_PX;
    const drawerThread = hasThread && w >= MOBILE_BREAKPOINT_PX && w < DRAWER_BREAKPOINT_PX;
    const desktopSplit = hasThread && !mobileThread && !drawerThread;
    const feedHidden = p.view !== 'chat' || mobileThread;
    const feedKey = chatFeedKey(p);
    const feedHost = feedSlot.querySelector<FeedScrollHost>('imp-feed');
    if (!lastFeedHidden && (feedHidden || desktopSplit !== lastDesktopSplit)) {
      feedHost?.saveScroll?.();
      if (feedHidden) lastHiddenFeedKey = lastVisibleFeedKey === feedKey ? lastVisibleFeedKey : '';
    } else if (lastFeedHidden && feedHidden && lastHiddenFeedKey !== null && lastHiddenFeedKey !== feedKey) {
      lastHiddenFeedKey = '';
    }

    chatSplit.hidden = p.view !== 'chat';
    tasksSplit.hidden = p.view !== 'tasks';
    flywheelPane.hidden = p.view !== 'flywheel';
    quotaPane.hidden = p.view !== 'quota';
    agentsPane.hidden = p.view !== 'agents';
    settingsPane.hidden = p.view !== 'settings';

    const hasTask = p.task.length > 0;
    const mobileTask = hasTask && w < MOBILE_BREAKPOINT_PX;
    const drawerTask = hasTask && w >= MOBILE_BREAKPOINT_PX && w < DRAWER_BREAKPOINT_PX;
    tasksSplit.dataset['taskHidden'] = hasTask ? 'false' : 'true';
    taskDetailPane.dataset['taskHidden'] = hasTask ? 'false' : 'true';
    taskDetailPane.hidden = !hasTask;
    taskDetailPane.inert = !hasTask;
    tasksSplit.dataset['mobileTask'] = mobileTask ? 'true' : 'false';
    tasksSplit.dataset['drawerTask'] = drawerTask ? 'true' : 'false';
    taskDetailPane.dataset['wbPeeking'] = drawerTask ? 'true' : 'false';
    tasksSplit.setAttribute('collapsed', hasTask ? '' : '1');

    const swapped = desktopSplit && !layout.floating && layout.swapped;
    const floating = desktopSplit && layout.floating;
    const collapsedByUser = desktopSplit && !floating && layout.threadCollapsed;

    if (swapped) {
      if (chatSplit.firstElementChild !== threadPane) chatSplit.insertBefore(threadPane, feedPane);
    } else if (chatSplit.firstElementChild !== feedPane) {
      const swapSnap = feedHost?.saveScroll?.() ?? null;
      chatSplit.insertBefore(feedPane, threadPane);
      if (swapSnap) feedHost?.restoreScroll?.(swapSnap);
    }

    const threadIdx = swapped ? 0 : 1;
    const a = swapped ? Math.round((1 - layout.feedRatio) * 1000) / 1000 : layout.feedRatio;
    const b = Math.round((1 - a) * 1000) / 1000;
    applyingLayoutAttr = true;
    try {
      const hideThread = !hasThread || collapsedByUser;
      chatSplit.dataset['swapped'] = swapped ? 'true' : 'false';
      chatSplit.dataset['floating'] = floating ? 'true' : 'false';
      chatSplit.dataset['threadHidden'] = hasThread ? 'false' : 'true';
      threadPane.dataset['threadHidden'] = hasThread ? 'false' : 'true';
      threadPane.dataset['wbFloating'] = floating ? 'true' : 'false';
      threadPane.hidden = hideThread;
      threadPane.inert = hideThread;
      chatSplit.dataset['mobileThread'] = mobileThread ? 'true' : 'false';
      chatSplit.dataset['drawerThread'] = drawerThread ? 'true' : 'false';
      threadPane.dataset['wbPeeking'] = drawerThread ? 'true' : 'false';
      chatSplit.collapsible = swapped ? [true, false] : [false, true];
      chatSplit.setAttribute('min-px', swapped ? '300 360' : '360 300');
      if (!hideThread) {
        const curSizes = chatSplit.sizes;
        if (curSizes.length !== 2 || curSizes[0] !== a || curSizes[1] !== b) {
          chatSplit.sizes = [a, b];
        }
      } else {
        chatSplit.setAttribute('sizes', `${a} ${b}`);
      }
      chatSplit.setAttribute(
        'collapsed',
        hasThread && !collapsedByUser ? '' : String(threadIdx),
      );
    } finally {
      applyingLayoutAttr = false;
    }
    peekEdgeBtn.hidden = !(p.view === 'chat' && collapsedByUser);
    peekEdgeBtn.dataset['side'] = swapped ? 'start' : 'end';
    if (
      (lastFeedHidden && !feedHidden && (lastHiddenFeedKey === null || lastHiddenFeedKey === feedKey)) ||
      (!lastFeedHidden && !feedHidden && desktopSplit !== lastDesktopSplit && lastVisibleFeedKey === feedKey)
    ) {
      feedHost?.restoreScroll?.();
    }
    lastFeedHidden = feedHidden;
    lastDesktopSplit = !feedHidden && desktopSplit;
    if (!feedHidden) lastVisibleFeedKey = feedKey;

    if (p.view === 'chat') {
      const isSwarmDisabled = disabled.includes('swarm');
      if (reg['swarm.feed'] !== undefined || pluginsDone || isSwarmDisabled) {
        ensureSlotMounted('swarm.feed', feedSlot, mountFallbackFeed);
      } else if (mountedSlots.has('swarm.feed')) {
        unmountSlot('swarm.feed');
        feedSlot.replaceChildren();
      }
      if (hasThread) {
        if (reg['swarm.thread'] !== undefined || pluginsDone || isSwarmDisabled) {
          ensureSlotMounted('swarm.thread', threadSlot, mountFallbackThread);
        } else if (mountedSlots.has('swarm.thread')) {
          unmountSlot('swarm.thread');
          threadSlot.replaceChildren();
        }
      } else {
        unmountSlot('swarm.thread');
        threadSlot.replaceChildren();
      }
    } else if (p.view === 'tasks') {
      const isDisabled = disabled.includes('tasks');
      if (reg['tasks.board'] !== undefined || pluginsDone || isDisabled) {
        ensureSlotMounted('tasks.board', tasksSlot, (h) => {
          mountPlaceholder(
            h,
            isDisabled ? 'Tasks disabled' : 'Tasks',
            isDisabled
              ? 'Enable the tasks plugin in Settings to view active tasks and decision queues.'
              : 'No tasks board widget registered yet.',
            isDisabled,
          );
        }, isDisabled ? 'disabled' : 'enabled');
      } else if (mountedSlots.has('tasks.board')) {
        unmountSlot('tasks.board');
        tasksSlot.replaceChildren();
      }
      if (hasTask) {
        if (reg['tasks.detail'] !== undefined || pluginsDone || isDisabled) {
          ensureSlotMounted('tasks.detail', taskDetailSlot, (h) => {
            mountPlaceholder(
              h,
              isDisabled ? 'Tasks disabled' : 'Task',
              isDisabled
                ? 'Enable the tasks plugin in Settings to inspect task details.'
                : 'No task detail widget registered yet.',
              isDisabled,
            );
          }, isDisabled ? 'disabled' : 'enabled');
        } else if (mountedSlots.has('tasks.detail')) {
          unmountSlot('tasks.detail');
          taskDetailSlot.replaceChildren();
        }
      } else {
        unmountSlot('tasks.detail');
        taskDetailSlot.replaceChildren();
      }
    } else if (p.view === 'flywheel') {
      const isDisabled = disabled.includes('flywheel');
      if (reg['flywheel.dashboard'] !== undefined || pluginsDone || isDisabled) {
        ensureSlotMounted('flywheel.dashboard', flywheelSlot, (h) => {
          mountPlaceholder(
            h,
            isDisabled ? 'Flywheel disabled' : 'Flywheel',
            isDisabled
              ? 'Enable the flywheel plugin in Settings to view queueing pressure and throughput.'
              : 'No flywheel dashboard telemetry loaded yet.',
            isDisabled,
          );
        }, isDisabled ? 'disabled' : 'enabled');
      } else if (mountedSlots.has('flywheel.dashboard')) {
        unmountSlot('flywheel.dashboard');
        flywheelSlot.replaceChildren();
      }
    } else if (p.view === 'quota') {
      const isDisabled = disabled.includes('models');
      if (reg['models.quota'] !== undefined || pluginsDone || isDisabled) {
        ensureSlotMounted('models.quota', quotaSlot, (h) => {
          mountPlaceholder(
            h,
            isDisabled ? 'Models disabled' : 'Quota',
            isDisabled
              ? 'Enable the models plugin in Settings to view model quota and rate limits.'
              : 'No quota telemetry loaded yet.',
            isDisabled,
          );
        }, isDisabled ? 'disabled' : 'enabled');
      } else if (mountedSlots.has('models.quota')) {
        unmountSlot('models.quota');
        quotaSlot.replaceChildren();
      }
    } else if (p.view === 'agents') {
      const isDisabled = disabled.includes('swarm');
      if (reg['swarm.agents'] !== undefined || pluginsDone || isDisabled) {
        ensureSlotMounted('swarm.agents', agentsSlot, (h) => {
          mountPlaceholder(
            h,
            isDisabled ? 'Swarm disabled' : 'Agents',
            isDisabled
              ? 'Enable the swarm plugin in Settings to view active agents.'
              : 'No active agents connected yet.',
            isDisabled,
          );
        }, isDisabled ? 'disabled' : 'enabled');
      } else if (mountedSlots.has('swarm.agents')) {
        unmountSlot('swarm.agents');
        agentsSlot.replaceChildren();
      }
    } else if (p.view === 'settings') {
      if (!mountedSlots.has('workbench.settings')) {
        if (!initialSettingsPromise) {
          initialSettingsPromise = hydrateSettings();
        }
        const sac = new AbortController();
        mountedSettings = mountWorkbenchSettings(settingsSlot, {
          api: settingsApi,
          snapshot: settingsSnapshot,
          query: settingsQuery,
          modifiedOnly: settingsModified,
          section: settingsSection,
          syncPhase,
          drivables,
          initialLoad: initialSettingsPromise,
          offline: settingsOffline,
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
              if (!off && !ac.signal.aborted) {
                emitTransportResync?.();
                if (liveSync) void hydrateEdgeSnapshot(lastSeq.peek(), true);
                void hydrateSettings();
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
              for (const key of Object.keys(drafts.snapshot())) {
                drafts.clear(key);
                omniboxRef?.syncRemoteDraft(key);
              }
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
          setQuery: (q) => { if (params.peek().view === 'settings') setParams({ q }, { history: 'replace' }); },
          setModifiedOnly: (on) => { if (params.peek().view === 'settings') setParams({ modified: on ? '1' : '' }, { history: 'replace' }); },
          setSection: (section) => { if (params.peek().view === 'settings') setParams({ section }, { history: 'replace' }); },
          onSnapshotCommitted: (snap, changedPaths) => {
            cacheSettingsSnapshot(snap);
            applySnapshot(snap, false, changedPaths);
          },
          signal: sac.signal,
        });
        mountedSlots.set('workbench.settings', {
          abort: sac,
          cleanup: () => { mountedSettings = null; },
          customFn: undefined,
          fallbackKey: 'settings',
        });
      } else if (prevLayoutView !== 'settings') {
        void mountedSettings?.refreshOfflineStorage();
      }
    }
    if (p.view !== 'settings') {
      mountedSettings?.closePairingDialog();
    }
    });
  });

  for (const contrib of options.initialPlugins ?? []) {
    registerPlugin(contrib);
  }

  if (!initialSettingsPromise) {
    initialSettingsPromise = hydrateSettings();
  }
  let prevSettingsLive = !settingsOffline.peek() && state.sync.peek().phase === 'live';
  const stopSettingsRehydrate = effect(() => {
    const nowLive = !settingsOffline.value && state.sync.value.phase === 'live';
    const wasLive = prevSettingsLive;
    prevSettingsLive = nowLive;
    if (nowLive && !wasLive && (!settingsHydratedLive || settingsSnapshot.peek() === null)) {
      untrack(() => {
        const pending = settingsInflight;
        if (pending) {
          void pending.then(() => {
            if (!ac.signal.aborted && !settingsOffline.peek() && state.sync.peek().phase === 'live'
              && (!settingsHydratedLive || settingsSnapshot.peek() === null)) {
              void hydrateSettings();
            }
          });
        } else {
          void hydrateSettings();
        }
      });
    }
  });
  ac.signal.addEventListener('abort', stopSettingsRehydrate, { once: true });
  void hydrateBootstrap();

  const ensurePluginStylesLoaded = (entry: WorkbenchPluginEntry): Promise<boolean> =>
    cssRecovery.ensurePluginStyles(entry);

  const rawUiState = state as unknown as UiState;
  const widgetUiState: UiState = liveSync
    ? Object.freeze({
        ...rawUiState,
        edges(nodeId: string, dir: 'out' | 'in' = 'out', kind?: string): ReadonlySignal<readonly EdgeItem[]> {
          const base = state.edges(nodeId, dir, kind);
          const readMerged = (track: boolean): readonly EdgeItem[] => {
            const live = track ? base.value : base.peek();
            if (track) void edgeSnapVersion.value;
            const bucket = dir === 'in'
              ? edgeSnapIn.get(/^(?:human|agent|role|node):/.test(nodeId) ? nodeId : `node:${nodeId}`)
              : edgeSnapOut.get(nodeId);
            if (!bucket || bucket.size === 0) return live;
            const merged = new Map<string, EdgeItem>();
            for (const [k, e] of bucket) {
              if (kind === undefined || e.kind === kind) merged.set(k, e);
            }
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
    const unregisterSlot = registerWidget(kind, (slotHost, ctx) => {
      let mounted: MountedWidget | null = null;
      const paneId = `slot:${kind}`;
      void v2Widgets.mount({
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
        mw.setParams(paramsToJsonObject(params.peek(), mw.kind));
      }).catch((err: unknown) => {
        pushError(`widget ${kind}: ${err instanceof Error ? err.message : String(err)}`);
      });
      return () => {
        activeWidgetHandles.delete(paneId);
        mounted?.unmount();
        mounted = null;
      };
    });
    const cleanup = (): void => {
      unregisterSlot();
      unmountSlot(kind);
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
    getBridge: () => frameBridge,
    isOffline: isClientOffline,
    onFrameChord: (detail, frame) => {
      if (detail.chord === 'Mod+Shift+p') {
        void dispatcher.dispatch('workbench.omnibox.focus', undefined, { source: 'keyboard', target: frame });
      } else if (detail.chord === 'Mod+Shift+f') {
        void dispatcher.dispatch('workbench.feedback.open', undefined, { source: 'keyboard', target: frame });
      } else if (detail.chord === 'Escape') {
        if (params.peek().thread) closeThread();
      }
    },
    onBlockRegistered: (kind, _rec, blockSig) => bindBridgedViewWidget(kind, blockSig),
    onError: (msg) => pushError(msg),
  });
  frameHostRef = frameHost;

  const v2Widgets = createWidgetRegistry({
    state: widgetUiState,
    theme: themeSig,
    dispatcher,
    webmcp,
    frameFactory: frameHost.frameFactory,
    allowFirstParty: true,
    isSurfaceTainted: (el) => drivables.isSurfaceTainted(el),
    onError: (err, paneId, kind) => {
      pushError(`widget ${kind} (${paneId}): ${err instanceof Error ? err.message : String(err)}`);
    },
  });
  v2WidgetsRef = v2Widgets;

  const stopDisabledBlocksSync = effect(() => {
    frameHost.reconcileDisabled(disabledPlugins.value);
  });
  ac.signal.addEventListener('abort', stopDisabledBlocksSync, { once: true });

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
    const prefix = `${path}.`;
    let group: Record<string, unknown> | null = null;
    const putNested = (relPath: string, value: unknown): void => {
      const segs = relPath.split('.').filter(Boolean);
      if (segs.length === 0) return;
      if (!group) group = Object.create(null) as Record<string, unknown>;
      let cur = group;
      for (let i = 0; i < segs.length - 1; i++) {
        const s = segs[i]!;
        if (!isRecord(cur[s])) cur[s] = Object.create(null) as Record<string, unknown>;
        cur = cur[s] as Record<string, unknown>;
      }
      cur[segs[segs.length - 1]!] = value;
    };
    for (const sec of snap.sections) {
      if (sec.enabledField?.path.startsWith(prefix)) {
        putNested(sec.enabledField.path.slice(prefix.length), sec.enabledField.effectiveValue);
      }
      for (const f of sec.fields) {
        if (f.path.startsWith(prefix)) {
          putNested(f.path.slice(prefix.length), f.effectiveValue);
        }
      }
    }
    return group ?? undefined;
  };

  const chromeRegisteredKinds = new Set<string>();
  const pluginHost = Object.freeze({
    signal: ac.signal,
    document: doc,
    view,
    client,
    state: widgetUiState,
    offlineCache: activeOfflineCache,
    settingsVersion,
    routingVersion: settingsVersion,
    quotaVersion,
    catalogVersion,
    getStoreId: () => 'default',
    getSetting: getSettingEffectiveValue,
    getViewerUserName: () => viewerUserName.peek(),
    frameBridge,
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
    registerChromeWidget(descriptor: {
      readonly kind?: string;
      readonly widgetId?: string;
      readonly id?: string;
      readonly slot?: string;
      readonly order?: number;
      readonly icon?: string;
      readonly label?: string;
      readonly ariaLabel?: string;
      readonly viewId?: string;
    }, sig?: AbortSignal): () => void {
      const rawKind = typeof descriptor?.kind === 'string' && descriptor.kind.trim()
        ? descriptor.kind
        : (typeof descriptor?.widgetId === 'string' ? descriptor.widgetId : '');
      const kind = rawKind.trim();
      if (!kind || !kind.includes('.') || sig?.aborted) return () => {};
      chromeRegisteredKinds.add(kind);
      const order = typeof descriptor.order === 'number' && Number.isFinite(descriptor.order)
        ? descriptor.order
        : (v2Widgets.get(kind)?.order ?? 50);
      const pluginName = kind.slice(0, kind.indexOf('.'));
      const rawView = typeof descriptor.viewId === 'string' ? descriptor.viewId.trim().toLowerCase() : '';
      const slotViewId: WorkbenchViewId = isWorkbenchViewId(rawView) ? rawView : 'chat';
      const rawRegion = typeof descriptor.slot === 'string' ? descriptor.slot.trim().toLowerCase() : '';
      const region: ChromeRegion =
        rawRegion === 'bottom-nav' || rawRegion === 'bottom-actions' || rawRegion === 'top-status'
          ? rawRegion
          : (rawRegion === 'topbar.right' || rawRegion === 'chrome' ? 'top-status' : 'bottom-nav');
      const remove = registerChromeSlot({
        id: kind as `${string}.${string}`,
        plugin: pluginName,
        region,
        order,
        icon: (typeof descriptor.icon === 'string' && descriptor.icon.trim())
          || v2Widgets.get(kind)?.manifest.icon
          || 'circle',
        ariaLabel: descriptor.ariaLabel ?? descriptor.label ?? v2Widgets.get(kind)?.manifest.title ?? kind,
        action: { kind: 'view', viewId: slotViewId },
        mountWidget(slotHost: HTMLElement, slotSig: AbortSignal) {
          let mounted: MountedWidget | null = null;
          const paneId = `chrome:${kind}`;
          void v2Widgets.mount({
            kind,
            paneId,
            root: slotHost,
            signal: slotSig,
            params: paramsToJsonObject(params.peek()),
          }).then((mw) => {
            if (slotSig.aborted) {
              mw.unmount();
              return;
            }
            mounted = mw;
            activeWidgetHandles.set(paneId, mw);
          }).catch((err: unknown) => {
            pushError(`chrome ${kind}: ${err instanceof Error ? err.message : String(err)}`);
          });
          return () => {
            activeWidgetHandles.delete(paneId);
            mounted?.unmount();
            mounted = null;
          };
        },
      });
      const onAbort = (): void => remove();
      sig?.addEventListener('abort', onAbort, { once: true });
      return () => {
        sig?.removeEventListener('abort', onAbort);
        remove();
      };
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
      });
    },
    clearDraft(key: string): void {
      const prevAtts = drafts.get(key).attachments;
      drafts.clear(key);
      for (const att of prevAtts) {
        void removeStagedDraftAttachment(state, activeOfflineCache, drafts, key, att.blobId);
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

  const bridgeRegisteredWidgets = (beforeKinds: ReadonlySet<string>): void => {
    const viewRecs: ReturnType<typeof v2Widgets.list>[number][] = [];
    const chromeRecs: ReturnType<typeof v2Widgets.list>[number][] = [];
    for (const rec of v2Widgets.list()) {
      const kind = rec.manifest.kind;
      if (beforeKinds.has(kind)) continue;
      if (
        chromeRegisteredKinds.has(kind)
        || rec.slot === 'bottom-nav'
        || rec.slot === 'top-status'
        || rec.slot === 'topbar.right'
        || rec.slot === 'chrome'
      ) {
        chromeRecs.push(rec);
      } else {
        viewRecs.push(rec);
      }
    }
    for (const rec of viewRecs) {
      bindBridgedViewWidget(rec.manifest.kind);
    }
    for (const rec of chromeRecs) {
      const kind = rec.manifest.kind;
      if (!chromeSlots.peek().some((s) => s.id === kind)) {
        pluginHost.registerChromeWidget(
          { kind, slot: rec.slot, order: rec.order, label: rec.manifest.title },
          ac.signal,
        );
      }
    }
  };

  if (options.loadPlugins !== false) {
    const loadedPlugins = new Set<string>();
    const pluginPriority = (name: string): number => {
      const activeView = params.peek().view;
      if ((activeView === 'chat' || activeView === 'agents') && name === 'swarm') return 0;
      if (activeView === 'tasks' && name === 'tasks') return 0;
      if (activeView === 'flywheel' && name === 'flywheel') return 0;
      if (activeView === 'quota' && name === 'models') return 0;
      return 1;
    };
    const loadAndRegisterEntries = async (
      entries: readonly WorkbenchPluginEntry[],
      disabled: readonly string[] = [],
    ): Promise<{ readonly failedPrimary: boolean; readonly failedSecondary: boolean }> => {
      if (ac.signal.aborted) return { failedPrimary: false, failedSecondary: false };
      const disabledSet = new Set(disabled);
      // Reconcile server-stamped plugin `sha16` records and non-1P Stage-A `blocks[]` (specs/blocks.md §2.6):
      // registers sandboxed blocks with `allowFirstParty: false` and zero main-frame `import()`.
      const blocksReady = frameHost.reconcileManifest(entries, disabled);
      // Workbench's JS is already mounted, so skip re-importing its entryUrl, but always ensure
      // its own stylesheet is present and loaded (covers static-shell boots and dropped SSR CSS).
      const wbEntry = entries.find(
        (e) => e.name === 'workbench' && !disabledSet.has(e.name) && isFirstPartyPluginEntry(e),
      );
      const wbCssReady = wbEntry ? ensurePluginStylesLoaded(wbEntry) : Promise.resolve(true);
      // Strict G1 double-check (`specs/blocks.md` §6.1, `OD-5(A)`): only compiled Ring 1a/1b
      // `first-party` entries with a verified `/plugin-assets/` `entryUrl` may run main-frame `import()`.
      const pending = entries
        .filter(
          (e): e is WorkbenchPluginEntry & { readonly entryUrl: string } =>
            e.name !== 'workbench'
            && !disabledSet.has(e.name)
            && isFirstPartyPluginEntry(e)
            && typeof e.entryUrl === 'string'
            && client.isPluginAssetUrl(e.entryUrl)
            && !loadedPlugins.has(e.name),
        )
        .sort((a, b) => pluginPriority(a.name) - pluginPriority(b.name) || a.name.localeCompare(b.name));
      if (pending.length === 0) {
        await Promise.all([wbCssReady, blocksReady]);
        return { failedPrimary: false, failedSecondary: false };
      }
      for (const entry of pending) loadedPlugins.add(entry.name);
      // Import all enabled 1P plugin modules (and any unlinked stylesheets) in parallel, then commit
      // registrations in one atomic reactive batch so plugins never serialize on network RTTs.
      const [, , settled] = await Promise.all([
        wbCssReady,
        blocksReady,
        Promise.all(
          pending.map(async (entry) => {
            if (!isFirstPartyPluginEntry(entry)) {
              return { entry, mod: null as unknown, err: new Error('refused non-first-party main-frame import') };
            }
            const cssReady = ensurePluginStylesLoaded(entry);
            try {
              const [mod] = await Promise.all([import(entry.entryUrl) as Promise<unknown>, cssReady]);
              return { entry, mod, err: null as unknown };
            } catch (err: unknown) {
              await cssReady;
              return { entry, mod: null as unknown, err };
            }
          }),
        ),
      ]);
      if (ac.signal.aborted) return { failedPrimary: false, failedSecondary: false };
      let failedPrimary = false;
      let failedSecondary = false;
      batch(() => {
        for (const { entry, mod, err } of settled) {
          if (ac.signal.aborted) return;
          if (err !== null) {
            loadedPlugins.delete(entry.name);
            if (pluginPriority(entry.name) === 0) failedPrimary = true;
            else failedSecondary = true;
            pushError(`plugin ${entry.name}: ${err instanceof Error ? err.message : String(err)}`);
            void iosWarmer?.reportNeedsRewarm('missing_asset');
            continue;
          }
          if (!isRecord(mod)) continue;
          try {
            const optedIn = entry.omnibox?.enabled === true;
            if (typeof mod['registerWidgets'] === 'function') {
              const before = new Set(v2Widgets.list().map((r) => r.manifest.kind));
              const scopedHost = Object.freeze({
                ...pluginHost,
                omniboxConfig: entry.omnibox ?? { enabled: false },
                ...(optedIn
                  ? {
                      registerOmniboxProvider(provider: OmniboxProvider, sig?: AbortSignal): () => void {
                        return registerPluginOmniboxProvider(
                          {
                            ...provider,
                            query: (ctx) => (disabledPlugins.peek().includes(entry.name) ? [] : provider.query(ctx)),
                          },
                          sig,
                        );
                      },
                    }
                  : {
                      registerOmniboxProvider: () => () => {},
                      registerCommand(spec: CommandSpec, sig?: AbortSignal): () => void {
                        return pluginHost.registerCommand(
                          { ...spec, expose: { ...spec.expose, omnibox: false } },
                          sig,
                        );
                      },
                    }),
              });
              (mod['registerWidgets'] as (reg: typeof v2Widgets, host: typeof pluginHost) => void)(
                v2Widgets,
                scopedHost,
              );
              bridgeRegisteredWidgets(before);
            }
            if (typeof mod['registerWorkbenchPlugin'] === 'function') {
              const gatedHandle: WorkbenchHandle = optedIn
                ? handle
                : Object.freeze({
                    ...handle,
                    registerPlugin(contrib: WorkbenchPluginContribution): () => void {
                      return registerPlugin({
                        ...contrib,
                        ...(contrib.commands
                          ? {
                              commands: contrib.commands.map((c) => ({
                                ...c,
                                expose: { ...c.expose, omnibox: false },
                              })),
                            }
                          : {}),
                        omniboxProviders: [],
                      });
                    },
                  });
              const cleanup = (mod['registerWorkbenchPlugin'] as (wb: WorkbenchHandle) => unknown)(gatedHandle);
              if (typeof cleanup === 'function') {
                ac.signal.addEventListener('abort', () => { (cleanup as () => void)(); }, { once: true });
              }
            } else if (isRecord(mod['workbenchPlugin'])) {
              const rawContrib = mod['workbenchPlugin'] as unknown as WorkbenchPluginContribution;
              const gatedContrib: WorkbenchPluginContribution = optedIn
                ? rawContrib
                : {
                    ...rawContrib,
                    ...(rawContrib.commands
                      ? {
                          commands: rawContrib.commands.map((c) => ({
                            ...c,
                            expose: { ...c.expose, omnibox: false },
                          })),
                        }
                      : {}),
                    omniboxProviders: [],
                  };
              registerPlugin(gatedContrib);
            }
          } catch (regErr: unknown) {
            pushError(`plugin ${entry.name}: ${regErr instanceof Error ? regErr.message : String(regErr)}`);
          }
        }
      });
      return { failedPrimary, failedSecondary };
    };

    const collectPrecacheAssets = (mf: WorkbenchPluginManifest): string[] => {
      const set = new Set<string>(mf.uiAssets ?? []);
      for (const entry of mf.enabled) {
        const urls = isFirstPartyPluginEntry(entry)
          ? (entry.assetUrls ?? [])
          : filterSandboxedPrecacheUrls(entry, entry.assetUrls, basePath);
        for (const u of urls) set.add(u);
      }
      return [...set];
    };
    const ensureSwAndPrecache = async (seed: WorkbenchPluginManifest | null, forceFetch = false): Promise<void> => {
      if (!liveSync || !win || signedOut || ac.signal.aborted || isHotReload) return;
      if (!swHandle) {
        try {
          swHandle = await registerServiceWorker({
            scriptUrl: `${basePath}/sw.js`,
            scope: `${basePath}/`,
            instanceId,
            origin: win.location?.origin,
            hotReload: isHotReload,
            serviceWorker: win.navigator?.serviceWorker ?? null,
            caches: win.caches ?? null,
            signal: ac.signal,
            onUpdateReady: (ver) => {
              stagedSwVersion = ver;
              updateAvailableBuildId.value = ver;
            },
            onAuthPurged: handleRemotePurge,
          });
        } catch {
          if (isClientOffline()) {
            const verPfx = `${instanceCachePrefix(instanceId)}ver:`;
            const keys = await win.caches?.keys().catch(() => []) ?? [];
            const hit = keys.find((k) => k === `${verPfx}${loadedUiBuildId}`) ?? keys.find((k) => k.startsWith(verPfx));
            if (hit && !ac.signal.aborted) {
              swShellState.value = { phase: 'ready', uiVersion: hit.slice(verPfx.length) };
              return;
            }
          }
          swShellState.value = { phase: 'failed', uiVersion: swShellState.peek().uiVersion, reason: 'error' };
          return;
        }
      }
      if (!swHandle.supported || signedOut || ac.signal.aborted) {
        if (!swHandle.supported) swShellState.value = { phase: 'skipped', uiVersion: null, reason: 'unsupported' };
        return;
      }
      let mf = !forceFetch && seed?.uiAssets?.length ? seed : null;
      if (!mf) {
        if (isClientOffline()) {
          const verPfx = `${instanceCachePrefix(instanceId)}ver:`;
          const keys = await win.caches?.keys().catch(() => []) ?? [];
          const hit = keys.find((k) => k === `${verPfx}${loadedUiBuildId}`) ?? keys.find((k) => k.startsWith(verPfx));
          if (hit && !ac.signal.aborted) {
            swShellState.value = { phase: 'ready', uiVersion: hit.slice(verPfx.length) };
          }
          return;
        }
        const fetched = await backend.fetchPluginManifest();
        if (signedOut || ac.signal.aborted || fetched.ok === false || !fetched.uiAssets?.length) return;
        mf = fetched;
      }
      const ver = mf.uiVersion || loadedUiBuildId;
      const shellUrl = mf.shellUrl || `${basePath}/shell.html`;
      const assets = collectPrecacheAssets(mf);
      if (!assets.length) return;
      const isCurrent = ver === loadedUiBuildId;
      swShellState.value = { phase: 'warming', uiVersion: swShellState.peek().uiVersion };
      const ok = await swHandle.precache(ver, assets, shellUrl, isCurrent);
      if (ok && !signedOut && !ac.signal.aborted) {
        swShellState.value = { phase: 'ready', uiVersion: isCurrent ? ver : (swShellState.peek().uiVersion ?? ver) };
        await persistPluginManifest(mf, isCurrent);
      } else if (!ok && !signedOut && !ac.signal.aborted) {
        swShellState.value = { phase: 'failed', uiVersion: swShellState.peek().uiVersion, reason: 'error' };
      }
    };
    triggerSwPrecache = (forceFetch = false) => ensureSwAndPrecache(null, forceFetch);

    let refreshManifestSeq = 0;
    refreshPluginManifestImpl = async (): Promise<void> => {
      if (ac.signal.aborted || isClientOffline()) return;
      const seq = ++refreshManifestSeq;
      const manifest = await backend.fetchPluginManifest();
      if (ac.signal.aborted || seq !== refreshManifestSeq || manifest.ok === false) return;
      cssRecovery.setManifest(manifest);
      void persistPluginManifest(manifest, true);
      if (manifest.authRequired !== undefined) setAuthRequired(manifest.authRequired);
      registerManifestLayouts(manifest.enabled, manifest.disabled);
      disabledPlugins.value = Object.freeze([...manifest.disabled]);
      if (manifest.attachmentSources !== undefined) {
        manifestAttachmentSources.value = Object.freeze([...manifest.attachmentSources]);
      }
      feedbackPluginEnabled = !manifest.disabled.includes('feedback');
      feedbackEnabled.value = computeFeedbackAllowed(settingsSnapshot.peek());
      await loadAndRegisterEntries(manifest.enabled, manifest.disabled);
    };

    const manifestPromise = inlinePluginManifest
      ? Promise.resolve(inlinePluginManifest)
      : backend.fetchPluginManifest().then(async (mf) => {
          if (mf.ok !== false || !offlineCache) return mf;
          const verCached = loadedUiBuildId
            ? await offlineCache.getPage<unknown>(snapPageKey(`mvp_plugins:${loadedUiBuildId}`)).catch(() => null)
            : null;
          const cached = verCached ?? await offlineCache.getPage<unknown>(snapPageKey('mvp_plugins')).catch(() => null);
          if (!cached || !isRecord(cached.payload)) return mf;
          const parsed = parseWorkbenchPluginManifest(cached.payload, client);
          if (initialBuildMeta && parsed.uiVersion !== initialBuildMeta) return mf;
          if (initialManifestMeta && parsed.assetManifestHash !== initialManifestMeta) return mf;
          return parsed;
        });
    void manifestPromise
      .then(async (manifest) => {
        if (ac.signal.aborted) return;
        // On native iOS, /shell.html is loaded exclusively for cold offline boot (including
        // when Wi-Fi is up and the 3s probe timed out); native ignores `failed` when online.
        const manifestVersionMismatch = isStaticShell && (
          (Boolean(initialBuildMeta) && Boolean(manifest.uiVersion) && manifest.uiVersion !== initialBuildMeta)
          || (Boolean(initialManifestMeta) && Boolean(manifest.assetManifestHash) && manifest.assetManifestHash !== initialManifestMeta)
        );
        if (hasShellWarm && manifestVersionMismatch) {
          await iosWarmer?.reportFailed('version_mismatch', loadedUiBuildId);
          return;
        }
        manifestLoadedForCss = true;
        cssRecovery.setManifest(manifest);
        if (hasShellWarm && !isStaticShell && liveSync) {
          void platformAdapter.offline.getWarmPolicy().then(
            (pol) => {
              void persistPluginManifest(manifest, true, [pol.warmedUiVersion, manifest.uiVersion]);
              if (pol.warmedSchemaVersion !== null && knownSchemaVersion > pol.warmedSchemaVersion) {
                void iosWarmer?.reportSchemaVersion(knownSchemaVersion);
              }
            },
            () => persistPluginManifest(manifest, true),
          );
        } else {
          void persistPluginManifest(manifest, true);
        }
        if (manifest.authRequired !== undefined) setAuthRequired(manifest.authRequired);
        registerManifestLayouts(manifest.enabled, manifest.disabled);
        disabledPlugins.value = Object.freeze([...manifest.disabled]);
        if (manifest.attachmentSources !== undefined) {
          manifestAttachmentSources.value = Object.freeze([...manifest.attachmentSources]);
        } else {
          void refreshAttachmentSources();
        }
        feedbackPluginEnabled = !manifest.disabled.includes('feedback');
        feedbackEnabled.value = computeFeedbackAllowed(settingsSnapshot.peek());
        const loadRes = await loadAndRegisterEntries(manifest.enabled, manifest.disabled);
        if (ac.signal.aborted) return;
        if (manifest.ok !== false && !loadRes.failedPrimary && !loadRes.failedSecondary) {
          state.setActionsSettled(true);
        }
        if (iosWarmer || nativeBridge) {
          await state.ready.catch(() => undefined);
          if (ac.signal.aborted) return;
          if (hasShellWarm && isStaticShell && !bootSession && manifest.ok === false) {
            await iosWarmer?.reportFailed('no_session', loadedUiBuildId);
          } else if (hasShellWarm && manifestVersionMismatch) {
            await iosWarmer?.reportFailed('version_mismatch', loadedUiBuildId);
          } else if (hasShellWarm && isStaticShell && (manifest.ok === false || loadRes.failedPrimary)) {
            await iosWarmer?.reportFailed('missing_asset', loadedUiBuildId);
          } else {
            if (hasShellWarm) {
              await iosWarmer?.reportReady(loadedUiBuildId);
              if (loadRes.failedPrimary || loadRes.failedSecondary) {
                void iosWarmer?.reportNeedsRewarm('missing_asset');
              }
            }
            nativeBridge?.markReady();
          }
        }
        if (liveSync && win && !ac.signal.aborted) {
          const schedule = (): void => {
            void ensureSwAndPrecache(manifest, false);
            iosWarmer?.schedule({
              reason: 'idle',
              manifest,
              hintUiVersion: manifest.uiVersion || loadedUiBuildId,
            });
          };
          const ric = (win as Window & { requestIdleCallback?: (cb: () => void, o?: { timeout: number }) => number }).requestIdleCallback;
          if (typeof ric === 'function') ric.call(win, schedule, { timeout: 2_000 });
          else win.setTimeout(schedule, 250);
        }
      })
      .catch((err: unknown) => {
        if (!ac.signal.aborted) {
          pushError(`plugins: ${err instanceof Error ? err.message : String(err)}`);
          if (hasShellWarm && isStaticShell) {
            void iosWarmer?.reportFailed('boot_error', loadedUiBuildId);
          } else {
            nativeBridge?.markReady();
          }
        }
      })
      .finally(() => {
        if (ac.signal.aborted) return;
        manifestLoadedForCss = true;
        if (!cssRecovery.hasUnloadedCriticalStyles()) releaseCssBootHold();
        if (win && cssRecovery.hasUnloadedStyles()) {
          void cssRecovery.recover({ refreshManifest: true });
        }
        if (!pluginsSettled.peek()) pluginsSettled.value = true;
        if (!widgetRegistry.peek()['swarm.feed'] && !bootstrapIncludedMessages) {
          void hydrateBootstrap();
        }
      });
    if (win && cssRecovery.hasUnloadedStyles()) {
      void cssRecovery.recover();
    }
  } else {
    queueMicrotask(() => {
      if (!ac.signal.aborted) state.setActionsSettled(true);
    });
    if (win && cssRecovery.hasUnloadedStyles()) {
      void cssRecovery.recover();
    }
    if (typeof options.backend?.fetchAttachmentSources === 'function') {
      void refreshAttachmentSources();
    }
    if (iosWarmer || nativeBridge) {
      void state.ready.catch(() => undefined).then(async () => {
        if (ac.signal.aborted) return;
        if (hasShellWarm) await iosWarmer?.reportReady(loadedUiBuildId);
        nativeBridge?.markReady();
      });
    }
  }

  if (approvalsEnabled) {
    void approvals?.refresh();
  }

  if (options.connectEvents !== false && !liveSync) {
    backend.subscribeEvents({
      onOpen: () => {
        if (forcedOffline) return;
        sseLive = true;
        syncPhase.value = 'live';
        emitTransportStatus?.('live');
        state.retryNow();
        triggerStylesheetRecovery(true);
        void approvals?.refresh();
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
        if (evt.kind === 'config.updated' || evt.kind === 'settings.changed' || evt.kind === 'resync') {
          void backend.settings.getSettings().then((snap) => {
            if (ac.signal.aborted || pendingSettingWrites > 0) return;
            settingsSnapshot.value = snap;
            const changed = Array.isArray(evt.payload?.['changed_paths'])
              ? evt.payload['changed_paths'].filter((x): x is string => typeof x === 'string')
              : [];
            applySnapshot(snap, false, changed);
            void mountedSettings?.refreshRawIfOpen();
            void mountedSettings?.refreshDevices({
              reprobe: evt.kind === 'resync' || changed.includes('ui.device_auth'),
              silent: true,
            });
          }).catch(() => { /* ignore transient error */ });
          if (evt.kind === 'resync') {
            void hydrateBootstrap();
            void approvals?.refresh();
          }
          void refreshAttachmentSources();
        } else if (evt.kind === TOOL_ACCESS_REQUESTED_EVENT || evt.kind === TOOL_ACCESS_RESOLVED_EVENT) {
          approvals?.handleEvent(evt.kind, evt.target, evt.payload);
        } else if (
          evt.kind === 'plugin_status' ||
          (typeof evt.kind === 'string' && evt.kind.startsWith('plugin.')) ||
          ((evt.kind === 'table.put' || evt.kind === 'table.patch' || evt.kind === 'table.deleted') &&
            evt.payload?.['table'] === 'plugins')
        ) {
          void refreshAttachmentSources();
        } else if (evt.kind === 'node.put' && isRecord(evt.payload)) {
          const id = typeof evt.payload['id'] === 'string' && evt.payload['id']
            ? evt.payload['id']
            : (typeof evt.target === 'string' ? evt.target : '');
          const tags = Array.isArray(evt.payload['tags'])
            ? evt.payload['tags'].filter((t): t is string => typeof t === 'string')
            : [];
          if (id && isRecord(evt.payload['body'])) {
            const isLive = bootstrapSettled.peek();
            applyNodeToShellSignals(
              {
                id,
                tags,
                body: evt.payload['body'],
                ...(typeof evt.payload['owner'] === 'string' ? { owner: evt.payload['owner'] } : {}),
                ...(typeof evt.payload['version'] === 'number' ? { version: evt.payload['version'] } : {}),
              },
              isLive ? { isLive: true, alreadyExisted: feedMessages.peek().some((m) => m.id === id) } : undefined,
            );
          } else if (
            (!hasSwarmPlugin() && tags.includes('message')) ||
            (!explicitMentions.peek() && tags.includes('actor') && tags.includes('agent'))
          ) {
            void hydrateBootstrap();
          }
          if (id) {
            approvals?.handleNode({
              id,
              tags,
              ...(isRecord(evt.payload['body']) ? { body: evt.payload['body'] } : {}),
            });
          }
        } else if ((evt.kind === 'node.tags_added' || evt.kind === 'node.tags_removed') && isRecord(evt.payload)) {
          const id = typeof evt.payload['id'] === 'string' ? evt.payload['id'] : '';
          const tags = Array.isArray(evt.payload['tags'])
            ? evt.payload['tags'].filter((t): t is string => typeof t === 'string')
            : [];
          if (id && !tags.includes('message')) {
            removeFeedMessage(id);
            if (!tags.includes('post')) syncShellUnread(shellUnread.remove(id));
          }
          const isAgent = tags.includes('actor') && tags.includes('agent');
          if (id && !isAgent && (agentMentionNodeIds.has(id) || id.startsWith('agent:'))) {
            removeAgentMention(id);
          }
          if ((!hasSwarmPlugin() && tags.includes('message')) || (!explicitMentions.peek() && isAgent)) {
            void hydrateBootstrap();
          }
          if (id) approvals?.handleNode({ id, tags });
        } else if (evt.kind === 'node.deleted') {
          const deletedId =
            typeof evt.payload?.['id'] === 'string' && evt.payload['id']
              ? evt.payload['id']
              : (typeof evt.target === 'string' ? evt.target : '');
          if (deletedId) {
            removeFeedMessage(deletedId);
            syncShellUnread(shellUnread.remove(deletedId));
            removeAgentMention(deletedId);
            notifyThreadRemoved(deletedId);
            approvals?.handleNodeDeleted(deletedId);
          }
        }
      },
    }, ac.signal);
  }

  return handle;
}
