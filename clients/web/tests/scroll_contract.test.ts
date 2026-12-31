/**
 * Static & pure-Node scrollability contract suite (enforced by `tools/verify/doctor.sh`
 * and discovered by `tools/verify/test.sh`).
 *
 * Prevents the recurring structural scroll bugs across `ui/` and `plugins/<name>/ui/`:
 *  1. Plugin stylesheets sitting in `@layer components` instead of `@layer widgets`
 *     (losing equal-specificity overrides to `@scope (imp-*)` proximity 0).
 *  2. Scrollable rules pairing `min-block-size: 100%` / `min-height: 100%` with
 *     `max-block-size` / `max-height` (CSS `min-*` beats `max-*` and defeats the cap).
 *  3. Scrollers pairing `overflow-*: clip` with `overflow-*: auto|scroll` on the
 *     cross axis (or in shorthand) instead of `hidden` (zero legacy exceptions).
 *  4. Horizontal-only scrollers and nested inline sub-scrollers trapping vertical
 *     scroll chaining via `overscroll-behavior(-y): contain` (or `touch-action: pan-x`
 *     on plugin horizontal scrollers) instead of `overscroll-behavior-x: contain;
 *     overscroll-behavior-y: auto`.
 *  5. `<imp-sheet>` sub-max detent scrollport reservation (`--_sheet-rest`, decoupled
 *     from `--_sheet-y`), non-intercepting `.imp-sheet-pill`, and `<imp-sheet>` /
 *     `<imp-drawer>` scoping `flex-shrink: 0` strictly to chrome/header/actions/footer.
 *  6. `attachDrag` ignoring bubbling child `lostpointercapture` while cancelling on
 *     self, keeping `touch-action: pan-y` on horizontal `role: 'sheet'` drags (and
 *     `.imp-drawer-edge`), and skipping downward vertical `touchmove` on `axis: 'x'`.
 *  7. `createStableScrollBody` no-op skip, revision-token swap, insert-before-remove
 *     `scrollTop` preservation, key/reset scroll-to-top, and passive mid-touch deferral.
 *  8. Plugin sticky-section adoption & CSS hygiene: every `plugins/<name>/ui/*.ts`
 *     creating `<imp-section>` or marking `data-imp-sticky-section` wires `sticky` /
 *     `attachStickySections` (unless explicitly opted out with `sticky="false"` or
 *     compact non-scrolling mount), and plugin CSS sticky section headers keep opaque
 *     surface backing without wiping stuck dividers via `border: 0`.
 */

import assert from 'node:assert/strict';
import { existsSync, readdirSync, readFileSync, statSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, join, relative, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const ROOT_OVERRIDE = process.env['IMP_SCROLL_CONTRACT_ROOT']?.trim();
const REPO_DIR = ROOT_OVERRIDE ? resolve(ROOT_OVERRIDE) : resolve(TEST_DIR, '..', '..', '..');
const UI_DIR = join(REPO_DIR, 'clients', 'web');
const PLUGINS_DIR = join(REPO_DIR, 'packages');
const SKIP_DIRS = new Set(['dist', 'tests', '__tests__', 'gallery', 'node_modules', 'target']);

// Nested inline/capped sub-scrollers mounted inside a scrolling ancestor; they must
// chain vertical overscroll (`-x: contain; -y: auto`) so non-overflowing boxes never
// swallow wheel/touch scroll in Chromium while still satisfying INV-SCROLL-01.
const NESTED_VERTICAL_CHAIN_SCROLLERS: ReadonlyArray<readonly [string, string]> = [
  ['clients/web/components/row.css', ":scope[data-disclosure] [data-part='disclosure-prose']"],
  ['clients/web/components/textarea.css', "[data-part='control']"],
  ['agent/ui/agents.css', '.ag-preview'],
  ['agent/ui/agents.css', '.ag-tape'],
  ['packages/diff/ui/diff.css', '.df-sym-list'],
  ['packages/diff/ui/diff.css', '.df-fix-code'],
  ['packages/flywheel/ui/flywheel.css', '.fw-drawer-prose'],
  ['packages/tasks/ui/tasks.css', '.imp-tasks-blocker-pre'],
  ['packages/views/ui/views.css', '.vw-code'],
  ['packages/workbench/ui/settings.css', '.imp-wb-pair-uri'],
  ['packages/workbench/ui/shell.css', '.imp-wb-approval-cmd'],
  ['packages/workbench/ui/shell.css', '.imp-wb-construct-tabs'],
  ['packages/workbench/ui/topbar.css', '.imp-wb-sync-list'],
];

function entryKind(dir: string, ent: { name: string; isDirectory(): boolean; isFile(): boolean; isSymbolicLink(): boolean }): 'dir' | 'file' | 'other' {
  if (ent.isDirectory()) return 'dir';
  if (ent.isFile()) return 'file';
  if (!ent.isSymbolicLink()) return 'other';
  try {
    const st = statSync(join(dir, ent.name));
    return st.isDirectory() ? 'dir' : st.isFile() ? 'file' : 'other';
  } catch {
    return 'other';
  }
}

function walkExt(dir: string, ext: string): string[] {
  if (!existsSync(dir)) return [];
  const out: string[] = [];
  const visit = (cur: string): void => {
    for (const ent of readdirSync(cur, { withFileTypes: true })) {
      const kind = entryKind(cur, ent);
      if (kind === 'dir') {
        if (!SKIP_DIRS.has(ent.name)) visit(join(cur, ent.name));
      } else if (kind === 'file' && ent.name.endsWith(ext)) {
        out.push(join(cur, ent.name));
      }
    }
  };
  visit(dir);
  return out.sort();
}

function walkCss(dir: string): string[] {
  return walkExt(dir, '.css');
}

function stripTsComments(src: string): string {
  return src.replace(/\/\*[\s\S]*?\*\/|(?<![:\\])\/\/[^\n]*/g, '');
}

const TS_CREATES_SECTION_RE = /(?:createElement|mkEl|makeEl|\bel)\s*(?:<[^>]*>)?\s*\([^)]*['"]imp-section['"]|<imp-section\b/;
const TS_MARKS_STICKY_SECTION_RE = /['"]data-imp-sticky-section['"]|\bimpStickySection\b/;
const TS_WIRES_SECTION_STICKY_RE =
  /\.sticky\s*=\s*true\b|setAttribute\s*\(\s*['"]sticky['"]\s*,\s*['"](?:|true|1)['"]\s*\)|toggleAttribute\s*\(\s*['"]sticky['"]|enableConstructStickySections\s*\(|<imp-section\b[^>]*\bsticky(?:\s*=\s*['"](?:|true|1)['"])?(?=[\s>])/;
const TS_EXPLICIT_STICKY_EXEMPT_RE =
  /\.sticky\s*=\s*false\b|setAttribute\s*\(\s*['"]sticky['"]\s*,\s*['"]false['"]\s*\)|<imp-section\b[^>]*\bsticky\s*=\s*['"]false['"]|\bdata-imp-sticky-exempt\b/;
const TS_ATTACH_STICKY_RE = /\battachStickySections\s*\(/;

function auditPluginStickySectionsTs(
  entries: ReadonlyArray<{ readonly plugin: string; readonly file: string; readonly src: string }>,
): string[] {
  const cleaned = entries.map((e) => ({ ...e, code: stripTsComments(e.src) }));
  const pluginsWithAttach = new Set<string>();
  for (const e of cleaned) {
    if (TS_ATTACH_STICKY_RE.test(e.code)) pluginsWithAttach.add(e.plugin);
  }
  const violations: string[] = [];
  for (const e of cleaned) {
    const createsSec = TS_CREATES_SECTION_RE.test(e.code);
    const marksSticky = TS_MARKS_STICKY_SECTION_RE.test(e.code);
    if (!createsSec && !marksSticky) continue;
    if (createsSec && !TS_WIRES_SECTION_STICKY_RE.test(e.code) && !TS_EXPLICIT_STICKY_EXEMPT_RE.test(e.code)) {
      violations.push(`${e.file}: creates <imp-section> without sticky opt-in or explicit sticky="false" opt-out`);
    }
    const needsAttach = marksSticky || (createsSec && !TS_EXPLICIT_STICKY_EXEMPT_RE.test(e.code));
    if (needsAttach && !pluginsWithAttach.has(e.plugin)) {
      violations.push(`${e.file}: plugin "${e.plugin}" uses sticky sections without calling attachStickySections()`);
    }
  }
  return violations;
}

const CSS_STICKY_POS_RE = /(?:^|[;\s])position\s*:\s*sticky\b/;
const CSS_STICKY_TOP_RE = /(?:^|[;\s])(?:inset-block-start|top)\s*:/;
const CSS_STICKY_BOTTOM_RE = /(?:^|[;\s])(?:inset-block-end|bottom)\s*:/;
const CSS_STICKY_HEAD_SEL_RE = /imp-section-sticky-head|data-imp-sticky-head|\[sticky\]\[open\]\s*>\s*\[data-part=['"]header['"]\]/;
const CSS_NON_STUCK_STATE_SEL_RE = /\[data-imp-sticky-(?:collapsed|folded)=['"]true['"]\]|:focus-visible\b|::(?:before|after)\b/;
const CSS_STICKY_HEAD_CHILD_SEL_RE = /(?:imp-section-sticky-head|data-imp-sticky-head)[^\s,{]*\s+(?:>\s*)?\S/;
const CSS_BG_PROP_RE = /(?:^|[;\s])background(?:-color)?\s*:\s*([^;]+)/;
const CSS_TRANSPARENT_BG_RE = /^(?:transparent|none|rgba\(\s*[^,]+,\s*[^,]+,\s*[^,]+,\s*0(?:\.0+)?\s*\))\b/i;
const CSS_WIPES_DIVIDER_RE = /(?:^|[;\s])border(?:-block-end|-bottom)?\s*:\s*(?:0(?:px|rem|em)?|none)\b/;

function auditPluginStickySectionCss(
  entries: ReadonlyArray<{ readonly file: string; readonly css: string }>,
): string[] {
  const violations: string[] = [];
  for (const e of entries) {
    const rules = leafRules(stripCssComments(e.css));
    for (const rule of rules) {
      const key = `${e.file}::${rule.selector}`;
      const isStickyPos = CSS_STICKY_POS_RE.test(rule.body);
      const isStickyBottomOnly = isStickyPos && CSS_STICKY_BOTTOM_RE.test(rule.body) && !CSS_STICKY_TOP_RE.test(rule.body);
      const isSectionHeadSel = CSS_STICKY_HEAD_SEL_RE.test(rule.selector);
      const isSectionHeadChild = CSS_STICKY_HEAD_CHILD_SEL_RE.test(rule.selector);
      const isNonStuckState = CSS_NON_STUCK_STATE_SEL_RE.test(rule.selector);

      if (isStickyBottomOnly) continue;

      if ((isStickyPos || (isSectionHeadSel && !isSectionHeadChild)) && !isNonStuckState) {
        if (CSS_WIPES_DIVIDER_RE.test(rule.body)) {
          violations.push(`${key}: sticky section header must not wipe stuck divider with border: 0/none`);
        }
      }

      if (
        isSectionHeadChild
        && !isNonStuckState
        && /(?:^|[;\s])flex\s*:\s*1\s+1\s+auto\b/.test(rule.body)
        && /(?:^|[;\s])inline-size\s*:\s*100%(?=[;\s]|$)/.test(rule.body)
      ) {
        violations.push(`${key}: flex child inside sticky section header must use flex: 1 1 0% instead of flex: 1 1 auto + inline-size: 100%`);
      }

      const bgMatch = CSS_BG_PROP_RE.exec(rule.body);
      if (isSectionHeadSel && !isSectionHeadChild && !isNonStuckState && bgMatch && CSS_TRANSPARENT_BG_RE.test(bgMatch[1]!.trim())) {
        violations.push(`${key}: sticky section header must keep opaque surface backing`);
      }

      if (isStickyPos && !isSectionHeadSel) {
        const bgVal = bgMatch?.[1]?.trim() ?? '';
        if (!bgVal || CSS_TRANSPARENT_BG_RE.test(bgVal)) {
          violations.push(`${key}: plugin sticky header must declare an opaque background surface token`);
        }
      }
    }
  }
  return violations;
}

function stripCssComments(src: string): string {
  return src.replace(/\/\*[\s\S]*?\*\//g, '');
}

function topLevelHeaders(css: string): string[] {
  const hdrs: string[] = [];
  let i = 0;
  while (i < css.length) {
    const ob = css.indexOf('{', i);
    if (ob < 0) break;
    hdrs.push(css.slice(i, ob).trim().replace(/\s+/g, ' '));
    let depth = 1;
    let cur = ob + 1;
    while (cur < css.length && depth > 0) {
      if (css[cur] === '{') depth++;
      else if (css[cur] === '}') depth--;
      cur++;
    }
    i = cur;
  }
  return hdrs;
}

function leafRules(css: string): Array<{ selector: string; body: string }> {
  const safe = css.replace(/"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'/g, (m) => m.replace(/[{};]/g, ' '));
  const stack: string[] = [];
  const decls: string[][] = [];
  const out: Array<{ selector: string; body: string }> = [];
  let pos = 0;
  for (const m of safe.matchAll(/[{}]/g)) {
    const idx = m.index ?? 0;
    const chunk = safe.slice(pos, idx);
    if (m[0] === '{') {
      const semi = chunk.lastIndexOf(';');
      let hdr = chunk;
      if (semi !== -1 && decls.length > 0) {
        decls[decls.length - 1]!.push(chunk.slice(0, semi + 1));
        hdr = chunk.slice(semi + 1);
      }
      stack.push(hdr.trim().replace(/\s+/g, ' '));
      decls.push([]);
    } else if (decls.length > 0) {
      decls[decls.length - 1]!.push(chunk);
      const body = decls.pop()!.join(' ').trim();
      const selector = stack.pop()!;
      if (selector && !selector.startsWith('@') && body.includes(':')) {
        out.push({ selector, body });
      }
    }
    pos = idx + 1;
  }
  return out;
}

function rel(abs: string): string {
  return relative(REPO_DIR, abs).split('\\').join('/');
}

class FakeTarget {
  private readonly _ls = new Map<string, Set<(ev: Record<string, unknown>) => void>>();
  addEventListener(type: string, fn: (ev: Record<string, unknown>) => void, opts?: { signal?: AbortSignal; once?: boolean }): void {
    if (opts?.signal?.aborted) return;
    let set = this._ls.get(type);
    if (!set) { set = new Set(); this._ls.set(type, set); }
    const wrap = opts?.once ? (ev: Record<string, unknown>) => { set?.delete(wrap); fn(ev); } : fn;
    set.add(wrap);
    opts?.signal?.addEventListener('abort', () => set?.delete(wrap), { once: true });
  }
  removeEventListener(type: string, fn: (ev: Record<string, unknown>) => void): void {
    this._ls.get(type)?.delete(fn);
  }
  listenerCount(): number {
    let n = 0;
    for (const s of this._ls.values()) n += s.size;
    return n;
  }
  emit(type: string, ev: Record<string, unknown> = {}): void {
    const payload = { target: this, ...ev };
    for (const fn of [...(this._ls.get(type) ?? [])]) fn(payload);
  }
}

class FakeDomNode extends FakeTarget {
  readonly nodeType: number;
  readonly tagName: string;
  nodeValue: string | null = null;
  parentNode: FakeDomNode | null = null;
  ownerDocument: FakeDomDoc | null = null;
  readonly childNodes: FakeDomNode[] = [];
  readonly attributes: Array<{ name: string; value: string }> = [];
  readonly style: Record<string, string> = { touchAction: '', overscrollBehavior: '' };
  scrollTop = 0;
  scrollHeight = 0;
  clientHeight = 0;
  minChildrenDuringMutation = Infinity;
  clampOnEmpty = false;
  value?: string;
  checked?: boolean;
  options?: unknown[];
  querySelector: (sel: string) => FakeDomNode | null = (sel) => {
    const m = /^\[data-id="([^"]+)"\]$/.exec(sel);
    if (!m) return null;
    const find = (n: FakeDomNode): FakeDomNode | null => {
      for (const c of n.childNodes) {
        if (c.attributes.some((a) => a.name === 'data-id' && a.value === m[1])) return c;
        const hit = find(c);
        if (hit) return hit;
      }
      return null;
    };
    return find(this);
  };
  querySelectorAll: (sel: string) => FakeDomNode[] = (sel) => {
    const hit = this.querySelector(sel);
    return hit ? [hit] : [];
  };

  constructor(nodeType: number, tagName: string, doc: FakeDomDoc | null) {
    super();
    this.nodeType = nodeType;
    this.tagName = tagName.toUpperCase();
    this.ownerDocument = doc;
  }

  get firstChild(): FakeDomNode | null {
    return this.childNodes[0] ?? null;
  }

  setAttribute(name: string, value: string): void {
    const hit = this.attributes.find((a) => a.name === name);
    if (hit) hit.value = value;
    else this.attributes.push({ name, value });
  }

  getAttribute(name: string): string | null {
    return this.attributes.find((a) => a.name === name)?.value ?? null;
  }

  closest(): null {
    return null;
  }

  contains(other: unknown): boolean {
    if (!(other instanceof FakeDomNode)) return false;
    for (let cur: FakeDomNode | null = other; cur; cur = cur.parentNode) {
      if (cur === this) return true;
    }
    return false;
  }

  remove(): void {
    const p = this.parentNode;
    if (!p) return;
    const idx = p.childNodes.indexOf(this);
    if (idx >= 0) p.childNodes.splice(idx, 1);
    this.parentNode = null;
    p.minChildrenDuringMutation = Math.min(p.minChildrenDuringMutation, p.childNodes.length);
    if (p.clampOnEmpty && p.childNodes.length === 0) p.scrollTop = 0;
  }

  append(...nodes: FakeDomNode[]): void {
    for (const n of nodes) {
      if (n.nodeType === 11) {
        for (const k of [...n.childNodes]) this.append(k);
        continue;
      }
      n.remove();
      n.parentNode = this;
      this.childNodes.push(n);
    }
    this.minChildrenDuringMutation = Math.min(this.minChildrenDuringMutation, this.childNodes.length);
  }

  replaceChildren(...nodes: FakeDomNode[]): void {
    for (const k of [...this.childNodes]) k.remove();
    this.append(...nodes);
  }
}

class FakeDomDoc extends FakeTarget {
  hidden = false;
  readonly defaultView: FakeTarget & { innerWidth: number; getComputedStyle: () => { direction: string } };
  readonly documentElement: FakeDomNode;
  constructor() {
    super();
    const win = Object.assign(new FakeTarget(), {
      innerWidth: 443,
      getComputedStyle: () => ({ direction: 'ltr' }),
    });
    this.defaultView = win;
    this.documentElement = new FakeDomNode(1, 'html', this);
  }
  createElement(tag: string): FakeDomNode {
    return new FakeDomNode(1, tag, this);
  }
  createDocumentFragment(): FakeDomNode {
    return new FakeDomNode(11, '#fragment', this);
  }
  createTextNode(text: string): FakeDomNode {
    const n = new FakeDomNode(3, '#text', this);
    n.nodeValue = text;
    return n;
  }
}

describe('UI scrollability & overlay cascade contracts', () => {
  let hook: ReturnType<typeof registerHooks> | null = null;
  let hadHtmlElement = false;

  before(() => {
    const g = globalThis as Record<string, unknown>;
    hadHtmlElement = 'HTMLElement' in g;
    if (!hadHtmlElement) g['HTMLElement'] = class {};
    hook = registerHooks({
      resolve(spec, ctx, next) {
        if (ctx.parentURL?.includes('/clients/web/components/dist/') && spec.startsWith('../core/') && spec.endsWith('.js')) {
          return next(pathToFileURL(join(UI_DIR, 'core', 'dist', spec.slice('../core/'.length))).href, ctx);
        }
        return next(spec, ctx);
      },
    });
  });

  after(() => {
    hook?.deregister();
    if (!hadHtmlElement) delete (globalThis as Record<string, unknown>)['HTMLElement'];
  });

  it('keeps every plugin stylesheet in @layer widgets and forbids self-defeating scroller bounds', () => {
    const pluginCss = [
      ...walkCss(join(REPO_DIR, 'agent', 'ui')),
      ...readdirSync(PLUGINS_DIR, { withFileTypes: true })
        .filter((d) => entryKind(PLUGINS_DIR, d) === 'dir')
        .flatMap((d) => walkCss(join(PLUGINS_DIR, d.name, 'ui'))),
    ].sort();
    const compCss = walkCss(join(UI_DIR, 'components'));
    assert.ok(pluginCss.length >= 10, `expected >= 10 plugin CSS files, got ${pluginCss.length}`);

    const badLayers: string[] = [];
    for (const abs of pluginCss) {
      const hdrs = topLevelHeaders(stripCssComments(readFileSync(abs, 'utf8')));
      if (hdrs.length === 0 || hdrs.some((h) => h !== '@layer widgets')) {
        badLayers.push(`${rel(abs)}: [${hdrs.join(', ')}]`);
      }
    }
    assert.deepEqual(badLayers, [], 'plugin CSS must live in @layer widgets so @scope (imp-*) proximity 0 cannot override it');

    const minBeatsMax: string[] = [];
    const mixedClip: string[] = [];
    const horizTraps: string[] = [];
    const horizPanXOnly: string[] = [];
    const rulesByFile = new Map<string, Array<{ selector: string; body: string }>>();
    for (const abs of [...compCss, ...pluginCss]) {
      const r = rel(abs);
      const rules = leafRules(stripCssComments(readFileSync(abs, 'utf8')));
      rulesByFile.set(r, rules);
      for (const rule of rules) {
        const key = `${r}::${rule.selector}`;
        const hasYScroll = /(?:^|[;\s])overflow(?:-y|-block)\s*:\s*(?:auto|scroll)\b/.test(rule.body);
        const hasXScroll = /(?:^|[;\s])overflow(?:-x|-inline)\s*:\s*(?:auto|scroll)\b/.test(rule.body);
        const hasShortScroll = /(?:^|[;\s])overflow\s*:\s*[^;]*\b(?:auto|scroll)\b/.test(rule.body);
        const hasShortMixedClip = /(?:^|[;\s])overflow\s*:\s*(?:clip\s+(?:auto|scroll)|(?:auto|scroll)\s+clip)\b/.test(rule.body);
        if (hasYScroll || hasShortScroll) {
          if (
            /(?:^|[;\s])min-(?:block-size|height)\s*:\s*100%(?!\w)/.test(rule.body) &&
            /(?:^|[;\s])max-(?:block-size|height)\s*:/.test(rule.body)
          ) {
            minBeatsMax.push(key);
          }
        }
        if (
          hasShortMixedClip ||
          ((hasYScroll || hasShortScroll) && /(?:^|[;\s])overflow(?:-x|-inline)\s*:\s*clip\b/.test(rule.body)) ||
          ((hasXScroll || hasShortScroll) && /(?:^|[;\s])overflow(?:-y|-block)\s*:\s*clip\b/.test(rule.body))
        ) {
          mixedClip.push(key);
        }
        if (hasXScroll && !hasYScroll && !hasShortScroll) {
          const trapsY =
            /(?:^|[;\s])overscroll-behavior(?:-y|-block)\s*:\s*contain\b/.test(rule.body) ||
            (/(?:^|[;\s])overscroll-behavior\s*:\s*contain(?:\s+contain)?\s*(?:;|$)/.test(rule.body) &&
              !/(?:^|[;\s])overscroll-behavior(?:-y|-block)\s*:\s*auto\b/.test(rule.body));
          if (trapsY) horizTraps.push(key);
          if (r.startsWith('packages/') && /(?:^|[;\s])touch-action\s*:\s*pan-x\s*(?:;|$)/.test(rule.body)) {
            horizPanXOnly.push(key);
          }
        }
      }
    }
    assert.deepEqual(minBeatsMax, [], 'scrollable rules must not pair min-block-size: 100% with max-block-size');
    assert.deepEqual(mixedClip, [], 'scrollers must use overflow-*: hidden instead of pairing clip with auto|scroll');
    assert.deepEqual(horizTraps, [], 'horizontal-only scrollers must use overscroll-behavior-x: contain without trapping vertical scroll');
    assert.deepEqual(horizPanXOnly, [], 'plugin horizontal scrollers must use touch-action: pan-x pan-y so vertical touch scrolling chains');

    const nestedTraps: string[] = [];
    for (const [file, selector] of NESTED_VERTICAL_CHAIN_SCROLLERS) {
      const rule = (rulesByFile.get(file) ?? []).find((x) => x.selector === selector);
      if (!rule) {
        nestedTraps.push(`${file}::${selector} (missing)`);
        continue;
      }
      const hasObXContain = /(?:^|[;\s])overscroll-behavior-x\s*:\s*contain\b/.test(rule.body);
      const hasObYAuto = /(?:^|[;\s])overscroll-behavior-y\s*:\s*auto\b/.test(rule.body);
      const hasObYContain = /(?:^|[;\s])overscroll-behavior(?:-y|-block)?\s*:\s*contain\b/.test(rule.body);
      if (!hasObXContain || !hasObYAuto || hasObYContain) {
        nestedTraps.push(`${file}::${selector}`);
      }
    }
    assert.deepEqual(nestedTraps, [], 'nested sub-scrollers must set overscroll-behavior-x: contain; overscroll-behavior-y: auto');

    const fwCss = stripCssComments(readFileSync(join(PLUGINS_DIR, 'flywheel', 'ui', 'flywheel.css'), 'utf8'));
    assert.doesNotMatch(fwCss, /(?:^|,)\s*imp-select\s+\.imp-select-trigger\b/m, 'flywheel.css must scope imp-select overrides to imp-flywheel-view');
  });

  it('reserves <imp-sheet> sub-max detent offset and scopes <imp-sheet>/<imp-drawer> flex-shrink & edge touch-action', () => {
    const sheetCss = stripCssComments(readFileSync(join(UI_DIR, 'components', 'sheet.css'), 'utf8'));
    for (const prop of ['border-block-end', 'border-block-start', 'border-inline-start', 'border-inline-end']) {
      assert.match(sheetCss, new RegExp(`${prop}\\s*:\\s*var\\(--_sheet-rest,\\s*0px\\)\\s+solid\\s+transparent`));
    }
    assert.doesNotMatch(sheetCss, /(?:border|padding|block-size|inline-size)[^;]*--_sheet-[xy]\b/);
    const pill = leafRules(sheetCss).find((r) => r.selector === '.imp-sheet-pill');
    assert.ok(pill && /pointer-events\s*:\s*none\b/.test(pill.body), '.imp-sheet-pill must set pointer-events: none');

    const drawerCss = stripCssComments(readFileSync(join(UI_DIR, 'components', 'drawer.css'), 'utf8'));
    for (const [name, css] of [['sheet.css', sheetCss], ['drawer.css', drawerCss]] as const) {
      for (const rule of leafRules(css)) {
        if (!/(?:^|[;\s])flex-shrink\s*:\s*0\b/.test(rule.body)) continue;
        assert.doesNotMatch(
          rule.selector,
          /(?:^|,)\s*:scope\s*>\s*(?:\*|:not\([^)]*\))\s*(?:,|$)/,
          `${name} must not apply blanket flex-shrink: 0 to slotted body children (${rule.selector})`,
        );
      }
    }
    const drawerRules = leafRules(drawerCss);
    const drawerShrink = drawerRules.find((r) => /(?:^|[;\s])flex-shrink\s*:\s*0\b/.test(r.body));
    assert.ok(drawerShrink, 'drawer.css must keep flex-shrink: 0 on chrome/header/actions/footer');
    for (const part of ['.imp-drawer-head', ":scope > [data-slot='header']", ":scope > [data-slot='actions']", ":scope > [data-slot='footer']"]) {
      assert.ok(drawerShrink.selector.includes(part), `drawer.css flex-shrink: 0 rule must include ${part}`);
    }
    const drawerEdge = drawerRules.find((r) => r.selector === '.imp-drawer-edge');
    assert.ok(drawerEdge && /(?:^|[;\s])touch-action\s*:\s*pan-y\b/.test(drawerEdge.body), '.imp-drawer-edge CSS must set touch-action: pan-y');
    const drawerTs = readFileSync(join(UI_DIR, 'components', 'drawer.ts'), 'utf8');
    assert.match(drawerTs, /this\._edge\.style\.touchAction\s*=\s*'pan-y'/, 'drawer.ts must pin .imp-drawer-edge touchAction to pan-y');
    const diffCss = stripCssComments(readFileSync(join(PLUGINS_DIR, 'diff', 'ui', 'diff.css'), 'utf8'));
    const dfBody = leafRules(diffCss).find((r) => r.selector.includes('.df-drawer-body'));
    assert.ok(dfBody && /(?:^|[;\s])flex\s*:\s*1\s+1\s+(?:auto|0%?)\b/.test(dfBody.body), '.df-drawer-body must declare flex: 1 1 auto|0%');
  });

  it('ignores bubbling child lostpointercapture and preserves pan-y on horizontal sheet attachDrag', async () => {
    const { attachDrag, touchActionForRole } = (await import(pathToFileURL(join(UI_DIR, 'core', 'dist', 'gesture.js')).href)) as {
      attachDrag: (
        el: HTMLElement,
        opts: {
          signal: AbortSignal;
          role: 'sheet' | 'ptr';
          axis: 'x' | 'y' | 'both';
          onFrame: (f: { phase: string }) => void;
        },
      ) => void;
      touchActionForRole: (role: 'sheet' | 'ptr', axis?: 'x' | 'y' | 'both') => string;
    };
    assert.equal(touchActionForRole('sheet', 'x'), 'pan-y', 'horizontal sheet/drawer drag must allow vertical pan-y');
    assert.equal(touchActionForRole('ptr', 'x'), 'pan-x', 'horizontal PTR retains pan-x');
    const doc = new FakeDomDoc();
    const handle = doc.createElement('button');
    const pill = doc.createElement('span');
    handle.append(pill);
    handle.style['touchAction'] = 'none';
    const ac = new AbortController();
    const phases: string[] = [];
    attachDrag(handle as unknown as HTMLElement, {
      signal: ac.signal,
      role: 'sheet',
      axis: 'both',
      onFrame: (f) => phases.push(f.phase),
    });
    assert.equal(handle.style['touchAction'], 'none', 'pre-set touchAction: none is preserved');

    handle.emit('pointerdown', { target: pill, pointerId: 1, pointerType: 'touch', isPrimary: true, button: 0, clientX: 200, clientY: 400, timeStamp: 0 });
    doc.defaultView.emit('pointermove', { target: pill, pointerId: 1, pointerType: 'touch', clientX: 200, clientY: 370, timeStamp: 16 });
    // Implicit touch capture transfers from child pill to handle and bubbles lostpointercapture.
    handle.emit('lostpointercapture', { target: pill, pointerId: 1, pointerType: 'touch' });
    doc.defaultView.emit('pointermove', { target: handle, pointerId: 1, pointerType: 'touch', clientX: 200, clientY: 220, timeStamp: 32 });
    doc.defaultView.emit('pointerup', { target: handle, pointerId: 1, pointerType: 'touch', clientX: 200, clientY: 220, timeStamp: 48 });
    assert.deepEqual(phases, ['start', 'move', 'end']);

    phases.length = 0;
    handle.emit('pointerdown', { target: handle, pointerId: 2, pointerType: 'touch', isPrimary: true, button: 0, clientX: 200, clientY: 400, timeStamp: 100 });
    doc.defaultView.emit('pointermove', { target: handle, pointerId: 2, pointerType: 'touch', clientX: 200, clientY: 370, timeStamp: 116 });
    handle.emit('lostpointercapture', { target: handle, pointerId: 2, pointerType: 'touch' });
    assert.deepEqual(phases, ['start', 'cancel']);

    // Horizontal sheet drag (drawer edge / channel drawer) keeps pan-y and never cancels downward vertical touchmove.
    const edge = doc.createElement('div');
    const edgePhases: string[] = [];
    attachDrag(edge as unknown as HTMLElement, {
      signal: ac.signal,
      role: 'sheet',
      axis: 'x',
      onFrame: (f) => edgePhases.push(f.phase),
    });
    assert.equal(edge.style['touchAction'], 'pan-y', 'attachDrag(sheet, x) must not overwrite touchAction with pan-x');
    let prevented = false;
    edge.emit('pointerdown', { target: edge, pointerId: 3, pointerType: 'touch', isPrimary: true, button: 0, clientX: 300, clientY: 200, timeStamp: 200 });
    edge.emit('touchmove', { touches: [{ clientX: 300, clientY: 240 }], cancelable: true, preventDefault: () => { prevented = true; } });
    doc.defaultView.emit('pointermove', { target: edge, pointerId: 3, pointerType: 'touch', clientX: 300, clientY: 240, timeStamp: 216 });
    doc.defaultView.emit('pointerup', { target: edge, pointerId: 3, pointerType: 'touch', clientX: 300, clientY: 240, timeStamp: 232 });
    assert.equal(prevented, false, 'axis: x sheet drag must not preventDefault downward vertical touchmove');
    assert.deepEqual(edgePhases, [], 'vertical drag on axis: x sheet edge must not start horizontal drag');

    edge.emit('pointerdown', { target: edge, pointerId: 4, pointerType: 'touch', isPrimary: true, button: 0, clientX: 300, clientY: 200, timeStamp: 300 });
    doc.defaultView.emit('pointermove', { target: edge, pointerId: 4, pointerType: 'touch', clientX: 260, clientY: 200, timeStamp: 316 });
    doc.defaultView.emit('pointermove', { target: edge, pointerId: 4, pointerType: 'touch', clientX: 160, clientY: 200, timeStamp: 332 });
    doc.defaultView.emit('pointerup', { target: edge, pointerId: 4, pointerType: 'touch', clientX: 160, clientY: 200, timeStamp: 348 });
    assert.deepEqual(edgePhases, ['start', 'move', 'end']);
    ac.abort();
  });

  it('createStableScrollBody skips identical renders, preserves scrollTop, resets on key change, and defers mid-touch', async () => {
    const mod = (await import(pathToFileURL(join(UI_DIR, 'components', 'dist', 'scroll_helpers.js')).href)) as Record<string, unknown>;
    assert.equal(typeof mod['createStableScrollBody'], 'function', 'scroll_helpers must export createStableScrollBody');
    type StableHandle = {
      bind(signal: AbortSignal): void;
      commit(
        opts: { key: string; token?: string; immediate?: boolean },
        build: (target: HTMLElement) => string | void,
      ): 'applied' | 'noop' | 'deferred';
      reset(resetScroll?: boolean): void;
    };
    const createStableScrollBody = mod['createStableScrollBody'] as (opts: {
      body: HTMLElement;
      getScroller?: () => HTMLElement | null;
      deferMaxMs?: number;
    }) => StableHandle;

    const doc = new FakeDomDoc();
    const body = doc.createElement('div');
    body.clampOnEmpty = true;
    const scroller = doc.createElement('div');
    scroller.append(body);
    let activeScroller: FakeDomNode = body;
    const stable = createStableScrollBody({
      body: body as unknown as HTMLElement,
      getScroller: () => activeScroller as unknown as HTMLElement,
      deferMaxMs: 40,
    });
    const ac = new AbortController();
    stable.bind(ac.signal);

    let capturedStage: FakeDomNode | null = null;
    const mk = (id: string, text: string, val = '2', opts?: Array<{ value: string; label: string }>) =>
      (target: HTMLElement) => {
        const t = target as unknown as FakeDomNode;
        capturedStage = t;
        const row = doc.createElement('div');
        row.setAttribute('data-id', id);
        row.append(doc.createTextNode(text));
        const ctrl = doc.createElement('imp-select');
        ctrl.value = val;
        if (opts) ctrl.options = opts;
        row.append(ctrl);
        t.replaceChildren(row);
      };

    body.scrollTop = 180;
    assert.equal(stable.commit({ key: 'k1', token: 'r1' }, mk('a', 'hello', '2', [{ value: 'a', label: 'A' }])), 'applied');
    assert.equal(body.scrollTop, 0, 'initial key resets scrollTop');
    const firstRow = body.firstChild;
    const firstStage = capturedStage!;

    // Identical DOM + token is a zero-mutation no-op.
    body.scrollTop = 320;
    assert.equal(stable.commit({ key: 'k1', token: 'r1' }, mk('a', 'hello', '2', [{ value: 'a', label: 'A' }])), 'noop');
    assert.equal(body.firstChild, firstRow);
    assert.equal(body.scrollTop, 320);

    // Hidden token bump (or returned token) swaps via insert-before-remove without emptying body.
    body.minChildrenDuringMutation = Infinity;
    assert.equal(stable.commit({ key: 'k1', token: 'r1' }, (t) => { mk('a', 'hello', '2', [{ value: 'a', label: 'A' }])(t); return 'rev-2'; }), 'applied');
    assert.notEqual(body.firstChild, firstRow);
    assert.ok(body.minChildrenDuringMutation >= 1, 'insert-before-remove never empties body');
    assert.equal(body.scrollTop, 320);

    // Control options change swaps even with identical attributes and text.
    assert.equal(stable.commit({ key: 'k1', token: 'r1' }, (t) => { mk('a', 'hello', '2', [{ value: 'a', label: 'B' }])(t); return 'rev-2'; }), 'applied');
    const curRow = body.firstChild;

    // Mid-touch same-key update defers, reverts cleanly if state returns to current, and flushes on touchend.
    doc.emit('touchstart', { target: curRow, touches: [{ clientY: 100 }] });
    assert.equal(stable.commit({ key: 'k1', token: 'r1' }, (t) => { mk('a', 'changed', '2', [{ value: 'a', label: 'B' }])(t); return 'rev-2'; }), 'deferred');
    assert.equal(body.firstChild, curRow);
    assert.equal(stable.commit({ key: 'k1', token: 'r1' }, (t) => { mk('a', 'hello', '2', [{ value: 'a', label: 'B' }])(t); return 'rev-2'; }), 'noop');
    doc.emit('touchend', { touches: [] });
    await new Promise((r) => setTimeout(r, 15));
    assert.equal(body.firstChild, curRow, 'reverting to live snapshot cancels pending deferred swap');

    doc.emit('touchstart', { target: curRow, touches: [{ clientY: 100 }] });
    assert.equal(stable.commit({ key: 'k1', token: 'r2' }, mk('a', 'updated')), 'deferred');
    assert.equal(body.firstChild, curRow);
    body.scrollTop = 410;
    doc.emit('touchend', { touches: [] });
    await new Promise((r) => setTimeout(r, 15));
    assert.equal(body.firstChild?.childNodes[0]?.nodeValue, 'updated');
    assert.equal(body.scrollTop, 410);

    // Timeout cap flushes a stuck touch; immediate bypasses active touch.
    doc.emit('touchstart', { target: body.firstChild, touches: [{ clientY: 100 }] });
    assert.equal(stable.commit({ key: 'k1', token: 'r3' }, mk('a', 'timed')), 'deferred');
    await new Promise((r) => setTimeout(r, 70));
    assert.equal(body.firstChild?.childNodes[0]?.nodeValue, 'timed');

    doc.emit('touchstart', { target: body.firstChild, touches: [{ clientY: 100 }] });
    assert.equal(stable.commit({ key: 'k1', token: 'r4', immediate: true }, mk('a', 'now')), 'applied');
    assert.equal(body.firstChild?.childNodes[0]?.nodeValue, 'now');
    doc.emit('touchcancel', { touches: [] });

    // Key change resets both active scroller and body, and old stage.querySelector resolves against live body.
    activeScroller = scroller;
    scroller.scrollTop = 500;
    body.scrollTop = 200;
    assert.equal(stable.commit({ key: 'k2', token: 'r1' }, mk('b', 'tab2')), 'applied');
    assert.equal(scroller.scrollTop, 0);
    assert.equal(body.scrollTop, 0);
    assert.equal(firstStage.querySelector('[data-id="b"]'), body.firstChild);

    // reset() forces scroll-to-top on reopen of the same key, and abort drops all listeners.
    scroller.scrollTop = 250;
    stable.reset();
    assert.equal(stable.commit({ key: 'k2', token: 'r1' }, mk('b', 'tab2')), 'applied');
    assert.equal(scroller.scrollTop, 0);
    scroller.scrollTop = 90;
    stable.reset(true);
    assert.equal(scroller.scrollTop, 0);

    ac.abort();
    assert.equal(doc.listenerCount(), 0);
    assert.equal(doc.defaultView.listenerCount(), 0);
  });

  it('enforces sticky-section adoption and opaque/divider CSS hygiene across packages/*/ui/ with positive and negative fixtures', () => {
    const pluginDirs = [
      { plugin: 'agents', uiDir: join(REPO_DIR, 'agent', 'ui') },
      ...readdirSync(PLUGINS_DIR, { withFileTypes: true })
        .filter((d) => entryKind(PLUGINS_DIR, d) === 'dir')
        .map((d) => ({ plugin: d.name, uiDir: join(PLUGINS_DIR, d.name, 'ui') })),
    ].sort((a, b) => a.plugin.localeCompare(b.plugin));

    const tsEntries = pluginDirs.flatMap(({ plugin, uiDir }) =>
      walkExt(uiDir, '.ts').map((abs) => ({
        plugin,
        file: rel(abs),
        src: readFileSync(abs, 'utf8'),
      })),
    );
    const cssEntries = pluginDirs.flatMap(({ uiDir }) =>
      walkCss(uiDir).map((abs) => ({
        file: rel(abs),
        css: readFileSync(abs, 'utf8'),
      })),
    );

    assert.ok(tsEntries.length >= 20, `expected >= 20 plugin TS files, got ${tsEntries.length}`);
    assert.ok(cssEntries.length >= 10, `expected >= 10 plugin CSS files, got ${cssEntries.length}`);
    assert.equal(
      cssEntries.some((e) => e.file.includes('clients/web/components/table.css')),
      false,
      'plugin sticky CSS audit excludes clients/web/components/table.css',
    );

    // Real workspace must pass cleanly (all migrated plugins, reactions.css, sticky-bottom footers).
    assert.deepEqual(auditPluginStickySectionsTs(tsEntries), [], 'every plugin creating <imp-section> or data-imp-sticky-section must wire sticky/attachStickySections');
    assert.deepEqual(auditPluginStickySectionCss(cssEntries), [], 'every plugin CSS sticky header must keep opaque surface backing and preserve stuck dividers');

    // Positive fixtures: explicit sticky="false", proper sticky + attachStickySections, sticky-bottom footer,
    // reactions.css, and clients/web/components/table.css (excluded from plugin CSS scope) all pass.
    assert.deepEqual(
      auditPluginStickySectionsTs([
        {
          plugin: 'fixture_opt_out',
          file: 'packages/fixture_opt_out/ui/compact.ts',
          src: `const s = doc.createElement('imp-section'); s.setAttribute('sticky', 'false');`,
        },
        {
          plugin: 'fixture_ok',
          file: 'packages/fixture_ok/ui/panel.ts',
          src: `const s = doc.createElement('imp-section'); s.sticky = true; attachStickySections(scroller);`,
        },
        {
          plugin: 'fixture_split',
          file: 'packages/fixture_split/ui/dom.ts',
          src: `sec.setAttribute('data-imp-sticky-section', '1');`,
        },
        {
          plugin: 'fixture_split',
          file: 'packages/fixture_split/ui/host.ts',
          src: `attachStickySections(scroller, { signal });`,
        },
      ]),
      [],
      'positive TS fixtures must pass',
    );

    const reactionsCss = readFileSync(join(PLUGINS_DIR, 'swarm', 'ui', 'reactions.css'), 'utf8');
    assert.deepEqual(
      auditPluginStickySectionCss([
        { file: 'packages/swarm/ui/reactions.css', css: reactionsCss },
        {
          file: 'packages/fixture/ui/footer.css',
          css: `@layer widgets { .fix-foot { position: sticky; inset-block-end: 0; border: 0; } }`,
        },
        {
          file: 'packages/fixture/ui/head.css',
          css: `@layer widgets { .fix-head { position: sticky; inset-block-start: 0; background: var(--imp-surface-overlay); border-block-end: var(--imp-border-width) solid var(--imp-border-subtle); } }`,
        },
      ]),
      [],
      'positive CSS fixtures (reactions.css, sticky-bottom footer, opaque sticky head) must pass',
    );

    // Negative fixtures: unstuck <imp-section>, data-imp-sticky-section missing attachStickySections,
    // data-imp-sticky-head wiping divider with border: 0, and sticky header missing opaque backing must fail.
    const badTs = auditPluginStickySectionsTs([
      {
        plugin: 'bad_unstuck',
        file: 'packages/bad_unstuck/ui/view.ts',
        src: `const sec = doc.createElement('imp-section'); sec.open = true;`,
      },
      {
        plugin: 'bad_no_attach',
        file: 'packages/bad_no_attach/ui/view.ts',
        src: `sec.dataset['impStickySection'] = '1';`,
      },
    ]);
    assert.equal(badTs.length, 3, `expected 3 TS violations on negative fixtures, got: ${JSON.stringify(badTs)}`);
    assert.ok(badTs.some((v) => v.includes('bad_unstuck') && v.includes('<imp-section>')));
    assert.ok(badTs.some((v) => v.includes('bad_no_attach') && v.includes('attachStickySections')));

    const badCss = auditPluginStickySectionCss([
      {
        file: 'packages/bad/ui/bad.css',
        css: `@layer widgets {
          [data-imp-sticky-head] { border: 0; }
          .imp-section-sticky-head > .bad-title { flex: 1 1 auto; inline-size: 100%; }
          .bad-sticky-transparent { position: sticky; inset-block-start: 0; background: transparent; }
          .bad-sticky-nobg { position: sticky; inset-block-start: 0; z-index: var(--imp-z-sticky); }
        }`,
      },
    ]);
    assert.equal(badCss.length, 4, `expected 4 CSS violations on negative fixtures, got: ${JSON.stringify(badCss)}`);
    assert.ok(badCss.some((v) => v.includes('[data-imp-sticky-head]') && v.includes('border: 0/none')));
    assert.ok(badCss.some((v) => v.includes('.bad-title') && v.includes('flex: 1 1 0%')));
    assert.ok(badCss.some((v) => v.includes('.bad-sticky-transparent') && v.includes('opaque')));
    assert.ok(badCss.some((v) => v.includes('.bad-sticky-nobg') && v.includes('opaque')));
  });
});
