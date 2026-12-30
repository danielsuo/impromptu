// M4-S (task-6129) Node unit & structural verification for the 5 paired specs/workbench.md Cohort-S leaf components:
// <imp-textarea> (#8), <imp-kpi> (#50), <imp-list> (#83), <imp-row> (#84), <imp-nav-stack> (#98) + 5 fixtures.

import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { gzipSync } from 'node:zlib';

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier.startsWith('.') && !extname(specifier) && context.parentURL?.startsWith('file:')) {
      const candidate = resolve(dirname(fileURLToPath(context.parentURL)), `${specifier}.ts`);
      if (existsSync(candidate)) return nextResolve(pathToFileURL(candidate).href, context);
    }
    return nextResolve(specifier, context);
  },
});

const [
  { MISSING_VALUE },
  { APP_EDGE_BACK_MAX_PX, OS_EDGE_GUARD_PX },
  { IMP_TEXTAREA_TAG, ImpTextarea, defineTextarea },
  { IMP_KPI_TAG, ImpKpi, defineKpi, describeKpiCompleteness, formatKpiValue, resolveKpiDelta },
  { IMP_ROW_TAG, ImpRow, defineRow },
  { IMP_LIST_TAG, ImpList, defineList },
  { IMP_NAV_STACK_TAG, ImpNavStack, defineNavStack, isInHorizontalScroller },
] = await Promise.all([
  import('../core/format.ts'),
  import('../core/gesture.ts'),
  import('../components/textarea.ts'),
  import('../components/kpi.ts'),
  import('../components/row.ts'),
  import('../components/list.ts'),
  import('../components/nav_stack.ts'),
]);

const HERE = dirname(fileURLToPath(import.meta.url));
const UI_ROOT = resolve(HERE, '..');

const COMPONENTS = ['textarea', 'kpi', 'list', 'row', 'nav_stack'] as const;
const MAX_TOTAL_TS_LOC = 900;
const MAX_MODULE_GZ_BYTES = 12 * 1024;

function collectDefinedThemeTokens(): Set<string> {
  const out = new Set<string>();
  const themeFiles = [
    'theme/tokens.css',
    'theme/reset.css',
    'theme/layout.css',
    'theme/index.css',
    'theme/themes/default.css',
    'theme/themes/warm_paper.css',
    'theme/themes/terminal.css',
  ];
  for (const rel of themeFiles) {
    const abs = resolve(UI_ROOT, rel);
    if (!existsSync(abs)) continue;
    const css = readFileSync(abs, 'utf8');
    for (const m of css.matchAll(/(--imp-[a-z0-9-]+)\s*:/g)) out.add(m[1]!);
  }
  return out;
}

describe('M4-S structural, purity, CSS & bundle budgets', () => {
  it('loads all 5 components + 5 gallery fixtures SSR-safely with zero <imp-dot> wrapper', async () => {
    assert.equal(IMP_TEXTAREA_TAG, 'imp-textarea');
    assert.equal(IMP_KPI_TAG, 'imp-kpi');
    assert.equal(IMP_ROW_TAG, 'imp-row');
    assert.equal(IMP_LIST_TAG, 'imp-list');
    assert.equal(IMP_NAV_STACK_TAG, 'imp-nav-stack');
    assert.equal(defineTextarea(), ImpTextarea);
    assert.equal(defineKpi(), ImpKpi);
    assert.equal(defineRow(), ImpRow);
    assert.equal(defineList(), ImpList);
    assert.equal(defineNavStack(), ImpNavStack);
    assert.equal(OS_EDGE_GUARD_PX, 16);
    assert.equal(APP_EDGE_BACK_MAX_PX, 32);

    // Zero redundant <imp-dot> wrapper (<imp-badge variant="dot"> already ships per clients/web/SPEC.md:1547).
    assert.equal(existsSync(resolve(UI_ROOT, 'components/dot.ts')), false);
    assert.equal(existsSync(resolve(UI_ROOT, 'components/dot.css')), false);

    const [taFix, listFix] = await Promise.all([
      import('../gallery/fixtures/textarea.fixture.ts'),
      import('../gallery/fixtures/list.fixture.ts'),
    ]);
    assert.equal(taFix.textareaFixture.tag, 'imp-textarea');
    assert.equal(listFix.listFixture.tag, 'imp-list');
    for (const [file, tag, exp] of [
      ['kpi.fixture.ts', 'imp-kpi', 'kpiFixture'],
      ['row.fixture.ts', 'imp-row', 'rowFixture'],
      ['nav_stack.fixture.ts', 'imp-nav-stack', 'navStackFixture'],
    ] as const) {
      const src = readFileSync(resolve(UI_ROOT, `gallery/fixtures/${file}`), 'utf8');
      assert.ok(src.includes(`tag: '${tag}'`) && src.includes(`export default ${exp}`), `${file} contract`);
    }
  });

  it('keeps total component .ts <= 900 LOC with zero Shadow DOM, innerHTML, eval, any, @ts-*, or domain symbols', () => {
    let totalLoc = 0;
    const forbidden: readonly [RegExp, string][] = [
      [/\battachShadow\b|\bshadowRoot\b/, 'Shadow DOM'],
      [/\binnerHTML\b|\bouterHTML\b|\binsertAdjacentHTML\b|\bdocument\.write\b/, 'raw HTML sink'],
      [/\beval\s*\(|\bnew\s+Function\b/, 'dynamic code execution'],
      [/:\s*any\b|\bas\s+any\b|<any>/, 'any type'],
      [/@ts-(?:ignore|expect-error|nocheck)/, '@ts-* suppression'],
      [/\b(?:session_id|agent_id|turn_id|tool_call|friction|observatory|kanban_card|impromptu_session|tmux)\b/i, 'domain symbol'],
      [/from\s+['"]\.\.\/sdk\//, 'legacy sdk import'],
    ];
    for (const name of COMPONENTS) {
      const src = readFileSync(resolve(UI_ROOT, `components/${name}.ts`), 'utf8');
      const lines = src.endsWith('\n') ? src.split('\n').length - 1 : src.split('\n').length;
      totalLoc += lines;
      for (const [re, why] of forbidden) {
        assert.equal(re.test(src), false, `components/${name}.ts must not contain ${why}`);
      }
    }
    assert.ok(totalLoc <= MAX_TOTAL_TS_LOC, `expected total .ts LOC <= ${MAX_TOTAL_TS_LOC}, got ${totalLoc}`);
  });

  it('enforces @layer components + @scope, 100% defined --imp-* tokens, 0 raw colors, 0 physical directional CSS, and a11y media queries', () => {
    const tokens = collectDefinedThemeTokens();
    assert.ok(tokens.size >= 40, `expected >= 40 defined --imp-* tokens, got ${tokens.size}`);

    const rawColor = /#[0-9a-fA-F]{3,8}\b|\b(?:rgb|rgba|hsl|hsla|hwb|lab|lch|oklab|oklch)\s*\(/;
    const physical =
      /(?:^|[\s;{])(?:margin|padding|border|inset)-(?:left|right|top|bottom)\s*:|(?:^|[\s;{])(?:left|right|top|bottom)\s*:|text-align\s*:\s*(?:left|right)\b|border-(?:top|bottom)-(?:left|right)-radius\s*:|(?:^|[\s;{])(?:min-|max-)?(?:width|height)\s*:/m;

    for (const name of COMPONENTS) {
      const tag = `imp-${name.replace(/_/g, '-')}`;
      const raw = readFileSync(resolve(UI_ROOT, `components/${name}.css`), 'utf8');
      const stripped = raw.replace(/\/\*[\s\S]*?\*\//g, '');
      assert.match(stripped, /@layer\s+components\s*\{/, `${name}.css missing @layer components`);
      assert.ok(stripped.includes(`@scope (${tag})`), `${name}.css missing @scope (${tag})`);
      assert.ok(stripped.includes('@media (forced-colors: active)'), `${name}.css missing forced-colors`);
      assert.ok(stripped.includes('@media (prefers-reduced-motion: reduce)'), `${name}.css missing prefers-reduced-motion`);
      assert.ok(stripped.includes('@media (any-pointer: coarse)'), `${name}.css missing any-pointer: coarse`);
      assert.equal(rawColor.test(stripped), false, `${name}.css contains raw color literal`);
      assert.equal(physical.test(stripped), false, `${name}.css contains physical CSS property/value`);
      assert.equal(/!important/.test(stripped), false, `${name}.css must not use !important`);
      assert.equal(/transition(?:-property)?\s*:[^;]*\ball\b/.test(stripped), false, `${name}.css must not transition: all`);

      for (const m of stripped.matchAll(/var\(\s*(--imp-[a-z0-9-]+)/g)) {
        assert.ok(tokens.has(m[1]!), `${name}.css references undefined token ${m[1]}`);
      }
    }
  });

  it('keeps every compiled JS & CSS module <= 12 KiB gz and packs all 5 in asset_manifest.json with 0 gallery/fixture leaks', () => {
    const manifestPath = resolve(UI_ROOT, 'dist/asset_manifest.json');
    const manifest = JSON.parse(readFileSync(manifestPath, 'utf8')) as {
      assets: Readonly<Record<string, unknown>>;
    };
    const keys = Object.keys(manifest.assets);
    assert.equal(
      keys.filter((k) => k.includes('gallery') || k.includes('.fixture')).length,
      0,
      'prod asset_manifest.json must contain 0 gallery/fixture entries',
    );
    for (const name of COMPONENTS) {
      const jsPath = resolve(UI_ROOT, `components/dist/${name}.js`);
      const cssPath = resolve(UI_ROOT, `components/${name}.css`);
      const jsGz = gzipSync(readFileSync(jsPath)).byteLength;
      const cssGz = gzipSync(readFileSync(cssPath)).byteLength;
      assert.ok(jsGz <= MAX_MODULE_GZ_BYTES, `${name}.js gz ${jsGz}B > ${MAX_MODULE_GZ_BYTES}B`);
      assert.ok(cssGz <= MAX_MODULE_GZ_BYTES, `${name}.css gz ${cssGz}B > ${MAX_MODULE_GZ_BYTES}B`);
      assert.ok(
        keys.some((k) => k.endsWith(`components/${name}.js`) || k.endsWith(`components/dist/${name}.js`)),
        `${name}.js missing from asset_manifest.json`,
      );
      assert.ok(
        keys.some((k) => k.endsWith(`components/${name}.css`)),
        `${name}.css missing from asset_manifest.json`,
      );
    }
    assert.equal(existsSync(resolve(UI_ROOT, 'sdk')), false);
  });
});

describe('M4-S <imp-kpi> pure formatting, polarity & completeness helpers', () => {
  it('renders honest em-dash on null, undefined, NaN, +/-Infinity, whitespace, invalid Date, and missing format (never fake 0)', () => {
    for (const bad of [null, undefined, NaN, Infinity, -Infinity, '', '   ', new Date(NaN)] as const) {
      const r = formatKpiValue(bad);
      assert.equal(r.text, MISSING_VALUE);
      assert.equal(r.unitText, '');
      assert.equal(r.missing, true);
    }
    assert.deepEqual(formatKpiValue(42, 'missing', 'ms'), { text: MISSING_VALUE, unitText: '', missing: true });
    // Real zero is preserved honestly as '0', never treated as missing.
    assert.deepEqual(formatKpiValue(0, 'number', 'ms'), { text: '0', unitText: 'ms', missing: false });
    assert.deepEqual(formatKpiValue(-0, 'number'), { text: '0', unitText: '', missing: false });
  });

  it('formats numeric, SI, rate, percent, bytes, IEC, duration, and Date values cleanly', () => {
    assert.equal(formatKpiValue(1500, 'rate', 'req/s').text, '1.5k req/s');
    assert.equal(formatKpiValue(1500, 'rate', 'req/s').unitText, '');
    assert.equal(formatKpiValue(2500, 'si', 'Hz').text, '2.5 kHz');
    assert.equal(formatKpiValue(0.125, 'percent').text, '12.5%');
    assert.equal(formatKpiValue(1024, 'iec').text, '1 KiB');
    assert.equal(formatKpiValue(250, 'duration').text, '250ms');
    assert.equal(formatKpiValue('v2.4.0').text, 'v2.4.0');
    const dt = formatKpiValue(new Date('2026-12-17T00:00:00Z'), 'date');
    assert.equal(dt.missing, false);
    assert.ok(dt.text.length > 0 && dt.text !== MISSING_VALUE);
  });

  it('maps delta shape + CVD-safe tone across up-good, up-bad, neutral, zero, and non-finite inputs', () => {
    assert.equal(resolveKpiDelta(null, 'up-good'), null);
    assert.equal(resolveKpiDelta(undefined, 'up-bad'), null);
    assert.equal(resolveKpiDelta(NaN, 'up-good'), null);
    assert.equal(resolveKpiDelta(Infinity, 'up-good'), null);

    // Negative delta: good when up-bad (e.g. 429 rate / latency falling), danger when up-good, neutral when neutral.
    assert.deepEqual(resolveKpiDelta(-12, 'up-bad'), { text: '-12', glyph: '▼', direction: 'down', tone: 'ok' });
    assert.deepEqual(resolveKpiDelta(-12, 'up-good'), { text: '-12', glyph: '▼', direction: 'down', tone: 'danger' });
    assert.deepEqual(resolveKpiDelta(-12, 'neutral'), { text: '-12', glyph: '▼', direction: 'down', tone: 'neutral' });

    // Positive delta: good when up-good, danger when up-bad, neutral when neutral.
    assert.deepEqual(resolveKpiDelta(12, 'up-good'), { text: '+12', glyph: '▲', direction: 'up', tone: 'ok' });
    assert.deepEqual(resolveKpiDelta(12, 'up-bad'), { text: '+12', glyph: '▲', direction: 'up', tone: 'danger' });
    assert.deepEqual(resolveKpiDelta(12, 'neutral'), { text: '+12', glyph: '▲', direction: 'up', tone: 'neutral' });

    // Zero / -0 delta is always flat + neutral.
    assert.deepEqual(resolveKpiDelta(0, 'up-good'), { text: '0', glyph: '—', direction: 'flat', tone: 'neutral' });
    assert.deepEqual(resolveKpiDelta(-0, 'up-bad'), { text: '0', glyph: '—', direction: 'flat', tone: 'neutral' });

    // Format-aware delta text (including optional unit forwarding for rate/si — R1 [P2.5]).
    assert.equal(resolveKpiDelta(0.025, 'up-good', 'percent')?.text, '+2.5%');
    assert.equal(resolveKpiDelta(-3, 'up-bad', 'duration')?.text, '-3ms');
    assert.equal(resolveKpiDelta(140, 'up-good', 'rate', 'req/s')?.text, '+140 req/s');
    assert.equal(resolveKpiDelta(140, 'up-good', 'rate')?.text, '+140/s');
    assert.equal(resolveKpiDelta(1500, 'up-good', 'si', 'Hz')?.text, '+1.5 kHz');
  });

  it('exposes explicit non-color completeness cues for partial, stale, and unknown while keeping exact quiet', () => {
    assert.equal(describeKpiCompleteness(undefined), null);
    assert.equal(describeKpiCompleteness('exact'), null);
    assert.deepEqual(describeKpiCompleteness('partial'), { label: 'Partial', glyph: '◐', tone: 'warn' });
    assert.deepEqual(describeKpiCompleteness('stale'), { label: 'Stale', glyph: '◷', tone: 'warn' });
    assert.deepEqual(describeKpiCompleteness('unknown'), { label: 'Unknown', glyph: '?', tone: 'neutral' });
  });
});

describe('M4-S <imp-nav-stack> horizontal scroll guard', () => {
  it('isInHorizontalScroller detects nested horizontal scrollers & embedded frames without false positives', () => {
    const oxMap = new WeakMap<object, string>();
    const makeEl = (
      opts: { parent?: object | null; sw?: number; cw?: number; ox?: string; tag?: string } = {},
    ): Record<string, unknown> => {
      const node: Record<string, unknown> = {
        nodeType: 1,
        parentElement: opts.parent ?? null,
        scrollWidth: opts.sw ?? 100,
        clientWidth: opts.cw ?? 100,
        __tag: opts.tag ?? 'div',
        contains(other: unknown): boolean {
          for (let c = other as Record<string, unknown> | null; c; c = c['parentElement'] as Record<string, unknown> | null) {
            if (c === node) return true;
          }
          return false;
        },
        closest(sel: string): unknown {
          const parts = sel.split(',').map((s) => s.trim());
          for (let c: Record<string, unknown> | null = node; c; c = c['parentElement'] as Record<string, unknown> | null) {
            if (parts.includes(String(c['__tag']))) return c;
          }
          return null;
        },
      };
      if (opts.ox) oxMap.set(node, opts.ox);
      return node;
    };
    const outerFrame = makeEl({ tag: 'imp-frame' });
    const host = makeEl({ parent: outerFrame, sw: 800, cw: 300, ox: 'auto' });
    host['ownerDocument'] = {
      defaultView: { getComputedStyle: (el: object) => ({ overflowX: oxMap.get(el) ?? 'visible' }) },
    };
    const h = host as unknown as HTMLElement;
    const wideAuto = makeEl({ parent: host, sw: 600, cw: 300, ox: 'auto' });
    const cell = makeEl({ parent: wideAuto, tag: 'td' });
    const wideScroll = makeEl({ parent: host, sw: 400, cw: 300, ox: 'scroll' });
    const wideHidden = makeEl({ parent: host, sw: 600, cw: 300, ox: 'hidden' });
    const narrowAuto = makeEl({ parent: host, sw: 300, cw: 300, ox: 'auto' });
    const iframe = makeEl({ parent: host, tag: 'iframe' });
    const impFrame = makeEl({ parent: host, tag: 'imp-frame' });
    const plain = makeEl({ parent: host });

    assert.equal(isInHorizontalScroller(h, null), false);
    assert.equal(isInHorizontalScroller(h, h), false);
    assert.equal(isInHorizontalScroller(h, plain as unknown as EventTarget), false);
    assert.equal(isInHorizontalScroller(h, cell as unknown as EventTarget), true);
    assert.equal(isInHorizontalScroller(h, wideScroll as unknown as EventTarget), true);
    assert.equal(isInHorizontalScroller(h, wideHidden as unknown as EventTarget), false);
    assert.equal(isInHorizontalScroller(h, narrowAuto as unknown as EventTarget), false);
    assert.equal(isInHorizontalScroller(h, iframe as unknown as EventTarget), true);
    assert.equal(isInHorizontalScroller(h, impFrame as unknown as EventTarget), true);
  });
});

describe('M4-S <imp-list> managed <imp-row> roving tabindex attribute', () => {
  it('writes explicit tabindex="-1" / "0" HTML attributes on managed rows so non-active custom elements accept programmatic .focus()', () => {
    class FakeRowEl {
      readonly nodeType = 1;
      readonly tagName: string;
      readonly attrs = new Map<string, string>();
      readonly dataset: Record<string, string> = {};
      readonly style: Record<string, string> = {};
      readonly children: FakeRowEl[] = [];
      readonly listeners = new Map<string, Array<(ev: unknown) => void>>();
      parentNode: FakeRowEl | null = null;
      parentElement: FakeRowEl | null = null;
      isConnected = false;
      id = '';
      title = '';
      subtitle = '';
      interactive = false;
      selected = false;
      disabled = false;
      textContent = '';
      ariaHidden = '';
      clientHeight = 320;
      scrollTop = 0;
      tabindexWrites = 0;
      readonly ownerDocument: FakeDoc;

      constructor(doc: FakeDoc, tag: string) {
        this.ownerDocument = doc;
        this.tagName = tag.toUpperCase();
      }
      // Mirrors browser HTMLElement.prototype.tabIndex on custom elements:
      // default is -1 even when no `tabindex` attribute is present.
      get tabIndex(): number {
        const raw = this.attrs.get('tabindex');
        if (raw === undefined) return -1;
        const n = Number(raw);
        return Number.isFinite(n) ? Math.trunc(n) : -1;
      }
      set tabIndex(v: number) {
        this.setAttribute('tabindex', String(Math.trunc(v)));
      }
      get nextSibling(): FakeRowEl | null {
        if (!this.parentElement) return null;
        const i = this.parentElement.children.indexOf(this);
        return i >= 0 ? (this.parentElement.children[i + 1] ?? null) : null;
      }
      get firstChild(): FakeRowEl | null { return this.children[0] ?? null; }
      getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
      hasAttribute(k: string): boolean { return this.attrs.has(k); }
      setAttribute(k: string, v: string): void {
        if (k === 'tabindex') this.tabindexWrites += 1;
        this.attrs.set(k, v);
      }
      removeAttribute(k: string): void { this.attrs.delete(k); }
      toggleAttribute(k: string, force?: boolean): boolean {
        const on = force === undefined ? !this.attrs.has(k) : Boolean(force);
        if (on) this.attrs.set(k, '');
        else this.attrs.delete(k);
        return on;
      }
      prepend(...nodes: FakeRowEl[]): void {
        for (let i = nodes.length - 1; i >= 0; i--) this.insertBefore(nodes[i]!, this.children[0] ?? null);
      }
      append(...nodes: FakeRowEl[]): void {
        for (const n of nodes) this.insertBefore(n, null);
      }
      appendChild(n: FakeRowEl): FakeRowEl { return this.insertBefore(n, null); }
      insertBefore(node: FakeRowEl, ref: FakeRowEl | null): FakeRowEl {
        if (node.parentElement) node.remove();
        node.parentElement = this;
        node.parentNode = this;
        node.isConnected = this.isConnected;
        const idx = ref ? this.children.indexOf(ref) : -1;
        if (idx >= 0) this.children.splice(idx, 0, node);
        else this.children.push(node);
        return node;
      }
      remove(): void {
        if (this.parentElement) {
          const i = this.parentElement.children.indexOf(this);
          if (i >= 0) this.parentElement.children.splice(i, 1);
        }
        this.parentElement = null;
        this.parentNode = null;
        this.isConnected = false;
        if (this.ownerDocument.activeElement === this) this.ownerDocument.activeElement = this.ownerDocument.body;
      }
      contains(other: FakeRowEl | null): boolean {
        for (let c: FakeRowEl | null = other; c; c = c.parentElement) if (c === this) return true;
        return false;
      }
      closest(sel: string): FakeRowEl | null {
        const tag = sel.toUpperCase();
        for (let c: FakeRowEl | null = this; c; c = c.parentElement) if (c.tagName === tag) return c;
        return null;
      }
      querySelector(): null { return null; }
      querySelectorAll(): FakeRowEl[] { return []; }
      getBoundingClientRect(): { left: number; top: number; right: number; bottom: number; width: number; height: number } {
        return { left: 0, top: 0, right: 0, bottom: 0, width: 0, height: 0 };
      }
      addEventListener(type: string, fn: (ev: unknown) => void, opts?: { signal?: AbortSignal }): void {
        if (opts?.signal?.aborted) return;
        const list = this.listeners.get(type) ?? [];
        list.push(fn);
        this.listeners.set(type, list);
      }
      removeEventListener(type: string, fn: (ev: unknown) => void): void {
        const list = this.listeners.get(type);
        if (!list) return;
        this.listeners.set(type, list.filter((x) => x !== fn));
      }
      dispatchEvent(): boolean { return true; }
      // Mirrors Chromium: custom elements only accept programmatic .focus() when an explicit tabindex attribute is set.
      focus(): void {
        if (!this.isConnected || !this.hasAttribute('tabindex')) return;
        this.ownerDocument.activeElement = this;
      }
    }

    class FakeDoc {
      readonly body: FakeRowEl;
      activeElement: FakeRowEl | null;
      defaultView = null;
      constructor() {
        this.body = new FakeRowEl(this, 'body');
        this.body.isConnected = true;
        this.activeElement = this.body;
      }
      createElement(tag: string): FakeRowEl { return new FakeRowEl(this, tag); }
      getElementById(): null { return null; }
      querySelectorAll(): FakeRowEl[] { return []; }
      addEventListener(): void {}
      removeEventListener(): void {}
    }

    const doc = new FakeDoc();
    const list = new ImpList<{ readonly id: string; readonly title: string; readonly disabled?: boolean }>();
    const host = new FakeRowEl(doc, 'imp-list');
    host.isConnected = true;
    // Bind DOM surface onto the SSR-safe ImpList instance (methods first so ImpList accessors work).
    for (const k of Object.getOwnPropertyNames(FakeRowEl.prototype)) {
      if (k === 'constructor' || k in ImpList.prototype) continue;
      Object.defineProperty(list, k, Object.getOwnPropertyDescriptor(FakeRowEl.prototype, k)!);
    }
    for (const k of Object.keys(host) as Array<keyof FakeRowEl>) {
      if (k in ImpList.prototype) continue;
      (list as unknown as Record<string, unknown>)[k] = host[k];
    }

    const rowsById = new Map<string, FakeRowEl>();
    list.selection = 'single';
    list.items = [
      { id: 'alpha', title: 'Alpha' },
      { id: 'beta', title: 'Beta' },
      { id: 'gamma', title: 'Gamma', disabled: true },
    ];
    list.renderItem = (item) => {
      const r = new FakeRowEl(doc, 'imp-row');
      rowsById.set(item.id, r);
      return r as unknown as HTMLElement;
    };
    list.connectedCallback();

    const alpha = rowsById.get('alpha')!;
    const beta = rowsById.get('beta')!;
    const gamma = rowsById.get('gamma')!;
    assert.equal(alpha.getAttribute('tabindex'), '0', 'active enabled row has tabindex="0"');
    assert.equal(beta.getAttribute('tabindex'), '-1', 'non-active managed <imp-row> must carry explicit tabindex="-1" (not null)');
    assert.equal(gamma.getAttribute('tabindex'), '-1', 'disabled managed <imp-row> must carry explicit tabindex="-1"');

    // Programmatic .focus() on non-active beta moves activeElement without putting beta in Tab order.
    beta.focus();
    assert.strictEqual(doc.activeElement, beta, 'non-active beta.focus() moves activeElement');
    assert.equal(beta.getAttribute('tabindex'), '-1', 'beta stays out of sequential Tab order');

    // Steady-state re-render performs 0 redundant tabindex attribute writes.
    const writesBefore = { a: alpha.tabindexWrites, b: beta.tabindexWrites, g: gamma.tabindexWrites };
    list.items = list.items;
    assert.deepEqual(
      { a: alpha.tabindexWrites, b: beta.tabindexWrites, g: gamma.tabindexWrites },
      writesBefore,
      'steady-state re-render avoids redundant tabindex writes',
    );

    // Active-row transition via keyboard roving updates alpha -> -1 and beta -> 0 cleanly.
    const prevElement = (globalThis as Record<string, unknown>)['Element'];
    (globalThis as Record<string, unknown>)['Element'] = FakeRowEl;
    try {
      const keyHandlers = host.listeners.get('keydown') ?? [];
      for (const fn of keyHandlers) {
        fn({ key: 'ArrowDown', preventDefault() {}, target: list });
      }
    } finally {
      if (prevElement === undefined) delete (globalThis as Record<string, unknown>)['Element'];
      else (globalThis as Record<string, unknown>)['Element'] = prevElement;
    }
    assert.equal(list.activeKey, 'beta', 'ArrowDown advances activeKey to beta');
    const alpha2 = rowsById.get('alpha')!;
    const beta2 = rowsById.get('beta')!;
    assert.equal(alpha2.getAttribute('tabindex'), '-1', 'previous active row drops to tabindex="-1"');
    assert.equal(beta2.getAttribute('tabindex'), '0', 'new active row promotes to tabindex="0"');
    assert.strictEqual(doc.activeElement, beta2, 'roving ArrowDown focuses new active row');

    // Disabling the list forces all rows (including active beta) to tabindex="-1", and re-enabling restores "0".
    list.disabled = true;
    list.attributeChangedCallback('disabled', null, '');
    assert.equal(rowsById.get('beta')!.getAttribute('tabindex'), '-1', 'disabled list forces active row to tabindex="-1"');
    list.disabled = false;
    list.attributeChangedCallback('disabled', '', null);
    assert.equal(rowsById.get('beta')!.getAttribute('tabindex'), '0', 're-enabling list restores active row tabindex="0"');
    assert.equal(rowsById.get('gamma')!.getAttribute('tabindex'), '-1', 'disabled item stays tabindex="-1"');

    list.disconnectedCallback();
  });
});
