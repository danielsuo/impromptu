import {cmpSearchEmojis} from './emoji_data';
import {createIconSvg} from './icon';
import {createMenu} from './menu';

export interface ComposerDraft {
  value: string;
  start: number | null;
  end: number | null;
  toolbarOpen?: boolean;
  attachments?: ComposerPendingAttachment[];
}

export interface ComposerAcItem {
  label: string;
  insert: string;
  badge?: string;
  detail?: string;
}

export interface ComposerAcMatch {
  trigger: '@' | '#' | ':';
  start: number;
  end: number;
  items: ComposerAcItem[];
}

export interface BrowserSpeechRecognitionEvent {
  results: ArrayLike<ArrayLike<{transcript?: string}>>;
}

export interface BrowserSpeechRecognition {
  continuous: boolean;
  interimResults: boolean;
  lang: string;
  onresult: ((ev: BrowserSpeechRecognitionEvent) => void) | null;
  onerror: (() => void) | null;
  onend: (() => void) | null;
  start: () => void;
  stop: () => void;
}

export type BrowserSpeechRecognitionCtor = new () => BrowserSpeechRecognition;

export const CMP_FMT_BUTTONS: Array<{
  kind: string;
  label: string;
  title: string;
  svgPaths?: string[];
  sepAfter?: boolean;
}> = [
  {
    kind: 'bold',
    label: 'B',
    title: 'Bold (**text**)',
    svgPaths: [
      'M6 4h8a4 4 0 0 1 4 4 4 4 0 0 1-4 4H6z',
      'M6 12h9a4 4 0 0 1 4 4 4 4 0 0 1-4 4H6z',
    ],
  },
  {
    kind: 'italic',
    label: 'I',
    title: 'Italic (*text*)',
    svgPaths: ['M19 4h-9', 'M14 20H5', 'M15 4 9 20'],
  },
  {
    kind: 'underline',
    label: 'U',
    title: 'Underline (<u>text</u>)',
    svgPaths: ['M6 4v6a6 6 0 0 0 12 0V4', 'M4 20h16'],
  },
  {
    kind: 'strike',
    label: 'S',
    title: 'Strikethrough (~~text~~)',
    svgPaths: [
      'M16 4H9a3 3 0 0 0-2.83 4',
      'M14 12a4 4 0 0 1 0 8H6',
      'M4 12h16',
    ],
    sepAfter: true,
  },
  {
    kind: 'link',
    label: 'Link',
    title: 'Link ([text](url))',
    svgPaths: [
      'M10 13a5 5 0 0 0 7.54.54l3-3a5 5 0 0 0-7.07-7.07l-1.72 1.71',
      'M14 11a5 5 0 0 0-7.54-.54l-3 3a5 5 0 0 0 7.07 7.07l1.71-1.71',
    ],
    sepAfter: true,
  },
  {
    kind: 'olist',
    label: '1.',
    title: 'Numbered list',
    svgPaths: [
      'M10 6h11',
      'M10 12h11',
      'M10 18h11',
      'M4 6h1v4',
      'M4 10h2',
      'M6 18H4c0-1 2-2 2-3s-1-1.5-2-1',
    ],
  },
  {
    kind: 'ulist',
    label: '•',
    title: 'Bulleted list',
    svgPaths: [
      'M8 6h13',
      'M8 12h13',
      'M8 18h13',
      'M3 6h.01',
      'M3 12h.01',
      'M3 18h.01',
    ],
  },
  {
    kind: 'quote',
    label: '”',
    title: 'Blockquote (>)',
    svgPaths: [
      'M3 21c3 0 7-1 7-8V5c0-1.25-.756-2.017-2-2H4c-1.25 0-2 .75-2 1.972V11c0 1.25.75 2 2 2 1 0 1 0 1 1v1c0 1-1 2-2 2s-1 .008-1 1.031V20c0 1 0 1 1 1z',
      'M15 21c3 0 7-1 7-8V5c0-1.25-.757-2.017-2-2h-4c-1.25 0-2 .75-2 1.972V11c0 1.25.75 2 2 2h.75c0 2.25.25 4-2.75 4v3c0 1 0 1 1 1z',
    ],
    sepAfter: true,
  },
  {
    kind: 'code',
    label: '</>',
    title: 'Inline code (`code`)',
    svgPaths: ['m16 18 6-6-6-6', 'm8 6-6 6 6 6'],
  },
  {
    kind: 'codeblock',
    label: '{}',
    title: 'Code block (```)',
    svgPaths: [
      'M8 3H7a2 2 0 0 0-2 2v5a2 2 0 0 1-2 2 2 2 0 0 1 2 2v5c0 1.1.9 2 2 2h1',
      'M16 21h1a2 2 0 0 0 2-2v-5c0-1.1.9-2 2-2a2 2 0 0 1-2-2V5a2 2 0 0 0-2-2h-1',
    ],
  },
];

/**
 * Resize a textarea to fit its content cleanly without collapse flicker.
 * @param {!HTMLTextAreaElement} ta Composer textarea.
 * @param {number} maxPx Maximum pixel height.
 */
export function cmpAutoGrow(ta: HTMLTextAreaElement, maxPx: number): void {
  if (!ta.value) {
    if (ta.style.height) ta.style.height = '';
    return;
  }
  const prevTop = ta.scrollTop;
  const minH = 30;
  ta.style.height = `${minH}px`;
  const next = `${Math.min(maxPx, Math.max(minH, ta.scrollHeight))}px`;
  if (ta.style.height !== next) ta.style.height = next;
  if (ta.scrollTop !== prevTop) ta.scrollTop = prevTop;
}

/**
 * Format a byte count into a short human-readable string.
 * @param {number} bytes Byte count.
 * @return {string} Formatted byte size.
 */
export function cmpFmtBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${Math.max(1, Math.round(bytes / 1024))} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

/**
 * Restore focus/selection range and dispatch a bubbling input event.
 * @param {!HTMLTextAreaElement} ta Composer textarea.
 * @param {number} s Selection start index.
 * @param {number} e Selection end index.
 */
export function cmpDispatchInput(
  ta: HTMLTextAreaElement,
  s: number,
  e: number,
): void {
  try {
    ta.focus();
    ta.setSelectionRange(s, e);
  } catch {
    // Ignore selection errors if detached.
  }
  ta.dispatchEvent(new Event('input', {bubbles: true}));
}

/**
 * Toggle an inline Markdown/HTML wrapper around the current selection.
 * @param {!HTMLTextAreaElement} ta Composer textarea.
 * @param {string} prefix Wrapper prefix.
 * @param {string} suffix Wrapper suffix.
 */
function cmpApplyWrap(
  ta: HTMLTextAreaElement,
  prefix: string,
  suffix: string,
): void {
  const val = ta.value || '';
  const start =
    typeof ta.selectionStart === 'number' ? ta.selectionStart : val.length;
  const end =
    typeof ta.selectionEnd === 'number' ? ta.selectionEnd : val.length;
  const sel = val.slice(start, end);
  if (
    suffix &&
    sel.length >= prefix.length + suffix.length &&
    sel.startsWith(prefix) &&
    sel.endsWith(suffix)
  ) {
    const inner = sel.slice(prefix.length, sel.length - suffix.length);
    ta.value = val.slice(0, start) + inner + val.slice(end);
    cmpDispatchInput(ta, start, start + inner.length);
    return;
  }
  if (
    suffix &&
    start >= prefix.length &&
    val.slice(start - prefix.length, start) === prefix &&
    val.slice(end, end + suffix.length) === suffix
  ) {
    ta.value =
      val.slice(0, start - prefix.length) +
      sel +
      val.slice(end + suffix.length);
    const ns = start - prefix.length;
    cmpDispatchInput(ta, ns, ns + sel.length);
    return;
  }
  ta.value = val.slice(0, start) + `${prefix}${sel}${suffix}` + val.slice(end);
  const ns = start + prefix.length;
  cmpDispatchInput(ta, ns, sel ? ns + sel.length : ns);
}

/**
 * Toggle a line-level list or blockquote prefix across selected lines.
 * @param {!HTMLTextAreaElement} ta Composer textarea.
 * @param {string} kind Line prefix kind.
 */
function cmpApplyLinePrefix(
  ta: HTMLTextAreaElement,
  kind: 'quote' | 'ulist' | 'olist',
): void {
  const val = ta.value || '';
  const start =
    typeof ta.selectionStart === 'number' ? ta.selectionStart : val.length;
  const end =
    typeof ta.selectionEnd === 'number' ? ta.selectionEnd : val.length;
  const lineStart = val.lastIndexOf('\n', Math.max(0, start - 1)) + 1;
  const nlAfter = val.indexOf('\n', end);
  const lineEnd = nlAfter === -1 ? val.length : nlAfter;
  const lines = val.slice(lineStart, lineEnd).split('\n');
  const re =
    kind === 'quote'
      ? /^([ \t]*)>\s?/
      : kind === 'ulist'
        ? /^([ \t]*)[-\u2022]\s?/
        : /^([ \t]*)\d+\.\s?/;
  const allHave = lines.length > 0 && lines.every((l) => re.test(l));
  const mapped = lines.map((l, idx) => {
    if (allHave) return l.replace(re, '$1');
    const lead = (l.match(/^[ \t]*/) || [''])[0];
    const clean = l
      .slice(lead.length)
      .replace(/^(?:>\s+|[-\u2022]\s+|\u2022|\d+\.\s+)/, '');
    const pfx =
      kind === 'quote' ? '> ' : kind === 'ulist' ? '- ' : `${idx + 1}. `;
    return lead + pfx + clean;
  });
  const rep = mapped.join('\n');
  ta.value = val.slice(0, lineStart) + rep + val.slice(lineEnd);
  const caretEnd = lineStart + rep.length;
  cmpDispatchInput(ta, start === end ? caretEnd : lineStart, caretEnd);
}

/**
 * Insert a Markdown link wrapping the selected text or URL.
 * @param {!HTMLTextAreaElement} ta Composer textarea.
 */
function cmpApplyLink(ta: HTMLTextAreaElement): void {
  const val = ta.value || '';
  const start =
    typeof ta.selectionStart === 'number' ? ta.selectionStart : val.length;
  const end =
    typeof ta.selectionEnd === 'number' ? ta.selectionEnd : val.length;
  const sel = val.slice(start, end);
  const isUrl = /^https?:\/\/\S+$/i.test(sel.trim());
  const label = isUrl ? 'link' : sel || 'link';
  const url = isUrl ? sel.trim() : 'https://';
  ta.value = val.slice(0, start) + `[${label}](${url})` + val.slice(end);
  const s = isUrl ? start + 1 : start + label.length + 3;
  const e = isUrl ? start + 1 + label.length : s + url.length;
  cmpDispatchInput(ta, s, e);
}

/**
 * Apply the named toolbar formatting operation to the textarea.
 * @param {!HTMLTextAreaElement} ta Composer textarea.
 * @param {string} kind Formatting action kind.
 */
export function cmpApplyFormat(ta: HTMLTextAreaElement, kind: string): void {
  switch (kind) {
    case 'bold':
      cmpApplyWrap(ta, '**', '**');
      break;
    case 'italic':
      cmpApplyWrap(ta, '*', '*');
      break;
    case 'underline':
      cmpApplyWrap(ta, '<u>', '</u>');
      break;
    case 'strike':
      cmpApplyWrap(ta, '~~', '~~');
      break;
    case 'link':
      cmpApplyLink(ta);
      break;
    case 'olist':
    case 'ulist':
    case 'quote':
      cmpApplyLinePrefix(ta, kind);
      break;
    case 'code':
      cmpApplyWrap(ta, '`', '`');
      break;
    case 'codeblock':
      cmpApplyWrap(ta, '```\n', '\n```');
      break;
    default:
      break;
  }
}

/**
 * Continue or exit list/blockquote prefixes when pressing Shift+Enter.
 * @param {!HTMLTextAreaElement} ta Composer textarea.
 * @return {boolean} True if handled.
 */
export function cmpContinueListOnShiftEnter(ta: HTMLTextAreaElement): boolean {
  const val = ta.value || '';
  const start =
    typeof ta.selectionStart === 'number' ? ta.selectionStart : val.length;
  const end =
    typeof ta.selectionEnd === 'number' ? ta.selectionEnd : val.length;
  if (start !== end) return false;
  const lineStart = val.lastIndexOf('\n', Math.max(0, start - 1)) + 1;
  const line = val.slice(lineStart, start);
  const ul = line.match(/^([ \t]*)([-•]\s+)(.*)$/);
  const ol = line.match(/^([ \t]*)(\d+)(\.\s+)(.*)$/);
  const qt = line.match(/^([ \t]*)(>\s+)(.*)$/);
  const m = ul || ol || qt;
  if (!m) return false;
  const content = ul ? ul[3] : ol ? ol[4] : qt![3];
  if (!content.trim()) {
    ta.value = val.slice(0, lineStart) + val.slice(start);
    cmpDispatchInput(ta, lineStart, lineStart);
    return true;
  }
  const nextPfx = ul
    ? `${ul[1]}${ul[2]}`
    : ol
      ? `${ol[1]}${Number(ol[2]) + 1}${ol[3]}`
      : `${qt![1]}${qt![2]}`;
  const ins = `\n${nextPfx}`;
  ta.value = val.slice(0, start) + ins + val.slice(end);
  cmpDispatchInput(ta, start + ins.length, start + ins.length);
  return true;
}

/**
 * Return true if the cursor sits inside an unclosed code fence or inline code span.
 * @param {string} textBefore Text before cursor.
 * @return {boolean} True when inside code.
 */
export function cmpCursorInCode(textBefore: string): boolean {
  const fenceCount = (textBefore.match(/```/g) || []).length;
  if (fenceCount % 2 === 1) return true;
  const lineBefore = textBefore.split('\n').pop() || '';
  const backticks = (lineBefore.replace(/``/g, '').match(/`/g) || []).length;
  return backticks % 2 === 1;
}

/**
 * Score a candidate string against an autocomplete query.
 * @param {string} candText Candidate text.
 * @param {string} query Query text.
 * @return {number} Match score, or -1 on mismatch.
 */
function cmpScoreMatch(candText: string, query: string): number {
  const t = candText.toLowerCase();
  const q = query.toLowerCase();
  if (!q) return 1;
  if (t === q) return 100;
  if (t.startsWith(q)) return 60;
  if (t.includes(q)) return 25;
  return -1;
}

/**
 * Match an active `@` mention, `#` tag, or `:shortcode:` trigger at a text offset.
 * @param {string} textBefore Text preceding the caret.
 * @param {number} cursor Caret offset within text.
 * @param {!Object} cfg Composer configuration.
 * @return {?Object} Autocomplete match descriptor or null.
 */
export function cmpMatchAutocompleteText(
  textBefore: string,
  cursor: number,
  cfg: ComposerConfig,
): ComposerAcMatch | null {
  if (cmpCursorInCode(textBefore)) return null;

  const atMatch = textBefore.match(/(?:^|[^\w.])@([a-zA-Z0-9_.:-]*)$/);
  if (atMatch && typeof cfg.getMentions === 'function') {
    const q = atMatch[1] || '';
    const start = cursor - q.length - 1;
    const raw = cfg.getMentions() || [];
    const ranked = raw
      .map((c, idx) => {
        const bare = c.label.replace(/^@/, '');
        const score = Math.max(
          cmpScoreMatch(bare, q),
          cmpScoreMatch(c.handle, q),
          cmpScoreMatch(c.detail || '', q) > 0 ? 10 : -1,
        );
        return {c, score, idx};
      })
      .filter((x) => x.score >= 0)
      .sort((a, b) => b.score - a.score || a.idx - b.idx)
      .slice(0, 10)
      .map((x) => ({
        label: x.c.label.startsWith('@') ? x.c.label : `@${x.c.label}`,
        insert: x.c.insert.startsWith('@') ? x.c.insert : `@${x.c.insert}`,
        badge: x.c.kind,
        detail: x.c.detail,
      }));
    if (ranked.length) return {trigger: '@', start, end: cursor, items: ranked};
  }

  const hashMatch = textBefore.match(/(?:^|[^\w])#([a-zA-Z0-9_.:/-]*)$/);
  if (hashMatch && typeof cfg.getTags === 'function') {
    const q = hashMatch[1] || '';
    const start = cursor - q.length - 1;
    const raw = cfg.getTags() || [];
    const ranked = raw
      .map((c, idx) => {
        const score = Math.max(
          cmpScoreMatch(c.name, q),
          cmpScoreMatch(c.label, q),
        );
        return {c, score, idx};
      })
      .filter((x) => x.score >= 0)
      .sort((a, b) => b.score - a.score || a.idx - b.idx)
      .slice(0, 10)
      .map((x) => ({
        label: x.c.label.startsWith('#') ? x.c.label : `#${x.c.label}`,
        insert: x.c.insert.startsWith('#') ? x.c.insert : `#${x.c.insert}`,
        detail: x.c.detail,
      }));
    if (ranked.length) return {trigger: '#', start, end: cursor, items: ranked};
  }

  const emojiMatch = textBefore.match(/(?:^|[\s(\[{]):([a-zA-Z0-9_+-]+)$/);
  if (emojiMatch) {
    const q = emojiMatch[1] || '';
    const start = cursor - q.length - 1;
    const hits = cmpSearchEmojis(q).slice(0, 10);
    if (hits.length) {
      return {
        trigger: ':',
        start,
        end: cursor,
        items: hits.map((e) => ({
          label: `${e.emoji} :${e.shortcode}:`,
          insert: e.emoji,
          detail: e.name,
        })),
      };
    }
  }
  return null;
}

/**
 * Match an active `@` mention, `#` tag, or `:shortcode:` trigger at the textarea cursor.
 * @param {!HTMLTextAreaElement} ta Composer textarea.
 * @param {!Object} cfg Composer configuration.
 * @return {?Object} Autocomplete match descriptor or null.
 */
export function cmpMatchAutocomplete(
  ta: HTMLTextAreaElement,
  cfg: ComposerConfig,
): ComposerAcMatch | null {
  const val = ta.value || '';
  const cursor =
    typeof ta.selectionStart === 'number' ? ta.selectionStart : val.length;
  const selEnd = typeof ta.selectionEnd === 'number' ? ta.selectionEnd : cursor;
  if (cursor !== selEnd) return null;
  return cmpMatchAutocompleteText(val.slice(0, cursor), cursor, cfg);
}

/**
 * Insert text at the textarea cursor and emit an input event.
 * @param {!HTMLTextAreaElement} ta Composer textarea.
 * @param {string} text Text to insert.
 */
export function cmpInsertAtCursor(ta: HTMLTextAreaElement, text: string): void {
  const val = ta.value || '';
  const start =
    typeof ta.selectionStart === 'number' ? ta.selectionStart : val.length;
  const end =
    typeof ta.selectionEnd === 'number' ? ta.selectionEnd : val.length;
  ta.value = val.slice(0, start) + text + val.slice(end);
  cmpDispatchInput(ta, start + text.length, start + text.length);
}

/**
 * Resolve the browser Web Speech API constructor if supported.
 * @return {?Function} SpeechRecognition constructor or null.
 */
function cmpSpeechCtor(): BrowserSpeechRecognitionCtor | null {
  if (typeof window === 'undefined') return null;
  const w = window as unknown as Record<string, unknown>;
  const ctor = w.SpeechRecognition || w.webkitSpeechRecognition;
  return typeof ctor === 'function'
    ? (ctor as BrowserSpeechRecognitionCtor)
    : null;
}

/**
 * Create an HTML element with attributes and optional text content.
 * @param {string} tag Element tag name.
 * @param {!Object} attrs Attribute map.
 * @param {string=} text Optional text content.
 * @return {!HTMLElement} Created DOM element.
 */
export function cmpMakeEl<K extends keyof HTMLElementTagNameMap>(
  tag: K,
  attrs: Record<string, string>,
  text?: string,
): HTMLElementTagNameMap[K] {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) {
    el.setAttribute(k, v);
  }
  if (text !== undefined) el.textContent = text;
  return el;
}

export const CMP_TOOL_ICONS: Record<string, string[]> = {
  more: ['M12 5v14', 'M5 12h14'],
  attach: [
    'm21.44 11.05-9.19 9.19a6 6 0 0 1-8.49-8.49l8.57-8.57A4 4 0 1 1 18 8.84l-8.59 8.57a2 2 0 0 1-2.83-2.83l8.49-8.48',
  ],
  fmt: [
    'M3 18 7.5 6 12 18',
    'M4.5 14h6',
    'M18 18a3 3 0 1 0 0-6 3 3 0 0 0 0 6Z',
    'M21 12v6',
  ],
  emoji: [
    'M12 22c5.523 0 10-4.477 10-10S17.523 2 12 2 2 6.477 2 12s4.477 10 10 10Z',
    'M8 14s1.5 2 4 2 4-2 4-2',
    'M9 9h.01',
    'M15 9h.01',
  ],
  mention: [
    'M12 16a4 4 0 1 0 0-8 4 4 0 0 0 0 8Z',
    'M16 8v5a3 3 0 0 0 6 0v-1a10 10 0 1 0-4 8',
  ],
  send: [
    'M14.536 21.686a.5.5 0 0 0 .937-.024l6.5-19a.496.496 0 0 0-.635-.635l-19 6.5a.5.5 0 0 0-.024.937l7.93 3.18a2 2 0 0 1 1.112 1.11z',
    'm21.854 2.147-10.94 10.939',
  ],
};

/**
 * Create a unified 1.75px-stroke Lucide-style SVG icon (`24x24` viewBox).
 * @param {!Array<string>} paths SVG path `d` strings.
 * @param {number=} size Rendered width/height in pixels.
 * @return {!SVGSVGElement} Created SVG element.
 */
export function cmpMakeStrokeSvg(paths: string[], size = 16): SVGSVGElement {
  return createIconSvg(paths, {size});
}

/**
 * Render autocomplete candidates into the popup listbox element.
 * @param {!HTMLElement} acPopup Popup container element.
 * @param {!Object} m Active autocomplete match descriptor.
 * @param {number} selectedIdx Currently highlighted row index.
 * @param {function(number): void} acceptAc Callback invoked when a candidate is clicked.
 */
export function cmpPopulateAcPopup(
  acPopup: HTMLElement,
  m: ComposerAcMatch,
  selectedIdx: number,
  acceptAc: (idx: number) => void,
): void {
  acPopup.innerHTML = '';
  const hdrText =
    m.trigger === '@'
      ? 'Mention agent or role'
      : m.trigger === ':'
        ? 'Emoji shortcodes'
        : 'Channels & tags';
  acPopup.appendChild(cmpMakeEl('div', {class: 'imp-cmp-ac-hdr'}, hdrText));
  m.items.forEach((item, i) => {
    const row = cmpMakeEl('button', {
      type: 'button',
      role: 'option',
      class: `imp-cmp-ac-item${i === selectedIdx ? ' is-selected' : ''}`,
      'aria-selected': i === selectedIdx ? 'true' : 'false',
      'data-ac-idx': String(i),
    });
    row.appendChild(cmpMakeEl('span', {class: 'imp-cmp-ac-label'}, item.label));
    if (item.badge)
      row.appendChild(
        cmpMakeEl('span', {class: 'imp-cmp-ac-badge'}, item.badge),
      );
    if (item.detail)
      row.appendChild(
        cmpMakeEl('span', {class: 'imp-cmp-ac-detail'}, item.detail),
      );
    row.addEventListener('mousedown', (e) => {
      e.preventDefault();
      acceptAc(i);
    });
    acPopup.appendChild(row);
  });
  acPopup.classList.remove('hidden');
}

/**
 * Build the send options dropdown menu (`Send message now`, `Insert new line`, `Clear draft`).
 * @param {function(string): void} onOption Callback receiving chosen option key.
 * @return {!HTMLElement} Send options menu element.
 */
export function cmpBuildSendMenu(onOption: (act: string) => void): HTMLElement {
  const specs: Array<{id: string; label: string; kbd?: string}> = [
    {id: 'send', label: 'Send message now', kbd: 'Enter'},
    {id: 'newline', label: 'Insert new line', kbd: 'Shift+Enter'},
    {id: 'clear', label: 'Clear draft'},
  ];
  let menuEl: ImpMenuElement | null = null;
  menuEl = createMenu({
    className: 'imp-cmp-send-menu',
    positionMode: 'absolute',
    restoreFocusOnSelect: false,
    onClose: () => menuEl?.classList.add('hidden'),
    items: specs.map((s) => ({
      id: s.id,
      label: s.label,
      attrs: {'data-send-opt': s.id},
      onSelect: () => {
        menuEl?.classList.add('hidden');
        onOption(s.id);
      },
    })),
  });
  menuEl.classList.add('hidden');
  menuEl.setAttribute('data-cmp-send-menu', '1');
  for (const s of specs) {
    if (!s.kbd) continue;
    const itemBtn = menuEl.querySelector<HTMLElement>(
      `[data-send-opt="${s.id}"]`,
    );
    if (itemBtn)
      itemBtn.appendChild(
        cmpMakeEl('span', {class: 'imp-cmp-send-kbd'}, s.kbd),
      );
  }
  return menuEl;
}

/**
 * Build the voice dictation toolbar button backed by SpeechRecognition when available.
 * @param {function(string): void} onTranscript Callback receiving recognized speech text.
 * @param {function(?Object): void} setRecognition Callback to track active SpeechRecognition instance.
 * @param {function(): ?Object} getRecognition Callback returning active SpeechRecognition instance.
 * @return {!HTMLButtonElement} Dictation toolbar button.
 */
export function cmpBuildDictateBtn(
  onTranscript: (text: string) => void,
  setRecognition: (rec: BrowserSpeechRecognition | null) => void,
  getRecognition: () => BrowserSpeechRecognition | null,
  onRecordingChange?: (recording: boolean) => void,
): HTMLButtonElement {
  const speechCtor = cmpSpeechCtor();
  const dictateBtn = cmpMakeEl('button', {
    type: 'button',
    class: 'imp-cmp-tool-btn',
    'data-cmp-act': 'dictate',
    title: speechCtor
      ? 'Voice dictation'
      : 'Voice dictation unavailable in this browser',
    'aria-label': 'Voice dictation',
  });
  dictateBtn.appendChild(
    cmpMakeStrokeSvg([
      'M12 2a3 3 0 0 0-3 3v7a3 3 0 0 0 6 0V5a3 3 0 0 0-3-3Z',
      'M19 10v2a7 7 0 0 1-14 0v-2',
      'M12 19v3',
    ]),
  );
  if (!speechCtor) {
    dictateBtn.disabled = true;
    dictateBtn.setAttribute('aria-disabled', 'true');
    return dictateBtn;
  }
  dictateBtn.addEventListener('click', () => {
    const active = getRecognition();
    if (active) {
      active.stop();
      return;
    }
    const rec = new speechCtor();
    rec.continuous = false;
    rec.interimResults = false;
    rec.lang = 'en-US';
    rec.onresult = (ev) => {
      const text = Array.from(ev.results)
        .map((r) => r[0]?.transcript || '')
        .join(' ')
        .trim();
      if (text) onTranscript(text);
    };
    rec.onerror = () => {
      setRecognition(null);
      dictateBtn.classList.remove('is-recording');
      onRecordingChange?.(false);
    };
    rec.onend = () => {
      setRecognition(null);
      dictateBtn.classList.remove('is-recording');
      onRecordingChange?.(false);
    };
    setRecognition(rec);
    dictateBtn.classList.add('is-recording');
    onRecordingChange?.(true);
    rec.start();
  });
  return dictateBtn;
}
