// workbench.omnibox — Deterministic Omni/Thread targeting, per-target drafts, @ & / providers, and durable FIFO outbox.
import { type Dispatcher, mintClientOpId } from '@imp/core/dispatch';
import { attachFloating, resolveSafeWorkRect } from '@imp/core/floating';
import { announce, isEditableElement } from '@imp/core/focus';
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
import type { FilterBoxShortcut, ImpFilterBox } from '@imp/components/filter_box';
import { type ImpIcon, defineIcon, hasIcon } from '@imp/components/icon';
import type { ImpList } from '@imp/components/list';
import { attachKeyboardScrollAnchor } from '@imp/components/scroll_helpers';
import {
  type ImpOmnibox,
  type OmniboxItem,
  type OmniboxProvider,
  type OmniboxProviderContext,
  type PageSearchItem,
  type PageSearchSource,
  bindOmniboxHost,
  defineOmnibox,
  findPageSearch,
  hidePopoverSafe,
  isImeComposing,
  prefersEnterNewline,
  resolveEnterKeyAction,
  shouldSuppressAutoFocus,
  showPopoverSafe,
} from '@imp/components/omnibox';
import {
  buildPageSearchTagItems,
  normalizeApplicableSearchQuery,
  parsePageSearchQuery,
  scoreOmniboxCandidate,
  scorePageSearchCandidate,
} from '@imp/components/omnibox_helpers';
import { toast } from '@imp/components/toast';
import { SECRET_REGION_SELECTOR } from './feedback';
import {
  ACTION_BLOB_UPLOAD,
  ACTION_REPLY_SEND,
  BLOB_ID_RE,
  FEEDBACK_DRAFT_KEY,
  type OfflineCache,
  draftsChannelName,
} from './offline_cache';

export type WorkbenchOmniboxTarget =
  | { readonly kind: 'thread'; readonly threadId: string; readonly shortId: string }
  | { readonly kind: 'omni' };

export interface OmniboxAttachment {
  readonly blobId: string;
  readonly name: string;
  readonly mime: string;
  readonly size: number;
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
}

/** Typed error surfaced when listing, attaching, or uploading from an attachment source fails. */
export class AttachmentSourceError extends Error {
  readonly status: number;
  readonly code?: string;
  readonly reason?: string;

  constructor(
    message: string,
    meta?: { readonly status?: number; readonly code?: string; readonly reason?: string },
  ) {
    super(message);
    this.name = 'AttachmentSourceError';
    this.status = meta?.status ?? 0;
    if (meta?.code) this.code = meta.code;
    if (meta?.reason) this.reason = meta.reason;
  }
}

export interface OmniboxDraft {
  readonly text: string;
  readonly attachments: readonly OmniboxAttachment[];
  readonly selectionStart: number;
  readonly selectionEnd: number;
  readonly updatedMs: number;
}

export interface MentionCandidate {
  readonly id: string;
  readonly kind: 'agent' | 'role';
  readonly role?: string;
  readonly online?: boolean;
  readonly status?: string;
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
  hydrateAsync(activeFocusedKey: () => string | null): Promise<void>;
  dispose(): void;
}

export interface OutboxRecord {
  readonly clientOpId: string;
  readonly target: WorkbenchOmniboxTarget;
  readonly body: string;
  readonly mentions: readonly string[];
  readonly attachments: readonly OmniboxAttachment[];
  readonly createdMs: number;
  readonly status: 'queued' | 'sending' | 'failed';
  readonly error?: string;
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

export interface SlashAliasSpec {
  readonly slash: string;
  readonly commandId: string;
  readonly title: string;
  readonly description: string;
  readonly icon?: string;
  readonly requiresPlugin?: string;
  readonly parseArgs?: (arg: string) => Readonly<Record<string, unknown>> | null;
}

export const DEFAULT_DRAFT_LIMIT = 64;
export const MAX_DRAFT_BYTES = 64 * 1024;
/** Matches `POST /api/blobs` server-side `DEFAULT_MAX_BLOB_BYTES` (`2 MiB`). */
export const MAX_ATTACHMENT_BYTES = 2 * 1024 * 1024;
/** Default root chat omnibox placeholder advertising live trigger sigils. */
export const OMNI_PLACEHOLDER = 'Message \u00b7 ? \u00b7 / \u00b7 @';
/** Thread-reply omnibox placeholder advertising live trigger sigils. */
export const THREAD_PLACEHOLDER = 'Reply \u00b7 ? \u00b7 / \u00b7 @';

const OMNI_TARGET: WorkbenchOmniboxTarget = Object.freeze({ kind: 'omni' });
const EMPTY_DRAFT: OmniboxDraft = Object.freeze({
  text: '',
  attachments: Object.freeze([]),
  selectionStart: 0,
  selectionEnd: 0,
  updatedMs: 0,
});
const utf8 = new TextEncoder();

export function targetKey(target: WorkbenchOmniboxTarget): string {
  return target.kind === 'thread' ? `thread:${target.threadId}` : 'omni';
}

export function formatThreadShortId(threadId: string): string {
  const raw = threadId.trim();
  const prefixed = /^(?:msg|post|thread|node)[-_]([a-z0-9]+)$/i.exec(raw);
  if (prefixed?.[1]) {
    const stripped = prefixed[1].replace(/^0+(?=\d)/, '');
    return stripped || prefixed[1];
  }
  return raw.length > 10 ? raw.slice(-8) : raw;
}

/** Deterministic total-order Omnibox target resolver (WORKBENCH.md §2.3). */
export function resolveOmniboxTarget(
  threadParam: string,
  chipDismissedToOmni: boolean,
): WorkbenchOmniboxTarget {
  if (chipDismissedToOmni) return OMNI_TARGET;
  const tid = threadParam.trim();
  if (tid.length > 0) {
    return Object.freeze({ kind: 'thread', threadId: tid, shortId: formatThreadShortId(tid) });
  }
  return OMNI_TARGET;
}

/** Replaces fenced (``` / ~~~) and inline backtick code spans with spaces before mention parsing. */
export function stripCodeSpans(text: string): string {
  const out: string[] = [];
  const n = text.length;
  let i = 0;
  let atLineStart = true;

  while (i < n) {
    if (atLineStart) {
      let sp = i;
      while (sp < n && sp - i < 3 && text[sp] === ' ') sp++;
      const ch = text[sp];
      if (ch === '`' || ch === '~') {
        let fe = sp;
        while (fe < n && text[fe] === ch) fe++;
        const fenceLen = fe - sp;
        if (fenceLen >= 3) {
          const nl = text.indexOf('\n', fe);
          const info = nl < 0 ? text.slice(fe) : text.slice(fe, nl);
          if (ch === '~' || !info.includes('`')) {
            if (nl < 0) break;
            i = nl + 1;
            while (i < n) {
              const lineEnd = text.indexOf('\n', i);
              const end = lineEnd < 0 ? n : lineEnd;
              let cs = i;
              while (cs < end && cs - i < 3 && text[cs] === ' ') cs++;
              let ce = cs;
              while (ce < end && text[ce] === ch) ce++;
              const trailing = text.slice(ce, end).trim();
              i = lineEnd < 0 ? n : lineEnd + 1;
              if (ce - cs >= fenceLen && trailing.length === 0) break;
            }
            out.push('\n');
            atLineStart = true;
            continue;
          }
        }
      }
    }

    const c = text[i]!;
    if (c === '`') {
      let te = i;
      while (te < n && text[te] === '`') te++;
      const ticks = te - i;
      let scan = te;
      let closed = -1;
      while (scan < n) {
        if (text[scan] === '`') {
          let ce = scan;
          while (ce < n && text[ce] === '`') ce++;
          if (ce - scan === ticks) {
            closed = ce;
            break;
          }
          scan = ce;
        } else {
          scan++;
        }
      }
      if (closed >= 0) {
        out.push(' ');
        i = closed;
        atLineStart = false;
        continue;
      }
      out.push(text.slice(i, te));
      i = te;
      atLineStart = false;
      continue;
    }

    out.push(c);
    atLineStart = c === '\n';
    i++;
  }
  return out.join('');
}

const MENTION_BOUNDARY_RE = /^[\s([{:;,>"'!?]$/;
const MENTION_BODY_RE = /^([a-zA-Z0-9][a-zA-Z0-9._:-]{0,95})/;

/** Extracts deduplicated `@id` / `@role:<name>` mentions outside fenced and inline code. */
export function extractMentions(text: string): readonly string[] {
  const clean = stripCodeSpans(text);
  const seen = new Set<string>();
  const out: string[] = [];
  for (let i = 0; i < clean.length; i++) {
    if (clean[i] !== '@') continue;
    if (i > 0 && !MENTION_BOUNDARY_RE.test(clean[i - 1]!)) continue;
    const m = MENTION_BODY_RE.exec(clean.slice(i + 1));
    if (!m?.[1]) continue;
    if (clean[i + 1 + m[1].length] === '@') {
      i += m[1].length;
      continue;
    }
    const raw = m[1].replace(/[.:-]+$/, '');
    if (!raw || (raw.includes(':') && !raw.toLowerCase().startsWith('role:'))) continue;
    if (raw.toLowerCase() === 'role:' || raw.toLowerCase() === 'role') continue;
    const key = raw.toLowerCase();
    if (!seen.has(key)) {
      seen.add(key);
      out.push(raw);
    }
    i += raw.length;
  }
  return Object.freeze(out);
}

const MENTION_ICON_AGENT = 'bot';
const MENTION_ICON_ROLE = 'inbox';
const MENTION_ICON_HUMAN = 'user';

/** Canonicalized `@` mention principal produced by `normalizeMentionPrincipal`. */
export interface NormalizedMentionPrincipal {
  readonly kind: 'agent' | 'role';
  readonly id: string;
  readonly token: string;
}

/** Normalizes `foo`, `@foo`, `@@foo`, `agent:foo`, `@agent:foo`, `role:r`, `@role:r` into one canonical target. */
export function normalizeMentionPrincipal(
  rawId: string,
  kindHint?: 'agent' | 'role',
): NormalizedMentionPrincipal | null {
  let s = rawId.trim().replace(/^(?:@+|mention:)+/i, '').trim();
  if (!s) return null;
  if (kindHint === 'role' || /^role:/i.test(s)) {
    const role = s.replace(/^(?:@+|role:)+/i, '').trim().toLowerCase();
    return role ? { kind: 'role', id: role, token: `role:${role}` } : null;
  }
  s = s.replace(/^(?:@+|agent:)+/i, '').trim();
  if (!s) return null;
  if (/^role:/i.test(s)) {
    const role = s.replace(/^(?:@+|role:)+/i, '').trim().toLowerCase();
    return role ? { kind: 'role', id: role, token: `role:${role}` } : null;
  }
  return { kind: 'agent', id: s, token: s };
}

/** Returns the canonical `@<handle> ` omnibox prefill for a routable agent detail param, or `''`. */
export function resolveAgentMentionPrefill(rawAgent: string): string {
  const norm = normalizeMentionPrincipal(rawAgent);
  if (!norm || norm.kind !== 'agent' || norm.token.includes(':') || /^(?:system|store)$/i.test(norm.token)) return '';
  return extractMentions(`@${norm.token}`)[0] === norm.token ? `@${norm.token} ` : '';
}

function hasSpecificMentionStatus(c: MentionCandidate): boolean {
  const st = c.status?.trim().toLowerCase() ?? '';
  return st.length > 0 && st !== 'online';
}

function preferMentionCandidate(a: MentionCandidate, b: MentionCandidate): boolean {
  const aSpec = hasSpecificMentionStatus(a);
  const bSpec = hasSpecificMentionStatus(b);
  if (aSpec !== bSpec) return aSpec;
  if (a.online !== undefined && b.online === undefined) return true;
  if (b.online !== undefined && a.online === undefined) return false;
  if (a.online !== b.online) return a.online === true;
  return Boolean(a.status?.trim()) && !b.status?.trim();
}

/** Collapses duplicate/unnormalized mention candidates by canonical principal, merging best live metadata. */
export function normalizeMentionCandidates(
  candidates: readonly MentionCandidate[],
): readonly MentionCandidate[] {
  const byKey = new Map<string, MentionCandidate>();
  for (const raw of candidates) {
    if (!raw || typeof raw.id !== 'string') continue;
    const norm = normalizeMentionPrincipal(raw.id, raw.kind === 'role' ? 'role' : 'agent');
    if (!norm) continue;
    const role = norm.kind === 'role' ? norm.id : (raw.role?.trim() ?? '');
    const status = raw.status?.trim() ?? '';
    const next: MentionCandidate = {
      id: norm.token,
      kind: norm.kind,
      ...(role ? { role } : {}),
      ...(typeof raw.online === 'boolean' ? { online: raw.online } : {}),
      ...(status ? { status } : {}),
    };
    const key = norm.token.toLowerCase();
    const prev = byKey.get(key);
    if (!prev) {
      byKey.set(key, next);
      continue;
    }
    const [win, lose] = preferMentionCandidate(next, prev) ? [next, prev] : [prev, next];
    const mergedRole = win.role || lose.role;
    const mergedStatus = win.status || lose.status;
    const mergedOnline = win.online ?? lose.online;
    byKey.set(key, {
      id: prev.id,
      kind: norm.kind,
      ...(mergedRole ? { role: mergedRole } : {}),
      ...(mergedOnline !== undefined ? { online: mergedOnline } : {}),
      ...(mergedStatus ? { status: mergedStatus } : {}),
    });
  }
  return Object.freeze([...byKey.values()]);
}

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

export function parseSlashCommand(text: string): ParsedSlashCommand | null {
  if (!text.startsWith('/') || text.includes('\n')) return null;
  const body = text.slice(1);
  if (body.startsWith('/')) return null;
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

function clampDraftText(text: string): string {
  if (utf8.encode(text).byteLength <= MAX_DRAFT_BYTES) return text;
  let hi = Math.min(text.length, MAX_DRAFT_BYTES);
  while (hi > 0 && utf8.encode(text.slice(0, hi)).byteLength > MAX_DRAFT_BYTES) {
    hi = Math.max(0, hi - 512);
  }
  return text.slice(0, hi);
}

function isDraftEmpty(d: OmniboxDraft): boolean {
  return d.text.length === 0 && d.attachments.length === 0;
}

export function normalizeDraft(raw: unknown): OmniboxDraft | null {
  if (!raw || typeof raw !== 'object') return null;
  const r = raw as Record<string, unknown>;
  if (typeof r['text'] !== 'string') return null;
  const text = clampDraftText(r['text']);
  const atts: OmniboxAttachment[] = [];
  if (Array.isArray(r['attachments'])) {
    for (const a of r['attachments']) {
      if (!a || typeof a !== 'object') continue;
      const ar = a as Record<string, unknown>;
      if (typeof ar['blobId'] === 'string' && ar['blobId'] && typeof ar['name'] === 'string') {
        atts.push({
          blobId: ar['blobId'],
          name: ar['name'],
          mime: typeof ar['mime'] === 'string' ? ar['mime'] : 'application/octet-stream',
          size: typeof ar['size'] === 'number' && Number.isFinite(ar['size']) ? Math.max(0, ar['size']) : 0,
        });
      }
    }
  }
  const selStart = typeof r['selectionStart'] === 'number' && Number.isFinite(r['selectionStart'])
    ? Math.max(0, Math.min(text.length, Math.trunc(r['selectionStart'])))
    : text.length;
  const selEnd = typeof r['selectionEnd'] === 'number' && Number.isFinite(r['selectionEnd'])
    ? Math.max(selStart, Math.min(text.length, Math.trunc(r['selectionEnd'])))
    : selStart;
  const updatedMs = typeof r['updatedMs'] === 'number' && Number.isFinite(r['updatedMs']) ? r['updatedMs'] : 0;
  const draft: OmniboxDraft = { text, attachments: Object.freeze(atts), selectionStart: selStart, selectionEnd: selEnd, updatedMs };
  return isDraftEmpty(draft) ? null : Object.freeze(draft);
}

/** Merges saved draft text cleanly when a failed message is restored without clobbering newer input. */
export function mergeRestoredDraft(existing: OmniboxDraft, body: string, attachments: readonly OmniboxAttachment[], nowMs = Date.now()): OmniboxDraft {
  const joined = existing.text.trim().length > 0 && body.length > 0
    ? `${existing.text}\n${body}`
    : (existing.text.trim().length > 0 ? existing.text : body);
  const text = clampDraftText(joined);
  const seen = new Set(existing.attachments.map((a) => a.blobId));
  const merged = [...existing.attachments, ...attachments.filter((a) => !seen.has(a.blobId))];
  return Object.freeze({
    text,
    attachments: Object.freeze(merged),
    selectionStart: text.length,
    selectionEnd: text.length,
    updatedMs: nowMs,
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
  } else {
    return null;
  }
  const mentions = Array.isArray(r['mentions']) ? r['mentions'].filter((m): m is string => typeof m === 'string') : [];
  const attachments: OmniboxAttachment[] = [];
  if (Array.isArray(r['attachments'])) {
    for (const a of r['attachments']) {
      if (!a || typeof a !== 'object' || Array.isArray(a)) continue;
      const ar = a as Record<string, unknown>;
      if (typeof ar['blobId'] !== 'string' || !ar['blobId'] || typeof ar['name'] !== 'string') continue;
      attachments.push(Object.freeze({
        blobId: ar['blobId'],
        name: ar['name'],
        mime: typeof ar['mime'] === 'string' ? ar['mime'] : 'application/octet-stream',
        size: typeof ar['size'] === 'number' && Number.isFinite(ar['size']) ? Math.max(0, ar['size']) : 0,
      }));
    }
  }
  return Object.freeze({
    clientOpId,
    target,
    body: r['body'],
    mentions: Object.freeze(mentions),
    attachments: Object.freeze(attachments),
    createdMs,
    status,
    ...(error !== undefined ? { error } : {}),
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
  let saveTimer: ReturnType<typeof setTimeout> | undefined;

  for (const [k, v] of Object.entries(persistence.loadSync())) {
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
    if (opts.isKeyLocked?.(key)) return;
    const cur = map.get(key);
    if (!incoming || isDraftEmpty(incoming)) {
      if (cur) {
        map.delete(key);
        opts.onRemoteUpdate?.(key, EMPTY_DRAFT);
      }
      return;
    }
    if (!cur || incoming.updatedMs >= cur.updatedMs) {
      map.set(key, incoming);
      evict();
      opts.onRemoteUpdate?.(key, incoming);
    }
  });

  return {
    get: (key) => map.get(key) ?? EMPTY_DRAFT,
    set(key, draft) {
      const norm = normalizeDraft(draft);
      if (!norm) {
        if (map.delete(key)) {
          flushPersist();
          persistence.broadcast?.(key, null);
        }
        return;
      }
      if (!map.has(key)) {
        map.set(key, norm);
        evict();
      } else {
        map.set(key, norm);
      }
      schedulePersist();
      persistence.broadcast?.(key, norm);
    },
    clear(key) {
      if (map.delete(key)) {
        flushPersist();
        persistence.broadcast?.(key, null);
      }
    },
    snapshot,
    setLimit(next) {
      limit = Math.max(1, Math.min(DEFAULT_DRAFT_LIMIT, Math.trunc(next)));
      const before = map.size;
      evict();
      if (map.size !== before) flushPersist();
    },
    async hydrateAsync(activeFocusedKey) {
      const loaded = await persistence.loadAsync?.();
      if (!loaded) return;
      const locked = activeFocusedKey();
      let changed = false;
      for (const [k, raw] of Object.entries(loaded)) {
        if (k === locked) continue;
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
      }
    },
    dispose() {
      if (saveTimer !== undefined) flushPersist();
      offRemote?.();
    },
  };
}

export const draftBlobPinRef = (draftKey: string): string => `draft:${draftKey}`;

function isUnackedBlobUploadFor(entry: OutboxEntry, blobId: string): boolean {
  if (entry.action?.kind !== ACTION_BLOB_UPLOAD || entry.status === 'acked') return false;
  return entry.action.payload['blobId'] === blobId || (entry.blobRefs?.includes(blobId) ?? false);
}

/** Finds unacked `blob.upload` op IDs and matching pinned blob IDs for `blobIds`. */
export function findPendingBlobUploads(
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
export async function ensureBlobUploadOp(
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
  const rec = err as { readonly name?: unknown; readonly status?: unknown; readonly message?: unknown };
  if (rec.name === 'AbortError') return false;
  if (typeof rec.status === 'number') {
    return rec.status === 0 || rec.status === 408 || rec.status === 429 || rec.status >= 500;
  }
  if (err instanceof TypeError) return true;
  const msg = typeof rec.message === 'string' ? rec.message : '';
  return /network|failed to fetch|offline|load failed/i.test(msg);
}

/** Outbox executor for content-addressed `blob.upload` actions (verifies `res.id === sha256`). */
export function createBlobUploadExecutor(opts: {
  readonly uploadBlob: (file: File) => Promise<OmniboxAttachment>;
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
      const uploaded = await opts.uploadBlob(file);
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
  },
): Promise<OutboxEntry> {
  const clientOpId = input.clientOpId?.trim() || mintClientOpId();
  const outbox = state.outbox.peek();
  const { opIds, blobRefs } = findPendingBlobUploads(outbox, input.attachments.map((a) => a.blobId));
  const deps = new Set<string>(opIds);
  const replyTo = input.target.kind === 'thread' ? input.target.threadId.trim() : '';
  const normCh = (input.channel ?? '').trim().toLowerCase().replace(/^channel:/, '').replace(/^#/, '');
  for (const e of outbox) {
    if (e.clientOpId === clientOpId || e.status === 'acked') continue;
    if (replyTo) {
      if (e.clientOpId === replyTo || `msg-${e.clientOpId}` === replyTo) deps.add(e.clientOpId);
      else if (e.ops.some((op) => 'PutNode' in op && op.PutNode.id === replyTo)) deps.add(e.clientOpId);
    }
    if (normCh && normCh !== 'main' && e.action?.kind === 'channel.create') {
      const name = typeof e.action.payload['name'] === 'string' ? e.action.payload['name'].trim().toLowerCase() : '';
      if (name === normCh) deps.add(e.clientOpId);
    }
  }
  const targetJson: JsonObject = input.target.kind === 'thread'
    ? { kind: 'thread', threadId: input.target.threadId, shortId: input.target.shortId }
    : { kind: 'omni' };
  const attJson: JsonObject[] = input.attachments.map((a) => ({
    blobId: a.blobId,
    name: a.name,
    mime: a.mime,
    size: a.size,
  }));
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
        ...(normCh && normCh !== 'main' ? { channel: normCh } : {}),
      },
    },
    label: input.body.trim().slice(0, 60) || 'Message',
  });
}

/** Outbox executor for fallback `reply.send` actions (`POST /api/reply`). */
export function createReplySendExecutor(opts: {
  readonly commit: (record: OutboxRecord) => Promise<CommitReplyOutcome>;
  readonly getLastSeq: () => number;
  readonly onCommitted?: (record: OutboxRecord, messageId: string) => void;
  readonly onFailed?: (record: OutboxRecord) => void;
}): OutboxActionExecutor {
  return async (entry): Promise<TransportCommitResult> => {
    const rec = normalizeReplyPayload(entry.clientOpId, entry.action?.payload, entry.createdAt, 'sending');
    if (!rec) return { ok: false, kind: 'validation', message: 'Invalid reply.send payload.' };
    let res: CommitReplyOutcome;
    try {
      res = await opts.commit(rec);
    } catch (err) {
      return {
        ok: false,
        kind: 'network',
        message: err instanceof Error ? err.message : 'Network error',
        sent: true,
      };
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
  readonly contextPrefill?: ReadonlySignal<string>;
  readonly chipDismissed: Signal<boolean>;
  readonly drafts: DraftStore;
  readonly offline?: ReadonlySignal<boolean>;
  readonly dispatcher: Dispatcher;
  readonly keyEngine: KeyEngine;
  readonly state: UiState;
  readonly slashAliases: readonly SlashAliasSpec[];
  readonly isPluginDisabled?: (plugin: string) => boolean;
  readonly getMentionCandidates: () => readonly MentionCandidate[];
  readonly extraProviders: ReadonlySignal<readonly OmniboxProvider[]>;
  readonly attachmentSources?: ReadonlySignal<readonly OmniboxAttachmentSource[]>;
  readonly attachmentClient?: OmniboxAttachmentClient;
  readonly uploadAttachment: (file: File, draftKey?: string) => Promise<OmniboxAttachment>;
  readonly onRemoveAttachment?: (att: OmniboxAttachment, draftKey: string) => void;
  readonly onPrepareSendAttachments?: (atts: readonly OmniboxAttachment[], draftKey: string) => Promise<void>;
  readonly onSentAttachments?: (atts: readonly OmniboxAttachment[], draftKey: string) => void;
  readonly onRestoreAttachments?: (atts: readonly OmniboxAttachment[], draftKey: string) => void;
  readonly jumpToChat: (threadId?: string) => void;
  readonly signal: AbortSignal;
}

export interface MountedWorkbenchOmnibox {
  readonly target: ReadonlySignal<WorkbenchOmniboxTarget>;
  readonly element: ImpOmnibox;
  focus(selectIfFocused?: boolean): void;
  insertMention(handle: string): void;
  restoreDraft(target: WorkbenchOmniboxTarget, body: string, attachments: readonly OmniboxAttachment[]): void;
  getDraftValue(): string;
  flushActiveDraft(): void;
  isKeyFocused(key: string): boolean;
  syncRemoteDraft(key: string): void;
}

export function mountWorkbenchOmnibox(hostEl: HTMLElement, opts: WorkbenchOmniboxOptions): MountedWorkbenchOmnibox {
  defineOmnibox();
  defineBadge();
  defineIcon();

  const doc = hostEl.ownerDocument;
  const unbindHost = bindOmniboxHost({
    dispatcher: opts.dispatcher,
    keyEngine: opts.keyEngine,
    state: opts.state,
    signal: opts.signal,
  });
  opts.signal.addEventListener('abort', unbindHost, { once: true });

  const target = computed(() => resolveOmniboxTarget(opts.thread.value, opts.chipDismissed.value));
  const wrap = doc.createElement('div');
  wrap.className = 'imp-wb-omnibox';
  wrap.dataset['widget'] = 'workbench.omnibox';

  const box = doc.createElement('imp-omnibox') as ImpOmnibox;
  box.id = 'workbench-omnibox';
  box.mode = 'dock';
  box.setAttribute('aria-label', 'Omnibox');

  const meta = doc.createElement('div');
  meta.className = 'imp-wb-omnibox-meta';
  meta.hidden = true;

  const filesEl = doc.createElement('div');
  filesEl.className = 'imp-wb-omnibox-files';
  filesEl.dataset['part'] = 'attachments';
  filesEl.hidden = true;

  const hintEl = doc.createElement('span');
  hintEl.className = 'imp-wb-omnibox-hint';
  hintEl.dataset['part'] = 'command-hint';
  hintEl.setAttribute('role', 'status');
  hintEl.hidden = true;

  const queueBadge = doc.createElement('imp-badge') as ImpBadge;
  queueBadge.className = 'imp-wb-omnibox-queue';
  queueBadge.dataset['part'] = 'offline-queue';
  queueBadge.size = 'sm';
  queueBadge.tone = 'warn';
  queueBadge.hidden = true;

  meta.append(filesEl, hintEl, queueBadge);
  wrap.append(box, meta);
  hostEl.replaceChildren(wrap);

  let activeKey = targetKey(target.peek());
  let attachments: OmniboxAttachment[] = [];
  let savedSel: [number, number] = [0, 0];
  let preSlashText: string | null = null;
  let activePrefill = '';
  let lastContextPrefill = '';
  let syncingTarget = false;

  const aliasMap = new Map<string, SlashAliasSpec>();
  for (const a of opts.slashAliases) aliasMap.set(a.slash.toLowerCase(), a);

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

  const sendBtn = box.querySelector<HTMLButtonElement>('[data-part="send"]');
  const syncSendForAttachments = (): void => {
    if (!sendBtn) return;
    if (box.value.trim().length > 0) return;
    const ready = !box.loading && attachments.length > 0 && !box.popupOpen;
    if (sendBtn.disabled === ready) sendBtn.disabled = !ready;
    if (sendBtn.hasAttribute('data-ready') !== ready) sendBtn.toggleAttribute('data-ready', ready);
  };

  const renderAttachments = (): void => {
    filesEl.replaceChildren();
    for (const att of attachments) {
      const chip = doc.createElement('imp-badge') as ImpBadge;
      chip.className = 'imp-wb-attach-chip';
      chip.dataset['part'] = 'attachment-chip';
      chip.dataset['blobId'] = att.blobId;
      chip.size = 'sm';
      chip.tone = 'neutral';
      chip.title = att.size > 0 ? `${att.name} (${formatAttachmentSize(att.size)})` : att.name;
      const label = doc.createElement('span');
      label.className = 'imp-wb-attach-chip-label';
      label.textContent = att.name;
      chip.append(label);
      const rm = doc.createElement('button');
      rm.type = 'button';
      rm.className = 'imp-wb-chip-remove';
      rm.dataset['part'] = 'attachment-remove';
      rm.setAttribute('aria-label', `Remove ${att.name}`);
      rm.textContent = '\u00d7';
      rm.addEventListener('click', () => {
        const key = activeKey;
        attachments = attachments.filter((x) => x.blobId !== att.blobId);
        renderAttachments();
        saveCurrentDraft();
        opts.onRemoveAttachment?.(att, key);
      });
      chip.append(rm);
      filesEl.append(chip);
    }
    filesEl.hidden = attachments.length === 0;
    syncMetaVisibility();
    syncSendForAttachments();
  };

  const appendAttachment = (uploaded: OmniboxAttachment, originKey = activeKey): void => {
    if (activeKey === originKey) {
      if (!attachments.some((x) => x.blobId === uploaded.blobId)) {
        attachments = [...attachments, uploaded];
        renderAttachments();
        saveCurrentDraft();
      }
      return;
    }
    const existing = opts.drafts.get(originKey);
    if (existing.attachments.some((x) => x.blobId === uploaded.blobId)) return;
    opts.drafts.set(originKey, {
      ...existing,
      attachments: Object.freeze([...existing.attachments, uploaded]),
      updatedMs: Date.now(),
    });
  };

  const isTransientCommand = (val: string): boolean =>
    parseSlashCommand(val) !== null || (val.startsWith('?') && !val.includes('\n'));

  const currentProseText = (): string => {
    const val = box.value;
    if (isTransientCommand(val)) return preSlashText ?? '';
    return val;
  };

  const desiredPrefill = (): string => opts.contextPrefill?.peek() ?? '';
  const isUntouchedPrefill = (text = box.value): boolean =>
    activePrefill.length > 0 && text === activePrefill && attachments.length === 0;

  const setPrefillValue = (prefill: string): void => {
    activePrefill = prefill;
    preSlashText = null;
    savedSel = [prefill.length, prefill.length];
    if (box.value !== prefill) box.value = prefill;
    wrap.dataset['commandMode'] = 'false';
    setHint('');
  };

  const syncContextPrefill = (nextPrefill: string, force = false): void => {
    if (!force && nextPrefill === lastContextPrefill) return;
    lastContextPrefill = nextPrefill;
    if (attachments.length === 0 && (box.value.length === 0 || isUntouchedPrefill())) {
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
    const selStart = transient ? savedSel[0] : (inp?.selectionStart ?? text.length);
    const selEnd = transient ? savedSel[1] : (inp?.selectionEnd ?? selStart);
    savedSel = [selStart, selEnd];
    if ((text.length === 0 && attachments.length === 0) || isUntouchedPrefill(text)) {
      opts.drafts.clear(activeKey);
      return;
    }
    opts.drafts.set(activeKey, {
      text,
      attachments,
      selectionStart: selStart,
      selectionEnd: selEnd,
      updatedMs: Date.now(),
    });
  };

  const loadDraftForKey = (key: string): void => {
    const d = opts.drafts.get(key);
    syncingTarget = true;
    try {
      activePrefill = '';
      preSlashText = null;
      attachments = [...d.attachments];
      savedSel = [d.selectionStart, d.selectionEnd];
      box.value = d.text;
      const inp = box.inputElement;
      if (inp && doc.activeElement === inp) {
        inp.setSelectionRange(d.selectionStart, d.selectionEnd);
      }
      wrap.dataset['commandMode'] = 'false';
      setHint('');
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

  const THEME_STEP_CHOICES: readonly { readonly value: string; readonly desc: string }[] = [
    { value: 'default', desc: 'Default crisp theme' },
    { value: 'warm-paper', desc: 'Warm Paper editorial theme' },
    { value: 'terminal', desc: 'Terminal monospace theme' },
    { value: 'terminal-one-dark', desc: 'Terminal One Dark monospace theme (default)' },
    { value: 'light', desc: 'Light color scheme' },
    { value: 'dark', desc: 'Dark color scheme' },
    { value: 'system', desc: 'Follow OS color scheme' },
  ];

  const FOCUS_STEP_CHOICES: readonly { readonly target: string; readonly desc: string }[] = [
    { target: 'chat', desc: 'Focus Omni-Chat stream' },
    { target: 'quota', desc: 'Focus Quota & Models view' },
    { target: 'guardrails', desc: 'Focus Shared-Slot Guardrails' },
    { target: 'agents', desc: 'Focus Agents roster' },
    { target: 'settings', desc: 'Focus Settings view' },
    { target: 'omnibox', desc: 'Focus Omnibox input' },
  ];

  const MOTION_STEP_CHOICES: readonly { readonly value: string; readonly desc: string }[] = [
    { value: 'system', desc: 'Follow OS reduced-motion setting' },
    { value: 'reduce', desc: 'Collapse animations to instant transitions' },
    { value: 'full', desc: 'Enable full 120 Hz compositor motion' },
  ];

  const slashProvider: OmniboxProvider = {
    id: 'workbench.omnibox.slash',
    triggers: ['?', '/'],
    query: ({ trigger, query }) => {
      const trimmed = query.trim();
      const hasSpace = /\s/.test(query);
      const sp = trimmed.search(/\s/);
      const head = (sp < 0 ? trimmed : trimmed.slice(0, sp)).toLowerCase();
      const arg = sp < 0 ? '' : trimmed.slice(sp + 1).trim();
      const items: OmniboxItem[] = [];
      if (trigger === '/' && hasSpace && head === 'theme') {
        const aq = arg.toLowerCase();
        for (const ch of THEME_STEP_CHOICES) {
          if (aq && !ch.value.includes(aq) && !ch.desc.toLowerCase().includes(aq)) continue;
          items.push({
            id: `slash:theme:${ch.value}`,
            label: `/theme ${ch.value}`,
            description: ch.desc,
            commandId: 'workbench.theme.set',
            args: { value: ch.value },
            category: 'Appearance',
            icon: 'sun',
            scoreBoost: ch.value.startsWith(aq) ? 260 : 120,
          });
        }
        return items;
      }
      if (trigger === '/' && hasSpace && head === 'focus') {
        const aq = arg.toLowerCase();
        for (const ch of FOCUS_STEP_CHOICES) {
          if (aq && !ch.target.includes(aq) && !ch.desc.toLowerCase().includes(aq)) continue;
          items.push({
            id: `slash:focus:${ch.target}`,
            label: `/focus ${ch.target}`,
            description: ch.desc,
            commandId: 'workbench.focus.set',
            args: { target: ch.target },
            category: 'Navigation',
            icon: 'eye',
            scoreBoost: ch.target.startsWith(aq) ? 260 : 120,
          });
        }
        return items;
      }
      if (trigger === '/' && hasSpace && head === 'motion') {
        const aq = arg.toLowerCase();
        for (const ch of MOTION_STEP_CHOICES) {
          if (aq && !ch.value.includes(aq) && !ch.desc.toLowerCase().includes(aq)) continue;
          items.push({
            id: `slash:motion:${ch.value}`,
            label: `/motion ${ch.value}`,
            description: ch.desc,
            commandId: 'workbench.motion.set',
            args: { value: ch.value },
            category: 'Appearance',
            icon: 'refresh-cw',
            scoreBoost: ch.value.startsWith(aq) ? 260 : 120,
          });
        }
        return items;
      }
      const exactSlashMode = trigger === '/';
      for (const spec of opts.slashAliases) {
        if (spec.requiresPlugin && opts.isPluginDisabled?.(spec.requiresPlugin)) continue;
        if (exactSlashMode && hasSpace && spec.slash !== head) continue;
        const parsed = exactSlashMode && arg && spec.parseArgs ? spec.parseArgs(arg) : undefined;
        if (exactSlashMode && arg && !spec.parseArgs) continue;
        if (exactSlashMode && arg && parsed === null) continue;
        if ((!exactSlashMode || !arg) && (spec.slash === 'theme' || spec.slash === 'focus' || spec.slash === 'motion')) {
          items.push({
            id: `slash:${spec.slash}`,
            label: `/${spec.slash}`,
            description: spec.description,
            insertText: `/${spec.slash} `,
            category: spec.slash === 'focus' ? 'Navigation' : 'Appearance',
            icon: spec.icon ?? (spec.slash === 'focus' ? 'eye' : 'sun'),
            keywords: [spec.slash, spec.title, spec.description],
            scoreBoost: spec.slash === head ? 240 : 80,
            onSelect: () => openCommandStep(`/${spec.slash} `),
          });
          continue;
        }
        items.push({
          id: `slash:${spec.slash}${exactSlashMode && arg ? `:${arg}` : ''}`,
          label: `/${spec.slash}${exactSlashMode && arg ? ` ${arg}` : ''}`,
          description: spec.description,
          commandId: spec.commandId,
          category: 'Commands',
          icon: spec.icon ?? 'terminal',
          keywords: [spec.slash, spec.title, spec.description],
          scoreBoost: spec.slash === head ? 240 : 80,
          ...(parsed ? { args: parsed } : {}),
        });
      }
      return items;
    },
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
        if (Array.isArray(res)) {
          const norm = res.map(normalizeMentionOmniboxItem);
          recordPluginMentionKeys(ctx.signal, norm);
          return norm;
        }
        if (res && 'then' in res && typeof res.then === 'function') {
          return res.then((late) => (Array.isArray(late) ? late.map(normalizeMentionOmniboxItem) : late));
        }
        return res;
      },
    };
  };

  const mentionProvider: OmniboxProvider = {
    id: 'workbench.omnibox.mentions',
    triggers: ['@'],
    query: ({ query, signal }) => {
      const q = query.trim().replace(/^@+/, '').toLowerCase();
      const roleOnly = q.startsWith('role:');
      const roleSub = roleOnly ? q.slice(5) : q;
      const all = normalizeMentionCandidates(opts.getMentionCandidates());
      const liveByRole = new Map<string, number>();
      for (const c of all) {
        if (c.kind === 'agent' && c.role && c.online !== false) {
          const rk = c.role.toLowerCase();
          liveByRole.set(rk, (liveByRole.get(rk) ?? 0) + 1);
        }
      }
      const skip = lastPluginMentionSignal === signal ? lastPluginMentionKeys : null;
      const tierOf = (c: MentionCandidate): number => (c.kind === 'role' ? 2 : c.online !== false ? 0 : 1);
      const scored: Array<{ readonly c: MentionCandidate; readonly sc: number }> = [];
      for (const c of all) {
        if (skip?.has(c.id.toLowerCase())) continue;
        if (roleOnly && c.kind !== 'role') continue;
        const roleName = c.role ?? (c.kind === 'role' ? c.id.slice(5) : '');
        const sc = c.kind === 'role'
          ? (roleOnly
              ? scoreMentionMatch(roleName, '', roleSub)
              : Math.max(scoreMentionMatch(roleName, '', q), q && 'role:'.startsWith(q) ? 60 : -1))
          : scoreMentionMatch(c.id, roleName, q);
        if (sc >= 0) scored.push({ c, sc });
      }
      return scored
        .sort((a, b) => tierOf(a.c) - tierOf(b.c) || b.sc - a.sc || a.c.id.localeCompare(b.c.id))
        .map(({ c, sc }): OmniboxItem => {
          const isRole = c.kind === 'role';
          const roleName = c.role ?? (isRole ? c.id.slice(5) : '');
          const liveCount = isRole ? (liveByRole.get(roleName.toLowerCase()) ?? 0) : 0;
          const desc = isRole
            ? (liveCount > 0 ? `Role \u00b7 ${liveCount} online` : 'Role')
            : [c.role, c.status ?? (c.online === false ? 'offline' : 'online')].filter(Boolean).join(' \u00b7 ');
          const tierBase = isRole ? 100 : c.online !== false ? 1_300 : 700;
          return {
            id: isRole ? c.id : `agent:${c.id}`,
            label: `@${c.id}`,
            description: desc,
            category: isRole ? 'Roles' : (c.online === false ? 'Offline' : 'Online'),
            insertText: `@${c.id} `,
            icon: isRole ? MENTION_ICON_ROLE : MENTION_ICON_AGENT,
            keywords: roleName ? [c.id, roleName] : [c.id],
            scoreBoost: tierBase + sc * 5,
          };
        });
    },
  };

  const syncProviders = (): void => {
    const extra = opts.extraProviders.value;
    const mentions = opts.getMentionCandidates();
    const swarmOff = Boolean(opts.isPluginDisabled?.('swarm'));
    untrack(() => {
      const hasPluginMentions = extra.some((p) => p.triggers?.includes('@'));
      const wrappedExtra = hasPluginMentions ? extra.map(wrapMentionProvider) : extra;
      const swarmDisabled = swarmOff && mentions.length === 0;
      box.providers = (hasPluginMentions && mentions.length === 0) || swarmDisabled
        ? [slashProvider, ...wrappedExtra]
        : [slashProvider, ...wrappedExtra, mentionProvider];
    });
  };

  const applyTargetUi = (t: WorkbenchOmniboxTarget, nextPrefill: string): void => {
    const key = targetKey(t);
    const changed = key !== activeKey;
    if (changed) {
      saveCurrentDraft();
      activeKey = key;
    }
    syncingTarget = true;
    try {
      box.target = null;
      box.placeholder = t.kind === 'thread' ? THREAD_PLACEHOLDER : OMNI_PLACEHOLDER;
      wrap.dataset['targetKind'] = t.kind;
      wrap.dataset['targetKey'] = key;
    } finally {
      syncingTarget = false;
    }
    if (changed) loadDraftForKey(key);
    syncContextPrefill(nextPrefill, changed);
  };

  // Initial synchronous 0-RTT draft restore + contextual prefill.
  loadDraftForKey(activeKey);
  applyTargetUi(target.peek(), desiredPrefill());

  const stopTarget = effect(() => {
    const t = target.value;
    const prefill = opts.contextPrefill?.value ?? '';
    untrack(() => applyTargetUi(t, prefill));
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
  }, { once: true });

  box.addEventListener('imp-input', () => {
    if (syncingTarget) return;
    const val = box.value;
    if (isTransientCommand(val)) {
      if (preSlashText === null) preSlashText = opts.drafts.get(activeKey).text || activePrefill;
      wrap.dataset['commandMode'] = 'true';
      setHint('');
      return;
    }
    if (val !== activePrefill) activePrefill = '';
    preSlashText = null;
    wrap.dataset['commandMode'] = 'false';
    setHint('');
    saveCurrentDraft();
  }, { signal: opts.signal });

  box.addEventListener('imp-select', (ev: Event) => {
    const trig = (ev as CustomEvent<{ trigger?: string }>).detail?.trigger;
    if (trig === '?' || trig === '/') {
      preSlashText = null;
      wrap.dataset['commandMode'] = 'false';
      setHint('');
    }
  }, { signal: opts.signal });

  const runDirectSlash = async (slash: ParsedSlashCommand): Promise<boolean> => {
    if (!slash.name) return false;
    const spec = aliasMap.get(slash.name);
    if (spec) {
      const args = spec.parseArgs ? spec.parseArgs(slash.arg) : (slash.arg ? null : undefined);
      if (args !== null) {
        const restore = preSlashText ?? opts.drafts.get(activeKey).text;
        preSlashText = null;
        box.dispatchEvent(new CustomEvent('imp-before-submit', { bubbles: false }));
        box.value = restore;
        wrap.dataset['commandMode'] = 'false';
        setHint('');
        const res = await opts.dispatcher.dispatch(spec.commandId, args, { source: 'omnibox', target: box });
        return res.ok;
      }
    }
    if (!slash.arg && opts.dispatcher.resolveCommand(slash.name, box)) {
      const restore = preSlashText ?? opts.drafts.get(activeKey).text;
      preSlashText = null;
      if (slash.name !== 'speech2text.toggle') {
        box.dispatchEvent(new CustomEvent('imp-before-submit', { bubbles: false }));
      }
      box.value = restore;
      wrap.dataset['commandMode'] = 'false';
      setHint('');
      const res = await opts.dispatcher.dispatch(slash.name, undefined, { source: 'omnibox', target: box });
      return res.ok;
    }
    const nlHint = prefersEnterNewline(doc.defaultView) ? 'Enter' : 'Shift+Enter';
    setHint(`Unknown command ${slash.raw} \u2014 ${nlHint} for newline or leading space to send literally`);
    return false;
  };

  // Capture Enter on unrecognized /command (leak guard) and attachment-only submit.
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
    inp.addEventListener('blur', () => { focusFromPointer = false; }, { signal: opts.signal });
    inp.addEventListener('focus', () => {
      const byPointer = focusFromPointer;
      focusFromPointer = false;
      if (!byPointer && isUntouchedPrefill()) inp.setSelectionRange(box.value.length, box.value.length);
    }, { signal: opts.signal });

    let inpComposing = false;
    inp.addEventListener('compositionstart', () => { inpComposing = true; }, { signal: opts.signal });
    inp.addEventListener('compositionend', () => { inpComposing = false; }, { signal: opts.signal });
    inp.addEventListener('keydown', (ev: KeyboardEvent) => {
      if (isImeComposing(ev, inpComposing)) return;
      const plain = !ev.ctrlKey && !ev.metaKey && !ev.altKey && !ev.shiftKey;
      const action = resolveEnterKeyAction(ev, { enterNewline: prefersEnterNewline(doc.defaultView), composing: inpComposing });
      if (ev.key === 'Enter' && (plain || action === 'submit')) {
        const slash = parseSlashCommand(inp.value);
        if (slash !== null) {
          const spec = aliasMap.get(slash.name);
          const hasExactWithArg = Boolean(spec && slash.arg && spec.parseArgs && spec.parseArgs(slash.arg) !== null);
          const hasSelectedOption = box.popupOpen && inp.hasAttribute('aria-activedescendant');
          if ((hasExactWithArg && (action === 'submit' || box.popupOpen)) || (action === 'submit' && !hasSelectedOption)) {
            ev.preventDefault();
            ev.stopImmediatePropagation();
            void runDirectSlash(slash);
          }
          return;
        }
        if (action === 'submit' && !box.loading && inp.value.trim().length === 0 && attachments.length > 0 && !box.popupOpen) {
          ev.preventDefault();
          ev.stopImmediatePropagation();
          submitMessage('');
        }
      }
    }, { capture: true, signal: opts.signal });

    const handleFiles = async (files: FileList | null): Promise<void> => {
      if (!files || files.length === 0) return;
      const originKey = activeKey;
      for (const file of Array.from(files)) {
        if (file.size > MAX_ATTACHMENT_BYTES) {
          toast({ title: 'Attachment exceeds 2 MiB limit', tone: 'warn', durationMs: 3500, document: doc });
          continue;
        }
        try {
          const uploaded = await opts.uploadAttachment(file, originKey);
          if (opts.signal.aborted) return;
          appendAttachment(uploaded, originKey);
        } catch (err) {
          toast({
            title: 'Attachment upload failed',
            message: err instanceof Error ? err.message : String(err),
            tone: 'danger',
            durationMs: 4000,
            document: doc,
          });
        }
      }
    };

    inp.addEventListener('paste', (ev: ClipboardEvent) => {
      const files = ev.clipboardData?.files;
      if (files && files.length > 0) {
        ev.preventDefault();
        void handleFiles(files);
      }
    }, { signal: opts.signal });

    wrap.addEventListener('dragover', (ev: DragEvent) => {
      if (ev.dataTransfer?.types.includes('Files')) ev.preventDefault();
    }, { signal: opts.signal });

    wrap.addEventListener('drop', (ev: DragEvent) => {
      const files = ev.dataTransfer?.files;
      if (files && files.length > 0) {
        ev.preventDefault();
        void handleFiles(files);
      }
    }, { signal: opts.signal });
  }

  const restoreDraftIntoTarget = (
    restoreTarget: WorkbenchOmniboxTarget,
    body: string,
    atts: readonly OmniboxAttachment[],
  ): void => {
    const key = targetKey(restoreTarget);
    const merged = mergeRestoredDraft(opts.drafts.get(key), body, atts);
    opts.drafts.set(key, merged);
    if (atts.length > 0) opts.onRestoreAttachments?.(atts, key);
    if (key === activeKey) loadDraftForKey(key);
  };

  const attachPicker = mountAttachmentPicker({
    doc,
    wrap,
    box,
    sendBtn,
    sources: opts.attachmentSources,
    client: opts.attachmentClient,
    uploadFallback: (file) => opts.uploadAttachment(file, activeKey),
    getOriginKey: () => activeKey,
    onAttach: (att, originKey) => appendAttachment(att, originKey),
    onAfterAttach: () => {
      box.inputElement?.focus({ preventScroll: true });
    },
    signal: opts.signal,
  });

  if (sendBtn) {
    box.addEventListener('imp-input', syncSendForAttachments, { signal: opts.signal });
    if (typeof MutationObserver === 'function') {
      const sendObs = new MutationObserver(() => {
        if (attachments.length > 0) syncSendForAttachments();
      });
      sendObs.observe(sendBtn, { attributes: true, attributeFilter: ['disabled', 'data-ready'] });
      opts.signal.addEventListener('abort', () => sendObs.disconnect(), { once: true });
    }
    // Capture phase runs ahead of <imp-omnibox>'s attachPress bubble listener, which otherwise
    // swallows clicks while text is empty even when draft attachments are ready to send.
    sendBtn.addEventListener('click', (ev) => {
      if (!box.loading && box.value.trim().length === 0 && attachments.length > 0 && !box.popupOpen) {
        ev.preventDefault();
        ev.stopImmediatePropagation();
        submitMessage('');
      }
    }, { capture: true, signal: opts.signal });
  }

  const submitMessage = (rawValue: string): boolean => {
    const slash = parseSlashCommand(rawValue);
    if (slash !== null) {
      void runDirectSlash(slash);
      return false;
    }
    const trimmed = rawValue.trim();
    if (trimmed.length === 0 && attachments.length === 0) return false;
    box.dispatchEvent(new CustomEvent('imp-before-submit', { bubbles: false }));
    const body = rawValue.startsWith(' /') ? rawValue.slice(1) : trimmed;
    const curTarget = target.peek();
    const curKey = targetKey(curTarget);
    const mentions = extractMentions(body);
    const sentAttachments = [...attachments];

    attachPicker.close(false);
    // Same-frame local clear + optimistic durable outbox commit.
    batch(() => {
      attachments = [];
      savedSel = [0, 0];
      preSlashText = null;
      activePrefill = '';
      opts.drafts.clear(curKey);
    });
    renderAttachments();
    setHint('');
    wrap.dataset['commandMode'] = 'false';

    const onDispatchFailure = (reason: string): void => {
      if (opts.signal.aborted) return;
      restoreDraftIntoTarget(curTarget, body, sentAttachments);
      toast({
        title: `Send failed: ${reason || 'rejected'}`,
        tone: 'danger',
        durationMs: 5000,
        document: doc,
      });
    };

    const sendDispatch = () => opts.dispatcher.dispatch(
      'swarm.message.send',
      {
        body,
        mentions: [...mentions],
        attachments: sentAttachments,
        ...(curTarget.kind === 'thread' ? { replyTo: curTarget.threadId } : {}),
      },
      { source: 'omnibox', target: box },
    );
    const dispatched = sentAttachments.length > 0 && opts.onPrepareSendAttachments
      ? opts.onPrepareSendAttachments(sentAttachments, curKey).then(sendDispatch)
      : sendDispatch();
    void dispatched
      .then((res) => {
        if (!res.ok) {
          onDispatchFailure(res.message);
          return;
        }
        const val = res.value;
        if (typeof val === 'object' && val !== null && (val as Record<string, unknown>)['status'] === 'failed') {
          onDispatchFailure('message rejected');
          return;
        }
        if (sentAttachments.length > 0) opts.onSentAttachments?.(sentAttachments, curKey);
      })
      .catch((err: unknown) => {
        onDispatchFailure(err instanceof Error ? err.message : String(err));
      });

    if (opts.view.peek() !== 'chat') {
      const queuedNow = opts.offline?.peek() === true;
      const label = queuedNow
        ? (curTarget.kind === 'thread' ? 'Queued for Thread' : 'Queued for Chat')
        : (curTarget.kind === 'thread' ? 'Sent to Thread' : 'Sent to Chat');
      toast({
        title: label,
        tone: 'neutral',
        durationMs: 2500,
        action: {
          label: 'View',
          onAction: () => opts.jumpToChat(curTarget.kind === 'thread' ? curTarget.threadId : undefined),
        },
        document: doc,
      });
    }
    // Dismiss soft keyboard cleanly after send (no deferred refocus).
    box.inputElement?.blur();
    if (desiredPrefill()) {
      // Re-apply after <imp-omnibox>'s synchronous post-submit clear without refocusing.
      queueMicrotask(() => {
        if (!opts.signal.aborted && activeKey === curKey && !box.value && isDraftEmpty(opts.drafts.get(curKey))) {
          syncContextPrefill(desiredPrefill(), true);
        }
      });
    }
    return true;
  };

  box.addEventListener('imp-action', (ev: Event) => {
    const detail = (ev as CustomEvent<{ id?: string; value?: string }>).detail;
    if (!detail) return;
    if (detail.id === 'submit') {
      const ok = submitMessage(typeof detail.value === 'string' ? detail.value : box.value);
      if (!ok) ev.preventDefault();
    }
  }, { signal: opts.signal });

  void opts.drafts
    .hydrateAsync(() => {
      const inp = box.inputElement;
      return inp && doc.activeElement === inp && box.value.length > 0 && !isUntouchedPrefill() ? activeKey : null;
    })
    .then(() => {
      if (!opts.signal.aborted && (box.value.length === 0 || isUntouchedPrefill())
          && attachments.length === 0 && !isDraftEmpty(opts.drafts.get(activeKey))) {
        loadDraftForKey(activeKey);
      }
    });

  return {
    target,
    element: box,
    focus(selectIfFocused = true) {
      const el = box.inputElement;
      if (!el) return;
      const already = doc.activeElement === el;
      box.openAndFocus();
      if (already && selectIfFocused && el.value.length > 0) {
        el.select();
      } else {
        const s = Math.min(savedSel[0], el.value.length);
        const e = Math.min(Math.max(s, savedSel[1]), el.value.length);
        el.setSelectionRange(s, e);
      }
    },
    insertMention(handle) {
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
      saveCurrentDraft();
      box.openAndFocus();
      box.inputElement?.setSelectionRange(next.length, next.length);
    },
    restoreDraft(restoreTarget, body, atts) {
      restoreDraftIntoTarget(restoreTarget, body, atts);
    },
    getDraftValue: () => box.value,
    flushActiveDraft: saveCurrentDraft,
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
  };
}

const ATTACHMENT_LIST_LIMIT = 50;
const ATTACHMENT_SEARCH_DEBOUNCE_MS = 120;
const DEFAULT_ATTACHMENT_SOURCE_ORDER = 100;

function isPlainRecord(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null && !Array.isArray(v);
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

/** Parses a server-provided `[[ui.attachment_sources]]` JSON descriptor, returning `null` if invalid. */
export function parseAttachmentSourceDescriptor(raw: unknown): OmniboxAttachmentSource | null {
  if (!isPlainRecord(raw)) return null;
  const plugin = typeof raw['plugin'] === 'string' ? raw['plugin'].trim() : '';
  const id = typeof raw['id'] === 'string' ? raw['id'].trim() : '';
  const label = typeof raw['label'] === 'string' ? raw['label'].trim() : '';
  if (!plugin || !id || !label) return null;
  const browse = raw['browse'] !== false;
  const upload = raw['upload'] === true;
  if (!browse && !upload) return null;
  const key = `${plugin}:${id}`;
  const description = typeof raw['description'] === 'string' && raw['description'].trim()
    ? raw['description'].trim()
    : undefined;
  const icon = typeof raw['icon'] === 'string' && raw['icon'].trim()
    ? raw['icon'].trim()
    : 'file';
  const group = typeof raw['group'] === 'string' && raw['group'].trim()
    ? raw['group'].trim()
    : undefined;
  const accept = typeof raw['accept'] === 'string' && raw['accept'].trim()
    ? raw['accept'].trim()
    : undefined;
  const maxBytes = typeof raw['maxBytes'] === 'number' && Number.isFinite(raw['maxBytes']) && raw['maxBytes'] > 0
    ? Math.min(Math.floor(raw['maxBytes']), MAX_ATTACHMENT_BYTES)
    : MAX_ATTACHMENT_BYTES;
  const order = typeof raw['order'] === 'number' && Number.isFinite(raw['order'])
    ? raw['order']
    : DEFAULT_ATTACHMENT_SOURCE_ORDER;
  return Object.freeze({
    key,
    plugin,
    id,
    label,
    ...(description ? { description } : {}),
    icon,
    ...(group ? { group } : {}),
    browse,
    upload,
    ...(accept ? { accept } : {}),
    maxBytes,
    order,
  });
}

/**
 * Merges declarative manifest attachment sources with UI-contributed sources (UI entries override
 * matching `plugin:id` keys), filters out disabled plugins and groups, and sorts deterministically.
 */
export function mergeAttachmentSources(
  manifestSources: readonly OmniboxAttachmentSource[],
  pluginSources: readonly OmniboxAttachmentSource[],
  disabledPlugins: readonly string[],
): readonly OmniboxAttachmentSource[] {
  const disabled = new Set(disabledPlugins.map((s) => s.trim()).filter(Boolean));
  const byKey = new Map<string, OmniboxAttachmentSource>();
  const consider = (src: OmniboxAttachmentSource, override: boolean): void => {
    if (!src.plugin || !src.id || !src.label) return;
    if (disabled.has(src.plugin)) return;
    if (src.group && disabled.has(src.group)) return;
    const key = `${src.plugin}:${src.id}`;
    if (!override && byKey.has(key)) return;
    byKey.set(key, src.key === key ? src : Object.freeze({ ...src, key }));
  };
  for (const s of manifestSources) consider(s, false);
  for (const s of pluginSources) consider(s, true);
  const out = [...byKey.values()];
  out.sort((a, b) => {
    const oa = a.order ?? DEFAULT_ATTACHMENT_SOURCE_ORDER;
    const ob = b.order ?? DEFAULT_ATTACHMENT_SOURCE_ORDER;
    if (oa !== ob) return oa - ob;
    const la = a.label.toLowerCase();
    const lb = b.label.toLowerCase();
    if (la !== lb) return la < lb ? -1 : 1;
    if (a.plugin !== b.plugin) return a.plugin < b.plugin ? -1 : 1;
    return a.id < b.id ? -1 : (a.id > b.id ? 1 : 0);
  });
  return Object.freeze(out);
}

function createIconEl(doc: Document, name: string | undefined, size: 'sm' | 'md' = 'md'): ImpIcon {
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

interface MountAttachmentPickerOptions {
  readonly doc: Document;
  readonly wrap: HTMLElement;
  readonly box: ImpOmnibox;
  readonly sendBtn: HTMLButtonElement | null;
  readonly sources: ReadonlySignal<readonly OmniboxAttachmentSource[]> | undefined;
  readonly client: OmniboxAttachmentClient | undefined;
  readonly uploadFallback: (file: File) => Promise<OmniboxAttachment>;
  readonly getOriginKey: () => string;
  readonly onAttach: (att: OmniboxAttachment, originKey: string) => void;
  readonly onAfterAttach: () => void;
  readonly signal: AbortSignal;
}

interface AttachmentPickerHandle {
  close(restoreFocus?: boolean): void;
}

function mountAttachmentPicker(opts: MountAttachmentPickerOptions): AttachmentPickerHandle {
  const { doc, wrap, box, sendBtn, signal: rootSignal } = opts;
  const bar = box.querySelector<HTMLElement>('[data-part="bar"]');
  if (!sendBtn || !bar || !opts.sources) {
    return { close: () => {} };
  }
  const sourcesSig = opts.sources;
  const actions = sendBtn.parentElement ?? bar;

  const pickerId = 'workbench-omnibox-attach-picker';
  const attachBtn = doc.createElement('button');
  attachBtn.type = 'button';
  attachBtn.className = 'imp-wb-attach-btn';
  attachBtn.dataset['part'] = 'attach';
  attachBtn.setAttribute('aria-label', 'Attach file or source');
  attachBtn.setAttribute('aria-haspopup', 'dialog');
  attachBtn.setAttribute('aria-expanded', 'false');
  attachBtn.setAttribute('aria-controls', pickerId);
  attachBtn.title = 'Attach';
  attachBtn.hidden = true;
  attachBtn.appendChild(createIconEl(doc, 'paperclip', 'md'));

  const placeAttachBtn = (): void => {
    const micBtn = actions.querySelector<HTMLElement>('[data-part="mic"]');
    const anchor = micBtn && micBtn.parentElement === actions ? micBtn : sendBtn;
    if (attachBtn.parentElement !== actions || attachBtn.nextElementSibling !== anchor) {
      actions.insertBefore(attachBtn, anchor);
    }
  };
  placeAttachBtn();

  if (typeof MutationObserver === 'function') {
    const actionsObs = new MutationObserver(() => placeAttachBtn());
    actionsObs.observe(actions, { childList: true });
    rootSignal.addEventListener('abort', () => actionsObs.disconnect(), { once: true });
  }

  const pickerEl = doc.createElement('div');
  pickerEl.id = pickerId;
  pickerEl.className = 'imp-wb-attach-picker';
  pickerEl.dataset['part'] = 'attach-picker';
  pickerEl.setAttribute('role', 'dialog');
  pickerEl.setAttribute('aria-label', 'Attach');
  pickerEl.setAttribute('popover', 'manual');
  pickerEl.hidden = true;

  const headerEl = doc.createElement('div');
  headerEl.className = 'imp-wb-attach-header';

  const backBtn = doc.createElement('button');
  backBtn.type = 'button';
  backBtn.className = 'imp-wb-attach-icon-btn';
  backBtn.dataset['part'] = 'attach-back';
  backBtn.setAttribute('aria-label', 'Back to attachment sources');
  backBtn.hidden = true;
  backBtn.appendChild(createIconEl(doc, 'arrow-left', 'sm'));

  const titleEl = doc.createElement('span');
  titleEl.className = 'imp-wb-attach-title';
  const titleIcon = createIconEl(doc, 'paperclip', 'sm');
  const titleText = doc.createElement('span');
  titleText.className = 'imp-wb-attach-title-text';
  titleText.dataset['part'] = 'attach-title';
  titleText.textContent = 'Attach';
  titleEl.append(titleIcon, titleText);

  const closeBtn = doc.createElement('button');
  closeBtn.type = 'button';
  closeBtn.className = 'imp-wb-attach-icon-btn';
  closeBtn.dataset['part'] = 'attach-close';
  closeBtn.setAttribute('aria-label', 'Close attachment picker');
  closeBtn.appendChild(createIconEl(doc, 'x', 'sm'));

  headerEl.append(backBtn, titleEl, closeBtn);

  const searchWrap = doc.createElement('div');
  searchWrap.className = 'imp-wb-attach-search-wrap';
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

  const pathBar = doc.createElement('div');
  pathBar.className = 'imp-wb-attach-path';
  pathBar.dataset['part'] = 'attach-path';
  pathBar.hidden = true;
  const upBtn = doc.createElement('button');
  upBtn.type = 'button';
  upBtn.className = 'imp-wb-attach-up';
  upBtn.dataset['part'] = 'attach-up';
  upBtn.setAttribute('aria-label', 'Parent folder');
  upBtn.append(createIconEl(doc, 'arrow-up', 'sm'), doc.createTextNode('Up'));
  const pathLabel = doc.createElement('span');
  pathLabel.className = 'imp-wb-attach-path-label';
  pathBar.append(upBtn, pathLabel);

  const errorEl = doc.createElement('div');
  errorEl.className = 'imp-wb-attach-error';
  errorEl.dataset['part'] = 'attach-error';
  errorEl.setAttribute('role', 'alert');
  errorEl.hidden = true;

  const listEl = doc.createElement('div');
  listEl.className = 'imp-wb-attach-list';
  listEl.dataset['part'] = 'attach-list';
  listEl.setAttribute('role', 'listbox');
  attachKeyboardScrollAnchor(listEl, { signal: rootSignal });

  const footerEl = doc.createElement('div');
  footerEl.className = 'imp-wb-attach-footer';
  footerEl.hidden = true;
  const uploadBtn = doc.createElement('button');
  uploadBtn.type = 'button';
  uploadBtn.className = 'imp-wb-attach-upload-btn';
  uploadBtn.dataset['part'] = 'attach-upload';
  uploadBtn.append(createIconEl(doc, 'upload', 'sm'), doc.createTextNode('Upload from device'));
  footerEl.appendChild(uploadBtn);

  const fileInput = doc.createElement('input');
  fileInput.type = 'file';
  fileInput.multiple = true;
  fileInput.hidden = true;
  fileInput.tabIndex = -1;
  fileInput.dataset['part'] = 'attach-file-input';

  pickerEl.append(headerEl, searchWrap, pathBar, errorEl, listEl, footerEl, fileInput);
  wrap.appendChild(pickerEl);

  let isOpen = false;
  let activeSourceKey: string | null = null;
  let currentPath = '';
  let parentPath: string | null = null;
  let currentQuery = '';
  let busy = false;
  let listSeq = 0;
  let debounceTimer: ReturnType<typeof setTimeout> | undefined;
  let listAc: AbortController | null = null;
  let actionAc: AbortController | null = null;
  let floatAc: AbortController | null = null;
  let floatUpdate: (() => void) | null = null;
  let currentSources: readonly OmniboxAttachmentSource[] = [];

  const getRows = (): HTMLButtonElement[] =>
    Array.from(listEl.querySelectorAll<HTMLButtonElement>('button.imp-wb-attach-row:not(:disabled)'));

  const clearError = (): void => {
    const wasVisible = !errorEl.hidden;
    errorEl.textContent = '';
    errorEl.hidden = true;
    delete errorEl.dataset['errorCode'];
    delete errorEl.dataset['errorReason'];
    if (wasVisible && isOpen) floatUpdate?.();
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
    floatUpdate?.();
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
  };

  const setBusy = (next: boolean): void => {
    busy = next;
    uploadBtn.disabled = next;
    pickerEl.setAttribute('aria-busy', String(next));
    for (const row of Array.from(listEl.querySelectorAll<HTMLButtonElement>('button.imp-wb-attach-row'))) {
      row.disabled = next;
    }
  };

  const renderEmpty = (message: string): void => {
    const empty = doc.createElement('div');
    empty.className = 'imp-wb-attach-empty';
    empty.dataset['part'] = 'attach-empty';
    empty.textContent = message;
    listEl.replaceChildren(empty);
    floatUpdate?.();
  };

  const close = (restoreFocus = false): void => {
    if (!isOpen) return;
    isOpen = false;
    cancelPending();
    activeSourceKey = null;
    currentPath = '';
    parentPath = null;
    currentQuery = '';
    searchInput.value = '';
    fileInput.value = '';
    clearError();
    listEl.replaceChildren();
    floatAc?.abort();
    floatAc = null;
    floatUpdate = null;
    hidePopoverSafe(pickerEl);
    pickerEl.hidden = true;
    delete pickerEl.dataset['view'];
    delete pickerEl.dataset['source'];
    attachBtn.setAttribute('aria-expanded', 'false');
    if (restoreFocus && !attachBtn.hidden && !rootSignal.aborted) {
      attachBtn.focus({ preventScroll: true });
    }
  };

  const ensureOpenShell = (): void => {
    if (!isOpen) {
      isOpen = true;
      pickerEl.hidden = false;
      showPopoverSafe(pickerEl);
      attachBtn.setAttribute('aria-expanded', 'true');
      floatAc?.abort();
      floatAc = new AbortController();
      floatUpdate = attachFloating(attachBtn, pickerEl, {
        placement: 'top-end',
        offset: 12,
        flip: true,
        shift: true,
        signal: floatAc.signal,
      }).update;
    }
    floatUpdate?.();
  };

  const findSource = (key: string | null): OmniboxAttachmentSource | undefined =>
    key ? currentSources.find((s) => s.key === key) : undefined;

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
        uploadFile: (file) => uploadViaSource(src, file, ac.signal),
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
    sig: AbortSignal,
  ): Promise<OmniboxAttachment> => {
    const cap = Math.min(src.maxBytes ?? MAX_ATTACHMENT_BYTES, MAX_ATTACHMENT_BYTES);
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
    if (typeof src.uploadFile === 'function') {
      return await src.uploadFile(file, sig);
    }
    if (opts.client) {
      return await opts.client.uploadFile({ plugin: src.plugin, id: src.id }, file, sig);
    }
    return await opts.uploadFallback(file);
  };

  const attachItemFromSource = async (src: OmniboxAttachmentSource, item: AttachmentSourceItem): Promise<void> => {
    if (busy) return;
    clearError();
    const originKey = opts.getOriginKey();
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
        const row = doc.createElement('button');
        row.type = 'button';
        row.className = 'imp-wb-attach-row';
        row.dataset['part'] = 'attach-item';
        row.dataset['itemId'] = item.id;
        row.dataset['itemKind'] = item.kind;
        row.setAttribute('role', 'option');
        row.setAttribute('aria-selected', 'false');
        row.appendChild(createIconEl(doc, item.kind === 'dir' ? 'folder' : 'file', 'sm'));

        const body = doc.createElement('span');
        body.className = 'imp-wb-attach-row-body';
        const lbl = doc.createElement('span');
        lbl.className = 'imp-wb-attach-row-label';
        lbl.textContent = item.label;
        body.appendChild(lbl);
        if (item.subtitle && item.subtitle !== item.label) {
          const sub = doc.createElement('span');
          sub.className = 'imp-wb-attach-row-sub';
          sub.textContent = item.subtitle;
          body.appendChild(sub);
        }
        row.appendChild(body);

        if (item.kind === 'dir') {
          row.appendChild(createIconEl(doc, 'chevron-right', 'sm'));
        } else if (typeof item.sizeBytes === 'number' && Number.isFinite(item.sizeBytes)) {
          const meta = doc.createElement('span');
          meta.className = 'imp-wb-attach-row-meta';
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
        const note = doc.createElement('div');
        note.className = 'imp-wb-attach-empty';
        note.textContent = 'Showing first results — refine your search to narrow down.';
        frag.appendChild(note);
      }
      listEl.replaceChildren(frag);
      floatUpdate?.();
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
    activeSourceKey = null;
    currentPath = '';
    parentPath = null;
    currentQuery = '';
    searchInput.value = '';
    pickerEl.dataset['view'] = 'sources';
    delete pickerEl.dataset['source'];
    pickerEl.setAttribute('aria-label', 'Choose attachment source');
    backBtn.hidden = true;
    titleIcon.name = 'paperclip';
    titleText.textContent = 'Attach from';
    searchWrap.hidden = true;
    pathBar.hidden = true;
    footerEl.hidden = true;
    listEl.hidden = false;
    listEl.setAttribute('aria-label', 'Attachment sources');

    const frag = doc.createDocumentFragment();
    for (const src of currentSources) {
      const row = doc.createElement('button');
      row.type = 'button';
      row.className = 'imp-wb-attach-row';
      row.dataset['part'] = 'attach-source';
      row.dataset['sourceKey'] = src.key;
      row.dataset['plugin'] = src.plugin;
      row.setAttribute('role', 'option');
      row.setAttribute('aria-selected', 'false');
      row.appendChild(createIconEl(doc, src.icon, 'md'));

      const body = doc.createElement('span');
      body.className = 'imp-wb-attach-row-body';
      const lbl = doc.createElement('span');
      lbl.className = 'imp-wb-attach-row-label';
      lbl.textContent = src.label;
      body.appendChild(lbl);
      if (src.description) {
        const sub = doc.createElement('span');
        sub.className = 'imp-wb-attach-row-sub';
        sub.textContent = src.description;
        body.appendChild(sub);
      }
      row.appendChild(body);
      row.appendChild(createIconEl(doc, 'chevron-right', 'sm'));
      row.addEventListener('click', () => {
        const live = findSource(src.key);
        if (live) openSource(live, true, true);
      });
      frag.appendChild(row);
    }
    listEl.replaceChildren(frag);
    ensureOpenShell();
    if (focusFirst) {
      queueMicrotask(() => {
        if (isOpen && activeSourceKey === null) getRows()[0]?.focus({ preventScroll: true });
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
    activeSourceKey = src.key;
    currentPath = '';
    parentPath = null;
    currentQuery = '';
    searchInput.value = '';
    pickerEl.dataset['view'] = 'source';
    pickerEl.dataset['source'] = src.key;
    pickerEl.setAttribute('aria-label', `Attach ${src.label}`);
    backBtn.hidden = currentSources.length <= 1;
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
      if (focusPrimary) {
        queueMicrotask(() => {
          if (isOpen && activeSourceKey === src.key) searchInput.focus({ preventScroll: true });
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

  const open = (): void => {
    if (currentSources.length === 0) return;
    box.closeModal();
    if (currentSources.length === 1) {
      openSource(currentSources[0]!, true, true);
    } else {
      renderSourceMenu(true);
    }
  };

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

  backBtn.addEventListener('click', () => {
    if (currentSources.length > 1) renderSourceMenu(true);
  }, { signal: rootSignal });

  closeBtn.addEventListener('click', () => close(true), { signal: rootSignal });

  upBtn.addEventListener('click', () => {
    const src = findSource(activeSourceKey);
    if (!src || parentPath === null) return;
    currentQuery = '';
    searchInput.value = '';
    void loadSourceItems(src, parentPath, '');
  }, { signal: rootSignal });

  uploadBtn.addEventListener('click', () => {
    const src = findSource(activeSourceKey);
    if (!src || !sourceSupportsUpload(src) || busy) return;
    fileInput.accept = src.accept ?? '';
    fileInput.value = '';
    fileInput.click();
  }, { signal: rootSignal });

  fileInput.addEventListener('change', () => {
    const src = findSource(activeSourceKey);
    const files = fileInput.files ? Array.from(fileInput.files) : [];
    fileInput.value = '';
    if (!src || files.length === 0 || busy) return;
    void (async () => {
      clearError();
      const originKey = opts.getOriginKey();
      const ac = new AbortController();
      actionAc = ac;
      setBusy(true);
      const errors: string[] = [];
      let lastErr: unknown = null;
      let attachedAny = false;
      try {
        for (const file of files) {
          try {
            const uploaded = await uploadViaSource(src, file, ac.signal);
            if (rootSignal.aborted || ac.signal.aborted) return;
            opts.onAttach(uploaded, originKey);
            attachedAny = true;
          } catch (err) {
            if (rootSignal.aborted || ac.signal.aborted) return;
            lastErr = err;
            errors.push(err instanceof Error ? err.message : String(err));
          }
        }
        if (errors.length > 0) {
          if (errors.length === 1 && lastErr instanceof AttachmentSourceError) {
            showError(lastErr);
          } else {
            showError(new Error(errors.join(' ')));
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
      ev.preventDefault();
      ev.stopPropagation();
      close(true);
      return;
    }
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

  const stopEffect = effect(() => {
    const next = sourcesSig.value;
    currentSources = next;
    const hasAny = next.length > 0;
    attachBtn.hidden = !hasAny;
    if (hasAny) {
      const label = next.length === 1 ? `Attach ${next[0]!.label.toLowerCase()}` : 'Attach';
      attachBtn.setAttribute('aria-label', label);
      attachBtn.title = label;
      placeAttachBtn();
    }
    if (!isOpen) return;
    if (!hasAny) {
      close(false);
      return;
    }
    if (activeSourceKey !== null) {
      const stillThere = next.find((s) => s.key === activeSourceKey);
      if (stillThere) {
        backBtn.hidden = next.length <= 1;
        titleIcon.name = stillThere.icon && hasIcon(stillThere.icon) ? stillThere.icon : 'file';
        titleText.textContent = stillThere.label;
        footerEl.hidden = !sourceSupportsUpload(stillThere);
        floatUpdate?.();
      } else if (next.length === 1) {
        openSource(next[0]!, false, false);
      } else {
        renderSourceMenu(false);
      }
    } else if (next.length === 1) {
      openSource(next[0]!, false, false);
    } else {
      renderSourceMenu(false);
    }
  });

  rootSignal.addEventListener('abort', () => {
    stopEffect();
    close(false);
    attachBtn.remove();
    pickerEl.remove();
  }, { once: true });

  return { close };
}

/** DOM id of the lazily mounted page-scoped `<imp-omnibox mode="search">` overlay. */
export const PAGE_SEARCH_OMNIBOX_ID = 'imp-wb-page-search' as const;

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
const PAGE_SEARCH_MAX_WIDTH_PX = 576;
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

/** Request payload passed when opening or toggling the page-scoped search overlay. */
export interface WorkbenchPageSearchRequest {
  readonly trigger?: HTMLElement | null;
  readonly actionId?: string;
  readonly filterBox?: ImpFilterBox | null;
  /** Optional explicit subtree (e.g. an open thread pane) overriding `getViewRoot()` for this session. */
  readonly scopeRoot?: HTMLElement | null;
  /** Optional pane header to anchor the overlay below and scope the scrim to `scopeRoot`. */
  readonly anchor?: HTMLElement | null;
  /** Optional metadata overriding `getViewMeta()` for this session. */
  readonly meta?: WorkbenchPageSearchMeta;
  /** When true, mirrors `aria-expanded`, `aria-controls`, and existing `aria-pressed` directly on `trigger`. */
  readonly syncTriggerAria?: boolean;
}

/** Options for {@link createWorkbenchPageSearch}. */
export interface WorkbenchPageSearchOptions {
  readonly host: HTMLElement;
  readonly shell: HTMLElement;
  readonly topbar: HTMLElement;
  readonly getViewRoot: () => HTMLElement | null;
  readonly getViewMeta: () => WorkbenchPageSearchMeta;
  readonly routeKey: ReadonlySignal<string>;
  readonly syncVersion?: ReadonlySignal<number | string>;
  readonly signal: AbortSignal;
}

/** Controller for the lazily mounted Workbench page-scoped `<imp-omnibox mode="search">` overlay. */
export interface WorkbenchPageSearchController {
  readonly open: ReadonlySignal<boolean>;
  readonly activeActionId: ReadonlySignal<string | null>;
  openFor(req?: WorkbenchPageSearchRequest): void;
  toggle(req?: WorkbenchPageSearchRequest): void;
  close(restoreFocus?: boolean): void;
  refresh(): void;
}

/** Creates a single lazily mounted page-scoped search overlay reusing `<imp-omnibox mode="search">`. */
export function createWorkbenchPageSearch(opts: WorkbenchPageSearchOptions): WorkbenchPageSearchController {
  const doc = opts.host.ownerDocument;
  const win = doc.defaultView;
  const openSig = signal(false);
  const activeActionIdSig = signal<string | null>(null);
  let activeBox: ImpOmnibox | null = null;
  let activeRefresh: (() => void) | null = null;
  let activeTeardown: ((absorbScrimClick?: boolean) => void) | null = null;
  let activeTrigger: HTMLElement | null = null;
  let suppressedTrigger: HTMLElement | null = null;
  let suppressTimer: ReturnType<typeof setTimeout> | null = null;

  const clearSuppress = (): void => {
    if (suppressTimer !== null) { clearTimeout(suppressTimer); suppressTimer = null; }
    suppressedTrigger = null;
  };

  const close = (restoreFocus = true): void => {
    const box = activeBox;
    if (!box) return;
    box.closeModal(restoreFocus);
    activeTeardown?.(false);
  };

  const openFor = (req: WorkbenchPageSearchRequest = {}): void => {
    if (opts.signal.aborted) return;
    if (activeBox) close(false);
    defineOmnibox();
    defineIcon();

    const sessionAc = new AbortController();
    const trigger = req.trigger ?? null;
    const actionId = req.actionId ?? 'search';
    const filterBox = req.filterBox ?? null;
    const scopeRoot = req.scopeRoot ?? null;
    const anchor = req.anchor ?? null;
    const syncTriggerAria = Boolean(req.syncTriggerAria && trigger);
    const syncTriggerPressed = syncTriggerAria && trigger!.hasAttribute('aria-pressed');
    const prevTriggerControls = syncTriggerAria ? trigger!.getAttribute('aria-controls') : null;
    const getRoot = (): HTMLElement | null => scopeRoot ?? opts.getViewRoot();
    const meta = req.meta ?? opts.getViewMeta();
    const viewRoot = getRoot();
    const sourceSig = signal<PageSearchSource | null>(findPageSearch(viewRoot));
    let curSource = sourceSig.peek();
    let lastQuery = '';
    let frame: HTMLElement | null = null;
    let inp: HTMLElement | null = null;

    const scrim = doc.createElement('div');
    scrim.className = 'imp-wb-page-search-scrim';
    scrim.setAttribute('data-imp-scrim', '');
    scrim.setAttribute('data-focus-live', 'scrim');
    scrim.setAttribute('aria-hidden', 'true');

    const box = doc.createElement('imp-omnibox') as ImpOmnibox;
    box.id = PAGE_SEARCH_OMNIBOX_ID;
    box.className = 'imp-wb-page-search';
    box.mode = 'search';
    box.dataset['widget'] = 'workbench.page-search';
    box.dataset['searchView'] = meta.view;
    const applySourceChrome = (): void => {
      const label = curSource?.label ?? `Search ${meta.label}`;
      box.setAttribute('aria-label', label);
      frame?.setAttribute('aria-label', label);
      inp?.setAttribute('aria-label', label);
      box.placeholder = curSource?.placeholder ?? meta.placeholder;
      if (curSource?.emptyText) box.dataset['emptyText'] = curSource.emptyText;
      else delete box.dataset['emptyText'];
    };
    applySourceChrome();

    let curItems: readonly OmniboxItem[] = [];
    let syncApplyBar: (rawOverride?: string) => void = () => {};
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
              fallbackFocus: trigger,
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

    const buildProvider = (): OmniboxProvider => {
      const rootNow = getRoot();
      curSource = findPageSearch(rootNow);
      if (sourceSig.peek() !== curSource) sourceSig.value = curSource;
      const items: readonly PageSearchItem[] = curSource
        ? curSource.getItems().map((it) => bindSourceItem(it, rootNow))
        : rootNow
          ? collectPageSearchItems(rootNow, {
              defaultCategory: meta.label,
              ...(meta.icon ? { defaultIcon: meta.icon } : {}),
              getFallbackFocus: () => trigger,
              getQuery: () => lastQuery,
              signal: opts.signal,
            })
          : [];
      const declared = curSource?.getTags?.();
      curItems = items;
      return {
        id: `workbench.page-search.${meta.view}`,
        triggers: ['?'],
        query: (ctx?: OmniboxProviderContext) => {
          const raw = ctx?.rawQuery ?? ctx?.query ?? '';
          lastQuery = ctx?.query ?? '';
          if (ctx) syncApplyBar(raw);
          if (!raw) return items;
          const caret = ctx?.caret ?? raw.length;
          const parsed = parsePageSearchQuery(raw, caret);
          if (parsed.tags.length > 0 || parsed.activeTag) lastQuery = parsed.text;
          const tagOpts = buildPageSearchTagItems(items, parsed, {
            ...(declared ? { declared } : {}),
            matchesText: matchesItemText,
          });
          return tagOpts.length > 0 ? [...tagOpts, ...items] : items;
        },
      };
    };

    box.providers = [buildProvider()];
    opts.host.append(scrim, box);

    frame = box.querySelector<HTMLElement>('[data-part="frame"]');
    const bar = box.querySelector<HTMLElement>('[data-part="bar"]');
    inp = box.querySelector<HTMLElement>('[data-part="input"]');
    const popup = box.querySelector<HTMLElement>('[data-part="popup"]');
    const list = box.querySelector<HTMLElement>('[data-part="list"]');
    if (bar && inp) {
      const lead = createIconEl(doc, 'search', 'sm');
      lead.className = 'imp-wb-page-search-icon';
      bar.insertBefore(lead, inp);
    }

    // Preserve page-local <imp-filter-box> active query, shortcut toggles, and Clear (hidden when absent/inactive).
    let shortcutsEl: HTMLDivElement | null = null;
    let queryChip: { readonly btn: HTMLButtonElement; readonly label: HTMLSpanElement } | null = null;
    const chipMap = new Map<string, { readonly btn: HTMLButtonElement; readonly label: HTMLSpanElement; readonly count: HTMLSpanElement }>();
    let clearChip: HTMLButtonElement | null = null;
    const readActiveQuery = (): string => {
      const fromSrc = curSource?.getFilter?.();
      if (typeof fromSrc === 'string') return fromSrc.trim();
      return typeof filterBox?.value === 'string' ? filterBox.value.trim() : '';
    };
    const clearPageFilters = (restoreFocus: boolean): void => {
      batch(() => {
        if (curSource?.clearFilter) {
          curSource.clearFilter();
        } else if (filterBox) {
          filterBox.clear('button');
        } else if (curSource?.applyFilter) {
          curSource.applyFilter('');
        }
        close(restoreFocus);
      });
    };
    const syncShortcuts = (): void => {
      if (!popup || !list) return;
      const shortcuts: readonly FilterBoxShortcut[] = filterBox && Array.isArray(filterBox.shortcuts) ? filterBox.shortcuts : [];
      const activeQuery = readActiveQuery();
      const srcActive = Boolean(curSource?.filterActive?.peek() || activeQuery);
      const isActive = Boolean(filterBox?.active) || srcActive;
      if (shortcuts.length === 0 && !isActive) {
        if (shortcutsEl) shortcutsEl.hidden = true;
        return;
      }
      if (!shortcutsEl) {
        shortcutsEl = doc.createElement('div');
        shortcutsEl.className = 'imp-wb-page-search-shortcuts';
        shortcutsEl.dataset['part'] = 'page-filters';
        shortcutsEl.setAttribute('role', 'group');
        shortcutsEl.setAttribute('aria-label', `${meta.label} filters`);
        popup.insertBefore(shortcutsEl, list);
      }
      shortcutsEl.hidden = false;
      const keep = new Set<string>();
      const ordered: HTMLButtonElement[] = [];
      if (activeQuery && (curSource?.applyFilter || filterBox)) {
        if (!queryChip) {
          const btn = doc.createElement('button');
          btn.type = 'button';
          btn.className = 'imp-wb-page-search-chip imp-wb-page-search-query';
          btn.dataset['part'] = 'page-filter-query';
          btn.dataset['action'] = 'clear-page-query';
          btn.setAttribute('data-active', '');
          const lbl = doc.createElement('span');
          lbl.className = 'imp-wb-page-search-query-label';
          btn.append(lbl, createIconEl(doc, 'x', 'sm'));
          btn.addEventListener('click', (ev) => {
            ev.preventDefault();
            ev.stopPropagation();
            if (btn.disabled) return;
            if (curSource?.applyFilter) curSource.applyFilter('');
            else filterBox?.setQuery('');
            scheduleRefresh();
            box.inputElement?.focus({ preventScroll: true });
          }, { signal: sessionAc.signal });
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
      for (const s of shortcuts) {
        keep.add(s.id);
        let entry = chipMap.get(s.id);
        if (!entry) {
          const btn = doc.createElement('button');
          btn.type = 'button';
          btn.className = 'imp-wb-page-search-chip';
          btn.dataset['shortcutId'] = s.id;
          const lbl = doc.createElement('span');
          const cnt = doc.createElement('span');
          cnt.className = 'imp-wb-page-search-chip-count';
          btn.append(lbl, cnt);
          btn.addEventListener('click', (ev) => {
            ev.preventDefault();
            ev.stopPropagation();
            if (btn.disabled || !filterBox) return;
            const restore = ev.detail === 0;
            filterBox.toggleShortcut(s.id);
            close(restore);
          }, { signal: sessionAc.signal });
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
          clearChip = doc.createElement('button');
          clearChip.type = 'button';
          clearChip.className = 'imp-wb-page-search-chip imp-wb-page-search-clear';
          clearChip.dataset['action'] = 'clear-page-filters';
          clearChip.textContent = 'Clear';
          clearChip.addEventListener('click', (ev) => {
            ev.preventDefault();
            ev.stopPropagation();
            if (clearChip?.disabled) return;
            clearPageFilters(ev.detail === 0);
          }, { signal: sessionAc.signal });
        }
        clearChip.disabled = Boolean(filterBox?.disabled);
        ordered.push(clearChip);
      } else if (clearChip?.parentNode) {
        clearChip.remove();
      }
      const changed = ordered.length !== shortcutsEl.children.length
        || ordered.some((b, i) => shortcutsEl!.children[i] !== b);
      if (changed) shortcutsEl.replaceChildren(...ordered);
    };

    // One-tap / Mod+Enter footer action to persist the current `#` tag/text query onto the active page.
    let applyBtn: HTMLButtonElement | null = null;
    let applyLabel: HTMLSpanElement | null = null;
    let applyCount: HTMLSpanElement | null = null;
    const readBoxValue = (): string => (typeof box.value === 'string' ? box.value : '');
    const applyCurrentFilter = (restoreFocus: boolean): boolean => {
      const fn = curSource?.applyFilter;
      if (!fn) return false;
      const norm = normalizeApplicableSearchQuery(readBoxValue());
      if (!norm) return false;
      batch(() => {
        fn(norm);
        close(restoreFocus);
      });
      return true;
    };
    syncApplyBar = (rawOverride?: string): void => {
      if (!popup) return;
      const fn = curSource?.applyFilter;
      const norm = fn ? normalizeApplicableSearchQuery(rawOverride ?? readBoxValue()) : '';
      const curFilter = fn ? normalizeApplicableSearchQuery(readActiveQuery()) : '';
      if (!fn || !norm || norm === curFilter) {
        if (applyBtn) applyBtn.hidden = true;
        return;
      }
      if (!applyBtn || !applyLabel || !applyCount) {
        applyBtn = doc.createElement('button');
        applyBtn.type = 'button';
        applyBtn.className = 'imp-wb-page-search-apply';
        applyBtn.dataset['part'] = 'apply-filter';
        applyBtn.dataset['action'] = 'apply-page-filter';
        const ic = createIconEl(doc, 'filter', 'sm');
        applyLabel = doc.createElement('span');
        applyLabel.className = 'imp-wb-page-search-apply-label';
        applyCount = doc.createElement('span');
        applyCount.className = 'imp-wb-page-search-apply-count';
        const kbd = Object.assign(doc.createElement('imp-kbd'), { chord: 'Mod+Enter' });
        kbd.className = 'imp-wb-page-search-apply-kbd';
        applyBtn.append(ic, applyLabel, applyCount, kbd);
        applyBtn.addEventListener('click', (ev) => {
          ev.preventDefault();
          ev.stopPropagation();
          applyCurrentFilter(ev.detail === 0);
        }, { signal: sessionAc.signal });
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

    let rafId: number | null = null;
    let microQueued = false;
    const refreshNow = (): void => {
      if (sessionAc.signal.aborted || activeBox !== box) return;
      const prov = buildProvider();
      applySourceChrome();
      syncShortcuts();
      box.providers = [prov];
      syncApplyBar();
    };
    const scheduleRefresh = (): void => {
      if (sessionAc.signal.aborted) return;
      if (win && typeof win.requestAnimationFrame === 'function') {
        if (rafId !== null) return;
        rafId = win.requestAnimationFrame(() => { rafId = null; refreshNow(); });
      } else if (!microQueued) {
        microQueued = true;
        queueMicrotask(() => { microQueued = false; refreshNow(); });
      }
    };

    const positionOverlay = (): void => {
      if (sessionAc.signal.aborted || !frame) return;
      const safe = resolveSafeWorkRect(opts.shell);
      const tbRect = opts.topbar.getBoundingClientRect();
      const vv = win?.visualViewport;
      const vpTop = vv?.offsetTop ?? 0;
      const vpLeft = vv?.offsetLeft ?? 0;
      const vpW = vv?.width ?? win?.innerWidth ?? 0;
      const vpH = vv?.height ?? win?.innerHeight ?? 0;
      const safeTop = Math.max(vpTop, tbRect.bottom, safe.height > 0 ? safe.top : 0);
      const safeLeft = safe.width > 0 ? safe.left : vpLeft;
      const safeRight = safe.width > 0 ? safe.right : vpLeft + vpW;
      let top = safeTop;
      let left = safeLeft;
      let right = safeRight;
      let scopedScrim = false;
      let scrimBottom = 0;
      if (scopeRoot && anchor && !anchor.hidden && anchor.isConnected && scopeRoot.isConnected) {
        const ar = anchor.getBoundingClientRect();
        const sr = scopeRoot.getBoundingClientRect();
        const sLeft = Math.max(safeLeft, sr.left);
        const sRight = Math.min(safeRight, sr.right);
        if (ar.width > 0 && ar.height > 0 && sRight - sLeft >= 240) {
          top = Math.max(safeTop, ar.bottom);
          left = sLeft;
          right = sRight;
          scopedScrim = true;
          const layoutH = win?.innerHeight ?? vpH;
          scrimBottom = sr.bottom > top && layoutH > 0 ? Math.max(0, Math.round(layoutH - sr.bottom)) : 0;
        }
      }
      const span = Math.max(0, right - left);
      const pad = span < 360 ? 12 : 16;
      const width = Math.min(PAGE_SEARCH_MAX_WIDTH_PX, Math.max(0, span - pad * 2));
      const frameLeft = Math.round(left + (span - width) / 2);
      scrim.style.insetBlockStart = `${Math.round(top)}px`;
      if (scopedScrim) {
        scrim.style.insetBlockEnd = `${scrimBottom}px`;
        scrim.style.left = `${Math.round(left)}px`;
        scrim.style.right = 'auto';
        scrim.style.inlineSize = `${Math.round(span)}px`;
      } else {
        scrim.style.insetBlockEnd = '';
        scrim.style.left = '';
        scrim.style.right = '';
        scrim.style.inlineSize = '';
      }
      frame.style.insetBlockStart = `${Math.round(top + 8)}px`;
      frame.style.left = `${frameLeft}px`;
      frame.style.right = 'auto';
      frame.style.marginInline = '0';
      if (width > 0) frame.style.inlineSize = `${Math.round(width)}px`;
    };

    let tornDown = false;
    let observer: MutationObserver | null = null;
    const teardown = (absorbScrimClick = false): void => {
      if (tornDown) return;
      tornDown = true;
      if (rafId !== null) { win?.cancelAnimationFrame?.(rafId); rafId = null; }
      observer?.disconnect();
      observer = null;
      sessionAc.abort();
      if (activeBox === box) {
        activeBox = null;
        activeRefresh = null;
        activeTeardown = null;
        activeTrigger = null;
      }
      box.remove();
      if (absorbScrimClick && scrim.isConnected) {
        scrim.dataset['closing'] = 'true';
        let dropTimer: ReturnType<typeof setTimeout> | null = null;
        const drop = (): void => {
          if (dropTimer !== null) { clearTimeout(dropTimer); dropTimer = null; }
          scrim.remove();
        };
        scrim.addEventListener('click', (ev) => { ev.preventDefault(); ev.stopPropagation(); drop(); }, { once: true });
        scrim.addEventListener('pointercancel', drop, { once: true });
        dropTimer = setTimeout(drop, 200);
        opts.signal.addEventListener('abort', drop, { once: true });
      } else {
        scrim.remove();
      }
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

    activeBox = box;
    activeRefresh = refreshNow;
    activeTeardown = teardown;
    activeTrigger = trigger;
    if (syncTriggerAria && trigger) {
      trigger.setAttribute('aria-expanded', 'true');
      if (syncTriggerPressed) trigger.setAttribute('aria-pressed', 'true');
      trigger.setAttribute('aria-controls', PAGE_SEARCH_OMNIBOX_ID);
    }
    batch(() => {
      openSig.value = true;
      activeActionIdSig.value = actionId;
    });

    (opts.shell as HTMLElement & { measure?: () => void }).measure?.();
    filterBox?.observe(sessionAc.signal);
    syncShortcuts();
    positionOverlay();

    // Register in capture phase before openAndFocus() so attachFloating reads the updated frame rect.
    doc.addEventListener('imp-safe-rect-change', positionOverlay, { capture: true, signal: sessionAc.signal });
    win?.addEventListener('resize', positionOverlay, { capture: true, passive: true, signal: sessionAc.signal });
    win?.visualViewport?.addEventListener('resize', positionOverlay, { capture: true, passive: true, signal: sessionAc.signal });
    win?.visualViewport?.addEventListener('scroll', positionOverlay, { capture: true, passive: true, signal: sessionAc.signal });

    let absorbNext = false;
    scrim.addEventListener('pointerdown', (ev) => {
      ev.preventDefault();
      ev.stopPropagation();
      absorbNext = true;
      box.closeModal(false);
      teardown(true);
    }, { signal: sessionAc.signal });

    doc.addEventListener('pointerdown', (ev) => {
      const t = ev.target as Node | null;
      if (!t || box.contains(t) || t === scrim) return;
      const tEl = isElementNode(t) ? t : t.parentElement;
      if (tEl?.closest('[data-imp-preserve-overlays]')) return;
      if (trigger && trigger.contains(t)) {
        clearSuppress();
        suppressedTrigger = trigger;
        suppressTimer = setTimeout(clearSuppress, 400);
        doc.addEventListener('pointercancel', clearSuppress, { once: true, signal: opts.signal });
        close(true);
        return;
      }
      close(false);
    }, { capture: true, signal: sessionAc.signal });

    box.addEventListener('imp-input', () => syncApplyBar(), { signal: sessionAc.signal });
    box.addEventListener('imp-action', (ev) => {
      const d = (ev as CustomEvent<{ readonly id?: string }>).detail;
      if (d?.id === 'apply-filter') applyCurrentFilter(true);
    }, { signal: sessionAc.signal });
    box.addEventListener('imp-close', () => teardown(absorbNext), { signal: sessionAc.signal });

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
      if (opts.syncVersion) void opts.syncVersion.value;
      if (filterBox) {
        void filterBox.value;
        void filterBox.shortcuts;
        void filterBox.active;
      }
      if (firstReactive) { firstReactive = false; return; }
      untrack(() => scheduleRefresh());
    });
    sessionAc.signal.addEventListener('abort', stopReactive, { once: true });

    if (trigger && trigger.isConnected && doc.activeElement !== trigger) {
      trigger.focus({ preventScroll: true });
    }
    box.openAndFocus();
  };

  const toggle = (req: WorkbenchPageSearchRequest = {}): void => {
    const trigger = req.trigger ?? null;
    if (trigger && suppressedTrigger === trigger) {
      clearSuppress();
      return;
    }
    if (activeBox && (!trigger || activeTrigger === trigger || activeActionIdSig.peek() === (req.actionId ?? 'search'))) {
      close(true);
      return;
    }
    openFor(req);
  };

  let lastRoute = opts.routeKey.peek();
  const stopRoute = effect(() => {
    const next = opts.routeKey.value;
    if (next === lastRoute) return;
    lastRoute = next;
    if (activeBox) untrack(() => close(false));
  });

  opts.signal.addEventListener('abort', () => {
    stopRoute();
    clearSuppress();
    close(false);
  }, { once: true });

  return {
    open: openSig,
    activeActionId: activeActionIdSig,
    openFor,
    toggle,
    close,
    refresh: () => activeRefresh?.(),
  };
}
