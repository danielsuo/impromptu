// <imp-code-block> — Zero-dep P2 token highlighter, 1.5s copyText(), highlightLines & >500-line virtualizer (ui/SPEC.md §7.3 #58).
import { type DrivableHandle, attachDrivable } from '../core/drivable';
import { announce } from '../core/focus';
import { copyText } from '../core/format';
import { attachPress } from '../core/press';
import { type Queue, createQueue } from '../core/queue';
import { type VirtualRange, type Virtualizer, createVirtualizer } from '../core/virtual';
import { renderIconSvg } from './icon';

export type CodeLanguage = 'ts' | 'js' | 'rust' | 'python' | 'c' | 'lean' | 'json' | 'toml' | 'bash' | 'html' | 'css' | 'diff' | '';
export type TokenKind = 'plain' | 'kw' | 'str' | 'num' | 'cmt' | 'type' | 'fn' | 'attr' | 'meta' | 'add' | 'del';
export interface CodeToken { readonly kind: TokenKind; readonly text: string; }
export type HighlightLinesInput = ReadonlySet<number> | readonly number[] | string | null | undefined;
export const VIRTUALIZE_THRESHOLD = 500;
export const COPY_FEEDBACK_MS = 1500;

const ALIAS: Readonly<Record<string, CodeLanguage>> = {
  ts: 'ts', tsx: 'ts', typescript: 'ts', js: 'js', jsx: 'js', mjs: 'js', cjs: 'js', javascript: 'js',
  rs: 'rust', rust: 'rust', py: 'python', python: 'python', json: 'json', jsonc: 'json', toml: 'toml', ini: 'toml',
  c: 'c', h: 'c', cc: 'c', cpp: 'c', cxx: 'c', hpp: 'c', hh: 'c', lean: 'lean', lean4: 'lean',
  sh: 'bash', bash: 'bash', zsh: 'bash', shell: 'bash', html: 'html', xml: 'html', svg: 'html', css: 'css', scss: 'css', diff: 'diff', patch: 'diff',
};
const JS_KW = 'async await break case catch class const continue default delete do else export extends false finally for from function get if import in instanceof let new null of return set static super switch this throw true try typeof undefined var void while yield';
const KW: Readonly<Record<string, ReadonlySet<string>>> = Object.fromEntries(Object.entries({
  js: JS_KW,
  ts: `${JS_KW} abstract as asserts declare enum implements interface is keyof namespace never override private protected public readonly satisfies type unknown`,
  rust: 'as async await break const continue crate dyn else enum extern false fn for if impl in let loop match mod move mut pub ref return self Self static struct super trait true type unsafe use where while',
  python: 'False None True and as assert async await break class continue def del elif else except finally for from global if import in is lambda nonlocal not or pass raise return try while with yield',
  c: 'NULL _Bool _Static_assert auto bool break case char class const constexpr continue default delete do double else enum explicit extern false float for goto if inline int int16_t int32_t int64_t int8_t long namespace new nullptr private protected public register restrict return short signed size_t sizeof static static_assert struct switch template this true typedef typename uint16_t uint32_t uint64_t uint8_t uintptr_t union unsigned using virtual void volatile while',
  lean: 'abbrev axiom by class def deriving do else end example export extends false for forall fun have if import in inductive instance lemma let macro match mutual namespace noncomputable notation opaque open partial private protected return section set_option show structure syntax theorem then true universe unsafe variable where with',
  bash: 'case do done elif else esac export fi for function if in local readonly return select set shift then trap unset until while',
  json: 'true false null', toml: 'true false inf nan',
  css: 'auto block calc clamp currentcolor flex grid hidden inherit initial inline layer max min none normal relative round scope solid sticky transparent unset var',
}).map(([k, v]) => [k, new Set(v.split(' '))]));
const NUM_RE = /^(?:0[xXbBoO][\da-fA-F_]+|\d[\d_]*(?:\.[\d_]+)?(?:[eE][+-]?\d+)?)(?:[a-z%]{0,4})?/;

export const normalizeLanguage = (raw: string | null | undefined): CodeLanguage => {
  const k = (raw ?? '').trim().toLowerCase(); return Object.hasOwn(ALIAS, k) ? ALIAS[k]! : '';
};

export function parseHighlightLines(spec: HighlightLinesInput): Set<number> {
  const out = new Set<number>();
  if (!spec) return out;
  if (typeof spec !== 'string') { for (const n of spec) if (Number.isInteger(n) && n >= 1) out.add(n); return out; }
  for (const part of spec.split(',')) {
    const m = /^(\d+)(?:\s*-\s*(\d+))?$/.exec(part.trim()); if (!m) continue;
    const a = Number(m[1]), b = m[2] !== undefined ? Number(m[2]) : a;
    if (a >= 1 && b >= a) for (let i = a, end = Math.min(b, a + 100_000); i <= end; i++) out.add(i);
  }
  return out;
}

function pushTok(out: CodeToken[], kind: TokenKind, text: string): void {
  if (!text) return;
  const p = out[out.length - 1];
  if (p && p.kind === kind) out[out.length - 1] = { kind, text: p.text + text }; else out.push({ kind, text });
}
function scanStr(s: string, i: number, q: string): number {
  for (let j = i + q.length; j < s.length; j++) {
    if (s[j] === '\\' && q.length === 1) { j++; continue; }
    if (s.startsWith(q, j)) return j + q.length;
  }
  return s.length;
}

export function tokenizeLine(line: string, language: string): readonly CodeToken[] {
  const lang = normalizeLanguage(language);
  if (!lang || !line || line.length > 2000) return line ? [{ kind: 'plain', text: line }] : [];
  if (lang === 'diff') {
    const kind: TokenKind = /^(?:@@|\+\+\+|---|diff |index )/.test(line) ? 'meta' : line[0] === '+' ? 'add' : line[0] === '-' ? 'del' : 'plain';
    return [{ kind, text: line }];
  }
  const out: CodeToken[] = [], n = line.length;
  if (lang === 'html') {
    for (let i = 0; i < n; ) {
      if (line.startsWith('<!--', i)) { const e = line.indexOf('-->', i + 4), j = e < 0 ? n : e + 3; pushTok(out, 'cmt', line.slice(i, j)); i = j; continue; }
      if (line.startsWith('<![CDATA[', i)) { const e = line.indexOf(']]>', i + 9), j = e < 0 ? n : e + 3; pushTok(out, 'meta', line.slice(i, j)); i = j; continue; }
      const tm = line[i] === '<' ? /^<(?:\/[A-Za-z]|[A-Za-z!?])[\w:-]*/.exec(line.slice(i)) : null;
      if (tm) {
        pushTok(out, 'kw', tm[0]); i += tm[0].length;
        while (i < n && line[i] !== '>') {
          const c = line[i]!, am = /[A-Za-z_:]/.test(c) ? /^[\w:.-]+/.exec(line.slice(i)) : null;
          if (c === '"' || c === "'") { const j = scanStr(line, i, c); pushTok(out, 'str', line.slice(i, j)); i = j; }
          else if (am) { pushTok(out, 'attr', am[0]); i += am[0].length; }
          else { pushTok(out, 'plain', c); i++; }
        }
        if (i < n) { pushTok(out, 'kw', '>'); i++; }
      } else { pushTok(out, 'plain', line[i]!); i++; }
    }
    return out;
  }
  const kws = KW[lang], hashCmt = lang === 'python' || lang === 'toml' || lang === 'bash';
  const slashCmt = lang === 'ts' || lang === 'js' || lang === 'rust' || lang === 'json' || lang === 'c';
  let i = 0;
  if (lang === 'toml') {
    const ws = /^\s*/.exec(line)![0].length, e = line[ws] === '[' ? line.indexOf(']', ws) : -1;
    if (e > ws) { pushTok(out, 'plain', line.slice(0, ws)); pushTok(out, 'type', line.slice(ws, e + 1)); i = e + 1; }
  } else if (lang === 'c') {
    const pm = /^(\s*)(#\s*[A-Za-z_]\w*)/.exec(line);
    if (pm) { pushTok(out, 'plain', pm[1]!); pushTok(out, 'meta', pm[2]!); i = pm[0].length; }
  }
  while (i < n) {
    const ch = line[i]!, c2 = line.slice(i, i + 2);
    if ((slashCmt && c2 === '//') || (hashCmt && ch === '#') || (lang === 'lean' && c2 === '--')) { pushTok(out, 'cmt', line.slice(i)); break; }
    if ((slashCmt || lang === 'css') && c2 === '/*') { const e = line.indexOf('*/', i + 2), j = e < 0 ? n : e + 2; pushTok(out, 'cmt', line.slice(i, j)); i = j; continue; }
    if (lang === 'lean' && c2 === '/-') { const e = line.indexOf('-/', i + 2), j = e < 0 ? n : e + 2; pushTok(out, 'cmt', line.slice(i, j)); i = j; continue; }
    if (ch === '"' || (ch === "'" && lang !== 'json' && ((lang !== 'rust' && lang !== 'lean') || /^'(?:\\.|[^'\\])'/.test(line.slice(i)))) || (ch === '`' && (lang === 'ts' || lang === 'js' || lang === 'bash'))) {
      const q = (lang === 'python' || lang === 'toml') && line.startsWith(ch.repeat(3), i) ? ch.repeat(3) : ch, j = scanStr(line, i, q);
      pushTok(out, lang === 'json' && /^\s*:/.test(line.slice(j)) ? 'attr' : 'str', line.slice(i, j)); i = j; continue;
    }
    if ((lang === 'rust' && c2 === '#[') || (lang === 'lean' && c2 === '@[') || ((lang === 'python' || lang === 'ts' || lang === 'css') && ch === '@') || (lang === 'bash' && ch === '$')) {
      const mm = (c2 === '#[' || c2 === '@[' ? /^[#@]\[[^\]]*\]?/ : /^(?:@[\w.-]+|\$(?:\{[^}]*\}|[\w@#?*!-]+))/).exec(line.slice(i));
      if (mm) { pushTok(out, lang === 'css' ? 'kw' : 'meta', mm[0]); i += mm[0].length; continue; }
    }
    if (lang === 'css' && c2 === '--') { const vm = /^--[\w-]+/.exec(line.slice(i)); if (vm) { pushTok(out, 'attr', vm[0]); i += vm[0].length; continue; } }
    if (ch >= '0' && ch <= '9') { const nm = NUM_RE.exec(line.slice(i)); if (nm) { pushTok(out, 'num', nm[0]); i += nm[0].length; continue; } }
    if (/[A-Za-z_$]/.test(ch)) {
      const re = lang === 'css' || lang === 'toml' || lang === 'bash' ? /[\w$-]/ : lang === 'lean' ? /[\w']/ : /[\w$]/;
      let j = i + 1; while (j < n && re.test(line[j]!)) j++;
      const word = line.slice(i, j), tail = line.slice(j);
      const kind: TokenKind = (lang === 'toml' && /^\s*=/.test(tail)) || (lang === 'css' && /^\s*:/.test(tail)) ? 'attr'
        : kws?.has(word) ? 'kw' : lang === 'rust' && tail[0] === '!' ? 'meta'
        : ch >= 'A' && ch <= 'Z' && /[a-z]/.test(word) ? 'type' : tail[0] === '(' ? 'fn' : 'plain';
      const end = kind === 'meta' && tail[0] === '!' ? j + 1 : j;
      pushTok(out, kind, line.slice(i, end)); i = end; continue;
    }
    pushTok(out, 'plain', ch); i++;
  }
  return out;
}

const splitLines = (c: string): string[] => !c ? [] : c.replace(/\r\n?/g, '\n').replace(/\n$/, '').split('\n');

export class ImpCodeBlock extends HTMLElement {
  static readonly observedAttributes = ['code', 'language', 'line-numbers', 'highlight-lines', 'wrap'] as const;
  private _ac: AbortController | null = null; private _vAc: AbortController | null = null;
  private _drv: DrivableHandle | null = null; private _queue: Queue | null = null; private _virt: Virtualizer | null = null;
  private _scroller: HTMLDivElement | null = null; private _linesBox: HTMLDivElement | null = null;
  private _langEl: HTMLSpanElement | null = null; private _copyBtn: HTMLButtonElement | null = null;
  private _topSp: HTMLDivElement | null = null; private _botSp: HTMLDivElement | null = null;
  private _copyTimer: ReturnType<typeof setTimeout> | null = null;
  private _code = ''; private _lines: string[] = []; private _hl = new Set<number>();
  private _cache = new Map<number, readonly CodeToken[]>(); private _copied = false; private _hasCode = false;

  get code(): string { return this._hasCode ? this._code : (this.getAttribute('code') ?? ''); }
  set code(v: string) { this._hasCode = true; const s = String(v ?? ''); if (s !== this._code) { this._code = s; this._rebuild(); } }
  get language(): string { return this.getAttribute('language') ?? ''; }
  set language(v: string) { if (v) this.setAttribute('language', v); else this.removeAttribute('language'); }
  get lineNumbers(): boolean { return this.hasAttribute('line-numbers'); }
  set lineNumbers(v: boolean) { this.toggleAttribute('line-numbers', Boolean(v)); }
  get highlightLines(): ReadonlySet<number> { return this._hl; }
  set highlightLines(v: HighlightLinesInput) { this._hl = parseHighlightLines(v); this._syncHlMarks(); this._drv?.bumpEpoch(); }
  get wrap(): boolean { return this.hasAttribute('wrap'); }
  set wrap(v: boolean) { this.toggleAttribute('wrap', Boolean(v)); }
  get lineCount(): number { return this._lines.length; }
  get isVirtualized(): boolean { return this._virt !== null; }
  get copied(): boolean { return this._copied; }

  connectedCallback(): void {
    for (const k of ['code', 'language', 'lineNumbers', 'highlightLines', 'wrap'] as const) {
      if (Object.prototype.hasOwnProperty.call(this, k)) { const r = this as unknown as Record<string, unknown>, v = r[k]; delete r[k]; r[k] = v; }
    }
    if (!this._hasCode && this.hasAttribute('code')) { this._code = this.getAttribute('code') ?? ''; this._hasCode = true; }
    if (this.hasAttribute('highlight-lines') && !this._hl.size) this._hl = parseHighlightLines(this.getAttribute('highlight-lines'));
    this._ac?.abort(); const ac = (this._ac = new AbortController()), doc = this.ownerDocument;
    this._queue?.dispose(); this._queue = createQueue({ idleFallbackMs: 16, idleTimeoutMs: 60 });
    if (!this._scroller) {
      const bar = Object.assign(doc.createElement('div'), { className: 'imp-cb-bar' }); bar.dataset['part'] = 'header';
      this._langEl = Object.assign(doc.createElement('span'), { className: 'imp-cb-lang' }); this._langEl.dataset['part'] = 'language';
      const btn = (this._copyBtn = Object.assign(doc.createElement('button'), { type: 'button' as const, className: 'imp-cb-copy' }));
      btn.dataset['part'] = 'copy'; btn.setAttribute('aria-label', 'Copy code'); btn.appendChild(renderIconSvg(doc, 'copy', 'sm'));
      bar.append(this._langEl, btn);
      const sc = (this._scroller = Object.assign(doc.createElement('div'), { className: 'imp-cb-scroll', tabIndex: 0 }));
      sc.dataset['part'] = 'scroller'; sc.setAttribute('role', 'region'); sc.setAttribute('aria-label', 'Code block');
      this._topSp = Object.assign(doc.createElement('div'), { className: 'imp-cb-spacer' }); this._topSp.setAttribute('aria-hidden', 'true');
      this._linesBox = Object.assign(doc.createElement('div'), { className: 'imp-cb-lines' }); this._linesBox.dataset['part'] = 'lines';
      this._botSp = Object.assign(doc.createElement('div'), { className: 'imp-cb-spacer' }); this._botSp.setAttribute('aria-hidden', 'true');
      sc.append(this._topSp, this._linesBox, this._botSp); this.replaceChildren(bar, sc);
    }
    attachPress(this._copyBtn!, { signal: ac.signal, onPress: () => { void this.copy(); } });
    this._drv = attachDrivable(this, {
      kind: 'code-block', label: () => this.language ? `${this.language} code` : 'Code block',
      state: () => ({ language: this.language, lines: this._lines.length, virtualized: this.isVirtualized, lineNumbers: this.lineNumbers, wrap: this.wrap }),
      commands: [{ id: 'code_block.copy', title: 'Copy code', description: 'Copies raw code text to clipboard', door: 'read', capabilities: ['ui.clipboard'], run: () => this.copy() }],
    }, { signal: ac.signal });
    this._rebuild();
  }
  connectedMoveCallback(): void { /* moveBefore() safe */ }
  disconnectedCallback(): void {
    this._clearTimer(); if (this._copied) this._setCopyVisual(false);
    this._vAc?.abort(); this._vAc = null; this._virt = null;
    this._queue?.dispose(); this._queue = null; this._ac?.abort(); this._ac = null; this._drv = null;
  }
  attributeChangedCallback(n: string, o: string | null, v: string | null): void {
    if (o === v) return;
    if (n === 'code') { this._hasCode = true; this._code = v ?? ''; if (this._ac) this._rebuild(); }
    else if (n === 'highlight-lines') { this._hl = parseHighlightLines(v); if (this._ac) this._syncHlMarks(); }
    else if (n === 'language' && this._ac) { this._cache.clear(); this._syncChrome(); this._scheduleHl(); }
    else if (this._ac) this._syncChrome();
    this._drv?.bumpEpoch();
  }

  async copy(): Promise<boolean> {
    const sig = this._ac?.signal, raw = this._code, ok = await copyText(raw);
    if (!sig || sig.aborted || !this.isConnected) return ok;
    if (ok) {
      this._setCopyVisual(true); announce('Copied code to clipboard', 'polite', this.ownerDocument);
      this._clearTimer(); this._copyTimer = setTimeout(() => { this._copyTimer = null; this._setCopyVisual(false); }, COPY_FEEDBACK_MS);
    }
    this.dispatchEvent(new CustomEvent('imp-copy', { detail: { ok, length: raw.length }, bubbles: true, composed: true }));
    return ok;
  }
  scrollToLine(lineNumber: number): void {
    if (!this._lines.length || !this._scroller || !Number.isFinite(lineNumber)) return;
    const idx = Math.max(0, Math.min(this._lines.length - 1, Math.floor(lineNumber) - 1));
    if (this._virt) this._virt.scrollToIndex(idx, { align: 'start' });
    else this._linesBox?.children[idx]?.scrollIntoView({ block: 'nearest' });
  }

  private _clearTimer(): void { if (this._copyTimer !== null) { clearTimeout(this._copyTimer); this._copyTimer = null; } }
  private _setCopyVisual(on: boolean): void {
    this._copied = on; this.toggleAttribute('data-copied', on);
    if (this._copyBtn) { this._copyBtn.setAttribute('aria-label', on ? 'Copied' : 'Copy code'); this._copyBtn.replaceChildren(renderIconSvg(this.ownerDocument, on ? 'check' : 'copy', 'sm')); }
  }
  private _syncChrome(): void {
    if (!this._langEl || !this._scroller) return;
    const raw = this.language.trim();
    this._langEl.textContent = raw; this._scroller.setAttribute('aria-label', raw ? `${raw} code block` : 'Code block');
    this.style.setProperty('--_ln-ch', `${Math.max(2, String(Math.max(1, this._lines.length)).length)}ch`);
    this.toggleAttribute('data-empty', !this._lines.length); this.toggleAttribute('data-virtualized', this._virt !== null);
  }
  private _rebuild(): void {
    if (!this._ac || !this._linesBox || !this._scroller || !this._topSp || !this._botSp) return;
    this._vAc?.abort(); this._vAc = null; this._virt = null; this._cache.clear();
    this._lines = splitLines(this._code);
    const count = this._lines.length;
    if (count > VIRTUALIZE_THRESHOLD) {
      const vac = (this._vAc = new AbortController());
      const lh = Number.parseFloat(this.ownerDocument.defaultView?.getComputedStyle(this._linesBox).lineHeight ?? '') || 20;
      const virt = (this._virt = createVirtualizer({ count, estimateSize: Math.max(14, Math.round(lh)), overscan: 8, signal: vac.signal }));
      this._syncChrome();
      const paint = (r: VirtualRange): void => { this._topSp!.style.blockSize = `${r.offsetBefore}px`; this._botSp!.style.blockSize = `${r.offsetAfter}px`; this._paintSlice(r.startIndex, r.endIndex); };
      virt.attach(this._scroller, { axis: 'y', onChange: paint, signal: vac.signal });
      if (!this._linesBox.childElementCount) paint(virt.range());
    } else {
      this._topSp.style.blockSize = this._botSp.style.blockSize = '0px';
      this._syncChrome(); this._paintSlice(0, count);
    }
    this._drv?.bumpEpoch();
  }
  private _paintSlice(start: number, end: number): void {
    const box = this._linesBox; if (!box) return;
    const doc = this.ownerDocument, frag = doc.createDocumentFragment(), lang = normalizeLanguage(this.language);
    for (let i = start; i < end; i++) {
      const row = Object.assign(doc.createElement('div'), { className: 'imp-cb-line' }), ln = i + 1;
      row.dataset['part'] = 'line'; row.dataset['line'] = String(ln);
      if (this._hl.has(ln)) row.setAttribute('data-highlighted', '');
      const cached = lang ? this._cache.get(i) : undefined;
      if (cached) this._applyTokens(row, cached, lang); else row.textContent = this._lines[i] ?? '';
      frag.appendChild(row);
    }
    box.replaceChildren(frag); this._scheduleHl();
  }
  private _syncHlMarks(): void {
    if (!this._linesBox) return;
    for (const el of Array.from(this._linesBox.children)) el.toggleAttribute('data-highlighted', this._hl.has(Number((el as HTMLElement).dataset['line'])));
  }
  private _scheduleHl(): void {
    const lang = normalizeLanguage(this.language), q = this._queue, sig = this._vAc?.signal ?? this._ac?.signal;
    if (!q || !sig || sig.aborted || !this._linesBox) return;
    if (!lang) {
      this.removeAttribute('data-highlighted-ready');
      for (const el of Array.from(this._linesBox.children)) {
        const r = el as HTMLElement; if (r.hasAttribute('data-hl')) { r.removeAttribute('data-hl'); r.textContent = this._lines[Number(r.dataset['line']) - 1] ?? ''; }
      }
      return;
    }
    const step = (): void => {
      if (sig.aborted || !this._linesBox) return;
      const t0 = typeof performance !== 'undefined' ? performance.now() : 0;
      let done = 0, more = false;
      for (const el of Array.from(this._linesBox.children)) {
        const row = el as HTMLElement; if (row.dataset['hl'] === lang) continue;
        if (done >= 40 || (done > 0 && typeof performance !== 'undefined' && performance.now() - t0 > 3)) { more = true; break; }
        const idx = Number(row.dataset['line']) - 1;
        let toks = this._cache.get(idx);
        if (!toks) { toks = tokenizeLine(this._lines[idx] ?? '', lang); if (this._cache.size > 600) this._cache.clear(); this._cache.set(idx, toks); }
        this._applyTokens(row, toks, lang); done++;
      }
      if (more) q.schedule('P2', step, { signal: sig, key: 'hl' }); else this.setAttribute('data-highlighted-ready', '');
    };
    this.removeAttribute('data-highlighted-ready');
    q.schedule('P2', step, { signal: sig, key: 'hl' });
  }
  private _applyTokens(row: HTMLElement, toks: readonly CodeToken[], lang: string): void {
    const doc = this.ownerDocument;
    row.replaceChildren(...toks.map((tk) => {
      if (tk.kind === 'plain') return doc.createTextNode(tk.text);
      const s = Object.assign(doc.createElement('span'), { className: `imp-tok-${tk.kind}`, textContent: tk.text });
      s.dataset['tok'] = tk.kind; return s;
    }));
    row.dataset['hl'] = lang;
  }
}

export function defineCodeBlock(): void {
  if (typeof customElements !== 'undefined' && !customElements.get('imp-code-block')) customElements.define('imp-code-block', ImpCodeBlock);
}
defineCodeBlock();
