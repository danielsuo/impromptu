// Declarative plugin-owned `[[ui.pages]]` registry, boundary validator, collision resolver,
// default-page/alias routing, and runtime hook types (`specs/workbench.md`).
import type { ImpClient } from '@imp/core/host/client';
import type { ReadonlySignal } from '@imp/core/reactive';
import type { JsonObject, JsonValue, StateController } from '@imp/core/state';
import type { ChromeIndicator, ChromeSlotContribution } from './topbar';

export const MAX_PAGE_ID_LEN = 32;
export const MAX_PAGES_PER_PLUGIN = 8;
export const MAX_ALIASES_PER_PAGE = 8;
export const MAX_PARAMS_PER_PAGE = 16;
export const SETTINGS_PAGE_ID = 'settings' as const;
export const DRAFTS_PAGE_ID = 'drafts' as const;
export const SETTINGS_FALLBACK_PRIORITY = 1000;

const WORKBENCH_PLUGIN = 'workbench';
const PAGE_ID_RE = /^[a-z][a-z0-9_-]{0,31}$/;
const ICON_SLUG_RE = /^[a-z][a-z0-9-]{0,31}$/;
const PARAM_KEY_RE = /^[a-z][a-z0-9_]{0,31}$/;
const PERSIST_KEY_RE = /^[a-z][a-z0-9._-]{0,63}$/;
const TABLE_IDENT_RE = /^[a-z][a-z0-9_]{0,63}$/;
const WIDGET_SEG_RE = /^[a-z][a-z0-9_-]{0,62}$/;
const PLUGIN_IDENT_RE = /^[a-z][a-z0-9_-]{0,63}$/;

const RESERVED_PARAM_KEYS: ReadonlySet<string> = new Set(['view', 'layout', 'token']);
export const SHELL_RESERVED_PAGE_IDS: ReadonlySet<string> = new Set([
  'settings',
  'default',
  'omnibox',
  'feedback',
  'back',
  'thread',
  'empty',
]);
export const SHELL_RESERVED_SLASH_TRIGGERS: ReadonlySet<string> = new Set([
  'back',
  'settings',
  'feedback',
  'theme',
  'focus',
  'contrast',
  'density',
  'motion',
  'layout',
  'swap',
  'float',
  'refresh',
  'reload',
]);

export type WorkbenchPageNav = 'primary' | 'actions' | 'none';
export type WorkbenchPageMode = 'module' | 'frame';
export type WorkbenchPageLayout = 'pane' | 'split';

export interface WorkbenchPageSplitDescriptor {
  readonly ratios: readonly [number, number];
  readonly minSizesPx: readonly [number, number];
  readonly persistKey: string;
  readonly allowSwapFloat: boolean;
  readonly drawerBelowPx: number;
  readonly stackBelowPx: number;
}

export interface WorkbenchPageAliasDescriptor {
  readonly id: string;
  readonly params: Readonly<Record<string, string>>;
  readonly title?: string;
  readonly description?: string;
  readonly icon?: string;
  readonly slash?: string;
  readonly slashArgParam?: string;
  readonly omnibox: boolean;
}

export interface WorkbenchPageSearchDescriptor {
  readonly enabled: boolean;
  readonly label: string;
  readonly placeholder: string;
  readonly icon: string;
  readonly detailLabel?: string;
  readonly detailPlaceholder?: string;
  readonly detailActionId?: string;
}

export interface WorkbenchPageOfflineHint {
  readonly nodeTagTiers?: readonly (readonly string[])[];
  readonly rowTableTiers?: readonly (readonly string[])[];
  readonly rowBudgetPct?: number;
  readonly edgeBudgetPct?: number;
}

export interface WorkbenchPageDescriptor {
  readonly id: string;
  readonly plugin: string;
  readonly title: string;
  readonly description: string;
  readonly icon: string;
  readonly ariaLabel: string;
  readonly nav: WorkbenchPageNav;
  readonly navOrder: number;
  readonly navWidget?: string;
  readonly defaultPriority: number;
  readonly mode: WorkbenchPageMode;
  readonly layout: WorkbenchPageLayout;
  readonly widget?: string;
  readonly detailWidget?: string;
  readonly frameUrl?: string;
  readonly detailFrameUrl?: string;
  readonly detailTitle?: string;
  readonly detailParam?: string;
  readonly split?: WorkbenchPageSplitDescriptor;
  readonly params: readonly string[];
  readonly paramDefaults: Readonly<Record<string, string>>;
  readonly scopeParam?: string;
  readonly filterParams: readonly string[];
  readonly keepInactiveFilters: boolean;
  readonly unwindParams: readonly string[];
  readonly aliases: readonly WorkbenchPageAliasDescriptor[];
  readonly slash?: string;
  readonly slashArgParam?: string;
  readonly omnibox: boolean;
  readonly focus: boolean;
  readonly search: WorkbenchPageSearchDescriptor;
  readonly offline?: WorkbenchPageOfflineHint;
  /** Whether the owning plugin's `[ui.omnibox].enabled` allows `?`/`/` omnibox projection (default `true`). */
  readonly pluginOmniboxEnabled?: boolean;
  /** Whether the owning bundle is a built-in/first-party bundle for deterministic collision precedence. */
  readonly builtin?: boolean;
}

/** Flexible input accepted by `MountWorkbenchOptions.initialPages` and `wb.registerPage(...)`. */
export interface WorkbenchPageInput {
  readonly id: string;
  readonly plugin?: string;
  readonly title: string;
  readonly description?: string;
  readonly icon: string;
  readonly ariaLabel?: string;
  readonly nav?: WorkbenchPageNav;
  readonly navOrder?: number;
  readonly navWidget?: string;
  readonly defaultPriority?: number;
  readonly mode?: WorkbenchPageMode;
  readonly layout?: WorkbenchPageLayout;
  readonly widget?: string;
  readonly detailWidget?: string;
  readonly frameUrl?: string;
  readonly detailFrameUrl?: string;
  readonly detailTitle?: string;
  readonly detailParam?: string;
  readonly split?: Partial<WorkbenchPageSplitDescriptor>;
  readonly params?: readonly string[];
  readonly paramDefaults?: Readonly<Record<string, string>>;
  readonly scopeParam?: string;
  readonly filterParams?: readonly string[];
  readonly keepInactiveFilters?: boolean;
  readonly unwindParams?: readonly string[];
  readonly aliases?: readonly {
    readonly id: string;
    readonly params?: Readonly<Record<string, string>>;
    readonly title?: string;
    readonly description?: string;
    readonly icon?: string;
    readonly slash?: string;
    readonly slashArgParam?: string;
    readonly omnibox?: boolean;
  }[];
  readonly slash?: string;
  readonly slashArgParam?: string;
  readonly omnibox?: boolean;
  readonly focus?: boolean;
  readonly search?: Partial<WorkbenchPageSearchDescriptor>;
  readonly offline?: WorkbenchPageOfflineHint;
  readonly pluginOmniboxEnabled?: boolean;
  readonly builtin?: boolean;
}

export interface WorkbenchPageRuntimeHook {
  readonly id: string;
  readonly indicator?: ReadonlySignal<ChromeIndicator | null>;
  readonly unread?: ReadonlySignal<{
    readonly count: number;
    readonly mentions?: number;
  }>;
  readonly renderPopover?: ChromeSlotContribution['renderPopover'];
  readonly parseSlashArgs?: (raw: string) => Readonly<Record<string, string>> | null;
  readonly isDetailOpen?: (params: Readonly<Record<string, string>>) => boolean;
  readonly onUnwindDetail?: (
    params: Readonly<Record<string, string>>,
    ctx: { readonly state: StateController },
  ) => Readonly<Record<string, string>> | null;
  readonly onRefresh?: () => Promise<void> | void;
  readonly getContextPrefill?: (params: Readonly<Record<string, string>>) => string;
  /** Optional plugin-owned command ID dispatched when submitting an omnibox reply on an active `task` detail target. */
  readonly detailReplyCommandId?: string;
  /** Optional lifecycle callback fired when the page moves between `active`, `warm-frozen`, and `hibernated`. */
  readonly onViewStateChange?: (
    state: WorkbenchViewLifecycleState,
    info: WorkbenchViewLifecycleEventDetail,
  ) => void;
  /** Optional JSON-serializable UI-state snapshot captured before hibernating (clamped into the `< 64 KiB` budget). */
  readonly captureSnapshot?: () => JsonValue | null;
  /** Optional UI-state restore callback invoked after remounting a `hibernated` page. */
  readonly restoreSnapshot?: (snapshot: JsonValue) => void;
}

export const DEFAULT_COMPOSER_CHANNEL = 'main' as const;
export const MAX_CHANNEL_ID_LEN = 64;
const CHANNEL_PROTO_KEYS: ReadonlySet<string> = new Set(['__proto__', 'constructor', 'prototype']);
const CHANNEL_USER_RE = /^[a-z0-9](?:[a-z0-9_-]*[a-z0-9])?$/;
const CHANNEL_PLUGIN_RE = /^imp::[a-z0-9][a-z0-9_-]{0,58}$/;
const CHANNEL_PREFIX_RE = /^(?:channel:|[>#])/;

/** Returns true for a canonical lowercase bare channel ID (`main`, user slug, or `imp::<plugin>`). */
export function isCanonicalChannelId(raw: unknown): raw is string {
  if (typeof raw !== 'string' || !raw || raw.length > MAX_CHANNEL_ID_LEN || CHANNEL_PROTO_KEYS.has(raw)) {
    return false;
  }
  return raw === DEFAULT_COMPOSER_CHANNEL || CHANNEL_PLUGIN_RE.test(raw) || CHANNEL_USER_RE.test(raw);
}

/** Strips a single leading `channel:`, `>`, or `#` prefix, lowercases, and validates a channel ID. */
export function normalizeChannelId(raw: unknown): string | null {
  if (typeof raw !== 'string') return null;
  const trimmed = raw.trim().toLowerCase();
  if (!trimmed) return null;
  const stripped = trimmed.replace(CHANNEL_PREFIX_RE, '').trim();
  return isCanonicalChannelId(stripped) ? stripped : null;
}

/** Validates an optional channel ID fail-closed (`undefined`, `null`, and blank strings pass through). */
export function parseOptionalChannelId(raw: unknown): string | undefined {
  if (raw === undefined || raw === null) return undefined;
  if (typeof raw !== 'string') throw new Error('Invalid channel: expected string');
  const trimmed = raw.trim();
  if (!trimmed) return undefined;
  const norm = normalizeChannelId(trimmed);
  if (!norm) throw new Error(`Invalid channel '${trimmed}'`);
  return norm;
}

export interface WorkbenchComposerChannel {
  readonly id: string;
  readonly label: string;
  readonly description?: string;
}

export interface WorkbenchComposerContribution {
  readonly commandId: string;
  readonly targetPageId: string;
  readonly detailParam?: string;
  readonly scopeParam?: string;
  readonly placeholder?: string;
  readonly detailPlaceholder?: string;
  readonly supportsAttachments?: boolean;
  readonly getChannels?: () => readonly WorkbenchComposerChannel[];
}

export interface ResolvedPageAliasTarget {
  readonly page: WorkbenchPageDescriptor;
  readonly alias: WorkbenchPageAliasDescriptor;
}

export interface ResolvedDefaultPage {
  readonly pageId: string;
  readonly aliasParams: Readonly<Record<string, string>>;
}

export interface WorkbenchPageRegistry {
  readonly pages: readonly WorkbenchPageDescriptor[];
  readonly byId: ReadonlyMap<string, WorkbenchPageDescriptor>;
  readonly aliasById: ReadonlyMap<string, ResolvedPageAliasTarget>;
  readonly primaryNavPages: readonly WorkbenchPageDescriptor[];
  readonly actionNavPages: readonly WorkbenchPageDescriptor[];
  /** Ordered enabled nav pages (`primary` then `actions`) indexed by 1-based `layout.switch_view`. */
  readonly orderedNavPages: readonly WorkbenchPageDescriptor[];
  /** Map from owned `widget`/`detailWidget` kind -> owning page descriptor. */
  readonly byWidgetKind: ReadonlyMap<string, WorkbenchPageDescriptor>;
  /** Union of all owned param keys across enabled pages (deterministic registration order). */
  readonly managedParams: ReadonlySet<string>;
}

/** Workbench's sole built-in page (`plugins/workbench/plugin.toml` `[[ui.pages]]` `id = "settings"`). */
export const SETTINGS_PAGE_DESCRIPTOR: WorkbenchPageDescriptor = Object.freeze({
  id: SETTINGS_PAGE_ID,
  plugin: WORKBENCH_PLUGIN,
  title: 'Settings',
  description: 'Open rolled-up core & plugin Settings.',
  icon: 'settings',
  ariaLabel: 'Settings',
  nav: 'actions',
  navOrder: 100,
  defaultPriority: SETTINGS_FALLBACK_PRIORITY,
  mode: 'module',
  layout: 'pane',
  widget: 'workbench.settings',
  params: Object.freeze(['section', 'q', 'modified']),
  paramDefaults: Object.freeze({}),
  filterParams: Object.freeze(['q', 'modified']),
  keepInactiveFilters: false,
  unwindParams: Object.freeze(['section']),
  aliases: Object.freeze([]),
  slash: 'settings',
  slashArgParam: 'section',
  omnibox: true,
  focus: true,
  search: Object.freeze({
    enabled: true,
    label: 'Settings',
    placeholder: 'Search settings, keys, values\u2026',
    icon: 'settings',
  }),
  pluginOmniboxEnabled: true,
  builtin: true,
});

/** Workbench's built-in primary-nav Omnibox Drafts page (lazy-loaded, shell-secondary fallback). */
export const DRAFTS_PAGE_DESCRIPTOR: WorkbenchPageDescriptor = Object.freeze({
  id: DRAFTS_PAGE_ID,
  plugin: WORKBENCH_PLUGIN,
  title: 'Drafts',
  description: 'Browse, resume, or discard unsent Omnibox drafts.',
  icon: 'edit',
  ariaLabel: 'Drafts',
  nav: 'primary',
  navOrder: 22,
  defaultPriority: 999,
  mode: 'module',
  layout: 'pane',
  widget: 'workbench.drafts',
  params: Object.freeze(['q']),
  paramDefaults: Object.freeze({}),
  filterParams: Object.freeze(['q']),
  keepInactiveFilters: false,
  unwindParams: Object.freeze([]),
  aliases: Object.freeze([]),
  slash: 'drafts',
  slashArgParam: 'q',
  omnibox: true,
  focus: true,
  search: Object.freeze({
    enabled: true,
    label: 'Drafts',
    placeholder: 'Search drafts\u2026',
    icon: 'edit',
  }),
  pluginOmniboxEnabled: true,
  builtin: true,
});

/** Projects the local saved-draft count into the Drafts nav page-hook indicator (`null` when `< 1`). */
export function formatDraftsNavIndicator(count: number): ChromeIndicator | null {
  const n = Number.isFinite(count) && count >= 1 ? Math.floor(count) : 0;
  if (n === 0) return null;
  const label = `Drafts \u00b7 ${n} saved`;
  return Object.freeze({ tone: 'accent', count: n, cap: 99, tooltip: label, ariaLabel: label });
}

const EMPTY_RECORD: Readonly<Record<string, string>> = Object.freeze({});
const DEFAULT_SPLIT_RATIOS: readonly [number, number] = Object.freeze([0.6, 0.4]);
const DEFAULT_SPLIT_MIN_SIZES: readonly [number, number] = Object.freeze([340, 300]);
const DEFAULT_DRAWER_BELOW_PX = 1120;
const DEFAULT_STACK_BELOW_PX = 768;

function isRec(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null && !Array.isArray(v);
}

function hasControlChars(s: string): boolean {
  for (let i = 0; i < s.length; i++) {
    const code = s.charCodeAt(i);
    if (code <= 0x1f || (code >= 0x7f && code <= 0x9f)) return true;
  }
  return false;
}

function cleanSingleLine(raw: unknown, maxChars: number): string | null {
  if (typeof raw !== 'string' || hasControlChars(raw)) return null;
  const trimmed = raw.trim();
  const len = [...trimmed].length;
  return len >= 1 && len <= maxChars ? trimmed : null;
}

function cleanParamValue(raw: unknown): string | null {
  if (typeof raw !== 'string' || hasControlChars(raw)) return null;
  return [...raw].length <= 64 ? raw : null;
}

/** Validates a canonical Workbench page, alias, or `/<slash>` identifier (`^[a-z][a-z0-9_-]{0,31}$`). */
export function isValidPageId(raw: unknown): raw is string {
  return typeof raw === 'string' && raw.length <= MAX_PAGE_ID_LEN && PAGE_ID_RE.test(raw);
}

/** Validates a canonical page route parameter key (`^[a-z][a-z0-9_]{0,31}$`, excluding `view`/`layout`/`token`). */
export function isValidPageParamKey(raw: unknown): raw is string {
  return typeof raw === 'string' && PARAM_KEY_RE.test(raw) && !RESERVED_PARAM_KEYS.has(raw);
}

export function isReservedPageIdForPlugin(plugin: string, id: string): boolean {
  if (plugin === WORKBENCH_PLUGIN && id === SETTINGS_PAGE_ID) return false;
  return SHELL_RESERVED_PAGE_IDS.has(id);
}

export function isReservedSlashForPlugin(plugin: string, slash: string): boolean {
  if (plugin === WORKBENCH_PLUGIN && slash === SETTINGS_PAGE_ID) return false;
  return SHELL_RESERVED_SLASH_TRIGGERS.has(slash);
}

function isOwnedWidgetKind(plugin: string, raw: unknown): raw is string {
  if (typeof raw !== 'string') return false;
  const dot = raw.indexOf('.');
  if (dot <= 0 || raw.indexOf('.', dot + 1) >= 0) return false;
  const prefix = raw.slice(0, dot);
  const seg = raw.slice(dot + 1);
  if (!WIDGET_SEG_RE.test(prefix) || !WIDGET_SEG_RE.test(seg)) return false;
  const norm = plugin.replace(/-/g, '_');
  return prefix === plugin || prefix === norm;
}

function isConfinedPluginFrameUrl(plugin: string, raw: unknown, client?: ImpClient): raw is string {
  if (typeof raw !== 'string' || !raw || hasControlChars(raw) || raw.includes('?') || raw.includes('#') || raw.includes('\\')) {
    return false;
  }
  if (client && !client.isPluginAssetUrl(raw)) return false;
  let pathname = raw;
  if (raw.startsWith('http://') || raw.startsWith('https://')) {
    if (!client) return false;
    try {
      pathname = new URL(raw).pathname;
    } catch {
      return false;
    }
  } else if (!raw.startsWith('/') || raw.startsWith('//')) {
    return false;
  }
  const marker = `/plugin-assets/${plugin}/`;
  const idx = pathname.indexOf(marker);
  if (idx < 0) return false;
  pathname = pathname.slice(idx + marker.length);
  const slash = pathname.indexOf('/');
  if (slash !== 16 || !/^[0-9a-f]{16}$/.test(pathname.slice(0, 16))) return false;
  const rel = pathname.slice(17);
  if (!rel.startsWith('ui/dist/')) return false;
  const tail = rel.slice('ui/dist/'.length);
  if (!tail || (!tail.endsWith('.js') && !tail.endsWith('.mjs'))) return false;
  const segs = tail.split('/');
  if (segs.some((s) => !s || s.startsWith('.') || !/^[A-Za-z0-9._-]+$/.test(s))) return false;
  const last = segs[segs.length - 1]!;
  const stem = last.endsWith('.mjs') ? last.slice(0, -4) : last.slice(0, -3);
  return stem.length > 0;
}

export interface ParseWorkbenchPageOptions {
  readonly plugin: string;
  readonly client?: ImpClient;
  readonly hasEntryUrl?: boolean;
  readonly pluginOmniboxEnabled?: boolean;
  readonly builtin?: boolean;
  /** Allow relaxed defaults for programmatic `initialPages`/`registerPage` input while preserving fail-closed IDs/ownership. */
  readonly allowDefaults?: boolean;
  readonly onWarn?: (message: string) => void;
}

/** Validates and normalizes a single wire or programmatic `[[ui.pages]]` descriptor (fail-closed -> `null`). */
export function parseWorkbenchPageDescriptor(
  raw: unknown,
  opts: ParseWorkbenchPageOptions,
): WorkbenchPageDescriptor | null {
  if (!isRec(raw)) return null;
  const plugin = opts.plugin.trim();
  if (!PLUGIN_IDENT_RE.test(plugin)) return null;

  const id = raw['id'];
  if (!isValidPageId(id) || isReservedPageIdForPlugin(plugin, id)) return null;

  const title = cleanSingleLine(raw['title'], 48);
  if (!title) return null;

  const description =
    raw['description'] === undefined
      ? `Open ${title}.`
      : cleanSingleLine(raw['description'], 160);
  if (!description) return null;

  const icon = raw['icon'];
  if (typeof icon !== 'string' || !ICON_SLUG_RE.test(icon)) return null;

  const ariaLabel =
    raw['ariaLabel'] === undefined
      ? title
      : cleanSingleLine(raw['ariaLabel'], 64);
  if (!ariaLabel) return null;

  const rawNav = raw['nav'] ?? 'primary';
  if (rawNav !== 'primary' && rawNav !== 'actions' && rawNav !== 'none') return null;
  const nav: WorkbenchPageNav = rawNav;

  const rawNavOrder = raw['navOrder'] ?? 50;
  if (typeof rawNavOrder !== 'number' || !Number.isInteger(rawNavOrder) || rawNavOrder < 0 || rawNavOrder > 999) {
    return null;
  }

  const isWbSettings = plugin === WORKBENCH_PLUGIN && id === SETTINGS_PAGE_ID;
  const fallbackPrio = isWbSettings ? SETTINGS_FALLBACK_PRIORITY : nav === 'primary' ? 500 : 900;
  const rawPrio = raw['defaultPriority'] ?? fallbackPrio;
  if (typeof rawPrio !== 'number' || !Number.isInteger(rawPrio) || rawPrio < 0 || rawPrio > SETTINGS_FALLBACK_PRIORITY) {
    return null;
  }
  if (rawPrio === SETTINGS_FALLBACK_PRIORITY && !isWbSettings) return null;

  const rawMode = raw['mode'] ?? 'module';
  if (rawMode !== 'module' && rawMode !== 'frame') return null;
  const mode: WorkbenchPageMode = rawMode;

  const rawLayout = raw['layout'] ?? 'pane';
  if (rawLayout !== 'pane' && rawLayout !== 'split') return null;
  const layout: WorkbenchPageLayout = rawLayout;

  let navWidget: string | undefined;
  if (raw['navWidget'] !== undefined) {
    if (mode !== 'module' || !isOwnedWidgetKind(plugin, raw['navWidget'])) return null;
    navWidget = raw['navWidget'];
  }

  let widget: string | undefined;
  let detailWidget: string | undefined;
  let frameUrl: string | undefined;
  let detailFrameUrl: string | undefined;

  if (mode === 'module') {
    if (opts.hasEntryUrl === false) return null;
    if (raw['frameUrl'] !== undefined || raw['detailFrameUrl'] !== undefined) return null;
    if (!isOwnedWidgetKind(plugin, raw['widget'])) return null;
    widget = raw['widget'];
    if (layout === 'split') {
      if (!isOwnedWidgetKind(plugin, raw['detailWidget'])) return null;
      detailWidget = raw['detailWidget'];
    } else if (raw['detailWidget'] !== undefined) {
      return null;
    }
  } else {
    if (raw['widget'] !== undefined || raw['detailWidget'] !== undefined) return null;
    if (!isConfinedPluginFrameUrl(plugin, raw['frameUrl'], opts.client)) return null;
    frameUrl = raw['frameUrl'];
    if (layout === 'split') {
      if (!isConfinedPluginFrameUrl(plugin, raw['detailFrameUrl'], opts.client)) return null;
      detailFrameUrl = raw['detailFrameUrl'];
    } else if (raw['detailFrameUrl'] !== undefined) {
      return null;
    }
  }

  const rawParams = raw['params'] ?? [];
  if (!Array.isArray(rawParams) || rawParams.length > MAX_PARAMS_PER_PAGE) return null;
  const params: string[] = [];
  const paramSet = new Set<string>();
  for (const p of rawParams) {
    if (!isValidPageParamKey(p) || paramSet.has(p)) return null;
    paramSet.add(p);
    params.push(p);
  }

  let detailTitle: string | undefined;
  let detailParam: string | undefined;
  let split: WorkbenchPageSplitDescriptor | undefined;
  if (layout === 'split') {
    const dp = raw['detailParam'];
    if (typeof dp !== 'string' || !paramSet.has(dp)) return null;
    detailParam = dp;
    const dt = raw['detailTitle'] === undefined ? title : cleanSingleLine(raw['detailTitle'], 48);
    if (!dt) return null;
    detailTitle = dt;

    const rawSplit = raw['split'];
    if (rawSplit !== undefined && !isRec(rawSplit)) return null;
    const rawRatios = rawSplit?.['ratios'];
    let ratios: readonly [number, number] = DEFAULT_SPLIT_RATIOS;
    if (rawRatios !== undefined) {
      if (!Array.isArray(rawRatios) || rawRatios.length !== 2) return null;
      const r0 = rawRatios[0];
      const r1 = rawRatios[1];
      if (
        typeof r0 !== 'number' || typeof r1 !== 'number' ||
        !Number.isFinite(r0) || !Number.isFinite(r1) ||
        r0 < 0.2 || r0 > 0.8 || r1 < 0.2 || r1 > 0.8 ||
        Math.abs(r0 + r1 - 1) > 0.001
      ) {
        return null;
      }
      ratios = Object.freeze([r0, r1]);
    }
    const rawMin = rawSplit?.['minSizesPx'];
    let minSizesPx: readonly [number, number] = DEFAULT_SPLIT_MIN_SIZES;
    if (rawMin !== undefined) {
      if (!Array.isArray(rawMin) || rawMin.length !== 2) return null;
      const m0 = rawMin[0];
      const m1 = rawMin[1];
      if (
        typeof m0 !== 'number' || typeof m1 !== 'number' ||
        !Number.isInteger(m0) || !Number.isInteger(m1) ||
        m0 < 200 || m0 > 960 || m1 < 200 || m1 > 960
      ) {
        return null;
      }
      minSizesPx = Object.freeze([m0, m1]);
    }
    const persistKey = rawSplit?.['persistKey'] ?? `page.${id}.split`;
    if (typeof persistKey !== 'string' || !PERSIST_KEY_RE.test(persistKey)) return null;
    const allowSwapFloat = rawSplit?.['allowSwapFloat'] ?? false;
    if (typeof allowSwapFloat !== 'boolean') return null;
    const drawerBelowPx = rawSplit?.['drawerBelowPx'] ?? DEFAULT_DRAWER_BELOW_PX;
    const stackBelowPx = rawSplit?.['stackBelowPx'] ?? DEFAULT_STACK_BELOW_PX;
    if (
      typeof drawerBelowPx !== 'number' || typeof stackBelowPx !== 'number' ||
      !Number.isInteger(drawerBelowPx) || !Number.isInteger(stackBelowPx) ||
      stackBelowPx <= 0 || stackBelowPx >= drawerBelowPx
    ) {
      return null;
    }
    split = Object.freeze({
      ratios,
      minSizesPx,
      persistKey,
      allowSwapFloat,
      drawerBelowPx,
      stackBelowPx,
    });
  } else if (raw['detailParam'] !== undefined || raw['detailTitle'] !== undefined || raw['split'] !== undefined) {
    return null;
  }

  const paramDefaults: Record<string, string> = {};
  if (raw['paramDefaults'] !== undefined) {
    if (!isRec(raw['paramDefaults'])) return null;
    for (const [k, v] of Object.entries(raw['paramDefaults'])) {
      if (!paramSet.has(k)) return null;
      const cv = cleanParamValue(v);
      if (cv === null) return null;
      if (cv !== '') paramDefaults[k] = cv;
    }
  }

  let scopeParam: string | undefined;
  if (raw['scopeParam'] !== undefined) {
    if (typeof raw['scopeParam'] !== 'string' || !paramSet.has(raw['scopeParam'])) return null;
    scopeParam = raw['scopeParam'];
  }

  const rawFilterParams = raw['filterParams'] ?? [];
  if (!Array.isArray(rawFilterParams)) return null;
  const filterParams: string[] = [];
  const filterSet = new Set<string>();
  for (const fp of rawFilterParams) {
    if (typeof fp !== 'string' || !paramSet.has(fp) || filterSet.has(fp)) return null;
    filterSet.add(fp);
    filterParams.push(fp);
  }

  const keepInactiveFilters = raw['keepInactiveFilters'] ?? true;
  if (typeof keepInactiveFilters !== 'boolean') return null;

  const rawUnwind = raw['unwindParams'] ?? [];
  if (!Array.isArray(rawUnwind)) return null;
  const unwindParams: string[] = [];
  const unwindSet = new Set<string>();
  if (detailParam) {
    unwindSet.add(detailParam);
    unwindParams.push(detailParam);
  }
  for (const up of rawUnwind) {
    if (typeof up !== 'string' || !paramSet.has(up)) return null;
    if (!unwindSet.has(up)) {
      unwindSet.add(up);
      unwindParams.push(up);
    }
  }

  let slash: string | undefined;
  if (raw['slash'] === undefined) {
    if (opts.allowDefaults && !isReservedSlashForPlugin(plugin, id)) {
      slash = id;
    }
  } else if (raw['slash'] === '') {
    slash = undefined;
  } else if (isValidPageId(raw['slash'])) {
    if (isReservedSlashForPlugin(plugin, raw['slash'])) {
      opts.onWarn?.(
        `[impromptu-ui] warning: plugin '${plugin}' page '${id}' reserved slash '/${raw['slash']}' dropped`,
      );
    } else {
      slash = raw['slash'];
    }
  } else {
    return null;
  }

  let slashArgParam: string | undefined;
  if (raw['slashArgParam'] !== undefined) {
    if (typeof raw['slashArgParam'] !== 'string' || !paramSet.has(raw['slashArgParam'])) return null;
    if (slash !== undefined) slashArgParam = raw['slashArgParam'];
  }

  const omnibox = raw['omnibox'] ?? true;
  const focus = raw['focus'] ?? true;
  if (typeof omnibox !== 'boolean' || typeof focus !== 'boolean') return null;

  const rawAliases = raw['aliases'] ?? [];
  if (!Array.isArray(rawAliases) || rawAliases.length > MAX_ALIASES_PER_PAGE) return null;
  const aliases: WorkbenchPageAliasDescriptor[] = [];
  const aliasIds = new Set<string>();
  for (const item of rawAliases) {
    if (!isRec(item)) return null;
    const aid = item['id'];
    if (!isValidPageId(aid) || isReservedPageIdForPlugin(plugin, aid) || aid === id || aliasIds.has(aid)) {
      return null;
    }
    aliasIds.add(aid);
    const aparams: Record<string, string> = {};
    if (item['params'] !== undefined) {
      if (!isRec(item['params'])) return null;
      for (const [k, v] of Object.entries(item['params'])) {
        if (!paramSet.has(k)) return null;
        const cv = cleanParamValue(v);
        if (cv === null) return null;
        aparams[k] = cv;
      }
    }
    const rawATitle = item['title'];
    const atitle = rawATitle === undefined ? undefined : cleanSingleLine(rawATitle, 48);
    if (rawATitle !== undefined && atitle === null) return null;
    const rawADesc = item['description'];
    const adesc = rawADesc === undefined ? undefined : cleanSingleLine(rawADesc, 160);
    if (rawADesc !== undefined && adesc === null) return null;
    let aicon: string | undefined;
    if (item['icon'] !== undefined) {
      if (typeof item['icon'] !== 'string' || !ICON_SLUG_RE.test(item['icon'])) return null;
      aicon = item['icon'];
    }
    let aslash: string | undefined;
    if (item['slash'] !== undefined && item['slash'] !== '') {
      if (!isValidPageId(item['slash'])) return null;
      if (isReservedSlashForPlugin(plugin, item['slash'])) {
        opts.onWarn?.(
          `[impromptu-ui] warning: plugin '${plugin}' alias '${aid}' reserved slash '/${item['slash']}' dropped`,
        );
      } else {
        aslash = item['slash'];
      }
    }
    let aslashArg: string | undefined;
    if (item['slashArgParam'] !== undefined) {
      if (typeof item['slashArgParam'] !== 'string' || !paramSet.has(item['slashArgParam'])) return null;
      if (aslash !== undefined) aslashArg = item['slashArgParam'];
    }
    const aomni = item['omnibox'] ?? true;
    if (typeof aomni !== 'boolean') return null;
    aliases.push(
      Object.freeze({
        id: aid,
        params: Object.freeze(aparams),
        ...(typeof atitle === 'string' ? { title: atitle } : {}),
        ...(typeof adesc === 'string' ? { description: adesc } : {}),
        ...(aicon !== undefined ? { icon: aicon } : {}),
        ...(aslash !== undefined ? { slash: aslash } : {}),
        ...(aslashArg !== undefined ? { slashArgParam: aslashArg } : {}),
        omnibox: aomni,
      }),
    );
  }

  const rawSearch = raw['search'];
  if (rawSearch !== undefined && !isRec(rawSearch)) return null;
  const searchEnabled = rawSearch?.['enabled'] ?? true;
  if (typeof searchEnabled !== 'boolean') return null;
  const searchLabel =
    rawSearch?.['label'] === undefined ? title : cleanSingleLine(rawSearch['label'], 48);
  if (!searchLabel) return null;
  const searchPlaceholder =
    rawSearch?.['placeholder'] === undefined
      ? `Search ${searchLabel}\u2026`
      : cleanSingleLine(rawSearch['placeholder'], 160);
  if (!searchPlaceholder) return null;
  const searchIcon = rawSearch?.['icon'] ?? icon;
  if (typeof searchIcon !== 'string' || !ICON_SLUG_RE.test(searchIcon)) return null;

  let detailLabel: string | undefined;
  let detailPlaceholder: string | undefined;
  let detailActionId: string | undefined;
  if (layout === 'split') {
    if (rawSearch?.['detailLabel'] !== undefined) {
      const dl = cleanSingleLine(rawSearch['detailLabel'], 48);
      if (!dl) return null;
      detailLabel = dl;
    } else if (detailTitle) {
      detailLabel = detailTitle;
    }
    if (rawSearch?.['detailPlaceholder'] !== undefined) {
      const dp = cleanSingleLine(rawSearch['detailPlaceholder'], 160);
      if (!dp) return null;
      detailPlaceholder = dp;
    } else if (detailLabel) {
      detailPlaceholder = `Search ${detailLabel}\u2026`;
    }
    if (rawSearch?.['detailActionId'] !== undefined) {
      if (!isValidPageId(rawSearch['detailActionId'])) return null;
      detailActionId = rawSearch['detailActionId'];
    }
  } else if (
    rawSearch?.['detailLabel'] !== undefined ||
    rawSearch?.['detailPlaceholder'] !== undefined ||
    rawSearch?.['detailActionId'] !== undefined
  ) {
    return null;
  }

  const search: WorkbenchPageSearchDescriptor = Object.freeze({
    enabled: searchEnabled,
    label: searchLabel,
    placeholder: searchPlaceholder,
    icon: searchIcon,
    ...(detailLabel !== undefined ? { detailLabel } : {}),
    ...(detailPlaceholder !== undefined ? { detailPlaceholder } : {}),
    ...(detailActionId !== undefined ? { detailActionId } : {}),
  });

  let offline: WorkbenchPageOfflineHint | undefined;
  if (raw['offline'] !== undefined) {
    if (!isRec(raw['offline'])) return null;
    const rawOff = raw['offline'];
    const rawNodeTiers = rawOff['nodeTagTiers'] ?? [];
    const rawRowTiers = rawOff['rowTableTiers'] ?? [];
    if (
      !Array.isArray(rawNodeTiers) || rawNodeTiers.length > 6 ||
      !Array.isArray(rawRowTiers) || rawRowTiers.length > 4
    ) {
      return null;
    }
    const nodeTagTiers: (readonly string[])[] = [];
    for (const tier of rawNodeTiers) {
      if (!Array.isArray(tier) || tier.length === 0 || tier.length > 8) return null;
      const tags: string[] = [];
      for (const tag of tier) {
        const ct = cleanSingleLine(tag, 64);
        if (!ct) return null;
        tags.push(ct);
      }
      nodeTagTiers.push(Object.freeze(tags));
    }
    const rowTableTiers: (readonly string[])[] = [];
    for (const tier of rawRowTiers) {
      if (!Array.isArray(tier) || tier.length === 0 || tier.length > 8) return null;
      const tables: string[] = [];
      for (const tb of tier) {
        if (typeof tb !== 'string' || !TABLE_IDENT_RE.test(tb)) return null;
        tables.push(tb);
      }
      rowTableTiers.push(Object.freeze(tables));
    }
    const rowBudgetPct = rawOff['rowBudgetPct'] ?? 25;
    const edgeBudgetPct = rawOff['edgeBudgetPct'] ?? 15;
    if (
      typeof rowBudgetPct !== 'number' || typeof edgeBudgetPct !== 'number' ||
      !Number.isInteger(rowBudgetPct) || !Number.isInteger(edgeBudgetPct) ||
      rowBudgetPct < 0 || rowBudgetPct > 90 ||
      edgeBudgetPct < 0 || edgeBudgetPct > 50 ||
      rowBudgetPct + edgeBudgetPct > 95
    ) {
      return null;
    }
    offline = Object.freeze({
      ...(nodeTagTiers.length > 0 ? { nodeTagTiers: Object.freeze(nodeTagTiers) } : {}),
      ...(rowTableTiers.length > 0 ? { rowTableTiers: Object.freeze(rowTableTiers) } : {}),
      rowBudgetPct,
      edgeBudgetPct,
    });
  }

  return Object.freeze({
    id,
    plugin,
    title,
    description,
    icon,
    ariaLabel,
    nav,
    navOrder: rawNavOrder,
    ...(navWidget !== undefined ? { navWidget } : {}),
    defaultPriority: rawPrio,
    mode,
    layout,
    ...(widget !== undefined ? { widget } : {}),
    ...(detailWidget !== undefined ? { detailWidget } : {}),
    ...(frameUrl !== undefined ? { frameUrl } : {}),
    ...(detailFrameUrl !== undefined ? { detailFrameUrl } : {}),
    ...(detailTitle !== undefined ? { detailTitle } : {}),
    ...(detailParam !== undefined ? { detailParam } : {}),
    ...(split !== undefined ? { split } : {}),
    params: Object.freeze(params),
    paramDefaults: Object.freeze(paramDefaults),
    ...(scopeParam !== undefined ? { scopeParam } : {}),
    filterParams: Object.freeze(filterParams),
    keepInactiveFilters,
    unwindParams: Object.freeze(unwindParams),
    aliases: Object.freeze(aliases),
    ...(slash !== undefined ? { slash } : {}),
    ...(slashArgParam !== undefined ? { slashArgParam } : {}),
    omnibox,
    focus,
    search,
    ...(offline !== undefined ? { offline } : {}),
    pluginOmniboxEnabled: opts.pluginOmniboxEnabled ?? true,
    ...(opts.builtin !== undefined ? { builtin: opts.builtin } : {}),
  });
}

/** Normalizes programmatic `WorkbenchPageInput` (inferring `plugin` from `widget` prefix or `'workbench'` for `settings`). */
export function normalizeWorkbenchPageInput(
  input: WorkbenchPageInput,
  onWarn?: (message: string) => void,
): WorkbenchPageDescriptor | null {
  const inferredPlugin =
    input.plugin ??
    (input.id === SETTINGS_PAGE_ID
      ? WORKBENCH_PLUGIN
      : typeof input.widget === 'string' && input.widget.includes('.')
        ? input.widget.slice(0, input.widget.indexOf('.'))
        : input.id);
  return parseWorkbenchPageDescriptor(input, {
    plugin: inferredPlugin,
    allowDefaults: true,
    ...(input.pluginOmniboxEnabled !== undefined ? { pluginOmniboxEnabled: input.pluginOmniboxEnabled } : {}),
    ...(input.builtin !== undefined ? { builtin: input.builtin } : {}),
    ...(onWarn ? { onWarn } : {}),
  });
}

/** Serializes a validated `WorkbenchPageDescriptor` back into canonical wire JSON for `snap:mvp_plugins`. */
export function serializeWorkbenchPageForCache(page: WorkbenchPageDescriptor): JsonObject {
  const out: Record<string, JsonValue> = {
    id: page.id,
    title: page.title,
    description: page.description,
    icon: page.icon,
    ariaLabel: page.ariaLabel,
    nav: page.nav,
    navOrder: page.navOrder,
    defaultPriority: page.defaultPriority,
    mode: page.mode,
    layout: page.layout,
    keepInactiveFilters: page.keepInactiveFilters,
    omnibox: page.omnibox,
    focus: page.focus,
    search: {
      enabled: page.search.enabled,
      label: page.search.label,
      placeholder: page.search.placeholder,
      icon: page.search.icon,
      ...(page.search.detailLabel !== undefined ? { detailLabel: page.search.detailLabel } : {}),
      ...(page.search.detailPlaceholder !== undefined ? { detailPlaceholder: page.search.detailPlaceholder } : {}),
      ...(page.search.detailActionId !== undefined ? { detailActionId: page.search.detailActionId } : {}),
    },
  };
  if (page.navWidget !== undefined) out['navWidget'] = page.navWidget;
  if (page.widget !== undefined) out['widget'] = page.widget;
  if (page.detailWidget !== undefined) out['detailWidget'] = page.detailWidget;
  if (page.frameUrl !== undefined) out['frameUrl'] = page.frameUrl;
  if (page.detailFrameUrl !== undefined) out['detailFrameUrl'] = page.detailFrameUrl;
  if (page.detailTitle !== undefined) out['detailTitle'] = page.detailTitle;
  if (page.detailParam !== undefined) out['detailParam'] = page.detailParam;
  if (page.split !== undefined) {
    out['split'] = {
      ratios: [page.split.ratios[0], page.split.ratios[1]],
      minSizesPx: [page.split.minSizesPx[0], page.split.minSizesPx[1]],
      persistKey: page.split.persistKey,
      allowSwapFloat: page.split.allowSwapFloat,
      drawerBelowPx: page.split.drawerBelowPx,
      stackBelowPx: page.split.stackBelowPx,
    };
  }
  if (page.params.length > 0) out['params'] = [...page.params];
  if (Object.keys(page.paramDefaults).length > 0) out['paramDefaults'] = { ...page.paramDefaults };
  if (page.scopeParam !== undefined) out['scopeParam'] = page.scopeParam;
  if (page.filterParams.length > 0) out['filterParams'] = [...page.filterParams];
  if (page.unwindParams.length > 0) out['unwindParams'] = [...page.unwindParams];
  if (page.aliases.length > 0) {
    out['aliases'] = page.aliases.map((a): JsonValue => ({
      id: a.id,
      ...(Object.keys(a.params).length > 0 ? { params: { ...a.params } } : {}),
      ...(a.title !== undefined ? { title: a.title } : {}),
      ...(a.description !== undefined ? { description: a.description } : {}),
      ...(a.icon !== undefined ? { icon: a.icon } : {}),
      ...(a.slash !== undefined ? { slash: a.slash } : {}),
      ...(a.slashArgParam !== undefined ? { slashArgParam: a.slashArgParam } : {}),
      omnibox: a.omnibox,
    }));
  }
  if (page.slash !== undefined) out['slash'] = page.slash;
  else out['slash'] = '';
  if (page.slashArgParam !== undefined) out['slashArgParam'] = page.slashArgParam;
  if (page.offline !== undefined) {
    out['offline'] = {
      ...(page.offline.nodeTagTiers && page.offline.nodeTagTiers.length > 0
        ? { nodeTagTiers: page.offline.nodeTagTiers.map((t) => [...t]) }
        : {}),
      ...(page.offline.rowTableTiers && page.offline.rowTableTiers.length > 0
        ? { rowTableTiers: page.offline.rowTableTiers.map((t) => [...t]) }
        : {}),
      rowBudgetPct: page.offline.rowBudgetPct ?? 25,
      edgeBudgetPct: page.offline.edgeBudgetPct ?? 15,
    };
  }
  return out;
}

function pagePrecedenceRank(p: WorkbenchPageDescriptor): number {
  if (p.plugin === WORKBENCH_PLUGIN) return 0;
  if (p.builtin !== false) return 1;
  return 2;
}

/**
 * Deterministic 3-pass cross-plugin collision resolution (`specs/workbench.md` §7.5 #3),
 * mirroring `resolve_mvp_plugin_pages` in `ui/src/mvp_pages.rs`:
 *   1. `workbench` first (`settings` unoverridable), then `builtin !== false`, then lexical `plugin`, then declaration order.
 *   2. Pass 1 claims primary `page.id`; Pass 2 claims `aliases[*].id` (never shadowing any primary ID);
 *      Pass 3 claims `/<slash>` triggers (primary before alias).
 */
export function resolveWorkbenchPages(
  candidates: readonly WorkbenchPageDescriptor[],
  onWarn?: (message: string) => void,
): readonly WorkbenchPageDescriptor[] {
  const indexed = candidates.map((page, idx) => ({ page, idx }));
  indexed.sort((a, b) => {
    const ra = pagePrecedenceRank(a.page);
    const rb = pagePrecedenceRank(b.page);
    if (ra !== rb) return ra - rb;
    const pc = a.page.plugin.localeCompare(b.page.plugin);
    if (pc !== 0) return pc;
    return a.idx - b.idx;
  });

  // Enforce per-plugin cap (<= 8 pages) and Pass 1 primary page IDs.
  const perPluginCount = new Map<string, number>();
  const idOwners = new Map<string, string>();
  const pass1: WorkbenchPageDescriptor[] = [];
  for (const { page } of indexed) {
    const count = perPluginCount.get(page.plugin) ?? 0;
    if (count >= MAX_PAGES_PER_PLUGIN) {
      onWarn?.(
        `[impromptu-ui] warning: plugin '${page.plugin}' exceeds ${MAX_PAGES_PER_PLUGIN} [[ui.pages]]; dropping '${page.id}'`,
      );
      continue;
    }
    const owner = idOwners.get(page.id);
    if (owner !== undefined) {
      onWarn?.(
        `[impromptu-ui] warning: plugin '${page.plugin}' duplicate [[ui.pages]] id '${page.id}' ignored (owned by '${owner}')`,
      );
      continue;
    }
    perPluginCount.set(page.plugin, count + 1);
    idOwners.set(page.id, page.plugin);
    pass1.push(page);
  }

  // Pass 2: alias IDs never shadow any primary page ID.
  const pass2 = pass1.map((page) => {
    if (page.aliases.length === 0) return page;
    let changed = false;
    const kept: WorkbenchPageAliasDescriptor[] = [];
    for (const alias of page.aliases) {
      const owner = idOwners.get(alias.id);
      if (owner !== undefined) {
        changed = true;
        onWarn?.(
          `[impromptu-ui] warning: plugin '${page.plugin}' duplicate [[ui.pages.aliases]] id '${alias.id}' on page '${page.id}' ignored (owned by '${owner}')`,
        );
        continue;
      }
      idOwners.set(alias.id, page.plugin);
      kept.push(alias);
    }
    return changed ? Object.freeze({ ...page, aliases: Object.freeze(kept) }) : page;
  });

  // Pass 3: slash triggers (primary before alias, in bundle precedence order).
  const slashOwners = new Map<string, string>();
  const pass3Primary = pass2.map((page) => {
    if (page.slash === undefined) return page;
    const owner = slashOwners.get(page.slash);
    if (owner !== undefined) {
      onWarn?.(
        `[impromptu-ui] warning: plugin '${page.plugin}' duplicate [[ui.pages]] slash '/${page.slash}' on page '${page.id}' ignored (owned by '${owner}')`,
      );
      const { slash: _s, slashArgParam: _a, ...rest } = page;
      return Object.freeze(rest);
    }
    slashOwners.set(page.slash, page.plugin);
    return page;
  });

  const resolved = pass3Primary.map((page) => {
    if (page.aliases.length === 0) return page;
    let changed = false;
    const aliases = page.aliases.map((alias) => {
      if (alias.slash === undefined) return alias;
      const owner = slashOwners.get(alias.slash);
      if (owner !== undefined) {
        changed = true;
        onWarn?.(
          `[impromptu-ui] warning: plugin '${page.plugin}' duplicate [[ui.pages.aliases]] slash '/${alias.slash}' on alias '${alias.id}' ignored (owned by '${owner}')`,
        );
        const { slash: _s, slashArgParam: _a, ...rest } = alias;
        return Object.freeze(rest);
      }
      slashOwners.set(alias.slash, page.plugin);
      return alias;
    });
    return changed ? Object.freeze({ ...page, aliases: Object.freeze(aliases) }) : page;
  });

  return Object.freeze(resolved);
}

/** Builds a fast immutable `WorkbenchPageRegistry` over resolved pages. */
export function buildWorkbenchPageRegistry(
  pages: readonly WorkbenchPageDescriptor[],
  onWarn?: (message: string) => void,
): WorkbenchPageRegistry {
  const resolved = resolveWorkbenchPages(pages, onWarn);
  const byId = new Map<string, WorkbenchPageDescriptor>();
  const aliasById = new Map<string, ResolvedPageAliasTarget>();
  const byWidgetKind = new Map<string, WorkbenchPageDescriptor>();
  const managedParams = new Set<string>();
  const primaryNav: WorkbenchPageDescriptor[] = [];
  const actionNav: WorkbenchPageDescriptor[] = [];

  for (const page of resolved) {
    byId.set(page.id, page);
    for (const alias of page.aliases) {
      aliasById.set(alias.id, Object.freeze({ page, alias }));
    }
    if (page.widget) byWidgetKind.set(page.widget, page);
    if (page.detailWidget) byWidgetKind.set(page.detailWidget, page);
    for (const p of page.params) managedParams.add(p);
    if (page.nav === 'primary') primaryNav.push(page);
    else if (page.nav === 'actions') actionNav.push(page);
  }

  const byNavOrder = (a: WorkbenchPageDescriptor, b: WorkbenchPageDescriptor): number =>
    a.navOrder - b.navOrder || a.id.localeCompare(b.id);
  primaryNav.sort(byNavOrder);
  actionNav.sort(byNavOrder);
  const primaryNavPages = Object.freeze(primaryNav);
  const actionNavPages = Object.freeze(actionNav);
  const orderedNavPages = Object.freeze([...primaryNavPages, ...actionNavPages]);

  return Object.freeze({
    pages: resolved,
    byId,
    aliasById,
    primaryNavPages,
    actionNavPages,
    orderedNavPages,
    byWidgetKind,
    managedParams,
  });
}

function compareAscii(a: string, b: string): number {
  return a < b ? -1 : a > b ? 1 : 0;
}

function isShellSecondary(p: WorkbenchPageDescriptor): boolean {
  return p.plugin === WORKBENCH_PLUGIN && p.id !== SETTINGS_PAGE_ID;
}

function compareDefaultPriority(a: WorkbenchPageDescriptor, b: WorkbenchPageDescriptor): number {
  return (
    Number(isShellSecondary(a)) - Number(isShellSecondary(b))
    || a.defaultPriority - b.defaultPriority
    || a.navOrder - b.navOrder
    || compareAscii(a.id, b.id)
    || compareAscii(a.plugin, b.plugin)
  );
}

/**
 * Resolves the active route's target page descriptor using the canonical S3a/S4d precedence:
 * explicit `?view=` primary ID -> alias ID -> configured `default_view` (primary -> alias) ->
 * lowest `(defaultPriority, navOrder, id, plugin)`.
 */
export function resolveActiveRoutePage(
  pagesOrRegistry: readonly WorkbenchPageDescriptor[] | WorkbenchPageRegistry,
  requestedView = '',
  configuredDefault = '',
): WorkbenchPageDescriptor | undefined {
  const reg = Array.isArray(pagesOrRegistry)
    ? buildWorkbenchPageRegistry(pagesOrRegistry as readonly WorkbenchPageDescriptor[])
    : (pagesOrRegistry as WorkbenchPageRegistry);
  const req = requestedView.trim().toLowerCase();
  if (req) {
    const direct = reg.byId.get(req);
    if (direct) return direct;
    const aliased = reg.aliasById.get(req);
    if (aliased) return aliased.page;
  }
  const defId = resolveDefaultPage(reg, configuredDefault).pageId;
  return defId ? reg.byId.get(defId) : undefined;
}

/** Resolves the landing page (and any alias default params) from enabled pages + optional configured `default_view`. */
export function resolveDefaultPage(
  pagesOrRegistry: readonly WorkbenchPageDescriptor[] | WorkbenchPageRegistry,
  configuredDefault = '',
): ResolvedDefaultPage {
  const reg = Array.isArray(pagesOrRegistry)
    ? buildWorkbenchPageRegistry(pagesOrRegistry as readonly WorkbenchPageDescriptor[])
    : (pagesOrRegistry as WorkbenchPageRegistry);
  const cfg = configuredDefault.trim();
  if (cfg) {
    const direct = reg.byId.get(cfg);
    if (direct) return { pageId: direct.id, aliasParams: EMPTY_RECORD };
    const aliased = reg.aliasById.get(cfg);
    if (aliased) return { pageId: aliased.page.id, aliasParams: aliased.alias.params };
  }
  if (reg.pages.length === 0) return { pageId: '', aliasParams: EMPTY_RECORD };
  let best = reg.pages[0]!;
  for (let i = 1; i < reg.pages.length; i++) {
    const cand = reg.pages[i]!;
    if (compareDefaultPriority(cand, best) < 0) best = cand;
  }
  return { pageId: best.id, aliasParams: EMPTY_RECORD };
}

/** Normative `resolveDefaultPageId(pages, configuredDefault)` (`specs/workbench.md` §7.3 #2). */
export function resolveDefaultPageId(
  pagesOrRegistry: readonly WorkbenchPageDescriptor[] | WorkbenchPageRegistry,
  configuredDefault = '',
): string {
  return resolveDefaultPage(pagesOrRegistry, configuredDefault).pageId;
}

/** Returns the default string value for `key` on `page` (`''` when unset). */
export function pageParamDefault(page: WorkbenchPageDescriptor | undefined, key: string): string {
  return page?.paramDefaults[key] ?? '';
}

/** True when a split page's `detailParam` is currently non-empty in `params`. */
export function isPageDetailOpen(
  page: WorkbenchPageDescriptor | undefined,
  params: Readonly<Record<string, string>>,
): boolean {
  if (!page || page.layout !== 'split' || !page.detailParam) return false;
  const val = params[page.detailParam] ?? '';
  return val !== '' && val !== pageParamDefault(page, page.detailParam);
}

/** Resolves whether a split page's search targets the open detail pane (stacked `< stackBelowPx`, focused, or omnibox-targeted) or the primary pane. */
export function resolvePageSearchScope(opts: {
  readonly page: WorkbenchPageDescriptor | undefined;
  readonly params: Readonly<Record<string, string>>;
  readonly viewportWidth: number;
  readonly detailHidden?: boolean;
  readonly detailFocused?: boolean;
  readonly detailTargeted?: boolean;
}): 'page' | 'detail' {
  const { page } = opts;
  if (!page || page.layout !== 'split' || !page.detailParam || opts.detailHidden) return 'page';
  if (!isPageDetailOpen(page, opts.params)) return 'page';
  const stackBelow = page.split?.stackBelowPx ?? DEFAULT_STACK_BELOW_PX;
  return opts.viewportWidth < stackBelow || opts.detailFocused || opts.detailTargeted ? 'detail' : 'page';
}

/** Deterministic DOM id for a page's primary `<imp-pane>` (or single-pane container). */
export function pagePrimaryPaneId(page: WorkbenchPageDescriptor): string {
  return page.layout === 'split' ? `pane-${page.id}` : page.id;
}

/** Deterministic DOM id for a split page's detail `<imp-pane>`. */
export function pageDetailPaneId(page: WorkbenchPageDescriptor): string {
  return `pane-${page.id}-detail`;
}

/** True when `registry` has zero non-shell workspace pages enabled (zero-plugin workspace state). */
export function hasOnlySettingsPage(registry: WorkbenchPageRegistry): boolean {
  return registry.pages.length > 0 && registry.pages.every((p) => p.id === SETTINGS_PAGE_ID || isShellSecondary(p));
}

export const MAX_NAV_LAYOUT_ITEMS = 64;
export const MIN_MOBILE_NAV_SLOT_PX = 44;
export const MAX_MOBILE_NAV_SLOTS = 8;
export const NAV_OS_EDGE_GUARD_PX = 20;

/** Persisted shared desktop/mobile nav customization (ordered pinned IDs + explicit unpins). */
export interface WorkbenchNavLayout {
  readonly pinned: readonly string[];
  readonly unpinned: readonly string[];
}

/** Minimal nav-orderable item descriptor shared by pages and nav rendering. */
export interface WorkbenchNavItem {
  readonly id: string;
  readonly nav: WorkbenchPageNav;
  readonly navOrder: number;
}

/** Resolved effective nav partition for a set of currently enabled items. */
export interface ResolvedWorkbenchNav<T extends WorkbenchNavItem = WorkbenchNavItem> {
  readonly pinned: readonly T[];
  readonly unpinned: readonly T[];
  readonly defaults: readonly T[];
  readonly customized: boolean;
  readonly canUnpin: boolean;
}

/** Result of a pure nav layout mutation. */
export interface WorkbenchNavMutation {
  readonly layout: WorkbenchNavLayout | null;
  readonly changed: boolean;
  readonly reason?: 'unchanged' | 'last_pinned' | 'unknown';
}

/** Visible vs. overflowed partition for the horizontal mobile nav bar. */
export interface MobileNavSplit<T> {
  readonly visible: readonly T[];
  readonly overflow: readonly T[];
}

const navRank = (nav: WorkbenchPageNav): number => (nav === 'primary' ? 0 : nav === 'actions' ? 1 : 2);

const compareDefaultNav = (a: WorkbenchNavItem, b: WorkbenchNavItem): number =>
  navRank(a.nav) - navRank(b.nav) || a.navOrder - b.navOrder || a.id.localeCompare(b.id);

const isNavigablePageId = (id: unknown): id is string =>
  typeof id === 'string'
  && PAGE_ID_RE.test(id)
  && id !== 'constructor'
  && id !== 'prototype'
  && (id === SETTINGS_PAGE_ID || !SHELL_RESERVED_PAGE_IDS.has(id));

const sameIdList = (a: readonly string[], b: readonly string[]): boolean =>
  a.length === b.length && a.every((id, i) => id === b[i]);

/** Fail-closed normalizer for persisted nav layouts; strips reserved/invalid IDs and duplicates. */
export function normalizeWorkbenchNavLayout(raw: unknown): WorkbenchNavLayout | null {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return null;
  const rec = raw as Record<string, unknown>;
  const pinned: string[] = [];
  const pinnedSet = new Set<string>();
  if (Array.isArray(rec['pinned'])) {
    for (const entry of rec['pinned']) {
      if (!isNavigablePageId(entry) || pinnedSet.has(entry)) continue;
      pinnedSet.add(entry);
      pinned.push(entry);
      if (pinned.length >= MAX_NAV_LAYOUT_ITEMS) break;
    }
  }
  const unpinned: string[] = [];
  const unpinnedSet = new Set<string>();
  if (Array.isArray(rec['unpinned'])) {
    for (const entry of rec['unpinned']) {
      if (!isNavigablePageId(entry) || pinnedSet.has(entry) || unpinnedSet.has(entry)) continue;
      unpinnedSet.add(entry);
      unpinned.push(entry);
      if (unpinned.length >= MAX_NAV_LAYOUT_ITEMS) break;
    }
  }
  if (pinned.length === 0 && unpinned.length === 0) return null;
  return Object.freeze({ pinned: Object.freeze(pinned), unpinned: Object.freeze(unpinned) });
}

/** Structural equality for normalized (or nullish) nav layouts. */
export function sameWorkbenchNavLayout(
  a: WorkbenchNavLayout | null | undefined,
  b: WorkbenchNavLayout | null | undefined,
): boolean {
  const na = a ?? null;
  const nb = b ?? null;
  if (na === nb) return true;
  if (!na || !nb) return false;
  return sameIdList(na.pinned, nb.pinned) && sameIdList(na.unpinned, nb.unpinned);
}

function indexNavItems<T extends WorkbenchNavItem>(items: readonly T[]): {
  readonly byId: Map<string, T>;
  readonly sorted: T[];
  readonly defaults: T[];
} {
  const byId = new Map<string, T>();
  for (const item of items) {
    if (!isNavigablePageId(item.id) || byId.has(item.id)) continue;
    byId.set(item.id, item);
  }
  const sorted = [...byId.values()].sort(compareDefaultNav);
  const defaults = sorted.filter((item) => item.nav !== 'none');
  return { byId, sorted, defaults };
}

function findTrailingActionsStart(pinned: readonly WorkbenchNavItem[]): number {
  let idx = pinned.length;
  while (idx > 0 && pinned[idx - 1]!.nav === 'actions') idx -= 1;
  return idx;
}

function findDefaultInsertIndex<T extends WorkbenchNavItem>(
  pinned: readonly T[],
  defaults: readonly T[],
  item: T,
): number {
  if (pinned.length === 0) return 0;
  if (item.nav === 'none') return findTrailingActionsStart(pinned);
  const defIdx = defaults.findIndex((d) => d.id === item.id);
  if (defIdx >= 0) {
    for (let i = defIdx - 1; i >= 0; i -= 1) {
      const pred = defaults[i]!;
      if (item.nav === 'actions' && pred.nav !== 'actions') break;
      const pos = pinned.findIndex((p) => p.id === pred.id);
      if (pos >= 0) return pos + 1;
    }
    for (let i = defIdx + 1; i < defaults.length; i += 1) {
      const succ = defaults[i]!;
      const pos = pinned.findIndex((p) => p.id === succ.id);
      if (pos >= 0) return pos;
    }
  }
  return item.nav === 'actions' ? pinned.length : findTrailingActionsStart(pinned);
}

function resolvePinnedFromClean<T extends WorkbenchNavItem>(
  byId: ReadonlyMap<string, T>,
  sorted: readonly T[],
  defaults: readonly T[],
  pinnedIds: readonly string[],
  unpinnedIds: readonly string[],
): T[] {
  if (sorted.length === 0) return [];
  const unpinnedSet = new Set(unpinnedIds);
  const pinned: T[] = [];
  const pinnedSet = new Set<string>();
  for (const id of pinnedIds) {
    const item = byId.get(id);
    if (!item || unpinnedSet.has(id) || pinnedSet.has(id)) continue;
    pinnedSet.add(id);
    pinned.push(item);
  }
  for (const item of defaults) {
    if (pinnedSet.has(item.id) || unpinnedSet.has(item.id)) continue;
    const at = findDefaultInsertIndex(pinned, defaults, item);
    pinned.splice(at, 0, item);
    pinnedSet.add(item.id);
  }
  if (pinned.length === 0) {
    pinned.push(defaults[0] ?? sorted[0]!);
  }
  return pinned;
}

/** Resolves ordered pinned and unpinned nav items, preserving >= 1 pinned view and inserting new defaults cleanly. */
export function resolveWorkbenchNav<T extends WorkbenchNavItem>(
  items: readonly T[],
  layout: WorkbenchNavLayout | null | undefined,
): ResolvedWorkbenchNav<T> {
  const { byId, sorted, defaults } = indexNavItems(items);
  if (sorted.length === 0) {
    return Object.freeze({
      pinned: Object.freeze([]),
      unpinned: Object.freeze([]),
      defaults: Object.freeze([]),
      customized: false,
      canUnpin: false,
    });
  }
  const clean = layout ? normalizeWorkbenchNavLayout(layout) : null;
  const pinned = resolvePinnedFromClean(byId, sorted, defaults, clean?.pinned ?? [], clean?.unpinned ?? []);
  const pinnedSet = new Set(pinned.map((item) => item.id));
  const unpinned = sorted.filter((item) => !pinnedSet.has(item.id));
  const defaultPinned = defaults.length > 0 ? defaults : [sorted[0]!];
  const customized = clean !== null
    && (pinned.length !== defaultPinned.length || pinned.some((item, i) => item.id !== defaultPinned[i]!.id));
  return Object.freeze({
    pinned: Object.freeze(pinned),
    unpinned: Object.freeze(unpinned),
    defaults: Object.freeze(defaults),
    customized,
    canUnpin: pinned.length > 1,
  });
}

function mergeWithAbsentPinned(
  prevPinned: readonly string[],
  nextEnabled: readonly string[],
  enabledIds: ReadonlyMap<string, unknown>,
): string[] {
  const absent: Array<{ readonly id: string; readonly before: number }> = [];
  let seenEnabled = 0;
  for (const id of prevPinned) {
    if (enabledIds.has(id)) seenEnabled += 1;
    else absent.push({ id, before: seenEnabled });
  }
  if (absent.length === 0) return [...nextEnabled];
  const out = [...nextEnabled];
  let inserted = 0;
  for (const entry of absent) {
    const at = Math.min(out.length, entry.before + inserted);
    out.splice(at, 0, entry.id);
    inserted += 1;
  }
  return out;
}

/** Drops redundant order or stale `nav = "none"` unpins while keeping absent/disabled plugin entries intact. */
export function compactWorkbenchNavLayout(
  items: readonly WorkbenchNavItem[],
  layout: WorkbenchNavLayout | null | undefined,
): WorkbenchNavLayout | null {
  const clean = layout ? normalizeWorkbenchNavLayout(layout) : null;
  if (!clean) return null;
  const { byId, sorted, defaults } = indexNavItems(items);
  const nextUnpinned = clean.unpinned.filter((id) => {
    const item = byId.get(id);
    return !item || item.nav !== 'none';
  });
  const hasAbsentPinned = clean.pinned.some((id) => !byId.has(id));
  let nextPinned: readonly string[] = clean.pinned;
  if (!hasAbsentPinned && clean.pinned.length > 0) {
    const withOrder = resolvePinnedFromClean(byId, sorted, defaults, clean.pinned, nextUnpinned).map((x) => x.id);
    const withoutOrder = resolvePinnedFromClean(byId, sorted, defaults, [], nextUnpinned).map((x) => x.id);
    if (sameIdList(withOrder, withoutOrder)) nextPinned = [];
  }
  return normalizeWorkbenchNavLayout({ pinned: nextPinned, unpinned: nextUnpinned });
}

/** Pins or unpins a single enabled nav item while guarding the >= 1 pinned invariant. */
export function setWorkbenchNavPinned(
  items: readonly WorkbenchNavItem[],
  layout: WorkbenchNavLayout | null | undefined,
  id: string,
  pinned: boolean,
): WorkbenchNavMutation {
  const clean = layout ? normalizeWorkbenchNavLayout(layout) : null;
  const { byId, sorted, defaults } = indexNavItems(items);
  const target = isNavigablePageId(id) ? byId.get(id) : undefined;
  if (!target) return { layout: clean, changed: false, reason: 'unknown' };
  const curPinned = resolvePinnedFromClean(byId, sorted, defaults, clean?.pinned ?? [], clean?.unpinned ?? []);
  const curIdx = curPinned.findIndex((item) => item.id === id);
  const prevUnpinned = clean?.unpinned ?? [];

  if (pinned) {
    if (curIdx >= 0 && !prevUnpinned.includes(id)) {
      return { layout: clean, changed: false, reason: 'unchanged' };
    }
    const nextItems = [...curPinned];
    if (curIdx < 0) {
      nextItems.splice(findDefaultInsertIndex(nextItems, defaults, target), 0, target);
    }
    const nextPinned = mergeWithAbsentPinned(clean?.pinned ?? [], nextItems.map((x) => x.id), byId);
    const nextUnpinned = prevUnpinned.filter((entry) => entry !== id);
    const next = compactWorkbenchNavLayout(items, { pinned: nextPinned, unpinned: nextUnpinned });
    return sameWorkbenchNavLayout(clean, next)
      ? { layout: clean, changed: false, reason: 'unchanged' }
      : { layout: next, changed: true };
  }

  if (curIdx < 0) return { layout: clean, changed: false, reason: 'unchanged' };
  if (curPinned.length <= 1) return { layout: clean, changed: false, reason: 'last_pinned' };
  const nextItems = curPinned.filter((item) => item.id !== id);
  const nextPinned = mergeWithAbsentPinned(clean?.pinned ?? [], nextItems.map((x) => x.id), byId);
  const nextUnpinned = target.nav !== 'none' && !prevUnpinned.includes(id)
    ? [...prevUnpinned, id]
    : [...prevUnpinned];
  const next = compactWorkbenchNavLayout(items, { pinned: nextPinned, unpinned: nextUnpinned });
  return sameWorkbenchNavLayout(clean, next)
    ? { layout: clean, changed: false, reason: 'unchanged' }
    : { layout: next, changed: true };
}

/** Moves a pinned nav item to a clamped 0-based index among currently pinned enabled items. */
export function moveWorkbenchNavItem(
  items: readonly WorkbenchNavItem[],
  layout: WorkbenchNavLayout | null | undefined,
  id: string,
  toIndex: number,
): WorkbenchNavMutation {
  const clean = layout ? normalizeWorkbenchNavLayout(layout) : null;
  const { byId, sorted, defaults } = indexNavItems(items);
  if (!isNavigablePageId(id) || !byId.has(id)) return { layout: clean, changed: false, reason: 'unknown' };
  const curIds = resolvePinnedFromClean(byId, sorted, defaults, clean?.pinned ?? [], clean?.unpinned ?? []).map((x) => x.id);
  const from = curIds.indexOf(id);
  if (from < 0) return { layout: clean, changed: false, reason: 'unknown' };
  const clamped = Number.isFinite(toIndex) ? Math.max(0, Math.min(curIds.length - 1, Math.trunc(toIndex))) : from;
  if (clamped === from) return { layout: clean, changed: false, reason: 'unchanged' };
  const nextIds = [...curIds];
  nextIds.splice(from, 1);
  nextIds.splice(clamped, 0, id);
  const nextPinned = mergeWithAbsentPinned(clean?.pinned ?? [], nextIds, byId);
  const next = compactWorkbenchNavLayout(items, { pinned: nextPinned, unpinned: clean?.unpinned ?? [] });
  return sameWorkbenchNavLayout(clean, next)
    ? { layout: clean, changed: false, reason: 'unchanged' }
    : { layout: next, changed: true };
}

/** Steps a pinned nav item one slot earlier (`-1`) or later (`1`). */
export function stepWorkbenchNavItem(
  items: readonly WorkbenchNavItem[],
  layout: WorkbenchNavLayout | null | undefined,
  id: string,
  delta: -1 | 1,
): WorkbenchNavMutation {
  const clean = layout ? normalizeWorkbenchNavLayout(layout) : null;
  const cur = resolveWorkbenchNav(items, clean);
  const from = cur.pinned.findIndex((item) => item.id === id);
  if (from < 0) return { layout: clean, changed: false, reason: 'unknown' };
  return moveWorkbenchNavItem(items, clean, id, from + delta);
}

/** Reorders pinned nav items using a full or leading-subset ID list, keeping omitted pinned items in tail order. */
export function reorderWorkbenchNav(
  items: readonly WorkbenchNavItem[],
  layout: WorkbenchNavLayout | null | undefined,
  order: readonly string[],
): WorkbenchNavMutation {
  const clean = layout ? normalizeWorkbenchNavLayout(layout) : null;
  const { byId, sorted, defaults } = indexNavItems(items);
  const curIds = resolvePinnedFromClean(byId, sorted, defaults, clean?.pinned ?? [], clean?.unpinned ?? []).map((x) => x.id);
  const curSet = new Set(curIds);
  const nextIds: string[] = [];
  const seen = new Set<string>();
  for (const id of order) {
    if (!curSet.has(id) || seen.has(id)) continue;
    seen.add(id);
    nextIds.push(id);
  }
  for (const id of curIds) {
    if (!seen.has(id)) nextIds.push(id);
  }
  if (sameIdList(curIds, nextIds)) return { layout: clean, changed: false, reason: 'unchanged' };
  const nextPinned = mergeWithAbsentPinned(clean?.pinned ?? [], nextIds, byId);
  const next = compactWorkbenchNavLayout(items, { pinned: nextPinned, unpinned: clean?.unpinned ?? [] });
  return sameWorkbenchNavLayout(clean, next)
    ? { layout: clean, changed: false, reason: 'unchanged' }
    : { layout: next, changed: true };
}

/** Computes total horizontal mobile nav slot capacity (including trailing Customize/More) keeping >= 44px targets. */
export function resolveMobileNavCapacity(availPx: number, minSlotPx = MIN_MOBILE_NAV_SLOT_PX): number {
  const slot = Number.isFinite(minSlotPx) && minSlotPx > 0 ? minSlotPx : MIN_MOBILE_NAV_SLOT_PX;
  if (!Number.isFinite(availPx) || availPx <= 0) return 2;
  return Math.max(2, Math.min(MAX_MOBILE_NAV_SLOTS, Math.floor(availPx / slot)));
}

/** Splits ordered mobile nav items into visible and overflowed slices for a given total slot capacity. */
export function splitMobileNavItems<T>(
  items: readonly T[],
  capacity: number,
  reserveTrailing: boolean,
): MobileNavSplit<T> {
  const cap = Number.isFinite(capacity) ? Math.max(2, Math.floor(capacity)) : 2;
  const maxVis = reserveTrailing ? cap - 1 : (items.length <= cap ? items.length : cap - 1);
  if (items.length <= maxVis) return { visible: items, overflow: [] };
  return { visible: items.slice(0, maxVis), overflow: items.slice(maxVis) };
}

/** True when `clientX` falls within the inclusive 20px OS horizontal edge guard. */
export function isInNavOsEdge(clientX: number, viewportWidth: number): boolean {
  return Number.isFinite(clientX)
    && Number.isFinite(viewportWidth)
    && viewportWidth > NAV_OS_EDGE_GUARD_PX * 2
    && (clientX <= NAV_OS_EDGE_GUARD_PX || clientX >= viewportWidth - NAV_OS_EDGE_GUARD_PX);
}

// ---------------------------------------------------------------------------
// 3-state view lifecycle (`active` -> `warm-frozen` -> `hibernated`, M1.4)
// ---------------------------------------------------------------------------

/** Maximum number of inactive pages kept mounted in `warm-frozen` LRU state. */
export const MAX_WARM_FROZEN_VIEWS = 2;
/** Strict exclusive upper bound (`< 64 KiB`) on serialized UTF-8 bytes per hibernated L1 snapshot. */
export const MAX_HIBERNATED_SNAPSHOT_BYTES = 64 * 1024;
/** Maximum number of hibernated L1 snapshots retained simultaneously (LRU-evicted). */
export const MAX_HIBERNATED_VIEWS = 32;
/** Non-bubbling CustomEvent dispatched on a view container and its slot hosts on lifecycle transitions. */
export const WORKBENCH_VIEW_LIFECYCLE_EVENT = 'imp-wb-view-lifecycle' as const;

/** Lifecycle state of a tracked Workbench view. */
export type WorkbenchViewLifecycleState = 'active' | 'warm-frozen' | 'hibernated';

/** Viewport dimensions and resolved theme signature recorded when a view freezes. */
export interface WorkbenchViewportStamp {
  readonly width: number;
  readonly height: number;
  readonly themeKey: string;
}

/** Event payload emitted on `WORKBENCH_VIEW_LIFECYCLE_EVENT` and `onViewStateChange`. */
export interface WorkbenchViewLifecycleEventDetail {
  readonly pageId: string;
  readonly state: WorkbenchViewLifecycleState;
  readonly dirty: boolean;
  readonly viewportChanged: boolean;
  readonly themeChanged: boolean;
  readonly needsLayoutSync: boolean;
}

/** Captured non-secret inline input or textarea draft value and selection range. */
export interface WorkbenchFieldDraftSnapshot {
  readonly key: string;
  readonly value: string;
  readonly selectionStart?: number;
  readonly selectionEnd?: number;
}

/** Unclamped view state supplied to `clampWorkbenchViewSnapshot` before hibernation. */
export interface WorkbenchViewSnapshotInput {
  readonly pageId: string;
  readonly streamKey: string;
  readonly primaryScrollTop: number | null;
  readonly detailScrollTop: number | null;
  readonly detailValue: string;
  readonly feedState?: JsonValue | null;
  readonly openDetails?: readonly string[];
  readonly fields?: readonly WorkbenchFieldDraftSnapshot[];
  readonly focusKey?: string | null;
  readonly extra?: JsonValue | null;
  readonly params?: Readonly<Record<string, string>>;
  readonly dirty?: boolean;
  readonly viewport: WorkbenchViewportStamp;
  readonly capturedAtMs?: number;
}

/** Frozen, UTF-8 byte-bounded L1 snapshot retained for a hibernated view. */
export interface WorkbenchViewSnapshot {
  readonly pageId: string;
  readonly streamKey: string;
  readonly primaryScrollTop: number | null;
  readonly detailScrollTop: number | null;
  readonly detailValue: string;
  readonly feedState?: JsonValue;
  readonly openDetails?: readonly string[];
  readonly fields?: readonly WorkbenchFieldDraftSnapshot[];
  readonly focusKey?: string;
  readonly extra?: JsonValue;
  readonly params?: Readonly<Record<string, string>>;
  readonly dirty: boolean;
  readonly viewport: WorkbenchViewportStamp;
  readonly bytes: number;
  readonly truncated: boolean;
  readonly capturedAtMs: number;
}

/** Result returned by `WorkbenchViewLifecycle.activate` describing freeze/evict/resume work. */
export interface WorkbenchViewTransition {
  readonly active: string;
  readonly previous: string | null;
  readonly fromState: 'cold' | WorkbenchViewLifecycleState;
  readonly freeze: string | null;
  readonly evict: readonly string[];
  readonly evictedDirty: ReadonlySet<string>;
  readonly wasDirty: boolean;
  readonly viewportChanged: boolean;
  readonly themeChanged: boolean;
  readonly needsLayoutSync: boolean;
  readonly snapshot: WorkbenchViewSnapshot | null;
}

/** Read-only diagnostic summary of active, warm-frozen, and hibernated views. */
export interface WorkbenchViewLifecycleSnapshot {
  readonly active: string | null;
  readonly warmFrozen: readonly string[];
  readonly hibernated: readonly string[];
  readonly dirty: readonly string[];
  readonly snapshotBytes: Readonly<Record<string, number>>;
  readonly totalSnapshotBytes: number;
}

/** Pure 3-state LRU lifecycle controller for Workbench views and L1 snapshots. */
export interface WorkbenchViewLifecycle {
  activate(
    pageId: string,
    viewport: WorkbenchViewportStamp,
    opts?: { readonly prevCanWarm?: boolean },
  ): WorkbenchViewTransition;
  markDirty(pageId: string): boolean;
  markHibernatedDirty(): void;
  isWarmFrozen(pageId: string): boolean;
  isDirty(pageId: string): boolean;
  getState(pageId: string): WorkbenchViewLifecycleState | 'cold';
  storeSnapshot(pageId: string, input: WorkbenchViewSnapshotInput): WorkbenchViewSnapshot | null;
  getSnapshot(pageId: string): WorkbenchViewSnapshot | null;
  clearSnapshots(): void;
  remove(pageId: string): void;
  clear(): void;
  inspect(): WorkbenchViewLifecycleSnapshot;
}

const enc = new TextEncoder();
const fz = Object.freeze;
function jlen(v: unknown): number { return enc.encode(JSON.stringify(v)).byteLength; }
function isHi(s: string, i: number): boolean { return (s.charCodeAt(i) & 0xfc00) === 0xd800; }

function truncJson(s: string, max: number): string {
  if (max <= 2 || !s) return '';
  if (jlen(s) <= max) return s;
  let lo = 0;
  let hi = s.length;
  while (lo < hi) {
    let m = (lo + hi + 1) >> 1;
    if (isHi(s, m - 1)) m--;
    if (m <= lo) {
      const nx = Math.min(s.length, lo + 2);
      if (jlen(s.slice(0, nx)) <= max) { lo = nx; continue; }
      break;
    }
    if (jlen(s.slice(0, m)) <= max) lo = m; else hi = m - 1;
  }
  return s.slice(0, lo > 0 && isHi(s, lo - 1) ? lo - 1 : lo);
}

function normScr(v: number | null | undefined): number | null {
  return typeof v === 'number' && Number.isFinite(v) && v >= 0 ? Math.round(v * 100) / 100 : null;
}
function normDim(n: number): number { return Number.isFinite(n) ? Math.max(0, Math.round(n)) : 0; }
function normVp(v: WorkbenchViewportStamp): WorkbenchViewportStamp {
  return fz({ width: normDim(v.width), height: normDim(v.height), themeKey: typeof v.themeKey === 'string' ? v.themeKey : '' });
}
function fitBytes(mk: (b: number) => WorkbenchViewSnapshot, b: number): WorkbenchViewSnapshot {
  b = jlen(mk(b));
  return fz(mk(jlen(mk(b))));
}

/**
 * Clones and clamps a hibernated view snapshot strictly below `maxBytes` UTF-8
 * bytes (default 64 KiB), dropping optional state in order: `extra` ->
 * `openDetails` -> oversized `fields` -> `feedState` -> `params` -> `focusKey`.
 */
export function clampWorkbenchViewSnapshot(
  inp: WorkbenchViewSnapshotInput,
  maxBytes = MAX_HIBERNATED_SNAPSHOT_BYTES,
): WorkbenchViewSnapshot {
  const lim = Math.max(256, Math.trunc(Number.isFinite(maxBytes) ? maxBytes : MAX_HIBERNATED_SNAPSHOT_BYTES) - 1);
  let truncated = false;
  const clone = (v: JsonValue | null | undefined): JsonValue | undefined => {
    if (v == null) return undefined;
    try { const r = JSON.stringify(v); if (r !== undefined) return JSON.parse(r) as JsonValue; } catch { /* drop */ }
    truncated = true;
    return undefined;
  };
  const clampSel = (n: number | undefined, len: number): number | undefined =>
    typeof n === 'number' && Number.isFinite(n) ? Math.max(0, Math.min(len, Math.trunc(n))) : undefined;
  const mkField = (key: string, value: string, s?: number, e?: number): WorkbenchFieldDraftSnapshot => {
    const a = clampSel(s, value.length);
    const b = clampSel(e, value.length);
    return fz({ key, value, ...(a !== undefined ? { selectionStart: a } : {}), ...(b !== undefined ? { selectionEnd: b } : {}) });
  };
  let { pageId, streamKey, detailValue } = inp;
  let viewport = normVp(inp.viewport);
  let extra = clone(inp.extra);
  let feedState = clone(inp.feedState);
  let openDetails: string[] | undefined = inp.openDetails?.filter((k) => typeof k === 'string' && k.length > 0);
  if (!openDetails?.length) openDetails = undefined;
  let fields: WorkbenchFieldDraftSnapshot[] | undefined = inp.fields
    ?.filter((f) => typeof f.key === 'string' && f.key.length > 0 && typeof f.value === 'string')
    .map((f) => mkField(f.key, f.value, f.selectionStart, f.selectionEnd));
  if (!fields?.length) fields = undefined;
  let focusKey = typeof inp.focusKey === 'string' && inp.focusKey ? inp.focusKey : undefined;
  let params: Record<string, string> | undefined;
  if (inp.params) {
    const c: Record<string, string> = {};
    for (const [k, v] of Object.entries(inp.params)) {
      if (typeof v === 'string' && k !== '__proto__' && k !== 'constructor' && k !== 'prototype') c[k] = v;
    }
    if (Object.keys(c).length) params = fz(c);
  }
  const primaryScrollTop = normScr(inp.primaryScrollTop);
  const detailScrollTop = normScr(inp.detailScrollTop);
  const dirty = Boolean(inp.dirty);
  const capturedAtMs = typeof inp.capturedAtMs === 'number' && Number.isFinite(inp.capturedAtMs) ? Math.trunc(inp.capturedAtMs) : 0;
  const mk = (bytes: number): WorkbenchViewSnapshot => ({
    pageId, streamKey, primaryScrollTop, detailScrollTop, detailValue,
    ...(feedState !== undefined ? { feedState } : {}),
    ...(openDetails ? { openDetails } : {}),
    ...(fields ? { fields } : {}),
    ...(focusKey ? { focusKey } : {}),
    ...(extra !== undefined ? { extra } : {}),
    ...(params ? { params } : {}),
    dirty, viewport, bytes, truncated, capturedAtMs,
  });
  const meas = (): number => jlen(mk(lim));
  let sz = meas();
  const drop = (fn: () => void): void => { if (sz > lim) { fn(); truncated = true; sz = meas(); } };
  if (extra !== undefined) drop(() => { extra = undefined; });
  while (openDetails && sz > lim) {
    drop(() => { openDetails!.length >>= 1; if (!openDetails!.length) openDetails = undefined; });
  }
  while (fields && sz > lim) {
    let mi = 0;
    let ml = -1;
    fields.forEach((f, i) => { const l = f.value.length + f.key.length; if (l > ml) { ml = l; mi = i; } });
    const t = fields[mi]!;
    const allow = jlen(t.value) - (sz - lim) - 8;
    const nv = allow > 2 && t.value ? truncJson(t.value, allow) : '';
    drop(() => {
      if (nv && nv.length < t.value.length) fields![mi] = mkField(t.key, nv, t.selectionStart, t.selectionEnd);
      else { fields!.splice(mi, 1); if (!fields!.length) fields = undefined; }
    });
  }
  if (feedState !== undefined) drop(() => { feedState = undefined; });
  if (params) drop(() => { params = undefined; });
  if (focusKey) drop(() => { focusKey = undefined; });
  drop(() => {
    streamKey = truncJson(streamKey, 64);
    detailValue = truncJson(detailValue, 64);
    viewport = fz({ ...viewport, themeKey: truncJson(viewport.themeKey, 64) });
    pageId = truncJson(pageId, MAX_PAGE_ID_LEN + 2);
  });
  drop(() => { streamKey = ''; detailValue = ''; viewport = fz({ ...viewport, themeKey: '' }); });
  if (openDetails) fz(openDetails);
  if (fields) fz(fields);
  return fitBytes(mk, sz);
}

/** Creates the bounded 3-state (`active` / `warm-frozen` / `hibernated`) view lifecycle tracker. */
export function createWorkbenchViewLifecycle(opts?: {
  readonly maxWarm?: number;
  readonly maxSnapshotBytes?: number;
  readonly maxHibernated?: number;
}): WorkbenchViewLifecycle {
  const maxW = Math.max(0, Math.trunc(opts?.maxWarm ?? MAX_WARM_FROZEN_VIEWS));
  const maxB = Math.max(257, Math.trunc(opts?.maxSnapshotBytes ?? MAX_HIBERNATED_SNAPSHOT_BYTES));
  const maxH = Math.max(1, Math.trunc(opts?.maxHibernated ?? MAX_HIBERNATED_VIEWS));
  const empty: ReadonlySet<string> = new Set();
  let active: string | null = null;
  const warm: Array<{ id: string; vp: WorkbenchViewportStamp; dirty: boolean }> = [];
  const hib = new Map<string, { snap: WorkbenchViewSnapshot | null; dirty: boolean }>();
  const findW = (id: string): number => warm.findIndex((w) => w.id === id);
  const takeW = (id: string) => { const i = findW(id); return i < 0 ? undefined : warm.splice(i, 1)[0]; };
  const markH = (h: { snap: WorkbenchViewSnapshot | null; dirty: boolean }): void => {
    h.dirty = true;
    const s = h.snap;
    if (s && !s.dirty) h.snap = fitBytes((bytes) => ({ ...s, dirty: true, bytes }), s.bytes);
  };
  const vpDiff = (a: WorkbenchViewportStamp, b: WorkbenchViewportStamp): [boolean, boolean] =>
    [a.width !== b.width || a.height !== b.height, a.themeKey !== b.themeKey];

  return {
    activate(pageId, rawVp, o) {
      const vp = normVp(rawVp);
      if (active === pageId) {
        return fz({
          active: pageId, previous: pageId, fromState: 'active', freeze: null, evict: fz([]),
          evictedDirty: empty, wasDirty: false, viewportChanged: false, themeChanged: false,
          needsLayoutSync: false, snapshot: null,
        });
      }
      let fromState: 'cold' | WorkbenchViewLifecycleState = 'cold';
      let wasDirty = false;
      let viewportChanged = false;
      let themeChanged = false;
      let needsLayoutSync = false;
      let snapshot: WorkbenchViewSnapshot | null = null;
      const pw = takeW(pageId);
      const ph = pw ? undefined : hib.get(pageId);
      if (pw) {
        fromState = 'warm-frozen';
        wasDirty = pw.dirty;
        [viewportChanged, themeChanged] = vpDiff(pw.vp, vp);
        needsLayoutSync = viewportChanged || themeChanged;
      } else if (ph) {
        hib.delete(pageId);
        fromState = 'hibernated';
        snapshot = ph.snap;
        wasDirty = ph.dirty || Boolean(snapshot?.dirty);
        if (snapshot) [viewportChanged, themeChanged] = vpDiff(snapshot.viewport, vp);
      }
      const previous = active;
      let freeze: string | null = null;
      const evict: string[] = [];
      const ed = new Set<string>();
      if (previous !== null) {
        if (o?.prevCanWarm !== false && maxW > 0) {
          freeze = previous;
          takeW(previous);
          warm.unshift({ id: previous, vp, dirty: false });
          while (warm.length > maxW) {
            const v = warm.pop()!;
            hib.set(v.id, { snap: hib.get(v.id)?.snap ?? null, dirty: v.dirty });
            if (v.dirty) ed.add(v.id);
            evict.push(v.id);
          }
        } else {
          hib.set(previous, { snap: hib.get(previous)?.snap ?? null, dirty: false });
          evict.push(previous);
        }
      }
      active = pageId;
      return fz({
        active: pageId, previous, fromState, freeze, evict: fz(evict),
        evictedDirty: ed.size ? ed : empty, wasDirty, viewportChanged, themeChanged, needsLayoutSync, snapshot,
      });
    },
    markDirty(id) {
      const i = findW(id);
      if (i >= 0) { warm[i]!.dirty = true; return true; }
      const h = hib.get(id);
      if (h) { markH(h); return true; }
      return false;
    },
    markHibernatedDirty() {
      for (const h of hib.values()) if (!h.dirty) markH(h);
    },
    isWarmFrozen: (id) => findW(id) >= 0,
    isDirty: (id) => { const i = findW(id); return i >= 0 ? warm[i]!.dirty : Boolean(hib.get(id)?.dirty); },
    getState: (id) => (active === id ? 'active' : findW(id) >= 0 ? 'warm-frozen' : hib.has(id) ? 'hibernated' : 'cold'),
    storeSnapshot(id, inp) {
      if (!id || id === active || findW(id) >= 0) return null;
      const dirty = Boolean(inp.dirty || hib.get(id)?.dirty);
      const snap = clampWorkbenchViewSnapshot({ ...inp, pageId: id, dirty }, maxB);
      hib.delete(id);
      hib.set(id, { snap, dirty });
      const withSnap = [...hib].filter(([, h]) => h.snap !== null);
      for (let i = 0; i < withSnap.length - maxH; i++) withSnap[i]![1].snap = null;
      return snap;
    },
    getSnapshot: (id) => hib.get(id)?.snap ?? null,
    clearSnapshots() { for (const h of hib.values()) { h.snap = null; h.dirty = false; } },
    remove(id) { if (active === id) active = null; takeW(id); hib.delete(id); },
    clear() { active = null; warm.length = 0; hib.clear(); },
    inspect() {
      const snapshotBytes: Record<string, number> = {};
      let totalSnapshotBytes = 0;
      const dirty: string[] = [];
      for (const w of warm) if (w.dirty) dirty.push(w.id);
      for (const [id, h] of hib) {
        if (h.snap) { snapshotBytes[id] = h.snap.bytes; totalSnapshotBytes += h.snap.bytes; }
        if (h.dirty) dirty.push(id);
      }
      return fz({
        active, warmFrozen: fz(warm.map((w) => w.id)), hibernated: fz([...hib.keys()]),
        dirty: fz(dirty), snapshotBytes: fz(snapshotBytes), totalSnapshotBytes,
      });
    },
  };
}
