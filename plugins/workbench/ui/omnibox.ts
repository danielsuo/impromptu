// workbench.omnibox — Deterministic Omni/Thread targeting, per-target drafts, @ & / providers, and durable FIFO outbox.
import { type Dispatcher, mintClientOpId } from '@imp/core/dispatch';
import type { KeyEngine } from '@imp/core/key';
import { type ReadonlySignal, type Signal, batch, computed, effect, signal, untrack } from '@imp/core/reactive';
import type { UiState } from '@imp/core/state';
import { type ImpBadge, defineBadge } from '@imp/components/badge';
import { defineIcon } from '@imp/components/icon';
import {
  type ImpOmnibox,
  type OmniboxItem,
  type OmniboxProvider,
  bindOmniboxHost,
  defineOmnibox,
  isImeComposing,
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
/** Default root chat omnibox placeholder advertising live trigger prefixes. */
export const OMNI_PLACEHOLDER = 'Message \u00b7 / commands \u00b7 @ mention \u00b7 # items \u00b7 : jump';
/** Thread-reply omnibox placeholder advertising live trigger prefixes. */
export const THREAD_PLACEHOLDER = 'Reply \u00b7 / commands \u00b7 @ mention \u00b7 # items \u00b7 : jump';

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
  const joined = existing.text.trim().length > 0 ? `${existing.text}\n${body}` : body;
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

  const renderAttachments = (): void => {
    filesEl.replaceChildren();
    for (const att of attachments) {
      const chip = doc.createElement('imp-badge') as ImpBadge;
      chip.size = 'sm';
      chip.tone = 'neutral';
      chip.append(doc.createTextNode(att.name));
      const rm = doc.createElement('button');
      rm.type = 'button';
      rm.className = 'imp-wb-chip-remove';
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
  };

  const currentProseText = (): string => {
    const val = box.value;
    if (parseSlashCommand(val) !== null) return preSlashText ?? '';
    return val;
  };

  const saveCurrentDraft = (): void => {
    const inp = box.inputElement;
    const text = currentProseText();
    const selStart = parseSlashCommand(box.value) ? savedSel[0] : (inp?.selectionStart ?? text.length);
    const selEnd = parseSlashCommand(box.value) ? savedSel[1] : (inp?.selectionEnd ?? selStart);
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
    triggers: ['/', '>', ''],
    query: ({ trigger, query }) => {
      const trimmed = query.trim();
      const hasSpace = /\s/.test(query);
      const sp = trimmed.search(/\s/);
      const head = (sp < 0 ? trimmed : trimmed.slice(0, sp)).toLowerCase();
      const arg = sp < 0 ? '' : trimmed.slice(sp + 1).trim();
      const items: OmniboxItem[] = [];
      if ((trigger === '/' || trigger === '>') && hasSpace && head === 'theme') {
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
      if ((trigger === '/' || trigger === '>') && hasSpace && head === 'focus') {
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
      if ((trigger === '/' || trigger === '>') && hasSpace && head === 'motion') {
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
      const exactSlashMode = trigger === '/' || trigger === '>';
      for (const spec of opts.slashAliases) {
        if (spec.requiresPlugin && opts.isPluginDisabled?.(spec.requiresPlugin)) continue;
        if (exactSlashMode && hasSpace && spec.slash !== head) continue;
        const parsed = exactSlashMode && arg && spec.parseArgs ? spec.parseArgs(arg) : undefined;
        if (exactSlashMode && arg && !spec.parseArgs) continue;
        if (exactSlashMode && arg && parsed === null) continue;
        if (!arg && (spec.slash === 'theme' || spec.slash === 'focus' || spec.slash === 'motion')) {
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

  const mentionProvider: OmniboxProvider = {
    id: 'workbench.omnibox.mentions',
    triggers: ['@'],
    query: ({ query }) => {
      const q = query.trim().toLowerCase();
      const all = opts.getMentionCandidates();
      const rank = (c: MentionCandidate): number => (c.kind === 'role' ? 2 : c.online !== false ? 0 : 1);
      return [...all]
        .filter((c) => !q || c.id.toLowerCase().includes(q) || (c.role?.toLowerCase().includes(q) ?? false))
        .sort((a, b) => rank(a) - rank(b) || a.id.localeCompare(b.id))
        .map((c): OmniboxItem => {
          const token = c.kind === 'role' && !c.id.startsWith('role:') ? `role:${c.id}` : c.id;
          const desc = c.kind === 'role' ? 'Role mention' : [c.role, c.status ?? (c.online === false ? 'offline' : 'online')].filter(Boolean).join(' \u00b7 ');
          return {
            id: `mention:${token}`,
            label: token,
            description: desc,
            insertText: `@${token}`,
            icon: c.kind === 'role' ? 'user' : 'bot',
            scoreBoost: c.online !== false ? 60 : 0,
          };
        });
    },
  };

  const syncProviders = (): void => {
    const extra = opts.extraProviders.value;
    const mentions = opts.getMentionCandidates();
    untrack(() => {
      const hasPluginMentions = extra.some((p) => p.triggers?.includes('@'));
      const swarmDisabled = Boolean(opts.isPluginDisabled?.('swarm')) && mentions.length === 0;
      box.providers = (hasPluginMentions && mentions.length === 0) || swarmDisabled
        ? [slashProvider, ...extra]
        : [slashProvider, mentionProvider, ...extra];
    });
  };

  const applyTargetUi = (t: WorkbenchOmniboxTarget, viewId: string): void => {
    const key = targetKey(t);
    const changed = key !== activeKey;
    const prevBoxTargetId = box.target?.id ?? '';
    const nextBoxTarget = t.kind === 'thread' && viewId !== 'chat'
      ? { id: key, label: 'Thread', clearable: true }
      : null;
    const nextBoxTargetId = nextBoxTarget?.id ?? '';
    const targetChipSwapped = prevBoxTargetId !== nextBoxTargetId;
    if (changed || targetChipSwapped) {
      saveCurrentDraft();
    }
    if (changed) {
      activeKey = key;
    }
    syncingTarget = true;
    try {
      box.target = nextBoxTarget;
      box.placeholder = t.kind === 'thread' ? THREAD_PLACEHOLDER : OMNI_PLACEHOLDER;
      wrap.dataset['targetKind'] = t.kind;
      wrap.dataset['targetKey'] = key;
      const lbl = box.querySelector<HTMLElement>('[data-part="target-label"]');
      if (lbl) lbl.dataset['jumpable'] = nextBoxTarget !== null ? 'true' : 'false';
    } finally {
      syncingTarget = false;
    }
    if (changed || targetChipSwapped) loadDraftForKey(key);
  };

  // Initial synchronous 0-RTT draft restore.
  applyTargetUi(target.peek(), opts.view.peek());
  loadDraftForKey(activeKey);

  const stopTarget = effect(() => {
    const t = target.value;
    const v = opts.view.value;
    untrack(() => applyTargetUi(t, v));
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

  // Clicking the target pill label (not the × button) jumps back to Chat + open thread with draft & focus intact.
  box.addEventListener('click', (ev) => {
    const el = ev.target instanceof Element ? ev.target.closest('[data-part="target-label"]') : null;
    if (!el) return;
    const t = target.peek();
    if (t.kind === 'thread' && opts.view.peek() !== 'chat') {
      ev.preventDefault();
      opts.jumpToChat(t.threadId);
      box.openAndFocus();
    }
  }, { signal: opts.signal });

  box.addEventListener('imp-input', () => {
    if (syncingTarget) return;
    const val = box.value;
    const slash = parseSlashCommand(val);
    if (slash !== null) {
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
    setHint(`Unknown command ${slash.raw} \u2014 Shift+Enter for newline or leading space to send literally`);
    return false;
  };

  // Capture Backspace on empty input (chip dismissal) and Enter on unrecognized /command (leak guard).
  const inp = box.inputElement;
  if (inp) {
    inp.addEventListener('select', () => {
      if (parseSlashCommand(box.value) === null) {
        savedSel = [inp.selectionStart ?? 0, inp.selectionEnd ?? 0];
      }
    }, { signal: opts.signal });

    inp.addEventListener('keydown', (ev: KeyboardEvent) => {
      if (isImeComposing(ev)) return;
      const plain = !ev.ctrlKey && !ev.metaKey && !ev.altKey && !ev.shiftKey;
      if (ev.key === 'Backspace' && plain) {
        const t = target.peek();
        if (
          t.kind === 'thread' &&
          box.target !== null &&
          inp.value.length === 0 &&
          (inp.selectionStart ?? 0) === 0 &&
          (inp.selectionEnd ?? 0) === 0 &&
          attachments.length === 0
        ) {
          ev.preventDefault();
          opts.chipDismissed.value = true;
        }
        return;
      }
      if (ev.key === 'Enter' && plain) {
        const slash = parseSlashCommand(inp.value);
        if (slash !== null) {
          const spec = aliasMap.get(slash.name);
          const hasExactWithArg = Boolean(spec && slash.arg && spec.parseArgs && spec.parseArgs(slash.arg) !== null);
          const hasSelectedOption = box.popupOpen && inp.hasAttribute('aria-activedescendant');
          if (hasExactWithArg || !hasSelectedOption) {
            ev.preventDefault();
            ev.stopImmediatePropagation();
            void runDirectSlash(slash);
          }
          return;
        }
        if (inp.value.trim().length === 0 && attachments.length > 0 && !box.popupOpen) {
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
          if (activeKey === originKey) {
            attachments = [...attachments, uploaded];
            renderAttachments();
            saveCurrentDraft();
          } else {
            const existing = opts.drafts.get(originKey);
            opts.drafts.set(originKey, {
              ...existing,
              attachments: Object.freeze([...existing.attachments, uploaded]),
              updatedMs: Date.now(),
            });
          }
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

    // Same-frame local clear + focus retention + optimistic durable outbox commit.
    batch(() => {
      attachments = [];
      savedSel = [0, 0];
      preSlashText = null;
      opts.drafts.clear(curKey);
    });
    renderAttachments();
    setHint('');
    wrap.dataset['commandMode'] = 'false';

    void opts.dispatcher.dispatch(
      'swarm.message.send',
      {
        body,
        mentions: [...mentions],
        attachments: sentAttachments,
        ...(curTarget.kind === 'thread' ? { replyTo: curTarget.threadId } : {}),
      },
      { source: 'omnibox', target: box },
    );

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
    box.openAndFocus();
    return true;
  };

  box.addEventListener('imp-action', (ev: Event) => {
    const detail = (ev as CustomEvent<{ id?: string; value?: string }>).detail;
    if (!detail) return;
    if (detail.id === 'clear-target') {
      ev.preventDefault();
      opts.chipDismissed.value = true;
      box.openAndFocus();
      return;
    }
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
      const key = targetKey(restoreTarget);
      const merged = mergeRestoredDraft(opts.drafts.get(key), body, atts);
      opts.drafts.set(key, merged);
      if (key === activeKey) loadDraftForKey(key);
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
