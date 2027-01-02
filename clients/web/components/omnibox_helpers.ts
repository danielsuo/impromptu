/**
 * Domain-free Omnibox query routing, multi-token fuzzy/prefix/acronym scoring,
 * match-span extraction, category grouping, and version-memoized source caching.
 */
import { getWebStorage } from '../core/idb';
import type { JsonValue, UiState } from '../core/state';
import {
  type PageSearchQuery,
  type SearchTagBackspaceRange,
  isLeadingTagQuery,
  isSearchTagBody,
  matchesSearchTags,
  mergeOmniboxMention,
  omniboxDedupKey,
  spliceOmniboxInsert,
} from './omnibox_search';
export * from './omnibox_search';

export type OmniboxMode = 'dock' | 'modal' | 'search';
export type OmniboxTrigger = '?' | '>' | '#' | '/' | '@';

export const parseOmniboxMode = (raw: string | null | undefined): OmniboxMode =>
  raw === 'modal' || raw === 'search' ? raw : 'dock';

export interface OmniboxMatchSpan {
  readonly start: number;
  readonly end: number;
}

export interface OmniboxCandidate {
  readonly id: string;
  readonly label: string;
  readonly description?: string;
  readonly category?: string;
  readonly badge?: string;
  readonly keywords?: readonly string[];
  readonly scoreBoost?: number;
  readonly updatedMs?: number;
}

export interface OmniboxScoreResult {
  readonly score: number;
  readonly spans: readonly OmniboxMatchSpan[];
}

export interface OmniboxTriggerMatch {
  readonly trigger: OmniboxTrigger;
  readonly query: string;
  readonly start: number;
  readonly end: number;
}

export interface TokenBackspaceRange {
  readonly trigger: OmniboxTrigger;
  readonly start: number;
  readonly end: number;
}

export interface OmniboxRankedRow<T extends OmniboxCandidate = OmniboxCandidate> {
  readonly item: T;
  readonly score: number;
  readonly spans: readonly OmniboxMatchSpan[];
  readonly groupStart?: boolean;
  readonly groupLabel?: string;
  readonly page?: boolean;
}

export interface OmniboxGroupOptions {
  readonly maxPerCategory?: number;
  readonly pageCategoryCap?: number;
  readonly maxTotal?: number;
  readonly preserveOrder?: boolean;
}

const WORD_SEP = /[\s._:/\\>#-]/;

function isWordBoundary(s: string, i: number): boolean {
  if (i <= 0) return true;
  const prev = s[i - 1]!;
  const cur = s[i]!;
  return WORD_SEP.test(prev) || (prev >= 'a' && prev <= 'z' && cur >= 'A' && cur <= 'Z');
}

function mergeSpans(spans: OmniboxMatchSpan[]): readonly OmniboxMatchSpan[] {
  if (spans.length <= 1) return spans;
  const sorted = [...spans].sort((a, b) => a.start - b.start || a.end - b.end);
  const out: OmniboxMatchSpan[] = [sorted[0]!];
  for (let i = 1; i < sorted.length; i++) {
    const cur = sorted[i]!;
    const last = out[out.length - 1]!;
    if (cur.start <= last.end) {
      out[out.length - 1] = { start: last.start, end: Math.max(last.end, cur.end) };
    } else {
      out.push(cur);
    }
  }
  return out;
}

function scoreFieldWithSpans(
  q: string,
  raw: string,
  collectSpans: boolean,
  substringOnly = false,
): OmniboxScoreResult | null {
  if (!raw) return null;
  const low = raw.toLowerCase();
  if (low === q) {
    return { score: 1000, spans: collectSpans ? [{ start: 0, end: raw.length }] : [] };
  }
  if (low.startsWith(q)) {
    return {
      score: 820 - Math.min(40, raw.length - q.length),
      spans: collectSpans ? [{ start: 0, end: q.length }] : [],
    };
  }
  if (q.length > 0) {
    for (let i = low.indexOf(q, 1); i >= 0; i = low.indexOf(q, i + 1)) {
      if (isWordBoundary(raw, i)) {
        return {
          score: 680 - Math.min(50, i),
          spans: collectSpans ? [{ start: i, end: i + q.length }] : [],
        };
      }
    }
  }
  let qi = 0;
  let bh = 0;
  let first = -1;
  let last = -1;
  if (!substringOnly) {
    const acroSpans: OmniboxMatchSpan[] = [];
    for (let i = 0; i < low.length && qi < q.length; i++) {
      if (low[i] === q[qi] && isWordBoundary(raw, i)) {
        if (first < 0) first = i;
        last = i;
        bh++;
        qi++;
        if (collectSpans) acroSpans.push({ start: i, end: i + 1 });
      }
    }
    if (qi === q.length) {
      return {
        score: 540 + bh * 18 - Math.min(40, last - first),
        spans: collectSpans ? mergeSpans(acroSpans) : [],
      };
    }
  }
  const sub = low.indexOf(q);
  if (sub >= 0) {
    return {
      score: 260 - Math.min(60, sub * 2),
      spans: collectSpans ? [{ start: sub, end: sub + q.length }] : [],
    };
  }
  if (substringOnly) return null;
  qi = 0;
  bh = 0;
  first = -1;
  last = -1;
  let run = 0;
  const subseqSpans: OmniboxMatchSpan[] = [];
  for (let i = 0; i < low.length && qi < q.length; i++) {
    if (low[i] === q[qi]) {
      if (isWordBoundary(raw, i)) bh++;
      if (last === i - 1) run++;
      if (first < 0) first = i;
      last = i;
      qi++;
      if (collectSpans) subseqSpans.push({ start: i, end: i + 1 });
    }
  }
  if (qi < q.length) return null;
  return {
    score: Math.max(20, 130 + bh * 28 + run * 16 - Math.min(80, Math.max(0, last - first + 1 - q.length) * 3)),
    spans: collectSpans ? mergeSpans(subseqSpans) : [],
  };
}

function scoreSingleToken(token: string, cand: OmniboxCandidate, strict = false): OmniboxScoreResult | null {
  let bestScore: number | null = null;
  let bestSpans: readonly OmniboxMatchSpan[] = [];
  const rawLabel = scoreFieldWithSpans(token, cand.label, true, strict && cand.label.length > 80);
  const labelHit = rawLabel && (!strict || rawLabel.score >= 200) ? rawLabel : null;
  if (labelHit) {
    bestScore = labelHit.score;
    bestSpans = labelHit.spans;
  }
  const alt = (raw: string | undefined, weight: number, subOnly = false): void => {
    if (!raw) return;
    const hit = scoreFieldWithSpans(token, raw, false, subOnly);
    if (!hit || (strict && hit.score < 200)) return;
    const weighted = hit.score * weight;
    if (bestScore === null || weighted > bestScore) {
      bestScore = weighted;
    }
  };
  alt(cand.id, 0.92, strict);
  alt(cand.badge, 0.86, strict);
  alt(cand.category, 0.8, strict);
  for (const kw of cand.keywords ?? []) alt(kw, 0.88, strict && kw.length > 48);
  alt(cand.description, 0.65, strict);
  return bestScore === null ? null : { score: bestScore, spans: bestSpans };
}

/** Scores a candidate against a single- or multi-token query and extracts label highlight spans. */
export function scoreOmniboxCandidate(
  query: string,
  cand: OmniboxCandidate,
  frecency = 0,
  nowMs = 0,
  strict = false,
): OmniboxScoreResult | null {
  const q = query.trim().toLowerCase();
  const recencyBoost =
    cand.updatedMs && nowMs > cand.updatedMs
      ? Math.max(0, 36 - Math.min(36, Math.floor((nowMs - cand.updatedMs) / 3_600_000)))
      : 0;
  const boost = (cand.scoreBoost ?? 0) + frecency + recencyBoost;
  if (!q) return { score: 100 + boost, spans: [] };

  const tokens = q.split(/\s+/).filter(Boolean);
  if (tokens.length <= 1) {
    const single = scoreSingleToken(tokens[0] ?? q, cand, strict);
    return single ? { score: single.score + boost, spans: single.spans } : null;
  }

  let total = 0;
  const allSpans: OmniboxMatchSpan[] = [];
  for (const tok of tokens) {
    const hit = scoreSingleToken(tok, cand, strict);
    if (!hit) return null;
    total += hit.score;
    for (const sp of hit.spans) allSpans.push(sp);
  }
  return {
    score: total / tokens.length + boost + 40,
    spans: mergeSpans(allSpans),
  };
}

/** Backward-compatible numeric fuzzy score wrapper used by `<imp-omnibox>` and tests. */
export function scoreFuzzyQuery(query: string, cand: OmniboxCandidate, frecency = 0): number | null {
  return scoreOmniboxCandidate(query, cand, frecency)?.score ?? null;
}

/** Detects leading single-line `?`/`>`/`#`/`/` and inline `@` (or optional inline `/`) triggers at the active caret. */
export function matchOmniboxTrigger(
  text: string,
  caret: number,
  allowed: ReadonlySet<OmniboxTrigger>,
  inlineSlash = false,
): OmniboxTriggerMatch | null {
  if (!text) return null;
  const c0 = text[0];
  if (!inlineSlash && (c0 === '?' || c0 === '>' || c0 === '/') && allowed.has(c0) && !text.includes('\n')) {
    return {
      trigger: c0,
      query: c0 === '/' ? text.slice(1) : text.slice(1).trimStart(),
      start: 0,
      end: text.length,
    };
  }
  if (!inlineSlash && c0 === '#' && allowed.has('#') && isLeadingTagQuery(text)) {
    return { trigger: '#', query: text.slice(1), start: 0, end: text.length };
  }
  const end = Math.max(0, Math.min(caret, text.length));
  let i = end - 1;
  while (i >= 0 && !/\s/.test(text[i]!)) i--;
  const start = i + 1;
  const trig = text[start];
  if (start < end && (trig === '@' || (inlineSlash && trig === '/')) && allowed.has(trig)) {
    return { trigger: trig, query: text.slice(start + 1, end), start, end };
  }
  return null;
}

const TOKEN_BODY_RE = /^[\p{L}\p{N}_](?:[\p{L}\p{N}_.:-]*[\p{L}\p{N}_-])?$/u;
const TOKEN_CONT_RE = /[\p{L}\p{N}_/-]/u;
const TOKEN_AFTER_SEP_RE = /[\p{L}\p{N}_:]/u;

/** Returns true when `pos` lies inside a fenced (``` / ~~~) or inline backtick code span (incl. unclosed same-line runs). */
export function isInsideMarkdownCode(text: string, pos: number): boolean {
  if (!text.includes('`') && !text.includes('~~~')) return false;
  const n = text.length, lineStart = text.lastIndexOf('\n', Math.max(0, pos - 1)) + 1;
  let i = 0, bol = true, fenceCh = '', fenceLen = 0;
  while (i < n && i <= pos) {
    if (bol) {
      let sp = i;
      while (sp < n && sp - i < 3 && text[sp] === ' ') sp++;
      const ch = text[sp];
      if (ch === '`' || ch === '~') {
        let fe = sp;
        while (fe < n && text[fe] === ch) fe++;
        const flen = fe - sp, rawNl = text.indexOf('\n', fe), nl = rawNl < 0 ? n : rawNl;
        if (flen >= 3) {
          if (!fenceCh && (ch === '~' || !text.slice(fe, nl).includes('`'))) {
            fenceCh = ch; fenceLen = flen; i = nl + 1; continue;
          }
          if (fenceCh === ch && flen >= fenceLen && !text.slice(fe, nl).trim()) {
            if (pos <= nl) return true;
            fenceCh = ''; i = nl + 1; continue;
          }
        }
      }
    }
    if (fenceCh) {
      const nl = text.indexOf('\n', i);
      if (nl < 0 || pos <= nl) return true;
      i = nl + 1; bol = true; continue;
    }
    if (text[i] === '`') {
      let te = i;
      while (te < n && text[te] === '`') te++;
      const tlen = te - i;
      let s = te, close = -1;
      while (s < n) {
        const idx = text.indexOf('`', s);
        if (idx < 0) break;
        let ce = idx;
        while (ce < n && text[ce] === '`') ce++;
        if (ce - idx === tlen) { close = ce; break; }
        s = ce;
      }
      if (close >= 0) {
        if (pos >= i && pos < close) return true;
        i = close; bol = false; continue;
      }
      if (i >= lineStart && pos >= i) return true;
      i = te; bol = false; continue;
    }
    bol = text[i] === '\n';
    i++;
  }
  return Boolean(fenceCh);
}

/**
 * Resolves the `[start, end)` token-body slice to delete on Backspace when a collapsed caret sits
 * immediately after an active trigger token's body (e.g. `@worker|` -> `@|`), keeping the trigger.
 */
export function matchTokenBackspaceRange(
  text: string,
  selStart: number,
  selEnd: number,
  allowed: ReadonlySet<OmniboxTrigger>,
  inlineSlash = false,
): TokenBackspaceRange | null {
  if (!text || selStart !== selEnd || selStart <= 1 || selStart > text.length) return null;
  if (/\s/.test(text[selStart - 1]!)) return null;
  const next = text[selStart];
  if (next !== undefined && (TOKEN_CONT_RE.test(next) || ((next === '.' || next === ':') && TOKEN_AFTER_SEP_RE.test(text[selStart + 1] ?? '')))) {
    return null;
  }
  const m = matchOmniboxTrigger(text, selStart, allowed, inlineSlash);
  if (!m) return null;
  if (m.trigger === '#') return matchSearchTagBackspaceRange(text, selStart, selEnd);
  const start = m.start + 1;
  if (start >= selStart || !TOKEN_BODY_RE.test(text.slice(start, selStart))) return null;
  if (isInsideMarkdownCode(text, m.start)) return null;
  return { trigger: m.trigger, start, end: selStart };
}

/**
 * Resolves the `[start, end)` body slice to delete on Backspace for a `#<tag>` token inside
 * `<imp-omnibox mode="search">` (e.g. `#unread|` -> `#|`), leaving dock/composer `#` inert.
 */
export function matchSearchTagBackspaceRange(
  text: string,
  selStart: number,
  selEnd: number,
): SearchTagBackspaceRange | null {
  if (!text || selStart !== selEnd || selStart <= 1 || selStart > text.length) return null;
  if (/\s/.test(text[selStart - 1]!)) return null;
  const next = text[selStart];
  const after = text[selStart + 1] ?? '';
  if (next !== undefined && (TOKEN_CONT_RE.test(next) || next === '@' || ((next === '.' || next === ':') && (TOKEN_AFTER_SEP_RE.test(after) || after === '@')))) {
    return null;
  }
  let i = selStart - 1;
  while (i >= 0 && !/\s/.test(text[i]!)) i--;
  const hashPos = i + 1;
  if (text[hashPos] !== '#') return null;
  const start = hashPos + 1;
  if (start >= selStart || !isSearchTagBody(text.slice(start, selStart))) return null;
  if (isInsideMarkdownCode(text, hashPos)) return null;
  return { trigger: '#', start, end: selStart };
}

/** Dispatches whole-token Backspace for `<imp-omnibox>` (`#` in page search, active triggers otherwise). */
export function matchOmniboxTokenDelete(
  r: Range,
  text: string,
  caret: number,
  search: boolean,
  allowed: () => ReadonlySet<OmniboxTrigger>,
  pageQuery = false,
  dismissed: string | null = null,
): { readonly start: number; readonly end: number } | null {
  if (!isRangeAfterText(r)) return null;
  if (search) return matchSearchTagBackspaceRange(text, caret, caret);
  if (pageQuery && text.startsWith('?') && !text.includes('\n')) {
    const tag = caret > 1 ? matchSearchTagBackspaceRange(text.slice(1), caret - 1, caret - 1) : null;
    return tag ? { start: tag.start + 1, end: tag.end + 1 } : null;
  }
  const hit = matchTokenBackspaceRange(text, caret, caret, allowed(), false);
  return hit && hit.trigger !== dismissed ? hit : null;
}

/** Scores a candidate in `<imp-omnibox mode="search">`, enforcing `AND` `#<tag>` filtering and ranking tag options. */
export function scorePageSearchCandidate(
  parsed: PageSearchQuery,
  cand: OmniboxCandidate & { readonly tags?: readonly string[]; readonly tagToken?: string },
): OmniboxScoreResult | null {
  if (cand.tagToken !== undefined) {
    const q = parsed.activeTag ? parsed.activeTag.query : (parsed.plainToken?.text ?? '');
    const idx = q ? cand.label.toLowerCase().indexOf(q, 1) : -1;
    return {
      score: cand.scoreBoost ?? 10_000,
      spans: idx >= 0 ? [{ start: idx, end: idx + q.length }] : [],
    };
  }
  if (!matchesSearchTags(cand.tags, parsed.tags, parsed.activeTag?.query ?? '')) return null;
  return scoreOmniboxCandidate(parsed.text, cand, 0, 0, true);
}

/** Resolves an inline token splice for `@` mentions or `mode="search"` `#<tag>` completions. */
export function resolveOmniboxInlineInsert(
  value: string,
  m: OmniboxTriggerMatch | null,
  it: {
    readonly label: string;
    readonly insertText?: string;
    readonly replaceRange?: readonly [number, number];
    readonly commandId?: string;
    readonly onSelect?: unknown;
  },
  search: boolean,
): { readonly next: string; readonly pos: number; readonly trigger: OmniboxTrigger | '#' } | null {
  if (!m || it.commandId || it.onSelect) return null;
  if (search && it.insertText && it.replaceRange) {
    const sp = spliceOmniboxInsert(value, it.replaceRange[0], it.replaceRange[1], it.insertText, true);
    return { ...sp, trigger: '#' };
  }
  if (!search && m.trigger === '@') {
    const raw = it.insertText ?? (it.label.startsWith('@') ? it.label : `@${it.label}`);
    return { ...spliceOmniboxInsert(value, m.start, m.end, raw, false), trigger: '@' };
  }
  return null;
}

const PAGE_SEARCH_DOCK_BOOST = 200;

export interface OmniboxIngestState {
  readonly m: OmniboxTriggerMatch;
  readonly srch: boolean;
  readonly parsed: PageSearchQuery | null;
  readonly now: number;
  readonly frecencyOf: (id: string) => number;
  readonly seen: Set<string>;
  readonly seenCmds: Set<string>;
  readonly seenDedup: Map<string, number>;
}

/** Scores, filters, and deduplicates a batch of omnibox provider items into `out`. */
export function ingestOmniboxItems<T extends OmniboxCandidate & {
  readonly insertText?: string; readonly commandId?: string; readonly onSelect?: unknown;
  readonly tags?: readonly string[]; readonly tagToken?: string; readonly icon?: string;
}>(
  st: OmniboxIngestState,
  items: readonly T[],
  out: OmniboxRankedRow<T>[],
  localDedup: Map<string, number>,
  isPage = false,
): void {
  const { m, srch, parsed, now, frecencyOf, seen, seenCmds, seenDedup } = st;
  const pageMode = srch || isPage;
  for (const it of items) {
    if (!it?.id || (m.start > 0 && !it.insertText && (it.commandId || it.onSelect))) continue;
    const dk = omniboxDedupKey(it, m.trigger, pageMode);
    if (seen.has(it.id) && !(m.trigger === '@' && dk)) continue;
    const fr = pageMode ? 0 : Math.min(320, frecencyOf(it.id) + (it.commandId && it.id !== `cmd:${it.commandId}` ? frecencyOf(`cmd:${it.commandId}`) : 0));
    const res = pageMode && parsed ? scorePageSearchCandidate(parsed, it) : scoreOmniboxCandidate(m.query, it, fr, now, false);
    if (res === null) continue;
    const score = isPage && !srch && it.tagToken === undefined ? res.score + PAGE_SEARCH_DOCK_BOOST : res.score;
    const row: OmniboxRankedRow<T> = isPage ? { item: it, score, spans: res.spans, page: true } : { item: it, score, spans: res.spans };
    if (dk) {
      const prevIdx = localDedup.get(dk);
      if (prevIdx !== undefined && prevIdx < out.length) {
        const prev = out[prevIdx]!;
        if (score > prev.score) { out[prevIdx] = { ...row, item: mergeOmniboxMention(it, prev.item, m.trigger) }; seenDedup.set(dk, score); }
        else if (m.trigger === '@') { out[prevIdx] = { ...prev, item: mergeOmniboxMention(prev.item, it, m.trigger) }; }
        seen.add(it.id); if (it.commandId) seenCmds.add(it.commandId);
        continue;
      }
      const bestExisting = seenDedup.get(dk);
      if (bestExisting !== undefined && score <= bestExisting) {
        seen.add(it.id); if (it.commandId) seenCmds.add(it.commandId);
        continue;
      }
      seenDedup.set(dk, score);
      localDedup.set(dk, out.length);
    }
    seen.add(it.id); if (it.commandId) seenCmds.add(it.commandId); out.push(row);
  }
}

/** Drops Markdown syntax so a one-line search result reads as prose. */
export const searchPlainText = (raw: string): string =>
  raw
    .replace(/```[^\n`]*\n?/g, ' ')
    .replace(/!?\[([^\]]*)\]\([^)]*\)/g, '$1')
    .replace(/^[ \t]*\|?[ \t]*:?-{3,}.*$/gm, ' ')
    .replace(/^[ \t]*(?:#{1,6}|>|[-*+](?:[ \t]+\[[ xX]\])?)[ \t]+/gm, '')
    .replace(/[ \t]*\|[ \t]*/g, ' ')
    .replace(/(\*\*|__|~~|`)(?=\S)(.*?\S)\1/g, '$2')
    .replace(/\s+/g, ' ')
    .trim();

/** Merges late async provider rows while keeping `0..activeIdx` cursor-stable (§7.2.4). */
export function mergeAsyncOmniboxRows<T extends OmniboxCandidate>(
  cur: readonly OmniboxRankedRow<T>[],
  arr: readonly OmniboxRankedRow<T>[],
  activeIdx: number,
  dedupKeyOf: (it: T) => string,
  opts: OmniboxGroupOptions,
): { readonly rows: OmniboxRankedRow<T>[]; readonly resetActive: boolean } {
  const arrIds = new Set(arr.map((a) => a.item.id));
  const arrKeys = new Set(arr.map((a) => dedupKeyOf(a.item)).filter(Boolean));
  const maxTotal = opts.maxTotal ?? 40;
  if (cur.length && activeIdx >= 0) {
    const cut = Math.min(cur.length, activeIdx + 1);
    const head = cur.slice(0, cut);
    const headIds = new Set(head.map((r) => r.item.id));
    const headKeys = new Set(head.map((r) => dedupKeyOf(r.item)).filter(Boolean));
    const cleanArr = arr.filter((a) => !headIds.has(a.item.id) && !headKeys.has(dedupKeyOf(a.item)));
    const cleanTail = cur.slice(cut).filter((r) => !arrIds.has(r.item.id) && !arrKeys.has(dedupKeyOf(r.item)));
    const prevCat = cur[cut - 1]?.item.category?.trim() || 'Other';
    const grouped = groupAndCapOmniboxResults([...cleanTail, ...cleanArr], { ...opts, maxTotal: Math.max(0, maxTotal - cut) });
    // Continue the head's last group first, so its heading never appears twice.
    const tail = [...grouped.filter((r) => r.groupLabel === prevCat), ...grouped.filter((r) => r.groupLabel !== prevCat)]
      .map((r, i) => (i === 0 && r.groupStart && r.groupLabel === prevCat ? { item: r.item, score: r.score, spans: r.spans, groupLabel: prevCat, ...(r.page ? { page: true } : {}) } : r));
    return { rows: [...head, ...tail], resetActive: false };
  }
  const base = cur.filter((r) => !arrIds.has(r.item.id) && !arrKeys.has(dedupKeyOf(r.item)));
  return { rows: [...groupAndCapOmniboxResults([...base, ...arr], opts)], resetActive: true };
}

/** Returns true when a collapsed DOM range immediately follows non-empty text (ignoring ZWS). */
export function isRangeAfterText(r: Range): boolean {
  const sc = r.startContainer, so = r.startOffset;
  if (sc.nodeType === 3 && so > 0) return (sc.nodeValue ?? '').slice(0, so).replaceAll('\u200B', '').length > 0;
  const prev = sc.nodeType === 3 ? sc.previousSibling : sc.childNodes[so - 1];
  return prev?.nodeType === 3 && (prev.nodeValue ?? '').replaceAll('\u200B', '').length > 0;
}

/** Deletes `[start, end)` from a textarea via `execCommand('delete')` to preserve native Undo, with `setRangeText` fallback. */
export function deleteTextareaRange(ta: HTMLTextAreaElement, start: number, end: number): boolean {
  const prev = ta.value, doc = ta.ownerDocument;
  ta.setSelectionRange(start, end);
  if (doc?.activeElement === ta && typeof doc.execCommand === 'function') {
    try {
      if (doc.execCommand('delete') && ta.value !== prev) return true;
    } catch { /* fall back to setRangeText */ }
  }
  ta.setRangeText('', start, end, 'end');
  return false;
}

/**
 * Orders ranked omnibox items by category group (highest-scoring group first), caps per-category
 * noise when multiple categories are present, and annotates `groupStart` boundaries.
 */
export function groupAndCapOmniboxResults<T extends OmniboxCandidate>(
  ranked: readonly OmniboxRankedRow<T>[],
  opts?: OmniboxGroupOptions,
): readonly OmniboxRankedRow<T>[] {
  if (ranked.length === 0) return [];
  const maxTotal = opts?.maxTotal ?? 48;
  const maxPerCat = opts?.maxPerCategory ?? 8;
  const pageCap = opts?.pageCategoryCap ?? maxPerCat;

  const groups = new Map<string, OmniboxRankedRow<T>[]>();
  const groupTop = new Map<string, number>();
  for (const row of ranked) {
    const cat = row.item.category?.trim() || 'Other';
    const key = row.page ? `\0${cat}` : cat;
    let list = groups.get(key);
    if (!list) {
      list = [];
      groups.set(key, list);
      groupTop.set(key, row.score);
    } else if (row.score > (groupTop.get(key) ?? -1e9)) {
      groupTop.set(key, row.score);
    }
    list.push(row);
  }

  const orderedCats = [...groups.keys()].sort(
    (a, b) => (groupTop.get(b) ?? 0) - (groupTop.get(a) ?? 0) || (opts?.preserveOrder ? 0 : a.localeCompare(b)),
  );
  const multi = orderedCats.length > 1;
  const out: OmniboxRankedRow<T>[] = [];
  for (const key of orderedCats) {
    const isPage = key.startsWith('\0');
    const rawCat = isPage ? key.slice(1) : key;
    const cat = !isPage && groups.has(`\0${rawCat}`) ? `${rawCat} (all)` : rawCat;
    const rows = [...groups.get(key)!].sort((a, b) => b.score - a.score);
    const limit = multi ? Math.min(rows.length, isPage ? pageCap : maxPerCat) : rows.length;
    for (let i = 0; i < limit && out.length < maxTotal; i++) {
      const r = rows[i]!;
      const pg = r.page ? { page: true } : {};
      out.push(
        multi
          ? { item: r.item, score: r.score, spans: r.spans, groupLabel: cat, ...(i === 0 ? { groupStart: true } : {}), ...pg }
          : { item: r.item, score: r.score, spans: r.spans, ...pg },
      );
    }
  }
  return out;
}

/** Splits `label` into plain vs matched segments for safe DOM `<mark>` rendering. */
export function splitOmniboxLabelSpans(
  label: string,
  spans: readonly OmniboxMatchSpan[],
): readonly { readonly text: string; readonly hit: boolean }[] {
  if (!spans.length) return [{ text: label, hit: false }];
  const out: { readonly text: string; readonly hit: boolean }[] = [];
  let cur = 0;
  for (const sp of spans) {
    if (sp.start > cur) out.push({ text: label.slice(cur, sp.start), hit: false });
    out.push({ text: label.slice(sp.start, sp.end), hit: true });
    cur = sp.end;
  }
  if (cur < label.length) out.push({ text: label.slice(cur), hit: false });
  return out;
}

export const OMNIBOX_FILTER_PILLS: readonly { readonly trig: OmniboxTrigger; readonly label: string }[] = [
  { trig: '?', label: '? Search' },
  { trig: '>', label: '> Go' },
  { trig: '#', label: '# Tags' },
  { trig: '/', label: '/ Commands' },
  { trig: '@', label: '@ Mentions' },
];

const DRAFTS_KEY = 'imp.omnibox.drafts.v2', FRECENCY_KEY = 'imp.omnibox.frecency.v2';
const MAX_STORED = 64, DRAFT_DEBOUNCE_MS = 250, BAD_KEYS = new Set(['__proto__', 'constructor', 'prototype']);
const memStore = new Map<string, Record<string, JsonValue>>();
const draftTimers = new Map<string, ReturnType<typeof setTimeout>>();
let persistHost = { state: null as Pick<UiState, 'local'> | null, now: Date.now as () => number, persist: true };
let pagehideFlushBound = false;

export function setOmniboxPersistenceHost(next: { readonly state?: Pick<UiState, 'local'> | null; readonly now?: () => number; readonly persist?: boolean }): void {
  if (('state' in next && (next.state ?? null) !== persistHost.state) || (next.persist === false && persistHost.persist)) flushTargetDrafts();
  if ('state' in next) persistHost.state = next.state ?? null;
  if (next.now) persistHost.now = next.now;
  if (typeof next.persist === 'boolean') persistHost.persist = next.persist;
}
function cancelDraftTimer(key: string): void {
  const t = draftTimers.get(key);
  if (t !== undefined) { clearTimeout(t); draftTimers.delete(key); }
}
function prunePersistedMap(next: Record<string, JsonValue>): Record<string, JsonValue> {
  const ks = Object.keys(next).filter((k) => !BAD_KEYS.has(k)), out: Record<string, JsonValue> = {};
  for (const k of ks.slice(Math.max(0, ks.length - MAX_STORED))) out[k] = next[k]!;
  return out;
}
function commitPersistedMap(key: string, out: Record<string, JsonValue>): void {
  if (!persistHost.persist) return;
  if (persistHost.state) persistHost.state.local<Record<string, JsonValue>>('persisted', key, {}).value = out;
  try {
    const st = getWebStorage('local');
    if (!Object.keys(out).length) st?.removeItem(key);
    else st?.setItem(key, JSON.stringify(out));
  } catch { /* noop */ }
}
function bindPagehideFlush(): void {
  if (pagehideFlushBound || typeof globalThis.addEventListener !== 'function') return;
  pagehideFlushBound = true;
  globalThis.addEventListener('pagehide', () => flushTargetDrafts());
}
function readPersistedMap(key: string): Record<string, JsonValue> {
  if (!persistHost.persist || draftTimers.has(key)) return { ...(memStore.get(key) ?? {}) };
  const sv = persistHost.state?.local<Record<string, JsonValue>>('persisted', key, {}).peek();
  if (sv && typeof sv === 'object' && !Array.isArray(sv)) return { ...sv };
  try {
    const p: unknown = JSON.parse(getWebStorage('local')?.getItem(key) ?? 'null');
    if (p && typeof p === 'object' && !Array.isArray(p)) return { ...(p as Record<string, JsonValue>) };
  } catch { /* storage unavailable */ }
  return { ...(memStore.get(key) ?? {}) };
}
function writePersistedMap(key: string, next: Record<string, JsonValue>): void {
  cancelDraftTimer(key);
  const out = prunePersistedMap(next);
  memStore.set(key, out);
  commitPersistedMap(key, out);
}
export function flushTargetDrafts(bucket?: string): void {
  if (bucket !== undefined) {
    if (!draftTimers.has(bucket)) return;
    cancelDraftTimer(bucket);
    commitPersistedMap(bucket, memStore.get(bucket) ?? {});
    return;
  }
  for (const key of Array.from(draftTimers.keys())) {
    cancelDraftTimer(key);
    commitPersistedMap(key, memStore.get(key) ?? {});
  }
}
export const loadTargetDraft = (bucket: string, scopeId: string): string => {
  const v = readPersistedMap(bucket)[scopeId];
  return typeof v === 'string' ? v : '';
};
export function saveTargetDraft(
  bucket: string,
  scopeId: string,
  text: string,
  opts?: { readonly immediate?: boolean },
): void {
  if (BAD_KEYS.has(scopeId)) return;
  const map = readPersistedMap(bucket);
  const hadKey = Object.hasOwn(map, scopeId);
  const prev = map[scopeId];
  const immediate = Boolean(opts?.immediate) || !text;
  if (!text && !hadKey && !draftTimers.has(bucket)) return;
  if (text && prev === text && !immediate) return;
  delete map[scopeId];
  if (text) map[scopeId] = text;
  if (immediate || !persistHost.persist) {
    writePersistedMap(bucket, map);
    return;
  }
  const out = prunePersistedMap(map);
  memStore.set(bucket, out);
  cancelDraftTimer(bucket);
  bindPagehideFlush();
  draftTimers.set(
    bucket,
    setTimeout(() => {
      draftTimers.delete(bucket);
      commitPersistedMap(bucket, memStore.get(bucket) ?? {});
    }, DRAFT_DEBOUNCE_MS),
  );
}
export function recordOmniboxFrecency(itemId: string, atMs = persistHost.now()): void {
  if (!itemId || BAD_KEYS.has(itemId)) return;
  const map = readPersistedMap(FRECENCY_KEY), cur = map[itemId] as { readonly c?: number } | undefined;
  delete map[itemId];
  map[itemId] = { c: typeof cur?.c === 'number' && Number.isFinite(cur.c) ? Math.min(32, cur.c + 1) : 1, t: atMs };
  writePersistedMap(FRECENCY_KEY, map);
}
function scoreFrecencyEntry(
  cur: unknown,
  nowMs: number,
): number {
  const rec = cur as { readonly c?: number; readonly t?: number } | undefined;
  return rec && typeof rec.c === 'number' && typeof rec.t === 'number'
    ? Math.min(320, (rec.c * 45) / (1 + Math.max(0, (nowMs - rec.t) / 3_600_000) / 24))
    : 0;
}
export function snapshotOmniboxFrecency(nowMs = persistHost.now()): (itemId: string) => number {
  const map = readPersistedMap(FRECENCY_KEY);
  return (itemId: string): number => scoreFrecencyEntry(map[itemId], nowMs);
}
export function getOmniboxFrecency(itemId: string, nowMs = persistHost.now()): number {
  return scoreFrecencyEntry(readPersistedMap(FRECENCY_KEY)[itemId], nowMs);
}
export const clearOmniboxPersistence = (): void => {
  for (const k of Array.from(draftTimers.keys())) cancelDraftTimer(k);
  for (const k of [DRAFTS_KEY, FRECENCY_KEY, 'imp.composer.drafts.v2']) writePersistedMap(k, {});
};

/** Simple version-memoized cache so Store indexing never recomputes on omnibox keystrokes. */
export function createOmniboxVersionedCache<T>(
  build: () => readonly T[],
  getVersion: () => number | string,
): () => readonly T[] {
  let lastVersion: number | string | null = null;
  let cached: readonly T[] = [];
  return () => {
    const cur = getVersion();
    if (lastVersion === cur) return cached;
    lastVersion = cur;
    cached = build();
    return cached;
  };
}

export function makeEl<K extends keyof HTMLElementTagNameMap>(
  doc: Document,
  tag: K,
  cls: string,
  part?: string,
  text?: string,
): HTMLElementTagNameMap[K] {
  const n = doc.createElement(tag);
  if (cls) n.className = cls;
  if (part) n.dataset['part'] = part;
  if (text !== undefined) n.textContent = text;
  return n;
}

export const makeIcon = (doc: Document, name: string, size: 'sm' | 'md' = 'sm'): HTMLElement =>
  Object.assign(doc.createElement('imp-icon'), { name, size });

export const emitImp = (t: EventTarget, type: string, detail?: unknown, cancelable = false): boolean =>
  t.dispatchEvent(new CustomEvent(type, { bubbles: true, composed: true, cancelable, detail }));

export const showPopoverSafe = (el: HTMLElement | null): void => {
  try {
    if (el && !el.matches(':popover-open')) el.showPopover();
  } catch { /* noop */ }
};

export const hidePopoverSafe = (el: HTMLElement | null): void => {
  try {
    if (el?.matches(':popover-open')) el.hidePopover();
  } catch { /* noop */ }
};

export function upgradeProps(el: object, names: readonly string[]): void {
  const r = el as Record<string, unknown>;
  for (const k of names) {
    if (Object.hasOwn(r, k)) {
      const v = r[k];
      delete r[k];
      r[k] = v;
    }
  }
}

export function setComboboxAria(ta: HTMLElement, listId: string): void {
  for (const [k, v] of [
    ['role', 'combobox'],
    ['aria-autocomplete', 'list'],
    ['aria-haspopup', 'listbox'],
    ['aria-expanded', 'false'],
    ['aria-controls', listId],
    ['aria-multiline', 'true'],
  ] as const) {
    ta.setAttribute(k, v);
  }
}

export function syncAutoGrow(ta: HTMLTextAreaElement, maxPx: number): void {
  ta.style.blockSize = '0px';
  const sc = ta.scrollHeight;
  const cap = maxPx > 0 ? maxPx : 168;
  if (sc > 0) ta.style.blockSize = `${Math.min(sc, cap)}px`;
  else ta.style.removeProperty('block-size');
  ta.style.overflowY = sc > cap ? 'auto' : 'hidden';
}

/** Media query matching coarse-pointer and mobile/compact touch keyboards where bare Enter inserts a newline. */
export const ENTER_NEWLINE_MEDIA =
  '(pointer: coarse), (hover: none) and (any-pointer: coarse), (max-width: 767.98px) and (any-pointer: coarse)';

export type EnterKeyAction = 'none' | 'newline' | 'submit';
export type ImeKeyEventLike = Pick<KeyboardEvent, 'key' | 'isComposing' | 'keyCode'>;
export type EnterKeyEventLike = Pick<
  KeyboardEvent,
  'key' | 'shiftKey' | 'metaKey' | 'ctrlKey' | 'altKey' | 'isComposing' | 'keyCode'
>;
export interface MediaQueryViewLike {
  readonly innerWidth?: number;
  readonly matchMedia?: (query: string) => {
    readonly matches: boolean;
    readonly addEventListener?: (type: 'change', listener: () => void, options?: AddEventListenerOptions) => void;
  };
}

/** Media query matching compact (<= 768px) or coarse-pointer viewports where auto-focus would pop a soft keyboard. */
export const SUPPRESS_AUTO_FOCUS_MEDIA = `${ENTER_NEWLINE_MEDIA}, (max-width: 768px)`;

/** Media query matching mobile phone (<= 768px) coarse-pointer viewports where send dismisses the soft keyboard. */
export const DISMISS_KEYBOARD_ON_SEND_MEDIA =
  '(max-width: 768px) and (pointer: coarse), (max-width: 768px) and (any-pointer: coarse)';

/** Returns true on compact (<= 768px) or coarse-pointer viewports where navigation must not auto-focus composers. */
export function shouldSuppressAutoFocus(view?: MediaQueryViewLike | null): boolean {
  if (!view) return false;
  if (typeof view.matchMedia === 'function' && view.matchMedia(SUPPRESS_AUTO_FOCUS_MEDIA).matches) return true;
  return typeof view.innerWidth === 'number' && view.innerWidth > 0 && view.innerWidth <= 768;
}

/** Returns true on mobile phone (<= 768px coarse-pointer) viewports where a successful send should dismiss the soft keyboard. */
export function shouldDismissKeyboardOnSend(view?: MediaQueryViewLike | null): boolean {
  if (!view || typeof view.matchMedia !== 'function') return false;
  if (typeof view.innerWidth === 'number' && view.innerWidth > 768) return false;
  return Boolean(view.matchMedia(DISMISS_KEYBOARD_ON_SEND_MEDIA).matches);
}

export const isImeComposing = (ev: ImeKeyEventLike, active = false): boolean =>
  active || ev.isComposing || ev.keyCode === 229 || ev.key === 'Process' || ev.key === 'Dead';

/** Returns true when bare Enter should insert a newline instead of submitting (mobile / coarse-pointer keyboards). */
export function prefersEnterNewline(view?: MediaQueryViewLike | null): boolean {
  return typeof view?.matchMedia === 'function' ? Boolean(view.matchMedia(ENTER_NEWLINE_MEDIA).matches) : false;
}

/** Subscribes to dynamic pointer/hover/viewport changes affecting {@link prefersEnterNewline}. */
export function watchEnterNewline(
  view: MediaQueryViewLike | null | undefined,
  onChange: () => void,
  signal: AbortSignal,
): void {
  if (typeof view?.matchMedia !== 'function') return;
  view.matchMedia(ENTER_NEWLINE_MEDIA).addEventListener?.('change', onChange, { signal });
}

/** Resolves an Enter keydown after any active completion-popup selection check. */
export function resolveEnterKeyAction(
  ev: EnterKeyEventLike,
  opts: { readonly enterNewline: boolean; readonly composing?: boolean },
): EnterKeyAction {
  if (isImeComposing(ev, opts.composing) || ev.key !== 'Enter' || ev.altKey) return 'none';
  const hasMeta = Boolean(ev.metaKey), hasCtrl = Boolean(ev.ctrlKey);
  if (hasMeta || hasCtrl) return hasMeta !== hasCtrl && !ev.shiftKey ? 'submit' : 'none';
  return ev.shiftKey || opts.enterNewline ? 'newline' : 'submit';
}

/** Resolves `enterkeyhint` so soft keyboards show a return key whenever bare Enter inserts a newline. */
export function resolveEnterKeyHint(opts: {
  readonly enterNewline: boolean;
  readonly popupAction?: boolean;
  readonly search?: boolean;
}): 'enter' | 'send' | 'go' | 'search' {
  return opts.popupAction ? 'go' : opts.search ? 'search' : opts.enterNewline ? 'enter' : 'send';
}

/** Keeps the active caret visible inside an overflowing contenteditable input without scrolling ancestors. */
export function scrollSelectionIntoView(inp: HTMLElement | null): void {
  if (!inp || inp.scrollHeight <= inp.clientHeight) return;
  const sel = inp.ownerDocument?.defaultView?.getSelection?.();
  if (!sel || !sel.rangeCount || !sel.anchorNode || !inp.contains(sel.anchorNode)) return;
  const rect = sel.getRangeAt(0).getClientRects?.()[0];
  const el = sel.anchorNode.nodeType === 1 ? (sel.anchorNode as HTMLElement) : sel.anchorNode.parentElement;
  const cr = rect && rect.height > 0 ? rect : el?.getBoundingClientRect?.();
  const ir = inp.getBoundingClientRect?.();
  if (!cr || !ir) return;
  if (cr.bottom > ir.bottom) inp.scrollTop += cr.bottom - ir.bottom;
  else if (cr.top < ir.top) inp.scrollTop -= ir.top - cr.top;
}

export function syncTargetPill(
  pill: HTMLElement | null,
  txt: HTMLElement | null,
  clr: HTMLButtonElement | null,
  t: { readonly label: string; readonly clearable?: boolean } | null,
): void {
  if (!pill || !txt || !clr) return;
  pill.hidden = !t;
  if (t) {
    txt.textContent = t.label;
    clr.hidden = t.clearable === false;
    clr.setAttribute('aria-label', `Clear ${t.label}`);
  }
}

const PLACEHOLDER_SEP_RE = /( \u00b7 |\u00b7)/;

/** Patches the non-interactive omnibox placeholder overlay in place, isolating middle-dot separators. */
export function syncOmniboxPlaceholder(el: HTMLElement, text: string): void {
  const doc = el.ownerDocument;
  const parts = text ? text.split(PLACEHOLDER_SEP_RE).filter(Boolean) : [];
  for (let i = 0; i < parts.length; i++) {
    const part = parts[i]!;
    const isSep = part === ' \u00b7 ' || part === '\u00b7';
    const cur = el.childNodes[i];
    if (isSep) {
      if (cur && cur.nodeType === 1) {
        const sep = cur as HTMLElement;
        if (sep.textContent !== part) sep.textContent = part;
        sep.toggleAttribute('data-spaced', part.length === 3);
      } else {
        const sep = makeEl(doc, 'span', 'imp-omnibox-placeholder-sep', 'placeholder-sep', part);
        if (part.length === 3) sep.setAttribute('data-spaced', '');
        if (cur) el.replaceChild(sep, cur); else el.appendChild(sep);
      }
    } else if (cur && cur.nodeType === 3) {
      if ((cur as Text).data !== part) (cur as Text).data = part;
    } else {
      const tn = doc.createTextNode(part);
      if (cur) el.replaceChild(tn, cur); else el.appendChild(tn);
    }
  }
  while (el.childNodes.length > parts.length) el.lastChild?.remove();
}

/** Creates an `aria-hidden` sibling placeholder overlay synced with `inp.placeholder`. */
export function attachOmniboxPlaceholder(inp: HTMLElement & { placeholder: string }): HTMLSpanElement {
  const ph = makeEl(inp.ownerDocument, 'span', 'imp-omnibox-placeholder', 'placeholder');
  ph.setAttribute('aria-hidden', 'true');
  let last = inp.placeholder;
  const desc = Object.getOwnPropertyDescriptor(inp, 'placeholder');
  if (desc?.configurable && desc.get && desc.set) {
    const set = desc.set;
    Object.defineProperty(inp, 'placeholder', {
      configurable: true,
      get: desc.get,
      set(v: string) {
        const next = String(v ?? '');
        set.call(this, next);
        if (next !== last) { last = next; syncOmniboxPlaceholder(ph, next); }
      },
    });
  }
  syncOmniboxPlaceholder(ph, last);
  return ph;
}

export function renderOmniboxLabelSpans(doc: Document, label: string, spans: readonly OmniboxMatchSpan[]): HTMLElement {
  const el = makeEl(doc, 'span', 'imp-omnibox-option-label');
  for (const seg of splitOmniboxLabelSpans(label, spans)) {
    el.appendChild(seg.hit ? makeEl(doc, 'mark', 'imp-omnibox-mark', undefined, seg.text) : doc.createTextNode(seg.text));
  }
  return el;
}

export function syncOmniboxFilterChips(
  flt: HTMLElement | null,
  providers: readonly { readonly triggers?: readonly OmniboxTrigger[]; readonly triggerLabels?: Partial<Readonly<Record<OmniboxTrigger, string>>> }[],
): void {
  if (!flt) return;
  const activeTrigs = new Set<OmniboxTrigger>(['?', '/']);
  const labels = new Map<OmniboxTrigger, string>();
  for (const p of providers) {
    for (const t of p.triggers ?? ['?', '/']) activeTrigs.add(t);
    if (p.triggerLabels) {
      for (const [k, v] of Object.entries(p.triggerLabels)) {
        if (v) labels.set(k as OmniboxTrigger, v);
      }
    }
  }
  for (const fp of OMNIBOX_FILTER_PILLS) {
    const btn = flt.querySelector<HTMLButtonElement>(`[data-trig="${CSS.escape(fp.trig)}"]`);
    if (!btn) continue;
    btn.hidden = !activeTrigs.has(fp.trig);
    btn.textContent = labels.get(fp.trig) ?? fp.label;
  }
}

export function buildOmniboxFilterBar(doc: Document): HTMLDivElement {
  const flt = makeEl(doc, 'div', 'imp-omnibox-filters', 'filters');
  flt.hidden = true;
  for (const fp of OMNIBOX_FILTER_PILLS) {
    const b = Object.assign(makeEl(doc, 'button', 'imp-omnibox-filter-chip', undefined, fp.label), { type: 'button' as const });
    b.dataset['trig'] = fp.trig;
    flt.appendChild(b);
  }
  return flt;
}

const rowRenderSigs = new WeakMap<HTMLDivElement, string>();

export function renderOmniboxOptionRow(
  doc: Document,
  row: HTMLDivElement,
  opt: {
    readonly uid: number;
    readonly index: number;
    readonly active: boolean;
    readonly item: { readonly id: string; readonly label: string; readonly description?: string; readonly category?: string; readonly icon?: string; readonly badge?: string; readonly disabled?: boolean; readonly tagToken?: string; readonly tagActive?: boolean };
    readonly spans: readonly OmniboxMatchSpan[];
    readonly groupStart?: boolean;
    readonly groupLabel?: string;
    readonly chord?: string;
    readonly isOneWay: boolean;
    readonly page?: boolean;
  },
): void {
  const { item: it, index, active, groupLabel } = opt;
  const desc = it.description ?? it.category;
  const badgeTxt = it.badge ?? (groupLabel ? '' : it.category);
  Object.assign(row, { id: `imp-omnibox-opt-${opt.uid}-${index}` });
  row.dataset['index'] = String(index);
  row.dataset['itemId'] = it.id;
  row.toggleAttribute('data-page-item', Boolean(opt.page));
  row.toggleAttribute('data-tag-option', Boolean(it.tagToken));
  row.toggleAttribute('data-tag-active', Boolean(it.tagActive));
  if (it.tagToken) row.dataset['tag'] = it.tagToken;
  else delete row.dataset['tag'];
  row.toggleAttribute('data-group-start', Boolean(opt.groupStart));
  if (groupLabel) row.dataset['group'] = groupLabel;
  else delete row.dataset['group'];
  row.setAttribute('aria-selected', String(active));
  row.toggleAttribute('data-active', active);
  if (it.disabled) row.setAttribute('aria-disabled', 'true');
  else row.removeAttribute('aria-disabled');
  const sig = [
    it.label, desc ?? '', badgeTxt ?? '', it.icon ?? '', opt.chord ?? '', opt.isOneWay ? '1' : '0',
    opt.spans.map((s) => `${s.start}:${s.end}`).join(','),
  ].join('\0');
  if (rowRenderSigs.get(row) === sig) return;
  rowRenderSigs.set(row, sig);
  const kids: Node[] = [];
  const main = makeEl(doc, 'span', 'imp-omnibox-option-main');
  const trail = makeEl(doc, 'span', 'imp-omnibox-option-trail');
  if (it.icon) {
    const ic = makeIcon(doc, it.icon);
    ic.classList.add('imp-omnibox-option-icon');
    kids.push(ic);
  } else {
    kids.push(makeEl(doc, 'span', 'imp-omnibox-option-icon-spacer'));
  }
  main.appendChild(renderOmniboxLabelSpans(doc, it.label, opt.spans));
  if (desc) main.appendChild(makeEl(doc, 'span', 'imp-omnibox-option-desc', undefined, desc));
  kids.push(main);
  if (badgeTxt) trail.appendChild(makeEl(doc, 'span', 'imp-omnibox-cat', undefined, badgeTxt));
  if (opt.isOneWay) {
    const b = Object.assign(doc.createElement('imp-badge'), { tone: 'warn', variant: 'soft', size: 'sm' });
    b.dataset['part'] = 'one-way';
    b.append(makeIcon(doc, 'alert-triangle'), doc.createTextNode('Confirm'));
    trail.appendChild(b);
  }
  if (opt.chord) {
    const k = Object.assign(doc.createElement('imp-kbd'), { chord: opt.chord });
    k.dataset['part'] = 'chord';
    trail.appendChild(k);
  }
  if (trail.childNodes.length) kids.push(trail);
  row.replaceChildren(...kids);
}

export function syncOmniboxActiveFilterBar(
  flt: HTMLElement | null,
  start: number,
  curTrig: string,
  hasSpace: boolean,
  hide = false,
): void {
  if (!flt) return;
  const show = !hide && start === 0 && (curTrig === '?' || curTrig === '>' || curTrig === '#' || curTrig === '/' || (curTrig === '@' && !hasSpace));
  flt.hidden = !show;
  if (show) {
    for (const b of flt.querySelectorAll<HTMLButtonElement>('[data-trig]')) {
      b.toggleAttribute('data-active', (b.dataset['trig'] ?? '') === curTrig);
    }
  }
}

export function syncOmniboxGroupHeader(
  doc: Document,
  list: HTMLElement,
  hdrs: Map<string, HTMLDivElement>,
  keepHdrs: Set<string>,
  cur: ChildNode,
  index: number,
  label: string,
): ChildNode {
  const hk = `hdr:${index}:${label}`;
  keepHdrs.add(hk);
  let hdr = hdrs.get(hk);
  if (!hdr) {
    hdr = makeEl(doc, 'div', 'imp-omnibox-group-hdr', 'group-header', label);
    hdr.setAttribute('role', 'presentation');
    hdrs.set(hk, hdr);
  } else if (hdr.textContent !== label) {
    hdr.textContent = label;
  }
  hdr.toggleAttribute('data-first', index === 0);
  if (cur.nextSibling !== hdr) list.insertBefore(hdr, cur.nextSibling);
  return hdr;
}

export const OMNIBOX_SEND_ICON = 'arrow-up' as const;
export const OMNIBOX_CANCEL_ICON = 'x' as const;

/** Minimal button element shared by `<button>` and `<imp-button>` send controls. */
export interface SendActionButtonLike extends HTMLElement {
  disabled: boolean;
}

/** Syncs the canonical omnibox send icon (`arrow-up`), disabled flag, and `data-ready` state. */
export function syncSendActionButton(btn: SendActionButtonLike | null, disabled: boolean): void {
  if (!btn) return;
  const ic = btn.querySelector('imp-icon') as (HTMLElement & { name?: string }) | null;
  if (ic && ic.name !== OMNIBOX_SEND_ICON) ic.name = OMNIBOX_SEND_ICON;
  btn.disabled = disabled;
  btn.toggleAttribute('data-ready', !disabled);
}

export function syncOmniboxActionButton(
  btn: HTMLButtonElement | null,
  search: boolean,
  hasValue: boolean,
  off: boolean,
): void {
  if (!btn) return;
  const wantLabel = search ? (hasValue ? 'Clear search' : 'Close search') : 'Send';
  if (btn.getAttribute('aria-label') !== wantLabel) btn.setAttribute('aria-label', wantLabel);
  if (search) {
    const ic = btn.querySelector('imp-icon') as (HTMLElement & { name?: string }) | null;
    if (ic && ic.name !== OMNIBOX_CANCEL_ICON) ic.name = OMNIBOX_CANCEL_ICON;
    if (btn.title !== wantLabel) btn.title = wantLabel;
    btn.disabled = false;
    btn.removeAttribute('data-ready');
  } else {
    if (btn.hasAttribute('title')) btn.removeAttribute('title');
    syncSendActionButton(btn, off);
  }
}

/** Prevents primary pointer/mouse/touch presses on an active or disabled send button from blurring a focused composer input. */
export function attachSendFocusGuard(
  btn: HTMLElement,
  getInput: () => HTMLElement | null,
  signal: AbortSignal,
  enabled?: () => boolean,
): () => boolean {
  let armedUntil = 0;
  let disTouch: { id: number; x: number; y: number; hit: boolean } | null = null;
  const now = (): number => (typeof performance !== 'undefined' ? performance.now() : Date.now());
  const isDisabled = (): boolean =>
    Boolean((btn as HTMLButtonElement).disabled)
    || btn.hasAttribute('disabled')
    || btn.getAttribute('aria-disabled') === 'true'
    || (btn.getAttribute('aria-busy') === 'true' && (!enabled || enabled()));
  const isInputFocused = (): boolean => {
    const inp = getInput();
    const ae = inp?.ownerDocument?.activeElement;
    return Boolean(inp && ae && (ae === inp || inp.contains(ae)));
  };
  const isPrimary = (ev: Event): boolean => {
    const b = (ev as MouseEvent).button;
    return typeof b !== 'number' || b <= 0;
  };
  const parent = btn.parentElement;
  const hitDisabledBtn = (ev: Event, pt?: { readonly clientX: number; readonly clientY: number }): boolean => {
    const t = ev.target;
    if (t === btn || (t != null && typeof (t as Node).nodeType === 'number' && btn.contains(t as Node))) return true;
    if (parent && t !== parent) return false;
    if (typeof btn.getBoundingClientRect !== 'function') return false;
    const r = btn.getBoundingClientRect();
    if (r.width <= 0 || r.height <= 0) return false;
    const x = pt ? pt.clientX : (ev as MouseEvent).clientX;
    const y = pt ? pt.clientY : (ev as MouseEvent).clientY;
    return typeof x === 'number' && typeof y === 'number' && x >= r.left && x <= r.right && y >= r.top && y <= r.bottom;
  };
  const onDown = (ev: Event): void => {
    if (!isPrimary(ev)) {
      armedUntil = 0;
      return;
    }
    if (isDisabled()) {
      armedUntil = 0;
      if (isInputFocused() && ev.cancelable) ev.preventDefault();
      return;
    }
    if (enabled && !enabled()) {
      armedUntil = 0;
      return;
    }
    if (isInputFocused()) {
      if (ev.cancelable) ev.preventDefault();
      armedUntil = now() + 5000;
    } else if (ev.type !== 'mousedown' || now() > armedUntil) {
      armedUntil = 0;
    }
  };
  const onParentDown = (ev: Event): void => {
    if (!isDisabled() || !isPrimary(ev) || !hitDisabledBtn(ev)) return;
    armedUntil = 0;
    if (isInputFocused() && ev.cancelable) ev.preventDefault();
  };
  const onTouchStart = (ev: Event): void => {
    disTouch = null;
    if (!isDisabled() || !isInputFocused()) return;
    const te = ev as TouchEvent;
    if (te.touches && te.touches.length > 1) return;
    const pt = te.changedTouches?.[0] ?? te.touches?.[0];
    if (pt) disTouch = { id: pt.identifier, x: pt.clientX, y: pt.clientY, hit: hitDisabledBtn(ev, pt) };
  };
  const onTouchEnd = (ev: Event): void => {
    const dt = disTouch;
    disTouch = null;
    if (!isDisabled() || !isInputFocused()) return;
    const list = (ev as TouchEvent).changedTouches;
    let pt: Touch | undefined;
    if (list) {
      for (let i = 0; i < list.length; i++) {
        if (!dt || list[i]!.identifier === dt.id) { pt = list[i]; break; }
      }
    }
    const ok = dt
      ? dt.hit && Boolean(pt && Math.hypot(pt.clientX - dt.x, pt.clientY - dt.y) <= 10)
      : Boolean(pt && hitDisabledBtn(ev, pt));
    if (ok) {
      armedUntil = 0;
      if (ev.cancelable) ev.preventDefault();
    }
  };
  btn.addEventListener('pointerdown', onDown, { signal });
  btn.addEventListener('mousedown', onDown, { signal });
  btn.addEventListener('pointerup', () => { if (armedUntil > 0) armedUntil = now() + 600; }, { passive: true, signal });
  btn.addEventListener('pointercancel', () => { armedUntil = 0; }, { passive: true, signal });
  btn.addEventListener('click', () => { if (armedUntil > 0) queueMicrotask(() => { armedUntil = 0; }); }, { capture: true, passive: true, signal });
  const touchHost: EventTarget = parent ?? btn;
  if (parent) {
    parent.addEventListener('pointerdown', onParentDown, { capture: true, signal });
    parent.addEventListener('mousedown', onParentDown, { capture: true, signal });
  }
  touchHost.addEventListener('touchstart', onTouchStart, { capture: true, passive: true, signal });
  touchHost.addEventListener('touchend', onTouchEnd, { capture: true, signal });
  touchHost.addEventListener('touchcancel', () => { disTouch = null; }, { capture: true, passive: true, signal });
  return () => {
    const ok = armedUntil > 0 && now() <= armedUntil;
    armedUntil = 0;
    return ok;
  };
}

/** Keeps focus and a collapsed end caret inside a composer input after submit without stealing from other controls. */
export function retainComposerFocus(
  inp: (HTMLElement & { readonly value: string; readonly disabled?: boolean; setSelectionRange(start: number, end: number): void }) | null,
  sendBtn?: HTMLElement | null,
): void {
  const doc = inp?.ownerDocument;
  if (!inp || !doc || !inp.isConnected || inp.disabled) return;
  const ae = doc.activeElement;
  if (ae !== inp) {
    if (ae && ae !== doc.body && ae !== doc.documentElement && ae !== sendBtn) return;
    inp.focus({ preventScroll: true });
  }
  if (doc.activeElement === inp) {
    const end = inp.value.length;
    inp.setSelectionRange(end, end);
  }
}

/** Blurs an active composer input or its send button so mobile soft keyboards dismiss cleanly without leaving focus rings. */
export function dismissComposerFocus(
  inp: HTMLElement | null,
  sendBtn?: HTMLElement | null,
): void {
  const doc = inp?.ownerDocument ?? sendBtn?.ownerDocument;
  const ae = doc?.activeElement as HTMLElement | null | undefined;
  if (!ae || typeof ae.blur !== 'function') return;
  if ((inp && (ae === inp || inp.contains(ae))) || (sendBtn && (ae === sendBtn || sendBtn.contains(ae)))) {
    ae.blur();
    if (inp && doc?.activeElement === inp && typeof inp.blur === 'function') inp.blur();
  }
}

/** Settles composer focus after a successful send: blurs on mobile coarse viewports to dismiss the soft keyboard, retains focus/caret on desktop. */
export function settleComposerFocusAfterSend(
  inp: (HTMLElement & { readonly value: string; readonly disabled?: boolean; setSelectionRange(start: number, end: number): void }) | null,
  sendBtn?: HTMLElement | null,
  wasFocused = false,
): void {
  const view = (inp?.ownerDocument ?? sendBtn?.ownerDocument)?.defaultView;
  if (shouldDismissKeyboardOnSend(view)) dismissComposerFocus(inp, sendBtn);
  else if (wasFocused) retainComposerFocus(inp, sendBtn);
}

/** Editable text control accepted by a {@link DictationTarget} (`<input>`, `<textarea>`, or omnibox input). */
export interface DictationInputElement extends HTMLElement {
  value: string;
  readonly selectionStart: number | null;
  readonly selectionEnd: number | null;
  setSelectionRange(start: number, end: number): void;
}

/** Domain-free composer surface that an optional dictation provider may enhance (no cross-plugin imports). */
export interface DictationTarget {
  readonly root: HTMLElement;
  readonly insertBefore: HTMLElement;
  readonly statusContainer?: HTMLElement | null;
  readonly inputs: readonly DictationInputElement[];
  /** Set `false` when the host owns `Escape` ordering and invokes `cancelActive()` itself. */
  readonly handleEscape?: boolean;
  readonly onActiveChange?: (active: boolean) => void;
}

/** Binding returned when an observer attaches dictation controls to a {@link DictationTarget}. */
export interface DictationTargetBinding {
  cancelActive(): boolean;
  destroy(): void;
}

export type DictationTargetObserver = (target: DictationTarget) => DictationTargetBinding | null;

/** Handle returned by {@link registerDictationTarget} to cancel active dictation or unregister. */
export interface DictationTargetRegistration {
  cancelActive(): boolean;
  dispose(): void;
}

interface DictationRegistry {
  readonly targets: Set<DictationTarget>;
  readonly observers: Set<DictationTargetObserver>;
  readonly bindings: Map<DictationTarget, Map<DictationTargetObserver, DictationTargetBinding>>;
}

const dictationRegistries = new WeakMap<Document, DictationRegistry>();

function getDictationRegistry(doc: Document): DictationRegistry {
  let reg = dictationRegistries.get(doc);
  if (!reg) {
    reg = { targets: new Set(), observers: new Set(), bindings: new Map() };
    dictationRegistries.set(doc, reg);
  }
  return reg;
}

function bindDictationTarget(
  reg: DictationRegistry,
  target: DictationTarget,
  obs: DictationTargetObserver,
): void {
  if (!reg.targets.has(target) || !reg.observers.has(obs)) return;
  let byObs = reg.bindings.get(target);
  if (byObs?.has(obs)) return;
  const binding = obs(target);
  if (!binding) return;
  if (!reg.targets.has(target) || !reg.observers.has(obs)) {
    binding.destroy();
    return;
  }
  if (!byObs) {
    byObs = new Map();
    reg.bindings.set(target, byObs);
  }
  byObs.set(obs, binding);
}

/** Registers a mounted {@link DictationTarget} on `doc` until disposed or `signal` aborts. */
export function registerDictationTarget(
  doc: Document,
  target: DictationTarget,
  signal?: AbortSignal,
): DictationTargetRegistration {
  if (signal?.aborted) return { cancelActive: () => false, dispose: () => {} };
  const reg = getDictationRegistry(doc);
  reg.targets.add(target);
  const dispose = (): void => {
    if (!reg.targets.delete(target)) return;
    const byObs = reg.bindings.get(target);
    if (!byObs) return;
    reg.bindings.delete(target);
    for (const b of Array.from(byObs.values())) b.destroy();
  };
  signal?.addEventListener('abort', dispose, { once: true });
  for (const obs of Array.from(reg.observers)) bindDictationTarget(reg, target, obs);
  return {
    cancelActive: () => {
      const byObs = reg.bindings.get(target);
      if (!byObs) return false;
      let cancelled = false;
      for (const b of Array.from(byObs.values())) {
        if (b.cancelActive()) cancelled = true;
      }
      return cancelled;
    },
    dispose,
  };
}

/** Observes current and future {@link DictationTarget}s on `doc` until disposed or `signal` aborts. */
export function observeDictationTargets(
  doc: Document,
  observer: DictationTargetObserver,
  signal?: AbortSignal,
): () => void {
  if (signal?.aborted) return () => {};
  const reg = getDictationRegistry(doc);
  reg.observers.add(observer);
  const dispose = (): void => {
    if (!reg.observers.delete(observer)) return;
    for (const [target, byObs] of Array.from(reg.bindings.entries())) {
      const b = byObs.get(observer);
      if (!b) continue;
      byObs.delete(observer);
      if (byObs.size === 0) reg.bindings.delete(target);
      b.destroy();
    }
  };
  signal?.addEventListener('abort', dispose, { once: true });
  for (const target of Array.from(reg.targets)) bindDictationTarget(reg, target, observer);
  return dispose;
}
