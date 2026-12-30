// M3-A deterministic Node unit + static boundary/budget/purity tests for element.ts, 6 forms/buttons components, gallery harness & fixtures.

import assert from 'node:assert/strict';
import { existsSync, readFileSync, readdirSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, join, resolve } from 'node:path';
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
  { IMP_BUTTON_TAG, ImpButton, defineButton },
  { IMP_CHECKBOX_TAG, ImpCheckbox, defineCheckbox },
  { ImpElement, attrToProp, defineComponent, emitEvent, propToAttr },
  { IMP_FIELD_TAG, ImpField, defineField },
  { IMP_FORM_TAG, ImpForm, defineForm },
  { IMP_INPUT_TAG, ImpInput, defineInput },
  { IMP_SWITCH_TAG, ImpSwitch, defineSwitch },
  { buttonFixture },
  { checkboxFixture },
  { fieldFixture },
  { SETTINGS_FIXTURE_SCHEMA, formFixture },
  { inputFixture },
  { switchFixture },
  { DEFAULT_GALLERY_ENV, GALLERY_STATES, applyGalleryEnv, applyStateToElement, mountGalleryHarness },
] = await Promise.all([
  import('../components/button.ts'),
  import('../components/checkbox.ts'),
  import('../components/element.ts'),
  import('../components/field.ts'),
  import('../components/form.ts'),
  import('../components/input.ts'),
  import('../components/switch.ts'),
  import('../gallery/fixtures/button.fixture.ts'),
  import('../gallery/fixtures/checkbox.fixture.ts'),
  import('../gallery/fixtures/field.fixture.ts'),
  import('../gallery/fixtures/form.fixture.ts'),
  import('../gallery/fixtures/input.fixture.ts'),
  import('../gallery/fixtures/switch.fixture.ts'),
  import('../gallery/harness.ts'),
]);
import type { ComponentFixture } from '../gallery/harness.ts';

const HERE = dirname(fileURLToPath(import.meta.url));
const UI_ROOT = resolve(HERE, '..');
const M3A_NAMES = ['button', 'input', 'checkbox', 'switch', 'field', 'form'] as const;
const ALL_TS_NAMES = ['element', ...M3A_NAMES] as const;

function collectThemeTokens(): Set<string> {
  const tokens = new Set<string>();
  const scan = (dir: string): void => {
    for (const ent of readdirSync(dir, { withFileTypes: true })) {
      const p = join(dir, ent.name);
      if (ent.isDirectory()) scan(p);
      else if (ent.name.endsWith('.css')) {
        for (const m of readFileSync(p, 'utf8').matchAll(/(--imp-[a-z0-9-]+)\s*:/g)) tokens.add(m[1]!);
      }
    }
  };
  scan(join(UI_ROOT, 'theme'));
  return tokens;
}

describe('M3-A static craft, purity, LOC, CSS token & manifest gates', () => {
  it('enforces LOC caps (element.ts <= 160, total <= 1350) and strict Light-DOM/TS purity', () => {
    let totalLoc = 0;
    for (const name of ALL_TS_NAMES) {
      const p = join(UI_ROOT, 'components', `${name}.ts`);
      const src = readFileSync(p, 'utf8');
      const loc = src.split('\n').length - (src.endsWith('\n') ? 1 : 0);
      if (name === 'element') assert.ok(loc <= 160, `element.ts LOC ${loc} > 160`);
      totalLoc += loc;
      assert.doesNotMatch(src, /\b(?:innerHTML|outerHTML|insertAdjacentHTML|attachShadow|shadowRoot)\b/, `${name}.ts DOM ban`);
      assert.doesNotMatch(src, /document\.write\b|\beval\s*\(/, `${name}.ts dynamic code ban`);
      assert.doesNotMatch(src, /:\s*any\b|\bas\s+any\b|@ts-ignore|@ts-expect-error/, `${name}.ts type-escape ban`);
      assert.doesNotMatch(src, /window\.__IMP_|(?:packages|plugins)\//, `${name}.ts boundary purity`);
      for (const im of src.matchAll(/from\s+['"]([^'"]+)['"]/g)) {
        const spec = im[1]!;
        assert.ok(spec.startsWith('../core/') || spec.startsWith('./'), `${name}.ts illegal import ${spec}`);
      }
    }
    assert.ok(totalLoc <= 1350, `total M3-A LOC ${totalLoc} > 1350`);

    // Gallery harness + fixtures purity too.
    const galleryFiles = [
      join(UI_ROOT, 'gallery', 'harness.ts'),
      ...M3A_NAMES.map((n) => join(UI_ROOT, 'gallery', 'fixtures', `${n}.fixture.ts`)),
    ];
    for (const p of galleryFiles) {
      const src = readFileSync(p, 'utf8');
      assert.doesNotMatch(src, /\b(?:innerHTML|outerHTML|insertAdjacentHTML|attachShadow)\b/, `${p} DOM ban`);
      assert.doesNotMatch(src, /:\s*any\b|\bas\s+any\b|@ts-ignore|@ts-expect-error/, `${p} type-escape ban`);
    }
  });

  it('enforces acyclic intra-component imports across element.ts + all 6 M3-A modules (plus leaf select.ts)', () => {
    const graph = new Map<string, string[]>();
    for (const name of [...ALL_TS_NAMES, 'select'] as const) {
      const src = readFileSync(join(UI_ROOT, 'components', `${name}.ts`), 'utf8');
      const deps: string[] = [];
      for (const m of src.matchAll(/from\s+['"]\.\/([a-z0-9_]+)['"]|import\s+['"]\.\/([a-z0-9_]+)['"]/g)) {
        deps.push((m[1] ?? m[2])!);
      }
      graph.set(name, deps);
    }
    const visiting = new Set<string>(), visited = new Set<string>();
    const dfs = (n: string): void => {
      assert.ok(!visiting.has(n), `import cycle involving ${n}`);
      if (visited.has(n)) return;
      visiting.add(n);
      for (const d of graph.get(n) ?? []) {
        assert.ok(graph.has(d), `${n}.ts imports disallowed sibling ./${d}`);
        dfs(d);
      }
      visiting.delete(n);
      visited.add(n);
    };
    for (const name of ALL_TS_NAMES) dfs(name);
  });

  it('enforces @layer components + @scope, 100% resolved --imp-* tokens, logical CSS, coarse & forced-colors', () => {
    const defined = collectThemeTokens();
    assert.ok(defined.size >= 44, `expected >= 44 --imp-* theme tokens, saw ${defined.size}`);
    for (const name of M3A_NAMES) {
      const css = readFileSync(join(UI_ROOT, 'components', `${name}.css`), 'utf8');
      const stripped = css.replace(/\/\*[\s\S]*?\*\//g, '');
      assert.match(stripped, /@layer\s+components\s*\{/, `${name}.css @layer components`);
      assert.match(stripped, new RegExp(`@scope\\s*\\(imp-${name}\\)`), `${name}.css @scope (imp-${name})`);
      assert.doesNotMatch(stripped, /#[0-9a-fA-F]{3,8}\b|\b(?:rgba?|hsla?)\s*\(/, `${name}.css raw color`);
      assert.doesNotMatch(stripped, /transition\s*:\s*all\b/, `${name}.css transition:all`);
      assert.doesNotMatch(
        stripped,
        /\b(?:margin|padding|border|inset)-(?:left|right|top|bottom)\b|\b(?:left|right|top|bottom)\s*:|text-align\s*:\s*(?:left|right)\b/,
        `${name}.css physical CSS property`,
      );
      for (const m of stripped.matchAll(/var\((--imp-[a-z0-9-]+)/g)) {
        assert.ok(defined.has(m[1]!), `${name}.css unresolved token ${m[1]}`);
      }
      if (name !== 'field' && name !== 'form') {
        assert.match(stripped, /@media\s*\(any-pointer:\s*coarse\)/, `${name}.css coarse pointer rule`);
      }
      if (name !== 'form') {
        assert.match(stripped, /@media\s*\(forced-colors:\s*active\)/, `${name}.css forced-colors rule`);
      }
    }
    const harnessCss = readFileSync(join(UI_ROOT, 'gallery', 'harness.css'), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
    assert.doesNotMatch(harnessCss, /#[0-9a-fA-F]{3,8}\b|\b(?:rgba?|hsla?)\s*\(/, 'harness.css raw color');
    for (const m of harnessCss.matchAll(/var\((--imp-[a-z0-9-]+)/g)) {
      assert.ok(defined.has(m[1]!), `harness.css unresolved token ${m[1]}`);
    }
  });

  it('packs all 13 M3-A assets within <= 10 KiB/component gz and excludes 100% of ui/gallery/**', () => {
    const manifestPath = join(UI_ROOT, 'dist', 'asset_manifest.json');
    assert.ok(existsSync(manifestPath), 'missing clients/web/dist/asset_manifest.json');
    const manifest = JSON.parse(readFileSync(manifestPath, 'utf8')) as {
      asset_manifest_hash: string;
      assets: Record<string, { bytes: number; sha256: string; content_type: string }>;
    };
    assert.match(manifest.asset_manifest_hash, /^[0-9a-f]{16}$/);
    assert.ok('ui/components/element.js' in manifest.assets, 'element.js must be packed');
    for (const name of M3A_NAMES) {
      assert.ok(`ui/components/${name}.js` in manifest.assets, `${name}.js must be packed`);
      assert.ok(`ui/components/${name}.css` in manifest.assets, `${name}.css must be packed`);
      const jsGz = gzipSync(readFileSync(join(UI_ROOT, 'components', 'dist', `${name}.js`)), { level: 9 }).byteLength;
      const cssGz = gzipSync(readFileSync(join(UI_ROOT, 'components', `${name}.css`)), { level: 9 }).byteLength;
      assert.ok(jsGz + cssGz <= 10 * 1024, `${name} raw gz ${jsGz + cssGz}B > 10 KiB`);
    }
    for (const name of ALL_TS_NAMES) {
      const distJs = readFileSync(join(UI_ROOT, 'components', 'dist', `${name}.js`), 'utf8');
      for (const m of distJs.matchAll(/(?:from|import)\s+['"]([^'"]+)['"]/g)) {
        assert.match(m[1]!, /^\.\.?\/[a-z0-9_/-]+\.js$/, `${name}.js browser ESM specifier must end in .js: ${m[1]}`);
      }
    }
    for (const key of Object.keys(manifest.assets)) {
      assert.ok(!key.includes('gallery') && !key.includes('fixture') && !key.includes('legacy_forms'), `forbidden prod asset ${key}`);
    }
  });

  it('styles disabled filled primary/danger <imp-button> via opaque muted --_btn-* tokens without breaking forced-colors or loading', () => {
    const css = readFileSync(join(UI_ROOT, 'components', 'button.css'), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
    const toneIdx = css.indexOf(":scope[variant='primary'][tone='info']");
    const dangerIdx = css.indexOf(":scope[variant='danger']");
    const disFilledRe = /:scope\[disabled\]:is\(\[variant='primary'\],\s*\[variant='danger'\]\)\s*\{([^}]*)\}/;
    const m = disFilledRe.exec(css);
    assert.ok(m, 'expected :scope[disabled]:is([variant=\'primary\'], [variant=\'danger\']) rule in button.css');
    assert.ok(m.index > toneIdx && m.index > dangerIdx, 'disabled primary/danger rule must follow primary[tone] and danger rules');
    const body = m[1]!;
    assert.match(body, /--_btn-bg:\s*var\(--imp-surface-3\)/);
    assert.match(body, /--_btn-fg:\s*var\(--imp-fg-(?:subtle|muted)\)/);
    assert.match(body, /--_btn-bd:\s*var\(--imp-border-subtle\)/);
    assert.match(body, /--_btn-shadow:\s*none/);
    assert.match(body, /opacity:\s*1\b/);
    assert.doesNotMatch(body, /!important/, 'zero !important in disabled primary/danger rule');
    assert.doesNotMatch(body, /\b(?:background-color|color|border-color)\s*:/, 'must override --_btn-* custom props so forced-colors and loading color:transparent keep winning');
    // Verify forced-colors disabled and loading color:transparent remain intact.
    assert.match(css, /@media\s*\(forced-colors:\s*active\)[\s\S]*?:scope\[disabled\]\s*\{[^}]*background-color:\s*ButtonFace[^}]*color:\s*GrayText[^}]*border-color:\s*GrayText/);
    assert.match(css, /:scope\[loading\]\[data-loading-shown\]\s*\{[^}]*color:\s*transparent/);
  });
});

describe('M3-A Node-safe element.ts, component definitions, gallery fixtures & legacy shim', () => {
  it('round-trips camelCase props <-> kebab-case attrs and dispatches typed CustomEvents', () => {
    assert.equal(propToAttr('iconOnly'), 'icon-only');
    assert.equal(propToAttr('validateOn'), 'validate-on');
    assert.equal(attrToProp('icon-only'), 'iconOnly');
    assert.equal(attrToProp('validate-on'), 'validateOn');

    const bus = new EventTarget();
    let received: { id: string } | null = null;
    bus.addEventListener('imp-action', (ev) => {
      const ce = ev as CustomEvent<{ id: string }>;
      assert.equal(ce.bubbles, true);
      assert.equal(ce.composed, true);
      received = ce.detail;
      ev.preventDefault();
    });
    const ev = emitEvent(bus, 'imp-action', { id: 'save' }, { cancelable: true });
    assert.deepEqual(received, { id: 'save' });
    assert.equal(ev.defaultPrevented, true);
  });

  it('wires canonical tags, observedAttributes, non-reflected secrets & idempotent define*()', () => {
    const entries = [
      [IMP_BUTTON_TAG, 'imp-button', ImpButton, defineButton],
      [IMP_INPUT_TAG, 'imp-input', ImpInput, defineInput],
      [IMP_CHECKBOX_TAG, 'imp-checkbox', ImpCheckbox, defineCheckbox],
      [IMP_SWITCH_TAG, 'imp-switch', ImpSwitch, defineSwitch],
      [IMP_FIELD_TAG, 'imp-field', ImpField, defineField],
      [IMP_FORM_TAG, 'imp-form', ImpForm, defineForm],
    ] as const;
    for (const [tag, expected, ctor, def] of entries) {
      assert.equal(tag, expected);
      assert.equal(def(), ctor);
      assert.equal(defineComponent(tag, ctor), ctor);
      assert.ok(ctor.prototype instanceof ImpElement, `${tag} extends ImpElement`);
      const obs = (ctor as unknown as { observedAttributes: readonly string[] }).observedAttributes;
      assert.ok(Array.isArray(obs) && obs.length > 0, `${tag} observedAttributes wired`);
      assert.ok(Object.keys(ctor.props ?? {}).length <= 11, `${tag} minimal prop surface`);
    }
    // Secrets/copy payloads never reflect back onto DOM attributes.
    assert.equal(ImpButton.props['copy']?.reflect, false);
    assert.equal(ImpInput.props['value']?.reflect, false);
    // Observed attributes merge declared props + forwarded native/ARIA attributes without duplicates.
    const inpObs = (ImpInput as unknown as { observedAttributes: readonly string[] }).observedAttributes;
    assert.equal(new Set(inpObs).size, inpObs.length);
    for (const attr of ['type', 'value', 'clearable', 'invalid', 'disabled', 'readonly', 'minlength', 'pattern', 'aria-label']) {
      assert.ok(inpObs.includes(attr), `ImpInput observes ${attr}`);
    }
  });

  it('exposes conforming dev-only gallery harness, all 6 M3-A fixtures, and pre-M6 legacy shim', () => {
    assert.equal(GALLERY_STATES.length, 9);
    assert.equal(DEFAULT_GALLERY_ENV.theme, 'default');
    assert.equal(typeof mountGalleryHarness, 'function');
    assert.equal(typeof applyGalleryEnv, 'function');
    assert.equal(typeof applyStateToElement, 'function');

    const fixtures: readonly ComponentFixture[] = [
      buttonFixture, inputFixture, checkboxFixture, switchFixture, fieldFixture, formFixture,
    ];
    assert.deepEqual(fixtures.map((f) => f.tag), [...M3A_NAMES].map((n) => `imp-${n}`));
    for (const fx of fixtures) {
      assert.equal(typeof fx.render, 'function');
      assert.deepEqual(fx.states, GALLERY_STATES);
    }
    assert.equal(buttonFixture.exemplar, 1);
    assert.equal(inputFixture.exemplar, 2);
    assert.deepEqual(SETTINGS_FIXTURE_SCHEMA.required, ['handle', 'email', 'concurrency', 'channel']);
  });
});
