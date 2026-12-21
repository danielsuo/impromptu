// workbench.shell — Canonical Workbench shell (`/`, `todo/WORKBENCH.md` §§1–3.4, §6).
import { type CommandSpec, type Dispatcher, createDispatcher, mintClientOpId } from '@imp/core/dispatch';
import { type ConfirmSeal, createConfirmSeal } from '@imp/core/doors';
import { type DrivableRegistry, createDrivableRegistry } from '@imp/core/drivable';
import { getTopFocusLayer, hasOpenOverlay } from '@imp/core/focus';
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
import { type ReadonlySignal, type Signal, batch, computed, effect, signal, untrack } from '@imp/core/reactive';
import {
  type JsonValue,
  type StateController,
  type StateStorage,
  type SyncDeltaOp,
  type SyncTransport,
  type TableQuerySpec,
  type TableRowRecord,
  type TransportReadResult,
  createState,
} from '@imp/core/state';
import { type StoreTransport, createStoreTransport } from '@imp/core/transports/store';
import { type MountedWidget, createWidgetRegistry } from '@imp/core/widgets';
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
import type { FrameHostBridge } from '@imp/components/frame';
import { defineIcon } from '@imp/components/icon';
import { type ImpMarkdown, defineMarkdown } from '@imp/components/markdown';
import { isInHorizontalScroller } from '@imp/components/nav_stack';
import type { OmniboxItem, OmniboxProvider } from '@imp/components/omnibox';
import { type ImpPane, definePane } from '@imp/components/pane';
import { type ImpScroll, defineScroll } from '@imp/components/scroll';
import { type ImpShell, defineShell } from '@imp/components/shell';
import { type ImpSplit, defineSplit } from '@imp/components/split';
import { type ImpStateCard, defineStateCard } from '@imp/components/state_card';
import { toast } from '@imp/components/toast';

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
  AttachmentSourceError,
  type AttachmentSourceItem,
  type AttachmentSourceListResult,
  type CommitReplyOutcome,
  DEFAULT_DRAFT_LIMIT,
  type DraftPersistence,
  type DraftStore,
  MAX_ATTACHMENT_BYTES,
  type MentionCandidate,
  type MessageOutbox,
  type MountedWorkbenchOmnibox,
  type OmniboxAttachment,
  type OmniboxAttachmentSource,
  type OutboxPersistence,
  type SlashAliasSpec,
  type WorkbenchAttachmentSourceContribution,
  type WorkbenchOmniboxTarget,
  createBrowserDraftPersistence,
  createBrowserOutboxPersistence,
  createDraftStore,
  createMessageOutbox,
  formatThreadShortId,
  mergeAttachmentSources,
  mountWorkbenchOmnibox,
  normalizeMentionCandidates,
  parseAttachmentSourceDescriptor,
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
  applyLiveSnapshotEffects,
  findSettingField,
  mountWorkbenchSettings,
} from './settings';
import {
  type BreadcrumbAction,
  type BreadcrumbPopupKind,
  type BreadcrumbSegment,
  type ChromeRegion,
  type ChromeSlotContribution,
  type TopbarViewAction,
  type TopbarViewTabItem,
  type TopbarViewTabs,
  mountWorkbenchTopbar,
} from './topbar';

export type WorkbenchViewId = 'chat' | 'quota' | 'agents' | 'settings';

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
  readonly patch?: Partial<WorkbenchParams>;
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
  readonly tab: string;
  readonly scope: string;
  readonly window: string;
  readonly focus: string;
  readonly agent: string;
  readonly pool: string;
  readonly model: string;
  readonly section: string;
  readonly status: string;
  readonly q: string;
  readonly modified: string;
}

export const WORKBENCH_VIEW_IDS: readonly WorkbenchViewId[] = Object.freeze(['chat', 'quota', 'agents', 'settings']);

export const DEFAULT_WORKBENCH_PARAMS: WorkbenchParams = Object.freeze({
  view: 'chat',
  channel: '',
  thread: '',
  tab: '',
  scope: '',
  window: '24h',
  focus: '',
  agent: '',
  pool: '',
  model: '',
  section: '',
  status: 'all',
  q: '',
  modified: '',
});

/** Strict 2-shortcut built-in keymap (`todo/WORKBENCH.md` §2.5 & §6.2 #2). */
export const DEFAULT_FOCUS_OMNI_CHORD = 'Mod+Shift+p';
export const DEFAULT_OPEN_FEEDBACK_CHORD = 'Mod+Shift+f';
export const BUILTIN_DEFAULT_CHORDS: readonly string[] = Object.freeze([
  DEFAULT_OPEN_FEEDBACK_CHORD,
  DEFAULT_FOCUS_OMNI_CHORD,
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
  readonly entryUrl: string;
  readonly styleUrls?: readonly string[];
  readonly styleBundleUrl?: string;
  readonly omnibox?: WorkbenchPluginOmniboxConfig;
  readonly layouts?: readonly WorkbenchPluginLayoutDecl[];
}

function parseWorkbenchPluginManifest(json: unknown): WorkbenchPluginManifest {
  if (!isRecord(json)) return { enabled: [], disabled: [] };
  const strArr = (v: unknown): readonly string[] | undefined =>
    Array.isArray(v) ? v.filter((x): x is string => typeof x === 'string' && x.trim().length > 0) : undefined;
  const enabled: WorkbenchPluginEntry[] = Array.isArray(json['enabled'])
    ? json['enabled'].filter(isRecord).flatMap((p) => {
        const name = typeof p['name'] === 'string' ? p['name'] : '';
        const entryUrl = typeof p['entryUrl'] === 'string' ? p['entryUrl'] : '';
        if (!name || !entryUrl) return [];
        const styleUrls = Array.isArray(p['styleUrls'])
          ? p['styleUrls'].filter((u): u is string => typeof u === 'string')
          : [];
        const styleBundleUrl =
          typeof p['styleBundleUrl'] === 'string' && p['styleBundleUrl'].startsWith('/plugin-assets/')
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
          entryUrl,
          styleUrls,
          ...(styleBundleUrl ? { styleBundleUrl } : {}),
          ...(omnibox ? { omnibox } : {}),
          ...(layouts?.length ? { layouts } : {}),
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
  return {
    enabled,
    disabled,
    ...(attachmentSources !== undefined ? { attachmentSources } : {}),
    ...(userName ? { userName } : {}),
  };
}

function readInlinePluginManifest(doc: Document): WorkbenchPluginManifest | null {
  const el = doc.getElementById('imp-mvp-plugins');
  if (!el || el.tagName !== 'SCRIPT') return null;
  const raw = el.textContent?.trim() ?? '';
  if (!raw) return null;
  try {
    return parseWorkbenchPluginManifest(JSON.parse(raw) as unknown);
  } catch {
    return null;
  }
}

export interface WorkbenchPluginManifest {
  readonly enabled: readonly WorkbenchPluginEntry[];
  readonly disabled: readonly string[];
  readonly attachmentSources?: readonly OmniboxAttachmentSource[];
  readonly userName?: string;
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
 * With empty overrides, binds strictly `Mod+Shift+f` and `Mod+Shift+p` (`preset: 'minimal'`).
 */
export function resolveWorkbenchKeymap(overrides?: ShortcutOverrides): ResolvedWorkbenchKeymap {
  const preset: KeymapPresetId = overrides?.preset ?? 'minimal';
  const resolveBuiltin = (raw: string | undefined, def: string): string => {
    if (raw === undefined) return def;
    if (raw === '') return '';
    return canonicalizeChord(raw) ?? def;
  };
  let nextOmni = resolveBuiltin(overrides?.focusOmni, DEFAULT_FOCUS_OMNI_CHORD);
  let nextFb = resolveBuiltin(overrides?.openFeedback, DEFAULT_OPEN_FEEDBACK_CHORD);
  const custom: Record<string, string> = Object.create(null) as Record<string, string>;
  for (const [cmd, raw] of Object.entries(overrides?.bindings ?? {})) {
    const trimmed = raw.trim();
    if (cmd === 'workbench.omnibox.focus') {
      nextOmni = trimmed === '' ? '' : (canonicalizeChord(trimmed) ?? nextOmni);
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

  if (nextOmni !== DEFAULT_FOCUS_OMNI_CHORD) {
    regs.push({ chord: DEFAULT_FOCUS_OMNI_CHORD, command: null, layer: 'user' });
    if (nextOmni) pushUserBinding(nextOmni, 'workbench.omnibox.focus');
  } else {
    builtins.push(DEFAULT_FOCUS_OMNI_CHORD);
    regs.push({ chord: DEFAULT_FOCUS_OMNI_CHORD, command: 'workbench.omnibox.focus', layer: 'plugin' });
  }

  if (nextFb !== DEFAULT_OPEN_FEEDBACK_CHORD) {
    regs.push({ chord: DEFAULT_OPEN_FEEDBACK_CHORD, command: null, layer: 'user' });
    if (nextFb) pushUserBinding(nextFb, 'workbench.feedback.open');
  } else {
    builtins.push(DEFAULT_OPEN_FEEDBACK_CHORD);
    regs.push({ chord: DEFAULT_OPEN_FEEDBACK_CHORD, command: 'workbench.feedback.open', layer: 'plugin' });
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
  uploadBlob(file: File): Promise<OmniboxAttachment>;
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
  readonly backend?: Partial<WorkbenchBackend>;
  readonly url?: WorkbenchUrlDriver;
  readonly draftPersistence?: DraftPersistence;
  readonly outboxPersistence?: OutboxPersistence;
  readonly platform?: KeyPlatform;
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
  readonly state: StateController;
  readonly bottombar: MountedWorkbenchBottombar;
  readonly omnibox: MountedWorkbenchOmnibox;
  readonly drafts: DraftStore;
  readonly outbox: MessageOutbox;
  readonly feedback: WorkbenchFeedbackController;
  readonly settingsSnapshot: Signal<SettingsSnapshot | null>;
  readonly disabledPlugins: ReadonlySignal<readonly string[]>;
  readonly attachmentSources: ReadonlySignal<readonly OmniboxAttachmentSource[]>;
  refreshAttachmentSources(): Promise<void>;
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
  hydrateSettings(): Promise<SettingsSnapshot | null>;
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
  return err instanceof TypeError || (err instanceof DOMException && err.name === 'NetworkError');
}

export function isWorkbenchViewId(raw: string): raw is WorkbenchViewId {
  return raw === 'chat' || raw === 'quota' || raw === 'agents' || raw === 'settings';
}

function formatAgentCrumbLabel(raw: string): string {
  const clean = raw.trim().replace(/^@+/, '').replace(/^agent:/i, '').trim().replace(/^@+/, '');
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

/** Validates and normalizes an untrusted `imp-workbench-view-action` `action` payload at the shell boundary. */
export function parseWorkbenchViewAction(raw: unknown): BreadcrumbAction | null {
  if (!isRecord(raw) || typeof raw['onActivate'] !== 'function') return null;
  const rawPopup = raw['hasPopup'];
  const hasPopup: BreadcrumbPopupKind | undefined =
    rawPopup === 'dialog' || rawPopup === 'menu' || rawPopup === 'listbox' ? rawPopup : undefined;
  const expanded = typeof raw['expanded'] === 'boolean' ? raw['expanded'] : undefined;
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
  const onTriggerChange = typeof raw['onTriggerChange'] === 'function'
    ? (raw['onTriggerChange'] as (trigger: HTMLButtonElement | null) => void)
    : undefined;
  return Object.freeze({
    onActivate: raw['onActivate'] as (trigger: HTMLButtonElement) => void,
    ...(hasPopup !== undefined ? { hasPopup } : {}),
    ...(expanded !== undefined ? { expanded } : {}),
    ...(controls !== undefined ? { controls } : {}),
    ...(ariaLabel !== undefined ? { ariaLabel } : {}),
    ...(title !== undefined ? { title } : {}),
    ...(indicator !== undefined ? { indicator } : {}),
    ...(indicatorCount !== undefined ? { indicatorCount } : {}),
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
    && a.controls === b.controls
    && a.ariaLabel === b.ariaLabel
    && a.title === b.title
    && a.indicator === b.indicator
    && a.indicatorCount === b.indicatorCount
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
    segs.map((seg, idx) => ({
      label: seg.label,
      ...(seg.title ? { title: seg.title } : {}),
      ...(seg.meta ? { meta: seg.meta } : {}),
      ...(idx < segs.length - 1 && seg.patch
        ? { onActivate: () => actions.onPatchParams(seg.patch!) }
        : {}),
    }));

  if (p.view === 'agents') {
    const raw = p.agent || p.focus;
    if (!raw) return [makeRoot('Agents')];
    const clean = raw.replace(/^@+/, '').replace(/^agent:/i, '').trim().replace(/^@+/, '') || raw;
    const ov = matchOverride('agents', [raw, clean, `@${clean}`]);
    const tail = ov ?? [{ label: formatAgentCrumbLabel(raw) }];
    return [makeRoot('Agents', () => actions.onPopDetail('agents')), ...mapTail(tail)];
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
      if (!ov) return [makeRoot('Chat')];
      return [
        makeRoot('Chat', () => actions.onPatchParams({ channel: '', thread: '' })),
        ...mapTail(ov),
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
    tab: rawTab || (isGuardrailsAlias ? 'guardrails' : DEFAULT_WORKBENCH_PARAMS.tab),
    scope: (search.get('scope') ?? DEFAULT_WORKBENCH_PARAMS.scope).trim(),
    window: (search.get('window') ?? DEFAULT_WORKBENCH_PARAMS.window).trim() || DEFAULT_WORKBENCH_PARAMS.window,
    focus: (search.get('focus') ?? DEFAULT_WORKBENCH_PARAMS.focus).trim(),
    agent: (search.get('agent') ?? DEFAULT_WORKBENCH_PARAMS.agent).trim(),
    pool: (search.get('pool') ?? DEFAULT_WORKBENCH_PARAMS.pool).trim(),
    model: (search.get('model') ?? DEFAULT_WORKBENCH_PARAMS.model).trim(),
    section: (search.get('section') ?? DEFAULT_WORKBENCH_PARAMS.section).trim(),
    status: (search.get('status') ?? DEFAULT_WORKBENCH_PARAMS.status).trim() || DEFAULT_WORKBENCH_PARAMS.status,
    q: search.get('q') ?? DEFAULT_WORKBENCH_PARAMS.q,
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
  readonly fetchFn?: typeof fetch;
  readonly reload?: (() => void) | null;
  readonly resumeAuth: () => void;
  readonly onReconnecting?: () => void;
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
    const fx = opts.fetchFn ?? globalThis.fetch;
    if (typeof fx !== 'function') return;
    probeInflight = true;
    void (async () => {
      try {
        const r = await fx('/api/auth/status', {
          credentials: 'same-origin',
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
        if (unauthenticated) {
          if (opts.reload && !reloaded) {
            reloaded = true;
            try { opts.reload(); } catch { /* ignore non-navigable harnesses */ }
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

/**
 * Swaps same-origin `<link rel="stylesheet">` tags in `doc.head` in-place with a cache-busting
 * `?v=<cssBuildId>` query parameter, removing the superseded `<link>` after load (or 500ms fallback)
 * so CSS/theme-only hot-reload updates paint with zero FOUC and zero input interruption.
 */
export function swapStylesheetsInPlace(doc: Document, cssBuildId: string): number {
  const token = cssBuildId.trim();
  if (!token || !doc.head) return 0;
  const origin = doc.defaultView?.location?.origin || '';
  const links = Array.from(doc.head.querySelectorAll<HTMLLinkElement>('link[rel="stylesheet"]'));
  let swapped = 0;
  for (const oldLink of links) {
    if (oldLink.dataset['impCssSwapping'] === '1') continue;
    const rawHref = oldLink.getAttribute('href')?.trim();
    if (!rawHref) continue;
    let nextHref: string;
    try {
      const base = origin || 'http://localhost';
      const u = new URL(rawHref, base);
      if (origin && u.origin !== origin) continue;
      u.searchParams.set('v', token);
      nextHref = rawHref.startsWith('http://') || rawHref.startsWith('https://')
        ? u.href
        : `${u.pathname}${u.search}${u.hash}`;
    } catch {
      continue;
    }
    const nextLink = doc.createElement('link');
    nextLink.rel = 'stylesheet';
    nextLink.href = nextHref;
    for (const attr of Array.from(oldLink.attributes)) {
      if (attr.name.startsWith('data-imp-') && attr.name !== 'data-imp-css-swapping') {
        nextLink.setAttribute(attr.name, attr.value);
      }
    }
    oldLink.dataset['impCssSwapping'] = '1';
    let removed = false;
    const cleanup = (): void => {
      if (removed) return;
      removed = true;
      oldLink.remove();
    };
    nextLink.addEventListener('load', cleanup, { once: true });
    nextLink.addEventListener('error', cleanup, { once: true });
    setTimeout(cleanup, 500);
    oldLink.after(nextLink);
    swapped += 1;
  }
  return swapped;
}

const boundedWait = <T>(p: Promise<T>, ms: number, fallback: T): Promise<T> =>
  Promise.race([p.catch(() => fallback), new Promise<T>((r) => setTimeout(() => r(fallback), ms))]);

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
}): Promise<void> {
  const swc = opts.serviceWorker;
  const cs = opts.caches;
  const tasks: Promise<unknown>[] = [];
  if (swc) {
    tasks.push(sendSwClearCaches(swc.controller, 120));
    if (typeof swc.getRegistrations === 'function') {
      tasks.push(
        boundedWait(swc.getRegistrations(), 250, [] as readonly ServiceWorkerRegistration[]).then(
          (regs) =>
            boundedWait(
              Promise.all(
                regs.map((r) => {
                  const updates: Promise<unknown>[] = [r.update().catch(() => undefined)];
                  if (r.active && r.active !== swc.controller) {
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
              .filter((k) => k.startsWith(HOT_RELOAD_SW_CACHE_PREFIX))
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

  if (latched && readStorageKey(opts.storage, AUTO_RELOAD_STORAGE_KEY) === currentBuildId) {
    removeStorageKey(opts.storage, AUTO_RELOAD_STORAGE_KEY);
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
      if (readStorageKey(opts.storage, AUTO_RELOAD_STORAGE_KEY) === currentBuildId) {
        removeStorageKey(opts.storage, AUTO_RELOAD_STORAGE_KEY);
      }
      if (serverPendingBuildId !== null && opts.updateAvailable.peek() === serverPendingBuildId) {
        opts.updateAvailable.value = null;
      }
      serverPendingBuildId = null;
      return 'noop';
    }
    const cssOnly = info?.cssOnly ?? isCssOnlyBuildChange(currentBuildId, serverBuildId);
    if (cssOnly && opts.updateAvailable.peek() === null) {
      opts.swapStylesheets(info?.cssBuildId?.trim() || serverBuildId);
      currentBuildId = serverBuildId;
      return 'css_swapped';
    }
    const lastAuto = readStorageKey(opts.storage, AUTO_RELOAD_STORAGE_KEY);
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
    writeStorageKey(opts.storage, AUTO_RELOAD_STORAGE_KEY, serverBuildId);
    reloading = true;
    opts.flushDraft();
    void opts.performReload();
    return 'reloading';
  };

  const manualReload = async (): Promise<void> => {
    if (reloading) return;
    reloading = true;
    removeStorageKey(opts.storage, AUTO_RELOAD_STORAGE_KEY);
    opts.flushDraft();
    await opts.performReload();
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

function createPassiveSyncTransport(): SyncTransport {
  return {
    connect: () => {},
    read: async () => ({ kind: 'nodes', items: [], totalExact: 0, hasMore: false, nextCursor: null, asOfSeq: 0 }),
    commit: async () => ({ ok: true, headSeq: 0 }),
    probeOp: async () => ({ status: 'unknown' }),
  };
}

function resolveAnnotatorCssUrl(doc: Document, explicit?: string): string {
  if (explicit !== undefined) return explicit;
  const hash = doc.querySelector('meta[name="imp-asset-manifest"]')?.getAttribute('content')?.trim() ?? '';
  return /^[0-9a-f]{16}$/.test(hash) ? `/assets/${hash}/ui/components/canvas_annotator.css` : '';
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
    (typeof body['name'] === 'string' && body['name'])
    || (typeof n['id'] === 'string' ? n['id'] : '');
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
  noteOutbound(clientOpId?: string, messageId?: string): number;
  observe(node: ShellUnreadNodeInput, ctx: {
    readonly activeChannel: string;
    readonly viewerUserName?: string;
    readonly isReadingAtBottom: boolean;
    readonly alreadyExisted?: boolean;
  }): number;
  remove(id: string): number;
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

function matchesUnreadChannel(tags: readonly string[], body: Readonly<Record<string, unknown>>, activeChannel: string): boolean {
  const want = activeChannel.trim().toLowerCase() || 'main';
  let tagCh = '';
  for (const t of tags) {
    if (!t.toLowerCase().startsWith('channel:')) continue;
    const name = t.slice('channel:'.length).trim().toLowerCase();
    if (name.startsWith('imp::')) { tagCh = name; break; }
    if (!tagCh && name) tagCh = name;
  }
  const bodyCh = typeof body['channel'] === 'string' ? body['channel'].trim().toLowerCase() : '';
  const ch = tagCh.startsWith('imp::') ? tagCh : (bodyCh.startsWith('imp::') ? bodyCh : (tagCh || bodyCh));
  return want === 'main' ? !ch.startsWith('imp::') : ch === want;
}

/** Creates a deduplicating, bounded unread message tracker for live SSE arrivals outside a mounted Chat widget. */
export function createShellUnreadTracker(): ShellUnreadTracker {
  const unread = new Set<string>();
  const seen = new Set<string>();
  const ownIds = new Set<string>();
  const ownOps = new Set<string>();
  return {
    get count() { return unread.size; },
    noteOutbound(clientOpId, messageId) {
      if (clientOpId) addBoundedId(ownOps, clientOpId);
      if (messageId) {
        addBoundedId(ownIds, messageId);
        addBoundedId(seen, messageId);
        unread.delete(messageId);
      }
      return unread.size;
    },
    observe(node, ctx) {
      const id = node.id.trim();
      if (!id) return unread.size;
      const isMsg = node.tags.includes('message') || node.tags.includes('post');
      if (node.deleted || !isMsg) {
        unread.delete(id);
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
      if (!matchesUnreadChannel(node.tags, body, ctx.activeChannel)) return unread.size;
      if (ctx.isReadingAtBottom) return unread.size;
      addBoundedId(unread, id);
      return unread.size;
    },
    remove(id) {
      if (id) unread.delete(id);
      return unread.size;
    },
    clear() {
      unread.clear();
      return 0;
    },
    reset() {
      unread.clear();
      seen.clear();
      return 0;
    },
  };
}

export function createHttpWorkbenchBackend(
  fetchImpl: typeof fetch = globalThis.fetch.bind(globalThis),
): WorkbenchBackend {
  const settings: WorkbenchSettingsApi = {
    async getSettings(): Promise<SettingsSnapshot> {
      const res = await fetchImpl('/api/settings', {
        method: 'GET',
        credentials: 'same-origin',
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
        credentials: 'same-origin',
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
        credentials: 'same-origin',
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
          credentials: 'same-origin',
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
        idempotency_key: input.clientOpId,
      };
      if (input.target.kind === 'thread') {
        payload['thread_id'] = input.target.threadId;
      }
      try {
        const res = await fetchImpl('/api/reply', {
          method: 'POST',
          credentials: 'same-origin',
          headers: {
            'content-type': 'application/json',
            'idempotency-key': input.clientOpId,
          },
          body: JSON.stringify(payload),
        });
        const json: unknown = await res.json().catch(() => ({}));
        const obj = isRecord(json) ? json : {};
        if (res.ok) {
          const msgObj = isRecord(obj['message']) ? obj['message'] : {};
          const messageId = typeof msgObj['id'] === 'string' ? msgObj['id'] : input.clientOpId;
          return { ok: true, messageId };
        }
        const message = typeof obj['error'] === 'string' ? obj['error'] : `HTTP ${res.status}`;
        const retryable = res.status === 408 || res.status === 429 || res.status >= 500;
        return { ok: false, retryable, status: res.status, message };
      } catch (err) {
        return {
          ok: false,
          retryable: isNetworkError(err),
          status: 0,
          message: err instanceof Error ? err.message : String(err),
        };
      }
    },
    async uploadBlob(file: File): Promise<OmniboxAttachment> {
      if (file.size > MAX_ATTACHMENT_BYTES) {
        throw new Error(`${file.name} exceeds 2 MiB attachment limit.`);
      }
      const qs = new URLSearchParams({ filename: file.name || 'attachment' });
      const res = await fetchImpl(`/api/blobs?${qs.toString()}`, {
        method: 'POST',
        credentials: 'same-origin',
        headers: { 'content-type': file.type || 'application/octet-stream' },
        body: file,
      });
      const json: unknown = await res.json().catch(() => ({}));
      const obj = isRecord(json) ? json : {};
      if (!res.ok || typeof obj['id'] !== 'string') {
        const msg = typeof obj['error'] === 'string' ? obj['error'] : `Upload failed (${res.status})`;
        throw new Error(msg);
      }
      return Object.freeze({
        blobId: obj['id'],
        name: typeof obj['filename'] === 'string' ? obj['filename'] : (file.name || 'attachment'),
        mime: typeof obj['mime_type'] === 'string' ? obj['mime_type'] : (file.type || 'application/octet-stream'),
        size: typeof obj['size_bytes'] === 'number' ? obj['size_bytes'] : file.size,
      });
    },
    async fetchAttachmentSources(): Promise<readonly OmniboxAttachmentSource[]> {
      const res = await fetchImpl('/api/attachments/sources', {
        method: 'GET',
        credentials: 'same-origin',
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
        credentials: 'same-origin',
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
        credentials: 'same-origin',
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
      if (file.size > MAX_ATTACHMENT_BYTES) {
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
        credentials: 'same-origin',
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
          credentials: 'same-origin',
          headers: {
            'content-type': 'application/json',
            'idempotency-key': req.clientOpId,
          },
          body: JSON.stringify({
            title: req.title,
            body: req.body,
            images: req.images,
            ...(req.context !== null ? { context: req.context } : {}),
          }),
        });
        const json: unknown = await res.json().catch(() => ({}));
        const obj = isRecord(json) ? json : {};
        if (res.ok) {
          const id = typeof obj['id'] === 'string' ? obj['id'] : 'saved';
          const taskId = typeof obj['task_id'] === 'string' ? obj['task_id'] : undefined;
          return { ok: true, id, ...(taskId ? { taskId } : {}) };
        }
        const message = typeof obj['error'] === 'string' ? obj['error'] : `Feedback failed (${res.status})`;
        return { ok: false, retryable: res.status >= 502 && res.status <= 504, message };
      } catch (err) {
        return {
          ok: false,
          retryable: isNetworkError(err),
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
        credentials: 'same-origin',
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
      sp.set('limit', String(Math.max(1, Math.min(100, Math.trunc(req.limit ?? 50)))));
      if (req.cursor) {
        sp.set('before_ts', String(req.cursor.beforeTs));
        sp.set('before_id', req.cursor.beforeId);
      }
      const res = await fetchImpl(`/api/feed?${sp.toString()}`, {
        method: 'GET',
        credentials: 'same-origin',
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
          credentials: 'same-origin',
          headers: { accept: 'application/json' },
        });
        if (!res.ok) return { enabled: [], disabled: [] };
        return parseWorkbenchPluginManifest(await res.json().catch(() => ({})));
      } catch {
        return { enabled: [], disabled: [] };
      }
    },
    async refreshModels(): Promise<ModelsRefreshEnqueueResult> {
      try {
        const res = await fetchImpl('/api/models/refresh', {
          method: 'POST',
          credentials: 'same-origin',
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
      if (typeof EventSource !== 'function' || sig.aborted) return;
      const es = new EventSource('/api/events');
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
      sig.addEventListener('abort', () => es.close(), { once: true });
    },
  };
}

function readInsetKbPx(doc: Document, win: Window | null, el: HTMLElement): number {
  const inline = el.style.getPropertyValue('--imp-inset-kb') || doc.documentElement.style.getPropertyValue('--imp-inset-kb');
  if (inline.trim()) {
    const v = Number.parseFloat(inline);
    if (Number.isFinite(v) && v > 0) return v;
  }
  if (win) {
    const computedVal = win.getComputedStyle(el).getPropertyValue('--imp-inset-kb').trim();
    const parsed = Number.parseFloat(computedVal);
    if (Number.isFinite(parsed) && parsed > 0) return parsed;
    const vv = win.visualViewport;
    if (vv && win.innerWidth < MOBILE_BREAKPOINT_PX) {
      const delta = Math.round(win.innerHeight - vv.height - vv.offsetTop);
      if (delta >= VK_HEIGHT_THRESHOLD_PX) return delta;
    }
  }
  return 0;
}

const CORE_SLASH_ALIASES: readonly SlashAliasSpec[] = [
  { slash: 'chat', title: '/chat', commandId: 'workbench.view.chat', description: 'Switch to Omni-Chat', icon: 'message-circle', requiresPlugin: 'swarm' },
  { slash: 'back', title: '/back', commandId: 'workbench.nav.back', description: 'Navigate back or close thread', icon: 'arrow-left' },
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
  root.dataset['impShell'] = 'mvp';

  const httpBackend = createHttpWorkbenchBackend();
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
  interface NavStackEntry {
    readonly params: WorkbenchParams;
    readonly scrollTop: number;
  }
  const navStack = signal<readonly NavStackEntry[]>([]);
  const hasDetailRoute = (p: WorkbenchParams): boolean =>
    (p.view === 'chat' && p.thread.length > 0)
    || (p.view === 'agents' && (p.agent.length > 0 || p.focus.length > 0))
    || (p.view === 'quota' && (p.focus.length > 0 || p.pool.length > 0 || p.model.length > 0))
    || (p.view === 'settings' && p.section.length > 0);
  const canGoBack = computed<boolean>(
    () => navStack.value.length > 0 || hasDetailRoute(params.value),
  );
  const chipDismissed = signal<boolean>(false);
  const unreadMention = signal<boolean>(false);
  const shellUnread = createShellUnreadTracker();
  const shellUnreadCount = signal<number>(0);
  const pluginChatUnread = signal<number | null>(null);
  const chatUnreadCount = computed<number>(() => (
    disabledPlugins.value.includes('swarm') ? 0 : (pluginChatUnread.value ?? shellUnreadCount.value)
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
  };
  const clearShellUnreadIfReading = (targetView: WorkbenchViewId): void => {
    if (targetView === 'chat' && isFallbackFeedAtBottom()) {
      syncShellUnread(shellUnread.clear());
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
  const userNameMetaEl = doc.querySelector('meta[name="imp-user-name"]');
  const viewerFromHeader = userNameMetaEl?.getAttribute('data-source') === 'header';
  const initialUserNameMeta = sanitizeViewerUserName(userNameMetaEl?.getAttribute('content'));
  const viewerUserName = signal<string>(initialUserNameMeta);
  const initialDisabledMeta = (doc.querySelector('meta[name="imp-disabled-plugins"]')?.getAttribute('content') ?? '')
    .split(',')
    .map((s) => s.trim())
    .filter((s) => s.length > 0);
  const disabledPlugins = signal<readonly string[]>(Object.freeze(initialDisabledMeta));
  let feedbackPluginEnabled = !initialDisabledMeta.includes('feedback');
  if (!feedbackPluginEnabled) feedbackEnabled.value = false;
  const syncPhase = signal<'live' | 'reconnecting' | 'offline'>('live');
  const lastSeq = signal<number>(0);
  const viewportWidth = signal<number>(win?.innerWidth ?? 1440);
  const viewportMode = signal<ViewportTier>(resolveViewportTier(win?.innerWidth ?? 1440));
  const keyboardOpen = signal<boolean>(false);
  const initialBuildMeta = doc.querySelector('meta[name="imp-ui-build-id"]')?.getAttribute('content')?.trim() ?? '';
  const initialManifestMeta = doc.querySelector('meta[name="imp-asset-manifest"]')?.getAttribute('content')?.trim() ?? '';
  const hasExplicitLoadedBuildId = Boolean(options.uiVersion || initialBuildMeta || initialManifestMeta);
  const loadedUiBuildId = options.uiVersion ?? (initialBuildMeta || initialManifestMeta || 'mvp');
  let uiVersion = loadedUiBuildId;
  const updateAvailableBuildId = signal<string | null>(null);
  let feedbackOpenPeek: () => boolean = () => false;
  let omniboxHostEl: HTMLElement | null = null;

  const isUserBusyForReload = (): boolean => {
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

  const hotReload = createHotReloadController({
    loadedBuildId: loadedUiBuildId,
    hasExplicitLoadedId: hasExplicitLoadedBuildId,
    isBusy: isUserBusyForReload,
    flushDraft: () => {
      omniboxRef?.flushActiveDraft();
    },
    swapStylesheets: (cssBuildId) => {
      swapStylesheetsInPlace(doc, cssBuildId);
    },
    performReload: async () => {
      await clearSwCachesAndReload({
        serviceWorker: win?.navigator?.serviceWorker ?? null,
        caches: win?.caches ?? null,
        reload: () => {
          if (win && !options.url) {
            try {
              win.location.reload();
            } catch {
              /* ignore non-navigable harnesses */
            }
          }
        },
      });
    },
    updateAvailable: updateAvailableBuildId,
    storage: (() => {
      try {
        return win?.sessionStorage ?? null;
      } catch {
        return null;
      }
    })(),
    fetchVersion: async () => {
      if (ac.signal.aborted || typeof globalThis.fetch !== 'function') return null;
      const r = await globalThis.fetch('/api/version', {
        credentials: 'same-origin',
        cache: 'no-store',
        signal: ac.signal,
      });
      if (!r.ok) return null;
      const d: unknown = await r.json().catch(() => null);
      if (!isRecord(d)) return null;
      const id =
        (typeof d['ui_build_id'] === 'string' && d['ui_build_id'].trim()) ||
        (typeof d['asset_manifest_hash'] === 'string' && d['asset_manifest_hash'].trim()) ||
        '';
      if (!id) return null;
      const cssId = typeof d['css_build_id'] === 'string' ? d['css_build_id'].trim() : '';
      return cssId ? { uiBuildId: id, cssBuildId: cssId } : { uiBuildId: id };
    },
  });

  observeServiceWorkerUpdates({
    serviceWorker: win?.navigator?.serviceWorker ?? null,
    isCurrentVersion: (ver) =>
      ver === hotReload.loadedBuildId() ||
      (initialBuildMeta.length > 0 && ver === initialBuildMeta) ||
      (initialManifestMeta.length > 0 && ver === initialManifestMeta),
    onUpdateReady: (ver) => {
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
        ...(viewer ? { viewerUserName: viewer } : {}),
        isReadingAtBottom: p.view === 'chat' && isFallbackFeedAtBottom(),
        ...(liveOpts.alreadyExisted !== undefined ? { alreadyExisted: liveOpts.alreadyExisted } : {}),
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
  const themeSig = signal<ResolvedTheme>(getResolvedTheme());
  const stopThemeSub = onThemeChange((next) => {
    themeSig.value = next;
  });

  const liveSync = options.connectEvents !== false && options.backend === undefined;
  let storeTransport: StoreTransport | null = null;
  let emitTransportResync: (() => void) | null = null;
  let emitQuotaTableOps: ((ops: readonly SyncDeltaOp[]) => boolean) | null = null;
  const QUOTA_SYNC_TABLES = Object.freeze(['models', 'quota_buckets', 'quota_samples', 'usage']);
  const USAGE_SYNC_TABLES = Object.freeze(['usage']);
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
        const res = await fetch('/api/read', {
          method: 'POST',
          credentials: 'same-origin',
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

  const createLiveSyncTransport = (): SyncTransport => {
    const workerUrl = resolveSseWorkerUrl();
    const onAuthRequired = createAuthRequiredHandler({
      signal: ac.signal,
      reload: win && !options.url ? () => win.location.reload() : null,
      resumeAuth: () => storeTransport?.resumeAuth(),
      onReconnecting: () => { syncPhase.value = 'reconnecting'; },
    });
    const tr = createStoreTransport({
      signal: ac.signal,
      ...(workerUrl ? { workerUrl } : { useSharedWorker: false }),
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
        clearActiveSuppress = clearSuppress;
        emitTransportResync = resyncThis;
        emitQuotaTableOps = injectOps;
        sig.addEventListener('abort', () => {
          if (clearActiveSuppress === clearSuppress) clearActiveSuppress = null;
          if (emitTransportResync === resyncThis) emitTransportResync = null;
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
            const uidRotated = Boolean(ev.storeUid && edgeStoreUid && ev.storeUid !== edgeStoreUid);
            if (initialHeadSeq === null || uidRotated) initialHeadSeq = ev.headSeq;
            if (uidRotated) {
              resetEdgeSeqWatermark();
              syncShellUnread(shellUnread.reset());
            }
            if (ev.storeUid) edgeStoreUid = ev.storeUid;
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
            batch(() => {
              syncPhase.value = 'live';
              if (ev.headSeq > lastSeq.peek() || uidRotated) lastSeq.value = ev.headSeq;
            });
            outbox.setOffline(false);
            void outbox.flush();
            void feedback.flushQueue();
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
            if (ev.schemaVersion) streamSchema = ev.schemaVersion;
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
            if (!isBootCatchup) {
              void refreshSettingsFromEvent([]);
              void hydrateBootstrap();
              void refreshAttachmentSources();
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
          } else if (ev.kind === 'status') {
            if (ev.state !== 'live') {
              bootHelloState = 'done';
              bootHelloSchemaSync = false;
              helloTriggeredSync = null;
            }
            if (ev.state === 'offline') {
              syncPhase.value = 'offline';
            } else if (ev.state === 'live') {
              syncPhase.value = 'live';
            } else {
              syncPhase.value = win?.navigator && win.navigator.onLine === false ? 'offline' : 'reconnecting';
            }
          } else if (ev.kind === 'delta') {
            if (suppressUntilResync) return;
            bootHelloState = 'done';
            bootHelloSchemaSync = false;
            helloTriggeredSync = null;
            if (ev.lastSeq > streamSeq) streamSeq = ev.lastSeq;
            if (ev.lastSeq > latestMeta.headSeq) latestMeta = { ...latestMeta, headSeq: ev.lastSeq };
            if (ev.lastSeq > lastSeq.peek()) lastSeq.value = ev.lastSeq;
            if (syncPhase.peek() !== 'live') syncPhase.value = 'live';
            let edgeTouched = false;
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
              } else if (op.kind === 'set_tags') {
                if (!op.tags.includes('message')) {
                  removeFeedMessage(op.id);
                  if (!op.tags.includes('post')) syncShellUnread(shellUnread.remove(op.id));
                }
                const isAgent = op.tags.includes('actor') && op.tags.includes('agent');
                if (!isAgent && (agentMentionNodeIds.has(op.id) || op.id.startsWith('agent:'))) {
                  removeAgentMention(op.id);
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
              } else if (op.kind === 'delete_node') {
                const nid = op.id;
                if (edgeFetchInflight > 0) edgeInflightOps.push(() => { delSnapEdge(nid); });
                if (delSnapEdge(nid)) edgeTouched = true;
                removeFeedMessage(nid);
                syncShellUnread(shellUnread.remove(nid));
                removeAgentMention(nid);
                notifyThreadRemoved(nid);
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
              } else if (
                (op.kind === 'emit_event' && op.eventKind.startsWith('plugin.')) ||
                (op.kind === 'table_put' && op.row.table === 'plugins') ||
                ((op.kind === 'table_patch' || op.kind === 'table_delete') && op.table === 'plugins')
              ) {
                void refreshAttachmentSources();
              } else if (
                op.kind === 'emit_event' &&
                (op.eventKind === 'quota.updated' ||
                  op.eventKind === 'usage.synced' ||
                  op.eventKind === 'quota.refresh.started' ||
                  op.eventKind === 'quota.refresh.failed')
              ) {
                handleQuotaSyncEvent(op.eventKind, ev.lastSeq, op.payload);
              }
            }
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

  const stateLocalStorage = (() => {
    if (!liveSync || !win) return null;
    try {
      return win.localStorage ? createWorkbenchLocalStateStorage(win.localStorage) : null;
    } catch {
      return null;
    }
  })();

  const state = createState({
    storeId: 'default',
    transport: liveSync ? createLiveSyncTransport() : createPassiveSyncTransport(),
    ...(stateLocalStorage ? { storage: stateLocalStorage, checkpointDebounceMs: 60_000 } : {}),
  });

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
    return table === 'quota_samples' || table === 'usage'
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
      if (ac.signal.aborted || syncPhase.peek() !== 'live') return;
      if (doc.visibilityState === 'hidden') return;
      lastBgPollMs = Date.now();
      void refreshQuotaTables(QUOTA_SYNC_TABLES);
    };
    const bgTimer = win.setInterval(runBgPoll, QUOTA_BG_POLL_MS);
    ac.signal.addEventListener('abort', () => win.clearInterval(bgTimer), { once: true });
    doc.addEventListener(
      'visibilitychange',
      () => {
        if (doc.visibilityState === 'visible') {
          void hotReload.checkVersionOnResume();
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
    } else if (kind === 'usage.synced') {
      void refreshQuotaTables(USAGE_SYNC_TABLES);
    }
    onQuotaRefreshEvent?.(kind, seq, payload, syncRead);
  }

  function runModelsRefresh(): Promise<ModelsRefreshCommandResult> {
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
    isOffline: () => syncPhase.peek() === 'offline',
  });
  const drivables = createDrivableRegistry(dispatcher);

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

  const paramsToJsonObject = (p: WorkbenchParams): JsonObject => {
    const out: Record<string, string> = { view: p.view, channel: p.channel, thread: p.thread };
    for (const key of [
      'tab', 'scope', 'window', 'focus', 'agent', 'pool', 'model', 'section', 'status', 'q', 'modified',
    ] as const) {
      const val = p[key];
      if (val) out[key] = val;
    }
    const viewer = viewerUserName.peek();
    if (viewer) out['selfId'] = viewer;
    return out;
  };

  const activeWidgetHandles = new Map<string, MountedWidget>();
  const syncMountedWidgetParams = (p: WorkbenchParams): void => {
    const json = paramsToJsonObject(p);
    for (const mw of activeWidgetHandles.values()) {
      try {
        mw.setParams(json);
      } catch (err) {
        pushError(`widget ${mw.kind} params: ${err instanceof Error ? err.message : String(err)}`);
      }
    }
  };

  const sameParams = (a: WorkbenchParams, b: WorkbenchParams): boolean =>
    (Object.keys(DEFAULT_WORKBENCH_PARAMS) as Array<keyof WorkbenchParams>).every((k) => a[k] === b[k]);

  const findViewScrollContainer = (p: WorkbenchParams): HTMLElement | null => {
    if (p.view === 'chat') {
      const host = p.thread ? root.querySelector('#pane-thread') : root.querySelector('#pane-feed');
      return host?.querySelector<HTMLElement>('imp-virtual-list, .imp-wb-solo-scroll, imp-scroll, [data-part="scroll"]') ?? null;
    }
    if (p.view === 'agents') {
      const host = root.querySelector('#agents');
      if (p.agent || p.focus) {
        return host?.querySelector<HTMLElement>('.swarm-agent-detail') ?? null;
      }
      return host?.querySelector<HTMLElement>(
        '.swarm-agents-list:not([hidden]), .swarm-agents-table:not([hidden]), imp-virtual-list:not([hidden]), imp-scroll:not([hidden])',
      ) ?? null;
    }
    if (p.view === 'quota') {
      return root.querySelector<HTMLElement>('#quota imp-models-quota-view');
    }
    if (p.view === 'settings') {
      return root.querySelector<HTMLElement>('#settings .imp-wb-settings');
    }
    return null;
  };

  const restoreScrollTop = (p: WorkbenchParams, scrollTop: number): void => {
    const apply = (): void => {
      const sc = findViewScrollContainer(p);
      if (sc && sc.scrollTop !== scrollTop) {
        sc.scrollTop = scrollTop;
      }
    };
    queueMicrotask(apply);
    if (win && typeof win.requestAnimationFrame === 'function') {
      win.requestAnimationFrame(apply);
    }
  };

  const setParams = (patch: Partial<WorkbenchParams>, opts?: { readonly history?: 'push' | 'replace' }): void => {
    const prev = params.peek();
    const rawNextChannel = patch.channel !== undefined ? patch.channel.trim() : prev.channel;
    const next: WorkbenchParams = Object.freeze({
      view: patch.view !== undefined && isWorkbenchViewId(patch.view) ? patch.view : prev.view,
      channel: rawNextChannel.toLowerCase() === 'main' ? '' : rawNextChannel,
      thread: patch.thread !== undefined ? patch.thread.trim() : prev.thread,
      tab: patch.tab !== undefined ? (patch.tab.trim() || DEFAULT_WORKBENCH_PARAMS.tab) : prev.tab,
      scope: patch.scope !== undefined ? patch.scope.trim() : prev.scope,
      window: patch.window !== undefined ? (patch.window.trim() || DEFAULT_WORKBENCH_PARAMS.window) : prev.window,
      focus: patch.focus !== undefined ? patch.focus.trim() : prev.focus,
      agent: patch.agent !== undefined ? patch.agent.trim() : prev.agent,
      pool: patch.pool !== undefined ? patch.pool.trim() : prev.pool,
      model: patch.model !== undefined ? patch.model.trim() : prev.model,
      section: patch.section !== undefined ? patch.section.trim() : prev.section,
      status: patch.status !== undefined ? (patch.status.trim() || DEFAULT_WORKBENCH_PARAMS.status) : prev.status,
      q: patch.q !== undefined ? patch.q : prev.q,
      modified: patch.modified !== undefined ? patch.modified.trim() : prev.modified,
    });
    if (sameParams(prev, next)) {
      if (patch.thread !== undefined && next.thread) chipDismissed.value = false;
      return;
    }
    const mode = opts?.history ?? 'push';
    const prevScrollTop = findViewScrollContainer(prev)?.scrollTop ?? 0;
    if (next.view !== prev.view) {
      omniboxRef?.element.closeModal();
    }
    if (next.thread !== prev.thread || next.view !== prev.view) {
      omniboxRef?.flushActiveDraft();
    }
    batch(() => {
      if (mode === 'push') {
        navStack.value = [...navStack.peek().slice(-47), Object.freeze({ params: prev, scrollTop: prevScrollTop })];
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
    });
    keyEngine.setContext('view.id', next.view);
    urlDriver.write(serializeWorkbenchParams(urlDriver.read(), next), mode);
    syncMountedWidgetParams(next);
  };

  const navigateView = (
    nextView: WorkbenchViewId,
    extra?: Partial<WorkbenchParams>,
    opts?: { readonly history?: 'push' | 'replace' },
  ): void => {
    const prev = params.peek();
    const resetTransient: Partial<WorkbenchParams> = nextView !== prev.view || !extra
      ? {
          ...(nextView === 'chat' && prev.view === 'chat' && !extra ? { thread: '' } : {}),
          tab: DEFAULT_WORKBENCH_PARAMS.tab,
          scope: DEFAULT_WORKBENCH_PARAMS.scope,
          window: DEFAULT_WORKBENCH_PARAMS.window,
          focus: DEFAULT_WORKBENCH_PARAMS.focus,
          agent: DEFAULT_WORKBENCH_PARAMS.agent,
          pool: DEFAULT_WORKBENCH_PARAMS.pool,
          model: DEFAULT_WORKBENCH_PARAMS.model,
          section: DEFAULT_WORKBENCH_PARAMS.section,
          status: DEFAULT_WORKBENCH_PARAMS.status,
          q: DEFAULT_WORKBENCH_PARAMS.q,
          modified: DEFAULT_WORKBENCH_PARAMS.modified,
        }
      : {};
    setParams({ ...resetTransient, ...extra, view: nextView }, { history: opts?.history ?? 'push' });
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
      queueMicrotask(() => { omnibox.element.closeModal(); omnibox.focus(false); });
    }
  };

  const closeThread = (): boolean => {
    const cur = params.peek();
    if (!cur.thread) return false;
    const closingId = cur.thread;
    omnibox.flushActiveDraft();
    const stack = navStack.peek();
    const top = stack[stack.length - 1];
    let restoreScroll: number | null = null;
    batch(() => {
      chipDismissed.value = false;
      if (top && top.params.view === cur.view && top.params.thread === '') {
        navStack.value = stack.slice(0, -1);
        restoreScroll = top.scrollTop;
      }
      params.value = Object.freeze({ ...cur, thread: '' });
    });
    const next = params.peek();
    urlDriver.write(serializeWorkbenchParams(urlDriver.read(), next), 'push');
    syncMountedWidgetParams(next);
    if (restoreScroll !== null) {
      restoreScrollTop(next, restoreScroll);
    }
    const origin = threadOriginButtons.get(closingId);
    threadOriginButtons.delete(closingId);
    if (origin && origin.isConnected) {
      queueMicrotask(() => origin.focus({ preventScroll: true }));
    }
    return true;
  };

  const goBack = (): boolean => {
    const stack = navStack.peek();
    const cur = params.peek();
    if (stack.length > 0) {
      const prevEntry = stack[stack.length - 1]!;
      const prev = prevEntry.params;
      omnibox.flushActiveDraft();
      const closingThread = cur.thread && !prev.thread ? cur.thread : '';
      batch(() => {
        navStack.value = stack.slice(0, -1);
        if (prev.thread !== cur.thread) chipDismissed.value = false;
        params.value = prev;
        if (prev.view === 'chat') {
          unreadMention.value = false;
          clearShellUnreadIfReading('chat');
        }
      });
      keyEngine.setContext('view.id', prev.view);
      urlDriver.write(serializeWorkbenchParams(urlDriver.read(), prev), 'push');
      syncMountedWidgetParams(prev);
      restoreScrollTop(prev, prevEntry.scrollTop);
      if (closingThread) {
        const origin = threadOriginButtons.get(closingThread);
        threadOriginButtons.delete(closingThread);
        if (origin && origin.isConnected) queueMicrotask(() => origin.focus({ preventScroll: true }));
      }
      return true;
    }
    if (cur.view === 'chat' && cur.thread) {
      return closeThread();
    }
    if (cur.view === 'agents' && (cur.agent || cur.focus)) {
      const next = Object.freeze({ ...cur, agent: '', focus: '' });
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
    if (targetView === 'agents') {
      setParams({ agent: '', focus: '' }, { history: 'push' });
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
    batch(() => {
      const stack = navStack.peek();
      if (stack.length > 0) navStack.value = stack.slice(0, -1);
      if (parsed.thread !== prev.thread) chipDismissed.value = false;
      params.value = parsed;
      if (parsed.view === 'chat') {
        unreadMention.value = false;
        clearShellUnreadIfReading('chat');
      }
    });
    keyEngine.setContext('view.id', parsed.view);
    syncMountedWidgetParams(parsed);
  }, ac.signal);

  let omniboxRef: MountedWorkbenchOmnibox | null = null;
  const drafts = createDraftStore(options.draftPersistence ?? createBrowserDraftPersistence(), {
    limit: DEFAULT_DRAFT_LIMIT,
    isKeyLocked: (key) => omniboxRef?.isKeyFocused(key) ?? false,
    onRemoteUpdate: (key) => { omniboxRef?.syncRemoteDraft(key); },
  });
  const outbox = createMessageOutbox({
    persistence: options.outboxPersistence ?? createBrowserOutboxPersistence(),
    commit: async (rec) => {
      syncShellUnread(shellUnread.noteOutbound(rec.clientOpId));
      const res = await backend.commitReply({
        clientOpId: rec.clientOpId,
        target: rec.target,
        body: rec.body,
        mentions: rec.mentions,
        attachments: rec.attachments,
      });
      if (res.ok) {
        syncShellUnread(shellUnread.noteOutbound(rec.clientOpId, res.messageId));
        const tid = rec.target.kind === 'thread' ? rec.target.threadId : '';
        const existing = feedMessages.peek();
        if (!existing.some((m) => m.id === res.messageId || m.clientOpId === rec.clientOpId)) {
          feedMessages.value = [
            ...existing,
            Object.freeze({
              id: res.messageId,
              threadId: tid,
              replyTo: tid,
              author: viewerUserName.peek() || 'you',
              body: rec.body,
              createdMs: rec.createdMs,
              clientOpId: rec.clientOpId,
            }),
          ];
        }
      }
      return res;
    },
    onFailed: (rec) => {
      if (rec.attachments.length > 0) {
        omnibox.restoreDraft(rec.target, rec.body, rec.attachments);
        outbox.dismissFailed(rec.clientOpId);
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
          onAction: () => {
            omnibox.restoreDraft(rec.target, rec.body, rec.attachments);
            outbox.dismissFailed(rec.clientOpId);
          },
        },
        document: doc,
      });
    },
  });

  // --- Minimal 4-slot DOM (`default.layout.json`: `pane-topbar`, `pane-rail`, `views`, `pane-bottombar`) ---
  const shell = doc.createElement('imp-shell') as ImpShell;
  shell.id = 'shell';
  shell.dataset['widget'] = 'workbench.shell';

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
  const LAYOUT_STORAGE_KEY = 'imp.wb.layout.v1';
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
      const raw = win.localStorage?.getItem(LAYOUT_STORAGE_KEY);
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

  viewsEl.append(chatSplit, peekEdgeBtn, quotaPane, agentsPane, settingsPane);

  const bottombarPane = doc.createElement('imp-pane') as ImpPane;
  bottombarPane.id = 'pane-bottombar';
  bottombarPane.setAttribute('slot', 'bottombar');
  bottombarPane.dataset['slot'] = 'bottombar';
  bottombarPane.setAttribute('widget', 'workbench.bottombar');
  bottombarPane.chrome = 'none';

  shell.append(topbarPane, railPane, viewsEl, bottombarPane);
  root.replaceChildren(shell, confirmGate);

  const feedback = createWorkbenchFeedback({
    doc,
    annotatorCssUrl: resolveAnnotatorCssUrl(doc, options.annotatorCssUrl),
    getUiVersion: () => uiVersion,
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
        pendingCount: outbox.queuedCount.peek() + state.outbox.peek().length,
      };
    },
    getRecentErrors: () => recentErrors,
    submit: (req) => backend.submitFeedback(req),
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
        const patch = isRecord(item['patch']) ? (item['patch'] as Partial<WorkbenchParams>) : undefined;
        segments.push({
          label,
          ...(title ? { title } : {}),
          ...(meta ? { meta } : {}),
          ...(patch ? { patch } : {}),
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
      if (JSON.stringify(prev ?? null) === JSON.stringify(nextEntry)) return;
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
  const setPluginChatUnread = (next: number | null, regSignal?: AbortSignal): void => {
    if (next !== null && regSignal?.aborted) return;
    if (next === null) {
      if (regSignal && chatUnreadReg && chatUnreadReg.signal !== regSignal) return;
      clearChatUnreadReg();
      if (pluginChatUnread.peek() !== null) pluginChatUnread.value = null;
      return;
    }
    if (chatUnreadReg?.signal !== regSignal) {
      clearChatUnreadReg();
      if (regSignal) {
        const onAbort = (): void => {
          if (chatUnreadReg?.signal !== regSignal) return;
          setPluginChatUnread(null);
        };
        chatUnreadReg = { signal: regSignal, onAbort };
        regSignal.addEventListener('abort', onAbort, { once: true });
      }
    }
    if (shellUnreadCount.peek() !== 0) syncShellUnread(shellUnread.clear());
    if (pluginChatUnread.peek() !== next) pluginChatUnread.value = next;
  };
  ac.signal.addEventListener('abort', clearChatUnreadReg, { once: true });

  viewsEl.addEventListener(
    WORKBENCH_VIEW_UNREAD_EVENT,
    (ev) => {
      const raw = (ev as CustomEvent<unknown>).detail;
      if (!isRecord(raw) || raw['view'] !== 'chat') return;
      const parsed = parseWorkbenchViewUnreadCount(raw['count']);
      if (parsed === undefined) return;
      const regSignal = raw['signal'] instanceof AbortSignal ? raw['signal'] : undefined;
      setPluginChatUnread(parsed, regSignal);
    },
    { signal: ac.signal },
  );

  const activeViewActions = computed<readonly TopbarViewAction[]>(
    () => viewToolbars.value[view.value]?.actions ?? EMPTY_VIEW_ACTIONS,
  );
  const activeViewTabs = computed<TopbarViewTabs | null>(
    () => viewToolbars.value[view.value]?.tabs ?? null,
  );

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
    onReload: () => {
      void hotReload.manualReload();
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

  const omnibox = mountWorkbenchOmnibox(bottombar.omniboxHost, {
    view,
    thread,
    chipDismissed,
    drafts,
    outbox,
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
      listItems: (source, query) => backend.listAttachmentSourceItems(source, query),
      attachItem: (source, itemId, sig) => backend.attachSourceItem(source, itemId, sig),
      uploadFile: (source, file, sig) => backend.uploadSourceAttachment(source, file, sig),
    },
    uploadAttachment: (file) => backend.uploadBlob(file),
    jumpToChat: (tid) => {
      if (tid) {
        setParams({ view: 'chat', thread: tid }, { history: 'push' });
      } else {
        navigateView('chat');
      }
      queueMicrotask(() => omnibox.focus(false));
    },
    signal: ac.signal,
  });
  omniboxRef = omnibox;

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
      const snap = settingsSnapshot.peek() ?? (await hydrateSettings());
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

  const coreCommands: readonly CommandSpec[] = [
    {
      id: 'workbench.omnibox.focus',
      title: 'Focus Omnibox',
      description: 'Open the Omnibox command palette or focus the bottom Omnibox input.',
      category: 'Workbench',
      door: 'two-way',
      capabilities: [],
      run: () => {
        if (!omnibox.getDraftValue().trim()) {
          omnibox.element.openBrowse('?');
        } else {
          omnibox.focus(true);
        }
      },
    },
    {
      id: 'omnibox.focus',
      title: 'Focus Omnibox',
      description: 'Focus the Omnibox input.',
      category: 'Workbench',
      door: 'two-way',
      capabilities: [],
      expose: { omnibox: false, webmcp: 'never' },
      run: () => { omnibox.element.closeModal(); omnibox.focus(false); },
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
          'channel', 'thread', 'tab', 'scope', 'window', 'focus', 'agent', 'pool', 'model', 'section', 'status', 'q', 'modified',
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
        omnibox.restoreDraft(restoreTarget, text, attachments);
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
        return await outbox.enqueue({ target: sendTarget, body, mentions, attachments });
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
      description: 'Jump focus to Chat, Quota, Guardrails, Agents, Settings, or Omnibox.',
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
        } else {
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

  // --- Strict 2-shortcut keymap (`{ 'Mod+Shift+f', 'Mod+Shift+p' }` ONLY by default) ---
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
    const p = params.peek();
    if (p.view === 'chat' && p.thread) {
      ev.preventDefault();
      closeThread();
    } else if (
      (p.view === 'agents' && (p.agent || p.focus))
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
    } else if (chord && chord === openFeedbackChord.peek()) {
      void feedback.openDialog();
    } else if (detail?.key === 'Escape' && params.peek().view === 'chat' && params.peek().thread) {
      closeThread();
    }
  }, { signal: ac.signal });

  const refreshViewport = (): void => {
    const w = win?.innerWidth ?? 1440;
    batch(() => {
      viewportWidth.value = w;
      viewportMode.value = resolveViewportTier(w);
      keyboardOpen.value = readInsetKbPx(doc, win, shell) > 0;
    });
  };
  refreshViewport();

  if (win) {
    win.addEventListener('resize', refreshViewport, { signal: ac.signal, passive: true });
    win.visualViewport?.addEventListener('resize', refreshViewport, { signal: ac.signal, passive: true });
    win.addEventListener('error', (ev: ErrorEvent) => {
      pushError(ev.message || String(ev.error ?? 'Error'));
    }, { signal: ac.signal });
    win.addEventListener('unhandledrejection', (ev: PromiseRejectionEvent) => {
      const r: unknown = ev.reason;
      pushError(r instanceof Error ? r.message : String(r ?? 'Unhandled rejection'));
    }, { signal: ac.signal });
    win.addEventListener('offline', () => {
      syncPhase.value = 'offline';
      outbox.setOffline(true);
    }, { signal: ac.signal });
    win.addEventListener('online', () => {
      syncPhase.value = 'live';
      outbox.setOffline(false);
      void outbox.flush();
      void feedback.flushQueue();
    }, { signal: ac.signal });
  }

  if (typeof MutationObserver === 'function') {
    const mo = new MutationObserver(() => refreshViewport());
    mo.observe(doc.documentElement, { attributes: true, attributeFilter: ['style'] });
    mo.observe(shell, { attributes: true, attributeFilter: ['style'] });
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
      btn.addEventListener('click', () => navigateView('settings', { section: 'plugins' }));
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
        limit: hop === 0 && cursor !== null ? 50 : 100,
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
        syncShellUnread(shellUnread.clear());
      }
    }, { passive: true, signal: sig });

    const stop = effect(() => {
      const isSwarmDisabled = disabledPlugins.value.includes('swarm');
      const q = (params.value.view === 'chat' ? params.value.q : '').trim().toLowerCase();
      const roots = feedMessages.value.filter(
        (m) => !m.replyTo && (!q || m.body.toLowerCase().includes(q) || m.author.toLowerCase().includes(q)),
      );
      const pending = outbox.items.value.filter((r) => r.target.kind === 'omni');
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
      const pending = outbox.items.value.filter((r) => r.target.kind === 'thread' && r.target.threadId === tid);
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

  const computeFeedbackAllowed = (snap: SettingsSnapshot | null, configOn: boolean): boolean => {
    const scriptField = snap ? findSettingField(snap, 'ui.feedback.script') : null;
    const hasScript = typeof scriptField?.effectiveValue === 'string' && scriptField.effectiveValue.trim().length > 0;
    if (hasScript) return true;
    return configOn && feedbackPluginEnabled && !disabledPlugins.peek().includes('feedback');
  };

  const applySnapshot = (snap: SettingsSnapshot, initialHydrate: boolean, changedPaths?: readonly string[]): void => {
    settingsVersion.value = settingsVersion.peek() + 1;
    applyLiveSnapshotEffects(snap, {
      initialHydrate,
      ...(changedPaths ? { changedPaths } : {}),
      applyShortcuts: applyShortcutOverrides,
      setPendingRestart: (keys) => { pendingRestartKeys.value = keys; },
      setFeedbackEnabled: (on) => { feedbackEnabled.value = computeFeedbackAllowed(snap, on); },
      setFeedbackIncludeScreenshot: (on) => { feedbackIncludeShot.value = on; },
      setDraftLimit: (n) => { drafts.setLimit(n); },
    });
    if (!initialHydrate && changedPaths?.some((p) => p.startsWith('plugins.'))) {
      void refreshAttachmentSources();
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
        syncMountedWidgetParams(params.peek());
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
        setParams({ view: defView.effectiveValue }, { history: 'replace' });
      }
    }
  };

  const inlinePluginManifest =
    options.loadPlugins !== false && !options.backend?.fetchPluginManifest
      ? readInlinePluginManifest(doc)
      : null;
  const layoutIndexItems = signal<readonly OmniboxItem[]>([]);
  const registerManifestLayouts = (
    entries: readonly WorkbenchPluginEntry[],
    disabledNames: readonly string[] = [],
  ): void => {
    const disabledSet = new Set(disabledNames);
    const enabledSet = new Set(entries.filter((e) => !disabledSet.has(e.name)).map((e) => e.name));
    const items: OmniboxItem[] = [];
    for (const entry of entries) {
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
    if (inlinePluginManifest.disabled.includes('feedback')) {
      feedbackPluginEnabled = false;
      feedbackEnabled.value = computeFeedbackAllowed(settingsSnapshot.peek(), false);
    }
  }
  const layoutOmniboxProvider: OmniboxProvider = {
    id: 'workbench.omnibox.layouts',
    triggers: ['?'],
    query: () => layoutIndexItems.value,
  };
  extraProviders.value = Object.freeze([layoutOmniboxProvider, ...extraProviders.peek()]);
  const hasInlineSwarmEntry = Boolean(
    inlinePluginManifest?.enabled.some(
      (e) => e.name === 'swarm' && e.entryUrl.startsWith('/plugin-assets/'),
    ),
  );
  const hasSwarmPlugin = (): boolean =>
    Boolean(widgetRegistry.peek()['swarm.feed']) || (!pluginsSettled.peek() && hasInlineSwarmEntry);

  let settingsInflight: Promise<SettingsSnapshot | null> | null = null;
  let settingsInflightGen = 0;
  let bootstrapInflight: Promise<void> | null = null;
  let bootstrapInflightGen = 0;
  let bootstrapInflightMessages = false;
  let bootstrapNeedsMessagesRetry = false;
  let bootstrapIncludedMessages = false;

  const hydrateSettings = (): Promise<SettingsSnapshot | null> => {
    if (settingsInflight) return settingsInflight;
    const g = ++settingsInflightGen;
    const run = (async (): Promise<SettingsSnapshot | null> => {
      try {
        const snap = await backend.settings.getSettings();
        if (ac.signal.aborted) return null;
        const first = settingsSnapshot.peek() === null;
        settingsSnapshot.value = snap;
        applySnapshot(snap, first);
        return snap;
      } catch {
        return null;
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
      settingsSnapshot.value = snap;
      applySnapshot(snap, false, changed);
      void mountedSettings?.refreshRawIfOpen();
    } catch {
      // Ignore transient error.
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

  const handle: WorkbenchHandle = {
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
    state,
    bottombar,
    omnibox,
    drafts,
    outbox,
    feedback,
    settingsSnapshot,
    disabledPlugins,
    attachmentSources,
    refreshAttachmentSources,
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
      syncPhase.value = online ? 'live' : 'offline';
      outbox.setOffline(!online);
      if (online) {
        void outbox.flush();
        void feedback.flushQueue();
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
      pendingOutbox: outbox.queuedCount.peek() + state.outbox.peek().length,
      pendingRestartKeys: [...pendingRestartKeys.peek()],
      disabledPlugins: [...disabledPlugins.peek()],
      drivables: drivables.enumerate(),
    }),
    destroy() {
      if (ac.signal.aborted) return;
      for (const id of [...mountedSlots.keys()]) unmountSlot(id);
      mountedSettings = null;
      stopLayoutEffect();
      bindingAbort?.abort();
      drafts.dispose();
      outbox.dispose();
      stopThemeSub();
      state.dispose();
      storeTransport?.close();
      ac.abort();
      shell.remove();
      confirmGate.remove();
    },
  };

  drivables.attachDrivable(shell, {
    kind: 'workbench',
    key: 'workbench.shell',
    label: 'Workbench',
    state: () => ({
      view: params.peek().view,
      thread: params.peek().thread,
      canGoBack: canGoBack.peek(),
      pendingOutbox: outbox.queuedCount.peek() + state.outbox.peek().length,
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

  const stopLayoutEffect = effect(() => {
    const p = params.value;
    const w = viewportWidth.value;
    const mode = viewportMode.value;
    const disabled = disabledPlugins.value;
    const layout = chatLayout.value;
    const reg = widgetRegistry.value;
    const pluginsDone = pluginsSettled.value;

    untrack(() => {
    shell.dataset['view'] = p.view;
    shell.dataset['viewportMode'] = mode;

    chatSplit.hidden = p.view !== 'chat';
    quotaPane.hidden = p.view !== 'quota';
    agentsPane.hidden = p.view !== 'agents';
    settingsPane.hidden = p.view !== 'settings';

    const hasThread = p.thread.length > 0;
    const mobileThread = hasThread && w < MOBILE_BREAKPOINT_PX;
    const drawerThread = hasThread && w >= MOBILE_BREAKPOINT_PX && w < DRAWER_BREAKPOINT_PX;
    const desktopSplit = hasThread && !mobileThread && !drawerThread;
    const swapped = desktopSplit && !layout.floating && layout.swapped;
    const floating = desktopSplit && layout.floating;
    const collapsedByUser = desktopSplit && !floating && layout.threadCollapsed;

    if (swapped) {
      if (chatSplit.firstElementChild !== threadPane) chatSplit.insertBefore(threadPane, feedPane);
    } else if (chatSplit.firstElementChild !== feedPane) {
      chatSplit.insertBefore(feedPane, threadPane);
    }

    const threadIdx = swapped ? 0 : 1;
    const a = swapped ? Math.round((1 - layout.feedRatio) * 1000) / 1000 : layout.feedRatio;
    const b = Math.round((1 - a) * 1000) / 1000;
    applyingLayoutAttr = true;
    try {
      chatSplit.collapsible = swapped ? [true, false] : [false, true];
      chatSplit.setAttribute('min-px', swapped ? '300 360' : '360 300');
      chatSplit.setAttribute('sizes', `${a} ${b}`);
      chatSplit.dataset['swapped'] = swapped ? 'true' : 'false';
      chatSplit.dataset['floating'] = floating ? 'true' : 'false';
      chatSplit.dataset['threadHidden'] = hasThread ? 'false' : 'true';
      threadPane.dataset['threadHidden'] = hasThread ? 'false' : 'true';
      threadPane.dataset['wbFloating'] = floating ? 'true' : 'false';
      threadPane.hidden = !hasThread || collapsedByUser;
      threadPane.inert = !hasThread || collapsedByUser;
      chatSplit.dataset['mobileThread'] = mobileThread ? 'true' : 'false';
      chatSplit.dataset['drawerThread'] = drawerThread ? 'true' : 'false';
      threadPane.dataset['wbPeeking'] = drawerThread ? 'true' : 'false';
      chatSplit.setAttribute(
        'collapsed',
        hasThread && !collapsedByUser ? '' : String(threadIdx),
      );
    } finally {
      applyingLayoutAttr = false;
    }
    peekEdgeBtn.hidden = !(p.view === 'chat' && collapsedByUser);
    peekEdgeBtn.dataset['side'] = swapped ? 'start' : 'end';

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
          api: backend.settings,
          snapshot: settingsSnapshot,
          query: settingsQuery,
          modifiedOnly: settingsModified,
          section: settingsSection,
          drivables,
          initialLoad: initialSettingsPromise,
          setQuery: (q) => setParams({ q }, { history: 'replace' }),
          setModifiedOnly: (on) => setParams({ modified: on ? '1' : '' }, { history: 'replace' }),
          setSection: (section) => setParams({ section }, { history: 'replace' }),
          onSnapshotCommitted: (snap, changedPaths) => applySnapshot(snap, false, changedPaths),
          signal: sac.signal,
        });
        mountedSlots.set('workbench.settings', {
          abort: sac,
          cleanup: () => { mountedSettings = null; },
          customFn: undefined,
          fallbackKey: 'settings',
        });
      }
    }
    });
  });

  for (const contrib of options.initialPlugins ?? []) {
    registerPlugin(contrib);
  }

  if (!initialSettingsPromise) {
    initialSettingsPromise = hydrateSettings();
  }
  void hydrateBootstrap();

  const hasPluginStylesheet = (pluginName: string, href: string): boolean => {
    for (const el of Array.from(doc.head.querySelectorAll('link[data-imp-plugin-css]'))) {
      if (
        el instanceof HTMLLinkElement &&
        el.dataset['impPluginCss'] === pluginName &&
        (el.dataset['impPluginBundle'] === '1' || el.getAttribute('href') === href)
      ) {
        return true;
      }
    }
    return false;
  };

  const ensurePluginStylesLoaded = (entry: WorkbenchPluginEntry): Promise<void> => {
    const urls = entry.styleBundleUrl ? [entry.styleBundleUrl] : (entry.styleUrls ?? []);
    const waits: Promise<void>[] = [];
    for (const cssUrl of urls) {
      if (!cssUrl.startsWith('/plugin-assets/') || hasPluginStylesheet(entry.name, cssUrl)) continue;
      const link = doc.createElement('link');
      link.rel = 'stylesheet';
      link.href = cssUrl;
      link.dataset['impPluginCss'] = entry.name;
      if (entry.styleBundleUrl && cssUrl === entry.styleBundleUrl) {
        link.dataset['impPluginBundle'] = '1';
      }
      if (win) {
        waits.push(
          new Promise<void>((resolve) => {
            let settled = false;
            const done = (): void => {
              if (settled) return;
              settled = true;
              clearTimeout(timer);
              link.removeEventListener('load', done);
              link.removeEventListener('error', done);
              resolve();
            };
            const timer = setTimeout(done, 2500);
            link.addEventListener('load', done, { once: true });
            link.addEventListener('error', done, { once: true });
          }),
        );
      }
      doc.head.append(link);
    }
    return waits.length > 0 ? Promise.all(waits).then(() => {}) : Promise.resolve();
  };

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

  const v2Widgets = createWidgetRegistry({
    state: widgetUiState,
    theme: themeSig,
    dispatcher,
    allowFirstParty: true,
    onError: (err, paneId, kind) => {
      pushError(`widget ${kind} (${paneId}): ${err instanceof Error ? err.message : String(err)}`);
    },
  });

  const frameBridge: FrameHostBridge = {
    dispatcher,
    confirm: (intent, sig) => confirmSeal.request(intent, sig),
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
    state: widgetUiState,
    settingsVersion,
    routingVersion: settingsVersion,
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
      drafts.clear(key);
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
      const kind = rec.manifest.kind;
      registerWidget(kind, (slotHost, ctx) => {
        let mounted: MountedWidget | null = null;
        const paneId = `slot:${kind}`;
        void v2Widgets.mount({
          kind,
          paneId,
          root: slotHost,
          signal: ctx.signal,
          params: paramsToJsonObject(params.peek()),
        }).then((mw) => {
          if (ctx.signal.aborted) {
            mw.unmount();
            return;
          }
          mounted = mw;
          activeWidgetHandles.set(paneId, mw);
          mw.setParams(paramsToJsonObject(params.peek()));
        }).catch((err: unknown) => {
          pushError(`widget ${kind}: ${err instanceof Error ? err.message : String(err)}`);
        });
        return () => {
          activeWidgetHandles.delete(paneId);
          mounted?.unmount();
          mounted = null;
        };
      });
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
      if (activeView === 'quota' && name === 'models') return 0;
      return 1;
    };
    const loadAndRegisterEntries = async (entries: readonly WorkbenchPluginEntry[]): Promise<void> => {
      const pending = entries
        .filter((e) => e.name !== 'workbench' && e.entryUrl.startsWith('/plugin-assets/') && !loadedPlugins.has(e.name))
        .sort((a, b) => pluginPriority(a.name) - pluginPriority(b.name) || a.name.localeCompare(b.name));
      if (pending.length === 0 || ac.signal.aborted) return;
      for (const entry of pending) loadedPlugins.add(entry.name);
      // Import all enabled plugin modules (and any unlinked stylesheets) in parallel, then commit
      // registrations in one atomic reactive batch so plugins never serialize on network RTTs.
      const settled = await Promise.all(
        pending.map(async (entry) => {
          const cssReady = ensurePluginStylesLoaded(entry);
          try {
            const [mod] = await Promise.all([import(entry.entryUrl) as Promise<unknown>, cssReady]);
            return { entry, mod, err: null as unknown };
          } catch (err: unknown) {
            await cssReady;
            return { entry, mod: null as unknown, err };
          }
        }),
      );
      if (ac.signal.aborted) return;
      batch(() => {
        for (const { entry, mod, err } of settled) {
          if (ac.signal.aborted) return;
          if (err !== null) {
            loadedPlugins.delete(entry.name);
            pushError(`plugin ${entry.name}: ${err instanceof Error ? err.message : String(err)}`);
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
                  ? {}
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
            } else if (typeof mod['registerWorkbenchPlugin'] === 'function') {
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
              (mod['registerWorkbenchPlugin'] as (wb: WorkbenchHandle) => void)(gatedHandle);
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
    };

    const manifestPromise = inlinePluginManifest
      ? Promise.resolve(inlinePluginManifest)
      : backend.fetchPluginManifest();
    void manifestPromise
      .then(async (manifest) => {
        if (ac.signal.aborted) return;
        registerManifestLayouts(manifest.enabled, manifest.disabled);
        disabledPlugins.value = Object.freeze([...manifest.disabled]);
        if (manifest.attachmentSources !== undefined) {
          manifestAttachmentSources.value = Object.freeze([...manifest.attachmentSources]);
        } else {
          void refreshAttachmentSources();
        }
        feedbackPluginEnabled = !manifest.disabled.includes('feedback');
        if (manifest.disabled.includes('feedback')) {
          feedbackEnabled.value = computeFeedbackAllowed(settingsSnapshot.peek(), false);
        }
        await loadAndRegisterEntries(manifest.enabled);
      })
      .catch((err: unknown) => {
        if (!ac.signal.aborted) {
          pushError(`plugins: ${err instanceof Error ? err.message : String(err)}`);
        }
      })
      .finally(() => {
        if (ac.signal.aborted) return;
        if (!pluginsSettled.peek()) pluginsSettled.value = true;
        if (!widgetRegistry.peek()['swarm.feed'] && !bootstrapIncludedMessages) {
          void hydrateBootstrap();
        }
      });
  } else if (typeof options.backend?.fetchAttachmentSources === 'function') {
    void refreshAttachmentSources();
  }

  if (options.connectEvents !== false && !liveSync) {
    backend.subscribeEvents({
      onOpen: () => {
        syncPhase.value = 'live';
        outbox.setOffline(false);
        void outbox.flush();
        void feedback.flushQueue();
      },
      onError: () => {
        const offline = win?.navigator && win.navigator.onLine === false;
        syncPhase.value = offline ? 'offline' : 'reconnecting';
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
          }).catch(() => { /* ignore transient error */ });
          if (evt.kind === 'resync') {
            void hydrateBootstrap();
          }
          void refreshAttachmentSources();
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
          }
        }
      },
    }, ac.signal);
  }

  return handle;
}
