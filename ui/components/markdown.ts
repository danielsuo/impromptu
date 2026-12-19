// <imp-markdown> — Sanitized zero-dep GFM renderer w/ @scope donut, isSafeUrl & prefix-stable streaming (ui/SPEC.md §7.3 #27).
import { isSafeUrl } from '../core/format';
import { type ImpCodeBlock, defineCodeBlock } from './code_block';

export type MdAlign = 'start' | 'center' | 'end';
export interface MdListItem { readonly text: string; readonly task: boolean | null; }
export type MdBlock =
  | { readonly kind: 'h'; readonly sig: string; readonly level: 1 | 2 | 3 | 4 | 5 | 6; readonly text: string }
  | { readonly kind: 'p'; readonly sig: string; readonly text: string }
  | { readonly kind: 'hr'; readonly sig: string }
  | { readonly kind: 'code'; readonly sig: string; readonly lang: string; readonly code: string; readonly open: boolean }
  | { readonly kind: 'embed'; readonly sig: string; readonly url: string; readonly title: string }
  | { readonly kind: 'quote'; readonly sig: string; readonly inner: string }
  | { readonly kind: 'list'; readonly sig: string; readonly ordered: boolean; readonly start: number; readonly items: readonly MdListItem[] }
  | { readonly kind: 'table'; readonly sig: string; readonly head: readonly string[]; readonly align: readonly MdAlign[]; readonly rows: readonly (readonly string[])[] };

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
const FENCE_RE = /^ {0,3}(`{3,}|~{3,})(.*)$/;
const LIST_RE = /^ {0,3}(?:([-*+])|(\d{1,9})[.)])[ \t]+(.*)$/;
const openFence = (l: string): RegExpExecArray | null => { const m = FENCE_RE.exec(l); return m && !(m[1]![0] === '`' && m[2]!.includes('`')) ? m : null; };
const closesFence = (l: string, ch: string, len: number): boolean => { const t = l.replace(/^ {0,3}/, '').replace(/[ \t]+$/, ''); return t.length >= len && !t.replaceAll(ch, ''); };

function splitCells(row: string): string[] {
  const s = row.trim().replace(/^\|/, '').replace(/(\\*)\|$/, (m, bs: string) => (bs.length % 2 ? m : bs)), cells: string[] = [];
  let cur = '';
  for (let i = 0; i < s.length; i++) {
    if (s[i] === '\\' && (s[i + 1] === '|' || s[i + 1] === '\\')) { cur += s[++i]!; }
    else if (s[i] === '|') { cells.push(cur.trim()); cur = ''; } else cur += s[i];
  }
  cells.push(cur.trim()); return cells;
}
function parseDelim(line: string, cols: number): MdAlign[] | null {
  if (!cols || !line.includes('|') || !line.includes('-')) return null;
  const cs = splitCells(line);
  return cs.length === cols && cs.every((c) => /^:?-{1,}:?$/.test(c))
    ? cs.map((c): MdAlign => c.startsWith(':') && c.endsWith(':') ? 'center' : c.endsWith(':') ? 'end' : 'start') : null;
}

export function parseMarkdownBlocks(src: string, streaming = false): readonly MdBlock[] {
  const norm = (typeof src === 'string' ? src : '').replace(/\r\n?/g, '\n');
  if (!norm) return [];
  const lines = norm.split('\n'), n = lines.length, out: MdBlock[] = [];
  for (let i = 0; i < n; ) {
    const line = lines[i]!;
    if (!line.trim()) { i++; continue; }
    if (streaming && i === n - 1 && /^ {0,3}(?:`{1,2}|~{1,2})$/.test(line)) break;
    const fm = openFence(line);
    if (fm) {
      const ch = fm[1]![0]!, len = fm[1]!.length, body: string[] = [];
      let j = i + 1, closed = false;
      while (j < n) { if (closesFence(lines[j]!, ch, len)) { closed = true; j++; break; } body.push(lines[j]!); j++; }
      if (streaming && !closed && i === n - 1) break;
      const [tag = '', ...rest] = fm[2]!.trim().split(/\s+/), code = body.join('\n'), open = streaming && !closed;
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
      const q: string[] = []; while (i < n && /^ {0,3}>/.test(lines[i]!)) q.push(lines[i++]!.replace(/^ {0,3}> ?/, ''));
      const inner = q.join('\n'); out.push({ kind: 'quote', sig: `Q:${inner}`, inner }); continue;
    }
    if (line.includes('|') && i + 1 < n) {
      const head = splitCells(line), align = parseDelim(lines[i + 1]!, head.length);
      if (align) {
        const rows: string[][] = []; i += 2;
        while (i < n && lines[i]!.trim() && lines[i]!.includes('|')) { const r = splitCells(lines[i++]!); rows.push(head.map((_, k) => r[k] ?? '')); }
        out.push({ kind: 'table', sig: `T:${head.join('\x1f')}\0${align.join(',')}\0${rows.map((r) => r.join('\x1f')).join('\n')}`, head, align, rows }); continue;
      }
    }
    const lm = LIST_RE.exec(line);
    if (lm) {
      const ordered = lm[2] !== undefined, start = ordered ? Number(lm[2]) : 1, items: MdListItem[] = [];
      while (i < n) {
        const cur = LIST_RE.exec(lines[i]!); if (!cur || (cur[2] !== undefined) !== ordered) break;
        const raw = [cur[3]!]; i++;
        while (i < n && lines[i]!.trim() && /^(?: {2,}|\t)/.test(lines[i]!) && !LIST_RE.test(lines[i]!)) raw.push(lines[i++]!.trim());
        const joined = raw.join('\n'), tm = /^\[([ xX])\][ \t]+([\s\S]*)$/.exec(joined);
        items.push(tm ? { task: tm[1]!.toLowerCase() === 'x', text: tm[2]! } : { task: null, text: joined });
      }
      out.push({ kind: 'list', sig: `L:${ordered ? start : 'u'}\0${items.map((x) => `${x.task}:${x.text}`).join('\x1e')}`, ordered, start, items }); continue;
    }
    const para: string[] = [line]; i++;
    while (i < n) {
      const nx = lines[i]!; if (!nx.trim()) break;
      if (para.length === 1 && /^ {0,3}(?:=+|-+)[ \t]*$/.test(nx)) {
        const lvl = (nx.trim()[0] === '=' ? 1 : 2) as 1 | 2, t = line.trim();
        out.push({ kind: 'h', sig: `H${lvl}:${t}`, level: lvl, text: t }); para.length = 0; i++; break;
      }
      if (openFence(nx) || ATX_RE.test(nx) || HR_RE.test(nx) || /^ {0,3}>/.test(nx) || LIST_RE.test(nx)) break;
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
  if (s[i] === '<') { const e = s.indexOf('>', i + 1); if (e < 0) return null; url = s.slice(i + 1, e); i = e + 1; }
  else for (let d = 0; i < n && s[i] !== ' ' && s[i] !== '\t'; i++) {
    if (s[i] === '\\' && i + 1 < n) { url += s[++i]; continue; }
    if (s[i] === '(') d++; else if (s[i] === ')') { if (!d) break; d--; }
    url += s[i];
  }
  while (i < n && (s[i] === ' ' || s[i] === '\t')) i++;
  if (s[i] === '"' || s[i] === "'") {
    const e = s.indexOf(s[i]!, i + 1); if (e < 0) return null;
    title = s.slice(i + 1, e); i = e + 1; while (i < n && (s[i] === ' ' || s[i] === '\t')) i++;
  }
  return s[i] === ')' ? { url, title, end: i + 1 } : null;
}
function closeBracket(s: string, open: number): number {
  for (let i = open + 1, d = 1; i < s.length; i++) {
    if (s[i] === '\\') { i++; continue; }
    if (s[i] === '[') d++; else if (s[i] === ']' && !--d) return i;
  }
  return -1;
}
function makeAnchor(doc: Document, safe: string, title = ''): HTMLAnchorElement {
  const a = doc.createElement('a'); a.setAttribute('href', safe); if (title) a.title = title;
  if (isExt(safe)) { a.target = '_blank'; a.rel = 'noopener noreferrer'; } else if (/^mailto:/i.test(safe)) a.rel = 'noopener noreferrer';
  return a;
}

function appendInline(doc: Document, host: Node, text: string, depth = 0, inLink = false): void {
  const n = text.length; let i = 0, buf = '';
  const flush = (): void => { if (buf) { host.appendChild(doc.createTextNode(buf)); buf = ''; } };
  while (i < n) {
    const c = text[i]!;
    if (c === '\\' && i + 1 < n) {
      if (text[i + 1] === '\n') { flush(); host.appendChild(doc.createElement('br')); }
      else buf += /[\\`*_{}[\]()#+\-.!|~<>]/.test(text[i + 1]!) ? text[i + 1]! : c + text[i + 1]!;
      i += 2; continue;
    }
    if (c === '\n') { if (buf.endsWith('  ')) { buf = buf.slice(0, -2); flush(); host.appendChild(doc.createElement('br')); } else buf += '\n'; i++; continue; }
    if (c === '`') {
      let k = i; while (text[k] === '`') k++;
      const ticks = text.slice(i, k), end = text.indexOf(ticks, k);
      if (end >= 0) {
        flush(); const raw = text.slice(k, end), trimmed = raw.length >= 2 && raw.startsWith(' ') && raw.endsWith(' ') && raw.trim() ? raw.slice(1, -1) : raw;
        host.appendChild(Object.assign(doc.createElement('code'), { textContent: trimmed })); i = end + ticks.length; continue;
      }
      buf += ticks; i = k; continue;
    }
    if (depth < 8 && ((!inLink && c === '[') || (c === '!' && text[i + 1] === '['))) {
      const img = c === '!', bo = img ? i + 1 : i, bc = closeBracket(text, bo);
      const dest = bc >= 0 && text[bc + 1] === '(' ? readDest(text, bc + 2) : null;
      if (dest) {
        flush(); const label = text.slice(bo + 1, bc), safe = sanitizeMarkdownUrl(dest.url, img);
        if (img) {
          if (safe) { const el = Object.assign(doc.createElement('img'), { src: safe, alt: label, loading: 'lazy' as const, decoding: 'async' as const, referrerPolicy: 'no-referrer' }); if (dest.title) el.title = dest.title; host.appendChild(el); }
          else if (label) { const sp = Object.assign(doc.createElement('span'), { textContent: label }); sp.dataset['blockedMedia'] = ''; host.appendChild(sp); }
        } else if (safe) { const a = makeAnchor(doc, safe, dest.title); appendInline(doc, a, label, depth + 1, true); host.appendChild(a); }
        else { const sp = doc.createElement('span'); sp.dataset['blockedLink'] = ''; appendInline(doc, sp, label, depth + 1, inLink); host.appendChild(sp); }
        i = dest.end; continue;
      }
    }
    if (depth < 8 && !inLink && c === '<') {
      const am = /^<(https?:\/\/[^\s<>]+|mailto:[^\s<>]+)>/.exec(text.slice(i)), safe = am ? sanitizeMarkdownUrl(am[1]!) : null;
      if (am && safe) { flush(); const a = makeAnchor(doc, safe); a.textContent = am[1]!.replace(/^mailto:/i, ''); host.appendChild(a); i += am[0].length; continue; }
    }
    if (depth < 8 && !inLink && c === 'h' && (i === 0 || /[\s([{:>]/.test(text[i - 1]!))) {
      const um = /^https?:\/\/[^\s<>]+/.exec(text.slice(i));
      if (um) {
        let raw = um[0];
        while (/[.,;:!?]$/.test(raw) || (raw.endsWith(')') && (raw.match(/\(/g)?.length ?? 0) < (raw.match(/\)/g)?.length ?? 0))) raw = raw.slice(0, -1);
        const safe = sanitizeMarkdownUrl(raw);
        if (safe) { flush(); const a = makeAnchor(doc, safe); a.textContent = raw; host.appendChild(a); i += raw.length; continue; }
      }
    }
    if (depth < 8 && c === '~' && text[i + 1] === '~') {
      const e = text.indexOf('~~', i + 2);
      if (e > i + 2) { flush(); const d = doc.createElement('del'); appendInline(doc, d, text.slice(i + 2, e), depth + 1, inLink); host.appendChild(d); i = e + 2; continue; }
    }
    if (depth < 8 && (c === '*' || (c === '_' && (i === 0 || !/\w/.test(text[i - 1]!))))) {
      const two = text[i + 1] === c, mark = two ? c + c : c, st = i + mark.length;
      if (st < n && text[st] !== ' ') {
        let e = text.indexOf(mark, st);
        while (e > st && (text[e - 1] === ' ' || text[e - 1] === '\\' || (c === '_' && /\w/.test(text[e + mark.length] ?? '')) || (!two && text[e + 1] === c))) {
          e = text.indexOf(mark, e + (text[e + 1] === c ? 2 : 1));
        }
        if (e > st) { flush(); const el = doc.createElement(two ? 'strong' : 'em'); appendInline(doc, el, text.slice(st, e), depth + 1, inLink); host.appendChild(el); i = e + mark.length; continue; }
      }
    }
    buf += c; i++;
  }
  flush();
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
    if (n === 'allow-embeds') for (const m of this._mounted) if (m.kind === 'embed' || m.kind === 'quote') m.sig = '';
    if (this._ac) this._reconcile();
  }

  private _renderBlock(doc: Document, b: MdBlock, depth = 0): HTMLElement {
    switch (b.kind) {
      case 'h': { const el = doc.createElement(`h${b.level}`); appendInline(doc, el, b.text); return el; }
      case 'p': { const el = doc.createElement('p'); appendInline(doc, el, b.text); return el; }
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
        if (depth >= 16) appendInline(doc, bq, b.inner.replace(/^(?: {0,3}> ?)+/gm, ''));
        else for (const sub of parseMarkdownBlocks(b.inner, this.streaming)) bq.appendChild(this._renderBlock(doc, sub, depth + 1));
        return bq;
      }
      case 'list': {
        const el = doc.createElement(b.ordered ? 'ol' : 'ul');
        if (b.ordered && b.start !== 1) (el as HTMLOListElement).start = b.start;
        for (const it of b.items) {
          const li = doc.createElement('li');
          if (it.task !== null) {
            li.setAttribute('data-task', '');
            li.append(Object.assign(doc.createElement('input'), { type: 'checkbox', disabled: true, checked: it.task }), doc.createTextNode(' '));
          }
          appendInline(doc, li, it.text); el.appendChild(li);
        }
        return el;
      }
      case 'table': {
        const wrap = Object.assign(doc.createElement('div'), { className: 'imp-md-table-wrap', tabIndex: 0 });
        const tbl = doc.createElement('table'), thead = doc.createElement('thead'), hr = doc.createElement('tr');
        b.head.forEach((cell, idx) => { const th = Object.assign(doc.createElement('th'), { scope: 'col' }); th.dataset['align'] = b.align[idx] ?? 'start'; appendInline(doc, th, cell); hr.appendChild(th); });
        thead.appendChild(hr); tbl.appendChild(thead);
        if (b.rows.length) {
          const tbody = doc.createElement('tbody');
          for (const r of b.rows) {
            const tr = doc.createElement('tr');
            r.forEach((cell, idx) => { const td = doc.createElement('td'); td.dataset['align'] = b.align[idx] ?? 'start'; appendInline(doc, td, cell); tr.appendChild(td); });
            tbody.appendChild(tr);
          }
          tbl.appendChild(tbody);
        }
        wrap.appendChild(tbl); return wrap;
      }
    }
  }

  private _reconcile(): void {
    const doc = this.ownerDocument, streaming = this.streaming, blocks = parseMarkdownBlocks(this._src, streaming), prev = this._mounted;
    if (streaming) this.setAttribute('aria-busy', 'true'); else this.removeAttribute('aria-busy');
    this.toggleAttribute('data-empty', !blocks.length);
    let k = 0;
    while (k < prev.length && k < blocks.length && prev[k]!.sig === blocks[k]!.sig && prev[k]!.el.parentNode === this) k++;
    if (k < prev.length && k < blocks.length && prev[k]!.kind === 'code' && blocks[k]!.kind === 'code' && prev[k]!.el.parentNode === this) {
      const m = prev[k]!, b = blocks[k] as Extract<MdBlock, { kind: 'code' }>;
      if (m.lang === b.lang) { const cb = m.el as ImpCodeBlock; cb.code = b.code; cb.toggleAttribute('data-streaming', b.open); m.sig = b.sig; k++; }
    }
    for (let j = k; j < prev.length; j++) if (prev[j]!.el.parentNode === this) prev[j]!.el.remove();
    prev.length = k;
    const anchor = Array.from(this.children).find((c) => !c.hasAttribute('data-md-block')) ?? null;
    for (let j = k; j < blocks.length; j++) {
      const b = blocks[j]!, el = this._renderBlock(doc, b);
      el.setAttribute('data-md-block', ''); this.insertBefore(el, anchor);
      prev.push({ sig: b.sig, kind: b.kind, lang: b.kind === 'code' ? b.lang : '', el });
    }
  }
}

export function defineMarkdown(): void {
  if (typeof customElements !== 'undefined' && !customElements.get('imp-markdown')) customElements.define('imp-markdown', ImpMarkdown);
}
defineMarkdown();
