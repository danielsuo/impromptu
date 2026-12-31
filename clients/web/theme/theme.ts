/**
 * @imp/theme — Domain-free, zero-dependency multi-theme OKLCH runtime,
 * strict literal-only ThemeManifest validator, user-owned accessibility
 * preferences, pure-math Canvas color resolver, and zero-FOUC bootstrap.
 */

/** User color-scheme preference (`'system'` follows OS `prefers-color-scheme`). */
export type ColorSchemePref = 'system' | 'light' | 'dark';
/** User contrast preference (`'system'` follows OS `prefers-contrast: more`). */
export type ContrastPref = 'system' | 'normal' | 'more';
/** Named density presets mapping to numeric `--imp-density` factors. */
export type DensityPreset = 'compact' | 'default' | 'comfortable';

/** Canonical `localStorage` key storing combined theme + user preferences. */
export const THEME_STORAGE_KEY = 'imp:theme';
/** Hard UTF-8 byte ceiling for custom `ThemeManifest` JSON payloads (16 KiB). */
export const MAX_THEME_MANIFEST_BYTES = 16_384;

/** Canonical numeric factors for named density presets. */
export const DENSITY_PRESETS: Readonly<Record<DensityPreset, number>> =
  Object.freeze({
    compact: 0.85,
    default: 1,
    comfortable: 1.15,
  });

/** Exact 44-member public semantic `--imp-*` token list (1:1 with tokens.css). */
export const THEME_TOKEN_NAMES = Object.freeze([
  '--imp-bg',
  '--imp-surface-1',
  '--imp-surface-2',
  '--imp-surface-3',
  '--imp-surface-4',
  '--imp-surface-overlay',
  '--imp-scrim',
  '--imp-fg',
  '--imp-fg-muted',
  '--imp-fg-subtle',
  '--imp-border',
  '--imp-border-strong',
  '--imp-accent',
  '--imp-accent-fg',
  '--imp-accent-text',
  '--imp-ok',
  '--imp-warn',
  '--imp-danger',
  '--imp-info',
  '--imp-chart-1',
  '--imp-chart-2',
  '--imp-chart-3',
  '--imp-chart-4',
  '--imp-chart-5',
  '--imp-chart-6',
  '--imp-chart-7',
  '--imp-chart-8',
  '--imp-chart-seq-low',
  '--imp-chart-seq-mid',
  '--imp-chart-seq-high',
  '--imp-chart-div-neg',
  '--imp-chart-div-pos',
  '--imp-font-sans',
  '--imp-font-mono',
  '--imp-measure',
  '--imp-border-width',
  '--imp-radius-sm',
  '--imp-radius-md',
  '--imp-radius-lg',
  '--imp-shadow-1',
  '--imp-shadow-2',
  '--imp-shadow-3',
  '--imp-ease-standard',
  '--imp-ease-spring',
] as const);

/** Exact 44-member literal union matching clients/web/SPEC.md §2.2 and tokens.css 1:1. */
export type ThemeTokenName = (typeof THEME_TOKEN_NAMES)[number];

/** Exact 32-member color subset of `ThemeTokenName`. */
export type ThemeColorToken = Extract<
  ThemeTokenName,
  | `--imp-${'bg' | 'scrim' | 'fg' | 'border' | 'accent' | 'ok' | 'warn' | 'danger' | 'info'}`
  | `--imp-surface-${string}`
  | `--imp-fg-${string}`
  | `--imp-border-strong`
  | `--imp-accent-${string}`
  | `--imp-chart-${string}`
>;

/** Exact 12-member non-color subset of `ThemeTokenName` (fonts, radii, borders, shadows, easing). */
export type ThemeNonColorToken = Exclude<ThemeTokenName, ThemeColorToken>;

/** Exact 32-member public semantic color token list (#1..#32 of THEME_TOKEN_NAMES). */
export const THEME_COLOR_TOKENS: readonly ThemeColorToken[] = Object.freeze(
  THEME_TOKEN_NAMES.slice(0, 32),
) as readonly ThemeColorToken[];

/** Pure, declarative, literal-only JSON theme manifest (zero executable CSS or user prefs). */
export interface ThemeManifest {
  readonly schemaVersion: 1;
  readonly id: string;
  readonly title: string;
  readonly description?: string;
  readonly mode: 'both' | 'light' | 'dark';
  readonly light?: Partial<Readonly<Record<ThemeTokenName, string>>>;
  readonly dark?: Partial<Readonly<Record<ThemeTokenName, string>>>;
  readonly shared?: Partial<Readonly<Record<ThemeNonColorToken, string>>>;
}

/** Public listing metadata for a registered built-in or custom theme. */
export type ThemeSummary = Pick<
  ThemeManifest,
  'id' | 'title' | 'description' | 'mode'
>;

/** Combined theme + user accessibility preferences persisted in localStorage['imp:theme']. */
export interface ThemePrefs {
  readonly theme: string;
  readonly scheme: ColorSchemePref;
  readonly contrast: ContrastPref;
  readonly density: number;
  readonly textScale: number;
  readonly reducedMotion: 'system' | boolean;
}

/** User-owned accessibility preferences — strictly orthogonal to ThemeManifest. */
export interface UserPrefs {
  readonly density: number;
  readonly textScale: number;
  readonly motionScale: number | 'system';
  readonly contrast: ContrastPref;
  readonly colorScheme: ColorSchemePref;
}

/** Parsed OKLCH coordinates (`l` in `[0, 1]`, `c >= 0`, `h` in `[0, 360)`, `alpha` in `[0, 1]`). */
export interface OklchColor {
  readonly l: number;
  readonly c: number;
  readonly h: number;
  readonly alpha: number;
}

/** Pre-resolved snapshot consumed by Canvas 2D leaves and sandboxed frames. */
export interface ResolvedTheme {
  readonly id: string;
  readonly revision: number;
  readonly scheme: 'light' | 'dark';
  readonly contrast: 'normal' | 'more';
  readonly density: number;
  readonly textScale: number;
  readonly motionScale: number;
  readonly reducedMotion: boolean;
  readonly forcedColors: boolean;
  readonly colors: Readonly<Record<ThemeColorToken, string>>;
  readonly oklch: Readonly<Record<ThemeColorToken, OklchColor>>;
  readonly chart: readonly [
    string,
    string,
    string,
    string,
    string,
    string,
    string,
    string,
  ];
  readonly fontSans: string;
  readonly fontMono: string;
  readonly sampleSequential: (t: number) => string;
  readonly sampleDiverging: (t: number) => string;
}

/** Stable diagnostic codes returned by `validateThemeManifest`. */
export type ThemeDiagnosticCode =
  | 'E_UNKNOWN_TOKEN'
  | 'E_USER_OWNED_PREF'
  | 'E_SYNTAX'
  | 'E_UNSAFE_VALUE'
  | 'E_OUT_OF_GAMUT'
  | 'E_CONTRAST_AA'
  | 'E_CONTRAST_UI'
  | 'E_CVD_PAIR';

/** Structured validation diagnostic for an invalid or low-contrast theme manifest field. */
export interface ThemeDiagnostic {
  readonly path: string;
  readonly code: ThemeDiagnosticCode;
  readonly severity: 'error' | 'warn';
  readonly message: string;
}

/** Discriminated result returned by `validateThemeManifest`. */
export type ThemeValidationResult =
  | {
      readonly ok: true;
      readonly manifest: ThemeManifest;
      readonly diagnostics: readonly ThemeDiagnostic[];
    }
  | {
      readonly ok: false;
      readonly diagnostics: readonly ThemeDiagnostic[];
    };

/** Validation policy options (`strictContrast` defaults to `true`, rejecting WCAG AA / CVD failures). */
export interface ValidateThemeOptions {
  readonly strictContrast?: boolean;
}

/** Subscription options for `onThemeChange` (supports `AbortSignal` teardown and immediate replay). */
export interface ThemeChangeOptions {
  readonly signal?: AbortSignal;
  readonly immediate?: boolean;
}

// ── Perceptual color math (Ottosson OKLCH/OKLab <-> linear sRGB, WCAG 2.x, APCA, Machado 2009) ──

type Vec3 = readonly [number, number, number];
type Mat3 = readonly [Vec3, Vec3, Vec3];

interface ParsedColor {
  readonly oklch: OklchColor;
  readonly lab: Vec3;
  readonly lin: Vec3;
  readonly alpha: number;
}

const GAMUT_EPS = 1e-4;
const DEG_TO_RAD = Math.PI / 180;
const RAD_TO_DEG = 180 / Math.PI;

const MACHADO_CVD: Readonly<Record<'protan' | 'deutan' | 'tritan', Mat3>> = {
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

function clamp(v: number, lo: number, hi: number): number {
  return v < lo ? lo : v > hi ? hi : v;
}

function oklchToLab(l: number, c: number, h: number): Vec3 {
  const r = h * DEG_TO_RAD;
  return [l, c * Math.cos(r), c * Math.sin(r)];
}

function labToLinSrgb(lab: Vec3): Vec3 {
  const [L, a, b] = lab;
  const l_ = L + 0.3963377774 * a + 0.2158037573 * b;
  const m_ = L - 0.1055613458 * a - 0.0638541728 * b;
  const s_ = L - 0.0894841775 * a - 1.291485548 * b;
  const l = l_ * l_ * l_;
  const m = m_ * m_ * m_;
  const s = s_ * s_ * s_;
  return [
    4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s,
    -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s,
    -0.0041960863 * l - 0.7034186147 * m + 1.707614701 * s,
  ];
}

function linSrgbToLab(rgb: Vec3): Vec3 {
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

function labToOklch(lab: Vec3, alpha: number): OklchColor {
  const c = Math.hypot(lab[1], lab[2]);
  const rawH = c < 1e-6 ? 0 : Math.atan2(lab[2], lab[1]) * RAD_TO_DEG;
  return Object.freeze({
    l: Math.round(lab[0] * 1e4) / 1e4,
    c: Math.round(c * 1e4) / 1e4,
    h: Math.round((((rawH % 360) + 360) % 360) * 100) / 100,
    alpha: Math.round(alpha * 1e4) / 1e4,
  });
}

function linToSrgb(x: number): number {
  const v = clamp(x, 0, 1);
  return v <= 0.0031308 ? 12.92 * v : 1.055 * v ** (1 / 2.4) - 0.055;
}

function srgbToLin(x: number): number {
  const v = clamp(x, 0, 1);
  return v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4;
}

function linToCssColor(lin: Vec3, alpha: number): string {
  const r = Math.round(linToSrgb(lin[0]) * 255);
  const g = Math.round(linToSrgb(lin[1]) * 255);
  const b = Math.round(linToSrgb(lin[2]) * 255);
  if (alpha >= 0.9999) {
    return `#${((1 << 24) | (r << 16) | (g << 8) | b).toString(16).slice(1)}`;
  }
  const a = Math.round(clamp(alpha, 0, 1) * 1000) / 1000;
  return `rgba(${r}, ${g}, ${b}, ${a})`;
}

function mixLab(a: Vec3, weightA: number, b: Vec3): Vec3 {
  const wb = 1 - weightA;
  return [
    a[0] * weightA + b[0] * wb,
    a[1] * weightA + b[1] * wb,
    a[2] * weightA + b[2] * wb,
  ];
}

function isInSrgbGamut(lin: Vec3): boolean {
  return (
    lin[0] >= -GAMUT_EPS &&
    lin[0] <= 1 + GAMUT_EPS &&
    lin[1] >= -GAMUT_EPS &&
    lin[1] <= 1 + GAMUT_EPS &&
    lin[2] >= -GAMUT_EPS &&
    lin[2] <= 1 + GAMUT_EPS
  );
}

function wcagContrast(a: Vec3, b: Vec3): number {
  const ya =
    0.2126 * clamp(a[0], 0, 1) +
    0.7152 * clamp(a[1], 0, 1) +
    0.0722 * clamp(a[2], 0, 1);
  const yb =
    0.2126 * clamp(b[0], 0, 1) +
    0.7152 * clamp(b[1], 0, 1) +
    0.0722 * clamp(b[2], 0, 1);
  return ya >= yb ? (ya + 0.05) / (yb + 0.05) : (yb + 0.05) / (ya + 0.05);
}

function deltaEOk(a: Vec3, b: Vec3): number {
  return Math.hypot(a[0] - b[0], a[1] - b[1], a[2] - b[2]);
}

function applyCvdLab(lin: Vec3, m: Mat3): Vec3 {
  const [r0, r1, r2] = m;
  return linSrgbToLab([
    clamp(r0[0] * lin[0] + r0[1] * lin[1] + r0[2] * lin[2], 0, 1),
    clamp(r1[0] * lin[0] + r1[1] * lin[1] + r1[2] * lin[2], 0, 1),
    clamp(r2[0] * lin[0] + r2[1] * lin[1] + r2[2] * lin[2], 0, 1),
  ]);
}

// ── Strict literal color & token grammar ──

const NUM_RE = String.raw`(?:\d+(?:\.\d+)?|\.\d+)`;
const OKLCH_RE = new RegExp(
  `^oklch\\(\\s*(${NUM_RE})(%?)\\s+(${NUM_RE})\\s+(${NUM_RE})(?:deg)?(?:\\s*\\/\\s*(${NUM_RE})(%?))?\\s*\\)$`,
);
const HEX_RE = /^#([0-9a-fA-F]{6}|[0-9a-fA-F]{8})$/;
const THEME_ID_RE = /^[a-z][a-z0-9-]{1,31}$/;
const PRINTABLE_ASCII_RE = /^[\x20-\x7e]+$/;
const UNSAFE_CHARS_RE = /[;{}@\\]|\/\*|\*\/|<\/|<!--|-->|!important/i;
const UNSAFE_FN_RE =
  /\b(?:url|expression|javascript|data|import|color-mix|light-dark|calc|env|attr|image-set)\s*[:(]/i;
const VAR_FN_RE = /\bvar\s*\(/i;
const GENERIC_FONTS = new Set([
  'sans-serif',
  'serif',
  'monospace',
  'system-ui',
  'ui-sans-serif',
  'ui-serif',
  'ui-monospace',
]);
const FONT_IDENT_RE =
  /^(?:-?[A-Za-z][A-Za-z0-9 -]{0,62}|'[A-Za-z0-9 ._-]{1,62}')$/;
const MEASURE_RE = new RegExp(`^(${NUM_RE})ch$`);
const PX_RE = new RegExp(`^(${NUM_RE})px$`);
const BEZIER_RE = new RegExp(
  `^cubic-bezier\\(\\s*(-?${NUM_RE})\\s*,\\s*(-?${NUM_RE})\\s*,\\s*(-?${NUM_RE})\\s*,\\s*(-?${NUM_RE})\\s*\\)$`,
);
const LINEAR_STOP_RE = new RegExp(`^(-?${NUM_RE})(?:\\s+(${NUM_RE})%)?$`);
const SHADOW_LEN_RE = new RegExp(`^(?:0|-?${NUM_RE}px)$`);

const TOKEN_SET = new Set<string>(THEME_TOKEN_NAMES);
const COLOR_TOKEN_SET = new Set<string>(THEME_COLOR_TOKENS);
const USER_OWNED_KEYS = new Set<string>([
  '--imp-density',
  '--imp-text-scale',
  '--imp-motion-scale',
  '--imp-contrast',
  '--imp-color-scheme',
  '--imp-scheme',
  '--imp-reduced-motion',
  'density',
  'textScale',
  'text-scale',
  'motionScale',
  'motion-scale',
  'contrast',
  'data-contrast',
  'scheme',
  'data-scheme',
  'colorScheme',
  'color-scheme',
  'reducedMotion',
  'reduced-motion',
  'data-motion',
]);
const MANIFEST_TOP_KEYS = new Set<string>([
  'schemaVersion',
  'id',
  'title',
  'description',
  'mode',
  'light',
  'dark',
  'shared',
]);

function parseColorLiteral(raw: string): ParsedColor | null {
  const s = raw.trim();
  const hex = HEX_RE.exec(s);
  if (hex) {
    const h = hex[1]!;
    const r = srgbToLin(Number(`0x${h.slice(0, 2)}`) / 255);
    const g = srgbToLin(Number(`0x${h.slice(2, 4)}`) / 255);
    const b = srgbToLin(Number(`0x${h.slice(4, 6)}`) / 255);
    const alpha = h.length === 8 ? Number(`0x${h.slice(6, 8)}`) / 255 : 1;
    const lin: Vec3 = [r, g, b];
    const lab = linSrgbToLab(lin);
    return {oklch: labToOklch(lab, alpha), lab, lin, alpha};
  }
  const m = OKLCH_RE.exec(s);
  if (!m) return null;
  const rawL = Number(m[1]);
  const l = m[2] === '%' ? rawL / 100 : rawL;
  const c = Number(m[3]);
  const h = Number(m[4]);
  let alpha = 1;
  if (m[5] !== undefined) {
    const rawA = Number(m[5]);
    alpha = m[6] === '%' ? rawA / 100 : rawA;
  }
  if (
    !Number.isFinite(l) ||
    !Number.isFinite(c) ||
    !Number.isFinite(h) ||
    !Number.isFinite(alpha) ||
    l < 0 ||
    l > 1 ||
    c < 0 ||
    c > 0.4 ||
    h < 0 ||
    h >= 360 ||
    alpha < 0 ||
    alpha > 1
  ) {
    return null;
  }
  const normH = c === 0 ? 0 : h;
  const lab = oklchToLab(l, c, normH);
  const lin = labToLinSrgb(lab);
  return {oklch: Object.freeze({l, c, h: normH, alpha}), lab, lin, alpha};
}

function splitTopLevelCommas(value: string): string[] | null {
  const parts: string[] = [];
  let depth = 0;
  let inQuote = false;
  let start = 0;
  for (let i = 0; i < value.length; i++) {
    const ch = value[i];
    if (ch === "'") {
      inQuote = !inQuote;
    } else if (!inQuote) {
      if (ch === '(') depth++;
      else if (ch === ')') {
        depth--;
        if (depth < 0) return null;
      } else if (ch === ',' && depth === 0) {
        parts.push(value.slice(start, i).trim());
        start = i + 1;
      }
    }
  }
  if (inQuote || depth !== 0) return null;
  parts.push(value.slice(start).trim());
  return parts;
}

function validateFontList(value: string): string | null {
  if (value.length > 200) return 'font stack exceeds 200 characters';
  const items = splitTopLevelCommas(value);
  if (!items || items.length < 1 || items.length > 12) {
    return 'invalid font-family list';
  }
  for (const item of items) {
    if (!FONT_IDENT_RE.test(item)) return `invalid font family "${item}"`;
  }
  const last = items[items.length - 1]!;
  if (!GENERIC_FONTS.has(last)) {
    return 'font stack must end with a generic CSS font family';
  }
  return null;
}

function validateShadow(value: string): string | null {
  if (value === 'none') return null;
  if (value.length > 320) return 'shadow exceeds 320 characters';
  const layers = splitTopLevelCommas(value);
  if (!layers || layers.length < 1 || layers.length > 4) {
    return 'shadow must have 1..4 layers';
  }
  for (const layer of layers) {
    if (!layer) return 'empty shadow layer';
    const tokens: string[] = [];
    let depth = 0;
    let start = 0;
    for (let i = 0; i < layer.length; i++) {
      const ch = layer[i];
      if (ch === '(') depth++;
      else if (ch === ')') {
        depth--;
        if (depth < 0) return 'unbalanced parenthesis in shadow';
      } else if (ch === ' ' && depth === 0) {
        const piece = layer.slice(start, i).trim();
        if (piece) tokens.push(piece);
        start = i + 1;
      }
    }
    if (depth !== 0) return 'unbalanced parenthesis in shadow';
    const tail = layer.slice(start).trim();
    if (tail) tokens.push(tail);
    let insetCount = 0;
    let color: ParsedColor | null = null;
    let lengthsClosed = false;
    const lengths: number[] = [];
    for (const tok of tokens) {
      if (tok === 'inset') {
        if (lengths.length > 0) lengthsClosed = true;
        insetCount++;
        if (insetCount > 1) return 'duplicate inset keyword in shadow';
      } else if (tok.startsWith('oklch(') || tok.startsWith('#')) {
        if (lengths.length > 0) lengthsClosed = true;
        if (color) return 'duplicate color in shadow layer';
        color = parseColorLiteral(tok);
        if (!color) return `invalid shadow color literal "${tok}"`;
        if (!isInSrgbGamut(color.lin)) {
          return `out-of-gamut shadow color "${tok}"`;
        }
      } else if (SHADOW_LEN_RE.test(tok)) {
        if (lengthsClosed) return 'shadow lengths must be contiguous';
        lengths.push(tok === '0' ? 0 : Number(tok.slice(0, -2)));
      } else {
        return `invalid shadow token "${tok}"`;
      }
    }
    if (!color || lengths.length < 2 || lengths.length > 4) {
      return 'shadow layer requires 2..4 px lengths and one literal color';
    }
    const ox = lengths[0]!;
    const oy = lengths[1]!;
    const blur = lengths[2] ?? 0;
    const spread = lengths[3] ?? 0;
    if (
      Math.abs(ox) > 64 ||
      Math.abs(oy) > 64 ||
      blur < 0 ||
      blur > 128 ||
      Math.abs(spread) > 64
    ) {
      return 'shadow length out of bounds';
    }
  }
  return null;
}

function validateEasing(
  token: ThemeNonColorToken,
  value: string,
): string | null {
  const bz = BEZIER_RE.exec(value);
  if (bz) {
    const x1 = Number(bz[1]);
    const y1 = Number(bz[2]);
    const x2 = Number(bz[3]);
    const y2 = Number(bz[4]);
    if (
      x1 < 0 ||
      x1 > 1 ||
      x2 < 0 ||
      x2 > 1 ||
      y1 < -2 ||
      y1 > 3 ||
      y2 < -2 ||
      y2 > 3
    ) {
      return 'cubic-bezier control points out of bounds';
    }
    if (
      token === '--imp-ease-standard' &&
      x1 >= 0.35 &&
      y1 <= 0 &&
      x2 >= 0.95 &&
      y2 >= 0.95
    ) {
      return 'pure ease-in is forbidden on interactive controls';
    }
    return null;
  }
  if (value.startsWith('linear(') && value.endsWith(')')) {
    const stops = splitTopLevelCommas(value.slice(7, -1));
    if (!stops || stops.length < 2 || stops.length > 40) {
      return 'linear() requires 2..40 stops';
    }
    let prevPct = -1;
    let firstVal = 0;
    let lastVal = 1;
    for (let i = 0; i < stops.length; i++) {
      const m = LINEAR_STOP_RE.exec(stops[i]!);
      if (!m) return `invalid linear() stop "${stops[i]}"`;
      const v = Number(m[1]);
      if (v < -0.5 || v > 1.5) return 'linear() stop value out of [-0.5, 1.5]';
      if (m[2] !== undefined) {
        const pct = Number(m[2]);
        if (pct < 0 || pct > 100 || pct < prevPct) {
          return 'linear() stop percentages must increase in [0, 100]';
        }
        prevPct = pct;
      }
      if (i === 0) firstVal = v;
      if (i === stops.length - 1) lastVal = v;
    }
    if (Math.abs(firstVal) > 1e-3 || Math.abs(lastVal - 1) > 1e-3) {
      return 'linear() easing must start at 0 and end at 1';
    }
    return null;
  }
  return 'easing must be cubic-bezier(...) or linear(...)';
}

function validateNonColorToken(
  token: ThemeNonColorToken,
  value: string,
): {readonly code: ThemeDiagnosticCode; readonly message: string} | null {
  switch (token) {
    case '--imp-font-sans':
    case '--imp-font-mono': {
      const err = validateFontList(value);
      return err ? {code: 'E_SYNTAX', message: err} : null;
    }
    case '--imp-measure': {
      const m = MEASURE_RE.exec(value);
      const n = m ? Number(m[1]) : NaN;
      return n >= 45 && n <= 80
        ? null
        : {code: 'E_SYNTAX', message: 'measure must be 45ch..80ch'};
    }
    case '--imp-border-width': {
      const m = PX_RE.exec(value);
      const n = m ? Number(m[1]) : NaN;
      return n >= 0.5 && n <= 4
        ? null
        : {code: 'E_SYNTAX', message: 'border-width must be 0.5px..4px'};
    }
    case '--imp-radius-sm':
    case '--imp-radius-md':
    case '--imp-radius-lg': {
      if (value === '0') return null;
      const m = PX_RE.exec(value);
      const n = m ? Number(m[1]) : NaN;
      return n >= 0 && n <= 32
        ? null
        : {code: 'E_SYNTAX', message: 'radius must be 0 or 0px..32px'};
    }
    case '--imp-shadow-1':
    case '--imp-shadow-2':
    case '--imp-shadow-3': {
      const err = validateShadow(value);
      if (!err) return null;
      return {
        code: err.startsWith('out-of-gamut') ? 'E_OUT_OF_GAMUT' : 'E_SYNTAX',
        message: err,
      };
    }
    case '--imp-ease-standard':
    case '--imp-ease-spring': {
      const err = validateEasing(token, value);
      return err ? {code: 'E_SYNTAX', message: err} : null;
    }
    default: {
      const exhaustive: never = token;
      return {
        code: 'E_UNKNOWN_TOKEN',
        message: `unknown non-color token "${String(exhaustive)}"`,
      };
    }
  }
}

// ── Built-in verified palettes (1:1 with tokens.css & themes/{default,warm-paper,terminal}.css) ──

type ColorPalette = Readonly<Record<ThemeColorToken, string>>;

interface BuiltinThemeDef {
  readonly summary: ThemeSummary;
  readonly light: ColorPalette;
  readonly dark: ColorPalette;
  readonly hcLightAccent?: Readonly<
    Pick<ColorPalette, '--imp-accent' | '--imp-accent-text'>
  >;
  readonly hcDarkAccent?: Readonly<
    Pick<ColorPalette, '--imp-accent' | '--imp-accent-text'>
  >;
  readonly fontSans: string;
  readonly fontMono: string;
}

const DEFAULT_FONT_SANS =
  "ui-sans-serif, system-ui, -apple-system, 'Segoe UI', sans-serif";
const DEFAULT_FONT_MONO =
  'ui-monospace, SFMono-Regular, Menlo, Consolas, monospace';

const DEFAULT_LIGHT: ColorPalette = {
  '--imp-bg': 'oklch(0.975 0.002 80)',
  '--imp-surface-1': 'oklch(0.988 0.001 80)',
  '--imp-surface-2': 'oklch(1.000 0.000 0)',
  '--imp-surface-3': 'oklch(0.955 0.002 80)',
  '--imp-surface-4': 'oklch(0.922 0.003 80)',
  '--imp-surface-overlay': 'oklch(1.000 0.000 0)',
  '--imp-scrim': 'oklch(0.150 0.004 265 / 0.28)',
  '--imp-fg': 'oklch(0.195 0.004 265)',
  '--imp-fg-muted': 'oklch(0.415 0.005 265)',
  '--imp-fg-subtle': 'oklch(0.482 0.004 265)',
  '--imp-border': 'oklch(0.910 0.003 80)',
  '--imp-border-strong': 'oklch(0.588 0.004 80)',
  '--imp-accent': 'oklch(0.415 0.068 270)',
  '--imp-accent-fg': 'oklch(0.992 0.002 80)',
  '--imp-accent-text': 'oklch(0.402 0.065 270)',
  '--imp-ok': 'oklch(0.478 0.108 154)',
  '--imp-warn': 'oklch(0.492 0.096 66)',
  '--imp-danger': 'oklch(0.482 0.134 24)',
  '--imp-info': 'oklch(0.478 0.074 240)',
  '--imp-chart-1': 'oklch(0.455 0.135 266)',
  '--imp-chart-2': 'oklch(0.610 0.115 90)',
  '--imp-chart-3': 'oklch(0.598 0.092 215)',
  '--imp-chart-4': 'oklch(0.325 0.122 324)',
  '--imp-chart-5': 'oklch(0.605 0.132 0)',
  '--imp-chart-6': 'oklch(0.598 0.148 294)',
  '--imp-chart-7': 'oklch(0.330 0.082 144)',
  '--imp-chart-8': 'oklch(0.440 0.008 265)',
  '--imp-chart-seq-low': 'oklch(0.928 0.026 200)',
  '--imp-chart-seq-mid': 'oklch(0.640 0.098 238)',
  '--imp-chart-seq-high': 'oklch(0.345 0.118 272)',
  '--imp-chart-div-neg': 'oklch(0.465 0.118 262)',
  '--imp-chart-div-pos': 'oklch(0.515 0.128 44)',
};

const DEFAULT_DARK: ColorPalette = {
  '--imp-bg': 'oklch(0.140 0.003 265)',
  '--imp-surface-1': 'oklch(0.175 0.003 265)',
  '--imp-surface-2': 'oklch(0.210 0.004 265)',
  '--imp-surface-3': 'oklch(0.248 0.004 265)',
  '--imp-surface-4': 'oklch(0.288 0.005 265)',
  '--imp-surface-overlay': 'oklch(0.246 0.004 265)',
  '--imp-scrim': 'oklch(0.040 0.002 265 / 0.64)',
  '--imp-fg': 'oklch(0.936 0.003 265)',
  '--imp-fg-muted': 'oklch(0.835 0.004 265)',
  '--imp-fg-subtle': 'oklch(0.774 0.004 265)',
  '--imp-border': 'oklch(0.305 0.004 265)',
  '--imp-border-strong': 'oklch(0.706 0.005 265)',
  '--imp-accent': 'oklch(0.768 0.056 270)',
  '--imp-accent-fg': 'oklch(0.140 0.006 270)',
  '--imp-accent-text': 'oklch(0.792 0.052 270)',
  '--imp-ok': 'oklch(0.772 0.128 148)',
  '--imp-warn': 'oklch(0.798 0.098 76)',
  '--imp-danger': 'oklch(0.770 0.102 23)',
  '--imp-info': 'oklch(0.778 0.072 236)',
  '--imp-chart-1': 'oklch(0.695 0.160 246)',
  '--imp-chart-2': 'oklch(0.910 0.170 100)',
  '--imp-chart-3': 'oklch(0.835 0.105 200)',
  '--imp-chart-4': 'oklch(0.698 0.142 338)',
  '--imp-chart-5': 'oklch(0.695 0.162 56)',
  '--imp-chart-6': 'oklch(0.790 0.100 284)',
  '--imp-chart-7': 'oklch(0.902 0.162 150)',
  '--imp-chart-8': 'oklch(0.946 0.010 265)',
  '--imp-chart-seq-low': 'oklch(0.275 0.062 276)',
  '--imp-chart-seq-mid': 'oklch(0.590 0.092 212)',
  '--imp-chart-seq-high': 'oklch(0.880 0.108 92)',
  '--imp-chart-div-neg': 'oklch(0.735 0.108 258)',
  '--imp-chart-div-pos': 'oklch(0.750 0.122 48)',
};

const HC_LIGHT: ColorPalette = {
  '--imp-bg': 'oklch(0.960 0.000 0)',
  '--imp-surface-1': 'oklch(1.000 0.000 0)',
  '--imp-surface-2': 'oklch(1.000 0.000 0)',
  '--imp-surface-3': 'oklch(0.960 0.000 0)',
  '--imp-surface-4': 'oklch(0.920 0.000 0)',
  '--imp-surface-overlay': 'oklch(1.000 0.000 0)',
  '--imp-scrim': 'oklch(0.100 0.000 0 / 0.58)',
  '--imp-fg': 'oklch(0.000 0.000 0)',
  '--imp-fg-muted': 'oklch(0.275 0.008 250)',
  '--imp-fg-subtle': 'oklch(0.355 0.008 250)',
  '--imp-border': 'oklch(0.455 0.008 250)',
  '--imp-border-strong': 'oklch(0.360 0.008 250)',
  '--imp-accent': 'oklch(0.345 0.072 270)',
  '--imp-accent-fg': 'oklch(1.000 0.000 0)',
  '--imp-accent-text': 'oklch(0.325 0.068 270)',
  '--imp-ok': 'oklch(0.370 0.098 150)',
  '--imp-warn': 'oklch(0.385 0.078 68)',
  '--imp-danger': 'oklch(0.380 0.142 27)',
  '--imp-info': 'oklch(0.365 0.078 236)',
  '--imp-chart-1': 'oklch(0.370 0.175 272)',
  '--imp-chart-2': 'oklch(0.530 0.105 80)',
  '--imp-chart-3': 'oklch(0.520 0.085 216)',
  '--imp-chart-4': 'oklch(0.290 0.085 338)',
  '--imp-chart-5': 'oklch(0.530 0.175 356)',
  '--imp-chart-6': 'oklch(0.510 0.175 298)',
  '--imp-chart-7': 'oklch(0.470 0.065 140)',
  '--imp-chart-8': 'oklch(0.355 0.018 250)',
  '--imp-chart-seq-low': 'oklch(0.915 0.024 195)',
  '--imp-chart-seq-mid': 'oklch(0.585 0.095 232)',
  '--imp-chart-seq-high': 'oklch(0.285 0.120 272)',
  '--imp-chart-div-neg': 'oklch(0.395 0.130 255)',
  '--imp-chart-div-pos': 'oklch(0.425 0.118 44)',
};

const HC_DARK: ColorPalette = {
  '--imp-bg': 'oklch(0.000 0.000 0)',
  '--imp-surface-1': 'oklch(0.120 0.004 250)',
  '--imp-surface-2': 'oklch(0.165 0.005 250)',
  '--imp-surface-3': 'oklch(0.210 0.006 250)',
  '--imp-surface-4': 'oklch(0.255 0.007 250)',
  '--imp-surface-overlay': 'oklch(0.205 0.006 250)',
  '--imp-scrim': 'oklch(0.000 0.000 0 / 0.78)',
  '--imp-fg': 'oklch(1.000 0.000 0)',
  '--imp-fg-muted': 'oklch(0.915 0.005 250)',
  '--imp-fg-subtle': 'oklch(0.855 0.005 250)',
  '--imp-border': 'oklch(0.785 0.006 250)',
  '--imp-border-strong': 'oklch(0.795 0.006 250)',
  '--imp-accent': 'oklch(0.858 0.052 270)',
  '--imp-accent-fg': 'oklch(0.000 0.000 0)',
  '--imp-accent-text': 'oklch(0.868 0.048 270)',
  '--imp-ok': 'oklch(0.855 0.128 150)',
  '--imp-warn': 'oklch(0.880 0.115 82)',
  '--imp-danger': 'oklch(0.855 0.060 25)',
  '--imp-info': 'oklch(0.860 0.080 228)',
  '--imp-chart-1': 'oklch(0.872 0.068 236)',
  '--imp-chart-2': 'oklch(0.925 0.185 108)',
  '--imp-chart-3': 'oklch(0.755 0.145 172)',
  '--imp-chart-4': 'oklch(0.785 0.175 320)',
  '--imp-chart-5': 'oklch(0.785 0.145 68)',
  '--imp-chart-6': 'oklch(0.775 0.065 312)',
  '--imp-chart-7': 'oklch(0.766 0.107 128)',
  '--imp-chart-8': 'oklch(0.968 0.014 250)',
  '--imp-chart-seq-low': 'oklch(0.295 0.065 278)',
  '--imp-chart-seq-mid': 'oklch(0.615 0.088 206)',
  '--imp-chart-seq-high': 'oklch(0.920 0.098 94)',
  '--imp-chart-div-neg': 'oklch(0.805 0.095 252)',
  '--imp-chart-div-pos': 'oklch(0.820 0.098 50)',
};

const BUILTIN_MAP = new Map<string, BuiltinThemeDef>([
  [
    'default',
    {
      summary: Object.freeze({
        id: 'default',
        title: 'Default',
        description:
          'Calm whisper-warm porcelain & obsidian workbench with restrained slate-indigo accent.',
        mode: 'both',
      }),
      light: DEFAULT_LIGHT,
      dark: DEFAULT_DARK,
      fontSans: DEFAULT_FONT_SANS,
      fontMono: DEFAULT_FONT_MONO,
    },
  ],
  [
    'warm-paper',
    {
      summary: Object.freeze({
        id: 'warm-paper',
        title: 'Warm Paper',
        description:
          'Low-blue warm stone surface with terracotta accent (light & dark).',
        mode: 'both',
      }),
      light: {
        ...DEFAULT_LIGHT,
        '--imp-bg': 'oklch(0.936 0.013 78)',
        '--imp-surface-1': 'oklch(0.966 0.009 80)',
        '--imp-surface-2': 'oklch(0.996 0.004 84)',
        '--imp-surface-3': 'oklch(0.906 0.015 76)',
        '--imp-surface-4': 'oklch(0.876 0.018 75)',
        '--imp-surface-overlay': 'oklch(0.998 0.001 84)',
        '--imp-scrim': 'oklch(0.190 0.016 65 / 0.42)',
        '--imp-fg': 'oklch(0.210 0.018 60)',
        '--imp-fg-muted': 'oklch(0.410 0.018 62)',
        '--imp-fg-subtle': 'oklch(0.470 0.016 64)',
        '--imp-border': 'oklch(0.810 0.018 74)',
        '--imp-border-strong': 'oklch(0.540 0.018 68)',
        '--imp-accent': 'oklch(0.475 0.135 38)',
        '--imp-accent-fg': 'oklch(0.994 0.003 75)',
        '--imp-accent-text': 'oklch(0.445 0.128 38)',
        '--imp-ok': 'oklch(0.470 0.120 150)',
        '--imp-warn': 'oklch(0.490 0.102 68)',
        '--imp-danger': 'oklch(0.480 0.172 27)',
        '--imp-info': 'oklch(0.470 0.100 236)',
      },
      dark: {
        ...DEFAULT_DARK,
        '--imp-bg': 'oklch(0.150 0.010 65)',
        '--imp-surface-1': 'oklch(0.190 0.011 65)',
        '--imp-surface-2': 'oklch(0.230 0.012 65)',
        '--imp-surface-3': 'oklch(0.272 0.013 65)',
        '--imp-surface-4': 'oklch(0.315 0.015 65)',
        '--imp-surface-overlay': 'oklch(0.262 0.013 65)',
        '--imp-scrim': 'oklch(0.065 0.008 65 / 0.64)',
        '--imp-fg': 'oklch(0.938 0.012 78)',
        '--imp-fg-muted': 'oklch(0.842 0.013 75)',
        '--imp-fg-subtle': 'oklch(0.782 0.012 75)',
        '--imp-border': 'oklch(0.370 0.016 65)',
        '--imp-border-strong': 'oklch(0.718 0.014 65)',
        '--imp-accent': 'oklch(0.785 0.112 58)',
        '--imp-accent-fg': 'oklch(0.145 0.010 60)',
        '--imp-accent-text': 'oklch(0.805 0.102 60)',
        '--imp-ok': 'oklch(0.775 0.138 150)',
        '--imp-warn': 'oklch(0.808 0.128 80)',
        '--imp-danger': 'oklch(0.768 0.118 25)',
        '--imp-info': 'oklch(0.782 0.105 230)',
      },
      hcLightAccent: {
        '--imp-accent': 'oklch(0.355 0.102 38)',
        '--imp-accent-text': 'oklch(0.335 0.095 38)',
      },
      hcDarkAccent: {
        '--imp-accent': 'oklch(0.855 0.082 62)',
        '--imp-accent-text': 'oklch(0.865 0.076 62)',
      },
      fontSans: DEFAULT_FONT_SANS,
      fontMono: DEFAULT_FONT_MONO,
    },
  ],
  [
    'terminal',
    {
      summary: Object.freeze({
        id: 'terminal',
        title: 'Terminal',
        description:
          'Crisp 2px/4px mono-forward high-density telemetry (light & dark).',
        mode: 'both',
      }),
      light: {
        ...DEFAULT_LIGHT,
        '--imp-bg': 'oklch(0.938 0.006 175)',
        '--imp-surface-1': 'oklch(0.968 0.004 175)',
        '--imp-surface-2': 'oklch(0.998 0.001 175)',
        '--imp-surface-3': 'oklch(0.908 0.008 175)',
        '--imp-surface-4': 'oklch(0.878 0.010 175)',
        '--imp-surface-overlay': 'oklch(1.000 0.000 0)',
        '--imp-scrim': 'oklch(0.175 0.014 175 / 0.46)',
        '--imp-fg': 'oklch(0.195 0.016 180)',
        '--imp-fg-muted': 'oklch(0.410 0.014 180)',
        '--imp-fg-subtle': 'oklch(0.470 0.012 180)',
        '--imp-border': 'oklch(0.805 0.012 175)',
        '--imp-border-strong': 'oklch(0.540 0.014 175)',
        '--imp-accent': 'oklch(0.470 0.088 172)',
        '--imp-accent-fg': 'oklch(0.995 0.002 175)',
        '--imp-accent-text': 'oklch(0.445 0.084 172)',
        '--imp-ok': 'oklch(0.470 0.126 150)',
        '--imp-warn': 'oklch(0.490 0.104 68)',
        '--imp-danger': 'oklch(0.480 0.175 27)',
        '--imp-info': 'oklch(0.470 0.100 236)',
      },
      dark: {
        ...DEFAULT_DARK,
        '--imp-bg': 'oklch(0.132 0.008 175)',
        '--imp-surface-1': 'oklch(0.172 0.009 175)',
        '--imp-surface-2': 'oklch(0.212 0.010 175)',
        '--imp-surface-3': 'oklch(0.255 0.011 175)',
        '--imp-surface-4': 'oklch(0.300 0.012 175)',
        '--imp-surface-overlay': 'oklch(0.245 0.011 175)',
        '--imp-scrim': 'oklch(0.055 0.008 175 / 0.70)',
        '--imp-fg': 'oklch(0.940 0.010 170)',
        '--imp-fg-muted': 'oklch(0.836 0.011 170)',
        '--imp-fg-subtle': 'oklch(0.776 0.010 170)',
        '--imp-border': 'oklch(0.355 0.014 175)',
        '--imp-border-strong': 'oklch(0.710 0.012 175)',
        '--imp-accent': 'oklch(0.785 0.122 165)',
        '--imp-accent-fg': 'oklch(0.130 0.010 170)',
        '--imp-accent-text': 'oklch(0.800 0.118 165)',
        '--imp-ok': 'oklch(0.780 0.142 150)',
        '--imp-warn': 'oklch(0.805 0.130 78)',
        '--imp-danger': 'oklch(0.765 0.120 25)',
        '--imp-info': 'oklch(0.780 0.108 230)',
      },
      hcLightAccent: {
        '--imp-accent': 'oklch(0.355 0.065 172)',
        '--imp-accent-text': 'oklch(0.335 0.062 172)',
      },
      hcDarkAccent: {
        '--imp-accent': 'oklch(0.855 0.102 165)',
        '--imp-accent-text': 'oklch(0.865 0.096 165)',
      },
      fontSans: DEFAULT_FONT_MONO,
      fontMono: DEFAULT_FONT_MONO,
    },
  ],
  [
    'terminal-one-dark',
    {
      summary: Object.freeze({
        id: 'terminal-one-dark',
        title: 'Terminal One Dark',
        description:
          'Crisp 2px/4px mono-forward Atom One Dark palette (default dark, with One Light companion).',
        mode: 'both',
      }),
      light: {
        ...DEFAULT_LIGHT,
        '--imp-bg': 'oklch(0.938 0.004 264)',
        '--imp-surface-1': 'oklch(0.968 0.003 264)',
        '--imp-surface-2': 'oklch(0.998 0.000 0)',
        '--imp-surface-3': 'oklch(0.908 0.006 264)',
        '--imp-surface-4': 'oklch(0.878 0.008 264)',
        '--imp-surface-overlay': 'oklch(1.000 0.000 0)',
        '--imp-scrim': 'oklch(0.180 0.014 264 / 0.46)',
        '--imp-fg': 'oklch(0.205 0.014 268)',
        '--imp-fg-muted': 'oklch(0.410 0.014 266)',
        '--imp-fg-subtle': 'oklch(0.470 0.012 265)',
        '--imp-border': 'oklch(0.810 0.010 264)',
        '--imp-border-strong': 'oklch(0.540 0.014 264)',
        '--imp-accent': 'oklch(0.465 0.150 260)',
        '--imp-accent-fg': 'oklch(0.995 0.002 264)',
        '--imp-accent-text': 'oklch(0.440 0.145 260)',
        '--imp-ok': 'oklch(0.470 0.122 145)',
        '--imp-warn': 'oklch(0.490 0.104 70)',
        '--imp-danger': 'oklch(0.480 0.168 26)',
        '--imp-info': 'oklch(0.470 0.098 236)',
        '--imp-chart-div-neg': 'oklch(0.465 0.138 258)',
        '--imp-chart-div-pos': 'oklch(0.505 0.118 52)',
      },
      dark: {
        ...DEFAULT_DARK,
        '--imp-bg': 'oklch(0.263 0.013 258)',
        '--imp-surface-1': 'oklch(0.293 0.016 264)',
        '--imp-surface-2': 'oklch(0.313 0.020 266)',
        '--imp-surface-3': 'oklch(0.345 0.020 262)',
        '--imp-surface-4': 'oklch(0.376 0.022 265)',
        '--imp-surface-overlay': 'oklch(0.364 0.021 264)',
        '--imp-scrim': 'oklch(0.060 0.008 264 / 0.70)',
        '--imp-fg': 'oklch(0.964 0.007 263)',
        '--imp-fg-muted': 'oklch(0.873 0.014 263)',
        '--imp-fg-subtle': 'oklch(0.814 0.018 263)',
        '--imp-border': 'oklch(0.400 0.022 265)',
        '--imp-border-strong': 'oklch(0.755 0.018 263)',
        '--imp-accent': 'oklch(0.748 0.120 245)',
        '--imp-accent-fg': 'oklch(0.155 0.012 264)',
        '--imp-accent-text': 'oklch(0.812 0.100 245)',
        '--imp-ok': 'oklch(0.768 0.110 133)',
        '--imp-warn': 'oklch(0.818 0.097 80)',
        '--imp-danger': 'oklch(0.770 0.120 22)',
        '--imp-info': 'oklch(0.750 0.092 206)',
        '--imp-chart-1': 'oklch(0.723 0.157 240)',
        '--imp-chart-2': 'oklch(0.910 0.176 102)',
        '--imp-chart-3': 'oklch(0.847 0.106 186)',
        '--imp-chart-4': 'oklch(0.724 0.171 338)',
        '--imp-chart-5': 'oklch(0.721 0.190 50)',
        '--imp-chart-6': 'oklch(0.821 0.087 276)',
        '--imp-chart-7': 'oklch(0.914 0.156 145)',
        '--imp-chart-8': 'oklch(0.955 0.019 267)',
        '--imp-chart-div-neg': 'oklch(0.748 0.120 245)',
        '--imp-chart-div-pos': 'oklch(0.758 0.100 62)',
      },
      hcLightAccent: {
        '--imp-accent': 'oklch(0.355 0.125 260)',
        '--imp-accent-text': 'oklch(0.335 0.120 260)',
      },
      hcDarkAccent: {
        '--imp-accent': 'oklch(0.855 0.068 245)',
        '--imp-accent-text': 'oklch(0.865 0.062 245)',
      },
      fontSans: DEFAULT_FONT_MONO,
      fontMono: DEFAULT_FONT_MONO,
    },
  ],
]);

/** Default built-in theme and color scheme applied when no explicit preference is stored. */
export const DEFAULT_THEME_ID = 'terminal-one-dark';
/** Default color-scheme preference paired with `DEFAULT_THEME_ID`. */
export const DEFAULT_COLOR_SCHEME: ColorSchemePref = 'dark';

/** Ordered IDs of the 4 verified built-in themes shipped in `ui/theme/themes/`. */
export const BUILTIN_THEME_IDS: readonly string[] = Object.freeze([
  'default',
  'warm-paper',
  'terminal',
  'terminal-one-dark',
]);

// ── Boundary validation: validateThemeManifest ──

function isPlainRecord(v: unknown): v is Record<string, unknown> {
  if (typeof v !== 'object' || v === null || Array.isArray(v)) return false;
  const proto: unknown = Object.getPrototypeOf(v);
  return proto === Object.prototype || proto === null;
}

function utf8Length(text: string): number {
  return new TextEncoder().encode(text).byteLength;
}

function validateTokenBlock(
  blockName: 'light' | 'dark' | 'shared',
  rawBlock: unknown,
  diags: ThemeDiagnostic[],
): Record<string, string> | null {
  if (!isPlainRecord(rawBlock)) {
    diags.push({
      path: blockName,
      code: 'E_SYNTAX',
      severity: 'error',
      message: `${blockName} must be a plain token map object`,
    });
    return null;
  }
  const clean: Record<string, string> = {};
  for (const key of Object.getOwnPropertyNames(rawBlock)) {
    const path = `${blockName}.${key}`;
    if (USER_OWNED_KEYS.has(key)) {
      diags.push({
        path,
        code: 'E_USER_OWNED_PREF',
        severity: 'error',
        message: `${key} is a user-owned accessibility preference and cannot be set by a theme`,
      });
      continue;
    }
    if (!TOKEN_SET.has(key)) {
      diags.push({
        path,
        code: 'E_UNKNOWN_TOKEN',
        severity: 'error',
        message: `unknown or derived (non-settable) token "${key}"`,
      });
      continue;
    }
    const isColor = COLOR_TOKEN_SET.has(key);
    if (blockName === 'shared' && isColor) {
      diags.push({
        path,
        code: 'E_SYNTAX',
        severity: 'error',
        message: `color token "${key}" must be declared in light/dark maps, not shared`,
      });
      continue;
    }
    const rawVal = rawBlock[key];
    if (typeof rawVal !== 'string') {
      diags.push({
        path,
        code: 'E_SYNTAX',
        severity: 'error',
        message: `token "${key}" value must be a string`,
      });
      continue;
    }
    const val = rawVal.trim();
    if (
      !val ||
      !PRINTABLE_ASCII_RE.test(val) ||
      UNSAFE_CHARS_RE.test(val) ||
      UNSAFE_FN_RE.test(val)
    ) {
      diags.push({
        path,
        code: 'E_UNSAFE_VALUE',
        severity: 'error',
        message: `token "${key}" contains a forbidden or non-literal CSS construct`,
      });
      continue;
    }
    if (VAR_FN_RE.test(val)) {
      diags.push({
        path,
        code: 'E_UNSAFE_VALUE',
        severity: 'error',
        message: `token "${key}" cannot use var(); ThemeManifest requires static literals`,
      });
      continue;
    }
    if (isColor) {
      const parsed = parseColorLiteral(val);
      if (!parsed) {
        diags.push({
          path,
          code: 'E_SYNTAX',
          severity: 'error',
          message: `token "${key}" must be an oklch(L C H [/ A]) or #rrggbb literal`,
        });
        continue;
      }
      if (key === '--imp-scrim') {
        if (parsed.alpha < 0.1 || parsed.alpha > 0.95) {
          diags.push({
            path,
            code: 'E_SYNTAX',
            severity: 'error',
            message: '--imp-scrim alpha must lie in [0.10, 0.95]',
          });
          continue;
        }
      } else if (parsed.alpha < 0.9999) {
        diags.push({
          path,
          code: 'E_SYNTAX',
          severity: 'error',
          message: `color token "${key}" must be opaque (alpha = 1)`,
        });
        continue;
      }
      if (!isInSrgbGamut(parsed.lin)) {
        diags.push({
          path,
          code: 'E_OUT_OF_GAMUT',
          severity: 'error',
          message: `token "${key}" (${val}) falls outside linear sRGB [0, 1]`,
        });
        continue;
      }
      clean[key] = val;
    } else {
      const err = validateNonColorToken(key as ThemeNonColorToken, val);
      if (err) {
        diags.push({
          path,
          code: err.code,
          severity: 'error',
          message: err.message,
        });
        continue;
      }
      // Normalize unitless '0' radius to '0px' so calc(var(--imp-radius-*) +/- Npx) stays valid.
      clean[key] = val === '0' && key.startsWith('--imp-radius-') ? '0px' : val;
    }
  }
  return clean;
}

const ALL_SURFACES: readonly ThemeColorToken[] = [
  '--imp-bg',
  '--imp-surface-1',
  '--imp-surface-2',
  '--imp-surface-3',
  '--imp-surface-4',
  '--imp-surface-overlay',
];
const SUBTLE_SURFACES: readonly ThemeColorToken[] = [
  '--imp-bg',
  '--imp-surface-1',
  '--imp-surface-2',
  '--imp-surface-3',
  '--imp-surface-overlay',
];
const UI_SURFACES: readonly ThemeColorToken[] = [
  '--imp-bg',
  '--imp-surface-1',
  '--imp-surface-2',
];
const STATUS_TOKENS: readonly ThemeColorToken[] = [
  '--imp-ok',
  '--imp-warn',
  '--imp-danger',
  '--imp-info',
];
const CHART_TOKENS: readonly ThemeColorToken[] = [
  '--imp-chart-1',
  '--imp-chart-2',
  '--imp-chart-3',
  '--imp-chart-4',
  '--imp-chart-5',
  '--imp-chart-6',
  '--imp-chart-7',
  '--imp-chart-8',
];

function auditSchemePalette(
  scheme: 'light' | 'dark',
  merged: ColorPalette,
  strict: boolean,
  diags: ThemeDiagnostic[],
): void {
  const parsed: Record<ThemeColorToken, ParsedColor> = {} as Record<
    ThemeColorToken,
    ParsedColor
  >;
  for (const tok of THEME_COLOR_TOKENS) {
    parsed[tok] = parseColorLiteral(merged[tok])!;
  }

  const pushText = (
    path: string,
    cr: number,
    required: number,
    label: string,
  ): void => {
    if (cr >= required) return;
    const isError = strict || cr < 3.0;
    diags.push({
      path: `${scheme}.${path}`,
      code: 'E_CONTRAST_AA',
      severity: isError ? 'error' : 'warn',
      message: `${label} contrast ${cr.toFixed(2)}:1 < ${required.toFixed(1)}:1`,
    });
  };

  const pushUi = (
    path: string,
    cr: number,
    label: string,
    alwaysError: boolean,
  ): void => {
    if (cr >= 3.0) return;
    diags.push({
      path: `${scheme}.${path}`,
      code: 'E_CONTRAST_UI',
      severity: strict || alwaysError ? 'error' : 'warn',
      message: `${label} non-text contrast ${cr.toFixed(2)}:1 < 3.0:1`,
    });
  };

  const fg = parsed['--imp-fg'].lin;
  const muted = parsed['--imp-fg-muted'].lin;
  const subtle = parsed['--imp-fg-subtle'].lin;
  const accent = parsed['--imp-accent'].lin;
  const accentText = parsed['--imp-accent-text'].lin;
  const borderStrong = parsed['--imp-border-strong'].lin;
  const selectedLin = labToLinSrgb(
    mixLab(
      parsed['--imp-accent'].lab,
      scheme === 'light' ? 0.07 : 0.13,
      parsed['--imp-surface-2'].lab,
    ),
  );
  const focusRingLin = labToLinSrgb(
    mixLab(parsed['--imp-accent'].lab, 0.84, parsed['--imp-surface-2'].lab),
  );

  for (const s of ALL_SURFACES) {
    const bg = parsed[s].lin;
    pushText('--imp-fg', wcagContrast(fg, bg), 7.0, `--imp-fg on ${s}`);
    pushText(
      '--imp-fg-muted',
      wcagContrast(muted, bg),
      4.5,
      `--imp-fg-muted on ${s}`,
    );
  }
  pushText(
    '--imp-fg',
    wcagContrast(fg, selectedLin),
    7.0,
    '--imp-fg on --imp-state-selected',
  );
  for (const s of SUBTLE_SURFACES) {
    const bg = parsed[s].lin;
    pushText(
      '--imp-fg-subtle',
      wcagContrast(subtle, bg),
      4.5,
      `--imp-fg-subtle on ${s}`,
    );
    pushText(
      '--imp-accent-text',
      wcagContrast(accentText, bg),
      4.5,
      `--imp-accent-text on ${s}`,
    );
    pushUi(
      '--imp-border-strong',
      wcagContrast(borderStrong, bg),
      `--imp-border-strong on ${s}`,
      true,
    );
    pushUi(
      '--imp-accent',
      Math.min(wcagContrast(accent, bg), wcagContrast(focusRingLin, bg)),
      `--imp-focus-ring on ${s}`,
      true,
    );
  }

  pushText(
    '--imp-accent-fg',
    wcagContrast(parsed['--imp-accent-fg'].lin, accent),
    4.5,
    '--imp-accent-fg on --imp-accent',
  );

  const statusFg = labToLinSrgb(
    scheme === 'light' ? oklchToLab(0.995, 0, 0) : oklchToLab(0.12, 0.004, 265),
  );
  const softWeight = scheme === 'light' ? 0.09 : 0.15;
  const onSoftWeight = scheme === 'light' ? 0.62 : 0.6;
  const s2Lab = parsed['--imp-surface-2'].lab;
  const fgLab = parsed['--imp-fg'].lab;

  for (const st of ['--imp-accent', ...STATUS_TOKENS] as const) {
    if (st !== '--imp-accent') {
      pushText(
        st,
        wcagContrast(statusFg, parsed[st].lin),
        4.5,
        `solid ink on ${st}`,
      );
    }
    const softLin = labToLinSrgb(mixLab(parsed[st].lab, softWeight, s2Lab));
    const onSoftLin = labToLinSrgb(mixLab(fgLab, onSoftWeight, parsed[st].lab));
    pushText(
      st,
      wcagContrast(onSoftLin, softLin),
      4.5,
      `on-soft ink on ${st}-soft`,
    );
  }

  for (const s of UI_SURFACES) {
    const bg = parsed[s].lin;
    for (const st of STATUS_TOKENS) {
      pushUi(st, wcagContrast(parsed[st].lin, bg), `${st} on ${s}`, false);
    }
    for (const ch of CHART_TOKENS) {
      pushUi(ch, wcagContrast(parsed[ch].lin, bg), `${ch} on ${s}`, false);
    }
  }

  const cvdSeverity: 'error' | 'warn' = strict ? 'error' : 'warn';
  const pushCvd = (tok: ThemeColorToken, message: string): void => {
    diags.push({
      path: `${scheme}.${tok}`,
      code: 'E_CVD_PAIR',
      severity: cvdSeverity,
      message,
    });
  };
  for (let i = 0; i < CHART_TOKENS.length; i++) {
    const ci = CHART_TOKENS[i]!;
    for (let j = i + 1; j < CHART_TOKENS.length; j++) {
      const cj = CHART_TOKENS[j]!;
      const primary = i < 4 && j < 4;
      const minNormal = primary ? 0.17 : 0.12;
      const minCvd = primary ? 0.095 : 0.07;
      const dn = deltaEOk(parsed[ci].lab, parsed[cj].lab);
      if (dn < minNormal) {
        pushCvd(
          cj,
          `${ci} vs ${cj} dE_OK ${dn.toFixed(3)} < ${minNormal.toFixed(3)}`,
        );
      }
      for (const [kind, mat] of Object.entries(MACHADO_CVD)) {
        const d = deltaEOk(
          applyCvdLab(parsed[ci].lin, mat),
          applyCvdLab(parsed[cj].lin, mat),
        );
        if (d < minCvd) {
          pushCvd(
            cj,
            `${ci} vs ${cj} ${kind} dE_OK ${d.toFixed(3)} < ${minCvd.toFixed(3)}`,
          );
        }
      }
    }
    if (i < 4) {
      for (const st of ['--imp-danger', '--imp-warn', '--imp-ok'] as const) {
        const d = deltaEOk(parsed[ci].lab, parsed[st].lab);
        if (d < 0.12) {
          pushCvd(
            ci,
            `${ci} collides with ${st} (dE_OK ${d.toFixed(3)} < 0.120)`,
          );
        }
      }
    }
  }

  const divNeg = parsed['--imp-chart-div-neg'].lin;
  const divPos = parsed['--imp-chart-div-pos'].lin;
  for (const [kind, mat] of Object.entries(MACHADO_CVD)) {
    const d = deltaEOk(applyCvdLab(divNeg, mat), applyCvdLab(divPos, mat));
    if (d < 0.14) {
      diags.push({
        path: `${scheme}.--imp-chart-div-pos`,
        code: 'E_CVD_PAIR',
        severity: cvdSeverity,
        message: `diverging poles ${kind} dE_OK ${d.toFixed(3)} < 0.140`,
      });
    }
  }
}

/** Strictly validate an untrusted JSON `ThemeManifest` (literal-only, sRGB gamut, WCAG AA, CVD). */
export function validateThemeManifest(
  raw: unknown,
  opts?: ValidateThemeOptions,
): ThemeValidationResult {
  const diags: ThemeDiagnostic[] = [];
  const strict = opts?.strictContrast ?? true;

  let candidate: unknown = raw;
  if (typeof raw === 'string') {
    if (utf8Length(raw) > MAX_THEME_MANIFEST_BYTES) {
      return {
        ok: false,
        diagnostics: Object.freeze([
          {
            path: '',
            code: 'E_SYNTAX',
            severity: 'error',
            message: `theme.json exceeds ${MAX_THEME_MANIFEST_BYTES} byte limit`,
          },
        ]),
      };
    }
    try {
      candidate = JSON.parse(raw) as unknown;
    } catch {
      return {
        ok: false,
        diagnostics: Object.freeze([
          {
            path: '',
            code: 'E_SYNTAX',
            severity: 'error',
            message: 'invalid JSON in theme.json',
          },
        ]),
      };
    }
  }

  if (!isPlainRecord(candidate)) {
    return {
      ok: false,
      diagnostics: Object.freeze([
        {
          path: '',
          code: 'E_SYNTAX',
          severity: 'error',
          message: 'ThemeManifest must be a plain object',
        },
      ]),
    };
  }

  try {
    if (utf8Length(JSON.stringify(candidate)) > MAX_THEME_MANIFEST_BYTES) {
      return {
        ok: false,
        diagnostics: Object.freeze([
          {
            path: '',
            code: 'E_SYNTAX',
            severity: 'error',
            message: `theme.json exceeds ${MAX_THEME_MANIFEST_BYTES} byte limit`,
          },
        ]),
      };
    }
  } catch {
    return {
      ok: false,
      diagnostics: Object.freeze([
        {
          path: '',
          code: 'E_SYNTAX',
          severity: 'error',
          message: 'ThemeManifest is not serializable',
        },
      ]),
    };
  }

  for (const key of Object.getOwnPropertyNames(candidate)) {
    if (USER_OWNED_KEYS.has(key)) {
      diags.push({
        path: key,
        code: 'E_USER_OWNED_PREF',
        severity: 'error',
        message: `"${key}" is a user-owned accessibility preference and forbidden in ThemeManifest`,
      });
    } else if (!MANIFEST_TOP_KEYS.has(key)) {
      diags.push({
        path: key,
        code: 'E_UNKNOWN_TOKEN',
        severity: 'error',
        message: `unknown top-level ThemeManifest property "${key}"`,
      });
    }
  }

  if (candidate['schemaVersion'] !== 1) {
    diags.push({
      path: 'schemaVersion',
      code: 'E_SYNTAX',
      severity: 'error',
      message: 'schemaVersion must equal 1',
    });
  }

  const id = candidate['id'];
  if (typeof id !== 'string' || !THEME_ID_RE.test(id)) {
    diags.push({
      path: 'id',
      code: 'E_SYNTAX',
      severity: 'error',
      message: 'id must match /^[a-z][a-z0-9-]{1,31}$/',
    });
  }

  const title = candidate['title'];
  const cleanTitle = typeof title === 'string' ? title.trim() : '';
  if (
    !cleanTitle ||
    cleanTitle.length > 64 ||
    /[\x00-\x1f\x7f]/.test(cleanTitle)
  ) {
    diags.push({
      path: 'title',
      code: 'E_SYNTAX',
      severity: 'error',
      message: 'title must be a 1..64 char string without control characters',
    });
  }

  const desc = candidate['description'];
  let cleanDesc: string | undefined;
  if (desc !== undefined) {
    if (
      typeof desc !== 'string' ||
      desc.length > 240 ||
      /[\x00-\x1f\x7f]/.test(desc)
    ) {
      diags.push({
        path: 'description',
        code: 'E_SYNTAX',
        severity: 'error',
        message:
          'description must be a <= 240 char string without control characters',
      });
    } else {
      cleanDesc = desc;
    }
  }

  const mode = candidate['mode'];
  const validMode = mode === 'both' || mode === 'light' || mode === 'dark';
  if (!validMode) {
    diags.push({
      path: 'mode',
      code: 'E_SYNTAX',
      severity: 'error',
      message: "mode must be 'both', 'light', or 'dark'",
    });
  }

  const light =
    candidate['light'] !== undefined
      ? validateTokenBlock('light', candidate['light'], diags)
      : undefined;
  const dark =
    candidate['dark'] !== undefined
      ? validateTokenBlock('dark', candidate['dark'], diags)
      : undefined;
  const shared =
    candidate['shared'] !== undefined
      ? validateTokenBlock('shared', candidate['shared'], diags)
      : undefined;

  if (mode === 'light' && dark && Object.keys(dark).length > 0) {
    diags.push({
      path: 'dark',
      code: 'E_SYNTAX',
      severity: 'error',
      message: "mode 'light' manifest must not supply dark overrides",
    });
  }
  if (mode === 'dark' && light && Object.keys(light).length > 0) {
    diags.push({
      path: 'light',
      code: 'E_SYNTAX',
      severity: 'error',
      message: "mode 'dark' manifest must not supply light overrides",
    });
  }

  const hasSyntaxError = diags.some((d) => d.severity === 'error');
  if (!hasSyntaxError && validMode) {
    if (mode === 'both' || mode === 'light') {
      auditSchemePalette(
        'light',
        mergeColors(DEFAULT_LIGHT, light ?? undefined),
        strict,
        diags,
      );
    }
    if (mode === 'both' || mode === 'dark') {
      auditSchemePalette(
        'dark',
        mergeColors(DEFAULT_DARK, dark ?? undefined),
        strict,
        diags,
      );
    }
  }

  const frozenDiags = Object.freeze(diags);
  if (frozenDiags.some((d) => d.severity === 'error')) {
    return {ok: false, diagnostics: frozenDiags};
  }

  const manifest: ThemeManifest = Object.freeze({
    schemaVersion: 1 as const,
    id: id as string,
    title: cleanTitle,
    ...(cleanDesc !== undefined ? {description: cleanDesc} : {}),
    mode: mode as 'both' | 'light' | 'dark',
    ...(light
      ? {
          light: Object.freeze(light) as Partial<
            Readonly<Record<ThemeTokenName, string>>
          >,
        }
      : {}),
    ...(dark
      ? {
          dark: Object.freeze(dark) as Partial<
            Readonly<Record<ThemeTokenName, string>>
          >,
        }
      : {}),
    ...(shared
      ? {
          shared: Object.freeze(shared) as Partial<
            Readonly<Record<ThemeNonColorToken, string>>
          >,
        }
      : {}),
  });

  return {ok: true, manifest, diagnostics: frozenDiags};
}

function mergeColors(
  base: ColorPalette,
  overrides?: Partial<Readonly<Record<string, string>>>,
): ColorPalette {
  if (!overrides) return base;
  const next: Record<string, string> = {...base};
  for (const tok of THEME_COLOR_TOKENS) {
    const v = overrides[tok];
    if (typeof v === 'string') next[tok] = v;
  }
  return next as ColorPalette;
}

// ── Runtime registry, adoptedStyleSheets emission, user prefs & resolved theme ──

interface CustomThemeEntry {
  readonly manifest: ThemeManifest;
  readonly summary: ThemeSummary;
  readonly light: ColorPalette;
  readonly dark: ColorPalette;
  readonly fontSans: Readonly<Record<'light' | 'dark', string>>;
  readonly fontMono: Readonly<Record<'light' | 'dark', string>>;
  sheet: CSSStyleSheet | null;
}

const customThemes = new Map<string, CustomThemeEntry>();
const listeners = new Set<(theme: ResolvedTheme) => void>();

let currentThemeId = DEFAULT_THEME_ID;
let currentUserPrefs: UserPrefs = Object.freeze({
  density: 1,
  textScale: 1,
  motionScale: 'system',
  contrast: 'system',
  colorScheme: DEFAULT_COLOR_SCHEME,
});
let revision = 0;
let cachedResolved: ResolvedTheme | null = null;
let hydrated = false;
let mediaBound = false;
let switchingRaf: number | null = null;
let pendingStoredThemeId: string | null = null;

function hasDom(): boolean {
  return typeof document !== 'undefined' && document.documentElement !== null;
}

function queryMedia(query: string): boolean {
  if (typeof globalThis.matchMedia !== 'function') return false;
  try {
    return globalThis.matchMedia(query).matches;
  } catch {
    return false;
  }
}

function compileManifestCss(
  manifest: ThemeManifest,
  entry: CustomThemeEntry,
): string {
  const decls: string[] = [];
  const shared = manifest.shared ?? {};
  const light = manifest.light ?? {};
  const dark = manifest.dark ?? {};

  if (manifest.mode === 'light') decls.push('color-scheme: light;');
  else if (manifest.mode === 'dark') decls.push('color-scheme: dark;');

  for (const tok of THEME_COLOR_TOKENS) {
    if (light[tok] === undefined && dark[tok] === undefined) continue;
    if (manifest.mode === 'light') {
      decls.push(`${tok}: ${entry.light[tok]};`);
    } else if (manifest.mode === 'dark') {
      decls.push(`${tok}: ${entry.dark[tok]};`);
    } else {
      decls.push(
        `${tok}: light-dark(${entry.light[tok]}, ${entry.dark[tok]});`,
      );
    }
  }

  const lightOnlyDecls: string[] = [];
  const darkOnlyDecls: string[] = [];
  for (const tok of THEME_TOKEN_NAMES) {
    if (COLOR_TOKEN_SET.has(tok)) continue;
    const nonColor = tok as ThemeNonColorToken;
    if (manifest.mode === 'dark') {
      const v = dark[nonColor] ?? shared[nonColor];
      if (v !== undefined) decls.push(`${nonColor}: ${v};`);
    } else if (manifest.mode === 'light') {
      const v = light[nonColor] ?? shared[nonColor];
      if (v !== undefined) decls.push(`${nonColor}: ${v};`);
    } else {
      const lv = light[nonColor] ?? shared[nonColor];
      const dv = dark[nonColor] ?? shared[nonColor];
      if (lv === dv) {
        if (lv !== undefined) decls.push(`${nonColor}: ${lv};`);
      } else {
        if (lv !== undefined) lightOnlyDecls.push(`${nonColor}: ${lv};`);
        if (dv !== undefined) darkOnlyDecls.push(`${nonColor}: ${dv};`);
      }
    }
  }

  // :where(...) keeps specificity at (0,1,1) so html[data-theme][data-contrast='more'] (0,2,1) wins.
  const sel = `html[data-theme='${manifest.id}']`;
  const blocks: string[] = [];
  if (decls.length > 0) {
    blocks.push(`  ${sel} {\n    ${decls.join('\n    ')}\n  }`);
  }
  if (lightOnlyDecls.length > 0) {
    const body = lightOnlyDecls.join('\n    ');
    blocks.push(`  ${sel}:where([data-scheme='light']) {\n    ${body}\n  }`);
    blocks.push(
      `  @media not (prefers-color-scheme: dark) {\n    ${sel}:where(:not([data-scheme='dark'])) {\n      ${lightOnlyDecls.join('\n      ')}\n    }\n  }`,
    );
  }
  if (darkOnlyDecls.length > 0) {
    const body = darkOnlyDecls.join('\n    ');
    blocks.push(`  ${sel}:where([data-scheme='dark']) {\n    ${body}\n  }`);
    blocks.push(
      `  @media (prefers-color-scheme: dark) {\n    ${sel}:where(:not([data-scheme='light'])) {\n      ${darkOnlyDecls.join('\n      ')}\n    }\n  }`,
    );
  }
  return blocks.length > 0 ? `@layer tokens {\n${blocks.join('\n')}\n}` : '';
}

function installCustomSheet(entry: CustomThemeEntry): void {
  if (
    !hasDom() ||
    typeof CSSStyleSheet === 'undefined' ||
    !Array.isArray(document.adoptedStyleSheets)
  ) {
    return;
  }
  const css = compileManifestCss(entry.manifest, entry);
  if (!entry.sheet) {
    entry.sheet = new CSSStyleSheet();
  }
  entry.sheet.replaceSync(css);
  if (!document.adoptedStyleSheets.includes(entry.sheet)) {
    document.adoptedStyleSheets = [...document.adoptedStyleSheets, entry.sheet];
  }
}

/** Validate and register a custom `ThemeManifest` for runtime activation via `adoptedStyleSheets`. */
export function registerTheme(
  manifest: ThemeManifest,
  opts?: ValidateThemeOptions,
): readonly ThemeDiagnostic[] {
  const result = validateThemeManifest(manifest, opts);
  if (!result.ok) return result.diagnostics;
  const valid = result.manifest;
  if (BUILTIN_MAP.has(valid.id)) {
    return Object.freeze([
      {
        path: 'id',
        code: 'E_SYNTAX',
        severity: 'error',
        message: `cannot overwrite built-in theme "${valid.id}"`,
      },
    ]);
  }
  const existing = customThemes.get(valid.id);
  const shared = valid.shared ?? {};
  const light = valid.light ?? {};
  const dark = valid.dark ?? {};
  const entry: CustomThemeEntry = {
    manifest: valid,
    summary: Object.freeze({
      id: valid.id,
      title: valid.title,
      ...(valid.description !== undefined
        ? {description: valid.description}
        : {}),
      mode: valid.mode,
    }),
    light: mergeColors(DEFAULT_LIGHT, light),
    dark: mergeColors(DEFAULT_DARK, dark),
    fontSans: Object.freeze({
      light:
        light['--imp-font-sans'] ??
        shared['--imp-font-sans'] ??
        DEFAULT_FONT_SANS,
      dark:
        dark['--imp-font-sans'] ??
        shared['--imp-font-sans'] ??
        DEFAULT_FONT_SANS,
    }),
    fontMono: Object.freeze({
      light:
        light['--imp-font-mono'] ??
        shared['--imp-font-mono'] ??
        DEFAULT_FONT_MONO,
      dark:
        dark['--imp-font-mono'] ??
        shared['--imp-font-mono'] ??
        DEFAULT_FONT_MONO,
    }),
    sheet: existing?.sheet ?? null,
  };
  customThemes.set(valid.id, entry);
  for (const s of ['light', 'dark'] as const) {
    for (const c of ['normal', 'more'] as const) {
      resolvedPaletteCache.delete(`${valid.id}:${s}:${c}:c`);
    }
  }
  installCustomSheet(entry);
  if (pendingStoredThemeId === valid.id) {
    pendingStoredThemeId = null;
    currentThemeId = valid.id;
    commitChange(true);
  } else if (currentThemeId === valid.id) {
    commitChange(true);
  }
  return result.diagnostics;
}

/** List all built-in and registered custom themes in registration order. */
export function listThemes(): readonly ThemeSummary[] {
  const out: ThemeSummary[] = [];
  for (const b of BUILTIN_MAP.values()) out.push(b.summary);
  for (const c of customThemes.values()) out.push(c.summary);
  return Object.freeze(out);
}

function getEffectiveScheme(
  id: string,
  pref: ColorSchemePref,
): 'light' | 'dark' {
  const custom = customThemes.get(id);
  if (custom?.manifest.mode === 'light') return 'light';
  if (custom?.manifest.mode === 'dark') return 'dark';
  if (pref === 'light' || pref === 'dark') return pref;
  return queryMedia('(prefers-color-scheme: dark)') ? 'dark' : 'light';
}

function getEffectiveContrast(pref: ContrastPref): 'normal' | 'more' {
  if (pref === 'normal' || pref === 'more') return pref;
  return queryMedia('(prefers-contrast: more)') ? 'more' : 'normal';
}

function getEffectiveMotion(pref: number | 'system'): {
  readonly motionScale: number;
  readonly reducedMotion: boolean;
} {
  if (pref === 'system') {
    const reduced = queryMedia('(prefers-reduced-motion: reduce)');
    return {motionScale: reduced ? 0 : 1, reducedMotion: reduced};
  }
  return {motionScale: pref, reducedMotion: pref === 0};
}

function normalizeDensity(v: number): number {
  return Math.round(clamp(v, 0.8, 1.25) * 1000) / 1000;
}

function normalizeTextScale(v: number): number {
  return Math.round(clamp(v, 0.85, 2.0) * 1000) / 1000;
}

function normalizeMotionScale(v: number): number {
  return Math.round(clamp(v, 0, 10) * 1000) / 1000;
}

interface CachedPaletteData {
  readonly colors: Readonly<Record<ThemeColorToken, string>>;
  readonly oklch: Readonly<Record<ThemeColorToken, OklchColor>>;
  readonly chart: readonly [string, string, string, string, string, string, string, string];
  readonly sampleSequential: (t: number) => string;
  readonly sampleDiverging: (t: number) => string;
}

const resolvedPaletteCache = new Map<string, CachedPaletteData>();

function resolvePaletteData(
  cacheKey: string,
  palette: ColorPalette,
  scheme: 'light' | 'dark',
): CachedPaletteData {
  const cached = resolvedPaletteCache.get(cacheKey);
  if (cached) return cached;

  const colors: Record<ThemeColorToken, string> = {} as Record<ThemeColorToken, string>;
  const oklchMap: Record<ThemeColorToken, OklchColor> = {} as Record<ThemeColorToken, OklchColor>;
  const labs: Record<ThemeColorToken, Vec3> = {} as Record<ThemeColorToken, Vec3>;

  for (const tok of THEME_COLOR_TOKENS) {
    const p = parseColorLiteral(palette[tok])!;
    colors[tok] = linToCssColor(p.lin, p.alpha);
    oklchMap[tok] = p.oklch;
    labs[tok] = p.lab;
  }

  const seqLow = labs['--imp-chart-seq-low'];
  const seqMid = labs['--imp-chart-seq-mid'];
  const seqHigh = labs['--imp-chart-seq-high'];
  const divNeg = labs['--imp-chart-div-neg'];
  const divPos = labs['--imp-chart-div-pos'];
  const divZero =
    scheme === 'light'
      ? mixLab(labs['--imp-surface-2'], 0.6, labs['--imp-surface-4'])
      : mixLab(labs['--imp-surface-4'], 0.72, labs['--imp-border']);

  const sampleSequential = (t: number): string => {
    const u = Number.isFinite(t) ? clamp(t, 0, 1) : 0;
    const lab =
      u <= 0.5
        ? mixLab(seqMid, u * 2, seqLow)
        : mixLab(seqHigh, (u - 0.5) * 2, seqMid);
    return linToCssColor(labToLinSrgb(lab), 1);
  };

  const sampleDiverging = (t: number): string => {
    const u = Number.isFinite(t) ? clamp(t, -1, 1) : 0;
    const lab =
      u < 0 ? mixLab(divNeg, -u, divZero) : mixLab(divPos, u, divZero);
    return linToCssColor(labToLinSrgb(lab), 1);
  };

  const data: CachedPaletteData = {
    colors: Object.freeze(colors),
    oklch: Object.freeze(oklchMap),
    chart: Object.freeze([
      colors['--imp-chart-1'],
      colors['--imp-chart-2'],
      colors['--imp-chart-3'],
      colors['--imp-chart-4'],
      colors['--imp-chart-5'],
      colors['--imp-chart-6'],
      colors['--imp-chart-7'],
      colors['--imp-chart-8'],
    ] as const),
    sampleSequential,
    sampleDiverging,
  };
  resolvedPaletteCache.set(cacheKey, data);
  return data;
}

function buildResolvedSnapshot(
  id: string,
  scheme: 'light' | 'dark',
  contrast: 'normal' | 'more',
  rev: number,
): ResolvedTheme {
  const builtin = BUILTIN_MAP.get(id);
  const custom = builtin ? undefined : customThemes.get(id);
  const activeBuiltin =
    builtin ?? (custom ? undefined : BUILTIN_MAP.get('default')!);
  const resolvedId = builtin ? id : custom ? id : 'default';

  let palette: ColorPalette;
  if (contrast === 'more') {
    const baseHc = scheme === 'light' ? HC_LIGHT : HC_DARK;
    const accentOverride =
      scheme === 'light'
        ? activeBuiltin?.hcLightAccent
        : activeBuiltin?.hcDarkAccent;
    palette = accentOverride ? {...baseHc, ...accentOverride} : baseHc;
  } else if (activeBuiltin) {
    palette = scheme === 'light' ? activeBuiltin.light : activeBuiltin.dark;
  } else {
    palette = scheme === 'light' ? custom!.light : custom!.dark;
  }

  const paletteData = resolvePaletteData(
    `${resolvedId}:${scheme}:${contrast}:${custom ? 'c' : 'b'}`,
    palette,
    scheme,
  );

  const motion = getEffectiveMotion(currentUserPrefs.motionScale);
  const fontSans =
    activeBuiltin?.fontSans ?? custom?.fontSans[scheme] ?? DEFAULT_FONT_SANS;
  const fontMono =
    activeBuiltin?.fontMono ?? custom?.fontMono[scheme] ?? DEFAULT_FONT_MONO;

  return Object.freeze({
    id: resolvedId,
    revision: rev,
    scheme,
    contrast,
    density: currentUserPrefs.density,
    textScale: currentUserPrefs.textScale,
    motionScale: motion.motionScale,
    reducedMotion: motion.reducedMotion,
    forcedColors: queryMedia('(forced-colors: active)'),
    colors: paletteData.colors,
    oklch: paletteData.oklch,
    chart: paletteData.chart,
    fontSans,
    fontMono,
    sampleSequential: paletteData.sampleSequential,
    sampleDiverging: paletteData.sampleDiverging,
  });
}

function setAttrIfChanged(root: HTMLElement, name: string, value: string | null): void {
  if (value === null) {
    if (typeof root.hasAttribute !== 'function' || root.hasAttribute(name)) {
      root.removeAttribute(name);
    }
  } else if (typeof root.getAttribute !== 'function' || root.getAttribute(name) !== value) {
    root.setAttribute(name, value);
  }
}

function setStylePropIfChanged(root: HTMLElement, prop: string, value: string | null): void {
  const hasGet = typeof root.style.getPropertyValue === 'function';
  if (value === null) {
    if (!hasGet || root.style.getPropertyValue(prop) !== '') root.style.removeProperty(prop);
  } else if (!hasGet || root.style.getPropertyValue(prop) !== value) {
    root.style.setProperty(prop, value);
  }
}

function stampRoot(
  root: HTMLElement,
  themeId: string,
  prefs: UserPrefs,
  forcedMode?: 'both' | 'light' | 'dark',
): void {
  setAttrIfChanged(root, 'data-theme', themeId);
  setAttrIfChanged(
    root,
    'data-contrast',
    prefs.contrast === 'normal' || prefs.contrast === 'more' ? prefs.contrast : null,
  );
  const explicitScheme =
    forcedMode === 'light' || forcedMode === 'dark'
      ? forcedMode
      : prefs.colorScheme === 'system'
        ? null
        : prefs.colorScheme;
  if (explicitScheme) {
    setAttrIfChanged(root, 'data-scheme', explicitScheme);
    if (root.style.colorScheme !== explicitScheme) root.style.colorScheme = explicitScheme;
  } else {
    setAttrIfChanged(root, 'data-scheme', null);
    if (root.style.colorScheme !== 'light dark') root.style.colorScheme = 'light dark';
  }
  setStylePropIfChanged(root, '--imp-density', String(prefs.density));
  setStylePropIfChanged(root, '--imp-text-scale', String(prefs.textScale));
  if (prefs.motionScale === 'system') {
    setAttrIfChanged(root, 'data-motion', null);
    setStylePropIfChanged(root, '--imp-motion-scale', null);
  } else {
    setAttrIfChanged(root, 'data-motion', prefs.motionScale === 0 ? 'reduce' : 'full');
    setStylePropIfChanged(root, '--imp-motion-scale', String(prefs.motionScale));
  }
}

function resolveThemeColorHex(
  id: string,
  scheme: 'light' | 'dark',
  contrast: 'normal' | 'more',
): string {
  // Match --imp-surface-1 (top/bottom app chrome plane) so Android/iOS status
  // and bottom gesture/navigation bars fuse continuously into edge-to-edge bars.
  const raw =
    contrast === 'more'
      ? (scheme === 'light' ? HC_LIGHT : HC_DARK)['--imp-surface-1']
      : BUILTIN_MAP.has(id)
        ? (scheme === 'light'
            ? BUILTIN_MAP.get(id)!.light
            : BUILTIN_MAP.get(id)!.dark)['--imp-surface-1']
        : customThemes.has(id)
          ? (scheme === 'light'
              ? customThemes.get(id)!.light
              : customThemes.get(id)!.dark)['--imp-surface-1']
          : (scheme === 'light' ? DEFAULT_LIGHT : DEFAULT_DARK)[
              '--imp-surface-1'
            ];
  return linToCssColor(parseColorLiteral(raw)!.lin, 1);
}

/**
 * Sync single authoritative `<meta name="theme-color">`, `<meta name="color-scheme">`,
 * and `<link rel="manifest">` to the active resolved theme, scheme, and contrast on
 * each theme, scheme, contrast, or OS media transition (within one frame).
 * Always collapses any duplicate or `media=`-qualified `theme-color` tags into one
 * authoritative tag so Android Chrome & installed PWAs never read a stale light tag.
 */
function syncThemeColorMeta(
  id: string,
  schemePref: ColorSchemePref,
  effectiveScheme: 'light' | 'dark',
  contrast: 'normal' | 'more',
  doc?: Document | null,
): void {
  const d =
    doc !== undefined ? doc : typeof document !== 'undefined' ? document : null;
  if (!d) return;
  const customMode = customThemes.get(id)?.manifest.mode;
  const resolvedMetaScheme =
    customMode === 'light' || customMode === 'dark'
      ? customMode
      : schemePref === 'system'
        ? 'light dark'
        : schemePref;
  const activeHex = resolveThemeColorHex(id, effectiveScheme, contrast);
  if (typeof d.querySelector === 'function') {
    const csMeta = d.querySelector('meta[name="color-scheme"]');
    if (csMeta && csMeta.getAttribute('content') !== resolvedMetaScheme) {
      csMeta.setAttribute('content', resolvedMetaScheme);
    }
    const sbMeta = d.querySelector('meta[name="apple-mobile-web-app-status-bar-style"]');
    if (sbMeta && sbMeta.getAttribute('content') !== 'default') {
      sbMeta.setAttribute('content', 'default');
    }
    const mfLink = d.querySelector('link[rel="manifest"]');
    if (mfLink) {
      const mfTheme = BUILTIN_MAP.has(id) ? id : 'default';
      const curHref = mfLink.getAttribute('href') ?? '';
      const bp = (d.querySelector('meta[name="imp-base-path"]')?.getAttribute('content') ?? '').replace(/\/+$/, '');
      const mfPath = curHref.split(/[?#]/, 1)[0] || `${bp}/manifest.webmanifest`;
      const nextHref = `${mfPath}?theme=${encodeURIComponent(mfTheme)}&scheme=${effectiveScheme}&contrast=${contrast}`;
      if (curHref !== nextHref) {
        mfLink.setAttribute('href', nextHref);
      }
    }
  }
  if (typeof d.querySelectorAll === 'function') {
    const metas = d.querySelectorAll('meta[name="theme-color"]');
    if (metas.length > 0) {
      const primary = metas[0]!;
      if (
        typeof primary.removeAttribute === 'function' &&
        primary.getAttribute('media') !== null
      ) {
        primary.removeAttribute('media');
      }
      if (primary.getAttribute('content') !== activeHex) {
        primary.setAttribute('content', activeHex);
      }
      for (let i = 1; i < metas.length; i++) {
        const extra = metas[i];
        if (extra && typeof extra.remove === 'function') {
          extra.remove();
        }
      }
      return;
    }
  }
  if (d.head && typeof d.createElement === 'function') {
    const meta = d.createElement('meta');
    meta.setAttribute('name', 'theme-color');
    meta.setAttribute('content', activeHex);
    d.head.appendChild(meta);
  }
}

const THEME_COOKIE_NAME = 'imp_theme';

function writeThemeCookie(
  id: string,
  prefs: UserPrefs,
  effectiveScheme: 'light' | 'dark',
  doc?: Document | null,
): void {
  try {
    const d =
      doc !== undefined ? doc : typeof document !== 'undefined' ? document : null;
    if (!d || typeof d.cookie !== 'string') return;
    const safeId = BUILTIN_MAP.has(id) ? id : 'default';
    const effFlag = effectiveScheme === 'dark' ? 'd' : 'l';
    const val = `${safeId}.${prefs.colorScheme}.${prefs.contrast}.${effFlag}`;
    d.cookie = `${THEME_COOKIE_NAME}=${val};path=/;max-age=31536000;SameSite=Lax`;
  } catch {
    // Cookie writes may be blocked in sandboxed frames or strict environments.
  }
}

function applyToRoot(suppressTransitions: boolean): void {
  if (!hasDom()) return;
  const root = document.documentElement;
  // Double rAF holds [data-theme-switching] across the current frame's style+paint step.
  if (
    suppressTransitions &&
    typeof globalThis.requestAnimationFrame === 'function'
  ) {
    root.setAttribute('data-theme-switching', '');
    if (
      switchingRaf !== null &&
      typeof globalThis.cancelAnimationFrame === 'function'
    ) {
      globalThis.cancelAnimationFrame(switchingRaf);
    }
    switchingRaf = globalThis.requestAnimationFrame(() => {
      switchingRaf = globalThis.requestAnimationFrame(() => {
        switchingRaf = null;
        root.removeAttribute('data-theme-switching');
      });
    });
  }
  stampRoot(
    root,
    currentThemeId,
    currentUserPrefs,
    customThemes.get(currentThemeId)?.manifest.mode,
  );
}

function persistPrefs(): void {
  try {
    const storage = globalThis.localStorage;
    if (!storage) return;
    storage.setItem(
      THEME_STORAGE_KEY,
      JSON.stringify({
        theme: pendingStoredThemeId ?? currentThemeId,
        scheme: currentUserPrefs.colorScheme,
        contrast: currentUserPrefs.contrast,
        density: currentUserPrefs.density,
        textScale: currentUserPrefs.textScale,
        motionScale: currentUserPrefs.motionScale,
      }),
    );
  } catch {
    // Storage may be blocked in sandboxed frames or strict privacy modes.
  }
}

interface ParsedStoredPrefs {
  readonly theme: string;
  readonly prefs: UserPrefs;
}

function parseStoredPrefs(raw: string | null): ParsedStoredPrefs | null {
  if (!raw) return null;
  const trimmed = raw.trim();
  // Cleanly migrate legacy scheme-only values ('light' | 'dark').
  if (trimmed === 'light' || trimmed === 'dark') {
    return {
      theme: 'default',
      prefs: Object.freeze({
        density: 1,
        textScale: 1,
        motionScale: 'system',
        contrast: 'system',
        colorScheme: trimmed,
      }),
    };
  }
  let data: unknown;
  try {
    data = JSON.parse(trimmed) as unknown;
  } catch {
    return null;
  }
  if (!isPlainRecord(data)) return null;
  const rawTheme =
    typeof data['theme'] === 'string' ? data['theme'] : data['id'];
  const theme =
    typeof rawTheme === 'string' && THEME_ID_RE.test(rawTheme)
      ? rawTheme
      : 'default';
  const rawScheme = data['scheme'] ?? data['colorScheme'];
  const colorScheme: ColorSchemePref =
    rawScheme === 'light' || rawScheme === 'dark' || rawScheme === 'system'
      ? rawScheme
      : 'system';
  const rawContrast = data['contrast'];
  const contrast: ContrastPref =
    rawContrast === 'normal' ||
    rawContrast === 'more' ||
    rawContrast === 'system'
      ? rawContrast
      : 'system';
  const density =
    typeof data['density'] === 'number' && Number.isFinite(data['density'])
      ? normalizeDensity(data['density'])
      : 1;
  const textScale =
    typeof data['textScale'] === 'number' && Number.isFinite(data['textScale'])
      ? normalizeTextScale(data['textScale'])
      : 1;
  let motionScale: number | 'system' = 'system';
  if (
    typeof data['motionScale'] === 'number' &&
    Number.isFinite(data['motionScale'])
  ) {
    motionScale = normalizeMotionScale(data['motionScale']);
  } else if (data['reducedMotion'] === true) {
    motionScale = 0;
  } else if (data['reducedMotion'] === false) {
    motionScale = 1;
  }
  return {
    theme,
    prefs: Object.freeze({
      density,
      textScale,
      motionScale,
      contrast,
      colorScheme,
    }),
  };
}

const retainedMediaQueries: MediaQueryList[] = [];

function syncMediaIfChanged(): void {
  const scheme = getEffectiveScheme(
    currentThemeId,
    currentUserPrefs.colorScheme,
  );
  const contrast = getEffectiveContrast(currentUserPrefs.contrast);
  const prev = cachedResolved;
  if (!prev) {
    if (hasDom()) {
      syncThemeColorMeta(
        currentThemeId,
        currentUserPrefs.colorScheme,
        scheme,
        contrast,
      );
    }
    return;
  }
  const motion = getEffectiveMotion(currentUserPrefs.motionScale);
  const forced = queryMedia('(forced-colors: active)');
  if (
    prev.scheme === scheme &&
    prev.contrast === contrast &&
    prev.motionScale === motion.motionScale &&
    prev.reducedMotion === motion.reducedMotion &&
    prev.forcedColors === forced
  ) {
    return;
  }
  commitChange(true, false);
}

function bindMediaListeners(): void {
  if (mediaBound || typeof globalThis.matchMedia !== 'function') return;
  mediaBound = true;
  const queries = [
    '(prefers-color-scheme: dark)',
    '(prefers-contrast: more)',
    '(prefers-reduced-motion: reduce)',
    '(forced-colors: active)',
  ];
  for (const q of queries) {
    try {
      const mql = globalThis.matchMedia(q);
      mql.addEventListener('change', syncMediaIfChanged);
      retainedMediaQueries.push(mql);
    } catch {
      // Headless or restricted environment without MediaQueryList events.
    }
  }
}

function ensureHydrated(): void {
  if (hydrated) return;
  hydrated = true;
  try {
    const stored = parseStoredPrefs(
      globalThis.localStorage?.getItem(THEME_STORAGE_KEY) ?? null,
    );
    if (stored) {
      const known =
        BUILTIN_MAP.has(stored.theme) || customThemes.has(stored.theme);
      pendingStoredThemeId = known ? null : stored.theme;
      currentThemeId = known ? stored.theme : 'default';
      currentUserPrefs = stored.prefs;
      applyToRoot(false);
    } else if (hasDom()) {
      const domTheme = document.documentElement.getAttribute('data-theme');
      if (
        domTheme &&
        (BUILTIN_MAP.has(domTheme) || customThemes.has(domTheme))
      ) {
        currentThemeId = domTheme;
      }
      const domContrast =
        document.documentElement.getAttribute('data-contrast');
      const domScheme = document.documentElement.getAttribute('data-scheme');
      const nextScheme: ColorSchemePref | undefined =
        domScheme === 'light' || domScheme === 'dark'
          ? domScheme
          : domTheme
            ? 'system'
            : undefined;
      if (
        domContrast === 'normal' ||
        domContrast === 'more' ||
        nextScheme !== undefined
      ) {
        currentUserPrefs = Object.freeze({
          ...currentUserPrefs,
          ...(domContrast === 'normal' || domContrast === 'more'
            ? {contrast: domContrast}
            : {}),
          ...(nextScheme !== undefined ? {colorScheme: nextScheme} : {}),
        });
      }
      if (!domTheme) {
        applyToRoot(false);
      }
    }
  } catch {
    // Ignore blocked storage.
  }
  for (const entry of customThemes.values()) installCustomSheet(entry);
  if (hasDom()) {
    const effScheme = getEffectiveScheme(currentThemeId, currentUserPrefs.colorScheme);
    syncThemeColorMeta(
      currentThemeId,
      currentUserPrefs.colorScheme,
      effScheme,
      getEffectiveContrast(currentUserPrefs.contrast),
    );
    try {
      if (globalThis.localStorage?.getItem(THEME_STORAGE_KEY)) {
        writeThemeCookie(
          pendingStoredThemeId ?? currentThemeId,
          currentUserPrefs,
          effScheme,
        );
      }
    } catch {
      // Ignore blocked storage.
    }
  }
  bindMediaListeners();
}

function notifyListeners(snapshot: ResolvedTheme): void {
  let firstError: unknown;
  let hasError = false;
  for (const fn of [...listeners]) {
    try {
      fn(snapshot);
    } catch (err) {
      if (!hasError) {
        firstError = err;
        hasError = true;
      }
    }
  }
  if (hasError) {
    if (typeof globalThis.reportError === 'function') {
      globalThis.reportError(firstError);
    } else {
      throw firstError;
    }
  }
}

function commitChange(
  suppressTransitions: boolean,
  persist = true,
): ResolvedTheme {
  applyToRoot(suppressTransitions);
  if (persist) persistPrefs();
  revision += 1;
  const scheme = getEffectiveScheme(
    currentThemeId,
    currentUserPrefs.colorScheme,
  );
  const contrast = getEffectiveContrast(currentUserPrefs.contrast);
  const next = buildResolvedSnapshot(
    currentThemeId,
    scheme,
    contrast,
    revision,
  );
  cachedResolved = next;
  if (hasDom()) {
    syncThemeColorMeta(
      next.id,
      currentUserPrefs.colorScheme,
      scheme,
      contrast,
    );
    if (persist) {
      writeThemeCookie(
        pendingStoredThemeId ?? next.id,
        currentUserPrefs,
        scheme,
      );
    } else if (currentUserPrefs.colorScheme === 'system') {
      try {
        if (globalThis.localStorage?.getItem(THEME_STORAGE_KEY)) {
          writeThemeCookie(
            pendingStoredThemeId ?? next.id,
            currentUserPrefs,
            scheme,
          );
        }
      } catch {
        // Ignore blocked storage.
      }
    }
  }
  notifyListeners(next);
  return next;
}

/**
 * Activate a built-in/registered theme by id, or validate, register, and activate
 * a runtime ThemeManifest in a single paint. Never alters user accessibility prefs.
 */
export function applyTheme(
  theme: string | ThemeManifest,
  opts?: ValidateThemeOptions,
): ResolvedTheme {
  ensureHydrated();
  let nextId: string;
  if (typeof theme === 'string') {
    if (!BUILTIN_MAP.has(theme) && !customThemes.has(theme)) {
      throw new Error(`Unknown theme "${theme}"`);
    }
    nextId = theme;
  } else {
    const diags = registerTheme(theme, opts);
    const errors = diags.filter((d) => d.severity === 'error');
    if (errors.length > 0) {
      throw new Error(
        `Invalid ThemeManifest: ${errors.map((d) => `${d.code} (${d.path}): ${d.message}`).join('; ')}`,
      );
    }
    nextId = theme.id;
  }
  const clearedPending = pendingStoredThemeId !== null;
  pendingStoredThemeId = null;
  if (nextId === currentThemeId && cachedResolved) {
    applyToRoot(false);
    if (clearedPending) persistPrefs();
    return cachedResolved;
  }
  currentThemeId = nextId;
  return commitChange(true);
}

function applyPrefsUpdate(
  nextThemeId: string,
  patch: Partial<UserPrefs>,
  clearPending: boolean,
  persist = true,
): ResolvedTheme {
  let {density, textScale, motionScale, contrast, colorScheme} =
    currentUserPrefs;
  if (patch.density !== undefined) {
    if (typeof patch.density !== 'number' || !Number.isFinite(patch.density)) {
      throw new TypeError('density must be a finite number');
    }
    density = normalizeDensity(patch.density);
  }
  if (patch.textScale !== undefined) {
    if (
      typeof patch.textScale !== 'number' ||
      !Number.isFinite(patch.textScale)
    ) {
      throw new TypeError('textScale must be a finite number');
    }
    textScale = normalizeTextScale(patch.textScale);
  }
  if (patch.motionScale !== undefined) {
    if (patch.motionScale === 'system') {
      motionScale = 'system';
    } else if (
      typeof patch.motionScale === 'number' &&
      Number.isFinite(patch.motionScale)
    ) {
      motionScale = normalizeMotionScale(patch.motionScale);
    } else {
      throw new TypeError("motionScale must be 'system' or a finite number");
    }
  }
  if (patch.contrast !== undefined) {
    if (
      patch.contrast !== 'system' &&
      patch.contrast !== 'normal' &&
      patch.contrast !== 'more'
    ) {
      throw new TypeError("contrast must be 'system', 'normal', or 'more'");
    }
    contrast = patch.contrast;
  }
  if (patch.colorScheme !== undefined) {
    if (
      patch.colorScheme !== 'system' &&
      patch.colorScheme !== 'light' &&
      patch.colorScheme !== 'dark'
    ) {
      throw new TypeError("colorScheme must be 'system', 'light', or 'dark'");
    }
    colorScheme = patch.colorScheme;
  }
  const clearedPending = clearPending && pendingStoredThemeId !== null;
  if (clearPending) pendingStoredThemeId = null;

  const same =
    nextThemeId === currentThemeId &&
    density === currentUserPrefs.density &&
    textScale === currentUserPrefs.textScale &&
    motionScale === currentUserPrefs.motionScale &&
    contrast === currentUserPrefs.contrast &&
    colorScheme === currentUserPrefs.colorScheme;
  const suppress =
    nextThemeId !== currentThemeId ||
    colorScheme !== currentUserPrefs.colorScheme ||
    contrast !== currentUserPrefs.contrast;

  currentThemeId = nextThemeId;
  currentUserPrefs = Object.freeze({
    density,
    textScale,
    motionScale,
    contrast,
    colorScheme,
  });
  if (same && cachedResolved) {
    if (clearedPending && persist) persistPrefs();
    return cachedResolved;
  }
  return commitChange(suppress, persist);
}

/** Update user-owned accessibility preferences independently of the active theme. */
export function setUserPrefs(patch: Partial<UserPrefs>): ResolvedTheme {
  ensureHydrated();
  return applyPrefsUpdate(currentThemeId, patch, false);
}

/** Update theme id and/or user accessibility preferences in a single atomic paint. */
export function setTheme(
  patch: Partial<ThemePrefs>,
  opts?: {readonly persist?: boolean},
): ResolvedTheme {
  ensureHydrated();
  let nextThemeId = currentThemeId;
  if (patch.theme !== undefined) {
    if (!BUILTIN_MAP.has(patch.theme) && !customThemes.has(patch.theme)) {
      throw new Error(`Unknown theme "${patch.theme}"`);
    }
    nextThemeId = patch.theme;
  }
  let motionPatch: Pick<UserPrefs, 'motionScale'> | undefined;
  if (patch.reducedMotion !== undefined) {
    if (
      patch.reducedMotion !== 'system' &&
      typeof patch.reducedMotion !== 'boolean'
    ) {
      throw new TypeError("reducedMotion must be 'system' or a boolean");
    }
    motionPatch = {
      motionScale:
        patch.reducedMotion === 'system'
          ? 'system'
          : patch.reducedMotion
            ? 0
            : 1,
    };
  }
  return applyPrefsUpdate(
    nextThemeId,
    {
      ...(patch.density !== undefined ? {density: patch.density} : {}),
      ...(patch.textScale !== undefined ? {textScale: patch.textScale} : {}),
      ...(patch.contrast !== undefined ? {contrast: patch.contrast} : {}),
      ...(patch.scheme !== undefined ? {colorScheme: patch.scheme} : {}),
      ...motionPatch,
    },
    patch.theme !== undefined,
    opts?.persist ?? true,
  );
}

/** Return the active immutable user-owned accessibility preferences. */
export function getUserPrefs(): UserPrefs {
  ensureHydrated();
  return currentUserPrefs;
}

/** Return the active immutable combined theme and accessibility preferences snapshot. */
export function getThemePrefs(): ThemePrefs {
  ensureHydrated();
  const ms = currentUserPrefs.motionScale;
  return Object.freeze({
    theme: currentThemeId,
    scheme: currentUserPrefs.colorScheme,
    contrast: currentUserPrefs.contrast,
    density: currentUserPrefs.density,
    textScale: currentUserPrefs.textScale,
    reducedMotion: ms === 'system' ? 'system' : ms === 0,
  });
}

/** Return the memoized active `ResolvedTheme` snapshot (zero layout reads). */
export function getResolvedTheme(): ResolvedTheme {
  ensureHydrated();
  const scheme = getEffectiveScheme(
    currentThemeId,
    currentUserPrefs.colorScheme,
  );
  const contrast = getEffectiveContrast(currentUserPrefs.contrast);
  const motion = getEffectiveMotion(currentUserPrefs.motionScale);
  const forced = queryMedia('(forced-colors: active)');
  if (!cachedResolved) {
    cachedResolved = buildResolvedSnapshot(
      currentThemeId,
      scheme,
      contrast,
      revision,
    );
    return cachedResolved;
  }
  if (
    cachedResolved.scheme !== scheme ||
    cachedResolved.contrast !== contrast ||
    cachedResolved.motionScale !== motion.motionScale ||
    cachedResolved.reducedMotion !== motion.reducedMotion ||
    cachedResolved.forcedColors !== forced
  ) {
    const fresh = buildResolvedSnapshot(
      currentThemeId,
      scheme,
      contrast,
      revision,
    );
    // Keep cachedResolved as last-notified baseline when listeners await async matchMedia 'change'.
    if (listeners.size === 0) cachedResolved = fresh;
    return fresh;
  }
  return cachedResolved;
}

/**
 * Resolve exact Canvas-ready sRGB and OKLCH token values. When `target` sits inside
 * a local single-scheme island (e.g. `color-scheme: dark` tooltip in light mode),
 * resolves against that subtree's scheme.
 */
export function resolveTheme(target?: Element): ResolvedTheme {
  const base = getResolvedTheme();
  if (!target) return base;
  let scheme = base.scheme;
  if (typeof globalThis.getComputedStyle === 'function') {
    const localScheme = globalThis.getComputedStyle(target).colorScheme.trim();
    if (localScheme === 'light' || localScheme === 'dark') scheme = localScheme;
  }
  let contrast = base.contrast;
  const contrastAttr = target
    .closest?.('[data-contrast]')
    ?.getAttribute('data-contrast');
  if (contrastAttr === 'normal' || contrastAttr === 'more') {
    contrast = contrastAttr;
  }
  if (scheme !== base.scheme || contrast !== base.contrast) {
    return buildResolvedSnapshot(base.id, scheme, contrast, base.revision);
  }
  return base;
}

/** Subscribe to theme and accessibility preference changes with AbortSignal teardown. */
export function onThemeChange(
  listener: (theme: ResolvedTheme) => void,
  opts?: ThemeChangeOptions,
): () => void {
  // Seed baseline snapshot so OS matchMedia changes fire even before any explicit read/write.
  const initial = getResolvedTheme();
  const signal = opts?.signal;
  if (signal?.aborted) return () => {};

  listeners.add(listener);
  let active = true;
  const onAbort = (): void => {
    if (!active) return;
    active = false;
    listeners.delete(listener);
  };
  signal?.addEventListener('abort', onAbort, {once: true});

  const unsubscribe = (): void => {
    if (!active) return;
    active = false;
    listeners.delete(listener);
    signal?.removeEventListener('abort', onAbort);
  };

  if (opts?.immediate) {
    listener(initial);
  }
  return unsubscribe;
}

// ── Zero-FOUC synchronous bootstrap (safe under blocked storage & strict CSP nonce) ──

/** Apply stored theme and user prefs directly to `root` before first paint. */
export function bootstrapTheme(
  root?: HTMLElement,
  storage?: Pick<Storage, 'getItem'> | null,
): void {
  const el = root ?? (hasDom() ? document.documentElement : null);
  if (!el) return;
  try {
    let raw: string | null = null;
    try {
      const store = storage === undefined ? globalThis.localStorage : storage;
      raw = store?.getItem(THEME_STORAGE_KEY) ?? null;
    } catch {
      // Blocked storage falls through to the default theme below.
    }
    const parsed = parseStoredPrefs(raw);
    if (parsed) {
      const effScheme = getEffectiveScheme(parsed.theme, parsed.prefs.colorScheme);
      stampRoot(el, parsed.theme, parsed.prefs);
      syncThemeColorMeta(
        parsed.theme,
        parsed.prefs.colorScheme,
        effScheme,
        getEffectiveContrast(parsed.prefs.contrast),
        el.ownerDocument ?? null,
      );
      writeThemeCookie(
        parsed.theme,
        parsed.prefs,
        effScheme,
        el.ownerDocument ?? null,
      );
    } else if (
      typeof el.getAttribute === 'function' &&
      !el.getAttribute('data-theme')
    ) {
      const domScheme = el.getAttribute('data-scheme');
      const schemePref: ColorSchemePref =
        domScheme === 'light' || domScheme === 'dark'
          ? domScheme
          : DEFAULT_COLOR_SCHEME;
      const domContrast = el.getAttribute('data-contrast');
      const contrastPref: ContrastPref =
        domContrast === 'normal' || domContrast === 'more'
          ? domContrast
          : 'system';
      const effScheme = getEffectiveScheme(DEFAULT_THEME_ID, schemePref);
      setAttrIfChanged(el, 'data-theme', DEFAULT_THEME_ID);
      if (schemePref === 'light' || schemePref === 'dark') {
        setAttrIfChanged(el, 'data-scheme', schemePref);
        if (el.style.colorScheme !== schemePref) el.style.colorScheme = schemePref;
      }
      syncThemeColorMeta(
        DEFAULT_THEME_ID,
        schemePref,
        effScheme,
        getEffectiveContrast(contrastPref),
        el.ownerDocument ?? null,
      );
    }
  } catch {
    // Never block initial paint on storage or parse errors.
  }
}

const STORAGE_KEY_RE = /^[a-zA-Z0-9:._-]{1,64}$/;

/**
 * Compact (<= 14-line), self-contained inline bootstrap snippet for a CSP-nonced
 * `<script nonce="...">` in `<head>`, preventing theme/scheme/scale FOUC on frame 1.
 */
export function getThemeBootstrapScript(
  storageKey: string = THEME_STORAGE_KEY,
): string {
  if (!STORAGE_KEY_RE.test(storageKey)) {
    throw new Error(`Invalid storage key "${storageKey}"`);
  }
  return [
    '(()=>{try{const r=document.documentElement;let s=null;try{s=localStorage.getItem(' +
      JSON.stringify(storageKey) +
      ');}catch{}',
    "const t=s?s.trim():'',d=!t?{}:t==='light'||t==='dark'?{theme:'default',scheme:t}:JSON.parse(t);if(!d||typeof d!=='object')return;",
    "const id=typeof d.theme==='string'?d.theme:d.id,domTh=r.getAttribute('data-theme');if(typeof id==='string'&&/^[a-z][a-z0-9-]{1,31}$/.test(id))r.setAttribute('data-theme',id);else if(!t&&!domTh)r.setAttribute('data-theme','terminal-one-dark');",
    "const sc=d.scheme??d.colorScheme,domSc=r.getAttribute('data-scheme');if(sc==='light'||sc==='dark'){r.setAttribute('data-scheme',sc);r.style.colorScheme=sc;}else if(t){r.removeAttribute('data-scheme');r.style.colorScheme='light dark';}else if(domSc==='light'||domSc==='dark'){r.style.colorScheme=domSc;}else if(!domTh){r.setAttribute('data-scheme','dark');r.style.colorScheme='dark';}",
    "if(d.contrast==='more'||d.contrast==='normal')r.setAttribute('data-contrast',d.contrast);",
    'const cl=(v,a,b)=>Math.round(Math.min(b,Math.max(a,v))*1e3)/1e3;',
    "if(typeof d.density==='number'&&Number.isFinite(d.density))r.style.setProperty('--imp-density',String(cl(d.density,0.8,1.25)));",
    "if(typeof d.textScale==='number'&&Number.isFinite(d.textScale))r.style.setProperty('--imp-text-scale',String(cl(d.textScale,0.85,2)));",
    "const m=typeof d.motionScale==='number'&&Number.isFinite(d.motionScale)?cl(d.motionScale,0,10):d.reducedMotion===true?0:d.reducedMotion===false?1:null;",
    "if(m!==null){r.setAttribute('data-motion',m===0?'reduce':'full');r.style.setProperty('--imp-motion-scale',String(m));}",
    "const b={more:['#ffffff','#050607'],default:['#fbfbfa','#101012'],'warm-paper':['#f7f3ed','#17130f'],terminal:['#f2f5f4','#0c1110'],'terminal-one-dark':['#f3f4f6','#282c34']},k=r.getAttribute('data-theme')||'terminal-one-dark',th=Object.hasOwn(b,k)?k:'default',rs=r.getAttribute('data-scheme'),dk=sc==='dark'||(sc!=='light'&&rs==='dark')||(sc!=='light'&&rs!=='light'&&typeof matchMedia==='function'&&matchMedia('(prefers-color-scheme:dark)').matches),hc=d.contrast==='more'||(d.contrast!=='normal'&&typeof matchMedia==='function'&&matchMedia('(prefers-contrast:more)').matches),hex=(hc?b.more:b[th])[dk?1:0],cs=sc==='light'||sc==='dark'?sc:rs==='light'||rs==='dark'?rs:'light dark';if(typeof document.querySelectorAll==='function'){const ms=document.querySelectorAll('meta[name=\"theme-color\"]');if(ms.length){ms[0].removeAttribute?.('media');ms[0].setAttribute('content',hex);for(let i=1;i<ms.length;i++)ms[i].remove?.();}}if(typeof document.querySelector==='function'){const cm=document.querySelector('meta[name=\"color-scheme\"]'),sb=document.querySelector('meta[name=\"apple-mobile-web-app-status-bar-style\"]'),ml=document.querySelector('link[rel=\"manifest\"]');if(cm)cm.setAttribute('content',cs);if(sb)sb.setAttribute('content','default');if(ml){const mp=(ml.getAttribute('href')||'').split(/[?#]/,1)[0]||((document.querySelector('meta[name=\"imp-base-path\"]')?.getAttribute('content')||'').replace(/\\/+$/,'')+'/manifest.webmanifest');ml.setAttribute('href',mp+'?theme='+th+'&scheme='+(dk?'dark':'light')+'&contrast='+(hc?'more':'normal'));}}if(t&&typeof document.cookie==='string')document.cookie='imp_theme='+th+'.'+(sc==='light'||sc==='dark'?sc:'system')+'.'+(d.contrast==='normal'||d.contrast==='more'?d.contrast:'system')+'.'+(dk?'d':'l')+';path=/;max-age=31536000;SameSite=Lax';",
    '}catch{}})();',
  ].join('\n');
}

/** Pre-rendered CSP-nonceable zero-FOUC inline `<head>` bootstrap script (`<= 14` lines). */
export const THEME_BOOTSTRAP_SCRIPT: string = getThemeBootstrapScript();
