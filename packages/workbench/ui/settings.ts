// workbench.settings — Unified rolled-up core + plugin Settings over GET/PATCH /api/settings & GET /api/settings/raw.
import type { ImpClient } from '@imp/core/host/client';
import { mintClientOpId } from '@imp/core/dispatch';
import { type DrivableRegistry } from '@imp/core/drivable';
import { ensureFocusVisible, registerEscapePreemptor } from '@imp/core/focus';
import { MISSING_VALUE, copyText, formatBytes, formatDate, formatRelativeTime } from '@imp/core/format';
import {
  type KeyPlatform,
  type KeymapPresetId,
  KEYMAP_PRESET_IDS,
  canonicalizeChord,
  detectPlatform,
  eventToStroke,
  formatChord,
  validateBindings,
} from '@imp/core/key';
import { LOADING_DELAY_MS, tierDurationMs, withHydrating } from '@imp/core/motion';
import { type ReadonlySignal, type Signal, computed, effect, signal, untrack } from '@imp/core/reactive';
import type { ShellWarmState } from './ios_shell_warm';
import { type OfflineCacheStats, UNAVAILABLE_OFFLINE } from './offline_cache';
import {
  type WorkbenchNavLayout,
  type WorkbenchPageDescriptor,
  normalizeWorkbenchNavLayout,
  resolveWorkbenchNav,
  sameWorkbenchNavLayout,
  setWorkbenchNavPinned,
} from './pages';
import type { BackgroundCapabilitySnapshot } from './push_client';
import type { PushMode } from '@imp/core/host/platform';
import {
  DENSITY_PRESETS,
  type DensityPreset,
  type ResolvedTheme,
  getResolvedTheme,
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
import { createDisclosureState, reconcileDisclosureChildren } from '@imp/components/row_helpers';
import { attachKeyboardScrollAnchor } from '@imp/components/scroll_helpers';
import { type StickySectionsHandle, attachStickySections } from '@imp/components/section';
import '@imp/components/select';
import type { ImpSelect } from '@imp/components/select';
import { defineSkeleton } from '@imp/components/skeleton';
import { type ImpStateCard, defineStateCard } from '@imp/components/state_card';
import { type ImpSwitch, defineSwitch } from '@imp/components/switch';
import {
  type PageSearchItem,
  type PageSearchTag,
  isPlainEscape,
  makeEl,
  matchesSearchTags,
  registerPageSearch,
  sanitizeNodeSearchTag,
  splitSearchTagTokens,
} from '@imp/components/omnibox_helpers';
import { type ImpToast, createWorkingToasts, toast } from '@imp/components/toast';
import type { RevealPageSearchTargetOptions } from './omnibox';
import { getLoadedOmniboxModule, loadOmniboxModule } from './omnibox_bar';
import {
  DEFAULT_WORKBENCH_SHORTCUTS,
  PLUGIN_SHORTCUTS_SECTION_ID,
  SHELL_LOGO_DEFAULT_BG as DEFAULT_LOGO_BG,
  SHELL_LOGO_DEFAULT_FG as DEFAULT_LOGO_FG,
  SHELL_LOGO_REV as LOGO_ASSET_REV,
  SHORTCUTS_SECTION_ID,
  type ShortcutDoor,
  type ShortcutPlatform,
  type WorkbenchPluginShortcutDecl,
  applyShellSnapshotEffects,
  attachShellThemeLogoSync as attachThemeLogoSync,
  extractShellShortcutOverrides as extractShortcutOverrides,
  findSettingField,
  hasConfiguredFeedbackDestination,
  isShortcutDefaultMuted,
  isShortcutWholesaleUnbind,
  normalizeShellLogoHex as normalizeLogoHexColor,
  parseShortcutOverrideEntries,
  readShellLogoOverrides,
  resolveFeedbackEnabled,
  resolveShellThemeLogo as resolveThemeLogoColors,
  shellThemeTokenToHex as themeColorTokenToHex,
  syncShellLogoLinks,
  writeShellLogoOverrides,
} from './shell';

export {
  DEFAULT_LOGO_BG,
  DEFAULT_LOGO_FG,
  LOGO_ASSET_REV,
  attachThemeLogoSync,
  extractShortcutOverrides,
  findSettingField,
  hasConfiguredFeedbackDestination,
  normalizeLogoHexColor,
  resolveFeedbackEnabled,
  resolveThemeLogoColors,
  themeColorTokenToHex,
};
import type { LinkedWorkbenchInfo, SpaceInfo } from './pages';
import type {
  FirstRunOnboardingConfig,
  MountedProviderOnboarding,
  ProviderOnboardingOptions,
  ProviderSetupApi,
  ProviderSetupCache,
  ProviderSetupOverview,
  UpdatePolicy,
} from './provider_onboarding';
import type { CloudLauncherStep, CloudSettingsAction, CloudSettingsApi, MountedCloudSettings } from './cloud_launcher';
import type { MountedSpacesSettings, SpacesSettingsApi } from './spaces_settings';
import type { MountedVersionsSection, VersionsApi, VersionsModule, WorkbenchVersionsOptions } from './versions';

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

export interface ShortcutDiagnostic {
  readonly code: string;
  readonly severity: 'error' | 'warning' | 'info';
  readonly path: string;
  readonly plugin?: string;
  readonly command?: string;
  readonly chord?: string;
  readonly existingPlugin?: string;
  readonly existingCommand?: string;
  readonly existingChord?: string;
  readonly platform?: KeyPlatform;
  readonly message: string;
}

export interface InactivePluginShortcuts {
  readonly plugin: string;
  readonly path: string;
  readonly reason: 'disabled' | 'not_installed';
  readonly overrides: Readonly<Record<string, unknown>>;
}

export interface StructuredShortcutOverride {
  readonly chord: string;
  readonly when?: string;
  readonly args?: Readonly<Record<string, unknown>>;
  readonly platform?: ShortcutPlatform;
}

export type ShortcutOverrideValue =
  | string
  | readonly string[]
  | StructuredShortcutOverride
  | readonly StructuredShortcutOverride[];

export interface SettingsSnapshot {
  readonly file: SettingsFileView;
  readonly pendingRestartKeys: readonly string[];
  readonly allowRestart: boolean;
  readonly sections: readonly SettingsSectionView[];
  readonly unmodeledSections: readonly string[];
  readonly warnings?: readonly ShortcutDiagnostic[];
  readonly inactiveShortcutOverrides?: readonly InactivePluginShortcuts[];
  readonly values?: Readonly<Record<string, unknown>>;
  readonly meta?: Readonly<Record<string, SettingsValueMeta>>;
}

/** Sparse per-field provenance/lock/secret metadata emitted by `GET /api/settings?view=values`. */
export interface SettingsValueMeta {
  readonly source?: SettingSource;
  readonly modified?: boolean;
  readonly sourceLabel?: string;
  readonly locked?: boolean;
  readonly lockReason?: string;
  readonly secretState?: SecretState;
  readonly pendingRestart?: boolean;
  readonly userValue?: unknown;
}

/** Compact live-values payload returned by `GET /api/settings?view=values` (`< 8 KiB`). */
export interface SettingsValuesResponse {
  readonly view: 'values';
  readonly schemaHash: string;
  readonly file: SettingsFileView;
  readonly pendingRestartKeys: readonly string[];
  readonly allowRestart: boolean;
  /** Two-level map `{ [prefix]: { [leaf]: effectiveValue } }` (path is `prefix ? `${prefix}.${leaf}` : leaf`). */
  readonly values: Readonly<Record<string, Readonly<Record<string, unknown>>>>;
  readonly unmodeledSections?: readonly string[];
  readonly warnings?: readonly ShortcutDiagnostic[];
  readonly inactiveShortcutOverrides?: readonly InactivePluginShortcuts[];
  readonly meta?: Readonly<Record<string, SettingsValueMeta>>;
  /** `schemaHash`-keyed ordinals of fields with `source === 'user' && modified` matching default (or derived parent). */
  readonly userDefaults?: readonly number[];
}

/** Static field-catalog payload returned by `GET /api/settings?view=schema` (zero live values/secrets). */
export interface SettingsSchemaResponse {
  readonly view: 'schema';
  readonly schemaHash: string;
  readonly sections: readonly SettingsSectionView[];
}

function revealSearchTargetLazy(
  target: HTMLElement | null | undefined,
  opts: RevealPageSearchTargetOptions,
  onRevealed?: () => void,
): void {
  const loaded = getLoadedOmniboxModule();
  if (loaded) {
    loaded.revealPageSearchTarget(target, opts);
    onRevealed?.();
    return;
  }
  if (target?.isConnected && !opts.signal?.aborted) {
    target.setAttribute('data-imp-search-highlight', '');
    opts.signal?.addEventListener('abort', () => target.removeAttribute('data-imp-search-highlight'), { once: true });
    const focusEl = opts.focusTarget?.isConnected ? opts.focusTarget : target;
    focusEl.focus({ preventScroll: true });
  }
  void loadOmniboxModule().then((m) => {
    if (!opts.signal?.aborted) {
      m.revealPageSearchTarget(target, opts);
      onRevealed?.();
    }
  }).catch(() => undefined);
}

function isPlainSettingsObj(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null && !Array.isArray(v);
}

/**
 * Losslessly merges a `GET /api/settings?view=schema` catalog with a matching
 * `GET /api/settings?view=values` payload into a full {@link SettingsSnapshot}.
 * Returns `null` when `schemaHash` does not match so callers can fall back to `?view=all`.
 */
export function mergeSettingsSchemaAndValues(
  schema: SettingsSchemaResponse,
  values: SettingsValuesResponse,
): SettingsSnapshot | null {
  if (!schema.schemaHash || schema.schemaHash !== values.schemaHash) return null;
  const flat = new Map<string, unknown>();
  if (isPlainSettingsObj(values.values)) {
    for (const [pref, group] of Object.entries(values.values)) {
      if (!isPlainSettingsObj(group)) continue;
      for (const [leaf, val] of Object.entries(group)) {
        flat.set(pref ? `${pref}.${leaf}` : leaf, val);
      }
    }
  }
  const metaMap = isPlainSettingsObj(values.meta) ? values.meta : {};
  const udSet = new Set<number>(Array.isArray(values.userDefaults) ? values.userDefaults : []);
  const ordered: Array<{ readonly field: Record<string, unknown>; readonly inVals: boolean; readonly hasMetaUv: boolean }> = [];
  let idx = 0;
  const hydrateField = (raw: SettingFieldView): SettingFieldView => {
    const myIdx = idx++;
    const rec: Record<string, unknown> = { ...(raw as unknown as Record<string, unknown>) };
    const isSecret = rec['secret'] === true;
    delete rec['secret'];
    const path = raw.path;
    const inVals = flat.has(path);
    const inUd = udSet.has(myIdx);
    const m = Object.prototype.hasOwnProperty.call(metaMap, path) ? metaMap[path] : undefined;
    const source: SettingSource = m?.source ?? (inVals || inUd ? 'user' : 'default');
    const modified = m?.modified ?? (inVals || inUd);
    const locked = m?.locked === true;
    const sourceLabel = m?.sourceLabel;
    const lockReason = m?.lockReason !== undefined
      ? (m.lockReason || undefined)
      : (locked && sourceLabel ? `Set by ${sourceLabel}` : undefined);
    rec['source'] = source;
    rec['modified'] = modified;
    rec['locked'] = locked;
    rec['pendingRestart'] = m?.pendingRestart === true;
    if (sourceLabel !== undefined) rec['sourceLabel'] = sourceLabel;
    if (lockReason !== undefined) rec['lockReason'] = lockReason;
    const hasMetaUv = Boolean(m && Object.prototype.hasOwnProperty.call(m, 'userValue'));
    if (isSecret) {
      rec['secretState'] = m?.secretState ?? { configured: false, source: 'none' };
      delete rec['effectiveValue'];
      delete rec['userValue'];
    } else {
      const ev = inVals ? flat.get(path) : raw.defaultValue;
      rec['effectiveValue'] = ev;
      if (hasMetaUv) {
        if (m!.userValue !== null && m!.userValue !== undefined) rec['userValue'] = m!.userValue;
      } else if (source === 'user') {
        rec['userValue'] = ev;
      }
    }
    ordered.push({ field: rec, inVals, hasMetaUv });
    return rec as unknown as SettingFieldView;
  };
  const sections = schema.sections.map((sec) => ({
    ...sec,
    ...(sec.enabledField ? { enabledField: hydrateField(sec.enabledField) } : {}),
    fields: sec.fields.map(hydrateField),
  }));
  // Reconstruct omitted modified parent objects (deepest first) from their modified child fields.
  const byLenDesc = [...ordered].sort(
    (a, b) => String(b.field['path']).length - String(a.field['path']).length,
  );
  for (const entry of byLenDesc) {
    const f = entry.field;
    if (entry.inVals || f['modified'] !== true || f['secretState'] !== undefined) continue;
    const pref = `${String(f['path'])}.`;
    const kids = ordered.filter((c) => String(c.field['path']).startsWith(pref));
    if (kids.length === 0) continue;
    kids.sort((a, b) => String(a.field['path']).length - String(b.field['path']).length);
    const base: Record<string, unknown> = {};
    for (const c of kids) {
      if (c.field['modified'] !== true || c.field['effectiveValue'] === undefined) continue;
      const segs = String(c.field['path']).slice(pref.length).split('.');
      if (segs.some((k) => k === '__proto__' || k === 'constructor' || k === 'prototype')) continue;
      let cur = base;
      for (let i = 0; i < segs.length - 1; i++) {
        const k = segs[i]!;
        cur[k] = isPlainSettingsObj(cur[k]) ? { ...cur[k] } : {};
        cur = cur[k] as Record<string, unknown>;
      }
      cur[segs[segs.length - 1]!] = c.field['effectiveValue'];
    }
    f['effectiveValue'] = base;
    if (!entry.hasMetaUv && f['source'] === 'user') f['userValue'] = base;
  }
  return {
    file: values.file,
    pendingRestartKeys: Array.isArray(values.pendingRestartKeys) ? values.pendingRestartKeys : [],
    allowRestart: Boolean(values.allowRestart),
    sections,
    unmodeledSections: Array.isArray(values.unmodeledSections) ? values.unmodeledSections : [],
    ...(Array.isArray(values.warnings) ? { warnings: values.warnings } : {}),
    ...(Array.isArray(values.inactiveShortcutOverrides) ? { inactiveShortcutOverrides: values.inactiveShortcutOverrides } : {}),
  };
}

export interface RawSettingsResponse {
  readonly file: SettingsFileView;
  readonly toml: string;
}

export type SettingsPatchOp =
  | { readonly op: 'set'; readonly path: string; readonly value: unknown }
  | { readonly op: 'unset'; readonly path: string };

export interface SettingsPatchOptions {
  readonly validateOnly?: boolean;
  readonly signal?: AbortSignal;
}

export interface SettingDiagnostic {
  readonly path: string;
  readonly code: string;
  readonly message: string;
  readonly lockReason?: string;
  readonly detailCode?: string;
  readonly shortcut?: ShortcutDiagnostic;
}

export type SettingsPatchOutcome =
  | {
      readonly ok: true;
      readonly changedPaths: readonly string[];
      readonly wrote: boolean;
      readonly validatedOnly?: boolean;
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
  readonly chordTimeoutMs?: number | 'none';
  readonly focusOmni?: string;
  readonly openFeedback?: string;
  readonly openSettings?: string;
  readonly bindings: Readonly<Record<string, string>>;
  readonly plugins?: Readonly<Record<string, Readonly<Record<string, ShortcutOverrideValue>>>>;
}

const SC_OPT_PATHS = new Set(['ui.shortcuts.preset', 'ui.shortcuts.chord_timeout_ms']);
const SC_PLUGIN_PFX = `${PLUGIN_SHORTCUTS_SECTION_ID}.`;
const SC_UNBOUND_NOTE = 'Still available via Omnibox /';
const isScPluginLeaf = (p: string): readonly [string, string] | null => {
  if (!p.startsWith(SC_PLUGIN_PFX)) return null;
  const rest = p.slice(SC_PLUGIN_PFX.length), dot = rest.indexOf('.');
  if (dot <= 0) return null;
  const raw = rest.slice(dot + 1);
  let key = raw;
  if (raw.startsWith('"') && raw.endsWith('"')) {
    try { key = JSON.parse(raw) as string; } catch { return null; }
  }
  return key && key !== '__proto__' && key !== 'constructor' && key !== 'prototype'
    ? [SC_PLUGIN_PFX + rest.slice(0, dot), key]
    : null;
};
const scTitleCase = (s: string): string =>
  s.replace(/[-_]+/g, ' ').replace(/\b[a-z]/g, (c) => c.toUpperCase());
const scEventToPortable = (ev: KeyboardEvent, plat: KeyPlatform): string | null => {
  const st = eventToStroke(ev, plat);
  if (!st) return null;
  const pm = plat === 'mac' ? 'Meta' : 'Ctrl';
  const ps = st === '+' ? ['+'] : st.endsWith('++') ? [...st.slice(0, -2).split('+'), '+'] : st.split('+');
  const mods = ps.slice(0, -1).map((m) => (m === pm ? 'Mod' : m));
  return canonicalizeChord([...mods, ps[ps.length - 1]!].join('+'));
};
const scIsAllOff = (v: unknown, plat: KeyPlatform): boolean => {
  const es = parseShortcutOverrideEntries(v);
  return es !== null && isShortcutWholesaleUnbind(es, plat);
};
const scOverrideChords = (
  v: unknown,
  baseDefs: readonly WorkbenchPluginShortcutDecl[],
  plat: KeyPlatform,
): readonly string[] => {
  const es = parseShortcutOverrideEntries(v);
  if (!es) return baseDefs.map((d) => d.chord);
  const kept = baseDefs.filter((d) => !isShortcutDefaultMuted(d, es, plat)).map((d) => d.chord);
  const added = es.filter((e) => e.chord && (!e.platform || e.platform === 'all' || e.platform === plat)).map((e) => e.chord);
  return [...kept, ...added];
};
const scFmtRaw = (v: unknown, plat: KeyPlatform): string => {
  const es = parseShortcutOverrideEntries(v);
  if (!es) return typeof v === 'string' ? v : JSON.stringify(v);
  return es.length ? es.map((e) => (e.chord ? formatChord(e.chord, plat) : 'Unbound')).join(', ') : 'Unbound';
};
const scLeafPath = (plugin: string, cmd: string): string =>
  formatSettingLeafPath(SC_PLUGIN_PFX + plugin, cmd);

interface ScRowModel {
  readonly plugin: string;
  readonly command: string;
  readonly title: string;
  readonly desc: string;
  readonly when: string;
  readonly door?: ShortcutDoor;
  readonly defChords: readonly string[];
  readonly chords: readonly string[];
  readonly modified: boolean;
  readonly hasUser: boolean;
  readonly userVal: unknown;
  readonly leafPath: string;
  readonly locked: boolean;
}
interface ScGroupModel {
  readonly plugin: string;
  readonly title: string;
  readonly firstParty: boolean;
  readonly field: SettingFieldView | null;
  readonly rows: ScRowModel[];
  readonly modified: number;
}

const buildShortcutGroups = (
  snap: SettingsSnapshot,
  decls: readonly WorkbenchPluginShortcutDecl[],
  plat: KeyPlatform,
): ScGroupModel[] => {
  const rp = findSettingField(snap, 'ui.shortcuts.preset')?.effectiveValue;
  const preset: KeymapPresetId = typeof rp === 'string' && (KEYMAP_PRESET_IDS as readonly string[]).includes(rp)
    ? (rp as KeymapPresetId)
    : 'minimal';
  const inactive = new Set((snap.inactiveShortcutOverrides ?? []).map((x) => x.plugin));
  const titles = new Map<string, string>();
  for (const s of snap.sections) {
    const p = s.plugin ?? (s.id.startsWith('plugins.') && !s.id.includes('.', 8) ? s.id.slice(8) : '');
    if (p && s.title && (s.id === `plugins.${p}` || !titles.has(p))) titles.set(p, s.title);
    if (p && p !== 'workbench' && s.enabledField?.path === `plugins.${p}.enabled` && s.enabledField.effectiveValue === false) {
      inactive.add(p);
    }
  }
  const byPlug = new Map<string, { fp: boolean; cmds: Map<string, WorkbenchPluginShortcutDecl[]> }>();
  const ensure = (p: string, fp: boolean) => {
    let g = byPlug.get(p);
    if (!g) { g = { fp, cmds: new Map() }; byPlug.set(p, g); }
    return g;
  };
  for (const d of decls) {
    if (inactive.has(d.plugin) || (d.presets && !d.presets.includes(preset))) continue;
    const g = ensure(d.plugin, d.firstParty !== false);
    const l = g.cmds.get(d.command);
    if (l) l.push(d); else g.cmds.set(d.command, [d]);
  }
  const fields = new Map<string, SettingFieldView>();
  for (const s of snap.sections) {
    for (const f of s.fields) {
      if (!f.path.startsWith(SC_PLUGIN_PFX)) continue;
      const p = f.path.slice(SC_PLUGIN_PFX.length);
      if (!p || p.includes('.') || inactive.has(p)) continue;
      fields.set(p, f);
      if (isPlainSettingsObj(f.effectiveValue)) {
        for (const cmd of Object.keys(f.effectiveValue)) {
          if (cmd.endsWith('.switch_slot') && scIsAllOff(f.effectiveValue[cmd], plat)) continue;
          const g = ensure(p, p === 'workbench');
          if (!g.cmds.has(cmd)) g.cmds.set(cmd, []);
        }
      }
    }
  }
  const groups: ScGroupModel[] = [];
  for (const [plugin, { fp, cmds }] of byPlug) {
    const field = fields.get(plugin) ?? null;
    const eff = isPlainSettingsObj(field?.effectiveValue) ? field.effectiveValue : {};
    const usr = isPlainSettingsObj(field?.userValue) ? field.userValue : {};
    const allOff = Object.entries(eff).some(([k, v]) => k.endsWith('.switch_slot') && scIsAllOff(v, plat));
    const rows: ScRowModel[] = [];
    let modified = 0;
    for (const [command, list] of cmds) {
      const platList = list.filter((d) => !d.platform || d.platform === 'all' || d.platform === plat);
      const d0 = platList[0] ?? list[0];
      const platDefs = platList.filter((d) => d.chord);
      const defChords = platDefs.map((d) => d.chord);
      const hasEff = Object.hasOwn(eff, command), hasUser = Object.hasOwn(usr, command);
      const isSlot = /\.switch_slot_(?:[1-9]|10)$/.test(command);
      const baseDefs = allOff && isSlot ? [] : platDefs;
      const chords = hasEff ? scOverrideChords(eff[command], baseDefs, plat) : baseDefs.map((d) => d.chord);
      const isMod = hasUser || (hasEff && chords.join('\0') !== defChords.join('\0')) || (allOff && isSlot && defChords.length > 0);
      if (isMod) modified++;
      rows.push({
        plugin, command,
        title: d0?.title || command,
        desc: d0?.description || '',
        when: d0?.when || '',
        ...(d0?.door ? { door: d0.door } : {}),
        defChords, chords, modified: isMod, hasUser,
        userVal: hasUser ? usr[command] : undefined,
        leafPath: scLeafPath(plugin, command),
        locked: Boolean(field?.locked),
      });
    }
    if (rows.length) groups.push({ plugin, title: titles.get(plugin) || scTitleCase(plugin), firstParty: fp, field, rows, modified });
  }
  const rank = (g: ScGroupModel): number => (g.plugin === 'workbench' ? 0 : g.firstParty ? 1 : 2);
  return groups.sort((a, b) => rank(a) - rank(b) || compareSectionId(a.plugin, b.plugin));
};

const scRowMatches = (r: ScRowModel, gTitle: string, q: string, plat: KeyPlatform): boolean =>
  !q || [r.title, r.command, r.desc, r.plugin, gTitle, r.when, ...r.chords, ...r.chords.map((c) => formatChord(c, plat))]
    .some((s) => s.toLowerCase().includes(q));

const stripRawShortcutSections = (sections: readonly SettingsSectionView[]): SettingsSectionView[] =>
  sections.flatMap((s) => {
    if (s.id === PLUGIN_SHORTCUTS_SECTION_ID) return [];
    if (s.id === SHORTCUTS_SECTION_ID) return [{ ...s, fields: s.fields.filter((f) => SC_OPT_PATHS.has(f.path)) }];
    return [s];
  });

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

export function countModifiedFields(snapshot: SettingsSnapshot): number {
  let n = 0;
  for (const sec of stripRawShortcutSections(snapshot.sections)) {
    if (sec.enabledField?.modified) n++;
    for (const f of sec.fields) if (f.modified) n++;
  }
  return n;
}

/** Middle/start-truncates long config paths while keeping the trailing filename readable. */
export function formatSettingsPath(path: string, maxChars = 32): string {
  const raw = path.trim();
  if (!raw || raw.length <= maxChars) return raw;
  const sep = raw.includes('\\') && !raw.includes('/') ? '\\' : '/';
  const lastSep = raw.lastIndexOf(sep);
  if (lastSep < 0) return `\u2026${raw.slice(-(Math.max(1, maxChars - 1)))}`;
  const filePart = raw.slice(lastSep);
  if (filePart.length + 1 > maxChars) {
    const keep = Math.max(1, maxChars - 2);
    return `\u2026${sep}${filePart.slice(1).slice(-keep)}`;
  }
  let tail = filePart;
  let pos = lastSep;
  while (pos > 0) {
    const prev = raw.lastIndexOf(sep, pos - 1);
    const seg = raw.slice(prev >= 0 ? prev : 0, pos);
    if (seg.length === 0 || 1 + seg.length + tail.length > maxChars) break;
    tail = seg + tail;
    pos = prev;
  }
  return `\u2026${tail}`;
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

/** Resolves a human-readable display label for an enum option via optional `x-enum-labels`. */
export function formatEnumOptionLabel(
  schema: Readonly<Record<string, unknown>>,
  value: string,
): string {
  const labels = schema['x-enum-labels'];
  if (labels && typeof labels === 'object' && !Array.isArray(labels)) {
    const lbl = Object.prototype.hasOwnProperty.call(labels, value)
      ? (labels as Readonly<Record<string, unknown>>)[value]
      : undefined;
    if (typeof lbl === 'string' && lbl.trim().length > 0) return lbl.trim();
  }
  return value;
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

/** Static default Concept B5 · M2 Pure Mono Dark accent (1:1 with `clients/web/src/logo.rs`). */
export const DEFAULT_LOGO_ACCENT = DEFAULT_LOGO_FG;
/** Concept B5 Prompt-Cursor `i` stem + top-left monospace flag path on `64x64` (`clients/web/src/logo.rs`). */
export const LOGO_GLYPH_BODY_PATH = 'M24 24H36V52H28V30H24Z';
/** Concept B5 Prompt-Cursor `i` solid block-cursor tittle on `64x64` (`clients/web/src/logo.rs`). */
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

const LOGO_SVG_NS = 'http://www.w3.org/2000/svg';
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

/** Returns the `<fg6>-<bg6>-<accent6>-<rev>` cache-busting token matching `clients/web/src/logo.rs`. */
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

/** Syncs the live SVG tab favicon to the active theme (honoring `ui.logo_*`). */
export function syncThemeLogoToDocument(
  theme: Pick<ResolvedTheme, 'id' | 'scheme' | 'contrast' | 'colors'> = getResolvedTheme(),
  targetDoc?: Document,
): LogoColors {
  const d = targetDoc ?? (typeof document !== 'undefined' ? document : undefined);
  const live = resolveThemeLogoColors(theme, d ? readShellLogoOverrides(d) : {});
  if (d) syncShellLogoLinks(d, live, null, false);
  return live;
}

/** Applies explicit `[ui].logo_{fg,bg,accent}` overrides (`null` = track active theme / M2 static default). */
export function setLogoColorOverrides(overrides: LogoColorOverrides, targetDoc?: Document): LogoColors {
  const d = targetDoc ?? (typeof document !== 'undefined' ? document : undefined);
  const norm = d ? writeShellLogoOverrides(d, overrides) : overrides;
  const live = resolveThemeLogoColors(getResolvedTheme(), norm);
  if (d) syncShellLogoLinks(d, live, resolveStaticLogoColors(norm), true);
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
  syncShellLogoLinks(d, colors, colors, true);
  for (const svg of d.querySelectorAll('svg[data-imp-logo-mark]')) {
    paintLogoMarkSvg(svg, fg, bg, accent);
  }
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

/** Applies live hot-reloadable UI & Workbench preferences from a `SettingsSnapshot` in a single frame. */
export function applyLiveSnapshotEffects(
  snapshot: SettingsSnapshot,
  hooks: {
    readonly doc?: Document;
    readonly initialHydrate: boolean;
    readonly changedPaths?: readonly string[];
    readonly applyShortcuts: (overrides: ShortcutOverrides) => void;
    readonly setPendingRestart: (keys: readonly string[]) => void;
    readonly setFeedbackEnabled: (enabled: boolean) => void;
    readonly setFeedbackIncludeScreenshot: (include: boolean) => void;
    readonly setDraftLimit: (limit: number) => void;
  },
): void {
  applyShellSnapshotEffects(
    snapshot,
    hooks,
    (path) => isAppearanceSettingPath(path) && pendingAppearanceTokens.has(path),
  );
}

export const DEVICE_TOKENS_CAPABILITY = 'auth.device_tokens' as const;
export const PAIRED_DEVICES_SECTION_ID = 'paired-devices' as const;
export const REMOTE_ACCESS_SECTION_ALIASES: ReadonlySet<string> = new Set([
  PAIRED_DEVICES_SECTION_ID,
  'paired_devices',
  'devices',
  'remote',
  'remote-access',
  'remote_access',
  'tailscale',
  'connect-mobile',
  'connect_mobile',
  'pair',
  'pair-device',
  'pairing',
  'pairing-mode',
  'pairing_mode',
  'device-pairing',
  'device_pairing',
  'qr',
]);
export const PAIR_POLL_INTERVAL_MS = 3000;
const PAIR_URGENT_MS = 30_000;
const PAIR_LABEL_MAX_CHARS = 128;
const MAX_PAIR_URI_LENGTH = 4096;
const PAIR_URI_QUERY_PREFIX = 'impromptu://pair?';
const PAIR_URI_HASH_RE = /^impromptu:\/\/pair\/?#/i;
const PAIR_URI_QUERY_RE = /^impromptu:\/\/pair\/?\?/i;
const PAIR_STORE_ID_RE = /^[a-z0-9][a-z0-9_-]{0,31}$/;
const INVALID_PAIR_FRAG_CODE_RE = /[&#?=%+]/;
const WEB_PAIR_FRAG_KEYS: ReadonlySet<string> = new Set(['code', 'store', 'iid', 'v']);
const NATIVE_PAIR_FRAG_KEYS: ReadonlySet<string> = new Set(['code', 'store', 'url', 'iid', 'v']);
const EXTERNAL_AUTH_MODES: ReadonlySet<string> = new Set(['tailscale', 'proxy', 'oidc']);
const DEVICE_AUTH_PATH = 'ui.device_auth';
const UI_PUBLIC_URL_PATH = 'ui.public_url';
const STORE_HTTP_PUBLIC_URL_PATH = 'store.http.public_url';
const PAIRED_DEVICES_SEARCH_TEXT =
  'device pairing mode enter pairing mode pair a device remote access tailscale serve funnel https connect phone connect mobile pwa browser paired devices pair device mobile companion state server store url ios android scan token qr code revoke auth device_auth auth.device_tokens owner read_only';
const PAIR_DISCOVERY_QUERY_TERMS = [
  'qr',
  'pair',
  'tailscale',
  'connect phone',
  'connect mobile',
  'remote access',
  'device_auth',
  'state server',
  'store url',
] as const;

export type DeviceScope = 'owner' | 'read_only';
export type SettingsSyncPhase = 'live' | 'reconnecting' | 'offline';
export type RemoteAccessState =
  | 'off'
  | 'not_installed'
  | 'daemon_stopped'
  | 'needs_login'
  | 'needs_machine_auth'
  | 'cert_pending'
  | 'active'
  | 'funnel_warning';

export interface RemoteAccessStatus {
  readonly ok: boolean;
  readonly state: RemoteAccessState;
  readonly https_url: string | null;
  readonly public_url: string | null;
  readonly dns_name: string | null;
  readonly tailnet_name: string | null;
  readonly device_auth: boolean;
  readonly trusted_proxies_configured: boolean;
  readonly allow_funnel: boolean;
  readonly funnel_allow_paths: readonly string[];
  readonly funnel_active: boolean;
  readonly hints: readonly string[];
}

export interface RemoteAccessBadgeSpec {
  readonly label: 'Off' | 'Needs sign-in' | 'Certificate pending' | 'Active' | 'Funnel warning';
  readonly tone: 'neutral' | 'warn' | 'ok' | 'danger';
  readonly discTone?: 'on' | 'off' | 'warn';
  readonly detail: string;
  readonly cliCmd: string;
}

const REMOTE_ACCESS_STATES: ReadonlySet<RemoteAccessState> = new Set([
  'off',
  'not_installed',
  'daemon_stopped',
  'needs_login',
  'needs_machine_auth',
  'cert_pending',
  'active',
  'funnel_warning',
]);

export interface ServerHelloInfo {
  readonly instance_id?: string;
  readonly auth_modes?: readonly string[];
  readonly capabilities?: readonly string[];
  /** Optional sanitized absolute Store HTTP URL when bound via Direct-Store mode. */
  readonly store_url?: string;
  /** Optional `/stores/<id>` path when bound to a same-origin proxied Store on a static UI host. */
  readonly store_proxied_path?: string;
  /** True when a proxied Store is the sole or default Store and pairs at the UI root URL. */
  readonly store_proxied_root?: boolean;
}

export interface PairedDeviceSummary {
  readonly device_id: string;
  readonly label: string;
  readonly platform: string | null;
  readonly app_version: string | null;
  readonly tailscale_login?: string | null;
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
  readonly web_pair_url?: string | null;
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
  getRemoteAccess?(signal?: AbortSignal): Promise<RemoteAccessStatus | null>;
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

function isLoopbackHostname(host: string): boolean {
  const h = host.replace(/^\[|\]$/g, '').toLowerCase();
  return h === 'localhost' || h === '::1' || h === '127.0.0.1' || h.startsWith('127.');
}

function isLoopbackUrl(raw: string): boolean {
  try {
    return isLoopbackHostname(new URL(raw).hostname);
  } catch {
    return false;
  }
}

function parseIpv4Octets(host: string): readonly [number, number, number, number] | null {
  const parts = host.split('.');
  if (parts.length !== 4) return null;
  const nums: number[] = [];
  for (const p of parts) {
    if (!/^\d{1,3}$/.test(p)) return null;
    const n = Number(p);
    if (n > 255) return null;
    nums.push(n);
  }
  return [nums[0]!, nums[1]!, nums[2]!, nums[3]!];
}

function isTailscaleHostname(host: string): boolean {
  const h = host.replace(/^\[|\]$/g, '').toLowerCase().replace(/\.$/, '');
  if (!h) return false;
  if (h.includes(':')) return h.startsWith('fd7a:115c:a1e0:');
  const v4 = parseIpv4Octets(h);
  if (v4) return v4[0] === 100 && v4[1] >= 64 && v4[1] <= 127;
  return (
    (h.endsWith('.ts.net') && h.length > '.ts.net'.length) ||
    (h.endsWith('.beta.tailscale.net') && h.length > '.beta.tailscale.net'.length)
  );
}

/** Matches RFC 1918 / link-local / non-Tailscale IPv6 ULA / `.local` / unqualified LAN hosts (mirrors `ServerURL.swift`). */
function isLanHostname(host: string): boolean {
  const h = host.replace(/^\[|\]$/g, '').toLowerCase().replace(/\.$/, '');
  if (!h || isLoopbackHostname(h) || h.endsWith('.localhost') || isTailscaleHostname(h)) return false;
  if (h.includes(':')) {
    if (h === '::') return false;
    const first = h.split(':')[0] ?? '';
    if (!/^[0-9a-f]{1,4}$/.test(first)) return false;
    const g0 = Number(`0x${first}`);
    return (g0 & 0xfe00) === 0xfc00 || (g0 & 0xffc0) === 0xfe80;
  }
  const v4 = parseIpv4Octets(h);
  if (v4) {
    const [a, b] = v4;
    return a === 10 || (a === 172 && b >= 16 && b <= 31) || (a === 192 && b === 168) || (a === 169 && b === 254);
  }
  if (h.startsWith('.') || h.includes('..')) return false;
  return h.endsWith('.local') || !h.includes('.');
}

function isLanHttpUrl(raw: string | null | undefined): boolean {
  if (!raw) return false;
  try {
    const u = new URL(raw);
    return u.protocol === 'http:' && isLanHostname(u.hostname);
  } catch {
    return false;
  }
}

function isTailscaleHttpsUrl(raw: string | null | undefined): boolean {
  if (!raw) return false;
  try {
    const u = new URL(raw);
    return u.protocol === 'https:' && isTailscaleHostname(u.hostname);
  } catch {
    return false;
  }
}

function sanitizeHttpBaseUrl(raw: unknown, allowNonLoopbackHttp: boolean): string | null {
  if (typeof raw !== 'string') return null;
  const s = raw.trim();
  if (!s || s.length > 512 || LOGO_CTRL_RE.test(s) || /\s/.test(s) || s.includes('\\')) return null;
  try {
    const u = new URL(s);
    if (u.username || u.password || u.search || u.hash || s.includes('?') || s.includes('#')) return null;
    const okHttp = u.protocol === 'http:' && (allowNonLoopbackHttp || isLoopbackHostname(u.hostname));
    if (u.protocol !== 'https:' && !okHttp) return null;
    const path = u.pathname === '/' ? '' : u.pathname.replace(/\/+$/, '');
    return `${u.origin}${path}`;
  } catch {
    return null;
  }
}

/** Validates a credential-free `https://` (or loopback `http://`) URL with no query/hash secrets. */
function sanitizeRemoteHttpsUrl(raw: unknown): string | null {
  return sanitizeHttpBaseUrl(raw, false);
}

/** Validates a credential-free `https://`, loopback `http://`, or same-network LAN `http://` base URL. */
function sanitizePairingBaseUrl(raw: unknown): string | null {
  const clean = sanitizeHttpBaseUrl(raw, true);
  if (!clean) return null;
  if (clean.startsWith('https://') || isLoopbackUrl(clean) || isLanHttpUrl(clean)) return clean;
  return null;
}

function parsePairFragment(rawFrag: string, allowed: ReadonlySet<string>): Map<string, string> | null {
  if (!rawFrag || rawFrag.includes('#')) return null;
  const map = new Map<string, string>();
  for (const part of rawFrag.split('&')) {
    const eq = part.indexOf('=');
    if (!part || eq <= 0) return null;
    const key = part.slice(0, eq);
    const val = part.slice(eq + 1);
    if (!allowed.has(key) || map.has(key) || !val) return null;
    map.set(key, val);
  }
  const v = map.get('v');
  if (v !== undefined && v !== '1') return null;
  const code = map.get('code');
  if (!code || INVALID_PAIR_FRAG_CODE_RE.test(code)) return null;
  return map;
}

function decodePairFragmentValue(raw: string): string | null {
  if (raw.includes('+')) return null;
  try {
    const decoded = decodeURIComponent(raw);
    return !decoded || LOGO_CTRL_RE.test(decoded) || /\s/.test(decoded) ? null : decoded;
  } catch {
    return null;
  }
}

function resolvePairStoreTarget(
  rawStore: string,
  base: { readonly origin: string; readonly basePath: string } | null,
  allowNonLoopbackHttp: boolean,
): string | null {
  const decoded = decodePairFragmentValue(rawStore);
  if (!decoded) return null;
  if (decoded.startsWith('/')) {
    if (!base) return null;
    const clean = decoded.length > 1 && decoded.endsWith('/') ? decoded.slice(0, -1) : decoded;
    const prefix = base.basePath ? `${base.basePath}/stores/` : '/stores/';
    const storeId = clean.startsWith('/stores/')
      ? clean.slice('/stores/'.length)
      : (base.basePath && clean.startsWith(prefix) ? clean.slice(prefix.length) : null);
    if (!storeId || !PAIR_STORE_ID_RE.test(storeId)) return null;
    return sanitizeHttpBaseUrl(`${base.origin}${prefix}${storeId}`, allowNonLoopbackHttp);
  }
  return sanitizeHttpBaseUrl(decoded, allowNonLoopbackHttp);
}

/** Validates a native `impromptu://pair?v=1&...` or `impromptu://pair#...` URI (mirrors `clients/mobile/src/pairing.ts`). */
export function sanitizePairUri(raw: unknown): string | null {
  if (typeof raw !== 'string') return null;
  if (!raw || raw.length > MAX_PAIR_URI_LENGTH || LOGO_CTRL_RE.test(raw) || /\s/.test(raw)) return null;
  if (PAIR_URI_HASH_RE.test(raw)) {
    if (raw.includes('?')) return null;
    const frag = parsePairFragment(raw.slice(raw.indexOf('#') + 1), NATIVE_PAIR_FRAG_KEYS);
    if (!frag || (frag.has('store') && frag.has('url'))) return null;
    const rawStore = frag.get('store') ?? frag.get('url');
    if (!rawStore || !resolvePairStoreTarget(rawStore, null, true)) return null;
    return raw;
  }
  if (!PAIR_URI_QUERY_RE.test(raw) || raw.length <= PAIR_URI_QUERY_PREFIX.length || raw.includes('#')) return null;
  try {
    const u = new URL(raw);
    if (u.protocol !== 'impromptu:' || u.hostname.toLowerCase() !== 'pair') return null;
    if (u.username || u.password || u.port || (u.pathname !== '' && u.pathname !== '/')) return null;
    for (const key of ['v', 'url', 'code', 'iid'] as const) {
      if (u.searchParams.getAll(key).length > 1) return null;
    }
    if (u.searchParams.get('v') !== '1' || !u.searchParams.get('code')) return null;
    if (u.searchParams.get('iid') === '') return null;
    if (!sanitizeHttpBaseUrl(u.searchParams.get('url'), true)) return null;
    return raw;
  } catch {
    return null;
  }
}

function sanitizeWebPairUrlWithPolicy(raw: unknown, allowLanHttp: boolean): string | null {
  if (typeof raw !== 'string') return null;
  if (!raw || raw.length > MAX_PAIR_URI_LENGTH || LOGO_CTRL_RE.test(raw) || /\s/.test(raw) || raw.includes('\\')) {
    return null;
  }
  const hashIdx = raw.indexOf('#');
  if (hashIdx < 0 || raw.slice(0, hashIdx).includes('?')) return null;
  try {
    const u = new URL(raw);
    if (u.username || u.password || u.search) return null;
    const okProto =
      u.protocol === 'https:' ||
      (u.protocol === 'http:' && (isLoopbackHostname(u.hostname) || (allowLanHttp && isLanHostname(u.hostname))));
    if (!okProto) return null;
    const cleanPath = u.pathname.length > 1 && u.pathname.endsWith('/') ? u.pathname.slice(0, -1) : u.pathname;
    if (!cleanPath.endsWith('/pair')) return null;
    const frag = parsePairFragment(raw.slice(hashIdx + 1), WEB_PAIR_FRAG_KEYS);
    if (!frag) return null;
    const rawStore = frag.get('store');
    if (rawStore !== undefined) {
      const basePath = cleanPath === '/pair' ? '' : cleanPath.slice(0, -'/pair'.length);
      const target = resolvePairStoreTarget(rawStore, { origin: u.origin, basePath }, allowLanHttp);
      if (!target || (allowLanHttp && !sanitizePairingBaseUrl(target))) return null;
    }
    return raw;
  } catch {
    return null;
  }
}

/** Validates an ephemeral unified `<base>/pair#...` URL (https or loopback http, zero query params; mirrors `clients/mobile/src/pairing.ts`). */
export function sanitizeWebPairUrl(raw: unknown): string | null {
  return sanitizeWebPairUrlWithPolicy(raw, false);
}

/** Builds a same-network LAN `http://<lan-ip>:<port>/pair#code=<code>` link for mobile Safari/Chrome. */
function buildLanBrowserPairUrl(qrUri: string | null, rawCode: string): string | null {
  const code = rawCode.trim();
  if (!qrUri || !code || INVALID_PAIR_FRAG_CODE_RE.test(code) || LOGO_CTRL_RE.test(code) || /\s/.test(code)) {
    return null;
  }
  const serverUrl = extractPairingServerUrl(qrUri);
  if (!serverUrl || !isLanHttpUrl(serverUrl)) return null;
  try {
    const u = new URL(serverUrl);
    const cleanPath = u.pathname === '/' ? '' : u.pathname.replace(/\/+$/, '');
    const match = /^(.*)(\/stores\/([^/]+))$/.exec(cleanPath);
    if (match && PAIR_STORE_ID_RE.test(match[3]!)) {
      return sanitizeWebPairUrlWithPolicy(
        `${u.origin}${match[1]!}/pair#code=${code}&store=${encodeURIComponent(match[2]!)}`,
        true,
      );
    }
    return sanitizeWebPairUrlWithPolicy(`${u.origin}${cleanPath}/pair#code=${code}`, true);
  } catch {
    return null;
  }
}

/** Extracts the secret-free target Store/server base URL from a validated web or native pairing URI. */
export function extractPairingServerUrl(pairUrl: string | null | undefined): string | null {
  if (!pairUrl) return null;
  const web = sanitizeWebPairUrl(pairUrl);
  if (web) {
    const u = new URL(web);
    const cleanPath = u.pathname.length > 1 && u.pathname.endsWith('/') ? u.pathname.slice(0, -1) : u.pathname;
    const basePath = cleanPath === '/pair' ? '' : cleanPath.slice(0, -'/pair'.length);
    const frag = parsePairFragment(web.slice(web.indexOf('#') + 1), WEB_PAIR_FRAG_KEYS);
    const rawStore = frag?.get('store');
    return rawStore !== undefined
      ? resolvePairStoreTarget(rawStore, { origin: u.origin, basePath }, false)
      : sanitizeRemoteHttpsUrl(`${u.origin}${basePath}`);
  }
  const native = sanitizePairUri(pairUrl);
  if (!native) return null;
  if (PAIR_URI_HASH_RE.test(native)) {
    const frag = parsePairFragment(native.slice(native.indexOf('#') + 1), NATIVE_PAIR_FRAG_KEYS);
    const rawStore = frag?.get('store') ?? frag?.get('url');
    return rawStore ? resolvePairStoreTarget(rawStore, null, true) : null;
  }
  return sanitizeHttpBaseUrl(new URL(native).searchParams.get('url'), true);
}

/** Host/proxy context used to resolve reachable pairing QR URLs for a minted offer. */
export interface ProxiedPairingContext {
  readonly proxiedStorePath: string | null;
  readonly proxiedUseRoot: boolean;
  readonly connectUrl: string | null;
  readonly browserOrigin: string | null;
}

function sanitizeProxiedStorePath(raw: unknown): string | null {
  if (typeof raw !== 'string' || !raw.startsWith('/stores/')) return null;
  const clean = raw.endsWith('/') ? raw.slice(0, -1) : raw;
  const storeId = clean.slice('/stores/'.length);
  return PAIR_STORE_ID_RE.test(storeId) ? clean : null;
}

/**
 * Ensures a pairing offer's QR payloads point to a reachable server URL and carry the pairing code:
 * rewrites ephemeral colocated-store loopback pairing URLs (returned when a static UI host proxies
 * `/stores/<id>` without forwarding `Host` and `public_url` is unset) to `connectUrl`, and builds
 * `<connectUrl>/pair#code=<code>` + `impromptu://pair?v=1&...` when the server omits both URLs,
 * while preserving non-loopback and same-origin server URLs verbatim and never reviving unsafe URIs.
 */
export function resolveProxiedPairingUrls(
  offer: Pick<PairStartOffer, 'qr_code' | 'qr_uri' | 'web_pair_url' | 'instance_id'> & { readonly code?: string },
  ctx: ProxiedPairingContext,
): { readonly webPairUrl: string | null; readonly qrUri: string | null } {
  const webPairUrl = sanitizeWebPairUrl(offer.web_pair_url);
  const qrUri = sanitizePairUri(offer.qr_uri);
  const storePath = sanitizeProxiedStorePath(ctx.proxiedStorePath);
  const base = sanitizePairingBaseUrl(ctx.connectUrl);
  const browserOrigin = ctx.browserOrigin?.trim() ?? '';
  const code =
    (typeof offer.qr_code === 'string' && offer.qr_code.trim()) ||
    (typeof offer.code === 'string' && offer.code.trim()) ||
    '';
  if (
    !base ||
    !code ||
    INVALID_PAIR_FRAG_CODE_RE.test(code) ||
    LOGO_CTRL_RE.test(code) ||
    /\s/.test(code)
  ) {
    return { webPairUrl, qrUri };
  }
  const needsStoreSuffix = Boolean(storePath && !ctx.proxiedUseRoot && !base.endsWith(storePath));
  const buildWeb = (): string | null => {
    const storeFrag = needsStoreSuffix ? `&store=${encodeURIComponent(storePath!)}` : '';
    return sanitizeWebPairUrl(`${base}/pair#code=${code}${storeFrag}`);
  };
  const buildNative = (): string | null => {
    const target = needsStoreSuffix ? `${base}${storePath!}` : base;
    const iid = typeof offer.instance_id === 'string' ? offer.instance_id.trim() : '';
    const iidParam = iid ? `&iid=${encodeURIComponent(iid)}` : '';
    return sanitizePairUri(
      `impromptu://pair?v=1&url=${encodeURIComponent(target)}&code=${encodeURIComponent(code)}${iidParam}`,
    );
  };
  if (offer.web_pair_url == null && offer.qr_uri == null) {
    return { webPairUrl: buildWeb(), qrUri: buildNative() };
  }
  if (!storePath || !browserOrigin) {
    return { webPairUrl, qrUri };
  }
  const isEphemeralLoopback = (pairUrl: string | null): boolean => {
    const srv = extractPairingServerUrl(pairUrl);
    if (!srv) return false;
    try {
      const u = new URL(srv);
      const b = new URL(browserOrigin);
      const uPort = u.port || '80';
      const bPort = b.port || (b.protocol === 'https:' ? '443' : '80');
      const diffEndpoint =
        u.origin !== browserOrigin && (!isLoopbackHostname(b.hostname) || uPort !== bPort);
      return (
        u.protocol === 'http:' &&
        isLoopbackHostname(u.hostname) &&
        diffEndpoint &&
        (u.pathname === '/' || u.pathname === '' || u.pathname.endsWith(storePath))
      );
    } catch {
      return false;
    }
  };
  const nextWeb = isEphemeralLoopback(webPairUrl) ? buildWeb() : webPairUrl;
  const nextQr = isEphemeralLoopback(qrUri) ? (buildNative() ?? qrUri) : qrUri;
  return { webPairUrl: nextWeb, qrUri: nextQr };
}

/** Maps any `RemoteAccessState` to its canonical status badge, tone, detail line, and non-mutating CLI command. */
export function remoteAccessBadgeSpec(state: RemoteAccessState): RemoteAccessBadgeSpec {
  switch (state) {
    case 'active':
      return { label: 'Active', tone: 'ok', discTone: 'on', detail: 'Private Tailscale HTTPS', cliCmd: 'imp down --tailscale-off' };
    case 'funnel_warning':
      return { label: 'Funnel warning', tone: 'danger', discTone: 'warn', detail: 'Public Tailscale Funnel detected', cliCmd: 'imp down --tailscale-off' };
    case 'cert_pending':
      return { label: 'Certificate pending', tone: 'warn', discTone: 'warn', detail: 'Waiting for Tailscale HTTPS certificate', cliCmd: 'imp status' };
    case 'needs_login':
      return { label: 'Needs sign-in', tone: 'warn', discTone: 'warn', detail: 'Sign in to Tailscale on this host', cliCmd: 'imp up --tailscale' };
    case 'needs_machine_auth':
      return { label: 'Needs sign-in', tone: 'warn', discTone: 'warn', detail: 'Machine approval required in Tailscale admin', cliCmd: 'imp up --tailscale' };
    case 'not_installed':
      return { label: 'Off', tone: 'neutral', discTone: 'off', detail: 'Tailscale CLI not installed on host', cliCmd: 'imp up --tailscale' };
    case 'daemon_stopped':
      return { label: 'Off', tone: 'neutral', discTone: 'off', detail: 'Tailscale daemon is stopped', cliCmd: 'imp up --tailscale' };
    case 'off':
    default:
      return { label: 'Off', tone: 'neutral', discTone: 'off', detail: 'Tailscale Serve is off', cliCmd: 'imp up --tailscale' };
  }
}

/** Allowlist-sanitizes a `GET /api/auth/remote-access` payload (strictly secret-free). */
export function sanitizeRemoteAccessStatus(raw: unknown): RemoteAccessStatus | null {
  if (!isPlainRecord(raw)) return null;
  const st = raw['state'];
  if (typeof st !== 'string' || !REMOTE_ACCESS_STATES.has(st as RemoteAccessState)) return null;
  const cleanList = (v: unknown, maxLen: number): readonly string[] => {
    if (!Array.isArray(v)) return [];
    const out: string[] = [];
    for (const item of v) {
      if (out.length >= 8) break;
      const t = optTrimmedString(item);
      if (t && t.length <= maxLen && !LOGO_CTRL_RE.test(t)) out.push(t);
    }
    return out;
  };
  const cleanHost = (v: unknown): string | null => {
    const t = optTrimmedString(v);
    return t && t.length <= 253 && !LOGO_CTRL_RE.test(t) ? t : null;
  };
  return {
    ok: raw['ok'] !== false,
    state: st as RemoteAccessState,
    https_url: sanitizeRemoteHttpsUrl(raw['https_url']),
    public_url: sanitizeRemoteHttpsUrl(raw['public_url']),
    dns_name: cleanHost(raw['dns_name']),
    tailnet_name: cleanHost(raw['tailnet_name']),
    device_auth: raw['device_auth'] === true,
    trusted_proxies_configured: raw['trusted_proxies_configured'] === true,
    allow_funnel: raw['allow_funnel'] === true,
    funnel_allow_paths: cleanList(raw['funnel_allow_paths'], 128),
    funnel_active: raw['funnel_active'] === true,
    hints: cleanList(raw['hints'], 280),
  };
}

function parsePairedDevice(raw: unknown): PairedDeviceSummary | null {
  if (!isPlainRecord(raw)) return null;
  const deviceId = optTrimmedString(raw['device_id']);
  if (!deviceId) return null;
  const scopes = parseDeviceScopes(raw['scopes']);
  const tsLogin = optTrimmedString(raw['tailscale_login']);
  return {
    device_id: deviceId,
    label: optTrimmedString(raw['label']) ?? deviceId,
    platform: optTrimmedString(raw['platform']),
    app_version: optTrimmedString(raw['app_version']),
    ...(tsLogin && !LOGO_CTRL_RE.test(tsLogin) ? { tailscale_login: tsLogin } : {}),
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

export interface PairedDevicesCacheSnapshot {
  readonly enabled: boolean;
  readonly devices: readonly PairedDeviceSummary[];
  readonly remoteAccess?: RemoteAccessStatus | null;
}

export interface PairedDevicesCache {
  peek(): unknown;
  save(snapshot: PairedDevicesCacheSnapshot): void;
  clear(status?: number): void;
}

export interface ProviderOnboardingModule {
  createHttpProviderSetupApi(client: ImpClient): ProviderSetupApi;
  mountProviderOnboarding(section: HTMLElement, opts: ProviderOnboardingOptions): MountedProviderOnboarding;
  sanitizeProviderSetupForCache?(raw: unknown): ProviderSetupOverview | null;
  settingsToUpdatePolicy?(cfg: { readonly enabled?: boolean | null; readonly autoApply?: boolean | null }): UpdatePolicy;
  updatePolicyToSettings?(policy: UpdatePolicy): { readonly enabled: boolean; readonly autoApply: boolean; readonly deferWhenBusy: boolean };
}

/** Allowlist-sanitizes a Paired Devices + Remote Access summary for client caching (zero pairing secrets). */
export function sanitizePairedDevicesForCache(raw: unknown): PairedDevicesCacheSnapshot | null {
  if (!isPlainRecord(raw) || typeof raw['enabled'] !== 'boolean') return null;
  const remoteAccess = sanitizeRemoteAccessStatus(raw['remoteAccess']);
  if (!raw['enabled']) {
    return remoteAccess ? { enabled: false, devices: [], remoteAccess } : { enabled: false, devices: [] };
  }
  if (!Array.isArray(raw['devices'])) return null;
  const devices: PairedDeviceSummary[] = [];
  for (const item of raw['devices']) {
    const parsed = parsePairedDevice(item);
    if (parsed) devices.push(parsed);
  }
  return remoteAccess ? { enabled: true, devices, remoteAccess } : { enabled: true, devices };
}

const deviceApiClients = new WeakMap<object, ImpClient>();
const proxiedStoreByClient = new WeakMap<ImpClient, { readonly path: string; readonly useRoot: boolean }>();
let boundVersionsModule: VersionsModule | null = null;

/** Associates an `ImpClient` with a `getHello` handler for lazy provider setup wiring. */
export function bindDeviceAuthClient(getHello: WorkbenchDeviceAuthApi['getHello'], client: ImpClient): void {
  deviceApiClients.set(getHello, client);
}

/** Registers a co-loaded `versions.js` module so Settings mounts Versions & Updates synchronously on expand. */
export function bindVersionsModule(mod: VersionsModule): void {
  boundVersionsModule = mod;
}

async function deviceAuthRequest(
  client: ImpClient,
  path: string,
  init: RequestInit,
): Promise<{
  readonly data: unknown;
  readonly storeUrl: string | null;
  readonly proxiedStore: { readonly path: string; readonly useRoot: boolean } | null;
}> {
  const g = (globalThis as Record<string, unknown>)['__impDirectStoreConfig'];
  const isStatic = typeof document !== 'undefined' && Boolean(document.querySelector?.('meta[name="imp-static-shell"][content="1"]'));
  if (g || isStatic) {
    const ds = await import('./direct_store.js');
    const b = ds.getDirectStoreBinding(client) ?? (isStatic ? await ds.resolveDirectStoreBinding(client, { probe: true, basePath: client.baseUrl }, init.signal ?? undefined) : null);
    if (b) {
      const active = b.config.stores.find((s) => s.id === b.activeStoreId) ?? b.config.stores[0];
      const storeUrl = sanitizeRemoteHttpsUrl(active?.url);
      const proxiedPath = sanitizeProxiedStorePath(active?.url);
      const proxiedStore = proxiedPath && active
        ? {
            path: proxiedPath,
            useRoot: b.config.stores.length === 1 || (Boolean(b.config.activeStoreId) && active.id === b.config.activeStoreId),
          }
        : null;
      if (proxiedStore) proxiedStoreByClient.set(client, proxiedStore);
      else proxiedStoreByClient.delete(client);
      const data = path === '/api/hello'
        ? await ds.fetchStoreHelloDirect(client, b, undefined, init.signal ?? undefined)
        : await ds.storeAuthRequestDirect(client, b, path, init);
      return { data, storeUrl, proxiedStore };
    }
  }
  proxiedStoreByClient.delete(client);
  return { data: await client.json<unknown>(path, init), storeUrl: null, proxiedStore: null };
}

/** Creates typed `/api/hello` and `/api/auth/{devices,pair/start}` callers backed by `ImpClient`. */
export function createHttpDeviceAuthApi(client: ImpClient): WorkbenchDeviceAuthApi {
  const dsJson = async (path: string, init: RequestInit): Promise<unknown> =>
    (await deviceAuthRequest(client, path, init)).data;
  const api: WorkbenchDeviceAuthApi = {
    async getHello(signal?: AbortSignal): Promise<ServerHelloInfo> {
      const { data: raw, storeUrl, proxiedStore } = await deviceAuthRequest(client, '/api/hello', {
        method: 'GET',
        cache: 'no-store',
        ...(signal ? { signal } : {}),
      });
      const storeMeta = {
        ...(storeUrl ? { store_url: storeUrl } : {}),
        ...(proxiedStore ? { store_proxied_path: proxiedStore.path, store_proxied_root: proxiedStore.useRoot } : {}),
      };
      if (!isPlainRecord(raw)) return storeMeta;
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
        ...storeMeta,
      };
    },
    async getRemoteAccess(signal?: AbortSignal): Promise<RemoteAccessStatus | null> {
      const raw = await dsJson('/api/auth/remote-access', {
        method: 'GET',
        cache: 'no-store',
        ...(signal ? { signal } : {}),
      });
      return sanitizeRemoteAccessStatus(raw);
    },
    async listDevices(signal?: AbortSignal): Promise<readonly PairedDeviceSummary[]> {
      const raw = await dsJson('/api/auth/devices', {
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
      const raw = await dsJson('/api/auth/pair/start', {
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
        web_pair_url: sanitizeWebPairUrl(raw['web_pair_url']),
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
      const raw = await dsJson(`/api/auth/devices/${encodeURIComponent(clean)}`, {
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

/** Returns true iff `/api/hello` advertises an external auth mode (`tailscale`, `proxy`, or `oidc`). */
export function hasExternalAuthMode(hello: ServerHelloInfo | null | undefined): boolean {
  return Array.isArray(hello?.auth_modes) && hello.auth_modes.some((m) => EXTERNAL_AUTH_MODES.has(m));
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

/** Returns true when the Remote Access & Paired Devices section matches active Settings search/section filters. */
export function matchesPairedDevicesFilter(
  query: string,
  modifiedOnly: boolean,
  sectionFilter = '',
  devices: readonly PairedDeviceSummary[] = [],
  remoteAccess?: RemoteAccessStatus | null,
): boolean {
  if (modifiedOnly) return false;
  const secKey = sectionFilter.trim().toLowerCase();
  if (secKey && !REMOTE_ACCESS_SECTION_ALIASES.has(secKey) && secKey !== 'general') {
    return false;
  }
  const q = query.trim().toLowerCase();
  if (!q) return true;
  if (PAIRED_DEVICES_SEARCH_TEXT.includes(q)) return true;
  if (remoteAccess) {
    const spec = remoteAccessBadgeSpec(remoteAccess.state);
    if (
      remoteAccess.state.includes(q) ||
      spec.label.toLowerCase().includes(q) ||
      (remoteAccess.https_url?.toLowerCase().includes(q) ?? false) ||
      (remoteAccess.tailnet_name?.toLowerCase().includes(q) ?? false) ||
      (remoteAccess.dns_name?.toLowerCase().includes(q) ?? false)
    ) {
      return true;
    }
  }
  return devices.some(
    (d) =>
      d.label.toLowerCase().includes(q) ||
      d.device_id.toLowerCase().includes(q) ||
      (d.platform?.toLowerCase().includes(q) ?? false) ||
      (d.tailscale_login?.toLowerCase().includes(q) ?? false) ||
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
  ios_pwa: 'iOS PWA',
  ios_web: 'iOS Browser',
  ipados: 'iPadOS',
  android: 'Android',
  android_pwa: 'Android PWA',
  android_web: 'Android Browser',
  macos: 'macOS',
  macos_web: 'macOS Browser',
  linux: 'Linux',
  linux_web: 'Linux Browser',
  windows: 'Windows',
  windows_web: 'Windows Browser',
  web: 'Web Browser',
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
export const NOTIFICATIONS_SECTION_ID = 'notifications';
export const NAVIGATION_SECTION_ID = 'navigation';
const NAVIGATION_SECTION_ALIASES: ReadonlySet<string> = new Set([
  NAVIGATION_SECTION_ID,
  'nav',
  'nav_rail',
  'ui.nav_rail',
]);
export const CONFIG_NOTICES_SECTION_ID = 'config-notices';
export const SPACES_SECTION_ID = 'spaces';
const SPACES_SECTION_ALIASES: ReadonlySet<string> = new Set([
  SPACES_SECTION_ID,
  'space',
  'linked-workbenches',
]);

export const PERMISSIONS_SECTION_ID = 'permissions';
const PERMISSIONS_SECTION_ALIASES: ReadonlySet<string> = new Set([
  PERMISSIONS_SECTION_ID,
  'permission',
  'permission-rules',
  'approvals',
  'autonomy',
]);
const PERMISSION_RULES_NODE_ID = 'policy:tool_access.rules';
const PERMISSION_RULES_TAGS = ['kind:policy', 'policy:permission_rules'] as const;
const PERMISSION_RULES_SCHEMA_VERSION = 1;
const PERMISSION_POLICY_OPTIONS: readonly { readonly value: AgentPermissionPolicyId; readonly label: string }[] = [
  { value: 'always_ask', label: 'Always ask' },
  { value: 'auto_allow_read_only', label: 'Read-only' },
  { value: 'auto_allow_in_workspace', label: 'In workspace' },
  { value: 'auto_allow_all', label: 'Turbo (all)' },
];
const PERMISSION_POLICY_SET: ReadonlySet<string> = new Set(PERMISSION_POLICY_OPTIONS.map((o) => o.value));

export type AgentPermissionPolicyId =
  | 'always_ask'
  | 'auto_allow_read_only'
  | 'auto_allow_in_workspace'
  | 'auto_allow_all';

export interface SavedPermissionRule {
  readonly id: string;
  readonly effect: 'allow' | 'deny';
  readonly what: readonly Readonly<Record<string, unknown>>[];
  readonly where: readonly Readonly<Record<string, unknown>>[];
  readonly when: Readonly<Record<string, unknown>>;
  readonly created_at_ms: number;
  readonly created_by: string;
}

export interface PermissionRulesSnapshot {
  readonly version: number;
  readonly defaultPolicy: AgentPermissionPolicyId | null;
  readonly rules: readonly SavedPermissionRule[];
}

export interface PermissionRulesApi {
  load(signal?: AbortSignal): Promise<PermissionRulesSnapshot>;
  save(
    expectedVersion: number,
    next: { readonly defaultPolicy: AgentPermissionPolicyId | null; readonly rules: readonly SavedPermissionRule[] },
    signal?: AbortSignal,
  ): Promise<{ readonly ok: true; readonly version?: number } | { readonly ok: false; readonly conflict?: boolean; readonly error: string }>;
}

export interface WorkbenchPermissionsOptions {
  readonly api?: PermissionRulesApi;
  readonly now?: () => number;
}

export function matchesPermissionsFilter(query: string, modifiedOnly: boolean, sectionFilter = ''): boolean {
  if (modifiedOnly) return false;
  const sec = sectionFilter.trim().toLowerCase();
  if (sec && !PERMISSIONS_SECTION_ALIASES.has(sec) && sec !== 'general') {
    return false;
  }
  const q = query.trim().toLowerCase();
  if (!q) return true;
  return 'permissions permission rules approvals autonomy allow deny revoke turbo read-only in workspace always ask two-way shell'.includes(q);
}

const isPermObj = (v: unknown): v is Record<string, unknown> =>
  typeof v === 'object' && v !== null && !Array.isArray(v);
const isPermPolicy = (v: unknown): v is AgentPermissionPolicyId =>
  typeof v === 'string' && PERMISSION_POLICY_SET.has(v);

function fmtPermRemaining(remMs: number): string {
  const s = Math.max(1, Math.ceil(remMs / 1000));
  if (s < 60) return `${s}s left`;
  const m = Math.ceil(s / 60);
  if (m < 60) return `${m}m left`;
  const h = Math.floor(m / 60), rm = m % 60;
  if (h < 48) return rm ? `${h}h ${rm}m left` : `${h}h left`;
  return `${Math.ceil(h / 24)}d left`;
}

/** Formats a saved `PermissionRule` into calm flat `What · Where · When` labels. */
export function formatPermissionRuleRow(
  rule: SavedPermissionRule,
  nowMs: number,
): { readonly what: string; readonly where: string; readonly when: string; readonly expired: boolean; readonly summary: string; readonly title: string } {
  const whatParts = rule.what.length === 0
    ? ['all']
    : rule.what.map((m) => {
        const k = String(m['kind'] ?? ''), v = String(m['value'] ?? '');
        if (k === 'any') return 'all';
        if (k === 'class') return v === 'two_way' ? 'two-way' : (v === 'one_way' ? 'one-way' : 'read');
        if (k === 'shell_prefix') return `${v} *`;
        return v || k;
      });
  const what = `${rule.effect === 'deny' ? 'deny ' : ''}${whatParts.join(', ')}`;
  const whereTitles: string[] = [];
  const whereParts = rule.where.length === 0
    ? ['everywhere']
    : rule.where.map((s) => {
        const k = String(s['kind'] ?? ''), v = String(s['value'] ?? '');
        if (k === 'workspace') {
          whereTitles.push(v);
          return v.split('/').filter(Boolean).pop() || v;
        }
        if (k === 'path_prefix') { whereTitles.push(v); return v; }
        if (k === 'channel') return `#${v.replace(/^#+/, '')}`;
        if (k === 'thread') { whereTitles.push(v); return `thread ${v.slice(0, 12)}`; }
        return v || k;
      });
  const where = whereParts.join(' + ');
  const wk = String(rule.when['kind'] ?? '');
  let when = 'always';
  let expired = false;
  if (wk === 'session') {
    when = 'session';
  } else if (wk === 'until') {
    const exp = typeof rule.when['value'] === 'number' && Number.isFinite(rule.when['value']) ? rule.when['value'] : 0;
    if (nowMs >= exp) { expired = true; when = 'expired'; }
    else when = fmtPermRemaining(exp - nowMs);
  }
  const summary = `${what} · ${where} · ${when}`;
  return { what, where, when, expired, summary, title: whereTitles.length ? `${summary} (${whereTitles.join(', ')})` : summary };
}

function createDirectPermissionRulesApi(client: ImpClient): PermissionRulesApi {
  const resolve = async (signal?: AbortSignal) => {
    const ds = await import('./direct_store.js');
    const binding = ds.getDirectStoreBinding(client)
      ?? await ds.resolveDirectStoreBinding(client, { probe: true, basePath: client.baseUrl }, signal);
    if (!binding) throw new Error('Direct Store is unavailable for permission rules.');
    return { ds, binding };
  };
  return {
    async load(signal) {
      const { ds, binding } = await resolve(signal);
      const { result, bodyTruncated } = await ds.directStoreRead<Record<string, unknown>>(
        client,
        binding,
        { Node: { id: PERMISSION_RULES_NODE_ID } },
        { max_body_bytes: 1_048_576, ...(signal ? { signal } : {}) },
      );
      const wrap = isPermObj(result) && isPermObj(result['Node']) ? result['Node'] : null;
      const nr = wrap && isPermObj(wrap['node']) ? wrap['node'] : wrap;
      if (!nr || typeof nr['id'] !== 'string') return { version: 0, defaultPolicy: null, rules: [] };
      const version = typeof nr['version'] === 'number' && Number.isFinite(nr['version']) ? nr['version'] : 0;
      if (nr['deleted'] === true) return { version, defaultPolicy: null, rules: [] };
      const body = nr['body'];
      if (bodyTruncated || (isPermObj(body) && body['body_truncated'] === true)) {
        throw new Error('Saved permission rules node is truncated.');
      }
      if (!isPermObj(body) || body['schema_version'] !== PERMISSION_RULES_SCHEMA_VERSION || !Array.isArray(body['rules'])) {
        throw new Error('Saved permission rules node is malformed.');
      }
      const dp = body['default_policy'];
      if (dp !== undefined && dp !== null && !isPermPolicy(dp)) {
        throw new Error('Saved permission rules node has an unknown default policy.');
      }
      const rules: SavedPermissionRule[] = [];
      for (const r of body['rules']) {
        if (!isPermObj(r) || typeof r['id'] !== 'string' || (r['effect'] !== 'allow' && r['effect'] !== 'deny')
          || !Array.isArray(r['what']) || !Array.isArray(r['where']) || !isPermObj(r['when'])) {
          throw new Error('Saved permission rules node contains a malformed rule.');
        }
        rules.push(r as unknown as SavedPermissionRule);
      }
      return { version, defaultPolicy: isPermPolicy(dp) ? dp : null, rules };
    },
    async save(expectedVersion, next, signal) {
      const { ds, binding } = await resolve(signal);
      const body: Record<string, unknown> = {
        schema_version: PERMISSION_RULES_SCHEMA_VERSION,
        ...(next.defaultPolicy ? { default_policy: next.defaultPolicy } : {}),
        rules: next.rules,
      };
      const resp = await ds.storeFetch(client, binding, undefined, '/api/v1/commit', {
        method: 'POST',
        headers: { 'content-type': 'application/json', accept: 'application/json' },
        body: JSON.stringify({
          preconditions: [{ NodeVersion: { id: PERMISSION_RULES_NODE_ID, expected: expectedVersion } }],
          ops: [{ PutNode: { id: PERMISSION_RULES_NODE_ID, tags: [...PERMISSION_RULES_TAGS], body } }],
          client_op_id: mintClientOpId(Date.now()),
        }),
        ...(signal ? { signal } : {}),
      });
      const data: unknown = await resp.json().catch(() => null);
      if (resp.ok) return { ok: true, version: expectedVersion + 1 };
      const code = isPermObj(data) && typeof data['code'] === 'string' ? data['code'] : '';
      const error = isPermObj(data) && typeof data['error'] === 'string' && data['error'].trim()
        ? data['error'].trim()
        : `Could not update permission rules (${resp.status}).`;
      return { ok: false, conflict: resp.status === 409 && code === 'E_CAS_CONFLICT', error };
    },
  };
}

export const CLOUD_SECTION_ID = 'cloud';
const CLOUD_SECTION_ALIASES: ReadonlySet<string> = new Set([
  CLOUD_SECTION_ID,
  'cloud-migration',
  'migration',
  'migrate',
  'mirror',
]);

export function matchesCloudFilter(query: string, modifiedOnly: boolean, sectionFilter = ''): boolean {
  if (modifiedOnly) return false;
  const sec = sectionFilter.trim().toLowerCase();
  if (sec && !CLOUD_SECTION_ALIASES.has(sec) && sec !== 'general') {
    return false;
  }
  const q = query.trim().toLowerCase();
  if (!q) return true;
  return 'cloud migration migrate mirror cutover rollback parity sha-256 egress health free tier aws gcp azure tailscale pairing postgres backup'.includes(q);
}

export function matchesSpacesFilter(
  query: string,
  modifiedOnly: boolean,
  sectionFilter = '',
  spaces: readonly SpaceInfo[] = [],
  linked: readonly LinkedWorkbenchInfo[] = [],
): boolean {
  if (modifiedOnly) return false;
  const sec = sectionFilter.trim().toLowerCase();
  if (sec && !SPACES_SECTION_ALIASES.has(sec) && sec !== 'general') {
    return false;
  }
  const q = query.trim().toLowerCase();
  if (!q) return true;
  if ('spaces shared space personal invite join create members channels agents linked workbench workbenches'.includes(q)) {
    return true;
  }
  return spaces.some((s) => s.displayName.toLowerCase().includes(q) || s.id.toLowerCase().includes(q))
    || linked.some((l) => l.label.toLowerCase().includes(q) || l.url.toLowerCase().includes(q));
}

export interface WorkbenchNotificationsOptions {
  readonly loadSnapshot: () => Promise<BackgroundCapabilitySnapshot>;
  readonly enable: (mode?: PushMode) => Promise<boolean>;
  readonly disable: () => Promise<void>;
  readonly setMode: (mode: PushMode) => Promise<boolean>;
}

export function matchesNotificationsFilter(query: string, modifiedOnly: boolean, sectionFilter = ''): boolean {
  if (modifiedOnly) return false;
  const sec = sectionFilter.trim().toLowerCase();
  if (sec && sec !== NOTIFICATIONS_SECTION_ID && sec !== 'push' && sec !== 'background' && sec !== 'ui.push' && sec !== 'general') {
    return false;
  }
  const q = query.trim().toLowerCase();
  return !q || 'notifications background updates push webpush pwa native badge sync e2ee wake alerts home screen'.includes(q);
}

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

export function matchesNavigationFilter(
  query: string,
  modifiedOnly: boolean,
  sectionFilter = '',
  isModified = false,
): boolean {
  if (modifiedOnly && !isModified) return false;
  const sec = sectionFilter.trim().toLowerCase();
  if (sec && !NAVIGATION_SECTION_ALIASES.has(sec) && sec !== 'appearance' && sec !== 'ui' && sec !== 'general') {
    return false;
  }
  const q = query.trim().toLowerCase();
  return !q || 'navigation nav rail bar views pinned unpinned default layout customize sidebar order ui.nav_rail'.includes(q);
}

const NAV_RAIL_SETTING_PATH = 'ui.nav_rail';

function readSavedNavRailLayout(snap: SettingsSnapshot | null): WorkbenchNavLayout | null {
  if (!snap) return null;
  let raw: unknown;
  for (const sec of snap.sections) {
    const hit = sec.fields.find((f) => f.path === NAV_RAIL_SETTING_PATH);
    if (hit) { raw = hit.effectiveValue; break; }
  }
  if (raw === undefined && snap.values && typeof snap.values['ui'] === 'object' && snap.values['ui'] !== null && !Array.isArray(snap.values['ui'])) {
    raw = (snap.values['ui'] as Record<string, unknown>)['nav_rail'];
  }
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return null;
  const rec = raw as Record<string, unknown>;
  return normalizeWorkbenchNavLayout({ pinned: rec['order'], unpinned: rec['unpinned'] });
}

function toNavRailPatchOp(layout: WorkbenchNavLayout | null): SettingsPatchOp {
  if (!layout) return { op: 'unset', path: NAV_RAIL_SETTING_PATH };
  return {
    op: 'set',
    path: NAV_RAIL_SETTING_PATH,
    value: {
      ...(layout.pinned.length > 0 ? { order: [...layout.pinned] } : {}),
      ...(layout.unpinned.length > 0 ? { unpinned: [...layout.unpinned] } : {}),
    },
  };
}

/** Live Workbench navigation bindings for the user-scoped Settings Navigation section (`ui.nav_rail`). */
export interface WorkbenchNavigationSettingsOptions {
  readonly pages: ReadonlySignal<readonly WorkbenchPageDescriptor[]>;
  readonly nav: {
    readonly layout: ReadonlySignal<WorkbenchNavLayout | null>;
    reset(opts?: { readonly silent?: boolean }): boolean;
    openCustomize(anchor?: HTMLElement | null): Promise<boolean>;
  };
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

export function matchesConfigNoticesFilter(
  query: string,
  modifiedOnly: boolean,
  sectionFilter: string,
  unmodeledSections: readonly string[],
  warnings: readonly ShortcutDiagnostic[],
): boolean {
  if (unmodeledSections.length === 0 && warnings.length === 0) return false;
  if (modifiedOnly) return false;
  const sec = sectionFilter.trim().toLowerCase();
  if (
    sec
    && sec !== CONFIG_NOTICES_SECTION_ID
    && sec !== 'notices'
    && sec !== 'warnings'
    && sec !== 'unmodeled'
    && sec !== 'general'
  ) {
    return false;
  }
  const q = query.trim().toLowerCase();
  if (!q) return true;
  if ('config notices warnings unmodeled toml legacy sections'.includes(q)) return true;
  return unmodeledSections.some((s) => s.toLowerCase().includes(q))
    || warnings.some(
      (w) => w.code.toLowerCase().includes(q)
        || w.path.toLowerCase().includes(q)
        || w.message.toLowerCase().includes(q),
    );
}

export interface WorkbenchSettingsApi extends Partial<WorkbenchDeviceAuthApi> {
  getSettings(): Promise<SettingsSnapshot>;
  getSettingsValues?(): Promise<SettingsValuesResponse | SettingsSnapshot>;
  getSettingsSchema?(): Promise<SettingsSchemaResponse | SettingsSnapshot>;
  getRawSettings(): Promise<RawSettingsResponse>;
  patchSettings(baseHash: string, ops: readonly SettingsPatchOp[], opts?: SettingsPatchOptions): Promise<SettingsPatchOutcome>;
  requestRestart(): Promise<boolean>;
}

export interface SettingsDefaultViewOption {
  readonly value: string;
  readonly label: string;
}

export interface WorkbenchSpacesSettingsOptions {
  readonly spaces: ReadonlySignal<readonly SpaceInfo[]>;
  readonly linkedWorkbenches: ReadonlySignal<readonly LinkedWorkbenchInfo[]>;
  readonly viewerHandle?: string;
  readonly api?: SpacesSettingsApi;
  readonly onSpacesChange?: (spaces: readonly SpaceInfo[]) => void;
  readonly onLinkedWorkbenchesChange?: (links: readonly LinkedWorkbenchInfo[]) => void;
  readonly onSelectSpace?: (spaceId: string) => void;
}

export interface WorkbenchCloudSettingsOptions {
  readonly api?: CloudSettingsApi;
  readonly isOwner?: () => boolean;
  readonly getApprovedBy?: () => string | null;
  readonly initialTargetUrl?: string;
  readonly initialTransferSecrets?: boolean;
  readonly initialAction?: CloudSettingsAction;
  readonly onOpenLauncher?: (step?: CloudLauncherStep) => void;
  readonly onOpenSection?: (sectionId: string) => void;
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
  readonly notifications?: WorkbenchNotificationsOptions;
  readonly spaces?: WorkbenchSpacesSettingsOptions;
  readonly cloud?: WorkbenchCloudSettingsOptions | false;
  readonly permissions?: WorkbenchPermissionsOptions | false;
  readonly pluginSetup?: ProviderSetupApi | false;
  readonly versions?: WorkbenchVersionsOptions | false;
  readonly providerModule?: ProviderOnboardingModule | null;
  readonly providerCache?: ProviderSetupCache;
  readonly onboarding?: FirstRunOnboardingConfig;
  readonly devicesCache?: PairedDevicesCache;
  /** Live enabled `[[ui.pages]]` options for `plugins.workbench.default_view` (excluding `""` Automatic). */
  readonly defaultViewOptions?: ReadonlySignal<readonly SettingsDefaultViewOption[]>;
  /** Optional live navigation layout bindings persisted to user-scoped `ui.nav_rail`. */
  readonly navigation?: WorkbenchNavigationSettingsOptions;
  /** True when zero non-`settings` pages are currently enabled (`specs/workbench.md` §7.3 #2). */
  readonly emptyWorkbench?: ReadonlySignal<boolean>;
  /** Live enabled plugin-owned `[[ui.shortcuts]]` declarations for the unified Keyboard Shortcuts panel. */
  readonly pluginShortcuts?: ReadonlySignal<readonly WorkbenchPluginShortcutDecl[]>;
  readonly platform?: KeyPlatform;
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
  refreshProviders(opts?: { readonly force?: boolean }): Promise<void>;
  refreshVersions(force?: boolean): Promise<void>;
  refreshOfflineStorage(): Promise<void>;
  refreshNotifications(): Promise<void>;
  runCloudAction(action: CloudSettingsAction): Promise<void>;
  resetRemoteState(): void;
  closePairingDialog(): void;
  /** Synchronously mounts all deferred rows in a currently filtered section (by ID). */
  materializeSection(sectionId: string): boolean;
  /** Synchronously mounts all deferred sections in a currently filtered category; returns count newly completed. */
  materializeCategory(categoryId: SettingsCategoryId): number;
  /** Synchronously mounts the deferred section/chunk owning `path` and returns its row element if present. */
  materializeField(path: string): HTMLElement | null;
  /** Clears hiding filters if needed, expands all ancestors of `path`, and reveals/focuses its row. */
  focusField(path: string): HTMLElement | null;
}

/** Compact trailing cues rendered on a Settings disclosure header button. */
export interface SettingsDisclosureCues {
  readonly status?: string;
  readonly statusTone?: 'on' | 'off' | 'warn';
  readonly modified?: number;
  readonly count?: number;
}

/** Options for {@link createSettingsDisclosure}. */
export interface SettingsDisclosureOptions {
  readonly host: HTMLElement;
  readonly key: string;
  readonly level: 1 | 2 | 3;
  readonly title: string;
  readonly onToggle: (nextOpen: boolean) => void;
  readonly onBeforeCollapse?: (head: HTMLHeadingElement) => void;
  readonly signal?: AbortSignal;
}

/** Reusable single-row hairline disclosure handle for Settings L1/L2/L3+ sections. */
export interface SettingsDisclosure {
  readonly host: HTMLElement;
  readonly head: HTMLHeadingElement;
  readonly button: HTMLButtonElement;
  readonly titleEl: HTMLSpanElement;
  readonly panel: HTMLDivElement;
  isOpen(): boolean;
  setOpen(open: boolean): void;
  setTitle(title: string): void;
  setCues(cues: SettingsDisclosureCues): void;
}

/** Node in a hierarchical Settings section tree with rolled-up field and modified counts. */
export interface SettingsSectionNode {
  readonly sec: SettingsSectionView;
  parentId: string | null;
  readonly children: SettingsSectionNode[];
  readonly ownFields: number;
  readonly ownModified: number;
  totalFields: number;
  totalModified: number;
}

let settingsDiscSeq = 0;

/** Creates a collapsed-by-default single-row hairline disclosure inside `opts.host`. */
export function createSettingsDisclosure(
  doc: Document,
  opts: SettingsDisclosureOptions,
): SettingsDisclosure {
  const { host, key, level, title, onToggle, onBeforeCollapse, signal: sig } = opts;
  const lvl = String(level);
  const head = doc.createElement(level === 1 ? 'h2' : level === 2 ? 'h3' : 'h4');
  head.className = 'imp-wb-disc-head imp-section-sticky-head';
  head.dataset['impStickyHead'] = '1';
  head.dataset['impStickyCollapsed'] = 'true';
  head.dataset['impStickyLabel'] = title;
  const button = doc.createElement('button');
  button.type = 'button';
  button.className = 'imp-wb-disc-btn';
  button.dataset['action'] = 'toggle-disclosure';
  button.dataset['discKey'] = key;
  button.dataset['level'] = lvl;
  const panel = doc.createElement('div');
  panel.id = `imp-wb-disc-${++settingsDiscSeq}`;
  panel.className = 'imp-wb-disc-panel';
  panel.dataset['part'] = 'disc-panel';
  panel.dataset['level'] = lvl;
  panel.hidden = true;
  button.setAttribute('aria-expanded', 'false');
  button.setAttribute('aria-controls', panel.id);
  const titleEl = doc.createElement('span');
  titleEl.className = 'imp-wb-disc-title';
  titleEl.textContent = title;
  button.append(titleEl);
  head.append(button);
  host.dataset['expanded'] = 'false';
  host.dataset['discLevel'] = lvl;
  host.dataset['impStickySection'] = '1';
  host.append(head, panel);

  let open = false;
  let statusEl: HTMLSpanElement | null = null;
  let modEl: HTMLSpanElement | null = null;
  let countEl: HTMLSpanElement | null = null;

  const syncCue = (
    cur: HTMLSpanElement | null,
    part: string,
    text: string | null,
    before: Node | null,
  ): HTMLSpanElement | null => {
    if (text === null) {
      cur?.remove();
      return null;
    }
    let el = cur;
    if (!el) {
      el = doc.createElement('span');
      el.className = 'imp-wb-disc-cue';
      el.dataset['part'] = part;
      button.insertBefore(el, before);
    }
    if (el.textContent !== text) el.textContent = text;
    return el;
  };

  button.addEventListener('click', () => {
    const next = !open;
    if (!next) onBeforeCollapse?.(head);
    onToggle(next);
  }, sig ? { signal: sig } : undefined);

  return {
    host,
    head,
    button,
    titleEl,
    panel,
    isOpen: () => open,
    setOpen(next: boolean): void {
      if (open === next) return;
      open = next;
      if (!next) {
        if (typeof panel.querySelectorAll === 'function') {
          for (const sel of Array.from(panel.querySelectorAll<ImpSelect>('imp-select[open]'))) {
            sel.open = false;
          }
        }
        const active = doc.activeElement;
        if (active && panel.contains(active)) {
          button.focus({ preventScroll: true });
        }
      }
      panel.hidden = !next;
      button.setAttribute('aria-expanded', next ? 'true' : 'false');
      host.dataset['expanded'] = next ? 'true' : 'false';
      head.dataset['impStickyCollapsed'] = next ? 'false' : 'true';
      if (!next) head.dataset['impStickyStuck'] = 'false';
    },
    setTitle(next: string): void {
      if (titleEl.textContent !== next) titleEl.textContent = next;
      if (head.dataset['impStickyLabel'] !== next) head.dataset['impStickyLabel'] = next;
    },
    setCues(cues: SettingsDisclosureCues): void {
      countEl = syncCue(countEl, 'disc-count', cues.count !== undefined ? String(cues.count) : null, null);
      const mod = cues.modified ?? 0;
      modEl = syncCue(modEl, 'disc-mod', mod > 0 ? `${mod} mod` : null, countEl);
      if (modEl) modEl.title = `${mod} modified`;
      statusEl = syncCue(statusEl, 'disc-status', cues.status || null, modEl ?? countEl);
      if (statusEl) {
        if (cues.statusTone) statusEl.dataset['tone'] = cues.statusTone;
        else delete statusEl.dataset['tone'];
      }
    },
  };
}

/** Builds a dotted-ID hierarchy for same-category/same-plugin sections (excluding bare `plugins` host). */
export function buildSettingsSectionTree(
  sections: readonly SettingsSectionView[],
  modOnly: boolean,
): SettingsSectionNode[] {
  const nodes: SettingsSectionNode[] = [];
  const byId = new Map<string, SettingsSectionNode>();
  for (const sec of sections) {
    const incEn = Boolean(sec.enabledField && (!modOnly || sec.enabledField.modified));
    let ownModified = incEn && sec.enabledField!.modified ? 1 : 0;
    for (const f of sec.fields) if (f.modified) ownModified++;
    const ownFields = sec.fields.length + (incEn ? 1 : 0);
    const node: SettingsSectionNode = {
      sec,
      parentId: null,
      children: [],
      ownFields,
      ownModified,
      totalFields: ownFields,
      totalModified: ownModified,
    };
    nodes.push(node);
    byId.set(sec.id, node);
  }
  const roots: SettingsSectionNode[] = [];
  for (const node of nodes) {
    const { id, category, plugin } = node.sec;
    let parent: SettingsSectionNode | null = null;
    let dot = id.lastIndexOf('.');
    while (dot > 0) {
      const pfx = id.slice(0, dot);
      if (pfx !== 'plugins') {
        const cand = byId.get(pfx);
        if (cand && cand.sec.category === category && (cand.sec.plugin ?? '') === (plugin ?? '')) {
          parent = cand;
          break;
        }
      }
      dot = id.lastIndexOf('.', dot - 1);
    }
    if (parent) {
      node.parentId = parent.sec.id;
      parent.children.push(node);
    } else {
      roots.push(node);
    }
  }
  const rollup = (node: SettingsSectionNode): void => {
    for (const ch of node.children) {
      rollup(ch);
      node.totalFields += ch.totalFields;
      node.totalModified += ch.totalModified;
    }
  };
  for (const r of roots) rollup(r);
  return roots;
}

const VERSIONS_EXPLICIT_SECTIONS = new Set([
  'versions', 'version', 'updates', 'update', 'about',
]);
const PROVIDER_EXPLICIT_SECTIONS = new Set([
  'providers', 'provider', 'packages', 'package', 'agent-runtimes', 'agent_runtimes', 'onboarding',
]);
const VERSIONS_EXCLUDED_SECTIONS = new Set([
  'appearance', 'ui',
  ...PROVIDER_EXPLICIT_SECTIONS,
  ...REMOTE_ACCESS_SECTION_ALIASES,
  ...SPACES_SECTION_ALIASES,
  ...CLOUD_SECTION_ALIASES,
  ...PERMISSIONS_SECTION_ALIASES,
  ...NAVIGATION_SECTION_ALIASES,
  OFFLINE_SHELL_SECTION_ID, 'offline', 'storage',
  NOTIFICATIONS_SECTION_ID, 'push', 'background',
  CONFIG_NOTICES_SECTION_ID, 'notices', 'warnings', 'unmodeled',
]);
const PROVIDER_EXCLUDED_SECTIONS = new Set([
  ...SETTINGS_CATEGORIES.filter((c) => c.id !== 'plugins' && c.id !== 'models').map((c) => c.id),
  'ui',
  ...VERSIONS_EXPLICIT_SECTIONS,
  ...REMOTE_ACCESS_SECTION_ALIASES,
  ...SPACES_SECTION_ALIASES,
  ...CLOUD_SECTION_ALIASES,
  ...PERMISSIONS_SECTION_ALIASES,
  ...NAVIGATION_SECTION_ALIASES,
  OFFLINE_SHELL_SECTION_ID, 'offline', 'storage',
  NOTIFICATIONS_SECTION_ID, 'push', 'background',
  CONFIG_NOTICES_SECTION_ID, 'notices', 'warnings', 'unmodeled',
]);
const DISC_KEY_DEVICES = 'cat:paired-devices';
const DISC_KEY_SPACES = 'cat:spaces';
const DISC_KEY_CLOUD = 'cat:cloud';
const DISC_KEY_PERMISSIONS = 'cat:permissions';
const DISC_KEY_VERSIONS = 'cat:versions';
const DISC_KEY_PROVIDERS = 'cat:providers';
const DISC_KEY_OFFLINE = 'cat:offline-storage';
const DISC_KEY_NOTIFICATIONS = 'cat:notifications';
const DISC_KEY_NAVIGATION = 'cat:navigation';
const DISC_KEY_CONFIG_NOTICES = 'cat:config-notices';

const SETTINGS_COMPACT_BREAKPOINT_PX = 768;
const SETTINGS_EAGER_ROWS_COMPACT = 6;
const SETTINGS_EAGER_ROWS_DESKTOP = 10;
const SETTINGS_FILTERED_EAGER_MAX_ROWS = 40;
const SETTINGS_LAZY_CHUNK_ROWS = 12;
const SETTINGS_LAZY_CHUNK_TAIL_MERGE = 3;
const SETTINGS_LAZY_ROOT_MARGIN_PX = 240;
const SETTINGS_LAZY_ROOT_MARGIN = `${SETTINGS_LAZY_ROOT_MARGIN_PX}px 0px`;
const SETTINGS_LAZY_FRAME_BUDGET_MS = 8;
const SETTINGS_DISC_ROW_DESKTOP_PX = 34;
const SETTINGS_DISC_ROW_COMPACT_PX = 44;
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
  readonly pluginShortcuts?: readonly WorkbenchPluginShortcutDecl[];
  readonly platform?: KeyPlatform;
  readonly onSelectField?: (field: SettingFieldView) => void;
  readonly onSelectShortcut?: (plugin: string, command: string) => void;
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
    const lbl = field.path === 'ui.theme'
      ? formatThemeOptionLabel(opt)
      : formatEnumOptionLabel(field.schema, opt);
    if (lbl !== opt) keywords.push(lbl);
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
    const filtered = filterSettingsSections(stripRawShortcutSections(snapshot.sections), opts.query ?? '', modOnly, opts.section ?? '');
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
    if (opts.pluginShortcuts) {
      const plat = opts.platform ?? detectPlatform();
      const scSec = snapshot.sections.find((s) => s.id === SHORTCUTS_SECTION_ID);
      const sk = (opts.section ?? '').trim().toLowerCase();
      const secOk = !sk || sk === SHORTCUTS_SECTION_ID || sk === PLUGIN_SHORTCUTS_SECTION_ID || (scSec && sk === scSec.category);
      const qTok = splitSearchTagTokens((opts.query ?? '').trim());
      const q = qTok.rest.trim().toLowerCase();
      const gq = scSec && q && (scSec.title.toLowerCase().includes(q) || scSec.id.includes(q)) ? '' : q;
      if (scSec && secOk && qTok.tags.length === 0) {
        const catTitle = SETTINGS_CATEGORIES.find((c) => c.id === scSec.category)?.title ?? 'Appearance';
        const category = `${catTitle} \u203a ${scSec.title || 'Keyboard Shortcuts'}`;
        for (const g of buildShortcutGroups(snapshot, opts.pluginShortcuts, plat)) {
          for (const r of g.rows) {
            if ((modOnly && !r.modified) || !scRowMatches(r, g.title, gq, plat)) continue;
            const fmt = r.chords.map((c) => formatChord(c, plat));
            const badge = trimSearchBadge(fmt.join(', ') || 'Unbound');
            out.push({
              id: `setting:${r.leafPath}`,
              label: r.title,
              description: r.desc ? `${r.command} \u00b7 ${r.desc}` : r.command,
              category,
              ...(badge ? { badge } : {}),
              icon: r.locked ? 'lock' : 'settings',
              keywords: [r.command, r.leafPath, r.plugin, g.title, 'shortcut', 'keyboard', ...r.chords, ...fmt, ...(r.modified ? ['modified'] : [])],
              ...(opts.onSelectShortcut ? { onSelect: () => opts.onSelectShortcut!(r.plugin, r.command) } : {}),
            });
          }
        }
      }
    }
  }
  if (opts.includePairedDevices) {
    const category = 'Access \u203a Device Pairing';
    const devices = opts.devices ?? [];
    out.push({
      id: `settings-section:${PAIRED_DEVICES_SECTION_ID}`,
      label: 'Device Pairing & Remote Access',
      description: 'Pairing Mode QR code, Tailscale HTTPS status, and revocable paired devices',
      category,
      ...(devices.length > 0 ? { badge: String(devices.length) } : {}),
      icon: 'lock',
      keywords: PAIRED_DEVICES_SEARCH_TEXT.split(' '),
      ...(opts.onSelectDevices ? { onSelect: () => opts.onSelectDevices!() } : {}),
    });
    for (const d of devices) {
      const scope = primaryDeviceScope(d.scopes);
      const badge = d.revoked_at_ms !== null ? 'Revoked' : d.current ? 'This device' : scope;
      const desc = [d.platform, d.tailscale_login, d.principal, scope, d.device_id].filter(Boolean).join(' \u00b7 ');
      out.push({
        id: `settings-device:${d.device_id}`,
        label: d.label || d.device_id,
        description: desc,
        category,
        badge,
        icon: 'lock',
        keywords: [
          d.device_id,
          d.principal,
          scope,
          ...(d.platform ? [d.platform] : []),
          ...(d.tailscale_login ? [d.tailscale_login] : []),
          badge,
        ],
        ...(opts.onSelectDevice ? { onSelect: () => opts.onSelectDevice!(d) } : {}),
      });
    }
  }
  return out;
}

const SETTINGS_EDITOR_CSS = `@layer widgets {
  body[data-wb-settings-head='1'] > .imp-toast-region {
    inset-block-start: calc(var(--imp-space-1) + max(var(--_toast-t, 0px), var(--imp-inset-top), var(--_wb-settings-head-b, 0px)));
    inset-inline-start: calc(var(--imp-space-4) + var(--_s, 0px));
    inset-inline-end: calc(var(--imp-space-4) + var(--_e, 0px));
    margin-inline: auto;
    align-items: center;

    > imp-toast {
      inline-size: fit-content;
      max-inline-size: 100%;
    }

    @media (pointer: fine) and (min-width: 40.01rem) {
      > imp-toast {
        padding-block: var(--imp-space-1);
      }
    }

    @media (max-width: 40rem) {
      inset-block-start: calc(var(--imp-space-2) + max(var(--_toast-t, 0px), var(--imp-inset-top), var(--_wb-settings-head-b, 0px)));
      inset-inline-start: calc(var(--imp-space-3) + var(--_s, 0px));
      inset-inline-end: calc(var(--imp-space-3) + var(--_e, 0px));
      align-items: stretch;

      > imp-toast {
        inline-size: 100%;
      }
    }
  }

  .imp-wb-logo-info {
    display: flex;
    align-items: flex-start;
    gap: var(--imp-space-3);
    min-inline-size: 0;
  }

  .imp-wb-logo-preview {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    flex: 0 0 auto;
    inline-size: 44px;
    block-size: 44px;
    margin-block-start: var(--imp-space-0h);
  }

  .imp-wb-logo-preview > svg {
    display: block;
    inline-size: 44px;
    block-size: 44px;
  }

  .imp-wb-logo-keys {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: var(--imp-space-2);
  }

  .imp-wb-logo-contrast {
    margin: 0;
    font-size: var(--imp-fs-xs);
    color: var(--imp-fg-subtle);
    font-variant-numeric: tabular-nums lining-nums;
  }

  .imp-wb-logo-contrast[data-low-contrast='true'] {
    color: var(--imp-warn);
  }

  .imp-wb-logo-ctl {
    align-items: stretch;
  }

  .imp-wb-logo-field {
    display: flex;
    align-items: center;
    gap: var(--imp-space-2);
    inline-size: 100%;
    min-inline-size: 0;
  }

  .imp-wb-logo-label {
    flex: 0 0 76px;
    font-size: var(--imp-fs-xs);
    color: var(--imp-fg-muted);
    white-space: nowrap;
  }

  .imp-wb-logo-inputs {
    display: flex;
    align-items: center;
    gap: var(--imp-space-1);
    flex: 1 1 auto;
    min-inline-size: 0;
  }

  .imp-wb-logo-picker {
    flex: 0 0 auto;
    inline-size: var(--imp-control-sm);
    block-size: var(--imp-control-sm);
    min-block-size: var(--imp-control-sm);
    padding: 2px;
    border: var(--imp-border-width) solid var(--imp-border-strong);
    border-radius: var(--imp-radius-sm);
    background: var(--imp-surface-2);
    cursor: pointer;
    box-sizing: border-box;
  }

  .imp-wb-logo-picker::-webkit-color-swatch-wrapper {
    padding: 0;
  }

  .imp-wb-logo-picker::-webkit-color-swatch,
  .imp-wb-logo-picker::-moz-color-swatch {
    border: none;
    border-radius: calc(var(--imp-radius-sm) - 3px);
  }

  .imp-wb-logo-picker:focus-visible {
    outline: 2px solid var(--imp-focus-ring);
    outline-offset: 1px;
  }

  .imp-wb-logo-picker:disabled {
    opacity: 0.5;
    cursor: not-allowed;
  }

  .imp-wb-logo-hex {
    flex: 1 1 96px;
    min-inline-size: 0;
    font-family: var(--imp-font-mono);
  }

  .imp-wb-logo-hex input {
    font-family: var(--imp-font-mono);
    direction: ltr;
    unicode-bidi: isolate;
  }

  .imp-wb-logo-actions {
    display: flex;
    justify-content: flex-end;
    inline-size: 100%;
  }

  .imp-wb-sc,
  .imp-wb-sc-list,
  .imp-wb-sc-grp {
    display: flex;
    flex-direction: column;
    gap: var(--imp-space-2);
    min-inline-size: 0;
  }

  .imp-wb-sc {
    padding-block-start: var(--imp-space-2);
    padding-inline-start: calc(var(--imp-space-2) + 2px);
  }

  .imp-wb-sc > imp-input {
    inline-size: 100%;
  }

  .imp-wb-sc-grp {
    gap: 0;
  }

  .imp-wb-sc-gh,
  .imp-wb-sc-line,
  .imp-wb-sc-ctl,
  .imp-wb-sc-rec {
    display: flex;
    align-items: center;
    gap: var(--imp-space-1);
    min-inline-size: 0;
  }

  .imp-wb-sc-gh,
  .imp-wb-sc-line,
  .imp-wb-sc-rec {
    justify-content: space-between;
    border-block-end: var(--imp-border-width) solid var(--imp-border-subtle);
    min-block-size: var(--imp-control-md);
  }

  .imp-wb-sc-gt {
    flex: 1 1 auto;
    min-inline-size: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: var(--imp-fs-xs);
    font-weight: var(--imp-fw-semibold);
    color: var(--imp-fg-muted);
  }

  .imp-wb-sc-title {
    flex: 1;
    min-inline-size: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: var(--imp-fs-sm);
  }

  .imp-wb-sc-row[data-modified='true'] .imp-wb-sc-title {
    color: var(--imp-accent-text);
    font-weight: var(--imp-fw-medium);
  }

  .imp-wb-sc-ctl {
    flex-shrink: 0;
    max-inline-size: 72%;
  }

  .imp-wb-sc-b {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    gap: var(--imp-space-1);
    min-block-size: var(--imp-control-sm);
    padding-inline: var(--imp-space-1);
    border: var(--imp-border-width) solid transparent;
    border-radius: var(--imp-radius-sm);
    background: transparent;
    color: var(--imp-fg-muted);
    font: inherit;
    font-size: var(--imp-fs-2xs);
    white-space: nowrap;
    cursor: pointer;
  }

  .imp-wb-sc-key,
  .imp-wb-sc-box {
    border-color: var(--imp-border);
    background: var(--imp-surface-1);
    color: var(--imp-fg);
    min-inline-size: 0;
    overflow: hidden;
  }

  .imp-wb-sc-jump {
    align-self: flex-start;
    color: var(--imp-accent-text);
  }

  .imp-wb-sc-b:disabled {
    opacity: 0.5;
    cursor: not-allowed;
  }

  .imp-wb-sc-b:focus-visible,
  .imp-wb-sc-grp:focus-visible {
    outline: 2px solid var(--imp-focus-ring);
    outline-offset: -1px;
  }

  .imp-wb-sc-rec {
    flex-wrap: wrap;
    padding-block: var(--imp-space-1);
  }

  .imp-wb-sc-box {
    flex: 1 1 140px;
    justify-content: flex-start;
    border-color: var(--imp-accent);
    white-space: normal;
    cursor: text;
  }

  .imp-wb-sc-txt {
    display: none;
    overflow: hidden;
    text-overflow: ellipsis;
    font-family: var(--imp-font-mono);
    direction: ltr;
    unicode-bidi: isolate;
  }

  .imp-wb-sc-m,
  .imp-wb-sc-msg {
    margin: 0;
    font-size: var(--imp-fs-2xs);
    color: var(--imp-fg-muted);
  }

  .imp-wb-sc-msg {
    flex-basis: 100%;
    color: var(--imp-warn);
  }

  .imp-wb-sc-msg[data-severity='error'] {
    color: var(--imp-danger);
  }

  .imp-wb-sc-inact {
    margin-block-start: var(--imp-space-2);
    padding-block-start: var(--imp-space-2);
    border-block-start: var(--imp-border-width) solid var(--imp-border-subtle);
  }

  .imp-wb-settings-banner-body {
    display: flex;
    flex-direction: column;
    gap: var(--imp-space-2);
    min-inline-size: 0;
  }

  .imp-wb-settings-banner-body > .imp-wb-settings-banner-actions {
    margin-block-start: 0;
    flex: 0 0 auto;
  }

  .imp-wb-settings-empty-workbench > .imp-wb-settings-banner-actions {
    margin-block-start: 0;
    max-inline-size: 100%;
    min-inline-size: 0;
  }

  .imp-wb-toml-meta {
    display: flex;
    align-items: center;
    justify-content: space-between;
    flex-wrap: wrap;
    gap: var(--imp-space-2);
    margin-block-end: var(--imp-space-2);
    font-size: var(--imp-fs-xs);
    color: var(--imp-fg-muted);
    min-inline-size: 0;
  }

  .imp-wb-toml-meta > .imp-wb-settings-path {
    flex: 1 1 15rem;
  }

  .imp-wb-toml-actions {
    display: inline-flex;
    align-items: center;
    gap: var(--imp-space-1);
    flex: 0 0 auto;
    inline-size: auto;
  }

  .imp-wb-device-detail {
    grid-column: 1 / -1;
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--imp-space-1) var(--imp-space-3);
    padding: var(--imp-space-1) var(--imp-space-2) var(--imp-space-2);
    border-block-start: var(--imp-border-width) solid var(--imp-border-subtle);
    font-size: var(--imp-fs-2xs);
    line-height: var(--imp-lh-prose);
    color: var(--imp-fg-muted);
    min-inline-size: 0;
  }

  .imp-wb-device-id {
    font-family: var(--imp-font-mono);
    color: var(--imp-fg-subtle);
    direction: ltr;
    unicode-bidi: isolate;
    overflow-wrap: anywhere;
  }

  .imp-wb-device-detail-btn {
    flex: 0 0 auto;
  }

  .imp-wb-device-chev {
    display: inline-block;
    inline-size: 6px;
    block-size: 6px;
    border-block-start: 1.5px solid var(--imp-fg-muted);
    border-inline-end: 1.5px solid var(--imp-fg-muted);
    transform: rotate(45deg);
    transition: transform var(--imp-duration-fast) var(--imp-ease-standard);
  }

  .imp-wb-device-detail-btn:dir(rtl) > .imp-wb-device-chev {
    transform: rotate(-45deg);
  }

  .imp-wb-device-detail-btn[aria-expanded='true'] > .imp-wb-device-chev {
    transform: rotate(135deg);
  }

  .imp-wb-device-detail-btn[aria-expanded='true']:dir(rtl) > .imp-wb-device-chev {
    transform: rotate(-135deg);
  }

  .imp-wb-storage-meta {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--imp-space-1) var(--imp-space-2);
    margin-block-start: var(--imp-space-1);
    font-size: var(--imp-fs-xs);
    color: var(--imp-fg-muted);
    font-variant-numeric: tabular-nums lining-nums;
  }

  .imp-wb-storage-grid {
    display: grid;
    grid-template-columns: repeat(3, minmax(0, 1fr));
    gap: var(--imp-border-width);
    margin: var(--imp-space-2) 0 0;
    padding: 0;
    border: var(--imp-border-width) solid var(--imp-border-subtle);
    border-radius: var(--imp-radius-sm);
    background: var(--imp-border-subtle);
    overflow: hidden;
  }

  .imp-wb-storage-cell {
    display: flex;
    flex-direction: column;
    gap: 0;
    padding: var(--imp-space-1) var(--imp-space-2);
    background: var(--imp-surface-1);
    min-inline-size: 0;
  }

  .imp-wb-storage-cell > dt {
    font-size: var(--imp-fs-2xs);
    color: var(--imp-fg-muted);
  }

  .imp-wb-storage-cell > dd {
    margin: 0;
    font-size: var(--imp-fs-xs);
    font-weight: var(--imp-fw-medium);
    color: var(--imp-fg);
    font-variant-numeric: tabular-nums lining-nums;
    overflow-wrap: anywhere;
  }

  .imp-wb-storage-actions {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--imp-space-1) var(--imp-space-2);
    margin-block-start: var(--imp-space-2);
  }

  .imp-wb-storage-cell[data-empty='true'] {
    background: var(--imp-surface-2);
  }

  .imp-wb-storage-cell[data-empty='true'] > dt,
  .imp-wb-storage-cell[data-empty='true'] > dd {
    color: var(--imp-fg-subtle);
    font-weight: var(--imp-fw-regular);
  }

  .imp-wb-pair-mode {
    display: flex;
    align-items: center;
    justify-content: center;
    flex-wrap: wrap;
    gap: var(--imp-space-2) var(--imp-space-4);
    min-inline-size: 0;
  }

  .imp-wb-pair-loading {
    display: flex;
    align-items: center;
    justify-content: center;
    min-block-size: 160px;
    margin: 0;
    font-size: var(--imp-fs-sm);
    color: var(--imp-fg-muted);
  }

  .imp-wb-pair-body,
  .imp-wb-pair-form,
  .imp-wb-pair-offer,
  .imp-wb-pair-secret {
    display: flex;
    flex-direction: column;
    gap: var(--imp-space-3);
    min-inline-size: 0;
  }

  .imp-wb-pair-field {
    display: flex;
    flex-direction: column;
    gap: var(--imp-space-1);
    min-inline-size: 0;
  }

  .imp-wb-pair-field > :is(imp-input, imp-select) {
    inline-size: 100%;
  }

  .imp-wb-pair-label {
    font-size: var(--imp-fs-xs);
    font-weight: var(--imp-fw-medium);
    color: var(--imp-fg-muted);
  }

  .imp-wb-pair-meta {
    display: flex;
    align-items: center;
    justify-content: space-between;
    flex-wrap: wrap;
    gap: var(--imp-space-2);
    font-size: var(--imp-fs-xs);
    color: var(--imp-fg-muted);
    min-inline-size: 0;
  }

  .imp-wb-pair-meta-left {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: var(--imp-space-1);
    min-inline-size: 0;
  }

  .imp-wb-pair-countdown {
    font-family: var(--imp-font-mono);
    font-size: var(--imp-fs-xs);
    font-weight: var(--imp-fw-semibold);
    font-variant-numeric: tabular-nums lining-nums;
    color: var(--imp-fg);
  }

  .imp-wb-pair-countdown[data-urgent='true'] {
    color: var(--imp-warn);
  }

  /* Local light-scheme island so unregistered light-dark() --imp-* tokens yield a scannable dark-on-light QR in dark themes. */
  .imp-wb-pair-qr {
    color-scheme: light;
    display: flex;
    align-items: center;
    justify-content: center;
    align-self: center;
    inline-size: min(220px, 100%);
    aspect-ratio: 1 / 1;
    padding: var(--imp-space-2);
    box-sizing: border-box;
    background: var(--imp-surface-2);
    color: var(--imp-fg);
    border: var(--imp-border-width) solid var(--imp-border-strong);
    border-radius: var(--imp-radius-md);
  }

  .imp-wb-pair-qr > svg {
    display: block;
    inline-size: 100%;
    block-size: 100%;
  }

  .imp-wb-pair-code-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    flex-wrap: wrap;
    gap: var(--imp-space-2);
    padding: var(--imp-space-2) var(--imp-space-3);
    background: var(--imp-surface-3);
    border: var(--imp-border-width) solid var(--imp-border);
    border-radius: var(--imp-radius-md);
    min-inline-size: 0;
  }

  .imp-wb-pair-code {
    font-family: var(--imp-font-mono);
    font-size: var(--imp-fs-xl);
    font-weight: var(--imp-fw-semibold);
    letter-spacing: 0.08em;
    font-variant-numeric: tabular-nums lining-nums;
    color: var(--imp-fg);
    user-select: all;
  }

  .imp-wb-pair-server {
    display: flex;
    align-items: baseline;
    justify-content: space-between;
    flex-wrap: wrap;
    gap: var(--imp-space-1) var(--imp-space-2);
    min-inline-size: 0;
  }

  .imp-wb-pair-server-url {
    font-family: var(--imp-font-mono);
    font-size: var(--imp-fs-2xs);
    color: var(--imp-fg);
    overflow-wrap: anywhere;
    word-break: break-word;
    user-select: all;
    min-inline-size: 0;
  }

  .imp-wb-pair-uri-row {
    display: flex;
    flex-direction: column;
    gap: var(--imp-space-1);
    min-inline-size: 0;
  }

  .imp-wb-pair-uri-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--imp-space-2);
  }

  .imp-wb-pair-uri {
    display: block;
    padding: var(--imp-space-2);
    background: var(--imp-surface-3);
    border: var(--imp-border-width) solid var(--imp-border);
    border-radius: var(--imp-radius-sm);
    font-family: var(--imp-font-mono);
    font-size: var(--imp-fs-2xs);
    color: var(--imp-fg-muted);
    overflow-wrap: anywhere;
    word-break: break-word;
    user-select: all;
    max-block-size: 96px;
    overflow-y: auto;
    overscroll-behavior-x: contain;
    overscroll-behavior-y: auto;
    -webkit-overflow-scrolling: touch;
  }

  .imp-wb-pair-hint {
    margin: 0;
    font-size: var(--imp-fs-xs);
    color: var(--imp-fg-subtle);
    line-height: var(--imp-lh-prose);
  }

  .imp-wb-pair-actions {
    display: flex;
    align-items: center;
    justify-content: flex-end;
    flex-wrap: wrap;
    gap: var(--imp-space-2);
  }

  .imp-wb-notices {
    display: flex;
    flex-direction: column;
    gap: var(--imp-space-2);
    padding-block-start: var(--imp-space-2);
    min-inline-size: 0;
  }

  .imp-wb-notices-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    flex-wrap: wrap;
    gap: var(--imp-space-2);
    min-inline-size: 0;
  }

  .imp-wb-notices-group {
    display: flex;
    flex-direction: column;
    gap: var(--imp-space-1);
    min-inline-size: 0;
  }

  .imp-wb-notices-label {
    margin: 0;
    font-size: var(--imp-fs-xs);
    font-weight: var(--imp-fw-semibold);
    color: var(--imp-fg);
  }

  .imp-wb-notices-chips {
    display: flex;
    flex-wrap: wrap;
    gap: var(--imp-space-1);
    min-inline-size: 0;
  }

  .imp-wb-notices-list {
    display: flex;
    flex-direction: column;
    margin: 0;
    padding: 0;
    list-style: none;
    border-block-start: var(--imp-border-width) solid var(--imp-border-subtle);
    min-inline-size: 0;
  }

  .imp-wb-notices-item {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: var(--imp-space-1) var(--imp-space-2);
    padding-block: var(--imp-space-1);
    border-block-end: var(--imp-border-width) solid var(--imp-border-subtle);
    font-size: var(--imp-fs-xs);
    line-height: var(--imp-lh-prose);
    color: var(--imp-fg-muted);
    min-inline-size: 0;
    overflow-wrap: anywhere;
  }

  .imp-wb-notices-item > :is(span, code) {
    min-inline-size: 0;
    max-inline-size: 100%;
    overflow-wrap: anywhere;
  }

  .imp-wb-notices-path {
    font-family: var(--imp-font-mono);
    font-size: var(--imp-fs-2xs);
    color: var(--imp-fg);
    direction: ltr;
    unicode-bidi: isolate;
    overflow-wrap: anywhere;
  }

  @container (min-inline-size: 28rem) {
    .imp-wb-settings-banner-body {
      flex-direction: row;
      align-items: center;
      justify-content: space-between;
      gap: var(--imp-space-3);
    }

    .imp-wb-settings-banner-body > .imp-wb-settings-banner-actions {
      justify-content: flex-end;
    }
  }

  @container (max-inline-size: 30rem) {
    .imp-wb-ra-row {
      gap: 0 var(--imp-space-2);
      padding-block: var(--imp-space-0h);
    }

    .imp-wb-ra-url-wrap {
      flex: 1 1 auto;
      justify-content: space-between;
    }

    .imp-wb-ra-cli {
      inline-size: 100%;
      justify-content: space-between;
      border-block-start: var(--imp-border-width) solid var(--imp-border-subtle);
    }
  }

  @container (max-inline-size: 40rem) {
    .imp-wb-logo-actions {
      justify-content: flex-start;
    }

    .imp-wb-storage-grid {
      grid-template-columns: repeat(2, minmax(0, 1fr));
    }
  }

  @media (prefers-reduced-motion: reduce) {
    .imp-wb-device-chev {
      transition: none;
    }
  }

  @media (any-pointer: coarse) {
    .imp-wb-setting-info .imp-wb-logo-keys {
      row-gap: var(--imp-space-8);
    }

    .imp-wb-logo-picker {
      inline-size: max(var(--imp-control-sm), var(--imp-touch-min));
      block-size: max(var(--imp-control-sm), var(--imp-touch-min));
      min-block-size: max(var(--imp-control-sm), var(--imp-touch-min));
    }

    .imp-wb-sc imp-kbd {
      display: none;
    }

    .imp-wb-sc-txt {
      display: inline;
    }

    .imp-wb-sc-b {
      min-inline-size: var(--imp-touch-min);
      min-block-size: var(--imp-touch-min);
    }

    .imp-wb-sc-gh {
      min-block-size: var(--imp-touch-min);
    }

    .imp-wb-perm-row imp-button {
      min-inline-size: var(--imp-touch-min);
      min-block-size: var(--imp-touch-min);
    }

    .imp-wb-perm-list > .imp-wb-perm-row {
      padding-block: 0;
    }
  }

  .imp-wb-settings-cat[data-part='permissions'] > .imp-wb-disc-panel {
    padding-block-end: 0;
  }

  .imp-wb-perm {
    display: flex;
    flex-direction: column;
    gap: var(--imp-space-1);
    padding-block-start: var(--imp-space-0h);
    min-inline-size: 0;
  }

  .imp-wb-perm-def {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--imp-space-1) var(--imp-space-2);
    min-inline-size: 0;
  }

  .imp-wb-perm-def-meta {
    display: flex;
    flex-direction: column;
    gap: 0;
    flex: 1 1 12rem;
    min-inline-size: 0;
  }

  .imp-wb-perm-lbl {
    font-size: var(--imp-fs-sm);
    font-weight: var(--imp-fw-medium);
    line-height: var(--imp-lh-control);
    color: var(--imp-fg);
  }

  .imp-wb-perm-sub,
  .imp-wb-perm-empty {
    margin: 0;
    font-size: var(--imp-fs-2xs);
    line-height: 1.3;
    color: var(--imp-fg-muted);
    overflow-wrap: anywhere;
  }

  .imp-wb-perm-empty {
    padding-block-end: var(--imp-space-1);
  }

  .imp-wb-perm-list {
    display: flex;
    flex-direction: column;
    border-block-start: var(--imp-border-width) solid var(--imp-border-subtle);
    min-inline-size: 0;
  }

  .imp-wb-perm-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--imp-space-2);
    padding-block: var(--imp-space-0h);
    border-block-end: var(--imp-border-width) solid var(--imp-border-subtle);
    min-inline-size: 0;
    font-variant-numeric: tabular-nums lining-nums;
  }

  .imp-wb-perm-row:last-child {
    border-block-end: 0;
  }

  .imp-wb-perm-txt {
    flex: 1 1 auto;
    min-inline-size: 0;
    font-size: var(--imp-fs-xs);
    line-height: var(--imp-lh-control);
    color: var(--imp-fg-muted);
    overflow-wrap: anywhere;
  }

  .imp-wb-perm-txt > strong {
    font-weight: var(--imp-fw-semibold);
    color: var(--imp-fg);
  }

  .imp-wb-perm-err {
    margin: 0;
    padding: var(--imp-space-1) var(--imp-space-2);
    border-radius: var(--imp-radius-sm);
    background: var(--imp-danger-soft);
    color: var(--imp-on-danger-soft);
    font-size: var(--imp-fs-xs);
  }

  .imp-wb-perm [hidden] {
    display: none;
  }
}`;

const settingsStyledDocs = new WeakSet<Document>();
function ensureSettingsEditorStyles(doc: Document): void {
  if (settingsStyledDocs.has(doc)) return;
  const Ctor = doc.defaultView?.CSSStyleSheet ?? (typeof CSSStyleSheet === 'function' ? CSSStyleSheet : null);
  if (!Ctor || !Array.isArray(doc.adoptedStyleSheets)) return;
  try {
    const sh = new Ctor();
    sh.replaceSync(SETTINGS_EDITOR_CSS);
    doc.adoptedStyleSheets = [...doc.adoptedStyleSheets, sh];
    settingsStyledDocs.add(doc);
  } catch { /* ignore non-browser DOM shims */ }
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
  ensureSettingsEditorStyles(doc);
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

  const noopSticky: StickySectionsHandle = {
    measure() {},
    syncStuck() {},
    setActive() {},
    setObserveResize() {},
    anchorCollapse() { return false; },
    getActiveStackHeight() { return 0; },
    destroy() {},
  };
  const sticky: StickySectionsHandle = typeof page.style?.getPropertyValue === 'function'
    && typeof page.style?.setProperty === 'function'
    ? attachStickySections(page, { signal: opts.signal, observeResize: false })
    : noopSticky;
  let lastStickyBase = '';
  let lastToastClear = 0;
  // Store toast clearance on document.body (not documentElement) so stickyStyleMo never re-triggers.
  const syncToastClearance = (bottomPx: number): void => {
    const next = Number.isFinite(bottomPx) && bottomPx > 0 ? Math.round(bottomPx) : 0;
    if (next === lastToastClear) return;
    lastToastClear = next;
    const bodyEl = doc.body;
    if (!bodyEl?.style?.setProperty || !bodyEl.dataset) return;
    if (next > 0) {
      bodyEl.style.setProperty('--_wb-settings-head-b', `${next}px`);
      bodyEl.dataset['wbSettingsHead'] = '1';
    } else {
      bodyEl.style.removeProperty?.('--_wb-settings-head-b');
      delete bodyEl.dataset['wbSettingsHead'];
    }
  };
  opts.signal.addEventListener('abort', () => { syncToastClearance(0); }, { once: true });
  const syncStickyBase = (): void => {
    if (page.hidden || opts.signal.aborted || typeof page.style?.setProperty !== 'function') {
      syncToastClearance(0);
      return;
    }
    const view = doc.defaultView;
    const pageCs = typeof view?.getComputedStyle === 'function' ? view.getComputedStyle(page) : null;
    const padTop = Number.parseFloat(pageCs?.paddingBlockStart ?? '') || 0;
    const headRect = !head.hidden && typeof head.getBoundingClientRect === 'function'
      ? head.getBoundingClientRect()
      : null;
    const headH = headRect?.height ?? 0;
    syncToastClearance(headH > 0 && headRect ? headRect.bottom : 0);
    const basePx = Math.round((Math.max(0, padTop) + Math.max(0, headH)) * 10) / 10;
    const nextBase = `${basePx}px`;
    if (nextBase !== lastStickyBase) {
      lastStickyBase = nextBase;
      page.style.setProperty('--imp-sticky-base', nextBase);
    }
  };
  const measureSticky = (): void => {
    if (page.hidden || opts.signal.aborted) return;
    syncStickyBase();
    sticky.measure();
  };
  const anchorStickyCollapse = (h: HTMLElement): void => {
    if (page.hidden || opts.signal.aborted) return;
    syncStickyBase();
    sticky.anchorCollapse(h);
  };
  let stickyBaseRaf = 0;
  const schedStickyMeasure = (): void => {
    if (stickyBaseRaf || opts.signal.aborted) return;
    const view = doc.defaultView;
    if (view && typeof view.requestAnimationFrame === 'function') {
      stickyBaseRaf = view.requestAnimationFrame(() => {
        stickyBaseRaf = 0;
        measureSticky();
      });
    } else {
      measureSticky();
    }
  };
  let lastRoKey = '';
  let curRoPageW = 0;
  let curRoPageContentH = 0;
  let curRoHeadH = -1;
  const roHeadHeights = new WeakMap<Element, number>();
  const stickyRo = typeof ResizeObserver === 'function'
    ? new ResizeObserver((entries) => {
        let headChanged = false;
        for (const entry of entries) {
          const bb = entry.borderBoxSize?.[0];
          const cb = entry.contentBoxSize?.[0];
          if (entry.target === page) {
            curRoPageW = Math.round((bb?.inlineSize ?? entry.contentRect.width) * 10) / 10;
            curRoPageContentH = Math.round((cb?.blockSize ?? entry.contentRect.height) * 10) / 10;
          } else if (entry.target === head) {
            curRoHeadH = Math.round((bb?.blockSize ?? entry.contentRect.height) * 10) / 10;
          } else {
            const h = Math.round((bb?.blockSize ?? entry.contentRect.height) * 10) / 10;
            if (h > 0 && roHeadHeights.get(entry.target) !== h) {
              roHeadHeights.set(entry.target, h);
              headChanged = true;
            }
          }
        }
        if (curRoPageW <= 0 || curRoPageContentH <= 0) {
          syncToastClearance(0);
          lastRoKey = '';
          return;
        }
        const key = `${curRoPageW}:${curRoPageContentH}:${curRoHeadH}`;
        if (!headChanged && key === lastRoKey) return;
        lastRoKey = key;
        schedStickyMeasure();
      })
    : null;
  const observeStickyHead = (el: Element | null | undefined): void => {
    if (stickyRo && el) stickyRo.observe(el);
  };
  if (stickyRo) {
    stickyRo.observe(page);
    stickyRo.observe(head);
    opts.signal.addEventListener('abort', () => {
      stickyRo.disconnect();
      if (stickyBaseRaf && doc.defaultView?.cancelAnimationFrame) {
        doc.defaultView.cancelAnimationFrame(stickyBaseRaf);
        stickyBaseRaf = 0;
      }
    }, { once: true });
  }
  const coarseMql = typeof doc.defaultView?.matchMedia === 'function'
    ? doc.defaultView.matchMedia('(any-pointer: coarse)')
    : null;
  if (coarseMql) {
    const onPointerChange = (): void => {
      lastRoKey = '';
      schedStickyMeasure();
    };
    if (typeof coarseMql.addEventListener === 'function') {
      coarseMql.addEventListener('change', onPointerChange, { signal: opts.signal });
    } else if (typeof coarseMql.addListener === 'function') {
      coarseMql.addListener(onPointerChange);
      opts.signal.addEventListener('abort', () => { coarseMql.removeListener?.(onPointerChange); }, { once: true });
    }
  }
  const docEl = doc.documentElement;
  if (docEl && typeof MutationObserver === 'function') {
    const stickyStyleMo = new MutationObserver(() => {
      lastRoKey = '';
      schedStickyMeasure();
    });
    stickyStyleMo.observe(docEl, { attributes: true, attributeFilter: ['style', 'data-density', 'data-theme', 'dir'] });
    opts.signal.addEventListener('abort', () => { stickyStyleMo.disconnect(); }, { once: true });
  }
  let pointerFocus = false;
  let pointerFocusTimer: ReturnType<typeof setTimeout> | null = null;
  page.addEventListener('pointerdown', () => {
    pointerFocus = true;
    if (pointerFocusTimer !== null) clearTimeout(pointerFocusTimer);
    pointerFocusTimer = setTimeout(() => { pointerFocus = false; pointerFocusTimer = null; }, 250);
  }, { capture: true, passive: true, signal: opts.signal });
  page.addEventListener('keydown', () => {
    pointerFocus = false;
    if (pointerFocusTimer !== null) { clearTimeout(pointerFocusTimer); pointerFocusTimer = null; }
  }, { capture: true, passive: true, signal: opts.signal });
  opts.signal.addEventListener('abort', () => {
    if (pointerFocusTimer !== null) { clearTimeout(pointerFocusTimer); pointerFocusTimer = null; }
  }, { once: true });
  const isKeyboardFocus = (el: HTMLElement): boolean => {
    if (pointerFocus) return false;
    try { return typeof el.matches === 'function' ? el.matches(':focus-visible') : false; } catch { return false; }
  };
  const ensureBelowSticky = (target: HTMLElement | null): void => {
    if (!target || !target.isConnected || page.hidden || opts.signal.aborted) return;
    if (typeof target.getBoundingClientRect !== 'function' || typeof page.getBoundingClientRect !== 'function') return;
    measureSticky();
    ensureFocusVisible(target);
    sticky.syncStuck();
  };
  const scheduleRevealStickyClearance = (row: HTMLElement): void => {
    if (typeof row.getBoundingClientRect !== 'function') return;
    ensureBelowSticky(row);
    const view = doc.defaultView;
    if (!view || typeof view.requestAnimationFrame !== 'function') return;
    const ac = new AbortController();
    opts.signal.addEventListener('abort', () => ac.abort(), { once: true, signal: ac.signal });
    const cancel = (): void => ac.abort();
    page.addEventListener('wheel', cancel, { passive: true, once: true, signal: ac.signal });
    page.addEventListener('touchstart', cancel, { passive: true, once: true, signal: ac.signal });
    page.addEventListener('pointerdown', cancel, { passive: true, once: true, signal: ac.signal });
    const settle = (): void => {
      if (ac.signal.aborted || !row.isConnected) return;
      ensureBelowSticky(row);
    };
    page.addEventListener('scrollend', () => { settle(); ac.abort(); }, { once: true, signal: ac.signal });
    view.requestAnimationFrame(() => {
      if (ac.signal.aborted || !row.isConnected) return;
      view.requestAnimationFrame(() => { settle(); });
    });
    const t = setTimeout(() => { settle(); ac.abort(); }, 450);
    ac.signal.addEventListener('abort', () => clearTimeout(t), { once: true });
  };

  const bar = doc.createElement('div');
  bar.className = 'imp-wb-settings-bar';

  const filterInput = doc.createElement('imp-input') as ImpInput;
  filterInput.className = 'imp-wb-settings-filter';
  filterInput.size = 'sm';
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

  bar.append(filterInput, modBtn);

  const fileRow = doc.createElement('div');
  fileRow.className = 'imp-wb-settings-file';
  const filePathEl = doc.createElement('span');
  filePathEl.className = 'imp-wb-settings-path';
  filePathEl.dataset['part'] = 'file-caption';
  const fileOverridesEl = doc.createElement('span');
  fileOverridesEl.className = 'imp-wb-settings-overrides';
  fileOverridesEl.dataset['part'] = 'override-caption';
  fileOverridesEl.hidden = true;
  if (inShell) {
    fileRow.append(filePathEl, fileOverridesEl);
  } else {
    fileRow.append(filePathEl, fileOverridesEl, tomlBtn);
  }

  headInner.append(bar, fileRow);
  head.append(headInner);

  const body = doc.createElement('div');
  body.className = 'imp-wb-settings-body';

  const emptyWorkbenchNotice = doc.createElement('div');
  emptyWorkbenchNotice.className = 'imp-wb-settings-empty-workbench';
  emptyWorkbenchNotice.dataset['part'] = 'empty-workbench-notice';
  emptyWorkbenchNotice.setAttribute('role', 'status');
  emptyWorkbenchNotice.hidden = true;
  let emptyWorkbenchBuilt = false;
  const ensureEmptyWorkbenchNotice = (): void => {
    if (emptyWorkbenchBuilt) return;
    emptyWorkbenchBuilt = true;
    const emptyWorkbenchText = doc.createElement('span');
    emptyWorkbenchText.textContent = 'No workbench pages are enabled.';
    const emptyWorkbenchLink = doc.createElement('imp-button') as ImpButton;
    emptyWorkbenchLink.size = 'sm';
    emptyWorkbenchLink.variant = 'ghost';
    emptyWorkbenchLink.dataset['action'] = 'open-plugins-section';
    emptyWorkbenchLink.textContent = 'Manage plugins';
    emptyWorkbenchLink.addEventListener('imp-action', () => {
      opts.setQuery('');
      opts.setModifiedOnly(false);
      opts.setSection?.('plugins');
    }, { signal: opts.signal });
    const emptyWorkbenchActions = doc.createElement('div');
    emptyWorkbenchActions.className = 'imp-wb-settings-banner-actions';
    emptyWorkbenchActions.append(emptyWorkbenchLink);
    if (opts.onboarding?.onTryDemo) {
      const demoBtn = doc.createElement('imp-button') as ImpButton;
      demoBtn.size = 'sm';
      demoBtn.variant = 'secondary';
      demoBtn.dataset['action'] = 'try-demo';
      demoBtn.textContent = 'Try Demo';
      demoBtn.addEventListener('imp-action', () => { opts.onboarding?.onTryDemo?.(); }, { signal: opts.signal });
      emptyWorkbenchActions.append(demoBtn);
    }
    if (opts.cloud && opts.cloud.onOpenLauncher) {
      const cloudBtn = doc.createElement('imp-button') as ImpButton;
      cloudBtn.size = 'sm';
      cloudBtn.variant = 'primary';
      cloudBtn.dataset['action'] = 'open-cloud-launcher';
      cloudBtn.textContent = 'Set up on Cloud (Free Tier)';
      cloudBtn.addEventListener('imp-action', () => {
        if (opts.cloud) opts.cloud.onOpenLauncher?.(1);
      }, { signal: opts.signal });
      emptyWorkbenchActions.append(cloudBtn);
    }
    emptyWorkbenchNotice.append(emptyWorkbenchText, emptyWorkbenchActions);
  };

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

  const userOpen = createDisclosureState();
  const filterClosed = createDisclosureState('');
  const currentFilterKey = (): string => {
    const q = opts.query.peek().trim();
    const m = opts.modifiedOnly.peek();
    const s = opts.section.peek().trim().toLowerCase();
    return q || m || s ? `${q}\0${m ? 1 : 0}\0${s}` : '';
  };
  const syncFilterScope = (): boolean => {
    const fk = currentFilterKey();
    filterClosed.reset(fk);
    return fk.length > 0;
  };
  const isDiscOpen = (key: string): boolean =>
    syncFilterScope() ? !filterClosed.isOpen(key) : userOpen.isOpen(key);
  const setDiscOpen = (key: string, next: boolean): void => {
    if (syncFilterScope()) filterClosed.set(key, !next);
    else userOpen.set(key, next);
  };

  const devicesSection = doc.createElement('section');
  devicesSection.id = PAIRED_DEVICES_SECTION_ID;
  devicesSection.className = 'imp-wb-settings-cat imp-wb-devices';
  devicesSection.dataset['part'] = 'paired-devices';
  devicesSection.dataset['sectionId'] = PAIRED_DEVICES_SECTION_ID;
  devicesSection.hidden = true;
  const devicesDisc = createSettingsDisclosure(doc, {
    host: devicesSection,
    key: DISC_KEY_DEVICES,
    level: 1,
    title: 'Device Pairing & Remote Access',
    onBeforeCollapse: anchorStickyCollapse,
    onToggle: (next) => {
      setDiscOpen(DISC_KEY_DEVICES, next);
      renderDevices(false);
      measureSticky();
    },
    signal: opts.signal,
  });

  const devicesSec = doc.createElement('div');
  devicesSec.className = 'imp-wb-settings-sec';
  devicesSec.dataset['impStickySection'] = '1';

  const devicesHead = doc.createElement('div');
  devicesHead.className = 'imp-wb-settings-sec-head imp-wb-devices-head imp-section-sticky-head';
  devicesHead.dataset['impStickyHead'] = '1';
  devicesHead.dataset['impStickyLabel'] = 'Device Pairing & Remote Access';
  const devicesHeadText = doc.createElement('div');
  devicesHeadText.className = 'imp-wb-devices-head-text';
  const devicesTitle = doc.createElement('h3');
  devicesTitle.className = 'imp-wb-settings-sec-title';
  devicesTitle.textContent = 'Device Pairing & Remote Access';
  const devicesDesc = doc.createElement('p');
  devicesDesc.className = 'imp-wb-settings-sec-desc';
  devicesDesc.textContent = 'Enter pairing mode for a one-time QR code, and manage Tailscale HTTPS and paired devices.';
  devicesHeadText.append(devicesTitle);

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
  pairDeviceBtn.append(doc.createTextNode('Pair a device'));
  devicesActions.append(refreshDevicesBtn, pairDeviceBtn);
  devicesHead.append(devicesHeadText, devicesActions);

  const remoteAccessBox = doc.createElement('div');
  remoteAccessBox.className = 'imp-wb-ra';
  remoteAccessBox.dataset['part'] = 'remote-access';
  remoteAccessBox.hidden = true;

  const remoteAccessRow = doc.createElement('div');
  remoteAccessRow.className = 'imp-wb-ra-row';
  remoteAccessRow.dataset['part'] = 'remote-access-row';

  const remoteAccessMain = doc.createElement('div');
  remoteAccessMain.className = 'imp-wb-ra-main';
  const remoteAccessBadge = doc.createElement('imp-badge') as ImpBadge;
  remoteAccessBadge.size = 'sm';
  remoteAccessBadge.dot = true;
  remoteAccessBadge.dataset['part'] = 'remote-access-badge';
  const remoteAccessUrlWrap = doc.createElement('span');
  remoteAccessUrlWrap.className = 'imp-wb-ra-url-wrap';
  remoteAccessUrlWrap.dataset['part'] = 'remote-access-url-wrap';
  remoteAccessUrlWrap.hidden = true;
  const remoteAccessUrlEl = doc.createElement('code');
  remoteAccessUrlEl.className = 'imp-wb-ra-url';
  remoteAccessUrlEl.dataset['part'] = 'remote-access-url';
  const copyRemoteUrlBtn = doc.createElement('imp-button') as ImpButton;
  copyRemoteUrlBtn.size = 'sm';
  copyRemoteUrlBtn.variant = 'ghost';
  copyRemoteUrlBtn.dataset['action'] = 'copy-remote-url';
  copyRemoteUrlBtn.append(doc.createTextNode('Copy URL'));
  remoteAccessUrlWrap.append(remoteAccessUrlEl, copyRemoteUrlBtn);
  const remoteAccessDetail = doc.createElement('span');
  remoteAccessDetail.className = 'imp-wb-ra-detail';
  remoteAccessDetail.dataset['part'] = 'remote-access-detail';
  remoteAccessMain.append(remoteAccessBadge, remoteAccessUrlWrap, remoteAccessDetail);

  const remoteAccessCliWrap = doc.createElement('div');
  remoteAccessCliWrap.className = 'imp-wb-ra-cli';
  remoteAccessCliWrap.dataset['part'] = 'remote-access-cli-wrap';
  const remoteAccessCliEl = doc.createElement('code');
  remoteAccessCliEl.className = 'imp-wb-ra-cli-cmd';
  remoteAccessCliEl.dataset['part'] = 'remote-access-cli';
  const copyRemoteCliBtn = doc.createElement('imp-button') as ImpButton;
  copyRemoteCliBtn.size = 'sm';
  copyRemoteCliBtn.variant = 'ghost';
  copyRemoteCliBtn.dataset['action'] = 'copy-remote-cli';
  copyRemoteCliBtn.append(doc.createTextNode('Copy CLI'));
  remoteAccessCliWrap.append(remoteAccessCliEl, copyRemoteCliBtn);
  remoteAccessRow.append(remoteAccessMain, remoteAccessCliWrap);

  const remoteAccessCallout = doc.createElement('imp-callout') as ImpCallout;
  remoteAccessCallout.tone = 'warning';
  remoteAccessCallout.dataset['part'] = 'remote-access-callout';
  remoteAccessCallout.hidden = true;
  const remoteAccessCalloutText = doc.createElement('span');
  remoteAccessCallout.append(remoteAccessCalloutText);

  remoteAccessBox.append(remoteAccessRow, remoteAccessCallout);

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
  devicesEmptyPairBtn.append(doc.createTextNode('Pair a device'));
  const copyServerUrlBtn = doc.createElement('imp-button') as ImpButton;
  copyServerUrlBtn.size = 'sm';
  copyServerUrlBtn.variant = 'secondary';
  copyServerUrlBtn.dataset['action'] = 'copy-server-url';
  copyServerUrlBtn.hidden = true;
  copyServerUrlBtn.append(doc.createTextNode('Copy URL'));
  const showServerQrBtn = doc.createElement('imp-button') as ImpButton;
  showServerQrBtn.size = 'sm';
  showServerQrBtn.variant = 'primary';
  showServerQrBtn.dataset['action'] = 'show-server-qr';
  showServerQrBtn.hidden = true;
  showServerQrBtn.append(doc.createTextNode('Show QR'));
  devicesStateActions.append(devicesRetryBtn, devicesEmptyPairBtn, copyServerUrlBtn, showServerQrBtn);
  devicesStateCard.append(devicesStateActions);

  const devicesList = doc.createElement('div');
  devicesList.className = 'imp-wb-devices-list';
  devicesList.dataset['part'] = 'devices-list';
  devicesList.hidden = true;

  devicesSec.append(devicesHead, devicesDesc, remoteAccessBox, devicesNotice, devicesLoading, devicesStateCard, devicesList);
  let devicesDomAttached = false;
  const ensureDevicesDom = (): void => {
    if (devicesDomAttached) return;
    devicesDomAttached = true;
    devicesDisc.panel.append(devicesSec);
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
    for (let i = 0; i < SETTINGS_CATEGORIES.length; i++) {
      const sk = doc.createElement('imp-skeleton');
      sk.setAttribute('variant', 'rect');
      loadingEl.append(sk);
    }
  };

  const content = doc.createElement('div');
  content.className = 'imp-wb-settings-cat';
  content.dataset['part'] = 'sections';
  let loadingSince: number | null = null;
  let loadingRevealTimer: ReturnType<typeof setTimeout> | null = null;
  let loadingRevealed = false;
  let remoteResetGen = 0;
  const clearLoadingReveal = (): void => {
    if (loadingRevealTimer !== null) {
      clearTimeout(loadingRevealTimer);
      loadingRevealTimer = null;
    }
    loadingRevealed = false;
    delete loadingEl.dataset['pending'];
  };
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

  let navigationSection: HTMLElement | null = null;
  let renderNavigation: () => void = () => {};
  let stopNavigation: (() => void) | null = null;
  if (opts.navigation) {
    const navOpts = opts.navigation;
    const navWrap = doc.createElement('section');
    navWrap.className = 'imp-wb-settings-cat';
    navWrap.dataset['part'] = 'navigation-settings';
    navWrap.dataset['sectionId'] = NAVIGATION_SECTION_ID;
    const navDisc = createSettingsDisclosure(doc, {
      host: navWrap,
      key: DISC_KEY_NAVIGATION,
      level: 1,
      title: 'Navigation',
      onBeforeCollapse: anchorStickyCollapse,
      onToggle: (next) => {
        setDiscOpen(DISC_KEY_NAVIGATION, next);
        renderNavigation();
        measureSticky();
      },
      signal: opts.signal,
    });
    observeStickyHead(navDisc.head);

    const navSec = doc.createElement('div');
    navSec.className = 'imp-wb-settings-sec';
    navSec.dataset['impStickySection'] = '1';
    const navHead = doc.createElement('div');
    navHead.className = 'imp-wb-settings-sec-head imp-wb-devices-head imp-section-sticky-head';
    navHead.dataset['impStickyHead'] = '1';
    const navHeadText = doc.createElement('div');
    navHeadText.className = 'imp-wb-devices-head-text';
    const navTitle = doc.createElement('h3');
    navTitle.className = 'imp-wb-settings-sec-title';
    navTitle.textContent = 'Pinned views';
    navHead.dataset['impStickyLabel'] = navTitle.textContent;
    const navDesc = doc.createElement('p');
    navDesc.className = 'imp-wb-settings-sec-desc';
    navDesc.textContent = 'Choose which views stay pinned in your navigation bar. Saved to your user config (ui.nav_rail); unpinned views stay reachable from Customize, the Omnibox, and direct links.';
    navHeadText.append(navTitle, navDesc);

    const navActions = doc.createElement('div');
    navActions.className = 'imp-wb-device-actions';
    const saveNavBtn = doc.createElement('imp-button') as ImpButton;
    saveNavBtn.size = 'sm';
    saveNavBtn.variant = 'secondary';
    saveNavBtn.dataset['action'] = 'save-nav-config';
    saveNavBtn.textContent = 'Save current bar';
    saveNavBtn.hidden = true;
    const customizeNavBtn = doc.createElement('imp-button') as ImpButton;
    customizeNavBtn.size = 'sm';
    customizeNavBtn.variant = 'outline';
    customizeNavBtn.dataset['action'] = 'open-nav-customize';
    customizeNavBtn.textContent = 'Customize order';
    const resetNavBtn = doc.createElement('imp-button') as ImpButton;
    resetNavBtn.size = 'sm';
    resetNavBtn.variant = 'ghost';
    resetNavBtn.dataset['action'] = 'reset-nav-config';
    resetNavBtn.textContent = 'Reset to default';
    navActions.append(saveNavBtn, customizeNavBtn, resetNavBtn);
    navHead.append(navHeadText, navActions);

    const navList = doc.createElement('div');
    navList.dataset['part'] = 'navigation-views-list';
    const navNotice = doc.createElement('imp-callout') as ImpCallout;
    navNotice.tone = 'warning';
    navNotice.dataset['part'] = 'navigation-notice';
    navNotice.hidden = true;
    const navNoticeText = doc.createElement('span');
    navNotice.append(navNoticeText);
    navSec.append(navHead, navList, navNotice);
    navigationSection = navWrap;

    let navDomAttached = false;
    let navBusy = false;
    let navError = '';
    const navRows = new Map<string, {
      readonly row: HTMLDivElement;
      readonly label: HTMLSpanElement;
      readonly badge: ImpBadge;
      readonly sw: ImpSwitch;
    }>();

    const saveNavLayout = async (next: WorkbenchNavLayout | null, label: string): Promise<void> => {
      if (navBusy || opts.signal.aborted) return;
      const saved = readSavedNavRailLayout(opts.snapshot.peek());
      navBusy = true;
      navError = '';
      renderNavigation();
      try {
        const ok = await commitOps(
          [toNavRailPatchOp(next)],
          { path: NAV_RAIL_SETTING_PATH, restoreOps: [toNavRailPatchOp(saved)], label },
          NAV_RAIL_SETTING_PATH,
        );
        if (!ok && !opts.signal.aborted) {
          navError = 'Could not save navigation preferences to your user config.';
        }
      } finally {
        navBusy = false;
        if (!opts.signal.aborted) renderNavigation();
      }
    };

    saveNavBtn.addEventListener('imp-action', () => {
      void saveNavLayout(navOpts.nav.layout.peek(), 'Saved navigation layout to user config');
    }, { signal: opts.signal });
    customizeNavBtn.addEventListener('imp-action', () => {
      void navOpts.nav.openCustomize(customizeNavBtn);
    }, { signal: opts.signal });
    resetNavBtn.addEventListener('imp-action', () => {
      const saved = readSavedNavRailLayout(opts.snapshot.peek());
      if (saved !== null) {
        void saveNavLayout(null, 'Reset navigation layout to default');
      } else {
        navOpts.nav.reset();
        renderNavigation();
      }
    }, { signal: opts.signal });

    renderNavigation = (): void => {
      if (opts.signal.aborted) return;
      const snap = opts.snapshot.peek();
      const saved = readSavedNavRailLayout(snap);
      const local = navOpts.nav.layout.peek();
      const pages = navOpts.pages.peek();
      const resolved = resolveWorkbenchNav(pages, local);
      const isModified = saved !== null || resolved.customized;
      navWrap.hidden = !matchesNavigationFilter(
        opts.query.peek(),
        opts.modifiedOnly.peek(),
        opts.section.peek(),
        isModified,
      );
      const open = !navWrap.hidden && isDiscOpen(DISC_KEY_NAVIGATION);
      navDisc.setOpen(open);
      navDisc.setCues({
        count: resolved.pinned.length,
        ...(isModified ? { modified: 1 } : {}),
      });
      if (!open && !navDomAttached) return;
      if (!navDomAttached) {
        navDomAttached = true;
        navDisc.panel.append(navSec);
      }
      const off = isOfflineNow();
      const canSave = !off && !navBusy && snap !== null;
      const unsavedLocal = snap !== null && !sameWorkbenchNavLayout(local, saved);
      saveNavBtn.hidden = !unsavedLocal;
      saveNavBtn.disabled = !canSave;
      saveNavBtn.title = off ? UNAVAILABLE_OFFLINE : '';
      resetNavBtn.disabled = navBusy || (saved !== null && !canSave) || (local === null && saved === null);
      resetNavBtn.title = off && saved !== null ? UNAVAILABLE_OFFLINE : '';

      const pinnedSet = new Set(resolved.pinned.map((p) => p.id));
      const ordered = [...resolved.pinned, ...resolved.unpinned];
      const keep = new Set<string>();
      const desired: HTMLElement[] = [];
      for (const pg of ordered) {
        keep.add(pg.id);
        let entry = navRows.get(pg.id);
        if (!entry) {
          const row = doc.createElement('div');
          row.className = 'imp-wb-notif-row';
          row.dataset['part'] = 'navigation-view-row';
          row.dataset['pageId'] = pg.id;
          const main = doc.createElement('div');
          main.className = 'imp-wb-device-main';
          const primary = doc.createElement('div');
          primary.className = 'imp-wb-device-primary';
          const label = doc.createElement('span');
          label.className = 'imp-wb-device-label';
          const badge = doc.createElement('imp-badge') as ImpBadge;
          badge.size = 'sm';
          badge.variant = 'soft';
          badge.tone = 'neutral';
          badge.textContent = 'Default';
          primary.append(label, badge);
          main.append(primary);
          const ctls = doc.createElement('div');
          ctls.className = 'imp-wb-device-actions';
          const sw = doc.createElement('imp-switch') as ImpSwitch;
          sw.dataset['part'] = 'navigation-view-toggle';
          sw.dataset['pageId'] = pg.id;
          const pid = pg.id;
          sw.addEventListener('imp-change', () => {
            if (navBusy || opts.signal.aborted) return;
            const curPages = navOpts.pages.peek();
            const curLayout = navOpts.nav.layout.peek();
            const nextPinned = sw.checked;
            const mut = setWorkbenchNavPinned(curPages, curLayout, pid, nextPinned);
            if (!mut.changed) {
              if (mut.reason === 'last_pinned') navError = 'Keep at least one view pinned.';
              renderNavigation();
              return;
            }
            const title = curPages.find((p) => p.id === pid)?.title ?? pid;
            void saveNavLayout(
              mut.layout,
              nextPinned ? `Pinned ${title} in user config` : `Unpinned ${title} in user config`,
            );
          }, { signal: opts.signal });
          ctls.append(sw);
          row.append(main, ctls);
          entry = { row, label, badge, sw };
          navRows.set(pg.id, entry);
        }
        const isPinned = pinnedSet.has(pg.id);
        const lockedLast = isPinned && !resolved.canUnpin;
        entry.label.textContent = pg.title;
        entry.badge.hidden = pg.nav === 'none';
        entry.sw.setAttribute('aria-label', `Pin ${pg.title} to navigation`);
        entry.sw.checked = isPinned;
        entry.sw.disabled = !canSave || lockedLast;
        entry.sw.title = off ? UNAVAILABLE_OFFLINE : (lockedLast ? 'Keep at least one view pinned' : '');
        desired.push(entry.row);
      }
      for (const id of [...navRows.keys()]) {
        if (!keep.has(id)) navRows.delete(id);
      }
      if (
        navList.children.length !== desired.length
        || desired.some((el, i) => navList.children[i] !== el)
      ) {
        navList.replaceChildren(...desired);
      }
      navNotice.hidden = !navError;
      if (navError) navNoticeText.textContent = navError;
    };

    stopNavigation = effect(() => {
      void navOpts.pages.value;
      void navOpts.nav.layout.value;
      untrack(() => { renderNavigation(); });
    });
  }

  let notificationsSection: HTMLElement | null = null;
  let renderNotifications: () => void = () => {};
  let refreshNotifications: () => Promise<void> = async () => {};
  let resetNotifications: () => void = () => {};
  let notificationsDomAttached = false;
  let workingToastsRef: ReturnType<typeof createWorkingToasts> | null = null;
  if (opts.notifications) {
    const notifOpts = opts.notifications;
    const nSecWrap = doc.createElement('section');
    nSecWrap.className = 'imp-wb-settings-cat';
    nSecWrap.dataset['part'] = 'notifications-bg';
    nSecWrap.dataset['sectionId'] = NOTIFICATIONS_SECTION_ID;
    const notifDisc = createSettingsDisclosure(doc, {
      host: nSecWrap,
      key: DISC_KEY_NOTIFICATIONS,
      level: 1,
      title: 'Notifications & Background Updates',
      onBeforeCollapse: anchorStickyCollapse,
      onToggle: (next) => {
        setDiscOpen(DISC_KEY_NOTIFICATIONS, next);
        renderNotifications();
        measureSticky();
      },
      signal: opts.signal,
    });
    observeStickyHead(notifDisc.head);
    const nSec = doc.createElement('div');
    nSec.className = 'imp-wb-settings-sec';
    const nRow = doc.createElement('div');
    nRow.className = 'imp-wb-notif-row';
    nRow.dataset['part'] = 'notif-control-row';
    const nMain = doc.createElement('div');
    nMain.className = 'imp-wb-device-main';
    const nTitleLine = doc.createElement('div');
    nTitleLine.className = 'imp-wb-device-primary';
    const nLabel = doc.createElement('span');
    nLabel.className = 'imp-wb-device-label';
    nLabel.textContent = 'Push & background sync';
    nTitleLine.append(nLabel);
    const nBadges = doc.createElement('div');
    nBadges.className = 'imp-wb-device-primary';
    const runtimeBadge = doc.createElement('imp-badge') as ImpBadge;
    runtimeBadge.size = 'sm';
    runtimeBadge.variant = 'soft';
    runtimeBadge.tone = 'info';
    runtimeBadge.dataset['part'] = 'notif-runtime-badge';
    runtimeBadge.textContent = 'Browser';
    const statusBadge = doc.createElement('imp-badge') as ImpBadge;
    statusBadge.size = 'sm';
    statusBadge.variant = 'soft';
    statusBadge.tone = 'neutral';
    statusBadge.dataset['part'] = 'notif-status-badge';
    statusBadge.textContent = 'Checking\u2026';
    nBadges.append(runtimeBadge, statusBadge);
    nMain.append(nTitleLine, nBadges);

    const nCtls = doc.createElement('div');
    nCtls.className = 'imp-wb-device-actions';
    const pushSwitch = doc.createElement('imp-switch') as ImpSwitch;
    pushSwitch.dataset['part'] = 'notif-toggle';
    pushSwitch.dataset['action'] = 'toggle-push';
    pushSwitch.setAttribute('aria-label', 'Enable notifications and background updates');
    pushSwitch.disabled = true;
    nCtls.append(pushSwitch);
    nRow.append(nMain, nCtls);

    const modeRow = doc.createElement('div');
    modeRow.className = 'imp-wb-notif-row';
    modeRow.dataset['part'] = 'notif-mode-row';
    modeRow.hidden = true;
    const modeLabel = doc.createElement('span');
    modeLabel.className = 'imp-wb-device-label';
    modeLabel.textContent = 'Payload mode';
    const modeCtls = doc.createElement('div');
    modeCtls.className = 'imp-wb-device-actions';
    const modeSelect = doc.createElement('imp-select') as ImpSelect;
    modeSelect.size = 'sm';
    modeSelect.dataset['part'] = 'notif-mode-select';
    modeSelect.setAttribute('aria-label', 'Push payload mode');
    modeSelect.options = [
      { value: 'e2ee', label: 'Encrypted (E2EE)' },
      { value: 'wake', label: 'Wake only' },
    ];
    modeSelect.value = 'e2ee';
    modeSelect.hidden = true;
    modeCtls.append(modeSelect);
    modeRow.append(modeLabel, modeCtls);

    const nNotice = doc.createElement('imp-callout') as ImpCallout;
    nNotice.tone = 'info';
    nNotice.dataset['part'] = 'notif-notice';
    nNotice.hidden = true;
    const nNoticeText = doc.createElement('span');
    nNotice.append(nNoticeText);
    nSec.append(nRow, modeRow, nNotice);
    notificationsSection = nSecWrap;

    let notifSnap: BackgroundCapabilitySnapshot | null = null;
    let notifDirty = true;
    let notifBusy = false;
    let notifLoadGen = 0;
    let notifError = '';
    let optimisticEnabled: boolean | null = null;
    let optimisticMode: PushMode | null = null;

    const statusBadgeMeta = (s: BackgroundCapabilitySnapshot, effOn: boolean): { text: string; tone: ImpBadge['tone'] } => {
      if (effOn) return { text: 'Enabled', tone: 'ok' };
      if (!s.serverEnabled) return { text: 'Server off', tone: 'neutral' };
      if (s.needsHomeScreenInstall) return { text: 'Install PWA', tone: 'warn' };
      if (s.status === 'denied') return { text: 'Blocked', tone: 'danger' };
      if (s.status === 'unsupported') return { text: 'Unavailable', tone: 'neutral' };
      return { text: 'Off', tone: 'neutral' };
    };

    resetNotifications = (): void => {
      notifLoadGen++;
      notifSnap = null;
      notifError = '';
      optimisticEnabled = null;
      optimisticMode = null;
      if (!isDiscOpen(DISC_KEY_NOTIFICATIONS)) notifDirty = true;
    };

    refreshNotifications = async (): Promise<void> => {
      const g = ++notifLoadGen;
      try {
        const next = await notifOpts.loadSnapshot();
        if (opts.signal.aborted || g !== notifLoadGen) return;
        notifSnap = next;
        renderNotifications();
      } catch {
        if (!opts.signal.aborted && g === notifLoadGen) {
          notifError = 'Could not check notification capabilities.';
          renderNotifications();
        }
      }
    };

    renderNotifications = (): void => {
      if (opts.signal.aborted) return;
      const off = isOfflineNow();
      nSecWrap.hidden = !matchesNotificationsFilter(
        opts.query.peek(),
        opts.modifiedOnly.peek(),
        opts.section.peek(),
      );
      const open = !nSecWrap.hidden && isDiscOpen(DISC_KEY_NOTIFICATIONS);
      notifDisc.setOpen(open);
      if (notifSnap) {
        const effOn = optimisticEnabled ?? notifSnap.enabled;
        notifDisc.setCues({
          status: effOn ? 'On' : notifSnap.status === 'denied' ? 'Blocked' : 'Off',
          statusTone: effOn ? 'on' : notifSnap.status === 'denied' ? 'warn' : 'off',
        });
      }
      if (!open && !notificationsDomAttached) return;
      if (!notificationsDomAttached) {
        notificationsDomAttached = true;
        notifDisc.panel.append(nSec);
      }
      if (open && notifDirty) {
        notifDirty = false;
        void refreshNotifications();
      }
      const s = notifSnap;
      if (!s) {
        pushSwitch.disabled = true;
        modeRow.hidden = true;
        modeSelect.hidden = true;
        nNotice.hidden = !notifError;
        if (notifError) { nNotice.tone = 'warning'; nNoticeText.textContent = notifError; }
        return;
      }
      const effOn = optimisticEnabled ?? s.enabled;
      const effMode = optimisticMode ?? s.mode;
      runtimeBadge.textContent = s.runtimeLabel;
      const sm = statusBadgeMeta(s, effOn);
      statusBadge.textContent = sm.text;
      statusBadge.tone = sm.tone;
      pushSwitch.checked = effOn;
      pushSwitch.disabled = off || notifBusy || !s.canToggle;
      pushSwitch.title = off ? UNAVAILABLE_OFFLINE : (s.reason ?? '');
      const showMode = s.tier === 'native' && s.supportedModes.length > 1;
      modeRow.hidden = !showMode;
      modeSelect.hidden = !showMode;
      if (showMode) {
        modeSelect.value = effMode;
        modeSelect.disabled = off || notifBusy || !s.canToggle;
      }
      const noticeMsg = notifError || s.reason || '';
      nNotice.hidden = !noticeMsg;
      if (noticeMsg) {
        nNotice.tone = notifError || s.status === 'denied' ? 'warning' : 'info';
        nNoticeText.textContent = noticeMsg;
      }
    };

    pushSwitch.addEventListener('imp-change', () => {
      if (notifBusy || opts.signal.aborted || !notifSnap) return;
      const hadFocus = pushSwitch.contains(doc.activeElement);
      const prev = notifSnap.enabled;
      const next = pushSwitch.checked;
      const chosenMode = optimisticMode ?? notifSnap.mode;
      notifBusy = true;
      notifError = '';
      optimisticEnabled = next;
      renderNotifications();
      const wt = workingToastsRef?.open(next ? 'Enabling notifications\u2026' : 'Disabling notifications\u2026');
      void (async () => {
        try {
          if (next) {
            const ok = await notifOpts.enable(chosenMode);
            if (!ok) throw new Error('Notifications were not enabled.');
          } else {
            await notifOpts.disable();
          }
          const nextSnap = await notifOpts.loadSnapshot();
          if (opts.signal.aborted) return;
          notifSnap = nextSnap;
          optimisticEnabled = null;
          if (wt) workingToastsRef?.settle(wt, { title: next ? 'Notifications enabled' : 'Notifications disabled', tone: 'ok', durationMs: 2600 });
        } catch (err) {
          if (opts.signal.aborted) return;
          optimisticEnabled = null;
          pushSwitch.checked = prev;
          notifError = err instanceof Error && err.message ? err.message : 'Notification update failed.';
          notifSnap = await notifOpts.loadSnapshot().catch(() => notifSnap);
          if (wt) workingToastsRef?.settle(wt, { title: 'Notification update failed', description: notifError, tone: 'danger', durationMs: 4500 });
        } finally {
          notifBusy = false;
          if (!opts.signal.aborted) {
            renderNotifications();
            if (hadFocus && !pushSwitch.disabled && (!doc.activeElement || doc.activeElement === doc.body)) {
              pushSwitch.focus({ preventScroll: true });
            }
          }
        }
      })();
    }, { signal: opts.signal });

    modeSelect.addEventListener('imp-change', () => {
      if (notifBusy || opts.signal.aborted || !notifSnap) return;
      const hadFocus = modeSelect.contains(doc.activeElement);
      const prevMode = notifSnap.mode;
      const nextMode: PushMode = modeSelect.value === 'wake' ? 'wake' : 'e2ee';
      if (nextMode === prevMode) return;
      notifBusy = true;
      notifError = '';
      optimisticMode = nextMode;
      renderNotifications();
      const wt = workingToastsRef?.open('Updating push mode\u2026');
      void (async () => {
        try {
          const ok = await notifOpts.setMode(nextMode);
          if (!ok) throw new Error('Could not update push mode.');
          const nextSnap = await notifOpts.loadSnapshot();
          if (opts.signal.aborted) return;
          notifSnap = nextSnap;
          optimisticMode = null;
          if (wt) workingToastsRef?.settle(wt, { title: `Push mode: ${nextMode === 'e2ee' ? 'Encrypted' : 'Wake only'}`, tone: 'ok', durationMs: 2600 });
        } catch (err) {
          if (opts.signal.aborted) return;
          optimisticMode = null;
          modeSelect.value = prevMode;
          notifError = err instanceof Error && err.message ? err.message : 'Could not update push mode.';
          if (wt) workingToastsRef?.settle(wt, { title: 'Push mode update failed', description: notifError, tone: 'danger', durationMs: 4500 });
        } finally {
          notifBusy = false;
          if (!opts.signal.aborted) {
            renderNotifications();
            if (hadFocus && !modeSelect.disabled && (!doc.activeElement || doc.activeElement === doc.body)) {
              modeSelect.querySelector<HTMLElement>('[data-part="trigger"]')?.focus({ preventScroll: true });
            }
          }
        }
      })();
    }, { signal: opts.signal });
  }

  let offlineShellSection: HTMLElement | null = null;
  let renderOfflineShell: () => void = () => {};
  let refreshOfflineStorage: () => Promise<void> = async () => {};
  let resetOfflineStorage: () => void = () => {};
  let offlineDomAttached = false;
  let stopOfflineShell: (() => void) | null = null;
  let stopOfflineStorage: (() => void) | null = null;
  if (opts.offlineShell || opts.offlineStorage) {
    const shellOpts = opts.offlineShell;
    const storageOpts = opts.offlineStorage;
    const secWrap = doc.createElement('section');
    secWrap.className = 'imp-wb-settings-cat';
    secWrap.dataset['part'] = 'offline-shell';
    secWrap.dataset['sectionId'] = OFFLINE_SHELL_SECTION_ID;
    const offlineDisc = createSettingsDisclosure(doc, {
      host: secWrap,
      key: DISC_KEY_OFFLINE,
      level: 1,
      title: 'Offline & Storage',
      onBeforeCollapse: anchorStickyCollapse,
      onToggle: (next) => {
        setDiscOpen(DISC_KEY_OFFLINE, next);
        renderOfflineShell();
        measureSticky();
      },
      signal: opts.signal,
    });
    observeStickyHead(offlineDisc.head);
    const sec = doc.createElement('div');
    sec.className = 'imp-wb-settings-sec';
    sec.dataset['impStickySection'] = '1';
    const secHead = doc.createElement('div');
    secHead.className = 'imp-wb-settings-sec-head imp-wb-devices-head imp-section-sticky-head';
    secHead.dataset['impStickyHead'] = '1';
    const headText = doc.createElement('div');
    headText.className = 'imp-wb-devices-head-text';
    const title = doc.createElement('h3');
    title.className = 'imp-wb-settings-sec-title';
    title.textContent = storageOpts ? 'Offline cache & app shell' : 'Offline app shell';
    secHead.dataset['impStickyLabel'] = title.textContent;
    const desc = doc.createElement('p');
    desc.className = 'imp-wb-settings-sec-desc';
    desc.dataset['part'] = 'offline-shell-status';
    headText.append(title);
    const clearShellFn = shellOpts?.clearShellCache ?? storageOpts?.clearAppShell;
    const clearBtn = clearShellFn ? (doc.createElement('imp-button') as ImpButton) : null;
    if (clearBtn) {
      clearBtn.size = 'sm';
      clearBtn.variant = 'secondary';
      clearBtn.dataset['action'] = 'clear-shell-cache';
      clearBtn.append(doc.createTextNode('Clear app shell & reload'));
    }
    secHead.append(headText);
    const notice = doc.createElement('imp-callout') as ImpCallout;
    notice.tone = 'warning';
    notice.dataset['part'] = 'offline-shell-notice';
    notice.hidden = true;
    const noticeText = doc.createElement('span');
    notice.append(noticeText);
    sec.append(secHead, desc, notice);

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
    const statCells = new Map<string, { readonly cell: HTMLElement; readonly dd: HTMLElement }>();

    if (storageOpts) {
      const meta = doc.createElement('div');
      meta.className = 'imp-wb-storage-meta';
      meta.dataset['part'] = 'offline-storage-meta';
      quotaEl = doc.createElement('span');
      quotaEl.dataset['part'] = 'offline-storage-quota';
      quotaEl.textContent = `Storage: ${MISSING_VALUE}`;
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
        cell.dataset['empty'] = 'true';
        const dt = doc.createElement('dt');
        dt.textContent = label;
        const dd = doc.createElement('dd');
        dd.dataset['stat'] = key;
        dd.textContent = '0 \u00b7 0 B';
        cell.append(dt, dd);
        grid.append(cell);
        statCells.set(key, { cell, dd });
      }

      const sActions = doc.createElement('div');
      sActions.className = 'imp-wb-storage-actions';
      clearCacheBtn = doc.createElement('imp-button') as ImpButton;
      clearCacheBtn.size = 'sm';
      clearCacheBtn.variant = 'secondary';
      clearCacheBtn.dataset['action'] = 'clear-offline-cache';
      clearCacheBtn.append(doc.createTextNode('Clear offline cache'));
      sActions.append(clearCacheBtn);
      if (clearBtn) sActions.append(clearBtn);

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
    } else if (clearBtn) {
      const sActions = doc.createElement('div');
      sActions.className = 'imp-wb-storage-actions';
      sActions.append(clearBtn);
      sec.append(sActions);
    }

    offlineShellSection = secWrap;

    let clearing = false;
    let clearError = '';
    let offlineStorageDirty = true;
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
      const open = !secWrap.hidden && isDiscOpen(DISC_KEY_OFFLINE);
      offlineDisc.setOpen(open);
      if (!open && !offlineDomAttached) return;
      if (!offlineDomAttached) {
        offlineDomAttached = true;
        offlineDisc.panel.append(sec);
      }
      if (open && storageOpts && offlineStorageDirty) {
        offlineStorageDirty = false;
        void refreshOfflineStorage();
      }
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
            const entry = statCells.get(k);
            const t = fmtStat(v);
            if (entry) {
              if (entry.dd.textContent !== t) entry.dd.textContent = t;
              entry.cell.dataset['empty'] = v.count === 0 && v.bytes === 0 ? 'true' : 'false';
            }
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
      resetOfflineStorage = (): void => {
        storageLoadGen++;
        storageSnap = null;
        if (!isDiscOpen(DISC_KEY_OFFLINE)) offlineStorageDirty = true;
        if (quotaEl) quotaEl.textContent = `Storage: ${MISSING_VALUE}`;
        if (syncedEl) syncedEl.textContent = 'Last synced: Never';
        for (const entry of statCells.values()) {
          entry.dd.textContent = MISSING_VALUE;
          entry.cell.dataset['empty'] = 'true';
        }
      };
      refreshOfflineStorage = async (): Promise<void> => {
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
        if (!offlineStorageBooted) {
          offlineStorageBooted = true;
          return;
        }
        untrack(() => {
          offlineStorageDirty = true;
          renderOfflineShell();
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

  const boundClient = opts.api.getHello ? deviceApiClients.get(opts.api.getHello) : undefined;
  const setupClient = opts.pluginSetup === undefined ? boundClient : undefined;
  const versionsCfg = opts.versions === false ? null : (opts.versions ?? (boundClient ? {} : null));
  const hasVersions = Boolean(versionsCfg && (versionsCfg.getVersion || boundClient));
  const versionsSection = doc.createElement('section');
  versionsSection.className = 'imp-wb-settings-cat imp-wb-ver';
  versionsSection.hidden = !hasVersions;
  versionsSection.dataset['part'] = 'versions-updates';
  versionsSection.dataset['sectionId'] = 'versions';
  const versionsDisc = hasVersions
    ? createSettingsDisclosure(doc, {
        host: versionsSection,
        key: DISC_KEY_VERSIONS,
        level: 1,
        title: 'Versions & Updates',
        onBeforeCollapse: anchorStickyCollapse,
        onToggle: (next) => {
          setDiscOpen(DISC_KEY_VERSIONS, next);
          syncVersions();
          measureSticky();
        },
        signal: opts.signal,
      })
    : null;
  let versionsCtrl: MountedVersionsSection | null = null;
  let versionsLoading: Promise<MountedVersionsSection | null> | null = null;

  const hasSpaces = Boolean(opts.spaces);
  const spacesSection = doc.createElement('section');
  spacesSection.id = SPACES_SECTION_ID;
  spacesSection.className = 'imp-wb-settings-cat';
  spacesSection.hidden = !hasSpaces;
  spacesSection.dataset['part'] = 'spaces';
  spacesSection.dataset['sectionId'] = SPACES_SECTION_ID;
  const spacesDisc = hasSpaces
    ? createSettingsDisclosure(doc, {
        host: spacesSection,
        key: DISC_KEY_SPACES,
        level: 1,
        title: 'Spaces',
        onBeforeCollapse: anchorStickyCollapse,
        onToggle: (next) => {
          setDiscOpen(DISC_KEY_SPACES, next);
          syncSpaces();
          measureSticky();
        },
        signal: opts.signal,
      })
    : null;
  let spacesCtrl: MountedSpacesSettings | null = null;
  let spacesLoading: Promise<MountedSpacesSettings | null> | null = null;

  const permCfg = opts.permissions === false ? null : (opts.permissions ?? (boundClient ? {} : null));
  const permApi: PermissionRulesApi | null = permCfg
    ? (permCfg.api ?? (boundClient ? createDirectPermissionRulesApi(boundClient) : null))
    : null;
  const hasPermissions = Boolean(permApi);
  const permNow = permCfg?.now ?? (() => Date.now());
  const permissionsSection = doc.createElement('section');
  permissionsSection.id = PERMISSIONS_SECTION_ID;
  permissionsSection.className = 'imp-wb-settings-cat';
  permissionsSection.hidden = !hasPermissions;
  permissionsSection.dataset['part'] = 'permissions';
  permissionsSection.dataset['sectionId'] = PERMISSIONS_SECTION_ID;
  const permissionsDisc = hasPermissions
    ? createSettingsDisclosure(doc, {
        host: permissionsSection,
        key: DISC_KEY_PERMISSIONS,
        level: 1,
        title: 'Permissions',
        onBeforeCollapse: anchorStickyCollapse,
        onToggle: (next) => {
          setDiscOpen(DISC_KEY_PERMISSIONS, next);
          if (next && permError) permDirty = true;
          syncPermissions();
          measureSticky();
        },
        signal: opts.signal,
      })
    : null;
  let permSnap: PermissionRulesSnapshot | null = null;
  let permDirty = true;
  let permLoading = false;
  let permBusy = false;
  let permRevokingId: string | null = null;
  let permError = '';
  let permLoadGen = 0;
  let permDom: {
    readonly wrap: HTMLDivElement;
    readonly select: ImpSelect;
    readonly err: HTMLParagraphElement;
    readonly list: HTMLDivElement;
    readonly empty: HTMLParagraphElement;
  } | null = null;
  if (hasPermissions) {
    doc.addEventListener?.('imp-tool-access-sync', (ev) => {
      const d = (ev as CustomEvent<unknown>).detail;
      if (!isPermObj(d) || d['kind'] !== 'resolved') return;
      permDirty = true;
      if (permissionsDisc?.isOpen()) void refreshPermissions();
    }, { signal: opts.signal });
  }

  const cloudCfg = opts.cloud === false ? null : (opts.cloud ?? (boundClient ? {} : null));
  const hasCloud = Boolean(cloudCfg && (cloudCfg.api || boundClient));
  const cloudSection = doc.createElement('section');
  cloudSection.id = CLOUD_SECTION_ID;
  cloudSection.className = 'imp-wb-settings-cat';
  cloudSection.hidden = !hasCloud;
  cloudSection.dataset['part'] = 'cloud-migration';
  cloudSection.dataset['sectionId'] = CLOUD_SECTION_ID;
  const cloudDisc = hasCloud
    ? createSettingsDisclosure(doc, {
        host: cloudSection,
        key: DISC_KEY_CLOUD,
        level: 1,
        title: 'Cloud & Migration',
        onBeforeCollapse: anchorStickyCollapse,
        onToggle: (next) => {
          setDiscOpen(DISC_KEY_CLOUD, next);
          syncCloud();
          measureSticky();
        },
        signal: opts.signal,
      })
    : null;
  let cloudCtrl: MountedCloudSettings | null = null;
  let cloudLoading: Promise<MountedCloudSettings | null> | null = null;

  const hasProviders = opts.pluginSetup !== false && Boolean(opts.pluginSetup || setupClient);
  const providersSection = doc.createElement('section');
  providersSection.className = 'imp-wb-settings-cat imp-wb-prov';
  providersSection.hidden = !hasProviders;
  providersSection.dataset['part'] = 'provider-onboarding';
  providersSection.dataset['sectionId'] = 'providers';
  const providersDisc = hasProviders
    ? createSettingsDisclosure(doc, {
        host: providersSection,
        key: DISC_KEY_PROVIDERS,
        level: 1,
        title: 'Providers',
        onBeforeCollapse: anchorStickyCollapse,
        onToggle: (next) => {
          setDiscOpen(DISC_KEY_PROVIDERS, next);
          syncProviders();
          measureSticky();
        },
        signal: opts.signal,
      })
    : null;
  let providersCtrl: MountedProviderOnboarding | null = null;
  let providersLoading: Promise<MountedProviderOnboarding | null> | null = null;
  let inSettingsRender = false;

  const noticesSection = doc.createElement('section');
  noticesSection.className = 'imp-wb-settings-cat';
  noticesSection.dataset['part'] = 'config-notices';
  noticesSection.dataset['sectionId'] = CONFIG_NOTICES_SECTION_ID;
  noticesSection.hidden = true;
  let lastNoticesKey = '';
  let renderConfigNotices: (snap: SettingsSnapshot | null) => void = () => {};
  const noticesDisc = createSettingsDisclosure(doc, {
    host: noticesSection,
    key: DISC_KEY_CONFIG_NOTICES,
    level: 1,
    title: 'Config Notices',
    onBeforeCollapse: anchorStickyCollapse,
    onToggle: (next) => {
      setDiscOpen(DISC_KEY_CONFIG_NOTICES, next);
      renderConfigNotices(opts.snapshot.peek());
      measureSticky();
    },
    signal: opts.signal,
  });
  observeStickyHead(devicesDisc.head);
  observeStickyHead(versionsDisc?.head);
  observeStickyHead(providersDisc?.head);
  observeStickyHead(spacesDisc?.head);
  observeStickyHead(permissionsDisc?.head);
  observeStickyHead(cloudDisc?.head);
  observeStickyHead(noticesDisc.head);
  renderConfigNotices = (snap: SettingsSnapshot | null): void => {
    if (opts.signal.aborted) return;
    if (!snap) {
      noticesSection.hidden = true;
      noticesDisc.setOpen(false);
      return;
    }
    const unmodeled = snap.unmodeledSections ?? [];
    const warnings = snap.warnings ?? [];
    const visible = matchesConfigNoticesFilter(
      opts.query.peek(),
      opts.modifiedOnly.peek(),
      opts.section.peek(),
      unmodeled,
      warnings,
    );
    noticesSection.hidden = !visible;
    const total = unmodeled.length + warnings.length;
    noticesDisc.setCues(
      total > 0
        ? {
            count: total,
            ...(warnings.length > 0
              ? { status: `${warnings.length} warn${warnings.length === 1 ? '' : 's'}`, statusTone: 'warn' as const }
              : {}),
          }
        : {},
    );
    const open = visible && isDiscOpen(DISC_KEY_CONFIG_NOTICES);
    noticesDisc.setOpen(open);
    if (!open) return;
    const key = `${unmodeled.join('\0')}\x01${warnings.map((w) => `${w.code}:${w.severity}:${w.path}:${w.message}`).join('\0')}`;
    if (key === lastNoticesKey && noticesDisc.panel.children.length > 0) return;
    lastNoticesKey = key;

    const wrap = doc.createElement('div');
    wrap.className = 'imp-wb-notices';
    const headRow = doc.createElement('div');
    headRow.className = 'imp-wb-notices-head';
    const intro = doc.createElement('p');
    intro.className = 'imp-wb-settings-sec-desc';
    intro.textContent = 'Read-only diagnostics for unmodeled TOML sections and load-time warnings.';
    const viewBtn = doc.createElement('imp-button') as ImpButton;
    viewBtn.size = 'sm';
    viewBtn.variant = 'ghost';
    viewBtn.dataset['action'] = 'notices-view-toml';
    viewBtn.textContent = 'View TOML';
    viewBtn.addEventListener('imp-action', () => { void openRawTomlDialog(viewBtn); }, { signal: opts.signal });
    headRow.append(intro, viewBtn);
    wrap.append(headRow);

    if (unmodeled.length > 0) {
      const grp = doc.createElement('div');
      grp.className = 'imp-wb-notices-group';
      grp.dataset['part'] = 'config-notices-unmodeled';
      const lbl = doc.createElement('p');
      lbl.className = 'imp-wb-notices-label';
      lbl.textContent = `Unmodeled TOML sections (${unmodeled.length})`;
      const chips = doc.createElement('div');
      chips.className = 'imp-wb-notices-chips';
      for (const name of unmodeled) {
        const b = doc.createElement('imp-badge') as ImpBadge;
        b.size = 'sm';
        b.variant = 'soft';
        b.tone = 'neutral';
        b.textContent = name;
        chips.append(b);
      }
      grp.append(lbl, chips);
      wrap.append(grp);
    }

    if (warnings.length > 0) {
      const grp = doc.createElement('div');
      grp.className = 'imp-wb-notices-group';
      grp.dataset['part'] = 'config-notices-warnings';
      const lbl = doc.createElement('p');
      lbl.className = 'imp-wb-notices-label';
      lbl.textContent = `Configuration warnings (${warnings.length})`;
      const list = doc.createElement('ul');
      list.className = 'imp-wb-notices-list';
      for (const w of warnings) {
        const li = doc.createElement('li');
        li.className = 'imp-wb-notices-item';
        const codeBadge = doc.createElement('imp-badge') as ImpBadge;
        codeBadge.size = 'sm';
        codeBadge.variant = 'soft';
        codeBadge.tone = w.severity === 'error' ? 'danger' : w.severity === 'info' ? 'info' : 'warn';
        codeBadge.textContent = w.code;
        li.append(codeBadge);
        if (w.path) {
          const pEl = doc.createElement('code');
          pEl.className = 'imp-wb-notices-path';
          pEl.textContent = w.path;
          li.append(pEl);
        }
        const msgEl = doc.createElement('span');
        const codePfx = w.code ? `${w.code}: ` : '';
        const strippedMsg = codePfx && w.message.startsWith(codePfx) ? w.message.slice(codePfx.length) : '';
        msgEl.textContent = strippedMsg.trim() ? strippedMsg : w.message;
        li.append(msgEl);
        list.append(li);
      }
      grp.append(lbl, list);
      wrap.append(grp);
    }

    noticesDisc.panel.replaceChildren(wrap);
    schedStickyMeasure();
  };

  const tailSections: HTMLElement[] = [];
  if (navigationSection) tailSections.push(navigationSection);
  tailSections.push(permissionsSection, spacesSection, cloudSection);
  if (notificationsSection) tailSections.push(notificationsSection);
  if (offlineShellSection) tailSections.push(offlineShellSection);
  tailSections.push(noticesSection);
  for (const s of tailSections) s.dataset['tail'] = '1';
  body.append(emptyWorkbenchNotice, conflictBanner, devicesSection, versionsSection, providersSection, loadingEl, content, ...tailSections);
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
  workingToastsRef = workingToasts;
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
      const leaf = isScPluginLeaf(op.path);
      const field = findSettingField(baseSnap, leaf ? leaf[0] : op.path);
      if (!field || field.locked || field.control === 'secret' || needsOneWayConfirm(field)) continue;
      const tok = ++fieldTokenSeq;
      pendingFieldOps.set(op.path, { token: tok, op });
      tokens.set(op.path, tok);
    }
    return tokens;
  };

  const projectSettingField = (f: SettingFieldView): SettingFieldView => {
    const entry = pendingFieldOps.get(f.path);
    if (entry) {
      if (entry.op.op === 'set') {
        return { ...f, effectiveValue: entry.op.value, userValue: entry.op.value, modified: true, source: 'user' };
      }
      const { userValue: _u, ...rest } = f;
      return { ...rest, effectiveValue: f.defaultValue, modified: false, source: 'default' };
    }
    if (!f.path.startsWith(SC_PLUGIN_PFX)) return f;
    let eff: Record<string, unknown> | null = null, usr: Record<string, unknown> | null = null;
    for (const [p, e] of pendingFieldOps) {
      const leaf = isScPluginLeaf(p);
      if (!leaf || leaf[0] !== f.path) continue;
      eff ??= isPlainSettingsObj(f.effectiveValue) ? { ...f.effectiveValue } : {};
      usr ??= isPlainSettingsObj(f.userValue) ? { ...f.userValue } : {};
      if (e.op.op === 'set') { eff[leaf[1]] = e.op.value; usr[leaf[1]] = e.op.value; }
      else { delete eff[leaf[1]]; delete usr[leaf[1]]; }
    }
    if (!eff || !usr) return f;
    const mod = Object.keys(usr).length > 0;
    return { ...f, effectiveValue: eff, userValue: usr, modified: mod, source: mod ? 'user' : 'default' };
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
    const errKeys: string[] = [];
    if (res.diagnostics.length > 0) {
      for (const d of res.diagnostics) {
        const key = item.errorOwnerPath ?? (d.path || fallbackKey);
        if (key) {
          fieldErrors.set(key, d.message);
          errKeys.push(key);
        }
      }
    } else if (fallbackKey) {
      fieldErrors.set(fallbackKey, res.error);
      errKeys.push(fallbackKey);
    }
    workingToasts.settle(item.workingToast, { title: res.error || 'Unable to update setting', tone: 'danger', durationMs: 4500 });
    render();
    for (const k of errKeys) ensureFieldMaterialized(k);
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
        ...enumVals.map((v) => ({
          value: v,
          label: isThemeField ? formatThemeOptionLabel(v) : formatEnumOptionLabel(field.schema, v),
        })),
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
        inp.placeholder = st.configured ? 'New secret\u2026' : 'Enter secret\u2026';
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
        const txt = doc.createElement('span');
        txt.className = 'imp-wb-setting-chip-text';
        txt.textContent = item;
        txt.title = item;
        b.append(txt);
        if (!disabled) {
          const rm = doc.createElement('button');
          rm.type = 'button';
          rm.className = 'imp-wb-setting-chip-rm';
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
      const obj = isPlainSettingsObj(field.effectiveValue) ? field.effectiveValue : {};
      for (const [k, v] of Object.entries(obj)) {
        const r = makeEl(doc, 'div', 'imp-wb-setting-map-row');
        r.append(
          makeEl(doc, 'span', 'imp-wb-setting-map-key', undefined, k),
          makeEl(doc, 'span', 'imp-wb-setting-map-val', undefined, typeof v === 'string' ? v : JSON.stringify(v)),
        );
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
        const addLine = makeEl(doc, 'div', 'imp-wb-setting-ctl-line');
        const keyInp = doc.createElement('imp-input') as ImpInput;
        keyInp.type = 'text';
        keyInp.size = 'sm';
        keyInp.placeholder = 'Key';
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
        valInp.placeholder = 'Value';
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

    // Permit Reset even when locked by env/cli if a shadowed userValue exists.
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
      tag.textContent = isOneDark ? 'One Dark' : 'semantic';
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
    const logoDesc = 'Prompt-Cursor lowercase i icon \u2014 live tab icon follows the active theme unless overridden.';
    desc.textContent = logoDesc;
    desc.title = logoDesc;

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
      desc.title = field.description;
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

  // ── Remote Access & Paired Devices controller (gated on /api/hello auth.device_tokens, preserveDom) ──

  const hasDeviceApi =
    typeof opts.api.getHello === 'function' && typeof opts.api.listDevices === 'function';
  const getRemoteAccessFn: ((signal?: AbortSignal) => Promise<RemoteAccessStatus | null>) | null =
    typeof opts.api.getRemoteAccess === 'function'
      ? (sig) => opts.api.getRemoteAccess!(sig)
      : boundClient
        ? async (sig) => sanitizeRemoteAccessStatus((await deviceAuthRequest(boundClient, '/api/auth/remote-access', {
            method: 'GET',
            cache: 'no-store',
            ...(sig ? { signal: sig } : {}),
          })).data)
        : null;
  const hasRemoteAccessApi = getRemoteAccessFn !== null;

  type HelloState = 'unknown' | 'enabled' | 'disabled' | 'error';
  interface DeviceRowNodes {
    device: PairedDeviceSummary;
    detailOpen: boolean;
    readonly row: HTMLDivElement;
    readonly labelEl: HTMLSpanElement;
    readonly scopeBadge: ImpBadge;
    readonly currentBadge: ImpBadge;
    readonly revokedBadge: ImpBadge;
    readonly platformEl: HTMLSpanElement;
    readonly tsLoginEl: HTMLSpanElement;
    readonly principalEl: HTMLSpanElement;
    readonly idEl: HTMLSpanElement;
    readonly detailEl: HTMLDivElement;
    readonly detailBtn: ImpButton;
    readonly detailExtraEl: HTMLSpanElement;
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
    readonly webPairUrl: string | null;
    useNativeQr: boolean;
    userToggledNativeQr: boolean;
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
    readonly certGate: ImpCallout;
    readonly certGateText: HTMLSpanElement;
    readonly certRecheckBtn: ImpButton;
    readonly loadingEl: HTMLParagraphElement;
    readonly form: HTMLDivElement;
    readonly scopeSelect: ImpSelect;
    readonly labelInput: ImpInput;
    readonly startBtn: ImpButton;
    readonly offer: HTMLDivElement;
    readonly offerScopeBadge: ImpBadge;
    readonly offerReachBadge: ImpBadge;
    readonly offerLabelEl: HTMLSpanElement;
    readonly countdownEl: HTMLSpanElement;
    readonly loopbackCallout: ImpCallout;
    readonly loopbackCalloutText: HTMLSpanElement;
    readonly qrWrap: HTMLDivElement;
    readonly qrFallbackHint: HTMLParagraphElement;
    readonly modeRow: HTMLDivElement;
    readonly readOnlySwitch: ImpSwitch;
    readonly nativeSwitch: ImpSwitch;
    readonly codeEl: HTMLElement;
    readonly serverRow: HTMLDivElement;
    readonly serverUrlEl: HTMLElement;
    readonly uriRow: HTMLDivElement;
    readonly uriLbl: HTMLSpanElement;
    readonly copyUriBtn: ImpButton;
    readonly uriEl: HTMLElement;
    readonly offerHint: HTMLParagraphElement;
    readonly optionsBtn: ImpButton;
    readonly checkBtn: ImpButton;
    readonly regenerateBtn: ImpButton;
    readonly endedActions: HTMLDivElement;
    readonly newCodeBtn: ImpButton;
    qrPath: SVGPathElement | null;
    urlOnly: string | null;
    starting: boolean;
  }

  let helloState: HelloState = 'unknown';
  let helloError: string | null = null;
  let helloOffline = false;
  let helloExternalAuth = false;
  let helloStoreUrl: string | null = null;
  let helloProxiedStore: { readonly path: string; readonly useRoot: boolean } | null = null;
  let devices: PairedDeviceSummary[] = [];
  let remoteAccessStatus: RemoteAccessStatus | null = null;
  let remoteAccessUnavailable = false;
  let remoteAccessBusy = false;
  let devicesLoaded = false;
  let devicesBusy = false;
  let devicesError: string | null = null;
  let devicesErrorOffline = false;
  let devicesActionError: string | null = null;
  let pairForbidden = false;
  let selfRevoked = false;
  let devicesReqGen = 0;
  let devicesFetchAc: AbortController | null = null;
  let devicesLoadingTimer: ReturnType<typeof setTimeout> | null = null;
  let devicesLoadingShown = false;
  const clearDevicesLoadingTimer = (): void => {
    if (devicesLoadingTimer !== null) {
      clearTimeout(devicesLoadingTimer);
      devicesLoadingTimer = null;
    }
    devicesLoadingShown = false;
  };
  const showDevicesLoadingDelayed = (): void => {
    devicesLoading.hidden = !devicesLoadingShown;
    if (!devicesLoadingShown && devicesLoadingTimer === null && !opts.signal.aborted) {
      devicesLoadingTimer = setTimeout(() => {
        devicesLoadingTimer = null;
        if (opts.signal.aborted || helloState !== 'enabled' || devicesLoaded) return;
        if (!devicesBusy && (isOfflineNow() || devicesErrorOffline || devicesError)) return;
        devicesLoadingShown = true;
        devicesLoading.hidden = false;
      }, LOADING_DELAY_MS);
    }
  };
  const persistDevicesCache = (
    enabled: boolean,
    list: readonly PairedDeviceSummary[],
    ra: RemoteAccessStatus | null = remoteAccessStatus,
  ): void => {
    if (!opts.devicesCache || opts.signal.aborted) return;
    const clean = sanitizePairedDevicesForCache({
      enabled,
      devices: list,
      ...(ra ? { remoteAccess: ra } : {}),
    });
    if (clean) opts.devicesCache.save(clean);
  };
  if (hasDeviceApi && opts.devicesCache) {
    const seeded = sanitizePairedDevicesForCache(opts.devicesCache.peek());
    if (seeded) {
      remoteAccessStatus = seeded.remoteAccess ?? null;
      if (seeded.enabled) {
        helloState = 'enabled';
        devices = [...seeded.devices];
        devicesLoaded = true;
      } else {
        helloState = 'disabled';
      }
    }
  }
  const isDevicesHashTargeted = (): boolean => {
    const raw = doc.defaultView?.location?.hash ?? '';
    const slug = raw.replace(/^#/, '').trim().toLowerCase();
    return slug.length > 0 && REMOTE_ACCESS_SECTION_ALIASES.has(slug);
  };
  if (isDevicesHashTargeted()) {
    userOpen.set(DISC_KEY_DEVICES, true);
  }
  let lastFilteredCount = -1;
  const revokingIds = new Set<string>();
  const deviceRows = new Map<string, DeviceRowNodes>();

  let pairDialog: ImpDialog | null = null;
  let pairUi: PairDialogNodes | null = null;
  let pairTriggerEl: HTMLElement | null = null;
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

  const resolveServerConnectUrl = (allowLoopback: boolean): string | null => {
    const snap = opts.snapshot.peek();
    const locOrigin = doc.defaultView?.location?.origin;
    const rawBase = doc.querySelector?.('meta[name="imp-base-path"]')?.getAttribute?.('content')?.trim() ?? '';
    const basePath = rawBase.startsWith('/') ? rawBase.replace(/\/+$/, '') : '';
    const originUrl = typeof locOrigin === 'string' && locOrigin ? `${locOrigin}${basePath}` : null;
    const candidates: readonly unknown[] = [
      remoteAccessStatus?.https_url,
      remoteAccessStatus?.public_url,
      snap ? findSettingField(snap, STORE_HTTP_PUBLIC_URL_PATH)?.effectiveValue : null,
      snap ? findSettingField(snap, UI_PUBLIC_URL_PATH)?.effectiveValue : null,
      helloStoreUrl,
      originUrl,
    ];
    let loopbackFallback: string | null = null;
    for (const cand of candidates) {
      const clean = allowLoopback ? sanitizePairingBaseUrl(cand) : sanitizeRemoteHttpsUrl(cand);
      if (!clean) continue;
      if (!isLoopbackUrl(clean)) return clean;
      if (allowLoopback && loopbackFallback === null) loopbackFallback = clean;
    }
    return loopbackFallback;
  };

  const isDevicesExplicitlyTargeted = (): boolean => {
    if (isDevicesHashTargeted()) return true;
    const secKey = opts.section.peek().trim().toLowerCase();
    if (secKey && REMOTE_ACCESS_SECTION_ALIASES.has(secKey)) return true;
    const q = opts.query.peek().trim().toLowerCase();
    return q.length >= 2 && PAIR_DISCOVERY_QUERY_TERMS.some((term) => q.includes(term));
  };

  const isDevicesSectionEligible = (): boolean => {
    if (!hasDeviceApi) return false;
    if (helloState === 'enabled') return true;
    if (isDeviceAuthConfigured() && (helloState === 'disabled' || helloState === 'error')) return true;
    if (helloState === 'disabled') {
      return helloExternalAuth || resolveServerConnectUrl(false) !== null || isDevicesExplicitlyTargeted();
    }
    return false;
  };

  const isDevicesSectionVisible = (): boolean =>
    isDevicesSectionEligible() &&
    matchesPairedDevicesFilter(
      opts.query.peek(),
      opts.modifiedOnly.peek(),
      opts.section.peek(),
      devices,
      remoteAccessStatus,
    );

  const isCertPendingGateActive = (): boolean => remoteAccessStatus?.state === 'cert_pending';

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

  const syncTimeEl = (el: HTMLTimeElement, ms: number | null, mode: 'date' | 'relative' = 'date'): void => {
    const valid = ms !== null && Number.isFinite(ms) && ms > 0 ? ms : null;
    const text = valid === null
      ? MISSING_VALUE
      : (mode === 'relative' ? formatRelativeTime(valid, { style: 'short' }) : formatDate(valid, { style: 'medium' }));
    setTextIfChanged(el, text);
    if (valid !== null) {
      const iso = formatDate(valid, { style: 'iso' });
      if (el.getAttribute('datetime') !== iso) el.setAttribute('datetime', iso);
      if (el.getAttribute('title') !== iso) el.setAttribute('title', iso);
    } else {
      el.removeAttribute('datetime');
      el.removeAttribute('title');
    }
  };

  const setOfflineGate = (btn: ImpButton, offline: boolean): void => {
    btn.title = offline ? UNAVAILABLE_OFFLINE : '';
    if (offline) btn.dataset['offlineCode'] = 'E_OFFLINE_ONE_WAY';
    else delete btn.dataset['offlineCode'];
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
      pairUi.urlOnly = null;
      pairUi.startBtn.loading = false;
      pairUi.regenerateBtn.loading = false;
      pairUi.loadingEl.hidden = true;
      pairUi.loopbackCallout.hidden = true;
      pairUi.loopbackCalloutText.textContent = '';
      pairUi.codeEl.textContent = '';
      pairUi.serverUrlEl.textContent = '';
      pairUi.serverRow.hidden = true;
      pairUi.uriEl.textContent = '';
      pairUi.uriRow.hidden = true;
      pairUi.modeRow.hidden = true;
      pairUi.nativeSwitch.checked = false;
      pairUi.nativeSwitch.hidden = true;
      delete pairUi.body.dataset['pairQrMode'];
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
    const trigger = pairTriggerEl;
    pairTriggerEl = null;
    if (!dlg) return;
    pairDialog = null;
    pairUi = null;
    dlg.remove();
    if (restoreFocus && !opts.signal.aborted) {
      const target = trigger && trigger.isConnected && !trigger.hidden && !(trigger as ImpButton).disabled
        ? trigger
        : (!pairDeviceBtn.hidden && !pairDeviceBtn.disabled
          ? pairDeviceBtn
          : (!devicesEmptyPairBtn.hidden && !devicesEmptyPairBtn.disabled ? devicesEmptyPairBtn : null));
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
    const certPending = isCertPendingGateActive();
    pairUi.certGate.hidden = !certPending;
    if (certPending) {
      const hint = remoteAccessStatus?.hints[0] ?? 'Enable MagicDNS and HTTPS Certificates in Tailscale admin, then retry.';
      setTextIfChanged(
        pairUi.certGateText,
        `${hint} HTTPS QR pairing is held until the Tailscale certificate is ready.`,
      );
    }
    pairUi.certRecheckBtn.loading = remoteAccessBusy;
    pairUi.certRecheckBtn.disabled = offline || remoteAccessBusy;
    setOfflineGate(pairUi.certRecheckBtn, offline);
    const mintBlocked = pairUi.starting || offline || !canPair || certPending;
    pairUi.startBtn.disabled = mintBlocked;
    setOfflineGate(pairUi.startBtn, offline);
    pairUi.scopeSelect.disabled = pairUi.starting || certPending;
    pairUi.labelInput.disabled = pairUi.starting || certPending;
    pairUi.readOnlySwitch.disabled = mintBlocked;
    pairUi.optionsBtn.disabled = pairUi.starting;
    pairUi.checkBtn.disabled = offline || devicesBusy;
    setOfflineGate(pairUi.checkBtn, offline);
    pairUi.regenerateBtn.loading = pairUi.starting;
    pairUi.regenerateBtn.disabled = mintBlocked;
    setOfflineGate(pairUi.regenerateBtn, offline);
    pairUi.newCodeBtn.hidden = !canPair;
    pairUi.newCodeBtn.disabled = mintBlocked;
    setOfflineGate(pairUi.newCodeBtn, offline);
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
        'Expired \u2014 Generate new QR',
        'This one-time pairing code expired and was cleared. Generate a new QR code to pair a device.',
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
      readonly showServerQr?: boolean;
    } | null,
  ): void => {
    if (!spec) {
      devicesStateCard.hidden = true;
      devicesRetryBtn.hidden = true;
      devicesEmptyPairBtn.hidden = true;
      copyServerUrlBtn.hidden = true;
      showServerQrBtn.hidden = true;
      return;
    }
    const showServerQr = spec.showServerQr === true;
    devicesStateCard.kind = spec.kind;
    devicesStateCard.title = spec.title;
    devicesStateCard.description = spec.description;
    devicesRetryBtn.hidden = !spec.showRetry;
    devicesEmptyPairBtn.hidden = !spec.showPair;
    devicesEmptyPairBtn.disabled = spec.pairDisabled;
    setOfflineGate(devicesEmptyPairBtn, isOfflineNow());
    copyServerUrlBtn.hidden = !showServerQr;
    showServerQrBtn.hidden = !showServerQr;
    devicesStateActions.hidden = !spec.showRetry && !spec.showPair && !showServerQr;
    devicesStateCard.hidden = false;
  };

  const renderRemoteAccessPanel = (): void => {
    const ra = remoteAccessStatus;
    if (!ra || isReadOnlyDeviceCaller(devices)) {
      remoteAccessBox.hidden = true;
      return;
    }
    const spec = remoteAccessBadgeSpec(ra.state);
    remoteAccessBox.hidden = false;
    remoteAccessBox.dataset['state'] = ra.state;
    remoteAccessBadge.tone = spec.tone;
    setTextIfChanged(remoteAccessBadge, spec.label);
    const liveUrl = ra.https_url ?? ra.public_url;
    const showUrl = Boolean(
      liveUrl && (ra.state === 'active' || ra.state === 'cert_pending' || ra.state === 'funnel_warning'),
    );
    remoteAccessUrlWrap.hidden = !showUrl;
    if (showUrl && liveUrl) {
      setTextIfChanged(remoteAccessUrlEl, liveUrl);
      remoteAccessDetail.hidden = true;
    } else {
      setTextIfChanged(remoteAccessUrlEl, '');
      setTextIfChanged(remoteAccessDetail, spec.detail);
      remoteAccessDetail.hidden = false;
    }
    setTextIfChanged(remoteAccessCliEl, spec.cliCmd);

    if (ra.state === 'funnel_warning') {
      remoteAccessCallout.tone = 'danger';
      remoteAccessCallout.title = 'Public Tailscale Funnel detected';
      const msg = ra.hints.length > 0
        ? ra.hints.join(' ')
        : 'Disable public Funnel exposure on this host with `tailscale funnel --https=443 off`.';
      setTextIfChanged(remoteAccessCalloutText, msg);
      remoteAccessCallout.hidden = false;
    } else if (ra.state === 'cert_pending') {
      remoteAccessCallout.tone = 'warning';
      remoteAccessCallout.title = 'HTTPS certificate pending';
      const msg = ra.hints.length > 0
        ? ra.hints.join(' ')
        : 'Enable MagicDNS and HTTPS Certificates in Tailscale admin before scanning a phone QR code.';
      setTextIfChanged(remoteAccessCalloutText, msg);
      remoteAccessCallout.hidden = false;
    } else if (ra.state === 'needs_login' || ra.state === 'needs_machine_auth') {
      remoteAccessCallout.tone = 'warning';
      remoteAccessCallout.title = ra.state === 'needs_machine_auth'
        ? 'Tailscale machine approval required'
        : 'Tailscale sign-in required';
      setTextIfChanged(remoteAccessCalloutText, ra.hints[0] ?? spec.detail);
      remoteAccessCallout.hidden = false;
    } else if (ra.state === 'active' && (!ra.device_auth || !ra.trusted_proxies_configured)) {
      remoteAccessCallout.tone = 'warning';
      remoteAccessCallout.title = 'Remote access configuration check';
      setTextIfChanged(remoteAccessCalloutText, ra.hints.join(' ') || 'Re-run `imp up --tailscale` to verify security settings.');
      remoteAccessCallout.hidden = false;
    } else {
      remoteAccessCallout.hidden = true;
      setTextIfChanged(remoteAccessCalloutText, '');
    }
  };

  const createDeviceRow = (initial: PairedDeviceSummary): DeviceRowNodes => {
    const row = doc.createElement('div');
    row.className = 'imp-wb-device-row';
    row.dataset['deviceId'] = initial.device_id;

    const main = doc.createElement('div');
    main.className = 'imp-wb-device-main';

    const primaryLine = doc.createElement('div');
    primaryLine.className = 'imp-wb-device-primary';
    const labelEl = doc.createElement('span');
    labelEl.className = 'imp-wb-device-label';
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
    primaryLine.append(labelEl, scopeBadge, currentBadge, revokedBadge);

    const metaEl = doc.createElement('div');
    metaEl.className = 'imp-wb-device-meta';
    metaEl.dataset['part'] = 'device-meta';
    const platformEl = doc.createElement('span');
    platformEl.className = 'imp-wb-device-plat';
    platformEl.dataset['part'] = 'device-platform';
    const tsLoginEl = doc.createElement('span');
    tsLoginEl.className = 'imp-wb-device-ts';
    tsLoginEl.dataset['part'] = 'device-tailscale-login';
    tsLoginEl.hidden = true;
    const lastSeenWrap = doc.createElement('span');
    lastSeenWrap.className = 'imp-wb-device-seen';
    lastSeenWrap.dataset['part'] = 'device-last-seen';
    const lastSeenTime = doc.createElement('time');
    lastSeenWrap.append(lastSeenTime);
    const revokedWrap = doc.createElement('span');
    revokedWrap.className = 'imp-wb-device-revoked-meta';
    revokedWrap.dataset['part'] = 'device-revoked-at';
    revokedWrap.hidden = true;
    const revokedTime = doc.createElement('time');
    const revokedReasonText = doc.createTextNode('');
    revokedWrap.append(doc.createTextNode('Revoked '), revokedTime, revokedReasonText);
    metaEl.append(platformEl, tsLoginEl, lastSeenWrap, revokedWrap);

    const detailEl = doc.createElement('div');
    const detailId = `imp-wb-dev-det-${initial.device_id.replace(/[^a-zA-Z0-9_-]/g, '_')}`;
    detailEl.id = detailId;
    detailEl.className = 'imp-wb-device-detail';
    detailEl.hidden = true;
    const principalEl = doc.createElement('span');
    principalEl.dataset['part'] = 'device-principal';
    const idEl = doc.createElement('span');
    idEl.className = 'imp-wb-device-id';
    idEl.dataset['part'] = 'device-id';
    const createdWrap = doc.createElement('span');
    createdWrap.dataset['part'] = 'device-created';
    const createdTime = doc.createElement('time');
    createdWrap.append(doc.createTextNode('Paired '), createdTime);
    const detailExtraEl = doc.createElement('span');
    detailExtraEl.dataset['part'] = 'device-detail-extra';
    detailExtraEl.hidden = true;
    detailEl.append(principalEl, idEl, createdWrap, detailExtraEl);

    main.append(primaryLine, metaEl);

    const actions = doc.createElement('div');
    actions.className = 'imp-wb-device-actions';
    const detailBtn = doc.createElement('imp-button') as ImpButton;
    detailBtn.className = 'imp-wb-device-detail-btn';
    detailBtn.size = 'sm';
    detailBtn.variant = 'ghost';
    detailBtn.iconOnly = true;
    detailBtn.dataset['action'] = 'toggle-device-detail';
    detailBtn.setAttribute('aria-expanded', 'false');
    detailBtn.setAttribute('aria-controls', detailId);
    detailBtn.setAttribute('aria-label', `Details for ${initial.label}`);
    const detailChev = doc.createElement('span');
    detailChev.className = 'imp-wb-device-chev';
    detailChev.setAttribute('aria-hidden', 'true');
    detailBtn.append(detailChev);

    const revokeBtn = doc.createElement('imp-button') as ImpButton;
    revokeBtn.size = 'sm';
    revokeBtn.variant = 'secondary';
    revokeBtn.tone = 'danger';
    revokeBtn.dataset['action'] = 'revoke-device';
    const revokeBtnLabel = doc.createTextNode('Revoke');
    revokeBtn.append(revokeBtnLabel);
    actions.append(detailBtn, revokeBtn);

    row.append(main, actions, detailEl);

    const entry: DeviceRowNodes = {
      device: initial,
      detailOpen: false,
      row,
      labelEl,
      scopeBadge,
      currentBadge,
      revokedBadge,
      platformEl,
      tsLoginEl,
      principalEl,
      idEl,
      detailEl,
      detailBtn,
      detailExtraEl,
      createdTime,
      lastSeenTime,
      revokedWrap,
      revokedTime,
      revokedReasonText,
      revokeBtn,
      revokeBtnLabel,
    };
    detailBtn.addEventListener('imp-action', () => {
      entry.detailOpen = !entry.detailOpen;
      entry.detailEl.hidden = !entry.detailOpen;
      entry.detailBtn.setAttribute('aria-expanded', entry.detailOpen ? 'true' : 'false');
      measureSticky();
    }, { signal: opts.signal });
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
      const tsLogin = d.tailscale_login ?? '';
      setTextIfChanged(entry.tsLoginEl, tsLogin);
      entry.tsLoginEl.hidden = tsLogin.length === 0;
      setTextIfChanged(entry.principalEl, d.principal);
      entry.principalEl.hidden = d.principal.length === 0;
      setTextIfChanged(entry.idEl, d.device_id);

      syncTimeEl(entry.createdTime, d.created_at_ms, 'date');
      syncTimeEl(entry.lastSeenTime, d.last_seen_ms, 'relative');
      entry.revokedWrap.hidden = !isRevoked;
      let revokeReason = '';
      if (isRevoked) {
        syncTimeEl(entry.revokedTime, d.revoked_at_ms, 'date');
        revokeReason = formatRevokeReason(d.revoke_reason);
        const suffix = revokeReason ? ` (${revokeReason})` : '';
        if (entry.revokedReasonText.data !== suffix) entry.revokedReasonText.data = suffix;
      }
      const extraParts = [
        plat,
        tsLogin ? `Tailscale: ${tsLogin}` : '',
        revokeReason ? `Reason: ${revokeReason}` : '',
      ].filter(Boolean);
      setTextIfChanged(entry.detailExtraEl, extraParts.join(' \u00b7 '));
      entry.detailExtraEl.hidden = extraParts.length === 0;
      const detAria = `Details for ${d.label}`;
      if (entry.detailBtn.getAttribute('aria-label') !== detAria) {
        entry.detailBtn.setAttribute('aria-label', detAria);
      }
      entry.detailEl.hidden = !entry.detailOpen;
      entry.detailBtn.setAttribute('aria-expanded', entry.detailOpen ? 'true' : 'false');
      const titleParts = [
        d.device_id,
        d.principal,
        tsLogin ? `Tailscale: ${tsLogin}` : '',
        d.created_at_ms > 0 ? `Paired ${formatDate(d.created_at_ms, { style: 'medium' })}` : '',
      ].filter(Boolean);
      entry.row.title = titleParts.join(' \u00b7 ');

      const canRevoke = hasRevokeApi && canRevokePairedDevice(d, callerReadOnly);
      const isRevoking = revokingIds.has(d.device_id);
      if (entry.revokeBtnLabel.data !== 'Revoke') entry.revokeBtnLabel.data = 'Revoke';
      const aria = d.current ? 'Revoke this device' : `Revoke ${d.label}`;
      if (entry.revokeBtn.getAttribute('aria-label') !== aria) {
        entry.revokeBtn.setAttribute('aria-label', aria);
      }
      entry.revokeBtn.hidden = !canRevoke;
      entry.revokeBtn.loading = isRevoking;
      entry.revokeBtn.disabled = !canRevoke || isRevoking || offline || selfRevoked;
      setOfflineGate(entry.revokeBtn, offline);

      const curAt = devicesList.children[i] ?? null;
      if (curAt !== entry.row) {
        devicesList.insertBefore(entry.row, curAt);
      }
    }
  };

  const renderDevices = (syncEmptyContent = true): void => {
    const prevVisible = !devicesSection.hidden;
    const visible = isDevicesSectionVisible();
    devicesSection.hidden = !visible;
    const raCue = remoteAccessStatus && !isReadOnlyDeviceCaller(devices)
      ? remoteAccessBadgeSpec(remoteAccessStatus.state)
      : null;
    devicesDisc.setCues({
      ...(raCue ? { status: raCue.label, ...(raCue.discTone ? { statusTone: raCue.discTone } : {}) } : {}),
      ...(helloState === 'enabled' && devicesLoaded ? { count: devices.length } : {}),
    });
    const open = visible && isDiscOpen(DISC_KEY_DEVICES);
    devicesDisc.setOpen(open);
    const offline = isOfflineNow();
    const callerReadOnly = isReadOnlyDeviceCaller(devices);
    const canPair = canStartPairingNow();

    syncPairDialogControls();

    if (!open) {
      clearDevicesLoadingTimer();
      devicesLoading.hidden = true;
      if (syncEmptyContent && prevVisible !== visible && lastFilteredCount === 0 && opts.snapshot.peek() !== null) {
        render();
      }
      searchVersion.value = searchVersion.peek() + 1;
      return;
    }
    ensureDevicesDom();
    renderRemoteAccessPanel();

    if (helloState !== 'enabled') {
      devicesActions.hidden = true;
      pairDeviceBtn.hidden = true;
      clearDevicesLoadingTimer();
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
      } else if (helloState === 'disabled') {
        setDevicesNotice(null);
        const connectUrl = resolveServerConnectUrl(helloExternalAuth);
        if (connectUrl) {
          setDevicesState({
            kind: 'empty',
            title: 'Connect via server URL',
            description: `${connectUrl} \u2014 scan with your phone camera to open via browser/SSO and install the PWA (Android, iOS, or desktop), or copy this URL into Impromptu on iOS. Enable ui.device_auth (or run imp up --tailscale) for one-time in-app pairing QR codes.`,
            showRetry: false,
            showPair: false,
            pairDisabled: true,
            showServerQr: true,
          });
        } else {
          setDevicesState({
            kind: 'empty',
            title: 'Device pairing is off',
            description: 'Enable ui.device_auth or run imp up --tailscale (then imp pair) to show a one-time pairing QR code for Impromptu on iOS or the installable PWA on Android and desktop.',
            showRetry: false,
            showPair: false,
            pairDisabled: true,
          });
        }
      } else {
        setDevicesNotice(null);
        setDevicesState(null);
      }
    } else {
      devicesActions.hidden = false;
      refreshDevicesBtn.hidden = selfRevoked;
      refreshDevicesBtn.loading = devicesBusy;
      refreshDevicesBtn.disabled = devicesBusy || offline || selfRevoked;
      setOfflineGate(refreshDevicesBtn, offline);
      pairDeviceBtn.hidden = !canPair || (devicesLoaded && devices.length === 0);
      pairDeviceBtn.disabled = !canPair || offline;
      setOfflineGate(pairDeviceBtn, offline);

      if (!devicesLoaded) {
        devicesList.hidden = true;
        setDevicesNotice(null);
        if (devicesBusy) {
          showDevicesLoadingDelayed();
          setDevicesState(null);
        } else if (offline || devicesErrorOffline) {
          clearDevicesLoadingTimer();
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
          clearDevicesLoadingTimer();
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
          showDevicesLoadingDelayed();
          setDevicesState(null);
        }
      } else {
        clearDevicesLoadingTimer();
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

  const fetchRemoteAccessStatus = async (signal: AbortSignal, gen: number): Promise<void> => {
    if (!getRemoteAccessFn || opts.signal.aborted || selfRevoked || isOfflineNow()) return;
    remoteAccessBusy = true;
    syncPairDialogControls();
    try {
      const raw = await getRemoteAccessFn(signal);
      if (opts.signal.aborted || gen !== devicesReqGen) return;
      remoteAccessStatus = sanitizeRemoteAccessStatus(raw);
      remoteAccessUnavailable = false;
    } catch (err) {
      if (opts.signal.aborted || gen !== devicesReqGen || isAbortError(err)) return;
      const status = httpErrorStatus(err);
      if (status === 403 || status === 404) {
        remoteAccessStatus = null;
        remoteAccessUnavailable = true;
      } else if (status === 401) {
        remoteAccessStatus = null;
        remoteAccessUnavailable = true;
        opts.devicesCache?.clear(status);
      }
    } finally {
      if (gen === devicesReqGen) {
        remoteAccessBusy = false;
        if (!opts.signal.aborted) {
          renderRemoteAccessPanel();
          syncPairDialogControls();
        }
      }
    }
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
          helloExternalAuth = hasExternalAuthMode(hello);
          helloStoreUrl = sanitizeRemoteHttpsUrl(hello.store_url);
          const proxiedPath = sanitizeProxiedStorePath(hello.store_proxied_path);
          helloProxiedStore = proxiedPath
            ? { path: proxiedPath, useRoot: hello.store_proxied_root !== false }
            : null;
          if (!hasDeviceAuthCapability(hello)) {
            helloState = 'disabled';
            devices = [];
            remoteAccessStatus = null;
            devicesLoaded = false;
            devicesError = null;
            devicesErrorOffline = false;
            persistDevicesCache(false, [], null);
            if (pairUi?.body.dataset['pairState'] !== 'url-only') closePairingDialog(false);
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
      const shouldProbeRa =
        hasRemoteAccessApi &&
        (!refreshOpts?.silent || (remoteAccessStatus === null && !remoteAccessUnavailable) || needProbe);
      const raPromise = shouldProbeRa ? fetchRemoteAccessStatus(ac.signal, gen) : null;
      const next = await opts.api.listDevices!(ac.signal);
      if (raPromise) await raPromise;
      if (opts.signal.aborted || gen !== devicesReqGen) return;
      devices = [...next];
      devicesLoaded = true;
      devicesError = null;
      devicesErrorOffline = false;
      if (isReadOnlyDeviceCaller(devices)) remoteAccessStatus = null;
      persistDevicesCache(true, devices, remoteAccessStatus);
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
        remoteAccessStatus = null;
        devicesLoaded = false;
        devicesError = null;
        devicesErrorOffline = false;
        persistDevicesCache(false, [], null);
        closePairingDialog(false);
        return;
      }
      if (status === 401 || status === 403) {
        devices = [];
        remoteAccessStatus = null;
        devicesLoaded = false;
        deviceRows.clear();
        devicesList.replaceChildren();
        opts.devicesCache?.clear(status);
        closePairingDialog(false);
      }
      const off = isOfflineNow() || isNetworkError(err);
      devicesErrorOffline = off;
      devicesError = off ? null : errorMessage(err, 'Unable to load paired devices.');
    } finally {
      opts.signal.removeEventListener('abort', onOuterAbort);
      if (gen === devicesReqGen) {
        devicesFetchAc = null;
        devicesBusy = false;
        if (!opts.signal.aborted) {
          renderDevices();
          versionsCtrl?.sync();
        }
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

    const prevDevices = devices;
    const optimisticNow = Date.now();
    revokingIds.add(device.device_id);
    devicesActionError = null;
    devices = devices.map((d) =>
      d.device_id === device.device_id && d.revoked_at_ms === null
        ? { ...d, revoked_at_ms: optimisticNow, revoke_reason: 'revoked' }
        : d,
    );
    renderDevices();
    const wt = workingToasts.open(isSelf ? 'Revoking this device\u2026' : `Revoking ${device.label}\u2026`);
    try {
      const res = await opts.api.revokeDevice(device.device_id, opts.signal);
      if (opts.signal.aborted) {
        workingToasts.dismiss(wt);
        return;
      }
      if (isSelf) {
        selfRevoked = true;
        remoteAccessStatus = null;
        opts.devicesCache?.clear();
        opts.providerCache?.clear();
        closePairingDialog(false);
        workingToasts.settle(wt, { title: 'Revoked this device', tone: 'warn', durationMs: 2600 });
      } else {
        persistDevicesCache(true, devices, remoteAccessStatus);
        workingToasts.settle(wt, {
          title: res.already_revoked ? 'Device was already revoked' : `Revoked ${device.label}`,
          tone: 'neutral',
          durationMs: 2200,
        });
        await refreshDevices({ silent: true });
      }
    } catch (err) {
      if (opts.signal.aborted || isAbortError(err)) {
        devices = prevDevices;
        workingToasts.dismiss(wt);
        return;
      }
      devices = prevDevices;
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

  const activePairingQrPayload = (pair: ActivePairingSecret): { readonly url: string | null; readonly mode: 'web' | 'native' } => {
    if (pair.useNativeQr && pair.qrUri) return { url: pair.qrUri, mode: 'native' };
    if (pair.webPairUrl) return { url: pair.webPairUrl, mode: 'web' };
    return { url: pair.qrUri, mode: 'native' };
  };

  const renderPairingQr = (
    ui: PairDialogNodes,
    qrPayload: string | null,
    ariaLabel = 'One-time device pairing QR code',
  ): void => {
    ui.qrWrap.replaceChildren();
    ui.qrPath = null;
    if (!qrPayload) {
      ui.qrWrap.hidden = true;
      ui.qrFallbackHint.textContent =
        'No pairing link was returned by the server. Enter the server URL and 8-character code manually.';
      ui.qrFallbackHint.hidden = false;
      return;
    }
    const qr = encodeQrMatrix(qrPayload);
    if (!qr) {
      ui.qrWrap.hidden = true;
      ui.qrFallbackHint.textContent = ui.urlOnly
        ? 'Server URL is too long for a QR code. Copy the URL below.'
        : 'Pairing link is too long for a QR code. Copy the link or enter the 8-character code below.';
      ui.qrFallbackHint.hidden = false;
      return;
    }
    const quiet = 4;
    const dim = qr.size + quiet * 2;
    const svg = doc.createElementNS(LOGO_SVG_NS, 'svg');
    svg.setAttribute('viewBox', `0 0 ${dim} ${dim}`);
    svg.setAttribute('role', 'img');
    svg.setAttribute('aria-label', ariaLabel);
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

  const syncLoopbackCallout = (ui: PairDialogNodes, serverUrl: string | null): void => {
    const isLoopback = Boolean(serverUrl && isLoopbackUrl(serverUrl));
    ui.loopbackCallout.hidden = !isLoopback;
    if (isLoopback && serverUrl) {
      let port = '7700';
      try {
        port = new URL(serverUrl).port || '7700';
      } catch {
        // Keep default port hint.
      }
      setTextIfChanged(
        ui.loopbackCalloutText,
        `Phones outside this machine cannot reach ${serverUrl}. Run imp up --tailscale for private HTTPS, or use LAN access (imp pair --url http://<lan-ip>:${port}).`,
      );
    } else {
      setTextIfChanged(ui.loopbackCalloutText, '');
    }
    if (isLanHttpUrl(serverUrl)) {
      ui.offerReachBadge.tone = 'ok';
      setTextIfChanged(ui.offerReachBadge, 'Same-network LAN');
      ui.offerReachBadge.hidden = false;
    } else if (isTailscaleHttpsUrl(serverUrl)) {
      ui.offerReachBadge.tone = 'ok';
      setTextIfChanged(ui.offerReachBadge, 'Tailscale HTTPS');
      ui.offerReachBadge.hidden = false;
    } else {
      setTextIfChanged(ui.offerReachBadge, '');
      ui.offerReachBadge.hidden = true;
    }
  };

  const syncActivePairingQr = (ui: PairDialogNodes): void => {
    if (!activePairing) return;
    const { url, mode } = activePairingQrPayload(activePairing);
    ui.body.dataset['pairQrMode'] = mode;
    const hasBoth = Boolean(activePairing.webPairUrl && activePairing.qrUri);
    ui.modeRow.hidden = false;
    ui.readOnlySwitch.hidden = false;
    ui.readOnlySwitch.checked = activePairing.scope === 'read_only';
    ui.nativeSwitch.hidden = !hasBoth;
    ui.nativeSwitch.checked = hasBoth && mode === 'native';
    const serverUrl = extractPairingServerUrl(url) ?? extractPairingServerUrl(activePairing.qrUri);
    if (serverUrl) {
      setTextIfChanged(ui.serverUrlEl, serverUrl);
      ui.serverRow.hidden = false;
    } else {
      setTextIfChanged(ui.serverUrlEl, '');
      ui.serverRow.hidden = true;
    }
    syncLoopbackCallout(ui, serverUrl);
    setTextIfChanged(
      ui.offerHint,
      'Shown once. Closing or expiring clears the code immediately.',
    );
    setTextIfChanged(ui.uriLbl, mode === 'web' ? 'Pairing link' : 'Native pairing URI');
    setTextIfChanged(ui.copyUriBtn, mode === 'web' ? 'Copy link' : 'Copy URI');
    if (url) {
      ui.uriEl.textContent = url;
      ui.uriRow.hidden = false;
    } else {
      ui.uriEl.textContent = '';
      ui.uriRow.hidden = true;
    }
    renderPairingQr(ui, url);
  };

  const submitStartPairing = async (): Promise<void> => {
    const ui = pairUi;
    if (!ui || ui.starting || opts.signal.aborted || typeof opts.api.startPairing !== 'function') return;
    if (isOfflineNow()) {
      setPairStatus(ui, 'warning', 'Offline', 'Reconnect to generate a pairing code.');
      return;
    }
    if (isCertPendingGateActive()) {
      syncPairDialogControls();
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

    const prevNativePref = activePairing?.userToggledNativeQr ? activePairing.useNativeQr : null;
    wipePairingSecret();
    ui.status.hidden = true;
    ui.form.hidden = true;
    ui.endedActions.hidden = true;
    ui.loadingEl.hidden = false;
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
      ui.loadingEl.hidden = true;

      const now = Date.now();
      const deadlineMs = computePairingDeadlineMs(offer, now);
      if (deadlineMs <= now) {
        finishPairingOffer(
          'expired',
          'warning',
          'Expired \u2014 Generate new QR',
          'The returned pairing code was already expired and was not displayed. Generate a new QR code.',
        );
        return;
      }

      const offerScope = offer.scopes.length > 0 ? primaryDeviceScope(offer.scopes) : scope;
      const code = formatPairingCode(offer.code);
      const proxied = (boundClient ? proxiedStoreByClient.get(boundClient) : undefined) ?? helloProxiedStore;
      const { webPairUrl, qrUri } = resolveProxiedPairingUrls(offer, {
        proxiedStorePath: proxied?.path ?? null,
        proxiedUseRoot: proxied?.useRoot ?? true,
        connectUrl: resolveServerConnectUrl(true),
        browserOrigin: doc.defaultView?.location?.origin ?? null,
      });
      const rawQrCode =
        (typeof offer.qr_code === 'string' && offer.qr_code.trim()) ||
        (typeof offer.code === 'string' && offer.code.trim()) ||
        '';
      const browserPairUrl = webPairUrl ?? buildLanBrowserPairUrl(qrUri, rawQrCode);
      const isLanOffer = !webPairUrl && isLanHttpUrl(extractPairingServerUrl(qrUri));
      const useNativeQr =
        prevNativePref !== null
          ? (prevNativePref && Boolean(qrUri)) || !browserPairUrl
          : isLanOffer || !browserPairUrl;
      const serverStartedAtMs =
        Number.isFinite(offer.expires_at_ms) && Number.isFinite(offer.expires_in)
          ? offer.expires_at_ms - Math.round(offer.expires_in * 1000)
          : null;
      activePairing = {
        pairingId: offer.pairing_id,
        code,
        qrUri,
        webPairUrl: browserPairUrl,
        useNativeQr,
        userToggledNativeQr: prevNativePref !== null,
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
      syncActivePairingQr(ui);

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
      ui.loadingEl.hidden = true;
      ui.form.hidden = false;
      ui.endedActions.hidden = true;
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
      } else if (status === 429) {
        setPairStatus(ui, 'warning', 'Too many active pairing codes', errorMessage(err, 'Wait a moment and try generating a new QR code.'));
      } else if (isOfflineNow() || isNetworkError(err)) {
        setPairStatus(ui, 'warning', 'Offline', 'Reconnect to generate a pairing code.');
      } else {
        setPairStatus(ui, 'danger', 'Could not start pairing', errorMessage(err, 'Pairing request failed.'));
      }
      syncPairDialogControls();
    }
  };

  const openPairingDialog = (trigger?: HTMLElement | null, rawUrlOnly?: string | null): void => {
    const urlOnly = rawUrlOnly ? sanitizeRemoteHttpsUrl(rawUrlOnly) : null;
    if (opts.signal.aborted || pairDialog?.open) return;
    if (!urlOnly && (!canStartPairingNow() || isOfflineNow())) return;
    pairTriggerEl = trigger ?? (doc.activeElement instanceof HTMLElement ? doc.activeElement : null);
    const dlg = doc.createElement('imp-dialog') as ImpDialog;
    dlg.id = 'workbench-settings-pair-dialog';
    dlg.title = urlOnly ? 'Connect Mobile' : 'Pairing Mode';
    dlg.description = urlOnly
      ? 'Scan with your phone camera to open via browser/SSO and install the PWA (Android, iOS, or desktop), or copy this URL into Impromptu on iOS.'
      : 'Scan with your phone camera to pair and install the PWA (Android/desktop), or scan in Impromptu on iOS.';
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

    const certGate = doc.createElement('imp-callout') as ImpCallout;
    certGate.tone = 'warning';
    certGate.title = 'HTTPS certificate pending';
    certGate.dataset['part'] = 'pair-cert-gate';
    certGate.hidden = true;
    const certGateText = doc.createElement('span');
    const certRecheckBtn = doc.createElement('imp-button') as ImpButton;
    certRecheckBtn.size = 'sm';
    certRecheckBtn.variant = 'secondary';
    certRecheckBtn.dataset['action'] = 'pair-recheck-cert';
    certRecheckBtn.dataset['slot'] = 'actions';
    certRecheckBtn.append(doc.createTextNode('Recheck status'));
    certRecheckBtn.addEventListener('click', () => {
      void refreshDevices();
    });
    certGate.append(certGateText, certRecheckBtn);

    const pairLoadingEl = doc.createElement('p');
    pairLoadingEl.className = 'imp-wb-pair-loading';
    pairLoadingEl.dataset['part'] = 'pair-loading';
    pairLoadingEl.setAttribute('role', 'status');
    pairLoadingEl.textContent = 'Generating one-time pairing QR\u2026';
    pairLoadingEl.hidden = true;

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
    const offerReachBadge = doc.createElement('imp-badge') as ImpBadge;
    offerReachBadge.size = 'sm';
    offerReachBadge.dataset['part'] = 'pair-reachability-badge';
    offerReachBadge.hidden = true;
    const offerLabelEl = doc.createElement('span');
    offerLabelEl.dataset['part'] = 'pair-offer-label';
    offerLabelEl.hidden = true;
    metaLeft.append(offerScopeBadge, offerReachBadge, offerLabelEl);
    const countdownEl = doc.createElement('span');
    countdownEl.className = 'imp-wb-pair-countdown';
    countdownEl.dataset['part'] = 'pair-countdown';
    countdownEl.dataset['urgent'] = 'false';
    countdownEl.setAttribute('role', 'timer');
    countdownEl.setAttribute('aria-live', 'off');
    metaRow.append(metaLeft, countdownEl);

    const loopbackCallout = doc.createElement('imp-callout') as ImpCallout;
    loopbackCallout.tone = 'warning';
    loopbackCallout.title = 'Localhost-only URL';
    loopbackCallout.dataset['part'] = 'pair-loopback-callout';
    loopbackCallout.hidden = true;
    const loopbackCalloutText = doc.createElement('span');
    loopbackCallout.append(loopbackCalloutText);

    const secretBox = doc.createElement('div');
    secretBox.className = 'imp-wb-pair-secret';
    secretBox.dataset['part'] = 'pair-secret';
    if (!urlOnly) secretBox.setAttribute('data-imp-secret', '');

    const qrWrap = doc.createElement('div');
    qrWrap.className = 'imp-wb-pair-qr';
    qrWrap.dataset['part'] = 'pair-qr';
    qrWrap.dataset['scheme'] = 'light';
    qrWrap.hidden = true;

    const qrFallbackHint = doc.createElement('p');
    qrFallbackHint.className = 'imp-wb-pair-hint';
    qrFallbackHint.dataset['part'] = 'pair-qr-unavailable';
    qrFallbackHint.hidden = true;

    const modeRow = doc.createElement('div');
    modeRow.className = 'imp-wb-pair-mode';
    modeRow.dataset['part'] = 'pair-mode-row';
    modeRow.hidden = true;
    const readOnlySwitch = doc.createElement('imp-switch') as ImpSwitch;
    readOnlySwitch.size = 'sm';
    readOnlySwitch.dataset['part'] = 'pair-readonly-switch';
    readOnlySwitch.setAttribute('aria-label', 'Read-only access');
    readOnlySwitch.append(doc.createTextNode('Read-only'));
    readOnlySwitch.addEventListener('imp-change', () => {
      if (!activePairing || !pairUi || pairUi.starting) return;
      const nextScope: DeviceScope = readOnlySwitch.checked ? 'read_only' : 'owner';
      if (nextScope === activePairing.scope) return;
      if (isOfflineNow() || isCertPendingGateActive() || !canStartPairingNow()) {
        readOnlySwitch.checked = activePairing.scope === 'read_only';
        syncPairDialogControls();
        return;
      }
      pairUi.scopeSelect.value = nextScope;
      void submitStartPairing();
    });
    const nativeSwitch = doc.createElement('imp-switch') as ImpSwitch;
    nativeSwitch.size = 'sm';
    nativeSwitch.dataset['part'] = 'pair-native-switch';
    nativeSwitch.setAttribute('aria-label', 'Use native app QR');
    nativeSwitch.title = 'Use impromptu:// deep link';
    nativeSwitch.hidden = true;
    nativeSwitch.append(doc.createTextNode('Native app QR'));
    nativeSwitch.addEventListener('imp-change', () => {
      if (!activePairing || !pairUi) return;
      activePairing.useNativeQr = Boolean(nativeSwitch.checked);
      activePairing.userToggledNativeQr = true;
      syncActivePairingQr(pairUi);
    });
    modeRow.append(readOnlySwitch, nativeSwitch);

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

    const serverRow = doc.createElement('div');
    serverRow.className = 'imp-wb-pair-server';
    serverRow.dataset['part'] = 'pair-server-row';
    serverRow.hidden = true;
    const serverLbl = doc.createElement('span');
    serverLbl.className = 'imp-wb-pair-label';
    serverLbl.textContent = 'Store server';
    const serverUrlEl = doc.createElement('code');
    serverUrlEl.className = 'imp-wb-pair-server-url';
    serverUrlEl.dataset['part'] = 'pair-server-url';
    serverRow.append(serverLbl, serverUrlEl);

    const uriRow = doc.createElement('div');
    uriRow.className = 'imp-wb-pair-uri-row';
    uriRow.dataset['part'] = 'pair-uri-row';
    uriRow.hidden = true;
    const uriHead = doc.createElement('div');
    uriHead.className = 'imp-wb-pair-uri-head';
    const uriLbl = doc.createElement('span');
    uriLbl.className = 'imp-wb-pair-label';
    uriLbl.textContent = 'Pairing link';
    const copyUriBtn = doc.createElement('imp-button') as ImpButton;
    copyUriBtn.size = 'sm';
    copyUriBtn.variant = 'ghost';
    copyUriBtn.dataset['action'] = 'copy-pair-uri';
    copyUriBtn.append(doc.createTextNode('Copy link'));
    copyUriBtn.addEventListener('click', () => {
      const isUrlOnly = !activePairing && Boolean(pairUi?.urlOnly);
      const val = activePairing ? activePairingQrPayload(activePairing).url : (pairUi?.urlOnly ?? null);
      if (!val) return;
      void copyText(val).then((ok) => {
        if (ok && !opts.signal.aborted) {
          toast({
            title: isUrlOnly ? 'Copied server URL' : 'Copied pairing link',
            tone: 'neutral',
            durationMs: 1800,
            document: doc,
          });
        }
      });
    });
    uriHead.append(uriLbl, copyUriBtn);
    const uriEl = doc.createElement('code');
    uriEl.className = 'imp-wb-pair-uri';
    uriEl.dataset['part'] = 'pair-uri';
    uriRow.append(uriHead, uriEl);

    secretBox.append(qrWrap, qrFallbackHint, modeRow, codeRow, uriRow);

    const offerHint = doc.createElement('p');
    offerHint.className = 'imp-wb-pair-hint';
    offerHint.dataset['part'] = 'pair-offer-hint';
    offerHint.textContent = 'Shown once. Closing or expiring clears the code immediately.';

    const offerActions = doc.createElement('div');
    offerActions.className = 'imp-wb-pair-actions';
    const optionsBtn = doc.createElement('imp-button') as ImpButton;
    optionsBtn.size = 'sm';
    optionsBtn.variant = 'ghost';
    optionsBtn.dataset['action'] = 'pair-options';
    optionsBtn.append(doc.createTextNode('Options'));
    optionsBtn.addEventListener('click', () => {
      if (!pairUi || pairUi.starting) return;
      const curScope = activePairing?.scope;
      wipePairingSecret();
      if (curScope) pairUi.scopeSelect.value = curScope;
      pairUi.status.hidden = true;
      pairUi.endedActions.hidden = true;
      pairUi.form.hidden = false;
      pairUi.body.dataset['pairState'] = 'form';
      syncPairDialogControls();
    });
    const checkBtn = doc.createElement('imp-button') as ImpButton;
    checkBtn.size = 'sm';
    checkBtn.variant = 'ghost';
    checkBtn.dataset['action'] = 'pair-check';
    checkBtn.append(doc.createTextNode('Check status'));
    checkBtn.addEventListener('click', () => { void refreshDevices({ silent: true }); });
    const regenerateBtn = doc.createElement('imp-button') as ImpButton;
    regenerateBtn.size = 'sm';
    regenerateBtn.variant = 'secondary';
    regenerateBtn.dataset['action'] = 'pair-regenerate';
    regenerateBtn.append(doc.createTextNode('Regenerate'));
    regenerateBtn.addEventListener('click', () => { void submitStartPairing(); });
    const doneBtn = doc.createElement('imp-button') as ImpButton;
    doneBtn.size = 'sm';
    doneBtn.variant = 'primary';
    doneBtn.dataset['action'] = 'pair-done';
    doneBtn.append(doc.createTextNode('Done'));
    doneBtn.addEventListener('click', () => { closePairingDialog(true); });
    offerActions.append(optionsBtn, checkBtn, regenerateBtn, doneBtn);
    offer.append(metaRow, loopbackCallout, serverRow, secretBox, offerHint, offerActions);

    const endedActions = doc.createElement('div');
    endedActions.className = 'imp-wb-pair-actions';
    endedActions.dataset['part'] = 'pair-ended-actions';
    endedActions.hidden = true;
    const newCodeBtn = doc.createElement('imp-button') as ImpButton;
    newCodeBtn.size = 'sm';
    newCodeBtn.variant = 'secondary';
    newCodeBtn.dataset['action'] = 'pair-new';
    newCodeBtn.append(doc.createTextNode('Generate new QR'));
    newCodeBtn.addEventListener('click', () => { void submitStartPairing(); });
    const endedCloseBtn = doc.createElement('imp-button') as ImpButton;
    endedCloseBtn.size = 'sm';
    endedCloseBtn.variant = 'primary';
    endedCloseBtn.dataset['action'] = 'pair-close';
    endedCloseBtn.append(doc.createTextNode('Done'));
    endedCloseBtn.addEventListener('click', () => { closePairingDialog(true); });
    endedActions.append(newCodeBtn, endedCloseBtn);

    pairBody.append(status, certGate, pairLoadingEl, form, offer, endedActions);
    dlg.append(pairBody);
    doc.body.append(dlg);

    pairDialog = dlg;
    pairUi = {
      body: pairBody,
      status,
      statusText,
      certGate,
      certGateText,
      certRecheckBtn,
      loadingEl: pairLoadingEl,
      form,
      scopeSelect,
      labelInput,
      startBtn,
      offer,
      offerScopeBadge,
      offerReachBadge,
      offerLabelEl,
      countdownEl,
      loopbackCallout,
      loopbackCalloutText,
      qrWrap,
      qrFallbackHint,
      modeRow,
      readOnlySwitch,
      nativeSwitch,
      codeEl,
      serverRow,
      serverUrlEl,
      uriRow,
      uriLbl,
      copyUriBtn,
      uriEl,
      offerHint,
      optionsBtn,
      checkBtn,
      regenerateBtn,
      endedActions,
      newCodeBtn,
      qrPath: null,
      urlOnly,
      starting: false,
    };
    if (urlOnly) {
      pairBody.dataset['pairState'] = 'url-only';
      pairBody.dataset['pairQrMode'] = 'url';
      form.hidden = true;
      metaRow.hidden = true;
      codeRow.hidden = true;
      modeRow.hidden = true;
      readOnlySwitch.hidden = true;
      optionsBtn.hidden = true;
      checkBtn.hidden = true;
      regenerateBtn.hidden = true;
      endedActions.hidden = true;
      uriLbl.textContent = 'Store server URL';
      copyUriBtn.textContent = 'Copy URL';
      uriEl.textContent = urlOnly;
      uriRow.hidden = false;
      syncLoopbackCallout(pairUi, urlOnly);
      offerHint.textContent =
        'Uses this server\u2019s external sign-in (no pairing secret). Enable ui.device_auth or run imp up --tailscale for one-time in-app pairing QR codes.';
      renderPairingQr(pairUi, urlOnly, 'Store server URL QR code');
      offer.hidden = false;
    }
    dlg.addEventListener('imp-close', () => {
      if (pairDialog === dlg) teardownPairingDialog(!suppressPairFocusRestore);
    }, { once: true });
    syncPairDialogControls();
    dlg.show();
    if (!urlOnly && !isCertPendingGateActive()) {
      void submitStartPairing();
    }
  };

  copyRemoteUrlBtn.addEventListener('click', () => {
    const val = remoteAccessStatus?.https_url ?? remoteAccessStatus?.public_url;
    if (!val) return;
    void copyText(val).then((ok) => {
      if (ok && !opts.signal.aborted) {
        toast({ title: 'Copied Tailscale URL', tone: 'neutral', durationMs: 1800, document: doc });
      }
    });
  }, { signal: opts.signal });
  copyRemoteCliBtn.addEventListener('click', () => {
    const cmd = remoteAccessStatus ? remoteAccessBadgeSpec(remoteAccessStatus.state).cliCmd : '';
    if (!cmd) return;
    void copyText(cmd).then((ok) => {
      if (ok && !opts.signal.aborted) {
        toast({ title: `Copied ${cmd}`, tone: 'neutral', durationMs: 1800, document: doc });
      }
    });
  }, { signal: opts.signal });
  refreshDevicesBtn.addEventListener('click', () => {
    devicesActionError = null;
    void refreshDevices();
  }, { signal: opts.signal });
  devicesRetryBtn.addEventListener('click', () => {
    devicesActionError = null;
    void refreshDevices({ reprobe: helloState !== 'enabled' });
  }, { signal: opts.signal });
  pairDeviceBtn.addEventListener('click', () => { openPairingDialog(pairDeviceBtn); }, { signal: opts.signal });
  devicesEmptyPairBtn.addEventListener('click', () => { openPairingDialog(devicesEmptyPairBtn); }, { signal: opts.signal });
  copyServerUrlBtn.addEventListener('click', () => {
    const val = resolveServerConnectUrl(helloExternalAuth);
    if (!val) return;
    void copyText(val).then((ok) => {
      if (ok && !opts.signal.aborted) {
        toast({ title: 'Copied server URL', tone: 'neutral', durationMs: 1800, document: doc });
      }
    });
  }, { signal: opts.signal });
  showServerQrBtn.addEventListener('click', () => {
    const val = resolveServerConnectUrl(helloExternalAuth);
    if (val) openPairingDialog(showServerQrBtn, val);
  }, { signal: opts.signal });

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

  interface SettingGroupSpec {
    readonly id: string;
    readonly key: string;
    readonly title: string;
    readonly rows: readonly SettingRowSpec[];
    readonly count: number;
    readonly modified: number;
  }

  interface SectionPartition {
    readonly direct: readonly SettingRowSpec[];
    readonly groups: readonly SettingGroupSpec[];
  }

  interface LazyGroupRecord {
    readonly id: string;
    readonly key: string;
    readonly el: HTMLDivElement;
    readonly disc: SettingsDisclosure;
    spec: SettingGroupSpec;
    initialized: boolean;
    chunks: LazyChunkRecord[];
  }

  interface LazySectionRecord {
    readonly id: string;
    readonly key: string;
    readonly category: SettingsCategoryId;
    readonly el: HTMLDivElement;
    readonly disc: SettingsDisclosure;
    node: SettingsSectionNode;
    sec: SettingsSectionView;
    snap: SettingsSnapshot;
    modOnly: boolean;
    part: SectionPartition | null;
    estPx: number;
    state: 'deferred' | 'partial' | 'mounted';
    descEl: HTMLParagraphElement | null;
    chunks: LazyChunkRecord[];
    groups: Map<string, LazyGroupRecord>;
    childIds: string[];
  }

  interface LazyCategoryRecord {
    readonly id: SettingsCategoryId;
    readonly key: string;
    readonly el: HTMLElement;
    readonly disc: SettingsDisclosure;
    roots: SettingsSectionNode[];
    sectionIds: string[];
    snap: SettingsSnapshot;
    modOnly: boolean;
    childrenMounted: boolean;
    estPx: number;
  }

  type ObservedLazyTarget =
    | { readonly kind: 'cat'; readonly cat: LazyCategoryRecord }
    | { readonly kind: 'sec'; readonly rec: LazySectionRecord }
    | { readonly kind: 'chunk'; readonly rec: LazySectionRecord; readonly grp: LazyGroupRecord | null; readonly chunk: LazyChunkRecord };

  interface PendingLazyMount {
    readonly target: ObservedLazyTarget;
    distance: number;
    fromBottom: boolean;
  }

  interface EagerBudget {
    rem: number;
  }

  const categoryRecords = new Map<SettingsCategoryId, LazyCategoryRecord>();
  const sectionRecords = new Map<string, LazySectionRecord>();
  const filteredNodes = new Map<string, SettingsSectionNode>();
  let filteredSnap: SettingsSnapshot | null = null;
  let filteredModOnly = false;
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

  const discRowPx = (compact: boolean): number =>
    compact ? SETTINGS_DISC_ROW_COMPACT_PX : SETTINGS_DISC_ROW_DESKTOP_PX;

  const formatKeyGroupTitle = (pfx: string): string =>
    pfx.split(/[_-]+/).filter(Boolean).map((w) => w[0]!.toUpperCase() + w.slice(1)).join(' ') || pfx;

  const makeGroupSpec = (secId: string, id: string, title: string, rows: SettingRowSpec[]): SettingGroupSpec => {
    let modified = 0;
    for (const r of rows) {
      if (r.kind === 'field' && r.field.modified) modified++;
    }
    return { id, key: `grp:${secId}:${id}`, title, rows, count: rows.length, modified };
  };

  const partitionSectionRows = (sec: SettingsSectionView, rows: readonly SettingRowSpec[]): SectionPartition => {
    const direct: SettingRowSpec[] = [];
    const nonAdv: SettingRowSpec[] = [];
    const adv: SettingRowSpec[] = [];
    const enPath = sec.enabledField?.path;
    for (const r of rows) {
      if (r.kind === 'field' && r.field.path === enPath) direct.push(r);
      else if (r.kind === 'field' && r.field.advanced) adv.push(r);
      else nonAdv.push(r);
    }
    if (direct.length === 0 && nonAdv.length === 0 && adv.length > 0) {
      nonAdv.push(...adv);
      adv.length = 0;
    }
    const pfxCounts = new Map<string, number>();
    const pfxOf = (r: SettingRowSpec): string | null => {
      if (r.kind !== 'field') return null;
      const dot = r.field.key.indexOf('.');
      return dot > 0 ? r.field.key.slice(0, dot) : null;
    };
    for (const r of nonAdv) {
      const p = pfxOf(r);
      if (p) pfxCounts.set(p, (pfxCounts.get(p) ?? 0) + 1);
    }
    const buckets = new Map<string, SettingRowSpec[]>();
    for (const r of nonAdv) {
      const p = pfxOf(r);
      if (p && (pfxCounts.get(p) ?? 0) >= 2) {
        let list = buckets.get(p);
        if (!list) { list = []; buckets.set(p, list); }
        list.push(r);
      } else {
        direct.push(r);
      }
    }
    const groups: SettingGroupSpec[] = [];
    if (direct.length === 0 && buckets.size === 1 && adv.length === 0) {
      for (const list of buckets.values()) direct.push(...list);
    } else {
      for (const [p, list] of buckets) {
        groups.push(makeGroupSpec(sec.id, `key:${p}`, formatKeyGroupTitle(p), list));
      }
    }
    if (adv.length > 0) {
      groups.push(makeGroupSpec(sec.id, 'advanced', 'Advanced', adv));
    }
    return { direct, groups };
  };

  const sectionCues = (node: SettingsSectionNode): SettingsDisclosureCues => {
    const ef = node.sec.enabledField;
    const base: SettingsDisclosureCues = { count: node.totalFields, modified: node.totalModified };
    if (!ef) return base;
    const on = Boolean(ef.effectiveValue !== undefined ? ef.effectiveValue : ef.defaultValue);
    return { ...base, status: on ? 'On' : 'Off', statusTone: on ? 'on' : 'off' };
  };

  const unobserveGroup = (grp: LazyGroupRecord): void => {
    for (const ch of grp.chunks) unobserveLazy(ch.placeholder);
  };

  const unobserveSection = (rec: LazySectionRecord): void => {
    unobserveLazy(rec.disc.panel);
    for (const ch of rec.chunks) unobserveLazy(ch.placeholder);
    for (const grp of rec.groups.values()) unobserveGroup(grp);
  };

  const unobserveSectionTree = (rec: LazySectionRecord): void => {
    unobserveSection(rec);
    for (const cid of rec.childIds) {
      const ch = sectionRecords.get(cid);
      if (ch) unobserveSectionTree(ch);
    }
  };

  const isSectionVisible = (rec: LazySectionRecord): boolean => {
    if (!rec.disc.isOpen()) return false;
    const cat = categoryRecords.get(rec.category);
    if (!cat || !cat.disc.isOpen()) return false;
    let pid = rec.node.parentId;
    while (pid) {
      const p = sectionRecords.get(pid);
      if (!p || !p.disc.isOpen()) return false;
      pid = p.node.parentId;
    }
    return true;
  };

  const syncCategoryLazyState = (cat: LazyCategoryRecord | undefined): void => {
    if (!cat) return;
    let allDeferred = true;
    let allMounted = true;
    for (const id of cat.sectionIds) {
      const st = sectionRecords.get(id)?.state ?? 'deferred';
      if (st !== 'deferred') allDeferred = false;
      if (st !== 'mounted') allMounted = false;
    }
    cat.el.dataset['lazy'] = allMounted ? 'mounted' : (allDeferred ? 'deferred' : 'partial');
    if (allMounted || !cat.disc.isOpen()) {
      delete cat.el.dataset['openDef'];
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

  const syncSectionHead = (rec: LazySectionRecord): void => {
    rec.disc.setTitle(rec.sec.title);
    rec.disc.setCues(sectionCues(rec.node));
    if (rec.state === 'deferred') {
      const nextLabel = `${rec.sec.title} settings`;
      if (rec.disc.panel.getAttribute('aria-label') !== nextLabel) {
        rec.disc.panel.setAttribute('aria-label', nextLabel);
      }
      return;
    }
    const nextDesc = rec.sec.description ?? '';
    if (nextDesc) {
      if (rec.descEl) {
        setTextIfChanged(rec.descEl, nextDesc);
      } else {
        const p = doc.createElement('p');
        p.className = 'imp-wb-settings-sec-desc';
        p.textContent = nextDesc;
        rec.disc.panel.insertBefore(p, rec.disc.panel.children[0] ?? null);
        rec.descEl = p;
      }
    } else if (rec.descEl) {
      rec.descEl.remove();
      rec.descEl = null;
    }
  };

  const ensureSectionPart = (rec: LazySectionRecord): SectionPartition =>
    (rec.part ??= partitionSectionRows(rec.sec, collectSectionRows(rec.sec, rec.modOnly, rec.snap)));

  const estimateNodePx = (
    node: SettingsSectionNode,
    snap: SettingsSnapshot,
    modOnly: boolean,
    compact: boolean,
  ): number => {
    const rowH = discRowPx(compact);
    if (!isDiscOpen(`sec:${node.sec.id}`)) return rowH;
    let h = measureSection(node.sec, modOnly, snap, compact, fieldErrors).estPx;
    for (const ch of node.children) h += estimateNodePx(ch, snap, modOnly, compact);
    return h;
  };

  const createChunkPlaceholder = (
    rows: readonly SettingRowSpec[],
    label: string,
    chunk: LazyChunkRecord,
    compact: boolean,
  ): HTMLDivElement => {
    const ph = doc.createElement('div');
    ph.className = 'imp-wb-settings-chunk';
    ph.dataset['lazy'] = 'deferred';
    ph.setAttribute('tabindex', '0');
    ph.setAttribute('aria-label', `More ${label} settings`);
    ph.style.setProperty('--_chunk-est', `${estimateChunkBlockSize(rows, chunk.start, chunk.end, compact, fieldErrors)}px`);
    chunk.placeholder = ph;
    return ph;
  };

  const buildChunks = (
    rec: LazySectionRecord,
    rows: readonly SettingRowSpec[],
    label: string,
    firstChunkSize: number,
    shouldMount: (chunkIdx: number, count: number, start: number, end: number) => boolean,
    compact: boolean,
    outChildren: HTMLElement[],
    hiddenEnums: HTMLElement[],
    toObserve: Array<readonly [HTMLDivElement, LazyChunkRecord]>,
  ): LazyChunkRecord[] => {
    const ranges = sliceChunkRanges(rows.length, firstChunkSize);
    const chunks: LazyChunkRecord[] = ranges.map(([start, end]) => ({
      start, end, mounted: false, placeholder: null, rowEls: [], rowMeta: [],
    }));
    const writable = rec.snap.file.writable;
    const offline = isOfflineNow();
    const filePath = rec.snap.file.path;
    const hideEnums = !page.hidden;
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
          outChildren.push(el);
        }
      } else {
        const ph = createChunkPlaceholder(rows, label, ch, compact);
        outChildren.push(ph);
        toObserve.push([ph, ch]);
      }
    }
    return chunks;
  };

  const reconcileChunksInPlace = (
    hostEl: HTMLElement,
    chunks: readonly LazyChunkRecord[],
    rows: readonly SettingRowSpec[],
    snap: SettingsSnapshot,
    compact: boolean,
  ): void => {
    const writable = snap.file.writable;
    const offline = isOfflineNow();
    const filePath = snap.file.path;
    for (const ch of chunks) {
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
        const host = oldEl?.parentNode ?? hostEl;
        const [nextEl] = insertRowsQuietly(host, [spec], snap, oldEl && oldEl.parentNode === host ? oldEl : null);
        oldEl?.remove();
        if (nextEl) ch.rowEls[localIdx] = nextEl;
        ch.rowMeta[localIdx] = makeRowMeta(spec, writable, offline, filePath);
      }
    }
  };

  const sameRowKeys = (a: readonly SettingRowSpec[] | null, b: readonly SettingRowSpec[]): boolean =>
    a !== null && a.length === b.length && a.every((r, i) => rowKey(r) === rowKey(b[i]!));

  const materializeChunk = (rec: LazySectionRecord, grp: LazyGroupRecord | null, chunk: LazyChunkRecord): void => {
    if (chunk.mounted || opts.signal.aborted) return;
    const ph = chunk.placeholder;
    unobserveLazy(ph);
    chunk.placeholder = null;
    chunk.mounted = true;
    const rows = grp ? grp.spec.rows : ensureSectionPart(rec).direct;
    const specs = rows.slice(chunk.start, chunk.end);
    const writable = rec.snap.file.writable;
    const offline = isOfflineNow();
    const filePath = rec.snap.file.path;
    const host = grp ? grp.disc.panel : rec.disc.panel;
    const before = ph && ph.parentNode === host ? ph : null;
    chunk.rowEls = insertRowsQuietly(host, specs, rec.snap, before);
    chunk.rowMeta = specs.map((s) => makeRowMeta(s, writable, offline, filePath));
    ph?.remove();
    if (!grp) syncSectionLazyState(rec);
  };

  const initGroupChunks = (
    rec: LazySectionRecord,
    grp: LazyGroupRecord,
    firstChunkSize: number,
    shouldMount: (chunkIdx: number, count: number, start: number, end: number) => boolean,
    compact: boolean,
    visible: boolean,
  ): void => {
    unobserveGroup(grp);
    const children: HTMLElement[] = [];
    const hiddenEnums: HTMLElement[] = [];
    const toObserve: Array<readonly [HTMLDivElement, LazyChunkRecord]> = [];
    withHydrating(() => {
      grp.chunks = buildChunks(
        rec, grp.spec.rows, `${rec.sec.title} ${grp.spec.title}`,
        firstChunkSize, shouldMount, compact, children, hiddenEnums, toObserve,
      );
      grp.disc.panel.replaceChildren(...children);
      for (const el of hiddenEnums) el.hidden = false;
    });
    grp.initialized = true;
    if (visible) {
      for (const [ph, ch] of toObserve) observeLazy(ph, { kind: 'chunk', rec, grp, chunk: ch });
    }
  };

  const syncGroupRecord = (
    rec: LazySectionRecord,
    spec: SettingGroupSpec,
    parentVisible: boolean,
    budget: EagerBudget,
    compact: boolean,
    reconcile: boolean,
  ): LazyGroupRecord => {
    let grp = rec.groups.get(spec.id);
    const isNew = !grp;
    if (!grp) {
      const el = doc.createElement('div');
      el.className = 'imp-wb-settings-grp';
      el.dataset['groupId'] = spec.id;
      const disc = createSettingsDisclosure(doc, {
        host: el,
        key: spec.key,
        level: 3,
        title: spec.title,
        onBeforeCollapse: anchorStickyCollapse,
        onToggle: (next) => {
          setDiscOpen(spec.key, next);
          const cur = rec.groups.get(spec.id);
          if (!cur) return;
          const cmp = isCompactViewport();
          const b: EagerBudget = { rem: next ? (cmp ? SETTINGS_EAGER_ROWS_COMPACT : SETTINGS_EAGER_ROWS_DESKTOP) : 0 };
          syncGroupRecord(rec, cur.spec, isSectionVisible(rec), b, cmp, false);
          if (pendingLazy.size === 0) cancelLazySchedules();
          measureSticky();
        },
        signal: opts.signal,
      });
      grp = { id: spec.id, key: spec.key, el, disc, spec, initialized: false, chunks: [] };
      rec.groups.set(spec.id, grp);
    }
    const prevRows = grp.spec.rows;
    grp.spec = spec;
    grp.disc.setTitle(spec.title);
    grp.disc.setCues({ count: spec.count, modified: spec.modified });
    const open = isDiscOpen(spec.key);
    const visible = parentVisible && open;
    grp.disc.setOpen(open);
    if (grp.initialized && reconcile) {
      if (sameRowKeys(prevRows, spec.rows)) {
        reconcileChunksInPlace(grp.disc.panel, grp.chunks, spec.rows, rec.snap, compact);
      } else {
        const ranges = grp.chunks.filter((c) => c.mounted).map((c) => [c.start, c.end] as const);
        const all = grp.chunks.every((c) => c.mounted);
        initGroupChunks(
          rec, grp, 0,
          (_i, _n, s, e) => all || ranges.some(([ms, me]) => s < me && e > ms),
          compact, visible,
        );
      }
    }
    if (!visible) {
      unobserveGroup(grp);
      return grp;
    }
    if (!grp.initialized) {
      const take = !reconcile || isNew ? Math.min(budget.rem, spec.rows.length) : 0;
      budget.rem -= take;
      const mountAll = take >= spec.rows.length;
      initGroupChunks(
        rec, grp, mountAll ? 0 : take,
        (idx) => mountAll || (take > 0 && idx === 0),
        compact, true,
      );
      return grp;
    }
    for (const ch of grp.chunks) {
      if (!ch.mounted && ch.placeholder && !observedTargets.has(ch.placeholder)) {
        observeLazy(ch.placeholder, { kind: 'chunk', rec, grp, chunk: ch });
      }
    }
    return grp;
  };

  const scPlat: KeyPlatform = opts.platform ?? detectPlatform();
  const scDecls = (): readonly WorkbenchPluginShortcutDecl[] => opts.pluginShortcuts?.peek() ?? DEFAULT_WORKBENCH_SHORTCUTS;
  const scPanel = makeEl(doc, 'div', 'imp-wb-sc', 'keyboard-shortcuts');
  const scFilter = doc.createElement('imp-input') as ImpInput;
  scFilter.type = 'search';
  scFilter.size = 'sm';
  scFilter.clearable = true;
  scFilter.placeholder = 'Filter shortcuts\u2026';
  scFilter.dataset['part'] = 'shortcuts-filter';
  scFilter.setAttribute('aria-label', 'Filter keyboard shortcuts');
  const scList = makeEl(doc, 'div', 'imp-wb-sc-list', 'shortcuts-list');
  scPanel.append(scFilter, scList);
  let scQuery = '', scInactiveOpen = false, scSwitching = false, scPressing = false, scValDirty = false, scGroupsCache: ScGroupModel[] = [], scValSeq = 0;
  let scJumpAc: AbortController | null = null;
  let scRec: {
    row: ScRowModel;
    strokes: string[];
    diag: ShortcutDiagnostic | null;
    swap: { readonly plugin: string; readonly command: string } | null;
    pending: Promise<boolean> | null;
    ac: AbortController;
    valAc: AbortController | null;
  } | null = null;
  const scJumpEls = new Map<string, HTMLButtonElement>();
  const scBtn = (cls: string, txt: string, label: string, dis: boolean, onClick: () => void): HTMLButtonElement => {
    const b = makeEl(doc, 'button', cls, undefined, txt);
    b.type = 'button';
    b.disabled = dis;
    if (label) b.setAttribute('aria-label', label);
    b.addEventListener('click', onClick);
    return b;
  };
  const scKbdOrTxt = (chords: readonly string[], host: HTMLElement): void => {
    if (!chords.length) {
      const u = makeEl(doc, 'span', 'imp-wb-sc-m', undefined, 'Unbound');
      u.title = SC_UNBOUND_NOTE;
      host.append(u);
      return;
    }
    defineKbd();
    for (const c of chords) {
      const k = doc.createElement('imp-kbd') as ImpKbd;
      k.platform = scPlat;
      k.chord = c;
      host.append(k);
    }
    host.append(makeEl(doc, 'span', 'imp-wb-sc-txt', undefined, chords.map((c) => formatChord(c, scPlat)).join(', ')));
  };
  const scRestoreOp = (r: ScRowModel): SettingsPatchOp =>
    r.hasUser && !containsRedactedPlaceholder(r.userVal)
      ? { op: 'set', path: r.leafPath, value: r.userVal }
      : { op: 'unset', path: r.leafPath };
  const scFindRow = (plugin: string, cmd: string): ScRowModel | undefined =>
    scGroupsCache.find((g) => g.plugin === plugin)?.rows.find((r) => r.command === cmd);
  const scFocusTrigger = (cmd: string): void => {
    const el = scList.querySelector<HTMLElement>(`[data-shortcut-record="${escAttr(cmd)}"]`);
    if (el?.isConnected) el.focus({ preventScroll: true });
  };
  const scFlushDeferred = (): void => {
    if (deferredRender && !opts.signal.aborted) {
      deferredRender = false;
      queueMicrotask(() => { if (!opts.signal.aborted) render(true); });
    }
  };
  scList.addEventListener('pointerdown', () => {
    scJumpAc?.abort(); scJumpAc = null;
    if (scPressing) return;
    scPressing = true;
    const pac = new AbortController();
    const done = (): void => {
      if (!scPressing) return;
      scPressing = false;
      pac.abort();
      if (scValDirty) {
        scValDirty = false;
        setTimeout(() => { if (!opts.signal.aborted && !scPressing && scRec && filteredSnap) renderShortcutsPanel(filteredSnap, false); }, 0);
      }
      scFlushDeferred();
    };
    const later = (): void => { setTimeout(done, 0); };
    opts.signal.addEventListener('abort', done, { once: true, signal: pac.signal });
    doc.addEventListener('click', done, { capture: true, once: true, signal: pac.signal });
    doc.addEventListener('pointerup', later, { capture: true, once: true, signal: pac.signal });
    doc.addEventListener('pointercancel', later, { capture: true, once: true, signal: pac.signal });
  }, { signal: opts.signal });
  const scStopRec = (restoreFocus = false, cleanDom = true): void => {
    const cur = scRec;
    if (!cur) return;
    scRec = null;
    scSwitching = false;
    scValDirty = false;
    cur.valAc?.abort();
    cur.ac.abort();
    if (cleanDom) {
      scList.querySelector('.imp-wb-sc-rec')?.remove();
      scList.querySelector(`[data-shortcut-record="${escAttr(cur.row.command)}"]`)?.setAttribute('aria-expanded', 'false');
    }
    if (restoreFocus) scFocusTrigger(cur.row.command);
    scFlushDeferred();
  };
  const scSwapOf = (d: ShortcutDiagnostic | null, row: ScRowModel): { plugin: string; command: string } | null => {
    if (!d || (d.code !== 'E_DUPLICATE_CHORD' && d.code !== 'W_USER_SHADOWED_DEFAULT')) return null;
    if (d.existingPlugin && d.existingCommand && d.existingCommand !== row.command) {
      return { plugin: d.existingPlugin, command: d.existingCommand };
    }
    if (d.plugin && d.command && d.command !== row.command) {
      return { plugin: d.plugin, command: d.command };
    }
    return null;
  };
  const scValidate = (chord: string): Promise<boolean> => {
    const cur = scRec, snap = queuedBaseSnapshot ?? opts.snapshot.peek();
    if (!cur || !chord || !snap) return Promise.resolve(false);
    cur.valAc?.abort();
    const vac = (cur.valAc = new AbortController()), seq = ++scValSeq, row = cur.row;
    const loc = validateBindings(
      [{ chord, command: row.command, ...(row.when ? { when: row.when } : {}), layer: 'user' }],
      { getDoor: () => row.door },
    )[0];
    const locDiag: ShortcutDiagnostic | null = loc ? { code: loc.code, severity: 'error', path: row.leafPath, message: `${loc.code}: ${loc.code === 'E_SACRED_SHORTCUT' ? `${formatChord(chord, scPlat)} is reserved by the browser.` : loc.code === 'E_BARE_ONE_WAY' ? 'One-way commands require a modifier or multi-stroke chord.' : loc.message}` } : null;
    cur.diag = locDiag;
    cur.swap = null;
    if (isOfflineNow()) {
      cur.pending = null;
      if (filteredSnap) renderShortcutsPanel(filteredSnap, true);
      return Promise.resolve(!cur.diag);
    }
    const p = new Promise<boolean>((resolve) => {
      const timer = setTimeout(() => {
        if (scRec !== cur || seq !== scValSeq || vac.signal.aborted) { resolve(false); return; }
        opts.api.patchSettings(
          snap.file.baseHash,
          [{ op: 'set', path: row.leafPath, value: chord }],
          { validateOnly: true, signal: vac.signal },
        ).then((res) => {
          if (scRec !== cur || seq !== scValSeq || vac.signal.aborted) { resolve(false); return; }
          cur.pending = null;
          if (!res.ok) {
            const d = res.diagnostics.find((x) => x.path === row.leafPath || x.shortcut?.command === row.command || x.shortcut?.existingCommand === row.command) ?? res.diagnostics[0];
            cur.diag = d?.shortcut ?? { code: d?.detailCode || d?.code || res.code, severity: 'error', path: row.leafPath, message: d?.message || res.error };
          } else {
            const w = (res.snapshot.warnings ?? []).find(
              (x) => x.code === 'W_USER_SHADOWED_DEFAULT' && x.command === row.command,
            ) ?? null;
            cur.diag = locDiag ?? w;
          }
          cur.swap = scSwapOf(cur.diag, row);
          if (scPressing) scValDirty = true; else if (filteredSnap) renderShortcutsPanel(filteredSnap, false);
          resolve(cur.diag?.severity !== 'error');
        }, () => {
          if (scRec !== cur || seq !== scValSeq || vac.signal.aborted) { resolve(false); return; }
          cur.pending = null;
          if (scPressing) scValDirty = true; else if (filteredSnap) renderShortcutsPanel(filteredSnap, false);
          resolve(cur.diag?.severity !== 'error');
        });
      }, 60);
      vac.signal.addEventListener('abort', () => { clearTimeout(timer); resolve(false); }, { once: true });
    });
    cur.pending = p;
    if (filteredSnap) renderShortcutsPanel(filteredSnap, true);
    return p;
  };
  const scCommitRec = async (swap = false): Promise<void> => {
    const cur = scRec;
    if (!cur || !cur.strokes.length) return;
    if (!swap && cur.diag?.severity === 'error') return;
    const chord = cur.strokes.join(' '), row = cur.row;
    const sw = swap ? cur.swap : null;
    if (swap && !sw) return;
    const ops: SettingsPatchOp[] = [{ op: 'set', path: row.leafPath, value: chord }];
    const undo: SettingsPatchOp[] = [scRestoreOp(row)];
    let label = `Updated ${row.title}`;
    if (sw) {
      const other = scFindRow(sw.plugin, sw.command);
      const opath = scLeafPath(sw.plugin, sw.command);
      ops.push({ op: 'set', path: opath, value: row.chords[0] ?? '' });
      undo.push(other ? scRestoreOp(other) : { op: 'unset', path: opath });
      label = `Swapped ${row.title} and ${other?.title || sw.command}`;
    }
    scStopRec(true, true);
    const ok = await commitOps(ops, { path: row.leafPath, restoreOps: undo, label }, row.leafPath);
    if (!ok && filteredSnap) renderShortcutsPanel(filteredSnap);
    if (!doc.activeElement || doc.activeElement === doc.body) scFocusTrigger(row.command);
  };
  const scStartRec = (row: ScRowModel): void => {
    scJumpAc?.abort(); scJumpAc = null;
    if (scRec?.row.command === row.command) { scStopRec(true); return; }
    scStopRec(false, false);
    const ac = new AbortController();
    opts.signal.addEventListener('abort', () => scStopRec(false, false), { once: true, signal: ac.signal });
    scRec = { row, strokes: [], diag: null, swap: null, pending: null, ac, valAc: null };
    const liveBox = (): HTMLElement | null => {
      const b = scList.querySelector<HTMLElement>('[data-part="shortcut-recorder"]');
      return b?.isConnected && !b.closest('[hidden]') ? b : null;
    };
    registerEscapePreemptor(() => {
      if (!scRec) return false;
      if (!liveBox()) { scStopRec(false); return false; }
      scStopRec(true);
      return true;
    }, ac.signal);
    const onKey = (ev: KeyboardEvent): void => {
      const cur = scRec;
      if (!cur || ev.isComposing || ev.keyCode === 229) return;
      const box = liveBox();
      if (!box) { scStopRec(false); return; }
      const rowEl = box.closest<HTMLElement>('.imp-wb-sc-row');
      const t = ev.target as Element | null;
      if (isPlainEscape(ev)) { ev.preventDefault(); ev.stopImmediatePropagation(); scStopRec(true); return; }
      if (t && rowEl?.contains(t) && t !== box && t.closest?.('button')) return;
      if (doc.activeElement !== box && t !== box) return;
      const plain = !ev.ctrlKey && !ev.metaKey && !ev.altKey;
      if (plain && ev.key === 'Tab') return;
      ev.preventDefault();
      ev.stopImmediatePropagation();
      if (ev.repeat) return;
      if (plain && !ev.shiftKey && ev.key === 'Enter') { void scCommitRec(false); return; }
      if (plain && !ev.shiftKey && ev.key === 'Backspace') {
        ++scValSeq; cur.valAc?.abort(); cur.strokes = []; cur.diag = null; cur.swap = null; cur.pending = null;
        if (filteredSnap) renderShortcutsPanel(filteredSnap, true);
        return;
      }
      const st = scEventToPortable(ev, scPlat);
      if (!st) return;
      cur.strokes = cur.strokes.length >= 4 || cur.diag?.code === 'E_SACRED_SHORTCUT' ? [st] : [...cur.strokes, st];
      void scValidate(cur.strokes.join(' '));
    };
    doc.addEventListener('keydown', onKey, { capture: true, signal: ac.signal });
    doc.addEventListener('pointerdown', (ev) => {
      const t = ev.target as Element | null;
      if (!t?.closest) return;
      if (t.closest('[data-shortcut-record]')) {
        scSwitching = true;
        const end = (): void => { setTimeout(() => { scSwitching = false; }, 0); };
        doc.addEventListener('pointerup', end, { capture: true, once: true, signal: ac.signal });
        doc.addEventListener('pointercancel', end, { capture: true, once: true, signal: ac.signal });
        return;
      }
      const rowEl = scList.querySelector('[data-part="shortcut-recorder"]')?.closest('.imp-wb-sc-row');
      if (!rowEl?.contains(t)) scStopRec(false);
    }, { capture: true, signal: ac.signal });
    if (filteredSnap) renderShortcutsPanel(filteredSnap, true);
  };
  const scGlobalQuery = (snap: SettingsSnapshot): string => {
    const raw = opts.query.peek().trim();
    if (!raw) return '';
    const q = splitSearchTagTokens(raw).rest.trim().toLowerCase();
    if (!q) return '';
    const sec = snap.sections.find((s) => s.id === SHORTCUTS_SECTION_ID);
    return sec && (sec.title.toLowerCase().includes(q) || sec.id.includes(q)) ? '' : q;
  };
  const renderShortcutsPanel = (snap: SettingsSnapshot, keepRecFocus = false): void => {
    const offline = isOfflineNow(), ro = offline || !snap.file.writable;
    if (ro && scRec) scStopRec(false, false);
    const groups = (scGroupsCache = buildShortcutGroups(snap, scDecls(), scPlat));
    const gq = scGlobalQuery(snap), lq = scQuery.trim().toLowerCase(), modOnly = opts.modifiedOnly.peek();
    const prevFocus = doc.activeElement, wasBox = prevFocus?.getAttribute?.('data-part') === 'shortcut-recorder';
    let focusSel = '';
    if (prevFocus && !wasBox && scList.contains(prevFocus)) {
      for (const a of ['data-shortcut-record', 'data-shortcut-unbind', 'data-shortcut-reset', 'data-shortcut-reset-plugin', 'data-shortcut-save', 'data-shortcut-swap', 'data-shortcut-cancel', 'data-disc-key']) {
        const v = prevFocus.getAttribute(a);
        if (v) { focusSel = `[${a}="${escAttr(v)}"]`; break; }
      }
    }
    const kids: HTMLElement[] = [];
    for (const g of groups) {
      const rows = g.rows.filter((r) => (!modOnly || r.modified) && scRowMatches(r, g.title, gq, scPlat) && scRowMatches(r, g.title, lq, scPlat));
      if (!rows.length) continue;
      const gEl = makeEl(doc, 'div', 'imp-wb-sc-grp');
      gEl.dataset['shortcutGroup'] = g.plugin;
      gEl.dataset['impStickySection'] = '1';
      gEl.tabIndex = -1;
      const gh = makeEl(doc, 'div', 'imp-wb-sc-gh imp-section-sticky-head');
      gh.dataset['impStickyHead'] = '1';
      gh.dataset['impStickyLabel'] = g.title;
      gh.append(makeEl(doc, 'span', 'imp-wb-sc-gt', undefined, `${g.title} (${rows.length})`));
      if (g.modified > 0) {
        const gDis = ro || Boolean(g.field?.locked);
        const rb = scBtn('imp-wb-sc-b', 'Reset', `Reset ${g.title} shortcuts`, gDis, () => {
          const p = SC_PLUGIN_PFX + g.plugin, prev = g.field?.userValue;
          void commitOps(
            [{ op: 'unset', path: p }],
            prev !== undefined && !containsRedactedPlaceholder(prev) ? { path: p, restoreOps: [{ op: 'set', path: p, value: prev }], label: `Reset ${g.title} shortcuts` } : undefined,
            p,
          );
        });
        rb.dataset['shortcutResetPlugin'] = g.plugin;
        gh.append(rb);
      }
      gEl.append(gh);
      for (const r of rows) {
        const dis = ro || r.locked, isRec = scRec?.row.command === r.command, unbound = !r.chords.length;
        const rowEl = makeEl(doc, 'div', 'imp-wb-sc-row');
        rowEl.dataset['shortcutCmd'] = r.command;
        rowEl.dataset['shortcutPlugin'] = r.plugin;
        rowEl.dataset['settingPath'] = r.leafPath;
        rowEl.dataset['modified'] = String(r.modified);
        rowEl.dataset['unbound'] = String(unbound);
        if (pendingFieldOps.has(r.leafPath) || pendingFieldOps.has(SC_PLUGIN_PFX + r.plugin)) rowEl.dataset['pending'] = 'true';
        const line = makeEl(doc, 'div', 'imp-wb-sc-line');
        const tEl = makeEl(doc, 'span', 'imp-wb-sc-title', undefined, r.title);
        tEl.title = [r.desc || r.title, r.command, r.when ? `when: ${r.when}` : '', unbound ? SC_UNBOUND_NOTE : ''].filter(Boolean).join(' \u00b7 ');
        const ctl = makeEl(doc, 'div', 'imp-wb-sc-ctl');
        const chordLbl = unbound ? 'Unbound' : r.chords.map((c) => formatChord(c, scPlat)).join(', ');
        const kb = scBtn('imp-wb-sc-b imp-wb-sc-key', '', `Change shortcut for ${r.title}: ${chordLbl}`, dis, () => scStartRec(r));
        kb.dataset['shortcutRecord'] = r.command;
        kb.setAttribute('aria-expanded', String(isRec));
        if (offline) kb.title = UNAVAILABLE_OFFLINE;
        scKbdOrTxt(r.chords, kb);
        ctl.append(kb);
        if (!unbound) {
          const ub = scBtn('imp-wb-sc-b', 'Unbind', `Unbind ${r.title}`, dis, () => {
            scStopRec(false, true); void commitOps([{ op: 'set', path: r.leafPath, value: '' }], { path: r.leafPath, restoreOps: [scRestoreOp(r)], label: `Unbound ${r.title} (${SC_UNBOUND_NOTE})` }, r.leafPath);
          });
          ub.dataset['shortcutUnbind'] = r.command;
          ub.title = `Unbind (${SC_UNBOUND_NOTE})`;
          ctl.append(ub);
        }
        if (r.modified) {
          const rb = scBtn('imp-wb-sc-b', 'Reset', `Reset ${r.title}`, dis, () => {
            const op: SettingsPatchOp = r.hasUser
              ? { op: 'unset', path: r.leafPath }
              : { op: 'set', path: r.leafPath, value: r.defChords.length <= 1 ? (r.defChords[0] ?? '') : r.defChords };
            scStopRec(false, true); void commitOps([op], { path: r.leafPath, restoreOps: [scRestoreOp(r)], label: `Reset ${r.title}` }, r.leafPath);
          });
          rb.dataset['shortcutReset'] = r.command;
          ctl.append(rb);
        }
        line.append(tEl, ctl);
        rowEl.append(line);
        if (isRec && scRec) {
          const cur = scRec, recEl = makeEl(doc, 'div', 'imp-wb-sc-rec');
          const box = makeEl(doc, 'div', 'imp-wb-sc-b imp-wb-sc-box', 'shortcut-recorder');
          box.tabIndex = 0;
          box.dataset['focusCapture'] = 'true';
          box.dataset['impEsc'] = 'true';
          box.dataset['chord'] = cur.strokes.join(' ');
          if (cur.pending) box.dataset['validating'] = 'true';
          box.setAttribute('role', 'textbox');
          box.setAttribute('aria-readonly', 'true');
          box.setAttribute('aria-label', `Press shortcut keys for ${r.title}`);
          if (cur.strokes.length) scKbdOrTxt([cur.strokes.join(' ')], box);
          else box.textContent = 'Press 1\u20134 keys \u00b7 Enter save \u00b7 Esc cancel';
          const acts = makeEl(doc, 'div', 'imp-wb-sc-ctl');
          const hasErr = cur.diag?.severity === 'error';
          const save = scBtn('imp-wb-sc-b', 'Save', `Save shortcut for ${r.title}`, !cur.strokes.length || hasErr, () => { void scCommitRec(false); });
          save.dataset['shortcutSave'] = r.command;
          acts.append(save);
          if (cur.swap) {
            const sw = scBtn('imp-wb-sc-b', 'Swap', `Swap shortcut with ${cur.swap.command}`, false, () => { void scCommitRec(true); });
            sw.dataset['shortcutSwap'] = cur.swap.command;
            acts.append(sw);
          }
          const cancel = scBtn('imp-wb-sc-b', 'Cancel', 'Cancel recording', false, () => scStopRec(true));
          cancel.dataset['shortcutCancel'] = r.command;
          acts.append(cancel);
          recEl.append(box, acts);
          if (cur.diag) {
            const msg = makeEl(doc, 'p', 'imp-wb-sc-msg', 'shortcut-diagnostic', cur.diag.message);
            msg.dataset['diagCode'] = cur.diag.code;
            msg.dataset['severity'] = cur.diag.severity;
            msg.setAttribute('role', hasErr ? 'alert' : 'status');
            recEl.append(msg);
          }
          rowEl.addEventListener('focusout', (ev) => {
            const rt = ev.relatedTarget as Node | null;
            if (!scSwitching && rt && !rowEl.contains(rt) && scRec === cur) scStopRec(false);
          });
          rowEl.append(recEl);
        } else {
          const err = fieldErrors.get(r.leafPath);
          if (err) {
            const msg = makeEl(doc, 'p', 'imp-wb-sc-msg', 'shortcut-diagnostic', err);
            msg.dataset['severity'] = 'error';
            msg.setAttribute('role', 'alert');
            rowEl.append(msg);
          }
        }
        gEl.append(rowEl);
      }
      kids.push(gEl);
    }
    const inact = (snap.inactiveShortcutOverrides ?? []).filter((x) => {
      const m = (q: string): boolean => !q || x.plugin.toLowerCase().includes(q) || Object.keys(x.overrides).some((k) => k.toLowerCase().includes(q));
      return m(gq) && m(lq);
    });
    if (inact.length) {
      const host = makeEl(doc, 'div', 'imp-wb-sc-inact', 'inactive-shortcuts');
      const total = inact.reduce((n, x) => n + Object.keys(x.overrides).length, 0);
      const disc = createSettingsDisclosure(doc, {
        host, key: 'sc:inactive', level: 3, title: 'Inactive plugin overrides',
        onBeforeCollapse: anchorStickyCollapse,
        onToggle: (next) => { scInactiveOpen = next; disc.setOpen(next); measureSticky(); },
      });
      disc.setCues({ count: total, modified: total });
      disc.setOpen(scInactiveOpen);
      for (const x of inact) {
        const gEl = makeEl(doc, 'div', 'imp-wb-sc-grp');
        gEl.dataset['inactiveShortcutGroup'] = x.plugin;
        gEl.dataset['impStickySection'] = '1';
        gEl.tabIndex = -1;
        const gh = makeEl(doc, 'div', 'imp-wb-sc-gh imp-section-sticky-head');
        gh.dataset['impStickyHead'] = '1';
        gh.dataset['impStickyLabel'] = scTitleCase(x.plugin);
        gh.append(makeEl(doc, 'span', 'imp-wb-sc-gt', undefined, `${scTitleCase(x.plugin)} \u00b7 ${x.reason === 'disabled' ? 'Disabled' : 'Not installed'}`));
        const rb = scBtn('imp-wb-sc-b', 'Reset', `Clear ${x.plugin} shortcut overrides`, ro, () => {
          void commitOps([{ op: 'unset', path: x.path }], undefined, x.path);
        });
        rb.dataset['shortcutResetPlugin'] = x.plugin;
        gh.append(rb);
        gEl.append(gh);
        for (const [cmd, val] of Object.entries(x.overrides)) {
          const line = makeEl(doc, 'div', 'imp-wb-sc-line');
          line.dataset['inactiveShortcutCmd'] = cmd;
          line.append(
            makeEl(doc, 'span', 'imp-wb-sc-title', undefined, cmd),
            makeEl(doc, 'span', 'imp-wb-sc-m', undefined, scFmtRaw(val, scPlat)),
          );
          gEl.append(line);
        }
        disc.panel.append(gEl);
      }
      kids.push(host);
    }
    if (!kids.length) kids.push(makeEl(doc, 'p', 'imp-wb-sc-m', 'shortcuts-empty', 'No matching shortcuts.'));
    scList.replaceChildren(...kids);
    if (scRec && (keepRecFocus || wasBox)) {
      const box = scList.querySelector<HTMLElement>('[data-part="shortcut-recorder"]');
      box?.focus({ preventScroll: true });
      if (box) ensureBelowSticky(box);
    } else if (focusSel) {
      scList.querySelector<HTMLElement>(focusSel)?.focus({ preventScroll: true });
    }
    if (!inSettingsRender && !page.hidden) measureSticky();
  };
  scFilter.addEventListener('imp-input', () => {
    scQuery = scFilter.value;
    if (filteredSnap) renderShortcutsPanel(filteredSnap);
  }, { signal: opts.signal });
  const scJumpTo = (plugin: string, command?: string): void => {
    const clearedQ = Boolean(scQuery); if (clearedQ) { scQuery = ''; scFilter.value = ''; }
    const clearFilters = (): void => {
      if (opts.query.peek()) opts.setQuery('');
      if (opts.modifiedOnly.peek()) opts.setModifiedOnly(false);
      if (opts.section.peek()) opts.setSection?.(SHORTCUTS_SECTION_ID);
      render();
    };
    if (!filteredNodes.has(SHORTCUTS_SECTION_ID)) clearFilters();
    materializeSection(SHORTCUTS_SECTION_ID);
    const snap = filteredSnap;
    const isInact = Boolean(snap?.inactiveShortcutOverrides?.some((x) => x.plugin === plugin));
    if ((isInact && !scInactiveOpen) || clearedQ) { if (isInact) scInactiveOpen = true; if (snap) renderShortcutsPanel(snap); }
    const sel = command
      ? `[data-shortcut-record="${escAttr(command)}"]`
      : `[data-shortcut-group="${escAttr(plugin)}"], [data-inactive-shortcut-group="${escAttr(plugin)}"]`;
    let tgt = scList.querySelector<HTMLElement>(sel);
    if (!tgt && (opts.query.peek() || opts.modifiedOnly.peek())) {
      clearFilters();
      materializeSection(SHORTCUTS_SECTION_ID);
      if (isInact) { scInactiveOpen = true; if (filteredSnap) renderShortcutsPanel(filteredSnap); }
      tgt = scList.querySelector<HTMLElement>(sel);
    }
    const el = tgt ?? scPanel;
    scJumpAc?.abort();
    const jac = (scJumpAc = new AbortController());
    opts.signal.addEventListener('abort', () => jac.abort(), { once: true, signal: jac.signal });
    revealSearchTargetLazy(el, {
      boundary: page,
      focusTarget: el,
      label: command || `${scTitleCase(plugin)} shortcuts`,
      signal: jac.signal,
    }, () => scheduleRevealStickyClearance(el));
  };
  const scJumpForSection = (sec: SettingsSectionView, snap: SettingsSnapshot): HTMLButtonElement | null => {
    if (sec.id === SHORTCUTS_SECTION_ID) return null;
    const p = sec.id.startsWith('plugins.') && !sec.id.includes('.', 8) ? sec.id.slice(8) : (sec.plugin && !sec.id.includes('.') ? sec.plugin : '');
    if (!p) return null;
    const g = scGroupsCache.find((x) => x.plugin === p);
    const inact = snap.inactiveShortcutOverrides?.find((x) => x.plugin === p);
    const n = g ? g.rows.length : (inact ? Object.keys(inact.overrides).length : 0);
    if (!n) return null;
    let b = scJumpEls.get(sec.id);
    if (!b) {
      b = scBtn('imp-wb-sc-b imp-wb-sc-jump', '', '', false, () => scJumpTo(p));
      b.dataset['shortcutJump'] = p;
      scJumpEls.set(sec.id, b);
    }
    setTextIfChanged(b, `Keyboard shortcuts (${n})`);
    return b;
  };

  const syncSectionTail = (
    rec: LazySectionRecord,
    part: SectionPartition,
    visible: boolean,
    budget: EagerBudget,
    compact: boolean,
    reconcile: boolean,
    out: HTMLElement[],
  ): void => {
    const keepGrp = new Set<string>();
    if (rec.id === SHORTCUTS_SECTION_ID) {
      renderShortcutsPanel(rec.snap);
      out.push(scPanel);
    } else {
      const jl = scJumpForSection(rec.sec, rec.snap);
      if (jl) out.push(jl);
    }
    for (const gs of part.groups) {
      keepGrp.add(gs.id);
      out.push(syncGroupRecord(rec, gs, visible, budget, compact, reconcile).el);
    }
    for (const [gid, g] of [...rec.groups]) {
      if (!keepGrp.has(gid)) { unobserveGroup(g); rec.groups.delete(gid); }
    }
    const nextChildIds: string[] = [];
    for (const chNode of rec.node.children) {
      nextChildIds.push(chNode.sec.id);
      out.push(syncSectionNode(chNode, rec.snap, rec.modOnly, 3, visible, budget, compact, reconcile).el);
    }
    rec.childIds = nextChildIds;
  };

  const expandSectionShell = (
    rec: LazySectionRecord,
    firstChunkSize: number,
    shouldMount: (chunkIdx: number, count: number, start: number, end: number) => boolean,
    compact: boolean,
    visible = true,
    budget: EagerBudget = { rem: 0 },
  ): void => {
    unobserveLazy(rec.disc.panel);
    for (const ch of rec.chunks) unobserveLazy(ch.placeholder);
    rec.disc.panel.removeAttribute('tabindex');
    rec.disc.panel.removeAttribute('aria-label');
    const part = ensureSectionPart(rec);
    const children: HTMLElement[] = [];
    if (rec.sec.description) {
      const p = doc.createElement('p');
      p.className = 'imp-wb-settings-sec-desc';
      p.textContent = rec.sec.description;
      rec.descEl = p;
      children.push(p);
    } else {
      rec.descEl = null;
    }
    const hiddenEnums: HTMLElement[] = [];
    const toObserve: Array<readonly [HTMLDivElement, LazyChunkRecord]> = [];
    withHydrating(() => {
      rec.chunks = buildChunks(
        rec, part.direct, rec.sec.title, firstChunkSize, shouldMount,
        compact, children, hiddenEnums, toObserve,
      );
      syncSectionTail(rec, part, visible, budget, compact, true, children);
      rec.disc.panel.replaceChildren(...children);
      for (const el of hiddenEnums) el.hidden = false;
    });
    syncSectionLazyState(rec);
    if (visible) {
      for (const [ph, ch] of toObserve) {
        observeLazy(ph, { kind: 'chunk', rec, grp: null, chunk: ch });
      }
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
        if (rec.state !== 'deferred' || sectionRecords.get(rec.id) !== rec || !isSectionVisible(rec)) continue;
        expandSectionShell(
          rec,
          0,
          (idx, count) => (item.fromBottom ? idx === count - 1 : idx === 0),
          compact,
        );
        mountedAny = true;
      } else if (item.target.kind === 'chunk') {
        const { rec, grp, chunk } = item.target;
        if (chunk.mounted || sectionRecords.get(rec.id) !== rec || !isSectionVisible(rec)) continue;
        if (grp && (!grp.disc.isOpen() || rec.groups.get(grp.id) !== grp)) continue;
        materializeChunk(rec, grp, chunk);
        mountedAny = true;
      }
    }
    if (mountedAny) measureSticky();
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
    filteredNodes.clear();
    filteredSnap = null;
    hasRenderedSections = false;
  };

  // Delegate pointer/focus materialization once on `content` instead of attaching per-shell listeners.
  content.addEventListener('pointerdown', (ev: Event) => {
    if (opts.signal.aborted) return;
    let cur = ev.target as Node | null;
    while (cur && cur !== content) {
      const target = observedTargets.get(cur as Element);
      if (target) {
        if (target.kind === 'sec' && target.rec.state === 'deferred' && isSectionVisible(target.rec)) {
          expandSectionShell(target.rec, 0, (idx) => idx === 0, isCompactViewport());
          measureSticky();
        } else if (target.kind === 'chunk' && !target.chunk.mounted && isSectionVisible(target.rec)) {
          materializeChunk(target.rec, target.grp, target.chunk);
          measureSticky();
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
    const fromKb = isKeyboardFocus(el);
    const target = observedTargets.get(el);
    if (!target) {
      if (fromKb && !el.closest?.('[data-imp-sticky-head]') && typeof el.getBoundingClientRect === 'function') {
        ensureFocusVisible(el);
      }
      return;
    }
    if (target.kind === 'sec' && target.rec.state === 'deferred' && isSectionVisible(target.rec)) {
      const backward = isBackwardFocus(el, ev);
      expandSectionShell(
        target.rec,
        0,
        (idx, count) => (backward ? idx === count - 1 : idx === 0),
        isCompactViewport(),
      );
      const targetChunk = backward ? target.rec.chunks[target.rec.chunks.length - 1] : target.rec.chunks[0];
      const next = (targetChunk ? findChunkFocusable(targetChunk.rowEls, backward) : null)
        ?? findChunkFocusable([target.rec.disc.panel], backward);
      measureSticky();
      next?.focus();
      if (fromKb && next && typeof next.getBoundingClientRect === 'function') ensureFocusVisible(next);
    } else if (target.kind === 'chunk' && !target.chunk.mounted && isSectionVisible(target.rec)) {
      const backward = isBackwardFocus(el, ev);
      materializeChunk(target.rec, target.grp, target.chunk);
      measureSticky();
      const next = findChunkFocusable(target.chunk.rowEls, backward);
      next?.focus();
      if (fromKb && next && typeof next.getBoundingClientRect === 'function') ensureFocusVisible(next);
    }
  }, { signal: opts.signal });

  const hasOpenDeferredInCat = (cat: LazyCategoryRecord): boolean => {
    for (const id of cat.sectionIds) {
      const rec = sectionRecords.get(id);
      if (rec && rec.disc.isOpen() && rec.state !== 'mounted') return true;
    }
    return false;
  };

  const syncCategoryObserve = (cat: LazyCategoryRecord, compact: boolean): void => {
    const rowH = discRowPx(compact);
    let est = rowH;
    if (cat.disc.isOpen()) {
      for (const r of cat.roots) {
        est += sectionRecords.get(r.sec.id)?.estPx ?? rowH;
      }
    }
    if (cat.estPx !== est) {
      cat.estPx = est;
      cat.el.style.setProperty('--_cat-est', `${est}px`);
    }
    syncCategoryLazyState(cat);
    const needCatIo = cat.disc.isOpen() && cat.el.dataset['lazy'] !== 'mounted' && hasOpenDeferredInCat(cat);
    if (needCatIo) {
      cat.el.dataset['openDef'] = '1';
      if (!observedTargets.has(cat.el)) observeLazy(cat.el, { kind: 'cat', cat });
    } else {
      delete cat.el.dataset['openDef'];
      delete cat.el.dataset['near'];
      unobserveLazy(cat.el);
    }
  };

  function syncSectionNode(
    node: SettingsSectionNode,
    snap: SettingsSnapshot,
    modOnly: boolean,
    level: 2 | 3,
    parentVisible: boolean,
    budget: EagerBudget,
    compact: boolean,
    reconcile: boolean,
  ): LazySectionRecord {
    const sec = node.sec;
    const key = `sec:${sec.id}`;
    let rec = sectionRecords.get(sec.id);
    if (rec && (rec.category !== sec.category || rec.el.dataset['discLevel'] !== String(level))) {
      unobserveSectionTree(rec);
      rec = undefined;
    }
    const isNew = !rec;
    if (!rec) {
      const secEl = doc.createElement('div');
      secEl.className = 'imp-wb-settings-sec';
      secEl.dataset['sectionId'] = sec.id;
      secEl.dataset['lazy'] = 'deferred';
      const disc = createSettingsDisclosure(doc, {
        host: secEl,
        key,
        level,
        title: sec.title,
        onBeforeCollapse: anchorStickyCollapse,
        onToggle: (next) => {
          setDiscOpen(key, next);
          const cur = sectionRecords.get(sec.id);
          if (!cur) return;
          const cmp = isCompactViewport();
          const cat = categoryRecords.get(cur.category);
          const parentOpen = cur.node.parentId
            ? Boolean(sectionRecords.get(cur.node.parentId) && isSectionVisible(sectionRecords.get(cur.node.parentId)!))
            : Boolean(cat?.disc.isOpen());
          const b: EagerBudget = { rem: next ? (cmp ? SETTINGS_EAGER_ROWS_COMPACT : SETTINGS_EAGER_ROWS_DESKTOP) : 0 };
          syncSectionNode(cur.node, cur.snap, cur.modOnly, level, parentOpen, b, cmp, false);
          if (cat) syncCategoryObserve(cat, cmp);
          if (pendingLazy.size === 0) cancelLazySchedules();
          measureSticky();
        },
        signal: opts.signal,
      });
      rec = {
        id: sec.id,
        key,
        category: sec.category,
        el: secEl,
        disc,
        node,
        sec,
        snap,
        modOnly,
        part: null,
        estPx: 0,
        state: 'deferred',
        descEl: null,
        chunks: [],
        groups: new Map(),
        childIds: [],
      };
      sectionRecords.set(sec.id, rec);
    }

    const prevPart = rec.part;
    rec.node = node;
    rec.sec = sec;
    rec.snap = snap;
    rec.modOnly = modOnly;
    if (reconcile) rec.part = null;

    const open = isDiscOpen(key);
    const visible = parentVisible && open;
    rec.disc.setOpen(open);
    const estPx = open ? estimateNodePx(node, snap, modOnly, compact) : discRowPx(compact);
    if (rec.estPx !== estPx) {
      rec.estPx = estPx;
      rec.el.style.setProperty('--_sec-est', `${estPx}px`);
    }
    syncSectionHead(rec);

    if (rec.state === 'deferred') {
      if (!visible) {
        rec.disc.panel.removeAttribute('tabindex');
        unobserveLazy(rec.disc.panel);
        return rec;
      }
      if ((!reconcile || isNew) && (budget.rem > 0 || node.ownFields === 0)) {
        const part = ensureSectionPart(rec);
        const take = Math.min(budget.rem, part.direct.length);
        budget.rem -= take;
        const mountAll = take >= part.direct.length;
        expandSectionShell(
          rec,
          mountAll ? 0 : take,
          (idx) => mountAll || (take > 0 && idx === 0),
          compact,
          true,
          budget,
        );
        return rec;
      }
      rec.disc.panel.setAttribute('tabindex', '0');
      if (!observedTargets.has(rec.disc.panel)) {
        observeLazy(rec.disc.panel, { kind: 'sec', rec });
      }
      return rec;
    }

    const part = ensureSectionPart(rec);
    if (reconcile) {
      if (visible) budget.rem = Math.max(0, budget.rem - part.direct.length);
      if (!sameRowKeys(prevPart?.direct ?? null, part.direct)) {
        const wasMounted = rec.state === 'mounted';
        const mountedRanges = rec.chunks.filter((c) => c.mounted).map((c) => [c.start, c.end] as const);
        expandSectionShell(
          rec,
          0,
          (_idx, _count, start, end) =>
            wasMounted || mountedRanges.some(([ms, me]) => start < me && end > ms),
          compact,
          visible,
          budget,
        );
        return rec;
      }
      reconcileChunksInPlace(rec.disc.panel, rec.chunks, part.direct, snap, compact);
      const desired: HTMLElement[] = [];
      if (rec.descEl) desired.push(rec.descEl);
      for (const ch of rec.chunks) {
        if (ch.mounted) desired.push(...ch.rowEls);
        else if (ch.placeholder) desired.push(ch.placeholder);
      }
      syncSectionTail(rec, part, visible, budget, compact, true, desired);
      reconcileDisclosureChildren(rec.disc.panel, desired, doc);
    } else if (visible) {
      for (const gs of part.groups) syncGroupRecord(rec, gs, true, budget, compact, false);
      for (const chNode of node.children) {
        syncSectionNode(chNode, snap, modOnly, 3, true, budget, compact, false);
      }
    }

    if (!visible) {
      unobserveSectionTree(rec);
      return rec;
    }
    for (const ch of rec.chunks) {
      if (!ch.mounted && ch.placeholder && !observedTargets.has(ch.placeholder)) {
        observeLazy(ch.placeholder, { kind: 'chunk', rec, grp: null, chunk: ch });
      }
    }
    return rec;
  }

  const syncCategoryChildren = (
    cat: LazyCategoryRecord,
    budget: EagerBudget,
    compact: boolean,
    reconcile: boolean,
  ): void => {
    const open = isDiscOpen(cat.key);
    cat.disc.setOpen(open);
    if (!open && !cat.childrenMounted) {
      syncCategoryObserve(cat, compact);
      return;
    }
    if (!open && !reconcile) {
      for (const r of cat.roots) {
        const rec = sectionRecords.get(r.sec.id);
        if (rec) unobserveSectionTree(rec);
      }
      syncCategoryObserve(cat, compact);
      return;
    }
    const desired = cat.roots.map((r) =>
      syncSectionNode(r, cat.snap, cat.modOnly, 2, open, budget, compact, reconcile).el,
    );
    if (!cat.childrenMounted) {
      cat.childrenMounted = true;
      cat.disc.panel.replaceChildren(...desired);
    } else if (reconcile) {
      reconcileDisclosureChildren(cat.disc.panel, desired, doc);
    }
    syncCategoryObserve(cat, compact);
  };

  const createCategoryRecord = (
    id: SettingsCategoryId,
    title: string,
    snap: SettingsSnapshot,
    modOnly: boolean,
  ): LazyCategoryRecord => {
    const catEl = doc.createElement('section');
    catEl.className = 'imp-wb-settings-cat';
    catEl.dataset['category'] = id;
    const key = `cat:${id}`;
    const disc = createSettingsDisclosure(doc, {
      host: catEl,
      key,
      level: 1,
      title,
      onBeforeCollapse: anchorStickyCollapse,
      onToggle: (next) => {
        setDiscOpen(key, next);
        const cur = categoryRecords.get(id);
        if (!cur) return;
        const cmp = isCompactViewport();
        const rem = next && !cur.childrenMounted
          ? (cmp ? SETTINGS_EAGER_ROWS_COMPACT : SETTINGS_EAGER_ROWS_DESKTOP)
          : 0;
        syncCategoryChildren(cur, { rem }, cmp, false);
        if (pendingLazy.size === 0) cancelLazySchedules();
        measureSticky();
      },
      signal: opts.signal,
    });
    observeStickyHead(disc.head);
    return {
      id, key, el: catEl, disc, roots: [], sectionIds: [],
      snap, modOnly, childrenMounted: false, estPx: 0,
    };
  };

  const openSectionChain = (sectionId: string, compact: boolean): LazySectionRecord | null => {
    const target = filteredNodes.get(sectionId);
    if (!target) return null;
    const cat = categoryRecords.get(target.sec.category);
    if (!cat) return null;
    const chain: SettingsSectionNode[] = [];
    let cur: SettingsSectionNode | undefined = target;
    while (cur) {
      chain.push(cur);
      cur = cur.parentId ? filteredNodes.get(cur.parentId) : undefined;
    }
    chain.reverse();
    setDiscOpen(cat.key, true);
    syncCategoryChildren(cat, { rem: 0 }, compact, false);
    for (let i = 0; i < chain.length - 1; i++) {
      const anc = chain[i]!;
      setDiscOpen(`sec:${anc.sec.id}`, true);
      const rec = syncSectionNode(anc, cat.snap, cat.modOnly, i === 0 ? 2 : 3, true, { rem: 0 }, compact, false);
      if (rec.state === 'deferred') {
        expandSectionShell(rec, 0, (idx) => idx === 0, compact, true, { rem: 0 });
      }
    }
    setDiscOpen(`sec:${target.sec.id}`, true);
    const rec = syncSectionNode(
      target, cat.snap, cat.modOnly, chain.length === 1 ? 2 : 3, true, { rem: 0 }, compact, false,
    );
    syncCategoryObserve(cat, compact);
    return rec;
  };

  const materializeSection = (sectionId: string): boolean => {
    if (opts.signal.aborted) return false;
    const compact = isCompactViewport();
    const rec = openSectionChain(sectionId, compact);
    if (!rec) return false;
    if (rec.state === 'deferred') {
      expandSectionShell(rec, 0, () => true, compact, true, { rem: 0 });
    } else {
      for (const ch of rec.chunks) {
        if (!ch.mounted) materializeChunk(rec, null, ch);
      }
    }
    for (const grp of rec.groups.values()) {
      setDiscOpen(grp.key, true);
      grp.disc.setOpen(true);
      if (!grp.initialized) {
        initGroupChunks(rec, grp, 0, () => true, compact, true);
      } else {
        for (const ch of grp.chunks) {
          if (!ch.mounted) materializeChunk(rec, grp, ch);
        }
      }
    }
    return true;
  };

  const materializeCategory = (categoryId: SettingsCategoryId): number => {
    const cat = categoryRecords.get(categoryId);
    if (!cat || opts.signal.aborted) return 0;
    let completed = 0;
    for (const id of cat.sectionIds) {
      const rec = sectionRecords.get(id);
      const wasDone = rec?.state === 'mounted' &&
        [...rec.groups.values()].every((g) => g.initialized && g.chunks.every((c) => c.mounted));
      if (!wasDone && materializeSection(id)) completed++;
    }
    return completed;
  };

  const findNodeForPath = (path: string): SettingsSectionNode | null => {
    const snap = filteredSnap;
    if (!snap) return null;
    if (path.startsWith(SC_PLUGIN_PFX) || (path.startsWith(`${SHORTCUTS_SECTION_ID}.`) && !SC_OPT_PATHS.has(path))) {
      return filteredNodes.get(SHORTCUTS_SECTION_ID) ?? null;
    }
    const isLogo = LOGO_SETTING_PATHS.has(path);
    for (const node of filteredNodes.values()) {
      const { sec } = node;
      if (sec.enabledField && (!filteredModOnly || sec.enabledField.modified) && sec.enabledField.path === path) {
        return node;
      }
      for (const f of sec.fields) {
        if (f.path === path) return node;
        if (
          isLogo &&
          LOGO_SETTING_PATHS.has(f.path) &&
          findSettingField(snap, LOGO_FG_PATH) &&
          findSettingField(snap, LOGO_BG_PATH)
        ) {
          return node;
        }
      }
    }
    return null;
  };

  const ensureFieldMaterialized = (path: string): LazySectionRecord | null => {
    if (opts.signal.aborted) return null;
    const node = findNodeForPath(path);
    if (!node) return null;
    const compact = isCompactViewport();
    const rec = openSectionChain(node.sec.id, compact);
    if (!rec) return null;
    const cat = categoryRecords.get(rec.category);
    if (cat) cat.el.dataset['near'] = 'true';
    const part = ensureSectionPart(rec);
    const rowIdx = part.direct.findIndex((r) => r.paths.includes(path));
    if (rowIdx >= 0) {
      if (rec.state === 'deferred') {
        expandSectionShell(rec, 0, (_i, _n, s, e) => rowIdx >= s && rowIdx < e, compact, true, { rem: 0 });
      } else {
        const chunk = rec.chunks.find((c) => rowIdx >= c.start && rowIdx < c.end);
        if (chunk && !chunk.mounted) materializeChunk(rec, null, chunk);
      }
      return rec;
    }
    const gs = part.groups.find((g) => g.rows.some((r) => r.paths.includes(path)));
    if (!gs) { if (rec.state === 'deferred') expandSectionShell(rec, 0, () => true, compact, true, { rem: 0 }); return rec; }
    const gIdx = gs.rows.findIndex((r) => r.paths.includes(path));
    if (rec.state === 'deferred') {
      expandSectionShell(rec, 0, () => false, compact, true, { rem: 0 });
    }
    const grp = rec.groups.get(gs.id);
    if (!grp) return rec;
    setDiscOpen(grp.key, true);
    grp.disc.setOpen(true);
    if (!grp.initialized) {
      initGroupChunks(rec, grp, 0, (_i, _n, s, e) => gIdx >= s && gIdx < e, compact, true);
    } else {
      const chunk = grp.chunks.find((c) => gIdx >= c.start && gIdx < c.end);
      if (chunk && !chunk.mounted) materializeChunk(rec, grp, chunk);
      for (const ch of grp.chunks) {
        if (!ch.mounted && ch.placeholder && !observedTargets.has(ch.placeholder)) {
          observeLazy(ch.placeholder, { kind: 'chunk', rec, grp, chunk: ch });
        }
      }
    }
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
    syncFilterScope();
    renderDevices(false);
    syncPermissions();
    syncSpaces();
    syncCloud();
    renderNavigation();
    renderNotifications();
    renderOfflineShell();
    renderConfigNotices(snap);
    inSettingsRender = true;
    try { syncVersions(); syncProviders(); } finally { inSettingsRender = false; }

    const showEmptyWorkbench =
      Boolean(opts.emptyWorkbench?.peek()) && !q && !modOnly && !secFilter;
    if (showEmptyWorkbench) ensureEmptyWorkbenchNotice();
    emptyWorkbenchNotice.hidden = !showEmptyWorkbench;

    if (!snap) {
      lastFilteredCount = -1;
      const isOffline = opts.offline?.peek() === true || opts.syncPhase?.peek() === 'offline';
      const showCard = Boolean(loadError) || isOffline;
      if (showCard) {
        clearLoadingReveal();
        loadingSince = null;
        loadingEl.hidden = true;
        filePathEl.textContent = isOffline ? 'Offline' : 'Unable to load settings';
        filePathEl.removeAttribute('title');
      } else {
        loadingEl.dataset['pending'] = '1';
        loadingSince ??= performance.now();
        const elapsed = performance.now() - loadingSince;
        if (elapsed >= LOADING_DELAY_MS) loadingRevealed = true;
        if (loadingRevealed) {
          ensureLoadingSkeletons();
          loadingEl.hidden = false;
          filePathEl.textContent = 'Loading settings\u2026';
          filePathEl.removeAttribute('title');
        } else {
          loadingEl.hidden = true;
          filePathEl.textContent = '';
          filePathEl.removeAttribute('title');
          if (loadingRevealTimer === null && !opts.signal.aborted) {
            const waitMs = Math.max(0, Math.ceil(LOADING_DELAY_MS - elapsed));
            loadingRevealTimer = setTimeout(() => {
              loadingRevealTimer = null;
              if (opts.signal.aborted) return;
              if (projectSettingsSnapshot(queuedBaseSnapshot ?? opts.snapshot.peek()) !== null) return;
              if (loadError || opts.offline?.peek() === true || opts.syncPhase?.peek() === 'offline') return;
              loadingRevealed = true;
              ensureLoadingSkeletons();
              loadingEl.hidden = false;
              filePathEl.textContent = 'Loading settings\u2026';
              filePathEl.removeAttribute('title');
            }, waitMs);
          }
        }
      }
      fileOverridesEl.hidden = true;
      conflictBanner.hidden = true;
      restartBanner.hidden = true;
      content.hidden = !showCard;
      if (showCard) content.dataset['empty'] = 'true';
      else delete content.dataset['empty'];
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

    clearLoadingReveal();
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
    }
    loadingSince = null;

    const modCount = countModifiedFields(snap);
    modBtnLabel.data = `Modified (${modCount})`;
    const fullPath = snap.file.path || 'config.toml';
    modBtn.title = `Show only modified fields in ${fullPath}`;
    filePathEl.textContent = formatSettingsPath(fullPath);
    filePathEl.title = fullPath;
    fileOverridesEl.textContent = '';
    fileOverridesEl.hidden = true;

    const makeJumpBtn = (path: string): HTMLButtonElement => {
      const b = doc.createElement('button');
      b.type = 'button';
      b.className = 'imp-wb-setting-key';
      b.dataset['action'] = 'jump-setting';
      b.dataset['jumpPath'] = path;
      b.textContent = path;
      b.addEventListener('click', () => { focusField(path); });
      return b;
    };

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
      for (const p of new Set(cs.pendingOps.map((o) => o.path))) {
        if (findSettingField(snap, p)) act.append(makeJumpBtn(p));
      }
      conflictSlot.replaceChildren(msg, act);
    } else {
      conflictBanner.hidden = true;
      conflictSlot.replaceChildren();
    }

    if (snap.pendingRestartKeys.length > 0) {
      ensureRestartBanner();
      restartBanner.hidden = false;
      const wrap = doc.createElement('div');
      wrap.className = 'imp-wb-settings-banner-body';
      const msg = doc.createElement('span');
      msg.append(doc.createTextNode('Pending changes: '));
      snap.pendingRestartKeys.forEach((key, i) => {
        if (i > 0) msg.append(doc.createTextNode(', '));
        msg.append(makeJumpBtn(key));
      });
      wrap.append(msg);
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
        btn.addEventListener('imp-action', () => {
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
        wrap.append(act);
      }
      restartSlot.replaceChildren(wrap);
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
    if (deferFocusedInput && filtersUnchanged && (scRec || scPressing) && scPanel.isConnected && !scPanel.closest?.('[hidden]')) {
      deferredRender = true;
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

    scGroupsCache = buildShortcutGroups(snap, scDecls(), scPlat);
    const scRawSec = snap.sections.find((s) => s.id === SHORTCUTS_SECTION_ID);
    const filteredList = [...filterSettingsSections(stripRawShortcutSections(snap.sections), q, modOnly, secFilter)];
    if (scRawSec && !filteredList.some((s) => s.id === SHORTCUTS_SECTION_ID)) {
      const sk = secFilter.trim().toLowerCase();
      const secOk = !sk || sk === SHORTCUTS_SECTION_ID || sk === PLUGIN_SHORTCUTS_SECTION_ID || sk === scRawSec.category;
      const gq = scGlobalQuery(snap);
      const hasSc = scGroupsCache.some((g) => g.rows.some((r) => (!modOnly || r.modified) && scRowMatches(r, g.title, gq, scPlat)))
        || (snap.inactiveShortcutOverrides ?? []).some((x) => !gq || x.plugin.toLowerCase().includes(gq) || Object.keys(x.overrides).some((k) => k.toLowerCase().includes(gq)));
      if (secOk && hasSc && splitSearchTagTokens(q).tags.length === 0) {
        filteredList.push({ ...scRawSec, fields: [] });
        filteredList.sort((a, b) => a.order - b.order || compareSectionId(a.id, b.id));
      }
    }
    const filtered: readonly SettingsSectionView[] = filteredList;
    lastFilteredCount = filtered.length;
    if (filtered.length === 0) {
      clearLazySections();
      invalidatedPaths.clear();
      content.replaceChildren();
      if (isDevicesSectionVisible() || !permissionsSection.hidden || !spacesSection.hidden || !cloudSection.hidden || !versionsSection.hidden || !providersSection.hidden || (navigationSection !== null && !navigationSection.hidden) || (notificationsSection !== null && !notificationsSection.hidden) || (offlineShellSection !== null && !offlineShellSection.hidden) || !noticesSection.hidden) {
        content.hidden = true;
        delete content.dataset['empty'];
        return;
      }
      content.hidden = false;
      content.dataset['empty'] = 'true';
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
    delete content.dataset['empty'];

    const compact = isCompactViewport();
    const hasActiveFilter = syncFilterScope();
    const reconcile = filtersUnchanged && hasRenderedSections;
    if (!reconcile) clearLazySections();
    filteredNodes.clear();
    filteredSnap = snap;
    filteredModOnly = modOnly;

    const byCat = new Map<SettingsCategoryId, SettingsSectionView[]>();
    for (const sec of filtered) {
      let bucket = byCat.get(sec.category);
      if (!bucket) { bucket = []; byCat.set(sec.category, bucket); }
      bucket.push(sec);
    }
    const catTrees = new Map<SettingsCategoryId, {
      readonly roots: SettingsSectionNode[];
      readonly ids: string[];
      readonly totalFields: number;
      readonly totalModified: number;
    }>();
    let totalFieldsAll = 0;
    const indexNode = (n: SettingsSectionNode, ids: string[]): void => {
      filteredNodes.set(n.sec.id, n);
      ids.push(n.sec.id);
      for (const ch of n.children) indexNode(ch, ids);
    };
    for (const [cid, secs] of byCat) {
      const roots = buildSettingsSectionTree(secs, modOnly);
      const ids: string[] = [];
      let totalFields = 0;
      let totalModified = 0;
      for (const r of roots) {
        indexNode(r, ids);
        totalFields += r.totalFields;
        totalModified += r.totalModified;
      }
      totalFieldsAll += totalFields;
      catTrees.set(cid, { roots, ids, totalFields, totalModified });
    }

    const baseEager = compact ? SETTINGS_EAGER_ROWS_COMPACT : SETTINGS_EAGER_ROWS_DESKTOP;
    const budget: EagerBudget = {
      rem: hasActiveFilter && totalFieldsAll <= SETTINGS_FILTERED_EAGER_MAX_ROWS ? totalFieldsAll : baseEager,
    };

    const nextCatIds = new Set<SettingsCategoryId>();
    const desiredCats: HTMLElement[] = [];
    for (const cat of SETTINGS_CATEGORIES) {
      const tree = catTrees.get(cat.id);
      if (!tree) continue;
      nextCatIds.add(cat.id);
      let catRec = categoryRecords.get(cat.id);
      if (!catRec) {
        catRec = createCategoryRecord(cat.id, cat.title, snap, modOnly);
        categoryRecords.set(cat.id, catRec);
      }
      catRec.roots = tree.roots;
      catRec.sectionIds = tree.ids;
      catRec.snap = snap;
      catRec.modOnly = modOnly;
      catRec.disc.setCues({ count: tree.totalFields, modified: tree.totalModified });
      syncCategoryChildren(catRec, budget, compact, reconcile);
      desiredCats.push(catRec.el);
    }
    if (!reconcile) {
      const hideDuringSwap = !page.hidden;
      if (hideDuringSwap) content.hidden = true;
      try {
        withHydrating(() => {
          content.replaceChildren(...desiredCats);
        });
      } finally {
        if (hideDuringSwap) content.hidden = false;
      }
    } else {
      for (const [id, rec] of [...sectionRecords]) {
        if (!filteredNodes.has(id)) {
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
      reconcileDisclosureChildren(content, desiredCats, doc);
    }
    hasRenderedSections = true;
    invalidatedPaths.clear();
    measureSticky();
  };

  const setRawPathLabel = (el: HTMLSpanElement, fullPath: string): void => {
    const clean = fullPath || 'config.toml';
    el.textContent = formatSettingsPath(clean);
    el.title = clean;
    el.dataset['fullPath'] = clean;
  };

  const refreshRawIfOpen = async (): Promise<void> => {
    const dlg = rawDialog;
    const code = rawCode;
    const pathLabel = rawPathLabel;
    if (!dlg?.open || !code) return;
    try {
      const raw = await opts.api.getRawSettings();
      if (!dlg.open || rawDialog !== dlg) return;
      if (pathLabel) setRawPathLabel(pathLabel, raw.file.path || 'config.toml');
      code.code = raw.toml.length > 0 ? raw.toml : '# No user overrides yet (all settings at defaults).\n';
    } catch (err) {
      if (!dlg.open || rawDialog !== dlg) return;
      code.code = `# Unable to read config.toml: ${err instanceof Error ? err.message : String(err)}\n`;
    }
  };

  const openRawTomlDialog = async (returnFocusEl?: HTMLElement | null): Promise<void> => {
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
    setRawPathLabel(pathSpan, opts.snapshot.peek()?.file.path ?? 'config.toml');
    const btnGroup = doc.createElement('div');
    btnGroup.className = 'imp-wb-toml-actions';

    const copyBtn = doc.createElement('imp-button') as ImpButton;
    copyBtn.size = 'sm';
    copyBtn.variant = 'ghost';
    copyBtn.dataset['action'] = 'copy-toml-path';
    copyBtn.textContent = 'Copy path';
    copyBtn.addEventListener('imp-action', () => {
      const p = pathSpan.dataset['fullPath'] || pathSpan.textContent || '';
      if (p) void copyText(p).then((ok) => {
        if (ok) toast({ title: 'Copied config path', tone: 'neutral', durationMs: 1800, document: doc });
      });
    });

    const refBtn = doc.createElement('imp-button') as ImpButton;
    refBtn.size = 'sm';
    refBtn.variant = 'ghost';
    refBtn.dataset['action'] = 'refresh-toml';
    refBtn.textContent = 'Refresh';
    refBtn.addEventListener('imp-action', () => { void refreshRawIfOpen(); });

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
      (returnFocusEl ?? tomlTriggerEl ?? tomlBtn).focus();
    }, { once: true });
    dlg.show();
    await refreshRawIfOpen();
  };

  const clearSettingsFilters = (): void => {
    if (filterInput.value !== '') filterInput.value = '';
    if (opts.query.peek()) opts.setQuery('');
    if (opts.modifiedOnly.peek()) opts.setModifiedOnly(false);
  };

  filterInput.addEventListener('keydown', (ev) => {
    if (!isPlainEscape(ev, Boolean(filterInput.composing))) return;
    if (!filterInput.value && !opts.query.peek() && !opts.modifiedOnly.peek()) return;
    ev.preventDefault();
    ev.stopPropagation();
    clearSettingsFilters();
  }, { capture: true, signal: opts.signal });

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

  const focusField = (path: string): HTMLElement | null => {
    if (opts.signal.aborted || !path) return null;
    const snap = projectSettingsSnapshot(queuedBaseSnapshot ?? opts.snapshot.peek());
    if (!snap) return null;
    const field = findSettingField(snap, path);
    if (!field) return null;
    if (!findNodeForPath(path) && currentFilterKey()) {
      if (opts.query.peek()) opts.setQuery('');
      if (opts.modifiedOnly.peek()) opts.setModifiedOnly(false);
      if (opts.section.peek()) opts.setSection?.('');
    }
    const row = findSettingRow(path);
    if (!row) return null;
    revealSearchTargetLazy(row, {
      boundary: page,
      focusTarget: findSettingFocusControl(row),
      label: field.title || field.path,
      signal: opts.signal,
    }, () => scheduleRevealStickyClearance(row));
    return row;
  };

  const settingsFilterActive = computed(() => opts.query.value.length > 0 || opts.modifiedOnly.value);
  registerPageSearch(page, {
    id: 'workbench.settings',
    label: 'Search Settings',
    placeholder: 'Search settings or #tag\u2026',
    version: searchVersion,
    filterActive: settingsFilterActive,
    getTags: () => SETTINGS_SEARCH_TAGS,
    getFilter: () => opts.query.peek(),
    applyFilter: (q) => { opts.setQuery(q); },
    clearFilter: clearSettingsFilters,
    getItems: () => buildSettingsSearchItems(opts.snapshot.peek(), {
      query: opts.query.peek(),
      modifiedOnly: opts.modifiedOnly.peek(),
      section: opts.section.peek(),
      includePairedDevices: isDevicesSectionVisible(),
      devices,
      ...(opts.pluginShortcuts ? {
        pluginShortcuts: opts.pluginShortcuts.peek(),
        platform: scPlat,
        onSelectShortcut: (plugin: string, command: string) => scJumpTo(plugin, command),
      } : {}),
      onSelectField: (field) => {
        focusField(field.path);
      },
      onSelectDevices: () => {
        setDiscOpen(DISC_KEY_DEVICES, true);
        renderDevices(false);
        revealSearchTargetLazy(devicesSec, {
          boundary: page,
          label: 'Paired Devices',
          signal: opts.signal,
        }, () => scheduleRevealStickyClearance(devicesSec));
      },
      onSelectDevice: (device) => {
        setDiscOpen(DISC_KEY_DEVICES, true);
        renderDevices(false);
        const row = devicesSection.querySelector<HTMLElement>(`[data-device-id="${escAttr(device.device_id)}"]`) ?? devicesSec;
        revealSearchTargetLazy(row, {
          boundary: page,
          label: device.label || device.device_id,
          signal: opts.signal,
        }, () => scheduleRevealStickyClearance(row));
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

  const setDiscPlaceholder = (disc: SettingsDisclosure, text: string): void => {
    const p = doc.createElement('p');
    p.className = 'imp-wb-devices-loading';
    p.setAttribute('role', 'status');
    p.textContent = text;
    disc.panel.replaceChildren(p);
  };
  const mountVersionsWith = (mod: VersionsModule): MountedVersionsSection | null => {
    if (versionsCtrl) return versionsCtrl;
    if (!versionsCfg || !versionsDisc || opts.signal.aborted) return null;
    const httpApi = boundClient ? mod.createHttpVersionsApi(boundClient) : null;
    const getVersion = versionsCfg.getVersion ?? httpApi?.getVersion;
    if (!getVersion) return null;
    const checkUpdates = versionsCfg.checkUpdates ?? httpApi?.checkUpdates;
    const getUpdateLogs = versionsCfg.getUpdateLogs ?? httpApi?.getUpdateLogs;
    const applyServerUpdate = versionsCfg.applyServerUpdate ?? httpApi?.applyServerUpdate;
    const applyPackageUpdate = versionsCfg.applyPackageUpdate ?? httpApi?.applyPackageUpdate;
    const rollbackToLkg = versionsCfg.rollbackToLkg ?? httpApi?.rollbackToLkg;
    const api: VersionsApi = {
      getVersion,
      ...(checkUpdates ? { checkUpdates } : {}),
      ...(getUpdateLogs ? { getUpdateLogs } : {}),
      ...(applyServerUpdate ? { applyServerUpdate } : {}),
      ...(applyPackageUpdate ? { applyPackageUpdate } : {}),
      ...(rollbackToLkg ? { rollbackToLkg } : {}),
    };
    const config: WorkbenchVersionsOptions = {
      ...versionsCfg,
      ...(!versionsCfg.swState && opts.offlineStorage?.swState ? { swState: opts.offlineStorage.swState } : {}),
      ...(!versionsCfg.iosShellState && opts.offlineShell?.state ? { iosShellState: opts.offlineShell.state } : {}),
    };
    const prevHidden = versionsSection.hidden;
    const wasInRender = inSettingsRender;
    inSettingsRender = true;
    try {
      versionsCtrl = mod.mountVersionsSection(versionsSection, {
        api,
        config,
        container: versionsDisc.panel,
        isExpanded: () => isDiscOpen(DISC_KEY_VERSIONS),
        onSummaryChange: (s) => {
          versionsDisc.setCues({
            ...(s.loaded ? { count: 2 + s.plugins } : {}),
            ...(s.totalUpdates > 0
              ? { status: `${s.totalUpdates} update${s.totalUpdates === 1 ? '' : 's'}`, statusTone: 'warn' as const }
              : {}),
          });
          schedStickyMeasure();
        },
        getFilter: () => ({
          query: opts.query.peek(),
          modifiedOnly: opts.modifiedOnly.peek(),
          section: opts.section.peek(),
        }),
        isOffline: isOfflineNow,
        isReadOnly: () => isReadOnlyDeviceCaller(devices),
        isOwner: () => !isReadOnlyDeviceCaller(devices),
        toasts: workingToasts,
        onVisibilityChange: () => {
          versionsDisc.setOpen(!versionsSection.hidden && isDiscOpen(DISC_KEY_VERSIONS));
          if (!inSettingsRender && lastFilteredCount === 0 && opts.snapshot.peek() !== null) render();
          schedStickyMeasure();
        },
        signal: opts.signal,
      });
    } finally {
      inSettingsRender = wasInRender;
    }
    versionsDisc.setOpen(!versionsSection.hidden && isDiscOpen(DISC_KEY_VERSIONS));
    if (!wasInRender && versionsSection.hidden !== prevHidden && lastFilteredCount === 0 && opts.snapshot.peek() !== null) {
      render();
    }
    schedStickyMeasure();
    return versionsCtrl;
  };
  const ensureVersions = (): Promise<MountedVersionsSection | null> => {
    if (versionsCtrl) return Promise.resolve(versionsCtrl);
    if (!hasVersions || !versionsDisc || opts.signal.aborted) {
      return Promise.resolve(null);
    }
    if (boundVersionsModule) return Promise.resolve(mountVersionsWith(boundVersionsModule));
    if (!versionsLoading) {
      versionsLoading = import('./versions.js')
        .then((mod) => {
          boundVersionsModule = mod;
          return mountVersionsWith(mod);
        })
        .catch(() => {
          versionsLoading = null;
          if (!opts.signal.aborted && !versionsCtrl && versionsDisc.isOpen()) {
            setDiscPlaceholder(versionsDisc, 'Could not load versions.');
          }
          return null;
        });
    }
    return versionsLoading;
  };
  function syncVersions(): void {
    if (!hasVersions || !versionsDisc || opts.signal.aborted) {
      versionsSection.hidden = true;
      return;
    }
    if (versionsCtrl) {
      versionsCtrl.sync();
      versionsDisc.setOpen(!versionsSection.hidden && isDiscOpen(DISC_KEY_VERSIONS));
      return;
    }
    const modOnly = opts.modifiedOnly.peek();
    const hasQuery = opts.query.peek().trim().length > 0;
    const secKey = opts.section.peek().trim().toLowerCase();
    const active = syncFilterScope();
    if (!active) {
      versionsSection.hidden = false;
      const open = isDiscOpen(DISC_KEY_VERSIONS);
      versionsDisc.setOpen(open);
      if (open) {
        if (!boundVersionsModule && !versionsLoading) setDiscPlaceholder(versionsDisc, 'Loading versions\u2026');
        void ensureVersions();
      }
      return;
    }
    const explicit =
      !modOnly && !hasQuery && (VERSIONS_EXPLICIT_SECTIONS.has(secKey) || secKey === 'general' || secKey === 'plugins');
    const mayMatch = !modOnly && !VERSIONS_EXCLUDED_SECTIONS.has(secKey) && !secKey.startsWith('ui.');
    versionsSection.hidden = !explicit;
    const open = explicit && isDiscOpen(DISC_KEY_VERSIONS);
    versionsDisc.setOpen(open);
    if (mayMatch) {
      if (open && !boundVersionsModule && !versionsLoading) setDiscPlaceholder(versionsDisc, 'Loading versions\u2026');
      void ensureVersions();
    }
  }
  const refreshVersions = async (force?: boolean): Promise<void> => {
    // Stay deferred until expanded or filter-matched; first mount fetches fresh state.
    const ctrl = versionsCtrl ?? (versionsLoading ? await versionsLoading : null);
    if (ctrl && !opts.signal.aborted) await ctrl.refresh(force);
  };
  let providersPlaceholderTimer: ReturnType<typeof setTimeout> | null = null;
  const clearProvidersPlaceholderTimer = (): void => {
    if (providersPlaceholderTimer !== null) {
      clearTimeout(providersPlaceholderTimer);
      providersPlaceholderTimer = null;
    }
  };
  const setProvidersPlaceholder = (text: string): void => {
    clearProvidersPlaceholderTimer();
    if (providersDisc && !providersCtrl) setDiscPlaceholder(providersDisc, text);
  };
  const scheduleProvidersPlaceholder = (): void => {
    if (opts.providerModule || providersCtrl || providersPlaceholderTimer !== null || opts.signal.aborted) return;
    providersPlaceholderTimer = setTimeout(() => {
      providersPlaceholderTimer = null;
      if (!opts.signal.aborted && !providersCtrl && providersDisc?.isOpen()) {
        setDiscPlaceholder(providersDisc, 'Loading providers\u2026');
      }
    }, LOADING_DELAY_MS);
  };
  const syncCachedProviderCues = (): void => {
    if (!providersDisc || providersCtrl) return;
    const sanitize = opts.providerModule?.sanitizeProviderSetupForCache;
    const cached = !syncFilterScope() && sanitize && opts.providerCache
      ? sanitize(opts.providerCache.peek())
      : null;
    if (!cached) { providersDisc.setCues({}); return; }
    let enabled = 0;
    for (const p of cached.plugins) if (p.enabled) enabled++;
    providersDisc.setCues({
      count: cached.plugins.length,
      ...(enabled > 0 ? { status: `${enabled} on`, statusTone: 'on' as const } : {}),
    });
  };
  const mountProvidersWith = (mod: ProviderOnboardingModule): MountedProviderOnboarding | null => {
    if (providersCtrl) return providersCtrl;
    if (!hasProviders || !providersDisc || opts.signal.aborted) return null;
    clearProvidersPlaceholderTimer();
    const api = opts.pluginSetup || mod.createHttpProviderSetupApi(setupClient!);
    const prevHidden = providersSection.hidden;
    const wasInRender = inSettingsRender;
    inSettingsRender = true;
    try {
      providersCtrl = mod.mountProviderOnboarding(providersSection, {
        api,
        ...(opts.providerCache ? { cache: opts.providerCache } : {}),
        container: providersDisc.panel,
        isExpanded: () => isDiscOpen(DISC_KEY_PROVIDERS),
        onSummaryChange: (s) => {
          if (!s.loaded) { providersDisc.setCues({}); schedStickyMeasure(); return; }
          providersDisc.setCues({
            count: syncFilterScope() ? s.matched : s.total,
            ...(s.enabled > 0 ? { status: `${s.enabled} on`, statusTone: 'on' as const } : {}),
          });
          schedStickyMeasure();
        },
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
          return (await api.togglePlugin(plugin, enabled, opts.signal)) ?? true;
        },
        onboarding: {
          isReadOnly: () => isReadOnlyDeviceCaller(devices),
          getUpdatePolicy: () => {
            const snap = opts.snapshot.peek();
            const en = snap ? findSettingField(snap, 'upgrade.enabled')?.effectiveValue : undefined;
            const aa = snap ? findSettingField(snap, 'upgrade.auto_apply')?.effectiveValue : undefined;
            if (typeof en === 'boolean' || typeof aa === 'boolean') {
              return mod.settingsToUpdatePolicy
                ? mod.settingsToUpdatePolicy({ enabled: typeof en === 'boolean' ? en : null, autoApply: typeof aa === 'boolean' ? aa : null })
                : (en === false ? 'manual' : aa === true ? 'auto_idle' : 'prompt');
            }
            return opts.onboarding?.initialPolicy;
          },
          onSaveUpdatePolicy: async (policy) => {
            const snap = opts.snapshot.peek();
            const mapped = mod.updatePolicyToSettings
              ? mod.updatePolicyToSettings(policy)
              : { enabled: policy !== 'manual', autoApply: policy === 'auto_idle', deferWhenBusy: true };
            const ops: SettingsPatchOp[] = [];
            if (snap && findSettingField(snap, 'upgrade.enabled')) ops.push({ op: 'set', path: 'upgrade.enabled', value: mapped.enabled });
            if (snap && findSettingField(snap, 'upgrade.auto_apply')) ops.push({ op: 'set', path: 'upgrade.auto_apply', value: mapped.autoApply });
            if (snap && findSettingField(snap, 'upgrade.defer_when_busy')) ops.push({ op: 'set', path: 'upgrade.defer_when_busy', value: mapped.deferWhenBusy });
            return ops.length ? commitOps(ops) : true;
          },
          ...(hasVersions ? {
            onOpenUpdates: () => {
              setDiscOpen(DISC_KEY_VERSIONS, true);
              opts.setSection?.('updates');
              syncVersions();
            },
          } : {}),
          ...(hasDeviceApi ? {
            onOpenRemoteAccess: () => {
              setDiscOpen(DISC_KEY_DEVICES, true);
              opts.setSection?.('remote');
              renderDevices(false);
            },
          } : {}),
          ...opts.onboarding,
        },
        onOpenSettings: () => {
          opts.setQuery('');
          opts.setModifiedOnly(false);
          opts.setSection?.('');
        },
        onVisibilityChange: (visible) => {
          providersDisc.setOpen(visible && isDiscOpen(DISC_KEY_PROVIDERS));
          if (!inSettingsRender && lastFilteredCount === 0 && opts.snapshot.peek() !== null) render();
          schedStickyMeasure();
        },
        signal: opts.signal,
      });
    } finally {
      inSettingsRender = wasInRender;
    }
    providersDisc.setOpen(!providersSection.hidden && isDiscOpen(DISC_KEY_PROVIDERS));
    if (!wasInRender && providersSection.hidden !== prevHidden && lastFilteredCount === 0 && opts.snapshot.peek() !== null) {
      render();
    }
    schedStickyMeasure();
    return providersCtrl;
  };
  const ensureProviders = (): Promise<MountedProviderOnboarding | null> => {
    if (providersCtrl) return Promise.resolve(providersCtrl);
    if (!hasProviders || !providersDisc || opts.signal.aborted) {
      return Promise.resolve(null);
    }
    if (opts.providerModule) {
      return Promise.resolve(mountProvidersWith(opts.providerModule));
    }
    if (!providersLoading) {
      providersLoading = import('./provider_onboarding.js')
        .then((mod) => mountProvidersWith(mod))
        .catch(() => {
          providersLoading = null;
          clearProvidersPlaceholderTimer();
          if (!opts.signal.aborted && providersDisc.isOpen()) {
            setProvidersPlaceholder('Could not load providers.');
          }
          return null;
        });
    }
    return providersLoading;
  };
  function syncProviders(): void {
    if (!hasProviders || !providersDisc || opts.signal.aborted) {
      providersSection.hidden = true;
      return;
    }
    if (providersCtrl) {
      providersCtrl.sync();
      providersDisc.setOpen(!providersSection.hidden && isDiscOpen(DISC_KEY_PROVIDERS));
      return;
    }
    const modOnly = opts.modifiedOnly.peek();
    const secKey = opts.section.peek().trim().toLowerCase();
    const active = syncFilterScope();
    if (!active) {
      providersSection.hidden = false;
      const open = isDiscOpen(DISC_KEY_PROVIDERS);
      providersDisc.setOpen(open);
      if (open) {
        if (!providersLoading || providersDisc.panel.children.length === 0) scheduleProvidersPlaceholder();
        void ensureProviders();
      } else {
        clearProvidersPlaceholderTimer();
        syncCachedProviderCues();
      }
      return;
    }
    const explicit = !modOnly && (
      PROVIDER_EXPLICIT_SECTIONS.has(secKey)
      || (!opts.query.peek().trim() && (secKey === 'models' || secKey === 'plugins'))
    );
    const mayMatch = !modOnly && !PROVIDER_EXCLUDED_SECTIONS.has(secKey) && !secKey.startsWith('ui.');
    providersSection.hidden = !explicit;
    const open = explicit && isDiscOpen(DISC_KEY_PROVIDERS);
    providersDisc.setOpen(open);
    if (!open) clearProvidersPlaceholderTimer();
    if (mayMatch) {
      if (open && (!providersLoading || providersDisc.panel.children.length === 0)) scheduleProvidersPlaceholder();
      if (!opts.providerModule) providersDisc.setCues({});
      void ensureProviders();
    } else {
      providersDisc.setCues({});
    }
  }
  function ensureSpaces(): Promise<MountedSpacesSettings | null> {
    if (spacesCtrl) return Promise.resolve(spacesCtrl);
    if (!hasSpaces || !spacesDisc || !opts.spaces || opts.signal.aborted) {
      return Promise.resolve(null);
    }
    if (!spacesLoading) {
      const spOpts = opts.spaces;
      spacesLoading = import('./spaces_settings.js')
        .then((mod) => {
          if (opts.signal.aborted) return null;
          ensureConfirmGate();
          const api = spOpts.api ?? mod.createHttpSpacesSettingsApi();
          spacesCtrl = mod.mountSpacesSettings(spacesDisc.panel, {
            api,
            spaces: spOpts.spaces.peek(),
            linkedWorkbenches: spOpts.linkedWorkbenches.peek(),
            ...(spOpts.viewerHandle ? { viewerHandle: spOpts.viewerHandle } : {}),
            ...(spOpts.onSpacesChange ? { onSpacesChange: spOpts.onSpacesChange } : {}),
            ...(spOpts.onLinkedWorkbenchesChange ? { onLinkedWorkbenchesChange: spOpts.onLinkedWorkbenchesChange } : {}),
            ...(spOpts.onSelectSpace ? { onSelectSpace: spOpts.onSelectSpace } : {}),
            confirmGate,
            signal: opts.signal,
          });
          schedStickyMeasure();
          return spacesCtrl;
        })
        .catch(() => {
          spacesLoading = null;
          if (!opts.signal.aborted && spacesDisc.isOpen()) {
            setDiscPlaceholder(spacesDisc, 'Could not load spaces.');
          }
          return null;
        });
    }
    return spacesLoading;
  }

  function syncSpaces(): void {
    if (!hasSpaces || !spacesDisc || !opts.spaces || opts.signal.aborted) {
      spacesSection.hidden = true;
      return;
    }
    const list = opts.spaces.spaces.peek();
    const links = opts.spaces.linkedWorkbenches.peek();
    const visible = matchesSpacesFilter(
      opts.query.peek(),
      opts.modifiedOnly.peek(),
      opts.section.peek(),
      list,
      links,
    );
    spacesSection.hidden = !visible;
    const sharedCount = list.filter((s) => s.isShared).length;
    spacesDisc.setCues(
      sharedCount > 0 || links.length > 0
        ? { count: sharedCount + links.length, ...(sharedCount > 0 ? { status: `${sharedCount} shared`, statusTone: 'on' as const } : {}) }
        : {},
    );
    const open = visible && isDiscOpen(DISC_KEY_SPACES);
    spacesDisc.setOpen(open);
    if (spacesCtrl) {
      spacesCtrl.sync({ spaces: list, linkedWorkbenches: links });
    } else if (open) {
      void ensureSpaces();
    }
  }

  function ensureCloud(): Promise<MountedCloudSettings | null> {
    if (cloudCtrl) return Promise.resolve(cloudCtrl);
    if (!hasCloud || !cloudDisc || !cloudCfg || opts.signal.aborted) {
      return Promise.resolve(null);
    }
    if (!cloudLoading) {
      const cfg = cloudCfg;
      cloudLoading = import('./cloud_launcher.js')
        .then((mod) => {
          if (opts.signal.aborted) return null;
          ensureConfirmGate();
          const api = cfg.api ?? mod.createHttpCloudSettingsApi(boundClient);
          cloudCtrl = mod.mountCloudSettings(cloudDisc.panel, {
            api,
            ...(cfg.isOwner ? { isOwner: cfg.isOwner } : {}),
            ...(cfg.getApprovedBy ? { getApprovedBy: cfg.getApprovedBy } : {}),
            ...(opts.offline ? { isOffline: () => opts.offline!.peek() } : {}),
            ...(cfg.initialTargetUrl ? { initialTargetUrl: cfg.initialTargetUrl } : {}),
            ...(cfg.initialTransferSecrets !== undefined ? { initialTransferSecrets: cfg.initialTransferSecrets } : {}),
            ...(cfg.onOpenLauncher ? { onOpenLauncher: cfg.onOpenLauncher } : {}),
            onOpenSection: (secId) => {
              if (cfg.onOpenSection) { cfg.onOpenSection(secId); return; }
              opts.setQuery('');
              opts.setModifiedOnly(false);
              opts.setSection?.(secId);
            },
            onSummaryChange: (sum) => {
              cloudDisc.setCues(sum.status ? { status: sum.status, ...(sum.tone ? { statusTone: sum.tone } : {}) } : {});
              schedStickyMeasure();
            },
            confirmGate,
            signal: opts.signal,
          });
          if (cfg.initialAction) void cloudCtrl.runAction(cfg.initialAction);
          schedStickyMeasure();
          return cloudCtrl;
        })
        .catch(() => {
          cloudLoading = null;
          if (!opts.signal.aborted && cloudDisc.isOpen()) {
            setDiscPlaceholder(cloudDisc, 'Could not load Cloud & Migration.');
          }
          return null;
        });
    }
    return cloudLoading;
  }

  function readConfiguredPermissionPolicy(): AgentPermissionPolicyId {
    const snap = opts.snapshot.peek();
    const raw = snap?.values?.['plugins.agents.permission_policy'];
    if (isPermPolicy(raw)) return raw;
    for (const sec of snap?.sections ?? []) {
      for (const f of sec.fields ?? []) {
        if (f.path === 'plugins.agents.permission_policy' && isPermPolicy(f.effectiveValue)) {
          return f.effectiveValue;
        }
      }
    }
    return 'auto_allow_read_only';
  }

  function ensurePermissionsDom() {
    if (permDom || !permissionsDisc) return permDom;
    const wrap = doc.createElement('div');
    wrap.className = 'imp-wb-perm';
    wrap.dataset['part'] = 'permissions-panel';

    const defRow = doc.createElement('div');
    defRow.className = 'imp-wb-perm-def';
    const defMeta = doc.createElement('div');
    defMeta.className = 'imp-wb-perm-def-meta';
    const defLbl = doc.createElement('span');
    defLbl.className = 'imp-wb-perm-lbl';
    defLbl.textContent = 'Default autonomy';
    const defSub = doc.createElement('p');
    defSub.className = 'imp-wb-perm-sub';
    defSub.textContent = 'Fallback when no rule matches. Deny rules always win.';
    defMeta.append(defLbl, defSub);

    const select = doc.createElement('imp-select') as ImpSelect;
    select.size = 'sm';
    select.dataset['part'] = 'permissions-default-select';
    select.setAttribute('aria-label', 'Default autonomy');
    select.options = PERMISSION_POLICY_OPTIONS.map((o) => ({ value: o.value, label: o.label }));
    select.value = readConfiguredPermissionPolicy();
    select.addEventListener('imp-change', () => {
      const next = select.value;
      if (!isPermPolicy(next) || permBusy) return;
      const stored = next === readConfiguredPermissionPolicy() ? null : next;
      void mutatePermissions((cur) => ({ defaultPolicy: stored, rules: cur.rules }), null);
    }, { signal: opts.signal });
    defRow.append(defMeta, select);

    const err = doc.createElement('p');
    err.className = 'imp-wb-perm-err';
    err.dataset['part'] = 'permissions-error';
    err.setAttribute('role', 'alert');
    err.hidden = true;

    const list = doc.createElement('div');
    list.className = 'imp-wb-perm-list';
    list.dataset['part'] = 'permissions-rules-list';
    list.setAttribute('role', 'list');
    list.hidden = true;

    const empty = doc.createElement('p');
    empty.className = 'imp-wb-perm-empty';
    empty.dataset['part'] = 'permissions-empty';

    wrap.append(defRow, err, list, empty);
    permissionsDisc.panel.replaceChildren(wrap);
    permDom = { wrap, select, err, list, empty };
    return permDom;
  }

  function paintPermissions(): void {
    if (!permissionsDisc || opts.signal.aborted) return;
    const nowMs = permNow();
    const active = (permSnap?.rules ?? [])
      .map((rule) => ({ rule, fmt: formatPermissionRuleRow(rule, nowMs) }))
      .filter((x) => !x.fmt.expired);
    if (permSnap) {
      permissionsDisc.setCues(active.length ? { status: `${active.length} ${active.length === 1 ? 'rule' : 'rules'}` } : {});
    }
    const dom = permDom;
    if (!dom) return;
    const effPolicy = permSnap?.defaultPolicy ?? readConfiguredPermissionPolicy();
    if (dom.select.value !== effPolicy) dom.select.value = effPolicy;
    dom.select.disabled = permBusy || !permSnap;
    dom.err.hidden = !permError;
    dom.err.textContent = permError;

    if (!permSnap) {
      dom.list.hidden = true;
      dom.list.replaceChildren();
      dom.empty.hidden = Boolean(permError);
      dom.empty.textContent = permLoading ? 'Loading saved rules…' : 'No saved permission rules.';
      return;
    }
    if (active.length === 0) {
      dom.list.hidden = true;
      dom.list.replaceChildren();
      dom.empty.hidden = false;
      dom.empty.textContent = 'No saved permission rules.';
      return;
    }
    dom.empty.hidden = true;
    dom.list.hidden = false;
    const rows = active.map(({ rule, fmt }) => {
      const row = doc.createElement('div');
      row.className = 'imp-wb-perm-row';
      row.dataset['part'] = 'permission-rule-row';
      row.dataset['ruleId'] = rule.id;
      row.setAttribute('role', 'listitem');
      const txt = doc.createElement('span');
      txt.className = 'imp-wb-perm-txt';
      txt.dataset['part'] = 'permission-rule-summary';
      txt.title = fmt.title;
      const whatEl = doc.createElement('strong');
      whatEl.textContent = fmt.what;
      txt.replaceChildren(whatEl, ` · ${fmt.where} · ${fmt.when}`);
      const btn = doc.createElement('imp-button') as ImpButton;
      btn.size = 'sm';
      btn.variant = 'ghost';
      btn.dataset['action'] = 'revoke-permission-rule';
      btn.dataset['ruleId'] = rule.id;
      const revoking = permBusy && permRevokingId === rule.id;
      btn.disabled = permBusy;
      btn.loading = revoking;
      btn.textContent = revoking ? 'Revoking…' : 'Revoke';
      btn.setAttribute('aria-label', `Revoke rule ${fmt.summary}`);
      btn.addEventListener('imp-action', () => {
        if (permBusy) return;
        void mutatePermissions(
          (cur) => ({ defaultPolicy: cur.defaultPolicy, rules: cur.rules.filter((r) => r.id !== rule.id) }),
          rule.id,
        );
      }, { signal: opts.signal });
      row.append(txt, btn);
      return row;
    });
    dom.list.replaceChildren(...rows);
  }

  async function refreshPermissions(): Promise<void> {
    if (!permApi || opts.signal.aborted) return;
    const gen = ++permLoadGen;
    const rGen = remoteResetGen;
    permLoading = true;
    permError = '';
    paintPermissions();
    try {
      const loaded = await permApi.load(opts.signal);
      if (opts.signal.aborted || gen !== permLoadGen || rGen !== remoteResetGen) return;
      permSnap = loaded;
      permDirty = false;
      permLoading = false;
      paintPermissions();
      schedStickyMeasure();
    } catch (err) {
      if (opts.signal.aborted || gen !== permLoadGen || rGen !== remoteResetGen) return;
      permDirty = false;
      permLoading = false;
      permError = err instanceof Error ? err.message : String(err);
      paintPermissions();
    }
  }

  async function mutatePermissions(
    fn: (cur: PermissionRulesSnapshot) => { readonly defaultPolicy: AgentPermissionPolicyId | null; readonly rules: readonly SavedPermissionRule[] },
    revokingId: string | null,
  ): Promise<void> {
    if (!permApi || permBusy || opts.signal.aborted) return;
    const rGen = remoteResetGen;
    permBusy = true;
    permRevokingId = revokingId;
    permError = '';
    paintPermissions();
    try {
      let cur = permSnap ?? await permApi.load(opts.signal);
      for (let attempt = 0; attempt < 2; attempt++) {
        const next = fn(cur);
        const res = await permApi.save(cur.version, next, opts.signal);
        if (opts.signal.aborted || rGen !== remoteResetGen) return;
        if (res.ok) {
          permSnap = { version: res.version ?? cur.version + 1, defaultPolicy: next.defaultPolicy, rules: next.rules };
          permDirty = false;
          permError = '';
          break;
        }
        if (res.conflict && attempt === 0) {
          cur = await permApi.load(opts.signal);
          if (opts.signal.aborted || rGen !== remoteResetGen) return;
          continue;
        }
        permError = res.error;
        break;
      }
    } catch (err) {
      if (opts.signal.aborted || rGen !== remoteResetGen) return;
      permError = err instanceof Error ? err.message : String(err);
    } finally {
      if (!opts.signal.aborted && rGen === remoteResetGen) {
        permBusy = false;
        permRevokingId = null;
        paintPermissions();
        schedStickyMeasure();
      }
    }
  }

  function resetPermissions(): void {
    permLoadGen++;
    permSnap = null;
    permDirty = true;
    permLoading = false;
    permBusy = false;
    permRevokingId = null;
    permError = '';
    permissionsDisc?.setCues({});
    if (permDom) paintPermissions();
  }

  function syncPermissions(): void {
    if (!hasPermissions || !permissionsDisc || opts.signal.aborted) {
      permissionsSection.hidden = true;
      return;
    }
    const visible = matchesPermissionsFilter(opts.query.peek(), opts.modifiedOnly.peek(), opts.section.peek());
    permissionsSection.hidden = !visible;
    const open = visible && isDiscOpen(DISC_KEY_PERMISSIONS);
    permissionsDisc.setOpen(open);
    if (open) {
      ensurePermissionsDom();
      paintPermissions();
      if (permDirty && !permLoading) void refreshPermissions();
    }
  }

  function syncCloud(): void {
    if (!hasCloud || !cloudDisc || opts.signal.aborted) {
      cloudSection.hidden = true;
      return;
    }
    const visible = matchesCloudFilter(opts.query.peek(), opts.modifiedOnly.peek(), opts.section.peek());
    cloudSection.hidden = !visible;
    const open = visible && isDiscOpen(DISC_KEY_CLOUD);
    cloudDisc.setOpen(open);
    if (!cloudCtrl && open) {
      void ensureCloud();
    }
  }

  const runCloudAction = async (action: CloudSettingsAction): Promise<void> => {
    if (!hasCloud || opts.signal.aborted) return;
    setDiscOpen(DISC_KEY_CLOUD, true);
    syncCloud();
    const ctrl = await ensureCloud();
    if (ctrl && !opts.signal.aborted) await ctrl.runAction(action);
  };

  const refreshProviders = async (rOpts?: { readonly force?: boolean }): Promise<void> => {
    // Stay deferred until expanded or filter-matched; first mount fetches fresh state.
    const ctrl = providersCtrl ?? (providersLoading ? await providersLoading : null);
    if (ctrl && !opts.signal.aborted) {
      await ctrl.refresh(rOpts);
    } else if (!opts.signal.aborted) {
      syncCachedProviderCues();
    }
  };

  const resetRemoteState = (): void => {
    remoteResetGen++;
    clearLoadingReveal();
    clearDevicesLoadingTimer();
    loadingSince = null;
    renderedSnap = false;
    loadError = null;
    conflictState = null;
    queuedBaseSnapshot = null;
    pendingFieldOps.clear();
    clearAllDrafts();
    devicesReqGen++;
    devicesFetchAc?.abort();
    devicesFetchAc = null;
    helloState = 'unknown';
    helloError = null;
    helloOffline = false;
    helloExternalAuth = false;
    helloStoreUrl = null;
    devices = [];
    remoteAccessStatus = null;
    remoteAccessBusy = false;
    remoteAccessBox.hidden = true;
    devicesLoaded = false;
    devicesBusy = false;
    devicesError = null;
    devicesErrorOffline = false;
    devicesActionError = null;
    pairForbidden = false;
    selfRevoked = false;
    revokingIds.clear();
    deviceRows.clear();
    devicesList.replaceChildren();
    closePairingDialog(false);
    clearProvidersPlaceholderTimer();
    if (providersCtrl) providersCtrl.reset();
    else providersDisc?.setCues({});
    if (cloudCtrl) cloudCtrl.reset();
    else cloudDisc?.setCues({});
    resetPermissions();
    resetNotifications();
    resetOfflineStorage();
    if (!opts.signal.aborted) render();
  };

  const reload = async (): Promise<void> => {
    const rGen = remoteResetGen;
    const devicesPromise = hasDeviceApi ? refreshDevices({ reprobe: true }) : null;
    const versionsPromise = versionsCtrl ? versionsCtrl.refresh() : null;
    const providersPromise = providersCtrl ? providersCtrl.refresh() : null;
    try {
      const snap = await opts.api.getSettings();
      if (opts.signal.aborted || rGen !== remoteResetGen) return;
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
      if (opts.signal.aborted || rGen !== remoteResetGen) return;
      loadError = err instanceof Error ? err.message : String(err);
      render();
    }
    if (devicesPromise) await devicesPromise;
    if (versionsPromise) await versionsPromise;
    if (providersPromise) await providersPromise;
    if (rGen === remoteResetGen && permissionsDisc?.isOpen()) await refreshPermissions();
    if (rGen === remoteResetGen && notificationsDomAttached) await refreshNotifications();
    if (rGen === remoteResetGen && offlineDomAttached) await refreshOfflineStorage();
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
      void opts.emptyWorkbench?.value;
      void opts.pluginShortcuts?.value;
      void opts.spaces?.spaces.value;
      void opts.spaces?.linkedWorkbenches.value;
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
    measureSticky();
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
            } else {
              if (!selfRevoked) {
                void refreshDevices({ reprobe: helloState !== 'enabled', silent: devicesLoaded });
                void versionsCtrl?.refresh();
              }
              void providersCtrl?.refresh();
            }
          }
        });
      })
    : null;

  const win = doc.defaultView;
  if (win && typeof win.addEventListener === 'function') {
    win.addEventListener('hashchange', () => {
      if (opts.signal.aborted || !isDevicesHashTargeted()) return;
      userOpen.set(DISC_KEY_DEVICES, true);
      renderDevices(false);
      if (devicesSection.isConnected && typeof devicesSection.scrollIntoView === 'function') {
        devicesSection.scrollIntoView({ block: 'start' });
      }
    }, { signal: opts.signal });
    win.addEventListener('offline', () => { render(); }, { signal: opts.signal });
    win.addEventListener('online', () => {
      if (opts.signal.aborted) return;
      render();
      if (!opts.snapshot.peek() && !isOfflineNow()) {
        void reload();
      } else if (!isOfflineNow()) {
        if (!selfRevoked) {
          void refreshDevices({ reprobe: helloState !== 'enabled', silent: devicesLoaded });
          void versionsCtrl?.refresh();
        }
        void providersCtrl?.refresh();
      }
    }, { signal: opts.signal });
  }

  opts.signal.addEventListener('abort', () => {
    stopRender();
    stopSyncPhase?.();
    stopNavigation?.();
    stopOfflineShell?.();
    stopOfflineStorage?.();
    clearLoadingReveal();
    clearDevicesLoadingTimer();
    clearProvidersPlaceholderTimer();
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
      const initGen = remoteResetGen;
      void opts.initialLoad.then((snap) => {
        if (!snap && !opts.snapshot.peek() && !opts.signal.aborted && initGen === remoteResetGen) {
          void reload();
        }
      });
    } else {
      kickedInitialReload = true;
      void reload();
    }
  }

  if (hasDeviceApi && !kickedInitialReload && !opts.signal.aborted) {
    void refreshDevices({ reprobe: true, silent: devicesLoaded });
  }

  return {
    reload,
    refreshRawIfOpen,
    refreshDevices: (rOpts) => refreshDevices(rOpts),
    refreshProviders,
    refreshVersions,
    refreshOfflineStorage: () => refreshOfflineStorage(),
    refreshNotifications: () => refreshNotifications(),
    runCloudAction,
    resetRemoteState,
    closePairingDialog: () => closePairingDialog(false),
    materializeSection,
    materializeCategory,
    materializeField: findSettingRow,
    focusField,
  };
}
