/**
 * Pure Node unit tests for the reusable CDP layout-density auditor
 * (`clients/web/tests/density_audit.ts`): canonical budgets, proportional scaling
 * across `--imp-density` / `data-density` / `--imp-text-scale`, violation
 * evaluation, and generated browser-probe syntax.
 */

import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { Script, runInNewContext } from 'node:vm';
import { DENSITY_PRESETS } from '../theme/theme.ts';
import {
  buildDensityProbeExpression,
  CLS_OBSERVER_INIT_JS,
  DENSITY_BUDGETS,
  DENSITY_SCALE_PRESETS,
  DENSITY_VIEWPORTS,
  evaluateDensitySnapshot,
  resolveDensityScale,
  scaleContentRatio,
  scaleFontFloor,
  scaleMinAboveFold,
  scalePixelCeiling,
  type DensityAuditSpec,
  type DensitySnapshot,
} from './density_audit.ts';

function baseSnapshot(overrides: Partial<DensitySnapshot> = {}): DensitySnapshot {
  return {
    viewportWidth: 1440,
    viewportHeight: 900,
    coarsePointer: false,
    axes: { density: 1, textScale: 1, dataDensity: 'default' },
    frameTop: 0,
    frameBottom: 900,
    frameHeight: 900,
    contentTop: 43,
    contentBottom: 840,
    chromePx: 103,
    contentPx: 797,
    contentRatio: 0.8856,
    chromeBands: [{ selector: '#pane-topbar', top: 0, bottom: 43, height: 43 }],
    docOverflowPx: 0,
    scrollerOverflowPx: 0,
    clsTotal: 0.002,
    clsSinceReset: 0,
    rowGroups: [{
      label: 'rows',
      selector: '.row',
      totalVisible: 4,
      measured: 3,
      skippedExpanded: 1,
      aboveFold: 4,
      fullyAboveFold: 4,
      minHeight: 34,
      maxHeight: 40,
      samples: [
        { selector: '.row', height: 34, paintedHeight: 34, top: 50, bottom: 84, aboveFold: true, fullyAboveFold: true },
        { selector: '.row', height: 38, paintedHeight: 38, top: 84, bottom: 122, aboveFold: true, fullyAboveFold: true },
        { selector: '.row', height: 40, paintedHeight: 40, top: 122, bottom: 162, aboveFold: true, fullyAboveFold: true },
      ],
    }],
    badgesChecked: 1,
    badges: [{ selector: 'imp-badge', text: 'OK', height: 22, paintedHeight: 22 }],
    hitTargetsChecked: 0,
    smallHitTargets: [],
    decoupledHitTargets: 0,
    hitOverlaps: [],
    textNodesChecked: 10,
    minFontSizePx: 11,
    tinyFonts: [],
    contrastChecked: 10,
    minContrastRatio: 7.1,
    lowContrast: [],
    kickers: [],
    ...overrides,
  };
}

describe('density_audit budgets and proportional scaling', () => {
  it('matches @imp/theme DENSITY_PRESETS and canonical viewport/budget constants', () => {
    assert.deepEqual(DENSITY_SCALE_PRESETS, DENSITY_PRESETS);
    assert.equal(DENSITY_BUDGETS.desktopRowMaxPx, 40);
    assert.equal(DENSITY_BUDGETS.mobileRowMaxPx, 56);
    assert.equal(DENSITY_BUDGETS.badgeTargetMinPx, 20);
    assert.equal(DENSITY_BUDGETS.maxBadgeHeightPx, 24);
    assert.equal(DENSITY_BUDGETS.mobileContentRatioMin, 0.65);
    assert.equal(DENSITY_BUDGETS.desktopContentRatioMin, 0.75);
    assert.equal(DENSITY_BUDGETS.coarseHitMinPx, 44);
    assert.equal(DENSITY_BUDGETS.fontFloorPx, 11);
    assert.equal(DENSITY_BUDGETS.maxCls, 0.01);
    assert.deepEqual(
      DENSITY_VIEWPORTS.map((v) => `${v.width}x${v.height}:${v.mobile}`),
      ['375x812:true', '443x862:true', '1440x900:false'],
    );
  });

  it('scales cleanly across compact (0.82/0.85), default (1.0), comfortable (1.15), data-density, and textScale (0.85..2.0)', () => {
    for (const d of [0.82, 0.85, 1]) {
      const s = resolveDensityScale({ density: d, textScale: 1 });
      assert.equal(s.relaxFactor, 1, `compact/default density ${d} must not relax ceilings`);
      assert.equal(scalePixelCeiling(40, s), 40);
      assert.equal(scalePixelCeiling(56, s), 56);
      assert.equal(scaleContentRatio(0.65, s), 0.65);
      assert.equal(scaleContentRatio(0.75, s), 0.75);
      assert.equal(scaleMinAboveFold(4, s), 4);
      assert.equal(scaleFontFloor(11, s), 11);
    }

    const smallText = resolveDensityScale({ density: 0.82, textScale: 0.85 });
    assert.equal(smallText.relaxFactor, 1);
    assert.equal(scaleFontFloor(11, smallText), 9.35);

    const comfyAttr = resolveDensityScale({ density: 1, textScale: 1, dataDensity: 'comfortable' });
    assert.equal(comfyAttr.density, 1.15);
    assert.equal(scalePixelCeiling(40, comfyAttr), 46);
    assert.equal(scalePixelCeiling(56, comfyAttr), 65);
    assert.equal(scaleContentRatio(0.75, comfyAttr), 0.7125);
    assert.equal(scaleMinAboveFold(4, comfyAttr), 3);

    // Explicit numeric --imp-density wins over a stale data-density hint attribute.
    const explicitWins = resolveDensityScale({ density: 0.85, textScale: 1, dataDensity: 'comfortable' });
    assert.equal(explicitWins.density, 0.85);
    assert.equal(explicitWins.relaxFactor, 1);

    const large = resolveDensityScale({ density: 1.15, textScale: 2.0 });
    assert.equal(scalePixelCeiling(40, large), 92);
    assert.equal(scalePixelCeiling(56, large), 129);
    assert.equal(scalePixelCeiling(24, large), 56);
    assert.equal(scaleContentRatio(0.65, large), 0.25);
    assert.equal(scaleMinAboveFold(4, large), 1);
    assert.equal(scaleMinAboveFold(0, large), 0);
    assert.equal(scaleFontFloor(11, large), 11);

    const invalid = resolveDensityScale({ density: Number.NaN, textScale: -2, dataDensity: 'bogus' });
    assert.equal(invalid.density, 1);
    assert.equal(invalid.textScale, 1);
  });

  it('passes compliant desktop/mobile snapshots and relaxes proportionally when scaled', () => {
    const spec: DensityAuditSpec = {
      name: 'desk',
      mobile: false,
      scopeSelector: '#main',
      rowGroups: [{ label: 'rows', selector: '.row', minAboveFold: 3 }],
      clsMode: 'total',
    };
    const ok = evaluateDensitySnapshot(baseSnapshot(), spec);
    assert.equal(ok.ok, true);
    assert.deepEqual(ok.violations, []);

    const scaledSnap = baseSnapshot({
      axes: { density: 1.15, textScale: 1.5, dataDensity: 'comfortable' },
      contentRatio: 0.6,
      rowGroups: [{
        label: 'rows',
        selector: '.row',
        totalVisible: 3,
        measured: 2,
        skippedExpanded: 1,
        aboveFold: 2,
        fullyAboveFold: 2,
        minHeight: 62,
        maxHeight: 68,
        samples: [
          { selector: '.row', height: 62, paintedHeight: 62, top: 60, bottom: 122, aboveFold: true, fullyAboveFold: true },
          { selector: '.row', height: 68, paintedHeight: 68, top: 122, bottom: 190, aboveFold: true, fullyAboveFold: true },
        ],
      }],
      badges: [{ selector: 'imp-badge', text: 'OK', height: 38, paintedHeight: 38 }],
    });
    assert.equal(evaluateDensitySnapshot(scaledSnap, spec).ok, true);
    const unscaled = evaluateDensitySnapshot({ ...scaledSnap, axes: { density: 1, textScale: 1 } }, spec);
    assert.deepEqual(
      unscaled.violations.map((v) => v.code),
      ['content_ratio', 'row_height', 'above_fold', 'badge_height'],
    );
  });

  it('flags every violation category deterministically and honors clsMode/allowEmpty', () => {
    const spec: DensityAuditSpec = {
      name: 'mob',
      mobile: true,
      scopeSelector: '#main',
      rowGroups: [
        { label: 'rows', selector: '.row', minAboveFold: 3 },
        { label: 'missing', selector: '.none' },
        { label: 'optional', selector: '.opt', allowEmpty: true },
      ],
      clsMode: 'total',
    };
    const bad = baseSnapshot({
      viewportWidth: 443,
      viewportHeight: 862,
      coarsePointer: true,
      contentRatio: 0.62,
      docOverflowPx: 2,
      clsTotal: 0.025,
      clsSinceReset: 0,
      rowGroups: [
        {
          label: 'rows', selector: '.row', totalVisible: 2, measured: 2, skippedExpanded: 0,
          aboveFold: 1, fullyAboveFold: 1, minHeight: 58, maxHeight: 58,
          samples: [{ selector: '.row', height: 58, paintedHeight: 58, top: 80, bottom: 138, aboveFold: true, fullyAboveFold: true }],
        },
        { label: 'missing', selector: '.none', totalVisible: 0, measured: 0, skippedExpanded: 0, aboveFold: 0, fullyAboveFold: 0, minHeight: 0, maxHeight: 0, samples: [] },
        { label: 'optional', selector: '.opt', totalVisible: 0, measured: 0, skippedExpanded: 0, aboveFold: 0, fullyAboveFold: 0, minHeight: 0, maxHeight: 0, samples: [] },
      ],
      badges: [{ selector: 'imp-badge', text: 'Tall', height: 44, paintedHeight: 28 }],
      hitTargetsChecked: 2,
      smallHitTargets: [{ selector: 'button.tiny', text: 'Go', hitWidth: 28, hitHeight: 28, paintedWidth: 28, paintedHeight: 28, usedPseudo: false, usedPaddingBox: false }],
      hitOverlaps: [{ group: 'rows', a: 'button.a', b: 'button.b', overlapWidth: 6, overlapHeight: 44 }],
      tinyFonts: [{ selector: 'span.micro', text: 'x', fontSizePx: 10 }],
      lowContrast: [{ selector: 'span.dim', text: 'y', ratio: 3.2, required: 4.5, fontSizePx: 12, fontWeight: 400, fg: 'rgb(1,1,1)', bg: 'rgb(2,2,2)' }],
      kickers: ['div.foo-kicker'],
    });
    const rep = evaluateDensitySnapshot(bad, spec);
    assert.equal(rep.ok, false);
    assert.deepEqual(
      rep.violations.map((v) => v.code),
      [
        'content_ratio',
        'row_height',
        'above_fold',
        'row_empty',
        'badge_height',
        'hit_target',
        'hit_overlap',
        'font_floor',
        'contrast',
        'overflow',
        'cls',
        'kicker',
      ],
    );

    const sinceReset = evaluateDensitySnapshot(bad, { ...spec, clsMode: 'sinceReset' });
    assert.equal(sinceReset.violations.some((v) => v.code === 'cls'), false);

    // Compact 0.85 textScale accepts 10px (>= 9.35px) while rejecting 9px.
    const smallOk = evaluateDensitySnapshot(
      baseSnapshot({ axes: { density: 1, textScale: 0.85 }, tinyFonts: [{ selector: 'span', text: 'x', fontSizePx: 10 }] }),
      { name: 's', mobile: false, scopeSelector: '#main' },
    );
    assert.equal(smallOk.ok, true);
  });

  it('emits syntactically valid browser probe and CLS observer scripts', () => {
    assert.doesNotThrow(() => new Script(CLS_OBSERVER_INIT_JS));
    const expr = buildDensityProbeExpression({
      name: 'probe',
      mobile: true,
      scopeSelector: '#flywheel',
      contentStartSelector: '.fw-drawer-tabpanel',
      hitOverlapSelectors: ['.fw-suite-head'],
      rowGroups: [{ label: 'suite', selector: '.fw-suite-row', minAboveFold: 1 }],
    });
    assert.doesNotThrow(() => new Script(expr));
    assert.equal(expr.includes('\x08'), false, 'probe regexes must escape \\b inside template literal');
    assert.match(expr, /\/\\b\(layout\|paint\|strict\|content\)\\b\//);
    assert.match(expr, /\(auto\|scroll\|overlay\)/);
  });

  it('flags leaked [hidden] elements in evaluateDensitySnapshot and browser probe while keeping properly hidden, until-found & inert clean', () => {
    const spec: DensityAuditSpec = {
      name: 'hidden-check',
      mobile: false,
      scopeSelector: '#main',
      clsMode: 'none',
    };
    // Backward-compatible: omitted or empty hiddenLeaks stays clean.
    assert.equal(evaluateDensitySnapshot(baseSnapshot(), spec).ok, true);
    assert.equal(evaluateDensitySnapshot(baseSnapshot({ hiddenLeaks: [] }), spec).ok, true);

    const leaked = evaluateDensitySnapshot(
      baseSnapshot({ hiddenLeaks: [{ selector: 'div.leaked-form', display: 'flex' }] }),
      spec,
    );
    assert.equal(leaked.ok, false);
    assert.deepEqual(
      leaked.violations.map((v) => v.code),
      ['hidden_leak'],
    );
    assert.match(leaked.violations[0]!.detail ?? '', /div\.leaked-form\(display:flex\)/);

    // Execute the real generated probe against a minimal DOM mock to verify isVisible
    // no longer masks leaked [hidden] rows and hiddenLeaks reports only true leaks.
    const expr = buildDensityProbeExpression({
      name: 'mock-probe',
      mobile: false,
      scopeSelector: '#scope',
      autoDetectPinnedChrome: false,
      rowGroups: [{ label: 'rows', selector: '.row', allowEmpty: true }],
      checkHitTargets: false,
      checkFontFloor: false,
      checkContrast: false,
      checkKickers: false,
    });

    interface MockStyle {
      display?: string;
      visibility?: string;
      contentVisibility?: string;
      opacity?: string;
      position?: string;
      backgroundClip?: string;
      borderTopWidth?: string;
      borderBottomWidth?: string;
      borderLeftWidth?: string;
      borderRightWidth?: string;
      borderTopColor?: string;
      borderBottomColor?: string;
      borderLeftColor?: string;
      borderRightColor?: string;
      clipPath?: string;
      clip?: string;
    }

    class MockElement {
      readonly tagName: string;
      id: string;
      className: string;
      readonly attrs: Map<string, string>;
      readonly children: MockElement[] = [];
      parentElement: MockElement | null = null;
      readonly styleData: Required<MockStyle>;
      readonly rect: { left: number; top: number; right: number; bottom: number; width: number; height: number };
      readonly dataset: Record<string, string> = {};
      scrollWidth = 1000;
      clientWidth = 1000;
      scrollTop = 0;
      textContent = '';

      constructor(
        tag: string,
        opts: {
          id?: string;
          className?: string;
          attrs?: Record<string, string>;
          style?: MockStyle;
          rect?: { left: number; top: number; width: number; height: number };
        } = {},
      ) {
        this.tagName = tag.toUpperCase();
        this.id = opts.id ?? '';
        this.className = opts.className ?? '';
        this.attrs = new Map(Object.entries(opts.attrs ?? {}));
        this.styleData = {
          display: 'block',
          visibility: 'visible',
          contentVisibility: 'visible',
          opacity: '1',
          position: 'static',
          backgroundClip: 'border-box',
          borderTopWidth: '0px',
          borderBottomWidth: '0px',
          borderLeftWidth: '0px',
          borderRightWidth: '0px',
          borderTopColor: 'rgba(0,0,0,0)',
          borderBottomColor: 'rgba(0,0,0,0)',
          borderLeftColor: 'rgba(0,0,0,0)',
          borderRightColor: 'rgba(0,0,0,0)',
          clipPath: 'none',
          clip: 'auto',
          ...opts.style,
        };
        const r = opts.rect ?? { left: 0, top: 0, width: 200, height: 32 };
        this.rect = { ...r, right: r.left + r.width, bottom: r.top + r.height };
      }

      append(...kids: MockElement[]): void {
        for (const k of kids) {
          k.parentElement = this;
          this.children.push(k);
        }
      }

      getAttribute(name: string): string | null {
        return this.attrs.get(name) ?? null;
      }

      hasAttribute(name: string): boolean {
        return this.attrs.has(name);
      }

      getBoundingClientRect(): typeof this.rect {
        return this.rect;
      }

      matches(sel: string): boolean {
        return sel
          .split(',')
          .map((s) => s.trim())
          .filter(Boolean)
          .some((part) => {
            if (part === '*') return true;
            if (part.startsWith('#')) return this.id === part.slice(1);
            if (part.startsWith('.')) return this.className.split(/\s+/).includes(part.slice(1));
            if (part === '[inert]') return this.hasAttribute('inert');
            if (/^\[hidden\]:not\(\[hidden=['"]until-found['"](?:\s+i)?\]\)$/.test(part)) {
              const hv = this.getAttribute('hidden');
              return hv !== null && hv.toLowerCase() !== 'until-found';
            }
            if (part === 'details:not([open])') return this.tagName === 'DETAILS' && !this.hasAttribute('open');
            if (part === 'summary') return this.tagName === 'SUMMARY';
            if (part === '[popover]:not(:popover-open)') return this.hasAttribute('popover') && !this.hasAttribute('data-popover-open');
            if (part === 'dialog:not([open])') return this.tagName === 'DIALOG' && !this.hasAttribute('open');
            if (/^[a-z]+$/i.test(part)) return this.tagName === part.toUpperCase();
            return false;
          });
      }

      closest(sel: string): MockElement | null {
        for (let cur: MockElement | null = this; cur; cur = cur.parentElement) {
          if (cur.matches(sel)) return cur;
        }
        return null;
      }

      querySelectorAll(sel: string): MockElement[] {
        const out: MockElement[] = [];
        const walk = (n: MockElement): void => {
          for (const c of n.children) {
            if (c.matches(sel)) out.push(c);
            walk(c);
          }
        };
        walk(this);
        return out;
      }
    }

    const htmlEl = new MockElement('html', { rect: { left: 0, top: 0, width: 1440, height: 900 } });
    const scope = new MockElement('main', { id: 'scope', rect: { left: 0, top: 0, width: 1440, height: 900 } });
    const leakedRow = new MockElement('div', {
      id: 'leaked-hidden',
      className: 'row',
      attrs: { hidden: '' },
      style: { display: 'flex' },
      rect: { left: 0, top: 40, width: 300, height: 36 },
    });
    const okHiddenRow = new MockElement('div', {
      id: 'ok-hidden',
      className: 'row',
      attrs: { hidden: '' },
      style: { display: 'none' },
      rect: { left: 0, top: 0, width: 0, height: 0 },
    });
    const untilFoundRow = new MockElement('div', {
      id: 'until-found',
      className: 'row',
      attrs: { hidden: 'until-found' },
      style: { display: 'block', contentVisibility: 'hidden' },
      rect: { left: 0, top: 80, width: 300, height: 0 },
    });
    const inertRow = new MockElement('div', {
      id: 'inert-only',
      className: 'row',
      attrs: { inert: '' },
      style: { display: 'flex' },
      rect: { left: 0, top: 120, width: 300, height: 36 },
    });
    const closedParent = new MockElement('div', {
      id: 'closed-parent',
      attrs: { hidden: '' },
      style: { display: 'none' },
      rect: { left: 0, top: 0, width: 0, height: 0 },
    });
    const nestedInsideClosed = new MockElement('div', {
      id: 'nested-in-closed',
      attrs: { hidden: '' },
      style: { display: 'flex' },
      rect: { left: 0, top: 0, width: 0, height: 0 },
    });
    closedParent.append(nestedInsideClosed);
    scope.append(leakedRow, okHiddenRow, untilFoundRow, inertRow, closedParent);
    htmlEl.append(scope);

    const mockDoc = {
      documentElement: htmlEl,
      querySelector: (sel: string) => (htmlEl.matches(sel) ? htmlEl : htmlEl.querySelectorAll(sel)[0] ?? null),
      querySelectorAll: (sel: string) => htmlEl.querySelectorAll(sel),
      createElement: () => ({
        width: 1,
        height: 1,
        getContext: () => null,
      }),
    };
    const mockWin = {
      innerWidth: 1440,
      innerHeight: 900,
      matchMedia: () => ({ matches: false }),
      __impDensityCls: null,
    };
    const probeSnap = JSON.parse(
      JSON.stringify(
        runInNewContext(expr, {
          window: mockWin,
          document: mockDoc,
          Element: MockElement,
          NodeFilter: { SHOW_TEXT: 4 },
          getComputedStyle: (el: MockElement) => ({
            ...el.styleData,
            colorScheme: 'light',
            getPropertyValue: (k: string) => (k === '--imp-density' || k === '--imp-text-scale' ? '1' : ''),
          }),
        }),
      ),
    ) as DensitySnapshot;

    // Leaked [hidden] row is NOT masked by isVisible AND is reported in hiddenLeaks.
    assert.equal(probeSnap.rowGroups[0]?.totalVisible, 1, 'leaked [hidden] row must be counted as visible');
    assert.equal(probeSnap.rowGroups[0]?.samples[0]?.selector, 'div#leaked-hidden.row');
    assert.deepEqual(probeSnap.hiddenLeaks, [{ selector: 'div#leaked-hidden.row', display: 'flex' }]);
  });
});
