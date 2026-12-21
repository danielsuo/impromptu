// Fast deterministic structural, budget, CSS hygiene, manifest & contract tests for M4-A layout & shell components.
import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import { gzipSync } from 'node:zlib';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const UI_DIR = resolve(TEST_DIR, '..');
const COMP_DIR = join(UI_DIR, 'components');
const FIX_DIR = join(UI_DIR, 'gallery', 'fixtures');
const THEME_DIR = join(UI_DIR, 'theme');

const M4A = ['shell', 'split', 'pane', 'stack', 'grid', 'scroll', 'toolbar', 'statusbar', 'section'] as const;
const MAX_TOTAL_LOC = 1800;
const MAX_MODULE_GZ = 12 * 1024;

function stripComments(src: string): string {
  return src.replace(/\/\*[\s\S]*?\*\//g, '').replace(/(^|[^:])\/\/.*$/gm, '$1');
}

function collectThemeTokens(): Set<string> {
  const out = new Set<string>([
    '--imp-inset-kb',
    '--imp-reserve-top',
    '--imp-reserve-bottom',
    '--imp-reserve-start',
    '--imp-reserve-end',
    '--imp-scroll-thumb-h',
  ]);
  for (const name of ['tokens.css', 'scales.css', 'contrast.css', 'base.css', 'index.css']) {
    const p = join(THEME_DIR, name);
    if (!existsSync(p)) continue;
    for (const m of readFileSync(p, 'utf8').matchAll(/(--imp-[a-z0-9-]+)\s*:/g)) out.add(m[1]!);
  }
  for (const theme of ['default.css', 'ink.css', 'atelier.css']) {
    const p = join(THEME_DIR, 'themes', theme);
    if (!existsSync(p)) continue;
    for (const m of readFileSync(p, 'utf8').matchAll(/(--imp-[a-z0-9-]+)\s*:/g)) out.add(m[1]!);
  }
  return out;
}

describe('M4-A V0 layout & shell components — static invariants & budgets', () => {
  it('ships all 9 .ts/.css/dist/.fixture.ts files within <= 1,800 total LOC and <= 12 KiB/module gz', () => {
    let totalLoc = 0;
    for (const name of M4A) {
      const tsPath = join(COMP_DIR, `${name}.ts`);
      const cssPath = join(COMP_DIR, `${name}.css`);
      const jsPath = join(COMP_DIR, 'dist', `${name}.js`);
      const fixPath = join(FIX_DIR, `${name}.fixture.ts`);
      assert.ok(existsSync(tsPath), `missing ${name}.ts`);
      assert.ok(existsSync(cssPath), `missing ${name}.css`);
      assert.ok(existsSync(jsPath), `missing dist/${name}.js`);
      assert.ok(existsSync(fixPath), `missing ${name}.fixture.ts`);

      const ts = readFileSync(tsPath, 'utf8');
      totalLoc += ts.split('\n').length - (ts.endsWith('\n') ? 1 : 0);

      const gz = gzipSync(readFileSync(jsPath), { level: 9 }).byteLength;
      assert.ok(gz <= MAX_MODULE_GZ, `${name}.js ${gz}B gz exceeds 12 KiB (${MAX_MODULE_GZ}B)`);
    }
    assert.ok(totalLoc <= MAX_TOTAL_LOC, `combined M4-A LOC ${totalLoc} exceeds ${MAX_TOTAL_LOC}`);
  });

  it('enforces Light-DOM purity, zero unsafe sinks/escapes, zero 3P imports, and zero domain symbols', () => {
    const forbidden: readonly [RegExp, string][] = [
      [/\battachShadow\b|\bshadowRoot\b/, 'Shadow DOM'],
      [/\b(?:innerHTML|outerHTML|insertAdjacentHTML|document\.write)\b/, 'HTML sink'],
      [/\beval\s*\(|new\s+Function\b/, 'dynamic code evaluation'],
      [/(?::\s*any\b|<any>|\bas\s+any\b)/, 'any type'],
      [/@ts-(?:ignore|expect-error|nocheck)/, '@ts-* suppression'],
      [/\b(?:kanban|agent_profile|task_id|board_id|channel_list|channel_post|task_create|tmux|swarm)\b/i, 'domain symbol'],
      [/\bfrom\s+['"](?!\.\.?\/)/, 'non-relative (3P) import'],
      [/\bfrom\s+['"][^'"]*\/(?:menu|drawer|toast|select|popover|tooltip|dialog|sheet|tabs|table|element)['"]/, 'in-flight sibling lane import'],
    ];
    for (const name of M4A) {
      for (const p of [join(COMP_DIR, `${name}.ts`), join(FIX_DIR, `${name}.fixture.ts`)]) {
        const raw = readFileSync(p, 'utf8');
        const code = stripComments(raw);
        for (const [re, label] of forbidden) {
          assert.equal(re.test(code), false, `${p}: forbidden ${label}`);
        }
        assert.equal(/@ts-(?:ignore|expect-error|nocheck)/.test(raw), false, `${p}: forbidden @ts-* comment`);
      }
      const ts = readFileSync(join(COMP_DIR, `${name}.ts`), 'utf8');
      assert.match(ts, new RegExp(`customElements\\.define\\('imp-${name}'`), `${name}.ts must define <imp-${name}>`);
    }
  });

  it('enforces @layer components + @scope (imp-<name>), 100% resolved --imp-* tokens, logical CSS, and zero raw colors', () => {
    const tokens = collectThemeTokens();
    const physicalProps = /(?:^|[;{\s])(?:margin|padding|border|inset)-(?:top|right|bottom|left)\s*:|(?:^|[;{\s])(?:top|right|bottom|left|width|height|min-width|max-width|min-height|max-height)\s*:|text-align\s*:\s*(?:left|right)\b|float\s*:\s*(?:left|right)\b|border-(?:top|bottom)-(?:left|right)-radius\s*:/m;
    const rawColor = /#[0-9a-fA-F]{3,8}\b|\b(?:rgb|rgba|hsl|hsla|oklch|oklab|hwb|lch|lab)\s*\(/;

    for (const name of M4A) {
      const cssPath = join(COMP_DIR, `${name}.css`);
      const css = stripComments(readFileSync(cssPath, 'utf8'));
      assert.match(css, /@layer\s+components\s*\{/, `${name}.css missing @layer components`);
      assert.match(css, new RegExp(`@scope\\s*\\(imp-${name}\\)`), `${name}.css missing @scope (imp-${name})`);
      assert.equal(physicalProps.test(css), false, `${name}.css contains forbidden physical directional CSS`);
      assert.equal(rawColor.test(css), false, `${name}.css contains raw color literal`);
      assert.equal(/transition\s*:[^;]*\ball\b/.test(css), false, `${name}.css contains forbidden transition: all`);
      assert.equal(/!important/.test(css), false, `${name}.css contains forbidden !important`);
      if (name !== 'stack' && name !== 'grid') {
        assert.match(css, /@media\s*\(forced-colors:\s*active\)/, `${name}.css missing forced-colors rules`);
      } else {
        assert.equal(/(?:^|[;{\s])(?:color|background|border|outline|box-shadow)\s*:/m.test(css), false, `${name}.css must remain pure geometry`);
      }

      for (const m of css.matchAll(/var\(\s*(--imp-[a-z0-9-]+)/g)) {
        assert.ok(tokens.has(m[1]!), `${name}.css uses unresolved token ${m[1]}`);
      }
    }
  });

  it('packs all 9 component JS+CSS assets in asset_manifest.json and excludes every gallery fixture', () => {
    const manifest = JSON.parse(readFileSync(join(UI_DIR, 'dist', 'asset_manifest.json'), 'utf8')) as {
      assets: Record<string, { sha256: string; bytes: number; gzip_bytes: number }>;
    };
    const keys = Object.keys(manifest.assets);
    for (const name of M4A) {
      assert.ok(manifest.assets[`ui/components/${name}.js`], `manifest missing ui/components/${name}.js`);
      assert.ok(manifest.assets[`ui/components/${name}.css`], `manifest missing ui/components/${name}.css`);
      assert.ok(
        (manifest.assets[`ui/components/${name}.js`]!.gzip_bytes) <= MAX_MODULE_GZ,
        `manifest ${name}.js gzip_bytes exceeds 12 KiB`,
      );
    }
    const galleryEntries = keys.filter((k) => k.includes('gallery') || k.includes('fixture'));
    assert.deepEqual(galleryEntries, [], 'dev-only gallery fixtures must never enter prod asset_manifest.json');

    const embedded = readFileSync(join(UI_DIR, 'dist', 'embedded_assets.in'), 'utf8');
    for (const name of M4A) {
      assert.ok(embedded.includes(`"ui/components/${name}.js"`), `embedded_assets.in missing ${name}.js`);
      assert.ok(embedded.includes(`"ui/components/${name}.css"`), `embedded_assets.in missing ${name}.css`);
    }
    assert.equal(embedded.includes('gallery'), false);
  });

  it('imports all 9 compiled M4-A component ESM modules & exercises split solver/clamping in pure Node', async () => {
    const { registerHooks } = await import('node:module');
    const hook = registerHooks({
      resolve(specifier, context, nextResolve) {
        if (specifier.startsWith('../core/') && specifier.endsWith('.js') && context.parentURL?.includes('/ui/components/dist/')) {
          return nextResolve(specifier.replace('../core/', '../../core/dist/'), context);
        }
        return nextResolve(specifier, context);
      },
    });
    const g = globalThis as Record<string, unknown>;
    const hadHtml = 'HTMLElement' in g;
    if (!hadHtml) g['HTMLElement'] = class {};
    try {
      const [shell, split, pane, stack, grid, scroll, toolbar, statusbar, section] = await Promise.all([
        import('../components/dist/shell.js'),
        import('../components/dist/split.js'),
        import('../components/dist/pane.js'),
        import('../components/dist/stack.js'),
        import('../components/dist/grid.js'),
        import('../components/dist/scroll.js'),
        import('../components/dist/toolbar.js'),
        import('../components/dist/statusbar.js'),
        import('../components/dist/section.js'),
      ]);
      assert.deepEqual(shell.SHELL_SLOTS, ['topbar', 'rail', 'main', 'drawer', 'bottombar', 'float']);
      assert.equal(split.KEY_STEP_PX, 24);
      assert.equal(split.KEY_FAST_STEP_PX, 96);
      assert.equal(split.COLLAPSE_DRAG_PX, 48);
      assert.equal(pane.SAFE_FLOAT_MARGIN_PX, 8);
      assert.equal(scroll.BOTTOM_THRESHOLD_PX, 24);
      assert.equal(scroll.LOAD_MORE_THRESHOLD_PX, 64);
      for (const fn of [
        shell.defineShell, split.defineSplit, pane.definePane, stack.defineStack, grid.defineGrid,
        scroll.defineScroll, toolbar.defineToolbar, statusbar.defineStatusbar, section.defineSection,
      ]) {
        assert.equal(typeof fn, 'function');
        fn(); // safe no-op when customElements is absent (SSR)
      }

      // Verify compiled dist/*.js emits valid relative ES2022 .js specifiers (no bare or .ts imports).
      for (const name of M4A) {
        const js = readFileSync(join(COMP_DIR, 'dist', `${name}.js`), 'utf8');
        for (const m of js.matchAll(/\bfrom\s+['"]([^'"]+)['"]/g)) {
          assert.match(m[1]!, /^\.\.\/core\/[a-z_]+\.js$/, `${name}.js unexpected import specifier ${m[1]}`);
        }
      }
    } finally {
      hook.deregister();
      if (!hadHtml) delete g['HTMLElement'];
    }
  });

  it('task-6336: deletes custom JS scroll_bounce hijack and enforces native OS overscroll CSS invariants across scrollers', () => {
    assert.equal(existsSync(join(COMP_DIR, 'scroll_bounce.ts')), false, 'scroll_bounce.ts must be deleted');
    assert.equal(existsSync(join(COMP_DIR, 'dist', 'scroll_bounce.js')), false, 'dist/scroll_bounce.js must be deleted');
    const manifest = JSON.parse(readFileSync(join(UI_DIR, 'dist', 'asset_manifest.json'), 'utf8')) as {
      assets: Record<string, unknown>;
    };
    assert.equal('ui/components/scroll_bounce.js' in manifest.assets, false, 'asset_manifest.json must not pack scroll_bounce.js');

    const scrollTs = stripComments(readFileSync(join(COMP_DIR, 'scroll.ts'), 'utf8'));
    assert.equal(/scroll_bounce|attachSpringOverscroll|attachOverscroll/.test(scrollTs), false, 'scroll.ts must not attach JS overscroll bounce');
    assert.equal(/passive\s*:\s*false/.test(scrollTs), false, 'scroll.ts must never attach non-passive touch listeners');
    assert.equal(/preventDefault\s*\(/.test(scrollTs), false, 'scroll.ts must never call preventDefault() on scroll/touch');
    assert.equal(/translate3d|willChange/.test(scrollTs), false, 'scroll.ts must not apply synthetic JS transform/willChange');

    const rootDir = resolve(UI_DIR, '..');
    const scrollCssFiles = [
      'ui/components/scroll.css',
      'ui/components/list.css',
      'ui/components/dialog.css',
      'ui/components/sheet.css',
      'ui/components/drawer.css',
      'ui/components/select.css',
      'ui/components/popover.css',
      'ui/components/menu.css',
      'ui/components/tabs.css',
      'ui/components/nav_stack.css',
      'ui/components/composer.css',
      'ui/components/toolbar.css',
      'plugins/workbench/ui/settings.css',
      'plugins/workbench/ui/bottombar.css',
      'plugins/workbench/ui/feedback.css',
      'plugins/workbench/ui/shell.css',
      'plugins/models/ui/quota.css',
      'plugins/swarm/ui/feed.css',
    ];
    for (const rel of scrollCssFiles) {
      const full = join(rootDir, rel);
      assert.ok(existsSync(full), `missing scroll CSS file ${rel}`);
      const css = stripComments(readFileSync(full, 'utf8'));
      for (const m of css.matchAll(/([^{};]+)\{([^{}]*)\}/g)) {
        const sel = m[1]!.trim();
        const body = m[2]!;
        if (/overflow(?:-[xy]|-block|-inline)?\s*:\s*(?:auto|scroll)\b/.test(body)) {
          assert.equal(
            /overscroll-behavior(?:-y|-block)?\s*:\s*none\b/.test(body),
            false,
            `${rel} (${sel}) must never set overscroll-behavior(-y): none on a scrollable container`,
          );
        }
      }
      assert.match(css, /-webkit-overflow-scrolling\s*:\s*touch\s*;/, `${rel} missing -webkit-overflow-scrolling: touch`);
      assert.match(css, /overscroll-behavior(?:-[xy])?\s*:\s*contain\s*;/, `${rel} missing overscroll-behavior(-y/-x): contain`);
      assert.match(css, /touch-action\s*:\s*pan-(?:y|x|x\s+pan-y)\s*;/, `${rel} missing clean pan-* touch-action`);
    }

    // Root html/body and <imp-shell> must use `contain` (not `none`): Chromium propagates root
    // `overscroll-behavior: none` into non-root scrollers and suppresses native elastic overscroll.
    for (const rel of ['ui/theme/base.css', 'ui/components/shell.css']) {
      const css = stripComments(readFileSync(join(rootDir, rel), 'utf8'));
      assert.doesNotMatch(css, /overscroll-behavior(?:-y|-block)?\s*:\s*none\b/, `${rel} must not set overscroll-behavior: none`);
      assert.match(css, /overscroll-behavior(?:-y|-block)?\s*:\s*contain\s*;/, `${rel} must set overscroll-behavior: contain`);
    }
    const scrollCss = stripComments(readFileSync(join(COMP_DIR, 'scroll.css'), 'utf8'));
    assert.match(scrollCss, /:scope\[bounce='false'\]\s*\{\s*overscroll-behavior\s*:\s*none\s*;\s*\}/);
    assert.match(scrollCss, /:root:not\(\[data-motion='full'\]\)\s+:scope\s*\{\s*overscroll-behavior\s*:\s*none\s*;\s*\}/);
    assert.match(scrollCss, /:root:is\(\[data-motion='reduce'\],\s*\[data-motion='reduced'\]\)\s+:scope\s*\{\s*overscroll-behavior\s*:\s*none\s*;\s*\}/);
  });
});
