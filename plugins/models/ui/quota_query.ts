// Pure filtering, route parsing, conditional telemetry <imp-plot> series & models.omnibox.models provider (specs/workbench.md).

import type { OmniboxItem, OmniboxProvider, OmniboxProviderContext } from '@imp/components/omnibox';
import {
  type PageSearchTag,
  isSearchTagBody,
  sanitizeNodeSearchTag,
} from '@imp/components/omnibox_search';
import type { AxisSpec, PlotMark } from '@imp/components/plot';
import { formatNumber } from '@imp/core/format';
import {
  DEFAULT_QUOTA_WINDOW,
  HEALTH_RANK,
  MODELS_OMNIBOX_PROVIDER_ID,
  RESET_PASSED_LABEL,
  SLOT_METRIC_KEYS,
  SLOT_METRIC_META,
  USAGE_5M_WARN_PCT,
  WINDOW_MS,
  type GuardrailPolicyBounds,
  type ProjectedBucket,
  type ProjectedModel,
  type QuotaHealth,
  type QuotaScopeFilter,
  type QuotaSnapshot,
  type QuotaWindowId,
  type SlotMetricKey,
  type SlotSeries5mPoint,
  type SlotSeriesHourPoint,
  computeEffectiveCeiling,
  formatPct1,
  formatShortDuration,
  isSafeRecordKey,
  normalizeScopeFilter,
  normalizeWindowId,
  providerBucketIdKey,
  round2,
  summarizeGuardrailEnforcement,
} from './quota_model';

/** Sorts shared-slot pools with active blocks/throttles first, then natural numbered slot order (`slot1..N`), then label. */
export function sortSharedSlotBuckets(buckets: readonly ProjectedBucket[]): readonly ProjectedBucket[] {
  const slotNum = (b: ProjectedBucket): number => {
    const id = b.guardrail?.slotId ?? b.bucketId;
    const m = /(?:^|[-_:])slot[-_]?(\d+)(?:$|[-_:])/i.exec(id);
    return m ? Number(m[1]) : 999;
  };
  const enfRank = (b: ProjectedBucket): number => {
    const s = summarizeGuardrailEnforcement(b).state;
    return s === 'blocked' ? 0 : s === 'throttled' ? 1 : s === 'warn' ? 2 : 3;
  };
  return [...buckets].sort((a, b) => {
    const ea = enfRank(a);
    const eb = enfRank(b);
    if (ea !== eb && (ea < 2 || eb < 2)) return ea - eb;
    const na = slotNum(a);
    const nb = slotNum(b);
    if (na !== nb) return na - nb;
    return a.displayName.localeCompare(b.displayName);
  });
}

export type QuotaPlotMetric = 'remaining' | 'guardrail' | 'mine' | 'pool' | 'usage' | 'errors429';
export type SlotPlotSeriesMode = 'guardrail' | 'mine' | 'pool' | 'remaining';

export const DEFAULT_SLOT_PLOT_DIM: SlotMetricKey = 'input_tps';
export const DEFAULT_SLOT_PLOT_SERIES: SlotPlotSeriesMode = 'guardrail';

export function normalizeSlotMetricKey(raw: unknown): SlotMetricKey {
  const s = typeof raw === 'string' ? raw.trim().toLowerCase() : '';
  return (SLOT_METRIC_KEYS as readonly string[]).includes(s) ? (s as SlotMetricKey) : DEFAULT_SLOT_PLOT_DIM;
}

export function normalizeSlotPlotSeries(raw: unknown): SlotPlotSeriesMode {
  const s = typeof raw === 'string' ? raw.trim().toLowerCase() : '';
  return s === 'guardrail' || s === 'mine' || s === 'pool' || s === 'remaining' ? s : DEFAULT_SLOT_PLOT_SERIES;
}

/** Declared `#<tag>` facets surfaced by `models.quota` in omnibox `#` and `?` search. */
export const QUOTA_SEARCH_TAGS: readonly PageSearchTag[] = Object.freeze([
  { tag: 'healthy', description: 'Healthy shared slots', icon: 'check-circle', alwaysShow: true },
  { tag: 'configured', description: 'Slots with configured models', icon: 'settings', alwaysShow: true },
  { tag: 'warn', description: 'Warning guardrail or headroom', icon: 'alert-triangle', alwaysShow: true },
  { tag: 'danger', description: 'Critical, throttled, or blocked', icon: 'x-circle', alwaysShow: true },
  { tag: 'stale', description: 'Stale or expired telemetry', icon: 'alert-circle' },
  { tag: 'blocked', description: 'Blocked or circuit-open slots', icon: 'x-circle' },
  { tag: 'throttled', description: 'Guardrail-throttled slots', icon: 'alert-triangle' },
  { tag: 'overloaded', description: 'Overloaded shared pools', icon: 'alert-triangle' },
  { tag: 'partial', description: 'Partial telemetry sources', icon: 'alert-circle' },
  { tag: 'unavailable', description: 'Unavailable telemetry sources', icon: 'eye-off' },
  { tag: 'pool:slot', description: 'Shared-slot pools', icon: 'gauge' },
]);

interface ExtractedSlotPointMetric {
  readonly mine: number | null;
  readonly pool: number | null;
  readonly ceiling: number | null;
  readonly shareFraction: number | null;
}

function finalizePointMetric(
  key: SlotMetricKey,
  mine: number | null,
  pool: number | null,
  bounds: GuardrailPolicyBounds | null,
  fallbackShare: number | null,
): ExtractedSlotPointMetric {
  const rule = bounds?.perMetric[key];
  const shareFraction = rule?.shareFraction ?? fallbackShare;
  const ceiling = computeEffectiveCeiling(shareFraction, rule?.minFloor ?? 0, pool, mine);
  return { mine, pool, ceiling, shareFraction };
}

function extractSlot5mPointMetric(
  pt: SlotSeries5mPoint,
  key: SlotMetricKey,
  bounds: GuardrailPolicyBounds | null,
  fallbackShare: number | null,
): ExtractedSlotPointMetric {
  const [mine, pool]: [number | null, number | null] =
    key === 'qps'
      ? [pt.mineQps, pt.poolQps]
      : key === 'input_tps'
        ? [pt.mineInTps, pt.poolInTps]
        : key === 'uncached_input_tps'
          ? [pt.mineUncachedInTps, pt.poolUncachedInTps]
          : key === 'output_tps'
            ? [pt.mineOutTps, pt.poolOutTps]
            : [
                pt.mineInTps !== null && pt.mineOutTps !== null ? pt.mineInTps + pt.mineOutTps : null,
                pt.poolInTps !== null && pt.poolOutTps !== null ? pt.poolInTps + pt.poolOutTps : null,
              ];
  return finalizePointMetric(key, mine, pool, bounds, fallbackShare);
}

function extractSlot1hPointMetric(
  pt: SlotSeriesHourPoint,
  key: SlotMetricKey,
  bounds: GuardrailPolicyBounds | null,
  fallbackShare: number | null,
): ExtractedSlotPointMetric {
  const r = (v: number | null): number | null => (v !== null ? v / 3600 : null);
  const mOut = pt.mineTokensOut !== null ? pt.mineTokensOut + (pt.mineTokensThought ?? 0) : null;
  const pOut = pt.poolTokensOut !== null ? pt.poolTokensOut + (pt.poolTokensThought ?? 0) : null;
  const [mine, pool]: [number | null, number | null] =
    key === 'qps'
      ? [r(pt.mineRequests), r(pt.poolRequests)]
      : key === 'input_tps'
        ? [r(pt.mineTokensIn), r(pt.poolTokensIn)]
        : key === 'uncached_input_tps'
          ? [r(pt.mineUncachedIn), r(pt.poolUncachedIn)]
          : key === 'output_tps'
            ? [r(mOut), r(pOut)]
            : [
                pt.mineTokensIn !== null && mOut !== null ? (pt.mineTokensIn + mOut) / 3600 : null,
                pt.poolTokensIn !== null && pOut !== null ? (pt.poolTokensIn + pOut) / 3600 : null,
              ];
  return finalizePointMetric(key, mine, pool, bounds, fallbackShare);
}

export interface QuotaFilterOptions {
  readonly query?: string;
  readonly scope?: QuotaScopeFilter;
  readonly includeHidden?: boolean;
  readonly activeOnly?: boolean;
}

export interface FilteredBucketRow {
  readonly bucket: ProjectedBucket;
  readonly matchedModelIds: readonly string[];
}

export interface QuotaPlotSpec {
  readonly metric: QuotaPlotMetric;
  readonly availableMetrics: readonly QuotaPlotMetric[];
  readonly availableDims?: readonly SlotMetricKey[];
  readonly dim?: SlotMetricKey;
  readonly title: string;
  readonly marks: readonly PlotMark[];
  readonly x: AxisSpec;
  readonly y: AxisSpec;
  readonly pointCount: number;
}

export interface RankedOmniboxModel {
  readonly model: ProjectedModel;
  readonly bucket: ProjectedBucket | null;
  readonly health: QuotaHealth | 'unavailable';
  readonly badge: string;
  readonly rankTier: number;
  readonly scoreBoost: number;
  readonly item: OmniboxItem;
}

export interface ModelsOmniboxOptions {
  readonly onSelectModel?: (modelId: string) => void | Promise<void>;
  readonly onOpenQuota?: (scope?: QuotaScopeFilter, focus?: string) => void | Promise<void>;
  readonly onRefresh?: () => void | Promise<void>;
  readonly isReadOnly?: () => boolean;
  readonly waitReady?: (signal: AbortSignal) => Promise<void>;
}

function matchesStatusToken(b: ProjectedBucket, token: string): boolean {
  switch (token) {
    case 'blocked':
      return b.health === 'blocked' || summarizeGuardrailEnforcement(b).state === 'blocked';
    case 'throttled':
      return b.health === 'blocked' || summarizeGuardrailEnforcement(b).state === 'throttled' || b.guardrail?.wouldTrigger === true;
    case 'overloaded':
      return b.guardrail?.endpointOverloaded === true;
    case 'partial':
      return b.slotDetail?.sourceStatus === 'partial';
    case 'unavailable':
      return b.slotDetail?.sourceStatus === 'unavailable' || b.slotDetail?.sourceStatus === 'error';
    case 'exhausted':
      return b.health === 'exhausted';
    case 'danger':
    case 'critical':
      return b.severity === 'danger';
    case 'warn':
    case 'warning':
      return b.health === 'warn';
    case 'low':
      return b.health === 'warn' || b.health === 'danger' || b.health === 'exhausted';
    case 'stale':
      return b.isStale || b.windowExpired;
    case 'issues':
    case 'constrained':
      return b.severity !== 'ok' || b.isStale || b.windowExpired;
    case 'unmetered':
      return b.isUnmetered;
    case 'ok':
    case 'healthy':
      return (b.health === 'ok' || b.health === 'unmetered') && !b.isStale && !b.windowExpired;
    default:
      return b.health === token || b.severity === token;
  }
}

function modelMatchesTerm(m: ProjectedModel, term: string): boolean {
  const slug = m.id.includes(':') ? m.id.slice(m.id.indexOf(':') + 1) : m.id;
  return (
    m.id.toLowerCase().includes(term) ||
    slug.toLowerCase().includes(term) ||
    m.displayName.toLowerCase().includes(term) ||
    m.aliases.some((a) => a.toLowerCase().includes(term))
  );
}

/** Collects canonical lowercase `#` search tags for a projected shared-slot bucket. */
export function collectSlotSearchTags(b: ProjectedBucket): readonly string[] {
  const out = new Set<string>();
  const enf = summarizeGuardrailEnforcement(b).state;
  if (matchesStatusToken(b, 'healthy')) out.add('healthy');
  if (b.isDefaultOrFallback || b.models.some((m) => m.inConfig)) out.add('configured');
  if (b.health === 'warn' || enf === 'warn') out.add('warn');
  if (b.severity === 'danger') out.add('danger');
  if (b.isStale || b.windowExpired) out.add('stale');
  if (matchesStatusToken(b, 'blocked')) out.add('blocked');
  if (matchesStatusToken(b, 'throttled')) out.add('throttled');
  if (b.guardrail?.endpointOverloaded === true) out.add('overloaded');
  if (b.slotDetail?.sourceStatus === 'partial') out.add('partial');
  if (matchesStatusToken(b, 'unavailable')) out.add('unavailable');
  if (b.scopeCategory === 'shared-slot') out.add('pool:slot');
  const prov = sanitizeNodeSearchTag(`provider:${b.provider}`);
  if (prov) out.add(prov);
  return [...out];
}

/** Filters sorted buckets by free text, `#tag`, `pool:`, `provider:`, `status:`, `constraint:`, `model:`, and model IDs. */
export function filterQuotaBuckets(
  snapshot: QuotaSnapshot,
  opts?: QuotaFilterOptions,
): readonly FilteredBucketRow[] {
  const scope = opts?.scope;
  const base = opts?.includeHidden ? snapshot.buckets : snapshot.visibleBuckets;
  const rawQuery = (opts?.query ?? '').trim();
  const tokens = rawQuery ? rawQuery.split(/\s+/).filter(Boolean) : [];
  const freeTerms: string[] = [];
  const filters: Array<(b: ProjectedBucket) => boolean> = [];

  for (const tok of tokens) {
    let lower = tok.toLowerCase();
    if (lower.startsWith('#') && lower.length > 1) {
      const body = lower.slice(1);
      if (isSearchTagBody(body)) {
        if (!body.includes(':')) {
          filters.push((b) => collectSlotSearchTags(b).includes(body));
          continue;
        }
        lower = body;
      }
    }
    const colon = lower.indexOf(':');
    if (colon > 0 && colon < lower.length - 1) {
      const prefix = lower.slice(0, colon);
      const val = lower.slice(colon + 1);
      if (prefix === 'pool') {
        filters.push((b) =>
          val === 'slot' || val === 'slots' || val === 'shared-slot' || val === 'shared_slot'
            ? b.poolKind === 'slot' || b.scopeCategory === 'shared-slot'
            : val === 'model' || val === 'models' || val === 'per-user' || val === 'per_user'
              ? b.poolKind === 'model' && b.scopeCategory === 'per-user'
              : b.poolKind === val || b.sharingScope.includes(val),
        );
        continue;
      }
      if (prefix === 'provider') {
        filters.push((b) => b.provider.toLowerCase() === val || b.provider.toLowerCase().includes(val));
        continue;
      }
      if (prefix === 'status') {
        filters.push((b) => matchesStatusToken(b, val));
        continue;
      }
      if (prefix === 'constraint') {
        filters.push((b) => b.constraints.some((c) => c.kind === val));
        continue;
      }
      if (prefix === 'model') {
        freeTerms.push(val);
        filters.push((b) => b.models.some((m) => modelMatchesTerm(m, val)));
        continue;
      }
    }
    freeTerms.push(lower);
    filters.push((b) =>
      b.bucketKey.toLowerCase().includes(lower) ||
      b.bucketId.toLowerCase().includes(lower) ||
      b.displayName.toLowerCase().includes(lower) ||
      b.provider.toLowerCase().includes(lower) ||
      b.surface.toLowerCase().includes(lower) ||
      (b.rollupGroup?.toLowerCase().includes(lower) ?? false) ||
      (b.guardrail?.slotId.toLowerCase().includes(lower) ?? false) ||
      (b.slotDetail?.endpoint?.toLowerCase().includes(lower) ?? false) ||
      (b.slotDetail?.label?.toLowerCase().includes(lower) ?? false) ||
      (b.slotDetail?.tier?.toLowerCase().includes(lower) ?? false) ||
      (b.slotDetail?.backingRecipe?.toLowerCase().includes(lower) ?? false) ||
      b.scopeLabel.toLowerCase().includes(lower) ||
      b.models.some((m) => modelMatchesTerm(m, lower)),
    );
  }

  const out: FilteredBucketRow[] = [];
  for (const bucket of base) {
    if (opts?.activeOnly && !bucket.isActive) continue;
    if (scope === 'shared-slot' && bucket.scopeCategory !== 'shared-slot') {
      continue;
    }
    if (!filters.every((fn) => fn(bucket))) continue;
    const matchedModelIds =
      freeTerms.length > 0
        ? bucket.models.filter((m) => freeTerms.some((t) => modelMatchesTerm(m, t))).map((m) => m.id)
        : [];
    out.push({ bucket, matchedModelIds });
  }
  return out;
}

interface ExtractedSlotPoint {
  readonly tsMs: number;
  readonly mine: number | null;
  readonly pool: number | null;
  readonly ceiling: number | null;
  readonly shareFraction: number | null;
}

const MAX_SLOT_PLOT_POINTS = 288;
const HOUR_MS = 3_600_000;
const STEP_5M_MS = 300_000;

interface ExtractedSlotSeries {
  readonly pts: readonly ExtractedSlotPoint[];
  readonly stepMs: number;
}

function downsamplePoints<T>(pts: readonly T[], maxPts: number): { readonly pts: readonly T[]; readonly stride: number } {
  if (pts.length <= maxPts || maxPts < 2) return { pts, stride: 1 };
  const stride = Math.ceil(pts.length / maxPts);
  const out: T[] = [];
  for (let i = 0; i < pts.length; i += stride) out.push(pts[i]!);
  const last = pts[pts.length - 1]!;
  if (out[out.length - 1] !== last) out.push(last);
  return { pts: out, stride };
}

function roundRate(v: number): number {
  return v > 0 && v < 1 ? Math.round(v * 1000) / 1000 : round2(v);
}

function pointPctOfCeiling(p: ExtractedSlotPoint): number | null {
  if (p.mine === null) return null;
  if (p.ceiling !== null && p.ceiling > 0) return round2((p.mine / p.ceiling) * 100);
  if (p.ceiling === 0) return p.shareFraction === 0 ? 100 : p.mine === 0 ? 0 : null;
  return p.shareFraction !== null && p.shareFraction > 0 && p.pool === 0 && p.mine === 0 ? 0 : null;
}

function inferSnapshotGapMs(pts: ReadonlyArray<{ readonly bucket_key: string; readonly constraint_id: string; readonly ts_ms: number }>): number {
  const prev = new Map<string, number>();
  const deltas: number[] = [];
  for (const p of pts) {
    const k = `${p.bucket_key}\0${p.constraint_id}`;
    const last = prev.get(k);
    if (last !== undefined && p.ts_ms > last) deltas.push(p.ts_ms - last);
    prev.set(k, p.ts_ms);
  }
  if (deltas.length === 0) return 900_000;
  deltas.sort((a, b) => a - b);
  return Math.max(450_000, Math.round(deltas[Math.floor(deltas.length / 2)]! * 2.5));
}

function extractBucketSlotSeries(
  b: ProjectedBucket,
  dim: SlotMetricKey,
  cutoff: number,
  nowMs: number,
  preferHourly: boolean,
): ExtractedSlotSeries {
  const detail = b.slotDetail;
  const bounds = detail?.bounds ?? null;
  const step5m = bounds?.windowSeconds ? Math.max(60_000, Math.round(bounds.windowSeconds * 1000)) : STEP_5M_MS;
  const fallbackShare =
    bounds?.defaultShareFraction ?? detail?.fairShareFraction ?? b.guardrail?.dims.input_tps.shareFraction ?? null;
  const fromHourly = (): readonly ExtractedSlotPoint[] => {
    const s1 = (detail?.series1h ?? []).filter((p) => p.tsMs >= cutoff && p.tsMs <= nowMs);
    return s1
      .map((p) => ({ tsMs: p.tsMs, ...extractSlot1hPointMetric(p, dim, bounds, fallbackShare) }))
      .filter((p) => p.mine !== null || p.pool !== null);
  };
  const from5m = (): readonly ExtractedSlotPoint[] => {
    const s5 = detail?.series5m ?? [];
    if (s5.length > 0) {
      return s5
        .filter((p) => p.tsMs >= cutoff && p.tsMs <= nowMs)
        .map((p) => ({ tsMs: p.tsMs, ...extractSlot5mPointMetric(p, dim, bounds, fallbackShare) }))
        .filter((p) => p.mine !== null || p.pool !== null);
    }
    const raw = (b.guardrail?.series24h ?? []).filter((p) => p.tsMs >= cutoff && p.tsMs <= nowMs);
    if (raw.length === 0) return [];
    const gr = b.guardrail!;
    if (dim === 'uncached_input_tps') {
      const rule = bounds?.perMetric.uncached_input_tps ?? gr.dims.input_tps;
      return raw
        .map((p) => {
          const mine = p.mineUncachedInTps ?? null;
          const pool = p.poolUncachedInTps ?? null;
          return {
            tsMs: p.tsMs,
            mine,
            pool,
            ceiling: computeEffectiveCeiling(rule.shareFraction, rule.minFloor, pool, mine),
            shareFraction: rule.shareFraction,
          };
        })
        .filter((p) => p.mine !== null || p.pool !== null);
    }
    return raw.map((p) => {
      const mine =
        dim === 'qps' ? p.mineQps : dim === 'input_tps' ? p.mineInTps : dim === 'output_tps' ? p.mineOutTps : p.mineInTps + p.mineOutTps;
      const pool =
        dim === 'qps' ? p.poolQps : dim === 'input_tps' ? p.poolInTps : dim === 'output_tps' ? p.poolOutTps : p.poolInTps + p.poolOutTps;
      const floor =
        dim === 'total_tps' ? gr.dims.input_tps.minFloor + gr.dims.output_tps.minFloor : gr.dims[dim].minFloor;
      const sh = dim === 'total_tps' ? gr.dims.input_tps.shareFraction : gr.dims[dim].shareFraction;
      return { tsMs: p.tsMs, mine, pool, ceiling: Math.max(floor, sh * pool), shareFraction: sh };
    });
  };
  if (preferHourly) {
    const h = fromHourly();
    if (h.length > 0) return { pts: h, stepMs: HOUR_MS };
  }
  const f = from5m();
  if (f.length > 0) return { pts: f, stepMs: step5m };
  return preferHourly ? { pts: [], stepMs: HOUR_MS } : { pts: fromHourly(), stepMs: HOUR_MS };
}

/** Builds a real telemetry `<imp-plot>` spec for visible buckets, or returns `null` when zero real series points exist. */
export function buildQuotaPlotSpec(
  snapshot: QuotaSnapshot,
  visibleBuckets: readonly ProjectedBucket[],
  opts?: {
    readonly metric?: QuotaPlotMetric;
    readonly dim?: SlotMetricKey;
    readonly focusBucketKey?: string | null;
    readonly window?: QuotaWindowId;
    readonly strictDim?: boolean;
    readonly strictMetric?: boolean;
    readonly strictPct?: boolean;
  },
): QuotaPlotSpec | null {
  if (visibleBuckets.length === 0) return null;
  const winId = opts?.window ?? snapshot.windowId;
  const winMs = WINDOW_MS[winId];
  const cutoff = snapshot.nowMs - winMs;
  const preferHourly = winId === '7d';
  const visibleMap = new Map(visibleBuckets.map((b) => [b.bucketKey, b]));
  const visibleModelIds = new Set(visibleBuckets.flatMap((b) => b.models.map((m) => m.id)));

  const slotWinSpanMs = winId === '5m' ? Math.max(winMs, HOUR_MS) : winMs;
  const allSharedSlots = visibleBuckets.every((b) => b.scopeCategory === 'shared-slot');
  const remCutoff = winId === '5m' && allSharedSlots ? snapshot.nowMs - slotWinSpanMs : cutoff;
  const remPts = snapshot.snapshots
    .filter((s) => {
      const b = visibleMap.get(s.bucket_key);
      return b !== undefined && !b.noLimit && s.remaining_fraction != null && s.ts_ms >= remCutoff && s.ts_ms <= snapshot.nowMs;
    })
    .sort((a, b) => a.ts_ms - b.ts_ms);

  const slotCandidates = sortSharedSlotBuckets(
    visibleBuckets.filter((b) => b.guardrail !== null || b.slotDetail != null),
  );
  const focusCandidate = opts?.focusBucketKey ? visibleMap.get(opts.focusBucketKey) : undefined;
  const targetSlots =
    focusCandidate && visibleBuckets.length === 1 ? [focusCandidate] : slotCandidates;

  let slotEndMs = snapshot.nowMs;
  let slotCutoff = snapshot.nowMs - slotWinSpanMs;
  let slotAnchoredStale = false;
  let availableDims = SLOT_METRIC_KEYS.filter((k) =>
    targetSlots.some((b) => extractBucketSlotSeries(b, k, slotCutoff, slotEndMs, preferHourly).pts.length > 0),
  );
  if (availableDims.length === 0 && targetSlots.length > 0) {
    let latestTs = 0;
    for (const b of targetSlots) {
      const s5 = b.slotDetail?.series5m;
      const s1 = b.slotDetail?.series1h;
      const g24 = b.guardrail?.series24h;
      if (s5 && s5.length > 0) latestTs = Math.max(latestTs, s5[s5.length - 1]!.tsMs);
      if (s1 && s1.length > 0) latestTs = Math.max(latestTs, s1[s1.length - 1]!.tsMs);
      if (g24 && g24.length > 0) latestTs = Math.max(latestTs, g24[g24.length - 1]!.tsMs);
    }
    if (latestTs > 0 && latestTs <= snapshot.nowMs) {
      slotEndMs = latestTs;
      slotCutoff = latestTs - slotWinSpanMs;
      slotAnchoredStale = true;
      availableDims = SLOT_METRIC_KEYS.filter((k) =>
        targetSlots.some((b) => extractBucketSlotSeries(b, k, slotCutoff, slotEndMs, preferHourly).pts.length > 0),
      );
    }
  }
  const reqDim = opts?.dim ?? DEFAULT_SLOT_PLOT_DIM;
  const dim: SlotMetricKey = opts?.strictDim
    ? reqDim
    : availableDims.includes(reqDim)
      ? reqDim
      : availableDims[0] ?? DEFAULT_SLOT_PLOT_DIM;

  const slotSeriesEntries: Array<{
    readonly bucket: ProjectedBucket;
    readonly pts: readonly ExtractedSlotPoint[];
    readonly stepMs: number;
  }> = [];
  for (const b of targetSlots) {
    const ext = extractBucketSlotSeries(b, dim, slotCutoff, slotEndMs, preferHourly);
    if (ext.pts.length > 0) slotSeriesEntries.push({ bucket: b, pts: ext.pts, stepMs: ext.stepMs });
  }
  const hasSlotMine = slotSeriesEntries.some((e) => e.pts.some((p) => p.mine !== null));
  const hasSlotPct = slotSeriesEntries.some((e) => e.pts.some((p) => pointPctOfCeiling(p) !== null));
  const hasSlotPool = slotSeriesEntries.some((e) => e.pts.some((p) => p.pool !== null));

  const trackedModelIds = new Set<string>();
  for (const b of visibleBuckets) {
    if (b.errors429Tracked) {
      for (const m of b.models) trackedModelIds.add(m.id);
    }
  }
  const usagePts = snapshot.usage
    .filter(
      (u) =>
        u.ts_ms >= cutoff &&
        u.ts_ms <= snapshot.nowMs &&
        ((u.bucket_key != null && visibleMap.has(u.bucket_key)) ||
          (u.model != null && visibleModelIds.has(u.model))),
    )
    .sort((a, b) => a.ts_ms - b.ts_ms);
  const isTracked429Row = (u: (typeof usagePts)[number]): boolean =>
    u.bucket_key != null
      ? visibleMap.get(u.bucket_key)?.errors429Tracked === true
      : u.model != null && trackedModelIds.has(u.model);
  const tracked429Pts = usagePts.filter(isTracked429Row);
  const has429Series = tracked429Pts.some((u) => (u.errors_429 ?? 0) > 0);

  const availableMetrics: QuotaPlotMetric[] = [];
  if (remPts.length > 0) availableMetrics.push('remaining');
  if (opts?.strictPct ? hasSlotPct : hasSlotMine) availableMetrics.push('guardrail');
  if (hasSlotMine) availableMetrics.push('mine');
  if (hasSlotPool && slotSeriesEntries.length > 0) availableMetrics.push('pool');
  if (usagePts.length > 0) availableMetrics.push('usage');
  if (has429Series) availableMetrics.push('errors429');
  if (availableMetrics.length === 0) return null;

  const requested = opts?.metric;
  if (opts?.strictMetric && requested && !availableMetrics.includes(requested)) return null;
  const metric = requested && availableMetrics.includes(requested) ? requested : availableMetrics[0]!;

  if (metric === 'remaining') {
    const cidsByBucket = new Map<string, Set<string>>();
    for (const p of remPts) {
      let s = cidsByBucket.get(p.bucket_key);
      if (!s) cidsByBucket.set(p.bucket_key, (s = new Set()));
      s.add(p.constraint_id);
    }
    const xs: number[] = [];
    const ys: number[] = [];
    const series: string[] = [];
    for (const p of remPts) {
      const b = visibleMap.get(p.bucket_key)!;
      const multi = (cidsByBucket.get(p.bucket_key)?.size ?? 0) > 1;
      const cLabel = multi
        ? (b.constraints.find((c) => c.id === p.constraint_id)?.label ?? p.constraint_id)
        : null;
      xs.push(p.ts_ms);
      ys.push(round2((p.remaining_fraction ?? 0) * 100));
      series.push(
        cLabel !== null
          ? (visibleBuckets.length === 1 ? cLabel : `${b.displayName} · ${cLabel}`)
          : b.displayName,
      );
    }
    const remLabel = winId === '5m' && allSharedSlots ? '1h' : winId;
    return {
      metric,
      availableMetrics,
      ...(targetSlots.length > 0 ? { availableDims } : {}),
      title: `Quota remaining (${remLabel})`,
      marks: [
        { type: 'line', data: { t: xs, pct: ys, pool: series }, x: 't', y: 'pct', series: 'pool', curve: 'monotone', gapMs: inferSnapshotGapMs(remPts) },
        { type: 'rule', data: { y: [25] }, y: 'y', tone: 'warn', label: '25% warn' },
        { type: 'rule', data: { y: [10] }, y: 'y', tone: 'danger', label: '10% critical' },
      ],
      x: { type: 'time', grid: false },
      y: { type: 'linear', domain: [0, 100], unit: '%', label: 'Remaining %', grid: true },
      pointCount: xs.length,
    };
  }

  const dimMeta = SLOT_METRIC_META[dim];
  const baseWinLabel = winId === '5m' ? '1h · 5m bins' : winId;
  const plotWinLabel = slotAnchoredStale ? `last ${baseWinLabel} captured` : baseWinLabel;
  const buildSingleMine = (only: (typeof slotSeriesEntries)[number], m: 'guardrail' | 'mine'): QuotaPlotSpec => {
    const ds = downsamplePoints(only.pts.filter((p) => p.mine !== null), MAX_SLOT_PLOT_POINTS);
    const gapMs = Math.round(only.stepMs * ds.stride * 1.5);
    const xs = ds.pts.map((p) => p.tsMs);
    const mine = ds.pts.map((p) => roundRate(p.mine!));
    const marks: PlotMark[] = [
      { type: m === 'mine' ? 'line' : 'area', data: { t: xs, v: mine }, x: 't', y: 'v', tone: 'accent', label: 'Your rate', curve: 'monotone', gapMs },
    ];
    const ceilPts = ds.pts.filter((p) => p.ceiling !== null);
    if (ceilPts.length > 0) {
      marks.push({
        type: 'line',
        data: { t: ceilPts.map((p) => p.tsMs), v: ceilPts.map((p) => roundRate(p.ceiling!)) },
        x: 't',
        y: 'v',
        tone: 'warn',
        label: 'Guardrail ceiling',
        curve: 'monotone',
        gapMs,
      });
    }
    return {
      metric: m,
      availableMetrics,
      availableDims,
      dim,
      title: `${only.bucket.displayName} · ${dimMeta.label} (${plotWinLabel})`,
      marks,
      x: { type: 'time', grid: false },
      y: { type: 'linear', format: 'si', unit: dimMeta.unit, label: dimMeta.label, grid: true },
      pointCount: xs.length,
    };
  };

  if (metric === 'guardrail' && slotSeriesEntries.length > 0) {
    if (slotSeriesEntries.length > 1 || opts?.strictPct) {
      const xs: number[] = [];
      const ys: number[] = [];
      const series: string[] = [];
      let maxY = 0;
      let gapMs = 0;
      for (const entry of slotSeriesEntries) {
        const ds = downsamplePoints(entry.pts, MAX_SLOT_PLOT_POINTS);
        gapMs = Math.max(gapMs, Math.round(entry.stepMs * ds.stride * 1.5));
        for (const p of ds.pts) {
          const pct = pointPctOfCeiling(p);
          if (pct === null) continue;
          xs.push(p.tsMs);
          ys.push(pct);
          series.push(entry.bucket.displayName);
          if (pct > maxY) maxY = pct;
        }
      }
      if (xs.length === 0) return null;
      const marks: PlotMark[] = [
        { type: 'line', data: { t: xs, pct: ys, slot: series }, x: 't', y: 'pct', series: 'slot', curve: 'monotone', gapMs },
      ];
      const topDomain =
        maxY > 100 ? Math.ceil(maxY / 10) * 10 : maxY <= 35 ? Math.max(10, Math.ceil((maxY * 1.2) / 5) * 5) : 100;
      if (topDomain >= 100) {
        if (maxY >= 50) {
          marks.push({ type: 'rule', data: { y: [USAGE_5M_WARN_PCT] }, y: 'y', tone: 'warn', label: `${USAGE_5M_WARN_PCT}% warn` });
        }
        marks.push({ type: 'rule', data: { y: [100] }, y: 'y', tone: 'danger', label: '100% ceiling' });
      }
      const prefix = slotSeriesEntries.length > 1 ? 'Shared slots' : slotSeriesEntries[0]!.bucket.displayName;
      return {
        metric,
        availableMetrics,
        availableDims,
        dim,
        title: `${prefix} · ${dimMeta.label} % of ceiling (${plotWinLabel})`,
        marks,
        x: { type: 'time', grid: false },
        y: { type: 'linear', domain: [0, topDomain], unit: '%', label: '% of ceiling', grid: true },
        pointCount: xs.length,
      };
    }
    return buildSingleMine(slotSeriesEntries[0]!, 'guardrail');
  }

  if (metric === 'mine' && slotSeriesEntries.length > 0) {
    if (slotSeriesEntries.length === 1) return buildSingleMine(slotSeriesEntries[0]!, 'mine');
    const xs: number[] = [];
    const ys: number[] = [];
    const series: string[] = [];
    let gapMs = 0;
    for (const entry of slotSeriesEntries) {
      const ds = downsamplePoints(entry.pts, MAX_SLOT_PLOT_POINTS);
      gapMs = Math.max(gapMs, Math.round(entry.stepMs * ds.stride * 1.5));
      for (const p of ds.pts) {
        if (p.mine === null) continue;
        xs.push(p.tsMs);
        ys.push(roundRate(p.mine));
        series.push(entry.bucket.displayName);
      }
    }
    if (xs.length === 0) return null;
    return {
      metric,
      availableMetrics,
      availableDims,
      dim,
      title: `Shared slots · My ${dimMeta.label} (${plotWinLabel})`,
      marks: [
        { type: 'line', data: { t: xs, v: ys, slot: series }, x: 't', y: 'v', series: 'slot', curve: 'monotone', gapMs },
      ],
      x: { type: 'time', grid: false },
      y: { type: 'linear', format: 'si', unit: dimMeta.unit, label: `Mine ${dimMeta.unit}`, grid: true },
      pointCount: xs.length,
    };
  }

  if (metric === 'pool' && slotSeriesEntries.length > 0) {
    if (slotSeriesEntries.length === 1) {
      const only = slotSeriesEntries[0]!;
      const ds = downsamplePoints(only.pts, MAX_SLOT_PLOT_POINTS);
      const gapMs = Math.round(only.stepMs * ds.stride * 1.5);
      const poolPts = ds.pts.filter((p) => p.pool !== null);
      if (poolPts.length === 0) return null;
      const marks: PlotMark[] = [
        { type: 'line', data: { t: poolPts.map((p) => p.tsMs), v: poolPts.map((p) => roundRate(p.pool!)) }, x: 't', y: 'v', tone: 'info', label: 'Pool', curve: 'monotone', gapMs },
      ];
      const ceilPts = ds.pts.filter((p) => p.ceiling !== null);
      if (ceilPts.length > 0) {
        marks.push({ type: 'line', data: { t: ceilPts.map((p) => p.tsMs), v: ceilPts.map((p) => roundRate(p.ceiling!)) }, x: 't', y: 'v', tone: 'warn', label: 'Threshold', curve: 'monotone', gapMs });
      }
      const minePts = ds.pts.filter((p) => p.mine !== null);
      if (minePts.length > 0) {
        marks.push({ type: 'line', data: { t: minePts.map((p) => p.tsMs), v: minePts.map((p) => roundRate(p.mine!)) }, x: 't', y: 'v', tone: 'accent', label: 'Your rate', curve: 'monotone', gapMs });
      }
      return {
        metric,
        availableMetrics,
        availableDims,
        dim,
        title: `${only.bucket.displayName} · Pool ${dimMeta.label} (${plotWinLabel})`,
        marks,
        x: { type: 'time', grid: false },
        y: { type: 'linear', format: 'si', unit: dimMeta.unit, label: dimMeta.unit, grid: true },
        pointCount: poolPts.length,
      };
    }
    const xs: number[] = [];
    const ys: number[] = [];
    const series: string[] = [];
    let gapMs = 0;
    for (const entry of slotSeriesEntries) {
      const ds = downsamplePoints(entry.pts, MAX_SLOT_PLOT_POINTS);
      gapMs = Math.max(gapMs, Math.round(entry.stepMs * ds.stride * 1.5));
      for (const p of ds.pts) {
        if (p.pool === null) continue;
        xs.push(p.tsMs);
        ys.push(roundRate(p.pool));
        series.push(entry.bucket.displayName);
      }
    }
    if (xs.length === 0) return null;
    return {
      metric,
      availableMetrics,
      availableDims,
      dim,
      title: `Global slot throughput · ${dimMeta.label} (${plotWinLabel})`,
      marks: [
        { type: 'line', data: { t: xs, v: ys, slot: series }, x: 't', y: 'v', series: 'slot', curve: 'monotone', gapMs },
      ],
      x: { type: 'time', grid: false },
      y: { type: 'linear', format: 'si', unit: dimMeta.unit, label: `Pool ${dimMeta.unit}`, grid: true },
      pointCount: xs.length,
    };
  }

  const binCount = Math.min(24, Math.max(4, usagePts.length));
  const step = Math.max(60_000, Math.ceil(winMs / binCount));
  const bins = new Map<number, { req: number; tok: number; err: number }>();
  const sourcePts = metric === 'errors429' ? tracked429Pts : usagePts;
  for (const u of sourcePts) {
    const key = Math.floor(u.ts_ms / step) * step;
    let b = bins.get(key);
    if (!b) bins.set(key, (b = { req: 0, tok: 0, err: 0 }));
    b.req += Math.max(u.requests ?? 0, u.errors_429 ?? 0);
    b.tok += (u.tokens_in ?? 0) + (u.tokens_cached ?? 0) + (u.tokens_out ?? 0) + (u.tokens_thought ?? 0);
    b.err += u.errors_429 ?? 0;
  }
  const keys = [...bins.keys()].sort((a, b) => a - b);
  if (metric === 'errors429') {
    return {
      metric,
      availableMetrics,
      title: `Verified 429 responses (${snapshot.windowId})`,
      marks: [{ type: 'bar', data: { t: keys, v: keys.map((k) => bins.get(k)!.err) }, x: 't', y: 'v', tone: 'danger', label: '429 count' }],
      x: { type: 'time', grid: false },
      y: { type: 'linear', format: 'number', label: '429s', grid: true },
      pointCount: keys.length,
    };
  }
  const useTokens = keys.some((k) => bins.get(k)!.tok > 0);
  const ys = keys.map((k) => (useTokens ? bins.get(k)!.tok : bins.get(k)!.req));
  return {
    metric: 'usage',
    availableMetrics,
    title: useTokens ? `Token throughput (${snapshot.windowId})` : `Requests (${snapshot.windowId})`,
    marks: [{ type: 'area', data: { t: keys, v: ys }, x: 't', y: 'v', tone: 'accent', label: useTokens ? 'Tokens' : 'Requests', curve: 'monotone' }],
    x: { type: 'time', grid: false },
    y: { type: 'linear', format: useTokens ? 'si' : 'number', ...(useTokens ? { unit: 'tok' } : {}), grid: true },
    pointCount: keys.length,
  };
}

function modelHealthAndBadge(
  model: ProjectedModel,
  bucket: ProjectedBucket | null,
): { readonly health: QuotaHealth | 'unavailable'; readonly badge: string; readonly rankTier: number; readonly scoreBoost: number } {
  const def = model.isDefault ? 'Default · ' : model.isFallback ? 'Fallback · ' : '';
  const boost = model.isDefault ? 25 : model.inConfig ? 12 : 0;
  if (!model.available || (!model.healthy && !model.inCooldown)) {
    return { health: 'unavailable', badge: `${def}Unavailable`, rankTier: 6, scoreBoost: -360 };
  }
  if (model.inCooldown) {
    const cd = model.cooldownRemainingMs !== null ? ` · ${formatShortDuration(model.cooldownRemainingMs)}` : '';
    return { health: 'blocked', badge: `${def}Blocked · cooldown${cd}`, rankTier: 5, scoreBoost: -300 };
  }
  if (bucket) {
    if (bucket.health === 'blocked') {
      const why = bucket.circuitRemainingMs !== null ? `cooldown ${formatShortDuration(bucket.circuitRemainingMs)}` : 'guardrail tripped';
      return { health: 'blocked', badge: `${def}Blocked · ${why}`, rankTier: 5, scoreBoost: -300 };
    }
    if (bucket.health === 'exhausted') {
      const rst = bucket.resetInMs !== null ? ` · resets ${formatShortDuration(bucket.resetInMs)}` : '';
      return { health: 'exhausted', badge: `${def}Exhausted · 0%${rst}`, rankTier: 4, scoreBoost: -240 };
    }
    if (bucket.health === 'danger') {
      const rem = bucket.remainingPct !== null ? `${formatPct1(bucket.remainingPct)} left` : 'critical';
      return { health: 'danger', badge: `${def}Critical · ${rem}`, rankTier: 3, scoreBoost: -150 };
    }
    if (bucket.health === 'warn') {
      const rem =
        bucket.remainingPct !== null
          ? `${formatPct1(bucket.remainingPct)} left`
          : bucket.maxProximity !== null
            ? `${formatNumber(bucket.maxProximity, { decimals: 2 })}× cap`
            : 'low';
      return { health: 'warn', badge: `${def}Low · ${rem}`, rankTier: 2, scoreBoost: -40 };
    }
    if (bucket.health === 'stale') {
      return { health: 'stale', badge: `${def}${bucket.windowExpired ? RESET_PASSED_LABEL : bucket.freshnessText}`, rankTier: 1, scoreBoost: 20 };
    }
    if (bucket.isUnmetered || model.noLimit) {
      return { health: 'unmetered', badge: `${def}Unmetered`, rankTier: 0, scoreBoost: 150 + boost };
    }
    const rem =
      bucket.remainingPct !== null
        ? `${formatPct1(bucket.remainingPct)} left`
        : bucket.maxProximity !== null
          ? `${formatNumber(bucket.maxProximity, { decimals: 2 })}× cap`
          : 'Healthy';
    return {
      health: 'ok',
      badge: `${def}${rem}`,
      rankTier: 0,
      scoreBoost: 140 + (bucket.remainingPct !== null ? Math.round(bucket.remainingPct * 0.2) : 10) + boost,
    };
  }
  if (model.noLimit) return { health: 'unmetered', badge: `${def}Unmetered`, rankTier: 0, scoreBoost: 150 + boost };
  if (model.quotaPct !== null) {
    if (model.quotaPct <= 0) return { health: 'exhausted', badge: `${def}Exhausted · 0%`, rankTier: 4, scoreBoost: -240 };
    if (model.quotaPct <= 10) return { health: 'danger', badge: `${def}Critical · ${formatPct1(model.quotaPct)} left`, rankTier: 3, scoreBoost: -150 };
    if (model.quotaPct <= 25) return { health: 'warn', badge: `${def}Low · ${formatPct1(model.quotaPct)} left`, rankTier: 2, scoreBoost: -40 };
    return { health: 'ok', badge: `${def}${formatPct1(model.quotaPct)} left`, rankTier: 0, scoreBoost: 140 + Math.round(model.quotaPct * 0.2) + boost };
  }
  return { health: 'ok', badge: `${def}Ready`, rankTier: 0, scoreBoost: 135 + boost };
}

function pickWorseBucket(
  a: ProjectedBucket | undefined,
  b: ProjectedBucket | undefined,
): ProjectedBucket | undefined {
  if (!a) return b;
  if (!b) return a;
  const ra = HEALTH_RANK[a.health];
  const rb = HEALTH_RANK[b.health];
  if (ra !== rb) return ra < rb ? a : b;
  if (a.remainingPct !== null && b.remainingPct !== null && a.remainingPct !== b.remainingPct) {
    return a.remainingPct < b.remainingPct ? a : b;
  }
  return a;
}

/** Ranks models for `models.omnibox.models`: healthy models strictly ahead of low, exhausted, blocked, and unavailable ones. */
export function rankOmniboxModels(
  snapshot: QuotaSnapshot,
  rawQuery = '',
  onSelectModel?: (modelId: string) => void | Promise<void>,
  readOnly = false,
): readonly RankedOmniboxModel[] {
  const bucketByKey = new Map<string, ProjectedBucket>();
  const bucketByProviderId = new Map<string, ProjectedBucket>();
  const bucketBySlot = new Map<string, ProjectedBucket>();
  for (const b of snapshot.buckets) {
    bucketByKey.set(b.bucketKey, b);
    const idKey = providerBucketIdKey(b.provider, b.bucketId);
    bucketByProviderId.set(idKey, pickWorseBucket(bucketByProviderId.get(idKey), b)!);
    if (b.bucketKey !== b.bucketId) {
      const fullKey = providerBucketIdKey(b.provider, b.bucketKey);
      bucketByProviderId.set(fullKey, pickWorseBucket(bucketByProviderId.get(fullKey), b)!);
    }
    if (b.guardrail) {
      bucketBySlot.set(b.guardrail.slotId, pickWorseBucket(bucketBySlot.get(b.guardrail.slotId), b)!);
    }
  }
  const cleaned = rawQuery.trim().replace(/^\//, '').replace(/^models?\b\s*/i, '').trim().toLowerCase();
  const terms = cleaned ? cleaned.split(/\s+/).filter(Boolean) : [];

  const ranked: RankedOmniboxModel[] = [];
  for (const model of snapshot.models) {
    const keyBucket = model.explicitBucketKey
      ? bucketByKey.get(model.explicitBucketKey)
      : model.bucketId
        ? bucketByProviderId.get(providerBucketIdKey(model.provider, model.bucketId))
        : undefined;
    const slotBucket = model.slotId ? bucketBySlot.get(model.slotId) : undefined;
    if ((keyBucket?.hidden && (!slotBucket || slotBucket.hidden)) || (!keyBucket && slotBucket?.hidden)) {
      continue;
    }
    const bucket =
      pickWorseBucket(
        keyBucket && !keyBucket.hidden ? keyBucket : undefined,
        slotBucket && !slotBucket.hidden ? slotBucket : undefined,
      ) ?? null;
    if (terms.length > 0) {
      const hay = `${model.id} ${model.displayName} ${model.provider} ${model.aliases.join(' ')} ${bucket?.displayName ?? ''}`.toLowerCase();
      if (!terms.every((t) => hay.includes(t))) continue;
    }
    const { health, badge, rankTier, scoreBoost } = modelHealthAndBadge(model, bucket);
    const disabled = readOnly || health === 'unavailable';
    const actionProps: Partial<OmniboxItem> = disabled
      ? {}
      : onSelectModel
        ? { onSelect: () => onSelectModel(model.id) }
        : { commandId: 'models.set_default', args: { model: model.id } };
    const item: OmniboxItem = {
      id: `models.use:${model.id}`,
      label: `/model ${model.id}`,
      description: model.displayName !== model.id ? `${model.displayName} · ${badge}` : badge,
      category: 'Models',
      icon: 'gauge',
      badge: badge.split(' · ')[0] ?? badge,
      keywords: ['model', model.id, model.displayName, model.provider, ...model.aliases],
      door: 'two-way',
      scoreBoost,
      disabled,
      ...actionProps,
    };
    ranked.push({ model, bucket, health, badge, rankTier, scoreBoost, item });
  }

  ranked.sort((a, b) => {
    if (a.rankTier !== b.rankTier) return a.rankTier - b.rankTier;
    if (a.scoreBoost !== b.scoreBoost) return b.scoreBoost - a.scoreBoost;
    if (a.model.isDefault !== b.model.isDefault) return a.model.isDefault ? -1 : 1;
    if (a.model.inConfig !== b.model.inConfig) return a.model.inConfig ? -1 : 1;
    return a.model.displayName.localeCompare(b.model.displayName) || a.model.id.localeCompare(b.model.id);
  });
  return ranked;
}

/** Creates the `models.omnibox.models` `<imp-omnibox>` command & model picker provider (specs/workbench.md §2.3 & §4). */
export function createModelsOmniboxProvider(
  getSnapshot: () => QuotaSnapshot,
  opts?: ModelsOmniboxOptions,
): OmniboxProvider {
  const buildItems = (ctx: OmniboxProviderContext): readonly OmniboxItem[] => {
      if (ctx.signal.aborted) return [];
      const snap = getSnapshot();
      const readOnly = Boolean(opts?.isReadOnly?.());
      const q = ctx.query.trim().toLowerCase();
      const isModelOnly = /^models?(?:\s|$)/.test(q);
      const navItems: OmniboxItem[] = [];
      if (!isModelOnly) {
        const cmds: OmniboxItem[] = [];
        const quotaItem: OmniboxItem = {
          id: 'models.cmd:quota',
          label: '/quota',
          description: `Open shared-slot quota view (${snap.pill.tooltip})`,
          category: 'Navigation',
          icon: 'gauge',
          keywords: ['quota', 'models', 'pools', 'slots', 'limits', 'usage', '429'],
          door: 'read',
          scoreBoost: 90,
          ...(opts?.onOpenQuota
            ? { onSelect: () => opts.onOpenQuota!() }
            : { commandId: 'models.quota.open' }),
        };
        const refreshItem: OmniboxItem = {
          id: 'models.cmd:refresh',
          label: '/refresh',
          description: 'Refresh model catalog and quota telemetry',
          category: 'Models',
          icon: 'refresh-cw',
          keywords: ['refresh', 'quota', 'models', 'reload', 'poll'],
          door: 'two-way',
          scoreBoost: 70,
          ...(opts?.onRefresh
            ? { onSelect: () => opts.onRefresh!() }
            : { commandId: 'models.refresh' }),
        };
        cmds.push(quotaItem);
        const hasGuardrails = (snap.scopes.guardrails ?? 0) > 0 || snap.scopes.sharedSlot > 0;
        if (hasGuardrails || q.startsWith('guardrail')) {
          cmds.push({
            id: 'models.cmd:guardrails',
            label: '/guardrails',
            description: `Open shared-slot guardrails, policy bounds & 5-metric telemetry (${formatNumber(snap.scopes.sharedSlot)} slots)`,
            category: 'Navigation',
            icon: 'gauge',
            keywords: ['guardrails', 'guardrail', 'slots', 'shared', 'ceiling', 'throttle', 'quota'],
            door: 'read',
            scoreBoost: 88,
            ...(opts?.onOpenQuota
              ? { onSelect: () => opts.onOpenQuota!('shared-slot') }
              : { commandId: 'models.guardrails.open' }),
          });
        }
        cmds.push(refreshItem);
        if (ctx.trigger === '?') {
          for (const b of snap.buckets) {
            if (b.hidden || b.scopeCategory !== 'shared-slot') continue;
            const scope: QuotaScopeFilter = 'shared-slot';
            const badge = b.guardrail ? 'Guardrail' : 'Slot';
            const statusTxt = b.remainingPct !== null ? `${formatPct1(b.remainingPct)} left` : b.freshnessText;
            cmds.push({
              id: `models.bucket:${b.bucketKey}`,
              label: b.displayName || b.bucketId,
              description: [
                b.provider,
                statusTxt,
                ...new Set(b.constraintRows.map((c) => c.kindLabel)),
              ]
                .filter(Boolean)
                .join(' · '),
              category: b.guardrail ? 'Guardrails' : 'Quota Pools',
              icon: 'gauge',
              badge,
              keywords: [b.bucketId, b.bucketKey, b.provider, b.displayName, scope, 'quota', 'slot', 'pool'],
              door: 'read',
              scoreBoost: b.severity === 'danger' ? 75 : b.severity === 'warn' ? 65 : 45,
              ...(opts?.onOpenQuota ? { onSelect: () => opts.onOpenQuota!(scope, b.bucketKey || b.bucketId) } : { commandId: 'models.quota.open' }),
            });
          }
        }
        navItems.push(...cmds);
      }
      const modelItems = rankOmniboxModels(snap, q, opts?.onSelectModel, readOnly).map((r) => r.item);
      return isModelOnly ? modelItems : [...modelItems, ...navItems];
  };
  return {
    id: MODELS_OMNIBOX_PROVIDER_ID,
    triggers: ['?', '/'],
    query(ctx: OmniboxProviderContext): readonly OmniboxItem[] | Promise<readonly OmniboxItem[]> {
      if (ctx.signal.aborted) return [];
      const snap = getSnapshot();
      if (snap.models.length === 0 && opts?.waitReady) {
        return opts.waitReady(ctx.signal).then(() => (ctx.signal.aborted ? [] : buildItems(ctx)));
      }
      return buildItems(ctx);
    },
  };
}

export interface QuotaRouteState {
  readonly scope?: QuotaScopeFilter;
  readonly window?: QuotaWindowId;
  readonly metric?: SlotMetricKey;
  readonly series?: SlotPlotSeriesMode;
  readonly slot?: string;
  readonly query?: string;
  readonly pool?: string | null;
  readonly model?: string | null;
}

export function parseQuotaParams(params: Readonly<Record<string, unknown>>): QuotaRouteState {
  const str = (k: string): string | null => {
    const v = params[k];
    return typeof v === 'string' && v.length > 0 ? v : null;
  };
  const rawScope = str('scope');
  const rawTab = str('tab');
  const rawView = str('view');
  const scope: QuotaScopeFilter | undefined =
    rawScope !== null
      ? normalizeScopeFilter(rawScope)
      : rawTab !== null
        ? normalizeScopeFilter(rawTab)
        : rawView === 'guardrails'
          ? 'shared-slot'
          : undefined;
  const rawWin = str('window');
  const rawMetric = str('metric');
  const rawSeries = str('series');
  const rawSlot = str('slot')?.trim() || null;
  const rawStatus = str('status');
  const baseQ = str('q') ?? '';
  const query =
    rawStatus && rawStatus !== 'all' && !/\bstatus:/i.test(baseQ)
      ? `${baseQ ? `${baseQ} ` : ''}status:${rawStatus}`
      : baseQ;
  const pool = str('focus') ?? str('pool');
  const model = str('model');
  return {
    ...(scope !== undefined ? { scope } : {}),
    ...(rawWin !== null ? { window: normalizeWindowId(rawWin) } : {}),
    ...(rawMetric !== null ? { metric: normalizeSlotMetricKey(rawMetric) } : {}),
    ...(rawSeries !== null ? { series: normalizeSlotPlotSeries(rawSeries) } : {}),
    ...(rawSlot ? { slot: rawSlot } : {}),
    ...(query ? { query } : {}),
    ...(pool ? { pool } : {}),
    ...(model ? { model } : {}),
  };
}

function searchParamsToRecord(sp: URLSearchParams): Readonly<Record<string, string>> {
  const obj = Object.create(null) as Record<string, string>;
  for (const [k, v] of sp.entries()) {
    if (isSafeRecordKey(k)) obj[k] = v;
  }
  return obj;
}

export function parseQuotaRoute(urlOrHash: string): QuotaRouteState | null {
  const raw = urlOrHash.trim();
  if (!raw) return null;
  if (raw.startsWith('?') || raw.includes('?view=') || raw.includes('&view=')) {
    const qIdx = raw.indexOf('?');
    const sp = new URLSearchParams(qIdx >= 0 ? raw.slice(qIdx + 1) : raw);
    const v = sp.get('view');
    if (v !== 'quota' && v !== 'guardrails') return null;
    return parseQuotaParams(searchParamsToRecord(sp));
  }
  const clean = raw.startsWith('#') ? raw.slice(1) : raw;
  const qIdx = clean.indexOf('?');
  const path = (qIdx >= 0 ? clean.slice(0, qIdx) : clean).replace(/\/+$/, '');
  if (path !== '/quota' && path !== '/guardrails') return null;
  const sp = new URLSearchParams(qIdx >= 0 ? clean.slice(qIdx + 1) : '');
  const rec = searchParamsToRecord(sp);
  if (path === '/guardrails' && rec['scope'] === undefined && rec['tab'] === undefined) {
    return parseQuotaParams({ ...rec, tab: 'slots' });
  }
  return parseQuotaParams(rec);
}

export function formatQuotaRoute(route: QuotaRouteState): string {
  const params = new URLSearchParams();
  params.set('view', 'quota');
  if (route.scope) params.set('tab', 'slots');
  if (route.window && route.window !== DEFAULT_QUOTA_WINDOW) params.set('window', route.window);
  if (route.metric && route.metric !== DEFAULT_SLOT_PLOT_DIM) params.set('metric', route.metric);
  if (route.series && route.series !== DEFAULT_SLOT_PLOT_SERIES) params.set('series', route.series);
  if (route.slot?.trim()) params.set('slot', route.slot.trim());
  if (route.query?.trim()) params.set('q', route.query.trim());
  if (route.pool) params.set('focus', route.pool);
  if (route.model) params.set('model', route.model);
  return `?${params.toString()}`;
}
