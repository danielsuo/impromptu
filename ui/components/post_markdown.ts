/**
 * @fileoverview Pure Store-free rich Markdown + code-copy + collapsible preview
 * and attachment renderer for message feeds, threads, inbox cards, and comments.
 */

import {
  type CodeHighlightRequest,
  type CodeHighlightResponse,
  type CodeTokenKind,
  type CodeTokenSpan,
  normalizeCodeLanguage,
  tokenizeCodeBlock,
} from './highlight_worker';
import {createIcon, createIconSvg} from './icon';
import {createPopup} from './popup';

export type {CodeTokenKind, CodeTokenSpan};

/** Execution strategy for fenced code block syntax highlighting. */
export type PostHighlightMode = boolean | 'auto' | 'idle' | 'sync';

/** Character threshold at or above which fenced code blocks offload off the main thread. */
export const POST_HIGHLIGHT_OFFLOAD_CHARS = 320;

/** Line-count threshold above which fenced code blocks offload off the main thread. */
const POST_HIGHLIGHT_OFFLOAD_LINES = 10;

/** Upper bound (64 KiB) above which huge pasted dumps skip token DOM allocation. */
export const POST_HIGHLIGHT_MAX_CHARS = 65_536;

const POST_HIGHLIGHT_MAX_TOKENS = 6000;
const POST_HIGHLIGHT_CACHE_MAX_ENTRIES = 128;
const POST_HIGHLIGHT_CACHE_MAX_CHARS = 16_384;
const POST_HIGHLIGHT_WORKER_URL = '/components/highlight_worker.js';
const POST_HIGHLIGHT_WORKER_IDLE_MS = 30_000;
const POST_HIGHLIGHT_FRAME_BUDGET_MS = 4;

const VALID_CODE_TOKEN_KINDS: ReadonlySet<string> = new Set<CodeTokenKind>([
  'kw',
  'str',
  'com',
  'num',
  'type',
  'fn',
  'attr',
  'add',
  'del',
]);

/** Descriptor for an inline message attachment rendered by `renderPostAttachments`. */
export interface PostAttachment {
  id: string;
  filename: string;
  url: string;
  mimeType?: string;
  isImage?: boolean;
}

/** Injected interaction hooks for rendered Markdown message bodies (zero Store coupling). */
export interface PostMarkdownHandlers {
  onChannelClick?: (channel: string, ev: MouseEvent) => void;
  onMentionClick?: (mention: string, ev: MouseEvent) => void;
  onAuxClick?: (artifactId: string, ev: MouseEvent) => void;
  onBlobClick?: (blobSha: string, ev: MouseEvent) => void;
  onCopyCode?: (code: string, language: string) => void;
}

/** Configuration options for `renderPostMarkdown`. */
export interface PostMarkdownOptions extends PostMarkdownHandlers {
  /** Normalize `#channel` tokens before storing on `data-md-channel` (defaults to lowercase without `#`). */
  normalizeChannel?: (raw: string) => string;
  /** Validate URL href safety (defaults to `isSafePostHref`). */
  isSafeHref?: (raw: string) => boolean;
  /** Collapse leading `[AGENTS.md: ...]` receipts into a `<details>` pill (default `true`). */
  collapsibleWatermark?: boolean;
  /** Render a one-click Copy button on fenced code blocks (default `true`). */
  codeCopyButton?: boolean;
  /**
   * Syntax-highlight tagged fenced code blocks (default `'auto'`):
   * short blocks highlight synchronously, heavy blocks offload to a lazy same-origin
   * Web Worker with `requestIdleCallback` fallback (`'idle'` forces idle fallback,
   * `'sync'` forces synchronous, `false` disables highlighting).
   */
  highlightCode?: PostHighlightMode;
  /** Optional line threshold above which long posts collapse behind a `Show more` toggle. */
  collapseAfterLines?: number;
  /** Optional character threshold above which long posts collapse behind a `Show more` toggle. */
  collapseAfterChars?: number;
  /** Extra CSS classes added to the root `.imp-md-body` element. */
  className?: string;
}

/** Options for `renderPostAttachments`. */
export interface PostAttachmentsOptions {
  /** Custom handler for clicking an image thumbnail (defaults to `<imp-popup>` lightbox). */
  onOpenImage?: (att: PostAttachment, anchor: HTMLElement) => void;
  /** Extra CSS classes added to the `.imp-md-attachments` container. */
  className?: string;
}

const MD_COPY_ICON_PATHS: readonly string[] = [
  'M8 8a2 2 0 0 1 2-2h8a2 2 0 0 1 2 2v10a2 2 0 0 1-2 2h-8a2 2 0 0 1-2-2V8Z',
  'M4 16c-1.1 0-2-.9-2-2V4c0-1.1.9-2 2-2h10c1.1 0 2 .9 2 2',
];

const MD_PAPERCLIP_PATHS: readonly string[] = [
  'm21.44 11.05-9.19 9.19a6 6 0 0 1-8.49-8.49l8.57-8.57A4 4 0 1 1 18 8.84l-8.59 8.57a2 2 0 0 1-2.83-2.83l8.49-8.48',
];

const MD_INLINE_TOKEN_RE =
  /(`[^`\n]+`|\*\*(?:`[^`\n]+`|[^*`\n])+\*\*|~~(?:`[^`\n]+`|[^~`\n])+~~|<u>[^<\n]+<\/u>|\*(?:`[^`\n]+`|[^*`\n])+\*|\[[^\]\n]+\]\([^)\s]+\)|aux:\/\/[A-Za-z0-9_-]{1,64}|artifact:\/\/[a-fA-F0-9]{64}|https?:\/\/[^\s<>)]+|(?:^|(?<=[^\w.]))@[a-zA-Z0-9][a-zA-Z0-9_.:-]*|(?:^|(?<=[^\w]))#[a-zA-Z0-9][a-zA-Z0-9_.:/-]*)/g;

const MD_WATERMARK_RE =
  /^\s*(?:`?\[AGENTS\.md:\s*([^\]\n]+)\]`?|\(`?\[AGENTS\.md:\s*([^\]\n]+)\]`?(?:,\s*[^)\n]+)?\))\s*(?:[—\-–|·]\s*)?/i;

type AppliedHighlightSource = 'sync' | 'worker' | 'idle' | 'cache';

interface HighlightJob {
  readonly elRef: WeakRef<HTMLElement>;
  readonly gen: number;
  readonly code: string;
  readonly lang: string;
  readonly cacheKey: string | null;
}

interface PendingApplyItem {
  readonly elRef: WeakRef<HTMLElement>;
  readonly gen: number;
  readonly code: string;
  readonly spans: readonly CodeTokenSpan[];
  readonly source: AppliedHighlightSource;
}

interface IdleDeadlineLike {
  readonly didTimeout: boolean;
  timeRemaining: () => number;
}

interface IdleSchedulerHost {
  requestIdleCallback?: (
    cb: (deadline: IdleDeadlineLike) => void,
    opts?: {timeout?: number},
  ) => number;
}

const mdHighlightCache = new Map<string, readonly CodeTokenSpan[]>();
const mdHighlightGen = new WeakMap<HTMLElement, number>();
const mdWorkerJobs = new Map<number, HighlightJob>();
const mdIdleTokenQueue: HighlightJob[] = [];
const mdIdleApplyQueue: PendingApplyItem[] = [];

let mdNextJobId = 1;
let mdHighlightWorker: Worker | null = null;
let mdWorkerUnavailable = false;
let mdWorkerIdleTimer: ReturnType<typeof setTimeout> | null = null;
let mdIdleTokenScheduled = false;
let mdIdleApplyScheduled = false;

function mdNowMs(): number {
  return typeof performance !== 'undefined' && typeof performance.now === 'function'
    ? performance.now()
    : Date.now();
}

function mdScheduleIdle(
  cb: (deadline: IdleDeadlineLike) => void,
  timeoutMs = 500,
): void {
  const host = globalThis as unknown as IdleSchedulerHost;
  if (typeof host.requestIdleCallback === 'function') {
    host.requestIdleCallback(cb, {timeout: timeoutMs});
    return;
  }
  setTimeout(() => {
    const start = mdNowMs();
    cb({
      didTimeout: false,
      timeRemaining: () => Math.max(0, POST_HIGHLIGHT_FRAME_BUDGET_MS - (mdNowMs() - start)),
    });
  }, 0);
}

function mdCacheGet(key: string | null): readonly CodeTokenSpan[] | undefined {
  if (!key) return undefined;
  const hit = mdHighlightCache.get(key);
  if (hit !== undefined) {
    // Refresh insertion order for LRU eviction.
    mdHighlightCache.delete(key);
    mdHighlightCache.set(key, hit);
  }
  return hit;
}

function mdCacheSet(key: string | null, spans: readonly CodeTokenSpan[]): void {
  if (!key) return;
  if (mdHighlightCache.has(key)) {
    mdHighlightCache.delete(key);
  } else if (mdHighlightCache.size >= POST_HIGHLIGHT_CACHE_MAX_ENTRIES) {
    const oldest = mdHighlightCache.keys().next().value;
    if (oldest !== undefined) mdHighlightCache.delete(oldest);
  }
  mdHighlightCache.set(key, spans);
}

/**
 * Replace a `<code>` element's plain text with validated token `<span>` nodes while
 * preserving exact character-for-character `textContent` and zero `innerHTML`.
 */
function mdApplyHighlightSpans(
  codeEl: HTMLElement,
  code: string,
  spans: readonly CodeTokenSpan[],
  source: AppliedHighlightSource,
): void {
  codeEl.dataset.hlState = source;
  if (!spans.length) {
    delete codeEl.dataset.highlighted;
    return;
  }
  const frag = document.createDocumentFragment();
  const len = code.length;
  let cursor = 0;
  let applied = 0;
  for (const span of spans) {
    if (!Array.isArray(span) || span.length < 3) continue;
    const start = span[0];
    const end = span[1];
    const kind = span[2];
    if (
      typeof start !== 'number' ||
      typeof end !== 'number' ||
      typeof kind !== 'string' ||
      !Number.isInteger(start) ||
      !Number.isInteger(end) ||
      start < cursor ||
      end <= start ||
      end > len ||
      !VALID_CODE_TOKEN_KINDS.has(kind)
    ) {
      continue;
    }
    if (start > cursor) {
      frag.appendChild(document.createTextNode(code.slice(cursor, start)));
    }
    const tok = document.createElement('span');
    tok.className = `imp-md-tok is-${kind}`;
    tok.textContent = code.slice(start, end);
    frag.appendChild(tok);
    cursor = end;
    applied++;
  }
  if (applied === 0) {
    delete codeEl.dataset.highlighted;
    return;
  }
  if (cursor < len) {
    frag.appendChild(document.createTextNode(code.slice(cursor)));
  }
  codeEl.replaceChildren(frag);
  codeEl.dataset.highlighted = '1';
  if (typeof CustomEvent === 'function') {
    codeEl.dispatchEvent(
      new CustomEvent('imp:code-highlighted', {
        bubbles: true,
        detail: {
          mode: source,
          lang: codeEl.dataset.lang || '',
          tokens: applied,
        },
      }),
    );
  }
}

function mdScheduleApplyDrain(): void {
  if (mdIdleApplyScheduled || mdIdleApplyQueue.length === 0) return;
  mdIdleApplyScheduled = true;
  mdScheduleIdle((deadline) => {
    mdIdleApplyScheduled = false;
    const start = mdNowMs();
    let processed = 0;
    while (mdIdleApplyQueue.length > 0) {
      if (
        processed > 0 &&
        (deadline.timeRemaining() < 2 || mdNowMs() - start >= POST_HIGHLIGHT_FRAME_BUDGET_MS)
      ) {
        break;
      }
      const next = mdIdleApplyQueue.shift()!;
      const el = next.elRef.deref();
      if (!el || mdHighlightGen.get(el) !== next.gen) continue;
      mdApplyHighlightSpans(el, next.code, next.spans, next.source);
      processed++;
    }
    if (mdIdleApplyQueue.length > 0) mdScheduleApplyDrain();
  }, 320);
}

function mdScheduleIdleTokenDrain(): void {
  if (mdIdleTokenScheduled || mdIdleTokenQueue.length === 0) return;
  mdIdleTokenScheduled = true;
  mdScheduleIdle((deadline) => {
    mdIdleTokenScheduled = false;
    const start = mdNowMs();
    let processed = 0;
    while (mdIdleTokenQueue.length > 0) {
      if (
        processed > 0 &&
        (deadline.timeRemaining() < 3 || mdNowMs() - start >= POST_HIGHLIGHT_FRAME_BUDGET_MS)
      ) {
        break;
      }
      const job = mdIdleTokenQueue.shift()!;
      const el = job.elRef.deref();
      if (!el || mdHighlightGen.get(el) !== job.gen) continue;
      const cached = mdCacheGet(job.cacheKey);
      const spans =
        cached ?? tokenizeCodeBlock(job.code, job.lang, POST_HIGHLIGHT_MAX_TOKENS);
      if (!cached) mdCacheSet(job.cacheKey, spans);
      mdApplyHighlightSpans(el, job.code, spans, 'idle');
      processed++;
    }
    if (mdIdleTokenQueue.length > 0) mdScheduleIdleTokenDrain();
  }, 600);
}

function mdArmWorkerIdleReaper(): void {
  if (mdWorkerIdleTimer !== null) {
    clearTimeout(mdWorkerIdleTimer);
    mdWorkerIdleTimer = null;
  }
  if (!mdHighlightWorker || mdWorkerJobs.size > 0) return;
  mdWorkerIdleTimer = setTimeout(() => {
    mdWorkerIdleTimer = null;
    if (mdHighlightWorker && mdWorkerJobs.size === 0) {
      try {
        mdHighlightWorker.terminate();
      } catch {
        // Ignore teardown errors.
      }
      mdHighlightWorker = null;
    }
  }, POST_HIGHLIGHT_WORKER_IDLE_MS);
}

function mdFailoverWorkerToIdle(): void {
  mdWorkerUnavailable = true;
  if (mdWorkerIdleTimer !== null) {
    clearTimeout(mdWorkerIdleTimer);
    mdWorkerIdleTimer = null;
  }
  if (mdHighlightWorker) {
    try {
      mdHighlightWorker.terminate();
    } catch {
      // Ignore teardown errors.
    }
    mdHighlightWorker = null;
  }
  if (mdWorkerJobs.size > 0) {
    for (const job of mdWorkerJobs.values()) {
      mdIdleTokenQueue.push(job);
    }
    mdWorkerJobs.clear();
    mdScheduleIdleTokenDrain();
  }
}

function mdGetHighlightWorker(): Worker | null {
  if (mdWorkerUnavailable || typeof Worker !== 'function') return null;
  if (mdHighlightWorker) return mdHighlightWorker;
  if (
    typeof location !== 'undefined' &&
    ((location.protocol !== 'http:' && location.protocol !== 'https:') ||
      location.origin === 'null')
  ) {
    mdWorkerUnavailable = true;
    return null;
  }
  try {
    const worker = new Worker(POST_HIGHLIGHT_WORKER_URL, {type: 'module'});
    worker.onmessage = (ev: MessageEvent<unknown>) => {
      const res = ev.data as Partial<CodeHighlightResponse> | null;
      if (!res || typeof res.id !== 'number' || !Array.isArray(res.spans)) return;
      const job = mdWorkerJobs.get(res.id);
      if (!job) return;
      mdWorkerJobs.delete(res.id);
      const spans = res.spans as readonly CodeTokenSpan[];
      mdCacheSet(job.cacheKey, spans);
      const el = job.elRef.deref();
      if (el && mdHighlightGen.get(el) === job.gen) {
        mdIdleApplyQueue.push({
          elRef: job.elRef,
          gen: job.gen,
          code: job.code,
          spans,
          source: 'worker',
        });
        mdScheduleApplyDrain();
      }
      if (mdWorkerJobs.size === 0) mdArmWorkerIdleReaper();
    };
    worker.onerror = (ev: ErrorEvent) => {
      ev.preventDefault?.();
      mdFailoverWorkerToIdle();
    };
    worker.onmessageerror = () => {
      mdFailoverWorkerToIdle();
    };
    mdHighlightWorker = worker;
    return worker;
  } catch {
    mdWorkerUnavailable = true;
    return null;
  }
}

function mdCountExceedsLines(code: string, maxLines: number): boolean {
  let lines = 1;
  let pos = 0;
  while (lines <= maxLines) {
    const nl = code.indexOf('\n', pos);
    if (nl < 0) return false;
    lines++;
    pos = nl + 1;
  }
  return true;
}

function mdHighlightCodeBlock(
  codeEl: HTMLElement,
  code: string,
  lang: string,
  mode: PostHighlightMode | undefined,
): void {
  if (mode === false || !code) return;
  const normLang = normalizeCodeLanguage(lang);
  if (!normLang) return;
  if (code.length > POST_HIGHLIGHT_MAX_CHARS) {
    codeEl.dataset.hlState = 'skipped';
    return;
  }

  const resolved: 'auto' | 'idle' | 'sync' =
    mode === 'idle' || mode === 'sync' ? mode : 'auto';
  const isHeavy =
    code.length >= POST_HIGHLIGHT_OFFLOAD_CHARS ||
    mdCountExceedsLines(code, POST_HIGHLIGHT_OFFLOAD_LINES);
  const cacheKey =
    code.length <= POST_HIGHLIGHT_CACHE_MAX_CHARS ? `${normLang}\0${code}` : null;
  const gen = (mdHighlightGen.get(codeEl) || 0) + 1;
  mdHighlightGen.set(codeEl, gen);

  const cached = mdCacheGet(cacheKey);
  if (resolved === 'sync' || (resolved === 'auto' && !isHeavy)) {
    const spans =
      cached ?? tokenizeCodeBlock(code, normLang, POST_HIGHLIGHT_MAX_TOKENS);
    if (!cached) mdCacheSet(cacheKey, spans);
    mdApplyHighlightSpans(codeEl, code, spans, 'sync');
    return;
  }

  codeEl.dataset.hlState = 'pending';
  const elRef = new WeakRef(codeEl);

  if (cached && resolved !== 'idle') {
    mdIdleApplyQueue.push({
      elRef,
      gen,
      code,
      spans: cached,
      source: 'cache',
    });
    mdScheduleApplyDrain();
    return;
  }

  const job: HighlightJob = {elRef, gen, code, lang: normLang, cacheKey};
  if (resolved === 'auto') {
    const worker = mdGetHighlightWorker();
    if (worker) {
      if (mdWorkerIdleTimer !== null) {
        clearTimeout(mdWorkerIdleTimer);
        mdWorkerIdleTimer = null;
      }
      const id = mdNextJobId++;
      mdWorkerJobs.set(id, job);
      const req: CodeHighlightRequest = {
        id,
        code,
        lang: normLang,
        maxTokens: POST_HIGHLIGHT_MAX_TOKENS,
      };
      try {
        worker.postMessage(req);
        return;
      } catch {
        mdWorkerJobs.delete(id);
        mdFailoverWorkerToIdle();
        return;
      }
    }
  }

  mdIdleTokenQueue.push(job);
  mdScheduleIdleTokenDrain();
}

/**
 * Default safe URL check allowing only `http://`, `https://`, and `/api/blobs/` paths.
 * Rejects `javascript:`, `data:`, `vbscript:`, and other untrusted schemes.
 * @param {string} raw
 * @return {boolean}
 */
export function isSafePostHref(raw: string): boolean {
  const trimmed = String(raw || '').trim();
  return (
    trimmed.startsWith('https://') ||
    trimmed.startsWith('http://') ||
    trimmed.startsWith('/api/blobs/')
  );
}

/**
 * Extract an optional leading `[AGENTS.md: ...]` instruction freshness receipt from post text.
 * @param {string} text
 * @return {{watermark: ?string, rest: string}}
 */
export function extractPostWatermark(text: string): {
  watermark: string | null;
  rest: string;
} {
  const raw = String(text || '');
  const m = raw.match(MD_WATERMARK_RE);
  if (!m) return {watermark: null, rest: raw};
  const receipt = (m[1] || m[2] || '').trim();
  return {watermark: receipt || null, rest: raw.slice(m[0].length)};
}

/**
 * Normalize a `#channel` token to lowercase without leading `#`.
 * @param {string} raw
 * @return {string}
 */
function mdDefaultNormalizeChannel(raw: string): string {
  return String(raw || '')
    .trim()
    .replace(/^#+/, '')
    .toLowerCase();
}

/**
 * Copy text to clipboard using Clipboard API with execCommand fallback.
 * @param {string} text
 * @return {!Promise<boolean>}
 */
function mdCopyTextToClipboard(text: string): Promise<boolean> {
  if (
    typeof navigator !== 'undefined' &&
    navigator.clipboard &&
    typeof navigator.clipboard.writeText === 'function'
  ) {
    return navigator.clipboard
      .writeText(text)
      .then(() => true)
      .catch(() => mdCopyTextFallback(text));
  }
  return Promise.resolve(mdCopyTextFallback(text));
}

/**
 * Synchronous textarea fallback for clipboard copy.
 * @param {string} text
 * @return {boolean}
 */
function mdCopyTextFallback(text: string): boolean {
  if (typeof document === 'undefined' || !document.body) return false;
  const ta = document.createElement('textarea');
  ta.value = text;
  ta.setAttribute('readonly', 'true');
  ta.style.position = 'fixed';
  ta.style.opacity = '0';
  ta.style.pointerEvents = 'none';
  document.body.appendChild(ta);
  ta.select();
  let ok = false;
  try {
    ok = typeof document.execCommand === 'function' && document.execCommand('copy');
  } catch {
    ok = false;
  } finally {
    ta.remove();
  }
  return ok;
}

/**
 * Dispatch a fallback `imp:aux-open` window event when no explicit handler is bound.
 * @param {{artifactId: (string|undefined), blobSha: (string|undefined)}} detail
 */
function mdDispatchAuxFallback(detail: {artifactId?: string; blobSha?: string}): void {
  if (typeof window !== 'undefined' && typeof CustomEvent === 'function') {
    window.dispatchEvent(new CustomEvent('imp:aux-open', {detail}));
  }
}

/**
 * Create a safe external anchor element with `noopener noreferrer`.
 * @param {string} href
 * @param {string} label
 * @return {!HTMLAnchorElement}
 */
function mdMakeSafeAnchor(href: string, label: string): HTMLAnchorElement {
  const a = document.createElement('a');
  a.className = 'imp-md-link';
  a.href = href;
  a.target = '_blank';
  a.rel = 'noopener noreferrer';
  a.textContent = label;
  return a;
}

/**
 * Create an inline `aux://` artifact reference button chip.
 * @param {string} artifactId
 * @param {string} label
 * @return {!HTMLButtonElement}
 */
function mdMakeAuxChip(artifactId: string, label: string): HTMLButtonElement {
  const btn = document.createElement('button');
  btn.type = 'button';
  btn.className = 'imp-md-chip';
  btn.dataset.auxRef = artifactId;
  btn.title = `Open artifact ${artifactId}`;
  btn.textContent = label;
  return btn;
}

/**
 * Create an inline `artifact://` blob reference button chip.
 * @param {string} sha
 * @param {string} label
 * @return {!HTMLButtonElement}
 */
function mdMakeBlobChip(sha: string, label: string): HTMLButtonElement {
  const btn = document.createElement('button');
  btn.type = 'button';
  btn.className = 'imp-md-chip';
  btn.dataset.blobRef = sha;
  btn.title = `Open blob ${sha}`;
  btn.textContent = label;
  return btn;
}

/**
 * Update a code block Copy button label and icon state.
 * @param {!HTMLButtonElement} btn
 * @param {boolean} copied
 */
function mdSetCopyButtonState(btn: HTMLButtonElement, copied: boolean): void {
  btn.dataset.copied = copied ? '1' : '0';
  const label = copied ? 'Copied' : 'Copy';
  btn.setAttribute('aria-label', copied ? 'Code copied' : 'Copy code');
  btn.title = label;
  const icon = copied
    ? createIcon('check', 12)
    : createIconSvg(MD_COPY_ICON_PATHS, {size: 12});
  const span = document.createElement('span');
  span.textContent = label;
  btn.replaceChildren(icon, span);
}

/**
 * Parse and append inline Markdown tokens safely as DOM nodes.
 * @param {!HTMLElement} parent
 * @param {string} text
 * @param {function(string): string} normalizeChannel
 * @param {function(string): boolean} checkHref
 * @param {boolean} interactiveMentions
 */
function mdAppendInlineTokens(
  parent: HTMLElement,
  text: string,
  normalizeChannel: (raw: string) => string,
  checkHref: (raw: string) => boolean,
  interactiveMentions: boolean,
): void {
  const tokenRe = new RegExp(MD_INLINE_TOKEN_RE.source, 'g');
  let last = 0;
  let m: RegExpExecArray | null;
  while ((m = tokenRe.exec(text)) !== null) {
    if (m.index > last) {
      parent.appendChild(document.createTextNode(text.slice(last, m.index)));
    }
    const tok = m[0];
    if (tok.startsWith('`') && tok.endsWith('`')) {
      const code = document.createElement('code');
      code.className = 'imp-md-code';
      code.textContent = tok.slice(1, -1);
      parent.appendChild(code);
    } else if (tok.startsWith('**') && tok.endsWith('**')) {
      const el = document.createElement('strong');
      mdAppendInlineTokens(el, tok.slice(2, -2), normalizeChannel, checkHref, interactiveMentions);
      parent.appendChild(el);
    } else if (tok.startsWith('~~') && tok.endsWith('~~')) {
      const el = document.createElement('del');
      mdAppendInlineTokens(el, tok.slice(2, -2), normalizeChannel, checkHref, interactiveMentions);
      parent.appendChild(el);
    } else if (tok.startsWith('<u>') && tok.endsWith('</u>')) {
      const el = document.createElement('u');
      mdAppendInlineTokens(el, tok.slice(3, -4), normalizeChannel, checkHref, interactiveMentions);
      parent.appendChild(el);
    } else if (tok.startsWith('*') && tok.endsWith('*')) {
      const el = document.createElement('em');
      mdAppendInlineTokens(el, tok.slice(1, -1), normalizeChannel, checkHref, interactiveMentions);
      parent.appendChild(el);
    } else if (tok.startsWith('[')) {
      const lm = tok.match(/^\[([^\]\n]+)\]\(([^)\s]+)\)$/);
      if (lm && /^aux:\/\/[A-Za-z0-9_-]{1,64}$/.test(lm[2])) {
        parent.appendChild(mdMakeAuxChip(lm[2].slice('aux://'.length), lm[1]));
      } else if (lm && /^artifact:\/\/[a-fA-F0-9]{64}$/.test(lm[2])) {
        parent.appendChild(
          mdMakeBlobChip(lm[2].slice('artifact://'.length).toLowerCase(), lm[1]),
        );
      } else if (lm && checkHref(lm[2])) {
        parent.appendChild(mdMakeSafeAnchor(lm[2], lm[1]));
      } else {
        parent.appendChild(document.createTextNode(tok));
      }
    } else if (tok.startsWith('aux://')) {
      parent.appendChild(mdMakeAuxChip(tok.slice('aux://'.length), tok));
    } else if (tok.startsWith('artifact://')) {
      const sha = tok.slice('artifact://'.length).toLowerCase();
      parent.appendChild(mdMakeBlobChip(sha, `artifact://${sha.slice(0, 10)}…`));
    } else if (/^https?:\/\//i.test(tok)) {
      const stripped = tok.replace(/[.,;:!?]+$/, '');
      const trailing = tok.slice(stripped.length);
      if (checkHref(stripped)) {
        parent.appendChild(mdMakeSafeAnchor(stripped, stripped));
      } else {
        parent.appendChild(document.createTextNode(stripped));
      }
      if (trailing) parent.appendChild(document.createTextNode(trailing));
    } else if (tok.startsWith('@')) {
      const stripped = tok.replace(/[.:]+$/, '');
      const trailing = tok.slice(stripped.length);
      const handle = stripped.slice(1);
      if (!handle) {
        parent.appendChild(document.createTextNode(tok));
      } else if (interactiveMentions) {
        const btn = document.createElement('button');
        btn.type = 'button';
        btn.className = 'imp-md-mention is-interactive';
        btn.dataset.mdMention = handle;
        btn.textContent = stripped;
        parent.appendChild(btn);
      } else {
        const span = document.createElement('span');
        span.className = 'imp-md-mention';
        span.dataset.mdMention = handle;
        span.textContent = stripped;
        parent.appendChild(span);
      }
      if (handle && trailing) parent.appendChild(document.createTextNode(trailing));
    } else if (tok.startsWith('#')) {
      const chName = normalizeChannel(tok);
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'imp-md-channel imp-md-chip';
      btn.dataset.mdChannel = chName;
      btn.textContent = tok;
      parent.appendChild(btn);
    } else {
      parent.appendChild(document.createTextNode(tok));
    }
    last = m.index + tok.length;
  }
  if (last < text.length) {
    parent.appendChild(document.createTextNode(text.slice(last)));
  }
}

/**
 * Bind delegated click interactions on a rendered `.imp-md-body` element.
 * Safe to call repeatedly when updating callbacks on a reused DOM node.
 */
export function bindPostMarkdownInteractions(
  bodyEl: HTMLElement,
  handlers: PostMarkdownHandlers = {},
): void {
  bodyEl.onclick = (ev: MouseEvent) => {
    const tgt = ev.target as HTMLElement | null;
    if (!tgt) return;

    const copyBtn = tgt.closest<HTMLButtonElement>('[data-md-code-copy]');
    if (copyBtn && bodyEl.contains(copyBtn)) {
      ev.stopPropagation();
      const wrap = copyBtn.closest<HTMLElement>('.imp-md-codeblock-wrap');
      const codeText =
        copyBtn.dataset.mdCode ??
        wrap?.querySelector<HTMLElement>('pre > code')?.textContent ??
        '';
      const lang = copyBtn.dataset.mdLang || '';
      void mdCopyTextToClipboard(codeText);
      handlers.onCopyCode?.(codeText, lang);
      mdSetCopyButtonState(copyBtn, true);
      const prevTimer = Number(copyBtn.dataset.copyTimer || 0);
      if (prevTimer) window.clearTimeout(prevTimer);
      const timer = window.setTimeout(() => {
        if (copyBtn.isConnected) mdSetCopyButtonState(copyBtn, false);
        delete copyBtn.dataset.copyTimer;
      }, 1500);
      copyBtn.dataset.copyTimer = String(timer);
      return;
    }

    const collapseBtn = tgt.closest<HTMLButtonElement>('[data-md-collapse-toggle]');
    if (collapseBtn && bodyEl.contains(collapseBtn)) {
      ev.stopPropagation();
      const collapsed = bodyEl.classList.toggle('is-collapsed');
      collapseBtn.setAttribute('aria-expanded', collapsed ? 'false' : 'true');
      collapseBtn.textContent = collapsed ? 'Show more' : 'Show less';
      return;
    }

    const auxBtn = tgt.closest<HTMLElement>('[data-aux-ref]');
    if (auxBtn && bodyEl.contains(auxBtn)) {
      ev.stopPropagation();
      const artifactId = auxBtn.dataset.auxRef;
      if (artifactId) {
        if (handlers.onAuxClick) handlers.onAuxClick(artifactId, ev);
        else mdDispatchAuxFallback({artifactId});
      }
      return;
    }

    const blobBtn = tgt.closest<HTMLElement>('[data-blob-ref]');
    if (blobBtn && bodyEl.contains(blobBtn)) {
      ev.stopPropagation();
      const blobSha = blobBtn.dataset.blobRef;
      if (blobSha) {
        if (handlers.onBlobClick) handlers.onBlobClick(blobSha, ev);
        else mdDispatchAuxFallback({blobSha});
      }
      return;
    }

    const mentionEl = tgt.closest<HTMLElement>('[data-md-mention]');
    if (mentionEl && bodyEl.contains(mentionEl) && handlers.onMentionClick) {
      ev.stopPropagation();
      const mention = mentionEl.dataset.mdMention;
      if (mention) handlers.onMentionClick(mention, ev);
      return;
    }

    const channelBtn = tgt.closest<HTMLElement>('[data-md-channel]');
    if (channelBtn && bodyEl.contains(channelBtn)) {
      ev.stopPropagation();
      const channel = channelBtn.dataset.mdChannel;
      if (channel && handlers.onChannelClick) handlers.onChannelClick(channel, ev);
      return;
    }

    const link = tgt.closest<HTMLElement>('a.imp-md-link');
    if (link && bodyEl.contains(link)) {
      ev.stopPropagation();
      return;
    }

    const wm = tgt.closest<HTMLElement>('[data-md-watermark]');
    if (wm && bodyEl.contains(wm)) {
      ev.stopPropagation();
    }
  };
}

/**
 * Render safe DOM-constructed rich Markdown for channel posts, threads, inbox items,
 * comments, and agent messages without `innerHTML` or Store dependencies.
 * @param {string} text
 * @param {!PostMarkdownOptions=} opts
 * @return {!HTMLElement}
 */
export function renderPostMarkdown(
  text: string,
  opts: PostMarkdownOptions = {},
): HTMLElement {
  const bodyEl = document.createElement('div');
  bodyEl.className = ['imp-md-body', opts.className || ''].filter(Boolean).join(' ');
  const raw = String(text || '');
  if (!raw) {
    bindPostMarkdownInteractions(bodyEl, opts);
    return bodyEl;
  }

  const normalizeChannel = opts.normalizeChannel || mdDefaultNormalizeChannel;
  const checkHref = opts.isSafeHref || isSafePostHref;
  const showWatermark = opts.collapsibleWatermark !== false;
  const showCodeCopy = opts.codeCopyButton !== false;
  const interactiveMentions = typeof opts.onMentionClick === 'function';

  let sourceText = raw;
  if (showWatermark) {
    const {watermark, rest} = extractPostWatermark(raw);
    if (watermark) {
      const det = document.createElement('details');
      det.className = 'imp-md-watermark';
      det.dataset.mdWatermark = '1';
      const sum = document.createElement('summary');
      sum.className = 'imp-md-watermark-sum';
      sum.title = `AGENTS.md: ${watermark}`;
      sum.textContent = 'AGENTS.md ✓';
      const detail = document.createElement('div');
      detail.className = 'imp-md-watermark-detail';
      detail.textContent = `[AGENTS.md: ${watermark}]`;
      det.append(sum, detail);
      bodyEl.appendChild(det);
      sourceText = rest;
    }
  }

  const trimmedSource = sourceText.trim();
  if (!trimmedSource) {
    bindPostMarkdownInteractions(bodyEl, opts);
    return bodyEl;
  }

  const lineCount = trimmedSource.split(/\r?\n/).length;
  const shouldCollapse =
    (typeof opts.collapseAfterLines === 'number' &&
      opts.collapseAfterLines > 0 &&
      lineCount > opts.collapseAfterLines) ||
    (typeof opts.collapseAfterChars === 'number' &&
      opts.collapseAfterChars > 0 &&
      trimmedSource.length > opts.collapseAfterChars);

  const contentHost = shouldCollapse ? document.createElement('div') : bodyEl;
  if (shouldCollapse) {
    contentHost.className = 'imp-md-content';
    bodyEl.classList.add('is-collapsible', 'is-collapsed');
    if (typeof opts.collapseAfterLines === 'number' && opts.collapseAfterLines > 0) {
      contentHost.style.setProperty('--imp-md-collapse-lines', String(opts.collapseAfterLines));
    }
  }

  const segments = sourceText.split(/(```[\s\S]*?```)/g);
  for (const seg of segments) {
    if (!seg) continue;
    if (seg.startsWith('```') && seg.endsWith('```') && seg.length >= 6) {
      const rawFence = seg.slice(3, -3);
      const langMatch = rawFence.match(/^([a-zA-Z0-9_+#.-]*)\r?\n/);
      const lang = langMatch ? langMatch[1].trim() : '';
      const codeBody = (langMatch ? rawFence.slice(langMatch[0].length) : rawFence).replace(
        /\r?\n$/,
        '',
      );

      const wrap = document.createElement('div');
      wrap.className = 'imp-md-codeblock-wrap';
      if (lang || showCodeCopy) {
        const hdr = document.createElement('div');
        hdr.className = 'imp-md-codeblock-hdr';
        const langEl = document.createElement('span');
        langEl.className = 'imp-md-codeblock-lang';
        langEl.textContent = lang || 'code';
        hdr.appendChild(langEl);
        if (showCodeCopy) {
          const copyBtn = document.createElement('button');
          copyBtn.type = 'button';
          copyBtn.className = 'imp-md-code-copy';
          copyBtn.dataset.mdCodeCopy = '1';
          copyBtn.dataset.mdLang = lang;
          copyBtn.dataset.mdCode = codeBody;
          mdSetCopyButtonState(copyBtn, false);
          hdr.appendChild(copyBtn);
        }
        wrap.appendChild(hdr);
      }

      const pre = document.createElement('pre');
      pre.className = 'imp-md-codeblock';
      const codeEl = document.createElement('code');
      if (lang) codeEl.dataset.lang = lang;
      codeEl.textContent = codeBody;
      mdHighlightCodeBlock(codeEl, codeBody, lang, opts.highlightCode);
      pre.appendChild(codeEl);
      wrap.appendChild(pre);
      contentHost.appendChild(wrap);
      continue;
    }

    const lines = seg.split(/\r?\n/);
    let i = 0;
    while (i < lines.length) {
      const line = lines[i];
      if (!line.trim()) {
        i++;
        continue;
      }
      const hMatch = line.match(/^(#{1,4})\s+(.+)$/);
      if (hMatch) {
        const level = hMatch[1].length;
        const hEl = document.createElement('div');
        hEl.className = `imp-md-heading is-h${level}`;
        hEl.setAttribute('role', 'heading');
        hEl.setAttribute('aria-level', String(Math.min(6, level + 2)));
        mdAppendInlineTokens(
          hEl,
          hMatch[2].trim(),
          normalizeChannel,
          checkHref,
          interactiveMentions,
        );
        contentHost.appendChild(hEl);
        i++;
        continue;
      }
      if (/^\s*(?:---+|___+|\*\*\*+)\s*$/.test(line)) {
        const hr = document.createElement('hr');
        hr.className = 'imp-md-hr';
        contentHost.appendChild(hr);
        i++;
        continue;
      }
      if (/^>\s?/.test(line)) {
        const qLines: string[] = [];
        while (i < lines.length && /^>\s?/.test(lines[i])) {
          qLines.push(lines[i].replace(/^>\s?/, ''));
          i++;
        }
        const bq = document.createElement('blockquote');
        bq.className = 'imp-md-quote';
        mdAppendInlineTokens(
          bq,
          qLines.join('\n'),
          normalizeChannel,
          checkHref,
          interactiveMentions,
        );
        contentHost.appendChild(bq);
        continue;
      }
      if (/^[ \t]*[-•*]\s+/.test(line)) {
        const ul = document.createElement('ul');
        ul.className = 'imp-md-list';
        while (i < lines.length && /^[ \t]*[-•*]\s+/.test(lines[i])) {
          const li = document.createElement('li');
          mdAppendInlineTokens(
            li,
            lines[i].replace(/^[ \t]*[-•*]\s+/, ''),
            normalizeChannel,
            checkHref,
            interactiveMentions,
          );
          ul.appendChild(li);
          i++;
        }
        contentHost.appendChild(ul);
        continue;
      }
      if (/^[ \t]*\d+\.\s+/.test(line)) {
        const ol = document.createElement('ol');
        ol.className = 'imp-md-list';
        while (i < lines.length && /^[ \t]*\d+\.\s+/.test(lines[i])) {
          const li = document.createElement('li');
          mdAppendInlineTokens(
            li,
            lines[i].replace(/^[ \t]*\d+\.\s+/, ''),
            normalizeChannel,
            checkHref,
            interactiveMentions,
          );
          ol.appendChild(li);
          i++;
        }
        contentHost.appendChild(ol);
        continue;
      }
      const pLines: string[] = [];
      while (
        i < lines.length &&
        lines[i].trim() &&
        !/^(#{1,4})\s+/.test(lines[i]) &&
        !/^\s*(?:---+|___+|\*\*\*+)\s*$/.test(lines[i]) &&
        !/^>\s?/.test(lines[i]) &&
        !/^[ \t]*[-•*]\s+/.test(lines[i]) &&
        !/^[ \t]*\d+\.\s+/.test(lines[i])
      ) {
        pLines.push(lines[i]);
        i++;
      }
      const p = document.createElement('div');
      p.className = 'imp-md-p';
      mdAppendInlineTokens(
        p,
        pLines.join('\n'),
        normalizeChannel,
        checkHref,
        interactiveMentions,
      );
      contentHost.appendChild(p);
    }
  }

  if (shouldCollapse) {
    bodyEl.appendChild(contentHost);
    const toggle = document.createElement('button');
    toggle.type = 'button';
    toggle.className = 'imp-md-collapse-toggle';
    toggle.dataset.mdCollapseToggle = '1';
    toggle.setAttribute('aria-expanded', 'false');
    toggle.textContent = 'Show more';
    bodyEl.appendChild(toggle);
  }

  bindPostMarkdownInteractions(bodyEl, opts);
  return bodyEl;
}

/**
 * Open a modal lightbox popup previewing an image attachment.
 * @param {!PostAttachment} att
 * @param {?HTMLElement=} anchor
 */
function mdOpenAttachmentLightbox(
  att: PostAttachment,
  anchor?: HTMLElement | null,
): void {
  const content = document.createElement('div');
  const img = document.createElement('img');
  img.className = 'imp-md-lightbox-img';
  img.src = att.url;
  img.alt = att.filename;
  content.appendChild(img);
  const pop = createPopup({
    title: att.filename,
    width: '680px',
    content,
    anchor: anchor || null,
    onClose: () => {
      const wait =
        typeof pop.waitForClose === 'function' ? pop.waitForClose() : Promise.resolve();
      void wait.then(() => pop.remove());
    },
  });
  document.body.appendChild(pop);
}

/**
 * Check whether an attachment URL uses a safe scheme (`https:`, `http:`, `blob:`, or site-relative `/`).
 * @param {string} url
 * @return {boolean}
 */
function mdIsSafeAttachmentUrl(url: string): boolean {
  const trimmed = String(url || '').trim();
  return (
    isSafePostHref(trimmed) ||
    trimmed.startsWith('blob:') ||
    (trimmed.startsWith('/') && !trimmed.startsWith('//'))
  );
}

/**
 * Render inline image thumbnails (with lightbox preview) and safe file download links.
 * @param {!Array<!PostAttachment>} attachments
 * @param {!PostAttachmentsOptions=} opts
 * @return {?HTMLElement}
 */
export function renderPostAttachments(
  attachments: readonly PostAttachment[],
  opts: PostAttachmentsOptions = {},
): HTMLElement | null {
  if (!attachments || !attachments.length) return null;
  const wrap = document.createElement('div');
  wrap.className = ['imp-md-attachments', opts.className || ''].filter(Boolean).join(' ');
  wrap.dataset.mdAttachments = '1';

  for (const att of attachments) {
    if (!att || !mdIsSafeAttachmentUrl(att.url)) continue;
    if (att.isImage || String(att.mimeType || '').startsWith('image/')) {
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'imp-md-att-img-btn';
      btn.title = att.filename;
      btn.dataset.attId = att.id;
      const img = document.createElement('img');
      img.className = 'imp-md-att-img';
      img.src = att.url;
      img.alt = att.filename;
      img.loading = 'lazy';
      btn.appendChild(img);
      btn.onclick = (ev: MouseEvent) => {
        ev.stopPropagation();
        if (opts.onOpenImage) opts.onOpenImage(att, btn);
        else mdOpenAttachmentLightbox(att, btn);
      };
      wrap.appendChild(btn);
    } else {
      const link = document.createElement('a');
      link.className = 'imp-md-att-file';
      link.href = att.url;
      link.download = att.filename;
      link.dataset.attId = att.id;
      const label = document.createElement('span');
      label.textContent = att.filename;
      link.append(createIconSvg(MD_PAPERCLIP_PATHS, {size: 12}), label);
      link.onclick = (ev: MouseEvent) => ev.stopPropagation();
      wrap.appendChild(link);
    }
  }

  return wrap.childElementCount > 0 ? wrap : null;
}
