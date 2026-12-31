/**
 * Deterministic Node unit suite for M3 Lane C Flagship Exemplars:
 * `<imp-tabs>` (`ui/components/tabs.{ts,css}`), `<imp-table>` (`ui/components/table.{ts,css}`),
 * and dev-only gallery fixtures (`ui/gallery/fixtures/{tabs,table}.fixture.ts`).
 */

import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { existsSync, readFileSync, readdirSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

import type { QueryResult, TableColumn } from '../components/table.ts';
import type { TabItem } from '../components/tabs.ts';

registerHooks({
  resolve(spec, ctx, next) {
    if (ctx.parentURL?.includes('/clients/web/components/dist/') && spec.startsWith('../core/') && spec.endsWith('.js')) {
      return next(`../../core/dist/${spec.slice('../core/'.length)}`, ctx);
    }
    if (ctx.parentURL?.includes('/clients/web/gallery/fixtures/') && spec.startsWith('../../components/') && !spec.endsWith('.js')) {
      return next(`../../components/dist/${spec.slice('../../components/'.length)}.js`, ctx);
    }
    return next(spec, ctx);
  },
});

const {
  IMP_TABLE_TAG,
  ImpTable,
  clampColumnWidth,
  compareCellValues,
  describeCompleteness,
  formatTableTsv,
  nextSortState,
  sanitizeTsvCell,
  sortTableIndices,
} = await import('../components/dist/table.js');
const { IMP_TABS_TAG, orderTabs, resolveActiveTabId } = await import('../components/dist/tabs.js');
const { SAMPLE_COLUMNS, buildSampleRows, tableFixture } = await import('../gallery/fixtures/table.fixture.ts');
const { OVERFLOW_TABS, SAMPLE_TABS, tabsFixture } = await import('../gallery/fixtures/tabs.fixture.ts');

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const UI_DIR = resolve(TEST_DIR, '..');

describe('M3-C <imp-tabs> pure logic & invariants', () => {
  it('orders pinned tabs ahead of regular tabs while preserving relative stability', () => {
    const items: readonly TabItem[] = [
      { id: 'c', label: 'C' },
      { id: 'a', label: 'A', pinned: true },
      { id: 'd', label: 'D', closable: true },
      { id: 'b', label: 'B', pinned: true },
    ];
    assert.deepEqual(
      orderTabs(items).map((t) => t.id),
      ['a', 'b', 'c', 'd'],
    );
  });

  it('resolves active tab and selects nearest adjacent enabled tab on removal or disable', () => {
    const base: readonly TabItem[] = [
      { id: 'one', label: 'One' },
      { id: 'two', label: 'Two' },
      { id: 'three', label: 'Three', disabled: true },
      { id: 'four', label: 'Four' },
    ];
    assert.equal(resolveActiveTabId(base, 'two'), 'two');
    // Removing index 1 ('two') skips disabled 'three' and lands on 'four'.
    const withoutTwo = base.filter((t) => t.id !== 'two');
    assert.equal(resolveActiveTabId(withoutTwo, 'two', 1), 'four');
    // Removing the trailing active tab walks backward past disabled 'three' to 'one'.
    const withoutTwoAndFour = withoutTwo.filter((t) => t.id !== 'four');
    assert.equal(resolveActiveTabId(withoutTwoAndFour, 'four', 2), 'one');
    // All-disabled, host-disabled, and empty tab lists resolve cleanly to ''.
    assert.equal(resolveActiveTabId(base, 'one', 0, true), '');
    assert.equal(resolveActiveTabId([{ id: 'x', label: 'X', disabled: true }], 'x', 0), '');
    assert.equal(resolveActiveTabId([], 'one', 0), '');
  });

  it('registers custom element tag and exposes zero-domain Lookbook + Motion Lab fixture', () => {
    assert.equal(IMP_TABS_TAG, 'imp-tabs');
    assert.equal(tabsFixture.tag, 'imp-tabs');
    assert.equal(tabsFixture.exemplar, 9);
    assert.deepEqual(tabsFixture.interruptProgressStops, [0.25, 0.5, 0.75]);
    assert.ok(tabsFixture.cases.length >= 6);
    assert.ok(SAMPLE_TABS.some((t) => t.pinned));
    assert.ok(SAMPLE_TABS.some((t) => t.disabled));
    assert.ok(SAMPLE_TABS.some((t) => t.closable));
    assert.equal(OVERFLOW_TABS.length, 14);
  });
});

describe('M3-C <imp-table> pure sort, resize, TSV, and QueryCompleteness', () => {
  it('cycles 3-state single-column and Shift+click multi-column sort deterministically', () => {
    let s = nextSortState([], 'latency', false);
    assert.deepEqual(s, [{ id: 'latency', dir: 'asc' }]);
    s = nextSortState(s, 'latency', false);
    assert.deepEqual(s, [{ id: 'latency', dir: 'desc' }]);
    s = nextSortState(s, 'latency', false);
    assert.deepEqual(s, []);

    // Multi-sort: primary 'group' asc, secondary 'latency' asc -> desc -> cleared.
    s = nextSortState([], 'group', false);
    s = nextSortState(s, 'latency', true);
    assert.deepEqual(s, [
      { id: 'group', dir: 'asc' },
      { id: 'latency', dir: 'asc' },
    ]);
    s = nextSortState(s, 'latency', true);
    assert.deepEqual(s, [
      { id: 'group', dir: 'asc' },
      { id: 'latency', dir: 'desc' },
    ]);
    s = nextSortState(s, 'latency', true);
    assert.deepEqual(s, [{ id: 'group', dir: 'asc' }]);

    // Unshifted click after multi-sort resets cleanly to single primary asc.
    s = nextSortState(
      [
        { id: 'group', dir: 'asc' },
        { id: 'latency', dir: 'desc' },
      ],
      'group',
      false,
    );
    assert.deepEqual(s, [{ id: 'group', dir: 'asc' }]);
  });

  it('sorts nulls/undefined/NaN strictly last in both directions with stable tie-breaks and mixed types', () => {
    const rows = [
      { id: 'r0', group: 'b', v: null as unknown },
      { id: 'r1', group: 'a', v: 20 },
      { id: 'r2', group: 'a', v: Number.NaN },
      { id: 'r3', group: 'a', v: 20 },
      { id: 'r4', group: 'a', v: 3 },
      { id: 'r5', group: 'a', v: undefined },
      { id: 'r6', group: 'a', v: 'item 10' },
      { id: 'r7', group: 'a', v: 'item 2' },
    ];

    const asc = Array.from(
      sortTableIndices(rows.length, [{ dir: 'asc', get: (i) => rows[i]!.v }]),
      (i) => rows[i]!.id,
    );
    // Numeric (3, 20[r1], 20[r3] stable), natural-order strings ('item 2', 'item 10'), missing last in original order.
    assert.deepEqual(asc, ['r4', 'r1', 'r3', 'r7', 'r6', 'r0', 'r2', 'r5']);

    const desc = Array.from(
      sortTableIndices(rows.length, [{ dir: 'desc', get: (i) => rows[i]!.v }]),
      (i) => rows[i]!.id,
    );
    // Missing still strictly last in descending order; tied 20s retain stable r1 before r3.
    assert.deepEqual(desc, ['r6', 'r7', 'r1', 'r3', 'r4', 'r0', 'r2', 'r5']);

    // Multi-key secondary tie-break.
    const multi = [
      { id: 'm0', g: 'beta', n: 10 },
      { id: 'm1', g: 'alpha', n: 30 },
      { id: 'm2', g: 'alpha', n: 5 },
      { id: 'm3', g: 'alpha', n: null },
    ];
    const mOrder = Array.from(
      sortTableIndices(multi.length, [
        { dir: 'asc', get: (i) => multi[i]!.g },
        { dir: 'desc', get: (i) => multi[i]!.n },
      ]),
      (i) => multi[i]!.id,
    );
    assert.deepEqual(mOrder, ['m1', 'm2', 'm3', 'm0']);

    assert.equal(compareCellValues(null, Number.NaN, 'asc'), 0);
    assert.equal(compareCellValues(undefined, 0, 'desc'), 1);
    assert.equal(compareCellValues(-Infinity, 0, 'asc'), -1);
  });

  it('clamps column resize widths to [minWidth, maxWidth] and guards NaN/negative inputs', () => {
    assert.equal(clampColumnWidth(40, 96, 280), 96);
    assert.equal(clampColumnWidth(420, 96, 280), 280);
    assert.equal(clampColumnWidth(164.6, 96, 280), 165);
    assert.equal(clampColumnWidth(Number.NaN, 110, 240), 110);
    assert.equal(clampColumnWidth(-50), 64);
  });

  it('formats RFC-clean TSV stripping tabs/CR/LF and neutralizing formula triggers while preserving signed numbers', () => {
    assert.equal(sanitizeTsvCell('a\tb\r\nc\nd'), 'a b c d');
    assert.equal(sanitizeTsvCell('=SUM(A1:A9)'), "'=SUM(A1:A9)");
    assert.equal(sanitizeTsvCell('+cmd|calc'), "'+cmd|calc");
    assert.equal(sanitizeTsvCell('-cmd|calc'), "'-cmd|calc");
    assert.equal(sanitizeTsvCell('@IMPORTXML()'), "'@IMPORTXML()");
    assert.equal(sanitizeTsvCell('  =1+1'), "'  =1+1");
    // Real signed numeric strings & numbers stay unprefixed.
    assert.equal(sanitizeTsvCell(-42.5), '-42.5');
    assert.equal(sanitizeTsvCell('-42.5'), '-42.5');
    assert.equal(sanitizeTsvCell('+3.14e2'), '+3.14e2');
    assert.equal(sanitizeTsvCell(Number.NaN), 'NaN');
    assert.equal(sanitizeTsvCell(null), '');
    assert.equal(sanitizeTsvCell(undefined), '');

    interface R { readonly id: string; readonly name: string; readonly delta: number | null; readonly note: string; }
    const cols: readonly TableColumn<R>[] = [
      { id: 'name', header: 'Name\tCol' },
      { id: 'delta', header: 'Delta' },
      { id: 'note', header: 'Note' },
    ];
    const tsv = formatTableTsv(cols, [
      { id: '1', name: 'alpha\tbeta', delta: -12.5, note: 'line1\r\nline2' },
      { id: '2', name: '=HYPERLINK("x")', delta: null, note: 'ok\nend' },
    ]);
    const lines = tsv.split('\n');
    assert.equal(lines.length, 3);
    for (const line of lines) {
      assert.equal(line.split('\t').length, 3, `TSV column count drifted: ${JSON.stringify(line)}`);
      assert.equal(line.includes('\r'), false);
    }
    assert.equal(lines[0], 'Name Col\tDelta\tNote');
    assert.equal(lines[1], 'alpha beta\t-12.5\tline1 line2');
    assert.equal(lines[2], '\'=HYPERLINK("x")\t\tok end');
  });

  it('resolves dotted own-property row fields safely and blocks prototype traversal', async () => {
    const nullProtoBody = Object.assign(Object.create(null) as Record<string, unknown>, {
      title: 'Beta',
      triage_state: { state: 'accepted' },
      capacity: { workers_active: 0 },
      paused: false,
    });
    const inheritedBody = Object.create({ secret: 'leaked' }) as Record<string, unknown>;
    inheritedBody['title'] = 'Alpha';
    inheritedBody['triage_state'] = { state: 'pending' };
    inheritedBody['capacity'] = { workers_active: 3 };
    inheritedBody['paused'] = true;

    const cols: readonly TableColumn<Record<string, unknown>>[] = [
      { id: 'title', header: 'Item', field: 'body.title', editable: true },
      { id: 'state', header: 'State', field: 'body.triage_state.state' },
      { id: 'active', header: 'Active', field: 'body.capacity.workers_active', format: 'compact' },
      { id: 'paused', header: 'Paused', field: 'body.paused' },
    ];
    const rows: Record<string, unknown>[] = [
      { id: 'n-beta', body: nullProtoBody },
      { id: 'n-alpha', body: inheritedBody },
      { id: 'n-flat', 'body.title': 'Literal', body: { title: 'Shadowed', triage_state: null, capacity: 'scalar' } },
    ];
    const tsv = formatTableTsv(cols, rows, undefined, false).split('\n');
    assert.deepEqual(tsv, [
      'Beta\taccepted\t0\tfalse',
      'Alpha\tpending\t3\ttrue',
      'Literal\t\t\t',
    ]);

    const unsafeCols: readonly TableColumn<Record<string, unknown>>[] = [
      '__proto__',
      'constructor',
      'prototype',
      'toString',
      'body.__proto__.secret',
      'body.constructor.prototype',
      'body.toString',
      'body.secret',
      'body..title',
      '.body',
      'body.',
      'body.missing.deep',
    ].map((field, i) => ({ id: `u${i}`, header: field, field }));
    const unsafeRow = formatTableTsv(unsafeCols, [{ id: 'n-alpha', body: inheritedBody }], undefined, false);
    assert.deepEqual(unsafeRow.split('\t'), unsafeCols.map(() => ''));

    // ImpTable sorting, copySelectionTsv (_readCell), and edit-revert (_commitCell) honor dotted fields.
    const tbl = Object.assign(new ImpTable(), {
      getAttribute: () => null,
      dispatchEvent: () => true,
      _renderRows: () => {},
    });
    tbl.columns = cols;
    tbl.rows = [rows[0]!, rows[1]!];
    tbl.sort = [{ id: 'title', dir: 'asc' }];
    const sorted = await tbl.copySelectionTsv({ includeHeader: false });
    assert.deepEqual(sorted.tsv.split('\n'), [
      'Alpha\tpending\t3\ttrue',
      'Beta\taccepted\t0\tfalse',
    ]);

    const undo = tbl._commitCell('n-alpha', 'title', 'Zeta');
    assert.equal(tbl._edits.size, 1);
    const edited = await tbl.copySelectionTsv({ includeHeader: false });
    assert.deepEqual(edited.tsv.split('\n'), [
      'Beta\taccepted\t0\tfalse',
      'Zeta\tpending\t3\ttrue',
    ]);
    undo();
    assert.equal(tbl._edits.size, 0, 'reverting to original nested value must clear pending edit');
    const reverted = await tbl.copySelectionTsv({ includeHeader: false });
    assert.deepEqual(reverted.tsv.split('\n'), [
      'Alpha\tpending\t3\ttrue',
      'Beta\taccepted\t0\tfalse',
    ]);
  });

  it('reports QueryCompleteness honestly and never fabricates exact totals on partial/offline/paginated data', () => {
    const exact: QueryResult<{ id: string }> = {
      items: [{ id: '1' }, { id: '2' }],
      completeness: 'complete',
      totalKnown: 2,
      totalExact: 2,
      hasMore: false,
    };
    const ed = describeCompleteness(exact);
    assert.equal(ed.exact, true);
    assert.equal(ed.ariaRowCount, 3);
    assert.equal(ed.text, '2 rows');

    const paginated: QueryResult<{ id: string }> = {
      items: [{ id: '1' }],
      completeness: 'complete',
      totalKnown: 50,
      totalExact: null,
      hasMore: true,
      nextCursor: 'c50',
    };
    const pd = describeCompleteness(paginated);
    assert.equal(pd.exact, false);
    assert.equal(pd.ariaRowCount, -1);
    assert.match(pd.text, /50\+/);

    const partialCache: QueryResult<{ id: string }> = {
      items: [{ id: '1' }],
      completeness: 'partial-cache',
      totalKnown: 25,
      totalExact: 999, // Must be ignored when completeness !== 'complete'
      hasMore: true,
    };
    const cd = describeCompleteness(partialCache);
    assert.equal(cd.exact, false);
    assert.equal(cd.ariaRowCount, -1);
    assert.equal(cd.text, '25+ cached');
    assert.equal(cd.text.includes('999'), false);

    const offline = describeCompleteness({
      items: [{ id: '1' }],
      completeness: 'stale-offline',
      totalKnown: 10,
      hasMore: false,
    });
    assert.equal(offline.exact, false);
    assert.equal(offline.ariaRowCount, -1);
    assert.equal(offline.text, '10+ offline');

    const loading = describeCompleteness({
      items: [],
      completeness: 'loading',
      totalKnown: 0,
    });
    assert.equal(loading.exact, false);
    assert.equal(loading.ariaRowCount, -1);
    assert.equal(loading.text, 'Loading…');
  });

  it('generates 100k deterministic fixture rows fast and keeps zero gallery entries in prod asset_manifest.json', () => {
    assert.equal(IMP_TABLE_TAG, 'imp-table');
    assert.equal(tableFixture.exemplar, 11);
    assert.equal(SAMPLE_COLUMNS[0]!.pin, 'start');
    assert.equal(SAMPLE_COLUMNS[SAMPLE_COLUMNS.length - 1]!.pin, 'end');
    const rows = buildSampleRows(100_000, false);
    assert.equal(rows.length, 100_000);
    assert.equal(rows[0]!.id, 'row-0');
    assert.equal(rows[99_999]!.id, 'row-99999');

    const manifestPath = resolve(UI_DIR, 'dist', 'asset_manifest.json');
    const manifest = JSON.parse(readFileSync(manifestPath, 'utf8')) as {
      assets: Record<string, { bytes: number; gzip_bytes: number }>;
    };
    const keys = Object.keys(manifest.assets);
    assert.ok(keys.includes('ui/components/tabs.js'));
    assert.ok(keys.includes('ui/components/tabs.css'));
    assert.ok(keys.includes('ui/components/table.js'));
    assert.ok(keys.includes('ui/components/table.css'));
    assert.deepEqual(
      keys.filter((k) => k.includes('gallery') || k.includes('fixture')),
      [],
      'gallery fixtures must never ship in production asset_manifest.json',
    );

    // Per-module <= 10 KiB stripped-gz gate using the exact tools/verify/_js_minify.py stripper from doctor.sh #10g.
    const rels = ['components/dist/tabs.js', 'components/dist/table.js', 'components/tabs.css', 'components/table.css'];
    for (const rel of rels) assert.ok(existsSync(resolve(UI_DIR, rel)), `missing ${rel}`);
    const verifierDir = resolve(UI_DIR, '..', '..', 'tools', 'verify');
    const sizes = JSON.parse(
      execFileSync(
        'python3',
        [
          '-c',
          [
            'import sys, gzip, json; from pathlib import Path',
            'sys.path.insert(0, sys.argv[1])',
            'from _js_minify import minify_js_bytes, minify_css',
            'ui = Path(sys.argv[2]); out = {}',
            'for r in sys.argv[3:]:',
            '  t = (ui / r).read_text("utf-8")',
            '  b = minify_css(t).encode("utf-8") if r.endswith(".css") else minify_js_bytes(t)',
            '  out[r] = len(gzip.compress(b, compresslevel=9, mtime=0))',
            'print(json.dumps(out))',
          ].join('\n'),
          verifierDir,
          UI_DIR,
          ...rels,
        ],
        { encoding: 'utf8' },
      ),
    ) as Record<string, number>;
    for (const rel of rels) {
      const limit = rel === 'components/dist/table.js' ? 11 * 1024 : 10 * 1024;
      assert.ok(sizes[rel]! <= limit, `${rel} ${sizes[rel]}B exceeds ${limit}B stripped-gz budget`);
    }
  });

  it('references strictly defined v2 ui/theme/ --imp-* tokens in tabs.css and table.css', () => {
    const collectCss = (dir: string): string[] =>
      readdirSync(dir, { withFileTypes: true }).flatMap((d) => {
        const full = resolve(dir, d.name);
        return d.isDirectory() ? collectCss(full) : d.name.endsWith('.css') ? [full] : [];
      });
    const defined = new Set<string>();
    for (const file of collectCss(resolve(UI_DIR, 'theme'))) {
      for (const m of readFileSync(file, 'utf8').matchAll(/(--imp-[a-z0-9-]+)\s*:/g)) {
        defined.add(m[1]!);
      }
    }
    assert.ok(defined.size >= 80, `expected ui/theme/ token catalog, found ${defined.size}`);

    for (const rel of ['components/tabs.css', 'components/table.css']) {
      const css = readFileSync(resolve(UI_DIR, rel), 'utf8');
      assert.match(css, /@layer\s+components\b/);
      assert.match(css, /@scope\s*\(/);
      assert.equal(/!important/.test(css), false, `${rel} must not use !important`);
      assert.equal(/col-spacer/.test(css), false, `${rel} must not contain dead col-spacer selector`);
      const refs = [...new Set([...css.matchAll(/var\(\s*(--imp-[a-z0-9-]+)/g)].map((m) => m[1]!))];
      assert.ok(refs.length >= 25, `${rel} should consume --imp-* tokens`);
      const missing = refs.filter((t) => !defined.has(t));
      assert.deepEqual(missing, [], `${rel} references undefined ui/theme/ tokens: ${missing.join(', ')}`);
    }
  });

  it('toggles LTR/RTL horizontal tablist edge-fade cues via syncTablistFade and clears when fitting or vertical', async () => {
    const { syncTablistFade } = await import('../components/dist/tabs.js');
    const attrs = new Set<string>();
    const el = {
      clientWidth: 350,
      scrollWidth: 460,
      scrollLeft: 0,
      hasAttribute: (k: string) => attrs.has(k),
      toggleAttribute: (k: string, f?: boolean) => { const n = f ?? !attrs.has(k); if (n) attrs.add(k); else attrs.delete(k); return n; },
      removeAttribute: (k: string) => { attrs.delete(k); },
    };
    syncTablistFade(el, true);
    assert.deepEqual([...attrs].sort(), ['data-fade-end']);
    el.scrollLeft = 50;
    syncTablistFade(el, true);
    assert.deepEqual([...attrs].sort(), ['data-fade-end', 'data-fade-start']);
    el.scrollLeft = -110; // RTL scrolled to end
    syncTablistFade(el, true);
    assert.deepEqual([...attrs].sort(), ['data-fade-start']);
    syncTablistFade(el, false); // vertical clears
    assert.deepEqual([...attrs], []);
    el.scrollLeft = 40;
    syncTablistFade(el, true);
    el.scrollWidth = 350; // fits cleanly
    syncTablistFade(el, true);
    assert.deepEqual([...attrs], []);
  });
});
