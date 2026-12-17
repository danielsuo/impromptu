import {
  RICH_ZWS,
  cmpCleanRichText,
  cmpIsSafeRichHref,
  type RichInlineUndo,
} from './composer_rich_md';
import {cmpFindEmojiByShortcode, cmpRecordRecentEmoji} from './emoji_data';

/**
 * Place a collapsed caret at the end of a DOM element (or inside its last block/text node).
 * @param {!Node} el Target DOM node.
 */
export function cmpPlaceCaretAtEnd(el: Node): void {
  const sel = window.getSelection();
  if (!sel) return;
  let target: Node = el;
  while (target.nodeType === Node.ELEMENT_NODE && target.lastChild) {
    const last = target.lastChild;
    if (last.nodeType === Node.TEXT_NODE) {
      target = last;
      break;
    }
    const ltag = (last as HTMLElement).tagName?.toLowerCase();
    if (ltag === 'br') break;
    if (
      ltag === 'div' ||
      ltag === 'p' ||
      ltag === 'li' ||
      ltag === 'blockquote' ||
      ltag === 'pre' ||
      ltag === 'code'
    ) {
      target = last;
    } else {
      break;
    }
  }
  const r = document.createRange();
  if (target.nodeType === Node.TEXT_NODE) {
    r.setStart(target, (target as Text).data.length);
  } else if (
    target.firstChild &&
    (target.firstChild as HTMLElement).tagName === 'BR'
  ) {
    r.setStart(target, 0);
  } else {
    r.selectNodeContents(target);
    r.collapse(false);
  }
  r.collapse(true);
  sel.removeAllRanges();
  sel.addRange(r);
}

/**
 * Resolve an arbitrary collapsed Range inside root to its innermost Text node + offset.
 * @param {!HTMLElement} root Contenteditable editor root.
 * @param {!Range} range Selection range to resolve.
 * @return {?Object} Resolved text node and offset or null.
 */
export function cmpResolveCaretTextNode(
  root: HTMLElement,
  range: Range,
): {node: Text; offset: number} | null {
  if (!root.contains(range.startContainer)) return null;
  if (range.startContainer.nodeType === Node.TEXT_NODE) {
    return {node: range.startContainer as Text, offset: range.startOffset};
  }
  const el = range.startContainer as HTMLElement;
  const off = range.startOffset;
  if (off > 0 && el.childNodes[off - 1]) {
    let cur: Node = el.childNodes[off - 1];
    while (cur.nodeType === Node.ELEMENT_NODE && cur.lastChild) {
      if (
        (cur.lastChild as HTMLElement).tagName === 'BR' &&
        cur.childNodes.length > 1
      ) {
        cur = cur.childNodes[cur.childNodes.length - 2];
      } else {
        cur = cur.lastChild;
      }
    }
    if (cur.nodeType === Node.TEXT_NODE) {
      return {node: cur as Text, offset: (cur as Text).data.length};
    }
  }
  if (el.childNodes[off]) {
    let cur: Node = el.childNodes[off];
    while (cur.nodeType === Node.ELEMENT_NODE && cur.firstChild) {
      cur = cur.firstChild;
    }
    if (cur.nodeType === Node.TEXT_NODE) {
      return {node: cur as Text, offset: 0};
    }
  }
  return null;
}

/**
 * Place a collapsed caret at the start of a DOM element.
 * @param {!Node} el Target DOM node.
 */
function cmpPlaceCaretAtStart(el: Node): void {
  const sel = window.getSelection();
  if (!sel) return;
  const r = document.createRange();
  r.setStart(el, 0);
  r.collapse(true);
  sel.removeAllRanges();
  sel.addRange(r);
}

/**
 * Check if the editor has zero text or formatted block content (for placeholder & empty state).
 * @param {!HTMLElement} root Contenteditable editor root.
 * @return {boolean} True when editor has no visible text or block structure.
 */
function cmpRichIsEmpty(root: HTMLElement): boolean {
  if (root.querySelector('pre, blockquote, ul, ol')) return false;
  return cmpCleanRichText(root.textContent || '').length === 0;
}

/**
 * Normalize empty editor DOM so `:empty::before` placeholder displays cleanly.
 * @param {!HTMLElement} root Contenteditable editor root.
 */
export function cmpNormalizeEmptyRich(root: HTMLElement): void {
  if (cmpRichIsEmpty(root)) {
    root.innerHTML = '';
  }
}

/**
 * Find the active editable block element containing the caret inside root.
 * @param {!HTMLElement} root Contenteditable editor root.
 * @param {?Node} node Caret anchor node.
 * @return {?HTMLElement} Containing block element or null.
 */
export function cmpGetActiveRichBlock(
  root: HTMLElement,
  node: Node | null,
): HTMLElement | null {
  let cur: Node | null = node;
  while (cur && cur !== root) {
    if (cur.nodeType === Node.ELEMENT_NODE) {
      const tag = (cur as HTMLElement).tagName.toLowerCase();
      if (
        tag === 'li' ||
        tag === 'blockquote' ||
        tag === 'pre' ||
        tag === 'div' ||
        tag === 'p'
      ) {
        return cur as HTMLElement;
      }
    }
    cur = cur.parentNode;
  }
  return null;
}

/**
 * Return plain text before the caret inside a given container element.
 * @param {!HTMLElement} container Block container element.
 * @return {?string} Plain text preceding caret or null if caret outside container.
 */
export function cmpGetTextBeforeCaretIn(container: HTMLElement): string | null {
  const sel = window.getSelection();
  if (!sel || sel.rangeCount === 0 || !sel.isCollapsed) return null;
  const r = sel.getRangeAt(0);
  if (!container.contains(r.startContainer)) return null;
  const pre = document.createRange();
  pre.selectNodeContents(container);
  pre.setEnd(r.startContainer, r.startOffset);
  return cmpCleanRichText(pre.toString());
}

/**
 * Ensure bare inline root nodes on the caret line are wrapped in a `<div>` block.
 * @param {!HTMLElement} root Contenteditable editor root.
 * @return {?HTMLElement} Active block container or null.
 */
function cmpEnsureCaretBlockDiv(root: HTMLElement): HTMLElement | null {
  const sel = window.getSelection();
  if (!sel || sel.rangeCount === 0) return null;
  const r = sel.getRangeAt(0);
  if (!root.contains(r.startContainer)) return null;
  const existing = cmpGetActiveRichBlock(root, r.startContainer);
  if (existing) return existing;

  const blockTags = new Set(['div', 'p', 'ul', 'ol', 'blockquote', 'pre']);
  let topChild: Node | null = null;
  if (r.startContainer === root) {
    const resolved = cmpResolveCaretTextNode(root, r);
    if (resolved) {
      const resolvedBlock = cmpGetActiveRichBlock(root, resolved.node);
      if (resolvedBlock) return resolvedBlock;
      topChild = resolved.node;
      while (topChild && topChild.parentNode !== root)
        topChild = topChild.parentNode;
    } else if (root.childNodes.length > 0) {
      const cand =
        root.childNodes[
          Math.max(0, Math.min(r.startOffset - 1, root.childNodes.length - 1))
        ];
      if (
        cand?.nodeType === Node.ELEMENT_NODE &&
        blockTags.has((cand as HTMLElement).tagName.toLowerCase())
      ) {
        return cand as HTMLElement;
      }
      topChild = cand || null;
    }
  } else {
    topChild = r.startContainer;
    while (topChild && topChild.parentNode !== root) {
      topChild = topChild.parentNode;
    }
  }
  if (!topChild) {
    const div = document.createElement('div');
    div.appendChild(document.createElement('br'));
    root.appendChild(div);
    cmpPlaceCaretAtStart(div);
    return div;
  }

  // Group contiguous inline root siblings around topChild into a <div>.
  const siblings = Array.from(root.childNodes);
  const idx = siblings.indexOf(topChild as ChildNode);
  if (idx === -1) return null;
  let lo = idx;
  while (lo > 0) {
    const prev = siblings[lo - 1];
    if (
      prev.nodeType === Node.ELEMENT_NODE &&
      blockTags.has((prev as HTMLElement).tagName.toLowerCase())
    )
      break;
    lo--;
  }
  let hi = idx;
  while (hi + 1 < siblings.length) {
    const nxt = siblings[hi + 1];
    if (
      nxt.nodeType === Node.ELEMENT_NODE &&
      blockTags.has((nxt as HTMLElement).tagName.toLowerCase())
    )
      break;
    hi++;
  }
  const savedAnchor = r.startContainer;
  const savedOffset = r.startOffset;
  const div = document.createElement('div');
  root.insertBefore(div, siblings[lo]);
  for (let k = lo; k <= hi; k++) {
    div.appendChild(siblings[k]);
  }
  const nr = document.createRange();
  nr.setStart(savedAnchor, savedOffset);
  nr.collapse(true);
  sel.removeAllRanges();
  sel.addRange(nr);
  return div;
}

/**
 * Extract trailing nodes after the caret inside a block when converting a prefix trigger.
 * @param {!HTMLElement} block Block element containing the caret.
 * @param {!Range} range Current collapsed caret range.
 * @return {!DocumentFragment} Extracted trailing DOM nodes.
 */
function cmpExtractTrailingNodes(
  block: HTMLElement,
  range: Range,
): DocumentFragment {
  const tail = document.createRange();
  tail.setStart(range.startContainer, range.startOffset);
  tail.setEnd(block, block.childNodes.length);
  return tail.extractContents();
}

/**
 * Convert line-start Markdown block triggers (`- `, `* `, `1. `, `> `, ```` ``` ````).
 * @param {!HTMLElement} root Contenteditable editor root.
 * @param {boolean=} allowFenceOnEnter Whether bare fenced code delimiter triggers on Enter.
 * @param {boolean=} disableLeadingQuote Skip `> ` blockquote conversion when true.
 * @return {boolean} True if a block trigger converted the current line.
 */
export function cmpRichTryBlockTrigger(
  root: HTMLElement,
  allowFenceOnEnter = false,
  disableLeadingQuote = false,
): boolean {
  const sel = window.getSelection();
  if (!sel || sel.rangeCount === 0 || !sel.isCollapsed) return false;
  if (!root.contains(sel.anchorNode)) return false;
  const r = sel.getRangeAt(0);
  const curEl =
    r.startContainer.nodeType === Node.ELEMENT_NODE
      ? (r.startContainer as HTMLElement)
      : r.startContainer.parentElement;
  if (curEl?.closest('pre, blockquote, ul, ol, code')) return false;

  const block = cmpEnsureCaretBlockDiv(root);
  if (!block || block.tagName.toLowerCase() !== 'div') return false;
  const before = cmpGetTextBeforeCaretIn(block);
  if (before === null) return false;

  const isFenceSpace = before === '``` ';
  const isFenceEnter = allowFenceOnEnter && before === '```';
  if (isFenceSpace || isFenceEnter) {
    const tail = cmpExtractTrailingNodes(block, r);
    const pre = document.createElement('pre');
    const code = document.createElement('code');
    const tailTxt = cmpCleanRichText(tail.textContent || '');
    if (tailTxt) code.textContent = tailTxt;
    else code.appendChild(document.createElement('br'));
    pre.appendChild(code);
    block.replaceWith(pre);
    cmpPlaceCaretAtStart(code);
    return true;
  }

  let kind: 'ul' | 'ol' | 'quote' | null = null;
  let olStart = 1;
  if (/^[-*] $/.test(before)) {
    kind = 'ul';
  } else {
    const olM = before.match(/^(\d+)\. $/);
    if (olM) {
      kind = 'ol';
      olStart = Math.max(1, Number(olM[1]) || 1);
    } else if (
      before === '> ' &&
      !(disableLeadingQuote && block === root.firstElementChild)
    ) {
      kind = 'quote';
    }
  }
  if (!kind) return false;

  const tail = cmpExtractTrailingNodes(block, r);
  if (kind === 'quote') {
    const bq = document.createElement('blockquote');
    bq.appendChild(tail);
    if (!bq.childNodes.length) bq.appendChild(document.createElement('br'));
    block.replaceWith(bq);
    cmpPlaceCaretAtStart(bq);
    return true;
  }

  const listEl = document.createElement(kind);
  if (kind === 'ol' && olStart !== 1)
    listEl.setAttribute('start', String(olStart));
  const li = document.createElement('li');
  li.appendChild(tail);
  if (!li.childNodes.length) li.appendChild(document.createElement('br'));
  listEl.appendChild(li);
  block.replaceWith(listEl);
  cmpPlaceCaretAtStart(li);
  return true;
}

/**
 * Auto-convert inline Markdown triggers (`**b**`, `*i*`, `_i_`, `` `c` ``, `~~s~~`, `[l](u)`, `:sc:`).
 * @param {!HTMLElement} root Contenteditable editor root.
 * @return {?Object} Undo descriptor when an inline element was created, or null.
 */
export function cmpRichTryInlineTrigger(
  root: HTMLElement,
): RichInlineUndo | null {
  const sel = window.getSelection();
  if (!sel || sel.rangeCount === 0 || !sel.isCollapsed) return null;
  const r = sel.getRangeAt(0);
  if (
    !root.contains(r.startContainer) ||
    r.startContainer.nodeType !== Node.TEXT_NODE
  )
    return null;
  const textNode = r.startContainer as Text;
  const parentEl = textNode.parentElement;
  if (!parentEl || parentEl.closest('pre, code, a')) return null;

  const rawBefore = textNode.data.slice(0, r.startOffset);
  const rawAfter = textNode.data.slice(r.startOffset);
  const cleanBefore = cmpCleanRichText(rawBefore);

  let matchStart = -1;
  let rawMatched = '';
  let replacement: Node | null = null;
  let recordUndo = true;

  // 1. Bold **text**
  const boldM = cleanBefore.match(/\*\*([^*\n]+)\*\*$/);
  if (boldM && boldM[1].trim().length > 0) {
    rawMatched = boldM[0];
    matchStart = rawBefore.length - rawMatched.length;
    const el = document.createElement('strong');
    el.textContent = boldM[1];
    replacement = el;
  }

  // 2. Strikethrough ~~text~~
  if (!replacement) {
    const strikeM = cleanBefore.match(/~~([^~\n]+)~~$/);
    if (strikeM && strikeM[1].trim().length > 0) {
      rawMatched = strikeM[0];
      matchStart = rawBefore.length - rawMatched.length;
      const el = document.createElement('del');
      el.textContent = strikeM[1];
      replacement = el;
    }
  }

  // 3. Inline code `code`
  if (!replacement) {
    const codeM = cleanBefore.match(/`([^`\n]+)`$/);
    if (codeM && codeM[1].length > 0) {
      rawMatched = codeM[0];
      matchStart = rawBefore.length - rawMatched.length;
      const el = document.createElement('code');
      el.textContent = codeM[1];
      replacement = el;
    }
  }

  // 4. Italic *text* (not **) or _text_ (word-boundary aware)
  if (!replacement) {
    const starM = cleanBefore.match(/(^|[^*])(\*([^*\n]+)\*)$/);
    if (starM && starM[3].trim().length > 0 && !starM[3].startsWith('*')) {
      rawMatched = starM[2];
      matchStart = rawBefore.length - rawMatched.length;
      const el = document.createElement('em');
      el.textContent = starM[3];
      replacement = el;
    }
  }
  if (!replacement) {
    const underM = cleanBefore.match(/(^|[\s(\[{])(_([^_\n]+)_)$/);
    if (underM && underM[3].trim().length > 0) {
      rawMatched = underM[2];
      matchStart = rawBefore.length - rawMatched.length;
      const el = document.createElement('em');
      el.textContent = underM[3];
      replacement = el;
    }
  }

  // 5. Link [label](url) with strict URL scheme guard
  if (!replacement) {
    const linkM = cleanBefore.match(/\[([^\]\n]+)\]\(([^)\s]+)\)$/);
    if (linkM && cmpIsSafeRichHref(linkM[2])) {
      rawMatched = linkM[0];
      matchStart = rawBefore.length - rawMatched.length;
      const a = document.createElement('a');
      a.href = linkM[2];
      a.textContent = linkM[1];
      a.target = '_blank';
      a.rel = 'noopener noreferrer';
      replacement = a;
    }
  }

  // 6. Exact :shortcode: emoji replacement
  if (!replacement) {
    const scM = cleanBefore.match(/(^|[\s(\[{])(:([a-zA-Z0-9_+-]+):)$/);
    if (scM) {
      const hit = cmpFindEmojiByShortcode(scM[3]);
      if (hit) {
        rawMatched = scM[2];
        matchStart = rawBefore.length - rawMatched.length;
        replacement = document.createTextNode(hit.emoji);
        cmpRecordRecentEmoji(hit.emoji);
        recordUndo = false;
      }
    }
  }

  if (!replacement || matchStart < 0) return null;

  const prefix = rawBefore.slice(0, matchStart);
  const frag = document.createDocumentFragment();
  if (prefix) frag.appendChild(document.createTextNode(prefix));
  frag.appendChild(replacement);

  const afterText =
    rawAfter || (replacement instanceof HTMLElement ? RICH_ZWS : '');
  const afterNode = document.createTextNode(afterText);
  frag.appendChild(afterNode);

  const parent = textNode.parentNode!;
  parent.replaceChild(frag, textNode);

  const caretOff = afterText === RICH_ZWS ? 1 : 0;
  const nr = document.createRange();
  nr.setStart(afterNode, caretOff);
  nr.collapse(true);
  sel.removeAllRanges();
  sel.addRange(nr);

  if (recordUndo && replacement instanceof HTMLElement) {
    return {
      parent,
      formattedEl: replacement,
      afterNode,
      rawMarkdown: rawMatched,
    };
  }
  return null;
}

/**
 * Undo the immediately preceding inline auto-conversion on Backspace.
 * @param {!Object} undo Saved inline undo descriptor.
 * @return {boolean} True if inline conversion was undone.
 */
export function cmpRichApplyInlineUndo(undo: RichInlineUndo): boolean {
  const sel = window.getSelection();
  if (!sel || sel.rangeCount === 0 || !sel.isCollapsed) return false;
  if (!undo.formattedEl.isConnected || !undo.afterNode.isConnected)
    return false;
  const r = sel.getRangeAt(0);
  const atAfter = r.startContainer === undo.afterNode && r.startOffset <= 1;
  const atEndOfFormatted =
    undo.formattedEl.contains(r.startContainer) &&
    r.startOffset === (r.startContainer.textContent || '').length;
  if (!atAfter && !atEndOfFormatted) return false;

  const restored = undo.rawMarkdown.slice(0, -1);
  const restAfter = undo.afterNode.data.replace(/\u200B/g, '');
  const tn = document.createTextNode(restored + restAfter);
  const parent = undo.formattedEl.parentNode;
  if (!parent) return false;
  parent.replaceChild(tn, undo.formattedEl);
  if (undo.afterNode.parentNode === parent) parent.removeChild(undo.afterNode);

  const nr = document.createRange();
  nr.setStart(tn, restored.length);
  nr.collapse(true);
  sel.removeAllRanges();
  sel.addRange(nr);
  return true;
}

/**
 * Ensure an empty editable block contains a single `<br>` so Chromium keeps the caret inside it.
 * @param {!HTMLElement} el Block element to check.
 */
function cmpEnsureBlockBr(el: HTMLElement): void {
  if (
    !cmpCleanRichText(el.textContent || '') &&
    !el.querySelector('strong,em,del,u,code,a,br')
  ) {
    el.innerHTML = '';
    el.appendChild(document.createElement('br'));
  }
}

/**
 * Handle Backspace at start of an empty `<li>`, `<blockquote>`, or `<pre><code>` to unwrap cleanly.
 * @param {!HTMLElement} root Contenteditable editor root.
 * @return {boolean} True if block was unwrapped.
 */
export function cmpRichHandleBackspaceUnwrap(root: HTMLElement): boolean {
  const sel = window.getSelection();
  if (!sel || sel.rangeCount === 0 || !sel.isCollapsed) return false;
  const r = sel.getRangeAt(0);
  if (!root.contains(r.startContainer)) return false;

  const block = cmpGetActiveRichBlock(root, r.startContainer);
  if (!block) return false;
  const tag = block.tagName.toLowerCase();
  if (tag !== 'li' && tag !== 'blockquote' && tag !== 'pre') return false;
  const before = cmpGetTextBeforeCaretIn(block);
  if (before === null || before.length > 0) return false;

  if (tag === 'li') {
    const listEl = block.parentElement;
    if (
      !listEl ||
      (listEl.tagName.toLowerCase() !== 'ul' &&
        listEl.tagName.toLowerCase() !== 'ol')
    ) {
      return false;
    }
    const div = document.createElement('div');
    while (block.firstChild) div.appendChild(block.firstChild);
    cmpEnsureBlockBr(div);
    const items = Array.from(listEl.children);
    const idx = items.indexOf(block);
    if (items.length === 1) {
      listEl.replaceWith(div);
    } else if (idx === 0) {
      listEl.parentNode?.insertBefore(div, listEl);
      block.remove();
    } else {
      const afterList = document.createElement(listEl.tagName.toLowerCase());
      for (let k = idx + 1; k < items.length; k++)
        afterList.appendChild(items[k]);
      block.remove();
      listEl.parentNode?.insertBefore(div, listEl.nextSibling);
      if (afterList.children.length)
        listEl.parentNode?.insertBefore(afterList, div.nextSibling);
    }
    cmpPlaceCaretAtStart(div);
    cmpNormalizeEmptyRich(root);
    return true;
  }

  const div = document.createElement('div');
  if (tag === 'pre') {
    const txt = cmpCleanRichText(block.textContent || '');
    if (txt) div.textContent = txt;
    else div.appendChild(document.createElement('br'));
  } else {
    while (block.firstChild) div.appendChild(block.firstChild);
    cmpEnsureBlockBr(div);
  }
  block.replaceWith(div);
  cmpPlaceCaretAtStart(div);
  cmpNormalizeEmptyRich(root);
  return true;
}

/**
 * Handle Shift+Enter inside rich editor (list/quote continuation or clean div split).
 * @param {!HTMLElement} root Contenteditable editor root.
 * @return {boolean} True if Shift+Enter was handled.
 */
export function cmpRichHandleShiftEnter(root: HTMLElement): boolean {
  const sel = window.getSelection();
  if (!sel || sel.rangeCount === 0) return false;
  if (!sel.isCollapsed) sel.deleteFromDocument();
  const r = sel.getRangeAt(0);
  if (!root.contains(r.startContainer)) return false;

  const block = cmpEnsureCaretBlockDiv(root);
  if (!block) return false;
  const tag = block.tagName.toLowerCase();

  if (tag === 'pre') {
    const nl = document.createTextNode('\n');
    r.insertNode(nl);
    const nr = document.createRange();
    nr.setStartAfter(nl);
    nr.collapse(true);
    sel.removeAllRanges();
    sel.addRange(nr);
    return true;
  }

  if (tag === 'li') {
    const isEmptyLi =
      cmpCleanRichText(block.textContent || '').trim().length === 0;
    if (isEmptyLi) {
      return cmpRichHandleBackspaceUnwrap(root);
    }
    const tail = cmpExtractTrailingNodes(block, r);
    const nextLi = document.createElement('li');
    nextLi.appendChild(tail);
    cmpEnsureBlockBr(nextLi);
    cmpEnsureBlockBr(block);
    block.parentNode?.insertBefore(nextLi, block.nextSibling);
    cmpPlaceCaretAtStart(nextLi);
    return true;
  }

  if (tag === 'blockquote') {
    const bqText = cmpCleanRichText(block.textContent || '');
    const prevNode =
      r.startContainer === block && r.startOffset > 0
        ? block.childNodes[r.startOffset - 1]
        : r.startContainer.nodeType === Node.TEXT_NODE && r.startOffset === 0
          ? r.startContainer.previousSibling
          : null;
    const onEmptyTrailingLine = !bqText.trim() || prevNode?.nodeName === 'BR';
    if (onEmptyTrailingLine) {
      const div = document.createElement('div');
      div.appendChild(document.createElement('br'));
      block.parentNode?.insertBefore(div, block.nextSibling);
      if (prevNode?.nodeName === 'BR') prevNode.remove();
      if (!cmpCleanRichText(block.textContent || '').trim()) block.remove();
      cmpPlaceCaretAtStart(div);
      return true;
    }
    const br = document.createElement('br');
    r.insertNode(br);
    const nr = document.createRange();
    nr.setStartAfter(br);
    nr.collapse(true);
    sel.removeAllRanges();
    sel.addRange(nr);
    return true;
  }

  // Plain <div>: split at caret into a new <div>.
  const tail = cmpExtractTrailingNodes(block, r);
  const nextDiv = document.createElement('div');
  nextDiv.appendChild(tail);
  if (
    !cmpCleanRichText(nextDiv.textContent || '') &&
    !nextDiv.querySelector('strong,em,del,u,code,a')
  ) {
    nextDiv.innerHTML = '';
    nextDiv.appendChild(document.createElement('br'));
  }
  if (
    !cmpCleanRichText(block.textContent || '') &&
    !block.querySelector('strong,em,del,u,code,a')
  ) {
    block.innerHTML = '';
    block.appendChild(document.createElement('br'));
  }
  block.parentNode?.insertBefore(nextDiv, block.nextSibling);
  cmpPlaceCaretAtStart(nextDiv);
  return true;
}

/**
 * Insert plain text cleanly at the caret inside the rich editor.
 * @param {!HTMLElement} root Contenteditable editor root.
 * @param {string} text Plain text to insert.
 * @param {?Range=} savedRange Optional saved selection range to restore before insert.
 */
export function cmpRichInsertText(
  root: HTMLElement,
  text: string,
  savedRange?: Range | null,
): void {
  root.focus();
  const sel = window.getSelection();
  if (!sel) return;
  if (savedRange && root.contains(savedRange.startContainer)) {
    sel.removeAllRanges();
    sel.addRange(savedRange.cloneRange());
  } else if (sel.rangeCount === 0 || !root.contains(sel.anchorNode)) {
    cmpPlaceCaretAtEnd(root);
  }
  let r = sel.getRangeAt(0);
  if (r.collapsed && r.startContainer === root) {
    const resolved = cmpResolveCaretTextNode(root, r);
    if (resolved) {
      const nr = document.createRange();
      nr.setStart(resolved.node, resolved.offset);
      nr.collapse(true);
      sel.removeAllRanges();
      sel.addRange(nr);
      r = nr;
    } else if (r.startOffset > 0) {
      const prev = root.childNodes[r.startOffset - 1];
      if (prev && prev.nodeType === Node.ELEMENT_NODE) {
        const tag = (prev as HTMLElement).tagName.toLowerCase();
        if (tag === 'div' || tag === 'p' || tag === 'blockquote') {
          cmpPlaceCaretAtEnd(prev);
          r = sel.getRangeAt(0);
        }
      }
    }
  }
  if (!r.collapsed) r.deleteContents();
  const lines = String(text || '').split(/\r?\n/);
  if (lines.length === 1) {
    const tn = document.createTextNode(lines[0]);
    r.insertNode(tn);
    const nr = document.createRange();
    nr.setStart(tn, tn.data.length);
    nr.collapse(true);
    sel.removeAllRanges();
    sel.addRange(nr);
    return;
  }
  for (let i = 0; i < lines.length; i++) {
    if (i > 0) cmpRichHandleShiftEnter(root);
    const curSel = window.getSelection();
    if (curSel && curSel.rangeCount > 0 && lines[i]) {
      const cr = curSel.getRangeAt(0);
      const tn = document.createTextNode(lines[i]);
      cr.insertNode(tn);
      const nr = document.createRange();
      nr.setStart(tn, tn.data.length);
      nr.collapse(true);
      curSel.removeAllRanges();
      curSel.addRange(nr);
    }
  }
}

/**
 * Apply a toolbar formatting action to the current rich editor selection.
 * @param {!HTMLElement} root Contenteditable editor root.
 * @param {string} kind Formatting action identifier (`bold`, `italic`, `quote`, `ulist`, etc.).
 */
export function cmpRichApplyToolbarFormat(
  root: HTMLElement,
  kind: string,
): void {
  root.focus();
  const sel = window.getSelection();
  if (!sel || sel.rangeCount === 0 || !root.contains(sel.anchorNode)) {
    cmpPlaceCaretAtEnd(root);
  }
  const activeSel = window.getSelection();
  if (!activeSel || activeSel.rangeCount === 0) return;
  const r = activeSel.getRangeAt(0);

  if (
    kind === 'ulist' ||
    kind === 'olist' ||
    kind === 'quote' ||
    kind === 'codeblock'
  ) {
    const block = cmpEnsureCaretBlockDiv(root);
    if (!block) return;
    const tag = block.tagName.toLowerCase();
    if (kind === 'codeblock') {
      if (tag === 'pre') {
        const div = document.createElement('div');
        div.textContent = cmpCleanRichText(block.textContent || '');
        if (!div.textContent) div.appendChild(document.createElement('br'));
        block.replaceWith(div);
        cmpPlaceCaretAtEnd(div);
      } else {
        const pre = document.createElement('pre');
        const code = document.createElement('code');
        const txt = cmpCleanRichText(block.textContent || '');
        if (txt) code.textContent = txt;
        else code.appendChild(document.createElement('br'));
        pre.appendChild(code);
        block.replaceWith(pre);
        cmpPlaceCaretAtEnd(code);
      }
      return;
    }
    if (kind === 'quote') {
      if (tag === 'blockquote') {
        const div = document.createElement('div');
        while (block.firstChild) div.appendChild(block.firstChild);
        if (!div.childNodes.length)
          div.appendChild(document.createElement('br'));
        block.replaceWith(div);
        cmpPlaceCaretAtEnd(div);
      } else {
        const bq = document.createElement('blockquote');
        while (block.firstChild) bq.appendChild(block.firstChild);
        if (!bq.childNodes.length) bq.appendChild(document.createElement('br'));
        block.replaceWith(bq);
        cmpPlaceCaretAtEnd(bq);
      }
      return;
    }
    const listTag = kind === 'olist' ? 'ol' : 'ul';
    if (
      tag === 'li' &&
      block.parentElement?.tagName.toLowerCase() === listTag
    ) {
      cmpPlaceCaretAtStart(block);
      cmpRichHandleBackspaceUnwrap(root);
      return;
    }
    const list = document.createElement(listTag);
    const li = document.createElement('li');
    while (block.firstChild) li.appendChild(block.firstChild);
    if (!li.childNodes.length) li.appendChild(document.createElement('br'));
    list.appendChild(li);
    block.replaceWith(list);
    cmpPlaceCaretAtEnd(li);
    return;
  }

  const inlineTagMap: Record<string, string> = {
    bold: 'strong',
    italic: 'em',
    underline: 'u',
    strike: 'del',
    code: 'code',
  };
  if (kind === 'link') {
    const selTxt = cmpCleanRichText(r.toString()).trim();
    const isUrl = /^https?:\/\/\S+$/i.test(selTxt);
    const label = isUrl ? 'link' : selTxt || 'link';
    const href =
      isUrl && cmpIsSafeRichHref(selTxt) ? selTxt : 'https://example.com';
    const a = document.createElement('a');
    a.href = href;
    a.textContent = label;
    a.target = '_blank';
    a.rel = 'noopener noreferrer';
    r.deleteContents();
    r.insertNode(a);
    const after = document.createTextNode(RICH_ZWS);
    a.parentNode?.insertBefore(after, a.nextSibling);
    const nr = document.createRange();
    nr.setStart(after, 1);
    nr.collapse(true);
    activeSel.removeAllRanges();
    activeSel.addRange(nr);
    return;
  }

  const wrapTag = inlineTagMap[kind];
  if (!wrapTag) return;
  const anchorEl =
    r.startContainer.nodeType === Node.ELEMENT_NODE
      ? (r.startContainer as HTMLElement)
      : r.startContainer.parentElement;
  const existing = anchorEl?.closest(wrapTag) as HTMLElement | null;
  if (existing && root.contains(existing)) {
    const parent = existing.parentNode;
    if (parent) {
      const lastMoved = existing.lastChild;
      while (existing.firstChild)
        parent.insertBefore(existing.firstChild, existing);
      parent.removeChild(existing);
      if (lastMoved) cmpPlaceCaretAtEnd(lastMoved);
    }
    return;
  }
  const el = document.createElement(wrapTag);
  if (r.collapsed) {
    el.textContent = kind;
    r.insertNode(el);
    const nr = document.createRange();
    nr.selectNodeContents(el);
    activeSel.removeAllRanges();
    activeSel.addRange(nr);
  } else {
    const frag = r.extractContents();
    el.appendChild(frag);
    r.insertNode(el);
    const after = document.createTextNode(RICH_ZWS);
    el.parentNode?.insertBefore(after, el.nextSibling);
    const nr = document.createRange();
    nr.setStart(after, 1);
    nr.collapse(true);
    activeSel.removeAllRanges();
    activeSel.addRange(nr);
  }
}
