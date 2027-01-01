// Declarative plugin-owned `[[ui.pages]]` registry, boundary validator, collision resolver,
// default-page/alias routing, and runtime hook types (`specs/workbench.md`).
import type { ImpClient } from '@imp/core/host/client';
import type { ReadonlySignal } from '@imp/core/reactive';
import type { JsonObject, JsonValue, StateController } from '@imp/core/state';
import type { ChromeIndicator, ChromeSlotContribution } from './topbar';

export const MAX_PAGE_ID_LEN = 32;
export const MAX_PAGES_PER_PLUGIN = 8;
export const MAX_ALIASES_PER_PAGE = 8;
export const MAX_AUX_VIEWS_PER_PAGE = 4;
export const MAX_AUX_VIEW_ROWS = 5;
export const MAX_PARAMS_PER_PAGE = 16;
export const SETTINGS_PAGE_ID = 'settings' as const;
export const DRAFTS_PAGE_ID = 'drafts' as const;
/** Navigation ID for the host-provided companion Servers view (`switcher.v1`). */
export const SERVERS_PAGE_ID = 'servers' as const;
export const SETTINGS_FALLBACK_PRIORITY = 1000;

const WORKBENCH_PLUGIN = 'workbench';
const PAGE_ID_RE = /^[a-z][a-z0-9_-]{0,31}$/;
const ICON_SLUG_RE = /^[a-z][a-z0-9-]{0,31}$/;
const PARAM_KEY_RE = /^[a-z][a-z0-9_]{0,31}$/;
const PERSIST_KEY_RE = /^[a-z][a-z0-9._-]{0,63}$/;
const TABLE_IDENT_RE = /^[a-z][a-z0-9_]{0,63}$/;
const WIDGET_SEG_RE = /^[a-z][a-z0-9_-]{0,62}$/;
const PLUGIN_IDENT_RE = /^[a-z][a-z0-9_-]{0,63}$/;
const frz = Object.freeze;
const isArr = Array.isArray;
const isStr = (v: unknown): v is string => typeof v === 'string';
const isBool = (v: unknown): v is boolean => typeof v === 'boolean';
const intIn = (v: unknown, lo: number, hi: number): v is number =>
  typeof v === 'number' && Number.isInteger(v) && v >= lo && v <= hi;
const stripUndef = <T extends object>(o: T): T => {
  const r: Record<string, unknown> = {};
  for (const [k, v] of Object.entries(o)) if (v !== undefined) r[k] = v;
  return r as T;
};
const AUX_CTXS: ReadonlySet<string> = new Set(['hover', 'glance', 'inline']);
const AUX_KEY_RE = /^(?!(?:ui\/|assets\/)?dist\/)[a-zA-Z0-9._/-]+\.json$/;
const AUX_CAP_RE = /^(?:ui\.read|state\.read(?::[a-z0-9_*:-]+)?)$/;
const PROTO_RE = /^(?:__proto__|prototype|constructor|toString|valueOf|hasOwnProperty)$/;
const P_VIEW = 'imp.view@1', P_DOC = 'imp.doc@1', P_MOD = 'imp.module@1';
const okSegs = (r: string): boolean =>
  r.split('/').every((s) => Boolean(s) && !s.startsWith('.') && !PROTO_RE.test(s));
const okAuxKey = (r: string): boolean => r.length > 0 && r.length <= 160 && AUX_KEY_RE.test(r) && okSegs(r);
const okAuxRef = (r: unknown): r is string =>
  isStr(r) && (r.startsWith('ui/') || r.startsWith('assets/')) && !r.startsWith('assets/ui/dist/') && okAuxKey(r);

function okAuxUrl(p: string, r: unknown, ref?: string, cl?: ImpClient): r is string {
  if (!isStr(r) || r.length > 260 || r.includes('..') || r.includes('://')) return false;
  const rel = assetUrlRel(p, r, cl, false);
  if (!rel || !okAuxKey(rel)) return false;
  return ref === undefined || rel === ref || (ref.startsWith('assets/') && rel === ref.slice(7));
}

export function isReadOnlyAuxCapability(cap: string, tainted = false): boolean {
  return AUX_CAP_RE.test(cap) && !(tainted && cap.endsWith(':*'));
}

/** Returns the declared `aux_views` entry for `context` on `page` (or `undefined` when omitted). */
export function resolvePageAuxView(
  page: WorkbenchPageDescriptor | undefined,
  context: WorkbenchAuxViewContext,
): WorkbenchPageAuxViewDescriptor | undefined {
  return page?.auxViews.find((a) => a.contexts.includes(context));
}

const RESERVED_PARAM_KEYS: ReadonlySet<string> = new Set(['view', 'layout', 'token', 'store']);
const SPACE_ID_RE = /^[a-z0-9][a-z0-9._-]{0,63}$/;

export type SpaceHealthState = 'live' | 'syncing' | 'offline' | 'auth_expired' | 'revoked' | 'schema_mismatch';

export interface SpaceInfo {
  readonly id: string;
  readonly displayName: string;
  readonly isShared: boolean;
  readonly isPrimary: boolean;
  readonly storeUid?: string;
  readonly health: SpaceHealthState;
  readonly waitingForMe: number;
  readonly openApprovals: number;
  readonly error?: string;
}

export interface LinkedWorkbenchInfo {
  readonly id: string;
  readonly label: string;
  readonly url: string;
  readonly unreadCount?: number;
}

export function isValidSpaceId(raw: unknown): raw is string {
  return typeof raw === 'string' && SPACE_ID_RE.test(raw.trim().toLowerCase());
}

export function normalizeSpaceId(raw: unknown): string {
  if (typeof raw !== 'string') return '';
  const s = raw.trim().toLowerCase();
  if (!s || s === 'all') return '';
  return SPACE_ID_RE.test(s) ? s : '';
}

export function sanitizeLinkedWorkbenchUrl(raw: unknown): string {
  if (typeof raw !== 'string') return '';
  const t = raw.trim();
  if (!t || t.length > 512) return '';
  try {
    const u = new URL(t);
    return (u.protocol === 'https:' || u.protocol === 'http:') && !u.username && !u.password ? u.href : '';
  } catch {
    return '';
  }
}

export function shouldShowSpaceFilter(spaces: readonly SpaceInfo[], linked: readonly LinkedWorkbenchInfo[]): boolean {
  return spaces.length >= 2 || linked.length >= 1;
}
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
  'space',
]);

export type WorkbenchPageNav = 'primary' | 'actions' | 'none';
export type WorkbenchPageMode = 'module' | 'frame';
export type WorkbenchPageLayout = 'pane' | 'split';
export type WorkbenchAuxViewContext = 'hover' | 'glance' | 'inline';
export type WorkbenchAuxViewParadigm = 'imp.view@1' | 'imp.doc@1' | 'imp.module@1';
export type WorkbenchAuxViewSizeSlot = 'sm' | 'md';
export type WorkbenchAuxTone = 'neutral' | 'accent' | 'ok' | 'warn' | 'danger';

export interface WorkbenchPageAuxViewDescriptor {
  readonly id: string;
  readonly title?: string;
  readonly description?: string;
  readonly contexts: readonly WorkbenchAuxViewContext[];
  readonly paradigm: WorkbenchAuxViewParadigm;
  readonly block?: string;
  readonly specRef?: string;
  readonly specUrl?: string;
  readonly sizeSlot: WorkbenchAuxViewSizeSlot;
  readonly maxRows: number;
  readonly capabilities: readonly string[];
  readonly tainted: boolean;
}

export interface WorkbenchAuxViewRowData {
  readonly key: string;
  readonly label: string;
  readonly subtitle?: string;
  readonly value?: string;
  readonly badge?: string;
  readonly tone?: WorkbenchAuxTone;
  readonly meterPct?: number | null;
  readonly params?: Readonly<Record<string, string>>;
  readonly onActivate?: () => void;
}

export interface WorkbenchAuxViewSnapshot {
  readonly state?: 'ready' | 'loading' | 'empty' | 'offline' | 'error';
  readonly title?: string;
  readonly badge?: string;
  readonly badgeTone?: WorkbenchAuxTone;
  readonly kpi?: string;
  readonly kpiTone?: 'ok' | 'warn' | 'danger';
  readonly sub?: string;
  readonly rows?: readonly WorkbenchAuxViewRowData[];
  readonly totalRows?: number;
  readonly emptyText?: string;
  readonly meta?: string;
  readonly actionLabel?: string;
  readonly actionParams?: Readonly<Record<string, string>>;
  readonly hideFooter?: boolean;
}

export interface WorkbenchAuxRenderContext {
  readonly context: WorkbenchAuxViewContext;
  readonly page: WorkbenchPageDescriptor;
  readonly aux: WorkbenchPageAuxViewDescriptor;
  readonly signal: AbortSignal;
  readonly close: () => void;
  readonly navigate: (params?: Readonly<Record<string, string>>) => void;
  /** Pushes a reactive snapshot into the host's uniform `[data-imp-aux]` `preserveDom` surface. */
  readonly update: (snapshot: WorkbenchAuxViewSnapshot | null) => void;
  readonly readOnly: boolean;
}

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
  readonly auxViews: readonly WorkbenchPageAuxViewDescriptor[];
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
  readonly auxViews?: readonly {
    readonly id: string;
    readonly title?: string;
    readonly description?: string;
    readonly contexts: readonly WorkbenchAuxViewContext[];
    readonly paradigm?: WorkbenchAuxViewParadigm;
    readonly block?: string;
    readonly specRef?: string;
    readonly specUrl?: string;
    readonly sizeSlot?: WorkbenchAuxViewSizeSlot;
    readonly maxRows?: number;
    readonly capabilities?: readonly string[];
    readonly tainted?: boolean;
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
  /** Optional reactive data source or custom mount for the page's declared `[[ui.pages.aux_views]]`. */
  readonly auxData?: ReadonlySignal<WorkbenchAuxViewSnapshot | null>;
  readonly getAuxData?: (ctx: WorkbenchAuxViewContext) => WorkbenchAuxViewSnapshot | null;
  readonly renderAuxView?: (
    container: HTMLElement,
    ctx: WorkbenchAuxRenderContext,
  ) => void | (() => void);
  readonly parseSlashArgs?: (raw: string) => Readonly<Record<string, string>> | null;
  readonly isDetailOpen?: (params: Readonly<Record<string, string>>) => boolean;
  readonly onUnwindDetail?: (
    params: Readonly<Record<string, string>>,
    ctx: { readonly state: StateController },
  ) => Readonly<Record<string, string>> | null;
  readonly onRefresh?: () => Promise<void> | void;
  readonly getContextPrefill?: (params: Readonly<Record<string, string>>) => string;
  /** Optional plugin-owned command ID dispatched when submitting an omnibox reply on an active split detail target. */
  readonly detailReplyCommandId?: string;
  /** Optional predicate narrowing when an active split detail target binds `detailReplyCommandId`. */
  readonly canReplyDetail?: (params: Readonly<Record<string, string>>) => boolean;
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

export const SETTINGS_AUX_VIEW_DESCRIPTOR: WorkbenchPageAuxViewDescriptor = frz({
  id: 'summary', title: 'Settings',
  description: 'Active theme, sync mode, pending changes, and plugin health.',
  contexts: frz<readonly WorkbenchAuxViewContext[]>(['hover', 'glance', 'inline']),
  paradigm: P_MOD, block: 'workbench.settings', sizeSlot: 'sm', maxRows: MAX_AUX_VIEW_ROWS,
  capabilities: frz(['state.read:config', 'ui.read']), tainted: false,
});

const SHELL_PAGE_BASE = {
  plugin: WORKBENCH_PLUGIN, mode: 'module' as const, layout: 'pane' as const,
  paramDefaults: frz({}), keepInactiveFilters: false, aliases: frz([]),
  omnibox: true, focus: true, pluginOmniboxEnabled: true, builtin: true,
};

/** Workbench's sole built-in page (`packages/workbench/plugin.toml` `[[ui.pages]]` `id = "settings"`). */
export const SETTINGS_PAGE_DESCRIPTOR: WorkbenchPageDescriptor = frz({
  ...SHELL_PAGE_BASE,
  id: SETTINGS_PAGE_ID, title: 'Settings', description: 'Open rolled-up core & plugin Settings.',
  icon: 'settings', ariaLabel: 'Settings', nav: 'actions', navOrder: 100,
  defaultPriority: SETTINGS_FALLBACK_PRIORITY, widget: 'workbench.settings',
  params: frz(['section', 'q', 'modified']), filterParams: frz(['q', 'modified']),
  unwindParams: frz(['section']), auxViews: frz([SETTINGS_AUX_VIEW_DESCRIPTOR]),
  slash: 'settings', slashArgParam: 'section',
  search: frz({ enabled: true, label: 'Settings', placeholder: 'Search settings, keys, values\u2026', icon: 'settings' }),
});

/** Workbench's built-in secondary (user-pinnable) Omnibox Drafts page (lazy-loaded, shell-secondary fallback). */
export const DRAFTS_PAGE_DESCRIPTOR: WorkbenchPageDescriptor = frz({
  ...SHELL_PAGE_BASE,
  id: DRAFTS_PAGE_ID, title: 'Drafts', description: 'Browse, resume, or discard unsent Omnibox drafts.',
  icon: 'edit', ariaLabel: 'Drafts', nav: 'none', navOrder: 22,
  defaultPriority: 999, widget: 'workbench.drafts',
  params: frz(['q']), filterParams: frz(['q']), unwindParams: frz([]), auxViews: frz([]),
  slash: 'drafts', slashArgParam: 'q',
  search: frz({ enabled: true, label: 'Drafts', placeholder: 'Search drafts\u2026', icon: 'edit' }),
});

/** Host-provided companion Servers view surfaced in nav only when `switcher.v1` is present. */
export const SERVERS_PAGE_DESCRIPTOR: WorkbenchPageDescriptor = frz({
  ...SHELL_PAGE_BASE,
  id: SERVERS_PAGE_ID, title: 'Servers', description: 'Switch, pair, or manage servers.',
  icon: 'chevrons-up-down', ariaLabel: 'Servers', nav: 'none', navOrder: 95,
  defaultPriority: 999, widget: 'workbench.servers',
  params: frz([]), filterParams: frz([]), unwindParams: frz([]), auxViews: frz([]),
  search: frz({ enabled: false, label: 'Servers', placeholder: '', icon: 'chevrons-up-down' }),
});

/** Projects the local saved-draft count into the Drafts nav page-hook indicator (`null` when `< 1`). */
export function formatDraftsNavIndicator(count: number): ChromeIndicator | null {
  const n = Number.isFinite(count) && count >= 1 ? Math.floor(count) : 0;
  if (n === 0) return null;
  const label = `Drafts \u00b7 ${n} saved`;
  return frz({ tone: 'accent', count: n, cap: 99, tooltip: label, ariaLabel: label });
}

const EMPTY_RECORD: Readonly<Record<string, string>> = frz({});
const EMPTY_ARR: readonly never[] = frz([]);
const DEF_RATIOS: readonly [number, number] = frz([0.6, 0.4]);
const DEF_MIN_PX: readonly [number, number] = frz([340, 300]);
const DEF_STACK_PX = 768;
const CTRL_RE = /[\u0000-\u001f\u007f-\u009f]/;
const WARN_PFX = (p: string, msg: string): string => `[impromptu-ui] warning: plugin '${p}' ${msg}`;
const isRec = (v: unknown): v is Record<string, unknown> => typeof v === 'object' && v !== null && !isArr(v);
const hasCtrl = (s: string): boolean => CTRL_RE.test(s);
const cleanLine = (v: unknown, max: number): string | null => {
  if (!isStr(v) || hasCtrl(v)) return null;
  const t = v.trim(), n = [...t].length;
  return n >= 1 && n <= max ? t : null;
};
const optLine = (v: unknown, max: number): string | null | undefined => (v === undefined ? undefined : cleanLine(v, max));
const cleanParamVal = (v: unknown): string | null => (isStr(v) && !hasCtrl(v) && [...v].length <= 64 ? v : null);
const isIcon = (v: unknown): v is string => isStr(v) && ICON_SLUG_RE.test(v);
const isWbSet = (p: string, s: string): boolean => p === WORKBENCH_PLUGIN && s === SETTINGS_PAGE_ID;
const parseParamMap = (v: unknown, ps: Set<string>, dropEmpty: boolean): Record<string, string> | null => {
  const o: Record<string, string> = {};
  if (v === undefined) return o;
  if (!isRec(v)) return null;
  for (const [k, x] of Object.entries(v)) {
    const cv = ps.has(k) ? cleanParamVal(x) : null;
    if (cv === null) return null;
    if (!dropEmpty || cv !== '') o[k] = cv;
  }
  return o;
};
const parseTiers = (v: unknown, max: number, fn: (x: unknown) => string | null): (readonly string[])[] | null => {
  if (!isArr(v) || v.length > max) return null;
  const out: (readonly string[])[] = [];
  for (const t of v) {
    if (!isArr(t) || !t.length || t.length > 8) return null;
    const row: string[] = [];
    for (const x of t) { const c = fn(x); if (!c) return null; row.push(c); }
    out.push(frz(row));
  }
  return out;
};

/** Validates a canonical Workbench page, alias, or `/<slash>` identifier (`^[a-z][a-z0-9_-]{0,31}$`). */
export const isValidPageId = (raw: unknown): raw is string =>
  isStr(raw) && raw.length <= MAX_PAGE_ID_LEN && PAGE_ID_RE.test(raw);

/** Validates a canonical page route parameter key (`^[a-z][a-z0-9_]{0,31}$`, excluding `view`/`layout`/`token`). */
export const isValidPageParamKey = (raw: unknown): raw is string =>
  isStr(raw) && PARAM_KEY_RE.test(raw) && !RESERVED_PARAM_KEYS.has(raw);

export const isReservedPageIdForPlugin = (plugin: string, id: string): boolean =>
  !isWbSet(plugin, id) && SHELL_RESERVED_PAGE_IDS.has(id);

export const isReservedSlashForPlugin = (plugin: string, slash: string): boolean =>
  !isWbSet(plugin, slash) && SHELL_RESERVED_SLASH_TRIGGERS.has(slash);

function isOwnedWidget(p: string, v: unknown): v is string {
  if (!isStr(v)) return false;
  const d = v.indexOf('.');
  if (d <= 0 || v.indexOf('.', d + 1) >= 0) return false;
  const a = v.slice(0, d), b = v.slice(d + 1);
  return WIDGET_SEG_RE.test(a) && WIDGET_SEG_RE.test(b) && (a === p || a === p.replace(/-/g, '_'));
}

function assetUrlRel(p: string, v: unknown, cl: ImpClient | undefined, allowHttp: boolean): string | null {
  if (!isStr(v) || !v || hasCtrl(v) || /[?#\\]/.test(v) || (cl && !cl.isPluginAssetUrl(v))) return null;
  let pn = v;
  if (allowHttp && /^https?:\/\//.test(v)) {
    if (!cl) return null;
    try { pn = new URL(v).pathname; } catch { return null; }
  } else if (!v.startsWith('/') || v.startsWith('//')) return null;
  const mk = `/plugin-assets/${p}/`, i = pn.indexOf(mk);
  if (i < 0) return null;
  pn = pn.slice(i + mk.length);
  return pn.indexOf('/') === 16 && /^[0-9a-f]{16}$/.test(pn.slice(0, 16)) ? pn.slice(17) : null;
}

function isFrameUrl(p: string, v: unknown, cl?: ImpClient): v is string {
  const rel = assetUrlRel(p, v, cl, true);
  if (!rel?.startsWith('ui/dist/')) return false;
  const t = rel.slice(8);
  if (!/\.m?js$/.test(t) || t.split('/').some((s) => !s || s.startsWith('.') || !/^[A-Za-z0-9._-]+$/.test(s))) return false;
  return t.slice(t.lastIndexOf('/') + 1).replace(/\.m?js$/, '').length > 0;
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
  const plugin = opts.plugin.trim(), id = raw['id'];
  if (!PLUGIN_IDENT_RE.test(plugin) || !isValidPageId(id) || isReservedPageIdForPlugin(plugin, id)) return null;
  const title = cleanLine(raw['title'], 48);
  if (!title) return null;
  const description = raw['description'] === undefined ? `Open ${title}.` : cleanLine(raw['description'], 160);
  const icon = raw['icon'];
  const ariaLabel = raw['ariaLabel'] === undefined ? title : cleanLine(raw['ariaLabel'], 64);
  const nav = raw['nav'] ?? 'primary';
  const rawNavOrder = raw['navOrder'] ?? 50;
  if (!description || !isIcon(icon) || !ariaLabel || (nav !== 'primary' && nav !== 'actions' && nav !== 'none') || !intIn(rawNavOrder, 0, 999)) return null;

  const wbSet = isWbSet(plugin, id);
  const rawPrio = raw['defaultPriority'] ?? (wbSet ? SETTINGS_FALLBACK_PRIORITY : nav === 'primary' ? 500 : 900);
  if (!intIn(rawPrio, 0, SETTINGS_FALLBACK_PRIORITY) || (rawPrio === SETTINGS_FALLBACK_PRIORITY && !wbSet)) return null;
  const mode = raw['mode'] ?? 'module', layout = raw['layout'] ?? 'pane';
  if ((mode !== 'module' && mode !== 'frame') || (layout !== 'pane' && layout !== 'split')) return null;
  const isSplit = layout === 'split', isMod = mode === 'module';

  const nw = raw['navWidget'];
  if (nw !== undefined && (!isMod || !isOwnedWidget(plugin, nw))) return null;
  const navWidget = nw as string | undefined;
  let widget: string | undefined, detailWidget: string | undefined, frameUrl: string | undefined, detailFrameUrl: string | undefined;
  if (isMod) {
    if (opts.hasEntryUrl === false || raw['frameUrl'] !== undefined || raw['detailFrameUrl'] !== undefined || !isOwnedWidget(plugin, raw['widget'])) return null;
    widget = raw['widget'];
    const dw = raw['detailWidget'];
    if (isSplit) { if (!isOwnedWidget(plugin, dw)) return null; detailWidget = dw; }
    else if (dw !== undefined) return null;
  } else {
    if (raw['widget'] !== undefined || raw['detailWidget'] !== undefined || !isFrameUrl(plugin, raw['frameUrl'], opts.client)) return null;
    frameUrl = raw['frameUrl'];
    const df = raw['detailFrameUrl'];
    if (isSplit) { if (!isFrameUrl(plugin, df, opts.client)) return null; detailFrameUrl = df; }
    else if (df !== undefined) return null;
  }

  const rp = raw['params'] ?? [];
  if (!isArr(rp) || rp.length > MAX_PARAMS_PER_PAGE) return null;
  const paramSet = new Set<string>();
  for (const p of rp) { if (!isValidPageParamKey(p) || paramSet.has(p)) return null; paramSet.add(p); }
  const params = [...paramSet];
  const inP = (v: unknown): v is string => isStr(v) && paramSet.has(v);

  let detailTitle: string | undefined, detailParam: string | undefined, split: WorkbenchPageSplitDescriptor | undefined;
  if (isSplit) {
    const dp = raw['detailParam'], dt = raw['detailTitle'] === undefined ? title : cleanLine(raw['detailTitle'], 48), rs = raw['split'];
    if (!inP(dp) || !dt || (rs !== undefined && !isRec(rs))) return null;
    detailParam = dp; detailTitle = dt;
    let ratios = DEF_RATIOS, minSizesPx = DEF_MIN_PX;
    const rr = rs?.['ratios'], rm = rs?.['minSizesPx'];
    if (rr !== undefined) {
      if (!isArr(rr) || rr.length !== 2) return null;
      const [a, b] = rr, okR = (n: unknown): n is number => typeof n === 'number' && n >= 0.2 && n <= 0.8;
      if (!okR(a) || !okR(b) || Math.abs(a + b - 1) > 0.001) return null;
      ratios = frz([a, b]);
    }
    if (rm !== undefined) {
      if (!isArr(rm) || rm.length !== 2 || !intIn(rm[0], 200, 960) || !intIn(rm[1], 200, 960)) return null;
      minSizesPx = frz([rm[0], rm[1]]);
    }
    const persistKey = rs?.['persistKey'] ?? `page.${id}.split`, allowSwapFloat = rs?.['allowSwapFloat'] ?? false;
    const drawerBelowPx = rs?.['drawerBelowPx'] ?? 1120, stackBelowPx = rs?.['stackBelowPx'] ?? DEF_STACK_PX;
    if (!isStr(persistKey) || !PERSIST_KEY_RE.test(persistKey) || !isBool(allowSwapFloat) || !intIn(drawerBelowPx, 1, Infinity) || !intIn(stackBelowPx, 1, drawerBelowPx - 1)) return null;
    split = frz({ ratios, minSizesPx, persistKey, allowSwapFloat, drawerBelowPx, stackBelowPx });
  } else if (raw['detailParam'] !== undefined || raw['detailTitle'] !== undefined || raw['split'] !== undefined) return null;

  const paramDefaults = parseParamMap(raw['paramDefaults'], paramSet, true);
  const sp = raw['scopeParam'];
  if (!paramDefaults || (sp !== undefined && !inP(sp))) return null;
  const scopeParam = sp as string | undefined;

  const rfp = raw['filterParams'] ?? [], ru = raw['unwindParams'] ?? [], keepInactiveFilters = raw['keepInactiveFilters'] ?? true;
  if (!isArr(rfp) || !isArr(ru) || !isBool(keepInactiveFilters)) return null;
  const fs = new Set<string>();
  for (const f of rfp) { if (!inP(f) || fs.has(f)) return null; fs.add(f); }
  const filterParams = [...fs], us = new Set<string>(detailParam ? [detailParam] : []);
  for (const u of ru) { if (!inP(u)) return null; us.add(u); }
  const unwindParams = [...us];

  const chkSlash = (v: unknown, kind: string, oid: string): string | null | undefined => {
    if (v === undefined || v === '') return undefined;
    if (!isValidPageId(v)) return null;
    if (isReservedSlashForPlugin(plugin, v)) { opts.onWarn?.(WARN_PFX(plugin, `${kind} '${oid}' reserved slash '/${v}' dropped`)); return undefined; }
    return v;
  };
  const sl = raw['slash'] === undefined
    ? (opts.allowDefaults && !isReservedSlashForPlugin(plugin, id) ? id : undefined)
    : chkSlash(raw['slash'], 'page', id);
  const sap = raw['slashArgParam'], omnibox = raw['omnibox'] ?? true, focus = raw['focus'] ?? true;
  if (sl === null || (sap !== undefined && !inP(sap)) || !isBool(omnibox) || !isBool(focus)) return null;
  const slash = sl, slashArgParam = slash !== undefined ? (sap as string | undefined) : undefined;

  const rAl = raw['aliases'] ?? [];
  if (!isArr(rAl) || rAl.length > MAX_ALIASES_PER_PAGE) return null;
  const aliases: WorkbenchPageAliasDescriptor[] = [], aIds = new Set<string>();
  for (const it of rAl) {
    if (!isRec(it)) return null;
    const aid = it['id'];
    if (!isValidPageId(aid) || isReservedPageIdForPlugin(plugin, aid) || aid === id || aIds.has(aid)) return null;
    aIds.add(aid);
    const ap = parseParamMap(it['params'], paramSet, false), at = optLine(it['title'], 48), ad = optLine(it['description'], 160);
    const ai = it['icon'], asl = chkSlash(it['slash'], 'alias', aid), asa = it['slashArgParam'], ao = it['omnibox'] ?? true;
    if (!ap || at === null || ad === null || (ai !== undefined && !isIcon(ai)) || asl === null || (asa !== undefined && !inP(asa)) || !isBool(ao)) return null;
    aliases.push(frz(stripUndef({
      id: aid, params: frz(ap), title: at, description: ad, icon: ai,
      slash: asl, slashArgParam: asl !== undefined ? asa : undefined, omnibox: ao,
    }) as WorkbenchPageAliasDescriptor));
  }

  const rs = raw['search'];
  if (rs !== undefined && !isRec(rs)) return null;
  const sEn = rs?.['enabled'] ?? true, sLbl = rs?.['label'] === undefined ? title : cleanLine(rs['label'], 48);
  const sPh = sLbl ? (rs?.['placeholder'] === undefined ? `Search ${sLbl}\u2026` : cleanLine(rs['placeholder'], 160)) : null;
  const sIc = rs?.['icon'] ?? icon;
  if (!isBool(sEn) || !sLbl || !sPh || !isIcon(sIc)) return null;
  let dLbl: string | undefined, dPh: string | undefined, dAct: string | undefined;
  const rdl = rs?.['detailLabel'], rdp = rs?.['detailPlaceholder'], rda = rs?.['detailActionId'];
  if (isSplit) {
    const dl = optLine(rdl, 48), dp = optLine(rdp, 160);
    if (dl === null || dp === null || (rda !== undefined && !isValidPageId(rda))) return null;
    dLbl = dl ?? detailTitle; dPh = dp ?? (dLbl ? `Search ${dLbl}\u2026` : undefined); dAct = rda as string | undefined;
  } else if (rdl !== undefined || rdp !== undefined || rda !== undefined) return null;
  const search = frz(stripUndef({
    enabled: sEn, label: sLbl, placeholder: sPh, icon: sIc,
    detailLabel: dLbl, detailPlaceholder: dPh, detailActionId: dAct,
  }) as WorkbenchPageSearchDescriptor);

  let offline: WorkbenchPageOfflineHint | undefined;
  const ro = raw['offline'];
  if (ro !== undefined) {
    if (!isRec(ro)) return null;
    const nt = parseTiers(ro['nodeTagTiers'] ?? [], 6, (x) => cleanLine(x, 64));
    const rt = parseTiers(ro['rowTableTiers'] ?? [], 4, (x) => (isStr(x) && TABLE_IDENT_RE.test(x) ? x : null));
    const rb = ro['rowBudgetPct'] ?? 25, eb = ro['edgeBudgetPct'] ?? 15;
    if (!nt || !rt || !intIn(rb, 0, 90) || !intIn(eb, 0, 50) || rb + eb > 95) return null;
    offline = frz({ ...(nt.length && { nodeTagTiers: frz(nt) }), ...(rt.length && { rowTableTiers: frz(rt) }), rowBudgetPct: rb, edgeBudgetPct: eb });
  }

  const rAux = raw['auxViews'] ?? [];
  if (!isArr(rAux) || rAux.length > MAX_AUX_VIEWS_PER_PAGE) return null;
  const auxViews: WorkbenchPageAuxViewDescriptor[] = [], xIds = new Set<string>(), xCtxs = new Set<string>();
  const allowMod = opts.builtin !== false && isMod;
  for (const it of rAux) {
    if (!isRec(it)) return null;
    const xid = it['id'], rc = it['contexts'];
    if (!isValidPageId(xid) || PROTO_RE.test(xid) || xIds.has(xid) || !isArr(rc) || !rc.length || rc.length > 3) return null;
    xIds.add(xid);
    const contexts: WorkbenchAuxViewContext[] = [];
    for (const c of rc) {
      if (!isStr(c) || !AUX_CTXS.has(c) || xCtxs.has(c)) return null;
      xCtxs.add(c); contexts.push(c as WorkbenchAuxViewContext);
    }
    const xt = optLine(it['title'], 48), xd = optLine(it['description'], 160), bk = it['block'], sr = it['specRef'], su = it['specUrl'];
    if (xt === null || xd === null || (bk !== undefined && !isOwnedWidget(plugin, bk)) || (sr !== undefined && !okAuxRef(sr)) || (su !== undefined && !okAuxUrl(plugin, su, sr, opts.client))) return null;
    const hasSpec = sr !== undefined || su !== undefined, rp0 = it['paradigm'];
    const paradigm: WorkbenchAuxViewParadigm | null = rp0 === P_VIEW || rp0 === P_DOC || rp0 === P_MOD
      ? rp0 : rp0 === undefined ? (hasSpec ? P_VIEW : bk !== undefined ? P_MOD : null) : null;
    if (!paradigm) return null;
    if (paradigm === P_MOD) { if (!allowMod) continue; if (!bk || hasSpec) return null; }
    else if (!hasSpec) return null;
    const sizeSlot = it['sizeSlot'] ?? 'sm', maxRows = it['maxRows'] ?? MAX_AUX_VIEW_ROWS, tainted = it['tainted'] ?? false, rCaps = it['capabilities'] ?? ['ui.read'];
    if ((sizeSlot !== 'sm' && sizeSlot !== 'md') || !intIn(maxRows, 1, MAX_AUX_VIEW_ROWS) || !isBool(tainted) || (tainted && paradigm === P_MOD) || !isArr(rCaps)) return null;
    const cs = new Set(['ui.read']);
    for (const c of rCaps) { if (!isStr(c)) return null; if (isReadOnlyAuxCapability(c, tainted || !allowMod)) cs.add(c); }
    auxViews.push(frz(stripUndef({
      id: xid, title: xt, description: xd, contexts: frz(contexts), paradigm,
      block: bk, specRef: sr, specUrl: su, sizeSlot, maxRows, capabilities: frz([...cs].sort()), tainted,
    }) as WorkbenchPageAuxViewDescriptor));
  }

  return frz(stripUndef({
    id, plugin, title, description, icon, ariaLabel, nav, navOrder: rawNavOrder, navWidget,
    defaultPriority: rawPrio, mode, layout, widget, detailWidget, frameUrl, detailFrameUrl,
    detailTitle, detailParam, split, params: frz(params), paramDefaults: frz(paramDefaults),
    scopeParam, filterParams: frz(filterParams), keepInactiveFilters, unwindParams: frz(unwindParams),
    aliases: aliases.length ? frz(aliases) : EMPTY_ARR,
    auxViews: auxViews.length ? frz(auxViews) : EMPTY_ARR,
    slash, slashArgParam, omnibox, focus, search, offline,
    pluginOmniboxEnabled: opts.pluginOmniboxEnabled ?? true, builtin: opts.builtin,
  }) as WorkbenchPageDescriptor);
}

/** Normalizes programmatic `WorkbenchPageInput` (inferring `plugin` from `widget` prefix or `'workbench'` for `settings`). */
export function normalizeWorkbenchPageInput(
  i: WorkbenchPageInput,
  onWarn?: (message: string) => void,
): WorkbenchPageDescriptor | null {
  const w = i.widget, d = isStr(w) ? w.indexOf('.') : -1;
  const plugin = i.plugin ?? (i.id === SETTINGS_PAGE_ID ? WORKBENCH_PLUGIN : d >= 0 ? w!.slice(0, d) : i.id);
  return parseWorkbenchPageDescriptor(i, stripUndef({
    plugin, allowDefaults: true, pluginOmniboxEnabled: i.pluginOmniboxEnabled, builtin: i.builtin, onWarn,
  }) as ParseWorkbenchPageOptions);
}

/** Serializes a validated `WorkbenchPageDescriptor` back into canonical wire JSON for `snap:mvp_plugins`. */
export function serializeWorkbenchPageForCache(p: WorkbenchPageDescriptor): JsonObject {
  const out: Record<string, JsonValue> = {
    id: p.id, title: p.title, description: p.description, icon: p.icon, ariaLabel: p.ariaLabel,
    nav: p.nav, navOrder: p.navOrder, defaultPriority: p.defaultPriority, mode: p.mode, layout: p.layout,
    keepInactiveFilters: p.keepInactiveFilters, omnibox: p.omnibox, focus: p.focus,
    search: { ...p.search }, slash: p.slash ?? '',
  };
  for (const k of ['navWidget', 'widget', 'detailWidget', 'frameUrl', 'detailFrameUrl', 'detailTitle', 'detailParam', 'scopeParam', 'slashArgParam'] as const) {
    if (p[k] !== undefined) out[k] = p[k]!;
  }
  if (p.split) out['split'] = { ...p.split, ratios: [...p.split.ratios], minSizesPx: [...p.split.minSizesPx] };
  for (const k of ['params', 'filterParams', 'unwindParams'] as const) {
    if (p[k].length) out[k] = [...p[k]];
  }
  if (Object.keys(p.paramDefaults).length) out['paramDefaults'] = { ...p.paramDefaults };
  if (p.aliases.length) {
    out['aliases'] = p.aliases.map(({ params, ...r }): JsonValue => ({
      ...r, ...(Object.keys(params).length && { params: { ...params } }),
    }));
  }
  if (p.auxViews.length) {
    out['auxViews'] = p.auxViews.map(({ contexts, capabilities, tainted, ...r }): JsonValue => ({
      ...r, contexts: [...contexts], ...(capabilities.length && { capabilities: [...capabilities] }), ...(tainted && { tainted: true }),
    }));
  }
  if (p.offline) {
    const { nodeTagTiers: nt, rowTableTiers: rt, rowBudgetPct = 25, edgeBudgetPct = 15 } = p.offline;
    out['offline'] = {
      ...(nt?.length && { nodeTagTiers: nt.map((t) => [...t]) }),
      ...(rt?.length && { rowTableTiers: rt.map((t) => [...t]) }),
      rowBudgetPct, edgeBudgetPct,
    };
  }
  return out;
}

const rank = (p: WorkbenchPageDescriptor): number =>
  p.plugin === WORKBENCH_PLUGIN ? 0 : p.builtin !== false ? 1 : 2;
const dropSlash = <T extends { readonly slash?: string; readonly slashArgParam?: string }>(x: T): T => {
  const { slash: _s, slashArgParam: _a, ...r } = x;
  return frz(r) as T;
};

/**
 * Deterministic 3-pass cross-plugin collision resolution (`specs/workbench.md`),
 * mirroring `resolve_mvp_plugin_pages` in `clients/web/src/mvp_pages.rs`.
 */
export function resolveWorkbenchPages(
  candidates: readonly WorkbenchPageDescriptor[],
  onWarn?: (message: string) => void,
): readonly WorkbenchPageDescriptor[] {
  const dup = (pl: string, what: string, ow: string): void =>
    onWarn?.(WARN_PFX(pl, `duplicate ${what} ignored (owned by '${ow}')`));
  const sorted = candidates.map((p, i) => ({ p, i })).sort(
    (a, b) => rank(a.p) - rank(b.p) || a.p.plugin.localeCompare(b.p.plugin) || a.i - b.i,
  );
  const cnt = new Map<string, number>(), ids = new Map<string, string>(), sls = new Map<string, string>();
  const p1: WorkbenchPageDescriptor[] = [];
  for (const { p } of sorted) {
    const n = cnt.get(p.plugin) ?? 0;
    if (n >= MAX_PAGES_PER_PLUGIN) {
      onWarn?.(WARN_PFX(p.plugin, `exceeds ${MAX_PAGES_PER_PLUGIN} [[ui.pages]]; dropping '${p.id}'`));
      continue;
    }
    const ow = ids.get(p.id);
    if (ow !== undefined) { dup(p.plugin, `[[ui.pages]] id '${p.id}'`, ow); continue; }
    cnt.set(p.plugin, n + 1); ids.set(p.id, p.plugin); p1.push(p);
  }
  const p2 = p1.map((p) => {
    if (!p.aliases.length) return p;
    const kept = p.aliases.filter((a) => {
      const ow = ids.get(a.id);
      if (ow !== undefined) { dup(p.plugin, `[[ui.pages.aliases]] id '${a.id}' on page '${p.id}'`, ow); return false; }
      ids.set(a.id, p.plugin); return true;
    });
    return kept.length < p.aliases.length ? frz({ ...p, aliases: frz(kept) }) : p;
  });
  const p3 = p2.map((p) => {
    if (p.slash === undefined) return p;
    const ow = sls.get(p.slash);
    if (ow !== undefined) { dup(p.plugin, `[[ui.pages]] slash '/${p.slash}' on page '${p.id}'`, ow); return dropSlash(p); }
    sls.set(p.slash, p.plugin); return p;
  });
  return frz(p3.map((p) => {
    if (!p.aliases.length) return p;
    let ch = false;
    const al = p.aliases.map((a) => {
      if (a.slash === undefined) return a;
      const ow = sls.get(a.slash);
      if (ow !== undefined) { ch = true; dup(p.plugin, `[[ui.pages.aliases]] slash '/${a.slash}' on alias '${a.id}'`, ow); return dropSlash(a); }
      sls.set(a.slash, p.plugin); return a;
    });
    return ch ? frz({ ...p, aliases: frz(al) }) : p;
  }));
}

/** Builds a fast immutable `WorkbenchPageRegistry` over resolved pages. */
export function buildWorkbenchPageRegistry(
  input: readonly WorkbenchPageDescriptor[],
  onWarn?: (message: string) => void,
): WorkbenchPageRegistry {
  const pages = resolveWorkbenchPages(input, onWarn);
  const byId = new Map<string, WorkbenchPageDescriptor>(), aliasById = new Map<string, ResolvedPageAliasTarget>();
  const byWidgetKind = new Map<string, WorkbenchPageDescriptor>(), managedParams = new Set<string>();
  const pri: WorkbenchPageDescriptor[] = [], act: WorkbenchPageDescriptor[] = [];
  for (const p of pages) {
    byId.set(p.id, p);
    for (const a of p.aliases) aliasById.set(a.id, frz({ page: p, alias: a }));
    if (p.widget) byWidgetKind.set(p.widget, p);
    if (p.detailWidget) byWidgetKind.set(p.detailWidget, p);
    for (const k of p.params) managedParams.add(k);
    if (p.nav === 'primary') pri.push(p);
    else if (p.nav === 'actions') act.push(p);
  }
  const byOrd = (a: WorkbenchPageDescriptor, b: WorkbenchPageDescriptor): number =>
    a.navOrder - b.navOrder || a.id.localeCompare(b.id);
  const primaryNavPages = frz(pri.sort(byOrd)), actionNavPages = frz(act.sort(byOrd));
  return frz({ pages, byId, aliasById, primaryNavPages, actionNavPages, orderedNavPages: frz([...primaryNavPages, ...actionNavPages]), byWidgetKind, managedParams });
}

const cmp = (a: string, b: string): number => (a < b ? -1 : a > b ? 1 : 0);
const isSec = (p: WorkbenchPageDescriptor): boolean => p.plugin === WORKBENCH_PLUGIN && p.id !== SETTINGS_PAGE_ID;
const asReg = (x: readonly WorkbenchPageDescriptor[] | WorkbenchPageRegistry): WorkbenchPageRegistry =>
  isArr(x) ? buildWorkbenchPageRegistry(x as readonly WorkbenchPageDescriptor[]) : (x as WorkbenchPageRegistry);

/** Resolves the active route's target page descriptor (explicit primary -> alias -> default_view -> lowest priority). */
export function resolveActiveRoutePage(
  src: readonly WorkbenchPageDescriptor[] | WorkbenchPageRegistry,
  req = '',
  def = '',
): WorkbenchPageDescriptor | undefined {
  const r = asReg(src), q = req.trim().toLowerCase();
  if (q) { const h = r.byId.get(q) ?? r.aliasById.get(q)?.page; if (h) return h; }
  const id = resolveDefaultPage(r, def).pageId;
  return id ? r.byId.get(id) : undefined;
}

/** Resolves the landing page (and any alias default params) from enabled pages + optional configured `default_view`. */
export function resolveDefaultPage(
  src: readonly WorkbenchPageDescriptor[] | WorkbenchPageRegistry,
  def = '',
): ResolvedDefaultPage {
  const r = asReg(src), c = def.trim();
  if (c) {
    const d = r.byId.get(c);
    if (d) return { pageId: d.id, aliasParams: EMPTY_RECORD };
    const a = r.aliasById.get(c);
    if (a) return { pageId: a.page.id, aliasParams: a.alias.params };
  }
  if (!r.pages.length) return { pageId: '', aliasParams: EMPTY_RECORD };
  let b = r.pages[0]!;
  for (let i = 1; i < r.pages.length; i++) {
    const x = r.pages[i]!;
    if ((+isSec(x) - +isSec(b) || x.defaultPriority - b.defaultPriority || x.navOrder - b.navOrder || cmp(x.id, b.id) || cmp(x.plugin, b.plugin)) < 0) b = x;
  }
  return { pageId: b.id, aliasParams: EMPTY_RECORD };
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
  const stackBelow = page.split?.stackBelowPx ?? DEF_STACK_PX;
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

/** True when `registry` has zero non-shell workbench pages enabled (zero-plugin workbench state). */
export function hasOnlySettingsPage(registry: WorkbenchPageRegistry): boolean {
  return registry.pages.length > 0 && registry.pages.every((p) => p.id === SETTINGS_PAGE_ID || isSec(p));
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

function finishNavMutation(
  items: readonly WorkbenchNavItem[],
  clean: WorkbenchNavLayout | null,
  nextIds: readonly string[],
  unpinned: readonly string[],
  byId: ReadonlyMap<string, unknown>,
): WorkbenchNavMutation {
  const next = compactWorkbenchNavLayout(items, {
    pinned: mergeWithAbsentPinned(clean?.pinned ?? [], nextIds, byId),
    unpinned,
  });
  return sameWorkbenchNavLayout(clean, next)
    ? { layout: clean, changed: false, reason: 'unchanged' }
    : { layout: next, changed: true };
}

/** Pins (optionally at a clamped 0-based index) or unpins an enabled nav item while guarding >= 1 pinned. */
export function setWorkbenchNavPinned(
  items: readonly WorkbenchNavItem[],
  layout: WorkbenchNavLayout | null | undefined,
  id: string,
  pinned: boolean,
  index?: number,
): WorkbenchNavMutation {
  const clean = layout ? normalizeWorkbenchNavLayout(layout) : null;
  const { byId, sorted, defaults } = indexNavItems(items);
  const target = isNavigablePageId(id) ? byId.get(id) : undefined;
  if (!target) return { layout: clean, changed: false, reason: 'unknown' };
  const curPinned = resolvePinnedFromClean(byId, sorted, defaults, clean?.pinned ?? [], clean?.unpinned ?? []);
  const curIdx = curPinned.findIndex((item) => item.id === id);
  const prevUnpinned = clean?.unpinned ?? [];

  if (pinned) {
    const hasIdx = typeof index === 'number' && Number.isFinite(index);
    const nextItems = [...curPinned];
    if (curIdx >= 0) {
      const to = hasIdx ? Math.max(0, Math.min(curPinned.length - 1, Math.trunc(index))) : curIdx;
      if (to === curIdx && !prevUnpinned.includes(id)) return { layout: clean, changed: false, reason: 'unchanged' };
      if (to !== curIdx) {
        nextItems.splice(curIdx, 1);
        nextItems.splice(to, 0, target);
      }
    } else {
      const at = hasIdx
        ? Math.max(0, Math.min(nextItems.length, Math.trunc(index)))
        : findDefaultInsertIndex(nextItems, defaults, target);
      nextItems.splice(at, 0, target);
    }
    return finishNavMutation(items, clean, nextItems.map((x) => x.id), prevUnpinned.filter((e) => e !== id), byId);
  }

  if (curIdx < 0) return { layout: clean, changed: false, reason: 'unchanged' };
  if (curPinned.length <= 1) return { layout: clean, changed: false, reason: 'last_pinned' };
  const nextUnpinned = target.nav !== 'none' && !prevUnpinned.includes(id)
    ? [...prevUnpinned, id]
    : prevUnpinned;
  return finishNavMutation(items, clean, curPinned.filter((x) => x.id !== id).map((x) => x.id), nextUnpinned, byId);
}

/** Moves a pinned nav item to a clamped 0-based index among currently pinned enabled items. */
export function moveWorkbenchNavItem(
  items: readonly WorkbenchNavItem[],
  layout: WorkbenchNavLayout | null | undefined,
  id: string,
  toIndex: number,
): WorkbenchNavMutation {
  const clean = layout ? normalizeWorkbenchNavLayout(layout) : null;
  const cur = resolveWorkbenchNav(items, clean).pinned;
  const from = cur.findIndex((x) => x.id === id);
  if (from < 0) return { layout: clean, changed: false, reason: 'unknown' };
  const clamped = Number.isFinite(toIndex) ? Math.max(0, Math.min(cur.length - 1, Math.trunc(toIndex))) : from;
  if (clamped === from) return { layout: clean, changed: false, reason: 'unchanged' };
  return setWorkbenchNavPinned(items, clean, id, true, clamped);
}

/** Steps a pinned nav item one slot earlier (`-1`) or later (`1`). */
export function stepWorkbenchNavItem(
  items: readonly WorkbenchNavItem[],
  layout: WorkbenchNavLayout | null | undefined,
  id: string,
  delta: -1 | 1,
): WorkbenchNavMutation {
  const clean = layout ? normalizeWorkbenchNavLayout(layout) : null;
  const from = resolveWorkbenchNav(items, clean).pinned.findIndex((item) => item.id === id);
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
  return finishNavMutation(items, clean, nextIds, clean?.unpinned ?? [], byId);
}

/** Axis-projected bounds of one visible nav slot. */
export interface NavSlotBox {
  readonly start: number;
  readonly end: number;
  readonly center: number;
}

/** Resolves the visual insertion gap `slot` and resulting pinned `index` for a pointer coordinate. */
export function resolveNavDropSlot(
  boxes: readonly NavSlotBox[],
  coord: number,
  rtl: boolean,
  fromIdx = -1,
): { readonly slot: number; readonly index: number } {
  let slot = 0;
  for (let i = 0; i < boxes.length; i += 1) {
    const c = boxes[i]!.center;
    if (fromIdx >= 0 && i < fromIdx ? (rtl ? coord < c : coord > c) : (rtl ? coord <= c : coord >= c)) slot = i + 1;
  }
  return { slot, index: fromIdx >= 0 && slot > fromIdx ? slot - 1 : slot };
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

/** Maximum number of inactive pages kept mounted in `warm-frozen` LRU state on desktop. */
export const MAX_WARM_FROZEN_VIEWS = 6;
/** Maximum number of inactive pages kept mounted in `warm-frozen` LRU state on mobile. */
export const MAX_WARM_FROZEN_VIEWS_MOBILE = 4;
/** JS heap ceiling (bytes) triggering warm-frozen LRU eviction on desktop (60 MiB, below 65 MB). */
export const WARM_FROZEN_HEAP_LIMIT_BYTES = 60 * 1024 * 1024;
/** JS heap ceiling (bytes) triggering warm-frozen LRU eviction on mobile (32 MiB, below 35 MB). */
export const WARM_FROZEN_HEAP_LIMIT_MOBILE_BYTES = 32 * 1024 * 1024;
/** Total DOM element ceiling across warm-frozen views before LRU eviction (desktop). */
export const WARM_FROZEN_NODE_LIMIT = 12_000;
/** Total DOM element ceiling across warm-frozen views before LRU eviction (mobile). */
export const WARM_FROZEN_NODE_LIMIT_MOBILE = 6_000;
/** Extended idle age (ms) after which unpinned warm-frozen views are eligible for eviction. */
export const WARM_FROZEN_IDLE_TTL_MS = 10 * 60 * 1000;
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

/** Pressure/idle eviction thresholds passed to `WorkbenchViewLifecycle.evictWarm`. */
export interface WorkbenchWarmEvictOptions {
  readonly maxWarm?: number;
  readonly maxIdleMs?: number;
  readonly maxNodes?: number;
  readonly countNodes?: (pageId: string) => number;
  readonly heapBytes?: number | null;
  readonly maxHeapBytes?: number;
  readonly includePinned?: boolean;
}

/** Pure 3-state LRU lifecycle controller for Workbench views and L1 snapshots. */
export interface WorkbenchViewLifecycle {
  activate(
    pageId: string,
    viewport: WorkbenchViewportStamp,
    opts?: { readonly prevCanWarm?: boolean },
  ): WorkbenchViewTransition;
  evictWarm(opts?: WorkbenchWarmEvictOptions): {
    readonly evict: readonly string[];
    readonly evictedDirty: ReadonlySet<string>;
  };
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
  readonly pinned?: readonly string[];
  readonly now?: () => number;
}): WorkbenchViewLifecycle {
  const maxW = Math.max(0, Math.trunc(opts?.maxWarm ?? MAX_WARM_FROZEN_VIEWS));
  const maxB = Math.max(257, Math.trunc(opts?.maxSnapshotBytes ?? MAX_HIBERNATED_SNAPSHOT_BYTES));
  const maxH = Math.max(1, Math.trunc(opts?.maxHibernated ?? MAX_HIBERNATED_VIEWS));
  const pinned = new Set(opts?.pinned ?? []);
  const now = opts?.now ?? (() => Date.now());
  const empty: ReadonlySet<string> = new Set();
  let active: string | null = null;
  const warm: Array<{ id: string; vp: WorkbenchViewportStamp; dirty: boolean; frozenAt: number }> = [];
  const hib = new Map<string, { snap: WorkbenchViewSnapshot | null; dirty: boolean }>();
  const findW = (id: string): number => warm.findIndex((w) => w.id === id);
  const takeW = (id: string) => { const i = findW(id); return i < 0 ? undefined : warm.splice(i, 1)[0]; };
  const dropAt = (i: number, evict: string[], ed: Set<string>): string => {
    const v = warm.splice(i, 1)[0]!;
    hib.set(v.id, { snap: hib.get(v.id)?.snap ?? null, dirty: v.dirty });
    if (v.dirty) ed.add(v.id);
    evict.push(v.id);
    return v.id;
  };
  const popVictim = (allowPinned: boolean, evict: string[], ed: Set<string>): string | null => {
    for (let i = warm.length - 1; i >= 0; i--) if (!pinned.has(warm[i]!.id)) return dropAt(i, evict, ed);
    return allowPinned && warm.length > 0 ? dropAt(warm.length - 1, evict, ed) : null;
  };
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
          warm.unshift({ id: previous, vp, dirty: false, frozenAt: now() });
          while (warm.length > maxW && popVictim(true, evict, ed) !== null) { /* drain */ }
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
    evictWarm(o = {}) {
      const evict: string[] = [], ed = new Set<string>(), allowPin = o.includePinned === true;
      if (o.maxIdleMs !== undefined && o.maxIdleMs >= 0) {
        const t = now();
        for (let i = warm.length - 1; i >= 0; i--) {
          const w = warm[i]!;
          if ((allowPin || !pinned.has(w.id)) && t - w.frozenAt >= o.maxIdleMs) dropAt(i, evict, ed);
        }
      }
      const cap = Math.max(0, Math.trunc(o.maxWarm ?? maxW));
      while (warm.length > cap && popVictim(allowPin, evict, ed) !== null) { /* drain */ }
      // Shed one oldest unpinned view per pass on pre-GC heap pressure so transient spikes
      // do not wipe the entire warm LRU (explicit memory warnings pass `maxWarm: 0`).
      if (typeof o.heapBytes === 'number' && typeof o.maxHeapBytes === 'number' && o.heapBytes > o.maxHeapBytes && warm.length > 0) {
        popVictim(allowPin, evict, ed);
      }
      if (o.maxNodes !== undefined && o.countNodes && warm.length > 0) {
        const counts = new Map<string, number>();
        let total = 0;
        for (const w of warm) { const n = Math.max(0, o.countNodes(w.id) || 0); counts.set(w.id, n); total += n; }
        while (total > o.maxNodes) {
          const id = popVictim(allowPin, evict, ed);
          if (id === null) break;
          total -= counts.get(id) ?? 0;
        }
      }
      return fz({ evict: fz(evict), evictedDirty: ed.size ? ed : empty });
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
