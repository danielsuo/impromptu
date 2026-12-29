/**
 * Reusable headless Chrome CDP layout-density auditor (specs/visual-style.md).
 *
 * Measures and enforces across first-party views, drawers/sheets, and components:
 *   1. Pinned chrome-to-content vertical ratio (>= 65% mobile, >= 75% desktop).
 *   2. Repeating list/suite/table/card row-height ceilings (<= 40px desktop,
 *      <= 56px mobile default), skipping intentionally expanded disclosures.
 *   3. Minimum visible repeating items above the unoccluded fold.
 *   4. Compact read-only badge/chip painted-height ceiling (<= 24px).
 *   5. Decoupled >= 44x44px coarse-pointer hit targets (unioning layout rect,
 *      transparent-border padding-box hit rings, and ::before/::after hit-slop
 *      clipped by overflow ancestors) with zero overlapping sibling hit boxes.
 *   6. Readable >= 11px (--imp-fs-2xs) font floor and WCAG AA text contrast.
 *   7. Proportional scaling across --imp-density (0.82..1.15), data-density
 *      presets, and --imp-text-scale (0.85..2.0).
 *   8. 0px horizontal overflow, CLS <= 0.01, unclipped :focus-visible rings,
 *      and forced-colors cleanliness on padding-box hit-ring controls.
 */

export interface DensityCdpEval {
  eval<T>(expression: string): Promise<T>;
  send?(method: string, params?: Record<string, unknown>): Promise<unknown>;
}

export interface DensityViewport {
  readonly name: 'm375' | 'm443' | 'd1440';
  readonly width: number;
  readonly height: number;
  readonly mobile: boolean;
}

export type DensityPresetName = 'compact' | 'default' | 'comfortable';

export const DENSITY_SCALE_PRESETS: Readonly<Record<DensityPresetName, number>> = Object.freeze({
  compact: 0.85,
  default: 1,
  comfortable: 1.15,
});

export const DENSITY_BUDGETS = Object.freeze({
  desktopRowMaxPx: 40,
  mobileRowMaxPx: 56,
  badgeTargetMinPx: 20,
  maxBadgeHeightPx: 24,
  desktopContentRatioMin: 0.75,
  mobileContentRatioMin: 0.65,
  coarseHitMinPx: 44,
  fontFloorPx: 11,
  contrastNormalMin: 4.5,
  contrastLargeMin: 3.0,
  maxOverflowPx: 0,
  maxCls: 0.01,
  minScaledContentRatio: 0.25,
  focusOutlineMinPx: 2,
  forcedColorsMaxBorderPx: 2,
});

export const DENSITY_VIEWPORTS: readonly DensityViewport[] = Object.freeze([
  Object.freeze({ name: 'm375', width: 375, height: 812, mobile: true }),
  Object.freeze({ name: 'm443', width: 443, height: 862, mobile: true }),
  Object.freeze({ name: 'd1440', width: 1440, height: 900, mobile: false }),
]);

export interface DensityAxes {
  readonly density: number;
  readonly textScale: number;
  readonly dataDensity?: string | null | undefined;
}

export interface ResolvedDensityScale {
  readonly density: number;
  readonly textScale: number;
  readonly densityRelax: number;
  readonly textRelax: number;
  readonly relaxFactor: number;
}

export interface RowGroupSpec {
  readonly label: string;
  readonly selector: string;
  readonly maxHeightPx?: number | undefined;
  readonly minAboveFold?: number | undefined;
  readonly skipExpanded?: boolean | undefined;
  readonly expandedSelector?: string | undefined;
  readonly allowEmpty?: boolean | undefined;
  readonly checkHitOverlap?: boolean | undefined;
}

export interface DensityAuditSpec {
  readonly name: string;
  readonly mobile: boolean;
  readonly scopeSelector: string;
  readonly frameSelector?: string | undefined;
  readonly scrollerSelector?: string | undefined;
  readonly contentSelector?: string | undefined;
  readonly contentStartSelector?: string | undefined;
  readonly chromeSelectors?: readonly string[] | undefined;
  readonly autoDetectPinnedChrome?: boolean | undefined;
  readonly minContentRatio?: number | undefined;
  readonly rowGroups?: readonly RowGroupSpec[] | undefined;
  readonly badgeSelector?: string | undefined;
  readonly maxBadgeHeightPx?: number | undefined;
  readonly checkHitTargets?: boolean | undefined;
  readonly hitScopeSelector?: string | undefined;
  readonly hitOverlapSelectors?: readonly string[] | undefined;
  readonly excludeHitSelector?: string | undefined;
  readonly checkFontFloor?: boolean | undefined;
  readonly excludeFontSelector?: string | undefined;
  readonly checkContrast?: boolean | undefined;
  readonly excludeContrastSelector?: string | undefined;
  readonly maxOverflowPx?: number | undefined;
  readonly maxCls?: number | undefined;
  readonly clsMode?: 'total' | 'sinceReset' | 'none' | undefined;
  readonly checkKickers?: boolean | undefined;
  readonly excludeKickerSelector?: string | undefined;
}

export interface RowSample {
  readonly selector: string;
  readonly height: number;
  readonly paintedHeight: number;
  readonly top: number;
  readonly bottom: number;
  readonly aboveFold: boolean;
  readonly fullyAboveFold: boolean;
}

export interface RowGroupMeasurement {
  readonly label: string;
  readonly selector: string;
  readonly totalVisible: number;
  readonly measured: number;
  readonly skippedExpanded: number;
  readonly aboveFold: number;
  readonly fullyAboveFold: number;
  readonly minHeight: number;
  readonly maxHeight: number;
  readonly samples: readonly RowSample[];
}

export interface BadgeMeasurement {
  readonly selector: string;
  readonly text: string;
  readonly height: number;
  readonly paintedHeight: number;
}

export interface HitTargetMeasurement {
  readonly selector: string;
  readonly text: string;
  readonly hitWidth: number;
  readonly hitHeight: number;
  readonly paintedWidth: number;
  readonly paintedHeight: number;
  readonly usedPseudo: boolean;
  readonly usedPaddingBox: boolean;
}

export interface HitOverlapMeasurement {
  readonly group: string;
  readonly a: string;
  readonly b: string;
  readonly overlapWidth: number;
  readonly overlapHeight: number;
}

export interface FontSample {
  readonly selector: string;
  readonly text: string;
  readonly fontSizePx: number;
}

export interface ContrastSample {
  readonly selector: string;
  readonly text: string;
  readonly ratio: number;
  readonly required: number;
  readonly fontSizePx: number;
  readonly fontWeight: number;
  readonly fg: string;
  readonly bg: string;
}

export interface ChromeBand {
  readonly selector: string;
  readonly top: number;
  readonly bottom: number;
  readonly height: number;
}

export interface HiddenLeakSample {
  readonly selector: string;
  readonly display: string;
}

export interface DensitySnapshot {
  readonly viewportWidth: number;
  readonly viewportHeight: number;
  readonly coarsePointer: boolean;
  readonly axes: DensityAxes;
  readonly frameTop: number;
  readonly frameBottom: number;
  readonly frameHeight: number;
  readonly contentTop: number;
  readonly contentBottom: number;
  readonly chromePx: number;
  readonly contentPx: number;
  readonly contentRatio: number;
  readonly chromeBands: readonly ChromeBand[];
  readonly docOverflowPx: number;
  readonly scrollerOverflowPx: number;
  readonly clsTotal: number;
  readonly clsSinceReset: number;
  readonly rowGroups: readonly RowGroupMeasurement[];
  readonly badgesChecked: number;
  readonly badges: readonly BadgeMeasurement[];
  readonly hitTargetsChecked: number;
  readonly smallHitTargets: readonly HitTargetMeasurement[];
  readonly decoupledHitTargets: number;
  readonly hitOverlaps: readonly HitOverlapMeasurement[];
  readonly textNodesChecked: number;
  readonly minFontSizePx: number | null;
  readonly tinyFonts: readonly FontSample[];
  readonly contrastChecked: number;
  readonly minContrastRatio: number | null;
  readonly lowContrast: readonly ContrastSample[];
  readonly kickers: readonly string[];
  readonly hiddenLeaks?: readonly HiddenLeakSample[] | undefined;
}

export type DensityViolationCode =
  | 'content_ratio'
  | 'row_empty'
  | 'row_height'
  | 'above_fold'
  | 'badge_height'
  | 'hit_target'
  | 'hit_overlap'
  | 'font_floor'
  | 'contrast'
  | 'overflow'
  | 'cls'
  | 'kicker'
  | 'hidden_leak';

export interface DensityViolation {
  readonly code: DensityViolationCode;
  readonly message: string;
  readonly actual: number;
  readonly limit: number;
  readonly detail?: string | undefined;
}

export interface DensityAuditReport {
  readonly name: string;
  readonly ok: boolean;
  readonly scale: ResolvedDensityScale;
  readonly thresholds: {
    readonly minContentRatio: number;
    readonly maxBadgeHeightPx: number;
    readonly fontFloorPx: number;
    readonly coarseHitMinPx: number;
    readonly maxOverflowPx: number;
    readonly maxCls: number;
  };
  readonly snapshot: DensitySnapshot;
  readonly violations: readonly DensityViolation[];
}

export interface FocusVisibleSample {
  readonly selector: string;
  readonly matchesFocusVisible: boolean;
  readonly outlineStyle: string;
  readonly outlineWidthPx: number;
  readonly outlineAlpha: number;
  readonly clippedBy: string | null;
  readonly ok: boolean;
}

export interface ForcedColorsSample {
  readonly selector: string;
  readonly backgroundClip: string;
  readonly borderWidths: readonly [number, number, number, number];
  readonly borderAlphas: readonly [number, number, number, number];
  readonly outlineStyle: string;
  readonly outlineWidthPx: number;
  readonly ok: boolean;
  readonly reason: string | null;
}

function isPresetName(value: string | null | undefined): value is DensityPresetName {
  return value === 'compact' || value === 'default' || value === 'comfortable';
}

export function resolveDensityScale(axes: DensityAxes): ResolvedDensityScale {
  const rawDensity = Number.isFinite(axes.density) && axes.density > 0 ? axes.density : 1;
  const rawText = Number.isFinite(axes.textScale) && axes.textScale > 0 ? axes.textScale : 1;
  const preset = isPresetName(axes.dataDensity) ? DENSITY_SCALE_PRESETS[axes.dataDensity] : null;
  const density = Math.abs(rawDensity - 1) < 0.001 && preset !== null ? preset : rawDensity;
  const densityRelax = Math.max(1, density);
  const textRelax = Math.max(1, rawText);
  return {
    density,
    textScale: rawText,
    densityRelax,
    textRelax,
    relaxFactor: densityRelax * textRelax,
  };
}

export function scalePixelCeiling(basePx: number, scale: ResolvedDensityScale): number {
  return Math.ceil(basePx * scale.relaxFactor);
}

export function scaleContentRatio(baseMinRatio: number, scale: ResolvedDensityScale): number {
  const chromeShare = Math.max(0, 1 - baseMinRatio);
  const scaled = 1 - chromeShare * scale.relaxFactor;
  return Math.max(DENSITY_BUDGETS.minScaledContentRatio, Number(scaled.toFixed(4)));
}

export function scaleMinAboveFold(baseMin: number, scale: ResolvedDensityScale): number {
  if (baseMin <= 0) return 0;
  return Math.max(1, Math.floor(baseMin / scale.relaxFactor));
}

export function scaleFontFloor(basePx: number, scale: ResolvedDensityScale): number {
  return Number((basePx * Math.min(1, Math.max(0.5, scale.textScale))).toFixed(2));
}

export const CLS_OBSERVER_INIT_JS = `(() => {
  if (window.__impDensityCls) return;
  const state = { total: 0, mark: 0 };
  try {
    const po = new PerformanceObserver((list) => {
      for (const entry of list.getEntries()) {
        if (!entry.hadRecentInput) state.total += entry.value;
      }
    });
    po.observe({ type: 'layout-shift', buffered: true });
  } catch { /* unsupported */ }
  window.__impDensityCls = {
    get total() { return state.total; },
    get sinceReset() { return Math.max(0, state.total - state.mark); },
    reset() { state.mark = state.total; },
  };
})();`;

export async function resetDensityCls(cdp: DensityCdpEval): Promise<void> {
  await cdp.eval<void>(`${CLS_OBSERVER_INIT_JS} window.__impDensityCls.reset();`);
}

export function evaluateDensitySnapshot(
  snapshot: DensitySnapshot,
  spec: DensityAuditSpec,
): DensityAuditReport {
  const scale = resolveDensityScale(snapshot.axes);
  const baseRatio = spec.minContentRatio
    ?? (spec.mobile ? DENSITY_BUDGETS.mobileContentRatioMin : DENSITY_BUDGETS.desktopContentRatioMin);
  const minContentRatio = scaleContentRatio(baseRatio, scale);
  const maxBadgeHeightPx = scalePixelCeiling(spec.maxBadgeHeightPx ?? DENSITY_BUDGETS.maxBadgeHeightPx, scale);
  const fontFloorPx = scaleFontFloor(DENSITY_BUDGETS.fontFloorPx, scale);
  const coarseHitMinPx = DENSITY_BUDGETS.coarseHitMinPx;
  const maxOverflowPx = spec.maxOverflowPx ?? DENSITY_BUDGETS.maxOverflowPx;
  const maxCls = spec.maxCls ?? DENSITY_BUDGETS.maxCls;
  const violations: DensityViolation[] = [];

  if (snapshot.contentRatio + 0.0005 < minContentRatio) {
    violations.push({
      code: 'content_ratio',
      message: `${spec.name}: content ratio ${snapshot.contentRatio.toFixed(3)} < ${minContentRatio.toFixed(3)} (chrome=${snapshot.chromePx}px, content=${snapshot.contentPx}px, frame=${snapshot.frameHeight}px)`,
      actual: snapshot.contentRatio,
      limit: minContentRatio,
      detail: snapshot.chromeBands.map((b) => `${b.selector}:${Math.round(b.height)}px`).join(', '),
    });
  }

  const groupSpecs = spec.rowGroups ?? [];
  for (let i = 0; i < groupSpecs.length; i++) {
    const gs = groupSpecs[i];
    const gm = snapshot.rowGroups[i];
    if (!gs || !gm) continue;
    if (gm.totalVisible === 0) {
      if (!gs.allowEmpty) {
        violations.push({
          code: 'row_empty',
          message: `${spec.name} [${gs.label}]: expected visible rows for ${gs.selector}, found 0`,
          actual: 0,
          limit: 1,
        });
      }
      continue;
    }
    const baseMax = gs.maxHeightPx
      ?? (spec.mobile ? DENSITY_BUDGETS.mobileRowMaxPx : DENSITY_BUDGETS.desktopRowMaxPx);
    const limitPx = scalePixelCeiling(baseMax, scale);
    const over = gm.samples.filter((s) => s.height > limitPx + 0.5);
    if (over.length > 0) {
      violations.push({
        code: 'row_height',
        message: `${spec.name} [${gs.label}]: ${over.length}/${gm.measured} row(s) exceed ${limitPx}px (max ${gm.maxHeight}px, base ${baseMax}px, scale ${scale.relaxFactor.toFixed(2)}x)`,
        actual: gm.maxHeight,
        limit: limitPx,
        detail: over.slice(0, 5).map((s) => `${s.selector}=${s.height}px`).join(', '),
      });
    }
    if (gs.minAboveFold !== undefined && gs.minAboveFold > 0) {
      const minFold = scaleMinAboveFold(gs.minAboveFold, scale);
      if (gm.aboveFold < minFold) {
        violations.push({
          code: 'above_fold',
          message: `${spec.name} [${gs.label}]: ${gm.aboveFold} visible above fold < ${minFold} (base ${gs.minAboveFold}, total ${gm.totalVisible})`,
          actual: gm.aboveFold,
          limit: minFold,
        });
      }
    }
  }

  const tallBadges = snapshot.badges.filter((b) => b.paintedHeight > maxBadgeHeightPx + 0.5);
  if (tallBadges.length > 0) {
    const worst = Math.max(...tallBadges.map((b) => b.paintedHeight));
    violations.push({
      code: 'badge_height',
      message: `${spec.name}: ${tallBadges.length}/${snapshot.badgesChecked} read-only badge(s) exceed ${maxBadgeHeightPx}px painted height (max ${worst}px)`,
      actual: worst,
      limit: maxBadgeHeightPx,
      detail: tallBadges.slice(0, 5).map((b) => `${b.selector}="${b.text}"(${b.paintedHeight}px)`).join(', '),
    });
  }

  if (spec.checkHitTargets ?? spec.mobile) {
    if (snapshot.smallHitTargets.length > 0) {
      const worst = Math.min(...snapshot.smallHitTargets.map((h) => Math.min(h.hitWidth, h.hitHeight)));
      violations.push({
        code: 'hit_target',
        message: `${spec.name}: ${snapshot.smallHitTargets.length}/${snapshot.hitTargetsChecked} coarse hit target(s) < ${coarseHitMinPx}x${coarseHitMinPx}px (min ${worst}px)`,
        actual: worst,
        limit: coarseHitMinPx,
        detail: snapshot.smallHitTargets
          .slice(0, 6)
          .map((h) => `${h.selector}="${h.text}"(${h.hitWidth}x${h.hitHeight})`)
          .join(', '),
      });
    }
    if (snapshot.hitOverlaps.length > 0) {
      const worst = Math.max(...snapshot.hitOverlaps.map((o) => Math.min(o.overlapWidth, o.overlapHeight)));
      violations.push({
        code: 'hit_overlap',
        message: `${spec.name}: ${snapshot.hitOverlaps.length} overlapping interactive hit box pair(s)`,
        actual: worst,
        limit: 0,
        detail: snapshot.hitOverlaps
          .slice(0, 5)
          .map((o) => `[${o.group}] ${o.a} <-> ${o.b} (${o.overlapWidth}x${o.overlapHeight})`)
          .join(', '),
      });
    }
  }

  if (spec.checkFontFloor !== false) {
    const tiny = snapshot.tinyFonts.filter((f) => f.fontSizePx + 0.25 < fontFloorPx);
    if (tiny.length > 0) {
      const worst = Math.min(...tiny.map((f) => f.fontSizePx));
      violations.push({
        code: 'font_floor',
        message: `${spec.name}: ${tiny.length} visible text node(s) below ${fontFloorPx}px font floor (min ${worst}px)`,
        actual: worst,
        limit: fontFloorPx,
        detail: tiny.slice(0, 5).map((f) => `${f.selector}="${f.text}"(${f.fontSizePx}px)`).join(', '),
      });
    }
  }

  if (spec.checkContrast !== false && snapshot.lowContrast.length > 0) {
    const worst = Math.min(...snapshot.lowContrast.map((c) => c.ratio));
    const first = snapshot.lowContrast[0];
    violations.push({
      code: 'contrast',
      message: `${spec.name}: ${snapshot.lowContrast.length}/${snapshot.contrastChecked} text node(s) below WCAG AA (min ${worst.toFixed(2)}:1)`,
      actual: worst,
      limit: first ? first.required : DENSITY_BUDGETS.contrastNormalMin,
      detail: snapshot.lowContrast
        .slice(0, 5)
        .map((c) => `${c.selector}="${c.text}"(${c.ratio.toFixed(2)}<${c.required})`)
        .join(', '),
    });
  }

  const worstOv = Math.max(snapshot.docOverflowPx, snapshot.scrollerOverflowPx);
  if (worstOv > maxOverflowPx) {
    violations.push({
      code: 'overflow',
      message: `${spec.name}: horizontal overflow doc=${snapshot.docOverflowPx}px scroller=${snapshot.scrollerOverflowPx}px (max ${maxOverflowPx}px)`,
      actual: worstOv,
      limit: maxOverflowPx,
    });
  }

  const clsMode = spec.clsMode ?? 'sinceReset';
  if (clsMode !== 'none') {
    const cls = clsMode === 'total' ? snapshot.clsTotal : snapshot.clsSinceReset;
    if (cls > maxCls) {
      violations.push({
        code: 'cls',
        message: `${spec.name}: CLS (${clsMode}) ${cls.toFixed(4)} > ${maxCls.toFixed(4)}`,
        actual: cls,
        limit: maxCls,
      });
    }
  }

  if (spec.checkKickers !== false && snapshot.kickers.length > 0) {
    violations.push({
      code: 'kicker',
      message: `${spec.name}: ${snapshot.kickers.length} visible decorative kicker/eyebrow element(s)`,
      actual: snapshot.kickers.length,
      limit: 0,
      detail: snapshot.kickers.slice(0, 5).join(', '),
    });
  }

  const hiddenLeaks = snapshot.hiddenLeaks ?? [];
  if (hiddenLeaks.length > 0) {
    violations.push({
      code: 'hidden_leak',
      message: `${spec.name}: ${hiddenLeaks.length} leaked [hidden] element(s) with computed display !== 'none'`,
      actual: hiddenLeaks.length,
      limit: 0,
      detail: hiddenLeaks.slice(0, 5).map((h) => `${h.selector}(display:${h.display})`).join(', '),
    });
  }

  return {
    name: spec.name,
    ok: violations.length === 0,
    scale,
    thresholds: {
      minContentRatio,
      maxBadgeHeightPx,
      fontFloorPx,
      coarseHitMinPx,
      maxOverflowPx,
      maxCls,
    },
    snapshot,
    violations,
  };
}

export function buildDensityProbeExpression(spec: DensityAuditSpec): string {
  const cfg = JSON.stringify({
    scopeSelector: spec.scopeSelector,
    frameSelector: spec.frameSelector ?? null,
    scrollerSelector: spec.scrollerSelector ?? null,
    contentSelector: spec.contentSelector ?? null,
    contentStartSelector: spec.contentStartSelector ?? null,
    chromeSelectors: spec.chromeSelectors ?? [],
    autoDetectPinnedChrome: spec.autoDetectPinnedChrome !== false,
    rowGroups: (spec.rowGroups ?? []).map((g) => ({
      label: g.label,
      selector: g.selector,
      skipExpanded: g.skipExpanded !== false,
      expandedSelector: g.expandedSelector ?? null,
      checkHitOverlap: g.checkHitOverlap !== false,
    })),
    badgeSelector: spec.badgeSelector ?? 'imp-badge:not([size="lg"]), [data-badge]',
    checkHitTargets: spec.checkHitTargets ?? spec.mobile,
    hitScopeSelector: spec.hitScopeSelector ?? spec.scopeSelector,
    hitOverlapSelectors: spec.hitOverlapSelectors ?? [],
    excludeHitSelector: spec.excludeHitSelector ?? null,
    coarseHitMinPx: DENSITY_BUDGETS.coarseHitMinPx,
    checkFontFloor: spec.checkFontFloor !== false,
    excludeFontSelector: spec.excludeFontSelector ?? null,
    fontFloorPx: DENSITY_BUDGETS.fontFloorPx,
    checkContrast: spec.checkContrast !== false,
    excludeContrastSelector: spec.excludeContrastSelector ?? null,
    contrastNormalMin: DENSITY_BUDGETS.contrastNormalMin,
    contrastLargeMin: DENSITY_BUDGETS.contrastLargeMin,
    checkKickers: spec.checkKickers !== false,
    excludeKickerSelector: spec.excludeKickerSelector ?? null,
  });

  return `(() => {
    const cfg = ${cfg};
    const round1 = (n) => Math.round(n * 10) / 10;
    const round2 = (n) => Math.round(n * 100) / 100;
    const root = document.documentElement;
    const rcs = getComputedStyle(root);
    const parseNum = (v, fb) => { const n = parseFloat(String(v || '').trim()); return Number.isFinite(n) && n > 0 ? n : fb; };
    const axes = {
      density: parseNum(rcs.getPropertyValue('--imp-density'), 1),
      textScale: parseNum(rcs.getPropertyValue('--imp-text-scale'), 1),
      dataDensity: root.getAttribute('data-density'),
    };
    const vw = window.innerWidth;
    const vh = window.innerHeight;
    const coarsePointer = Boolean(window.matchMedia && window.matchMedia('(any-pointer: coarse)').matches);

    const describe = (el) => {
      const tag = el.tagName.toLowerCase();
      const id = el.id ? '#' + el.id : '';
      const cls = typeof el.className === 'string'
        ? el.className.trim().split(/\\s+/).filter(Boolean).slice(0, 2).map((c) => '.' + c).join('')
        : '';
      const part = el.getAttribute('data-part');
      return tag + id + cls + (part ? '[data-part=' + part + ']' : '');
    };

    const isSrOnly = (el, cs, r) => {
      if (r.width <= 1.5 && r.height <= 1.5) return true;
      if (cs.clipPath && /inset\\(\\s*50%/.test(cs.clipPath)) return true;
      if (cs.clip && cs.clip !== 'auto' && /rect\\(0px,\\s*0px,\\s*0px,\\s*0px\\)/.test(cs.clip)) return true;
      return false;
    };

    const isVisible = (el) => {
      if (!(el instanceof Element)) return false;
      if (el.closest('[inert]')) return false;
      const closedDetails = el.closest('details:not([open])');
      if (closedDetails) {
        const sum = el.closest('summary');
        if (!sum || sum.parentElement !== closedDetails) return false;
      }
      for (let cur = el; cur && cur !== document.documentElement; cur = cur.parentElement) {
        const cs = getComputedStyle(cur);
        if (cs.display === 'none' || cs.visibility === 'hidden' || cs.visibility === 'collapse') return false;
        if (cs.contentVisibility === 'hidden') return false;
        if (parseFloat(cs.opacity) === 0) return false;
        if (cur.matches('[popover]:not(:popover-open), dialog:not([open])')) return false;
      }
      const r = el.getBoundingClientRect();
      if (r.width <= 0 || r.height <= 0) return false;
      const cs = getComputedStyle(el);
      return !isSrOnly(el, cs, r);
    };

    const canvas = document.createElement('canvas');
    canvas.width = 1;
    canvas.height = 1;
    const ctx = canvas.getContext('2d', { willReadFrequently: true });
    const colorCache = new Map();
    const parseRgba = (raw) => {
      if (!raw || raw === 'transparent') return [0, 0, 0, 0];
      const cached = colorCache.get(raw);
      if (cached) return cached;
      if (!ctx) return [0, 0, 0, 0];
      ctx.clearRect(0, 0, 1, 1);
      ctx.fillStyle = 'rgba(0,0,0,0)';
      ctx.fillStyle = raw;
      ctx.fillRect(0, 0, 1, 1);
      const d = ctx.getImageData(0, 0, 1, 1).data;
      const out = [d[0], d[1], d[2], d[3] / 255];
      colorCache.set(raw, out);
      return out;
    };
    const composite = (fg, bg) => {
      const a = fg[3] + bg[3] * (1 - fg[3]);
      if (a <= 0) return [0, 0, 0, 0];
      return [
        (fg[0] * fg[3] + bg[0] * bg[3] * (1 - fg[3])) / a,
        (fg[1] * fg[3] + bg[1] * bg[3] * (1 - fg[3])) / a,
        (fg[2] * fg[3] + bg[2] * bg[3] * (1 - fg[3])) / a,
        a,
      ];
    };
    const relLum = (rgba) => {
      const lin = (c) => { const s = c / 255; return s <= 0.04045 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4); };
      return 0.2126 * lin(rgba[0]) + 0.7152 * lin(rgba[1]) + 0.0722 * lin(rgba[2]);
    };
    const contrastOf = (fg, bg) => {
      const l1 = relLum(fg), l2 = relLum(bg);
      return (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
    };
    const effectiveBg = (el) => {
      const layers = [];
      for (let cur = el; cur; cur = cur.parentElement) {
        const bg = parseRgba(getComputedStyle(cur).backgroundColor);
        if (bg[3] > 0) layers.push(bg);
        if (bg[3] >= 0.995) break;
      }
      const isDark = root.dataset.scheme === 'dark' || rcs.colorScheme.includes('dark');
      let acc = isDark ? [24, 24, 28, 1] : [255, 255, 255, 1];
      for (let i = layers.length - 1; i >= 0; i--) acc = composite(layers[i], acc);
      return acc;
    };

    const paintedBox = (el, r, cs) => {
      if (cs.backgroundClip !== 'padding-box' && cs.backgroundClip !== 'content-box') {
        return { width: r.width, height: r.height, usedPaddingBox: false };
      }
      const side = (wProp, cProp) => {
        const w = parseFloat(cs[wProp]) || 0;
        if (w <= 1.5) return 0;
        return parseRgba(cs[cProp])[3] < 0.05 ? w : 0;
      };
      const bt = side('borderTopWidth', 'borderTopColor');
      const bb = side('borderBottomWidth', 'borderBottomColor');
      const bl = side('borderLeftWidth', 'borderLeftColor');
      const br = side('borderRightWidth', 'borderRightColor');
      return {
        width: Math.max(0, r.width - bl - br),
        height: Math.max(0, r.height - bt - bb),
        usedPaddingBox: (bt + bb + bl + br) > 0,
      };
    };

    const parseTranslate = (tr, w, h) => {
      if (!tr || tr === 'none') return [0, 0];
      const m2 = /^matrix\\(([^)]+)\\)$/.exec(tr);
      if (m2) {
        const p = m2[1].split(',').map(Number);
        return [p[4] || 0, p[5] || 0];
      }
      const m3 = /^matrix3d\\(([^)]+)\\)$/.exec(tr);
      if (m3) {
        const p = m3[1].split(',').map(Number);
        return [p[12] || 0, p[13] || 0];
      }
      const parts = tr.trim().split(/\\s+/);
      const px = (tok, ref) => tok.endsWith('%') ? (parseFloat(tok) / 100) * ref : (parseFloat(tok) || 0);
      return [px(parts[0] || '0', w), px(parts[1] || '0', h)];
    };

    const pseudoRect = (el, r, cs, which) => {
      const ps = getComputedStyle(el, which);
      if (!ps || ps.content === 'none' || ps.content === 'normal') return null;
      if (ps.display === 'none' || ps.visibility === 'hidden' || ps.pointerEvents === 'none') return null;
      if (ps.position !== 'absolute' && ps.position !== 'fixed') return null;
      const pw = parseFloat(ps.width);
      const ph = parseFloat(ps.height);
      if (!Number.isFinite(pw) || !Number.isFinite(ph) || pw <= 0 || ph <= 0) return null;
      let baseL = r.left + (parseFloat(cs.borderLeftWidth) || 0);
      let baseT = r.top + (parseFloat(cs.borderTopWidth) || 0);
      let baseR = r.right - (parseFloat(cs.borderRightWidth) || 0);
      let baseB = r.bottom - (parseFloat(cs.borderBottomWidth) || 0);
      const isCb = (s) => s.position !== 'static' || s.transform !== 'none' || s.filter !== 'none' || /\\b(layout|paint|strict|content)\\b/.test(s.contain);
      let cb = el;
      if (ps.position === 'fixed') {
        baseL = 0; baseT = 0; baseR = vw; baseB = vh;
        cb = null;
      } else if (!isCb(cs)) {
        cb = el.parentElement;
        while (cb && cb !== root && !isCb(getComputedStyle(cb))) cb = cb.parentElement;
        if (cb) {
          const cr = cb.getBoundingClientRect();
          const ccs = getComputedStyle(cb);
          baseL = cr.left + (parseFloat(ccs.borderLeftWidth) || 0);
          baseT = cr.top + (parseFloat(ccs.borderTopWidth) || 0);
          baseR = cr.right - (parseFloat(ccs.borderRightWidth) || 0);
          baseB = cr.bottom - (parseFloat(ccs.borderBottomWidth) || 0);
        }
      }
      const pl = parseFloat(ps.left), pr = parseFloat(ps.right);
      const pt = parseFloat(ps.top), pb = parseFloat(ps.bottom);
      const ml = parseFloat(ps.marginLeft) || 0, mt = parseFloat(ps.marginTop) || 0;
      const mr = parseFloat(ps.marginRight) || 0, mb = parseFloat(ps.marginBottom) || 0;
      const left0 = Number.isFinite(pl) ? baseL + pl + ml : (Number.isFinite(pr) ? baseR - pr - mr - pw : baseL);
      const top0 = Number.isFinite(pt) ? baseT + pt + mt : (Number.isFinite(pb) ? baseB - pb - mb - ph : baseT);
      const [tx1, ty1] = parseTranslate(ps.transform, pw, ph);
      const [tx2, ty2] = parseTranslate(ps.translate, pw, ph);
      let left = left0 + tx1 + tx2;
      let top = top0 + ty1 + ty2;
      let right = left + pw;
      let bottom = top + ph;
      let stopX = false, stopY = false;
      for (let cur = cb; cur && cur !== root && (!stopX || !stopY); cur = cur.parentElement) {
        const ocs = getComputedStyle(cur);
        if (/^(auto|scroll|overlay)$/.test(ocs.overflowX)) stopX = true;
        if (/^(auto|scroll|overlay)$/.test(ocs.overflowY)) stopY = true;
        const clipX = !stopX && /^(hidden|clip)$/.test(ocs.overflowX);
        const clipY = !stopY && /^(hidden|clip)$/.test(ocs.overflowY);
        if (clipX || clipY) {
          const cr = cur.getBoundingClientRect();
          if (clipX) { left = Math.max(left, cr.left); right = Math.min(right, cr.right); }
          if (clipY) { top = Math.max(top, cr.top); bottom = Math.min(bottom, cr.bottom); }
        }
      }
      if (right <= left || bottom <= top) return null;
      return { left, top, right, bottom };
    };

    const hitBoxOf = (el, includeDelegate = true) => {
      const r = el.getBoundingClientRect();
      const cs = getComputedStyle(el);
      let left = r.left, top = r.top, right = r.right, bottom = r.bottom;
      let usedPseudo = false;
      for (const which of ['::before', '::after']) {
        const pr = pseudoRect(el, r, cs, which);
        if (!pr) continue;
        if (pr.left < left - 0.5 || pr.top < top - 0.5 || pr.right > right + 0.5 || pr.bottom > bottom + 0.5) {
          usedPseudo = true;
        }
        left = Math.min(left, pr.left);
        top = Math.min(top, pr.top);
        right = Math.max(right, pr.right);
        bottom = Math.max(bottom, pr.bottom);
      }
      if (includeDelegate) {
        const parent = el.parentElement;
        if (el.getAttribute('data-part') === 'control' && parent && parent.matches('imp-input, imp-switch, imp-checkbox')) {
          const hr = parent.getBoundingClientRect();
          top = Math.min(top, hr.top);
          bottom = Math.max(bottom, hr.bottom);
          if (!parent.matches('imp-input')) {
            left = Math.min(left, hr.left);
            right = Math.max(right, hr.right);
          }
          if (hr.height > r.height + 0.5 || (!parent.matches('imp-input') && hr.width > r.width + 0.5)) {
            usedPseudo = true;
          }
        } else {
          const lbl = el.closest('label');
          if (lbl && lbl.control === el) {
            const lr = lbl.getBoundingClientRect();
            left = Math.min(left, lr.left);
            top = Math.min(top, lr.top);
            right = Math.max(right, lr.right);
            bottom = Math.max(bottom, lr.bottom);
          }
        }
      }
      const pb = paintedBox(el, r, cs);
      return {
        left, top, right, bottom,
        width: Math.max(0, right - left),
        height: Math.max(0, bottom - top),
        paintedWidth: pb.width,
        paintedHeight: pb.height,
        usedPseudo,
        usedPaddingBox: pb.usedPaddingBox,
      };
    };

    const scope = document.querySelector(cfg.scopeSelector);
    if (!scope) throw new Error('density_audit: missing scopeSelector ' + cfg.scopeSelector);
    const frameEl = cfg.frameSelector ? document.querySelector(cfg.frameSelector) : null;
    if (cfg.frameSelector && !frameEl) throw new Error('density_audit: missing frameSelector ' + cfg.frameSelector);
    const fr = frameEl ? frameEl.getBoundingClientRect() : { left: 0, top: 0, right: vw, bottom: vh, width: vw, height: vh };
    const frameTop = Math.max(0, fr.top);
    const frameBottom = Math.min(vh, fr.bottom);
    const frameHeight = Math.max(1, frameBottom - frameTop);
    const frameWidth = Math.max(1, fr.width);

    const seenChrome = new Set();
    const chromeBands = [];
    const addChrome = (el) => {
      if (!el || seenChrome.has(el) || el === frameEl || !isVisible(el)) return;
      const r = el.getBoundingClientRect();
      const top = Math.max(frameTop, r.top);
      const bottom = Math.min(frameBottom, r.bottom);
      if (bottom - top <= 0.5) return;
      seenChrome.add(el);
      chromeBands.push({ selector: describe(el), top: round1(top), bottom: round1(bottom), height: round1(bottom - top) });
    };
    for (const sel of cfg.chromeSelectors) {
      for (const el of document.querySelectorAll(sel)) addChrome(el);
    }
    if (cfg.autoDetectPinnedChrome) {
      const scForSticky = cfg.scrollerSelector ? document.querySelector(cfg.scrollerSelector) : null;
      const scScrollTop = scForSticky ? scForSticky.scrollTop : 0;
      for (const el of scope.querySelectorAll('*')) {
        if (seenChrome.has(el)) continue;
        const cs = getComputedStyle(el);
        if (cs.position !== 'sticky' && cs.position !== 'fixed') continue;
        if (!isVisible(el)) continue;
        if (cs.position === 'sticky' && el.hasAttribute('data-imp-sticky-head')) {
          if (el.dataset.impStickyStuck !== 'true' && scScrollTop <= 1) continue;
          if (el.dataset.impStickyStuck === 'false') continue;
        }
        const r = el.getBoundingClientRect();
        if (r.width < frameWidth * 0.5) continue;
        if (r.height >= frameHeight * 0.85) continue;
        const nearTop = r.top <= frameTop + frameHeight * 0.35;
        const nearBottom = r.bottom >= frameBottom - frameHeight * 0.25;
        if (nearTop || nearBottom) addChrome(el);
      }
    }
    const mergeIntervals = (bands) => {
      const sorted = bands.map((b) => [b.top, b.bottom]).sort((a, b) => a[0] - b[0]);
      const out = [];
      for (const [s, e] of sorted) {
        const last = out[out.length - 1];
        if (last && s <= last[1] + 0.5) last[1] = Math.max(last[1], e);
        else out.push([s, e]);
      }
      return out;
    };
    const merged = mergeIntervals(chromeBands);
    let contentTop = frameTop;
    let contentBottom = frameBottom;
    let usedContentBounds = false;
    if (cfg.contentSelector) {
      const ce = document.querySelector(cfg.contentSelector);
      if (ce && isVisible(ce)) {
        const cr = ce.getBoundingClientRect();
        contentTop = Math.max(frameTop, cr.top);
        contentBottom = Math.min(frameBottom, cr.bottom);
        usedContentBounds = true;
      }
    }
    if (cfg.contentStartSelector) {
      const csEl = document.querySelector(cfg.contentStartSelector);
      if (csEl && isVisible(csEl)) {
        contentTop = Math.max(contentTop, Math.min(frameBottom, csEl.getBoundingClientRect().top));
        usedContentBounds = true;
      }
    }
    const midY = (frameTop + frameBottom) / 2;
    for (const [s, e] of merged) {
      if (e <= midY && s <= contentTop + 2) contentTop = Math.max(contentTop, e);
      if (s >= midY && e >= contentBottom - 2) contentBottom = Math.min(contentBottom, s);
    }
    const chromeInFrame = merged.reduce((acc, [s, e]) => acc + (e - s), 0);
    const contentPx = usedContentBounds
      ? Math.max(0, contentBottom - contentTop)
      : Math.max(0, frameHeight - chromeInFrame);
    const chromePx = Math.max(0, frameHeight - contentPx);
    const contentRatio = Number((contentPx / frameHeight).toFixed(4));

    const scroller = cfg.scrollerSelector ? document.querySelector(cfg.scrollerSelector) : null;
    const docOverflowPx = Math.max(0, root.scrollWidth - root.clientWidth);
    const scrollerOverflowPx = scroller ? Math.max(0, scroller.scrollWidth - scroller.clientWidth) : 0;

    const isExpandedRow = (el, extraSel) => {
      if (el.matches('details[open], [data-expanded="true"], [data-expanded=""], [aria-expanded="true"], [data-open="true"]')) return true;
      if (extraSel && el.matches(extraSel)) return true;
      for (const p of el.querySelectorAll('[data-part="disclosure-panel"], details[open], [data-disclosure-open="true"]')) {
        if (isVisible(p)) return true;
      }
      return false;
    };

    const interSel = 'button, a[href], input:not([type="hidden"]), select, textarea, summary, [role="button"], [role="tab"], [role="menuitem"], [role="switch"], [role="checkbox"], [role="radio"]';
    const isActiveControl = (el) => {
      if (cfg.excludeHitSelector && el.matches(cfg.excludeHitSelector)) return false;
      if (el.matches(':disabled, [disabled], [aria-disabled="true"]')) return false;
      if (el.closest('[disabled], [aria-disabled="true"]')) return false;
      if (getComputedStyle(el).pointerEvents === 'none') return false;
      if (!isVisible(el)) return false;
      return true;
    };

    const hitOverlaps = [];
    const seenOverlap = new Set();
    const recordOverlaps = (container, label) => {
      const ctrls = [...container.querySelectorAll(interSel)].filter(isActiveControl);
      const boxes = ctrls.map((c) => ({ el: c, box: hitBoxOf(c, false) }));
      for (let i = 0; i < boxes.length; i++) {
        for (let j = i + 1; j < boxes.length; j++) {
          const a = boxes[i], b = boxes[j];
          if (a.el.contains(b.el) || b.el.contains(a.el)) continue;
          const ow = Math.min(a.box.right, b.box.right) - Math.max(a.box.left, b.box.left);
          const oh = Math.min(a.box.bottom, b.box.bottom) - Math.max(a.box.top, b.box.top);
          if (ow > 0.5 && oh > 0.5) {
            const key = label + ':' + describe(a.el) + ':' + describe(b.el);
            if (!seenOverlap.has(key)) {
              seenOverlap.add(key);
              hitOverlaps.push({ group: label, a: describe(a.el), b: describe(b.el), overlapWidth: round1(ow), overlapHeight: round1(oh) });
            }
          }
        }
      }
    };
    const rowGroups = cfg.rowGroups.map((g) => {
      const els = [...document.querySelectorAll(g.selector)].filter(isVisible);
      let skippedExpanded = 0;
      let aboveFold = 0;
      let fullyAboveFold = 0;
      const samples = [];
      for (const el of els) {
        const r = el.getBoundingClientRect();
        const ov = Math.min(r.bottom, contentBottom) - Math.max(r.top, contentTop);
        const isAbove = ov >= Math.min(r.height * 0.5, 24) && ov > 0;
        const isFull = r.top >= contentTop - 1 && r.bottom <= contentBottom + 1;
        if (isAbove) aboveFold++;
        if (isFull) fullyAboveFold++;
        if (g.skipExpanded && isExpandedRow(el, g.expandedSelector)) {
          skippedExpanded++;
          continue;
        }
        const pb = paintedBox(el, r, getComputedStyle(el));
        samples.push({
          selector: describe(el),
          height: round1(r.height),
          paintedHeight: round1(pb.height),
          top: round1(r.top),
          bottom: round1(r.bottom),
          aboveFold: isAbove,
          fullyAboveFold: isFull,
        });
        if (cfg.checkHitTargets && g.checkHitOverlap) recordOverlaps(el, g.label);
      }
      const heights = samples.map((s) => s.height);
      return {
        label: g.label,
        selector: g.selector,
        totalVisible: els.length,
        measured: samples.length,
        skippedExpanded,
        aboveFold,
        fullyAboveFold,
        minHeight: heights.length ? Math.min(...heights) : 0,
        maxHeight: heights.length ? Math.max(...heights) : 0,
        samples,
      };
    });

    if (cfg.checkHitTargets) {
      for (const osel of cfg.hitOverlapSelectors) {
        for (const box of document.querySelectorAll(osel)) {
          if (isVisible(box)) recordOverlaps(box, osel);
        }
      }
    }

    const badges = [];
    for (const el of scope.querySelectorAll(cfg.badgeSelector)) {
      if (el.matches(interSel) || !isVisible(el)) continue;
      const r = el.getBoundingClientRect();
      const pb = paintedBox(el, r, getComputedStyle(el));
      badges.push({
        selector: describe(el),
        text: (el.textContent || '').trim().slice(0, 32),
        height: round1(r.height),
        paintedHeight: round1(pb.height),
      });
    }

    let hitTargetsChecked = 0;
    let decoupledHitTargets = 0;
    const smallHitTargets = [];
    if (cfg.checkHitTargets) {
      const hitScope = document.querySelector(cfg.hitScopeSelector) || scope;
      const seenHit = new Set();
      for (const el of hitScope.querySelectorAll(interSel)) {
        if (!isActiveControl(el)) continue;
        if (el.tagName === 'A' && el.closest('imp-markdown, .imp-prose, p')) continue;
        const parentCtrl = el.parentElement ? el.parentElement.closest(interSel) : null;
        if (parentCtrl && isActiveControl(parentCtrl)) continue;
        const hb = hitBoxOf(el);
        hitTargetsChecked++;
        if (hb.usedPseudo || hb.usedPaddingBox) decoupledHitTargets++;
        if (hb.width + 0.5 < cfg.coarseHitMinPx || hb.height + 0.5 < cfg.coarseHitMinPx) {
          const desc = describe(el);
          const key = desc + ':' + Math.round(hb.width) + 'x' + Math.round(hb.height);
          if (!seenHit.has(key)) {
            seenHit.add(key);
            smallHitTargets.push({
              selector: desc,
              text: (el.getAttribute('aria-label') || el.textContent || '').trim().slice(0, 32),
              hitWidth: round1(hb.width),
              hitHeight: round1(hb.height),
              paintedWidth: round1(hb.paintedWidth),
              paintedHeight: round1(hb.paintedHeight),
              usedPseudo: hb.usedPseudo,
              usedPaddingBox: hb.usedPaddingBox,
            });
          }
        }
      }
    }

    let textNodesChecked = 0;
    let minFontSizePx = null;
    const tinyFonts = [];
    let contrastChecked = 0;
    let minContrastRatio = null;
    const lowContrast = [];
    if (cfg.checkFontFloor || cfg.checkContrast) {
      const walker = document.createTreeWalker(scope, NodeFilter.SHOW_TEXT);
      const seenFont = new Set();
      const seenContrast = new Set();
      const fontThreshold = cfg.fontFloorPx * Math.min(1, Math.max(0.5, axes.textScale));
      let node;
      while ((node = walker.nextNode())) {
        const txt = (node.nodeValue || '').trim();
        if (!txt) continue;
        const el = node.parentElement;
        if (!el || el.closest('svg, script, style, template, noscript, [aria-hidden="true"]')) continue;
        if (!isVisible(el)) continue;
        const cs = getComputedStyle(el);
        const fs = parseFloat(cs.fontSize) || 0;
        if (cfg.checkFontFloor && !(cfg.excludeFontSelector && el.closest(cfg.excludeFontSelector))) {
          textNodesChecked++;
          if (minFontSizePx === null || fs < minFontSizePx) minFontSizePx = round2(fs);
          if (fs + 0.25 < fontThreshold) {
            const key = describe(el) + ':' + round2(fs);
            if (!seenFont.has(key)) {
              seenFont.add(key);
              tinyFonts.push({ selector: describe(el), text: txt.slice(0, 32), fontSizePx: round2(fs) });
            }
          }
        }
        if (cfg.checkContrast && !(cfg.excludeContrastSelector && el.closest(cfg.excludeContrastSelector))) {
          if (el.closest(':disabled, [disabled], [aria-disabled="true"]')) continue;
          const fgRaw = parseRgba(cs.color);
          if (fgRaw[3] < 0.05) continue;
          const bg = effectiveBg(el);
          const fg = composite(fgRaw, bg);
          const ratio = contrastOf(fg, bg);
          const fw = parseInt(cs.fontWeight, 10) || 400;
          const isLarge = fs >= 24 || (fs >= 18.66 && fw >= 700);
          const required = isLarge ? cfg.contrastLargeMin : cfg.contrastNormalMin;
          contrastChecked++;
          if (minContrastRatio === null || ratio < minContrastRatio) minContrastRatio = round2(ratio);
          if (ratio + 0.01 < required) {
            const key = describe(el) + ':' + cs.color + ':' + bg.map(Math.round).join(',');
            if (!seenContrast.has(key)) {
              seenContrast.add(key);
              lowContrast.push({
                selector: describe(el),
                text: txt.slice(0, 32),
                ratio: round2(ratio),
                required,
                fontSizePx: round2(fs),
                fontWeight: fw,
                fg: 'rgb(' + fg.slice(0, 3).map(Math.round).join(',') + ')',
                bg: 'rgb(' + bg.slice(0, 3).map(Math.round).join(',') + ')',
              });
            }
          }
        }
      }
    }

    const kickers = [];
    if (cfg.checkKickers) {
      for (const el of scope.querySelectorAll('[class*="kicker" i], [class*="eyebrow" i]')) {
        if (cfg.excludeKickerSelector && el.matches(cfg.excludeKickerSelector)) continue;
        if (isVisible(el)) kickers.push(describe(el));
      }
    }

    const hiddenLeaks = [];
    const seenHiddenLeak = new Set();
    for (const el of scope.querySelectorAll('[hidden]:not([hidden="until-found" i])')) {
      const cs = getComputedStyle(el);
      if (cs.display === 'none') continue;
      let ancestorHidden = false;
      const closedDetails = el.closest('details:not([open])');
      if (closedDetails) {
        const sum = el.closest('summary');
        if (!sum || sum.parentElement !== closedDetails) ancestorHidden = true;
      }
      for (let cur = el.parentElement; !ancestorHidden && cur && cur !== document.documentElement; cur = cur.parentElement) {
        const pcs = getComputedStyle(cur);
        if (pcs.display === 'none' || pcs.contentVisibility === 'hidden') { ancestorHidden = true; break; }
        if (cur.matches('[popover]:not(:popover-open), dialog:not([open])')) { ancestorHidden = true; break; }
      }
      if (ancestorHidden) continue;
      const desc = describe(el);
      const key = desc + ':' + cs.display;
      if (!seenHiddenLeak.has(key)) {
        seenHiddenLeak.add(key);
        hiddenLeaks.push({ selector: desc, display: cs.display });
      }
    }

    const clsState = window.__impDensityCls;
    return {
      viewportWidth: vw,
      viewportHeight: vh,
      coarsePointer,
      axes,
      frameTop: round1(frameTop),
      frameBottom: round1(frameBottom),
      frameHeight: round1(frameHeight),
      contentTop: round1(contentTop),
      contentBottom: round1(contentBottom),
      chromePx: round1(chromePx),
      contentPx: round1(contentPx),
      contentRatio,
      chromeBands,
      docOverflowPx,
      scrollerOverflowPx,
      clsTotal: clsState ? Number(clsState.total.toFixed(5)) : 0,
      clsSinceReset: clsState ? Number(clsState.sinceReset.toFixed(5)) : 0,
      rowGroups,
      badgesChecked: badges.length,
      badges,
      hitTargetsChecked,
      smallHitTargets,
      decoupledHitTargets,
      hitOverlaps,
      textNodesChecked,
      minFontSizePx,
      tinyFonts,
      contrastChecked,
      minContrastRatio,
      lowContrast,
      kickers,
      hiddenLeaks,
    };
  })()`;
}

export async function auditLayoutDensity(
  cdp: DensityCdpEval,
  spec: DensityAuditSpec,
): Promise<DensityAuditReport> {
  const snapshot = await cdp.eval<DensitySnapshot>(buildDensityProbeExpression(spec));
  return evaluateDensitySnapshot(snapshot, spec);
}

export async function auditFocusVisible(
  cdp: DensityCdpEval,
  selectors: readonly string[],
): Promise<FocusVisibleSample[]> {
  const out: FocusVisibleSample[] = [];
  for (const sel of selectors) {
    const ready = await cdp.eval<boolean>(`(() => {
      const pick = (s) => [...document.querySelectorAll(s)].find((n) => {
        if (!(n instanceof HTMLElement) || n.closest('[hidden], [inert]')) return false;
        const cs = getComputedStyle(n);
        if (cs.display === 'none' || cs.visibility === 'hidden') return false;
        const r = n.getBoundingClientRect();
        return r.width > 0 && r.height > 0;
      });
      const el = pick(${JSON.stringify(sel)});
      if (!el || !el.parentElement) return false;
      el.scrollIntoView({ block: 'nearest', inline: 'nearest' });
      const prev = document.getElementById('__imp-density-focus-sentinel');
      if (prev) prev.remove();
      const s = document.createElement('span');
      s.id = '__imp-density-focus-sentinel';
      s.tabIndex = 0;
      s.style.cssText = 'position:fixed;left:0;top:0;width:1px;height:1px;opacity:0;pointer-events:none;';
      for (const old of document.querySelectorAll('[data-imp-density-focus-target]')) old.removeAttribute('data-imp-density-focus-target');
      el.dataset.impDensityFocusTarget = '1';
      // Place sentinel outside a wrapping custom element (e.g. <imp-chip>) so slot-forwarding observers do not swallow it.
      const host = el.parentElement.tagName.includes('-') && el.parentElement.parentElement && el.parentElement.firstElementChild === el
        ? el.parentElement
        : el;
      host.parentElement.insertBefore(s, host);
      s.focus({ preventScroll: true });
      return true;
    })()`);
    if (!ready) continue;
    if (cdp.send) {
      await cdp.send('Input.dispatchKeyEvent', {
        type: 'keyDown', key: 'Tab', code: 'Tab', windowsVirtualKeyCode: 9, nativeVirtualKeyCode: 9,
      });
      await cdp.send('Input.dispatchKeyEvent', {
        type: 'keyUp', key: 'Tab', code: 'Tab', windowsVirtualKeyCode: 9, nativeVirtualKeyCode: 9,
      });
    }
    const sample = await cdp.eval<FocusVisibleSample>(`(async () => {
      const sel = ${JSON.stringify(sel)};
      const minPx = ${DENSITY_BUDGETS.focusOutlineMinPx};
      const sentinel = document.getElementById('__imp-density-focus-sentinel');
      const el = document.querySelector('[data-imp-density-focus-target="1"]') ?? (sentinel ? sentinel.nextElementSibling : null) ?? document.querySelector(sel);
      if (el instanceof HTMLElement) delete el.dataset.impDensityFocusTarget;
      if (sentinel) sentinel.remove();
      if (document.activeElement !== el && el instanceof HTMLElement) el.focus({ focusVisible: true, preventScroll: true });
      await new Promise((r) => requestAnimationFrame(r));
      const canvas = document.createElement('canvas');
      canvas.width = 1; canvas.height = 1;
      const ctx = canvas.getContext('2d', { willReadFrequently: true });
      const alphaOf = (c) => {
        if (!ctx || !c || c === 'transparent') return 0;
        ctx.clearRect(0, 0, 1, 1);
        ctx.fillStyle = 'rgba(0,0,0,0)';
        ctx.fillStyle = c;
        ctx.fillRect(0, 0, 1, 1);
        return ctx.getImageData(0, 0, 1, 1).data[3] / 255;
      };
      const cs = getComputedStyle(el);
      const ow = cs.outlineStyle === 'none' ? 0 : (parseFloat(cs.outlineWidth) || 0);
      const oo = parseFloat(cs.outlineOffset) || 0;
      const oa = alphaOf(cs.outlineColor);
      const matches = el.matches(':focus-visible');
      const r = el.getBoundingClientRect();
      const pad = ow + oo;
      const ring = { left: r.left - pad, top: r.top - pad, right: r.right + pad, bottom: r.bottom + pad };
      let clippedBy = null;
      for (let cur = el.parentElement; cur && cur !== document.documentElement; cur = cur.parentElement) {
        const ocs = getComputedStyle(cur);
        const cr = cur.getBoundingClientRect();
        if (/^(hidden|clip)$/.test(ocs.overflowX) && (ring.left < cr.left - 0.5 || ring.right > cr.right + 0.5)) {
          clippedBy = cur.tagName.toLowerCase() + (cur.className ? '.' + String(cur.className).trim().split(/\\s+/)[0] : '');
          break;
        }
        if (/^(hidden|clip)$/.test(ocs.overflowY) && (ring.top < cr.top - 0.5 || ring.bottom > cr.bottom + 0.5)) {
          clippedBy = cur.tagName.toLowerCase() + (cur.className ? '.' + String(cur.className).trim().split(/\\s+/)[0] : '');
          break;
        }
      }
      const ok = matches && cs.outlineStyle !== 'none' && ow + 0.1 >= minPx && oa >= 0.5 && clippedBy === null;
      return {
        selector: sel,
        matchesFocusVisible: matches,
        outlineStyle: cs.outlineStyle,
        outlineWidthPx: Math.round(ow * 10) / 10,
        outlineAlpha: Math.round(oa * 100) / 100,
        clippedBy,
        ok,
      };
    })()`);
    out.push(sample);
  }
  return out;
}

export async function auditForcedColorsPaddingBox(
  cdp: DensityCdpEval,
  scopeSelector: string,
  controlSelector?: string,
): Promise<ForcedColorsSample[]> {
  const payload = JSON.stringify({
    scopeSelector,
    controlSelector: controlSelector ?? null,
    maxBorder: DENSITY_BUDGETS.forcedColorsMaxBorderPx,
  });
  return cdp.eval<ForcedColorsSample[]>(`(() => {
    const { scopeSelector, controlSelector, maxBorder } = ${payload};
    const scope = document.querySelector(scopeSelector);
    if (!scope) return [];
    const canvas = document.createElement('canvas');
    canvas.width = 1; canvas.height = 1;
    const ctx = canvas.getContext('2d', { willReadFrequently: true });
    const alphaOf = (c) => {
      if (!ctx || !c || c === 'transparent') return 0;
      ctx.clearRect(0, 0, 1, 1);
      ctx.fillStyle = 'rgba(0,0,0,0)';
      ctx.fillStyle = c;
      ctx.fillRect(0, 0, 1, 1);
      return Math.round((ctx.getImageData(0, 0, 1, 1).data[3] / 255) * 100) / 100;
    };
    const out = [];
    const query = controlSelector || 'button, a[href], [role="button"], [role="tab"]';
    for (const el of scope.querySelectorAll(query)) {
      const r = el.getBoundingClientRect();
      if (r.width <= 0 || r.height <= 0) continue;
      const cs = getComputedStyle(el);
      const bw = [cs.borderTopWidth, cs.borderRightWidth, cs.borderBottomWidth, cs.borderLeftWidth].map((v) => parseFloat(v) || 0);
      const ba = [cs.borderTopColor, cs.borderRightColor, cs.borderBottomColor, cs.borderLeftColor].map(alphaOf);
      const thickOpaque = bw.some((w, i) => w > maxBorder + 0.1 && ba[i] > 0.05);
      if (!controlSelector && cs.backgroundClip !== 'padding-box' && !thickOpaque) continue;
      const ow = cs.outlineStyle === 'none' ? 0 : (parseFloat(cs.outlineWidth) || 0);
      const hasVisibleBorder = bw.every((w, i) => w >= 1 && ba[i] > 0.5) || ow >= 1;
      const reason = thickOpaque
        ? 'thick opaque border in forced-colors (' + bw.join('/') + 'px)'
        : (!hasVisibleBorder ? 'missing visible 4-side border/outline in forced-colors (' + bw.join('/') + 'px)' : null);
      const cls = typeof el.className === 'string' ? el.className.trim().split(/\\s+/).slice(0, 2).join('.') : '';
      out.push({
        selector: el.tagName.toLowerCase() + (cls ? '.' + cls : ''),
        backgroundClip: cs.backgroundClip,
        borderWidths: bw,
        borderAlphas: ba,
        outlineStyle: cs.outlineStyle,
        outlineWidthPx: ow,
        ok: reason === null,
        reason,
      });
    }
    return out;
  })()`);
}
