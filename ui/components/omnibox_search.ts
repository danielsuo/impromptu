/**
 * Domain-free `#` tag/facet parsing, sanitization, completion synthesis,
 * inline token splicing, and CSS Custom Highlight styling for `<imp-omnibox>`.
 *
 * Shared by page-scoped search (`mode="search"` / docked `?`) and the
 * provider-activated leading `#` `OmniboxTrigger` (`?` / `>` / `#` / `/` / `@`);
 * `#` stays inert when no `#` provider is registered and in inline-slash composers.
 */
import { type ReadonlySignal, batch, untrack } from '../core/reactive';
import type { FilterBoxClearReason, ImpFilterBox } from './filter_box';

/** Valid canonical `#<tag>` body (supports namespaces `a:b`, `a::b`, `role:a/b`, and `scope:@id`). */
const SEARCH_TAG_BODY_RE = /^[\p{L}\p{N}_](?:[\p{L}\p{N}_.:/@-]*[\p{L}\p{N}_-])?$/u;
/** Valid in-progress `#<prefix>` body while typing (allows empty `#` and trailing `:`). */
const SEARCH_TAG_PREFIX_RE = /^(?:[\p{L}\p{N}_][\p{L}\p{N}_.:/@-]*)?$/u;
/** CSS Custom Highlight API name used to style inline `#<tag>` tokens in `mode="search"`. */
const SEARCH_TAG_HIGHLIGHT = 'imp-search-tag' as const;
/** Prefix reserved for synthesized `#<tag>` completion option IDs. */
const PAGE_SEARCH_TAG_ID_PREFIX = 'tag:' as const;
/** Category heading for synthesized `#<tag>` completion rows. */
const PAGE_SEARCH_TAG_CATEGORY = 'Tags' as const;
/** Canonical Store tag prefix for a message's originating single-segment view slug. */
export const VIEW_TAG_PREFIX = 'view:' as const;
/** Maximum byte/character length of a canonical originating view slug. */
export const MAX_SOURCE_VIEW_LEN = 32;
const SOURCE_VIEW_RE = /^[a-z](?:[a-z0-9_-]{0,30}[a-z0-9_])?$/;

/**
 * Returns true for a canonical single-segment originating view slug (including
 * promoted `v_<slug>` pages), rejecting trailing `-`, `:`, `/`, whitespace,
 * uppercase, control chars, query strings, and JS prototype keys.
 */
export const isValidSourceView = (v: unknown): v is string =>
  typeof v === 'string'
  && v.length <= MAX_SOURCE_VIEW_LEN
  && SOURCE_VIEW_RE.test(v)
  && v !== 'constructor'
  && v !== 'prototype'
  && v !== '__proto__';

/** Validates an optional originating view slug fail-closed (`undefined`/`null` pass through). */
export function parseOptionalSourceView(v: unknown): string | undefined {
  if (v === undefined || v === null) return undefined;
  if (!isValidSourceView(v)) {
    throw new Error('Invalid source_view: expected canonical single-segment lowercase view slug');
  }
  return v;
}

/** Extracts the lexicographically first canonical single-segment `view:<slug>` tag. */
export function sourceViewFromTags(tags: readonly string[]): string | undefined {
  let best: string | undefined;
  for (const t of tags) {
    if (!t.startsWith(VIEW_TAG_PREFIX)) continue;
    const s = t.slice(VIEW_TAG_PREFIX.length);
    if (isValidSourceView(s) && (best === undefined || s < best)) best = s;
  }
  return best;
}

const MAX_TAG_LEN = 96;
const MAX_HASH_COMPLETIONS = 40;
const MAX_PLAIN_COMPLETIONS = 4;
const INLINE_TAG_RE = /(?:^|\s)(#[\p{L}\p{N}_][\p{L}\p{N}_.:/@-]*)(?=$|\s)/gu;
const SENSITIVE_SEG_RE =
  /(?:^|[:._/-])(?:secrets?|password|passwd|api[-_]?key|private[-_]?key|access[-_]?token|auth[-_]?token|refresh[-_]?token|bearer|credentials?|redacted)(?:$|[:._/-])/;
const INTERNAL_TAG_PREFIXES = [
  '_', 'wl:', 'internal:', 'sys:', 'system:', 'secret:', 'token:', 'auth:', 'cred:',
  'credential:', 'password:', 'passwd:', 'api_key:', 'apikey:', 'api-key:', 'private_key:',
  'private-key:', 'key:', 'bearer:', 'session:', 'cookie:', 'state:', 'telemetry:',
  'quota:', 'hook:', 'artifact:', 'blob:', 'trace:', 'debug:', 'meta:', 'imp_internal:',
] as const;
const INTERNAL_TAGS: ReadonlySet<string> = new Set([
  'secret', 'secrets', 'internal', 'private', 'redacted', 'token', 'password', 'passwd',
  'api_key', 'apikey', 'api-key', 'credential', 'credentials', 'auth', 'ui_state', 'state',
  'heartbeat', 'telemetry', 'metric', 'telemetry_snapshot', 'quota_snapshot',
  'metric_snapshot', 'blob', 'blob_ref', 'artifact_version', 'hook', 'tape',
  'auto-audit', 'demo-audit',
]);

export interface SearchTagExclude {
  readonly tags?: ReadonlySet<string>;
  readonly prefixes?: readonly string[];
}

/** Declared page-applicable `#<tag>` descriptor (typically viewer-derived states or metadata facets). */
export interface PageSearchTag {
  readonly tag: string;
  readonly description?: string;
  readonly icon?: string;
  /** When true, surfaces even at count `0` so users can manually pick & apply the facet on this page. */
  readonly alwaysShow?: boolean;
}

/** In-progress `#<prefix>` token intersecting the active caret. */
export interface ActiveSearchTag {
  readonly query: string;
  readonly full: string;
  readonly start: number;
  readonly end: number;
}

/** Plain-text token intersecting the active caret (eligible for non-hijacking `#<tag>` prefix hints). */
export interface ActivePlainToken {
  readonly text: string;
  readonly start: number;
  readonly end: number;
}

/** Parsed `<imp-omnibox mode="search">` input splitting committed `#` tags, active token, and plain text. */
export interface PageSearchQuery {
  readonly raw: string;
  /** Deduplicated lowercase committed `#<tag>` bodies (excluding the in-progress caret `#` token). */
  readonly tags: readonly string[];
  /** Joined plain-text tokens (preserving original casing, excluding `#` tokens). */
  readonly text: string;
  /** Plain-text tokens excluding `plainToken` (used to compute live counts for plain-prefix tag hints). */
  readonly textWithoutPlain: string;
  readonly activeTag: ActiveSearchTag | null;
  readonly plainToken: ActivePlainToken | null;
}

/** Minimal item shape shared by `PageSearchItem` and tag-completion builders. */
export interface PageSearchTaggedEntry {
  readonly id: string;
  readonly label: string;
  readonly description?: string;
  readonly category?: string;
  readonly badge?: string;
  readonly keywords?: readonly string[];
  readonly scoreBoost?: number;
  readonly updatedMs?: number;
  readonly tags?: readonly string[];
}

/** Synthesized `#<tag>` completion option consumed by `<imp-omnibox mode="search">`. */
export interface PageSearchTagOption {
  readonly id: string;
  readonly label: string;
  readonly description: string;
  readonly category: string;
  readonly icon: string;
  readonly badge: string;
  readonly insertText: string;
  readonly replaceRange: readonly [number, number];
  readonly tagToken: string;
  readonly preferPassive: boolean;
  readonly scoreBoost: number;
}

/** Backspace deletion range stripping a `#<tag>` body back to `#`. */
export interface SearchTagBackspaceRange {
  readonly trigger: '#';
  readonly start: number;
  readonly end: number;
}

/** Optional filter hooks carried by a view-owned `PageSearchSource`. */
export interface PageSearchFilterHooks {
  readonly getTags?: () => readonly PageSearchTag[];
  readonly getFilter?: () => string;
  readonly applyFilter?: (query: string) => void;
  readonly clearFilter?: () => void;
  readonly filterActive?: ReadonlySignal<boolean>;
}

/** Returns true when `body` is a valid canonical `#<tag>` body (without leading `#`). */
export const isSearchTagBody = (body: string): boolean =>
  body.length > 0 && body.length <= MAX_TAG_LEN && SEARCH_TAG_BODY_RE.test(body);

/** Returns true for a single-line leading `#` or `#<prefix>` query (rejects `# Heading`, `##`+, spaces, and newlines). */
export const isLeadingTagQuery = (text: string): boolean =>
  text.length > 0 && text[0] === '#' && text.length - 1 <= MAX_TAG_LEN && SEARCH_TAG_PREFIX_RE.test(text.slice(1));

/** Normalizes a raw node tag for `#` search, returning `null` for invalid, secret, or internal tags. */
export function sanitizeNodeSearchTag(raw: string, exclude?: SearchTagExclude): string | null {
  const t = raw.trim().replace(/^#/, '').toLowerCase();
  if (!isSearchTagBody(t) || INTERNAL_TAGS.has(t) || SENSITIVE_SEG_RE.test(t)) return null;
  for (const p of INTERNAL_TAG_PREFIXES) if (t.startsWith(p)) return null;
  if (exclude?.tags?.has(t)) return null;
  if (exclude?.prefixes) {
    for (const p of exclude.prefixes) if (t.startsWith(p)) return null;
  }
  return t;
}

/**
 * Parses a page-search query at `caret`. Pass `caret < 0` (default) for committed filter mode
 * where every valid `#<tag>` token is placed in `tags` with no `activeTag`.
 */
export function parsePageSearchQuery(raw: string, caret = -1): PageSearchQuery {
  const tags: string[] = [];
  const seen = new Set<string>();
  const textParts: string[] = [];
  const otherParts: string[] = [];
  let activeTag: ActiveSearchTag | null = null;
  let plainToken: ActivePlainToken | null = null;
  const c = caret < 0 ? -1 : Math.min(caret, raw.length);
  const re = /\S+/g;
  let m: RegExpExecArray | null;
  while ((m = re.exec(raw)) !== null) {
    const tok = m[0];
    const start = m.index;
    const end = start + tok.length;
    const atCaret = c > start && c <= end;
    if (tok.startsWith('#')) {
      const fullBody = tok.slice(1);
      if (atCaret) {
        const prefix = raw.slice(start + 1, c);
        if (prefix.length <= MAX_TAG_LEN && SEARCH_TAG_PREFIX_RE.test(prefix) && SEARCH_TAG_PREFIX_RE.test(fullBody)) {
          activeTag = { query: prefix.toLowerCase(), full: fullBody.toLowerCase(), start, end };
          continue;
        }
      }
      if (isSearchTagBody(fullBody)) {
        const low = fullBody.toLowerCase();
        if (!seen.has(low)) { seen.add(low); tags.push(low); }
        continue;
      }
      if (fullBody === '' && c < 0) continue;
    }
    textParts.push(tok);
    if (atCaret && tok.length >= 2 && tok.length <= MAX_TAG_LEN && !/^[/?@#]/.test(tok) && SEARCH_TAG_PREFIX_RE.test(tok)) {
      plainToken = { text: tok.toLowerCase(), start, end };
    } else {
      otherParts.push(tok);
    }
  }
  return {
    raw,
    tags,
    text: textParts.join(' '),
    textWithoutPlain: otherParts.join(' '),
    activeTag,
    plainToken: activeTag ? null : plainToken,
  };
}

/** Splits a committed filter query into canonical lowercase `#<tag>` bodies and remaining query text. */
export function splitSearchTagTokens(raw: string): { readonly tags: readonly string[]; readonly rest: string } {
  if (!raw.includes('#')) return { tags: [], rest: raw };
  const p = parsePageSearchQuery(raw, -1);
  return { tags: p.tags, rest: p.text };
}

/** Normalizes a search input into the canonical query string persisted by `applyFilter` (or `''` if empty/bare `#`). */
export function normalizeApplicableSearchQuery(raw: string): string {
  const trimmed = raw.trim().replace(/\s+/g, ' ');
  if (!trimmed) return '';
  const p = parsePageSearchQuery(trimmed, -1);
  if (p.tags.length === 0 && !p.text) return '';
  return [...p.tags.map((t) => `#${t}`), p.text].filter(Boolean).join(' ');
}

/** Toggles a canonical `#<tag>` token inside a committed filter query, preserving other tags and plain text. */
export function toggleSearchTagQuery(raw: string, tag: string): string {
  const clean = tag.trim().replace(/^#+/, '').toLowerCase();
  if (!isSearchTagBody(clean)) return normalizeApplicableSearchQuery(raw);
  const p = parsePageSearchQuery(raw.trim().replace(/\s+/g, ' '), -1);
  const next = p.tags.includes(clean) ? p.tags.filter((t) => t !== clean) : [...p.tags, clean];
  return [...next.map((t) => `#${t}`), p.text].filter(Boolean).join(' ');
}

/** Returns true when `itemTags` satisfies every committed tag (`AND`) and optional in-progress `activePrefix`. */
export function matchesSearchTags(
  itemTags: readonly string[] | undefined,
  required: readonly string[],
  activePrefix = '',
): boolean {
  if (required.length === 0 && !activePrefix) return true;
  if (!itemTags || itemTags.length === 0) return false;
  for (const want of required) {
    if (!itemTags.includes(want)) return false;
  }
  if (activePrefix) {
    return itemTags.some((t) => t === activePrefix || t.startsWith(activePrefix));
  }
  return true;
}

function matchTagRank(tag: string, q: string, plain: boolean): number | null {
  if (!q) return plain ? null : 500;
  if (tag === q) return 950;
  if (tag.startsWith(q)) return 800 - Math.min(40, tag.length - q.length);
  if (plain) return null;
  const ci = q.indexOf(':');
  if (ci > 0) {
    const ns = q.slice(0, ci + 1);
    const rest = q.slice(ci + 1).replace(/^@/, '');
    if (tag.startsWith(ns) && rest) {
      const idx = tag.indexOf(rest, ns.length);
      if (idx >= 0) return 600 - Math.min(40, idx);
    }
  }
  if (q.length >= 2) {
    for (let i = 1; i <= tag.length - q.length; i++) {
      const prev = tag[i - 1]!;
      if ((prev === ':' || prev === '_' || prev === '-' || prev === '/') && tag.startsWith(q, i)) {
        return 660 - Math.min(40, i);
      }
    }
  }
  return null;
}

/**
 * Synthesizes page-scoped `#<tag>` completion options with live `AND`-narrowed match counts.
 * Returns `[]` when neither an active `#` token nor a matching plain-prefix token is at the caret.
 */
export function buildPageSearchTagItems<T extends PageSearchTaggedEntry>(
  items: readonly T[],
  parsed: PageSearchQuery,
  opts: {
    readonly declared?: readonly PageSearchTag[];
    readonly matchesText?: (item: T, text: string) => boolean;
    readonly rangeOffset?: number;
    readonly activeTags?: ReadonlySet<string>;
    readonly exclude?: SearchTagExclude;
    readonly preferDeclared?: boolean;
  } = {},
): readonly PageSearchTagOption[] {
  const isHash = parsed.activeTag !== null;
  const plain = !isHash;
  const off = opts.rangeOffset ?? 0;
  const q = isHash ? parsed.activeTag!.query : (parsed.plainToken?.text ?? '');
  const range: readonly [number, number] | null = isHash
    ? [parsed.activeTag!.start + off, parsed.activeTag!.end + off]
    : (parsed.plainToken ? [parsed.plainToken.start + off, parsed.plainToken.end + off] : null);
  if (!range || (plain && !q)) return [];

  const meta = new Map<string, { readonly desc: PageSearchTag; readonly order: number }>();
  const declared = opts.declared ?? [];
  for (let i = 0; i < declared.length; i++) {
    const d = declared[i]!;
    const key = d.tag.trim().replace(/^#/, '').toLowerCase();
    if (isSearchTagBody(key) && !meta.has(key)) meta.set(key, { desc: d, order: i });
  }

  const baseText = isHash ? parsed.text : parsed.textWithoutPlain;
  const counts = new Map<string, number>();
  for (const it of items) {
    const its = it.tags;
    if (!its || its.length === 0) continue;
    if (!matchesSearchTags(its, parsed.tags)) continue;
    if (baseText && opts.matchesText && !opts.matchesText(it, baseText)) continue;
    const seen = new Set<string>();
    for (const t of its) {
      if (!t || seen.has(t)) continue;
      seen.add(t);
      counts.set(t, (counts.get(t) ?? 0) + 1);
    }
  }

  const committed = new Set(parsed.tags);
  const activeSet = opts.activeTags;
  const ex = opts.exclude;
  const pool = new Set<string>(counts.keys());
  for (const [k, m] of meta) if (m.desc.alwaysShow) pool.add(k);
  if (activeSet) for (const t of activeSet) if (isSearchTagBody(t)) pool.add(t);

  const hits: Array<{ tag: string; count: number; rank: number; order: number; active: boolean; desc?: PageSearchTag }> = [];
  for (const tag of pool) {
    if (committed.has(tag)) continue;
    if (ex?.tags?.has(tag) || ex?.prefixes?.some((p) => tag.startsWith(p))) continue;
    const count = counts.get(tag) ?? 0;
    const m = meta.get(tag);
    const active = Boolean(activeSet?.has(tag));
    if (count === 0 && !active && !m?.desc.alwaysShow) continue;
    const rank = matchTagRank(tag, q, plain);
    if (rank === null) continue;
    hits.push({
      tag,
      count,
      rank,
      order: m ? m.order : 10_000,
      active,
      ...(m ? { desc: m.desc } : {}),
    });
  }
  if (hits.length === 0) return [];

  if (opts.preferDeclared) {
    hits.sort((a, b) =>
      b.rank - a.rank
      || (b.active ? 1 : 0) - (a.active ? 1 : 0)
      || (b.order < 10_000 ? 1 : 0) - (a.order < 10_000 ? 1 : 0)
      || (b.count > 0 ? 1 : 0) - (a.count > 0 ? 1 : 0)
      || a.order - b.order
      || b.count - a.count
      || a.tag.localeCompare(b.tag),
    );
  } else {
    hits.sort((a, b) =>
      (b.count > 0 ? 1 : 0) - (a.count > 0 ? 1 : 0)
      || b.rank - a.rank
      || a.order - b.order
      || b.count - a.count
      || a.tag.localeCompare(b.tag),
    );
  }

  const cap = plain ? MAX_PLAIN_COMPLETIONS : MAX_HASH_COMPLETIONS;
  const out: PageSearchTagOption[] = [];
  for (let i = 0; i < hits.length && i < cap; i++) {
    const h = hits[i]!;
    const label = `#${h.tag}`;
    const fallbackDesc = h.desc ? 'Filter by state' : 'Tag on this page';
    out.push({
      id: `${PAGE_SEARCH_TAG_ID_PREFIX}${h.tag}`,
      label,
      description: h.desc?.description ?? fallbackDesc,
      category: PAGE_SEARCH_TAG_CATEGORY,
      icon: h.desc?.icon ?? 'filter',
      badge: String(h.count),
      insertText: label,
      replaceRange: range,
      tagToken: h.tag,
      preferPassive: plain,
      scoreBoost: 10_000 + (cap - i),
    });
  }
  return out;
}

/** Splices an inline token into `value[start..end]` with a single trailing space (never doubling spaces). */
export function spliceOmniboxInsert(
  value: string,
  start: number,
  end: number,
  rawToken: string,
  dedupSpace = false,
): { readonly next: string; readonly pos: number } {
  const clean = rawToken.trimEnd();
  const before = value.slice(0, start);
  const after = value.slice(end);
  if (dedupSpace && /^[ \u00a0]/.test(after)) {
    return { next: `${before}${clean}${after}`, pos: start + clean.length + 1 };
  }
  const tok = `${clean} `;
  return { next: `${before}${tok}${after}`, pos: start + tok.length };
}

/** Picks the initial active row index, skipping `preferPassive` plain-prefix tag hints when a literal match exists. */
export function pickInitialOmniboxIndex(
  rows: readonly { readonly item: { readonly disabled?: boolean; readonly preferPassive?: boolean } }[],
): number {
  let first = -1;
  for (let i = 0; i < rows.length; i++) {
    const it = rows[i]!.item;
    if (it.disabled) continue;
    if (first < 0) first = i;
    if (!it.preferPassive) return i;
  }
  return first;
}

interface HighlightRegistryLike {
  set(name: string, hl: unknown): void;
  delete(name: string): boolean;
}
type HighlightCtor = new (...ranges: Range[]) => unknown;
const activeHighlightRanges = new Map<HTMLElement, readonly Range[]>();

function collectTextNodes(node: Node, out: Text[]): void {
  for (let c = node.firstChild; c; c = c.nextSibling) {
    if (c.nodeType === 3) out.push(c as Text);
    else if (c.nodeType === 1) collectTextNodes(c, out);
  }
}

/** Styles inline `#<tag>` tokens inside a search input via CSS Custom Highlight API (zero DOM/caret churn). */
export function syncSearchTagHighlights(inp: HTMLElement | null, value: string, offset = 0): void {
  if (!inp) return;
  const doc = inp.ownerDocument;
  const win = (doc?.defaultView ?? globalThis) as unknown as {
    readonly CSS?: { readonly highlights?: HighlightRegistryLike };
    readonly Highlight?: HighlightCtor;
  };
  const reg = win.CSS?.highlights;
  const Hl = win.Highlight;
  const sub = offset > 0 ? value.slice(offset) : value;
  const hasHash = sub.includes('#');
  if (!hasHash || !inp.isConnected) {
    if (inp.dataset['hasTagTokens']) delete inp.dataset['hasTagTokens'];
    if (!activeHighlightRanges.delete(inp) || !reg || !Hl) return;
  } else {
    const ranges: Range[] = [];
    if (reg && Hl && typeof doc?.createRange === 'function') {
      const nodes: Text[] = [];
      collectTextNodes(inp, nodes);
      const map: Array<{ readonly n: Text; readonly o: number }> = [];
      let flat = '';
      for (const tn of nodes) {
        const txt = tn.nodeValue ?? '';
        for (let i = 0; i < txt.length; i++) {
          const ch = txt[i]!;
          if (ch === '\u200B') continue;
          map.push({ n: tn, o: i });
          flat += ch;
        }
      }
      const flatSub = offset > 0 ? flat.slice(offset) : flat;
      INLINE_TAG_RE.lastIndex = 0;
      let m: RegExpExecArray | null;
      while ((m = INLINE_TAG_RE.exec(flatSub)) !== null) {
        const tok = m[1]!;
        const end = offset + m.index + m[0].length;
        const start = end - tok.length;
        const sPt = map[start], ePt = map[end - 1];
        if (!sPt || !ePt) continue;
        const r = doc.createRange();
        r.setStart(sPt.n, sPt.o);
        r.setEnd(ePt.n, ePt.o + 1);
        ranges.push(r);
      }
    }
    INLINE_TAG_RE.lastIndex = 0;
    if (ranges.length > 0 || INLINE_TAG_RE.test(sub)) inp.dataset['hasTagTokens'] = 'true';
    else if (inp.dataset['hasTagTokens']) delete inp.dataset['hasTagTokens'];
    if (!reg || !Hl) return;
    if (ranges.length > 0) activeHighlightRanges.set(inp, ranges);
    else activeHighlightRanges.delete(inp);
  }
  const all: Range[] = [];
  for (const [el, rs] of activeHighlightRanges) {
    if (!el.isConnected) { activeHighlightRanges.delete(el); continue; }
    for (const r of rs) all.push(r);
  }
  if (all.length === 0) reg.delete(SEARCH_TAG_HIGHLIGHT);
  else reg.set(SEARCH_TAG_HIGHLIGHT, new Hl(...all));
}

type SearchTrigger = '?' | '>' | '#' | '/' | '@';

/** Returns true when `s` is a transient single-line leading omnibox command/query for `allowed`. */
export const isOmniboxCommandText = (s: string, allowed: ReadonlySet<SearchTrigger>): boolean =>
  !s.includes('\n') && (
    s.startsWith('?')
    || s.startsWith('/')
    || (s.startsWith('>') && allowed.has('>'))
    || (isLeadingTagQuery(s) && allowed.has('#'))
  );

/** Keeps sticky `Escape` dismissal for `>` / `#` prose while the matching leading sigil stays present. */
export const keepStickyDismiss = (d: string | null, v: string): string | null =>
  (d === '>' || d === '#') && v.startsWith(d) ? d : null;

export function omniboxDedupKey(
  it: { readonly label: string; readonly insertText?: string; readonly tagToken?: string; readonly commandId?: string; readonly onSelect?: unknown },
  trigger: SearchTrigger,
  search: boolean,
): string {
  if (search) return '';
  if (it.label.startsWith('/')) return `slash:${it.label.toLowerCase()}`;
  if (trigger === '#') {
    const tok = (it.tagToken ?? (it.label.startsWith('#') ? it.label.slice(1) : '')).trim().toLowerCase();
    if (tok) return `tag:${tok}`;
  }
  if (trigger === '@' && !it.commandId && !it.onSelect) {
    const tok = (it.insertText ?? it.label).trim().replace(/^@+/, '').toLowerCase();
    if (tok) return `at:${tok}`;
  }
  return '';
}

export function mergeOmniboxMention<T extends { readonly description?: string; readonly category?: string; readonly icon?: string; readonly badge?: string }>(
  win: T,
  lose: T,
  trigger: SearchTrigger,
): T {
  if (trigger !== '@') return win;
  const desc = win.description ?? lose.description, cat = win.category ?? lose.category;
  const icon = win.icon ?? lose.icon, badge = win.badge ?? lose.badge;
  return desc === win.description && cat === win.category && icon === win.icon && badge === win.badge
    ? win
    : { ...win, ...(desc !== undefined ? { description: desc } : {}), ...(cat !== undefined ? { category: cat } : {}), ...(icon !== undefined ? { icon } : {}), ...(badge !== undefined ? { badge } : {}) };
}

export function syncOmniboxModeChrome(
  frame: HTMLElement | null,
  inp: HTMLElement | null,
  list: HTMLElement | null,
  empty: HTMLElement | null,
  search: boolean,
  label: string | null,
): void {
  if (search) {
    frame?.setAttribute('role', 'dialog');
    frame?.setAttribute('aria-label', label ?? 'Search this page');
    empty?.setAttribute('role', 'status');
  } else {
    frame?.removeAttribute('role');
    frame?.removeAttribute('aria-label');
    empty?.removeAttribute('role');
  }
  inp?.setAttribute('aria-multiline', search ? 'false' : 'true');
  if (!search) syncSearchTagHighlights(inp, '');
  list?.setAttribute('aria-label', search ? 'Page search results' : 'Suggestions');
}

export function resolveOmniboxEmptyText(
  pending: number,
  search: boolean,
  hasQuery: boolean,
  custom?: string | null,
  trigger?: SearchTrigger,
): string {
  if (pending > 0) return 'Searching…';
  if (search) return custom?.trim() || (hasQuery ? 'No matches on this page' : 'Nothing to search on this page');
  if (trigger === '>') return 'No matching destinations — Esc to quote';
  if (trigger === '#') return hasQuery ? 'No matching tags — Esc to keep text' : 'No tags for this view — Esc to keep text';
  return 'No matches — try ?, >, #, /, or @';
}

/** Resolves the next omnibox value when clicking a visible `[data-trig]` filter pill. */
export function resolveOmniboxFilterSwitch(target: EventTarget | null, curQ: string): string | null {
  const btn = (target as Element | null)?.closest<HTMLButtonElement>('[data-trig]');
  if (!btn || btn.hidden) return null;
  const trig = btn.dataset['trig'] as SearchTrigger | undefined;
  if (trig !== '?' && trig !== '>' && trig !== '#' && trig !== '/' && trig !== '@') return null;
  if (trig === '#') {
    const cand = `#${(curQ.trim().split(/\s+/)[0] ?? '').replace(/^#+/, '')}`;
    return isLeadingTagQuery(cand) ? cand : '#';
  }
  return `${trig}${trig === '@' ? curQ.trim().replace(/\s+/g, '') : curQ}`;
}

/** Resolves a Tab completion fill for `/` commands and inline `@` mentions (returns `null` to activate directly). */
export function resolveOmniboxTabFill(
  value: string,
  m: { readonly trigger: SearchTrigger; readonly start: number; readonly end: number } | null,
  it: { readonly label: string; readonly insertText?: string },
): { readonly next: string; readonly pos: number; readonly inline: boolean } | null {
  const rawFill = it.insertText ?? (it.label.startsWith('/') ? it.label : undefined);
  const cleanFill = rawFill?.trimEnd();
  const curSlice = m ? value.slice(m.start, m.end).trimEnd() : value.trimEnd();
  if (!cleanFill || curSlice === cleanFill) return null;
  const inline = Boolean(m && m.trigger === '@');
  const tok = inline || Boolean(rawFill && /\s$/.test(rawFill)) ? `${cleanFill} ` : cleanFill;
  const next = inline && m ? `${value.slice(0, m.start)}${tok}${value.slice(m.end)}` : tok;
  return { next, pos: inline && m ? m.start + tok.length : next.length, inline };
}

/** Single entry surfaced by a view-scoped {@link PageSearchSource} inside omnibox page search. */
export interface PageSearchItem extends PageSearchTaggedEntry {
  readonly icon?: string;
  readonly disabled?: boolean;
  readonly onSelect?: () => void | Promise<void>;
  /** Optional lazy target resolver (e.g. expand/scroll a virtualized row) revealed by the enclosing search host. */
  readonly resolveTarget?: () => HTMLElement | null | Promise<HTMLElement | null>;
}

/** Domain-free, view-owned provider contract for page-scoped search (no cross-plugin imports or untyped events). */
export interface PageSearchSource extends PageSearchFilterHooks {
  readonly id: string;
  readonly label?: string;
  readonly placeholder?: string;
  readonly emptyText?: string;
  readonly version?: ReadonlySignal<number | string>;
  readonly getItems: () => readonly PageSearchItem[];
}

/** Request from a scoped pane/view trigger to toggle the enclosing host's page-scoped omnibox search. */
export interface PageSearchOpenRequest {
  readonly scopeRoot: HTMLElement;
  readonly trigger?: HTMLElement | null;
  readonly anchor?: HTMLElement | null;
  readonly actionId?: string;
}

export type PageSearchHostHandler = (req: PageSearchOpenRequest) => void;

export const PAGE_SEARCH_HOST_ATTR = 'data-imp-page-search' as const;
const pageSearchSources = new WeakMap<Element, PageSearchSource>();
const pageSearchHosts = new WeakMap<Element, PageSearchHostHandler>();

/** Registers a {@link PageSearchSource} on a mounted view element until disposed or `signal` aborts. */
export function registerPageSearch(host: Element, source: PageSearchSource, signal?: AbortSignal): () => void {
  if (signal?.aborted) return () => {};
  pageSearchSources.set(host, source);
  host.setAttribute?.(PAGE_SEARCH_HOST_ATTR, '');
  const dispose = (): void => {
    if (pageSearchSources.get(host) !== source) return;
    pageSearchSources.delete(host);
    host.removeAttribute?.(PAGE_SEARCH_HOST_ATTR);
  };
  signal?.addEventListener('abort', dispose, { once: true });
  return dispose;
}

/** Resolves the first non-hidden {@link PageSearchSource} registered on or inside `root`. */
export function findPageSearch(root: Element | null | undefined): PageSearchSource | null {
  if (!root) return null;
  const direct = pageSearchSources.get(root);
  if (direct) return direct;
  for (const el of root.querySelectorAll?.(`[${PAGE_SEARCH_HOST_ATTR}]`) ?? []) {
    const src = pageSearchSources.get(el);
    if (!src) continue;
    let hidden = false;
    for (let cur: Element | null = el; cur && cur !== root; cur = cur.parentElement) {
      if ((cur as HTMLElement).hidden || cur.hasAttribute('hidden')) { hidden = true; break; }
    }
    if (!hidden) return src;
  }
  return null;
}

/** Registers a container handler that toggles page-scoped omnibox search for descendant scoped panes. */
export function registerPageSearchHost(
  container: Element,
  handler: PageSearchHostHandler,
  signal?: AbortSignal,
): () => void {
  if (signal?.aborted) return () => {};
  pageSearchHosts.set(container, handler);
  const dispose = (): void => {
    if (pageSearchHosts.get(container) === handler) pageSearchHosts.delete(container);
  };
  signal?.addEventListener('abort', dispose, { once: true });
  return dispose;
}

function findPageSearchHost(from: Element | null | undefined): PageSearchHostHandler | null {
  for (let cur: Element | null | undefined = from; cur; cur = cur.parentElement) {
    const handler = pageSearchHosts.get(cur);
    if (handler) return handler;
  }
  return null;
}

export interface EscapeKeyEventLike {
  readonly key: string;
  readonly defaultPrevented?: boolean;
  readonly isComposing?: boolean;
  readonly keyCode?: number;
  readonly metaKey?: boolean;
  readonly ctrlKey?: boolean;
  readonly altKey?: boolean;
  readonly shiftKey?: boolean;
}

/** Returns true for an unmodified, unprevented `Escape` outside IME composition. */
export const isPlainEscape = (ev: EscapeKeyEventLike, composing = false): boolean =>
  ev.key === 'Escape' && !composing && !ev.defaultPrevented && !ev.isComposing && ev.keyCode !== 229
  && !ev.metaKey && !ev.ctrlKey && !ev.altKey && !ev.shiftKey;

/** Returns true when `el` remains connected, visible, and distinct from `body`/`html`. */
function isLiveFocusElement(doc: Document, el: Element | null | undefined): el is HTMLElement {
  if (!el || el === doc.body || el === doc.documentElement) return false;
  const h = el as HTMLElement;
  if (!h.isConnected || h.hidden || h.closest?.('[hidden]')) return false;
  if (doc.documentElement && typeof doc.documentElement.contains === 'function' && !doc.documentElement.contains(h)) return false;
  const gcs = doc.defaultView?.getComputedStyle;
  if (typeof gcs === 'function') {
    for (let c: Element | null = h; c && c !== doc.body && c !== doc.documentElement; c = c.parentElement) {
      const cs = gcs.call(doc.defaultView, c);
      if (cs && (cs.display === 'none' || (c === h && cs.visibility === 'hidden'))) return false;
    }
  }
  return true;
}

const pendingFocusRecovery = new WeakMap<Document, { readonly id: number; readonly cancel?: (id: number) => void }>();

function applyFilterFocus(doc: Document, fallback: HTMLElement | null | undefined): void {
  if (!fallback || !isLiveFocusElement(doc, fallback)) return;
  const added = !fallback.hasAttribute?.('tabindex');
  if (added) {
    fallback.setAttribute?.('tabindex', '-1');
    fallback.addEventListener?.('blur', () => {
      if (fallback.getAttribute?.('tabindex') === '-1') fallback.removeAttribute?.('tabindex');
    }, { once: true });
  }
  fallback.focus?.({ preventScroll: true });
}

function recoverFilterFocusWith(
  doc: Document,
  prev: Element | null | undefined,
  resolveFallback: () => HTMLElement | null | undefined,
): void {
  if (!prev || prev === doc.body || prev === doc.documentElement) return;
  const prevPending = pendingFocusRecovery.get(doc);
  if (prevPending) {
    pendingFocusRecovery.delete(doc);
    prevPending.cancel?.(prevPending.id);
  }
  if (!isLiveFocusElement(doc, doc.activeElement)) {
    applyFilterFocus(doc, resolveFallback());
    return;
  }
  if (doc.activeElement !== prev) return;
  const win = doc.defaultView;
  const raf = win?.requestAnimationFrame;
  if (typeof raf !== 'function') return;
  const cancel = typeof win?.cancelAnimationFrame === 'function' ? win.cancelAnimationFrame.bind(win) : undefined;
  const id = raf.call(win, () => {
    if (pendingFocusRecovery.get(doc)?.id === id) pendingFocusRecovery.delete(doc);
    if (doc.documentElement && doc.documentElement.isConnected === false) return;
    if (isLiveFocusElement(doc, doc.activeElement)) return;
    applyFilterFocus(doc, resolveFallback());
  });
  pendingFocusRecovery.set(doc, cancel ? { id, cancel } : { id });
}

/** Moves focus to `fallback` (with temporary `tabindex="-1"`) when clearing a filter detached or hid `prev`. */
export function recoverFilterFocus(
  doc: Document,
  prev: Element | null | undefined,
  fallback: HTMLElement | null | undefined,
): void {
  if (!fallback) return;
  recoverFilterFocusWith(doc, prev, () => fallback);
}

/** Returns true when `from` sits inside a container with a registered page-search host handler. */
export function hasPageSearchHost(from: Element | null | undefined): boolean {
  return findPageSearchHost(from) !== null;
}

/** Asks the nearest enclosing page-search host to toggle scoped search for `req.scopeRoot`. */
export function requestPageSearch(req: PageSearchOpenRequest): boolean {
  const handler = findPageSearchHost(req.scopeRoot) ?? findPageSearchHost(req.trigger);
  if (!handler) return false;
  handler(req);
  return true;
}

/** Minimal visible scope entry consulted by {@link createScopeFilterOps}. */
export interface ScopeFilterEntry {
  readonly root: HTMLElement | null;
  readonly filterBox?: ImpFilterBox | null;
}

/** Host handles required by {@link createScopeFilterOps}. */
export interface ScopeFilterOpsOptions {
  readonly omnibox: { readonly ownerDocument: Document };
  readonly shell: HTMLElement;
  readonly getViewRoot: () => HTMLElement | null;
  readonly signal: AbortSignal;
}

/** Options for clearing an active scope filter via {@link createScopeFilterOps}. */
export interface ScopeClearFilterOptions {
  readonly restoreFocus?: boolean;
  readonly reason?: FilterBoxClearReason;
}

/** Returns the first `<imp-filter-box>` within `root`, if any. */
export const findScopeFilterBox = (root: HTMLElement | null): ImpFilterBox | null =>
  root?.querySelector?.<ImpFilterBox>('imp-filter-box') ?? null;

const hasHiddenAncestor = (el: Element, root: Element): boolean => {
  for (let cur: Element | null = el.parentElement; cur && cur !== root; cur = cur.parentElement) {
    if ((cur as HTMLElement).hidden || cur.hasAttribute('hidden')) return true;
  }
  return false;
};

const findVisibleFilterBoxes = (root: HTMLElement | null): ImpFilterBox[] => {
  if (!root) return [];
  const out: ImpFilterBox[] = [];
  for (const fb of root.querySelectorAll?.<ImpFilterBox>('imp-filter-box') ?? []) {
    if (!hasHiddenAncestor(fb, root)) out.push(fb);
  }
  return out;
};

const isFilterBoxClearable = (fb: ImpFilterBox): boolean =>
  !fb.disabled && (Boolean(fb.active) || (typeof fb.value === 'string' && fb.value.length > 0));

/** Clears a scope's `PageSearchSource` or `<imp-filter-box>` synchronously. */
export const clearScopeFilter = (
  src: PageSearchSource | null,
  fb: ImpFilterBox | null,
  reason: FilterBoxClearReason = 'button',
): void => {
  if (src?.clearFilter) src.clearFilter();
  else if (fb) fb.clear(reason);
  else if (src?.applyFilter) src.applyFilter('');
};

/** Synchronous `0 ms` `PageSearchSource` / `<imp-filter-box>` filter ops shared by lazy and full page search. */
export function createScopeFilterOps(
  opts: ScopeFilterOpsOptions,
  readScopes: () => readonly ScopeFilterEntry[],
  onCleared?: () => void,
  afterCleared?: () => void,
) {
  const doc = opts.omnibox.ownerDocument;
  const resolveFilterRoot = (root: HTMLElement | null) => {
    if (!root) return { src: null, canClearSrc: false, fb: null, fbs: [] as ImpFilterBox[] };
    const sc = untrack(readScopes).find((s) => s.root === root);
    const src = findPageSearch(root);
    const canClearSrc = Boolean(src?.clearFilter || src?.applyFilter);
    const hasExplicitFb = sc !== undefined && sc.filterBox !== undefined;
    const fb = hasExplicitFb ? (sc.filterBox ?? null) : findScopeFilterBox(root);
    const fbs = hasExplicitFb || canClearSrc ? (fb ? [fb] : []) : findVisibleFilterBoxes(root);
    return { src, canClearSrc, fb, fbs };
  };
  const hasFilterController = (root: HTMLElement | null = opts.getViewRoot()): boolean => {
    if (opts.signal.aborted) return false;
    const { canClearSrc, fbs } = resolveFilterRoot(root);
    return canClearSrc || fbs.some((b) => !b.disabled);
  };
  const hasActiveFilter = (root: HTMLElement | null = opts.getViewRoot()): boolean => untrack(() => {
    if (opts.signal.aborted) return false;
    const { src, canClearSrc, fbs } = resolveFilterRoot(root);
    const rawQ = src?.getFilter?.();
    const srcActive = Boolean(src?.filterActive?.peek() || (typeof rawQ === 'string' && rawQ.length > 0));
    return (canClearSrc && srcActive) || fbs.some(isFilterBoxClearable);
  });
  const clearFilter = (
    root: HTMLElement | null = opts.getViewRoot(),
    clearOpts?: ScopeClearFilterOptions,
  ): boolean => {
    if (opts.signal.aborted || !root || !hasActiveFilter(root)) return false;
    const { src, canClearSrc, fb, fbs } = resolveFilterRoot(root);
    const reason = clearOpts?.reason ?? 'button';
    const prevActive = doc.activeElement;
    let cleared = false;
    batch(() => {
      if (canClearSrc) {
        clearScopeFilter(src, fb, reason);
        cleared = true;
      } else {
        for (const b of fbs) {
          if (isFilterBoxClearable(b) && b.clear(reason)) cleared = true;
        }
      }
      if (cleared) onCleared?.();
    });
    if (!cleared) return false;
    if (afterCleared) untrack(afterCleared);
    if (clearOpts?.restoreFocus) {
      recoverFilterFocusWith(doc, prevActive, () => {
        if (opts.signal.aborted) return null;
        return isLiveFocusElement(doc, root) ? root : opts.shell;
      });
    }
    return true;
  };
  return { hasFilterController, hasActiveFilter, clearFilter };
}

const HTML_MASK_TAGS = ['code', 'pre', 'script', 'html-inline', 'html-widget'] as const;
const HTML_WS_RE = /^[\t\n\f\r ]$/;
const LINE_BLANK_RE = /^[\t\r ]*$/;
const URL_DELIM_RE = /^[\t\n\v\f\r "'<>`]$/;

function skipBq(src: string, from: number, end: number, max: number): readonly [number, number] {
  let p = from;
  let d = 0;
  while (d < max) {
    let s = p;
    while (s < end && s - p < 3 && src[s] === ' ') s++;
    if (s >= end || src[s] !== '>') break;
    d++;
    p = s + 1;
    if (p < end && (src[p] === ' ' || src[p] === '\t')) p++;
  }
  return [p, d];
}

function matchFenceOpen(src: string, ls: number, le: number): readonly [string, number, number, number, number] | null {
  const [p, bq] = skipBq(src, ls, le, le - ls + 1);
  let s = p;
  while (s < le && s - p < 3 && src[s] === ' ') s++;
  let listIndent = 0;
  const first = src[s];
  if (first !== undefined) {
    let me = -1;
    if (first === '-' || first === '*' || first === '+') {
      me = s + 1;
    } else if (first >= '0' && first <= '9') {
      let d = s + 1;
      while (d < le && d - s < 9 && src[d]! >= '0' && src[d]! <= '9') d++;
      if (src[d] === '.' || src[d] === ')') me = d + 1;
    }
    if (me >= 0) {
      let after = me;
      while (after < le && after - me < 4 && src[after] === ' ') after++;
      if (after > me) {
        s = after;
        listIndent = after - p;
      }
    }
  }
  const ch = src[s];
  if (ch !== '`' && ch !== '~') return null;
  let e = s + 1;
  while (e < le && src[e] === ch) e++;
  if (e - s < 3 || (ch === '`' && src.slice(e, le).includes('`'))) return null;
  const brk = listIndent === 0 && LINE_BLANK_RE.test(src.slice(e, le)) ? s : ls - 1;
  return [ch, e - s, bq, brk, listIndent];
}

/** Masks fenced (``` / ~~~, including blockquoted) and inline backtick code spans with spaces in O(n) time, preserving `\n` and offsets. */
export function maskCodeSpans(src: string): string {
  if (!src.includes('`') && !src.includes('~')) return src;
  const n = src.length;
  // Pre-index backtick runs `[start, rawLen, escapedLead]` and paragraph/fence break positions in one O(n) pass.
  const runs: Array<readonly [number, number, boolean]> = [];
  const byLen = new Map<number, number[]>();
  const runAt = new Map<number, number>();
  const breaks: number[] = [];
  let prevBq = 0;
  let nextTick = src.indexOf('`');
  for (let ls = 0; ls < n; ) {
    const idx = src.indexOf('\n', ls);
    const le = idx < 0 ? n : idx;
    const [p, bq] = skipBq(src, ls, le, le - ls + 1);
    if (LINE_BLANK_RE.test(src.slice(p, le))) {
      breaks.push(ls);
      prevBq = 0;
    } else {
      if (bq > prevBq) {
        breaks.push(ls);
      } else {
        const fo = matchFenceOpen(src, ls, le);
        if (fo) breaks.push(fo[3]);
      }
      prevBq = bq;
      if (nextTick >= 0 && nextTick < p) nextTick = src.indexOf('`', p);
      while (nextTick >= 0 && nextTick < le) {
        const k = nextTick;
        let bs = k;
        while (bs > p && src[bs - 1] === '\\') bs--;
        let te = k + 1;
        while (te < le && src[te] === '`') te++;
        const ri = runs.length;
        const rl = te - k;
        runs.push([k, rl, (k - bs) % 2 === 1]);
        runAt.set(k, ri);
        let bucket = byLen.get(rl);
        if (!bucket) { bucket = []; byLen.set(rl, bucket); }
        bucket.push(ri);
        nextTick = src.indexOf('`', te);
      }
    }
    ls = idx < 0 ? n : idx + 1;
  }

  const out: string[] = [];
  const cursors = new Map<number, number>();
  let cur = 0;
  let i = 0;
  let bol = true;
  let bi = 0;
  const maskTo = (from: number, to: number): void => {
    if (from > cur) out.push(src.slice(cur, from));
    out.push(src.slice(from, to).replace(/[^\n]/g, ' '));
    cur = to;
  };
  while (i < n) {
    if (bol) {
      const idx = src.indexOf('\n', i);
      const le = idx < 0 ? n : idx;
      const fo = matchFenceOpen(src, i, le);
      if (fo) {
        const [ch, flen, bq, , listIndent] = fo;
        let sc = idx < 0 ? n : idx + 1;
        let end = n;
        while (sc < n) {
          const ci = src.indexOf('\n', sc);
          const ce0 = ci < 0 ? n : ci;
          const [cp, gbq] = skipBq(src, sc, ce0, bq);
          if (gbq < bq) { end = sc; break; }
          let cs = cp;
          let col = 0;
          while (cs < ce0 && col < listIndent + 3) {
            if (src[cs] === ' ') { col++; cs++; }
            else if (listIndent > 0 && src[cs] === '\t') { col += 4 - (col % 4); cs++; }
            else break;
          }
          if (listIndent > 0 && col < listIndent && !LINE_BLANK_RE.test(src.slice(cs, ce0))) {
            end = sc;
            break;
          }
          let ce = cs;
          while (ce < ce0 && src[ce] === ch) ce++;
          if (col <= listIndent + 3 && ce - cs >= flen && LINE_BLANK_RE.test(src.slice(ce, ce0))) {
            end = ci < 0 ? n : ci + 1;
            break;
          }
          sc = ci < 0 ? n : ci + 1;
        }
        maskTo(i, end);
        i = end;
        continue;
      }
    }
    if (src[i] === '`') {
      const ri = runAt.get(i);
      if (ri !== undefined) {
        const [st, rl, esc] = runs[ri]!;
        const os = esc ? st + 1 : st;
        const ol = esc ? rl - 1 : rl;
        if (ol > 0) {
          const list = byLen.get(ol);
          if (list) {
            let c = cursors.get(ol) ?? 0;
            while (c < list.length && list[c]! <= ri) c++;
            cursors.set(ol, c);
            const ci = list[c];
            if (ci !== undefined) {
              const cs = runs[ci]![0];
              while (bi < breaks.length && breaks[bi]! <= os) bi++;
              if (bi >= breaks.length || breaks[bi]! >= cs) {
                cursors.set(ol, c + 1);
                maskTo(os, cs + ol);
                i = cs + ol;
                bol = false;
                continue;
              }
            }
          }
        }
        i = st + rl;
        bol = false;
        continue;
      }
    }
    bol = src[i] === '\n';
    i++;
  }
  return cur === 0 ? src : (out.push(src.slice(cur)), out.join(''));
}

/** Masks closed/self-closing `<code>`, `<pre>`, `<script>`, `<html-inline>`, and `<html-widget>` spans with spaces in O(n) time, preserving `\n` and offsets. */
function maskSuppressedHtml(src: string): string {
  if (!src.includes('<')) return src;
  const n = src.length;
  // `memo = [noGtFrom, noDquoteFrom, noSquoteFrom]` + `failed` quote-open offsets bound every failed
  // attribute scan (including overlapping alternating-quote chains) to strictly O(n) total.
  const openTag = (pos: number, memo: number[], failed: Set<number>): readonly [number, number, boolean] | null => {
    for (let k = 0; k < HTML_MASK_TAGS.length; k++) {
      const t = HTML_MASK_TAGS[k]!;
      const a = pos + 1 + t.length;
      if (a >= n || src.slice(pos + 1, a).toLowerCase() !== t) continue;
      const b = src[a]!;
      if (b === '>') return [k, a + 1, false];
      if (b === '/') return src[a + 1] === '>' ? [k, a + 2, true] : null;
      if (!HTML_WS_RE.test(b)) continue;
      let j = a + 1;
      let uq = j;
      let st = 0; // 0=space, 1=name, 2=afterName, 3=beforeVal, 4=unquotedVal, 5=selfCloseSlash
      if (j >= memo[0]!) return null;
      let seen: number[] | undefined;
      const fail = (): null => {
        if (seen) {
          for (const qp of seen) failed.add(qp);
        }
        return null;
      };
      while (j < n) {
        const c = src[j]!;
        if (st === 5) return c === '>' ? [k, j + 1, true] : fail();
        if (c === '>') return [k, j + 1, false];
        if (c === '<') return fail();
        if ((st === 0 || st === 3) && (c === '"' || c === "'")) {
          const qi = c === '"' ? 1 : 2;
          if (failed.has(j) || j + 1 >= memo[qi]!) return fail();
          (seen ??= []).push(j);
          const q = src.indexOf(c, j + 1);
          if (q < 0) { memo[qi] = j + 1; return fail(); }
          j = uq = q + 1;
          st = 0;
          if (j >= memo[0]!) return fail();
        } else if (c === '/' && st < 3) { st = 5; j++; }
        else if (c === '=' && (st === 1 || st === 2)) { st = 3; j++; }
        else if (HTML_WS_RE.test(c)) { if (st === 1) st = 2; else if (st === 4) st = 0; j++; }
        else { if (st === 0 || st === 2) st = 1; else if (st === 3) st = 4; j++; }
      }
      if (uq < memo[0]!) memo[0] = uq;
      return fail();
    }
    return null;
  };
  const closeTag = (pos: number, t: string): number => {
    if (src[pos + 1] !== '/') return -1;
    let j = pos + 2;
    while (j < n && HTML_WS_RE.test(src[j]!)) j++;
    if (j + t.length >= n || src.slice(j, j + t.length).toLowerCase() !== t) return -1;
    j += t.length;
    while (j < n && HTML_WS_RE.test(src[j]!)) j++;
    return src[j] === '>' ? j + 1 : -1;
  };
  // HTML raw-text `<script>` closes at the first `</script\s*>`; monotone cursor `sc = [exhausted, start, end]` is O(n).
  const findScript = (from: number, sc: number[]): number => {
    if (sc[0]) return -1;
    if (sc[1]! >= from) return sc[2]!;
    for (let p = Math.max(from, sc[2]!); (p = src.indexOf('<', p)) >= 0; p++) {
      const ce = closeTag(p, 'script');
      if (ce >= 0) { sc[1] = p; sc[2] = ce; return ce; }
    }
    sc[0] = 1;
    return -1;
  };
  // Per-tag stack pre-pass pairs nested open/close tags (`<code>a<code>b</code>c</code>`) and leaves unclosed openers unmatched.
  const maps: Array<Map<number, number> | undefined> = [];
  const buildMap = (kind: number, start: number): Map<number, number> => {
    const t = HTML_MASK_TAGS[kind]!;
    const map = new Map<number, number>();
    const stk: number[] = [];
    const m = [n + 1, n + 1, n + 1];
    const failed = new Set<number>();
    const sc = [0, -1, -1];
    for (let p = start; (p = src.indexOf('<', p)) >= 0; ) {
      const ce = closeTag(p, t);
      if (ce >= 0) {
        const openAt = stk.pop();
        if (openAt !== undefined) map.set(openAt, ce);
        p = ce;
        continue;
      }
      const op = openTag(p, m, failed);
      if (op) {
        if (op[0] === kind && !op[2]) stk.push(p);
        else if (op[0] === 2 && !op[2]) {
          const end = findScript(op[1], sc);
          if (end >= 0) { p = end; continue; }
        }
        p = op[1];
        continue;
      }
      p++;
    }
    return map;
  };
  const memo = [n + 1, n + 1, n + 1];
  const failed = new Set<number>();
  const sc = [0, -1, -1];
  const out: string[] = [];
  let cur = 0;
  for (let i = 0; (i = src.indexOf('<', i)) >= 0; ) {
    const op = openTag(i, memo, failed);
    if (!op) { i++; continue; }
    const end = op[2]
      ? op[1]
      : op[0] === 2
        ? findScript(op[1], sc)
        : ((maps[op[0]] ??= buildMap(op[0], i)).get(i) ?? -1);
    if (end >= 0) {
      out.push(src.slice(cur, i), src.slice(i, end).replace(/[^\n]/g, ' '));
      cur = i = end;
    } else {
      i = op[1];
    }
  }
  return cur === 0 ? src : (out.push(src.slice(cur)), out.join(''));
}

/** Two-phase Markdown-then-HTML O(n) masker for code spans/fences, `<code>`/`<pre>`/`<script>`, and `<html-inline>`/`<html-widget>` (preserving `\n` and offsets; HTML comments are not stripped and an unclosed fence inside raw `<pre>` masks to EOF). */
export function maskCodeAndEmbeds(src: string): string {
  return maskSuppressedHtml(maskCodeSpans(src));
}

/** Returns true when `text[atStart]` (`@`) sits after a scheme (`://`), `mailto:`, or `www.` inside its non-whitespace URL token, caching per token span in `cache = [start, end, prefixEnd]`. */
export function isInsideUrl(text: string, atStart: number, cache: number[]): boolean {
  if (atStart < cache[0]! || atStart >= cache[1]!) {
    let s = atStart;
    let e = atStart + 1;
    while (s > 0 && !URL_DELIM_RE.test(text[s - 1]!)) s--;
    while (e < text.length && !URL_DELIM_RE.test(text[e]!)) e++;
    const tok = text.slice(s, e);
    let hit = tok.length + 1;
    const mi = tok.search(/mailto:/i);
    const wi = tok.search(/www\./i);
    if (mi >= 0) hit = Math.min(hit, mi + 7);
    if (wi >= 0) hit = Math.min(hit, wi + 4);
    for (let p = 0; (p = tok.indexOf('://', p)) >= 0 && p < hit; p += 3) {
      let k = p;
      while (k > 0 && /[a-z0-9+.-]/i.test(tok[k - 1]!)) k--;
      if (/[a-z]/i.test(tok.slice(k, p))) { hit = Math.min(hit, p + 3); break; }
    }
    cache[0] = s;
    cache[1] = e;
    cache[2] = hit <= tok.length ? s + hit : -1;
  }
  return cache[2]! >= 0 && cache[2]! <= atStart;
}

const MAX_MENTION_LEN = 96;
const TRAILING_MENTION_PUNCT_RE = /[.:-]+$/;
/** Case-insensitive `@<id>` / `@role:<name>` regex source with two capture groups: `[lead, raw]`. */
export const MENTION_RE_SRC = '(^|[^a-zA-Z0-9._%+/=:&?#@\\\\-])@(role:[a-z0-9][a-z0-9._-]*|[a-z0-9][a-z0-9._-]*)(?![a-zA-Z0-9._@-])';
const MENTION_SCAN_RE = new RegExp(MENTION_RE_SRC, 'gi');

/** Trims trailing punctuation and validates a captured `@mention` body against `text[endIdx]`. */
export function normalizeMentionMatch(
  raw: string,
  text: string,
  endIdx: number,
): { readonly target: string; readonly isRole: boolean; readonly trail: string } | null {
  if (raw.length === 4 && raw.toLowerCase() === 'role' && text[endIdx] === ':') return null;
  const clean = raw.replace(TRAILING_MENTION_PUNCT_RE, '');
  if (!clean || clean.length > MAX_MENTION_LEN) return null;
  const isRole = clean.toLowerCase().startsWith('role:');
  if (isRole && (clean.length <= 5 || !/[a-z0-9]/i.test(clean[5]!))) return null;
  if (text[endIdx] === ':') {
    let k = endIdx + 1;
    while (k < text.length && (text[k] === '.' || text[k] === ':' || text[k] === '-')) k++;
    if (k < text.length && /[a-z0-9_]/i.test(text[k]!)) return null;
  }
  return { target: isRole ? clean.toLowerCase() : clean, isRole, trail: raw.slice(clean.length) };
}

/** Extracts deduplicated `@id` / `@role:<name>` mentions outside Markdown code, URLs/emails, HTML `<code>`/`<pre>`/`<script>`, and `<html-inline>`/`<html-widget>`. */
export function extractMentions(text: string): readonly string[] {
  if (!text.includes('@')) return Object.freeze([]);
  const clean = maskCodeAndEmbeds(text);
  if (!clean.includes('@')) return Object.freeze([]);
  const urlCache = [0, 0, -1];
  const seen = new Set<string>();
  const out: string[] = [];
  MENTION_SCAN_RE.lastIndex = 0;
  let m: RegExpExecArray | null;
  while ((m = MENTION_SCAN_RE.exec(clean)) !== null) {
    if (isInsideUrl(clean, m.index + (m[1]?.length ?? 0), urlCache)) continue;
    const norm = normalizeMentionMatch(m[2]!, clean, m.index + m[0].length);
    if (!norm) continue;
    const key = norm.target.toLowerCase();
    if (!seen.has(key)) { seen.add(key); out.push(norm.target); }
  }
  return Object.freeze(out);
}
