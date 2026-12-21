// <imp-markdown> — Sanitized zero-dep GFM renderer w/ @scope donut, isSafeUrl & prefix-stable streaming (ui/SPEC.md §7.3 #27).
import { isSafeUrl } from '../core/format';
import { type ImpCodeBlock, defineCodeBlock } from './code_block';
import { type IconName, renderIconSvg } from './icon';

export type MdAlign = 'start' | 'center' | 'end';
export type MdAlertKind = 'note' | 'tip' | 'important' | 'warning' | 'caution';
export interface MdListItem {
  readonly text: string;
  readonly task: boolean | null;
  readonly inProgress?: boolean;
  readonly children?: readonly MdBlock[];
}
export type MdBlock =
  | { readonly kind: 'h'; readonly sig: string; readonly level: 1 | 2 | 3 | 4 | 5 | 6; readonly text: string }
  | { readonly kind: 'p'; readonly sig: string; readonly text: string }
  | { readonly kind: 'hr'; readonly sig: string }
  | { readonly kind: 'code'; readonly sig: string; readonly lang: string; readonly code: string; readonly open: boolean }
  | { readonly kind: 'embed'; readonly sig: string; readonly url: string; readonly title: string }
  | { readonly kind: 'quote'; readonly sig: string; readonly inner: string; readonly alert?: MdAlertKind }
  | { readonly kind: 'list'; readonly sig: string; readonly ordered: boolean; readonly start: number; readonly loose?: boolean; readonly items: readonly MdListItem[] }
  | { readonly kind: 'table'; readonly sig: string; readonly head: readonly string[]; readonly align: readonly MdAlign[]; readonly rows: readonly (readonly string[])[] };

const MAX_BLOCK_DEPTH = 12;
const MAX_INLINE_DEPTH = 8;
const ENT: Readonly<Record<string, string>> = { amp: '&', lt: '<', gt: '>', quot: '"', apos: "'", colon: ':', tab: '\t', newline: '\n' };
const decodeEnt = (s: string): string => s.replace(/&(?:#0*(\d{1,7});?|#[xX]0*([\da-fA-F]{1,6});?|([a-zA-Z]+);)/g, (m, d, x, n) => {
  if (d || x) { const cp = Number.parseInt(d ?? x, d ? 10 : 16); return cp > 0 && cp <= 0x10ffff ? String.fromCodePoint(cp) : '\0'; }
  const k = String(n).toLowerCase(); return Object.hasOwn(ENT, k) ? ENT[k]! : m;
});

export function sanitizeMarkdownUrl(raw: string, forImage = false): string | null {
  if (typeof raw !== 'string') return null;
  const decoded = decodeEnt(raw).trim();
  if (!decoded || !isSafeUrl(decoded)) return null;
  return forImage && (/^mailto:/i.test(decoded) || decoded.startsWith('#')) ? null : decoded;
}

const isExt = (u: string): boolean => /^https?:/i.test(u);
const HR_RE = /^ {0,3}(?:(\*[ \t]*){3,}|(-[ \t]*){3,}|(_[ \t]*){3,})$/;
const ATX_RE = /^ {0,3}(#{1,6})(?:[ \t]+|$)(.*?)(?:[ \t]+#+[ \t]*)?$/;
const FENCE_RE = /^( {0,3})(`{3,}|~{3,})(.*)$/;
const LIST_RE = /^( {0,3})(?:([-*+\u2022])|(\d{1,9})[.)])[ \t]+(.*)$/;
const TASK_RE = /^\[([ xX~])\](?:[ \t]+([\s\S]*)|$)/;
const ALERT_RE = /^\[!(NOTE|TIP|IMPORTANT|WARNING|CAUTION)\](?:[ \t]+(.*))?$/i;
const AUTOLINK_RE = /^<(https?:\/\/[^\s<>]+|mailto:[^\s<>]+)>/i;
const BARE_URL_RE = /^https?:\/\/[^\s<>]+/i;
const URL_PRE_RE = /[\s([{:>'"*~_]/;
const ESC_PUNCT_RE = /[!"#$%&'()*+,\-./:;<=>?@[\\\]^_`{|}~]/;
const CELL_BR_RE = /^<br[ \t]*\/?>/i;

const openFence = (l: string): RegExpExecArray | null => {
  const m = FENCE_RE.exec(l);
  return m && !(m[2]![0] === '`' && m[3]!.includes('`')) ? m : null;
};
const closesFence = (l: string, ch: string, len: number): boolean => {
  const t = l.replace(/^ {0,3}/, '').replace(/[ \t]+$/, '');
  return t.length >= len && !t.replaceAll(ch, '');
};
const isListStart = (l: string): RegExpExecArray | null => (HR_RE.test(l) ? null : LIST_RE.exec(l));

function indentCols(line: string): number {
  let col = 0;
  for (let i = 0; i < line.length; i++) {
    const c = line[i];
    if (c === ' ') col++;
    else if (c === '\t') col += 4 - (col % 4);
    else break;
  }
  return col;
}

function stripIndent(line: string, cols: number): string {
  if (cols <= 0 || !line) return line;
  let col = 0, i = 0;
  while (i < line.length && col < cols) {
    const c = line[i];
    if (c === ' ') { col++; i++; }
    else if (c === '\t') { col += 4 - (col % 4); i++; }
    else break;
  }
  return col > cols ? ' '.repeat(col - cols) + line.slice(i) : line.slice(i);
}

/** Finds the start index of the next backtick run of exact length `tlen`, or `-1`. */
function findCodeSpanEnd(s: string, from: number, tlen: number): number {
  let p = from;
  while (p < s.length) {
    const idx = s.indexOf('`', p);
    if (idx < 0) return -1;
    let end = idx;
    while (end < s.length && s[end] === '`') end++;
    if (end - idx === tlen) return idx;
    p = end;
  }
  return -1;
}

function splitCells(row: string): string[] {
  const s = row.trim().replace(/^\|/, '').replace(/(\\*)\|$/, (m, bs: string) => (bs.length % 2 ? m : bs));
  const cells: string[] = [];
  let cur = '';
  for (let i = 0; i < s.length; i++) {
    const c = s[i]!;
    if (c === '\\' && (s[i + 1] === '|' || s[i + 1] === '\\')) { cur += s[++i]!; continue; }
    if (c === '`') {
      let k = i; while (k < s.length && s[k] === '`') k++;
      const tlen = k - i, end = findCodeSpanEnd(s, k, tlen);
      if (end >= 0) {
        cur += s.slice(i, end + tlen).replace(/\\\|/g, '|');
        i = end + tlen - 1;
        continue;
      }
      cur += s.slice(i, k); i = k - 1; continue;
    }
    if (c === '|') { cells.push(cur.trim()); cur = ''; } else cur += c;
  }
  cells.push(cur.trim());
  return cells;
}

function parseDelim(line: string, cols: number): MdAlign[] | null {
  if (!cols || !line.includes('|') || !line.includes('-')) return null;
  const cs = splitCells(line);
  return cs.length === cols && cs.every((c) => /^:?-{1,}:?$/.test(c))
    ? cs.map((c): MdAlign => c.startsWith(':') && c.endsWith(':') ? 'center' : c.endsWith(':') ? 'end' : 'start') : null;
}

function parseList(
  lines: readonly string[],
  startIdx: number,
  first: RegExpExecArray,
  streaming: boolean,
  depth: number,
): { readonly block: Extract<MdBlock, { kind: 'list' }>; readonly next: number } {
  const n = lines.length;
  const ordered = first[3] !== undefined;
  const start = ordered ? Number(first[3]) : 1;
  const items: MdListItem[] = [];
  let loose = false;
  let i = startIdx;

  while (i < n) {
    const cur = isListStart(lines[i]!);
    if (!cur || (cur[3] !== undefined) !== ordered) break;
    const baseIndent = cur[1]!.length;
    const minChild = baseIndent + 2;
    const rawHead = cur[4]!;
    const cont: string[] = [];
    let inFence: { ch: string; len: number; indent: number } | null = null;
    i++;

    while (i < n) {
      const ln = lines[i]!;
      if (!ln.trim()) {
        if (inFence) { cont.push(''); i++; continue; }
        let bEnd = i;
        while (bEnd < n && !lines[bEnd]!.trim()) bEnd++;
        if (bEnd < n && indentCols(lines[bEnd]!) >= minChild) {
          loose = true;
          while (i < bEnd) { cont.push(''); i++; }
          continue;
        }
        const nextList = bEnd < n ? isListStart(lines[bEnd]!) : null;
        if (nextList && (nextList[3] !== undefined) === ordered) {
          loose = true;
          i = bEnd;
        }
        break;
      }
      const ind = indentCols(ln);
      if (ind < minChild) break;
      if (inFence) {
        if (closesFence(stripIndent(ln, Math.min(ind, inFence.indent)), inFence.ch, inFence.len)) inFence = null;
      } else {
        const fm = openFence(stripIndent(ln, ind));
        if (fm) inFence = { ch: fm[2]![0]!, len: fm[2]!.length, indent: ind };
      }
      cont.push(ln);
      i++;
    }

    const tm = TASK_RE.exec(rawHead);
    const mark = tm ? tm[1]!.toLowerCase() : '';
    const task: boolean | null = tm ? mark === 'x' : null;
    const inProgress = mark === '~';
    const headText = tm ? (tm[2] ?? '') : rawHead;

    while (cont.length && !cont[cont.length - 1]!.trim()) cont.pop();
    if (!cont.length) {
      items.push({ task, text: headText, ...(inProgress ? { inProgress: true } : {}) });
      continue;
    }

    let minNonBlank = Number.POSITIVE_INFINITY;
    for (const cl of cont) if (cl.trim()) minNonBlank = Math.min(minNonBlank, indentCols(cl));
    const stripCol = Number.isFinite(minNonBlank) ? minNonBlank : minChild;
    const dedented = cont.map((cl) => (cl.trim() ? stripIndent(cl, stripCol) : ''));

    if (depth >= MAX_BLOCK_DEPTH) {
      const flat = [headText, ...dedented].filter((x, idx) => idx > 0 || x.length > 0).join('\n');
      items.push({ task, text: flat, ...(inProgress ? { inProgress: true } : {}) });
      continue;
    }

    const itemStreaming = streaming && i === n;
    const sub = parseMarkdownBlocks([headText, ...dedented].join('\n'), itemStreaming, depth + 1);
    if (sub[0]?.kind === 'p') {
      const rest = sub.slice(1);
      items.push({
        task,
        text: sub[0].text,
        ...(inProgress ? { inProgress: true } : {}),
        ...(rest.length ? { children: rest } : {}),
      });
    } else {
      items.push({
        task,
        text: '',
        ...(inProgress ? { inProgress: true } : {}),
        ...(sub.length ? { children: sub } : {}),
      });
    }
  }

  const sigItems = items.map((x) => {
    const cs = x.children ? x.children.map((c) => c.sig).join('\x1d') : '';
    return `${x.task}:${x.inProgress ? 1 : 0}:${x.text}\x1c${cs}`;
  }).join('\x1e');
  const block: Extract<MdBlock, { kind: 'list' }> = {
    kind: 'list',
    sig: `L:${ordered ? start : 'u'}:${loose ? 1 : 0}\0${sigItems}`,
    ordered,
    start,
    ...(loose ? { loose: true } : {}),
    items,
  };
  return { block, next: i };
}

export function parseMarkdownBlocks(src: string, streaming = false, depth = 0): readonly MdBlock[] {
  const norm = (typeof src === 'string' ? src : '').replace(/\r\n?/g, '\n');
  if (!norm) return [];
  const lines = norm.split('\n'), n = lines.length, out: MdBlock[] = [];
  for (let i = 0; i < n; ) {
    const line = lines[i]!;
    if (!line.trim()) { i++; continue; }
    if (streaming && i === n - 1 && /^ {0,3}(?:`{1,2}|~{1,2})$/.test(line)) break;
    const fm = openFence(line);
    if (fm) {
      const fIndent = fm[1]!.length, ch = fm[2]![0]!, len = fm[2]!.length, body: string[] = [];
      let j = i + 1, closed = false;
      while (j < n) {
        if (closesFence(lines[j]!, ch, len)) { closed = true; j++; break; }
        body.push(fIndent > 0 ? stripIndent(lines[j]!, fIndent) : lines[j]!);
        j++;
      }
      if (streaming && !closed && i === n - 1) break;
      const [tag = '', ...rest] = fm[3]!.trim().split(/\s+/), code = body.join('\n'), open = streaming && !closed;
      if (tag.toLowerCase() === 'embed') {
        if (open) break;
        const url = (rest[0] ?? body[0] ?? '').trim(), title = rest.slice(1).join(' ').trim();
        out.push({ kind: 'embed', sig: `E:${url}\0${title}`, url, title });
      } else out.push({ kind: 'code', sig: `C:${tag}\0${open ? 1 : 0}\0${code}`, lang: tag, code, open });
      i = j; continue;
    }
    const hm = ATX_RE.exec(line);
    if (hm) { const level = hm[1]!.length as 1 | 2 | 3 | 4 | 5 | 6; out.push({ kind: 'h', sig: `H${level}:${hm[2]!}`, level, text: hm[2]! }); i++; continue; }
    if (HR_RE.test(line)) { out.push({ kind: 'hr', sig: 'HR' }); i++; continue; }
    if (/^ {0,3}>/.test(line)) {
      const q: string[] = [];
      let alert: MdAlertKind | undefined;
      while (i < n && /^ {0,3}>/.test(lines[i]!)) {
        const stripped = lines[i]!.replace(/^ {0,3}> ?/, '');
        const am = ALERT_RE.exec(stripped.trim());
        if (q.length === 0 && alert === undefined && am) {
          alert = am[1]!.toLowerCase() as MdAlertKind;
          if (am[2]?.trim()) q.push(am[2].trim());
          i++;
          continue;
        }
        if ((q.length > 0 || alert !== undefined) && am) break;
        q.push(stripped);
        i++;
      }
      const inner = q.join('\n');
      out.push({ kind: 'quote', sig: `Q:${alert ?? ''}\0${inner}`, inner, ...(alert ? { alert } : {}) });
      continue;
    }
    if (line.includes('|') && i + 1 < n) {
      const head = splitCells(line), align = parseDelim(lines[i + 1]!, head.length);
      if (align) {
        const rows: string[][] = []; i += 2;
        while (i < n) {
          const rl = lines[i]!;
          if (!rl.trim() || !rl.includes('|') || openFence(rl) || ATX_RE.test(rl) || /^ {0,3}>/.test(rl)) break;
          const r = splitCells(rl);
          rows.push(head.map((_, k) => r[k] ?? ''));
          i++;
        }
        out.push({ kind: 'table', sig: `T:${head.join('\x1f')}\0${align.join(',')}\0${rows.map((r) => r.join('\x1f')).join('\n')}`, head, align, rows });
        continue;
      }
    }
    const lm = isListStart(line);
    if (lm) {
      const parsed = parseList(lines, i, lm, streaming, depth);
      out.push(parsed.block);
      i = parsed.next;
      continue;
    }
    const para: string[] = [line]; i++;
    while (i < n) {
      const nx = lines[i]!; if (!nx.trim()) break;
      // Require >= 2 underline chars (and >= 3 on a trailing streaming line) so `Intro:\n-` never flashes as <h2>.
      const setextRe = streaming && i === n - 1 ? /^ {0,3}(?:={3,}|-{3,})[ \t]*$/ : /^ {0,3}(?:={2,}|-{2,})[ \t]*$/;
      if (para.length === 1 && setextRe.test(nx)) {
        const lvl = (nx.trim()[0] === '=' ? 1 : 2) as 1 | 2, t = line.trim();
        out.push({ kind: 'h', sig: `H${lvl}:${t}`, level: lvl, text: t }); para.length = 0; i++; break;
      }
      if (openFence(nx) || ATX_RE.test(nx) || HR_RE.test(nx) || /^ {0,3}>/.test(nx) || isListStart(nx)) break;
      if (nx.includes('|') && i + 1 < n && parseDelim(lines[i + 1]!, splitCells(nx).length)) break;
      para.push(nx); i++;
    }
    if (para.length) { const text = para.join('\n'); out.push({ kind: 'p', sig: `P:${text}`, text }); }
  }
  return out;
}

function readDest(s: string, p: number): { url: string; title: string; end: number } | null {
  const n = s.length; let i = p, url = '', title = '';
  while (i < n && (s[i] === ' ' || s[i] === '\t')) i++;
  if (s[i] === '<') {
    const e = s.indexOf('>', i + 1);
    if (e < 0) return null;
    url = s.slice(i + 1, e);
    if (url.includes('\n')) return null;
    i = e + 1;
  } else {
    for (let d = 0; i < n && s[i] !== ' ' && s[i] !== '\t' && s[i] !== '\n'; i++) {
      if (s[i] === '\\' && i + 1 < n && s[i + 1] !== '\n') { url += s[++i]; continue; }
      if (s[i] === '(') d++; else if (s[i] === ')') { if (!d) break; d--; }
      url += s[i];
    }
  }
  while (i < n && (s[i] === ' ' || s[i] === '\t')) i++;
  if (s[i] === '"' || s[i] === "'") {
    const q = s[i]!; i++;
    let closed = false;
    while (i < n) {
      if (s[i] === '\\' && i + 1 < n) { title += s[++i]; i++; continue; }
      if (s[i] === q) { closed = true; i++; break; }
      title += s[i++];
    }
    if (!closed) return null;
    while (i < n && (s[i] === ' ' || s[i] === '\t')) i++;
  }
  return s[i] === ')' ? { url, title, end: i + 1 } : null;
}

function closeBracket(s: string, open: number): number {
  for (let i = open + 1, d = 1; i < s.length; i++) {
    const c = s[i]!;
    if (c === '\\') { i++; continue; }
    if (c === '`') {
      let k = i; while (k < s.length && s[k] === '`') k++;
      const end = findCodeSpanEnd(s, k, k - i);
      i = end >= 0 ? end + (k - i) - 1 : k - 1;
      continue;
    }
    if (c === '[') d++; else if (c === ']' && !--d) return i;
  }
  return -1;
}

function countChar(s: string, ch: string): number {
  let c = 0;
  for (let i = 0; i < s.length; i++) if (s[i] === ch) c++;
  return c;
}

function matchBareUrl(s: string, i: number): string | null {
  const um = BARE_URL_RE.exec(s.slice(i));
  if (!um) return null;
  let raw = um[0];
  const underLead = i > 0 && s[i - 1] === '_';
  while (
    /[.,;:!?'"*~]$/.test(raw)
    || (underLead && raw.endsWith('_'))
    || (raw.endsWith(')') && countChar(raw, '(') < countChar(raw, ')'))
    || (raw.endsWith(']') && countChar(raw, '[') < countChar(raw, ']'))
  ) raw = raw.slice(0, -1);
  return /^https?:\/\/./i.test(raw) ? raw : null;
}

/** Finds a matching closing emphasis/strikethrough delimiter while skipping escapes, code spans, and links/URLs. */
function findInlineClose(s: string, start: number, ch: string, mlen: number): number {
  if (s.indexOf(ch, start) < 0) return -1;
  const n = s.length, isUnder = ch === '_', isTilde = ch === '~';
  for (let j = start; j < n; ) {
    const cj = s[j]!;
    if (cj === '\\' && j + 1 < n) { j += 2; continue; }
    if (cj === '`') {
      let k = j; while (k < n && s[k] === '`') k++;
      const end = findCodeSpanEnd(s, k, k - j);
      j = end >= 0 ? end + (k - j) : k;
      continue;
    }
    if (cj === '[' || (cj === '!' && s[j + 1] === '[')) {
      const bo = cj === '!' ? j + 1 : j, bc = closeBracket(s, bo);
      const dest = bc >= 0 && s[bc + 1] === '(' ? readDest(s, bc + 2) : null;
      if (dest) { j = dest.end; continue; }
    }
    if (cj === '<') {
      const am = AUTOLINK_RE.exec(s.slice(j));
      if (am) { j += am[0].length; continue; }
    }
    if ((cj === 'h' || cj === 'H') && (j === 0 || URL_PRE_RE.test(s[j - 1]!))) {
      const raw = matchBareUrl(s, j);
      if (raw) { j += raw.length; continue; }
    }
    if (cj === ch) {
      let k = j; while (k < n && s[k] === ch) k++;
      const rlen = k - j;
      if (j > start && !/\s/.test(s[j - 1]!)) {
        const afterOk = !isUnder || !/\w/.test(s[k] ?? '');
        if (isTilde) { if (rlen === 2) return j; }
        else if (rlen === mlen && afterOk) return j;
        else if (rlen > mlen && afterOk) {
          if (mlen === 3) return j;
          if (rlen === 3) return j + (3 - mlen);
        }
      }
      j = k;
      continue;
    }
    j++;
  }
  return -1;
}

function makeAnchor(doc: Document, safe: string, title = ''): HTMLAnchorElement {
  const a = doc.createElement('a'); a.setAttribute('href', safe); if (title) a.title = title;
  if (isExt(safe)) { a.target = '_blank'; a.rel = 'noopener noreferrer'; } else if (/^mailto:/i.test(safe)) a.rel = 'noopener noreferrer';
  return a;
}

export function appendMarkdownInline(doc: Document, host: Node, text: string, allowBr = false, depth = 0, inLink = false): void {
  const n = text.length; let i = 0, buf = '';
  const flush = (): void => { if (buf) { host.appendChild(doc.createTextNode(buf)); buf = ''; } };
  while (i < n) {
    const c = text[i]!;
    if (c === '\\' && i + 1 < n) {
      if (text[i + 1] === '\n') { flush(); host.appendChild(doc.createElement('br')); }
      else buf += ESC_PUNCT_RE.test(text[i + 1]!) ? text[i + 1]! : c + text[i + 1]!;
      i += 2; continue;
    }
    if (c === '\n') {
      buf = buf.replace(/[ \t]+$/, '');
      flush();
      host.appendChild(doc.createElement('br'));
      i++; continue;
    }
    if (c === '`') {
      let k = i; while (k < n && text[k] === '`') k++;
      const tlen = k - i, end = findCodeSpanEnd(text, k, tlen);
      if (end >= 0) {
        flush();
        const raw = text.slice(k, end);
        const trimmed = raw.length >= 2 && raw.startsWith(' ') && raw.endsWith(' ') && /[^ ]/.test(raw) ? raw.slice(1, -1) : raw;
        host.appendChild(Object.assign(doc.createElement('code'), { textContent: trimmed }));
        i = end + tlen; continue;
      }
      buf += text.slice(i, k); i = k; continue;
    }
    if (allowBr && c === '<') {
      const bm = CELL_BR_RE.exec(text.slice(i));
      if (bm) { flush(); host.appendChild(doc.createElement('br')); i += bm[0].length; continue; }
    }
    if (depth < MAX_INLINE_DEPTH && ((!inLink && c === '[') || (c === '!' && text[i + 1] === '['))) {
      const img = c === '!', bo = img ? i + 1 : i, bc = closeBracket(text, bo);
      const dest = bc >= 0 && text[bc + 1] === '(' ? readDest(text, bc + 2) : null;
      if (dest) {
        flush(); const label = text.slice(bo + 1, bc), safe = sanitizeMarkdownUrl(dest.url, img);
        if (img) {
          if (safe) {
            const el = Object.assign(doc.createElement('img'), { src: safe, alt: label, loading: 'lazy' as const, decoding: 'async' as const, referrerPolicy: 'no-referrer' });
            if (dest.title) el.title = dest.title;
            host.appendChild(el);
          } else if (label) {
            const sp = Object.assign(doc.createElement('span'), { textContent: label });
            sp.dataset['blockedMedia'] = ''; host.appendChild(sp);
          }
        } else if (safe) {
          const a = makeAnchor(doc, safe, dest.title);
          appendMarkdownInline(doc, a, label, allowBr, depth + 1, true);
          host.appendChild(a);
        } else {
          const sp = doc.createElement('span'); sp.dataset['blockedLink'] = '';
          appendMarkdownInline(doc, sp, label, allowBr, depth + 1, inLink);
          host.appendChild(sp);
        }
        i = dest.end; continue;
      }
    }
    if (depth < MAX_INLINE_DEPTH && !inLink && c === '<') {
      const am = AUTOLINK_RE.exec(text.slice(i)), safe = am ? sanitizeMarkdownUrl(am[1]!) : null;
      if (am && safe) { flush(); const a = makeAnchor(doc, safe); a.textContent = am[1]!.replace(/^mailto:/i, ''); host.appendChild(a); i += am[0].length; continue; }
    }
    if (depth < MAX_INLINE_DEPTH && !inLink && (c === 'h' || c === 'H') && (i === 0 || URL_PRE_RE.test(text[i - 1]!))) {
      const raw = matchBareUrl(text, i);
      const safe = raw ? sanitizeMarkdownUrl(raw) : null;
      if (raw && safe) { flush(); const a = makeAnchor(doc, safe); a.textContent = raw; host.appendChild(a); i += raw.length; continue; }
    }
    if (depth < MAX_INLINE_DEPTH && c === '~') {
      let k = i; while (k < n && text[k] === '~') k++;
      if (k - i === 2 && k < n && !/\s/.test(text[k]!)) {
        const e = findInlineClose(text, k, '~', 2);
        if (e > k) {
          flush(); const d = doc.createElement('del');
          appendMarkdownInline(doc, d, text.slice(k, e), allowBr, depth + 1, inLink);
          host.appendChild(d); i = e + 2; continue;
        }
      }
      buf += text.slice(i, k); i = k; continue;
    }
    if (depth < MAX_INLINE_DEPTH && (c === '*' || (c === '_' && (i === 0 || !/\w/.test(text[i - 1]!))))) {
      let k = i; while (k < n && text[k] === c) k++;
      const rlen = k - i;
      if (rlen > 3 || k >= n || /\s/.test(text[k]!)) { buf += text.slice(i, k); i = k; continue; }
      let mlen = 0, end = -1;
      if (rlen === 3) {
        const c3 = findInlineClose(text, i + 3, c, 3);
        if (c3 > i + 3) { mlen = 3; end = c3; }
        else {
          const c2 = findInlineClose(text, i + 2, c, 2);
          const c1 = findInlineClose(text, i + 1, c, 1);
          if (c1 > i + 1 && c2 > i + 2) {
            if (c1 > c2) { mlen = 1; end = c1; } else { mlen = 2; end = c2; }
          }
        }
      } else {
        const ce = findInlineClose(text, i + rlen, c, rlen);
        if (ce > i + rlen) { mlen = rlen; end = ce; }
        else if (rlen === 2) { buf += text.slice(i, k); i = k; continue; }
      }
      if (mlen > 0 && end > i + mlen) {
        flush();
        const inner = text.slice(i + mlen, end);
        if (mlen === 3) {
          const strong = doc.createElement('strong'), em = doc.createElement('em');
          appendMarkdownInline(doc, em, inner, allowBr, depth + 1, inLink);
          strong.appendChild(em); host.appendChild(strong);
        } else {
          const el = doc.createElement(mlen === 2 ? 'strong' : 'em');
          appendMarkdownInline(doc, el, inner, allowBr, depth + 1, inLink);
          host.appendChild(el);
        }
        i = end + mlen; continue;
      }
    }
    buf += c; i++;
  }
  flush();
}

const ALERT_META: Readonly<Record<MdAlertKind, { readonly label: string; readonly icon: IconName }>> = {
  note: { label: 'Note', icon: 'info' },
  tip: { label: 'Tip', icon: 'check-circle' },
  important: { label: 'Important', icon: 'alert-circle' },
  warning: { label: 'Warning', icon: 'alert-triangle' },
  caution: { label: 'Caution', icon: 'shield-alert' },
};
const WIDE_TABLE_COLS = 5;

function buildTable(doc: Document, b: Extract<MdBlock, { kind: 'table' }>): HTMLTableElement {
  const tbl = doc.createElement('table'), thead = doc.createElement('thead'), hr = doc.createElement('tr');
  b.head.forEach((cell, idx) => {
    const th = Object.assign(doc.createElement('th'), { scope: 'col' });
    th.dataset['align'] = b.align[idx] ?? 'start';
    appendMarkdownInline(doc, th, cell, true);
    hr.appendChild(th);
  });
  thead.appendChild(hr); tbl.appendChild(thead);
  if (b.rows.length) {
    const tbody = doc.createElement('tbody');
    for (const r of b.rows) {
      const tr = doc.createElement('tr');
      r.forEach((cell, idx) => {
        const td = doc.createElement('td');
        td.dataset['align'] = b.align[idx] ?? 'start';
        appendMarkdownInline(doc, td, cell, true);
        tr.appendChild(td);
      });
      tbody.appendChild(tr);
    }
    tbl.appendChild(tbody);
  }
  return tbl;
}

interface MountedBlock { sig: string; kind: MdBlock['kind']; lang: string; el: HTMLElement; }

export class ImpMarkdown extends HTMLElement {
  static readonly observedAttributes = ['src', 'streaming', 'allow-embeds'] as const;
  private _ac: AbortController | null = null;
  private _mounted: MountedBlock[] = [];
  private _src = ''; private _hasSrc = false;

  get src(): string { return this._hasSrc ? this._src : (this.getAttribute('src') ?? ''); }
  set src(v: string) { this._hasSrc = true; const s = String(v ?? ''); if (s !== this._src) { this._src = s; if (this._ac) this._reconcile(); } }
  get streaming(): boolean { return this.hasAttribute('streaming'); }
  set streaming(v: boolean) { this.toggleAttribute('streaming', Boolean(v)); }
  get allowEmbeds(): boolean { return this.hasAttribute('allow-embeds'); }
  set allowEmbeds(v: boolean) { this.toggleAttribute('allow-embeds', Boolean(v)); }

  connectedCallback(): void {
    defineCodeBlock();
    for (const k of ['src', 'streaming', 'allowEmbeds'] as const) {
      if (Object.prototype.hasOwnProperty.call(this, k)) { const r = this as unknown as Record<string, unknown>, v = r[k]; delete r[k]; r[k] = v; }
    }
    if (!this._hasSrc && this.hasAttribute('src')) { this._src = this.getAttribute('src') ?? ''; this._hasSrc = true; }
    this._ac?.abort(); this._ac = new AbortController(); this._reconcile();
  }
  connectedMoveCallback(): void { /* moveBefore() safe */ }
  disconnectedCallback(): void { this._ac?.abort(); this._ac = null; }
  attributeChangedCallback(n: string, o: string | null, v: string | null): void {
    if (o === v) return;
    if (n === 'src') { this._hasSrc = true; this._src = v ?? ''; }
    if (n === 'allow-embeds') for (const m of this._mounted) if (m.kind === 'embed' || m.kind === 'quote' || m.kind === 'list') m.sig = '';
    if (n === 'streaming') { const last = this._mounted[this._mounted.length - 1]; if (last && (last.kind === 'quote' || last.kind === 'list')) last.sig = ''; }
    if (this._ac) this._reconcile();
  }

  private _renderBlock(doc: Document, b: MdBlock, depth = 0, tailStreaming = false): HTMLElement {
    switch (b.kind) {
      case 'h': { const el = doc.createElement(`h${b.level}`); appendMarkdownInline(doc, el, b.text); return el; }
      case 'p': { const el = doc.createElement('p'); appendMarkdownInline(doc, el, b.text); return el; }
      case 'hr': return doc.createElement('hr');
      case 'code': {
        const cb = doc.createElement('imp-code-block') as ImpCodeBlock;
        if (b.lang) cb.language = b.lang; cb.code = b.code; cb.toggleAttribute('data-streaming', b.open); return cb;
      }
      case 'embed': {
        const safe = this.allowEmbeds ? sanitizeMarkdownUrl(b.url, true) : null;
        if (safe) {
          const box = Object.assign(doc.createElement('div'), { className: 'imp-md-embed' });
          box.setAttribute('data-embed', ''); box.dataset['embedSrc'] = safe;
          box.setAttribute('role', 'region'); box.setAttribute('aria-label', b.title || 'Embedded content');
          this.dispatchEvent(new CustomEvent('imp-embed', { detail: { element: box, src: safe, title: b.title }, bubbles: true, composed: true }));
          return box;
        }
        const cb = doc.createElement('imp-code-block') as ImpCodeBlock; cb.code = b.title ? `${b.url} ${b.title}` : b.url; return cb;
      }
      case 'quote': {
        const bq = doc.createElement('blockquote');
        if (b.alert) {
          const meta = ALERT_META[b.alert];
          bq.className = 'imp-md-alert'; bq.dataset['alert'] = b.alert; bq.setAttribute('role', 'note');
          const title = Object.assign(doc.createElement('div'), { className: 'imp-md-alert-title' });
          title.append(renderIconSvg(doc, meta.icon, 'sm'), Object.assign(doc.createElement('span'), { textContent: meta.label }));
          bq.appendChild(title);
        }
        if (depth >= 16) appendMarkdownInline(doc, bq, b.inner.replace(/^(?: {0,3}> ?)+/gm, ''));
        else {
          const subs = parseMarkdownBlocks(b.inner, tailStreaming, depth + 1);
          subs.forEach((sub, idx) => bq.appendChild(this._renderBlock(doc, sub, depth + 1, tailStreaming && idx === subs.length - 1)));
        }
        return bq;
      }
      case 'list': {
        const el = doc.createElement(b.ordered ? 'ol' : 'ul');
        if (b.ordered && b.start !== 1) (el as HTMLOListElement).start = b.start;
        if (b.loose) el.setAttribute('data-loose', '');
        b.items.forEach((it, idx) => {
          const li = doc.createElement('li');
          if (!it.text) li.setAttribute('data-no-lead', '');
          if (it.task !== null) {
            const state = it.inProgress ? 'progress' : it.task ? 'done' : 'todo';
            li.setAttribute('data-task', state);
            const cb = Object.assign(doc.createElement('input'), { type: 'checkbox', disabled: true, checked: it.task });
            if (it.inProgress) cb.indeterminate = true;
            cb.setAttribute('aria-label', it.inProgress ? 'In-progress task' : it.task ? 'Completed task' : 'Incomplete task');
            li.appendChild(cb);
            if (it.text || !it.children?.length) {
              const lbl = Object.assign(doc.createElement('span'), { className: 'imp-md-task-label' });
              if (it.text) appendMarkdownInline(doc, lbl, it.text);
              li.appendChild(lbl);
            }
          } else if (it.text) {
            appendMarkdownInline(doc, li, it.text);
          }
          if (it.children?.length) {
            const itemTail = tailStreaming && idx === b.items.length - 1;
            it.children.forEach((sub, sIdx) => li.appendChild(this._renderBlock(doc, sub, depth + 1, itemTail && sIdx === it.children!.length - 1)));
          }
          el.appendChild(li);
        });
        return el;
      }
      case 'table': {
        const wrap = Object.assign(doc.createElement('div'), { className: 'imp-md-table-wrap', tabIndex: 0 });
        wrap.setAttribute('role', 'region'); wrap.setAttribute('aria-label', 'Table');
        wrap.toggleAttribute('data-wide', b.head.length >= WIDE_TABLE_COLS);
        wrap.appendChild(buildTable(doc, b));
        return wrap;
      }
    }
  }

  private _reconcile(): void {
    const doc = this.ownerDocument, streaming = this.streaming, blocks = parseMarkdownBlocks(this._src, streaming), prev = this._mounted;
    if (streaming) this.setAttribute('aria-busy', 'true'); else this.removeAttribute('aria-busy');
    this.toggleAttribute('data-empty', !blocks.length);
    let k = 0;
    while (k < prev.length && k < blocks.length && prev[k]!.sig === blocks[k]!.sig && prev[k]!.el.parentNode === this) k++;
    if (k < prev.length && k < blocks.length && prev[k]!.el.parentNode === this) {
      const m = prev[k]!, b = blocks[k]!;
      if (m.kind === 'code' && b.kind === 'code' && m.lang === b.lang) {
        const cb = m.el as ImpCodeBlock; cb.code = b.code; cb.toggleAttribute('data-streaming', b.open); m.sig = b.sig; k++;
      } else if (m.kind === 'table' && b.kind === 'table') {
        m.el.toggleAttribute('data-wide', b.head.length >= WIDE_TABLE_COLS);
        m.el.replaceChildren(buildTable(doc, b)); m.sig = b.sig; k++;
      }
    }
    for (let j = k; j < prev.length; j++) if (prev[j]!.el.parentNode === this) prev[j]!.el.remove();
    prev.length = k;
    const anchor = Array.from(this.children).find((c) => !c.hasAttribute('data-md-block')) ?? null;
    for (let j = k; j < blocks.length; j++) {
      const b = blocks[j]!, el = this._renderBlock(doc, b, 0, streaming && j === blocks.length - 1);
      el.setAttribute('data-md-block', ''); this.insertBefore(el, anchor);
      prev.push({ sig: b.sig, kind: b.kind, lang: b.kind === 'code' ? b.lang : '', el });
    }
  }
}

export function defineMarkdown(): void {
  if (typeof customElements !== 'undefined' && !customElements.get('imp-markdown')) customElements.define('imp-markdown', ImpMarkdown);
}
defineMarkdown();
