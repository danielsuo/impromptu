// packages/views/ui/views_model.ts — Pure Views domain logic (zero DOM, zero I/O, zero `any`).
// Handles PerTierLayoutDeltas isolation, MAX_VIEW_SOURCES = 8 (OD-6(B)), capability clamping,
// parameter/filter binding, detached snapshot classification, and filtering/sorting.

import { type Capability, type CapabilityManifest, clampTaintedManifest, isReadOnlyCapability } from '@imp/core/doors';
import { freezeManifest, isPlainObject, isProtoKey, isValidCapability } from '@imp/core/mount';
import { type CommitBadge, type OutboxEntry, collectParkedOpIds, resolveCommitBadge } from '@imp/core/state';
import type {
  DetachedSnapshot, FrameSelectionRef, GridPlacement, JsonObject, JsonValue, MirrorSyncState,
  PageNavMode, ParamLinkBinding, ParamMigration, SharedSourceRef, UiDocument,
  ViewCapabilityManifest, ViewClassBody, ViewClassLifecycle, ViewClassRecord, ViewInstanceMoveReq,
  ViewInstanceRecord, ViewOrigin, ViewParadigm, ViewParamDef, ViewPerTierLayoutDeltas,
  ViewPlacement, ViewSurface, ViewportTier, ViewsAuxViewSnapshot, ViewsOpKind,
} from './views_types.js';

export const MAX_VIEW_SOURCES = 8;
export const MAX_GRID_SPAN = 24;
export const MAX_DASHBOARD_COLS = 4;
export const MAX_DASHBOARD_ROWS = 4;
export const DEFAULT_WORKBENCH_ID = 'default', MAX_PAGE_ID_LEN = 32, DEFAULT_SOFT_CLOSE_TTL_MS = 30_000, MAX_CACHED_RENDERED = 24, MAX_CACHED_DETAILS = 16;
const RESERVED_PAGE_SLUGS = new Set('settings,default,omnibox,feedback,back,thread,empty,__proto__,prototype,constructor'.split(','));

export const isValidPageSlug = (raw: string): boolean => {
  const suf = raw.slice(2);
  return raw.startsWith('v_') && raw.length >= 3 && raw.length <= MAX_PAGE_ID_LEN
    && /^[a-z0-9][a-z0-9_-]*$/.test(suf) && !RESERVED_PAGE_SLUGS.has(raw) && !RESERVED_PAGE_SLUGS.has(suf);
};

export function defaultPageSlugForClass(classSlug: string): string {
  const max = MAX_PAGE_ID_LEN - 2;
  const key = classSlug.toLowerCase().replace(/[^a-z0-9_-]/g, '_').replace(/^[^a-z0-9]+/, '').slice(0, max);
  const cand = `v_${key || 'view'}`;
  return isValidPageSlug(cand) ? cand : `v_${`view_${key}`.slice(0, max)}`;
}

export const ERR_OFFLINE = 'E_OFFLINE',
  ERR_OFFLINE_ONE_WAY = 'E_OFFLINE_ONE_WAY',
  ERR_TAINT_BLOCKED = 'E_TAINT_BLOCKED',
  ERR_VIEW_CLASS_BUILTIN = 'E_VIEW_CLASS_BUILTIN',
  ERR_VIEW_CLASS_IN_USE = 'E_VIEW_CLASS_IN_USE',
  ERR_PLAN_STALE = 'E_PLAN_STALE',
  ERR_MAX_VIEW_SOURCES = 'E_MAX_VIEW_SOURCES',
  ERR_EMPTY_VIEW_SOURCES = 'E_EMPTY_VIEW_SOURCES',
  ERR_VIEW_LINK_CYCLE = 'E_VIEW_LINK_CYCLE';

export class ViewsApiError extends Error {
  readonly code: string;
  constructor(code: string, message: string) { super(message); this.name = 'ViewsApiError'; this.code = code; }
}

const SLUG_RE = /^[a-z][a-z0-9_-]{0,47}$/, ERR_CODE_RE = /\b(E_[A-Z0-9_]{2,40})\b/;
const FORBIDDEN_SANDBOX_CAPS = new Set(['agent.spawn', 'shell']);

export const TIER_COLUMNS: Readonly<Record<ViewportTier, number>> = Object.freeze({ wide: 4, medium: 3, compact: 2, mobile: 1 });
export const VIEW_SURFACES: readonly ViewSurface[] = Object.freeze(['grid', 'pane', 'split', 'inline', 'page', 'glance']);
export const VIEW_PARADIGMS: readonly ViewParadigm[] = Object.freeze(['imp.view@1', 'imp.doc@1', 'imp.markdown@1', 'imp.frame@1']);

export const isValidSlug = (raw: string): boolean => { const s = raw.trim(); return SLUG_RE.test(s) && !isProtoKey(s); };
export const viewsSnapKey = (storeId: string): string => { const s = storeId.trim() || 'default'; return s === 'default' ? 'snap:views_catalog' : `snap:views_catalog:${s}`; };
export const renderCacheKey = (o: { readonly classId?: string; readonly instanceId?: string; readonly version: number; readonly sha256?: string; readonly mode: string; readonly params?: string }): string =>
  (o.instanceId ? `i:${o.instanceId}:${o.version}:${o.mode}` : `c:${o.classId ?? ''}:${o.version}:${(o.sha256 ?? '').slice(0, 16)}:${o.mode}`) + (o.params ? `:${o.params}` : '');
export const isClassTainted = (c: Pick<ViewClassBody, 'tainted' | 'ring'>): boolean => c.tainted === true || c.ring === 'ring3b';
export const isDeclarativeParadigm = (p: ViewParadigm): boolean => p === 'imp.view@1' || p === 'imp.doc@1' || p === 'imp.markdown@1';
export const isPageBackedClass = (c: Pick<ViewClassBody, 'page' | 'paradigm'>): boolean => c.page !== undefined;
export const isModuleClass = (c: Pick<ViewClassBody, 'page' | 'paradigm'>): boolean => c.page !== undefined || c.paradigm === 'imp.module@1';
export const isClassDeletable = (c: Pick<ViewClassBody, 'origin' | 'ring' | 'lifecycle' | 'disk_mirror_path'>, owner?: string): boolean =>
  owner !== 'local:widgets' && c.origin !== 'builtin' && c.origin !== 'plugin' && c.ring !== 'ring1a' && c.ring !== 'ring1b' && (c.lifecycle === 'active' || c.lifecycle === 'deprecated');
export const isClassEditable = (c: Pick<ViewClassBody, 'origin' | 'ring' | 'paradigm' | 'lifecycle' | 'page'>, owner?: string): boolean => isClassDeletable(c, owner) && !isModuleClass(c);
export const isClassForkable = (c: Pick<ViewClassBody, 'paradigm' | 'lifecycle' | 'page' | 'origin'>): boolean =>
  c.lifecycle !== 'trashed' && c.lifecycle !== 'deleted' && c.paradigm !== 'imp.module@1'
  && ((c.page === undefined && (isDeclarativeParadigm(c.paradigm) || (c.origin !== 'builtin' && c.origin !== 'plugin'))) || isDeclarativeParadigm(c.paradigm));
export const isClassInstantiable = (c: Pick<ViewClassBody, 'paradigm' | 'lifecycle' | 'page' | 'supported_surfaces'>): boolean =>
  c.lifecycle === 'active' && !isModuleClass(c) && c.supported_surfaces.includes('grid');
export const isProjectedPageInstance = (r: ViewInstanceRecord, cls?: ViewClassRecord): boolean =>
  (cls !== undefined && isModuleClass(cls.class)) || r.owner.startsWith('plugin:');

export type ViewNavBlockReason = 'lifecycle' | 'disabled' | 'tainted' | 'read_only' | 'unsupported_surface' | 'offline';
export interface ViewNavTarget {
  readonly kind: 'page' | 'promoted' | 'promote' | 'blocked';
  readonly pageId: string;
  readonly pinned: boolean;
  readonly draggable: boolean;
  readonly reason?: ViewNavBlockReason;
}

/** Classifies whether a View Class row can be pinned or dragged onto the shared navigation bar. */
export function resolveViewNavTarget(
  rec: ViewClassRecord,
  opts: {
    readonly promo: ViewInstanceRecord | null;
    readonly pinned: ReadonlySet<string>;
    readonly known?: ReadonlySet<string> | null;
    readonly offline: boolean;
    readonly canQueue?: boolean;
  },
): ViewNavTarget {
  const c = rec.class;
  const block = (reason: ViewNavBlockReason, pageId = ''): ViewNavTarget =>
    ({ kind: 'blocked', pageId, pinned: false, draggable: false, reason });
  if (c.lifecycle !== 'active' && c.lifecycle !== 'deprecated') return block('lifecycle');
  if (c.page) {
    const pageId = c.page.page_id.trim().toLowerCase();
    if (!pageId || isProtoKey(pageId) || (opts.known && !opts.known.has(pageId))) return block('disabled', pageId);
    return { kind: 'page', pageId, pinned: opts.pinned.has(pageId), draggable: true };
  }
  if (isModuleClass(c)) return block('unsupported_surface');
  if (isClassTainted(c)) return block('tainted');
  if (rec.owner === 'local:widgets' || rec.owner.startsWith('plugin:')) return block('read_only');
  const offBlock = opts.offline && !opts.canQueue;
  const pslug = opts.promo && !opts.promo.instance.detached_snapshot ? opts.promo.instance.placement.page_slug : undefined;
  if (pslug && isValidPageSlug(pslug)) {
    const pinned = opts.pinned.has(pslug);
    return !pinned && offBlock
      ? { kind: 'promoted', pageId: pslug, pinned, draggable: false, reason: 'offline' }
      : { kind: 'promoted', pageId: pslug, pinned, draggable: true };
  }
  if (!isClassEditable(c, rec.owner)) return block('read_only');
  if (!c.supported_surfaces.includes('page')) return block('unsupported_surface');
  const pageId = defaultPageSlugForClass(c.slug);
  const pinned = opts.pinned.has(pageId);
  return !pinned && offBlock
    ? { kind: 'promote', pageId, pinned, draggable: false, reason: 'offline' }
    : { kind: 'promote', pageId, pinned, draggable: true };
}

const ORIGIN_BADGES = {
  builtin: { label: 'Built-in', tone: 'info' }, plugin: { label: 'Plugin', tone: 'accent' },
  workspace_repo: { label: 'Repo', tone: 'warn' }, user: { label: 'User', tone: 'neutral' },
} as const;
const NAV_BADGES = {
  primary: { label: 'Primary nav', tone: 'accent' }, actions: { label: 'Actions nav', tone: 'info' }, none: { label: 'Secondary page', tone: 'neutral' },
} as const;
export const describeOriginBadge = (o: ViewOrigin) => ORIGIN_BADGES[o];
export const describeNavBadge = (n: PageNavMode | undefined) => (n ? NAV_BADGES[n] : null);
export const describeNavPinOverride = (n: PageNavMode | undefined, pinned: boolean | undefined): 'Pinned' | 'Unpinned' | null => {
  if (!n || pinned === undefined) return null;
  const defPinned = n !== 'none';
  return pinned === defPinned ? null : (pinned ? 'Pinned' : 'Unpinned');
};
export const pageDefaultsStorageKey = (classId: string): string => `views:page_defaults:${classId}`;
export const CATALOG_SECTIONS_KEY = 'views:catalog:sections';
export type CatalogSectionId = 'pinned' | 'unpinned';
export type CatalogSectionsState = { readonly pinned: boolean; readonly unpinned: boolean };
export const readCatalogSections = (raw: unknown): CatalogSectionsState => {
  const o = isPlainObject(raw) ? raw : null;
  return { pinned: o?.['pinned'] !== false, unpinned: o?.['unpinned'] !== false };
};

/** Boundary-safe `state.local(...)` prefixes and exact keys owned by a deleted class/instance. */
export function deletedViewLocalTargets(opts: {
  readonly classId?: string;
  readonly slug?: string;
  readonly instanceIds?: readonly string[];
}): { readonly prefixes: string[]; readonly exact: string[] } {
  const prefixes = new Set<string>(), exact = new Set<string>();
  const addPageDef = (id: string): void => {
    for (const k of [pageDefaultsStorageKey(id), `views:page-defaults:${id}`]) {
      exact.add(k);
      prefixes.add(`${k}:`);
    }
  };
  const cid = opts.classId?.trim() ?? '', slug = opts.slug?.trim() ?? '';
  if (cid) { prefixes.add(`view:${cid}:`); addPageDef(cid); }
  if (slug) {
    prefixes.add(`block:views.${slug}:`);
    prefixes.add(`widget:views.${slug}:`);
    addPageDef(`views.${slug}`);
    addPageDef(slug);
  }
  for (const raw of opts.instanceIds ?? []) {
    const iid = raw.trim();
    if (iid) prefixes.add(`block:${iid}:`);
  }
  return { prefixes: [...prefixes], exact: [...exact] };
}

/** Formats the `CrossAppImpactSummary` line for the Phase-1 Delete View Class impact preview. */
export function formatCrossAppImpact(ca?: {
  readonly tagged_node_count: number;
  readonly tag_attachment_count: number;
  readonly affected_tags?: readonly string[];
  readonly sibling_link_count: number;
  readonly overlay_instance_ref_count: number;
}): string {
  if (!ca) return 'None';
  const parts: string[] = [];
  if (ca.tagged_node_count > 0) {
    const tags = ca.affected_tags?.length ? ` (${ca.affected_tags.join(', ')})` : '';
    parts.push(`${ca.tagged_node_count} tagged node${ca.tagged_node_count === 1 ? '' : 's'}${tags}`);
  }
  if (ca.sibling_link_count > 0) parts.push(`${ca.sibling_link_count} sibling link${ca.sibling_link_count === 1 ? '' : 's'}`);
  if (ca.overlay_instance_ref_count > 0) parts.push(`${ca.overlay_instance_ref_count} overlay ref${ca.overlay_instance_ref_count === 1 ? '' : 's'}`);
  return parts.join(' · ') || 'None';
}

const isSelfBlockedParam = (cls: Pick<ViewClassBody, 'page'>, id: string, k: string): boolean =>
  id === 'views' && (k === 'view_id' || k === cls.page?.detail_param || Boolean(cls.page?.unwind_params?.includes(k)));

export const configurablePageParams = (cls: Pick<ViewClassBody, 'slug' | 'page' | 'params_schema'>): [string, ViewParamDef][] => {
  const id = (cls.page?.page_id ?? cls.slug).trim();
  return Object.entries(cls.params_schema).filter(([k]) => !isSelfBlockedParam(cls, id, k));
};

export function buildOpenPageIntent(
  cls: Pick<ViewClassBody, 'slug' | 'page' | 'params_schema'>, overrides?: JsonObject,
): Record<string, unknown> | null {
  if (!cls.page) return null;
  const id = cls.page.page_id.trim();
  if (!id || isProtoKey(id)) return null;
  const isSelf = id === 'views', out: Record<string, unknown> = { view: id };
  const allow = new Set(cls.page.params ?? Object.keys(cls.params_schema));
  const merged: Record<string, unknown> = { ...cls.page.param_defaults, ...overrides };
  for (const [k, v] of Object.entries(merged)) {
    if (!allow.has(k) || k === 'view' || isProtoKey(k) || isSelfBlockedParam(cls, id, k) || v == null) continue;
    const s = (Array.isArray(v) ? v.join(',') : String(v)).trim();
    if (s) out[k] = s;
  }
  if (isSelf) {
    for (const k of allow) {
      if (k !== 'view' && !isProtoKey(k) && !(k in out)) out[k] = null;
    }
    out['view_id'] = null;
    out['section'] = null;
  }
  return out;
}

export const countViewSources = (spec: unknown): number =>
  isPlainObject(spec) && isPlainObject(spec['sources']) ? Object.keys(spec['sources']).length : 0;

const SNAP_READS = new Set(['Node', 'EventsSince', 'EventsQuery', 'Edges', 'TagCounts', 'Snapshot', 'HeadSeq', 'AfterCursor', 'SyncMeta']);

export const hasRpcViewSources = (spec: unknown): boolean =>
  isPlainObject(spec) && isPlainObject(spec['sources'])
  && Object.values(spec['sources']).some((s) => isPlainObject(s) && isPlainObject(s['rpc']));

export const hasSnapshotViewSources = (spec: unknown): boolean =>
  isPlainObject(spec) && isPlainObject(spec['sources'])
  && Object.values(spec['sources']).some((s) => {
    if (!isPlainObject(s)) return false;
    const r = s['read'];
    return isPlainObject(s['rpc']) || (typeof r === 'string' ? SNAP_READS.has(r) : isPlainObject(r) && Object.keys(r).some((k) => SNAP_READS.has(k)));
  });

export function checkViewSourcesLimit(
  paradigm: ViewParadigm, spec: unknown,
): { readonly ok: true; readonly count: number } | { readonly ok: false; readonly count: number; readonly message: string } {
  if (paradigm !== 'imp.view@1') return { ok: true, count: 0 };
  const hasExplicit = isPlainObject(spec) && Object.hasOwn(spec, 'sources') && isPlainObject(spec['sources']);
  const count = countViewSources(spec);
  if (hasExplicit && count === 0) {
    return { ok: false, count: 0, message: `${ERR_EMPTY_VIEW_SOURCES}: explicit sources must declare 1..${MAX_VIEW_SOURCES} sources (omit for static views).` };
  }
  return count > MAX_VIEW_SOURCES
    ? { ok: false, count, message: `${ERR_MAX_VIEW_SOURCES}: imp.view@1 has ${count} sources (max ${MAX_VIEW_SOURCES}).` }
    : { ok: true, count };
}

const cleanScopes = (arr: readonly string[]): string[] => arr.filter((s) => typeof s === 'string' && s.length > 0 && !isProtoKey(s));
const deriveScopes = (caps: readonly string[], pfx: string): string[] => cleanScopes(caps.filter((c) => c.startsWith(pfx)).map((c) => c.slice(pfx.length)));

export function resolveEffectiveManifest(
  raw: ViewCapabilityManifest | undefined,
  opts: { readonly tainted: boolean; readonly firstParty?: boolean; readonly readOnly?: boolean },
): CapabilityManifest {
  const tainted = opts.tainted === true || raw?.tainted === true, ro = tainted || opts.readOnly === true;
  const caps: Capability[] = [];
  for (const c of raw?.capabilities ?? []) {
    if (isValidCapability(c) && ((opts.firstParty === true && !ro) || !FORBIDDEN_SANDBOX_CAPS.has(c)) && (!ro || isReadOnlyCapability(c)) && !caps.includes(c)) caps.push(c);
  }
  if (!caps.includes('ui.read')) caps.unshift('ui.read');
  const reads = raw?.reads !== undefined ? cleanScopes(raw.reads) : caps.includes('state.read') ? ['*'] : (() => { const d = deriveScopes(caps, 'state.read:'); return d.length ? d : undefined; })();
  const writes = ro ? undefined : (raw?.writes !== undefined ? cleanScopes(raw.writes) : deriveScopes(caps, 'state.write:'));
  const base: CapabilityManifest = {
    capabilities: caps, ...(reads !== undefined && { reads }), ...(writes?.length ? { writes } : {}), ...(tainted && { tainted: true }),
  };
  return freezeManifest(tainted ? clampTaintedManifest(base) : base);
}

const clampSpan = (v: number, max = MAX_GRID_SPAN): number => Number.isFinite(v) ? Math.min(Math.max(1, Math.trunc(max)), Math.max(1, Math.trunc(v))) : 1;
const normGrid = (g: GridPlacement): GridPlacement => ({
  ...(g.col !== undefined && { col: g.col }), ...(g.row !== undefined && { row: g.row }),
  col_span: clampSpan(g.col_span), row_span: clampSpan(g.row_span),
});

export interface EffectiveTierPlacement {
  readonly tier: ViewportTier; readonly order: number; readonly grid: GridPlacement; readonly hasTierOverride: boolean;
}

export function resolveTierPlacement(p: ViewPlacement, tier: ViewportTier): EffectiveTierPlacement {
  const d = p.tier_deltas?.[tier];
  const g = d?.grid ?? p.grid ?? { col_span: p.size_slot === 'sm' ? 1 : p.size_slot === 'lg' ? 4 : 2, row_span: 1 };
  return {
    tier,
    order: typeof d?.order === 'number' && Number.isFinite(d.order) && d.order >= 0 ? Math.trunc(d.order) : p.order,
    grid: normGrid(g),
    hasTierOverride: Boolean(d && (d.order !== undefined || d.grid !== undefined || d.split_ratio !== undefined)),
  };
}

const tierPatch = (p: ViewPlacement, tier: ViewportTier, patch: { readonly order?: number; readonly grid?: GridPlacement }): ViewPerTierLayoutDeltas => ({
  [tier]: {
    ...p.tier_deltas?.[tier],
    ...(patch.order !== undefined && { order: Math.max(0, Math.trunc(patch.order)) }),
    ...(patch.grid !== undefined && { grid: normGrid(patch.grid) }),
  },
});

export const sortInstancesForTier = (list: readonly ViewInstanceRecord[], tier: ViewportTier): ViewInstanceRecord[] =>
  [...list].sort((a, b) => (resolveTierPlacement(a.instance.placement, tier).order - resolveTierPlacement(b.instance.placement, tier).order) || a.instance.id.localeCompare(b.instance.id));

export function buildReorderMoves(instances: readonly ViewInstanceRecord[], tier: ViewportTier, instanceId: string, targetIndex: number): ViewInstanceMoveReq[] {
  const ord = sortInstancesForTier(instances, tier), from = ord.findIndex((r) => r.instance.id === instanceId);
  if (from < 0 || ord.length < 2) return [];
  const to = Math.min(ord.length - 1, Math.max(0, Math.trunc(targetIndex)));
  if (from === to) return [];
  const [mv] = ord.splice(from, 1);
  if (mv) ord.splice(to, 0, mv);
  return ord.flatMap((r, i) => resolveTierPlacement(r.instance.placement, tier).order === i
    ? [] : [{ instance_id: r.instance.id, expected_version: r.node_version, tier_deltas: tierPatch(r.instance.placement, tier, { order: i }) }]);
}

export function buildResizeMove(rec: ViewInstanceRecord, tier: ViewportTier, colSpan: number, rowSpan: number): ViewInstanceMoveReq | null {
  const eff = resolveTierPlacement(rec.instance.placement, tier), c = clampSpan(colSpan, MAX_DASHBOARD_COLS), r = clampSpan(rowSpan, MAX_DASHBOARD_ROWS);
  return eff.grid.col_span === c && eff.grid.row_span === r ? null
    : { instance_id: rec.instance.id, expected_version: rec.node_version, tier_deltas: tierPatch(rec.instance.placement, tier, { grid: { ...eff.grid, col_span: c, row_span: r } }) };
}

export const isLiveInstance = (r: ViewInstanceRecord): boolean => r.instance.lifecycle === 'active' || r.instance.lifecycle === 'constructing';
export const isPendingInstance = (r: ViewInstanceRecord): boolean => r.node_version === 0 && r.instance.lifecycle === 'constructing';

export const filterDashboardInstances = (
  list: readonly ViewInstanceRecord[],
  o: { readonly workbenchId: string; readonly surface: 'grid' | 'all' | ViewSurface; readonly containerId?: string },
): ViewInstanceRecord[] => list.filter((r) =>
  isLiveInstance(r) && (!o.workbenchId || r.instance.placement.workbench_id === o.workbenchId)
  && (o.surface === 'all' || r.instance.surface === o.surface) && (!o.containerId || r.instance.placement.container_id === o.containerId));

export type ViewOriginFilter = 'all' | ViewOrigin;
export type ViewStatusFilter = 'all' | 'active' | 'deprecated' | 'trashed';

export interface ParsedViewsFilterQuery {
  readonly origin?: ViewOriginFilter;
  readonly status?: ViewStatusFilter;
  readonly text: string;
  readonly terms: readonly string[];
}

export interface ViewsFilterState {
  readonly origin: ViewOriginFilter;
  readonly status: ViewStatusFilter;
  readonly text: string;
}

export interface ViewsFilterShortcut {
  readonly id: string;
  readonly label: string;
  readonly active: boolean;
  readonly count?: number;
}

const ORIGIN_TOKENS: Readonly<Record<string, ViewOriginFilter>> = {
  all: 'all', builtin: 'builtin', 'built-in': 'builtin', plugin: 'plugin',
  user: 'user', workspace_repo: 'workspace_repo', repo: 'workspace_repo',
};
const STATUS_TOKENS: Readonly<Record<string, ViewStatusFilter>> = {
  all: 'all', active: 'active', deprecated: 'deprecated', trashed: 'trashed',
};
const ORIGIN_FACETS: readonly ViewOrigin[] = ['user', 'builtin', 'plugin', 'workspace_repo'];
const STATUS_FACETS: readonly (readonly [Exclude<ViewStatusFilter, 'active'>, string])[] = [
  ['deprecated', 'Deprecated'], ['trashed', 'Trashed'], ['all', 'All states'],
];

const lookupToken = <T extends string>(map: Readonly<Record<string, T>>, raw: unknown): T | undefined => {
  if (typeof raw !== 'string') return undefined;
  const k = raw.trim().toLowerCase();
  return Object.hasOwn(map, k) ? map[k] : undefined;
};

export const parseViewOrigin = (v: unknown): ViewOriginFilter => lookupToken(ORIGIN_TOKENS, v) ?? 'all';
export const parseViewStatus = (v: unknown): ViewStatusFilter => lookupToken(STATUS_TOKENS, v) ?? 'active';

/** Parses `origin:`, `status:`, and `is:` facet tokens (optional `#` prefix); unknown tokens stay plain text. */
export function parseViewsFilterQuery(raw: string): ParsedViewsFilterQuery {
  let origin: ViewOriginFilter | undefined, status: ViewStatusFilter | undefined;
  const parts: string[] = [];
  for (const tok of raw.trim().split(/\s+/)) {
    if (!tok) continue;
    const body = tok.startsWith('#') ? tok.slice(1) : tok, sep = body.indexOf(':');
    if (sep > 0) {
      const k = body.slice(0, sep).toLowerCase(), v = body.slice(sep + 1);
      if (k === 'origin') { const o = lookupToken(ORIGIN_TOKENS, v); if (o) { origin = o; continue; } }
      else if (k === 'status') { const s = lookupToken(STATUS_TOKENS, v); if (s) { status = s; continue; } }
      else if (k === 'is') {
        const s = lookupToken(STATUS_TOKENS, v);
        if (s && s !== 'all') { status = s; continue; }
        const o = lookupToken(ORIGIN_TOKENS, v);
        if (o && o !== 'all') { origin = o; continue; }
      }
    }
    parts.push(tok);
  }
  return { ...(origin !== undefined && { origin }), ...(status !== undefined && { status }), text: parts.join(' '), terms: parts.map((t) => t.toLowerCase()) };
}

export function formatViewsFilterQuery(s: ViewsFilterState): string {
  const parts: string[] = [];
  if (s.origin !== 'all') parts.push(`origin:${s.origin}`);
  if (s.status !== 'active') parts.push(`status:${s.status}`);
  const t = s.text.trim();
  if (t) parts.push(t);
  return parts.join(' ');
}

export function resolveViewsFilterParams(
  p: { readonly q?: unknown; readonly origin?: unknown; readonly status?: unknown },
): ViewsFilterState & { readonly query: string } {
  const parsed = parseViewsFilterQuery(typeof p.q === 'string' ? p.q : '');
  const origin = parsed.origin ?? parseViewOrigin(p.origin);
  const status = parsed.status ?? parseViewStatus(p.status);
  return { origin, status, text: parsed.text, query: formatViewsFilterQuery({ origin, status, text: parsed.text }) };
}

export function applyViewsFilterShortcut(s: ViewsFilterState, id: string, active: boolean): ViewsFilterState {
  if (id.startsWith('origin:')) {
    const o = lookupToken(ORIGIN_TOKENS, id.slice(7));
    if (o && o !== 'all') return { ...s, origin: active ? o : (s.origin === o ? 'all' : s.origin) };
  } else if (id.startsWith('status:')) {
    const st = lookupToken(STATUS_TOKENS, id.slice(7));
    if (st && st !== 'active') return { ...s, status: active ? st : (s.status === st ? 'active' : s.status) };
  }
  return s;
}

/** Builds label-only non-default `<imp-filter-box>` / `?` shortcuts with cross-filtered non-deleted counts. */
export function buildViewsFilterShortcuts(
  classes: readonly ViewClassRecord[],
  active: { readonly origin: ViewOriginFilter; readonly status: ViewStatusFilter },
): readonly ViewsFilterShortcut[] {
  const oCnt: Record<ViewOrigin, number> = { user: 0, builtin: 0, plugin: 0, workspace_repo: 0 };
  const sCnt: Record<Exclude<ViewStatusFilter, 'active'>, number> = { deprecated: 0, trashed: 0, all: 0 };
  for (const { class: c } of classes) {
    if (c.lifecycle === 'deleted') continue;
    if (active.status === 'all' || c.lifecycle === active.status) oCnt[c.origin] += 1;
    if (active.origin === 'all' || c.origin === active.origin) {
      sCnt.all += 1;
      if (c.lifecycle === 'deprecated' || c.lifecycle === 'trashed') sCnt[c.lifecycle] += 1;
    }
  }
  const mk = (id: string, label: string, on: boolean, n: number): ViewsFilterShortcut => ({ id, label, active: on, ...(n > 0 && { count: n }) });
  return Object.freeze([
    ...ORIGIN_FACETS.map((o) => mk(`origin:${o}`, ORIGIN_BADGES[o].label, active.origin === o, oCnt[o])),
    ...STATUS_FACETS.map(([st, label]) => mk(`status:${st}`, label, active.status === st, sCnt[st])),
  ]);
}

export function filterClasses(
  classes: readonly ViewClassRecord[],
  o: { readonly q: string; readonly origin?: ViewOriginFilter; readonly status?: 'all' | ViewClassLifecycle },
): ViewClassRecord[] {
  const parsed = parseViewsFilterQuery(o.q);
  const origin = parsed.origin ?? o.origin ?? 'all', status = parsed.status ?? o.status ?? 'active', terms = parsed.terms;
  const rank = (x: ViewClassBody): number => x.page?.nav === 'primary' ? 0 : x.page?.nav === 'actions' ? 1 : x.page ? 2 : 3;
  return classes
    .filter(({ class: c }) => {
      if ((c.lifecycle === 'deleted' && status !== 'deleted') || (status !== 'all' && c.lifecycle !== status) || (origin !== 'all' && c.origin !== origin)) return false;
      if (!terms.length) return true;
      const fields = [c.title, c.slug, c.description, c.paradigm, c.id, c.plugin ?? '', describeOriginBadge(c.origin).label, c.page?.nav ?? ''].map((s) => s.toLowerCase());
      return terms.every((t) => fields.some((f) => f.includes(t)));
    })
    .sort((a, b) => (rank(a.class) - rank(b.class))
      || (a.class.page && b.class.page ? a.class.page.nav_order - b.class.page.nav_order : 0)
      || a.class.title.localeCompare(b.class.title) || a.class.slug.localeCompare(b.class.slug));
}

/** Splits pre-sorted catalog items into `pinned` (live nav order, stable fallback) and `unpinned`. */
export function groupCatalogByPin<T extends { readonly navPinned: boolean; readonly navPageId: string }>(
  items: readonly T[],
  pinnedOrder?: readonly string[] | null,
): { readonly pinned: T[]; readonly unpinned: T[] } {
  const pinned: T[] = [], unpinned: T[] = [];
  for (const it of items) (it.navPinned ? pinned : unpinned).push(it);
  if (pinnedOrder?.length && pinned.length > 1) {
    const rank = new Map<string, number>();
    pinnedOrder.forEach((id, i) => { if (!rank.has(id)) rank.set(id, i); });
    const pos = (it: T): number => rank.get(it.navPageId) ?? pinnedOrder.length;
    pinned.sort((a, b) => pos(a) - pos(b));
  }
  return { pinned, unpinned };
}

export type ResolvedViewSelection =
  | { readonly kind: 'none' }
  | { readonly kind: 'instance'; readonly instance: ViewInstanceRecord; readonly cls: ViewClassRecord | undefined }
  | { readonly kind: 'class'; readonly cls: ViewClassRecord }
  | { readonly kind: 'missing'; readonly id: string };

export function resolveSelection(viewId: string, classes: readonly ViewClassRecord[], instances: readonly ViewInstanceRecord[]): ResolvedViewSelection {
  const id = viewId.trim();
  if (!id) return { kind: 'none' };
  const inst = instances.find((r) => r.instance.id === id);
  if (inst) return { kind: 'instance', instance: inst, cls: classes.find((c) => c.class.id === inst.instance.class_id) };
  const cls = classes.find((c) => c.class.id === id || c.class.slug === id);
  return cls ? { kind: 'class', cls } : { kind: 'missing', id };
}

export const readPromotedPageSlug = (p: JsonObject): string => (typeof p['view'] === 'string' && p['view'].startsWith('v_') ? p['view'].trim() : '');

export function resolveEffectiveSelection(pageSlug: string, viewId: string, classes: readonly ViewClassRecord[], instances: readonly ViewInstanceRecord[]): ResolvedViewSelection {
  if (pageSlug) {
    const live = instances.find((r) => r.instance.placement.page_slug === pageSlug && r.instance.surface === 'page' && isLiveInstance(r));
    if (live && (!viewId || live.instance.id === viewId)) return resolveSelection(live.instance.id, classes, instances);
    if (!viewId) {
      const any = instances.find((r) => r.instance.placement.page_slug === pageSlug);
      return any ? resolveSelection(any.instance.id, classes, instances) : { kind: 'missing', id: pageSlug };
    }
  }
  return resolveSelection(viewId, classes, instances);
}

export const isPromotedInstanceStale = (inst: ViewInstanceRecord, cls?: ViewClassRecord): boolean => {
  const i = inst.instance, lc = cls?.class.lifecycle;
  return !isLiveInstance(inst) || i.surface !== 'page' || Boolean(i.detached_snapshot) || (lc !== undefined && lc !== 'active' && lc !== 'deprecated');
};

export const formatPlacementSummary = (
  i: ViewInstanceRecord['instance'], tier: string, eff: { readonly grid: { readonly col_span: number; readonly row_span: number }; readonly order: number },
): string => `Surface: ${i.surface === 'page' && i.placement.page_slug ? `page (?view=${i.placement.page_slug}, nav=${i.placement.page_nav ?? 'none'})` : i.surface} · ${tier}: ${eff.grid.col_span}×${eff.grid.row_span} · #${eff.order}`;

export const effectiveInstanceVersion = (inst: ViewInstanceRecord, cls?: ViewClassRecord): number =>
  (inst.instance.upgrade_policy === 'pin_version' && inst.instance.pinned_class_version) || cls?.class.lkg_version || cls?.class.class_version || 1;

export function formatParamValue(def: ViewParamDef, value: JsonValue | undefined): string {
  const v = value === undefined ? def.default : value;
  return v == null ? '' : def.type === 'string_list' && Array.isArray(v) ? v.map(String).join(', ') : String(v);
}

export function parseParamInput(
  name: string, def: ViewParamDef, raw: string | boolean,
): { readonly ok: true; readonly value?: JsonValue } | { readonly ok: false; readonly error: string } {
  if (def.type === 'boolean') {
    if (typeof raw === 'boolean') return { ok: true, value: raw };
    const s = raw.trim().toLowerCase();
    return !s && !def.required ? { ok: true } : s === 'true' || s === 'false' ? { ok: true, value: s === 'true' } : { ok: false, error: `${name}: true/false` };
  }
  const text = String(raw), t = text.trim();
  if (!t) return def.required && def.default === undefined ? { ok: false, error: `${name} required` } : def.type === 'string' && def.required ? { ok: true, value: '' } : { ok: true };
  if (def.type === 'number') {
    const n = Number(t);
    return !Number.isFinite(n) || (def.min !== undefined && n < def.min) || (def.max !== undefined && n > def.max)
      ? { ok: false, error: `${name} out of range` } : { ok: true, value: n };
  }
  if (def.type === 'string_list') return { ok: true, value: text.split(',').map((s) => s.trim()).filter(Boolean) };
  return def.enum?.length && !def.enum.some((e) => String(e) === text)
    ? { ok: false, error: `${name} must be in ${def.enum.join(', ')}` } : { ok: true, value: text };
}

export function parseJsonObject(label: string, raw: string, allowEmpty = false): { readonly ok: true; readonly value: JsonObject } | { readonly ok: false; readonly error: string } {
  const t = raw.trim();
  if (!t) return allowEmpty ? { ok: true, value: {} } : { ok: false, error: `${label} required` };
  let p: unknown;
  try { p = JSON.parse(t); } catch (e) { return { ok: false, error: `${label}: ${e instanceof Error ? e.message : String(e)}` }; }
  if (!isPlainObject(p) || Object.keys(p).some(isProtoKey)) return { ok: false, error: `${label} must be a plain JSON object` };
  return { ok: true, value: p as JsonObject };
}

export function applyInstanceParamsToDoc(doc: UiDocument, paramValues?: JsonObject, filterState?: JsonObject): UiDocument {
  const clean: Record<string, unknown> = {}, merged: Record<string, JsonValue> = { ...paramValues, ...filterState };
  for (const [k, v] of Object.entries(doc as unknown as Record<string, unknown>)) {
    if (k !== 'read_only_snapshot' && k !== 'frozen_paradigm' && !isProtoKey(k)) clean[k] = v;
  }
  if (doc.params) {
    const p: Record<string, { readonly default: string }> = {};
    for (const [k, def] of Object.entries(doc.params)) {
      if (isProtoKey(k)) continue;
      const v = Object.hasOwn(merged, k) ? merged[k] : undefined;
      p[k] = { default: v == null ? def.default : Array.isArray(v) ? v.join(',') : String(v) };
    }
    clean['params'] = p;
  }
  if (doc.form && Object.keys(merged).length) {
    const f: Record<string, unknown> = {};
    for (const [k, def] of Object.entries(doc.form)) if (!isProtoKey(k)) f[k] = Object.hasOwn(merged, k) ? { ...def, default: merged[k] } : def;
    clean['form'] = f;
  }
  return clean as unknown as UiDocument;
}

const FILTER_SELECT_ID_RE = /-filter(?:-\d+)?$/;

/** Collects default values for param-bound `*-filter` / `*-filter-N` `<imp-select>` nodes (excluding sort/form selects). */
export function collectDocFilterSelectDefaults(doc: UiDocument): Map<string, string> {
  const out = new Map<string, string>();
  const rec = doc as unknown as Record<string, unknown>;
  const params = isPlainObject(rec['params']) ? rec['params'] : null;
  const visit = (raw: unknown): void => {
    if (!isPlainObject(raw)) return;
    const id = typeof raw['id'] === 'string' ? raw['id'] : '';
    const bind = isPlainObject(raw['bind']) ? raw['bind'] : null;
    if (raw['tag'] === 'imp-select' && FILTER_SELECT_ID_RE.test(id) && bind?.['scope'] === 'param') {
      const key = typeof bind['key'] === 'string' && !isProtoKey(bind['key']) ? bind['key'] : '';
      const pDef = key && params && Object.hasOwn(params, key) && isPlainObject(params[key]) ? params[key]['default'] : undefined;
      const def = bind['default'] ?? pDef;
      out.set(id, def == null ? '' : String(def));
    }
    const kids = raw['children'];
    if (Array.isArray(kids)) for (const k of kids) visit(k);
  };
  visit(rec['root']);
  if (Array.isArray(rec['nodes'])) for (const n of rec['nodes']) visit(n);
  return out;
}

export function checkLinkCycles(
  instances: readonly ViewInstanceRecord[], candidateId?: string,
  candidateBindings?: readonly ParamLinkBinding[], candidateFollows?: string | null,
): { readonly ok: true } | { readonly ok: false; readonly error: string } {
  const adj = new Map<string, Set<string>>();
  const edge = (a: string, b: string): string | null => {
    const s = a.trim(), d = b.trim();
    if (!s || !d) return null;
    if (s === d) return `${ERR_VIEW_LINK_CYCLE}: self-link '${s}'`;
    let set = adj.get(s); if (!set) adj.set(s, set = new Set()); set.add(d);
    return null;
  };
  const add = (id: string, lbs?: readonly ParamLinkBinding[], fol?: string): string | null => {
    if (fol) { const e = edge(fol, id); if (e) return e; }
    for (const b of lbs ?? []) {
      if (!b.source_key.trim() || !b.target_param.trim() || isProtoKey(b.source_key) || isProtoKey(b.target_param)) return 'invalid link_binding';
      const e = edge(b.from_instance?.trim() || id, b.target_instance?.trim() || id);
      if (e) return e;
    }
    return null;
  };
  for (const r of instances) {
    if (isLiveInstance(r) && r.instance.id !== candidateId) {
      const e = add(r.instance.id, r.instance.link_bindings, r.follows_selection_of);
      if (e) return { ok: false, error: e };
    }
  }
  if (candidateId) {
    const p = instances.find((r) => r.instance.id === candidateId);
    const e = add(candidateId, candidateBindings === undefined ? p?.instance.link_bindings : candidateBindings,
      candidateFollows === undefined ? p?.follows_selection_of : (candidateFollows || undefined));
    if (e) return { ok: false, error: e };
  }
  const seen = new Map<string, 1 | 2>();
  const dfs = (u: string): boolean => {
    seen.set(u, 1);
    for (const v of adj.get(u) ?? []) if (seen.get(v) === 1 || (!seen.get(v) && dfs(v))) return true;
    seen.set(u, 2); return false;
  };
  for (const k of adj.keys()) if (!seen.get(k) && dfs(k)) return { ok: false, error: `${ERR_VIEW_LINK_CYCLE}: cycle at '${k}'` };
  return { ok: true };
}

export function readPrincipalSelection(inst: ViewInstanceRecord['instance'], principal?: string): readonly FrameSelectionRef[] {
  const m = inst.selection;
  if (!m) return [];
  if (principal) return Object.hasOwn(m, principal) ? (m[principal] ?? []) : [];
  if (Object.hasOwn(m, 'human:owner')) return m['human:owner'] ?? [];
  const ks = Object.keys(m).filter((k) => !isProtoKey(k));
  return ks.length === 1 ? (m[ks[0]!] ?? []) : [];
}

export interface LinkedInstanceState {
  readonly paramValues: JsonObject; readonly filterState: JsonObject;
  readonly linkedFrom: readonly string[]; readonly activeSelection: readonly FrameSelectionRef[];
}

export function resolveLinkedInstanceState(target: ViewInstanceRecord, instances: readonly ViewInstanceRecord[], principal?: string): LinkedInstanceState {
  const id = target.instance.id, paramValues: Record<string, JsonValue> = { ...target.instance.param_values }, filterState: Record<string, JsonValue> = { ...target.instance.filter_state };
  if (target.instance.detached_snapshot) return { paramValues, filterState, linkedFrom: [], activeSelection: [] };
  const byId = new Map(instances.filter(isLiveInstance).map((r) => [r.instance.id, r])), sources = new Set<string>();
  let activeSelection: readonly FrameSelectionRef[] = [];
  const fol = target.follows_selection_of && target.follows_selection_of !== id ? byId.get(target.follows_selection_of) : undefined;
  if (fol) {
    sources.add(fol.instance.id);
    const sel = activeSelection = readPrincipalSelection(fol.instance, principal), f = sel[0], fld = f?.field?.trim();
    if (f) {
      filterState['selected_id'] = f.id;
      if (sel.length > 1) filterState['selected_ids'] = sel.map((s) => s.id);
      if (fld && !isProtoKey(fld)) filterState[fld] = f.value ?? f.id;
    }
  }
  const bind = (srcId: string, { source_key: k, target_param: tp }: ParamLinkBinding): void => {
    const src = srcId !== id && !isProtoKey(tp) && !isProtoKey(k) ? byId.get(srcId) : undefined;
    if (!src) return;
    sources.add(srcId);
    let v: JsonValue | undefined;
    if (Object.hasOwn(src.instance.filter_state, k)) v = src.instance.filter_state[k];
    else if (Object.hasOwn(src.instance.param_values, k)) v = src.instance.param_values[k];
    else {
      const sel = readPrincipalSelection(src.instance, principal), f = sel[0];
      if (f) v = k === 'selection' || k === 'selected_id' ? (f.value ?? f.id) : k === 'selected_ids' ? sel.map((s) => s.id) : (() => { const h = sel.find((s) => s.field === k); return h ? (h.value ?? h.id) : undefined; })();
    }
    if (v !== undefined) paramValues[tp] = v;
  };
  for (const r of byId.values()) if (r.instance.id !== id) for (const b of r.instance.link_bindings ?? []) if (b.target_instance === id) bind(b.from_instance || r.instance.id, b);
  for (const b of target.instance.link_bindings ?? []) if (b.from_instance && (!b.target_instance || b.target_instance === id)) bind(b.from_instance, b);
  return { paramValues, filterState, linkedFrom: [...sources].sort(), activeSelection };
}

export function previewParamMigrations(cur: JsonObject, migs: readonly ParamMigration[] | undefined, fromVer: number, toVer: number): JsonObject {
  const out: Record<string, JsonValue> = { ...cur };
  if (fromVer >= toVer) return out;
  for (const m of migs ?? []) {
    const p = m.param;
    if (m.from_version < fromVer || m.to_version > toVer || isProtoKey(p)) continue;
    if (m.op === 'rename' && m.to_param && !isProtoKey(m.to_param) && Object.hasOwn(out, p)) {
      const v = out[p]!; delete out[p]; if (!Object.hasOwn(out, m.to_param)) out[m.to_param] = v;
    } else if (m.op === 'set_default' && m.default_value !== undefined && !Object.hasOwn(out, p)) out[p] = m.default_value;
    else if (m.op === 'drop') delete out[p];
    else if (m.op === 'map_value' && m.value_map && Object.hasOwn(out, p)) {
      const k = typeof out[p] === 'string' ? out[p] : JSON.stringify(out[p]);
      if (Object.hasOwn(m.value_map, k)) out[p] = m.value_map[k]!; else if (m.default_value !== undefined) out[p] = m.default_value;
    }
  }
  return out;
}

export const diffCapabilityManifests = (a: ViewCapabilityManifest, b: ViewCapabilityManifest) => ({
  added: b.capabilities.filter((c) => !a.capabilities.includes(c)),
  removed: a.capabilities.filter((c) => !b.capabilities.includes(c)),
});

export type DetachedKind =
  | { readonly paradigm: 'imp.frame@1'; readonly title: string }
  | { readonly paradigm: 'imp.doc@1'; readonly doc: UiDocument }
  | { readonly paradigm: 'imp.view@1'; readonly spec: JsonObject }
  | { readonly paradigm: 'imp.markdown@1'; readonly content?: string; readonly path?: string; readonly emptyLabel?: string }
  | { readonly paradigm: 'unknown' };

export function classifyDetachedSnapshot(snap: DetachedSnapshot): DetachedKind {
  const f = snap.frozen_document;
  if (!isPlainObject(f)) return { paradigm: 'unknown' };
  if (f['frozen_paradigm'] === 'imp.frame@1') return { paradigm: 'imp.frame@1', title: typeof f['title'] === 'string' ? f['title'] : snap.source_class_id };
  if (f['schemaVersion'] === 1 && (isPlainObject(f['root']) || typeof f['root'] === 'string')) return { paradigm: 'imp.doc@1', doc: applyInstanceParamsToDoc(f as unknown as UiDocument) };
  if (f['v'] === 1 && Array.isArray(f['atoms'])) return { paradigm: 'imp.view@1', spec: f as JsonObject };
  const c = f['content'], p = f['path'], e = f['empty_label'];
  return typeof c === 'string' || typeof p === 'string'
    ? { paradigm: 'imp.markdown@1', ...(typeof c === 'string' && { content: c }), ...(typeof p === 'string' && { path: p }), ...(typeof e === 'string' && { emptyLabel: e }) }
    : { paradigm: 'unknown' };
}

export const formatSharedSource = (r: SharedSourceRef): string =>
  r.kind === 'nodes' ? `nodes${r.tags?.length ? ` (${r.tags.join(', ')})` : ''}`
    : r.kind === 'events' ? 'events' : `${r.kind} ${(r.table ?? r.edge_kind ?? r.path ?? r.endpoint) ?? '—'}`;

const MIRROR_STATES = {
  in_sync: { label: 'Mirror in sync', tone: 'ok' }, missing_on_disk: { label: 'Mirror missing', tone: 'warn' },
  drifted_on_disk: { label: 'Mirror drifted', tone: 'warn' }, disabled: { label: 'No disk mirror', tone: 'neutral' },
} as const;
export const describeMirrorState = (s: MirrorSyncState) => MIRROR_STATES[s];

export function parseViewErrorCode(err: unknown): string | undefined {
  const code = err && typeof err === 'object' ? (err as { code?: unknown }).code : undefined;
  return typeof code === 'string' && code.startsWith('E_') ? code : ERR_CODE_RE.exec(formatErrorMessage(err))?.[1];
}
export const formatErrorMessage = (err: unknown): string => (err instanceof Error && err.message ? err.message : String(err));
export const isAbortError = (err: unknown): boolean => Boolean(err && typeof err === 'object' && (err as { name?: unknown }).name === 'AbortError');
export const viewErrorStatus = (err: unknown): number => {
  const s = err && typeof err === 'object' ? (err as { status?: unknown }).status : 0;
  return typeof s === 'number' && Number.isFinite(s) ? s : 0;
};
export const isViewConflictError = (err: unknown): boolean =>
  viewErrorStatus(err) === 409 || ['E_CONFLICT', 'E_VERSION_CONFLICT', 'E_CAS_CONFLICT', ERR_PLAN_STALE].includes(parseViewErrorCode(err) ?? '');

export const classRowSig = (rec: ViewClassRecord, cnt: number, sel: boolean, off: boolean, navSig = ''): string => {
  const c = rec.class;
  const base = [c.id, rec.owner, rec.node_version, c.class_version, c.lkg_version, c.staged_version, c.lifecycle, c.origin, c.paradigm, c.page?.nav, c.title, c.description, +c.tainted, cnt, +sel, +off];
  if (navSig) base.push(navSig);
  return base.join('|');
};

export const trimRecordLru = <T>(map: Readonly<Record<string, T>>, max: number): Record<string, T> => {
  const e = Object.entries(map);
  return e.length <= max ? { ...map } : Object.fromEntries(e.slice(-max));
};

export const VIEW_PROMPT_PLACEHOLDER =
  'Describe the view you want:\n'
  + '• Layout (grid, table, split)\n'
  + '• Data model (sources, fields)\n'
  + '• Behaviors (sort, actions)\n'
  + '• Inputs (filters, params)';

const CTRL_RE = /[\u0000-\u0008\u000B\u000C\u000E-\u001F\u007F-\u009F]/g;
const CHANNEL_RE = /^(?:imp::)?[a-z0-9_-]+$/;

export function deriveViewSlug(raw: string): string {
  const s = raw.toLowerCase().replace(/[^a-z0-9_-]+/g, '-').replace(/^[^a-z]+/, '').slice(0, 48).replace(/[-_]+$/, '');
  return isValidSlug(s) ? s : '';
}

export function normalizeReplyChannel(raw: string | null | undefined): string {
  const s = (raw ?? '').trim().toLowerCase().replace(/^(?:channel:|[>#])/, '').trim();
  return s && s !== 'main' && s.length <= 64 && CHANNEL_RE.test(s) ? s : '';
}

export interface BuiltViewClassRequest {
  readonly prompt: string;
  readonly workbenchId: string;
  readonly titleHint?: string;
  readonly slugHint?: string;
  readonly body: string;
}

export function buildViewClassRequest(input: {
  readonly prompt: string;
  readonly name?: string;
  readonly slug?: string;
  readonly workbenchId?: string;
}): BuiltViewClassRequest | null {
  const prompt = input.prompt.replace(CTRL_RE, '').trim();
  if (!prompt) return null;
  const oneLine = (v: string | undefined): string => (v ?? '').replace(CTRL_RE, '').replace(/\s+/g, ' ').trim();
  const workbenchId = oneLine(input.workbenchId) || DEFAULT_WORKBENCH_ID;
  const titleHint = oneLine(input.name);
  const rawSlug = oneLine(input.slug);
  const slugHint = (rawSlug && isValidSlug(rawSlug) ? rawSlug : '') || deriveViewSlug(rawSlug || titleHint);
  const body = [
    'Create a new view using the `views` skill, `ui_construct`, and `view_class_save`.',
    `Workbench: ${workbenchId}`,
    ...(titleHint ? [`Title: ${titleHint}`] : []),
    ...(slugHint ? [`Slug: ${slugHint}`] : []),
    ...(!titleHint || !slugHint ? ['Derive a concise title and slug when omitted.'] : []),
    '',
    prompt,
  ].join('\n');
  return {
    prompt,
    workbenchId,
    ...(titleHint ? { titleHint } : {}),
    ...(slugHint ? { slugHint } : {}),
    body,
  };
}

export const isViewPromptSubmitKey = (
  e: Pick<KeyboardEvent, 'key' | 'metaKey' | 'ctrlKey' | 'altKey' | 'shiftKey' | 'defaultPrevented' | 'isComposing' | 'keyCode'>,
  composing = false,
): boolean =>
  e.key === 'Enter' && (e.metaKey || e.ctrlKey) && !e.altKey && !e.shiftKey
  && !e.defaultPrevented && !composing && !e.isComposing && e.keyCode !== 229;

export function starterSpecForParadigm(paradigm: ViewParadigm, slug: string, title: string): JsonObject {
  const id = isValidSlug(slug) ? slug : 'my-view', label = title.trim() || 'My View';
  if (paradigm === 'imp.markdown@1') return { v: 1, title: label, content: `## ${label}\n\nNotes.`, empty_label: 'No notes yet.' };
  if (paradigm === 'imp.frame@1') return { title: label, protocol: 'imp', module_ts: `document.body.append(Object.assign(document.createElement('p'),{textContent:${JSON.stringify(label)}}));\n` };
  if (paradigm === 'imp.doc@1') {
    return {
      schemaVersion: 1, id, title: label, capabilities: { capabilities: ['ui.read'] },
      root: { id: 'root', tag: 'imp-stack', props: { direction: 'column', gap: '2' }, children: [{ id: 'note', tag: 'imp-callout', props: { tone: 'info', title: label } }] },
    };
  }
  return {
    v: 1, id, title: label, layout: 'stack', sources: { items: { read: { Nodes: { tags: ['task'], limit: 100 } } } },
    params: {}, actions: {}, capabilities: ['store.read:nodes'],
    atoms: [{ id: 'total', kind: 'metric_chip', source: 'items', label: 'Tasks', agg: 'count', unit: 'tasks', explain: 'Task nodes (up to 100).', empty_label: '0 tasks' }],
  };
}

/** Projects a `ViewsSnapshot` into a flat, non-recursive 5-row auxiliary summary. */
export function buildViewsAuxSnapshot(s: {
  readonly classes: readonly ViewClassRecord[];
  readonly instances: readonly ViewInstanceRecord[];
  readonly loading: boolean;
  readonly hydrated: boolean;
  readonly offline: boolean;
  readonly stale?: boolean;
  readonly error: string | null;
}): ViewsAuxViewSnapshot {
  const b = { title: 'Views', actionLabel: 'Open Views' }, ob = { badge: 'Offline', badgeTone: 'neutral' as const };
  if (!s.hydrated) {
    return s.offline ? { ...b, state: 'offline', emptyText: 'Views unavailable offline.' }
      : s.error && !s.loading ? { ...b, state: 'error', emptyText: 'Could not load views.' }
      : { ...b, state: 'loading', emptyText: 'Loading views…' };
  }
  const ac = s.classes.filter((r) => r.class.lifecycle === 'active'), li = s.instances.filter(isLiveInstance);
  if (!ac.length && !li.length) return { ...b, state: 'empty', ...(s.offline ? ob : {}), emptyText: 'No active views yet.' };
  const pin = li.filter((r) => r.instance.placement.pinned).length;
  const usr = ac.filter((r) => r.class.origin === 'user').length;
  const stg = ac.filter((r) => typeof r.class.staged_version === 'number').length;
  const ws = new Set(li.map((r) => r.instance.placement.workbench_id).filter(Boolean)).size;
  const row = (key: string, label: string, n: number, params: Record<string, string>, tone?: 'accent' | 'warn') => ({
    key, label, params, ...(n > 0 && tone ? { badge: String(n), tone } : { value: String(n) }),
  });
  return {
    ...b,
    state: 'ready',
    ...(stg ? { badge: `${stg} staged`, badgeTone: 'warn' as const } : s.offline ? ob : s.stale ? { badge: 'Cached', badgeTone: 'neutral' as const } : {}),
    rows: [
      row('pinned', 'Pinned', pin, { tab: 'dashboard' }, 'accent'),
      row('active', 'Active instances', li.length, { tab: 'dashboard' }),
      row('catalog', 'Catalog views', ac.length, { tab: 'catalog', status: 'active' }),
      row('user', 'User views', usr, { tab: 'catalog', origin: 'user' }),
      row('staged', 'Staged updates', stg, { tab: 'catalog' }, 'warn'),
    ],
    ...(ws ? { meta: `${ws} workbench${ws === 1 ? '' : 'es'}` } : {}),
  };
}

export const ACTION_VIEWS_OP = 'views.op';
export const viewsTempId = (prefix: 'vi_pending_' | 'vann_' | 'vsf_' | 'vrec_', opId: string): string =>
  `${prefix}${opId.replace(/[^A-Za-z0-9_-]/g, '').slice(0, 56 - prefix.length)}`;

export interface ViewsOpPayload {
  readonly op: ViewsOpKind;
  readonly targetId: string;
  readonly classId?: string;
  readonly body: JsonObject;
  readonly snapshot?: JsonObject;
  readonly chainFromOp?: string;
}

const VIEWS_OPS = new Set<string>([
  'inst.create', 'inst.move', 'inst.update', 'inst.select', 'inst.delete',
  'ann.save', 'ann.delete', 'sf.save', 'sf.delete', 'rec.save', 'rec.delete',
]);

export function parseViewsOp(entry: OutboxEntry): ViewsOpPayload | null {
  if (entry.action?.kind !== ACTION_VIEWS_OP || !isPlainObject(entry.action.payload)) return null;
  const p = entry.action.payload;
  const op = p['op'], targetId = p['targetId'], body = p['body'];
  if (typeof op !== 'string' || !VIEWS_OPS.has(op) || typeof targetId !== 'string' || !targetId || !isPlainObject(body)) return null;
  return {
    op: op as ViewsOpKind,
    targetId,
    ...(typeof p['classId'] === 'string' && p['classId'] ? { classId: p['classId'] } : {}),
    body,
    ...(isPlainObject(p['snapshot']) ? { snapshot: p['snapshot'] } : {}),
    ...(typeof p['chainFromOp'] === 'string' && p['chainFromOp'] ? { chainFromOp: p['chainFromOp'] } : {}),
  };
}

export function mergeMoveBodies(prev: JsonObject, next: JsonObject): JsonObject {
  const out: Record<string, JsonValue> = { ...prev, ...next };
  if (typeof prev['expected_version'] === 'number' && typeof next['expected_version'] !== 'number') {
    out['expected_version'] = prev['expected_version'];
  }
  const pTd = isPlainObject(prev['tier_deltas']) ? prev['tier_deltas'] : null;
  const nTd = isPlainObject(next['tier_deltas']) ? next['tier_deltas'] : null;
  if (pTd || nTd) {
    const merged: Record<string, JsonValue> = { ...pTd };
    if (nTd) {
      for (const [k, v] of Object.entries(nTd)) {
        if (isProtoKey(k)) continue;
        merged[k] = isPlainObject(merged[k]) && isPlainObject(v) ? { ...(merged[k] as JsonObject), ...v } : v;
      }
    }
    const ct = typeof next['clear_tier'] === 'string' ? next['clear_tier'] : '';
    if (ct && !isProtoKey(ct)) delete merged[ct];
    if (Object.keys(merged).length) out['tier_deltas'] = merged;
    else delete out['tier_deltas'];
  }
  if (nTd && typeof out['clear_tier'] === 'string' && Object.hasOwn(nTd, out['clear_tier'])) delete out['clear_tier'];
  return out;
}

const blockedOpIds = (outbox: readonly OutboxEntry[]): Set<string> => {
  const bad = new Set<string>();
  for (const e of outbox) if (e.status === 'conflict' || e.status === 'failed') bad.add(e.clientOpId);
  if (bad.size) for (let ch = 1; ch;) {
    ch = 0;
    for (const e of outbox) if (!bad.has(e.clientOpId) && e.dependsOn.some((d) => bad.has(d))) { bad.add(e.clientOpId); ch = 1; }
  }
  return bad;
};

export function projectInstancesWithOutbox(
  base: readonly ViewInstanceRecord[],
  outbox: readonly OutboxEntry[],
  storeId: string,
  resolveId: (id: string) => string,
): ViewInstanceRecord[] {
  const bad = blockedOpIds(outbox);
  const out = [...base];
  for (const e of outbox) {
    if (e.storeId !== storeId || e.status === 'acked' || bad.has(e.clientOpId)) continue;
    const p = parseViewsOp(e);
    if (!p || !p.op.startsWith('inst.')) continue;
    const id = resolveId(p.targetId), b = p.body;
    const idx = out.findIndex((r) => r.instance.id === id || r.instance.id === p.targetId);
    if (p.op === 'inst.create') {
      if (idx < 0 && p.snapshot) out.push(p.snapshot as unknown as ViewInstanceRecord);
      continue;
    }
    if (p.op === 'inst.delete') {
      const restore = b['restore'] === true, force = b['force_close'] === true;
      const lc = restore ? 'active' : force ? 'closed' : 'soft_closed';
      if (idx >= 0) out[idx] = { ...out[idx]!, instance: { ...out[idx]!.instance, lifecycle: lc } };
      else if (restore && p.snapshot) {
        const s = p.snapshot as unknown as ViewInstanceRecord;
        out.push({ ...s, instance: { ...s.instance, lifecycle: 'active' } });
      }
      continue;
    }
    if (idx < 0) continue;
    const cur = out[idx]!, ci = cur.instance;
    if (p.op === 'inst.move') {
      const td: Record<string, unknown> = { ...ci.placement.tier_deltas };
      if (isPlainObject(b['tier_deltas'])) {
        for (const [k, v] of Object.entries(b['tier_deltas'])) {
          if (!isProtoKey(k)) td[k] = isPlainObject(td[k]) && isPlainObject(v) ? { ...(td[k] as JsonObject), ...v } : v;
        }
      }
      if (typeof b['clear_tier'] === 'string' && !isProtoKey(b['clear_tier'])) delete td[b['clear_tier']];
      const nextPl: Record<string, unknown> = {
        ...ci.placement,
        ...(typeof b['workbench_id'] === 'string' && { workbench_id: b['workbench_id'] }),
        ...(typeof b['container_id'] === 'string' && { container_id: b['container_id'] }),
        ...(typeof b['page_slug'] === 'string' && { page_slug: b['page_slug'] }),
        ...(typeof b['page_nav'] === 'string' && { page_nav: b['page_nav'] }),
        ...(typeof b['order'] === 'number' && { order: b['order'] }),
        ...(isPlainObject(b['grid']) && { grid: b['grid'] }),
        ...(typeof b['size_slot'] === 'string' && { size_slot: b['size_slot'] }),
        ...(typeof b['pinned'] === 'boolean' && { pinned: b['pinned'] }),
      };
      if (b['clear_container_id'] === true) delete nextPl['container_id'];
      if (b['clear_grid'] === true) delete nextPl['grid'];
      if (Object.keys(td).length) nextPl['tier_deltas'] = td; else delete nextPl['tier_deltas'];
      out[idx] = {
        ...cur,
        instance: {
          ...ci,
          ...(typeof b['surface'] === 'string' && { surface: b['surface'] as ViewSurface }),
          placement: nextPl as unknown as ViewPlacement,
        },
      };
    } else if (p.op === 'inst.update') {
      const nextInst: Record<string, unknown> = {
        ...ci,
        ...(typeof b['title_override'] === 'string' && { title_override: b['title_override'] }),
        ...(typeof b['upgrade_policy'] === 'string' && { upgrade_policy: b['upgrade_policy'] }),
        ...(typeof b['pinned_class_version'] === 'number' && { pinned_class_version: b['pinned_class_version'] }),
        ...(isPlainObject(b['param_values']) && { param_values: b['param_values'] }),
        ...(isPlainObject(b['filter_state']) && { filter_state: b['filter_state'] }),
        ...(Array.isArray(b['link_bindings']) && { link_bindings: b['link_bindings'] }),
      };
      if (b['clear_title_override'] === true) delete nextInst['title_override'];
      if (b['upgrade_policy'] === 'follow_latest') { delete nextInst['pinned_class_version']; delete nextInst['migration_notice']; }
      const nextRec: Record<string, unknown> = { ...cur, instance: nextInst };
      if (typeof b['follows_selection_of'] === 'string') nextRec['follows_selection_of'] = b['follows_selection_of'];
      else if (b['clear_follows_selection'] === true) delete nextRec['follows_selection_of'];
      out[idx] = nextRec as unknown as ViewInstanceRecord;
    } else if (p.op === 'inst.select') {
      const sel: Record<string, readonly FrameSelectionRef[]> = { ...ci.selection };
      const pk = typeof p.snapshot?.['principal'] === 'string' ? p.snapshot['principal'] : 'human:owner';
      if (b['clear'] === true) delete sel[pk];
      else if (Array.isArray(b['selection'])) sel[pk] = b['selection'] as unknown as readonly FrameSelectionRef[];
      out[idx] = { ...cur, instance: { ...ci, selection: sel } };
    }
  }
  return out;
}

export function projectOverlaysWithOutbox<T>(
  kind: 'ann' | 'sf' | 'rec',
  classId: string,
  base: readonly T[],
  outbox: readonly OutboxEntry[],
  storeId: string,
  idOf: (item: T) => string,
): T[] {
  const bad = blockedOpIds(outbox), out = [...base], saveOp = `${kind}.save`, delOp = `${kind}.delete`;
  for (const e of outbox) {
    if (e.storeId !== storeId || e.status === 'acked' || bad.has(e.clientOpId)) continue;
    const p = parseViewsOp(e);
    if (!p || p.classId !== classId || (p.op !== saveOp && p.op !== delOp)) continue;
    const idx = out.findIndex((x) => idOf(x) === p.targetId);
    if (p.op === delOp) { if (idx >= 0) out.splice(idx, 1); }
    else if (p.snapshot) {
      const item = p.snapshot as unknown as T;
      if (idx >= 0) out[idx] = item; else out.push(item);
    }
  }
  return out;
}

const BADGE_PRIO: Readonly<Record<string, number>> = { queued: 1, inflight: 2, failed: 3, unknown: 4, conflict: 5 };

export function resolveViewsCommitBadge(
  outbox: readonly OutboxEntry[],
  storeId: string,
  pred: (p: ViewsOpPayload) => boolean,
  offline: boolean,
): CommitBadge | null {
  let best: OutboxEntry | null = null, bestR = 0;
  for (const e of outbox) {
    if (e.storeId !== storeId || e.status === 'acked') continue;
    const p = parseViewsOp(e);
    if (!p || !pred(p)) continue;
    const r = BADGE_PRIO[e.status] ?? 0;
    if (r >= bestR) { bestR = r; best = e; }
  }
  if (!best) return null;
  const parked = best.status === 'queued' ? collectParkedOpIds(outbox).has(best.clientOpId) : false;
  return resolveCommitBadge(best.status, { offline, attempts: best.attempts, needsProbe: best.needsProbe || parked });
}

export const VIEW_NODE_TAGS = new Set('view_class,view_instance,view_revision,view_record,view_annotation,view_saved_filter,view_rollup,view_deletion_journal'.split(','));
export const VIEW_EDGE_KINDS = new Set('instance_of,revision_of,owned_by_class,placed_in,follows_selection,owns_trigger,annotates'.split(','));
export const VIEW_ID_PFX = 'vc_,vi_,vrev_,vrec_,vann_,vsf_,vrol_,vdel_'.split(',');
export const NOISE_ID_PFX = 'agent:,blob:,lock-,state:'.split(',');
export const VIEW_TAG_PFX = 'class,slug,collection,surface,workbench,instance,target'.split(',').map((k) => `view:${k}:`);
const PLUGIN_CLASS_ID_RE = /^[a-z][a-z0-9_-]{0,62}\.[a-z][a-z0-9_-]{0,47}$/;
const hasViewTag = (tags: readonly string[]): boolean => tags.some((t) => VIEW_NODE_TAGS.has(t) || VIEW_TAG_PFX.some((p) => t.startsWith(p)));
const isNoiseId = (id: string): boolean => NOISE_ID_PFX.some((p) => id.startsWith(p));
const isViewId = (id: string, known?: ReadonlySet<string>): boolean =>
  Boolean(known?.has(id)) || VIEW_ID_PFX.some((p) => id.startsWith(p)) || PLUGIN_CLASS_ID_RE.test(id);

export function isViewsRelevantDelta(
  ev: import('./views_types.js').ViewsStoreDeltaEvent | import('@imp/core/widgets').ScopedDeltaEvent,
  knownIds?: ReadonlySet<string>,
): boolean {
  if (ev.kind === 'resync') return true;
  return ev.ops.some((op) => {
    switch (op.kind) {
      case 'put_node': return Boolean(knownIds?.has(op.node.id)) || (!isNoiseId(op.node.id) && hasViewTag(op.node.tags));
      case 'set_tags': return Boolean(knownIds?.has(op.id)) || (!isNoiseId(op.id) && (hasViewTag(op.tags) || Boolean(op.delta && hasViewTag(op.delta)) || isViewId(op.id, knownIds)));
      case 'patch_node': return isViewId(op.id, knownIds);
      case 'delete_node': return isViewId(op.id, knownIds) || Boolean(op.tags && hasViewTag(op.tags));
      case 'put_edge': return VIEW_EDGE_KINDS.has(op.edge.kind);
      case 'delete_edge': return Boolean(op.edgeKind && VIEW_EDGE_KINDS.has(op.edgeKind));
      case 'table_put': return op.row.table === 'plugins';
      case 'table_patch': case 'table_delete': return op.table === 'plugins';
      case 'emit_event': return op.eventKind.startsWith('view.') || op.eventKind === 'block_catalog.updated'
        || (/^table\.(put|patch|deleted)$/.test(op.eventKind) && op.payload?.['table'] === 'plugins');
      default: return false;
    }
  });
}
