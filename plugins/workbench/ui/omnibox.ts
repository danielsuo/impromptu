// workbench.omnibox — Deterministic Omni/Thread targeting, per-target drafts, @ & / providers, and durable FIFO outbox.
import { type Dispatcher, mintClientOpId } from '@imp/core/dispatch';
import { attachFloating } from '@imp/core/floating';
import type { KeyEngine } from '@imp/core/key';
import { type ReadonlySignal, type Signal, batch, computed, effect, signal, untrack } from '@imp/core/reactive';
import type { UiState } from '@imp/core/state';
import { type ImpBadge, defineBadge } from '@imp/components/badge';
import { type ImpIcon, defineIcon, hasIcon } from '@imp/components/icon';
import {
  type ImpOmnibox,
  type OmniboxItem,
  type OmniboxProvider,
  bindOmniboxHost,
  defineOmnibox,
  hidePopoverSafe,
  isImeComposing,
  prefersEnterNewline,
  resolveEnterKeyAction,
  showPopoverSafe,
} from '@imp/components/omnibox';
import { toast } from '@imp/components/toast';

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
}

export interface CommitReplyFailure {
  readonly ok: false;
  readonly retryable: boolean;
  readonly status: number;
  readonly message: string;
}

export type CommitReplyOutcome = CommitReplyResult | CommitReplyFailure;

export interface OutboxPersistence {
  loadSync(): readonly OutboxRecord[];
  save(records: readonly OutboxRecord[]): void;
  loadAsync?(): Promise<readonly OutboxRecord[] | null>;
}

export interface MessageOutbox {
  readonly items: ReadonlySignal<readonly OutboxRecord[]>;
  readonly queuedCount: ReadonlySignal<number>;
  readonly offline: ReadonlySignal<boolean>;
  enqueue(input: {
    readonly target: WorkbenchOmniboxTarget;
    readonly body: string;
    readonly mentions: readonly string[];
    readonly attachments: readonly OmniboxAttachment[];
    readonly clientOpId?: string;
  }): Promise<OutboxRecord>;
  flush(): Promise<void>;
  setOffline(next: boolean): void;
  dismissFailed(clientOpId: string): OutboxRecord | null;
  dispose(): void;
}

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
const MENTION_BODY_RE = /^([a-zA-Z0-9][a-zA-Z0-9_:-]{0,63})/;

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
    const raw = m[1].replace(/[:-]+$/, '');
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

const IDB_NAME = 'impromptu-workbench-v1';
const IDB_STORE = 'kv';
const IDB_DRAFTS_KEY = 'workbench.drafts';
const IDB_OUTBOX_KEY = 'workbench.outbox';
const DRAFT_CHANNEL = 'impromptu.workbench.drafts';

let sharedWorkbenchDb: Promise<IDBDatabase | null> | null = null;
let idbWriteTail: Promise<void> = Promise.resolve();

function openWorkbenchDb(): Promise<IDBDatabase | null> {
  if (typeof indexedDB === 'undefined') return Promise.resolve(null);
  if (sharedWorkbenchDb) return sharedWorkbenchDb;
  sharedWorkbenchDb = new Promise<IDBDatabase | null>((resolve) => {
    try {
      const req = indexedDB.open(IDB_NAME, 1);
      req.onupgradeneeded = () => {
        const db = req.result;
        if (!db.objectStoreNames.contains(IDB_STORE)) db.createObjectStore(IDB_STORE);
      };
      req.onsuccess = () => {
        const db = req.result;
        db.onversionchange = () => {
          db.close();
          sharedWorkbenchDb = null;
        };
        db.onclose = () => {
          sharedWorkbenchDb = null;
        };
        resolve(db);
      };
      req.onerror = () => { sharedWorkbenchDb = null; resolve(null); };
      req.onblocked = () => { sharedWorkbenchDb = null; resolve(null); };
    } catch {
      sharedWorkbenchDb = null;
      resolve(null);
    }
  });
  return sharedWorkbenchDb;
}

async function idbGet(key: string): Promise<unknown> {
  await idbWriteTail;
  const db = await openWorkbenchDb();
  if (!db) return null;
  return new Promise((resolve) => {
    try {
      const tx = db.transaction(IDB_STORE, 'readonly');
      const req = tx.objectStore(IDB_STORE).get(key);
      req.onsuccess = () => resolve(req.result ?? null);
      req.onerror = () => resolve(null);
    } catch {
      sharedWorkbenchDb = null;
      resolve(null);
    }
  });
}

function idbPut(key: string, value: unknown): void {
  const writeOne = async (): Promise<void> => {
    const db = await openWorkbenchDb();
    if (!db) return;
    await new Promise<void>((resolve) => {
      try {
        const tx = db.transaction(IDB_STORE, 'readwrite');
        tx.objectStore(IDB_STORE).put(value, key);
        tx.oncomplete = () => resolve();
        tx.onerror = () => resolve();
        tx.onabort = () => resolve();
      } catch {
        sharedWorkbenchDb = null;
        resolve();
      }
    });
  };
  idbWriteTail = idbWriteTail.then(writeOne, writeOne);
}

function normalizeOutboxRecord(raw: unknown): OutboxRecord | null {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return null;
  const r = raw as Record<string, unknown>;
  if (typeof r['clientOpId'] !== 'string' || r['clientOpId'].length === 0) return null;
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
  if (!Array.isArray(r['mentions']) || !r['mentions'].every((m): m is string => typeof m === 'string')) {
    return null;
  }
  if (!Array.isArray(r['attachments'])) return null;
  const attachments: OmniboxAttachment[] = [];
  for (const a of r['attachments']) {
    if (!a || typeof a !== 'object' || Array.isArray(a)) return null;
    const ar = a as Record<string, unknown>;
    if (
      typeof ar['blobId'] !== 'string' ||
      typeof ar['name'] !== 'string' ||
      typeof ar['mime'] !== 'string' ||
      typeof ar['size'] !== 'number' ||
      !Number.isFinite(ar['size'])
    ) {
      return null;
    }
    attachments.push(Object.freeze({
      blobId: ar['blobId'],
      name: ar['name'],
      mime: ar['mime'],
      size: ar['size'],
    }));
  }
  const createdMs = typeof r['createdMs'] === 'number' && Number.isFinite(r['createdMs']) ? r['createdMs'] : 0;
  const status = r['status'] === 'failed' ? 'failed' : 'queued';
  const error = typeof r['error'] === 'string' ? r['error'] : undefined;
  return Object.freeze({
    clientOpId: r['clientOpId'],
    target,
    body: r['body'],
    mentions: Object.freeze([...r['mentions']]),
    attachments: Object.freeze(attachments),
    createdMs,
    status,
    ...(error !== undefined ? { error } : {}),
  });
}

/** Browser IndexedDB + BroadcastChannel draft persistence (zero `localStorage`, survives `F5` reload). */
export function createBrowserDraftPersistence(): DraftPersistence {
  let cache: Readonly<Record<string, OmniboxDraft>> = Object.freeze({});
  const chan = typeof BroadcastChannel === 'function' ? new BroadcastChannel(DRAFT_CHANNEL) : null;
  return {
    loadSync: () => cache,
    save(map) {
      cache = map;
      idbPut(IDB_DRAFTS_KEY, map);
    },
    async loadAsync() {
      const raw = await idbGet(IDB_DRAFTS_KEY);
      if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return null;
      const out: Record<string, OmniboxDraft> = {};
      for (const [k, v] of Object.entries(raw as Record<string, unknown>)) {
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
        if (typeof rec['key'] !== 'string') return;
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

/** Browser IndexedDB outbox persistence (zero `localStorage`, FIFO-durable across offline & `F5`). */
export function createBrowserOutboxPersistence(): OutboxPersistence {
  let cache: readonly OutboxRecord[] = Object.freeze([]);
  return {
    loadSync: () => cache,
    save(records) {
      cache = records;
      idbPut(IDB_OUTBOX_KEY, [...records]);
    },
    async loadAsync() {
      const raw = await idbGet(IDB_OUTBOX_KEY);
      if (!Array.isArray(raw)) return null;
      const valid: OutboxRecord[] = [];
      for (const item of raw) {
        const rec = normalizeOutboxRecord(item);
        if (rec) valid.push(rec);
      }
      cache = Object.freeze(valid);
      return cache;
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

export function createMessageOutbox(opts: {
  readonly persistence: OutboxPersistence;
  readonly commit: (record: OutboxRecord) => Promise<CommitReplyOutcome>;
  readonly onCommitted?: (record: OutboxRecord, messageId: string) => void;
  readonly onFailed?: (record: OutboxRecord) => void;
  readonly now?: () => number;
  readonly retryMs?: number;
}): MessageOutbox {
  const now = opts.now ?? Date.now;
  const retryMs = Math.max(150, opts.retryMs ?? 1500);
  const initial = opts.persistence.loadSync().map((r) =>
    r.status === 'sending' ? Object.freeze({ ...r, status: 'queued' as const }) : Object.freeze({ ...r }),
  );
  const items: Signal<readonly OutboxRecord[]> = signal(Object.freeze(initial));
  const offline: Signal<boolean> = signal(false);
  const queuedCount = computed(() => items.value.filter((r) => r.status !== 'failed').length);
  let drainTail: Promise<void> = Promise.resolve();
  let retryTimer: ReturnType<typeof setTimeout> | undefined;
  let disposed = false;
  let flushing = false;
  let explicitOffline = false;
  let retryAttempt = 0;
  const maxRetryMs = Math.max(retryMs, 30_000);

  const persist = (next: readonly OutboxRecord[]): void => {
    const frozen = Object.freeze([...next]);
    items.value = frozen;
    opts.persistence.save(frozen);
  };

  const armRetry = (): void => {
    if (disposed || explicitOffline || retryTimer !== undefined) return;
    if (!items.peek().some((r) => r.status === 'queued')) return;
    const delay = Math.min(maxRetryMs, retryMs * (2 ** Math.min(retryAttempt, 8)));
    retryAttempt = Math.min(retryAttempt + 1, 8);
    retryTimer = setTimeout(() => {
      retryTimer = undefined;
      if (!explicitOffline) void drain();
    }, delay);
  };

  const drain = (): Promise<void> => {
    const run = async (): Promise<void> => {
      if (disposed || flushing || explicitOffline) return;
      flushing = true;
      try {
        while (!disposed && !explicitOffline) {
          const cur = items.peek();
          const head = cur.find((r) => r.status === 'queued');
          if (!head) break;
          persist(cur.map((r) => (r.clientOpId === head.clientOpId ? Object.freeze({ ...r, status: 'sending' as const }) : r)));
          let res: CommitReplyOutcome;
          try {
            res = await opts.commit(head);
          } catch (err) {
            res = {
              ok: false,
              retryable: true,
              status: 0,
              message: err instanceof Error ? err.message : 'Network error',
            };
          }
          if (disposed) break;
          if (res.ok) {
            retryAttempt = 0;
            if (!explicitOffline) offline.value = false;
            persist(items.peek().filter((r) => r.clientOpId !== head.clientOpId));
            opts.onCommitted?.(head, res.messageId);
            continue;
          }
          if (res.retryable) {
            offline.value = true;
            persist(
              items.peek().map((r) =>
                r.clientOpId === head.clientOpId ? Object.freeze({ ...r, status: 'queued' as const, error: res.message }) : r,
              ),
            );
            armRetry();
            break;
          }
          retryAttempt = 0;
          const failed: OutboxRecord = Object.freeze({ ...head, status: 'failed' as const, error: res.message });
          persist(items.peek().map((r) => (r.clientOpId === head.clientOpId ? failed : r)));
          opts.onFailed?.(failed);
        }
      } finally {
        flushing = false;
      }
    };
    const next = drainTail.then(run, run);
    drainTail = next;
    return next;
  };

  if (opts.persistence.loadAsync) {
    void opts.persistence.loadAsync().then((loaded) => {
      if (disposed || !loaded?.length) return;
      const cur = items.peek();
      const have = new Set(cur.map((r) => r.clientOpId));
      const extra = loaded
        .filter((r) => !have.has(r.clientOpId))
        .map((r) => Object.freeze({ ...r, status: r.status === 'failed' ? ('failed' as const) : ('queued' as const) }));
      if (extra.length) {
        persist([...extra, ...cur].sort((a, b) => a.createdMs - b.createdMs));
        if (!explicitOffline) void drain();
      }
    }, () => {});
  }

  if (initial.some((r) => r.status === 'queued')) {
    queueMicrotask(() => { if (!explicitOffline) void drain(); });
  }

  return {
    items,
    queuedCount,
    offline,
    async enqueue(input) {
      const rec: OutboxRecord = Object.freeze({
        clientOpId: input.clientOpId ?? mintClientOpId(now()),
        target: input.target,
        body: input.body,
        mentions: Object.freeze([...input.mentions]),
        attachments: Object.freeze([...input.attachments]),
        createdMs: now(),
        status: 'queued',
      });
      persist([...items.peek(), rec]);
      if (!explicitOffline && !offline.peek()) void drain();
      else if (!explicitOffline) armRetry();
      return rec;
    },
    async flush() {
      if (retryTimer !== undefined) {
        clearTimeout(retryTimer);
        retryTimer = undefined;
      }
      if (explicitOffline) return;
      retryAttempt = 0;
      await drain();
    },
    setOffline(next) {
      explicitOffline = next;
      offline.value = next;
      if (next) {
        if (retryTimer !== undefined) {
          clearTimeout(retryTimer);
          retryTimer = undefined;
        }
      } else {
        retryAttempt = 0;
        void this.flush();
      }
    },
    dismissFailed(clientOpId) {
      const hit = items.peek().find((r) => r.clientOpId === clientOpId) ?? null;
      if (hit) persist(items.peek().filter((r) => r.clientOpId !== clientOpId));
      return hit;
    },
    dispose() {
      disposed = true;
      if (retryTimer !== undefined) clearTimeout(retryTimer);
      retryTimer = undefined;
    },
  };
}

export interface WorkbenchOmniboxOptions {
  readonly view: ReadonlySignal<string>;
  readonly thread: ReadonlySignal<string>;
  readonly chipDismissed: Signal<boolean>;
  readonly drafts: DraftStore;
  readonly outbox: MessageOutbox;
  readonly dispatcher: Dispatcher;
  readonly keyEngine: KeyEngine;
  readonly state: UiState;
  readonly slashAliases: readonly SlashAliasSpec[];
  readonly isPluginDisabled?: (plugin: string) => boolean;
  readonly getMentionCandidates: () => readonly MentionCandidate[];
  readonly extraProviders: ReadonlySignal<readonly OmniboxProvider[]>;
  readonly attachmentSources?: ReadonlySignal<readonly OmniboxAttachmentSource[]>;
  readonly attachmentClient?: OmniboxAttachmentClient;
  readonly uploadAttachment: (file: File) => Promise<OmniboxAttachment>;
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
        attachments = attachments.filter((x) => x.blobId !== att.blobId);
        renderAttachments();
        saveCurrentDraft();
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

  const saveCurrentDraft = (): void => {
    const inp = box.inputElement;
    const text = currentProseText();
    const transient = isTransientCommand(box.value);
    const selStart = transient ? savedSel[0] : (inp?.selectionStart ?? text.length);
    const selEnd = transient ? savedSel[1] : (inp?.selectionEnd ?? selStart);
    savedSel = [selStart, selEnd];
    if (text.length === 0 && attachments.length === 0) {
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

  const applyTargetUi = (t: WorkbenchOmniboxTarget): void => {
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
  };

  // Initial synchronous 0-RTT draft restore.
  applyTargetUi(target.peek());
  loadDraftForKey(activeKey);

  const stopTarget = effect(() => {
    const t = target.value;
    untrack(() => applyTargetUi(t));
  });
  const stopProviders = effect(syncProviders);
  const stopQueue = effect(() => {
    const n = opts.outbox.queuedCount.value;
    const isOff = opts.outbox.offline.value;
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
      if (preSlashText === null) preSlashText = opts.drafts.get(activeKey).text;
      wrap.dataset['commandMode'] = 'true';
      setHint('');
      return;
    }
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
          const uploaded = await opts.uploadAttachment(file);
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
    if (key === activeKey) loadDraftForKey(key);
  };

  const attachPicker = mountAttachmentPicker({
    doc,
    wrap,
    box,
    sendBtn,
    sources: opts.attachmentSources,
    client: opts.attachmentClient,
    uploadFallback: opts.uploadAttachment,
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

    void opts.dispatcher
      .dispatch(
        'swarm.message.send',
        {
          body,
          mentions: [...mentions],
          attachments: sentAttachments,
          ...(curTarget.kind === 'thread' ? { replyTo: curTarget.threadId } : {}),
        },
        { source: 'omnibox', target: box },
      )
      .then((res) => {
        if (!res.ok) {
          onDispatchFailure(res.message);
          return;
        }
        const val = res.value;
        if (typeof val === 'object' && val !== null && (val as Record<string, unknown>)['status'] === 'failed') {
          onDispatchFailure('message rejected');
        }
      })
      .catch((err: unknown) => {
        onDispatchFailure(err instanceof Error ? err.message : String(err));
      });

    if (opts.view.peek() !== 'chat') {
      const label = curTarget.kind === 'thread' ? 'Sent to Thread' : 'Sent to Chat';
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
      return inp && doc.activeElement === inp && box.value.length > 0 ? activeKey : null;
    })
    .then(() => {
      if (!opts.signal.aborted && box.value.length === 0 && attachments.length === 0) {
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
      const cur = currentProseText();
      const prefix = cur.length > 0 && !/\s$/.test(cur) ? `${cur} ` : cur;
      const next = `${prefix}@${clean} `;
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
