/**
 * Phase 2 Closeout (M4-E) deterministic unit & static gate suite:
 * - CEM 2.1.0 (`clients/web/dist/custom-elements.json`) + `/llms.txt` (`clients/web/dist/llms.txt`) determinism,
 *   completeness, 1:1:1:1 bijection with paired v2 `ui/components/<name>.{ts,css}` and dev-only
 *   `ui/gallery/fixtures/<name>.fixture.ts`, and deep schema accuracy across all cohorts.
 * - Forward auto-discovery proof (48 -> 49+ with zero hand-maintained lists, e.g. M4-S 48 -> 53)
 *   and zero leakage of unpaired legacy v1 files or `ui/gallery/*` into prod bundles.
 * - Negative-oracle 1-byte mutation drift checks for `gen_cem.ts --check` and `doctor.sh #10h`.
 * - Critical initial boot payload budget strictly `<= 30 KiB` (30,720 B) stripped-gzipped
 *   (`specs/ui-roadmap.md` M4 Gate & `specs/workbench.md §6.1`).
 * - Dev-only `clients/web/gallery/index.ts` auto-discovery & 3-dialect fixture normalization contract.
 */

import assert from 'node:assert/strict';
import {execFileSync, spawnSync} from 'node:child_process';
import {createHash} from 'node:crypto';
import {
  accessSync,
  constants as fsConstants,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  symlinkSync,
  unlinkSync,
  writeFileSync,
} from 'node:fs';
import {registerHooks} from 'node:module';
import {tmpdir} from 'node:os';
import {dirname, join, resolve} from 'node:path';
import {describe, it} from 'node:test';
import {fileURLToPath, pathToFileURL} from 'node:url';
import {gzipSync} from 'node:zlib';
import type {GalleryCemManifest} from '../gallery/index.ts';
import type {
  CemDeclaration,
  CustomElementsManifest,
} from '../scripts/gen_cem.ts';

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

const {extractGalleryEntries, normalizeFixtureModule} =
  await import('../gallery/index.ts');
const {
  CEM_SCHEMA_VERSION,
  LLMS_TXT_MAX_BYTES,
  discoverV2ComponentStems,
  generateCemAndLlms,
} = await import('../scripts/gen_cem.ts');
const {THEME_TOKEN_NAMES} = await import('../theme/theme.ts');

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const UI_DIR = resolve(TEST_DIR, '..');
const ROOT_DIR = resolve(UI_DIR, '..', '..');
const GEN_CEM_PATH = join(UI_DIR, 'scripts', 'gen_cem.ts');
const CRITICAL_BOOT_GZ_BUDGET = 30 * 1024; // 30,720 bytes (30 KiB)

const EXEMPLAR_TAGS: readonly string[] = [
  'imp-button',
  'imp-input',
  'imp-select',
  'imp-menu',
  'imp-popover',
  'imp-tooltip',
  'imp-dialog',
  'imp-sheet',
  'imp-tabs',
  'imp-toast',
  'imp-table',
  'imp-plot',
];

const sha256 = (data: string | Buffer): string =>
  createHash('sha256').update(data).digest('hex');

function makeTempDir(prefix: string): string {
  const base = process.env['SWARM_TMP_ROOT'] || tmpdir();
  mkdirSync(base, {recursive: true});
  return mkdtempSync(join(base, prefix));
}

function getDeclMap(cem: CustomElementsManifest): Map<string, CemDeclaration> {
  const map = new Map<string, CemDeclaration>();
  for (const mod of cem.modules) {
    assert.equal(mod.kind, 'javascript-module');
    assert.equal(
      mod.declarations.length,
      1,
      `${mod.path} should declare 1 primary custom element`,
    );
    const decl = mod.declarations[0]!;
    assert.equal(decl.customElement, true);
    assert.ok(!map.has(decl.tagName), `duplicate tagName ${decl.tagName}`);
    map.set(decl.tagName, decl);
  }
  return map;
}

function resolveAssetPythonBin(): string {
  const explicit = process.env['PYTHON3_BIN'];
  if (explicit) return explicit;
  const fallback = 'python3';
  const systemPython = '/usr/bin/python3';
  try {
    accessSync(systemPython, fsConstants.X_OK);
  } catch {
    return fallback;
  }
  const defaultUsesZlibNg =
    spawnSync(
      fallback,
      [
        '-c',
        'import sys, zlib; sys.exit(0 if "zlib-ng" in zlib.ZLIB_RUNTIME_VERSION else 1)',
      ],
      {stdio: 'ignore'},
    ).status === 0;
  if (!defaultUsesZlibNg) return fallback;
  const systemUsesStockZlib =
    spawnSync(
      systemPython,
      [
        '-c',
        'import sys, tomllib, zlib; sys.exit(0 if "zlib-ng" not in zlib.ZLIB_RUNTIME_VERSION else 1)',
      ],
      {stdio: 'ignore'},
    ).status === 0;
  return systemUsesStockZlib ? systemPython : fallback;
}

function resolveCompiledJs(relUiPath: string): string {
  // relUiPath like 'ui/components/shell.js' or 'ui/core/signals.js'
  const sub = relUiPath.replace(/^ui\//, '');
  const slash = sub.lastIndexOf('/');
  const distRel =
    slash >= 0
      ? `${sub.slice(0, slash)}/dist/${sub.slice(slash + 1)}`
      : `dist/${sub}`;
  return join(UI_DIR, distRel);
}

function collectStaticAndDeferredJsClosure(entryRelPaths: readonly string[]): {
  staticClosure: string[];
  deferredImports: string[];
} {
  // Uses `tools/verify/_js_minify.tokenize_js` so comment/string/template literals cannot spoof
  // static or dynamic imports (exact parity with `tools/verify/doctor.sh #10h`).
  const raw = execFileSync(
    'python3',
    [
      '-c',
      [
        'import json, pathlib, posixpath, re, sys',
        'root = pathlib.Path(sys.argv[1]); sys.path.insert(0, str(root / "tools" / "verify"))',
        'from _js_minify import tokenize_js',
        'unq = lambda s: re.sub(r"\\\\(.)", r"\\1", s[1:-1])',
        'def to_dist(rel):',
        '  p = rel.split("/"); p = (["clients", "web"] + p[1:]) if p[0] == "ui" else p; return "/".join(p[:-1] + ["dist", p[-1]])',
        'def scan(src):',
        '  toks = tokenize_js(src); n = len(toks); st, dy = [], []; depth = 0; tpl = 0; i = 0',
        '  while i < n:',
        '    k, v = toks[i][0], toks[i][1]',
        '    pdot = i > 0 and toks[i - 1][0] == "punct" and toks[i - 1][1] in (".", "?.")',
        '    if k == "tpl_head": tpl += 1',
        '    elif k == "tpl_end": tpl = max(0, tpl - 1)',
        '    elif k == "punct" and v == "{": depth += 1',
        '    elif k == "punct" and v == "}": depth = max(0, depth - 1)',
        '    elif k == "id" and v == "import" and not pdot and i + 1 < n:',
        '      nk, nv = toks[i + 1][0], toks[i + 1][1]',
        '      if nk == "punct" and nv == "(":',
        '        assert i + 3 < n and toks[i + 2][0] == "str" and toks[i + 3][1] in (")", ","), "non-literal import()"',
        '        assert depth > 0, f"top-level dynamic import({toks[i + 2][1]})"',
        '        dy.append(unq(toks[i + 2][1])); i += 2; continue',
        '      if depth == 0 and tpl == 0 and not (nk == "punct" and nv == "."):',
        '        if nk == "str": st.append(unq(nv)); i += 2; continue',
        '        j = i + 1',
        '        while j < n and not (toks[j][0] == "id" and toks[j][1] == "from" and j + 1 < n and toks[j + 1][0] == "str") and not (toks[j][0] == "punct" and toks[j][1] == ";"): j += 1',
        '        if j + 1 < n and toks[j + 1][0] == "str": st.append(unq(toks[j + 1][1])); i = j + 2; continue',
        '    elif depth == 0 and tpl == 0 and k == "id" and v == "export" and i + 1 < n:',
        '      nk, nv = toks[i + 1][0], toks[i + 1][1]',
        '      if nk == "punct" and nv == "*":',
        '        j = i + 2',
        '        if j + 1 < n and toks[j][0] == "id" and toks[j][1] == "as": j += 2',
        '        if j + 1 < n and toks[j][0] == "id" and toks[j][1] == "from" and toks[j + 1][0] == "str":',
        '          st.append(unq(toks[j + 1][1])); i = j + 2; continue',
        '      elif nk == "punct" and nv == "{":',
        '        j = i + 2',
        '        while j < n and not (toks[j][0] == "punct" and toks[j][1] == "}"): j += 1',
        '        if j + 2 < n and toks[j + 1][0] == "id" and toks[j + 1][1] == "from" and toks[j + 2][0] == "str":',
        '          st.append(unq(toks[j + 2][1])); i = j + 3; continue',
        '        i = j + 1; continue',
        '    i += 1',
        '  return st, dy',
        'seen, q, dyn = set(), list(sys.argv[2:]), set()',
        'while q:',
        '  cur = q.pop(0)',
        '  if cur in seen: continue',
        '  seen.add(cur); disk = root / to_dist(cur)',
        '  assert disk.is_file(), f"missing compiled module {cur} ({disk})"',
        '  st, dy = scan(disk.read_text(encoding="utf-8"))',
        '  for sp in st:',
        '    nxt = posixpath.normpath(posixpath.join(posixpath.dirname(cur), sp))',
        '    if nxt not in seen: q.append(nxt)',
        '  for sp in dy:',
        '    nxt = posixpath.normpath(posixpath.join(posixpath.dirname(cur), sp))',
        '    assert (root / to_dist(nxt)).is_file(), f"missing deferred module {nxt}"',
        '    dyn.add(nxt)',
        'print(json.dumps({"staticClosure": sorted(seen), "deferredImports": sorted(dyn)}))',
      ].join('\n'),
      ROOT_DIR,
      ...entryRelPaths,
    ],
    {encoding: 'utf8'},
  );
  return JSON.parse(raw) as {
    staticClosure: string[];
    deferredImports: string[];
  };
}

function collectTransitiveJsClosure(
  entryRelPaths: readonly string[],
): string[] {
  return collectStaticAndDeferredJsClosure(entryRelPaths).staticClosure;
}

describe('M4-E CEM 2.1.0, /llms.txt, doctor.sh #10h, boot budget & dev gallery gate', () => {
  it('generates byte-for-byte deterministic CEM 2.1.0 and /llms.txt with zero timestamps', () => {
    const run1 = generateCemAndLlms(ROOT_DIR);
    const run2 = generateCemAndLlms(ROOT_DIR);
    assert.equal(
      sha256(run1.cemJson),
      sha256(run2.cemJson),
      'CEM SHA-256 must be deterministic',
    );
    assert.equal(
      sha256(run1.llmsTxt),
      sha256(run2.llmsTxt),
      'llms.txt SHA-256 must be deterministic',
    );

    const diskCem = readFileSync(
      join(UI_DIR, 'dist', 'custom-elements.json'),
      'utf8',
    );
    const diskLlms = readFileSync(join(UI_DIR, 'dist', 'llms.txt'), 'utf8');
    assert.equal(
      diskCem,
      run1.cemJson,
      'clients/web/dist/custom-elements.json drifted from gen_cem.ts',
    );
    assert.equal(
      diskLlms,
      run1.llmsTxt,
      'clients/web/dist/llms.txt drifted from gen_cem.ts',
    );

    const isoTsRe = /\b20\d{2}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?Z\b/;
    assert.equal(
      isoTsRe.test(diskCem),
      false,
      'custom-elements.json must not embed timestamps',
    );
    assert.equal(
      isoTsRe.test(diskLlms),
      false,
      'llms.txt must not embed timestamps',
    );

    const checkOut = execFileSync(
      process.execPath,
      [GEN_CEM_PATH, '--check', '--root', ROOT_DIR],
      {
        encoding: 'utf8',
      },
    );
    assert.match(checkOut, /CEM 2\.1\.0 \+ llms\.txt check passed/);
  });

  it('enforces 1:1:1:1 bijection across all 48+ v2 components, CEM, llms.txt & dev fixtures with 0 v1/gallery leaks', () => {
    const stems = discoverV2ComponentStems(UI_DIR);
    assert.ok(
      stems.length >= 48,
      `expected >= 48 v2 components, found ${stems.length}`,
    );

    const {cem, llmsTxt, tokenCount, coreModuleCount} =
      generateCemAndLlms(ROOT_DIR);
    assert.equal(cem.schemaVersion, CEM_SCHEMA_VERSION);
    assert.equal(cem.modules.length, stems.length);
    assert.equal(tokenCount, 44);
    assert.equal(tokenCount, THEME_TOKEN_NAMES.length);
    assert.ok(
      coreModuleCount >= 27,
      `expected >= 27 v2 core modules, found ${coreModuleCount}`,
    );

    // All 44 public semantic tokens and 3 built-in themes appear in /llms.txt within the 16 KiB cap.
    const llmsBytes = Buffer.byteLength(llmsTxt, 'utf8');
    assert.ok(
      llmsBytes <= LLMS_TXT_MAX_BYTES,
      `llms.txt ${llmsBytes}B > ${LLMS_TXT_MAX_BYTES}B`,
    );
    for (const token of THEME_TOKEN_NAMES) {
      assert.ok(
        llmsTxt.includes(token),
        `llms.txt missing semantic token ${token}`,
      );
    }
    for (const theme of ['default', 'warm-paper', 'terminal', 'terminal-one-dark']) {
      assert.ok(
        llmsTxt.includes(theme),
        `llms.txt missing built-in theme ${theme}`,
      );
    }

    // Exact 1:1:1:1 bijection across CSS stems, TS sources, CEM modules, llms.txt rows & fixtures.
    const fixtureStems = readdirSync(join(UI_DIR, 'gallery', 'fixtures'))
      .filter((n) => n.endsWith('.fixture.ts'))
      .map((n) => n.slice(0, -'.fixture.ts'.length))
      .sort();
    assert.deepEqual(
      fixtureStems,
      stems,
      'gallery fixtures must match v2 components 1:1',
    );

    const decls = getDeclMap(cem);
    for (const stem of stems) {
      const tag = `imp-${stem.replace(/_/g, '-')}`;
      const decl = decls.get(tag);
      assert.ok(decl, `CEM missing declaration for <${tag}>`);
      assert.equal(decl.custom.stylesheet, `ui/components/${stem}.css`);
      assert.equal(
        decl.custom.cssLayer,
        'components',
        `<${tag}> CSS must live in @layer components`,
      );
      assert.ok(
        decl.custom.cssScope?.startsWith('@scope'),
        `<${tag}> CSS must declare @scope (...), got ${String(decl.custom.cssScope)}`,
      );
      assert.equal(
        decl.custom.fixture,
        `clients/web/gallery/fixtures/${stem}.fixture.ts`,
      );
      assert.ok(
        llmsTxt.includes(`- \`<${tag}>\` (\`ui/components/${stem}.js\`)`),
        `llms.txt missing component line for <${tag}>`,
      );
    }

    // All 12 Flagship Exemplars are present.
    for (const tag of EXEMPLAR_TAGS) {
      assert.ok(decls.has(tag), `CEM missing Flagship Exemplar <${tag}>`);
    }

    // Zero legacy v1-only components or gallery/fixture paths leak into CEM, llms.txt, or prod bundle.
    const allCompTs = readdirSync(join(UI_DIR, 'components'))
      .filter((n) => n.endsWith('.ts') && !n.endsWith('.d.ts'))
      .map((n) => n.slice(0, -3));
    const v1OrHelperStems = allCompTs.filter((s) => !stems.includes(s));
    assert.ok(
      v1OrHelperStems.includes('element'),
      'expected helper element.ts to be excluded from CEM',
    );
    for (const excluded of v1OrHelperStems) {
      assert.equal(
        cem.modules.some((m) => m.path === `ui/components/${excluded}.js`),
        false,
        `non-v2 module ui/components/${excluded}.js leaked into CEM`,
      );
      assert.equal(
        llmsTxt.includes(`(ui/components/${excluded}.js)`),
        false,
        `non-v2 module ui/components/${excluded}.js leaked into llms.txt`,
      );
    }
    for (const legacyCore of [
      'ui/core/store_client.js',
      'ui/core/view_spec.js',
      'ui/core/workspace/',
    ]) {
      assert.equal(
        llmsTxt.includes(legacyCore),
        false,
        `legacy core ${legacyCore} leaked into llms.txt`,
      );
    }

    const manifest = JSON.parse(
      readFileSync(join(UI_DIR, 'dist', 'asset_manifest.json'), 'utf8'),
    ) as {
      assets: Record<string, {sha256: string; bytes: number; mime: string}>;
      generated_docs: Record<
        string,
        {sha256: string; bytes: number; mime: string}
      >;
    };
    const leakedAssets = Object.keys(manifest.assets).filter(
      (k) => k.includes('gallery') || k.includes('fixture'),
    );
    assert.deepEqual(
      leakedAssets,
      [],
      'prod asset_manifest.json must contain 0 gallery/fixture entries',
    );
    assert.equal(
      manifest.generated_docs['custom-elements.json']?.sha256,
      sha256(`${JSON.stringify(cem, null, 2)}\n`),
    );
    assert.equal(manifest.generated_docs['llms.txt']?.sha256, sha256(llmsTxt));

    const embeddedIn = readFileSync(
      join(UI_DIR, 'dist', 'embedded_assets.in'),
      'utf8',
    );
    assert.equal(
      embeddedIn.includes('gallery/'),
      false,
      'embedded_assets.in leaked ui/gallery/*',
    );
    assert.equal(
      'ui/custom-elements.json' in manifest.assets,
      false,
      'custom-elements.json must not be double-embedded under unauthenticated /assets/<sha16>/ui/*',
    );
    assert.equal(
      'ui/llms.txt' in manifest.assets,
      false,
      'llms.txt must not be exposed under unauthenticated /assets/<sha16>/ui/*',
    );
    assert.equal(
      embeddedIn.includes('custom-elements.json'),
      false,
      'embedded_assets.in must not duplicate server.rs include_str!("../dist/custom-elements.json")',
    );
    assert.equal(
      embeddedIn.includes('.fixture.'),
      false,
      'embedded_assets.in leaked *.fixture.*',
    );
  });

  it('captures accurate attributes, typed properties/methods, imp-* events, slots & drivable commands', () => {
    const {cem} = generateCemAndLlms(ROOT_DIR);
    assert.ok(
      cem.modules.length >= 53,
      `expected >= 53 components (48 V0 + 5 M4-S), got ${cem.modules.length}`,
    );
    const decls = getDeclMap(cem);
    // Regression guard: <imp-pane> inspects this.dataset['slot'] === 'float' for its own placement
    // inside <imp-shell>; its child slots must be strictly [''] (default only, 0 bogus 'float').
    assert.deepEqual(
      (decls.get('imp-pane')?.slots ?? []).map((s) => s.name),
      [''],
    );
    assert.ok(
      !(decls.get('imp-omnibox')?.slots ?? []).some((s) => s.name === 'bottombar'),
      '<imp-omnibox> must not advertise ancestor [data-slot="bottombar"] as a child slot',
    );
    // Verify all 5 auto-discovered M4-S Cohort-S leaves (textarea, kpi, list, row, nav-stack).
    assert.deepEqual(
      (decls.get('imp-kpi')?.slots ?? []).map((s) => s.name),
      ['sparkline'],
    );
    assert.deepEqual(
      (decls.get('imp-row')?.slots ?? []).map((s) => s.name),
      ['leading', 'trailing'],
    );
    assert.deepEqual(
      decls.get('imp-list')?.custom.drivable.commands.map((c) => c.id),
      ['list.activate', 'list.scroll_to', 'list.select'],
    );
    assert.deepEqual(
      decls.get('imp-textarea')?.custom.drivable.commands.map((c) => c.id),
      ['textarea.clear', 'textarea.set_value'],
    );
    assert.deepEqual(
      decls.get('imp-nav-stack')?.custom.drivable.commands.map((c) => c.id),
      ['nav_stack.pop'],
    );

    const expectComponent = (
      tag: string,
      checks: {
        attrs?: readonly string[];
        members?: readonly string[];
        events?: readonly string[];
        slots?: readonly string[];
        drivable?: boolean;
        commands?: readonly string[];
      },
    ): void => {
      const d = decls.get(tag);
      assert.ok(d, `missing <${tag}>`);
      const attrSet = new Set((d.attributes ?? []).map((a) => a.name));
      const memberSet = new Set((d.members ?? []).map((m) => m.name));
      const eventSet = new Set((d.events ?? []).map((e) => e.name));
      const slotSet = new Set((d.slots ?? []).map((s) => s.name));
      const cmdSet = new Set(d.custom.drivable.commands.map((c) => c.id));
      for (const a of checks.attrs ?? []) {
        assert.ok(
          attrSet.has(a),
          `<${tag}> missing attribute '${a}' (got ${[...attrSet].join(',')})`,
        );
      }
      for (const m of checks.members ?? []) {
        assert.ok(
          memberSet.has(m),
          `<${tag}> missing member '${m}' (got ${[...memberSet].join(',')})`,
        );
      }
      for (const e of checks.events ?? []) {
        assert.ok(
          eventSet.has(e),
          `<${tag}> missing event '${e}' (got ${[...eventSet].join(',')})`,
        );
      }
      for (const s of checks.slots ?? []) {
        assert.ok(
          slotSet.has(s),
          `<${tag}> missing slot '${s}' (got ${[...slotSet].join(',')})`,
        );
      }
      if (checks.drivable !== undefined) {
        assert.equal(
          d.custom.drivable.registered,
          checks.drivable,
          `<${tag}> drivable mismatch`,
        );
      }
      for (const c of checks.commands ?? []) {
        assert.ok(
          cmdSet.has(c),
          `<${tag}> missing drivable cmd '${c}' (got ${[...cmdSet].join(',')})`,
        );
      }
    };

    expectComponent('imp-button', {
      attrs: [
        'variant',
        'size',
        'tone',
        'disabled',
        'loading',
        'icon-only',
        'copy',
      ],
      members: ['accessibleName', 'copied', 'variant'],
      events: ['imp-action'],
      slots: ['', 'leading', 'trailing'],
      drivable: true,
      commands: ['button.copy', 'button.press'],
    });
    expectComponent('imp-input', {
      attrs: [
        'type',
        'value',
        'placeholder',
        'disabled',
        'invalid',
        'clearable',
      ],
      members: ['inputElement', 'clear', 'focus', 'select', 'toggleReveal'],
      events: ['imp-input', 'imp-change'],
      slots: ['leading', 'trailing'],
      drivable: true,
      commands: ['input.set', 'input.clear', 'input.focus'],
    });
    expectComponent('imp-dialog', {
      attrs: ['open', 'title', 'description', 'size', 'dismissible', 'loading'],
      members: ['dialogElement', 'show', 'close'],
      events: ['imp-open-change', 'imp-close'],
      slots: ['', 'header', 'actions', 'footer'],
      drivable: true,
      commands: ['dialog.open', 'dialog.close'],
    });
    expectComponent('imp-tabs', {
      attrs: [
        'value',
        'orientation',
        'variant',
        'activation',
        'keep-alive',
        'lazy',
      ],
      members: ['tabs', 'value', 'closeTab'],
      events: ['imp-change', 'imp-close'],
      slots: [''],
      drivable: true,
      commands: ['tabs.select', 'tabs.close'],
    });
    expectComponent('imp-table', {
      attrs: ['row-key', 'selection', 'row-height', 'loading', 'error'],
      members: [
        'columns',
        'rows',
        'selectedKeys',
        'sort',
        'copySelectionTsv',
        'scrollToRow',
      ],
      events: [
        'imp-sort',
        'imp-select',
        'imp-change',
        'imp-load-more',
        'imp-column-resize',
      ],
      slots: ['empty', 'loading', 'error'],
      drivable: true,
      commands: [
        'table.sort',
        'table.select',
        'table.edit_cell',
        'table.copy_tsv',
      ],
    });
    expectComponent('imp-plot', {
      attrs: ['tz', 'legend', 'title', 'completeness', 'sync-key', 'brush'],
      members: [
        'marks',
        'x',
        'y',
        'zoom',
        'append',
        'exportCsv',
        'resetZoom',
        'setZoom',
      ],
      events: ['imp-select', 'imp-series-toggle', 'imp-export-csv'],
      drivable: true,
      commands: [
        'plot.zoom',
        'plot.reset_zoom',
        'plot.toggle_series',
        'plot.export_csv',
      ],
    });
    expectComponent('imp-shell', {
      attrs: ['skip-label', 'kb-threshold'],
      members: [
        'safeWorkRect',
        'reservedInsets',
        'tier',
        'cycleRegion',
        'focusMain',
      ],
      events: ['imp-safe-rect-change'],
      slots: ['', 'topbar', 'rail', 'main', 'drawer', 'bottombar', 'float'],
      drivable: true,
      commands: ['shell.focus_main', 'shell.cycle_region'],
    });
    expectComponent('imp-omnibox', {
      attrs: ['value', 'mode', 'placeholder', 'loading'],
      members: [
        'providers',
        'target',
        'popupOpen',
        'openAndFocus',
        'closeModal',
      ],
      events: [
        'imp-action',
        'imp-input',
        'imp-select',
        'imp-open-change',
        'imp-close',
      ],
      drivable: true,
      commands: [
        'omnibox.submit',
        'omnibox.set_value',
        'omnibox.clear',
        'omnibox.run_command',
      ],
    });
    expectComponent('imp-scroll', {
      attrs: ['axis', 'pin', 'bounce', 'fade', 'has-more', 'load-dir'],
      members: [
        'atBottom',
        'unreadCount',
        'refreshing',
        'loadingMore',
        'onRefresh',
        'onLoadMore',
        'refresh',
        'loadMore',
        'scrollToOffset',
      ],
      events: ['imp-pin-change', 'imp-load-more'],
      drivable: true,
      commands: ['scroll.to', 'scroll.page', 'scroll.refresh', 'scroll.load_more'],
    });
    expectComponent('imp-feed', {
      attrs: ['pin', 'streaming', 'unread-after-key', 'has-more'],
      members: [
        'items',
        'pinned',
        'unreadCount',
        'jumpToLatest',
        'loadOlder',
        'scrollToItem',
      ],
      events: ['imp-pin-change', 'imp-select'],
      slots: ['empty'],
      drivable: true,
      commands: ['feed.jump_latest', 'feed.load_older', 'feed.scroll_to'],
    });
    expectComponent('imp-confirm-gate', {
      attrs: [
        'open',
        'title',
        'tone',
        'require-match',
        'reversibility',
        'guard-ms',
      ],
      members: ['guarded', 'matchSatisfied', 'cancel', 'waitForDecision'],
      events: ['imp-confirm', 'imp-cancel', 'imp-close', 'imp-open-change'],
      drivable: true,
      commands: ['confirm_gate.cancel'],
    });
    expectComponent('imp-frame', {
      attrs: [
        'title',
        'src-html',
        'src-module',
        'src-url',
        'protocol',
        'max-height',
      ],
      members: [
        'srcHtml',
        'srcModule',
        'capabilities',
        'hostBridge',
        'projectedTools',
        'callTool',
        'reload',
      ],
      events: ['imp-ready', 'imp-resize', 'imp-error'],
      drivable: true,
      commands: ['frame.reload'],
    });
    expectComponent('imp-canvas-annotator', {
      attrs: ['src', 'tool', 'color', 'dir'],
      members: [
        'annotations',
        'crop',
        'undo',
        'redo',
        'clear',
        'exportBlob',
        'exportDataUrl',
      ],
      events: ['imp-change', 'imp-load', 'imp-error'],
      drivable: true,
      commands: [
        'annotator.add_shape',
        'annotator.set_tool',
        'annotator.undo',
        'annotator.redo',
        'annotator.clear',
      ],
    });

    // Verify all 34+ drivable components register and every command-bearing one exposes canonical IDs.
    const stateOnlyDrivables = new Set([
      'imp-field',
      'imp-kpi',
      'imp-statusbar',
    ]);
    const drivableDecls = [...decls.values()].filter(
      (d) => d.custom.drivable.registered,
    );
    assert.ok(
      drivableDecls.length >= 34,
      `expected >= 34 drivable components, got ${drivableDecls.length}`,
    );
    for (const d of drivableDecls) {
      if (stateOnlyDrivables.has(d.tagName)) continue;
      assert.ok(
        d.custom.drivable.commands.length >= 1,
        `<${d.tagName}> registers attachDrivable but exported 0 command IDs in CEM`,
      );
      for (const cmd of d.custom.drivable.commands) {
        assert.match(cmd.id, /^[a-z][a-z0-9_]*\.[a-z][a-z0-9_.-]*$/);
      }
    }
  });

  it('auto-discovers newly added paired v2 components (M4-S scaling) & rejects 1-byte drift', () => {
    const tmp = makeTempDir('imp-m4e-cem-');
    try {
      mkdirSync(join(tmp, 'clients', 'web', 'components'), {recursive: true});
      mkdirSync(join(tmp, 'clients', 'web', 'gallery', 'fixtures'), {recursive: true});
      mkdirSync(join(tmp, 'clients', 'web', 'dist'), {recursive: true});
      symlinkSync(join(UI_DIR, 'theme'), join(tmp, 'clients', 'web', 'theme'));
      symlinkSync(join(UI_DIR, 'core'), join(tmp, 'clients', 'web', 'core'));

      for (const name of readdirSync(join(UI_DIR, 'components'))) {
        if (name.endsWith('.ts') || name.endsWith('.css')) {
          symlinkSync(
            join(UI_DIR, 'components', name),
            join(tmp, 'clients', 'web', 'components', name),
          );
        }
      }
      for (const name of readdirSync(join(UI_DIR, 'gallery', 'fixtures'))) {
        if (name.endsWith('.fixture.ts')) {
          symlinkSync(
            join(UI_DIR, 'gallery', 'fixtures', name),
            join(tmp, 'clients', 'web', 'gallery', 'fixtures', name),
          );
        }
      }

      const baseline = generateCemAndLlms(tmp);

      // Add a paired Cohort-S-style component + fixture AND an unpaired legacy file (must NOT leak).
      writeFileSync(
        join(tmp, 'clients', 'web', 'components', 'sample_leaf.ts'),
        [
          '// Compact sample leaf primitive for auto-discovery verification.',
          "import { ImpElement, defineComponent } from './element';",
          "import { attachDrivable } from '../core/drivable';",
          'export class ImpSampleLeaf extends ImpElement {',
          '  static override readonly props = {',
          "    tone: { kind: 'string', default: 'neutral', values: ['neutral', 'accent'] as const },",
          "    compact: { kind: 'boolean', default: false },",
          '  } as const;',
          '  declare tone: string;',
          '  declare compact: boolean;',
          '  ping(label: string): boolean {',
          "    this.dispatchEvent(new CustomEvent<{ label: string }>('imp-sample-ping', { detail: { label }, bubbles: true, composed: true }));",
          '    return true;',
          '  }',
          '  protected override setup(signal: AbortSignal): void {',
          '    attachDrivable(this, {',
          "      kind: 'sample-leaf',",
          '      signal,',
          '      state: () => ({ tone: this.tone }),',
          "      commands: [{ id: 'sample_leaf.ping', door: 'two-way', title: 'Ping', run: () => this.ping('ok') }],",
          '    });',
          '  }',
          '}',
          "defineComponent('imp-sample-leaf', ImpSampleLeaf);",
          '',
        ].join('\n'),
        'utf8',
      );
      writeFileSync(
        join(tmp, 'clients', 'web', 'components', 'sample_leaf.css'),
        '@layer components {\n  @scope (imp-sample-leaf) {\n    :scope { display: block; }\n    :scope > [data-slot="header"] { font-weight: var(--imp-fw-medium); }\n    [data-part="body"] { color: var(--imp-fg); }\n  }\n}\n',
        'utf8',
      );
      writeFileSync(
        join(tmp, 'clients', 'web', 'gallery', 'fixtures', 'sample_leaf.fixture.ts'),
        "export const sampleLeafFixture = { tag: 'imp-sample-leaf', title: 'Sample Leaf', render: () => ({ dispose() {} }) };\n",
        'utf8',
      );
      writeFileSync(
        join(tmp, 'clients', 'web', 'components', 'legacy_unpaired_stub.ts'),
        'export class LegacyStub extends HTMLElement {}\n',
        'utf8',
      );

      const grown = generateCemAndLlms(tmp);
      assert.equal(grown.componentCount, baseline.componentCount + 1);
      assert.equal(
        grown.cem.modules.some((m) => m.path.includes('legacy_unpaired_stub')),
        false,
        'unpaired legacy TS file must never enter CEM',
      );
      const leaf = getDeclMap(grown.cem).get('imp-sample-leaf');
      assert.ok(leaf, 'expected auto-discovered <imp-sample-leaf>');
      assert.deepEqual(
        (leaf.attributes ?? []).map((a) => a.name),
        ['tone', 'compact'],
      );
      assert.deepEqual(
        (leaf.events ?? []).map((e) => [e.name, e.type.text]),
        [['imp-sample-ping', 'CustomEvent<{ label: string }>']],
      );
      assert.deepEqual(
        (leaf.slots ?? []).map((s) => s.name),
        ['header'],
      );
      assert.deepEqual(
        (leaf.cssParts ?? []).map((p) => p.name),
        ['body'],
      );
      assert.deepEqual(
        leaf.custom.drivable.commands.map((c) => [c.id, c.door]),
        [['sample_leaf.ping', 'two-way']],
      );
      assert.ok(
        grown.llmsTxt.includes(
          '`<imp-sample-leaf>` (`ui/components/sample_leaf.js`)',
        ),
      );

      // Gallery index auto-discovers the exact N + 1 entries with zero hardcoded list edits.
      const entries = extractGalleryEntries(grown.cem as GalleryCemManifest);
      assert.equal(entries.length, baseline.componentCount + 1);
      assert.ok(
        entries.some(
          (e) => e.tag === 'imp-sample-leaf' && e.stem === 'sample_leaf',
        ),
      );

      // Write clean files, verify --check passes, then mutate 1 byte of each and assert non-zero exit.
      const tmpCem = join(tmp, 'clients', 'web', 'dist', 'custom-elements.json');
      const tmpLlms = join(tmp, 'clients', 'web', 'dist', 'llms.txt');
      execFileSync(process.execPath, [GEN_CEM_PATH, '--root', tmp], {
        encoding: 'utf8',
      });
      const okCheck = spawnSync(
        process.execPath,
        [GEN_CEM_PATH, '--check', '--root', tmp],
        {
          encoding: 'utf8',
        },
      );
      assert.equal(okCheck.status, 0, okCheck.stderr);

      writeFileSync(tmpCem, `${grown.cemJson} `, 'utf8');
      const cemDrift = spawnSync(
        process.execPath,
        [GEN_CEM_PATH, '--check', '--root', tmp],
        {
          encoding: 'utf8',
        },
      );
      assert.notEqual(
        cemDrift.status,
        0,
        '1-byte CEM drift must fail gen_cem.ts --check',
      );
      assert.match(
        cemDrift.stderr,
        /drift detected: clients\/web\/dist\/custom-elements\.json/,
      );

      writeFileSync(tmpCem, grown.cemJson, 'utf8');
      writeFileSync(
        tmpLlms,
        grown.llmsTxt.replace('# Impromptu UI', '# Impromptu UI!'),
        'utf8',
      );
      const llmsDrift = spawnSync(
        process.execPath,
        [GEN_CEM_PATH, '--check', '--root', tmp],
        {
          encoding: 'utf8',
        },
      );
      assert.notEqual(
        llmsDrift.status,
        0,
        '1-byte llms.txt drift must fail gen_cem.ts --check',
      );
      assert.match(llmsDrift.stderr, /drift detected: clients\/web\/dist\/llms\.txt/);
    } finally {
      rmSync(tmp, {recursive: true, force: true});
    }
    assert.equal(
      existsSync(tmp),
      false,
      'temporary directory must be cleaned up',
    );
  });

  it('enforces <= 30 KiB packed boot and <= 30 KiB true transitive static-import <imp-shell> boot closure via _js_minify.py', async () => {
    const gz = (buf: string | Buffer): number =>
      gzipSync(buf, {level: 9}).byteLength;

    // 1. Packed critical boot assets produced by build_frontend.sh (theme.css + boot.css + boot.js
    //    facade and its full transitive static-import closure).
    const themeCssGz = gz(readFileSync(join(UI_DIR, 'dist', 'theme.css')));
    const bootCssGz = gz(readFileSync(join(UI_DIR, 'dist', 'boot.css')));
    const bootJsGz = gz(readFileSync(join(UI_DIR, 'dist', 'boot.js')));
    assert.ok(
      themeCssGz <= 4 * 1024,
      `clients/web/dist/theme.css ${themeCssGz}B > 4096B (4 KiB)`,
    );
    assert.ok(
      bootCssGz <= 8 * 1024,
      `clients/web/dist/boot.css ${bootCssGz}B > 8192B (8 KiB)`,
    );
    const criticalPackGz = themeCssGz + bootCssGz + bootJsGz;
    assert.ok(
      criticalPackGz <= CRITICAL_BOOT_GZ_BUDGET,
      `critical boot pack (theme.css + boot.css + boot.js) ${criticalPackGz}B > ${CRITICAL_BOOT_GZ_BUDGET}B`,
    );
    const {
      staticClosure: bootFacadeClosure,
      deferredImports: bootFacadeDeferred,
    } = collectStaticAndDeferredJsClosure(['ui/boot.js']);
    assert.deepEqual(bootFacadeClosure, [
      'ui/boot.js',
      'ui/core/queue.js',
      'ui/core/reactive.js',
      'ui/theme/index.js',
      'ui/theme/theme.js',
    ]);
    assert.deepEqual(bootFacadeDeferred, []);
    const bootClosureBlobs = bootFacadeClosure.map((rel) =>
      readFileSync(resolveCompiledJs(rel)),
    );
    const bootClosurePerFileGz =
      themeCssGz +
      bootCssGz +
      bootClosureBlobs.reduce((sum, b) => sum + gz(b), 0);
    const bootClosureConcatGz =
      themeCssGz +
      bootCssGz +
      gz(bootClosureBlobs.map((b) => b.toString('utf8')).join('\n'));
    assert.ok(
      bootClosurePerFileGz <= CRITICAL_BOOT_GZ_BUDGET &&
        bootClosureConcatGz <= CRITICAL_BOOT_GZ_BUDGET,
      `ui/boot.js closure (${bootClosurePerFileGz}B per-file / ${bootClosureConcatGz}B concat gz) > ${CRITICAL_BOOT_GZ_BUDGET}B`,
    );
    // Stage the logical /assets/<sha16>/ui/* tree to verify ui/boot.js shares
    // canonical module instances and never leaks sibling union-chunk exports.
    const bootStage = makeTempDir('imp-boot-facade-');
    try {
      const unionDir = join(bootStage, 'union');
      for (const rel of bootFacadeClosure) {
        const sub = rel.slice('ui/'.length);
        const src = readFileSync(resolveCompiledJs(rel), 'utf8');
        for (const [base, extra] of [
          [bootStage, ''],
          [unionDir, rel === 'ui/boot.js' ? '' : '\nexport const __IMP_UNION_LEAK = 1;\n'],
        ] as const) {
          const dst = join(base, sub);
          mkdirSync(dirname(dst), {recursive: true});
          writeFileSync(dst, src + extra);
        }
      }
      type Ns = Record<string, unknown>;
      type BootMod = {
        theme: Ns;
        core: Record<string, Ns>;
        modules: Record<string, Ns>;
      };
      const bootMod = (await import(
        pathToFileURL(join(bootStage, 'boot.js')).href
      )) as BootMod;
      const unionMod = (await import(
        pathToFileURL(join(unionDir, 'boot.js')).href
      )) as BootMod;
      assert.deepEqual(Object.keys(bootMod).sort(), ['core', 'modules', 'theme']);
      assert.equal(Object.isFrozen(bootMod.theme), true);
      assert.equal(Object.isFrozen(bootMod.core), true);
      assert.equal(Object.isFrozen(bootMod.modules), true);
      assert.deepEqual(Object.keys(bootMod.core), ['queue', 'reactive']);
      const expectedMods = [
        'theme/theme.js',
        'theme/index.js',
        'core/reactive.js',
        'core/queue.js',
      ] as const;
      assert.deepEqual(Object.keys(bootMod.modules), [...expectedMods]);
      for (const mid of expectedMods) {
        const canon = (await import(
          pathToFileURL(join(bootStage, mid)).href
        )) as Ns;
        const projected = bootMod.modules[mid];
        const unionProjected = unionMod.modules[mid];
        assert.ok(projected && unionProjected, `missing boot namespace ${mid}`);
        assert.equal(Object.isFrozen(projected), true);
        const canonKeys = Object.keys(canon).sort();
        assert.deepEqual(Object.keys(projected), canonKeys);
        assert.deepEqual(Object.keys(unionProjected), canonKeys);
        assert.equal('__IMP_UNION_LEAK' in unionProjected, false);
        for (const k of canonKeys) {
          assert.equal(projected[k], canon[k], `${mid}.${k} must share instance`);
        }
      }
      assert.equal(bootMod.theme, bootMod.modules['theme/index.js']);
      assert.equal(bootMod.core['reactive'], bootMod.modules['core/reactive.js']);
      assert.equal(bootMod.core['queue'], bootMod.modules['core/queue.js']);
    } finally {
      rmSync(bootStage, {recursive: true, force: true});
    }

    // 2. True BFS transitive static-import <imp-shell> boot closure (exact parity with
    //    tools/verify/doctor.sh #10h via tools/verify/_js_minify.{tokenize_js,minify_css,minify_js_bytes},
    //    gzip -9 mtime=0) strictly <= 30,720 B (30 KiB) both per-file and concatenated (clients/web/SPEC.md).
    const {
      staticClosure: shellJsClosure,
      deferredImports: shellDeferredImports,
    } = collectStaticAndDeferredJsClosure(['ui/components/shell.js']);
    assert.deepEqual(shellJsClosure, [
      'ui/components/shell.js',
      'ui/core/drivable.js',
      'ui/core/focus.js',
      'ui/core/reactive.js',
    ]);
    // Deferred interaction-time import (only loaded on `actOnDrivable` / `defaultDrivables.act`
    // when `dispatch` was not already imported) resolves on disk and never enters static boot.
    assert.deepEqual(shellDeferredImports, ['ui/core/dispatch.js']);
    for (const heavy of [
      'ui/core/layout.js',
      'ui/core/mount.js',
      'ui/core/format.js',
      'ui/core/dispatch.js',
      'ui/core/key.js',
      'ui/core/doors.js',
      'ui/core/floating.js',
    ]) {
      assert.ok(
        !shellJsClosure.includes(heavy),
        `${heavy} must not be statically imported by <imp-shell> boot closure`,
      );
    }
    // Also verify decoupled @imp/core subgraphs stay decoupled independently.
    assert.deepEqual(collectTransitiveJsClosure(['ui/core/layout.js']), [
      'ui/core/focus.js',
      'ui/core/layout.js',
    ]);
    assert.deepEqual(collectTransitiveJsClosure(['ui/core/focus.js']), [
      'ui/core/focus.js',
    ]);
    assert.deepEqual(collectTransitiveJsClosure(['ui/core/drivable.js']), [
      'ui/core/drivable.js',
      'ui/core/focus.js',
    ]);
    const shellCompiledJs = shellJsClosure.map((rel) => resolveCompiledJs(rel));
    assert.ok(shellCompiledJs.every((abs) => existsSync(abs)));

    const sizesJson = execFileSync(
      resolveAssetPythonBin(),
      [
        '-c',
        [
          'import gzip, json, pathlib, sys',
          'root = pathlib.Path(sys.argv[1]); ui = root / "clients" / "web"',
          'sys.path.insert(0, str(root / "tools" / "verify"))',
          'from _js_minify import minify_css, minify_js_bytes',
          'gz = lambda b: len(gzip.compress(b, compresslevel=9, mtime=0))',
          'theme = (ui / "dist/theme.css").read_bytes()',
          'boot_css = (ui / "dist/boot.css").read_bytes()',
          'boot_js = (ui / "dist/boot.js").read_bytes()',
          'shell_css = minify_css((ui / "components/shell.css").read_text(encoding="utf-8")).encode("utf-8")',
          'js_blobs = [minify_js_bytes(pathlib.Path(p).read_text(encoding="utf-8")) for p in sys.argv[2:]]',
          'css_per = gz(theme) + gz(boot_css) + gz(shell_css)',
          'js_per = sum(gz(b) for b in js_blobs)',
          'concat_css_js = gz(theme + boot_css + shell_css) + gz(b"\\n".join(js_blobs))',
          'print(json.dumps({',
          '  "packed_boot_gz": gz(theme) + gz(boot_css) + gz(boot_js),',
          '  "transitive_files": 3 + len(js_blobs),',
          '  "transitive_css_gz": css_per,',
          '  "transitive_js_gz": js_per,',
          '  "transitive_per_file_gz": css_per + js_per,',
          '  "transitive_concat_css_js_gz": concat_css_js,',
          '}))',
        ].join('\n'),
        ROOT_DIR,
        ...shellCompiledJs,
      ],
      {encoding: 'utf8'},
    );
    const sizes = JSON.parse(sizesJson) as {
      packed_boot_gz: number;
      transitive_files: number;
      transitive_css_gz: number;
      transitive_js_gz: number;
      transitive_per_file_gz: number;
      transitive_concat_css_js_gz: number;
    };
    const manifest = JSON.parse(
      readFileSync(join(UI_DIR, 'dist', 'asset_manifest.json'), 'utf8'),
    ) as {
      assets: Record<string, {gzip_bytes: number}>;
    };
    const manifestPackedGz =
      (manifest.assets['ui/theme.css']?.gzip_bytes ?? 0) +
      (manifest.assets['ui/boot.css']?.gzip_bytes ?? 0) +
      (manifest.assets['ui/boot.js']?.gzip_bytes ?? 0);
    assert.equal(sizes.packed_boot_gz, manifestPackedGz);
    assert.ok(
      sizes.packed_boot_gz <= CRITICAL_BOOT_GZ_BUDGET,
      `packed initial boot (theme.css+boot.css+boot.js) ${sizes.packed_boot_gz}B > ${CRITICAL_BOOT_GZ_BUDGET}B`,
    );
    assert.equal(sizes.transitive_files, 7);
    assert.ok(
      sizes.transitive_per_file_gz <= CRITICAL_BOOT_GZ_BUDGET,
      `<imp-shell> 7-file static-import boot closure ${sizes.transitive_per_file_gz}B stripped-gz > ${CRITICAL_BOOT_GZ_BUDGET}B (30 KiB) budget (css=${sizes.transitive_css_gz}B, js=${sizes.transitive_js_gz}B)`,
    );
    assert.ok(
      sizes.transitive_concat_css_js_gz <= CRITICAL_BOOT_GZ_BUDGET &&
        sizes.transitive_concat_css_js_gz <= sizes.transitive_per_file_gz,
      `concat CSS+JS ${sizes.transitive_concat_css_js_gz}B must not exceed per-file ${sizes.transitive_per_file_gz}B or ${CRITICAL_BOOT_GZ_BUDGET}B`,
    );

    // 3. Verify element.js closure also resolves completely in compiled dist/.
    const elemClosure = collectTransitiveJsClosure([
      'ui/components/element.js',
    ]);
    assert.ok(elemClosure.every((rel) => existsSync(resolveCompiledJs(rel))));
  });

  it('normalizes render-, scenario-, and case-style dev gallery fixtures cleanly via clients/web/gallery/index.ts', () => {
    const {cem} = generateCemAndLlms(ROOT_DIR);
    const entries = extractGalleryEntries(cem as GalleryCemManifest);
    assert.equal(entries.length, cem.modules.length);

    let disposed = 0;
    const makeStubHost = (): HTMLElement =>
      ({
        firstElementChild: null,
        querySelector: () => null,
        replaceChildren: () => {
          disposed += 1;
        },
      }) as unknown as HTMLElement;

    const r1 = normalizeFixtureModule(
      {
        buttonFixture: {
          tag: 'imp-button',
          title: 'Button',
          exemplar: 1,
          cohort: 'A',
          states: ['rest', 'hover', 'focus', 'custom-non-standard'],
          render: () => ({
            dispose: () => {
              disposed += 10;
            },
          }),
        },
      },
      {stem: 'button', tag: 'imp-button'},
    );
    assert.equal(r1.tag, 'imp-button');
    assert.equal(r1.exemplar, 1);
    assert.deepEqual(r1.states, ['rest', 'hover', 'focus']);
    r1.render(makeStubHost()).dispose();
    assert.equal(disposed, 11);

    disposed = 0;
    const r2 = normalizeFixtureModule(
      {
        shellFixture: {
          tag: 'imp-shell',
          title: 'Shell',
          scenarios: [{id: 'default', label: 'Default', render: () => null}],
        },
      },
      {stem: 'shell', tag: 'imp-shell'},
    );
    assert.equal(r2.scenarios.length, 1);
    r2.render(makeStubHost()).dispose();
    assert.equal(disposed, 1);

    disposed = 0;
    const r3 = normalizeFixtureModule(
      {
        tableFixture: {
          tag: 'imp-table',
          title: 'Table',
          exemplar: 11,
          cases: [
            {
              id: 'standard',
              title: 'Standard',
              mount: () => ({
                destroy: () => {
                  disposed += 20;
                },
              }),
            },
          ],
        },
      },
      {stem: 'table', tag: 'imp-table'},
    );
    assert.equal(r3.exemplar, 11);
    r3.render(makeStubHost()).dispose();
    assert.equal(disposed, 21);
  });

  it('doctor.sh --strict #10h passes at @HEAD and fails non-zero on 1-byte CEM/llms.txt drift or missing fixture', () => {
    const clean = spawnSync(
      'bash',
      [join(ROOT_DIR, 'tools', 'verify', 'doctor.sh'), '--strict'],
      {
        cwd: ROOT_DIR,
        env: {...process.env, NODE_BIN: process.execPath},
        encoding: 'utf8',
      },
    );
    assert.equal(
      clean.status,
      0,
      `doctor.sh --strict failed:\n${clean.stdout}\n${clean.stderr}`,
    );
    assert.match(
      clean.stdout,
      /Zero architectural invariant violations detected!/,
    );

    // Build a lightweight symlinked workspace mirror under SWARM_TMP_ROOT (copying doctor.sh so
    // BASH_SOURCE[0]/../.. resolves to mirror; omitting global tsc lookup for fast <2s #10h mutation checks).
    const mirror = makeTempDir('imp-m4e-doc10h-');
    try {
      for (const entry of readdirSync(ROOT_DIR)) {
        if (
          entry === 'clients' ||
          entry === 'tools' ||
          entry === 'target' ||
          entry === 'google' ||
          entry === 'tsconfig.json'
        ) {
          continue;
        }
        symlinkSync(join(ROOT_DIR, entry), join(mirror, entry));
      }
      mkdirSync(join(mirror, 'tools', 'verify'), {recursive: true});
      for (const entry of readdirSync(join(ROOT_DIR, 'tools'))) {
        if (entry === 'verify' || entry === 'eval') continue;
        symlinkSync(join(ROOT_DIR, 'tools', entry), join(mirror, 'tools', entry));
      }
      for (const entry of readdirSync(join(ROOT_DIR, 'tools', 'verify'))) {
        if (entry === '__pycache__') continue;
        const src = join(ROOT_DIR, 'tools', 'verify', entry);
        if (entry === 'doctor.sh') {
          writeFileSync(join(mirror, 'tools', 'verify', entry), readFileSync(src));
        } else {
          symlinkSync(src, join(mirror, 'tools', 'verify', entry));
        }
      }
      mkdirSync(join(mirror, 'clients', 'web', 'dist'), {recursive: true});
      for (const entry of readdirSync(join(ROOT_DIR, 'clients'))) {
        if (entry === 'web') continue;
        symlinkSync(join(ROOT_DIR, 'clients', entry), join(mirror, 'clients', entry));
      }
      mkdirSync(join(mirror, 'clients', 'web', 'gallery', 'fixtures'), {recursive: true});
      for (const entry of readdirSync(UI_DIR)) {
        if (entry === 'dist' || entry === 'gallery') continue;
        symlinkSync(join(UI_DIR, entry), join(mirror, 'clients', 'web', entry));
      }
      for (const entry of readdirSync(join(UI_DIR, 'gallery'))) {
        if (entry === 'fixtures') continue;
        symlinkSync(
          join(UI_DIR, 'gallery', entry),
          join(mirror, 'clients', 'web', 'gallery', entry),
        );
      }
      for (const entry of readdirSync(join(UI_DIR, 'gallery', 'fixtures'))) {
        symlinkSync(
          join(UI_DIR, 'gallery', 'fixtures', entry),
          join(mirror, 'clients', 'web', 'gallery', 'fixtures', entry),
        );
      }
      for (const entry of readdirSync(join(UI_DIR, 'dist'))) {
        symlinkSync(
          join(UI_DIR, 'dist', entry),
          join(mirror, 'clients', 'web', 'dist', entry),
        );
      }

      const mirrorDoctor = join(mirror, 'tools', 'verify', 'doctor.sh');
      const symlinkedGenCem = join(mirror, 'clients', 'web', 'scripts', 'gen_cem.ts');

      // (a) Symlinked gen_cem.ts --check must actually run main() (never silent exit-0 no-op).
      const symClean = spawnSync(
        process.execPath,
        [symlinkedGenCem, '--check', '--root', mirror],
        {encoding: 'utf8'},
      );
      assert.equal(
        symClean.status,
        0,
        `symlinked gen_cem.ts --check failed:\n${symClean.stderr}`,
      );
      assert.match(symClean.stdout, /CEM 2\.1\.0 \+ llms\.txt check passed/);

      // (b) Mutating a component .ts while ui/dist/{custom-elements.json,llms.txt} still match
      //     generated_docs SHA-256 proves both symlinked gen_cem.ts --check AND doctor.sh #10h
      //     detect source-vs-CEM drift through symlinks (not only manifest hash drift).
      unlinkSync(join(mirror, 'clients', 'web', 'components'));
      mkdirSync(join(mirror, 'clients', 'web', 'components'), {recursive: true});
      for (const entry of readdirSync(join(UI_DIR, 'components'))) {
        symlinkSync(
          join(UI_DIR, 'components', entry),
          join(mirror, 'clients', 'web', 'components', entry),
        );
      }
      const badgeSrc = readFileSync(
        join(UI_DIR, 'components', 'badge.ts'),
        'utf8',
      );
      const driftedBadge = badgeSrc.replace(
        /observedAttributes\s*=\s*\[/,
        "observedAttributes = ['data-drift-probe', ",
      );
      assert.notEqual(
        driftedBadge,
        badgeSrc,
        'expected observedAttributes in badge.ts',
      );
      rmSync(join(mirror, 'clients', 'web', 'components', 'badge.ts'));
      writeFileSync(
        join(mirror, 'clients', 'web', 'components', 'badge.ts'),
        driftedBadge,
        'utf8',
      );

      const symDrift = spawnSync(
        process.execPath,
        [symlinkedGenCem, '--check', '--root', mirror],
        {encoding: 'utf8'},
      );
      assert.notEqual(
        symDrift.status,
        0,
        'symlinked gen_cem.ts --check must fail non-zero on component source drift',
      );
      assert.match(symDrift.stderr, /CEM\/llms\.txt drift detected/);

      const docSrcDrift = spawnSync('bash', [mirrorDoctor, '--strict'], {
        cwd: mirror,
        env: {...process.env, NODE_BIN: process.execPath, TSC_BIN: ''},
        encoding: 'utf8',
      });
      assert.notEqual(
        docSrcDrift.status,
        0,
        'doctor.sh #10h must catch component source drift via symlinked gen_cem.ts --check even when generated_docs SHA-256 matches',
      );
      assert.match(docSrcDrift.stdout, /CEM\/llms\.txt drift detected/);

      // Restore clean badge.ts and verify explicit invalid NODE_BIN fails closed.
      rmSync(join(mirror, 'clients', 'web', 'components', 'badge.ts'));
      symlinkSync(
        join(UI_DIR, 'components', 'badge.ts'),
        join(mirror, 'clients', 'web', 'components', 'badge.ts'),
      );
      const badNode = spawnSync('bash', [mirrorDoctor, '--strict'], {
        cwd: mirror,
        env: {
          ...process.env,
          NODE_BIN: join(mirror, 'no-such-node-binary'),
          TSC_BIN: '',
        },
        encoding: 'utf8',
      });
      assert.notEqual(
        badNode.status,
        0,
        'invalid explicit NODE_BIN must fail closed',
      );
      assert.match(
        badNode.stdout,
        /explicit NODE_BIN=.*missing or not executable/,
      );

      // (c) Inject 4 distinct #10h violations simultaneously (1-byte CEM drift, 1-byte llms.txt drift,
      // missing dev fixture, and dev gallery leak in asset_manifest.json) and assert doctor.sh --strict
      // catches every single one and exits non-zero (even without tsc).
      const origCem = readFileSync(
        join(UI_DIR, 'dist', 'custom-elements.json'),
        'utf8',
      );
      rmSync(join(mirror, 'clients', 'web', 'dist', 'custom-elements.json'));
      writeFileSync(
        join(mirror, 'clients', 'web', 'dist', 'custom-elements.json'),
        `${origCem} `,
        'utf8',
      );

      const origLlms = readFileSync(join(UI_DIR, 'dist', 'llms.txt'), 'utf8');
      rmSync(join(mirror, 'clients', 'web', 'dist', 'llms.txt'));
      writeFileSync(
        join(mirror, 'clients', 'web', 'dist', 'llms.txt'),
        origLlms.replace(
          '- `<imp-badge>` (`ui/components/badge.js`)',
          '- `<imp-legacy-leak>` (`ui/components/legacy_leak.js`)',
        ),
        'utf8',
      );

      const origManifest = JSON.parse(
        readFileSync(join(UI_DIR, 'dist', 'asset_manifest.json'), 'utf8'),
      ) as {
        assets: Record<string, {sha256: string; bytes: number; mime: string}>;
        generated_docs: Record<
          string,
          {sha256: string; bytes: number; mime: string}
        >;
      };
      origManifest.assets['ui/gallery/index.js'] = {
        sha256: '0'.repeat(64),
        bytes: 1,
        mime: 'text/javascript',
      };
      rmSync(join(mirror, 'clients', 'web', 'dist', 'asset_manifest.json'));
      writeFileSync(
        join(mirror, 'clients', 'web', 'dist', 'asset_manifest.json'),
        JSON.stringify(origManifest, null, 2),
        'utf8',
      );

      rmSync(join(mirror, 'clients', 'web', 'gallery', 'fixtures', 'button.fixture.ts'));

      const mutated = spawnSync('bash', [mirrorDoctor, '--strict'], {
        cwd: mirror,
        env: {...process.env, NODE_BIN: process.execPath, TSC_BIN: ''},
        encoding: 'utf8',
      });
      assert.notEqual(
        mutated.status,
        0,
        'doctor.sh #10h must exit non-zero on drift/parity/leak violations',
      );
      assert.match(mutated.stdout, /\[cem-llms-and-fixture-parity\]/);
      assert.match(mutated.stdout, /clients\/web\/dist\/custom-elements\.json:.*drift/i);
      assert.match(mutated.stdout, /clients\/web\/dist\/llms\.txt:.*drift/i);
      assert.match(
        mutated.stdout,
        /dev-only gallery\/fixture asset\(s\) leaked into prod manifest/,
      );
      assert.match(
        mutated.stdout,
        /missing dev gallery fixture clients\/web\/gallery\/fixtures\/button\.fixture\.ts/,
      );

      // (d) Restore clean docs, manifest, and fixture, then inject all 3 <imp-shell> #10h regressions in
      //     one run: (1) static `import '../core/layout.js'` pushing the true BFS static-import closure
      //     past 30,720 B, (2) fake-lazy dynamic `import(...)` inside `connectedCallback` + a top-level
      //     timer callback, and (3) an unresolved deferred `import('../core/no_such_mod.js')`.
      for (const fname of [
        'custom-elements.json',
        'llms.txt',
        'asset_manifest.json',
      ]) {
        rmSync(join(mirror, 'clients', 'web', 'dist', fname));
        symlinkSync(
          join(UI_DIR, 'dist', fname),
          join(mirror, 'clients', 'web', 'dist', fname),
        );
      }
      symlinkSync(
        join(UI_DIR, 'gallery', 'fixtures', 'button.fixture.ts'),
        join(mirror, 'clients', 'web', 'gallery', 'fixtures', 'button.fixture.ts'),
      );
      unlinkSync(join(mirror, 'clients', 'web', 'components', 'dist'));
      mkdirSync(join(mirror, 'clients', 'web', 'components', 'dist'), {recursive: true});
      for (const entry of readdirSync(join(UI_DIR, 'components', 'dist'))) {
        symlinkSync(
          join(UI_DIR, 'components', 'dist', entry),
          join(mirror, 'clients', 'web', 'components', 'dist', entry),
        );
      }
      const origShellJs = readFileSync(
        join(UI_DIR, 'components', 'dist', 'shell.js'),
        'utf8',
      );
      const withStaticImport = origShellJs.replace(
        '// @generated\n',
        "// @generated\nimport '../core/layout.js';\n",
      );
      assert.notEqual(
        withStaticImport,
        origShellJs,
        'expected // @generated header in clients/web/components/dist/shell.js',
      );
      const regressedShellJs = withStaticImport.replace(
        /\bconnectedCallback\(\)\s*\{/,
        "$& void import('../core/key.js');",
      );
      assert.notEqual(
        regressedShellJs,
        withStaticImport,
        'expected connectedCallback() method in clients/web/components/dist/shell.js',
      );
      rmSync(join(mirror, 'clients', 'web', 'components', 'dist', 'shell.js'));
      writeFileSync(
        join(mirror, 'clients', 'web', 'components', 'dist', 'shell.js'),
        `${regressedShellJs}\nsetTimeout(() => { void import('../core/mount.js'); }, 0);\nfunction _badDeferred() { return import('../core/no_such_mod.js'); }\nvoid _badDeferred;\n`,
        'utf8',
      );
      const shellReg = spawnSync('bash', [mirrorDoctor, '--strict'], {
        cwd: mirror,
        env: {...process.env, NODE_BIN: process.execPath, TSC_BIN: ''},
        encoding: 'utf8',
      });
      assert.notEqual(
        shellReg.status,
        0,
        'doctor.sh #10h must fail closed on <imp-shell> >30KiB static closure, fake-lazy dynamic import, or unresolved import',
      );
      assert.match(
        shellReg.stdout,
        /clients\/web\/components\/dist\/shell\.js: <imp-shell> static-import boot closure \(8 files\) \d+B per-file \/ \d+B concat stripped-gz exceeds 30KiB \(30720B\) budget/,
      );
      assert.match(
        shellReg.stdout,
        /eager or non-literal dynamic import\(\.\.\.\) in <imp-shell> static boot closure:.*connectedCallback.*top-level block\/IIFE\/callback/,
      );
      assert.match(
        shellReg.stdout,
        /unresolved transitive <imp-shell> ESM import\(s\):.*no_such_mod\.js/,
      );
    } finally {
      rmSync(mirror, {recursive: true, force: true});
    }
    assert.equal(existsSync(mirror), false);
  });
});
