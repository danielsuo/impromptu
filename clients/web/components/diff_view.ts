// <imp-diff-view> — Lazy, domain-free virtualized unified/split diff view (clients/web/SPEC.md #59).
import type { CommandSpec, JsonSchema } from '../core/dispatch';
import type { Capability } from '../core/doors';
import type { DrivableSpec, JsonObject } from '../core/drivable';
import { announce, hasOpenOverlay, isEditableElement } from '../core/focus';
import { copyText, formatBytes, formatDate } from '../core/format';
import { type VirtualRange, type Virtualizer, createVirtualizer } from '../core/virtual';
import { type CodeToken, VIRTUALIZE_THRESHOLD, tokenizeLine } from './code_block';
import { ImpElement, defineComponent, moveChild, slotChildren } from './element';
import { renderIconSvg } from './icon';

export const IMP_DIFF_VIEW_TAG = 'imp-diff-view' as const;
export const SPLIT_BREAKPOINT_PX = 1024;
export const MAX_INTRALINE_CHARS = 2000;
export const MIN_INTRALINE_SIMILARITY = 0.25;
export const MAX_LINE_BYTES = 4096;
export const MAX_EXPANDED_LINE_BYTES = 131072;
export const CONTEXT_STEP_LINES = 20;
export const CONTEXT_EXPAND_ALL_MAX = 200;
export const DEFAULT_CONTEXT_UNAVAILABLE_REASON = 'Context unavailable in patch bundle';

export type DiffViewMode = 'unified' | 'split';
export type DiffViewSide = 'old' | 'new';
export type DiffViewLineKind = 'context' | 'add' | 'del';
export type DiffViewExpandDirection = 'above' | 'below' | 'all';
export type DiffViewAnchorKind = 'line' | 'range' | 'hunk';

export interface DiffViewSpan {
  /** Inclusive UTF-16 code-unit offset within `DiffViewLine.text`. */
  readonly start: number;
  /** Exclusive UTF-16 code-unit offset within `DiffViewLine.text`. */
  readonly end: number;
  readonly kind?: 'add' | 'del' | 'changed' | 'equal';
  readonly changed?: boolean;
  readonly highlight?: boolean;
}

export interface DiffViewLine {
  readonly kind: DiffViewLineKind;
  readonly old_line?: number | null;
  readonly new_line?: number | null;
  readonly text: string;
  readonly spans?: readonly DiffViewSpan[] | null;
  readonly truncated?: boolean;
  readonly full_bytes?: number | null;
}

export interface DiffViewHunk {
  readonly hunk_id: string;
  readonly old_start: number;
  readonly old_count: number;
  readonly new_start: number;
  readonly new_count: number;
  readonly header_symbol?: string | null;
  readonly whitespace_only?: boolean;
  readonly lines: readonly DiffViewLine[];
}

/** Inline blame range aligned with `specs/diff-mode.md` §5.1 `BlameSpan`. */
export interface DiffViewBlameSpan {
  readonly side?: DiffViewSide;
  readonly start: number;
  readonly end: number;
  readonly commit: string;
  readonly author: string;
  readonly author_time_ms?: number | null;
  readonly summary?: string | null;
  readonly label?: string | null;
}

export interface DiffViewAnnotation {
  readonly id: string;
  readonly hunk_id?: string | null;
  readonly side?: DiffViewSide;
  readonly line?: number | null;
  readonly start_line?: number | null;
  readonly end_line?: number | null;
  readonly label?: string | null;
  readonly node?: HTMLElement | null;
}

export type DiffViewAnnotationRenderer = (
  annotation: DiffViewAnnotation,
  existing: HTMLElement | null,
) => HTMLElement | null;

export interface DiffViewSelection {
  readonly hunk_id: string;
  readonly side: DiffViewSide;
  readonly start_line: number;
  readonly end_line: number;
}

export interface DiffViewContextExpandDetail {
  readonly direction: DiffViewExpandDirection;
  readonly side: DiffViewSide;
  readonly start: number;
  readonly end: number;
  readonly old_start: number;
  readonly old_end: number;
  readonly new_start: number;
  readonly new_end: number;
  readonly hunk_id: string | null;
  readonly prev_hunk_id: string | null;
  readonly next_hunk_id: string | null;
  readonly count: number;
}

export interface DiffViewLineSelectDetail {
  readonly selection: DiffViewSelection | null;
  readonly hunk_id: string | null;
  readonly side: DiffViewSide | null;
  readonly start_line: number | null;
  readonly end_line: number | null;
}

export interface DiffViewCommentOpenDetail {
  readonly kind: DiffViewAnchorKind;
  readonly hunk_id: string;
  readonly side: DiffViewSide | null;
  readonly line: number | null;
  readonly start_line: number | null;
  readonly end_line: number | null;
  readonly quote: string;
}

export interface DiffViewHunkFocusDetail {
  readonly hunk_id: string;
  readonly index: number;
  readonly total: number;
  readonly header_symbol: string | null;
}

export interface DiffViewLineExpandDetail {
  readonly hunk_id: string;
  readonly side: DiffViewSide;
  readonly line: number | null;
  readonly old_line: number | null;
  readonly new_line: number | null;
  readonly full_bytes: number;
  readonly expanded: boolean;
  readonly server_truncated: boolean;
}

export interface DiffViewOpenCommentOptions {
  readonly kind?: DiffViewAnchorKind;
  readonly hunk_id?: string;
  readonly side?: DiffViewSide;
  readonly start_line?: number;
  readonly end_line?: number;
}

export interface TruncatedUtf8 { readonly text: string; readonly truncated: boolean; readonly byteLength: number; }
export interface IntralinePair { readonly oldSpans: readonly DiffViewSpan[]; readonly newSpans: readonly DiffViewSpan[]; }
export interface DiffTokenRun { readonly changed: boolean; readonly tokens: readonly CodeToken[]; }

export interface DiffGapRow {
  readonly type: 'gap';
  readonly key: string;
  readonly gap_index: number;
  readonly old_start: number;
  readonly old_end: number;
  readonly new_start: number;
  readonly new_end: number;
  readonly count: number;
  readonly prev_hunk_id: string | null;
  readonly next_hunk_id: string | null;
  readonly can: Readonly<Record<DiffViewExpandDirection, boolean>>;
}

type WTok = [string, number, boolean];
type NLine = [DiffViewLine, number | null, number | null];
type PairRef = [string, string, (IntralinePair | null)?];
interface Cell {
  k: string; hid: string; hi: number; kind: DiffViewLineKind;
  ol: number | null; nl: number | null; l: DiffViewLine; ws: boolean; pr?: PairRef | undefined;
}
interface HunkRow { type: 'hunk'; key: string; hid: string; hi: number; rng: string; sym: string | null; ws: boolean; }
interface LineRow { type: 'unified' | 'split'; key: string; hid: string; hi: number; o: Cell | null; n: Cell | null; }
interface AnnRow { type: 'annotation'; key: string; ann: DiffViewAnnotation; loose: boolean; }
export type DiffViewRow = DiffGapRow | HunkRow | LineRow | AnnRow;

export interface BuildDiffRowsOptions {
  readonly mode: DiffViewMode;
  readonly ignoreWhitespace?: boolean;
  readonly annotations?: readonly DiffViewAnnotation[];
  readonly totalOldLines?: number | null;
  readonly totalNewLines?: number | null;
}

interface AnnBox { row: HTMLDivElement; body: HTMLDivElement; node: HTMLElement | null; ann: DiffViewAnnotation | null; }
interface LRef { hunk_id: string; side: DiffViewSide; line: number; }

const O = 'old' as const, N = 'new' as const, SIDES = [O, N] as const,
  DIRS = [['below', '+20 below'], ['above', '+20 above'], ['all', 'Expand all']] as const,
  K_META: Record<DiffViewLineKind, [string, string]> = { add: ['+', 'Added'], del: ['-', 'Deleted'], context: [' ', 'Unchanged'] },
  mx = Math.max, mn = Math.min, fl = Math.floor, fin = Number.isFinite,
  ANN = '[data-part="annotation-body"]',
  nn = (v: unknown): number => fin(v) && (v as number) > 0 ? fl(v as number) : 0,
  pInt = (v: unknown): number | null => Number.isInteger(v) && (v as number) > 0 ? v as number : null,
  nSide = (v: unknown): DiffViewSide => v === O ? O : N,
  nMode = (v: unknown): DiffViewMode => v === 'split' ? 'split' : 'unified',
  noWs = (s: string): string => s.replace(/\s+/g, ''),
  arr = <T>(v: unknown): readonly T[] => Array.isArray(v) ? v : [],
  isPair = (s: string, i: number): boolean => (s.charCodeAt(i) & 0xfc00) === 0xd800 && (s.charCodeAt(i + 1) & 0xfc00) === 0xdc00,
  pushSp = (out: DiffViewSpan[], start: number, end: number): void => {
    const p = out.at(-1);
    p && start <= p.end ? (out[out.length - 1] = { start: p.start, end: mx(p.end, end) }) : out.push({ start, end });
  },
  words = (s: string): WTok[] => [...s.matchAll(/[\p{L}\p{N}_]+|\s+|[^\p{L}\p{N}_\s]/gu)].map((m) => [m[0], m.index!, !/\S/.test(m[0])]),
  numLines = (h: DiffViewHunk): [NLine[], number, number] => {
    let co = mx(1, nn(h.old_start)), cn = mx(1, nn(h.new_start));
    return [h.lines.map((l) => {
      const ol = l.kind === 'add' ? null : (pInt(l.old_line) ?? co), nl = l.kind === 'del' ? null : (pInt(l.new_line) ?? cn);
      if (ol) co = ol + 1;
      if (nl) cn = nl + 1;
      return [l, ol, nl];
    }), co, cn];
  },
  pick = (h: DiffViewHunk, sd: DiffViewSide | null, lo = 0, hi = 0): string[] =>
    numLines(h)[0].filter(([, o, n]) => { const v = sd === O ? o : n; return !sd || !!(v && v >= lo && v <= hi); }).map(([l]) => l.text);

/** Truncates `text` to at most `maxBytes` UTF-8 bytes without splitting code points or surrogate pairs. */
export function truncateUtf8Bytes(text: string, maxBytes: number): TruncatedUtf8 {
  const cap = nn(maxBytes);
  let b = 0, cut = -1;
  for (let i = 0; i < text.length; i++) {
    const c = text.charCodeAt(i), w = c < 128 ? 1 : c < 2048 ? 2 : isPair(text, i) ? 4 : 3;
    if (cut < 0 && b + w > cap) cut = i;
    b += w;
    if (w === 4) i++;
  }
  return { text: cut < 0 ? text : text.slice(0, cut), truncated: cut >= 0, byteLength: b };
}

/**
 * Bounded word/token intra-line diff for a paired `del`/`add` line.
 * Skips in O(1) above `MAX_INTRALINE_CHARS` (2,000), when the LCS grid exceeds
 * 65,536 cells, or when non-whitespace token Dice similarity is `< 0.25`.
 */
export function computeIntralineSpans(oldText: string, newText: string, ignoreWhitespace = false): IntralinePair | null {
  if (!oldText || !newText || oldText === newText || oldText.length > MAX_INTRALINE_CHARS || newText.length > MAX_INTRALINE_CHARS) return null;
  const a = words(oldText), b = words(newText), fq = new Map<string, number>(),
    oldSpans: DiffViewSpan[] = [], newSpans: DiffViewSpan[] = [],
    eq = (x: WTok, y: WTok): boolean => x[0] === y[0] || (ignoreWhitespace && x[2] && y[2]),
    add = (out: DiffViewSpan[], t: WTok): void => { if (!ignoreWhitespace || !t[2]) pushSp(out, t[1], t[1] + t[0].length); };
  let tot = 0, up = 0, p = 0, ea = a.length, eb = b.length, hit = 0, i = 0, j = 0;
  for (const t of a) if (!t[2]) { tot++; fq.set(t[0], (fq.get(t[0]) ?? 0) + 1); }
  for (const t of b) if (!t[2]) { tot++; const c = fq.get(t[0]) ?? 0; if (c) { up++; fq.set(t[0], c - 1); } }
  if (!tot || 2 * up / tot < MIN_INTRALINE_SIMILARITY) return null;
  while (p < ea && p < eb && eq(a[p]!, b[p]!)) { if (!a[p]![2]) hit++; p++; }
  while (ea > p && eb > p && eq(a[ea - 1]!, b[eb - 1]!)) { ea--; eb--; if (!a[ea]![2]) hit++; }
  const m = ea - p, n = eb - p;
  if (m * n > 65536) return null;
  if (m && n) {
    const st = n + 1, dp = new Uint16Array((m + 1) * st);
    for (let x = m; x--; ) for (let y = n, r = x * st, nx = r + st; y--; )
      dp[r + y] = eq(a[p + x]!, b[p + y]!) ? dp[nx + y + 1]! + 1 : mx(dp[nx + y]!, dp[r + y + 1]!);
    while (i < m && j < n) {
      if (eq(a[p + i]!, b[p + j]!)) { if (!a[p + i]![2]) hit++; i++; j++; }
      else dp[(i + 1) * st + j]! >= dp[i * st + j + 1]! ? add(oldSpans, a[p + i++]!) : add(newSpans, b[p + j++]!);
    }
  }
  if (2 * hit / tot < MIN_INTRALINE_SIMILARITY) return null;
  while (i < m) add(oldSpans, a[p + i++]!);
  while (j < n) add(newSpans, b[p + j++]!);
  return oldSpans.length || newSpans.length ? { oldSpans, newSpans } : null;
}

/** Clamps, deduplicates, and merges changed spans against `text` without splitting surrogate pairs. */
export function normalizeSpans(text: string, spans: readonly DiffViewSpan[] | null | undefined): DiffViewSpan[] {
  const len = text.length, raw: [number, number][] = [], out: DiffViewSpan[] = [];
  for (const sp of spans ?? []) {
    if (sp.changed === false || sp.highlight === false || sp.kind === 'equal' || !fin(sp.start) || !fin(sp.end)) continue;
    let s = mn(len, nn(sp.start)), e = mn(len, nn(sp.end));
    if (e > s) raw.push([s - +isPair(text, s - 1), e + +isPair(text, e - 1)]);
  }
  for (const [s, e] of raw.sort((a, b) => a[0] - b[0])) pushSp(out, s, e);
  return out;
}

/** Splits syntax tokens along normalized intra-line changed spans into contiguous runs. */
export function mergeTokensAndSpans(text: string, tokens: readonly CodeToken[], spans: readonly DiffViewSpan[] | null | undefined): readonly DiffTokenRun[] {
  if (!text) return [];
  const toks = tokens.length ? tokens : [{ kind: 'plain' as const, text }], norm = normalizeSpans(text, spans);
  if (!norm.length) return [{ changed: false, tokens: toks }];
  const out: { changed: boolean; tokens: CodeToken[] }[] = [];
  let pos = 0, si = 0;
  for (const { kind, text: tt } of toks) {
    let cur = pos, end = pos + tt.length;
    while (cur < end) {
      while (norm[si] && norm[si]!.end <= cur) si++;
      const sp = norm[si], changed = !!(sp && sp.start <= cur),
        hi = mn(end, sp ? (changed ? sp.end : sp.start) : end),
        t = { kind, text: tt.slice(cur - pos, hi - pos) }, p = out.at(-1);
      p?.changed === changed ? p.tokens.push(t) : out.push({ changed, tokens: [t] });
      cur = hi;
    }
    pos = end;
  }
  return out;
}

/** Computes the exact `imp-context-expand` payload for a gap row and direction. */
export function buildExpandDetail(g: DiffGapRow, direction: DiffViewExpandDirection): DiffViewContextExpandDetail {
  const sl = (lo: number, hi: number): [number, number] => hi < lo || direction === 'all' ? [lo, hi]
    : direction === 'below' ? [lo, mn(hi, lo + CONTEXT_STEP_LINES - 1)] : [mx(lo, hi - CONTEXT_STEP_LINES + 1), hi],
    [old_start, old_end] = sl(g.old_start, g.old_end), [new_start, new_end] = sl(g.new_start, g.new_end),
    side = new_end >= new_start ? N : O, [start, end] = side === N ? [new_start, new_end] : [old_start, old_end];
  return {
    direction, side, start, end, old_start, old_end, new_start, new_end,
    hunk_id: direction === 'below' ? g.prev_hunk_id : (g.next_hunk_id ?? g.prev_hunk_id),
    prev_hunk_id: g.prev_hunk_id, next_hunk_id: g.next_hunk_id, count: mx(0, end - start + 1),
  };
}

/** Builds flat virtualizable gap, hunk-header, line, and anchored-annotation rows. */
export function buildDiffRows(hunks: readonly DiffViewHunk[], opts: BuildDiffRowsOptions): DiffViewRow[] {
  const { mode, annotations } = opts, sp = mode === 'split', iw = !!opts.ignoreWhitespace,
    base: DiffViewRow[] = [], idx = new Map<string, number>(),
    set1 = (k: string, i: number): void => { idx.has(k) || idx.set(k, i); },
    addGap = (old_end: number, new_end: number, next_hunk_id: string | null): void => {
      const count = mx(old_end - po + 1, new_end - pn + 1, 0);
      if (count) base.push({
        type: 'gap', key: `g:${gi}`,
        gap_index: gi++, old_start: po, old_end, new_start: pn, new_end, count,
        prev_hunk_id: prev, next_hunk_id,
        can: { below: prev !== null && count > CONTEXT_STEP_LINES, above: next_hunk_id !== null && count > CONTEXT_STEP_LINES, all: count <= CONTEXT_EXPAND_ALL_MAX },
      });
    };
  let po = 1, pn = 1, prev: string | null = null, gi = 0;
  hunks.forEach((h, hi) => {
    const hid = h.hunk_id, hk = idx.has(`h\0\0${hid}`) ? `${hid}\0${hi}` : hid,
      os = nn(h.old_start), oc = nn(h.old_count), ns = nn(h.new_start), nc = nn(h.new_count);
    addGap(mx(1, oc ? os : os + 1) - 1, mx(1, nc ? ns : ns + 1) - 1, hid);
    const hr: HunkRow = { type: 'hunk', key: `h:${hk}`, hid, hi, rng: `@@ -${os},${oc} +${ns},${nc} @@`, sym: h.header_symbol?.trim() || null, ws: !!h.whitespace_only };
    set1(`h\0\0${hid}`, base.length);
    base.push(hr);
    const [ls, co, cn] = numLines(h),
      pushL = (key: string, o: Cell | null, n: Cell | null): void => {
        const i = base.length; base.push({ type: mode, key, hid, hi, o, n });
        if (o?.ol) { set1(`${hid}\0old:${o.ol}`, i); set1(`\0old:${o.ol}`, i); }
        if (n?.nl) { set1(`${hid}\0new:${n.nl}`, i); set1(`\0new:${n.nl}`, i); }
      },
      pushU = (c: Cell): void => pushL(`u:${c.k}`, c.ol ? c : null, c.nl ? c : null),
      mk = (l: DiffViewLine, id: string, kind: DiffViewLineKind, ol: number | null, nl: number | null, ws = false, pr?: PairRef): Cell =>
        ({ k: `${hk}:${id}`, hid, hi, kind, ol, nl, l, ws, pr });
    let ri = 0, any = false, real = false;
    for (let i = 0; i < ls.length; ) {
      const [l, ol, nl] = ls[i]!;
      if (l.kind !== 'del' && l.kind !== 'add') {
        const c = mk(l, `c${ri}`, 'context', ol, nl);
        pushL(sp ? `s:${hk}:${ri}` : `u:${c.k}`, c, c);
        ri++; i++; continue;
      }
      const ds: NLine[] = [], as: NLine[] = [], ud: Cell[] = [], ua: Cell[] = [],
        flush = (): void => { ud.splice(0).forEach(pushU); ua.splice(0).forEach(pushU); };
      while (ls[i]?.[0].kind === 'del') ds.push(ls[i++]!);
      while (ls[i]?.[0].kind === 'add') as.push(ls[i++]!);
      any = true;
      for (let k = 0; k < mx(ds.length, as.length); k++, ri++) {
        const d = ds[k], a = as[k];
        if (iw && d && a && noWs(d[0].text) === noWs(a[0].text)) {
          const ac = mk(a[0], `w${ri}`, 'context', d[1], a[2], true);
          sp ? pushL(`s:${hk}:${ri}`, mk(d[0], `wo${ri}`, 'context', d[1], a[2], true), ac) : (flush(), pushU(ac));
          continue;
        }
        real = true;
        const pr: PairRef | undefined = d && a ? [d[0].text, a[0].text] : undefined,
          dc = d ? mk(d[0], `d${ri}`, 'del', d[1], null, false, pr) : null,
          ac = a ? mk(a[0], `a${ri}`, 'add', null, a[2], false, pr) : null;
        sp ? pushL(`s:${hk}:${ri}`, dc, ac) : (dc && ud.push(dc), ac && ua.push(ac));
      }
      flush();
    }
    if (iw && any && !real) hr.ws = true;
    po = mx(po, co, os + (oc || 1)); pn = mx(pn, cn, ns + (nc || 1)); prev = hid;
  });
  if (hunks.length) addGap(pInt(opts.totalOldLines) ?? 0, pInt(opts.totalNewLines) ?? 0, null);
  if (!annotations?.length) return base;
  const after = new Map<number, AnnRow[]>(), ids = new Set<string>();
  for (const ann of annotations) {
    if (!ann.id || ids.has(ann.id)) continue;
    ids.add(ann.id);
    const sd = nSide(ann.side), ln = pInt(ann.end_line) ?? pInt(ann.line) ?? pInt(ann.start_line),
      t = (ln ? idx.get(`${ann.hunk_id ?? ''}\0${sd}:${ln}`) ?? idx.get(`\0${sd}:${ln}`) : undefined)
        ?? (ann.hunk_id ? idx.get(`h\0\0${ann.hunk_id}`) : undefined) ?? -1,
      q = after.get(t) ?? [];
    q.push({ type: 'annotation', key: `a:${ann.id}`, ann, loose: t < 0 });
    after.set(t, q);
  }
  return base.flatMap((r, i) => [r, ...(after.get(i) ?? [])]).concat(after.get(-1) ?? []);
}

const el = <K extends keyof HTMLElementTagNameMap>(d: Document, tag: K, cls: string, ds?: Record<string, string>, txt?: string): HTMLElementTagNameMap[K] => {
    const n = d.createElement(tag);
    n.className = cls;
    if (ds) Object.assign(n.dataset, ds);
    if (txt !== undefined) n.textContent = txt;
    return n;
  },
  btn = (d: Document, cls: string, ds: Record<string, string>, txt?: string): HTMLButtonElement => {
    const b = el(d, 'button', cls, ds, txt); b.type = 'button'; return b;
  },
  sa = (n: Element, k: string, v: string): void => { if (n.getAttribute(k) !== v) n.setAttribute(k, v); },
  ta = (n: Element, k: string, v: boolean): boolean => n.toggleAttribute(k, v),
  inAnn = (e: Element | null | undefined): boolean => !!e?.closest?.(ANN),
  isL = (r: DiffViewRow): r is LineRow => r.type === 'unified' || r.type === 'split',
  cLn = (c: Cell | null | undefined, sd: DiffViewSide): number | null => c ? (sd === O ? c.ol : c.nl) : null,
  cRef = (c: Cell | null, pref?: DiffViewSide): LRef | null => {
    const side = pref ?? (c?.kind === 'del' ? O : N), line = cLn(c, side);
    return c && line ? { hunk_id: c.hid, side, line } : null;
  },
  rRef = (r: DiffViewRow | undefined, pref?: DiffViewSide): LRef | null =>
    r && isL(r) ? (pref === O ? cRef(r.o, O) ?? cRef(r.n, N) : cRef(r.n, N) ?? cRef(r.o, O)) : null,
  rHas = (r: DiffViewRow, sd: DiffViewSide, ln: number, hid?: string): boolean =>
    isL(r) && (!hid || r.hid === hid) && cLn(sd === O ? r.o : r.n, sd) === ln,
  inSel = (s: DiffViewSelection | null, hid: string, sd: DiffViewSide, ln: number | null): boolean =>
    !!(s && ln && s.hunk_id === hid && s.side === sd && ln >= s.start_line && ln <= s.end_line),
  nSel = (s: DiffViewSelection | null | undefined): DiffViewSelection | null => {
    const a = pInt(s?.start_line), b = pInt(s?.end_line ?? a);
    return s?.hunk_id && a && b ? { hunk_id: s.hunk_id, side: nSide(s.side), start_line: mn(a, b), end_line: mx(a, b) } : null;
  },
  fmtB = (n: number): string => formatBytes(n, { base: 'iec' }),
  en = (...v: string[]): JsonSchema => ({ type: 'string', enum: v }),
  S: JsonSchema = { type: 'string' }, B: JsonSchema = { type: 'boolean' }, I: JsonSchema = { type: 'integer' },
  I1: JsonSchema = { type: 'integer', minimum: 1 },
  RNG: Record<string, JsonSchema> = { hunk_id: S, side: en(O, N), start_line: I1, end_line: I1 };
const cmd = (id: string, title: string, door: 'read' | 'two-way', cap: Capability, properties: Record<string, JsonSchema>, run: CommandSpec['run'], required?: string[]): CommandSpec => ({
  id, title, description: title, door, capabilities: [cap],
  argsSchema: { type: 'object', properties, additionalProperties: false, ...(required && { required }) }, run,
});

/** @slot empty - Optional content rendered when `hunks` and `annotations` are empty. */
export class ImpDiffView extends ImpElement {
  static readonly observedAttributes = ['mode', 'wrap', 'ignore-whitespace', 'show-blame', 'language', 'aria-label'] as const;

  declare private _on?: boolean;
  declare private _vac?: AbortController | undefined;
  declare private _ro?: ResizeObserver | undefined;
  declare private _vt?: Virtualizer | undefined;
  declare private _sc?: HTMLDivElement;
  declare private _box?: HTMLDivElement;
  declare private _top?: HTMLDivElement;
  declare private _bot?: HTMLDivElement;
  declare private _emp?: HTMLDivElement;
  private _wide = true;
  private _hs: readonly DiffViewHunk[] = [];
  private _bl: readonly DiffViewBlameSpan[] = [];
  private _as: readonly DiffViewAnnotation[] = [];
  private _ra: DiffViewAnnotationRenderer | null = null;
  private _ah = 0; private _st = 0; private _sx = 0;
  private _ca = true; private _cr = DEFAULT_CONTEXT_UNAVAILABLE_REASON;
  private _to: number | null = null; private _tn: number | null = null;
  private _rows: DiffViewRow[] = [];
  private _al: LRef | null = null; private _anc: LRef | null = null;
  private _sel: DiffViewSelection | null = null;
  private _exp = new Set<string>();
  private _els = new Map<string, HTMLDivElement>();
  private _am = new Map<string, AnnBox>();
  private _sl = new Map<string, HTMLElement>();

  get mode(): DiffViewMode { return nMode(this.getAttribute('mode')); }
  set mode(v: DiffViewMode) { sa(this, 'mode', nMode(v)); }
  get effectiveMode(): DiffViewMode { return this.mode === 'split' && this._wide ? 'split' : 'unified'; }
  get wrap(): boolean { return this.hasAttribute('wrap'); }
  set wrap(v: boolean) { ta(this, 'wrap', !!v); }
  get ignoreWhitespace(): boolean { return this.hasAttribute('ignore-whitespace'); }
  set ignoreWhitespace(v: boolean) { ta(this, 'ignore-whitespace', !!v); }
  get showBlame(): boolean { return this.hasAttribute('show-blame'); }
  set showBlame(v: boolean) { ta(this, 'show-blame', !!v); }
  get language(): string { return this.getAttribute('language') ?? ''; }
  set language(v: string) { v ? sa(this, 'language', v) : this.removeAttribute('language'); }
  get hunks(): readonly DiffViewHunk[] { return this._hs; }
  set hunks(v: readonly DiffViewHunk[]) { this._hs = arr(v); this._inv(true); }
  get blame(): readonly DiffViewBlameSpan[] { return this._bl; }
  set blame(v: readonly DiffViewBlameSpan[]) { this._bl = arr(v); this.showBlame ? this._inv(true) : this.bumpEpoch(); }
  get annotations(): readonly DiffViewAnnotation[] { return this._as; }
  set annotations(v: readonly DiffViewAnnotation[]) { this._as = arr(v); this._inv(false); }
  get renderAnnotation(): DiffViewAnnotationRenderer | null { return this._ra; }
  set renderAnnotation(fn: DiffViewAnnotationRenderer | null) { this._ra = typeof fn === 'function' ? fn : null; for (const e of this._am.values()) e.ann = null; this._inv(false); }
  get contextAvailable(): boolean { return this._ca; }
  set contextAvailable(v: boolean) { const x = !!v; if (this._ca !== x) { this._ca = x; this._inv(true); } }
  get contextUnavailableReason(): string { return this._cr; }
  set contextUnavailableReason(v: string) { const x = String(v || DEFAULT_CONTEXT_UNAVAILABLE_REASON); if (this._cr !== x) { this._cr = x; this._inv(true); } }
  get totalOldLines(): number | null { return this._to; }
  set totalOldLines(v: number | null) { const x = pInt(v); if (this._to !== x) { this._to = x; this._inv(true); } }
  get totalNewLines(): number | null { return this._tn; }
  set totalNewLines(v: number | null) { const x = pInt(v); if (this._tn !== x) { this._tn = x; this._inv(true); } }
  get selection(): DiffViewSelection | null { return this._sel; }
  set selection(v: DiffViewSelection | null) { this._setSel(v, false); }
  get activeHunkIndex(): number { return this._hs.length ? this._ah : -1; }
  get rowCount(): number { return this._rows.length; }
  get isVirtualized(): boolean { return !!this._vt; }

  protected override setup(signal: AbortSignal): void {
    const rec = this as unknown as Record<string, unknown>, opt = { signal }, d = this.ownerDocument;
    for (const k of Object.keys(this)) {
      if (k[0] !== '_' && Object.getOwnPropertyDescriptor(ImpDiffView.prototype, k)?.set) {
        const v = rec[k]; delete rec[k]; rec[k] = v;
      }
    }
    if (!this._sc) {
      const sc = (this._sc = el(d, 'div', 'imp-dv-scroll', { part: 'scroller' }));
      sc.tabIndex = 0; sa(sc, 'role', 'region');
      sa(this._top = el(d, 'div', 'imp-dv-spacer'), 'aria-hidden', 'true');
      sa(this._bot = el(d, 'div', 'imp-dv-spacer'), 'aria-hidden', 'true');
      sc.append(this._top, this._box = el(d, 'div', 'imp-dv-rows', { part: 'rows' }), this._bot);
      this.append(sc, this._emp = el(d, 'div', 'imp-dv-empty', { part: 'empty' }, 'No diff hunks to display.'));
    }
    const mq = d.defaultView?.matchMedia?.(`(min-width:${SPLIT_BREAKPOINT_PX}px)`);
    this._wide = mq ? mq.matches : true;
    mq?.addEventListener('change', () => {
      if (this._wide !== mq.matches) { this._wide = mq.matches; this.mode === 'split' ? this._inv(true) : this._chrome(); }
    }, opt);
    const sc = this._sc;
    sc.addEventListener('click', (e) => this._click(e), opt);
    sc.addEventListener('keydown', (e) => this._key(e), opt);
    sc.addEventListener('copy', (e) => this._copyEv(e), opt);
    sc.addEventListener('scroll', () => { this._st = sc.scrollTop; this._sx = sc.scrollLeft; }, { signal, passive: true });
    this._on = true;
    this._rebuild();
  }

  connectedMoveCallback(): void { /* moveBefore() safe */ }
  protected override teardown(): void { this._on = false; this._st = this._sx = 0; this._dropVt(); }

  override attributeChangedCallback(n: string, o: string | null, v: string | null): void {
    if (o === v || !this._on) return;
    if (n === 'wrap' || n === 'aria-label') { if (n !== 'wrap') this._chrome(); this.bumpEpoch(); } else this._inv(true);
  }

  focusHunk(target: number | string): boolean {
    const n = this._hs.length, i = typeof target === 'string' ? this._hIdx(target) : (Number.isInteger(target) ? target : -1);
    if (i < 0 || i >= n) return false;
    const h = this._hs[i]!;
    if (this._al?.hunk_id !== h.hunk_id) this._al = null;
    this._setH(i, true);
    this._scroll(this._rows.findIndex((r) => r.type === 'hunk' && r.hi === i), 'start');
    announce(`Hunk ${i + 1} of ${n}${h.header_symbol ? `, ${h.header_symbol}` : ''}`, 'polite', this.ownerDocument);
    return true;
  }

  scrollToLine(line: number, side: DiffViewSide = N): boolean {
    const ln = pInt(line), i = ln ? this._rows.findIndex((r) => rHas(r, side, ln)) : -1;
    return i >= 0 && (this._scroll(i, 'start'), true);
  }

  selectLines(sel: DiffViewSelection | null): void { this._setSel(sel, true); }

  openComment(o: DiffViewOpenCommentOptions = {}): boolean {
    const hid = o.hunk_id ?? this._hs[this._ah]?.hunk_id, h = this._hs[this._hIdx(hid ?? '')];
    if (!hid || !h) return false;
    let kind = o.kind, side: DiffViewSide | null = o.side === O || o.side === N ? o.side : null,
      a = pInt(o.start_line), b = pInt(o.end_line);
    if (kind !== 'hunk' && !a) {
      if (this._sel?.hunk_id === hid) { side ??= this._sel.side; a = this._sel.start_line; b = this._sel.end_line; }
      else if (this._al?.hunk_id === hid) { side ??= this._al.side; a = b = this._al.line; }
    }
    const isH = kind === 'hunk' || !a, lo = isH ? null : mn(a!, b ?? a!), hi = isH ? null : mx(a!, b ?? a!),
      sd = isH ? null : (side ?? N), k: DiffViewAnchorKind = isH ? 'hunk' : (kind ?? (hi! > lo! ? 'range' : 'line'));
    this.emit<DiffViewCommentOpenDetail>('imp-comment-open', {
      kind: k, hunk_id: hid, side: sd, line: k === 'line' ? lo : hi, start_line: lo, end_line: hi,
      quote: truncateUtf8Bytes(pick(h, sd, lo ?? 0, hi ?? 0).slice(0, 40).join('\n'), MAX_LINE_BYTES).text,
    });
    return true;
  }

  expandContext(gapIndex?: number, direction?: DiffViewExpandDirection): boolean {
    const hid = this._hs[this._ah]?.hunk_id,
      gaps = this._ca ? this._rows.filter((r): r is DiffGapRow => r.type === 'gap') : [],
      g = gapIndex !== undefined ? gaps[gapIndex] : (gaps.find((x) => x.next_hunk_id === hid || x.prev_hunk_id === hid) ?? gaps[0]),
      dir = g && (direction ?? (g.can.all ? 'all' : g.can.above ? 'above' : 'below'));
    if (!g || !dir || !g.can[dir]) return false;
    this.emit<DiffViewContextExpandDetail>('imp-context-expand', buildExpandDetail(g, dir));
    return true;
  }

  getAnnotationSlot(anchorId: string): HTMLElement | null {
    const ann = this._am.get(anchorId)?.ann ?? this._as.find((a) => a.id === anchorId);
    return ann ? (this._am.get(anchorId) ?? this._annBox(ann, false)).body : null;
  }

  getSelectedText(): string {
    const s = this._sel, h = s && this._hs[this._hIdx(s.hunk_id)];
    if (s) return h ? pick(h, s.side, s.start_line, s.end_line).join('\n') : '';
    return this._hs.flatMap((x) => x.lines.filter((l) => l.kind !== 'del').map((l) => l.text)).join('\n');
  }

  async copy(): Promise<boolean> {
    const sig = this.connectSignal, ok = await copyText(this.getSelectedText());
    if (ok && sig && !sig.aborted && this.isConnected) announce('Copied diff lines', 'polite', this.ownerDocument);
    return ok;
  }

  /** Registered via `ImpElement`'s `attachDrivable` hook on connect. */
  protected override drivable(): DrivableSpec<JsonObject> {
    const opts = () => ({ wrap: this.wrap, ignoreWhitespace: this.ignoreWhitespace, showBlame: this.showBlame }),
      mv = () => ({ mode: this.mode, effectiveMode: this.effectiveMode });
    return {
      kind: 'diff-view', label: () => this._label(),
      state: () => ({
        ...mv(), ...opts(), language: this.language,
        hunks: this._hs.length, rows: this._rows.length, virtualized: this.isVirtualized,
        contextAvailable: this._ca, activeHunk: this.activeHunkIndex,
        selection: this._sel && { ...this._sel }, annotations: this._as.length,
      }),
      commands: [
        cmd('diff_view.set_mode', 'Set unified or split mode', 'two-way', 'ui.layout', { mode: en('unified', 'split') }, (a) => {
          const p = this.mode; this.mode = a.mode as DiffViewMode;
          return { value: mv(), undo: () => { this.mode = p; } };
        }, ['mode']),
        cmd('diff_view.set_options', 'Set wrap, ignoreWhitespace, or showBlame', 'two-way', 'ui.layout', { wrap: B, ignoreWhitespace: B, showBlame: B }, (a) => {
          const p = opts();
          for (const k of Object.keys(p) as (keyof typeof p)[]) if (typeof a[k] === 'boolean') this[k] = a[k];
          return { value: opts(), undo: () => { Object.assign(this, p); } };
        }),
        cmd('diff_view.focus_hunk', 'Focus hunk by index, hunk_id, or delta', 'read', 'ui.navigate', { index: I, hunk_id: S, delta: I }, (a) =>
          this.focusHunk((a.hunk_id ?? a.index ?? mx(0, mn(this._hs.length - 1, this._ah + ((a.delta as number) ?? 1)))) as number | string)),
        cmd('diff_view.select_lines', 'Select or clear line range', 'two-way', 'ui.select', { ...RNG, clear: B }, (a) => {
          const p = this._sel, nx = a.clear ? null : nSel({ hunk_id: this._hs[this._ah]?.hunk_id ?? '', ...a } as DiffViewSelection);
          if (!a.clear && !nx) throw new Error('Invalid selection');
          this.selectLines(nx);
          return { value: this._sel && { ...this._sel }, undo: () => this.selectLines(p) };
        }),
        cmd('diff_view.open_comment', 'Open comment on line, range, or hunk', 'two-way', 'ui.select', { kind: en('line', 'range', 'hunk'), ...RNG }, (a) =>
          this.openComment(a as DiffViewOpenCommentOptions)),
        cmd('diff_view.expand_context', 'Expand hidden context lines', 'read', 'ui.navigate', { gap_index: { type: 'integer', minimum: 0 }, direction: en('above', 'below', 'all') }, (a) =>
          this.expandContext(a.gap_index as number | undefined, a.direction as DiffViewExpandDirection | undefined)),
        cmd('diff_view.copy', 'Copy diff lines', 'read', 'ui.clipboard', {}, () => this.copy()),
      ],
    };
  }

  private _label(): string { const l = this.language.trim(); return this.getAttribute('aria-label')?.trim() || (l ? `${l} diff view` : 'Diff view'); }
  private _hIdx(hid: string): number { return this._hs.findIndex((h) => h.hunk_id === hid); }
  private _inv(chg: boolean): void { if (chg) this._els.clear(); if (this._on) this._rebuild(); }
  private _dropVt(): void { this._ro?.disconnect(); this._vac?.abort(); this._ro = this._vac = this._vt = undefined; }
  private _syncH(hid: string, emit = true): void { const i = this._hIdx(hid); if (i >= 0 && i !== this._ah) emit ? this._setH(i, false) : (this._ah = i); }
  private _selTo(ref: LRef, ext: boolean, fb = ref): void {
    const a = ext && this._anc?.hunk_id === ref.hunk_id && this._anc.side === ref.side ? this._anc : (this._anc = fb);
    this._sel = { hunk_id: ref.hunk_id, side: ref.side, start_line: mn(a.line, ref.line), end_line: mx(a.line, ref.line) };
    this._al = ref; this._syncH(ref.hunk_id); this._marks(); this._emitSel();
  }

  private _setSel(v: DiffViewSelection | null, emit: boolean): void {
    const x = (this._sel = nSel(v));
    this._anc = x && { hunk_id: x.hunk_id, side: x.side, line: x.start_line };
    if (x) { this._al = { hunk_id: x.hunk_id, side: x.side, line: x.end_line }; this._syncH(x.hunk_id, emit); }
    this._marks();
    emit ? this._emitSel() : this.bumpEpoch();
  }

  private _chrome(): void {
    const eff = this.effectiveMode, empty = !this._rows.length;
    this.dataset.effectiveMode = eff;
    ta(this, 'data-mode-collapsed', this.mode === 'split' && eff === 'unified');
    ta(this, 'data-virtualized', !!this._vt);
    ta(this, 'data-empty', empty);
    this._emp!.hidden = !empty || !!slotChildren(this, 'empty').length;
    this._sc!.hidden = empty;
    sa(this._sc!, 'aria-label', this._label());
    let m = mx(1, this._to ?? 1, this._tn ?? 1);
    for (const h of this._hs) m = mx(m, nn(h.old_start) + nn(h.old_count), nn(h.new_start) + nn(h.new_count));
    this.style.setProperty('--_ln-ch', `${mx(2, `${m}`.length)}ch`);
  }

  private _rebuild(): void {
    const sc = this._sc!, d = this.ownerDocument, pt = this._st, pl = this._sx,
      ae = d.activeElement as HTMLElement | null, keep = inAnn(ae) && this.contains(ae);
    for (const ch of [...this.children]) {
      const id = ch.getAttribute('data-anchor-id');
      if (id && !ch.hasAttribute('data-part')) { this._sl.set(id, ch as HTMLElement); ch.remove(); }
    }
    this._rows = buildDiffRows(this._hs, { mode: this.effectiveMode, ignoreWhitespace: this.ignoreWhitespace, annotations: this._as, totalOldLines: this._to, totalNewLines: this._tn });
    this._ah = mx(0, mn(this._ah, this._hs.length - 1));
    if (this._al && !this._rows.some((r) => rHas(r, this._al!.side, this._al!.line, this._al!.hunk_id))) this._al = null;
    const live = new Set(this._as.map((a) => a.id));
    for (const [id, e] of this._am) if (!live.has(id)) { this._ro?.unobserve(e.row); this._am.delete(id); }
    const count = this._rows.length, keyFor = (i: number): string => this._rows[i]!.key;
    if (count > VIRTUALIZE_THRESHOLD) {
      if (this._vt) { this._chrome(); this._vt.setViewport(pt, sc.clientHeight); this._vt.setItems({ count, keyFor }); }
      else {
        const sig = (this._vac = new AbortController()).signal, w = d.defaultView,
          lh = parseFloat(w?.getComputedStyle(this._box!).lineHeight ?? '') || 20,
          vt = (this._vt = createVirtualizer({ count, estimateSize: mx(16, Math.round(lh)), keyFor, overscan: 8, signal: sig }));
        if (w?.ResizeObserver) {
          this._ro = new w.ResizeObserver((es) => {
            for (const e of es) {
              const k = (e.target as HTMLElement).dataset.rowKey, h = Math.round(e.borderBoxSize[0]?.blockSize ?? 0);
              if (k && h > 0) this._vt?.measureKey(k, h);
            }
          });
        }
        this._chrome();
        vt.attach(sc, { axis: 'y', signal: sig, onChange: (r) => this._paint(r) });
      }
    } else {
      this._dropVt();
      this._chrome();
      this._paint();
    }
    if (pt) sc.scrollTop = pt;
    if (pl) sc.scrollLeft = pl;
    if (keep && ae && d.activeElement !== ae && ae.isConnected) ae.focus({ preventScroll: true });
    this.bumpEpoch();
  }

  private _paint(rg?: VirtualRange): void {
    const vt = this._vt, box = this._box!;
    if (rg && vt) {
      // Pin the active annotation row from activeElement so focus survives even when the window is unfocused (no focusin).
      const ae = this.ownerDocument.activeElement,
        pk = [...this._am.values()].find((e) => e.row.contains(ae))?.row.dataset.rowKey ?? null;
      if (pk !== vt.pinnedKey) { vt.setPinnedKey(pk); return; }
    }
    this._top!.style.blockSize = `${rg?.offsetBefore ?? 0}px`;
    this._bot!.style.blockSize = `${rg?.offsetAfter ?? 0}px`;
    const next: HTMLElement[] = [], keys = new Set<string>(),
      add = (i: number, py: number | null): void => {
        const r = this._rows[i]; if (!r) return;
        if (r.type === 'annotation') {
          const row = this._annBox(r.ann, r.loose).row;
          row.dataset.rowKey = r.key;
          ta(row, 'data-pinned-offscreen', py !== null);
          row.style.setProperty('--_pin-y', `${py ?? 0}px`);
          this._ro?.observe(row); next.push(row); return;
        }
        keys.add(r.key);
        let n = this._els.get(r.key);
        if (!n) this._els.set(r.key, n = this._mkRow(r));
        next.push(n);
      };
    if (rg) for (const it of rg.items) add(it.index, it.index < rg.startIndex || it.index >= rg.endIndex ? it.start : null);
    else for (let i = 0; i < this._rows.length; i++) add(i, null);
    for (const k of this._els.keys()) if (!keys.has(k)) this._els.delete(k);
    const want = new Set(next), drop = (n: Node): Node | null => { const nx = n.nextSibling; (n as ChildNode).remove(); return nx; };
    let cur: Node | null = box.firstChild;
    for (const n of next) {
      while (cur && cur !== n && n.parentNode === box && !want.has(cur as HTMLElement)) cur = drop(cur);
      if (n === cur) cur = cur.nextSibling;
      else { moveChild(box, n, cur); if (cur && !want.has(cur as HTMLElement)) cur = drop(cur); }
    }
    while (cur) cur = drop(cur);
    this._marks();
  }

  private _annBox(ann: DiffViewAnnotation, loose: boolean): AnnBox {
    const d = this.ownerDocument;
    let e = this._am.get(ann.id);
    if (!e) {
      const row = el(d, 'div', 'imp-dv-ann', { part: 'annotation', anchorId: ann.id }),
        inn = el(d, 'div', 'imp-dv-ann-inner', { part: 'annotation-slot' }),
        body = el(d, 'div', 'imp-dv-ann-body', { part: 'annotation-body', anchorId: ann.id });
      sa(row, 'role', 'region'); inn.append(body); row.append(inn);
      this._am.set(ann.id, e = { row, body, node: null, ann: null });
    }
    ta(e.row, 'data-unanchored', loose);
    sa(e.row, 'aria-label', ann.label?.trim() || `Inline annotation ${ann.id}`);
    const setNode = (nx: HTMLElement | null): void => { if (nx !== e!.node) { nx ? e!.body.replaceChildren(nx) : e!.node?.remove(); e!.node = nx; } };
    if (this._ra) { if (e.ann !== ann) setNode(this._ra(ann, e.node)); }
    else if (ann.node) setNode(ann.node);
    else if (!e.body.firstChild && this._sl.has(ann.id)) setNode(this._sl.get(ann.id)!);
    e.ann = ann; return e;
  }

  private _mkRow(r: Exclude<DiffViewRow, AnnRow>): HTMLDivElement {
    const d = this.ownerDocument;
    if (r.type === 'gap') {
      const gi = `${r.gap_index}`, w = el(d, 'div', 'imp-dv-gap', { part: 'gap', gapIndex: gi }),
        inn = el(d, 'div', 'imp-dv-gap-inner'), acts = el(d, 'div', 'imp-dv-gap-actions'),
        ct = `${r.count} hidden line${r.count === 1 ? '' : 's'}`;
      ta(w, 'data-disabled', !this._ca);
      for (const [dir, lbl] of DIRS) {
        if (!r.can[dir]) continue;
        const b = btn(d, 'imp-dv-gap-btn', { part: 'expand-context', action: 'expand', gapIndex: gi, dir }, lbl);
        if (!this._ca) { b.disabled = true; b.title = this._cr; }
        acts.append(b);
      }
      inn.append(acts, el(d, 'span', 'imp-dv-gap-label', undefined, this._ca ? ct : `${ct} · ${this._cr}`));
      w.append(inn); return w;
    }
    if (r.type === 'hunk') {
      const w = el(d, 'div', 'imp-dv-hunk', { part: 'hunk-header', hunkId: r.hid, hunkIndex: `${r.hi}` }),
        inn = el(d, 'div', 'imp-dv-hunk-inner'),
        b = btn(d, 'imp-dv-hunk-comment', { part: 'hunk-comment', action: 'comment-hunk', hunkId: r.hid });
      ta(w, 'data-ws-only', r.ws);
      inn.append(el(d, 'span', 'imp-dv-hunk-range', undefined, r.rng));
      if (r.sym) { const sy = el(d, 'span', 'imp-dv-hunk-sym', undefined, r.sym); sa(sy, 'translate', 'no'); inn.append(sy); }
      sa(b, 'aria-label', `Comment on hunk ${r.rng}`); b.append(renderIconSvg(d, 'message-circle', 'sm'));
      inn.append(b); w.append(inn); return w;
    }
    if (r.type === 'unified') { const w = el(d, 'div', 'imp-dv-line', { part: 'line' }); this._fill(w, (r.n ?? r.o)!, null); return w; }
    const w = el(d, 'div', 'imp-dv-split', { part: 'split-row', hunkId: r.hid });
    for (const sd of SIDES) {
      const p = el(d, 'div', 'imp-dv-cell', { part: 'cell', side: sd }), c = sd === O ? r.o : r.n;
      c ? this._fill(p, c, sd) : (p.dataset.kind = 'empty', sa(p, 'aria-hidden', 'true'));
      w.append(p);
    }
    return w;
  }

  private _fill(host: HTMLDivElement, c: Cell, ss: DiffViewSide | null): void {
    const d = this.ownerDocument, l = c.l, [glyph, kLbl] = K_META[c.kind], ds = host.dataset;
    Object.assign(ds, { kind: c.kind, hunkId: c.hid });
    if (c.ol) ds.oldLine = `${c.ol}`;
    if (c.nl) ds.newLine = `${c.nl}`;
    if (this.showBlame) host.append(this._blame(c, ss));
    for (const sd of ss ? [ss] : SIDES) {
      const ln = cLn(c, sd);
      if (!ln) { const p = el(d, 'span', 'imp-dv-ln imp-dv-ln-empty', { part: 'line-number', side: sd }); sa(p, 'aria-hidden', 'true'); host.append(p); }
      else {
        const b = btn(d, 'imp-dv-ln', { part: 'line-number', action: 'select-line', hunkId: c.hid, side: sd, line: `${ln}` });
        sa(b, 'aria-label', `${kLbl} ${sd} line ${ln}`);
        host.append(b);
      }
    }
    const pr = cRef(c, ss ?? undefined)!,
      ab = btn(d, 'imp-dv-add-btn', { part: 'line-comment', action: 'comment-line', hunkId: pr.hunk_id, side: pr.side, line: `${pr.line}` }),
      mk = el(d, 'span', 'imp-dv-mark', { part: 'marker', mark: glyph }),
      cw = el(d, 'div', 'imp-dv-code-wrap'),
      code = el(d, 'span', 'imp-dv-code', { part: 'code', ...(ss && { side: ss }) }),
      exp = this._exp.has(c.k),
      tr = truncateUtf8Bytes(l.text, exp ? MAX_EXPANDED_LINE_BYTES : MAX_LINE_BYTES),
      over = tr.byteLength > MAX_LINE_BYTES, tot = mx(tr.byteLength, nn(l.full_bytes)),
      spans = c.kind === 'context' ? null : l.spans?.length ? l.spans
        : c.pr ? (c.pr[2] === undefined ? (c.pr[2] = computeIntralineSpans(c.pr[0], c.pr[1], this.ignoreWhitespace)) : c.pr[2])?.[c.kind === 'del' ? 'oldSpans' : 'newSpans'] : null,
      tag = c.kind === 'add' ? 'ins' : 'del';
    sa(ab, 'aria-label', `Comment on ${pr.side} line ${pr.line}`);
    sa(mk, 'role', 'img'); sa(mk, 'aria-label', `${kLbl} line`); sa(code, 'translate', 'no');
    for (const run of mergeTokensAndSpans(tr.text, tokenizeLine(tr.text, this.language), spans)) {
      const dst = run.changed ? el(d, tag, `imp-dv-${tag}`) : code;
      for (const tk of run.tokens) dst.append(tk.kind === 'plain' ? tk.text : el(d, 'span', `imp-tok-${tk.kind}`, { tok: tk.kind }, tk.text));
      if (dst !== code) code.append(dst);
    }
    cw.append(code);
    if (over || l.truncated) {
      const bar = el(d, 'span', 'imp-dv-trunc', { part: 'truncation' }), col = exp && over,
        b = btn(d, 'imp-dv-trunc-btn', { part: 'toggle-line', action: 'toggle-line', cellKey: c.k }, col ? 'Collapse line' : 'Show full line');
      if (tr.truncated || (l.truncated && !over)) bar.append(el(d, 'span', 'imp-dv-trunc-note', undefined, exp && tr.truncated ? `… Capped at ${fmtB(MAX_EXPANDED_LINE_BYTES)}` : '…'));
      if (tot && !col) sa(b, 'aria-label', `Show full line (${b.title = fmtB(tot)})`);
      bar.append(b); cw.append(bar);
    }
    host.append(ab, mk, cw);
  }

  private _blame(c: Cell, ss: DiffViewSide | null): HTMLSpanElement {
    const b = el(this.ownerDocument, 'span', 'imp-dv-blame', { part: 'blame' }),
      hit = (sd: DiffViewSide): DiffViewBlameSpan | undefined => { const ln = cLn(c, sd); return ln ? this._bl.find((p) => nSide(p.side) === sd && ln >= p.start && ln <= p.end) : undefined; },
      sp = hit(ss ?? (c.kind === 'del' ? O : N)) ?? (!ss && c.kind === 'context' ? hit(O) : undefined);
    if (!sp) { sa(b, 'aria-hidden', 'true'); return b; }
    const sd = nSide(sp.side), ln = cLn(c, sd), h = this._hs[c.hi],
      full = `${sp.commit} · ${sp.author}${fin(sp.author_time_ms) ? ` · ${formatDate(sp.author_time_ms!, { style: 'short' })}` : ''}${sp.summary ? ` — ${sp.summary}` : ''}`;
    sa(b, 'role', 'note'); sa(b, 'aria-label', b.title = full);
    if (ln === sp.start || (ln && ln <= (sd === O ? h!.old_start : h!.new_start))) b.dataset.blame = sp.label?.trim() || `${sp.commit.slice(0, 7)} ${sp.author}`.trim();
    return b;
  }

  private _first(): LRef | null {
    const hid = this._hs[this._ah]?.hunk_id;
    return rRef(this._rows.find((r) => isL(r) && r.hid === hid) ?? this._rows.find(isL));
  }

  private _marks(): void {
    if (!this._box) return;
    const sel = this._sel, act = this._al ?? this._first(),
      sync = (h: HTMLElement, ss: DiffViewSide | null): void => {
        const ds = h.dataset, hid = ds.hunkId; if (!hid) return;
        const lnOf = (sd: DiffViewSide): number | null => +(sd === O ? ds.oldLine! : ds.newLine!) || null,
          isA = !!(act && act.hunk_id === hid && (!ss || act.side === ss) && act.line === lnOf(act.side));
        ta(h, 'data-selected', (ss ? [ss] : SIDES).some((sd) => inSel(sel, hid, sd, lnOf(sd))));
        for (const ch of h.children as unknown as HTMLElement[]) {
          const a = ch.dataset.action, sd = ch.dataset.side as DiffViewSide;
          if (a === 'select-line') { sa(ch, 'aria-pressed', `${inSel(sel, hid, sd, +ch.dataset.line!)}`); sa(ch, 'tabindex', isA && act?.side === sd ? '0' : '-1'); }
          else if (a === 'comment-line') sa(ch, 'tabindex', isA ? '0' : '-1');
        }
      };
    for (const r of this._box.children as unknown as HTMLElement[]) {
      const p = r.dataset.part;
      if (p === 'hunk-header') ta(r, 'data-active', +r.dataset.hunkIndex! === this._ah);
      else if (p === 'line') sync(r, null);
      else if (p === 'split-row') for (const c of r.children as unknown as HTMLElement[]) sync(c, c.dataset.side as DiffViewSide);
    }
  }

  private _setH(i: number, force: boolean): void {
    const chg = i !== this._ah, h = this._hs[i]!;
    this._ah = i; this._marks();
    if (chg || force) {
      this.emit<DiffViewHunkFocusDetail>('imp-hunk-focus', { hunk_id: h.hunk_id, index: i, total: this._hs.length, header_symbol: h.header_symbol?.trim() || null });
      this.bumpEpoch();
    }
  }

  private _emitSel(): void {
    const x = this._sel;
    this.emit<DiffViewLineSelectDetail>('imp-line-select', { selection: x && { ...x }, hunk_id: x?.hunk_id ?? null, side: x?.side ?? null, start_line: x?.start_line ?? null, end_line: x?.end_line ?? null });
    this.bumpEpoch();
  }

  private _scroll(i: number, align: 'start' | 'nearest'): void {
    if (i >= 0) this._vt ? this._vt.scrollToIndex(i, { align }) : this._box?.children[i]?.scrollIntoView?.({ block: align });
  }

  private _click(ev: MouseEvent): void {
    const t = ev.target as Element | null;
    if (!t || inAnn(t)) return;
    const b = t.closest<HTMLElement>('[data-action],[data-part="hunk-header"]');
    if (!b || !this.contains(b)) return;
    const ds = b.dataset, a = ds.action, hid = ds.hunkId!, sd = ds.side as DiffViewSide, ln = +ds.line!;
    if (!a) this._setH(+ds.hunkIndex!, true);
    else if (a === 'expand') this.expandContext(+ds.gapIndex!, ds.dir as DiffViewExpandDirection);
    else if (a === 'select-line') this._selTo({ hunk_id: hid, side: sd, line: ln }, ev.shiftKey);
    else if (a === 'comment-line') {
      const x = this._sel, pd = b.parentElement?.dataset, ol = pd?.part === 'line' ? (+pd.oldLine! || null) : null,
        rng = x && x.end_line > x.start_line && (inSel(x, hid, sd, ln) || inSel(x, hid, O, ol));
      this.openComment(rng ? { kind: 'range', ...x } : { kind: 'line', hunk_id: hid, side: sd, start_line: ln, end_line: ln });
    } else if (a === 'comment-hunk') { this._syncH(hid); this.openComment({ kind: 'hunk', hunk_id: hid }); }
    else if (a === 'toggle-line') {
      const r = this._rows.find((x): x is LineRow => isL(x) && (x.o?.k === ds.cellKey || x.n?.k === ds.cellKey)),
        c = r && (r.o?.k === ds.cellKey ? r.o : r.n);
      if (!r || !c) return;
      const lb = truncateUtf8Bytes(c.l.text, MAX_LINE_BYTES).byteLength, over = lb > MAX_LINE_BYTES,
        expanded = !over || !this._exp.has(c.k), pr = cRef(c)!;
      expanded ? this._exp.add(c.k) : this._exp.delete(c.k);
      if (over) { this._els.delete(r.key); this._paint(this._vt?.range()); }
      this.emit<DiffViewLineExpandDetail>('imp-line-expand', { hunk_id: c.hid, side: pr.side, line: pr.line, old_line: c.ol, new_line: c.nl, full_bytes: mx(lb, nn(c.l.full_bytes)), expanded, server_truncated: !!c.l.truncated });
      this.bumpEpoch();
    }
  }

  private _key(ev: KeyboardEvent): void {
    const t = ev.target as HTMLElement | null, k = ev.key;
    if (ev.defaultPrevented || ev.ctrlKey || ev.metaKey || ev.altKey || inAnn(t) || isEditableElement(t) || hasOpenOverlay(this.ownerDocument)) return;
    if ((k === 'j' || k === 'k') && this._hs.length) { ev.preventDefault(); this.focusHunk(mx(0, mn(this._hs.length - 1, this._ah + (k === 'j' ? 1 : -1)))); }
    else if (k === 'c' ? this.openComment() : k === 'e' && this.expandContext()) ev.preventDefault();
    else if (k === 'Escape' && this._sel) { ev.preventDefault(); this.selectLines(null); }
    else if (k === 'ArrowDown' || k === 'ArrowUp') {
      const cur = this._al ?? this._first(); if (!cur) return;
      const dt = k === 'ArrowDown' ? 1 : -1, ext = ev.shiftKey;
      for (let i = this._rows.findIndex((r) => rHas(r, cur.side, cur.line, cur.hunk_id)) + dt; i >= 0 && i < this._rows.length; i += dt) {
        const ref = rRef(this._rows[i]!, ext ? cur.side : undefined);
        if (!ref || (ext && (ref.hunk_id !== cur.hunk_id || ref.side !== cur.side))) continue;
        ev.preventDefault();
        this._scroll(i, 'nearest');
        ext ? this._selTo(ref, true, cur) : (this._al = ref, this._syncH(ref.hunk_id), this._marks());
        if (t?.dataset?.action === 'select-line') this._box?.querySelector<HTMLElement>('[data-action="select-line"][tabindex="0"]')?.focus({ preventScroll: true });
        return;
      }
    }
  }

  private _copyEv(ev: ClipboardEvent): void {
    const d = this.ownerDocument, sel = d.defaultView?.getSelection?.(), t = ev.target as Element | null;
    if (!sel || sel.isCollapsed || !sel.rangeCount || !ev.clipboardData || inAnn(t) || isEditableElement(t)) return;
    const rg = sel.getRangeAt(0), toEl = (n: Node): Element | null => n.nodeType === 1 ? n as Element : n.parentElement,
      se = toEl(rg.startContainer), ee = toEl(rg.endContainer);
    if (inAnn(se) || inAnn(ee)) return;
    const sideOf = (e: Element | null): string | undefined => e?.closest<HTMLElement>('.imp-dv-cell')?.dataset.side,
      s1 = sideOf(se), only = s1 && s1 === sideOf(ee) ? s1 : null, out: string[] = [];
    for (const code of this._box!.querySelectorAll<HTMLElement>('[data-part="code"]')) {
      if (inAnn(code) || (only && code.dataset.side !== only) || !rg.intersectsNode(code)) continue;
      const sub = d.createRange(); sub.selectNodeContents(code);
      if (rg.compareBoundaryPoints(0 /* START_TO_START */, sub) > 0) sub.setStart(rg.startContainer, rg.startOffset);
      if (rg.compareBoundaryPoints(2 /* END_TO_END */, sub) < 0) sub.setEnd(rg.endContainer, rg.endOffset);
      if (!sub.collapsed || !code.textContent) out.push(sub.toString());
    }
    if (out.length) { ev.clipboardData.setData('text/plain', out.join('\n')); ev.preventDefault(); }
  }
}

export function defineDiffView(): void { defineComponent(IMP_DIFF_VIEW_TAG, ImpDiffView); }
defineDiffView();
