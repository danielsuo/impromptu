/**
 * Deterministic verification suite for @imp/theme:
 *  (a) 100% sRGB gamut [0, 1] across all CSS & resolved tokens (0 channel clipping)
 *  (b) Alpha-composited WCAG 2.2 AA/AAA + 1.4.11 + APCA-W3 |Lc| + hierarchy & overlay gates
 *  (c) Machado 2009 protan/deutan/tritan dE_OK + semantic non-collision + seq/div scales
 *  (d) Exact 1:1 CSS --imp-* <-> ThemeTokenName parity + CSS purity/RTL/motion/layer audits
 *  (e) Strict literal-only ThemeManifest security/a11y gate + runtime API + bootstrap tests
 */

import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import {describe, it} from 'node:test';
import {fileURLToPath} from 'node:url';

import type * as ThemeModule from '../theme.ts';
import {
  BUILTIN_THEME_IDS,
  DENSITY_PRESETS,
  MAX_THEME_MANIFEST_BYTES,
  THEME_BOOTSTRAP_SCRIPT,
  THEME_COLOR_TOKENS,
  THEME_STORAGE_KEY,
  THEME_TOKEN_NAMES,
  applyTheme,
  bootstrapTheme,
  getResolvedTheme,
  getThemeBootstrapScript,
  getThemePrefs,
  getUserPrefs,
  listThemes,
  onThemeChange,
  registerTheme,
  resolveTheme,
  setTheme,
  setUserPrefs,
  validateThemeManifest,
  type ThemeColorToken,
  type ThemeManifest,
} from '../theme.ts';

const TEST_DIR = path.dirname(fileURLToPath(import.meta.url));
const THEME_DIR = path.resolve(TEST_DIR, '..');

// ── Independent reference color math (Ottosson OKLCH/OKLab, WCAG 2.2, APCA-W3 0.1.9, Machado 2009) ──

type V3 = readonly [number, number, number];
type M3 = readonly [V3, V3, V3];

const CVD: Readonly<Record<'protan' | 'deutan' | 'tritan', M3>> = {
  protan: [
    [0.152286, 1.052583, -0.204868],
    [0.114503, 0.786281, 0.099216],
    [-0.003882, -0.048116, 1.051998],
  ],
  deutan: [
    [0.367322, 0.860646, -0.227968],
    [0.280085, 0.672501, 0.047413],
    [-0.01182, 0.04294, 0.968881],
  ],
  tritan: [
    [1.255528, -0.076749, -0.178779],
    [-0.078411, 0.930809, 0.147602],
    [0.004733, 0.691367, 0.3039],
  ],
};

function lchToLab(l: number, c: number, h: number): V3 {
  const r = (h * Math.PI) / 180;
  return [l, c * Math.cos(r), c * Math.sin(r)];
}

function labToLin(lab: V3): V3 {
  const [L, a, b] = lab;
  const l = (L + 0.3963377774 * a + 0.2158037573 * b) ** 3;
  const m = (L - 0.1055613458 * a - 0.0638541728 * b) ** 3;
  const s = (L - 0.0894841775 * a - 1.291485548 * b) ** 3;
  return [
    4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s,
    -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s,
    -0.0041960863 * l - 0.7034186147 * m + 1.707614701 * s,
  ];
}

function linToLab(rgb: V3): V3 {
  const [r, g, b] = rgb;
  const l = Math.cbrt(0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b);
  const m = Math.cbrt(0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b);
  const s = Math.cbrt(0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b);
  return [
    0.2104542553 * l + 0.793617785 * m - 0.0040720468 * s,
    1.9779984951 * l - 2.428592205 * m + 0.4505937099 * s,
    0.0259040371 * l + 0.7827717662 * m - 0.808675766 * s,
  ];
}

function linToSrgb(x: number): number {
  const v = Math.min(1, Math.max(0, x));
  return v <= 0.0031308 ? 12.92 * v : 1.055 * v ** (1 / 2.4) - 0.055;
}

function srgbToLin(x: number): number {
  const v = Math.min(1, Math.max(0, x));
  return v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4;
}

function mixLab(a: V3, wa: number, b: V3): V3 {
  return [
    a[0] * wa + b[0] * (1 - wa),
    a[1] * wa + b[1] * (1 - wa),
    a[2] * wa + b[2] * (1 - wa),
  ];
}

function compositeOver(fg: V3, alpha: number, bg: V3): V3 {
  return [
    srgbToLin(linToSrgb(fg[0]) * alpha + linToSrgb(bg[0]) * (1 - alpha)),
    srgbToLin(linToSrgb(fg[1]) * alpha + linToSrgb(bg[1]) * (1 - alpha)),
    srgbToLin(linToSrgb(fg[2]) * alpha + linToSrgb(bg[2]) * (1 - alpha)),
  ];
}

function wcag(a: V3, b: V3): number {
  const ya = 0.2126 * a[0] + 0.7152 * a[1] + 0.0722 * a[2];
  const yb = 0.2126 * b[0] + 0.7152 * b[1] + 0.0722 * b[2];
  return (Math.max(ya, yb) + 0.05) / (Math.min(ya, yb) + 0.05);
}

function apcaLc(txt: V3, bg: V3): number {
  const yOf = (rgb: V3): number => {
    const s0 = Math.round(linToSrgb(rgb[0]) * 255) / 255;
    const s1 = Math.round(linToSrgb(rgb[1]) * 255) / 255;
    const s2 = Math.round(linToSrgb(rgb[2]) * 255) / 255;
    const y =
      0.2126729 * s0 ** 2.4 + 0.7151522 * s1 ** 2.4 + 0.072175 * s2 ** 2.4;
    return y > 0.022 ? y : y + (0.022 - y) ** 1.414;
  };
  const yt = yOf(txt);
  const yb = yOf(bg);
  if (Math.abs(yb - yt) < 0.0005) return 0;
  if (yb > yt) {
    const sapc = (yb ** 0.56 - yt ** 0.57) * 1.14;
    return sapc < 0.1 ? 0 : (sapc - 0.027) * 100;
  }
  const sapc = (yb ** 0.65 - yt ** 0.62) * 1.14;
  return sapc > -0.1 ? 0 : (sapc + 0.027) * 100;
}

function dEOk(a: V3, b: V3): number {
  return Math.hypot(a[0] - b[0], a[1] - b[1], a[2] - b[2]);
}

function cvdLab(lin: V3, m: M3): V3 {
  return linToLab([
    Math.min(
      1,
      Math.max(0, m[0][0] * lin[0] + m[0][1] * lin[1] + m[0][2] * lin[2]),
    ),
    Math.min(
      1,
      Math.max(0, m[1][0] * lin[0] + m[1][1] * lin[1] + m[1][2] * lin[2]),
    ),
    Math.min(
      1,
      Math.max(0, m[2][0] * lin[0] + m[2][1] * lin[1] + m[2][2] * lin[2]),
    ),
  ]);
}

function parseOklch(s: string): {
  l: number;
  c: number;
  h: number;
  a: number;
  lab: V3;
  lin: V3;
} {
  const m =
    /^oklch\(\s*([\d.]+)\s+([\d.]+)\s+([\d.]+)(?:\s*\/\s*([\d.]+))?\s*\)$/.exec(
      s.trim(),
    );
  assert.ok(m, `expected strict oklch() literal, got: ${s}`);
  const l = Number(m[1]);
  const c = Number(m[2]);
  const h = Number(m[3]);
  const a = m[4] !== undefined ? Number(m[4]) : 1;
  const lab = lchToLab(l, c, h);
  return {l, c, h, a, lab, lin: labToLin(lab)};
}

function parseHexToLab(hex: string): V3 {
  const m = /^#([0-9a-f]{6})$/.exec(hex);
  assert.ok(m, `expected 6-digit hex, got ${hex}`);
  const h = m[1]!;
  return linToLab([
    srgbToLin(Number(`0x${h.slice(0, 2)}`) / 255),
    srgbToLin(Number(`0x${h.slice(2, 4)}`) / 255),
    srgbToLin(Number(`0x${h.slice(4, 6)}`) / 255),
  ]);
}

function stripCssComments(css: string): string {
  return css.replace(/\/\*[\s\S]*?\*\//g, '');
}

function readCss(rel: string): string {
  return fs.readFileSync(path.join(THEME_DIR, rel), 'utf8');
}

function parseLightDarkDecls(
  blockCss: string,
): Map<string, {light: string; dark: string}> {
  const out = new Map<string, {light: string; dark: string}>();
  const declRe = /(--imp-[a-z0-9-]+)\s*:\s*([^;]+);/g;
  let m: RegExpExecArray | null;
  while ((m = declRe.exec(blockCss)) !== null) {
    const name = m[1]!;
    const val = m[2]!.trim().replace(/\s+/g, ' ');
    const ld =
      /^light-dark\(\s*(oklch\([^)]+\))\s*,\s*(oklch\([^)]+\))\s*\)$/.exec(val);
    if (ld) {
      out.set(name, {light: ld[1]!, dark: ld[2]!});
    } else {
      out.set(name, {light: val, dark: val});
    }
  }
  return out;
}

const CSS_FILES = [
  'layers.css',
  'index.css',
  'reset.css',
  'scales.css',
  'tokens.css',
  'base.css',
  'themes/default.css',
  'themes/warm-paper.css',
  'themes/terminal.css',
  'themes/terminal-one-dark.css',
] as const;

describe('@imp/theme — (a) strict sRGB gamut [0, 1]', () => {
  it('keeps 100% of oklch() literals across every CSS file strictly inside linear sRGB [0, 1]', () => {
    let count = 0;
    for (const rel of CSS_FILES) {
      const clean = stripCssComments(readCss(rel));
      const matches = clean.match(/oklch\([^)]+\)/g) ?? [];
      for (const lit of matches) {
        count++;
        const {lin} = parseOklch(lit);
        for (let ch = 0; ch < 3; ch++) {
          const v = lin[ch]!;
          assert.ok(
            v >= 0 && v <= 1,
            `${rel}: ${lit} channel ${ch} out of sRGB gamut (${v.toFixed(8)})`,
          );
        }
      }
    }
    assert.ok(
      count >= 300,
      `expected >= 300 verified oklch literals, checked ${count}`,
    );
  });

  it('keeps all 12 resolved palettes + derived soft/on-soft + seq/div scales in sRGB [0, 1]', () => {
    for (const id of BUILTIN_THEME_IDS) {
      for (const colorScheme of ['light', 'dark'] as const) {
        for (const contrast of ['normal', 'more'] as const) {
          applyTheme(id);
          const resolved = setUserPrefs({colorScheme, contrast});
          for (const tok of THEME_COLOR_TOKENS) {
            const o = resolved.oklch[tok];
            const lin = labToLin(lchToLab(o.l, o.c, o.h));
            for (const ch of lin) {
              assert.ok(
                ch >= -1e-4 && ch <= 1 + 1e-4,
                `${id}/${colorScheme}/${contrast} ${tok} out of gamut (${ch})`,
              );
            }
          }
          const s2 = lchToLab(
            resolved.oklch['--imp-surface-2'].l,
            resolved.oklch['--imp-surface-2'].c,
            resolved.oklch['--imp-surface-2'].h,
          );
          const fg = lchToLab(
            resolved.oklch['--imp-fg'].l,
            resolved.oklch['--imp-fg'].c,
            resolved.oklch['--imp-fg'].h,
          );
          const isHc = contrast === 'more';
          const onSoftW = isHc
            ? colorScheme === 'light'
              ? 0.72
              : 0.7
            : colorScheme === 'light'
              ? 0.62
              : 0.6;
          for (const st of [
            '--imp-accent',
            '--imp-ok',
            '--imp-warn',
            '--imp-danger',
            '--imp-info',
          ] as const) {
            const stLab = lchToLab(
              resolved.oklch[st].l,
              resolved.oklch[st].c,
              resolved.oklch[st].h,
            );
            const soft = labToLin(
              mixLab(stLab, colorScheme === 'light' ? 0.12 : 0.2, s2),
            );
            const onSoft = labToLin(mixLab(fg, onSoftW, stLab));
            for (const ch of [...soft, ...onSoft]) {
              assert.ok(
                ch >= -1e-4 && ch <= 1 + 1e-4,
                `${id}/${colorScheme}/${contrast} derived ${st} OOG`,
              );
            }
          }
          // Check unclamped linear sRGB [0, 1] across all 21 sequential and 21 diverging OKLab stops.
          const labOf = (k: ThemeColorToken): V3 =>
            lchToLab(
              resolved.oklch[k].l,
              resolved.oklch[k].c,
              resolved.oklch[k].h,
            );
          const seqLow = labOf('--imp-chart-seq-low');
          const seqMid = labOf('--imp-chart-seq-mid');
          const seqHigh = labOf('--imp-chart-seq-high');
          const divNeg = labOf('--imp-chart-div-neg');
          const divPos = labOf('--imp-chart-div-pos');
          const divZero =
            colorScheme === 'light'
              ? mixLab(s2, 0.6, labOf('--imp-surface-4'))
              : mixLab(labOf('--imp-surface-4'), 0.72, labOf('--imp-border'));
          for (let i = 0; i <= 20; i++) {
            const u = i / 20;
            const seqLab =
              u <= 0.5
                ? mixLab(seqMid, u * 2, seqLow)
                : mixLab(seqHigh, (u - 0.5) * 2, seqMid);
            for (const ch of labToLin(seqLab)) {
              assert.ok(
                ch >= -1e-4 && ch <= 1 + 1e-4,
                `${id}/${colorScheme}/${contrast} seq(${u}) OOG (${ch})`,
              );
            }
            const v = i / 10 - 1;
            const divLab =
              v < 0 ? mixLab(divNeg, -v, divZero) : mixLab(divPos, v, divZero);
            for (const ch of labToLin(divLab)) {
              assert.ok(
                ch >= -1e-4 && ch <= 1 + 1e-4,
                `${id}/${colorScheme}/${contrast} div(${v}) OOG (${ch})`,
              );
            }
            assert.match(resolved.sampleSequential(u), /^#[0-9a-f]{6}$/);
            assert.match(resolved.sampleDiverging(v), /^#[0-9a-f]{6}$/);
          }
        }
      }
    }
    setUserPrefs({colorScheme: 'system', contrast: 'system'});
    applyTheme('default');
  });
});

describe('@imp/theme — (b) WCAG 2.2 AA/AAA, WCAG 1.4.11, APCA-W3 |Lc| & hierarchy', () => {
  const ALL_SURFACES: readonly ThemeColorToken[] = [
    '--imp-bg',
    '--imp-surface-1',
    '--imp-surface-2',
    '--imp-surface-3',
    '--imp-surface-4',
    '--imp-surface-overlay',
  ];
  const MAIN_SURFACES: readonly ThemeColorToken[] = [
    '--imp-bg',
    '--imp-surface-1',
    '--imp-surface-2',
    '--imp-surface-3',
    '--imp-surface-overlay',
  ];
  const PRIMARY_SURFACES: readonly ThemeColorToken[] = [
    '--imp-bg',
    '--imp-surface-1',
    '--imp-surface-2',
  ];

  for (const id of BUILTIN_THEME_IDS) {
    for (const scheme of ['light', 'dark'] as const) {
      for (const contrast of ['normal', 'more'] as const) {
        it(`passes every text, UI, status, soft-badge & chart gate in ${id}/${scheme}/${contrast}`, () => {
          applyTheme(id);
          const t = setUserPrefs({colorScheme: scheme, contrast});
          const isHc = contrast === 'more';
          const labOf = (k: ThemeColorToken): V3 =>
            lchToLab(t.oklch[k].l, t.oklch[k].c, t.oklch[k].h);
          const linOf = (k: ThemeColorToken): V3 => labToLin(labOf(k));

          const fg = linOf('--imp-fg');
          const muted = linOf('--imp-fg-muted');
          const subtle = linOf('--imp-fg-subtle');
          const accent = linOf('--imp-accent');
          const accentFg = linOf('--imp-accent-fg');
          const accentText = linOf('--imp-accent-text');
          const border = linOf('--imp-border');
          const borderStrong = linOf('--imp-border-strong');

          for (const s of ALL_SURFACES) {
            const bg = linOf(s);
            assert.ok(wcag(fg, bg) >= (isHc ? 11.0 : 7.0), `fg/${s} WCAG`);
            assert.ok(
              Math.abs(apcaLc(fg, bg)) >= (isHc ? 90 : 75),
              `fg/${s} APCA`,
            );
            assert.ok(
              wcag(muted, bg) >= (isHc ? 7.0 : 4.5),
              `fg-muted/${s} WCAG`,
            );
            assert.ok(
              Math.abs(apcaLc(muted, bg)) >= (isHc ? 75 : 60),
              `fg-muted/${s} APCA`,
            );
          }

          // Exact clients/web/SPEC.md --imp-state-selected (OKLab mix of accent into surface-2:
          // 9%/16% normal, 6%/12% HC), plus surface-1..3/bg/overlay compositing guard.
          const s2Lab = labOf('--imp-surface-2');
          const fgLab = labOf('--imp-fg');
          const selRatio = isHc
            ? scheme === 'light'
              ? 0.06
              : 0.12
            : scheme === 'light'
              ? 0.09
              : 0.16;
          const stateSelected = labToLin(
            mixLab(labOf('--imp-accent'), selRatio, s2Lab),
          );
          assert.ok(
            wcag(fg, stateSelected) >= (isHc ? 11.0 : 7.0),
            'fg/state-selected WCAG',
          );
          assert.ok(
            Math.abs(apcaLc(fg, stateSelected)) >= (isHc ? 90 : 75),
            'fg/state-selected APCA',
          );

          const focusRing = isHc
            ? accent
            : labToLin(
                mixLab(linToLab(accent), 0.84, linToLab(linOf('--imp-surface-2'))),
              );
          for (const s of MAIN_SURFACES) {
            const bg = linOf(s);
            const selOver = compositeOver(accent, selRatio, bg);
            assert.ok(
              wcag(fg, selOver) >= (isHc ? 11.0 : 7.0),
              `fg/selected(${s}) WCAG`,
            );
            assert.ok(
              Math.abs(apcaLc(fg, selOver)) >= (isHc ? 90 : 75),
              `fg/selected(${s}) APCA`,
            );

            assert.ok(
              wcag(subtle, bg) >= (isHc ? 7.0 : 4.5),
              `fg-subtle/${s} WCAG`,
            );
            assert.ok(
              Math.abs(apcaLc(subtle, bg)) >= (isHc ? 75 : 60),
              `fg-subtle/${s} APCA`,
            );

            assert.ok(
              wcag(accentText, bg) >= (isHc ? 7.0 : 4.5),
              `accent-text/${s} WCAG`,
            );
            assert.ok(
              Math.abs(apcaLc(accentText, bg)) >= (isHc ? 75 : 60),
              `accent-text/${s} APCA`,
            );

            assert.ok(
              wcag(borderStrong, bg) >= (isHc ? 4.5 : 3.0),
              `border-strong/${s} 1.4.11`,
            );
            assert.ok(
              wcag(accent, bg) >= (isHc ? 4.5 : 3.0),
              `accent focus/${s} 1.4.11`,
            );
            assert.ok(
              wcag(focusRing, bg) >= (isHc ? 4.5 : 3.0),
              `focus-ring/${s} 1.4.11`,
            );
            if (isHc) {
              assert.ok(wcag(border, bg) >= 4.5, `HC border/${s} >= 4.5:1`);
            }
          }

          for (const s of PRIMARY_SURFACES) {
            const bg = linOf(s);
            assert.ok(
              Math.abs(apcaLc(borderStrong, bg)) >= (isHc ? 60 : 45),
              `border-strong/${s} APCA`,
            );
            assert.ok(
              Math.abs(apcaLc(accent, bg)) >= (isHc ? 60 : 45),
              `accent focus/${s} APCA`,
            );
          }

          assert.ok(
            wcag(accentFg, accent) >= (isHc ? 7.0 : 4.5),
            'accent-fg/accent WCAG',
          );
          assert.ok(
            Math.abs(apcaLc(accentFg, accent)) >= (isHc ? 75 : 60),
            'accent-fg/accent APCA',
          );

          const solidInk = labToLin(
            isHc
              ? scheme === 'light'
                ? lchToLab(1, 0, 0)
                : lchToLab(0, 0, 0)
              : scheme === 'light'
                ? lchToLab(0.995, 0, 0)
                : lchToLab(0.12, 0.004, 265),
          );
          const softW = scheme === 'light' ? 0.09 : 0.15;
          const onSoftW = isHc
            ? scheme === 'light'
              ? 0.72
              : 0.7
            : scheme === 'light'
              ? 0.62
              : 0.6;
          for (const st of [
            '--imp-accent',
            '--imp-ok',
            '--imp-warn',
            '--imp-danger',
            '--imp-info',
          ] as const) {
            const stLin = linOf(st);
            if (st !== '--imp-accent') {
              assert.ok(
                wcag(solidInk, stLin) >= (isHc ? 7.0 : 4.5),
                `solidInk/${st} WCAG`,
              );
              assert.ok(
                Math.abs(apcaLc(solidInk, stLin)) >= (isHc ? 75 : 60),
                `solidInk/${st} APCA`,
              );
              for (const s of PRIMARY_SURFACES) {
                const bg = linOf(s);
                assert.ok(
                  wcag(stLin, bg) >= (isHc ? 4.5 : 3.0),
                  `${st}/${s} 1.4.11`,
                );
                assert.ok(
                  Math.abs(apcaLc(stLin, bg)) >= (isHc ? 60 : 45),
                  `${st}/${s} APCA`,
                );
              }
            }
            const soft = labToLin(mixLab(labOf(st), softW, s2Lab));
            const onSoft = labToLin(mixLab(fgLab, onSoftW, labOf(st)));
            assert.ok(
              wcag(onSoft, soft) >= (isHc ? 7.0 : 4.5),
              `${st}-on-soft/${st}-soft WCAG`,
            );
            assert.ok(
              Math.abs(apcaLc(onSoft, soft)) >= (isHc ? 75 : 60),
              `${st}-on-soft/${st}-soft APCA`,
            );
          }

          for (let i = 1; i <= 8; i++) {
            const ck = `--imp-chart-${i}` as ThemeColorToken;
            for (const s of [
              '--imp-bg',
              '--imp-surface-1',
              '--imp-surface-2',
            ] as const) {
              assert.ok(
                wcag(linOf(ck), linOf(s)) >= (isHc ? 4.5 : 3.0),
                `${ck}/${s} 1.4.11`,
              );
              assert.ok(
                Math.abs(apcaLc(linOf(ck), linOf(s))) >= (isHc ? 60 : 45),
                `${ck}/${s} APCA`,
              );
            }
          }

          // border-strong must always out-contrast structural border (incl. light high-contrast).
          assert.ok(
            wcag(linOf('--imp-border-strong'), linOf('--imp-surface-2')) >
              wcag(linOf('--imp-border'), linOf('--imp-surface-2')),
            `${id}/${scheme}/${contrast}: --imp-border-strong must exceed --imp-border contrast`,
          );
        });
      }

      it(`preserves monotonic elevation, surface-overlay separation & fg hierarchy in ${id}/${scheme}`, () => {
        applyTheme(id);
        const t = setUserPrefs({colorScheme: scheme, contrast: 'normal'});
        const L = (k: ThemeColorToken): number => t.oklch[k].l;
        if (scheme === 'light') {
          const minStep = id === 'default' ? 0.0119 : 0.0299;
          assert.ok(L('--imp-surface-2') - L('--imp-surface-1') >= minStep);
          assert.ok(L('--imp-surface-1') - L('--imp-bg') >= minStep);
          assert.ok(L('--imp-bg') - L('--imp-surface-3') >= minStep);
          assert.ok(L('--imp-surface-3') - L('--imp-surface-4') >= minStep);
          assert.ok(L('--imp-fg-muted') - L('--imp-fg') >= 0.19);
          assert.ok(L('--imp-fg-subtle') - L('--imp-fg-muted') >= 0.055);
          if (id === 'warm-paper') {
            assert.ok(
              t.oklch['--imp-surface-2'].c > 0 && L('--imp-surface-2') < 1.0,
            );
          }
        } else {
          assert.ok(L('--imp-bg') < L('--imp-surface-1'));
          assert.ok(L('--imp-surface-1') < L('--imp-surface-2'));
          assert.ok(L('--imp-surface-2') < L('--imp-surface-3'));
          assert.ok(L('--imp-surface-3') < L('--imp-surface-4'));
          assert.ok(
            L('--imp-surface-overlay') - L('--imp-surface-2') >= 0.03,
            'dark overlay > s2',
          );
          assert.ok(
            L('--imp-surface-overlay') - L('--imp-surface-1') >= 0.07,
            'dark overlay > s1',
          );
          assert.ok(
            L('--imp-fg') - L('--imp-fg-muted') >= 0.09,
            'dark fg > fg-muted',
          );
          assert.ok(
            L('--imp-fg-muted') - L('--imp-fg-subtle') >= 0.058,
            'dark fg-muted > fg-subtle',
          );
        }
      });
    }
  }
});

describe('@imp/theme — (c) Machado 2009 CVD, semantic non-collision & continuous scales', () => {
  for (const id of BUILTIN_THEME_IDS) {
    for (const scheme of ['light', 'dark'] as const) {
      for (const contrast of ['normal', 'more'] as const) {
        it(`passes protan/deutan/tritan dE_OK & status separation in ${id}/${scheme}/${contrast}`, () => {
          applyTheme(id);
          const t = setUserPrefs({colorScheme: scheme, contrast});
          const isHc = contrast === 'more';
          const labOf = (k: ThemeColorToken): V3 =>
            lchToLab(t.oklch[k].l, t.oklch[k].c, t.oklch[k].h);
          const linOf = (k: ThemeColorToken): V3 => labToLin(labOf(k));

          for (let i = 1; i <= 8; i++) {
            const ci = `--imp-chart-${i}` as ThemeColorToken;
            for (let j = i + 1; j <= 8; j++) {
              const cj = `--imp-chart-${j}` as ThemeColorToken;
              const isQuartet = i <= 4 && j <= 4;
              const normFloor = isQuartet
                ? isHc
                  ? 0.16
                  : 0.17
                : isHc
                  ? 0.1
                  : 0.12;
              const cvdFloor = isQuartet
                ? isHc
                  ? 0.07
                  : 0.095
                : isHc
                  ? 0.055
                  : 0.07;
              const dn = dEOk(labOf(ci), labOf(cj));
              assert.ok(
                dn >= normFloor,
                `${id}/${scheme}/${contrast} ${ci} vs ${cj} normal dE_OK=${dn.toFixed(3)} < ${normFloor}`,
              );
              for (const [kind, mat] of Object.entries(CVD)) {
                const d = dEOk(cvdLab(linOf(ci), mat), cvdLab(linOf(cj), mat));
                assert.ok(
                  d >= cvdFloor,
                  `${id}/${scheme}/${contrast} ${ci} vs ${cj} ${kind} dE_OK=${d.toFixed(3)} < ${cvdFloor}`,
                );
              }
            }
            const statusFloor = i <= 4 && !isHc ? 0.12 : isHc ? 0.1 : 0.11;
            for (const st of [
              '--imp-danger',
              '--imp-warn',
              '--imp-ok',
            ] as const) {
              const d = dEOk(labOf(ci), labOf(st));
              assert.ok(
                d >= statusFloor,
                `${id}/${scheme}/${contrast} ${ci} collides with ${st} (dE_OK=${d.toFixed(3)} < ${statusFloor})`,
              );
            }
          }

          // Sequential: strictly monotonic lightness across 21 stops + vivid non-gray midpoint.
          const seqL = Array.from(
            {length: 21},
            (_, k) => parseHexToLab(t.sampleSequential(k / 20))[0],
          );
          assert.ok(
            Math.abs(seqL[20]! - seqL[0]!) >= 0.55,
            'sequential lightness span >= 0.55',
          );
          for (let k = 1; k < seqL.length; k++) {
            const diff =
              scheme === 'light'
                ? seqL[k - 1]! - seqL[k]!
                : seqL[k]! - seqL[k - 1]!;
            assert.ok(
              diff > 0.015,
              `sequential step ${k} non-monotonic (${diff.toFixed(4)})`,
            );
          }
          assert.ok(
            t.oklch['--imp-chart-seq-mid'].c >= 0.088,
            'sequential midpoint stays colorful',
          );

          // Diverging: CVD-safe poles (>= 0.14 per clients/web/SPEC.md), visible zero midpoint, symmetric V-shape.
          for (const [kind, mat] of Object.entries(CVD)) {
            const d = dEOk(
              cvdLab(linOf('--imp-chart-div-neg'), mat),
              cvdLab(linOf('--imp-chart-div-pos'), mat),
            );
            assert.ok(
              d >= 0.14,
              `${id}/${scheme}/${contrast} diverging poles ${kind} dE_OK=${d.toFixed(3)}`,
            );
          }
          const zeroL = parseHexToLab(t.sampleDiverging(0))[0];
          const negL = parseHexToLab(t.sampleDiverging(-1))[0];
          const posL = parseHexToLab(t.sampleDiverging(1))[0];
          assert.ok(
            Math.abs(zeroL - t.oklch['--imp-surface-2'].l) >=
              (isHc || (id === 'default' && scheme === 'light') ? 0.031 : 0.045),
            'div-zero visible on s2',
          );
          if (scheme === 'light') {
            assert.ok(
              zeroL > negL + 0.35 && zeroL > posL + 0.35,
              'light diverging V-shape',
            );
          } else {
            assert.ok(
              zeroL < negL - 0.3 && zeroL < posL - 0.3,
              'dark diverging V-shape',
            );
          }
        });
      }
    }
  }
});

describe('@imp/theme — (d) 1:1 CSS <-> ThemeTokenName parity & structural purity', () => {
  it('enforces exact 44-token 1:1 parity between tokens.css and THEME_TOKEN_NAMES', () => {
    assert.equal(THEME_TOKEN_NAMES.length, 44);
    assert.equal(new Set(THEME_TOKEN_NAMES).size, 44);
    assert.equal(THEME_COLOR_TOKENS.length, 32);

    const raw = readCss('tokens.css');
    const userOwnedIdx = raw.indexOf('USER-OWNED ACCESSIBILITY AXES');
    const derivedIdx = raw.indexOf('DERIVED TOKENS');
    assert.ok(
      userOwnedIdx > 0 && derivedIdx > userOwnedIdx,
      'tokens.css must delimit public, user-owned & derived sections',
    );
    const publicSection = stripCssComments(raw.slice(0, userOwnedIdx));
    const cssTokens = [
      ...publicSection.matchAll(/(--imp-[a-z0-9-]+)\s*:/g),
    ].map((m) => m[1]!);

    assert.equal(
      cssTokens.length,
      44,
      `expected 44 public CSS tokens, got ${cssTokens.length}`,
    );
    assert.deepEqual(cssTokens, [...THEME_TOKEN_NAMES]);

    // Lock 3-way 1:1 parity against canonical clients/web/SPEC.md table & ThemeTokenName union.
    const specPath = path.join(THEME_DIR, '..', 'SPEC.md');
    if (fs.existsSync(specPath)) {
      const spec = fs.readFileSync(specPath, 'utf8');
      const s2 = spec.slice(spec.indexOf('## 2.'), spec.indexOf('## 3.'));
      const specTableTokens = [
        ...s2.matchAll(/^\|\s*\d+\s*\|\s*`(--imp-[a-z0-9-]+)`\s*\|/gm),
      ].map((m) => m[1]!);
      const unionMatch = /export type ThemeTokenName =([\s\S]*?);/.exec(s2);
      assert.ok(unionMatch, 'clients/web/SPEC.md §2.3 must declare ThemeTokenName');
      const specUnionTokens = [
        ...unionMatch[1]!.matchAll(/'(--imp-[a-z0-9-]+)'/g),
      ].map((m) => m[1]!);
      assert.deepEqual(
        specTableTokens,
        [...THEME_TOKEN_NAMES],
        'clients/web/SPEC.md §2.2 table 1:1 parity',
      );
      assert.deepEqual(
        specUnionTokens,
        [...THEME_TOKEN_NAMES],
        'clients/web/SPEC.md §2.3 ThemeTokenName 1:1 parity',
      );
    }

    // Verify exact literal parity between tokens.css + themes/*.css and theme.ts palettes.
    const defaultCssDecls = parseLightDarkDecls(
      stripCssComments(readCss('themes/default.css')),
    );
    const defaultDecls = parseLightDarkDecls(publicSection);
    assert.deepEqual(
      [...defaultCssDecls.entries()],
      [...defaultDecls.entries()],
      'default.css === tokens.css',
    );
    const themeOverrides: Record<
      string,
      Map<string, {light: string; dark: string}>
    > = {
      default: new Map(),
      'warm-paper': parseLightDarkDecls(
        stripCssComments(readCss('themes/warm-paper.css')).split(
          "data-contrast='more'",
        )[0]!,
      ),
      terminal: parseLightDarkDecls(
        stripCssComments(readCss('themes/terminal.css')).split(
          "data-contrast='more'",
        )[0]!,
      ),
      'terminal-one-dark': parseLightDarkDecls(
        stripCssComments(readCss('themes/terminal-one-dark.css')).split(
          "data-contrast='more'",
        )[0]!,
      ),
    };

    for (const id of BUILTIN_THEME_IDS) {
      const ov = themeOverrides[id]!;
      for (const scheme of ['light', 'dark'] as const) {
        applyTheme(id);
        const resolved = setUserPrefs({
          colorScheme: scheme,
          contrast: 'normal',
        });
        for (const tok of THEME_COLOR_TOKENS) {
          const entry = ov.get(tok) ?? defaultDecls.get(tok);
          assert.ok(entry, `missing CSS token ${tok}`);
          const cssParsed = parseOklch(entry[scheme]);
          const tsOklch = resolved.oklch[tok];
          assert.ok(
            Math.abs(cssParsed.l - tsOklch.l) < 1e-6,
            `${id}/${scheme} ${tok} L drift`,
          );
          assert.ok(
            Math.abs(cssParsed.c - tsOklch.c) < 1e-6,
            `${id}/${scheme} ${tok} C drift`,
          );
          assert.ok(
            cssParsed.c === 0 || Math.abs(cssParsed.h - tsOklch.h) < 1e-6,
            `${id}/${scheme} ${tok} H drift`,
          );
          assert.ok(
            Math.abs(cssParsed.a - tsOklch.alpha) < 1e-6,
            `${id}/${scheme} ${tok} alpha drift`,
          );
        }
      }
    }

    // Verify both html[data-contrast='more'] and @media (prefers-contrast: more) blocks match each other and theme.ts 1:1.
    const hcIdx = raw.indexOf('ORTHOGONAL HIGH-CONTRAST MODIFIER');
    assert.ok(hcIdx > 0);
    const hcClean = stripCssComments(raw.slice(hcIdx));
    const hcFirstBlock = /html\[data-contrast='more'\][^{]*\{([^}]+)\}/.exec(
      hcClean,
    );
    const hcMediaBlock =
      /@media\s*\(prefers-contrast:\s*more\)\s*\{[^{]*\{([^}]+)\}/.exec(
        hcClean,
      );
    assert.ok(
      hcFirstBlock && hcMediaBlock,
      'expected both explicit and @media high-contrast blocks',
    );
    const hcDecls = parseLightDarkDecls(hcFirstBlock[1]!);
    const hcMediaDecls = parseLightDarkDecls(hcMediaBlock[1]!);
    assert.deepEqual(
      [...hcMediaDecls.entries()],
      [...hcDecls.entries()],
      '@media HC === [data-contrast=more]',
    );
    applyTheme('default');
    for (const scheme of ['light', 'dark'] as const) {
      const resolved = setUserPrefs({colorScheme: scheme, contrast: 'more'});
      for (const tok of THEME_COLOR_TOKENS) {
        const entry = hcDecls.get(tok);
        assert.ok(entry, `missing HC CSS token ${tok}`);
        const cssParsed = parseOklch(entry[scheme]);
        const tsOklch = resolved.oklch[tok];
        assert.ok(
          Math.abs(cssParsed.l - tsOklch.l) < 1e-6,
          `HC/${scheme} ${tok} L drift`,
        );
        assert.ok(
          Math.abs(cssParsed.c - tsOklch.c) < 1e-6,
          `HC/${scheme} ${tok} C drift`,
        );
        assert.ok(
          cssParsed.c === 0 || Math.abs(cssParsed.h - tsOklch.h) < 1e-6,
          `HC/${scheme} ${tok} H drift`,
        );
      }
    }
  });

  it('enforces @layer order, pure variable-only themes, logical properties, motion law & zero leaks', () => {
    const expectedLayer = '@layer reset, tokens, base, components, widgets;';
    assert.equal(stripCssComments(readCss('layers.css')).trim(), expectedLayer);
    assert.ok(
      stripCssComments(readCss('index.css')).trim().startsWith(expectedLayer),
    );

    const tokenSet = new Set<string>(THEME_TOKEN_NAMES);
    for (const name of BUILTIN_THEME_IDS) {
      const clean = stripCssComments(readCss(`themes/${name}.css`)).trim();
      assert.ok(
        clean.startsWith('@layer tokens'),
        `themes/${name}.css must live in @layer tokens`,
      );
      // Every selector must target only html[data-theme='<name>'] and every declaration must be a public ThemeTokenName.
      for (const rule of clean.matchAll(/([^{}@]+)\{([^{}]+)\}/g)) {
        const sel = rule[1]!.trim();
        assert.ok(
          sel.startsWith(`html[data-theme='${name}']`) && !sel.includes(' '),
          `themes/${name}.css has non-root/element selector "${sel}"`,
        );
        for (const m of rule[2]!.matchAll(/([a-zA-Z_-][a-zA-Z0-9_-]*)\s*:/g)) {
          const prop = m[1]!;
          assert.ok(
            tokenSet.has(prop),
            `themes/${name}.css declares non-token property "${prop}"`,
          );
        }
      }
    }

    const forbiddenPhysical =
      /(?:^|[;{]\s*)(?:margin|padding|border|inset)-(?:left|right|top|bottom)\s*:|(?:^|[;{]\s*)(?:left|right|top|bottom)\s*:|text-align\s*:\s*(?:left|right)\b/;
    const forbiddenColor = /#[0-9a-fA-F]{3,8}\b|\b(?:rgba?|hsla?)\s*\(/;
    const forbiddenEasing = /:\s*ease-in(?:-out)?\b/;
    const forbiddenDomain =
      /\b(?:slack|channel|thread|kanban|swarm|task-card|chat-room|impromptu-chat)\b/i;

    for (const rel of CSS_FILES) {
      const clean = stripCssComments(readCss(rel));
      assert.equal(
        forbiddenPhysical.test(clean),
        false,
        `${rel}: physical directional property`,
      );
      assert.equal(
        forbiddenColor.test(clean),
        false,
        `${rel}: raw hex/rgb/hsl color`,
      );
      assert.equal(
        forbiddenEasing.test(clean),
        false,
        `${rel}: forbidden ease-in/ease-in-out`,
      );
      assert.equal(
        forbiddenDomain.test(clean),
        false,
        `${rel}: domain vocabulary leak`,
      );
      assert.equal(/\burl\s*\(/i.test(clean), false, `${rel}: url() forbidden`);
      assert.equal(
        /transition\s*:\s*all\b/.test(clean),
        false,
        `${rel}: transition: all forbidden`,
      );
      // clients/web/SPEC.md (#10e): !important permitted solely in reduced-motion (incl. explicit
      // data-motion='reduce' override of inline --imp-motion-scale), forced-colors, and data-theme-switching.
      if (rel !== 'base.css' && rel !== 'reset.css') {
        const checked =
          rel === 'tokens.css'
            ? clean.replace(
                /(html:is\(\[data-motion='reduce'\],\s*\[data-motion='reduced'\]\)\s*\{\s*)--imp-motion-scale:\s*0\s*!important;/,
                '$1--imp-motion-scale: 0;',
              )
            : clean;
        assert.equal(
          checked.includes('!important'),
          false,
          `${rel}: !important forbidden`,
        );
      }
    }

    // Unlayered [hidden] cascade guard: must live outside all @layer blocks in base.css
    // (0 !important) so normal display rules in @layer components/@layer widgets never beat [hidden].
    const baseClean = stripCssComments(readCss('base.css'));
    const hiddenRuleRe =
      /\[hidden\]:not\(\[hidden=['"]until-found['"]\]\)\s*\{([^{}]*)\}/g;
    const baseHiddenMatches = [...baseClean.matchAll(hiddenRuleRe)];
    assert.ok(
      baseHiddenMatches.length >= 1,
      'base.css must declare [hidden]:not([hidden="until-found"]) { display: none; }',
    );
    const braceDepthAt = (css: string, offset: number): number => {
      let depth = 0;
      for (let i = 0; i < offset; i++) {
        if (css[i] === '{') depth++;
        else if (css[i] === '}') depth--;
      }
      return depth;
    };
    for (const m of baseHiddenMatches) {
      const depth = braceDepthAt(baseClean, m.index ?? 0);
      assert.equal(
        depth,
        0,
        `base.css [hidden] rule must be unlayered (brace depth 0, got ${depth})`,
      );
      assert.match(m[1]!, /\bdisplay\s*:\s*none\b/);
      assert.equal(
        m[1]!.includes('!important'),
        false,
        'unlayered [hidden] rule must not use !important',
      );
    }
    const bootCssPath = path.join(THEME_DIR, '..', 'dist', 'boot.css');
    const bootClean = stripCssComments(fs.readFileSync(bootCssPath, 'utf8'));
    const bootHiddenMatches = [...bootClean.matchAll(hiddenRuleRe)];
    assert.ok(
      bootHiddenMatches.some(
        (m) =>
          braceDepthAt(bootClean, m.index ?? 0) === 0 &&
          /\bdisplay\s*:\s*none\b/.test(m[1]!) &&
          !m[1]!.includes('!important'),
      ),
      'packed clients/web/dist/boot.css must ship an unlayered [hidden]:not([hidden="until-found"]){display:none} rule without !important',
    );

    // Frequency-tiered motion bounds (0ms instant, 120-160ms enter, 80-110ms exit, 32-stop zeta=1 spring) & integer line-heights.
    const scales = stripCssComments(readCss('scales.css'));
    assert.match(scales, /--_scale-duration-instant:\s*0ms;/);
    const fastMs = Number(
      /--_scale-duration-fast:\s*(\d+)ms;/.exec(scales)?.[1],
    );
    const normalMs = Number(
      /--_scale-duration-normal:\s*(\d+)ms;/.exec(scales)?.[1],
    );
    const exitMs = Number(
      /--_scale-duration-exit:\s*(\d+)ms;/.exec(scales)?.[1],
    );
    assert.ok(
      fastMs >= 110 && fastMs <= 150,
      `fast enter duration ${fastMs}ms in [110, 150]`,
    );
    assert.ok(
      normalMs >= 120 && normalMs <= 160 && fastMs <= normalMs,
      `normal enter ${normalMs}ms in [120, 160]`,
    );
    assert.ok(
      exitMs >= 80 && exitMs <= 100 && exitMs < fastMs,
      `exit ${exitMs}ms in [80, 100]`,
    );

    const springStops = /--_scale-spring-snappy:\s*linear\(([^)]+)\);/
      .exec(scales)?.[1]
      ?.split(',')
      .map((s) => Number(s.trim().split(/\s+/)[0]));
    assert.ok(
      springStops && springStops.length === 32,
      'expected 32-stop critically-damped spring',
    );
    assert.equal(springStops[0], 0);
    assert.equal(springStops[springStops.length - 1], 1);
    assert.ok(
      Math.max(...springStops) <= 1.002,
      'critically damped spring must not overshoot',
    );

    const tokensClean = stripCssComments(readCss('tokens.css'));
    assert.match(tokensClean, /--imp-lh-control:\s*round\(up,[^;]+,\s*2px\);/);
    assert.match(tokensClean, /--imp-lh-row:\s*round\(up,[^;]+,\s*2px\);/);
    assert.match(tokensClean, /--imp-radius-concentric:\s*max\(\s*0px,/);

    // Zero imports, zero any, zero unsafe DOM/network sinks in theme.ts.
    const themeTs = fs.readFileSync(path.join(THEME_DIR, 'theme.ts'), 'utf8');
    assert.equal(
      /^\s*import\s/m.test(themeTs),
      false,
      'theme.ts must have zero imports',
    );
    assert.equal(
      /:\s*any\b|\bas\s+any\b/.test(themeTs),
      false,
      'theme.ts must have zero any',
    );
    assert.equal(
      /\b(?:fetch|EventSource|WebSocket|innerHTML|outerHTML|eval)\b|document\.write|createElement\(\s*['"]style['"]|__IMP_/.test(
        themeTs,
      ),
      false,
      'theme.ts must have zero network, unsafe DOM, <style> injection, or __IMP_ globals',
    );
  });
});

describe('@imp/theme — (e) ThemeManifest strict validator, runtime API & zero-FOUC bootstrap', () => {
  const BASE_MANIFEST = {
    schemaVersion: 1 as const,
    id: 'nordic-slate',
    title: 'Nordic Slate',
    mode: 'both' as const,
  };

  it('rejects var(), url(), ;, {}, expression, injection, unknown keys, OOG, low-contrast & user-pref keys', () => {
    const badCases: ReadonlyArray<{
      label: string;
      input: unknown;
      code: string;
    }> = [
      {
        label: 'var() reference',
        input: {...BASE_MANIFEST, light: {'--imp-fg': 'var(--imp-accent)'}},
        code: 'E_UNSAFE_VALUE',
      },
      {
        label: 'var() cycle',
        input: {
          ...BASE_MANIFEST,
          light: {
            '--imp-bg': 'var(--imp-surface-1)',
            '--imp-surface-1': 'var(--imp-bg)',
          },
        },
        code: 'E_UNSAFE_VALUE',
      },
      {
        label: '__proto__ key injection in JSON token map',
        input:
          '{"schemaVersion":1,"id":"nordic-slate","title":"Nordic","mode":"both","light":{"__proto__":"oklch(0.5 0 0)"}}',
        code: 'E_UNKNOWN_TOKEN',
      },
      {
        label: 'url() exfiltration in color',
        input: {
          ...BASE_MANIFEST,
          light: {'--imp-bg': 'url(https://evil.example/p.png)'},
        },
        code: 'E_UNSAFE_VALUE',
      },
      {
        label: 'URL() exfiltration in font',
        input: {
          ...BASE_MANIFEST,
          shared: {
            '--imp-font-sans': 'URL(https://evil.example/f), sans-serif',
          },
        },
        code: 'E_UNSAFE_VALUE',
      },
      {
        label: 'semicolon declaration breakout',
        input: {
          ...BASE_MANIFEST,
          light: {'--imp-bg': 'oklch(0.94 0.008 250); color: red'},
        },
        code: 'E_UNSAFE_VALUE',
      },
      {
        label: 'brace rule injection',
        input: {
          ...BASE_MANIFEST,
          light: {'--imp-bg': 'oklch(0.94 0.008 250) } body { display: none'},
        },
        code: 'E_UNSAFE_VALUE',
      },
      {
        label: 'expression() call',
        input: {
          ...BASE_MANIFEST,
          shared: {'--imp-font-sans': 'expression(alert(1)), sans-serif'},
        },
        code: 'E_UNSAFE_VALUE',
      },
      {
        label: 'backslash CSS escape bypass',
        input: {
          ...BASE_MANIFEST,
          light: {'--imp-bg': 'u\\72l(https://evil.example/x)'},
        },
        code: 'E_UNSAFE_VALUE',
      },
      {
        label: '@import directive',
        input: {
          ...BASE_MANIFEST,
          light: {'--imp-bg': '@import "https://evil.example/a.css"'},
        },
        code: 'E_UNSAFE_VALUE',
      },
      {
        label: '!important escalation',
        input: {
          ...BASE_MANIFEST,
          light: {'--imp-bg': 'oklch(0.94 0.008 250) !important'},
        },
        code: 'E_UNSAFE_VALUE',
      },
      {
        label: '</style> breakout',
        input: {
          ...BASE_MANIFEST,
          shared: {'--imp-font-sans': '</style><script>, sans-serif'},
        },
        code: 'E_UNSAFE_VALUE',
      },
      {
        label: 'color-mix() non-literal',
        input: {
          ...BASE_MANIFEST,
          light: {'--imp-bg': 'color-mix(in oklab, #ffffff 50%, #000000)'},
        },
        code: 'E_UNSAFE_VALUE',
      },
      {
        label: 'light-dark() inside light map',
        input: {
          ...BASE_MANIFEST,
          light: {'--imp-bg': 'light-dark(#ffffff, #111111)'},
        },
        code: 'E_UNSAFE_VALUE',
      },
      {
        label: 'unknown token key',
        input: {...BASE_MANIFEST, light: {'--imp-made-up': 'oklch(0.5 0 0)'}},
        code: 'E_UNKNOWN_TOKEN',
      },
      {
        label: 'derived non-settable token key',
        input: {
          ...BASE_MANIFEST,
          light: {'--imp-accent-soft': 'oklch(0.92 0.02 250)'},
        },
        code: 'E_UNKNOWN_TOKEN',
      },
      {
        label: 'private scale token key',
        input: {...BASE_MANIFEST, shared: {'--_scale-space-2': '12px'}},
        code: 'E_UNKNOWN_TOKEN',
      },
      {
        label: '__proto__ key in JSON',
        input:
          '{"schemaVersion":1,"id":"proto-test","title":"Proto","mode":"both","light":{"__proto__":"#000000"}}',
        code: 'E_UNKNOWN_TOKEN',
      },
      {
        label: 'user-owned --imp-density in token map',
        input: {...BASE_MANIFEST, shared: {'--imp-density': '0.85'}},
        code: 'E_USER_OWNED_PREF',
      },
      {
        label: 'user-owned --imp-text-scale in token map',
        input: {...BASE_MANIFEST, light: {'--imp-text-scale': '0.9'}},
        code: 'E_USER_OWNED_PREF',
      },
      {
        label: 'user-owned --imp-motion-scale in token map',
        input: {...BASE_MANIFEST, dark: {'--imp-motion-scale': '0'}},
        code: 'E_USER_OWNED_PREF',
      },
      {
        label: 'user-owned --imp-contrast in token map',
        input: {...BASE_MANIFEST, shared: {'--imp-contrast': 'more'}},
        code: 'E_USER_OWNED_PREF',
      },
      {
        label: 'user-owned top-level density/textScale/motionScale/contrast',
        input: {
          ...BASE_MANIFEST,
          density: 0.85,
          textScale: 1.2,
          motionScale: 0,
          contrast: 'more',
        },
        code: 'E_USER_OWNED_PREF',
      },
      {
        label: 'out-of-gamut OKLCH color',
        input: {
          ...BASE_MANIFEST,
          light: {'--imp-info': 'oklch(0.480 0.145 235)'},
        },
        code: 'E_OUT_OF_GAMUT',
      },
      {
        label: 'low-contrast body text',
        input: {
          ...BASE_MANIFEST,
          light: {'--imp-fg': 'oklch(0.550 0.010 250)'},
        },
        code: 'E_CONTRAST_AA',
      },
      {
        label: 'low-contrast muted text',
        input: {
          ...BASE_MANIFEST,
          dark: {'--imp-fg-muted': 'oklch(0.520 0.010 250)'},
        },
        code: 'E_CONTRAST_AA',
      },
      {
        label: 'low-contrast resting control border (< 3:1)',
        input: {
          ...BASE_MANIFEST,
          light: {'--imp-border-strong': 'oklch(0.750 0.010 250)'},
        },
        code: 'E_CONTRAST_UI',
      },
      {
        label: 'low-contrast accent focus ring (< 3:1)',
        input: {
          ...BASE_MANIFEST,
          light: {'--imp-accent': 'oklch(0.760 0.070 250)'},
        },
        code: 'E_CONTRAST_UI',
      },
      {
        label: 'chart-1 semantic collision with danger',
        input: {
          ...BASE_MANIFEST,
          light: {'--imp-chart-1': 'oklch(0.485 0.175 27)'},
        },
        code: 'E_CVD_PAIR',
      },
      {
        label: 'pure ease-in interactive easing',
        input: {
          ...BASE_MANIFEST,
          shared: {'--imp-ease-standard': 'cubic-bezier(0.42, 0, 1, 1)'},
        },
        code: 'E_SYNTAX',
      },
      {
        label: 'font stack without generic fallback',
        input: {
          ...BASE_MANIFEST,
          shared: {'--imp-font-sans': 'Inter, Helvetica'},
        },
        code: 'E_SYNTAX',
      },
      {
        label: 'invalid theme id with CSS injection',
        input: {...BASE_MANIFEST, id: "evil']{color:red}"},
        code: 'E_SYNTAX',
      },
      {
        label: 'oversized > 16 KiB manifest',
        input: JSON.stringify({
          ...BASE_MANIFEST,
          description: 'x'.repeat(MAX_THEME_MANIFEST_BYTES),
        }),
        code: 'E_SYNTAX',
      },
    ];

    for (const c of badCases) {
      const res = validateThemeManifest(c.input);
      assert.equal(res.ok, false, `expected rejection for: ${c.label}`);
      assert.ok(
        res.diagnostics.some(
          (d) => d.code === c.code && d.severity === 'error',
        ),
        `${c.label}: expected ${c.code}, got ${JSON.stringify(res.diagnostics)}`,
      );
    }

    // Cannot overwrite built-in themes.
    const overwrite = registerTheme({...BASE_MANIFEST, id: 'default'});
    assert.ok(overwrite.some((d) => d.severity === 'error'));
  });

  it('registers & applies valid custom themes, preserves user prefs, and tears down onThemeChange via AbortSignal', () => {
    const custom: ThemeManifest = {
      schemaVersion: 1,
      id: 'indigo-ink',
      title: 'Indigo Ink',
      description: 'Deep indigo operational accent.',
      mode: 'both',
      light: {
        '--imp-accent': 'oklch(0.455 0.175 276)',
        '--imp-accent-fg': 'oklch(0.995 0.002 276)',
        '--imp-accent-text': 'oklch(0.435 0.168 276)',
      },
      dark: {
        '--imp-accent': 'oklch(0.785 0.105 276)',
        '--imp-accent-fg': 'oklch(0.140 0.014 276)',
        '--imp-accent-text': 'oklch(0.800 0.098 276)',
      },
      shared: {
        '--imp-font-sans': "'IBM Plex Sans', system-ui, sans-serif",
        '--imp-measure': '68ch',
        '--imp-radius-md': '8px',
        '--imp-ease-standard': 'cubic-bezier(0.2, 0, 0, 1)',
      },
    };

    const valid = validateThemeManifest(custom);
    assert.equal(valid.ok, true, JSON.stringify(valid.diagnostics));

    setUserPrefs({
      density: DENSITY_PRESETS.compact,
      textScale: 1.3,
      motionScale: 4,
      contrast: 'normal',
      colorScheme: 'dark',
    });

    const events: string[] = [];
    const ac = new AbortController();
    onThemeChange(
      (t) => events.push(`${t.id}:${t.scheme}:${t.contrast}:${t.revision}`),
      {
        signal: ac.signal,
        immediate: true,
      },
    );
    assert.equal(events.length, 1);

    const applied = applyTheme(custom);
    assert.equal(applied.id, 'indigo-ink');
    assert.equal(applied.scheme, 'dark');
    assert.equal(applied.density, 0.85);
    assert.equal(applied.textScale, 1.3);
    assert.equal(applied.motionScale, 4);
    assert.equal(applied.reducedMotion, false);
    assert.equal(applied.fontSans, "'IBM Plex Sans', system-ui, sans-serif");
    assert.equal(applied.chart.length, 8);
    assert.ok(applied.colors['--imp-scrim'].startsWith('rgba('));
    assert.ok(listThemes().some((s) => s.id === 'indigo-ink'));

    // Switching themes never resets user-owned accessibility preferences.
    applyTheme('warm-paper');
    applyTheme('terminal');
    assert.deepEqual(getUserPrefs(), {
      density: 0.85,
      textScale: 1.3,
      motionScale: 4,
      contrast: 'normal',
      colorScheme: 'dark',
    });

    // Idempotent no-op does not spam subscribers.
    const countBefore = events.length;
    applyTheme('terminal');
    setUserPrefs({density: 0.85});
    assert.equal(events.length, countBefore);

    // Clamping at boundaries & NaN rejection.
    setUserPrefs({density: 0.2, textScale: 5.0, motionScale: -3});
    assert.equal(getUserPrefs().density, 0.8);
    assert.equal(getUserPrefs().textScale, 2.0);
    assert.equal(getUserPrefs().motionScale, 0);
    assert.equal(getResolvedTheme().reducedMotion, true);
    assert.equal(getThemePrefs().reducedMotion, true);
    assert.throws(() => setUserPrefs({density: Number.NaN}), TypeError);

    // AbortSignal stops future callbacks cleanly.
    const preAbort = events.length;
    ac.abort();
    setTheme({
      theme: 'default',
      scheme: 'light',
      contrast: 'more',
      density: 1,
      textScale: 1,
      reducedMotion: 'system',
    });
    assert.equal(events.length, preAbort);

    // Pre-aborted signal never invokes immediate callback.
    let called = false;
    onThemeChange(
      () => {
        called = true;
      },
      {signal: ac.signal, immediate: true},
    );
    assert.equal(called, false);

    assert.equal(resolveTheme().contrast, 'more');
    setUserPrefs({
      colorScheme: 'system',
      contrast: 'system',
      motionScale: 'system',
    });

    // Accepts DEFAULT_FONT_SANS (-apple-system), rejects --custom-prop font, rejects non-contiguous
    // shadows, rejects scheme/data-contrast/data-motion as E_USER_OWNED_PREF, and normalizes '0' -> '0px'.
    const normalized = validateThemeManifest({
      schemaVersion: 1,
      id: 'zero-radius',
      title: 'Zero Radius',
      mode: 'both',
      shared: {
        '--imp-font-sans':
          "ui-sans-serif, system-ui, -apple-system, 'Segoe UI', sans-serif",
        '--imp-radius-sm': '0',
        '--imp-radius-md': '0',
        '--imp-radius-lg': '0',
      },
    });
    assert.equal(normalized.ok, true, JSON.stringify(normalized.diagnostics));
    if (normalized.ok) {
      assert.equal(normalized.manifest.shared?.['--imp-radius-sm'], '0px');
      assert.equal(normalized.manifest.shared?.['--imp-radius-md'], '0px');
      assert.equal(normalized.manifest.shared?.['--imp-radius-lg'], '0px');
    }
    const dashDashFont = validateThemeManifest({
      schemaVersion: 1,
      id: 'bad-font',
      title: 'Bad Font',
      mode: 'both',
      shared: {'--imp-font-sans': '--injected, sans-serif'},
    });
    assert.equal(dashDashFont.ok, false);
    const badShadow = validateThemeManifest({
      schemaVersion: 1,
      id: 'bad-shadow',
      title: 'Bad Shadow',
      mode: 'both',
      shared: {'--imp-shadow-1': '1px inset 2px #000000'},
    });
    assert.equal(badShadow.ok, false);
    assert.ok(badShadow.diagnostics.some((d) => d.code === 'E_SYNTAX'));
    for (const key of [
      'scheme',
      'data-scheme',
      'data-contrast',
      'data-motion',
    ]) {
      const r = validateThemeManifest({
        schemaVersion: 1,
        id: 'user-key',
        title: 'User Key',
        mode: 'both',
        [key]: 'dark',
      });
      assert.equal(r.ok, false);
      assert.ok(
        r.diagnostics.some((d) => d.code === 'E_USER_OWNED_PREF'),
        `${key} -> E_USER_OWNED_PREF`,
      );
    }
  });

  it('notifies onThemeChange on OS matchMedia flip before any prior getResolvedTheme/setTheme call', async () => {
    const prevMatchMedia = globalThis.matchMedia;
    let dark = false;
    let moreContrast = false;
    const changeHandlers = new Map<string, Set<() => void>>();
    Object.defineProperty(globalThis, 'matchMedia', {
      configurable: true,
      writable: true,
      value: (query: string) => {
        let set = changeHandlers.get(query);
        if (!set) {
          set = new Set();
          changeHandlers.set(query, set);
        }
        return {
          media: query,
          get matches() {
            if (query === '(prefers-color-scheme: dark)') return dark;
            if (query === '(prefers-contrast: more)') return moreContrast;
            return false;
          },
          addEventListener: (_ev: string, cb: () => void) => set!.add(cb),
          removeEventListener: (_ev: string, cb: () => void) => set!.delete(cb),
        };
      },
    });
    try {
      const fresh: typeof ThemeModule = (await import(
        `../theme.ts?fresh=${Date.now()}`
      )) as typeof ThemeModule;
      const seen: string[] = [];
      const unsub = fresh.onThemeChange((snap) =>
        seen.push(`${snap.id}:${snap.scheme}:${snap.contrast}:${snap.revision}`),
      );
      assert.deepEqual(seen, []);
      moreContrast = true;
      for (const cb of changeHandlers.get('(prefers-contrast: more)') ?? []) {
        cb();
      }
      assert.deepEqual(seen, ['terminal-one-dark:dark:more:1']);
      unsub();

      // Explicit stored scheme='system' still tracks OS prefers-color-scheme flips immediately.
      const prevStorage = globalThis.localStorage;
      Object.defineProperty(globalThis, 'localStorage', {
        configurable: true,
        value: {
          getItem: () => JSON.stringify({theme: 'default', scheme: 'system'}),
          setItem: () => {},
          removeItem: () => {},
        },
      });
      try {
        const freshSys: typeof ThemeModule = (await import(
          `../theme.ts?fresh_sys=${Date.now()}`
        )) as typeof ThemeModule;
        const sysSeen: string[] = [];
        const unsubSys = freshSys.onThemeChange((snap) =>
          sysSeen.push(`${snap.scheme}:${snap.revision}`),
        );
        dark = true;
        for (const cb of changeHandlers.get('(prefers-color-scheme: dark)') ?? []) {
          cb();
        }
        assert.deepEqual(sysSeen, ['dark:1']);
        unsubSys();
      } finally {
        Object.defineProperty(globalThis, 'localStorage', {
          configurable: true,
          value: prevStorage,
        });
      }
    } finally {
      Object.defineProperty(globalThis, 'matchMedia', {
        configurable: true,
        writable: true,
        value: prevMatchMedia,
      });
    }
  });

  it('keeps zero-FOUC bootstrap <= 14 lines, migrates legacy scheme & handles blocked/hostile storage', () => {
    const lines = THEME_BOOTSTRAP_SCRIPT.split('\n');
    assert.ok(
      lines.length <= 14,
      `bootstrap script has ${lines.length} lines (> 14)`,
    );
    assert.ok(
      THEME_BOOTSTRAP_SCRIPT.includes(JSON.stringify(THEME_STORAGE_KEY)),
    );
    assert.throws(() => getThemeBootstrapScript("bad'key"));

    const makeFakeRoot = () => {
      const attrs = new Map<string, string>();
      const vars = new Map<string, string>();
      const style = {
        colorScheme: '',
        setProperty: (k: string, v: string) => {
          vars.set(k, v);
        },
        removeProperty: (k: string) => {
          vars.delete(k);
        },
      };
      return {
        attrs,
        vars,
        style,
        el: {
          style,
          setAttribute: (k: string, v: string) => attrs.set(k, v),
          removeAttribute: (k: string) => attrs.delete(k),
        } as unknown as HTMLElement,
      };
    };

    // Legacy 'dark' string migration.
    const r1 = makeFakeRoot();
    bootstrapTheme(r1.el, {getItem: () => 'dark'});
    assert.equal(r1.attrs.get('data-theme'), 'default');
    assert.equal(r1.style.colorScheme, 'dark');

    // Full stored preferences + clamping.
    const r2 = makeFakeRoot();
    bootstrapTheme(r2.el, {
      getItem: () =>
        JSON.stringify({
          theme: 'warm-paper',
          scheme: 'light',
          contrast: 'more',
          density: 0.5,
          textScale: 1.4,
          motionScale: 0,
        }),
    });
    assert.equal(r2.attrs.get('data-theme'), 'warm-paper');
    assert.equal(r2.attrs.get('data-contrast'), 'more');
    assert.equal(r2.attrs.get('data-motion'), 'reduce');
    assert.equal(r2.vars.get('--imp-density'), '0.8');
    assert.equal(r2.vars.get('--imp-text-scale'), '1.4');
    assert.equal(r2.vars.get('--imp-motion-scale'), '0');

    // Hostile theme id & blocked storage never throw or stamp unsafe values.
    const r3 = makeFakeRoot();
    bootstrapTheme(r3.el, {
      getItem: () => '{"theme":"<script>","density":null}',
    });
    assert.equal(r3.attrs.get('data-theme'), 'default');

    assert.doesNotThrow(() =>
      bootstrapTheme(r3.el, {
        getItem: () => {
          throw new Error('SecurityError: storage disabled');
        },
      }),
    );
  });

  it('keeps pre-paint theme-color bootstrap, PWA manifest & gallery viewport-fit in 1:1 sync with --imp-surface-1', () => {
    const expectedPairs: Record<string, readonly [string, string]> = {
      more: [
        setTheme({theme: 'default', scheme: 'light', contrast: 'more'}).colors[
          '--imp-surface-1'
        ],
        setTheme({theme: 'default', scheme: 'dark', contrast: 'more'}).colors[
          '--imp-surface-1'
        ],
      ],
    };
    for (const id of BUILTIN_THEME_IDS) {
      expectedPairs[id] = [
        setTheme({theme: id, scheme: 'light', contrast: 'normal'}).colors[
          '--imp-surface-1'
        ],
        setTheme({theme: id, scheme: 'dark', contrast: 'normal'}).colors[
          '--imp-surface-1'
        ],
      ];
    }
    for (const [key, [lightHex, darkHex]] of Object.entries(expectedPairs)) {
      const k = key.includes('-') ? `'${key}'` : key;
      assert.ok(
        THEME_BOOTSTRAP_SCRIPT.includes(`${k}:['${lightHex}','${darkHex}']`),
        `THEME_BOOTSTRAP_SCRIPT missing exact ${key} surface-1 pair ['${lightHex}','${darkHex}']`,
      );
    }

    // Verify bootstrapTheme() collapses dual media-qualified <meta name="theme-color"> tags
    // into a single authoritative tag and syncs <meta name="color-scheme">, <link rel="manifest">, and imp_theme cookie.
    const removedNodes: unknown[] = [];
    const makeMeta = (name: string, media?: string) => {
      const attrs = new Map<string, string>([['name', name]]);
      if (media) attrs.set('media', media);
      return {
        getAttribute: (k: string) => attrs.get(k) ?? null,
        setAttribute: (k: string, v: string) => {
          attrs.set(k, v);
        },
        removeAttribute: (k: string) => {
          attrs.delete(k);
        },
        remove: () => {
          removedNodes.push(attrs);
        },
      };
    };
    const primaryMeta = makeMeta('theme-color', '(prefers-color-scheme: light)');
    const extraMeta = makeMeta('theme-color', '(prefers-color-scheme: dark)');
    const csMeta = makeMeta('color-scheme');
    csMeta.setAttribute('content', 'light dark');
    const sbMeta = makeMeta('apple-mobile-web-app-status-bar-style');
    sbMeta.setAttribute('content', 'black-translucent');
    const bpMeta = makeMeta('imp-base-path');
    bpMeta.setAttribute('content', '');
    const mfAttrs = new Map<string, string>([['rel', 'manifest'], ['href', '/manifest.webmanifest']]);
    const mfLink = {
      getAttribute: (k: string) => mfAttrs.get(k) ?? null,
      setAttribute: (k: string, v: string) => {
        mfAttrs.set(k, v);
      },
    };
    let activeMetas = [primaryMeta, extraMeta];
    const rootAttrs = new Map<string, string>();
    const fakeDoc = {
      cookie: '',
      documentElement: null as unknown as HTMLElement,
      querySelectorAll: (sel: string) => {
        if (sel === 'meta[name="theme-color"]') {
          return activeMetas.filter((m) => !removedNodes.some((r) => m.getAttribute('media') === '(prefers-color-scheme: dark)' && r));
        }
        return [];
      },
      querySelector: (sel: string) => {
        if (sel === 'meta[name="color-scheme"]') return csMeta;
        if (sel === 'meta[name="apple-mobile-web-app-status-bar-style"]') return sbMeta;
        if (sel === 'meta[name="imp-base-path"]') return bpMeta;
        if (sel === 'link[rel="manifest"]') return mfLink;
        return null;
      },
    };
    const fakeRoot = {
      style: {
        colorScheme: '',
        setProperty: () => {},
        removeProperty: () => {},
      },
      getAttribute: (k: string) => rootAttrs.get(k) ?? null,
      setAttribute: (k: string, v: string) => {
        rootAttrs.set(k, v);
      },
      removeAttribute: (k: string) => {
        rootAttrs.delete(k);
      },
      ownerDocument: fakeDoc,
    } as unknown as HTMLElement;
    fakeDoc.documentElement = fakeRoot;

    bootstrapTheme(fakeRoot, {
      getItem: () =>
        JSON.stringify({
          theme: 'warm-paper',
          scheme: 'system',
          contrast: 'normal',
        }),
    });
    assert.equal(primaryMeta.getAttribute('media'), null);
    assert.equal(primaryMeta.getAttribute('content'), expectedPairs['warm-paper']![0]);
    assert.equal(removedNodes.length, 1);
    assert.equal(csMeta.getAttribute('content'), 'light dark');
    assert.equal(sbMeta.getAttribute('content'), 'default');
    assert.equal(mfLink.getAttribute('href'), '/manifest.webmanifest?theme=warm-paper&scheme=light&contrast=normal');
    assert.ok(fakeDoc.cookie.includes('imp_theme=warm-paper.system.normal.l'));

    activeMetas = [primaryMeta];
    bootstrapTheme(fakeRoot, {
      getItem: () =>
        JSON.stringify({theme: 'terminal', scheme: 'dark', contrast: 'normal'}),
    });
    assert.equal(primaryMeta.getAttribute('content'), expectedPairs['terminal']![1]);
    assert.equal(csMeta.getAttribute('content'), 'dark');
    assert.equal(mfLink.getAttribute('href'), '/manifest.webmanifest?theme=terminal&scheme=dark&contrast=normal');
    assert.ok(fakeDoc.cookie.includes('imp_theme=terminal.dark.normal.d'));

    // Object.prototype keys (e.g. 'constructor') must fall back to default, never undefined,
    // across both bootstrapTheme() and the inline getThemeBootstrapScript() string.
    bootstrapTheme(fakeRoot, {
      getItem: () =>
        JSON.stringify({theme: 'constructor', scheme: 'light', contrast: 'normal'}),
    });
    assert.equal(primaryMeta.getAttribute('content'), expectedPairs['default']![0]);
    assert.equal(csMeta.getAttribute('content'), 'light');
    primaryMeta.setAttribute('content', '#000000');
    const runInline = new Function(
      'document',
      'localStorage',
      'matchMedia',
      getThemeBootstrapScript(),
    );
    runInline(
      fakeDoc,
      {
        getItem: () =>
          JSON.stringify({theme: 'constructor', scheme: 'dark', contrast: 'normal'}),
      },
      () => ({matches: false}),
    );
    assert.equal(primaryMeta.getAttribute('content'), expectedPairs['default']![1]);
    assert.equal(csMeta.getAttribute('content'), 'dark');
    assert.equal(mfLink.getAttribute('href'), '/manifest.webmanifest?theme=default&scheme=dark&contrast=normal');
    assert.ok(fakeDoc.cookie.includes('imp_theme=default.dark.normal.d'));

    // Sub-path & relative manifest hrefs preserve base_path and reset legacy black-translucent status bar.
    mfLink.setAttribute('href', '/imp/manifest.webmanifest?theme=old');
    sbMeta.setAttribute('content', 'black-translucent');
    bootstrapTheme(fakeRoot, {
      getItem: () => JSON.stringify({theme: 'warm-paper', scheme: 'light', contrast: 'normal'}),
    });
    assert.equal(mfLink.getAttribute('href'), '/imp/manifest.webmanifest?theme=warm-paper&scheme=light&contrast=normal');
    assert.equal(sbMeta.getAttribute('content'), 'default');
    mfLink.setAttribute('href', './manifest.webmanifest');
    sbMeta.setAttribute('content', 'black-translucent');
    runInline(
      fakeDoc,
      {getItem: () => JSON.stringify({theme: 'terminal', scheme: 'light', contrast: 'normal'})},
      () => ({matches: false}),
    );
    assert.equal(mfLink.getAttribute('href'), './manifest.webmanifest?theme=terminal&scheme=light&contrast=normal');
    assert.equal(sbMeta.getAttribute('content'), 'default');
    mfLink.setAttribute('href', '');
    bpMeta.setAttribute('content', '/sub/');
    runInline(
      fakeDoc,
      {getItem: () => JSON.stringify({theme: 'default', scheme: 'dark', contrast: 'normal'})},
      () => ({matches: false}),
    );
    assert.equal(mfLink.getAttribute('href'), '/sub/manifest.webmanifest?theme=default&scheme=dark&contrast=normal');
    mfLink.setAttribute('href', '/manifest.webmanifest');
    bpMeta.setAttribute('content', '');

    // setTheme(..., { persist: false }) updates active theme without overwriting localStorage (used by /__gallery).
    const mockStore = new Map<string, string>();
    const prevStorage = globalThis.localStorage;
    Object.defineProperty(globalThis, 'localStorage', {
      configurable: true,
      value: {
        getItem: (k: string) => mockStore.get(k) ?? null,
        setItem: (k: string, v: string) => { mockStore.set(k, v); },
        removeItem: (k: string) => { mockStore.delete(k); },
      },
    });
    try {
      setTheme({theme: 'warm-paper', scheme: 'light', contrast: 'normal'});
      const saved = mockStore.get('imp:theme');
      assert.ok(saved?.includes('warm-paper'));
      setTheme({theme: 'terminal', scheme: 'dark', contrast: 'more'}, {persist: false});
      assert.equal(mockStore.get('imp:theme'), saved);
      setTheme({theme: 'default', scheme: 'system', contrast: 'normal'});
    } finally {
      Object.defineProperty(globalThis, 'localStorage', {configurable: true, value: prevStorage});
    }

    // Empty storage on an unstamped <html> defaults to terminal-one-dark + dark (zero FOUC),
    // without writing an imp_theme override cookie; explicit SSR data-theme without data-scheme
    // (e.g. config.toml color_scheme = "system") stays untouched.
    rootAttrs.clear();
    fakeRoot.style.colorScheme = '';
    fakeDoc.cookie = '';
    primaryMeta.setAttribute('content', '#000000');
    csMeta.setAttribute('content', 'light dark');
    runInline(fakeDoc, {getItem: () => null}, () => ({matches: false}));
    assert.equal(rootAttrs.get('data-theme'), 'terminal-one-dark');
    assert.equal(rootAttrs.get('data-scheme'), 'dark');
    assert.equal(fakeRoot.style.colorScheme, 'dark');
    assert.equal(primaryMeta.getAttribute('content'), expectedPairs['terminal-one-dark']![1]);
    assert.equal(primaryMeta.getAttribute('content'), '#282c34');
    assert.equal(csMeta.getAttribute('content'), 'dark');
    assert.equal(fakeDoc.cookie, '');

    rootAttrs.clear();
    fakeRoot.style.colorScheme = '';
    primaryMeta.setAttribute('content', '#000000');
    bootstrapTheme(fakeRoot, {getItem: () => null});
    assert.equal(rootAttrs.get('data-theme'), 'terminal-one-dark');
    assert.equal(rootAttrs.get('data-scheme'), 'dark');
    assert.equal(fakeRoot.style.colorScheme, 'dark');
    assert.equal(primaryMeta.getAttribute('content'), '#282c34');

    rootAttrs.clear();
    rootAttrs.set('data-theme', 'warm-paper');
    fakeRoot.style.colorScheme = '';
    runInline(fakeDoc, {getItem: () => null}, () => ({matches: false}));
    assert.equal(rootAttrs.get('data-theme'), 'warm-paper');
    assert.equal(rootAttrs.get('data-scheme'), undefined);
    assert.equal(primaryMeta.getAttribute('content'), expectedPairs['warm-paper']![0]);

    // Verify PWA manifest.webmanifest standalone + default terminal-one-dark dark surface-1 parity.
    const manifestPath = path.join(THEME_DIR, '..', 'static', 'manifest.webmanifest');
    const manifest = JSON.parse(fs.readFileSync(manifestPath, 'utf8')) as {
      display: string;
      display_override?: string[];
      background_color: string;
      theme_color: string;
    };
    assert.equal(manifest.display, 'standalone');
    assert.deepEqual(manifest.display_override, ['standalone']);
    assert.equal(manifest.background_color, expectedPairs['terminal-one-dark']![1]);
    assert.equal(manifest.theme_color, expectedPairs['terminal-one-dark']![1]);

    // Verify terminal-one-dark full 6-hue Atom One Dark semantic layer (blue accent, cyan info, green ok,
    // yellow warn, orange literal/div-pos, purple syntax, red danger) + derived soft/on-soft tokens clear
    // WCAG AA (>= 4.5:1 text/badge, >= 3:1 UI indicator/focus) across both schemes and all built-in themes.
    for (const scheme of ['light', 'dark'] as const) {
      const tod = setTheme({theme: 'terminal-one-dark', scheme, contrast: 'normal'});
      const lab = (k: ThemeColorToken): V3 =>
        lchToLab(tod.oklch[k].l, tod.oklch[k].c, tod.oklch[k].h);
      const s1 = labToLin(lab('--imp-surface-1'));
      const s2 = labToLin(lab('--imp-surface-2'));
      const s3 = labToLin(lab('--imp-surface-3'));
      const syntaxLab = mixLab(lab('--imp-chart-4'), 0.58, lab('--imp-chart-6'));
      const literalLab = lab('--imp-chart-div-pos');
      for (const [name, roleLab] of [
        ['syntax(purple)', syntaxLab],
        ['literal(orange)', literalLab],
        ['accent-text(blue)', lab('--imp-accent-text')],
        ['info(cyan)', lab('--imp-info')],
        ['ok(green)', lab('--imp-ok')],
        ['warn(yellow)', lab('--imp-warn')],
        ['danger(red)', lab('--imp-danger')],
      ] as const) {
        const lin = labToLin(roleLab);
        assert.ok(wcag(lin, s1) >= 4.5, `terminal-one-dark/${scheme} ${name}/surface-1 WCAG >= 4.5`);
        assert.ok(wcag(lin, s2) >= 4.5, `terminal-one-dark/${scheme} ${name}/surface-2 WCAG >= 4.5`);
        assert.ok(wcag(lin, s3) >= 4.5, `terminal-one-dark/${scheme} ${name}/surface-3 WCAG >= 4.5`);
      }
      // Also verify non-text UI indicator contrast (>= 3:1) for --imp-accent across surface-1..3.
      const accentLin = labToLin(lab('--imp-accent'));
      assert.ok(wcag(accentLin, s1) >= 3 && wcag(accentLin, s3) >= 3, `terminal-one-dark/${scheme} accent >= 3:1`);
    }
    // Verify derived --imp-syntax-soft/--imp-on-syntax-soft and --imp-literal-soft/--imp-on-literal-soft
    // meet AA (>= 4.5:1) in normal and AAA (>= 7:1) in high-contrast across all 4 built-in themes.
    for (const id of BUILTIN_THEME_IDS) {
      for (const scheme of ['light', 'dark'] as const) {
        for (const contrast of ['normal', 'more'] as const) {
          const res = setTheme({theme: id, scheme, contrast});
          const lab = (k: ThemeColorToken): V3 =>
            lchToLab(res.oklch[k].l, res.oklch[k].c, res.oklch[k].h);
          const fgLab = lab('--imp-fg');
          const s2Lab = lab('--imp-surface-2');
          const softW = scheme === 'light' ? 0.09 : 0.15;
          const onW = contrast === 'more' ? (scheme === 'light' ? 0.72 : 0.7) : (scheme === 'light' ? 0.62 : 0.6);
          const minRatio = contrast === 'more' ? 7 : 4.5;
          for (const [role, rLab] of [
            ['syntax', mixLab(lab('--imp-chart-4'), 0.58, lab('--imp-chart-6'))],
            ['literal', lab('--imp-chart-div-pos')],
          ] as const) {
            const softLin = labToLin(mixLab(rLab, softW, s2Lab));
            const onLin = labToLin(mixLab(fgLab, onW, rLab));
            assert.ok(
              wcag(onLin, softLin) >= minRatio,
              `${id}/${scheme}/${contrast} on-${role}-soft/${role}-soft WCAG >= ${minRatio}`,
            );
            for (const surf of ['--imp-bg', '--imp-surface-1', '--imp-surface-2', '--imp-surface-3'] as const) {
              assert.ok(
                wcag(onLin, labToLin(lab(surf))) >= minRatio,
                `${id}/${scheme}/${contrast} on-${role}-soft/${surf} WCAG >= ${minRatio}`,
              );
            }
          }
        }
      }
    }

    // Verify gallery HTML and active shell HTML sources (static_host.rs and dist/shell.html)
    // ship viewport-fit=cover, omit interactive-widget=resizes-content (so WebKit keeps 100dvh
    // and innerHeight pinned while visualViewport sizes the keyboard atomically), and emit a
    // single authoritative theme-color.
    for (const rel of [
      path.join('..', 'gallery', 'index.html'),
      path.join('..', 'src', 'static_host.rs'),
      path.join('..', 'dist', 'shell.html'),
    ]) {
      const src = fs.readFileSync(path.join(THEME_DIR, rel), 'utf8').replace(/\\"/g, '"');
      assert.match(src, /viewport-fit=cover/, `${rel} missing viewport-fit=cover`);
      assert.doesNotMatch(
        src,
        /interactive-widget=resizes-content/,
        `${rel} must omit interactive-widget=resizes-content (keyboard sizing uses visualViewport)`,
      );
      assert.ok(
        !src.includes('name="theme-color" media='),
        `${rel} must emit single authoritative <meta name="theme-color"> without conflicting media queries`,
      );
      assert.ok(
        src.includes('name="theme-color" content="'),
        `${rel} must include <meta name="theme-color" content="...">`,
      );
    }

    setTheme({theme: 'default', scheme: 'system', contrast: 'system'});
  });
});
