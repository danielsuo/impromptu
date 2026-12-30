/**
 * Deterministic unit tests for the shared `<imp-popover>` / `[data-imp-aux]`
 * compact hover & auxiliary-view surface contract: grid containment, viewport +
 * start-rail safe-rect clamping, rail-aware placement, coarse-only touch
 * detection, and CSS/token/adoption invariants.
 */

import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const UI_DIR = resolve(TEST_DIR, '..');
const REPO_DIR = resolve(UI_DIR, '..', '..');
const CORE_DIST = resolve(UI_DIR, 'core', 'dist');

interface PopoverExports {
  readonly isCoarseOnlyTouch?: (doc?: Document | null) => boolean;
  readonly resolveAuxPlacement?: (anchor: Element | null, fallback?: string) => string;
  readonly resolveAuxOpenKey?: (anchor: Element | null) => string;
  readonly clampPopoverSafeRect?: (anchor: Element | null) => DOMRectReadOnly;
}

const stripComments = (css: string): string => css.replace(/\/\*[\s\S]*?\*\//g, '');

function fakeDoc(opts: {
  readonly match?: (q: string) => boolean;
  readonly innerWidth?: number;
  readonly innerHeight?: number;
  readonly vv?: { offsetLeft: number; offsetTop: number; width: number; height: number };
  readonly safeRect?: { left: number; top: number; width: number; height: number; right: number; bottom: number };
  readonly dir?: 'ltr' | 'rtl' | '';
  readonly noComputedStyle?: boolean;
}): Document {
  const host = opts.safeRect ? { safeWorkRect: opts.safeRect } : null;
  return {
    documentElement: {},
    querySelector: (sel: string) => (sel === '[data-safe-work-rect]' ? host : null),
    defaultView: {
      innerWidth: opts.innerWidth ?? 1440,
      innerHeight: opts.innerHeight ?? 900,
      visualViewport: opts.vv,
      matchMedia: (q: string) => ({ matches: Boolean(opts.match?.(q)) }),
      ...(opts.noComputedStyle
        ? {}
        : {
            getComputedStyle: () => ({
              direction: opts.dir ?? 'ltr',
              getPropertyValue: () => '',
            }),
          }),
    },
  } as unknown as Document;
}

function fakeAnchor(opts: {
  readonly doc?: Document;
  readonly rail?: { side?: string; left: number; top: number; width: number; height: number };
  readonly vertical?: boolean;
  readonly orientation?: 'horizontal' | 'vertical';
  readonly outerOrientation?: 'horizontal' | 'vertical';
  readonly dirAttr?: string;
  readonly bottombar?: boolean;
  readonly safeRect?: { left: number; top: number; width: number; height: number; right: number; bottom: number };
}): Element {
  const doc = opts.doc ?? fakeDoc({});
  const railEl = opts.rail
    ? {
        getAttribute: (k: string) => (k === 'data-side' ? (opts.rail?.side ?? null) : null),
        getBoundingClientRect: () => ({
          left: opts.rail!.left,
          top: opts.rail!.top,
          width: opts.rail!.width,
          height: opts.rail!.height,
          right: opts.rail!.left + opts.rail!.width,
          bottom: opts.rail!.top + opts.rail!.height,
        }),
      }
    : null;
  const vertEl = opts.vertical ? { getAttribute: (k: string) => (k === 'data-orientation' ? 'vertical' : null) } : null;
  const oriVal = opts.orientation ?? (opts.vertical ? 'vertical' : undefined);
  const oriEl = oriVal ? { getAttribute: (k: string) => (k === 'data-orientation' ? oriVal : null) } : null;
  const outerOriEl = opts.outerOrientation
    ? { getAttribute: (k: string) => (k === 'data-orientation' ? opts.outerOrientation! : null) }
    : null;
  const dirEl = opts.dirAttr !== undefined ? { getAttribute: (k: string) => (k === 'dir' ? opts.dirAttr! : null) } : null;
  const botEl = opts.bottombar ? { getAttribute: () => null } : null;
  const safeHost = opts.safeRect ? { safeWorkRect: opts.safeRect } : null;
  return {
    ownerDocument: doc,
    closest(sel: string) {
      if (sel === '[data-safe-work-rect]') return safeHost;
      if (sel === '[data-orientation],[data-slot=rail]') return oriEl ?? railEl ?? outerOriEl;
      if (sel === '[data-orientation]') return oriEl ?? outerOriEl;
      if (sel === '[dir]') return dirEl;
      if (sel.includes('rail') && railEl) return railEl;
      if (sel.includes('vertical') && vertEl) return vertEl;
      if (sel.includes('bottombar') && botEl) return botEl;
      return null;
    },
  } as unknown as Element;
}

describe('shared <imp-popover> and [data-imp-aux] unit contract', () => {
  let hook: ReturnType<typeof registerHooks> | null = null;
  let hadHtmlElement = false;
  let mod: PopoverExports = {};

  before(async () => {
    const g = globalThis as Record<string, unknown>;
    hadHtmlElement = 'HTMLElement' in g;
    if (!hadHtmlElement) g['HTMLElement'] = class {};
    hook = registerHooks({
      resolve(spec, ctx, next) {
        if (ctx.parentURL?.includes('/clients/web/components/dist/') && spec.startsWith('../core/') && spec.endsWith('.js')) {
          return next(pathToFileURL(resolve(CORE_DIST, spec.slice('../core/'.length))).href, ctx);
        }
        return next(spec, ctx);
      },
    });
    mod = (await import('../components/dist/popover.js')) as PopoverExports;
  });

  after(() => {
    hook?.deregister();
    if (!hadHtmlElement) delete (globalThis as Record<string, unknown>)['HTMLElement'];
  });

  it('detects coarse-only touch without suppressing desktop or hybrid pointer devices', () => {
    assert.equal(typeof mod.isCoarseOnlyTouch, 'function', 'popover exports isCoarseOnlyTouch');
    const fn = mod.isCoarseOnlyTouch!;
    assert.equal(fn(null), false);
    assert.equal(fn(undefined), false);
    // Desktop mouse, headless Linux (hover:none + pointer:none), and hybrid touch laptop all return false.
    assert.equal(fn(fakeDoc({ match: (q) => q === '(any-hover: hover)' })), false);
    assert.equal(fn(fakeDoc({ match: (q) => q === '(any-hover: none)' })), false);
    assert.equal(fn(fakeDoc({ match: (q) => q === '(any-pointer: coarse)' })), false);
    // Touch-only phone/tablet matches both clauses.
    assert.equal(fn(fakeDoc({ match: (q) => q === '(any-hover: none) and (any-pointer: coarse)' })), true);
  });

  it('resolves rail, end-rail, vertical nav, bottombar, and topbar placements', () => {
    assert.equal(typeof mod.resolveAuxPlacement, 'function', 'popover exports resolveAuxPlacement');
    const fn = mod.resolveAuxPlacement!;
    assert.equal(fn(null), 'bottom-end');
    assert.equal(fn(fakeAnchor({})), 'bottom-end');
    assert.equal(fn(fakeAnchor({}), 'bottom-start'), 'bottom-start');
    assert.equal(fn(fakeAnchor({ rail: { left: 0, top: 0, width: 192, height: 900 } })), 'end-start');
    assert.equal(fn(fakeAnchor({ rail: { side: 'end', left: 1248, top: 0, width: 192, height: 900 } })), 'start-start');
    assert.equal(fn(fakeAnchor({ vertical: true })), 'end-start');
    assert.equal(fn(fakeAnchor({ bottombar: true })), 'top');
  });

  it('resolves orientation- and RTL-aware aux popover open keys without colliding with bar roving', () => {
    assert.equal(typeof mod.resolveAuxOpenKey, 'function', 'popover exports resolveAuxOpenKey');
    const fn = mod.resolveAuxOpenKey!;
    const startRail = { left: 0, top: 0, width: 192, height: 900 };
    const endRail = { side: 'end', left: 1248, top: 0, width: 192, height: 900 };
    const ltr = fakeDoc({ dir: 'ltr' });
    const rtl = fakeDoc({ dir: 'rtl' });

    // Null, minimal SSR/fake element without closest(), horizontal topbar, and bottombar keep ArrowDown.
    assert.equal(fn(null), 'ArrowDown');
    assert.equal(fn({} as Element), 'ArrowDown');
    assert.equal(fn(fakeAnchor({ doc: ltr })), 'ArrowDown');
    assert.equal(fn(fakeAnchor({ doc: rtl })), 'ArrowDown');
    assert.equal(fn(fakeAnchor({ doc: ltr, bottombar: true, orientation: 'horizontal' })), 'ArrowDown');
    assert.equal(fn(fakeAnchor({ doc: rtl, bottombar: true })), 'ArrowDown');
    // Explicit horizontal bar nested inside a rail keeps ArrowDown; rail nested inside horizontal tabs stays inline.
    assert.equal(fn(fakeAnchor({ doc: ltr, rail: startRail, orientation: 'horizontal' })), 'ArrowDown');
    assert.equal(fn(fakeAnchor({ doc: ltr, rail: startRail, outerOrientation: 'horizontal' })), 'ArrowRight');

    // Vertical start rail & standalone vertical nav use inline-end arrow (ArrowRight LTR / ArrowLeft RTL).
    assert.equal(fn(fakeAnchor({ doc: ltr, rail: startRail, vertical: true })), 'ArrowRight');
    assert.equal(fn(fakeAnchor({ doc: rtl, rail: startRail, vertical: true })), 'ArrowLeft');
    assert.equal(fn(fakeAnchor({ doc: ltr, rail: startRail })), 'ArrowRight');
    assert.equal(fn(fakeAnchor({ doc: rtl, rail: startRail })), 'ArrowLeft');
    assert.equal(fn(fakeAnchor({ doc: ltr, vertical: true })), 'ArrowRight');
    assert.equal(fn(fakeAnchor({ doc: rtl, vertical: true })), 'ArrowLeft');

    // Vertical end rail uses inline-start arrow (ArrowLeft LTR / ArrowRight RTL).
    assert.equal(fn(fakeAnchor({ doc: ltr, rail: endRail, vertical: true })), 'ArrowLeft');
    assert.equal(fn(fakeAnchor({ doc: rtl, rail: endRail, vertical: true })), 'ArrowRight');

    // Computed direction wins when present (e.g. CSS direction: rtl under dir="ltr"); detached/no-view falls back to [dir].
    assert.equal(fn(fakeAnchor({ doc: rtl, rail: startRail, dirAttr: 'ltr' })), 'ArrowLeft');
    assert.equal(fn(fakeAnchor({ doc: fakeDoc({ dir: '' }), rail: startRail, dirAttr: 'RTL' })), 'ArrowLeft');
    assert.equal(fn(fakeAnchor({ doc: fakeDoc({ noComputedStyle: true }), rail: startRail, dirAttr: 'rtl' })), 'ArrowLeft');
    assert.equal(fn(fakeAnchor({ doc: fakeDoc({ noComputedStyle: true }), rail: startRail, dirAttr: 'ltr' })), 'ArrowRight');
  });

  it('clamps popover safe rect to viewport, recovers from 0x0 shell rect, and excludes LTR/RTL rails', () => {
    assert.equal(typeof mod.clampPopoverSafeRect, 'function', 'popover exports clampPopoverSafeRect');
    const fn = mod.clampPopoverSafeRect!;

    // Stale unmeasured 0x0 shell safeWorkRect falls back to visualViewport minus start rail.
    const ltrDoc = fakeDoc({ innerWidth: 1440, innerHeight: 900 });
    const ltr = fn(fakeAnchor({
      doc: ltrDoc,
      safeRect: { left: 0, top: 0, width: 0, height: 0, right: 0, bottom: 0 },
      rail: { left: 0, top: 0, width: 192, height: 900 },
    }));
    assert.deepEqual([ltr.left, ltr.top, ltr.right, ltr.bottom], [192, 0, 1440, 900]);

    // Stale LTR safeWorkRect right after RTL flip still excludes the physical-right rail.
    const rtl = fn(fakeAnchor({
      doc: fakeDoc({ innerWidth: 1024, innerHeight: 768, dir: 'rtl' }),
      safeRect: { left: 192, top: 36, width: 832, height: 660, right: 1024, bottom: 696 },
      rail: { left: 832, top: 36, width: 192, height: 732 },
    }));
    assert.deepEqual([rtl.left, rtl.top, rtl.right, rtl.bottom], [192, 36, 832, 696]);

    // Oversized shell safeWorkRect is clamped inside visualViewport bounds.
    const vv = fn(fakeAnchor({
      doc: fakeDoc({ innerWidth: 443, innerHeight: 862, vv: { offsetLeft: 0, offsetTop: 10, width: 443, height: 540 } }),
      safeRect: { left: -20, top: 0, width: 600, height: 900, right: 580, bottom: 900 },
    }));
    assert.deepEqual([vv.left, vv.top, vv.right, vv.bottom], [0, 10, 443, 550]);

    // Collapsed rail on a standalone page (no shell host) is excluded cleanly.
    const standalone = fn(fakeAnchor({
      doc: fakeDoc({ innerWidth: 768, innerHeight: 1024 }),
      rail: { left: 0, top: 0, width: 52, height: 1024 },
    }));
    assert.deepEqual([standalone.left, standalone.top, standalone.right, standalone.bottom], [52, 0, 768, 1024]);
  });

  it('bounds base <imp-popover> grid track and defines the shared [data-imp-aux] surface contract', () => {
    const popCss = stripComments(readFileSync(resolve(UI_DIR, 'components/popover.css'), 'utf8'));
    const listCss = stripComments(readFileSync(resolve(UI_DIR, 'components/list.css'), 'utf8'));
    const rowCss = stripComments(readFileSync(resolve(UI_DIR, 'components/row.css'), 'utf8'));
    const meterCss = stripComments(readFileSync(resolve(UI_DIR, 'components/meter.css'), 'utf8'));

    assert.match(popCss, /grid-template-columns:\s*minmax\(0,\s*1fr\)/, 'base imp-popover must bound its grid track');
    assert.match(popCss, /:scope\s*>\s*\*\s*\{\s*min-inline-size:\s*0/, 'base imp-popover children must allow shrinking');
    assert.match(popCss, /@scope\s*\(\s*imp-popover\[data-imp-aux\]\s*,\s*\[data-imp-aux\]\s*\)/, 'shared [data-imp-aux] scope');
    assert.match(popCss, /data-imp-aux='glance'/, 'supports glance context');
    assert.match(popCss, /data-imp-aux='inline'/, 'supports inline context');
    for (const part of ['header', 'title-wrap', 'title', 'summary', 'kpi', 'sub', 'body', 'empty', 'footer', 'meta', 'main']) {
      assert.match(popCss, new RegExp(`data-aux='${part}'`), `popover.css defines [data-aux='${part}']`);
    }
    assert.match(listCss, /:where\(\[data-imp-aux\]\)\s*:scope\s*\{[^}]*scrollbar-gutter:\s*auto/, 'aux list drops reserved gutter');
    assert.match(rowCss, /:where\(\[data-imp-aux\]\)\s*imp-row\s*\+\s*:scope/, 'aux rows use hairline dividers');
    assert.match(rowCss, /:where\(\[data-imp-aux\]\)\s*:scope\s*>\s*\[data-aux='metric'\]/, 'aux row aligns trailing metric stack');
    assert.match(meterCss, /:where\(\[data-imp-aux\]\)\s*:scope\s*\[data-part='track'\]/, 'aux meter compacts track height');

    // Coarse-pointer >= 44px rule in row.css stays after the compact aux row rule so touch targets win.
    const auxRowIdx = rowCss.indexOf(':where([data-imp-aux]) :scope');
    const coarseIdx = rowCss.indexOf('@media (any-pointer: coarse)');
    assert.ok(auxRowIdx > 0 && coarseIdx > auxRowIdx, 'aux row rule precedes @media (any-pointer: coarse) in row.css');

    // CEM must not leak ancestor rail/bottombar slots into <imp-popover>.
    const cem = JSON.parse(readFileSync(resolve(UI_DIR, 'dist/custom-elements.json'), 'utf8')) as {
      modules: Array<{ path: string; declarations: Array<{ slots?: Array<{ name: string }> }> }>;
    };
    const popDecl = cem.modules.find((m) => m.path === 'ui/components/popover.js')?.declarations[0];
    const slotNames = (popDecl?.slots ?? []).map((s) => s.name);
    assert.deepEqual(slotNames, ['', 'actions', 'body', 'footer', 'header']);

    // First-party view hover overlays adopt [data-imp-aux] without wiping quota list DOM.
    const quotaPill = readFileSync(resolve(REPO_DIR, 'packages/models/ui/quota_pill.ts'), 'utf8');
    const agentsPet = readFileSync(resolve(REPO_DIR, 'packages/swarm/ui/agents_pet.ts'), 'utf8');
    const bottombar = readFileSync(resolve(REPO_DIR, 'packages/workbench/ui/bottombar.ts'), 'utf8');
    const topbar = readFileSync(resolve(REPO_DIR, 'packages/workbench/ui/topbar.ts'), 'utf8');
    assert.match(quotaPill, /impAux.*=.*'hover'/);
    assert.match(quotaPill, /\bresolveAuxOpenKey\(/);
    assert.doesNotMatch(quotaPill, /list\.items\s*=\s*\[\];\s*\n\s*list\.items\s*=/, 'quota_pill preserves row DOM');
    assert.match(agentsPet, /impAux.*=.*'hover'/);
    assert.match(agentsPet, /\bresolveAuxOpenKey\(/);
    assert.match(topbar, /attachSlotAuxPopover/);
    assert.match(topbar, /\bresolveAuxOpenKey\(/);
    assert.match(bottombar, /attachSlotAuxPopover/);
  });
});
