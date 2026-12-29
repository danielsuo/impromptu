// Shared 1:1 native-to-web intake contract, boundary parsers, bounded chunked
// share-item reader, and idempotent buffered action router (iOS, Android & PWA).
// Standalone lazy module (zero paired CSS, zero DOM component imports, zero /api/ calls).

export const NATIVE_INTAKE_EVENT = 'imp:native-action' as const;
export const ANDROID_ZONE_A_ORIGIN = 'https://appassets.androidplatform.net' as const;

/** Canonical bounds matching iOS `NativeIntakeLimits` and Android `NativeIntakeConstants`. */
export const NATIVE_INTAKE_LIMITS = Object.freeze({
  maxShareItems: 10,
  maxShareItemBytes: 25 * 1024 * 1024,
  maxShareTotalBytes: 50 * 1024 * 1024,
  maxPreviewImageBytes: 8 * 1024 * 1024,
  maxInlineTextBytes: 32 * 1024,
  maxTitleBytes: 512,
  maxUrlBytes: 8 * 1024,
  maxIncomingUrlBytes: 128,
  maxFilenameBytes: 128,
  maxMimeBytes: 127,
  defaultReadChunkBytes: 1_048_576,
  maxReadChunkBytes: 2_097_152,
  maxReadChunksPerItem: 1024,
  maxPendingActions: 32,
  maxSeenShareIds: 256,
  defaultShortcutDedupMs: 400,
  defaultMime: 'application/octet-stream',
} as const);

export const SAFE_PREVIEW_IMAGE_MIMES: ReadonlySet<string> = new Set([
  'image/png',
  'image/jpeg',
  'image/webp',
  'image/gif',
]);

const ALLOWED_MIME_TOP_LEVEL: ReadonlySet<string> = new Set([
  'text',
  'image',
  'audio',
  'video',
  'application',
  'font',
  'model',
  'message',
]);

const UUID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const MIME_SUBTYPE_RE = /^[a-z0-9][a-z0-9!#$&^_.+-]*$/;
const UNSAFE_PATH_CHAR_RE = /[\u0000-\u001f\u007f-\u009f/\\:*?"<>|\u200e\u200f\u202a-\u202e\u2066-\u2069]/;
const UNSAFE_PATH_CHAR_GLOBAL_RE = /[\u0000-\u001f\u007f-\u009f/\\:*?"<>|\u200e\u200f\u202a-\u202e\u2066-\u2069]/g;
const CTRL_OR_SPACE_RE = /[\u0000-\u0020\u007f]/;
const BASE64_WS_RE = /[\r\n\t ]+/g;
const BASE64_RE = /^(?:[A-Za-z0-9+/]{4})*(?:[A-Za-z0-9+/]{2}==|[A-Za-z0-9+/]{3}=)?$/;

const utf8Encoder = new TextEncoder();

export type NativeShortcutKind = 'record' | 'capture' | 'search';
export type NativeActionSource = 'native' | 'web';
export type MicPermissionStatus = 'granted' | 'denied' | 'prompt';

export interface NativeShareItem {
  readonly mime: string;
  readonly name: string;
  readonly size: number;
  readonly path: string;
}

export interface NativeShortcutAction {
  readonly type: 'shortcut';
  readonly action: NativeShortcutKind;
}

export interface NativeShareAction {
  readonly type: 'share';
  readonly id: string;
  readonly text?: string;
  readonly url?: string;
  readonly title?: string;
  readonly items: readonly NativeShareItem[];
  readonly skippedItems?: number;
}

export type NativeAction = NativeShortcutAction | NativeShareAction;

export interface ReadShareItemArgs {
  readonly id: string;
  readonly path: string;
  readonly offset?: number;
  readonly length?: number;
}

export interface ShareItemChunk {
  readonly base64: string;
  readonly offset?: number;
  readonly bytesRead?: number;
  readonly size?: number;
  readonly eof: boolean;
  readonly mime?: string;
  readonly name?: string;
}

export interface ImpNativeIntakeBridge {
  ready(): Promise<{ readonly ok?: boolean }>;
  drainPending(): Promise<{ readonly actions?: readonly unknown[] }>;
  readShareItem(args: ReadShareItemArgs): Promise<ShareItemChunk>;
  clearShare(args: { readonly id: string }): Promise<{ readonly ok?: boolean; readonly deleted?: boolean }>;
  checkMicrophonePermission?(): Promise<{ readonly status?: string }>;
  /** Exposed on Android; iOS prompts via `getUserMedia` + `WKUIDelegate`. */
  requestMicrophonePermission?(): Promise<{ readonly status?: string }>;
}

export interface NativeIntakeLocationLike {
  readonly origin?: string;
  readonly pathname?: string;
  readonly search?: string;
  readonly hash?: string;
}

export interface NativeIntakeHistoryLike {
  readonly state?: unknown;
  replaceState(data: unknown, unused: string, url?: string | null): void;
}

export interface NativeIntakeDocumentLike {
  readonly visibilityState?: string;
  addEventListener(type: string, listener: EventListener, opts?: AddEventListenerOptions): void;
  removeEventListener(type: string, listener: EventListener): void;
}

export interface NativeIntakeWindowLike {
  ImpNativeIntake?: unknown;
  __impPendingNativeActions?: unknown;
  __impDispatchNativeAction?: ((payload: unknown) => boolean) | undefined;
  readonly location?: NativeIntakeLocationLike;
  readonly history?: NativeIntakeHistoryLike;
  readonly document?: NativeIntakeDocumentLike;
  addEventListener(type: string, listener: EventListener, opts?: AddEventListenerOptions): void;
  removeEventListener(type: string, listener: EventListener): void;
}

export interface ReadShareItemOptions {
  readonly id: string;
  readonly path: string;
  readonly expectedMime?: string;
  readonly expectedName?: string;
  readonly maxBytes?: number;
  readonly chunkBytes?: number;
  readonly signal?: AbortSignal;
  readonly onProgress?: (bytesRead: number, totalBytes: number | null) => void;
}

export interface LoadedShareItem {
  readonly blob: Blob;
  readonly file: File;
  readonly mime: string;
  readonly name: string;
  readonly size: number;
}

export interface NativeActionRouterOptions {
  readonly window?: NativeIntakeWindowLike | null;
  readonly bridge?: ImpNativeIntakeBridge | null;
  /** Initial `location.search` captured before shell routing rewrites the URL. */
  readonly initialSearch?: string;
  /** Parse and strip `/?action=` / `/?share=1` query params once on `start()`. Default true. */
  readonly consumeUrl?: boolean;
  /** Deduplication window for distinct-object duplicate shortcuts (ms). Default 400. */
  readonly shortcutDedupMs?: number;
  readonly now?: () => number;
  /**
   * Return true to leave an incoming native action buffered in
   * `window.__impPendingNativeActions` (returning `false` from
   * `__impDispatchNativeAction`) so iOS can reclaim it on Zone A -> Zone B handoff.
   */
  readonly shouldDefer?: (action: NativeAction, source: NativeActionSource) => boolean;
  readonly onAction: (action: NativeAction, source: NativeActionSource) => void | Promise<void>;
  readonly onError?: (err: unknown, context: string) => void;
  readonly signal?: AbortSignal;
}

export interface NativeActionRouter {
  readonly bridge: ImpNativeIntakeBridge | null;
  start(): Promise<void>;
  drain(): Promise<void>;
  dispatch(raw: unknown, source?: NativeActionSource): boolean;
  dispatchDeepLink(url: string, source?: NativeActionSource): boolean;
  /** Clears the active/burst guard for `action` once its UI closes so immediate reopen works. */
  releaseShortcut(action: NativeShortcutKind): void;
  dispose(): void;
}

function isRecord(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null && !Array.isArray(v);
}

function utf8ByteLength(s: string): number {
  return utf8Encoder.encode(s).byteLength;
}

function clampUtf8(raw: string, maxBytes: number): string {
  if (raw.length * 3 <= maxBytes) return raw;
  const bytes = utf8Encoder.encode(raw);
  if (bytes.byteLength <= maxBytes) return raw;
  let end = maxBytes;
  while (end > 0 && (bytes[end]! & 0xc0) === 0x80) end -= 1;
  return new TextDecoder('utf-8', { fatal: false }).decode(bytes.subarray(0, end));
}

export function isShortcutKind(raw: unknown): raw is NativeShortcutKind {
  return raw === 'record' || raw === 'capture' || raw === 'search';
}

export function normalizeShareId(raw: unknown): string | null {
  if (typeof raw !== 'string' || !UUID_RE.test(raw)) return null;
  return raw.toLowerCase();
}

export function isValidShareId(raw: unknown): raw is string {
  return normalizeShareId(raw) !== null;
}

export function isSafeShareRelativePath(raw: unknown): raw is string {
  if (typeof raw !== 'string' || raw.length === 0) return false;
  if (raw.startsWith('.') || raw.endsWith('.') || raw.includes('..')) return false;
  if (raw.trim() !== raw) return false;
  if (UNSAFE_PATH_CHAR_RE.test(raw)) return false;
  return utf8ByteLength(raw) <= NATIVE_INTAKE_LIMITS.maxFilenameBytes;
}

export function sanitizeShareMime(raw: unknown): string {
  if (typeof raw !== 'string') return NATIVE_INTAKE_LIMITS.defaultMime;
  const base = (raw.split(';', 1)[0] ?? '').trim().toLowerCase();
  if (!base || base.length > NATIVE_INTAKE_LIMITS.maxMimeBytes) {
    return NATIVE_INTAKE_LIMITS.defaultMime;
  }
  const parts = base.split('/');
  if (parts.length !== 2) return NATIVE_INTAKE_LIMITS.defaultMime;
  const [top, sub] = parts;
  if (!top || !sub || !ALLOWED_MIME_TOP_LEVEL.has(top) || !MIME_SUBTYPE_RE.test(sub)) {
    return NATIVE_INTAKE_LIMITS.defaultMime;
  }
  return `${top}/${sub}`;
}

export function sanitizeShareFilename(raw: unknown, fallback = 'attachment'): string {
  if (typeof raw !== 'string') return fallback;
  const leaf = raw.split(/[/\\]/).pop() ?? '';
  const cleaned = leaf.replace(UNSAFE_PATH_CHAR_GLOBAL_RE, '_').trim().replace(/^\.+|\.+$/g, '');
  if (!cleaned) return fallback;
  return clampUtf8(cleaned, NATIVE_INTAKE_LIMITS.maxFilenameBytes) || fallback;
}

export function sanitizeShareHttpUrl(raw: unknown): string | null {
  if (typeof raw !== 'string') return null;
  const trimmed = raw.trim();
  if (!trimmed || CTRL_OR_SPACE_RE.test(trimmed)) return null;
  if (utf8ByteLength(trimmed) > NATIVE_INTAKE_LIMITS.maxUrlBytes) return null;
  try {
    const parsed = new URL(trimmed);
    if (parsed.protocol !== 'https:' && parsed.protocol !== 'http:') return null;
    if (!parsed.hostname) return null;
    return parsed.href;
  } catch {
    return null;
  }
}

export function isAndroidZoneAOrigin(origin: string | null | undefined): boolean {
  if (typeof origin !== 'string') return false;
  const trimmed = origin.trim();
  if (!trimmed || CTRL_OR_SPACE_RE.test(trimmed)) return false;
  try {
    const u = new URL(trimmed);
    return (
      u.protocol === 'https:'
      && u.hostname.toLowerCase() === 'appassets.androidplatform.net'
      && (u.port === '' || u.port === '443')
      && !u.username
      && !u.password
      && (u.pathname === '' || u.pathname === '/')
      && !u.search
      && !u.hash
    );
  } catch {
    return false;
  }
}

export function normalizeMicPermissionStatus(raw: unknown): MicPermissionStatus {
  if (raw === 'granted' || raw === 'denied' || raw === 'prompt') return raw;
  return 'prompt';
}

export function detectNativeIntakeBridge(
  win: { readonly ImpNativeIntake?: unknown } | null | undefined =
    typeof globalThis.window !== 'undefined'
      ? (globalThis.window as unknown as { readonly ImpNativeIntake?: unknown })
      : null,
): ImpNativeIntakeBridge | null {
  const cand = win?.ImpNativeIntake;
  if (!isRecord(cand)) return null;
  if (
    typeof cand['ready'] !== 'function'
    || typeof cand['drainPending'] !== 'function'
    || typeof cand['readShareItem'] !== 'function'
    || typeof cand['clearShare'] !== 'function'
  ) {
    return null;
  }
  return cand as unknown as ImpNativeIntakeBridge;
}

/** Strictly parses `impromptu://action/{record,capture,search}` deep links. */
export function parseIntakeDeepLink(raw: unknown): NativeShortcutAction | null {
  if (typeof raw !== 'string' || !raw || raw.includes('\\') || CTRL_OR_SPACE_RE.test(raw)) {
    return null;
  }
  if (utf8ByteLength(raw) > NATIVE_INTAKE_LIMITS.maxIncomingUrlBytes) return null;
  try {
    const u = new URL(raw);
    if (u.protocol.toLowerCase() !== 'impromptu:') return null;
    if (u.hostname.toLowerCase() !== 'action') return null;
    if (u.username || u.password || u.port || u.search || u.hash) return null;
    if (raw.includes('?') || raw.includes('#') || raw.includes('%')) return null;
    const action = u.pathname.startsWith('/') ? u.pathname.slice(1) : '';
    return isShortcutKind(action) ? Object.freeze({ type: 'shortcut', action }) : null;
  } catch {
    return null;
  }
}

/** Parses and sanitizes one raw `NativeAction` object received across `ImpNativeIntake`. */
export function parseNativeAction(raw: unknown): NativeAction | null {
  if (!isRecord(raw)) return null;
  const type = raw['type'];
  if (type === 'shortcut') {
    const action = raw['action'];
    return isShortcutKind(action) ? Object.freeze({ type: 'shortcut', action }) : null;
  }
  if (type !== 'share') return null;
  const id = normalizeShareId(raw['id']);
  if (!id) return null;

  const rawTitle = typeof raw['title'] === 'string' ? raw['title'].trim() : '';
  const title = rawTitle ? clampUtf8(rawTitle, NATIVE_INTAKE_LIMITS.maxTitleBytes) : undefined;
  const rawText = typeof raw['text'] === 'string' ? raw['text'] : '';
  const text = rawText.trim() ? clampUtf8(rawText, NATIVE_INTAKE_LIMITS.maxInlineTextBytes) : undefined;
  const url = sanitizeShareHttpUrl(raw['url']) ?? undefined;

  const rawItems = Array.isArray(raw['items']) ? raw['items'] : [];
  const items: NativeShareItem[] = [];
  let skipped = 0;
  let totalBytes = 0;
  for (let i = 0; i < rawItems.length; i += 1) {
    if (items.length >= NATIVE_INTAKE_LIMITS.maxShareItems) {
      skipped += 1;
      continue;
    }
    const entry = rawItems[i];
    if (!isRecord(entry)) {
      skipped += 1;
      continue;
    }
    const path = entry['path'];
    const size = entry['size'];
    if (
      !isSafeShareRelativePath(path)
      || typeof size !== 'number'
      || !Number.isSafeInteger(size)
      || size < 0
      || size > NATIVE_INTAKE_LIMITS.maxShareItemBytes
      || totalBytes + size > NATIVE_INTAKE_LIMITS.maxShareTotalBytes
    ) {
      skipped += 1;
      continue;
    }
    totalBytes += size;
    items.push(
      Object.freeze({
        mime: sanitizeShareMime(entry['mime']),
        name: sanitizeShareFilename(entry['name'], path),
        size,
        path,
      }),
    );
  }

  return Object.freeze({
    type: 'share',
    id,
    ...(title !== undefined ? { title } : {}),
    ...(text !== undefined ? { text } : {}),
    ...(url !== undefined ? { url } : {}),
    items: Object.freeze(items),
    ...(skipped > 0 ? { skippedItems: skipped } : {}),
  });
}

let webShareSeq = 0;

/**
 * Parses PWA App Shortcut (`/?action=record|capture|search`) and Web Share Target
 * (`/?share=1&title=...&text=...&url=...`) query strings.
 */
export function parseIntakeUrlParams(search: string): NativeAction | null {
  if (!search) return null;
  const params = new URLSearchParams(search.startsWith('?') ? search.slice(1) : search);
  const actionRaw = (params.get('action') ?? '').trim().toLowerCase();
  if (isShortcutKind(actionRaw)) {
    return Object.freeze({ type: 'shortcut', action: actionRaw });
  }
  const shareFlag = (params.get('share') ?? '').trim().toLowerCase();
  const isExplicitShare = shareFlag === '1' || shareFlag === 'true' || actionRaw === 'share';
  // W3C Web Share Target GET replaces the action URL's query string, so the
  // manifest uses namespaced `share_*` params (avoiding collision with `?url=`).
  const hasNamespacedShare =
    params.has('share_title') || params.has('share_text') || params.has('share_url');
  if (!isExplicitShare && !hasNamespacedShare) return null;

  const rawTitle = (params.get('share_title') ?? (isExplicitShare ? params.get('title') : null) ?? '').trim();
  const rawText = params.get('share_text') ?? (isExplicitShare ? params.get('text') : null) ?? '';
  const rawUrl = (params.get('share_url') ?? (isExplicitShare ? params.get('url') : null) ?? '').trim();
  const title = rawTitle ? clampUtf8(rawTitle, NATIVE_INTAKE_LIMITS.maxTitleBytes) : undefined;
  let url = sanitizeShareHttpUrl(rawUrl) ?? undefined;
  let text = rawText.trim() ? clampUtf8(rawText, NATIVE_INTAKE_LIMITS.maxInlineTextBytes) : undefined;
  // Android Chrome often shares a bare URL inside `text` when `url` is omitted.
  if (!url && text) {
    const asUrl = sanitizeShareHttpUrl(text);
    if (asUrl) {
      url = asUrl;
      text = undefined;
    }
  }
  webShareSeq += 1;
  return Object.freeze({
    type: 'share',
    id: `web-share-${webShareSeq}`,
    ...(title !== undefined ? { title } : {}),
    ...(text !== undefined ? { text } : {}),
    ...(url !== undefined ? { url } : {}),
    items: Object.freeze([]),
  });
}

/** Removes consumed PWA intake query params while preserving all other params and hash. */
export function stripIntakeUrlParams(loc: NativeIntakeLocationLike): string | null {
  const rawSearch = loc.search ?? '';
  if (!rawSearch) return null;
  const params = new URLSearchParams(rawSearch.startsWith('?') ? rawSearch.slice(1) : rawSearch);
  let changed = false;
  const actionRaw = (params.get('action') ?? '').trim().toLowerCase();
  if (isShortcutKind(actionRaw) || actionRaw === 'share') {
    params.delete('action');
    changed = true;
  }
  for (const key of ['share_title', 'share_text', 'share_url']) {
    if (params.has(key)) {
      params.delete(key);
      changed = true;
    }
  }
  const shareFlag = (params.get('share') ?? '').trim().toLowerCase();
  if (shareFlag === '1' || shareFlag === 'true' || actionRaw === 'share') {
    for (const key of ['share', 'title', 'text', 'url']) {
      if (params.has(key)) {
        params.delete(key);
        changed = true;
      }
    }
  }
  if (!changed) return null;
  const nextQs = params.toString();
  return `${loc.pathname || '/'}${nextQs ? `?${nextQs}` : ''}${loc.hash ?? ''}`;
}

export function decodeBase64Strict(raw: string): Uint8Array {
  const clean = raw.replace(BASE64_WS_RE, '');
  if (!clean) return new Uint8Array(0);
  if (!BASE64_RE.test(clean)) {
    throw new Error('Invalid base64 payload in staged share chunk.');
  }
  const bin = atob(clean);
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i += 1) {
    out[i] = bin.charCodeAt(i);
  }
  return out;
}

function throwIfAborted(signal: AbortSignal | undefined): void {
  if (signal?.aborted) {
    throw new DOMException('Share item read aborted.', 'AbortError');
  }
}

/**
 * Reassembles a staged native share attachment via bounded sequential
 * `ImpNativeIntake.readShareItem({ id, path, offset, length })` calls until `eof: true`.
 */
export async function readShareItemBlob(
  bridge: Pick<ImpNativeIntakeBridge, 'readShareItem'>,
  opts: ReadShareItemOptions,
): Promise<LoadedShareItem> {
  const id = normalizeShareId(opts.id);
  if (!id) throw new Error('Invalid share identifier.');
  if (!isSafeShareRelativePath(opts.path)) throw new Error('Invalid share item path.');
  const maxBytes = Math.min(
    NATIVE_INTAKE_LIMITS.maxShareItemBytes,
    Math.max(0, Math.trunc(opts.maxBytes ?? NATIVE_INTAKE_LIMITS.maxShareItemBytes)),
  );
  const chunkBytes = Math.min(
    NATIVE_INTAKE_LIMITS.maxReadChunkBytes,
    Math.max(1, Math.trunc(opts.chunkBytes ?? NATIVE_INTAKE_LIMITS.defaultReadChunkBytes)),
  );

  const chunks: Uint8Array[] = [];
  let offset = 0;
  let mime = sanitizeShareMime(opts.expectedMime);
  let name = sanitizeShareFilename(opts.expectedName, opts.path);
  let totalHint: number | null = null;

  for (let step = 0; step < NATIVE_INTAKE_LIMITS.maxReadChunksPerItem; step += 1) {
    throwIfAborted(opts.signal);
    const remaining = maxBytes - offset;
    const length = remaining > 0 ? Math.min(chunkBytes, remaining) : 1;
    const chunk = await bridge.readShareItem({ id, path: opts.path, offset, length });
    throwIfAborted(opts.signal);
    if (!isRecord(chunk) || typeof chunk['base64'] !== 'string' || typeof chunk['eof'] !== 'boolean') {
      throw new Error('Malformed readShareItem response.');
    }
    if (chunk['offset'] !== undefined && chunk['offset'] !== offset) {
      throw new Error(`Unexpected share chunk offset (expected ${offset}).`);
    }
    if (typeof chunk['size'] === 'number' && Number.isSafeInteger(chunk['size']) && chunk['size'] >= 0) {
      if (chunk['size'] > maxBytes) {
        throw new Error(`${name} exceeds the maximum allowed attachment size.`);
      }
      totalHint = chunk['size'];
    }
    const bytes = decodeBase64Strict(chunk['base64']);
    if (chunk['bytesRead'] !== undefined && chunk['bytesRead'] !== bytes.byteLength) {
      throw new Error('Share chunk byte length mismatch.');
    }
    if (offset + bytes.byteLength > maxBytes) {
      throw new Error(`${name} exceeds the maximum allowed attachment size.`);
    }
    if (typeof chunk['mime'] === 'string' && chunk['mime'].trim()) {
      mime = sanitizeShareMime(chunk['mime']);
    }
    if (typeof chunk['name'] === 'string' && chunk['name'].trim()) {
      name = sanitizeShareFilename(chunk['name'], name);
    }
    if (bytes.byteLength > 0) {
      chunks.push(bytes);
      offset += bytes.byteLength;
      opts.onProgress?.(offset, totalHint);
    }
    if (chunk['eof']) {
      const merged = new Uint8Array(offset);
      let cursor = 0;
      for (const part of chunks) {
        merged.set(part, cursor);
        cursor += part.byteLength;
      }
      const blob = new Blob([merged], { type: mime });
      const file = new File([blob], name, { type: mime });
      return Object.freeze({ blob, file, mime, name, size: offset });
    }
    if (bytes.byteLength === 0) {
      throw new Error('Share item reader stalled with an empty non-EOF chunk.');
    }
  }
  throw new Error('Share item exceeded maximum chunk count.');
}

/** Idempotently clears a native staged share directory (no-op for synthetic web shares). */
export async function clearNativeShare(
  bridge: Pick<ImpNativeIntakeBridge, 'clearShare'> | null | undefined,
  id: string,
): Promise<boolean> {
  const canonical = normalizeShareId(id);
  if (!bridge || !canonical || typeof bridge.clearShare !== 'function') return false;
  try {
    await bridge.clearShare({ id: canonical });
    return true;
  } catch {
    return false;
  }
}

/** Removes `payload` by reference from `win.__impPendingNativeActions` if present. */
function splicePendingRef(win: NativeIntakeWindowLike | null, payload: unknown): void {
  if (!win || !Array.isArray(win.__impPendingNativeActions)) return;
  const idx = win.__impPendingNativeActions.indexOf(payload);
  if (idx !== -1) win.__impPendingNativeActions.splice(idx, 1);
}

/**
 * Installs the shared buffered native-action router on `window`, deduplicating
 * `push` + `__impDispatchNativeAction` + `CustomEvent('imp:native-action')` +
 * `drainPending()` across both cold start and warm foreground resume.
 */
export function createNativeActionRouter(opts: NativeActionRouterOptions): NativeActionRouter {
  const win: NativeIntakeWindowLike | null =
    opts.window !== undefined
      ? opts.window
      : typeof globalThis.window !== 'undefined'
        ? (globalThis.window as unknown as NativeIntakeWindowLike)
        : null;
  const bridge = opts.bridge !== undefined ? opts.bridge : detectNativeIntakeBridge(win);
  const consumeUrl = opts.consumeUrl !== false;
  const dedupMs = Math.max(0, opts.shortcutDedupMs ?? NATIVE_INTAKE_LIMITS.defaultShortcutDedupMs);
  const now = opts.now ?? (() => Date.now());

  const seenRefs = new WeakSet<object>();
  const seenShareIds = new Set<string>();
  const lastShortcutAt = new Map<NativeShortcutKind, number>();
  let disposed = false;
  let started = false;
  let urlConsumed = false;
  let drainInFlight: Promise<void> | null = null;
  let drainAgain = false;

  const report = (err: unknown, ctx: string): void => {
    try {
      opts.onError?.(err, ctx);
    } catch {
      /* ignore observer failure */
    }
  };

  const rememberShareId = (id: string): void => {
    seenShareIds.add(id);
    while (seenShareIds.size > NATIVE_INTAKE_LIMITS.maxSeenShareIds) {
      const oldest = seenShareIds.values().next().value;
      if (oldest === undefined) break;
      seenShareIds.delete(oldest);
    }
  };

  const deliver = (raw: unknown, source: NativeActionSource, preParsed?: NativeAction): boolean => {
    if (disposed) return false;
    const isObj = typeof raw === 'object' && raw !== null;
    if (isObj && seenRefs.has(raw)) {
      splicePendingRef(win, raw);
      return true;
    }
    const action = preParsed ?? parseNativeAction(raw);
    if (!action) {
      if (isObj) seenRefs.add(raw);
      splicePendingRef(win, raw);
      return false;
    }
    if (opts.shouldDefer?.(action, source)) {
      // Leave untouched in `__impPendingNativeActions` so iOS can reclaim for Zone B.
      return false;
    }
    if (isObj) seenRefs.add(raw);
    splicePendingRef(win, raw);

    if (action.type === 'share') {
      if (seenShareIds.has(action.id)) return true;
      rememberShareId(action.id);
    } else {
      const prev = lastShortcutAt.get(action.action);
      const t = now();
      if (prev !== undefined && t - prev < dedupMs) return true;
      lastShortcutAt.set(action.action, t);
    }

    try {
      const res = opts.onAction(action, source);
      if (res && typeof (res as Promise<void>).catch === 'function') {
        void (res as Promise<void>).catch((err: unknown) => report(err, `action:${action.type}`));
      }
    } catch (err) {
      report(err, `action:${action.type}`);
    }
    return true;
  };

  const drainLocal = (): void => {
    if (disposed || !win || !Array.isArray(win.__impPendingNativeActions)) return;
    // Snapshot so deferred entries remain in place while consumed entries are spliced out.
    const snapshot = win.__impPendingNativeActions.slice(0, NATIVE_INTAKE_LIMITS.maxPendingActions);
    for (const item of snapshot) {
      deliver(item, 'native');
    }
  };

  const consumeInitialUrl = (): void => {
    if (disposed || !consumeUrl || urlConsumed) return;
    urlConsumed = true;
    const search = opts.initialSearch !== undefined ? opts.initialSearch : (win?.location?.search ?? '');
    const action = parseIntakeUrlParams(search);
    if (!action) return;
    if (win?.location && win.history && typeof win.history.replaceState === 'function') {
      const cleaned = stripIntakeUrlParams(win.location);
      if (cleaned !== null) {
        try {
          win.history.replaceState(win.history.state ?? null, '', cleaned);
        } catch (err) {
          report(err, 'replaceState');
        }
      }
    }
    deliver(action, 'web', action);
  };

  const runDrain = async (callReady: boolean): Promise<void> => {
    if (disposed) return;
    drainLocal();
    if (bridge) {
      if (callReady) {
        try {
          await bridge.ready();
        } catch (err) {
          report(err, 'ready');
        }
      }
      if (disposed) return;
      // Avoid calling `drainPending()` when a pending shortcut would be deferred by Zone A
      // (iOS `drainPending` marks remote items consumed for the caller surface).
      const probeDefer = opts.shouldDefer?.({ type: 'shortcut', action: 'record' }, 'native') === true;
      if (!probeDefer) {
        try {
          const res = await bridge.drainPending();
          const actions = res && Array.isArray(res.actions) ? res.actions : [];
          for (const item of actions) {
            if (!deliver(item, 'native') && win && opts.shouldDefer) {
              const parsed = parseNativeAction(item);
              if (parsed && opts.shouldDefer(parsed, 'native')) {
                const pending: unknown[] = Array.isArray(win.__impPendingNativeActions)
                  ? win.__impPendingNativeActions
                  : (win.__impPendingNativeActions = []);
                if (!pending.includes(item)) pending.push(item);
              }
            }
          }
        } catch (err) {
          report(err, 'drainPending');
        }
      }
    }
    drainLocal();
  };

  const scheduleDrain = (callReady: boolean): Promise<void> => {
    if (disposed) return Promise.resolve();
    if (drainInFlight) {
      drainAgain = true;
      return drainInFlight;
    }
    drainInFlight = (async () => {
      let needReady = callReady;
      do {
        drainAgain = false;
        await runDrain(needReady);
        needReady = false;
      } while (drainAgain && !disposed);
    })().finally(() => {
      drainInFlight = null;
    });
    return drainInFlight;
  };

  const prevDispatch = win?.__impDispatchNativeAction;
  const onDispatch = (payload: unknown): boolean => deliver(payload, 'native');
  const onEvent: EventListener = (ev) => {
    const detail = (ev as CustomEvent<unknown>).detail;
    deliver(detail, 'native');
  };
  const onVisibility: EventListener = () => {
    if (disposed || !started) return;
    if (win?.document?.visibilityState === 'visible') {
      void scheduleDrain(false);
    }
  };

  const dispose = (): void => {
    if (disposed) return;
    disposed = true;
    if (win) {
      if (win.__impDispatchNativeAction === onDispatch) {
        if (prevDispatch) win.__impDispatchNativeAction = prevDispatch;
        else delete win.__impDispatchNativeAction;
      }
      win.removeEventListener(NATIVE_INTAKE_EVENT, onEvent);
      win.document?.removeEventListener('visibilitychange', onVisibility);
    }
    opts.signal?.removeEventListener('abort', dispose);
  };

  if (opts.signal?.aborted) {
    disposed = true;
  } else {
    if (win) {
      win.__impDispatchNativeAction = onDispatch;
      win.addEventListener(NATIVE_INTAKE_EVENT, onEvent);
      win.document?.addEventListener('visibilitychange', onVisibility);
    }
    opts.signal?.addEventListener('abort', dispose, { once: true });
  }

  return Object.freeze({
    bridge,
    start(): Promise<void> {
      if (disposed) return Promise.resolve();
      const first = !started;
      started = true;
      drainLocal();
      if (first) consumeInitialUrl();
      return scheduleDrain(first);
    },
    drain(): Promise<void> {
      return scheduleDrain(false);
    },
    dispatch(raw: unknown, source: NativeActionSource = 'web'): boolean {
      return deliver(raw, source);
    },
    dispatchDeepLink(url: string, source: NativeActionSource = 'web'): boolean {
      const action = parseIntakeDeepLink(url);
      return action ? deliver(action, source, action) : false;
    },
    releaseShortcut(action: NativeShortcutKind): void {
      lastShortcutAt.delete(action);
    },
    dispose,
  });
}
