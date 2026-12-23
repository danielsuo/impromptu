/**
 * Domain-free `#` tag/facet parsing, sanitization, completion synthesis,
 * inline token splicing, and CSS Custom Highlight styling for `<imp-omnibox mode="search">`.
 *
 * Intentionally separate from dock/modal/composer `OmniboxTrigger` (`?` / `/` / `@`)
 * so `#` remains inert outside `mode="search"`.
 */
import type { ReadonlySignal } from '../core/reactive';

/** Valid canonical `#<tag>` body (supports namespaces `a:b`, `a::b`, `role:a/b`, and `scope:@id`). */
export const SEARCH_TAG_BODY_RE = /^[\p{L}\p{N}_](?:[\p{L}\p{N}_.:/@-]*[\p{L}\p{N}_-])?$/u;
/** Valid in-progress `#<prefix>` body while typing (allows empty `#` and trailing `:`). */
export const SEARCH_TAG_PREFIX_RE = /^(?:[\p{L}\p{N}_][\p{L}\p{N}_.:/@-]*)?$/u;
/** CSS Custom Highlight API name used to style inline `#<tag>` tokens in `mode="search"`. */
export const SEARCH_TAG_HIGHLIGHT = 'imp-search-tag' as const;
/** Prefix reserved for synthesized `#<tag>` completion option IDs. */
export const PAGE_SEARCH_TAG_ID_PREFIX = 'tag:' as const;
/** Category heading for synthesized `#<tag>` completion rows. */
export const PAGE_SEARCH_TAG_CATEGORY = 'Tags' as const;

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
  } = {},
): readonly PageSearchTagOption[] {
  const isHash = parsed.activeTag !== null;
  const plain = !isHash;
  const q = isHash ? parsed.activeTag!.query : (parsed.plainToken?.text ?? '');
  const range: readonly [number, number] | null = isHash
    ? [parsed.activeTag!.start, parsed.activeTag!.end]
    : (parsed.plainToken ? [parsed.plainToken.start, parsed.plainToken.end] : null);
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
  const pool = new Set<string>(counts.keys());
  for (const [k, m] of meta) if (m.desc.alwaysShow) pool.add(k);

  const hits: Array<{ tag: string; count: number; rank: number; order: number; desc?: PageSearchTag }> = [];
  for (const tag of pool) {
    if (committed.has(tag)) continue;
    const count = counts.get(tag) ?? 0;
    const m = meta.get(tag);
    if (count === 0 && !m?.desc.alwaysShow) continue;
    const rank = matchTagRank(tag, q, plain);
    if (rank === null) continue;
    hits.push({
      tag,
      count,
      rank,
      order: m ? m.order : 10_000,
      ...(m ? { desc: m.desc } : {}),
    });
  }
  if (hits.length === 0) return [];

  hits.sort((a, b) =>
    (b.count > 0 ? 1 : 0) - (a.count > 0 ? 1 : 0)
    || b.rank - a.rank
    || a.order - b.order
    || b.count - a.count
    || a.tag.localeCompare(b.tag),
  );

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

/** Styles inline `#<tag>` tokens inside a `mode="search"` input via CSS Custom Highlight API (zero DOM/caret churn). */
export function syncSearchTagHighlights(inp: HTMLElement | null, value: string): void {
  if (!inp) return;
  const doc = inp.ownerDocument;
  const win = (doc?.defaultView ?? globalThis) as unknown as {
    readonly CSS?: { readonly highlights?: HighlightRegistryLike };
    readonly Highlight?: HighlightCtor;
  };
  const reg = win.CSS?.highlights;
  const Hl = win.Highlight;
  const hasHash = value.includes('#');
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
      INLINE_TAG_RE.lastIndex = 0;
      let m: RegExpExecArray | null;
      while ((m = INLINE_TAG_RE.exec(flat)) !== null) {
        const tok = m[1]!;
        const end = m.index + m[0].length;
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
    if (ranges.length > 0 || INLINE_TAG_RE.test(value)) inp.dataset['hasTagTokens'] = 'true';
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
