// Unit & structural tests for packages/diff/ui (OSS-pure, zero cross-plugin imports, <= 12 KiB gz).
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { existsSync, readdirSync, readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { gzipSync } from 'node:zlib';

const HERE = dirname(fileURLToPath(import.meta.url));
const DIFF_UI = resolve(HERE, '..');
const DIFF_DIR = resolve(DIFF_UI, '..');
const REPO_ROOT = resolve(DIFF_DIR, '..', '..');

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === '@imp/theme') {
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/theme/index.ts')).href, context);
    }
    if (specifier.startsWith('@imp/core/')) {
      const sub = specifier.slice('@imp/core/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/core', `${sub}.ts`)).href, context);
    }
    if (specifier.startsWith('@imp/components/')) {
      const sub = specifier.slice('@imp/components/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/components', `${sub}.ts`)).href, context);
    }
    if (specifier.startsWith('.') && context.parentURL?.startsWith('file:')) {
      const base = specifier.endsWith('.js') ? specifier.slice(0, -3) : !extname(specifier) ? specifier : '';
      if (base) {
        const candidate = resolve(dirname(fileURLToPath(context.parentURL)), `${base}.ts`);
        if (existsSync(candidate)) return nextResolve(pathToFileURL(candidate).href, context);
      }
    }
    return nextResolve(specifier, context);
  },
});

if (typeof globalThis.HTMLElement === 'undefined') {
  (globalThis as Record<string, unknown>)['HTMLElement'] = class HTMLElement {};
}

const [diffIdx, model, api, dom, types, app, iconMod, wbMod, ocMod, idbMod, clientMod, reactiveMod] = await Promise.all([
  import('../index.ts'),
  import('../diff_model.ts'),
  import('../diff_api.ts'),
  import('../diff_dom.ts'),
  import('../diff_types.ts'),
  import('../diff_app.ts'),
  import('@imp/components/icon'),
  import('../../../../packages/workbench/ui/index.ts'),
  import('../../../../packages/workbench/ui/offline_cache.ts'),
  import('@imp/core/idb'),
  import('@imp/core/host/client'),
  import('@imp/core/reactive'),
]);

import type { ChangeSnapshot, ChangeTour, DiffCallbacks, DiffCommentView, DiffDraft, DiffUiState, FileDiff, FileDiffMeta } from '../diff_types.ts';
import type { DiffOfflineCacheLike, DiffStoreDeltaEvent } from '../index.ts';

function mkFile(over: Partial<FileDiffMeta> & { path: string }): FileDiffMeta {
  return {
    status: 'modified',
    category: 'source',
    added: 4,
    deleted: 2,
    file_hash: `fh:${over.path}`,
    is_file_only: false,
    hunk_ids: [],
    ...over,
  };
}

function mkSnap(files: FileDiffMeta[], over: Partial<ChangeSnapshot> = {}): ChangeSnapshot {
  return {
    schema_version: 1,
    change_ref: 'git:HEAD',
    change_key: 'ck-1',
    provider: 'git',
    title: 'Sample change',
    description: 'Body',
    state: 'pending',
    mutable: true,
    rev: { rev_id: '2', ordinal: 2, snapshot_hash: 'sh-2', base_rev: 'b1' },
    revisions: [
      { rev_id: '1', ordinal: 1, snapshot_hash: 'sh-1', base_rev: 'b1' },
      { rev_id: '2', ordinal: 2, snapshot_hash: 'sh-2', base_rev: 'b1' },
    ],
    stats: {
      files: files.length,
      added: files.reduce((n, f) => n + f.added, 0),
      deleted: files.reduce((n, f) => n + f.deleted, 0),
      hunks: files.reduce((n, f) => n + f.hunk_ids.length, 0),
      file_only: files.filter((f) => f.is_file_only).length,
      ...over.stats,
    },
    caps: { context: true, blame: true, interdiff: true, staged_index: true, blobs: true },
    files,
    ...over,
  };
}

describe('packages/diff/ui — manifest, budgets, purity, and domain model', () => {
  it('1. registers diff.view lazily with zero bottom-nav slots and dynamic nav="none" page routing', () => {
    assert.ok(iconMod.ICON_GLYPHS['code'], 'code icon glyph must exist');
    assert.equal(diffIdx.DIFF_PLUGIN_NAME, 'diff');
    assert.equal(diffIdx.DIFF_WIDGET_KIND, 'diff.view');
    assert.equal(diffIdx.DIFF_VIEW_MANIFEST.mode, 'module');
    assert.equal(diffIdx.DIFF_VIEW_MANIFEST.icon, 'code');

    let captured: { plugin: string; chrome?: readonly unknown[] } | null = null;
    diffIdx.registerWorkbenchPlugin({
      registerPlugin(c) { captured = c; return () => {}; },
    });
    assert.deepEqual(captured, { plugin: 'diff', chrome: [] });
    assert.equal((wbMod as Record<string, unknown>)['WORKBENCH_VIEW_IDS'], undefined);
    const diffPage = wbMod.normalizeWorkbenchPageInput({
      id: 'diff',
      plugin: 'diff',
      title: 'Diff',
      icon: 'code',
      nav: 'none',
      defaultPriority: 900,
      mode: 'module',
      layout: 'pane',
      widget: 'diff.view',
      params: ['change', 'rev', 'base', 'tab', 'task', 'section', 'focus', 'scope', 'filter', 'q'],
      filterParams: ['tab', 'filter', 'q'],
      unwindParams: ['focus', 'section', 'base', 'rev', 'change'],
      slash: 'diff',
      slashArgParam: 'change',
    })!;
    const diffReg = wbMod.buildWorkbenchPageRegistry([diffPage]);
    assert.equal(wbMod.isWorkbenchViewId('diff', wbMod.buildWorkbenchPageRegistry([])), false);
    assert.equal(wbMod.isWorkbenchViewId('diff', diffReg), true);
    assert.equal(diffReg.byId.get('diff')?.nav, 'none');

    const entryDist = readFileSync(resolve(DIFF_UI, 'dist/index.js'), 'utf8');
    assert.doesNotMatch(entryDist, /diff_view/);
    assert.match(entryDist, /import\('\.\/diff_app\.js'\)/);
    assert.doesNotMatch(entryDist, /^import\s+.*from\s+['"]\.\/diff_app/m);
  });

  it('2. enforces <= 12 KiB gz per module, centralized UI fallback pack parity, zero cross-plugin imports, and zero raw wait tags', () => {
    const distFiles = readdirSync(resolve(DIFF_UI, 'dist')).filter((f) => f.endsWith('.js')).sort();
    assert.ok(distFiles.length >= 8);
    const packRs = readFileSync(
      resolve(DIFF_DIR, '../../clients/web/embedded_assets/src/plugins/diff.rs'),
      'utf8',
    );
    // Standalone Cargo checkouts omit BUILD files; check parity whenever present.
    const diffBuildPath = resolve(DIFF_DIR, 'BUILD');
    const uiBuildPath = resolve(DIFF_DIR, '../../clients/web/BUILD');
    if (existsSync(diffBuildPath) || existsSync(uiBuildPath)) {
      const diffBuild = readFileSync(diffBuildPath, 'utf8');
      const uiBuild = readFileSync(uiBuildPath, 'utf8');
      assert.ok(diffBuild.includes('name = "ui_assets"') && diffBuild.includes('"ui/diff.css"'));
      assert.ok(diffBuild.includes('"ui/dist/*.js"'));
      assert.ok(uiBuild.includes('packages/diff:plugin.toml') && uiBuild.includes('packages/diff:ui_assets'));
    }
    for (const f of distFiles) {
      const bytes = readFileSync(resolve(DIFF_UI, 'dist', f));
      const gz = gzipSync(bytes, { level: 9 }).byteLength;
      assert.ok(gz <= 12 * 1024, `dist/${f} is ${gz} B gz (> 12288 B)`);
      assert.ok(
        packRs.includes(`"ui/dist/${f}"`) &&
          packRs.includes(`include_bytes!("../../../../../packages/diff/ui/dist/${f}")`),
        `clients/web/embedded_assets/src/plugins/diff.rs missing ui/dist/${f}`,
      );
    }
    const css = readFileSync(resolve(DIFF_UI, 'diff.css'));
    assert.ok(gzipSync(css, { level: 9 }).byteLength <= 12 * 1024, 'diff.css exceeds 12 KiB gz');
    assert.ok(
      packRs.includes('"ui/diff.css"') &&
        packRs.includes('include_bytes!("../../../../../packages/diff/ui/diff.css")'),
    );
    assert.ok(
      packRs.includes('"plugin.toml"') &&
        packRs.includes('include_bytes!("../../../../../packages/diff/plugin.toml")'),
    );

    const tsFiles = readdirSync(DIFF_UI).filter((f) => f.endsWith('.ts'));
    const waitPrefix = 'wait' + 'ing:';
    for (const f of tsFiles) {
      const src = readFileSync(resolve(DIFF_UI, f), 'utf8');
      assert.doesNotMatch(src, /from\s+['"][^'"]*(?:packages|plugins)\//, `${f} has cross-plugin import`);
      assert.doesNotMatch(src, /from\s+['"]\.\.\/\.\.\//, `${f} has parent-escaping import`);
      assert.equal(src.includes(waitPrefix), false, `${f} contains raw wait tag prefix`);
      assert.doesNotMatch(src, /createElement\(\s*['"]select['"]\s*\)|el\(\s*doc\s*,\s*['"]select['"]/, `${f} uses raw <select>`);
      assert.doesNotMatch(src, /\/\/[^\n]*\u00a7/, `${f} contains section sign in // line comment`);
      assert.doesNotMatch(src, /@ts-(?:ignore|expect-error|nocheck|check)\b/, `${f} contains @ts-* directive`);
      assert.doesNotMatch(src, /:\s*any\b|\bas\s+any\b/, `${f} contains explicit any`);
    }

    const toml = readFileSync(resolve(DIFF_DIR, 'plugin.toml'), 'utf8');
    for (const needle of [
      '[[ui.pages]]', 'id = "diff"', 'nav = "none"', 'default_priority = 900',
      'mode = "module"', 'layout = "pane"', 'widget = "diff.view"',
      'slash = "diff"', 'slash_arg_param = "change"', '[ui.pages.search]',
    ]) {
      assert.ok(toml.includes(needle), `plugin.toml missing ${needle}`);
    }

    // Verify provenance.js stays strictly within 12 KiB raw-gz.
    const provGz = gzipSync(readFileSync(resolve(REPO_ROOT, 'packages/swarm/ui/dist/provenance.js')), { level: 9 }).byteLength;
    assert.ok(provGz <= 12 * 1024, `provenance.js is ${provGz} B gz (> 12288 B)`);
  });

  it('3. matches SHA-256 and Rust reviewed-hash formulas on ASCII, UTF-8, and multi-block inputs', () => {
    for (const s of ['', 'abc', 'λx. x + 1 — lean 🚀', 'a'.repeat(1000)]) {
      assert.equal(model.sha256Hex(s), createHash('sha256').update(s, 'utf8').digest('hex'));
    }
    const hh = model.hunkReviewedHash('src/a.rs', { content_hash: 'c1', context_before_hash: 'b1', context_after_hash: 'a1' });
    assert.equal(hh, createHash('sha256').update('hunk\0src/a.rs\0c1\0b1\0a1', 'utf8').digest('hex'));
    const fh = model.fileOnlyReviewedHash('img/logo.png', 'deadbeef');
    assert.equal(fh, createHash('sha256').update('file_only\0img/logo.png\0deadbeef', 'utf8').digest('hex'));
  });

  it('4. round-trips Workbench diff route params, breadcrumbs, focus strings, and generic ref resolution', () => {
    const diffReg = wbMod.buildWorkbenchPageRegistry([
      wbMod.normalizeWorkbenchPageInput({
        id: 'diff',
        plugin: 'diff',
        title: 'Diff',
        icon: 'code',
        nav: 'none',
        defaultPriority: 900,
        mode: 'module',
        layout: 'pane',
        widget: 'diff.view',
        params: ['change', 'rev', 'base', 'tab', 'task', 'section', 'focus', 'scope', 'filter', 'q'],
        filterParams: ['tab', 'filter', 'q'],
        unwindParams: ['focus', 'section', 'base', 'rev', 'change'],
        slash: 'diff',
        slashArgParam: 'change',
      })!,
    ]);
    const parsed = wbMod.parseWorkbenchParams(new URLSearchParams(
      'view=diff&change=review:acme:42&rev=3&base=last_seen&tab=tour&task=task-9&section=s1&focus=file:src/a.lean:R12-15&scope=staged&filter=unresolved&q=lemma',
    ), diffReg);
    assert.equal(parsed.view, 'diff');
    assert.equal(parsed.change, 'review:acme:42');
    assert.equal(parsed.rev, '3');
    assert.equal(parsed.base, 'last_seen');
    assert.equal(parsed.tab, 'tour');
    assert.equal(parsed.task, 'task-9');
    assert.equal(parsed.section, 's1');
    assert.equal(parsed.focus, 'file:src/a.lean:R12-15');
    const ser = wbMod.serializeWorkbenchParams(new URLSearchParams(''), parsed, diffReg);
    assert.equal(ser.get('change'), 'review:acme:42');
    assert.equal(ser.get('base'), 'last_seen');
    assert.equal(ser.get('rev'), '3');

    const bareChange = wbMod.parseWorkbenchParams(new URLSearchParams('view=diff&change=review:acme:42'), diffReg);
    const crumbs = wbMod.buildWorkbenchBreadcrumbs(bareChange, {}, null, {
      onPopDetail: () => {}, onPatchParams: () => {},
    }, undefined, diffReg);
    assert.equal(crumbs[0]?.label, 'Diff');
    assert.equal(crumbs[1]?.label, 'review:acme:42');
    const overrideCrumbs = wbMod.buildWorkbenchBreadcrumbs(parsed, {
      diff: { view: 'diff', keys: ['review:acme:42'], segments: [{ label: 'acme:42' }, { label: 'rev 3' }] },
    }, null, { onPopDetail: () => {}, onPatchParams: () => {} }, undefined, diffReg);
    assert.deepEqual(overrideCrumbs.map((c) => c.label), ['Diff', 'acme:42', 'rev 3']);

    assert.deepEqual(model.parseFocus('file:src/a.lean:R12-15'), { kind: 'file', path: 'src/a.lean', side: 'new', start: 12, end: 15 });
    assert.deepEqual(model.parseFocus('file:src/a.lean:L4'), { kind: 'file', path: 'src/a.lean', side: 'old', start: 4, end: 4 });
    assert.deepEqual(model.parseFocus('hunk:h1'), { kind: 'hunk', hunkId: 'h1' });
    assert.deepEqual(model.parseFocus('comment:c1'), { kind: 'comment', commentId: 'c1' });

    const provs = [
      { id: 'git', schemes: ['git'], display_name: 'Git' },
      { id: 'jj', schemes: ['jj'], display_name: 'JJ' },
    ];
    const revProvs = [{ id: 'acme', schemes: ['review:acme'], display_name: 'Acme' }];
    assert.equal(model.resolveCanonicalChangeRef('12345', provs, revProvs), 'review:acme:12345');
    assert.equal(model.resolveCanonicalChangeRef('pr/12345', provs, revProvs), 'review:acme:12345');
    assert.equal(model.resolveCanonicalChangeRef('12345', provs, [...revProvs, { id: 'beta', schemes: ['review:beta'], display_name: 'Beta' }]), '12345');
    assert.equal(model.resolveCanonicalChangeRef('@', provs), 'jj:@');
    assert.equal(model.resolveCanonicalChangeRef('deadbeef', provs), 'git:deadbeef');
    assert.equal(model.resolveCanonicalChangeRef('patch:abc', provs, revProvs), 'patch:abc');
  });

  it('5. handles auto-collapse exceptions, safe raster/SVG rules, and Publish write-cap gating', () => {
    const gen = mkFile({ path: 'ui/dist/app.js', category: 'generated' });
    const lock = mkFile({ path: 'Cargo.lock', category: 'lockfile' });
    const vend = mkFile({ path: 'vendor/x.c', category: 'vendored' });
    const big = mkFile({ path: 'src/big.c', added: 1501, deleted: 0 });
    const heavy = mkFile({ path: 'src/heavy.c', size_bytes: 256 * 1024 + 1 });
    const conflict = mkFile({ path: 'ui/dist/c.js', category: 'generated', status: 'conflicted' });

    for (const f of [gen, lock, vend, big, heavy]) {
      assert.ok(model.autoCollapseReason(f, false, false), `${f.path} should auto-collapse`);
      assert.equal(model.autoCollapseReason(f, true, false), null, `${f.path} must expand on orphan_dist_only`);
      assert.equal(model.autoCollapseReason(f, false, true), null, `${f.path} must expand with unresolved comments`);
    }
    assert.equal(model.autoCollapseReason(conflict, false, false), null);

    assert.equal(model.isSvgPath('icon.svg'), true);
    assert.equal(model.isSafeRaster('icon.svg', 'image/svg+xml', true), false);
    assert.equal(model.isSafeRaster('icon.svg', 'image/png', true), false);
    assert.equal(model.isSafeRaster('shot.png', 'image/png', false), false);
    assert.equal(model.isSafeRaster('shot.png', 'image/png', true), true);

    assert.equal(model.hasReviewWriteCaps(undefined), false);
    assert.equal(model.hasReviewWriteCaps({ list_changes: true, checks: true, publish_comments: false, votes: false }), false);
    assert.equal(model.hasReviewWriteCaps({ publish_replies: true }), true);
    assert.equal(model.isVerdictStale('approved', '1', '2'), true);
    assert.equal(model.isVerdictStale('approved', '2', '2'), false);
    assert.equal(model.isVerdictStale('pending', '1', '2'), false);
  });

  it('6. builds collapsed directory trees, 100%-coverage tour index, shared progress, and lossless pivot', () => {
    const f1 = mkFile({ path: 'src/core/kernel/eval.lean', hunk_ids: ['h1', 'h2'] });
    const f2 = mkFile({ path: 'src/core/kernel/abi.c', hunk_ids: ['h3'] });
    const f3 = mkFile({ path: 'assets/logo.png', category: 'image', is_file_only: true, added: 0, deleted: 0 });
    const snap = mkSnap([f1, f2, f3]);

    const rows = model.buildFileTreeRows(snap.files, new Set(), false);
    assert.deepEqual(rows.map((r) => `${r.kind}:${r.label}:${r.depth}`), [
      'dir:assets:0',
      'file:logo.png:1',
      'dir:src/core/kernel:0',
      'file:abi.c:1',
      'file:eval.lean:1',
    ]);
    const collapsed = model.buildFileTreeRows(snap.files, new Set(['d:src/core/kernel']), false);
    assert.equal(collapsed.length, 3);

    const tour: ChangeTour = {
      tour_id: 't1', change_key: 'ck-1', snapshot_hash: 'sh-2', schema_version: 1,
      source: 'deterministic', ordering: 'dependency', overview: 'Overview',
      slices: [
        { slice_id: 's-core', title: 'Kernel ABI', role: 'core', rationale: 'Align ABI', hunk_refs: ['h1', 'h3'], file_only_refs: [], default_expanded: true },
        { slice_id: 's-rem', title: 'Remaining (unclassified)', role: 'remaining', rationale: 'Leftover', hunk_refs: ['h2'], file_only_refs: ['assets/logo.png'], default_expanded: false },
        { slice_id: 's-mech', title: 'Mechanical / generated', role: 'mechanical', rationale: 'Gen', hunk_refs: [], file_only_refs: [], default_expanded: false },
      ],
      coverage: {
        total_hunks: 3, covered_hunks: 3, remaining_hunks: 1, generated_hunks: 0,
        total_file_only: 1, covered_file_only: 1, remaining_file_only: 1, generated_file_only: 0,
        total_changed_lines: 12, covered_changed_lines: 12, verified: true,
      },
    };
    assert.equal(model.isCoverageVerified(tour.coverage), true);
    assert.equal(model.formatCoverageLabel(tour.coverage), '3/3 hunks \u00b7 1/1 file-only \u00b7 1 remaining \u00b7 0 omitted');
    assert.equal(model.isSliceExpanded(tour.slices[1]!, new Map(), false, false), true, 'remaining stays expanded');
    assert.equal(model.isSliceExpanded(tour.slices[2]!, new Map(), false, false), false, 'mechanical collapses');
    assert.equal(model.isSliceExpanded(tour.slices[2]!, new Map(), true, false), true, 'mechanical expands on orphan');

    const fd1: FileDiff = {
      change_ref: 'git:HEAD', snapshot_hash: 'sh-2', path: f1.path, language: 'lean',
      hunks: [
        { hunk_id: 'h1', old_start: 10, old_count: 2, new_start: 10, new_count: 2, content_hash: 'c1', context_before_hash: 'b1', context_after_hash: 'a1', lines: [{ kind: 'context', old_line: 10, new_line: 10, text: 'def a' }, { kind: 'add', new_line: 11, text: 'def b' }] },
        { hunk_id: 'h2', old_start: 40, old_count: 1, new_start: 40, new_count: 1, content_hash: 'c2', context_before_hash: 'b2', context_after_hash: 'a2', lines: [{ kind: 'add', new_line: 40, text: 'def c' }] },
      ],
    };
    const fds = new Map([[f1.path, fd1]]);
    const tIdx = model.indexTour(snap, tour);

    const h1Hash = model.hunkReviewedHash(f1.path, fd1.hunks[0]!);
    const reviewed = new Set([h1Hash]);
    assert.equal(model.computeReviewedState(model.fileReviewedHashes(f1, fd1), reviewed), 'partial');
    assert.equal(model.computeReviewedState(model.sliceReviewedHashes(tour.slices[0]!, tIdx, fds), reviewed), 'partial');

    const toFiles = model.computePivotTarget({ fromTab: 'tour', tIdx, fileDiffs: fds, activePath: '', activeHunkId: 'h2', activeSliceId: 's-rem' });
    assert.deepEqual(toFiles, { tab: 'files', section: '', focus: 'file:src/core/kernel/eval.lean:R40', path: f1.path, hunkId: 'h2' });
    const toTour = model.computePivotTarget({ fromTab: 'files', tIdx, fileDiffs: fds, activePath: f1.path, activeHunkId: 'h2', activeSliceId: '' });
    assert.deepEqual(toTour, { tab: 'tour', section: 's-rem', focus: 'hunk:h2', path: f1.path, hunkId: 'h2' });

    assert.equal(model.resolveActiveTab('', mkSnap([mkFile({ path: 'a.rs', hunk_ids: ['h1'] })]), 'auto'), 'files');
    assert.equal(model.resolveActiveTab('', snap, 'auto'), 'tour');
  });

  it('7. indexes threads by drift status, merges context lines, bounds quotes, splits drafts, and resolves lazy CSS URL', () => {
    const f1 = mkFile({ path: 'src/a.rs', hunk_ids: ['h1'] });
    const snap = mkSnap([f1]);
    const tIdx = model.indexTour(snap, null);
    const base = { rev_id: '1', snapshot_hash: 'sh-1' };
    const mkC = (id: string, over: Partial<DiffCommentView>): DiffCommentView => ({
      id, version: 1, change_ref: 'git:HEAD', change_key: 'ck-1', kind: 'action', status: 'open',
      publish_state: 'published', is_reply: false, anchor: { ...base, kind: 'line', path: 'src/a.rs', side: 'new', line: 5, hunk_id: 'h1' },
      body: 'msg', author: { id: 'alice', display_name: 'Alice', kind: 'human' }, created_at_ms: 1, updated_at_ms: 1,
      ...over,
    });
    const idx = model.indexThreads([
      mkC('c1', { resolved_anchor: { status: 'shifted', original_rev_id: '1', path: 'src/a.rs', hunk_id: 'h1', side: 'new', start_line: 8, end_line: 8 } }),
      mkC('r1', { is_reply: true, parent_id: 'c1', body: 'done' }),
      mkC('c2', { resolved_anchor: { status: 'outdated', original_rev_id: '1', path: 'src/a.rs' } }),
      mkC('c3', { anchor: { ...base, kind: 'line', path: 'gone.rs', side: 'new', line: 1 }, resolved_anchor: { status: 'outdated', original_rev_id: '1', path: 'gone.rs' } }),
      mkC('c4', { anchor: { ...base, kind: 'slice', slice_id: 'old-s', tour_id: 't0', slice_title: 'Old', member_hunk_ids: ['h1'] }, resolved_anchor: { status: 'detached', original_rev_id: '1', surviving_hunk_ids: ['h1'] } }),
      mkC('c5', { anchor: { ...base, kind: 'change' }, status: 'resolved' }),
    ], tIdx);
    assert.equal(idx.inlineByFile.get('src/a.rs')?.length, 1);
    assert.equal(idx.inlineByFile.get('src/a.rs')?.[0]?.replies.length, 1);
    assert.equal(idx.headerByFile.get('src/a.rs')?.length, 1);
    assert.equal(idx.outdatedChange.length, 1);
    assert.equal(idx.detached.length, 1);
    assert.equal(idx.changeLevel.length, 1);
    assert.equal(idx.unresolved.length, 4);

    assert.equal(model.driftBadge('exact', '1'), null);
    assert.equal(model.driftBadge('shifted', '1')?.label, 'Shifted \u00b7 rev 1');
    assert.equal(model.driftBadge('modified', '1')?.label, 'Changed since rev 1');
    assert.equal(model.driftBadge('outdated', '1')?.label, 'Outdated \u00b7 rev 1');
    assert.equal(model.driftBadge('detached', '1')?.label, 'Detached \u00b7 rev 1');

    const fd: FileDiff = {
      change_ref: 'git:HEAD', snapshot_hash: 'sh-2', path: 'src/a.rs',
      hunks: [{ hunk_id: 'h1', old_start: 10, old_count: 1, new_start: 12, new_count: 1, content_hash: 'ch', context_before_hash: 'cb', context_after_hash: 'ca', lines: [{ kind: 'context', old_line: 10, new_line: 12, text: 'x' }] }],
    };
    const merged = model.mergeContextLines(fd, {
      direction: 'above', side: 'new', start: 10, end: 11, old_start: 8, old_end: 9, new_start: 10, new_end: 11,
      hunk_id: 'h1', prev_hunk_id: null, next_hunk_id: 'h1', count: 2,
    }, { side: 'new', start: 10, end: 11, total_lines: 50, lines: [{ line: 10, text: 'u' }, { line: 11, text: 'v' }] });
    assert.equal(merged.hunks[0]?.lines.length, 3);
    assert.equal(merged.hunks[0]?.old_start, 8);
    assert.equal(merged.hunks[0]?.new_start, 10);
    assert.equal(merged.hunks[0]?.content_hash, 'ch');
    assert.equal(merged.total_new_lines, 50);

    const q = model.boundQuote('a\0b\n' + 'é'.repeat(3000));
    assert.equal(q.includes('\0'), false);
    assert.ok(Buffer.byteLength(q, 'utf8') <= 4096);

    const bigDrafts: DiffDraft[] = [
      { id: 'd1', anchor: model.buildChangeAnchor(snap), body: 'x'.repeat(30_000), kind: 'action', publish_state: 'local_only' },
      { id: 'd2', anchor: model.buildFileAnchor(snap, f1), body: 'y'.repeat(30_000), kind: 'note', publish_state: 'local_draft' },
    ];
    const chunks = model.serializeDraftChunks('ck-1', bigDrafts);
    assert.equal(chunks.extra.length, 2);
    const kv = new Map<string, string>([['diff:ck-1', chunks.root], ...chunks.extra]);
    assert.deepEqual(model.parseDraftChunks('ck-1', (k) => kv.get(k) ?? ''), bigDrafts);

    // createDraftStore keeps split chunks isolated per changeKey and cleans up on clear after reload.
    const storeMap = new Map<string, string>();
    const dsHost = {
      getDraft: (k: string) => storeMap.get(k) ?? '',
      setDraft: (k: string, v: string) => { storeMap.set(k, v); },
      clearDraft: (k: string) => { storeMap.delete(k); },
    };
    const dummySig = { peek: () => ({}), value: {} } as unknown as Parameters<typeof dom.createDraftStore>[1];
    const ds1 = dom.createDraftStore(dsHost, dummySig);
    ds1.save('ck-a', bigDrafts);
    ds1.save('ck-b', [bigDrafts[0]!]);
    assert.deepEqual(ds1.load('ck-a'), bigDrafts, 'saving ck-b must not wipe ck-a split chunks');
    const ds2 = dom.createDraftStore(dsHost, dummySig);
    ds2.save('ck-a', []);
    assert.equal(storeMap.has('diff:ck-a:d1'), false);
    assert.equal(storeMap.has('diff:ck-a:d2'), false);
    assert.equal(ds2.load('ck-b').length, 1);

    const fakeDoc = {
      querySelector(sel: string) {
        if (sel.includes('data-imp-ui-bundle')) return { getAttribute: () => '/sub/assets/0123456789abcdef/ui/bundle.css' };
        if (sel.includes('imp-asset-manifest')) return { getAttribute: () => '0123456789abcdef' };
        return null;
      },
    } as unknown as Document;
    assert.equal(dom.resolveDiffViewCssUrl(fakeDoc), '/sub/assets/0123456789abcdef/ui/components/diff_view.css');
  });

  it('converts UTF-8 byte-offset DiffSpans to UTF-16 code units without shifting non-ASCII lines', () => {
    const ascii = 'let x = 1;';
    const asciiSpans = [{ start: 8, end: 9 }];
    assert.equal(api.utf8SpansToUtf16(ascii, asciiSpans), asciiSpans, 'ASCII spans return unchanged');

    const lean = '  with `k ≤ maxSyms` without allocating. -/';
    const buf = Buffer.from(lean, 'utf8');
    const bStart = buf.indexOf('without');
    const bEnd = bStart + Buffer.byteLength('without');
    const mapped = api.utf8SpansToUtf16(lean, [{ start: bStart, end: bEnd }]);
    assert.equal(lean.slice(mapped[0]!.start, mapped[0]!.end), 'without');

    // 4-byte UTF-8 surrogate pair (2 UTF-16 code units) + mid-codepoint clamping.
    const music = 'a𝄞→bc';
    const mMapped = api.utf8SpansToUtf16(music, [
      { start: 2, end: 3 },
      { start: 8, end: 10 },
    ]);
    assert.deepEqual(mMapped, [{ start: 1, end: 3 }, { start: 4, end: 6 }]);
    assert.equal(music.slice(mMapped[0]!.start, mMapped[0]!.end), '𝄞');
    assert.equal(music.slice(mMapped[1]!.start, mMapped[1]!.end), 'bc');

    const fd: FileDiff = {
      schema_version: 1,
      change_ref: 'patch:u',
      snapshot_hash: 'sha256:u',
      file: mkFile({ path: 'Backend.lean' }),
      has_more: false,
      hunks: [{
        hunk_id: 'h:1', old_start: 1, old_count: 1, new_start: 1, new_count: 0,
        lines: [{ kind: 'del', old_line: 1, text: lean, spans: [{ start: bStart, end: bEnd }] }],
      }],
    };
    const norm = api.normalizeFileDiffSpans(fd);
    assert.deepEqual(norm.hunks[0]!.lines[0]!.spans, mapped);
  });

  it('8. preempts shell Escape via imp-workbench-escape and ignores IME/Shift Escape (task-334)', () => {
    const et = new EventTarget();
    const fakeDoc = Object.assign(et, { activeElement: null }) as unknown as Document;
    const ac = new AbortController();
    let active = true;
    let hasTransient = true;
    let escCalls = 0;
    const noop = (): void => {};
    dom.bindDiffKeys(fakeDoc, ac.signal, {} as Parameters<typeof dom.bindDiffKeys>[2], {
      isActive: () => active,
      hasSnapshot: () => false,
      onEscape: () => {
        escCalls += 1;
        if (!hasTransient) return false;
        hasTransient = false;
        return true;
      },
      stepComment: noop,
      expandContext: noop,
      toggleReviewed: noop,
      focusFilter: noop,
      toggleMultiHunk: noop,
      openComment: noop,
    });
    const mkKey = (init: Record<string, unknown>) => Object.assign(new Event('keydown', { cancelable: true }), { key: 'Escape', ...init });
    fakeDoc.dispatchEvent(mkKey({ keyCode: 229 }));
    fakeDoc.dispatchEvent(mkKey({ isComposing: true }));
    fakeDoc.dispatchEvent(mkKey({ shiftKey: true }));
    assert.equal(escCalls, 0, 'IME and Shift+Escape must be ignored');

    // First imp-workbench-escape cancels transient diff state (composer/reply/selection); second lets shell unwind.
    const wb1 = new CustomEvent('imp-workbench-escape', { cancelable: true, detail: { view: 'diff' } });
    fakeDoc.dispatchEvent(wb1);
    assert.equal(wb1.defaultPrevented, true);
    const wb2 = new CustomEvent('imp-workbench-escape', { cancelable: true, detail: { view: 'diff' } });
    fakeDoc.dispatchEvent(wb2);
    assert.equal(wb2.defaultPrevented, false);

    // Inactive diff view never preempts another view's Escape.
    active = false;
    hasTransient = true;
    const wb3 = new CustomEvent('imp-workbench-escape', { cancelable: true, detail: { view: 'chat' } });
    fakeDoc.dispatchEvent(wb3);
    assert.equal(wb3.defaultPrevented, false);
    ac.abort();
  });

  it('routes all 17 Diff shortcuts through CommandSpec (0 ad-hoc doc keydown map, snapshot-gated picker j/k, Tier-2 list nav)', () => {
    const et = new EventTarget();
    const fakeDoc = Object.assign(et, { activeElement: null, querySelector: () => null }) as unknown as Document;
    const ac = new AbortController();
    const calls: string[] = [];
    let hasSnap = false;
    const cmds = new Map<string, { readonly id: string; readonly run: (a: Record<string, unknown>, c: { source: string; target: Element | null }) => unknown }>();
    const cb = {
      onStepHunk: (d: -1 | 1) => calls.push(`hunk:${d}`),
      onStepUnit: (d: -1 | 1) => calls.push(`unit:${d}`),
      onPivot: () => calls.push('pivot'),
      onToggleMode: () => calls.push('mode'),
      onToggleWrap: () => calls.push('wrap'),
      onToggleBlame: () => calls.push('blame'),
    } as unknown as Parameters<typeof dom.bindDiffKeys>[2];
    dom.bindDiffKeys(fakeDoc, ac.signal, cb, {
      isActive: () => true,
      hasSnapshot: () => hasSnap,
      onEscape: () => false,
      onPickerStep: (d: -1 | 1) => { calls.push(`picker:${d}`); return true; },
      stepComment: (d, u) => calls.push(`cmt:${d}:${u ? 'u' : 'a'}`),
      expandContext: () => calls.push('expand'),
      toggleReviewed: () => calls.push('reviewed'),
      focusFilter: () => calls.push('filter'),
      toggleMultiHunk: () => calls.push('multi'),
      openComment: () => calls.push('comment'),
      registerCommand: (spec) => { cmds.set(spec.id, spec as unknown as { readonly id: string; readonly run: (a: Record<string, unknown>, c: { source: string; target: Element | null }) => unknown }); },
    });
    assert.equal(cmds.size, 17, 'all 17 diff shortcut commands registered');

    // Direct doc keydown never fires legacy hardcoded shortcut map (only Escape stays on doc).
    hasSnap = true;
    for (const key of ['j', 'k', 'J', 'K', 'u', 'U', '[', ']', 'm', 's', 'w', 'e', 'b', 'r', 'g', 'c', 'C']) {
      const ev = Object.assign(new Event('keydown', { cancelable: true }), { key });
      fakeDoc.dispatchEvent(ev);
      assert.equal(ev.defaultPrevented, false, `doc keydown must not intercept ${key}`);
    }
    assert.deepEqual(calls, []);

    // Without a snapshot, only diff.hunk.{next,prev} route to picker stepping; the other 15 no-op.
    hasSnap = false;
    for (const spec of cmds.values()) spec.run({}, { source: 'keyboard', target: null });
    assert.deepEqual(calls, ['picker:1', 'picker:-1']);

    // With a snapshot, all 17 dispatch; keyboard source blocks inside <imp-filter-box> while omnibox source runs.
    calls.length = 0;
    hasSnap = true;
    const inFilter = { nodeType: 1, tagName: 'BUTTON', hasAttribute: () => false, getAttribute: () => null, closest: (s: string) => (s.includes('imp-filter-box') ? {} : null) } as unknown as Element;
    cmds.get('diff.comment.open')!.run({}, { source: 'keyboard', target: inFilter });
    assert.deepEqual(calls, [], 'keyboard shortcut ignored inside imp-filter-box');
    cmds.get('diff.comment.open')!.run({}, { source: 'omnibox', target: inFilter });
    assert.deepEqual(calls, ['comment'], 'omnibox invocation remains allowed');

    // handleListNavKey handles Tier-2 ArrowDown/Home/End and ignores j/k.
    const focused: number[] = [];
    const items = [0, 1].map((i) => ({ focus: () => focused.push(i), contains: () => false }));
    const list = { ownerDocument: { activeElement: items[0] }, querySelectorAll: () => items } as unknown as HTMLElement;
    const mk = (key: string) => Object.assign(new Event('keydown', { cancelable: true }), { key }) as unknown as KeyboardEvent;
    assert.equal(dom.handleListNavKey(mk('j'), list, '.df-picker-row'), false);
    assert.equal(dom.handleListNavKey(mk('ArrowDown'), list, '.df-picker-row'), true);
    assert.deepEqual(focused, [1]);
    ac.abort();
  });
});

interface MockReq {
  readonly url: string;
  readonly method: string;
  readonly priority: string | undefined;
  readonly ifNoneMatch: string | null;
  readonly signal: AbortSignal | undefined;
  aborted: boolean;
  resolve(res: Response): void;
  reject(err: unknown): void;
}

const jsonRes = (body: unknown, status = 200, headers: Record<string, string> = {}): Response =>
  new Response(status === 304 ? null : JSON.stringify(body), {
    status,
    headers: { 'content-type': 'application/json', ...headers },
  });

const flushTicks = async (n = 8): Promise<void> => {
  for (let i = 0; i < n; i++) await Promise.resolve();
  await new Promise<void>((r) => setImmediate(r));
  for (let i = 0; i < n; i++) await Promise.resolve();
};

function mkFileDiff(path: string, snapHash: string, text = `line:${path}:${snapHash}`, changeRef = 'git:HEAD', hunkId = `h:${path}`): FileDiff {
  return {
    schema_version: 1,
    change_ref: changeRef,
    snapshot_hash: snapHash,
    file: mkFile({ path, hunk_ids: [hunkId] }),
    hunks: [{
      hunk_id: hunkId, old_start: 1, old_count: 0, new_start: 1, new_count: 1,
      content_hash: `c:${snapHash}:${path}`, context_before_hash: 'b', context_after_hash: 'a',
      changed_lines: 1, whitespace_only: false,
      lines: [{ kind: 'add', new_line: 1, text }],
    }],
  };
}

function mkTour(snapHash: string, slices: ChangeTour['slices'], tourId = `tour:${snapHash}`, source: ChangeTour['source'] = 'deterministic'): ChangeTour {
  const totalHunks = slices.reduce((n, s) => n + s.hunk_refs.length, 0);
  return {
    tour_id: tourId, change_key: 'ck-1', snapshot_hash: snapHash, schema_version: 1,
    source, ordering: 'dependency', overview: 'Overview', slices,
    coverage: {
      total_hunks: totalHunks, covered_hunks: totalHunks, remaining_hunks: 0, generated_hunks: 0,
      total_file_only: 0, covered_file_only: 0, total_changed_lines: totalHunks, covered_changed_lines: totalHunks, verified: true,
    },
  };
}

function mkDeferredClient(instanceId = 'inst-a', auto?: (req: MockReq) => Response | undefined) {
  const reqs: MockReq[] = [];
  let active = 0, maxActive = 0;
  const client = clientMod.createImpClient({
    baseUrl: 'http://diff.invalid',
    instanceId,
    fetch: (async (input: RequestInfo | URL, init?: RequestInit) => {
      const u = new URL(String(input));
      const h = new Headers(init?.headers);
      const sig = init?.signal ?? undefined;
      active++;
      if (active > maxActive) maxActive = active;
      let settled = false;
      const done = () => { if (!settled) { settled = true; active--; } };
      return await new Promise<Response>((ok, err) => {
        const rec: MockReq = {
          url: `${u.pathname}${u.search}`,
          method: (init?.method ?? 'GET').toUpperCase(),
          priority: (init as { priority?: string } | undefined)?.priority,
          ifNoneMatch: h.get('if-none-match'),
          signal: sig,
          aborted: Boolean(sig?.aborted),
          resolve: (r) => { done(); ok(r); },
          reject: (e) => { done(); err(e); },
        };
        const onAb = () => { rec.aborted = true; done(); err(Object.assign(new Error('Aborted'), { name: 'AbortError' })); };
        if (sig?.aborted) { onAb(); return; }
        sig?.addEventListener('abort', onAb, { once: true });
        reqs.push(rec);
        const immediate = auto?.(rec);
        if (immediate) rec.resolve(immediate);
      });
    }) as typeof fetch,
  });
  return { client, reqs, getActive: () => active, getMaxActive: () => maxActive, resetMax: () => { maxActive = active; } };
}

function mkMemOc(instanceId = 'inst-a', principalHash = 'alice', storeId = 'default') {
  const idb = idbMod.createIdbStorage({ instanceId, principalHash, storeId, indexedDB: null });
  const oc = ocMod.createOfflineCache({ idb, instanceId, principalHash, storeId });
  return { idb, oc, dispose: () => { oc.dispose(); idb.close(); } };
}

function mkFakeTarget(attrs: { cls: string; dataset: Record<string, string>; parentDataset?: Record<string, string> }): HTMLElement {
  const parent = attrs.parentDataset ? { dataset: attrs.parentDataset, closest: () => null } : null;
  const self = {
    dataset: attrs.dataset,
    classList: { contains: (c: string) => c === attrs.cls },
    contains: (n: unknown) => n === self,
    closest: (sel: string) => {
      if (sel.includes(`.${attrs.cls}`)) return self;
      if (attrs.dataset['action'] === 'load-diff' && sel.includes('load-diff')) return self;
      if (parent && (sel.includes('data-file-path') || sel.includes('data-slice-id'))) return parent;
      return null;
    },
  };
  return self as unknown as HTMLElement;
}

function mkMountHarness(opts: {
  params: Record<string, unknown>;
  sync?: { storeId: string; phase: 'live' | 'offline'; lastSeq: number; authRequired?: boolean };
  nav?: Record<string, unknown>;
  hidden?: boolean;
  paneInactive?: boolean;
}) {
  const renders: Array<{
    snapHash: string | null;
    tourId: string | null;
    files: Record<string, string>;
    fileLoading: string[];
    loading: boolean;
    loadingVisible: boolean;
    pickerLoading: boolean;
    pickerLoadingVisible: boolean;
    error: string | null;
    pickerError: string | null;
    offline: boolean;
    activeSliceId: string;
    unresolvedCount: number;
    hasReview: boolean;
  }> = [];
  let cb: DiffCallbacks | null = null;
  let rafSeq = 1;
  const rafs = new Map<number, () => void>();
  const flags = { hidden: Boolean(opts.hidden), paneInactive: Boolean(opts.paneInactive), connected: true };
  const nav: Record<string, unknown> = opts.nav ?? { onLine: true, connection: { saveData: false, effectiveType: '4g' } };
  const win = Object.assign(new EventTarget(), {
    innerWidth: 1440,
    navigator: nav,
    getComputedStyle: () => ({ getPropertyValue: () => '0' }),
    requestAnimationFrame: (fn: () => void) => { const id = rafSeq++; rafs.set(id, fn); return id; },
    cancelAnimationFrame: (id: number) => { rafs.delete(id); },
  });
  const doc = Object.assign(new EventTarget(), {
    defaultView: win,
    documentElement: {},
    activeElement: null,
    head: { appendChild: () => {} },
    get hidden() { return flags.hidden; },
    get visibilityState() { return flags.hidden ? 'hidden' : 'visible'; },
    querySelector: () => null,
    querySelectorAll: () => [],
    createElement: () => page,
  });
  const page = Object.assign(new EventTarget(), {
    ownerDocument: doc,
    hidden: false,
    get isConnected() { return flags.connected; },
    setAttribute: () => {},
    removeAttribute: () => {},
    getAttribute: () => null,
    closest: (sel: string) => (flags.paneInactive && sel.includes('data-pane-inactive') ? ({} as Element) : null),
    querySelector: () => null,
    querySelectorAll: () => [],
    remove: () => { flags.connected = false; },
    bind: (c: DiffCallbacks) => { cb = c; },
    getSplit: () => null,
    getStepper: () => null,
    getTreeScroll: () => null,
    getFilterInput: () => null,
    getComposerInput: () => null,
    findDiffView: () => null,
    morePopCloses: 0,
    closeMorePop: () => { page.morePopCloses++; },
    render: (st: DiffUiState) => {
      const files: Record<string, string> = {};
      for (const [p, fd] of st.fileDiffs) files[p] = fd.snapshot_hash;
      renders.push({
        snapHash: st.snapshot?.rev.snapshot_hash ?? null,
        tourId: st.tour?.tour_id ?? null,
        files,
        fileLoading: [...st.fileLoading],
        loading: st.loading,
        loadingVisible: st.loadingVisible,
        pickerLoading: st.pickerLoading,
        pickerLoadingVisible: st.pickerLoadingVisible,
        error: st.error,
        pickerError: st.pickerError,
        offline: st.offline,
        activeSliceId: st.activeSliceId,
        unresolvedCount: st.unresolvedCount,
        hasReview: Boolean(st.review),
      });
    },
  });
  const root = {
    ownerDocument: doc,
    closest: () => null,
    replaceChildren: () => {},
  } as unknown as HTMLElement;
  const paramSig = reactiveMod.signal<Record<string, unknown>>(opts.params);
  const paramSubs = new Set<(p: Record<string, unknown>) => void>();
  const params = {
    get value() { return paramSig.value; },
    set value(v: Record<string, unknown>) {
      paramSig.value = v;
      for (const fn of [...paramSubs]) fn(v);
    },
    peek: () => paramSig.peek(),
    subscribe: (fn: (p: Record<string, unknown>) => void) => {
      paramSubs.add(fn);
      return () => { paramSubs.delete(fn); };
    },
  };
  const sync = reactiveMod.signal({
    storeId: opts.sync?.storeId ?? 'default',
    phase: opts.sync?.phase ?? 'live',
    lastSeq: opts.sync?.lastSeq ?? 1,
    pendingCount: 0, conflictCount: 0, unknownCount: 0, uiUpdateAvailable: null,
    ...(opts.sync?.authRequired !== undefined ? { authRequired: opts.sync.authRequired } : {}),
  });
  const ac = new AbortController();
  const ctx = {
    signal: ac.signal,
    params,
    state: {
      sync,
      local: <T>(_scope: string, _key: string, init: T) => reactiveMod.signal<T>(init),
    },
    dispatch: async (_cmd: string, args: Record<string, unknown>) => {
      const { replace: _r, ...rest } = args;
      params.value = { ...params.peek(), ...rest };
    },
  } as unknown as Parameters<typeof app.mountDiffView>[1];
  const flushRaf = () => {
    for (const [id, fn] of [...rafs]) { rafs.delete(id); fn(); }
  };
  const fireIntent = (type: string, target: HTMLElement, extra: Record<string, unknown> = {}) => {
    const ev = new Event(type, { bubbles: type !== 'pointerenter' && type !== 'pointerleave' });
    Object.defineProperty(ev, 'target', { value: target, configurable: true });
    Object.assign(ev, extra);
    page.dispatchEvent(ev);
  };
  return { root, ctx, params, sync, ac, page, doc, win, nav, flags, renders, flushRaf, fireIntent, getCb: () => cb! };
}

describe('packages/diff/ui — S7a peekPage SWR, single-flight GETs, and bounded prefetch', () => {
  it('9. enforces 80ms dwell + cancel-on-leave, max-2 concurrency, 0ms pointerdown promotion, single-flight dedup, and bounded 100-file LRU', async (t) => {
    t.mock.timers.enable({ apis: ['setTimeout'] });
    const mock = mkDeferredClient('inst-a');
    let nowMs = 1_000;
    const d = api.createDiffApi(mock.client, () => 'default', { offlineCache: null, now: () => nowMs });
    try {
      // Hovering across 10 files in < 80 ms each fires 0 GETs; leaving cancels the last.
      for (let i = 0; i < 10; i++) {
        d.dwellPrefetch('hover', () => [{ kind: 'file', changeRef: 'git:HEAD', snapHash: 'sh-1', path: `f${i}.rs` }]);
        t.mock.timers.tick(50);
        d.cancelDwell('hover');
      }
      t.mock.timers.tick(200);
      assert.equal(mock.reqs.length, 0, 'rapid < 80ms hovers must fire 0 GETs');

      // Dwelling 79 ms fires 0; at 80 ms @imp/core/prefetch governs HTTP/1.1 concurrency at 1 (4 queued).
      d.dwellPrefetch('hover', () => [0, 1, 2, 3, 4].map((i) => ({
        kind: 'file' as const, changeRef: 'git:HEAD', snapHash: 'sh-1', path: `s${i}.rs`,
      })));
      t.mock.timers.tick(79);
      assert.equal(mock.reqs.length, 0);
      t.mock.timers.tick(1);
      assert.equal(mock.reqs.length, 1);
      assert.equal(mock.getMaxActive(), 1);
      assert.equal(mock.reqs[0]!.priority, 'low');
      assert.equal(d.cacheStats().prefetchQueued, 4);

      // Leaving cancels unpromoted in-flight + queued hover prefetches; pointerdown promotes at 0 ms
      // and preempts an active background hover/lookahead slot to keep concurrency <= 1.
      d.cancelDwell('hover');
      assert.equal(d.cacheStats().prefetchQueued, 0);
      assert.equal(mock.reqs[0]!.aborted, true, 'leaving cancels unpromoted hover prefetch');

      d.dwellPrefetch('hover', () => [{ kind: 'file', changeRef: 'git:HEAD', snapHash: 'sh-1', path: 'bg.rs' }]);
      t.mock.timers.tick(80);
      const bgReq = mock.reqs.at(-1)!;
      assert.match(bgReq.url, /path=bg\.rs/);
      assert.equal(bgReq.aborted, false);
      const countBeforeHot = mock.reqs.length;
      d.promotePrefetch([{ kind: 'file', changeRef: 'git:HEAD', snapHash: 'sh-1', path: 'hot.rs' }]);
      assert.equal(bgReq.aborted, true, 'preempted unpromoted background prefetch');
      assert.equal(mock.reqs.length, countBeforeHot + 1);
      const hotReq = mock.reqs.at(-1)!;
      assert.match(hotReq.url, /path=hot\.rs/);
      assert.equal(mock.getMaxActive(), 1, 'HTTP/1.1 concurrency stays <= 1 during promotion');

      // Click joins hot.rs single-flight (0 dup GETs), then cancelPrefetches preserves the consumed GET.
      const fgAc = new AbortController();
      const hotP = d.getFile('git:HEAD', 'sh-1', 'hot.rs', false, undefined, fgAc.signal);
      d.cancelPrefetches();
      assert.equal(mock.reqs.length, countBeforeHot + 1, 'click shares in-flight promoted GET');
      assert.equal(hotReq.aborted, false, 'joined foreground GET survives cancelPrefetches');
      hotReq.resolve(jsonRes(mkFileDiff('hot.rs', 'sh-1', 'hot-body'), 200, { etag: 'W/"hot-1"' }));
      const hot = await hotP;
      assert.equal(hot.hunks[0]!.lines[0]!.text, 'hot-body');

      // Already-warm target fires 0 prefetch GETs; ETag revalidation sends If-None-Match and handles 304.
      d.promotePrefetch([{ kind: 'file', changeRef: 'git:HEAD', snapHash: 'sh-1', path: 'hot.rs' }]);
      assert.equal(mock.reqs.length, 3, 'warm L1 target skipped by prefetch');
      const revalP = d.getFile('git:HEAD', 'sh-1', 'hot.rs', false, undefined, fgAc.signal);
      assert.equal(mock.reqs[3]!.ifNoneMatch, 'W/"hot-1"');
      mock.reqs[3]!.resolve(jsonRes(null, 304, { etag: 'W/"hot-1"' }));
      assert.equal((await revalP).hunks[0]!.lines[0]!.text, 'hot-body');

      // Abort-safe single-flight: aborting 1 of 2 callers keeps shared GET alive; aborting both cancels it.
      const a1 = new AbortController(), a2 = new AbortController();
      const p1 = d.getFile('git:HEAD', 'sh-1', 'dup.rs', false, undefined, a1.signal);
      const p2 = d.getFile('git:HEAD', 'sh-1', 'dup.rs', false, undefined, a2.signal);
      assert.equal(mock.reqs.length, 5);
      a1.abort();
      await assert.rejects(p1, { name: 'AbortError' });
      assert.equal(mock.reqs[4]!.aborted, false);
      a2.abort();
      await assert.rejects(p2, { name: 'AbortError' });
      assert.equal(mock.reqs[4]!.aborted, true);

      // Freshly prefetched snapshot marks freshPrefetch once within window, then clears on consume.
      d.promotePrefetch([{ kind: 'snapshot', changeRef: 'git:pf' }]);
      mock.reqs[5]!.resolve(jsonRes(mkSnap([mkFile({ path: 'a.rs' })], { change_ref: 'git:pf' })));
      await flushTicks(20);
      nowMs += 500;
      assert.equal(d.peekSnapshot('git:pf', '', '', undefined, true)?.freshPrefetch, true);
      assert.equal(d.peekSnapshot('git:pf', '', '', undefined, true)?.freshPrefetch, false);

      // Bounded L1 file-diff cache never exceeds DIFF_MAX_L1_FILES on a 100-file change.
      for (let i = 0; i < 100; i++) {
        const p = d.getFile('git:HEAD', 'sh-1', `bulk/f${i}.rs`, false, undefined, fgAc.signal);
        mock.reqs[mock.reqs.length - 1]!.resolve(jsonRes(mkFileDiff(`bulk/f${i}.rs`, 'sh-1')));
        await p;
      }
      assert.equal(d.cacheStats().files, types.DIFF_MAX_L1_FILES);
      assert.equal(d.peekFile('git:HEAD', 'sh-1', 'bulk/f0.rs', false), null);
      assert.ok(d.peekFile('git:HEAD', 'sh-1', 'bulk/f99.rs', false));

      // Strict read-only prefetch allowlist rejects mutating and non-prefetch endpoints.
      for (const ok of ['/api/diff/snapshot?change_ref=x', '/api/diff/tour?snapshot_hash=h', '/api/diff/file?path=a']) {
        assert.equal(api.isAllowedDiffPrefetchUrl(ok), true, ok);
      }
      for (const bad of ['/api/diff/reviews', '/api/diff/progress', '/api/diff/sync', '/api/diff/comments/1/reply', '/api/diff/comments/1/resolve', '/api/diff/changes', '/api/diff/review']) {
        assert.equal(api.isAllowedDiffPrefetchUrl(bad), false, bad);
      }
    } finally {
      d.dispose();
      assert.equal(d.cacheStats().files, 0);
      assert.equal(d.cacheStats().snapshots, 0);
      t.mock.timers.reset();
    }
  });

  it('10. gates prefetch strictly on offline, saveData, slow-2g/2g, metered/expensive, hidden/inactive pane, and disabled state', async (t) => {
    t.mock.timers.enable({ apis: ['setTimeout'] });
    const base = {
      offline: false,
      disabled: false,
      expensive: false,
      doc: { hidden: false, visibilityState: 'visible' as DocumentVisibilityState },
      nav: { onLine: true, connection: { saveData: false, effectiveType: '4g' } },
      el: { isConnected: true, hidden: false, closest: () => null },
      isActive: () => true,
    };
    assert.equal(dom.canDiffPrefetch(base), true);
    const blocked: Array<[string, Parameters<typeof dom.canDiffPrefetch>[0]]> = [
      ['sync offline', { ...base, offline: true }],
      ['navigator.onLine=false', { ...base, nav: { onLine: false } }],
      ['saveData', { ...base, nav: { onLine: true, connection: { saveData: true, effectiveType: '4g' } } }],
      ['slow-2g', { ...base, nav: { onLine: true, connection: { effectiveType: 'slow-2g' } } }],
      ['2g', { ...base, nav: { onLine: true, connection: { effectiveType: '2g' } } }],
      ['type=none', { ...base, nav: { onLine: true, connection: { type: 'none' } } }],
      ['metered', { ...base, nav: { onLine: true, connection: { metered: true } } }],
      ['connection.expensive', { ...base, nav: { onLine: true, connection: { expensive: true } } }],
      ['connection.isExpensive', { ...base, nav: { onLine: true, connection: { isExpensive: true } } }],
      ['connection.isConstrained', { ...base, nav: { onLine: true, connection: { isConstrained: true } } }],
      ['host expensive', { ...base, expensive: true }],
      ['document.hidden', { ...base, doc: { hidden: true, visibilityState: 'visible' } }],
      ['visibilityState=hidden', { ...base, doc: { hidden: false, visibilityState: 'hidden' } }],
      ['data-pane-inactive', { ...base, el: { isConnected: true, hidden: false, closest: (s: string) => (s.includes('data-pane-inactive="true"') ? ({} as Element) : null) } }],
      ['detached', { ...base, el: { isConnected: false, hidden: false, closest: () => null } }],
      ['hidden el', { ...base, el: { isConnected: true, hidden: true, closest: () => null } }],
      ['inactive view', { ...base, isActive: () => false }],
      ['disabled plugin', { ...base, disabled: true }],
    ];
    for (const [label, gate] of blocked) {
      assert.equal(dom.canDiffPrefetch(gate), false, `${label} must block prefetch`);
      const mock = mkDeferredClient('inst-a');
      const d = api.createDiffApi(mock.client, () => 'default', { offlineCache: null, canPrefetch: () => dom.canDiffPrefetch(gate) });
      d.dwellPrefetch('hover', () => [{ kind: 'file', changeRef: 'git:HEAD', snapHash: 'sh-1', path: 'a.rs' }]);
      d.promotePrefetch([{ kind: 'snapshot', changeRef: 'git:HEAD' }]);
      t.mock.timers.tick(200);
      assert.equal(mock.reqs.length, 0, `${label} must issue 0 prefetch GETs`);
      d.dispose();
    }
    t.mock.timers.reset();
  });

  it('11. partitions L1 + peekPage by (instanceId, principalHash, storeId), enforces snapshot_hash scoping, and wipes on store switch/401/BroadcastChannel/sign-out/unmount', async () => {
    const alice = mkMemOc('inst-a', 'alice', 'default');
    const bob = mkMemOc('inst-a', 'bob', 'default');
    const otherInst = mkMemOc('inst-b', 'alice', 'default');
    const sym = Symbol.for('imp.offlineCache.v1');
    const g = globalThis as Record<symbol, unknown>;
    const prevSym = g[sym];
    const snapH1 = mkSnap([mkFile({ path: 'a.rs', hunk_ids: ['h1'] })], {
      rev: { rev_id: '1', ordinal: 1, snapshot_hash: 'H1' },
    });
    const tourH1 = mkTour('H1', [{ slice_id: 's1', title: 'S1', role: 'core', rationale: '', hunk_refs: ['h1'], file_only_refs: [], default_expanded: true }]);
    const fdH1 = mkFileDiff('a.rs', 'H1', 'h1-code', 'git:HEAD', 'h1');
    const fdH2 = mkFileDiff('a.rs', 'H2', 'h2-code', 'git:HEAD', 'h1');
    try {
      // Seed alice via Symbol.for('imp.offlineCache.v1') discovery; verify null opt-out ignores it.
      g[sym] = alice.oc;
      const m1 = mkDeferredClient('inst-a', (r) => {
        if (r.url.startsWith('/api/diff/snapshot')) return jsonRes(snapH1, 200, { etag: 'W/"s1"' });
        if (r.url.startsWith('/api/diff/tour')) return jsonRes(tourH1, 200, { etag: 'W/"t1"' });
        if (r.url.includes('snapshot_hash=H1')) return jsonRes(fdH1);
        if (r.url.includes('snapshot_hash=H2')) return jsonRes(fdH2);
        return undefined;
      });
      const ac = new AbortController();
      let storeId = 'default';
      const purges: string[] = [];
      const a1 = api.createDiffApi(m1.client, () => storeId, { onPurge: (r) => purges.push(r) });
      await a1.getSnapshot('git:HEAD', '', '', undefined, ac.signal);
      await a1.getTour('git:HEAD', 'H1', null, ac.signal);
      await a1.getFile('git:HEAD', 'H1', 'a.rs', false, undefined, ac.signal);
      await flushTicks(20);
      assert.ok(alice.oc.peekPage(types.DIFF_META_SNAP_KEY));
      assert.ok(alice.oc.peekPage(types.DIFF_FILES_SNAP_KEY));

      // Immutable snapshot_hash scoping: H2 never sees H1 file or tour.
      assert.equal(a1.peekFile('git:HEAD', 'H2', 'a.rs', false), null);
      assert.equal(a1.peekTour('git:HEAD', 'H2', null), null);
      assert.equal(a1.peekFile('git:HEAD', 'H1', 'a.rs', false)?.hunks[0]!.lines[0]!.text, 'h1-code');

      // Explicit null opt-out and distinct (instanceId, principalHash, storeId) never read alice's data.
      const optedOut = api.createDiffApi(m1.client, () => 'default', { offlineCache: null });
      assert.equal(optedOut.peekSnapshot('git:HEAD', '', ''), null);
      optedOut.dispose();
      const bobApi = api.createDiffApi(m1.client, () => 'default', { offlineCache: bob.oc });
      assert.equal(bobApi.peekSnapshot('git:HEAD', '', ''), null);
      bobApi.dispose();
      const wrongPrincipal = api.createDiffApi(m1.client, () => 'default', { offlineCache: alice.oc, getPrincipalHash: () => 'bob' });
      assert.equal(wrongPrincipal.peekSnapshot('git:HEAD', '', ''), null);
      wrongPrincipal.dispose();
      const wrongInst = api.createDiffApi(m1.client, () => 'default', { offlineCache: alice.oc, getInstanceId: () => 'inst-b' });
      assert.equal(wrongInst.peekSnapshot('git:HEAD', '', ''), null);
      wrongInst.dispose();

      // Store switch synchronously wipes L1 and aborts in-flight prefetch.
      a1.promotePrefetch([{ kind: 'file', changeRef: 'git:HEAD', snapHash: 'H3', path: 'slow.rs' }]);
      const slowPf = m1.reqs[m1.reqs.length - 1]!;
      assert.equal(slowPf.aborted, false);
      storeId = 'store-2';
      assert.equal(a1.syncScope(), true);
      assert.equal(slowPf.aborted, true);
      assert.equal(a1.cacheStats().snapshots, 0);
      assert.equal(a1.cacheStats().files, 0);
      assert.equal(a1.peekSnapshot('git:HEAD', '', ''), null);
      assert.deepEqual(purges, ['scope']);
      a1.dispose();

      // Unmount wiped a1 L1, while fresh mount in same partition hydrates synchronously from peekPage.
      const m2 = mkDeferredClient('inst-a');
      const a2 = api.createDiffApi(m2.client, () => 'default', { offlineCache: alice.oc });
      assert.equal(a2.peekSnapshot('git:HEAD', '', '')?.data.rev.snapshot_hash, 'H1');
      assert.equal(a2.peekTour('git:HEAD', 'H1', null)?.data.tour_id, 'tour:H1');
      assert.equal(a2.peekFile('git:HEAD', 'H1', 'a.rs', false)?.snapshot_hash, 'H1');
      assert.equal(m2.reqs.length, 0);

      // Cold L1 miss falls back to async getPage.
      const savedMeta = alice.oc.peekPage(types.DIFF_META_SNAP_KEY);
      const savedFiles = alice.oc.peekPage(types.DIFF_FILES_SNAP_KEY);
      const coldOc: DiffOfflineCacheLike = {
        partition: alice.oc.partition,
        peekPage: () => null,
        getPage: async <T>(k: string) => ((k === types.DIFF_META_SNAP_KEY ? savedMeta : k === types.DIFF_FILES_SNAP_KEY ? savedFiles : null) as unknown as { payload: T } | null),
        putPage: async () => true,
      };
      const coldApi = api.createDiffApi(m2.client, () => 'default', { offlineCache: coldOc });
      assert.equal(coldApi.peekSnapshot('git:HEAD', '', ''), null);
      assert.equal((await coldApi.readSnapshot('git:HEAD', '', ''))?.rev.snapshot_hash, 'H1');
      assert.equal((await coldApi.readFile('git:HEAD', 'H1', 'a.rs', false))?.snapshot_hash, 'H1');
      coldApi.dispose();

      // 401 wipes L1 + host offlineCache L1 synchronously and aborts in-flight prefetch.
      a2.promotePrefetch([{ kind: 'file', changeRef: 'git:HEAD', snapHash: 'H1', path: 'pf.rs' }]);
      const pfReq = m2.reqs[0]!;
      const authP = a2.getSnapshot('git:HEAD', '', '', undefined, ac.signal);
      m2.reqs[1]!.resolve(jsonRes({ error: 'unauthorized' }, 401));
      await assert.rejects(authP, { status: 401 });
      assert.equal(pfReq.aborted, true);
      assert.equal(a2.cacheStats().snapshots, 0);
      assert.equal(a2.cacheStats().files, 0);
      assert.equal(alice.oc.peekPage(types.DIFF_META_SNAP_KEY), null);
      assert.equal(alice.oc.peekPage(types.DIFF_FILES_SNAP_KEY), null);

      // Re-seed alice + otherInst; BroadcastChannel cache-purge wipes alice only and aborts prefetch.
      const mOther = mkDeferredClient('inst-b', () => jsonRes(snapH1));
      const bApi = api.createDiffApi(mOther.client, () => 'default', { offlineCache: otherInst.oc });
      await bApi.getSnapshot('git:HEAD', '', '', undefined, ac.signal);
      const reseedP = a2.getSnapshot('git:HEAD', '', '', undefined, ac.signal);
      m2.reqs[m2.reqs.length - 1]!.resolve(jsonRes(snapH1));
      await reseedP;
      await flushTicks(20);
      a2.promotePrefetch([{ kind: 'file', changeRef: 'git:HEAD', snapHash: 'H1', path: 'bc.rs' }]);
      const bcPf = m2.reqs[m2.reqs.length - 1]!;
      const bc = new BroadcastChannel('imp-ui-v2:cache-purge');
      bc.postMessage({ dbName: alice.oc.partition.dbName, instanceId: 'inst-a' });
      const deadline = Date.now() + 1_000;
      while ((a2.cacheStats().snapshots > 0 || alice.oc.peekPage(types.DIFF_META_SNAP_KEY) !== null) && Date.now() < deadline) {
        await new Promise((r) => setTimeout(r, 5));
      }
      bc.close();
      assert.equal(a2.cacheStats().snapshots, 0, 'BroadcastChannel purge wiped alice L1');
      assert.equal(bcPf.aborted, true, 'BroadcastChannel purge aborted in-flight prefetch');
      assert.equal(a2.peekSnapshot('git:HEAD', '', ''), null);
      assert.ok(bApi.peekSnapshot('git:HEAD', '', ''), 'other instance untouched by scoped purge');

      // Sign-out purgeInstance wipes synchronously via onCrossTabPurge.
      const reseed2 = a2.getSnapshot('git:HEAD', '', '', undefined, ac.signal);
      m2.reqs[m2.reqs.length - 1]!.resolve(jsonRes(snapH1));
      await reseed2;
      await flushTicks(20);
      const purgeP = idbMod.purgeInstance('inst-a', { indexedDB: null });
      assert.equal(a2.cacheStats().snapshots, 0, 'purgeInstance wipes L1 synchronously');
      assert.equal(a2.peekSnapshot('git:HEAD', '', ''), null);
      assert.ok(bApi.peekSnapshot('git:HEAD', '', ''), 'other instance still intact');
      await purgeP;

      a2.dispose();
      bApi.dispose();
    } finally {
      if (prevSym === undefined) delete g[sym]; else g[sym] = prevSym;
      alice.dispose();
      bob.dispose();
      otherInst.dispose();
    }
  });

  it('12. mountDiffView delivers frame-0 peekPage zero-flash, 120ms quiet cold load, slice[i+1] & intent prefetch, offline cache read, and H1->H2 isolation', async (t) => {
    t.mock.timers.enable({ apis: ['setTimeout'] });
    const files = [
      mkFile({ path: 's0.rs', hunk_ids: ['h0'] }),
      mkFile({ path: 's1.rs', hunk_ids: ['h1'] }),
      mkFile({ path: 's2.rs', hunk_ids: ['h2'] }),
    ];
    const snapH1 = mkSnap(files, { rev: { rev_id: '1', ordinal: 1, snapshot_hash: 'H1' } });
    const snapH2 = mkSnap(files, { rev: { rev_id: '2', ordinal: 2, snapshot_hash: 'H2' } });
    const tourH1 = mkTour('H1', [
      { slice_id: 'sl-0', title: 'Zero', role: 'core', rationale: '', hunk_refs: ['h0'], file_only_refs: [], default_expanded: true },
      { slice_id: 'sl-1', title: 'One', role: 'core', rationale: '', hunk_refs: ['h1'], file_only_refs: [], default_expanded: false },
      { slice_id: 'sl-2', title: 'Two', role: 'core', rationale: '', hunk_refs: ['h2'], file_only_refs: [], default_expanded: false },
    ]);
    const alice = mkMemOc('inst-a', 'alice', 'default');
    try {
      // (a) Cold uncached open stays quiet for 0-119 ms, reveals loadingVisible at 120 ms.
      const coldMock = mkDeferredClient('inst-a');
      const h1 = mkMountHarness({ params: { view: 'diff', change: 'git:HEAD', tab: 'tour' } });
      app.mountDiffView(h1.root, h1.ctx, { client: coldMock.client, offlineCache: alice.oc, diffViewCssUrl: '' });
      assert.equal(h1.renders.length, 1, 'synchronous frame-0 quiet render');
      assert.equal(h1.renders[0]!.snapHash, null);
      assert.equal(h1.renders[0]!.loadingVisible, false);
      t.mock.timers.tick(119);
      h1.flushRaf();
      assert.equal(h1.renders[h1.renders.length - 1]!.loadingVisible, false);
      t.mock.timers.tick(1);
      h1.flushRaf();
      assert.equal(h1.renders[h1.renders.length - 1]!.loadingVisible, true);

      // Resolve snapshot + tour + s0.rs (only sl-0 is expanded); slice[i+1] (s1.rs) prefetches after 80 ms dwell.
      coldMock.reqs.find((r) => r.url.startsWith('/api/diff/snapshot'))!.resolve(jsonRes(snapH1, 200, { etag: 'W/"H1"' }));
      await flushTicks(12);
      coldMock.reqs.find((r) => r.url.startsWith('/api/diff/changes'))?.resolve(jsonRes({ schema_version: 1, providers: [], page: { items: [] } }));
      coldMock.reqs.find((r) => r.url.startsWith('/api/diff/review'))?.resolve(jsonRes({ schema_version: 1, change_ref: 'git:HEAD', change_key: 'ck-1', comments: [], unresolved_count: 0 }));
      coldMock.reqs.find((r) => r.url.startsWith('/api/diff/tour'))!.resolve(jsonRes(tourH1, 200, { etag: 'W/"T1"' }));
      await flushTicks(12);
      const s0Req = coldMock.reqs.find((r) => r.url.includes('path=s0.rs'));
      assert.ok(s0Req, 'expanded slice[0] file fetched');
      assert.equal(coldMock.reqs.some((r) => r.url.includes('path=s1.rs')), false, 'slice[1] lookahead yields while foreground s0.rs is in flight');
      s0Req.resolve(jsonRes(mkFileDiff('s0.rs', 'H1', 's0-h1', 'git:HEAD', 'h0')));
      await flushTicks(20);
      h1.flushRaf();

      const s1Reqs = coldMock.reqs.filter((r) => r.url.includes('path=s1.rs'));
      assert.equal(s1Reqs.length, 1, 'slice[i+1] prefetched via lookahead once s0.rs completes');
      assert.equal(s1Reqs[0]!.priority, 'low');
      assert.equal(coldMock.reqs.some((r) => r.url.includes('path=s2.rs')), false, 'slice[i+2] not prefetched yet');

      // Keyboard focus dwell < 120ms on sl-2 cancels on focusout; pointerdown promotes at 0ms and joins click.
      const sl2Btn = mkFakeTarget({ cls: 'df-slice-nav-btn', dataset: { sliceId: 'sl-2' } });
      h1.fireIntent('focusin', sl2Btn);
      t.mock.timers.tick(100);
      h1.fireIntent('focusout', sl2Btn);
      t.mock.timers.tick(150);
      assert.equal(coldMock.reqs.some((r) => r.url.includes('path=s2.rs')), false, 'focus-move cancelled dwell');

      h1.fireIntent('pointerdown', sl2Btn, { button: 0 });
      const s2Reqs = coldMock.reqs.filter((r) => r.url.includes('path=s2.rs'));
      assert.equal(s2Reqs.length, 1, 'pointerdown promoted sl-2 at 0ms');
      h1.getCb().onSelectSlice('sl-2');
      assert.equal(coldMock.reqs.filter((r) => r.url.includes('path=s2.rs')).length, 1, 'click joined in-flight s2.rs with 0 dup GETs');
      assert.equal(s1Reqs[0]!.aborted, true, 'navigation to sl-2 cancelled background s1.rs prefetch');
      assert.equal(s2Reqs[0]!.aborted, false);
      s2Reqs[0]!.resolve(jsonRes(mkFileDiff('s2.rs', 'H1', 's2-h1', 'git:HEAD', 'h2')));
      await flushTicks(20);
      h1.ac.abort();

      // (b) Warm remount paints H1 snapshot, tour, and s0.rs synchronously on frame 0 (0 flash),
      //     then advancing H1 -> H2 never renders H1 hunks under H2.
      const warmMock = mkDeferredClient('inst-a');
      const h2 = mkMountHarness({ params: { view: 'diff', change: 'git:HEAD', tab: 'tour' } });
      app.mountDiffView(h2.root, h2.ctx, { client: warmMock.client, offlineCache: alice.oc, diffViewCssUrl: '' });
      assert.equal(h2.renders[0]!.snapHash, 'H1', 'frame-0 snapshot from peekPage');
      assert.equal(h2.renders[0]!.tourId, 'tour:H1', 'frame-0 tour from peekPage');
      assert.equal(h2.renders[0]!.files['s0.rs'], 'H1', 'frame-0 file diff from peekPage');
      assert.equal(h2.renders[0]!.loadingVisible, false, '0 warm skeleton flash');
      assert.equal(warmMock.reqs.some((r) => r.url.includes('path=s0.rs')), false, 'immutable H1 file served from L1');

      // Revalidation advances snapshot H1 -> H2.
      const snapReval = warmMock.reqs.find((r) => r.url.startsWith('/api/diff/snapshot'))!;
      assert.equal(snapReval.ifNoneMatch, 'W/"H1"');
      snapReval.resolve(jsonRes(snapH2, 200, { etag: 'W/"H2"' }));
      await flushTicks(12);
      h2.flushRaf();
      for (const r of h2.renders) {
        if (r.snapHash === 'H2') {
          assert.notEqual(r.tourId, 'tour:H1', 'never display H1 tour under H2');
          assert.ok(Object.values(r.files).every((sh) => sh === 'H2'), 'never display H1 hunks under H2');
        }
      }

      // Store switch via sync signal wipes rendered state synchronously and reloads with store_id=store-b.
      h2.sync.value = { ...h2.sync.peek(), storeId: 'store-b' };
      assert.equal(h2.renders[h2.renders.length - 1]!.snapHash, null);
      assert.ok(warmMock.reqs.some((r) => r.url.includes('/api/diff/snapshot?store_id=store-b')));
      h2.ac.abort();

      // (c) Offline / saveData / 2g / data-pane-inactive: 0 prefetch GETs, explicit click reads cached L1/IDB cleanly.
      const offOc = mkMemOc('inst-a', 'alice', 'default');
      const seedMock = mkDeferredClient('inst-a', (r) => {
        if (r.url.startsWith('/api/diff/snapshot')) return jsonRes(snapH1);
        if (r.url.startsWith('/api/diff/tour')) return jsonRes(tourH1);
        if (r.url.includes('path=s0.rs')) return jsonRes(mkFileDiff('s0.rs', 'H1', 's0-h1', 'git:HEAD', 'h0'));
        if (r.url.includes('path=s1.rs')) return jsonRes(mkFileDiff('s1.rs', 'H1', 's1-h1', 'git:HEAD', 'h1'));
        return undefined;
      });
      const seeder = api.createDiffApi(seedMock.client, () => 'default', { offlineCache: offOc.oc });
      const sAc = new AbortController();
      await seeder.getSnapshot('git:HEAD', '', '', undefined, sAc.signal);
      await seeder.getTour('git:HEAD', 'H1', null, sAc.signal);
      await seeder.getFile('git:HEAD', 'H1', 's0.rs', false, undefined, sAc.signal);
      await seeder.getFile('git:HEAD', 'H1', 's1.rs', false, undefined, sAc.signal);
      await flushTicks(20);
      seeder.dispose();

      const offMock = mkDeferredClient('inst-a');
      const h3 = mkMountHarness({
        params: { view: 'diff', change: 'git:HEAD', tab: 'tour' },
        sync: { storeId: 'default', phase: 'offline', lastSeq: 1 },
        nav: { onLine: false },
      });
      app.mountDiffView(h3.root, h3.ctx, { client: offMock.client, offlineCache: offOc.oc, diffViewCssUrl: '' });
      assert.equal(h3.renders[0]!.snapHash, 'H1', 'offline open serves cached snapshot on frame 0');
      assert.equal(h3.renders[0]!.tourId, 'tour:H1');
      assert.equal(h3.renders[0]!.files['s0.rs'], 'H1');
      h3.getCb().onSelectSlice('sl-1');
      assert.equal(h3.renders[h3.renders.length - 1]!.files['s1.rs'], 'H1', 'explicit offline click reads cached s1.rs');
      t.mock.timers.tick(200);
      assert.equal(offMock.reqs.length, 0, '0 network or prefetch GETs on cached offline open + click');

      // Go online with saveData, then 2g, then data-pane-inactive: still 0 prefetch GETs for uncached sl-2.
      h3.nav['onLine'] = true;
      h3.nav['connection'] = { saveData: true, effectiveType: '4g' };
      h3.sync.value = { ...h3.sync.peek(), phase: 'live' };
      h3.fireIntent('pointerdown', sl2Btn, { button: 0 });
      h3.nav['connection'] = { saveData: false, effectiveType: '2g' };
      h3.fireIntent('pointerdown', sl2Btn, { button: 0 });
      h3.nav['connection'] = { saveData: false, effectiveType: '4g' };
      h3.flags.paneInactive = true;
      h3.fireIntent('pointerdown', sl2Btn, { button: 0 });
      t.mock.timers.tick(200);
      assert.equal(offMock.reqs.filter((r) => r.priority === 'low').length, 0, '0 prefetch under saveData/2g/inactive pane');

      // sync.authRequired = true wipes rendered state and host offlineCache synchronously.
      h3.sync.value = { ...h3.sync.peek(), authRequired: true };
      assert.equal(h3.renders[h3.renders.length - 1]!.snapHash, null);
      assert.equal(h3.renders[h3.renders.length - 1]!.error, 'Sign in required.');
      assert.equal(offOc.oc.peekPage(types.DIFF_META_SNAP_KEY), null);
      h3.ac.abort();
      offOc.dispose();
    } finally {
      alice.dispose();
      t.mock.timers.reset();
    }
  });

  it('13. avoids dead controls, duplicate topbar Review, schemeless external URLs, redundant renders, and unrelated SSE refetches', async (t) => {
    t.mock.timers.enable({ apis: ['setTimeout'] });
    try {
      // Zero root :has() in workbench shell.css and containment + touch-action + hidden disabled gap buttons in diff.css.
      const shellCss = readFileSync(resolve(REPO_ROOT, 'packages/workbench/ui/shell.css'), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
      assert.doesNotMatch(shellCss, /\b(?:html|body):has\(|:root:has\(/);
      const diffCss = readFileSync(resolve(DIFF_UI, 'diff.css'), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
      assert.match(diffCss, /content-visibility:\s*auto/);
      assert.match(diffCss, /touch-action:\s*manipulation/);
      assert.match(diffCss, /\[data-part='gap'\]\[data-disabled\]\s+\.imp-dv-gap-actions\s*\{\s*display:\s*none;/);

      // No permanently disabled publish-review stub or unbacked publish-state selects in diff_review_render.ts.
      const revSrc = readFileSync(resolve(DIFF_UI, 'diff_review_render.ts'), 'utf8');
      assert.doesNotMatch(revSrc, /publish-review|composer-publish|reply-publish/);

      // Absolute http(s) external URL guard rejects schemeless short links, relative paths, and unsafe schemes.
      assert.equal(dom.isSafeExternalUrl('https://example.invalid/r/42'), true);
      assert.equal(dom.isSafeExternalUrl('http://example.invalid/doc#a'), true);
      assert.equal(dom.isSafeExternalUrl('docs/advice#rule'), false);
      assert.equal(dom.isSafeExternalUrl('/local/path'), false);
      assert.equal(dom.isSafeExternalUrl('javascript:alert(1)'), false);
      assert.equal(dom.isSafeExternalUrl('mailto:a@example.invalid'), false);
      assert.equal(dom.isSafeExternalUrl(''), false);

      // setText updates an existing single Text node via nodeValue (0 childList replacement).
      let tcWrites = 0;
      const txt = { nodeType: 3, nodeValue: 'Hunk 1/9' };
      const fakeEl = {
        firstChild: txt,
        lastChild: txt,
        get textContent() { return txt.nodeValue; },
        set textContent(v: string) { tcWrites++; txt.nodeValue = v; },
      } as unknown as Node;
      dom.setText(fakeEl, 'Hunk 1/9');
      dom.setText(fakeEl, 'Hunk 2/9');
      assert.equal(txt.nodeValue, 'Hunk 2/9');
      assert.equal(tcWrites, 0);

      // createChromeEmitter clears view-actions (no duplicate topbar diff-review icon) and still updates breadcrumbs.
      const evs: Array<{ type: string; detail: Record<string, unknown> }> = [];
      const fakePage = { dispatchEvent: (e: Event) => { evs.push({ type: e.type, detail: (e as CustomEvent<Record<string, unknown>>).detail }); return true; } } as unknown as HTMLElement;
      const cac = new AbortController();
      const emit = dom.createChromeEmitter(fakePage, true, cac.signal);
      const snap = mkSnap([mkFile({ path: 's0.rs', hunk_ids: ['h0'] })], {
        change_ref: 'git:p1', change_key: 'ck-p1',
        rev: { rev_id: '1', ordinal: 1, snapshot_hash: 'H1' },
        revisions: [{ rev_id: '1', ordinal: 1, snapshot_hash: 'H1' }],
      });
      emit(snap, 'git:p1', 'task-1');
      emit(snap, 'git:p1', 'task-1');
      const va = evs.filter((e) => e.type === 'imp-workbench-view-actions');
      assert.equal(va.length, 1);
      assert.deepEqual(va[0]!.detail['actions'], []);
      assert.equal(evs.filter((e) => e.type === 'imp-workbench-detail').length, 1);
      cac.abort();

      // Store delta filter: ignores unrelated heartbeats/chat/other tasks/dsnap, fires on diff/linked-task/resync.
      const linked = new Set(['task-77']);
      const mkNode = (id: string, tags: string[]) => ({ id, tags, body: {}, owner: 'agent:a', version: 1, updated_at: 1 });
      const mkDelta = (ops: Extract<DiffStoreDeltaEvent, { kind: 'delta' }>['ops']): DiffStoreDeltaEvent => ({ kind: 'delta', txSeq: 1, lastSeq: 2, ops });
      assert.equal(dom.isDiffRelevantDelta(mkDelta([{ kind: 'put_node', node: mkNode('agent:w1', ['agent']) }]), linked), false);
      assert.equal(dom.isDiffRelevantDelta(mkDelta([{ kind: 'put_node', node: mkNode('task-99', ['task']) }]), linked), false);
      assert.equal(dom.isDiffRelevantDelta(mkDelta([{ kind: 'put_node', node: mkNode('dsnap:ck-p1', ['diff_snapshot']) }]), linked), false);
      assert.equal(dom.isDiffRelevantDelta(mkDelta([{ kind: 'emit_event', eventKind: 'message', target: 'node:msg-1' }]), linked), false);
      assert.equal(dom.isDiffRelevantDelta(mkDelta([{ kind: 'emit_event', eventKind: 'diff.comment.replied', target: 'node:dcmt-1' }]), linked), true);
      assert.equal(dom.isDiffRelevantDelta(mkDelta([{ kind: 'put_node', node: mkNode('dcmt-1', ['diff_comment']) }]), linked), true);
      assert.equal(dom.isDiffRelevantDelta(mkDelta([{ kind: 'set_tags', id: 'custom-1', tags: ['diff_tour'], version: 2, updated_at: 2 }]), linked), true);
      assert.equal(dom.isDiffRelevantDelta(mkDelta([{ kind: 'delete_node', id: 'dprog:ck:1' }]), linked), true);
      assert.equal(dom.isDiffRelevantDelta(mkDelta([{ kind: 'put_node', node: mkNode('task-77', ['task']) }]), linked), true);
      assert.equal(dom.isDiffRelevantDelta(mkDelta([{ kind: 'put_edge', edge: { src: 'task-77', dst: 'node:agent:w', kind: 'assigned_to', created_at: 1 } }]), linked), true);
      assert.equal(dom.isDiffRelevantDelta(mkDelta([{ kind: 'delete_edge', src: 'task-99', dst: 'node:dcmt-1', edgeKind: 'derived_from' }]), linked), true);
      assert.equal(dom.isDiffRelevantDelta({ kind: 'resync', reason: 'gap_exceeded' }, linked), true);

      // mountDiffView: unchanged onHunkFocus/onSameSnapshot/onLeaveView/composer-typing/unchanged-review skip renders;
      // unrelated lastSeq + delta skip /api/diff/review; relevant delta refetches and unchanged payload skips render.
      const tour = mkTour('H1', [{ slice_id: 'sl-0', title: 'Core', role: 'core', rationale: 'r', hunk_refs: ['h0'], file_only_refs: [], default_expanded: true }], 'tour:H1', 'synthesized');
      let revVer = 1;
      const revResp = (ver: number) => ({
        schema_version: 1, change_ref: 'git:p1', change_key: 'ck-p1',
        review: null, unresolved_count: 1,
        comments: [{
          id: 'c1', version: ver, change_ref: 'git:p1', change_key: 'ck-p1',
          kind: 'action', status: 'open', publish_state: 'published', is_reply: false,
          anchor: { kind: 'change', rev_id: '1', snapshot_hash: 'H1' },
          body: `v${ver}`, author: { id: 'a', display_name: 'A', kind: 'human' },
          linked_task_ids: ['task-77'], created_at_ms: 1, updated_at_ms: ver,
        }],
      });
      const mock = mkDeferredClient('inst-perf', (req) => {
        if (req.url.startsWith('/api/diff/snapshot')) return jsonRes(snap);
        if (req.url.startsWith('/api/diff/changes')) return jsonRes({ schema_version: 1, page: { items: [] }, providers: [], review_providers: [] });
        if (req.url.startsWith('/api/diff/tour')) return jsonRes(tour);
        if (req.url.startsWith('/api/diff/file')) return jsonRes(mkFileDiff('s0.rs', 'H1', 'fn a() {}', 'git:p1', 'h0'));
        if (req.url.startsWith('/api/diff/review')) return jsonRes(revResp(revVer));
        if (req.url.startsWith('/api/tasks/task-77')) return jsonRes({ task: { id: 'task-77', status: 'todo', title: 'T' } });
        return undefined;
      });
      const h = mkMountHarness({ params: { view: 'diff', change: 'git:p1', tab: 'tour' } });
      let deltaFn: ((ev: DiffStoreDeltaEvent) => void) | null = null;
      app.mountDiffView(h.root, h.ctx, {
        client: mock.client,
        offlineCache: null,
        diffViewCssUrl: '',
        subscribeStoreDelta: (fn) => { deltaFn = fn; return () => { deltaFn = null; }; },
      });
      await flushTicks();
      t.mock.timers.tick(200);
      await flushTicks();
      h.flushRaf();

      const r0 = h.renders.length;
      h.getCb().onHunkFocus('s0.rs', 'h0');
      h.flushRaf();
      assert.equal(h.renders.length, r0, 'duplicate onHunkFocus must not schedule render');

      h.params.value = { view: 'diff', change: 'git:p1', tab: 'tour' };
      h.flushRaf();
      assert.equal(h.renders.length, r0, 'unchanged same-snapshot params must not schedule render');

      // Composer typing only re-renders when empty<->non-empty or kind changes.
      h.getCb().onOpenChangeComment();
      const rOpen = h.renders.length;
      h.getCb().onComposerPatch({ body: 'a' });
      h.flushRaf();
      assert.equal(h.renders.length, rOpen + 1, 'empty -> non-empty enables Save');
      h.getCb().onComposerPatch({ body: 'ab' });
      h.flushRaf();
      assert.equal(h.renders.length, rOpen + 1, 'non-empty -> non-empty skips full-page render');
      h.getCb().onComposerPatch({ kind: 'note' });
      h.flushRaf();
      assert.equal(h.renders.length, rOpen + 2, 'kind change re-renders');
      h.getCb().onComposerCancel();
      h.flushRaf();

      // Unrelated lastSeq & delta cause 0 review GETs.
      const revGets0 = mock.reqs.filter((r) => r.url.startsWith('/api/diff/review')).length;
      h.sync.value = { ...h.sync.peek(), lastSeq: 99 };
      deltaFn!(mkDelta([{ kind: 'put_node', node: mkNode('agent:w1', ['agent']) }]));
      t.mock.timers.tick(1000);
      await flushTicks();
      assert.equal(mock.reqs.filter((r) => r.url.startsWith('/api/diff/review')).length, revGets0, 'unrelated SSE skips review GET');

      // Relevant delta triggers 1 review GET; unchanged payload skips render; bumped version renders.
      const rBeforeSse = h.renders.length;
      deltaFn!(mkDelta([{ kind: 'emit_event', eventKind: 'diff.review.synced', target: 'node:drev:ck-p1' }]));
      t.mock.timers.tick(500);
      await flushTicks();
      h.flushRaf();
      assert.equal(mock.reqs.filter((r) => r.url.startsWith('/api/diff/review')).length, revGets0 + 1);
      assert.equal(h.renders.length, rBeforeSse, 'unchanged review response skips render');

      revVer = 2;
      deltaFn!(mkDelta([{ kind: 'put_node', node: mkNode('task-77', ['task']) }]));
      t.mock.timers.tick(500);
      await flushTicks();
      h.flushRaf();
      assert.equal(mock.reqs.filter((r) => r.url.startsWith('/api/diff/review')).length, revGets0 + 2);
      assert.equal(h.renders.length, rBeforeSse + 1, 'updated comment version triggers render');

      // Leaving view with all overlays already closed still closes morePop and skips render; hidden relevant delta replays on return.
      const rLeave = h.renders.length;
      const closes0 = h.page.morePopCloses;
      h.params.value = { view: 'chat' };
      h.flushRaf();
      assert.equal(h.page.morePopCloses, closes0 + 1, 'leaving view closes overflow popover');
      assert.equal(h.renders.length, rLeave, 'leaving view with closed overlays skips render');
      deltaFn!(mkDelta([{ kind: 'emit_event', eventKind: 'diff.comment.resolved', target: 'node:dcmt-1' }]));
      t.mock.timers.tick(500);
      assert.equal(mock.reqs.filter((r) => r.url.startsWith('/api/diff/review')).length, revGets0 + 2, 'deferred while inactive');
      h.params.value = { view: 'diff', change: 'git:p1', tab: 'tour' };
      t.mock.timers.tick(500);
      await flushTicks();
      assert.equal(mock.reqs.filter((r) => r.url.startsWith('/api/diff/review')).length, revGets0 + 3, 'replayed on return');

      h.ac.abort();
      assert.equal(deltaFn, null, 'delta listener unsubscribed on abort');
    } finally {
      t.mock.timers.reset();
    }
  });

  it('14. task-353: createDiffReviewOverlay & createDiffReviewOps serialize progress, roll back 500/409, fence stale GETs, and guard offline/401', async () => {
    const mkCmt = (id: string, status: 'open' | 'resolved' = 'open', version = 1): DiffCommentView => ({
      id, version, change_ref: 'git:HEAD', change_key: 'ck-1', kind: 'action', status,
      publish_state: 'published', is_reply: false,
      anchor: { kind: 'file', path: 'a.ts', rev_id: '1', snapshot_hash: 'sh-1' },
      body: `body ${id}`, author: { id: 'u1', display_name: 'Alice', kind: 'human' },
      created_at_ms: 1, updated_at_ms: 1,
    });
    const ov = dom.createDiffReviewOverlay();
    const mkProg = (version: number, hashes: string[]) => ({
      id: 'pr-1', version, change_key: 'ck-1', principal: 'human:dev',
      last_seen_rev: '1', reviewed_hashes: hashes, updated_at_ms: version,
    });
    let proj = ov.apply({ comments: [mkCmt('c1'), mkCmt('c2')], unresolved_count: 2, progress: mkProg(1, []) }, true, ov.stamp());
    const toastEvents: Array<{ kind: string; title?: string; tone?: string }> = [];
    const fakeToasts = {
      emit: (o: { title?: string; tone?: string }) => { toastEvents.push({ kind: 'emit', title: o.title, tone: o.tone }); return null; },
      open: (title: string) => { toastEvents.push({ kind: 'open', title, tone: 'info' }); return { title } as never; },
      settle: (_el: unknown, o: { title?: string; tone?: string }) => { toastEvents.push({ kind: 'settle', title: o.title, tone: o.tone }); },
      dismiss: (el: unknown) => { if (el) toastEvents.push({ kind: 'dismiss' }); },
      clear: () => { toastEvents.push({ kind: 'clear' }); },
    };
    const saves: Array<{ body: Record<string, unknown>; res: (v: unknown) => void; rej: (e: unknown) => void }> = [];
    const ac = new AbortController();
    let offline = false, gen = 1, reloads = 0, flushes = 0, notice = '';
    const busy = new Set<string>();
    const ops = api.createDiffReviewOps({
      api: { saveProgress: (body: Record<string, unknown>) => new Promise((res, rej) => saves.push({ body, res, rej })) } as never,
      toasts: fakeToasts as never,
      busy, isOffline: () => offline, gen: () => gen, isLive: (g) => g === gen && !ac.signal.aborted,
      sig: () => ac.signal, sync: () => { proj = ov.project(); }, flush: () => { flushes++; },
      schedule: () => {}, say: () => {}, setNotice: (m) => { notice = m; },
      reload: async () => { reloads++; }, getProgress: () => proj.progress, getReviewed: () => proj.reviewedHashes,
      beginReviewed: ov.beginReviewed, enqueueProgress: ov.enqueueProgress,
    });
    const snap = mkSnap([mkFile({ path: 'a.ts' })]);

    // Offline fails fast without flipping reviewedHashes.
    offline = true;
    await ops.toggleReviewed(snap, 'git:HEAD', ['h1'], 'a.ts');
    assert.deepEqual([...proj.reviewedHashes], []);
    assert.equal(toastEvents.at(-1)?.tone, 'warn');
    offline = false;

    // Two rapid toggles flip at 0ms and serialize expected_version; 2nd failing 500 keeps 1st committed.
    const preProgStamp = ov.stamp();
    const t1 = ops.toggleReviewed(snap, 'git:HEAD', ['h1'], 'a.ts');
    const t2 = ops.toggleReviewed(snap, 'git:HEAD', ['h2'], 'b.ts');
    assert.deepEqual([...proj.reviewedHashes].sort(), ['h1', 'h2']);
    assert.ok(flushes >= 3);
    await flushTicks();
    assert.equal(saves.length, 1, 'progress saves serialize');
    assert.equal(saves[0]!.body['expected_version'], 1);
    saves.shift()!.res(mkProg(2, ['h1']));
    await t1;
    await flushTicks();
    assert.deepEqual([...proj.reviewedHashes].sort(), ['h1', 'h2'], 'pending h2 stays reviewed after h1 settles');
    assert.equal(saves.length, 1);
    assert.equal(saves[0]!.body['expected_version'], 2, 'chained expected_version');
    saves.shift()!.rej(Object.assign(new Error('disk err'), { status: 500 }));
    await t2;
    assert.deepEqual([...proj.reviewedHashes], ['h1'], '500 rolls back h2 only');
    assert.equal(toastEvents.at(-1)?.tone, 'danger');
    assert.match(notice, /disk err/);

    // 409 on progress rolls back, settles warn, and reloads.
    const t3 = ops.toggleReviewed(snap, 'git:HEAD', ['h3'], 'c.ts');
    await flushTicks();
    saves.shift()!.rej(Object.assign(new Error('stale'), { status: 409 }));
    await t3;
    assert.deepEqual([...proj.reviewedHashes], ['h1']);
    assert.equal(toastEvents.at(-1)?.tone, 'warn');
    assert.equal(reloads, 1);

    // Resolve + reply overlays fence stale pre-commit GETs; post-commit GET reconciles.
    const rOv = ov.beginResolve('c1', 'resolved');
    const repOv = ov.beginReply(mkCmt('c1'), 'Looks good', 'local_draft', 'tmp-1');
    proj = ov.project();
    assert.equal(proj.unresolvedCount, 1);
    assert.equal(proj.comments.find((c) => c.id === 'tmp-1')?.body, 'Looks good');
    rOv.commit({ comment: { version: 2 } });
    repOv.commit({ reply: { id: 'rep-9' } });
    proj = ov.apply({ comments: [mkCmt('c1', 'open', 1), mkCmt('c2', 'open', 1)], unresolved_count: 2, progress: mkProg(1, []) }, true, preProgStamp);
    assert.equal(proj.comments.find((c) => c.id === 'c1')?.status, 'resolved', 'stale GET cannot resurrect c1');
    assert.equal(proj.comments.find((c) => c.id === 'c1')?.version, 2);
    assert.ok(proj.comments.some((c) => c.id === 'rep-9'));
    assert.deepEqual([...proj.reviewedHashes], ['h1'], 'stale progress v1 cannot clobber v2');
    const freshStamp = ov.stamp();
    proj = ov.apply({ comments: [mkCmt('c1', 'open', 3), mkCmt('c2', 'open', 1)], unresolved_count: 2, progress: mkProg(2, ['h1']) }, true, freshStamp);
    assert.equal(proj.comments.find((c) => c.id === 'c1')?.status, 'open');
    assert.equal(proj.comments.some((c) => c.id === 'rep-9'), false);

    // Comment op 409 rolls back + reloads; 401 dismisses working toast; stale gen leaves busy clean.
    let draft = '';
    const rep2 = ov.beginReply(mkCmt('c2'), 'Keep me', 'local_draft', 'tmp-2');
    let rejC!: (e: unknown) => void;
    ops.comment('c2', {
      pending: 'Saving reply…', done: 'Reply saved', err: 'Reply failed',
      commit: (r) => rep2.commit(r), rollback: () => { rep2.rollback(); draft = 'Keep me'; },
    }, () => new Promise((_r, rej) => { rejC = rej; }));
    assert.equal(busy.has('c2'), true);
    rejC(Object.assign(new Error('cas'), { status: 409 }));
    await flushTicks();
    assert.equal(busy.has('c2'), false);
    assert.equal(draft, 'Keep me');
    assert.equal(toastEvents.at(-1)?.tone, 'warn');
    assert.equal(reloads, 2);

    const r401 = ov.beginResolve('c2', 'resolved');
    ops.comment('c2', {
      pending: 'Resolving…', done: 'Done', err: 'Fail',
      commit: () => r401.commit(), rollback: () => r401.rollback(),
    }, async () => { throw Object.assign(new Error('auth'), { status: 401 }); });
    await flushTicks();
    assert.equal(toastEvents.at(-1)?.kind, 'dismiss');
    assert.equal(proj.comments.find((c) => c.id === 'c2')?.status, 'open');
    gen++;
    ov.clear();
    assert.equal(ov.active(), false);
  });

  it('16. task-392: registers Diff PageSearchSource and clears picker/change filters on Escape before unwinding change', async () => {
    const searchMod = await import('@imp/components/omnibox_search');
    const mock = mkDeferredClient('inst-esc');
    const navs: Array<{ next: Record<string, unknown>; replace: boolean }> = [];
    const h = mkMountHarness({
      params: { view: 'diff', change: 'review:acme:42', rev: '3', tab: 'files', filter: 'unresolved', q: 'lemma' },
    });
    app.mountDiffView(h.root, h.ctx, {
      client: mock.client,
      offlineCache: null,
      navigate: (next, opts) => {
        navs.push({ next: { ...next }, replace: Boolean(opts?.replace) });
        h.params.value = { ...h.params.peek(), ...next };
      },
    });
    const src = searchMod.findPageSearch(h.page as unknown as Element);
    assert.ok(src, 'diff.view must register PageSearchSource');
    assert.equal(src.filterActive?.peek(), true);
    assert.equal(src.getFilter?.(), 'lemma');
    h.getCb().onAuthorFilter('alice');
    assert.equal(src.filterActive?.peek(), true);

    // Non-empty non-filter editable lets shell blur first instead of clearing diff filters.
    const wbEdit = new CustomEvent('imp-workbench-escape', { cancelable: true, detail: { view: 'diff', nonEmptyEditable: true } });
    h.doc.dispatchEvent(wbEdit);
    assert.equal(wbEdit.defaultPrevented, false);
    assert.equal(h.params.peek()['q'], 'lemma');

    // Plain imp-workbench-escape clears q + filter + authorFilter with replace:true while preserving change/rev/tab.
    const wb1 = new CustomEvent('imp-workbench-escape', { cancelable: true, detail: { view: 'diff', nonEmptyEditable: false } });
    h.doc.dispatchEvent(wb1);
    assert.equal(wb1.defaultPrevented, true);
    assert.equal(src.filterActive?.peek(), false);
    assert.equal(src.getFilter?.(), '');
    assert.deepEqual(navs.at(-1), { next: { view: 'diff', q: '', filter: '' }, replace: true });
    assert.equal(h.params.peek()['change'], 'review:acme:42');
    assert.equal(h.params.peek()['rev'], '3');
    assert.equal(h.params.peek()['tab'], 'files');

    // Second imp-workbench-escape lets shell unwind change.
    const wb2 = new CustomEvent('imp-workbench-escape', { cancelable: true, detail: { view: 'diff' } });
    h.doc.dispatchEvent(wb2);
    assert.equal(wb2.defaultPrevented, false);

    // Picker q is also exposed & cleared via PageSearchSource.
    h.params.value = { view: 'diff', change: '', rev: '', q: 'needle', filter: '' };
    assert.equal(src.filterActive?.peek(), true);
    src.clearFilter?.();
    assert.equal(src.filterActive?.peek(), false);
    assert.deepEqual(navs.at(-1), { next: { view: 'diff', q: '' }, replace: true });
    h.ac.abort();
  });

  it('17. task-512: adopts @imp/components/section sticky hierarchy across tour slices, slice files, file cards, tail & roster sections without touching index.ts', () => {
    const idxSrc = readFileSync(resolve(DIFF_UI, 'index.ts'), 'utf8');
    const renderSrc = readFileSync(resolve(DIFF_UI, 'diff_render.ts'), 'utf8');
    const panesSrc = readFileSync(resolve(DIFF_UI, 'diff_panes_render.ts'), 'utf8');
    const revSrc = readFileSync(resolve(DIFF_UI, 'diff_review_render.ts'), 'utf8');
    const css = readFileSync(resolve(DIFF_UI, 'diff.css'), 'utf8');
    assert.doesNotMatch(idxSrc, /components\/section/, 'packages/diff/ui/index.ts must stay untouched');
    assert.match(renderSrc, /attachStickySections/);
    assert.match(renderSrc, /maxMobileLevels:\s*1/);
    assert.match(panesSrc, /anchorCollapsedStickyHeader/);
    assert.match(panesSrc, /df-slice-head imp-section-sticky-head/);
    assert.match(panesSrc, /df-slice-file-head imp-section-sticky-head/);
    assert.match(panesSrc, /df-file-head imp-section-sticky-head/);
    assert.match(revSrc, /df-sec-title imp-section-sticky-head/);
    assert.doesNotMatch(css, /\.df-file-head\s*\{[^}]*position:\s*sticky/s, '.imp-section-sticky-head owns open vs collapsed positioning');
    const genericFv = css.indexOf(':is(button, a, input, summary, .df-scroll, .df-thread):focus-visible');
    const stickyFv = css.indexOf('.imp-section-sticky-head :focus-visible');
    assert.ok(genericFv >= 0 && stickyFv > genericFv, 'sticky :focus-visible rule must follow generic focus-visible rule');
    assert.match(css, /\.df-slice-file-head > \.df-grow/);
    assert.match(css, /scroll-padding-block-start:\s*calc\(var\(--_sticky-base,\s*0px\)\s*\+\s*var\(--_sticky-stack-h,\s*0px\)/);
    assert.match(css, /forced-colors:\s*active/);
  });
});
