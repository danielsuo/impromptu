// Sanitized live rich-markdown contenteditable editor for <imp-omnibox> (post-126074).

export type InlineMdTag = 'strong' | 'em' | 's' | 'code' | 'a';
export type BlockMdKind = 'p' | 'h1' | 'h2' | 'h3' | 'blockquote' | 'ul' | 'ol' | 'pre';

export interface InlineTriggerMatch {
  readonly tag: InlineMdTag;
  readonly start: number;
  readonly text: string;
  readonly raw: string;
  readonly href?: string;
}

export interface BlockTriggerMatch {
  readonly kind: 'h1' | 'h2' | 'h3' | 'blockquote' | 'ul' | 'ol';
  readonly raw: string;
  readonly start?: number;
}

export interface ParsedInlineNode {
  readonly kind: 'text' | InlineMdTag;
  readonly text: string;
  readonly href?: string;
}

export interface ParsedBlock {
  readonly kind: BlockMdKind;
  readonly start?: number;
  readonly items?: readonly (readonly ParsedInlineNode[])[];
  readonly inlines?: readonly ParsedInlineNode[];
  readonly code?: string;
  readonly lang?: string;
}

export interface OmniboxInputElement extends HTMLDivElement {
  value: string;
  placeholder: string;
  selectionStart: number;
  selectionEnd: number;
  disabled: boolean;
  setSelectionRange(start: number, end: number): void;
  select(): void;
}

export interface OmniboxMarkdownController {
  readonly element: OmniboxInputElement;
  readonly isComposing: () => boolean;
  getValue(): string;
  setValue(next: string, preserveSelection?: boolean): void;
  handleEnterKey(popupOpen: boolean): boolean;
  insertNewline(e: KeyboardEvent): void;
  syncPlaceholder(text: string): void;
  clearHistory(): void;
  bindSignal(sig: AbortSignal): void;
}

const ZWS = '\u200B';
const INLINE_TAGS = new Set(['STRONG', 'EM', 'S', 'CODE', 'A']);
const BLOCK_TAGS = new Set(['P', 'H1', 'H2', 'H3', 'BLOCKQUOTE', 'UL', 'OL', 'PRE']);
const MAX_UNDO = 60;
const OL_NUM_RE = /^(0|[1-9]\d{0,8})$/;
const OL_PREFIX_RE = /^(0|[1-9]\d{0,8})\. /;
const INLINE_MD_CHAR_RE = /[\r\n`[*_~]/;
const BLOCK_MD_START_RE = /^(?:#{1,3} |> |- |\* |(?:0|[1-9]\d{0,8})\. )/;
const isSingleLinePlainText = (md: string): boolean =>
  md.length > 0 && !INLINE_MD_CHAR_RE.test(md) && !BLOCK_MD_START_RE.test(md);
const getSinglePlainTextNode = (root: HTMLElement): Text | null => {
  if (root.childNodes.length !== 1) return null;
  const first = root.firstChild;
  if (!first || first.nodeType !== 1 || (first as HTMLElement).tagName !== 'P') return null;
  const p = first as HTMLElement;
  if (p.childNodes.length !== 1 || p.firstChild?.nodeType !== 3 || p.getAttributeNames().length !== 0) return null;
  return p.firstChild as Text;
};
const olStart = (el: Element): number => {
  const s = el.getAttribute('start');
  return s !== null && OL_NUM_RE.test(s) ? Number(s) : 1;
};
const isSentinelBr = (el: HTMLElement): boolean =>
  el.hasAttribute('data-sentinel') || (!el.nextSibling && !INLINE_TAGS.has(el.parentElement?.tagName ?? ''));

export function isSafeMarkdownUrl(raw: string): boolean {
  const u = raw.trim();
  if (!u || /[\s\u0000-\u001f]/.test(u)) return false;
  if (u.startsWith('/') && !u.startsWith('//')) return true;
  const low = u.toLowerCase();
  return low.startsWith('https://') || low.startsWith('http://') || low.startsWith('mailto:');
}

export function matchInlineMarkdownTrigger(beforeCaret: string): InlineTriggerMatch | null {
  if (!beforeCaret) return null;
  // 1. Markdown link [label](url).
  const link = beforeCaret.match(/(^|[\s([{"'])\[([^\[\]\n]+)\]\(([^\s)\n]+)\)$/);
  if (link) {
    const label = link[2] ?? '';
    const href = link[3] ?? '';
    if (label.trim().length > 0 && isSafeMarkdownUrl(href)) {
      const raw = `[${label}](${href})`;
      return { tag: 'a', start: beforeCaret.length - raw.length, text: label, raw, href };
    }
  }
  // 2. Bold **text** (not preceded by * to avoid matching inside ***).
  const boldStar = beforeCaret.match(/(^|[^*])\*\*([^*\s](?:[^*\n]*?[^*\s])?)\*\*$/);
  if (boldStar) {
    const text = boldStar[2]!;
    const raw = `**${text}**`;
    return { tag: 'strong', start: beforeCaret.length - raw.length, text, raw };
  }
  // 3. Bold __text__ (word-boundary only).
  const boldUnder = beforeCaret.match(/(^|[\s([{"'])__([^_\s](?:[^_\n]*?[^_\s])?)__$/);
  if (boldUnder) {
    const text = boldUnder[2]!;
    const raw = `__${text}__`;
    return { tag: 'strong', start: beforeCaret.length - raw.length, text, raw };
  }
  // 4. Strikethrough ~~text~~.
  const strike = beforeCaret.match(/(^|[^~])~~([^~\s](?:[^~\n]*?[^~\s])?)~~$/);
  if (strike) {
    const text = strike[2]!;
    const raw = `~~${text}~~`;
    return { tag: 's', start: beforeCaret.length - raw.length, text, raw };
  }
  // 5. Inline code `text` (never matches `` or ```).
  const code = beforeCaret.match(/(^|[^`])`([^`\n]+)`$/);
  if (code) {
    const text = code[2]!;
    const raw = `\`${text}\``;
    return { tag: 'code', start: beforeCaret.length - raw.length, text, raw };
  }
  // 6. Italic *text* (skip ** so **bold** won't trigger early).
  const emStar = beforeCaret.match(/(^|[^*])\*([^*\s](?:[^*\n]*?[^*\s])?)\*$/);
  if (emStar) {
    const text = emStar[2]!;
    const raw = `*${text}*`;
    return { tag: 'em', start: beforeCaret.length - raw.length, text, raw };
  }
  // 7. Italic _text_ (word-boundary only).
  const emUnder = beforeCaret.match(/(^|[\s([{"'])_([^_\s](?:[^_\n]*?[^_\s])?)_$/);
  if (emUnder) {
    const text = emUnder[2]!;
    const raw = `_${text}_`;
    return { tag: 'em', start: beforeCaret.length - raw.length, text, raw };
  }
  return null;
}

export function matchBlockMarkdownTrigger(
  beforeCaret: string,
  opts: { readonly allowQuote: boolean },
): BlockTriggerMatch | null {
  if (beforeCaret === '- ' || beforeCaret === '* ') return { kind: 'ul', raw: beforeCaret };
  const om = beforeCaret.match(OL_PREFIX_RE);
  if (om && om[0].length === beforeCaret.length) return { kind: 'ol', raw: beforeCaret, start: Number(om[1]) };
  const h = beforeCaret.match(/^(#{1,3}) $/);
  if (h) {
    const len = h[1]!.length;
    return { kind: len === 1 ? 'h1' : len === 2 ? 'h2' : 'h3', raw: beforeCaret };
  }
  if (opts.allowQuote && beforeCaret === '> ') return { kind: 'blockquote', raw: '> ' };
  return null;
}

export function matchFenceOpenLine(lineText: string): { readonly lang: string } | null {
  const m = lineText.match(/^```([A-Za-z0-9_+-]*)$/);
  return m ? { lang: m[1] ?? '' } : null;
}

export function parseInlineMarkdown(src: string): ParsedInlineNode[] {
  if (!src) return [];
  const out: ParsedInlineNode[] = [];
  let i = 0;
  let plainStart = 0;
  const flush = (end: number): void => {
    if (end > plainStart) out.push({ kind: 'text', text: src.slice(plainStart, end) });
  };
  while (i < src.length) {
    const prev = i === 0 ? '' : src[i - 1]!;
    const rest = src.slice(i);
    // Double-backtick inline code (escaped backtick inside)
    if (rest.startsWith('`` ') && prev !== '`') {
      const end = rest.indexOf(' ``', 3);
      if (end > 3) {
        flush(i);
        out.push({ kind: 'code', text: rest.slice(3, end) });
        i += end + 3;
        plainStart = i;
        continue;
      }
    }
    // Single-backtick inline code
    if (src[i] === '`' && prev !== '`' && src[i + 1] !== '`') {
      const end = rest.indexOf('`', 1);
      if (end > 1 && !rest.slice(1, end).includes('\n')) {
        flush(i);
        out.push({ kind: 'code', text: rest.slice(1, end) });
        i += end + 1;
        plainStart = i;
        continue;
      }
    }
    // Link [label](url)
    if (src[i] === '[' && (!prev || /[\s([{"']/.test(prev))) {
      const lm = rest.match(/^\[([^\[\]\n]+)\]\(([^\s)\n]+)\)/);
      if (lm && lm[1]!.trim().length > 0 && isSafeMarkdownUrl(lm[2]!)) {
        flush(i);
        out.push({ kind: 'a', text: lm[1]!, href: lm[2]! });
        i += lm[0].length;
        plainStart = i;
        continue;
      }
    }
    // Bold **text**
    if (rest.startsWith('**') && prev !== '*') {
      const bm = rest.match(/^\*\*([^*\s](?:[^*\n]*?[^*\s])?)\*\*/);
      if (bm) {
        flush(i);
        out.push({ kind: 'strong', text: bm[1]! });
        i += bm[0].length;
        plainStart = i;
        continue;
      }
    }
    // Bold __text__ (word boundary)
    if (rest.startsWith('__') && (!prev || /[\s([{"']/.test(prev))) {
      const bm = rest.match(/^__([^_\s](?:[^_\n]*?[^_\s])?)__(?=$|[\s.,!?;:)\]}"'])/);
      if (bm) {
        flush(i);
        out.push({ kind: 'strong', text: bm[1]! });
        i += bm[0].length;
        plainStart = i;
        continue;
      }
    }
    // Strike ~~text~~
    if (rest.startsWith('~~') && prev !== '~') {
      const sm = rest.match(/^~~([^~\s](?:[^~\n]*?[^~\s])?)~~/);
      if (sm) {
        flush(i);
        out.push({ kind: 's', text: sm[1]! });
        i += sm[0].length;
        plainStart = i;
        continue;
      }
    }
    // Italic *text*
    if (src[i] === '*' && prev !== '*' && src[i + 1] !== '*') {
      const em = rest.match(/^\*([^*\s](?:[^*\n]*?[^*\s])?)\*(?!\*)/);
      if (em) {
        flush(i);
        out.push({ kind: 'em', text: em[1]! });
        i += em[0].length;
        plainStart = i;
        continue;
      }
    }
    // Italic _text_ (strict word-boundary on BOTH ends — never mangles snake_case_names)
    if (src[i] === '_' && (!prev || /[\s([{"']/.test(prev)) && src[i + 1] !== '_') {
      const em = rest.match(/^_([^_\s](?:[^_\n]*?[^_\s])?)_(?=$|[\s.,!?;:)\]}"'])/);
      if (em) {
        flush(i);
        out.push({ kind: 'em', text: em[1]! });
        i += em[0].length;
        plainStart = i;
        continue;
      }
    }
    i++;
  }
  flush(src.length);
  return out;
}

export function parseMarkdownBlocks(md: string, opts?: { readonly allowQuote?: boolean }): ParsedBlock[] {
  if (!md) return [];
  const allowQuote = opts?.allowQuote !== false;
  const lines = md.replace(/\r\n?/g, '\n').split('\n');
  const blocks: ParsedBlock[] = [];
  let i = 0;
  while (i < lines.length) {
    const line = lines[i]!;
    // Keep leading /command or single-line >command strictly literal on line 0 when set programmatically.
    if (i === 0 && (line.startsWith('/') || (line.startsWith('>') && (lines.length === 1 || !line.startsWith('> '))))) {
      blocks.push({ kind: 'p', inlines: line ? [{ kind: 'text', text: line }] : [] });
      i++;
      continue;
    }
    // Fenced code block ```lang ... ```
    const fence = matchFenceOpenLine(line);
    if (fence) {
      let close = -1;
      for (let j = i + 1; j < lines.length; j++) {
        if (lines[j] === '```') { close = j; break; }
      }
      if (close !== -1) {
        blocks.push({ kind: 'pre', lang: fence.lang, code: lines.slice(i + 1, close).join('\n') });
        i = close + 1;
        continue;
      }
    }
    // Headings # / ## / ###
    const hm = line.match(/^(#{1,3}) (.*)$/);
    if (hm) {
      const n = hm[1]!.length;
      blocks.push({ kind: n === 1 ? 'h1' : n === 2 ? 'h2' : 'h3', inlines: parseInlineMarkdown(hm[2]!) });
      i++;
      continue;
    }
    // Blockquote >
    if (allowQuote && line.startsWith('> ')) {
      blocks.push({ kind: 'blockquote', inlines: parseInlineMarkdown(line.slice(2)) });
      i++;
      continue;
    }
    // Bullet list - / *
    if (line.startsWith('- ') || line.startsWith('* ')) {
      const items: ParsedInlineNode[][] = [];
      while (i < lines.length && (lines[i]!.startsWith('- ') || lines[i]!.startsWith('* '))) {
        items.push(parseInlineMarkdown(lines[i]!.slice(2)));
        i++;
      }
      blocks.push({ kind: 'ul', items });
      continue;
    }
    // Numbered list 1.
    const om = line.match(OL_PREFIX_RE);
    if (om) {
      const start = Number(om[1]);
      const items: ParsedInlineNode[][] = [];
      while (i < lines.length) {
        const m = lines[i]!.match(OL_PREFIX_RE);
        if (!m || Number(m[1]) !== start + items.length) break;
        items.push(parseInlineMarkdown(lines[i]!.slice(m[0].length)));
        i++;
      }
      blocks.push(start === 1 ? { kind: 'ol', items } : { kind: 'ol', start, items });
      continue;
    }
    // Plain paragraph line
    blocks.push({ kind: 'p', inlines: parseInlineMarkdown(line) });
    i++;
  }
  return blocks;
}

function cleanText(s: string): string {
  return s.includes(ZWS) ? s.replaceAll(ZWS, '') : s;
}

function serializeCodeText(inner: string): string {
  return inner.includes('`') ? `\`\` ${inner} \`\`` : `\`${inner}\``;
}

function serializeInlineNode(node: Node): string {
  if (node.nodeType === 3) return cleanText((node as Text).data);
  if (node.nodeType !== 1) return '';
  const el = node as HTMLElement;
  const tag = el.tagName;
  if (tag === 'BR') return isSentinelBr(el) ? '' : '\n';
  let inner = '';
  for (const child of Array.from(el.childNodes)) inner += serializeInlineNode(child);
  if (!inner) return '';
  if (tag === 'STRONG' || tag === 'B') return `**${inner}**`;
  if (tag === 'EM' || tag === 'I') return `*${inner}*`;
  if (tag === 'S' || tag === 'DEL' || tag === 'STRIKE') return `~~${inner}~~`;
  if (tag === 'CODE') return serializeCodeText(inner);
  if (tag === 'A') {
    const href = el.getAttribute('data-href') ?? '';
    return isSafeMarkdownUrl(href) ? `[${inner}](${href})` : inner;
  }
  return inner;
}

function serializeInlineContainer(el: HTMLElement): string {
  let out = '';
  for (const child of Array.from(el.childNodes)) out += serializeInlineNode(child);
  return out;
}

export function serializeOmniboxDom(root: HTMLElement): string {
  const n = root.childNodes.length;
  if (n === 0) return '';
  if (n === 1) {
    const tn = getSinglePlainTextNode(root);
    if (tn) return cleanText(tn.data);
  }
  const children = Array.from(root.childNodes);
  const lines: string[] = [];
  let bareBuf = '';
  const flushBare = (): void => {
    if (bareBuf) { lines.push(bareBuf); bareBuf = ''; }
  };
  for (const child of children) {
    if (child.nodeType === 3) {
      bareBuf += cleanText((child as Text).data);
      continue;
    }
    if (child.nodeType !== 1) continue;
    const el = child as HTMLElement;
    const tag = el.tagName;
    if (!BLOCK_TAGS.has(tag) && tag !== 'DIV') {
      bareBuf += serializeInlineNode(el);
      continue;
    }
    flushBare();
    if (tag === 'P' || tag === 'DIV') {
      lines.push(serializeInlineContainer(el));
    } else if (tag === 'H1') {
      lines.push(`# ${serializeInlineContainer(el)}`);
    } else if (tag === 'H2') {
      lines.push(`## ${serializeInlineContainer(el)}`);
    } else if (tag === 'H3') {
      lines.push(`### ${serializeInlineContainer(el)}`);
    } else if (tag === 'BLOCKQUOTE') {
      const inner = serializeInlineContainer(el);
      for (const l of inner.split('\n')) lines.push(`> ${l}`);
    } else if (tag === 'UL') {
      for (const li of Array.from(el.children)) {
        if (li.tagName === 'LI') lines.push(`- ${serializeInlineContainer(li as HTMLElement)}`);
      }
    } else if (tag === 'OL') {
      let idx = olStart(el);
      for (const li of Array.from(el.children)) {
        if (li.tagName === 'LI') lines.push(`${idx++}. ${serializeInlineContainer(li as HTMLElement)}`);
      }
    } else if (tag === 'PRE') {
      const lang = (el.getAttribute('data-lang') ?? '').replace(/[^A-Za-z0-9_+-]/g, '');
      const codeEl = el.querySelector('code');
      const raw = codeEl ? cleanText(codeEl.textContent ?? '') : cleanText(el.textContent ?? '');
      lines.push(`\`\`\`${lang}\n${raw}\n\`\`\``);
    }
  }
  flushBare();
  if (lines.length === 1 && lines[0] === '' && !hasFormattedBlock(root)) return '';
  return lines.join('\n');
}

function hasFormattedBlock(root: HTMLElement): boolean {
  for (const el of Array.from(root.children)) {
    if (el.tagName !== 'P' && el.tagName !== 'DIV' && el.tagName !== 'BR') return true;
  }
  return false;
}

function makeSentinelBr(doc: Document): HTMLBRElement {
  const br = doc.createElement('br');
  br.setAttribute('data-sentinel', '');
  return br;
}

function appendInlines(doc: Document, container: HTMLElement, inlines: readonly ParsedInlineNode[]): void {
  if (inlines.length === 0) {
    container.appendChild(makeSentinelBr(doc));
    return;
  }
  for (const n of inlines) {
    if (n.kind === 'text') {
      if (n.text) container.appendChild(doc.createTextNode(n.text));
      continue;
    }
    const el = doc.createElement(n.kind);
    if (n.kind === 'a' && n.href && isSafeMarkdownUrl(n.href)) {
      el.setAttribute('data-href', n.href);
      el.setAttribute('tabindex', '-1');
    }
    el.appendChild(doc.createTextNode(n.text));
    container.appendChild(el);
  }
}

export function renderMarkdownToOmniboxDom(
  doc: Document,
  root: HTMLElement,
  md: string,
  opts?: { readonly allowQuote?: boolean },
): void {
  if (!md) {
    if (root.childNodes.length > 0) root.replaceChildren();
    root.setAttribute('data-empty', '');
    return;
  }
  if (isSingleLinePlainText(md)) {
    const existing = getSinglePlainTextNode(root);
    if (existing) {
      if (existing.data !== md) existing.data = md;
      root.removeAttribute('data-empty');
      return;
    }
    const p = doc.createElement('p');
    p.appendChild(doc.createTextNode(md));
    root.replaceChildren(p);
    root.removeAttribute('data-empty');
    return;
  }
  const blocks = parseMarkdownBlocks(md, opts);
  const frag = doc.createDocumentFragment();
  for (const b of blocks) {
    if (b.kind === 'ul' || b.kind === 'ol') {
      const list = doc.createElement(b.kind);
      if (b.start !== undefined && b.start !== 1) list.setAttribute('start', String(b.start));
      for (const item of b.items ?? []) {
        const li = doc.createElement('li');
        appendInlines(doc, li, item);
        list.appendChild(li);
      }
      frag.appendChild(list);
    } else if (b.kind === 'pre') {
      const pre = doc.createElement('pre');
      if (b.lang) pre.setAttribute('data-lang', b.lang);
      const code = doc.createElement('code');
      if (b.code) code.appendChild(doc.createTextNode(b.code));
      else code.appendChild(makeSentinelBr(doc));
      pre.appendChild(code);
      frag.appendChild(pre);
    } else {
      const el = doc.createElement(b.kind);
      appendInlines(doc, el, b.inlines ?? []);
      frag.appendChild(el);
    }
  }
  root.replaceChildren(frag);
  root.removeAttribute('data-empty');
}

// --- Selection offset mapping between DOM Range and canonical Markdown string ---

interface TextSpanMap {
  readonly node: Text;
  readonly mdStart: number;
  readonly mdEnd: number;
}

function collectMarkdownMap(root: HTMLElement): { readonly spans: TextSpanMap[]; readonly totalLen: number } {
  const spans: TextSpanMap[] = [];
  let pos = 0;
  let blockIdx = 0;
  const walkInline = (node: Node): void => {
    if (node.nodeType === 3) {
      const t = node as Text;
      const len = cleanText(t.data).length;
      spans.push({ node: t, mdStart: pos, mdEnd: pos + len });
      pos += len;
      return;
    }
    if (node.nodeType !== 1) return;
    const el = node as HTMLElement;
    const tag = el.tagName;
    if (tag === 'BR') { if (!isSentinelBr(el)) pos += 1; return; }
    const innerText = cleanText(el.textContent ?? '');
    if (!innerText) return;
    let pre = '', suf = '';
    if (tag === 'STRONG' || tag === 'B') { pre = '**'; suf = '**'; }
    else if (tag === 'EM' || tag === 'I') { pre = '*'; suf = '*'; }
    else if (tag === 'S' || tag === 'DEL' || tag === 'STRIKE') { pre = '~~'; suf = '~~'; }
    else if (tag === 'CODE') {
      if (innerText.includes('`')) { pre = '`` '; suf = ' ``'; }
      else { pre = '`'; suf = '`'; }
    } else if (tag === 'A') {
      const href = el.getAttribute('data-href') ?? '';
      if (isSafeMarkdownUrl(href)) { pre = '['; suf = `](${href})`; }
    }
    pos += pre.length;
    for (const c of Array.from(el.childNodes)) walkInline(c);
    pos += suf.length;
  };
  const sep = (): void => { if (blockIdx++ > 0) pos += 1; };
  for (const child of Array.from(root.childNodes)) {
    if (child.nodeType === 3) {
      if (blockIdx === 0) blockIdx = 1;
      walkInline(child);
      continue;
    }
    if (child.nodeType !== 1) continue;
    const el = child as HTMLElement;
    const tag = el.tagName;
    if (!BLOCK_TAGS.has(tag) && tag !== 'DIV') { walkInline(el); continue; }
    if (tag === 'UL' || tag === 'OL') {
      let liNum = tag === 'OL' ? olStart(el) : 1;
      for (const li of Array.from(el.children)) {
        if (li.tagName !== 'LI') continue;
        sep();
        pos += tag === 'UL' ? 2 : `${liNum++}. `.length;
        for (const c of Array.from(li.childNodes)) walkInline(c);
      }
      continue;
    }
    sep();
    if (tag === 'H1') pos += 2;
    else if (tag === 'H2') pos += 3;
    else if (tag === 'H3') pos += 4;
    else if (tag === 'BLOCKQUOTE') pos += 2;
    else if (tag === 'PRE') {
      const lang = (el.getAttribute('data-lang') ?? '').replace(/[^A-Za-z0-9_+-]/g, '');
      pos += 3 + lang.length + 1;
      const codeEl = el.querySelector('code') ?? el;
      for (const c of Array.from(codeEl.childNodes)) {
        if (c.nodeType === 3) {
          const t = c as Text;
          const len = cleanText(t.data).length;
          spans.push({ node: t, mdStart: pos, mdEnd: pos + len });
          pos += len;
        }
      }
      pos += 4;
      continue;
    }
    for (const c of Array.from(el.childNodes)) walkInline(c);
  }
  return { spans, totalLen: pos };
}

function cleanOffsetInText(t: Text, domOffset: number): number {
  const slice = t.data.slice(0, Math.max(0, Math.min(t.data.length, domOffset)));
  return cleanText(slice).length;
}

function domOffsetForClean(t: Text, cleanOff: number): number {
  let seen = 0;
  for (let i = 0; i < t.data.length; i++) {
    if (seen >= cleanOff) return i;
    if (t.data[i] !== ZWS) seen++;
  }
  return t.data.length;
}

function domPointToMdOffset(root: HTMLElement, node: Node, offset: number): number {
  const plain = getSinglePlainTextNode(root);
  if (plain && node === plain) return cleanOffsetInText(plain, offset);
  const { spans, totalLen } = collectMarkdownMap(root);
  if (node.nodeType === 3) {
    const sp = spans.find((s) => s.node === node);
    if (sp) return sp.mdStart + cleanOffsetInText(node as Text, offset);
  }
  // Element container point: find first text span at or after (node, offset), or last before.
  const child = offset < node.childNodes.length ? node.childNodes[offset] : null;
  if (child) {
    for (const sp of spans) {
      if (child === sp.node || child.contains(sp.node)) return sp.mdStart;
    }
    for (const sp of spans) {
      if ((child.compareDocumentPosition(sp.node) & 4) !== 0) return sp.mdStart;
    }
  }
  let lastEnd = 0;
  for (const sp of spans) {
    if (node.contains(sp.node) || (sp.node.compareDocumentPosition(node) & 4) !== 0) lastEnd = sp.mdEnd;
  }
  return Math.min(totalLen, lastEnd);
}

function mdOffsetToDomPoint(root: HTMLElement, mdOff: number): { readonly node: Node; readonly offset: number } {
  const target = Math.max(0, mdOff);
  const plain = getSinglePlainTextNode(root);
  if (plain) return { node: plain, offset: domOffsetForClean(plain, target) };
  const { spans } = collectMarkdownMap(root);
  if (spans.length === 0) {
    const leaf = findFirstEditableLeaf(root);
    return { node: leaf, offset: 0 };
  }
  for (let i = 0; i < spans.length; i++) {
    const sp = spans[i]!;
    if (target <= sp.mdEnd) {
      const local = Math.max(0, target - sp.mdStart);
      return { node: sp.node, offset: domOffsetForClean(sp.node, local) };
    }
  }
  const last = spans[spans.length - 1]!;
  return { node: last.node, offset: last.node.data.length };
}

function findFirstEditableLeaf(root: HTMLElement): Node {
  const first = root.firstElementChild;
  if (!first) return root;
  if (first.tagName === 'UL' || first.tagName === 'OL') return first.firstElementChild ?? first;
  if (first.tagName === 'PRE') return first.querySelector('code') ?? first;
  return first;
}

function setDomCaret(doc: Document, node: Node, offset: number): void {
  const sel = doc.defaultView?.getSelection();
  if (!sel) return;
  const r = doc.createRange();
  r.setStart(node, offset);
  r.collapse(true);
  sel.removeAllRanges();
  sel.addRange(r);
}

function closestEditableBlock(root: HTMLElement, node: Node | null): HTMLElement | null {
  let cur: Node | null = node;
  while (cur && cur !== root) {
    if (cur.nodeType === 1) {
      const el = cur as HTMLElement;
      const t = el.tagName;
      if (t === 'P' || t === 'H1' || t === 'H2' || t === 'H3' || t === 'BLOCKQUOTE' || t === 'LI' || t === 'PRE') {
        return el;
      }
    }
    cur = cur.parentNode;
  }
  return null;
}

function closestInlineSpan(root: HTMLElement, node: Node | null): HTMLElement | null {
  let cur: Node | null = node;
  while (cur && cur !== root) {
    if (cur.nodeType === 1) {
      const el = cur as HTMLElement;
      if (el.tagName === 'PRE') return null;
      if (INLINE_TAGS.has(el.tagName) && el.parentElement?.tagName !== 'PRE') return el;
    }
    cur = cur.parentNode;
  }
  return null;
}

function isCaretAtBlockStart(block: HTMLElement, range: Range): boolean {
  const container = block.tagName === 'PRE' ? (block.querySelector('code') ?? block) : block;
  if (!container.contains(range.startContainer)) return range.startContainer === block && range.startOffset === 0;
  const pre = block.ownerDocument.createRange();
  pre.selectNodeContents(container);
  pre.setEnd(range.startContainer, range.startOffset);
  return cleanText(pre.toString()).length === 0;
}

function stripDisallowedAttrs(el: HTMLElement): void {
  const tag = el.tagName;
  for (const name of el.getAttributeNames()) {
    if (tag === 'A' && (name === 'data-href' || name === 'tabindex')) continue;
    if (tag === 'BR' && name === 'data-sentinel') continue;
    if (tag === 'PRE' && name === 'data-lang') continue;
    if (tag === 'OL' && name === 'start' && OL_NUM_RE.test(el.getAttribute(name) ?? '')) continue;
    el.removeAttribute(name);
  }
}

function sanitizeDomInPlace(doc: Document, root: HTMLElement): void {
  // Fast path for clean single-paragraph plain text: zero mutations and zero getSelection() work.
  if (root.childNodes.length === 0 || getSinglePlainTextNode(root)) return;

  // Lazily capture the live Selection before the first structural DOM mutation.
  // Moving/replacing a node strips it from its parent first; per the DOM live-range removal spec,
  // WebKit/Blink eject a caret inside a bare Text("H") out to (root, 1) when wrapping it in <p>,
  // causing every subsequent keystroke to create a new <p> (one newline per character).
  let captured = false;
  let sel: Selection | null = null;
  let sc: Node | null = null;
  let so = 0;
  let ec: Node | null = null;
  let eo = 0;
  const canRange = typeof doc.createRange === 'function';
  const captureSel = (): void => {
    if (captured) return;
    captured = true;
    if (!canRange) return;
    const s = doc.defaultView?.getSelection?.() ?? null;
    if (!s || s.rangeCount === 0) return;
    const r = s.getRangeAt(0);
    if (!root.contains(r.startContainer) || !root.contains(r.endContainer)) return;
    sel = s;
    sc = r.startContainer;
    so = r.startOffset;
    ec = r.endContainer;
    eo = r.endOffset;
  };
  const remap = (from: Node, to: Node): void => {
    if (sc === from) sc = to;
    if (ec === from) ec = to;
  };
  const textOffsetIn = (container: Node, node: Node, off: number): number => {
    const pre = doc.createRange();
    pre.selectNodeContents(container);
    pre.setEnd(node, off);
    return cleanText(pre.toString()).length;
  };
  const replaceWithText = (el: Node, makeTarget: () => Node): void => {
    captureSel();
    const sOff = sc && el.contains(sc) ? textOffsetIn(el, sc, so) : -1;
    const eOff = ec && el.contains(ec) ? textOffsetIn(el, ec, eo) : -1;
    const target = makeTarget();
    const tn = target.nodeType === 3 ? target : (target.firstChild?.nodeType === 3 ? target.firstChild : target);
    if (sOff >= 0) { sc = tn; so = tn.nodeType === 3 ? sOff : 0; }
    if (eOff >= 0) { ec = tn; eo = tn.nodeType === 3 ? eOff : 0; }
  };
  const replaceTagPreserving = (el: HTMLElement, nextTag: string): HTMLElement => {
    captureSel();
    const next = replaceTag(doc, el, nextTag);
    remap(el, next);
    return next;
  };

  // Convert stray browser-inserted <div> into <p>, group consecutive bare inline/text children
  // into a single <p>, and strip disallowed elements & attributes.
  let bareP: HTMLParagraphElement | null = null;
  const wrapBare = (child: Node): void => {
    captureSel();
    const sBefore = sc === root && root.childNodes[so] === child;
    const sAfter = sc === root && so > 0 && root.childNodes[so - 1] === child;
    const eBefore = ec === root && root.childNodes[eo] === child;
    const eAfter = ec === root && eo > 0 && root.childNodes[eo - 1] === child;
    const reused = bareP !== null;
    const rootIdx = reused && (sc === root || ec === root) ? Array.prototype.indexOf.call(root.childNodes, child) : -1;
    if (!bareP) {
      bareP = doc.createElement('p');
      root.insertBefore(bareP, child);
    }
    const idx = bareP.childNodes.length;
    bareP.appendChild(child);
    if (sBefore) { sc = child.nodeType === 3 ? child : bareP; so = child.nodeType === 3 ? 0 : idx; }
    else if (sAfter) { sc = child.nodeType === 3 ? child : bareP; so = child.nodeType === 3 ? (child as Text).data.length : idx + 1; }
    else if (rootIdx >= 0 && sc === root && so > rootIdx) { so -= 1; }
    if (eBefore) { ec = child.nodeType === 3 ? child : bareP; eo = child.nodeType === 3 ? 0 : idx; }
    else if (eAfter) { ec = child.nodeType === 3 ? child : bareP; eo = child.nodeType === 3 ? (child as Text).data.length : idx + 1; }
    else if (rootIdx >= 0 && ec === root && eo > rootIdx) { eo -= 1; }
  };

  for (const child of Array.from(root.childNodes)) {
    if (child.nodeType === 1) {
      const el = child as HTMLElement;
      if (el.tagName === 'DIV') {
        bareP = null;
        replaceTagPreserving(el, 'p');
      } else if (el.tagName === 'BR' && root.childNodes.length === 1) {
        bareP = null;
        el.remove();
      } else if (!BLOCK_TAGS.has(el.tagName)) {
        wrapBare(el);
      } else {
        bareP = null;
      }
    } else if (child.nodeType === 3 && cleanText((child as Text).data).length > 0) {
      wrapBare(child);
    }
  }
  const cleanInline = (parent: HTMLElement): void => {
    for (const child of Array.from(parent.childNodes)) {
      if (child.nodeType !== 1) continue;
      const el = child as HTMLElement;
      stripDisallowedAttrs(el);
      if (el.tagName === 'BR') continue;
      if (el.tagName === 'B') { cleanInline(replaceTagPreserving(el, 'strong')); continue; }
      if (el.tagName === 'I') { cleanInline(replaceTagPreserving(el, 'em')); continue; }
      if (el.tagName === 'DEL' || el.tagName === 'STRIKE') { cleanInline(replaceTagPreserving(el, 's')); continue; }
      if (INLINE_TAGS.has(el.tagName)) {
        if (el.tagName === 'A' && !isSafeMarkdownUrl(el.getAttribute('data-href') ?? '')) {
          replaceWithText(el, () => unwrapElement(doc, el));
          continue;
        }
        if (el.tagName === 'CODE') {
          if (el.firstElementChild) {
            replaceWithText(el, () => {
              el.textContent = cleanText(el.textContent ?? '');
              return el;
            });
          }
        } else {
          cleanInline(el);
        }
        continue;
      }
      replaceWithText(el, () => unwrapElement(doc, el));
    }
  };
  for (const el of Array.from(root.children) as HTMLElement[]) {
    stripDisallowedAttrs(el);
    if (el.tagName === 'UL' || el.tagName === 'OL') {
      for (const child of Array.from(el.childNodes)) {
        if (child.nodeType === 1 && (child as HTMLElement).tagName === 'LI') {
          stripDisallowedAttrs(child as HTMLElement);
          cleanInline(child as HTMLElement);
        } else {
          const text = cleanText(child.textContent ?? '');
          if (text) {
            replaceWithText(child, () => {
              const li = doc.createElement('li');
              li.textContent = text;
              el.replaceChild(li, child);
              return li;
            });
          } else {
            child.remove();
          }
        }
      }
    } else if (el.tagName === 'PRE') {
      const code = el.querySelector('code');
      if (!code || el.childNodes.length !== 1 || code.firstElementChild) {
        replaceWithText(code ?? el, () => {
          const cleanCode = doc.createElement('code');
          cleanCode.textContent = (code ?? el).textContent ?? '';
          el.replaceChildren(cleanCode);
          return cleanCode;
        });
      } else {
        stripDisallowedAttrs(code);
      }
    } else {
      cleanInline(el);
    }
  }

  const restoreSel = (): void => {
    if (!sel || !sc || !ec || !root.contains(sc) || !root.contains(ec)) return;
    const nodeLen = (n: Node): number => (n.nodeType === 3 ? (n as Text).data.length : n.childNodes.length);
    const cso = Math.max(0, Math.min(so, nodeLen(sc)));
    const ceo = Math.max(0, Math.min(eo, nodeLen(ec)));
    const cur = sel.rangeCount > 0 ? sel.getRangeAt(0) : null;
    if (!cur || cur.startContainer !== sc || cur.startOffset !== cso || cur.endContainer !== ec || cur.endOffset !== ceo) {
      const nr = doc.createRange();
      nr.setStart(sc, cso);
      nr.setEnd(ec, ceo);
      sel.removeAllRanges();
      sel.addRange(nr);
    }
  };
  restoreSel();
}

function replaceTag(doc: Document, el: HTMLElement, nextTag: string): HTMLElement {
  const next = doc.createElement(nextTag);
  while (el.firstChild) next.appendChild(el.firstChild);
  el.parentNode?.replaceChild(next, el);
  return next;
}

function unwrapElement(doc: Document, el: HTMLElement): Text {
  const text = cleanText(el.textContent ?? '');
  const tn = doc.createTextNode(text);
  el.parentNode?.replaceChild(tn, el);
  return tn;
}

function stripStaleZws(doc: Document, root: HTMLElement): void {
  const sel = doc.defaultView?.getSelection();
  const focusNode = sel?.rangeCount ? sel.getRangeAt(0).startContainer : null;
  const focusOff = sel?.rangeCount ? sel.getRangeAt(0).startOffset : 0;
  const walker = doc.createTreeWalker(root, 4 /* NodeFilter.SHOW_TEXT */);
  const nodes: Text[] = [];
  let n: Node | null;
  while ((n = walker.nextNode())) nodes.push(n as Text);
  for (const t of nodes) {
    if (!t.data.includes(ZWS)) continue;
    if (t.data === ZWS) {
      // Keep solitary ZWS only if caret is currently in it and right after an inline span.
      if (t === focusNode && t.previousSibling?.nodeType === 1 && INLINE_TAGS.has((t.previousSibling as HTMLElement).tagName)) {
        continue;
      }
      t.remove();
      continue;
    }
    const before = t === focusNode ? t.data.slice(0, focusOff) : '';
    const removedBefore = before.length - cleanText(before).length;
    t.data = cleanText(t.data);
    if (t === focusNode && sel) setDomCaret(doc, t, Math.max(0, focusOff - removedBefore));
  }
}

function unwrapFormattedBlockToP(doc: Document, root: HTMLElement, block: HTMLElement): HTMLElement {
  const p = doc.createElement('p');
  if (block.tagName === 'PRE') {
    const raw = cleanText(block.textContent ?? '');
    if (raw) p.appendChild(doc.createTextNode(raw));
    else p.appendChild(makeSentinelBr(doc));
    root.replaceChild(p, block);
    return p;
  }
  if (block.tagName === 'LI') {
    const list = block.parentElement;
    while (block.firstChild) p.appendChild(block.firstChild);
    if (!cleanText(p.textContent ?? '')) p.replaceChildren(makeSentinelBr(doc));
    if (!list || (list.tagName !== 'UL' && list.tagName !== 'OL')) {
      block.replaceWith(p);
      return p;
    }
    const items = Array.from(list.children).filter((c) => c.tagName === 'LI');
    const idx = items.indexOf(block);
    if (items.length === 1) {
      root.replaceChild(p, list);
    } else if (idx === 0) {
      root.insertBefore(p, list);
      block.remove();
    } else if (idx === items.length - 1) {
      root.insertBefore(p, list.nextSibling);
      block.remove();
    } else {
      const afterList = doc.createElement(list.tagName.toLowerCase());
      for (const tail of items.slice(idx + 1)) afterList.appendChild(tail);
      block.remove();
      root.insertBefore(p, list.nextSibling);
      root.insertBefore(afterList, p.nextSibling);
    }
    return p;
  }
  while (block.firstChild) p.appendChild(block.firstChild);
  if (!cleanText(p.textContent ?? '')) p.replaceChildren(makeSentinelBr(doc));
  root.replaceChild(p, block);
  return p;
}

interface AutoformatRevert {
  readonly kind: 'inline' | 'block';
  readonly node: HTMLElement;
  readonly rawMinusLast: string;
}

interface UndoSnap {
  readonly md: string;
  readonly start: number;
  readonly end: number;
}

export function attachOmniboxMarkdownEditor(
  el: HTMLDivElement,
  opts: {
    readonly allowQuote: () => boolean;
    readonly isMac: () => boolean;
    readonly onChange: (md: string) => void;
    readonly onUserEdit: () => void;
    readonly matchTokenDelete?: (r: Range, md: string, caret: number) => { readonly start: number; readonly end: number } | null;
  },
): OmniboxMarkdownController {
  const doc = el.ownerDocument;
  const inp = el as OmniboxInputElement;
  let composing = false;
  let disabled = false;
  let lastSel = { start: 0, end: 0 };
  let lastAuto: AutoformatRevert | null = null;
  let cleanProgrammaticMd: string | null = '';
  const undoStack: UndoSnap[] = [];
  const redoStack: UndoSnap[] = [];

  inp.contentEditable = 'true';
  inp.spellcheck = true;
  inp.tabIndex = 0;
  inp.setAttribute('data-empty', '');

  const currentMd = (): string => serializeOmniboxDom(inp);

  const readSel = (forceDom = false): { start: number; end: number } => {
    const len = currentMd().length;
    if (len === 0) { lastSel = { start: 0, end: 0 }; return lastSel; }
    if (forceDom || doc.activeElement === inp) {
      const sel = doc.defaultView?.getSelection();
      if (sel && sel.rangeCount > 0 && inp.contains(sel.anchorNode) && inp.contains(sel.focusNode)) {
        const r = sel.getRangeAt(0);
        const s = domPointToMdOffset(inp, r.startContainer, r.startOffset);
        const e = domPointToMdOffset(inp, r.endContainer, r.endOffset);
        lastSel = { start: Math.min(s, e), end: Math.max(s, e) };
        return lastSel;
      }
    }
    return { start: Math.min(lastSel.start, len), end: Math.min(lastSel.end, len) };
  };

  const applySel = (start: number, end: number): void => {
    const len = currentMd().length;
    const s = Math.max(0, Math.min(len, start));
    const e = Math.max(s, Math.min(len, end));
    lastSel = { start: s, end: e };
    if (doc.activeElement !== inp) return;
    const sel = doc.defaultView?.getSelection();
    if (!sel) return;
    const p1 = mdOffsetToDomPoint(inp, s);
    const p2 = s === e ? p1 : mdOffsetToDomPoint(inp, e);
    const r = doc.createRange();
    r.setStart(p1.node, p1.offset);
    r.setEnd(p2.node, p2.offset);
    sel.removeAllRanges();
    sel.addRange(r);
  };

  const syncEmptyAttr = (): void => {
    const emptyPlain = !composing && !hasFormattedBlock(inp) && cleanText(inp.textContent ?? '').length === 0;
    if (emptyPlain && inp.childNodes.length > 0) inp.replaceChildren();
    inp.toggleAttribute('data-empty', emptyPlain);
  };

  const pushUndo = (): void => {
    const sel = readSel();
    const snap: UndoSnap = { md: currentMd(), start: sel.start, end: sel.end };
    const top = undoStack[undoStack.length - 1];
    if (top && top.md === snap.md && top.start === snap.start && top.end === snap.end) return;
    undoStack.push(snap);
    if (undoStack.length > MAX_UNDO) undoStack.shift();
    redoStack.length = 0;
  };

  let internalDispatch = false;
  const notifyMutation = (): void => {
    syncEmptyAttr();
    readSel();
    opts.onChange(currentMd());
    internalDispatch = true;
    try { inp.dispatchEvent(new Event('input', { bubbles: true })); } finally { internalDispatch = false; }
  };

  const isPlain = (): boolean => inp.getAttribute('aria-multiline') === 'false';
  const setValue = (next: string, preserveSelection = false): void => {
    lastAuto = null;
    const prevSel = preserveSelection ? readSel() : null;
    if (next && isPlain()) {
      const existing = getSinglePlainTextNode(inp);
      if (existing) {
        if (existing.data !== next) existing.data = next;
      } else {
        const p = doc.createElement('p');
        p.appendChild(doc.createTextNode(next));
        inp.replaceChildren(p);
      }
      inp.removeAttribute('data-empty');
    } else {
      renderMarkdownToOmniboxDom(doc, inp, next, { allowQuote: opts.allowQuote() });
    }
    syncEmptyAttr();
    cleanProgrammaticMd = next;
    const pos = prevSel ? Math.min(prevSel.start, next.length) : next.length;
    lastSel = { start: pos, end: prevSel ? Math.min(prevSel.end, next.length) : pos };
    if (doc.activeElement === inp) applySel(lastSel.start, lastSel.end);
  };

  Object.defineProperties(inp, {
    value: {
      configurable: true,
      get: () => currentMd(),
      set: (v: string) => setValue(String(v ?? '')),
    },
    placeholder: {
      configurable: true,
      get: () => inp.getAttribute('data-placeholder') ?? '',
      set: (v: string) => {
        if (v) inp.setAttribute('data-placeholder', v);
        else inp.removeAttribute('data-placeholder');
      },
    },
    selectionStart: {
      configurable: true,
      get: () => readSel().start,
      set: (v: number) => applySel(v, Math.max(v, readSel().end)),
    },
    selectionEnd: {
      configurable: true,
      get: () => readSel().end,
      set: (v: number) => applySel(Math.min(readSel().start, v), v),
    },
    disabled: {
      configurable: true,
      get: () => disabled,
      set: (v: boolean) => {
        disabled = Boolean(v);
        inp.contentEditable = disabled ? 'false' : 'true';
        inp.tabIndex = disabled ? -1 : 0;
        if (disabled) inp.setAttribute('aria-disabled', 'true');
        else inp.removeAttribute('aria-disabled');
      },
    },
    setSelectionRange: {
      configurable: true,
      value: (start: number, end: number) => applySel(start, end),
    },
    select: {
      configurable: true,
      value: () => {
        const len = currentMd().length;
        applySel(0, len);
      },
    },
  });

  // Restore saved caret when focused programmatically without an existing inner selection.
  inp.addEventListener('focus', () => {
    const sel = doc.defaultView?.getSelection();
    if (!sel || sel.rangeCount === 0 || !inp.contains(sel.anchorNode)) {
      applySel(lastSel.start, lastSel.end);
    }
  });
  inp.addEventListener('blur', () => { readSel(true); });

  const onSelectionChange = (): void => {
    if (doc.activeElement === inp) {
      readSel();
      if (lastAuto && !inp.contains(lastAuto.node)) lastAuto = null;
    }
  };
  const bindSignal = (sig: AbortSignal): void => {
    doc.addEventListener('selectionchange', onSelectionChange, { signal: sig });
  };

  inp.addEventListener('compositionstart', () => { composing = true; lastAuto = null; syncEmptyAttr(); });
  inp.addEventListener('compositionend', () => {
    composing = false;
    sanitizeDomInPlace(doc, inp);
    syncEmptyAttr();
    opts.onChange(currentMd());
  });

  // Plain-text-only XSS-safe paste & drop.
  const insertPlainText = (rawText: string): void => {
    lastAuto = null;
    pushUndo();
    const raw = rawText.replace(/\r\n?/g, '\n');
    if (!raw) return;
    const sel = doc.defaultView?.getSelection();
    if (!sel || sel.rangeCount === 0 || !inp.contains(sel.anchorNode)) {
      setValue(currentMd() + raw);
      notifyMutation();
      return;
    }
    const r = sel.getRangeAt(0);
    const inPre = closestEditableBlock(inp, r.startContainer)?.tagName === 'PRE';
    r.deleteContents();
    let caretNode: Node = inp;
    let caretOff = 0;
    if (inPre || !raw.includes('\n')) {
      const tn = doc.createTextNode(raw);
      r.insertNode(tn);
      caretNode = tn;
      caretOff = tn.data.length;
    } else {
      const parts = raw.split('\n');
      const blk = closestEditableBlock(inp, r.startContainer);
      if (!blk) {
        for (const pText of parts) {
          const p = doc.createElement('p');
          p.appendChild(pText ? doc.createTextNode(pText) : makeSentinelBr(doc));
          inp.appendChild(p);
        }
        const lastP = inp.lastElementChild!;
        const lastNode = lastP.lastChild;
        if (lastNode?.nodeType === 3) { caretNode = lastNode; caretOff = (lastNode as Text).data.length; }
        else { caretNode = lastP; caretOff = 0; }
      } else {
        const tailRange = doc.createRange();
        tailRange.selectNodeContents(blk);
        tailRange.setStart(r.endContainer, r.endOffset);
        const tailFrag = tailRange.extractContents();
        const firstTn = doc.createTextNode(parts[0]!);
        r.insertNode(firstTn);
        let anchor: HTMLElement = blk;
        for (let idx = 1; idx < parts.length; idx++) {
          const nextP = doc.createElement('p');
          if (parts[idx]) nextP.appendChild(doc.createTextNode(parts[idx]!));
          if (idx === parts.length - 1) nextP.appendChild(tailFrag);
          if (!cleanText(nextP.textContent ?? '')) nextP.replaceChildren(makeSentinelBr(doc));
          inp.insertBefore(nextP, anchor.nextSibling);
          anchor = nextP;
        }
        const firstChild = anchor.firstChild;
        if (firstChild?.nodeType === 3) { caretNode = firstChild; caretOff = parts[parts.length - 1]!.length; }
        else { caretNode = anchor; caretOff = 0; }
      }
    }
    sanitizeDomInPlace(doc, inp);
    if (inp.contains(caretNode)) setDomCaret(doc, caretNode, caretOff);
    notifyMutation();
  };

  inp.addEventListener('paste', (e) => {
    if (disabled) return;
    e.preventDefault();
    insertPlainText(e.clipboardData?.getData('text/plain') ?? '');
  });
  inp.addEventListener('drop', (e) => {
    if (disabled) return;
    e.preventDefault();
    insertPlainText(e.dataTransfer?.getData('text/plain') ?? '');
  });
  const stepHistory = (e: Event, redo: boolean): void => {
    const snap = (redo ? redoStack : undoStack).pop();
    if (!snap) return;
    e.preventDefault();
    const curSel = readSel();
    (redo ? undoStack : redoStack).push({ md: currentMd(), start: curSel.start, end: curSel.end });
    setValue(snap.md);
    applySel(snap.start, snap.end);
    notifyMutation();
  };
  inp.addEventListener('beforeinput', (e) => {
    const t = e.inputType;
    if (t === 'insertFromDrop') e.preventDefault();
    else if (!e.cancelable || e.defaultPrevented || disabled || composing) return;
    else if (t === 'deleteContentBackward' && !e.isComposing) handleBackspace(e);
    else if (t === 'historyUndo' || t === 'historyRedo') stepHistory(e, t === 'historyRedo');
  });

  // Live auto-formatting on user input (skipped during IME composition).
  inp.addEventListener('input', (e) => {
    if (internalDispatch) return;
    if (composing || (e as InputEvent).isComposing) {
      cleanProgrammaticMd = null;
      inp.removeAttribute('data-empty');
      opts.onChange(currentMd());
      return;
    }
    const it = (e as InputEvent).inputType;
    const isIns = it === 'insertText';
    const isUser = e.isTrusted || isIns;
    if (!isUser && cleanProgrammaticMd !== null) {
      const tn = getSinglePlainTextNode(inp);
      if ((cleanProgrammaticMd === '' && inp.childNodes.length === 0) || (cleanProgrammaticMd !== '' && tn && cleanText(tn.data) === cleanProgrammaticMd)) {
        readSel();
        opts.onChange(cleanProgrammaticMd);
        return;
      }
    }
    cleanProgrammaticMd = null;
    if (isUser) lastAuto = null;
    sanitizeDomInPlace(doc, inp);
    if (isUser) stripStaleZws(doc, inp);
    syncEmptyAttr();

    const sel = doc.defaultView?.getSelection();
    if (isIns && !isPlain() && sel && sel.rangeCount > 0 && sel.isCollapsed && inp.contains(sel.anchorNode)) {
      const r = sel.getRangeAt(0);
      if (r.startContainer.nodeType === 3) {
        const tn = r.startContainer as Text;
        const off = r.startOffset;
        const block = closestEditableBlock(inp, tn);
        const inInline = closestInlineSpan(inp, tn);
        // 1. Block auto-trigger at start of plain <p>.
        if (block && block.tagName === 'P' && !inInline) {
          const preRange = doc.createRange();
          preRange.selectNodeContents(block);
          preRange.setEnd(tn, off);
          const beforeBlock = cleanText(preRange.toString());
          const bMatch = matchBlockMarkdownTrigger(beforeBlock, {
            allowQuote: opts.allowQuote() || block !== inp.firstElementChild,
          });
          if (bMatch) {
            pushUndo();
            const afterRange = doc.createRange();
            afterRange.selectNodeContents(block);
            afterRange.setStart(tn, off);
            const restFrag = afterRange.extractContents();
            let created: HTMLElement;
            if (bMatch.kind === 'ul' || bMatch.kind === 'ol') {
              const li = doc.createElement('li');
              li.appendChild(restFrag);
              if (!cleanText(li.textContent ?? '')) li.replaceChildren(makeSentinelBr(doc));
              const prev = block.previousElementSibling;
              if (prev?.tagName === bMatch.kind.toUpperCase() && (bMatch.kind === 'ul' || bMatch.start === olStart(prev) + prev.children.length)) {
                prev.appendChild(li);
                block.remove();
              } else {
                const list = doc.createElement(bMatch.kind);
                if (bMatch.start !== undefined && bMatch.start !== 1) list.setAttribute('start', String(bMatch.start));
                list.appendChild(li);
                inp.replaceChild(list, block);
              }
              created = li;
            } else {
              const nextEl = doc.createElement(bMatch.kind);
              nextEl.appendChild(restFrag);
              if (!cleanText(nextEl.textContent ?? '')) nextEl.replaceChildren(makeSentinelBr(doc));
              inp.replaceChild(nextEl, block);
              created = nextEl;
            }
            setDomCaret(doc, created, 0);
            lastAuto = { kind: 'block', node: created, rawMinusLast: bMatch.raw.slice(0, -1) };
            syncEmptyAttr();
            readSel();
            opts.onChange(currentMd());
            opts.onUserEdit();
            return;
          }
        }
        // 2. Inline auto-trigger (suppressed inside <code>/<pre> and on leading /commands).
        const bt = block === inp.firstElementChild && block?.tagName === 'P' ? cleanText(block.textContent ?? '') : '';
        const isLeadingCommand = bt.startsWith('/') || (bt.startsWith('>') && !bt.startsWith('> '));
        if (block && block.tagName !== 'PRE' && !inInline && !isLeadingCommand) {
          const before = tn.data.slice(0, off);
          const im = matchInlineMarkdownTrigger(before);
          if (im) {
            pushUndo();
            const prefix = before.slice(0, im.start);
            const suffix = tn.data.slice(off);
            const span = doc.createElement(im.tag);
            if (im.tag === 'a' && im.href) {
              span.setAttribute('data-href', im.href);
              span.setAttribute('tabindex', '-1');
            }
            span.appendChild(doc.createTextNode(im.text));
            const parent = tn.parentNode!;
            if (prefix) parent.insertBefore(doc.createTextNode(prefix), tn);
            parent.insertBefore(span, tn);
            let caretNode: Text;
            let caretOff: number;
            if (suffix) {
              caretNode = doc.createTextNode(suffix);
              parent.insertBefore(caretNode, tn);
              caretOff = 0;
            } else {
              caretNode = doc.createTextNode(ZWS);
              parent.insertBefore(caretNode, tn);
              caretOff = 1;
            }
            tn.remove();
            setDomCaret(doc, caretNode, caretOff);
            lastAuto = { kind: 'inline', node: span, rawMinusLast: im.raw.slice(0, -1) };
            syncEmptyAttr();
            readSel();
            opts.onChange(currentMd());
            opts.onUserEdit();
            return;
          }
        }
      }
    }
    readSel();
    opts.onChange(currentMd());
  });

  const handleInlineShortcut = (tag: 'strong' | 'em' | 'code' | 's'): boolean => {
    const sel = doc.defaultView?.getSelection();
    if (!sel || sel.rangeCount === 0 || !inp.contains(sel.anchorNode)) return false;
    const r = sel.getRangeAt(0);
    const block = closestEditableBlock(inp, r.startContainer);
    if (block?.tagName === 'PRE') return false;
    const existing = closestInlineSpan(inp, r.startContainer);
    if (r.collapsed) {
      if (existing && existing.tagName === tag.toUpperCase()) {
        pushUndo();
        const tn = unwrapElement(doc, existing);
        setDomCaret(doc, tn, tn.data.length);
        notifyMutation();
        return true;
      }
      return false;
    }
    if (existing && existing.tagName === tag.toUpperCase() && existing.contains(r.endContainer)) {
      pushUndo();
      const tn = unwrapElement(doc, existing);
      const nr = doc.createRange();
      nr.selectNodeContents(tn);
      sel.removeAllRanges();
      sel.addRange(nr);
      notifyMutation();
      return true;
    }
    const text = cleanText(r.toString());
    if (!text || text.includes('\n')) return false;
    pushUndo();
    r.deleteContents();
    const span = doc.createElement(tag);
    span.appendChild(doc.createTextNode(text));
    r.insertNode(span);
    const nr = doc.createRange();
    nr.selectNodeContents(span);
    sel.removeAllRanges();
    sel.addRange(nr);
    notifyMutation();
    return true;
  };

  const handleBackspace = (e: Event): boolean => {
    const sel = doc.defaultView?.getSelection();
    if (!sel || sel.rangeCount === 0 || !sel.isCollapsed || !inp.contains(sel.anchorNode)) return false;
    const r = sel.getRangeAt(0);

    // 1. Immediate post-autoformat revert.
    if (lastAuto && inp.contains(lastAuto.node)) {
      const auto = lastAuto;
      lastAuto = null;
      if (auto.kind === 'inline') {
        const afterAuto =
          (r.startContainer.nodeType === 3 &&
            r.startContainer.previousSibling === auto.node &&
            ((r.startContainer as Text).data === ZWS ? r.startOffset === 1 : r.startOffset === 0)) ||
          (r.startContainer === auto.node.parentNode &&
            auto.node.parentNode!.childNodes[r.startOffset - 1] === auto.node);
        if (afterAuto) {
          e.preventDefault();
          const nextSib = auto.node.nextSibling;
          if (nextSib?.nodeType === 3 && (nextSib as Text).data === ZWS) nextSib.remove();
          const rawTn = doc.createTextNode(auto.rawMinusLast);
          auto.node.parentNode!.replaceChild(rawTn, auto.node);
          setDomCaret(doc, rawTn, rawTn.data.length);
          notifyMutation();
          return true;
        }
      } else if (auto.kind === 'block' && isCaretAtBlockStart(auto.node, r)) {
        e.preventDefault();
        const p = unwrapFormattedBlockToP(doc, inp, auto.node);
        const rawTn = doc.createTextNode(auto.rawMinusLast);
        if (!cleanText(p.textContent ?? '')) p.replaceChildren(rawTn);
        else p.insertBefore(rawTn, p.firstChild);
        setDomCaret(doc, rawTn, rawTn.data.length);
        notifyMutation();
        return true;
      }
    }
    lastAuto = null;

    // 2. Boundary unwrap of an already-formatted inline span (at end/after or start).
    const insideSpan = closestInlineSpan(inp, r.startContainer);
    if (insideSpan) {
      const spanLen = cleanText(insideSpan.textContent ?? '').length;
      const pre = doc.createRange();
      pre.selectNodeContents(insideSpan);
      pre.setEnd(r.startContainer, r.startOffset);
      const localOff = cleanText(pre.toString()).length;
      if (localOff === 0 || localOff === spanLen) {
        e.preventDefault();
        pushUndo();
        const tn = unwrapElement(doc, insideSpan);
        setDomCaret(doc, tn, localOff === 0 ? 0 : tn.data.length);
        notifyMutation();
        return true;
      }
      return false;
    }
    // Check if caret sits immediately after an inline span in sibling text / parent.
    let prevSpan: HTMLElement | null = null;
    if (r.startContainer.nodeType === 3) {
      const tn = r.startContainer as Text;
      const atStart = tn.data === ZWS ? r.startOffset <= 1 : r.startOffset === 0;
      if (atStart && tn.previousSibling?.nodeType === 1 && INLINE_TAGS.has((tn.previousSibling as HTMLElement).tagName)) {
        prevSpan = tn.previousSibling as HTMLElement;
        if (tn.data === ZWS) tn.remove();
      }
    } else if (r.startContainer.nodeType === 1 && r.startOffset > 0) {
      const prev = r.startContainer.childNodes[r.startOffset - 1];
      if (prev?.nodeType === 1 && INLINE_TAGS.has((prev as HTMLElement).tagName)) prevSpan = prev as HTMLElement;
    }
    if (prevSpan) {
      e.preventDefault();
      pushUndo();
      const tn = unwrapElement(doc, prevSpan);
      setDomCaret(doc, tn, tn.data.length);
      notifyMutation();
      return true;
    }

    // 3. Offset 0 of a formatted block (<li>, <h1>..<h3>, <blockquote>, <pre><code>).
    const block = closestEditableBlock(inp, r.startContainer);
    if (block && block.tagName !== 'P' && isCaretAtBlockStart(block, r)) {
      e.preventDefault();
      pushUndo();
      const p = unwrapFormattedBlockToP(doc, inp, block);
      const first = p.firstChild;
      if (first?.nodeType === 3) setDomCaret(doc, first, 0);
      else setDomCaret(doc, p, 0);
      notifyMutation();
      return true;
    }
    const del = block?.tagName !== 'PRE' ? opts.matchTokenDelete?.(r, currentMd(), readSel().start) : null;
    if (del) {
      e.preventDefault();
      pushUndo();
      const p = mdOffsetToDomPoint(inp, del.start);
      r.setStart(p.node, p.offset);
      r.deleteContents();
      setDomCaret(doc, p.node, p.offset);
      notifyMutation();
      return true;
    }
    return false;
  };

  const handleShiftEnter = (e: KeyboardEvent): void => {
    e.preventDefault();
    lastAuto = null;
    pushUndo();
    const sel = doc.defaultView?.getSelection();
    const r = sel && sel.rangeCount > 0 && inp.contains(sel.anchorNode) ? sel.getRangeAt(0) : null;
    r?.deleteContents();
    const block = r ? closestEditableBlock(inp, r.startContainer) : null;
    if (!r || !block) {
      const p = doc.createElement('p');
      p.appendChild(makeSentinelBr(doc));
      inp.appendChild(p);
      setDomCaret(doc, p, 0);
      notifyMutation();
      return;
    }
    if (block.tagName === 'PRE') {
      const code = block.querySelector('code') ?? block;
      const preRange = doc.createRange();
      preRange.selectNodeContents(code);
      preRange.setEnd(r.startContainer, r.startOffset);
      const off = cleanText(preRange.toString()).length;
      const curText = cleanText(code.textContent ?? '');
      const nextText = `${curText.slice(0, off)}\n${curText.slice(off)}`;
      const tn = doc.createTextNode(nextText);
      code.replaceChildren(tn);
      if (nextText.endsWith('\n')) code.appendChild(makeSentinelBr(doc));
      setDomCaret(doc, tn, off + 1);
      notifyMutation();
      return;
    }
    if (block.tagName === 'P') {
      const fence = matchFenceOpenLine(cleanText(block.textContent ?? ''));
      if (fence) {
        const pre = doc.createElement('pre');
        if (fence.lang) pre.setAttribute('data-lang', fence.lang);
        const code = doc.createElement('code');
        code.appendChild(makeSentinelBr(doc));
        pre.appendChild(code);
        inp.replaceChild(pre, block);
        setDomCaret(doc, code, 0);
        notifyMutation();
        return;
      }
    }
    if (block.tagName === 'LI') {
      if (!cleanText(block.textContent ?? '')) {
        const p = unwrapFormattedBlockToP(doc, inp, block);
        setDomCaret(doc, p, 0);
        notifyMutation();
        return;
      }
      const tail = doc.createRange();
      tail.selectNodeContents(block);
      tail.setStart(r.endContainer, r.endOffset);
      const frag = tail.extractContents();
      const nextLi = doc.createElement('li');
      nextLi.appendChild(frag);
      if (!cleanText(nextLi.textContent ?? '')) nextLi.replaceChildren(makeSentinelBr(doc));
      if (!cleanText(block.textContent ?? '')) block.replaceChildren(makeSentinelBr(doc));
      block.parentNode!.insertBefore(nextLi, block.nextSibling);
      setDomCaret(doc, nextLi, 0);
      notifyMutation();
      return;
    }
    // Split <p>, <h1>..<h3>, or <blockquote> into a new <p> below.
    const tail = doc.createRange();
    tail.selectNodeContents(block);
    tail.setStart(r.endContainer, r.endOffset);
    const frag = tail.extractContents();
    const nextP = doc.createElement('p');
    nextP.appendChild(frag);
    if (!cleanText(nextP.textContent ?? '')) nextP.replaceChildren(makeSentinelBr(doc));
    if (!cleanText(block.textContent ?? '')) block.replaceChildren(makeSentinelBr(doc));
    inp.insertBefore(nextP, block.nextSibling);
    setDomCaret(doc, nextP, 0);
    notifyMutation();
  };

  const handleEnterKey = (popupOpen: boolean): boolean => {
    if (popupOpen || composing) return false;
    const sel = doc.defaultView?.getSelection();
    if (!sel || sel.rangeCount === 0 || !inp.contains(sel.anchorNode)) return false;
    const r = sel.getRangeAt(0);
    const block = closestEditableBlock(inp, r.startContainer);
    if (!block) return false;
    if (block.tagName === 'P') {
      const fence = matchFenceOpenLine(cleanText(block.textContent ?? ''));
      if (fence) {
        // Do not open a new code block if this ``` is closing an earlier unclosed ``` on a prior line.
        let priorFences = 0;
        for (let sib = block.previousElementSibling; sib; sib = sib.previousElementSibling) {
          if (sib.tagName !== 'PRE') {
            const matches = cleanText(sib.textContent ?? '').match(/```/g);
            if (matches) priorFences += matches.length;
          }
        }
        if (priorFences % 2 === 1) return false;
        pushUndo();
        lastAuto = null;
        const pre = doc.createElement('pre');
        if (fence.lang) pre.setAttribute('data-lang', fence.lang);
        const code = doc.createElement('code');
        code.appendChild(makeSentinelBr(doc));
        pre.appendChild(code);
        inp.replaceChild(pre, block);
        setDomCaret(doc, code, 0);
        notifyMutation();
        return true;
      }
    }
    if (block.tagName === 'PRE') {
      const code = block.querySelector('code') ?? block;
      const txt = cleanText(code.textContent ?? '');
      if (txt === '```' || txt.endsWith('\n```')) {
        pushUndo();
        const stripped = txt === '```' ? '' : txt.slice(0, -4);
        code.replaceChildren(stripped ? doc.createTextNode(stripped) : makeSentinelBr(doc));
        const nextP = doc.createElement('p');
        nextP.appendChild(makeSentinelBr(doc));
        inp.insertBefore(nextP, block.nextSibling);
        setDomCaret(doc, nextP, 0);
        notifyMutation();
        return true;
      }
    }
    return false;
  };

  inp.addEventListener('keydown', (e) => {
    if (disabled || composing || e.isComposing || e.keyCode === 229) return;
    const mod = opts.isMac() ? e.metaKey && !e.ctrlKey : e.ctrlKey && !e.metaKey;
    if (mod && !e.altKey) {
      const k = e.key.toLowerCase();
      if (k === 'z') { stepHistory(e, e.shiftKey); return; }
      if (!e.shiftKey && k === 'b') { e.preventDefault(); handleInlineShortcut('strong'); return; }
      if (!e.shiftKey && k === 'i') { e.preventDefault(); handleInlineShortcut('em'); return; }
      if (!e.shiftKey && k === 'e') { e.preventDefault(); handleInlineShortcut('code'); return; }
      if (e.shiftKey && k === 'x') { e.preventDefault(); handleInlineShortcut('s'); return; }
    }
    const plain = !e.ctrlKey && !e.metaKey && !e.altKey;
    if (plain && e.key === 'Backspace' && !e.defaultPrevented && !e.shiftKey) handleBackspace(e);
    else if (plain && e.key === 'Enter' && e.shiftKey) handleShiftEnter(e);
    else if (plain && e.key.length === 1) lastAuto = null;
  });

  return {
    element: inp,
    isComposing: () => composing,
    getValue: currentMd,
    setValue,
    handleEnterKey,
    insertNewline: handleShiftEnter,
    syncPlaceholder: (text: string) => { inp.placeholder = text; },
    clearHistory: () => { undoStack.length = 0; redoStack.length = 0; lastAuto = null; },
    bindSignal,
  };
}
