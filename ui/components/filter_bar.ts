import {createButton} from './button';
import {createIcon} from './icon';
import {
  isFeedbackInteractionTarget,
  isFeedbackOverlayActive,
} from './popup';
import {createChip} from './tabs';

/** Supported facet comparison operators in `<imp-filter-bar>` queries. */
export type FilterOp = ':' | '=' | '!=' | '=~' | '!~' | '>' | '<' | '>=' | '<=';

/** Recursive boolean AST produced by `parseFilterQuery`. */
export type FilterAst =
  | {kind: 'and' | 'or'; children: FilterAst[]}
  | {kind: 'not'; child: FilterAst}
  | {kind: 'term'; value: string; quoted?: boolean}
  | {kind: 'facet'; key: string; op: FilterOp; value: string; quoted?: boolean};

/** Value option displayed in `<imp-filter-bar>` autocomplete for a facet key. */
export type FilterFacetValueOption =
  | string
  | {
      value: string;
      label?: string;
      description?: string;
    };

/** Declarative `key:value` facet definition supplied by a consumer widget. */
export interface FilterFacetDef {
  key: string;
  label?: string;
  aliases?: readonly string[];
  description?: string;
  defaultOp?: FilterOp;
  values?: readonly FilterFacetValueOption[];
}

/** Single autocomplete suggestion item for `<imp-filter-bar>`. */
export interface FilterSuggestion {
  id: string;
  kind: 'facet-key' | 'facet-value' | 'operator' | 'group' | 'sort';
  insertText: string;
  label: string;
  description?: string;
  keepOpen?: boolean;
}

/** Result returned by `parseFilterQuery`. */
export interface FilterParseResult {
  ast: FilterAst | null;
  directiveGroup?: string;
  directiveSort?: string;
  errors: string[];
}

/** Generic item evaluation adapter for `evaluateFilterAst` / `evaluateFilterQuery`. */
export interface FilterEvalAdapter<T> {
  text: (item: T) => string;
  facet?: (item: T, key: string, op: FilterOp, value: string) => boolean;
  facets?: (
    item: T,
  ) => Record<
    string,
    string | number | boolean | readonly (string | number)[] | null | undefined
  >;
}

/** Quick toggle chip option for `<imp-filter-bar>`. */
export interface FilterChipOption {
  id: string;
  label: string;
}

/** Current state emitted by `<imp-filter-bar>`. */
export interface FilterBarState {
  query: string;
  ast: FilterAst | null;
  selectedChips: string[];
  sortId: string;
  groupId: string;
}

/** Configuration object for `createFilterBar` / `<imp-filter-bar>`. */
export interface FilterBarConfig {
  query?: string;
  placeholder?: string;
  chips?: readonly FilterChipOption[];
  selectedChips?: readonly string[];
  sortOptions?: readonly {id: string; label: string}[];
  sortId?: string;
  groupOptions?: readonly {id: string; label: string}[];
  groupId?: string;
  facets?: readonly FilterFacetDef[];
  enableOperators?: boolean;
  enableAutocomplete?: boolean;
  suggestions?: (
    raw: string,
    cursor: number,
    cfg: FilterBarConfig,
  ) => readonly FilterSuggestion[];
  resultCount?: number;
  onChange: (state: FilterBarState) => void;
  onReset?: () => void;
  className?: string;
}

interface FilterToken {
  kind: 'word' | 'lparen' | 'rparen' | 'and' | 'or' | 'not';
  raw: string;
  value: string;
  quoted: boolean;
  fullyQuoted?: boolean;
  negated: boolean;
  start: number;
  end: number;
}

const FILTER_OPS: readonly FilterOp[] = ['!=', '!~', '=~', '>=', '<=', '=', '>', '<', ':'];
let filterBarSeq = 0;

export function syncSelectValue(
  sel: HTMLSelectElement | null | undefined,
  val: string,
): void {
  if (!sel) return;
  sel.value = val;
  for (const o of Array.from(sel.options)) {
    const match = o.value === val;
    o.selected = match;
    o.defaultSelected = match;
    if (match) o.setAttribute('selected', 'selected');
    else o.removeAttribute('selected');
  }
}

function isWhitespaceChar(ch: string): boolean {
  return ch === ' ' || ch === '\t' || ch === '\n' || ch === '\r';
}

function readQuotedSegment(
  src: string,
  startIdx: number,
): {text: string; end: number; closed: boolean} {
  const quote = src[startIdx];
  let out = '';
  let i = startIdx + 1;
  while (i < src.length) {
    const ch = src[i];
    if (ch === '\\' && i + 1 < src.length) {
      out += src[i + 1];
      i += 2;
      continue;
    }
    if (ch === quote) {
      return {text: out, end: i + 1, closed: true};
    }
    out += ch;
    i += 1;
  }
  return {text: out, end: src.length, closed: false};
}

function tokenizeFilterQuery(raw: string): {tokens: FilterToken[]; errors: string[]} {
  const src = String(raw || '');
  const tokens: FilterToken[] = [];
  const errors: string[] = [];
  let i = 0;

  while (i < src.length) {
    if (isWhitespaceChar(src[i])) {
      i += 1;
      continue;
    }
    const ch = src[i];
    if (ch === '(') {
      tokens.push({
        kind: 'lparen',
        raw: '(',
        value: '(',
        quoted: false,
        negated: false,
        start: i,
        end: i + 1,
      });
      i += 1;
      continue;
    }
    if (ch === ')') {
      tokens.push({
        kind: 'rparen',
        raw: ')',
        value: ')',
        quoted: false,
        negated: false,
        start: i,
        end: i + 1,
      });
      i += 1;
      continue;
    }

    const start = i;
    let negated = false;
    while (i < src.length && (src[i] === '-' || src[i] === '!')) {
      if (i + 1 < src.length && !isWhitespaceChar(src[i + 1])) {
        negated = !negated;
        i += 1;
      } else {
        break;
      }
    }

    if (i < src.length && src[i] === '(') {
      if (negated) {
        tokens.push({
          kind: 'not',
          raw: src.slice(start, i),
          value: 'NOT',
          quoted: false,
          negated: false,
          start,
          end: i,
        });
      }
      continue;
    }

    if ((src[i] === '"' || src[i] === "'") && i < src.length) {
      const seg = readQuotedSegment(src, i);
      if (!seg.closed) errors.push('Unclosed quote in filter query');
      i = seg.end;
      tokens.push({
        kind: 'word',
        raw: src.slice(start, i),
        value: seg.text,
        quoted: true,
        fullyQuoted: true,
        negated,
        start,
        end: i,
      });
      continue;
    }

    let val = '';
    let quoted = false;
    let regexParenDepth = 0;
    while (i < src.length && !isWhitespaceChar(src[i])) {
      const c = src[i];
      if ((c === '(' || c === ')') && regexParenDepth === 0) {
        if (c === '(' && /(?:=~|!~|:\~|:\!\~)/.test(val)) {
          regexParenDepth = 1;
          val += c;
          i += 1;
          continue;
        }
        break;
      }
      if (regexParenDepth > 0) {
        if (c === '(') regexParenDepth += 1;
        else if (c === ')') regexParenDepth -= 1;
      }
      if (c === '"' || c === "'") {
        const seg = readQuotedSegment(src, i);
        if (!seg.closed) errors.push('Unclosed quote in filter query');
        val += seg.text;
        quoted = true;
        i = seg.end;
      } else {
        val += c;
        i += 1;
      }
    }

    if (!negated && !quoted) {
      const upper = val.toUpperCase();
      if (upper === 'AND' || val === '&&') {
        tokens.push({
          kind: 'and',
          raw: val,
          value: upper,
          quoted: false,
          negated: false,
          start,
          end: i,
        });
        continue;
      }
      if (upper === 'OR' || val === '||') {
        tokens.push({
          kind: 'or',
          raw: val,
          value: upper,
          quoted: false,
          negated: false,
          start,
          end: i,
        });
        continue;
      }
      if (upper === 'NOT') {
        tokens.push({
          kind: 'not',
          raw: val,
          value: upper,
          quoted: false,
          negated: false,
          start,
          end: i,
        });
        continue;
      }
    }

    tokens.push({
      kind: 'word',
      raw: src.slice(start, i),
      value: val,
      quoted,
      negated,
      start,
      end: i,
    });
  }

  return {tokens, errors};
}

function resolveFacetKey(
  rawKey: string,
  facets?: readonly FilterFacetDef[],
): string {
  const clean = rawKey.trim().toLowerCase();
  if (!facets?.length) return clean;
  for (const f of facets) {
    if (f.key.toLowerCase() === clean) return f.key;
    if (f.aliases?.some((a) => a.toLowerCase() === clean)) return f.key;
  }
  return clean;
}

function hasExplicitFacet(key: string, facets?: readonly FilterFacetDef[]): boolean {
  if (!facets?.length) return false;
  const clean = key.toLowerCase();
  return facets.some(
    (f) => f.key.toLowerCase() === clean || f.aliases?.some((a) => a.toLowerCase() === clean),
  );
}

function splitFacetWord(
  word: string,
  facets?: readonly FilterFacetDef[],
): {key: string; op: FilterOp; value: string} | null {
  let bestIdx = -1;
  let bestOp: FilterOp | null = null;
  for (const op of FILTER_OPS) {
    const idx = word.indexOf(op);
    if (
      idx > 0 &&
      (bestIdx < 0 || idx < bestIdx || (idx === bestIdx && op.length > (bestOp?.length || 0)))
    ) {
      bestIdx = idx;
      bestOp = op;
    }
  }
  if (bestIdx <= 0 || !bestOp) return null;
  const rawKey = word.slice(0, bestIdx).trim();
  if (!/^[a-zA-Z0-9_.-]+$/.test(rawKey)) return null;
  let value = word.slice(bestIdx + bestOp.length);
  let op: FilterOp = bestOp;
  if (op === ':') {
    for (const subOp of ['!=', '!~', '=~', '>=', '<=', '=', '>', '<'] as const) {
      if (value.startsWith(subOp)) {
        op = subOp;
        value = value.slice(subOp.length);
        break;
      }
    }
    if (op === ':' && value.startsWith('~')) {
      op = '=~';
      value = value.slice(1);
    }
  }
  return {
    key: resolveFacetKey(rawKey, facets),
    op,
    value,
  };
}

/**
 * Parse a filter query supporting boolean `AND`, `OR`, `NOT` / `-term`,
 * parenthesized grouping, quoted phrases, `key:value` facets, and `by:` / `sort:` directives.
 */
export function parseFilterQuery(
  raw: string,
  facets?: readonly FilterFacetDef[],
): FilterParseResult {
  const {tokens, errors} = tokenizeFilterQuery(raw);
  let pos = 0;
  let directiveGroup: string | undefined;
  let directiveSort: string | undefined;

  function peek(): FilterToken | undefined {
    return tokens[pos];
  }

  function consume(): FilterToken | undefined {
    const t = tokens[pos];
    pos += 1;
    return t;
  }

  function parseOr(): FilterAst | null {
    const first = parseAnd();
    const parts: FilterAst[] = first ? [first] : [];
    while (peek()?.kind === 'or') {
      consume();
      const next = parseAnd();
      if (next) parts.push(next);
      else errors.push('Trailing OR operator');
    }
    if (parts.length === 0) return null;
    return parts.length === 1 ? parts[0] : {kind: 'or', children: parts};
  }

  function parseAnd(): FilterAst | null {
    const parts: FilterAst[] = [];
    while (pos < tokens.length) {
      const next = peek();
      if (!next || next.kind === 'or' || next.kind === 'rparen') break;
      if (next.kind === 'and') {
        consume();
        if (!peek() || peek()?.kind === 'or' || peek()?.kind === 'rparen') {
          errors.push('Trailing AND operator');
          break;
        }
        continue;
      }
      const item = parseNot();
      if (item) parts.push(item);
    }
    if (parts.length === 0) return null;
    return parts.length === 1 ? parts[0] : {kind: 'and', children: parts};
  }

  function parseNot(): FilterAst | null {
    if (peek()?.kind === 'not') {
      consume();
      const child = parseNot();
      if (!child) {
        errors.push('Trailing NOT operator');
        return null;
      }
      return {kind: 'not', child};
    }
    return parsePrimary();
  }

  function parsePrimary(): FilterAst | null {
    const tok = peek();
    if (!tok) return null;
    if (tok.kind === 'lparen') {
      consume();
      const inner = parseOr();
      if (peek()?.kind === 'rparen') consume();
      else errors.push('Missing closing parenthesis');
      return inner;
    }
    if (tok.kind === 'rparen') {
      consume();
      errors.push('Unexpected closing parenthesis');
      return null;
    }
    if (tok.kind === 'and' || tok.kind === 'or') {
      consume();
      errors.push(`Unexpected ${tok.value} operator`);
      return null;
    }
    consume();

    let node: FilterAst | null = null;
    if (!tok.fullyQuoted) {
      const split = splitFacetWord(tok.value, facets);
      if (split) {
        if (
          !tok.negated &&
          split.op === ':' &&
          (split.key === 'by' || (split.key === 'group' && !hasExplicitFacet('group', facets)))
        ) {
          if (split.value) directiveGroup = split.value;
          return null;
        }
        if (
          !tok.negated &&
          split.op === ':' &&
          split.key === 'sort' &&
          !hasExplicitFacet('sort', facets)
        ) {
          if (split.value) directiveSort = split.value;
          return null;
        }
        if (!split.value) {
          return null;
        }
        node = {
          kind: 'facet',
          key: split.key,
          op: split.op,
          value: split.value,
          quoted: tok.quoted || undefined,
        };
      }
    }

    if (!node) {
      if (!tok.value) return null;
      node = {
        kind: 'term',
        value: tok.value,
        quoted: tok.quoted || undefined,
      };
    }

    return tok.negated ? {kind: 'not', child: node} : node;
  }

  const topBranches: FilterAst[] = [];
  while (pos < tokens.length) {
    const before = pos;
    if (peek()?.kind === 'rparen') {
      consume();
      errors.push('Unexpected closing parenthesis');
      continue;
    }
    const branch = parseOr();
    if (branch) {
      topBranches.push(branch);
    } else if (pos === before) {
      consume();
    }
  }

  const ast: FilterAst | null =
    topBranches.length === 0
      ? null
      : topBranches.length === 1
        ? topBranches[0]
        : {kind: 'and', children: topBranches};

  return {ast, directiveGroup, directiveSort, errors};
}

function matchSingleScalar(actualRaw: unknown, op: FilterOp, targetRaw: string): boolean {
  if (actualRaw == null) return op === '!=' || op === '!~';
  const actualStr = String(actualRaw).trim();
  const actualLower = actualStr.toLowerCase();
  const targetLower = targetRaw.trim().toLowerCase();

  if (op === '=') return actualLower === targetLower;
  if (op === '!=') return actualLower !== targetLower;
  if (op === '=~' || op === '!~') {
    let re: RegExp;
    try {
      re = new RegExp(targetRaw, 'i');
    } catch {
      return false;
    }
    const matched = re.test(actualStr);
    return op === '=~' ? matched : !matched;
  }
  if (op === '>' || op === '<' || op === '>=' || op === '<=') {
    const aNum = typeof actualRaw === 'number' ? actualRaw : Number(actualStr);
    const tNum = Number(targetRaw);
    const useNum =
      actualStr !== '' &&
      targetRaw.trim() !== '' &&
      Number.isFinite(aNum) &&
      Number.isFinite(tNum);
    const cmp = useNum ? aNum - tNum : actualLower.localeCompare(targetLower);
    if (op === '>') return cmp > 0;
    if (op === '<') return cmp < 0;
    if (op === '>=') return cmp >= 0;
    return cmp <= 0;
  }
  if (typeof actualRaw === 'boolean' || typeof actualRaw === 'number') {
    return actualLower === targetLower;
  }
  return actualLower.includes(targetLower);
}

/**
 * Compare a candidate scalar or array facet value against `target` using `op`.
 * Fails closed (`false`) on malformed regex syntax for `=~` / `!~`.
 */
export function matchFilterValue(candidate: unknown, op: FilterOp, target: string): boolean {
  if (Array.isArray(candidate)) {
    if (op === '!=' || op === '!~') {
      return candidate.every((v) => matchSingleScalar(v, op, target));
    }
    return candidate.some((v) => matchSingleScalar(v, op, target));
  }
  return matchSingleScalar(candidate, op, target);
}

function matchFacetRecord(
  record: Record<string, unknown>,
  key: string,
  op: FilterOp,
  value: string,
): boolean {
  const actual =
    record[key] !== undefined
      ? record[key]
      : record[Object.keys(record).find((k) => k.toLowerCase() === key.toLowerCase()) || ''];
  return matchFilterValue(actual, op, value);
}

/** Evaluate a parsed `FilterAst` against an item using `adapter`. */
export function evaluateFilterAst<T>(
  ast: FilterAst | null,
  item: T,
  adapter: FilterEvalAdapter<T>,
): boolean {
  if (!ast) return true;
  switch (ast.kind) {
    case 'and':
      return ast.children.every((child) => evaluateFilterAst(child, item, adapter));
    case 'or':
      return ast.children.some((child) => evaluateFilterAst(child, item, adapter));
    case 'not':
      return !evaluateFilterAst(ast.child, item, adapter);
    case 'term':
      return (adapter.text(item) || '').toLowerCase().includes(ast.value.toLowerCase());
    case 'facet': {
      if (adapter.facet) {
        return adapter.facet(item, ast.key, ast.op, ast.value);
      }
      if (adapter.facets) {
        return matchFacetRecord(
          adapter.facets(item) as Record<string, unknown>,
          ast.key,
          ast.op,
          ast.value,
        );
      }
      const hay = (adapter.text(item) || '').toLowerCase();
      const hit =
        hay.includes(`${ast.key}:${ast.value}`.toLowerCase()) ||
        hay.includes(ast.value.toLowerCase());
      return ast.op === '!=' || ast.op === '!~' ? !hit : hit;
    }
  }
}

/** Parse `raw` and evaluate the resulting AST against `item`. */
export function evaluateFilterQuery<T>(
  raw: string,
  item: T,
  adapter: FilterEvalAdapter<T>,
  facets?: readonly FilterFacetDef[],
): boolean {
  const parsed = parseFilterQuery(raw, facets);
  return evaluateFilterAst(parsed.ast, item, adapter);
}

interface ActiveTokenSpan {
  start: number;
  end: number;
  raw: string;
  negPrefix: string;
  body: string;
  precedingWordCount: number;
}

function getActiveTokenSpan(raw: string, cursor: number): ActiveTokenSpan {
  const src = String(raw || '');
  const pos = Math.max(0, Math.min(cursor, src.length));
  let start = pos;
  while (
    start > 0 &&
    !isWhitespaceChar(src[start - 1]) &&
    src[start - 1] !== '(' &&
    src[start - 1] !== ')'
  ) {
    start -= 1;
  }
  let end = pos;
  while (end < src.length && !isWhitespaceChar(src[end]) && src[end] !== '(' && src[end] !== ')') {
    end += 1;
  }
  const tokRaw = src.slice(start, end);
  let negEnd = 0;
  while (negEnd < tokRaw.length && (tokRaw[negEnd] === '-' || tokRaw[negEnd] === '!')) {
    negEnd += 1;
  }
  const before = src.slice(0, start).trim();
  const precedingWordCount = before ? before.split(/\s+/).length : 0;
  return {
    start,
    end,
    raw: tokRaw,
    negPrefix: tokRaw.slice(0, negEnd),
    body: tokRaw.slice(negEnd),
    precedingWordCount,
  };
}

function normalizeFacetValues(
  values: readonly FilterFacetValueOption[] | undefined,
): Array<{value: string; label: string; description?: string}> {
  if (!values?.length) return [];
  return values.map((v) =>
    typeof v === 'string'
      ? {value: v, label: v}
      : {value: v.value, label: v.label || v.value, description: v.description},
  );
}

function formatFacetInsertValue(val: string): string {
  return /\s/.test(val) ? `"${val}"` : val;
}

/** Generate token-aware autocomplete suggestions for `<imp-filter-bar>`. */
export function getFilterAutocomplete(
  raw: string,
  cursor: number,
  cfg: FilterBarConfig,
): FilterSuggestion[] {
  const span = getActiveTokenSpan(raw, cursor);
  const body = span.body;
  const bodyLower = body.toLowerCase();
  const facets = cfg.facets || [];
  const out: FilterSuggestion[] = [];
  const seen = new Set<string>();
  const push = (item: FilterSuggestion): void => {
    if (seen.has(item.id)) return;
    seen.add(item.id);
    out.push(item);
  };

  if (
    cfg.groupOptions?.length &&
    (bodyLower.startsWith('by:') || (bodyLower.startsWith('group:') && !hasExplicitFacet('group', facets)))
  ) {
    const colonIdx = body.indexOf(':');
    const prefix = body.slice(0, colonIdx + 1);
    const q = body.slice(colonIdx + 1).toLowerCase();
    for (const g of cfg.groupOptions) {
      if (!q || g.id.toLowerCase().includes(q) || g.label.toLowerCase().includes(q)) {
        push({
          id: `group:${g.id}`,
          kind: 'group',
          insertText: `${prefix}${formatFacetInsertValue(g.id)} `,
          label: `${prefix}${g.id}`,
          description: `Group by ${g.label}`,
        });
      }
    }
    return out;
  }

  if (
    cfg.sortOptions?.length &&
    bodyLower.startsWith('sort:') &&
    !hasExplicitFacet('sort', facets)
  ) {
    const q = body.slice(5).toLowerCase();
    for (const s of cfg.sortOptions) {
      if (!q || s.id.toLowerCase().includes(q) || s.label.toLowerCase().includes(q)) {
        push({
          id: `sort:${s.id}`,
          kind: 'sort',
          insertText: `sort:${formatFacetInsertValue(s.id)} `,
          label: `sort:${s.id}`,
          description: `Sort by ${s.label}`,
        });
      }
    }
    return out;
  }

  const facetSplit = splitFacetWord(body, facets);
  if (facetSplit) {
    const matchedFacet = facets.find(
      (f) => f.key.toLowerCase() === facetSplit.key.toLowerCase(),
    );
    const valQ = facetSplit.value.replace(/^['"]/, '').toLowerCase();
    const opStr = body.includes(facetSplit.op) ? facetSplit.op : ':';
    const rawKeyPart = body.slice(
      0,
      body.indexOf(opStr) >= 0 ? body.indexOf(opStr) : facetSplit.key.length,
    );
    for (const opt of normalizeFacetValues(matchedFacet?.values)) {
      if (
        !valQ ||
        opt.value.toLowerCase().includes(valQ) ||
        opt.label.toLowerCase().includes(valQ)
      ) {
        push({
          id: `fval:${facetSplit.key}:${opt.value}`,
          kind: 'facet-value',
          insertText: `${span.negPrefix}${rawKeyPart}${opStr}${formatFacetInsertValue(opt.value)} `,
          label: `${span.negPrefix}${facetSplit.key}${opStr}${opt.value}`,
          description:
            opt.description || (opt.label !== opt.value ? opt.label : matchedFacet?.label),
        });
      }
    }
  } else {
    for (const f of facets) {
      const op = f.defaultOp || ':';
      const matches =
        !bodyLower ||
        f.key.toLowerCase().includes(bodyLower) ||
        (f.label || '').toLowerCase().includes(bodyLower) ||
        Boolean(f.aliases?.some((a) => a.toLowerCase().includes(bodyLower)));
      if (matches) {
        const previewVals = normalizeFacetValues(f.values)
          .slice(0, 3)
          .map((v) => v.value)
          .join(', ');
        push({
          id: `fkey:${f.key}`,
          kind: 'facet-key',
          insertText: `${span.negPrefix}${f.key}${op}`,
          label: `${span.negPrefix}${f.key}${op}`,
          description:
            f.description ||
            (f.label
              ? `${f.label}${previewVals ? ` (${previewVals})` : ''}`
              : previewVals || undefined),
          keepOpen: Boolean(f.values?.length),
        });
      }
    }

    if (
      cfg.groupOptions?.length &&
      (!bodyLower || 'by:'.startsWith(bodyLower) || 'group'.includes(bodyLower))
    ) {
      push({
        id: 'fkey:by',
        kind: 'group',
        insertText: 'by:',
        label: 'by:',
        description: `Group results (${cfg.groupOptions.map((g) => g.label).join(', ')})`,
        keepOpen: true,
      });
    }

    if (cfg.sortOptions?.length && (!bodyLower || 'sort:'.startsWith(bodyLower))) {
      push({
        id: 'fkey:sort',
        kind: 'sort',
        insertText: 'sort:',
        label: 'sort:',
        description: 'Sort order',
        keepOpen: true,
      });
    }

    if (cfg.enableOperators !== false && !span.negPrefix) {
      const ops: Array<{op: string; desc: string; needPrev: boolean}> = [
        {op: 'AND', desc: 'Both conditions must match', needPrev: true},
        {op: 'OR', desc: 'Either condition may match', needPrev: true},
        {op: 'NOT', desc: 'Exclude matching items (or prefix with -)', needPrev: false},
      ];
      for (const item of ops) {
        if (item.needPrev && span.precedingWordCount === 0) continue;
        if (!bodyLower || item.op.toLowerCase().startsWith(bodyLower)) {
          push({
            id: `op:${item.op}`,
            kind: 'operator',
            insertText: `${item.op} `,
            label: item.op,
            description: item.desc,
          });
        }
      }
    }
  }

  if (typeof cfg.suggestions === 'function') {
    for (const custom of cfg.suggestions(raw, cursor, cfg) || []) {
      push(custom);
    }
  }

  return out.slice(0, 12);
}

/** Apply `suggestion` to the active token at `cursor` in `raw`. */
export function applyFilterCompletion(
  raw: string,
  cursor: number,
  suggestion: FilterSuggestion,
): {value: string; cursor: number} {
  const src = String(raw || '');
  const span = getActiveTokenSpan(src, cursor);
  const before = src.slice(0, span.start);
  const after = src.slice(span.end);
  const needTrailingSpace =
    suggestion.insertText.endsWith(' ') && after.startsWith(' ')
      ? suggestion.insertText.slice(0, -1)
      : suggestion.insertText;
  const nextValue = `${before}${needTrailingSpace}${after}`;
  const nextCursor = before.length + needTrailingSpace.length;
  return {value: nextValue, cursor: nextCursor};
}

function optionListsEqual(
  a?: ReadonlyArray<{id: string; label: string}>,
  b?: ReadonlyArray<{id: string; label: string}>,
): boolean {
  if (a === b) return true;
  if (!a?.length && !b?.length) return true;
  if (!a || !b || a.length !== b.length) return false;
  return a.every((x, i) => x.id === b[i].id && x.label === b[i].label);
}

function facetDefsEqual(a?: readonly FilterFacetDef[], b?: readonly FilterFacetDef[]): boolean {
  if (a === b) return true;
  if (!a?.length && !b?.length) return true;
  if (!a || !b || a.length !== b.length) return false;
  return a.every((x, i) => x.key === b[i].key);
}

/** Composable boolean search + facet + group-by + sort bar custom element (`<imp-filter-bar>`). */
export class ImpFilterBar extends HTMLElement {
  private _built = false;
  private _instanceId = ++filterBarSeq;
  private _cfg: FilterBarConfig = {onChange: () => {}};
  private _query = '';
  private _ast: FilterAst | null = null;
  private _selected = new Set<string>();
  private _sortId = '';
  private _groupId = '';
  private _acOpen = false;
  private _acItems: FilterSuggestion[] = [];
  private _acIdx = -1;
  private _inputEl: HTMLInputElement | null = null;
  private _groupSel: HTMLSelectElement | null = null;
  private _sortSel: HTMLSelectElement | null = null;
  private _countEl: HTMLSpanElement | null = null;
  private _resetBtn: HTMLElement | null = null;
  private _chipEls = new Map<string, HTMLElement>();

  connectedCallback(): void {
    if (!this._built) this.render();
  }

  private _canPatchInPlace(prev: FilterBarConfig, next: FilterBarConfig): boolean {
    if (!this._built || !this._inputEl || !this.isConnected) return false;
    return (
      (prev.placeholder || '') === (next.placeholder || '') &&
      (prev.className || '') === (next.className || '') &&
      prev.enableOperators === next.enableOperators &&
      prev.enableAutocomplete === next.enableAutocomplete &&
      optionListsEqual(prev.chips, next.chips) &&
      optionListsEqual(prev.sortOptions, next.sortOptions) &&
      optionListsEqual(prev.groupOptions, next.groupOptions) &&
      facetDefsEqual(prev.facets, next.facets)
    );
  }

  private _syncResetVisibility(): void {
    if (!this._resetBtn) return;
    const defaultGroupId = this._cfg.groupOptions?.[0]?.id || '';
    const defaultSortId = this._cfg.sortOptions?.[0]?.id || '';
    this._resetBtn.hidden = !(
      this._query ||
      this._selected.size > 0 ||
      (Boolean(defaultGroupId) && this._groupId !== defaultGroupId) ||
      (Boolean(defaultSortId) && this._sortId !== defaultSortId)
    );
  }

  /** Update the rendered result count badge in place without disturbing input focus or caret. */
  setResultCount(count: number | undefined): void {
    this._cfg = {...this._cfg, resultCount: count};
    if (!this._built) return;
    if (typeof count === 'number') {
      if (!this._countEl) {
        this._countEl = document.createElement('span');
        this._countEl.className = 'imp-filter-count imp-num';
        if (this._resetBtn && this._resetBtn.parentElement === this) {
          this.insertBefore(this._countEl, this._resetBtn);
        } else {
          this.appendChild(this._countEl);
        }
      }
      this._countEl.dataset.count = String(count);
      this._countEl.textContent = `${count}`;
    } else if (this._countEl) {
      this._countEl.remove();
      this._countEl = null;
    }
  }

  private _resolveDirectiveId(
    rawVal: string | undefined,
    opts?: ReadonlyArray<{id: string; label: string}>,
  ): string | undefined {
    if (!rawVal || !opts?.length) return undefined;
    const target = rawVal.toLowerCase();
    return opts.find((o) => o.id.toLowerCase() === target || o.label.toLowerCase() === target)?.id;
  }

  set config(cfg: FilterBarConfig) {
    const prev = this._cfg;
    const next = cfg || {onChange: () => {}};
    const nextQuery = next.query !== undefined ? next.query : this._query;
    const parsedForConfig = parseFilterQuery(nextQuery, next.facets);
    const dirGroup = this._resolveDirectiveId(parsedForConfig.directiveGroup, next.groupOptions);
    const dirSort = this._resolveDirectiveId(parsedForConfig.directiveSort, next.sortOptions);
    const nextSortId = next.sortId || dirSort || next.sortOptions?.[0]?.id || '';
    const nextGroupId = next.groupId || dirGroup || next.groupOptions?.[0]?.id || '';

    if (this._canPatchInPlace(prev, next)) {
      this._cfg = next;
      const inputFocused = document.activeElement === this._inputEl;
      if (!inputFocused && this._inputEl && this._inputEl.value !== nextQuery) {
        this._query = nextQuery;
        this._ast = parsedForConfig.ast;
        this._inputEl.value = nextQuery;
      } else if (next.query !== undefined && !inputFocused) {
        this._query = nextQuery;
        this._ast = parsedForConfig.ast;
      }
      if (next.selectedChips !== undefined) {
        this._selected = new Set(next.selectedChips);
        for (const [id, chipEl] of this._chipEls.entries()) {
          const active = this._selected.has(id);
          chipEl.classList.toggle('active', active);
          chipEl.setAttribute('aria-pressed', active ? 'true' : 'false');
        }
      }
      if ((next.sortId !== undefined || (!inputFocused && dirSort)) && this._sortSel) {
        this._sortId = nextSortId;
        syncSelectValue(this._sortSel, nextSortId);
      }
      if ((next.groupId !== undefined || (!inputFocused && dirGroup)) && this._groupSel) {
        this._groupId = nextGroupId;
        syncSelectValue(this._groupSel, nextGroupId);
      }
      this.setResultCount(next.resultCount);
      this._syncResetVisibility();
      return;
    }

    this._cfg = next;
    this._query = this._cfg.query || '';
    this._ast = parsedForConfig.ast;
    this._selected = new Set(this._cfg.selectedChips || []);
    this._sortId = nextSortId;
    this._groupId = nextGroupId;
    this._acOpen = false;
    this._acItems = [];
    this._acIdx = -1;
    this.render();
  }

  get config(): FilterBarConfig {
    return this._cfg;
  }

  get state(): FilterBarState {
    return {
      query: this._query,
      ast: this._ast,
      selectedChips: Array.from(this._selected),
      sortId: this._sortId,
      groupId: this._groupId,
    };
  }

  private _autocompleteEnabled(): boolean {
    const cfg = this._cfg;
    if (typeof cfg.enableAutocomplete === 'boolean') return cfg.enableAutocomplete;
    return Boolean(
      cfg.facets?.length || cfg.groupOptions?.length || typeof cfg.suggestions === 'function',
    );
  }

  private _syncFromQuery(
    rawQuery: string,
    groupSelect?: HTMLSelectElement | null,
    sortSelect?: HTMLSelectElement | null,
  ): void {
    this._query = rawQuery;
    const parsed = parseFilterQuery(rawQuery, this._cfg.facets);
    this._ast = parsed.ast;
    if (parsed.directiveGroup && this._cfg.groupOptions?.length) {
      const target = parsed.directiveGroup.toLowerCase();
      const match = this._cfg.groupOptions.find(
        (g) => g.id.toLowerCase() === target || g.label.toLowerCase() === target,
      );
      if (match) {
        this._groupId = match.id;
        syncSelectValue(groupSelect, match.id);
      }
    }
    if (parsed.directiveSort && this._cfg.sortOptions?.length) {
      const target = parsed.directiveSort.toLowerCase();
      const match = this._cfg.sortOptions.find(
        (s) => s.id.toLowerCase() === target || s.label.toLowerCase() === target,
      );
      if (match) {
        this._sortId = match.id;
        syncSelectValue(sortSelect, match.id);
      }
    }
  }

  private _emit(): void {
    this._cfg.onChange(this.state);
  }

  render(): void {
    this._built = true;
    const cfg = this._cfg;
    const acEnabled = this._autocompleteEnabled();
    const listboxId = `imp-filter-ac-${this._instanceId}`;
    this.className = ['imp-filter-bar', cfg.className || '']
      .filter(Boolean)
      .join(' ');
    this.replaceChildren();

    this._inputEl = null;
    this._groupSel = null;
    this._sortSel = null;
    this._countEl = null;
    this._resetBtn = null;
    this._chipEls.clear();

    const defaultGroupId = cfg.groupOptions?.[0]?.id || '';
    const syncResetVisibility = (): void => this._syncResetVisibility();

    const searchWrap = document.createElement('div');
    searchWrap.className = 'imp-filter-search-wrap';
    const searchLabel = document.createElement('label');
    searchLabel.className = 'imp-filter-search';
    const icon = createIcon('search', 14);
    const input = document.createElement('input');
    input.type = 'search';
    input.className = 'imp-field-control imp-filter-input';
    input.placeholder = cfg.placeholder || 'Filter…';
    input.value = this._query;
    input.setAttribute('aria-label', cfg.placeholder || 'Filter');
    this._inputEl = input;
    if (acEnabled) {
      input.setAttribute('role', 'combobox');
      input.setAttribute('aria-autocomplete', 'list');
      input.setAttribute('aria-expanded', 'false');
      input.setAttribute('aria-controls', listboxId);
      input.setAttribute('autocomplete', 'off');
    }

    const listbox = document.createElement('div');
    listbox.id = listboxId;
    // Include `imp-cmp-ac-popup` + `hidden` so global capture-phase Escape handlers yield while open.
    listbox.className = 'imp-filter-ac imp-cmp-ac-popup hidden';
    listbox.setAttribute('role', 'listbox');
    listbox.setAttribute('aria-label', 'Filter suggestions');
    listbox.hidden = true;

    const closeAc = (): void => {
      this._acOpen = false;
      this._acItems = [];
      this._acIdx = -1;
      listbox.hidden = true;
      listbox.classList.add('hidden');
      listbox.replaceChildren();
      if (acEnabled) {
        input.setAttribute('aria-expanded', 'false');
        input.removeAttribute('aria-activedescendant');
      }
    };

    const paintAc = (): void => {
      if (!acEnabled || !this._acOpen || !this._acItems.length) {
        closeAc();
        return;
      }
      if (this._acIdx < 0 || this._acIdx >= this._acItems.length) {
        this._acIdx = 0;
      }
      listbox.replaceChildren();
      this._acItems.forEach((item, idx) => {
        const optId = `${listboxId}-opt-${idx}`;
        const active = idx === this._acIdx;
        const btn = document.createElement('button');
        btn.type = 'button';
        btn.id = optId;
        btn.setAttribute('role', 'option');
        btn.setAttribute('aria-selected', active ? 'true' : 'false');
        btn.className = `imp-filter-ac-item${active ? ' active' : ''}`;
        btn.dataset.filterSuggestion = item.id;

        const kindBadge = document.createElement('span');
        kindBadge.className = 'imp-filter-ac-kind';
        kindBadge.textContent =
          item.kind === 'facet-key'
            ? 'key'
            : item.kind === 'facet-value'
              ? 'val'
              : item.kind === 'operator'
                ? 'op'
                : item.kind;

        const lbl = document.createElement('span');
        lbl.className = 'imp-filter-ac-label';
        lbl.textContent = item.label;

        btn.append(kindBadge, lbl);
        if (item.description) {
          const desc = document.createElement('span');
          desc.className = 'imp-filter-ac-desc';
          desc.textContent = item.description;
          btn.appendChild(desc);
        }
        btn.onmousedown = (ev: MouseEvent) => {
          ev.preventDefault();
        };
        btn.onclick = () => {
          applySuggestion(item);
        };
        listbox.appendChild(btn);
      });
      listbox.hidden = false;
      listbox.classList.remove('hidden');
      input.setAttribute('aria-expanded', 'true');
      const activeOpt = listbox.children[this._acIdx] as HTMLElement | undefined;
      if (activeOpt) {
        input.setAttribute('aria-activedescendant', activeOpt.id);
        activeOpt.scrollIntoView?.({block: 'nearest'});
      }
    };

    const refreshAc = (): void => {
      if (!acEnabled) return;
      const cursor =
        typeof input.selectionStart === 'number' ? input.selectionStart : input.value.length;
      const next = getFilterAutocomplete(input.value, cursor, this._cfg);
      if (!next.length) {
        closeAc();
        return;
      }
      this._acItems = next;
      this._acOpen = true;
      this._acIdx = 0;
      paintAc();
    };

    const applySuggestion = (item: FilterSuggestion): void => {
      const cursor =
        typeof input.selectionStart === 'number' ? input.selectionStart : input.value.length;
      const applied = applyFilterCompletion(input.value, cursor, item);
      input.value = applied.value;
      this._syncFromQuery(applied.value, this._groupSel, this._sortSel);
      syncResetVisibility();
      this._emit();
      input.focus();
      input.setSelectionRange?.(applied.cursor, applied.cursor);
      if (item.keepOpen) {
        refreshAc();
      } else {
        closeAc();
      }
    };

    input.oninput = () => {
      this._syncFromQuery(input.value, this._groupSel, this._sortSel);
      syncResetVisibility();
      this._emit();
      if (acEnabled) refreshAc();
    };

    if (acEnabled) {
      input.onfocus = () => {
        refreshAc();
      };
      input.onblur = () => {
        setTimeout(() => {
          if (
            isFeedbackOverlayActive() ||
            isFeedbackInteractionTarget(document.activeElement)
          ) {
            return;
          }
          if (!searchWrap.contains(document.activeElement)) closeAc();
        }, 120);
      };
      input.onkeydown = (e: KeyboardEvent) => {
        if (e.key === 'ArrowDown') {
          e.preventDefault();
          if (!this._acOpen) {
            refreshAc();
            return;
          }
          if (this._acItems.length) {
            this._acIdx = (this._acIdx + 1) % this._acItems.length;
            paintAc();
          }
        } else if (e.key === 'ArrowUp') {
          if (!this._acOpen || !this._acItems.length) return;
          e.preventDefault();
          this._acIdx = (this._acIdx - 1 + this._acItems.length) % this._acItems.length;
          paintAc();
        } else if (e.key === 'Home' && this._acOpen && this._acItems.length) {
          e.preventDefault();
          this._acIdx = 0;
          paintAc();
        } else if (e.key === 'End' && this._acOpen && this._acItems.length) {
          e.preventDefault();
          this._acIdx = this._acItems.length - 1;
          paintAc();
        } else if (
          (e.key === 'Tab' || e.key === 'Enter') &&
          this._acOpen &&
          this._acItems.length
        ) {
          e.preventDefault();
          const pick = this._acItems[this._acIdx >= 0 ? this._acIdx : 0];
          if (pick) applySuggestion(pick);
        } else if (e.key === 'Escape' && this._acOpen) {
          e.preventDefault();
          e.stopPropagation();
          closeAc();
        }
      };
    }

    searchLabel.append(icon, input);
    searchWrap.append(searchLabel, listbox);
    this.appendChild(searchWrap);

    const controls = document.createElement('div');
    controls.className = 'imp-filter-controls';

    if (cfg.chips && cfg.chips.length) {
      const chipWrap = document.createElement('div');
      chipWrap.className = 'imp-filter-chips';
      chipWrap.setAttribute('role', 'group');
      chipWrap.setAttribute('aria-label', 'Filter options');
      for (const c of cfg.chips) {
        const active = this._selected.has(c.id);
        const chip = createChip({
          label: c.label,
          pressed: active,
          onClick: () => {
            if (this._selected.has(c.id)) this._selected.delete(c.id);
            else this._selected.add(c.id);
            chip.classList.toggle('active', this._selected.has(c.id));
            chip.setAttribute(
              'aria-pressed',
              this._selected.has(c.id) ? 'true' : 'false',
            );
            syncResetVisibility();
            this._emit();
          },
        });
        chip.dataset.filterChip = c.id;
        this._chipEls.set(c.id, chip);
        chipWrap.appendChild(chip);
      }
      controls.appendChild(chipWrap);
    }

    if (cfg.groupOptions && cfg.groupOptions.length) {
      const sel = document.createElement('select');
      sel.className = 'imp-field-control imp-field-select imp-filter-group';
      sel.setAttribute('aria-label', 'Group by');
      sel.dataset.filterGroup = '1';
      for (const opt of cfg.groupOptions) {
        const o = document.createElement('option');
        o.value = opt.id;
        o.textContent = `Group: ${opt.label}`;
        sel.appendChild(o);
      }
      syncSelectValue(sel, this._groupId);
      sel.onchange = () => {
        this._groupId = sel.value;
        syncSelectValue(sel, sel.value);
        syncResetVisibility();
        this._emit();
      };
      this._groupSel = sel;
      controls.appendChild(sel);
    }

    if (cfg.sortOptions && cfg.sortOptions.length) {
      const sel = document.createElement('select');
      sel.className = 'imp-field-control imp-field-select imp-filter-sort';
      sel.setAttribute('aria-label', 'Sort order');
      for (const opt of cfg.sortOptions) {
        const o = document.createElement('option');
        o.value = opt.id;
        o.textContent = opt.label;
        sel.appendChild(o);
      }
      syncSelectValue(sel, this._sortId);
      sel.onchange = () => {
        this._sortId = sel.value;
        syncSelectValue(sel, sel.value);
        syncResetVisibility();
        this._emit();
      };
      this._sortSel = sel;
      controls.appendChild(sel);
    }

    if (typeof cfg.resultCount === 'number') {
      const count = document.createElement('span');
      count.className = 'imp-filter-count imp-num';
      count.dataset.count = String(cfg.resultCount);
      count.textContent = `${cfg.resultCount}`;
      this._countEl = count;
      controls.appendChild(count);
    }

    const resetBtn = createButton({
      label: 'Reset',
      size: 'sm',
      variant: 'ghost',
      onClick: () => {
        this._query = '';
        this._ast = null;
        this._selected.clear();
        this._sortId = cfg.sortOptions?.[0]?.id || '';
        this._groupId = defaultGroupId;
        closeAc();
        this.render();
        if (typeof cfg.onReset === 'function') cfg.onReset();
        else this._emit();
      },
    });
    resetBtn.dataset.filterReset = '1';
    this._resetBtn = resetBtn;
    syncResetVisibility();
    controls.appendChild(resetBtn);
    this.appendChild(controls);
  }
}

/**
 * Create a composable `<imp-filter-bar>` custom element.
 * @param {!Object} cfg Filter bar configuration options.
 * @return {!ImpFilterBar} Filter bar custom element.
 */
export function createFilterBar(cfg: FilterBarConfig): ImpFilterBar {
  const el = document.createElement('imp-filter-bar') as ImpFilterBar;
  el.config = cfg;
  return el;
}
