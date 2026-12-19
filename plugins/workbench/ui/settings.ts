// workbench.settings — Unified rolled-up core + plugin Settings over GET/PATCH /api/settings & GET /api/settings/raw.
import { type DrivableRegistry } from '@imp/core/drivable';
import { copyText } from '@imp/core/format';
import { KEYMAP_PRESET_IDS, type KeymapPresetId, canonicalizeChord } from '@imp/core/key';
import { type ReadonlySignal, type Signal, effect, untrack } from '@imp/core/reactive';
import {
  type ColorSchemePref,
  type ContrastPref,
  DENSITY_PRESETS,
  type DensityPreset,
  setTheme,
  setUserPrefs,
} from '@imp/theme';
import { type ImpBadge, defineBadge } from '@imp/components/badge';
import { type ImpButton, defineButton } from '@imp/components/button';
import { type ImpCallout, defineCallout } from '@imp/components/callout';
import { type ImpCodeBlock, defineCodeBlock } from '@imp/components/code_block';
import { type ImpConfirmGate, defineConfirmGate } from '@imp/components/confirm_gate';
import '@imp/components/dialog';
import type { ImpDialog } from '@imp/components/dialog';
import { type ImpInput, defineInput } from '@imp/components/input';
import { type ImpKbd, defineKbd } from '@imp/components/kbd';
import '@imp/components/select';
import type { ImpSelect } from '@imp/components/select';
import { type ImpStateCard, defineStateCard } from '@imp/components/state_card';
import { type ImpSwitch, defineSwitch } from '@imp/components/switch';
import { toast } from '@imp/components/toast';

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

export function filterSettingsSections(
  sections: readonly SettingsSectionView[],
  query: string,
  modifiedOnly: boolean,
  sectionFilter = '',
): readonly SettingsSectionView[] {
  const q = query.trim().toLowerCase();
  const secKey = sectionFilter.trim().toLowerCase();
  const out: SettingsSectionView[] = [];
  for (const sec of [...sections].sort((a, b) => a.order - b.order || a.id.localeCompare(b.id))) {
    if (secKey && sec.id.toLowerCase() !== secKey && sec.category.toLowerCase() !== secKey && (sec.plugin?.toLowerCase() ?? '') !== secKey) {
      continue;
    }
    const secHit = q.length > 0 && (
      sec.title.toLowerCase().includes(q) ||
      sec.id.toLowerCase().includes(q) ||
      (sec.description?.toLowerCase().includes(q) ?? false)
    );
    const enabledMatches = Boolean(
      sec.enabledField &&
      (!modifiedOnly || sec.enabledField.modified) &&
      (secHit || matchesQuery(sec.enabledField, q)),
    );
    const fields = sec.fields.filter((f) => (!modifiedOnly || f.modified) && (secHit || matchesQuery(f, q)));
    if (fields.length > 0 || enabledMatches) {
      out.push({
        ...sec,
        fields,
      });
    }
  }
  return out;
}

/** Extracts active v2 shortcut overrides from `ui.shortcuts` (strict 2 built-ins unless explicitly overridden). */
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

  hooks.applyShortcuts(extractShortcutOverrides(snapshot));
  hooks.setPendingRestart(snapshot.pendingRestartKeys);

  const fbGroup = findSettingField(snapshot, 'plugins.feedback.enabled');
  const fbScript = findSettingField(snapshot, 'ui.feedback.script');
  const hasScript = typeof fbScript?.effectiveValue === 'string' && fbScript.effectiveValue.trim().length > 0;
  if (fbGroup && typeof fbGroup.effectiveValue === 'boolean') {
    hooks.setFeedbackEnabled(fbGroup.effectiveValue || hasScript);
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

export interface WorkbenchSettingsApi {
  getSettings(): Promise<SettingsSnapshot>;
  getRawSettings(): Promise<RawSettingsResponse>;
  patchSettings(baseHash: string, ops: readonly SettingsPatchOp[]): Promise<SettingsPatchOutcome>;
  requestRestart(): Promise<boolean>;
}

export interface WorkbenchSettingsOptions {
  readonly api: WorkbenchSettingsApi;
  readonly snapshot: Signal<SettingsSnapshot | null>;
  readonly query: ReadonlySignal<string>;
  readonly modifiedOnly: ReadonlySignal<boolean>;
  readonly section: ReadonlySignal<string>;
  readonly drivables?: DrivableRegistry;
  readonly initialLoad?: Promise<SettingsSnapshot | null>;
  readonly setQuery: (q: string) => void;
  readonly setModifiedOnly: (on: boolean) => void;
  readonly setSection?: (section: string) => void;
  readonly onSnapshotCommitted: (snap: SettingsSnapshot, changedPaths: readonly string[]) => void;
  readonly signal: AbortSignal;
}

export interface MountedWorkbenchSettings {
  reload(): Promise<void>;
  refreshRawIfOpen(): Promise<void>;
}

const GROUP_KIND_LABELS: Readonly<Record<string, string>> = Object.freeze({
  capability: 'Capability',
  policy: 'Policy',
  adapter: 'Adapter',
  observer: 'Observer',
});

export function mountWorkbenchSettings(root: HTMLElement, opts: WorkbenchSettingsOptions): MountedWorkbenchSettings {
  defineInput();
  defineButton();
  defineBadge();
  defineSwitch();
  defineKbd();
  defineCallout();
  defineConfirmGate();
  defineCodeBlock();
  defineStateCard();

  const doc = root.ownerDocument;
  const page = doc.createElement('div');
  page.className = 'imp-wb-settings';
  page.dataset['widget'] = 'workbench.settings';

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

  const tomlBtn = doc.createElement('imp-button') as ImpButton;
  tomlBtn.size = 'sm';
  tomlBtn.variant = 'ghost';
  tomlBtn.dataset['action'] = 'view-toml';
  tomlBtn.textContent = 'View TOML';

  bar.append(filterInput, modBtn, tomlBtn);

  const fileRow = doc.createElement('div');
  fileRow.className = 'imp-wb-settings-file';
  const filePathEl = doc.createElement('span');
  filePathEl.className = 'imp-wb-settings-path';
  filePathEl.dataset['part'] = 'file-caption';
  fileRow.append(filePathEl);

  headInner.append(bar, fileRow);
  head.append(headInner);

  const body = doc.createElement('div');
  body.className = 'imp-wb-settings-body';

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

  const content = doc.createElement('div');
  content.className = 'imp-wb-settings-cat';
  content.dataset['part'] = 'sections';

  const confirmGate = doc.createElement('imp-confirm-gate') as ImpConfirmGate;
  confirmGate.id = 'workbench-settings-confirm';
  confirmGate.reversibility = 'one-way';
  confirmGate.tone = 'warn';

  body.append(conflictBanner, restartBanner, content);
  page.append(head, body, confirmGate);
  root.replaceChildren(page);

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
  let conflictState: {
    readonly message: string;
    readonly freshSnapshot?: SettingsSnapshot;
    readonly pendingOps: readonly SettingsPatchOp[];
  } | null = null;
  let rawDialog: ImpDialog | null = null;
  let rawCode: ImpCodeBlock | null = null;
  let rawPathLabel: HTMLElement | null = null;

  const askOneWayConfirm = (title: string, description: string, confirmLabel: string): Promise<boolean> =>
    new Promise((resolve) => {
      confirmGate.title = title;
      confirmGate.description = description;
      confirmGate.confirmLabel = confirmLabel;
      confirmGate.cancelLabel = 'Cancel';
      confirmGate.onConfirm = null;
      confirmGate.onCancel = null;
      const onClose = (ev: Event): void => {
        const detail = (ev as CustomEvent<{ confirmed?: boolean }>).detail;
        resolve(Boolean(detail?.confirmed));
      };
      confirmGate.addEventListener('imp-close', onClose, { once: true });
      confirmGate.open = true;
    });

  const needsOneWayConfirm = (field: SettingFieldView): boolean =>
    field.door === 'one-way' || field.owner.groupKind === 'policy';

  interface UndoInfo {
    readonly path: string;
    readonly restoreOp: SettingsPatchOp;
    readonly label: string;
  }

  interface QueuedCommit {
    ops: readonly SettingsPatchOp[];
    undoInfo?: UndoInfo;
    errorOwnerPath?: string;
    appearanceTokens: Map<AppearanceSettingPath, number>;
    readonly resolvers: Array<(ok: boolean) => void>;
  }

  const ownedAppearanceTokens = new Map<AppearanceSettingPath, number>();
  const pendingAppearanceValues = new Map<AppearanceSettingPath, unknown>();
  const commitQueue: QueuedCommit[] = [];
  let commitDraining = false;
  let queuedBaseSnapshot: SettingsSnapshot | null = null;
  let deferredRender = false;
  let lastRenderQuery = '';
  let lastRenderModOnly = false;
  let lastRenderSection = '';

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
      return false;
    }
    let res: SettingsPatchOutcome;
    try {
      res = await opts.api.patchSettings(cur.file.baseHash, item.ops);
    } catch (err) {
      const msg = err instanceof Error && err.message ? err.message : 'Network error saving setting.';
      const targetKey = item.errorOwnerPath ?? item.ops[0]?.path ?? '';
      if (targetKey) fieldErrors.set(targetKey, msg);
      rollbackAppearanceTokens(item.appearanceTokens, cur);
      toast({ title: msg, tone: 'danger', durationMs: 4500, document: doc });
      render();
      return false;
    }
    if (res.ok) {
      conflictState = null;
      if (item.errorOwnerPath) fieldErrors.delete(item.errorOwnerPath);
      for (const op of item.ops) fieldErrors.delete(op.path);
      settleAppearanceTokens(item.appearanceTokens);
      queuedBaseSnapshot = res.snapshot;
      if (commitQueue.length === 0) {
        queuedBaseSnapshot = null;
        opts.snapshot.value = res.snapshot;
        opts.onSnapshotCommitted(res.snapshot, res.changedPaths);
      }
      if (item.undoInfo) {
        const ui = item.undoInfo;
        toast({
          title: ui.label,
          tone: 'neutral',
          durationMs: 5000,
          undo: async () => {
            await commitOps([ui.restoreOp], undefined, item.errorOwnerPath);
          },
          document: doc,
        });
      }
      void refreshRawIfOpen();
      return true;
    }

    if (res.code === 'E_CONFIG_CHANGED') {
      const authoritative = res.snapshot ?? cur;
      queuedBaseSnapshot = null;
      rollbackAppearanceTokens(item.appearanceTokens, authoritative);
      while (commitQueue.length > 0) {
        const dropped = commitQueue.shift()!;
        rollbackAppearanceTokens(dropped.appearanceTokens, authoritative);
        for (const resolve of dropped.resolvers) resolve(false);
      }
      if (res.snapshot) {
        for (const path of APPEARANCE_SETTING_PATHS) {
          const field = findSettingField(res.snapshot, path);
          if (field) applyAppearanceValue(path as AppearanceSettingPath, field.effectiveValue);
        }
      }
      conflictState = {
        message: res.error || 'config.toml was modified externally. Reload before applying further edits.',
        pendingOps: item.ops,
        ...(res.snapshot ? { freshSnapshot: res.snapshot } : {}),
      };
      render();
      return false;
    }

    rollbackAppearanceTokens(item.appearanceTokens, cur);
    const fallbackKey = item.errorOwnerPath ?? item.ops[0]?.path ?? '';
    if (res.diagnostics.length > 0) {
      for (const d of res.diagnostics) {
        const key = item.errorOwnerPath ?? (d.path || fallbackKey);
        if (key) fieldErrors.set(key, d.message);
      }
    } else if (fallbackKey) {
      fieldErrors.set(fallbackKey, res.error);
    }
    toast({ title: res.error || 'Unable to update setting', tone: 'danger', durationMs: 4500, document: doc });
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
    // Apply visual appearance prefs synchronously on the user's click/keydown frame before any network I/O.
    const appearanceTokens = applyOptimisticAppearance(ops, cur);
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
      commitQueue.push({
        ops,
        ...(undoInfo ? { undoInfo } : {}),
        ...(errorOwnerPath ? { errorOwnerPath } : {}),
        appearanceTokens,
        resolvers: [resolve],
      });
      void drainCommitQueue();
    });
  };

  const resetField = async (field: SettingFieldView): Promise<void> => {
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
            restoreOp: { op: 'set', path: field.path, value: prevValue },
            label: `Reset ${field.title}`,
          }
        : undefined,
    );
  };

  const setMapEntry = async (field: SettingFieldView, key: string, value: unknown): Promise<boolean> => {
    const leafPath = formatSettingLeafPath(field.path, key);
    if (needsOneWayConfirm(field)) {
      const ok = await askOneWayConfirm(
        `Update ${field.title}?`,
        `Applies a policy/security change to ${leafPath} in user config.toml.`,
        'Apply change',
      );
      if (!ok) {
        render();
        return false;
      }
    }
    return commitOps([{ op: 'set', path: leafPath, value }], undefined, field.path);
  };

  const removeMapEntry = async (field: SettingFieldView, key: string): Promise<boolean> => {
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
            restoreOp: { op: 'set', path: leafPath, value: prevLeaf },
            label: `Removed ${key} from ${field.title}`,
          }
        : undefined,
      field.path,
    );
  };

  const setFieldValue = async (field: SettingFieldView, value: unknown): Promise<boolean> => {
    if (needsOneWayConfirm(field)) {
      const ok = await askOneWayConfirm(
        `Update ${field.title}?`,
        `Applies a policy/security change to ${field.path} in user config.toml.`,
        'Apply change',
      );
      if (!ok) {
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
    const disabled = field.locked || !(opts.snapshot.peek()?.file.writable ?? true);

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
    } else if (field.control === 'enum') {
      const sel = doc.createElement('imp-select') as ImpSelect;
      const enumVals = extractEnumOptions(field.schema);
      const nullable = isSchemaNullable(field.schema);
      sel.options = [
        ...(nullable ? [{ value: '', label: 'None' }] : []),
        ...enumVals.map((v) => ({ value: v, label: v })),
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
      inp.value = initial;
      const commitNum = (): void => {
        const raw = inp.value.trim();
        if (raw === lastCommitted) return;
        if (raw === '') {
          if (nullable) {
            lastCommitted = raw;
            void setFieldValue(field, null);
          } else {
            inp.value = lastCommitted;
          }
          return;
        }
        const parsed = field.control === 'integer' ? Number.parseInt(raw, 10) : Number(raw);
        if (!Number.isFinite(parsed) || (field.control === 'integer' && String(parsed) !== raw)) {
          fieldErrors.set(field.path, `Expected a valid ${field.control}.`);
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
        const kbd = doc.createElement('imp-kbd') as ImpKbd;
        kbd.chord = cur;
        line.append(kbd);
      }
      const inp = doc.createElement('imp-input') as ImpInput;
      inp.type = 'text';
      inp.size = 'sm';
      inp.disabled = disabled;
      inp.placeholder = 'Unbound';
      inp.value = cur;
      inp.dataset['settingInput'] = field.path;
      inp.setAttribute('aria-label', field.title);
      const commitChord = (): void => {
        const raw = inp.value.trim();
        if (raw === cur) return;
        if (raw === '') {
          void setFieldValue(field, '');
          return;
        }
        const canon = canonicalizeChord(raw);
        if (!canon) {
          fieldErrors.set(field.path, `Invalid chord "${raw}".`);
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
        add.dataset['settingInput'] = field.path;
        add.setAttribute('aria-label', `Add ${field.title}`);
        add.addEventListener('keydown', (ev: KeyboardEvent) => {
          if (ev.key === 'Enter') {
            ev.preventDefault();
            const v = add.value.trim();
            if (!v || list.includes(v)) return;
            add.value = '';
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
        keyInp.dataset['settingMapKey'] = field.path;
        keyInp.setAttribute('aria-label', `${field.title} key`);
        const valInp = doc.createElement('imp-input') as ImpInput;
        valInp.type = 'text';
        valInp.size = 'sm';
        valInp.placeholder = isChordMap ? 'Chord (e.g. g c)' : 'Value';
        valInp.dataset['settingMapValue'] = field.path;
        valInp.setAttribute('aria-label', `${field.title} value`);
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
              fieldErrors.set(field.path, `Invalid chord "${rawV}".`);
              render();
              return;
            }
            void setMapEntry(field, k, canon);
            return;
          }
          const parsed = parseRecordMapEntryValue(field.schema, rawV);
          if (!parsed.ok) {
            fieldErrors.set(field.path, parsed.error);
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
      inp.value = initial;
      if (nullable) inp.placeholder = 'Default (none)';
      const commitStr = (): void => {
        if (inp.value === lastCommitted) return;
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
      resetBtn.addEventListener('click', () => { void resetField(field); });
      line.append(resetBtn);
    }

    if (line.childNodes.length > 0) wrap.append(line);
    return wrap;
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
      rb.dataset['part'] = 'reload-mode';
      rb.textContent = 'On restart';
      titleLine.append(rb);
    }

    if (field.owner.groupKind) {
      const gb = doc.createElement('imp-badge') as ImpBadge;
      gb.size = 'sm';
      gb.tone = field.owner.groupKind === 'policy' ? 'warn' : 'neutral';
      gb.textContent = GROUP_KIND_LABELS[field.owner.groupKind] ?? field.owner.groupKind;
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

  const render = (): void => {
    const snap = opts.snapshot.peek();
    const q = opts.query.peek();
    const modOnly = opts.modifiedOnly.peek();
    const secFilter = opts.section.peek();

    if (filterInput.value !== q && doc.activeElement !== filterInput.inputElement) {
      filterInput.value = q;
    }
    modBtn.variant = modOnly ? 'secondary' : 'outline';
    modBtn.setAttribute('aria-pressed', modOnly ? 'true' : 'false');

    if (!snap) {
      filePathEl.textContent = loadError ? 'Unable to load settings' : 'Loading settings\u2026';
      conflictBanner.hidden = true;
      restartBanner.hidden = true;
      content.replaceChildren();
      if (loadError) {
        const sc = doc.createElement('imp-state-card') as ImpStateCard;
        sc.kind = 'error';
        sc.title = 'Could not load settings';
        sc.description = loadError;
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

    const overrides = snap.file.overrideCount;
    const modCount = countModifiedFields(snap);
    modBtnLabel.data = `Modified (${modCount})`;
    filePathEl.textContent = `${snap.file.path || 'config.toml'} \u00b7 ${overrides} ${overrides === 1 ? 'override' : 'overrides'}`;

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
        if (cs.freshSnapshot) {
          opts.snapshot.value = cs.freshSnapshot;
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
        btn.addEventListener('click', () => {
          void askOneWayConfirm(
            'Restart Impromptu UI?',
            `Applies pending changes to ${snap.pendingRestartKeys.join(', ')}.`,
            'Restart now',
          ).then((ok) => {
            if (ok) void opts.api.requestRestart();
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
    deferredRender = false;
    lastRenderQuery = q;
    lastRenderModOnly = modOnly;
    lastRenderSection = secFilter;

    const filtered = filterSettingsSections(snap.sections, q, modOnly, secFilter);
    content.replaceChildren();
    if (filtered.length === 0) {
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

    for (const cat of SETTINGS_CATEGORIES) {
      const secs = filtered.filter((s) => s.category === cat.id);
      if (secs.length === 0) continue;
      const catEl = doc.createElement('section');
      catEl.className = 'imp-wb-settings-cat';
      catEl.dataset['category'] = cat.id;

      const h2 = doc.createElement('h2');
      h2.className = 'imp-wb-settings-cat-title';
      h2.textContent = cat.title;
      catEl.append(h2);

      for (const sec of secs) {
        const secEl = doc.createElement('div');
        secEl.className = 'imp-wb-settings-sec';
        secEl.dataset['sectionId'] = sec.id;

        const secHead = doc.createElement('div');
        secHead.className = 'imp-wb-settings-sec-head';
        const secText = doc.createElement('div');
        const h3 = doc.createElement('h3');
        h3.className = 'imp-wb-settings-sec-title';
        h3.textContent = sec.title;
        secText.append(h3);
        if (sec.description) {
          const p = doc.createElement('p');
          p.className = 'imp-wb-settings-sec-desc';
          p.textContent = sec.description;
          secText.append(p);
        }
        secHead.append(secText);
        secEl.append(secHead);

        if (sec.enabledField && (!modOnly || sec.enabledField.modified)) {
          secEl.append(buildFieldRow(sec.enabledField));
        }
        for (const field of sec.fields) {
          secEl.append(buildFieldRow(field));
        }
        catEl.append(secEl);
      }
      content.append(catEl);
    }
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
      tomlBtn.focus();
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

  const reload = async (): Promise<void> => {
    try {
      const snap = await opts.api.getSettings();
      loadError = null;
      conflictState = null;
      opts.snapshot.value = snap;
      opts.onSnapshotCommitted(snap, []);
      void refreshRawIfOpen();
    } catch (err) {
      loadError = err instanceof Error ? err.message : String(err);
      render();
    }
  };

  const stopRender = effect(() => {
    void opts.snapshot.value;
    void opts.query.value;
    void opts.modifiedOnly.value;
    void opts.section.value;
    untrack(render);
  });

  opts.signal.addEventListener('abort', () => {
    stopRender();
    for (const [path, tok] of ownedAppearanceTokens) {
      if (pendingAppearanceTokens.get(path) === tok) {
        pendingAppearanceTokens.delete(path);
      }
    }
    ownedAppearanceTokens.clear();
    pendingAppearanceValues.clear();
    while (commitQueue.length > 0) {
      const dropped = commitQueue.shift()!;
      for (const resolve of dropped.resolvers) resolve(false);
    }
    rawDialog?.remove();
    rawDialog = null;
  }, { once: true });

  if (!opts.snapshot.peek()) {
    if (opts.initialLoad) {
      void opts.initialLoad.then((snap) => {
        if (!snap && !opts.snapshot.peek() && !opts.signal.aborted) {
          void reload();
        }
      });
    } else {
      void reload();
    }
  }

  return { reload, refreshRawIfOpen };
}
