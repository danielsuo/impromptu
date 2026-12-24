// plugins/views/ui/views_model.ts — Pure Views domain logic (zero DOM, zero I/O, zero `any`).
// Handles PerTierLayoutDeltas isolation, MAX_VIEW_SOURCES = 1 (OD-6(A)), capability clamping,
// parameter/filter binding, detached snapshot classification, and filtering/sorting.

import { type Capability, type CapabilityManifest, clampTaintedManifest, isReadOnlyCapability } from '@imp/core/doors';
import { freezeManifest, isPlainObject, isProtoKey, isValidCapability } from '@imp/core/mount';
import type {
  DetachedSnapshot,
  GridPlacement,
  JsonObject,
  JsonValue,
  MirrorSyncState,
  SharedSourceRef,
  SizeSlot,
  UiDocument,
  ViewCapabilityManifest,
  ViewClassBody,
  ViewClassLifecycle,
  ViewClassRecord,
  ViewInstanceMoveReq,
  ViewInstanceRecord,
  ViewLayoutDelta,
  ViewOrigin,
  ViewParadigm,
  ViewParamDef,
  ViewPerTierLayoutDeltas,
  ViewPlacement,
  ViewSurface,
  ViewportTier,
} from './views_types.js';

export const MAX_VIEW_SOURCES = 1;
export const MAX_GRID_SPAN = 24;
export const MAX_DASHBOARD_COLS = 4;
export const MAX_DASHBOARD_ROWS = 4;
export const DEFAULT_WORKSPACE_ID = 'default';
export const MAX_PAGE_ID_LEN = 32;
const RESERVED_PAGE_SLUGS = new Set([
  'settings',
  'default',
  'omnibox',
  'feedback',
  'back',
  'thread',
  'empty',
  '__proto__',
  'prototype',
  'constructor',
]);

export function isValidPageSlug(raw: string): boolean {
  if (!raw.startsWith('v_') || raw.length < 3 || raw.length > MAX_PAGE_ID_LEN) return false;
  const suffix = raw.slice(2);
  return (
    /^[a-z0-9][a-z0-9_-]*$/.test(suffix) &&
    !RESERVED_PAGE_SLUGS.has(raw) &&
    !RESERVED_PAGE_SLUGS.has(suffix)
  );
}

export function defaultPageSlugForClass(classSlug: string): string {
  const maxKey = MAX_PAGE_ID_LEN - 2;
  const key = classSlug.toLowerCase().replace(/[^a-z0-9_-]/g, '_').replace(/^[^a-z0-9]+/, '').slice(0, maxKey);
  const cand = `v_${key || 'view'}`;
  return isValidPageSlug(cand) ? cand : `v_${`view_${key}`.slice(0, maxKey)}`;
}
export const DEFAULT_SOFT_CLOSE_TTL_MS = 30_000;
export const MAX_CACHED_RENDERED = 24;
export const MAX_CACHED_DETAILS = 16;

export const ERR_OFFLINE_ONE_WAY = 'E_OFFLINE_ONE_WAY';
export const ERR_TAINT_BLOCKED = 'E_TAINT_BLOCKED';
export const ERR_VIEW_CLASS_BUILTIN = 'E_VIEW_CLASS_BUILTIN';
export const ERR_VIEW_CLASS_IN_USE = 'E_VIEW_CLASS_IN_USE';
export const ERR_PLAN_STALE = 'E_PLAN_STALE';
export const ERR_CONFIRM_REQUIRED = 'E_CONFIRM_REQUIRED';
export const ERR_MAX_VIEW_SOURCES = 'E_MAX_VIEW_SOURCES';

const SLUG_RE = /^[a-z][a-z0-9_-]{0,47}$/;
const ERR_CODE_RE = /\b(E_[A-Z0-9_]{2,40})\b/;
const FORBIDDEN_SANDBOX_CAPS = new Set(['agent.spawn', 'shell']);

export const TIER_COLUMNS: Readonly<Record<ViewportTier, number>> = Object.freeze({
  wide: 4,
  medium: 3,
  compact: 2,
  mobile: 1,
});

export const VIEW_SURFACES: readonly ViewSurface[] = Object.freeze([
  'grid',
  'pane',
  'split',
  'inline',
  'page',
  'glance',
]);

export const VIEW_PARADIGMS: readonly ViewParadigm[] = Object.freeze([
  'imp.view@1',
  'imp.doc@1',
  'imp.markdown@1',
  'imp.frame@1',
]);

export function isValidSlug(raw: string): boolean {
  const s = raw.trim();
  return SLUG_RE.test(s) && !isProtoKey(s);
}

export function viewsSnapKey(storeId: string): string {
  const clean = storeId.trim() || 'default';
  return clean === 'default' ? 'snap:views_catalog' : `snap:views_catalog:${clean}`;
}

export function renderCacheKey(opts: {
  readonly classId?: string;
  readonly instanceId?: string;
  readonly version: number;
  readonly sha256?: string;
  readonly mode: string;
}): string {
  if (opts.instanceId) return `i:${opts.instanceId}:${opts.version}:${opts.mode}`;
  return `c:${opts.classId ?? ''}:${opts.version}:${(opts.sha256 ?? '').slice(0, 16)}:${opts.mode}`;
}

export function isClassTainted(cls: Pick<ViewClassBody, 'tainted' | 'ring'>): boolean {
  return cls.tainted === true || cls.ring === 'ring3b';
}

export function isClassDeletable(cls: Pick<ViewClassBody, 'origin' | 'ring' | 'lifecycle'>): boolean {
  if (cls.origin === 'builtin' || cls.origin === 'plugin') return false;
  if (cls.ring === 'ring1a' || cls.ring === 'ring1b') return false;
  return cls.lifecycle === 'active' || cls.lifecycle === 'deprecated';
}

/** Counts declared `sources` on an `imp.view@1` ViewSpec (0 when absent). */
export function countViewSources(spec: unknown): number {
  if (!isPlainObject(spec)) return 0;
  const sources = spec['sources'];
  if (!isPlainObject(sources)) return 0;
  return Object.keys(sources).length;
}

/** Enforces `MAX_VIEW_SOURCES = 1` on `imp.view@1` widgets (`specs/views.md` `OD-6(A)`). */
export function checkViewSourcesLimit(
  paradigm: ViewParadigm,
  spec: unknown,
): { readonly ok: true; readonly count: number } | { readonly ok: false; readonly count: number; readonly message: string } {
  const count = paradigm === 'imp.view@1' ? countViewSources(spec) : 0;
  if (paradigm === 'imp.view@1' && count > MAX_VIEW_SOURCES) {
    return {
      ok: false,
      count,
      message: `${ERR_MAX_VIEW_SOURCES}: imp.view@1 declares ${count} sources (max ${MAX_VIEW_SOURCES}); compose multiple instances in a dashboard or use imp.doc@1.`,
    };
  }
  return { ok: true, count };
}

/** Builds a frozen, trust- and taint-clamped `CapabilityManifest` for `mountDocument` / `<imp-frame>`. */
export function resolveEffectiveManifest(
  raw: ViewCapabilityManifest | undefined,
  opts: { readonly tainted: boolean; readonly firstParty?: boolean; readonly readOnly?: boolean },
): CapabilityManifest {
  const effTainted = opts.tainted === true || raw?.tainted === true;
  const readOnly = effTainted || opts.readOnly === true;
  const allowPrivileged = opts.firstParty === true && !readOnly;
  const caps: Capability[] = [];
  for (const c of raw?.capabilities ?? []) {
    if (!isValidCapability(c)) continue;
    if (!allowPrivileged && FORBIDDEN_SANDBOX_CAPS.has(c)) continue;
    if (readOnly && !isReadOnlyCapability(c)) continue;
    if (!caps.includes(c)) caps.push(c);
  }
  if (!caps.includes('ui.read')) caps.unshift('ui.read');

  // `doors.ts::canRead` requires matching entries in `reads` alongside `state.read[:scope]`.
  // When a saved ViewClass omits `reads`, derive scopes from its granted read capabilities
  // (an explicit empty `reads: []` stays empty so it cannot widen access).
  let reads: string[] | undefined;
  if (raw?.reads !== undefined) {
    reads = raw.reads.filter((s) => typeof s === 'string' && s.length > 0 && !isProtoKey(s));
  } else if (caps.includes('state.read')) {
    reads = ['*'];
  } else {
    const derived = caps
      .filter((c) => c.startsWith('state.read:'))
      .map((c) => c.slice('state.read:'.length))
      .filter((s) => s.length > 0 && !isProtoKey(s));
    if (derived.length) reads = derived;
  }

  let writes: string[] | undefined;
  if (!readOnly) {
    if (raw?.writes !== undefined) {
      writes = raw.writes.filter((s) => typeof s === 'string' && s.length > 0 && !isProtoKey(s));
    } else {
      const derived = caps
        .filter((c) => c.startsWith('state.write:'))
        .map((c) => c.slice('state.write:'.length))
        .filter((s) => s.length > 0 && !isProtoKey(s));
      if (derived.length) writes = derived;
    }
  }

  const base: CapabilityManifest = {
    capabilities: caps,
    ...(reads !== undefined ? { reads } : {}),
    ...(writes !== undefined && writes.length > 0 ? { writes } : {}),
    ...(effTainted ? { tainted: true } : {}),
  };
  return freezeManifest(effTainted ? clampTaintedManifest(base) : base);
}

export function clampSpan(value: number, max = MAX_GRID_SPAN): number {
  if (!Number.isFinite(value)) return 1;
  return Math.min(Math.max(1, Math.trunc(max)), Math.max(1, Math.trunc(value)));
}

export function defaultGridForSlot(slot: SizeSlot): GridPlacement {
  if (slot === 'sm') return { col_span: 1, row_span: 1 };
  if (slot === 'lg') return { col_span: 4, row_span: 1 };
  return { col_span: 2, row_span: 1 };
}

export interface EffectiveTierPlacement {
  readonly tier: ViewportTier;
  readonly order: number;
  readonly grid: GridPlacement;
  readonly hasTierOverride: boolean;
}

/** Resolves effective `order` and `grid` for `tier` without mutating base or sibling tiers. */
export function resolveTierPlacement(placement: ViewPlacement, tier: ViewportTier): EffectiveTierPlacement {
  const delta = placement.tier_deltas?.[tier];
  const baseGrid = placement.grid ?? defaultGridForSlot(placement.size_slot);
  const g = delta?.grid ?? baseGrid;
  return {
    tier,
    order: typeof delta?.order === 'number' && Number.isFinite(delta.order) && delta.order >= 0
      ? Math.trunc(delta.order)
      : placement.order,
    grid: {
      ...(g.col !== undefined ? { col: g.col } : {}),
      ...(g.row !== undefined ? { row: g.row } : {}),
      col_span: clampSpan(g.col_span),
      row_span: clampSpan(g.row_span),
    },
    hasTierOverride: delta !== undefined && (delta.order !== undefined || delta.grid !== undefined || delta.split_ratio !== undefined),
  };
}

/** Returns a single-tier `PerTierLayoutDeltas` patch preserving existing fields in that tier only. */
export function buildTierMoveDelta(
  placement: ViewPlacement,
  tier: ViewportTier,
  patch: { readonly order?: number; readonly grid?: GridPlacement },
): ViewPerTierLayoutDeltas {
  const prev: ViewLayoutDelta = placement.tier_deltas?.[tier] ?? {};
  const next: ViewLayoutDelta = {
    ...prev,
    ...(patch.order !== undefined ? { order: Math.max(0, Math.trunc(patch.order)) } : {}),
    ...(patch.grid !== undefined
      ? {
          grid: {
            ...(patch.grid.col !== undefined ? { col: patch.grid.col } : {}),
            ...(patch.grid.row !== undefined ? { row: patch.grid.row } : {}),
            col_span: clampSpan(patch.grid.col_span),
            row_span: clampSpan(patch.grid.row_span),
          },
        }
      : {}),
  };
  return { [tier]: next };
}

export function sortInstancesForTier(
  instances: readonly ViewInstanceRecord[],
  tier: ViewportTier,
): ViewInstanceRecord[] {
  return [...instances].sort((a, b) => {
    const oa = resolveTierPlacement(a.instance.placement, tier).order;
    const ob = resolveTierPlacement(b.instance.placement, tier).order;
    if (oa !== ob) return oa - ob;
    return a.instance.id.localeCompare(b.instance.id);
  });
}

/** Builds isolated per-tier CAS reorder requests moving `instanceId` to `targetIndex` (or by `delta`). */
export function buildReorderMoves(
  instances: readonly ViewInstanceRecord[],
  tier: ViewportTier,
  instanceId: string,
  targetIndex: number,
): ViewInstanceMoveReq[] {
  const ordered = sortInstancesForTier(instances, tier);
  const from = ordered.findIndex((r) => r.instance.id === instanceId);
  if (from < 0 || ordered.length < 2) return [];
  const to = Math.min(ordered.length - 1, Math.max(0, Math.trunc(targetIndex)));
  if (from === to) return [];
  const next = [...ordered];
  const [moved] = next.splice(from, 1);
  if (!moved) return [];
  next.splice(to, 0, moved);
  const moves: ViewInstanceMoveReq[] = [];
  for (let i = 0; i < next.length; i++) {
    const rec = next[i]!;
    const curOrder = resolveTierPlacement(rec.instance.placement, tier).order;
    if (curOrder !== i) {
      moves.push({
        instance_id: rec.instance.id,
        expected_version: rec.node_version,
        tier_deltas: buildTierMoveDelta(rec.instance.placement, tier, { order: i }),
      });
    }
  }
  return moves;
}

/** Builds an isolated per-tier CAS resize request (never writes base `placement.grid` or other tiers). */
export function buildResizeMove(
  rec: ViewInstanceRecord,
  tier: ViewportTier,
  colSpan: number,
  rowSpan: number,
): ViewInstanceMoveReq | null {
  const eff = resolveTierPlacement(rec.instance.placement, tier);
  const c = clampSpan(colSpan, MAX_DASHBOARD_COLS);
  const r = clampSpan(rowSpan, MAX_DASHBOARD_ROWS);
  if (eff.grid.col_span === c && eff.grid.row_span === r) return null;
  return {
    instance_id: rec.instance.id,
    expected_version: rec.node_version,
    tier_deltas: buildTierMoveDelta(rec.instance.placement, tier, {
      grid: { ...eff.grid, col_span: c, row_span: r },
    }),
  };
}

export function isLiveInstance(rec: ViewInstanceRecord): boolean {
  return rec.instance.lifecycle === 'active' || rec.instance.lifecycle === 'constructing';
}

export function filterDashboardInstances(
  instances: readonly ViewInstanceRecord[],
  opts: { readonly workspaceId: string; readonly surface: 'grid' | 'all' | ViewSurface; readonly containerId?: string },
): ViewInstanceRecord[] {
  return instances.filter((r) => {
    if (!isLiveInstance(r)) return false;
    if (opts.workspaceId && r.instance.placement.workspace_id !== opts.workspaceId) return false;
    if (opts.surface !== 'all' && r.instance.surface !== opts.surface) return false;
    if (opts.containerId && r.instance.placement.container_id !== opts.containerId) return false;
    return true;
  });
}

export function filterClasses(
  classes: readonly ViewClassRecord[],
  opts: {
    readonly q: string;
    readonly origin: 'all' | ViewOrigin;
    readonly status: 'all' | ViewClassLifecycle;
  },
): ViewClassRecord[] {
  const needle = opts.q.trim().toLowerCase();
  return classes
    .filter((r) => {
      const c = r.class;
      if (c.lifecycle === 'deleted' && opts.status !== 'deleted') return false;
      if (opts.status !== 'all' && c.lifecycle !== opts.status) return false;
      if (opts.origin !== 'all' && c.origin !== opts.origin) return false;
      if (!needle) return true;
      return (
        c.title.toLowerCase().includes(needle) ||
        c.slug.toLowerCase().includes(needle) ||
        c.description.toLowerCase().includes(needle) ||
        c.paradigm.toLowerCase().includes(needle) ||
        c.id.toLowerCase().includes(needle)
      );
    })
    .sort((a, b) => a.class.title.localeCompare(b.class.title) || a.class.slug.localeCompare(b.class.slug));
}

export type ResolvedViewSelection =
  | { readonly kind: 'none' }
  | { readonly kind: 'instance'; readonly instance: ViewInstanceRecord; readonly cls: ViewClassRecord | undefined }
  | { readonly kind: 'class'; readonly cls: ViewClassRecord }
  | { readonly kind: 'missing'; readonly id: string };

export function resolveSelection(
  viewId: string,
  classes: readonly ViewClassRecord[],
  instances: readonly ViewInstanceRecord[],
): ResolvedViewSelection {
  const id = viewId.trim();
  if (!id) return { kind: 'none' };
  const inst = instances.find((r) => r.instance.id === id);
  if (inst) {
    const cls = classes.find((c) => c.class.id === inst.instance.class_id);
    return { kind: 'instance', instance: inst, cls };
  }
  const cls = classes.find((c) => c.class.id === id || c.class.slug === id);
  if (cls) return { kind: 'class', cls };
  return { kind: 'missing', id };
}

export function readPromotedPageSlug(params: JsonObject): string {
  const v = params['view'];
  return typeof v === 'string' && v.startsWith('v_') ? v.trim() : '';
}

export function resolveEffectiveSelection(
  pageSlug: string,
  viewId: string,
  classes: readonly ViewClassRecord[],
  instances: readonly ViewInstanceRecord[],
): ResolvedViewSelection {
  if (pageSlug) {
    const bySlug = instances.find(
      (r) =>
        r.instance.placement.page_slug === pageSlug &&
        r.instance.surface === 'page' &&
        isLiveInstance(r),
    );
    if (bySlug && (!viewId || bySlug.instance.id === viewId)) {
      return resolveSelection(bySlug.instance.id, classes, instances);
    }
    if (!viewId) {
      const anySlug = instances.find((r) => r.instance.placement.page_slug === pageSlug);
      if (anySlug) return resolveSelection(anySlug.instance.id, classes, instances);
      return { kind: 'missing', id: pageSlug };
    }
  }
  return resolveSelection(viewId, classes, instances);
}

export function isPromotedInstanceStale(
  inst: ViewInstanceRecord,
  cls: ViewClassRecord | undefined,
): boolean {
  const i = inst.instance;
  return (
    i.lifecycle === 'soft_closed' ||
    i.lifecycle === 'closed' ||
    i.surface !== 'page' ||
    Boolean(i.detached_snapshot) ||
    (cls !== undefined && cls.class.lifecycle !== 'active' && cls.class.lifecycle !== 'deprecated')
  );
}

export function formatPlacementSummary(
  inst: ViewInstanceRecord['instance'],
  tier: string,
  eff: { readonly grid: { readonly col_span: number; readonly row_span: number }; readonly order: number },
): string {
  const surf = inst.surface === 'page' && inst.placement.page_slug
    ? `page (?view=${inst.placement.page_slug}, nav=${inst.placement.page_nav ?? 'none'})`
    : inst.surface;
  return `Surface: ${surf} · ${tier}: ${eff.grid.col_span}×${eff.grid.row_span} · order ${eff.order}`;
}

export function effectiveInstanceVersion(inst: ViewInstanceRecord, cls: ViewClassRecord | undefined): number {
  if (inst.instance.upgrade_policy === 'pin_version' && inst.instance.pinned_class_version) {
    return inst.instance.pinned_class_version;
  }
  return cls?.class.lkg_version ?? cls?.class.class_version ?? 1;
}

export function formatParamValue(def: ViewParamDef, value: JsonValue | undefined): string {
  const v = value === undefined ? def.default : value;
  if (v === undefined || v === null) return '';
  if (def.type === 'string_list' && Array.isArray(v)) return v.map(String).join(', ');
  if (typeof v === 'string') return v;
  return String(v);
}

export function parseParamInput(
  name: string,
  def: ViewParamDef,
  raw: string | boolean,
): { readonly ok: true; readonly value?: JsonValue } | { readonly ok: false; readonly error: string } {
  if (def.type === 'boolean') {
    if (typeof raw === 'boolean') return { ok: true, value: raw };
    const s = raw.trim().toLowerCase();
    if (!s && !def.required) return { ok: true };
    if (s === 'true' || s === 'false') return { ok: true, value: s === 'true' };
    return { ok: false, error: `${name} must be true or false` };
  }
  const text = typeof raw === 'string' ? raw : String(raw);
  if (text.trim() === '') {
    if (def.required && def.default === undefined) return { ok: false, error: `${name} is required` };
    if (def.type === 'string' && def.required) return { ok: true, value: '' };
    return { ok: true };
  }
  if (def.type === 'number') {
    const n = Number(text.trim());
    if (!Number.isFinite(n)) return { ok: false, error: `${name} must be a finite number` };
    if (def.min !== undefined && n < def.min) return { ok: false, error: `${name} must be >= ${def.min}` };
    if (def.max !== undefined && n > def.max) return { ok: false, error: `${name} must be <= ${def.max}` };
    return { ok: true, value: n };
  }
  if (def.type === 'string_list') {
    const items = text.split(',').map((s) => s.trim()).filter(Boolean);
    return { ok: true, value: items };
  }
  if (def.enum && def.enum.length > 0 && !def.enum.some((e) => String(e) === text)) {
    return { ok: false, error: `${name} must be one of: ${def.enum.map(String).join(', ')}` };
  }
  return { ok: true, value: text };
}

export function parseJsonObject(
  label: string,
  raw: string,
  allowEmpty = false,
): { readonly ok: true; readonly value: JsonObject } | { readonly ok: false; readonly error: string } {
  const trimmed = raw.trim();
  if (!trimmed) {
    return allowEmpty ? { ok: true, value: {} } : { ok: false, error: `${label} is required` };
  }
  let parsed: unknown;
  try {
    parsed = JSON.parse(trimmed);
  } catch (e) {
    return { ok: false, error: `${label} is not valid JSON: ${e instanceof Error ? e.message : String(e)}` };
  }
  if (!isPlainObject(parsed)) return { ok: false, error: `${label} must be a JSON object` };
  for (const k of Object.keys(parsed)) {
    if (isProtoKey(k)) return { ok: false, error: `${label} contains forbidden key '${k}'` };
  }
  return { ok: true, value: parsed as JsonObject };
}

/** Strips `read_only_snapshot` / `frozen_paradigm` and applies instance `param_values` & `filter_state` defaults. */
export function applyInstanceParamsToDoc(
  doc: UiDocument,
  paramValues?: JsonObject,
  filterState?: JsonObject,
): UiDocument {
  const clean: Record<string, unknown> = {};
  for (const [k, v] of Object.entries(doc as unknown as Record<string, unknown>)) {
    if (k === 'read_only_snapshot' || k === 'frozen_paradigm' || isProtoKey(k)) continue;
    clean[k] = v;
  }
  const merged: Record<string, JsonValue> = { ...(paramValues ?? {}), ...(filterState ?? {}) };
  if (doc.params) {
    const nextParams: Record<string, { readonly default: string; readonly url?: boolean }> = {};
    for (const [k, def] of Object.entries(doc.params)) {
      if (isProtoKey(k)) continue;
      const ov = Object.hasOwn(merged, k) ? merged[k] : undefined;
      const nextDef = ov === undefined || ov === null
        ? def.default
        : (typeof ov === 'string' ? ov : (Array.isArray(ov) ? ov.map(String).join(',') : String(ov)));
      // Keep instance params scoped to the instance (never leak into shared page URL across dashboard tiles).
      nextParams[k] = { default: nextDef };
    }
    clean['params'] = nextParams;
  }
  if (doc.form && Object.keys(merged).length > 0) {
    const nextForm: Record<string, unknown> = {};
    for (const [k, def] of Object.entries(doc.form)) {
      if (isProtoKey(k)) continue;
      const ov = Object.hasOwn(merged, k) ? merged[k] : undefined;
      nextForm[k] = ov === undefined ? def : { ...def, default: ov };
    }
    clean['form'] = nextForm;
  }
  return clean as unknown as UiDocument;
}

export type DetachedKind =
  | { readonly paradigm: 'imp.frame@1'; readonly title: string }
  | { readonly paradigm: 'imp.doc@1'; readonly doc: UiDocument }
  | { readonly paradigm: 'imp.view@1'; readonly spec: JsonObject }
  | { readonly paradigm: 'imp.markdown@1'; readonly content?: string; readonly path?: string; readonly emptyLabel?: string }
  | { readonly paradigm: 'unknown' };

export function classifyDetachedSnapshot(snap: DetachedSnapshot): DetachedKind {
  const f = snap.frozen_document;
  if (!isPlainObject(f)) return { paradigm: 'unknown' };
  if (f['frozen_paradigm'] === 'imp.frame@1') {
    return { paradigm: 'imp.frame@1', title: typeof f['title'] === 'string' ? f['title'] : snap.source_class_id };
  }
  if (f['schemaVersion'] === 1 && (isPlainObject(f['root']) || typeof f['root'] === 'string')) {
    return { paradigm: 'imp.doc@1', doc: applyInstanceParamsToDoc(f as unknown as UiDocument) };
  }
  if (f['v'] === 1 && Array.isArray(f['atoms'])) {
    return { paradigm: 'imp.view@1', spec: f as JsonObject };
  }
  if (typeof f['content'] === 'string' || typeof f['path'] === 'string') {
    return {
      paradigm: 'imp.markdown@1',
      ...(typeof f['content'] === 'string' ? { content: f['content'] } : {}),
      ...(typeof f['path'] === 'string' ? { path: f['path'] } : {}),
      ...(typeof f['empty_label'] === 'string' ? { emptyLabel: f['empty_label'] } : {}),
    };
  }
  return { paradigm: 'unknown' };
}

export function formatSharedSource(ref: SharedSourceRef): string {
  if (ref.kind === 'nodes') return `nodes${ref.tags?.length ? ` (${ref.tags.join(', ')})` : ''}`;
  if (ref.kind === 'table') return `table ${ref.table ?? '—'}`;
  if (ref.kind === 'edges') return `edges ${ref.edge_kind ?? '—'}`;
  if (ref.kind === 'markdown') return `markdown ${ref.path ?? '—'}`;
  if (ref.kind === 'rpc') return `rpc ${ref.endpoint ?? '—'}`;
  return 'events';
}

export function describeMirrorState(state: MirrorSyncState): { readonly label: string; readonly tone: 'neutral' | 'ok' | 'warn' } {
  switch (state) {
    case 'in_sync': return { label: 'Mirror in sync', tone: 'ok' };
    case 'missing_on_disk': return { label: 'Mirror missing', tone: 'warn' };
    case 'drifted_on_disk': return { label: 'Mirror drifted', tone: 'warn' };
    case 'disabled': return { label: 'No disk mirror', tone: 'neutral' };
  }
}

export function parseViewErrorCode(err: unknown): string | undefined {
  if (err && typeof err === 'object') {
    const code = (err as { code?: unknown }).code;
    if (typeof code === 'string' && code.startsWith('E_')) return code;
  }
  const msg = err instanceof Error ? err.message : String(err);
  return ERR_CODE_RE.exec(msg)?.[1];
}

export function formatErrorMessage(err: unknown): string {
  if (err instanceof Error && err.message) return err.message;
  return String(err);
}

export function isAbortError(err: unknown): boolean {
  return Boolean(err && typeof err === 'object' && (err as { name?: unknown }).name === 'AbortError');
}

export function viewErrorStatus(err: unknown): number {
  if (!err || typeof err !== 'object') return 0;
  const s = (err as { status?: unknown }).status;
  return typeof s === 'number' && Number.isFinite(s) ? s : 0;
}

export function isViewConflictError(err: unknown): boolean {
  if (viewErrorStatus(err) === 409) return true;
  const code = parseViewErrorCode(err);
  return code === 'E_CONFLICT' || code === 'E_VERSION_CONFLICT' || code === 'E_CAS_CONFLICT' || code === ERR_PLAN_STALE;
}

export function classRowSig(rec: ViewClassRecord, instanceCount: number, selected: boolean, offline: boolean): string {
  const c = rec.class;
  return `${c.id}|${rec.node_version}|${c.class_version}|${c.lkg_version}|${c.staged_version ?? ''}|${c.lifecycle}|${c.title}|${c.description}|${c.tainted ? 1 : 0}|${instanceCount}|${selected ? 1 : 0}|${offline ? 1 : 0}`;
}

export function trimRecordLru<T>(map: Readonly<Record<string, T>>, max: number): Record<string, T> {
  const entries = Object.entries(map);
  if (entries.length <= max) return { ...map };
  return Object.fromEntries(entries.slice(entries.length - max));
}

export function starterSpecForParadigm(paradigm: ViewParadigm, slug: string, title: string): JsonObject {
  const id = isValidSlug(slug) ? slug : 'my-view';
  const label = title.trim() || 'My View';
  if (paradigm === 'imp.markdown@1') {
    return {
      v: 1,
      title: label,
      content: `## ${label}\n\nConcise operational notes rendered via semantic Markdown.`,
      empty_label: 'No notes recorded yet.',
    };
  }
  if (paradigm === 'imp.frame@1') {
    return {
      title: label,
      protocol: 'imp',
      module_ts: `const p = document.createElement('p');\np.textContent = ${JSON.stringify(label)};\ndocument.body.appendChild(p);\n`,
    };
  }
  if (paradigm === 'imp.doc@1') {
    return {
      schemaVersion: 1,
      id,
      title: label,
      capabilities: { capabilities: ['ui.read'] },
      root: {
        id: 'root',
        tag: 'imp-stack',
        props: { direction: 'column', gap: '2' },
        children: [
          {
            id: 'note',
            tag: 'imp-callout',
            props: { tone: 'info', title: label },
          },
        ],
      },
    };
  }
  return {
    v: 1,
    id,
    title: label,
    layout: 'stack',
    sources: {
      items: {
        read: { Nodes: { tags: ['task'], limit: 100 } },
      },
    },
    params: {},
    actions: {},
    capabilities: ['store.read:nodes'],
    atoms: [
      {
        id: 'total',
        kind: 'metric_chip',
        source: 'items',
        label: 'Tasks',
        agg: 'count',
        unit: 'tasks',
        explain: 'Count of up to 100 task nodes in the active Store.',
        empty_label: '0 tasks',
      },
    ],
  };
}
