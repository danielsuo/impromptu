export interface RichInlineUndo {
  parent: Node;
  formattedEl: HTMLElement;
  afterNode: Text;
  rawMarkdown: string;
}

export const RICH_ZWS = '\u200B';

/**
 * Validate that a Markdown link href uses a safe http(s) or root-relative URL.
 * @param {string} raw Raw URL string.
 * @return {boolean} True when href is safe to render as an anchor.
 */
export function cmpIsSafeRichHref(raw: string): boolean {
  const t = String(raw || '').trim();
  if (!t) return false;
  if (t.startsWith('https://') || t.startsWith('http://')) return true;
  return t.startsWith('/') && !t.startsWith('//');
}

/**
 * Normalize non-breaking spaces and strip zero-width sentinels from editor text.
 * @param {string} raw Raw text string.
 * @return {string} Normalized plain string.
 */
export function cmpCleanRichText(raw: string): string {
  return String(raw || '')
    .replace(/\u200B/g, '')
    .replace(/\u00A0/g, ' ');
}

/**
 * Strip zero-width sentinels inside the editor once adjacent typing lands.
 * @param {!HTMLElement} root Contenteditable editor root.
 */
export function cmpSweepEditorSentinels(root: HTMLElement): void {
  const sel = window.getSelection();
  const anchor = sel && sel.rangeCount > 0 ? sel.anchorNode : null;
  const anchorOff = sel && sel.rangeCount > 0 ? sel.anchorOffset : 0;
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
  const toClean: Text[] = [];
  let cur: Node | null;
  while ((cur = walker.nextNode())) {
    const tn = cur as Text;
    if (!tn.data.includes(RICH_ZWS)) continue;
    if (tn === anchor && tn.data === RICH_ZWS) continue;
    toClean.push(tn);
  }
  for (const tn of toClean) {
    const idx = tn.data.indexOf(RICH_ZWS);
    const nextData = tn.data.replace(/\u200B/g, '');
    const isCaret = tn === anchor && sel;
    tn.data = nextData;
    if (isCaret && sel) {
      const nextOff = Math.max(0, Math.min(nextData.length, anchorOff > idx ? anchorOff - 1 : anchorOff));
      try {
        const r = document.createRange();
        r.setStart(tn, nextOff);
        r.collapse(true);
        sel.removeAllRanges();
        sel.addRange(r);
      } catch {
        // Ignore range errors if node detached.
      }
    }
  }
}

/**
 * Serialize inline DOM nodes inside a block back into lossless Markdown.
 * @param {!NodeListOf<!ChildNode>|!Array<!ChildNode>} nodes Child nodes to serialize.
 * @return {string} Serialized Markdown string.
 */
function cmpSerializeInlineNodes(nodes: NodeListOf<ChildNode> | ChildNode[]): string {
  let out = '';
  const list = Array.from(nodes);
  for (let i = 0; i < list.length; i++) {
    const node = list[i];
    if (node.nodeType === Node.TEXT_NODE) {
      out += cmpCleanRichText((node as Text).data);
      continue;
    }
    if (node.nodeType !== Node.ELEMENT_NODE) continue;
    const el = node as HTMLElement;
    const tag = el.tagName.toLowerCase();
    if (tag === 'br') {
      if (i < list.length - 1) out += '\n';
      continue;
    }
    const inner = cmpSerializeInlineNodes(el.childNodes);
    if (!inner) continue;
    if (tag === 'strong' || tag === 'b') out += `**${inner}**`;
    else if (tag === 'em' || tag === 'i') out += `*${inner}*`;
    else if (tag === 'del' || tag === 's' || tag === 'strike') out += `~~${inner}~~`;
    else if (tag === 'u') out += `<u>${inner}</u>`;
    else if (tag === 'code') out += `\`${inner}\``;
    else if (tag === 'a') {
      const href = el.getAttribute('href') || '';
      out += cmpIsSafeRichHref(href) ? `[${inner}](${href})` : inner;
    } else {
      out += inner;
    }
  }
  return out;
}

/**
 * Serialize the rich contenteditable root into lossless Markdown.
 * @param {!HTMLElement} root Contenteditable editor root.
 * @return {string} Serialized Markdown string.
 */
export function serializeRichToMarkdown(root: HTMLElement): string {
  const lines: string[] = [];
  let inlineBuf: ChildNode[] = [];

  const flushInlineBuf = (): void => {
    if (!inlineBuf.length) return;
    const text = cmpSerializeInlineNodes(inlineBuf);
    inlineBuf = [];
    if (text || lines.length > 0) lines.push(text);
  };

  for (const child of Array.from(root.childNodes)) {
    if (child.nodeType === Node.TEXT_NODE) {
      inlineBuf.push(child);
      continue;
    }
    if (child.nodeType !== Node.ELEMENT_NODE) continue;
    const el = child as HTMLElement;
    const tag = el.tagName.toLowerCase();
    if (tag === 'ul') {
      flushInlineBuf();
      for (const li of Array.from(el.children)) {
        if (li.tagName.toLowerCase() === 'li') {
          lines.push(`- ${cmpSerializeInlineNodes(li.childNodes)}`);
        }
      }
      continue;
    }
    if (tag === 'ol') {
      flushInlineBuf();
      let idx = Number(el.getAttribute('start') || '1') || 1;
      for (const li of Array.from(el.children)) {
        if (li.tagName.toLowerCase() === 'li') {
          lines.push(`${idx}. ${cmpSerializeInlineNodes(li.childNodes)}`);
          idx++;
        }
      }
      continue;
    }
    if (tag === 'blockquote') {
      flushInlineBuf();
      const qTxt = cmpSerializeInlineNodes(el.childNodes);
      for (const ql of qTxt.split('\n')) {
        lines.push(ql ? `> ${ql}` : '> ');
      }
      continue;
    }
    if (tag === 'pre') {
      flushInlineBuf();
      const codeEl = el.querySelector('code');
      const raw = cmpCleanRichText((codeEl ? codeEl.textContent : el.textContent) || '').replace(/\n$/, '');
      lines.push(`\`\`\`\n${raw}\n\`\`\``);
      continue;
    }
    if (tag === 'div' || tag === 'p') {
      flushInlineBuf();
      lines.push(cmpSerializeInlineNodes(el.childNodes));
      continue;
    }
    if (tag === 'br') {
      if (inlineBuf.length) {
        flushInlineBuf();
      } else if (lines.length > 0) {
        lines.push('');
      }
      continue;
    }
    inlineBuf.push(child);
  }
  flushInlineBuf();

  while (lines.length && lines[lines.length - 1] === '') lines.pop();
  return lines.join('\n');
}

/**
 * Append inline Markdown tokens safely as DOM nodes into a parent element.
 * @param {!HTMLElement} parent Target parent element.
 * @param {string} text Inline Markdown string.
 */
function cmpAppendRichInline(parent: HTMLElement, text: string): void {
  const re = /(`[^`\n]+`|\*\*[^*\n]+\*\*|~~[^~\n]+~~|<u>[^<\n]+<\/u>|\*[^*\n]+\*|\[[^\]\n]+\]\([^)\s]+\))/g;
  let last = 0;
  let m: RegExpExecArray | null;
  while ((m = re.exec(text)) !== null) {
    if (m.index > last) parent.appendChild(document.createTextNode(text.slice(last, m.index)));
    const tok = m[0];
    if (tok.startsWith('`') && tok.endsWith('`')) {
      const el = document.createElement('code');
      el.textContent = tok.slice(1, -1);
      parent.appendChild(el);
    } else if (tok.startsWith('**') && tok.endsWith('**')) {
      const el = document.createElement('strong');
      cmpAppendRichInline(el, tok.slice(2, -2));
      parent.appendChild(el);
    } else if (tok.startsWith('~~') && tok.endsWith('~~')) {
      const el = document.createElement('del');
      cmpAppendRichInline(el, tok.slice(2, -2));
      parent.appendChild(el);
    } else if (tok.startsWith('<u>') && tok.endsWith('</u>')) {
      const el = document.createElement('u');
      cmpAppendRichInline(el, tok.slice(3, -4));
      parent.appendChild(el);
    } else if (tok.startsWith('*') && tok.endsWith('*')) {
      const el = document.createElement('em');
      cmpAppendRichInline(el, tok.slice(1, -1));
      parent.appendChild(el);
    } else if (tok.startsWith('[')) {
      const lm = tok.match(/^\[([^\]\n]+)\]\(([^)\s]+)\)$/);
      if (lm && cmpIsSafeRichHref(lm[2])) {
        const a = document.createElement('a');
        a.href = lm[2];
        a.textContent = lm[1];
        a.target = '_blank';
        a.rel = 'noopener noreferrer';
        parent.appendChild(a);
      } else {
        parent.appendChild(document.createTextNode(tok));
      }
    }
    last = m.index + tok.length;
  }
  if (last < text.length) {
    parent.appendChild(document.createTextNode(text.slice(last)));
  } else if (parent.lastChild && parent.lastChild.nodeType === Node.ELEMENT_NODE) {
    const ltag = (parent.lastChild as HTMLElement).tagName.toLowerCase();
    if (ltag !== 'br') parent.appendChild(document.createTextNode(RICH_ZWS));
  }
}

/**
 * Hydrate a Markdown string into clean rich DOM inside the contenteditable editor.
 * @param {string} md Markdown string to hydrate.
 * @param {!HTMLElement} root Contenteditable editor root.
 */
export function renderMarkdownToRichDom(md: string, root: HTMLElement): void {
  root.innerHTML = '';
  const src = String(md || '');
  if (!src) return;
  const segments = src.split(/(```[\s\S]*?```)/g);
  for (const seg of segments) {
    if (!seg) continue;
    if (seg.startsWith('```') && seg.endsWith('```') && seg.length >= 6) {
      const inner = seg.slice(3, -3).replace(/^[a-zA-Z0-9_-]*\r?\n/, '').replace(/\r?\n$/, '');
      const pre = document.createElement('pre');
      const code = document.createElement('code');
      code.textContent = inner;
      pre.appendChild(code);
      root.appendChild(pre);
      continue;
    }
    const lines = seg.split(/\r?\n/);
    let i = 0;
    while (i < lines.length) {
      const line = lines[i];
      if (/^>\s?/.test(line)) {
        const qLines: string[] = [];
        while (i < lines.length && /^>\s?/.test(lines[i])) {
          qLines.push(lines[i].replace(/^>\s?/, ''));
          i++;
        }
        const bq = document.createElement('blockquote');
        qLines.forEach((ql, qi) => {
          if (qi > 0) bq.appendChild(document.createElement('br'));
          cmpAppendRichInline(bq, ql);
        });
        if (!bq.childNodes.length) bq.appendChild(document.createElement('br'));
        root.appendChild(bq);
        continue;
      }
      if (/^[ \t]*[-*•]\s+/.test(line)) {
        const ul = document.createElement('ul');
        while (i < lines.length && /^[ \t]*[-*•]\s+/.test(lines[i])) {
          const li = document.createElement('li');
          cmpAppendRichInline(li, lines[i].replace(/^[ \t]*[-*•]\s+/, ''));
          if (!li.childNodes.length) li.appendChild(document.createElement('br'));
          ul.appendChild(li);
          i++;
        }
        root.appendChild(ul);
        continue;
      }
      if (/^[ \t]*\d+\.\s+/.test(line)) {
        const ol = document.createElement('ol');
        while (i < lines.length && /^[ \t]*\d+\.\s+/.test(lines[i])) {
          const li = document.createElement('li');
          cmpAppendRichInline(li, lines[i].replace(/^[ \t]*\d+\.\s+/, ''));
          if (!li.childNodes.length) li.appendChild(document.createElement('br'));
          ol.appendChild(li);
          i++;
        }
        root.appendChild(ol);
        continue;
      }
      const div = document.createElement('div');
      if (line) cmpAppendRichInline(div, line);
      else div.appendChild(document.createElement('br'));
      root.appendChild(div);
      i++;
    }
  }
}
