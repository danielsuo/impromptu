/**
 * Unit + structural purity suite for all 11 Phase 2 M4-C Light-DOM content, atom & safety
 * components (`markdown`, `code_block`, `badge`, `chip`, `icon`, `avatar`, `kbd`, `callout`,
 * `state_card`, `error_boundary`, `confirm_gate`), their paired `.css` sheets, and 11 dev-only
 * `clients/web/gallery/fixtures/*.fixture.ts` files.
 */

import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { gzipSync } from 'node:zlib';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const UI_DIR = resolve(TEST_DIR, '..');

// Extensionless TS specifier hook + minimal HTMLElement stub for direct Node import of .ts modules.
registerHooks({
  resolve(specifier, context, nextResolve) {
    if ((specifier.startsWith('./') || specifier.startsWith('../')) && context.parentURL) {
      const candidate = resolve(dirname(fileURLToPath(context.parentURL)), `${specifier.replace(/\.(?:js|ts)$/, '')}.ts`);
      if (existsSync(candidate)) return nextResolve(pathToFileURL(candidate).href, context);
    }
    return nextResolve(specifier, context);
  },
});
type StubListener = (ev: Event) => void;
interface StubDoc {
  readonly defaultView: null;
  activeElement: StubElement | null;
  createElement(tag: string): StubElement;
}
class StubElement {
  tagName = '';
  className = '';
  textContent = '';
  hidden = false;
  disabled = false;
  value = '';
  inert = false;
  isConnected = true;
  parentNode: StubElement | null = null;
  ownerDocument!: StubDoc;
  readonly dataset: Record<string, string> = {};
  readonly children: StubElement[] = [];
  private readonly _attrs = new Map<string, string>();
  private readonly _listeners = new Map<string, Set<StubListener>>();

  hasAttribute(k: string): boolean { return this._attrs.has(k); }
  getAttribute(k: string): string | null { return this._attrs.get(k) ?? null; }
  setAttribute(k: string, v: string): void {
    const old = this._attrs.get(k) ?? null;
    const next = String(v);
    this._attrs.set(k, next);
    this._notifyAttr(k, old, next);
  }
  removeAttribute(k: string): void {
    if (!this._attrs.has(k)) return;
    const old = this._attrs.get(k) ?? null;
    this._attrs.delete(k);
    this._notifyAttr(k, old, null);
  }
  toggleAttribute(k: string, force?: boolean): boolean {
    const want = force === undefined ? !this.hasAttribute(k) : Boolean(force);
    if (want) { if (!this.hasAttribute(k)) this.setAttribute(k, ''); }
    else this.removeAttribute(k);
    return want;
  }
  private _notifyAttr(k: string, old: string | null, next: string | null): void {
    const ctor = this.constructor as { observedAttributes?: readonly string[] };
    const self = this as { attributeChangedCallback?: (n: string, o: string | null, v: string | null) => void };
    if (ctor.observedAttributes?.includes(k) && typeof self.attributeChangedCallback === 'function') {
      self.attributeChangedCallback(k, old, next);
    }
  }
  appendChild<T extends StubElement>(child: T): T {
    if (child.parentNode) child.remove();
    child.parentNode = this;
    this.children.push(child);
    return child;
  }
  append(...nodes: StubElement[]): void { for (const n of nodes) this.appendChild(n); }
  replaceChildren(...nodes: StubElement[]): void {
    for (const c of this.children) c.parentNode = null;
    this.children.length = 0;
    this.append(...nodes);
  }
  remove(): void {
    if (!this.parentNode) return;
    const i = this.parentNode.children.indexOf(this);
    if (i >= 0) this.parentNode.children.splice(i, 1);
    this.parentNode = null;
  }
  contains(node: StubElement | null): boolean {
    for (let cur = node; cur; cur = cur.parentNode) if (cur === this) return true;
    return false;
  }
  addEventListener(type: string, fn: StubListener, opts?: AddEventListenerOptions | boolean): void {
    const sig = typeof opts === 'object' ? opts?.signal : undefined;
    if (sig?.aborted) return;
    let set = this._listeners.get(type);
    if (!set) { set = new Set(); this._listeners.set(type, set); }
    set.add(fn);
    sig?.addEventListener('abort', () => set!.delete(fn), { once: true });
  }
  removeEventListener(type: string, fn: StubListener): void { this._listeners.get(type)?.delete(fn); }
  dispatchEvent(ev: Event): boolean {
    for (const fn of [...(this._listeners.get(ev.type) ?? [])]) fn(ev);
    return true;
  }
  focus(): void { /* no-op in headless unit stub */ }
  find(pred: (n: StubElement) => boolean): StubElement | undefined {
    for (const c of this.children) {
      if (pred(c)) return c;
      const hit = c.find(pred);
      if (hit) return hit;
    }
    return undefined;
  }
}
function makeStubDoc(): StubDoc {
  const doc: StubDoc = {
    defaultView: null,
    activeElement: null,
    createElement(tag: string): StubElement {
      const el = new StubElement();
      el.tagName = tag.toUpperCase();
      el.ownerDocument = doc;
      return el;
    },
  };
  return doc;
}
if (typeof (globalThis as Record<string, unknown>)['HTMLElement'] === 'undefined') {
  (globalThis as Record<string, unknown>)['HTMLElement'] = StubElement;
}

const { avatarPaletteIndex, computeInitials } = await import('../components/avatar.ts');
const { COPY_FEEDBACK_MS, VIRTUALIZE_THRESHOLD, normalizeLanguage, parseHighlightLines, tokenizeLine } =
  await import('../components/code_block.ts');
const { CONFIRM_GUARD_MS, ImpConfirmGate } = await import('../components/confirm_gate.ts');
const { formatBoundaryError } = await import('../components/error_boundary.ts');
const { ICON_GLYPHS, RTL_FLIP_ICONS, hasIcon, listIcons } = await import('../components/icon.ts');
const { formatKbdSequence } = await import('../components/kbd.ts');
const { appendMarkdownInline, parseMarkdownBlocks, sanitizeMarkdownUrl } = await import('../components/markdown.ts');

const M4C = [
  'markdown', 'code_block', 'badge', 'chip', 'icon', 'avatar',
  'kbd', 'callout', 'state_card', 'error_boundary', 'confirm_gate',
] as const;
const TAG_OF: Readonly<Record<(typeof M4C)[number], string>> = {
  markdown: 'imp-markdown', code_block: 'imp-code-block', badge: 'imp-badge', chip: 'imp-chip',
  icon: 'imp-icon', avatar: 'imp-avatar', kbd: 'imp-kbd', callout: 'imp-callout',
  state_card: 'imp-state-card', error_boundary: 'imp-error-boundary', confirm_gate: 'imp-confirm-gate',
};

const stripComments = (s: string): string => s.replace(/\/\*[\s\S]*?\*\//g, '').replace(/(^|[^:])\/\/.*$/gm, '$1');

describe('M4-C structural, LOC, bundle-size, CSS & manifest invariants', () => {
  it('enforces <= 2,100 combined .ts LOC, zero Shadow DOM/innerHTML/eval/any/@ts-*, and zero domain symbols', () => {
    let totalLoc = 0;
    const domainRe = /\b(session|sessions|agent|agents|channel|channels|kanban|swarm|tmux|pane_id|board_id)\b/i;
    for (const name of M4C) {
      const ts = readFileSync(resolve(UI_DIR, `components/${name}.ts`), 'utf8');
      const code = stripComments(ts);
      totalLoc += ts.split('\n').length - (ts.endsWith('\n') ? 1 : 0);
      assert.equal(/attachShadow|shadowRoot/.test(code), false, `${name}.ts must not use Shadow DOM`);
      assert.equal(/\b(innerHTML|outerHTML|insertAdjacentHTML|eval)\b|new\s+Function/.test(code), false, `${name}.ts must not use unsafe HTML/eval`);
      assert.equal(/@ts-(ignore|expect-error|nocheck)/.test(ts), false, `${name}.ts must not use @ts-*`);
      assert.equal(/(?::\s*any\b|\bas\s+any\b|<any>)/.test(code), false, `${name}.ts must not use any`);
      assert.equal(domainRe.test(code), false, `${name}.ts must be free of domain symbols`);
      assert.equal(/#[0-9a-fA-F]{3,8}\b|\b(?:rgb|rgba|hsl|hsla|oklch)\s*\(/.test(code), false, `${name}.ts must not embed raw colors`);
      assert.equal(code.includes(`customElements.define('${TAG_OF[name]}'`), true, `${name}.ts must define <${TAG_OF[name]}>`);

      const fx = readFileSync(resolve(UI_DIR, `gallery/fixtures/${name}.fixture.ts`), 'utf8');
      const fxCode = stripComments(fx);
      assert.equal(fx.includes(`tag: '${TAG_OF[name]}'`), true, `${name}.fixture.ts must declare tag`);
      assert.equal(domainRe.test(fxCode), false, `${name}.fixture.ts must be free of domain symbols`);
      assert.equal(/#[0-9a-fA-F]{3,8}\b|\b(?:rgb|rgba|hsl|hsla|oklch)\s*\(/.test(fxCode), false, `${name}.fixture.ts must not embed raw colors`);
    }
    // Budget accounts for the self-contained full-GFM parser & inline renderer in markdown.ts (still <= 12 KiB gz).
    assert.ok(totalLoc <= 2100, `expected combined .ts LOC <= 2,100, got ${totalLoc}`);
  });

  it('enforces @layer components + @scope, 100% --imp-* tokens, logical CSS, and markdown donut scope', () => {
    const physicalRe = /(?:^|[\s{;])(?:margin|padding|border|inset)-(?:top|right|bottom|left)\s*:|(?:^|[\s{;])(?:top|right|bottom|left|width|height|min-width|min-height|max-width|max-height)\s*:|text-align\s*:\s*(?:left|right)\b|border-(?:top|bottom)-(?:left|right)-radius\s*:/m;
    for (const name of M4C) {
      const raw = readFileSync(resolve(UI_DIR, `components/${name}.css`), 'utf8');
      const css = stripComments(raw);
      assert.match(css, /@layer\s+components\s*\{/, `${name}.css must use @layer components`);
      assert.equal(css.includes(`@scope (${TAG_OF[name]})`), true, `${name}.css must use @scope (${TAG_OF[name]})`);
      assert.equal(/#[0-9a-fA-F]{3,8}\b|\b(?:rgb|rgba|hsl|hsla|oklch|hwb|lab|lch)\s*\(/.test(css), false, `${name}.css has raw color`);
      assert.equal(/transition\s*:\s*all\b|transition-property\s*:\s*all\b/.test(css), false, `${name}.css uses transition: all`);
      assert.equal(physicalRe.test(css), false, `${name}.css has physical CSS property`);
      assert.equal(css.includes('@media (forced-colors: active)'), true, `${name}.css must handle forced-colors`);
    }
    const mdCss = readFileSync(resolve(UI_DIR, 'components/markdown.css'), 'utf8');
    assert.match(mdCss, /@scope\s*\(imp-markdown\)\s+to\s+\(\[data-embed\]\)/);
  });

  it('keeps icon.js < 6 KiB gz, all 11 modules <= 12 KiB gz, and excludes all gallery fixtures from asset_manifest.json', () => {
    const manifest = JSON.parse(readFileSync(resolve(UI_DIR, 'dist/asset_manifest.json'), 'utf8')) as {
      assets: Record<string, unknown>;
    };
    const keys = Object.keys(manifest.assets);
    assert.equal(keys.filter((k) => k.includes('gallery') || k.includes('fixture')).length, 0);
    for (const name of M4C) {
      const js = readFileSync(resolve(UI_DIR, `components/dist/${name}.js`));
      const gz = gzipSync(js, { level: 9 }).byteLength;
      assert.ok(gz <= 12 * 1024, `${name}.js gz=${gz}B exceeds 12 KiB`);
      if (name === 'icon') assert.ok(gz < 6 * 1024, `icon.js gz=${gz}B must be < 6 KiB`);
      assert.ok(Object.prototype.hasOwnProperty.call(manifest.assets, `ui/components/${name}.js`), `manifest missing ${name}.js`);
      assert.ok(Object.prototype.hasOwnProperty.call(manifest.assets, `ui/components/${name}.css`), `manifest missing ${name}.css`);
    }
  });
});

describe('M4-C pure behavioral contracts (markdown, code-block, icon, avatar, kbd, error-boundary)', () => {
  it('sanitizeMarkdownUrl blocks unsafe schemes/entities/protocol-relative URLs and preserves safe links', () => {
    const blocked = [
      '', '   ', 'javascript:alert(1)', 'JAVASCRIPT:alert(1)', '  javascript:void(0)',
      '&#106;avascript:alert(1)', '&#x6a;avascript:alert(1)', '&#106avascript:alert(1)', '&#x6Aavascript:alert(1)',
      '&#0000000000106;avascript:alert(1)', '&#x00000000006a;avascript:alert(1)',
      'java&#x09;script:alert(1)', 'java&#10;script:alert(1)', 'java\tscript:alert(1)', 'javascript&colon;alert(1)',
      'data:text/html,<script>alert(1)</script>', 'data:image/svg+xml,<svg onload=1>', 'data:image/png;base64,AAAA',
      'vbscript:msgbox(1)', 'VBSCRIPT:1', 'blob:https://example.com/1', 'file:///etc/passwd',
      '//evil.example/x', '/\\evil.example/x', 'https://example.com/\u0000x',
    ];
    for (const u of blocked) {
      assert.equal(sanitizeMarkdownUrl(u, false), null, `link should block: ${JSON.stringify(u)}`);
      assert.equal(sanitizeMarkdownUrl(u, true), null, `image should block: ${JSON.stringify(u)}`);
    }
    assert.equal(sanitizeMarkdownUrl('https://example.com/docs?a=1&amp;b=2'), 'https://example.com/docs?a=1&b=2');
    assert.equal(sanitizeMarkdownUrl('http://localhost:8080/health'), 'http://localhost:8080/health');
    assert.equal(sanitizeMarkdownUrl('mailto:team@example.com'), 'mailto:team@example.com');
    assert.equal(sanitizeMarkdownUrl('mailto:team@example.com', true), null);
    assert.equal(sanitizeMarkdownUrl('#overview'), '#overview');
    assert.equal(sanitizeMarkdownUrl('#overview', true), null);
    assert.equal(sanitizeMarkdownUrl('/assets/diagram.png', true), '/assets/diagram.png');
    assert.equal(sanitizeMarkdownUrl('./guide.md'), './guide.md');
    for (const ent of ['&constructor;', '&__proto__;', '&toString;', '&valueOf;', '&hasOwnProperty;']) {
      assert.equal(sanitizeMarkdownUrl(ent), ent, `entity ${ent} must not leak Object.prototype`);
    }
  });

  it('parseMarkdownBlocks handles GFM tables, task lists, nested unbalanced fences, embeds & streaming suppression', () => {
    assert.equal(parseMarkdownBlocks('Intro\n\n`', true).length, 1);
    assert.equal(parseMarkdownBlocks('Intro\n\n``', true).length, 1);
    assert.equal(parseMarkdownBlocks('Intro\n\n```ts', true).length, 1);
    assert.equal(parseMarkdownBlocks('Intro\n\n`', false).length, 2);

    const streamingFence = parseMarkdownBlocks('Intro\n\n```ts\nconst n = 1;', true);
    assert.equal(streamingFence.length, 2);
    assert.deepEqual(streamingFence[1], { kind: 'code', sig: 'C:ts\x001\x00const n = 1;', lang: 'ts', code: 'const n = 1;', open: true });

    // Unclosed embed fence is suppressed while streaming and emitted once closed or streaming ends.
    assert.equal(parseMarkdownBlocks('Intro\n\n```embed\nhttps://example.com/part', true).length, 1);
    assert.equal(parseMarkdownBlocks('Intro\n\n```embed\nhttps://example.com/full\n```', true).length, 2);
    assert.equal(parseMarkdownBlocks('Intro\n\n```embed\nhttps://example.com/full', false).length, 2);

    // Escaped trailing \| in GFM table cell is preserved as literal |, while \\| keeps literal \ and closes cell.
    const escTbl = parseMarkdownBlocks('| Col |\n| --- |\n| a \\|\n| b \\\\|', false);
    assert.equal(escTbl[0]?.kind, 'table');
    if (escTbl[0]?.kind === 'table') assert.deepEqual(escTbl[0].rows, [['a |'], ['b \\']]);

    const hugeFence = '`'.repeat(70_000);
    const hugeBlocks = parseMarkdownBlocks(`${hugeFence}txt\nok\n${hugeFence}`, false);
    assert.equal(hugeBlocks.length, 1);
    assert.equal(hugeBlocks[0]?.kind === 'code' && hugeBlocks[0].code, 'ok');

    const nested = parseMarkdownBlocks('````md\n```js\nalert(1)\n```\n````\n\n~~~py\nx = 1', false);
    assert.equal(nested.length, 2);
    assert.equal(nested[0]?.kind === 'code' && nested[0].code, '```js\nalert(1)\n```');
    assert.equal(nested[1]?.kind === 'code' && nested[1].code, 'x = 1');

    const gfm = parseMarkdownBlocks([
      '# Heading',
      '',
      '| Name | Count | Ratio |',
      '| :--- | :---: | ---: |',
      '| a\\|b | 12 | 99.5% |',
      '',
      '- [x] Done',
      '- [ ] Pending',
      '- Plain',
      '',
      '> Quoted',
      '',
      '```embed https://example.com/frame Preview frame',
      '```',
    ].join('\n'));
    assert.deepEqual(gfm.map((b) => b.kind), ['h', 'table', 'list', 'quote', 'embed']);
    const tbl = gfm[1] as Extract<(typeof gfm)[number], { kind: 'table' }>;
    assert.deepEqual(tbl.align, ['start', 'center', 'end']);
    assert.deepEqual(tbl.rows, [['a|b', '12', '99.5%']]);
    const list = gfm[2] as Extract<(typeof gfm)[number], { kind: 'list' }>;
    assert.deepEqual(list.items.map((x) => x.task), [true, false, null]);
  });

  it('parseMarkdownBlocks handles nested/loose/deep lists, alerts, code-span table pipes & streaming guards', () => {
    assert.deepEqual(parseMarkdownBlocks(''), []);
    assert.deepEqual(parseMarkdownBlocks('   \n\n  '), []);

    // Nested unordered, ordered, task ([x]/[ ]/[~]), bullet (•), and fenced code inside list items.
    const nestedList = parseMarkdownBlocks([
      '- Parent',
      '  - Child A',
      '    1. Grandchild 1',
      '    2. Grandchild 2',
      '  - [~] In progress',
      '  ```rs',
      '  fn run() {',
      '      let x = 1;',
      '  }',
      '  ```',
      '• Bullet sibling',
    ].join('\n'));
    assert.equal(nestedList.length, 1);
    const root = nestedList[0] as Extract<(typeof nestedList)[number], { kind: 'list' }>;
    assert.equal(root.kind, 'list');
    assert.equal(root.ordered, false);
    assert.equal(root.items.length, 2);
    assert.equal(root.items[0]?.text, 'Parent');
    assert.equal(root.items[1]?.text, 'Bullet sibling');
    const [subUl, subCode] = root.items[0]?.children ?? [];
    assert.equal(subUl?.kind, 'list');
    if (subUl?.kind === 'list') {
      assert.equal(subUl.items[0]?.text, 'Child A');
      assert.equal(subUl.items[0]?.children?.[0]?.kind, 'list');
      if (subUl.items[0]?.children?.[0]?.kind === 'list') {
        assert.equal(subUl.items[0].children[0].ordered, true);
        assert.deepEqual(subUl.items[0].children[0].items.map((x) => x.text), ['Grandchild 1', 'Grandchild 2']);
      }
      assert.equal(subUl.items[1]?.task, false);
      assert.equal(subUl.items[1]?.inProgress, true);
      assert.equal(subUl.items[1]?.text, 'In progress');
    }
    assert.equal(subCode?.kind, 'code');
    if (subCode?.kind === 'code') {
      assert.equal(subCode.lang, 'rs');
      assert.equal(subCode.code, 'fn run() {\n    let x = 1;\n}');
    }

    // Loose list separated by blank lines keeps single ordered list and start index.
    const loose = parseMarkdownBlocks('3. First\n\n   Continuation\n\n4. Second');
    assert.equal(loose.length, 1);
    if (loose[0]?.kind === 'list') {
      assert.equal(loose[0].ordered, true);
      assert.equal(loose[0].start, 3);
      assert.equal(loose[0].loose, true);
      assert.equal(loose[0].items.length, 2);
      assert.equal(loose[0].items[0]?.children?.[0]?.kind, 'p');
    }

    // Deeply nested lists are bounded without overflowing the stack.
    const deepSrc = Array.from({ length: 30 }, (_, d) => `${'  '.repeat(d)}- lvl ${d}`).join('\n');
    const deep = parseMarkdownBlocks(deepSrc);
    let maxDepth = 0;
    const walk = (bs: readonly (typeof deep)[number][], d: number): void => {
      if (d > maxDepth) maxDepth = d;
      for (const b of bs) if (b.kind === 'list') for (const it of b.items) if (it.children) walk(it.children, d + 1);
    };
    walk(deep, 1);
    assert.ok(maxDepth >= 10 && maxDepth <= 15, `expected bounded list depth, got ${maxDepth}`);

    // GFM blockquote alerts split cleanly from adjacent alerts and regular quotes.
    const alerts = parseMarkdownBlocks('> [!NOTE]\n> Heads up\n> [!WARNING] Careful\n\n> Plain quote');
    assert.deepEqual(alerts.map((b) => (b.kind === 'quote' ? [b.alert ?? null, b.inner] : null)), [
      ['note', 'Heads up'],
      ['warning', 'Careful'],
      [null, 'Plain quote'],
    ]);

    // Pipes inside inline code spans do not split GFM table cells; partial streaming rows pad safely.
    const tbl = parseMarkdownBlocks('| Expr | Note |\n| --- | --- |\n| `a | b` | `c \\| d` |\n| partial', true);
    assert.equal(tbl[0]?.kind, 'table');
    if (tbl[0]?.kind === 'table') {
      assert.deepEqual(tbl[0].rows, [['`a | b`', '`c | d`'], ['partial', '']]);
    }

    // Setext guard prevents `Intro:\n-` from flashing as <h2> during streaming; real setext still works.
    assert.equal(parseMarkdownBlocks('Intro:\n-', true)[0]?.kind, 'p');
    assert.equal(parseMarkdownBlocks('Intro:\n--', true)[0]?.kind, 'p');
    assert.equal(parseMarkdownBlocks('Title\n---', false)[0]?.kind, 'h');
    assert.equal(parseMarkdownBlocks('Title\n===', false)[0]?.kind, 'h');
    // Thematic break after list item does not get swallowed as a list item.
    assert.deepEqual(parseMarkdownBlocks('- item\n- - -').map((b) => b.kind), ['list', 'hr']);
  });

  it('appendMarkdownInline renders safe DOM, protects code spans, and handles emphasis/links/line breaks/partials', () => {
    interface MiniNode {
      tag?: string;
      text?: string;
      attrs: Record<string, string>;
      dataset: Record<string, string>;
      children: MiniNode[];
      textContent?: string;
      target?: string;
      rel?: string;
      title?: string;
      src?: string;
      alt?: string;
      appendChild(n: MiniNode): MiniNode;
      setAttribute(k: string, v: string): void;
    }
    const makeNode = (tag?: string, text?: string): MiniNode => {
      const node: MiniNode = {
        ...(tag !== undefined ? { tag } : {}),
        ...(text !== undefined ? { text } : {}),
        attrs: {},
        dataset: {},
        children: [],
        appendChild(ch) { node.children.push(ch); return ch; },
        setAttribute(k, v) { node.attrs[k] = v; },
      };
      return node;
    };
    const fakeDoc = {
      createElement: (tag: string) => makeNode(tag),
      createTextNode: (t: string) => makeNode(undefined, t),
    } as unknown as Document;
    const ser = (n: MiniNode): string => {
      if (!n.tag) return (n.text ?? '').replaceAll('&', '&amp;').replaceAll('<', '&lt;').replaceAll('>', '&gt;');
      const attrs = [
        ...Object.entries(n.attrs).map(([k, v]) => `${k}="${v}"`),
        ...(n.src !== undefined ? [`src="${n.src}"`] : []),
        ...(n.alt !== undefined ? [`alt="${n.alt}"`] : []),
        ...(n.target ? [`target="${n.target}"`] : []),
        ...(n.rel ? [`rel="${n.rel}"`] : []),
        ...(n.title ? [`title="${n.title}"`] : []),
        ...Object.entries(n.dataset).map(([k, v]) => `data-${k}="${v}"`),
      ];
      const open = attrs.length ? `<${n.tag} ${attrs.join(' ')}>` : `<${n.tag}>`;
      if (n.tag === 'br' || n.tag === 'img') return open;
      const inner = n.textContent !== undefined
        ? n.textContent.replaceAll('&', '&amp;').replaceAll('<', '&lt;').replaceAll('>', '&gt;')
        : n.children.map(ser).join('');
      return `${open}${inner}</${n.tag}>`;
    };
    const render = (src: string, allowBr = false): string => {
      const root = makeNode('div');
      appendMarkdownInline(fakeDoc, root as unknown as Node, src, allowBr);
      return root.children.map(ser).join('');
    };

    // XSS payloads & generics stay literal text nodes; unsafe hrefs/images are blocked; zero style attrs.
    assert.equal(render('<script>alert(1)</script> <img onerror=alert(1)> Vec<String>'),
      '&lt;script&gt;alert(1)&lt;/script&gt; &lt;img onerror=alert(1)&gt; Vec&lt;String&gt;');
    assert.equal(render('[js](javascript:alert(1)) [d](data:text/html,x) [v](vbscript:1) ![i](data:image/svg+xml,x)'),
      '<span data-blockedLink="">js</span> <span data-blockedLink="">d</span> <span data-blockedLink="">v</span> <span data-blockedMedia="">i</span>');
    assert.equal(render('[ext](https://example.com/a_(b) "Tip") [rel](./doc.md) [m](mailto:a@b.c)'),
      '<a href="https://example.com/a_(b)" target="_blank" rel="noopener noreferrer" title="Tip">ext</a> <a href="./doc.md">rel</a> <a href="mailto:a@b.c" rel="noopener noreferrer">m</a>');

    // Exact-run backticks protect HTML, markdown, links, and @mentions; emphasis skips code spans & URLs.
    assert.equal(render('`` `code` `` and `a `` b` and `*x* @lead https://example.com <b>`'),
      '<code>`code`</code> and <code>a `` b</code> and <code>*x* @lead https://example.com &lt;b&gt;</code>');
    assert.equal(render('*a `b*c` d* and *unclosed `x*` and ~~s `t~~u` v~~'),
      '<em>a <code>b*c</code> d</em> and *unclosed <code>x*</code> and <del>s <code>t~~u</code> v</del>');
    assert.equal(render('***both*** **b *i*** ***b** i* foo_bar_baz _em_'),
      '<strong><em>both</em></strong> <strong>b <em>i</em></strong> <em><strong>b</strong> i</em> foo_bar_baz <em>em</em>');
    assert.equal(render('See (https://example.com/a_b_(c)). and _https://example.com/x_y_'),
      'See (<a href="https://example.com/a_b_(c)" target="_blank" rel="noopener noreferrer">https://example.com/a_b_(c)</a>). and <em><a href="https://example.com/x_y" target="_blank" rel="noopener noreferrer">https://example.com/x_y</a></em>');

    // Single-newline breaks, table-cell-only <br>, and unclosed mid-stream tokens degrade cleanly.
    assert.equal(render('line 1  \nline 2\nline 3'), 'line 1<br>line 2<br>line 3');
    assert.equal(render('a<br/>b', false), 'a&lt;br/&gt;b');
    assert.equal(render('a<br/>b', true), 'a<br>b');
    assert.equal(render('trail * and ** and _ and ` and ~~ and [open](https://ex'),
      'trail * and ** and _ and ` and ~~ and [open](<a href="https://ex" target="_blank" rel="noopener noreferrer">https://ex</a>');
  });

  it('code_block parses highlight ranges and tokenizes all 10 languages losslessly', () => {
    assert.equal(VIRTUALIZE_THRESHOLD, 500);
    assert.equal(COPY_FEEDBACK_MS, 1500);
    assert.equal(CONFIRM_GUARD_MS, 350);
    assert.deepEqual([...parseHighlightLines('2, 5-7, 7, 0, 9-4, bad, 12')].sort((a, b) => a - b), [2, 5, 6, 7, 12]);
    assert.deepEqual([...parseHighlightLines([1, 3, -2, 1.5])], [1, 3]);
    assert.equal(normalizeLanguage('TypeScript'), 'ts');
    assert.equal(normalizeLanguage('rs'), 'rust');
    assert.equal(normalizeLanguage('py'), 'python');
    assert.equal(normalizeLanguage('sh'), 'bash');
    assert.equal(normalizeLanguage('unknown-lang'), '');
    for (const protoKey of ['constructor', '__proto__', 'toString', 'valueOf', 'hasOwnProperty']) {
      assert.equal(normalizeLanguage(protoKey), '', `prototype key ${protoKey} must not match`);
      assert.deepEqual(tokenizeLine('const x = 1;', protoKey), [{ kind: 'plain', text: 'const x = 1;' }]);
    }
    for (const htmlSample of [
      '<!DOCTYPE html>', '<!doctype html PUBLIC "-//W3C//DTD HTML 4.01//EN">',
      '<![CDATA[x & <y>]]>', '<![CDATA[unterminated', '<?xml version="1.0"?>', '<!> </> <1> <div a="1">ok</div>',
    ]) {
      assert.equal(tokenizeLine(htmlSample, 'html').map((t) => t.text).join(''), htmlSample);
    }
    assert.equal(tokenizeLine('<!DOCTYPE html>', 'html')[0]?.kind, 'kw');
    assert.equal(tokenizeLine('<![CDATA[x]]>', 'xml')[0]?.kind, 'meta');

    const samples: readonly [string, string, readonly string[]][] = [
      ['ts', 'export interface Box { readonly size: number; } // ok', ['kw', 'type', 'cmt']],
      ['js', 'const total = compute(42, "ok");', ['kw', 'fn', 'num', 'str']],
      ['rust', '#[derive(Clone)] pub fn run(x: Vec<u8>) { println!("hi"); }', ['meta', 'kw', 'fn', 'type', 'str']],
      ['python', '@cache\ndef load(path: Path) -> bool: return True # note', ['meta', 'kw', 'fn', 'type', 'cmt']],
      ['json', '{"count": 12, "ok": true, "label": "hi"}', ['attr', 'num', 'kw', 'str']],
      ['toml', '[package]\nname = "demo" # v1', ['type', 'attr', 'str', 'cmt']],
      ['bash', 'export MODE="fast"; if [ -n $HOME ]; then echo 1; fi # ok', ['kw', 'str', 'meta', 'num', 'cmt']],
      ['html', '<!-- hdr --><div data-id="a">Hello</div>', ['cmt', 'kw', 'attr', 'str']],
      ['css', '@layer components { .x { --gap: 8px; display: flex; } }', ['kw', 'attr', 'num']],
      ['diff', '@@ -1,2 +1,2 @@\n-old\n+new\n ctx', ['meta', 'del', 'add', 'plain']],
    ];
    for (const [lang, snippet, expected] of samples) {
      const seen = new Set<string>();
      for (const line of snippet.split('\n')) {
        const toks = tokenizeLine(line, lang);
        assert.equal(toks.map((t) => t.text).join(''), line, `${lang} must reconstruct line byte-for-byte`);
        for (const t of toks) seen.add(t.kind);
      }
      for (const kind of expected) assert.ok(seen.has(kind), `${lang} missing token kind ${kind} (got ${[...seen].join(',')})`);
    }
    const huge = 'x'.repeat(2500);
    assert.deepEqual(tokenizeLine(huge, 'ts'), [{ kind: 'plain', text: huge }]);
  });

  it('icon, avatar, kbd, and error_boundary helpers handle edge cases deterministically', () => {
    const required = [
      'arrow-left', 'arrow-right', 'arrow-up', 'arrow-down', 'message-circle', 'message-square-warning',
      'settings', 'alert-triangle', 'gauge', 'bot', 'cat', 'search', 'plus', 'x', 'check', 'copy',
      'chevron-left', 'chevron-right', 'chevron-up', 'chevron-down', 'more-horizontal', 'external-link',
      'info', 'alert-circle', 'refresh-cw', 'eye', 'eye-off', 'sun', 'moon', 'terminal', 'file', 'folder',
      'trash', 'edit', 'send', 'slash', 'check-square', 'camera', 'video', 'image', 'menu', 'hourglass', 'at-sign', 'mail',
      'play', 'pause', 'shield-alert',
    ] as const;
    for (const name of required) {
      assert.equal(hasIcon(name), true, `missing required icon: ${name}`);
      assert.ok(ICON_GLYPHS[name].length >= 1 && ICON_GLYPHS[name].every((d) => /^[Mm]/.test(d)), `invalid path in ${name}`);
    }
    assert.ok(listIcons().length >= required.length);
    for (const ell of ['more-horizontal', 'more-vertical'] as const) {
      assert.equal(ICON_GLYPHS[ell].length, 3);
      assert.ok(ICON_GLYPHS[ell].every((d) => /a\.75\.75 .*Z$/.test(d) && !d.includes('h.01')), `${ell} must use crisp closed r=0.75 circle dots`);
    }
    for (const dir of ['arrow-left', 'arrow-right', 'chevron-left', 'chevron-right']) assert.ok(RTL_FLIP_ICONS.has(dir));
    for (const sym of ['settings', 'message-circle', 'message-square-warning', 'cat', 'bot', 'gauge', 'alert-triangle', 'check-square', 'menu', 'hourglass', 'at-sign', 'mail', 'play', 'pause', 'shield-alert']) {
      assert.equal(RTL_FLIP_ICONS.has(sym), false, `${sym} must stay upright in RTL`);
    }

    const avatarCases: readonly [string, string][] = [
      ['Ada Lovelace', 'AL'], ['Grace Brewster Hopper', 'GH'], ['Ada', 'AD'], ['x', 'X'],
      ['田中', '田'], ['田中 太郎', '田太'], ['김민수', '김'], ['👩‍💻', '👩‍💻'], ['👩‍💻 🚀', '👩‍💻'],
      ['Élodie Ångström', 'ÉÅ'], ['', '–'], ['   ', '–'],
    ];
    for (const [input, want] of avatarCases) {
      const got = computeInitials(input);
      assert.equal(got, want, `computeInitials(${JSON.stringify(input)})`);
      assert.equal(got.includes('undefined'), false);
      assert.equal(/[\uD800-\uDFFF]/.test(got.replace(/[\uD800-\uDBFF][\uDC00-\uDFFF]/g, '')), false, 'no lone surrogate');
    }
    assert.equal(avatarPaletteIndex('Ada Lovelace'), avatarPaletteIndex('  ada lovelace '));
    for (const s of ['', 'Ada', 'Grace', '田中', 'Zoe', 'Linus']) {
      const p = avatarPaletteIndex(s);
      assert.ok(Number.isInteger(p) && p >= 0 && p < 6);
    }

    assert.deepEqual(formatKbdSequence('Mod+Shift+P', 'mac'), ['⌘⇧P']);
    assert.deepEqual(formatKbdSequence('Mod+Shift+P', 'other'), ['Ctrl+Shift+P']);
    assert.deepEqual(formatKbdSequence('g i', 'other'), ['g', 'i']);
    assert.deepEqual(formatKbdSequence('   ', 'mac'), []);

    const fe = formatBoundaryError(new TypeError('Bad value'));
    assert.equal(fe.message, 'Bad value');
    assert.match(fe.detail, /TypeError: Bad value/);
    assert.equal(formatBoundaryError(null).message, 'Unexpected error');
    assert.equal(formatBoundaryError('boom').message, 'boom');
  });

  it('ImpConfirmGate variant="inline" never mounts or opens an inner <imp-dialog> across pre-upgrade and variant transitions', () => {
    const cgSrc = readFileSync(resolve(UI_DIR, 'components/confirm_gate.ts'), 'utf8');
    // Structural guard: inline mode must not eagerly construct <imp-dialog> inside _buildDom.
    const buildDomBody = cgSrc.slice(cgSrc.indexOf('private _buildDom('), cgSrc.indexOf('private _clearGuard('));
    assert.equal(
      /createElement\(\s*['"]imp-dialog['"]\s*\)/.test(buildDomBody),
      false,
      'confirm_gate._buildDom must lazily create <imp-dialog> for modal variant only',
    );
  });

  it('ImpConfirmGate escapes rendered display text via shared format helper, keeps raw getters/matchSatisfied, and scopes pre-wrap CSS', async () => {
    const cgSrc = readFileSync(resolve(UI_DIR, 'components/confirm_gate.ts'), 'utf8');
    assert.match(cgSrc, /import\s*\{[^}]*\bescapeApprovalText\b[^}]*\}\s*from\s*['"]\.\.\/core\/format['"]/);
    assert.equal(/\\u\{e0000\}|\\u202e/i.test(cgSrc), false, 'confirm_gate.ts must reuse escapeApprovalText');

    const cgCss = stripComments(readFileSync(resolve(UI_DIR, 'components/confirm_gate.css'), 'utf8'));
    const scopeIdx = cgCss.indexOf('@scope (imp-confirm-gate)');
    assert.ok(scopeIdx >= 0);
    const scopedCss = cgCss.slice(scopeIdx);
    const preWrapRule = /([^{}]+)\{[^}]*white-space\s*:\s*pre-wrap\s*;[^}]*overflow-wrap\s*:\s*anywhere\s*;[^}]*\}/.exec(scopedCss);
    assert.ok(preWrapRule, 'confirm_gate.css must declare a scoped pre-wrap + overflow-wrap: anywhere rule');
    for (const sel of ['.imp-dialog-title', '.imp-dialog-desc', '.imp-cg-inline-title', '.imp-cg-inline-desc', '.imp-cg-details > dd', '.imp-cg-label']) {
      assert.equal(preWrapRule[1]!.includes(sel), true, `pre-wrap rule missing ${sel}`);
    }
    const dlgCss = stripComments(readFileSync(resolve(UI_DIR, 'components/dialog.css'), 'utf8'));
    assert.equal(/white-space\s*:\s*pre-wrap/.test(dlgCss), false, 'dialog.css must remain untouched');

    const doc = makeStubDoc();
    const gate = new ImpConfirmGate();
    const root = gate as unknown as StubElement;
    root.tagName = 'IMP-CONFIRM-GATE';
    root.ownerDocument = doc;
    const rawTitle = 'Run\u202E  cmd\x07';
    const rawDesc = 'a   b\n\t\r\x00\x7f\x9f\u00AD\u061C\u200B\u2028\u2066\uFEFF\u{E0001} \\n';
    const wantTitle = 'Run\\u{202E}  cmd\\u{7}';
    const wantDesc = 'a   b\\n\\t\\r\\u{0}\\u{7F}\\u{9F}\\u{AD}\\u{61C}\\u{200B}\\u{2028}\\u{2066}\\u{FEFF}\\u{E0001} \\n';
    const rawMatch = 'del\u200B  \u202Eok';
    const wantMatch = 'del\\u{200B}  \\u{202E}ok';
    try {
      gate.title = rawTitle;
      gate.description = rawDesc;
      gate.requireMatch = rawMatch;
      gate.confirmLabel = 'Go\u202E';
      gate.cancelLabel = 'No\u200B';
      gate.connectedCallback();

      // Raw getters stay unmutated while modal and inline DOM sinks are escaped.
      assert.equal(gate.title, rawTitle);
      assert.equal(gate.description, rawDesc);
      assert.equal(gate.requireMatch, rawMatch);
      assert.equal(gate.confirmLabel, 'Go\u202E');
      assert.equal(gate.cancelLabel, 'No\u200B');

      const dlg = root.find((n) => n.tagName === 'IMP-DIALOG') as (StubElement & { title?: string; description?: string }) | undefined;
      assert.ok(dlg);
      assert.equal(dlg.title, wantTitle);
      assert.equal(dlg.description, wantDesc);
      assert.equal(root.find((n) => n.className === 'imp-cg-inline-title')?.textContent, wantTitle);
      assert.equal(root.find((n) => n.className === 'imp-cg-inline-desc')?.textContent, wantDesc);
      assert.equal(root.find((n) => n.className === 'imp-cg-label')?.textContent, `Type "${wantMatch}" to confirm`);
      assert.equal(root.find((n) => n.dataset['part'] === 'confirm')?.textContent, 'Go\\u{202E}');
      assert.equal(root.find((n) => n.dataset['part'] === 'cancel')?.textContent, 'No\\u{200B}');

      // Exact matchSatisfied compares against raw requireMatch, not escaped label text.
      const inp = root.find((n) => n.dataset['part'] === 'match-input')!;
      inp.value = wantMatch;
      assert.equal(gate.matchSatisfied, false);
      inp.value = rawMatch;
      assert.equal(gate.matchSatisfied, true);

      // Intent provenance badge and every dt/dd pair are escaped while getters stay raw.
      gate.intent = {
        commandId: 'tool.run\u202E',
        title: 'Intent\tTitle',
        summary: 'Intent\n  Summary\u{E0001}',
        target: 'dst\r\u00AD1',
        actionLabel: 'Allow\u202E',
        tone: 'danger',
        capabilities: ['plugin.action:x\u200B'],
        details: [{ key: 'k\u061C', value: 'v\u2069   w' }],
        caller: { source: 'webmcp', actorLabel: 'Caller\u202E\x07', paneId: null, tainted: false },
      };
      assert.equal(gate.title, 'Intent\tTitle');
      assert.equal(gate.description, 'Intent\n  Summary\u{E0001}');
      assert.equal(gate.confirmLabel, 'Allow\u202E');
      assert.equal(dlg.title, 'Intent\\tTitle');
      assert.equal(dlg.description, 'Intent\\n  Summary\\u{E0001}');
      assert.equal(root.find((n) => n.dataset['part'] === 'confirm')?.textContent, 'Allow\\u{202E}');
      const meta = root.find((n) => n.dataset['part'] === 'meta')!;
      assert.equal(meta.children[1]?.textContent, 'Caller\\u{202E}\\u{7} (webmcp)');
      const dl = root.find((n) => n.dataset['part'] === 'details')!;
      assert.deepEqual(dl.children.map((c) => `${c.tagName}:${c.textContent}`), [
        'DT:Command', 'DD:tool.run\\u{202E}',
        'DT:Target', 'DD:dst\\r\\u{AD}1',
        'DT:k\\u{61C}', 'DD:v\\u{2069}   w',
        'DT:Capabilities', 'DD:plugin.action:x\\u{200B}',
      ]);

      // Error text from rejected onConfirm (Error and non-Error) is escaped; untrusted Enter is ignored by default.
      gate.intent = null;
      gate.variant = 'inline';
      gate.requireMatch = '';
      gate.open = true;
      let calls = 0;
      gate.onConfirm = async () => {
        calls++;
        if (calls === 1) throw new Error('fail\u202E\n\t\x07');
        throw 'raw\r\u{E0001}';
      };
      const pressEnter = (): void => {
        inp.dispatchEvent({
          type: 'keydown', key: 'Enter', repeat: false, isComposing: false, keyCode: 13, isTrusted: false,
          preventDefault() {}, stopPropagation() {},
        } as unknown as Event);
      };
      pressEnter();
      await Promise.resolve();
      assert.equal(calls, 0, 'untrusted Enter must be rejected when requireTrusted is true');

      gate.requireTrusted = false;
      const errEl = root.find((n) => n.className === 'imp-cg-error')!;
      pressEnter();
      await new Promise((r) => setTimeout(r, 0));
      assert.equal(errEl.hidden, false);
      assert.equal(errEl.textContent, 'fail\\u{202E}\\n\\t\\u{7}');
      pressEnter();
      await new Promise((r) => setTimeout(r, 0));
      assert.equal(errEl.textContent, 'raw\\r\\u{E0001}');
    } finally {
      gate.disconnectedCallback();
    }
  });
});
