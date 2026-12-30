/**
 * Unit, structural, CSS-hygiene, lazy-asset, budget, and pure behavioral tests for
 * `<imp-diff-view>` (`ui/components/diff_view.{ts,css}`) and paired C/Lean tokenization
 * in `clients/web/components/code_block.ts` (`clients/web/SPEC.md` §§1.2, 7.3 #59).
 */

import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { existsSync, readFileSync, readdirSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, join, resolve } from 'node:path';
import { performance } from 'node:perf_hooks';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

registerHooks({
  resolve(spec, ctx, next) {
    if (ctx.parentURL?.startsWith('file:') && spec.startsWith('.')) {
      const base = dirname(fileURLToPath(ctx.parentURL));
      const stem = spec.endsWith('.js') ? spec.slice(0, -3) : spec;
      const tsPath = resolve(base, `${stem}.ts`);
      if (!existsSync(resolve(base, spec)) && existsSync(tsPath)) {
        return next(pathToFileURL(tsPath).href, ctx);
      }
    }
    return next(spec, ctx);
  },
});

if (typeof (globalThis as Record<string, unknown>)['HTMLElement'] === 'undefined') {
  (globalThis as Record<string, unknown>)['HTMLElement'] = class {};
}

const {
  CONTEXT_EXPAND_ALL_MAX,
  CONTEXT_STEP_LINES,
  DEFAULT_CONTEXT_UNAVAILABLE_REASON,
  IMP_DIFF_VIEW_TAG,
  ImpDiffView,
  MAX_EXPANDED_LINE_BYTES,
  MAX_INTRALINE_CHARS,
  MAX_LINE_BYTES,
  MIN_INTRALINE_SIMILARITY,
  SPLIT_BREAKPOINT_PX,
  buildDiffRows,
  buildExpandDetail,
  computeIntralineSpans,
  defineDiffView,
  mergeTokensAndSpans,
  normalizeSpans,
  truncateUtf8Bytes,
} = await import('../components/diff_view.ts');
const { VIRTUALIZE_THRESHOLD, normalizeLanguage, tokenizeLine } = await import('../components/code_block.ts');
const { THEME_TOKEN_NAMES } = await import('../theme/index.ts');

import type { DiffGapRow, DiffViewHunk } from '../components/diff_view.ts';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const UI_DIR = resolve(TEST_DIR, '..');
const REPO_DIR = resolve(UI_DIR, '..', '..');
const MAX_MODULE_GZ = 12 * 1024;
const MAX_LLMS_BYTES = 16 * 1024;

function strippedGzipBytes(filePath: string, kind: 'js' | 'css'): number {
  const fn = kind === 'css' ? 'minify_css(s).encode("utf-8")' : 'minify_js_bytes(s)';
  const out = execFileSync(
    'python3',
    [
      '-c',
      `import gzip, pathlib, sys; sys.path.insert(0, sys.argv[1]); from _js_minify import minify_css, minify_js_bytes; ` +
        `s = pathlib.Path(sys.argv[2]).read_text(encoding="utf-8"); ` +
        `print(len(gzip.compress(${fn}, compresslevel=9, mtime=0)))`,
      join(REPO_DIR, 'tools', 'verify'),
      filePath,
    ],
    { encoding: 'utf8' },
  ).trim();
  return Number(out);
}

function collectThemeTokens(): Set<string> {
  const out = new Set<string>();
  const dirs = [join(UI_DIR, 'theme'), join(UI_DIR, 'theme', 'themes')];
  for (const dir of dirs) {
    for (const name of readdirSync(dir)) {
      if (!name.endsWith('.css')) continue;
      const raw = readFileSync(join(dir, name), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
      for (const m of raw.matchAll(/(--imp-[a-z0-9-]+)\s*:/g)) out.add(m[1]!);
      for (const m of raw.matchAll(/@property\s+(--imp-[a-z0-9-]+)\b/g)) out.add(m[1]!);
    }
  }
  for (const tok of THEME_TOKEN_NAMES) out.add(tok);
  return out;
}

const stripComments = (s: string): string =>
  s.replace(/\/\*[\s\S]*?\*\//g, '').replace(/(^|[^:])\/\/.*$/gm, '$1');

describe('<imp-diff-view> structural, CSS, budget & lazy-packaging invariants', () => {
  it('stays domain-free, Light-DOM, erasable TS, with zero fetch/unsafe sinks/raw colors', () => {
    assert.equal(IMP_DIFF_VIEW_TAG, 'imp-diff-view');
    assert.equal(typeof ImpDiffView, 'function');
    assert.equal(typeof defineDiffView, 'function');
    assert.equal(SPLIT_BREAKPOINT_PX, 1024);
    assert.equal(MAX_INTRALINE_CHARS, 2000);
    assert.equal(MIN_INTRALINE_SIMILARITY, 0.25);
    assert.equal(MAX_LINE_BYTES, 4096);
    assert.equal(MAX_EXPANDED_LINE_BYTES, 131_072);
    assert.equal(CONTEXT_STEP_LINES, 20);
    assert.equal(CONTEXT_EXPAND_ALL_MAX, 200);
    assert.equal(VIRTUALIZE_THRESHOLD, 500);
    assert.equal(DEFAULT_CONTEXT_UNAVAILABLE_REASON, 'Context unavailable in patch bundle');

    const domainRe = /\b(session|sessions|agent|agents|channel|channels|kanban|swarm|tmux|pane_id|board_id|flywheel|workbench|waiting:)\b/i;
    for (const rel of [
      'components/diff_view.ts',
      'gallery/fixtures/diff_view.fixture.ts',
    ]) {
      const raw = readFileSync(join(UI_DIR, rel), 'utf8');
      const code = stripComments(raw);
      assert.equal(/attachShadow|shadowRoot/.test(code), false, `${rel}: no Shadow DOM`);
      assert.equal(/\b(innerHTML|outerHTML|insertAdjacentHTML|eval)\b|new\s+Function/.test(code), false, `${rel}: no unsafe HTML/eval`);
      assert.equal(/\bfetch\s*\(|\/api\//.test(code), false, `${rel}: no fetch or /api/ calls`);
      assert.equal(/@ts-(ignore|expect-error|nocheck)/.test(raw), false, `${rel}: no @ts-*`);
      assert.equal(/(?::\s*any\b|\bas\s+any\b|<any>)/.test(code), false, `${rel}: no any`);
      assert.equal(domainRe.test(code), false, `${rel}: no domain literals`);
      assert.equal(/#[0-9a-fA-F]{3,8}\b|\b(?:rgb|rgba|hsl|hsla|oklch)\s*\(/.test(code), false, `${rel}: no raw colors`);
    }

    const ts = readFileSync(join(UI_DIR, 'components', 'diff_view.ts'), 'utf8');
    for (const m of ts.matchAll(/from\s+['"]([^'"]+)['"]/g)) {
      assert.match(m[1]!, /^\.\.?\/(?:core\/)?[a-z0-9_]+$/, `unexpected import specifier: ${m[1]}`);
    }
  });

  it('enforces @layer components, donut @scope, logical CSS, semantic --imp-* tokens, and zero !important', () => {
    const raw = readFileSync(join(UI_DIR, 'components', 'diff_view.css'), 'utf8');
    const css = raw.replace(/\/\*[\s\S]*?\*\//g, '');
    const noStrings = css.replace(/"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'/g, '""');
    assert.match(css, /@layer\s+components\s*\{/);
    assert.match(css, /@scope\s*\(imp-diff-view\)\s+to\s+\(\[data-part='annotation-body'\]\)/);
    assert.equal(css.includes('!important'), false, 'diff_view.css must not use !important');
    assert.equal(/#[0-9a-fA-F]{3,8}\b|\b(?:rgb|rgba|hsl|hsla|oklch|hwb|lab|lch)\s*\(/.test(noStrings), false, 'no raw colors');
    assert.equal(/transition\s*:\s*all\b|transition-property\s*:\s*all\b/.test(noStrings), false, 'no transition: all');
    assert.equal(css.includes('@media (forced-colors: active)'), true);
    assert.equal(css.includes('@media (prefers-reduced-motion: reduce)'), true);
    assert.equal(css.includes('@media (any-pointer: coarse)'), true);
    assert.equal(css.includes('tabular-nums'), true);
    assert.equal(css.includes('user-select: none'), true);

    const physRe = /(?<![-\w])(?:(?:margin|padding|inset)-(?:top|right|bottom|left)|border-(?:top|right|bottom|left)(?:-(?:width|style|color))?|border-(?:top|bottom)-(?:left|right)-radius|(?:top|right|bottom|left|width|height|min-width|min-height|max-width|max-height))\s*:|(?<![-\w])(?:text-align|float|clear)\s*:\s*(?:left|right)\b/gi;
    assert.deepEqual([...noStrings.matchAll(physRe)].map((m) => m[0]), [], 'no physical CSS properties');

    const themeTokens = collectThemeTokens();
    const unknown: string[] = [];
    for (const m of noStrings.matchAll(/var\(\s*(--[A-Za-z0-9_-]+)/g)) {
      const tok = m[1]!;
      if (!tok.startsWith('--_') && !themeTokens.has(tok)) unknown.push(tok);
    }
    assert.deepEqual(unknown, [], `undefined CSS tokens: ${unknown.join(', ')}`);
  });

  it('meets <= 12 KiB stripped-gz JS/CSS budgets, <= 16 KiB llms.txt, CEM parity, and zero eager shell imports', () => {
    const jsGz = strippedGzipBytes(join(UI_DIR, 'components', 'dist', 'diff_view.js'), 'js');
    const cssGz = strippedGzipBytes(join(UI_DIR, 'components', 'diff_view.css'), 'css');
    const cbGz = strippedGzipBytes(join(UI_DIR, 'components', 'dist', 'code_block.js'), 'js');
    assert.ok(jsGz > 0 && jsGz <= MAX_MODULE_GZ, `diff_view.js stripped-gz ${jsGz}B > ${MAX_MODULE_GZ}B`);
    assert.ok(cssGz > 0 && cssGz <= MAX_MODULE_GZ, `diff_view.css stripped-gz ${cssGz}B > ${MAX_MODULE_GZ}B`);
    assert.ok(cbGz > 0 && cbGz <= MAX_MODULE_GZ, `code_block.js stripped-gz ${cbGz}B > ${MAX_MODULE_GZ}B`);

    const manifest = JSON.parse(readFileSync(join(UI_DIR, 'dist', 'asset_manifest.json'), 'utf8')) as {
      assets: Record<string, { bytes: number; gzip_bytes: number }>;
    };
    const embedded = readFileSync(join(UI_DIR, 'dist', 'embedded_assets.in'), 'utf8');
    for (const key of ['ui/components/diff_view.js', 'ui/components/diff_view.css']) {
      assert.ok(manifest.assets[key], `missing ${key} in asset_manifest.json`);
      assert.ok(embedded.includes(`"${key}"`), `missing ${key} in embedded_assets.in`);
    }
    for (const key of Object.keys(manifest.assets)) {
      assert.ok(!key.includes('gallery') && !key.includes('fixture'), `fixture leaked: ${key}`);
    }

    // Zero eager references from shell.html, shell.js, or any sibling component.
    assert.equal(readFileSync(join(UI_DIR, 'dist', 'shell.html'), 'utf8').includes('diff_view'), false);
    for (const name of readdirSync(join(UI_DIR, 'components', 'dist'))) {
      if (!name.endsWith('.js') || name === 'diff_view.js') continue;
      const src = readFileSync(join(UI_DIR, 'components', 'dist', name), 'utf8');
      assert.equal(src.includes('diff_view'), false, `${name} must not import lazy diff_view`);
    }

    const llms = readFileSync(join(UI_DIR, 'dist', 'llms.txt'), 'utf8');
    assert.ok(Buffer.byteLength(llms, 'utf8') <= MAX_LLMS_BYTES, 'llms.txt exceeds 16 KiB');
    const line = llms.split('\n').find((l) => l.startsWith('- `<imp-diff-view>` '));
    assert.ok(line, 'llms.txt missing <imp-diff-view>');
    for (const ev of ['imp-comment-open', 'imp-context-expand', 'imp-hunk-focus', 'imp-line-expand', 'imp-line-select']) {
      assert.ok(line.includes(ev), `llms.txt missing event ${ev}: ${line}`);
    }
    for (const cmd of [
      'diff_view.copy',
      'diff_view.expand_context',
      'diff_view.focus_hunk',
      'diff_view.open_comment',
      'diff_view.select_lines',
      'diff_view.set_mode',
      'diff_view.set_options',
    ]) {
      assert.ok(line.includes(cmd), `llms.txt missing command ${cmd}: ${line}`);
    }

    const cssCount = readdirSync(join(UI_DIR, 'components')).filter((n) => n.endsWith('.css')).length;
    assert.equal(cssCount, 56);
    assert.ok(readFileSync(join(UI_DIR, 'README.md'), 'utf8').includes(`${cssCount} Light-DOM`));
    assert.ok(readFileSync(join(REPO_DIR, 'clients', 'mobile', 'scripts', 'sync_web.sh'), 'utf8').includes('ui/components/diff_view.css'));
  });
});

describe('<imp-diff-view> pure helpers & C/Lean tokenization', () => {
  it('truncates UTF-8 strings accurately without splitting multi-byte chars or surrogate pairs', () => {
    assert.deepEqual(truncateUtf8Bytes('hello', 4096), { text: 'hello', truncated: false, byteLength: 5 });
    assert.deepEqual(truncateUtf8Bytes('a'.repeat(4096), 4096), {
      text: 'a'.repeat(4096),
      truncated: false,
      byteLength: 4096,
    });
    const over = truncateUtf8Bytes('a'.repeat(4097), 4096);
    assert.equal(over.truncated, true);
    assert.equal(over.text.length, 4096);
    assert.equal(over.byteLength, 4097);

    // 2-byte ('é'), 3-byte ('→'), 4-byte surrogate pair ('𝄞').
    const mixed = 'aé→𝄞z'; // 1 + 2 + 3 + 4 + 1 = 11 bytes
    assert.equal(truncateUtf8Bytes(mixed, 20).byteLength, 11);
    assert.deepEqual(truncateUtf8Bytes(mixed, 2), { text: 'a', truncated: true, byteLength: 11 });
    assert.deepEqual(truncateUtf8Bytes(mixed, 3), { text: 'aé', truncated: true, byteLength: 11 });
    assert.deepEqual(truncateUtf8Bytes(mixed, 5), { text: 'aé', truncated: true, byteLength: 11 });
    assert.deepEqual(truncateUtf8Bytes(mixed, 6), { text: 'aé→', truncated: true, byteLength: 11 });
    assert.deepEqual(truncateUtf8Bytes(mixed, 9), { text: 'aé→', truncated: true, byteLength: 11 });
    assert.deepEqual(truncateUtf8Bytes(mixed, 10), { text: 'aé→𝄞', truncated: true, byteLength: 11 });
    assert.deepEqual(truncateUtf8Bytes(mixed, 0), { text: '', truncated: true, byteLength: 11 });
    assert.deepEqual(truncateUtf8Bytes(mixed, Number.NaN), { text: '', truncated: true, byteLength: 11 });

    // Multi-byte line whose UTF-16 length < 4096 still truncates at 4096 UTF-8 bytes.
    const arrows = '→'.repeat(1500); // 4500 bytes, 1500 UTF-16 code units
    const cutArrows = truncateUtf8Bytes(arrows, MAX_LINE_BYTES);
    assert.equal(cutArrows.truncated, true);
    assert.equal(cutArrows.byteLength, 4500);
    assert.equal(cutArrows.text.length, Math.floor(4096 / 3));
    assert.ok(Buffer.byteLength(cutArrows.text, 'utf8') <= MAX_LINE_BYTES);
  });

  it('computes bounded intra-line word/token spans and skips > 2,000 chars, < 0.25 similarity, and huge LCS grids', () => {
    const oldLine = 'export const DEFAULT_LIMIT = 64;';
    const newLine = 'export const DEFAULT_LIMIT = 128;';
    const pair = computeIntralineSpans(oldLine, newLine);
    assert.ok(pair);
    assert.deepEqual(pair.oldSpans.map((s) => oldLine.slice(s.start, s.end)), ['64']);
    assert.deepEqual(pair.newSpans.map((s) => newLine.slice(s.start, s.end)), ['128']);

    // Identical, empty, and pure-whitespace lines skip.
    assert.equal(computeIntralineSpans(oldLine, oldLine), null);
    assert.equal(computeIntralineSpans('', newLine), null);
    assert.equal(computeIntralineSpans('  ', '    '), null);

    // Whitespace-only delta respected vs ignored.
    const wsPair = computeIntralineSpans('  const x = 1;', '    const x = 1;', false);
    assert.ok(wsPair);
    assert.equal(computeIntralineSpans('  const x = 1;', '    const x = 1;', true), null);

    // Exact 0.25 similarity boundary: 1 shared of 4+4 non-ws tokens => 2*1/8 = 0.25 (kept);
    // 1 shared of 5+5 => 2*1/10 = 0.20 (skipped).
    assert.ok(computeIntralineSpans('keep a1 a2 a3', 'keep b1 b2 b3'));
    assert.equal(computeIntralineSpans('keep a1 a2 a3 a4', 'keep b1 b2 b3 b4'), null);
    // Reversed tokens pass multiset upper bound (1.0) but fail ordered LCS Dice (2*1/10 = 0.20).
    assert.equal(computeIntralineSpans('t1 t2 t3 t4 t5', 't5 t4 t3 t2 t1'), null);

    // Exact 2,000-char boundary kept; 2,001+ skipped in O(1).
    const prefix = 'x'.repeat(1996);
    assert.ok(computeIntralineSpans(`${prefix} old`, `${prefix} new`));
    assert.equal(computeIntralineSpans(`${prefix} old!`, `${prefix} new`), null);
    const hugeA = 'alpha '.repeat(50_000) + '1';
    const hugeB = 'alpha '.repeat(50_000) + '2';
    const t0 = performance.now();
    assert.equal(computeIntralineSpans(hugeA, hugeB), null);
    assert.ok(performance.now() - t0 < 25, 'expected O(1) skip on oversized pair');

    // LCS grid > 65,536 cells (<= 2,000 chars, ~300 alternating tokens) skips without jank.
    const gridA = 'a' + ' x y'.repeat(140) + ' z';
    const gridB = 'b' + ' y x'.repeat(140) + ' w';
    assert.ok(gridA.length <= MAX_INTRALINE_CHARS && gridB.length <= MAX_INTRALINE_CHARS);
    assert.equal(computeIntralineSpans(gridA, gridB), null);
  });

  it('normalizes spans safely (clamping, surrogate pairs, equal/changed/highlight flags) and merges syntax tokens losslessly', () => {
    assert.deepEqual(
      normalizeSpans('a𝄞bc', [
        { start: 2, end: 2 }, // empty inside surrogate pair stays dropped
        { start: 0, end: 1, kind: 'equal' },
        { start: 0, end: 1, changed: false },
        { start: 0, end: 1, highlight: false },
        { start: Number.NaN, end: 3 },
        { start: 2, end: 3 }, // expands to full surrogate pair [1, 3]
        { start: 3, end: 99 }, // merges and clamps to [1, 5]
      ]),
      [{ start: 1, end: 5 }],
    );

    const line = 'const limit = 128;';
    const toks = tokenizeLine(line, 'ts');
    const runs = mergeTokensAndSpans(line, toks, [{ start: 14, end: 17 }]);
    assert.equal(runs.flatMap((r) => r.tokens.map((t) => t.text)).join(''), line);
    assert.deepEqual(
      runs.filter((r) => r.changed).map((r) => r.tokens.map((t) => t.text).join('')),
      ['128'],
    );
    // Span cutting mid-token preserves token kind and exact concatenation.
    const mid = mergeTokensAndSpans(line, toks, [{ start: 2, end: 8 }]);
    assert.equal(mid.flatMap((r) => r.tokens.map((t) => t.text)).join(''), line);
    assert.equal(mid.filter((r) => r.changed)[0]?.tokens[0]?.kind, 'kw');
  });

  it('builds unified/split rows, hunk gaps, expand payloads, ignore-whitespace, and anchored annotations', () => {
    const hunks: DiffViewHunk[] = [
      {
        hunk_id: 'h:1',
        old_start: 12,
        old_count: 3,
        new_start: 12,
        new_count: 4,
        header_symbol: 'fn alpha',
        lines: [
          { kind: 'context', old_line: 12, new_line: 12, text: 'fn alpha() {' },
          { kind: 'del', old_line: 13, text: '  let x = 1;' },
          { kind: 'add', new_line: 13, text: '    let x = 1;' },
          { kind: 'add', new_line: 14, text: '  let y = 2;' },
          { kind: 'context', old_line: 14, new_line: 15, text: '}' },
        ],
      },
      {
        hunk_id: 'h:2',
        old_start: 60,
        old_count: 1,
        new_start: 61,
        new_count: 1,
        lines: [
          { kind: 'del', old_line: 60, text: '  a' },
          { kind: 'add', new_line: 61, text: '    a' },
        ],
      },
      {
        hunk_id: 'h:3',
        old_start: 300,
        old_count: 1,
        new_start: 301,
        new_count: 1,
        lines: [{ kind: 'context', text: 'end' }], // implicit line numbers
      },
    ];

    const uni = buildDiffRows(hunks, {
      mode: 'unified',
      totalOldLines: 330,
      totalNewLines: 331,
      annotations: [
        { id: 'a-line', hunk_id: 'h:1', side: 'new', line: 14 },
        { id: 'a-line', hunk_id: 'h:1', side: 'new', line: 12 }, // deduped
        { id: 'a-hunk', hunk_id: 'h:2' },
        { id: 'a-loose', hunk_id: 'h:missing', side: 'new', line: 999 },
      ],
    });
    const gaps = uni.filter((r): r is DiffGapRow => r.type === 'gap');
    assert.equal(gaps.length, 4);
    // Leading 11-line gap: Expand all only.
    assert.deepEqual([gaps[0]!.count, gaps[0]!.can.below, gaps[0]!.can.above, gaps[0]!.can.all], [11, false, false, true]);
    // Middle 45-line gap: +20 below, +20 above, Expand all.
    assert.deepEqual([gaps[1]!.count, gaps[1]!.can.below, gaps[1]!.can.above, gaps[1]!.can.all], [45, true, true, true]);
    // Large 239-line gap (> 200): +20 below & +20 above, no Expand all.
    assert.deepEqual([gaps[2]!.count, gaps[2]!.can.below, gaps[2]!.can.above, gaps[2]!.can.all], [239, true, true, false]);
    // Trailing 30-line gap: +20 below & Expand all, no +20 above.
    assert.deepEqual([gaps[3]!.count, gaps[3]!.can.below, gaps[3]!.can.above, gaps[3]!.can.all], [30, true, false, true]);

    const below = buildExpandDetail(gaps[1]!, 'below');
    assert.deepEqual([below.old_start, below.old_end, below.new_start, below.new_end, below.hunk_id, below.count], [15, 34, 16, 35, 'h:1', 20]);
    const above = buildExpandDetail(gaps[1]!, 'above');
    assert.deepEqual([above.old_start, above.old_end, above.new_start, above.new_end, above.hunk_id, above.count], [40, 59, 41, 60, 'h:2', 20]);
    const all = buildExpandDetail(gaps[1]!, 'all');
    assert.deepEqual([all.old_start, all.old_end, all.new_start, all.new_end, all.count], [15, 59, 16, 60, 45]);

    const annKeys = uni.filter((r) => r.type === 'annotation').map((r) => r.key);
    assert.deepEqual(annKeys, ['a:a-line', 'a:a-hunk', 'a:a-loose']);
    const line14Idx = uni.findIndex((r) => r.type === 'unified' && r.n?.nl === 14);
    assert.equal(uni[line14Idx + 1]?.key, 'a:a-line');
    const h2Idx = uni.findIndex((r) => r.key === 'h:h:2');
    assert.equal(uni[h2Idx + 1]?.key, 'a:a-hunk');
    const last = uni.at(-1)!;
    assert.ok(last.type === 'annotation' && last.loose);

    // Split pairs del/add on the same row and leaves unpaired add with null old cell.
    const split = buildDiffRows(hunks, { mode: 'split' });
    const h1Split = split.filter((r) => r.type === 'split' && r.hid === 'h:1');
    assert.equal(h1Split.length, 4);
    assert.ok(h1Split[1]!.type === 'split' && h1Split[1]!.o?.kind === 'del' && h1Split[1]!.n?.kind === 'add');
    assert.ok(h1Split[2]!.type === 'split' && h1Split[2]!.o === null && h1Split[2]!.n?.kind === 'add');

    // ignoreWhitespace collapses whitespace-only pair and marks h:2 ws-only.
    const iw = buildDiffRows(hunks, { mode: 'unified', ignoreWhitespace: true });
    const h2Header = iw.find((r) => r.type === 'hunk' && r.hid === 'h:2');
    assert.ok(h2Header?.type === 'hunk' && h2Header.ws === true);
    const h2Lines = iw.filter((r) => r.type === 'unified' && r.hid === 'h:2');
    assert.equal(h2Lines.length, 1);
    assert.ok(h2Lines[0]!.type === 'unified' && h2Lines[0]!.n?.kind === 'context' && h2Lines[0]!.n.ws === true);

    // Pure insertion at file start (@@ -0,0 +1,2 @@) emits no spurious leading gap, and duplicate hunk_ids get unique keys.
    const addOnly: DiffViewHunk[] = [
      { hunk_id: 'h:dup', old_start: 0, old_count: 0, new_start: 1, new_count: 1, lines: [{ kind: 'add', text: 'x' }] },
      { hunk_id: 'h:dup', old_start: 0, old_count: 0, new_start: 2, new_count: 1, lines: [{ kind: 'add', text: 'y' }] },
    ];
    const addRows = buildDiffRows(addOnly, { mode: 'unified' });
    assert.equal(addRows.some((r) => r.type === 'gap'), false);
    assert.equal(new Set(addRows.map((r) => r.key)).size, addRows.length);
  });

  it('tokenizes C and Lean snippets losslessly in code_block.ts', () => {
    for (const alias of ['c', 'h', 'cc', 'cpp', 'hpp']) assert.equal(normalizeLanguage(alias), 'c');
    for (const alias of ['lean', 'lean4']) assert.equal(normalizeLanguage(alias), 'lean');

    const cLines = [
      '  #include <stdint.h>',
      'static inline uint32_t add(uint32_t a, uint32_t b) { return a + b; } // sum',
    ];
    for (const l of cLines) {
      const toks = tokenizeLine(l, 'c');
      assert.equal(toks.map((t) => t.text).join(''), l);
    }
    assert.ok(tokenizeLine(cLines[0]!, 'c').some((t) => t.kind === 'meta' && t.text === '#include'));
    const cToks = tokenizeLine(cLines[1]!, 'c');
    assert.ok(cToks.some((t) => t.kind === 'kw' && t.text === 'uint32_t'));
    assert.ok(cToks.some((t) => t.kind === 'cmt' && t.text === '// sum'));

    const leanLine = "@[simp] theorem add_zero' (n : Nat) : n + 0 = n := by /- ok -/ rfl -- done";
    const leanToks = tokenizeLine(leanLine, 'lean');
    assert.equal(leanToks.map((t) => t.text).join(''), leanLine);
    assert.ok(leanToks.some((t) => t.kind === 'meta' && t.text === '@[simp]'));
    assert.ok(leanToks.some((t) => t.kind === 'kw' && t.text === 'theorem'));
    assert.ok(leanToks.some((t) => t.kind === 'kw' && t.text === 'by'));
    assert.ok(leanToks.some((t) => t.kind === 'cmt' && t.text === '/- ok -/'));
    assert.ok(leanToks.some((t) => t.kind === 'cmt' && t.text === '-- done'));
    assert.equal(leanToks.some((t) => t.kind === 'str'), false, "primed identifier add_zero' must not start a string");
  });
});
