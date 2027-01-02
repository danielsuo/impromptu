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
      [/\bimp-(?:tasks|wb|flywheel|views|agents|models|swarm)-/, 'plugin-specific class/symbol'],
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
    const helperPath = join(COMP_DIR, 'scroll_helpers.ts');
    const helperRaw = readFileSync(helperPath, 'utf8');
    const helperCode = stripComments(helperRaw);
    for (const [re, label] of forbidden) {
      assert.equal(re.test(helperCode), false, `${helperPath}: forbidden ${label}`);
    }
    assert.equal(/@ts-(?:ignore|expect-error|nocheck)/.test(helperRaw), false, `${helperPath}: forbidden @ts-* comment`);
    assert.equal(/passive\s*:\s*false|preventDefault\s*\(|translate3d|willChange/.test(helperCode), false, 'scroll_helpers.ts must stay passive with zero scroll/transform hijack');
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
    assert.ok(manifest.assets['ui/components/scroll_helpers.js'], 'manifest missing ui/components/scroll_helpers.js');
    assert.ok(
      manifest.assets['ui/components/scroll_helpers.js']!.gzip_bytes <= MAX_MODULE_GZ,
      'manifest scroll_helpers.js gzip_bytes exceeds 12 KiB',
    );
    const galleryEntries = keys.filter((k) => k.includes('gallery') || k.includes('fixture'));
    assert.deepEqual(galleryEntries, [], 'dev-only gallery fixtures must never enter prod asset_manifest.json');

    const embedded = readFileSync(join(UI_DIR, 'dist', 'embedded_assets.in'), 'utf8');
    for (const name of M4A) {
      assert.ok(embedded.includes(`"ui/components/${name}.js"`), `embedded_assets.in missing ${name}.js`);
      assert.ok(embedded.includes(`"ui/components/${name}.css"`), `embedded_assets.in missing ${name}.css`);
    }
    assert.ok(embedded.includes('"ui/components/scroll_helpers.js"'), 'embedded_assets.in missing scroll_helpers.js');
    assert.equal(embedded.includes('gallery'), false);
  });

  it('imports all 9 compiled M4-A component ESM modules & exercises split solver/clamping in pure Node', async () => {
    const { registerHooks } = await import('node:module');
    const hook = registerHooks({
      resolve(specifier, context, nextResolve) {
        if (specifier.startsWith('../core/') && specifier.endsWith('.js') && context.parentURL?.includes('/clients/web/components/dist/')) {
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
      for (const name of [...M4A, 'scroll_helpers'] as const) {
        const js = readFileSync(join(COMP_DIR, 'dist', `${name}.js`), 'utf8');
        const allowed = name === 'scroll' || name === 'pane' || name === 'split'
          ? /^(?:\.\.\/core\/[a-z_]+|\.\/scroll_helpers)\.js$/
          : /^\.\.\/core\/[a-z_]+\.js$/;
        for (const m of js.matchAll(/\bfrom\s+['"]([^'"]+)['"]/g)) {
          assert.match(m[1]!, allowed, `${name}.js unexpected import specifier ${m[1]}`);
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

    const rootDir = resolve(UI_DIR, '..', '..');
    const scrollCssFiles = [
      'clients/web/components/scroll.css',
      'clients/web/components/list.css',
      'clients/web/components/dialog.css',
      'clients/web/components/sheet.css',
      'clients/web/components/drawer.css',
      'clients/web/components/select.css',
      'clients/web/components/popover.css',
      'clients/web/components/menu.css',
      'clients/web/components/tabs.css',
      'clients/web/components/nav_stack.css',
      'clients/web/components/composer.css',
      'clients/web/components/toolbar.css',
      'packages/workbench/ui/settings.css',
      'packages/workbench/ui/bottombar.css',
      'packages/workbench/ui/feedback.css',
      'packages/workbench/ui/shell.css',
      'packages/models/ui/quota.css',
      'packages/swarm/ui/feed.css',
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
    for (const rel of ['clients/web/theme/base.css', 'clients/web/components/shell.css']) {
      const css = stripComments(readFileSync(join(rootDir, rel), 'utf8'));
      assert.doesNotMatch(css, /overscroll-behavior(?:-y|-block)?\s*:\s*none\b/, `${rel} must not set overscroll-behavior: none`);
      assert.match(css, /overscroll-behavior(?:-y|-block)?\s*:\s*contain\s*;/, `${rel} must set overscroll-behavior: contain`);
    }
    const scrollCss = stripComments(readFileSync(join(COMP_DIR, 'scroll.css'), 'utf8'));
    assert.match(scrollCss, /:scope\[bounce='false'\]\s*\{\s*overscroll-behavior\s*:\s*none\s*;\s*\}/);
    assert.match(scrollCss, /:root:not\(\[data-motion='full'\]\)\s+:scope\s*\{\s*overscroll-behavior\s*:\s*none\s*;\s*\}/);
    assert.match(scrollCss, /:root:is\(\[data-motion='reduce'\],\s*\[data-motion='reduced'\]\)\s+:scope\s*\{\s*overscroll-behavior\s*:\s*none\s*;\s*\}/);

    // Guard against Blink full-subtree :has() invalidation on <imp-shell> (use synced attrs;
    // bottombar-local :has() is scoped strictly away from the main content subtree).
    const shellCss = stripComments(readFileSync(join(COMP_DIR, 'shell.css'), 'utf8'));
    assert.doesNotMatch(shellCss, /:scope[^\s{,>+~]*:has\(/, 'shell.css must not use :has() on the root :scope');
    assert.match(shellCss, /:scope:not\(\[data-has-rail-start\]\)/);
    assert.match(shellCss, /:scope:not\(\[data-has-rail-end\]\)/);
  });

  it('task-58: KeyboardScrollAnchor, readVisualViewportInsets & attachKeyboardScrollAnchor preserve scroll place across mobile keyboard transitions', async () => {
    const { registerHooks } = await import('node:module');
    const hook = registerHooks({
      resolve(specifier, context, nextResolve) {
        if (specifier.startsWith('../core/') && specifier.endsWith('.js') && context.parentURL?.includes('/clients/web/components/dist/')) {
          return nextResolve(specifier.replace('../core/', '../../core/dist/'), context);
        }
        return nextResolve(specifier, context);
      },
    });
    const g = globalThis as Record<string, unknown>;
    const prevRo = g['ResizeObserver'];
    try {
      const mod = await import('../components/dist/scroll_helpers.js') as typeof import('../components/scroll_helpers');
      const { KeyboardScrollAnchor, attachKeyboardScrollAnchor, readVisualViewportInsets, syncKeyboardScroll } = mod;

      type Sample = import('../components/scroll_helpers').KeyboardScrollSample;
      const base = (over: Partial<Sample> = {}): Sample => ({
        clientHeight: 700,
        clientWidth: 443,
        scrollHeight: 2000,
        scrollTop: 500,
        viewportWidth: 443,
        viewportHeight: 862,
        mobile: true,
        editableFocused: false,
        keyboardOpen: false,
        keyboardInset: 0,
        ...over,
      });

      // 1. Mid-history multi-step open -> suggestion bar -> multiline composer -> blur & multi-step dismiss.
      {
        const a = new KeyboardScrollAnchor();
        let top = 500;
        const apply = (over: Partial<Sample>): number | null => {
          const ch = over.clientHeight ?? 700;
          const sh = over.scrollHeight ?? 2000;
          top = Math.max(0, Math.min(Math.max(0, sh - ch), over.scrollTop ?? top));
          const next = a.step(base({ ...over, scrollTop: top }));
          if (next !== null) {
            top = next;
            a.commitApplied(top);
            assert.equal(a.onScroll(top), true, 'programmatic keyboard scroll must be consumed');
          }
          return next;
        };
        assert.equal(apply({ clientHeight: 700 }), null);
        for (const [ch, kb, ed] of [
          [660, 40, true],   // first animated frame (< 80px threshold, editable focused)
          [520, 180, true],  // mid-rise
          [400, 300, true],  // full keyboard
          [356, 344, true],  // predictive-text bar appears
          [316, 344, true],  // multiline composer grows 40px
          [356, 344, true],  // composer shrinks back 40px
          [480, 220, false], // blur + animated dismiss
          [640, 60, false],  // sub-threshold tail of dismiss
          [700, 0, false],   // fully dismissed
        ] as const) {
          apply({ clientHeight: ch, keyboardInset: kb, keyboardOpen: kb >= 80, editableFocused: ed });
          assert.equal(top + ch, 1200, `bottom-visible line must stay anchored at 1200 (ch=${ch}, top=${top})`);
        }
        assert.equal(top, 500);
        assert.equal(a.active, false);
      }

      // 2. Near-bottom mid-history recovers browser pre-clamped scrollTop on dismiss without pinning.
      {
        const a = new KeyboardScrollAnchor();
        assert.equal(a.step(base({ clientHeight: 700, scrollTop: 1200 })), null);
        const opened = a.step(base({ clientHeight: 400, scrollTop: 1200, viewportHeight: 562, editableFocused: true, keyboardOpen: true }));
        assert.equal(opened, 1500);
        a.commitApplied(1500);
        // Browser clamps scrollTop 1500 -> maxTop 1300 as clientHeight restores 400 -> 700.
        const closed = a.step(base({ clientHeight: 700, scrollTop: 1300, viewportHeight: 862 }));
        assert.equal(closed, 1200);
        a.commitApplied(1200);
        assert.equal(a.onScroll(1200), true);
      }

      // 3. Near-top (scrollTop < dh) and short content (scrollable only while keyboard is up) round-trip cleanly.
      {
        const a = new KeyboardScrollAnchor();
        assert.equal(a.step(base({ clientHeight: 700, scrollTop: 40 })), null);
        assert.equal(a.step(base({ clientHeight: 400, scrollTop: 40, editableFocused: true, keyboardOpen: true, keyboardInset: 300 })), 340);
        a.commitApplied(340);
        assert.equal(a.step(base({ clientHeight: 700, scrollTop: 340 })), 40);
        a.commitApplied(40);
        assert.equal(a.onScroll(40), true, 'returning near top must suppress load-more via consumed scroll');

        const short = new KeyboardScrollAnchor();
        assert.equal(short.step(base({ clientHeight: 700, scrollHeight: 550, scrollTop: 0 })), null);
        assert.equal(short.step(base({ clientHeight: 400, scrollHeight: 550, scrollTop: 0, editableFocused: true, keyboardOpen: true, keyboardInset: 300 })), 150);
        short.commitApplied(150);
        // Partial grow 400 -> 450 (maxTop=100, browser pre-clamps 150 -> 100) keeps remainder 150.
        assert.equal(short.step(base({ clientHeight: 450, scrollHeight: 550, scrollTop: 100, editableFocused: true, keyboardOpen: true, keyboardInset: 250 })), null);
        assert.equal(short.onScroll(100), true);
        // Full dismiss 450 -> 700 (maxTop=0) returns to 0 with zero leftover shrink/deficit.
        assert.equal(short.step(base({ clientHeight: 700, scrollHeight: 550, scrollTop: 0 })), null);
        assert.equal(short.active, false);
      }

      // 4. Bottom-pinned stays pinned; unpinning via manual scroll while open anchors the new reading place on dismiss.
      {
        const a = new KeyboardScrollAnchor();
        assert.equal(a.step(base({ clientHeight: 700, scrollTop: 1300, pinned: true })), null);
        assert.equal(a.step(base({ clientHeight: 400, scrollTop: 1300, pinned: true, editableFocused: true, keyboardOpen: true, keyboardInset: 300 })), null);
        a.noteScroll(1600, true);
        assert.equal(a.onScroll(1000), false, 'manual user scroll must not be consumed');
        assert.equal(a.step(base({ clientHeight: 700, scrollTop: 1000, pinned: false })), 700);
      }

      // 5. Mounted while keyboard is already open + suggestion-bar resize still restores full dismiss delta.
      {
        const a = new KeyboardScrollAnchor();
        assert.equal(a.step(base({ clientHeight: 400, scrollTop: 800, editableFocused: true, keyboardOpen: true, keyboardInset: 300 })), null);
        assert.equal(a.step(base({ clientHeight: 360, scrollTop: 800, editableFocused: true, keyboardOpen: true, keyboardInset: 340 })), 840);
        a.commitApplied(840);
        assert.equal(a.step(base({ clientHeight: 700, scrollTop: 840 })), 500);
      }

      // 6. Clamp remainder preserved across open -> dismiss, cleared if user manually scrolls while open.
      {
        const a = new KeyboardScrollAnchor();
        assert.equal(a.step(base({ clientHeight: 700, scrollTop: 200 })), null);
        const clamped = a.step(
          base({ clientHeight: 400, scrollTop: 200, editableFocused: true, keyboardOpen: true, keyboardInset: 300 }),
          () => 220,
        );
        assert.equal(clamped, 220);
        a.commitApplied(220);
        assert.equal(a.step(base({ clientHeight: 700, scrollTop: 220 })), 200);

        const b = new KeyboardScrollAnchor();
        assert.equal(b.step(base({ clientHeight: 700, scrollTop: 200 })), null);
        assert.equal(b.step(base({ clientHeight: 400, scrollTop: 200, editableFocused: true, keyboardOpen: true, keyboardInset: 300 }), () => 220), 220);
        b.commitApplied(220);
        assert.equal(b.onScroll(450), false);
        assert.equal(b.step(base({ clientHeight: 700, scrollTop: 450 })), 150);
      }

      // 7. Desktop resize, orientation change, hidden tab switch, address-bar micro-resize & active touch drag are ignored.
      {
        const desk = new KeyboardScrollAnchor();
        assert.equal(desk.step(base({ mobile: false, clientWidth: 1200, viewportWidth: 1440, viewportHeight: 900, clientHeight: 800, editableFocused: true })), null);
        assert.equal(desk.step(base({ mobile: false, clientWidth: 1200, viewportWidth: 1440, viewportHeight: 550, clientHeight: 450, editableFocused: true })), null);

        const mob = new KeyboardScrollAnchor();
        assert.equal(mob.step(base({ clientHeight: 700, viewportHeight: 862 })), null);
        // Address-bar micro-resize (56px, unfocused)
        assert.equal(mob.step(base({ clientHeight: 644, viewportHeight: 806 })), null);
        // Orientation change
        assert.equal(mob.step(base({ clientWidth: 862, viewportWidth: 862, clientHeight: 320, viewportHeight: 443, editableFocused: true })), null);
        // Hidden tab -> visible
        assert.equal(mob.step(base({ clientWidth: 862, viewportWidth: 862, clientHeight: 0, viewportHeight: 443 })), null);
        assert.equal(mob.step(base({ clientWidth: 862, viewportWidth: 862, clientHeight: 200, viewportHeight: 443, editableFocused: true })), null);
        // Active touch scrolling is never fought
        assert.equal(mob.step(base({ clientWidth: 862, viewportWidth: 862, clientHeight: 140, viewportHeight: 383, editableFocused: true, keyboardOpen: true, touchScrolling: true })), null);
      }

      // 8. readVisualViewportInsets deduplicates iOS visualViewport vs Android layout resize & ignores micro-resizes / pinch-zoom.
      {
        const mkEnv = (innerHeight: number, vv: { height: number; offsetTop: number; scale: number }, rootKb = '', activeTag = 'BODY', shellKb = false) => {
          const docEl = { nodeType: 1 };
          const doc = {
            documentElement: docEl,
            activeElement: { nodeType: 1, tagName: activeTag, getAttribute: () => null },
            querySelector: (sel: string) => (shellKb && sel === 'imp-shell[data-kb-open]' ? {} : null),
          } as unknown as Document;
          const win = {
            innerWidth: 443,
            innerHeight,
            visualViewport: vv,
            getComputedStyle: () => ({ getPropertyValue: (k: string) => (k === '--imp-inset-kb' ? rootKb : '') }),
            matchMedia: () => ({ matches: true }),
          } as unknown as Window;
          return { doc, win };
        };
        // iOS Safari visualViewport shrink + offsetTop
        const ios = mkEnv(862, { height: 520, offsetTop: 28, scale: 1 });
        assert.deepEqual(readVisualViewportInsets(ios.doc, ios.win), { top: 28, bottom: 314, height: 520, layoutHeight: 862, keyboardOpen: true });
        // Android Chrome layout + visualViewport both shrink (zero double-count)
        const andr = mkEnv(562, { height: 562, offsetTop: 0, scale: 1 }, '', 'TEXTAREA', true);
        assert.deepEqual(readVisualViewportInsets(andr.doc, andr.win), { top: 0, bottom: 0, height: 562, layoutHeight: 562, keyboardOpen: true });
        // Address-bar micro-resize ignored while unfocused, honored while editable focused or already open
        const micro = mkEnv(862, { height: 820, offsetTop: 0, scale: 1 });
        assert.deepEqual(readVisualViewportInsets(micro.doc, micro.win, false), { top: 0, bottom: 0, height: 862, layoutHeight: 862, keyboardOpen: false });
        assert.equal(readVisualViewportInsets(micro.doc, micro.win, true).bottom, 42);
        const microEd = mkEnv(862, { height: 820, offsetTop: 0, scale: 1 }, '', 'INPUT');
        assert.equal(readVisualViewportInsets(microEd.doc, microEd.win, false).bottom, 42);
        // Pinch-zoom ignored
        const zoom = mkEnv(862, { height: 431, offsetTop: 100, scale: 2 });
        assert.equal(readVisualViewportInsets(zoom.doc, zoom.win).bottom, 0);
        // iOS WKWebView native --imp-inset-kb (full keyboard height) + visualViewport.offsetTop pan:
        // deduplicate `top` against `extKb` so dialogs/shells are never crushed by double-counting.
        const wk390 = mkEnv(844, { height: 508, offsetTop: 200, scale: 1 }, '336px', 'TEXTAREA');
        assert.deepEqual(readVisualViewportInsets(wk390.doc, wk390.win), { top: 200, bottom: 136, height: 508, layoutHeight: 844, keyboardOpen: true });
        const wk375 = mkEnv(667, { height: 331, offsetTop: 200, scale: 1 }, '336px', 'TEXTAREA');
        assert.deepEqual(readVisualViewportInsets(wk375.doc, wk375.win), { top: 200, bottom: 136, height: 331, layoutHeight: 667, keyboardOpen: true });
        const wkNoPan = mkEnv(844, { height: 844, offsetTop: 0, scale: 1 }, '336px', 'TEXTAREA');
        assert.deepEqual(readVisualViewportInsets(wkNoPan.doc, wkNoPan.win), { top: 0, bottom: 336, height: 508, layoutHeight: 844, keyboardOpen: true });
        const wkLargerRaw = mkEnv(844, { height: 308, offsetTop: 200, scale: 1 }, '336px', 'TEXTAREA');
        assert.deepEqual(readVisualViewportInsets(wkLargerRaw.doc, wkLargerRaw.win), { top: 200, bottom: 336, height: 308, layoutHeight: 844, keyboardOpen: true });
        // setOverlayScrollLock restores document scroll if WKWebView drifted it while a modal was open.
        const scrolled: Array<[number, number]> = [];
        const lockWin = { scrollX: 0, scrollY: 12, scrollTo: (x: number, y: number) => { lockWin.scrollX = x; lockWin.scrollY = y; scrolled.push([x, y]); } };
        const lockDoc = { documentElement: { style: { overflow: '' } }, defaultView: lockWin } as unknown as Document;
        mod.setOverlayScrollLock(lockDoc, true);
        mod.setOverlayScrollLock(lockDoc, true);
        lockWin.scrollY = 180;
        mod.setOverlayScrollLock(lockDoc, false);
        assert.equal(lockDoc.documentElement.style.overflow, 'hidden');
        assert.deepEqual(scrolled, []);
        mod.setOverlayScrollLock(lockDoc, false);
        assert.equal(lockDoc.documentElement.style.overflow, '');
        assert.deepEqual(scrolled, [[0, 12]]);
      }

      // 9. attachKeyboardScrollAnchor: focused editable descendant stays below sticky header, pinned callback fires, 0 leaked listeners/ROs.
      {
        const mkTarget = () => {
          const map = new Map<string, Set<(ev: unknown) => void>>();
          return {
            addEventListener(type: string, fn: (ev: unknown) => void, opts?: { signal?: AbortSignal }) {
              let set = map.get(type);
              if (!set) { set = new Set(); map.set(type, set); }
              set.add(fn);
              opts?.signal?.addEventListener('abort', () => { set!.delete(fn); }, { once: true });
            },
            emit(type: string, ev: unknown = {}) {
              for (const fn of [...(map.get(type) ?? [])]) fn(ev);
            },
            count() {
              let n = 0;
              for (const s of map.values()) n += s.size;
              return n;
            },
          };
        };
        const ros: { cb: () => void; disconnected: boolean }[] = [];
        g['ResizeObserver'] = class {
          readonly rec: { cb: () => void; disconnected: boolean };
          constructor(cb: () => void) { this.rec = { cb, disconnected: false }; ros.push(this.rec); }
          observe(): void {}
          disconnect(): void { this.rec.disconnected = true; }
        };
        const vv = Object.assign(mkTarget(), { height: 862, offsetTop: 0, scale: 1 });
        const sticky = {
          nodeType: 1,
          contains: () => false,
          getBoundingClientRect: () => ({ top: 0, bottom: 48, height: 48 }),
        };
        let inputTop = 260;
        const input = {
          nodeType: 1,
          tagName: 'INPUT',
          parentElement: null as unknown,
          getAttribute: () => null,
          closest: () => null,
          getBoundingClientRect: () => ({ top: inputTop - el.scrollTop, bottom: inputTop + 40 - el.scrollTop, height: 40 }),
        };
        const doc = Object.assign(mkTarget(), {
          hidden: false,
          documentElement: { nodeType: 1, clientWidth: 443, clientHeight: 862 },
          activeElement: input as unknown,
          querySelector: () => null,
          defaultView: null as unknown,
        });
        const win = Object.assign(mkTarget(), {
          innerWidth: 443,
          innerHeight: 862,
          document: doc,
          visualViewport: vv,
          matchMedia: () => ({ matches: true }),
          getComputedStyle: (node: unknown) => ({
            position: node === sticky ? 'sticky' : 'static',
            getPropertyValue: () => '',
          }),
        });
        doc.defaultView = win;
        const el = Object.assign(mkTarget(), {
          ownerDocument: doc,
          clientHeight: 700,
          clientWidth: 443,
          scrollHeight: 2000,
          scrollTop: 200,
          children: [sticky, input],
          contains: (n: unknown) => n === input || n === sticky,
          closest: () => null,
          getBoundingClientRect: () => ({ top: 0, bottom: el.clientHeight, height: el.clientHeight }),
        });
        input.parentElement = el;

        const ac = new AbortController();
        let pinned = false;
        let pinnedResizes = 0;
        const handle = attachKeyboardScrollAnchor(el as unknown as HTMLElement, {
          signal: ac.signal,
          isPinned: () => pinned,
          onPinnedResize: () => {
            pinnedResizes++;
            el.scrollTop = Math.max(0, el.scrollHeight - el.clientHeight);
          },
        });
        assert.ok(vv.count() === 2 && ros.length === 1);
        assert.equal(el.count(), 1, 'only scroll listener belongs on el (zero touch* listeners)');

        // Active touch drag inside el suppresses keyboard compensation until touchend.
        doc.emit('touchstart', { touches: [{ clientY: 300 }], target: input });
        doc.emit('touchmove', { touches: [{ clientY: 260 }], target: input });
        vv.height = 800;
        el.clientHeight = 638;
        assert.equal(syncKeyboardScroll(el as unknown as HTMLElement), false);
        assert.equal(el.scrollTop, 200);
        doc.emit('touchend', { touches: [] });
        vv.height = 862;
        el.clientHeight = 700;
        handle.reset();
        syncKeyboardScroll(el as unknown as HTMLElement);

        // Shrink 700 -> 400 with focused input at doc-y 260..300: kept 8px below 48px sticky header (scrollTop=204).
        vv.height = 562;
        el.clientHeight = 400;
        assert.equal(syncKeyboardScroll(el as unknown as HTMLElement), true);
        assert.equal(el.scrollTop, 204);
        assert.equal(handle.consumeScroll(), true);

        // Dismiss 400 -> 700 restores exact pre-keyboard scrollTop=200 using preserved clamp remainder.
        doc.activeElement = null;
        vv.height = 862;
        el.clientHeight = 700;
        ros[0]!.cb();
        assert.equal(el.scrollTop, 200);

        // Pinned resize delegates to onPinnedResize and stays flush at bottom.
        pinned = true;
        inputTop = 1900;
        el.scrollTop = 1300;
        handle.noteScroll(1300, true);
        vv.height = 562;
        el.clientHeight = 400;
        vv.emit('resize');
        assert.equal(pinnedResizes, 1);
        assert.equal(el.scrollTop, 1600);

        // Teardown leaves 0 listeners and disconnects ResizeObserver.
        ac.abort();
        assert.equal(el.count(), 0);
        assert.equal(win.count(), 0);
        assert.equal(doc.count(), 0);
        assert.equal(vv.count(), 0);
        assert.equal(ros[0]!.disconnected, true);
        assert.equal(syncKeyboardScroll(el as unknown as HTMLElement), false);
      }
    } finally {
      hook.deregister();
      if (prevRo === undefined) delete g['ResizeObserver'];
      else g['ResizeObserver'] = prevRo;
    }
  });

  it('scopes ImpShell --_shell-main-reserve-bottom for docked vs overlaying bottombar (incl. fractional DPR & VK)', async () => {
    const { registerHooks } = await import('node:module');
    const { pathToFileURL } = await import('node:url');
    const hook = registerHooks({
      resolve(specifier, context, nextResolve) {
        if (specifier.startsWith('../core/') && context.parentURL?.includes('/clients/web/components/')) {
          return nextResolve(pathToFileURL(join(UI_DIR, 'core', 'dist', `${specifier.slice(8).replace(/\.js$/, '')}.js`)).href, context);
        }
        return nextResolve(specifier, context);
      },
    });
    const g = globalThis as Record<string, unknown>;
    const prevEl = g['Element'], prevHtml = g['HTMLElement'], prevCe = g['CustomEvent'];
    const rect = (top: number, bottom: number, width = 1440) => ({
      x: 0, y: top, left: 0, top, right: width, bottom, width, height: bottom - top, toJSON: () => ({}),
    });
    class FakeEl {
      nodeType = 1;
      isConnected = true;
      hidden = false;
      inert = false;
      parentElement: FakeEl | null = null;
      children: FakeEl[] = [];
      dataset: Record<string, string> = {};
      attrs = new Map<string, string>();
      vars = new Map<string, string>();
      events: string[] = [];
      ownerDocument: unknown = null;
      box = rect(0, 0, 0);
      style = {
        getPropertyValue: (k: string) => this.vars.get(k) ?? '',
        setProperty: (k: string, v: string) => { this.vars.set(k, v); },
      };
      getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
      setAttribute(k: string, v: string): void { this.attrs.set(k, v); }
      removeAttribute(k: string): void { this.attrs.delete(k); }
      hasAttribute(k: string): boolean { return this.attrs.has(k); }
      toggleAttribute(k: string, on?: boolean): boolean {
        const next = on ?? !this.attrs.has(k);
        if (next) this.attrs.set(k, ''); else this.attrs.delete(k);
        return next;
      }
      getBoundingClientRect() { return this.box; }
      dispatchEvent(ev: { type: string }): boolean { this.events.push(ev.type); return true; }
    }
    g['Element'] = FakeEl;
    g['HTMLElement'] = FakeEl;
    if (typeof g['CustomEvent'] !== 'function') {
      g['CustomEvent'] = class { type: string; init?: unknown; constructor(type: string, init?: unknown) { this.type = type; this.init = init; } };
    }
    try {
      const { ImpShell } = (await import(`${pathToFileURL(join(COMP_DIR, 'dist', 'shell.js')).href}?overlay-reserve-test=1`)) as {
        ImpShell: new () => FakeEl & { measure(): DOMRectReadOnly };
      };
      let extKb = '0px';
      const docEl = new FakeEl();
      const win: {
        innerWidth: number;
        innerHeight: number;
        visualViewport: { width: number; height: number; offsetTop: number; scale: number } | null;
        matchMedia: () => { matches: boolean };
        getComputedStyle: (el: FakeEl) => {
          direction: string;
          display: string;
          visibility: string;
          getPropertyValue: (k: string) => string;
        };
      } = {
        innerWidth: 1440,
        innerHeight: 900,
        visualViewport: null,
        matchMedia: () => ({ matches: false }),
        getComputedStyle: (el: FakeEl) => ({
          direction: 'ltr',
          display: el.hidden ? 'none' : 'block',
          visibility: 'visible',
          getPropertyValue: (k: string) => (el === docEl && k === '--imp-inset-kb' ? extKb : ''),
        }),
      };
      const doc = { defaultView: win, documentElement: docEl, activeElement: null };
      const shell = new ImpShell();
      const main = new FakeEl();
      const bot = new FakeEl();
      main.dataset['slot'] = 'main';
      bot.dataset['slot'] = 'bottombar';
      for (const el of [shell, main, bot]) el.ownerDocument = doc;
      main.parentElement = shell;
      bot.parentElement = shell;
      shell.children = [main, bot];
      shell.box = rect(0, 900);

      // 1. Docked bottombar (including fractional DPR 828.4 -> ceil 72px): main absorbs 0px overlap.
      main.box = rect(40, 828.4);
      bot.box = rect(828.4, 900);
      shell.measure();
      assert.equal(shell.vars.get('--imp-reserve-bottom'), '72px');
      assert.equal(shell.vars.get('--_shell-main-reserve-bottom'), '0px');
      assert.equal(shell.vars.get('--_shell-drawer-reserve-bottom'), '0px');

      // 2. Same-height transition to overlaying bottombar: main reserves 72px, drawer stays 0px, emits event.
      shell.events.length = 0;
      main.box = rect(40, 900);
      shell.measure();
      assert.equal(shell.vars.get('--imp-reserve-bottom'), '72px');
      assert.equal(shell.vars.get('--_shell-main-reserve-bottom'), '72px');
      assert.equal(shell.vars.get('--_shell-drawer-reserve-bottom'), '0px');
      assert.deepEqual(shell.events, ['imp-safe-rect-change']);

      // 3. Overlaying bottombar grows (multiline / active filters / attachments) + 280px VK open: no VK double-pad.
      extKb = '280px';
      main.box = rect(40, 620);
      bot.box = rect(500, 620);
      shell.measure();
      assert.equal(shell.vars.get('--imp-reserve-bottom'), '400px');
      assert.equal(shell.vars.get('--_shell-main-reserve-bottom'), '120px');
      assert.equal(shell.vars.get('--_shell-drawer-reserve-bottom'), '0px');

      // 4. Overlaying bottombar + bottom-anchored float: main reserves both, drawer reserves float delta only.
      extKb = '0px';
      const fl = new FakeEl();
      fl.dataset['slot'] = 'float';
      fl.dataset['anchor'] = 'bottom-center';
      fl.ownerDocument = doc;
      fl.parentElement = shell;
      fl.box = rect(796, 840, 200);
      shell.children = [main, bot, fl];
      main.box = rect(40, 900);
      bot.box = rect(840, 900);
      shell.measure();
      assert.equal(shell.vars.get('--imp-reserve-bottom'), '104px');
      assert.equal(shell.vars.get('--_shell-main-reserve-bottom'), '104px');
      assert.equal(shell.vars.get('--_shell-drawer-reserve-bottom'), '44px');

      // 5. iOS visualViewport.offsetTop pan: --_shell-main-reserve-top subtracts vvTop so edge-to-edge
      //    main (already shifted by padding-block-start: --_shell-vv-top) never double-counts vvTop.
      const top = new FakeEl();
      top.dataset['slot'] = 'topbar';
      top.ownerDocument = doc;
      top.parentElement = shell;
      shell.children = [top, main, bot];
      win.innerWidth = 390;
      win.innerHeight = 844;
      shell.box = rect(0, 844, 390);
      extKb = '336px';
      win.visualViewport = { width: 390, height: 508, offsetTop: 200, scale: 1 };
      top.box = rect(200, 303, 390);
      main.box = rect(200, 708, 390);
      bot.box = rect(652, 708, 390);
      shell.measure();
      assert.equal(shell.vars.get('--_shell-vv-top'), '200px');
      assert.equal(shell.vars.get('--imp-inset-kb'), '136px');
      assert.equal(shell.vars.get('--imp-reserve-top'), '303px');
      assert.equal(shell.vars.get('--_shell-main-reserve-top'), '103px');
      assert.equal(shell.vars.get('--_shell-main-reserve-bottom'), '56px');
      // Restore on dismiss: vvTop=0, --_shell-main-reserve-top matches --imp-reserve-top.
      extKb = '0px';
      win.visualViewport = { width: 390, height: 844, offsetTop: 0, scale: 1 };
      top.box = rect(0, 103, 390);
      main.box = rect(0, 844, 390);
      bot.box = rect(724, 844, 390);
      shell.measure();
      assert.equal(shell.vars.get('--_shell-vv-top'), '0px');
      assert.equal(shell.vars.get('--imp-inset-kb'), '0px');
      assert.equal(shell.vars.get('--imp-reserve-top'), '103px');
      assert.equal(shell.vars.get('--_shell-main-reserve-top'), '103px');
      assert.equal(shell.vars.get('--_shell-main-reserve-bottom'), '120px');
      assert.equal(shell.hasAttribute('data-kb-open'), false);
    } finally {
      hook.deregister();
      for (const [k, v] of [['Element', prevEl], ['HTMLElement', prevHtml], ['CustomEvent', prevCe]] as const) {
        if (v === undefined) delete g[k]; else g[k] = v;
      }
    }
  });

  it('task-6764: ImpScroll skips scrollHeight reads in unpinned/detached _onMutate, unpin, and drains MO in scrollToBottom', async () => {
    const { registerHooks } = await import('node:module');
    const { pathToFileURL } = await import('node:url');
    const hook = registerHooks({
      resolve(specifier, context, nextResolve) {
        if (specifier.startsWith('../core/') && context.parentURL?.includes('/clients/web/components/')) {
          return nextResolve(pathToFileURL(join(UI_DIR, 'core', 'dist', `${specifier.slice(8).replace(/\.js$/, '')}.js`)).href, context);
        }
        return nextResolve(specifier, context);
      },
    });
    const g = globalThis as Record<string, unknown>;
    const saved = new Map<string, unknown>();
    for (const k of ['Element', 'HTMLElement', 'CustomEvent', 'MutationObserver', 'ResizeObserver']) saved.set(k, g[k]);
    interface MoRec { type: string; target: FakeEl; addedNodes: FakeEl[]; }
    let moCb: ((ms: MoRec[]) => void) | null = null;
    let pendingMo: MoRec[] = [];
    let shReads = 0;
    let chReads = 0;
    class FakeEl {
      nodeType = 1; isConnected = true; hidden = false; className = ''; type = ''; textContent = '';
      scrollTop = 0; scrollLeft = 0; scrollWidth = 0; clientWidth = 400; offsetHeight = 32;
      _ch = 400; _sh = 2000;
      dataset: Record<string, string> = {}; style: Record<string, string> = {};
      attrs = new Map<string, string>(); children: FakeEl[] = [];
      parentElement: FakeEl | null = null; ownerDocument: unknown;
      constructor() { this.ownerDocument = doc; }
      get parentNode(): FakeEl | null { return this.parentElement; }
      get firstChild(): FakeEl | null { return this.children[0] ?? null; }
      get previousSibling(): FakeEl | null {
        const p = this.parentElement; if (!p) return null;
        const i = p.children.indexOf(this); return i > 0 ? p.children[i - 1]! : null;
      }
      get nextSibling(): FakeEl | null {
        const p = this.parentElement; if (!p) return null;
        const i = p.children.indexOf(this); return i >= 0 && i + 1 < p.children.length ? p.children[i + 1]! : null;
      }
      get scrollHeight(): number { shReads++; return this._sh; }
      get clientHeight(): number { chReads++; return this._ch; }
      getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
      setAttribute(k: string, v: string): void { this.attrs.set(k, String(v)); }
      removeAttribute(k: string): void { this.attrs.delete(k); }
      hasAttribute(k: string): boolean { return this.attrs.has(k); }
      toggleAttribute(k: string, on?: boolean): boolean { const n = on ?? !this.attrs.has(k); if (n) this.attrs.set(k, ''); else this.attrs.delete(k); return n; }
      appendChild(n: FakeEl): FakeEl { return this.insertBefore(n, null); }
      append(...ns: FakeEl[]): void { for (const n of ns) this.insertBefore(n, null); }
      insertBefore(n: FakeEl, ref: FakeEl | null): FakeEl {
        const idx = this.children.indexOf(n); if (idx >= 0) this.children.splice(idx, 1);
        n.parentElement = this;
        const ri = ref ? this.children.indexOf(ref) : -1;
        if (ri >= 0) this.children.splice(ri, 0, n); else this.children.push(n);
        return n;
      }
      contains(n: unknown): boolean { return n === this || this.children.some((c) => c.contains(n)); }
      closest(): null { return null; }
      querySelectorAll(): FakeEl[] { return []; }
      addEventListener(): void {}
      removeEventListener(): void {}
      dispatchEvent(): boolean { return true; }
      getAnimations(): unknown[] { return []; }
    }
    const doc = { createElement: () => new FakeEl(), defaultView: null, addEventListener: () => {}, removeEventListener: () => {} };
    g['Element'] = FakeEl;
    g['HTMLElement'] = FakeEl;
    g['CustomEvent'] = class { type: string; constructor(type: string) { this.type = type; } };
    g['MutationObserver'] = class {
      constructor(cb: (ms: MoRec[]) => void) { moCb = cb; }
      observe(): void {}
      disconnect(): void {}
      takeRecords(): MoRec[] { const out = pendingMo; pendingMo = []; return out; }
    };
    g['ResizeObserver'] = class { observe(): void {} disconnect(): void {} };
    try {
      const { ImpScroll } = (await import(`${pathToFileURL(join(COMP_DIR, 'dist', 'scroll.js')).href}?t6764=1`)) as {
        ImpScroll: new () => FakeEl & {
          connectedCallback(): void; disconnectedCallback(): void;
          attributeChangedCallback(n: string, o: string | null, v: string | null): void;
          scrollToBottom(): void;
        };
      };
      const sc = new ImpScroll();
      sc.setAttribute('pin', 'bottom');
      sc.setAttribute('load-dir', 'start');
      sc.setAttribute('has-more', '');
      const log = new FakeEl();
      sc.appendChild(log);
      sc.connectedCallback();
      assert.ok(moCb, 'ImpScroll registers MutationObserver');

      // 1. Detached-node mutation while pinned reads 0 scrollHeight/clientHeight.
      const detached = new FakeEl();
      shReads = 0; chReads = 0;
      moCb([{ type: 'childList', target: detached, addedNodes: [new FakeEl()] }]);
      assert.equal(shReads, 0);
      assert.equal(chReads, 0);

      // 2. Unpinning (bottom -> none) with unchanged visible load-more chrome reads 0 geometry.
      sc.scrollTop = 800;
      sc.setAttribute('pin', 'none');
      shReads = 0; chReads = 0;
      sc.attributeChangedCallback('pin', 'bottom', 'none');
      assert.equal(shReads, 0);
      assert.equal(chReads, 0);

      // 3. Subtree mutation while unpinned with visible load-more chrome reads 0 geometry.
      shReads = 0; chReads = 0;
      moCb([{ type: 'childList', target: log, addedNodes: [new FakeEl()] }]);
      assert.equal(shReads, 0);
      assert.equal(chReads, 0);

      // 4. Direct childList mutation while unpinned still keeps load-more first with 0 geometry reads.
      const extra = new FakeEl();
      sc.insertBefore(extra, sc.firstChild);
      shReads = 0; chReads = 0;
      moCb([{ type: 'childList', target: sc, addedNodes: [extra] }]);
      assert.equal(sc.firstChild?.dataset['part'], 'load-more');
      assert.equal(shReads, 0);
      assert.equal(chReads, 0);

      // 5. scrollToBottom() drains pending MO records and restores chrome order on direct childList.
      sc.setAttribute('pin', 'bottom');
      sc.attributeChangedCallback('pin', 'none', 'bottom');
      const tail = new FakeEl();
      sc.appendChild(tail);
      pendingMo = [{ type: 'childList', target: sc, addedNodes: [tail] }];
      shReads = 0;
      sc.scrollToBottom();
      assert.equal(pendingMo.length, 0, 'pending MO records drained');
      assert.equal(sc.children[sc.children.length - 1]?.dataset['part'], 'jump-anchor');
      assert.equal(sc.scrollTop, 1600);
      assert.equal(shReads, 1, 'scrollToBottom reads scrollHeight once');
      sc.disconnectedCallback();
    } finally {
      hook.deregister();
      for (const [k, v] of saved) { if (v === undefined) delete g[k]; else g[k] = v; }
    }
  });

  it('hierarchical sticky sections: measures nested offsets, folds deep mobile stacks, anchors collapse & tears down cleanly', async () => {
    const { registerHooks } = await import('node:module');
    const hook = registerHooks({
      resolve(specifier, context, nextResolve) {
        if (specifier.startsWith('../core/') && specifier.endsWith('.js') && context.parentURL?.includes('/clients/web/components/dist/')) {
          return nextResolve(specifier.replace('../core/', '../../core/dist/'), context);
        }
        return nextResolve(specifier, context);
      },
    });
    const g = globalThis as Record<string, unknown>;
    const saved = new Map<string, unknown>();
    const setG = (k: string, v: unknown): void => { if (!saved.has(k)) saved.set(k, g[k]); g[k] = v; };
    let roActive = 0;
    let roObserved = 0;
    class FakeRo {
      private dead = false;
      private readonly els = new Set<unknown>();
      constructor(_cb: () => void) { roActive += 1; }
      observe(el: unknown): void { if (!this.dead && !this.els.has(el)) { this.els.add(el); roObserved += 1; } }
      unobserve(el: unknown): void { if (this.els.delete(el)) roObserved = Math.max(0, roObserved - 1); }
      disconnect(): void { if (!this.dead) { this.dead = true; roActive = Math.max(0, roActive - 1); roObserved = Math.max(0, roObserved - this.els.size); this.els.clear(); } }
    }
    class FakeEl {
      tagName: string;
      hidden = false;
      open = false;
      parentElement: FakeEl | null = null;
      children: FakeEl[] = [];
      dataset: Record<string, string> = {};
      attrs = new Map<string, string>();
      styleMap = new Map<string, string>();
      listeners = new Map<string, Array<() => void>>();
      textContent = '';
      clientHeight = 600;
      clientWidth = 443;
      clientTop = 0;
      scrollTop = 0;
      rect = { top: 0, bottom: 600, height: 600 };
      ownerDocument: { defaultView: { getComputedStyle: (el: FakeEl) => { getPropertyValue: (k: string) => string; insetBlockStart: string; top: string; overflowY: string }; innerWidth: number } };
      constructor(tag: string, win: FakeEl['ownerDocument']['defaultView']) {
        this.tagName = tag.toUpperCase();
        this.ownerDocument = { defaultView: win };
      }
      style = {
        getPropertyValue: (k: string) => this.styleMap.get(k) ?? '',
        setProperty: (k: string, v: string) => { this.styleMap.set(k, v); },
      };
      append(...kids: FakeEl[]): void { for (const k of kids) { k.parentElement = this; this.children.push(k); } }
      getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
      setAttribute(k: string, v: string): void { this.attrs.set(k, v); }
      hasAttribute(k: string): boolean { return this.attrs.has(k); }
      addEventListener(type: string, fn: () => void, opts?: { signal?: AbortSignal }): void {
        const arr = this.listeners.get(type) ?? [];
        arr.push(fn);
        this.listeners.set(type, arr);
        opts?.signal?.addEventListener('abort', () => {
          const cur = this.listeners.get(type);
          if (cur) this.listeners.set(type, cur.filter((x) => x !== fn));
        }, { once: true });
      }
      contains(other: FakeEl | null): boolean { for (let c = other; c; c = c.parentElement) if (c === this) return true; return false; }
      closest(sel: string): FakeEl | null {
        for (let c: FakeEl | null = this; c; c = c.parentElement) {
          if (sel.includes('[data-imp-sticky-section]') && c.hasAttribute('data-imp-sticky-section')) return c;
        }
        return null;
      }
      querySelector(): FakeEl | null { return null; }
      querySelectorAll(sel: string): FakeEl[] {
        const out: FakeEl[] = [];
        const walk = (n: FakeEl): void => {
          for (const ch of n.children) {
            if (sel.includes('[data-imp-sticky-section]') && ch.hasAttribute('data-imp-sticky-section')) out.push(ch);
            walk(ch);
          }
        };
        walk(this);
        return out;
      }
      getBoundingClientRect(): { top: number; bottom: number; height: number } { return this.rect; }
    }
    setG('HTMLElement', class {});
    setG('ResizeObserver', FakeRo);
    try {
      const { attachStickySections, anchorCollapsedStickyHeader } = await import('../components/dist/section.js');
      const win = {
        innerWidth: 443,
        getComputedStyle: (el: FakeEl) => ({
          getPropertyValue: (k: string) => el.styleMap.get(k) ?? '',
          insetBlockStart: el.styleMap.get('--_sticky-top') ?? '0px',
          top: '0px',
          overflowY: el.tagName === 'MAIN' ? 'auto' : 'visible',
        }),
      };
      const scroller = new FakeEl('main', win);
      scroller.styleMap.set('--imp-sticky-base', '16px');
      scroller.rect = { top: 0, bottom: 600, height: 600 };

      const mkSec = (label: string, h: number, top: number, bottom: number, expanded = true): { sec: FakeEl; head: FakeEl } => {
        const sec = new FakeEl('section', win);
        sec.setAttribute('data-imp-sticky-section', '1');
        sec.rect = { top, bottom, height: bottom - top };
        const head = new FakeEl('button', win);
        head.setAttribute('data-imp-sticky-head', '1');
        head.setAttribute('aria-expanded', expanded ? 'true' : 'false');
        head.textContent = label;
        head.rect = { top: Math.max(16, top), bottom: Math.max(16, top) + h, height: h };
        sec.append(head);
        return { sec, head };
      };

      const l1 = mkSec('Done', 36, -200, 900, true);
      const l2 = mkSec('Earlier this week', 30, -140, 800, true);
      const l3 = mkSec('Subgroup A', 28, -60, 500, true);
      const closed = mkSec('Collapsed Stage', 36, 920, 956, false);
      l2.sec.append(l3.sec);
      l1.sec.append(l2.sec);
      scroller.append(l1.sec, closed.sec);
      scroller.scrollTop = 260;

      // Mobile (443px <= 768): maxMobileLevels=2 -> L3 stacks at L2 offset (36px), carries trail, folds L2 when stuck.
      l1.head.rect = { top: 16, bottom: 52, height: 36 };
      l2.head.rect = { top: 52, bottom: 82, height: 30 };
      l3.head.rect = { top: 52, bottom: 80, height: 28 };
      const ac = new AbortController();
      const handle = attachStickySections(scroller as unknown as HTMLElement, { signal: ac.signal });
      handle.measure();

      assert.equal(l1.head.dataset['impStickyLevel'], '1');
      assert.equal(l1.head.dataset['impStickyStuck'], 'true');
      assert.equal(l1.head.styleMap.get('--_sticky-z'), 'calc(var(--imp-z-sticky) + 2)');
      assert.equal(l3.head.dataset['impStickyLevel'], '2');
      assert.equal(l3.head.dataset['impStickyTrail'], 'Earlier this week');
      assert.equal(l3.head.styleMap.get('--_sticky-top'), 'calc(var(--_sticky-base, var(--imp-sticky-base, 0px)) + 36px)');
      assert.equal(l3.head.styleMap.get('--_sticky-z'), 'calc(var(--imp-z-sticky) + 1)');
      assert.equal(l3.head.dataset['impStickyStuck'], 'true');
      assert.equal(l2.head.dataset['impStickyFolded'], 'true');
      assert.equal(l2.head.dataset['impStickyStuck'], 'false');
      assert.equal(closed.head.dataset['impStickyCollapsed'], 'true');
      assert.equal(closed.head.dataset['impStickyStuck'], 'false');
      assert.equal(scroller.styleMap.get('--_sticky-stack-h'), '66px');
      assert.equal(roActive, 1);
      assert.ok(roObserved >= 2);

      // Desktop (1440px > 768): maxDesktopLevels=3 -> L1, L2, L3 all stack cleanly without folding.
      scroller.clientWidth = 1440;
      l3.head.rect = { top: 82, bottom: 110, height: 28 };
      handle.measure();
      assert.equal(l3.head.dataset['impStickyLevel'], '3');
      assert.equal(l3.head.dataset['impStickyTrail'], undefined);
      assert.equal(l3.head.styleMap.get('--_sticky-top'), 'calc(var(--_sticky-base, var(--imp-sticky-base, 0px)) + 66px)');
      assert.equal(l1.head.styleMap.get('--_sticky-z'), 'calc(var(--imp-z-sticky) + 2)');
      assert.equal(l2.head.styleMap.get('--_sticky-z'), 'calc(var(--imp-z-sticky) + 1)');
      assert.equal(l3.head.styleMap.get('--_sticky-z'), 'var(--imp-z-sticky)');
      assert.equal(l2.head.dataset['impStickyFolded'], 'false');
      assert.equal(l2.head.dataset['impStickyStuck'], 'true');
      assert.equal(scroller.styleMap.get('--_sticky-stack-h'), '94px');

      // Deep-scroll collapse anchors scrollTop upward so the section header sits at its sticky inset.
      scroller.scrollTop = 260;
      l1.sec.rect = { top: -200, bottom: 900, height: 1100 };
      const anchored = handle.anchorCollapse(l1.head as unknown as HTMLElement);
      assert.equal(anchored, true);
      assert.equal(scroller.scrollTop, 44);
      // No-op when section top is already visible.
      l1.sec.rect = { top: 40, bottom: 200, height: 160 };
      assert.equal(anchorCollapsedStickyHeader(l1.head as unknown as HTMLElement, scroller as unknown as HTMLElement, 16), false);

      // setActive(false) and AbortSignal teardown disconnect RO and remove scroll listeners.
      handle.setActive(false);
      assert.equal(roActive, 0);
      handle.setActive(true);
      assert.equal(roActive, 1);
      ac.abort();
      assert.equal(roActive, 0);
      assert.equal(scroller.listeners.get('scroll')?.length ?? 0, 0);
    } finally {
      hook.deregister();
      for (const [k, v] of saved) { if (v === undefined) delete g[k]; else g[k] = v; }
    }
  });

  it('syncIosViewportFocusZoom appends maximum-scale=1 idempotently only on top-level iOS WebKit', async () => {
    const { registerHooks } = await import('node:module');
    const { pathToFileURL } = await import('node:url');
    const hook = registerHooks({
      resolve(specifier, context, nextResolve) {
        if (specifier.startsWith('../core/') && specifier.endsWith('.js') && context.parentURL?.includes('/clients/web/components/dist/')) {
          return nextResolve(specifier.replace('../core/', '../../core/dist/'), context);
        }
        return nextResolve(specifier, context);
      },
    });
    const g = globalThis as Record<string, unknown>;
    const hadHtml = 'HTMLElement' in g;
    if (!hadHtml) g['HTMLElement'] = class {};
    try {
      const mod = (await import(`${pathToFileURL(join(COMP_DIR, 'dist', 'shell.js')).href}?ios-vp-test=1`)) as {
        syncIosViewportFocusZoom?: (doc: Document, win?: Window | null) => boolean;
      };
      assert.equal(typeof mod.syncIosViewportFocusZoom, 'function', 'shell.js must export syncIosViewportFocusZoom');
      const sync = mod.syncIosViewportFocusZoom!;
      const makeDoc = (initial: string | null) => {
        let content = initial;
        const meta = initial === null ? null : {
          getAttribute: (k: string) => (k === 'content' ? content : null),
          setAttribute: (k: string, v: string) => { if (k === 'content') content = v; },
        };
        return {
          doc: {
            defaultView: null,
            querySelector: (sel: string) => (sel === 'meta[name="viewport"]' ? meta : null),
          } as unknown as Document,
          read: () => content,
        };
      };
      const makeWin = (ios: boolean, mode: 'top' | 'subframe' | 'cross-origin' = 'top') => {
        const w: Record<string, unknown> = {
          CSS: { supports: (p: string, v: string) => ios && p === '-webkit-touch-callout' && v === 'none' },
        };
        if (mode === 'top') w['top'] = w;
        else if (mode === 'subframe') w['top'] = {};
        else Object.defineProperty(w, 'top', { get() { throw new Error('SecurityError'); } });
        return w as unknown as Window;
      };

      // Top-level iOS WebKit: appends once, idempotent on repeat.
      const ios = makeDoc('width=device-width, initial-scale=1, viewport-fit=cover');
      assert.equal(sync(ios.doc, makeWin(true)), true);
      assert.equal(ios.read(), 'width=device-width, initial-scale=1, viewport-fit=cover, maximum-scale=1');
      assert.equal(sync(ios.doc, makeWin(true)), false);
      assert.equal(ios.read(), 'width=device-width, initial-scale=1, viewport-fit=cover, maximum-scale=1');

      // Trailing comma & empty content normalize cleanly; existing maximum-scale is preserved.
      const trailing = makeDoc('width=device-width, ');
      assert.equal(sync(trailing.doc, makeWin(true)), true);
      assert.equal(trailing.read(), 'width=device-width, maximum-scale=1');
      const empty = makeDoc('');
      assert.equal(sync(empty.doc, makeWin(true)), true);
      assert.equal(empty.read(), 'maximum-scale=1');
      const existing = makeDoc('width=device-width, MAXIMUM-SCALE = 2');
      assert.equal(sync(existing.doc, makeWin(true)), false);
      assert.equal(existing.read(), 'width=device-width, MAXIMUM-SCALE = 2');

      // Non-iOS (Android/desktop), missing meta, null window, subframes, and cross-origin frames stay untouched.
      const desktop = makeDoc('width=device-width, initial-scale=1, viewport-fit=cover');
      assert.equal(sync(desktop.doc, makeWin(false)), false);
      assert.equal(sync(desktop.doc, null), false);
      assert.equal(sync(desktop.doc, makeWin(true, 'subframe')), false);
      assert.equal(sync(desktop.doc, makeWin(true, 'cross-origin')), false);
      assert.equal(desktop.read(), 'width=device-width, initial-scale=1, viewport-fit=cover');
      assert.equal(sync(makeDoc(null).doc, makeWin(true)), false);

      // Static dist/shell.html stays uncapped for Android/desktop browsers.
      const shellHtml = readFileSync(join(UI_DIR, 'dist', 'shell.html'), 'utf8');
      assert.doesNotMatch(shellHtml, /maximum-scale\s*=|user-scalable\s*=\s*no/i);
    } finally {
      hook.deregister();
      if (!hadHtml) delete g['HTMLElement'];
    }
  });
});
