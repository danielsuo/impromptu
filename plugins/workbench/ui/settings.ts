// workbench.settings — Unified rolled-up core + plugin Settings over GET/PATCH /api/settings & GET /api/settings/raw.
import type { ImpClient } from '@imp/core/host/client';
import { type DrivableRegistry } from '@imp/core/drivable';
import { MISSING_VALUE, copyText, formatBytes, formatDate, formatRelativeTime } from '@imp/core/format';
import { KEYMAP_PRESET_IDS, type KeymapPresetId, canonicalizeChord } from '@imp/core/key';
import { LOADING_DELAY_MS, tierDurationMs, withHydrating } from '@imp/core/motion';
import { type ReadonlySignal, type Signal, computed, effect, signal, untrack } from '@imp/core/reactive';
import type { ShellWarmState } from './ios_shell_warm';
import { type OfflineCacheStats, UNAVAILABLE_OFFLINE } from './offline_cache';
import {
  type ColorSchemePref,
  type ContrastPref,
  DENSITY_PRESETS,
  type DensityPreset,
  type ResolvedTheme,
  getResolvedTheme,
  onThemeChange,
  setTheme,
  setUserPrefs,
} from '@imp/theme';
import { type ImpBadge, defineBadge } from '@imp/components/badge';
import { type ImpButton, defineButton } from '@imp/components/button';
import { type ImpCallout, defineCallout } from '@imp/components/callout';
import { type ImpCodeBlock, defineCodeBlock } from '@imp/components/code_block';
import { type ConfirmGateTone, type ImpConfirmGate, defineConfirmGate } from '@imp/components/confirm_gate';
import '@imp/components/dialog';
import type { ImpDialog } from '@imp/components/dialog';
import { type ImpInput, defineInput } from '@imp/components/input';
import { type ImpKbd, defineKbd } from '@imp/components/kbd';
import { attachKeyboardScrollAnchor } from '@imp/components/scroll_helpers';
import '@imp/components/select';
import type { ImpSelect } from '@imp/components/select';
import { defineSkeleton } from '@imp/components/skeleton';
import { type ImpStateCard, defineStateCard } from '@imp/components/state_card';
import { type ImpSwitch, defineSwitch } from '@imp/components/switch';
import {
  type PageSearchItem,
  type PageSearchTag,
  matchesSearchTags,
  registerPageSearch,
  sanitizeNodeSearchTag,
  splitSearchTagTokens,
} from '@imp/components/omnibox_helpers';
import { type ImpToast, createWorkingToasts, toast } from '@imp/components/toast';
import { revealPageSearchTarget } from './omnibox';
import type { MountedProviderOnboarding, ProviderSetupApi } from './provider_onboarding';

export type SettingSource = 'default' | 'bundle' | 'user' | 'role' | 'env' | 'cli';
export type ReloadMode = 'hot' | 'restart';
export type SettingsCategoryId = 'appearance' | 'general' | 'models' | 'swarm' | 'plugins';
export type SettingControlKind =
  | 'boolean'
  | 'string'
  | 'secret'
  | 'integer'
  | 'number'
  | 'enum'
  | 'string_list'
  | 'chord'
  | 'record_map';

export interface SecretState {
  readonly configured: boolean;
  readonly source: 'none' | 'user' | 'env' | 'cli';
  readonly sourceLabel?: string;
}

export interface SettingOwnerView {
  readonly kind: 'core' | 'plugin' | 'group';
  readonly id: string;
  readonly groupKind?: 'capability' | 'policy' | 'adapter' | 'observer';
  readonly scope?: 'agent' | 'store';
  readonly pinned?: boolean;
}

export interface SettingFieldView {
  readonly path: string;
  readonly key: string;
  readonly title: string;
  readonly description: string;
  readonly owner: SettingOwnerView;
  readonly control: SettingControlKind;
  readonly schema: Readonly<Record<string, unknown>>;
  readonly defaultValue: unknown;
  readonly effectiveValue?: unknown;
  readonly userValue?: unknown;
  readonly secretState?: SecretState;
  readonly source: SettingSource;
  readonly sourceLabel?: string;
  readonly lockReason?: string;
  readonly locked: boolean;
  readonly modified: boolean;
  readonly reload: ReloadMode;
  readonly pendingRestart: boolean;
  readonly door: 'two-way' | 'one-way';
  readonly advanced?: boolean;
}

export interface SettingsSectionView {
  readonly id: string;
  readonly category: SettingsCategoryId;
  readonly title: string;
  readonly description?: string;
  readonly order: number;
  readonly plugin?: string;
  readonly enabledField?: SettingFieldView;
  readonly fields: readonly SettingFieldView[];
}

export interface SettingsFileView {
  readonly path: string;
  readonly exists: boolean;
  readonly writable: boolean;
  readonly baseHash: string;
  readonly overrideCount: number;
}

export interface SettingsSnapshot {
  readonly file: SettingsFileView;
  readonly pendingRestartKeys: readonly string[];
  readonly allowRestart: boolean;
  readonly sections: readonly SettingsSectionView[];
  readonly unmodeledSections: readonly string[];
}

export interface RawSettingsResponse {
  readonly file: SettingsFileView;
  readonly toml: string;
}

export type SettingsPatchOp =
  | { readonly op: 'set'; readonly path: string; readonly value: unknown }
  | { readonly op: 'unset'; readonly path: string };

export interface SettingDiagnostic {
  readonly path: string;
  readonly code: string;
  readonly message: string;
  readonly lockReason?: string;
}

export type SettingsPatchOutcome =
  | {
      readonly ok: true;
      readonly changedPaths: readonly string[];
      readonly wrote: boolean;
      readonly snapshot: SettingsSnapshot;
    }
  | {
      readonly ok: false;
      readonly status: number;
      readonly code: string;
      readonly error: string;
      readonly diagnostics: readonly SettingDiagnostic[];
      readonly currentBaseHash?: string;
      readonly snapshot?: SettingsSnapshot;
    };

export interface ShortcutOverrides {
  readonly preset?: KeymapPresetId;
  readonly focusOmni?: string;
  readonly openFeedback?: string;
  readonly bindings: Readonly<Record<string, string>>;
}

const BARE_TOML_KEY_RE = /^[A-Za-z0-9_-]+$/;
const REDACTED_SENTINELS = new Set(['[REDACTED]', '[REDACTED_PRIVATE_KEY]']);

/** Formats a single TOML path segment (1:1 with `host::config::format_setting_segment`). */
export function formatSettingSegment(seg: string): string {
  if (BARE_TOML_KEY_RE.test(seg)) return seg;
  let out = '"';
  for (const ch of seg) {
    if (ch === '\\') out += '\\\\';
    else if (ch === '"') out += '\\"';
    else if (ch === '\n') out += '\\n';
    else if (ch === '\r') out += '\\r';
    else if (ch === '\t') out += '\\t';
    else out += ch;
  }
  return `${out}"`;
}

/** Joins a declared `record_map` path with a dynamic entry key for sparse per-key `set`/`unset`. */
export function formatSettingLeafPath(basePath: string, key: string): string {
  return `${basePath}.${formatSettingSegment(key)}`;
}

/** Returns `true` if any string leaf inside `value` equals a server redaction placeholder. */
export function containsRedactedPlaceholder(value: unknown): boolean {
  if (typeof value === 'string') return REDACTED_SENTINELS.has(value);
  if (Array.isArray(value)) return value.some((item) => containsRedactedPlaceholder(item));
  if (value && typeof value === 'object') {
    return Object.values(value as Record<string, unknown>).some((v) => containsRedactedPlaceholder(v));
  }
  return false;
}

/** Parses a `record_map` entry value according to `schema.additionalProperties` and rejects `[REDACTED]`. */
export function parseRecordMapEntryValue(
  schema: Readonly<Record<string, unknown>>,
  raw: string,
): { readonly ok: true; readonly value: unknown } | { readonly ok: false; readonly error: string } {
  const ap = schema['additionalProperties'];
  const apObj = ap && typeof ap === 'object' && !Array.isArray(ap)
    ? (ap as Readonly<Record<string, unknown>>)
    : null;
  const rawType = apObj?.['type'];
  const declaredType = typeof rawType === 'string'
    ? rawType
    : (Array.isArray(rawType) ? rawType.find((t): t is string => typeof t === 'string' && t !== 'null') : undefined);
  const nullable = apObj ? isSchemaNullable(apObj) : false;
  const trimmed = raw.trim();

  if (nullable && trimmed === 'null') return { ok: true, value: null };

  let parsed: unknown;
  if (!declaredType || declaredType === 'string') {
    parsed = raw;
  } else if (declaredType === 'boolean') {
    if (trimmed === 'true') parsed = true;
    else if (trimmed === 'false') parsed = false;
    else return { ok: false, error: 'Expected boolean ("true" or "false").' };
  } else if (declaredType === 'integer') {
    if (!/^-?\d+$/.test(trimmed)) return { ok: false, error: 'Expected a valid integer.' };
    const n = Number.parseInt(trimmed, 10);
    if (!Number.isSafeInteger(n)) return { ok: false, error: 'Expected a valid integer.' };
    parsed = n;
  } else if (declaredType === 'number') {
    if (!trimmed) return { ok: false, error: 'Expected a valid number.' };
    const n = Number(trimmed);
    if (!Number.isFinite(n)) return { ok: false, error: 'Expected a valid number.' };
    parsed = n;
  } else if (declaredType === 'object' || declaredType === 'array') {
    try {
      parsed = JSON.parse(trimmed);
    } catch {
      return { ok: false, error: `Expected valid JSON ${declaredType}.` };
    }
    if (declaredType === 'array' && !Array.isArray(parsed)) {
      return { ok: false, error: 'Expected a JSON array.' };
    }
    if (declaredType === 'object' && (!parsed || typeof parsed !== 'object' || Array.isArray(parsed))) {
      return { ok: false, error: 'Expected a JSON object.' };
    }
  } else {
    parsed = raw;
  }

  if (containsRedactedPlaceholder(parsed)) {
    return { ok: false, error: 'Cannot write redaction placeholder "[REDACTED]".' };
  }
  return { ok: true, value: parsed };
}

export const SETTINGS_CATEGORIES: readonly { readonly id: SettingsCategoryId; readonly title: string }[] = Object.freeze([
  { id: 'appearance', title: 'Appearance & Workbench' },
  { id: 'general', title: 'General & Runtime' },
  { id: 'models', title: 'Models & Routing' },
  { id: 'swarm', title: 'Swarm & Agents' },
  { id: 'plugins', title: 'Plugins' },
]);

export function findSettingField(snapshot: SettingsSnapshot, path: string): SettingFieldView | null {
  for (const sec of snapshot.sections) {
    if (sec.enabledField?.path === path) return sec.enabledField;
    for (const f of sec.fields) {
      if (f.path === path) return f;
    }
  }
  return null;
}

export function countModifiedFields(snapshot: SettingsSnapshot): number {
  let n = 0;
  for (const sec of snapshot.sections) {
    if (sec.enabledField?.modified) n++;
    for (const f of sec.fields) if (f.modified) n++;
  }
  return Math.max(n, snapshot.file.overrideCount);
}

export function formatDefaultValue(value: unknown, control: SettingControlKind): string {
  if (control === 'secret') return 'unset';
  if (value === null || value === undefined) return 'none';
  if (typeof value === 'boolean') return value ? 'on' : 'off';
  if (typeof value === 'number') return String(value);
  if (typeof value === 'string') return value.length === 0 ? '""' : value;
  if (Array.isArray(value)) return value.length === 0 ? '[]' : value.map(String).join(', ');
  if (typeof value === 'object') {
    const keys = Object.keys(value as Record<string, unknown>);
    return keys.length === 0 ? '{}' : `{${keys.join(', ')}}`;
  }
  return String(value);
}

export function provenanceBadgeSpec(field: SettingFieldView): {
  readonly label: string;
  readonly tone: 'neutral' | 'accent' | 'info' | 'warn';
} | null {
  if (field.locked) {
    const label = field.lockReason?.trim() ||
      (field.sourceLabel ? `Set by ${field.sourceLabel}` : field.owner.pinned ? 'Pinned' : `Locked (${field.source})`);
    return { label, tone: 'info' };
  }
  if (field.source === 'env' || field.source === 'cli') {
    return { label: field.sourceLabel ? `Set by ${field.sourceLabel}` : `Set by ${field.source}`, tone: 'info' };
  }
  if (field.source === 'role') {
    return { label: field.sourceLabel ? `Role: ${field.sourceLabel}` : 'Role override', tone: 'neutral' };
  }
  if (field.modified || field.source === 'user') {
    return { label: 'User', tone: 'accent' };
  }
  return null;
}

function matchesQuery(field: SettingFieldView, q: string): boolean {
  if (!q) return true;
  return (
    field.title.toLowerCase().includes(q) ||
    field.path.toLowerCase().includes(q) ||
    field.description.toLowerCase().includes(q) ||
    field.owner.id.toLowerCase().includes(q)
  );
}

const SETTINGS_SEARCH_TAGS: readonly PageSearchTag[] = Object.freeze([
  { tag: 'modified', description: 'Modified from default', icon: 'edit', alwaysShow: true },
  { tag: 'locked', description: 'Read-only or locked setting', icon: 'lock', alwaysShow: true },
  { tag: 'restart', description: 'Pending restart', icon: 'refresh-cw', alwaysShow: true },
  { tag: 'advanced', description: 'Advanced setting', icon: 'settings', alwaysShow: true },
]);

function collectSettingSearchTags(sec: SettingsSectionView, field: SettingFieldView): readonly string[] {
  const out = new Set<string>();
  if (field.modified) out.add('modified');
  if (field.locked) out.add('locked');
  if (field.pendingRestart) out.add('restart');
  if (field.advanced) out.add('advanced');
  const cat = sanitizeNodeSearchTag(sec.category);
  if (cat) out.add(cat);
  const sid = sanitizeNodeSearchTag(`section:${sec.id}`);
  if (sid) out.add(sid);
  if (sec.plugin) {
    const pl = sanitizeNodeSearchTag(`plugin:${sec.plugin}`);
    if (pl) out.add(pl);
  }
  return [...out];
}

const SECTION_ID_COLLATOR =
  typeof Intl !== 'undefined' && typeof Intl.Collator === 'function' ? new Intl.Collator() : null;
const compareSectionId = (a: string, b: string): number =>
  a === b ? 0 : (SECTION_ID_COLLATOR ? SECTION_ID_COLLATOR.compare(a, b) : (a < b ? -1 : 1));

export function filterSettingsSections(
  sections: readonly SettingsSectionView[],
  query: string,
  modifiedOnly: boolean,
  sectionFilter = '',
): readonly SettingsSectionView[] {
  const hasQuery = query.trim().length > 0;
  const { tags, rest } = hasQuery
    ? splitSearchTagTokens(query)
    : { tags: [] as readonly string[], rest: '' };
  const q = rest.trim().toLowerCase();
  const secKey = sectionFilter.trim().toLowerCase();
  const unfilteredFields = !modifiedOnly && tags.length === 0 && q.length === 0;
  const out: SettingsSectionView[] = [];
  for (const sec of [...sections].sort((a, b) => a.order - b.order || compareSectionId(a.id, b.id))) {
    if (secKey && sec.id.toLowerCase() !== secKey && sec.category.toLowerCase() !== secKey && (sec.plugin?.toLowerCase() ?? '') !== secKey) {
      continue;
    }
    if (unfilteredFields) {
      if (sec.fields.length > 0 || sec.enabledField) out.push(sec);
      continue;
    }
    const secHit = q.length > 0 && (
      sec.title.toLowerCase().includes(q) ||
      sec.id.toLowerCase().includes(q) ||
      (sec.description?.toLowerCase().includes(q) ?? false)
    );
    const fieldOk = (f: SettingFieldView): boolean =>
      (!modifiedOnly || f.modified) &&
      (tags.length === 0 || matchesSearchTags(collectSettingSearchTags(sec, f), tags)) &&
      (secHit || matchesQuery(f, q));
    const enabledMatches = Boolean(sec.enabledField && fieldOk(sec.enabledField));
    const fields = sec.fields.filter(fieldOk);
    if (fields.length > 0 || enabledMatches) {
      out.push({
        ...sec,
        fields,
      });
    }
  }
  return out;
}

/** Extracts active v2 shortcut overrides from `ui.shortcuts` (strict 3 built-ins unless explicitly overridden). */
export function extractShortcutOverrides(snapshot: SettingsSnapshot): ShortcutOverrides {
  const bindings: Record<string, string> = Object.create(null) as Record<string, string>;
  for (const mapPath of ['ui.shortcuts.custom', 'ui.shortcuts.bindings']) {
    const f = findSettingField(snapshot, mapPath);
    const val = f?.effectiveValue;
    if (val && typeof val === 'object' && !Array.isArray(val)) {
      for (const [cmd, chord] of Object.entries(val as Record<string, unknown>)) {
        if (typeof chord === 'string' && cmd.trim().length > 0) {
          bindings[cmd.trim()] = chord.trim();
        }
      }
    }
  }

  const pickBuiltin = (primary: string, legacy: string): string | undefined => {
    const pf = findSettingField(snapshot, primary);
    if (pf && pf.source !== 'default' && pf.source !== 'bundle' && typeof pf.effectiveValue === 'string') {
      return pf.effectiveValue.trim();
    }
    const lf = findSettingField(snapshot, legacy);
    if (lf && lf.source !== 'default' && lf.source !== 'bundle' && typeof lf.effectiveValue === 'string') {
      return lf.effectiveValue.trim();
    }
    return undefined;
  };

  const presetField = findSettingField(snapshot, 'ui.shortcuts.preset');
  const rawPreset = typeof presetField?.effectiveValue === 'string' ? presetField.effectiveValue.trim() : '';
  const preset = (KEYMAP_PRESET_IDS as readonly string[]).includes(rawPreset)
    ? (rawPreset as KeymapPresetId)
    : undefined;
  const focusOmni = pickBuiltin('ui.shortcuts.focus_omni', 'ui.shortcuts.toggle_omni');
  const openFeedback = pickBuiltin('ui.shortcuts.open_feedback', 'ui.shortcuts.toggle_feedback');
  return Object.freeze({
    ...(preset !== undefined ? { preset } : {}),
    ...(focusOmni !== undefined ? { focusOmni } : {}),
    ...(openFeedback !== undefined ? { openFeedback } : {}),
    bindings: Object.freeze(bindings),
  });
}

export function isSchemaNullable(schema: Readonly<Record<string, unknown>>): boolean {
  const t = schema['type'];
  if (Array.isArray(t)) return t.includes('null');
  return schema['nullable'] === true;
}

export function extractEnumOptions(schema: Readonly<Record<string, unknown>>): readonly string[] {
  const raw = schema['enum'];
  if (!Array.isArray(raw)) return [];
  return raw.filter((v): v is string => typeof v === 'string');
}

type AppearanceSettingPath = 'ui.theme' | 'ui.color_scheme' | 'ui.contrast' | 'ui.density';

const APPEARANCE_SETTING_PATHS: ReadonlySet<string> = new Set<AppearanceSettingPath>([
  'ui.theme',
  'ui.color_scheme',
  'ui.contrast',
  'ui.density',
]);

function isAppearanceSettingPath(path: string): path is AppearanceSettingPath {
  return APPEARANCE_SETTING_PATHS.has(path);
}

let appearanceTokenSeq = 0;
const pendingAppearanceTokens = new Map<AppearanceSettingPath, number>();

function applyAppearanceValue(path: AppearanceSettingPath, value: unknown): void {
  if (path === 'ui.theme') {
    if (typeof value === 'string') {
      try { setTheme({ theme: value }); } catch { /* ignore unknown custom theme */ }
    }
    return;
  }
  if (path === 'ui.color_scheme') {
    if (value === 'system' || value === 'light' || value === 'dark') {
      setUserPrefs({ colorScheme: value });
    }
    return;
  }
  if (path === 'ui.contrast') {
    if (value === 'system' || value === 'normal' || value === 'more') {
      setUserPrefs({ contrast: value });
    }
    return;
  }
  if (path === 'ui.density') {
    if (value === 'compact' || value === 'default' || value === 'comfortable') {
      setUserPrefs({ density: DENSITY_PRESETS[value as DensityPreset] });
    }
  }
}

function srgbBytesToHex(r: number, g: number, b: number): string {
  const byte = (v: number): string => Math.round(Math.min(255, Math.max(0, v))).toString(16).padStart(2, '0');
  return `#${byte(r)}${byte(g)}${byte(b)}`;
}

/** Static default Concept B5 · M2 Pure Mono Dark sRGB palette (1:1 with `ui/src/logo.rs`). */
export const DEFAULT_LOGO_FG = srgbBytesToHex(0xfa, 0xfa, 0xf9);
export const DEFAULT_LOGO_BG = srgbBytesToHex(0x18, 0x18, 0x1b);
export const DEFAULT_LOGO_ACCENT = DEFAULT_LOGO_FG;
/** Cache-busting logo geometry/rasterization revision (1:1 with `LOGO_ASSET_REV` in `ui/src/logo.rs`). */
export const LOGO_ASSET_REV = 'r3';
/** Concept B5 Prompt-Cursor `i` stem + top-left monospace flag path on `64x64` (`ui/src/logo.rs`). */
export const LOGO_GLYPH_BODY_PATH = 'M24 24H36V52H28V30H24Z';
/** Concept B5 Prompt-Cursor `i` solid block-cursor tittle on `64x64` (`ui/src/logo.rs`). */
export const LOGO_GLYPH_DOT = Object.freeze({ x: 28, y: 12, width: 8, height: 8, rx: 1.25 });

export interface LogoColors {
  readonly fg: string;
  readonly bg: string;
  readonly accent: string;
}

export interface LogoColorOverrides {
  readonly fg?: string | null;
  readonly bg?: string | null;
  readonly accent?: string | null;
}

const LOGO_PNG_ICON_PATHS: ReadonlySet<string> = new Set([
  '/icon-192.png',
  '/icon-512.png',
  '/icon-512-maskable.png',
]);
const LOGO_SVG_NS = 'http://www.w3.org/2000/svg';
const LOGO_HEX_RE = /^#([0-9a-fA-F]{3}|[0-9a-fA-F]{6})$/;
const LOGO_P3_RE = /^color\(\s*display-p3\s+([+-]?(?:\d+\.?\d*|\.\d+))\s+([+-]?(?:\d+\.?\d*|\.\d+))\s+([+-]?(?:\d+\.?\d*|\.\d+))\s*(?:\/\s*[^)]+)?\)$/i;
const LOGO_CTRL_RE = /[\u0000-\u001f\u007f]/;
const LOGO_LOW_CONTRAST_RATIO = 3;
const LOGO_DARK_BG_LUM_MAX = 0.15;
const LOGO_LIGHT_BG_LUM_MIN = 0.72;
const LOGO_FG_PATH = 'ui.logo_fg';
const LOGO_BG_PATH = 'ui.logo_bg';
const LOGO_ACCENT_PATH = 'ui.logo_accent';
const LOGO_SETTING_PATHS: ReadonlySet<string> = new Set([
  LOGO_FG_PATH,
  LOGO_BG_PATH,
  LOGO_ACCENT_PATH,
]);

/** Strictly normalizes `#RGB` or `#RRGGBB` (optional surrounding ASCII spaces) to lowercase `#rrggbb`. */
export function normalizeLogoHexColor(raw: string): string | null {
  if (typeof raw !== 'string' || LOGO_CTRL_RE.test(raw)) return null;
  const trimmed = raw.replace(/^ +| +$/g, '');
  const m = LOGO_HEX_RE.exec(trimmed);
  if (!m) return null;
  const d = m[1]!.toLowerCase();
  return d.length === 3 ? `#${d[0]}${d[0]}${d[1]}${d[1]}${d[2]}${d[2]}` : `#${d}`;
}

/** Converts an `@imp/theme` resolved token (`#rrggbb` or wide-gamut `color(display-p3 r g b)`) to `#rrggbb`. */
export function themeColorTokenToHex(raw: string | undefined): string | null {
  if (!raw) return null;
  const direct = normalizeLogoHexColor(raw);
  if (direct) return direct;
  const p3 = LOGO_P3_RE.exec(raw.trim());
  if (!p3) return null;
  const toLin = (c: number): number => {
    const s = Math.min(1, Math.max(0, c));
    return s <= 0.04045 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
  };
  const toByte = (lin: number): string => {
    const c = Math.min(1, Math.max(0, lin));
    const s = c <= 0.0031308 ? 12.92 * c : 1.055 * (c ** (1 / 2.4)) - 0.055;
    return Math.round(Math.min(1, Math.max(0, s)) * 255).toString(16).padStart(2, '0');
  };
  const lr = toLin(Number(p3[1]));
  const lg = toLin(Number(p3[2]));
  const lb = toLin(Number(p3[3]));
  // CIE D65 linear Display-P3 -> linear sRGB matrix (CSS Color 4 §10.2).
  const sr = 1.2249401 * lr - 0.2249404 * lg;
  const sg = -0.0420569 * lr + 1.0420571 * lg;
  const sb = -0.0196376 * lr - 0.0786361 * lg + 1.0982735 * lb;
  return `#${toByte(sr)}${toByte(sg)}${toByte(sb)}`;
}

function logoRelativeLuminance(normalizedHex: string): number {
  const lin = (offset: number): number => {
    const s = Number(`0x${normalizedHex.slice(offset, offset + 2)}`) / 255;
    return s <= 0.04045 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
  };
  return 0.2126 * lin(1) + 0.7152 * lin(3) + 0.0722 * lin(5);
}

/** Computes WCAG 2.1 contrast ratio between two `#RGB`/`#RRGGBB` colors, or `null` if invalid. */
export function logoContrastRatio(fgRaw: string, bgRaw: string): number | null {
  const fg = normalizeLogoHexColor(fgRaw);
  const bg = normalizeLogoHexColor(bgRaw);
  if (!fg || !bg) return null;
  const a = logoRelativeLuminance(fg);
  const b = logoRelativeLuminance(bg);
  const hi = Math.max(a, b);
  const lo = Math.min(a, b);
  return (hi + 0.05) / (lo + 0.05);
}

/** Returns the `<fg6>-<bg6>-<accent6>-<rev>` cache-busting token matching `ui/src/logo.rs`. */
export function logoCacheKey(fgRaw: string, bgRaw: string, accentRaw?: string): string | null {
  const fg = normalizeLogoHexColor(fgRaw);
  const bg = normalizeLogoHexColor(bgRaw);
  if (!fg || !bg) return null;
  const accent = accentRaw !== undefined ? normalizeLogoHexColor(accentRaw) : fg;
  if (!accent) return null;
  return `${fg.slice(1)}-${bg.slice(1)}-${accent.slice(1)}-${LOGO_ASSET_REV}`;
}

function setLogoAttr(el: Element, name: string, value: string): void {
  if (el.getAttribute(name) !== value) el.setAttribute(name, value);
}

function readDocBasePath(d: Document): string {
  if (typeof d.querySelector !== 'function') return '';
  const raw = d.querySelector('meta[name="imp-base-path"]')?.getAttribute('content') ?? '';
  if (!raw || raw === '/' || !raw.startsWith('/') || raw.includes('..')) return '';
  return raw.endsWith('/') ? raw.slice(0, -1) : raw;
}

function readDomLogoOverrides(d: Document): LogoColorOverrides {
  const root = d.documentElement;
  if (!root || typeof root.getAttribute !== 'function') return {};
  const fg = root.getAttribute('data-logo-override-fg');
  const bg = root.getAttribute('data-logo-override-bg');
  const accent = root.getAttribute('data-logo-override-accent');
  return {
    fg: fg ? normalizeLogoHexColor(fg) : null,
    bg: bg ? normalizeLogoHexColor(bg) : null,
    accent: accent ? normalizeLogoHexColor(accent) : null,
  };
}

function writeDomLogoOverrides(d: Document, overrides: LogoColorOverrides): LogoColorOverrides {
  const norm: LogoColorOverrides = {
    fg: overrides.fg ? normalizeLogoHexColor(overrides.fg) : null,
    bg: overrides.bg ? normalizeLogoHexColor(overrides.bg) : null,
    accent: overrides.accent ? normalizeLogoHexColor(overrides.accent) : null,
  };
  const root = d.documentElement;
  if (root && typeof root.setAttribute === 'function' && typeof root.removeAttribute === 'function') {
    const sync = (attr: string, val: string | null | undefined): void => {
      if (val) setLogoAttr(root, attr, val);
      else if (root.getAttribute(attr) !== null) root.removeAttribute(attr);
    };
    sync('data-logo-override-fg', norm.fg);
    sync('data-logo-override-bg', norm.bg);
    sync('data-logo-override-accent', norm.accent);
  }
  return norm;
}

/** Resolves the static PWA/Apple-Touch/ICO palette (M2 Pure Mono Dark + explicit `ui.logo_*` overrides). */
export function resolveStaticLogoColors(overrides: LogoColorOverrides = {}): LogoColors {
  const fgOvr = overrides.fg ? normalizeLogoHexColor(overrides.fg) : null;
  const bgOvr = overrides.bg ? normalizeLogoHexColor(overrides.bg) : null;
  const accOvr = overrides.accent ? normalizeLogoHexColor(overrides.accent) : null;
  const fg = fgOvr ?? DEFAULT_LOGO_FG;
  const bg = bgOvr ?? DEFAULT_LOGO_BG;
  const accent = accOvr ?? (fgOvr && DEFAULT_LOGO_ACCENT === DEFAULT_LOGO_FG ? fg : DEFAULT_LOGO_ACCENT);
  return { fg, bg, accent };
}

/**
 * Resolves the live theme-reactive monochrome SVG tab favicon palette (1:1 with
 * `LogoColorOverrides::resolve_for_theme` in `ui/src/logo.rs`, plus arbitrary custom themes).
 */
export function resolveThemeLogoColors(
  theme: Pick<ResolvedTheme, 'id' | 'scheme' | 'contrast' | 'colors'>,
  overrides: LogoColorOverrides = {},
): LogoColors {
  let baseFg: string;
  let baseBg: string;
  if (theme.id === 'default' && theme.contrast === 'normal') {
    baseFg = theme.scheme === 'light' ? DEFAULT_LOGO_BG : DEFAULT_LOGO_FG;
    baseBg = theme.scheme === 'light' ? DEFAULT_LOGO_FG : DEFAULT_LOGO_BG;
  } else {
    const fallbackFg = theme.scheme === 'light' ? DEFAULT_LOGO_BG : DEFAULT_LOGO_FG;
    const fallbackBg = theme.scheme === 'light' ? DEFAULT_LOGO_FG : DEFAULT_LOGO_BG;
    baseFg = themeColorTokenToHex(theme.colors['--imp-fg']) ?? fallbackFg;
    baseBg = themeColorTokenToHex(theme.colors['--imp-bg']) ?? fallbackBg;
  }
  const fg = (overrides.fg && normalizeLogoHexColor(overrides.fg)) || baseFg;
  const bg = (overrides.bg && normalizeLogoHexColor(overrides.bg)) || baseBg;
  const accent = (overrides.accent && normalizeLogoHexColor(overrides.accent)) || fg;
  return { fg, bg, accent };
}

/** Paints an inline Concept B5 `[data-imp-logo-mark]` SVG with validated hex colors (zero innerHTML). */
export function paintLogoMarkSvg(svg: Element, fgRaw: string, bgRaw: string, accentRaw?: string): boolean {
  const fg = normalizeLogoHexColor(fgRaw);
  const bg = normalizeLogoHexColor(bgRaw);
  if (!fg || !bg) return false;
  const accent = accentRaw !== undefined ? normalizeLogoHexColor(accentRaw) : fg;
  if (!accent) return false;
  setLogoAttr(svg, 'data-logo-fg', fg);
  setLogoAttr(svg, 'data-logo-bg', bg);
  setLogoAttr(svg, 'data-logo-accent', accent);
  const lum = logoRelativeLuminance(bg);
  const stroke = lum < LOGO_DARK_BG_LUM_MAX ? 'white' : (lum > LOGO_LIGHT_BG_LUM_MIN ? 'black' : 'none');
  const opacity = lum < LOGO_DARK_BG_LUM_MAX ? '0.16' : (lum > LOGO_LIGHT_BG_LUM_MIN ? '0.14' : '0');
  for (const el of Array.from(svg.children)) {
    const part = el.getAttribute('data-logo-part');
    if (part === 'bg') setLogoAttr(el, 'fill', bg);
    else if (part === 'dot') setLogoAttr(el, 'fill', accent);
    else if (part === 'fg') setLogoAttr(el, 'fill', fg);
    else if (part === 'ring') {
      setLogoAttr(el, 'stroke', stroke);
      setLogoAttr(el, 'stroke-opacity', opacity);
    }
  }
  return true;
}

/** Creates an inline Concept B5 Prompt-Cursor `i` preview SVG. */
function createLogoMarkSvg(doc: Document, sizePx: number): SVGSVGElement {
  const svg = doc.createElementNS(LOGO_SVG_NS, 'svg');
  svg.setAttribute('viewBox', '0 0 64 64');
  svg.setAttribute('width', String(sizePx));
  svg.setAttribute('height', String(sizePx));
  svg.setAttribute('data-imp-logo-mark', 'preview');
  svg.setAttribute('role', 'img');
  svg.setAttribute('aria-label', 'Logo preview');

  const bgRect = doc.createElementNS(LOGO_SVG_NS, 'rect');
  bgRect.setAttribute('width', '64');
  bgRect.setAttribute('height', '64');
  bgRect.setAttribute('rx', '14');
  bgRect.setAttribute('data-logo-part', 'bg');

  const ringRect = doc.createElementNS(LOGO_SVG_NS, 'rect');
  ringRect.setAttribute('x', '0.75');
  ringRect.setAttribute('y', '0.75');
  ringRect.setAttribute('width', '62.5');
  ringRect.setAttribute('height', '62.5');
  ringRect.setAttribute('rx', '13.25');
  ringRect.setAttribute('fill', 'none');
  ringRect.setAttribute('stroke-width', '1.5');
  ringRect.setAttribute('data-logo-part', 'ring');

  const dotRect = doc.createElementNS(LOGO_SVG_NS, 'rect');
  dotRect.setAttribute('x', String(LOGO_GLYPH_DOT.x));
  dotRect.setAttribute('y', String(LOGO_GLYPH_DOT.y));
  dotRect.setAttribute('width', String(LOGO_GLYPH_DOT.width));
  dotRect.setAttribute('height', String(LOGO_GLYPH_DOT.height));
  dotRect.setAttribute('rx', String(LOGO_GLYPH_DOT.rx));
  dotRect.setAttribute('data-logo-part', 'dot');

  const bodyPath = doc.createElementNS(LOGO_SVG_NS, 'path');
  bodyPath.setAttribute('d', LOGO_GLYPH_BODY_PATH);
  bodyPath.setAttribute('data-logo-part', 'fg');

  svg.append(bgRect, ringRect, dotRect, bodyPath);
  paintLogoMarkSvg(svg, DEFAULT_LOGO_FG, DEFAULT_LOGO_BG, DEFAULT_LOGO_ACCENT);
  return svg;
}

function syncDocumentLogoLinks(
  d: Document,
  live: LogoColors,
  stat: LogoColors | null,
  createIfMissing: boolean,
  paintPreview: boolean,
): void {
  const liveKey = logoCacheKey(live.fg, live.bg, live.accent)!;
  const staticKey = stat ? logoCacheKey(stat.fg, stat.bg, stat.accent)! : null;
  const prefix = readDocBasePath(d);
  const liveSvgHref = `${prefix}/favicon.svg?v=${liveKey}`;
  const iconLinks = d.querySelectorAll('link[rel="icon"]');
  let sawSvg = false;
  if (iconLinks.length > 0) {
    for (const link of iconLinks) {
      const type = (link.getAttribute('type') ?? '').toLowerCase();
      const href = link.getAttribute('href') ?? '';
      const basePath = href.split('?')[0] ?? '';
      const relPath = prefix && basePath.startsWith(prefix) ? basePath.slice(prefix.length) : basePath;
      if (type === 'image/x-icon' || relPath === '/favicon.ico' || href.includes('favicon.ico')) {
        if (staticKey) setLogoAttr(link, 'href', `${prefix}/favicon.ico?v=${staticKey}`);
      } else if (type === 'image/png' && LOGO_PNG_ICON_PATHS.has(relPath)) {
        if (staticKey) setLogoAttr(link, 'href', `${basePath}?v=${staticKey}`);
      } else if (type === 'image/svg+xml' || relPath === '/favicon.svg' || staticKey !== null) {
        sawSvg = true;
        setLogoAttr(link, 'type', 'image/svg+xml');
        setLogoAttr(link, 'sizes', 'any');
        setLogoAttr(link, 'href', liveSvgHref);
      }
    }
  }
  if (!sawSvg && createIfMissing && d.head) {
    const link = d.createElement('link');
    link.setAttribute('rel', 'icon');
    link.setAttribute('type', 'image/svg+xml');
    link.setAttribute('sizes', 'any');
    link.setAttribute('href', liveSvgHref);
    d.head.append(link);
  }
  if (staticKey) {
    for (const link of d.querySelectorAll('link[rel="apple-touch-icon"]')) {
      setLogoAttr(link, 'href', `${prefix}/apple-touch-icon.png?v=${staticKey}`);
    }
  }
  for (const img of d.querySelectorAll('img[data-imp-logo-mark]')) {
    setLogoAttr(img, 'src', liveSvgHref);
  }
  if (paintPreview) {
    for (const svg of d.querySelectorAll('svg[data-imp-logo-mark]')) {
      paintLogoMarkSvg(svg, live.fg, live.bg, live.accent);
    }
  }
}

/** Syncs the live SVG tab favicon to the active theme (honoring `ui.logo_*`). */
export function syncThemeLogoToDocument(
  theme: Pick<ResolvedTheme, 'id' | 'scheme' | 'contrast' | 'colors'> = getResolvedTheme(),
  targetDoc?: Document,
): LogoColors {
  const d = targetDoc ?? (typeof document !== 'undefined' ? document : undefined);
  const overrides = d ? readDomLogoOverrides(d) : {};
  const live = resolveThemeLogoColors(theme, overrides);
  if (d) syncDocumentLogoLinks(d, live, null, false, false);
  return live;
}

/** Subscribes `doc` to live `@imp/theme` changes (immediate sync + abort-safe cleanup). */
export function attachThemeLogoSync(doc: Document, signal?: AbortSignal): () => void {
  syncThemeLogoToDocument(getResolvedTheme(), doc);
  const unsub = onThemeChange((resolved) => {
    syncThemeLogoToDocument(resolved, doc);
  });
  if (signal) {
    if (signal.aborted) {
      unsub();
    } else {
      signal.addEventListener('abort', unsub, { once: true });
    }
  }
  return unsub;
}

/** Applies explicit `[ui].logo_{fg,bg,accent}` overrides (`null` = track active theme / M2 static default). */
export function setLogoColorOverrides(overrides: LogoColorOverrides, targetDoc?: Document): LogoColors {
  const d = targetDoc ?? (typeof document !== 'undefined' ? document : undefined);
  const norm = d ? writeDomLogoOverrides(d, overrides) : overrides;
  const live = resolveThemeLogoColors(getResolvedTheme(), norm);
  const stat = resolveStaticLogoColors(norm);
  if (d) syncDocumentLogoLinks(d, live, stat, true, false);
  return live;
}

/** Updates `<link rel="icon">`, `<link rel="apple-touch-icon">`, and any in-app `[data-imp-logo-mark]`. */
export function applyLogoColorsToDocument(
  fgRaw: string,
  bgRaw: string,
  accentOrDoc?: string | Document,
  targetDoc?: Document,
): boolean {
  const fg = normalizeLogoHexColor(fgRaw);
  const bg = normalizeLogoHexColor(bgRaw);
  if (!fg || !bg) return false;
  const accentRaw = typeof accentOrDoc === 'string' ? accentOrDoc : undefined;
  const accent = accentRaw !== undefined ? normalizeLogoHexColor(accentRaw) : fg;
  if (!accent) return false;
  const d =
    (typeof accentOrDoc === 'object' && accentOrDoc !== null ? accentOrDoc : targetDoc) ??
    (typeof document !== 'undefined' ? document : undefined);
  if (!d) return false;
  const colors: LogoColors = { fg, bg, accent };
  syncDocumentLogoLinks(d, colors, colors, true, true);
  return true;
}

function resolveLogoFieldHex(field: SettingFieldView | null): string | null {
  if (!field) return null;
  if (typeof field.effectiveValue === 'string') {
    const norm = normalizeLogoHexColor(field.effectiveValue);
    if (norm) return norm;
  }
  if (typeof field.defaultValue === 'string') {
    return normalizeLogoHexColor(field.defaultValue);
  }
  return null;
}

function resolveLogoExplicitOverrideHex(field: SettingFieldView | null): string | null {
  if (!field || (field.source === 'default' && !field.modified && field.userValue == null)) {
    return null;
  }
  if (typeof field.effectiveValue === 'string') {
    return normalizeLogoHexColor(field.effectiveValue);
  }
  if (typeof field.userValue === 'string') {
    return normalizeLogoHexColor(field.userValue);
  }
  return null;
}

function hasNonEmptyStringSetting(snapshot: SettingsSnapshot, path: string): boolean {
  const value = findSettingField(snapshot, path)?.effectiveValue;
  return typeof value === 'string' && value.trim().length > 0;
}

/**
 * Returns true when `[ui.feedback]` configures an explicit delivery destination
 * (`script` or `channel`), matching `UiTomlConfig::feedback_state`.
 */
export function hasConfiguredFeedbackDestination(snapshot: SettingsSnapshot): boolean {
  return (
    hasNonEmptyStringSetting(snapshot, 'ui.feedback.script') ||
    hasNonEmptyStringSetting(snapshot, 'ui.feedback.channel')
  );
}

/**
 * Resolves whether UI feedback is enabled from a `SettingsSnapshot` (or a
 * pre-hydration cached destination hint) and runtime plugin availability.
 */
export function resolveFeedbackEnabled(
  snapshot: SettingsSnapshot | null,
  opts: {
    readonly pluginEnabled: boolean;
    readonly configEnabled?: boolean;
    readonly cachedDestination?: boolean;
  },
): boolean {
  if (!snapshot) {
    return Boolean(opts.cachedDestination) || ((opts.configEnabled ?? true) && opts.pluginEnabled);
  }
  if (hasConfiguredFeedbackDestination(snapshot)) return true;
  if (opts.configEnabled !== undefined) return opts.configEnabled && opts.pluginEnabled;
  const fbGroup = findSettingField(snapshot, 'plugins.feedback.enabled');
  const configOn = typeof fbGroup?.effectiveValue === 'boolean' ? fbGroup.effectiveValue : true;
  return configOn && opts.pluginEnabled;
}

/** Applies live hot-reloadable UI & Workbench preferences from a `SettingsSnapshot` in a single frame. */
export function applyLiveSnapshotEffects(
  snapshot: SettingsSnapshot,
  hooks: {
    readonly initialHydrate: boolean;
    readonly changedPaths?: readonly string[];
    readonly applyShortcuts: (overrides: ShortcutOverrides) => void;
    readonly setPendingRestart: (keys: readonly string[]) => void;
    readonly setFeedbackEnabled: (enabled: boolean) => void;
    readonly setFeedbackIncludeScreenshot: (include: boolean) => void;
    readonly setDraftLimit: (limit: number) => void;
  },
): void {
  const touched = new Set(hooks.changedPaths ?? []);
  const shouldApply = (field: SettingFieldView | null): field is SettingFieldView => {
    if (!field) return false;
    if (isAppearanceSettingPath(field.path) && pendingAppearanceTokens.has(field.path)) {
      return false;
    }
    if (touched.has(field.path)) return true;
    if (!hooks.initialHydrate) return true;
    return field.source !== 'default' && field.source !== 'bundle';
  };

  const themeField = findSettingField(snapshot, 'ui.theme');
  if (shouldApply(themeField) && typeof themeField.effectiveValue === 'string') {
    try { setTheme({ theme: themeField.effectiveValue }); } catch { /* ignore unknown custom theme */ }
  }

  const prefs: { colorScheme?: ColorSchemePref; contrast?: ContrastPref; density?: number } = {};
  const schemeField = findSettingField(snapshot, 'ui.color_scheme');
  if (shouldApply(schemeField) && (schemeField.effectiveValue === 'system' || schemeField.effectiveValue === 'light' || schemeField.effectiveValue === 'dark')) {
    prefs.colorScheme = schemeField.effectiveValue;
  }
  const contrastField = findSettingField(snapshot, 'ui.contrast');
  if (shouldApply(contrastField) && (contrastField.effectiveValue === 'system' || contrastField.effectiveValue === 'normal' || contrastField.effectiveValue === 'more')) {
    prefs.contrast = contrastField.effectiveValue;
  }
  const densityField = findSettingField(snapshot, 'ui.density');
  if (shouldApply(densityField) && (densityField.effectiveValue === 'compact' || densityField.effectiveValue === 'default' || densityField.effectiveValue === 'comfortable')) {
    prefs.density = DENSITY_PRESETS[densityField.effectiveValue as DensityPreset];
  }
  if (prefs.colorScheme !== undefined || prefs.contrast !== undefined || prefs.density !== undefined) {
    setUserPrefs(prefs);
  }

  const logoFgField = findSettingField(snapshot, LOGO_FG_PATH);
  const logoBgField = findSettingField(snapshot, LOGO_BG_PATH);
  const logoAccentField = findSettingField(snapshot, LOGO_ACCENT_PATH);
  if (logoFgField || logoBgField || logoAccentField) {
    setLogoColorOverrides({
      fg: resolveLogoExplicitOverrideHex(logoFgField),
      bg: resolveLogoExplicitOverrideHex(logoBgField),
      accent: resolveLogoExplicitOverrideHex(logoAccentField),
    });
  }

  hooks.applyShortcuts(extractShortcutOverrides(snapshot));
  hooks.setPendingRestart(snapshot.pendingRestartKeys);

  const fbGroup = findSettingField(snapshot, 'plugins.feedback.enabled');
  const hasDestination = hasConfiguredFeedbackDestination(snapshot);
  if (fbGroup && typeof fbGroup.effectiveValue === 'boolean') {
    hooks.setFeedbackEnabled(fbGroup.effectiveValue || hasDestination);
  } else if (hasDestination) {
    hooks.setFeedbackEnabled(true);
  }

  const fbShot = findSettingField(snapshot, 'plugins.workbench.feedback_include_screenshot');
  if (fbShot && typeof fbShot.effectiveValue === 'boolean') {
    hooks.setFeedbackIncludeScreenshot(fbShot.effectiveValue);
  }
  const draftLimit = findSettingField(snapshot, 'plugins.workbench.draft_limit');
  if (draftLimit && typeof draftLimit.effectiveValue === 'number' && Number.isFinite(draftLimit.effectiveValue)) {
    hooks.setDraftLimit(draftLimit.effectiveValue);
  }
}

export const DEVICE_TOKENS_CAPABILITY = 'auth.device_tokens' as const;
export const PAIRED_DEVICES_SECTION_ID = 'paired-devices' as const;
export const PAIR_POLL_INTERVAL_MS = 3000;
const PAIR_URGENT_MS = 30_000;
const PAIR_LABEL_MAX_CHARS = 128;
const PAIR_URI_PREFIX = 'impromptu://pair?';
const DEVICE_AUTH_PATH = 'ui.device_auth';
const PAIRED_DEVICES_SEARCH_TEXT =
  'paired devices pair device mobile companion token qr code revoke auth device_auth auth.device_tokens owner read_only';

export type DeviceScope = 'owner' | 'read_only';
export type SettingsSyncPhase = 'live' | 'reconnecting' | 'offline';

export interface ServerHelloInfo {
  readonly instance_id?: string;
  readonly auth_modes?: readonly string[];
  readonly capabilities?: readonly string[];
}

export interface PairedDeviceSummary {
  readonly device_id: string;
  readonly label: string;
  readonly platform: string | null;
  readonly app_version: string | null;
  readonly principal: string;
  readonly scopes: readonly DeviceScope[];
  readonly created_at_ms: number;
  readonly last_seen_ms: number;
  readonly refresh_expires_at_ms: number;
  readonly revoked_at_ms: number | null;
  readonly revoke_reason: string | null;
  readonly current: boolean;
}

export interface PairStartRequest {
  readonly scope: DeviceScope;
  readonly label?: string;
  readonly ttl_secs?: number;
}

export interface PairStartOffer {
  readonly pairing_id: string;
  readonly code: string;
  readonly qr_code: string;
  readonly qr_uri: string | null;
  readonly instance_id: string;
  readonly principal: string;
  readonly scopes: readonly DeviceScope[];
  readonly label: string | null;
  readonly expires_in: number;
  readonly expires_at_ms: number;
}

export interface RevokeDeviceResult {
  readonly ok: boolean;
  readonly device_id: string;
  readonly revoked: boolean;
  readonly already_revoked: boolean;
}

export interface WorkbenchDeviceAuthApi {
  getHello(signal?: AbortSignal): Promise<ServerHelloInfo>;
  listDevices(signal?: AbortSignal): Promise<readonly PairedDeviceSummary[]>;
  startPairing(req: PairStartRequest, signal?: AbortSignal): Promise<PairStartOffer>;
  revokeDevice(deviceId: string, signal?: AbortSignal): Promise<RevokeDeviceResult>;
}

function isPlainRecord(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}

function parseDeviceScopes(raw: unknown): readonly DeviceScope[] {
  if (!Array.isArray(raw)) return [];
  const out: DeviceScope[] = [];
  for (const item of raw) {
    if ((item === 'owner' || item === 'read_only') && !out.includes(item)) out.push(item);
  }
  return out;
}

function optTrimmedString(raw: unknown): string | null {
  if (typeof raw !== 'string') return null;
  const t = raw.trim();
  return t.length > 0 ? t : null;
}

function finiteNumberOr(raw: unknown, fallback: number): number {
  return typeof raw === 'number' && Number.isFinite(raw) ? raw : fallback;
}

function optFiniteNumber(raw: unknown): number | null {
  return typeof raw === 'number' && Number.isFinite(raw) ? raw : null;
}

function sanitizePairUri(raw: unknown): string | null {
  if (typeof raw !== 'string') return null;
  if (!raw.startsWith(PAIR_URI_PREFIX) || raw.length <= PAIR_URI_PREFIX.length) return null;
  if (LOGO_CTRL_RE.test(raw) || /\s/.test(raw)) return null;
  return raw;
}

function parsePairedDevice(raw: unknown): PairedDeviceSummary | null {
  if (!isPlainRecord(raw)) return null;
  const deviceId = optTrimmedString(raw['device_id']);
  if (!deviceId) return null;
  const scopes = parseDeviceScopes(raw['scopes']);
  return {
    device_id: deviceId,
    label: optTrimmedString(raw['label']) ?? deviceId,
    platform: optTrimmedString(raw['platform']),
    app_version: optTrimmedString(raw['app_version']),
    principal: optTrimmedString(raw['principal']) ?? '',
    scopes: scopes.length > 0 ? scopes : ['read_only'],
    created_at_ms: finiteNumberOr(raw['created_at_ms'], 0),
    last_seen_ms: finiteNumberOr(raw['last_seen_ms'], 0),
    refresh_expires_at_ms: finiteNumberOr(raw['refresh_expires_at_ms'], 0),
    revoked_at_ms: optFiniteNumber(raw['revoked_at_ms']),
    revoke_reason: optTrimmedString(raw['revoke_reason']),
    current: raw['current'] === true,
  };
}

const deviceApiClients = new WeakMap<object, ImpClient>();

/** Creates typed `/api/hello` and `/api/auth/{devices,pair/start}` callers backed by `ImpClient`. */
export function createHttpDeviceAuthApi(client: ImpClient): WorkbenchDeviceAuthApi {
  const api: WorkbenchDeviceAuthApi = {
    async getHello(signal?: AbortSignal): Promise<ServerHelloInfo> {
      const raw = await client.json<unknown>('/api/hello', {
        method: 'GET',
        cache: 'no-store',
        ...(signal ? { signal } : {}),
      });
      if (!isPlainRecord(raw)) return {};
      const caps = Array.isArray(raw['capabilities'])
        ? raw['capabilities'].filter((x): x is string => typeof x === 'string')
        : undefined;
      const modes = Array.isArray(raw['auth_modes'])
        ? raw['auth_modes'].filter((x): x is string => typeof x === 'string')
        : undefined;
      const instanceId = optTrimmedString(raw['instance_id']) ?? undefined;
      return {
        ...(instanceId !== undefined ? { instance_id: instanceId } : {}),
        ...(modes !== undefined ? { auth_modes: modes } : {}),
        ...(caps !== undefined ? { capabilities: caps } : {}),
      };
    },
    async listDevices(signal?: AbortSignal): Promise<readonly PairedDeviceSummary[]> {
      const raw = await client.json<unknown>('/api/auth/devices', {
        method: 'GET',
        cache: 'no-store',
        ...(signal ? { signal } : {}),
      });
      if (!isPlainRecord(raw) || !Array.isArray(raw['devices'])) {
        throw new Error('Invalid paired devices response');
      }
      const out: PairedDeviceSummary[] = [];
      for (const item of raw['devices']) {
        const parsed = parsePairedDevice(item);
        if (parsed) out.push(parsed);
      }
      return out;
    },
    async startPairing(req: PairStartRequest, signal?: AbortSignal): Promise<PairStartOffer> {
      const label = req.label?.trim() ?? '';
      const raw = await client.json<unknown>('/api/auth/pair/start', {
        method: 'POST',
        cache: 'no-store',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({
          scope: req.scope,
          ...(label ? { label } : {}),
          ...(req.ttl_secs !== undefined ? { ttl_secs: req.ttl_secs } : {}),
        }),
        ...(signal ? { signal } : {}),
      });
      if (!isPlainRecord(raw)) throw new Error('Invalid pairing response');
      const pairingId = optTrimmedString(raw['pairing_id']);
      const code = optTrimmedString(raw['code']);
      if (!pairingId || !code) throw new Error('Invalid pairing response');
      const scopes = parseDeviceScopes(raw['scopes']);
      return {
        pairing_id: pairingId,
        code,
        qr_code: optTrimmedString(raw['qr_code']) ?? '',
        qr_uri: sanitizePairUri(raw['qr_uri']),
        instance_id: optTrimmedString(raw['instance_id']) ?? '',
        principal: optTrimmedString(raw['principal']) ?? '',
        scopes: scopes.length > 0 ? scopes : [req.scope],
        label: optTrimmedString(raw['label']),
        expires_in: finiteNumberOr(raw['expires_in'], Number.NaN),
        expires_at_ms: finiteNumberOr(raw['expires_at_ms'], Number.NaN),
      };
    },
    async revokeDevice(deviceId: string, signal?: AbortSignal): Promise<RevokeDeviceResult> {
      const clean = deviceId.trim();
      if (!clean) throw new Error('Missing device ID');
      const raw = await client.json<unknown>(`/api/auth/devices/${encodeURIComponent(clean)}`, {
        method: 'DELETE',
        cache: 'no-store',
        ...(signal ? { signal } : {}),
      });
      const obj = isPlainRecord(raw) ? raw : {};
      return {
        ok: obj['ok'] !== false,
        device_id: optTrimmedString(obj['device_id']) ?? clean,
        revoked: obj['revoked'] !== false,
        already_revoked: obj['already_revoked'] === true,
      };
    },
  };
  deviceApiClients.set(api.getHello, client);
  return api;
}

/** Returns true iff `/api/hello` advertises the `auth.device_tokens` capability. */
export function hasDeviceAuthCapability(hello: ServerHelloInfo | null | undefined): boolean {
  return Array.isArray(hello?.capabilities) && hello.capabilities.includes(DEVICE_TOKENS_CAPABILITY);
}

/** Returns the primary scope label (`owner` takes precedence over `read_only`). */
export function primaryDeviceScope(scopes: readonly DeviceScope[]): DeviceScope {
  return scopes.includes('owner') ? 'owner' : 'read_only';
}

/** Returns true when the caller is authenticated as a paired device lacking `owner` scope. */
export function isReadOnlyDeviceCaller(devices: readonly PairedDeviceSummary[]): boolean {
  const current = devices.find((d) => d.current);
  return current !== undefined && !current.scopes.includes('owner');
}

/** Returns true when the caller may revoke `device` (active; self-only for `read_only` callers). */
export function canRevokePairedDevice(device: PairedDeviceSummary, callerReadOnly: boolean): boolean {
  if (device.revoked_at_ms !== null) return false;
  return !callerReadOnly || device.current;
}

/** Orders paired devices: active before revoked, current device first, newest first, then ID. */
export function sortPairedDevices(devices: readonly PairedDeviceSummary[]): PairedDeviceSummary[] {
  return [...devices].sort((a, b) => {
    const aRev = a.revoked_at_ms !== null ? 1 : 0;
    const bRev = b.revoked_at_ms !== null ? 1 : 0;
    if (aRev !== bRev) return aRev - bRev;
    if (a.current !== b.current) return a.current ? -1 : 1;
    if (a.created_at_ms !== b.created_at_ms) return b.created_at_ms - a.created_at_ms;
    return a.device_id.localeCompare(b.device_id);
  });
}

/** Returns true when the Paired Devices section matches active Settings search/section filters. */
export function matchesPairedDevicesFilter(
  query: string,
  modifiedOnly: boolean,
  sectionFilter = '',
  devices: readonly PairedDeviceSummary[] = [],
): boolean {
  if (modifiedOnly) return false;
  const secKey = sectionFilter.trim().toLowerCase();
  if (
    secKey &&
    secKey !== PAIRED_DEVICES_SECTION_ID &&
    secKey !== 'paired_devices' &&
    secKey !== 'devices' &&
    secKey !== 'general'
  ) {
    return false;
  }
  const q = query.trim().toLowerCase();
  if (!q) return true;
  if (PAIRED_DEVICES_SEARCH_TEXT.includes(q)) return true;
  return devices.some(
    (d) =>
      d.label.toLowerCase().includes(q) ||
      d.device_id.toLowerCase().includes(q) ||
      (d.platform?.toLowerCase().includes(q) ?? false) ||
      d.principal.toLowerCase().includes(q) ||
      d.scopes.some((s) => s.includes(q)),
  );
}

/** Computes a local expiry deadline anchored on `expires_in` (clock-skew safe) with `expires_at_ms` fallback. */
export function computePairingDeadlineMs(
  offer: Pick<PairStartOffer, 'expires_in' | 'expires_at_ms'>,
  nowMs: number,
): number {
  if (Number.isFinite(offer.expires_in)) {
    return offer.expires_in <= 0 ? nowMs : nowMs + Math.round(offer.expires_in * 1000);
  }
  if (Number.isFinite(offer.expires_at_ms)) return offer.expires_at_ms;
  return nowMs;
}

/** Formats remaining pairing TTL milliseconds as `M:SS` (or `H:MM:SS` when `>= 1h`). */
export function formatPairingCountdown(remainingMs: number): string {
  const totalSecs = Math.max(0, Math.ceil(remainingMs / 1000));
  const hrs = Math.floor(totalSecs / 3600);
  const mins = Math.floor((totalSecs % 3600) / 60);
  const secs = totalSecs % 60;
  const ss = String(secs).padStart(2, '0');
  if (hrs > 0) return `${hrs}:${String(mins).padStart(2, '0')}:${ss}`;
  return `${mins}:${ss}`;
}

function formatPairingCode(raw: string): string {
  const clean = raw.trim();
  return /^[0-9A-Za-z]{8}$/.test(clean) ? `${clean.slice(0, 4)}-${clean.slice(4)}`.toUpperCase() : clean;
}

const PLATFORM_LABELS: Readonly<Record<string, string>> = Object.freeze({
  ios: 'iOS',
  ipados: 'iPadOS',
  android: 'Android',
  macos: 'macOS',
  linux: 'Linux',
  windows: 'Windows',
  web: 'Web',
});

function formatDevicePlatform(platform: string | null, appVersion: string | null): string {
  const p = platform ? (PLATFORM_LABELS[platform.toLowerCase()] ?? platform) : '';
  const v = appVersion ? (appVersion.startsWith('v') ? appVersion : `v${appVersion}`) : '';
  if (p && v) return `${p} ${v}`;
  return p || v;
}

function formatRevokeReason(reason: string | null): string {
  if (!reason || reason === 'revoked') return '';
  if (reason === 'refresh_token_reuse') return 'refresh token reuse detected';
  return reason.replace(/_/g, ' ');
}

function httpErrorStatus(err: unknown): number | null {
  if (!isPlainRecord(err)) return null;
  const s = err['status'];
  return typeof s === 'number' && Number.isFinite(s) ? s : null;
}

function isAbortError(err: unknown): boolean {
  return isPlainRecord(err) && err['name'] === 'AbortError';
}

function isNetworkError(err: unknown): boolean {
  return err instanceof TypeError && httpErrorStatus(err) === null;
}

function errorMessage(err: unknown, fallback: string): string {
  if (err instanceof Error && err.message.trim()) return err.message.trim();
  return fallback;
}

function findConsumedPairingDevice(
  devices: readonly PairedDeviceSummary[],
  knownIds: ReadonlySet<string>,
  scope: DeviceScope,
  principal: string,
  serverStartedAtMs: number | null,
): PairedDeviceSummary | null {
  for (const d of devices) {
    if (knownIds.has(d.device_id) || d.revoked_at_ms !== null) continue;
    if (!d.scopes.includes(scope)) continue;
    if (principal && d.principal && d.principal !== principal) continue;
    if (serverStartedAtMs !== null && d.created_at_ms > 0 && d.created_at_ms < serverStartedAtMs) continue;
    return d;
  }
  return null;
}

// ── Zero-dependency ISO/IEC 18004 QR encoder (byte mode, ECC-M, versions 1–16) ──

export interface QrMatrix {
  readonly version: number;
  readonly size: number;
  readonly mask: number;
  readonly modules: Uint8Array;
}

const QR_M_EC_PER_BLOCK = [10, 16, 26, 18, 24, 16, 18, 22, 22, 26, 30, 22, 22, 24, 24, 28] as const;
const QR_M_NUM_BLOCKS = [1, 1, 1, 2, 2, 4, 4, 4, 5, 5, 5, 8, 9, 9, 10, 10] as const;
const QR_TOTAL_CODEWORDS = [26, 44, 70, 100, 134, 172, 196, 242, 292, 346, 404, 466, 532, 581, 655, 733] as const;

function qrGfMul(x: number, y: number): number {
  let z = 0;
  for (let i = 7; i >= 0; i--) {
    z = (z << 1) ^ ((z >>> 7) * 0x11d);
    z ^= ((y >>> i) & 1) * x;
  }
  return z;
}

function qrRsDivisor(degree: number): Uint8Array {
  const res = new Uint8Array(degree);
  res[degree - 1] = 1;
  let root = 1;
  for (let i = 0; i < degree; i++) {
    for (let j = 0; j < degree; j++) {
      res[j] = qrGfMul(res[j]!, root);
      if (j + 1 < degree) res[j] = res[j]! ^ res[j + 1]!;
    }
    root = qrGfMul(root, 2);
  }
  return res;
}

function qrRsRemainder(data: Uint8Array, divisor: Uint8Array): Uint8Array {
  const deg = divisor.length;
  const res = new Uint8Array(deg);
  for (let i = 0; i < data.length; i++) {
    const factor = data[i]! ^ res[0]!;
    res.copyWithin(0, 1);
    res[deg - 1] = 0;
    for (let j = 0; j < deg; j++) res[j] = res[j]! ^ qrGfMul(divisor[j]!, factor);
  }
  return res;
}

function qrAlignmentPositions(version: number): number[] {
  if (version === 1) return [];
  const numAlign = Math.floor(version / 7) + 2;
  const size = version * 4 + 17;
  const step = Math.ceil((size - 13) / (2 * numAlign - 2)) * 2;
  const out = [6];
  for (let pos = size - 7; out.length < numAlign; pos -= step) out.splice(1, 0, pos);
  return out;
}

function qrMaskBit(mask: number, x: number, y: number): boolean {
  switch (mask) {
    case 0: return (x + y) % 2 === 0;
    case 1: return y % 2 === 0;
    case 2: return x % 3 === 0;
    case 3: return (x + y) % 3 === 0;
    case 4: return (Math.floor(x / 3) + Math.floor(y / 2)) % 2 === 0;
    case 5: return ((x * y) % 2) + ((x * y) % 3) === 0;
    case 6: return (((x * y) % 2) + ((x * y) % 3)) % 2 === 0;
    default: return (((x + y) % 2) + ((x * y) % 3)) % 2 === 0;
  }
}

function qrDrawFormatBits(modules: Uint8Array, isFunc: Uint8Array, size: number, mask: number): void {
  // ECC-M format indicator is 0b00, so data = (0 << 3) | mask.
  let rem = mask;
  for (let i = 0; i < 10; i++) rem = (rem << 1) ^ ((rem >>> 9) * 0x537);
  const bits = ((mask << 10) | rem) ^ 0x5412;
  const set = (x: number, y: number, bit: number): void => {
    const idx = y * size + x;
    modules[idx] = bit;
    isFunc[idx] = 1;
  };
  for (let i = 0; i <= 5; i++) set(8, i, (bits >>> i) & 1);
  set(8, 7, (bits >>> 6) & 1);
  set(8, 8, (bits >>> 7) & 1);
  set(7, 8, (bits >>> 8) & 1);
  for (let i = 9; i < 15; i++) set(14 - i, 8, (bits >>> i) & 1);
  for (let i = 0; i < 8; i++) set(size - 1 - i, 8, (bits >>> i) & 1);
  for (let i = 8; i < 15; i++) set(8, size - 15 + i, (bits >>> i) & 1);
  set(8, size - 8, 1);
}

function qrFinderPenaltyCount(hist: readonly number[]): number {
  const n = hist[1]!;
  const core = n > 0 && hist[2] === n && hist[3] === n * 3 && hist[4] === n && hist[5] === n;
  if (!core) return 0;
  return (hist[0]! >= n * 4 && hist[6]! >= n ? 1 : 0) + (hist[6]! >= n * 4 && hist[0]! >= n ? 1 : 0);
}

function qrPenalty(modules: Uint8Array, size: number): number {
  let score = 0;
  const pushHist = (hist: number[], run: number): void => {
    if (hist[0] === 0) run += size;
    hist.pop();
    hist.unshift(run);
  };
  const scanLine = (vertical: boolean): void => {
    for (let a = 0; a < size; a++) {
      let runColor = 0;
      let runLen = 0;
      const hist = [0, 0, 0, 0, 0, 0, 0];
      for (let b = 0; b < size; b++) {
        const c = modules[vertical ? b * size + a : a * size + b]!;
        if (c === runColor) {
          runLen++;
          if (runLen === 5) score += 3;
          else if (runLen > 5) score += 1;
        } else {
          pushHist(hist, runLen);
          if (runColor === 0) score += qrFinderPenaltyCount(hist) * 40;
          runColor = c;
          runLen = 1;
        }
      }
      if (runColor === 1) {
        pushHist(hist, runLen);
        runLen = 0;
      }
      runLen += size;
      pushHist(hist, runLen);
      score += qrFinderPenaltyCount(hist) * 40;
    }
  };
  scanLine(false);
  scanLine(true);

  let dark = 0;
  for (let y = 0; y < size; y++) {
    for (let x = 0; x < size; x++) {
      const c = modules[y * size + x]!;
      dark += c;
      if (
        x + 1 < size &&
        y + 1 < size &&
        c === modules[y * size + x + 1] &&
        c === modules[(y + 1) * size + x] &&
        c === modules[(y + 1) * size + x + 1]
      ) {
        score += 3;
      }
    }
  }
  const total = size * size;
  const k = Math.ceil(Math.abs(dark * 20 - total * 10) / total) - 1;
  if (k > 0) score += k * 10;
  return score;
}

/** Encodes UTF-8 `text` as an ISO/IEC 18004 byte-mode ECC-M QR matrix (v1–v16, up to 450 bytes), or `null`. */
export function encodeQrMatrix(text: string): QrMatrix | null {
  const bytes = new TextEncoder().encode(text);
  if (bytes.length === 0) return null;
  let version = 0;
  let dataCodewords = 0;
  for (let v = 1; v <= QR_TOTAL_CODEWORDS.length; v++) {
    const cap = QR_TOTAL_CODEWORDS[v - 1]! - QR_M_EC_PER_BLOCK[v - 1]! * QR_M_NUM_BLOCKS[v - 1]!;
    const countBits = v <= 9 ? 8 : 16;
    if (4 + countBits + bytes.length * 8 <= cap * 8) {
      version = v;
      dataCodewords = cap;
      break;
    }
  }
  if (version === 0) return null;

  const bits: number[] = [];
  const appendBits = (val: number, len: number): void => {
    for (let i = len - 1; i >= 0; i--) bits.push((val >>> i) & 1);
  };
  appendBits(0b0100, 4);
  appendBits(bytes.length, version <= 9 ? 8 : 16);
  for (let i = 0; i < bytes.length; i++) appendBits(bytes[i]!, 8);
  const capBits = dataCodewords * 8;
  appendBits(0, Math.min(4, capBits - bits.length));
  appendBits(0, (8 - (bits.length & 7)) & 7);
  for (let pad = 0xec; bits.length < capBits; pad ^= 0xec ^ 0x11) appendBits(pad, 8);

  const data = new Uint8Array(dataCodewords);
  for (let i = 0; i < bits.length; i++) data[i >>> 3] = data[i >>> 3]! | (bits[i]! << (7 - (i & 7)));

  const ecLen = QR_M_EC_PER_BLOCK[version - 1]!;
  const numBlocks = QR_M_NUM_BLOCKS[version - 1]!;
  const shortLen = Math.floor(dataCodewords / numBlocks);
  const numShort = numBlocks - (dataCodewords % numBlocks);
  const divisor = qrRsDivisor(ecLen);
  const dataBlocks: Uint8Array[] = [];
  const ecBlocks: Uint8Array[] = [];
  let offset = 0;
  for (let b = 0; b < numBlocks; b++) {
    const len = shortLen + (b < numShort ? 0 : 1);
    const slice = data.subarray(offset, offset + len);
    offset += len;
    dataBlocks.push(slice);
    ecBlocks.push(qrRsRemainder(slice, divisor));
  }
  const codewords = new Uint8Array(QR_TOTAL_CODEWORDS[version - 1]!);
  let cwIdx = 0;
  for (let i = 0; i <= shortLen; i++) {
    for (let b = 0; b < numBlocks; b++) {
      const blk = dataBlocks[b]!;
      if (i < blk.length) codewords[cwIdx++] = blk[i]!;
    }
  }
  for (let i = 0; i < ecLen; i++) {
    for (let b = 0; b < numBlocks; b++) codewords[cwIdx++] = ecBlocks[b]![i]!;
  }

  const size = version * 4 + 17;
  const modules = new Uint8Array(size * size);
  const isFunc = new Uint8Array(size * size);
  const setFunc = (x: number, y: number, dark: boolean): void => {
    const idx = y * size + x;
    modules[idx] = dark ? 1 : 0;
    isFunc[idx] = 1;
  };

  for (let i = 0; i < size; i++) {
    setFunc(6, i, (i & 1) === 0);
    setFunc(i, 6, (i & 1) === 0);
  }
  const drawFinder = (cx: number, cy: number): void => {
    for (let dy = -4; dy <= 4; dy++) {
      for (let dx = -4; dx <= 4; dx++) {
        const x = cx + dx;
        const y = cy + dy;
        if (x < 0 || x >= size || y < 0 || y >= size) continue;
        const dist = Math.max(Math.abs(dx), Math.abs(dy));
        setFunc(x, y, dist !== 2 && dist !== 4);
      }
    }
  };
  drawFinder(3, 3);
  drawFinder(size - 4, 3);
  drawFinder(3, size - 4);

  const align = qrAlignmentPositions(version);
  for (let i = 0; i < align.length; i++) {
    for (let j = 0; j < align.length; j++) {
      if (
        (i === 0 && j === 0) ||
        (i === 0 && j === align.length - 1) ||
        (i === align.length - 1 && j === 0)
      ) {
        continue;
      }
      const cx = align[i]!;
      const cy = align[j]!;
      for (let dy = -2; dy <= 2; dy++) {
        for (let dx = -2; dx <= 2; dx++) {
          setFunc(cx + dx, cy + dy, Math.max(Math.abs(dx), Math.abs(dy)) !== 1);
        }
      }
    }
  }

  qrDrawFormatBits(modules, isFunc, size, 0);
  if (version >= 7) {
    let rem = version;
    for (let i = 0; i < 12; i++) rem = (rem << 1) ^ ((rem >>> 11) * 0x1f25);
    const vBits = (version << 12) | rem;
    for (let i = 0; i < 18; i++) {
      const dark = ((vBits >>> i) & 1) === 1;
      const a = size - 11 + (i % 3);
      const b = Math.floor(i / 3);
      setFunc(a, b, dark);
      setFunc(b, a, dark);
    }
  }

  let bitIdx = 0;
  const totalBits = codewords.length * 8;
  for (let right = size - 1; right >= 1; right -= 2) {
    if (right === 6) right = 5;
    const upward = ((right + 1) & 2) === 0;
    for (let vert = 0; vert < size; vert++) {
      const y = upward ? size - 1 - vert : vert;
      for (let j = 0; j < 2; j++) {
        const x = right - j;
        const idx = y * size + x;
        if (isFunc[idx]) continue;
        modules[idx] = bitIdx < totalBits ? (codewords[bitIdx >>> 3]! >>> (7 - (bitIdx & 7))) & 1 : 0;
        bitIdx++;
      }
    }
  }

  const toggleMask = (mask: number): void => {
    for (let y = 0; y < size; y++) {
      for (let x = 0; x < size; x++) {
        const idx = y * size + x;
        if (!isFunc[idx] && qrMaskBit(mask, x, y)) modules[idx] = modules[idx]! ^ 1;
      }
    }
  };

  let bestMask = 0;
  let bestScore = Number.POSITIVE_INFINITY;
  for (let mask = 0; mask < 8; mask++) {
    toggleMask(mask);
    qrDrawFormatBits(modules, isFunc, size, mask);
    const score = qrPenalty(modules, size);
    if (score < bestScore) {
      bestScore = score;
      bestMask = mask;
    }
    toggleMask(mask);
  }
  toggleMask(bestMask);
  qrDrawFormatBits(modules, isFunc, size, bestMask);
  return { version, size, mask: bestMask, modules };
}

/** Converts a `QrMatrix` to a compact run-length-merged SVG path `d` string with a `quietZone` margin. */
export function qrMatrixToSvgPath(qr: QrMatrix, quietZone = 4): string {
  const parts: string[] = [];
  const { size, modules } = qr;
  for (let y = 0; y < size; y++) {
    let x = 0;
    while (x < size) {
      if (modules[y * size + x] === 1) {
        let end = x + 1;
        while (end < size && modules[y * size + end] === 1) end++;
        const run = end - x;
        parts.push(`M${x + quietZone} ${y + quietZone}h${run}v1h-${run}z`);
        x = end;
      } else {
        x++;
      }
    }
  }
  return parts.join('');
}

export const OFFLINE_SHELL_SECTION_ID = 'offline-storage';

export interface WorkbenchOfflineShellOptions {
  readonly state: ReadonlySignal<ShellWarmState>;
  readonly clearShellCache: () => Promise<void>;
}

/** Formats a concise status line for the native iOS offline app-shell cache in Settings. */
export function formatOfflineShellStatus(state: ShellWarmState, offline: boolean): string {
  const ver = state.warmedUiVersion ? `Cached shell: ${state.warmedUiVersion}.` : 'No offline shell cached yet.';
  let detail = '';
  if (state.phase === 'warming') detail = 'Updating offline shell in the background\u2026';
  else if (state.phase === 'deferred' && state.reason === 'constrained') detail = 'Auto-update deferred (Low Data Mode).';
  else if (state.phase === 'skipped' && state.reason === 'low_storage') detail = 'Warming skipped (low device storage).';
  else if (state.phase === 'disabled' && state.reason === 'hot_reload') detail = 'Warming paused while hot reload is active.';
  else if (state.phase === 'failed') {
    const overBudget = state.reason === 'too_many_assets'
      || state.reason === 'asset_too_large'
      || state.reason === 'decoded_budget_exceeded'
      || state.reason === 'transfer_budget_exceeded';
    detail = overBudget
      ? `Last warm skipped (exceeded cache budget: ${state.reason}).`
      : `Last warm failed (${state.reason ?? 'error'}); retrying automatically.`;
  } else if (state.phase === 'ready' && state.skippedOptional) {
    detail = `${state.skippedOptional} optional asset${state.skippedOptional === 1 ? '' : 's'} skipped to fit budget.`;
  }
  const suffix = offline ? 'Reconnect to clear and reload the app shell.' : 'Clears HTTP-cached shell assets only; keeps cached data, drafts, and queued writes.';
  return [ver, detail, suffix].filter(Boolean).join(' ');
}

export interface WorkbenchSwShellState {
  readonly phase: 'idle' | 'warming' | 'ready' | 'skipped' | 'failed';
  readonly uiVersion: string | null;
  readonly reason?: 'hot_reload' | 'unsupported' | 'error';
}

export interface WorkbenchOfflineStorageSnapshot {
  readonly stats: OfflineCacheStats;
  readonly usageBytes: number | null;
  readonly quotaBytes: number | null;
  readonly persisted: boolean | null;
  readonly visibleOutboxCount: number;
  readonly lastSyncedAt: number | null;
  readonly storageDegraded: boolean;
}

export interface WorkbenchOfflineStorageOptions {
  readonly swState?: ReadonlySignal<WorkbenchSwShellState>;
  readonly authRequired?: ReadonlySignal<boolean>;
  readonly outboxVersion?: ReadonlySignal<number>;
  readonly loadSnapshot: () => Promise<WorkbenchOfflineStorageSnapshot>;
  readonly requestPersist?: () => Promise<boolean>;
  readonly clearOfflineCache: () => Promise<void>;
  readonly clearAppShell?: () => Promise<void>;
  readonly discardQueueAndDrafts: () => Promise<void>;
  readonly signOut?: () => Promise<void>;
  readonly now?: () => number;
}

export function formatSwShellStatus(state: WorkbenchSwShellState, offline: boolean): string {
  const ver = state.uiVersion ? `Service Worker shell: ${state.uiVersion}.` : 'Service Worker shell: not cached yet.';
  let detail = '';
  if (state.phase === 'ready') detail = 'Ready for offline launch.';
  else if (state.phase === 'warming') detail = 'Caching offline shell\u2026';
  else if (state.phase === 'skipped') {
    detail = state.reason === 'hot_reload'
      ? 'Skipped while hot reload is active.'
      : 'Skipped (Service Worker unavailable).';
  } else if (state.phase === 'failed') {
    detail = 'Last precache failed; will retry on reconnect.';
  }
  const suffix = offline ? 'Reconnect to clear and reload the app shell.' : '';
  return [ver, detail, suffix].filter(Boolean).join(' ');
}

export function matchesOfflineShellFilter(query: string, modifiedOnly: boolean, sectionFilter = ''): boolean {
  if (modifiedOnly) return false;
  const sec = sectionFilter.trim().toLowerCase();
  if (sec && sec !== OFFLINE_SHELL_SECTION_ID && sec !== 'offline' && sec !== 'storage' && sec !== 'general') {
    return false;
  }
  const q = query.trim().toLowerCase();
  return !q || 'offline storage app shell cache clear reload warm quota usage persist outbox queue queued draft drafts blobs records pages sign out logout'.includes(q);
}

export interface WorkbenchSettingsApi extends Partial<WorkbenchDeviceAuthApi> {
  getSettings(): Promise<SettingsSnapshot>;
  getRawSettings(): Promise<RawSettingsResponse>;
  patchSettings(baseHash: string, ops: readonly SettingsPatchOp[]): Promise<SettingsPatchOutcome>;
  requestRestart(): Promise<boolean>;
}

export interface SettingsDefaultViewOption {
  readonly value: string;
  readonly label: string;
}

export interface WorkbenchSettingsOptions {
  readonly api: WorkbenchSettingsApi;
  readonly snapshot: Signal<SettingsSnapshot | null>;
  readonly query: ReadonlySignal<string>;
  readonly modifiedOnly: ReadonlySignal<boolean>;
  readonly section: ReadonlySignal<string>;
  readonly syncPhase?: ReadonlySignal<SettingsSyncPhase>;
  readonly drivables?: DrivableRegistry;
  readonly initialLoad?: Promise<SettingsSnapshot | null>;
  readonly offline?: ReadonlySignal<boolean>;
  readonly offlineShell?: WorkbenchOfflineShellOptions;
  readonly offlineStorage?: WorkbenchOfflineStorageOptions;
  readonly pluginSetup?: ProviderSetupApi | false;
  /** Live enabled `[[ui.pages]]` options for `plugins.workbench.default_view` (excluding `""` Automatic). */
  readonly defaultViewOptions?: ReadonlySignal<readonly SettingsDefaultViewOption[]>;
  /** True when zero non-`settings` pages are currently enabled (`specs/workbench.md` §7.3 #2). */
  readonly emptyWorkspace?: ReadonlySignal<boolean>;
  readonly setQuery: (q: string) => void;
  readonly setModifiedOnly: (on: boolean) => void;
  readonly setSection?: (section: string) => void;
  readonly onSnapshotCommitted: (snap: SettingsSnapshot, changedPaths: readonly string[]) => void;
  readonly signal: AbortSignal;
}

export interface MountedWorkbenchSettings {
  reload(): Promise<void>;
  refreshRawIfOpen(): Promise<void>;
  refreshDevices(opts?: { readonly reprobe?: boolean; readonly silent?: boolean }): Promise<void>;
  refreshProviders(): Promise<void>;
  refreshOfflineStorage(): Promise<void>;
  closePairingDialog(): void;
  /** Synchronously mounts all deferred rows in a currently filtered section (by ID). */
  materializeSection(sectionId: string): boolean;
  /** Synchronously mounts all deferred sections in a currently filtered category; returns count newly completed. */
  materializeCategory(categoryId: SettingsCategoryId): number;
  /** Synchronously mounts the deferred section/chunk owning `path` and returns its row element if present. */
  materializeField(path: string): HTMLElement | null;
}

const SETTINGS_COMPACT_BREAKPOINT_PX = 768;
const SETTINGS_EAGER_ROWS_COMPACT = 6;
const SETTINGS_EAGER_ROWS_DESKTOP = 10;
const SETTINGS_FILTERED_EAGER_MAX_ROWS = 40;
const SETTINGS_LAZY_CHUNK_ROWS = 12;
const SETTINGS_LAZY_CHUNK_TAIL_MERGE = 3;
const SETTINGS_LAZY_ROOT_MARGIN_PX = 240;
const SETTINGS_LAZY_ROOT_MARGIN = `${SETTINGS_LAZY_ROOT_MARGIN_PX}px 0px`;
const SETTINGS_LAZY_FRAME_BUDGET_MS = 8;
const SETTINGS_CAT_TITLE_EST_PX = 20;
const SETTINGS_CAT_GAP_PX = 16;
const SETTINGS_SEC_GAP_PX = 4;
const SETTINGS_FOCUSABLE_SEL =
  ':is(button, input:not([type="hidden"]), textarea, a[href], [tabindex="0"]):not([disabled]):not([aria-disabled="true"]):not([hidden])';

type SettingRowSpec =
  | { readonly kind: 'field'; readonly field: SettingFieldView; readonly paths: readonly string[] }
  | {
      readonly kind: 'logo';
      readonly fg: SettingFieldView;
      readonly bg: SettingFieldView;
      readonly accent: SettingFieldView | null;
      readonly paths: readonly string[];
    };

function estimateFieldBlockSize(
  f: SettingFieldView,
  compact: boolean,
  errors: ReadonlyMap<string, string>,
): number {
  let h: number;
  switch (f.control) {
    case 'enum': h = compact ? 146 : 105; break;
    case 'boolean': h = compact ? 162 : 112; break;
    case 'integer':
    case 'number': h = compact ? 149 : 101; break;
    case 'secret': h = compact ? 179 : 119; break;
    case 'string_list': h = compact ? 190 : 132; break;
    case 'chord': h = compact ? 137 : 101; break;
    case 'record_map': {
      const entries = f.effectiveValue && typeof f.effectiveValue === 'object' && !Array.isArray(f.effectiveValue)
        ? Math.min(Object.keys(f.effectiveValue as Record<string, unknown>).length, 12)
        : 0;
      h = (compact ? 176 : 110) + entries * 32;
      break;
    }
    default: h = compact ? 160 : 110; break;
  }
  if (!f.description) h -= compact ? 22 : 18;
  if (f.modified && f.control !== 'secret') h += 18;
  if (errors.size > 0 && errors.has(f.path)) h += 20;
  return h;
}

function estimateLogoBlockSize(compact: boolean, errors: ReadonlyMap<string, string>, hasAccent: boolean): number {
  let h = compact ? 252 : 139;
  if (errors.size > 0) {
    if (errors.has(LOGO_FG_PATH)) h += 20;
    if (errors.has(LOGO_BG_PATH)) h += 20;
    if (hasAccent && errors.has(LOGO_ACCENT_PATH)) h += 20;
  }
  return h;
}

function estimateChunkBlockSize(
  rows: readonly SettingRowSpec[],
  start: number,
  end: number,
  compact: boolean,
  errors: ReadonlyMap<string, string>,
): number {
  let h = 0;
  for (let i = start; i < end; i++) {
    if (i > start) h += SETTINGS_SEC_GAP_PX;
    const row = rows[i]!;
    h += row.kind === 'logo'
      ? estimateLogoBlockSize(compact, errors, row.accent !== null)
      : estimateFieldBlockSize(row.field, compact, errors);
  }
  return Math.max(48, h);
}

function measureSection(
  sec: SettingsSectionView,
  modOnly: boolean,
  snap: SettingsSnapshot,
  compact: boolean,
  errors: ReadonlyMap<string, string>,
): { readonly rowCount: number; readonly estPx: number } {
  let rowCount = 0;
  let bodyH = 0;
  const addRow = (h: number): void => {
    if (rowCount > 0) bodyH += SETTINGS_SEC_GAP_PX;
    bodyH += h;
    rowCount++;
  };
  if (sec.enabledField && (!modOnly || sec.enabledField.modified)) {
    addRow(estimateFieldBlockSize(sec.enabledField, compact, errors));
  }
  let logoSeen = false;
  for (const field of sec.fields) {
    if (LOGO_SETTING_PATHS.has(field.path)) {
      if (logoSeen) continue;
      if (findSettingField(snap, LOGO_FG_PATH) && findSettingField(snap, LOGO_BG_PATH)) {
        logoSeen = true;
        const hasAccent = findSettingField(snap, LOGO_ACCENT_PATH) !== null;
        addRow(estimateLogoBlockSize(compact, errors, hasAccent));
        continue;
      }
    }
    addRow(estimateFieldBlockSize(field, compact, errors));
  }
  const head = sec.description ? (compact ? 74 : 56) : 38;
  return { rowCount, estPx: rowCount === 0 ? head : head + SETTINGS_SEC_GAP_PX + Math.max(48, bodyH) };
}

function sliceChunkRanges(total: number, firstSize: number): Array<readonly [number, number]> {
  const ranges: Array<readonly [number, number]> = [];
  let start = 0;
  while (start < total) {
    const step = start === 0 && firstSize > 0 ? firstSize : SETTINGS_LAZY_CHUNK_ROWS;
    let end = Math.min(total, start + step);
    if (end < total && total - end <= SETTINGS_LAZY_CHUNK_TAIL_MERGE && (start > 0 || firstSize <= 0)) {
      end = total;
    }
    ranges.push([start, end]);
    start = end;
  }
  return ranges;
}

const GROUP_KIND_LABELS: Readonly<Record<string, string>> = Object.freeze({
  capability: 'Capability',
  policy: 'Policy',
  adapter: 'Adapter',
  observer: 'Observer',
});

const THEME_OPTION_LABELS: Readonly<Record<string, string>> = Object.freeze({
  'terminal-one-dark': 'Terminal One Dark (Atom)',
  terminal: 'Terminal (Phosphor)',
  default: 'Default (Editorial)',
  'warm-paper': 'Warm Paper',
});

const THEME_PALETTE_SWATCHES: readonly {
  readonly hue: string;
  readonly oneDarkHue: string;
  readonly role: string;
}[] = Object.freeze([
  { hue: 'accent', oneDarkHue: 'Blue', role: 'navigation, focus & links' },
  { hue: 'info', oneDarkHue: 'Cyan', role: 'keys, review & metadata' },
  { hue: 'ok', oneDarkHue: 'Green', role: 'active, healthy & live' },
  { hue: 'warn', oneDarkHue: 'Yellow', role: 'caution & pending' },
  { hue: 'literal', oneDarkHue: 'Orange', role: 'inline code & values' },
  { hue: 'syntax', oneDarkHue: 'Purple', role: 'syntax, kbd & roles' },
  { hue: 'danger', oneDarkHue: 'Red', role: 'errors, blocks & 429s' },
]);

export function formatThemeOptionLabel(themeId: string): string {
  return THEME_OPTION_LABELS[themeId] ?? themeId;
}

/** Options for {@link buildSettingsSearchItems}. */
export interface BuildSettingsSearchItemsOptions {
  readonly query?: string;
  readonly modifiedOnly?: boolean;
  readonly section?: string;
  readonly includePairedDevices?: boolean;
  readonly devices?: readonly PairedDeviceSummary[];
  readonly onSelectField?: (field: SettingFieldView) => void;
  readonly onSelectDevices?: () => void;
  readonly onSelectDevice?: (device: PairedDeviceSummary) => void;
}

const trimSearchBadge = (raw: string): string | undefined => {
  const s = raw.replace(/\s+/g, ' ').trim();
  if (!s) return undefined;
  return s.length <= 24 ? s : `${s.slice(0, 23).trimEnd()}\u2026`;
};

function collectSettingValueMeta(field: SettingFieldView): { readonly badge?: string; readonly keywords: string[] } {
  if (field.control === 'secret') {
    const state = field.secretState?.configured ? 'Configured' : 'Unset';
    return { badge: state, keywords: ['secret', state.toLowerCase()] };
  }
  const keywords: string[] = [];
  const val = field.effectiveValue !== undefined ? field.effectiveValue : field.defaultValue;
  let badge: string | undefined;
  if (typeof val === 'boolean') {
    badge = val ? 'on' : 'off';
    keywords.push(badge, String(val), val ? 'enabled' : 'disabled');
  } else if (typeof val === 'number' && Number.isFinite(val)) {
    badge = String(val);
    keywords.push(badge);
  } else if (typeof val === 'string' && !containsRedactedPlaceholder(val)) {
    const clean = val.trim();
    if (clean) {
      badge = trimSearchBadge(clean);
      keywords.push(clean.slice(0, 200));
      if (field.path === 'ui.theme') {
        const lbl = formatThemeOptionLabel(clean);
        if (lbl !== clean) keywords.push(lbl);
      }
    }
  } else if (Array.isArray(val)) {
    const safe = val
      .filter((x): x is string | number | boolean =>
        (typeof x === 'string' || typeof x === 'number' || typeof x === 'boolean') && !containsRedactedPlaceholder(x))
      .map((x) => String(x).trim())
      .filter(Boolean);
    for (const s of safe.slice(0, 24)) keywords.push(s);
    if (val.length > 0) {
      const joined = safe.join(', ');
      badge = safe.length === val.length && joined.length > 0 && joined.length <= 24
        ? joined
        : `${val.length} ${val.length === 1 ? 'item' : 'items'}`;
    }
  } else if (val && typeof val === 'object') {
    const entries = Object.entries(val as Record<string, unknown>);
    for (const [k, v] of entries.slice(0, 24)) {
      if (k.trim()) keywords.push(k.trim());
      if ((typeof v === 'string' || typeof v === 'number' || typeof v === 'boolean') && !containsRedactedPlaceholder(v)) {
        const sv = String(v).trim();
        if (sv) keywords.push(sv.slice(0, 120));
      }
    }
    if (entries.length > 0) badge = `${entries.length} ${entries.length === 1 ? 'entry' : 'entries'}`;
  }
  if (field.defaultValue !== undefined && field.defaultValue !== null && !containsRedactedPlaceholder(field.defaultValue)) {
    const def = formatDefaultValue(field.defaultValue, field.control);
    if (def && def !== '""' && def !== '[]' && def !== '{}') keywords.push(def.slice(0, 120));
  }
  for (const opt of extractEnumOptions(field.schema)) {
    keywords.push(opt);
    if (field.path === 'ui.theme') {
      const lbl = formatThemeOptionLabel(opt);
      if (lbl !== opt) keywords.push(lbl);
    }
  }
  const itemsSchema = field.schema['items'];
  if (itemsSchema && typeof itemsSchema === 'object' && !Array.isArray(itemsSchema)) {
    for (const opt of extractEnumOptions(itemsSchema as Readonly<Record<string, unknown>>)) keywords.push(opt);
  }
  return { ...(badge ? { badge } : {}), keywords };
}

/** Builds page-scoped search entries for the active Settings view (never exposing secret or redacted values). */
export function buildSettingsSearchItems(
  snapshot: SettingsSnapshot | null,
  opts: BuildSettingsSearchItemsOptions = {},
): readonly PageSearchItem[] {
  const out: PageSearchItem[] = [];
  const modOnly = opts.modifiedOnly === true;
  if (snapshot) {
    const filtered = filterSettingsSections(snapshot.sections, opts.query ?? '', modOnly, opts.section ?? '');
    const seenPaths = new Set<string>();
    for (const cat of SETTINGS_CATEGORIES) {
      for (const sec of filtered) {
        if (sec.category !== cat.id) continue;
        const category = sec.title && sec.title !== cat.title ? `${cat.title} \u203a ${sec.title}` : cat.title;
        const pushField = (field: SettingFieldView): void => {
          if (seenPaths.has(field.path)) return;
          seenPaths.add(field.path);
          const meta = collectSettingValueMeta(field);
          const kws = new Set<string>([field.path, field.key, cat.title, sec.title, sec.id, field.owner.id, field.source]);
          if (sec.plugin) kws.add(sec.plugin);
          if (sec.description) kws.add(sec.description);
          if (field.owner.groupKind) kws.add(field.owner.groupKind);
          if (field.modified) kws.add('modified');
          if (field.locked) kws.add('locked');
          if (field.pendingRestart) kws.add('restart');
          if (field.advanced) kws.add('advanced');
          if (LOGO_SETTING_PATHS.has(field.path)) kws.add('Logo');
          for (const kw of meta.keywords) if (kw) kws.add(kw);
          const desc = field.description ? `${field.path} \u00b7 ${field.description}` : field.path;
          out.push({
            id: `setting:${field.path}`,
            label: field.title || field.key || field.path,
            description: desc,
            category,
            ...(meta.badge ? { badge: meta.badge } : {}),
            icon: field.control === 'secret' || field.locked ? 'lock' : 'settings',
            keywords: [...kws].filter(Boolean),
            tags: collectSettingSearchTags(sec, field),
            ...(opts.onSelectField ? { onSelect: () => opts.onSelectField!(field) } : {}),
          });
        };
        if (sec.enabledField && (!modOnly || sec.enabledField.modified)) pushField(sec.enabledField);
        for (const field of sec.fields) pushField(field);
      }
    }
  }
  if (opts.includePairedDevices) {
    const category = 'Access \u203a Paired Devices';
    const devices = opts.devices ?? [];
    out.push({
      id: `settings-section:${PAIRED_DEVICES_SECTION_ID}`,
      label: 'Paired Devices',
      description: 'Pair or revoke mobile companion device tokens',
      category,
      ...(devices.length > 0 ? { badge: String(devices.length) } : {}),
      icon: 'lock',
      keywords: PAIRED_DEVICES_SEARCH_TEXT.split(' '),
      ...(opts.onSelectDevices ? { onSelect: () => opts.onSelectDevices!() } : {}),
    });
    for (const d of devices) {
      const scope = primaryDeviceScope(d.scopes);
      const badge = d.revoked_at_ms !== null ? 'Revoked' : d.current ? 'This device' : scope;
      const desc = [d.platform, d.principal, scope, d.device_id].filter(Boolean).join(' \u00b7 ');
      out.push({
        id: `settings-device:${d.device_id}`,
        label: d.label || d.device_id,
        description: desc,
        category,
        badge,
        icon: 'lock',
        keywords: [d.device_id, d.principal, scope, ...(d.platform ? [d.platform] : []), badge],
        ...(opts.onSelectDevice ? { onSelect: () => opts.onSelectDevice!(d) } : {}),
      });
    }
  }
  return out;
}

export function mountWorkbenchSettings(root: HTMLElement, opts: WorkbenchSettingsOptions): MountedWorkbenchSettings {
  defineInput();
  defineButton();
  defineBadge();
  defineSwitch();
  defineCallout();
  defineConfirmGate();
  defineStateCard();

  const doc = root.ownerDocument;
  const readCompactViewport = (): boolean => {
    const view = doc.defaultView;
    const w = typeof view?.innerWidth === 'number' && view.innerWidth > 0
      ? view.innerWidth
      : (doc.documentElement?.clientWidth || 1440);
    return w < SETTINGS_COMPACT_BREAKPOINT_PX;
  };
  // Sample viewport width before mutating DOM so first render avoids a forced layout flush.
  let cachedCompact: boolean | null = readCompactViewport();
  const isCompactViewport = (): boolean => cachedCompact ?? readCompactViewport();
  const page = doc.createElement('div');
  page.className = 'imp-wb-settings';
  page.dataset['widget'] = 'workbench.settings';
  attachKeyboardScrollAnchor(page, { signal: opts.signal });

  const head = doc.createElement('div');
  head.className = 'imp-wb-settings-head';
  const headInner = doc.createElement('div');
  headInner.className = 'imp-wb-settings-head-inner';

  const bar = doc.createElement('div');
  bar.className = 'imp-wb-settings-bar';

  const filterInput = doc.createElement('imp-input') as ImpInput;
  filterInput.className = 'imp-wb-settings-filter';
  filterInput.type = 'search';
  filterInput.clearable = true;
  filterInput.placeholder = 'Filter settings\u2026';
  filterInput.setAttribute('aria-label', 'Filter settings');
  filterInput.value = opts.query.peek();

  const modBtn = doc.createElement('imp-button') as ImpButton;
  modBtn.size = 'sm';
  modBtn.variant = opts.modifiedOnly.peek() ? 'secondary' : 'outline';
  modBtn.dataset['action'] = 'toggle-modified';
  modBtn.setAttribute('aria-pressed', opts.modifiedOnly.peek() ? 'true' : 'false');
  const modBtnLabel = doc.createTextNode('Modified (0)');
  modBtn.append(modBtnLabel);

  const inShell = Boolean(root.closest('[data-widget="workbench.shell"]'));
  page.dataset['inShell'] = inShell ? 'true' : 'false';
  let tomlTriggerEl: HTMLButtonElement | null = null;
  const searchVersion = signal(0);

  const tomlBtn = doc.createElement('imp-button') as ImpButton;
  tomlBtn.size = 'sm';
  tomlBtn.variant = 'ghost';
  tomlBtn.dataset['action'] = 'view-toml';
  tomlBtn.textContent = 'View TOML';

  if (inShell) {
    bar.append(filterInput, modBtn);
  } else {
    bar.append(filterInput, modBtn, tomlBtn);
  }

  const fileRow = doc.createElement('div');
  fileRow.className = 'imp-wb-settings-file';
  const filePathEl = doc.createElement('span');
  filePathEl.className = 'imp-wb-settings-path';
  filePathEl.dataset['part'] = 'file-caption';
  const fileOverridesEl = doc.createElement('span');
  fileOverridesEl.className = 'imp-wb-settings-overrides';
  fileOverridesEl.dataset['part'] = 'override-caption';
  fileOverridesEl.hidden = true;
  fileRow.append(filePathEl, fileOverridesEl);

  headInner.append(bar, fileRow);
  head.append(headInner);

  const body = doc.createElement('div');
  body.className = 'imp-wb-settings-body';

  const emptyWorkspaceNotice = doc.createElement('div');
  emptyWorkspaceNotice.className = 'imp-wb-settings-empty-workspace';
  emptyWorkspaceNotice.dataset['part'] = 'empty-workspace-notice';
  emptyWorkspaceNotice.setAttribute('role', 'status');
  emptyWorkspaceNotice.hidden = true;
  const emptyWorkspaceText = doc.createElement('span');
  emptyWorkspaceText.textContent = 'No workspace pages are enabled.';
  const emptyWorkspaceLink = doc.createElement('button');
  emptyWorkspaceLink.type = 'button';
  emptyWorkspaceLink.className = 'imp-wb-settings-empty-workspace-link';
  emptyWorkspaceLink.dataset['action'] = 'open-plugins-section';
  emptyWorkspaceLink.textContent = 'Manage plugins';
  emptyWorkspaceLink.addEventListener('click', () => {
    opts.setQuery('');
    opts.setModifiedOnly(false);
    opts.setSection?.('plugins');
  }, { signal: opts.signal });
  emptyWorkspaceNotice.append(emptyWorkspaceText, emptyWorkspaceLink);

  const conflictBanner = doc.createElement('imp-callout') as ImpCallout;
  conflictBanner.tone = 'warning';
  conflictBanner.title = 'Configuration changed on disk';
  conflictBanner.dataset['part'] = 'conflict-banner';
  conflictBanner.hidden = true;
  const conflictSlot = doc.createElement('div');
  conflictBanner.append(conflictSlot);

  const restartBanner = doc.createElement('imp-callout') as ImpCallout;
  restartBanner.tone = 'warning';
  restartBanner.title = 'Restart required';
  restartBanner.dataset['part'] = 'restart-banner';
  restartBanner.hidden = true;
  const restartSlot = doc.createElement('div');
  restartBanner.append(restartSlot);

  const devicesSection = doc.createElement('section');
  devicesSection.className = 'imp-wb-settings-cat imp-wb-devices';
  devicesSection.dataset['part'] = 'paired-devices';
  devicesSection.dataset['sectionId'] = PAIRED_DEVICES_SECTION_ID;
  devicesSection.hidden = true;

  const devicesCatTitle = doc.createElement('h2');
  devicesCatTitle.className = 'imp-wb-settings-cat-title';
  devicesCatTitle.textContent = 'Access';

  const devicesSec = doc.createElement('div');
  devicesSec.className = 'imp-wb-settings-sec';

  const devicesHead = doc.createElement('div');
  devicesHead.className = 'imp-wb-settings-sec-head imp-wb-devices-head';
  const devicesHeadText = doc.createElement('div');
  devicesHeadText.className = 'imp-wb-devices-head-text';
  const devicesTitle = doc.createElement('h3');
  devicesTitle.className = 'imp-wb-settings-sec-title';
  devicesTitle.textContent = 'Paired Devices';
  const devicesDesc = doc.createElement('p');
  devicesDesc.className = 'imp-wb-settings-sec-desc';
  devicesDesc.textContent = 'Manage companion devices paired with revocable per-device tokens.';
  devicesHeadText.append(devicesTitle, devicesDesc);

  const devicesActions = doc.createElement('div');
  devicesActions.className = 'imp-wb-devices-actions';
  const refreshDevicesBtn = doc.createElement('imp-button') as ImpButton;
  refreshDevicesBtn.size = 'sm';
  refreshDevicesBtn.variant = 'ghost';
  refreshDevicesBtn.dataset['action'] = 'refresh-devices';
  refreshDevicesBtn.append(doc.createTextNode('Refresh'));
  const pairDeviceBtn = doc.createElement('imp-button') as ImpButton;
  pairDeviceBtn.size = 'sm';
  pairDeviceBtn.variant = 'primary';
  pairDeviceBtn.dataset['action'] = 'pair-device';
  pairDeviceBtn.hidden = true;
  pairDeviceBtn.append(doc.createTextNode('Pair device'));
  devicesActions.append(refreshDevicesBtn, pairDeviceBtn);
  devicesHead.append(devicesHeadText, devicesActions);

  const devicesNotice = doc.createElement('imp-callout') as ImpCallout;
  devicesNotice.tone = 'info';
  devicesNotice.dataset['part'] = 'devices-notice';
  devicesNotice.hidden = true;
  const devicesNoticeText = doc.createElement('span');
  devicesNotice.append(devicesNoticeText);

  const devicesLoading = doc.createElement('p');
  devicesLoading.className = 'imp-wb-devices-loading';
  devicesLoading.dataset['part'] = 'devices-loading';
  devicesLoading.setAttribute('role', 'status');
  devicesLoading.textContent = 'Loading paired devices\u2026';
  devicesLoading.hidden = true;

  const devicesStateCard = doc.createElement('imp-state-card') as ImpStateCard;
  devicesStateCard.dataset['part'] = 'devices-state';
  devicesStateCard.hidden = true;
  const devicesStateActions = doc.createElement('div');
  devicesStateActions.className = 'imp-wb-devices-state-actions';
  const devicesRetryBtn = doc.createElement('imp-button') as ImpButton;
  devicesRetryBtn.size = 'sm';
  devicesRetryBtn.variant = 'secondary';
  devicesRetryBtn.dataset['action'] = 'retry-devices';
  devicesRetryBtn.hidden = true;
  devicesRetryBtn.append(doc.createTextNode('Retry'));
  const devicesEmptyPairBtn = doc.createElement('imp-button') as ImpButton;
  devicesEmptyPairBtn.size = 'sm';
  devicesEmptyPairBtn.variant = 'primary';
  devicesEmptyPairBtn.dataset['action'] = 'pair-device-empty';
  devicesEmptyPairBtn.hidden = true;
  devicesEmptyPairBtn.append(doc.createTextNode('Pair device'));
  devicesStateActions.append(devicesRetryBtn, devicesEmptyPairBtn);
  devicesStateCard.append(devicesStateActions);

  const devicesList = doc.createElement('div');
  devicesList.className = 'imp-wb-devices-list';
  devicesList.dataset['part'] = 'devices-list';
  devicesList.hidden = true;

  devicesSec.append(devicesHead, devicesNotice, devicesLoading, devicesStateCard, devicesList);
  let devicesDomAttached = false;
  const ensureDevicesDom = (): void => {
    if (devicesDomAttached) return;
    devicesDomAttached = true;
    devicesSection.append(devicesCatTitle, devicesSec);
    ensureConfirmGate();
  };

  const loadingEl = doc.createElement('div');
  loadingEl.className = 'imp-wb-settings-loading';
  loadingEl.dataset['part'] = 'loading';
  loadingEl.setAttribute('aria-hidden', 'true');
  loadingEl.hidden = true;
  let loadingSkeletonsReady = false;
  const ensureLoadingSkeletons = (): void => {
    if (loadingSkeletonsReady) return;
    loadingSkeletonsReady = true;
    defineSkeleton();
    for (let i = 0; i < 4; i++) {
      const sk = doc.createElement('imp-skeleton');
      sk.setAttribute('variant', 'rect');
      loadingEl.append(sk);
    }
  };

  const content = doc.createElement('div');
  content.className = 'imp-wb-settings-cat';
  content.dataset['part'] = 'sections';
  let loadingSince: number | null = null;
  let renderedSnap = false;

  const confirmGate = doc.createElement('imp-confirm-gate') as ImpConfirmGate;
  confirmGate.id = 'workbench-settings-confirm';
  confirmGate.reversibility = 'one-way';
  confirmGate.tone = 'warn';
  let confirmGateAttached = false;
  const ensureConfirmGate = (): void => {
    if (confirmGateAttached) return;
    confirmGateAttached = true;
    page.append(confirmGate);
  };
  let restartBannerAttached = false;
  const ensureRestartBanner = (): void => {
    if (restartBannerAttached) return;
    restartBannerAttached = true;
    body.insertBefore(restartBanner, devicesSection);
  };

  const isOfflineNow = (): boolean => {
    if (opts.offline?.peek() === true) return true;
    const sp = opts.syncPhase?.peek();
    if (sp === 'offline' || sp === 'reconnecting') return true;
    if (sp === 'live' || opts.offline !== undefined) return false;
    return doc.defaultView?.navigator?.onLine === false;
  };

  let offlineShellSection: HTMLElement | null = null;
  let renderOfflineShell: () => void = () => {};
  let refreshOfflineStorage: () => Promise<void> = async () => {};
  let stopOfflineShell: (() => void) | null = null;
  let stopOfflineStorage: (() => void) | null = null;
  let offlineInitRaf = 0;
  let offlineInitTimer: ReturnType<typeof setTimeout> | null = null;
  const cancelOfflineInit = (): void => {
    const view = doc.defaultView;
    if (offlineInitRaf && typeof view?.cancelAnimationFrame === 'function') {
      view.cancelAnimationFrame(offlineInitRaf);
    }
    offlineInitRaf = 0;
    if (offlineInitTimer !== null) {
      clearTimeout(offlineInitTimer);
      offlineInitTimer = null;
    }
  };
  if (opts.offlineShell || opts.offlineStorage) {
    const shellOpts = opts.offlineShell;
    const storageOpts = opts.offlineStorage;
    const secWrap = doc.createElement('section');
    secWrap.className = 'imp-wb-settings-cat';
    secWrap.dataset['part'] = 'offline-shell';
    secWrap.dataset['sectionId'] = OFFLINE_SHELL_SECTION_ID;
    const catTitle = doc.createElement('h2');
    catTitle.className = 'imp-wb-settings-cat-title';
    catTitle.textContent = 'Offline & Storage';
    const sec = doc.createElement('div');
    sec.className = 'imp-wb-settings-sec';
    const secHead = doc.createElement('div');
    secHead.className = 'imp-wb-settings-sec-head imp-wb-devices-head';
    const headText = doc.createElement('div');
    headText.className = 'imp-wb-devices-head-text';
    const title = doc.createElement('h3');
    title.className = 'imp-wb-settings-sec-title';
    title.textContent = storageOpts ? 'Offline cache & app shell' : 'Offline app shell';
    const desc = doc.createElement('p');
    desc.className = 'imp-wb-settings-sec-desc';
    desc.dataset['part'] = 'offline-shell-status';
    headText.append(title, desc);
    const actions = doc.createElement('div');
    actions.className = 'imp-wb-devices-actions';
    const clearShellFn = shellOpts?.clearShellCache ?? storageOpts?.clearAppShell;
    const clearBtn = clearShellFn ? (doc.createElement('imp-button') as ImpButton) : null;
    if (clearBtn) {
      clearBtn.size = 'sm';
      clearBtn.variant = 'secondary';
      clearBtn.dataset['action'] = 'clear-shell-cache';
      clearBtn.append(doc.createTextNode('Clear app shell & reload'));
      actions.append(clearBtn);
    }
    secHead.append(headText, actions);
    const notice = doc.createElement('imp-callout') as ImpCallout;
    notice.tone = 'warning';
    notice.dataset['part'] = 'offline-shell-notice';
    notice.hidden = true;
    const noticeText = doc.createElement('span');
    notice.append(noticeText);
    sec.append(secHead, notice);

    let storageSnap: WorkbenchOfflineStorageSnapshot | null = null;
    let storageBusy = false;
    let storageStatusMsg = '';
    let storageStatusTone: ImpCallout['tone'] = 'warning';
    let storageLoadGen = 0;
    let quotaEl: HTMLSpanElement | null = null;
    let syncedEl: HTMLSpanElement | null = null;
    let persistBadge: ImpBadge | null = null;
    let degradedEl: HTMLParagraphElement | null = null;
    let persistBtn: ImpButton | null = null;
    let clearCacheBtn: ImpButton | null = null;
    let discardBtn: ImpButton | null = null;
    let signOutBtn: ImpButton | null = null;
    const statCells = new Map<string, HTMLElement>();

    if (storageOpts) {
      const meta = doc.createElement('div');
      meta.className = 'imp-wb-storage-meta';
      meta.dataset['part'] = 'offline-storage-meta';
      quotaEl = doc.createElement('span');
      quotaEl.dataset['part'] = 'offline-storage-quota';
      quotaEl.textContent = 'Storage: Loading\u2026';
      persistBadge = doc.createElement('imp-badge') as ImpBadge;
      persistBadge.size = 'sm';
      persistBadge.variant = 'soft';
      persistBadge.tone = 'neutral';
      persistBadge.dataset['part'] = 'offline-storage-persisted';
      persistBadge.textContent = 'Unavailable';
      syncedEl = doc.createElement('span');
      syncedEl.dataset['part'] = 'offline-storage-synced';
      syncedEl.textContent = 'Last synced: Never';
      meta.append(quotaEl, persistBadge, syncedEl);

      degradedEl = doc.createElement('p');
      degradedEl.className = 'imp-wb-settings-sec-desc';
      degradedEl.dataset['part'] = 'offline-storage-degraded';
      degradedEl.textContent = 'Offline persistence is unavailable across reloads.';
      degradedEl.hidden = true;

      const grid = doc.createElement('dl');
      grid.className = 'imp-wb-storage-grid';
      grid.dataset['part'] = 'offline-storage-breakdown';
      const rows: ReadonlyArray<readonly [string, string]> = [
        ['records', 'Records'],
        ['pages', 'Pages'],
        ['cachedBlobs', 'Cached blobs'],
        ['stagedBlobs', 'Staged blobs'],
        ['outbox', 'Outbox'],
        ['drafts', 'Drafts'],
      ];
      for (const [key, label] of rows) {
        const cell = doc.createElement('div');
        cell.className = 'imp-wb-storage-cell';
        const dt = doc.createElement('dt');
        dt.textContent = label;
        const dd = doc.createElement('dd');
        dd.dataset['stat'] = key;
        dd.textContent = '0 \u00b7 0 B';
        cell.append(dt, dd);
        grid.append(cell);
        statCells.set(key, dd);
      }

      const sActions = doc.createElement('div');
      sActions.className = 'imp-wb-storage-actions';
      clearCacheBtn = doc.createElement('imp-button') as ImpButton;
      clearCacheBtn.size = 'sm';
      clearCacheBtn.variant = 'secondary';
      clearCacheBtn.dataset['action'] = 'clear-offline-cache';
      clearCacheBtn.append(doc.createTextNode('Clear offline cache'));
      sActions.append(clearCacheBtn);

      if (storageOpts.requestPersist) {
        persistBtn = doc.createElement('imp-button') as ImpButton;
        persistBtn.size = 'sm';
        persistBtn.variant = 'ghost';
        persistBtn.dataset['action'] = 'request-persist';
        persistBtn.hidden = true;
        persistBtn.append(doc.createTextNode('Keep offline data'));
        sActions.append(persistBtn);
      }

      discardBtn = doc.createElement('imp-button') as ImpButton;
      discardBtn.size = 'sm';
      discardBtn.variant = 'outline';
      discardBtn.tone = 'danger';
      discardBtn.dataset['action'] = 'discard-queue-drafts';
      discardBtn.hidden = true;
      discardBtn.append(doc.createTextNode('Discard queued writes & drafts'));
      sActions.append(discardBtn);

      if (storageOpts.signOut) {
        signOutBtn = doc.createElement('imp-button') as ImpButton;
        signOutBtn.size = 'sm';
        signOutBtn.variant = 'danger';
        signOutBtn.dataset['action'] = 'sign-out';
        signOutBtn.hidden = true;
        signOutBtn.append(doc.createTextNode('Sign out'));
        sActions.append(signOutBtn);
      }

      sec.append(meta, degradedEl, grid, sActions);
    }

    secWrap.append(catTitle, sec);
    offlineShellSection = secWrap;

    let clearing = false;
    let clearError = '';
    const fmtStat = (s: { readonly count: number; readonly bytes: number }): string =>
      `${s.count} \u00b7 ${formatBytes(s.bytes, { base: 'iec' })}`;
    renderOfflineShell = () => {
      if (opts.signal.aborted) return;
      const off = isOfflineNow();
      const forceShow = off && opts.snapshot.peek() === null;
      secWrap.hidden = !forceShow && !matchesOfflineShellFilter(
        opts.query.peek(),
        opts.modifiedOnly.peek(),
        opts.section.peek(),
      );
      const nextText = shellOpts
        ? formatOfflineShellStatus(shellOpts.state.peek(), off)
        : storageOpts?.swState
          ? formatSwShellStatus(storageOpts.swState.peek(), off)
          : 'Cached data stays on this device for offline reading. Drafts and queued writes are protected from cache eviction.';
      if (desc.textContent !== nextText) desc.textContent = nextText;
      if (clearBtn) {
        clearBtn.disabled = off || clearing;
        clearBtn.title = off ? UNAVAILABLE_OFFLINE : '';
        if (clearing) clearBtn.setAttribute('aria-busy', 'true');
        else clearBtn.removeAttribute('aria-busy');
      }
      const msg = clearError || storageStatusMsg;
      notice.tone = clearError ? 'warning' : storageStatusTone;
      notice.hidden = !msg;
      if (msg && noticeText.textContent !== msg) noticeText.textContent = msg;

      if (storageOpts) {
        if (storageSnap) {
          const { usageBytes, quotaBytes, persisted, stats, lastSyncedAt, storageDegraded } = storageSnap;
          const qText = usageBytes !== null && quotaBytes !== null
            ? `Storage: ${formatBytes(usageBytes, { base: 'iec' })} of ${formatBytes(quotaBytes, { base: 'iec' })}`
            : usageBytes !== null
              ? `Storage: ${formatBytes(usageBytes, { base: 'iec' })} used`
              : 'Storage: Unavailable';
          if (quotaEl && quotaEl.textContent !== qText) quotaEl.textContent = qText;
          if (persistBadge) {
            persistBadge.tone = persisted === true ? 'ok' : 'neutral';
            persistBadge.textContent = persisted === true ? 'Persistent' : persisted === false ? 'Best-effort' : 'Unavailable';
          }
          if (persistBtn) {
            persistBtn.hidden = persisted !== false;
            persistBtn.disabled = storageBusy;
          }
          if (syncedEl) {
            const rel = lastSyncedAt !== null
              ? formatRelativeTime(lastSyncedAt, { now: (storageOpts.now ?? Date.now)(), style: 'short' })
              : '';
            syncedEl.textContent = rel && rel !== MISSING_VALUE ? `Last synced: ${rel}` : 'Last synced: Never';
          }
          if (degradedEl) degradedEl.hidden = !storageDegraded;
          const pairs: ReadonlyArray<readonly [string, { readonly count: number; readonly bytes: number }]> = [
            ['records', stats.records],
            ['pages', stats.pages],
            ['cachedBlobs', stats.cachedBlobs],
            ['stagedBlobs', stats.stagedBlobs],
            ['outbox', stats.outbox],
            ['drafts', stats.drafts],
          ];
          for (const [k, v] of pairs) {
            const dd = statCells.get(k);
            const t = fmtStat(v);
            if (dd && dd.textContent !== t) dd.textContent = t;
          }
          const hasUnsent = stats.outbox.count > 0 || stats.stagedBlobs.count > 0 || stats.drafts.count > 0;
          if (discardBtn) {
            discardBtn.hidden = !hasUnsent;
            discardBtn.disabled = storageBusy;
          }
        }
        if (clearCacheBtn) clearCacheBtn.disabled = storageBusy;
        if (signOutBtn) {
          signOutBtn.hidden = storageOpts.authRequired?.peek() !== true;
          signOutBtn.disabled = storageBusy;
        }
      }
    };

    if (clearBtn && clearShellFn) {
      clearBtn.addEventListener('click', (ev) => {
        ev.preventDefault();
        if (clearing || opts.signal.aborted || isOfflineNow()) return;
        clearing = true;
        clearError = '';
        renderOfflineShell();
        // Invoke directly inside the click handler so transient user activation stays intact.
        let pending: Promise<void>;
        try {
          pending = Promise.resolve(clearShellFn());
        } catch (err) {
          pending = Promise.reject(err);
        }
        void pending.then(
          () => {
            clearing = false;
            renderOfflineShell();
          },
          (err: unknown) => {
            clearing = false;
            clearError = err instanceof Error && err.message ? err.message : 'Could not clear app shell cache.';
            renderOfflineShell();
          },
        );
      }, { signal: opts.signal });
    }

    if (storageOpts) {
      refreshOfflineStorage = async (): Promise<void> => {
        cancelOfflineInit();
        const g = ++storageLoadGen;
        try {
          const next = await storageOpts.loadSnapshot();
          if (opts.signal.aborted || g !== storageLoadGen) return;
          storageSnap = next;
          renderOfflineShell();
        } catch {
          if (!opts.signal.aborted && g === storageLoadGen && !storageSnap && quotaEl) {
            quotaEl.textContent = 'Storage: Unavailable';
          }
        }
      };

      const runStorageAction = async (fn: () => Promise<string | void>): Promise<void> => {
        if (storageBusy || opts.signal.aborted) return;
        storageBusy = true;
        storageStatusMsg = '';
        clearError = '';
        renderOfflineShell();
        try {
          const msg = await fn();
          if (msg) {
            storageStatusTone = 'info';
            storageStatusMsg = msg;
          }
          if (!opts.signal.aborted) await refreshOfflineStorage();
        } catch (err) {
          storageStatusTone = 'warning';
          storageStatusMsg = err instanceof Error && err.message ? err.message : 'Storage action failed.';
        } finally {
          storageBusy = false;
          if (!opts.signal.aborted) renderOfflineShell();
        }
      };

      clearCacheBtn?.addEventListener('click', () => {
        void runStorageAction(async () => {
          await storageOpts.clearOfflineCache();
          return 'Offline cache cleared. Drafts and queued writes were kept.';
        });
      }, { signal: opts.signal });

      persistBtn?.addEventListener('click', () => {
        if (!storageOpts.requestPersist) return;
        void runStorageAction(async () => {
          const granted = await storageOpts.requestPersist!();
          return granted ? 'Persistent storage enabled.' : 'Browser kept storage as best-effort.';
        });
      }, { signal: opts.signal });

      discardBtn?.addEventListener('click', () => {
        if (storageBusy || opts.signal.aborted) return;
        void (async () => {
          await refreshOfflineStorage();
          if (opts.signal.aborted || !storageSnap) return;
          const ops = storageSnap.stats.outbox.count;
          const blobs = storageSnap.stats.stagedBlobs.count;
          const drafts = storageSnap.stats.drafts.count;
          if (ops + blobs + drafts === 0) return;
          const ok = await askOneWayConfirm(
            'Discard queued writes & drafts?',
            `Permanently deletes ${ops} unsent op${ops === 1 ? '' : 's'}, ${blobs} staged blob${blobs === 1 ? '' : 's'}, and ${drafts} draft${drafts === 1 ? '' : 's'} from this device. This cannot be undone.`,
            'Discard all',
            'danger',
          );
          if (!ok || opts.signal.aborted) return;
          await runStorageAction(async () => {
            await storageOpts.discardQueueAndDrafts();
            return 'Queued writes and drafts discarded.';
          });
        })();
      }, { signal: opts.signal });

      signOutBtn?.addEventListener('click', () => {
        if (storageBusy || opts.signal.aborted || !storageOpts.signOut) return;
        void (async () => {
          await refreshOfflineStorage();
          if (opts.signal.aborted) return;
          const unsent = storageSnap?.visibleOutboxCount ?? 0;
          const drafts = storageSnap?.stats.drafts.count ?? 0;
          if (unsent > 0 || drafts > 0) {
            const ok = await askOneWayConfirm(
              'Sign out and delete unsent work?',
              `Signing out wipes cached data for this instance, including ${unsent} unsent write${unsent === 1 ? '' : 's'} and ${drafts} draft${drafts === 1 ? '' : 's'}. This cannot be undone.`,
              'Sign out',
              'danger',
            );
            if (!ok || opts.signal.aborted) return;
          }
          await runStorageAction(async () => {
            await storageOpts.signOut!();
          });
        })();
      }, { signal: opts.signal });

      let offlineStorageBooted = false;
      stopOfflineStorage = effect(() => {
        void storageOpts.swState?.value;
        void storageOpts.authRequired?.value;
        void storageOpts.outboxVersion?.value;
        untrack(() => {
          if (offlineStorageBooted) {
            renderOfflineShell();
            void refreshOfflineStorage();
            return;
          }
          offlineStorageBooted = true;
          const deferInitial =
            opts.snapshot.peek() !== null &&
            opts.query.peek().trim().length === 0 &&
            opts.section.peek().trim().length === 0;
          if (!deferInitial) {
            void refreshOfflineStorage();
            return;
          }
          const runAfterPaint = (): void => {
            offlineInitRaf = 0;
            if (opts.signal.aborted) return;
            offlineInitTimer = setTimeout(() => {
              offlineInitTimer = null;
              if (!opts.signal.aborted) void refreshOfflineStorage();
            }, 0);
          };
          if (opts.signal.aborted) return;
          const view = doc.defaultView;
          if (view && typeof view.requestAnimationFrame === 'function') {
            offlineInitRaf = view.requestAnimationFrame(runAfterPaint);
          } else {
            runAfterPaint();
          }
        });
      });
    }

    if (shellOpts) {
      let offlineShellBooted = false;
      stopOfflineShell = effect(() => {
        void shellOpts.state.value;
        if (!offlineShellBooted) {
          offlineShellBooted = true;
          return;
        }
        untrack(renderOfflineShell);
      });
    }
  }

  const providersSection = doc.createElement('section');
  providersSection.hidden = true;
  providersSection.dataset['part'] = 'provider-onboarding';
  providersSection.dataset['sectionId'] = 'providers';
  let providersCtrl: MountedProviderOnboarding | null = null;
  let providersLoading: Promise<MountedProviderOnboarding | null> | null = null;
  let inSettingsRender = false;

  if (offlineShellSection) {
    body.append(emptyWorkspaceNotice, conflictBanner, devicesSection, providersSection, loadingEl, content, offlineShellSection);
  } else {
    body.append(emptyWorkspaceNotice, conflictBanner, devicesSection, providersSection, loadingEl, content);
  }
  page.append(head, body);
  // Keep page display:none across synchronous initial connect + first render so
  // custom-element connectedCallbacks (e.g. ImpSelect reading scrollTop) skip forced layout.
  page.hidden = true;
  withHydrating(() => {
    root.replaceChildren(page);
  });

  if (opts.drivables) {
    opts.drivables.attachDrivable(page, {
      kind: 'settings',
      key: 'workbench.settings',
      label: 'Settings',
      state: () => {
        const s = opts.snapshot.peek();
        return {
          loaded: s !== null,
          writable: s?.file.writable ?? false,
          overrideCount: s?.file.overrideCount ?? 0,
          pendingRestartCount: s?.pendingRestartKeys.length ?? 0,
          sectionCount: s?.sections.length ?? 0,
          modifiedOnly: opts.modifiedOnly.peek(),
          query: opts.query.peek(),
        };
      },
    }, { signal: opts.signal });
  }

  let loadError: string | null = null;
  let fieldErrors = new Map<string, string>();
  // In-memory-only uncommitted drafts for non-secret inputs (never persisted, never used for secrets).
  const fieldDrafts = new Map<string, { readonly base: string; readonly value: string }>();
  const invalidatedPaths = new Set<string>();
  const readDraft = (key: string, base: string): string | null => {
    const d = fieldDrafts.get(key);
    if (!d) return null;
    if (d.base !== base) {
      fieldDrafts.delete(key);
      return null;
    }
    return d.value;
  };
  const writeDraft = (key: string, base: string, value: string): void => {
    if (value === base) fieldDrafts.delete(key);
    else fieldDrafts.set(key, { base, value });
  };
  const clearFieldDrafts = (path: string): void => {
    fieldDrafts.delete(path);
    fieldDrafts.delete(`${path}\0add`);
    fieldDrafts.delete(`${path}\0mapKey`);
    fieldDrafts.delete(`${path}\0mapVal`);
  };
  const clearAllDrafts = (): void => {
    for (const key of fieldDrafts.keys()) {
      const nul = key.indexOf('\0');
      invalidatedPaths.add(nul >= 0 ? key.slice(0, nul) : key);
    }
    fieldDrafts.clear();
  };
  const invalidateCommitPaths = (ops: readonly SettingsPatchOp[], ownerPath?: string): void => {
    if (ownerPath) invalidatedPaths.add(ownerPath);
    for (const op of ops) invalidatedPaths.add(op.path);
  };
  let conflictState: {
    readonly message: string;
    readonly freshSnapshot?: SettingsSnapshot;
    readonly pendingOps: readonly SettingsPatchOp[];
  } | null = null;
  let rawDialog: ImpDialog | null = null;
  let rawCode: ImpCodeBlock | null = null;
  let rawPathLabel: HTMLElement | null = null;

  const askOneWayConfirm = (
    title: string,
    description: string,
    confirmLabel: string,
    tone: ConfirmGateTone = 'warn',
  ): Promise<boolean> =>
    new Promise((resolve) => {
      if (opts.signal.aborted) {
        resolve(false);
        return;
      }
      let settled = false;
      const finish = (ok: boolean): void => {
        if (settled) return;
        settled = true;
        opts.signal.removeEventListener('abort', onAbort);
        resolve(ok);
      };
      const onAbort = (): void => { finish(false); };
      const onClose = (ev: Event): void => {
        const detail = (ev as CustomEvent<{ confirmed?: boolean }>).detail;
        finish(Boolean(detail?.confirmed));
      };
      ensureConfirmGate();
      confirmGate.tone = tone;
      confirmGate.title = title;
      confirmGate.description = description;
      confirmGate.confirmLabel = confirmLabel;
      confirmGate.cancelLabel = 'Cancel';
      confirmGate.onConfirm = null;
      confirmGate.onCancel = null;
      confirmGate.addEventListener('imp-close', onClose, { once: true, signal: opts.signal });
      opts.signal.addEventListener('abort', onAbort, { once: true });
      confirmGate.open = true;
    });

  const needsOneWayConfirm = (field: SettingFieldView): boolean =>
    field.door === 'one-way' || field.owner.groupKind === 'policy';

  interface UndoInfo {
    readonly path: string;
    readonly restoreOps: readonly SettingsPatchOp[];
    readonly label: string;
  }

  interface QueuedCommit {
    ops: readonly SettingsPatchOp[];
    undoInfo?: UndoInfo;
    errorOwnerPath?: string;
    appearanceTokens: Map<AppearanceSettingPath, number>;
    fieldTokens: Map<string, number>;
    workingToast: ImpToast | null;
    readonly resolvers: Array<(ok: boolean) => void>;
  }

  const workingToasts = createWorkingToasts(doc, opts.signal);
  const warnOfflineSetting = (oneWay = false): void => {
    workingToasts.emit({
      title: UNAVAILABLE_OFFLINE,
      description: oneWay ? 'Reconnect to update settings (E_OFFLINE_ONE_WAY).' : 'Reconnect to update settings.',
      tone: 'warn',
      durationMs: 3000,
    });
  };
  const ownedAppearanceTokens = new Map<AppearanceSettingPath, number>();
  const pendingAppearanceValues = new Map<AppearanceSettingPath, unknown>();
  const pendingFieldOps = new Map<string, { readonly token: number; readonly op: SettingsPatchOp }>();
  let fieldTokenSeq = 0;
  const commitQueue: QueuedCommit[] = [];
  let commitDraining = false;
  let queuedBaseSnapshot: SettingsSnapshot | null = null;
  let deferredRender = false;
  let lastLocalSnap: SettingsSnapshot | null = null;
  let lastRenderQuery = '';
  let lastRenderModOnly = false;
  let lastRenderSection = '';

  const clearFieldTokens = (tokens: ReadonlyMap<string, number>): void => {
    for (const [path, tok] of tokens) {
      if (pendingFieldOps.get(path)?.token === tok) pendingFieldOps.delete(path);
    }
  };

  const applyOptimisticFields = (
    ops: readonly SettingsPatchOp[],
    baseSnap: SettingsSnapshot,
  ): Map<string, number> => {
    const tokens = new Map<string, number>();
    for (const op of ops) {
      if (isAppearanceSettingPath(op.path)) continue;
      const field = findSettingField(baseSnap, op.path);
      if (!field || field.locked || field.control === 'secret' || needsOneWayConfirm(field)) continue;
      const tok = ++fieldTokenSeq;
      pendingFieldOps.set(op.path, { token: tok, op });
      tokens.set(op.path, tok);
    }
    return tokens;
  };

  const projectSettingField = (f: SettingFieldView): SettingFieldView => {
    const entry = pendingFieldOps.get(f.path);
    if (!entry) return f;
    if (entry.op.op === 'set') {
      return { ...f, effectiveValue: entry.op.value, userValue: entry.op.value, modified: true, source: 'user' };
    }
    const { userValue: _u, ...rest } = f;
    return { ...rest, effectiveValue: f.defaultValue, modified: false, source: 'default' };
  };

  const projectSettingsSnapshot = (raw: SettingsSnapshot | null): SettingsSnapshot | null => {
    if (!raw || pendingFieldOps.size === 0) return raw;
    let changed = false;
    const sections = raw.sections.map((sec) => {
      const nextEn = sec.enabledField ? projectSettingField(sec.enabledField) : undefined;
      let secChanged = nextEn !== sec.enabledField;
      const nextFields = sec.fields.map((f) => {
        const nf = projectSettingField(f);
        if (nf !== f) secChanged = true;
        return nf;
      });
      if (!secChanged) return sec;
      changed = true;
      return { ...sec, ...(nextEn ? { enabledField: nextEn } : {}), fields: nextFields };
    });
    return changed ? { ...raw, sections } : raw;
  };

  const rollbackAppearanceTokens = (
    tokens: ReadonlyMap<AppearanceSettingPath, number>,
    authoritative: SettingsSnapshot | null,
  ): void => {
    for (const [path, tok] of tokens) {
      if (pendingAppearanceTokens.get(path) !== tok) continue;
      pendingAppearanceTokens.delete(path);
      if (ownedAppearanceTokens.get(path) === tok) ownedAppearanceTokens.delete(path);
      pendingAppearanceValues.delete(path);
      const field = authoritative ? findSettingField(authoritative, path) : null;
      if (field) {
        applyAppearanceValue(path, field.effectiveValue);
      }
    }
  };

  const settleAppearanceTokens = (tokens: ReadonlyMap<AppearanceSettingPath, number>): void => {
    for (const [path, tok] of tokens) {
      if (pendingAppearanceTokens.get(path) !== tok) continue;
      pendingAppearanceTokens.delete(path);
      if (ownedAppearanceTokens.get(path) === tok) ownedAppearanceTokens.delete(path);
      pendingAppearanceValues.delete(path);
    }
  };

  const applyOptimisticAppearance = (
    ops: readonly SettingsPatchOp[],
    baseSnap: SettingsSnapshot,
  ): Map<AppearanceSettingPath, number> => {
    const tokens = new Map<AppearanceSettingPath, number>();
    for (const op of ops) {
      if (!isAppearanceSettingPath(op.path)) continue;
      const nextVal =
        op.op === 'set'
          ? op.value
          : findSettingField(baseSnap, op.path)?.defaultValue;
      const tok = ++appearanceTokenSeq;
      pendingAppearanceTokens.set(op.path, tok);
      ownedAppearanceTokens.set(op.path, tok);
      pendingAppearanceValues.set(op.path, nextVal);
      tokens.set(op.path, tok);
      applyAppearanceValue(op.path, nextVal);
    }
    return tokens;
  };

  const executeQueuedCommit = async (item: QueuedCommit): Promise<boolean> => {
    const cur = queuedBaseSnapshot ?? opts.snapshot.peek();
    if (!cur) {
      rollbackAppearanceTokens(item.appearanceTokens, null);
      clearFieldTokens(item.fieldTokens);
      workingToasts.dismiss(item.workingToast);
      return false;
    }
    let res: SettingsPatchOutcome;
    try {
      res = await opts.api.patchSettings(cur.file.baseHash, item.ops);
    } catch (err) {
      if (opts.signal.aborted || httpErrorStatus(err) === 401) {
        clearFieldTokens(item.fieldTokens);
        rollbackAppearanceTokens(item.appearanceTokens, cur);
        workingToasts.dismiss(item.workingToast);
        if (!opts.signal.aborted) {
          invalidateCommitPaths(item.ops, item.errorOwnerPath);
          render();
        }
        return false;
      }
      const msg = err instanceof Error && err.message ? err.message : 'Network error saving setting.';
      const targetKey = item.errorOwnerPath ?? item.ops[0]?.path ?? '';
      if (targetKey) fieldErrors.set(targetKey, msg);
      invalidateCommitPaths(item.ops, item.errorOwnerPath);
      rollbackAppearanceTokens(item.appearanceTokens, cur);
      clearFieldTokens(item.fieldTokens);
      workingToasts.settle(item.workingToast, { title: msg, tone: 'danger', durationMs: 4500 });
      render();
      return false;
    }
    if (res.ok) {
      conflictState = null;
      if (item.errorOwnerPath) {
        fieldErrors.delete(item.errorOwnerPath);
        clearFieldDrafts(item.errorOwnerPath);
      }
      for (const op of item.ops) {
        fieldErrors.delete(op.path);
        clearFieldDrafts(op.path);
      }
      invalidateCommitPaths(item.ops, item.errorOwnerPath);
      settleAppearanceTokens(item.appearanceTokens);
      clearFieldTokens(item.fieldTokens);
      queuedBaseSnapshot = res.snapshot;
      if (commitQueue.length === 0) {
        queuedBaseSnapshot = null;
        lastLocalSnap = res.snapshot;
        opts.snapshot.value = res.snapshot;
        opts.onSnapshotCommitted(res.snapshot, res.changedPaths);
      }
      if (item.undoInfo) {
        const ui = item.undoInfo;
        workingToasts.settle(item.workingToast, {
          title: ui.label,
          tone: 'neutral',
          durationMs: 5000,
          undo: async () => {
            await commitOps(ui.restoreOps, undefined, item.errorOwnerPath);
          },
        });
      } else if (item.workingToast) {
        workingToasts.settle(item.workingToast, {
          title: 'Setting saved',
          ...(item.ops.length === 1 ? { description: item.ops[0]!.path } : {}),
          tone: 'ok',
          durationMs: 2000,
        });
      }
      void refreshRawIfOpen();
      return true;
    }

    if (res.code === 'E_CONFIG_CHANGED') {
      const authoritative = res.snapshot ?? cur;
      queuedBaseSnapshot = null;
      invalidateCommitPaths(item.ops, item.errorOwnerPath);
      rollbackAppearanceTokens(item.appearanceTokens, authoritative);
      clearFieldTokens(item.fieldTokens);
      while (commitQueue.length > 0) {
        const dropped = commitQueue.shift()!;
        invalidateCommitPaths(dropped.ops, dropped.errorOwnerPath);
        rollbackAppearanceTokens(dropped.appearanceTokens, authoritative);
        clearFieldTokens(dropped.fieldTokens);
        workingToasts.dismiss(dropped.workingToast);
        for (const resolve of dropped.resolvers) resolve(false);
      }
      if (res.snapshot) {
        for (const path of APPEARANCE_SETTING_PATHS) {
          const field = findSettingField(res.snapshot, path);
          if (field) applyAppearanceValue(path as AppearanceSettingPath, field.effectiveValue);
        }
      }
      const conflictMsg = res.error || 'config.toml was modified externally. Reload before applying further edits.';
      conflictState = {
        message: conflictMsg,
        pendingOps: item.ops,
        ...(res.snapshot ? { freshSnapshot: res.snapshot } : {}),
      };
      workingToasts.settle(item.workingToast, {
        title: 'Settings changed externally',
        description: conflictMsg,
        tone: 'warn',
        durationMs: 5000,
      });
      render();
      return false;
    }

    invalidateCommitPaths(item.ops, item.errorOwnerPath);
    rollbackAppearanceTokens(item.appearanceTokens, cur);
    clearFieldTokens(item.fieldTokens);
    const fallbackKey = item.errorOwnerPath ?? item.ops[0]?.path ?? '';
    if (res.diagnostics.length > 0) {
      for (const d of res.diagnostics) {
        const key = item.errorOwnerPath ?? (d.path || fallbackKey);
        if (key) fieldErrors.set(key, d.message);
      }
    } else if (fallbackKey) {
      fieldErrors.set(fallbackKey, res.error);
    }
    workingToasts.settle(item.workingToast, { title: res.error || 'Unable to update setting', tone: 'danger', durationMs: 4500 });
    render();
    return false;
  };

  const drainCommitQueue = async (): Promise<void> => {
    if (commitDraining) return;
    commitDraining = true;
    try {
      while (commitQueue.length > 0 && !opts.signal.aborted) {
        const next = commitQueue.shift()!;
        const ok = await executeQueuedCommit(next);
        for (const resolve of next.resolvers) resolve(ok);
      }
    } finally {
      commitDraining = false;
      if (queuedBaseSnapshot && !opts.signal.aborted) {
        const trailing = queuedBaseSnapshot;
        queuedBaseSnapshot = null;
        opts.snapshot.value = trailing;
        opts.onSnapshotCommitted(trailing, []);
      }
    }
  };

  const commitOps = (
    ops: readonly SettingsPatchOp[],
    undoInfo?: UndoInfo,
    errorOwnerPath?: string,
  ): Promise<boolean> => {
    const cur = queuedBaseSnapshot ?? opts.snapshot.peek();
    if (!cur) return Promise.resolve(false);
    const appearanceOnly = ops.length > 0 && ops.every((op) => isAppearanceSettingPath(op.path));
    if (isOfflineNow()) {
      if (appearanceOnly) {
        applyOptimisticAppearance(ops, cur);
        return Promise.resolve(true);
      }
      warnOfflineSetting();
      return Promise.resolve(false);
    }
    // Apply visual appearance prefs and reversible non-secret fields synchronously before network I/O.
    const appearanceTokens = applyOptimisticAppearance(ops, cur);
    const fieldTokens = applyOptimisticFields(ops, cur);
    if (fieldTokens.size > 0) {
      invalidateCommitPaths(ops, errorOwnerPath);
      render(true);
    }
    const wantToast = Boolean(undoInfo) || !appearanceOnly;
    return new Promise<boolean>((resolve) => {
      const singlePath =
        ops.length === 1 && !undoInfo && !errorOwnerPath && isAppearanceSettingPath(ops[0]!.path)
          ? ops[0]!.path
          : null;
      if (singlePath) {
        const existing = commitQueue.find(
          (q) => q.ops.length === 1 && !q.undoInfo && !q.errorOwnerPath && q.ops[0]!.path === singlePath,
        );
        if (existing) {
          existing.ops = ops;
          existing.appearanceTokens = appearanceTokens;
          existing.resolvers.push(resolve);
          void drainCommitQueue();
          return;
        }
      }
      const workingToast = wantToast
        ? workingToasts.open('Saving setting\u2026', ops.length === 1 ? ops[0]!.path : undefined)
        : null;
      commitQueue.push({
        ops,
        ...(undoInfo ? { undoInfo } : {}),
        ...(errorOwnerPath ? { errorOwnerPath } : {}),
        appearanceTokens,
        fieldTokens,
        workingToast,
        resolvers: [resolve],
      });
      void drainCommitQueue();
    });
  };

  const resetField = async (field: SettingFieldView): Promise<void> => {
    if (isOfflineNow() && !isAppearanceSettingPath(field.path)) return;
    if (field.control === 'secret') {
      const ok = await askOneWayConfirm(
        `Clear ${field.title}?`,
        `Removes ${field.path} from your user config.toml. This cannot be undone.`,
        'Clear secret',
      );
      if (!ok) return;
      await commitOps([{ op: 'unset', path: field.path }]);
      return;
    }
    if (needsOneWayConfirm(field)) {
      const ok = await askOneWayConfirm(
        `Reset ${field.title}?`,
        `Resets policy/security setting ${field.path} in user config.toml to its inherited default.`,
        'Reset setting',
      );
      if (!ok) return;
    }
    const prevValue = field.userValue;
    const canUndo = prevValue !== undefined && !containsRedactedPlaceholder(prevValue);
    await commitOps(
      [{ op: 'unset', path: field.path }],
      canUndo
        ? {
            path: field.path,
            restoreOps: [{ op: 'set', path: field.path, value: prevValue }],
            label: `Reset ${field.title}`,
          }
        : undefined,
    );
  };

  const setMapEntry = async (field: SettingFieldView, key: string, value: unknown): Promise<boolean> => {
    if (isOfflineNow()) return false;
    const leafPath = formatSettingLeafPath(field.path, key);
    if (needsOneWayConfirm(field)) {
      const ok = await askOneWayConfirm(
        `Update ${field.title}?`,
        `Applies a policy/security change to ${leafPath} in user config.toml.`,
        'Apply change',
      );
      if (!ok) {
        clearFieldDrafts(field.path);
        invalidatedPaths.add(field.path);
        render();
        return false;
      }
    }
    return commitOps([{ op: 'set', path: leafPath, value }], undefined, field.path);
  };

  const removeMapEntry = async (field: SettingFieldView, key: string): Promise<boolean> => {
    if (isOfflineNow()) return false;
    const leafPath = formatSettingLeafPath(field.path, key);
    if (needsOneWayConfirm(field)) {
      const ok = await askOneWayConfirm(
        `Remove ${key} from ${field.title}?`,
        `Removes ${leafPath} from user config.toml.`,
        'Remove entry',
      );
      if (!ok) return false;
    }
    const userMap =
      field.userValue && typeof field.userValue === 'object' && !Array.isArray(field.userValue)
        ? (field.userValue as Record<string, unknown>)
        : null;
    const hadOwn = userMap !== null && Object.prototype.hasOwnProperty.call(userMap, key);
    const prevLeaf = hadOwn ? userMap[key] : undefined;
    const canUndo = hadOwn && !containsRedactedPlaceholder(prevLeaf);
    return commitOps(
      [{ op: 'unset', path: leafPath }],
      canUndo
        ? {
            path: leafPath,
            restoreOps: [{ op: 'set', path: leafPath, value: prevLeaf }],
            label: `Removed ${key} from ${field.title}`,
          }
        : undefined,
      field.path,
    );
  };

  const setFieldValue = async (field: SettingFieldView, value: unknown): Promise<boolean> => {
    if (isOfflineNow() && !isAppearanceSettingPath(field.path)) {
      warnOfflineSetting(needsOneWayConfirm(field));
      return false;
    }
    if (needsOneWayConfirm(field)) {
      const ok = await askOneWayConfirm(
        `Update ${field.title}?`,
        `Applies a policy/security change to ${field.path} in user config.toml.`,
        'Apply change',
      );
      if (!ok) {
        clearFieldDrafts(field.path);
        invalidatedPaths.add(field.path);
        render();
        return false;
      }
    }
    return commitOps([{ op: 'set', path: field.path, value }]);
  };

  const buildControl = (field: SettingFieldView): HTMLElement => {
    const wrap = doc.createElement('div');
    wrap.className = 'imp-wb-setting-ctl';
    const line = doc.createElement('div');
    line.className = 'imp-wb-setting-ctl-line';
    const offlineLocked = isOfflineNow() && !isAppearanceSettingPath(field.path);
    const disabled = field.locked || !(opts.snapshot.peek()?.file.writable ?? true) || offlineLocked;
    if (offlineLocked) {
      wrap.title = UNAVAILABLE_OFFLINE;
      wrap.dataset['offlineDisabled'] = 'true';
    }

    if (field.control === 'boolean') {
      const sw = doc.createElement('imp-switch') as ImpSwitch;
      sw.checked = Boolean(field.effectiveValue);
      sw.disabled = disabled;
      sw.dataset['settingInput'] = field.path;
      sw.setAttribute('aria-label', field.title);
      sw.addEventListener('imp-change', () => {
        void setFieldValue(field, sw.checked);
      });
      line.append(sw);
    } else if (field.path === 'plugins.workbench.default_view' && opts.defaultViewOptions) {
      const sel = doc.createElement('imp-select') as ImpSelect;
      const cur = typeof field.effectiveValue === 'string' ? field.effectiveValue.trim() : '';
      const pageOpts = opts.defaultViewOptions.peek();
      const seen = new Set<string>(['']);
      const options: { value: string; label: string }[] = [{ value: '', label: 'Automatic' }];
      for (const opt of pageOpts) {
        if (!opt.value || seen.has(opt.value)) continue;
        seen.add(opt.value);
        options.push({ value: opt.value, label: opt.label });
      }
      if (cur && !seen.has(cur)) {
        options.push({ value: cur, label: `${cur} (disabled)` });
      }
      sel.options = options;
      sel.value = cur;
      sel.size = 'sm';
      sel.disabled = disabled;
      sel.dataset['settingInput'] = field.path;
      sel.setAttribute('aria-label', field.title);
      sel.addEventListener('imp-change', () => {
        void setFieldValue(field, sel.value);
      });
      line.append(sel);
    } else if (field.control === 'enum') {
      const sel = doc.createElement('imp-select') as ImpSelect;
      const enumVals = extractEnumOptions(field.schema);
      const nullable = isSchemaNullable(field.schema);
      const isThemeField = field.path === 'ui.theme';
      sel.options = [
        ...(nullable ? [{ value: '', label: 'None' }] : []),
        ...enumVals.map((v) => ({ value: v, label: isThemeField ? formatThemeOptionLabel(v) : v })),
      ];
      const optimisticVal = isAppearanceSettingPath(field.path) && pendingAppearanceValues.has(field.path)
        ? pendingAppearanceValues.get(field.path)
        : field.effectiveValue;
      sel.value = typeof optimisticVal === 'string' ? optimisticVal : '';
      sel.size = 'sm';
      sel.disabled = disabled;
      sel.dataset['settingInput'] = field.path;
      sel.setAttribute('aria-label', field.title);
      sel.addEventListener('imp-change', () => {
        const next = nullable && sel.value === '' ? null : sel.value;
        void setFieldValue(field, next);
      });
      line.append(sel);
    } else if (field.control === 'integer' || field.control === 'number') {
      const inp = doc.createElement('imp-input') as ImpInput;
      inp.type = 'number';
      inp.size = 'sm';
      inp.disabled = disabled;
      inp.dataset['settingInput'] = field.path;
      inp.setAttribute('aria-label', field.title);
      if (typeof field.schema['minimum'] === 'number') inp.setAttribute('min', String(field.schema['minimum']));
      if (typeof field.schema['maximum'] === 'number') inp.setAttribute('max', String(field.schema['maximum']));
      if (field.control === 'integer') inp.setAttribute('step', '1');
      const nullable = isSchemaNullable(field.schema);
      const initial = typeof field.effectiveValue === 'number' ? String(field.effectiveValue) : '';
      let lastCommitted = initial;
      inp.value = readDraft(field.path, initial) ?? initial;
      inp.addEventListener('imp-input', () => {
        writeDraft(field.path, initial, inp.value);
      });
      const commitNum = (): void => {
        const raw = inp.value.trim();
        if (raw === lastCommitted) {
          if (raw === initial) fieldDrafts.delete(field.path);
          return;
        }
        if (raw === '') {
          if (nullable) {
            lastCommitted = raw;
            void setFieldValue(field, null);
          } else {
            inp.value = lastCommitted;
            fieldDrafts.delete(field.path);
          }
          return;
        }
        const parsed = field.control === 'integer' ? Number.parseInt(raw, 10) : Number(raw);
        if (!Number.isFinite(parsed) || (field.control === 'integer' && String(parsed) !== raw)) {
          writeDraft(field.path, initial, inp.value);
          fieldErrors.set(field.path, `Expected a valid ${field.control}.`);
          invalidatedPaths.add(field.path);
          render();
          return;
        }
        lastCommitted = raw;
        void setFieldValue(field, parsed);
      };
      inp.addEventListener('imp-change', commitNum);
      inp.addEventListener('keydown', (ev: KeyboardEvent) => {
        if (ev.key === 'Enter') {
          ev.preventDefault();
          commitNum();
        }
      });
      line.append(inp);
    } else if (field.control === 'secret') {
      wrap.dataset['impSecret'] = '1';
      wrap.dataset['secret'] = '1';
      const st = field.secretState ?? { configured: false, source: 'none' as const };
      const stateBadge = doc.createElement('imp-badge') as ImpBadge;
      stateBadge.size = 'sm';
      stateBadge.tone = st.configured ? 'ok' : 'neutral';
      stateBadge.dataset['secretConfigured'] = st.configured ? 'true' : 'false';
      stateBadge.textContent = st.configured
        ? (st.sourceLabel ? `Set \u00b7 ${st.sourceLabel}` : 'Set')
        : 'Unset';
      wrap.append(stateBadge);

      if (!disabled) {
        const inp = doc.createElement('imp-input') as ImpInput;
        inp.type = 'password';
        inp.size = 'sm';
        inp.placeholder = st.configured ? 'Replace secret\u2026' : 'Enter secret\u2026';
        inp.dataset['settingInput'] = field.path;
        inp.dataset['impSecret'] = '1';
        inp.dataset['secret'] = '1';
        inp.setAttribute('autocomplete', 'off');
        inp.setAttribute('aria-label', field.title);

        const saveBtn = doc.createElement('imp-button') as ImpButton;
        saveBtn.size = 'sm';
        saveBtn.variant = 'secondary';
        saveBtn.dataset['settingSave'] = field.path;
        saveBtn.textContent = 'Save';
        saveBtn.addEventListener('click', () => {
          const val = inp.value;
          if (!val.trim()) return;
          inp.value = '';
          void setFieldValue(field, val);
        });
        line.append(inp, saveBtn);
      }

      if (st.configured && st.source === 'user' && (opts.snapshot.peek()?.file.writable ?? true)) {
        const clearBtn = doc.createElement('imp-button') as ImpButton;
        clearBtn.size = 'sm';
        clearBtn.variant = 'ghost';
        clearBtn.dataset['settingClear'] = field.path;
        clearBtn.textContent = 'Clear';
        clearBtn.addEventListener('click', () => { void resetField(field); });
        line.append(clearBtn);
      }
      wrap.append(line);
      return wrap;
    } else if (field.control === 'chord') {
      const cur = typeof field.effectiveValue === 'string' ? field.effectiveValue : '';
      if (cur) {
        defineKbd();
        const kbd = doc.createElement('imp-kbd') as ImpKbd;
        kbd.chord = cur;
        line.append(kbd);
      }
      const inp = doc.createElement('imp-input') as ImpInput;
      inp.type = 'text';
      inp.size = 'sm';
      inp.disabled = disabled;
      inp.placeholder = 'Unbound';
      inp.value = readDraft(field.path, cur) ?? cur;
      inp.dataset['settingInput'] = field.path;
      inp.setAttribute('aria-label', field.title);
      inp.addEventListener('imp-input', () => {
        writeDraft(field.path, cur, inp.value);
      });
      const commitChord = (): void => {
        const raw = inp.value.trim();
        if (raw === cur) {
          fieldDrafts.delete(field.path);
          return;
        }
        if (raw === '') {
          void setFieldValue(field, '');
          return;
        }
        const canon = canonicalizeChord(raw);
        if (!canon) {
          writeDraft(field.path, cur, inp.value);
          fieldErrors.set(field.path, `Invalid chord "${raw}".`);
          invalidatedPaths.add(field.path);
          render();
          return;
        }
        void setFieldValue(field, canon);
      };
      inp.addEventListener('imp-change', commitChord);
      inp.addEventListener('keydown', (ev: KeyboardEvent) => {
        if (ev.key === 'Enter') {
          ev.preventDefault();
          commitChord();
        }
      });
      line.append(inp);
    } else if (field.control === 'string_list') {
      const box = doc.createElement('div');
      box.className = 'imp-wb-setting-chips';
      const list = Array.isArray(field.effectiveValue)
        ? field.effectiveValue.filter((x): x is string => typeof x === 'string')
        : [];
      const chips = doc.createElement('div');
      chips.className = 'imp-wb-setting-chip-list';
      list.forEach((item, idx) => {
        const b = doc.createElement('imp-badge') as ImpBadge;
        b.size = 'sm';
        b.tone = 'neutral';
        b.append(doc.createTextNode(item));
        if (!disabled) {
          const rm = doc.createElement('button');
          rm.type = 'button';
          rm.className = 'imp-wb-chip-remove';
          rm.setAttribute('aria-label', `Remove ${item}`);
          rm.textContent = '\u00d7';
          rm.addEventListener('click', () => {
            void setFieldValue(field, list.filter((_, j) => j !== idx));
          });
          b.append(rm);
        }
        chips.append(b);
      });
      box.append(chips);
      if (!disabled) {
        const add = doc.createElement('imp-input') as ImpInput;
        add.type = 'text';
        add.size = 'sm';
        add.placeholder = 'Add item\u2026';
        const addDraftKey = `${field.path}\0add`;
        add.dataset['settingInput'] = field.path;
        add.setAttribute('aria-label', `Add ${field.title}`);
        add.value = readDraft(addDraftKey, '') ?? '';
        add.addEventListener('imp-input', () => {
          writeDraft(addDraftKey, '', add.value);
        });
        add.addEventListener('keydown', (ev: KeyboardEvent) => {
          if (ev.key === 'Enter') {
            ev.preventDefault();
            const v = add.value.trim();
            if (!v || list.includes(v)) return;
            add.value = '';
            fieldDrafts.delete(addDraftKey);
            void setFieldValue(field, [...list, v]);
          }
        });
        box.append(add);
      }
      wrap.append(box);
    } else if (field.control === 'record_map') {
      const mapBox = doc.createElement('div');
      mapBox.className = 'imp-wb-setting-map';
      const obj = (field.effectiveValue && typeof field.effectiveValue === 'object' && !Array.isArray(field.effectiveValue))
        ? (field.effectiveValue as Readonly<Record<string, unknown>>)
        : {};
      const isChordMap = field.path === 'ui.shortcuts.bindings' || field.path === 'ui.shortcuts.custom';
      for (const [k, v] of Object.entries(obj)) {
        const r = doc.createElement('div');
        r.className = 'imp-wb-setting-map-row';
        const kEl = doc.createElement('span');
        kEl.className = 'imp-wb-setting-map-key';
        kEl.textContent = k;
        r.append(kEl);
        if (isChordMap && typeof v === 'string' && v) {
          defineKbd();
          const kbd = doc.createElement('imp-kbd') as ImpKbd;
          kbd.chord = v;
          r.append(kbd);
        } else {
          const vEl = doc.createElement('span');
          vEl.className = 'imp-wb-setting-map-val';
          vEl.textContent = typeof v === 'string' ? v : JSON.stringify(v);
          r.append(vEl);
        }
        if (!disabled) {
          const rm = doc.createElement('imp-button') as ImpButton;
          rm.size = 'sm';
          rm.variant = 'ghost';
          rm.setAttribute('aria-label', `Remove ${k}`);
          rm.textContent = '\u00d7';
          rm.addEventListener('click', () => {
            void removeMapEntry(field, k);
          });
          r.append(rm);
        }
        mapBox.append(r);
      }
      if (!disabled) {
        const addLine = doc.createElement('div');
        addLine.className = 'imp-wb-setting-ctl-line';
        const keyInp = doc.createElement('imp-input') as ImpInput;
        keyInp.type = 'text';
        keyInp.size = 'sm';
        keyInp.placeholder = isChordMap ? 'Command id' : 'Key';
        const mapKeyDraft = `${field.path}\0mapKey`;
        const mapValDraft = `${field.path}\0mapVal`;
        keyInp.dataset['settingMapKey'] = field.path;
        keyInp.setAttribute('aria-label', `${field.title} key`);
        keyInp.value = readDraft(mapKeyDraft, '') ?? '';
        keyInp.addEventListener('imp-input', () => {
          writeDraft(mapKeyDraft, '', keyInp.value);
        });
        const valInp = doc.createElement('imp-input') as ImpInput;
        valInp.type = 'text';
        valInp.size = 'sm';
        valInp.placeholder = isChordMap ? 'Chord (e.g. g c)' : 'Value';
        valInp.dataset['settingMapValue'] = field.path;
        valInp.setAttribute('aria-label', `${field.title} value`);
        valInp.value = readDraft(mapValDraft, '') ?? '';
        valInp.addEventListener('imp-input', () => {
          writeDraft(mapValDraft, '', valInp.value);
        });
        const addBtn = doc.createElement('imp-button') as ImpButton;
        addBtn.size = 'sm';
        addBtn.variant = 'secondary';
        addBtn.dataset['settingMapAdd'] = field.path;
        addBtn.textContent = 'Add';
        addBtn.addEventListener('click', () => {
          const k = keyInp.value.trim();
          const rawV = valInp.value.trim();
          if (!k) return;
          if (isChordMap) {
            if (!rawV) {
              void setMapEntry(field, k, '');
              return;
            }
            const canon = canonicalizeChord(rawV);
            if (!canon) {
              writeDraft(mapKeyDraft, '', keyInp.value);
              writeDraft(mapValDraft, '', valInp.value);
              fieldErrors.set(field.path, `Invalid chord "${rawV}".`);
              invalidatedPaths.add(field.path);
              render();
              return;
            }
            void setMapEntry(field, k, canon);
            return;
          }
          const parsed = parseRecordMapEntryValue(field.schema, rawV);
          if (!parsed.ok) {
            writeDraft(mapKeyDraft, '', keyInp.value);
            writeDraft(mapValDraft, '', valInp.value);
            fieldErrors.set(field.path, parsed.error);
            invalidatedPaths.add(field.path);
            render();
            return;
          }
          void setMapEntry(field, k, parsed.value);
        });
        addLine.append(keyInp, valInp, addBtn);
        mapBox.append(addLine);
      }
      wrap.append(mapBox);
    } else {
      const inp = doc.createElement('imp-input') as ImpInput;
      inp.type = 'text';
      inp.size = 'sm';
      inp.disabled = disabled;
      inp.dataset['settingInput'] = field.path;
      inp.setAttribute('aria-label', field.title);
      const nullable = isSchemaNullable(field.schema);
      const initial = typeof field.effectiveValue === 'string' ? field.effectiveValue : '';
      let lastCommitted = initial;
      inp.value = readDraft(field.path, initial) ?? initial;
      if (nullable) inp.placeholder = 'Default (none)';
      inp.addEventListener('imp-input', () => {
        writeDraft(field.path, initial, inp.value);
      });
      const commitStr = (): void => {
        if (inp.value === lastCommitted) {
          if (inp.value === initial) fieldDrafts.delete(field.path);
          return;
        }
        lastCommitted = inp.value;
        const next = nullable && inp.value.trim() === '' ? null : inp.value;
        void setFieldValue(field, next);
      };
      inp.addEventListener('imp-change', commitStr);
      inp.addEventListener('keydown', (ev: KeyboardEvent) => {
        if (ev.key === 'Enter') {
          ev.preventDefault();
          commitStr();
        }
      });
      line.append(inp);
    }

    // Permit Reset even when locked by env/cli if a shadowed userValue exists (§3.3 #1).
    const canReset =
      (opts.snapshot.peek()?.file.writable ?? true) &&
      (field.modified || field.userValue !== undefined) &&
      (!field.locked || field.userValue !== undefined);
    if (canReset) {
      const resetBtn = doc.createElement('imp-button') as ImpButton;
      resetBtn.size = 'sm';
      resetBtn.variant = 'ghost';
      resetBtn.dataset['settingReset'] = field.path;
      resetBtn.setAttribute('aria-label', `Reset ${field.title}`);
      resetBtn.textContent = 'Reset';
      if (offlineLocked) {
        resetBtn.disabled = true;
        resetBtn.title = UNAVAILABLE_OFFLINE;
      }
      resetBtn.addEventListener('click', () => { void resetField(field); });
      line.append(resetBtn);
    }

    if (offlineLocked) {
      for (const ch of Array.from(line.children)) {
        const el = ch as HTMLElement;
        if (!el.title) el.title = UNAVAILABLE_OFFLINE;
      }
    }
    if (line.childNodes.length > 0) wrap.append(line);
    if (field.path === 'ui.theme') {
      const strip = doc.createElement('div');
      strip.className = 'imp-wb-theme-palette';
      strip.dataset['part'] = 'theme-palette';
      strip.setAttribute('role', 'img');
      const curTheme = typeof field.effectiveValue === 'string' ? field.effectiveValue : '';
      strip.setAttribute('aria-label', `Active semantic palette swatches for ${formatThemeOptionLabel(curTheme)}`);
      const isOneDark = curTheme === 'terminal-one-dark';
      for (const sw of THEME_PALETTE_SWATCHES) {
        const dot = doc.createElement('span');
        dot.className = 'imp-wb-theme-swatch';
        dot.dataset['hue'] = sw.hue;
        dot.title = isOneDark ? `${sw.oneDarkHue} — ${sw.role}` : `${sw.hue} — ${sw.role}`;
        strip.append(dot);
      }
      const tag = doc.createElement('span');
      tag.className = 'imp-wb-theme-palette-label';
      tag.textContent = isOneDark ? '6-hue One Dark' : 'semantic';
      strip.append(tag);
      wrap.append(strip);
    }
    return wrap;
  };

  const buildLogoRow = (
    fgField: SettingFieldView,
    bgField: SettingFieldView,
    accentField: SettingFieldView | null,
    snap: SettingsSnapshot,
  ): HTMLElement => {
    const logoFields = accentField ? [fgField, bgField, accentField] : [fgField, bgField];
    const accentExplicit = Boolean(
      accentField && (accentField.modified || accentField.source !== 'default' || accentField.userValue !== undefined),
    );
    const anyModified = logoFields.some((f) => f.modified);
    const row = doc.createElement('div');
    row.className = 'imp-wb-setting-row imp-wb-logo-row';
    row.dataset['settingGroup'] = 'ui.logo';
    row.dataset['modified'] = anyModified ? 'true' : 'false';

    const defaultFg = typeof fgField.defaultValue === 'string' ? normalizeLogoHexColor(fgField.defaultValue) ?? '' : '';
    const defaultBg = typeof bgField.defaultValue === 'string' ? normalizeLogoHexColor(bgField.defaultValue) ?? '' : '';
    const defaultAccent =
      accentField && typeof accentField.defaultValue === 'string'
        ? normalizeLogoHexColor(accentField.defaultValue) ?? defaultFg
        : defaultFg;
    const baseFg = resolveLogoFieldHex(fgField) ?? defaultFg;
    const baseBg = resolveLogoFieldHex(bgField) ?? defaultBg;
    const baseAccent = accentExplicit
      ? (resolveLogoFieldHex(accentField) ?? baseFg)
      : baseFg;
    let draftFg = baseFg;
    let draftBg = baseBg;
    let accentPinned = accentExplicit;
    let draftAccent = baseAccent;

    const infoWrap = doc.createElement('div');
    infoWrap.className = 'imp-wb-logo-info';

    const previewWrap = doc.createElement('div');
    previewWrap.className = 'imp-wb-logo-preview';
    previewWrap.dataset['part'] = 'logo-preview';
    const previewSvg = createLogoMarkSvg(doc, 44);
    previewWrap.append(previewSvg);

    const info = doc.createElement('div');
    info.className = 'imp-wb-setting-info';

    const titleLine = doc.createElement('div');
    titleLine.className = 'imp-wb-setting-title-line';
    const titleEl = doc.createElement('span');
    titleEl.className = 'imp-wb-setting-title';
    titleEl.textContent = 'Logo';
    titleLine.append(titleEl);

    const seenProv = new Set<string>();
    for (const f of logoFields) {
      const prov = provenanceBadgeSpec(f);
      if (!prov || seenProv.has(prov.label)) continue;
      seenProv.add(prov.label);
      const b = doc.createElement('imp-badge') as ImpBadge;
      b.size = 'sm';
      b.tone = prov.tone;
      b.dataset['part'] = 'provenance';
      b.textContent = prov.label;
      titleLine.append(b);
    }

    const keysLine = doc.createElement('div');
    keysLine.className = 'imp-wb-logo-keys';
    for (const f of logoFields) {
      const keyBtn = doc.createElement('button');
      keyBtn.type = 'button';
      keyBtn.className = 'imp-wb-setting-key';
      keyBtn.textContent = f.path;
      keyBtn.setAttribute('aria-label', `Copy key ${f.path}`);
      keyBtn.addEventListener('click', () => {
        void copyText(f.path).then((ok) => {
          if (ok) toast({ title: `Copied ${f.path}`, tone: 'neutral', durationMs: 1800, document: doc });
        });
      });
      keysLine.append(keyBtn);
    }

    const desc = doc.createElement('p');
    desc.className = 'imp-wb-setting-desc';
    desc.textContent = 'Prompt-Cursor lowercase i icon — live tab icon follows the active theme unless overridden.';

    const contrastEl = doc.createElement('p');
    contrastEl.className = 'imp-wb-logo-contrast';
    contrastEl.dataset['part'] = 'logo-contrast';

    const syncPreview = (): void => {
      if (draftFg && draftBg) paintLogoMarkSvg(previewSvg, draftFg, draftBg, draftAccent || draftFg);
      const ratio = logoContrastRatio(draftFg, draftBg);
      if (ratio === null) {
        contrastEl.dataset['lowContrast'] = 'false';
        contrastEl.textContent = '';
        return;
      }
      const formatted = `${ratio.toFixed(1)}:1`;
      if (ratio < LOGO_LOW_CONTRAST_RATIO) {
        contrastEl.dataset['lowContrast'] = 'true';
        contrastEl.textContent = `Low contrast (${formatted}) — may be hard to read.`;
      } else {
        contrastEl.dataset['lowContrast'] = 'false';
        contrastEl.textContent = anyModified && defaultFg && defaultBg
          ? `Contrast ${formatted} · Default ${defaultFg} on ${defaultBg}`
          : `Contrast ${formatted}`;
      }
    };
    syncPreview();

    info.append(titleLine, keysLine, desc, contrastEl);
    for (const f of logoFields) {
      const err = fieldErrors.get(f.path);
      if (!err) continue;
      const errEl = doc.createElement('p');
      errEl.className = 'imp-wb-setting-err';
      errEl.dataset['settingError'] = f.path;
      errEl.setAttribute('role', 'alert');
      errEl.textContent = `${f.title}: ${err}`;
      info.append(errEl);
    }
    infoWrap.append(previewWrap, info);

    const ctl = doc.createElement('div');
    ctl.className = 'imp-wb-setting-ctl imp-wb-logo-ctl';
    const fileWritable = snap.file.writable;

    const specs: Array<{
      readonly field: SettingFieldView;
      readonly label: string;
      readonly ariaPrefix: string;
      readonly fallback: string;
      readonly channel: 'fg' | 'bg' | 'accent';
    }> = [
      { field: fgField, label: 'Text', ariaPrefix: 'Logo text color', fallback: defaultFg, channel: 'fg' },
      { field: bgField, label: 'Background', ariaPrefix: 'Logo background color', fallback: defaultBg, channel: 'bg' },
    ];
    if (accentField) {
      specs.push({
        field: accentField,
        label: 'Cursor',
        ariaPrefix: 'Logo cursor color',
        fallback: defaultAccent,
        channel: 'accent',
      });
    }

    for (const spec of specs) {
      const { field } = spec;
      const disabledReason = isOfflineNow()
        ? UNAVAILABLE_OFFLINE
        : !fileWritable
          ? (snap.file.path ? `Read-only configuration (${snap.file.path})` : 'Configuration file is read-only')
          : field.locked
            ? (field.lockReason?.trim() || `Locked by ${field.source}`)
            : '';
      const disabled = disabledReason.length > 0;
      const initialHex =
        spec.channel === 'accent' && !accentExplicit
          ? baseAccent
          : (resolveLogoFieldHex(field) ?? spec.fallback);
      let lastCommitted = initialHex;

      const fieldRow = doc.createElement('div');
      fieldRow.className = 'imp-wb-logo-field';
      fieldRow.dataset['settingPath'] = field.path;
      fieldRow.dataset['settingControl'] = field.control;
      fieldRow.dataset['settingSource'] = field.source;
      fieldRow.dataset['modified'] = field.modified ? 'true' : 'false';
      fieldRow.dataset['locked'] = field.locked ? 'true' : 'false';

      const labelEl = doc.createElement('span');
      labelEl.className = 'imp-wb-logo-label';
      labelEl.textContent = spec.label;

      const inputsWrap = doc.createElement('span');
      inputsWrap.className = 'imp-wb-logo-inputs';
      if (disabledReason) {
        fieldRow.title = disabledReason;
        inputsWrap.title = disabledReason;
      }

      const picker = doc.createElement('input');
      picker.type = 'color';
      picker.className = 'imp-wb-logo-picker';
      picker.dataset['settingColor'] = field.path;
      picker.setAttribute('aria-label', `${spec.ariaPrefix} picker`);
      if (lastCommitted) picker.value = lastCommitted;
      picker.disabled = disabled;
      if (disabledReason) picker.title = disabledReason;

      const hexInp = doc.createElement('imp-input') as ImpInput;
      hexInp.size = 'sm';
      hexInp.type = 'text';
      hexInp.className = 'imp-wb-logo-hex';
      hexInp.dataset['settingInput'] = field.path;
      hexInp.setAttribute('aria-label', spec.ariaPrefix);
      if (spec.fallback) hexInp.placeholder = spec.fallback;
      hexInp.value = lastCommitted;
      hexInp.disabled = disabled;
      if (disabledReason) hexInp.title = disabledReason;

      const setDraft = (hex: string): void => {
        if (spec.channel === 'fg') {
          draftFg = hex;
          if (!accentPinned) draftAccent = hex;
        } else if (spec.channel === 'bg') {
          draftBg = hex;
        } else {
          accentPinned = true;
          draftAccent = hex;
        }
        syncPreview();
      };

      const savedLogoDraft = readDraft(field.path, initialHex);
      if (savedLogoDraft !== null) {
        hexInp.value = savedLogoDraft;
        const savedNorm = normalizeLogoHexColor(savedLogoDraft);
        if (savedNorm) {
          picker.value = savedNorm;
          setDraft(savedNorm);
        }
      }

      const commitColor = (raw: string): void => {
        if (disabled) return;
        if (raw.trim() === '') {
          fieldDrafts.delete(field.path);
          hexInp.value = lastCommitted;
          if (lastCommitted) {
            picker.value = lastCommitted;
            setDraft(lastCommitted);
          }
          if (fieldErrors.delete(field.path)) {
            invalidatedPaths.add(field.path);
            render();
          }
          return;
        }
        const norm = normalizeLogoHexColor(raw);
        if (!norm) {
          writeDraft(field.path, initialHex, raw);
          fieldErrors.set(field.path, 'Use a hex color such as #RGB or #RRGGBB.');
          invalidatedPaths.add(field.path);
          render();
          return;
        }
        hexInp.value = norm;
        picker.value = norm;
        setDraft(norm);
        if (norm === lastCommitted) {
          if (norm === initialHex) fieldDrafts.delete(field.path);
          if (fieldErrors.delete(field.path)) {
            invalidatedPaths.add(field.path);
            render();
          }
          return;
        }
        lastCommitted = norm;
        void setFieldValue(field, norm);
      };

      picker.addEventListener('input', () => {
        const norm = normalizeLogoHexColor(picker.value);
        if (!norm) return;
        hexInp.value = norm;
        writeDraft(field.path, initialHex, norm);
        setDraft(norm);
      });
      picker.addEventListener('change', () => { commitColor(picker.value); });

      hexInp.addEventListener('imp-input', () => {
        writeDraft(field.path, initialHex, hexInp.value);
        const norm = normalizeLogoHexColor(hexInp.value);
        if (!norm) return;
        picker.value = norm;
        setDraft(norm);
      });
      hexInp.addEventListener('imp-change', () => { commitColor(hexInp.value); });
      hexInp.addEventListener('keydown', (ev: KeyboardEvent) => {
        if (ev.key === 'Enter') {
          ev.preventDefault();
          commitColor(hexInp.value);
        }
      });

      inputsWrap.append(picker, hexInp);
      fieldRow.append(labelEl, inputsWrap);
      ctl.append(fieldRow);
    }

    const resettable = logoFields.filter(
      (f) => fileWritable && (f.modified || f.userValue !== undefined) && (!f.locked || f.userValue !== undefined),
    );
    if (resettable.length > 0) {
      const actions = doc.createElement('div');
      actions.className = 'imp-wb-logo-actions';
      const resetBtn = doc.createElement('imp-button') as ImpButton;
      resetBtn.size = 'sm';
      resetBtn.variant = 'ghost';
      resetBtn.dataset['settingReset'] = 'ui.logo';
      resetBtn.setAttribute('aria-label', 'Reset logo colors to default');
      resetBtn.textContent = 'Reset to default';
      if (isOfflineNow()) {
        resetBtn.disabled = true;
        resetBtn.title = UNAVAILABLE_OFFLINE;
      }
      resetBtn.addEventListener('click', () => {
        const ops: SettingsPatchOp[] = resettable.map((f) => ({ op: 'unset', path: f.path }));
        const restoreOps: SettingsPatchOp[] = resettable
          .filter((f) => f.userValue !== undefined && !containsRedactedPlaceholder(f.userValue))
          .map((f) => ({ op: 'set', path: f.path, value: f.userValue }));
        void commitOps(
          ops,
          restoreOps.length > 0
            ? { path: 'ui.logo', restoreOps, label: 'Reset logo colors' }
            : undefined,
        );
      });
      actions.append(resetBtn);
      ctl.append(actions);
    }

    row.append(infoWrap, ctl);
    return row;
  };

  const buildFieldRow = (field: SettingFieldView): HTMLElement => {
    const row = doc.createElement('div');
    row.className = 'imp-wb-setting-row';
    row.dataset['settingPath'] = field.path;
    row.dataset['settingControl'] = field.control;
    row.dataset['settingSource'] = field.source;
    row.dataset['modified'] = field.modified ? 'true' : 'false';
    row.dataset['locked'] = field.locked ? 'true' : 'false';
    if (field.pendingRestart) row.dataset['pendingRestart'] = 'true';

    const info = doc.createElement('div');
    info.className = 'imp-wb-setting-info';

    const titleLine = doc.createElement('div');
    titleLine.className = 'imp-wb-setting-title-line';

    const titleEl = doc.createElement('span');
    titleEl.className = 'imp-wb-setting-title';
    titleEl.textContent = field.title;
    titleLine.append(titleEl);

    const prov = provenanceBadgeSpec(field);
    if (prov) {
      const b = doc.createElement('imp-badge') as ImpBadge;
      b.size = 'sm';
      b.tone = prov.tone;
      if (field.source === 'role' && !field.locked) b.classList.add('imp-wb-setting-badge-syntax');
      b.dataset['part'] = 'provenance';
      b.textContent = prov.label;
      titleLine.append(b);
    }

    if (field.pendingRestart) {
      const rb = doc.createElement('imp-badge') as ImpBadge;
      rb.size = 'sm';
      rb.tone = 'warn';
      rb.dataset['part'] = 'restart-badge';
      rb.textContent = 'Restart required';
      titleLine.append(rb);
    } else if (field.reload === 'restart') {
      const rb = doc.createElement('imp-badge') as ImpBadge;
      rb.size = 'sm';
      rb.tone = 'neutral';
      rb.classList.add('imp-wb-setting-badge-literal');
      rb.dataset['part'] = 'reload-mode';
      rb.textContent = 'On restart';
      titleLine.append(rb);
    }

    if (field.owner.groupKind) {
      const gb = doc.createElement('imp-badge') as ImpBadge;
      gb.size = 'sm';
      const gk = field.owner.groupKind;
      gb.tone = gk === 'policy' ? 'warn' : (gk === 'adapter' ? 'info' : (gk === 'capability' ? 'ok' : 'neutral'));
      if (gk === 'observer') gb.classList.add('imp-wb-setting-badge-syntax');
      gb.textContent = GROUP_KIND_LABELS[gk] ?? gk;
      titleLine.append(gb);
    }
    if (field.owner.pinned) {
      const pb = doc.createElement('imp-badge') as ImpBadge;
      pb.size = 'sm';
      pb.tone = 'info';
      pb.textContent = 'Pinned';
      titleLine.append(pb);
    }

    const keyBtn = doc.createElement('button');
    keyBtn.type = 'button';
    keyBtn.className = 'imp-wb-setting-key';
    keyBtn.textContent = field.path;
    keyBtn.setAttribute('aria-label', `Copy key ${field.path}`);
    keyBtn.addEventListener('click', () => {
      void copyText(field.path).then((ok) => {
        if (ok) toast({ title: `Copied ${field.path}`, tone: 'neutral', durationMs: 1800, document: doc });
      });
    });

    info.append(titleLine, keyBtn);

    if (field.description) {
      const desc = doc.createElement('p');
      desc.className = 'imp-wb-setting-desc';
      desc.textContent = field.description;
      info.append(desc);
    }

    if (field.modified && field.control !== 'secret') {
      const def = doc.createElement('p');
      def.className = 'imp-wb-setting-default';
      def.textContent = `Default: ${formatDefaultValue(field.defaultValue, field.control)}`;
      info.append(def);
    }

    const err = fieldErrors.get(field.path);
    if (err) {
      const errEl = doc.createElement('p');
      errEl.className = 'imp-wb-setting-err';
      errEl.setAttribute('role', 'alert');
      errEl.textContent = err;
      info.append(errEl);
    }

    row.append(info, buildControl(field));
    return row;
  };

  // ── Paired Devices controller (gated on /api/hello auth.device_tokens, preserveDom) ──

  const hasDeviceApi =
    typeof opts.api.getHello === 'function' && typeof opts.api.listDevices === 'function';

  type HelloState = 'unknown' | 'enabled' | 'disabled' | 'error';
  interface DeviceRowNodes {
    device: PairedDeviceSummary;
    readonly row: HTMLDivElement;
    readonly labelEl: HTMLSpanElement;
    readonly scopeBadge: ImpBadge;
    readonly currentBadge: ImpBadge;
    readonly revokedBadge: ImpBadge;
    readonly platformEl: HTMLSpanElement;
    readonly principalEl: HTMLSpanElement;
    readonly idEl: HTMLSpanElement;
    readonly createdTime: HTMLTimeElement;
    readonly lastSeenTime: HTMLTimeElement;
    readonly revokedWrap: HTMLSpanElement;
    readonly revokedTime: HTMLTimeElement;
    readonly revokedReasonText: Text;
    readonly revokeBtn: ImpButton;
    readonly revokeBtnLabel: Text;
  }
  interface ActivePairingSecret {
    readonly pairingId: string;
    readonly code: string;
    readonly qrUri: string | null;
    readonly scope: DeviceScope;
    readonly principal: string;
    readonly deadlineMs: number;
    readonly serverStartedAtMs: number | null;
    readonly knownDeviceIds: ReadonlySet<string>;
  }
  interface PairDialogNodes {
    readonly body: HTMLDivElement;
    readonly status: ImpCallout;
    readonly statusText: HTMLSpanElement;
    readonly form: HTMLDivElement;
    readonly scopeSelect: ImpSelect;
    readonly labelInput: ImpInput;
    readonly startBtn: ImpButton;
    readonly offer: HTMLDivElement;
    readonly offerScopeBadge: ImpBadge;
    readonly offerLabelEl: HTMLSpanElement;
    readonly countdownEl: HTMLSpanElement;
    readonly qrWrap: HTMLDivElement;
    readonly qrFallbackHint: HTMLParagraphElement;
    readonly codeEl: HTMLElement;
    readonly uriRow: HTMLDivElement;
    readonly uriEl: HTMLElement;
    readonly checkBtn: ImpButton;
    readonly endedActions: HTMLDivElement;
    readonly newCodeBtn: ImpButton;
    qrPath: SVGPathElement | null;
    starting: boolean;
  }

  let helloState: HelloState = 'unknown';
  let helloError: string | null = null;
  let helloOffline = false;
  let devices: PairedDeviceSummary[] = [];
  let devicesLoaded = false;
  let devicesBusy = false;
  let devicesError: string | null = null;
  let devicesErrorOffline = false;
  let devicesActionError: string | null = null;
  let pairForbidden = false;
  let selfRevoked = false;
  let devicesReqGen = 0;
  let devicesFetchAc: AbortController | null = null;
  let lastFilteredCount = -1;
  const revokingIds = new Set<string>();
  const deviceRows = new Map<string, DeviceRowNodes>();

  let pairDialog: ImpDialog | null = null;
  let pairUi: PairDialogNodes | null = null;
  let activePairing: ActivePairingSecret | null = null;
  let pairStartAc: AbortController | null = null;
  let pairReqGen = 0;
  let pairTickTimer: ReturnType<typeof setInterval> | null = null;
  let pairPollTimer: ReturnType<typeof setInterval> | null = null;
  let suppressPairFocusRestore = false;

  const isDeviceAuthConfigured = (): boolean => {
    const snap = opts.snapshot.peek();
    return snap !== null && findSettingField(snap, DEVICE_AUTH_PATH)?.effectiveValue === true;
  };

  const isDevicesSectionEligible = (): boolean => {
    if (!hasDeviceApi) return false;
    if (helloState === 'enabled') return true;
    return isDeviceAuthConfigured() && (helloState === 'disabled' || helloState === 'error');
  };

  const isDevicesSectionVisible = (): boolean =>
    isDevicesSectionEligible() &&
    matchesPairedDevicesFilter(
      opts.query.peek(),
      opts.modifiedOnly.peek(),
      opts.section.peek(),
      devices,
    );

  const canStartPairingNow = (): boolean =>
    helloState === 'enabled' &&
    devicesLoaded &&
    !isReadOnlyDeviceCaller(devices) &&
    !pairForbidden &&
    !selfRevoked &&
    typeof opts.api.startPairing === 'function';

  const setTextIfChanged = (el: { textContent: string | null }, next: string): void => {
    if (el.textContent !== next) el.textContent = next;
  };

  const syncTimeEl = (el: HTMLTimeElement, ms: number | null): void => {
    const valid = ms !== null && Number.isFinite(ms) && ms > 0 ? ms : null;
    setTextIfChanged(el, formatDate(valid, { style: 'medium' }));
    if (valid !== null) {
      const iso = formatDate(valid, { style: 'iso' });
      if (el.getAttribute('datetime') !== iso) el.setAttribute('datetime', iso);
      if (el.getAttribute('title') !== iso) el.setAttribute('title', iso);
    } else {
      el.removeAttribute('datetime');
      el.removeAttribute('title');
    }
  };

  const setPairStatus = (
    ui: PairDialogNodes,
    tone: ImpCallout['tone'],
    title: string,
    message: string,
  ): void => {
    ui.status.tone = tone;
    ui.status.title = title;
    setTextIfChanged(ui.statusText, message);
    ui.status.hidden = false;
  };

  const clearPairTimers = (): void => {
    if (pairTickTimer !== null) {
      clearInterval(pairTickTimer);
      pairTickTimer = null;
    }
    if (pairPollTimer !== null) {
      clearInterval(pairPollTimer);
      pairPollTimer = null;
    }
  };

  const wipePairingSecret = (): void => {
    pairReqGen++;
    pairStartAc?.abort();
    pairStartAc = null;
    clearPairTimers();
    activePairing = null;
    if (pairUi) {
      pairUi.starting = false;
      pairUi.startBtn.loading = false;
      pairUi.codeEl.textContent = '';
      pairUi.uriEl.textContent = '';
      pairUi.uriRow.hidden = true;
      if (pairUi.qrPath) {
        pairUi.qrPath.setAttribute('d', '');
        pairUi.qrPath = null;
      }
      pairUi.qrWrap.replaceChildren();
      pairUi.qrWrap.hidden = true;
      pairUi.qrFallbackHint.textContent = '';
      pairUi.qrFallbackHint.hidden = true;
      pairUi.countdownEl.textContent = '';
      pairUi.countdownEl.dataset['urgent'] = 'false';
      pairUi.offerLabelEl.textContent = '';
      pairUi.offerLabelEl.hidden = true;
      pairUi.offer.hidden = true;
    }
  };

  const teardownPairingDialog = (restoreFocus: boolean): void => {
    wipePairingSecret();
    const dlg = pairDialog;
    if (!dlg) return;
    pairDialog = null;
    pairUi = null;
    dlg.remove();
    if (restoreFocus && !opts.signal.aborted) {
      const target = !pairDeviceBtn.hidden && !pairDeviceBtn.disabled
        ? pairDeviceBtn
        : (!devicesEmptyPairBtn.hidden && !devicesEmptyPairBtn.disabled ? devicesEmptyPairBtn : null);
      target?.focus?.();
    }
  };

  const closePairingDialog = (restoreFocus = false): void => {
    wipePairingSecret();
    const dlg = pairDialog;
    if (!dlg) return;
    const prevSuppress = suppressPairFocusRestore;
    if (!restoreFocus) suppressPairFocusRestore = true;
    try {
      if (dlg.open && typeof dlg.close === 'function') dlg.close();
    } finally {
      suppressPairFocusRestore = prevSuppress;
    }
    if (pairDialog === dlg) teardownPairingDialog(restoreFocus);
  };

  const syncPairDialogControls = (): void => {
    if (!pairUi) return;
    const offline = isOfflineNow();
    const canPair = canStartPairingNow();
    pairUi.startBtn.disabled = pairUi.starting || offline || !canPair;
    pairUi.startBtn.title = offline ? UNAVAILABLE_OFFLINE : '';
    pairUi.scopeSelect.disabled = pairUi.starting;
    pairUi.labelInput.disabled = pairUi.starting;
    pairUi.checkBtn.disabled = offline || devicesBusy;
    pairUi.checkBtn.title = offline ? UNAVAILABLE_OFFLINE : '';
    pairUi.newCodeBtn.hidden = !canPair;
    pairUi.newCodeBtn.disabled = offline || !canPair;
    pairUi.newCodeBtn.title = offline ? UNAVAILABLE_OFFLINE : '';
  };

  const finishPairingOffer = (
    state: 'expired' | 'consumed',
    tone: ImpCallout['tone'],
    title: string,
    message: string,
  ): void => {
    const ui = pairUi;
    wipePairingSecret();
    if (!ui) return;
    ui.body.dataset['pairState'] = state;
    ui.form.hidden = true;
    ui.endedActions.hidden = false;
    setPairStatus(ui, tone, title, message);
    syncPairDialogControls();
  };

  const updatePairingCountdown = (): void => {
    if (!activePairing || !pairUi) return;
    const remaining = activePairing.deadlineMs - Date.now();
    if (remaining <= 0) {
      finishPairingOffer(
        'expired',
        'warning',
        'Pairing code expired',
        'This one-time pairing code expired and was cleared. Generate a new code to pair a device.',
      );
      return;
    }
    setTextIfChanged(pairUi.countdownEl, `Expires in ${formatPairingCountdown(remaining)}`);
    pairUi.countdownEl.dataset['urgent'] = remaining <= PAIR_URGENT_MS ? 'true' : 'false';
  };

  const setDevicesNotice = (
    spec: { readonly tone: ImpCallout['tone']; readonly title: string; readonly message: string } | null,
  ): void => {
    if (!spec) {
      devicesNotice.hidden = true;
      setTextIfChanged(devicesNoticeText, '');
      return;
    }
    devicesNotice.tone = spec.tone;
    devicesNotice.title = spec.title;
    setTextIfChanged(devicesNoticeText, spec.message);
    devicesNotice.hidden = false;
  };

  const setDevicesState = (
    spec: {
      readonly kind: ImpStateCard['kind'];
      readonly title: string;
      readonly description: string;
      readonly showRetry: boolean;
      readonly showPair: boolean;
      readonly pairDisabled: boolean;
    } | null,
  ): void => {
    if (!spec) {
      devicesStateCard.hidden = true;
      devicesRetryBtn.hidden = true;
      devicesEmptyPairBtn.hidden = true;
      return;
    }
    devicesStateCard.kind = spec.kind;
    devicesStateCard.title = spec.title;
    devicesStateCard.description = spec.description;
    devicesRetryBtn.hidden = !spec.showRetry;
    devicesEmptyPairBtn.hidden = !spec.showPair;
    devicesEmptyPairBtn.disabled = spec.pairDisabled;
    devicesEmptyPairBtn.title = isOfflineNow() ? UNAVAILABLE_OFFLINE : '';
    devicesStateActions.hidden = !spec.showRetry && !spec.showPair;
    devicesStateCard.hidden = false;
  };

  const createDeviceRow = (initial: PairedDeviceSummary): DeviceRowNodes => {
    const row = doc.createElement('div');
    row.className = 'imp-wb-device-row';
    row.dataset['deviceId'] = initial.device_id;

    const info = doc.createElement('div');
    info.className = 'imp-wb-setting-info';

    const titleLine = doc.createElement('div');
    titleLine.className = 'imp-wb-setting-title-line';
    const labelEl = doc.createElement('span');
    labelEl.className = 'imp-wb-setting-title';
    labelEl.dataset['part'] = 'device-label';
    const scopeBadge = doc.createElement('imp-badge') as ImpBadge;
    scopeBadge.size = 'sm';
    scopeBadge.dataset['part'] = 'device-scope';
    const currentBadge = doc.createElement('imp-badge') as ImpBadge;
    currentBadge.size = 'sm';
    currentBadge.tone = 'ok';
    currentBadge.dataset['part'] = 'device-current';
    currentBadge.textContent = 'This device';
    currentBadge.hidden = true;
    const revokedBadge = doc.createElement('imp-badge') as ImpBadge;
    revokedBadge.size = 'sm';
    revokedBadge.tone = 'danger';
    revokedBadge.dataset['part'] = 'device-revoked';
    revokedBadge.textContent = 'Revoked';
    revokedBadge.hidden = true;
    titleLine.append(labelEl, scopeBadge, currentBadge, revokedBadge);

    const metaEl = doc.createElement('div');
    metaEl.className = 'imp-wb-device-meta';
    metaEl.dataset['part'] = 'device-meta';
    const platformEl = doc.createElement('span');
    platformEl.dataset['part'] = 'device-platform';
    const principalEl = doc.createElement('span');
    principalEl.dataset['part'] = 'device-principal';
    const idEl = doc.createElement('span');
    idEl.className = 'imp-wb-device-id';
    idEl.dataset['part'] = 'device-id';
    metaEl.append(platformEl, principalEl, idEl);

    const timesEl = doc.createElement('div');
    timesEl.className = 'imp-wb-device-times';
    timesEl.dataset['part'] = 'device-times';
    const createdWrap = doc.createElement('span');
    createdWrap.dataset['part'] = 'device-created';
    const createdTime = doc.createElement('time');
    createdWrap.append(doc.createTextNode('Paired '), createdTime);
    const lastSeenWrap = doc.createElement('span');
    lastSeenWrap.dataset['part'] = 'device-last-seen';
    const lastSeenTime = doc.createElement('time');
    lastSeenWrap.append(doc.createTextNode('Last seen '), lastSeenTime);
    const revokedWrap = doc.createElement('span');
    revokedWrap.dataset['part'] = 'device-revoked-at';
    revokedWrap.hidden = true;
    const revokedTime = doc.createElement('time');
    const revokedReasonText = doc.createTextNode('');
    revokedWrap.append(doc.createTextNode('Revoked '), revokedTime, revokedReasonText);
    timesEl.append(createdWrap, lastSeenWrap, revokedWrap);

    info.append(titleLine, metaEl, timesEl);

    const actions = doc.createElement('div');
    actions.className = 'imp-wb-device-actions';
    const revokeBtn = doc.createElement('imp-button') as ImpButton;
    revokeBtn.size = 'sm';
    revokeBtn.variant = 'secondary';
    revokeBtn.tone = 'danger';
    revokeBtn.dataset['action'] = 'revoke-device';
    const revokeBtnLabel = doc.createTextNode('Revoke');
    revokeBtn.append(revokeBtnLabel);
    actions.append(revokeBtn);

    row.append(info, actions);

    const entry: DeviceRowNodes = {
      device: initial,
      row,
      labelEl,
      scopeBadge,
      currentBadge,
      revokedBadge,
      platformEl,
      principalEl,
      idEl,
      createdTime,
      lastSeenTime,
      revokedWrap,
      revokedTime,
      revokedReasonText,
      revokeBtn,
      revokeBtnLabel,
    };
    revokeBtn.addEventListener('click', () => {
      void handleRevokeDevice(entry.device);
    }, { signal: opts.signal });
    return entry;
  };

  const reconcileDeviceRows = (
    sorted: readonly PairedDeviceSummary[],
    callerReadOnly: boolean,
    offline: boolean,
  ): void => {
    const keep = new Set<string>();
    for (const d of sorted) keep.add(d.device_id);
    for (const [id, entry] of deviceRows) {
      if (!keep.has(id)) {
        entry.row.remove();
        deviceRows.delete(id);
      }
    }
    const hasRevokeApi = typeof opts.api.revokeDevice === 'function';
    for (let i = 0; i < sorted.length; i++) {
      const d = sorted[i]!;
      let entry = deviceRows.get(d.device_id);
      if (!entry) {
        entry = createDeviceRow(d);
        deviceRows.set(d.device_id, entry);
      }
      entry.device = d;
      const scope = primaryDeviceScope(d.scopes);
      const isRevoked = d.revoked_at_ms !== null;
      entry.row.dataset['current'] = d.current ? 'true' : 'false';
      entry.row.dataset['revoked'] = isRevoked ? 'true' : 'false';
      entry.row.dataset['scope'] = scope;

      setTextIfChanged(entry.labelEl, d.label);
      entry.scopeBadge.tone = scope === 'owner' ? 'accent' : 'info';
      setTextIfChanged(entry.scopeBadge, scope);
      entry.currentBadge.hidden = !d.current;
      entry.revokedBadge.hidden = !isRevoked;

      const plat = formatDevicePlatform(d.platform, d.app_version);
      setTextIfChanged(entry.platformEl, plat);
      entry.platformEl.hidden = plat.length === 0;
      setTextIfChanged(entry.principalEl, d.principal);
      entry.principalEl.hidden = d.principal.length === 0;
      setTextIfChanged(entry.idEl, d.device_id);

      syncTimeEl(entry.createdTime, d.created_at_ms);
      syncTimeEl(entry.lastSeenTime, d.last_seen_ms);
      entry.revokedWrap.hidden = !isRevoked;
      if (isRevoked) {
        syncTimeEl(entry.revokedTime, d.revoked_at_ms);
        const reason = formatRevokeReason(d.revoke_reason);
        const suffix = reason ? ` (${reason})` : '';
        if (entry.revokedReasonText.data !== suffix) entry.revokedReasonText.data = suffix;
      }

      const canRevoke = hasRevokeApi && canRevokePairedDevice(d, callerReadOnly);
      const isRevoking = revokingIds.has(d.device_id);
      const btnText = d.current ? 'Revoke this device' : 'Revoke';
      if (entry.revokeBtnLabel.data !== btnText) entry.revokeBtnLabel.data = btnText;
      const aria = d.current ? 'Revoke this device' : `Revoke ${d.label}`;
      if (entry.revokeBtn.getAttribute('aria-label') !== aria) {
        entry.revokeBtn.setAttribute('aria-label', aria);
      }
      entry.revokeBtn.hidden = !canRevoke;
      entry.revokeBtn.loading = isRevoking;
      entry.revokeBtn.disabled = !canRevoke || isRevoking || offline || selfRevoked;
      entry.revokeBtn.title = offline ? UNAVAILABLE_OFFLINE : '';

      const curAt = devicesList.children[i] ?? null;
      if (curAt !== entry.row) {
        devicesList.insertBefore(entry.row, curAt);
      }
    }
  };

  const renderDevices = (syncEmptyContent = true): void => {
    const prevVisible = !devicesSection.hidden;
    const visible = isDevicesSectionVisible();
    if (visible) ensureDevicesDom();
    devicesSection.hidden = !visible;
    const offline = isOfflineNow();
    const callerReadOnly = isReadOnlyDeviceCaller(devices);
    const canPair = canStartPairingNow();

    syncPairDialogControls();

    if (helloState !== 'enabled') {
      devicesActions.hidden = true;
      pairDeviceBtn.hidden = true;
      devicesLoading.hidden = true;
      devicesList.hidden = true;
      if (helloState === 'disabled' && isDeviceAuthConfigured()) {
        setDevicesState(null);
        setDevicesNotice({
          tone: 'info',
          title: 'Restart required for device pairing',
          message: 'ui.device_auth is enabled in configuration, but this server is not advertising auth.device_tokens yet. Restart the server to pair devices.',
        });
      } else if (helloState === 'error' && isDeviceAuthConfigured()) {
        setDevicesNotice(null);
        const showOff = offline || helloOffline;
        setDevicesState({
          kind: showOff ? 'offline' : 'error',
          title: showOff ? 'Offline' : 'Could not check device auth',
          description: showOff
            ? 'Reconnect to check server pairing capabilities and load paired devices.'
            : (helloError ?? 'Unable to reach /api/hello.'),
          showRetry: true,
          showPair: false,
          pairDisabled: true,
        });
      } else {
        setDevicesNotice(null);
        setDevicesState(null);
      }
    } else {
      devicesActions.hidden = false;
      refreshDevicesBtn.hidden = selfRevoked;
      refreshDevicesBtn.loading = devicesBusy;
      refreshDevicesBtn.disabled = devicesBusy || offline || selfRevoked;
      refreshDevicesBtn.title = offline ? UNAVAILABLE_OFFLINE : '';
      pairDeviceBtn.hidden = !canPair || (devicesLoaded && devices.length === 0);
      pairDeviceBtn.disabled = !canPair || offline;
      pairDeviceBtn.title = offline ? UNAVAILABLE_OFFLINE : '';

      if (!devicesLoaded) {
        devicesList.hidden = true;
        setDevicesNotice(null);
        if (devicesBusy) {
          devicesLoading.hidden = false;
          setDevicesState(null);
        } else if (offline || devicesErrorOffline) {
          devicesLoading.hidden = true;
          setDevicesState({
            kind: 'offline',
            title: 'Offline',
            description: 'Reconnect to load paired devices.',
            showRetry: true,
            showPair: false,
            pairDisabled: true,
          });
        } else if (devicesError) {
          devicesLoading.hidden = true;
          setDevicesState({
            kind: 'error',
            title: 'Could not load paired devices',
            description: devicesError,
            showRetry: true,
            showPair: false,
            pairDisabled: true,
          });
        } else {
          devicesLoading.hidden = false;
          setDevicesState(null);
        }
      } else {
        devicesLoading.hidden = true;
        const sorted = sortPairedDevices(devices);
        const allRevoked = sorted.length > 0 && sorted.every((d) => d.revoked_at_ms !== null);

        if (selfRevoked) {
          setDevicesNotice({
            tone: 'warning',
            title: 'This device was revoked',
            message: 'Your session and device tokens were invalidated. Pair again or sign in to continue.',
          });
        } else if (devicesActionError) {
          setDevicesNotice({
            tone: 'danger',
            title: 'Device action failed',
            message: devicesActionError,
          });
        } else if (offline || devicesErrorOffline) {
          setDevicesNotice({
            tone: 'warning',
            title: 'Offline',
            message: 'Pairing and revocation are unavailable while offline. Showing the last loaded device list.',
          });
        } else if (devicesError) {
          setDevicesNotice({
            tone: 'danger',
            title: 'Could not refresh paired devices',
            message: devicesError,
          });
        } else if (callerReadOnly) {
          setDevicesNotice({
            tone: 'info',
            title: 'Read-only device session',
            message: 'This device can view and revoke only itself; owner scope is required to pair new devices.',
          });
        } else if (allRevoked) {
          setDevicesNotice({
            tone: 'info',
            title: 'No active paired devices',
            message: 'All listed devices have been revoked.',
          });
        } else {
          setDevicesNotice(null);
        }

        if (sorted.length === 0) {
          reconcileDeviceRows(sorted, callerReadOnly, offline);
          devicesList.hidden = true;
          setDevicesState({
            kind: 'empty',
            title: 'No paired devices',
            description: canPair
              ? 'Pair a mobile companion device using a one-time QR code or 8-character code.'
              : 'No paired devices are registered for this session.',
            showRetry: false,
            showPair: canPair,
            pairDisabled: offline,
          });
        } else {
          setDevicesState(null);
          reconcileDeviceRows(sorted, callerReadOnly, offline);
          devicesList.hidden = false;
        }
      }
    }

    if (syncEmptyContent && prevVisible !== visible && lastFilteredCount === 0 && opts.snapshot.peek() !== null) {
      render();
    }
    searchVersion.value = searchVersion.peek() + 1;
  };

  const refreshDevices = async (
    refreshOpts?: { readonly reprobe?: boolean; readonly silent?: boolean },
  ): Promise<void> => {
    if (!hasDeviceApi || opts.signal.aborted || selfRevoked) return;
    const needProbe =
      refreshOpts?.reprobe === true || helloState === 'unknown' || helloState === 'error';
    if (!needProbe && helloState !== 'enabled') return;

    if (isOfflineNow()) {
      if (helloState === 'unknown' || helloState === 'error') {
        helloState = 'error';
        helloOffline = true;
        helloError = 'Offline';
      } else {
        devicesErrorOffline = true;
      }
      renderDevices();
      return;
    }

    devicesFetchAc?.abort();
    const ac = new AbortController();
    devicesFetchAc = ac;
    const onOuterAbort = (): void => ac.abort();
    opts.signal.addEventListener('abort', onOuterAbort, { once: true });
    const gen = ++devicesReqGen;
    if (!refreshOpts?.silent) {
      devicesBusy = true;
      renderDevices();
    }

    try {
      if (needProbe) {
        try {
          const hello = await opts.api.getHello!(ac.signal);
          if (opts.signal.aborted || gen !== devicesReqGen) return;
          helloError = null;
          helloOffline = false;
          if (!hasDeviceAuthCapability(hello)) {
            helloState = 'disabled';
            devices = [];
            devicesLoaded = false;
            devicesError = null;
            devicesErrorOffline = false;
            closePairingDialog(false);
            return;
          }
          helloState = 'enabled';
        } catch (err) {
          if (opts.signal.aborted || gen !== devicesReqGen || isAbortError(err)) return;
          const off = isOfflineNow() || isNetworkError(err);
          if (helloState === 'enabled') {
            devicesErrorOffline = off;
            devicesError = off ? null : errorMessage(err, 'Unable to reach /api/hello.');
          } else {
            helloState = 'error';
            helloOffline = off;
            helloError = errorMessage(err, 'Unable to reach /api/hello.');
          }
          return;
        }
      }

      if (!refreshOpts?.silent && !devicesLoaded) renderDevices();
      const next = await opts.api.listDevices!(ac.signal);
      if (opts.signal.aborted || gen !== devicesReqGen) return;
      devices = [...next];
      devicesLoaded = true;
      devicesError = null;
      devicesErrorOffline = false;
      const cur = devices.find((d) => d.current);
      if (cur?.scopes.includes('owner')) pairForbidden = false;

      if (isReadOnlyDeviceCaller(devices)) {
        closePairingDialog(false);
      } else if (activePairing) {
        const matched = findConsumedPairingDevice(
          devices,
          activePairing.knownDeviceIds,
          activePairing.scope,
          activePairing.principal,
          activePairing.serverStartedAtMs,
        );
        if (matched) {
          finishPairingOffer(
            'consumed',
            'success',
            'Device paired',
            `"${matched.label}" is now paired. The one-time pairing code has been used and cleared.`,
          );
        }
      }
    } catch (err) {
      if (opts.signal.aborted || gen !== devicesReqGen || isAbortError(err)) return;
      const status = httpErrorStatus(err);
      if (status === 404) {
        helloState = 'disabled';
        devices = [];
        devicesLoaded = false;
        devicesError = null;
        devicesErrorOffline = false;
        closePairingDialog(false);
        return;
      }
      const off = isOfflineNow() || isNetworkError(err);
      devicesErrorOffline = off;
      devicesError = off ? null : errorMessage(err, 'Unable to load paired devices.');
    } finally {
      opts.signal.removeEventListener('abort', onOuterAbort);
      if (gen === devicesReqGen) {
        devicesFetchAc = null;
        devicesBusy = false;
        if (!opts.signal.aborted) renderDevices();
      }
    }
  };

  const handleRevokeDevice = async (device: PairedDeviceSummary): Promise<void> => {
    if (
      opts.signal.aborted ||
      selfRevoked ||
      isOfflineNow() ||
      typeof opts.api.revokeDevice !== 'function' ||
      revokingIds.has(device.device_id) ||
      !canRevokePairedDevice(device, isReadOnlyDeviceCaller(devices))
    ) {
      return;
    }
    const isSelf = device.current;
    const confirmed = await askOneWayConfirm(
      isSelf ? 'Revoke this device?' : `Revoke "${device.label}"?`,
      isSelf
        ? `Immediately revokes "${device.label}" (${device.device_id}) and ends your current session, access tokens, and refresh token. You will need a new pairing code to reconnect.`
        : `Immediately invalidates all active tokens and sessions for "${device.label}" (${device.device_id}). This cannot be undone; the device must be paired again to reconnect.`,
      isSelf ? 'Revoke this device' : 'Revoke device',
      'danger',
    );
    if (!confirmed || opts.signal.aborted || isOfflineNow()) return;

    revokingIds.add(device.device_id);
    devicesActionError = null;
    renderDevices();
    const wt = workingToasts.open(isSelf ? 'Revoking this device\u2026' : `Revoking ${device.label}\u2026`);
    try {
      const res = await opts.api.revokeDevice(device.device_id, opts.signal);
      if (opts.signal.aborted) {
        workingToasts.dismiss(wt);
        return;
      }
      const now = Date.now();
      devices = devices.map((d) =>
        d.device_id === device.device_id && d.revoked_at_ms === null
          ? { ...d, revoked_at_ms: now, revoke_reason: 'revoked' }
          : d,
      );
      if (isSelf) {
        selfRevoked = true;
        closePairingDialog(false);
        workingToasts.settle(wt, { title: 'Revoked this device', tone: 'warn', durationMs: 2600 });
      } else {
        workingToasts.settle(wt, {
          title: res.already_revoked ? 'Device was already revoked' : `Revoked ${device.label}`,
          tone: 'neutral',
          durationMs: 2200,
        });
        await refreshDevices({ silent: true });
      }
    } catch (err) {
      if (opts.signal.aborted || isAbortError(err)) {
        workingToasts.dismiss(wt);
        return;
      }
      const status = httpErrorStatus(err);
      if (status === 404) {
        devicesActionError = 'Device was not found; refreshing paired devices.';
        workingToasts.settle(wt, { title: 'Device not found', description: devicesActionError, tone: 'warn', durationMs: 4000 });
        await refreshDevices({ silent: true });
      } else if (isOfflineNow() || isNetworkError(err)) {
        devicesActionError = 'Unable to revoke device while offline.';
        workingToasts.settle(wt, { title: devicesActionError, tone: 'warn', durationMs: 4000 });
      } else {
        devicesActionError = errorMessage(err, 'Could not revoke device.');
        workingToasts.settle(wt, { title: 'Could not revoke device', description: devicesActionError, tone: 'danger', durationMs: 5000 });
      }
    } finally {
      revokingIds.delete(device.device_id);
      if (!opts.signal.aborted) renderDevices();
    }
  };

  const renderPairingQr = (ui: PairDialogNodes, qrUri: string | null): void => {
    ui.qrWrap.replaceChildren();
    ui.qrPath = null;
    if (!qrUri) {
      ui.qrWrap.hidden = true;
      ui.qrFallbackHint.textContent =
        'No pairing URI was returned by the server. Enter the server URL and 8-character code manually.';
      ui.qrFallbackHint.hidden = false;
      return;
    }
    const qr = encodeQrMatrix(qrUri);
    if (!qr) {
      ui.qrWrap.hidden = true;
      ui.qrFallbackHint.textContent =
        'Pairing URI is too long for a QR code. Copy the URI or enter the 8-character code below.';
      ui.qrFallbackHint.hidden = false;
      return;
    }
    const quiet = 4;
    const dim = qr.size + quiet * 2;
    const svg = doc.createElementNS(LOGO_SVG_NS, 'svg');
    svg.setAttribute('viewBox', `0 0 ${dim} ${dim}`);
    svg.setAttribute('role', 'img');
    svg.setAttribute('aria-label', 'One-time device pairing QR code');
    svg.setAttribute('shape-rendering', 'crispEdges');
    const bg = doc.createElementNS(LOGO_SVG_NS, 'rect');
    bg.setAttribute('width', String(dim));
    bg.setAttribute('height', String(dim));
    bg.setAttribute('fill', 'var(--imp-surface-2)');
    const path = doc.createElementNS(LOGO_SVG_NS, 'path');
    path.setAttribute('d', qrMatrixToSvgPath(qr, quiet));
    path.setAttribute('fill', 'currentColor');
    svg.append(bg, path);
    ui.qrPath = path;
    ui.qrWrap.append(svg);
    ui.qrWrap.hidden = false;
    ui.qrFallbackHint.textContent = '';
    ui.qrFallbackHint.hidden = true;
  };

  const submitStartPairing = async (): Promise<void> => {
    const ui = pairUi;
    if (!ui || ui.starting || opts.signal.aborted || typeof opts.api.startPairing !== 'function') return;
    if (isOfflineNow()) {
      setPairStatus(ui, 'warning', 'Offline', 'Reconnect to generate a pairing code.');
      return;
    }
    if (!canStartPairingNow()) {
      setPairStatus(ui, 'danger', 'Permission denied', 'Owner scope is required to pair a device.');
      return;
    }
    const scope: DeviceScope = ui.scopeSelect.value === 'read_only' ? 'read_only' : 'owner';
    const label = ui.labelInput.value.trim();
    if (label.length > PAIR_LABEL_MAX_CHARS || LOGO_CTRL_RE.test(label)) {
      setPairStatus(
        ui,
        'danger',
        'Invalid device label',
        `Label must be at most ${PAIR_LABEL_MAX_CHARS} characters without control characters.`,
      );
      return;
    }

    wipePairingSecret();
    ui.status.hidden = true;
    ui.starting = true;
    ui.startBtn.loading = true;
    ui.body.dataset['pairState'] = 'starting';
    syncPairDialogControls();

    const ac = new AbortController();
    pairStartAc = ac;
    const gen = pairReqGen;
    const knownDeviceIds = new Set(devices.map((d) => d.device_id));

    try {
      const offer = await opts.api.startPairing(
        { scope, ...(label ? { label } : {}) },
        ac.signal,
      );
      if (opts.signal.aborted || pairUi !== ui || gen !== pairReqGen) return;
      pairStartAc = null;
      ui.starting = false;
      ui.startBtn.loading = false;

      const now = Date.now();
      const deadlineMs = computePairingDeadlineMs(offer, now);
      if (deadlineMs <= now) {
        finishPairingOffer(
          'expired',
          'warning',
          'Pairing code expired',
          'The returned pairing code was already expired and was not displayed. Generate a new code.',
        );
        return;
      }

      const offerScope = offer.scopes.length > 0 ? primaryDeviceScope(offer.scopes) : scope;
      const code = formatPairingCode(offer.code);
      const qrUri = sanitizePairUri(offer.qr_uri);
      const serverStartedAtMs =
        Number.isFinite(offer.expires_at_ms) && Number.isFinite(offer.expires_in)
          ? offer.expires_at_ms - Math.round(offer.expires_in * 1000)
          : null;
      activePairing = {
        pairingId: offer.pairing_id,
        code,
        qrUri,
        scope: offerScope,
        principal: offer.principal,
        deadlineMs,
        serverStartedAtMs,
        knownDeviceIds,
      };

      ui.offerScopeBadge.tone = offerScope === 'owner' ? 'accent' : 'info';
      ui.offerScopeBadge.textContent = offerScope;
      const shownLabel = offer.label ?? (label || null);
      ui.offerLabelEl.textContent = shownLabel ?? '';
      ui.offerLabelEl.hidden = !shownLabel;
      ui.codeEl.textContent = code;
      if (qrUri) {
        ui.uriEl.textContent = qrUri;
        ui.uriRow.hidden = false;
      } else {
        ui.uriEl.textContent = '';
        ui.uriRow.hidden = true;
      }
      renderPairingQr(ui, qrUri);

      ui.form.hidden = true;
      ui.endedActions.hidden = true;
      ui.offer.hidden = false;
      ui.body.dataset['pairState'] = 'active';
      updatePairingCountdown();
      if (activePairing) {
        pairTickTimer = setInterval(updatePairingCountdown, 1000);
        pairPollTimer = setInterval(() => {
          if (!opts.signal.aborted && activePairing && !isOfflineNow()) {
            void refreshDevices({ silent: true });
          }
        }, PAIR_POLL_INTERVAL_MS);
      }
      syncPairDialogControls();
    } catch (err) {
      if (opts.signal.aborted || pairUi !== ui || gen !== pairReqGen || isAbortError(err)) return;
      pairStartAc = null;
      ui.starting = false;
      ui.startBtn.loading = false;
      ui.body.dataset['pairState'] = 'form';
      const status = httpErrorStatus(err);
      if (status === 403) {
        pairForbidden = true;
        setPairStatus(ui, 'danger', 'Permission denied', errorMessage(err, 'Owner scope is required to start pairing.'));
        renderDevices();
      } else if (status === 404) {
        helloState = 'disabled';
        closePairingDialog(false);
        renderDevices();
      } else if (isOfflineNow() || isNetworkError(err)) {
        setPairStatus(ui, 'warning', 'Offline', 'Reconnect to generate a pairing code.');
      } else {
        setPairStatus(ui, 'danger', 'Could not start pairing', errorMessage(err, 'Pairing request failed.'));
      }
      syncPairDialogControls();
    }
  };

  const openPairingDialog = (): void => {
    if (opts.signal.aborted || pairDialog?.open || !canStartPairingNow() || isOfflineNow()) return;
    const dlg = doc.createElement('imp-dialog') as ImpDialog;
    dlg.id = 'workbench-settings-pair-dialog';
    dlg.title = 'Pair a device';
    dlg.description = 'Generate a single-use pairing code and QR URI. Secrets are never stored in this browser.';
    dlg.size = 'md';

    const pairBody = doc.createElement('div');
    pairBody.className = 'imp-wb-pair-body';
    pairBody.dataset['part'] = 'pair-body';
    pairBody.dataset['pairState'] = 'form';

    const status = doc.createElement('imp-callout') as ImpCallout;
    status.tone = 'info';
    status.dataset['part'] = 'pair-status';
    status.hidden = true;
    const statusText = doc.createElement('span');
    status.append(statusText);

    const form = doc.createElement('div');
    form.className = 'imp-wb-pair-form';
    form.dataset['part'] = 'pair-form';

    const scopeField = doc.createElement('div');
    scopeField.className = 'imp-wb-pair-field';
    const scopeLbl = doc.createElement('span');
    scopeLbl.className = 'imp-wb-pair-label';
    scopeLbl.textContent = 'Access scope';
    const scopeSelect = doc.createElement('imp-select') as ImpSelect;
    scopeSelect.size = 'sm';
    scopeSelect.dataset['part'] = 'pair-scope';
    scopeSelect.setAttribute('aria-label', 'Access scope');
    scopeSelect.options = [
      { value: 'owner', label: 'owner \u2014 Full access', description: 'Read, write, and manage paired devices.' },
      { value: 'read_only', label: 'read_only \u2014 Read-only', description: 'Read data and revoke only itself.' },
    ];
    scopeSelect.value = 'owner';
    scopeField.append(scopeLbl, scopeSelect);

    const labelField = doc.createElement('div');
    labelField.className = 'imp-wb-pair-field';
    const labelLbl = doc.createElement('span');
    labelLbl.className = 'imp-wb-pair-label';
    labelLbl.textContent = 'Device label (optional)';
    const labelInput = doc.createElement('imp-input') as ImpInput;
    labelInput.type = 'text';
    labelInput.size = 'sm';
    labelInput.placeholder = 'e.g. Phone';
    labelInput.dataset['part'] = 'pair-label';
    labelInput.setAttribute('aria-label', 'Device label');
    labelInput.setAttribute('maxlength', String(PAIR_LABEL_MAX_CHARS));
    labelInput.setAttribute('autocomplete', 'off');
    labelField.append(labelLbl, labelInput);

    const formHint = doc.createElement('p');
    formHint.className = 'imp-wb-pair-hint';
    formHint.textContent = 'Single-use code valid for 5 minutes and burned after 5 failed attempts.';

    const formActions = doc.createElement('div');
    formActions.className = 'imp-wb-pair-actions';
    const cancelBtn = doc.createElement('imp-button') as ImpButton;
    cancelBtn.size = 'sm';
    cancelBtn.variant = 'ghost';
    cancelBtn.dataset['action'] = 'pair-cancel';
    cancelBtn.append(doc.createTextNode('Cancel'));
    cancelBtn.addEventListener('click', () => { closePairingDialog(true); });
    const startBtn = doc.createElement('imp-button') as ImpButton;
    startBtn.size = 'sm';
    startBtn.variant = 'primary';
    startBtn.dataset['action'] = 'pair-generate';
    startBtn.append(doc.createTextNode('Generate code'));
    startBtn.addEventListener('click', () => { void submitStartPairing(); });
    formActions.append(cancelBtn, startBtn);
    form.append(scopeField, labelField, formHint, formActions);

    const offer = doc.createElement('div');
    offer.className = 'imp-wb-pair-offer';
    offer.dataset['part'] = 'pair-offer';
    offer.hidden = true;

    const metaRow = doc.createElement('div');
    metaRow.className = 'imp-wb-pair-meta';
    const metaLeft = doc.createElement('div');
    metaLeft.className = 'imp-wb-pair-meta-left';
    const offerScopeBadge = doc.createElement('imp-badge') as ImpBadge;
    offerScopeBadge.size = 'sm';
    offerScopeBadge.dataset['part'] = 'pair-offer-scope';
    const offerLabelEl = doc.createElement('span');
    offerLabelEl.dataset['part'] = 'pair-offer-label';
    offerLabelEl.hidden = true;
    metaLeft.append(offerScopeBadge, offerLabelEl);
    const countdownEl = doc.createElement('span');
    countdownEl.className = 'imp-wb-pair-countdown';
    countdownEl.dataset['part'] = 'pair-countdown';
    countdownEl.dataset['urgent'] = 'false';
    countdownEl.setAttribute('role', 'timer');
    countdownEl.setAttribute('aria-live', 'off');
    metaRow.append(metaLeft, countdownEl);

    const secretBox = doc.createElement('div');
    secretBox.className = 'imp-wb-pair-secret';
    secretBox.dataset['part'] = 'pair-secret';
    secretBox.setAttribute('data-imp-secret', '');

    const qrWrap = doc.createElement('div');
    qrWrap.className = 'imp-wb-pair-qr';
    qrWrap.dataset['part'] = 'pair-qr';
    qrWrap.hidden = true;

    const qrFallbackHint = doc.createElement('p');
    qrFallbackHint.className = 'imp-wb-pair-hint';
    qrFallbackHint.dataset['part'] = 'pair-qr-unavailable';
    qrFallbackHint.hidden = true;

    const codeRow = doc.createElement('div');
    codeRow.className = 'imp-wb-pair-code-row';
    const codeField = doc.createElement('div');
    codeField.className = 'imp-wb-pair-field';
    const codeLbl = doc.createElement('span');
    codeLbl.className = 'imp-wb-pair-label';
    codeLbl.textContent = '8-character pairing code';
    const codeEl = doc.createElement('code');
    codeEl.className = 'imp-wb-pair-code';
    codeEl.dataset['part'] = 'pair-code';
    codeField.append(codeLbl, codeEl);
    const copyCodeBtn = doc.createElement('imp-button') as ImpButton;
    copyCodeBtn.size = 'sm';
    copyCodeBtn.variant = 'secondary';
    copyCodeBtn.dataset['action'] = 'copy-pair-code';
    copyCodeBtn.append(doc.createTextNode('Copy code'));
    copyCodeBtn.addEventListener('click', () => {
      const val = activePairing?.code;
      if (!val) return;
      void copyText(val).then((ok) => {
        if (ok && !opts.signal.aborted) {
          toast({ title: 'Copied pairing code', tone: 'neutral', durationMs: 1800, document: doc });
        }
      });
    });
    codeRow.append(codeField, copyCodeBtn);

    const uriRow = doc.createElement('div');
    uriRow.className = 'imp-wb-pair-uri-row';
    uriRow.dataset['part'] = 'pair-uri-row';
    uriRow.hidden = true;
    const uriHead = doc.createElement('div');
    uriHead.className = 'imp-wb-pair-uri-head';
    const uriLbl = doc.createElement('span');
    uriLbl.className = 'imp-wb-pair-label';
    uriLbl.textContent = 'Pairing URI';
    const copyUriBtn = doc.createElement('imp-button') as ImpButton;
    copyUriBtn.size = 'sm';
    copyUriBtn.variant = 'ghost';
    copyUriBtn.dataset['action'] = 'copy-pair-uri';
    copyUriBtn.append(doc.createTextNode('Copy URI'));
    copyUriBtn.addEventListener('click', () => {
      const val = activePairing?.qrUri;
      if (!val) return;
      void copyText(val).then((ok) => {
        if (ok && !opts.signal.aborted) {
          toast({ title: 'Copied pairing URI', tone: 'neutral', durationMs: 1800, document: doc });
        }
      });
    });
    uriHead.append(uriLbl, copyUriBtn);
    const uriEl = doc.createElement('code');
    uriEl.className = 'imp-wb-pair-uri';
    uriEl.dataset['part'] = 'pair-uri';
    uriRow.append(uriHead, uriEl);

    secretBox.append(qrWrap, qrFallbackHint, codeRow, uriRow);

    const offerHint = doc.createElement('p');
    offerHint.className = 'imp-wb-pair-hint';
    offerHint.textContent = 'Shown once. Closing this dialog or letting the timer expire clears the code immediately.';

    const offerActions = doc.createElement('div');
    offerActions.className = 'imp-wb-pair-actions';
    const checkBtn = doc.createElement('imp-button') as ImpButton;
    checkBtn.size = 'sm';
    checkBtn.variant = 'ghost';
    checkBtn.dataset['action'] = 'pair-check';
    checkBtn.append(doc.createTextNode('Check status'));
    checkBtn.addEventListener('click', () => { void refreshDevices({ silent: true }); });
    const doneBtn = doc.createElement('imp-button') as ImpButton;
    doneBtn.size = 'sm';
    doneBtn.variant = 'secondary';
    doneBtn.dataset['action'] = 'pair-done';
    doneBtn.append(doc.createTextNode('Done'));
    doneBtn.addEventListener('click', () => { closePairingDialog(true); });
    offerActions.append(checkBtn, doneBtn);
    offer.append(metaRow, secretBox, offerHint, offerActions);

    const endedActions = doc.createElement('div');
    endedActions.className = 'imp-wb-pair-actions';
    endedActions.dataset['part'] = 'pair-ended-actions';
    endedActions.hidden = true;
    const newCodeBtn = doc.createElement('imp-button') as ImpButton;
    newCodeBtn.size = 'sm';
    newCodeBtn.variant = 'secondary';
    newCodeBtn.dataset['action'] = 'pair-new';
    newCodeBtn.append(doc.createTextNode('Generate new code'));
    newCodeBtn.addEventListener('click', () => {
      if (!pairUi) return;
      pairUi.status.hidden = true;
      pairUi.endedActions.hidden = true;
      pairUi.form.hidden = false;
      pairUi.body.dataset['pairState'] = 'form';
      syncPairDialogControls();
    });
    const endedCloseBtn = doc.createElement('imp-button') as ImpButton;
    endedCloseBtn.size = 'sm';
    endedCloseBtn.variant = 'primary';
    endedCloseBtn.dataset['action'] = 'pair-close';
    endedCloseBtn.append(doc.createTextNode('Done'));
    endedCloseBtn.addEventListener('click', () => { closePairingDialog(true); });
    endedActions.append(newCodeBtn, endedCloseBtn);

    pairBody.append(status, form, offer, endedActions);
    dlg.append(pairBody);
    doc.body.append(dlg);

    pairDialog = dlg;
    pairUi = {
      body: pairBody,
      status,
      statusText,
      form,
      scopeSelect,
      labelInput,
      startBtn,
      offer,
      offerScopeBadge,
      offerLabelEl,
      countdownEl,
      qrWrap,
      qrFallbackHint,
      codeEl,
      uriRow,
      uriEl,
      checkBtn,
      endedActions,
      newCodeBtn,
      qrPath: null,
      starting: false,
    };
    dlg.addEventListener('imp-close', () => {
      if (pairDialog === dlg) teardownPairingDialog(!suppressPairFocusRestore);
    }, { once: true });
    syncPairDialogControls();
    dlg.show();
  };

  refreshDevicesBtn.addEventListener('click', () => {
    devicesActionError = null;
    void refreshDevices();
  }, { signal: opts.signal });
  devicesRetryBtn.addEventListener('click', () => {
    devicesActionError = null;
    void refreshDevices({ reprobe: helloState !== 'enabled' });
  }, { signal: opts.signal });
  pairDeviceBtn.addEventListener('click', openPairingDialog, { signal: opts.signal });
  devicesEmptyPairBtn.addEventListener('click', openPairingDialog, { signal: opts.signal });

  // ── Lazy category/section/chunk mounting & in-place reconciliation (S6a) ──

  interface MountedRowMeta {
    readonly spec: SettingRowSpec;
    readonly writable: boolean;
    readonly offline: boolean;
    readonly filePath: string;
    readonly errKey: string;
    readonly pendKey: string;
  }

  interface LazyChunkRecord {
    readonly start: number;
    readonly end: number;
    mounted: boolean;
    placeholder: HTMLDivElement | null;
    rowEls: HTMLElement[];
    rowMeta: MountedRowMeta[];
  }

  interface LazySectionRecord {
    readonly id: string;
    readonly category: SettingsCategoryId;
    readonly el: HTMLDivElement;
    sec: SettingsSectionView;
    snap: SettingsSnapshot;
    modOnly: boolean;
    rowCount: number;
    rows: readonly SettingRowSpec[] | null;
    estPx: number;
    state: 'deferred' | 'partial' | 'mounted';
    headEl: HTMLDivElement | null;
    titleEl: HTMLHeadingElement | null;
    descEl: HTMLParagraphElement | null;
    chunks: LazyChunkRecord[];
  }

  interface LazyCategoryRecord {
    readonly id: SettingsCategoryId;
    readonly el: HTMLElement;
    readonly titleEl: HTMLHeadingElement;
    sectionIds: string[];
    estPx: number;
  }

  type ObservedLazyTarget =
    | { readonly kind: 'cat'; readonly cat: LazyCategoryRecord }
    | { readonly kind: 'sec'; readonly rec: LazySectionRecord }
    | { readonly kind: 'chunk'; readonly rec: LazySectionRecord; readonly chunk: LazyChunkRecord };

  interface PendingLazyMount {
    readonly target: ObservedLazyTarget;
    distance: number;
    fromBottom: boolean;
  }

  const categoryRecords = new Map<SettingsCategoryId, LazyCategoryRecord>();
  const sectionRecords = new Map<string, LazySectionRecord>();
  const observedTargets = new Map<Element, ObservedLazyTarget>();
  const pendingLazy = new Map<Element, PendingLazyMount>();
  let lazyObserver: IntersectionObserver | null = null;
  let lazyRafId = 0;
  let lazyTimerId: ReturnType<typeof setTimeout> | null = null;
  let scrollFallbackRafId = 0;
  let scrollFallbackBound = false;
  let hasRenderedSections = false;
  let lastTabBackward = false;

  doc.addEventListener('keydown', (ev: Event) => {
    const kev = ev as KeyboardEvent;
    if (kev.key === 'Tab') lastTabBackward = Boolean(kev.shiftKey);
  }, { capture: true, signal: opts.signal });

  const rowKey = (spec: SettingRowSpec): string =>
    spec.kind === 'logo' ? 'logo:ui.logo' : `field:${spec.field.path}`;

  const rowErrKey = (paths: readonly string[]): string => {
    if (fieldErrors.size === 0) return '';
    let out = '';
    for (const p of paths) {
      const e = fieldErrors.get(p);
      if (e !== undefined) out += `${p}=${e}\0`;
    }
    return out;
  };

  const rowPendKey = (paths: readonly string[]): string => {
    if (pendingAppearanceValues.size === 0 && pendingFieldOps.size === 0) return '';
    let out = '';
    for (const p of paths) {
      if (isAppearanceSettingPath(p) && pendingAppearanceValues.has(p)) {
        out += `${p}=${JSON.stringify(pendingAppearanceValues.get(p))}\0`;
      }
      const fo = pendingFieldOps.get(p);
      if (fo) out += `${p}#${fo.token}\0`;
    }
    return out;
  };

  const makeRowMeta = (
    spec: SettingRowSpec,
    writable: boolean,
    offline: boolean,
    filePath: string,
  ): MountedRowMeta => ({
    spec,
    writable,
    offline,
    filePath,
    errKey: rowErrKey(spec.paths),
    pendKey: rowPendKey(spec.paths),
  });

  const sameRowState = (
    prev: MountedRowMeta,
    next: SettingRowSpec,
    writable: boolean,
    offline: boolean,
    filePath: string,
  ): boolean => {
    if (prev.writable !== writable || prev.offline !== offline) return false;
    if (next.kind === 'logo' && prev.filePath !== filePath) return false;
    if (prev.spec.kind !== next.kind) return false;
    if (invalidatedPaths.size > 0) {
      for (const p of next.paths) if (invalidatedPaths.has(p)) return false;
    }
    if (prev.errKey !== rowErrKey(next.paths) || prev.pendKey !== rowPendKey(next.paths)) return false;
    if (prev.spec.kind === 'field' && next.kind === 'field') {
      return prev.spec.field === next.field || JSON.stringify(prev.spec.field) === JSON.stringify(next.field);
    }
    if (prev.spec.kind === 'logo' && next.kind === 'logo') {
      return (
        (prev.spec.fg === next.fg && prev.spec.bg === next.bg && prev.spec.accent === next.accent) ||
        JSON.stringify([prev.spec.fg, prev.spec.bg, prev.spec.accent]) ===
          JSON.stringify([next.fg, next.bg, next.accent])
      );
    }
    return false;
  };

  const collectSectionRows = (
    sec: SettingsSectionView,
    modOnly: boolean,
    snap: SettingsSnapshot,
  ): SettingRowSpec[] => {
    const rows: SettingRowSpec[] = [];
    if (sec.enabledField && (!modOnly || sec.enabledField.modified)) {
      rows.push({ kind: 'field', field: sec.enabledField, paths: [sec.enabledField.path] });
    }
    let logoRendered = false;
    for (const field of sec.fields) {
      if (LOGO_SETTING_PATHS.has(field.path)) {
        if (logoRendered) continue;
        const fgField = findSettingField(snap, LOGO_FG_PATH);
        const bgField = findSettingField(snap, LOGO_BG_PATH);
        const accentField = findSettingField(snap, LOGO_ACCENT_PATH);
        if (fgField && bgField) {
          logoRendered = true;
          rows.push({
            kind: 'logo',
            fg: fgField,
            bg: bgField,
            accent: accentField,
            paths: accentField ? [fgField.path, bgField.path, accentField.path] : [fgField.path, bgField.path],
          });
          continue;
        }
      }
      rows.push({ kind: 'field', field, paths: [field.path] });
    }
    return rows;
  };

  const buildRowEl = (spec: SettingRowSpec, snap: SettingsSnapshot): HTMLElement =>
    spec.kind === 'logo'
      ? buildLogoRow(spec.fg, spec.bg, spec.accent, snap)
      : buildFieldRow(spec.field);

  const insertRowsQuietly = (
    parent: Node,
    specs: readonly SettingRowSpec[],
    snap: SettingsSnapshot,
    before: Node | null,
  ): HTMLElement[] => {
    const built: HTMLElement[] = [];
    const hiddenEnums: HTMLElement[] = [];
    const hideEnums = !page.hidden;
    withHydrating(() => {
      for (const spec of specs) {
        const el = buildRowEl(spec, snap);
        if (hideEnums && spec.kind === 'field' && spec.field.control === 'enum') {
          el.hidden = true;
          hiddenEnums.push(el);
        }
        built.push(el);
      }
      if (before) {
        for (const el of built) parent.insertBefore(el, before);
      } else {
        (parent as HTMLElement).append(...built);
      }
      for (const el of hiddenEnums) el.hidden = false;
    });
    return built;
  };

  const isBackwardFocus = (target: HTMLElement, ev: Event): boolean => {
    const rel = (ev as FocusEvent).relatedTarget;
    if (rel && rel !== target && typeof target.compareDocumentPosition === 'function') {
      try {
        const pos = target.compareDocumentPosition(rel as Node);
        if ((pos & 4) !== 0) return true;
        if ((pos & 2) !== 0) return false;
      } catch {
        // Ignore non-Node relatedTarget in minimal DOM hosts.
      }
    }
    return lastTabBackward;
  };

  const findChunkFocusable = (rows: readonly HTMLElement[], backward: boolean): HTMLElement | null => {
    const start = backward ? rows.length - 1 : 0;
    const step = backward ? -1 : 1;
    for (let i = start; i >= 0 && i < rows.length; i += step) {
      const row = rows[i]!;
      const cands = Array.from(row.querySelectorAll<HTMLElement>(SETTINGS_FOCUSABLE_SEL));
      const cStart = backward ? cands.length - 1 : 0;
      for (let j = cStart; j >= 0 && j < cands.length; j += step) {
        const el = cands[j]!;
        if (el.hidden || el.getAttribute('tabindex') === '-1') continue;
        const hiddenAnc = el.closest('[hidden], [popover], [inert]');
        if (!hiddenAnc || !row.contains(hiddenAnc)) return el;
      }
    }
    return null;
  };

  const cancelLazySchedules = (): void => {
    const view = doc.defaultView;
    if (lazyRafId && typeof view?.cancelAnimationFrame === 'function') {
      view.cancelAnimationFrame(lazyRafId);
    }
    lazyRafId = 0;
    if (lazyTimerId !== null) {
      clearTimeout(lazyTimerId);
      lazyTimerId = null;
    }
    if (scrollFallbackRafId && typeof view?.cancelAnimationFrame === 'function') {
      view.cancelAnimationFrame(scrollFallbackRafId);
    }
    scrollFallbackRafId = 0;
  };

  const unobserveLazy = (el: Element | null): void => {
    if (!el) return;
    observedTargets.delete(el);
    pendingLazy.delete(el);
    lazyObserver?.unobserve(el);
  };

  const unobserveSection = (rec: LazySectionRecord): void => {
    unobserveLazy(rec.el);
    for (const ch of rec.chunks) unobserveLazy(ch.placeholder);
  };

  const syncCategoryLazyState = (cat: LazyCategoryRecord | undefined): void => {
    if (!cat) return;
    let allDeferred = true;
    let allMounted = true;
    for (const id of cat.sectionIds) {
      const st = sectionRecords.get(id)?.state;
      if (st !== 'deferred') allDeferred = false;
      if (st !== 'mounted') allMounted = false;
    }
    cat.el.dataset['lazy'] = allMounted ? 'mounted' : (allDeferred ? 'deferred' : 'partial');
    if (allMounted) {
      delete cat.el.dataset['near'];
      unobserveLazy(cat.el);
    }
  };

  const syncSectionLazyState = (rec: LazySectionRecord): void => {
    const allMounted = rec.chunks.every((c) => c.mounted);
    rec.state = allMounted ? 'mounted' : 'partial';
    rec.el.dataset['lazy'] = rec.state;
    syncCategoryLazyState(categoryRecords.get(rec.category));
  };

  const buildSectionHead = (rec: LazySectionRecord): HTMLDivElement => {
    const secHead = doc.createElement('div');
    secHead.className = 'imp-wb-settings-sec-head';
    const secText = doc.createElement('div');
    const h3 = doc.createElement('h3');
    h3.className = 'imp-wb-settings-sec-title';
    h3.textContent = rec.sec.title;
    secText.append(h3);
    let descEl: HTMLParagraphElement | null = null;
    if (rec.sec.description) {
      descEl = doc.createElement('p');
      descEl.className = 'imp-wb-settings-sec-desc';
      descEl.textContent = rec.sec.description;
      secText.append(descEl);
    }
    secHead.append(secText);
    rec.headEl = secHead;
    rec.titleEl = h3;
    rec.descEl = descEl;
    return secHead;
  };

  const syncSectionHead = (rec: LazySectionRecord): void => {
    if (rec.titleEl) setTextIfChanged(rec.titleEl, rec.sec.title);
    if (rec.state === 'deferred') {
      const nextLabel = `${rec.sec.title} settings`;
      if (rec.el.getAttribute('aria-label') !== nextLabel) {
        rec.el.setAttribute('aria-label', nextLabel);
      }
      return;
    }
    const nextDesc = rec.sec.description ?? '';
    if (nextDesc) {
      if (rec.descEl) {
        setTextIfChanged(rec.descEl, nextDesc);
      } else if (rec.headEl) {
        const p = doc.createElement('p');
        p.className = 'imp-wb-settings-sec-desc';
        p.textContent = nextDesc;
        (rec.headEl.children[0] ?? rec.headEl).append(p);
        rec.descEl = p;
      }
    } else if (rec.descEl) {
      rec.descEl.remove();
      rec.descEl = null;
    }
  };

  const ensureSectionRows = (rec: LazySectionRecord): readonly SettingRowSpec[] =>
    (rec.rows ??= collectSectionRows(rec.sec, rec.modOnly, rec.snap));

  const materializeChunk = (rec: LazySectionRecord, chunk: LazyChunkRecord): void => {
    if (chunk.mounted || opts.signal.aborted) return;
    const ph = chunk.placeholder;
    unobserveLazy(ph);
    chunk.placeholder = null;
    chunk.mounted = true;
    const specs = ensureSectionRows(rec).slice(chunk.start, chunk.end);
    const writable = rec.snap.file.writable;
    const offline = isOfflineNow();
    const filePath = rec.snap.file.path;
    const before = ph && ph.parentNode === rec.el ? ph : null;
    chunk.rowEls = insertRowsQuietly(rec.el, specs, rec.snap, before);
    chunk.rowMeta = specs.map((s) => makeRowMeta(s, writable, offline, filePath));
    ph?.remove();
    syncSectionLazyState(rec);
  };

  const createChunkPlaceholder = (
    rec: LazySectionRecord,
    chunk: LazyChunkRecord,
    compact: boolean,
  ): HTMLDivElement => {
    const ph = doc.createElement('div');
    ph.className = 'imp-wb-settings-chunk';
    ph.dataset['lazy'] = 'deferred';
    ph.setAttribute('tabindex', '0');
    ph.setAttribute('aria-label', `More ${rec.sec.title} settings`);
    ph.style.setProperty('--_chunk-est', `${estimateChunkBlockSize(ensureSectionRows(rec), chunk.start, chunk.end, compact, fieldErrors)}px`);
    chunk.placeholder = ph;
    return ph;
  };

  const expandSectionShell = (
    rec: LazySectionRecord,
    firstChunkSize: number,
    shouldMount: (chunkIdx: number, count: number, start: number, end: number) => boolean,
    compact: boolean,
  ): void => {
    unobserveSection(rec);
    rec.el.removeAttribute('tabindex');
    rec.el.removeAttribute('aria-label');
    const headEl = buildSectionHead(rec);
    const rows = ensureSectionRows(rec);
    const ranges = sliceChunkRanges(rows.length, firstChunkSize);
    const chunks: LazyChunkRecord[] = ranges.map(([start, end]) => ({
      start,
      end,
      mounted: false,
      placeholder: null,
      rowEls: [],
      rowMeta: [],
    }));
    rec.chunks = chunks;
    const writable = rec.snap.file.writable;
    const offline = isOfflineNow();
    const filePath = rec.snap.file.path;
    const children: HTMLElement[] = [headEl];
    const hiddenEnums: HTMLElement[] = [];
    const hideEnums = !page.hidden;
    const toObserve: Array<readonly [HTMLDivElement, LazyChunkRecord]> = [];
    withHydrating(() => {
      for (let i = 0; i < chunks.length; i++) {
        const ch = chunks[i]!;
        if (shouldMount(i, chunks.length, ch.start, ch.end)) {
          ch.mounted = true;
          for (let r = ch.start; r < ch.end; r++) {
            const spec = rows[r]!;
            const el = buildRowEl(spec, rec.snap);
            if (hideEnums && spec.kind === 'field' && spec.field.control === 'enum') {
              el.hidden = true;
              hiddenEnums.push(el);
            }
            ch.rowEls.push(el);
            ch.rowMeta.push(makeRowMeta(spec, writable, offline, filePath));
            children.push(el);
          }
        } else {
          const ph = createChunkPlaceholder(rec, ch, compact);
          children.push(ph);
          toObserve.push([ph, ch]);
        }
      }
      rec.el.replaceChildren(...children);
      for (const el of hiddenEnums) el.hidden = false;
    });
    syncSectionLazyState(rec);
    for (const [ph, ch] of toObserve) {
      observeLazy(ph, { kind: 'chunk', rec, chunk: ch });
    }
  };

  const flushLazyQueue = (): void => {
    lazyRafId = 0;
    lazyTimerId = null;
    if (opts.signal.aborted || pendingLazy.size === 0) return;
    const compact = isCompactViewport();
    const ordered = [...pendingLazy.entries()].sort((a, b) => a[1].distance - b[1].distance);
    const startMs = performance.now();
    let mountedAny = false;
    for (const [el, item] of ordered) {
      if (opts.signal.aborted) return;
      if (mountedAny && performance.now() - startMs >= SETTINGS_LAZY_FRAME_BUDGET_MS) break;
      if (!pendingLazy.delete(el)) continue;
      if (item.target.kind === 'sec') {
        const rec = item.target.rec;
        if (rec.state !== 'deferred' || sectionRecords.get(rec.id) !== rec) continue;
        expandSectionShell(
          rec,
          0,
          (idx, count) => (item.fromBottom ? idx === count - 1 : idx === 0),
          compact,
        );
        mountedAny = true;
      } else if (item.target.kind === 'chunk') {
        const { rec, chunk } = item.target;
        if (chunk.mounted || sectionRecords.get(rec.id) !== rec) continue;
        materializeChunk(rec, chunk);
        mountedAny = true;
      }
    }
    if (pendingLazy.size > 0 && !opts.signal.aborted) {
      scheduleLazyFlush();
    }
  };

  const scheduleLazyFlush = (): void => {
    if (opts.signal.aborted || lazyRafId !== 0 || lazyTimerId !== null) return;
    const view = doc.defaultView;
    if (view && typeof view.requestAnimationFrame === 'function') {
      lazyRafId = view.requestAnimationFrame(flushLazyQueue);
    } else {
      lazyTimerId = setTimeout(flushLazyQueue, 0);
    }
  };

  const scanScrollFallback = (): void => {
    scrollFallbackRafId = 0;
    if (opts.signal.aborted || typeof page.getBoundingClientRect !== 'function') return;
    const pr = page.getBoundingClientRect();
    if (pr.height <= 0 || pr.width <= 0) return;
    const lo = pr.top - SETTINGS_LAZY_ROOT_MARGIN_PX;
    const hi = pr.bottom + SETTINGS_LAZY_ROOT_MARGIN_PX;
    const mid = (pr.top + pr.bottom) / 2;
    for (const [el, target] of observedTargets) {
      if (typeof el.getBoundingClientRect !== 'function') continue;
      const r = el.getBoundingClientRect();
      const hits = r.bottom >= lo && r.top <= hi;
      if (target.kind === 'cat') {
        if (hits) target.cat.el.dataset['near'] = 'true';
        else delete target.cat.el.dataset['near'];
        continue;
      }
      if (hits) {
        const distance = r.top <= mid && r.bottom >= mid ? 0 : Math.min(Math.abs(r.top - mid), Math.abs(r.bottom - mid));
        pendingLazy.set(el, { target, distance, fromBottom: r.top < pr.top && r.bottom <= hi });
      } else {
        pendingLazy.delete(el);
      }
    }
    if (pendingLazy.size > 0) flushLazyQueue();
  };

  const ensureLazyObserver = (): IntersectionObserver | null => {
    if (lazyObserver || opts.signal.aborted) return lazyObserver;
    const view = doc.defaultView as (Window & { IntersectionObserver?: typeof IntersectionObserver }) | null;
    const IoCtor = typeof view?.IntersectionObserver === 'function'
      ? view.IntersectionObserver
      : (typeof IntersectionObserver === 'function' ? IntersectionObserver : null);
    if (!IoCtor) {
      if (!scrollFallbackBound && typeof page.getBoundingClientRect === 'function') {
        scrollFallbackBound = true;
        page.addEventListener('scroll', () => {
          if (opts.signal.aborted || scrollFallbackRafId !== 0) return;
          const v = doc.defaultView;
          if (v && typeof v.requestAnimationFrame === 'function') {
            scrollFallbackRafId = v.requestAnimationFrame(scanScrollFallback);
          } else {
            scanScrollFallback();
          }
        }, { passive: true, signal: opts.signal });
      }
      return null;
    }
    lazyObserver = new IoCtor(
      (entries) => {
        if (opts.signal.aborted) return;
        for (const entry of entries) {
          const target = observedTargets.get(entry.target);
          if (!target) continue;
          const rb = entry.rootBounds;
          if (!entry.isIntersecting || (rb && (rb.width <= 0 || rb.height <= 0))) {
            if (target.kind === 'cat') delete target.cat.el.dataset['near'];
            else pendingLazy.delete(entry.target);
            continue;
          }
          if (target.kind === 'cat') {
            target.cat.el.dataset['near'] = 'true';
            continue;
          }
          const br = entry.boundingClientRect;
          const mid = rb ? (rb.top + rb.bottom) / 2 : 0;
          const distance = br
            ? (br.top <= mid && br.bottom >= mid ? 0 : Math.min(Math.abs(br.top - mid), Math.abs(br.bottom - mid)))
            : 0;
          const fromBottom = Boolean(rb && br && br.top < rb.top && br.bottom <= rb.bottom);
          pendingLazy.set(entry.target, { target, distance, fromBottom });
        }
        if (pendingLazy.size > 0) scheduleLazyFlush();
      },
      { root: page, rootMargin: SETTINGS_LAZY_ROOT_MARGIN },
    );
    return lazyObserver;
  };

  function observeLazy(el: Element, target: ObservedLazyTarget): void {
    if (opts.signal.aborted) return;
    observedTargets.set(el, target);
    ensureLazyObserver()?.observe(el);
  }

  const clearLazySections = (): void => {
    cancelLazySchedules();
    pendingLazy.clear();
    observedTargets.clear();
    lazyObserver?.disconnect();
    categoryRecords.clear();
    sectionRecords.clear();
    hasRenderedSections = false;
  };

  // Delegate pointer/focus materialization once on `content` instead of attaching per-shell listeners.
  content.addEventListener('pointerdown', (ev: Event) => {
    if (opts.signal.aborted) return;
    let cur = ev.target as Node | null;
    while (cur && cur !== content) {
      const target = observedTargets.get(cur as Element);
      if (target) {
        if (target.kind === 'sec' && target.rec.state === 'deferred') {
          expandSectionShell(target.rec, 0, (idx) => idx === 0, isCompactViewport());
        } else if (target.kind === 'chunk' && !target.chunk.mounted) {
          materializeChunk(target.rec, target.chunk);
        }
        return;
      }
      cur = cur.parentNode;
    }
  }, { passive: true, signal: opts.signal });

  content.addEventListener('focusin', (ev: Event) => {
    if (opts.signal.aborted) return;
    const el = ev.target as HTMLElement | null;
    if (!el) return;
    const target = observedTargets.get(el);
    if (!target) return;
    if (target.kind === 'sec' && target.rec.state === 'deferred') {
      const backward = isBackwardFocus(el, ev);
      expandSectionShell(
        target.rec,
        0,
        (idx, count) => (backward ? idx === count - 1 : idx === 0),
        isCompactViewport(),
      );
      const targetChunk = backward ? target.rec.chunks[target.rec.chunks.length - 1] : target.rec.chunks[0];
      if (targetChunk) findChunkFocusable(targetChunk.rowEls, backward)?.focus();
    } else if (target.kind === 'chunk' && !target.chunk.mounted) {
      const backward = isBackwardFocus(el, ev);
      materializeChunk(target.rec, target.chunk);
      findChunkFocusable(target.chunk.rowEls, backward)?.focus();
    }
  }, { signal: opts.signal });

  const createSectionRecord = (
    sec: SettingsSectionView,
    snap: SettingsSnapshot,
    modOnly: boolean,
    rowCount: number,
    estPx: number,
    eagerRows: number,
    compact: boolean,
  ): LazySectionRecord => {
    const secEl = doc.createElement('div');
    secEl.className = 'imp-wb-settings-sec';
    secEl.dataset['sectionId'] = sec.id;
    secEl.style.setProperty('--_sec-est', `${estPx}px`);
    const rec: LazySectionRecord = {
      id: sec.id,
      category: sec.category,
      el: secEl,
      sec,
      snap,
      modOnly,
      rowCount,
      rows: null,
      estPx,
      state: 'deferred',
      headEl: null,
      titleEl: null,
      descEl: null,
      chunks: [],
    };
    if (eagerRows > 0 || rowCount === 0) {
      const mountAll = eagerRows >= rowCount;
      expandSectionShell(
        rec,
        mountAll ? 0 : eagerRows,
        (idx) => mountAll || idx === 0,
        compact,
      );
      return rec;
    }
    secEl.dataset['lazy'] = 'deferred';
    secEl.setAttribute('tabindex', '0');
    secEl.setAttribute('aria-label', `${sec.title} settings`);
    const h3 = doc.createElement('h3');
    h3.className = 'imp-wb-settings-sec-title';
    h3.textContent = sec.title;
    secEl.append(h3);
    rec.titleEl = h3;
    observeLazy(secEl, { kind: 'sec', rec });
    return rec;
  };

  const reconcileSectionRecord = (
    rec: LazySectionRecord,
    sec: SettingsSectionView,
    snap: SettingsSnapshot,
    modOnly: boolean,
    rowCount: number,
    estPx: number,
    compact: boolean,
  ): void => {
    const prevRows = rec.rows;
    rec.sec = sec;
    rec.snap = snap;
    rec.modOnly = modOnly;
    rec.rowCount = rowCount;
    rec.rows = null;
    if (rec.estPx !== estPx) {
      rec.estPx = estPx;
      rec.el.style.setProperty('--_sec-est', `${estPx}px`);
    }
    syncSectionHead(rec);
    if (rec.state === 'deferred') return;

    const rows = ensureSectionRows(rec);
    const sameKeys =
      prevRows !== null &&
      prevRows.length === rows.length &&
      prevRows.every((r, i) => rowKey(r) === rowKey(rows[i]!));
    if (!sameKeys) {
      const wasMounted = rec.state === 'mounted';
      const mountedRanges = rec.chunks.filter((c) => c.mounted).map((c) => [c.start, c.end] as const);
      expandSectionShell(
        rec,
        0,
        (_idx, _count, start, end) =>
          wasMounted || mountedRanges.some(([ms, me]) => start < me && end > ms),
        compact,
      );
      return;
    }

    const writable = snap.file.writable;
    const offline = isOfflineNow();
    const filePath = snap.file.path;
    for (const ch of rec.chunks) {
      if (!ch.mounted) {
        ch.placeholder?.style.setProperty(
          '--_chunk-est',
          `${estimateChunkBlockSize(rows, ch.start, ch.end, compact, fieldErrors)}px`,
        );
        continue;
      }
      for (let r = ch.start; r < ch.end; r++) {
        const localIdx = r - ch.start;
        const spec = rows[r]!;
        const prevMeta = ch.rowMeta[localIdx];
        const oldEl = ch.rowEls[localIdx];
        if (prevMeta && oldEl && sameRowState(prevMeta, spec, writable, offline, filePath)) {
          ch.rowMeta[localIdx] = makeRowMeta(spec, writable, offline, filePath);
          continue;
        }
        const host = oldEl?.parentNode ?? rec.el;
        const [nextEl] = insertRowsQuietly(host, [spec], snap, oldEl && oldEl.parentNode === host ? oldEl : null);
        oldEl?.remove();
        if (nextEl) ch.rowEls[localIdx] = nextEl;
        ch.rowMeta[localIdx] = makeRowMeta(spec, writable, offline, filePath);
      }
    }
  };

  const syncChildOrder = (parent: HTMLElement, desired: readonly HTMLElement[]): void => {
    for (let i = 0; i < desired.length; i++) {
      const want = desired[i]!;
      const at = parent.children[i] ?? null;
      if (at !== want) parent.insertBefore(want, at);
    }
    while (parent.children.length > desired.length) {
      parent.children[parent.children.length - 1]!.remove();
    }
  };

  const materializeSection = (sectionId: string): boolean => {
    const rec = sectionRecords.get(sectionId);
    if (!rec || opts.signal.aborted) return false;
    if (rec.state === 'mounted') return true;
    const compact = isCompactViewport();
    if (rec.state === 'deferred') {
      expandSectionShell(rec, 0, () => true, compact);
      return true;
    }
    for (const ch of rec.chunks) {
      if (!ch.mounted) materializeChunk(rec, ch);
    }
    return true;
  };

  const materializeCategory = (categoryId: SettingsCategoryId): number => {
    const cat = categoryRecords.get(categoryId);
    if (!cat || opts.signal.aborted) return 0;
    let completed = 0;
    for (const id of cat.sectionIds) {
      const rec = sectionRecords.get(id);
      if (rec && rec.state !== 'mounted' && materializeSection(id)) completed++;
    }
    return completed;
  };

  const findSectionForPath = (path: string): LazySectionRecord | null => {
    const isLogo = LOGO_SETTING_PATHS.has(path);
    for (const rec of sectionRecords.values()) {
      const { sec, modOnly } = rec;
      if (sec.enabledField && (!modOnly || sec.enabledField.modified) && sec.enabledField.path === path) {
        return rec;
      }
      for (const f of sec.fields) {
        if (f.path === path) return rec;
        if (
          isLogo &&
          LOGO_SETTING_PATHS.has(f.path) &&
          findSettingField(rec.snap, LOGO_FG_PATH) &&
          findSettingField(rec.snap, LOGO_BG_PATH)
        ) {
          return rec;
        }
      }
    }
    return null;
  };

  const ensureFieldMaterialized = (path: string): LazySectionRecord | null => {
    if (opts.signal.aborted) return null;
    const rec = findSectionForPath(path);
    if (!rec) return null;
    if (rec.state === 'mounted') return rec;
    const rowIdx = ensureSectionRows(rec).findIndex((r) => r.paths.includes(path));
    if (rowIdx < 0) return rec;
    const cat = categoryRecords.get(rec.category);
    if (cat) cat.el.dataset['near'] = 'true';
    if (rec.state === 'deferred') {
      expandSectionShell(
        rec,
        0,
        (_idx, _count, start, end) => rowIdx >= start && rowIdx < end,
        isCompactViewport(),
      );
      return rec;
    }
    const chunk = rec.chunks.find((c) => rowIdx >= c.start && rowIdx < c.end);
    if (chunk && !chunk.mounted) materializeChunk(rec, chunk);
    return rec;
  };

  const render = (deferFocusedInput = false): void => {
    const snap = projectSettingsSnapshot(queuedBaseSnapshot ?? opts.snapshot.peek());
    const q = opts.query.peek();
    const modOnly = opts.modifiedOnly.peek();
    const secFilter = opts.section.peek();

    if (filterInput.value !== q && doc.activeElement !== filterInput.inputElement) {
      filterInput.value = q;
    }
    modBtn.variant = modOnly ? 'secondary' : 'outline';
    modBtn.setAttribute('aria-pressed', modOnly ? 'true' : 'false');
    renderDevices(false);
    renderOfflineShell();
    inSettingsRender = true;
    try { providersCtrl?.sync(); } finally { inSettingsRender = false; }

    const showEmptyWorkspace =
      Boolean(opts.emptyWorkspace?.peek()) && !q && !modOnly && !secFilter;
    emptyWorkspaceNotice.hidden = !showEmptyWorkspace;

    if (!snap) {
      lastFilteredCount = -1;
      const isOffline = opts.offline?.peek() === true || opts.syncPhase?.peek() === 'offline';
      filePathEl.textContent = isOffline
        ? 'Offline'
        : loadError ? 'Unable to load settings' : 'Loading settings\u2026';
      fileOverridesEl.hidden = true;
      conflictBanner.hidden = true;
      restartBanner.hidden = true;
      const showCard = Boolean(loadError) || isOffline;
      if (!showCard) ensureLoadingSkeletons();
      loadingEl.hidden = showCard;
      content.hidden = !showCard;
      if (!showCard) loadingSince ??= performance.now();
      else loadingSince = null;
      delete content.dataset['reveal'];
      clearLazySections();
      invalidatedPaths.clear();
      content.replaceChildren();
      if (loadError || isOffline) {
        const sc = doc.createElement('imp-state-card') as ImpStateCard;
        if (isOffline) {
          sc.kind = 'offline';
          sc.icon = 'wifi-off';
          sc.title = 'Settings not available offline';
          sc.description = 'Server settings have not been cached on this device yet. Reconnect to load them.';
        } else {
          sc.kind = 'error';
          sc.title = 'Could not load settings';
          sc.description = loadError!;
        }
        const retry = doc.createElement('imp-button') as ImpButton;
        retry.size = 'sm';
        retry.variant = 'secondary';
        retry.textContent = 'Retry';
        retry.addEventListener('click', () => { void reload(); });
        sc.append(retry);
        content.append(sc);
      }
      return;
    }

    loadingEl.hidden = true;
    content.hidden = false;
    if (!renderedSnap) {
      renderedSnap = true;
      if (
        loadingSince !== null &&
        performance.now() - loadingSince >= LOADING_DELAY_MS &&
        tierDurationMs('normal', content) > 0
      ) {
        const clear = (): void => { delete content.dataset['reveal']; };
        content.dataset['reveal'] = 'ready';
        content.addEventListener('transitionend', clear, { once: true, signal: opts.signal });
        content.addEventListener('transitioncancel', clear, { once: true, signal: opts.signal });
      }
      loadingSince = null;
    }

    const overrides = snap.file.overrideCount;
    const modCount = countModifiedFields(snap);
    modBtnLabel.data = `Modified (${modCount})`;
    filePathEl.textContent = snap.file.path || 'config.toml';
    fileOverridesEl.textContent = `${overrides} ${overrides === 1 ? 'override' : 'overrides'}`;
    fileOverridesEl.hidden = false;

    if (conflictState) {
      const cs = conflictState;
      conflictBanner.hidden = false;
      const msg = doc.createElement('span');
      msg.textContent = cs.message;
      const act = doc.createElement('div');
      act.className = 'imp-wb-settings-banner-actions';
      const reloadBtn = doc.createElement('imp-button') as ImpButton;
      reloadBtn.size = 'sm';
      reloadBtn.variant = 'secondary';
      reloadBtn.dataset['action'] = 'conflict-reload';
      reloadBtn.textContent = 'Reload from disk';
      reloadBtn.addEventListener('click', () => {
        conflictState = null;
        clearAllDrafts();
        if (cs.freshSnapshot) {
          const sameSnap = opts.snapshot.peek() === cs.freshSnapshot;
          opts.snapshot.value = cs.freshSnapshot;
          if (sameSnap) render();
          opts.onSnapshotCommitted(cs.freshSnapshot, []);
        } else {
          void reload();
        }
      });
      act.append(reloadBtn);
      conflictSlot.replaceChildren(msg, act);
    } else {
      conflictBanner.hidden = true;
      conflictSlot.replaceChildren();
    }

    if (snap.pendingRestartKeys.length > 0) {
      ensureRestartBanner();
      restartBanner.hidden = false;
      const msg = doc.createElement('span');
      msg.textContent = `Restart required for: ${snap.pendingRestartKeys.join(', ')}`;
      restartSlot.replaceChildren(msg);
      if (snap.allowRestart) {
        const act = doc.createElement('div');
        act.className = 'imp-wb-settings-banner-actions';
        const btn = doc.createElement('imp-button') as ImpButton;
        btn.size = 'sm';
        btn.variant = 'secondary';
        btn.dataset['action'] = 'restart-server';
        btn.textContent = 'Restart';
        const restartOff = isOfflineNow();
        btn.disabled = restartOff;
        if (restartOff) btn.title = UNAVAILABLE_OFFLINE;
        btn.addEventListener('click', () => {
          if (isOfflineNow()) return;
          void askOneWayConfirm(
            'Restart Impromptu UI?',
            `Applies pending changes to ${snap.pendingRestartKeys.join(', ')}.`,
            'Restart now',
          ).then((ok) => {
            if (ok && !isOfflineNow()) void opts.api.requestRestart();
          });
        });
        act.append(btn);
        restartSlot.append(act);
      }
    } else {
      restartBanner.hidden = true;
      restartSlot.replaceChildren();
    }

    const filtersUnchanged =
      q === lastRenderQuery && modOnly === lastRenderModOnly && secFilter === lastRenderSection;
    const openSelect = filtersUnchanged ? content.querySelector<ImpSelect>('imp-select[open]') : null;
    if (openSelect) {
      if (!deferredRender) {
        deferredRender = true;
        openSelect.addEventListener(
          'imp-open-change',
          () => {
            if (!openSelect.open && deferredRender && !opts.signal.aborted) {
              deferredRender = false;
              queueMicrotask(() => {
                if (!opts.signal.aborted) render();
              });
            }
          },
          { once: true, signal: opts.signal },
        );
      }
      return;
    }
    const activeEl = deferFocusedInput && filtersUnchanged ? doc.activeElement : null;
    const isEditingField =
      activeEl !== null &&
      content.contains(activeEl) &&
      (activeEl.tagName === 'TEXTAREA' ||
        (activeEl as HTMLElement).isContentEditable === true ||
        (activeEl.tagName === 'INPUT' &&
          !['checkbox', 'radio', 'button', 'submit', 'reset'].includes(
            (activeEl as HTMLInputElement).type,
          )));
    if (isEditingField) {
      if (!deferredRender) {
        deferredRender = true;
        activeEl.addEventListener(
          'blur',
          () => {
            if (deferredRender && !opts.signal.aborted) {
              deferredRender = false;
              queueMicrotask(() => {
                if (!opts.signal.aborted) render(true);
              });
            }
          },
          { once: true, signal: opts.signal },
        );
      }
      return;
    }
    deferredRender = false;
    lastRenderQuery = q;
    lastRenderModOnly = modOnly;
    lastRenderSection = secFilter;

    const filtered = filterSettingsSections(snap.sections, q, modOnly, secFilter);
    lastFilteredCount = filtered.length;
    if (filtered.length === 0) {
      clearLazySections();
      invalidatedPaths.clear();
      content.replaceChildren();
      if (isDevicesSectionVisible() || !providersSection.hidden || (offlineShellSection !== null && !offlineShellSection.hidden)) {
        content.hidden = true;
        return;
      }
      content.hidden = false;
      const empty = doc.createElement('imp-state-card') as ImpStateCard;
      empty.kind = 'empty';
      empty.title = modOnly ? 'No modified settings' : 'No matching settings';
      empty.description = modOnly
        ? 'Every setting matches its default value.'
        : 'Try a different setting name, key path, or plugin.';
      const clear = doc.createElement('imp-button') as ImpButton;
      clear.size = 'sm';
      clear.variant = 'ghost';
      clear.textContent = 'Clear filters';
      clear.addEventListener('click', () => {
        opts.setQuery('');
        opts.setModifiedOnly(false);
        opts.setSection?.('');
      });
      empty.append(clear);
      content.append(empty);
      return;
    }
    content.hidden = false;

    const compact = isCompactViewport();
    const hasActiveFilter = q.trim().length > 0 || modOnly || secFilter.trim().length > 0;
    const reconcile = filtersUnchanged && hasRenderedSections;
    if (!reconcile) clearLazySections();
    const byCat = new Map<SettingsCategoryId, Array<{
      readonly sec: SettingsSectionView;
      readonly rowCount: number;
      readonly estPx: number;
    }>>();
    let totalRows = 0;
    for (const sec of filtered) {
      const { rowCount, estPx } = measureSection(sec, modOnly, snap, compact, fieldErrors);
      totalRows += rowCount;
      let bucket = byCat.get(sec.category);
      if (!bucket) {
        bucket = [];
        byCat.set(sec.category, bucket);
      }
      bucket.push({ sec, rowCount, estPx });
    }

    const baseEager = compact ? SETTINGS_EAGER_ROWS_COMPACT : SETTINGS_EAGER_ROWS_DESKTOP;
    let eagerRemaining = hasActiveFilter && totalRows <= SETTINGS_FILTERED_EAGER_MAX_ROWS
      ? totalRows
      : baseEager;

    if (!reconcile) {
      const catEls: HTMLElement[] = [];
      for (const cat of SETTINGS_CATEGORIES) {
        const items = byCat.get(cat.id);
        if (!items || items.length === 0) continue;
        const catEl = doc.createElement('section');
        catEl.className = 'imp-wb-settings-cat';
        catEl.dataset['category'] = cat.id;

        const h2 = doc.createElement('h2');
        h2.className = 'imp-wb-settings-cat-title';
        h2.textContent = cat.title;
        catEl.append(h2);

        let catEst = SETTINGS_CAT_TITLE_EST_PX + items.length * SETTINGS_CAT_GAP_PX;
        const sectionIds: string[] = [];
        for (const item of items) {
          catEst += item.estPx;
          sectionIds.push(item.sec.id);
          const take = Math.min(eagerRemaining, item.rowCount);
          eagerRemaining -= take;
          const rec = createSectionRecord(item.sec, snap, modOnly, item.rowCount, item.estPx, take, compact);
          sectionRecords.set(rec.id, rec);
          catEl.append(rec.el);
        }
        catEl.style.setProperty('--_cat-est', `${catEst}px`);
        const catRec: LazyCategoryRecord = { id: cat.id, el: catEl, titleEl: h2, sectionIds, estPx: catEst };
        categoryRecords.set(cat.id, catRec);
        syncCategoryLazyState(catRec);
        if (catEl.dataset['lazy'] !== 'mounted' && catEls.length > 0) {
          observeLazy(catEl, { kind: 'cat', cat: catRec });
        }
        catEls.push(catEl);
      }
      const hideDuringSwap = !page.hidden;
      if (hideDuringSwap) content.hidden = true;
      try {
        withHydrating(() => {
          content.replaceChildren(...catEls);
        });
      } finally {
        if (hideDuringSwap) content.hidden = false;
      }
      hasRenderedSections = true;
      invalidatedPaths.clear();
      return;
    }

    // Same-filter refresh: keep mounted chunks mounted and update only changed/invalidated rows.
    const nextSecIds = new Set<string>();
    const nextCatIds = new Set<SettingsCategoryId>();
    const desiredCats: HTMLElement[] = [];
    for (const cat of SETTINGS_CATEGORIES) {
      const items = byCat.get(cat.id);
      if (!items || items.length === 0) continue;
      nextCatIds.add(cat.id);
      let catRec = categoryRecords.get(cat.id);
      if (!catRec) {
        const catEl = doc.createElement('section');
        catEl.className = 'imp-wb-settings-cat';
        catEl.dataset['category'] = cat.id;
        const h2 = doc.createElement('h2');
        h2.className = 'imp-wb-settings-cat-title';
        h2.textContent = cat.title;
        catEl.append(h2);
        catRec = { id: cat.id, el: catEl, titleEl: h2, sectionIds: [], estPx: 0 };
        categoryRecords.set(cat.id, catRec);
      }
      let catEst = SETTINGS_CAT_TITLE_EST_PX + items.length * SETTINGS_CAT_GAP_PX;
      const sectionIds: string[] = [];
      const desiredSecs: HTMLElement[] = [catRec.titleEl];
      for (const item of items) {
        catEst += item.estPx;
        nextSecIds.add(item.sec.id);
        sectionIds.push(item.sec.id);
        const existing = sectionRecords.get(item.sec.id);
        const take = Math.min(eagerRemaining, item.rowCount);
        eagerRemaining -= take;
        if (existing && existing.category === cat.id) {
          reconcileSectionRecord(existing, item.sec, snap, modOnly, item.rowCount, item.estPx, compact);
          desiredSecs.push(existing.el);
        } else {
          if (existing) unobserveSection(existing);
          const rec = createSectionRecord(item.sec, snap, modOnly, item.rowCount, item.estPx, take, compact);
          sectionRecords.set(rec.id, rec);
          desiredSecs.push(rec.el);
        }
      }
      catRec.sectionIds = sectionIds;
      if (catRec.estPx !== catEst) {
        catRec.estPx = catEst;
        catRec.el.style.setProperty('--_cat-est', `${catEst}px`);
      }
      syncChildOrder(catRec.el, desiredSecs);
      syncCategoryLazyState(catRec);
      if (catRec.el.dataset['lazy'] !== 'mounted' && desiredCats.length > 0 && !observedTargets.has(catRec.el)) {
        observeLazy(catRec.el, { kind: 'cat', cat: catRec });
      }
      desiredCats.push(catRec.el);
    }
    for (const [id, rec] of [...sectionRecords]) {
      if (!nextSecIds.has(id)) {
        unobserveSection(rec);
        sectionRecords.delete(id);
      }
    }
    for (const [id, catRec] of [...categoryRecords]) {
      if (!nextCatIds.has(id)) {
        unobserveLazy(catRec.el);
        categoryRecords.delete(id);
      }
    }
    syncChildOrder(content, desiredCats);
    hasRenderedSections = true;
    invalidatedPaths.clear();
  };

  const refreshRawIfOpen = async (): Promise<void> => {
    if (!rawDialog?.open || !rawCode) return;
    try {
      const raw = await opts.api.getRawSettings();
      if (rawPathLabel) rawPathLabel.textContent = raw.file.path || 'config.toml';
      rawCode.code = raw.toml.length > 0 ? raw.toml : '# No user overrides yet (all settings at defaults).\n';
    } catch (err) {
      rawCode.code = `# Unable to read config.toml: ${err instanceof Error ? err.message : String(err)}\n`;
    }
  };

  const openRawTomlDialog = async (): Promise<void> => {
    if (rawDialog?.open) return;
    const dlg = doc.createElement('imp-dialog') as ImpDialog;
    dlg.id = 'workbench-settings-toml-dialog';
    dlg.title = 'User config.toml';
    dlg.description = 'Read-only sparse user configuration (secrets redacted).';
    dlg.size = 'lg';

    const metaRow = doc.createElement('div');
    metaRow.className = 'imp-wb-toml-meta';
    const pathSpan = doc.createElement('span');
    pathSpan.className = 'imp-wb-settings-path';
    pathSpan.textContent = opts.snapshot.peek()?.file.path ?? 'config.toml';
    const btnGroup = doc.createElement('div');
    btnGroup.className = 'imp-wb-setting-ctl-line';

    const copyBtn = doc.createElement('imp-button') as ImpButton;
    copyBtn.size = 'sm';
    copyBtn.variant = 'ghost';
    copyBtn.textContent = 'Copy path';
    copyBtn.addEventListener('click', () => {
      const p = pathSpan.textContent ?? '';
      if (p) void copyText(p).then((ok) => {
        if (ok) toast({ title: 'Copied config path', tone: 'neutral', durationMs: 1800, document: doc });
      });
    });

    const refBtn = doc.createElement('imp-button') as ImpButton;
    refBtn.size = 'sm';
    refBtn.variant = 'ghost';
    refBtn.textContent = 'Refresh';
    refBtn.addEventListener('click', () => { void refreshRawIfOpen(); });

    btnGroup.append(copyBtn, refBtn);
    metaRow.append(pathSpan, btnGroup);

    defineCodeBlock();
    const code = doc.createElement('imp-code-block') as ImpCodeBlock;
    code.language = 'toml';
    code.lineNumbers = true;
    code.code = '# Loading\u2026\n';

    dlg.append(metaRow, code);
    doc.body.append(dlg);
    rawDialog = dlg;
    rawCode = code;
    rawPathLabel = pathSpan;
    dlg.addEventListener('imp-close', () => {
      rawDialog = null;
      rawCode = null;
      rawPathLabel = null;
      dlg.remove();
      (tomlTriggerEl ?? tomlBtn).focus();
    }, { once: true });
    dlg.show();
    await refreshRawIfOpen();
  };

  filterInput.addEventListener('imp-input', () => {
    opts.setQuery(filterInput.value);
  }, { signal: opts.signal });

  modBtn.addEventListener('click', () => {
    opts.setModifiedOnly(!opts.modifiedOnly.peek());
  }, { signal: opts.signal });

  tomlBtn.addEventListener('click', () => {
    void openRawTomlDialog();
  }, { signal: opts.signal });

  const escAttr = (v: string): string =>
    typeof CSS !== 'undefined' && typeof CSS.escape === 'function' ? CSS.escape(v) : v.replace(/["\\]/g, '\\$&');
  const findSettingRow = (path: string): HTMLElement | null => {
    const scope = ensureFieldMaterialized(path)?.el ?? content;
    const direct = scope.querySelector<HTMLElement>(`[data-setting-path="${escAttr(path)}"]`);
    if (direct) return direct;
    if (LOGO_SETTING_PATHS.has(path)) {
      return scope.querySelector<HTMLElement>('[data-setting-group="ui.logo"]');
    }
    return null;
  };
  const findSettingFocusControl = (row: HTMLElement | null): HTMLElement | null => {
    if (!row) return null;
    for (const el of Array.from(row.querySelectorAll<HTMLElement>(
      '.imp-wb-setting-ctl :is(button, input:not([type="hidden"]), textarea, [tabindex="0"]):not([disabled]):not([aria-disabled="true"]):not([hidden])',
    ))) {
      const hiddenAnc = el.closest('[hidden], [popover]');
      if (!hiddenAnc || !row.contains(hiddenAnc)) return el;
    }
    return null;
  };

  const settingsFilterActive = computed(() => opts.query.value.trim().length > 0 || opts.modifiedOnly.value);
  registerPageSearch(page, {
    id: 'workbench.settings',
    label: 'Search Settings',
    placeholder: 'Search settings or #tag\u2026',
    version: searchVersion,
    filterActive: settingsFilterActive,
    getTags: () => SETTINGS_SEARCH_TAGS,
    getFilter: () => opts.query.peek(),
    applyFilter: (q) => { opts.setQuery(q); },
    clearFilter: () => {
      opts.setQuery('');
      if (opts.modifiedOnly.peek()) opts.setModifiedOnly(false);
    },
    getItems: () => buildSettingsSearchItems(opts.snapshot.peek(), {
      query: opts.query.peek(),
      modifiedOnly: opts.modifiedOnly.peek(),
      section: opts.section.peek(),
      includePairedDevices: isDevicesSectionVisible(),
      devices,
      onSelectField: (field) => {
        const row = findSettingRow(field.path);
        revealPageSearchTarget(row, {
          boundary: page,
          focusTarget: findSettingFocusControl(row),
          label: field.title || field.path,
          signal: opts.signal,
        });
      },
      onSelectDevices: () => {
        revealPageSearchTarget(devicesSec, {
          boundary: page,
          label: 'Paired Devices',
          signal: opts.signal,
        });
      },
      onSelectDevice: (device) => {
        const row = devicesSection.querySelector<HTMLElement>(`[data-device-id="${escAttr(device.device_id)}"]`) ?? devicesSec;
        revealPageSearchTarget(row, {
          boundary: page,
          label: device.label || device.device_id,
          signal: opts.signal,
        });
      },
    }),
  }, opts.signal);

  if (inShell) {
    page.dispatchEvent(new CustomEvent('imp-workbench-view-actions', {
      bubbles: true,
      detail: {
        view: 'settings',
        signal: opts.signal,
        actions: [
          {
            id: 'view-toml',
            icon: 'file',
            action: 'view-toml',
            ariaLabel: 'View TOML',
            title: 'View TOML',
            hasPopup: 'dialog',
            onActivate: () => { void openRawTomlDialog(); },
            onTriggerChange: (el: HTMLButtonElement | null) => { tomlTriggerEl = el; },
          },
        ],
      },
    }));
  }

  const setupClient =
    opts.pluginSetup === undefined && opts.api.getHello ? deviceApiClients.get(opts.api.getHello) : undefined;
  const ensureProviders = (): Promise<MountedProviderOnboarding | null> => {
    if (providersCtrl) return Promise.resolve(providersCtrl);
    if (opts.pluginSetup === false || (!opts.pluginSetup && !setupClient) || opts.signal.aborted) {
      return Promise.resolve(null);
    }
    if (!providersLoading) {
      providersLoading = import('./provider_onboarding.js')
        .then((mod) => {
          if (opts.signal.aborted) return null;
          const api = opts.pluginSetup || mod.createHttpProviderSetupApi(setupClient!);
          providersCtrl = mod.mountProviderOnboarding(providersSection, {
            api,
            getFilter: () => ({
              query: opts.query.peek(),
              modifiedOnly: opts.modifiedOnly.peek(),
              section: opts.section.peek(),
            }),
            isOffline: isOfflineNow,
            getMeta: (plugin) => {
              const snap = opts.snapshot.peek();
              if (!snap) return null;
              const sec = snap.sections.find(
                (s) => s.plugin === plugin || s.id === plugin || s.id === `plugins.${plugin}`,
              );
              return sec ? { title: sec.title, ...(sec.description ? { description: sec.description } : {}) } : null;
            },
            setEnabled: async (plugin, enabled) => {
              const path = `plugins.${plugin}.enabled`;
              let snap = opts.snapshot.peek();
              if (!snap) {
                snap = await opts.api.getSettings();
                if (opts.signal.aborted) return false;
                if (!opts.snapshot.peek()) opts.snapshot.value = snap;
              }
              if (findSettingField(snap, path)) {
                return commitOps([{ op: 'set', path, value: enabled }]);
              }
              await api.togglePlugin(plugin, enabled, opts.signal);
              return true;
            },
            onVisibilityChange: () => {
              if (!inSettingsRender && lastFilteredCount === 0 && opts.snapshot.peek() !== null) render();
            },
            signal: opts.signal,
          });
          return providersCtrl;
        })
        .catch(() => {
          providersLoading = null;
          return null;
        });
    }
    return providersLoading;
  };
  const refreshProviders = async (): Promise<void> => {
    const ctrl = await ensureProviders();
    if (ctrl && !opts.signal.aborted) await ctrl.refresh();
  };

  const reload = async (): Promise<void> => {
    const devicesPromise = hasDeviceApi ? refreshDevices({ reprobe: true }) : null;
    const providersPromise = providersCtrl ? providersCtrl.refresh() : null;
    try {
      const snap = await opts.api.getSettings();
      loadError = null;
      conflictState = null;
      clearAllDrafts();
      const sameSnap = opts.snapshot.peek() === snap;
      lastLocalSnap = snap;
      opts.snapshot.value = snap;
      if (sameSnap) render();
      opts.onSnapshotCommitted(snap, []);
      void refreshRawIfOpen();
    } catch (err) {
      loadError = err instanceof Error ? err.message : String(err);
      render();
    }
    if (devicesPromise) await devicesPromise;
    if (providersPromise) await providersPromise;
    await refreshOfflineStorage();
  };

  let lastOfflineFlag = opts.offline?.peek() === true;
  let stopRender: () => void;
  try {
    stopRender = effect(() => {
      const snap = opts.snapshot.value;
      void opts.query.value;
      void opts.modifiedOnly.value;
      void opts.section.value;
      void opts.defaultViewOptions?.value;
      void opts.emptyWorkspace?.value;
      const offNow = opts.offline?.value === true;
      const offChanged = offNow !== lastOfflineFlag;
      lastOfflineFlag = offNow;
      const isExternal = snap !== null && snap !== lastLocalSnap && !offChanged;
      lastLocalSnap = null;
      untrack(() => {
        render(isExternal);
        searchVersion.value = searchVersion.peek() + 1;
      });
    });
  } finally {
    page.hidden = false;
    cachedCompact = null;
  }

  let lastSyncPhase: SettingsSyncPhase | null = opts.syncPhase ? opts.syncPhase.peek() : null;
  const stopSyncPhase = opts.syncPhase
    ? effect(() => {
        const next = opts.syncPhase!.value;
        const prev = lastSyncPhase;
        lastSyncPhase = next;
        if (prev === next) return;
        untrack(() => {
          render();
          if (next === 'live' && prev !== 'live') {
            if (!opts.snapshot.peek()) {
              void reload();
            } else if (!selfRevoked) {
              void refreshDevices({ reprobe: helloState !== 'enabled', silent: devicesLoaded });
            }
          }
        });
      })
    : null;

  const win = doc.defaultView;
  if (win && typeof win.addEventListener === 'function') {
    win.addEventListener('offline', () => { render(); }, { signal: opts.signal });
    win.addEventListener('online', () => {
      if (opts.signal.aborted) return;
      render();
      if (!opts.snapshot.peek() && !isOfflineNow()) {
        void reload();
      } else if (!selfRevoked && !isOfflineNow()) {
        void refreshDevices({ reprobe: helloState !== 'enabled', silent: devicesLoaded });
      }
    }, { signal: opts.signal });
  }

  opts.signal.addEventListener('abort', () => {
    stopRender();
    stopSyncPhase?.();
    stopOfflineShell?.();
    stopOfflineStorage?.();
    cancelOfflineInit();
    clearLazySections();
    lazyObserver = null;
    fieldDrafts.clear();
    invalidatedPaths.clear();
    devicesFetchAc?.abort();
    devicesFetchAc = null;
    teardownPairingDialog(false);
    for (const [path, tok] of ownedAppearanceTokens) {
      if (pendingAppearanceTokens.get(path) === tok) {
        pendingAppearanceTokens.delete(path);
      }
    }
    ownedAppearanceTokens.clear();
    pendingAppearanceValues.clear();
    pendingFieldOps.clear();
    workingToasts.clear();
    while (commitQueue.length > 0) {
      const dropped = commitQueue.shift()!;
      for (const resolve of dropped.resolvers) resolve(false);
    }
    rawDialog?.remove();
    rawDialog = null;
  }, { once: true });

  let kickedInitialReload = false;
  if (!opts.snapshot.peek()) {
    if (opts.initialLoad) {
      void opts.initialLoad.then((snap) => {
        if (!snap && !opts.snapshot.peek() && !opts.signal.aborted) {
          void reload();
        }
      });
    } else {
      kickedInitialReload = true;
      void reload();
    }
  }

  if (hasDeviceApi && !kickedInitialReload && !opts.signal.aborted) {
    void refreshDevices({ reprobe: true });
  }
  if (!opts.signal.aborted) void ensureProviders();

  return {
    reload,
    refreshRawIfOpen,
    refreshDevices: (rOpts) => refreshDevices(rOpts),
    refreshProviders,
    refreshOfflineStorage: () => refreshOfflineStorage(),
    closePairingDialog: () => closePairingDialog(false),
    materializeSection,
    materializeCategory,
    materializeField: findSettingRow,
  };
}
