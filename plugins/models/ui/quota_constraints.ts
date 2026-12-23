// Compositional QuotaProfile, QuotaConstraint, CapabilityValue<T>, QuotaSnapshot & reset-epoch burn (specs/workbench.md §§4.2-4.4).

import { MISSING_VALUE, formatNumber, formatPercent, formatSI } from '@imp/core/format';

export const UNAVAILABLE_REASONS = [
  'provider_does_not_report',
  'transcript_omits_429_retries',
  'dynamic_shared_quota_no_static_cap',
  'timing_not_recorded',
  'stale_or_unreachable',
  'no_samples_in_epoch',
  'no_requests',
  'collector_only',
] as const;

export type UnavailableReason = (typeof UNAVAILABLE_REASONS)[number];

export const DERIVATION_KINDS = [
  'uncached_from_total_minus_cache_read',
  'account_fallback_to_local_mine',
  'quota_slope_within_reset_epoch',
  'cache_write_remainder',
] as const;

export type DerivationKind = (typeof DERIVATION_KINDS)[number];

export type CapabilityValue<T> =
  | { readonly origin: 'reported'; readonly value: T; readonly asOfMs: number }
  | {
      readonly origin: 'derived';
      readonly value: T;
      readonly formula: DerivationKind;
      readonly asOfMs: number;
    }
  | { readonly origin: 'unavailable'; readonly reason: UnavailableReason };

export interface ConstraintSourceLink {
  readonly label: string;
  readonly url: string;
}

export interface RateAxis {
  readonly axis: string;
  readonly windowMs: number;
  readonly limit: CapabilityValue<number>;
  readonly remaining: CapabilityValue<number>;
  readonly resetAtMs: CapabilityValue<number>;
}

export interface GuardrailAxisConstraint {
  readonly axis: string;
  readonly localMine: CapabilityValue<number>;
  readonly accountMine: CapabilityValue<number>;
  readonly poolTotal: CapabilityValue<number>;
  readonly share: CapabilityValue<number>;
  readonly limitShare: number | null;
  readonly minFloor: number | null;
}

export interface RollingBudgetConstraint {
  readonly kind: 'rolling_budget';
  readonly id: string;
  readonly label: string;
  readonly windowMs: number;
  readonly unit: string;
  readonly limit: CapabilityValue<number>;
  readonly used: CapabilityValue<number>;
  readonly remaining: CapabilityValue<number>;
  readonly remainingFraction: CapabilityValue<number>;
  readonly resetAtMs: CapabilityValue<number>;
  readonly sharedScopes: readonly string[];
  readonly burnRatePerHour: CapabilityValue<number>;
  readonly etaToExhaustMs: CapabilityValue<number>;
}

export interface RateLimitConstraint {
  readonly kind: 'rate_limit';
  readonly id: string;
  readonly label: string;
  readonly axes: readonly RateAxis[];
  readonly retryAfterMs: number | null;
  readonly burndownMultiplier: number | null;
}

export interface CreditBalanceConstraint {
  readonly kind: 'credit_balance';
  readonly id: string;
  readonly label: string;
  readonly currencyOrUnit: string;
  readonly remaining: CapabilityValue<number>;
  readonly limit: CapabilityValue<number>;
  readonly spendWindow: string | null;
  readonly autoReload: boolean | null;
  readonly expiresAtMs: CapabilityValue<number>;
}

export interface SharedPoolGuardrailConstraint {
  readonly kind: 'shared_pool_guardrail';
  readonly id: string;
  readonly label: string;
  readonly poolId: string;
  readonly windowMs: number;
  readonly requireOverload: boolean;
  readonly endpointOverloaded: boolean;
  readonly volumeFloorMet: boolean;
  readonly wouldTrigger: boolean;
  readonly clampHours: number | null;
  readonly sampleTsMs: number | null;
  readonly completeness: 'complete' | 'local_only' | 'upstream_only';
  readonly upstreamLagMs: number | null;
  readonly overloadErrorRate: number | null;
  readonly axes: readonly GuardrailAxisConstraint[];
  readonly sourceLinks: readonly ConstraintSourceLink[];
}

export interface ProvisionedCapacityConstraint {
  readonly kind: 'provisioned_capacity';
  readonly id: string;
  readonly label: string;
  readonly unit: string;
  readonly provisionedUnits: CapabilityValue<number>;
  readonly utilization: CapabilityValue<number>;
  readonly overflowPolicy: string | null;
}

export interface LocalCapacityConstraint {
  readonly kind: 'local_capacity';
  readonly id: string;
  readonly label: string;
  readonly endpoint: string | null;
  readonly concurrencyLimit: CapabilityValue<number>;
  readonly runningRequests: CapabilityValue<number>;
  readonly queuedRequests: CapabilityValue<number>;
  readonly kvCacheUsage: CapabilityValue<number>;
  readonly prefixCacheHitRate: CapabilityValue<number>;
  readonly vramUsedBytes: CapabilityValue<number>;
  readonly vramTotalBytes: CapabilityValue<number>;
  readonly tokensPerSec: CapabilityValue<number>;
}

export interface UnmeteredConstraint {
  readonly kind: 'unmetered';
  readonly id: string;
  readonly label: string;
  readonly reason: string;
}

export type QuotaConstraint =
  | RollingBudgetConstraint
  | RateLimitConstraint
  | CreditBalanceConstraint
  | SharedPoolGuardrailConstraint
  | ProvisionedCapacityConstraint
  | LocalCapacityConstraint
  | UnmeteredConstraint;

export type QuotaConstraintKind = QuotaConstraint['kind'];

export interface PoolHealthSignals {
  readonly errors429: CapabilityValue<number>;
  readonly latencyP50Ms: CapabilityValue<number>;
  readonly errors429Tracked: boolean;
  readonly cacheHitPct: number | null;
  readonly decodeUtilPct: number | null;
  readonly queueDepth: number | null;
  readonly capacity429Pct1h: number | null;
  readonly userQuota429Count1h: number | null;
  readonly userQuota429Pct1h: number | null;
  readonly overflowPolicy: string | null;
}

export interface QuotaProfileRow {
  readonly bucketKey: string;
  readonly provider: string;
  readonly surface: string;
  readonly bucketId: string;
  readonly displayName: string;
  readonly sharingScope: 'isolated' | 'shared_user' | 'shared_pool' | 'org';
  readonly constraints: readonly QuotaConstraint[];
  readonly staleAfterMs: number;
  readonly updatedMs: number;
  readonly rollupGroup: string | null;
  readonly poolKind: 'model' | 'slot' | 'account' | 'cluster';
  readonly errors429Tracked: boolean;
  readonly circuitOpenUntilMs: number | null;
  readonly healthSignals: PoolHealthSignals | null;
  readonly meta: Readonly<Record<string, unknown>>;
}

export interface QuotaSnapshotInput {
  readonly id?: string | null;
  readonly bucket_key: string;
  readonly constraint_id: string;
  readonly ts_ms: number;
  readonly remaining_fraction?: number | null;
  readonly remaining_units?: number | null;
  readonly limit_units?: number | null;
  readonly reset_at_ms?: number | null;
  readonly local_mine?: number | null;
  readonly account_mine?: number | null;
  readonly pool_total?: number | null;
  readonly errors_429?: number | null;
  readonly latency_p50_ms?: number | null;
}

export interface ProjectedConstraintSubRow {
  readonly id: string;
  readonly label: string;
  readonly valueText: string;
  readonly detailText: string | null;
  readonly unavailableReason: UnavailableReason | null;
  readonly isDerived: boolean;
  readonly derivedLabel: string | null;
  readonly proximityPct: number | null;
  readonly tone: 'neutral' | 'ok' | 'warn' | 'danger';
  /** Populated on `shared_pool_guardrail` axes so UI renders distinct Local / Account / Pool cells. */
  readonly localText?: string;
  readonly accountText?: string;
  readonly poolText?: string;
}

export interface ProjectedConstraintRow {
  readonly id: string;
  readonly kind: QuotaConstraintKind;
  readonly kindLabel: string;
  readonly label: string;
  readonly primaryText: string;
  readonly secondaryText: string | null;
  readonly resetText: string | null;
  readonly resetAtMs: number | null;
  readonly windowExpired: boolean;
  readonly burnPctPerHr: number | null;
  readonly etaHrs: number | null;
  readonly projectedAtResetPct: number | null;
  readonly burnText: string | null;
  readonly etaText: string | null;
  readonly remainingFraction: number | null;
  readonly remainingPct: number | null;
  readonly remainingUnits: number | null;
  readonly limitUnits: number | null;
  readonly unit: string;
  readonly windowLabel: string;
  readonly proximityPct: number | null;
  readonly gaugeFraction: number | null;
  readonly unavailableReason: UnavailableReason | null;
  readonly unavailableText: string | null;
  readonly isDerived: boolean;
  readonly derivedLabel: string | null;
  readonly sharedScopes: readonly string[];
  readonly retryAfterMs: number | null;
  readonly burndownMultiplier: number | null;
  readonly health: 'blocked' | 'exhausted' | 'danger' | 'warn' | 'stale' | 'ok' | 'unmetered';
  readonly tone: 'neutral' | 'ok' | 'warn' | 'danger';
  readonly subRows: readonly ProjectedConstraintSubRow[];
  readonly constraint: QuotaConstraint;
}

const VALID_UNAVAILABLE = new Set<string>(UNAVAILABLE_REASONS);
const VALID_DERIVATIONS = new Set<string>(DERIVATION_KINDS);

export const UNAVAILABLE_REASON_LABELS: Readonly<Record<UnavailableReason, string>> = {
  provider_does_not_report: 'Not reported by provider',
  transcript_omits_429_retries: 'Transcript omits 429 retries',
  dynamic_shared_quota_no_static_cap: 'Dynamic shared quota (no static cap)',
  timing_not_recorded: 'Timing not recorded',
  stale_or_unreachable: 'Stale or unreachable',
  no_samples_in_epoch: 'No samples in epoch',
  no_requests: 'No requests in window',
  collector_only: 'Collector-only telemetry',
};

export const DERIVATION_KIND_LABELS: Readonly<Record<DerivationKind, string>> = {
  uncached_from_total_minus_cache_read: 'Total input − cache read',
  account_fallback_to_local_mine: 'Local fallback (upstream lagging)',
  quota_slope_within_reset_epoch: 'Reset-epoch slope',
  cache_write_remainder: 'Cache write remainder',
};

export const UNMETERED_REASON_LABELS: Readonly<Record<string, string>> = {
  local_hardware: 'Local hardware',
  dynamic_shared_quota: 'Dynamic shared quota',
  internal_unlimited: 'Internal unlimited',
  explicit_unlimited_plan: 'Unlimited plan',
  dedicated_capacity: 'Dedicated capacity',
};

export const CONSTRAINT_KIND_LABELS: Readonly<Record<QuotaConstraintKind, string>> = {
  rolling_budget: 'Rolling budget',
  rate_limit: 'Rate limit',
  credit_balance: 'Credit balance',
  shared_pool_guardrail: 'Shared guardrail',
  provisioned_capacity: 'Provisioned capacity',
  local_capacity: 'Local capacity',
  unmetered: 'Unmetered',
};

const BURN_EPOCH_WINDOW_MS = 3_600_000;
const MIN_BURN_EPOCH_SPAN_MS = 600_000;
const MIN_BURN_EPOCH_DROP_FRAC = 0.01;
const RESET_DISCONTINUITY_MS = 60_000;
const UPWARD_RESET_JUMP_FRAC = 0.05;

function isRec(v: unknown): v is Readonly<Record<string, unknown>> {
  return typeof v === 'object' && v !== null && !Array.isArray(v);
}

function asStr(v: unknown): string | null {
  if (typeof v !== 'string') return null;
  const t = v.trim();
  return t.length > 0 ? t : null;
}

function asNum(v: unknown): number | null {
  return typeof v === 'number' && Number.isFinite(v) ? v : null;
}

function asNonNeg(v: unknown): number | null {
  const n = asNum(v);
  return n !== null && n >= 0 ? n : null;
}

function asUnitFrac(v: unknown): number | null {
  const n = asNum(v);
  if (n === null) return null;
  return Math.max(0, Math.min(1, n));
}

function asPosTs(v: unknown): number | null {
  const n = asNum(v);
  return n !== null && n > 0 ? Math.trunc(n) : null;
}

function asBool(v: unknown): boolean | null {
  return typeof v === 'boolean' ? v : null;
}

function safeHttpUrl(v: unknown): string | null {
  const s = asStr(v);
  if (s === null) return null;
  try {
    const u = new URL(s);
    return u.protocol === 'https:' || u.protocol === 'http:' ? u.toString() : null;
  } catch {
    return null;
  }
}

export function capUnavailable<T>(
  reason: UnavailableReason = 'provider_does_not_report',
): CapabilityValue<T> {
  return { origin: 'unavailable', reason };
}

export function capReported<T>(value: T, asOfMs: number): CapabilityValue<T> {
  return { origin: 'reported', value, asOfMs };
}

export function capDerived<T>(
  value: T,
  formula: DerivationKind,
  asOfMs: number,
): CapabilityValue<T> {
  return { origin: 'derived', value, formula, asOfMs };
}

export function capValue<T>(cv: CapabilityValue<T>): T | null {
  return cv.origin === 'unavailable' ? null : cv.value;
}

export function capUnavailableReason<T>(cv: CapabilityValue<T>): UnavailableReason | null {
  return cv.origin === 'unavailable' ? cv.reason : null;
}

export function capDerivation<T>(cv: CapabilityValue<T>): DerivationKind | null {
  return cv.origin === 'derived' ? cv.formula : null;
}

export function formatUnavailableReason(reason: UnavailableReason): string {
  return UNAVAILABLE_REASON_LABELS[reason];
}

export function formatCapabilityText<T>(
  cv: CapabilityValue<T>,
  render: (value: T) => string,
  includeReason = true,
): string {
  if (cv.origin === 'unavailable') {
    return includeReason ? `N/A · ${UNAVAILABLE_REASON_LABELS[cv.reason]}` : 'N/A';
  }
  return render(cv.value);
}

export function parseCapabilityNumber(
  raw: unknown,
  defaultReason: UnavailableReason = 'provider_does_not_report',
): CapabilityValue<number> {
  if (!isRec(raw)) return capUnavailable(defaultReason);
  const origin = asStr(raw['origin']);
  if (origin === 'reported') {
    const value = asNum(raw['value']);
    if (value === null) return capUnavailable(defaultReason);
    return { origin: 'reported', value, asOfMs: asPosTs(raw['as_of_ms']) ?? 0 };
  }
  if (origin === 'derived') {
    const value = asNum(raw['value']);
    const formula = asStr(raw['formula']);
    if (value === null || formula === null || !VALID_DERIVATIONS.has(formula)) {
      return capUnavailable(defaultReason);
    }
    return {
      origin: 'derived',
      value,
      formula: formula as DerivationKind,
      asOfMs: asPosTs(raw['as_of_ms']) ?? 0,
    };
  }
  if (origin === 'unavailable') {
    const reason = asStr(raw['reason']);
    if (reason !== null && VALID_UNAVAILABLE.has(reason)) {
      return { origin: 'unavailable', reason: reason as UnavailableReason };
    }
  }
  return capUnavailable(defaultReason);
}

function scalarToCap(
  raw: unknown,
  asOfMs: number,
  defaultReason: UnavailableReason = 'provider_does_not_report',
  scale = 1,
): CapabilityValue<number> {
  const num = asNum(raw);
  if (num !== null) return capReported(num * scale, asOfMs);
  return capUnavailable(defaultReason);
}

function posTsToCap(
  raw: unknown,
  asOfMs: number,
  defaultReason: UnavailableReason = 'provider_does_not_report',
): CapabilityValue<number> {
  const ts = asPosTs(raw);
  if (ts !== null) return capReported(ts, asOfMs);
  return capUnavailable(defaultReason);
}

function parseSourceLinks(raw: unknown): readonly ConstraintSourceLink[] {
  if (!Array.isArray(raw)) return [];
  const out: ConstraintSourceLink[] = [];
  for (const item of raw) {
    if (!isRec(item)) continue;
    const label = asStr(item['label']);
    const url = safeHttpUrl(item['url']);
    if (label !== null && url !== null) out.push({ label, url });
  }
  return out;
}

/**
 * Parses a canonical `QuotaConstraint` JSON value (matching `impromptu_turn::quota_contract::QuotaConstraint`
 * 1:1 on `kind`, field names, and `CapabilityValue<T>` wire encoding).
 */
export function parseQuotaConstraint(
  raw: unknown,
  asOfMs = 0,
  profileMeta?: Readonly<Record<string, unknown>>,
): QuotaConstraint | null {
  if (!isRec(raw)) return null;
  const kind = asStr(raw['kind']);
  const id = asStr(raw['id']);
  if (kind === null || id === null) return null;
  const label = asStr(raw['label']) ?? id;

  switch (kind) {
    case 'rolling_budget': {
      const windowMs = Math.trunc(asNonNeg(raw['window_ms']) ?? 0);
      const unit = asStr(raw['unit']) ?? 'fraction';
      const sharedScopes = Array.isArray(raw['scopes_sharing_cap'])
        ? raw['scopes_sharing_cap']
            .map((v) => asStr(v))
            .filter((v): v is string => v !== null)
        : [];
      const limit = scalarToCap(raw['limit_units'], asOfMs);
      const remaining = scalarToCap(raw['remaining_units'], asOfMs);
      const limV = capValue(limit);
      const remV = capValue(remaining);
      const explicitUsed = asNonNeg(raw['used_units']);
      const used: CapabilityValue<number> =
        explicitUsed !== null
          ? capReported(explicitUsed, asOfMs)
          : limV !== null && remV !== null && limV >= 0
            ? capReported(Math.max(0, limV - remV), asOfMs)
            : capUnavailable('provider_does_not_report');
      const remFracNum = asUnitFrac(raw['remaining_fraction']);
      const remainingFraction: CapabilityValue<number> =
        remFracNum !== null
          ? capReported(remFracNum, asOfMs)
          : limV !== null && limV > 0 && remV !== null
            ? capReported(Math.max(0, Math.min(1, remV / limV)), asOfMs)
            : capUnavailable('provider_does_not_report');
      const burnPct = asNonNeg(raw['burn_pct_per_hr']);
      const burnRatePerHour: CapabilityValue<number> =
        burnPct !== null
          ? capDerived(burnPct / 100, 'quota_slope_within_reset_epoch', asOfMs)
          : capUnavailable('no_samples_in_epoch');
      const etaMs = asNonNeg(raw['eta_to_exhaust_ms']);
      const etaToExhaustMs: CapabilityValue<number> =
        etaMs !== null ? capReported(Math.trunc(etaMs), asOfMs) : capUnavailable('no_samples_in_epoch');
      return {
        kind: 'rolling_budget',
        id,
        label,
        windowMs,
        unit,
        limit,
        used,
        remaining,
        remainingFraction,
        resetAtMs: posTsToCap(raw['reset_at_ms'], asOfMs),
        sharedScopes,
        burnRatePerHour,
        etaToExhaustMs,
      };
    }
    case 'rate_limit': {
      const constraintWindowMs = Math.trunc(asNonNeg(raw['window_ms']) ?? 60_000);
      const axes: RateAxis[] = [];
      let maxMultiplier: number | null = null;
      if (Array.isArray(raw['axes'])) {
        for (const item of raw['axes']) {
          if (!isRec(item)) continue;
          const unit = asStr(item['unit']);
          if (unit === null) continue;
          const mult = asNonNeg(item['burndown_multiplier']);
          if (mult !== null && mult > 0 && (maxMultiplier === null || mult > maxMultiplier)) {
            maxMultiplier = mult;
          }
          axes.push({
            axis: unit,
            windowMs: constraintWindowMs,
            limit: scalarToCap(item['limit'], asOfMs),
            remaining: scalarToCap(item['remaining'], asOfMs),
            resetAtMs: posTsToCap(item['reset_at_ms'], asOfMs, 'no_samples_in_epoch'),
          });
        }
      }
      const retry = asNonNeg(raw['retry_after_ms']);
      return {
        kind: 'rate_limit',
        id,
        label,
        axes,
        retryAfterMs: retry !== null ? Math.trunc(retry) : null,
        burndownMultiplier: maxMultiplier,
      };
    }
    case 'credit_balance': {
      const spendWinMs = asNonNeg(raw['spend_window_ms']);
      return {
        kind: 'credit_balance',
        id,
        label,
        currencyOrUnit: asStr(raw['unit']) ?? 'USD',
        remaining: scalarToCap(raw['remaining'], asOfMs),
        limit: scalarToCap(raw['limit'], asOfMs),
        spendWindow: spendWinMs !== null && spendWinMs > 0 ? formatWindowMs(spendWinMs) : null,
        autoReload: asBool(profileMeta?.['auto_reload']),
        expiresAtMs: posTsToCap(raw['reset_at_ms'], asOfMs, 'no_samples_in_epoch'),
      };
    }
    case 'shared_pool_guardrail': {
      const sampleTs = asPosTs(raw['sample_ts_ms']) ?? asOfMs;
      const axes: GuardrailAxisConstraint[] = [];
      if (Array.isArray(raw['axes'])) {
        for (const item of raw['axes']) {
          if (!isRec(item)) continue;
          const axis = asStr(item['axis']);
          if (axis === null) continue;
          const lim = asNonNeg(item['limit_share']);
          axes.push({
            axis,
            localMine: parseCapabilityNumber(item['local_mine']),
            accountMine: parseCapabilityNumber(item['account_mine']),
            poolTotal: parseCapabilityNumber(item['pool_total']),
            share: parseCapabilityNumber(item['share']),
            limitShare: lim !== null ? Math.min(1, lim) : null,
            minFloor: asNonNeg(item['min_floor']),
          });
        }
      }
      const links = parseSourceLinks(profileMeta?.['sourceLinks'] ?? profileMeta?.['source_links']);
      return {
        kind: 'shared_pool_guardrail',
        id,
        label,
        poolId: asStr(profileMeta?.['slotId'] ?? profileMeta?.['slot_id']) ?? id,
        windowMs: Math.trunc(asNonNeg(raw['window_ms']) ?? 300_000),
        requireOverload: asBool(raw['require_overload']) ?? true,
        endpointOverloaded: asBool(raw['endpoint_overloaded']) ?? false,
        volumeFloorMet: asBool(raw['volume_floor_met']) ?? false,
        wouldTrigger: asBool(raw['would_trigger']) ?? false,
        clampHours: asNonNeg(raw['clamp_hours']),
        sampleTsMs: sampleTs > 0 ? sampleTs : null,
        completeness:
          raw['completeness'] === 'complete' ||
          raw['completeness'] === 'upstream_only' ||
          raw['completeness'] === 'local_only'
            ? raw['completeness']
            : 'local_only',
        upstreamLagMs: asNonNeg(raw['upstream_lag_ms']),
        overloadErrorRate: asNonNeg(raw['overload_error_rate']),
        axes,
        sourceLinks: links,
      };
    }
    case 'provisioned_capacity':
      return {
        kind: 'provisioned_capacity',
        id,
        label,
        unit: asStr(raw['unit_name']) ?? 'PTU',
        provisionedUnits: scalarToCap(raw['allocated_units'], asOfMs),
        utilization: scalarToCap(raw['utilization_pct'], asOfMs, 'provider_does_not_report', 0.01),
        overflowPolicy: asStr(raw['overflow_policy']),
      };
    case 'local_capacity': {
      const unreachable = profileMeta?.['unreachable'] === true;
      const missReason: UnavailableReason = unreachable
        ? 'stale_or_unreachable'
        : 'provider_does_not_report';
      return {
        kind: 'local_capacity',
        id,
        label,
        endpoint: asStr(profileMeta?.['endpoint']),
        concurrencyLimit: scalarToCap(raw['concurrency_limit'], asOfMs, missReason),
        runningRequests: scalarToCap(raw['running_requests'], asOfMs, missReason),
        queuedRequests: scalarToCap(raw['queue_depth'], asOfMs, missReason),
        kvCacheUsage: scalarToCap(raw['kv_cache_util_pct'], asOfMs, missReason, 0.01),
        prefixCacheHitRate: scalarToCap(raw['prefix_cache_hit_pct'], asOfMs, missReason, 0.01),
        vramUsedBytes: scalarToCap(raw['loaded_vram_bytes'], asOfMs, missReason),
        vramTotalBytes: scalarToCap(profileMeta?.['vram_total_bytes'], asOfMs, missReason),
        tokensPerSec: scalarToCap(raw['decode_tok_per_s'], asOfMs, missReason),
      };
    }
    case 'unmetered': {
      const code = asStr(raw['reason']) ?? 'explicit_unlimited_plan';
      return {
        kind: 'unmetered',
        id,
        label,
        reason: UNMETERED_REASON_LABELS[code] ?? code,
      };
    }
    default:
      return null;
  }
}

export function parsePoolHealthSignals(raw: unknown): PoolHealthSignals | null {
  if (!isRec(raw)) return null;
  const errors429Tracked = asBool(raw['errors_429_tracked']) ?? false;
  return {
    errors429: parseCapabilityNumber(raw['errors_429']),
    latencyP50Ms: parseCapabilityNumber(raw['latency_p50_ms']),
    errors429Tracked,
    cacheHitPct: asNonNeg(raw['cache_hit_pct']),
    decodeUtilPct: asNonNeg(raw['decode_util_pct']),
    queueDepth: asNonNeg(raw['queue_depth']),
    capacity429Pct1h: asNonNeg(raw['capacity_429_pct_1h']),
    userQuota429Count1h: asNonNeg(raw['user_quota_429_count_1h']),
    userQuota429Pct1h: asNonNeg(raw['user_quota_429_pct_1h']),
    overflowPolicy: asStr(raw['overflow_policy']),
  };
}

export function unwrapPayloadRecord(
  raw: Readonly<Record<string, unknown>>,
): Readonly<Record<string, unknown>> {
  const fields = isRec(raw['fields']) ? raw['fields'] : raw;
  const payload = fields['payload'];
  if (typeof payload === 'string' && payload.length > 0) {
    try {
      const parsed: unknown = JSON.parse(payload);
      if (isRec(parsed)) return parsed;
    } catch {
      return fields;
    }
  } else if (isRec(payload)) {
    return payload;
  }
  return fields;
}

export function parseQuotaProfileRow(
  raw: Readonly<Record<string, unknown>>,
  defaultStaleAfterMs = 900_000,
): QuotaProfileRow | null {
  const r = unwrapPayloadRecord(raw);
  const bucketKey = asStr(r['bucket_key']);
  if (bucketKey === null) return null;
  const provider = asStr(r['provider']) ?? (bucketKey.split(':')[0] ?? 'unknown');
  const bucketId = asStr(r['bucket_id']) ?? bucketKey;
  const surface = asStr(r['surface']) ?? '';
  const displayName = asStr(r['display_name']) ?? bucketId;
  const updatedMs = asPosTs(r['updated_ms']) ?? 0;
  const scopeRaw = asStr(r['sharing_scope']);
  const sharingScope: 'isolated' | 'shared_user' | 'shared_pool' | 'org' =
    scopeRaw === 'shared_user' ||
    scopeRaw === 'shared_pool' ||
    scopeRaw === 'org' ||
    scopeRaw === 'isolated'
      ? scopeRaw
      : 'isolated';
  const metaRaw = r['meta'];
  let meta: Readonly<Record<string, unknown>> = {};
  if (isRec(metaRaw)) {
    meta = metaRaw;
  } else if (typeof metaRaw === 'string' && metaRaw.length > 0) {
    try {
      const parsed: unknown = JSON.parse(metaRaw);
      if (isRec(parsed)) meta = parsed;
    } catch {
      meta = {};
    }
  }
  const constraints: QuotaConstraint[] = [];
  if (Array.isArray(r['constraints'])) {
    for (const item of r['constraints']) {
      const parsed = parseQuotaConstraint(item, updatedMs, meta);
      if (parsed !== null) constraints.push(parsed);
    }
  }
  const poolRaw = asStr(r['pool_kind']) ?? asStr(meta['pool_kind']);
  const hasGuardrail = constraints.some((c) => c.kind === 'shared_pool_guardrail');
  const poolKind: 'model' | 'slot' | 'account' | 'cluster' =
    poolRaw === 'slot' || hasGuardrail
      ? 'slot'
      : poolRaw === 'account' || poolRaw === 'cluster'
        ? poolRaw
        : 'model';
  const healthSignals = parsePoolHealthSignals(r['health_signals']);
  const errors429Tracked =
    asBool(r['errors_429_tracked']) ??
    healthSignals?.errors429Tracked ??
    asBool(meta['errors_429_tracked']) ??
    false;
  const staleRaw = asNonNeg(r['stale_after_ms']) ?? asNonNeg(meta['stale_after_ms']);
  const staleAfterMs =
    staleRaw !== null && staleRaw > 0
      ? Math.max(5_000, Math.min(7 * 86_400_000, Math.trunc(staleRaw)))
      : defaultStaleAfterMs;
  const circuitOpenUntilMs =
    asPosTs(r['circuit_open_until_ms']) ?? asPosTs(meta['circuit_open_until_ms']);
  return {
    bucketKey,
    provider,
    surface,
    bucketId,
    displayName,
    sharingScope,
    constraints,
    staleAfterMs,
    updatedMs: asPosTs(r['updated_ms']) ?? 0,
    rollupGroup: asStr(r['rollup_group']),
    poolKind,
    errors429Tracked,
    circuitOpenUntilMs,
    healthSignals,
    meta,
  };
}

export function parseQuotaSnapshotRow(
  raw: Readonly<Record<string, unknown>>,
): QuotaSnapshotInput | null {
  const r = unwrapPayloadRecord(raw);
  const bucketKey = asStr(r['bucket_key']);
  const tsMs = asPosTs(r['ts_ms']);
  if (bucketKey === null || tsMs === null) return null;
  const constraintId = asStr(r['constraint_id']) ?? 'primary';
  return {
    id: asStr(r['id']),
    bucket_key: bucketKey,
    constraint_id: constraintId,
    ts_ms: tsMs,
    remaining_fraction: asUnitFrac(r['remaining_fraction']),
    remaining_units: asNonNeg(r['remaining_units']),
    limit_units: asNonNeg(r['limit_units']),
    reset_at_ms: asPosTs(r['reset_at_ms']),
    local_mine: asNonNeg(r['local_mine']),
    account_mine: asNonNeg(r['account_mine']),
    pool_total: asNonNeg(r['pool_total']),
    errors_429: asNonNeg(r['errors_429']),
    latency_p50_ms: asNonNeg(r['latency_p50_ms']),
  };
}

/** Extract all bound quota bucket keys on a model row (`effective_bucket_keys[]` + primary `quota_bucket`). */
export function extractModelBucketKeys(
  raw: Readonly<Record<string, unknown>>,
  meta?: Readonly<Record<string, unknown>>,
): readonly string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  const push = (v: unknown): void => {
    const s = asStr(v);
    if (s !== null && !seen.has(s)) {
      seen.add(s);
      out.push(s);
    }
  };
  push(raw['quota_bucket']);
  push(raw['bucket_key']);
  for (const list of [raw['effective_bucket_keys'], meta?.['effective_bucket_keys']]) {
    if (Array.isArray(list)) {
      for (const item of list) push(item);
    }
  }
  return out;
}

export function formatWindowMs(ms: number): string {
  if (!Number.isFinite(ms) || ms <= 0) return '';
  if (ms < 60_000) return `${Math.max(1, Math.round(ms / 1_000))}s`;
  if (ms < 3_600_000) return `${Math.round(ms / 60_000)}m`;
  if (ms < 86_400_000 || ms % 86_400_000 !== 0) {
    const hrs = ms / 3_600_000;
    return Number.isInteger(hrs) ? `${hrs}h` : `${hrs.toFixed(1)}h`;
  }
  return `${Math.round(ms / 86_400_000)}d`;
}

function formatCompactDur(ms: number): string {
  if (!Number.isFinite(ms) || ms <= 0) return '0m';
  const totalSec = Math.round(ms / 1_000);
  if (totalSec < 60) return `${Math.max(1, totalSec)}s`;
  const totalMin = Math.round(ms / 60_000);
  if (totalMin < 60) return `${totalMin}m`;
  const hrs = Math.floor(totalMin / 60);
  const mins = totalMin % 60;
  if (hrs < 24) return mins > 0 ? `${hrs}h ${mins}m` : `${hrs}h`;
  const days = Math.floor(hrs / 24);
  const remHrs = hrs % 24;
  return remHrs > 0 ? `${days}d ${remHrs}h` : `${days}d`;
}

function formatBytesGiB(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) return MISSING_VALUE;
  const gib = bytes / (1024 * 1024 * 1024);
  if (gib >= 1) return `${gib >= 10 ? gib.toFixed(1) : gib.toFixed(2)} GiB`;
  const mib = bytes / (1024 * 1024);
  return `${Math.round(mib)} MiB`;
}

function formatAxisLabel(axis: string): string {
  switch (axis) {
    case 'rpm':
      return 'RPM';
    case 'rpd':
      return 'RPD';
    case 'tpm':
      return 'TPM';
    case 'itpm':
      return 'Input TPM';
    case 'otpm':
      return 'Output TPM';
    case 'qps':
      return 'QPS';
    case 'input_tps':
      return 'Input tok/s';
    case 'uncached_input_tps':
      return 'Uncached in tok/s';
    case 'output_tps':
      return 'Output tok/s';
    default:
      return axis;
  }
}

function formatGuardrailRate(axis: string, value: number): string {
  if (axis === 'qps') {
    return value >= 10 ? `${value.toFixed(1)}/s` : `${value.toFixed(2)}/s`;
  }
  return `${formatSI(value)}/s`;
}

function formatPct(pct: number): string {
  return formatPercent(pct / 100, { decimals: pct > 0 && pct < 10 ? 1 : 0 });
}

/**
 * Reset-epoch-aware 1h burn rate (% per hour) for a single constraint's snapshots.
 * Splits epochs on both `reset_at_ms` shifts (>60s) and upward `remaining_fraction` jumps (>5pp),
 * so a mid-window reset never produces a bogus negative or across-reset slope.
 */
export function computeConstraintResetEpochBurn(
  snapshots: readonly QuotaSnapshotInput[],
  constraintId: string,
  currentRemainingFraction: number | null,
  currentResetAtMs: number | null,
  nowMs: number,
): number | null {
  const cutoff = nowMs - BURN_EPOCH_WINDOW_MS;
  const pts: Array<{ ts: number; rem: number; reset: number | null }> = [];
  for (const s of snapshots) {
    if (s.constraint_id !== constraintId) continue;
    const rem = s.remaining_fraction ?? null;
    if (rem === null || !Number.isFinite(rem)) continue;
    if (s.ts_ms < cutoff || s.ts_ms > nowMs + 60_000) continue;
    pts.push({ ts: s.ts_ms, rem: Math.max(0, Math.min(1, rem)), reset: s.reset_at_ms ?? null });
  }
  if (currentRemainingFraction !== null && Number.isFinite(currentRemainingFraction)) {
    pts.push({
      ts: nowMs,
      rem: Math.max(0, Math.min(1, currentRemainingFraction)),
      reset: currentResetAtMs,
    });
  }
  if (pts.length < 2) return null;
  pts.sort((a, b) => a.ts - b.ts);

  // Walk backward from the latest point to find the start of the active reset epoch.
  let startIdx = 0;
  for (let i = pts.length - 1; i > 0; i--) {
    const cur = pts[i]!;
    const prev = pts[i - 1]!;
    const resetShifted =
      cur.reset !== null &&
      prev.reset !== null &&
      Math.abs(cur.reset - prev.reset) > RESET_DISCONTINUITY_MS;
    const jumpedUp = cur.rem - prev.rem > UPWARD_RESET_JUMP_FRAC;
    if (resetShifted || jumpedUp) {
      startIdx = i;
      break;
    }
  }
  const first = pts[startIdx]!;
  const last = pts[pts.length - 1]!;
  const dtMs = last.ts - first.ts;
  if (dtMs < MIN_BURN_EPOCH_SPAN_MS) return null;
  const drop = first.rem - last.rem;
  if (drop < MIN_BURN_EPOCH_DROP_FRAC) return null;
  const pctPerHr = (drop * 100) / (dtMs / BURN_EPOCH_WINDOW_MS);
  return Number.isFinite(pctPerHr) && pctPerHr > 0 ? Math.round(pctPerHr * 100) / 100 : null;
}

export function hasConstraintKind(
  constraints: readonly QuotaConstraint[],
  kind: QuotaConstraintKind,
): boolean {
  return constraints.some((c) => c.kind === kind);
}

export function isUnmeteredOnlyProfile(constraints: readonly QuotaConstraint[]): boolean {
  return constraints.length > 0 && constraints.every((c) => c.kind === 'unmetered');
}

export function findSharedGuardrailConstraint(
  constraints: readonly QuotaConstraint[],
): SharedPoolGuardrailConstraint | null {
  for (const c of constraints) {
    if (c.kind === 'shared_pool_guardrail') return c;
  }
  return null;
}

function proximityTone(pct: number | null): 'neutral' | 'ok' | 'warn' | 'danger' {
  if (pct === null) return 'neutral';
  if (pct >= 90) return 'danger';
  if (pct >= 75) return 'warn';
  return 'ok';
}

function firstUnavailable(
  ...cvs: readonly CapabilityValue<number>[]
): UnavailableReason | null {
  for (const cv of cvs) {
    if (cv.origin === 'unavailable') return cv.reason;
  }
  return null;
}

function firstDerived(...cvs: readonly CapabilityValue<number>[]): DerivationKind | null {
  for (const cv of cvs) {
    if (cv.origin === 'derived') return cv.formula;
  }
  return null;
}

function projectRollingBudget(
  c: RollingBudgetConstraint,
  snapshots: readonly QuotaSnapshotInput[],
  nowMs: number,
  isStale: boolean,
): ProjectedConstraintRow {
  const rawRemFrac = capValue(c.remainingFraction);
  const rawRem = capValue(c.remaining);
  const lim = capValue(c.limit);
  const used = capValue(c.used);
  const effRemFrac =
    rawRemFrac !== null
      ? Math.max(0, Math.min(1, rawRemFrac))
      : rawRem !== null && lim !== null && lim > 0
        ? Math.max(0, Math.min(1, rawRem / lim))
        : used !== null && lim !== null && lim > 0
          ? Math.max(0, Math.min(1, (lim - used) / lim))
          : null;
  const resetAtMs = capValue(c.resetAtMs);
  const windowExpired = resetAtMs !== null && resetAtMs <= nowMs;
  const remFrac = windowExpired ? null : effRemFrac;
  const remPct = remFrac !== null ? Math.round(remFrac * 10_000) / 100 : null;
  const remUnits =
    windowExpired
      ? null
      : rawRem !== null
        ? rawRem
        : remFrac !== null && lim !== null
          ? remFrac * lim
          : null;
  const resetInMs = resetAtMs !== null && resetAtMs > nowMs ? resetAtMs - nowMs : null;
  const resetHrs = resetInMs !== null ? resetInMs / 3_600_000 : null;

  // Prefer server-computed reset-epoch burn rate (including 0.0%/h idle slope), falling back to local snapshots only when omitted.
  const serverBurnFrac = capValue(c.burnRatePerHour);
  const burnPctPerHr = windowExpired
    ? null
    : serverBurnFrac !== null
      ? Math.round(serverBurnFrac * 10_000) / 100
      : computeConstraintResetEpochBurn(snapshots, c.id, remFrac, resetAtMs, nowMs);
  const serverEtaMs = capValue(c.etaToExhaustMs);
  const etaHrs =
    windowExpired
      ? null
      : serverEtaMs !== null && serverEtaMs >= 0
        ? Math.round((serverEtaMs / 3_600_000) * 100) / 100
        : remPct !== null && burnPctPerHr !== null && burnPctPerHr > 0
          ? Math.round((remPct / burnPctPerHr) * 100) / 100
          : null;
  const projectedAtResetPct =
    remPct !== null && burnPctPerHr !== null && resetHrs !== null
      ? Math.round(Math.max(0, remPct - burnPctPerHr * resetHrs) * 10) / 10
      : null;

  const unavailableReason =
    effRemFrac === null && rawRem === null && used === null
      ? firstUnavailable(c.remainingFraction, c.remaining, c.limit)
      : null;
  const derived = firstDerived(c.remainingFraction, c.remaining, c.burnRatePerHour);

  const proximityPct =
    used !== null && lim !== null && lim > 0
      ? Math.round(Math.max(0, (used / lim) * 100) * 10) / 10
      : remPct !== null
        ? Math.round(Math.max(0, 100 - remPct) * 10) / 10
        : null;
  const gaugeFraction =
    proximityPct !== null ? Math.max(0, Math.min(1, proximityPct / 100)) : null;

  let primaryText: string;
  if (windowExpired) {
    primaryText = 'Reset passed · awaiting refresh';
  } else if (remPct !== null) {
    primaryText = `${formatPct(remPct)} remaining`;
  } else if (remUnits !== null) {
    primaryText = `${formatSI(remUnits)} ${c.unit} remaining`;
  } else if (used !== null && c.unit !== 'fraction') {
    primaryText = `${formatSI(used)} ${c.unit} used`;
  } else if (unavailableReason !== null) {
    primaryText = `N/A · ${formatUnavailableReason(unavailableReason)}`;
  } else {
    primaryText = 'N/A';
  }

  const secondaryParts: string[] = [];
  const winLabel = formatWindowMs(c.windowMs);
  if (winLabel.length > 0) secondaryParts.push(`${winLabel} window`);
  if (!windowExpired && remUnits !== null && lim !== null && c.unit !== 'fraction') {
    secondaryParts.push(`${formatSI(remUnits)} / ${formatSI(lim)} ${c.unit}`);
  } else if (lim !== null && c.unit !== 'fraction') {
    secondaryParts.push(`${formatSI(lim)} ${c.unit} cap`);
  }
  if (c.sharedScopes.length > 0) {
    secondaryParts.push(`shared: ${c.sharedScopes.join(', ')}`);
  }

  const resetText = windowExpired
    ? 'Reset passed · awaiting refresh'
    : resetInMs !== null
      ? `Resets in ${formatCompactDur(resetInMs)}`
      : c.resetAtMs.origin === 'unavailable' && c.resetAtMs.reason !== 'no_samples_in_epoch'
        ? null
        : null;
  const burnText =
    burnPctPerHr !== null ? `${burnPctPerHr.toFixed(1)}%/h burn` : null;
  const etaText =
    etaHrs !== null ? `~${formatCompactDur(etaHrs * 3_600_000)} to empty` : null;

  let health: ProjectedConstraintRow['health'] = 'ok';
  if (windowExpired) {
    health = 'stale';
  } else if (remPct !== null && remPct <= 0) {
    health = 'exhausted';
  } else if (
    (remPct !== null && remPct <= 10) ||
    (remPct !== null &&
      remPct <= 25 &&
      resetHrs !== null &&
      resetHrs >= 0.25 &&
      etaHrs !== null &&
      etaHrs <= Math.min(1, 0.5 * resetHrs))
  ) {
    health = 'danger';
  } else if (
    (remPct !== null && remPct <= 25) ||
    (resetHrs !== null &&
      resetHrs >= 0.25 &&
      burnPctPerHr !== null &&
      burnPctPerHr >= 2 &&
      projectedAtResetPct !== null &&
      projectedAtResetPct < 5)
  ) {
    health = 'warn';
  } else if (isStale) {
    health = 'stale';
  }

  const tone: ProjectedConstraintRow['tone'] =
    health === 'exhausted' || health === 'danger'
      ? 'danger'
      : health === 'warn' || health === 'stale'
        ? 'warn'
        : unavailableReason !== null
          ? 'neutral'
          : 'ok';

  return {
    id: c.id,
    kind: c.kind,
    kindLabel: CONSTRAINT_KIND_LABELS[c.kind],
    label: c.label,
    primaryText,
    secondaryText: secondaryParts.length > 0 ? secondaryParts.join(' · ') : null,
    resetText,
    resetAtMs,
    windowExpired,
    burnPctPerHr,
    etaHrs,
    projectedAtResetPct,
    burnText,
    etaText,
    remainingFraction: remFrac,
    remainingPct: remPct,
    remainingUnits: remUnits,
    limitUnits: lim,
    unit: c.unit,
    windowLabel: winLabel,
    proximityPct,
    gaugeFraction,
    unavailableReason,
    unavailableText: unavailableReason !== null ? formatUnavailableReason(unavailableReason) : null,
    isDerived: derived !== null,
    derivedLabel: derived !== null ? DERIVATION_KIND_LABELS[derived] : null,
    sharedScopes: c.sharedScopes,
    retryAfterMs: null,
    burndownMultiplier: null,
    health,
    tone,
    subRows: [],
    constraint: c,
  };
}

function projectRateLimit(
  c: RateLimitConstraint,
  nowMs: number,
  isStale: boolean,
): ProjectedConstraintRow {
  const subRows: ProjectedConstraintSubRow[] = [];
  let maxProx: number | null = null;
  let minRemPct: number | null = null;
  let anyBlocked = (c.retryAfterMs ?? 0) > 0;
  let anyReported = false;
  let firstReason: UnavailableReason | null = null;
  let earliestReset: number | null = null;

  for (const ax of c.axes) {
    const lim = capValue(ax.limit);
    const rem = capValue(ax.remaining);
    const reset = capValue(ax.resetAtMs);
    const expired = reset !== null && reset <= nowMs;
    if (reset !== null && reset > nowMs && (earliestReset === null || reset < earliestReset)) {
      earliestReset = reset;
    }
    let prox: number | null = null;
    let valueText: string;
    const detailParts: string[] = [];
    const win = formatWindowMs(ax.windowMs);
    if (win.length > 0) detailParts.push(`per ${win}`);
    let unavail: UnavailableReason | null = null;
    if (lim !== null && lim > 0 && rem !== null && !expired) {
      anyReported = true;
      const clampedRem = Math.max(0, Math.min(lim, rem));
      const remPct = (clampedRem / lim) * 100;
      prox = Math.round(Math.max(0, 100 - remPct) * 10) / 10;
      if (maxProx === null || prox > maxProx) maxProx = prox;
      if (minRemPct === null || remPct < minRemPct) minRemPct = remPct;
      if (clampedRem <= 0) anyBlocked = true;
      valueText = `${formatSI(clampedRem)} / ${formatSI(lim)} left`;
      if (reset !== null && reset > nowMs) {
        detailParts.push(`resets in ${formatCompactDur(reset - nowMs)}`);
      }
    } else if (lim !== null && lim > 0) {
      anyReported = true;
      valueText = `${formatSI(lim)} limit`;
      if (ax.remaining.origin === 'unavailable') {
        detailParts.push(`live remaining: ${formatUnavailableReason(ax.remaining.reason)}`);
      } else if (expired) {
        detailParts.push('window reset');
      }
    } else if (lim !== null && lim <= 0) {
      anyReported = true;
      anyBlocked = true;
      prox = 100;
      maxProx = 100;
      valueText = '0 (blocked)';
    } else {
      unavail = firstUnavailable(ax.limit, ax.remaining) ?? 'provider_does_not_report';
      if (firstReason === null) firstReason = unavail;
      valueText = `N/A · ${formatUnavailableReason(unavail)}`;
    }
    const derived = firstDerived(ax.remaining, ax.limit);
    subRows.push({
      id: ax.axis,
      label: formatAxisLabel(ax.axis),
      valueText,
      detailText: detailParts.length > 0 ? detailParts.join(' · ') : null,
      unavailableReason: unavail,
      isDerived: derived !== null,
      derivedLabel: derived !== null ? DERIVATION_KIND_LABELS[derived] : null,
      proximityPct: prox,
      tone: proximityTone(prox),
    });
  }

  let primaryText: string;
  if ((c.retryAfterMs ?? 0) > 0) {
    primaryText = `Retry after ${formatCompactDur(c.retryAfterMs!)}`;
  } else if (maxProx !== null && minRemPct !== null) {
    primaryText = `${formatPct(minRemPct)} headroom (${formatPct(maxProx)} used)`;
  } else if (anyReported) {
    primaryText = subRows.map((r) => `${r.label} ${r.valueText}`).join(' · ');
  } else if (firstReason !== null) {
    primaryText = `N/A · ${formatUnavailableReason(firstReason)}`;
  } else {
    primaryText = 'N/A';
  }

  const secondaryParts: string[] = [];
  if (c.burndownMultiplier !== null && c.burndownMultiplier !== 1) {
    secondaryParts.push(`${c.burndownMultiplier}× token burndown`);
  }
  if ((c.retryAfterMs ?? 0) > 0 && subRows.length > 0) {
    secondaryParts.push(`${subRows.length} rate ${subRows.length === 1 ? 'axis' : 'axes'}`);
  }

  let health: ProjectedConstraintRow['health'] = 'ok';
  if ((c.retryAfterMs ?? 0) > 0) {
    health = 'blocked';
  } else if (anyBlocked) {
    health = 'exhausted';
  } else if (maxProx !== null && maxProx >= 90) {
    health = 'danger';
  } else if (maxProx !== null && maxProx >= 75) {
    health = 'warn';
  } else if (isStale) {
    health = 'stale';
  }

  const unavailableReason = !anyReported ? firstReason : null;
  const tone: ProjectedConstraintRow['tone'] =
    health === 'blocked' || health === 'exhausted' || health === 'danger'
      ? 'danger'
      : health === 'warn' || health === 'stale'
        ? 'warn'
        : unavailableReason !== null
          ? 'neutral'
          : 'ok';

  return {
    id: c.id,
    kind: c.kind,
    kindLabel: CONSTRAINT_KIND_LABELS[c.kind],
    label: c.label,
    primaryText,
    secondaryText: secondaryParts.length > 0 ? secondaryParts.join(' · ') : null,
    resetText:
      earliestReset !== null ? `Resets in ${formatCompactDur(earliestReset - nowMs)}` : null,
    resetAtMs: earliestReset,
    windowExpired: false,
    burnPctPerHr: null,
    etaHrs: null,
    projectedAtResetPct: null,
    burnText: null,
    etaText: null,
    remainingFraction: minRemPct !== null ? minRemPct / 100 : null,
    remainingPct: minRemPct !== null ? Math.round(minRemPct * 100) / 100 : null,
    remainingUnits: null,
    limitUnits: null,
    unit: c.axes[0]?.axis ?? 'rpm',
    windowLabel: c.axes[0] !== undefined ? formatWindowMs(c.axes[0].windowMs) : '',
    proximityPct: maxProx,
    gaugeFraction: maxProx !== null ? Math.max(0, Math.min(1, maxProx / 100)) : null,
    unavailableReason,
    unavailableText: unavailableReason !== null ? formatUnavailableReason(unavailableReason) : null,
    isDerived: subRows.some((r) => r.isDerived),
    derivedLabel: subRows.find((r) => r.derivedLabel !== null)?.derivedLabel ?? null,
    sharedScopes: [],
    retryAfterMs: c.retryAfterMs,
    burndownMultiplier: c.burndownMultiplier,
    health,
    tone,
    subRows,
    constraint: c,
  };
}

function projectCreditBalance(
  c: CreditBalanceConstraint,
  nowMs: number,
  isStale: boolean,
): ProjectedConstraintRow {
  const rem = capValue(c.remaining);
  const lim = capValue(c.limit);
  const exp = capValue(c.expiresAtMs);
  const remFrac =
    rem !== null && lim !== null && lim > 0 ? Math.max(0, Math.min(1, rem / lim)) : null;
  const remPct = remFrac !== null ? Math.round(remFrac * 10_000) / 100 : null;
  const prox = remPct !== null ? Math.round(Math.max(0, 100 - remPct) * 10) / 10 : null;
  const unavailableReason =
    rem === null && lim === null ? firstUnavailable(c.remaining, c.limit) : null;
  const derived = firstDerived(c.remaining, c.limit);

  let primaryText: string;
  if (rem !== null && lim !== null) {
    primaryText = `${formatNumber(rem)} / ${formatNumber(lim)} ${c.currencyOrUnit}`;
  } else if (rem !== null) {
    primaryText = `${formatNumber(rem)} ${c.currencyOrUnit} remaining`;
  } else if (lim !== null) {
    primaryText = `${formatNumber(lim)} ${c.currencyOrUnit} budget`;
  } else if (unavailableReason !== null) {
    primaryText = `N/A · ${formatUnavailableReason(unavailableReason)}`;
  } else {
    primaryText = 'N/A';
  }

  const secondaryParts: string[] = [];
  if (c.spendWindow !== null) secondaryParts.push(c.spendWindow);
  if (c.autoReload === true) secondaryParts.push('Auto-reload on');
  else if (c.autoReload === false) secondaryParts.push('Auto-reload off');
  if (c.remaining.origin === 'unavailable' && lim !== null) {
    secondaryParts.push(`balance: ${formatUnavailableReason(c.remaining.reason)}`);
  }

  let health: ProjectedConstraintRow['health'] = 'ok';
  if (rem !== null && rem <= 0) health = 'exhausted';
  else if (remPct !== null && remPct <= 10) health = 'danger';
  else if (remPct !== null && remPct <= 25) health = 'warn';
  else if (isStale) health = 'stale';

  const tone: ProjectedConstraintRow['tone'] =
    health === 'exhausted' || health === 'danger'
      ? 'danger'
      : health === 'warn' || health === 'stale'
        ? 'warn'
        : unavailableReason !== null
          ? 'neutral'
          : 'ok';

  return {
    id: c.id,
    kind: c.kind,
    kindLabel: CONSTRAINT_KIND_LABELS[c.kind],
    label: c.label,
    primaryText,
    secondaryText: secondaryParts.length > 0 ? secondaryParts.join(' · ') : null,
    resetText:
      exp !== null && exp > nowMs ? `Expires in ${formatCompactDur(exp - nowMs)}` : null,
    resetAtMs: exp,
    windowExpired: exp !== null && exp <= nowMs,
    burnPctPerHr: null,
    etaHrs: null,
    projectedAtResetPct: null,
    burnText: null,
    etaText: null,
    remainingFraction: remFrac,
    remainingPct: remPct,
    remainingUnits: rem,
    limitUnits: lim,
    unit: c.currencyOrUnit,
    windowLabel: c.spendWindow ?? '',
    proximityPct: prox,
    gaugeFraction: prox !== null ? Math.max(0, Math.min(1, prox / 100)) : null,
    unavailableReason,
    unavailableText: unavailableReason !== null ? formatUnavailableReason(unavailableReason) : null,
    isDerived: derived !== null,
    derivedLabel: derived !== null ? DERIVATION_KIND_LABELS[derived] : null,
    sharedScopes: [],
    retryAfterMs: null,
    burndownMultiplier: null,
    health,
    tone,
    subRows: [],
    constraint: c,
  };
}

function projectSharedGuardrail(
  c: SharedPoolGuardrailConstraint,
  nowMs: number,
  isStale: boolean,
): ProjectedConstraintRow {
  const sampleWindowMs = c.windowMs > 0 ? c.windowMs : 300_000;
  const sampleStale = c.sampleTsMs !== null && nowMs - c.sampleTsMs > sampleWindowMs;
  const effectiveStale = isStale || sampleStale;
  const subRows: ProjectedConstraintSubRow[] = [];
  let maxProx: number | null = null;
  let anyLocalFallback = false;
  let firstReason: UnavailableReason | null = null;
  let anyReported = false;

  for (const ax of c.axes) {
    const local = capValue(ax.localMine);
    const account = capValue(ax.accountMine);
    const pool = capValue(ax.poolTotal);
    const share = capValue(ax.share);
    const shareMethod = capDerivation(ax.share);
    if (shareMethod === 'account_fallback_to_local_mine') anyLocalFallback = true;

    const effUser = account ?? local;
    const floorCap =
      ax.limitShare !== null && pool !== null
        ? Math.max(ax.minFloor ?? 0, ax.limitShare * pool)
        : null;
    let prox: number | null = null;
    if (effUser !== null && floorCap !== null && floorCap > 0) {
      prox = Math.round((effUser / floorCap) * 1000) / 10;
    } else if (share !== null && ax.limitShare !== null && ax.limitShare > 0) {
      prox = Math.round((share / ax.limitShare) * 1000) / 10;
    } else if (ax.limitShare !== null && ax.limitShare <= 0) {
      prox = 100;
    }
    if (prox !== null && (maxProx === null || prox > maxProx)) maxProx = prox;
    if (local !== null || account !== null || pool !== null || share !== null) anyReported = true;

    const localText = formatCapabilityText(
      ax.localMine,
      (v) => formatGuardrailRate(ax.axis, v),
      false,
    );
    const accountText =
      ax.accountMine.origin === 'unavailable'
        ? `N/A (${formatUnavailableReason(ax.accountMine.reason)})`
        : formatGuardrailRate(ax.axis, ax.accountMine.value);
    const poolText =
      ax.poolTotal.origin === 'unavailable'
        ? `N/A (${formatUnavailableReason(ax.poolTotal.reason)})`
        : formatGuardrailRate(ax.axis, ax.poolTotal.value);

    let valueText: string;
    let unavail: UnavailableReason | null = null;
    if (share !== null && ax.limitShare !== null) {
      valueText = `${formatPct(share * 100)} / ${formatPct(ax.limitShare * 100)} share`;
    } else if (share !== null) {
      valueText = `${formatPct(share * 100)} share`;
    } else {
      unavail = firstUnavailable(ax.share, ax.accountMine, ax.poolTotal);
      if (firstReason === null && unavail !== null) firstReason = unavail;
      valueText =
        unavail !== null ? `N/A · ${formatUnavailableReason(unavail)}` : 'N/A';
    }

    const detailParts: string[] = [];
    if (prox !== null) detailParts.push(`${formatPct(prox)} of cap`);
    if (ax.minFloor !== null && ax.minFloor > 0) {
      detailParts.push(`floor ${formatGuardrailRate(ax.axis, ax.minFloor)}`);
    }
    if (shareMethod === 'account_fallback_to_local_mine') {
      detailParts.push('derived from local (account unavailable)');
    }

    subRows.push({
      id: ax.axis,
      label: formatAxisLabel(ax.axis),
      valueText,
      detailText: detailParts.length > 0 ? detailParts.join(' · ') : null,
      unavailableReason: unavail,
      isDerived: shareMethod !== null,
      derivedLabel: shareMethod !== null ? DERIVATION_KIND_LABELS[shareMethod] : null,
      proximityPct: prox,
      tone: proximityTone(prox),
      localText,
      accountText,
      poolText,
    });
  }

  let health: ProjectedConstraintRow['health'] = 'ok';
  if (effectiveStale) {
    health = 'stale';
  } else if (c.wouldTrigger) {
    health = 'blocked';
  } else if (
    maxProx !== null &&
    maxProx >= 100 &&
    (!c.requireOverload || c.endpointOverloaded) &&
    c.volumeFloorMet
  ) {
    health = 'danger';
  } else if (
    (maxProx !== null && maxProx >= 75) ||
    (c.endpointOverloaded && maxProx !== null && maxProx > 0)
  ) {
    health = 'warn';
  }

  const primaryText =
    effectiveStale
      ? 'Stale · >5m old'
      : c.wouldTrigger
      ? 'Guardrail triggered'
      : maxProx !== null
        ? `${formatPct(maxProx)} of fair-share cap`
        : firstReason !== null
          ? `N/A · ${formatUnavailableReason(firstReason)}`
          : 'Idle';
  const secondaryParts: string[] = [`Pool ${c.poolId}`];
  const win = formatWindowMs(c.windowMs);
  if (win.length > 0) secondaryParts.push(`${win} window`);
  secondaryParts.push(c.endpointOverloaded ? 'Pool overloaded' : 'Pool healthy');
  if (c.clampHours !== null && c.clampHours > 0) {
    secondaryParts.push(`${c.clampHours}h clamp policy`);
  }
  if (anyLocalFallback) {
    secondaryParts.push('Local fallback share');
  }

  const unavailableReason = !anyReported ? firstReason : null;
  const tone: ProjectedConstraintRow['tone'] =
    health === 'blocked' || health === 'danger'
      ? 'danger'
      : health === 'warn' || health === 'stale'
        ? 'warn'
        : unavailableReason !== null
          ? 'neutral'
          : 'ok';

  return {
    id: c.id,
    kind: c.kind,
    kindLabel: CONSTRAINT_KIND_LABELS[c.kind],
    label: c.label,
    primaryText,
    secondaryText: secondaryParts.join(' · '),
    resetText: null,
    resetAtMs: null,
    windowExpired: false,
    burnPctPerHr: null,
    etaHrs: null,
    projectedAtResetPct: null,
    burnText: null,
    etaText: null,
    remainingFraction: null,
    remainingPct: null,
    remainingUnits: null,
    limitUnits: null,
    unit: 'share',
    windowLabel: win,
    proximityPct: maxProx,
    gaugeFraction: maxProx !== null ? Math.max(0, Math.min(1, maxProx / 100)) : null,
    unavailableReason,
    unavailableText: unavailableReason !== null ? formatUnavailableReason(unavailableReason) : null,
    isDerived: anyLocalFallback || subRows.some((r) => r.isDerived),
    derivedLabel: anyLocalFallback
      ? DERIVATION_KIND_LABELS.account_fallback_to_local_mine
      : subRows.find((r) => r.derivedLabel !== null)?.derivedLabel ?? null,
    sharedScopes: [c.poolId],
    retryAfterMs: null,
    burndownMultiplier: null,
    health,
    tone,
    subRows,
    constraint: c,
  };
}

function projectProvisionedCapacity(
  c: ProvisionedCapacityConstraint,
  isStale: boolean,
): ProjectedConstraintRow {
  const units = capValue(c.provisionedUnits);
  const util = capValue(c.utilization);
  const utilPct = util !== null ? Math.round(Math.max(0, util * 100) * 10) / 10 : null;
  const unavailableReason =
    units === null && util === null
      ? firstUnavailable(c.utilization, c.provisionedUnits)
      : null;
  const derived = firstDerived(c.utilization, c.provisionedUnits);

  const primaryText =
    utilPct !== null
      ? `${formatPct(utilPct)} utilized`
      : units !== null
        ? `${formatNumber(units)} ${c.unit} provisioned`
        : unavailableReason !== null
          ? `N/A · ${formatUnavailableReason(unavailableReason)}`
          : 'N/A';
  const secondaryParts: string[] = [];
  if (units !== null && utilPct !== null) {
    secondaryParts.push(`${formatNumber(units)} ${c.unit}`);
  }
  if (c.overflowPolicy !== null) secondaryParts.push(`Overflow: ${c.overflowPolicy}`);
  if (c.utilization.origin === 'unavailable' && units !== null) {
    secondaryParts.push(`utilization: ${formatUnavailableReason(c.utilization.reason)}`);
  }

  let health: ProjectedConstraintRow['health'] = 'ok';
  if (utilPct !== null && utilPct >= 95) health = 'danger';
  else if (utilPct !== null && utilPct >= 80) health = 'warn';
  else if (isStale) health = 'stale';

  const tone: ProjectedConstraintRow['tone'] =
    health === 'danger'
      ? 'danger'
      : health === 'warn' || health === 'stale'
        ? 'warn'
        : unavailableReason !== null
          ? 'neutral'
          : 'ok';

  return {
    id: c.id,
    kind: c.kind,
    kindLabel: CONSTRAINT_KIND_LABELS[c.kind],
    label: c.label,
    primaryText,
    secondaryText: secondaryParts.length > 0 ? secondaryParts.join(' · ') : null,
    resetText: null,
    resetAtMs: null,
    windowExpired: false,
    burnPctPerHr: null,
    etaHrs: null,
    projectedAtResetPct: null,
    burnText: null,
    etaText: null,
    remainingFraction: util !== null ? Math.max(0, Math.min(1, 1 - util)) : null,
    remainingPct: utilPct !== null ? Math.max(0, Math.round((100 - utilPct) * 10) / 10) : null,
    remainingUnits: null,
    limitUnits: units,
    unit: c.unit,
    windowLabel: '',
    proximityPct: utilPct,
    gaugeFraction: utilPct !== null ? Math.max(0, Math.min(1, utilPct / 100)) : null,
    unavailableReason,
    unavailableText: unavailableReason !== null ? formatUnavailableReason(unavailableReason) : null,
    isDerived: derived !== null,
    derivedLabel: derived !== null ? DERIVATION_KIND_LABELS[derived] : null,
    sharedScopes: [],
    retryAfterMs: null,
    burndownMultiplier: null,
    health,
    tone,
    subRows: [],
    constraint: c,
  };
}

function projectLocalCapacity(
  c: LocalCapacityConstraint,
  isStale: boolean,
): ProjectedConstraintRow {
  const running = capValue(c.runningRequests);
  const conc = capValue(c.concurrencyLimit);
  const queued = capValue(c.queuedRequests);
  const kv = capValue(c.kvCacheUsage);
  const prefix = capValue(c.prefixCacheHitRate);
  const vramUsed = capValue(c.vramUsedBytes);
  const vramTotal = capValue(c.vramTotalBytes);
  const tps = capValue(c.tokensPerSec);

  const concPct =
    running !== null && conc !== null && conc > 0
      ? Math.round((running / conc) * 1000) / 10
      : null;
  const kvPct = kv !== null ? Math.round(Math.max(0, kv * 100) * 10) / 10 : null;
  const vramPct =
    vramUsed !== null && vramTotal !== null && vramTotal > 0
      ? Math.round((vramUsed / vramTotal) * 1000) / 10
      : null;

  let maxProx: number | null = null;
  for (const p of [concPct, kvPct, vramPct]) {
    if (p !== null && (maxProx === null || p > maxProx)) maxProx = p;
  }

  const subRows: ProjectedConstraintSubRow[] = [];
  const pushMetric = (
    id: string,
    label: string,
    cv: CapabilityValue<number>,
    text: string | null,
    prox: number | null = null,
  ): void => {
    if (text !== null) {
      const m = capDerivation(cv);
      subRows.push({
        id,
        label,
        valueText: text,
        detailText: null,
        unavailableReason: null,
        isDerived: m !== null,
        derivedLabel: m !== null ? DERIVATION_KIND_LABELS[m] : null,
        proximityPct: prox,
        tone: proximityTone(prox),
      });
    } else if (cv.origin === 'unavailable' && cv.reason !== 'no_samples_in_epoch') {
      subRows.push({
        id,
        label,
        valueText: `N/A · ${formatUnavailableReason(cv.reason)}`,
        detailText: null,
        unavailableReason: cv.reason,
        isDerived: false,
        derivedLabel: null,
        proximityPct: null,
        tone: 'neutral',
      });
    }
  };

  pushMetric(
    'concurrency',
    'Requests',
    c.runningRequests,
    running !== null && conc !== null
      ? `${Math.round(running)} / ${Math.round(conc)} running`
      : running !== null
        ? `${Math.round(running)} running`
        : conc !== null
          ? `${Math.round(conc)} max`
          : null,
    concPct,
  );
  pushMetric(
    'queue',
    'Queued',
    c.queuedRequests,
    queued !== null ? `${Math.round(queued)} waiting` : null,
    queued !== null ? (queued > 0 ? Math.min(100, 75 + queued * 5) : 0) : null,
  );
  pushMetric(
    'kv_cache',
    'KV cache',
    c.kvCacheUsage,
    kvPct !== null ? `${formatPct(kvPct)} used` : null,
    kvPct,
  );
  if (prefix !== null) {
    pushMetric(
      'prefix_cache',
      'Prefix cache',
      c.prefixCacheHitRate,
      `${formatPct(prefix * 100)} hit`,
    );
  }
  pushMetric(
    'vram',
    'VRAM',
    c.vramUsedBytes,
    vramUsed !== null && vramTotal !== null
      ? `${formatBytesGiB(vramUsed)} / ${formatBytesGiB(vramTotal)}`
      : vramUsed !== null
        ? formatBytesGiB(vramUsed)
        : vramTotal !== null
          ? `${formatBytesGiB(vramTotal)} total`
          : null,
    vramPct,
  );
  if (tps !== null) {
    pushMetric('tps', 'Throughput', c.tokensPerSec, `${formatSI(tps)} tok/s`);
  }

  const anyLive =
    running !== null ||
    conc !== null ||
    queued !== null ||
    kv !== null ||
    vramUsed !== null ||
    vramTotal !== null ||
    tps !== null;
  const unavailableReason = !anyLive
    ? firstUnavailable(
        c.runningRequests,
        c.kvCacheUsage,
        c.vramUsedBytes,
        c.concurrencyLimit,
      )
    : null;

  let primaryText: string;
  if (kvPct !== null) {
    primaryText = `KV ${formatPct(kvPct)}`;
    if (running !== null) {
      primaryText += conc !== null ? ` · ${Math.round(running)}/${Math.round(conc)} req` : ` · ${Math.round(running)} req`;
    }
  } else if (running !== null && conc !== null) {
    primaryText = `${Math.round(running)} / ${Math.round(conc)} running`;
  } else if (vramUsed !== null && vramTotal !== null) {
    primaryText = `VRAM ${formatBytesGiB(vramUsed)} / ${formatBytesGiB(vramTotal)}`;
  } else if (anyLive) {
    primaryText = subRows.find((r) => r.unavailableReason === null)?.valueText ?? 'Online';
  } else if (unavailableReason !== null) {
    primaryText = `N/A · ${formatUnavailableReason(unavailableReason)}`;
  } else {
    primaryText = 'N/A';
  }

  const secondaryParts: string[] = [];
  if (c.endpoint !== null) secondaryParts.push(c.endpoint);
  if (queued !== null && queued > 0) secondaryParts.push(`${Math.round(queued)} queued`);
  if (tps !== null) secondaryParts.push(`${formatSI(tps)} tok/s`);

  let health: ProjectedConstraintRow['health'] = 'ok';
  if (unavailableReason === 'stale_or_unreachable') {
    health = 'stale';
  } else if ((maxProx !== null && maxProx >= 95) || (queued !== null && queued >= 8)) {
    health = 'danger';
  } else if ((maxProx !== null && maxProx >= 80) || (queued !== null && queued >= 1)) {
    health = 'warn';
  } else if (isStale) {
    health = 'stale';
  }

  const tone: ProjectedConstraintRow['tone'] =
    health === 'danger'
      ? 'danger'
      : health === 'warn' || health === 'stale'
        ? 'warn'
        : unavailableReason !== null
          ? 'neutral'
          : 'ok';

  return {
    id: c.id,
    kind: c.kind,
    kindLabel: CONSTRAINT_KIND_LABELS[c.kind],
    label: c.label,
    primaryText,
    secondaryText: secondaryParts.length > 0 ? secondaryParts.join(' · ') : null,
    resetText: null,
    resetAtMs: null,
    windowExpired: false,
    burnPctPerHr: null,
    etaHrs: null,
    projectedAtResetPct: null,
    burnText: null,
    etaText: null,
    remainingFraction: maxProx !== null ? Math.max(0, Math.min(1, 1 - maxProx / 100)) : null,
    remainingPct: maxProx !== null ? Math.max(0, Math.round((100 - maxProx) * 10) / 10) : null,
    remainingUnits: null,
    limitUnits: conc,
    unit: 'local',
    windowLabel: '',
    proximityPct: maxProx,
    gaugeFraction: maxProx !== null ? Math.max(0, Math.min(1, maxProx / 100)) : null,
    unavailableReason,
    unavailableText: unavailableReason !== null ? formatUnavailableReason(unavailableReason) : null,
    isDerived: subRows.some((r) => r.isDerived),
    derivedLabel: subRows.find((r) => r.derivedLabel !== null)?.derivedLabel ?? null,
    sharedScopes: [],
    retryAfterMs: null,
    burndownMultiplier: null,
    health,
    tone,
    subRows,
    constraint: c,
  };
}

function projectUnmetered(c: UnmeteredConstraint): ProjectedConstraintRow {
  return {
    id: c.id,
    kind: 'unmetered',
    kindLabel: CONSTRAINT_KIND_LABELS.unmetered,
    label: c.label,
    primaryText: 'Unmetered',
    secondaryText: c.reason,
    resetText: null,
    resetAtMs: null,
    windowExpired: false,
    burnPctPerHr: null,
    etaHrs: null,
    projectedAtResetPct: null,
    burnText: null,
    etaText: null,
    remainingFraction: null,
    remainingPct: null,
    remainingUnits: null,
    limitUnits: null,
    unit: '',
    windowLabel: '',
    proximityPct: null,
    gaugeFraction: null,
    unavailableReason: null,
    unavailableText: null,
    isDerived: false,
    derivedLabel: null,
    sharedScopes: [],
    retryAfterMs: null,
    burndownMultiplier: null,
    health: 'unmetered',
    tone: 'neutral',
    subRows: [],
    constraint: c,
  };
}

export function projectProfileConstraints(
  constraints: readonly QuotaConstraint[],
  snapshots: readonly QuotaSnapshotInput[],
  nowMs: number,
  isStale: boolean,
): readonly ProjectedConstraintRow[] {
  return constraints.map((c) => {
    switch (c.kind) {
      case 'rolling_budget':
        return projectRollingBudget(c, snapshots, nowMs, isStale);
      case 'rate_limit':
        return projectRateLimit(c, nowMs, isStale);
      case 'credit_balance':
        return projectCreditBalance(c, nowMs, isStale);
      case 'shared_pool_guardrail':
        return projectSharedGuardrail(c, nowMs, isStale);
      case 'provisioned_capacity':
        return projectProvisionedCapacity(c, isStale);
      case 'local_capacity':
        return projectLocalCapacity(c, isStale);
      case 'unmetered':
        return projectUnmetered(c);
    }
  });
}

const CONSTRAINT_HEALTH_PRIORITY: Readonly<
  Record<ProjectedConstraintRow['health'], number>
> = {
  blocked: 0,
  exhausted: 1,
  danger: 2,
  warn: 3,
  stale: 4,
  ok: 5,
  unmetered: 6,
};

/** Select the governing (tightest / worst-state) constraint row across a profile's compositional stack. */
export function selectBindingConstraint(
  rows: readonly ProjectedConstraintRow[],
): ProjectedConstraintRow | null {
  let best: ProjectedConstraintRow | null = null;
  for (const row of rows) {
    if (best === null) {
      best = row;
      continue;
    }
    const rRank = CONSTRAINT_HEALTH_PRIORITY[row.health];
    const bRank = CONSTRAINT_HEALTH_PRIORITY[best.health];
    if (rRank !== bRank) {
      if (rRank < bRank) best = row;
      continue;
    }
    const rProx = row.proximityPct ?? -1;
    const bProx = best.proximityPct ?? -1;
    if (rProx !== bProx) {
      if (rProx > bProx) best = row;
      continue;
    }
    // Prefer concrete metered data over unavailable rows at equal health rank.
    if (row.unavailableReason === null && best.unavailableReason !== null) {
      best = row;
    }
  }
  return best;
}

/** Select the tightest non-unmetered rolling-budget or balance row for pool remaining/reset summary. */
export function selectPrimaryBudgetRow(
  rows: readonly ProjectedConstraintRow[],
): ProjectedConstraintRow | null {
  let best: ProjectedConstraintRow | null = null;
  for (const row of rows) {
    if (row.kind !== 'rolling_budget' && row.kind !== 'credit_balance') continue;
    if (best === null) {
      best = row;
      continue;
    }
    // Prefer rolling_budget over credit_balance when remainingPct is missing on balance.
    const rRem = row.remainingPct;
    const bRem = best.remainingPct;
    if (rRem !== null && bRem !== null) {
      if (rRem < bRem) best = row;
    } else if (rRem !== null && bRem === null) {
      best = row;
    } else if (rRem === null && bRem === null && !row.windowExpired && best.windowExpired) {
      best = row;
    }
  }
  return best;
}
