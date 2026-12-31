// workbench.omnibox — Deterministic Omni/Thread targeting, per-target drafts, @ & / providers, and durable FIFO outbox.
import { type Dispatcher, mintClientOpId } from '@imp/core/dispatch';
import { resolveSafeWorkRect } from '@imp/core/floating';
import { announce, attachRovingFocus, isEditableElement } from '@imp/core/focus';
import { isMobileNavigator } from '@imp/core/host/platform';
import { extractMentions, isValidSourceView, parseOptionalSourceView, recoverFilterFocus } from '@imp/components/omnibox_search';
import type { KeyEngine } from '@imp/core/key';
import { tierDurationMs } from '@imp/core/motion';
import { type ReadonlySignal, type Signal, batch, computed, effect, signal, untrack } from '@imp/core/reactive';
import type {
  JsonObject,
  JsonValue,
  OutboxActionExecutor,
  OutboxEntry,
  StateController,
  TransportCommitResult,
  UiState,
} from '@imp/core/state';
import { type ImpBadge, defineBadge } from '@imp/components/badge';
import type { ImpFeed } from '@imp/components/feed';
import type { FilterBoxClearReason, FilterBoxShortcut, ImpFilterBox } from '@imp/components/filter_box';
import { type ImpIcon, defineIcon, hasIcon } from '@imp/components/icon';
import type { ImpList } from '@imp/components/list';
import { type ImpPopover, clampPopoverSafeRect } from '@imp/components/popover';
import { attachKeyboardScrollAnchor, isEsc, isTopEsc } from '@imp/components/scroll_helpers';
import { type ImpSpinner, defineSpinner } from '@imp/components/spinner';
import {
  type ImpOmnibox,
  type OmniboxItem,
  type OmniboxProvider,
  type OmniboxProviderContext,
  type OmniboxTarget,
  type OmniboxTrigger,
  type PageSearchItem,
  type PageSearchSource,
  bindOmniboxHost,
  defineOmnibox,
  findPageSearch,
  isImeComposing,
  prefersEnterNewline,
  resolveEnterKeyAction,
  shouldSuppressAutoFocus,
} from '@imp/components/omnibox';
import {
  type SearchTagExclude,
  attachSendFocusGuard,
  buildPageSearchTagItems,
  clearScopeFilter,
  createScopeFilterOps,
  findScopeFilterBox,
  isLeadingTagQuery,
  isSearchTagBody,
  normalizeApplicableSearchQuery,
  parsePageSearchQuery,
  scoreOmniboxCandidate,
  scorePageSearchCandidate,
  settleComposerFocusAfterSend,
  splitSearchTagTokens,
  toggleSearchTagQuery,
} from '@imp/components/omnibox_helpers';
import { toast } from '@imp/components/toast';
import {
  DEFAULT_COMPOSER_CHANNEL,
  DRAFTS_PAGE_ID,
  type LinkedWorkbenchInfo,
  MAX_CHANNEL_ID_LEN,
  MAX_PARAMS_PER_PAGE,
  type SpaceHealthState,
  type SpaceInfo,
  type WorkbenchComposerChannel,
  type WorkbenchComposerContribution,
  isCanonicalChannelId,
  isValidPageId,
  isValidPageParamKey,
  normalizeChannelId,
  normalizeSpaceId,
  parseOptionalChannelId,
  shouldShowSpaceFilter,
} from './pages';
import {
  type MentionCandidate,
  type MentionCandidateKind,
  type MentionChannelAcl,
  type MentionQuickFilter,
  type MentionScopeTarget,
  type NormalizedMentionPrincipal,
  type ScopedMentionCandidate,
  canCandidateReadChannel,
  findMentionIdCollisions,
  normalizeMentionCandidates,
  normalizeMentionPrincipal,
  scopeMentionCandidates,
} from './mentions';
import {
  AttachmentSourceError,
  COMMANDS_PLACEHOLDER,
  DEFAULT_DRAFT_LIMIT,
  EMPTY_DRAFT,
  MAX_ATTACHMENT_BYTES,
  MAX_RECENT_ATTACHMENTS,
  MAX_SOURCE_ATTACHMENT_BYTES,
  OMNI_PLACEHOLDER,
  OMNI_TARGET,
  PAGE_SEARCH_PROVIDER_ID,
  PAGE_TAGS_PROVIDER_ID,
  PRIMARY_SPACE_ID,
  RECENT_ATTACHMENTS_SNAP_KEY,
  THREAD_PLACEHOLDER,
  canPrefetchRecentAttachments,
  draftBlobPinRef,
  formatOmniboxDestination,
  formatThreadShortId,
  mergeAttachmentSources,
  parseAttachmentSourceDescriptor,
  parseSpaceDraftKey,
  registerOmniboxModule,
  resolveOmniboxTarget,
  resolveOmniboxTargetPill,
  scopeDraftKey,
  targetKey,
} from './omnibox_bar';
import { type ActiveFilterItem, createActiveFilterBar } from './topbar';

export const RECENT_PREVIEW_THUMB_WIDTH = 320 as const;
export const MAX_UNCACHED_VIDEO_PREVIEW_BYTES = 512 * 1024;

export {
  AttachmentSourceError,
  COMMANDS_PLACEHOLDER,
  DEFAULT_DRAFT_LIMIT,
  MAX_ATTACHMENT_BYTES,
  MAX_RECENT_ATTACHMENTS,
  MAX_SOURCE_ATTACHMENT_BYTES,
  type MentionCandidate,
  type MentionCandidateKind,
  type MentionChannelAcl,
  type MentionQuickFilter,
  type MentionScopeTarget,
  type NormalizedMentionPrincipal,
  type ScopedMentionCandidate,
  OMNI_PLACEHOLDER,
  PRIMARY_SPACE_ID,
  RECENT_ATTACHMENTS_SNAP_KEY,
  THREAD_PLACEHOLDER,
  canCandidateReadChannel,
  canPrefetchRecentAttachments,
  draftBlobPinRef,
  extractMentions,
  findMentionIdCollisions,
  formatOmniboxDestination,
  formatThreadShortId,
  resolveOmniboxTargetPill,
  mergeAttachmentSources,
  normalizeMentionCandidates,
  normalizeMentionPrincipal,
  scopeMentionCandidates,
  parseAttachmentSourceDescriptor,
  parseSpaceDraftKey,
  resolveOmniboxTarget,
  scopeDraftKey,
  targetKey,
};

/** Returns the canonical `@<handle> ` omnibox prefill for a routable agent detail param, or `''`. */
export function resolveAgentMentionPrefill(rawAgent: string): string {
  const norm = normalizeMentionPrincipal(rawAgent);
  if (!norm || norm.kind !== 'agent' || norm.token.includes(':') || /^(?:system|store)$/i.test(norm.token)) return '';
  return extractMentions(`@${norm.token}`)[0] === norm.token ? `@${norm.token} ` : '';
}

export const MAX_DRAFT_BYTES = 64 * 1024;
export const MAX_DRAFT_ATTACHMENTS = 16;
export const MAX_CONCURRENT_ATTACHMENT_UPLOADS = 3;
export const MAX_WARM_RECENT_PREVIEWS = 12;
const MAX_DOWNSCALE_IMAGE_BYTES = 24 * 1024 * 1024;
import {
  ACTION_BLOB_UPLOAD,
  ACTION_REPLY_SEND,
  BLOB_ID_RE,
  FEEDBACK_DRAFT_KEY,
  type OfflineCache,
  SAFE_INLINE_IMAGE_MIMES,
  draftsChannelName,
} from './offline_cache';

const SECRET_REGION_SELECTOR = [
  'input[type="password"]',
  'imp-input[type="password"]',
  '[data-imp-secret]',
  '[data-secret]',
  '[data-setting-control="secret"]',
].join(', ');

export type WorkbenchOmniboxTarget =
  | { readonly kind: 'thread'; readonly threadId: string; readonly shortId: string }
  | { readonly kind: 'task'; readonly taskId: string; readonly threadId: string | null; readonly shortId: string }
  | { readonly kind: 'omni' };

export interface OmniboxAttachment {
  readonly blobId: string;
  readonly name: string;
  readonly mime: string;
  readonly size: number;
  readonly storeId?: string;
}

/** Principal- and store-scoped recent attachment metadata rendered as a square tile in the tray. */
export interface OmniboxRecentAttachment extends OmniboxAttachment {
  readonly createdMs: number;
  readonly cached?: boolean;
  readonly width?: number;
  readonly height?: number;
  readonly thumbUrl?: string;
}

/** Same-origin `blob:` object-URL lease for a safe image or video attachment preview. */
export interface AttachmentPreviewLease {
  readonly url: string;
  readonly kind: 'image' | 'video';
  readonly revoked?: boolean;
  setVisible?(visible: boolean): void;
  release(): void;
}

/** Metadata subset passed when acquiring a compact attachment preview lease. */
export type AttachmentPreviewItem = Pick<OmniboxAttachment, 'blobId' | 'name' | 'mime'>
  & Partial<Pick<OmniboxRecentAttachment, 'size' | 'width' | 'height' | 'thumbUrl'>>;

/** Optional sizing, visibility, and revocation hooks for `acquirePreview`. */
export interface AttachmentPreviewOptions {
  readonly thumbWidth?: 320 | 640;
  readonly visible?: boolean;
  readonly prefetch?: boolean;
  readonly onRevoke?: () => void;
}

/** Single browsable directory or attachable item returned by an attachment source. */
export interface AttachmentSourceItem {
  readonly id: string;
  readonly label: string;
  readonly subtitle?: string;
  readonly kind: 'file' | 'dir';
  readonly sizeBytes?: number;
  readonly mimeType?: string;
}

/** Page of items returned when browsing or searching an attachment source. */
export interface AttachmentSourceListResult {
  readonly path: string;
  readonly parentPath?: string | null;
  readonly items: readonly AttachmentSourceItem[];
  readonly truncated?: boolean;
}

/** Browse or search parameters passed to a plugin-provided attachment source listing hook. */
export interface AttachmentSourceListQuery {
  readonly path: string;
  readonly query: string;
  readonly limit: number;
  readonly signal: AbortSignal;
}

/** Context supplied to a custom UI-contributed attachment source picker callback. */
export interface AttachmentSourcePickContext {
  readonly signal: AbortSignal;
  readonly attach: (attachment: OmniboxAttachment) => void;
  readonly uploadFile: (file: File) => Promise<OmniboxAttachment>;
}

/** Normalized descriptor and optional client hooks for a registered omnibox attachment source. */
export interface OmniboxAttachmentSource {
  readonly key: string;
  readonly plugin: string;
  readonly id: string;
  readonly label: string;
  readonly description?: string;
  readonly icon?: string;
  readonly group?: string;
  readonly browse?: boolean;
  readonly upload?: boolean;
  readonly accept?: string;
  readonly maxBytes?: number;
  readonly order?: number;
  readonly pick?: (
    ctx: AttachmentSourcePickContext,
  ) => Promise<readonly OmniboxAttachment[] | void> | readonly OmniboxAttachment[] | void;
  readonly listItems?: (query: AttachmentSourceListQuery) => Promise<AttachmentSourceListResult>;
  readonly attachItem?: (itemId: string, signal: AbortSignal) => Promise<OmniboxAttachment>;
  readonly uploadFile?: (file: File, signal: AbortSignal) => Promise<OmniboxAttachment>;
}

/** Attachment source entry supplied by a UI plugin via `registerPlugin`. */
export type WorkbenchAttachmentSourceContribution = Omit<OmniboxAttachmentSource, 'key' | 'plugin'> & {
  readonly key?: string;
  readonly plugin?: string;
};

/** Host transport used by the omnibox picker for declarative server-backed attachment sources. */
export interface OmniboxAttachmentClient {
  listItems(
    source: { readonly plugin: string; readonly id: string },
    query: { readonly path: string; readonly query: string; readonly limit: number; readonly signal?: AbortSignal },
  ): Promise<AttachmentSourceListResult>;
  attachItem(
    source: { readonly plugin: string; readonly id: string },
    itemId: string,
    signal?: AbortSignal,
  ): Promise<OmniboxAttachment>;
  uploadFile(
    source: { readonly plugin: string; readonly id: string },
    file: File,
    signal?: AbortSignal,
  ): Promise<OmniboxAttachment>;
  peekCachedRecents?(): readonly OmniboxRecentAttachment[] | null;
  loadCachedRecents?(): Promise<readonly OmniboxRecentAttachment[]>;
  listRecents?(opts: {
    readonly limit: number;
    readonly signal?: AbortSignal;
    readonly prefetch?: boolean;
  }): Promise<readonly OmniboxRecentAttachment[]>;
  canPrefetch?(): boolean;
  recordRecent?(attachment: OmniboxAttachment, createdMs?: number): Promise<void> | void;
  pruneRecent?(blobId: string): Promise<void> | void;
  verifyRecent?(item: OmniboxRecentAttachment, draftKey: string, signal?: AbortSignal): Promise<OmniboxAttachment>;
  acquirePreview?(
    item: AttachmentPreviewItem,
    signal?: AbortSignal,
    opts?: AttachmentPreviewOptions,
  ): Promise<AttachmentPreviewLease | null>;
}

export interface OmniboxDraftOrigin {
  readonly view: string;
  readonly params: Readonly<Record<string, string>>;
  readonly chipDismissedToOmni?: boolean;
  readonly viewLabel?: string;
  readonly contextLabel?: string;
  readonly targetLabel?: string;
}

export type DraftChangeReason = 'set' | 'clear' | 'remote' | 'hydrate' | 'evict' | 'purge';

export type DraftAudience = 'agent' | 'people';

export interface RestoreDraftExtras {
  readonly audience?: DraftAudience;
  readonly sourceQueuedInputId?: string;
  readonly returnedFromTurnId?: string;
}

export interface OmniboxSpaceContext {
  readonly id: string;
  readonly displayName: string;
  readonly isShared: boolean;
  readonly storeUid?: string;
  readonly health?: SpaceHealthState;
}

export function extractSpaceSearchToken(query: string): { readonly spaceAlias: string | null; readonly rest: string } {
  let spaceAlias: string | null = null;
  const kept: string[] = [];
  for (const tok of query.split(/\s+/)) {
    if (!tok) continue;
    const m = /^space:([a-z0-9._-]+)$/i.exec(tok);
    if (m?.[1]) spaceAlias = m[1].toLowerCase();
    else kept.push(tok);
  }
  return { spaceAlias, rest: kept.join(' ') };
}

export interface OmniboxDraft {
  readonly text: string;
  readonly attachments: readonly OmniboxAttachment[];
  readonly selectionStart: number;
  readonly selectionEnd: number;
  readonly updatedMs: number;
  readonly origin?: OmniboxDraftOrigin;
  readonly channelOverride?: string;
  readonly audience?: DraftAudience;
  readonly sourceQueuedInputId?: string;
  readonly returnedFromTurnId?: string;
  readonly storeId?: string;
  readonly storeUid?: string;
}

export interface DraftPersistence {
  loadSync(): Readonly<Record<string, OmniboxDraft>>;
  save(map: Readonly<Record<string, OmniboxDraft>>): void;
  loadAsync?(): Promise<Readonly<Record<string, OmniboxDraft>> | null>;
  broadcast?(key: string, draft: OmniboxDraft | null): void;
  onRemote?(fn: (key: string, draft: OmniboxDraft | null) => void): () => void;
}

export interface DraftStore {
  get(key: string): OmniboxDraft;
  set(key: string, draft: OmniboxDraft): void;
  clear(key: string): void;
  snapshot(): Readonly<Record<string, OmniboxDraft>>;
  setLimit(limit: number): void;
  flush(): void;
  clearMemory(): void;
  subscribe(fn: (reason: DraftChangeReason, key?: string) => void): () => void;
  hydrateAsync(activeFocusedKey: () => string | null): Promise<void>;
  dispose(): void;
}

export interface OutboxRecord {
  readonly clientOpId: string;
  readonly target: WorkbenchOmniboxTarget;
  readonly body: string;
  readonly mentions: readonly string[];
  readonly attachments: readonly OmniboxAttachment[];
  readonly channel?: string;
  readonly sourceView?: string;
  readonly createdMs: number;
  readonly status: 'queued' | 'sending' | 'failed';
  readonly error?: string;
  readonly storeId?: string;
  readonly storeUid?: string;
}

export interface CommitReplyResult {
  readonly ok: true;
  readonly messageId: string;
  readonly seq?: number;
  readonly deduped?: boolean;
}

export interface CommitReplyFailure {
  readonly ok: false;
  readonly retryable: boolean;
  readonly status: number;
  readonly message: string;
  readonly code?: string;
  readonly retryAfterMs?: number;
}

export type CommitReplyOutcome = CommitReplyResult | CommitReplyFailure;

export interface BrowserDraftPersistenceOptions {
  readonly cache?: Pick<OfflineCache, 'listDrafts' | 'replaceDrafts'> | null;
  readonly instanceId?: string;
  readonly principalHash?: string;
  readonly storeId?: string;
  readonly ready?: Promise<unknown>;
  readonly channelFactory?: ((name: string) => BroadcastChannel | null) | null;
}

export type OutboxStateLike = Pick<
  StateController,
  'sync' | 'outbox' | 'enqueue' | 'cancelQueued' | 'dismissOp' | 'retryNow'
>;

export interface ParsedSlashCommand {
  readonly raw: string;
  readonly name: string;
  readonly arg: string;
}

export interface ParsedChannelDirective {
  readonly syntax: 'go' | 'prefix';
  readonly rawChannel: string;
  readonly channel: string | null;
  readonly hasSpace: boolean;
  readonly matchStart: number;
  readonly matchEnd: number;
  readonly body: string;
  readonly rest: string;
}

export interface ResolveOmniboxSendRouteInput {
  readonly rawValue: string;
  readonly target: WorkbenchOmniboxTarget;
  readonly view: string;
  readonly targetPageId: string;
  readonly channelOverride?: string | null;
  readonly contextPrefill?: string;
  readonly hasAttachments?: boolean;
  readonly channels?: readonly WorkbenchComposerChannel[];
}

export type OmniboxSendRoute =
  | {
      readonly kind: 'send';
      readonly target: WorkbenchOmniboxTarget;
      readonly rawBody: string;
      readonly channel?: string;
      readonly channelOverride?: string;
    }
  | { readonly kind: 'promote'; readonly channel: WorkbenchComposerChannel; readonly body: string }
  | { readonly kind: 'error'; readonly message: string }
  | { readonly kind: 'empty' };

export interface SlashAliasSpec {
  readonly slash: string;
  readonly commandId: string;
  readonly title: string;
  readonly description: string;
  readonly icon?: string;
  readonly requiresPlugin?: string;
  readonly compose?: boolean;
  readonly multiline?: boolean;
  readonly emptyHint?: string;
  readonly parseArgs?: (arg: string) => Readonly<Record<string, unknown>> | null;
}

/** Container MIME types allowed for client-side `blob:` `<video>` first-frame thumbnails. */
const SAFE_PREVIEW_VIDEO_MIMES: ReadonlySet<string> = new Set([
  'video/mp4',
  'video/webm',
  'video/quicktime',
  'video/ogg',
]);
const UNAVAILABLE_OFFLINE_LABEL = 'Unavailable offline';
const OFFLINE_ONE_WAY_CODE = 'E_OFFLINE_ONE_WAY';
export interface FocusStepChoice {
  readonly target: string;
  readonly desc: string;
}

const utf8 = new TextEncoder();

const ENTITY_OMNIBOX_PROVIDER_SUFFIX = '.omnibox';
const STORE_OMNIBOX_PROVIDER_SUFFIX = '.omnibox.store';
const ENTITY_ITEM_NS_SUFFIX = '.item';
const STORE_ITEM_NS_SUFFIX = '.store';

function isPromiseLike<T>(v: T | Promise<T>): v is Promise<T> {
  return typeof v === 'object' && v !== null && typeof (v as Promise<T>).then === 'function';
}

function extractNamespacedItemKey(id: string, nsSuffix: string): string {
  const colon = id.indexOf(':');
  if (colon <= nsSuffix.length) return '';
  return id.slice(colon - nsSuffix.length, colon) === nsSuffix ? id.slice(colon + 1) : '';
}

function filterDuplicateStoreItems(
  storeItems: readonly OmniboxItem[],
  entityLists: readonly (readonly OmniboxItem[])[],
): readonly OmniboxItem[] {
  if (storeItems.length === 0 || entityLists.length === 0) return storeItems;
  const seen = new Set<string>();
  for (const list of entityLists) {
    for (const it of list) {
      const key = extractNamespacedItemKey(it.id, ENTITY_ITEM_NS_SUFFIX);
      if (key) seen.add(key);
    }
  }
  if (seen.size === 0) return storeItems;
  return storeItems.filter((it) => {
    const key = extractNamespacedItemKey(it.id, STORE_ITEM_NS_SUFFIX);
    return !key || !seen.has(key);
  });
}

/**
 * Deduplicates generic `*.omnibox.store` (`*.store:<id>`) `?` rows already surfaced by
 * dedicated plugin `*.omnibox` (`*.item:<id>`) providers, memoized per query signal.
 */
export function dedupeStoreOmniboxProviders(providers: readonly OmniboxProvider[]): readonly OmniboxProvider[] {
  const entityProvs = providers.filter(
    (p) => p.id.endsWith(ENTITY_OMNIBOX_PROVIDER_SUFFIX)
      && p.id.length > ENTITY_OMNIBOX_PROVIDER_SUFFIX.length
      && (p.triggers?.includes('?') ?? false),
  );
  const hasStore = providers.some(
    (p) => p.id.endsWith(STORE_OMNIBOX_PROVIDER_SUFFIX) && p.id.length > STORE_OMNIBOX_PROVIDER_SUFFIX.length,
  );
  if (entityProvs.length === 0 || !hasStore) return providers;
  const entitySet = new Set(entityProvs);
  type QueryRes = readonly OmniboxItem[] | Promise<readonly OmniboxItem[]>;
  const cache = new WeakMap<AbortSignal, Map<string, QueryRes>>();
  const runEntity = (prov: OmniboxProvider, ctx: Parameters<OmniboxProvider['query']>[0]): QueryRes => {
    let byKey = cache.get(ctx.signal);
    if (!byKey) {
      byKey = new Map();
      cache.set(ctx.signal, byKey);
    }
    const key = `${prov.id}\0${ctx.trigger}\0${ctx.query}`;
    const hit = byKey.get(key);
    if (hit !== undefined) return hit;
    const res = prov.query(ctx);
    byKey.set(key, res);
    return res;
  };
  return providers.map((p) => {
    if (entitySet.has(p)) {
      return { ...p, query: (ctx) => (ctx.trigger === '?' ? runEntity(p, ctx) : p.query(ctx)) };
    }
    if (!p.id.endsWith(STORE_OMNIBOX_PROVIDER_SUFFIX) || p.id.length <= STORE_OMNIBOX_PROVIDER_SUFFIX.length) {
      return p;
    }
    return {
      ...p,
      query: (ctx) => {
        const storeRes = p.query(ctx);
        if (ctx.trigger !== '?') return storeRes;
        const entityResults: QueryRes[] = [];
        for (const ep of entityProvs) {
          try {
            entityResults.push(runEntity(ep, ctx));
          } catch {
            // Keep store rows when an entity provider throws.
          }
        }
        if (entityResults.length === 0) return storeRes;
        if (isPromiseLike(storeRes) || entityResults.some(isPromiseLike)) {
          return Promise.all([
            Promise.resolve(storeRes),
            Promise.all(entityResults.map((r) => Promise.resolve(r).catch(() => [] as readonly OmniboxItem[]))),
          ]).then(([s, lists]) => filterDuplicateStoreItems(s, lists));
        }
        return filterDuplicateStoreItems(storeRes, entityResults as readonly (readonly OmniboxItem[])[]);
      },
    };
  });
}

const MENTION_ICON_AGENT = 'bot';
const MENTION_ICON_ROLE = 'inbox';
const MENTION_ICON_HUMAN = 'user';

/** Canonicalizes an inline `@` omnibox item's id, label, insertText, category, and icon; preserves custom `@ns:*` items. */
export function normalizeMentionOmniboxItem(item: OmniboxItem): OmniboxItem {
  if (item.commandId || item.onSelect) return item;
  const raw = (item.insertText ?? item.label ?? item.id).trim();
  const stripped = raw.replace(/^(?:@+|mention:)+/i, '').trim();
  if (!stripped) return item;
  if (/^human:/i.test(item.id) || /^human:/i.test(stripped) || item.category === 'People') {
    const handle = stripped.replace(/^(?:@+|human:)+/i, '').trim();
    if (!handle) return item;
    return {
      ...item,
      id: `human:${handle}`,
      label: `@${handle}`,
      insertText: `@${handle} `,
      category: item.category ?? 'People',
      icon: MENTION_ICON_HUMAN,
    };
  }
  if (stripped.includes(':') && !/^(?:agent|role):/i.test(stripped)) {
    return { ...item, label: `@${stripped}`, insertText: `@${stripped} ` };
  }
  const kindHint = item.category === 'Roles' || /^role:/i.test(item.id) ? 'role' : undefined;
  const norm = normalizeMentionPrincipal(stripped, kindHint);
  if (!norm) return item;
  if (norm.kind === 'role') {
    return {
      ...item,
      id: norm.token,
      label: `@${norm.token}`,
      insertText: `@${norm.token} `,
      category: 'Roles',
      icon: MENTION_ICON_ROLE,
    };
  }
  return {
    ...item,
    id: `agent:${norm.id}`,
    label: `@${norm.id}`,
    insertText: `@${norm.id} `,
    category: item.category ?? 'Online',
    icon: MENTION_ICON_AGENT,
  };
}

function scoreMentionMatch(handle: string, role: string, q: string): number {
  if (!q) return 10;
  const h = handle.toLowerCase();
  const r = role.toLowerCase();
  if (h === q) return 100;
  if (h.startsWith(q)) return 80;
  if (h.split(/[-_.:]/).some((seg) => seg.startsWith(q))) return 60;
  if (h.includes(q)) return 40;
  if (r.startsWith(q)) return 30;
  if (r.includes(q)) return 20;
  return -1;
}

export function parseSlashCommand(text: string, allowMultiline = false): ParsedSlashCommand | null {
  if (!text.startsWith('/') || (!allowMultiline && text.includes('\n'))) return null;
  const body = text.slice(1);
  if (body.startsWith('/') || (allowMultiline && /^[ \t]*[\r\n]/.test(body))) return null;
  const trimmed = body.trim();
  if (!trimmed) return { raw: '/', name: '', arg: '' };
  const sp = trimmed.search(/\s/);
  if (sp < 0) return { raw: `/${trimmed}`, name: trimmed.toLowerCase(), arg: '' };
  return {
    raw: `/${trimmed.slice(0, sp)}`,
    name: trimmed.slice(0, sp).toLowerCase(),
    arg: trimmed.slice(sp + 1).trim(),
  };
}

export function matchSlashCommand(
  text: string,
  lookup: (name: string) => Pick<SlashAliasSpec, 'multiline'> | undefined,
): ParsedSlashCommand | null {
  const single = parseSlashCommand(text);
  if (single || !text.includes('\n')) return single;
  const multi = parseSlashCommand(text, true);
  return multi && multi.name && lookup(multi.name)?.multiline ? multi : null;
}

const CHANNEL_TARGET_ITEM_PREFIX = 'workbench.target:channel:';
const GO_CHANNEL_ITEM_MARKER = '.go:channel:';
const GO_DIRECTIVE_RE = /^>([^\s>]\S*)(?:([ \t]+)([\s\S]*)|$)/;
const PREFIX_DIRECTIVE_RE = /^channel:(\S+)(?:([ \t]+)([\s\S]*)|$)/i;
const DEFAULT_MAIN_CHANNEL: WorkbenchComposerChannel = Object.freeze({
  id: DEFAULT_COMPOSER_CHANNEL,
  label: DEFAULT_COMPOSER_CHANNEL,
});

function matchChannelDirectiveAt(text: string, start: number): ParsedChannelDirective | null {
  const slice = start > 0 ? text.slice(start) : text;
  let syntax: ParsedChannelDirective['syntax'];
  let m = GO_DIRECTIVE_RE.exec(slice);
  let prefixLen = 1;
  if (m) {
    syntax = 'go';
  } else {
    m = PREFIX_DIRECTIVE_RE.exec(slice);
    if (!m) return null;
    syntax = 'prefix';
    prefixLen = 8;
  }
  const rawChannel = m[1]!;
  const sep = m[2] ?? '';
  const hasSpace = sep.length > 0;
  if (start > 0 && syntax === 'go' && !hasSpace) return null;
  const rest = m[3] ?? '';
  const lower = rawChannel.toLowerCase();
  const channel = isCanonicalChannelId(lower) ? lower : null;
  const matchEnd = start + prefixLen + rawChannel.length + sep.length;
  const body = start > 0 ? `${text.slice(0, start)}${rest}` : rest;
  return { syntax, rawChannel, channel, hasSpace, matchStart: start, matchEnd, body, rest };
}

/** Parses a leading `><channel>` or `channel:<name>` directive (also right after an active context prefill). */
export function parseChannelDirective(text: string, contextPrefill = ''): ParsedChannelDirective | null {
  if (!text) return null;
  const direct = matchChannelDirectiveAt(text, 0);
  if (direct) return direct;
  if (contextPrefill.length > 0 && text.startsWith(contextPrefill)) {
    return matchChannelDirectiveAt(text, contextPrefill.length);
  }
  return null;
}

/** Extracts a canonical channel ID from a generic `*.go:channel:<id>` or `workbench.target:channel:<id>` item ID. */
export function extractGoChannelId(itemId: string): string | null {
  if (typeof itemId !== 'string' || !itemId) return null;
  let raw = '';
  if (itemId.startsWith(CHANNEL_TARGET_ITEM_PREFIX)) {
    raw = itemId.slice(CHANNEL_TARGET_ITEM_PREFIX.length);
  } else {
    const idx = itemId.indexOf(GO_CHANNEL_ITEM_MARKER);
    if (idx <= 0) return null;
    raw = itemId.slice(idx + GO_CHANNEL_ITEM_MARKER.length);
  }
  const lower = raw.toLowerCase();
  return isCanonicalChannelId(lower) ? lower : null;
}

function normalizeKnownChannels(raw?: readonly WorkbenchComposerChannel[]): readonly WorkbenchComposerChannel[] {
  if (!raw || raw.length === 0) return [DEFAULT_MAIN_CHANNEL];
  const byId = new Map<string, WorkbenchComposerChannel>();
  byId.set(DEFAULT_COMPOSER_CHANNEL, DEFAULT_MAIN_CHANNEL);
  for (const c of raw) {
    if (!c || typeof c.id !== 'string') continue;
    const id = c.id.trim().toLowerCase();
    if (!isCanonicalChannelId(id)) continue;
    const label = typeof c.label === 'string' && c.label.trim() ? c.label.trim() : id;
    const desc = typeof c.description === 'string' && c.description.trim() ? c.description.trim() : undefined;
    byId.set(id, Object.freeze({ id, label, ...(desc ? { description: desc } : {}) }));
  }
  return [...byId.values()];
}

function findKnownChannel(
  id: string | null,
  channels?: readonly WorkbenchComposerChannel[],
): WorkbenchComposerChannel | null {
  if (!id) return null;
  for (const c of normalizeKnownChannels(channels)) {
    if (c.id === id) return c;
  }
  return null;
}

function unknownChannelHint(raw: string): string {
  const shown = raw.trim().slice(0, MAX_CHANNEL_ID_LEN);
  return `Unknown channel "${shown}" \u2014 type > to browse channels or remove the prefix`;
}

/** Resolves omnibox send target, stripped body, and explicit channel fail-closed against known channels. */
export function resolveOmniboxSendRoute(input: ResolveOmniboxSendRouteInput): OmniboxSendRoute {
  const hasAtt = input.hasAttachments === true;
  const onComposerPage = Boolean(input.targetPageId) && input.view === input.targetPageId;
  const baseTarget = input.target.kind === 'thread' && !onComposerPage ? OMNI_TARGET : input.target;
  const dir = parseChannelDirective(input.rawValue, input.contextPrefill);
  if (dir !== null) {
    if (dir.syntax === 'go' && !dir.hasSpace && !hasAtt) return { kind: 'empty' };
    const found = findKnownChannel(dir.channel, input.channels);
    if (!found) return { kind: 'error', message: unknownChannelHint(dir.rawChannel) };
    if (dir.rest.trim().length === 0 && !hasAtt) {
      return { kind: 'promote', channel: found, body: dir.body };
    }
    return { kind: 'send', target: OMNI_TARGET, rawBody: dir.body, channel: found.id, channelOverride: found.id };
  }
  if (input.rawValue.trim().length === 0 && !hasAtt) return { kind: 'empty' };
  const rawOv = typeof input.channelOverride === 'string' ? input.channelOverride.trim() : '';
  if (rawOv) {
    const found = findKnownChannel(normalizeChannelId(rawOv), input.channels);
    if (!found) return { kind: 'error', message: unknownChannelHint(rawOv) };
    return { kind: 'send', target: OMNI_TARGET, rawBody: input.rawValue, channel: found.id, channelOverride: found.id };
  }
  if (baseTarget.kind === 'omni' && !onComposerPage) {
    return { kind: 'send', target: OMNI_TARGET, rawBody: input.rawValue, channel: DEFAULT_COMPOSER_CHANNEL };
  }
  return { kind: 'send', target: baseTarget, rawBody: input.rawValue };
}

function clampDraftText(text: string): string {
  if (utf8.encode(text).byteLength <= MAX_DRAFT_BYTES) return text;
  let hi = Math.min(text.length, MAX_DRAFT_BYTES);
  while (hi > 0 && utf8.encode(text.slice(0, hi)).byteLength > MAX_DRAFT_BYTES) {
    hi = Math.max(0, hi - 512);
  }
  return text.slice(0, hi);
}

const DRAFT_PROTO_KEYS = new Set(['__proto__', 'constructor', 'prototype']);
const DRAFT_CTRL_RE = /[\u0000-\u001f\u007f-\u009f]/;
const DRAFT_EXT_URL_RE = /^(?:\/\/|\/\\|[a-z][a-z0-9+.-]*:\/\/|(?:javascript|data|vbscript|blob|file|about):)/i;
const OMNI_DRAFT_KEY_RE = /^(?:omni|channel|thread|task):./;

const cleanDraftLabel = (v: unknown): string | undefined =>
  typeof v === 'string' && !DRAFT_CTRL_RE.test(v) ? (v.trim().slice(0, 64) || undefined) : undefined;

/** Validates and sanitizes persisted originating-view metadata for an Omnibox draft. */
export function normalizeDraftOrigin(raw: unknown, allowed?: ReadonlySet<string>): OmniboxDraftOrigin | undefined {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return undefined;
  const r = raw as Record<string, unknown>;
  const view = typeof r['view'] === 'string' ? r['view'].trim().toLowerCase() : '';
  if (!isValidPageId(view) || view === DRAFTS_PAGE_ID) return undefined;
  const params = Object.create(null) as Record<string, string>;
  const rp = r['params'];
  if (rp && typeof rp === 'object' && !Array.isArray(rp)) {
    let n = 0;
    for (const [k, v] of Object.entries(rp as Record<string, unknown>)) {
      if (n >= MAX_PARAMS_PER_PAGE) break;
      if (!isValidPageParamKey(k) || DRAFT_PROTO_KEYS.has(k) || (allowed && !allowed.has(k))) continue;
      if (typeof v !== 'string' || !v || v.length > 256 || DRAFT_CTRL_RE.test(v) || DRAFT_EXT_URL_RE.test(v.trim())) continue;
      params[k] = v;
      n++;
    }
  }
  const viewLabel = cleanDraftLabel(r['viewLabel']);
  const contextLabel = cleanDraftLabel(r['contextLabel']);
  const targetLabel = cleanDraftLabel(r['targetLabel']);
  return Object.freeze({
    view,
    params: Object.freeze(params),
    ...(r['chipDismissedToOmni'] === true ? { chipDismissedToOmni: true } : {}),
    ...(viewLabel ? { viewLabel } : {}),
    ...(contextLabel ? { contextLabel } : {}),
    ...(targetLabel ? { targetLabel } : {}),
  });
}

function isTransientCommandText(val: string): boolean {
  return parseSlashCommand(val) !== null
    || ((val.startsWith('?') || val.startsWith('>')) && !val.includes('\n'))
    || isLeadingTagQuery(val);
}

export function isOmniboxDraftKey(key: string): boolean {
  if (key === FEEDBACK_DRAFT_KEY) return false;
  const raw = parseSpaceDraftKey(key).rawKey;
  return raw === 'omni' || OMNI_DRAFT_KEY_RE.test(raw);
}

export function isVisibleOmniboxDraft(key: string, d: OmniboxDraft): boolean {
  return isOmniboxDraftKey(key) && (d.attachments.length > 0 || (d.text.trim().length > 0 && !isTransientCommandText(d.text)));
}

export function countOmniboxDrafts(snap: Readonly<Record<string, OmniboxDraft>>): number {
  let n = 0;
  for (const [k, d] of Object.entries(snap)) if (isVisibleOmniboxDraft(k, d)) n++;
  return n;
}

function isDraftEmpty(d: OmniboxDraft): boolean {
  return d.text.length === 0 && d.attachments.length === 0;
}

function parseDraftAttachments(raw: unknown): readonly OmniboxAttachment[] {
  const out: OmniboxAttachment[] = [];
  if (Array.isArray(raw)) {
    for (const a of raw) {
      if (!isPlainRecord(a) || typeof a['blobId'] !== 'string' || !a['blobId'] || typeof a['name'] !== 'string') continue;
      const storeId = normalizeSpaceId(a['storeId']);
      out.push(Object.freeze({
        blobId: a['blobId'],
        name: a['name'],
        mime: typeof a['mime'] === 'string' ? a['mime'] : 'application/octet-stream',
        size: typeof a['size'] === 'number' && Number.isFinite(a['size']) ? Math.max(0, a['size']) : 0,
        ...(storeId ? { storeId } : {}),
      }));
    }
  }
  return Object.freeze(out);
}

function normalizeDraftAudience(raw: unknown): DraftAudience | undefined {
  return raw === 'agent' || raw === 'people' ? raw : undefined;
}

function normalizeDraftMetaId(raw: unknown): string | undefined {
  if (typeof raw !== 'string' || DRAFT_CTRL_RE.test(raw)) return undefined;
  const s = raw.trim();
  return s.length > 0 && s.length <= 160 ? s : undefined;
}

export function normalizeDraft(raw: unknown): OmniboxDraft | null {
  if (!raw || typeof raw !== 'object') return null;
  const r = raw as Record<string, unknown>;
  if (typeof r['text'] !== 'string') return null;
  const text = clampDraftText(r['text']);
  const atts = parseDraftAttachments(r['attachments']);
  const selStart = typeof r['selectionStart'] === 'number' && Number.isFinite(r['selectionStart'])
    ? Math.max(0, Math.min(text.length, Math.trunc(r['selectionStart'])))
    : text.length;
  const selEnd = typeof r['selectionEnd'] === 'number' && Number.isFinite(r['selectionEnd'])
    ? Math.max(selStart, Math.min(text.length, Math.trunc(r['selectionEnd'])))
    : selStart;
  const updatedMs = typeof r['updatedMs'] === 'number' && Number.isFinite(r['updatedMs']) ? r['updatedMs'] : 0;
  const origin = normalizeDraftOrigin(r['origin']);
  const channelOverride = normalizeChannelId(r['channelOverride']) ?? undefined;
  const audience = normalizeDraftAudience(r['audience']);
  const sourceQueuedInputId = normalizeDraftMetaId(r['sourceQueuedInputId']);
  const returnedFromTurnId = normalizeDraftMetaId(r['returnedFromTurnId']);
  const storeId = normalizeSpaceId(r['storeId']) || undefined;
  const storeUid = normalizeDraftMetaId(r['storeUid']);
  const draft: OmniboxDraft = {
    text, attachments: atts, selectionStart: selStart, selectionEnd: selEnd, updatedMs,
    ...(origin ? { origin } : {}),
    ...(channelOverride ? { channelOverride } : {}),
    ...(audience ? { audience } : {}),
    ...(sourceQueuedInputId ? { sourceQueuedInputId } : {}),
    ...(returnedFromTurnId ? { returnedFromTurnId } : {}),
    ...(storeId ? { storeId } : {}),
    ...(storeUid ? { storeUid } : {}),
  };
  return isDraftEmpty(draft) ? null : Object.freeze(draft);
}

/** Merges saved draft text cleanly when a failed or returned message is restored without clobbering newer input. */
export function mergeRestoredDraft(
  existing: OmniboxDraft,
  body: string,
  attachments: readonly OmniboxAttachment[],
  nowMs = Date.now(),
  origin?: OmniboxDraftOrigin,
  channelOverride?: string | null,
  extras?: RestoreDraftExtras,
): OmniboxDraft {
  const joined = existing.text.trim().length > 0 && body.length > 0
    ? `${existing.text}\n${body}`
    : (existing.text.trim().length > 0 ? existing.text : body);
  const text = clampDraftText(joined);
  const seen = new Set(existing.attachments.map((a) => a.blobId));
  const merged = [...existing.attachments, ...attachments.filter((a) => !seen.has(a.blobId))];
  const orig = existing.origin ?? origin;
  const chOv = existing.channelOverride ?? normalizeChannelId(channelOverride) ?? undefined;
  const audience = existing.audience ?? normalizeDraftAudience(extras?.audience);
  const sourceQueuedInputId = normalizeDraftMetaId(extras?.sourceQueuedInputId) ?? existing.sourceQueuedInputId;
  const returnedFromTurnId = normalizeDraftMetaId(extras?.returnedFromTurnId) ?? existing.returnedFromTurnId;
  return Object.freeze({
    text,
    attachments: Object.freeze(merged),
    selectionStart: text.length,
    selectionEnd: text.length,
    updatedMs: nowMs,
    ...(orig ? { origin: orig } : {}),
    ...(chOv ? { channelOverride: chOv } : {}),
    ...(audience ? { audience } : {}),
    ...(sourceQueuedInputId ? { sourceQueuedInputId } : {}),
    ...(returnedFromTurnId ? { returnedFromTurnId } : {}),
  });
}

function normalizeReplyPayload(
  clientOpId: string,
  raw: unknown,
  createdMs: number,
  status: OutboxRecord['status'],
  error?: string,
): OutboxRecord | null {
  if (!clientOpId || !raw || typeof raw !== 'object' || Array.isArray(raw)) return null;
  const r = raw as Record<string, unknown>;
  if (typeof r['body'] !== 'string') return null;
  const rawTarget = r['target'];
  if (!rawTarget || typeof rawTarget !== 'object' || Array.isArray(rawTarget)) return null;
  const t = rawTarget as Record<string, unknown>;
  let target: WorkbenchOmniboxTarget;
  if (t['kind'] === 'omni') {
    target = OMNI_TARGET;
  } else if (t['kind'] === 'thread' && typeof t['threadId'] === 'string' && t['threadId'].trim().length > 0) {
    const tid = t['threadId'].trim();
    const sid = typeof t['shortId'] === 'string' && t['shortId'].length > 0 ? t['shortId'] : formatThreadShortId(tid);
    target = Object.freeze({ kind: 'thread', threadId: tid, shortId: sid });
  } else if (t['kind'] === 'task' && typeof t['taskId'] === 'string' && t['taskId'].trim().length > 0) {
    const taskId = t['taskId'].trim();
    const tid = typeof t['threadId'] === 'string' && t['threadId'].trim().length > 0 ? t['threadId'].trim() : null;
    const sid = typeof t['shortId'] === 'string' && t['shortId'].length > 0 ? t['shortId'] : formatThreadShortId(taskId);
    target = Object.freeze({ kind: 'task', taskId, threadId: tid, shortId: sid });
  } else {
    return null;
  }
  const mentions = Array.isArray(r['mentions']) ? r['mentions'].filter((m): m is string => typeof m === 'string') : [];
  const attachments = parseDraftAttachments(r['attachments']);
  let channel: string | undefined;
  if (r['channel'] !== undefined && r['channel'] !== null) {
    if (!isCanonicalChannelId(r['channel'])) return null;
    channel = r['channel'];
  }
  let sourceView: string | undefined;
  if (r['sourceView'] !== undefined && r['sourceView'] !== null) {
    if (!isValidSourceView(r['sourceView'])) return null;
    sourceView = r['sourceView'];
  }
  const storeId = normalizeSpaceId(r['storeId']) || undefined;
  const storeUid = normalizeDraftMetaId(r['storeUid']);
  return Object.freeze({
    clientOpId,
    target,
    body: r['body'],
    mentions: Object.freeze(mentions),
    attachments,
    ...(channel !== undefined ? { channel } : {}),
    ...(sourceView !== undefined ? { sourceView } : {}),
    createdMs,
    status,
    ...(error !== undefined ? { error } : {}),
    ...(storeId !== undefined ? { storeId } : {}),
    ...(storeUid !== undefined ? { storeUid } : {}),
  });
}

/** Projects a unified `reply.send` `OutboxEntry` into a fallback-feed `OutboxRecord` (null once `acked`). */
export function outboxEntryToReplyRecord(entry: OutboxEntry): OutboxRecord | null {
  if (entry.action?.kind !== ACTION_REPLY_SEND || entry.status === 'acked') return null;
  const status: OutboxRecord['status'] = entry.status === 'inflight'
    ? 'sending'
    : (entry.status === 'failed' || entry.status === 'conflict' || entry.status === 'unknown' ? 'failed' : 'queued');
  return normalizeReplyPayload(entry.clientOpId, entry.action.payload, entry.createdAt, status, entry.error?.message);
}

export function projectReplyOutbox(entries: readonly OutboxEntry[]): readonly OutboxRecord[] {
  const out: OutboxRecord[] = [];
  for (const entry of entries) {
    const rec = outboxEntryToReplyRecord(entry);
    if (rec) out.push(rec);
  }
  return Object.freeze(out);
}

/** Partitioned `imp-ui-v2` `drafts` store + scoped `BroadcastChannel` persistence (specs/offline.md §3, §5.2). */
export function createBrowserDraftPersistence(opts: BrowserDraftPersistenceOptions = {}): DraftPersistence {
  let cache: Readonly<Record<string, OmniboxDraft>> = Object.freeze({});
  let hydrated = false;
  let writeTail: Promise<void> = Promise.resolve();
  const store = opts.cache ?? null;
  const ready = opts.ready ? opts.ready.catch(() => undefined) : Promise.resolve();
  const chanName = draftsChannelName(opts.instanceId, opts.principalHash, opts.storeId);
  const chan = opts.channelFactory !== undefined
    ? (opts.channelFactory ? opts.channelFactory(chanName) : null)
    : (typeof BroadcastChannel === 'function' ? new BroadcastChannel(chanName) : null);
  return {
    loadSync: () => cache,
    save(map) {
      const prevKeys = Object.keys(cache);
      cache = map;
      if (!store) return;
      const snap: Record<string, JsonValue> = Object.create(null) as Record<string, JsonValue>;
      for (const [k, v] of Object.entries(map)) {
        if (k === FEEDBACK_DRAFT_KEY) continue;
        snap[k] = v as unknown as JsonValue;
      }
      const removed = prevKeys.filter((k) => k !== FEEDBACK_DRAFT_KEY && !Object.hasOwn(snap, k));
      const writeOne = async (): Promise<void> => {
        await ready;
        let payload = snap;
        if (!hydrated) {
          const existing = await store.listDrafts().catch(() => null);
          if (existing) {
            payload = Object.create(null) as Record<string, JsonValue>;
            for (const [k, v] of Object.entries(existing)) {
              if (k !== FEEDBACK_DRAFT_KEY && !removed.includes(k)) payload[k] = v;
            }
            for (const [k, v] of Object.entries(snap)) payload[k] = v;
          }
        }
        await store.replaceDrafts(payload, { preserveKeys: [FEEDBACK_DRAFT_KEY] }).catch(() => undefined);
      };
      writeTail = writeTail.then(writeOne, writeOne);
    },
    async loadAsync() {
      await ready;
      await writeTail;
      if (!store) return null;
      const raw = await store.listDrafts();
      hydrated = true;
      const out: Record<string, OmniboxDraft> = Object.create(null) as Record<string, OmniboxDraft>;
      for (const [k, v] of Object.entries(raw)) {
        if (k === FEEDBACK_DRAFT_KEY) continue;
        const d = normalizeDraft(v);
        if (d) out[k] = d;
      }
      cache = Object.freeze(out);
      return cache;
    },
    broadcast(key, draft) {
      try { chan?.postMessage({ key, draft }); } catch { /* ignore closed channel */ }
    },
    onRemote(fn) {
      if (!chan) return () => {};
      const handler = (ev: MessageEvent): void => {
        const data: unknown = ev.data;
        if (!data || typeof data !== 'object' || Array.isArray(data)) return;
        const rec = data as Record<string, unknown>;
        if (typeof rec['key'] !== 'string' || rec['key'] === FEEDBACK_DRAFT_KEY) return;
        const draft = rec['draft'] === null ? null : normalizeDraft(rec['draft']);
        fn(rec['key'], draft);
      };
      chan.addEventListener('message', handler);
      return () => {
        chan.removeEventListener('message', handler);
        try { chan.close(); } catch { /* ignore */ }
      };
    },
  };
}

export function createDraftStore(
  persistence: DraftPersistence,
  opts: {
    readonly limit?: number;
    readonly debounceMs?: number;
    readonly onRemoteUpdate?: (key: string, draft: OmniboxDraft) => void;
    readonly isKeyLocked?: (key: string) => boolean;
  } = {},
): DraftStore {
  let limit = Math.max(1, Math.min(DEFAULT_DRAFT_LIMIT, Math.trunc(opts.limit ?? DEFAULT_DRAFT_LIMIT)));
  const debounceMs = Math.max(0, opts.debounceMs ?? 120);
  const map = new Map<string, OmniboxDraft>();
  const subs = new Set<(reason: DraftChangeReason, key?: string) => void>();
  let saveTimer: ReturnType<typeof setTimeout> | undefined;
  let epoch = 0;
  const notify = (reason: DraftChangeReason, key?: string): void => {
    for (const fn of [...subs]) { try { fn(reason, key); } catch { /* ignore */ } }
  };

  for (const [k, v] of Object.entries(persistence.loadSync())) {
    if (k === FEEDBACK_DRAFT_KEY) continue;
    const norm = normalizeDraft(v);
    if (norm) map.set(k, norm);
  }

  const evict = (): void => {
    while (map.size > limit) {
      const first = map.keys().next().value;
      if (first === undefined) break;
      map.delete(first);
    }
  };
  evict();

  const snapshot = (): Readonly<Record<string, OmniboxDraft>> => {
    const out: Record<string, OmniboxDraft> = Object.create(null) as Record<string, OmniboxDraft>;
    for (const [k, v] of map) out[k] = v;
    return out;
  };

  const flushPersist = (): void => {
    if (saveTimer !== undefined) {
      clearTimeout(saveTimer);
      saveTimer = undefined;
    }
    persistence.save(snapshot());
  };

  const schedulePersist = (): void => {
    if (debounceMs === 0) {
      flushPersist();
      return;
    }
    if (saveTimer !== undefined) clearTimeout(saveTimer);
    saveTimer = setTimeout(flushPersist, debounceMs);
  };

  const offRemote = persistence.onRemote?.((key, incoming) => {
    if (key === FEEDBACK_DRAFT_KEY || opts.isKeyLocked?.(key)) return;
    const cur = map.get(key);
    if (!incoming || isDraftEmpty(incoming)) {
      if (cur) {
        map.delete(key);
        opts.onRemoteUpdate?.(key, EMPTY_DRAFT);
        notify('remote', key);
      }
      return;
    }
    if (!cur || incoming.updatedMs >= cur.updatedMs) {
      map.set(key, incoming);
      evict();
      opts.onRemoteUpdate?.(key, incoming);
      notify('remote', key);
    }
  });

  return {
    get: (key) => map.get(key) ?? EMPTY_DRAFT,
    set(key, draft) {
      if (key === FEEDBACK_DRAFT_KEY) return;
      const norm = normalizeDraft(draft);
      if (!norm) {
        if (map.delete(key)) {
          flushPersist();
          persistence.broadcast?.(key, null);
          notify('clear', key);
        }
        return;
      }
      const isNew = !map.has(key);
      map.set(key, norm);
      if (isNew) evict();
      schedulePersist();
      persistence.broadcast?.(key, norm);
      notify('set', key);
    },
    clear(key) {
      if (key !== FEEDBACK_DRAFT_KEY && map.delete(key)) {
        flushPersist();
        persistence.broadcast?.(key, null);
        notify('clear', key);
      }
    },
    snapshot,
    setLimit(next) {
      limit = Math.max(1, Math.min(DEFAULT_DRAFT_LIMIT, Math.trunc(next)));
      const before = map.size;
      evict();
      if (map.size !== before) { flushPersist(); notify('evict'); }
    },
    flush() {
      if (saveTimer !== undefined) flushPersist();
    },
    clearMemory() {
      epoch++;
      if (saveTimer !== undefined) { clearTimeout(saveTimer); saveTimer = undefined; }
      map.clear();
      notify('purge');
    },
    subscribe(fn) {
      subs.add(fn);
      return () => { subs.delete(fn); };
    },
    async hydrateAsync(activeFocusedKey) {
      const myEpoch = epoch;
      const loaded = await persistence.loadAsync?.();
      if (!loaded || myEpoch !== epoch) return;
      const locked = activeFocusedKey();
      let changed = false;
      for (const [k, raw] of Object.entries(loaded)) {
        if (k === FEEDBACK_DRAFT_KEY || k === locked) continue;
        const norm = normalizeDraft(raw);
        if (!norm) continue;
        const cur = map.get(k);
        if (!cur || norm.updatedMs > cur.updatedMs) {
          map.set(k, norm);
          changed = true;
          opts.onRemoteUpdate?.(k, norm);
        }
      }
      if (changed) {
        evict();
        flushPersist();
        notify('hydrate');
      }
    },
    dispose() {
      if (saveTimer !== undefined) flushPersist();
      offRemote?.();
      subs.clear();
    },
  };
}

function isUnackedBlobUploadFor(entry: OutboxEntry, blobId: string): boolean {
  if (entry.action?.kind !== ACTION_BLOB_UPLOAD || entry.status === 'acked') return false;
  return entry.action.payload['blobId'] === blobId || (entry.blobRefs?.includes(blobId) ?? false);
}

/** Finds unacked `blob.upload` op IDs and matching pinned blob IDs for `blobIds`. */
function findPendingBlobUploads(
  outbox: readonly OutboxEntry[],
  blobIds: readonly string[],
): { readonly opIds: readonly string[]; readonly blobRefs: readonly string[] } {
  const want = new Set(blobIds.filter((id) => BLOB_ID_RE.test(id)));
  if (want.size === 0) return { opIds: [], blobRefs: [] };
  const opIds = new Set<string>();
  const blobRefs = new Set<string>();
  for (const entry of outbox) {
    if (entry.action?.kind !== ACTION_BLOB_UPLOAD || entry.status === 'acked') continue;
    for (const id of want) {
      if (isUnackedBlobUploadFor(entry, id)) {
        opIds.add(entry.clientOpId);
        blobRefs.add(id);
      }
    }
  }
  return { opIds: [...opIds], blobRefs: [...blobRefs] };
}

/** Ensures a single active `blob.upload` outbox entry exists for a staged attachment. */
async function ensureBlobUploadOp(
  state: Pick<StateController, 'outbox' | 'enqueue'>,
  att: OmniboxAttachment,
): Promise<OutboxEntry> {
  const existing = state.outbox.peek().find(
    (e) => (e.status === 'queued' || e.status === 'inflight') && isUnackedBlobUploadFor(e, att.blobId),
  );
  if (existing) return existing;
  return state.enqueue({
    clientOpId: mintClientOpId(),
    door: 'two-way',
    ops: [],
    action: {
      kind: ACTION_BLOB_UPLOAD,
      payload: {
        blobId: att.blobId,
        filename: att.name,
        mime: att.mime,
        size: att.size,
      },
    },
    blobRefs: [att.blobId],
    mergePolicy: 'additive',
    quiet: true,
    label: `Upload ${att.name}`.slice(0, 60),
  });
}

/** Stages a device file in `blobs[sha256]` pinned to `draft:<draftKey>` and enqueues `blob.upload`. */
export async function stageDraftAttachment(opts: {
  readonly state: Pick<StateController, 'outbox' | 'enqueue'>;
  readonly cache: Pick<OfflineCache, 'stageBlob' | 'releaseBlobPin'>;
  readonly file: Blob & { readonly name?: string };
  readonly draftKey: string;
  readonly maxBytes?: number;
}): Promise<OmniboxAttachment> {
  const pinRef = draftBlobPinRef(opts.draftKey);
  const filename = opts.file.name || 'attachment';
  const rec = await opts.cache.stageBlob(opts.file, {
    pinRef,
    filename,
    mime: opts.file.type || 'application/octet-stream',
    maxBytes: opts.maxBytes ?? MAX_ATTACHMENT_BYTES,
  });
  const att: OmniboxAttachment = Object.freeze({
    blobId: rec.id,
    name: rec.filename,
    mime: rec.mime,
    size: rec.size,
  });
  try {
    await ensureBlobUploadOp(opts.state, att);
  } catch (err) {
    await opts.cache.releaseBlobPin(rec.id, pinRef).catch(() => undefined);
    throw err;
  }
  return att;
}

/** Re-enqueues `blob.upload` for any still-staged draft attachment lacking an active upload op before send. */
export async function prepareStagedAttachmentsForSend(
  state: Pick<StateController, 'outbox' | 'enqueue'>,
  cache: Pick<OfflineCache, 'getBlob'>,
  attachments: readonly OmniboxAttachment[],
): Promise<void> {
  for (const att of attachments) {
    if (!BLOB_ID_RE.test(att.blobId)) continue;
    const rec = await cache.getBlob(att.blobId);
    if (rec?.state === 'staged') {
      await ensureBlobUploadOp(state, att);
    }
  }
}

/** Drops `draft:<draftKey>` pins after a message send has transferred pins to `op:<clientOpId>`. */
export async function releaseDraftAttachmentPins(
  cache: Pick<OfflineCache, 'releaseBlobPin'>,
  drafts: Pick<DraftStore, 'get'>,
  draftKey: string,
  attachments: readonly OmniboxAttachment[],
): Promise<void> {
  const pinRef = draftBlobPinRef(draftKey);
  const stillHeld = new Set(drafts.get(draftKey).attachments.map((a) => a.blobId));
  for (const att of attachments) {
    if (!BLOB_ID_RE.test(att.blobId) || stillHeld.has(att.blobId)) continue;
    await cache.releaseBlobPin(att.blobId, pinRef).catch(() => undefined);
  }
}

/** Drops `draft:<draftKey>` on chip removal and cancels an orphaned unsent `blob.upload` (deleting staged bytes). */
export async function removeStagedDraftAttachment(
  state: Pick<StateController, 'outbox' | 'cancelQueued'>,
  cache: Pick<OfflineCache, 'getBlob' | 'releaseBlobPin'>,
  drafts: Pick<DraftStore, 'snapshot'>,
  draftKey: string,
  blobId: string,
): Promise<void> {
  if (!BLOB_ID_RE.test(blobId)) return;
  await cache.releaseBlobPin(blobId, draftBlobPinRef(draftKey)).catch(() => undefined);
  const snap = drafts.snapshot();
  for (const d of Object.values(snap)) {
    if (d.attachments.some((a) => a.blobId === blobId)) return;
  }
  const rec = await cache.getBlob(blobId).catch(() => null);
  if (rec && rec.pinRefs.some((p) => p.startsWith('draft:'))) return;
  for (const entry of state.outbox.peek()) {
    if (entry.status === 'queued' && entry.attempts === 0 && isUnackedBlobUploadFor(entry, blobId)) {
      await state.cancelQueued(entry.clientOpId).catch(() => undefined);
    }
  }
}

export function isRetryableUploadError(err: unknown): boolean {
  if (!err || typeof err !== 'object') return false;
  const rec = err as { readonly name?: unknown; readonly status?: unknown; readonly code?: unknown; readonly message?: unknown };
  if (rec.name === 'AbortError' || rec.code === OFFLINE_ONE_WAY_CODE) return false;
  if (typeof rec.status === 'number') {
    return rec.status === 0 || rec.status === 408 || rec.status === 429 || rec.status >= 500;
  }
  if (err instanceof TypeError) return true;
  const msg = typeof rec.message === 'string' ? rec.message : '';
  return /network|failed to fetch|offline|load failed/i.test(msg);
}

/** Outbox executor for content-addressed `blob.upload` actions (verifies `res.id === sha256`). */
export function createBlobUploadExecutor(opts: {
  readonly uploadBlob: (file: File, signal?: AbortSignal) => Promise<OmniboxAttachment>;
  readonly getLastSeq: () => number;
}): OutboxActionExecutor {
  return async (entry, ctx): Promise<TransportCommitResult> => {
    const p = entry.action?.payload;
    const blobId = typeof p?.['blobId'] === 'string' ? p['blobId'] : (entry.blobRefs?.[0] ?? '');
    if (!BLOB_ID_RE.test(blobId)) {
      return { ok: false, kind: 'validation', message: 'Invalid staged blob id.' };
    }
    const rec = await ctx.getBlob(blobId);
    if (!rec) {
      return { ok: false, kind: 'validation', message: 'Staged attachment missing from local storage.' };
    }
    const filename = typeof p?.['filename'] === 'string' && p['filename'] ? p['filename'] : (rec.filename || 'attachment');
    const mime = typeof p?.['mime'] === 'string' && p['mime'] ? p['mime'] : (rec.mime || 'application/octet-stream');
    const file = new File([rec.data], filename, { type: mime });
    try {
      const uploaded = await opts.uploadBlob(file, ctx.signal);
      if (uploaded.blobId !== blobId) {
        return { ok: false, kind: 'validation', message: `Uploaded blob digest mismatch (expected ${blobId}).` };
      }
      return { ok: true, headSeq: opts.getLastSeq(), clientOpId: entry.clientOpId };
    } catch (err) {
      const meta = (err && typeof err === 'object' ? err : {}) as {
        readonly status?: unknown;
        readonly retryAfterMs?: unknown;
      };
      const status = typeof meta.status === 'number' ? meta.status : undefined;
      const retryAfterMs = typeof meta.retryAfterMs === 'number' ? meta.retryAfterMs : undefined;
      const message = err instanceof Error ? err.message : String(err);
      if (status === 401) return { ok: false, kind: 'auth_required', message, sent: true };
      if (status === 403) return { ok: false, kind: 'permission', message };
      if (ctx.signal.aborted || isRetryableUploadError(err)) {
        return {
          ok: false,
          kind: status && status >= 500 ? 'backend' : 'network',
          message,
          sent: true,
          ...(retryAfterMs !== undefined ? { retryAfterMs } : {}),
        };
      }
      return { ok: false, kind: 'validation', message };
    }
  };
}

/** Enqueues a fallback `reply.send` action onto the unified `ui/core` outbox (when `swarm` is disabled). */
export async function enqueueReplySend(
  state: Pick<StateController, 'outbox' | 'enqueue'>,
  input: {
    readonly target: WorkbenchOmniboxTarget;
    readonly body: string;
    readonly mentions: readonly string[];
    readonly attachments: readonly OmniboxAttachment[];
    readonly clientOpId?: string;
    readonly channel?: string;
    readonly sourceView?: string;
    readonly storeId?: string;
    readonly storeUid?: string;
  },
): Promise<OutboxEntry> {
  const sourceView = parseOptionalSourceView(input.sourceView);
  const channel = parseOptionalChannelId(input.channel);
  const clientOpId = input.clientOpId?.trim() || mintClientOpId();
  const outbox = state.outbox.peek();
  const { opIds, blobRefs } = findPendingBlobUploads(outbox, input.attachments.map((a) => a.blobId));
  const deps = new Set<string>(opIds);
  const replyTo = input.target.kind === 'thread'
    ? input.target.threadId.trim()
    : (input.target.kind === 'task' ? (input.target.threadId?.trim() ?? '') : '');
  for (const e of outbox) {
    if (e.clientOpId === clientOpId || e.status === 'acked') continue;
    if (replyTo) {
      if (e.clientOpId === replyTo || `msg-${e.clientOpId}` === replyTo) deps.add(e.clientOpId);
      else if (e.ops.some((op) => 'PutNode' in op && op.PutNode.id === replyTo)) deps.add(e.clientOpId);
    }
    if (channel && channel !== DEFAULT_COMPOSER_CHANNEL && e.action?.kind === 'channel.create') {
      const name = typeof e.action.payload['name'] === 'string' ? e.action.payload['name'].trim().toLowerCase() : '';
      if (name === channel) deps.add(e.clientOpId);
    }
  }
  const targetJson: JsonObject = input.target.kind === 'thread'
    ? { kind: 'thread', threadId: input.target.threadId, shortId: input.target.shortId }
    : input.target.kind === 'task'
      ? { kind: 'task', taskId: input.target.taskId, threadId: input.target.threadId, shortId: input.target.shortId }
      : { kind: 'omni' };
  const attJson: JsonObject[] = input.attachments.map((a) => ({
    blobId: a.blobId,
    name: a.name,
    mime: a.mime,
    size: a.size,
  }));
  const storeId = normalizeSpaceId(input.storeId);
  const storeUid = normalizeDraftMetaId(input.storeUid);
  return state.enqueue({
    clientOpId,
    door: 'two-way',
    ops: [],
    ...(deps.size > 0 ? { dependsOn: [...deps] } : {}),
    ...(blobRefs.length > 0 ? { blobRefs } : {}),
    mergePolicy: 'additive',
    action: {
      kind: ACTION_REPLY_SEND,
      payload: {
        target: targetJson,
        body: input.body,
        mentions: [...input.mentions],
        attachments: attJson,
        ...(channel !== undefined ? { channel } : {}),
        ...(sourceView !== undefined ? { sourceView } : {}),
        ...(storeId ? { storeId } : {}),
        ...(storeUid ? { storeUid } : {}),
      },
    },
    label: input.body.trim().slice(0, 60) || 'Message',
  });
}

/** Outbox executor for fallback `reply.send` actions (`POST /api/reply`). */
export function createReplySendExecutor(opts: {
  readonly commit: (record: OutboxRecord, signal?: AbortSignal) => Promise<CommitReplyOutcome>;
  readonly getLastSeq: () => number;
  readonly onCommitted?: (record: OutboxRecord, messageId: string) => void;
  readonly onFailed?: (record: OutboxRecord) => void;
}): OutboxActionExecutor {
  return async (entry, ctx): Promise<TransportCommitResult> => {
    const rec = normalizeReplyPayload(entry.clientOpId, entry.action?.payload, entry.createdAt, 'sending');
    if (!rec) return { ok: false, kind: 'validation', message: 'Invalid reply.send payload.' };
    let res: CommitReplyOutcome;
    try {
      res = await opts.commit(rec, ctx.signal);
    } catch (err) {
      return {
        ok: false,
        kind: 'network',
        message: err instanceof Error ? err.message : 'Network error',
        sent: true,
      };
    }
    if (ctx.signal.aborted) {
      return { ok: false, kind: 'network', message: !res.ok ? res.message : 'Request timed out', sent: true };
    }
    if (res.ok) {
      opts.onCommitted?.(rec, res.messageId);
      return {
        ok: true,
        headSeq: typeof res.seq === 'number' && Number.isSafeInteger(res.seq) ? res.seq : opts.getLastSeq(),
        clientOpId: entry.clientOpId,
        ...(res.deduped !== undefined ? { deduped: res.deduped } : {}),
      };
    }
    if (res.status === 401) return { ok: false, kind: 'auth_required', message: res.message, sent: true };
    if (res.code === 'E_OP_UNKNOWN') return { ok: false, kind: 'unknown', code: res.code, message: res.message, sent: true };
    if (res.retryable) {
      return {
        ok: false,
        kind: res.status === 0 ? 'network' : 'backend',
        message: res.message,
        sent: true,
        ...(res.code ? { code: res.code } : {}),
        ...(res.retryAfterMs !== undefined ? { retryAfterMs: res.retryAfterMs } : {}),
      };
    }
    const kind = res.status === 403
      ? 'permission'
      : (res.code === 'E_IDEMPOTENCY_MISMATCH' ? 'idempotency' : 'validation');
    opts.onFailed?.(Object.freeze({ ...rec, status: 'failed', error: res.message }));
    return { ok: false, kind, message: res.message, ...(res.code ? { code: res.code } : {}) };
  };
}

export interface WorkbenchOmniboxOptions {
  readonly view: ReadonlySignal<string>;
  readonly thread: ReadonlySignal<string>;
  readonly defaultChannel?: ReadonlySignal<string>;
  readonly task?: ReadonlySignal<string>;
  readonly taskThreadId?: ReadonlySignal<string | null>;
  readonly taskLabel?: ReadonlySignal<string>;
  readonly taskReplyCommandId?: ReadonlySignal<string>;
  readonly drawerOpen?: ReadonlySignal<boolean>;
  readonly contextPrefill?: ReadonlySignal<string>;
  readonly chipDismissed: Signal<boolean>;
  readonly drafts: DraftStore;
  readonly omniDraftKey?: ReadonlySignal<string>;
  readonly getDraftOrigin?: (target: WorkbenchOmniboxTarget, key: string) => OmniboxDraftOrigin | undefined;
  readonly offline?: ReadonlySignal<boolean>;
  readonly dispatcher: Dispatcher;
  readonly keyEngine: KeyEngine;
  readonly state: UiState;
  readonly slashAliases: readonly SlashAliasSpec[] | ReadonlySignal<readonly SlashAliasSpec[]>;
  readonly focusChoices?: ReadonlySignal<readonly FocusStepChoice[]>;
  /** Live plugin-owned composer contribution (`null` degrades cleanly to `data-composer-mode="commands"`). */
  readonly composer?: ReadonlySignal<WorkbenchComposerContribution | null>;
  /** True while an enabled, unsettled first-party composer candidate plugin awaits lazy activation. */
  readonly composerPending?: ReadonlySignal<boolean>;
  /** Single-flight lazy activator for deferred composer candidate plugins (called only on interaction). */
  readonly ensureComposer?: () => Promise<boolean>;
  /** Single-flight lazy activator for deferred `[ui.omnibox]` plugins on non-empty `/` queries or unknown slash submit. */
  readonly ensurePlugins?: () => Promise<boolean> | undefined;
  /** Optional bounded one-shot channel hydration wait after lazy composer activation. */
  readonly ensureChannelsReady?: () => Promise<void> | null;
  readonly getPageTitle?: (pageId: string) => string | undefined;
  readonly isPluginDisabled?: (plugin: string) => boolean;
  readonly getMentionCandidates: (target?: MentionScopeTarget) => readonly MentionCandidate[];
  readonly getChannelAcl?: (storeId: string, channel: string) => MentionChannelAcl | null | undefined;
  readonly onSharePromote?: (req: {
    readonly body: string;
    readonly channel?: string;
    readonly toSpaceId: string;
    readonly attachments: readonly OmniboxAttachment[];
  }) => Promise<void> | void;
  readonly extraProviders: ReadonlySignal<readonly OmniboxProvider[]>;
  readonly attachmentSources?: ReadonlySignal<readonly OmniboxAttachmentSource[]>;
  readonly attachmentClient?: OmniboxAttachmentClient;
  readonly uploadAttachment: (file: File, draftKey?: string, signal?: AbortSignal) => Promise<OmniboxAttachment>;
  readonly onRemoveAttachment?: (att: OmniboxAttachment, draftKey: string) => void;
  readonly onPrepareSendAttachments?: (atts: readonly OmniboxAttachment[], draftKey: string) => Promise<void>;
  readonly onSentAttachments?: (atts: readonly OmniboxAttachment[], draftKey: string) => void;
  readonly onRestoreAttachments?: (atts: readonly OmniboxAttachment[], draftKey: string) => void;
  readonly jumpToTarget?: (pageId: string, detailId?: string, channel?: string) => void;
  /** Shared Spaces context for audience indicator, (storeId, targetId) draft keys, and /space switcher. */
  readonly spaces?: ReadonlySignal<readonly SpaceInfo[]>;
  readonly linkedWorkbenches?: ReadonlySignal<readonly LinkedWorkbenchInfo[]>;
  readonly activeSpaceId?: ReadonlySignal<string>;
  readonly targetSpace?: ReadonlySignal<OmniboxSpaceContext>;
  readonly primaryStoreId?: string;
  readonly onSwitchSpace?: (storeId: string) => void;
  readonly onOpenSpacePicker?: (anchor: HTMLElement) => void;
  readonly onOpenLinkedWorkbench?: (link: LinkedWorkbenchInfo) => void;
  /** Optional handler invoked when selecting a Cloud Command Palette item. */
  readonly onCloudAction?: (action: OmniboxCloudAction) => void | Promise<void>;
  /** Pre-mounted dock elements adopted in place when upgrading from `omnibox_bar.ts`. */
  readonly existing?: {
    readonly wrap: HTMLDivElement;
    readonly box: ImpOmnibox;
    readonly files?: readonly File[];
  };
  readonly signal: AbortSignal;
}

export type OmniboxCloudAction =
  | 'launch'
  | 'settings'
  | 'parity'
  | 'connect'
  | 'mirror'
  | 'cutover'
  | 'rollback'
  | 'providers';

export interface CloudCommandSpec {
  readonly action: OmniboxCloudAction;
  readonly id: string;
  readonly label: string;
  readonly description: string;
  readonly icon: string;
  readonly door?: 'one-way' | 'two-way';
  readonly keywords: readonly string[];
}

export const CLOUD_COMMAND_SPECS: readonly CloudCommandSpec[] = [
  {
    action: 'launch',
    id: 'cloud-cmd:launch',
    label: 'Set up on Cloud (Free Tier)',
    description: 'Launch on AWS, GCP, or Azure Free Tier with zero SSH',
    icon: 'upload',
    keywords: ['cloud', 'setup', 'set up', 'free tier', 'aws', 'gcp', 'azure', 'deploy', 'cloud: set up on cloud'],
  },
  {
    action: 'settings',
    id: 'cloud-cmd:settings',
    label: 'Cloud & Migration Settings',
    description: 'Open instance health, egress meter, mirror, and migration controls',
    icon: 'settings',
    keywords: ['cloud', 'migration', 'settings', 'egress', 'health'],
  },
  {
    action: 'parity',
    id: 'cloud-cmd:parity',
    label: 'Check Cloud Health & Parity',
    description: 'Refresh cloud health and verify 7-section SHA-256 state parity',
    icon: 'check-circle',
    keywords: ['cloud', 'health', 'parity', 'sha-256', 'verify', 'cloud: verify state parity'],
  },
  {
    action: 'connect',
    id: 'cloud-cmd:connect',
    label: 'Cloud: Connect Cloud Target',
    description: 'Probe and connect a Tailscale URL, pairing link, or Postgres DSN',
    icon: 'link',
    keywords: ['cloud', 'connect', 'target', 'pair', 'pairing', 'tailscale'],
  },
  {
    action: 'mirror',
    id: 'cloud-cmd:mirror',
    label: 'Cloud: Start Live State Mirror',
    description: 'Start or resume streaming state replication to the target',
    icon: 'refresh-cw',
    door: 'one-way',
    keywords: ['cloud', 'mirror', 'replicate', 'sync', 'state'],
  },
  {
    action: 'cutover',
    id: 'cloud-cmd:cutover',
    label: 'Cloud: Cutover to Mirrored Target',
    description: 'Plan and confirm atomic cutover once SHA-256 parity is verified',
    icon: 'arrow-right',
    door: 'one-way',
    keywords: ['cloud', 'cutover', 'migrate', 'promote'],
  },
  {
    action: 'rollback',
    id: 'cloud-cmd:rollback',
    label: 'Cloud: Roll Back State Migration',
    description: 'Restore the previous instance via source-resume or freeze-reverse',
    icon: 'alert-triangle',
    door: 'one-way',
    keywords: ['cloud', 'rollback', 'roll back', 'restore', 'migration'],
  },
  {
    action: 'providers',
    id: 'cloud-cmd:providers',
    label: 'Cloud: Authenticate Provider',
    description: 'Sign in via API key, device-code, or loopback OAuth callback',
    icon: 'lock',
    keywords: ['cloud', 'authenticate', 'provider', 'oauth', 'auth', 'api key'],
  },
];

/** Builds filtered Command Palette (`>`) items for Cloud setup & migration (`specs/cloud.md` §6.2). */
export function buildCloudCommandItems(
  query: string,
  onSelect: (action: OmniboxCloudAction) => void,
): OmniboxItem[] {
  const q = query.trim().toLowerCase();
  const out: OmniboxItem[] = [];
  for (const spec of CLOUD_COMMAND_SPECS) {
    if (q) {
      const hit = spec.label.toLowerCase().includes(q)
        || spec.description.toLowerCase().includes(q)
        || spec.keywords.some((k) => k.includes(q));
      if (!hit) continue;
    }
    out.push({
      id: spec.id,
      label: spec.label,
      description: spec.description,
      category: 'Cloud',
      icon: spec.icon,
      ...(spec.door ? { door: spec.door } : {}),
      keywords: [...spec.keywords],
      scoreBoost: q ? 25 : 10,
      onSelect: () => onSelect(spec.action),
    });
  }
  return out;
}

export interface MountedWorkbenchOmnibox {
  readonly target: ReadonlySignal<WorkbenchOmniboxTarget>;
  readonly element: ImpOmnibox;
  focus(selectIfFocused?: boolean): void;
  restoreTransientDraft(): void;
  insertMention(handle: string): void;
  getMentionFilter(): MentionQuickFilter;
  setMentionFilter(filter: MentionQuickFilter): void;
  restoreDraft(
    target: WorkbenchOmniboxTarget,
    body: string,
    attachments: readonly OmniboxAttachment[],
    channelOverride?: string,
    extras?: RestoreDraftExtras,
  ): void;
  getDraftValue(): string;
  getActiveDraftKey(): string;
  flushActiveDraft(): void;
  activateDraft(key: string, focus?: boolean): void;
  clearDraftOverride(): void;
  resetActiveDraft(key?: string): void;
  isKeyFocused(key: string): boolean;
  syncRemoteDraft(key: string): void;
  prefetchAttachmentRecents(): void;
  releaseWarmAttachmentPreviews(): void;
  resetAttachmentRecents(): void;
}

export function mountWorkbenchOmnibox(hostEl: HTMLElement, opts: WorkbenchOmniboxOptions): MountedWorkbenchOmnibox {
  defineOmnibox();
  defineBadge();
  defineIcon();
  defineSpinner();

  const doc = hostEl.ownerDocument;
  const unbindHost = bindOmniboxHost({
    dispatcher: opts.dispatcher,
    keyEngine: opts.keyEngine,
    state: opts.state,
    signal: opts.signal,
  });
  opts.signal.addEventListener('abort', unbindHost, { once: true });

  const target = computed(() => {
    const comp = opts.composer ? opts.composer.value : null;
    const pend = Boolean(opts.composer && !comp && opts.composerPending?.value);
    if (opts.composer && !comp && !pend) return OMNI_TARGET;
    const onCompPage = !comp || opts.view.value === comp.targetPageId;
    return resolveOmniboxTarget(
      onCompPage ? opts.thread.value : '',
      opts.chipDismissed.value,
      opts.task?.value ?? '',
      opts.taskThreadId?.value ?? null,
    );
  });
  const adopted = opts.existing;
  const wrap = adopted?.wrap ?? doc.createElement('div');
  wrap.className = 'imp-wb-omnibox';
  wrap.dataset['widget'] = 'workbench.omnibox';

  const box = adopted?.box ?? (doc.createElement('imp-omnibox') as ImpOmnibox);
  const preVal = adopted ? (box.value ?? '') : '';
  const preInp = adopted ? box.inputElement : null;
  const preFocused = Boolean(preInp && doc.activeElement === preInp);
  const preSel: readonly [number, number] | null = preInp
    ? [preInp.selectionStart ?? preVal.length, preInp.selectionEnd ?? preVal.length]
    : null;
  const preOpen = Boolean(adopted && box.popupOpen);
  const prePageSearch = Boolean(adopted && box.hasAttribute('data-page-search'));
  box.id = 'workbench-omnibox';
  box.mode = 'dock';
  box.dataset['preserveDraft'] = 'true';
  box.setAttribute('aria-label', 'Omnibox');

  const meta = mkOmniEl(doc, 'div', 'imp-wb-omnibox-meta');
  meta.hidden = true;

  const filesEl = mkOmniEl(doc, 'div', 'imp-wb-omnibox-files', 'attachments');
  filesEl.hidden = true;

  const hintEl = mkOmniEl(doc, 'span', 'imp-wb-omnibox-hint', 'command-hint');
  hintEl.setAttribute('role', 'status');
  hintEl.hidden = true;

  const queueBadge = doc.createElement('imp-badge') as ImpBadge;
  queueBadge.className = 'imp-wb-omnibox-queue';
  queueBadge.dataset['part'] = 'offline-queue';
  queueBadge.size = 'sm';
  queueBadge.tone = 'warn';
  queueBadge.hidden = true;

  const audienceBtn = mkOmniEl(doc, 'button', 'imp-wb-audience', 'audience-pill');
  audienceBtn.hidden = true;
  const audienceIcon = doc.createElement('imp-icon') as ImpIcon;
  audienceIcon.name = 'users';
  audienceIcon.size = 'sm';
  const audienceLabel = doc.createElement('span');
  audienceBtn.append(audienceIcon, audienceLabel);
  audienceBtn.addEventListener('click', () => {
    if (opts.onOpenSpacePicker) opts.onOpenSpacePicker(audienceBtn);
    else opts.onSwitchSpace?.(opts.primaryStoreId ?? PRIMARY_SPACE_ID);
  }, { signal: opts.signal });

  const sendWaitEl = mkOmniEl(doc, 'span', 'imp-wb-send-pending', 'send-pending');
  sendWaitEl.setAttribute('role', 'status');
  sendWaitEl.setAttribute('aria-live', 'polite');
  sendWaitEl.hidden = true;
  const sendWaitLabel = mkOmniEl(doc, 'span', 'imp-wb-send-pending-label');
  const sendWaitCancel = mkOmniEl(doc, 'button', 'imp-wb-send-pending-cancel', 'send-pending-cancel');
  sendWaitCancel.setAttribute('aria-label', 'Cancel pending send');
  sendWaitCancel.textContent = 'Cancel';
  sendWaitEl.append(sendWaitLabel, sendWaitCancel);

  meta.append(audienceBtn, filesEl, sendWaitEl, hintEl, queueBadge);
  if (adopted && box.parentNode === wrap && wrap.parentNode === hostEl) {
    wrap.append(meta);
  } else {
    wrap.append(box, meta);
    hostEl.replaceChildren(wrap);
  }

  const resolveKey = (t: WorkbenchOmniboxTarget, ok = opts.omniDraftKey?.peek() || 'omni'): string => {
    const raw = t.kind === 'omni' ? ok : targetKey(t);
    const sid = opts.targetSpace?.peek().id;
    return sid ? scopeDraftKey(sid, raw, opts.primaryStoreId) : raw;
  };
  let activeKey = resolveKey(target.peek());
  let lastRouteKey = activeKey;
  let overrideKey: string | null = null;
  const pendingOriginByKey = new Map<string, OmniboxDraftOrigin>();
  const pendingOverrideByKey = new Map<string, string>();
  let channelOverride: string | null = null;
  const notePendingOrigin = (k: string): void => {
    if (k === activeKey && channelOverride && !pendingOverrideByKey.has(k)) {
      pendingOverrideByKey.set(k, channelOverride);
    }
    if (pendingOriginByKey.has(k) || opts.drafts.get(k).origin) return;
    const o = opts.getDraftOrigin?.(target.peek(), k);
    if (o) pendingOriginByKey.set(k, o);
  };
  let attachments: OmniboxAttachment[] = [];
  let savedSel: [number, number] = [0, 0];
  let pendingDraftSel: [number, number] | null = null;
  let preSlashText: string | null = null;
  let activePrefill = '';
  let lastContextPrefill = '';
  let syncingTarget = false;

  const readSlashAliases = (): readonly SlashAliasSpec[] =>
    Array.isArray(opts.slashAliases)
      ? opts.slashAliases
      : (opts.slashAliases as ReadonlySignal<readonly SlashAliasSpec[]>).value;
  const peekSlashAliases = (): readonly SlashAliasSpec[] =>
    Array.isArray(opts.slashAliases)
      ? opts.slashAliases
      : (opts.slashAliases as ReadonlySignal<readonly SlashAliasSpec[]>).peek();
  const findSlashAlias = (name: string): SlashAliasSpec | undefined => {
    const key = name.toLowerCase();
    for (const a of peekSlashAliases()) {
      if (a.slash.toLowerCase() !== key) continue;
      if (a.requiresPlugin && opts.isPluginDisabled?.(a.requiresPlugin)) continue;
      return a;
    }
    return undefined;
  };
  const peekComposer = (): WorkbenchComposerContribution | null =>
    opts.composer ? opts.composer.peek() : null;
  const peekDefaultChannel = (): string =>
    normalizeChannelId(opts.defaultChannel?.peek()) ?? DEFAULT_COMPOSER_CHANNEL;
  const readKnownChannels = (comp: WorkbenchComposerContribution | null | undefined): readonly WorkbenchComposerChannel[] =>
    normalizeKnownChannels(comp?.getChannels?.());
  const isComposerPending = (): boolean =>
    opts.composer !== undefined && opts.composer.peek() === null && Boolean(opts.composerPending?.peek());
  const isCommandsOnlyMode = (): boolean =>
    opts.composer !== undefined && opts.composer.peek() === null && !opts.composerPending?.peek();
  let composerWaitInflight: Promise<void> | null = null;
  let settleDeferredComposerRef: (() => void) | null = null;
  const requestComposer = (): void => {
    if (!opts.ensureComposer || opts.signal.aborted || composerWaitInflight || !isComposerPending()) return;
    const p = opts.ensureComposer().then(() => undefined, () => undefined).finally(() => {
      if (composerWaitInflight === p) composerWaitInflight = null;
      settleDeferredComposerRef?.();
    });
    composerWaitInflight = p;
  };
  const attachmentsAllowed = (): boolean => {
    const comp = peekComposer();
    return comp !== null && comp.supportsAttachments !== false;
  };
  const canAcceptAttachments = (): boolean => attachmentsAllowed() || isComposerPending();
  const effectiveAttachmentSources = opts.attachmentSources
    ? computed<readonly OmniboxAttachmentSource[]>(() => {
        const comp = opts.composer ? opts.composer.value : undefined;
        const pend = opts.composer !== undefined && comp === null && Boolean(opts.composerPending?.value);
        if (opts.composer !== undefined && !pend && (!comp || comp.supportsAttachments === false)) return [];
        return opts.attachmentSources!.value;
      })
    : undefined;

  const syncMetaVisibility = (): void => {
    let allHidden = true;
    for (const child of Array.from(meta.children)) {
      if (!(child as HTMLElement).hidden) {
        allHidden = false;
        break;
      }
    }
    meta.hidden = allHidden;
  };

  const setHint = (msg: string): void => {
    hintEl.textContent = msg;
    hintEl.hidden = msg.length === 0;
    syncMetaVisibility();
  };

  const syncAudienceUi = (commandsOnly: boolean): void => {
    const ts = opts.targetSpace?.peek();
    if (!commandsOnly && ts?.isShared) {
      const lbl = `Shared \u00b7 ${ts.displayName}`;
      if (audienceLabel.textContent !== lbl) audienceLabel.textContent = lbl;
      audienceBtn.dataset['audience'] = 'shared';
      audienceBtn.dataset['storeId'] = ts.id;
      audienceBtn.setAttribute('aria-label', `Posting to ${lbl}. Switch space`);
      audienceBtn.title = `Posting to ${lbl}`;
      audienceBtn.hidden = false;
    } else {
      audienceBtn.hidden = true;
      delete audienceBtn.dataset['audience'];
      delete audienceBtn.dataset['storeId'];
    }
    syncMetaVisibility();
  };

  interface PendingAttachment {
    readonly localId: string;
    readonly originKey: string;
    readonly kind: 'file' | 'recent';
    readonly name: string;
    readonly mime: string;
    readonly size: number;
    readonly order: number;
    readonly file?: File;
    readonly recent?: OmniboxRecentAttachment;
    status: 'uploading' | 'failed';
    error?: string;
    errorCode?: string;
    errorReason?: string;
    retryable: boolean;
    ac: AbortController | null;
    cancelled: boolean;
  }

  interface ChipView {
    readonly key: string;
    readonly state: 'ready' | 'uploading' | 'failed';
    readonly order: number;
    readonly name: string;
    readonly mime: string;
    readonly size: number;
    readonly blobId?: string;
    readonly width?: number;
    readonly height?: number;
    readonly thumbUrl?: string;
    readonly localId?: string;
    readonly file?: File;
    readonly error?: string;
    readonly errorCode?: string;
    readonly errorReason?: string;
    readonly retryable: boolean;
    readonly onRemove: () => void;
    readonly onRetry?: () => void;
  }

  interface ChipNode {
    readonly el: ImpBadge;
    readonly thumb: HTMLSpanElement;
    readonly thumbIcon: ImpIcon;
    readonly spinner: ImpSpinner;
    readonly label: HTMLSpanElement;
    readonly retryBtn: HTMLButtonElement;
    readonly rm: HTMLButtonElement;
    mediaEl: HTMLImageElement | HTMLVideoElement | null;
    previewSourceKey: string;
    previewAc: AbortController | null;
    releasePreview: (() => void) | null;
    onRemove: () => void;
    onRetry: (() => void) | null;
    dispose(): void;
  }

  interface PendingSend {
    target: WorkbenchOmniboxTarget;
    readonly taskReplyCommandId?: string;
    readonly sourceView?: string;
    readonly returnTo?: Readonly<Record<string, string>>;
    composeSlash?: boolean;
    channel?: string;
    channelOverride?: string;
    rawValue: string;
    awaiting?: 'composer' | 'channels';
    channelsChecked?: boolean;
    goFallback?: boolean;
  }

  let attOrderSeq = 0;
  let pendingSeq = 0;
  const uploadLimiter = createConcurrencyLimiter(MAX_CONCURRENT_ATTACHMENT_UPLOADS);
  const pendingByKey = new Map<string, PendingAttachment[]>();
  const pendingFilesByKey = new Map<string, File[]>();
  const readyOrderByKey = new Map<string, Map<string, number>>();
  const pendingSendByKey = new Map<string, PendingSend>();
  const failedComposeByKey = new Map<string, string>();
  const composeInFlightKeys = new Set<string>();
  const chipNodes = new Map<string, ChipNode>();
  let attachPickerRef: AttachmentPickerHandle | null = null;
  let flushPendingSendRef: ((key: string) => void) | null = null;

  const getPendingForKey = (key: string): PendingAttachment[] => pendingByKey.get(key) ?? [];
  const activePending = (): PendingAttachment[] => getPendingForKey(activeKey);
  const countUploadingForKey = (key: string): number =>
    getPendingForKey(key).filter((p) => p.status === 'uploading').length;
  const countBufferedFilesForKey = (key: string): number => pendingFilesByKey.get(key)?.length ?? 0;
  const countFailedForKey = (key: string): number =>
    getPendingForKey(key).filter((p) => p.status === 'failed').length;
  const hasSendableAttachments = (): boolean =>
    attachments.length > 0 || countUploadingForKey(activeKey) > 0 || countBufferedFilesForKey(activeKey) > 0;
  const hasAnyActiveAttachment = (): boolean =>
    attachments.length > 0 || activePending().length > 0 || countBufferedFilesForKey(activeKey) > 0;

  const getReadyCountForKey = (key: string): number =>
    key === activeKey ? attachments.length : opts.drafts.get(key).attachments.length;
  const isReadyInDraft = (key: string, blobId: string): boolean =>
    (key === activeKey ? attachments : opts.drafts.get(key).attachments).some((a) => a.blobId === blobId);
  const getTotalAttachmentCountForKey = (key: string): number =>
    getReadyCountForKey(key) + getPendingForKey(key).length + countBufferedFilesForKey(key);

  const ensureReadyOrder = (key: string, blobId: string, preferred?: number): number => {
    let map = readyOrderByKey.get(key);
    if (!map) {
      map = new Map<string, number>();
      readyOrderByKey.set(key, map);
    }
    if (preferred !== undefined) {
      map.set(blobId, preferred);
      return preferred;
    }
    const existing = map.get(blobId);
    if (existing !== undefined) return existing;
    const next = ++attOrderSeq;
    map.set(blobId, next);
    return next;
  };

  const getSelectedBlobIds = (): ReadonlySet<string> => {
    const ids = new Set<string>();
    for (const att of attachments) ids.add(att.blobId);
    for (const p of activePending()) {
      if (p.recent && p.status === 'uploading') ids.add(p.recent.blobId);
    }
    return ids;
  };

  const syncSendWaitUi = (): void => {
    const queued = pendingSendByKey.get(activeKey);
    const uploading = countUploadingForKey(activeKey);
    if (queued && (uploading > 0 || queued.awaiting)) {
      const msg = uploading > 0
        ? (uploading === 1
          ? 'Uploading 1 attachment\u2026 will send when ready'
          : `Uploading ${uploading} attachments\u2026 will send when ready`)
        : 'Preparing composer\u2026 will send when ready';
      if (sendWaitLabel.textContent !== msg) sendWaitLabel.textContent = msg;
      sendWaitEl.hidden = false;
    } else {
      sendWaitEl.hidden = true;
      sendWaitLabel.textContent = '';
    }
    syncMetaVisibility();
  };

  const cancelPendingSend = (key: string, reasonHint?: string): boolean => {
    if (!pendingSendByKey.delete(key)) return false;
    if (key === activeKey) {
      syncSendWaitUi();
      if (reasonHint) setHint(reasonHint);
    }
    return true;
  };

  sendWaitCancel.addEventListener('click', () => {
    cancelPendingSend(activeKey, 'Pending send canceled.');
    if (!shouldSuppressAutoFocus(doc.defaultView)) {
      box.inputElement?.focus({ preventScroll: true });
    }
  }, { signal: opts.signal });

  const isBareKnownGoWithAttachment = (): boolean => {
    if (!hasSendableAttachments() || isCommandsOnlyMode()) return false;
    const dir = parseChannelDirective(box.value, opts.contextPrefill?.peek() ?? '');
    if (!dir || dir.syntax !== 'go' || dir.hasSpace) return false;
    const comp = peekComposer();
    return Boolean(comp && findKnownChannel(dir.channel, readKnownChannels(comp)));
  };
  const matchSlash = (val: string): ParsedSlashCommand | null => matchSlashCommand(val, findSlashAlias);
  const isComposeSlashText = (val: string): boolean => {
    if (isCommandsOnlyMode() || box.hasAttribute('data-page-search')) return false;
    const s = matchSlash(val);
    return Boolean(s && s.name && findSlashAlias(s.name)?.compose);
  };
  const sendBtn = box.querySelector<HTMLButtonElement>('[data-part="send"]');
  const syncSendForAttachments = (): void => {
    if (!sendBtn) return;
    const hasText = box.value.trim().length > 0;
    const bareGoAtt = hasText && isBareKnownGoWithAttachment();
    const composeSlash = hasText && box.popupOpen && isComposeSlashText(box.value);
    if (hasText && !bareGoAtt && !composeSlash) return;
    const ready = !box.loading && (composeSlash || (hasSendableAttachments() && (!box.popupOpen || bareGoAtt)));
    if (sendBtn.disabled === ready) sendBtn.disabled = !ready;
    if (sendBtn.hasAttribute('data-ready') !== ready) sendBtn.toggleAttribute('data-ready', ready);
  };

  const clearChipPreview = (node: ChipNode): void => {
    node.previewAc?.abort();
    node.previewAc = null;
    if (node.mediaEl) {
      detachPreviewMedia(node.mediaEl);
      node.mediaEl.remove();
      node.mediaEl = null;
    }
    if (node.releasePreview) {
      const rel = node.releasePreview;
      node.releasePreview = null;
      rel();
    }
    node.previewSourceKey = '';
    delete node.thumb.dataset['hasMedia'];
  };

  const mountChipMedia = (
    node: ChipNode,
    kind: 'image' | 'video',
    url: string,
    release: () => void,
  ): void => {
    if (!isSafeBlobPreviewUrl(url, doc)) {
      release();
      return;
    }
    node.releasePreview = release;
    const media = createPreviewMediaEl(
      doc,
      kind,
      url,
      20,
      'imp-wb-attach-chip-media',
      () => {
        if (node.mediaEl === media) node.thumb.dataset['hasMedia'] = 'true';
      },
      () => {
        if (node.mediaEl === media) {
          detachPreviewMedia(media);
          media.remove();
          node.mediaEl = null;
          if (node.releasePreview) {
            const rel = node.releasePreview;
            node.releasePreview = null;
            rel();
          }
          delete node.thumb.dataset['hasMedia'];
        }
      },
    );
    node.mediaEl = media;
    node.thumb.insertBefore(media, node.spinner);
  };

  const createChipNode = (): ChipNode => {
    const el = doc.createElement('imp-badge') as ImpBadge;
    el.className = 'imp-wb-attach-chip';
    el.dataset['part'] = 'attachment-chip';
    el.size = 'sm';
    el.tone = 'neutral';

    const thumb = mkOmniEl(doc, 'span', 'imp-wb-attach-chip-thumb', 'attachment-thumb');
    thumb.setAttribute('aria-hidden', 'true');
    const thumbIcon = createIconEl(doc, 'file', 'sm');
    thumbIcon.className = 'imp-wb-attach-chip-icon';
    const spinner = doc.createElement('imp-spinner') as ImpSpinner;
    spinner.className = 'imp-wb-attach-chip-spinner';
    spinner.dataset['part'] = 'attachment-spinner';
    spinner.size = 'sm';
    spinner.delay = 120;
    spinner.label = 'Uploading';
    spinner.hidden = true;
    thumb.append(thumbIcon, spinner);

    const label = mkOmniEl(doc, 'span', 'imp-wb-attach-chip-label');

    const retryBtn = mkOmniEl(doc, 'button', 'imp-wb-chip-retry', 'attachment-retry');
    retryBtn.hidden = true;
    retryBtn.appendChild(createIconEl(doc, 'refresh-cw', 'sm'));

    const rm = mkOmniEl(doc, 'button', 'imp-wb-chip-remove', 'attachment-remove');
    rm.textContent = '\u00d7';

    el.append(thumb, label, retryBtn, rm);

    const node: ChipNode = {
      el,
      thumb,
      thumbIcon,
      spinner,
      label,
      retryBtn,
      rm,
      mediaEl: null,
      previewSourceKey: '',
      previewAc: null,
      releasePreview: null,
      onRemove: () => {},
      onRetry: null,
      dispose() {
        clearChipPreview(node);
        el.remove();
      },
    };
    retryBtn.addEventListener('click', () => node.onRetry?.());
    rm.addEventListener('click', () => node.onRemove());
    return node;
  };

  const ensureChipPreview = (node: ChipNode, view: ChipView): void => {
    const kind = classifyAttachmentPreviewKind(view.mime);
    if (!kind) {
      if (node.previewSourceKey) clearChipPreview(node);
      return;
    }
    // Preserve an already-mounted local object-URL preview across uploading -> ready with zero re-decode.
    if (node.mediaEl && node.previewSourceKey.startsWith('local:')) return;
    if (view.file && view.localId) {
      const srcKey = `local:${view.localId}`;
      if (node.previewSourceKey === srcKey) return;
      clearChipPreview(node);
      const lease = createLocalFilePreviewLease(view.file, kind, view.mime);
      node.previewSourceKey = srcKey;
      if (lease) mountChipMedia(node, lease.kind, lease.url, lease.release);
      return;
    }
    const acquire = opts.attachmentClient?.acquirePreview;
    if (view.blobId && BLOB_ID_RE.test(view.blobId) && acquire) {
      const srcKey = `blob:${view.blobId}`;
      if (node.previewSourceKey === srcKey) return;
      clearChipPreview(node);
      node.previewSourceKey = srcKey;
      const ac = new AbortController();
      node.previewAc = ac;
      void Promise.resolve()
        .then(() => acquire(
          {
            blobId: view.blobId!,
            name: view.name,
            mime: view.mime,
            size: view.size,
            ...(view.width !== undefined ? { width: view.width } : {}),
            ...(view.height !== undefined ? { height: view.height } : {}),
            ...(view.thumbUrl !== undefined ? { thumbUrl: view.thumbUrl } : {}),
          },
          ac.signal,
          { thumbWidth: RECENT_PREVIEW_THUMB_WIDTH, visible: true },
        ))
        .then((lease) => {
          if (!lease) return;
          if (ac.signal.aborted || opts.signal.aborted || node.previewAc !== ac) {
            lease.release();
            return;
          }
          node.previewAc = null;
          mountChipMedia(node, lease.kind, lease.url, () => lease.release());
        })
        .catch(() => {
          if (node.previewAc === ac) node.previewAc = null;
        });
    }
  };

  const removePendingEntry = (entry: PendingAttachment): boolean => {
    const list = pendingByKey.get(entry.originKey);
    if (!list) return false;
    const idx = list.indexOf(entry);
    if (idx < 0) return false;
    list.splice(idx, 1);
    if (list.length === 0) pendingByKey.delete(entry.originKey);
    return true;
  };

  const removeReadyAttachment = (blobId: string, key = activeKey): OmniboxAttachment | null => {
    if (key === activeKey) {
      const found = attachments.find((x) => x.blobId === blobId);
      if (!found) return null;
      attachments = attachments.filter((x) => x.blobId !== blobId);
      readyOrderByKey.get(key)?.delete(blobId);
      renderAttachments();
      saveCurrentDraft();
      opts.onRemoveAttachment?.(found, key);
      return found;
    }
    const existing = opts.drafts.get(key);
    const found = existing.attachments.find((x) => x.blobId === blobId);
    if (!found) return null;
    readyOrderByKey.get(key)?.delete(blobId);
    opts.drafts.set(key, {
      ...existing,
      attachments: Object.freeze(existing.attachments.filter((x) => x.blobId !== blobId)),
      updatedMs: Date.now(),
    });
    opts.onRemoveAttachment?.(found, key);
    return found;
  };

  const cancelOrRemovePending = (entry: PendingAttachment): void => {
    const wasUploading = entry.status === 'uploading';
    entry.cancelled = true;
    entry.ac?.abort();
    entry.ac = null;
    removePendingEntry(entry);
    if (wasUploading) {
      cancelPendingSend(entry.originKey, 'Send canceled \u2014 attachment removed.');
    }
    if (entry.originKey === activeKey) {
      renderAttachments();
    }
  };

  const removeAttachmentByBlobId = (blobId: string, key = activeKey): boolean => {
    const pendingMatch = getPendingForKey(key).find((p) => p.recent?.blobId === blobId);
    if (pendingMatch) {
      cancelOrRemovePending(pendingMatch);
      return true;
    }
    return removeReadyAttachment(blobId, key) !== null;
  };

  const renderAttachments = (): void => {
    const key = activeKey;
    const desired: ChipView[] = [];
    for (const att of attachments) {
      desired.push({
        key: `blob:${att.blobId}`,
        state: 'ready',
        order: ensureReadyOrder(key, att.blobId),
        name: att.name,
        mime: att.mime,
        size: att.size,
        blobId: att.blobId,
        retryable: false,
        onRemove: () => { removeReadyAttachment(att.blobId, key); },
      });
    }
    for (const p of getPendingForKey(key)) {
      desired.push({
        key: `pending:${p.localId}`,
        state: p.status,
        order: p.order,
        name: p.name,
        mime: p.mime,
        size: p.size,
        localId: p.localId,
        ...(p.recent ? {
          blobId: p.recent.blobId,
          ...(p.recent.width !== undefined ? { width: p.recent.width } : {}),
          ...(p.recent.height !== undefined ? { height: p.recent.height } : {}),
          ...(p.recent.thumbUrl !== undefined ? { thumbUrl: p.recent.thumbUrl } : {}),
        } : {}),
        ...(p.file ? { file: p.file } : {}),
        ...(p.error ? { error: p.error } : {}),
        ...(p.errorCode ? { errorCode: p.errorCode } : {}),
        ...(p.errorReason ? { errorReason: p.errorReason } : {}),
        retryable: p.status === 'failed' && p.retryable,
        onRemove: () => cancelOrRemovePending(p),
        ...(p.status === 'failed' && p.retryable ? { onRetry: () => retryPendingAttachment(p) } : {}),
      });
    }
    desired.sort((a, b) => a.order - b.order);

    const desiredKeys = new Set(desired.map((d) => d.key));
    for (const [k, node] of Array.from(chipNodes.entries())) {
      if (!desiredKeys.has(k)) {
        chipNodes.delete(k);
        node.dispose();
      }
    }

    for (let i = 0; i < desired.length; i++) {
      const view = desired[i]!;
      let node = chipNodes.get(view.key);
      if (!node) {
        node = createChipNode();
        chipNodes.set(view.key, node);
      }
      node.onRemove = view.onRemove;
      node.onRetry = view.onRetry ?? null;

      if (node.el.dataset['state'] !== view.state) node.el.dataset['state'] = view.state;
      if (view.blobId) {
        if (node.el.dataset['blobId'] !== view.blobId) node.el.dataset['blobId'] = view.blobId;
      } else {
        delete node.el.dataset['blobId'];
      }
      if (view.localId) {
        if (node.el.dataset['localId'] !== view.localId) node.el.dataset['localId'] = view.localId;
      } else {
        delete node.el.dataset['localId'];
      }
      if (view.errorCode) node.el.dataset['errorCode'] = view.errorCode;
      else delete node.el.dataset['errorCode'];
      if (view.errorReason) node.el.dataset['errorReason'] = view.errorReason;
      else delete node.el.dataset['errorReason'];

      const nextTone = view.state === 'failed' ? 'danger' : 'neutral';
      if (node.el.tone !== nextTone) node.el.tone = nextTone;
      const baseTitle = view.size > 0 ? `${view.name} (${formatAttachmentSize(view.size)})` : view.name;
      const nextTitle = view.state === 'failed' && view.error
        ? `${view.name} \u2014 ${view.error}`
        : (view.state === 'uploading' ? `${baseTitle} \u2014 Uploading\u2026` : baseTitle);
      if (node.el.title !== nextTitle) node.el.title = nextTitle;

      const iconName = view.state === 'failed'
        ? 'alert-circle'
        : resolveAttachmentIcon(view.mime, view.name);
      if (node.thumbIcon.name !== iconName) node.thumbIcon.name = iconName;
      node.spinner.hidden = view.state !== 'uploading';
      if (view.state === 'uploading') {
        node.el.setAttribute('aria-busy', 'true');
      } else {
        node.el.removeAttribute('aria-busy');
      }
      if (node.label.textContent !== view.name) node.label.textContent = view.name;

      node.retryBtn.hidden = !view.retryable;
      if (view.retryable) {
        const retryLabel = `Retry ${view.name}`;
        if (node.retryBtn.getAttribute('aria-label') !== retryLabel) {
          node.retryBtn.setAttribute('aria-label', retryLabel);
        }
        node.retryBtn.title = view.error ? `Retry (${view.error})` : 'Retry upload';
      }

      const rmLabel = view.state === 'uploading' ? `Cancel ${view.name}` : `Remove ${view.name}`;
      if (node.rm.getAttribute('aria-label') !== rmLabel) node.rm.setAttribute('aria-label', rmLabel);
      node.rm.title = rmLabel;

      ensureChipPreview(node, view);

      const cur = filesEl.children[i] ?? null;
      if (cur !== node.el) filesEl.insertBefore(node.el, cur);
    }

    filesEl.hidden = desired.length === 0;
    syncSendWaitUi();
    syncMetaVisibility();
    syncSendForAttachments();
    attachPickerRef?.syncSelected();
  };

  const appendAttachment = (
    uploaded: OmniboxAttachment,
    originKey = activeKey,
    preferredOrder?: number,
    promoteFromLocalId?: string,
    cached?: boolean,
  ): boolean => {
    let added = false;
    if (activeKey === originKey) {
      if (!attachments.some((x) => x.blobId === uploaded.blobId)) {
        ensureReadyOrder(originKey, uploaded.blobId, preferredOrder);
        if (promoteFromLocalId) {
          const pendingKey = `pending:${promoteFromLocalId}`;
          const readyKey = `blob:${uploaded.blobId}`;
          const existingNode = chipNodes.get(pendingKey);
          if (existingNode && !chipNodes.has(readyKey)) {
            chipNodes.delete(pendingKey);
            chipNodes.set(readyKey, existingNode);
          }
        }
        attachments = [...attachments, uploaded].sort(
          (a, b) => ensureReadyOrder(originKey, a.blobId) - ensureReadyOrder(originKey, b.blobId),
        );
        added = true;
        renderAttachments();
        saveCurrentDraft();
      } else if (promoteFromLocalId) {
        renderAttachments();
      }
    } else {
      const existing = opts.drafts.get(originKey);
      if (!existing.attachments.some((x) => x.blobId === uploaded.blobId)) {
        ensureReadyOrder(originKey, uploaded.blobId, preferredOrder);
        const nextAtts = [...existing.attachments, uploaded].sort(
          (a, b) => ensureReadyOrder(originKey, a.blobId) - ensureReadyOrder(originKey, b.blobId),
        );
        const orig = existing.origin ?? pendingOriginByKey.get(originKey);
        const chOv = existing.channelOverride ?? pendingOverrideByKey.get(originKey);
        pendingOriginByKey.delete(originKey);
        pendingOverrideByKey.delete(originKey);
        opts.drafts.set(originKey, {
          ...existing,
          attachments: Object.freeze(nextAtts),
          updatedMs: Date.now(),
          ...(orig ? { origin: orig } : {}),
          ...(chOv ? { channelOverride: chOv } : {}),
        });
        added = true;
      }
    }
    attachPickerRef?.noteRecent(uploaded, cached);
    return added;
  };

  const maybeFlushPendingSend = (key: string): void => {
    const queued = pendingSendByKey.get(key);
    if (!queued || queued.awaiting) return;
    if (countUploadingForKey(key) > 0) {
      if (key === activeKey) syncSendWaitUi();
      return;
    }
    if (countFailedForKey(key) > 0) {
      cancelPendingSend(key, 'Upload failed \u2014 retry or remove to send.');
      return;
    }
    flushPendingSendRef?.(key);
  };

  const runPendingFileUpload = (entry: PendingAttachment): void => {
    const file = entry.file;
    if (!file || entry.cancelled || opts.signal.aborted) return;
    entry.status = 'uploading';
    delete entry.error;
    delete entry.errorCode;
    delete entry.errorReason;
    const ac = new AbortController();
    entry.ac = ac;
    const onRootAbort = (): void => ac.abort();
    opts.signal.addEventListener('abort', onRootAbort, { once: true });

    void uploadLimiter
      .run(async () => {
        if (entry.cancelled || ac.signal.aborted) throw makeAbortError();
        let payload = file;
        if (payload.size > MAX_ATTACHMENT_BYTES) {
          payload = await maybeDownscaleOversizedImage(payload, {
            maxBytes: MAX_ATTACHMENT_BYTES,
            maxInputBytes: MAX_DOWNSCALE_IMAGE_BYTES,
            signal: ac.signal,
            document: doc,
          });
          if (payload.size > MAX_ATTACHMENT_BYTES) {
            throw new AttachmentSourceError(
              `Cannot attach '${file.name || 'file'}': file exceeds ${formatAttachmentSize(MAX_ATTACHMENT_BYTES)} limit.`,
              { status: 413, code: 'too_large', reason: 'too_large' },
            );
          }
        }
        if (entry.cancelled || ac.signal.aborted) throw makeAbortError();
        return await opts.uploadAttachment(payload, entry.originKey, ac.signal);
      }, ac.signal)
      .then((uploaded) => {
        opts.signal.removeEventListener('abort', onRootAbort);
        if (entry.ac === ac) entry.ac = null;
        if (entry.cancelled || ac.signal.aborted || opts.signal.aborted) {
          if (!opts.signal.aborted && !isReadyInDraft(entry.originKey, uploaded.blobId)) {
            opts.onRemoveAttachment?.(uploaded, entry.originKey);
          }
          return;
        }
        removePendingEntry(entry);
        appendAttachment(uploaded, entry.originKey, entry.order, entry.localId, true);
        maybeFlushPendingSend(entry.originKey);
      })
      .catch((err: unknown) => {
        opts.signal.removeEventListener('abort', onRootAbort);
        if (entry.ac === ac) entry.ac = null;
        if (entry.cancelled || ac.signal.aborted || opts.signal.aborted || isAbortError(err)) return;
        const msg = err instanceof Error && err.message.trim()
          ? err.message.trim()
          : String(err || 'Upload failed.');
        entry.status = 'failed';
        entry.error = msg;
        if (err instanceof AttachmentSourceError) {
          if (err.code) entry.errorCode = err.code;
          if (err.reason) entry.errorReason = err.reason;
        }
        entry.retryable = entry.errorCode !== 'too_large';
        const hadPendingSend = cancelPendingSend(entry.originKey, 'Upload failed \u2014 retry or remove to send.');
        if (entry.originKey === activeKey) {
          renderAttachments();
          if (!hadPendingSend) setHint(`Couldn't attach ${entry.name}: ${msg}`);
        } else {
          toast({ title: `Couldn't attach ${entry.name}`, description: msg, tone: 'danger', durationMs: 4000, document: doc });
        }
      });
  };

  const retryPendingAttachment = (entry: PendingAttachment): void => {
    if (entry.cancelled || entry.status !== 'failed' || !entry.retryable || opts.signal.aborted) return;
    if (entry.kind === 'file' && entry.file) {
      if (entry.originKey === activeKey) setHint('');
      runPendingFileUpload(entry);
      if (entry.originKey === activeKey) renderAttachments();
    }
  };

  const stageFilesOptimistically = (files: readonly File[], originKey = activeKey): number => {
    if (files.length === 0 || opts.signal.aborted) return 0;
    notePendingOrigin(originKey);
    const queued: PendingAttachment[] = [];
    const warnings: string[] = [];
    let count = getTotalAttachmentCountForKey(originKey);

    for (const file of files) {
      const name = file.name || 'attachment';
      const mime = normalizeAttachmentMime(file.type);
      if (file.size === 0) {
        warnings.push(`Cannot attach '${name}': file is empty.`);
        continue;
      }
      const canDownscale = canDownscaleImageMime(mime) && file.size <= MAX_DOWNSCALE_IMAGE_BYTES;
      if (file.size > MAX_ATTACHMENT_BYTES && !canDownscale) {
        warnings.push(`'${name}' exceeds ${formatAttachmentSize(MAX_ATTACHMENT_BYTES)} limit.`);
        continue;
      }
      if (count >= MAX_DRAFT_ATTACHMENTS) {
        warnings.push(`Maximum of ${MAX_DRAFT_ATTACHMENTS} attachments per message.`);
        break;
      }
      count += 1;
      queued.push({
        localId: `att-${++pendingSeq}`,
        originKey,
        kind: 'file',
        name,
        mime,
        size: file.size,
        order: ++attOrderSeq,
        file,
        status: 'uploading',
        retryable: true,
        ac: null,
        cancelled: false,
      });
    }

    if (queued.length > 0) {
      const list = pendingByKey.get(originKey) ?? [];
      list.push(...queued);
      pendingByKey.set(originKey, list);
      if (originKey === activeKey) {
        setHint('');
        renderAttachments();
      }
      for (const entry of queued) runPendingFileUpload(entry);
    }

    if (warnings.length > 0) {
      toast({
        title: warnings.length === 1 ? warnings[0]! : `${warnings.length} files skipped`,
        ...(warnings.length > 1 ? { description: warnings.join(' ') } : {}),
        tone: 'warn',
        durationMs: 4000,
        document: doc,
      });
    }
    return queued.length;
  };

  const stageRecentOptimistically = (
    item: OmniboxRecentAttachment,
    originKey = activeKey,
  ): void => {
    if (opts.signal.aborted) return;
    if (originKey === activeKey && getSelectedBlobIds().has(item.blobId)) return;
    const verify = opts.attachmentClient?.verifyRecent;
    if (!verify) {
      appendAttachment(
        Object.freeze({ blobId: item.blobId, name: item.name, mime: item.mime, size: item.size }),
        originKey,
        undefined,
        undefined,
        item.cached,
      );
      return;
    }
    const entry: PendingAttachment = {
      localId: `att-${++pendingSeq}`,
      originKey,
      kind: 'recent',
      name: item.name,
      mime: item.mime,
      size: item.size,
      order: ++attOrderSeq,
      recent: item,
      status: 'uploading',
      retryable: false,
      ac: new AbortController(),
      cancelled: false,
    };
    const ac = entry.ac!;
    const onRootAbort = (): void => ac.abort();
    opts.signal.addEventListener('abort', onRootAbort, { once: true });
    const list = pendingByKey.get(originKey) ?? [];
    list.push(entry);
    pendingByKey.set(originKey, list);
    if (originKey === activeKey) {
      setHint('');
      renderAttachments();
    }

    void Promise.resolve()
      .then(() => verify(item, originKey, ac.signal))
      .then((verified) => {
        opts.signal.removeEventListener('abort', onRootAbort);
        if (entry.ac === ac) entry.ac = null;
        if (entry.cancelled || ac.signal.aborted || opts.signal.aborted) {
          if (!opts.signal.aborted && !isReadyInDraft(originKey, verified.blobId)) {
            opts.onRemoveAttachment?.(verified, originKey);
          }
          return;
        }
        removePendingEntry(entry);
        appendAttachment(verified, originKey, entry.order, entry.localId, item.cached);
        maybeFlushPendingSend(originKey);
      })
      .catch((err: unknown) => {
        opts.signal.removeEventListener('abort', onRootAbort);
        if (entry.ac === ac) entry.ac = null;
        if (entry.cancelled || ac.signal.aborted || opts.signal.aborted) return;
        removePendingEntry(entry);
        if (isAbortError(err)) {
          cancelPendingSend(originKey);
          if (originKey === activeKey) renderAttachments();
          return;
        }
        const status = err instanceof AttachmentSourceError
          ? err.status
          : (typeof (err as { status?: unknown } | null)?.status === 'number'
            ? (err as { status: number }).status
            : 0);
        const isMissing = status === 404 || status === 410
          || (err instanceof AttachmentSourceError && (err.code === 'not_found' || err.reason === 'blob_missing'));
        if (isMissing) attachPickerRef?.pruneRecent(item.blobId);
        const msg = isMissing
          ? `'${item.name}' is no longer available.`
          : (err instanceof Error && err.message.trim() ? err.message.trim() : `Couldn't attach '${item.name}'.`);
        cancelPendingSend(originKey);
        if (originKey === activeKey) {
          renderAttachments();
          setHint(msg);
        }
        toast({
          title: msg,
          tone: isMissing ? 'warn' : 'danger',
          durationMs: 4000,
          document: doc,
        });
      });
  };

  const isTransientCommand = (val: string): boolean => isTransientCommandText(val) || matchSlash(val) !== null;

  const currentProseText = (): string => {
    const val = box.value;
    if (isTransientCommand(val)) return preSlashText ?? '';
    return val;
  };

  const desiredPrefill = (): string => opts.contextPrefill?.peek() ?? '';
  const isUntouchedPrefill = (text = box.value): boolean =>
    activePrefill.length > 0 && text === activePrefill && !hasAnyActiveAttachment();

  const setPrefillValue = (prefill: string): void => {
    activePrefill = prefill;
    preSlashText = null;
    savedSel = [prefill.length, prefill.length];
    if (box.value !== prefill) box.value = prefill;
    box.inputElement?.setSelectionRange(prefill.length, prefill.length);
    pendingDraftSel = doc.activeElement === box.inputElement ? null : [prefill.length, prefill.length];
    wrap.dataset['commandMode'] = 'false';
    setHint('');
  };

  const syncContextPrefill = (nextPrefill: string, force = false): void => {
    if (!force && nextPrefill === lastContextPrefill) return;
    lastContextPrefill = nextPrefill;
    if (!hasAnyActiveAttachment() && (box.value.length === 0 || isUntouchedPrefill())) {
      setPrefillValue(nextPrefill);
    } else {
      if (activePrefill && preSlashText === activePrefill) preSlashText = '';
      activePrefill = '';
    }
  };

  const saveCurrentDraft = (): void => {
    const inp = box.inputElement;
    const text = currentProseText();
    const transient = isTransientCommand(box.value);
    if (text.length === 0 && attachments.length === 0) {
      if (!transient) savedSel = [0, 0];
      if ((countUploadingForKey(activeKey) > 0 || countBufferedFilesForKey(activeKey) > 0) && channelOverride) {
        pendingOverrideByKey.set(activeKey, channelOverride);
      } else {
        pendingOverrideByKey.delete(activeKey);
      }
      opts.drafts.clear(activeKey);
      return;
    }
    const selStart = transient ? savedSel[0] : (inp?.selectionStart ?? text.length);
    const selEnd = transient ? savedSel[1] : (inp?.selectionEnd ?? selStart);
    savedSel = [selStart, selEnd];
    if (isUntouchedPrefill(text)) {
      opts.drafts.clear(activeKey);
      return;
    }
    const prev = opts.drafts.get(activeKey);
    const origin = prev.origin
      ?? pendingOriginByKey.get(activeKey)
      ?? (overrideKey === null ? opts.getDraftOrigin?.(target.peek(), activeKey) : undefined);
    pendingOriginByKey.delete(activeKey);
    pendingOverrideByKey.delete(activeKey);
    if (
      prev.text === text
      && prev.selectionStart === selStart
      && prev.selectionEnd === selEnd
      && (prev.channelOverride ?? null) === channelOverride
      && prev.attachments.length === attachments.length
      && prev.attachments.every((a, i) => a.blobId === attachments[i]!.blobId)
      && (prev.origin !== undefined || origin === undefined)
    ) return;
    const ts = opts.targetSpace?.peek();
    const storeId = ts?.id || (activeKey.startsWith('space:') ? parseSpaceDraftKey(activeKey, opts.primaryStoreId).storeId : undefined);
    const storeUid = ts?.storeUid;
    opts.drafts.set(activeKey, {
      text,
      attachments,
      selectionStart: selStart,
      selectionEnd: selEnd,
      updatedMs: Date.now(),
      ...(origin ? { origin } : {}),
      ...(channelOverride ? { channelOverride } : {}),
      ...(prev.audience ? { audience: prev.audience } : {}),
      ...(prev.sourceQueuedInputId ? { sourceQueuedInputId: prev.sourceQueuedInputId } : {}),
      ...(prev.returnedFromTurnId ? { returnedFromTurnId: prev.returnedFromTurnId } : {}),
      ...(storeId ? { storeId } : {}),
      ...(storeUid ? { storeUid } : {}),
    });
  };

  let pendingPlaceholder: string | null = null;
  let placeholderQueued = false;
  const syncBoxPlaceholder = (nextPh: string, immediate: boolean): void => {
    if (box.placeholder === nextPh && pendingPlaceholder === null) return;
    pendingPlaceholder = nextPh;
    const inp = box.inputElement;
    if (inp && inp.placeholder !== nextPh) inp.placeholder = nextPh;
    if (immediate || !doc.defaultView) {
      pendingPlaceholder = null;
      if (box.placeholder !== nextPh) box.placeholder = nextPh;
      return;
    }
    if (placeholderQueued) return;
    placeholderQueued = true;
    queueMicrotask(() => {
      placeholderQueued = false;
      const ph = pendingPlaceholder;
      pendingPlaceholder = null;
      if (ph === null || opts.signal.aborted || box.dataset['searchView']) return;
      if (box.placeholder !== ph) box.placeholder = ph;
    });
  };

  const setBoxTargetPreserving = (
    nextTarget: OmniboxTarget | null,
    nextValue?: string,
    nextSel?: readonly [number, number],
  ): boolean => {
    const cur = box.target;
    const sameId = (cur?.id ?? '') === (nextTarget?.id ?? '');
    const sameTarget = sameId
      && (cur?.label ?? '') === (nextTarget?.label ?? '')
      && (cur?.clearable ?? true) === (nextTarget?.clearable ?? true);
    const prevVal = box.value;
    const keepVal = nextValue ?? prevVal;
    const inp = box.inputElement;
    const keepSel: readonly [number, number] | null = nextSel
      ?? (inp ? [inp.selectionStart ?? keepVal.length, inp.selectionEnd ?? keepVal.length] : null);
    const prevSync = syncingTarget;
    syncingTarget = true;
    try {
      if (!sameTarget) {
        // Clear before switching target IDs so <imp-omnibox>'s internal per-target
        // storage neither retains stale override text nor clobbers the live draft.
        if (!sameId && box.value !== '') box.value = '';
        box.target = nextTarget;
      }
      if (box.value !== keepVal || (nextValue !== undefined && !box.isConnected)) {
        box.value = keepVal;
      }
      const changed = prevVal !== keepVal || !sameId;
      if (inp && keepSel && (changed || (nextSel !== undefined && (keepVal.length > 0 || keepSel[0] !== 0 || keepSel[1] !== 0)))) {
        const s = Math.max(0, Math.min(keepVal.length, keepSel[0]));
        const e = Math.max(s, Math.min(keepVal.length, keepSel[1]));
        inp.setSelectionRange(s, e);
      }
      return changed;
    } finally {
      syncingTarget = prevSync;
    }
  };

  const syncChannelTargetUi = (
    t: WorkbenchOmniboxTarget,
    comp: WorkbenchComposerContribution | null | undefined,
    immediate: boolean,
    nextValue?: string,
    nextSel?: readonly [number, number],
  ): void => {
    const commandsOnly = opts.composer !== undefined && comp === null && !isComposerPending();
    const ov = !commandsOnly ? channelOverride : null;
    let nextTarget: OmniboxTarget | null = null;
    let dest = '';
    if (ov) {
      const known = findKnownChannel(ov, readKnownChannels(comp));
      const chLbl = known?.label ?? ov;
      nextTarget = { id: `channel:${ov}`, label: `> ${chLbl}`, clearable: true };
      dest = `Message #${chLbl}`;
      wrap.dataset['channelOverride'] = ov;
      wrap.dataset['targetChannel'] = ov;
    } else {
      delete wrap.dataset['channelOverride'];
      const ch = peekDefaultChannel();
      if (!commandsOnly && t.kind === 'omni') {
        wrap.dataset['targetChannel'] = ch;
      } else {
        delete wrap.dataset['targetChannel'];
      }
      if (!commandsOnly) {
        dest = formatOmniboxDestination(t, ch, opts.taskLabel?.peek() ?? '', desiredPrefill());
        const showOmni = Boolean(opts.drawerOpen?.peek()) && (!comp?.targetPageId || opts.view.peek() !== comp.targetPageId);
        nextTarget = resolveOmniboxTargetPill(t, ch, dest, showOmni);
      }
    }
    if (dest) wrap.dataset['targetDestination'] = dest;
    else delete wrap.dataset['targetDestination'];
    if (!box.dataset['pageSearch']) {
      box.setAttribute('aria-label', dest ? `Omnibox \u2014 ${dest}` : 'Omnibox');
    }
    setBoxTargetPreserving(nextTarget, nextValue, nextSel);
    if (!commandsOnly) {
      const rootPh = comp?.placeholder || OMNI_PLACEHOLDER;
      const detailPh = comp?.detailPlaceholder || THREAD_PLACEHOLDER;
      const nextPh = !ov && (t.kind === 'thread' || t.kind === 'task') ? detailPh : rootPh;
      syncBoxPlaceholder(nextPh, immediate);
    }
  };

  const syncQueuedOverride = (nextOv: string | null): void => {
    const queued = pendingSendByKey.get(activeKey);
    if (!queued) return;
    const comp = peekComposer();
    if (nextOv) {
      if (!queued.composeSlash) queued.target = OMNI_TARGET;
      queued.channel = nextOv;
      queued.channelOverride = nextOv;
      return;
    }
    const qView = queued.sourceView ?? opts.view.peek();
    const onComp = Boolean(comp?.targetPageId) && qView === comp!.targetPageId;
    const curT = target.peek();
    queued.target = curT.kind === 'thread' && !onComp ? OMNI_TARGET : curT;
    delete queued.channelOverride;
    if (queued.target.kind === 'omni' && !onComp) queued.channel = DEFAULT_COMPOSER_CHANNEL;
    else delete queued.channel;
  };

  const applyChannelOverride = (
    nextId: string | null,
    nextValue: string,
    nextSel: readonly [number, number],
  ): void => {
    const norm = nextId ? normalizeChannelId(nextId) : null;
    channelOverride = norm;
    const s = Math.max(0, Math.min(nextValue.length, nextSel[0]));
    const e = Math.max(s, Math.min(nextValue.length, nextSel[1]));
    const transient = isTransientCommand(nextValue);
    if (!transient) {
      preSlashText = null;
      const pref = desiredPrefill();
      activePrefill = pref.length > 0 && nextValue === pref ? pref : '';
      savedSel = [s, e];
    }
    syncChannelTargetUi(target.peek(), opts.composer?.peek(), true, nextValue, [s, e]);
    pendingDraftSel = doc.activeElement === box.inputElement ? null : [s, e];
    wrap.dataset['commandMode'] = transient && box.popupOpen ? 'true' : 'false';
    const queued = pendingSendByKey.get(activeKey);
    if (queued && !transient) queued.rawValue = nextValue;
    syncQueuedOverride(norm);
    setHint('');
    saveCurrentDraft();
    syncSendForAttachments();
  };

  const clearChannelOverride = (): void => {
    if (channelOverride === null) return;
    const curVal = box.value;
    const el = box.inputElement;
    const s = el?.selectionStart ?? curVal.length;
    const e = el?.selectionEnd ?? s;
    applyChannelOverride(null, curVal, [s, e]);
  };

  const loadDraftForKey = (key: string, keepVal = false): void => {
    const d = opts.drafts.get(key);
    syncingTarget = true;
    try {
      const curVal = box.value;
      const keepTransient = keepVal && (isTransientCommand(curVal) || (isCommandsOnlyMode() && curVal.trim().length > 0));
      activePrefill = '';
      preSlashText = keepTransient ? (isCommandsOnlyMode() ? '' : d.text) : null;
      attachments = [...d.attachments];
      channelOverride = d.channelOverride
        ?? (countUploadingForKey(key) > 0 || countBufferedFilesForKey(key) > 0 ? (pendingOverrideByKey.get(key) ?? null) : null);
      savedSel = [d.selectionStart, d.selectionEnd];
      syncChannelTargetUi(target.peek(), opts.composer?.peek(), false, keepVal ? undefined : d.text, keepVal ? undefined : [d.selectionStart, d.selectionEnd]);
      const inp = box.inputElement;
      if (inp && !keepVal) {
        pendingDraftSel = doc.activeElement === inp ? null : [d.selectionStart, d.selectionEnd];
      }
      const failedCompose = failedComposeByKey.get(key);
      if (failedCompose !== undefined) {
        failedComposeByKey.delete(key);
        preSlashText = d.text;
        box.value = failedCompose;
        inp?.setSelectionRange(failedCompose.length, failedCompose.length);
        wrap.dataset['commandMode'] = 'true';
      } else {
        wrap.dataset['commandMode'] = keepTransient
          && !(!isCommandsOnlyMode() && (curVal.startsWith('>') || curVal.startsWith('#')) && !box.popupOpen)
          ? 'true'
          : 'false';
      }
      setHint('');
      if (d.audience) wrap.dataset['draftAudience'] = d.audience;
      else delete wrap.dataset['draftAudience'];
      renderAttachments();
    } finally {
      syncingTarget = false;
    }
  };

  const openCommandStep = (prefix: string): void => {
    box.openAndFocus();
    const inpEl = box.inputElement;
    if (!inpEl) return;
    inpEl.focus();
    inpEl.value = prefix;
    inpEl.setSelectionRange(prefix.length, prefix.length);
    inpEl.dispatchEvent(new Event('input', { bubbles: true }));
  };

  const THEME_STEP_CHOICES: readonly (readonly [string, string])[] = [
    ['default', 'Default crisp theme'],
    ['warm-paper', 'Warm Paper editorial theme'],
    ['terminal', 'Terminal monospace theme'],
    ['terminal-one-dark', 'Terminal One Dark monospace theme (default)'],
    ['light', 'Light color scheme'],
    ['dark', 'Dark color scheme'],
    ['system', 'Follow OS color scheme'],
  ];
  const DEFAULT_FOCUS_STEP_CHOICES: readonly (readonly [string, string])[] = [
    ['settings', 'Focus Settings view'],
    ['omnibox', 'Focus Omnibox input'],
  ];
  const MOTION_STEP_CHOICES: readonly (readonly [string, string])[] = [
    ['system', 'Follow OS reduced-motion setting'],
    ['reduce', 'Collapse animations to instant transitions'],
    ['full', 'Enable full 120 Hz compositor motion'],
  ];

  const slashProvider: OmniboxProvider = {
    id: 'workbench.omnibox.slash',
    triggers: ['?', '/'],
    query: ({ trigger, query }) => {
      const trimmed = query.trim();
      if (trigger === '/' && trimmed) void opts.ensurePlugins?.();
      const hasSpace = /\s/.test(query);
      const sp = trimmed.search(/\s/);
      const head = (sp < 0 ? trimmed : trimmed.slice(0, sp)).toLowerCase();
      const arg = sp < 0 ? '' : trimmed.slice(sp + 1).trim();
      const exactSlashMode = trigger === '/';
      const items: OmniboxItem[] = [];
      const curSpaces = opts.spaces?.peek() ?? [];
      const curLinked = opts.linkedWorkbenches?.peek() ?? [];
      const hasMultiSpaces = shouldShowSpaceFilter(curSpaces, curLinked);
      const isStep = (s: string): boolean =>
        s === 'theme' || s === 'focus' || s === 'motion' || (hasMultiSpaces && s === 'space');
      if (exactSlashMode && hasSpace && isStep(head)) {
        const aq = arg.toLowerCase();
        if (head === 'space') {
          const spaceChoices: Array<readonly [string, string, string]> = [
            ['all', 'All spaces', 'Show items from Personal and all shared spaces'],
            ['personal', 'Personal', 'Narrow Workbench to Personal'],
            ...curSpaces.filter((sp) => sp.isShared).map((sp) => [sp.id, sp.displayName, `Narrow Workbench to Shared \u00b7 ${sp.displayName}`] as const),
          ];
          for (const [id, lbl, desc] of spaceChoices) {
            if (aq && !id.includes(aq) && !lbl.toLowerCase().includes(aq)) continue;
            items.push({
              id: `slash:space:${id}`,
              label: `/space ${id}`,
              description: desc,
              category: 'Spaces',
              icon: id === 'personal' ? 'user' : 'users',
              scoreBoost: id.startsWith(aq) ? 260 : 120,
              onSelect: () => {
                const next = id === 'all' ? '' : id === 'personal' ? (opts.primaryStoreId ?? PRIMARY_SPACE_ID) : id;
                if (opts.dispatcher.resolveCommand('workbench.space.set', box)) {
                  void opts.dispatcher.dispatch('workbench.space.set', { store: next }, { source: 'omnibox', target: box });
                } else {
                  opts.onSwitchSpace?.(next);
                }
              },
            });
          }
          return items;
        }
        const isFocus = head === 'focus';
        const list = head === 'theme' ? THEME_STEP_CHOICES
          : isFocus ? (opts.focusChoices ? opts.focusChoices.peek().map((c) => [c.target, c.desc] as const) : DEFAULT_FOCUS_STEP_CHOICES)
          : MOTION_STEP_CHOICES;
        const icon = head === 'theme' ? 'sun' : isFocus ? 'eye' : 'refresh-cw';
        for (const [v, d] of list) {
          if (aq && !v.includes(aq) && !d.toLowerCase().includes(aq)) continue;
          items.push({
            id: `slash:${head}:${v}`,
            label: `/${head} ${v}`,
            description: d,
            commandId: `workbench.${head}.set`,
            args: isFocus ? { target: v } : { value: v },
            category: isFocus ? 'Navigation' : 'Appearance',
            icon,
            scoreBoost: v.startsWith(aq) ? 260 : 120,
          });
        }
        return items;
      }
      for (const spec of untrack(readSlashAliases)) {
        const sl = spec.slash;
        if (spec.requiresPlugin && opts.isPluginDisabled?.(spec.requiresPlugin)) continue;
        if (exactSlashMode && hasSpace && spec.slash !== head) continue;
        if (exactSlashMode && hasSpace && spec.compose) continue;
        const parsed = !spec.compose && exactSlashMode && arg && spec.parseArgs ? spec.parseArgs(arg) : undefined;
        if (!spec.compose && exactSlashMode && arg && (!spec.parseArgs || parsed === null)) continue;
        const step = !spec.compose && (!exactSlashMode || !arg) && isStep(sl);
        const base = {
          description: spec.description,
          category: step ? (sl === 'focus' ? 'Navigation' : 'Appearance') : 'Commands',
          icon: spec.icon ?? (step ? (sl === 'focus' ? 'eye' : 'sun') : 'terminal'),
          keywords: [sl, spec.title, spec.description],
          scoreBoost: sl === head ? 240 : 80,
        };
        items.push(spec.compose || step
          ? { ...base, id: `slash:${sl}`, label: `/${sl}`, insertText: `/${sl} `, onSelect: () => openCommandStep(`/${sl} `) }
          : { ...base, id: `slash:${sl}${exactSlashMode && arg ? `:${arg}` : ''}`, label: `/${sl}${exactSlashMode && arg ? ` ${arg}` : ''}`, commandId: spec.commandId, ...(parsed ? { args: parsed } : {}) });
      }
      if (hasMultiSpaces && !items.some((it) => it.id === 'slash:space')) {
        items.push({
          id: 'slash:space',
          label: '/space',
          description: 'Filter Workbench by space (all, personal, or shared space)',
          category: 'Spaces',
          icon: 'users',
          keywords: ['space', 'spaces', 'store', 'filter', 'personal', 'shared'],
          insertText: '/space ',
          scoreBoost: head === 'space' ? 240 : 75,
          onSelect: () => openCommandStep('/space '),
        });
      }
      return items;
    },
  };

  const mentionFilter = signal<MentionQuickFilter>('all');
  let mentionFilterBar: HTMLDivElement | null = null;
  const mentionFilterBtns = new Map<MentionQuickFilter, HTMLButtonElement>();
  const isAtMentionQueryActive = (val = box.value): boolean => {
    const caret = box.inputElement?.selectionStart ?? val.length;
    const before = val.slice(0, caret);
    return /(?:^|\s)@[^\s]*$/.test(before) && !val.startsWith('?') && !val.startsWith('/') && !val.startsWith('>');
  };
  const syncMentionFilterBar = (): void => {
    const active = mentionFilter.peek();
    for (const [k, b] of mentionFilterBtns) {
      const on = k === active;
      b.dataset['active'] = on ? 'true' : 'false';
      b.setAttribute('aria-pressed', on ? 'true' : 'false');
    }
    if (mentionFilterBar) {
      mentionFilterBar.hidden = !box.popupOpen || !isAtMentionQueryActive();
    }
  };
  const ensureMentionFilterBar = (): void => {
    if (mentionFilterBar) {
      syncMentionFilterBar();
      return;
    }
    const pop = box.querySelector('[data-part="popup"]') as HTMLElement | null;
    if (!pop) return;
    const bar = doc.createElement('div');
    bar.className = 'imp-omnibox-filters imp-wb-mention-filters';
    bar.dataset['part'] = 'mention-filters';
    bar.setAttribute('role', 'tablist');
    bar.setAttribute('aria-label', 'Filter mentions');
    const defs: readonly { readonly id: MentionQuickFilter; readonly label: string }[] = [
      { id: 'all', label: 'All' },
      { id: 'people', label: 'People' },
      { id: 'agents', label: 'Agents' },
    ];
    for (const d of defs) {
      const btn = doc.createElement('button');
      btn.type = 'button';
      btn.className = 'imp-omnibox-filter-chip';
      btn.dataset['mentionFilter'] = d.id;
      btn.textContent = d.label;
      btn.addEventListener('pointerdown', (ev) => { ev.preventDefault(); }, { signal: opts.signal });
      btn.addEventListener('click', (ev) => {
        ev.preventDefault();
        ev.stopPropagation();
        setMentionFilter(d.id);
      }, { signal: opts.signal });
      mentionFilterBtns.set(d.id, btn);
      bar.append(btn);
    }
    const listEl = pop.querySelector('[data-part="list"]');
    if (listEl) pop.insertBefore(bar, listEl);
    else pop.append(bar);
    mentionFilterBar = bar;
    syncMentionFilterBar();
  };
  const setMentionFilter = (next: MentionQuickFilter): void => {
    if (mentionFilter.peek() === next) return;
    mentionFilter.value = next;
    syncMentionFilterBar();
    if (box.popupOpen && isAtMentionQueryActive()) {
      box.providers = [...box.providers];
    }
  };

  const resolveMentionScope = (query: string): MentionScopeTarget => {
    const ts = opts.targetSpace?.peek();
    const primaryStoreId = normalizeSpaceId(opts.primaryStoreId) || PRIMARY_SPACE_ID;
    const storeId = normalizeSpaceId(ts?.id) || primaryStoreId;
    const isShared = Boolean(ts?.isShared) || storeId !== primaryStoreId;
    const curTarget = target.peek();
    const dir = parseChannelDirective(box.value, desiredPrefill());
    const channel = normalizeChannelId(channelOverride)
      ?? (dir ? dir.channel : undefined)
      ?? (curTarget.kind === 'omni' ? peekDefaultChannel() : undefined);
    const channelAcl = channel ? (opts.getChannelAcl?.(storeId, channel) ?? null) : null;
    return {
      storeId,
      primaryStoreId,
      isShared,
      ...(channel ? { channel } : {}),
      ...(channelAcl ? { channelAcl } : {}),
      quickFilter: mentionFilter.peek(),
      query,
    };
  };

  const filterPluginMentionItems = (items: readonly OmniboxItem[], query: string): readonly OmniboxItem[] => {
    const scope = resolveMentionScope(query);
    const primaryId = normalizeSpaceId(scope.primaryStoreId) || PRIMARY_SPACE_ID;
    const targetStore = normalizeSpaceId(scope.storeId) || primaryId;
    const isShared = Boolean(scope.isShared);
    const filter = scope.quickFilter ?? 'all';
    const out: OmniboxItem[] = [];
    for (const raw of items) {
      const item = normalizeMentionOmniboxItem(raw);
      const itemStore = normalizeSpaceId((raw as { readonly storeId?: string }).storeId);
      if (itemStore) {
        if (isShared ? itemStore !== targetStore : (itemStore !== targetStore && itemStore !== primaryId)) {
          continue;
        }
      }
      const isHuman = item.category === 'People' || item.id.startsWith('human:');
      const isRole = item.category === 'Roles' || item.id.startsWith('role:');
      const isAgent = !isHuman && !isRole && (item.id.startsWith('agent:') || item.category === 'Online' || item.category === 'Offline');
      if (filter === 'people' && !isHuman) continue;
      if (filter === 'agents' && !isAgent && !isRole) continue;
      if (scope.channelAcl && (isHuman || isAgent || isRole)) {
        const kind: MentionCandidateKind = isHuman ? 'human' : isRole ? 'role' : 'agent';
        const roleMeta = typeof (raw as { readonly role?: string }).role === 'string'
          ? (raw as { readonly role?: string }).role
          : undefined;
        const cand: MentionCandidate = {
          id: item.id,
          kind,
          ...(roleMeta ? { role: roleMeta } : {}),
        };
        if (!canCandidateReadChannel(cand, scope.channel, scope.channelAcl)) continue;
      }
      out.push(item);
    }
    return out;
  };

  let lastPluginMentionSignal: AbortSignal | null = null;
  let lastPluginMentionKeys = new Set<string>();
  const recordPluginMentionKeys = (sig: AbortSignal, items: readonly OmniboxItem[]): void => {
    if (lastPluginMentionSignal !== sig) {
      lastPluginMentionSignal = sig;
      lastPluginMentionKeys = new Set<string>();
    }
    for (const it of items) {
      if (it.commandId || it.onSelect || !it.description) continue;
      const tok = (it.insertText ?? it.label).trim().replace(/^@+/, '').toLowerCase();
      if (tok) lastPluginMentionKeys.add(tok);
    }
  };
  const wrapMentionProvider = (prov: OmniboxProvider): OmniboxProvider => {
    if (!prov.triggers?.includes('@')) return prov;
    return {
      ...prov,
      query: (ctx) => {
        const res = prov.query(ctx);
        if (ctx.trigger !== '@') return res;
        ensureMentionFilterBar();
        if (Array.isArray(res)) {
          const norm = filterPluginMentionItems(res, ctx.query);
          recordPluginMentionKeys(ctx.signal, norm);
          return norm;
        }
        if (res && 'then' in res && typeof res.then === 'function') {
          return res.then((late) => {
            if (!Array.isArray(late)) return late;
            const norm = filterPluginMentionItems(late, ctx.query);
            recordPluginMentionKeys(ctx.signal, norm);
            return norm;
          });
        }
        return res;
      },
    };
  };

  const mentionProvider: OmniboxProvider = {
    id: 'workbench.omnibox.mentions',
    triggers: ['@'],
    query: ({ query, signal }) => {
      if (!syncingTarget && !signal?.aborted) requestComposer();
      ensureMentionFilterBar();
      const rawQ = query.trim().replace(/^@+/, '').toLowerCase();
      const prefixFilter: MentionQuickFilter | null = rawQ.startsWith('people:')
        ? 'people'
        : rawQ.startsWith('agents:')
          ? 'agents'
          : null;
      const q = prefixFilter ? rawQ.slice(prefixFilter.length + 1) : rawQ;
      const roleOnly = q.startsWith('role:');
      const roleSub = roleOnly ? q.slice(5) : q;
      const scope = resolveMentionScope(q);
      const effectiveScope: MentionScopeTarget = prefixFilter
        ? { ...scope, quickFilter: prefixFilter }
        : scope;
      const scoped = scopeMentionCandidates(opts.getMentionCandidates(effectiveScope), effectiveScope);
      const liveByRole = new Map<string, number>();
      for (const entry of scoped) {
        const c = entry.candidate;
        if (entry.accessible && c.kind === 'agent' && c.role && c.online !== false) {
          const rk = c.role.toLowerCase();
          liveByRole.set(rk, (liveByRole.get(rk) ?? 0) + 1);
        }
      }
      const skip = lastPluginMentionSignal === signal ? lastPluginMentionKeys : null;
      const tierOf = (entry: ScopedMentionCandidate): number => {
        if (!entry.accessible) return 3;
        const c = entry.candidate;
        if (c.kind === 'human') return c.online !== false ? 0 : 1;
        if (c.kind === 'agent') return c.online !== false ? 0 : 1;
        return 2;
      };
      const scored: Array<{ readonly entry: ScopedMentionCandidate; readonly sc: number }> = [];
      for (const entry of scoped) {
        const c = entry.candidate;
        if (skip?.has(entry.token.toLowerCase())) continue;
        if (roleOnly && c.kind !== 'role') continue;
        const roleName = c.role ?? (c.kind === 'role' ? c.id.slice(5) : '');
        const sc = c.kind === 'role'
          ? (roleOnly
              ? scoreMentionMatch(roleName, '', roleSub)
              : Math.max(scoreMentionMatch(roleName, '', q), q && 'role:'.startsWith(q) ? 60 : -1))
          : Math.max(
              scoreMentionMatch(c.id, roleName, q),
              c.displayName ? scoreMentionMatch(c.displayName, '', q) : -1,
            );
        if (sc >= 0) scored.push({ entry, sc });
      }
      return scored
        .sort((a, b) => tierOf(a.entry) - tierOf(b.entry) || b.sc - a.sc || a.entry.token.localeCompare(b.entry.token))
        .map(({ entry, sc }): OmniboxItem => {
          const c = entry.candidate;
          const isRole = c.kind === 'role';
          const isHuman = c.kind === 'human';
          const roleName = c.role ?? (isRole ? c.id.slice(5) : '');
          const liveCount = isRole ? (liveByRole.get(roleName.toLowerCase()) ?? 0) : 0;
          if (!entry.accessible) {
            return {
              id: `${c.kind}:${entry.token}:blocked`,
              label: `@${entry.token}`,
              description: entry.hint ?? 'No channel access',
              category: 'Unavailable',
              badge: entry.hint ?? 'no access',
              icon: isHuman ? MENTION_ICON_HUMAN : (isRole ? MENTION_ICON_ROLE : MENTION_ICON_AGENT),
              disabled: true,
              keywords: [c.id, ...(c.displayName ? [c.displayName] : [])],
              scoreBoost: 10 + sc,
            };
          }
          const desc = isRole
            ? (liveCount > 0 ? `Role \u00b7 ${liveCount} online` : 'Role')
            : isHuman
              ? [
                  c.displayName && c.displayName.toLowerCase() !== c.id.toLowerCase() ? c.displayName : '',
                  c.role,
                  c.status ?? (c.online === false ? 'offline' : 'online'),
                ].filter(Boolean).join(' \u00b7 ')
              : [
                  c.controller ? `@${c.controller.replace(/^human:/i, '')}` : '',
                  c.readOnly ? 'ro' : '',
                  c.role,
                  c.status ?? (c.online === false ? 'offline' : 'online'),
                ].filter(Boolean).join(' \u00b7 ');
          const tierBase = isRole ? 100 : c.online !== false ? 1_300 : 700;
          return {
            id: isRole ? c.id : `${c.kind}:${entry.token}`,
            label: `@${entry.token}`,
            description: desc,
            category: isRole ? 'Roles' : isHuman ? 'People' : (c.online === false ? 'Offline' : 'Online'),
            insertText: `@${entry.token} `,
            icon: isRole ? MENTION_ICON_ROLE : isHuman ? MENTION_ICON_HUMAN : MENTION_ICON_AGENT,
            keywords: [c.id, ...(c.displayName ? [c.displayName] : []), ...(roleName ? [roleName] : [])],
            scoreBoost: tierBase + sc * 5,
          };
        });
    },
  };

  const stripMentionTrigger = (prov: OmniboxProvider): OmniboxProvider | null => {
    const trigs = prov.triggers;
    if (!trigs || !trigs.includes('@')) return prov;
    const kept = trigs.filter((tr) => tr !== '@');
    return kept.length > 0 ? { ...prov, triggers: kept } : null;
  };

  const channelTargetProvider: OmniboxProvider = {
    id: 'workbench.omnibox.channel-target',
    triggers: ['>'],
    query: ({ query }) => {
      const q = query.trim().toLowerCase();
      if (!q || isCommandsOnlyMode()) return [];
      const comp = peekComposer();
      if (!comp?.getChannels) return [];
      const icon = hasIcon('send') ? 'send' : 'inbox';
      return readKnownChannels(comp)
        .filter((ch) => ch.id.includes(q) || ch.label.toLowerCase().includes(q))
        .map((ch, idx): OmniboxItem => ({
          id: `${CHANNEL_TARGET_ITEM_PREFIX}${ch.id}`,
          label: `Post to > ${ch.label}`,
          description: 'Target channel without leaving this view',
          category: 'Post to channel',
          icon,
          badge: 'target',
          insertText: `>${ch.id} `,
          keywords: [ch.id, ch.label],
          scoreBoost: 40 - Math.min(20, idx),
          onSelect: () => {
            const cur = box.value;
            applyChannelOverride(ch.id, cur, [cur.length, cur.length]);
            box.openAndFocus();
            box.inputElement?.setSelectionRange(cur.length, cur.length);
          },
        }));
    },
  };

  const spaceCommandProvider: OmniboxProvider = {
    id: 'workbench.omnibox.spaces',
    triggers: ['>'],
    query: ({ query }) => {
      const curSpaces = opts.spaces?.peek() ?? [];
      const curLinked = opts.linkedWorkbenches?.peek() ?? [];
      if (!shouldShowSpaceFilter(curSpaces, curLinked)) return [];
      const q = query.trim().toLowerCase();
      const out: OmniboxItem[] = [];
      if (!q || 'filter by space'.includes(q) || 'spaces'.includes(q)) {
        out.push({
          id: 'space-cmd:filter',
          label: 'Filter by space\u2026',
          description: 'Switch between All spaces, Personal, or a Shared space',
          category: 'Spaces',
          icon: 'users',
          keywords: ['space', 'filter', 'personal', 'shared'],
          scoreBoost: 30,
          onSelect: () => {
            if (opts.onOpenSpacePicker) opts.onOpenSpacePicker(box);
            else if (opts.dispatcher.resolveCommand('workbench.space.filter', box)) {
              void opts.dispatcher.dispatch('workbench.space.filter', undefined, { source: 'omnibox', target: box });
            }
          },
        });
      }
      if (opts.onSharePromote && curSpaces.some((s) => s.isShared)) {
        for (const sp of curSpaces) {
          if (!sp.isShared) continue;
          const lbl = `Share to ${sp.displayName}\u2026`;
          if (q && !lbl.toLowerCase().includes(q) && !'share promote'.includes(q)) continue;
          out.push({
            id: `space-cmd:share:${sp.id}`,
            label: lbl,
            description: 'Preview, redact secrets, and share from Personal',
            category: 'Spaces',
            icon: 'share',
            door: 'one-way',
            keywords: ['share', 'promote', sp.displayName, sp.id],
            scoreBoost: 28,
            onSelect: () => {
              void opts.onSharePromote?.({
                body: currentProseText(),
                ...(channelOverride ? { channel: channelOverride } : {}),
                toSpaceId: sp.id,
                attachments: [...attachments],
              });
            },
          });
        }
      }
      for (const link of curLinked) {
        const lbl = `Open linked workbench: ${link.label}`;
        if (q && !lbl.toLowerCase().includes(q) && !link.id.toLowerCase().includes(q)) continue;
        out.push({
          id: `space-cmd:link:${link.id}`,
          label: lbl,
          description: link.url,
          category: 'Linked workbenches',
          icon: 'external-link',
          keywords: ['linked', 'workbench', link.label, link.id],
          scoreBoost: 25,
          onSelect: () => opts.onOpenLinkedWorkbench?.(link),
        });
      }
      return out;
    },
  };

  const cloudCommandProvider: OmniboxProvider = {
    id: 'workbench.omnibox.cloud',
    triggers: ['>'],
    query: ({ query }) => buildCloudCommandItems(query, (action) => {
      if (opts.onCloudAction) { void opts.onCloudAction(action); return; }
      if (opts.dispatcher.resolveCommand('workbench.cloud.open', box)) {
        void opts.dispatcher.dispatch('workbench.cloud.open', { action }, { source: 'omnibox', target: box });
      } else if (opts.dispatcher.resolveCommand('workbench.view.settings', box)) {
        void opts.dispatcher.dispatch(
          'workbench.view.settings',
          { section: action === 'providers' ? 'providers' : 'cloud' },
          { source: 'omnibox', target: box },
        );
      }
    }),
  };

  const syncProviders = (): void => {
    const extra = opts.extraProviders.value;
    const comp = opts.composer ? opts.composer.value : undefined;
    const pend = opts.composer !== undefined && comp === null && Boolean(opts.composerPending?.value);
    const commandsOnly = opts.composer !== undefined && comp === null && !pend;
    // Re-evaluate open popup suggestions when dynamic page slash aliases change.
    if (!Array.isArray(opts.slashAliases)) {
      void (opts.slashAliases as ReadonlySignal<readonly SlashAliasSpec[]>).value;
    }
    const mentions = opts.getMentionCandidates();
    const curSpaces = opts.spaces?.value ?? [];
    const curLinked = opts.linkedWorkbenches?.value ?? [];
    const spaceProvs = shouldShowSpaceFilter(curSpaces, curLinked) ? [spaceCommandProvider] : [];
    untrack(() => {
      if (commandsOnly) {
        const withoutMentions = extra
          .map(stripMentionTrigger)
          .filter((p): p is OmniboxProvider => p !== null);
        box.providers = [slashProvider, ...spaceProvs, cloudCommandProvider, ...dedupeStoreOmniboxProviders(withoutMentions)];
        return;
      }
      const hasPluginMentions = extra.some((p) => p.triggers?.includes('@'));
      const mentionWrapped = hasPluginMentions ? extra.map(wrapMentionProvider) : extra;
      const wrappedExtra = dedupeStoreOmniboxProviders(mentionWrapped);
      const targetProvs = comp?.getChannels ? [channelTargetProvider] : [];
      box.providers = hasPluginMentions && mentions.length === 0
        ? [slashProvider, ...wrappedExtra, ...spaceProvs, cloudCommandProvider, ...targetProvs]
        : [slashProvider, ...wrappedExtra, ...spaceProvs, cloudCommandProvider, ...targetProvs, mentionProvider];
    });
  };

  let inpComposing = false;
  let channelPromoteWait: Promise<void> | null = null;
  const tryPromoteInlineChannel = (
    comp: WorkbenchComposerContribution | null | undefined,
    allowWait = true,
  ): boolean => {
    if (inpComposing || !comp || isCommandsOnlyMode()) return false;
    const val = box.value;
    const dir = parseChannelDirective(val, desiredPrefill());
    if (!dir || !dir.hasSpace) return false;
    const found = findKnownChannel(dir.channel, readKnownChannels(comp));
    if (found) {
      const el = box.inputElement;
      const removed = dir.matchEnd - dir.matchStart;
      const shift = (pos: number): number => (
        pos <= dir.matchStart
          ? pos
          : Math.max(dir.matchStart, Math.min(dir.body.length, pos - removed))
      );
      const rawStart = el?.selectionStart ?? val.length;
      const rawEnd = el?.selectionEnd ?? rawStart;
      applyChannelOverride(found.id, dir.body, [shift(rawStart), shift(rawEnd)]);
      return true;
    }
    if (allowWait && dir.channel && dir.channel !== DEFAULT_COMPOSER_CHANNEL && opts.ensureChannelsReady) {
      const wait = opts.ensureChannelsReady();
      if (wait && wait !== channelPromoteWait) {
        channelPromoteWait = wait;
        void wait.then(() => {
          if (channelPromoteWait === wait) channelPromoteWait = null;
          if (!opts.signal.aborted && !syncingTarget) tryPromoteInlineChannel(peekComposer(), false);
        });
      }
    }
    return false;
  };

  let lastView = opts.view.peek();
  let lastComposerPending = isComposerPending();
  const applyTargetUi = (
    t: WorkbenchOmniboxTarget,
    nextPrefill: string,
    comp: WorkbenchComposerContribution | null | undefined,
    immediate = false,
    omniKey = opts.omniDraftKey?.peek() || 'omni',
    pend = isComposerPending(),
  ): void => {
    const wasPending = lastComposerPending;
    lastComposerPending = pend;
    const commandsOnly = opts.composer !== undefined && comp === null && !pend;
    const curView = opts.view.peek();
    const viewChanged = curView !== lastView;
    lastView = curView;
    const routeKey = resolveKey(t, omniKey);
    if (routeKey !== lastRouteKey) {
      overrideKey = null;
      lastRouteKey = routeKey;
    }
    const key = overrideKey ?? routeKey;
    const changed = key !== activeKey;
    if (changed) {
      const queued = pendingSendByKey.get(activeKey);
      if (queued && !queued.composeSlash && !isTransientCommand(box.value)) queued.rawValue = currentProseText();
      saveCurrentDraft();
      activeKey = key;
    } else if (
      viewChanged
      && channelOverride !== null
      && (box.value.length === 0 || isUntouchedPrefill())
      && !hasAnyActiveAttachment()
      && !pendingSendByKey.has(activeKey)
    ) {
      channelOverride = null;
    }
    syncingTarget = true;
    try {
      wrap.dataset['composerMode'] = commandsOnly ? 'commands' : 'compose';
      if (pend) wrap.dataset['composerPending'] = 'true';
      else delete wrap.dataset['composerPending'];
      if (commandsOnly) {
        if (box.dataset['bareQuery'] !== 'true') box.dataset['bareQuery'] = 'true';
        syncBoxPlaceholder(COMMANDS_PLACEHOLDER, immediate);
        filesEl.hidden = true;
        attachPickerRef?.close(false);
        syncMetaVisibility();
      } else if (box.dataset['bareQuery'] !== undefined) {
        delete box.dataset['bareQuery'];
      }
      wrap.dataset['targetKind'] = t.kind;
      wrap.dataset['targetKey'] = key;
      const ts = opts.targetSpace?.peek();
      if (ts?.id) wrap.dataset['targetSpace'] = ts.id;
      else delete wrap.dataset['targetSpace'];
      syncAudienceUi(commandsOnly);
      if (t.kind === 'task') {
        wrap.dataset['targetTask'] = t.taskId;
        if (t.threadId) wrap.dataset['targetThread'] = t.threadId;
        else delete wrap.dataset['targetThread'];
      } else {
        delete wrap.dataset['targetTask'];
        delete wrap.dataset['targetThread'];
      }
      if (!changed) syncChannelTargetUi(t, comp, immediate);
    } finally {
      syncingTarget = false;
    }
    if (changed) loadDraftForKey(key);
    if (!commandsOnly) {
      renderAttachments();
      syncContextPrefill(nextPrefill, changed);
      if (wasPending && comp && !changed) tryPromoteInlineChannel(comp, true);
    } else if (isUntouchedPrefill()) {
      activePrefill = '';
      syncingTarget = true;
      try {
        box.value = '';
      } finally {
        syncingTarget = false;
      }
    }
    if (wasPending && !pend) queueMicrotask(() => settleDeferredComposerRef?.());
  };

  // Initial synchronous 0-RTT draft restore + contextual prefill (preserve in-flight stub input/popup state on adopt).
  loadDraftForKey(activeKey, Boolean(adopted && (prePageSearch || preVal.length > 0)));
  applyTargetUi(target.peek(), desiredPrefill(), opts.composer?.peek(), true);

  const stopTarget = effect(() => {
    const t = target.value;
    const prefill = opts.contextPrefill?.value ?? '';
    const comp = opts.composer ? opts.composer.value : undefined;
    const pend = opts.composer !== undefined && comp === null && Boolean(opts.composerPending?.value);
    const ok = opts.omniDraftKey?.value || 'omni';
    void opts.defaultChannel?.value;
    void opts.taskLabel?.value;
    void opts.drawerOpen?.value;
    void opts.view.value;
    void opts.targetSpace?.value;
    untrack(() => applyTargetUi(t, prefill, comp, false, ok, pend));
  });
  const stopProviders = effect(syncProviders);
  const stopQueue = effect(() => {
    const sync = opts.state.sync.value;
    const n = typeof sync.visiblePendingCount === 'number'
      ? sync.visiblePendingCount
      : opts.state.outbox.value.filter((e) => (e.status === 'queued' || e.status === 'inflight') && !e.quiet).length;
    const isOff = (opts.offline?.value ?? false) || sync.phase === 'offline';
    if (n > 0 && isOff) {
      queueBadge.textContent = `Offline \u00b7 ${n} queued`;
      queueBadge.hidden = false;
    } else {
      queueBadge.textContent = '';
      queueBadge.hidden = true;
    }
    syncMetaVisibility();
  });
  opts.signal.addEventListener('abort', () => {
    stopTarget();
    stopProviders();
    stopQueue();
    pendingSendByKey.clear();
    pendingFilesByKey.clear();
    failedComposeByKey.clear();
    composeInFlightKeys.clear();
    for (const list of pendingByKey.values()) {
      for (const entry of list) {
        entry.cancelled = true;
        entry.ac?.abort();
        entry.ac = null;
      }
    }
    pendingByKey.clear();
    for (const node of chipNodes.values()) node.dispose();
    chipNodes.clear();
  }, { once: true });

  const syncInputState = (): void => {
    syncMentionFilterBar();
    if (syncingTarget) return;
    pendingDraftSel = null;
    const val = box.value;
    if (tryPromoteInlineChannel(peekComposer(), true)) return;
    if (isTransientCommand(val) || (isCommandsOnlyMode() && val.trim().length > 0)) {
      if (preSlashText === null) preSlashText = isCommandsOnlyMode() ? '' : (opts.drafts.get(activeKey).text || activePrefill);
      const queued = pendingSendByKey.get(activeKey);
      if (queued?.composeSlash || (queued?.awaiting && parseChannelDirective(val, desiredPrefill())?.hasSpace)) queued.rawValue = val;
      wrap.dataset['commandMode'] = !isCommandsOnlyMode() && (val.startsWith('>') || val.startsWith('#')) && !box.popupOpen ? 'false' : 'true';
      setHint('');
      return;
    }
    if (val !== activePrefill) activePrefill = '';
    preSlashText = null;
    wrap.dataset['commandMode'] = 'false';
    if (isCommandsOnlyMode()) {
      setHint('');
      return;
    }
    const queued = pendingSendByKey.get(activeKey);
    if (queued) { queued.rawValue = val; delete queued.composeSlash; }
    setHint('');
    saveCurrentDraft();
  };
  box.addEventListener('imp-input', syncInputState, { signal: opts.signal });

  box.addEventListener('imp-close', () => {
    if (mentionFilterBar) mentionFilterBar.hidden = true;
  }, { signal: opts.signal });

  box.addEventListener('imp-select', (ev: Event) => {
    if (mentionFilterBar) mentionFilterBar.hidden = true;
    const trig = (ev as CustomEvent<{ trigger?: string }>).detail?.trigger;
    if (trig === '?' || trig === '>' || trig === '/' || (trig === '#' && !box.hasAttribute('data-page-search'))) {
      if (pendingSendByKey.get(activeKey)?.goFallback) cancelPendingSend(activeKey);
      preSlashText = null;
      wrap.dataset['commandMode'] = 'false';
      setHint('');
    }
  }, { signal: opts.signal });

  type SendOutcome =
    | { readonly ok: true; readonly value: unknown }
    | { readonly ok: false; readonly message: string };
  const withSync = (fn: () => void): void => {
    syncingTarget = true;
    try { fn(); } finally { syncingTarget = false; }
  };
  const replyToOf = (t: WorkbenchOmniboxTarget): string =>
    t.kind === 'thread' ? t.threadId : (t.kind === 'task' ? (t.threadId ?? '') : '');
  const parkPendingSend = (key: string, entry: PendingSend): false => {
    attachPickerRef?.close(false);
    pendingSendByKey.set(key, entry);
    setHint('');
    syncSendWaitUi();
    return false;
  };
  const rejectFailedAtts = (key: string): boolean =>
    countFailedForKey(key) > 0 && (setHint('Retry or remove failed attachments before sending.'), true);
  const runSendDispatch = async (
    atts: readonly OmniboxAttachment[],
    key: string,
    send: (prepare?: () => Promise<void>) => Promise<SendOutcome>,
    onFail: () => void,
  ): Promise<boolean> => {
    let reason: string | null = null;
    try {
      const prepareFn = atts.length && opts.onPrepareSendAttachments
        ? opts.onPrepareSendAttachments
        : undefined;
      let prepared: Promise<void> | null = null;
      const runPrepare = prepareFn
        ? () => (prepared ??= Promise.resolve(prepareFn(atts, key)))
        : undefined;
      const res = await send(runPrepare);
      if (runPrepare && !prepared) await runPrepare();
      if (!res.ok) reason = res.message;
      else if (isPlainRecord(res.value) && res.value['status'] === 'failed') reason = 'message rejected';
      else { if (atts.length) opts.onSentAttachments?.(atts, key); return true; }
    } catch (err: unknown) {
      reason = err instanceof Error ? err.message : String(err);
    }
    if (!opts.signal.aborted) {
      onFail();
      toast({ title: `Send failed: ${reason || 'rejected'}`, tone: 'danger', durationMs: 5000, document: doc });
    }
    return false;
  };

  const dispatchComposeSlash = async (
    spec: SlashAliasSpec,
    body: string,
    rawInput: string,
    curTarget: WorkbenchOmniboxTarget,
    curKey: string,
    restore: string,
    sentAttachments: readonly OmniboxAttachment[],
    sourceView?: string,
    channel?: string,
    sentChannelOverride?: string,
    returnTo?: Readonly<Record<string, string>>,
  ): Promise<boolean> => {
    const parsed = spec.parseArgs ? spec.parseArgs(body) : { body };
    if (parsed === null) {
      if (activeKey === curKey) setHint(spec.emptyHint ?? `Enter text after /${spec.slash}.`);
      return false;
    }
    composeInFlightKeys.add(curKey);
    const replyTo = replyToOf(curTarget);
    const args: Record<string, unknown> = {
      ...parsed,
      body,
      mentions: [...extractMentions(body)],
      attachments: [...sentAttachments],
      ...(replyTo ? { replyTo } : {}),
      ...(curTarget.kind === 'task' ? { taskId: curTarget.taskId } : {}),
      ...(channel ? { channel } : {}),
      ...(sourceView ? { sourceView } : {}),
      ...(returnTo ? { returnTo } : {}),
    };
    try {
      const ok = await runSendDispatch(
        sentAttachments,
        curKey,
        (prepare) => opts.dispatcher.dispatch(spec.commandId, args, { source: 'omnibox', target: box, ...(prepare ? { prepare } : {}) }),
        () => {
          if (sentAttachments.length) opts.onRestoreAttachments?.(sentAttachments, curKey);
          if (activeKey === curKey) {
            if (sentAttachments.length) {
              const seen = new Set(attachments.map((a) => a.blobId));
              attachments = [...sentAttachments.filter((a) => !seen.has(a.blobId)), ...attachments];
            }
            if (sentChannelOverride && channelOverride === null) channelOverride = sentChannelOverride;
            preSlashText = restore;
            withSync(() => {
              const n = rawInput.length;
              syncChannelTargetUi(target.peek(), opts.composer?.peek(), true, rawInput, [n, n]);
              if (box.value !== rawInput) box.value = rawInput;
              box.inputElement?.setSelectionRange(n, n);
            });
            wrap.dataset['commandMode'] = 'true';
            saveCurrentDraft();
            renderAttachments();
          } else {
            failedComposeByKey.set(curKey, rawInput);
            if (sentAttachments.length || sentChannelOverride) {
              opts.drafts.set(curKey, mergeRestoredDraft(opts.drafts.get(curKey), '', sentAttachments, Date.now(), opts.getDraftOrigin?.(curTarget, curKey), sentChannelOverride));
            }
          }
        },
      );
      if (ok && !opts.signal.aborted && activeKey === curKey && box.value === rawInput) {
        const wasFocused = box.inputElement !== null && doc.activeElement === box.inputElement;
        preSlashText = null;
        withSync(() => { box.value = restore; });
        wrap.dataset['commandMode'] = 'false';
        setHint('');
        if (box.mode === 'dock') settleComposerFocusAfterSend(box.inputElement, sendBtn, wasFocused);
      }
      return ok;
    } finally {
      composeInFlightKeys.delete(curKey);
    }
  };

  const runComposeSlash = async (
    spec: SlashAliasSpec,
    slash: ParsedSlashCommand,
    rawInput: string,
    capturedSourceView?: string | null,
    capturedChannelOverride?: string | null,
    capturedReturnTo?: Readonly<Record<string, string>>,
  ): Promise<boolean> => {
    const body = slash.arg.trim();
    if (!body || (spec.parseArgs && spec.parseArgs(body) === null)) {
      setHint(spec.emptyHint ?? `Enter text after /${spec.slash}.`);
      box.inputElement?.focus({ preventScroll: true });
      return false;
    }
    const comp = peekComposer();
    if (!comp) return false;
    const curKey = activeKey;
    if (composeInFlightKeys.has(curKey)) return false;
    const rawView = capturedSourceView === undefined ? opts.view.peek() : capturedSourceView;
    const sourceView = isValidSourceView(rawView) ? rawView : undefined;
    const routeView = typeof rawView === 'string' ? rawView : opts.view.peek();
    const onCompPage = Boolean(comp.targetPageId) && routeView === comp.targetPageId;
    const rawTarget = target.peek();
    const curTarget = rawTarget.kind === 'thread' && !onCompPage ? OMNI_TARGET : rawTarget;
    const known = readKnownChannels(comp);
    const rawOv = (capturedChannelOverride !== undefined ? capturedChannelOverride : channelOverride)?.trim() ?? '';
    let validOv: string | undefined;
    if (rawOv) {
      const found = findKnownChannel(normalizeChannelId(rawOv), known);
      if (!found) {
        setHint(unknownChannelHint(rawOv));
        return false;
      }
      validOv = found.id;
    }
    const defCh = peekDefaultChannel();
    const channel = validOv
      ?? (curTarget.kind === 'omni'
        ? (onCompPage ? (findKnownChannel(defCh, known) ? defCh : undefined) : DEFAULT_COMPOSER_CHANNEL)
        : undefined);
    const orig = capturedReturnTo ? undefined : opts.getDraftOrigin?.(curTarget, curKey);
    const returnTo = capturedReturnTo ?? (orig ? { view: orig.view, ...orig.params } : undefined);
    if (rejectFailedAtts(curKey)) return false;
    if (countUploadingForKey(curKey) > 0) {
      return parkPendingSend(curKey, {
        target: curTarget,
        composeSlash: true,
        ...(sourceView ? { sourceView } : {}),
        ...(channel ? { channel } : {}),
        ...(validOv ? { channelOverride: validOv } : {}),
        ...(returnTo ? { returnTo } : {}),
        rawValue: rawInput,
      });
    }
    const restore = preSlashText ?? opts.drafts.get(curKey).text;
    const sentAttachments = [...attachments];
    const hadChip = box.target !== null;
    pendingSendByKey.delete(curKey);
    pendingOverrideByKey.delete(curKey);
    box.dispatchEvent(new CustomEvent('imp-before-submit', { bubbles: false }));
    attachPickerRef?.close(false);
    preSlashText = restore;
    attachments = [];
    readyOrderByKey.delete(curKey);
    channelOverride = null;
    saveCurrentDraft();
    if (hadChip) syncChannelTargetUi(rawTarget, comp, true, rawInput, [rawInput.length, rawInput.length]);
    renderAttachments();
    setHint('');
    return dispatchComposeSlash(spec, body, rawInput, curTarget, curKey, restore, sentAttachments, sourceView, channel, validOv, returnTo);
  };

  const runDirectSlash = async (
    slash: ParsedSlashCommand,
    rawInput = box.value,
    capturedSourceView?: string | null,
    capturedChannelOverride?: string | null,
    capturedReturnTo?: Readonly<Record<string, string>>,
  ): Promise<boolean> => {
    if (!slash.name) return false;
    if (slash.name.toLowerCase() === 'space') {
      const curSpaces = opts.spaces?.peek() ?? [];
      const curLinked = opts.linkedWorkbenches?.peek() ?? [];
      if (shouldShowSpaceFilter(curSpaces, curLinked)) {
        const arg = slash.arg.trim().toLowerCase();
        const next = arg === 'all' ? '' : arg === 'personal' ? (opts.primaryStoreId ?? PRIMARY_SPACE_ID) : arg;
        const known = next === '' || next === (opts.primaryStoreId ?? PRIMARY_SPACE_ID) || curSpaces.some((s) => s.id === next);
        if (!known) {
          setHint(`Unknown space "${slash.arg.trim()}"`);
          return false;
        }
        const restore = preSlashText ?? opts.drafts.get(activeKey).text;
        preSlashText = null;
        box.dispatchEvent(new CustomEvent('imp-before-submit', { bubbles: false }));
        box.value = restore;
        wrap.dataset['commandMode'] = 'false';
        setHint('');
        if (opts.dispatcher.resolveCommand('workbench.space.set', box)) {
          const res = await opts.dispatcher.dispatch('workbench.space.set', { store: next }, { source: 'omnibox', target: box });
          return res.ok;
        }
        opts.onSwitchSpace?.(next);
        return true;
      }
    }
    let spec = findSlashAlias(slash.name);
    let direct = !slash.arg && opts.dispatcher.resolveCommand(slash.name, box);
    if (!spec && !direct && opts.ensurePlugins) {
      await opts.ensurePlugins();
      if (opts.signal.aborted) return false;
      spec = findSlashAlias(slash.name);
      direct = !slash.arg && opts.dispatcher.resolveCommand(slash.name, box);
    }
    if (spec?.compose) {
      return runComposeSlash(spec, slash, rawInput, capturedSourceView, capturedChannelOverride, capturedReturnTo);
    }
    const specArgs = spec ? (spec.parseArgs ? spec.parseArgs(slash.arg) : (slash.arg ? null : undefined)) : null;
    const cmdId = spec && specArgs !== null ? spec.commandId : (direct ? slash.name : '');
    if (cmdId) {
      const restore = preSlashText ?? opts.drafts.get(activeKey).text;
      preSlashText = null;
      if (specArgs !== null || slash.name !== 'speech2text.toggle') {
        box.dispatchEvent(new CustomEvent('imp-before-submit', { bubbles: false }));
      }
      box.value = restore;
      wrap.dataset['commandMode'] = 'false';
      setHint('');
      return (await opts.dispatcher.dispatch(cmdId, specArgs ?? undefined, { source: 'omnibox', target: box })).ok;
    }
    const nlHint = prefersEnterNewline(doc.defaultView) ? 'Enter' : 'Shift+Enter';
    setHint(`Unknown command ${slash.raw} \u2014 ${isCommandsOnlyMode() ? 'type / to browse commands or ? to jump' : `${nlHint} for newline or leading space to send literally`}`);
    return false;
  };

  // Capture Enter on unrecognized /command (leak guard), channel overrides, and attachment-only submit.
  const inp = box.inputElement;
  if (inp) {
    inp.addEventListener('select', () => {
      if (!isTransientCommand(box.value)) {
        savedSel = [inp.selectionStart ?? 0, inp.selectionEnd ?? 0];
      }
    }, { signal: opts.signal });

    let focusFromPointer = false;
    inp.addEventListener('pointerdown', () => { focusFromPointer = true; }, { passive: true, signal: opts.signal });
    inp.addEventListener('pointercancel', () => { focusFromPointer = false; }, { signal: opts.signal });
    inp.addEventListener('blur', () => {
      focusFromPointer = false;
      if (!isTransientCommand(box.value)) {
        savedSel = [inp.selectionStart ?? 0, inp.selectionEnd ?? 0];
      }
    }, { signal: opts.signal });
    inp.addEventListener('focus', () => {
      const byPointer = focusFromPointer;
      focusFromPointer = false;
      pendingDraftSel = null;
      if (!byPointer && isUntouchedPrefill()) inp.setSelectionRange(box.value.length, box.value.length);
    }, { signal: opts.signal });

    // Keep data-command-mode synced when Escape (incl. doc-level focus-scope preemptor)
    // or outside click dismisses a leading `>` / `#` popup without emitting `imp-input`.
    if (typeof MutationObserver === 'function') {
      const popObs = new MutationObserver(() => {
        if (opts.signal.aborted) return;
        const v = inp.value;
        if ((v.startsWith('>') && !v.includes('\n')) || isLeadingTagQuery(v)) {
          wrap.dataset['commandMode'] = box.popupOpen ? 'true' : 'false';
        }
      });
      popObs.observe(inp, { attributes: true, attributeFilter: ['aria-expanded'] });
      opts.signal.addEventListener('abort', () => popObs.disconnect(), { once: true });
    }
    inp.addEventListener('compositionstart', () => { inpComposing = true; }, { signal: opts.signal });
    inp.addEventListener('compositionend', () => { inpComposing = false; }, { signal: opts.signal });
    inp.addEventListener('keydown', (ev: KeyboardEvent) => {
      if (isImeComposing(ev, inpComposing)) return;
      const plain = !ev.ctrlKey && !ev.metaKey && !ev.altKey && !ev.shiftKey;
      if (plain && ev.key === 'Escape' && box.popupOpen && (inp.value.startsWith('>') || isLeadingTagQuery(inp.value))) {
        queueMicrotask(() => {
          if (!opts.signal.aborted && !box.popupOpen) wrap.dataset['commandMode'] = 'false';
        });
      }
      if (
        plain
        && ev.key === 'Backspace'
        && channelOverride !== null
        && !isCommandsOnlyMode()
        && !box.popupOpen
        && (inp.selectionStart ?? 0) === 0
        && (inp.selectionEnd ?? 0) === 0
      ) {
        ev.preventDefault();
        ev.stopImmediatePropagation();
        clearChannelOverride();
        return;
      }
      if (
        plain
        && ev.key === 'Tab'
        && box.popupOpen
        && !isCommandsOnlyMode()
        && !box.hasAttribute('data-page-search')
        && inp.value.startsWith('>')
        && !inp.value.includes('\n')
      ) {
        const comp = peekComposer();
        const activeId = inp.getAttribute('aria-activedescendant');
        const byId = activeId ? doc.getElementById(activeId) : null;
        const activeOpt = (byId && box.contains(byId) ? byId : null)
          ?? box.querySelector<HTMLElement>('[data-part="option"]:not([aria-disabled="true"])');
        if (comp && activeOpt && activeOpt.getAttribute('aria-disabled') !== 'true') {
          const chId = extractGoChannelId(activeOpt.dataset['itemId'] ?? '');
          const found = findKnownChannel(chId, readKnownChannels(comp));
          if (found) {
            ev.preventDefault();
            ev.stopImmediatePropagation();
            const dir = parseChannelDirective(inp.value);
            const nextText = dir && dir.rest.length > 0 ? dir.body : (preSlashText ?? '');
            applyChannelOverride(found.id, nextText, [nextText.length, nextText.length]);
            return;
          }
        }
      }
      const action = resolveEnterKeyAction(ev, { enterNewline: prefersEnterNewline(doc.defaultView), composing: inpComposing });
      if (ev.key === 'Enter' && (plain || action === 'submit')) {
        const slash = matchSlash(inp.value);
        if (slash !== null) {
          const spec = findSlashAlias(slash.name);
          const hasExactWithArg = Boolean(spec && slash.arg && (spec.compose || (spec.parseArgs && spec.parseArgs(slash.arg) !== null)));
          const activeId = box.popupOpen ? inp.getAttribute('aria-activedescendant') : null;
          const hasSelectedOption = Boolean(activeId);
          const activeItemId = activeId ? (doc.getElementById(activeId)?.dataset['itemId'] ?? '') : '';
          const hasInlinePick = Boolean(spec?.compose && slash.arg && activeId && !activeItemId.startsWith('slash:') && !activeItemId.startsWith('cmd:'));
          const isComposeEmpty = Boolean(spec?.compose && !slash.arg && action === 'submit');
          if (!hasInlinePick && (isComposeEmpty || (hasExactWithArg && (action === 'submit' || (box.popupOpen && !spec?.compose))) || (action === 'submit' && !hasSelectedOption))) {
            ev.preventDefault();
            ev.stopImmediatePropagation();
            void runDirectSlash(slash, inp.value);
          }
          return;
        }
        if (action === 'submit' && !box.loading && !isCommandsOnlyMode()) {
          const comp = peekComposer();
          const dir = (comp || isComposerPending()) ? parseChannelDirective(inp.value, desiredPrefill()) : null;
          if (dir && dir.syntax === 'go' && (dir.hasSpace || hasSendableAttachments())) {
            const found = comp ? findKnownChannel(dir.channel, readKnownChannels(comp)) : null;
            const hasSelectedOption = box.popupOpen && inp.hasAttribute('aria-activedescendant');
            const mayResolve = !found && hasSelectedOption && Boolean(dir.channel) && (
              isComposerPending()
              || (dir.channel !== DEFAULT_COMPOSER_CHANNEL && Boolean(opts.ensureChannelsReady?.()))
            );
            if (found || !hasSelectedOption || mayResolve) {
              ev.preventDefault();
              ev.stopImmediatePropagation();
              if (submitMessage(inp.value, false, undefined, undefined, false, hasSelectedOption && !found) && box.value !== '') {
                syncingTarget = true;
                try { box.value = ''; } finally { syncingTarget = false; }
                syncSendForAttachments();
              }
              return;
            }
          }
        }
        if (action === 'submit' && !box.loading && inp.value.trim().length === 0 && hasSendableAttachments() && !box.popupOpen) {
          ev.preventDefault();
          ev.stopImmediatePropagation();
          submitMessage('');
        }
      }
    }, { capture: true, signal: opts.signal });

    const handleFiles = (files: FileList | null): void => {
      if (!files || files.length === 0 || !canAcceptAttachments()) return;
      attachPickerRef?.close(false);
      stageOrBufferFiles(Array.from(files), activeKey);
    };

    inp.addEventListener('paste', (ev: ClipboardEvent) => {
      if (!canAcceptAttachments()) return;
      const files = ev.clipboardData?.files;
      if (files && files.length > 0) {
        ev.preventDefault();
        void handleFiles(files);
      }
    }, { signal: opts.signal });

    wrap.addEventListener('dragover', (ev: DragEvent) => {
      if (canAcceptAttachments() && ev.dataTransfer?.types.includes('Files')) ev.preventDefault();
    }, { signal: opts.signal });

    wrap.addEventListener('drop', (ev: DragEvent) => {
      if (!canAcceptAttachments()) return;
      const files = ev.dataTransfer?.files;
      if (files && files.length > 0) {
        ev.preventDefault();
        void handleFiles(files);
      }
    }, { signal: opts.signal });
  }

  const stageOrBufferFiles = (files: readonly File[], originKey = activeKey): number => {
    if (files.length === 0 || opts.signal.aborted) return 0;
    if (attachmentsAllowed()) return stageFilesOptimistically(files, originKey);
    if (!isComposerPending()) return 0;
    notePendingOrigin(originKey);
    const list = pendingFilesByKey.get(originKey) ?? [];
    list.push(...files);
    pendingFilesByKey.set(originKey, list);
    if (originKey === activeKey) syncSendForAttachments();
    requestComposer();
    return files.length;
  };

  const restoreDraftIntoTarget = (
    restoreTarget: WorkbenchOmniboxTarget,
    body: string,
    atts: readonly OmniboxAttachment[],
    explicitKey?: string,
    restoreChannelOverride?: string | null,
    extras?: RestoreDraftExtras,
  ): void => {
    const key = explicitKey ?? resolveKey(restoreTarget);
    const merged = mergeRestoredDraft(
      opts.drafts.get(key),
      body,
      atts,
      Date.now(),
      opts.getDraftOrigin?.(restoreTarget, key),
      restoreChannelOverride,
      extras,
    );
    opts.drafts.set(key, merged);
    if (atts.length > 0) opts.onRestoreAttachments?.(atts, key);
    if (key === activeKey) loadDraftForKey(key);
  };

  const attachPicker = mountAttachmentPicker({
    doc,
    wrap,
    box,
    sendBtn,
    view: opts.view,
    sources: effectiveAttachmentSources,
    client: opts.attachmentClient,
    offline: opts.offline,
    uploadFallback: (file, originKey, sig) => opts.uploadAttachment(file, originKey, sig),
    getOriginKey: () => activeKey,
    getSelectedBlobIds,
    getAttachmentCount: getTotalAttachmentCountForKey,
    onStageFiles: (files, originKey) => stageOrBufferFiles(files, originKey),
    onStageRecent: (item, originKey) => stageRecentOptimistically(item, originKey),
    onRemoveByBlobId: (blobId, originKey) => removeAttachmentByBlobId(blobId, originKey),
    onAttach: (att, originKey) => { appendAttachment(att, originKey); },
    onAfterAttach: () => {
      if (!shouldSuppressAutoFocus(doc.defaultView)) {
        box.inputElement?.focus({ preventScroll: true });
      }
    },
    signal: opts.signal,
  });
  attachPickerRef = attachPicker;

  if (sendBtn) {
    box.addEventListener('imp-input', syncSendForAttachments, { signal: opts.signal });
    if (typeof MutationObserver === 'function') {
      const sendObs = new MutationObserver(() => {
        if (hasSendableAttachments() || isComposeSlashText(box.value)) syncSendForAttachments();
      });
      sendObs.observe(sendBtn, { attributes: true, attributeFilter: ['disabled', 'data-ready'] });
      opts.signal.addEventListener('abort', () => sendObs.disconnect(), { once: true });
    }
    const takeAttFocus = attachSendFocusGuard(sendBtn, () => box.inputElement, opts.signal, () => box.mode === 'dock' && !box.popupOpen);
    // Capture phase runs ahead of <imp-omnibox>'s attachPress bubble listener, which otherwise
    // swallows clicks while text is empty even when draft attachments are ready to send.
    sendBtn.addEventListener('click', (ev) => {
      const emptyAtt = box.value.trim().length === 0 && hasSendableAttachments() && !box.popupOpen;
      const bareGoAtt = !emptyAtt && isBareKnownGoWithAttachment();
      const composeSlash = !emptyAtt && !bareGoAtt && box.popupOpen && isComposeSlashText(box.value);
      if (!box.loading && (emptyAtt || bareGoAtt || composeSlash)) {
        ev.preventDefault();
        ev.stopImmediatePropagation();
        const keep = (takeAttFocus() && ev.detail > 0) || (box.inputElement !== null && doc.activeElement === box.inputElement);
        if (submitMessage(bareGoAtt || composeSlash ? box.value : '', keep) && box.value !== '') {
          syncingTarget = true;
          try { box.value = ''; } finally { syncingTarget = false; }
          syncSendForAttachments();
        }
      }
    }, { capture: true, signal: opts.signal });
  }

  const dispatchTargetMessage = (
    comp: WorkbenchComposerContribution,
    curTarget: WorkbenchOmniboxTarget,
    curKey: string,
    rawValue: string,
    sentAttachments: readonly OmniboxAttachment[],
    taskReplyCommandId = '',
    sourceView?: string,
    channel?: string,
    sentChannelOverride?: string,
    restoreTarget: WorkbenchOmniboxTarget = curTarget,
  ): void => {
    const trimmed = rawValue.trim();
    const body = rawValue.startsWith(' /') ? rawValue.slice(1) : trimmed;
    const mentions = extractMentions(body);
    const ts = opts.targetSpace?.peek();
    const keySpace = parseSpaceDraftKey(curKey, opts.primaryStoreId);
    const savedDraft = opts.drafts.get(curKey);
    const spaceMismatch = Boolean(
      ts && (
        (keySpace.isScoped && keySpace.storeId !== ts.id)
        || (savedDraft.storeId && savedDraft.storeId !== ts.id)
        || sentAttachments.some((a) => a.storeId && a.storeId !== ts.id)
      ),
    );
    if (spaceMismatch) {
      restoreDraftIntoTarget(restoreTarget, body, sentAttachments, curKey, sentChannelOverride);
      toast({ title: 'Cross-space write blocked — draft/attachment belongs to another space.', tone: 'danger', durationMs: 5000, document: doc });
      return;
    }
    const spaceArgs = ts ? { storeId: ts.id, ...(ts.storeUid ? { storeUid: ts.storeUid } : {}) } : {};

    const sendDispatch = (prepare?: () => Promise<void>): Promise<SendOutcome> => {
      if (curTarget.kind === 'task') {
        const replyCmd = taskReplyCommandId.trim();
        if (replyCmd && opts.dispatcher.resolveCommand(replyCmd, box)) {
          return opts.dispatcher.dispatch(
            replyCmd,
            {
              taskId: curTarget.taskId,
              ...(curTarget.threadId ? { threadId: curTarget.threadId } : {}),
              body,
              mentions: [...mentions],
              attachments: [...sentAttachments],
              ...(sourceView ? { sourceView } : {}),
              ...spaceArgs,
            },
            { source: 'omnibox', target: box, ...(prepare ? { prepare } : {}) },
          );
        }
        const enqueue = opts.state.enqueue;
        if (typeof enqueue === 'function') {
          return (prepare ? prepare() : Promise.resolve()).then(() => enqueueReplySend(
            { outbox: opts.state.outbox, enqueue: (tx) => enqueue.call(opts.state, tx) },
            { target: curTarget, body, mentions, attachments: sentAttachments, ...(sourceView ? { sourceView } : {}), ...spaceArgs },
          )).then((entry) => ({ ok: true, value: { clientOpId: entry.clientOpId, status: entry.status } }));
        }
      }
      const replyTo = replyToOf(curTarget);
      return opts.dispatcher.dispatch(
        comp.commandId,
        {
          body,
          mentions: [...mentions],
          attachments: [...sentAttachments],
          ...(replyTo ? { replyTo } : {}),
          ...(channel ? { channel } : {}),
          ...(sourceView ? { sourceView } : {}),
          ...spaceArgs,
        },
        { source: 'omnibox', target: box, ...(prepare ? { prepare } : {}) },
      );
    };
    void runSendDispatch(sentAttachments, curKey, sendDispatch, () =>
      restoreDraftIntoTarget(restoreTarget, body, sentAttachments, curKey, sentChannelOverride),
    );

    const onCompNow = opts.view.peek() === comp.targetPageId;
    const redirectedOnComp = onCompNow
      && Boolean(sentChannelOverride)
      && (restoreTarget.kind === 'thread' || sentChannelOverride !== peekDefaultChannel());
    if (curTarget.kind !== 'task' && (!onCompNow || redirectedOnComp)) {
      const queuedNow = opts.offline?.peek() === true;
      const pageTitle = opts.getPageTitle?.(comp.targetPageId) ?? comp.targetPageId;
      const dest = curTarget.kind === 'thread'
        ? 'Thread'
        : (sentChannelOverride ? `> ${sentChannelOverride}` : pageTitle);
      const label = queuedNow ? `Queued for ${dest}` : `Sent to ${dest}`;
      const jumpCh = curTarget.kind === 'thread' ? undefined : channel;
      toast({
        title: label,
        tone: 'neutral',
        durationMs: 2500,
        ...(opts.jumpToTarget
          ? {
              action: {
                label: 'View',
                onAction: () =>
                  opts.jumpToTarget!(
                    comp.targetPageId,
                    curTarget.kind === 'thread' ? curTarget.threadId : undefined,
                    jumpCh,
                  ),
              },
            }
          : {}),
        document: doc,
      });
    }
  };

  const queuePendingChannelWait = (key: string, entry: PendingSend, prefill = ''): boolean => {
    if (entry.channelsChecked || !opts.ensureChannelsReady) return false;
    const dir = parseChannelDirective(entry.rawValue, prefill);
    const reqCh = dir ? dir.channel : normalizeChannelId(entry.channelOverride);
    if (!reqCh || reqCh === DEFAULT_COMPOSER_CHANNEL) return false;
    const wait = opts.ensureChannelsReady();
    if (!wait) return false;
    const next: PendingSend = { ...entry, awaiting: 'channels', channelsChecked: true };
    pendingSendByKey.set(key, next);
    if (key === activeKey) {
      setHint('');
      syncSendWaitUi();
    }
    void wait.then(() => {
      if (opts.signal.aborted) return;
      const cur = pendingSendByKey.get(key);
      if (cur === next && cur.awaiting === 'channels') {
        delete cur.awaiting;
        maybeFlushPendingSend(key);
      }
    });
    return true;
  };

  const activateSelectedGoOption = (expectedValue: string): boolean => {
    const el = box.inputElement;
    if (!el || !box.popupOpen || box.value !== expectedValue) return false;
    const activeId = el.getAttribute('aria-activedescendant');
    const opt = activeId ? doc.getElementById(activeId) : null;
    if (!opt || !box.contains(opt) || opt.getAttribute('aria-disabled') === 'true') return false;
    opt.click();
    return true;
  };

  const submitMessage = (
    rawValue: string,
    keepFocus = false,
    capturedSourceView?: string | null,
    capturedChannelOverride?: string | null,
    channelsChecked = false,
    goFallback = false,
    capturedReturnTo?: Readonly<Record<string, string>>,
  ): boolean => {
    const slash = matchSlash(rawValue);
    if (slash !== null) {
      void runDirectSlash(slash, rawValue, capturedSourceView, capturedChannelOverride, capturedReturnTo);
      return false;
    }
    const baseTarget = target.peek();
    const curKey = activeKey;
    const rawView = capturedSourceView === undefined ? opts.view.peek() : capturedSourceView;
    const sourceView = isValidSourceView(rawView) ? rawView : undefined;
    const effOverride = capturedChannelOverride !== undefined ? capturedChannelOverride : channelOverride;
    const prefill = desiredPrefill();
    const hasAtt = hasSendableAttachments();
    const taskReplyCommandId = baseTarget.kind === 'task' ? (opts.taskReplyCommandId?.peek() ?? '').trim() : '';
    const comp = peekComposer();
    if (!comp) {
      if (!isComposerPending() || !opts.ensureComposer) return false;
      if (rawValue.trim().length === 0 && !hasAtt) return false;
      const dir = parseChannelDirective(rawValue, prefill);
      if (dir && dir.syntax === 'go' && !dir.hasSpace && !hasAtt) return false;
      if (rejectFailedAtts(curKey)) return false;
      parkPendingSend(curKey, {
        target: baseTarget,
        ...(taskReplyCommandId ? { taskReplyCommandId } : {}),
        ...(sourceView ? { sourceView } : {}),
        ...(effOverride ? { channelOverride: effOverride } : {}),
        rawValue,
        awaiting: 'composer',
        ...(goFallback ? { goFallback: true } : {}),
      });
      requestComposer();
      return false;
    }
    const routeView = typeof rawView === 'string' ? rawView : opts.view.peek();
    const known = readKnownChannels(comp);
    const route = resolveOmniboxSendRoute({
      rawValue,
      target: baseTarget,
      view: routeView,
      targetPageId: comp.targetPageId,
      channelOverride: effOverride,
      contextPrefill: prefill,
      hasAttachments: hasAtt,
      channels: known,
    });
    if (route.kind === 'error') {
      if (queuePendingChannelWait(curKey, {
        target: baseTarget,
        ...(taskReplyCommandId ? { taskReplyCommandId } : {}),
        ...(sourceView ? { sourceView } : {}),
        ...(effOverride ? { channelOverride: effOverride } : {}),
        rawValue,
        channelsChecked,
        ...(goFallback ? { goFallback: true } : {}),
      }, prefill)) {
        return false;
      }
      if (goFallback && activateSelectedGoOption(rawValue)) return false;
      setHint(route.message);
      return false;
    }
    if (route.kind === 'promote') {
      applyChannelOverride(route.channel.id, route.body, [route.body.length, route.body.length]);
      return false;
    }
    if (route.kind === 'empty') return false;
    if (rejectFailedAtts(curKey)) return false;
    if (countUploadingForKey(curKey) > 0) {
      if (route.channelOverride && (channelOverride !== route.channelOverride || route.rawBody !== rawValue)) {
        applyChannelOverride(route.channelOverride, route.rawBody, [route.rawBody.length, route.rawBody.length]);
      }
      const defCh = peekDefaultChannel();
      const queuedChannel = route.channel
        ?? (route.target.kind === 'omni' && findKnownChannel(defCh, known) ? defCh : undefined);
      return parkPendingSend(curKey, {
        target: route.target,
        ...(taskReplyCommandId ? { taskReplyCommandId } : {}),
        ...(sourceView ? { sourceView } : {}),
        ...(queuedChannel ? { channel: queuedChannel } : {}),
        ...(route.channelOverride ? { channelOverride: route.channelOverride } : {}),
        rawValue: route.rawBody,
      });
    }
    const wasFocused = keepFocus || (box.inputElement !== null && doc.activeElement === box.inputElement);
    pendingSendByKey.delete(curKey);
    pendingOverrideByKey.delete(curKey);
    box.dispatchEvent(new CustomEvent('imp-before-submit', { bubbles: false }));
    const sentAttachments = [...attachments];
    const hadChip = box.target !== null;

    attachPicker.close(false);
    // Same-frame local clear + optimistic durable outbox commit.
    batch(() => {
      attachments = [];
      readyOrderByKey.delete(curKey);
      savedSel = [0, 0];
      preSlashText = null;
      activePrefill = '';
      channelOverride = null;
      opts.drafts.clear(curKey);
    });
    if (hadChip) syncChannelTargetUi(baseTarget, comp, true, '', [0, 0]);
    else syncChannelTargetUi(baseTarget, comp, true);
    renderAttachments();
    setHint('');
    wrap.dataset['commandMode'] = 'false';

    dispatchTargetMessage(
      comp,
      route.target,
      curKey,
      route.rawBody,
      sentAttachments,
      taskReplyCommandId,
      sourceView,
      route.channel,
      route.channelOverride,
      baseTarget,
    );

    // Settle focus in the docked input (blur on mobile phones to dismiss the soft keyboard; keep focus/caret on desktop).
    if (box.mode === 'dock') settleComposerFocusAfterSend(box.inputElement, sendBtn, wasFocused);
    savedSel = [0, 0];
    if (overrideKey !== null || desiredPrefill()) {
      // Re-apply after <imp-omnibox>'s synchronous post-submit clear without stealing focus or clobbering input.
      queueMicrotask(() => {
        if (
          opts.signal.aborted
          || activeKey !== curKey
          || box.value
          || box.inputElement?.value
          || inpComposing
          || hasAnyActiveAttachment()
        ) return;
        if (overrideKey === curKey) {
          overrideKey = null;
          activeKey = resolveKey(target.peek());
          lastRouteKey = activeKey;
          wrap.dataset['targetKey'] = activeKey;
          if (!isDraftEmpty(opts.drafts.get(activeKey))) { loadDraftForKey(activeKey); return; }
        }
        if (desiredPrefill() && isDraftEmpty(opts.drafts.get(activeKey))) {
          syncContextPrefill(desiredPrefill(), true);
        }
      });
    }
    return true;
  };

  flushPendingSendRef = (key: string): void => {
    const queued = pendingSendByKey.get(key);
    if (!queued || opts.signal.aborted) return;
    pendingSendByKey.delete(key);
    if (key === activeKey) {
      syncSendWaitUi();
      const val = isTransientCommand(box.value) ? queued.rawValue : box.value;
      const wasFocused = box.inputElement !== null && doc.activeElement === box.inputElement;
      if (submitMessage(val, false, queued.sourceView ?? null, channelOverride ?? queued.channelOverride ?? null, queued.channelsChecked === true, queued.goFallback === true, queued.returnTo)) {
        syncingTarget = true;
        try {
          if (box.value !== '') box.value = '';
        } finally {
          syncingTarget = false;
        }
        syncSendForAttachments();
        if (box.mode === 'dock') settleComposerFocusAfterSend(box.inputElement, sendBtn, wasFocused);
        savedSel = [0, 0];
      }
      return;
    }
    const comp = peekComposer();
    if (!comp) return;
    const draft = opts.drafts.get(key);
    if (queued.composeSlash) {
      const slash = matchSlash(queued.rawValue);
      const spec = slash ? findSlashAlias(slash.name) : undefined;
      const qBody = slash?.arg.trim() ?? '';
      if (!slash || !spec?.compose || !qBody || (spec.parseArgs && spec.parseArgs(qBody) === null)) {
        failedComposeByKey.set(key, queued.rawValue);
        return;
      }
      const sentAttachments = [...draft.attachments];
      readyOrderByKey.delete(key);
      pendingOverrideByKey.delete(key);
      if (draft.text.length > 0) {
        opts.drafts.set(key, {
          text: draft.text,
          attachments: [],
          selectionStart: draft.selectionStart,
          selectionEnd: draft.selectionEnd,
          updatedMs: Date.now(),
          ...(draft.origin ? { origin: draft.origin } : {}),
        });
      } else {
        opts.drafts.clear(key);
      }
      void dispatchComposeSlash(
        spec,
        slash.arg.trim(),
        queued.rawValue,
        queued.target,
        key,
        draft.text,
        sentAttachments,
        queued.sourceView,
        queued.channel,
        queued.channelOverride,
        queued.returnTo,
      );
      return;
    }
    const val = parseChannelDirective(queued.rawValue)?.hasSpace ? queued.rawValue : (draft.text || queued.rawValue);
    const sentAttachments = [...draft.attachments];
    const route = resolveOmniboxSendRoute({
      rawValue: val,
      target: queued.target,
      view: queued.sourceView ?? opts.view.peek(),
      targetPageId: comp.targetPageId,
      channelOverride: queued.channelOverride ?? draft.channelOverride ?? null,
      hasAttachments: sentAttachments.length > 0,
      channels: readKnownChannels(comp),
    });
    if (route.kind !== 'send') {
      if (route.kind === 'error') {
        const effOv = queued.channelOverride ?? draft.channelOverride;
        if (queuePendingChannelWait(key, { ...queued, rawValue: val, ...(effOv ? { channelOverride: effOv } : {}) })) return;
        if (!queued.goFallback) toast({ title: route.message, tone: 'warn', durationMs: 5000, document: doc });
      }
      return;
    }
    readyOrderByKey.delete(key);
    pendingOverrideByKey.delete(key);
    opts.drafts.clear(key);
    dispatchTargetMessage(
      comp,
      route.target,
      key,
      route.rawBody,
      sentAttachments,
      queued.taskReplyCommandId ?? '',
      queued.sourceView,
      route.channel ?? queued.channel,
      route.channelOverride,
      queued.target,
    );
  };

  settleDeferredComposerRef = (): void => {
    if (opts.signal.aborted || isComposerPending()) return;
    const comp = peekComposer();
    const allowAtt = attachmentsAllowed();
    const blockedKeys = new Set<string>();
    if (pendingFilesByKey.size > 0) {
      const entries = [...pendingFilesByKey.entries()];
      pendingFilesByKey.clear();
      for (const [k, files] of entries) {
        if (!allowAtt || stageFilesOptimistically(files, k) < files.length) blockedKeys.add(k);
      }
      syncSendForAttachments();
    }
    const noAttHint = 'Attachments are not supported by this composer.';
    for (const [k, q] of [...pendingSendByKey.entries()]) {
      if (q.awaiting !== 'composer') continue;
      if (!comp) {
        if (q.goFallback && k === activeKey && activateSelectedGoOption(q.rawValue)) {
          cancelPendingSend(k);
        } else {
          cancelPendingSend(k, 'Composer unavailable \u2014 type / for commands or ? to jump.');
        }
        continue;
      }
      if (blockedKeys.has(k)) {
        cancelPendingSend(k, allowAtt ? undefined : noAttHint);
        continue;
      }
      delete q.awaiting;
      maybeFlushPendingSend(k);
    }
    if (comp && !allowAtt && blockedKeys.has(activeKey)) setHint(noAttHint);
  };

  box.addEventListener('imp-action', (ev: Event) => {
    const detail = (ev as CustomEvent<{ id?: string; value?: string; sourceView?: string; goFallback?: boolean }>).detail;
    if (!detail) return;
    if (detail.id === 'clear-target') {
      ev.preventDefault();
      if (channelOverride !== null) {
        clearChannelOverride();
      } else if (target.peek().kind !== 'omni') {
        opts.chipDismissed.value = true;
      }
      return;
    }
    if (detail.id === 'submit') {
      const ok = submitMessage(
        typeof detail.value === 'string' ? detail.value : box.value,
        false,
        typeof detail.sourceView === 'string' ? detail.sourceView : undefined,
        undefined,
        false,
        detail.goFallback === true,
      );
      if (!ok) ev.preventDefault();
    }
  }, { signal: opts.signal });

  if (adopted) {
    if (preVal.length > 0) {
      if (box.value !== preVal) {
        const tm = preOpen ? /^([?>#/@])(.*)$/s.exec(preVal.trimStart()) : null;
        if (tm) {
          box.openBrowse(tm[1] as OmniboxTrigger, tm[2] || undefined);
        } else {
          box.value = preVal;
        }
      }
      if (!preOpen && !prePageSearch && box.popupOpen) {
        box.closeModal(false);
      }
      syncInputState();
      syncSendForAttachments();
      const inpEl = box.inputElement;
      if (preFocused && inpEl) {
        if (doc.activeElement !== inpEl) inpEl.focus({ preventScroll: true });
        if (preSel && box.value === preVal && (inpEl.selectionStart !== preSel[0] || inpEl.selectionEnd !== preSel[1])) {
          try { inpEl.setSelectionRange(preSel[0], preSel[1]); } catch { /* ignore */ }
        }
      }
    } else if (!preOpen && !prePageSearch && box.popupOpen) {
      box.closeModal(false);
    }
    if (adopted.files && adopted.files.length > 0 && canAcceptAttachments()) {
      stageOrBufferFiles(adopted.files, activeKey);
    }
  }

  void opts.drafts
    .hydrateAsync(() => {
      const inp = box.inputElement;
      return inp && doc.activeElement === inp && box.value.length > 0 && !isUntouchedPrefill() ? activeKey : null;
    })
    .then(() => {
      if (!opts.signal.aborted && (box.value.length === 0 || isUntouchedPrefill())
          && !hasAnyActiveAttachment() && !isDraftEmpty(opts.drafts.get(activeKey))) {
        loadDraftForKey(activeKey);
      }
    });

  return {
    target,
    element: box,
    focus(selectIfFocused = true) {
      requestComposer();
      const el = box.inputElement;
      if (!el) return;
      const already = doc.activeElement === el;
      const pending = pendingDraftSel;
      pendingDraftSel = null;
      // Read the editor's tracked caret before openAndFocus() so mid-draft carets survive
      // both contenteditable focus resets and unfocused windows where blur/focus do not fire.
      const [rawStart, rawEnd] = pending ?? [el.selectionStart ?? savedSel[0], el.selectionEnd ?? savedSel[1]];
      box.openAndFocus();
      if (already && selectIfFocused && el.value.length > 0) {
        el.select();
      } else if (!already) {
        const s = Math.min(rawStart, el.value.length);
        const e = Math.min(Math.max(s, rawEnd), el.value.length);
        if (!isTransientCommand(el.value)) savedSel = [s, e];
        el.setSelectionRange(s, e);
      }
    },
    restoreTransientDraft() {
      if (!isTransientCommand(box.value)) return;
      const restore = preSlashText ?? opts.drafts.get(activeKey).text;
      preSlashText = null;
      box.value = restore;
      const end = restore.length;
      savedSel = [end, end];
      pendingDraftSel = doc.activeElement === box.inputElement ? null : [end, end];
      wrap.dataset['commandMode'] = 'false';
      setHint('');
    },
    insertMention(handle) {
      if (isCommandsOnlyMode()) return;
      requestComposer();
      const clean = handle.trim().replace(/^@+/, '');
      if (!clean) return;
      const token = `@${clean} `;
      if (isUntouchedPrefill() && activePrefill.toLowerCase() === token.toLowerCase()) {
        savedSel = [box.value.length, box.value.length];
        box.openAndFocus();
        box.inputElement?.setSelectionRange(savedSel[0], savedSel[1]);
        return;
      }
      const cur = currentProseText();
      const prefix = cur.length > 0 && !/\s$/.test(cur) ? `${cur} ` : cur;
      const next = `${prefix}${token}`;
      activePrefill = '';
      preSlashText = null;
      box.value = next;
      savedSel = [next.length, next.length];
      pendingDraftSel = null;
      saveCurrentDraft();
      box.openAndFocus();
      box.inputElement?.setSelectionRange(next.length, next.length);
    },
    getMentionFilter: () => mentionFilter.peek(),
    setMentionFilter,
    restoreDraft(restoreTarget, body, atts, restoreChannelOverride, extras) {
      requestComposer();
      restoreDraftIntoTarget(restoreTarget, body, atts, undefined, restoreChannelOverride, extras);
    },
    getDraftValue: () => box.value,
    getActiveDraftKey: () => activeKey,
    flushActiveDraft: saveCurrentDraft,
    activateDraft(key, shouldFocus = true) {
      requestComposer();
      const rk = resolveKey(target.peek());
      if (key !== activeKey) saveCurrentDraft();
      lastRouteKey = rk;
      overrideKey = key === rk ? null : key;
      activeKey = key;
      wrap.dataset['targetKey'] = key;
      loadDraftForKey(key);
      if (shouldFocus) {
        const el = box.inputElement;
        if (el) {
          const [s, e] = savedSel;
          pendingDraftSel = null;
          box.openAndFocus();
          el.setSelectionRange(s, e);
        }
      }
    },
    clearDraftOverride() {
      if (overrideKey === null) return;
      saveCurrentDraft();
      overrideKey = null;
      activeKey = resolveKey(target.peek());
      lastRouteKey = activeKey;
      wrap.dataset['targetKey'] = activeKey;
      loadDraftForKey(activeKey);
    },
    resetActiveDraft(key) {
      if (key === undefined) {
        pendingFilesByKey.clear();
        for (const [k, q] of [...pendingSendByKey.entries()]) if (q.awaiting) pendingSendByKey.delete(k);
      } else {
        pendingFilesByKey.delete(key);
        if (pendingSendByKey.get(key)?.awaiting) pendingSendByKey.delete(key);
      }
      if (key !== undefined && key !== activeKey) return;
      if (key === undefined) {
        overrideKey = null;
        pendingOriginByKey.clear();
        pendingOverrideByKey.clear();
        activeKey = resolveKey(target.peek());
        lastRouteKey = activeKey;
        wrap.dataset['targetKey'] = activeKey;
      }
      loadDraftForKey(activeKey);
    },
    isKeyFocused(key) {
      const inp = box.inputElement;
      return key === activeKey && Boolean(inp && doc.activeElement === inp);
    },
    syncRemoteDraft(key) {
      const inp = box.inputElement;
      if (key === activeKey && !(inp && doc.activeElement === inp)) {
        if (isUntouchedPrefill() && isDraftEmpty(opts.drafts.get(activeKey))) return;
        loadDraftForKey(activeKey);
      }
    },
    prefetchAttachmentRecents() {
      attachPicker.prefetchRecents();
    },
    releaseWarmAttachmentPreviews() {
      attachPicker.releaseWarmPreviews();
    },
    resetAttachmentRecents() {
      attachPicker.resetRecents();
    },
  };
}

const ATTACHMENT_LIST_LIMIT = 50;
const ATTACHMENT_SEARCH_DEBOUNCE_MS = 120;
const RECENT_PREFETCH_THROTTLE_MS = 10_000;
const RECENT_POINTERDOWN_COALESCE_MS = 250;
const RECENT_EAGER_PREVIEW_COUNT = 4;
const RECENT_PREFETCH_THUMB_COUNT = 4;
const RECENT_PREFETCH_THUMB_SCAN = 6;
const RECENT_PREFETCH_THUMB_CONCURRENCY = 2;
const MAX_RECENT_IMAGE_DIM = 8192;
const CANONICAL_THUMB_URL_RE = /^(?:\/[A-Za-z0-9._-]+)*\/api\/blobs\/([0-9a-f]{64})\?(?:w=(320|640)|thumb=1(?:&w=(320|640))?)$/;
const DOWNSCALE_MAX_EDGE_PX = 2560;
const TRAY_CHROME_INLINE_PX = 18;

const SENSITIVE_RECENT_FILES = new Set([
  '.env', '.envrc', '.netrc', '_netrc', '.git-credentials', '.git_credentials',
  '.npmrc', '.pypirc', '.dockercfg', '.htpasswd', '.pgpass', 'auth.json',
  'token', '.token', 'tokens', '.tokens', 'secret', '.secret', 'secrets',
  'credentials', 'service_account.json', 'service-account.json',
  'application_default_credentials.json',
]);
const SENSITIVE_RECENT_STEMS = new Set([
  'token', 'tokens', 'api_token', 'secret', 'secrets', 'credential', 'credentials',
  'service_account', 'service-account', 'api_key', 'apikey', 'access_token', 'accesstoken',
  'refresh_token', 'refreshtoken', 'client_secret', 'clientsecret', 'private_key', 'privatekey',
  'secret_key', 'secretkey', 'auth_token', 'authtoken', 'bearer_token', 'bearertoken',
  'session_token', 'sessiontoken', 'id_token', 'idtoken', 'password', 'passwd', 'authorization',
]);
const SENSITIVE_RECENT_STEM_SUFFIXES = [
  '_token', '-token', '_tokens', '-tokens', '_secret', '-secret', '_secrets', '-secrets',
  '_credentials', '-credentials', '_private_key', '-private-key', '_api_key', '-api-key',
  '_apikey', '_access_token', '_refresh_token', '_auth_token', '_bearer_token',
  '_password', '-password', '_passwd',
] as const;
const SENSITIVE_RECENT_EXTS = new Set([
  'pem', 'key', 'p12', 'pfx', 'jks', 'keystore', 'kdbx', 'ppk',
  'token', 'tokens', 'secret', 'secrets',
]);
const SSH_KEY_PREFIXES = ['id_rsa', 'id_ed25519', 'id_ecdsa', 'id_dsa', 'id_xmss'] as const;
const TERMINAL_EXTS = new Set(['sh', 'bash', 'zsh', 'fish', 'log']);
const CODE_EXTS = new Set([
  'ts', 'tsx', 'js', 'jsx', 'mjs', 'cjs', 'rs', 'py', 'go', 'c', 'cc', 'cpp', 'h', 'hpp',
  'java', 'kt', 'swift', 'rb', 'php', 'cs', 'css', 'scss', 'html', 'htm', 'xml', 'json',
  'toml', 'yaml', 'yml', 'sql', 'proto', 'bzl', 'sky', 'diff', 'patch',
]);
const DOWNSCALE_IMAGE_MIMES = new Set(['image/jpeg', 'image/png', 'image/webp']);

function mkOmniEl<K extends keyof HTMLElementTagNameMap>(doc: Document, tag: K, cls: string, part?: string): HTMLElementTagNameMap[K] {
  const el = doc.createElement(tag);
  if (tag === 'button') (el as HTMLButtonElement).type = 'button';
  el.className = cls;
  if (part !== undefined) el.dataset['part'] = part;
  return el;
}

function isPlainRecord(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null && !Array.isArray(v);
}

function makeAbortError(): Error {
  if (typeof DOMException === 'function') return new DOMException('Aborted', 'AbortError');
  const err = new Error('Aborted');
  err.name = 'AbortError';
  return err;
}

function isAbortError(err: unknown): boolean {
  return Boolean(err && typeof err === 'object' && (err as { name?: unknown }).name === 'AbortError');
}

function makeOfflineAttachmentError(): AttachmentSourceError {
  return new AttachmentSourceError(UNAVAILABLE_OFFLINE_LABEL, {
    code: OFFLINE_ONE_WAY_CODE,
    reason: 'offline',
  });
}

function normalizeAttachmentMime(raw: string | null | undefined): string {
  const clean = (raw ?? '').split(';')[0]?.trim().toLowerCase() ?? '';
  return clean || 'application/octet-stream';
}

function canDownscaleImageMime(mime: string): boolean {
  return DOWNSCALE_IMAGE_MIMES.has(normalizeAttachmentMime(mime));
}

function isSafeBlobPreviewUrl(url: string, doc: Document): boolean {
  if (typeof url !== 'string' || !url.startsWith('blob:')) return false;
  const origin = doc.defaultView?.location?.origin;
  if (!origin || origin === 'null') return true;
  try {
    return new URL(url).origin === origin;
  } catch {
    return false;
  }
}

function isSensitiveRecentStem(stem: string): boolean {
  if (!stem) return false;
  if (SENSITIVE_RECENT_STEMS.has(stem)) return true;
  const norm = stem.replace(/-/g, '_');
  if (SENSITIVE_RECENT_STEMS.has(norm)) return true;
  return SENSITIVE_RECENT_STEM_SUFFIXES.some((sfx) => stem.length > sfx.length && stem.endsWith(sfx));
}

/** Returns `true` when a filename looks like an auth, key, or secret file excluded from recents. */
export function isSensitiveRecentFilename(raw: string): boolean {
  const parts = raw.trim().split(/[\\/]/);
  const base = (parts[parts.length - 1] ?? '').toLowerCase();
  if (!base) return false;
  if (
    base.startsWith('.env.')
    || base.startsWith('.env_')
    || base.startsWith('.env-')
    || SENSITIVE_RECENT_FILES.has(base)
    || (base.startsWith('client_secret_') && base.endsWith('.json'))
  ) {
    return true;
  }
  for (const prefix of SSH_KEY_PREFIXES) {
    if (base === prefix) return true;
    if (base.startsWith(prefix)) {
      const ch = base[prefix.length];
      if (ch === '.' || ch === '_' || ch === '-') return true;
    }
  }
  const dot = base.lastIndexOf('.');
  if (dot >= 0) {
    const stem = base.slice(0, dot);
    const ext = base.slice(dot + 1);
    if (stem.length > 0 && SENSITIVE_RECENT_EXTS.has(ext)) return true;
    if (isSensitiveRecentStem(stem.replace(/^\.+/, ''))) return true;
  }
  return isSensitiveRecentStem(base.replace(/^\.+/, ''));
}

/** Returns `'image'` or `'video'` only for strictly allowlisted CSP-safe preview MIME types. */
export function classifyAttachmentPreviewKind(mime: string): 'image' | 'video' | null {
  const norm = normalizeAttachmentMime(mime);
  if (SAFE_INLINE_IMAGE_MIMES.has(norm)) return 'image';
  if (SAFE_PREVIEW_VIDEO_MIMES.has(norm)) return 'video';
  return null;
}

function extractShortExtension(filename: string): string {
  const parts = filename.trim().split(/[\\/]/);
  const base = parts[parts.length - 1] ?? '';
  const dot = base.lastIndexOf('.');
  if (dot <= 0 || dot >= base.length - 1) return '';
  const ext = base.slice(dot + 1).toLowerCase();
  return /^[a-z0-9]{1,5}$/.test(ext) ? ext : '';
}

/** Picks a registered `<imp-icon>` glyph name for an attachment's MIME type and filename. */
export function resolveAttachmentIcon(mime: string, filename: string): string {
  const norm = normalizeAttachmentMime(mime);
  if (norm.startsWith('image/')) return 'image';
  if (norm.startsWith('video/')) return 'video';
  if (norm.startsWith('audio/')) return 'mic';
  const ext = extractShortExtension(filename);
  if (TERMINAL_EXTS.has(ext)) return 'terminal';
  if (
    CODE_EXTS.has(ext)
    || norm === 'application/json'
    || norm === 'application/xml'
    || norm === 'application/javascript'
    || norm === 'text/javascript'
    || norm === 'text/css'
    || norm === 'text/html'
    || norm.startsWith('text/x-')
  ) {
    return 'code';
  }
  return 'file';
}

function sanitizeRecentDisplayName(raw: string): string {
  const parts = raw.trim().split(/[\\/]/);
  const base = parts[parts.length - 1] ?? '';
  const clean = base.replace(/[\u0000-\u001f\u007f]/g, '').slice(0, 120).trim();
  return clean || 'attachment';
}

function parseCanonicalThumbUrl(raw: unknown, blobId: string): string | undefined {
  if (typeof raw !== 'string') return undefined;
  const trimmed = raw.trim();
  if (!trimmed || trimmed.length > 256 || trimmed.startsWith('//')) return undefined;
  const m = CANONICAL_THUMB_URL_RE.exec(trimmed);
  if (!m || m[1] !== blobId) return undefined;
  const pathPart = trimmed.slice(0, trimmed.indexOf('?'));
  if (pathPart.split('/').some((seg) => seg === '.' || seg === '..')) return undefined;
  return trimmed;
}

function sameRecentAttachmentList(
  a: readonly OmniboxRecentAttachment[],
  b: readonly OmniboxRecentAttachment[],
): boolean {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    const x = a[i]!;
    const y = b[i]!;
    if (
      x.blobId !== y.blobId
      || x.name !== y.name
      || x.mime !== y.mime
      || x.size !== y.size
      || x.createdMs !== y.createdMs
      || x.cached !== y.cached
      || x.width !== y.width
      || x.height !== y.height
      || x.thumbUrl !== y.thumbUrl
    ) {
      return false;
    }
  }
  return true;
}

/** Minimal network/visibility shape inspected by `canPrefetchRecentAttachments`. */
export interface PrefetchNetworkEnv {
  readonly online?: boolean;
  readonly hidden?: boolean;
  readonly navigator?: {
    readonly onLine?: boolean;
    readonly connection?: {
      readonly saveData?: boolean;
      readonly effectiveType?: string;
      readonly type?: string;
    } | null;
  } | null | undefined;
}

/** Parses and validates a server or cached recent-attachment record, rejecting unsafe IDs/secrets. */
export function parseRecentAttachment(raw: unknown): OmniboxRecentAttachment | null {
  if (!isPlainRecord(raw)) return null;
  const rawId = typeof raw['blobId'] === 'string'
    ? raw['blobId'].trim()
    : (typeof raw['id'] === 'string' ? raw['id'].trim() : '');
  if (!BLOB_ID_RE.test(rawId)) return null;
  const rawName = typeof raw['name'] === 'string'
    ? raw['name']
    : (typeof raw['filename'] === 'string' ? raw['filename'] : '');
  if (isSensitiveRecentFilename(rawName)) return null;
  const name = sanitizeRecentDisplayName(rawName);
  if (isSensitiveRecentFilename(name)) return null;
  const rawMime = typeof raw['mime'] === 'string'
    ? raw['mime']
    : (typeof raw['mime_type'] === 'string' ? raw['mime_type'] : '');
  const mime = normalizeAttachmentMime(rawMime);
  const rawSize = typeof raw['size'] === 'number'
    ? raw['size']
    : (typeof raw['size_bytes'] === 'number' ? raw['size_bytes'] : NaN);
  if (!Number.isFinite(rawSize) || rawSize <= 0 || rawSize > MAX_ATTACHMENT_BYTES) return null;
  const rawCreated = typeof raw['createdMs'] === 'number'
    ? raw['createdMs']
    : (typeof raw['created_ms'] === 'number' ? raw['created_ms'] : 0);
  const createdMs = Number.isFinite(rawCreated) && rawCreated >= 0 ? Math.floor(rawCreated) : 0;
  const cached = typeof raw['cached'] === 'boolean' ? raw['cached'] : undefined;
  let width: number | undefined;
  let height: number | undefined;
  let thumbUrl: string | undefined;
  if (SAFE_INLINE_IMAGE_MIMES.has(mime)) {
    const rw = raw['width'];
    const rh = raw['height'];
    if (
      typeof rw === 'number' && Number.isSafeInteger(rw) && rw >= 1 && rw <= MAX_RECENT_IMAGE_DIM
      && typeof rh === 'number' && Number.isSafeInteger(rh) && rh >= 1 && rh <= MAX_RECENT_IMAGE_DIM
    ) {
      width = rw;
      height = rh;
    }
    thumbUrl = parseCanonicalThumbUrl(raw['thumbUrl'] ?? raw['thumb_url'], rawId);
  }
  return Object.freeze({
    blobId: rawId,
    name,
    mime,
    size: Math.floor(rawSize),
    createdMs,
    ...(cached !== undefined ? { cached } : {}),
    ...(width !== undefined && height !== undefined ? { width, height } : {}),
    ...(thumbUrl !== undefined ? { thumbUrl } : {}),
  });
}

/** Deduplicates, filters, sorts (newest first), and caps two recent-attachment lists. */
export function mergeRecentAttachments(
  primary: readonly OmniboxRecentAttachment[],
  secondary: readonly OmniboxRecentAttachment[],
  limit = MAX_RECENT_ATTACHMENTS,
): readonly OmniboxRecentAttachment[] {
  const cap = Math.max(0, Math.floor(limit));
  if (cap === 0) return Object.freeze([]);
  const byId = new Map<string, OmniboxRecentAttachment>();
  const consider = (raw: OmniboxRecentAttachment): void => {
    const item = parseRecentAttachment(raw);
    if (!item) return;
    const prev = byId.get(item.blobId);
    if (!prev) {
      byId.set(item.blobId, item);
      return;
    }
    const createdMs = Math.max(prev.createdMs, item.createdMs);
    const cached = prev.cached === true || item.cached === true
      ? true
      : (prev.cached === false || item.cached === false ? false : undefined);
    const isPrevImg = SAFE_INLINE_IMAGE_MIMES.has(prev.mime);
    const width = isPrevImg ? (prev.width ?? item.width) : undefined;
    const height = isPrevImg ? (prev.height ?? item.height) : undefined;
    const thumbUrl = isPrevImg ? (prev.thumbUrl ?? item.thumbUrl) : undefined;
    byId.set(item.blobId, Object.freeze({
      ...prev,
      createdMs,
      ...(cached !== undefined ? { cached } : {}),
      ...(width !== undefined && height !== undefined ? { width, height } : {}),
      ...(thumbUrl !== undefined ? { thumbUrl } : {}),
    }));
  };
  for (const it of primary) consider(it);
  for (const it of secondary) consider(it);
  const out = [...byId.values()];
  out.sort((a, b) => (b.createdMs - a.createdMs) || (a.blobId < b.blobId ? -1 : (a.blobId > b.blobId ? 1 : 0)));
  return Object.freeze(out.slice(0, cap));
}

/** Minimal view shape inspected by `shouldUseMobileCapture`. */
export interface CaptureViewLike {
  readonly matchMedia?: (query: string) => { readonly matches: boolean };
  readonly navigator?: {
    readonly userAgent?: string;
    readonly maxTouchPoints?: number;
  };
}

/** Returns `true` on mobile/tablet touch devices where `capture="environment"` should be set. */
export function shouldUseMobileCapture(view?: CaptureViewLike | null): boolean {
  if (!view) return false;
  return Boolean(view.matchMedia?.('(pointer: coarse)').matches) || isMobileNavigator(view.navigator);
}

/** Minimal file handle returned by `window.showOpenFilePicker`. */
export interface OpenFilePickerHandleLike {
  readonly name?: string;
  getFile(): Promise<File>;
}

/** Minimal options passed to `window.showOpenFilePicker`. */
export interface OpenFilePickerOptionsLike {
  readonly multiple?: boolean;
}

/** Minimal view shape inspected by `openDeviceFilePicker`. */
export interface FilePickerViewLike {
  readonly isSecureContext?: boolean;
  readonly self?: unknown;
  readonly top?: { readonly location?: { readonly href?: string } } | null;
  readonly navigator?: {
    readonly userActivation?: {
      readonly isActive?: boolean;
    };
  };
  readonly showOpenFilePicker?: (
    options?: OpenFilePickerOptionsLike,
  ) => Promise<readonly OpenFilePickerHandleLike[]>;
}

/** Minimal `<input type="file">` surface triggered when `showOpenFilePicker` cannot be used. */
export interface FilePickerFallbackInput {
  accept: string;
  value: string;
  click(): void;
}

/** Options for `openDeviceFilePicker`. */
export interface OpenDeviceFilePickerOptions {
  readonly view?: FilePickerViewLike | null | undefined;
  readonly fallbackInput: FilePickerFallbackInput;
  readonly accept?: string | undefined;
  readonly multiple?: boolean | undefined;
  readonly preferFallback?: boolean | undefined;
  readonly signal?: AbortSignal | undefined;
}

/** Outcome of launching the device file selector via `openDeviceFilePicker`. */
export type OpenDeviceFilePickerResult =
  | { readonly kind: 'picked'; readonly files: readonly File[]; readonly errors: readonly string[] }
  | { readonly kind: 'cancelled' }
  | {
    readonly kind: 'fallback';
    readonly reason: 'unavailable' | 'blocked';
    readonly activationExpired: boolean;
  };

const BLOCKED_FILE_PICKER_ERRORS: ReadonlySet<string> = new Set([
  'SecurityError',
  'NotAllowedError',
  'NotSupportedError',
]);

function isUserActivationActive(view: FilePickerViewLike): boolean {
  return view.navigator?.userActivation?.isActive !== false;
}

function isSameOriginTopFrame(view: FilePickerViewLike): boolean {
  try {
    if (view.top == null) return true;
    if (view.self !== undefined && view.top === view.self) return true;
    if (view.top === view) return true;
    void view.top.location?.href;
    return true;
  } catch {
    return false;
  }
}

/**
 * Opens the native Files selector directly via `window.showOpenFilePicker` when supported
 * (on Android Chromium this launches `ACTION_OPEN_DOCUMENT` directly instead of the
 * `ACTION_CHOOSER` palette of Camera, Camcorder, and Files), falling back synchronously to
 * `fallbackInput.click()` when unavailable, filtered by `accept`, or blocked by policy.
 * User cancellation (`AbortError`) and empty selections never trigger the fallback input.
 */
export async function openDeviceFilePicker(
  opts: OpenDeviceFilePickerOptions,
): Promise<OpenDeviceFilePickerResult> {
  const { view, fallbackInput, signal: sig } = opts;
  if (sig?.aborted) return { kind: 'cancelled' };
  const accept = opts.accept?.trim() ?? '';
  const hasFilter = accept.length > 0 && accept !== '*/*';
  const multiple = opts.multiple !== false;
  const triggerFallback = (): void => {
    fallbackInput.accept = accept;
    fallbackInput.value = '';
    fallbackInput.click();
  };

  const picker = view?.showOpenFilePicker;
  if (
    opts.preferFallback === true
    || hasFilter
    || !view
    || view.isSecureContext !== true
    || typeof picker !== 'function'
    || !isUserActivationActive(view)
    || !isSameOriginTopFrame(view)
  ) {
    triggerFallback();
    return { kind: 'fallback', reason: 'unavailable', activationExpired: false };
  }

  let handles: readonly OpenFilePickerHandleLike[];
  try {
    handles = await picker.call(view, { multiple });
  } catch (err) {
    if (sig?.aborted || isAbortError(err)) return { kind: 'cancelled' };
    const name = err && typeof err === 'object' && typeof (err as { name?: unknown }).name === 'string'
      ? (err as { name: string }).name
      : '';
    if (BLOCKED_FILE_PICKER_ERRORS.has(name)) {
      if (!isUserActivationActive(view)) {
        return { kind: 'fallback', reason: 'blocked', activationExpired: true };
      }
      triggerFallback();
      return { kind: 'fallback', reason: 'blocked', activationExpired: false };
    }
    throw err;
  }

  if (sig?.aborted || !Array.isArray(handles) || handles.length === 0) {
    return { kind: 'cancelled' };
  }

  const settled = await Promise.allSettled(
    handles.map((handle) => Promise.resolve().then(() => handle.getFile())),
  );
  if (sig?.aborted) return { kind: 'cancelled' };

  const files: File[] = [];
  const errors: string[] = [];
  for (let i = 0; i < settled.length; i += 1) {
    const res = settled[i]!;
    if (res.status === 'fulfilled') {
      files.push(res.value);
    } else {
      const name = handles[i]?.name?.trim() || 'file';
      const detail = res.reason instanceof Error && res.reason.message.trim()
        ? res.reason.message.trim()
        : String(res.reason || 'unreadable file');
      errors.push(`Cannot read '${name}': ${detail}`);
    }
  }
  return { kind: 'picked', files, errors };
}

/** Abort-aware FIFO concurrency limiter for bounded parallel attachment uploads. */
export function createConcurrencyLimiter(maxConcurrent: number): {
  run<T>(task: () => Promise<T>, signal?: AbortSignal): Promise<T>;
} {
  const cap = Math.max(1, Math.floor(maxConcurrent));
  let active = 0;
  const queue: Array<() => void> = [];

  const pump = (): void => {
    while (active < cap && queue.length > 0) {
      const next = queue.shift()!;
      next();
    }
  };

  return {
    run<T>(task: () => Promise<T>, signal?: AbortSignal): Promise<T> {
      if (signal?.aborted) return Promise.reject(makeAbortError());
      return new Promise<T>((resolve, reject) => {
        const start = (): void => {
          if (signal) signal.removeEventListener('abort', onAbort);
          if (signal?.aborted) {
            reject(makeAbortError());
            pump();
            return;
          }
          active += 1;
          Promise.resolve()
            .then(task)
            .then(resolve, reject)
            .finally(() => {
              active -= 1;
              pump();
            });
        };
        const onAbort = (): void => {
          const idx = queue.indexOf(start);
          if (idx >= 0) {
            queue.splice(idx, 1);
            reject(makeAbortError());
          }
        };
        if (active < cap) {
          start();
        } else {
          queue.push(start);
          signal?.addEventListener('abort', onAbort, { once: true });
        }
      });
    },
  };
}

/** Best-effort client-side downscale for oversized raster photos (`8..=24 MiB`) into `maxBytes`. */
async function maybeDownscaleOversizedImage(
  file: File,
  opts?: {
    readonly maxBytes?: number;
    readonly maxInputBytes?: number;
    readonly maxEdgePx?: number;
    readonly signal?: AbortSignal;
    readonly document?: Document;
  },
): Promise<File> {
  const maxBytes = opts?.maxBytes ?? MAX_ATTACHMENT_BYTES;
  const maxInputBytes = opts?.maxInputBytes ?? MAX_DOWNSCALE_IMAGE_BYTES;
  const maxEdge = opts?.maxEdgePx ?? DOWNSCALE_MAX_EDGE_PX;
  const sig = opts?.signal;
  if (sig?.aborted) throw makeAbortError();
  const mime = normalizeAttachmentMime(file.type);
  if (file.size <= maxBytes || file.size > maxInputBytes || !canDownscaleImageMime(mime)) {
    return file;
  }
  const doc = opts?.document ?? (typeof document !== 'undefined' ? document : undefined);
  if (!doc || typeof URL?.createObjectURL !== 'function') return file;
  const objUrl = URL.createObjectURL(file);
  try {
    const img = doc.createElement('img');
    img.decoding = 'async';
    img.width = 1;
    img.height = 1;
    await new Promise<void>((resolve, reject) => {
      const onAbort = (): void => {
        img.removeAttribute('src');
        reject(makeAbortError());
      };
      img.addEventListener('load', () => {
        sig?.removeEventListener('abort', onAbort);
        resolve();
      }, { once: true });
      img.addEventListener('error', () => {
        sig?.removeEventListener('abort', onAbort);
        reject(new Error('decode failed'));
      }, { once: true });
      sig?.addEventListener('abort', onAbort, { once: true });
      img.src = objUrl;
    });
    if (sig?.aborted) throw makeAbortError();
    const nw = img.naturalWidth;
    const nh = img.naturalHeight;
    if (nw <= 0 || nh <= 0) return file;
    const scale = Math.min(1, maxEdge / Math.max(nw, nh));
    const tw = Math.max(1, Math.round(nw * scale));
    const th = Math.max(1, Math.round(nh * scale));
    const canvas = doc.createElement('canvas');
    canvas.width = tw;
    canvas.height = th;
    const ctx = canvas.getContext('2d');
    if (!ctx || typeof canvas.toBlob !== 'function') return file;
    ctx.drawImage(img, 0, 0, tw, th);
    const outMime = mime === 'image/png' ? 'image/webp' : (mime === 'image/webp' ? 'image/webp' : 'image/jpeg');
    const outExt = outMime === 'image/webp' ? '.webp' : '.jpg';
    const encode = (type: string, quality: number): Promise<Blob | null> =>
      new Promise((resolve) => canvas.toBlob(resolve, type, quality));
    for (const [type, ext, q] of [
      [outMime, outExt, 0.85],
      [outMime, outExt, 0.72],
      ...(outMime !== 'image/jpeg' ? [['image/jpeg', '.jpg', 0.8] as const] : []),
    ] as const) {
      if (sig?.aborted) throw makeAbortError();
      const blob = await encode(type, q);
      if (sig?.aborted) throw makeAbortError();
      if (blob && blob.size > 0 && blob.size <= maxBytes) {
        const stem = (file.name || 'photo').replace(/\.[^.]+$/, '') || 'photo';
        const actualExt = blob.type === 'image/png'
          ? '.png'
          : (blob.type === 'image/webp' ? '.webp' : (blob.type === 'image/jpeg' ? '.jpg' : ext));
        const nextName = blob.type === mime ? (file.name || `photo${actualExt}`) : `${stem}${actualExt}`;
        return new File([blob], nextName, { type: blob.type || type, lastModified: file.lastModified });
      }
    }
    return file;
  } catch (err) {
    if (sig?.aborted || isAbortError(err)) throw makeAbortError();
    return file;
  } finally {
    try { URL.revokeObjectURL(objUrl); } catch { /* ignore */ }
  }
}

function createLocalFilePreviewLease(
  file: File,
  kind: 'image' | 'video',
  mime: string,
): AttachmentPreviewLease | null {
  if (typeof URL?.createObjectURL !== 'function') return null;
  const safeMime = normalizeAttachmentMime(mime);
  if (classifyAttachmentPreviewKind(safeMime) !== kind) return null;
  const blob = file.type === safeMime ? file : new Blob([file], { type: safeMime });
  const url = URL.createObjectURL(blob);
  let released = false;
  return {
    url,
    kind,
    release() {
      if (released) return;
      released = true;
      try { URL.revokeObjectURL(url); } catch { /* ignore */ }
    },
  };
}

function createPreviewMediaEl(
  doc: Document,
  kind: 'image' | 'video',
  url: string,
  sizePx: number,
  className: string,
  onReady: () => void,
  onError: () => void,
): HTMLImageElement | HTMLVideoElement {
  if (kind === 'image') {
    const img = doc.createElement('img');
    img.className = className;
    img.width = sizePx;
    img.height = sizePx;
    img.alt = '';
    img.decoding = 'async';
    img.addEventListener('load', () => {
      img.dataset['loaded'] = 'true';
      onReady();
    }, { once: true });
    img.addEventListener('error', onError, { once: true });
    img.src = url;
    return img;
  }
  const video = doc.createElement('video');
  video.className = className;
  video.width = sizePx;
  video.height = sizePx;
  video.muted = true;
  video.playsInline = true;
  video.setAttribute('playsinline', '');
  video.preload = 'metadata';
  video.tabIndex = -1;
  video.setAttribute('aria-hidden', 'true');
  video.addEventListener('loadeddata', () => {
    video.dataset['loaded'] = 'true';
    onReady();
  }, { once: true });
  video.addEventListener('error', onError, { once: true });
  video.src = `${url}#t=0.001`;
  return video;
}

function detachPreviewMedia(el: HTMLImageElement | HTMLVideoElement): void {
  el.removeAttribute('src');
  if (el.tagName === 'VIDEO') {
    try { (el as HTMLVideoElement).load(); } catch { /* ignore */ }
  }
}

/** Formats a byte count into a compact human-readable binary unit label. */
export function formatAttachmentSize(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return '0 B';
  if (bytes < 1024) return `${Math.round(bytes)} B`;
  if (bytes < 1024 * 1024) {
    const kib = bytes / 1024;
    return `${kib >= 10 ? Math.round(kib) : kib.toFixed(1)} KiB`;
  }
  const mib = bytes / (1024 * 1024);
  return `${mib >= 10 ? Math.round(mib) : mib.toFixed(1)} MiB`;
}

function createIconEl(doc: Document, name: string | undefined, size: 'sm' | 'md' | 'lg' = 'md'): ImpIcon {
  const el = doc.createElement('imp-icon') as ImpIcon;
  el.name = name && hasIcon(name) ? name : 'file';
  el.size = size;
  return el;
}

function sourceSupportsBrowse(src: OmniboxAttachmentSource): boolean {
  if (typeof src.listItems === 'function') return src.browse !== false;
  if (typeof src.pick === 'function' && src.browse !== true) return false;
  return src.browse !== false;
}

function sourceSupportsUpload(src: OmniboxAttachmentSource): boolean {
  return src.upload === true || typeof src.uploadFile === 'function';
}

const RESERVED_TRAY_ACTION_ICONS: ReadonlySet<string> = new Set(['folder', 'file', 'camera', 'video']);

/**
 * Returns `true` when the attachment tray should expose the extra plugin-sources button.
 * A single upload-capable source without a custom `pick` handler is covered directly by the
 * tray's `folder` Files button so the default tray stays `[folder, camera, video]`.
 */
export function shouldShowAttachmentSourcesAction(
  sources: readonly OmniboxAttachmentSource[],
): boolean {
  if (sources.length === 0) return false;
  if (sources.length > 1) return true;
  const single = sources[0]!;
  return !sourceSupportsUpload(single) || typeof single.pick === 'function';
}

interface MountAttachmentPickerOptions {
  readonly doc: Document;
  readonly wrap: HTMLElement;
  readonly box: ImpOmnibox;
  readonly sendBtn: HTMLButtonElement | null;
  readonly view: ReadonlySignal<string>;
  readonly sources: ReadonlySignal<readonly OmniboxAttachmentSource[]> | undefined;
  readonly client: OmniboxAttachmentClient | undefined;
  readonly offline?: ReadonlySignal<boolean> | undefined;
  readonly uploadFallback: (file: File, originKey: string, signal?: AbortSignal) => Promise<OmniboxAttachment>;
  readonly getOriginKey: () => string;
  readonly getSelectedBlobIds: () => ReadonlySet<string>;
  readonly getAttachmentCount: (originKey: string) => number;
  readonly onStageFiles: (files: readonly File[], originKey: string) => number;
  readonly onStageRecent: (item: OmniboxRecentAttachment, originKey: string) => void;
  readonly onRemoveByBlobId: (blobId: string, originKey: string) => boolean;
  readonly onAttach: (att: OmniboxAttachment, originKey: string) => void;
  readonly onAfterAttach: () => void;
  readonly signal: AbortSignal;
}

interface AttachmentPickerHandle {
  close(restoreFocus?: boolean): void;
  syncSelected(): void;
  noteRecent(att: OmniboxAttachment, cached?: boolean): void;
  pruneRecent(blobId: string): void;
  prefetchRecents(): void;
  releaseWarmPreviews(): void;
  resetRecents(): void;
}

interface RecentTileNode {
  readonly blobId: string;
  readonly el: HTMLButtonElement;
  readonly icon: ImpIcon;
  readonly extEl: HTMLSpanElement;
  readonly nameEl: HTMLSpanElement;
  readonly playBadge: HTMLSpanElement;
  readonly checkBadge: HTMLSpanElement;
  item: OmniboxRecentAttachment;
  mediaEl: HTMLImageElement | HTMLVideoElement | null;
  previewAc: AbortController | null;
  previewLease: AttachmentPreviewLease | null;
  previewKind: 'image' | 'video' | null;
  releasePreview: (() => void) | null;
  previewState: 'idle' | 'loading' | 'ready' | 'failed';
  previewPrefetch: boolean;
  previewToken: number;
  observed: boolean;
}

function mountAttachmentPicker(opts: MountAttachmentPickerOptions): AttachmentPickerHandle {
  const { doc, wrap, box, sendBtn, signal: rootSignal } = opts;
  const bar = box.querySelector<HTMLElement>('[data-part="bar"]');
  const inputEl = bar?.querySelector<HTMLElement>(':scope > [data-part="input"]') ?? null;
  if (!sendBtn || !bar || !inputEl || !opts.sources) {
    return {
      close: () => {},
      syncSelected: () => {},
      noteRecent: () => {},
      pruneRecent: () => {},
      prefetchRecents: () => {},
      releaseWarmPreviews: () => {},
      resetRecents: () => {},
    };
  }
  const sourcesSig = opts.sources;
  const isOfflineNow = (): boolean => opts.offline?.peek() === true;
  const canPrefetchNow = (): boolean => {
    if (isOfflineNow()) return false;
    if (opts.client?.canPrefetch) return opts.client.canPrefetch();
    return canPrefetchRecentAttachments({
      online: true,
      hidden: doc.hidden === true,
      navigator: (doc.defaultView?.navigator ?? null) as PrefetchNetworkEnv['navigator'],
    });
  };
  const isSourceOfflineDisabled = (src: OmniboxAttachmentSource, off: boolean): boolean =>
    off && !sourceSupportsUpload(src);
  const pickerId = 'workbench-omnibox-attach-picker';
  const existingAttach = bar.querySelector<HTMLButtonElement>(':scope > button.imp-wb-attach-btn[data-part="attach"]');
  const attachBtn = existingAttach ?? doc.createElement('button');
  attachBtn.type = 'button';
  attachBtn.className = 'imp-wb-attach-btn';
  attachBtn.dataset['part'] = 'attach';
  attachBtn.setAttribute('aria-label', 'Attach file or source');
  attachBtn.setAttribute('aria-haspopup', 'dialog');
  attachBtn.setAttribute('aria-expanded', 'false');
  attachBtn.setAttribute('aria-controls', pickerId);
  attachBtn.title = 'Attach';
  if (!existingAttach) {
    attachBtn.hidden = true;
    attachBtn.appendChild(createIconEl(doc, 'paperclip', 'md'));
  }
  if (attachBtn.parentElement !== bar || attachBtn.nextElementSibling !== inputEl) {
    bar.insertBefore(attachBtn, inputEl);
  }

  const pickerEl = doc.createElement('imp-popover') as ImpPopover;
  pickerEl.id = pickerId;
  pickerEl.className = 'imp-wb-attach-picker';
  pickerEl.dataset['part'] = 'attach-picker';
  pickerEl.dataset['passive'] = '';
  pickerEl.trigger = 'manual';
  pickerEl.placement = 'top-start';
  pickerEl.setAttribute('role', 'dialog');
  pickerEl.setAttribute('aria-label', 'Attach');
  pickerEl.anchor = bar;
  pickerEl.hidden = true;

  // Single-row horizontal attachment tray: scrollable square recents + trailing icon actions.
  const trayEl = mkOmniEl(doc, 'div', 'imp-wb-attach-tray', 'attach-tray');
  trayEl.setAttribute('role', 'toolbar');
  trayEl.setAttribute('aria-label', 'Attachments');
  trayEl.setAttribute('aria-orientation', 'horizontal');
  trayEl.hidden = true;

  const recentsEl = mkOmniEl(doc, 'div', 'imp-wb-attach-recents', 'attach-recents');
  recentsEl.setAttribute('role', 'group');
  recentsEl.setAttribute('aria-label', 'Recent files');
  recentsEl.hidden = true;

  const dividerEl = mkOmniEl(doc, 'span', 'imp-wb-attach-divider');
  dividerEl.setAttribute('aria-hidden', 'true');
  dividerEl.hidden = true;

  const trayActionsEl = mkOmniEl(doc, 'div', 'imp-wb-attach-actions', 'attach-actions');
  trayActionsEl.setAttribute('role', 'group');
  trayActionsEl.setAttribute('aria-label', 'Attachment actions');

  const makeTrayActionBtn = (part: string, iconName: string, label: string): {
    readonly btn: HTMLButtonElement;
    readonly icon: ImpIcon;
  } => {
    const btn = mkOmniEl(doc, 'button', 'imp-wb-attach-action', part);
    btn.setAttribute('aria-label', label);
    btn.title = label;
    const icon = createIconEl(doc, iconName, 'lg');
    btn.appendChild(icon);
    return { btn, icon };
  };

  const sourcesAction = makeTrayActionBtn('attach-action-sources', 'more-horizontal', 'Browse sources');
  const fileAction = makeTrayActionBtn('attach-action-file', 'folder', 'Attach file');
  const cameraAction = makeTrayActionBtn('attach-action-camera', 'camera', 'Take photo');
  const videoAction = makeTrayActionBtn('attach-action-video', 'video', 'Record video');
  trayActionsEl.append(sourcesAction.btn, fileAction.btn, cameraAction.btn, videoAction.btn);
  trayEl.append(recentsEl, dividerEl, trayActionsEl);

  attachRovingFocus(trayEl, {
    selector: 'button.imp-wb-attach-tile, button.imp-wb-attach-action',
    orientation: 'horizontal',
    loop: true,
    typeahead: false,
    rtlAware: true,
    signal: rootSignal,
  });

  // Source menu & browser view chrome (hidden while `data-view="tray"`).
  const headerEl = mkOmniEl(doc, 'div', 'imp-wb-attach-header');

  const backBtn = mkOmniEl(doc, 'button', 'imp-wb-attach-icon-btn', 'attach-back');
  backBtn.setAttribute('aria-label', 'Back');
  backBtn.hidden = true;
  backBtn.appendChild(createIconEl(doc, 'arrow-left', 'sm'));

  const titleEl = mkOmniEl(doc, 'span', 'imp-wb-attach-title');
  const titleIcon = createIconEl(doc, 'paperclip', 'sm');
  const titleText = mkOmniEl(doc, 'span', 'imp-wb-attach-title-text', 'attach-title');
  titleText.textContent = 'Attach';
  titleEl.append(titleIcon, titleText);

  const closeBtn = mkOmniEl(doc, 'button', 'imp-wb-attach-icon-btn', 'attach-close');
  closeBtn.setAttribute('aria-label', 'Close attachment picker');
  closeBtn.appendChild(createIconEl(doc, 'x', 'sm'));

  headerEl.append(backBtn, titleEl, closeBtn);

  const searchWrap = mkOmniEl(doc, 'div', 'imp-wb-attach-search-wrap');
  searchWrap.hidden = true;
  const searchInput = doc.createElement('input');
  searchInput.type = 'search';
  searchInput.className = 'imp-wb-attach-search';
  searchInput.dataset['part'] = 'attach-search';
  searchInput.placeholder = 'Search…';
  searchInput.setAttribute('aria-label', 'Search attachments');
  searchInput.autocomplete = 'off';
  searchInput.spellcheck = false;
  searchWrap.append(createIconEl(doc, 'search', 'sm'), searchInput);

  const pathBar = mkOmniEl(doc, 'div', 'imp-wb-attach-path', 'attach-path');
  pathBar.hidden = true;
  const upBtn = mkOmniEl(doc, 'button', 'imp-wb-attach-up', 'attach-up');
  upBtn.setAttribute('aria-label', 'Parent folder');
  upBtn.append(createIconEl(doc, 'arrow-up', 'sm'), doc.createTextNode('Up'));
  const pathLabel = mkOmniEl(doc, 'span', 'imp-wb-attach-path-label');
  pathBar.append(upBtn, pathLabel);

  const errorEl = mkOmniEl(doc, 'div', 'imp-wb-attach-error', 'attach-error');
  errorEl.setAttribute('role', 'alert');
  errorEl.hidden = true;

  const listEl = mkOmniEl(doc, 'div', 'imp-wb-attach-list', 'attach-list');
  listEl.setAttribute('role', 'listbox');
  attachKeyboardScrollAnchor(listEl, { signal: rootSignal });

  const footerEl = mkOmniEl(doc, 'div', 'imp-wb-attach-footer');
  footerEl.hidden = true;
  const uploadBtn = mkOmniEl(doc, 'button', 'imp-wb-attach-upload-btn', 'attach-upload');
  uploadBtn.append(createIconEl(doc, 'upload', 'sm'), doc.createTextNode('Upload from device'));
  footerEl.appendChild(uploadBtn);

  // Keep native file/capture inputs visually hidden (not display:none/inert) outside the popover so
  // iOS WKWebView reliably presents file, camera, and video pickers and delivers change/cancel.
  const makeHiddenFileInput = (part: string): HTMLInputElement => {
    const input = doc.createElement('input');
    input.type = 'file';
    input.className = 'imp-wb-attach-file-input';
    input.tabIndex = -1;
    input.setAttribute('aria-hidden', 'true');
    input.dataset['part'] = part;
    return input;
  };
  const fileInput = makeHiddenFileInput('attach-file-input');
  fileInput.multiple = true;
  const cameraInput = makeHiddenFileInput('attach-camera-input');
  cameraInput.accept = 'image/*';
  const videoInput = makeHiddenFileInput('attach-video-input');
  videoInput.accept = 'video/*';

  const syncCaptureAttributes = (): void => {
    const mobile = shouldUseMobileCapture(doc.defaultView);
    for (const input of [cameraInput, videoInput]) {
      if (mobile) {
        input.setAttribute('capture', 'environment');
        input.multiple = false;
      } else {
        input.removeAttribute('capture');
        input.multiple = true;
      }
    }
  };
  syncCaptureAttributes();

  pickerEl.append(headerEl, searchWrap, pathBar, errorEl, trayEl, listEl, footerEl);
  wrap.append(pickerEl, fileInput, cameraInput, videoInput);

  let isOpen = false;
  let activeView: 'tray' | 'sources' | 'source' | null = null;
  let activeSourceKey: string | null = null;
  let currentPath = '';
  let parentPath: string | null = null;
  let currentQuery = '';
  let busy = false;
  let listSeq = 0;
  let debounceTimer: ReturnType<typeof setTimeout> | undefined;
  let listAc: AbortController | null = null;
  let actionAc: AbortController | null = null;
  let openAc: AbortController | null = null;
  let exitObs: MutationObserver | null = null;
  let currentSources: readonly OmniboxAttachmentSource[] = [];
  let recentItems: readonly OmniboxRecentAttachment[] = Object.freeze([]);
  let recentRefreshSeq = 0;
  let recentRefreshAc: AbortController | null = null;
  let recentInflight: Promise<void> | null = null;
  let lastRecentFetchMs = 0;
  let lastPointerDownFetchMs = 0;
  let lastRecentFetchOffline = false;
  let recentsMutatedLocally = false;
  const tileNodes = new Map<string, RecentTileNode>();
  const warmPreviewLru = new Set<string>();
  const sourceUploadLimiter = createConcurrencyLimiter(MAX_CONCURRENT_ATTACHMENT_UPLOADS);
  const prefetchThumbLimiter = createConcurrencyLimiter(RECENT_PREFETCH_THUMB_CONCURRENCY);

  const isTilePreviewStale = (node: RecentTileNode): boolean =>
    node.previewLease?.revoked === true || !node.mediaEl || !node.mediaEl.getAttribute('src');

  const releaseTilePreview = (node: RecentTileNode): void => {
    node.previewToken += 1;
    warmPreviewLru.delete(node.blobId);
    node.previewAc?.abort();
    node.previewAc = null;
    if (node.mediaEl) {
      detachPreviewMedia(node.mediaEl);
      node.mediaEl.remove();
      node.mediaEl = null;
    }
    if (node.releasePreview) {
      const rel = node.releasePreview;
      node.releasePreview = null;
      rel();
    }
    node.previewLease = null;
    node.previewKind = null;
    node.previewPrefetch = false;
    node.previewState = 'idle';
    node.playBadge.hidden = true;
    delete node.el.dataset['hasMedia'];
  };

  const trimWarmPreviews = (): void => {
    while (warmPreviewLru.size > MAX_WARM_RECENT_PREVIEWS) {
      const oldest = warmPreviewLru.values().next().value;
      if (oldest === undefined) break;
      warmPreviewLru.delete(oldest);
      const node = tileNodes.get(oldest);
      if (node) releaseTilePreview(node);
    }
  };

  const touchWarmPreview = (blobId: string): void => {
    warmPreviewLru.delete(blobId);
    warmPreviewLru.add(blobId);
    if (!isOpen || activeView !== 'tray') trimWarmPreviews();
  };

  const unobserveTile = (node: RecentTileNode): void => {
    if (!node.observed) return;
    tileObserver?.unobserve(node.el);
    node.observed = false;
  };

  const removeTileNode = (node: RecentTileNode): void => {
    unobserveTile(node);
    releaseTilePreview(node);
    node.el.remove();
    tileNodes.delete(node.blobId);
  };

  const releaseAllTilePreviews = (): void => {
    for (const node of tileNodes.values()) {
      unobserveTile(node);
      releaseTilePreview(node);
    }
    warmPreviewLru.clear();
  };

  /** Keeps bounded decoded image thumbnails warm across tray close/subview switches; drops videos & stale loads. */
  const pauseTilePreviews = (): void => {
    for (const node of tileNodes.values()) {
      unobserveTile(node);
      if (node.previewState === 'loading') {
        if (!node.previewPrefetch) releaseTilePreview(node);
        continue;
      }
      if (node.previewState === 'ready') {
        if (node.previewKind !== 'image' || isTilePreviewStale(node)) {
          releaseTilePreview(node);
        } else {
          node.previewLease?.setVisible?.(false);
        }
      }
    }
    trimWarmPreviews();
  };

  const releaseWarmPreviews = (): void => {
    if (!isOpen || activeView !== 'tray') {
      releaseAllTilePreviews();
      return;
    }
    const rootRect = recentsEl.getBoundingClientRect();
    for (const node of tileNodes.values()) {
      if (node.previewState === 'loading' && node.previewPrefetch) {
        releaseTilePreview(node);
      } else if (node.previewState === 'ready') {
        if (isTilePreviewStale(node)) {
          releaseTilePreview(node);
          continue;
        }
        const r = node.el.getBoundingClientRect();
        if (r.width <= 0 || r.height <= 0 || r.right <= rootRect.left || r.left >= rootRect.right) {
          releaseTilePreview(node);
          if (tileObserver && !node.observed && (!isOfflineNow() || node.item.cached === true)) {
            node.observed = true;
            tileObserver.observe(node.el);
          }
        }
      }
    }
  };

  const loadTilePreview = (node: RecentTileNode, prefetch = false): void => {
    if (rootSignal.aborted) return;
    const trayOpen = isOpen && activeView === 'tray';
    if (!prefetch && !trayOpen) return;
    if (prefetch && (attachBtn.hidden || !canPrefetchNow())) return;
    const kind = classifyAttachmentPreviewKind(node.item.mime);
    const acquire = opts.client?.acquirePreview;
    if (!kind || !acquire) return;
    if (prefetch && kind !== 'image') return;
    if (node.previewState === 'ready') {
      if (isTilePreviewStale(node)) {
        releaseTilePreview(node);
      } else {
        if (!prefetch) {
          node.previewLease?.setVisible?.(true);
          if (node.previewKind === 'image') touchWarmPreview(node.blobId);
        }
        return;
      }
    }
    if (node.previewState === 'loading') {
      if (!prefetch && node.previewPrefetch) node.previewPrefetch = false;
      return;
    }
    if (node.previewState !== 'idle') return;
    if (isOfflineNow() && node.item.cached !== true) return;
    node.previewState = 'loading';
    node.previewPrefetch = prefetch;
    const token = ++node.previewToken;
    const ac = new AbortController();
    node.previewAc = ac;
    const item = node.item;
    const previewItem: AttachmentPreviewItem = {
      blobId: item.blobId,
      name: item.name,
      mime: item.mime,
      size: item.size,
      ...(item.width !== undefined ? { width: item.width } : {}),
      ...(item.height !== undefined ? { height: item.height } : {}),
      ...(item.thumbUrl !== undefined ? { thumbUrl: item.thumbUrl } : {}),
    };
    const previewOpts: AttachmentPreviewOptions = {
      thumbWidth: RECENT_PREVIEW_THUMB_WIDTH,
      visible: !prefetch,
      prefetch,
      onRevoke: () => {
        if (node.previewToken !== token) return;
        releaseTilePreview(node);
      },
    };
    const startAcquire = (): Promise<AttachmentPreviewLease | null> => {
      if (!prefetch) return acquire(previewItem, ac.signal, previewOpts);
      return prefetchThumbLimiter.run(() => {
        if (
          ac.signal.aborted
          || rootSignal.aborted
          || node.previewToken !== token
          || (!(isOpen && activeView === 'tray') && (attachBtn.hidden || !canPrefetchNow()))
        ) {
          throw new DOMException('Aborted', 'AbortError');
        }
        return acquire(previewItem, ac.signal, previewOpts);
      }, ac.signal);
    };
    void Promise.resolve()
      .then(startAcquire)
      .then((lease) => {
        const nowOpen = isOpen && activeView === 'tray';
        const allowWarm = node.previewPrefetch && !attachBtn.hidden && lease?.kind === 'image';
        if (
          ac.signal.aborted
          || rootSignal.aborted
          || node.previewToken !== token
          || node.previewAc !== ac
          || tileNodes.get(node.blobId) !== node
          || (!nowOpen && !allowWarm)
          || lease?.revoked === true
        ) {
          lease?.release();
          if (node.previewAc === ac && node.previewToken === token) {
            node.previewAc = null;
            node.previewPrefetch = false;
            node.previewState = 'idle';
          }
          return;
        }
        node.previewAc = null;
        node.previewPrefetch = false;
        if (!lease || !isSafeBlobPreviewUrl(lease.url, doc)) {
          lease?.release();
          node.previewState = 'failed';
          return;
        }
        node.previewLease = lease;
        node.previewKind = lease.kind;
        node.releasePreview = () => lease.release();
        node.previewState = 'ready';
        lease.setVisible?.(nowOpen);
        const media = createPreviewMediaEl(
          doc,
          lease.kind,
          lease.url,
          56,
          'imp-wb-attach-tile-media',
          () => {
            if (node.mediaEl !== media) return;
            node.el.dataset['hasMedia'] = 'true';
            node.playBadge.hidden = lease.kind !== 'video';
          },
          () => {
            if (node.mediaEl !== media) return;
            releaseTilePreview(node);
            node.previewState = 'failed';
          },
        );
        node.mediaEl = media;
        node.el.insertBefore(media, node.playBadge);
        if (lease.kind === 'image') touchWarmPreview(node.blobId);
      })
      .catch((err: unknown) => {
        if (ac.signal.aborted || rootSignal.aborted || node.previewToken !== token || node.previewAc !== ac) return;
        const wasPrefetch = node.previewPrefetch;
        node.previewAc = null;
        node.previewPrefetch = false;
        if (wasPrefetch && isAbortError(err)) {
          node.previewState = 'idle';
          return;
        }
        node.previewState = 'failed';
        const status = typeof (err as { status?: unknown } | null)?.status === 'number'
          ? (err as { status: number }).status
          : 0;
        if (status === 404 || status === 410) {
          pruneRecent(node.blobId);
        }
      });
  };

  const tileObserver = typeof IntersectionObserver === 'function'
    ? new IntersectionObserver(
      (entries) => {
        for (const entry of entries) {
          if (!entry.isIntersecting) continue;
          const id = (entry.target as HTMLElement).dataset['blobId'];
          const node = id ? tileNodes.get(id) : undefined;
          if (!node) continue;
          tileObserver?.unobserve(node.el);
          node.observed = false;
          loadTilePreview(node);
        }
      },
      { root: recentsEl, rootMargin: '0px 120px 0px 120px' },
    )
    : null;

  const syncTrayMaxWidth = (): void => {
    const barW = bar.offsetWidth;
    if (barW <= 0) return;
    const sr = clampPopoverSafeRect(bar);
    const safeW = sr.width > 16 ? sr.width - 16 : barW;
    const cs = doc.defaultView?.getComputedStyle(pickerEl);
    const chrome = cs
      ? (parseFloat(cs.paddingInlineStart) || 0)
        + (parseFloat(cs.paddingInlineEnd) || 0)
        + (parseFloat(cs.borderInlineStartWidth) || 0)
        + (parseFloat(cs.borderInlineEndWidth) || 0)
      : TRAY_CHROME_INLINE_PX;
    const inner = Math.max(180, Math.floor(Math.min(barW, safeW) - Math.max(TRAY_CHROME_INLINE_PX, chrome)));
    const next = `${inner}px`;
    if (pickerEl.style.getPropertyValue('--imp-attach-tray-max') !== next) {
      pickerEl.style.setProperty('--imp-attach-tray-max', next);
    }
  };

  const syncFloatOrigin = (): void => {
    if (!isOpen) return;
    const pw = pickerEl.offsetWidth;
    const ph = pickerEl.offsetHeight;
    const px = parseFloat(pickerEl.style.left);
    if (pw > 0 && ph > 0 && Number.isFinite(px)) {
      const br = attachBtn.getBoundingClientRect();
      const ox = Math.max(0, Math.min(pw, br.left + br.width * 0.5 - px));
      const oy = pickerEl.dataset['side'] === 'bottom' ? 0 : ph;
      const next = `${Math.round(ox)}px ${Math.round(oy)}px`;
      if (pickerEl.style.getPropertyValue('--imp-attach-origin') !== next) {
        pickerEl.style.setProperty('--imp-attach-origin', next);
      }
    }
  };

  const syncFloat = (): void => {
    syncTrayMaxWidth();
    pickerEl.updatePosition();
    syncFloatOrigin();
  };

  const getRows = (): HTMLButtonElement[] =>
    Array.from(listEl.querySelectorAll<HTMLButtonElement>('button.imp-wb-attach-row:not(:disabled)'));

  const getTrayButtons = (): HTMLButtonElement[] =>
    Array.from(
      trayEl.querySelectorAll<HTMLButtonElement>(
        'button.imp-wb-attach-tile:not(:disabled), button.imp-wb-attach-action:not(:disabled)',
      ),
    ).filter((b) => !b.hidden && !b.parentElement?.hidden);

  const clearError = (): void => {
    const wasVisible = !errorEl.hidden;
    errorEl.textContent = '';
    errorEl.hidden = true;
    delete errorEl.dataset['errorCode'];
    delete errorEl.dataset['errorReason'];
    if (wasVisible && isOpen) syncFloat();
  };

  const showError = (err: unknown): void => {
    const msg = err instanceof Error && err.message.trim()
      ? err.message.trim()
      : String(err || 'Could not attach item.');
    errorEl.textContent = msg;
    if (err instanceof AttachmentSourceError) {
      if (err.code) errorEl.dataset['errorCode'] = err.code;
      else delete errorEl.dataset['errorCode'];
      if (err.reason) errorEl.dataset['errorReason'] = err.reason;
      else delete errorEl.dataset['errorReason'];
    } else {
      delete errorEl.dataset['errorCode'];
      delete errorEl.dataset['errorReason'];
    }
    errorEl.hidden = false;
    syncFloat();
  };

  const cancelPending = (): void => {
    if (debounceTimer !== undefined) {
      clearTimeout(debounceTimer);
      debounceTimer = undefined;
    }
    listSeq += 1;
    listAc?.abort();
    listAc = null;
    actionAc?.abort();
    actionAc = null;
    busy = false;
    uploadBtn.disabled = false;
    pickerEl.setAttribute('aria-busy', 'false');
  };

  const setBusy = (next: boolean): void => {
    busy = next;
    uploadBtn.disabled = next;
    pickerEl.setAttribute('aria-busy', String(next));
    for (const row of Array.from(listEl.querySelectorAll<HTMLButtonElement>('button.imp-wb-attach-row'))) {
      row.disabled = next || row.dataset['offlineDisabled'] === 'true';
    }
  };

  const renderEmpty = (message: string): void => {
    const empty = mkOmniEl(doc, 'div', 'imp-wb-attach-empty', 'attach-empty');
    empty.textContent = message;
    listEl.replaceChildren(empty);
    syncFloat();
  };

  const finalizeClose = (): void => {
    if (isOpen) return;
    exitObs?.disconnect();
    pauseTilePreviews();
    clearError();
    listEl.replaceChildren();
    pickerEl.hidden = true;
    delete pickerEl.dataset['view'];
    delete pickerEl.dataset['source'];
    delete pickerEl.dataset['hasRecents'];
  };

  if (typeof MutationObserver === 'function') {
    exitObs = new MutationObserver(() => {
      if (!isOpen && (pickerEl.hidden || pickerEl.dataset['state'] === 'closed')) finalizeClose();
    });
  }

  const close = (restoreFocus = false): void => {
    if (!isOpen) return;
    isOpen = false;
    activeView = null;
    openAc?.abort();
    openAc = null;
    cancelPending();
    activeSourceKey = null;
    currentPath = '';
    parentPath = null;
    currentQuery = '';
    searchInput.value = '';
    attachBtn.setAttribute('aria-expanded', 'false');
    if (pickerEl.open) pickerEl.hide();
    if (pickerEl.hidden || pickerEl.dataset['state'] === 'closed' || !exitObs) {
      finalizeClose();
    } else {
      exitObs.observe(pickerEl, { attributes: true, attributeFilter: ['hidden', 'data-state'] });
    }
    if (restoreFocus && !attachBtn.hidden && !rootSignal.aborted) {
      attachBtn.focus({ preventScroll: true });
    }
  };

  const ensureOpenShell = (): void => {
    if (!isOpen) {
      isOpen = true;
      exitObs?.disconnect();
      openAc?.abort();
      const ac = (openAc = new AbortController());
      syncTrayMaxWidth();
      attachBtn.setAttribute('aria-expanded', 'true');
      // <imp-popover>.show() runs attachFloating synchronously, so compute transform-origin right after it.
      pickerEl.show();
      syncFloatOrigin();
      // Register after show() so focus-scope Escape preemptors run first, while preempting parent dialogs/threads.
      doc.addEventListener('keydown', (ev) => {
        if (!isOpen || !isEsc(ev) || !isTopEsc(pickerEl)) return;
        if (ev.target instanceof Element && ev.target.closest('[data-imp-preserve-overlays]')) return;
        ev.preventDefault();
        ev.stopImmediatePropagation();
        close(true);
      }, { capture: true, signal: ac.signal });
      return;
    }
    syncFloat();
  };

  pickerEl.addEventListener('imp-close', (ev) => {
    if (ev.target !== pickerEl) return;
    ev.stopPropagation();
    if (isOpen) close(true);
  }, { signal: rootSignal });

  const findSource = (key: string | null): OmniboxAttachmentSource | undefined =>
    key ? currentSources.find((s) => s.key === key) : undefined;

  const syncSourcesActionBtn = (): void => {
    const show = shouldShowAttachmentSourcesAction(currentSources);
    const wasFocused = doc.activeElement === sourcesAction.btn;
    sourcesAction.btn.hidden = !show;
    if (!show) {
      sourcesAction.btn.tabIndex = -1;
      if (wasFocused && isOpen && activeView === 'tray') {
        fileAction.btn.focus({ preventScroll: true });
      }
      return;
    }
    const off = isOfflineNow();
    const allOff = currentSources.every((s) => isSourceOfflineDisabled(s, off));
    const single = currentSources.length === 1 ? currentSources[0]! : null;
    const baseLabel = single ? `Browse ${single.label}` : 'Browse sources';
    // Keep the sources button distinct from Files/Camera/Video and avoid the blank-page `file` glyph.
    const candidateIcon = single?.icon && hasIcon(single.icon) ? single.icon : 'more-horizontal';
    sourcesAction.icon.name = RESERVED_TRAY_ACTION_ICONS.has(candidateIcon)
      ? 'more-horizontal'
      : candidateIcon;
    sourcesAction.btn.disabled = allOff;
    if (allOff) {
      sourcesAction.btn.dataset['offlineDisabled'] = 'true';
      sourcesAction.btn.title = UNAVAILABLE_OFFLINE_LABEL;
      sourcesAction.btn.setAttribute('aria-label', `${baseLabel} (${UNAVAILABLE_OFFLINE_LABEL})`);
    } else {
      delete sourcesAction.btn.dataset['offlineDisabled'];
      sourcesAction.btn.title = baseLabel;
      sourcesAction.btn.setAttribute('aria-label', baseLabel);
    }
  };

  const syncTileState = (node: RecentTileNode, selected: ReadonlySet<string>, off: boolean): void => {
    const item = node.item;
    const isSelected = selected.has(item.blobId);
    const offDisabled = off && item.cached !== true && !isSelected;
    node.el.dataset['selected'] = isSelected ? 'true' : 'false';
    node.el.setAttribute('aria-pressed', isSelected ? 'true' : 'false');
    node.checkBadge.hidden = !isSelected;
    node.el.disabled = offDisabled;
    if (offDisabled) {
      node.el.dataset['offlineDisabled'] = 'true';
      node.el.title = UNAVAILABLE_OFFLINE_LABEL;
      node.el.setAttribute('aria-label', `${item.name} (${UNAVAILABLE_OFFLINE_LABEL})`);
    } else {
      delete node.el.dataset['offlineDisabled'];
      const sizeText = item.size > 0 ? ` (${formatAttachmentSize(item.size)})` : '';
      node.el.title = `${item.name}${sizeText}`;
      node.el.setAttribute('aria-label', isSelected ? `${item.name}, attached` : `Attach ${item.name}`);
    }
  };

  const createTileNode = (item: OmniboxRecentAttachment): RecentTileNode => {
    const el = mkOmniEl(doc, 'button', 'imp-wb-attach-tile', 'attach-recent');
    el.dataset['blobId'] = item.blobId;
    el.tabIndex = -1;

    const fallback = mkOmniEl(doc, 'span', 'imp-wb-attach-tile-fallback');
    const icon = createIconEl(doc, resolveAttachmentIcon(item.mime, item.name), 'md');
    icon.className = 'imp-wb-attach-tile-icon';
    const extEl = mkOmniEl(doc, 'span', 'imp-wb-attach-tile-ext');
    const nameEl = mkOmniEl(doc, 'span', 'imp-wb-attach-tile-name');
    fallback.append(icon, extEl, nameEl);

    const playBadge = mkOmniEl(doc, 'span', 'imp-wb-attach-tile-play');
    playBadge.setAttribute('aria-hidden', 'true');
    playBadge.hidden = true;
    playBadge.appendChild(createIconEl(doc, 'play', 'sm'));

    const checkBadge = mkOmniEl(doc, 'span', 'imp-wb-attach-tile-check');
    checkBadge.setAttribute('aria-hidden', 'true');
    checkBadge.hidden = true;
    checkBadge.appendChild(createIconEl(doc, 'check', 'sm'));

    el.append(fallback, playBadge, checkBadge);

    const node: RecentTileNode = {
      blobId: item.blobId,
      el,
      icon,
      extEl,
      nameEl,
      playBadge,
      checkBadge,
      item,
      mediaEl: null,
      previewAc: null,
      previewLease: null,
      previewKind: null,
      releasePreview: null,
      previewState: 'idle',
      previewPrefetch: false,
      previewToken: 0,
      observed: false,
    };

    el.addEventListener('click', () => {
      const live = node.item;
      const originKey = opts.getOriginKey();
      if (opts.getSelectedBlobIds().has(live.blobId)) {
        clearError();
        if (opts.onRemoveByBlobId(live.blobId, originKey)) {
          announce(`Removed ${live.name}`, 'polite', doc);
        }
        return;
      }
      if (isOfflineNow() && live.cached !== true) {
        showError(makeOfflineAttachmentError());
        return;
      }
      if (live.size > MAX_ATTACHMENT_BYTES) {
        showError(new AttachmentSourceError(
          `Cannot attach '${live.name}': file exceeds ${formatAttachmentSize(MAX_ATTACHMENT_BYTES)} limit.`,
          { status: 413, code: 'too_large', reason: 'too_large' },
        ));
        return;
      }
      if (opts.getAttachmentCount(originKey) >= MAX_DRAFT_ATTACHMENTS) {
        showError(new AttachmentSourceError(
          `Maximum of ${MAX_DRAFT_ATTACHMENTS} attachments per message.`,
          { status: 400, code: 'invalid_request', reason: 'max_attachments' },
        ));
        return;
      }
      // 0ms close + optimistic keyed chip staging.
      close(false);
      opts.onStageRecent(live, originKey);
      opts.onAfterAttach();
    });

    return node;
  };

  const syncTrayTabStops = (): void => {
    const btns = getTrayButtons();
    if (btns.length === 0) return;
    const focused = btns.find((b) => b === doc.activeElement)
      ?? btns.find((b) => b.tabIndex === 0)
      ?? btns[0]!;
    for (const b of btns) b.tabIndex = b === focused ? 0 : -1;
  };

  const scheduleTilePreviews = (): void => {
    if (!isOpen || activeView !== 'tray' || rootSignal.aborted) return;
    const off = isOfflineNow();
    const readyImages: string[] = [];
    for (let i = 0; i < recentItems.length; i++) {
      const item = recentItems[i]!;
      const node = tileNodes.get(item.blobId);
      if (!node) continue;
      const kind = classifyAttachmentPreviewKind(item.mime);
      if (!kind) continue;
      if (node.previewState === 'ready') {
        if (isTilePreviewStale(node)) {
          releaseTilePreview(node);
        } else {
          node.previewLease?.setVisible?.(true);
          if (node.previewKind === 'image') readyImages.push(node.blobId);
          continue;
        }
      }
      if (node.previewState === 'loading') {
        if (node.previewPrefetch) node.previewPrefetch = false;
        continue;
      }
      if (node.previewState === 'idle' && (!off || item.cached === true)) {
        if (i < RECENT_EAGER_PREVIEW_COUNT && kind === 'image') {
          unobserveTile(node);
          loadTilePreview(node, false);
        } else if (tileObserver) {
          if (!node.observed) {
            node.observed = true;
            tileObserver.observe(node.el);
          }
        } else {
          loadTilePreview(node, false);
        }
      }
    }
    // Promote ready images from oldest to newest so leading tiles stay MRU on close.
    for (let i = readyImages.length - 1; i >= 0; i--) {
      touchWarmPreview(readyImages[i]!);
    }
  };

  const renderRecentTiles = (schedulePreviews: boolean, reposition = true): void => {
    const selected = opts.getSelectedBlobIds();
    const off = isOfflineNow();
    const keep = new Set(recentItems.map((it) => it.blobId));
    for (const [id, node] of Array.from(tileNodes.entries())) {
      if (!keep.has(id)) removeTileNode(node);
    }

    for (let i = 0; i < recentItems.length; i++) {
      const item = recentItems[i]!;
      let node = tileNodes.get(item.blobId);
      if (!node) {
        node = createTileNode(item);
        tileNodes.set(item.blobId, node);
      }
      const prevMime = node.item.mime;
      node.item = item;
      const iconName = resolveAttachmentIcon(item.mime, item.name);
      if (node.icon.name !== iconName) node.icon.name = iconName;
      const ext = extractShortExtension(item.name).toUpperCase();
      if (node.extEl.textContent !== ext) node.extEl.textContent = ext;
      node.extEl.hidden = ext.length === 0;
      if (node.nameEl.textContent !== item.name) node.nameEl.textContent = item.name;
      const kind = classifyAttachmentPreviewKind(item.mime);
      node.el.dataset['mediaKind'] = kind ?? 'file';
      if (prevMime !== item.mime && node.previewState !== 'idle') releaseTilePreview(node);
      syncTileState(node, selected, off);

      const cur = recentsEl.children[i] ?? null;
      if (cur !== node.el) recentsEl.insertBefore(node.el, cur);
    }

    if (schedulePreviews) scheduleTilePreviews();

    const hasRecents = recentItems.length > 0;
    recentsEl.hidden = !hasRecents;
    dividerEl.hidden = !hasRecents;
    if (activeView === 'tray') {
      pickerEl.dataset['hasRecents'] = hasRecents ? 'true' : 'false';
      syncTrayTabStops();
      if (isOpen && reposition) syncFloat();
    }
  };

  const warmLeadingThumbnails = (): void => {
    if (rootSignal.aborted || isOpen || attachBtn.hidden || recentItems.length === 0 || !canPrefetchNow()) return;
    renderRecentTiles(false, false);
    let warmed = 0;
    const scan = Math.min(recentItems.length, RECENT_PREFETCH_THUMB_SCAN);
    for (let i = 0; i < scan && warmed < RECENT_PREFETCH_THUMB_COUNT; i++) {
      const item = recentItems[i]!;
      if (classifyAttachmentPreviewKind(item.mime) !== 'image') continue;
      const node = tileNodes.get(item.blobId);
      if (!node) continue;
      warmed += 1;
      loadTilePreview(node, true);
    }
  };

  const hydrateFromPeek = (): boolean => {
    if (rootSignal.aborted || recentsMutatedLocally || recentItems.length > 0) return false;
    const peekFn = opts.client?.peekCachedRecents;
    if (!peekFn) return false;
    const peeked = peekFn();
    if (!peeked || peeked.length === 0) return false;
    recentItems = mergeRecentAttachments(peeked, [], MAX_RECENT_ATTACHMENTS);
    return recentItems.length > 0;
  };

  const syncSelected = (): void => {
    if (!isOpen) return;
    if (activeView === 'tray') {
      const selected = opts.getSelectedBlobIds();
      const off = isOfflineNow();
      for (const node of tileNodes.values()) syncTileState(node, selected, off);
      syncTrayTabStops();
    }
    // Flush shell safe-rect immediately so chip-strip changes reposition the open popover on the same frame.
    untrack(() => (wrap.closest?.('imp-shell') as (HTMLElement & { measure?: () => void }) | null)?.measure?.());
    syncFloatOrigin();
  };

  const noteRecent = (att: OmniboxAttachment, cached?: boolean): void => {
    const nowMs = Date.now();
    const parsed = parseRecentAttachment({
      blobId: att.blobId,
      name: att.name,
      mime: att.mime,
      size: att.size,
      createdMs: nowMs,
      ...(cached !== undefined ? { cached } : {}),
    });
    if (!parsed) return;
    recentRefreshSeq += 1;
    recentRefreshAc?.abort();
    recentRefreshAc = null;
    recentInflight = null;
    recentsMutatedLocally = true;
    recentItems = mergeRecentAttachments([parsed], recentItems, MAX_RECENT_ATTACHMENTS);
    if (isOpen && activeView === 'tray') renderRecentTiles(true);
    void Promise.resolve().then(() => opts.client?.recordRecent?.(att, nowMs)).catch(() => undefined);
  };

  const pruneRecent = (blobId: string): void => {
    if (!blobId) return;
    recentRefreshSeq += 1;
    recentRefreshAc?.abort();
    recentRefreshAc = null;
    recentInflight = null;
    recentsMutatedLocally = true;
    const next = recentItems.filter((it) => it.blobId !== blobId);
    const staleNode = tileNodes.get(blobId);
    if (next.length !== recentItems.length) {
      recentItems = Object.freeze(next);
      if (isOpen && activeView === 'tray') renderRecentTiles(true);
      else if (staleNode) removeTileNode(staleNode);
    } else if (staleNode) {
      removeTileNode(staleNode);
    }
    void Promise.resolve().then(() => opts.client?.pruneRecent?.(blobId)).catch(() => undefined);
  };

  const resetRecents = (): void => {
    recentRefreshSeq += 1;
    recentRefreshAc?.abort();
    recentRefreshAc = null;
    recentInflight = null;
    lastRecentFetchMs = 0;
    lastPointerDownFetchMs = 0;
    lastRecentFetchOffline = false;
    recentsMutatedLocally = false;
    recentItems = Object.freeze([]);
    releaseAllTilePreviews();
    for (const node of tileNodes.values()) node.el.remove();
    tileNodes.clear();
    recentsEl.hidden = true;
    dividerEl.hidden = true;
    if (activeView === 'tray') {
      pickerEl.dataset['hasRecents'] = 'false';
      syncTrayTabStops();
      if (isOpen) syncFloat();
    }
  };

  const refreshRecents = (
    minIntervalMs: number,
    rOpts?: { readonly prefetch?: boolean; readonly warmThumbs?: boolean },
  ): void => {
    if (rootSignal.aborted) return;
    const off = isOfflineNow();
    const listFn = opts.client?.listRecents;
    const cachedFn = opts.client?.loadCachedRecents;
    if (off && !cachedFn && !listFn) return;
    if (!off && !listFn && !cachedFn) return;
    const nowMs = Date.now();
    if (recentInflight && lastRecentFetchOffline === off) return;
    if (
      minIntervalMs > 0
      && lastRecentFetchMs > 0
      && lastRecentFetchOffline === off
      && nowMs - lastRecentFetchMs < minIntervalMs
    ) {
      if (rOpts?.warmThumbs) warmLeadingThumbnails();
      return;
    }
    recentRefreshAc?.abort();
    const ac = new AbortController();
    recentRefreshAc = ac;
    const seq = ++recentRefreshSeq;
    lastRecentFetchOffline = off;
    const isPrefetch = rOpts?.prefetch === true;
    const warmThumbs = rOpts?.warmThumbs === true;
    const task = Promise.resolve()
      .then(() => {
        if (off && cachedFn) return cachedFn();
        if (listFn) {
          return listFn({
            limit: MAX_RECENT_ATTACHMENTS,
            signal: ac.signal,
            ...(isPrefetch ? { prefetch: true } : {}),
          });
        }
        return cachedFn!();
      })
      .then((items) => {
        if (rootSignal.aborted || ac.signal.aborted || seq !== recentRefreshSeq) return;
        lastRecentFetchMs = Date.now();
        recentsMutatedLocally = false;
        const next = mergeRecentAttachments(items, [], MAX_RECENT_ATTACHMENTS);
        const changed = !sameRecentAttachmentList(recentItems, next);
        recentItems = next;
        if (isOpen && activeView === 'tray') {
          if (changed) renderRecentTiles(true);
        } else if (warmThumbs) {
          warmLeadingThumbnails();
        }
      })
      .catch(() => {
        // Keep last-known cached recents on transient refresh errors.
      })
      .finally(() => {
        if (recentInflight === task) recentInflight = null;
        if (recentRefreshAc === ac) recentRefreshAc = null;
      });
    recentInflight = task;
  };

  const prefetchRecents = (): void => {
    if (rootSignal.aborted || attachBtn.hidden || !canPrefetchNow()) return;
    hydrateFromPeek();
    warmLeadingThumbnails();
    refreshRecents(RECENT_PREFETCH_THROTTLE_MS, { prefetch: true, warmThumbs: true });
  };

  // Frame-0 synchronous L1 hydration, backed by zero-network IDB hydration on cold L1 miss.
  hydrateFromPeek();
  if (opts.client?.loadCachedRecents) {
    const hydrateSeq = recentRefreshSeq;
    void Promise.resolve()
      .then(() => opts.client!.loadCachedRecents!())
      .then((items) => {
        if (rootSignal.aborted || recentRefreshSeq !== hydrateSeq) return;
        if (items.length === 0 && recentItems.length === 0) return;
        const next = mergeRecentAttachments(items, recentItems, MAX_RECENT_ATTACHMENTS);
        if (sameRecentAttachmentList(recentItems, next)) return;
        recentItems = next;
        if (isOpen && activeView === 'tray') renderRecentTiles(true);
      })
      .catch(() => undefined);
  }

  const openTray = (focusPrimary: boolean): void => {
    cancelPending();
    clearError();
    activeView = 'tray';
    activeSourceKey = null;
    currentPath = '';
    parentPath = null;
    currentQuery = '';
    searchInput.value = '';
    fileInput.accept = '';
    syncCaptureAttributes();
    pickerEl.dataset['view'] = 'tray';
    delete pickerEl.dataset['source'];
    pickerEl.setAttribute('aria-label', 'Attach');
    headerEl.hidden = true;
    searchWrap.hidden = true;
    pathBar.hidden = true;
    listEl.hidden = true;
    footerEl.hidden = true;
    trayEl.hidden = false;
    syncSourcesActionBtn();
    hydrateFromPeek();
    renderRecentTiles(false, false);
    ensureOpenShell();
    scheduleTilePreviews();
    const coalesceMs = lastPointerDownFetchMs > 0
      && lastRecentFetchMs >= lastPointerDownFetchMs
      && Date.now() - lastPointerDownFetchMs < RECENT_POINTERDOWN_COALESCE_MS
      ? RECENT_POINTERDOWN_COALESCE_MS
      : 0;
    lastPointerDownFetchMs = 0;
    refreshRecents(coalesceMs);
    if (focusPrimary) {
      queueMicrotask(() => {
        if (!isOpen || activeView !== 'tray') return;
        const first = getTrayButtons()[0];
        first?.focus({ preventScroll: true });
      });
    }
  };

  const runCustomPick = async (src: OmniboxAttachmentSource): Promise<void> => {
    if (!src.pick || busy) return;
    clearError();
    const originKey = opts.getOriginKey();
    const ac = new AbortController();
    actionAc = ac;
    setBusy(true);
    try {
      const result = await src.pick({
        signal: ac.signal,
        attach: (att) => {
          if (!rootSignal.aborted && !ac.signal.aborted) opts.onAttach(att, originKey);
        },
        uploadFile: (file) => uploadViaSource(src, file, originKey, ac.signal),
      });
      if (rootSignal.aborted || ac.signal.aborted) return;
      if (Array.isArray(result)) {
        for (const att of result) opts.onAttach(att, originKey);
      }
      close(false);
      opts.onAfterAttach();
    } catch (err) {
      if (rootSignal.aborted || ac.signal.aborted) return;
      ensureOpenShell();
      showError(err);
    } finally {
      if (actionAc === ac) {
        actionAc = null;
        setBusy(false);
      }
    }
  };

  const uploadViaSource = async (
    src: OmniboxAttachmentSource,
    file: File,
    originKey: string,
    sig: AbortSignal,
  ): Promise<OmniboxAttachment> => {
    const cap = Math.min(src.maxBytes ?? MAX_SOURCE_ATTACHMENT_BYTES, MAX_SOURCE_ATTACHMENT_BYTES);
    if (file.size === 0) {
      throw new AttachmentSourceError(`Cannot attach '${file.name || 'file'}': file is empty.`, {
        status: 400,
        code: 'invalid_request',
        reason: 'empty_file',
      });
    }
    if (file.size > cap) {
      throw new AttachmentSourceError(
        `Cannot attach '${file.name || 'file'}': file exceeds ${formatAttachmentSize(cap)} limit.`,
        { status: 413, code: 'too_large', reason: 'too_large' },
      );
    }
    // Offline: never hit remote /api/attachments/sources/.../upload; stage local device files directly.
    if (isOfflineNow()) {
      return await opts.uploadFallback(file, originKey, sig);
    }
    if (typeof src.uploadFile === 'function') {
      return await src.uploadFile(file, sig);
    }
    if (opts.client) {
      return await opts.client.uploadFile({ plugin: src.plugin, id: src.id }, file, sig);
    }
    return await opts.uploadFallback(file, originKey, sig);
  };

  const attachItemFromSource = async (src: OmniboxAttachmentSource, item: AttachmentSourceItem): Promise<void> => {
    if (busy) return;
    if (isOfflineNow()) {
      showError(makeOfflineAttachmentError());
      return;
    }
    const originKey = opts.getOriginKey();
    if (opts.getAttachmentCount(originKey) >= MAX_DRAFT_ATTACHMENTS) {
      showError(new AttachmentSourceError(
        `Maximum of ${MAX_DRAFT_ATTACHMENTS} attachments per message.`,
        { status: 400, code: 'invalid_request', reason: 'max_attachments' },
      ));
      return;
    }
    clearError();
    const ac = new AbortController();
    actionAc = ac;
    setBusy(true);
    try {
      let uploaded: OmniboxAttachment;
      if (typeof src.attachItem === 'function') {
        uploaded = await src.attachItem(item.id, ac.signal);
      } else if (opts.client) {
        uploaded = await opts.client.attachItem({ plugin: src.plugin, id: src.id }, item.id, ac.signal);
      } else {
        throw new AttachmentSourceError(`Attachment source '${src.label}' cannot read items.`, {
          code: 'unavailable',
          reason: 'no_client',
        });
      }
      if (rootSignal.aborted || ac.signal.aborted) return;
      opts.onAttach(uploaded, originKey);
      close(false);
      opts.onAfterAttach();
    } catch (err) {
      if (rootSignal.aborted || ac.signal.aborted) return;
      showError(err);
    } finally {
      if (actionAc === ac) {
        actionAc = null;
        setBusy(false);
      }
    }
  };

  const loadSourceItems = async (src: OmniboxAttachmentSource, path: string, query: string): Promise<void> => {
    if (debounceTimer !== undefined) {
      clearTimeout(debounceTimer);
      debounceTimer = undefined;
    }
    listAc?.abort();
    const ac = new AbortController();
    listAc = ac;
    const seq = ++listSeq;
    clearError();
    if (isOfflineNow()) {
      listEl.setAttribute('aria-busy', 'false');
      pathBar.hidden = true;
      searchInput.disabled = true;
      searchInput.title = UNAVAILABLE_OFFLINE_LABEL;
      upBtn.disabled = true;
      upBtn.title = UNAVAILABLE_OFFLINE_LABEL;
      renderEmpty(UNAVAILABLE_OFFLINE_LABEL);
      return;
    }
    searchInput.disabled = false;
    searchInput.title = '';
    upBtn.disabled = false;
    upBtn.title = '';
    listEl.setAttribute('aria-busy', 'true');
    renderEmpty('Loading…');

    try {
      let res: AttachmentSourceListResult;
      if (typeof src.listItems === 'function') {
        res = await src.listItems({ path, query, limit: ATTACHMENT_LIST_LIMIT, signal: ac.signal });
      } else if (opts.client) {
        res = await opts.client.listItems(
          { plugin: src.plugin, id: src.id },
          { path, query, limit: ATTACHMENT_LIST_LIMIT, signal: ac.signal },
        );
      } else {
        throw new AttachmentSourceError(`Attachment source '${src.label}' is unavailable.`, {
          code: 'unavailable',
          reason: 'no_client',
        });
      }
      if (rootSignal.aborted || ac.signal.aborted || seq !== listSeq || activeSourceKey !== src.key) return;
      currentPath = res.path;
      parentPath = typeof res.parentPath === 'string' ? res.parentPath : null;
      const showPath = currentPath.length > 0 && query.trim().length === 0;
      pathBar.hidden = !showPath;
      pathLabel.textContent = currentPath;
      upBtn.hidden = parentPath === null;

      if (res.items.length === 0) {
        renderEmpty(query.trim().length > 0 ? 'No matching items.' : 'No items found.');
        return;
      }
      const frag = doc.createDocumentFragment();
      for (const item of res.items) {
        const row = mkOmniEl(doc, 'button', 'imp-wb-attach-row', 'attach-item');
        row.dataset['itemId'] = item.id;
        row.dataset['itemKind'] = item.kind;
        row.setAttribute('role', 'option');
        row.setAttribute('aria-selected', 'false');
        row.appendChild(createIconEl(doc, item.kind === 'dir' ? 'folder' : 'file', 'sm'));

        const body = mkOmniEl(doc, 'span', 'imp-wb-attach-row-body');
        const lbl = mkOmniEl(doc, 'span', 'imp-wb-attach-row-label');
        lbl.textContent = item.label;
        body.appendChild(lbl);
        if (item.subtitle && item.subtitle !== item.label) {
          const sub = mkOmniEl(doc, 'span', 'imp-wb-attach-row-sub');
          sub.textContent = item.subtitle;
          body.appendChild(sub);
        }
        row.appendChild(body);

        if (item.kind === 'dir') {
          row.appendChild(createIconEl(doc, 'chevron-right', 'sm'));
        } else if (typeof item.sizeBytes === 'number' && Number.isFinite(item.sizeBytes)) {
          const meta = mkOmniEl(doc, 'span', 'imp-wb-attach-row-meta');
          meta.textContent = formatAttachmentSize(item.sizeBytes);
          row.appendChild(meta);
        }

        row.addEventListener('click', () => {
          const live = findSource(src.key);
          if (!live) return;
          if (item.kind === 'dir') {
            currentQuery = '';
            searchInput.value = '';
            void loadSourceItems(live, item.id, '');
          } else {
            void attachItemFromSource(live, item);
          }
        });
        frag.appendChild(row);
      }
      if (res.truncated) {
        const note = mkOmniEl(doc, 'div', 'imp-wb-attach-empty');
        note.textContent = 'Showing first results — refine your search to narrow down.';
        frag.appendChild(note);
      }
      listEl.replaceChildren(frag);
      syncFloat();
    } catch (err) {
      if (rootSignal.aborted || ac.signal.aborted || seq !== listSeq || activeSourceKey !== src.key) return;
      listEl.replaceChildren();
      showError(err);
    } finally {
      if (seq === listSeq) {
        listEl.setAttribute('aria-busy', 'false');
      }
    }
  };

  const renderSourceMenu = (focusFirst: boolean): void => {
    cancelPending();
    clearError();
    pauseTilePreviews();
    activeView = 'sources';
    activeSourceKey = null;
    currentPath = '';
    parentPath = null;
    currentQuery = '';
    searchInput.value = '';
    pickerEl.dataset['view'] = 'sources';
    delete pickerEl.dataset['source'];
    delete pickerEl.dataset['hasRecents'];
    pickerEl.setAttribute('aria-label', 'Choose attachment source');
    trayEl.hidden = true;
    headerEl.hidden = false;
    backBtn.hidden = false;
    backBtn.setAttribute('aria-label', 'Back to attachment tray');
    titleIcon.name = 'paperclip';
    titleText.textContent = 'Attach from';
    searchWrap.hidden = true;
    pathBar.hidden = true;
    footerEl.hidden = true;
    listEl.hidden = false;
    listEl.setAttribute('aria-label', 'Attachment sources');

    const frag = doc.createDocumentFragment();
    const off = isOfflineNow();
    for (const src of currentSources) {
      const srcOff = isSourceOfflineDisabled(src, off);
      const row = mkOmniEl(doc, 'button', 'imp-wb-attach-row', 'attach-source');
      row.dataset['sourceKey'] = src.key;
      row.dataset['plugin'] = src.plugin;
      row.setAttribute('role', 'option');
      row.setAttribute('aria-selected', 'false');
      row.disabled = srcOff;
      if (srcOff) {
        row.dataset['offlineDisabled'] = 'true';
        row.title = UNAVAILABLE_OFFLINE_LABEL;
        row.setAttribute('aria-label', `${src.label} (${UNAVAILABLE_OFFLINE_LABEL})`);
      }
      row.appendChild(createIconEl(doc, src.icon, 'md'));

      const body = mkOmniEl(doc, 'span', 'imp-wb-attach-row-body');
      const lbl = mkOmniEl(doc, 'span', 'imp-wb-attach-row-label');
      lbl.textContent = src.label;
      body.appendChild(lbl);
      const subText = srcOff ? UNAVAILABLE_OFFLINE_LABEL : src.description;
      if (subText) {
        const sub = mkOmniEl(doc, 'span', 'imp-wb-attach-row-sub');
        sub.textContent = subText;
        body.appendChild(sub);
      }
      row.appendChild(body);
      row.appendChild(createIconEl(doc, 'chevron-right', 'sm'));
      row.addEventListener('click', () => {
        if (isSourceOfflineDisabled(src, isOfflineNow())) {
          showError(makeOfflineAttachmentError());
          return;
        }
        const live = findSource(src.key);
        if (live) openSource(live, true, true);
      });
      frag.appendChild(row);
    }
    listEl.replaceChildren(frag);
    ensureOpenShell();
    if (focusFirst) {
      queueMicrotask(() => {
        if (isOpen && activeView === 'sources') getRows()[0]?.focus({ preventScroll: true });
      });
    }
  };

  const openSource = (src: OmniboxAttachmentSource, focusPrimary: boolean, userInitiated: boolean): void => {
    const canBrowse = sourceSupportsBrowse(src);
    const canUpload = sourceSupportsUpload(src);
    if (typeof src.pick === 'function' && !canBrowse && !canUpload) {
      if (userInitiated) {
        void runCustomPick(src);
      } else {
        renderSourceMenu(focusPrimary);
      }
      return;
    }
    cancelPending();
    clearError();
    pauseTilePreviews();
    activeView = 'source';
    activeSourceKey = src.key;
    currentPath = '';
    parentPath = null;
    currentQuery = '';
    searchInput.value = '';
    pickerEl.dataset['view'] = 'source';
    pickerEl.dataset['source'] = src.key;
    delete pickerEl.dataset['hasRecents'];
    pickerEl.setAttribute('aria-label', `Attach ${src.label}`);
    trayEl.hidden = true;
    headerEl.hidden = false;
    backBtn.hidden = false;
    backBtn.setAttribute(
      'aria-label',
      currentSources.length > 1 ? 'Back to attachment sources' : 'Back to attachment tray',
    );
    titleIcon.name = src.icon && hasIcon(src.icon) ? src.icon : 'file';
    titleText.textContent = src.label;
    searchWrap.hidden = !canBrowse;
    searchInput.placeholder = `Search ${src.label.toLowerCase()}…`;
    pathBar.hidden = true;
    listEl.hidden = !canBrowse;
    listEl.setAttribute('aria-label', src.label);
    footerEl.hidden = !canUpload;
    fileInput.accept = src.accept ?? '';
    ensureOpenShell();

    if (canBrowse) {
      void loadSourceItems(src, '', '');
      if (focusPrimary && !isOfflineNow()) {
        queueMicrotask(() => {
          if (isOpen && activeSourceKey === src.key) searchInput.focus({ preventScroll: true });
        });
      } else if (focusPrimary && canUpload) {
        queueMicrotask(() => {
          if (isOpen && activeSourceKey === src.key) uploadBtn.focus({ preventScroll: true });
        });
      }
    } else if (canUpload) {
      listEl.replaceChildren();
      if (focusPrimary) {
        queueMicrotask(() => {
          if (isOpen && activeSourceKey === src.key) uploadBtn.focus({ preventScroll: true });
        });
      }
    }
  };

  const openSourcesEntry = (): void => {
    if (!shouldShowAttachmentSourcesAction(currentSources)) return;
    const off = isOfflineNow();
    if (currentSources.every((s) => isSourceOfflineDisabled(s, off))) {
      showError(makeOfflineAttachmentError());
      return;
    }
    if (currentSources.length === 1) {
      openSource(currentSources[0]!, true, true);
    } else {
      renderSourceMenu(true);
    }
  };

  const open = (): void => {
    if (currentSources.length === 0) return;
    box.closeModal();
    openTray(true);
  };

  let filePickerInflight = false;
  let preferFileInputFallback = false;

  const stageDirectFiles = (files: readonly File[], originKey: string): void => {
    if (files.length === 0 || rootSignal.aborted) return;
    close(false);
    const staged = opts.onStageFiles(files, originKey);
    if (staged > 0) opts.onAfterAttach();
  };

  const handleDirectDeviceFiles = (input: HTMLInputElement): void => {
    const files = input.files ? Array.from(input.files) : [];
    input.value = '';
    stageDirectFiles(files, opts.getOriginKey());
  };

  const surfacePickerError = (err: unknown): void => {
    if (isOpen) {
      showError(err);
      return;
    }
    const msg = err instanceof Error && err.message.trim()
      ? err.message.trim()
      : String(err || 'Could not open file picker.');
    toast({ title: msg, tone: 'warn', durationMs: 4000, document: doc });
  };

  const launchDeviceFilePicker = (
    accept: string,
    onPicked: (files: readonly File[], originKey: string) => void,
  ): void => {
    if (filePickerInflight || rootSignal.aborted) return;
    clearError();
    const originKey = opts.getOriginKey();
    filePickerInflight = true;
    void openDeviceFilePicker({
      view: doc.defaultView,
      fallbackInput: fileInput,
      accept,
      multiple: true,
      preferFallback: preferFileInputFallback,
      signal: rootSignal,
    })
      .then((res) => {
        if (rootSignal.aborted) return;
        if (res.kind === 'fallback') {
          if (res.reason === 'blocked') {
            preferFileInputFallback = true;
            if (res.activationExpired) {
              surfacePickerError(new AttachmentSourceError(
                'Direct file picker is blocked by browser policy. Tap again to open the standard file chooser.',
                { code: 'unavailable', reason: 'activation_expired' },
              ));
            }
          }
          return;
        }
        if (res.kind === 'picked') {
          if (res.files.length > 0) onPicked(res.files, originKey);
          if (res.errors.length > 0) {
            toast({
              title: res.errors.length === 1 ? res.errors[0]! : `${res.errors.length} files could not be read`,
              ...(res.errors.length > 1 ? { description: res.errors.join(' ') } : {}),
              tone: 'warn',
              durationMs: 4000,
              document: doc,
            });
          }
        }
      })
      .catch((err: unknown) => {
        if (rootSignal.aborted || isAbortError(err)) return;
        surfacePickerError(err);
      })
      .finally(() => {
        filePickerInflight = false;
      });
  };

  attachBtn.addEventListener('pointerenter', () => {
    if (!isOpen) prefetchRecents();
  }, { passive: true, signal: rootSignal });

  attachBtn.addEventListener('pointerdown', (ev) => {
    if (ev.button !== 0 && ev.pointerType === 'mouse') return;
    if (attachBtn.hidden || isOpen || !canPrefetchNow()) return;
    lastPointerDownFetchMs = Date.now();
    hydrateFromPeek();
    warmLeadingThumbnails();
    refreshRecents(0, { warmThumbs: true });
  }, { passive: true, signal: rootSignal });

  attachBtn.addEventListener('focus', () => {
    if (!isOpen) prefetchRecents();
  }, { signal: rootSignal });

  attachBtn.addEventListener('click', () => {
    if (isOpen) close(true);
    else open();
  }, { signal: rootSignal });

  attachBtn.addEventListener('keydown', (ev) => {
    if (ev.key === 'ArrowUp' && !isOpen && currentSources.length > 0) {
      ev.preventDefault();
      open();
    }
  }, { signal: rootSignal });

  sourcesAction.btn.addEventListener('click', () => openSourcesEntry(), { signal: rootSignal });

  fileAction.btn.addEventListener('click', () => {
    launchDeviceFilePicker('', stageDirectFiles);
  }, { signal: rootSignal });

  cameraAction.btn.addEventListener('click', () => {
    syncCaptureAttributes();
    cameraInput.value = '';
    cameraInput.click();
  }, { signal: rootSignal });

  videoAction.btn.addEventListener('click', () => {
    syncCaptureAttributes();
    videoInput.value = '';
    videoInput.click();
  }, { signal: rootSignal });

  cameraInput.addEventListener('change', () => handleDirectDeviceFiles(cameraInput), { signal: rootSignal });
  videoInput.addEventListener('change', () => handleDirectDeviceFiles(videoInput), { signal: rootSignal });
  for (const input of [fileInput, cameraInput, videoInput]) {
    input.addEventListener('cancel', () => {
      input.value = '';
    }, { signal: rootSignal });
  }

  backBtn.addEventListener('click', () => {
    if (activeView === 'source' && currentSources.length > 1) {
      renderSourceMenu(true);
    } else {
      openTray(true);
    }
  }, { signal: rootSignal });

  closeBtn.addEventListener('click', () => close(true), { signal: rootSignal });

  upBtn.addEventListener('click', () => {
    const src = findSource(activeSourceKey);
    if (!src || parentPath === null) return;
    currentQuery = '';
    searchInput.value = '';
    void loadSourceItems(src, parentPath, '');
  }, { signal: rootSignal });

  const handleSourceUploadFiles = (
    src: OmniboxAttachmentSource,
    files: readonly File[],
    originKey: string,
  ): void => {
    if (files.length === 0 || busy || rootSignal.aborted) return;
    void (async () => {
      clearError();
      const ac = new AbortController();
      actionAc = ac;
      setBusy(true);
      const errors: string[] = [];
      let lastErr: unknown = null;
      let attachedAny = false;
      try {
        const remaining = Math.max(0, MAX_DRAFT_ATTACHMENTS - opts.getAttachmentCount(originKey));
        const allowed = files.slice(0, remaining);
        if (files.length > remaining) {
          const capErr = new AttachmentSourceError(
            `Maximum of ${MAX_DRAFT_ATTACHMENTS} attachments per message.`,
            { status: 400, code: 'invalid_request', reason: 'max_attachments' },
          );
          lastErr = capErr;
          errors.push(capErr.message);
        }
        const results = await Promise.allSettled(
          allowed.map((file) =>
            sourceUploadLimiter.run(() => uploadViaSource(src, file, originKey, ac.signal), ac.signal),
          ),
        );
        if (rootSignal.aborted || ac.signal.aborted) return;
        for (const res of results) {
          if (res.status === 'fulfilled') {
            opts.onAttach(res.value, originKey);
            attachedAny = true;
          } else {
            lastErr = res.reason;
            errors.push(res.reason instanceof Error ? res.reason.message : String(res.reason));
          }
        }
        if (errors.length > 0) {
          if (errors.length === 1 && lastErr instanceof AttachmentSourceError) {
            surfacePickerError(lastErr);
          } else {
            surfacePickerError(new Error(errors.join(' ')));
          }
        } else if (attachedAny) {
          close(false);
          opts.onAfterAttach();
        }
      } finally {
        if (actionAc === ac) {
          actionAc = null;
          setBusy(false);
        }
      }
    })();
  };

  uploadBtn.addEventListener('click', () => {
    const src = findSource(activeSourceKey);
    if (!src || !sourceSupportsUpload(src) || busy) return;
    const sourceKey = src.key;
    launchDeviceFilePicker(src.accept ?? '', (files, originKey) => {
      const live = findSource(sourceKey);
      if (!live || !sourceSupportsUpload(live)) {
        surfacePickerError(new AttachmentSourceError(
          `Attachment source '${src.label}' is no longer available.`,
          { code: 'unavailable', reason: 'source_disabled' },
        ));
        return;
      }
      handleSourceUploadFiles(live, files, originKey);
    });
  }, { signal: rootSignal });

  fileInput.addEventListener('change', () => {
    const src = activeView === 'source' ? findSource(activeSourceKey) : undefined;
    if (!src) {
      handleDirectDeviceFiles(fileInput);
      return;
    }
    const files = fileInput.files ? Array.from(fileInput.files) : [];
    fileInput.value = '';
    handleSourceUploadFiles(src, files, opts.getOriginKey());
  }, { signal: rootSignal });

  searchInput.addEventListener('input', () => {
    const src = findSource(activeSourceKey);
    if (!src || !sourceSupportsBrowse(src)) return;
    currentQuery = searchInput.value;
    if (debounceTimer !== undefined) clearTimeout(debounceTimer);
    const nextQ = currentQuery;
    const basePath = nextQ.trim().length > 0 ? '' : currentPath;
    debounceTimer = setTimeout(() => {
      debounceTimer = undefined;
      const live = findSource(src.key);
      if (live && isOpen && activeSourceKey === live.key) {
        void loadSourceItems(live, basePath, nextQ);
      }
    }, ATTACHMENT_SEARCH_DEBOUNCE_MS);
  }, { signal: rootSignal });

  pickerEl.addEventListener('keydown', (ev) => {
    if (ev.key === 'Escape') {
      if (isEsc(ev) && isTopEsc(pickerEl)) {
        ev.preventDefault();
        ev.stopPropagation();
        close(true);
      }
      return;
    }
    if (activeView === 'tray') return;
    const focusRow = (row: HTMLButtonElement | undefined): void => {
      if (!row) return;
      row.focus({ preventScroll: true });
      row.scrollIntoView?.({ block: 'nearest' });
    };
    const rows = getRows();
    const activeEl = doc.activeElement;
    if (activeEl === searchInput) {
      if (ev.key === 'ArrowDown' && rows.length > 0) {
        ev.preventDefault();
        focusRow(rows[0]);
      } else if (ev.key === 'ArrowUp' && rows.length > 0) {
        ev.preventDefault();
        focusRow(rows[rows.length - 1]);
      } else if (ev.key === 'Enter') {
        ev.preventDefault();
        const src = findSource(activeSourceKey);
        if (debounceTimer !== undefined && src) {
          const basePath = searchInput.value.trim().length > 0 ? '' : currentPath;
          void loadSourceItems(src, basePath, searchInput.value);
        } else if (rows.length > 0) {
          rows[0]!.click();
        }
      }
      return;
    }
    const idx = rows.indexOf(activeEl as HTMLButtonElement);
    if (idx < 0) return;
    if (ev.key === 'ArrowDown') {
      ev.preventDefault();
      focusRow(rows[(idx + 1) % rows.length]);
    } else if (ev.key === 'ArrowUp') {
      ev.preventDefault();
      if (idx === 0 && !searchWrap.hidden) {
        searchInput.focus({ preventScroll: true });
      } else {
        focusRow(rows[(idx - 1 + rows.length) % rows.length]);
      }
    } else if (ev.key === 'Home') {
      ev.preventDefault();
      focusRow(rows[0]);
    } else if (ev.key === 'End') {
      ev.preventDefault();
      focusRow(rows[rows.length - 1]);
    } else if (ev.key === 'ArrowLeft' || ev.key === 'Backspace') {
      const src = findSource(activeSourceKey);
      if (src && parentPath !== null && currentQuery.trim().length === 0) {
        ev.preventDefault();
        void loadSourceItems(src, parentPath, '');
      } else if (src && currentSources.length > 1) {
        ev.preventDefault();
        renderSourceMenu(true);
      } else {
        ev.preventDefault();
        openTray(true);
      }
    }
  }, { signal: rootSignal });

  doc.addEventListener('pointerdown', (ev) => {
    if (!isOpen) return;
    const t = ev.target as Node | null;
    if (t && (pickerEl.contains(t) || attachBtn.contains(t))) return;
    if (t instanceof Element && t.closest('[data-imp-preserve-overlays]')) return;
    close(false);
  }, { capture: true, signal: rootSignal });

  const win = doc.defaultView;
  win?.addEventListener('resize', () => {
    if (isOpen) {
      syncCaptureAttributes();
      syncFloat();
    }
  }, { passive: true, signal: rootSignal });

  let lastView = opts.view.peek();
  const stopViewEffect = effect(() => {
    const nextView = opts.view.value;
    if (nextView !== lastView) {
      lastView = nextView;
      untrack(() => close(false));
    }
  });

  let lastOffline = isOfflineNow();
  const stopEffect = effect(() => {
    const next = sourcesSig.value;
    const off = opts.offline?.value === true;
    const offChanged = off !== lastOffline;
    lastOffline = off;
    currentSources = next;
    const hasAny = next.length > 0;
    attachBtn.hidden = !hasAny;
    // Keep the paperclip enabled offline so local File/Camera/Video staging and cached recents stay usable.
    attachBtn.disabled = false;
    if (hasAny) {
      const label = next.length === 1 ? `Attach ${next[0]!.label.toLowerCase()}` : 'Attach';
      attachBtn.setAttribute('aria-label', label);
      attachBtn.title = label;
    }
    if (offChanged) {
      if (!off) {
        for (const node of tileNodes.values()) {
          if (node.previewState === 'failed') node.previewState = 'idle';
        }
      } else {
        for (const node of tileNodes.values()) {
          if (node.previewState === 'loading' && node.previewPrefetch) releaseTilePreview(node);
        }
      }
    }
    if (!isOpen) {
      if (!hasAny) untrack(() => releaseAllTilePreviews());
      return;
    }
    untrack(() => {
      if (!hasAny) {
        close(false);
        releaseAllTilePreviews();
        return;
      }
      if (activeView === 'tray') {
        syncSourcesActionBtn();
        renderRecentTiles(true);
        if (offChanged) refreshRecents(0);
        return;
      }
      const hadFocus = pickerEl.contains(doc.activeElement);
      const returnToTray = !shouldShowAttachmentSourcesAction(next)
        || next.every((s) => isSourceOfflineDisabled(s, off));
      if (activeSourceKey !== null) {
        const stillThere = next.find((s) => s.key === activeSourceKey);
        if (stillThere && !isSourceOfflineDisabled(stillThere, off)) {
          backBtn.hidden = false;
          backBtn.setAttribute(
            'aria-label',
            next.length > 1 ? 'Back to attachment sources' : 'Back to attachment tray',
          );
          titleIcon.name = stillThere.icon && hasIcon(stillThere.icon) ? stillThere.icon : 'file';
          titleText.textContent = stillThere.label;
          footerEl.hidden = !sourceSupportsUpload(stillThere);
          if (offChanged && sourceSupportsBrowse(stillThere)) {
            void loadSourceItems(stillThere, currentPath, currentQuery);
          }
          syncFloat();
        } else if (returnToTray) {
          openTray(hadFocus);
        } else if (next.length === 1) {
          openSource(next[0]!, false, false);
        } else {
          renderSourceMenu(false);
        }
      } else if (returnToTray) {
        openTray(hadFocus);
      } else if (next.length === 1) {
        openSource(next[0]!, false, false);
      } else {
        renderSourceMenu(false);
      }
    });
  });

  rootSignal.addEventListener('abort', () => {
    stopViewEffect();
    stopEffect();
    recentRefreshAc?.abort();
    recentRefreshAc = null;
    tileObserver?.disconnect();
    close(false);
    finalizeClose();
    releaseAllTilePreviews();
    tileNodes.clear();
    attachBtn.remove();
    pickerEl.remove();
    fileInput.remove();
    cameraInput.remove();
    videoInput.remove();
  }, { once: true });

  return {
    close,
    syncSelected,
    noteRecent,
    pruneRecent,
    prefetchRecents,
    releaseWarmPreviews,
    resetRecents,
  };
}

/** Attribute applied briefly to the on-page element revealed by a page-search jump. */
export const PAGE_SEARCH_HIGHLIGHT_ATTR = 'data-imp-search-highlight' as const;

const PAGE_SEARCH_HIGHLIGHT_MS = 2200;
const PAGE_SEARCH_MAX_INDEX_ITEMS = 500;
const PAGE_SEARCH_EXCLUDED_TAGS = new Set([
  'DIALOG', 'IMP-DIALOG', 'IMP-DRAWER', 'IMP-SHEET', 'IMP-POPOVER', 'IMP-MENU', 'IMP-TOOLTIP',
  'IMP-FILTER-BOX', 'IMP-OMNIBOX', 'IMP-COMPOSER', 'IMP-STATE-CARD', 'IMP-SKELETON',
  'TEMPLATE', 'SCRIPT', 'STYLE', 'NOSCRIPT',
]);
const PAGE_SEARCH_SKIP_TEXT_TAGS = new Set([
  ...PAGE_SEARCH_EXCLUDED_TAGS, 'IMP-ICON', 'SVG', 'FORM', 'INPUT', 'TEXTAREA', 'SELECT', 'IMP-INPUT', 'IMP-TEXTAREA',
]);
const PAGE_SEARCH_BLOCK_TAGS = new Set([
  'DIV', 'P', 'LI', 'UL', 'OL', 'H1', 'H2', 'H3', 'H4', 'H5', 'H6',
  'TD', 'TH', 'TR', 'SECTION', 'ARTICLE', 'HEADER', 'FOOTER', 'BLOCKQUOTE', 'PRE', 'BR',
  'DT', 'DD', 'SUMMARY', 'BUTTON', 'IMP-BUTTON',
]);
const PAGE_SEARCH_DATA_ID_RE = /^data-(?:id|key|state|.*-id)$/;
const PAGE_SEARCH_SCROLL_PAD_PX = 12;
const PAGE_SEARCH_MAX_SCROLL_SETTLES = 4;
const PAGE_SEARCH_SCROLL_IDLE_MS = 160;
const PAGE_SEARCH_SCROLLEND_FALLBACK_MS = 400;
const PAGE_SEARCH_USER_SCROLL_KEYS = new Set([
  'ArrowUp', 'ArrowDown', 'PageUp', 'PageDown', 'Home', 'End', ' ',
]);

const activeHighlights = new WeakMap<Document, { readonly el: HTMLElement; timer: ReturnType<typeof setTimeout> | null }>();
const activeReveals = new WeakMap<Document, AbortController>();

const cssEsc = (raw: string): string =>
  typeof CSS !== 'undefined' && typeof CSS.escape === 'function'
    ? CSS.escape(raw)
    : raw.replace(/["\\]/g, '\\$&');

const collapseWs = (raw: string): string => raw.replace(/\s+/g, ' ').trim();

const truncateText = (raw: string, max: number): string =>
  raw.length <= max ? raw : `${raw.slice(0, Math.max(1, max - 1)).trimEnd()}\u2026`;

const isObjRecord = (v: unknown): v is Record<string, unknown> =>
  typeof v === 'object' && v !== null && !Array.isArray(v);

const readStr = (rec: Record<string, unknown>, key: string): string => {
  const v = rec[key];
  return typeof v === 'string' ? v.trim() : '';
};

const isElementNode = (n: Node | null | undefined): n is Element =>
  Boolean(n && n.nodeType === 1);

const isDisabledEl = (el: Element): boolean =>
  Boolean((el as HTMLButtonElement).disabled || el.hasAttribute('disabled') || el.getAttribute('aria-disabled') === 'true');

const matchesSecret = (el: Element): boolean =>
  typeof el.matches === 'function' ? el.matches(SECRET_REGION_SELECTOR) : false;

function findCollapsedDisclosureToggle(panel: Element, scope: ParentNode | null): HTMLElement | null {
  const id = panel.id?.trim();
  if (!id || !scope || typeof scope.querySelector !== 'function') return null;
  const btn = scope.querySelector<HTMLElement>(`[aria-controls="${cssEsc(id)}"][aria-expanded="false"]`);
  return btn && !isDisabledEl(btn) ? btn : null;
}

function isCollapsedDisclosurePanel(el: Element, scope: ParentNode | null): boolean {
  const parent = el.parentElement;
  if (parent && parent.tagName === 'IMP-SECTION' && el.getAttribute('data-part') === 'panel' && !isDisabledEl(parent)) {
    return true;
  }
  return findCollapsedDisclosureToggle(el, scope) !== null;
}

function isExcludedFromPageSearch(el: Element, root: Element): boolean {
  for (let cur: Element | null = el; cur && cur !== root; cur = cur.parentElement) {
    if (PAGE_SEARCH_EXCLUDED_TAGS.has(cur.tagName)) return true;
    if (cur.hasAttribute('popover') || cur.getAttribute('aria-hidden') === 'true') return true;
    if (matchesSecret(cur)) return true;
    if ((cur as HTMLElement).hidden || cur.hasAttribute('hidden')) {
      if (!isCollapsedDisclosurePanel(cur, root)) return true;
    }
  }
  return false;
}

function isClosedDisclosureEl(el: Element): boolean {
  if (el.tagName === 'DETAILS') return !(el as HTMLDetailsElement).open && !el.hasAttribute('open');
  if (el.tagName === 'IMP-SECTION') {
    return !isDisabledEl(el) && !(el as HTMLElement & { open?: boolean }).open && !el.hasAttribute('open');
  }
  return Boolean((el as HTMLElement).hidden || el.hasAttribute('hidden'));
}

function openDisclosureEl(el: Element, scope: ParentNode | null): boolean {
  if (!isClosedDisclosureEl(el)) return false;
  if (el.tagName === 'DETAILS') {
    (el as HTMLDetailsElement).open = true;
    if (!el.hasAttribute('open')) el.setAttribute('open', '');
    return true;
  }
  if (el.tagName === 'IMP-SECTION') {
    const sec = el as HTMLElement & { open?: boolean; toggle?: (force?: boolean) => boolean };
    if (typeof sec.toggle === 'function') sec.toggle(true);
    else {
      sec.open = true;
      if (!sec.hasAttribute('open')) sec.setAttribute('open', '');
    }
    return true;
  }
  const toggle = findCollapsedDisclosureToggle(el, scope);
  if (!toggle) return false;
  toggle.click();
  return true;
}

/** Expands collapsed `<details>`, `<imp-section>`, and `aria-controls` disclosures enclosing `target` (outer-to-inner). */
export function expandAncestorDisclosures(target: Element, boundary?: Element | null): boolean {
  const chain: Element[] = [];
  for (let cur = target.parentElement; cur && cur !== boundary; cur = cur.parentElement) {
    chain.push(cur);
  }
  const scope: ParentNode | null = boundary ?? target.ownerDocument;
  let expanded = false;
  for (let i = chain.length - 1; i >= 0; i--) {
    if (openDisclosureEl(chain[i]!, scope)) expanded = true;
  }
  return expanded;
}

function expandMatchingChildDisclosures(target: Element, query: string | undefined): boolean {
  const tokens = query?.trim().toLowerCase().split(/\s+/).filter(Boolean) ?? [];
  if (tokens.length === 0 || typeof target.querySelectorAll !== 'function') return false;
  let expanded = false;
  for (const el of Array.from(target.querySelectorAll<HTMLElement>('details, imp-section, [hidden][id]'))) {
    if (!isClosedDisclosureEl(el)) continue;
    if (matchesSecret(el) || el.closest?.(SECRET_REGION_SELECTOR) || el.querySelector?.(SECRET_REGION_SELECTOR)) continue;
    const text = (el.textContent ?? '').toLowerCase();
    if (!tokens.some((tok) => text.includes(tok))) continue;
    if (openDisclosureEl(el, target)) expanded = true;
  }
  return expanded;
}

/** Options for {@link revealPageSearchTarget}. */
export interface RevealPageSearchTargetOptions {
  readonly boundary?: Element | null;
  readonly focusTarget?: HTMLElement | null;
  readonly fallbackFocus?: HTMLElement | null;
  readonly label?: string;
  readonly query?: string;
  readonly highlightMs?: number;
  readonly signal?: AbortSignal;
}

function findScrollAncestor(target: HTMLElement, boundary?: Element | null): HTMLElement | null {
  const win = target.ownerDocument?.defaultView;
  for (let cur = target.parentElement; cur; cur = cur.parentElement) {
    if (cur.scrollHeight > cur.clientHeight + 1 && cur.clientHeight > 0) {
      const oy = win?.getComputedStyle?.(cur)?.overflowY ?? '';
      if (oy === 'auto' || oy === 'scroll' || oy === 'overlay') return cur;
    }
    if (boundary && cur === boundary) break;
  }
  return null;
}

interface ScrollClearanceResult {
  readonly sc: HTMLElement | null;
  readonly moved: boolean;
  readonly nextTop: number | null;
}

function scrollTargetWithClearance(
  target: HTMLElement,
  boundary: Element | null | undefined,
  behavior: ScrollBehavior,
  onlyIfClipped = false,
  skipIfTargetTop: number | null = null,
): ScrollClearanceResult {
  const doc = target.ownerDocument;
  const win = doc?.defaultView;
  const sc = findScrollAncestor(target, boundary);
  if (!sc || typeof sc.getBoundingClientRect !== 'function' || typeof target.getBoundingClientRect !== 'function') {
    if (!onlyIfClipped) target.scrollIntoView?.({ block: 'center', behavior });
    return { sc: null, moved: false, nextTop: null };
  }
  const safe = resolveSafeWorkRect(target);
  const scRect = sc.getBoundingClientRect();
  let topEdge = Math.max(scRect.top, safe.height > 0 ? safe.top : 0);
  const botEdge = Math.min(scRect.bottom, safe.height > 0 ? safe.bottom : (win?.innerHeight ?? scRect.bottom));
  for (const child of Array.from(sc.children)) {
    const ch = child as HTMLElement;
    if (ch.hidden || ch.contains(target)) continue;
    const cs = win?.getComputedStyle?.(ch);
    if (cs?.position !== 'sticky') continue;
    const topPx = Number.parseFloat(cs.top);
    if (Number.isFinite(topPx) && topPx <= 16) {
      const hr = ch.getBoundingClientRect();
      if (hr.height > 0) topEdge = Math.max(topEdge, scRect.top + Math.max(0, topPx) + hr.height);
    }
  }
  const visTop = topEdge + PAGE_SEARCH_SCROLL_PAD_PX;
  const visBot = botEdge - PAGE_SEARCH_SCROLL_PAD_PX;
  const tr = target.getBoundingClientRect();
  if (onlyIfClipped && tr.top >= visTop - 1 && (tr.bottom <= visBot + 1 || tr.height >= visBot - visTop)) {
    return { sc, moved: false, nextTop: null };
  }
  const avail = Math.max(0, visBot - visTop);
  const desiredTop = tr.height >= avail ? visTop : visTop + Math.min(48, (avail - tr.height) * 0.35);
  const maxScroll = Math.max(0, sc.scrollHeight - sc.clientHeight);
  const nextTop = Math.max(0, Math.min(maxScroll, sc.scrollTop + (tr.top - desiredTop)));
  if (skipIfTargetTop !== null && Math.abs(nextTop - skipIfTargetTop) <= 1) {
    return { sc, moved: false, nextTop: skipIfTargetTop };
  }
  if (Math.abs(nextTop - sc.scrollTop) > 1) {
    if (typeof sc.scrollTo === 'function') sc.scrollTo({ top: nextTop, behavior });
    else sc.scrollTop = nextTop;
    return { sc, moved: true, nextTop };
  }
  return { sc, moved: false, nextTop: null };
}

function clearDocumentHighlight(doc: Document, onlyEl?: HTMLElement): void {
  const prev = activeHighlights.get(doc);
  if (!prev || (onlyEl && prev.el !== onlyEl)) return;
  if (prev.timer !== null) clearTimeout(prev.timer);
  prev.el.removeAttribute(PAGE_SEARCH_HIGHLIGHT_ATTR);
  activeHighlights.delete(doc);
}

/** Auto-expands enclosing disclosures, scrolls with chrome/sticky clearance, focuses, and highlights `target`. */
export function revealPageSearchTarget(
  target: HTMLElement | null | undefined,
  opts: RevealPageSearchTargetOptions = {},
): boolean {
  if (!target || !target.isConnected) {
    if (opts.fallbackFocus?.isConnected) opts.fallbackFocus.focus({ preventScroll: true });
    return false;
  }
  const doc = target.ownerDocument;
  const win = doc?.defaultView;
  if (doc) activeReveals.get(doc)?.abort();
  const expandedAnc = expandAncestorDisclosures(target, opts.boundary);
  const expandedChild = expandMatchingChildDisclosures(target, opts.query);
  const expanded = expandedAnc || expandedChild;

  const highlightMs = opts.highlightMs ?? PAGE_SEARCH_HIGHLIGHT_MS;
  const armHighlight = (): void => {
    if (!doc || opts.signal?.aborted) return;
    const prev = activeHighlights.get(doc);
    if (prev && prev.el === target) {
      if (prev.timer !== null) clearTimeout(prev.timer);
      if (!target.hasAttribute(PAGE_SEARCH_HIGHLIGHT_ATTR)) target.setAttribute(PAGE_SEARCH_HIGHLIGHT_ATTR, '');
      prev.timer = highlightMs > 0 ? setTimeout(() => clearDocumentHighlight(doc, target), highlightMs) : null;
      return;
    }
    clearDocumentHighlight(doc);
    target.setAttribute(PAGE_SEARCH_HIGHLIGHT_ATTR, '');
    activeHighlights.set(doc, {
      el: target,
      timer: highlightMs > 0 ? setTimeout(() => clearDocumentHighlight(doc, target), highlightMs) : null,
    });
  };
  if (doc) {
    armHighlight();
    opts.signal?.addEventListener('abort', () => clearDocumentHighlight(doc, target), { once: true });
  }

  // Focus before measuring so any `content-visibility: auto` ancestor becomes relevant immediately.
  const pref = opts.focusTarget;
  const skipEdit = shouldSuppressAutoFocus(win);
  let focusEl: HTMLElement = target;
  if (pref && pref.isConnected && !isDisabledEl(pref) && !(skipEdit && isEditableElement(pref))) {
    focusEl = pref;
  } else if (!target.hasAttribute('tabindex') && target.tabIndex < 0) {
    target.setAttribute('tabindex', '-1');
    target.addEventListener('blur', () => {
      if (target.getAttribute('tabindex') === '-1') target.removeAttribute('tabindex');
    }, { once: true });
  }
  focusEl.focus({ preventScroll: true });

  const reduced = tierDurationMs('fast', doc?.documentElement) === 0;
  const behavior: ScrollBehavior = reduced ? 'auto' : 'smooth';
  const initial = scrollTargetWithClearance(target, opts.boundary, behavior);
  const hasRaf = Boolean(win && typeof win.requestAnimationFrame === 'function');
  const sectionSettleMs = expanded && target.closest?.('imp-section')
    ? tierDurationMs('normal', doc?.documentElement)
    : 0;
  const needsSmoothWatch = behavior === 'smooth' && initial.moved && initial.sc !== null;
  const needsAutoSettle = behavior === 'auto' && initial.moved && initial.sc !== null && hasRaf;
  const needsExpandRaf = expanded && hasRaf;
  const needsSectionTimer = sectionSettleMs > 0;

  if (!opts.signal?.aborted && (needsSmoothWatch || needsAutoSettle || needsExpandRaf || needsSectionTimer)) {
    const revealAc = new AbortController();
    const scrollAc = new AbortController();
    if (doc) activeReveals.set(doc, revealAc);
    const onOuterAbort = (): void => revealAc.abort();
    opts.signal?.addEventListener('abort', onOuterAbort, { once: true });
    let idleTimer: ReturnType<typeof setTimeout> | null = null;
    let sectionTimer: ReturnType<typeof setTimeout> | null = null;
    let rafId = 0;
    let expandRafId = 0;
    let pendingScroll = false;
    let pendingExpand = false;
    let pendingSection = false;
    let settles = 0;
    let watchingSc: HTMLElement | null = null;
    let watchedScrollHeight = initial.sc?.scrollHeight ?? 0;

    const clearIdle = (): void => {
      if (idleTimer !== null) { clearTimeout(idleTimer); idleTimer = null; }
    };
    const cancelSettleRaf = (): void => {
      if (rafId && typeof win?.cancelAnimationFrame === 'function') win.cancelAnimationFrame(rafId);
      rafId = 0;
    };
    revealAc.signal.addEventListener('abort', () => {
      clearIdle();
      cancelSettleRaf();
      if (expandRafId && typeof win?.cancelAnimationFrame === 'function') win.cancelAnimationFrame(expandRafId);
      expandRafId = 0;
      if (sectionTimer !== null) { clearTimeout(sectionTimer); sectionTimer = null; }
      scrollAc.abort();
      opts.signal?.removeEventListener('abort', onOuterAbort);
      if (doc && activeReveals.get(doc) === revealAc) activeReveals.delete(doc);
    }, { once: true });

    const maybeFinish = (): void => {
      if (!pendingScroll && !pendingExpand && !pendingSection) revealAc.abort();
    };
    const finishScroll = (): void => {
      pendingScroll = false;
      clearIdle();
      cancelSettleRaf();
      scrollAc.abort();
      maybeFinish();
    };
    const bindUserCancel = (sc: HTMLElement): void => {
      if (watchingSc === sc || typeof sc.addEventListener !== 'function') return;
      watchingSc = sc;
      const cancel = (): void => revealAc.abort();
      const passive = { passive: true, signal: revealAc.signal } as const;
      sc.addEventListener('wheel', cancel, passive);
      sc.addEventListener('touchstart', cancel, passive);
      sc.addEventListener('pointerdown', cancel, passive);
      sc.addEventListener('keydown', (ev: KeyboardEvent) => {
        if (PAGE_SEARCH_USER_SCROLL_KEYS.has(ev.key)) cancel();
      }, passive);
    };
    const scheduleAfterPaint = (fn: () => void): void => {
      cancelSettleRaf();
      if (!win || typeof win.requestAnimationFrame !== 'function') return;
      // Wait two frames so `content-visibility: auto` post-lifecycle proximity updates commit layout.
      rafId = win.requestAnimationFrame(() => {
        rafId = 0;
        if (revealAc.signal.aborted) return;
        rafId = win.requestAnimationFrame(() => {
          rafId = 0;
          if (!revealAc.signal.aborted) fn();
        });
      });
    };
    // Re-align once scrolling settles when `content-visibility: auto` siblings shift `scrollHeight` mid-scroll.
    const settleScroll = (): void => {
      clearIdle();
      cancelSettleRaf();
      if (revealAc.signal.aborted || !target.isConnected) { revealAc.abort(); return; }
      if (settles >= PAGE_SEARCH_MAX_SCROLL_SETTLES) { finishScroll(); return; }
      settles++;
      const res = scrollTargetWithClearance(target, opts.boundary, 'auto', true);
      const nextSh = res.sc?.scrollHeight ?? watchedScrollHeight;
      const heightShifted = Math.abs(nextSh - watchedScrollHeight) > 1;
      watchedScrollHeight = nextSh;
      if (res.moved || heightShifted) {
        if (res.moved) armHighlight();
        if (settles < PAGE_SEARCH_MAX_SCROLL_SETTLES && hasRaf) {
          scrollAc.abort();
          scheduleAfterPaint(settleScroll);
          return;
        }
      }
      armHighlight();
      finishScroll();
    };
    const watchSmoothScroll = (sc: HTMLElement): void => {
      if (pendingScroll || scrollAc.signal.aborted || typeof sc.addEventListener !== 'function') return;
      pendingScroll = true;
      watchedScrollHeight = sc.scrollHeight;
      bindUserCancel(sc);
      const idleMs = 'onscrollend' in sc ? PAGE_SEARCH_SCROLLEND_FALLBACK_MS : PAGE_SEARCH_SCROLL_IDLE_MS;
      const armIdle = (): void => {
        clearIdle();
        idleTimer = setTimeout(settleScroll, idleMs);
      };
      const opt = { passive: true, signal: scrollAc.signal } as const;
      sc.addEventListener('scrollend', settleScroll, opt);
      sc.addEventListener('scroll', armIdle, opt);
      if (hasRaf) armIdle();
    };

    if (initial.sc) bindUserCancel(initial.sc);
    if (needsSmoothWatch && initial.sc) {
      watchSmoothScroll(initial.sc);
    } else if (needsAutoSettle) {
      pendingScroll = true;
      scheduleAfterPaint(settleScroll);
    }
    if (needsExpandRaf && win) {
      pendingExpand = true;
      expandRafId = win.requestAnimationFrame(() => {
        expandRafId = 0;
        pendingExpand = false;
        if (revealAc.signal.aborted || !target.isConnected) { revealAc.abort(); return; }
        const res = scrollTargetWithClearance(
          target,
          opts.boundary,
          behavior,
          true,
          behavior === 'smooth' ? initial.nextTop : null,
        );
        if (res.moved && res.sc) {
          if (behavior === 'smooth') watchSmoothScroll(res.sc);
          else if (!pendingScroll) {
            pendingScroll = true;
            watchedScrollHeight = res.sc.scrollHeight;
            bindUserCancel(res.sc);
            scheduleAfterPaint(settleScroll);
          }
        }
        maybeFinish();
      });
    }
    if (needsSectionTimer) {
      pendingSection = true;
      sectionTimer = setTimeout(() => {
        sectionTimer = null;
        pendingSection = false;
        if (revealAc.signal.aborted || !target.isConnected) { revealAc.abort(); return; }
        if (!pendingScroll) {
          const res = scrollTargetWithClearance(target, opts.boundary, 'auto', true);
          if (res.moved) armHighlight();
        }
        maybeFinish();
      }, sectionSettleMs + 40);
    }
    maybeFinish();
  }

  if (opts.label && doc) announce(`Jumped to ${opts.label}`, 'polite', doc);
  return true;
}

interface ExtractedItemText {
  readonly segments: readonly string[];
  readonly badges: readonly string[];
  readonly selectValues: readonly string[];
}

function extractItemText(
  root: Element,
  opts: { readonly skipEl?: Element | null; readonly skipButtons?: boolean; readonly skipSlots?: boolean } = {},
): ExtractedItemText {
  const segments: string[] = [];
  const badges: string[] = [];
  const selectValues: string[] = [];
  let buf = '';
  const flush = (): void => {
    const clean = collapseWs(buf);
    if (clean) segments.push(clean);
    buf = '';
  };
  const visit = (node: Node): void => {
    if (node.nodeType === 3) {
      buf += node.textContent ?? '';
      return;
    }
    if (!isElementNode(node) || node === opts.skipEl) return;
    if (node !== root) {
      const tag = node.tagName;
      if (PAGE_SEARCH_SKIP_TEXT_TAGS.has(tag)) { flush(); return; }
      if ((node as HTMLElement).hidden || node.hasAttribute('hidden') || node.hasAttribute('popover')) return;
      if (node.getAttribute('aria-hidden') === 'true' || matchesSecret(node)) return;
      if (opts.skipSlots) {
        const slot = node.getAttribute('data-slot');
        if (slot === 'leading' || slot === 'trailing') return;
      }
      if (opts.skipButtons && (tag === 'BUTTON' || tag === 'IMP-BUTTON')) { flush(); return; }
      if (tag === 'IMP-BADGE') {
        flush();
        const txt = collapseWs(node.textContent ?? '');
        if (txt) badges.push(txt);
        return;
      }
      if (tag === 'IMP-SELECT') {
        flush();
        const rawVal = (node as HTMLElement & { value?: unknown }).value;
        const val = typeof rawVal === 'string' ? rawVal.trim() : (node.getAttribute('value')?.trim() ?? '');
        if (val) {
          selectValues.push(val);
          segments.push(val);
        }
        return;
      }
      const block = PAGE_SEARCH_BLOCK_TAGS.has(tag);
      if (block) flush();
      for (const ch of Array.from(node.childNodes)) visit(ch);
      if (block) flush();
      return;
    }
    for (const ch of Array.from(node.childNodes)) visit(ch);
  };
  visit(root);
  flush();
  return { segments, badges, selectValues };
}

function collectDataIdKeywords(el: Element): { readonly primaryId: string; readonly keywords: string[] } {
  const keywords: string[] = [];
  let primaryId = el.id?.trim() ?? '';
  if (primaryId) keywords.push(primaryId);
  for (const attr of Array.from(el.attributes ?? [])) {
    if (!PAGE_SEARCH_DATA_ID_RE.test(attr.name)) continue;
    const val = attr.value.trim();
    if (!val) continue;
    keywords.push(val);
    if (!primaryId && attr.name !== 'data-state') primaryId = val;
  }
  return { primaryId, keywords };
}

function enclosingSectionLabel(el: Element, root: Element): string {
  for (let cur = el.parentElement; cur && cur !== root; cur = cur.parentElement) {
    if (cur.tagName === 'DETAILS') {
      const sum = cur.querySelector(':scope > summary');
      const txt = collapseWs(sum?.textContent ?? '');
      if (txt) return txt;
    } else if (cur.tagName === 'IMP-SECTION') {
      const txt = cur.getAttribute('title')?.trim() || collapseWs(cur.querySelector('[data-part="title"]')?.textContent ?? '');
      if (txt) return txt;
    } else if (cur.tagName === 'SECTION') {
      const h = cur.querySelector(':scope > h1, :scope > h2, :scope > h3, :scope > h4, :scope > header :is(h1,h2,h3,h4), :scope > div > :is(h1,h2,h3,h4)');
      const txt = collapseWs(h?.textContent ?? '') || cur.getAttribute('aria-label')?.trim() || '';
      if (txt) return txt;
    }
  }
  return '';
}

function resolveVirtualKey(item: unknown, index: number, spec: unknown): string {
  if (typeof spec === 'function') return String((spec as (it: unknown, i: number) => unknown)(item, index));
  if (isObjRecord(item)) {
    const k = (typeof spec === 'string' ? item[spec] : undefined) ?? item['id'] ?? item['key'];
    if (typeof k === 'string' && k) return k;
    if (typeof k === 'number' && Number.isFinite(k)) return String(k);
  }
  return String(index);
}

function uniqueStrings(list: readonly string[]): readonly string[] {
  const out: string[] = [];
  const seen = new Set<string>();
  for (const raw of list) {
    const s = raw.trim();
    if (!s || seen.has(s)) continue;
    seen.add(s);
    out.push(s);
  }
  return out;
}

/** Options for {@link collectPageSearchItems}. */
export interface CollectPageSearchOptions {
  readonly defaultCategory?: string;
  readonly defaultIcon?: string;
  readonly getFallbackFocus?: () => HTMLElement | null;
  readonly getQuery?: () => string;
  readonly signal?: AbortSignal;
}

function buildRowSearchItem(
  rowEl: HTMLElement,
  opts: { readonly id: string; readonly category: string; readonly icon?: string; readonly extraKeywords?: readonly string[]; readonly onSelect: (label: string) => void },
): PageSearchItem | null {
  const rowProps = rowEl as HTMLElement & { title?: string; subtitle?: string };
  const propTitle = rowEl.tagName === 'IMP-ROW' && typeof rowProps.title === 'string' ? collapseWs(rowProps.title) : '';
  const propSub = rowEl.tagName === 'IMP-ROW' && typeof rowProps.subtitle === 'string' ? collapseWs(rowProps.subtitle) : '';
  const text = extractItemText(rowEl, { skipSlots: true, skipButtons: true });
  const label = truncateText(propTitle || text.segments[0] || '', 120);
  if (!label) return null;
  const rest = propTitle
    ? [propSub, ...text.segments.filter((s) => s !== propTitle && s !== propSub)].filter(Boolean)
    : text.segments.slice(1);
  const state = rowEl.getAttribute('data-state')?.trim() ?? '';
  const badge = text.badges[0] || state || undefined;
  const stateLow = state.toLowerCase();
  const showState = Boolean(state)
    && badge?.toLowerCase() !== stateLow
    && !text.badges.some((b) => b.toLowerCase() === stateLow)
    && !rest.some((s) => s.toLowerCase() === stateLow);
  const descParts = [...text.badges.slice(1), ...(showState ? [state] : []), ...rest];
  const description = descParts.length > 0 ? truncateText(descParts.join(' \u00b7 '), 200) : undefined;
  const leadAria = rowEl.querySelector('[data-slot="leading"]')?.getAttribute('aria-label')?.trim() ?? '';
  const { keywords: idKws } = collectDataIdKeywords(rowEl);
  const keywords = uniqueStrings([
    ...idKws,
    ...text.badges,
    ...text.selectValues,
    ...(leadAria ? [leadAria] : []),
    ...rest,
    ...(opts.extraKeywords ?? []),
  ]);
  return {
    id: opts.id,
    label,
    ...(description ? { description } : {}),
    category: opts.category,
    ...(badge ? { badge: truncateText(badge, 24) } : {}),
    ...(opts.icon ? { icon: opts.icon } : {}),
    ...(keywords.length > 0 ? { keywords } : {}),
    onSelect: () => opts.onSelect(label),
  };
}

/**
 * Indexes strictly on-page entries inside an active view `root` (virtualized `<imp-list>`/`<imp-feed>`,
 * semantic `<article>`/`<imp-row>`/`<imp-message>`/`tbody > tr` items including inside collapsed
 * `<details>`/`<imp-section>`/`aria-controls` disclosures, and fallback section headings).
 */
export function collectPageSearchItems(
  root: HTMLElement,
  opts: CollectPageSearchOptions = {},
): readonly PageSearchItem[] {
  const out: PageSearchItem[] = [];
  const usedIds = new Set<string>();
  const allocId = (base: string): string => {
    let id = base;
    let n = 2;
    while (usedIds.has(id)) id = `${base}#${n++}`;
    usedIds.add(id);
    return id;
  };
  const fallbackCat = opts.defaultCategory?.trim() || 'On this page';
  const icon = opts.defaultIcon && hasIcon(opts.defaultIcon) ? opts.defaultIcon : undefined;
  const reveal = (el: HTMLElement | null, label: string, focusTarget?: HTMLElement | null): void => {
    const query = opts.getQuery?.();
    revealPageSearchTarget(el, {
      boundary: root,
      ...(focusTarget ? { focusTarget } : {}),
      fallbackFocus: opts.getFallbackFocus?.() ?? null,
      label,
      ...(query ? { query } : {}),
      ...(opts.signal ? { signal: opts.signal } : {}),
    });
  };

  const virtualHosts: Element[] = [];

  // 1. Virtualized <imp-list> (covers mounted and off-screen items via renderItem + scrollToKey).
  const lists = Array.from(root.querySelectorAll<ImpList<unknown>>('imp-list'));
  for (let li = 0; li < lists.length && out.length < PAGE_SEARCH_MAX_INDEX_ITEMS; li++) {
    const list = lists[li]!;
    if (isExcludedFromPageSearch(list, root)) continue;
    virtualHosts.push(list);
    const items = Array.isArray(list.items) ? list.items : [];
    const category = list.getAttribute('aria-label')?.trim() || enclosingSectionLabel(list, root) || fallbackCat;
    const mounted = new Map<string, HTMLElement>();
    for (const row of Array.from(list.querySelectorAll<HTMLElement>(':scope > [data-key]'))) {
      const k = row.getAttribute('data-key');
      if (k) mounted.set(k, row);
    }
    const jumpToKey = (key: string, label: string): void => {
      expandAncestorDisclosures(list, root);
      list.scrollToKey?.(key, 'center');
      const find = (): HTMLElement | null => list.querySelector<HTMLElement>(`:scope > [data-key="${cssEsc(key)}"]`);
      const hit = find();
      if (hit) reveal(hit, label);
      else queueMicrotask(() => reveal(find(), label));
    };
    for (let i = 0; i < items.length && out.length < PAGE_SEARCH_MAX_INDEX_ITEMS; i++) {
      const raw = items[i];
      const key = resolveVirtualKey(raw, i, list.itemKey);
      const id = allocId(`list:${li}:${key}`);
      let rowEl = mounted.get(key) ?? null;
      if (!rowEl && isObjRecord(raw)) {
        const directLabel = readStr(raw, 'title') || readStr(raw, 'label');
        if (directLabel) {
          const desc = readStr(raw, 'subtitle') || readStr(raw, 'description');
          const badge = readStr(raw, 'trailing') || readStr(raw, 'meta') || readStr(raw, 'badge');
          out.push({
            id,
            label: truncateText(directLabel, 120),
            ...(desc ? { description: truncateText(desc, 200) } : {}),
            category,
            ...(badge ? { badge: truncateText(badge, 24) } : {}),
            ...(icon ? { icon } : {}),
            keywords: [key],
            onSelect: () => jumpToKey(key, directLabel),
          });
          continue;
        }
      }
      if (!rowEl && typeof list.renderItem === 'function') {
        try {
          rowEl = list.renderItem(raw, i, { key, selected: false, active: false, disabled: false });
        } catch {
          rowEl = null;
        }
      }
      if (!rowEl) continue;
      const entry = buildRowSearchItem(rowEl, {
        id,
        category,
        ...(icon ? { icon } : {}),
        extraKeywords: [key],
        onSelect: (label) => jumpToKey(key, label),
      });
      if (entry) out.push(entry);
    }
  }

  // 2. Virtualized <imp-feed> (covers mounted and off-screen entries; newest-first when pinned to bottom).
  const feeds = Array.from(root.querySelectorAll<ImpFeed<unknown>>('imp-feed'));
  for (let fi = 0; fi < feeds.length && out.length < PAGE_SEARCH_MAX_INDEX_ITEMS; fi++) {
    const feed = feeds[fi]!;
    if (isExcludedFromPageSearch(feed, root)) continue;
    virtualHosts.push(feed);
    const items = Array.isArray(feed.items) ? feed.items : [];
    const category = feed.getAttribute('aria-label')?.trim() || enclosingSectionLabel(feed, root) || fallbackCat;
    const reverse = feed.pin !== 'none';
    const jumpToFeedKey = (key: string, label: string): void => {
      expandAncestorDisclosures(feed, root);
      feed.scrollToItem?.(key, { align: 'center', focus: false });
      const find = (): HTMLElement | null => {
        const wrap = feed.querySelector<HTMLElement>(`[data-key="${cssEsc(key)}"]`);
        return wrap?.querySelector<HTMLElement>('article, imp-message') ?? wrap;
      };
      const hit = find();
      if (hit) reveal(hit, label);
      else queueMicrotask(() => reveal(find(), label));
    };
    for (let step = 0; step < items.length && out.length < PAGE_SEARCH_MAX_INDEX_ITEMS; step++) {
      const i = reverse ? items.length - 1 - step : step;
      const raw = items[i];
      const key = resolveVirtualKey(raw, i, feed.itemKey);
      const rec = isObjRecord(raw) ? (isObjRecord(raw['message']) ? raw['message'] : raw) : null;
      if (!rec) continue;
      let body = collapseWs(readStr(rec, 'body') || readStr(rec, 'text') || readStr(rec, 'title') || readStr(rec, 'label'));
      let author = readStr(rec, 'author');
      const kws: string[] = [key];
      if (!body && Array.isArray(rec['messages']) && rec['messages'].length > 0) {
        const parts: string[] = [];
        for (const m of rec['messages'].slice(0, 6)) {
          if (!isObjRecord(m)) continue;
          const mb = collapseWs(readStr(m, 'body') || readStr(m, 'text'));
          if (mb) parts.push(mb);
          if (!author) author = readStr(m, 'author');
        }
        if (parts.length > 0) {
          body = `${rec['messages'].length} updates: ${parts[0]}`;
          kws.push(parts.join(' ').slice(0, 1000));
        }
      }
      const attNames: string[] = [];
      if (Array.isArray(rec['attachments'])) {
        for (const att of rec['attachments']) {
          if (!isObjRecord(att)) continue;
          const name = collapseWs(readStr(att, 'name'));
          if (name) { attNames.push(name); kws.push(name); }
          const mime = readStr(att, 'mime');
          if (mime) kws.push(mime);
          const blobId = readStr(att, 'blobId');
          if (blobId) kws.push(blobId);
        }
      }
      if (!body && attNames.length > 0) body = attNames.join(', ');
      if (!body) continue;
      const label = truncateText(body, 120);
      const rc = typeof rec['replyCount'] === 'number' && rec['replyCount'] > 0
        ? `${rec['replyCount']} ${rec['replyCount'] === 1 ? 'reply' : 'replies'}`
        : '';
      const desc = [author, rc, body.length > 120 ? truncateText(body, 280) : ''].filter(Boolean).join(' \u00b7 ');
      for (const field of ['id', 'shortId', 'author']) {
        const v = readStr(rec, field);
        if (v) kws.push(v);
      }
      for (const arrField of ['tags', 'mentions', 'about', 'cites']) {
        const arr = rec[arrField];
        if (Array.isArray(arr)) {
          for (const v of arr) if (typeof v === 'string' && v.trim()) kws.push(v.trim());
        }
      }
      if (body.length > 120) kws.push(body.slice(0, 1000));
      out.push({
        id: allocId(`feed:${fi}:${key}`),
        label,
        ...(desc ? { description: desc } : {}),
        category,
        ...(author ? { badge: truncateText(author, 24) } : {}),
        ...(icon ? { icon } : {}),
        keywords: uniqueStrings(kws),
        onSelect: () => jumpToFeedKey(key, label),
      });
    }
  }

  // 3. Semantic DOM items (including inside collapsed <details>, <imp-section>, and aria-controls panels).
  const itemSel = 'article, imp-row, imp-message, tbody > tr, [data-search-item]';
  const candidates = Array.from(root.querySelectorAll<HTMLElement>(itemSel));
  const accepted: Element[] = [];
  for (let ci = 0; ci < candidates.length && out.length < PAGE_SEARCH_MAX_INDEX_ITEMS; ci++) {
    const el = candidates[ci]!;
    if (virtualHosts.some((h) => h.contains(el))) continue;
    if (accepted.some((a) => a.contains(el))) continue;
    if (isExcludedFromPageSearch(el, root)) continue;
    const category = enclosingSectionLabel(el, root) || fallbackCat;
    const { primaryId, keywords: idKws } = collectDataIdKeywords(el);
    const id = allocId(`item:${primaryId || ci}`);
    if (el.tagName === 'IMP-ROW') {
      const entry = buildRowSearchItem(el, {
        id,
        category,
        ...(icon ? { icon } : {}),
        onSelect: (label) => reveal(el, label),
      });
      if (entry) { accepted.push(el); out.push(entry); }
      continue;
    }
    let titleEl: HTMLElement | null = null;
    for (const t of Array.from(el.querySelectorAll<HTMLElement>('h1, h2, h3, h4, h5, h6, [data-part="title"], button, [role="button"], a[href]'))) {
      if (t.hidden || t.hasAttribute('hidden') || t.getAttribute('aria-hidden') === 'true') continue;
      if (t.closest('form, imp-badge, imp-button, [popover]') || t.closest(SECRET_REGION_SELECTOR)) continue;
      const hiddenAnc = t.closest('[hidden]');
      if (hiddenAnc && el.contains(hiddenAnc)) continue;
      if (collapseWs(t.textContent ?? '')) { titleEl = t; break; }
    }
    const text = extractItemText(el, { skipEl: titleEl, skipButtons: true });
    const rawTitle = titleEl ? collapseWs(titleEl.textContent ?? '') : (text.segments[0] ?? '');
    const label = truncateText(rawTitle, 120);
    if (!label) continue;
    const rest = titleEl ? text.segments : text.segments.slice(1);
    const badge = text.badges[0];
    const descParts = [...text.badges.slice(1), ...rest];
    const description = descParts.length > 0 ? truncateText(descParts.join(' \u00b7 '), 200) : undefined;
    const keywords = uniqueStrings([...idKws, ...text.badges, ...text.selectValues, ...rest]);
    const focusEl = titleEl && (titleEl.tagName === 'BUTTON' || titleEl.tagName === 'A' || titleEl.tabIndex >= 0) ? titleEl : null;
    accepted.push(el);
    out.push({
      id,
      label,
      ...(description ? { description } : {}),
      category,
      ...(badge ? { badge: truncateText(badge, 24) } : {}),
      ...(icon ? { icon } : {}),
      ...(keywords.length > 0 ? { keywords } : {}),
      onSelect: () => reveal(el, label, focusEl),
    });
  }

  // 4. Section-heading fallback for pages without structured row/card/feed items.
  if (out.length === 0) {
    const heads = Array.from(root.querySelectorAll<HTMLElement>('h1, h2, h3, h4, details > summary, imp-section'));
    for (let hi = 0; hi < heads.length && out.length < PAGE_SEARCH_MAX_INDEX_ITEMS; hi++) {
      const h = heads[hi]!;
      if (virtualHosts.some((vh) => vh.contains(h)) || isExcludedFromPageSearch(h, root)) continue;
      const label = truncateText(
        h.tagName === 'IMP-SECTION' ? (h.getAttribute('title')?.trim() ?? '') : collapseWs(h.textContent ?? ''),
        120,
      );
      if (!label) continue;
      out.push({
        id: allocId(`sec:${h.id || hi}`),
        label,
        category: enclosingSectionLabel(h, root) || fallbackCat,
        ...(icon ? { icon } : {}),
        onSelect: () => reveal(h, label),
      });
    }
  }

  return out;
}

/** Metadata describing the currently active page for {@link createWorkbenchPageSearch}. */
export interface WorkbenchPageSearchMeta {
  readonly view: string;
  readonly label: string;
  readonly placeholder: string;
  readonly icon?: string;
}

/** Selectable page-search scope (e.g. `Thread` and `Chat` on a visible split view). */
export interface WorkbenchPageSearchScope {
  readonly id: string;
  readonly label: string;
  readonly root: HTMLElement | null;
  readonly meta: WorkbenchPageSearchMeta;
  readonly actionId?: string;
  readonly filterBox?: ImpFilterBox | null;
  readonly fallbackFilterLabel?: () => string;
}

/** Request payload passed when opening or toggling docked omnibox `?` page search. */
export interface WorkbenchPageSearchRequest {
  readonly trigger?: HTMLElement | null;
  readonly actionId?: string;
  readonly scopeId?: string;
  readonly filterBox?: ImpFilterBox | null;
  /** Optional explicit subtree (e.g. an open thread pane) overriding `getViewRoot()` for this session. */
  readonly scopeRoot?: HTMLElement | null;
  /** Optional metadata overriding `getViewMeta()` for this session. */
  readonly meta?: WorkbenchPageSearchMeta;
  /** Optional initial query inserted after `?` (defaults to `''`). */
  readonly query?: string;
  /** When true, mirrors `aria-expanded`, `aria-controls`, and existing `aria-pressed` directly on `trigger`. */
  readonly syncTriggerAria?: boolean;
}

/** Options for {@link createWorkbenchPageSearch}. */
export interface WorkbenchPageSearchOptions {
  readonly omnibox: ImpOmnibox;
  readonly shell: HTMLElement;
  /** Optional container receiving the `0px`-when-inactive `[data-part="active-filters"]` strip. */
  readonly filterBarHost?: HTMLElement | null;
  /** Optional sibling inside `filterBarHost` to insert `[data-part="active-filters"]` before (defaults to `omnibox`). */
  readonly filterBarBefore?: Element | null;
  readonly getViewRoot: () => HTMLElement | null;
  readonly getViewMeta: () => WorkbenchPageSearchMeta;
  /** Optional visible scopes for the active route (enables split-view scope chips and multi-scope active-filter pills). */
  readonly getScopes?: () => readonly WorkbenchPageSearchScope[];
  readonly routeKey: ReadonlySignal<string>;
  /** Optional reactive key bumping active-filter pill labels when route filter params or mounted widgets change. */
  readonly filterKey?: ReadonlySignal<string | number>;
  readonly syncVersion?: ReadonlySignal<number | string>;
  readonly signal: AbortSignal;
}

/** Options for {@link WorkbenchPageSearchController.clearFilter}. */
export interface WorkbenchClearFilterOptions {
  readonly restoreFocus?: boolean;
  readonly reason?: FilterBoxClearReason;
}

/** Controller wiring page-scoped search, `#` tags & active-filter pills onto the docked `<imp-omnibox>`. */
export interface WorkbenchPageSearchController {
  readonly provider: OmniboxProvider;
  readonly tagProvider: OmniboxProvider;
  readonly open: ReadonlySignal<boolean>;
  readonly activeActionId: ReadonlySignal<string | null>;
  openFor(req?: WorkbenchPageSearchRequest): void;
  toggle(req?: WorkbenchPageSearchRequest): void;
  close(restoreFocus?: boolean): void;
  refresh(): void;
  hasFilterController(root?: HTMLElement | null): boolean;
  hasActiveFilter(root?: HTMLElement | null): boolean;
  clearFilter(root?: HTMLElement | null, opts?: WorkbenchClearFilterOptions): boolean;
}

/** Options for {@link buildWorkbenchTagItems}. */
export interface WorkbenchTagItemsOptions {
  readonly scopeId: string;
  readonly scopeLabel: string;
  readonly query: string;
  readonly source: PageSearchSource | null;
  readonly filterBox?: ImpFilterBox | null;
  readonly onApplied?: () => void;
  readonly onFallbackSearch?: (tag: string) => void;
}

const WORKBENCH_TAG_EXCLUDE: SearchTagExclude = Object.freeze({
  tags: new Set(['channel', 'plugin_channel']),
  prefixes: Object.freeze(['channel:']),
});

const readScopeQuery = (src: PageSearchSource | null, fb: ImpFilterBox | null): string => {
  const fromSrc = src?.getFilter?.();
  if (typeof fromSrc === 'string') return fromSrc.trim();
  return typeof fb?.value === 'string' ? fb.value.trim() : '';
};

const isFocusableTrigger = (el: HTMLElement | null): el is HTMLElement =>
  Boolean(el && el.isConnected && !el.hidden && !el.closest?.('[hidden]'));

const shortcutPrimaryTag = (sc: FilterBoxShortcut): string => {
  const id = sc.id.trim().toLowerCase();
  if (id.startsWith('status:')) return id.slice('status:'.length);
  if (id.startsWith('scope:')) return id.slice('scope:'.length);
  if (id === 'mentions') return 'mention';
  if (id === 'waiting' && sc.label.toLowerCase().includes('me')) return 'waiting:me';
  return id;
};

const findActiveShortcutForTag = (
  shortcuts: readonly FilterBoxShortcut[],
  tag: string,
): FilterBoxShortcut | null => {
  for (const sc of shortcuts) {
    if (!sc.active || sc.disabled) continue;
    const id = sc.id.trim().toLowerCase();
    if (shortcutPrimaryTag(sc) === tag || (id.startsWith('status:') && id === tag)) return sc;
  }
  return null;
};

const readBareStatusTokens = (rest: string): Set<string> => {
  const out = new Set<string>();
  for (const tok of rest.split(/\s+/)) {
    const low = tok.toLowerCase();
    if (!low.startsWith('status:')) continue;
    const val = low.slice('status:'.length);
    if (val && val !== 'all' && isSearchTagBody(val)) out.add(val);
  }
  return out;
};

const stripBareStatusToken = (rest: string, statusVal: string): string =>
  rest
    .split(/\s+/)
    .filter((tok) => tok.length > 0 && tok.toLowerCase() !== `status:${statusVal}`)
    .join(' ');

/**
 * Projects a view/thread-owned `PageSearchSource` into toggleable `#` omnibox items
 * (active first, then declared facets, then live tags with counts), strictly excluding
 * `channel` / `plugin_channel` / `channel:*` so channels stay exclusively under `>`.
 */
export function buildWorkbenchTagItems(opts: WorkbenchTagItemsOptions): readonly OmniboxItem[] {
  const src = opts.source;
  if (!src) return [];
  const q = opts.query.trim().replace(/^#+/, '').toLowerCase();
  const raw = `#${q}`;
  if (!isLeadingTagQuery(raw)) return [];
  const fb = opts.filterBox ?? null;
  const declared = untrack(() => src.getTags?.()) ?? [];
  const items = untrack(() => src.getItems());
  const activeQuery = untrack(() => readScopeQuery(src, fb));
  const shortcuts: readonly FilterBoxShortcut[] = fb && Array.isArray(fb.shortcuts) ? fb.shortcuts : [];
  const { tags: queryTags, rest } = splitSearchTagTokens(activeQuery);
  const queryTagSet = new Set(queryTags);
  const bareStatuses = readBareStatusTokens(rest);
  const activeTags = new Set<string>(queryTags);
  for (const st of bareStatuses) activeTags.add(st);
  for (const sc of shortcuts) {
    if (!sc.active || sc.disabled) continue;
    const pt = shortcutPrimaryTag(sc);
    if (isSearchTagBody(pt)) activeTags.add(pt);
  }
  const declaredSet = new Set<string>();
  for (const d of declared) {
    const k = d.tag.trim().replace(/^#/, '').toLowerCase();
    if (isSearchTagBody(k)) declaredSet.add(k);
  }
  const parsed = parsePageSearchQuery(raw, raw.length);
  const built = buildPageSearchTagItems(items, parsed, {
    declared,
    activeTags,
    exclude: WORKBENCH_TAG_EXCLUDE,
    preferDeclared: true,
  });
  if (built.length === 0) return [];
  const category = `${opts.scopeLabel} tags`;
  const cap = built.length;
  const applyQuery = (nextQ: string): boolean => {
    if (src.applyFilter) { src.applyFilter(nextQ); return true; }
    if (fb?.setQuery) { fb.setQuery(nextQ); return true; }
    return false;
  };
  return built.map((opt, i): OmniboxItem => {
    const tag = opt.tagToken;
    const statusKey = tag.startsWith('status:') ? tag.slice('status:'.length) : tag;
    const isActive = queryTagSet.has(tag)
      || bareStatuses.has(statusKey)
      || findActiveShortcutForTag(shortcuts, tag) !== null;
    const tier = isActive ? 1000 : declaredSet.has(tag) ? 400 : 0;
    const needsAliasKw = q.length > 0 && !tag.includes(q);
    return {
      id: `tag:${opts.scopeId}:${tag}`,
      label: opt.label,
      description: opt.description,
      category,
      icon: isActive ? 'check' : opt.icon,
      badge: isActive ? `Active \u00b7 ${opt.badge}` : opt.badge,
      ...(needsAliasKw ? { keywords: [tag, q] } : {}),
      door: 'read',
      tagToken: tag,
      ...(isActive ? { tagActive: true } : {}),
      scoreBoost: tier + (cap - i),
      onSelect: () => {
        const curQ = untrack(() => readScopeQuery(src, fb));
        const curSplit = splitSearchTagTokens(curQ);
        const curShortcuts: readonly FilterBoxShortcut[] = fb && Array.isArray(fb.shortcuts) ? fb.shortcuts : [];
        const activeSc = findActiveShortcutForTag(curShortcuts, tag);
        const hasHash = curSplit.tags.includes(tag);
        const hasBare = readBareStatusTokens(curSplit.rest).has(statusKey);
        if (activeSc || hasHash || hasBare) {
          if (activeSc && fb) fb.toggleShortcut(activeSc.id);
          if (hasHash || hasBare) {
            const nextRest = hasBare ? stripBareStatusToken(curSplit.rest, statusKey) : curSplit.rest;
            const base = [...curSplit.tags.map((t) => `#${t}`), nextRest].filter(Boolean).join(' ');
            const nextQ = hasHash ? toggleSearchTagQuery(base, tag) : normalizeApplicableSearchQuery(base);
            applyQuery(nextQ);
          }
          opts.onApplied?.();
          return;
        }
        const nextQ = toggleSearchTagQuery(curQ, tag);
        if (applyQuery(nextQ)) opts.onApplied?.();
        else opts.onFallbackSearch?.(tag);
      },
    };
  });
}

/** Wires page-scoped search, filter chips, `#tag` filtering, and active-filter pills onto the docked `<imp-omnibox>` `?` trigger. */
export function createWorkbenchPageSearch(opts: WorkbenchPageSearchOptions): WorkbenchPageSearchController {
  const box = opts.omnibox;
  const doc = box.ownerDocument;
  const win = doc.defaultView;
  const openSig = signal(false);
  const activeActionIdSig = signal<string | null>(null);
  const filterRev = signal(0);
  const bumpFilterRev = (): void => { filterRev.value = filterRev.peek() + 1; };
  const measureShell = (): void => { (opts.shell as HTMLElement & { measure?: () => void }).measure?.(); };

  interface ActiveSession {
    readonly trigger: HTMLElement | null;
    getScopeId(): string;
    query(ctx?: OmniboxProviderContext): readonly OmniboxItem[];
    refresh(): void;
    teardown(): void;
  }

  let activeSession: ActiveSession | null = null;
  let pendingReq: WorkbenchPageSearchRequest | null = null;
  let inExplicitClose = false;
  let suppressedTrigger: HTMLElement | null = null;
  let suppressTimer: ReturnType<typeof setTimeout> | null = null;
  let syncActiveFiltersNow: () => void = () => {};

  const clearSuppress = (): void => {
    if (suppressTimer !== null) { clearTimeout(suppressTimer); suppressTimer = null; }
    suppressedTrigger = null;
  };

  const blurBoxFocus = (): void => {
    const ae = doc.activeElement as HTMLElement | null;
    if (ae && box.contains(ae)) ae.blur?.();
  };

  const applyCloseFocus = (restoreFocus: boolean, trigger: HTMLElement | null): void => {
    if (!restoreFocus) {
      blurBoxFocus();
      return;
    }
    if (isFocusableTrigger(trigger)) {
      trigger.focus({ preventScroll: true });
      return;
    }
    if (shouldSuppressAutoFocus(win)) {
      blurBoxFocus();
      return;
    }
    if (box.inputElement && doc.activeElement !== box.inputElement) {
      box.inputElement.focus({ preventScroll: true });
    }
  };

  const readVisibleScopes = (): readonly WorkbenchPageSearchScope[] => {
    const custom = opts.getScopes?.();
    if (custom && custom.length > 0) return custom;
    const meta = opts.getViewMeta();
    return [{ id: meta.view, label: meta.label, root: opts.getViewRoot(), meta }];
  };
  const onStopClick = (el: HTMLElement, fn: (ev: MouseEvent) => void, sig: AbortSignal): void => {
    el.addEventListener('click', (ev) => { ev.preventDefault(); ev.stopPropagation(); fn(ev); }, { signal: sig });
  };
  const syncKids = (parent: HTMLElement, next: readonly HTMLElement[]): void => {
    if (next.length !== parent.children.length || next.some((e, i) => parent.children[i] !== e)) {
      parent.replaceChildren(...next);
    }
  };
  const mkChipGroup = (parent: HTMLElement, before: Element, part: string): HTMLDivElement => {
    const g = mkOmniEl(doc, 'div', 'imp-wb-page-search-shortcuts', part);
    g.setAttribute('role', 'group');
    parent.insertBefore(g, before);
    return g;
  };
  const syncScopeChips = (
    map: Map<string, HTMLButtonElement>,
    scopes: readonly WorkbenchPageSearchScope[],
    activeId: string,
    part: string,
    onPick: (id: string) => void,
    sig: AbortSignal,
    out: HTMLButtonElement[],
  ): void => {
    const keep = new Set<string>();
    for (const sc of scopes) {
      keep.add(sc.id);
      let btn = map.get(sc.id);
      if (!btn) {
        btn = mkOmniEl(doc, 'button', 'imp-wb-page-search-chip imp-wb-page-search-scope', part);
        btn.dataset['scopeId'] = sc.id;
        onStopClick(btn, () => onPick(sc.id), sig);
        map.set(sc.id, btn);
      }
      if (btn.textContent !== sc.label) btn.textContent = sc.label;
      const on = sc.id === activeId;
      btn.setAttribute('aria-pressed', String(on));
      btn.toggleAttribute('data-active', on);
      out.push(btn);
    }
    for (const [id, btn] of map) if (!keep.has(id)) { btn.remove(); map.delete(id); }
  };

  const ensureProviderAttached = (): void => {
    if (!box.providers.some((p) => p.id === PAGE_SEARCH_PROVIDER_ID)) {
      box.providers = [provider, ...box.providers];
    }
  };

  const reevalProviders = (): void => {
    box.providers = box.providers.some((p) => p.id === PAGE_SEARCH_PROVIDER_ID)
      ? [...box.providers]
      : [provider, ...box.providers];
  };

  const close = (restoreFocus = true): void => {
    const sess = activeSession;
    pendingReq = null;
    if (!sess) return;
    const trig = sess.trigger;
    inExplicitClose = true;
    try {
      box.closeModal(restoreFocus);
      sess.teardown();
    } finally {
      inExplicitClose = false;
    }
    untrack(() => syncActiveFiltersNow());
    applyCloseFocus(restoreFocus, trig);
  };

  const startSession = (req: WorkbenchPageSearchRequest = {}): ActiveSession => {
    defineIcon();
    const sessionAc = new AbortController();
    const trigger = req.trigger ?? null;
    const syncTriggerAria = Boolean(req.syncTriggerAria && trigger);
    const syncTriggerPressed = syncTriggerAria && trigger!.hasAttribute('aria-pressed');
    const prevTriggerControls = syncTriggerAria ? trigger!.getAttribute('aria-controls') : null;
    const prevAriaLabel = box.getAttribute('aria-label');
    const prevPlaceholder = box.placeholder;
    const prevEmptyText = box.dataset['emptyText'];
    let appliedAriaLabel = '';
    let appliedPlaceholder = '';

    const inp = box.inputElement ?? box.querySelector<HTMLElement>('[data-part="input"]');
    const popup = box.querySelector<HTMLElement>('[data-part="popup"]');
    const list = box.querySelector<HTMLElement>('[data-part="list"]');

    let scopeRoot: HTMLElement | null = req.scopeRoot ?? null;
    let explicitFilterBox: ImpFilterBox | null | undefined = req.filterBox;
    let meta: WorkbenchPageSearchMeta = req.meta ?? opts.getViewMeta();
    let scopeId = req.scopeId ?? meta.view;
    let actionId = req.actionId ?? 'search';
    let scopeAc: AbortController | null = null;
    let observer: MutationObserver | null = null;
    const getRoot = (): HTMLElement | null => scopeRoot ?? opts.getViewRoot();
    const sourceSig = signal<PageSearchSource | null>(null);
    let curSource: PageSearchSource | null = null;
    let filterBox: ImpFilterBox | null = null;
    let curItems: readonly OmniboxItem[] = [];
    let curDeclared: ReturnType<NonNullable<PageSearchSource['getTags']>> | undefined;
    let lastQuery = '';
    let rafId: number | null = null;
    let microQueued = false;
    let tornDown = false;

    const applySourceChrome = (): void => {
      const label = curSource?.label ?? `Search ${meta.label}`;
      const ph = curSource?.placeholder ?? meta.placeholder;
      appliedAriaLabel = label;
      appliedPlaceholder = ph;
      box.dataset['searchView'] = meta.view;
      box.setAttribute('aria-label', label);
      inp?.setAttribute('aria-label', label);
      popup?.setAttribute('aria-label', label);
      box.placeholder = ph;
      if (curSource?.emptyText) box.dataset['emptyText'] = curSource.emptyText;
      else delete box.dataset['emptyText'];
    };

    const matchesItemText = (it: OmniboxItem, text: string): boolean =>
      scoreOmniboxCandidate(text, it, 0, 0, true) !== null;

    const bindSourceItem = (it: PageSearchItem, boundary: HTMLElement | null): PageSearchItem => {
      if (it.onSelect || !it.resolveTarget) return it;
      const resolve = it.resolveTarget;
      return {
        ...it,
        onSelect: () => {
          const query = lastQuery;
          const finish = (el: HTMLElement | null): void => {
            if (opts.signal.aborted) return;
            revealPageSearchTarget(el, {
              boundary,
              fallbackFocus: isFocusableTrigger(trigger) ? trigger : null,
              label: it.label,
              ...(query ? { query } : {}),
              signal: opts.signal,
            });
          };
          const res = resolve();
          if (res && typeof (res as Promise<HTMLElement | null>).then === 'function') {
            return (res as Promise<HTMLElement | null>).then(finish);
          }
          finish(res as HTMLElement | null);
          return undefined;
        },
      };
    };

    const rebuildItems = (): void => {
      const rootNow = getRoot();
      curSource = findPageSearch(rootNow);
      if (sourceSig.peek() !== curSource) sourceSig.value = curSource;
      const nextFb = explicitFilterBox !== undefined ? explicitFilterBox : findScopeFilterBox(rootNow);
      if (nextFb !== filterBox) {
        filterBox = nextFb;
        if (filterBox && scopeAc && !scopeAc.signal.aborted) filterBox.observe(scopeAc.signal);
      }
      curItems = curSource
        ? curSource.getItems().map((it) => bindSourceItem(it, rootNow))
        : rootNow
          ? collectPageSearchItems(rootNow, {
              defaultCategory: meta.label,
              ...(meta.icon ? { defaultIcon: meta.icon } : {}),
              getFallbackFocus: () => (isFocusableTrigger(trigger) ? trigger : null),
              getQuery: () => lastQuery,
              signal: opts.signal,
            })
          : [];
      curDeclared = curSource?.getTags?.();
    };

    // Preserve split-scope chips, active query chip, <imp-filter-box> shortcut toggles, and Clear inside the upward popup.
    let shortcutsEl: HTMLDivElement | null = null;
    let queryChip: { readonly btn: HTMLButtonElement; readonly label: HTMLSpanElement } | null = null;
    const scopeChipMap = new Map<string, HTMLButtonElement>();
    const chipMap = new Map<string, { readonly btn: HTMLButtonElement; readonly label: HTMLSpanElement; readonly count: HTMLSpanElement }>();
    let clearChip: HTMLButtonElement | null = null;
    const readActiveQuery = (): string => readScopeQuery(curSource, filterBox);
    const clearPageFilters = (restoreFocus: boolean): void => {
      batch(() => {
        clearScopeFilter(curSource, filterBox);
        bumpFilterRev();
        close(restoreFocus);
      });
    };

    let switchScope: (sc: WorkbenchPageSearchScope) => void = () => {};
    let scheduleRefresh: () => void = () => {};

    const syncShortcuts = (): void => {
      if (!popup || !list) return;
      const scopes = readVisibleScopes();
      const showScopes = scopes.length > 1;
      const shortcuts: readonly FilterBoxShortcut[] = filterBox && Array.isArray(filterBox.shortcuts) ? filterBox.shortcuts : [];
      const activeQuery = readActiveQuery();
      const srcActive = Boolean(curSource?.filterActive?.peek() || activeQuery);
      const isActive = Boolean(filterBox?.active) || srcActive;
      if (!showScopes && shortcuts.length === 0 && !isActive) {
        if (shortcutsEl) shortcutsEl.hidden = true;
        return;
      }
      if (!shortcutsEl) shortcutsEl = mkChipGroup(popup, list, 'page-filters');
      const groupLabel = `${meta.label} filters`;
      if (shortcutsEl.getAttribute('aria-label') !== groupLabel) shortcutsEl.setAttribute('aria-label', groupLabel);
      shortcutsEl.hidden = false;
      const ordered: HTMLButtonElement[] = [];
      syncScopeChips(scopeChipMap, showScopes ? scopes : [], scopeId, 'page-search-scope', (id) => {
        const target = readVisibleScopes().find((s) => s.id === id);
        if (target) switchScope(target);
      }, sessionAc.signal, ordered);
      if (activeQuery && (curSource?.applyFilter || filterBox)) {
        if (!queryChip) {
          const btn = mkOmniEl(doc, 'button', 'imp-wb-page-search-chip imp-wb-page-search-query', 'page-filter-query');
          btn.dataset['action'] = 'clear-page-query';
          btn.setAttribute('data-active', '');
          const lbl = mkOmniEl(doc, 'span', 'imp-wb-page-search-query-label');
          btn.append(lbl, createIconEl(doc, 'x', 'sm'));
          onStopClick(btn, () => {
            if (btn.disabled) return;
            if (curSource?.applyFilter) curSource.applyFilter('');
            else filterBox?.setQuery('');
            bumpFilterRev();
            scheduleRefresh();
            box.inputElement?.focus({ preventScroll: true });
          }, sessionAc.signal);
          queryChip = { btn, label: lbl };
        }
        if (queryChip.label.textContent !== activeQuery) queryChip.label.textContent = activeQuery;
        if (queryChip.btn.title !== activeQuery) queryChip.btn.title = activeQuery;
        const aria = `Remove filter "${activeQuery}"`;
        if (queryChip.btn.getAttribute('aria-label') !== aria) queryChip.btn.setAttribute('aria-label', aria);
        queryChip.btn.disabled = Boolean(filterBox?.disabled);
        ordered.push(queryChip.btn);
      } else if (queryChip?.btn.parentNode) {
        queryChip.btn.remove();
      }
      const keep = new Set<string>();
      for (const s of shortcuts) {
        keep.add(s.id);
        let entry = chipMap.get(s.id);
        if (!entry) {
          const btn = mkOmniEl(doc, 'button', 'imp-wb-page-search-chip');
          btn.dataset['shortcutId'] = s.id;
          const lbl = doc.createElement('span');
          const cnt = mkOmniEl(doc, 'span', 'imp-wb-page-search-chip-count');
          btn.append(lbl, cnt);
          onStopClick(btn, (ev) => {
            if (btn.disabled || !filterBox) return;
            const restore = ev.detail === 0;
            batch(() => {
              filterBox!.toggleShortcut(s.id);
              bumpFilterRev();
              close(restore);
            });
          }, sessionAc.signal);
          entry = { btn, label: lbl, count: cnt };
          chipMap.set(s.id, entry);
        }
        if (entry.label.textContent !== s.label) entry.label.textContent = s.label;
        const hasCount = typeof s.count === 'number' && s.count > 0;
        entry.count.hidden = !hasCount;
        const wantCount = hasCount ? String(s.count) : '';
        if (entry.count.textContent !== wantCount) entry.count.textContent = wantCount;
        entry.btn.setAttribute('aria-pressed', String(s.active));
        entry.btn.toggleAttribute('data-active', s.active);
        entry.btn.disabled = Boolean(s.disabled);
        ordered.push(entry.btn);
      }
      for (const [id, entry] of chipMap) {
        if (!keep.has(id)) { entry.btn.remove(); chipMap.delete(id); }
      }
      if (isActive && (filterBox || curSource?.clearFilter || curSource?.applyFilter)) {
        if (!clearChip) {
          clearChip = mkOmniEl(doc, 'button', 'imp-wb-page-search-chip imp-wb-page-search-clear');
          clearChip.dataset['action'] = 'clear-page-filters';
          clearChip.textContent = 'Clear';
          onStopClick(clearChip, (ev) => { if (!clearChip?.disabled) clearPageFilters(ev.detail === 0); }, sessionAc.signal);
        }
        clearChip.disabled = Boolean(filterBox?.disabled);
        ordered.push(clearChip);
      } else if (clearChip?.parentNode) {
        clearChip.remove();
      }
      syncKids(shortcutsEl, ordered);
    };

    // One-tap / Mod+Enter footer action to persist the current `#` tag/text query onto the active page.
    let applyBtn: HTMLButtonElement | null = null;
    let applyLabel: HTMLSpanElement | null = null;
    let applyCount: HTMLSpanElement | null = null;
    const readRawQuery = (): string => {
      const v = typeof box.value === 'string' ? box.value : '';
      return v.startsWith('?') ? v.slice(1) : v;
    };
    const applyCurrentFilter = (restoreFocus: boolean, rawOverride?: string): boolean => {
      const fn = curSource?.applyFilter;
      if (!fn) return false;
      const norm = normalizeApplicableSearchQuery(rawOverride ?? readRawQuery());
      if (!norm) return false;
      batch(() => {
        fn(norm);
        bumpFilterRev();
        close(restoreFocus);
      });
      return true;
    };
    const syncApplyBar = (rawOverride?: string): void => {
      if (!popup) return;
      const fn = curSource?.applyFilter;
      const norm = fn ? normalizeApplicableSearchQuery(rawOverride ?? readRawQuery()) : '';
      const curFilter = fn ? normalizeApplicableSearchQuery(readActiveQuery()) : '';
      if (!fn || !norm || norm === curFilter) {
        if (applyBtn) applyBtn.hidden = true;
        return;
      }
      if (!applyBtn || !applyLabel || !applyCount) {
        applyBtn = mkOmniEl(doc, 'button', 'imp-wb-page-search-apply', 'apply-filter');
        applyBtn.dataset['action'] = 'apply-page-filter';
        applyLabel = mkOmniEl(doc, 'span', 'imp-wb-page-search-apply-label');
        applyCount = mkOmniEl(doc, 'span', 'imp-wb-page-search-apply-count');
        const kbd = Object.assign(doc.createElement('imp-kbd'), { chord: 'Mod+Enter', className: 'imp-wb-page-search-apply-kbd' });
        applyBtn.append(createIconEl(doc, 'filter', 'sm'), applyLabel, applyCount, kbd);
        onStopClick(applyBtn, (ev) => applyCurrentFilter(ev.detail === 0), sessionAc.signal);
        popup.appendChild(applyBtn);
      }
      const parsed = parsePageSearchQuery(norm, -1);
      let hits = 0;
      for (const it of curItems) {
        if (scorePageSearchCandidate(parsed, it) !== null) hits++;
      }
      const scopeName = curSource?.label?.replace(/^Search\s+/i, '').trim() || meta.label;
      const text = `Filter ${scopeName} by \u201c${norm}\u201d`;
      if (applyLabel.textContent !== text) applyLabel.textContent = text;
      const cntTxt = String(hits);
      if (applyCount.textContent !== cntTxt) applyCount.textContent = cntTxt;
      applyBtn.dataset['query'] = norm;
      applyBtn.hidden = false;
    };

    const refreshNow = (): void => {
      if (tornDown || sessionAc.signal.aborted || activeSession !== session) return;
      rebuildItems();
      applySourceChrome();
      syncShortcuts();
      reevalProviders();
      syncApplyBar();
    };
    scheduleRefresh = (): void => {
      if (tornDown || sessionAc.signal.aborted) return;
      if (win && typeof win.requestAnimationFrame === 'function') {
        if (rafId !== null) return;
        rafId = win.requestAnimationFrame(() => { rafId = null; refreshNow(); });
      } else if (!microQueued) {
        microQueued = true;
        queueMicrotask(() => { microQueued = false; refreshNow(); });
      }
    };

    const bindScope = (): void => {
      observer?.disconnect();
      observer = null;
      scopeAc?.abort();
      const sac = new AbortController();
      scopeAc = sac;
      filterBox = null;
      rebuildItems();
      applySourceChrome();
      syncShortcuts();
      const viewRoot = getRoot();
      if (viewRoot && typeof MutationObserver === 'function' && !curSource?.version) {
        observer = new MutationObserver(() => scheduleRefresh());
        observer.observe(viewRoot, {
          childList: true,
          subtree: true,
          characterData: true,
          attributes: true,
          attributeFilter: ['hidden', 'open', 'aria-expanded', 'aria-label', 'data-state', 'data-modified', 'value', 'title', 'subtitle', 'data-imp-page-search'],
        });
      }
      let firstReactive = true;
      const stopReactive = effect(() => {
        const src = sourceSig.value;
        if (src?.version) void src.version.value;
        if (src?.filterActive) void src.filterActive.value;
        if (opts.filterKey) void opts.filterKey.value;
        if (opts.syncVersion) void opts.syncVersion.value;
        if (filterBox) {
          void filterBox.value;
          void filterBox.shortcuts;
          void filterBox.active;
        }
        if (firstReactive) { firstReactive = false; return; }
        untrack(() => scheduleRefresh());
      });
      sac.signal.addEventListener('abort', stopReactive, { once: true });
    };

    switchScope = (sc: WorkbenchPageSearchScope): void => {
      if (tornDown) return;
      if (sc.id !== scopeId) {
        scopeId = sc.id;
        scopeRoot = sc.root;
        explicitFilterBox = sc.filterBox;
        meta = sc.meta;
        actionId = sc.actionId ?? `filter:${sc.id}`;
        activeActionIdSig.value = actionId;
        bindScope();
        reevalProviders();
        syncApplyBar();
      }
      box.inputElement?.focus({ preventScroll: true });
    };

    const teardown = (): void => {
      if (tornDown) return;
      tornDown = true;
      if (rafId !== null) { win?.cancelAnimationFrame?.(rafId); rafId = null; }
      observer?.disconnect();
      observer = null;
      scopeAc?.abort();
      scopeAc = null;
      sessionAc.abort();
      if (activeSession === session) activeSession = null;
      shortcutsEl?.remove();
      shortcutsEl = null;
      applyBtn?.remove();
      applyBtn = null;
      delete box.dataset['searchView'];
      if (box.getAttribute('aria-label') === appliedAriaLabel) {
        if (prevAriaLabel !== null) box.setAttribute('aria-label', prevAriaLabel);
        else box.removeAttribute('aria-label');
      }
      inp?.setAttribute('aria-label', box.getAttribute('aria-label') ?? 'Message or command');
      popup?.removeAttribute('aria-label');
      if (box.placeholder === appliedPlaceholder && prevPlaceholder) box.placeholder = prevPlaceholder;
      if (prevEmptyText !== undefined) box.dataset['emptyText'] = prevEmptyText;
      else delete box.dataset['emptyText'];
      if (syncTriggerAria && trigger) {
        trigger.setAttribute('aria-expanded', 'false');
        if (syncTriggerPressed) trigger.setAttribute('aria-pressed', 'false');
        if (prevTriggerControls !== null) trigger.setAttribute('aria-controls', prevTriggerControls);
        else trigger.removeAttribute('aria-controls');
      }
      batch(() => {
        openSig.value = false;
        activeActionIdSig.value = null;
      });
    };

    const session: ActiveSession = {
      trigger,
      getScopeId: () => scopeId,
      query(ctx?: OmniboxProviderContext): readonly OmniboxItem[] {
        const raw = ctx?.rawQuery ?? ctx?.query ?? '';
        lastQuery = ctx?.query ?? '';
        if (ctx) syncApplyBar(raw);
        if (!raw) return curItems;
        const caret = ctx?.caret ?? raw.length;
        const parsed = parsePageSearchQuery(raw, caret);
        if (parsed.tags.length > 0 || parsed.activeTag) lastQuery = parsed.text;
        const tagOpts = buildPageSearchTagItems(curItems, parsed, {
          ...(curDeclared ? { declared: curDeclared } : {}),
          ...(ctx?.rangeOffset ? { rangeOffset: ctx.rangeOffset } : {}),
          matchesText: matchesItemText,
        });
        return tagOpts.length > 0 ? [...tagOpts, ...curItems] : curItems;
      },
      refresh: refreshNow,
      teardown,
    };

    activeSession = session;
    if (syncTriggerAria && trigger) {
      trigger.setAttribute('aria-expanded', 'true');
      if (syncTriggerPressed) trigger.setAttribute('aria-pressed', 'true');
      if (box.id) trigger.setAttribute('aria-controls', box.id);
    }
    batch(() => {
      openSig.value = true;
      activeActionIdSig.value = actionId;
    });
    measureShell();
    bindScope();

    doc.addEventListener('pointerdown', (ev) => {
      const t = ev.target as Node | null;
      if (!t || box.contains(t)) return;
      const tEl = isElementNode(t) ? t : t.parentElement;
      if (tEl?.closest('[data-imp-preserve-overlays]')) return;
      const pillEdit = filterBar?.getEdit(scopeId);
      const hitTrig = trigger?.contains(t) ? trigger : (pillEdit?.contains(t) ? pillEdit : null);
      if (hitTrig) {
        clearSuppress();
        suppressedTrigger = hitTrig;
        suppressTimer = setTimeout(clearSuppress, 400);
        doc.addEventListener('pointercancel', clearSuppress, { once: true, signal: opts.signal });
        close(true);
        return;
      }
      close(false);
    }, { capture: true, signal: sessionAc.signal });

    box.addEventListener('imp-input', () => {
      if (!tornDown) syncApplyBar();
    }, { signal: sessionAc.signal });
    box.addEventListener('imp-action', (ev) => {
      const d = (ev as CustomEvent<{ readonly id?: string; readonly value?: string }>).detail;
      if (d?.id === 'apply-filter') applyCurrentFilter(true, d.value);
    }, { signal: sessionAc.signal });
    box.addEventListener('imp-close', (ev) => {
      const restore = Boolean((ev as CustomEvent<{ readonly restoreFocus?: boolean }>).detail?.restoreFocus);
      const explicit = inExplicitClose;
      teardown();
      if (!explicit && restore) applyCloseFocus(true, trigger);
    }, { signal: sessionAc.signal });

    return session;
  };

  const provider: OmniboxProvider = {
    id: PAGE_SEARCH_PROVIDER_ID,
    triggers: ['?'],
    pageSearch: true,
    query: (ctx?: OmniboxProviderContext) => {
      if (opts.signal.aborted) return [];
      let sess = activeSession;
      if (!sess) {
        const req = pendingReq ?? {};
        pendingReq = null;
        sess = untrack(() => startSession(req));
      }
      return sess.query(ctx);
    },
  };

  // View/thread-scoped `#` tag provider with split-view `[data-part="tag-scopes"]` chips.
  let tagScopeOverride: string | null = null;
  let tagQuerySeq = 0;
  let tagScopesEl: HTMLDivElement | null = null;
  const tagScopeChips = new Map<string, HTMLButtonElement>();

  const hideTagScopes = (resetOverride: boolean): void => {
    if (tagScopesEl) tagScopesEl.hidden = true;
    delete box.dataset['tagView'];
    if (resetOverride) tagScopeOverride = null;
  };

  const syncTagScopes = (scopes: readonly WorkbenchPageSearchScope[], activeId: string): void => {
    if (scopes.length <= 1) {
      if (tagScopesEl) tagScopesEl.hidden = true;
      return;
    }
    const popup = box.querySelector<HTMLElement>('[data-part="popup"]');
    const list = box.querySelector<HTMLElement>('[data-part="list"]');
    if (!popup || !list) return;
    if (!tagScopesEl) {
      tagScopesEl = mkChipGroup(popup, list, 'tag-scopes');
      tagScopesEl.setAttribute('aria-label', 'Tag scope');
    }
    tagScopesEl.hidden = false;
    const ordered: HTMLButtonElement[] = [];
    syncScopeChips(tagScopeChips, scopes, activeId, 'tag-scope', (id) => {
      if (tagScopeOverride === id) return;
      tagScopeOverride = id;
      reevalProviders();
      box.inputElement?.focus({ preventScroll: true });
    }, opts.signal, ordered);
    syncKids(tagScopesEl, ordered);
  };

  const tagProvider: OmniboxProvider = {
    id: PAGE_TAGS_PROVIDER_ID,
    triggers: ['#'],
    query: (ctx: OmniboxProviderContext) => {
      if (opts.signal.aborted || ctx.signal.aborted) return [];
      const mySeq = ++tagQuerySeq;
      const scopes = untrack(readVisibleScopes);
      const defaultMeta = untrack(opts.getViewMeta);
      const defaultRoot = untrack(opts.getViewRoot);
      const activeScope = (tagScopeOverride ? scopes.find((s) => s.id === tagScopeOverride) : undefined)
        ?? scopes.find((s) => s.id === defaultMeta.view || (defaultRoot !== null && s.root === defaultRoot))
        ?? { id: defaultMeta.view, label: defaultMeta.label, root: defaultRoot, meta: defaultMeta };
      box.dataset['tagView'] = activeScope.id;
      syncTagScopes(scopes, activeScope.id);
      ctx.signal.addEventListener('abort', () => {
        if (tagQuerySeq !== mySeq) return;
        const stillTag = isLeadingTagQuery(box.value) && Boolean(box.popupOpen);
        hideTagScopes(!stillTag);
        if (stillTag) {
          queueMicrotask(() => {
            if (tagQuerySeq === mySeq && (!box.popupOpen || !isLeadingTagQuery(box.value))) {
              tagScopeOverride = null;
            }
          });
        }
      }, { once: true });
      const src = findPageSearch(activeScope.root);
      const fb = activeScope.filterBox !== undefined ? activeScope.filterBox : findScopeFilterBox(activeScope.root);
      return buildWorkbenchTagItems({
        scopeId: activeScope.id,
        scopeLabel: activeScope.label,
        query: ctx.query,
        source: src,
        filterBox: fb,
        onApplied: () => {
          tagScopeOverride = null;
          bumpFilterRev();
          untrack(() => syncActiveFiltersNow());
        },
        onFallbackSearch: (tag) => {
          tagScopeOverride = null;
          openFor({
            scopeId: activeScope.id,
            scopeRoot: activeScope.root,
            ...(activeScope.filterBox !== undefined ? { filterBox: activeScope.filterBox } : {}),
            meta: activeScope.meta,
            query: `#${tag} `,
          });
        },
      });
    },
  };

  // 0px-when-inactive active-filter pill strip mounted in filterBarHost (inline in #pane-topbar in shell).
  const filterHost = opts.filterBarHost ?? null;
  let activeStripVisible = false;
  let scopeWatchObs: MutationObserver | null = null;
  let watchedKey = '';
  const filterBar = filterHost
    ? createActiveFilterBar(filterHost, opts.filterBarBefore ?? box, (id, edit) => {
        const cur = readVisibleScopes().find((s) => s.id === id);
        if (!cur) return;
        toggle({
          trigger: edit,
          actionId: cur.actionId ?? `filter:${cur.id}`,
          scopeId: cur.id,
          scopeRoot: cur.root,
          ...(cur.filterBox !== undefined ? { filterBox: cur.filterBox } : {}),
          meta: cur.meta,
          syncTriggerAria: true,
        });
      }, (id, ev) => {
        const cur = readVisibleScopes().find((s) => s.id === id);
        if (!cur) return;
        const curSrc = findPageSearch(cur.root);
        const curFb = cur.filterBox !== undefined ? cur.filterBox : findScopeFilterBox(cur.root);
        const fromKb = ev.detail === 0;
        const prev = doc.activeElement;
        batch(() => {
          clearScopeFilter(curSrc, curFb);
          bumpFilterRev();
          if (activeSession?.getScopeId() === cur.id) close(fromKb);
        });
        if (fromKb && !activeSession) {
          if (!shouldSuppressAutoFocus(win)) box.inputElement?.focus({ preventScroll: true });
          else recoverFilterFocus(doc, prev, cur.root);
        }
      }, opts.signal)
    : null;

  const updateScopeWatchers = (entries: ReadonlyArray<{ readonly root: HTMLElement | null; readonly hasSrc: boolean }>): void => {
    if (typeof MutationObserver !== 'function' || !filterHost) return;
    const key = entries.map((e) => `${e.root ? (e.root.id || e.root.tagName) : '-'}:${e.hasSrc ? 1 : 0}`).join('|');
    if (key === watchedKey) return;
    watchedKey = key;
    scopeWatchObs?.disconnect();
    scopeWatchObs = null;
    const roots = entries.filter((e) => e.root !== null);
    if (roots.length === 0) return;
    const obs = new MutationObserver((muts) => {
      for (const m of muts) {
        if (m.type === 'attributes') { bumpFilterRev(); return; }
        for (const e of roots) {
          if (e.root && m.target === e.root) { bumpFilterRev(); return; }
        }
        for (const n of m.addedNodes) {
          if (!isElementNode(n)) continue;
          if (
            n.tagName === 'IMP-FILTER-BOX'
            || n.hasAttribute('data-imp-page-search')
            || n.querySelector?.('[data-imp-page-search], imp-filter-box')
          ) {
            bumpFilterRev();
            return;
          }
        }
      }
    });
    for (const e of roots) {
      obs.observe(e.root!, {
        childList: true,
        subtree: !e.hasSrc,
        attributes: true,
        attributeFilter: ['data-imp-page-search', 'data-filter-active'],
      });
    }
    scopeWatchObs = obs;
  };

  const renderActiveFilters = (): void => {
    if (!filterBar || opts.signal.aborted) return;
    const scopes = readVisibleScopes();
    const multi = scopes.length > 1;
    const watched: Array<{ readonly root: HTMLElement | null; readonly hasSrc: boolean }> = [];
    const items: ActiveFilterItem[] = [];
    for (const sc of scopes) {
      const src = findPageSearch(sc.root);
      const fb = sc.filterBox !== undefined ? sc.filterBox : findScopeFilterBox(sc.root);
      watched.push({ root: sc.root, hasSrc: Boolean(src) });
      const srcFlag = Boolean(src?.filterActive?.value);
      const fbActive = Boolean(fb?.active);
      const activeQuery = readScopeQuery(src, fb);
      const shortcuts: readonly FilterBoxShortcut[] = fb && Array.isArray(fb.shortcuts) ? fb.shortcuts : [];
      if (!(srcFlag || fbActive || activeQuery) || !(fb || src?.clearFilter || src?.applyFilter)) continue;
      const parts: string[] = activeQuery ? [activeQuery] : [];
      const activeIds: string[] = [];
      for (const s of shortcuts) {
        if (!s.active) continue;
        activeIds.push(s.id);
        if (s.label) parts.push(s.label);
      }
      const fbLabel = parts.length ? '' : (sc.fallbackFilterLabel?.().trim() || '');
      if (!parts.length) parts.push(...(fbLabel ? fbLabel.split(' \u00b7 ') : ['Filtered']));
      const summary = parts.join(' \u00b7 ');
      const mergeIds = activeQuery ? undefined : (activeIds.length ? activeIds : (fbLabel ? fbLabel.split(',') : undefined));
      items.push({
        id: sc.id,
        scopeLabel: sc.label,
        display: multi ? `${sc.label}: ${summary}` : summary,
        summary,
        count: parts.length,
        ...(mergeIds ? { mergeIds } : {}),
        expanded: activeSession?.getScopeId() === sc.id,
        ...(box.id ? { controls: box.id } : {}),
      });
    }
    updateScopeWatchers(watched);
    const wantVis = filterBar.sync(items);
    if (wantVis !== activeStripVisible) {
      activeStripVisible = wantVis;
      untrack(measureShell);
    }
  };
  syncActiveFiltersNow = renderActiveFilters;

  const openFor = (req: WorkbenchPageSearchRequest = {}): void => {
    if (opts.signal.aborted) return;
    if (activeSession) close(false);
    ensureProviderAttached();
    pendingReq = req;
    box.openBrowse('?', req.query ?? '');
    if (!activeSession && pendingReq === req) {
      pendingReq = null;
      startSession(req);
    }
  };

  const toggle = (req: WorkbenchPageSearchRequest = {}): void => {
    const trigger = req.trigger ?? null;
    if (trigger && suppressedTrigger === trigger) {
      clearSuppress();
      return;
    }
    if (activeSession && (!trigger || activeSession.trigger === trigger || activeActionIdSig.peek() === (req.actionId ?? 'search'))) {
      close(true);
      return;
    }
    openFor(req);
  };

  ensureProviderAttached();

  const stopActiveFilters = filterHost
    ? effect(() => {
        void opts.routeKey.value;
        if (opts.filterKey) void opts.filterKey.value;
        void openSig.value;
        void activeActionIdSig.value;
        void filterRev.value;
        renderActiveFilters();
      }, { lane: 'P0' })
    : null;

  let lastRoute = opts.routeKey.peek();
  const stopRoute = effect(() => {
    const next = opts.routeKey.value;
    if (next === lastRoute) return;
    lastRoute = next;
    if (activeSession) untrack(() => close(false));
    tagScopeOverride = null;
    if (box.popupOpen && isLeadingTagQuery(box.value)) untrack(reevalProviders);
    else hideTagScopes(true);
  });

  opts.signal.addEventListener('abort', () => {
    stopRoute();
    stopActiveFilters?.();
    scopeWatchObs?.disconnect();
    scopeWatchObs = null;
    clearSuppress();
    close(false);
    hideTagScopes(true);
    tagScopesEl?.remove();
    tagScopesEl = null;
    tagScopeChips.clear();
    filterBar?.reset();
  }, { once: true });

  const { hasFilterController, hasActiveFilter, clearFilter } = createScopeFilterOps(
    opts,
    readVisibleScopes,
    bumpFilterRev,
    () => syncActiveFiltersNow(),
  );

  return {
    provider,
    tagProvider,
    open: openSig,
    activeActionId: activeActionIdSig,
    openFor,
    toggle,
    close,
    refresh: () => activeSession?.refresh(),
    hasFilterController,
    hasActiveFilter,
    clearFilter,
  };
}

const ATT_JSON = 'application/json';
const ATT_OCTET = 'application/octet-stream';
const asAttRec = (v: unknown): Record<string, unknown> =>
  v !== null && typeof v === 'object' && !Array.isArray(v) ? (v as Record<string, unknown>) : {};
const readAttObj = async (res: Response): Promise<Record<string, unknown>> =>
  asAttRec(await res.json().catch(() => ({})));
const attStr = (v: unknown, fb = ''): string => typeof v === 'string' ? v : fb;
const attTrim = (v: unknown): string => typeof v === 'string' ? v.trim() : '';
const attSrcUrl = (s: { readonly plugin: string; readonly id: string }, tail: string): string =>
  `/api/attachments/sources/${encodeURIComponent(s.plugin)}/${encodeURIComponent(s.id)}/${tail}`;
const toAtt = (obj: Record<string, unknown>, blobId: string, name: string, mime: string, size: number): OmniboxAttachment =>
  Object.freeze({
    blobId,
    name: attStr(obj['filename'], name),
    mime: attStr(obj['mime_type'], mime),
    size: typeof obj['size_bytes'] === 'number' ? obj['size_bytes'] : size,
  });

function attSrcErr(status: number, obj: Record<string, unknown>, fallback: string): AttachmentSourceError {
  const code = attTrim(obj['code']);
  const reason = attTrim(obj['reason']);
  return new AttachmentSourceError(attTrim(obj['error']) || fallback, {
    status, ...(code ? { code } : {}), ...(reason ? { reason } : {}),
  });
}

async function postSrcAtt(
  fetchImpl: (path: string, init?: RequestInit) => Promise<Response>,
  source: { readonly plugin: string; readonly id: string },
  tail: string,
  ct: string,
  body: BodyInit,
  sig: AbortSignal | undefined,
  label: string,
  name: string,
  mime: string,
  size: number,
): Promise<OmniboxAttachment> {
  const res = await fetchImpl(attSrcUrl(source, tail), {
    method: 'POST',
    headers: { 'content-type': ct, accept: ATT_JSON },
    body,
    ...(sig ? { signal: sig } : {}),
  });
  const obj = await readAttObj(res);
  const blobId = attStr(obj['id'], attStr(obj['blobId']));
  if (!res.ok || !blobId) throw attSrcErr(res.status, obj, `${label} (${res.status}).`);
  return toAtt(obj, blobId, name, mime, size);
}

export async function listAttachmentSourceItemsHttp(
  fetchImpl: (path: string, init?: RequestInit) => Promise<Response>,
  source: { readonly plugin: string; readonly id: string },
  query: { readonly path: string; readonly query: string; readonly limit: number; readonly signal?: AbortSignal },
): Promise<AttachmentSourceListResult> {
  const qs = new URLSearchParams();
  if (query.path) qs.set('path', query.path);
  if (query.query) qs.set('q', query.query);
  if (query.limit > 0) qs.set('limit', String(query.limit));
  const res = await fetchImpl(attSrcUrl(source, qs.size > 0 ? `items?${qs}` : 'items'), {
    method: 'GET',
    headers: { accept: ATT_JSON },
    ...(query.signal ? { signal: query.signal } : {}),
  });
  const obj = await readAttObj(res);
  if (!res.ok || obj['ok'] === false) throw attSrcErr(res.status, obj, `Could not list items (${res.status}).`);
  const fin = (v: unknown): number | undefined => typeof v === 'number' && Number.isFinite(v) ? v : undefined;
  const items: AttachmentSourceItem[] = Array.isArray(obj['items'])
    ? obj['items'].flatMap((raw) => {
        const it = asAttRec(raw);
        const id = attStr(it['id']);
        const kind = it['kind'] === 'dir' ? 'dir' : (it['kind'] === 'file' ? 'file' : null);
        if (!id || !kind) return [];
        const subtitle = attStr(it['subtitle']);
        const sizeBytes = fin(it['size_bytes']) ?? fin(it['sizeBytes']);
        const mimeType = attStr(it['mime_type']) || attStr(it['mimeType']);
        return [Object.freeze({
          id,
          label: attStr(it['label'], id),
          ...(subtitle ? { subtitle } : {}),
          kind,
          ...(sizeBytes !== undefined ? { sizeBytes } : {}),
          ...(mimeType ? { mimeType } : {}),
        })];
      })
    : [];
  const pp = typeof obj['parentPath'] === 'string' ? obj['parentPath'] : (typeof obj['parent_path'] === 'string' ? obj['parent_path'] : null);
  return Object.freeze({ path: attStr(obj['path']), parentPath: pp, items: Object.freeze(items), truncated: obj['truncated'] === true });
}

export const attachSourceItemHttp = (
  fetchImpl: (path: string, init?: RequestInit) => Promise<Response>,
  source: { readonly plugin: string; readonly id: string },
  itemId: string,
  sig?: AbortSignal,
): Promise<OmniboxAttachment> =>
  postSrcAtt(fetchImpl, source, 'attach', ATT_JSON, JSON.stringify({ item_id: itemId }), sig, 'Could not attach item', itemId.split('/').pop() || 'attachment', ATT_OCTET, 0);

export async function uploadSourceAttachmentHttp(
  fetchImpl: (path: string, init?: RequestInit) => Promise<Response>,
  source: { readonly plugin: string; readonly id: string },
  file: File,
  sig?: AbortSignal,
): Promise<OmniboxAttachment> {
  if (file.size > MAX_SOURCE_ATTACHMENT_BYTES) {
    throw new AttachmentSourceError(`${file.name || 'File'} exceeds 2 MiB attachment limit.`, {
      status: 413, code: 'too_large', reason: 'too_large',
    });
  }
  const name = file.name || 'attachment';
  const mime = file.type || ATT_OCTET;
  return postSrcAtt(fetchImpl, source, `upload?${new URLSearchParams({ filename: name })}`, mime, file, sig, 'Upload failed', name, mime, file.size);
}

function attBlobPath(blobId: string, storeId?: string): string {
  const sid = storeId?.trim();
  return sid && sid !== 'default' ? `/api/blobs/${blobId}?${new URLSearchParams({ store_id: sid })}` : `/api/blobs/${blobId}`;
}

export async function uploadBlobHttp(
  fetchImpl: (path: string, init?: RequestInit) => Promise<Response>,
  file: File,
  parseRetryAfter: (raw: string | null) => number | undefined,
  sig?: AbortSignal,
): Promise<OmniboxAttachment> {
  if (file.size > MAX_ATTACHMENT_BYTES) throw new Error(`${file.name} exceeds 8 MiB attachment limit.`);
  const name = file.name || 'attachment';
  const mime = file.type || ATT_OCTET;
  const res = await fetchImpl(`/api/blobs?${new URLSearchParams({ filename: name })}`, {
    method: 'POST', headers: { 'content-type': mime }, body: file, ...(sig ? { signal: sig } : {}),
  });
  const obj = await readAttObj(res);
  if (!res.ok || typeof obj['id'] !== 'string') {
    const retryAfterMs = parseRetryAfter(res.headers.get('retry-after'));
    throw Object.assign(new Error(attStr(obj['error'], `Upload failed (${res.status})`)), {
      status: res.status, ...(retryAfterMs !== undefined ? { retryAfterMs } : {}),
    });
  }
  return toAtt(obj, obj['id'], name, mime, file.size);
}

export async function fetchRecentAttachmentsHttp(
  fetchImpl: (path: string, init?: RequestInit) => Promise<Response>,
  opts?: { readonly limit?: number; readonly storeId?: string; readonly priority?: RequestPriority; readonly signal?: AbortSignal },
): Promise<readonly OmniboxRecentAttachment[]> {
  const limit = opts?.limit && opts.limit > 0 ? Math.floor(opts.limit) : MAX_RECENT_ATTACHMENTS;
  const qs = new URLSearchParams({ limit: String(limit) });
  const sid = opts?.storeId?.trim();
  if (sid && sid !== 'default') qs.set('store_id', sid);
  const res = await fetchImpl(`/api/attachments/recent?${qs}`, {
    method: 'GET', headers: { accept: ATT_JSON }, cache: 'no-cache',
    ...(opts?.priority ? { priority: opts.priority } : {}),
    ...(opts?.signal ? { signal: opts.signal } : {}),
  });
  const obj = await readAttObj(res);
  if (!res.ok || !Array.isArray(obj['items'])) {
    throw attSrcErr(res.status, obj, `Failed to load recent attachments (${res.status}).`);
  }
  return Object.freeze(obj['items'].flatMap((raw) => {
    const parsed = parseRecentAttachment(raw);
    return parsed ? [parsed] : [];
  }));
}

export async function checkBlobExistsHttp(
  fetchImpl: (path: string, init?: RequestInit) => Promise<Response>,
  blobId: string,
  sig?: AbortSignal,
  storeId?: string,
): Promise<boolean> {
  if (!BLOB_ID_RE.test(blobId)) return false;
  const res = await fetchImpl(attBlobPath(blobId, storeId), {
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
}

export async function verifyRecentAttachmentLazy(ctx: {
  readonly item: OmniboxRecentAttachment;
  readonly draftKey: string;
  readonly sig?: AbortSignal | undefined;
  readonly storeId: string;
  readonly cacheMatched: boolean;
  readonly cache: Pick<OfflineCache, 'getBlobMeta' | 'getBlob' | 'addBlobPin'>;
  readonly sameEpoch: () => boolean;
  readonly isOffline: () => boolean;
  readonly offlineErr: () => AttachmentSourceError;
  readonly checkExists?: ((blobId: string, sig?: AbortSignal, storeId?: string) => Promise<boolean>) | undefined;
  readonly onAuthErr: (err: unknown) => void;
}): Promise<OmniboxAttachment> {
  const { item, draftKey, sig, storeId, cacheMatched, cache, sameEpoch } = ctx;
  const missingErr = () => new AttachmentSourceError(`'${item.name}' is no longer available.`, {
    status: 404,
    code: 'not_found',
    reason: 'blob_missing',
  });
  if (!BLOB_ID_RE.test(item.blobId)) throw missingErr();
  const localMeta = cacheMatched ? await cache.getBlobMeta(item.blobId).catch(() => null) : null;
  if (sig?.aborted || !sameEpoch()) throw new DOMException('Aborted', 'AbortError');
  const att: OmniboxAttachment = Object.freeze({
    blobId: item.blobId,
    name: item.name,
    mime: item.mime,
    size: item.size,
  });
  const pin = () => cache.addBlobPin(item.blobId, draftBlobPinRef(draftKey)).catch(() => false);
  if (ctx.isOffline()) {
    if (!localMeta) throw ctx.offlineErr();
    const local = await cache.getBlob(item.blobId).catch(() => null);
    if (sig?.aborted || !sameEpoch()) throw new DOMException('Aborted', 'AbortError');
    if (!local) throw ctx.offlineErr();
    await pin();
    return att;
  }
  if (localMeta?.state === 'staged') {
    await pin();
    return att;
  }
  if (ctx.checkExists) {
    let exists: boolean;
    try {
      exists = storeId !== 'default'
        ? await ctx.checkExists(item.blobId, sig, storeId)
        : await ctx.checkExists(item.blobId, sig);
    } catch (err) {
      if (sameEpoch()) ctx.onAuthErr(err);
      throw err;
    }
    if (sig?.aborted || !sameEpoch()) throw new DOMException('Aborted', 'AbortError');
    if (!exists) throw missingErr();
  }
  if (localMeta && cacheMatched) await pin();
  return att;
}

async function readBoundedVideoBlob(
  res: Response,
  safeMime: string,
  maxBytes: number,
  isStopped: () => boolean,
): Promise<Blob | null> {
  const rawLen = res.headers.get('content-length');
  if (rawLen !== null) {
    const parsedLen = Number(rawLen);
    if (Number.isFinite(parsedLen) && parsedLen > maxBytes) {
      void res.body?.cancel().catch(() => undefined);
      return null;
    }
  }
  if (!res.body || typeof res.body.getReader !== 'function') {
    const blob = await res.blob();
    return blob.size <= maxBytes ? blob : null;
  }
  const reader = res.body.getReader();
  const chunks: Uint8Array<ArrayBuffer>[] = [];
  let total = 0;
  try {
    while (true) {
      if (isStopped()) {
        void reader.cancel().catch(() => undefined);
        return null;
      }
      const { done, value } = await reader.read();
      if (done) break;
      if (!value || value.byteLength === 0) continue;
      total += value.byteLength;
      if (total > maxBytes) {
        void reader.cancel().catch(() => undefined);
        return null;
      }
      const copy = new Uint8Array(value.byteLength);
      copy.set(value);
      chunks.push(copy);
    }
  } finally {
    try { reader.releaseLock(); } catch { /* ignore */ }
  }
  return new Blob(chunks, { type: safeMime });
}

const videoLimiters = new WeakMap<Map<string, () => void>, ReturnType<typeof createConcurrencyLimiter>>();

export async function acquireAttachmentPreviewLazy(ctx: {
  readonly item: AttachmentPreviewItem;
  readonly sig?: AbortSignal | undefined;
  readonly opts?: AttachmentPreviewOptions | undefined;
  readonly storeId: string;
  readonly cache: Pick<OfflineCache, 'hasBlob' | 'getBlob' | 'putBlob' | 'acquireBlobUrl'>;
  readonly fetchImpl: (path: string, init?: RequestInit) => Promise<Response>;
  readonly activeVideos: Map<string, () => void>;
  readonly isStale: () => boolean;
  readonly sameEpoch: () => boolean;
  readonly isCacheMatched: () => boolean;
  readonly isOffline: () => boolean;
  readonly offlineErr: () => AttachmentSourceError;
  readonly canPrefetch: () => boolean;
  readonly onAuthErr: (err: unknown) => void;
}): Promise<AttachmentPreviewLease | null> {
  const { item, sig, opts: pOpts, storeId, cache, isStale } = ctx;
  const kind = classifyAttachmentPreviewKind(item.mime);
  if (!kind) return null;
  if (kind === 'image') {
    const off = ctx.isOffline();
    if (off) {
      const hasCachedImg = await cache.hasBlob(item.blobId).catch(() => false);
      if (isStale()) return null;
      if (!hasCachedImg) throw ctx.offlineErr();
    }
    const requestedThumb = pOpts?.thumbWidth ?? RECENT_PREVIEW_THUMB_WIDTH;
    const useThumb = item.thumbUrl !== undefined || item.width === undefined || item.width > requestedThumb;
    const lease = await cache.acquireBlobUrl(item.blobId, {
      ...(sig ? { signal: sig } : {}),
      filename: item.name,
      storeId,
      ...(useThumb ? { thumbWidth: requestedThumb } : {}),
      ...(off ? { cacheOnly: true } : {}),
      ...(pOpts?.prefetch ? { priority: 'low' as const } : {}),
      ...(pOpts?.visible !== undefined ? { visible: pOpts.visible } : {}),
      ...(pOpts?.onRevoke ? { onRevoke: pOpts.onRevoke } : {}),
    });
    if (!lease.safeInline || lease.revoked || isStale()) {
      lease.release();
      return null;
    }
    return {
      url: lease.url,
      kind: 'image',
      get revoked() { return lease.revoked; },
      setVisible: (visible) => lease.setVisible(visible),
      release: () => lease.release(),
    };
  }
  if (pOpts?.prefetch || typeof URL?.createObjectURL !== 'function') return null;
  const safeMime = item.mime.split(';')[0]?.trim().toLowerCase() ?? '';
  const hasCached = await cache.hasBlob(item.blobId).catch(() => false);
  if (isStale()) return null;
  const cached = hasCached ? await cache.getBlob(item.blobId).catch(() => null) : null;
  if (isStale()) return null;
  let data: Blob;
  if (cached) {
    data = cached.data;
  } else {
    if (ctx.isOffline()) throw ctx.offlineErr();
    if (!ctx.canPrefetch()) return null;
    if (typeof item.size === 'number' && item.size > MAX_UNCACHED_VIDEO_PREVIEW_BYTES) return null;
    let lim = videoLimiters.get(ctx.activeVideos);
    if (!lim) { lim = createConcurrencyLimiter(1); videoLimiters.set(ctx.activeVideos, lim); }
    const fetched = await lim.run(async () => {
      if (isStale()) return null;
      const res = await ctx.fetchImpl(attBlobPath(item.blobId, storeId), {
        method: 'GET',
        priority: 'low',
        ...(sig ? { signal: sig } : {}),
      });
      if (!res.ok) {
        const err = Object.assign(new Error(`Blob fetch failed (${res.status})`), { status: res.status });
        if (ctx.sameEpoch()) ctx.onAuthErr(err);
        throw err;
      }
      return readBoundedVideoBlob(res, safeMime, MAX_UNCACHED_VIDEO_PREVIEW_BYTES, isStale);
    }, sig);
    if (!fetched || isStale()) return null;
    data = fetched;
    if (data.size > 0 && data.size <= MAX_ATTACHMENT_BYTES && ctx.isCacheMatched()) {
      void cache.putBlob(item.blobId, data, {
        mime: safeMime,
        filename: item.name,
        state: 'cached',
        pinned: 0,
      }).catch(() => false);
    }
  }
  const typed = data.type === safeMime ? data : new Blob([data], { type: safeMime });
  const url = URL.createObjectURL(typed);
  let released = false;
  const teardown = (notify: boolean): void => {
    if (released) return;
    released = true;
    sig?.removeEventListener('abort', release);
    ctx.activeVideos.delete(url);
    try { URL.revokeObjectURL(url); } catch { /* ignore */ }
    if (notify && pOpts?.onRevoke) {
      try { pOpts.onRevoke(); } catch { /* isolate callback failure */ }
    }
  };
  const release = (): void => teardown(false);
  ctx.activeVideos.set(url, () => teardown(true));
  if (isStale()) {
    release();
    return null;
  }
  sig?.addEventListener('abort', release, { once: true });
  return { url, kind: 'video', get revoked() { return released; }, release };
}

export function parseRecentPayloadLazy(payload: unknown): readonly OmniboxRecentAttachment[] {
  if (!Array.isArray(payload)) return Object.freeze([]);
  return Object.freeze(
    payload.flatMap((raw) => {
      const parsed = parseRecentAttachment(raw);
      return parsed ? [parsed] : [];
    }),
  );
}

const sameSerializedRecents = (
  a: readonly OmniboxRecentAttachment[],
  b: readonly OmniboxRecentAttachment[],
): boolean =>
  a.length === b.length && a.every((x, i) => {
    const y = b[i]!;
    return x.blobId === y.blobId
      && x.name === y.name
      && x.mime === y.mime
      && x.size === y.size
      && x.createdMs === y.createdMs
      && x.width === y.width
      && x.height === y.height
      && x.thumbUrl === y.thumbUrl;
  });

export async function persistRecentAttachmentsLazy(
  cache: Pick<OfflineCache, 'peekPage' | 'putPage'>,
  items: readonly OmniboxRecentAttachment[],
  scope: Parameters<OfflineCache['peekPage']>[1],
  storeUid: string | null,
): Promise<void> {
  const capped = items.slice(0, MAX_RECENT_ATTACHMENTS);
  const existing = cache.peekPage<unknown>(RECENT_ATTACHMENTS_SNAP_KEY, scope);
  if (
    existing
    && existing.stale !== true
    && Array.isArray(existing.payload)
    && sameSerializedRecents(parseRecentPayloadLazy(existing.payload), capped)
  ) {
    return;
  }
  const payload = capped.map((it) => ({
    blobId: it.blobId,
    name: it.name,
    mime: it.mime,
    size: it.size,
    createdMs: it.createdMs,
    ...(it.width !== undefined && it.height !== undefined ? { width: it.width, height: it.height } : {}),
    ...(it.thumbUrl !== undefined ? { thumbUrl: it.thumbUrl } : {}),
  }));
  await cache.putPage({
    key: RECENT_ATTACHMENTS_SNAP_KEY,
    scopeKey: 'snap',
    kind: 'snap',
    ...(storeUid ? { storeUid } : {}),
    payload,
  }).catch(() => false);
}

export async function mergeRecentsWithCacheLazy(
  cache: Pick<OfflineCache, 'getBlobMeta'> | null,
  primary: readonly OmniboxRecentAttachment[],
  stagedPool: readonly OmniboxRecentAttachment[],
  limit: number,
): Promise<readonly OmniboxRecentAttachment[]> {
  const metaById = new Map<string, Awaited<ReturnType<OfflineCache['getBlobMeta']>>>();
  if (cache) {
    const unique = [...new Set([...stagedPool, ...primary].map((it) => it.blobId))];
    await Promise.all(unique.map(async (id) => {
      metaById.set(id, await cache.getBlobMeta(id).catch(() => null));
    }));
  }
  const staged = stagedPool.filter((it) => metaById.get(it.blobId)?.state === 'staged');
  const merged = mergeRecentAttachments(primary, staged, limit);
  return Object.freeze(merged.map((it) => Object.freeze({ ...it, cached: (metaById.get(it.blobId) ?? null) !== null })));
}

registerOmniboxModule({
  mountWorkbenchOmnibox,
  createWorkbenchPageSearch,
  revealPageSearchTarget,
  createDraftStore,
  createBrowserDraftPersistence,
  createBlobUploadExecutor,
  createReplySendExecutor,
  createConcurrencyLimiter,
  classifyAttachmentPreviewKind,
  isRetryableUploadError,
  countOmniboxDrafts,
  isVisibleOmniboxDraft,
  normalizeDraftOrigin,
  parseRecentAttachment,
  mergeRecentAttachments,
  stageDraftAttachment,
  removeStagedDraftAttachment,
  releaseDraftAttachmentPins,
  prepareStagedAttachmentsForSend,
  listAttachmentSourceItemsHttp,
  attachSourceItemHttp,
  uploadSourceAttachmentHttp,
  uploadBlobHttp,
  fetchRecentAttachmentsHttp,
  checkBlobExistsHttp,
  verifyRecentAttachmentLazy,
  acquireAttachmentPreviewLazy,
  parseRecentPayloadLazy,
  persistRecentAttachmentsLazy,
  mergeRecentsWithCacheLazy,
});
