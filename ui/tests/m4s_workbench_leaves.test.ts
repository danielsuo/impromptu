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

    // Zero redundant <imp-dot> wrapper (<imp-badge variant="dot"> already ships per ui/SPEC.md:1547).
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
