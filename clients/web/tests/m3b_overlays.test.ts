/**
 * Deterministic unit, DAG-purity, CSS-cascade, `#10g` size-budget, asset-manifest,
 * and gallery-fixture verification suite for all 8 M3b `@imp/components` overlays:
 * `select`, `menu`, `popover`, `tooltip`, `dialog`, `sheet`, `drawer`, `toast`
 * (paired with live headless Chrome CDP suite `clients/web/tests/m3b_overlays_cdp.test.ts`).
 */

import assert from 'node:assert/strict';
import { existsSync, readFileSync, readdirSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { gzipSync } from 'node:zlib';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const UI_DIR = resolve(TEST_DIR, '..');
const COMP_DIR = resolve(UI_DIR, 'components');
const COMP_DIST = resolve(COMP_DIR, 'dist');
const CORE_DIST = resolve(UI_DIR, 'core', 'dist');
const FIXTURE_DIR = resolve(UI_DIR, 'gallery', 'fixtures');
const THEME_DIR = resolve(UI_DIR, 'theme');
const MANIFEST_PATH = resolve(UI_DIR, 'dist', 'asset_manifest.json');

const OVERLAYS = ['select', 'menu', 'popover', 'tooltip', 'dialog', 'sheet', 'drawer', 'toast'] as const;
const INTERACTIVE = ['select', 'menu', 'popover', 'dialog', 'sheet', 'drawer', 'toast'] as const;
const EXEMPLARS = new Set(['select', 'menu', 'popover', 'tooltip', 'dialog', 'sheet', 'toast']);
const MAX_TOTAL_LOC = 1750;
const MAX_GZIP_BYTES = 10 * 1024;

registerHooks({
  resolve(spec, ctx, next) {
    if (ctx.parentURL?.includes('/clients/web/components/dist/') && spec.startsWith('../core/') && spec.endsWith('.js')) {
      return next(pathToFileURL(resolve(CORE_DIST, spec.slice('../core/'.length))).href, ctx);
    }
    if (ctx.parentURL?.includes('/clients/web/components/dist/') && spec.startsWith('../sdk/') && spec.endsWith('.js')) {
      return next(pathToFileURL(resolve(UI_DIR, 'sdk', 'dist', spec.slice('../sdk/'.length))).href, ctx);
    }
    if (ctx.parentURL?.includes('/clients/web/gallery/fixtures/') && spec.startsWith('../../components/')) {
      const sub = spec.slice('../../components/'.length).replace(/(?:\.js)?$/, '.js');
      return next(pathToFileURL(resolve(COMP_DIST, sub)).href, ctx);
    }
    if (ctx.parentURL?.includes('/clients/web/gallery/fixtures/') && spec.startsWith('../../core/')) {
      const sub = spec.slice('../../core/'.length).replace(/(?:\.js)?$/, '.js');
      return next(pathToFileURL(resolve(CORE_DIST, sub)).href, ctx);
    }
    return next(spec, ctx);
  },
});

function minifyForBudget(js: string): string {
  return js
    .replace(/\/\*[\s\S]*?\*\//g, '')
    .replace(/^\s*\/\/.*$/gm, '')
    .replace(/\s+/g, ' ')
    .trim();
}

function collectDefinedThemeTokens(): Set<string> {
  const files = [
    ...readdirSync(THEME_DIR).filter((f) => f.endsWith('.css')).map((f) => resolve(THEME_DIR, f)),
    ...readdirSync(resolve(THEME_DIR, 'themes')).filter((f) => f.endsWith('.css')).map((f) => resolve(THEME_DIR, 'themes', f)),
  ];
  const defined = new Set<string>();
  for (const file of files) {
    for (const match of readFileSync(file, 'utf8').matchAll(/(--imp-[a-z0-9-]+)\s*:/g)) {
      if (match[1]) defined.add(match[1]);
    }
  }
  // Safe-area / virtual-keyboard / floating-geometry tokens populated by `@imp/core` (`floating.ts` / `layout.ts`).
  for (const runtimeToken of [
    '--imp-inset-top', '--imp-inset-right', '--imp-inset-bottom', '--imp-inset-left', '--imp-inset-kb',
    '--imp-transform-origin',
  ]) {
    defined.add(runtimeToken);
  }
  return defined;
}

describe('M3b structural, DAG, LOC, and forbidden-API invariants', () => {
  it('keeps all 8 overlay .ts modules <= 1,750 combined LOC and strictly pure', () => {
    assert.equal(existsSync(resolve(COMP_DIR, 'alert-dialog.ts')), false, 'alert-dialog.ts stays out of M3b');
    assert.equal(existsSync(resolve(COMP_DIR, 'alert-dialog.css')), false, 'alert-dialog.css stays out of M3b');
    let totalLoc = 0;
    for (const name of OVERLAYS) {
      const src = readFileSync(resolve(COMP_DIR, `${name}.ts`), 'utf8');
      totalLoc += src.replace(/\n$/, '').split('\n').length;

      // DAG: may import only `../core/*` and the pure leaf `./scroll_helpers` (zero sibling component imports).
      const imports = [...src.matchAll(/^\s*import\s+(?:type\s+)?(?:[\s\S]*?\s+from\s+)?['"]([^'"]+)['"]/gm)].map((m) => m[1] ?? '');
      assert.ok(imports.length > 0, `${name}.ts imports headless @imp/core primitives`);
      for (const spec of imports) {
        assert.match(spec, /^(?:\.\.\/core\/[a-z0-9_-]+|\.\/scroll_helpers)(?:\.js)?$/, `${name}.ts forbidden import: ${spec}`);
      }

      // Zero Shadow DOM, raw HTML injection, eval, `any`, `@ts-*`, `--sd-*`, legacy globals, network I/O, or domain terms.
      for (const [label, pattern] of [
        ['attachShadow', /\battachShadow\b/],
        ['innerHTML/outerHTML/insertAdjacentHTML', /\b(?:innerHTML|outerHTML|insertAdjacentHTML)\b/],
        ['eval/new Function', /\beval\s*\(|\bnew\s+Function\b/],
        ['any escape', /(?::\s*any\b|\bas\s+any\b|<any>)/],
        ['@ts- suppression', /@ts-(?:ignore|expect-error|nocheck)/],
        ['--sd- legacy token', /--sd-/],
        ['legacy IMP_/TMUX_ global', /\b(?:__IMP_|IMP_[A-Z]|TMUX_)/],
        ['network/storage I/O', /\b(?:fetch|XMLHttpRequest|WebSocket|EventSource|localStorage|sessionStorage|indexedDB)\b/],
        ['domain vocabulary', /\b(?:impromptu|swarm|thread_id|task_id|agent_id|session_id|tmux|kanban|plugin)\b/i],
      ] as const) {
        assert.doesNotMatch(src, pattern, `${name}.ts contains forbidden ${label}`);
      }

      // Explicit lifecycle + moveBefore() safety + AbortController teardown + SSR-safe define guard.
      assert.match(src, /\bconnectedCallback\s*\(/, `${name}.ts defines connectedCallback`);
      assert.match(src, /\bconnectedMoveCallback\s*\(/, `${name}.ts defines connectedMoveCallback`);
      assert.match(src, /\bdisconnectedCallback\s*\(/, `${name}.ts defines disconnectedCallback`);
      assert.match(src, /\bnew\s+AbortController\s*\(/, `${name}.ts scopes listeners via AbortController`);
      assert.match(
        src,
        new RegExp(`typeof customElements !== 'undefined' && !customElements\\.get\\('imp-${name}'\\)`),
        `${name}.ts guards customElements.define('imp-${name}')`,
      );
    }
    assert.ok(totalLoc <= MAX_TOTAL_LOC, `combined overlay LOC ${totalLoc} exceeds ${MAX_TOTAL_LOC}`);

    for (const name of INTERACTIVE) {
      const src = readFileSync(resolve(COMP_DIR, `${name}.ts`), 'utf8');
      assert.match(src, /\battachDrivable\s*\(/, `${name}.ts wires attachDrivable()`);
    }
    for (const name of ['menu', 'popover', 'tooltip'] as const) {
      const src = readFileSync(resolve(COMP_DIR, `${name}.ts`), 'utf8');
      assert.match(src, /\bsetAnchorOwner\s*\(/, `${name}.ts uses shared setAnchorOwner()`);
      assert.doesNotMatch(src, /\buid\([^)]*['"]anc['"]\)/, `${name}.ts must not mint colliding imp-anc-* IDs`);
    }
  });

  it('keeps all 8 overlay .css sheets in @layer components with @scope, logical properties, and 100% resolved tokens', () => {
    const definedTokens = collectDefinedThemeTokens();
    for (const name of OVERLAYS) {
      const css = readFileSync(resolve(COMP_DIR, `${name}.css`), 'utf8');
      const stripped = css.replace(/\/\*[\s\S]*?\*\//g, '');

      assert.match(stripped, /^\s*@layer\s+components\s*\{/, `${name}.css wraps rules in @layer components`);
      assert.match(stripped, new RegExp(`@scope\\s*\\(\\s*imp-${name}\\s*\\)`), `${name}.css uses @scope (imp-${name})`);
      assert.match(stripped, /prefers-reduced-motion\s*:\s*reduce/, `${name}.css handles prefers-reduced-motion: reduce`);
      assert.match(stripped, /forced-colors\s*:\s*active/, `${name}.css handles forced-colors: active`);
      if (name !== 'tooltip' && name !== 'popover') {
        assert.match(stripped, /--imp-touch-min/, `${name}.css enforces >= 44px coarse hit target via --imp-touch-min`);
      }

      // Zero raw color literals, zero `--sd-*`, zero `transition: all`, zero magic z-index, zero physical layout props.
      assert.doesNotMatch(stripped, /#[0-9a-fA-F]{3,8}\b/, `${name}.css has raw hex color`);
      assert.doesNotMatch(stripped, /\b(?:rgb|rgba|hsl|hsla|oklch|oklab|hwb|lab|lch)\s*\(/i, `${name}.css has raw color fn`);
      assert.doesNotMatch(stripped, /--sd-/, `${name}.css uses legacy --sd- var`);
      assert.doesNotMatch(stripped, /transition\s*:\s*all\b/, `${name}.css uses transition: all`);
      assert.doesNotMatch(stripped, /\bz-index\s*:\s*\d{2,}/, `${name}.css uses magic z-index`);
      assert.doesNotMatch(
        stripped,
        /(?:^|[;{\s])(?:margin|padding|border)-(?:left|right|top|bottom)\s*:/m,
        `${name}.css uses physical box property`,
      );
      assert.doesNotMatch(
        stripped,
        /(?:^|[;{\s])text-align\s*:\s*(?:left|right)\b/m,
        `${name}.css uses physical text-align`,
      );

      // Every referenced `var(--imp-*)` token exists in `ui/theme/` (or the runtime inset/origin contract).
      for (const match of stripped.matchAll(/var\(\s*(--imp-[a-z0-9-]+)/g)) {
        const token = match[1] ?? '';
        assert.ok(definedTokens.has(token), `${name}.css references undefined token ${token}`);
      }
    }
  });

  it('meets #10g <= 10 KiB minified+gzipped per overlay and packs all 16 assets in asset_manifest.json (0 gallery leak)', () => {
    const manifest = JSON.parse(readFileSync(MANIFEST_PATH, 'utf8')) as {
      assets: Record<string, { sha16: string; bytes: number; mime: string }>;
    };
    for (const key of Object.keys(manifest.assets)) {
      assert.equal(key.startsWith('ui/gallery/'), false, `dev-only gallery asset leaked into manifest: ${key}`);
    }
    for (const name of OVERLAYS) {
      const distJs = readFileSync(resolve(COMP_DIST, `${name}.js`), 'utf8');
      const gzBytes = gzipSync(Buffer.from(minifyForBudget(distJs), 'utf8'), { level: 9 }).byteLength;
      assert.ok(gzBytes <= MAX_GZIP_BYTES, `${name}.js minified+gz ${gzBytes}B exceeds ${MAX_GZIP_BYTES}B (#10g)`);

      const jsEntry = manifest.assets[`ui/components/${name}.js`];
      const cssEntry = manifest.assets[`ui/components/${name}.css`];
      assert.ok(jsEntry && jsEntry.bytes > 0 && jsEntry.sha16.length === 16, `manifest packs ui/components/${name}.js`);
      assert.ok(cssEntry && cssEntry.bytes > 0 && cssEntry.sha16.length === 16, `manifest packs ui/components/${name}.css`);
    }
  });
});

describe('M3b SSR-safe module evaluation, pure contracts, and gallery fixtures', () => {
  it('imports all 8 compiled overlay modules in bare Node without DOM/window side effects and verifies pure helpers', async () => {
    // Provide inert HTMLElement superclass solely so ES `class extends HTMLElement` evaluates in Node;
    // keep `window`, `document`, and `customElements` undefined to prove zero module-scope DOM access.
    const g = globalThis as Record<string, unknown>;
    const hadHtml = 'HTMLElement' in g;
    if (!hadHtml) g['HTMLElement'] = class {};
    try {
      assert.equal(typeof g['document'], 'undefined');
      assert.equal(typeof g['customElements'], 'undefined');

      const [selectMod, menuMod, popoverMod, tooltipMod, dialogMod, sheetMod, drawerMod, toastMod] = await Promise.all([
        import('../components/dist/select.js'),
        import('../components/dist/menu.js'),
        import('../components/dist/popover.js'),
        import('../components/dist/tooltip.js'),
        import('../components/dist/dialog.js'),
        import('../components/dist/sheet.js'),
        import('../components/dist/drawer.js'),
        import('../components/dist/toast.js'),
      ]);

      assert.equal(typeof selectMod.ImpSelect, 'function');
      assert.equal(typeof selectMod.defineSelect, 'function');
      assert.equal(typeof menuMod.ImpMenu, 'function');
      assert.equal(typeof popoverMod.ImpPopover, 'function');
      assert.equal(popoverMod.WHICH_KEY_DELAY_MS, 220);
      assert.equal(typeof tooltipMod.ImpTooltip, 'function');
      assert.equal(tooltipMod.TOOLTIP_COLD_DELAY_MS, 400);
      assert.equal(typeof tooltipMod.resetTooltipHandoff, 'function');
      assert.equal(typeof dialogMod.ImpDialog, 'function');
      assert.equal(typeof sheetMod.ImpSheet, 'function');
      assert.equal(typeof drawerMod.ImpDrawer, 'function');
      assert.equal(typeof toastMod.ImpToast, 'function');
      assert.equal(typeof toastMod.toast, 'function');
      assert.equal(toastMod.showToast, toastMod.toast);
      assert.equal(typeof toastMod.clearToasts, 'function');
      assert.equal(toastMod.DEFAULT_TOAST_DURATION_MS, 6000);
      assert.equal(toastMod.MAX_VISIBLE_TOASTS, 3);

      // Edge Case #4 — `clampToastDuration` handles NaN, -Infinity, +Infinity, <=0, tiny, huge, and string inputs.
      const { clampToastDuration, DEFAULT_TOAST_DURATION_MS, MIN_TOAST_DURATION_MS, MAX_TOAST_DURATION_MS } = toastMod;
      assert.equal(clampToastDuration(Number.NaN), DEFAULT_TOAST_DURATION_MS);
      assert.equal(clampToastDuration(Number.NEGATIVE_INFINITY), DEFAULT_TOAST_DURATION_MS);
      assert.equal(clampToastDuration(-1), DEFAULT_TOAST_DURATION_MS);
      assert.equal(clampToastDuration(-5000), DEFAULT_TOAST_DURATION_MS);
      assert.equal(clampToastDuration(undefined), DEFAULT_TOAST_DURATION_MS);
      assert.equal(clampToastDuration(null), DEFAULT_TOAST_DURATION_MS);
      assert.equal(clampToastDuration(''), DEFAULT_TOAST_DURATION_MS);
      assert.equal(clampToastDuration('not-a-number'), DEFAULT_TOAST_DURATION_MS);
      assert.equal(clampToastDuration(0), 0, '0 = sticky persistent toast');
      assert.equal(clampToastDuration('0'), 0, '"0" = sticky persistent toast');
      assert.equal(clampToastDuration(Number.POSITIVE_INFINITY), 0, '+Infinity = sticky persistent toast');
      assert.equal(clampToastDuration(1), MIN_TOAST_DURATION_MS, 'tiny positive clamped to minimum visible floor');
      assert.equal(clampToastDuration(25), MIN_TOAST_DURATION_MS);
      assert.equal(clampToastDuration(1250.4), 1250);
      assert.equal(clampToastDuration('2400'), 2400);
      assert.equal(clampToastDuration(999_999), MAX_TOAST_DURATION_MS, 'runaway duration clamped to safe ceiling');

      // All 8 dev-only gallery fixtures export canonical metadata + mount() factory and respect cohort tagging.
      for (const name of OVERLAYS) {
        const fixPath = resolve(FIXTURE_DIR, `${name}.fixture.ts`);
        const fixSrc = readFileSync(fixPath, 'utf8');
        assert.doesNotMatch(fixSrc, /\b(?:innerHTML|attachShadow|eval)\b|(?::\s*any\b|\bas\s+any\b)/);
        const mod = (await import(pathToFileURL(fixPath).href)) as Record<string, unknown>;
        const fixture = (mod['default'] ?? mod[`${name}Fixture`]) as {
          tag: string;
          cohort: string;
          states: readonly string[];
          render: (host: HTMLElement) => unknown;
        };
        assert.equal(fixture.tag, `imp-${name}`);
        assert.equal(fixture.cohort, EXEMPLARS.has(name) ? 'E' : 'V0');
        assert.ok(Array.isArray(fixture.states) && fixture.states.length >= 3, `${name}.fixture.ts covers rich states`);
        assert.equal(typeof fixture.render, 'function');
      }
    } finally {
      if (!hadHtml) delete g['HTMLElement'];
    }
  });

  it('keeps <imp-select> free of native <select> fallback and clamps popups within mobile safeWorkRect', async () => {
    const selTs = readFileSync(resolve(COMP_DIR, 'select.ts'), 'utf8');
    const selCss = readFileSync(resolve(COMP_DIR, 'select.css'), 'utf8');
    assert.doesNotMatch(selTs, /\bcreateElement\s*\(\s*['"`](?:select|option|optgroup)['"`]/i);
    assert.match(selTs, /popover['"],\s*['"]manual['"]/);
    assert.match(selCss, /:where\(:scope\[size='sm'\]\)\s*\.imp-select-trigger/);
    assert.match(selCss, /overscroll-behavior:\s*contain/);
    assert.match(selCss, /inline-size:\s*max-content/);
    assert.match(selCss, /var\(--imp-surface-overlay\)/);
    assert.match(selCss, /var\(--imp-state-selected\)/);
    assert.match(selCss, /var\(--imp-state-hover\)/);

    // Zero raw native <select> creation across ui/components/ and plugins/*/ui/.
    const rawSelectRe = /\bcreateElement\s*\(\s*['"`](?:select|option|optgroup)['"`]|\bnew\s+Option\s*\(/i;
    const scanTs = (dir: string): string[] => {
      const out: string[] = [];
      for (const ent of readdirSync(dir, { withFileTypes: true })) {
        if (ent.name === 'dist' || ent.name === 'tests') continue;
        const p = resolve(dir, ent.name);
        if (ent.isDirectory()) out.push(...scanTs(p));
        else if (ent.name.endsWith('.ts')) out.push(p);
      }
      return out;
    };
    const pluginsDir = resolve(UI_DIR, '..', '..', 'packages');
    const agentUiDir = resolve(UI_DIR, '..', '..', 'agent', 'ui');
    const files = [
      ...scanTs(COMP_DIR),
      ...(existsSync(agentUiDir) ? scanTs(agentUiDir) : []),
      ...readdirSync(pluginsDir, { withFileTypes: true })
        .filter((e) => e.isDirectory() && existsSync(resolve(pluginsDir, e.name, 'ui')))
        .flatMap((e) => scanTs(resolve(pluginsDir, e.name, 'ui'))),
    ];
    for (const f of files) {
      assert.doesNotMatch(readFileSync(f, 'utf8'), rawSelectRe, `raw native <select> in ${f}`);
    }

    // Mobile 375x812 & 443x862 right/bottom-edge placement with safe-area insets flips and clamps cleanly.
    const { computeFloatingPosition } = await import('../core/dist/floating.js');
    for (const [vw, vh] of [[375, 812], [443, 862]] as const) {
      const safe = { x: 0, y: 48, left: 0, top: 48, right: vw, bottom: vh - 96, width: vw, height: vh - 144 };
      const anchor = { x: vw - 72, y: safe.bottom - 52, left: vw - 72, top: safe.bottom - 52, right: vw - 12, bottom: safe.bottom - 8, width: 60, height: 44 };
      const pos = computeFloatingPosition({
        anchorRect: anchor,
        floatingSize: { width: 520, height: 900 },
        safeRect: safe,
        placement: 'bottom-start',
        offset: 4,
        flip: true,
        shift: true,
      });
      assert.equal(pos.side, 'top', `${vw}x${vh} flips above bottom-edge anchor`);
      assert.ok(pos.x >= safe.left + 8, `${vw}x${vh} left clamped`);
      assert.ok(pos.x + pos.maxWidth <= safe.right - 8, `${vw}x${vh} right clamped`);
      assert.ok(pos.y >= safe.top + 8, `${vw}x${vh} top clamped`);
      assert.ok(pos.y + pos.maxHeight <= anchor.top - 4 + 0.5, `${vw}x${vh} height bounded above anchor`);
    }
  });

  it('task-6764: closed <imp-select> keeps 20x300 options O(controls) in pure Node with lazy popup & single-text sizer', async () => {
    const src = readFileSync(resolve(COMP_DIR, 'select.ts'), 'utf8');
    assert.doesNotMatch(src, /JSON\.stringify/, 'select.ts must compare options structurally without JSON.stringify');
    const g = globalThis as Record<string, unknown>;
    const saved = new Map<string, unknown>();
    for (const k of ['Element', 'HTMLElement', 'CustomEvent', 'MutationObserver']) saved.set(k, g[k]);
    let createdEls = 0;
    let activeListeners = 0;
    class FakeEl {
      tagName: string; id = ''; className = ''; type = ''; name = ''; value = ''; textContent = '';
      hidden = false; disabled = false; tabIndex = -1; isConnected = true;
      dataset: Record<string, string> = {}; style: Record<string, string> = {};
      attrs = new Map<string, string>(); children: FakeEl[] = []; parentElement: FakeEl | null = null;
      ownerDocument: unknown; classList = { add: (..._c: string[]) => {}, remove: (..._c: string[]) => {} };
      events: Array<{ type: string; detail?: unknown }> = [];
      private readonly _ls = new Map<string, Set<() => void>>();
      constructor(tag = 'IMP-SELECT') { this.tagName = tag.toUpperCase(); this.ownerDocument = doc; createdEls++; }
      get firstChild(): FakeEl | null { return this.children[0] ?? null; }
      getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
      setAttribute(k: string, v: string): void { this.attrs.set(k, String(v)); }
      removeAttribute(k: string): void { this.attrs.delete(k); }
      hasAttribute(k: string): boolean { return this.attrs.has(k); }
      toggleAttribute(k: string, on?: boolean): boolean { const n = on ?? !this.attrs.has(k); if (n) this.attrs.set(k, ''); else this.attrs.delete(k); return n; }
      append(...ns: FakeEl[]): void { for (const n of ns) { n.parentElement = this; this.children.push(n); } }
      replaceChildren(...ns: FakeEl[]): void { for (const c of this.children) c.parentElement = null; this.children = []; this.append(...ns); }
      closest(): null { return null; }
      contains(n: unknown): boolean { return n === this || this.children.some((c) => c.contains(n)); }
      querySelectorAll(sel: string): FakeEl[] {
        const out: FakeEl[] = [];
        const walk = (el: FakeEl): void => {
          for (const c of el.children) {
            if (sel === '[role="option"]' && c.attrs.get('role') === 'option') out.push(c);
            walk(c);
          }
        };
        walk(this);
        return out;
      }
      addEventListener(type: string, fn: () => void, opts?: { signal?: AbortSignal }): void {
        if (opts?.signal?.aborted) return;
        let s = this._ls.get(type); if (!s) this._ls.set(type, s = new Set());
        if (!s.has(fn)) { s.add(fn); activeListeners++; }
        opts?.signal?.addEventListener('abort', () => this.removeEventListener(type, fn), { once: true });
      }
      removeEventListener(type: string, fn: () => void): void { if (this._ls.get(type)?.delete(fn)) activeListeners--; }
      dispatchEvent(ev: { type: string; detail?: unknown }): boolean { this.events.push(ev); return true; }
      getAnimations(): unknown[] { return []; }
      focus(): void {}
    }
    const doc = {
      activeElement: null,
      createElement: (t: string) => new FakeEl(t),
      createElementNS: (_ns: string, t: string) => new FakeEl(t),
      addEventListener: () => {},
      removeEventListener: () => {},
    };
    g['Element'] = FakeEl;
    g['HTMLElement'] = FakeEl;
    g['CustomEvent'] = class { type: string; detail?: unknown; constructor(type: string, init?: { detail?: unknown }) { this.type = type; this.detail = init?.detail; } };
    g['MutationObserver'] = class { observe(): void {} disconnect(): void {} takeRecords(): unknown[] { return []; } };
    try {
      const { ImpSelect } = (await import(`${pathToFileURL(resolve(COMP_DIST, 'select.js')).href}?t6764=1`)) as {
        ImpSelect: new () => FakeEl & {
          options: unknown[]; value: string; name: string; placeholder: string;
          triggerElement: FakeEl; popupElement: FakeEl;
          connectedCallback(): void; disconnectedCallback(): void; selectValue(v: string): boolean;
        };
      };
      const mkOpts = () => [
        { label: 'G1', options: Array.from({ length: 150 }, (_, i) => ({ value: `a-${i}`, label: i === 0 ? '  Foo   bar\u00a0 ' : `Model ${i}`, disabled: i === 1 })) },
        { label: 'G2', options: Array.from({ length: 150 }, (_, i) => ({ value: `b-${i}`, label: i === 0 ? 'Foo bar\u00a0' : `Other ${i}` })) },
      ];
      const opts = mkOpts();
      const sels: Array<InstanceType<typeof ImpSelect>> = [];
      for (let i = 0; i < 20; i++) {
        const s = new ImpSelect();
        s.name = `m${i}`;
        s.placeholder = 'Pick';
        s.options = opts;
        s.value = 'a-0';
        s.connectedCallback();
        sels.push(s);
      }
      assert.ok(createdEls <= 260, `expected O(controls) created elements <= 260, got ${createdEls}`);
      assert.ok(activeListeners <= 400, `expected O(controls) active listeners <= 400, got ${activeListeners}`);
      const s0 = sels[0]!;
      assert.equal(s0.popupElement.children.length, 0, 'closed popup has 0 mounted option elements');
      const stack = s0.triggerElement.children[0]!;
      const [lbl, sizer] = [stack.children[0]!, stack.children[1]!];
      assert.equal(lbl.textContent, '  Foo   bar\u00a0 ');
      assert.equal(sizer.style['whiteSpace'], 'pre');
      assert.equal(sizer.children.length, 0, 'sizer creates 0 per-option <span> elements');
      const lines = sizer.textContent.split('\n');
      assert.equal(lines[0], 'Pick');
      assert.equal(lines[1], 'Foo bar\u00a0', 'collapses ASCII whitespace while preserving NBSP');
      assert.equal(lines.length, 300, 'deduplicates identical normalized labels (Pick + 299 unique)');

      // Closed selectValue & .options update preserve parity with 0 new DOM nodes and 0 JSON.stringify calls.
      const elsBefore = createdEls;
      assert.equal(s0.selectValue('a-1'), false, 'disabled option rejected while closed');
      assert.equal(s0.selectValue('b-5'), true);
      assert.equal(lbl.textContent, 'Other 5');
      assert.equal(s0.children[1]!.value, 'b-5', 'hidden form input stays synced');
      const origStr = JSON.stringify;
      let strCalls = 0;
      JSON.stringify = (...a: Parameters<typeof JSON.stringify>) => { strCalls++; return origStr(...a); };
      try {
        s0.options = mkOpts();
        const next = mkOpts();
        next[1]!.options[5] = { value: 'b-5', label: 'Other 5 v2' };
        s0.options = next;
      } finally {
        JSON.stringify = origStr;
      }
      assert.equal(strCalls, 0);
      assert.equal(lbl.textContent, 'Other 5 v2');
      assert.equal(createdEls, elsBefore, 'closed value/options updates allocate 0 DOM elements');
      for (const s of sels) s.disconnectedCallback();
      assert.equal(activeListeners, 0, 'all listeners aborted on disconnect');
    } finally {
      for (const [k, v] of saved) { if (v === undefined) delete g[k]; else g[k] = v; }
    }
  });

  it('task-fw-4f60ea782c3c85ed: <imp-menu> trigger="manual", toggle(anchor) retarget, modal Tab & upgraded <imp-button> imp-action binding', async () => {
    const g = globalThis as Record<string, unknown>;
    const saved = new Map<string, unknown>();
    const keys = ['Node', 'Element', 'HTMLElement', 'HTMLButtonElement', 'CustomEvent', 'customElements'] as const;
    for (const k of keys) saved.set(k, g[k]);

    type EvLike = {
      type: string; target?: unknown; bubbles?: boolean; detail?: unknown; key?: string;
      keyCode?: number; isComposing?: boolean; altKey?: boolean; ctrlKey?: boolean; metaKey?: boolean; shiftKey?: boolean;
      defaultPrevented: boolean; _stop: boolean; _stopImm: boolean;
      preventDefault(): void; stopPropagation(): void; stopImmediatePropagation(): void;
    };
    const mkEv = (type: string, init: Partial<EvLike> = {}): EvLike => {
      const ev: EvLike = {
        type, bubbles: true, detail: 1, defaultPrevented: false, _stop: false, _stopImm: false,
        ...init,
        preventDefault() { ev.defaultPrevented = true; },
        stopPropagation() { ev._stop = true; },
        stopImmediatePropagation() { ev._stop = true; ev._stopImm = true; },
      };
      return ev;
    };
    type Fn = (ev: EvLike) => void;
    const byId = new Map<string, FakeEl>();
    class FakeEl {
      readonly nodeType = 1;
      tagName: string; private _id = ''; className = ''; type = ''; textContent = '';
      hidden = false; disabled = false; inert = false; tabIndex = -1; isConnected = true;
      offsetWidth = 120; offsetHeight = 40;
      dataset: Record<string, string> = {};
      style: Record<string, unknown> = { setProperty() {}, removeProperty() {}, getPropertyValue: () => '', pointerEvents: '' };
      attrs = new Map<string, string>(); children: FakeEl[] = []; parentElement: FakeEl | null = null;
      ownerDocument: typeof doc;
      readonly ls = new Map<string, Set<Fn>>();
      constructor(tag = 'DIV') { this.tagName = tag.toUpperCase(); this.ownerDocument = doc; }
      get id(): string { return this._id; }
      set id(v: string) { if (this._id) byId.delete(this._id); this._id = v; if (v) byId.set(v, this); }
      getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
      setAttribute(k: string, v: string): void {
        const o = this.attrs.get(k) ?? null, nv = String(v);
        this.attrs.set(k, nv);
        if (k === 'id') this.id = nv;
        (this as unknown as { attributeChangedCallback?: (n: string, o: string | null, v: string | null) => void }).attributeChangedCallback?.(k, o, nv);
      }
      removeAttribute(k: string): void {
        const o = this.attrs.get(k) ?? null;
        this.attrs.delete(k);
        (this as unknown as { attributeChangedCallback?: (n: string, o: string | null, v: string | null) => void }).attributeChangedCallback?.(k, o, null);
      }
      hasAttribute(k: string): boolean { return this.attrs.has(k); }
      toggleAttribute(k: string, on?: boolean): boolean {
        const n = on ?? !this.attrs.has(k);
        if (n) this.setAttribute(k, ''); else this.removeAttribute(k);
        return n;
      }
      append(...ns: FakeEl[]): void { for (const n of ns) { n.parentElement = this; this.children.push(n); } }
      prepend(...ns: FakeEl[]): void { for (const n of ns) { n.parentElement = this; this.children.unshift(n); } }
      replaceChildren(...ns: FakeEl[]): void { for (const c of this.children) c.parentElement = null; this.children = []; this.append(...ns); }
      remove(): void {
        if (!this.parentElement) return;
        this.parentElement.children = this.parentElement.children.filter((c) => c !== this);
        this.parentElement = null;
      }
      contains(n: unknown): boolean { return n === this || this.children.some((c) => c.contains(n)); }
      matches(sel: string): boolean {
        if (sel === ':popover-open') return false;
        if (sel.includes('button:not([disabled])')) return (this.tagName === 'BUTTON' && !this.disabled) || this.tabIndex >= 0;
        return false;
      }
      closest(sel: string): FakeEl | null {
        if (sel === '[data-menu-btn]') {
          for (let c: FakeEl | null = this; c; c = c.parentElement) if (c.dataset['menuBtn']) return c;
        }
        return null;
      }
      querySelector(sel: string): FakeEl | null {
        if (sel.includes('menuitem')) return this.children.find((c) => c.attrs.get('role') === 'menuitem' && !c.disabled) ?? null;
        return null;
      }
      querySelectorAll(): FakeEl[] { return []; }
      getBoundingClientRect() { return { x: 10, y: 10, left: 10, top: 10, right: 54, bottom: 54, width: 44, height: 44 }; }
      getClientRects() { return this.hidden ? [] : [this.getBoundingClientRect()]; }
      getAnimations(): unknown[] { return []; }
      focus(): void { doc.activeElement = this; }
      blur(): void { if (doc.activeElement === this) doc.activeElement = doc.body; }
      addEventListener(type: string, fn: Fn, opts?: { signal?: AbortSignal } | boolean): void {
        const sig = typeof opts === 'object' ? opts?.signal : undefined;
        if (sig?.aborted) return;
        let s = this.ls.get(type); if (!s) this.ls.set(type, s = new Set());
        s.add(fn);
        sig?.addEventListener('abort', () => this.removeEventListener(type, fn), { once: true });
      }
      removeEventListener(type: string, fn: Fn): void {
        const s = this.ls.get(type);
        if (s) { s.delete(fn); if (!s.size) this.ls.delete(type); }
      }
      listenerCount(type?: string): number {
        if (type) return this.ls.get(type)?.size ?? 0;
        let n = 0; for (const s of this.ls.values()) n += s.size; return n;
      }
      dispatchEvent(ev: EvLike): boolean {
        if (!ev.target) ev.target = this;
        for (let cur: FakeEl | null = this; cur; cur = ev.bubbles && !ev._stop ? cur.parentElement : null) {
          const set = cur.ls.get(ev.type);
          if (!set) continue;
          for (const fn of [...set]) {
            if (!set.has(fn)) continue;
            fn(ev);
            if (ev._stopImm) break;
          }
        }
        return !ev.defaultPrevented;
      }
    }
    class FakeBtn extends FakeEl { constructor() { super('BUTTON'); this.tabIndex = 0; } }
    const doc = {
      activeElement: null as FakeEl | null,
      body: null as unknown as FakeEl,
      documentElement: null as unknown as FakeEl,
      defaultView: null,
      getElementById: (id: string) => byId.get(id) ?? null,
      createElement: (t: string) => (t.toLowerCase() === 'button' ? new FakeBtn() : new FakeEl(t)),
      querySelector: () => null,
      querySelectorAll: () => [],
      addEventListener: () => {},
      removeEventListener: () => {},
    };
    doc.documentElement = new FakeEl('HTML');
    doc.body = new FakeEl('BODY');
    doc.activeElement = doc.body;
    const registry = new Map<string, unknown>();
    g['Node'] = FakeEl;
    g['Element'] = FakeEl;
    g['HTMLElement'] = FakeEl;
    g['HTMLButtonElement'] = FakeBtn;
    g['CustomEvent'] = class {
      type: string; detail?: unknown; bubbles: boolean; defaultPrevented = false; _stop = false; _stopImm = false;
      constructor(type: string, init?: { detail?: unknown; bubbles?: boolean }) { this.type = type; this.detail = init?.detail; this.bubbles = Boolean(init?.bubbles); }
      preventDefault() { this.defaultPrevented = true; }
      stopPropagation() { this._stop = true; }
      stopImmediatePropagation() { this._stop = true; this._stopImm = true; }
    };
    g['customElements'] = { get: (n: string) => registry.get(n), define: (n: string, c: unknown) => { registry.set(n, c); } };

    try {
      type MenuInst = FakeEl & {
        open: boolean; trigger: 'click' | 'manual'; anchor: FakeEl | string | null; items: unknown[]; disabled: boolean;
        connectedCallback(): void; disconnectedCallback(): void;
        show(a?: FakeEl | null): void; hide(): void; toggle(a?: FakeEl | null): void;
      };
      type PopInst = FakeEl & {
        open: boolean; trigger: 'click' | 'hover' | 'manual'; anchor: FakeEl | string | null; disabled: boolean;
        connectedCallback(): void; disconnectedCallback(): void;
        show(a?: FakeEl | null): void; hide(): void; toggle(a?: FakeEl | null): void;
      };
      const { ImpMenu } = (await import(`${pathToFileURL(resolve(COMP_DIST, 'menu.js')).href}?tfw4f60=1`)) as {
        ImpMenu: (new () => MenuInst) & { observedAttributes: readonly string[] };
      };
      const { ImpPopover } = (await import(`${pathToFileURL(resolve(COMP_DIST, 'popover.js')).href}?tfw4f60=1`)) as {
        ImpPopover: new () => PopInst;
      };

      assert.ok(ImpMenu.observedAttributes.includes('trigger'), 'ImpMenu observes trigger');
      const list = new FakeEl('DIV');
      const btnA = new FakeEl('IMP-BUTTON'); btnA.tabIndex = 0; btnA.dataset['menuBtn'] = 'a';
      const iconA = new FakeEl('IMP-ICON'); btnA.append(iconA);
      const btnB = new FakeEl('IMP-BUTTON'); btnB.tabIndex = 0; btnB.dataset['menuBtn'] = 'b';
      list.append(btnA, btnB);
      doc.body.append(list);

      // (a) Shared trigger="manual" menu with delegated click handler & imp-close anchor clear: zero double-toggle.
      const menu = new ImpMenu(); menu.tagName = 'IMP-MENU';
      assert.equal(menu.trigger, 'click');
      menu.trigger = 'manual';
      assert.equal(menu.trigger, 'manual');
      menu.addEventListener('imp-close', () => { menu.anchor = null; });
      const openLog: boolean[] = [];
      menu.addEventListener('imp-open-change', (e) => openLog.push(Boolean((e.detail as { open?: boolean })?.open)));
      doc.body.append(menu);
      menu.connectedCallback();
      list.addEventListener('click', (ev) => {
        const b = (ev.target as FakeEl).closest('[data-menu-btn]');
        if (!b) return;
        if (menu.open && menu.anchor === b) { menu.hide(); return; }
        menu.items = [{ id: `act-${b.dataset['menuBtn']}`, label: `Act ${b.dataset['menuBtn']}` }];
        menu.show(b);
      });

      iconA.dispatchEvent(mkEv('click'));
      assert.equal(menu.open, true, '1st click opens manual menu');
      assert.equal(btnA.listenerCount(), 0, 'trigger="manual" attaches zero competing listeners on anchor');
      assert.equal(btnA.getAttribute('aria-haspopup'), 'menu');
      assert.equal(btnA.getAttribute('aria-controls'), menu.id);
      assert.equal(btnA.getAttribute('aria-expanded'), 'true');

      iconA.dispatchEvent(mkEv('click'));
      assert.equal(menu.open, false, '2nd click on inner icon closes manual menu without reopening');
      assert.equal(btnA.getAttribute('aria-expanded'), 'false');
      assert.equal(menu.anchor, null);
      assert.equal(doc.activeElement, btnA, 'focus restored to anchor');

      iconA.dispatchEvent(mkEv('click'));
      assert.equal(menu.open, true, '3rd click reopens manual menu');
      assert.equal(btnA.getAttribute('aria-expanded'), 'true');
      assert.deepEqual(openLog, [true, false, true]);

      // (b) toggle(btnB) retargets in one step, clears btnA aria-expanded, and restores focus to btnB on close.
      menu.items = [{ id: 'act-b', label: 'Act b' }];
      menu.toggle(btnB);
      assert.equal(menu.open, true);
      assert.equal(menu.anchor, btnB);
      assert.equal(btnA.getAttribute('aria-expanded'), 'false');
      assert.equal(btnB.getAttribute('aria-expanded'), 'true');
      assert.equal(doc.activeElement?.dataset['itemId'], 'act-b');
      menu.toggle(btnB);
      assert.equal(menu.open, false);
      assert.equal(btnB.getAttribute('aria-expanded'), 'false');
      assert.equal(doc.activeElement, btnB);

      // (c) Tab closes menu even when an enclosing modal focus trap already called preventDefault().
      menu.show(btnA);
      assert.equal(menu.open, true);
      menu.dispatchEvent(mkEv('keydown', { key: 'Tab', defaultPrevented: true }));
      assert.equal(menu.open, false, 'Tab closes menu inside modal focus trap');
      menu.disconnectedCallback();

      // (d) Declarative trigger="click" on native <button> toggles and dynamically detaches on trigger="manual".
      const natBtn = new FakeBtn(); natBtn.id = 'nat-trig'; doc.body.append(natBtn);
      const decl = new ImpMenu(); decl.tagName = 'IMP-MENU'; decl.anchor = natBtn;
      decl.items = [{ id: 'one', label: 'One' }];
      doc.body.append(decl); decl.connectedCallback();
      assert.ok(natBtn.listenerCount('click') > 0);
      natBtn.dispatchEvent(mkEv('click')); assert.equal(decl.open, true);
      natBtn.dispatchEvent(mkEv('click')); assert.equal(decl.open, false);
      natBtn.dispatchEvent(mkEv('keydown', { key: 'ArrowDown' })); assert.equal(decl.open, true);
      decl.trigger = 'manual';
      assert.equal(natBtn.listenerCount(), 0, 'switching to manual detaches trigger listeners');
      assert.equal(natBtn.getAttribute('aria-expanded'), 'true');
      decl.trigger = 'click';
      assert.ok(natBtn.listenerCount('click') > 0);
      decl.disconnectedCallback();
      assert.equal(natBtn.listenerCount(), 0);

      // (e) Upgraded <imp-button> anchors bind imp-action (not a duplicate click attachPress) on menu & popover.
      registry.set('imp-button', class FakeImpButton extends FakeEl {});
      const ib1 = new FakeEl('IMP-BUTTON'); ib1.tabIndex = 0;
      const ib1Child = new FakeEl('SPAN'); ib1.append(ib1Child);
      const ib2 = new FakeEl('IMP-BUTTON'); ib2.tabIndex = 0;
      doc.body.append(ib1, ib2);
      const ibMenu = new ImpMenu(); ibMenu.tagName = 'IMP-MENU'; ibMenu.anchor = ib1;
      ibMenu.items = [{ id: 'x', label: 'X' }];
      doc.body.append(ibMenu); ibMenu.connectedCallback();
      assert.equal(ib1.listenerCount('click'), 0, 'ImpMenu skips duplicate attachPress on upgraded imp-button');
      assert.equal(ib1.listenerCount('imp-action'), 1);
      ib1Child.dispatchEvent(mkEv('imp-action')); assert.equal(ibMenu.open, false, 'ignores child imp-action');
      ib1.dispatchEvent(mkEv('imp-action')); assert.equal(ibMenu.open, true);
      ib1.dispatchEvent(mkEv('imp-action')); assert.equal(ibMenu.open, false);
      ibMenu.disabled = true;
      ib1.dispatchEvent(mkEv('imp-action')); assert.equal(ibMenu.open, false);
      ibMenu.disconnectedCallback();
      assert.equal(ib1.listenerCount(), 0);

      const ibPop = new ImpPopover(); ibPop.tagName = 'IMP-POPOVER'; ibPop.anchor = ib1;
      doc.body.append(ibPop); ibPop.connectedCallback();
      assert.equal(ib1.listenerCount('click'), 0, 'ImpPopover skips duplicate attachPress on upgraded imp-button');
      assert.equal(ib1.listenerCount('imp-action'), 1);
      ib1.dispatchEvent(mkEv('imp-action')); assert.equal(ibPop.open, true);
      ibPop.toggle(ib2);
      assert.equal(ibPop.open, true, 'ImpPopover.toggle(other) retargets');
      assert.equal(ib1.getAttribute('aria-expanded'), 'false');
      assert.equal(ib2.getAttribute('aria-expanded'), 'true');
      ib2.dispatchEvent(mkEv('imp-action')); assert.equal(ibPop.open, false);
      ibPop.disconnectedCallback();
      assert.equal(ib2.listenerCount(), 0);
    } finally {
      for (const [k, v] of saved) { if (v === undefined) delete g[k]; else g[k] = v; }
    }
  });

  it('keeps UI CSS free of hanging-punctuation and preserves WebKit-safe overlay stacking & select open state', () => {
    const cssFiles: string[] = [];
    const walk = (dir: string): void => {
      for (const ent of readdirSync(dir, { withFileTypes: true })) {
        if (ent.name === 'dist' || ent.name === 'node_modules') continue;
        const p = resolve(dir, ent.name);
        if (ent.isDirectory()) walk(p);
        else if (ent.name.endsWith('.css')) cssFiles.push(p);
      }
    };
    walk(UI_DIR);
    const hanging: string[] = [];
    for (const fp of cssFiles) {
      const css = readFileSync(fp, 'utf8');
      const m = css.match(/\bhanging-punctuation\s*:\s*([^;}\s][^;}]*)/i);
      if (m && m[1]!.trim().toLowerCase() !== 'none') {
        hanging.push(`${fp.slice(UI_DIR.length + 1)}: ${m[0].trim()}`);
      }
    }
    assert.deepEqual(
      hanging,
      [],
      'hanging-punctuation must stay off on UI chrome (WebKit hangs › into preceding breadcrumb labels and clips trailing ) in buttons/options)',
    );
    const selectCss = readFileSync(resolve(COMP_DIR, 'select.css'), 'utf8');
    assert.match(selectCss, /\.imp-select-trigger\[aria-expanded='true'\]\s+\.imp-select-chevron\s*\{[^}]*rotate\(180deg\)/);
    assert.match(selectCss, /z-index:\s*calc\(var\(--imp-z-sheet\)\s*\+\s*1\)/);
    const popoverCss = readFileSync(resolve(COMP_DIR, 'popover.css'), 'utf8');
    assert.match(popoverCss, /z-index:\s*calc\(var\(--imp-z-sheet\)\s*\+\s*1\)/);
  });
});
