// Unified pure capability-driven quota constraints, schema, shared-slot telemetry,
// risk/hysteresis/pill/KPI projection, filtering, plots & omnibox ranking (100% OSS-pure, zero DOM).

import type { OmniboxItem, OmniboxProvider, OmniboxProviderContext } from '@imp/components/omnibox';
import { type PageSearchTag, isSearchTagBody, sanitizeNodeSearchTag } from '@imp/components/omnibox_search';
import type { AxisSpec, PlotMark } from '@imp/components/plot';
import type { ImpBadge } from '@imp/components/badge';
import type { ImpButton } from '@imp/components/button';
import type { ImpMeter } from '@imp/components/meter';
import type { ImpPlot } from '@imp/components/plot';
import type { ImpTabs, TabsChangeDetail } from '@imp/components/tabs';
import type { Capability } from '@imp/core/doors';
import type { DrivableSpec, JsonObject } from '@imp/core/drivable';
import type { WidgetFactory, WidgetManifest } from '@imp/core/widgets';
import type { ImpDrawer } from '@imp/components/drawer';
import type { ImpList } from '@imp/components/list';
import type { ImpPopover } from '@imp/components/popover';
import type { ImpRow } from '@imp/components/row';
import type { ImpTooltip } from '@imp/components/tooltip';
import type { DialStageHandle } from '@imp/components/dial_helpers';
import { batch, computed, effect, signal, untrack } from '@imp/core/reactive';
import type { Signal } from '@imp/core/reactive';
import { getDefaultImpClient } from '@imp/core/host/client';
import type { ImpClient } from '@imp/core/host/client';
import type { CommandSpec, Dispatcher, JsonSchema } from '@imp/core/dispatch';
import type { CapabilityManifest } from '@imp/core/doors';
import { onCrossTabPurge } from '@imp/core/idb';
import type { PurgeTarget } from '@imp/core/idb';
import type { KeyEngine } from '@imp/core/key';
import type { ChromeSummarySnapshot, QueryResult, ReadonlySignal, TableQuerySpec, UiState } from '@imp/core/mount';
import { createPrefetchScheduler } from '@imp/core/prefetch';
import type { PrefetchIntentSource, PrefetchScheduler } from '@imp/core/prefetch';
import type { WidgetContext, WidgetRegistry } from '@imp/core/widgets';
import type { ImpOmnibox } from '@imp/components/omnibox';
import type { ToastOptions, WorkingToastScope } from '@imp/components/toast';
import type { ImpModelsQuotaPill } from './quota_pill.js';
import type { ImpModelsQuotaView, QuotaHistoryRequestDetail, QuotaWindowChangeDetail } from './quota.js';
import {
  MISSING_VALUE,
  formatDate,
  formatNumber,
  formatPercent,
  formatRate,
  formatRelativeTime,
  formatSI,
} from '@imp/core/format';

const frz = Object.freeze;



const UNAVAILABLE_REASON_LABELS = {
  provider_does_not_report: 'Not reported by provider',
  transcript_omits_429_retries: 'Transcript omits 429 retries',
  dynamic_shared_quota_no_static_cap: 'Dynamic shared quota (no static cap)',
  timing_not_recorded: 'Timing not recorded',
  stale_or_unreachable: 'Stale or unreachable',
  no_samples_in_epoch: 'No samples in epoch',
  no_requests: 'No requests in window',
  collector_only: 'Collector-only telemetry',
} as const;

export type UnavailableReason = keyof typeof UNAVAILABLE_REASON_LABELS;

const DERIVATION_KIND_LABELS = {
  uncached_from_total_minus_cache_read: 'Total input − cache read',
  account_fallback_to_local_mine: 'Local fallback (upstream lagging)',
  quota_slope_within_reset_epoch: 'Reset-epoch slope',
  cache_write_remainder: 'Cache write remainder',
} as const;

export type DerivationKind = keyof typeof DERIVATION_KIND_LABELS;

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

const UNMETERED_REASON_LABELS: Readonly<Record<string, string>> = {
  local_hardware: 'Local hardware',
  dynamic_shared_quota: 'Dynamic shared quota',
  internal_unlimited: 'Internal unlimited',
  explicit_unlimited_plan: 'Unlimited plan',
  dedicated_capacity: 'Dedicated capacity',
};

const CONSTRAINT_KIND_LABELS: Readonly<Record<QuotaConstraintKind, string>> = {
  rolling_budget: 'Rolling budget',
  rate_limit: 'Rate limit',
  credit_balance: 'Credit balance',
  shared_pool_guardrail: 'Shared guardrail',
  provisioned_capacity: 'Provisioned capacity',
  local_capacity: 'Local capacity',
  unmetered: 'Unmetered',
};

const NOT_REPORTED: UnavailableReason = 'provider_does_not_report';
const NO_SAMPLES: UnavailableReason = 'no_samples_in_epoch';
const BURN_EPOCH_WINDOW_MS = 3_600_000;
const MIN_BURN_EPOCH_SPAN_MS = 600_000;
const MIN_BURN_EPOCH_DROP_FRAC = 0.01;
const RESET_DISCONTINUITY_MS = 60_000;
const UPWARD_RESET_JUMP_FRAC = 0.05;

const clamp01 = (n: number): number => Math.max(0, Math.min(1, n));
const round1 = (n: number): number => Math.round(n * 10) / 10;


function asStr(v: unknown): string | null { return strOf(v) || null; }





function asBool(v: unknown): boolean | null {
  return typeof v === 'boolean' ? v : null;
}

function capUnavailable<T>(reason: UnavailableReason = NOT_REPORTED): CapabilityValue<T> {
  return { origin: 'unavailable', reason };
}

function capReported<T>(value: T, asOfMs: number): CapabilityValue<T> {
  return { origin: 'reported', value, asOfMs };
}

function capValue<T>(cv: CapabilityValue<T>): T | null {
  return cv.origin === 'unavailable' ? null : cv.value;
}

function capDerivation<T>(cv: CapabilityValue<T>): DerivationKind | null {
  return cv.origin === 'derived' ? cv.formula : null;
}

function formatUnavailableReason(reason: UnavailableReason): string {
  return UNAVAILABLE_REASON_LABELS[reason];
}

const naText = (reason: UnavailableReason | null, fallback = 'N/A'): string =>
  reason !== null ? `N/A · ${formatUnavailableReason(reason)}` : fallback;

const joinParts = (parts: readonly string[]): string | null =>
  parts.length > 0 ? parts.join(' · ') : null;

function parseCapabilityNumber(
  raw: unknown,
  defaultReason: UnavailableReason = NOT_REPORTED,
): CapabilityValue<number> {
  if (!isRecord(raw)) return capUnavailable(defaultReason);
  const origin = asStr(raw['origin']);
  const v = finiteNum(raw['value']);
  const asOfMs = posTimestamp(raw['as_of_ms']) ?? 0;
  if (origin === 'reported' && v !== null) return { origin, value: v, asOfMs };
  if (origin === 'derived' && v !== null) {
    const formula = asStr(raw['formula']);
    if (formula && Object.hasOwn(DERIVATION_KIND_LABELS, formula)) {
      return { origin, value: v, formula: formula as DerivationKind, asOfMs };
    }
  } else if (origin === 'unavailable') {
    const reason = asStr(raw['reason']);
    if (reason && Object.hasOwn(UNAVAILABLE_REASON_LABELS, reason)) {
      return { origin, reason: reason as UnavailableReason };
    }
  }
  return capUnavailable(defaultReason);
}

function scalarToCap(
  raw: unknown,
  asOfMs: number,
  defaultReason: UnavailableReason = NOT_REPORTED,
  scale = 1,
): CapabilityValue<number> {
  const num = finiteNum(raw);
  return num !== null ? capReported(num * scale, asOfMs) : capUnavailable(defaultReason);
}

function posTsToCap(
  raw: unknown,
  asOfMs: number,
  defaultReason: UnavailableReason = NOT_REPORTED,
): CapabilityValue<number> {
  const ts = posTimestamp(raw);
  return ts !== null ? capReported(ts, asOfMs) : capUnavailable(defaultReason);
}

const parseSourceLinks = (raw: unknown): readonly ConstraintSourceLink[] => sanitizeSourceLinks(raw);

/**
 * Parses a canonical `QuotaConstraint` JSON value (matching `impromptu_turn::quota_contract::QuotaConstraint`
 * 1:1 on `kind`, field names, and `CapabilityValue<T>` wire encoding).
 */
function parseQuotaConstraint(
  raw: unknown,
  asOfMs = 0,
  profileMeta?: Readonly<Record<string, unknown>>,
): QuotaConstraint | null {
  if (!isRecord(raw)) return null;
  const kind = asStr(raw['kind']);
  const id = asStr(raw['id']);
  if (kind === null || id === null) return null;
  const label = asStr(raw['label']) ?? id;

  switch (kind) {
    case 'rolling_budget': {
      const windowMs = Math.trunc(nonNegNum(raw['window_ms']) ?? 0);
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
      const explicitUsed = nonNegNum(raw['used_units']);
      const used: CapabilityValue<number> =
        explicitUsed !== null
          ? capReported(explicitUsed, asOfMs)
          : limV !== null && remV !== null && limV >= 0
            ? capReported(Math.max(0, limV - remV), asOfMs)
            : capUnavailable();
      const remFracNum = cleanUnitFraction(raw['remaining_fraction']);
      const remainingFraction: CapabilityValue<number> =
        remFracNum !== null
          ? capReported(remFracNum, asOfMs)
          : limV !== null && limV > 0 && remV !== null
            ? capReported(clamp01(remV / limV), asOfMs)
            : capUnavailable();
      const burnPct = nonNegNum(raw['burn_pct_per_hr']);
      const burnRatePerHour: CapabilityValue<number> =
        burnPct !== null
          ? { origin: 'derived', value: burnPct / 100, formula: 'quota_slope_within_reset_epoch', asOfMs }
          : capUnavailable(NO_SAMPLES);
      const etaMs = nonNegNum(raw['eta_to_exhaust_ms']);
      const etaToExhaustMs: CapabilityValue<number> =
        etaMs !== null ? capReported(Math.trunc(etaMs), asOfMs) : capUnavailable(NO_SAMPLES);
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
      const constraintWindowMs = Math.trunc(nonNegNum(raw['window_ms']) ?? 60_000);
      const axes: RateAxis[] = [];
      let maxMultiplier: number | null = null;
      if (Array.isArray(raw['axes'])) {
        for (const item of raw['axes']) {
          if (!isRecord(item)) continue;
          const unit = asStr(item['unit']);
          if (unit === null) continue;
          const mult = nonNegNum(item['burndown_multiplier']);
          if (mult !== null && mult > 0 && (maxMultiplier === null || mult > maxMultiplier)) {
            maxMultiplier = mult;
          }
          axes.push({
            axis: unit,
            windowMs: constraintWindowMs,
            limit: scalarToCap(item['limit'], asOfMs),
            remaining: scalarToCap(item['remaining'], asOfMs),
            resetAtMs: posTsToCap(item['reset_at_ms'], asOfMs, NO_SAMPLES),
          });
        }
      }
      const retry = nonNegNum(raw['retry_after_ms']);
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
      const spendWinMs = nonNegNum(raw['spend_window_ms']);
      return {
        kind: 'credit_balance',
        id,
        label,
        currencyOrUnit: asStr(raw['unit']) ?? 'USD',
        remaining: scalarToCap(raw['remaining'], asOfMs),
        limit: scalarToCap(raw['limit'], asOfMs),
        spendWindow: spendWinMs !== null && spendWinMs > 0 ? formatWindowMs(spendWinMs) : null,
        autoReload: asBool(profileMeta?.['auto_reload']),
        expiresAtMs: posTsToCap(raw['reset_at_ms'], asOfMs, NO_SAMPLES),
      };
    }
    case 'shared_pool_guardrail': {
      const sampleTs = posTimestamp(raw['sample_ts_ms']) ?? asOfMs;
      const axes: GuardrailAxisConstraint[] = [];
      if (Array.isArray(raw['axes'])) {
        for (const item of raw['axes']) {
          if (!isRecord(item)) continue;
          const axis = asStr(item['axis']);
          if (axis === null) continue;
          const lim = nonNegNum(item['limit_share']);
          axes.push({
            axis,
            localMine: parseCapabilityNumber(item['local_mine']),
            accountMine: parseCapabilityNumber(item['account_mine']),
            poolTotal: parseCapabilityNumber(item['pool_total']),
            share: parseCapabilityNumber(item['share']),
            limitShare: lim !== null ? Math.min(1, lim) : null,
            minFloor: nonNegNum(item['min_floor']),
          });
        }
      }
      const links = parseSourceLinks(profileMeta?.['sourceLinks'] ?? profileMeta?.['source_links']);
      return {
        kind: 'shared_pool_guardrail',
        id,
        label,
        poolId: asStr(profileMeta?.['slotId'] ?? profileMeta?.['slot_id']) ?? id,
        windowMs: Math.trunc(nonNegNum(raw['window_ms']) ?? 300_000),
        requireOverload: asBool(raw['require_overload']) ?? true,
        endpointOverloaded: asBool(raw['endpoint_overloaded']) ?? false,
        volumeFloorMet: asBool(raw['volume_floor_met']) ?? false,
        wouldTrigger: asBool(raw['would_trigger']) ?? false,
        clampHours: nonNegNum(raw['clamp_hours']),
        sampleTsMs: sampleTs > 0 ? sampleTs : null,
        completeness:
          raw['completeness'] === 'complete' ||
          raw['completeness'] === 'upstream_only' ||
          raw['completeness'] === 'local_only'
            ? raw['completeness']
            : 'local_only',
        upstreamLagMs: nonNegNum(raw['upstream_lag_ms']),
        overloadErrorRate: nonNegNum(raw['overload_error_rate']),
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
        utilization: scalarToCap(raw['utilization_pct'], asOfMs, NOT_REPORTED, 0.01),
        overflowPolicy: asStr(raw['overflow_policy']),
      };
    case 'local_capacity': {
      const unreachable = profileMeta?.['unreachable'] === true;
      const missReason: UnavailableReason = unreachable
        ? 'stale_or_unreachable'
        : NOT_REPORTED;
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

function parsePoolHealthSignals(raw: unknown): PoolHealthSignals | null {
  if (!isRecord(raw)) return null;
  const errors429Tracked = asBool(raw['errors_429_tracked']) ?? false;
  return {
    errors429: parseCapabilityNumber(raw['errors_429']),
    latencyP50Ms: parseCapabilityNumber(raw['latency_p50_ms']),
    errors429Tracked,
    cacheHitPct: nonNegNum(raw['cache_hit_pct']),
    decodeUtilPct: nonNegNum(raw['decode_util_pct']),
    queueDepth: nonNegNum(raw['queue_depth']),
    capacity429Pct1h: nonNegNum(raw['capacity_429_pct_1h']),
    userQuota429Count1h: nonNegNum(raw['user_quota_429_count_1h']),
    userQuota429Pct1h: nonNegNum(raw['user_quota_429_pct_1h']),
    overflowPolicy: asStr(raw['overflow_policy']),
  };
}

function parseRecOr(
  raw: unknown,
  fallback: Readonly<Record<string, unknown>>,
): Readonly<Record<string, unknown>> {
  if (isRecord(raw)) return raw;
  if (typeof raw === 'string' && raw.length > 0) {
    try {
      const parsed: unknown = JSON.parse(raw);
      if (isRecord(parsed)) return parsed;
    } catch {
      return fallback;
    }
  }
  return fallback;
}

function unwrapPayloadRecord(
  raw: Readonly<Record<string, unknown>>,
): Readonly<Record<string, unknown>> {
  const fields = isRecord(raw['fields']) ? raw['fields'] : raw;
  return parseRecOr(fields['payload'], fields);
}

function parseQuotaProfileRow(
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
  const updatedMs = posTimestamp(r['updated_ms']) ?? 0;
  const scopeRaw = asStr(r['sharing_scope']);
  const sharingScope: 'isolated' | 'shared_user' | 'shared_pool' | 'org' =
    scopeRaw === 'shared_user' ||
    scopeRaw === 'shared_pool' ||
    scopeRaw === 'org' ||
    scopeRaw === 'isolated'
      ? scopeRaw
      : 'isolated';
  const meta = parseRecOr(r['meta'], {});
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
  const staleRaw = nonNegNum(r['stale_after_ms']) ?? nonNegNum(meta['stale_after_ms']);
  const staleAfterMs =
    staleRaw !== null && staleRaw > 0
      ? Math.max(5_000, Math.min(7 * 86_400_000, Math.trunc(staleRaw)))
      : defaultStaleAfterMs;
  const circuitOpenUntilMs =
    posTimestamp(r['circuit_open_until_ms']) ?? posTimestamp(meta['circuit_open_until_ms']);
  return {
    bucketKey,
    provider,
    surface,
    bucketId,
    displayName,
    sharingScope,
    constraints,
    staleAfterMs,
    updatedMs,
    rollupGroup: asStr(r['rollup_group']),
    poolKind,
    errors429Tracked,
    circuitOpenUntilMs,
    healthSignals,
    meta,
  };
}

function parseQuotaSnapshotRow(
  raw: Readonly<Record<string, unknown>>,
): QuotaSnapshotInput | null {
  const r = unwrapPayloadRecord(raw);
  const bucketKey = asStr(r['bucket_key']);
  const tsMs = posTimestamp(r['ts_ms']);
  if (bucketKey === null || tsMs === null) return null;
  const constraintId = asStr(r['constraint_id']) ?? 'primary';
  return {
    id: asStr(r['id']),
    bucket_key: bucketKey,
    constraint_id: constraintId,
    ts_ms: tsMs,
    remaining_fraction: cleanUnitFraction(r['remaining_fraction']),
    remaining_units: nonNegNum(r['remaining_units']),
    limit_units: nonNegNum(r['limit_units']),
    reset_at_ms: posTimestamp(r['reset_at_ms']),
    local_mine: nonNegNum(r['local_mine']),
    account_mine: nonNegNum(r['account_mine']),
    pool_total: nonNegNum(r['pool_total']),
    errors_429: nonNegNum(r['errors_429']),
    latency_p50_ms: nonNegNum(r['latency_p50_ms']),
  };
}

/** Extract all bound quota bucket keys on a model row (`effective_bucket_keys[]` + primary `quota_bucket`). */
function extractModelBucketKeys(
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

function formatWindowMs(ms: number): string {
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

const AXIS_LABELS: Readonly<Record<string, string>> = {
  rpm: 'RPM',
  rpd: 'RPD',
  tpm: 'TPM',
  itpm: 'Input TPM',
  otpm: 'Output TPM',
  qps: 'QPS',
  input_tps: 'Input tok/s',
  uncached_input_tps: 'Uncached in tok/s',
  output_tps: 'Output tok/s',
};

function formatAxisLabel(axis: string): string {
  return Object.hasOwn(AXIS_LABELS, axis) ? AXIS_LABELS[axis]! : axis;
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
function computeConstraintResetEpochBurn(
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
    pts.push({ ts: s.ts_ms, rem: clamp01(rem), reset: s.reset_at_ms ?? null });
  }
  if (currentRemainingFraction !== null && Number.isFinite(currentRemainingFraction)) {
    pts.push({
      ts: nowMs,
      rem: clamp01(currentRemainingFraction),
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
  return Number.isFinite(pctPerHr) && pctPerHr > 0 ? round2(pctPerHr) : null;
}

function hasConstraintKind(
  constraints: readonly QuotaConstraint[],
  kind: QuotaConstraintKind,
): boolean {
  return constraints.some((c) => c.kind === kind);
}

function isUnmeteredOnlyProfile(constraints: readonly QuotaConstraint[]): boolean {
  return constraints.length > 0 && constraints.every((c) => c.kind === 'unmetered');
}

function findSharedGuardrailConstraint(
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

function derivedFields(d: DerivationKind | null): {
  readonly isDerived: boolean;
  readonly derivedLabel: string | null;
} {
  return { isDerived: d !== null, derivedLabel: d !== null ? DERIVATION_KIND_LABELS[d] : null };
}

function makeSubRow(
  id: string,
  label: string,
  valueText: string,
  detailText: string | null,
  unavailableReason: UnavailableReason | null,
  derived: DerivationKind | null,
  proximityPct: number | null,
): ProjectedConstraintSubRow {
  return {
    id,
    label,
    valueText,
    detailText,
    unavailableReason,
    ...derivedFields(derived),
    proximityPct,
    tone: proximityTone(proximityPct),
  };
}

function makeRow(
  c: QuotaConstraint,
  primaryText: string,
  secondaryText: string | null,
  health: ProjectedConstraintRow['health'],
  unavailableReason: UnavailableReason | null,
  proximityPct: number | null,
  extra: Partial<ProjectedConstraintRow> = {},
): ProjectedConstraintRow {
  const subRows = extra.subRows ?? [];
  const tone: ProjectedConstraintRow['tone'] =
    health === 'blocked' || health === 'exhausted' || health === 'danger'
      ? 'danger'
      : health === 'warn' || health === 'stale'
        ? 'warn'
        : health === 'unmetered' || unavailableReason !== null
          ? 'neutral'
          : 'ok';
  return {
    id: c.id,
    kind: c.kind,
    kindLabel: CONSTRAINT_KIND_LABELS[c.kind],
    label: c.label,
    primaryText,
    secondaryText,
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
    proximityPct,
    gaugeFraction: proximityPct !== null ? clamp01(proximityPct / 100) : null,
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
    ...extra,
  };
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
      ? clamp01(rawRemFrac)
      : rawRem !== null && lim !== null && lim > 0
        ? clamp01(rawRem / lim)
        : used !== null && lim !== null && lim > 0
          ? clamp01((lim - used) / lim)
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
        ? round2(serverEtaMs / 3_600_000)
        : remPct !== null && burnPctPerHr !== null && burnPctPerHr > 0
          ? round2(remPct / burnPctPerHr)
          : null;
  const projectedAtResetPct =
    remPct !== null && burnPctPerHr !== null && resetHrs !== null
      ? round1(Math.max(0, remPct - burnPctPerHr * resetHrs))
      : null;

  const unavailableReason =
    effRemFrac === null && rawRem === null && used === null
      ? firstUnavailable(c.remainingFraction, c.remaining, c.limit)
      : null;
  const derived = firstDerived(c.remainingFraction, c.remaining, c.burnRatePerHour);

  const proximityPct =
    used !== null && lim !== null && lim > 0
      ? round1(Math.max(0, (used / lim) * 100))
      : remPct !== null
        ? round1(Math.max(0, 100 - remPct))
        : null;

  let primaryText: string;
  if (windowExpired) {
    primaryText = 'Reset passed · awaiting refresh';
  } else if (remPct !== null) {
    primaryText = `${formatPct(remPct)} remaining`;
  } else if (remUnits !== null) {
    primaryText = `${formatSI(remUnits)} ${c.unit} remaining`;
  } else if (used !== null && c.unit !== 'fraction') {
    primaryText = `${formatSI(used)} ${c.unit} used`;
  } else {
    primaryText = naText(unavailableReason);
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

  return makeRow(c, primaryText, joinParts(secondaryParts), health, unavailableReason, proximityPct, {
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
    ...derivedFields(derived),
    sharedScopes: c.sharedScopes,
  });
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
      prox = round1(Math.max(0, 100 - remPct));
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
      unavail = firstUnavailable(ax.limit, ax.remaining) ?? NOT_REPORTED;
      if (firstReason === null) firstReason = unavail;
      valueText = naText(unavail);
    }
    subRows.push(
      makeSubRow(
        ax.axis,
        formatAxisLabel(ax.axis),
        valueText,
        joinParts(detailParts),
        unavail,
        firstDerived(ax.remaining, ax.limit),
        prox,
      ),
    );
  }

  let primaryText: string;
  if ((c.retryAfterMs ?? 0) > 0) {
    primaryText = `Retry after ${formatCompactDur(c.retryAfterMs!)}`;
  } else if (maxProx !== null && minRemPct !== null) {
    primaryText = `${formatPct(minRemPct)} headroom (${formatPct(maxProx)} used)`;
  } else if (anyReported) {
    primaryText = subRows.map((r) => `${r.label} ${r.valueText}`).join(' · ');
  } else {
    primaryText = naText(firstReason);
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
  return makeRow(c, primaryText, joinParts(secondaryParts), health, unavailableReason, maxProx, {
    resetText: earliestReset !== null ? `Resets in ${formatCompactDur(earliestReset - nowMs)}` : null,
    resetAtMs: earliestReset,
    remainingFraction: minRemPct !== null ? minRemPct / 100 : null,
    remainingPct: minRemPct !== null ? round2(minRemPct) : null,
    unit: c.axes[0]?.axis ?? 'rpm',
    windowLabel: c.axes[0] !== undefined ? formatWindowMs(c.axes[0].windowMs) : '',
    retryAfterMs: c.retryAfterMs,
    burndownMultiplier: c.burndownMultiplier,
    subRows,
  });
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
    rem !== null && lim !== null && lim > 0 ? clamp01(rem / lim) : null;
  const remPct = remFrac !== null ? Math.round(remFrac * 10_000) / 100 : null;
  const prox = remPct !== null ? round1(Math.max(0, 100 - remPct)) : null;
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
  } else {
    primaryText = naText(unavailableReason);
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

  return makeRow(c, primaryText, joinParts(secondaryParts), health, unavailableReason, prox, {
    resetText: exp !== null && exp > nowMs ? `Expires in ${formatCompactDur(exp - nowMs)}` : null,
    resetAtMs: exp,
    windowExpired: exp !== null && exp <= nowMs,
    remainingFraction: remFrac,
    remainingPct: remPct,
    remainingUnits: rem,
    limitUnits: lim,
    unit: c.currencyOrUnit,
    windowLabel: c.spendWindow ?? '',
    ...derivedFields(derived),
  });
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

    const fmtRate = (cv: CapabilityValue<number>, withReason = true): string =>
      cv.origin === 'unavailable'
        ? (withReason ? `N/A (${formatUnavailableReason(cv.reason)})` : 'N/A')
        : formatGuardrailRate(ax.axis, cv.value);
    const localText = fmtRate(ax.localMine, false);
    const accountText = fmtRate(ax.accountMine);
    const poolText = fmtRate(ax.poolTotal);

    let valueText: string;
    let unavail: UnavailableReason | null = null;
    if (share !== null && ax.limitShare !== null) {
      valueText = `${formatPct(share * 100)} / ${formatPct(ax.limitShare * 100)} share`;
    } else if (share !== null) {
      valueText = `${formatPct(share * 100)} share`;
    } else {
      unavail = firstUnavailable(ax.share, ax.accountMine, ax.poolTotal);
      if (firstReason === null && unavail !== null) firstReason = unavail;
      valueText = naText(unavail);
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
      ...makeSubRow(ax.axis, formatAxisLabel(ax.axis), valueText, joinParts(detailParts), unavail, shareMethod, prox),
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
        : naText(firstReason, 'Idle');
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
  return makeRow(c, primaryText, secondaryParts.join(' · '), health, unavailableReason, maxProx, {
    unit: 'share',
    windowLabel: win,
    ...(anyLocalFallback ? derivedFields('account_fallback_to_local_mine') : {}),
    sharedScopes: [c.poolId],
    subRows,
  });
}

function projectProvisionedCapacity(
  c: ProvisionedCapacityConstraint,
  isStale: boolean,
): ProjectedConstraintRow {
  const units = capValue(c.provisionedUnits);
  const util = capValue(c.utilization);
  const utilPct = util !== null ? round1(Math.max(0, util * 100)) : null;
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
        : naText(unavailableReason);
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

  return makeRow(c, primaryText, joinParts(secondaryParts), health, unavailableReason, utilPct, {
    remainingFraction: util !== null ? clamp01(1 - util) : null,
    remainingPct: utilPct !== null ? Math.max(0, round1(100 - utilPct)) : null,
    limitUnits: units,
    unit: c.unit,
    ...derivedFields(derived),
  });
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
  const kvPct = kv !== null ? round1(Math.max(0, kv * 100)) : null;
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
      subRows.push(makeSubRow(id, label, text, null, null, capDerivation(cv), prox));
    } else if (cv.origin === 'unavailable' && cv.reason !== NO_SAMPLES) {
      subRows.push(makeSubRow(id, label, naText(cv.reason), null, cv.reason, null, null));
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
  } else {
    primaryText = naText(unavailableReason);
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

  return makeRow(c, primaryText, joinParts(secondaryParts), health, unavailableReason, maxProx, {
    remainingFraction: maxProx !== null ? clamp01(1 - maxProx / 100) : null,
    remainingPct: maxProx !== null ? Math.max(0, round1(100 - maxProx)) : null,
    limitUnits: conc,
    unit: 'local',
    subRows,
  });
}

function projectUnmetered(c: UnmeteredConstraint): ProjectedConstraintRow {
  return makeRow(c, 'Unmetered', c.reason, 'unmetered', null, null);
}

function projectProfileConstraints(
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
function selectBindingConstraint(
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
function selectPrimaryBudgetRow(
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

export const DEFAULT_QUOTA_STALE_AFTER_MS = 900_000;
export const COARSE_QUOTA_STALE_AFTER_MS = 2_700_000;
export const MODELS_OMNIBOX_PROVIDER_ID = 'models.omnibox.models' as const;
export const UNTRACKED_429_HINT = '429 rate limits not tracked for this source';
export const RESET_PASSED_LABEL = 'Reset passed · awaiting refresh';

const BURN_WINDOW_MS = 3_600_000;
const MIN_BURN_SPAN_MS = 600_000;
const MIN_BURN_DROP_PCT = 1.0;
const WINDOW_5M_MS = 300_000;
const WINDOW_5M_SKEW_MS = 60_000;
const WINDOW_15M_MS = 900_000;
const WINDOW_24H_MS = 86_400_000;
const USAGE_5M_WARN_PCT = 75;
const USAGE_5M_DANGER_PCT = 90;
const DEFAULT_DIAL_WARN_PCT = 75;
const DEFAULT_DIAL_DANGER_PCT = 90;
/** Reserved `models.quota_dial` value forcing generic max cap-proximity across active metered pools. */
export const QUOTA_DIAL_DEFAULT_MODE = 'default' as const;
const PROTO_KEYS = new Set(['__proto__', 'constructor', 'prototype']);

export type QuotaPoolKind = 'model' | 'slot';
export type QuotaSharingScope = 'isolated' | 'shared_user' | 'shared_pool';
export type QuotaSeverity = 'ok' | 'stale' | 'warn' | 'danger';
export type QuotaHealth = 'blocked' | 'exhausted' | 'danger' | 'warn' | 'stale' | 'ok' | 'unmetered' | 'empty';
export type QuotaMarker = 'none' | 'ring' | 'triangle' | 'dot' | 'blocked';
export type QuotaChromeGlyph = 'dot' | 'triangle' | 'ring';
export type QuotaTone = 'neutral' | 'ok' | 'warn' | 'danger';
/** Active scope in the shared-slot-only Quota view. */
export type QuotaScopeFilter = 'shared-slot';
export type QuotaWindowId = '5m' | '1h' | '6h' | '24h' | '7d';
export const DEFAULT_QUOTA_WINDOW: QuotaWindowId = '5m';
export type GuardrailDimKey = 'qps' | 'input_tps' | 'output_tps';
export type QuotaWindowKey = 'w5m' | 'w15m' | 'w1h' | 'w6h' | 'w24h' | 'w7d' | 'w30d' | 'all' | 'peak_hour';
export type Metric5mState = 'ok' | 'warn' | 'danger' | 'blocked' | 'stale' | 'unknown';
export type QuotaDialMode = 'default' | 'plugin';

export interface GuardrailDim {
  readonly mine: number;
  readonly localMine?: number | null;
  readonly accountMine?: number | null;
  readonly pool: number;
  readonly minFloor: number;
  readonly shareFraction: number;
  readonly effectiveCeiling: number;
  readonly proximity: number;
  readonly isLocalFallback?: boolean;
  readonly accountUnavailableText?: string | null;
}

export interface GuardrailSeriesPoint {
  readonly tsMs: number;
  readonly mineQps: number;
  readonly poolQps: number;
  readonly mineInTps: number;
  readonly poolInTps: number;
  readonly mineUncachedInTps?: number;
  readonly poolUncachedInTps?: number;
  readonly mineOutTps: number;
  readonly poolOutTps: number;
}

export interface SlotWindowSummary {
  readonly tsMs?: number;
  readonly observedHours?: number;
  readonly totalHours?: number;
  readonly mineRequests: number;
  readonly poolRequests: number;
  readonly mineErrors429?: number;
  readonly poolErrors429?: number;
  readonly mineTokensIn: number;
  readonly poolTokensIn: number;
  readonly mineTokensCached?: number;
  readonly mineUncachedIn?: number;
  readonly poolUncachedIn?: number;
  readonly mineTokensOut: number;
  readonly poolTokensOut: number;
  readonly mineTokensThought?: number;
  readonly poolTokensThought?: number;
  readonly requestSharePct?: number;
  readonly tokenSharePct?: number;
  readonly cacheHitPct?: number;
  readonly ttftP50Ms?: number;
  readonly decodeUtilPct?: number;
}

export interface GuardrailHealth {
  readonly cacheHitPct?: number | null;
  readonly ttftP50Ms?: number | null;
  readonly decodeUtilPct?: number | null;
}

export interface QuotaSourceLink {
  readonly label: string;
  readonly url: string;
}

export interface QuotaGuardrail {
  readonly slotId: string;
  readonly updatedMs: number;
  readonly sampleTsMs?: number | null;
  readonly requireOverload: boolean;
  readonly endpointOverloaded: boolean;
  readonly volumeFloorMet: boolean;
  readonly wouldTrigger: boolean;
  readonly clampHours?: number | null;
  readonly dims: Readonly<Record<GuardrailDimKey, GuardrailDim>>;
  readonly series24h?: readonly GuardrailSeriesPoint[];
  readonly windows?: Readonly<Partial<Record<QuotaWindowKey, SlotWindowSummary>>>;
  readonly health?: GuardrailHealth | null;
  readonly sourceLinks: readonly QuotaSourceLink[];
}

export interface QuotaMetric5m {
  readonly id: string;
  readonly label: string;
  readonly usage: number | null;
  readonly level: number | null;
  readonly unit: string | null;
  readonly shareLimit: number | null;
  readonly shareUsage: number | null;
  readonly pool: number | null;
  readonly minFloor: number | null;
  readonly tsMs: number | null;
}

export interface ProjectedMetric5m {
  readonly id: string;
  readonly label: string;
  readonly usage: number | null;
  readonly level: number | null;
  readonly unit: string | null;
  readonly shareLimit: number | null;
  readonly shareUsage: number | null;
  readonly pool: number | null;
  readonly minFloor: number | null;
  readonly tsMs: number | null;
  readonly ageMs: number | null;
  readonly isFresh5m: boolean;
  readonly floorProtected: boolean;
  /** Unclamped non-negative usage as a percentage of the active level (e.g. `10`, `80`, `120`), `100` when blocked, or `null` when stale/unreported. */
  readonly pctOfLevel: number | null;
  /** Clamped `[0, 1]` gauge fill fraction, or `null` when stale/unreported. */
  readonly clampedFraction: number | null;
  readonly state: Metric5mState;
  readonly tone: QuotaTone;
  /** Compact percentage label (`"10%"`, `"120%"`, `"0%"`, `"Blocked"`, or `"—"`). */
  readonly pctText: string;
  /** Active level label (`"25% level"`, `"1k rpm level"`, `"1 req/s floor"`, `"0% level"`, or `"—"`). */
  readonly levelText: string;
  /** Raw usage vs level label when applicable (`"2.5% / 25%"`, `"800 / 1k rpm"`). */
  readonly rawPairText: string | null;
  /** Full self-explanatory summary (`"10% of 25% level (2.5% / 25%)"`). */
  readonly summaryText: string;
}

/**
 * Vendor-neutral plugin-extensible signal contract for the topbar `models.quota_pill` dial.
 * Precedence: explicit `models.quota_dial` setting -> active default model's plugin `dial` wiring
 * (when present) -> generic max cap proximity (`used / cap`) across active metered pools.
 */
export interface QuotaDialSignal {
  readonly source: string;
  readonly value?: number | null;
  readonly cap?: number | null;
  readonly ratio?: number | null;
  readonly unit?: string | null;
  readonly label?: string | null;
  readonly window?: string | null;
  readonly tsMs?: number | null;
  readonly staleAfterMs?: number | null;
  readonly targetPool?: string | null;
  readonly targetRoute?: string | null;
  readonly warnPct?: number | null;
  readonly dangerPct?: number | null;
}

export interface ProjectedDialSignal {
  readonly source: string;
  readonly value: number | null;
  readonly cap: number | null;
  readonly unit: string | null;
  readonly label: string | null;
  readonly window: string | null;
  readonly tsMs: number | null;
  readonly ageMs: number | null;
  readonly staleAfterMs: number;
  readonly isFresh: boolean;
  readonly warnPct: number;
  readonly dangerPct: number;
  readonly proximityPct: number | null;
  readonly clampedFraction: number | null;
  readonly state: Metric5mState;
  readonly tone: QuotaTone;
  readonly pctText: string;
  readonly usagePairText: string | null;
  readonly summaryText: string;
  readonly targetPool: string;
  readonly targetUrl: string;
  readonly targetParams: Readonly<Record<string, string>>;
}

export interface QuotaProfileMeta {
  readonly poolKind?: QuotaPoolKind;
  readonly staleAfterMs?: number;
  readonly hidden?: boolean;
  readonly circuitOpenUntilMs?: number | null;
  readonly rpmLimit?: number | null;
  readonly tpmLimit?: number | null;
  readonly utilizationPct15m?: number | null;
  readonly userQuota429Count1h?: number | null;
  readonly userQuota429Pct1h?: number | null;
  readonly capacity429Pct1h?: number | null;
  readonly errors429Tracked?: boolean;
  readonly guardrail?: QuotaGuardrail | null;
  readonly metrics5m?: readonly QuotaMetric5m[];
  readonly dial?: QuotaDialSignal | null;
  readonly providerQuota?: Readonly<Record<string, unknown>> | null;
}

export interface UsageRowInput {
  readonly ts_ms: number;
  readonly agent_id?: string | null;
  readonly provider?: string | null;
  readonly bucket_key?: string | null;
  readonly model?: string | null;
  readonly requests?: number | null;
  readonly tokens_in?: number | null;
  readonly tokens_cached?: number | null;
  readonly tokens_out?: number | null;
  readonly tokens_thought?: number | null;
  readonly errors_429?: number | null;
  readonly latency_ms?: number | null;
}

export interface AgentRowInput {
  readonly id: string;
  readonly model?: string | null;
  readonly status?: string | null;
}

export interface RoutingContext {
  readonly defaultModel?: string | null;
  readonly fallbacks?: readonly string[];
  readonly virtualTargets?: readonly string[];
  readonly disabledProviders?: readonly string[];
  readonly covers1hUsage?: boolean;
  /** Optional explicit dial selector (`'default'` for generic cap proximity, or a plugin dial source / provider ID). */
  readonly quotaDial?: string | null;
}

export interface QuotaDataInput {
  readonly profiles?: readonly Readonly<Record<string, unknown>>[];
  readonly models?: readonly Readonly<Record<string, unknown>>[];
  readonly snapshots?: readonly Readonly<Record<string, unknown>>[];
  readonly usage?: readonly Readonly<Record<string, unknown>>[];
  readonly agents?: readonly Readonly<Record<string, unknown>>[];
  readonly routing?: RoutingContext;
}

export interface PriorBucketState {
  readonly severity: QuotaSeverity;
  readonly health: QuotaHealth;
  readonly resetTimeMs: number | null;
}

export type QuotaHysteresisMap = Readonly<Record<string, PriorBucketState>>;

/** Normalized endpoint, serving-path, rate, and fallback metadata parsed from a `models` row. */
export interface ProjectedModelEndpoint {
  readonly surfaces: readonly string[];
  readonly endpointSurfaces: readonly string[];
  readonly endpointCount: number;
  readonly bucketDisplayName: string | null;
  readonly metering: string | null;
  readonly probeDetail: string | null;
  readonly rewrites: readonly string[];
  readonly droppedFrom: readonly string[];
  readonly fallbackTarget: string | null;
  readonly isDropped: boolean;
  readonly servingPath: string | null;
  readonly backingModel: string | null;
  readonly transport: string | null;
  readonly aggregateRpm: number | null;
  readonly aggregateThrottlePct: number | null;
  readonly sheddable: boolean;
}

export interface ProjectedModel {
  readonly id: string;
  readonly provider: string;
  readonly displayName: string;
  readonly tier: string;
  readonly surface: string;
  readonly status: string;
  readonly available: boolean;
  readonly healthy: boolean;
  readonly inCooldown: boolean;
  readonly cooldownUntilMs: number | null;
  readonly cooldownRemainingMs: number | null;
  readonly lastError: string | null;
  readonly bucketId: string | null;
  readonly explicitBucketKey: string | null;
  readonly bucketKey: string | null;
  readonly bucketKeys: readonly string[];
  readonly slotId: string | null;
  readonly inConfig: boolean;
  readonly isDefault: boolean;
  readonly isFallback: boolean;
  readonly isVirtualTarget: boolean;
  readonly noLimit: boolean;
  readonly quotaPct: number | null;
  readonly maxTokens: number | null;
  readonly maxOutputTokens: number | null;
  readonly costShorthand: string | null;
  readonly aliases: readonly string[];
  readonly sourceLinks: readonly QuotaSourceLink[];
  readonly activeAgents: number;
  readonly assignedAgents: number;
  readonly requestsWindow: number;
  readonly tokensWindow: number;
  readonly cacheHitPct: number | null;
  readonly endpoint?: ProjectedModelEndpoint;
}

export interface ProjectedBucket {
  readonly bucketKey: string;
  readonly bucketId: string;
  readonly displayName: string;
  readonly provider: string;
  readonly surface: string;
  readonly rollupGroup: string | null;
  readonly providerEnabled: boolean;
  readonly constraints: readonly QuotaConstraint[];
  readonly constraintRows: readonly ProjectedConstraintRow[];
  readonly bindingConstraint: ProjectedConstraintRow | null;
  readonly healthSignals: PoolHealthSignals | null;
  readonly isUnmetered: boolean;
  readonly hasMeteredConstraint: boolean;
  readonly poolKind: QuotaPoolKind;
  readonly sharingScope: QuotaSharingScope;
  readonly scopeCategory: 'per-user' | 'shared-slot';
  readonly scopeLabel: string;
  readonly hidden: boolean;
  readonly noLimit: boolean;
  readonly capacity: number | null;
  readonly capacityUnit: string;
  readonly window: string;
  readonly rawRemainingFraction: number | null;
  readonly remainingFraction: number | null;
  readonly remainingPct: number | null;
  readonly remainingUnitsEst: number | null;
  readonly resetTimeMs: number | null;
  readonly resetInMs: number | null;
  readonly windowExpired: boolean;
  readonly updatedMs: number;
  readonly ageMs: number | null;
  readonly staleAfterMs: number;
  readonly isStale: boolean;
  readonly burnPctPerHr: number | null;
  readonly etaHrs: number | null;
  readonly projectedAtResetPct: number | null;
  readonly circuitOpenUntilMs: number | null;
  readonly circuitRemainingMs: number | null;
  readonly rpmLimit: number | null;
  readonly tpmLimit: number | null;
  readonly utilizationPct15m: number | null;
  readonly errors429Tracked: boolean;
  readonly userQuota429Count1h: number | null;
  readonly userQuota429Pct1h: number | null;
  readonly capacity429Pct1h: number | null;
  readonly guardrail: QuotaGuardrail | null;
  readonly slotDetail?: SlotTelemetryDetail | null;
  readonly metrics5m: readonly ProjectedMetric5m[];
  readonly maxMetric5m: ProjectedMetric5m | null;
  readonly maxUsage5mPct: number | null;
  readonly maxUsage5mFraction: number | null;
  readonly hasStale5m: boolean;
  readonly usage5mText: string;
  readonly usage5mDetailText: string;
  readonly dial: ProjectedDialSignal | null;
  readonly capProximityPct: number | null;
  readonly capProximityFraction: number | null;
  readonly capUsagePairText: string | null;
  readonly capSummaryText: string | null;
  readonly capMetricLabel: string | null;
  readonly capWindowLabel: string | null;
  readonly maxProximity: number | null;
  readonly dominantDim: GuardrailDimKey | null;
  readonly floorProtected: boolean;
  readonly poolOverloadIdle: boolean;
  readonly sourceLinks: readonly QuotaSourceLink[];
  readonly meta: QuotaProfileMeta;
  readonly models: readonly ProjectedModel[];
  readonly activeAgentsCount: number;
  readonly workingAgentsCount?: number;
  readonly assignedAgentsCount: number;
  readonly mineRequests15m: number;
  readonly mineRequests1h: number;
  readonly mineRequests24h: number;
  readonly requestsWindow: number;
  readonly tokensWindow: number;
  readonly isDefaultOrFallback: boolean;
  readonly isActive: boolean;
  readonly topbarEligible: boolean;
  readonly health: QuotaHealth;
  readonly severity: QuotaSeverity;
  readonly tone: QuotaTone;
  readonly sortRank: number;
  readonly remainingText: string;
  readonly resetText: string;
  readonly resetExactText: string;
  readonly guardrailText: string;
  readonly errors429Text: string;
  readonly capacity429Text: string | null;
  readonly freshnessText: string;
  readonly reasonText: string;
}

export interface QuotaKpiSummary {
  readonly constrainedCount: number;
  readonly blockedCount: number;
  readonly lowCount: number;
  readonly constrainedDetail: string;
  readonly maxUsage5mPct: number | null;
  readonly maxUsage5mText: string;
  readonly maxUsage5mDetail: string;
  readonly maxUsage5mBucketKey: string | null;
  readonly maxUsage5mMetricId: string | null;
  readonly maxUsage5mTone: QuotaTone;
  readonly lowestRemainingPct: number | null;
  readonly lowestDisplayText: string;
  readonly lowestDetail: string;
  readonly lowestBucketKey: string | null;
  readonly tracked429Pools: number;
  readonly totalVisiblePools: number;
  readonly verified429Count1h: number | null;
  readonly verified429MaxPct1h: number | null;
  readonly capacity429Pools: number;
  readonly errors429Detail: string;
  readonly errors429Completeness: 'exact' | 'partial' | 'unknown';
  readonly freshPools: number;
  readonly stalePools: number;
  readonly oldestAgeMs: number | null;
  readonly freshnessValue: string;
  readonly freshnessDetail: string;
  readonly freshnessCompleteness: 'exact' | 'stale' | 'unknown';
}

export interface QuotaPillState {
  readonly health: QuotaHealth;
  readonly severity: QuotaSeverity;
  readonly tone: QuotaTone;
  readonly marker: QuotaMarker;
  readonly glyph: QuotaChromeGlyph | undefined;
  /** `'default'` for generic cap-proximity (`used / cap`); `'plugin'` when a model plugin `dial` wiring is active. */
  readonly dialMode: QuotaDialMode;
  /** Active plugin `dial.source` (or explicit provider scope) when wired; `null` for unscoped generic cap-proximity. */
  readonly dialSource: string | null;
  /** Active cap-proximity fraction clamped to `[0, 1]` (e.g. `0.85` for `85%` of cap, `0` for verified idle), or `null` when unreported/stale/unmetered/empty. */
  readonly gaugeFraction: number | null;
  /** Unclamped cap-proximity percentage (e.g. `0`, `10`, `62`, `85`, `100`, `120`), or `null` when unreported/stale/unmetered/empty. */
  readonly capProximityPct: number | null;
  /** Governing metric or dimension label (e.g. `'Input tok/s'`, `'QPS'`, `'RPM'`), or `null` when pool-level. */
  readonly metricLabel: string | null;
  /** Governing evaluation window label (e.g. `'24h'`, `'5m'`, `'15m'`), or `null`. */
  readonly windowLabel: string | null;
  /** Governing pool/slot bucket driving the dial, or `null` when none is active. */
  readonly governingBucket: ProjectedBucket | null;
  /** Target pool/slot key focused when clicking the dial, or `null` when opening the full Quota overview. */
  readonly targetPool: string | null;
  /** Safe in-app Quota URL opened when clicking the dial (e.g. `'?view=quota&focus=...'` or `'?view=quota'`). */
  readonly targetUrl: string;
  /** Structured route params matching `targetUrl`. */
  readonly targetParams: Readonly<Record<string, string>>;
  /** Primary headline (`"85% of cap (1.7k / 2k req)"`, `"62% of cap (15.5k / 25k tok/s)"`, `"Blocked"`, or `"—"`). */
  readonly headlineText: string;
  /** Secondary attribution naming governing pool/slot, metric/window/reset, or honest stale/unreported reason. */
  readonly subheadlineText: string;
  readonly ariaLabel: string;
  readonly tooltip: string;
  readonly worstBucket: ProjectedBucket | null;
  readonly popoverBuckets: readonly ProjectedBucket[];
  readonly hasStale: boolean;
  readonly eligibleCount: number;
  readonly totalBuckets: number;
}

export interface QuotaSnapshot {
  readonly nowMs: number;
  readonly windowId: QuotaWindowId;
  readonly defaultModel: string | null;
  readonly buckets: readonly ProjectedBucket[];
  readonly visibleBuckets: readonly ProjectedBucket[];
  readonly hiddenCount: number;
  readonly idleCount: number;
  readonly models: readonly ProjectedModel[];
  readonly snapshots: readonly QuotaSnapshotInput[];
  readonly usage: readonly UsageRowInput[];
  readonly scopes: {
    readonly total: number;
    readonly perUser: number;
    readonly sharedSlot: number;
    readonly guardrails?: number;
    readonly availableFilters: readonly QuotaScopeFilter[];
  };
  readonly pill: QuotaPillState;
  readonly kpi: QuotaKpiSummary;
  readonly hysteresis: QuotaHysteresisMap;
}

const UNAVAILABLE_STATUSES = new Set([
  'exhausted', '429_exhausted', 'dead', 'error', 'unavailable',
  'no_access', 'non_agent', 'excluded', 'deprecated', 'unsupported',
]);
export const ACTIVE_AGENT_STATUSES = new Set(['working', 'running', 'busy', 'streaming', 'thinking', 'active', 'in_progress']);
const DIM_KEYS: readonly GuardrailDimKey[] = ['qps', 'input_tps', 'output_tps'];
const DIM_LABELS: Readonly<Record<GuardrailDimKey, string>> = {
  qps: 'QPS',
  input_tps: 'in tok/s',
  output_tps: 'out tok/s',
};
const QUOTA_WINDOW_KEYS: readonly QuotaWindowKey[] = ['w5m', 'w15m', 'w1h', 'w6h', 'w24h', 'w7d', 'w30d', 'all', 'peak_hour'];
export const HEALTH_RANK: Readonly<Record<QuotaHealth, number>> = {
  blocked: 0,
  exhausted: 1,
  danger: 2,
  warn: 3,
  stale: 4,
  ok: 5,
  unmetered: 6,
  empty: 7,
};
const WINDOW_MS: Readonly<Record<QuotaWindowId, number>> = {
  '5m': WINDOW_5M_MS,
  '1h': 3_600_000,
  '6h': 21_600_000,
  '24h': 86_400_000,
  '7d': 604_800_000,
};

function hasControlChar(s: string): boolean {
  for (let i = 0; i < s.length; i++) {
    const c = s.charCodeAt(i);
    if (c <= 0x1f || c === 0x7f) return true;
  }
  return false;
}

function isSafeRecordKey(key: string): boolean {
  return key !== '__proto__' && key !== 'constructor' && key !== 'prototype';
}

function providerBucketIdKey(provider: string, bucketId: string): string {
  return `${provider.trim().toLowerCase()}\u0000${bucketId}`;
}

export function isRecord(v: unknown): v is Readonly<Record<string, unknown>> {
  return typeof v === 'object' && v !== null && !Array.isArray(v);
}

const JSON_RECORD_CACHE_MAX = 128;
const jsonRecordCache = new Map<string, Readonly<Record<string, unknown>>>();

export function parseJsonRecord(raw: unknown): Readonly<Record<string, unknown>> {
  const cacheKey = typeof raw === 'string' && raw.length >= 256 ? raw : null;
  if (cacheKey !== null) {
    const hit = jsonRecordCache.get(cacheKey);
    if (hit) return hit;
  }
  let obj: unknown = raw;
  if (typeof raw === 'string') {
    const trimmed = raw.trim();
    if (!trimmed.startsWith('{')) return {};
    try {
      obj = JSON.parse(trimmed);
    } catch {
      return {};
    }
  }
  if (!isRecord(obj)) return {};
  const clean: Record<string, unknown> = {};
  for (const [k, v] of Object.entries(obj)) {
    if (!PROTO_KEYS.has(k)) clean[k] = v;
  }
  if (cacheKey !== null) {
    if (jsonRecordCache.size >= JSON_RECORD_CACHE_MAX) {
      const oldest = jsonRecordCache.keys().next().value;
      if (oldest !== undefined) jsonRecordCache.delete(oldest);
    }
    jsonRecordCache.set(cacheKey, frz(clean));
  }
  return clean;
}

export function strOf(v: unknown): string {
  return typeof v === 'string' ? v.trim() : '';
}

function boolOf(v: unknown): boolean | undefined {
  if (typeof v === 'boolean') return v;
  if (v === 1) return true;
  if (v === 0) return false;
  return undefined;
}

function finiteNum(v: unknown): number | null {
  return typeof v === 'number' && Number.isFinite(v) ? v : null;
}

function nonNegNum(v: unknown): number | null {
  const n = finiteNum(v);
  return n !== null && n >= 0 ? n : null;
}

/** Clamps a finite number into `[0, 1]`; returns `null` for `null`/`undefined`/`NaN`/`±Infinity`. */
export function cleanUnitFraction(v: unknown): number | null {
  const n = finiteNum(v);
  if (n === null) return null;
  return n <= 0 ? 0 : n >= 1 ? 1 : n;
}

/** Clamps a finite percent into `[0, 100]`; returns `null` for `null`/`undefined`/`NaN`/`±Infinity`. */
export function cleanPercent(v: unknown): number | null {
  const n = finiteNum(v);
  if (n === null) return null;
  return n <= 0 ? 0 : n >= 100 ? 100 : n;
}

function cleanNonNegCount(v: unknown): number | null {
  const n = nonNegNum(v);
  return n === null ? null : Math.trunc(n);
}

function posTimestamp(v: unknown): number | null {
  const n = finiteNum(v);
  return n !== null && n > 0 ? Math.trunc(n) : null;
}

export function round2(n: number): number {
  return Math.round(n * 100) / 100;
}

/** Validates an external provenance URL: strictly `http://` or `https://` with non-empty host and zero control chars. */
export function sanitizeHttpUrl(raw: unknown): string | null {
  if (typeof raw !== 'string') return null;
  const trimmed = raw.trim();
  if (!trimmed || trimmed.length > 2048 || hasControlChar(trimmed)) return null;
  if (!/^https?:\/\//i.test(trimmed)) return null;
  try {
    const parsed = new URL(trimmed);
    if ((parsed.protocol !== 'https:' && parsed.protocol !== 'http:') || !parsed.hostname) return null;
    if (parsed.username || parsed.password) return null;
    return parsed.href;
  } catch {
    return null;
  }
}

export function sanitizeSourceLinks(raw: unknown): readonly QuotaSourceLink[] {
  if (!Array.isArray(raw)) return [];
  const out: QuotaSourceLink[] = [];
  const seen = new Set<string>();
  for (const entry of raw) {
    if (!isRecord(entry)) continue;
    const url = sanitizeHttpUrl(entry['url']);
    const rawLabel = strOf(entry['label']).replace(/[\x00-\x1f\x7f]/g, '');
    if (!url || !rawLabel || seen.has(url)) continue;
    seen.add(url);
    out.push({ label: rawLabel, url });
  }
  return out;
}

function parseGuardrailDim(raw: unknown): GuardrailDim | null {
  if (!isRecord(raw)) return null;
  const mine = nonNegNum(raw['mine']);
  const pool = nonNegNum(raw['pool']);
  const minFloor = nonNegNum(raw['minFloor']);
  const shareRaw = finiteNum(raw['shareFraction']);
  if (mine === null || pool === null || minFloor === null || shareRaw === null || shareRaw < 0) return null;
  const shareFraction = Math.min(1, shareRaw);
  const derivedCeiling = Math.max(minFloor, shareFraction * pool);
  const effectiveCeiling = nonNegNum(raw['effectiveCeiling']) ?? derivedCeiling;
  const proxRaw = nonNegNum(raw['proximity']);
  const proximity = proxRaw ?? (effectiveCeiling > 0 ? mine / effectiveCeiling : 0);
  return { mine, pool, minFloor, shareFraction, effectiveCeiling, proximity };
}

function parseGuardrailSeries(raw: unknown): readonly GuardrailSeriesPoint[] {
  if (!Array.isArray(raw)) return [];
  const out: GuardrailSeriesPoint[] = [];
  for (const p of raw) {
    if (!isRecord(p)) continue;
    const tsMs = posTimestamp(p['tsMs']);
    if (tsMs === null) continue;
    const mQps = nonNegNum(p['accountMineQps']) ?? nonNegNum(p['localMineQps']) ?? nonNegNum(p['mineQps']) ?? 0;
    const mIn = nonNegNum(p['accountMineInTps']) ?? nonNegNum(p['localMineInTps']) ?? nonNegNum(p['mineInTps']) ?? 0;
    const mUnc =
      nonNegNum(p['accountMineUncachedInTps']) ??
      nonNegNum(p['localMineUncachedInTps']) ??
      nonNegNum(p['mineUncachedInTps']);
    const pUnc = nonNegNum(p['poolUncachedInTps']);
    const mOut = nonNegNum(p['accountMineOutTps']) ?? nonNegNum(p['localMineOutTps']) ?? nonNegNum(p['mineOutTps']) ?? 0;
    out.push({
      tsMs,
      mineQps: mQps,
      poolQps: nonNegNum(p['poolQps']) ?? 0,
      mineInTps: mIn,
      poolInTps: nonNegNum(p['poolInTps']) ?? 0,
      ...(mUnc !== null ? { mineUncachedInTps: mUnc } : {}),
      ...(pUnc !== null ? { poolUncachedInTps: pUnc } : {}),
      mineOutTps: mOut,
      poolOutTps: nonNegNum(p['poolOutTps']) ?? 0,
    });
  }
  out.sort((a, b) => a.tsMs - b.tsMs);
  return out;
}

const CANONICAL_WINDOW_KEY_ALIASES: Readonly<Record<QuotaWindowKey, readonly string[]>> = {
  w5m: ['5m', 'w5m'],
  w15m: ['15m', 'w15m'],
  w1h: ['1h', 'w1h'],
  w6h: ['6h', 'w6h'],
  w24h: ['24h', 'w24h'],
  w7d: ['7d', 'w7d'],
  w30d: ['30d', 'w30d'],
  all: ['all'],
  peak_hour: ['peak_hour'],
};

function parseQuotaWindows(raw: unknown): Readonly<Partial<Record<QuotaWindowKey, SlotWindowSummary>>> | undefined {
  if (!isRecord(raw)) return undefined;
  const out: Partial<Record<QuotaWindowKey, SlotWindowSummary>> = {};
  let count = 0;
  for (const key of QUOTA_WINDOW_KEYS) {
    let w: Readonly<Record<string, unknown>> | null = null;
    for (const alias of CANONICAL_WINDOW_KEY_ALIASES[key]) {
      if (isRecord(raw[alias])) {
        w = raw[alias];
        break;
      }
    }
    if (!w) continue;
    const mineVal = (accountKey: string, localKey: string, flatKey: string): number | null =>
      nonNegNum(w[accountKey]) ?? nonNegNum(w[localKey]) ?? nonNegNum(w[flatKey]);
    const rec: Record<string, number> = {
      mineRequests: mineVal('accountMineRequests', 'localMineRequests', 'mineRequests') ?? 0,
      poolRequests: nonNegNum(w['poolRequests']) ?? 0,
      mineTokensIn: mineVal('accountMineTokensIn', 'localMineTokensIn', 'mineTokensIn') ?? 0,
      poolTokensIn: nonNegNum(w['poolTokensIn']) ?? 0,
      mineTokensOut: mineVal('accountMineTokensOut', 'localMineTokensOut', 'mineTokensOut') ?? 0,
      poolTokensOut: nonNegNum(w['poolTokensOut']) ?? 0,
    };
    const put = (k: string, v: number | null): void => {
      if (v !== null) rec[k] = v;
    };
    put('tsMs', posTimestamp(w['tsMs']));
    for (const k of ['observedHours', 'totalHours']) put(k, cleanNonNegCount(w[k]));
    put('mineErrors429', mineVal('accountMineErrors429', 'localMineErrors429', 'mineErrors429'));
    put('mineTokensCached', mineVal('accountMineTokensCached', 'localMineTokensCached', 'mineTokensCached'));
    put('mineUncachedIn', mineVal('accountMineUncachedIn', 'localMineUncachedIn', 'mineUncachedIn'));
    put('mineTokensThought', mineVal('accountMineTokensThought', 'localMineTokensThought', 'mineTokensThought'));
    for (const k of ['poolErrors429', 'poolUncachedIn', 'poolTokensThought', 'ttftP50Ms']) {
      put(k, nonNegNum(w[k]));
    }
    for (const k of ['requestSharePct', 'tokenSharePct', 'cacheHitPct', 'decodeUtilPct']) put(k, cleanPercent(w[k]));
    out[key] = rec as unknown as SlotWindowSummary;
    count++;
  }
  return count > 0 ? out : undefined;
}

function parseGuardrail(raw: unknown): QuotaGuardrail | null {
  if (!isRecord(raw)) return null;
  const slotId = strOf(raw['slotId']);
  const dimsObj = raw['dims'];
  if (!slotId || !isRecord(dimsObj)) return null;
  const qps = parseGuardrailDim(dimsObj['qps']);
  const inputTps = parseGuardrailDim(dimsObj['input_tps']);
  const outputTps = parseGuardrailDim(dimsObj['output_tps']);
  if (!qps || !inputTps || !outputTps) return null;
  const series = parseGuardrailSeries(raw['series24h']);
  const windows = parseQuotaWindows(raw['windows']);
  const healthRaw = raw['health'];
  let health: GuardrailHealth | undefined;
  if (isRecord(healthRaw)) {
    const cacheHitPct = cleanPercent(healthRaw['cacheHitPct']);
    const ttftP50Ms = nonNegNum(healthRaw['ttftP50Ms']);
    const decodeUtilPct = cleanPercent(healthRaw['decodeUtilPct']);
    if (cacheHitPct !== null || ttftP50Ms !== null || decodeUtilPct !== null) {
      health = { cacheHitPct, ttftP50Ms, decodeUtilPct };
    }
  }
  const clampHours = nonNegNum(raw['clampHours']);
  const sampleTsMs = posTimestamp(raw['sampleTsMs']);
  return {
    slotId,
    updatedMs: posTimestamp(raw['updatedMs']) ?? 0,
    ...(sampleTsMs !== null ? { sampleTsMs } : {}),
    requireOverload: boolOf(raw['requireOverload']) ?? false,
    endpointOverloaded: boolOf(raw['endpointOverloaded']) ?? false,
    volumeFloorMet: boolOf(raw['volumeFloorMet']) ?? false,
    wouldTrigger: boolOf(raw['wouldTrigger']) ?? false,
    ...(clampHours !== null ? { clampHours } : {}),
    dims: { qps, input_tps: inputTps, output_tps: outputTps },
    ...(series.length > 0 ? { series24h: series } : {}),
    ...(windows ? { windows } : {}),
    ...(health ? { health } : {}),
    sourceLinks: sanitizeSourceLinks(raw['sourceLinks']),
  };
}

function parseMetrics5m(raw: unknown): readonly QuotaMetric5m[] {
  if (!Array.isArray(raw)) return [];
  const out: QuotaMetric5m[] = [];
  const seen = new Set<string>();
  for (const item of raw) {
    if (!isRecord(item)) continue;
    const id = strOf(item['id']);
    if (!id || hasControlChar(id) || !isSafeRecordKey(id) || seen.has(id)) continue;
    seen.add(id);
    const labelRaw = strOf(item['label']);
    const label = labelRaw && !hasControlChar(labelRaw) ? labelRaw : id;
    const unitRaw = strOf(item['unit']);
    const unit = unitRaw && !hasControlChar(unitRaw) ? unitRaw : null;
    const accountMine = nonNegNum(item['accountMine']);
    const localMine = nonNegNum(item['localMine']);
    const usage = accountMine ?? localMine ?? nonNegNum(item['usage']);
    out.push({
      id,
      label,
      usage,
      ...(localMine !== null ? { localMine } : {}),
      ...(accountMine !== null ? { accountMine } : {}),
      level: nonNegNum(item['level']),
      unit,
      shareLimit: cleanUnitFraction(item['shareLimit']),
      shareUsage: nonNegNum(item['shareUsage']),
      pool: nonNegNum(item['pool']),
      minFloor: nonNegNum(item['minFloor']),
      tsMs: posTimestamp(item['tsMs']),
    });
  }
  return out;
}

function resolvePoolKind(
  bucketKey: string,
  meta: Readonly<Record<string, unknown>>,
  hasGuardrail: boolean,
  rollupPoolKind?: unknown,
): QuotaPoolKind {
  const explicit = strOf(meta['poolKind']) || strOf(rollupPoolKind);
  if (explicit === 'slot') return 'slot';
  if (explicit === 'model') return 'model';
  return hasGuardrail || bucketKey.startsWith('slot:') ? 'slot' : 'model';
}

function resolveSharingScope(rawScope: string, poolKind: QuotaPoolKind): QuotaSharingScope {
  const s = rawScope.trim().toLowerCase();
  if (s.startsWith('isolated')) return 'isolated';
  if (s === 'shared_pool' || s.includes('pool') || s.includes('slot') || poolKind === 'slot') return 'shared_pool';
  if (s === 'shared_user' || s.startsWith('shared')) return 'shared_user';
  return 'isolated';
}

/** Promotes a `SharedPoolGuardrailConstraint` (preserving local vs account vs pool) onto optional historical guardrail series. */
function mergeGuardrailFromConstraint(
  constraint: SharedPoolGuardrailConstraint | null,
  base: QuotaGuardrail | null,
  updatedMs: number,
  metaRaw?: Readonly<Record<string, unknown>>,
  bucketKey?: string,
): QuotaGuardrail | null {
  if (constraint === null) return base;
  const zeroDim = (): GuardrailDim => ({
    mine: 0,
    localMine: null,
    accountMine: null,
    pool: 0,
    minFloor: 0,
    shareFraction: 0,
    effectiveCeiling: 0,
    proximity: 0,
    isLocalFallback: false,
    accountUnavailableText: null,
  });
  const dims: Record<GuardrailDimKey, GuardrailDim> = {
    qps: base?.dims.qps ?? zeroDim(),
    input_tps: base?.dims.input_tps ?? zeroDim(),
    output_tps: base?.dims.output_tps ?? zeroDim(),
  };
  for (const ax of constraint.axes) {
    if (ax.axis !== 'qps' && ax.axis !== 'input_tps' && ax.axis !== 'output_tps') continue;
    const localMine = capValue(ax.localMine);
    const accountMine = capValue(ax.accountMine);
    const poolVal = capValue(ax.poolTotal);
    if (localMine === null && accountMine === null && poolVal === null && capValue(ax.share) === null) {
      continue;
    }
    const pool = poolVal ?? 0;
    const mine = accountMine ?? localMine ?? 0;
    const minFloor = ax.minFloor ?? 0;
    const shareFraction = ax.limitShare ?? 0;
    const effectiveCeiling = Math.max(minFloor, shareFraction * pool);
    const share = capValue(ax.share);
    const proximity =
      effectiveCeiling > 0
        ? mine / effectiveCeiling
        : share !== null && shareFraction > 0
          ? share / shareFraction
          : 0;
    dims[ax.axis] = {
      mine,
      localMine,
      accountMine,
      pool,
      minFloor,
      shareFraction,
      effectiveCeiling,
      proximity,
      isLocalFallback: capDerivation(ax.share) === 'account_fallback_to_local_mine',
      accountUnavailableText:
        ax.accountMine.origin === 'unavailable'
          ? formatUnavailableReason(ax.accountMine.reason)
          : null,
    };
  }
  const metaLinks = metaRaw
    ? sanitizeSourceLinks(metaRaw['sourceLinks'] ?? metaRaw['source_links'])
    : [];
  const mergedLinks: QuotaSourceLink[] = [];
  const seenUrls = new Set<string>();
  for (const link of [...constraint.sourceLinks, ...metaLinks, ...(base?.sourceLinks ?? [])]) {
    if (!seenUrls.has(link.url)) {
      seenUrls.add(link.url);
      mergedLinks.push(link);
    }
  }
  const metaSeries = metaRaw
    ? parseGuardrailSeries(metaRaw['series24h'] ?? metaRaw['series_24h'])
    : [];
  const series24h = metaSeries.length > 0 ? metaSeries : base?.series24h;
  const windows = (metaRaw ? parseQuotaWindows(metaRaw['windows']) : undefined) ?? base?.windows;
  let health = base?.health ?? null;
  if (!health && metaRaw) {
    const hRaw = metaRaw['guardrailHealth'] ?? metaRaw['guardrail_health'];
    if (isRecord(hRaw)) {
      const cacheHitPct = cleanPercent(hRaw['cacheHitPct']);
      const ttftP50Ms = nonNegNum(hRaw['ttftP50Ms']);
      const decodeUtilPct = cleanPercent(hRaw['decodeUtilPct']);
      if (cacheHitPct !== null || ttftP50Ms !== null || decodeUtilPct !== null) {
        health = { cacheHitPct, ttftP50Ms, decodeUtilPct };
      }
    }
  }
  const fallbackSlot = bucketKey && bucketKey.startsWith('slot:') ? bucketKey.slice(5) : '';
  const slotId =
    base?.slotId ||
    (constraint.poolId && constraint.poolId !== constraint.id ? constraint.poolId : '') ||
    fallbackSlot ||
    constraint.poolId;
  const effUpdated = constraint.sampleTsMs ?? (base && base.updatedMs > 0 ? base.updatedMs : updatedMs);
  return {
    slotId,
    updatedMs: effUpdated,
    sampleTsMs: constraint.sampleTsMs ?? base?.sampleTsMs ?? (updatedMs > 0 ? updatedMs : null),
    requireOverload: constraint.requireOverload,
    endpointOverloaded: constraint.endpointOverloaded,
    volumeFloorMet: constraint.volumeFloorMet,
    wouldTrigger: constraint.wouldTrigger,
    clampHours: constraint.clampHours ?? base?.clampHours ?? null,
    dims,
    ...(series24h !== undefined && series24h.length > 0 ? { series24h } : {}),
    ...(windows !== undefined ? { windows } : {}),
    health,
    sourceLinks: mergedLinks,
  };
}

/** Computes 1h reset-epoch burn rate (`%/h`) gated on `>= 2` snapshots spanning `>= 10 min` and `>= 1%` net drop. */
export function computeBurnPctPerHr1h(
  snapshots: readonly QuotaSnapshotInput[],
  nowMs: number,
  constraintId?: string | null,
): number | null {
  const cutoff = nowMs - BURN_WINDOW_MS;
  const pts: Array<readonly [number, number, number | null]> = [];
  for (const s of snapshots) {
    if (constraintId !== undefined && constraintId !== null && s.constraint_id !== constraintId) continue;
    const f = cleanUnitFraction(s.remaining_fraction);
    if (f === null || !Number.isFinite(s.ts_ms) || s.ts_ms < cutoff || s.ts_ms > nowMs) continue;
    pts.push([s.ts_ms, f, s.reset_at_ms ?? null]);
  }
  if (pts.length < 2) return null;
  pts.sort((a, b) => a[0] - b[0]);
  let seg: Array<readonly [number, number, number | null]> = [];
  for (const pt of pts) {
    const prev = seg[seg.length - 1];
    if (prev && pt[0] === prev[0] && Math.abs(pt[1] - prev[1]) <= 1e-9) continue;
    const resetShifted =
      prev !== undefined &&
      prev[2] !== null &&
      pt[2] !== null &&
      Math.abs(pt[2] - prev[2]) > 60_000;
    if (resetShifted || (prev && pt[1] > prev[1] + 1e-4)) seg = [];
    seg.push(pt);
  }
  if (seg.length < 2) return null;
  const first = seg[0]!;
  const last = seg[seg.length - 1]!;
  const dt = last[0] - first[0];
  const dropPct = (first[1] - last[1]) * 100;
  if (dt < MIN_BURN_SPAN_MS || dropPct < MIN_BURN_DROP_PCT) return null;
  return round2(dropPct / (dt / 3_600_000));
}

export function normalizeWindowId(raw: unknown): QuotaWindowId {
  const s = strOf(raw).toLowerCase();
  return s === '5m' || s === '1h' || s === '6h' || s === '24h' || s === '7d' ? s : DEFAULT_QUOTA_WINDOW;
}

const LEGACY_QUOTA_TABS = new Set([
  'all', 'user', 'per-user', 'per_user', 'rules', 'rule', 'guardrails', 'guardrail', 'buckets', 'bucket',
  'models', 'model', 'endpoints', 'endpoint',
]);

/** Returns true for removed Quota tab/scope bookmark values that normalize to `slots`. */
export function isLegacyQuotaTab(raw: unknown): boolean {
  return LEGACY_QUOTA_TABS.has(strOf(raw).toLowerCase());
}

export function normalizeScopeFilter(_raw: unknown): QuotaScopeFilter {
  return 'shared-slot';
}

export function formatShortDuration(ms: number | null | undefined): string {
  if (typeof ms !== 'number' || !Number.isFinite(ms) || ms < 0) return MISSING_VALUE;
  if (ms < 1000) return '<1s';
  const totalSec = Math.floor(ms / 1000);
  if (totalSec < 60) return `${totalSec}s`;
  const totalMin = Math.floor(totalSec / 60);
  if (totalMin < 60) {
    const sec = totalSec % 60;
    return totalMin < 10 && sec > 0 ? `${totalMin}m ${sec}s` : `${totalMin}m`;
  }
  const totalHr = Math.floor(totalMin / 60);
  const remMin = totalMin % 60;
  if (totalHr < 24) return remMin > 0 ? `${totalHr}h ${remMin}m` : `${totalHr}h`;
  const days = Math.floor(totalHr / 24);
  const remHr = totalHr % 24;
  return remHr > 0 ? `${days}d ${remHr}h` : `${days}d`;
}

export function formatAgeText(ageMs: number | null, nowMs: number, updatedMs: number): string {
  if (ageMs === null || updatedMs <= 0) return 'Never sampled';
  if (ageMs < 45_000) return 'Just now';
  if (ageMs < WINDOW_24H_MS) return `${formatShortDuration(ageMs)} ago`;
  return formatRelativeTime(updatedMs, { now: nowMs, style: 'short', numeric: 'always' });
}

function formatPct1(pct: number): string {
  return formatPercent(pct / 100, { decimals: pct > 0 && pct < 10 ? 1 : pct % 1 === 0 ? 0 : 1 });
}

/** Formats a non-negative percentage cleanly without trailing `.0` (`10%`, `2.5%`, `1.75%`, `120%`, `0%`). */
function formatCompactPct(pct: number): string {
  if (!Number.isFinite(pct) || pct < 0) return MISSING_VALUE;
  const r = Math.round(pct * 100) / 100;
  if (r === 0) return '0%';
  if (Math.abs(r - Math.round(r)) < 1e-6) return `${Math.round(r)}%`;
  const r1 = Math.round(r * 10) / 10;
  if (Math.abs(r - r1) < 1e-6 || r >= 100) return `${r1.toFixed(1)}%`;
  return `${r.toFixed(2)}%`;
}

/** Parses compact window strings (`'5m'`, `'300s'`, `'1m'`, `'20h'`, `'7d'`) to ms, or `null`. */
function parseWindowDurationMs(raw: string): number | null {
  const s = raw.trim().toLowerCase();
  if (!s) return null;
  if (s === 'per_second') return 1_000;
  if (s === 'per_minute') return 60_000;
  const m = /^(\d+(?:\.\d+)?)\s*(ms|s|sec|secs|m|min|mins|h|hr|hrs|d|day|days)$/.exec(s);
  if (!m) return null;
  const n = Number(m[1]);
  if (!Number.isFinite(n) || n <= 0) return null;
  const u = m[2]!;
  if (u === 'ms') return n;
  if (u === 's' || u === 'sec' || u === 'secs') return n * 1_000;
  if (u === 'm' || u === 'min' || u === 'mins') return n * 60_000;
  if (u === 'h' || u === 'hr' || u === 'hrs') return n * 3_600_000;
  return n * 86_400_000;
}

export interface Usage5mSlice {
  readonly req5m: number;
  readonly tok5m: number;
  readonly has5m: boolean;
  readonly latest5mTsMs: number | null;
}

const DIM_DISPLAY_LABELS: Readonly<Record<GuardrailDimKey, string>> = {
  qps: 'QPS',
  input_tps: 'Input tok/s',
  output_tps: 'Output tok/s',
};

function isFresh5mTimestamp(
  tsMs: number | null,
  nowMs: number,
  collectorUpdatedMs: number | null = null,
  bucketStaleAfterMs: number = DEFAULT_QUOTA_STALE_AFTER_MS,
): boolean {
  if (tsMs === null || !Number.isFinite(tsMs) || tsMs <= 0) return false;
  const age = nowMs - tsMs;
  if (age < -WINDOW_5M_SKEW_MS) return false;
  if (age <= WINDOW_5M_MS) return true;
  // When the collector itself refreshed within the trailing 5m window, allow up to one extra 5m
  // aligned-bin ingestion lag (capped at `bucketStaleAfterMs`) so live aligned 5m series do not
  // flap stale between bin boundaries while an unrefreshed collector still expires strictly at 5m.
  if (collectorUpdatedMs !== null && Number.isFinite(collectorUpdatedMs) && collectorUpdatedMs > 0) {
    const syncAge = nowMs - collectorUpdatedMs;
    const maxAlignedAge = Math.min(
      WINDOW_5M_MS * 2,
      Number.isFinite(bucketStaleAfterMs) && bucketStaleAfterMs > 0 ? bucketStaleAfterMs : DEFAULT_QUOTA_STALE_AFTER_MS,
    );
    if (syncAge >= -WINDOW_5M_SKEW_MS && syncAge <= WINDOW_5M_MS && age <= maxAlignedAge) {
      return true;
    }
  }
  return false;
}

export function round4(v: number): number {
  return Math.round(v * 10_000) / 10_000;
}

function isMetricBlockedLevel(m: QuotaMetric5m): boolean {
  if (m.minFloor !== null && m.minFloor > 0) return false;
  if (m.level !== null && m.shareLimit !== null) return m.level === 0 && m.shareLimit === 0;
  if (m.level !== null) return m.level === 0;
  return m.shareLimit === 0;
}

function fmtMetricAmt(v: number, unit: string | null): string {
  const s = formatSI(v);
  return !unit || unit === '%' ? s : `${s} ${unit}`;
}

function plainMetric5m(
  id: string,
  label: string,
  usage: number | null,
  level: number | null,
  unit: string | null,
  tsMs: number | null,
): QuotaMetric5m {
  return { id, label, usage, level, unit, shareLimit: null, shareUsage: null, pool: null, minFloor: null, tsMs };
}

function projectSingleMetric5m(
  m: QuotaMetric5m,
  fallbackTsMs: number | null,
  nowMs: number,
  explicitRatio?: number | null,
  collectorUpdatedMs: number | null = null,
  staleAfterMs: number = DEFAULT_QUOTA_STALE_AFTER_MS,
): ProjectedMetric5m {
  const tsMs = m.tsMs ?? fallbackTsMs;
  const ageMs = tsMs !== null ? Math.max(0, nowMs - tsMs) : null;
  const isFresh5m = isFresh5mTimestamp(tsMs, nowMs, collectorUpdatedMs, staleAfterMs);
  const blocked = isMetricBlockedLevel(m);
  const floorProtected =
    m.minFloor !== null &&
    m.minFloor > 0 &&
    m.shareLimit !== null &&
    m.pool !== null &&
    m.minFloor > m.shareLimit * m.pool + 1e-12;

  const isExplicitPctCap =
    m.shareLimit === null && m.unit === '%' && m.level !== null && m.level >= 0 && m.level < 100;
  const shareLimitPct =
    m.shareLimit !== null ? round2(m.shareLimit * 100)
    : isExplicitPctCap && m.level !== null ? round2(m.level)
    : null;
  const shareUsagePct =
    m.shareUsage !== null ? round2(m.shareUsage * 100)
    : m.shareLimit !== null && m.usage !== null && m.pool !== null && m.pool > 0
      ? round2((m.usage / Math.max(m.pool, m.usage)) * 100)
    : m.shareLimit !== null && m.usage === 0 ? 0
    : isExplicitPctCap && m.usage !== null ? round2(m.usage)
    : null;

  let pctOfLevel: number | null = null;
  let clampedFraction: number | null = null;
  let state: Metric5mState = 'unknown';
  let tone: QuotaTone = 'neutral';

  if (!isFresh5m) {
    state = 'stale';
  } else if (blocked) {
    state = 'blocked';
    tone = 'danger';
    pctOfLevel = 100;
    clampedFraction = 1;
  } else if (m.usage !== null || m.shareUsage !== null || (explicitRatio != null && Number.isFinite(explicitRatio))) {
    let ratio: number | null = null;
    if (explicitRatio != null && Number.isFinite(explicitRatio) && explicitRatio >= 0) ratio = explicitRatio;
    else if (m.level !== null && m.level > 0 && m.usage !== null) ratio = m.usage / m.level;
    else if (m.shareLimit !== null && m.shareLimit > 0 && m.shareUsage !== null) ratio = m.shareUsage / m.shareLimit;
    else if (m.shareLimit !== null && m.shareLimit > 0 && m.usage !== null)
      ratio = m.usage === 0 ? 0 : null;
    if (ratio !== null && Number.isFinite(ratio) && ratio >= 0) {
      pctOfLevel = round2(ratio * 100);
      clampedFraction = round4(Math.min(1, Math.max(0, ratio)));
      state = pctOfLevel >= USAGE_5M_DANGER_PCT ? 'danger' : pctOfLevel >= USAGE_5M_WARN_PCT ? 'warn' : 'ok';
      tone = state;
    }
  }

  let pctText: string = MISSING_VALUE;
  let levelText: string =
    shareLimitPct !== null ? `${formatCompactPct(shareLimitPct)} level`
    : m.level !== null ? (m.unit === '%' && m.level === 100 ? '5m level' : `${fmtMetricAmt(m.level, m.unit)} level`)
    : MISSING_VALUE;
  let rawPairText: string | null = null;
  let summaryText: string = MISSING_VALUE;

  if (state === 'blocked') {
    pctText = 'Blocked';
    levelText = shareLimitPct !== null ? '0% level' : `${fmtMetricAmt(0, m.unit)} level`;
    if (shareUsagePct !== null && shareUsagePct > 0) rawPairText = `${formatCompactPct(shareUsagePct)} / 0%`;
    else if (m.usage !== null && m.usage > 0) rawPairText = `${formatSI(m.usage)} / ${fmtMetricAmt(0, m.unit)}`;
    summaryText = rawPairText ? `Blocked · ${levelText} (${rawPairText})` : `Blocked · ${levelText}`;
  } else if (state === 'stale') {
    const staleAge = tsMs !== null ? formatAgeText(ageMs, nowMs, tsMs) : 'awaiting sample';
    summaryText = `${MISSING_VALUE} · Stale (${staleAge})`;
  } else if (pctOfLevel !== null) {
    pctText = formatCompactPct(pctOfLevel);
    if (floorProtected && m.level !== null) {
      levelText = `${fmtMetricAmt(m.level, m.unit)} floor`;
      rawPairText =
        shareLimitPct !== null && shareUsagePct !== null
          ? `${formatCompactPct(shareUsagePct)} / ${formatCompactPct(shareLimitPct)} share`
          : m.usage !== null ? `${formatSI(m.usage)} / ${fmtMetricAmt(m.level, m.unit)}` : null;
      summaryText = rawPairText ? `${pctText} of ${levelText} (${rawPairText})` : `${pctText} of ${levelText}`;
    } else if (shareLimitPct !== null) {
      levelText = `${formatCompactPct(shareLimitPct)} level`;
      rawPairText = shareUsagePct !== null ? `${formatCompactPct(shareUsagePct)} / ${formatCompactPct(shareLimitPct)}` : null;
      summaryText = rawPairText ? `${pctText} of ${levelText} (${rawPairText})` : `${pctText} of ${levelText}`;
    } else if (m.unit === '%' && m.level === 100) {
      levelText = '5m level';
      summaryText = `${pctText} of 5m level`;
    } else if (m.level !== null) {
      levelText = `${fmtMetricAmt(m.level, m.unit)} level`;
      rawPairText = m.usage !== null ? `${formatSI(m.usage)} / ${fmtMetricAmt(m.level, m.unit)}` : null;
      summaryText = rawPairText ? `${pctText} of ${levelText} (${rawPairText})` : `${pctText} of ${levelText}`;
    } else {
      summaryText = `${pctText} of level`;
    }
  }

  return {
    id: m.id,
    label: m.label,
    usage: m.usage,
    level: m.level,
    unit: m.unit,
    shareLimit: m.shareLimit,
    shareUsage: m.shareUsage,
    pool: m.pool,
    minFloor: m.minFloor,
    tsMs,
    ageMs,
    isFresh5m,
    floorProtected,
    pctOfLevel,
    clampedFraction,
    state,
    tone,
    pctText,
    levelText,
    rawPairText,
    summaryText,
  };
}

function seriesDimVal(pt: GuardrailSeriesPoint, dk: GuardrailDimKey): readonly [number, number] {
  if (dk === 'qps') return [pt.mineQps, pt.poolQps];
  return dk === 'input_tps' ? [pt.mineInTps, pt.poolInTps] : [pt.mineOutTps, pt.poolOutTps];
}

function computeSnapshotDrop5m(
  snapshots: readonly QuotaSnapshotInput[],
  nowMs: number,
  constraintId?: string | null,
): readonly [number, number] | null {
  const cutoff = nowMs - WINDOW_5M_MS;
  const maxTs = nowMs + WINDOW_5M_SKEW_MS;
  const pts: Array<readonly [number, number, number | null]> = [];
  for (const s of snapshots) {
    if (constraintId !== undefined && constraintId !== null && s.constraint_id !== constraintId) continue;
    const f = cleanUnitFraction(s.remaining_fraction);
    if (f === null || !Number.isFinite(s.ts_ms) || s.ts_ms < cutoff || s.ts_ms > maxTs) continue;
    pts.push([s.ts_ms, f, s.reset_at_ms ?? null]);
  }
  if (pts.length < 2) return null;
  pts.sort((a, b) => a[0] - b[0]);
  let seg: Array<readonly [number, number, number | null]> = [];
  for (const pt of pts) {
    const prev = seg[seg.length - 1];
    const resetShifted =
      prev !== undefined &&
      prev[2] !== null &&
      pt[2] !== null &&
      Math.abs(pt[2] - prev[2]) > 60_000;
    if (resetShifted || (prev && pt[1] > prev[1] + 1e-4)) seg = [];
    seg.push(pt);
  }
  if (seg.length < 2 || seg[seg.length - 1]![0] <= seg[0]![0]) return null;
  return [round2(Math.max(0, (seg[0]![1] - seg[seg.length - 1]![1]) * 100)), seg[seg.length - 1]![0]];
}

function isBetterMetric5m(candidate: ProjectedMetric5m, current: ProjectedMetric5m | null): boolean {
  if (candidate.pctOfLevel === null) return false;
  if (current === null || current.pctOfLevel === null) return true;
  if (candidate.state === 'blocked' && current.state !== 'blocked') return true;
  if (current.state === 'blocked' && candidate.state !== 'blocked') return false;
  if (Math.abs(candidate.pctOfLevel - current.pctOfLevel) > 1e-6) return candidate.pctOfLevel > current.pctOfLevel;
  return (candidate.shareUsage ?? -1) > (current.shareUsage ?? -1) + 1e-9;
}

function projectBucketMetrics5m(args: {
  readonly constraints: readonly QuotaConstraint[];
  readonly isUnmetered: boolean;
  readonly window: string;
  readonly capacity: number | null;
  readonly capacityUnit: string;
  readonly rawRem: number | null;
  readonly remainingUnitsEst: number | null;
  readonly windowExpired: boolean;
  readonly updatedMs: number;
  readonly staleAfterMs?: number;
  readonly rpmLimit: number | null;
  readonly tpmLimit: number | null;
  readonly qpsLimit?: number | null;
  readonly guardrail: QuotaGuardrail | null;
  readonly rawMetrics5m: readonly QuotaMetric5m[];
  readonly bucketSnapshots: readonly QuotaSnapshotInput[];
  readonly primaryConstraintId?: string | null;
  readonly uStats: Usage5mSlice;
  readonly nowMs: number;
}): readonly ProjectedMetric5m[] {
  const { constraints, isUnmetered, guardrail, rawMetrics5m, uStats, nowMs } = args;
  if (isUnmetered) return [];
  const staleAfterMs =
    args.staleAfterMs !== undefined && Number.isFinite(args.staleAfterMs) && args.staleAfterMs > 0
      ? args.staleAfterMs
      : DEFAULT_QUOTA_STALE_AFTER_MS;
  const collectorUpdatedMs =
    args.updatedMs > 0
      ? args.updatedMs
      : guardrail && guardrail.updatedMs > 0
        ? guardrail.updatedMs
        : null;
  const guardrailBaseTs =
    guardrail?.sampleTsMs ??
    (guardrail && guardrail.updatedMs > 0 ? guardrail.updatedMs : args.updatedMs > 0 ? args.updatedMs : null);
  const fallbackTs = guardrailBaseTs ?? (args.updatedMs > 0 ? args.updatedMs : null);

  const out: ProjectedMetric5m[] = [];
  const seen = new Set<string>();
  for (const m of rawMetrics5m) {
    seen.add(m.id);
    out.push(projectSingleMetric5m(m, fallbackTs, nowMs, undefined, collectorUpdatedMs, staleAfterMs));
  }

  if (guardrail) {
    const freshSeries = (guardrail.series24h ?? []).filter((pt) => isFresh5mTimestamp(pt.tsMs, nowMs));
    const baseFresh = isFresh5mTimestamp(guardrailBaseTs, nowMs, collectorUpdatedMs, staleAfterMs);
    for (const dk of DIM_KEYS) {
      if (seen.has(dk)) continue;
      seen.add(dk);
      const d = guardrail.dims[dk];
      if (
        d.shareFraction <= 0 &&
        d.minFloor <= 0 &&
        d.effectiveCeiling <= 0 &&
        d.pool <= 0 &&
        d.mine <= 0
      ) {
        continue;
      }
      let mine = d.mine;
      let pool = d.pool;
      let level = d.effectiveCeiling;
      let explicitRatio: number | null = d.effectiveCeiling > 0 ? d.proximity : null;
      let tsMs = guardrailBaseTs;
      if (freshSeries.length > 0) {
        let bestPt: GuardrailSeriesPoint | null = null;
        let bestRatio = baseFresh && explicitRatio !== null ? explicitRatio : -1;
        for (const pt of freshSeries) {
          const [sm, sp] = seriesDimVal(pt, dk);
          const ceil = Math.max(d.minFloor, d.shareFraction * sp);
          const r = ceil > 0 ? sm / ceil : sm > 0 ? Number.POSITIVE_INFINITY : 0;
          if (r > bestRatio + 1e-12 || (bestPt !== null && Math.abs(r - bestRatio) <= 1e-12 && pt.tsMs > bestPt.tsMs)) {
            bestPt = pt;
            bestRatio = r;
          }
        }
        if (bestPt !== null) {
          [mine, pool] = seriesDimVal(bestPt, dk);
          level = Math.max(d.minFloor, d.shareFraction * pool);
          explicitRatio = level > 0 ? mine / level : null;
          tsMs = bestPt.tsMs;
        }
      }
      const shareUsage = pool > 0 ? mine / pool : mine === 0 && d.shareFraction > 0 ? 0 : null;
      out.push(
        projectSingleMetric5m(
          {
            id: dk,
            label: DIM_DISPLAY_LABELS[dk],
            usage: mine,
            level,
            unit: dk === 'qps' ? 'req/s' : 'tok/s',
            shareLimit: d.shareFraction,
            shareUsage,
            pool,
            minFloor: d.minFloor > 0 ? d.minFloor : null,
            tsMs,
          },
          fallbackTs,
          nowMs,
          explicitRatio,
          collectorUpdatedMs,
          staleAfterMs,
        ),
      );
    }
  }
  if (out.length > 0) return out;

  const winMins = WINDOW_5M_MS / 60_000;
  const winSecs = WINDOW_5M_MS / 1_000;
  const winDurMs = parseWindowDurationMs(args.window);
  const unitLc = args.capacityUnit.trim().toLowerCase();
  const push = (id: string, label: string, usage: number, level: number, unit: string | null, tsMs: number | null): void => {
    out.push(
      projectSingleMetric5m(
        plainMetric5m(id, label, usage, level, unit, tsMs),
        fallbackTs,
        nowMs,
        undefined,
        collectorUpdatedMs,
        staleAfterMs,
      ),
    );
  };

  const hasRate = constraints.some((c) => c.kind === 'rate_limit');
  const hasRolling = constraints.some((c) => c.kind === 'rolling_budget');
  if (hasRate && uStats.has5m) {
    if (args.rpmLimit !== null) push('rpm', 'RPM', uStats.req5m / winMins, args.rpmLimit, 'rpm', uStats.latest5mTsMs);
    if (args.tpmLimit !== null) push('tpm', 'TPM', uStats.tok5m / winMins, args.tpmLimit, 'tpm', uStats.latest5mTsMs);
    if (args.qpsLimit !== undefined && args.qpsLimit !== null) {
      push('qps', 'QPS', uStats.req5m / winSecs, args.qpsLimit, 'req/s', uStats.latest5mTsMs);
    }
  }
  if (hasRolling && !args.windowExpired) {
    if (args.rawRem !== null && winDurMs !== null && winDurMs <= WINDOW_5M_MS) {
      const cap = args.capacity !== null && args.capacity > 0 && args.remainingUnitsEst !== null ? args.capacity : null;
      push('window', args.capacityUnit || 'Window usage', cap !== null ? Math.max(0, cap - args.remainingUnitsEst!) : round2((1 - args.rawRem) * 100), cap ?? 100, cap !== null ? args.capacityUnit || null : '%', fallbackTs);
    } else if (uStats.has5m && args.capacity !== null) {
      if (unitLc === '' || unitLc === 'req' || unitLc === 'reqs' || unitLc === 'requests') {
        push('requests', 'Requests', uStats.req5m, args.capacity, args.capacityUnit || 'req', uStats.latest5mTsMs);
      } else if (unitLc === 'tok' || unitLc === 'tokens') {
        push('tokens', 'Tokens', uStats.tok5m, args.capacity, args.capacityUnit, uStats.latest5mTsMs);
      }
    } else if (out.length === 0) {
      const drop = computeSnapshotDrop5m(args.bucketSnapshots, nowMs, args.primaryConstraintId);
      if (drop !== null) push('burn_5m', '5m consumption', drop[0], 100, '%', drop[1]);
    }
  }
  return out;
}

const DEFAULT_QUOTA_TARGET_PARAMS: Readonly<Record<string, string>> = frz({ view: 'quota' });

function cleanThresholdPct(v: unknown): number | null {
  const n = finiteNum(v);
  return n !== null && n > 0 && n <= 100 ? round2(n) : null;
}

function isSafeQuotaTargetRoute(raw: string): boolean {
  for (const prefix of ['?view=quota', '?view=guardrails']) {
    if (raw.startsWith(prefix)) {
      const rest = raw.slice(prefix.length);
      return rest.length === 0 || rest.startsWith('&');
    }
  }
  return false;
}

/** Builds a validated single-action in-app `?view=quota` route (never attaches `focus=`/`pool=` so dial clicks never auto-open a slide-over). */
function buildQuotaTarget(
  pool: string | null,
  _poolKind?: QuotaPoolKind,
  rawRoute?: string | null,
  _windowHint?: string | null,
): { readonly targetPool: string | null; readonly targetUrl: string; readonly targetParams: Readonly<Record<string, string>> } {
  const cleanPool = pool && pool.trim() ? pool.trim() : null;
  const route = typeof rawRoute === 'string' ? rawRoute.trim() : '';
  if (route && isSafeQuotaTargetRoute(route)) {
    const sp = new URLSearchParams(route.slice(1));
    const params: Record<string, string> = { view: 'quota' };
    if (sp.get('view') === 'guardrails' && !sp.get('tab') && !sp.get('scope')) params['tab'] = 'slots';
    for (const [k, v] of sp.entries()) {
      // Never auto-open a slide-over drawer from topbar dial navigation.
      if (k === 'view' || k === 'focus' || k === 'pool' || !isSafeRecordKey(k) || !v) continue;
      params[k] = v;
    }
    const out = new URLSearchParams();
    out.set('view', 'quota');
    for (const [k, v] of Object.entries(params)) {
      if (k !== 'view') out.set(k, v);
    }
    return {
      targetPool: cleanPool,
      targetUrl: `?${out.toString()}`,
      targetParams: frz(params),
    };
  }
  return {
    targetPool: cleanPool,
    targetUrl: '?view=quota',
    targetParams: DEFAULT_QUOTA_TARGET_PARAMS,
  };
}

function canonCapUnit(raw: string | null | undefined): string | null {
  const u = (raw ?? '').trim();
  if (!u) return null;
  const lc = u.toLowerCase();
  if (lc === 'request' || lc === 'requests' || lc === 'reqs') return 'req';
  if (lc === 'token' || lc === 'tokens') return 'tok';
  return u;
}

function fmtCapPair(used: number, cap: number, rawUnit: string | null): string {
  const unit = canonCapUnit(rawUnit);
  if (unit === '%') return `${formatCompactPct(round2(used))} / ${formatCompactPct(round2(cap))}`;
  return `${formatSI(used)} / ${fmtMetricAmt(cap, unit)}`;
}

/** Parses and validates a vendor-neutral `QuotaProfileMeta.dial` plugin signal, or returns `null`. */
function parseQuotaDialSignal(raw: unknown): QuotaDialSignal | null {
  if (!isRecord(raw)) return null;
  const source = strOf(raw['source']);
  if (!source || source.toLowerCase() === QUOTA_DIAL_DEFAULT_MODE) return null;
  const value = nonNegNum(raw['value']);
  const cap = nonNegNum(raw['cap']);
  const ratio = nonNegNum(raw['ratio']);
  const unit = strOf(raw['unit']) || null;
  const label = strOf(raw['label']) || null;
  const window = strOf(raw['window']) || null;
  const tsMs = posTimestamp(raw['tsMs']);
  const staleRaw = finiteNum(raw['staleAfterMs']);
  const staleAfterMs = staleRaw !== null && staleRaw > 0 ? Math.trunc(staleRaw) : null;
  const targetPool = strOf(raw['targetPool']) || null;
  const routeRaw = strOf(raw['targetRoute']);
  const targetRoute = routeRaw && isSafeQuotaTargetRoute(routeRaw) ? routeRaw : null;
  let warnPct = cleanThresholdPct(raw['warnPct']);
  let dangerPct = cleanThresholdPct(raw['dangerPct']);
  if (warnPct !== null && dangerPct !== null && warnPct > dangerPct) {
    warnPct = null;
    dangerPct = null;
  }
  return {
    source,
    value,
    cap,
    ratio,
    unit,
    label,
    window,
    tsMs,
    staleAfterMs,
    targetPool,
    targetRoute,
    warnPct,
    dangerPct,
  };
}

/** Projects a bucket's `QuotaDialSignal` against `nowMs` with strict freshness and zero-cap safety. */
export function projectQuotaDialSignal(
  sig: QuotaDialSignal | null,
  ctx: {
    readonly bucketKey: string;
    readonly poolKind: QuotaPoolKind;
    readonly updatedMs: number;
    readonly staleAfterMs: number;
    readonly window: string;
    readonly nowMs: number;
  },
): ProjectedDialSignal | null {
  if (!sig) return null;
  const staleAfterMs = sig.staleAfterMs ?? ctx.staleAfterMs;
  const tsMs = sig.tsMs ?? (ctx.updatedMs > 0 ? ctx.updatedMs : null);
  const ageMs = tsMs !== null ? Math.max(0, ctx.nowMs - tsMs) : null;
  const isFresh =
    tsMs !== null &&
    tsMs > 0 &&
    tsMs <= ctx.nowMs + WINDOW_5M_SKEW_MS &&
    ctx.nowMs - tsMs <= staleAfterMs;
  const dangerPct = sig.dangerPct ?? Math.max(DEFAULT_DIAL_DANGER_PCT, sig.warnPct ?? 0);
  const warnPct = Math.min(sig.warnPct ?? DEFAULT_DIAL_WARN_PCT, dangerPct);
  const value = sig.value ?? null;
  const cap = sig.cap ?? null;
  const unit = sig.unit ?? null;
  const label = sig.label ?? null;
  const window = sig.window ?? (ctx.window || null);
  const blocked = cap === 0 && (sig.ratio === undefined || sig.ratio === null);

  let proximityPct: number | null = null;
  let clampedFraction: number | null = null;
  let state: Metric5mState = 'unknown';
  let tone: QuotaTone = 'neutral';
  let pctText: string = MISSING_VALUE;
  let usagePairText: string | null = null;
  let summaryText: string = MISSING_VALUE;

  const hasSample = blocked || sig.ratio != null || (value !== null && cap !== null && cap > 0);
  if (!hasSample && tsMs === null) {
    state = 'unknown';
  } else if (!isFresh) {
    state = 'stale';
    const staleAge = tsMs !== null ? formatAgeText(ageMs, ctx.nowMs, tsMs) : 'awaiting sample';
    summaryText = `${MISSING_VALUE} · Stale (${staleAge})`;
  } else if (blocked) {
    state = 'blocked';
    tone = 'danger';
    proximityPct = 100;
    clampedFraction = 1;
    pctText = 'Blocked';
    const zeroCap = unit === '%' ? '0% cap' : `${fmtMetricAmt(0, canonCapUnit(unit))} cap`;
    usagePairText = value !== null && value > 0 ? fmtCapPair(value, 0, unit) : null;
    summaryText = usagePairText ? `Blocked · ${zeroCap} (${usagePairText})` : `Blocked · ${zeroCap}`;
  } else {
    const rawRatio =
      sig.ratio != null && Number.isFinite(sig.ratio) && sig.ratio >= 0
        ? sig.ratio
        : value !== null && cap !== null && cap > 0
          ? value / cap
          : null;
    if (rawRatio !== null && Number.isFinite(rawRatio) && rawRatio >= 0) {
      proximityPct = round2(rawRatio * 100);
      clampedFraction = round4(Math.min(1, Math.max(0, rawRatio)));
      state = proximityPct >= dangerPct ? 'danger' : proximityPct >= warnPct ? 'warn' : 'ok';
      tone = state;
      pctText = formatCompactPct(proximityPct);
      if (value !== null && cap !== null && cap > 0) usagePairText = fmtCapPair(value, cap, unit);
      summaryText = usagePairText ? `${pctText} of cap (${usagePairText})` : `${pctText} of cap`;
    }
  }

  const target = buildQuotaTarget(sig.targetPool ?? ctx.bucketKey, ctx.poolKind, sig.targetRoute, window);
  return {
    source: sig.source,
    value,
    cap,
    unit,
    label,
    window,
    tsMs,
    ageMs,
    staleAfterMs,
    isFresh,
    warnPct,
    dangerPct,
    proximityPct,
    clampedFraction,
    state,
    tone,
    pctText,
    usagePairText,
    summaryText,
    targetPool: target.targetPool ?? ctx.bucketKey,
    targetUrl: target.targetUrl,
    targetParams: target.targetParams,
  };
}

export interface BucketCapProjection {
  readonly pct: number | null;
  readonly fraction: number | null;
  readonly pairText: string | null;
  readonly summaryText: string | null;
  readonly metricLabel: string | null;
  readonly windowLabel: string | null;
  readonly blocked: boolean;
}

/** Projects a profile's compositional cap proximity (`used / cap`) across all active constraints. */
function projectBucketCapProximity(args: {
  readonly constraintRows: readonly ProjectedConstraintRow[];
  readonly isUnmetered: boolean;
  readonly hasMeteredConstraint: boolean;
  readonly isStale: boolean;
  readonly windowExpired: boolean;
  readonly hasStale5m: boolean;
  readonly window: string;
  readonly capacity: number | null;
  readonly capacityUnit: string;
  readonly remainingFraction: number | null;
  readonly rawUnits: number | null;
  readonly explicitUsed: number | null;
  readonly rpmLimit: number | null;
  readonly tpmLimit: number | null;
  readonly utilizationPct15m: number | null;
  readonly maxMetric5m: ProjectedMetric5m | null;
  readonly maxProximity: number | null;
  readonly dominantDim: GuardrailDimKey | null;
}): BucketCapProjection {
  const empty: BucketCapProjection = {
    pct: null, fraction: null, pairText: null, summaryText: null, metricLabel: null, windowLabel: null, blocked: false,
  };
  const { constraintRows, maxMetric5m } = args;
  if (args.isUnmetered || (!args.hasMeteredConstraint && maxMetric5m === null)) return empty;
  const winLabel = args.window || null;

  const fromPct = (
    pct: number,
    pairText: string | null,
    metricLabel: string | null,
    windowLabel: string | null,
    customSummary?: string,
  ): BucketCapProjection => {
    const clean = round2(Math.max(0, pct));
    const pctText = formatCompactPct(clean);
    return {
      pct: clean,
      fraction: round4(Math.min(1, clean / 100)),
      pairText,
      summaryText: customSummary ?? (pairText ? `${pctText} of cap (${pairText})` : `${pctText} of cap`),
      metricLabel,
      windowLabel,
      blocked: false,
    };
  };

  const fromBlocked = (unit: string | null, label: string | null, windowLabel: string | null, custom?: string): BucketCapProjection => ({
    pct: 100,
    fraction: 1,
    pairText: null,
    summaryText: custom ?? `Blocked · ${unit === '%' ? '0% cap' : `${fmtMetricAmt(0, canonCapUnit(unit))} cap`}`,
    metricLabel: label,
    windowLabel,
    blocked: true,
  });

  let best: BucketCapProjection = empty;
  const consider = (cand: BucketCapProjection): void => {
    if (cand.pct === null) return;
    if (cand.blocked || best.pct === null || (!best.blocked && cand.pct > best.pct + 1e-6)) {
      best = cand;
    }
  };

  const hasGuardrail =
    constraintRows.some((r) => r.kind === 'shared_pool_guardrail') ||
    constraintRows.length === 0;
  const hasRollingBudget = constraintRows.some((r) => r.kind === 'rolling_budget');
  if (
    maxMetric5m !== null &&
    maxMetric5m.pctOfLevel !== null &&
    (hasGuardrail || (maxMetric5m.id !== 'burn_5m' && !(hasRollingBudget && maxMetric5m.id === 'share')))
  ) {
    consider(
      maxMetric5m.state === 'blocked'
        ? fromBlocked(maxMetric5m.unit, maxMetric5m.label, hasGuardrail ? '5m' : winLabel || '5m', hasGuardrail ? maxMetric5m.summaryText : undefined)
        : fromPct(
            maxMetric5m.pctOfLevel,
            maxMetric5m.rawPairText,
            maxMetric5m.label,
            hasGuardrail ? '5m' : winLabel || '5m',
            hasGuardrail ? maxMetric5m.summaryText : undefined,
          ),
    );
  }

  if (!args.isStale) {
    for (const row of constraintRows) {
      if (row.kind === 'unmetered' || row.windowExpired) continue;
      if (row.health === 'blocked') {
        consider(fromBlocked(row.unit || null, row.label, row.windowLabel || winLabel, row.primaryText));
        continue;
      }
      if (row.kind === 'shared_pool_guardrail') {
        if (!args.hasStale5m && args.maxProximity !== null) {
          consider(fromPct(args.maxProximity * 100, null, args.dominantDim ? DIM_DISPLAY_LABELS[args.dominantDim] : row.label, row.windowLabel || '5m'));
        } else if (!args.hasStale5m && row.proximityPct !== null) {
          consider(fromPct(row.proximityPct, null, row.label, row.windowLabel || '5m'));
        }
        continue;
      }
      if (row.limitUnits === 0 && (row.kind === 'rolling_budget' || row.kind === 'credit_balance')) {
        consider(fromBlocked(row.unit || null, row.label, row.windowLabel || winLabel));
        continue;
      }
      if (row.proximityPct !== null) {
        const pair =
          row.limitUnits !== null && row.limitUnits > 0 && row.remainingUnits !== null && row.unit !== 'fraction' && row.unit !== '%'
            ? fmtCapPair(Math.max(0, row.limitUnits - row.remainingUnits), row.limitUnits, row.unit || null)
            : null;
        const metricLbl = row.label && row.label !== row.id ? row.label : null;
        consider(fromPct(row.proximityPct, pair, metricLbl, row.windowLabel || winLabel));
      }
    }
    if (args.rpmLimit === 0) consider(fromBlocked('rpm', 'RPM', winLabel || '1m'));
    if (args.tpmLimit === 0) consider(fromBlocked('tpm', 'TPM', winLabel || '1m'));
    if (args.utilizationPct15m !== null) {
      consider(fromPct(args.utilizationPct15m, null, null, winLabel || '15m'));
    }
  }

  return best;
}

function pillMarkers(
  health: QuotaHealth,
  severity: QuotaSeverity,
): { readonly marker: QuotaMarker; readonly glyph: QuotaChromeGlyph | undefined; readonly word: string } {
  const marker: QuotaMarker =
    health === 'blocked' ? 'blocked'
    : severity === 'danger' ? 'dot'
    : severity === 'warn' ? 'triangle'
    : severity === 'stale' ? 'ring'
    : 'none';
  const glyph: QuotaChromeGlyph | undefined =
    severity === 'danger' ? 'dot' : severity === 'warn' ? 'triangle' : severity === 'stale' ? 'ring' : undefined;
  const word =
    health === 'blocked' ? 'blocked'
    : health === 'exhausted' ? 'exhausted'
    : severity === 'danger' ? 'critical'
    : severity === 'warn' ? 'warning'
    : severity === 'stale' ? 'stale'
    : 'healthy';
  return { marker, glyph, word };
}

function makePillState(
  overrides: Partial<QuotaPillState> & Pick<QuotaPillState, 'headlineText' | 'subheadlineText' | 'ariaLabel' | 'tooltip'>,
): QuotaPillState {
  const base = buildQuotaTarget(null);
  return {
    health: 'ok',
    severity: 'ok',
    tone: 'neutral',
    marker: 'none',
    glyph: undefined,
    dialMode: 'default',
    dialSource: null,
    gaugeFraction: null,
    capProximityPct: null,
    metricLabel: null,
    windowLabel: null,
    governingBucket: null,
    ...base,
    worstBucket: null,
    popoverBuckets: [],
    hasStale: false,
    eligibleCount: 0,
    totalBuckets: 0,
    ...overrides,
  };
}

function comparePluginDialBuckets(a: ProjectedBucket, b: ProjectedBucket): number {
  const da = a.dial!;
  const db = b.dial!;
  const rank = (d: ProjectedDialSignal): number =>
    d.state === 'blocked' ? 3 : d.isFresh && d.proximityPct !== null ? 2 : d.state === 'stale' ? 1 : 0;
  const rDiff = rank(db) - rank(da);
  if (rDiff !== 0) return rDiff;
  const pDiff = (db.proximityPct ?? -1) - (da.proximityPct ?? -1);
  if (Math.abs(pDiff) > 1e-6) return pDiff;
  return (db.tsMs ?? 0) - (da.tsMs ?? 0) || a.bucketKey.localeCompare(b.bucketKey);
}

function resolveAutoPluginDialSource(
  candidates: readonly ProjectedBucket[],
  models: readonly ProjectedModel[],
  defaultModel: string | null,
): string | null {
  const defModel = models.find((m) => m.isDefault) ?? null;
  if (!defaultModel && !defModel) return null;
  const ownBucket = candidates.find((b) => b.models.some((m) => m.isDefault)) ?? null;
  if (ownBucket?.dial) return ownBucket.dial.source;
  if (defModel?.slotId) {
    const slotMatch = candidates.find(
      (b) => b.dial !== null && (b.guardrail?.slotId === defModel.slotId || b.bucketKey === `slot:${defModel.slotId}`),
    );
    if (slotMatch?.dial) return slotMatch.dial.source;
  }
  const spec = defaultModel ?? defModel?.id ?? '';
  const sep = spec.search(/[:/]/);
  const defProvider = (defModel?.provider || (sep > 0 ? spec.slice(0, sep) : '')).trim().toLowerCase();
  if (!defProvider) return null;
  const exact = candidates.find((b) => b.dial !== null && b.dial.source.toLowerCase() === defProvider);
  if (exact?.dial) return exact.dial.source;
  if (ownBucket !== null && ownBucket.hasMeteredConstraint && !ownBucket.isUnmetered) return null;
  const sources = new Set<string>();
  let canonical: string | null = null;
  for (const b of candidates) {
    if (b.dial && b.provider.toLowerCase() === defProvider) {
      sources.add(b.dial.source.toLowerCase());
      canonical = b.dial.source;
    }
  }
  return sources.size === 1 ? canonical : null;
}

export function buildPluginWiredPill(
  source: string,
  sourceBuckets: readonly ProjectedBucket[],
  totalBuckets: number,
  nowMs: number,
): QuotaPillState {
  const ordered = [...sourceBuckets].sort(comparePluginDialBuckets);
  const popoverBuckets = ordered.slice(0, 5);
  const eligibleCount = ordered.length;
  const fresh = ordered.filter((b) => b.dial !== null && b.dial.isFresh && b.dial.proximityPct !== null);
  const stale = ordered.filter((b) => b.dial?.state === 'stale');
  const blocked =
    ordered.find(
      (b) => b.dial?.state === 'blocked' || b.circuitRemainingMs !== null || (b.health === 'blocked' && b.dial?.isFresh),
    ) ?? null;

  if (fresh.length > 0 || blocked !== null) {
    const win = blocked ?? fresh[0]!;
    const sig = win.dial!;
    const isBlocked = blocked !== null;
    const pct = isBlocked && sig.proximityPct === null ? 100 : sig.proximityPct!;
    const health: QuotaHealth = isBlocked ? 'blocked' : sig.state === 'danger' || sig.state === 'warn' ? sig.state : 'ok';
    const severity: QuotaSeverity = health === 'blocked' || health === 'danger' ? 'danger' : health === 'warn' ? 'warn' : 'ok';
    const { marker, glyph, word } = pillMarkers(health, severity);
    const headlineText =
      isBlocked && sig.state !== 'blocked'
        ? (sig.proximityPct !== null ? `Blocked · ${sig.summaryText}` : 'Blocked')
        : sig.summaryText;
    const attrParts = sig.label ? [win.displayName, sig.label] : [win.displayName];
    const winSuffix = sig.window ? ` (${sig.window})` : '';
    const subheadlineText =
      isBlocked && sig.state !== 'blocked' && win.reasonText
        ? `${win.displayName} · ${win.reasonText}`
        : (sig.window ? [...attrParts, sig.window] : attrParts).join(' · ');
    const attrText = `${attrParts.join(' · ')}${winSuffix}`;
    return makePillState({
      health,
      severity,
      tone: severity,
      marker,
      glyph,
      dialMode: 'plugin',
      dialSource: sig.source,
      gaugeFraction: isBlocked ? 1 : (sig.clampedFraction ?? round4(Math.min(1, Math.max(0, pct / 100)))),
      capProximityPct: pct,
      metricLabel: sig.label,
      windowLabel: sig.window,
      governingBucket: win,
      targetPool: sig.targetPool,
      targetUrl: sig.targetUrl,
      targetParams: sig.targetParams,
      headlineText,
      subheadlineText,
      ariaLabel: `Quota: ${headlineText}, ${attrText}, ${word}`,
      tooltip: `Quota · ${headlineText} · ${attrText}`,
      worstBucket: win,
      popoverBuckets,
      hasStale: stale.length > 0,
      eligibleCount,
      totalBuckets,
    });
  }

  if (stale.length > 0) {
    const worst = stale[0]!;
    const sig = worst.dial!;
    const age = sig.tsMs !== null ? formatAgeText(sig.ageMs, nowMs, sig.tsMs) : worst.freshnessText;
    const label = `${worst.displayName}${sig.window ? ` (${sig.window})` : ''}`;
    const { marker, glyph } = pillMarkers('stale', 'stale');
    return makePillState({
      health: 'stale',
      severity: 'stale',
      marker,
      glyph,
      dialMode: 'plugin',
      dialSource: sig.source,
      metricLabel: sig.label,
      windowLabel: sig.window,
      governingBucket: worst,
      targetPool: sig.targetPool,
      targetUrl: sig.targetUrl,
      targetParams: sig.targetParams,
      headlineText: MISSING_VALUE,
      subheadlineText: `Stale · ${label} (${age})`,
      ariaLabel: `Quota: stale, ${label} (${age})`,
      tooltip: `Quota · ${MISSING_VALUE} (stale · ${label}: ${age})`,
      worstBucket: worst,
      popoverBuckets,
      hasStale: true,
      eligibleCount,
      totalBuckets,
    });
  }

  const primary = ordered[0] ?? null;
  const sig = primary?.dial ?? null;
  const label = `${primary ? primary.displayName : source}${sig?.window ? ` (${sig.window})` : ''}`;
  return makePillState({
    dialMode: 'plugin',
    dialSource: sig?.source ?? source,
    metricLabel: sig?.label ?? null,
    windowLabel: sig?.window ?? null,
    governingBucket: primary,
    ...(sig ? { targetPool: sig.targetPool, targetUrl: sig.targetUrl, targetParams: sig.targetParams } : {}),
    headlineText: MISSING_VALUE,
    subheadlineText: `No usage reported · ${label}`,
    ariaLabel: `Quota: no usage reported for ${label}`,
    tooltip: `Quota · ${MISSING_VALUE} (no usage reported · ${label})`,
    worstBucket: primary,
    popoverBuckets,
    eligibleCount,
    totalBuckets,
  });
}

export function compareBucketsByRisk(a: ProjectedBucket, b: ProjectedBucket): number {
  if (a.sortRank !== b.sortRank) return a.sortRank - b.sortRank;
  const aEta = a.etaHrs ?? Infinity;
  const bEta = b.etaHrs ?? Infinity;
  if (aEta !== bEta) return aEta - bEta;
  const aRem = a.remainingPct ?? Infinity;
  const bRem = b.remainingPct ?? Infinity;
  if (aRem !== bRem) return aRem - bRem;
  const p5 = (b.maxUsage5mPct ?? -1) - (a.maxUsage5mPct ?? -1);
  if (Math.abs(p5) > 1e-6) return p5;
  const pr = (b.maxProximity ?? -1) - (a.maxProximity ?? -1);
  if (pr !== 0) return pr;
  if (a.isStale !== b.isStale) return a.isStale ? -1 : 1;
  return a.displayName.localeCompare(b.displayName) || a.bucketKey.localeCompare(b.bucketKey);
}

function resolveConfiguredPillOverride(
  buckets: readonly ProjectedBucket[],
  allNonHidden: readonly ProjectedBucket[],
  isActive: (b: ProjectedBucket) => boolean,
  models: readonly ProjectedModel[],
  defaultModel: string | null,
  quotaDial: string | null,
  nowMs: number,
): QuotaPillState | { readonly dialSource: string | null; readonly nonHidden: readonly ProjectedBucket[] } {
  const totalBuckets = allNonHidden.length;
  const explicit = quotaDial?.trim() || null;
  const forceDefault = explicit !== null && explicit.toLowerCase() === QUOTA_DIAL_DEFAULT_MODE;
  let dialSource: string | null = null;
  if (explicit && !forceDefault) {
    const lc = explicit.toLowerCase();
    const bySource = allNonHidden.filter((b) => isActive(b) && b.dial !== null && b.dial.source.toLowerCase() === lc);
    if (bySource.length > 0) return buildPluginWiredPill(explicit, bySource, totalBuckets, nowMs);
    const byProv = allNonHidden.filter((b) => b.provider.toLowerCase() === lc);
    const byProvDial = byProv.filter((b) => isActive(b) && b.dial !== null);
    if (byProvDial.length > 0) return buildPluginWiredPill(byProvDial[0]!.dial!.source, byProvDial, totalBuckets, nowMs);
    if (byProv.length === 0) return buildPluginWiredPill(explicit, [], totalBuckets, nowMs);
    dialSource = lc;
  } else if (!forceDefault) {
    const active = allNonHidden.filter(isActive);
    const auto = resolveAutoPluginDialSource(active, models, defaultModel);
    if (auto) {
      const lc = auto.toLowerCase();
      const matched = active.filter((b) => b.dial !== null && b.dial.source.toLowerCase() === lc);
      if (matched.length > 0) return buildPluginWiredPill(auto, matched, totalBuckets, nowMs);
    }
  }
  const nonHidden = dialSource ? allNonHidden.filter((b) => b.provider.toLowerCase() === dialSource) : allNonHidden;
  if (buckets.length === 0) {
    return makePillState({
      health: 'empty',
      dialSource,
      headlineText: MISSING_VALUE,
      subheadlineText: 'No model pools configured',
      ariaLabel: 'Quota: no model pools configured',
      tooltip: `Quota · ${MISSING_VALUE} (no pools configured)`,
    });
  }
  if (nonHidden.length > 0 && nonHidden.every((b) => b.isUnmetered)) {
    const topPools = [...nonHidden].sort(compareBucketsByRisk).slice(0, 5);
    return makePillState({
      health: 'unmetered',
      dialSource,
      headlineText: MISSING_VALUE,
      subheadlineText: 'Unmetered · no active limits',
      ariaLabel: 'Quota: unmetered, no active limits',
      tooltip: `Quota · ${MISSING_VALUE} (unmetered)`,
      worstBucket: topPools[0] ?? null,
      popoverBuckets: topPools,
      totalBuckets,
    });
  }
  return { dialSource, nonHidden };
}

const EXITED_AGENT_STATUSES = new Set(['retired', 'exited', 'dead', 'reaped', 'terminated']);
const OFFLINE_AGENT_STATUSES = new Set(['offline', 'stopped']);


function stripModelPrefix(raw: string): string {
  return raw.replace(/^model:/, '');
}

/**
 * Indexes live assigned and active agent counts by canonical model ID (excluding human actors,
 * retired/exited agents, and offline/stale ephemeral agents) so both primary and `slot:*` buckets
 * match the server-side observatory join.
 */
function indexAgentModelCounts(
  agents: readonly Readonly<Record<string, unknown>>[] | undefined,
  models: readonly Readonly<Record<string, unknown>>[] | undefined,
  nowMs: number,
): { readonly active: Map<string, number>; readonly assigned: Map<string, number> } {
  const active = new Map<string, number>();
  const assigned = new Map<string, number>();
  if (!agents?.length) return { active, assigned };

  const exactId = new Map<string, string>();
  const aliasToId = new Map<string, string>();
  const provBareToId = new Map<string, string>();
  for (const raw of models ?? []) {
    const r = unwrapRow(raw);
    const id = stripModelPrefix(strOf(r['id']));
    if (!id) continue;
    exactId.set(id, id);
    const slug = strOf(r['slug']);
    if (slug && !exactId.has(slug)) exactId.set(slug, id);
    const prov = strOf(r['provider']).toLowerCase();
    if (prov) {
      const bare = id.includes(':') ? id.slice(id.indexOf(':') + 1) : id;
      provBareToId.set(`${prov}:${bare}`, id);
      provBareToId.set(`${prov}:${id}`, id);
    }
    const meta = parseJsonRecord(r['meta']);
    for (const src of [r['aliases'], meta['aliases']]) {
      if (!Array.isArray(src)) continue;
      for (const a of src) {
        const key = strOf(a);
        if (key && !aliasToId.has(key)) aliasToId.set(key, id);
      }
    }
  }

  const resolveModelId = (needleRaw: string): string | null => {
    const needle = stripModelPrefix(needleRaw.trim());
    if (!needle) return null;
    const hit = exactId.get(needle) ?? aliasToId.get(needle);
    if (hit) return hit;
    const colon = needle.indexOf(':');
    const prov = colon > 0 ? needle.slice(0, colon).toLowerCase() : '';
    const afterColon = colon > 0 ? needle.slice(colon + 1) : needle;
    if (prov) {
      const ph = provBareToId.get(`${prov}:${afterColon}`) ?? exactId.get(afterColon) ?? aliasToId.get(afterColon);
      if (ph) return ph;
    }
    const slash = afterColon.lastIndexOf('/');
    if (slash > 0 && slash + 1 < afterColon.length) {
      const bare = afterColon.slice(slash + 1);
      const sh = (prov ? provBareToId.get(`${prov}:${bare}`) : undefined) ?? exactId.get(bare) ?? aliasToId.get(bare);
      if (sh) return sh;
    }
    return null;
  };

  const candidatesOf = (r: Readonly<Record<string, unknown>>, tags: readonly string[]): string[] => {
    const spec = isRecord(r['spec']) ? r['spec'] : null;
    const meta = parseJsonRecord(r['meta']);
    const out: string[] = [];
    const push = (v: unknown) => {
      const s = strOf(v);
      if (s && !out.includes(s)) out.push(s);
    };
    push(meta['resolved_model']);
    push(r['resolved_model']);
    push(meta['runtime_model']);
    push(r['runtime_model']);
    push(meta['active_model']);
    push(r['active_model']);
    push(r['model']);
    push(meta['model']);
    if (spec) push(spec['model']);
    for (const t of tags) {
      if (t.startsWith('model:')) push(t.slice(6));
    }
    push(meta['last_model']);
    const prov = strOf(r['provider']) || strOf(meta['provider']) || (spec ? strOf(spec['provider']) : '');
    if (!prov) return out;
    const withProv: string[] = [];
    for (const c of out) {
      if (!c.includes(':')) {
        const p = `${prov}:${c}`;
        if (!withProv.includes(p)) withProv.push(p);
      }
      if (!withProv.includes(c)) withProv.push(c);
    }
    return withProv;
  };

  const rowsById = new Map<string, { r: Readonly<Record<string, unknown>>; tags: string[] }>();
  const parsed: Array<{ id: string; r: Readonly<Record<string, unknown>>; tags: string[] }> = [];
  for (const raw of agents) {
    const r = unwrapRow(raw);
    const rawId = strOf(r['id']) || strOf(r['name']);
    if (!rawId || rawId.startsWith('human:')) continue;
    const id = rawId.replace(/^agent:/, '');
    const tags = Array.isArray(r['tags']) ? r['tags'].map((t) => strOf(t)).filter(Boolean) : [];
    if (!id || rowsById.has(id) || strOf(r['actor_kind']) === 'human' || tags.includes('human')) continue;
    const entry = { id, r, tags };
    parsed.push(entry);
    rowsById.set(id, entry);
  }

  for (const { r, tags } of parsed) {
    const aMeta = parseJsonRecord(r['meta']);
    const liveStatus = strOf(r['live_status']).toLowerCase();
    const rawStatus = (strOf(r['status']) || strOf(r['state'])).toLowerCase();
    const metaStatus = strOf(aMeta['status']).toLowerCase();
    const lifecycle = strOf(r['lifecycle']).toLowerCase();
    const retired =
      boolOf(r['retired']) === true ||
      boolOf(aMeta['retired']) === true ||
      tags.includes('retired') ||
      lifecycle === 'ephemeral_retired' ||
      EXITED_AGENT_STATUSES.has(liveStatus) ||
      EXITED_AGENT_STATUSES.has(rawStatus) ||
      EXITED_AGENT_STATUSES.has(metaStatus);
    if (retired) continue;

    const ephemeral =
      boolOf(r['ephemeral']) === true ||
      boolOf(aMeta['ephemeral']) === true ||
      tags.includes('ephemeral') ||
      lifecycle === 'ephemeral_active';
    const offline =
      boolOf(r['offline']) === true ||
      boolOf(aMeta['offline']) === true ||
      boolOf(aMeta['manually_stopped']) === true ||
      tags.includes('offline') ||
      OFFLINE_AGENT_STATUSES.has(liveStatus) ||
      OFFLINE_AGENT_STATUSES.has(rawStatus) ||
      OFFLINE_AGENT_STATUSES.has(metaStatus);
    const hbMs = posTimestamp(r['heartbeat_ms']) ?? posTimestamp(aMeta['heartbeat_ms']) ?? posTimestamp(aMeta['last_turn_ms']);
    const stale =
      boolOf(r['stale']) === true ||
      liveStatus === 'stale' ||
      (hbMs !== null && nowMs - hbMs > WINDOW_5M_MS);
    const onlineFlag = boolOf(r['online']);
    const pagedOut = boolOf(aMeta['paged_out']) === true || tags.includes('paged_out');
    if (ephemeral && !pagedOut && (offline || stale || onlineFlag === false)) continue;

    let cands = candidatesOf(r, tags);
    if (cands.length === 0) {
      const parentId =
        (strOf(r['parent_agent_id']) || strOf(aMeta['parent_agent_id']) || strOf(aMeta['parent_actor_id'])).replace(/^agent:/, '') ||
        (tags.find((t) => t.startsWith('fork_of:'))?.slice(8) ?? '');
      const parent = parentId ? rowsById.get(parentId) : undefined;
      if (parent) cands = candidatesOf(parent.r, parent.tags);
    }
    if (cands.length === 0) continue;
    let model = '';
    for (const c of cands) {
      const resolved = resolveModelId(c);
      if (resolved) {
        model = resolved;
        break;
      }
    }
    if (!model) model = stripModelPrefix(cands[0]!);
    if (!model) continue;

    assigned.set(model, (assigned.get(model) ?? 0) + 1);
    if (offline || stale || onlineFlag === false) continue;
    const status = liveStatus || rawStatus || metaStatus;
    const activeTurn = boolOf(aMeta['active_turn']);
    const hasWorkingOn = Boolean(strOf(r['working_on']));
    const isActive = status ? ACTIVE_AGENT_STATUSES.has(status) : hasWorkingOn || activeTurn === true;
    if (isActive) {
      active.set(model, (active.get(model) ?? 0) + 1);
    }
  }
  return { active, assigned };
}

function strList(raw: unknown): readonly string[] {
  if (!Array.isArray(raw)) return [];
  const out: string[] = [];
  const seen = new Set<string>();
  for (const item of raw) {
    const s = strOf(item);
    if (s && !seen.has(s)) {
      seen.add(s);
      out.push(s);
    }
  }
  return out;
}

function parseArrowTarget(text: string | null): string | null {
  if (!text) return null;
  const match = /->\s*([^\s,;)]+)/.exec(text);
  const target = match?.[1]?.trim() ?? '';
  return target.length > 0 ? target : null;
}

/** Extracts generic endpoint, routing-rewrite, and aggregate rate metadata from a `models` Store row. */
function parseModelEndpointMeta(
  row: Readonly<Record<string, unknown>>,
  meta: Readonly<Record<string, unknown>>,
): ProjectedModelEndpoint {
  const surfaces = strList(meta['surfaces']);
  const epSurfaces: string[] = [];
  const epSeen = new Set<string>();
  let endpointCount = 0;
  let epServing = '';
  let backingModel = '';
  let transport = '';
  if (Array.isArray(meta['endpoints'])) {
    for (const rawEp of meta['endpoints']) {
      if (!isRecord(rawEp)) continue;
      endpointCount += 1;
      const surf = strOf(rawEp['surface']);
      if (surf && !epSeen.has(surf)) {
        epSeen.add(surf);
        epSurfaces.push(surf);
      }
      if (!epServing) epServing = strOf(rawEp['serving_path']);
      if (!backingModel) backingModel = strOf(rawEp['backing_model']);
      if (!transport) transport = strOf(rawEp['transport']);
    }
  }
  const rewrites = strList(meta['rewrites']);
  const droppedFrom = strList(meta['dropped_from']);
  const probeDetail = strOf(row['probe_detail']) || null;
  const lastErr = strOf(row['last_error']) || null;
  const fallbackTarget =
    rewrites[0] ?? parseArrowTarget(probeDetail) ?? parseArrowTarget(lastErr);
  const isDropped =
    rewrites.length > 0 ||
    /\bdropped\s+(?:fallback|model|alias|in\s+favor)\b/i.test(
      probeDetail ?? '',
    ) ||
    (fallbackTarget !== null &&
      /\bdropped\b/i.test(`${probeDetail ?? ''} ${lastErr ?? ''}`));
  const servingPath =
    strOf(meta['serving_path_display']) ||
    strOf(meta['serving_path']) ||
    epServing ||
    null;

  return {
    surfaces,
    endpointSurfaces: epSurfaces,
    endpointCount,
    bucketDisplayName: strOf(row['bucket_display_name']) || null,
    metering: strOf(row['metering']) || null,
    probeDetail,
    rewrites,
    droppedFrom,
    fallbackTarget,
    isDropped,
    servingPath,
    backingModel: backingModel || null,
    transport: transport || null,
    aggregateRpm: nonNegNum(meta['aggregate_rpm']),
    aggregateThrottlePct: cleanPercent(meta['aggregate_throttle_pct']),
    sheddable: boolOf(meta['sheddable']) === true,
  };
}

export type SlotMetricKey = 'qps' | 'input_tps' | 'uncached_input_tps' | 'output_tps' | 'total_tps';
export type SlotPlotDimKey = SlotMetricKey | 'capacity_slots';
export type GuardrailEnforcement = 'ok' | 'warn' | 'throttled' | 'blocked';
export type GuardrailSourceStatus = 'available' | 'partial' | 'unavailable' | 'error';

export const SLOT_METRIC_KEYS: readonly SlotMetricKey[] = frz([
  'qps',
  'input_tps',
  'uncached_input_tps',
  'output_tps',
  'total_tps',
]);

export const SLOT_PLOT_DIM_KEYS: readonly SlotPlotDimKey[] = frz([...SLOT_METRIC_KEYS, 'capacity_slots']);

export interface SlotMetricMeta {
  readonly key: SlotMetricKey;
  readonly label: string;
  readonly shortLabel: string;
  readonly unit: 'req/s' | 'tok/s';
  readonly countUnit: 'req' | 'tok';
}

export const SLOT_METRIC_META: Readonly<Record<SlotMetricKey, SlotMetricMeta>> = frz({
  qps: frz({ key: 'qps', label: 'QPS', shortLabel: 'QPS', unit: 'req/s', countUnit: 'req' }),
  input_tps: frz({ key: 'input_tps', label: 'Input tok/s', shortLabel: 'Input', unit: 'tok/s', countUnit: 'tok' }),
  uncached_input_tps: frz({
    key: 'uncached_input_tps',
    label: 'Uncached input tok/s',
    shortLabel: 'Uncached',
    unit: 'tok/s',
    countUnit: 'tok',
  }),
  output_tps: frz({ key: 'output_tps', label: 'Output tok/s', shortLabel: 'Output', unit: 'tok/s', countUnit: 'tok' }),
  total_tps: frz({ key: 'total_tps', label: 'Total tok/s', shortLabel: 'Total', unit: 'tok/s', countUnit: 'tok' }),
});

export const SLOT_PLOT_DIM_META: Readonly<
  Record<SlotPlotDimKey, { readonly label: string; readonly shortLabel: string; readonly unit: string }>
> = frz({
  ...SLOT_METRIC_META,
  capacity_slots: frz({ label: 'Decode slots', shortLabel: 'Slots', unit: 'slots' }),
});

export interface MetricBoundRule {
  readonly minFloor: number;
  readonly shareFraction: number;
}

export interface GuardrailPolicyBounds {
  readonly windowSeconds: number;
  readonly minEndpointQps: number | null;
  readonly overloadErrorRateThreshold: number | null;
  readonly requireEndpointOverload: boolean;
  readonly minUserRequestsInWindow: number | null;
  readonly clampHours: number | null;
  readonly defaultShareFraction: number | null;
  readonly perMetric: Readonly<Partial<Record<SlotMetricKey, MetricBoundRule>>>;
}

export interface GuardrailFreqDim {
  readonly aboveFloorWindows: number;
  readonly aboveShareWindows: number;
  readonly aboveBothWindows: number;
  readonly trippedWindows: number;
  readonly closestProximity: number | null;
  readonly closestTsMs: number | null;
}

export interface GuardrailFrequency24h {
  readonly windowCount: number;
  readonly overloadedWindows: number;
  readonly volumeFloorWindows: number;
  readonly aboveFloorWindows: number;
  readonly aboveShareWindows: number;
  readonly aboveBothWindows: number;
  readonly trippedWindows: number;
  readonly perMetric: Readonly<Partial<Record<SlotMetricKey, GuardrailFreqDim>>>;
}

export interface GuardrailPeak24h {
  readonly bucketCount: number;
  readonly overloadedBuckets: number;
  readonly triggeredBuckets: number;
  readonly maxEndpointQps: number | null;
  readonly maxOverloadErrorRate: number | null;
  readonly maxMineRequests: number | null;
  readonly maxQpsShare: number | null;
  readonly maxInputTpsShare: number | null;
  readonly maxOutputTpsShare: number | null;
}

export interface SlotSeries5mPoint {
  readonly tsMs: number;
  readonly mineQps: number | null;
  readonly poolQps: number | null;
  readonly mineInTps: number | null;
  readonly poolInTps: number | null;
  readonly mineUncachedInTps: number | null;
  readonly poolUncachedInTps: number | null;
  readonly mineOutTps: number | null;
  readonly poolOutTps: number | null;
  readonly overloadErrorRate: number | null;
  readonly endpointOverloaded: boolean;
  readonly mineRequests: number | null;
  readonly volumeFloorMet: boolean;
  readonly wouldTrigger: boolean;
  readonly capacitySlotsTotal?: number | null;
  readonly capacitySlotsUsed?: number | null;
  readonly capacitySlotsOurs?: number | null;
}

export interface SlotSeriesHourPoint {
  readonly tsMs: number;
  readonly mineRequests: number | null;
  readonly poolRequests: number | null;
  readonly mineErrors429: number | null;
  readonly poolErrors429: number | null;
  readonly mineTokensIn: number | null;
  readonly mineUncachedIn: number | null;
  readonly poolTokensIn: number | null;
  readonly poolUncachedIn: number | null;
  readonly mineTokensOut: number | null;
  readonly poolTokensOut: number | null;
  readonly mineTokensThought: number | null;
  readonly poolTokensThought: number | null;
  readonly poolCacheHitPct: number | null;
  readonly ttftP50Ms: number | null;
  readonly decodeUtilPct: number | null;
  readonly capacitySlotsTotal?: number | null;
  readonly capacitySlotsUsed?: number | null;
  readonly capacitySlotsOurs?: number | null;
}

export interface SlotWindowRich {
  readonly durationSeconds: number;
  readonly tsMs: number | null;
  readonly observedHours: number | null;
  readonly totalHours: number | null;
  readonly mineRequests: number | null;
  readonly poolRequests: number | null;
  readonly mineErrors429: number | null;
  readonly poolErrors429: number | null;
  readonly mineTokensIn: number | null;
  readonly poolTokensIn: number | null;
  readonly mineUncachedIn: number | null;
  readonly poolUncachedIn: number | null;
  readonly mineTokensOut: number | null;
  readonly poolTokensOut: number | null;
  readonly mineTokensThought: number | null;
  readonly poolTokensThought: number | null;
  readonly userCacheHitPct: number | null;
  readonly poolCacheHitPct: number | null;
  readonly poolDeniedPct: number | null;
  readonly ttftP50Ms: number | null;
  readonly ttftMeanMs: number | null;
  readonly decodeUtilPct: number | null;
  readonly smearedCompute: number | null;
  readonly admittedCompute: number | null;
  readonly backendGenTokens: number | null;
  readonly gatewayGenTokens: number | null;
  readonly capacitySlotsTotal?: number | null;
  readonly capacitySlotsUsed?: number | null;
  readonly capacitySlotsOurs?: number | null;
}

export interface SlotTelemetryLabels {
  readonly computeKpiTitle?: string;
  readonly genParityKpiTitle?: string;
  readonly genParityPrimary?: string;
  readonly genParitySecondary?: string;
}

/** Per-source attached and rolling 10-minute active agent counts for a shared slot. */
export interface SlotAgentSourceCount {
  readonly source: string;
  readonly attached: number;
  readonly active10m: number;
}

/** Generic per-slot agent attachment summary parsed from quota profile metadata. */
export interface SlotAgentAttachments {
  readonly attachedTotal: number;
  readonly active10mTotal: number;
  readonly bySource: readonly SlotAgentSourceCount[];
  readonly updatedAtMs: number | null;
}

export interface SlotTelemetryDetail {
  readonly slotId: string;
  readonly label: string | null;
  readonly tier: string | null;
  readonly endpoint: string | null;
  readonly endpointDisplay: string | null;
  readonly backingRecipe: string | null;
  readonly backingModel: string | null;
  readonly backingModelDetail: string | null;
  readonly backingHardware: string | null;
  readonly backingHardwareDetail: string | null;
  readonly capacitySlotsTotal: number | null;
  readonly capacitySlotsUsed: number | null;
  readonly capacitySlotsOurs: number | null;
  readonly capacitySlotsNote: string | null;
  readonly agentAttachments?: SlotAgentAttachments | null;
  readonly quotaPolicy: string | null;
  readonly fairShareFraction: number | null;
  readonly denyReasons: readonly string[];
  readonly sourceStatus: GuardrailSourceStatus;
  readonly telemetryStatus: GuardrailSourceStatus | null;
  readonly statusDetail: string | null;
  readonly fallbackReason: string | null;
  readonly userSource: string | null;
  readonly userSourceLabel: string | null;
  readonly userSourceAvailable: boolean;
  readonly endpointSource: string | null;
  readonly endpointSourceLabel: string | null;
  readonly endpointSourceAvailable: boolean;
  readonly scopeNote: string | null;
  readonly sampleTsMs: number | null;
  readonly overloadErrorRate: number | null;
  readonly mineRequests5m: number | null;
  readonly latestUncachedMineTps: number | null;
  readonly latestUncachedPoolTps: number | null;
  readonly bounds: GuardrailPolicyBounds | null;
  readonly peak24h: GuardrailPeak24h | null;
  readonly frequency24h: GuardrailFrequency24h | null;
  readonly labels: SlotTelemetryLabels | null;
  readonly windowsRich: Readonly<Partial<Record<QuotaWindowKey, SlotWindowRich>>>;
  readonly series5m: readonly SlotSeries5mPoint[];
  readonly series1h: readonly SlotSeriesHourPoint[];
}

export interface SlotMetricEval {
  readonly key: SlotMetricKey;
  readonly label: string;
  readonly shortLabel: string;
  readonly unit: 'req/s' | 'tok/s';
  readonly state: 'available' | 'stale' | 'unavailable';
  readonly mineRate: number | null;
  readonly poolRate: number | null;
  readonly minFloor: number | null;
  readonly shareFraction: number | null;
  readonly effectiveCeiling: number | null;
  readonly sharePct: number | null;
  readonly pctOfLevel: number | null;
  readonly floorDominates: boolean;
  readonly tone: QuotaTone;
  readonly shareText: string;
  readonly levelText: string;
  readonly pctOfLevelText: string;
  readonly rateText: string;
  readonly ceilingText: string;
}

export interface GuardrailEnforcementSummary {
  readonly state: GuardrailEnforcement;
  readonly label: string;
  readonly tone: QuotaTone;
  readonly detail: string;
  readonly allowedSharePct: number | null;
  readonly allowedLevelText: string;
  readonly sourceStatus: GuardrailSourceStatus;
  readonly sourceLabel: string;
  readonly sourceTone: QuotaTone;
  readonly sourceProvenance: string;
  readonly cooldownModelsCount: number;
  readonly maxCooldownRemainingMs: number | null;
}

export interface GuardrailTransitionEvent {
  readonly tsMs: number;
  readonly kind: 'blocked' | 'throttled' | 'cooldown' | 'quota_429' | 'near_ceiling' | 'overload';
  readonly bucketKey: string;
  readonly slotLabel: string;
  readonly badge: string;
  readonly summary: string;
  readonly tone: QuotaTone;
}

function pick(rec: Readonly<Record<string, unknown>>, camel: string, snake: string): unknown {
  return rec[camel] !== undefined ? rec[camel] : rec[snake];
}

function unwrap(raw: Readonly<Record<string, unknown>>): Readonly<Record<string, unknown>> {
  if (isRecord(raw['fields'])) return raw['fields'];
  if (isRecord(raw['columns'])) return raw['columns'];
  if (isRecord(raw['body'])) return raw['body'];
  return raw;
}

function isSrcAvailable(src: string): boolean {
  const s = src.trim().toLowerCase();
  return s !== 'unavailable' && s !== 'error';
}

function normalizeSourceStatus(raw: string, userOk: boolean, poolOk: boolean): GuardrailSourceStatus {
  const s = raw.trim().toLowerCase();
  if (s === 'unavailable') return 'unavailable';
  if (s === 'error') return 'error';
  if (!userOk && !poolOk) return 'unavailable';
  if (s === 'partial' || !userOk || !poolOk) return 'partial';
  return 'available';
}

function cleanShare(v: unknown): number | null {
  const n = finiteNum(v);
  if (n === null || n < 0) return null;
  return Math.min(1, n);
}

function parsePolicyBounds(raw: unknown, fallbackShare: number | null): GuardrailPolicyBounds | null {
  if (!isRecord(raw)) {
    if (fallbackShare === null) return null;
    const perMetric: Partial<Record<SlotMetricKey, MetricBoundRule>> = {};
    for (const k of SLOT_METRIC_KEYS) perMetric[k] = { minFloor: 0, shareFraction: fallbackShare };
    return {
      windowSeconds: 300,
      minEndpointQps: null,
      overloadErrorRateThreshold: null,
      requireEndpointOverload: true,
      minUserRequestsInWindow: null,
      clampHours: null,
      defaultShareFraction: fallbackShare,
      perMetric,
    };
  }
  const pNum = (c: string, s: string): number | null => nonNegNum(pick(raw, c, s));
  const pSh = (c: string, s: string): number | null => cleanShare(pick(raw, c, s));
  const winSec = cleanNonNegCount(pick(raw, 'windowSeconds', 'window_seconds')) ?? 300;
  const qpsFloor = pNum('maxQps', 'max_qps');
  const qpsShare = pSh('maxQpsShare', 'max_qps_share') ?? fallbackShare;
  const inFloor = pNum('maxInputTps', 'max_input_tps');
  const inShare = pSh('maxInputTpsShare', 'max_input_tps_share') ?? fallbackShare;
  const uncFloor = pNum('maxUncachedInputTps', 'max_uncached_input_tps') ?? inFloor;
  const uncShare = pSh('maxUncachedInputTpsShare', 'max_uncached_input_tps_share') ?? inShare;
  const outFloor = pNum('maxOutputTps', 'max_output_tps');
  const outShare = pSh('maxOutputTpsShare', 'max_output_tps_share') ?? fallbackShare;
  const totFloor = pNum('maxTotalTps', 'max_total_tps') ?? (inFloor !== null && outFloor !== null ? inFloor + outFloor : null);
  const totShare =
    pSh('maxTotalTpsShare', 'max_total_tps_share') ??
    (inShare !== null && outShare !== null && Math.abs(inShare - outShare) < 1e-6 ? inShare : null);
  const perMetric: Partial<Record<SlotMetricKey, MetricBoundRule>> = {};
  for (const [k, f, sh] of [
    ['qps', qpsFloor, qpsShare],
    ['input_tps', inFloor, inShare],
    ['uncached_input_tps', uncFloor, uncShare],
    ['output_tps', outFloor, outShare],
    ['total_tps', totFloor, totShare],
  ] as const) {
    if (sh !== null) perMetric[k] = { minFloor: f ?? 0, shareFraction: sh };
  }
  const shares = Object.values(perMetric).map((r) => r.shareFraction);
  const defaultShareFraction = shares.length > 0 ? Math.min(...shares) : fallbackShare;
  return {
    windowSeconds: winSec > 0 ? winSec : 300,
    minEndpointQps: nonNegNum(pick(raw, 'minEndpointQps', 'min_endpoint_qps')),
    overloadErrorRateThreshold: cleanUnitFraction(
      pick(raw, 'overloadErrorRateThreshold', 'overload_error_rate_threshold'),
    ),
    requireEndpointOverload: boolOf(pick(raw, 'requireEndpointOverload', 'require_endpoint_overload')) ?? true,
    minUserRequestsInWindow: cleanNonNegCount(
      pick(raw, 'minUserRequestsInWindow', 'min_user_requests_in_window'),
    ),
    clampHours: nonNegNum(pick(raw, 'clampHours', 'clamp_hours')),
    defaultShareFraction,
    perMetric,
  };
}

function parsePeak24h(raw: unknown): GuardrailPeak24h | null {
  if (!isRecord(raw)) return null;
  return {
    bucketCount: pickCount(raw, 'bucketCount', 'bucket_count'),
    overloadedBuckets: pickCount(raw, 'overloadedBuckets', 'overloaded_buckets'),
    triggeredBuckets: pickCount(raw, 'triggeredBuckets', 'triggered_buckets'),
    maxEndpointQps: nonNegNum(pick(raw, 'maxEndpointQps', 'max_endpoint_qps')),
    maxOverloadErrorRate: cleanUnitFraction(pick(raw, 'maxOverloadErrorRate', 'max_overload_error_rate')),
    maxMineRequests: cleanNonNegCount(pick(raw, 'maxMineRequests', 'max_mine_requests')),
    maxQpsShare: nonNegNum(pick(raw, 'maxQpsShare', 'max_qps_share')),
    maxInputTpsShare: nonNegNum(pick(raw, 'maxInputTpsShare', 'max_input_tps_share')),
    maxOutputTpsShare: nonNegNum(pick(raw, 'maxOutputTpsShare', 'max_output_tps_share')),
  };
}

function parseFrequency24h(raw: unknown): GuardrailFrequency24h | null {
  if (!isRecord(raw)) return null;
  const windowCount = pickCount(raw, 'windowCount', 'window_count');
  if (windowCount <= 0) return null;
  const baseCounts = (d: Readonly<Record<string, unknown>>) => ({
    aboveFloorWindows: pickCount(d, 'aboveFloorWindows', 'above_floor_windows'),
    aboveShareWindows: pickCount(d, 'aboveShareWindows', 'above_share_windows'),
    aboveBothWindows: pickCount(d, 'aboveBothWindows', 'above_both_windows'),
    trippedWindows: pickCount(d, 'trippedWindows', 'tripped_windows'),
  });
  const perMetric: Partial<Record<SlotMetricKey, GuardrailFreqDim>> = {};
  for (const key of SLOT_METRIC_KEYS) {
    const d = raw[key];
    if (!isRecord(d)) continue;
    perMetric[key] = {
      ...baseCounts(d),
      closestProximity: nonNegNum(pick(d, 'closestProximity', 'closest_proximity')),
      closestTsMs: posTimestamp(pick(d, 'closestTsMs', 'closest_ts_ms')),
    };
  }
  return {
    windowCount,
    overloadedWindows: pickCount(raw, 'overloadedWindows', 'overloaded_windows'),
    volumeFloorWindows: pickCount(raw, 'volumeFloorWindows', 'volume_floor_windows'),
    ...baseCounts(raw),
    perMetric,
  };
}

function parsePoint5m(
  entry: Readonly<Record<string, unknown>>,
  tsMs: number,
  userOk: boolean,
  poolOk: boolean,
): SlotSeries5mPoint {
  const u = (v: unknown): number | null => (userOk ? nonNegNum(v) : null);
  const p = (v: unknown): number | null => (poolOk ? nonNegNum(v) : null);
  return {
    tsMs,
    mineQps: u(entry['accountMineQps'] ?? entry['localMineQps'] ?? pick(entry, 'mineQps', 'mine_qps')),
    poolQps: p(entry['poolQps'] ?? entry['endpoint_qps'] ?? entry['pool_qps']),
    mineInTps: u(
      entry['accountMineInTps'] ??
        entry['localMineInTps'] ??
        entry['mineInTps'] ??
        entry['mine_input_tps'] ??
        entry['mine_in_tps'],
    ),
    poolInTps: p(entry['poolInTps'] ?? entry['endpoint_input_tps'] ?? entry['pool_in_tps']),
    mineUncachedInTps: u(
      entry['accountMineUncachedInTps'] ??
        entry['localMineUncachedInTps'] ??
        entry['mineUncachedInTps'] ??
        entry['mine_uncached_input_tps'],
    ),
    poolUncachedInTps: p(entry['poolUncachedInTps'] ?? entry['endpoint_uncached_input_tps']),
    mineOutTps: u(
      entry['accountMineOutTps'] ??
        entry['localMineOutTps'] ??
        entry['mineOutTps'] ??
        entry['mine_output_tps'] ??
        entry['mine_out_tps'],
    ),
    poolOutTps: p(entry['poolOutTps'] ?? entry['endpoint_output_tps'] ?? entry['pool_out_tps']),
    overloadErrorRate: cleanUnitFraction(pick(entry, 'overloadErrorRate', 'overload_error_rate')),
    endpointOverloaded: boolOf(pick(entry, 'endpointOverloaded', 'endpoint_overloaded')) === true,
    mineRequests: userOk ? cleanNonNegCount(pick(entry, 'mineRequests', 'mine_requests')) : null,
    volumeFloorMet: boolOf(pick(entry, 'volumeFloorMet', 'volume_floor_met')) === true,
    wouldTrigger: boolOf(pick(entry, 'wouldTrigger', 'would_trigger')) === true,
    ...parseCapTriple(entry, userOk, poolOk),
  };
}

function parseCapTriple(
  r: Readonly<Record<string, unknown>>,
  userOk: boolean,
  poolOk: boolean,
): { capacitySlotsTotal: number | null; capacitySlotsUsed: number | null; capacitySlotsOurs: number | null } {
  return {
    capacitySlotsTotal: poolOk ? nonNegNum(pick(r, 'capacitySlotsTotal', 'capacity_slots_total')) : null,
    capacitySlotsUsed: poolOk ? nonNegNum(pick(r, 'capacitySlotsUsed', 'capacity_slots_used')) : null,
    capacitySlotsOurs: userOk && poolOk ? nonNegNum(pick(r, 'capacitySlotsOurs', 'capacity_slots_ours')) : null,
  };
}

function parseSeries5m(raw: unknown, userOk: boolean, poolOk: boolean): readonly SlotSeries5mPoint[] {
  if (!Array.isArray(raw)) return [];
  const out: SlotSeries5mPoint[] = [];
  for (const entry of raw) {
    if (!isRecord(entry)) continue;
    const tsMs = posTimestamp(pick(entry, 'tsMs', 'ts_ms'));
    if (tsMs !== null) out.push(parsePoint5m(entry, tsMs, userOk, poolOk));
  }
  out.sort((a, b) => a.tsMs - b.tsMs);
  return out;
}

function parseSeries1h(raw: unknown, userOk: boolean, poolOk: boolean): readonly SlotSeriesHourPoint[] {
  if (!Array.isArray(raw)) return [];
  const out: SlotSeriesHourPoint[] = [];
  for (const entry of raw) {
    if (!isRecord(entry)) continue;
    const tsMs = posTimestamp(pick(entry, 'tsMs', 'ts_ms'));
    if (tsMs === null) continue;
    const uNum = (v: unknown): number | null => (userOk ? nonNegNum(v) : null);
    const pNum = (v: unknown): number | null => (poolOk ? nonNegNum(v) : null);
    const uIn = uNum(entry['mineTokensIn'] ?? entry['user_tokens_in']);
    const pIn = pNum(entry['poolTokensIn'] ?? entry['pool_tokens_in']);
    const pHitPct = poolOk ? cleanPercent(entry['poolCacheHitPct'] ?? entry['pool_cache_hit_pct']) : null;
    const pUncached =
      pNum(entry['poolUncachedIn'] ?? entry['pool_uncached_in']) ??
      uncFromCached(
        pNum(entry['poolOrigPrefillTokens'] ?? entry['pool_orig_prefill_tokens']),
        pNum(entry['poolCacheHitTokens'] ?? entry['pool_cache_hit_tokens']),
      ) ??
      (pIn !== null && pIn > 0 ? uncFromCacheHit(pIn, pHitPct) : null);
    out.push({
      tsMs,
      mineRequests: uNum(entry['mineRequests'] ?? entry['user_requests']),
      poolRequests: pNum(entry['poolRequests'] ?? entry['pool_requests']),
      mineErrors429: uNum(entry['mineErrors429'] ?? entry['user_errors_429']),
      poolErrors429: pNum(entry['poolErrors429'] ?? entry['pool_denied_429']),
      mineTokensIn: uIn,
      mineUncachedIn:
        uNum(entry['mineUncachedIn'] ?? entry['user_tokens_uncached_in'] ?? entry['user_uncached_in']) ??
        uncFromCached(uIn, uNum(entry['mineTokensCached'] ?? entry['user_tokens_cached'])),
      poolTokensIn: pIn,
      poolUncachedIn: pUncached,
      mineTokensOut: uNum(entry['mineTokensOut'] ?? entry['user_tokens_out']),
      poolTokensOut: pNum(entry['poolTokensOut'] ?? entry['pool_tokens_out']),
      mineTokensThought: uNum(entry['mineTokensThought'] ?? entry['user_tokens_thought']),
      poolTokensThought: pNum(entry['poolTokensThought'] ?? entry['pool_tokens_thought']),
      poolCacheHitPct: pHitPct,
      ttftP50Ms: pNum(entry['ttftP50Ms'] ?? entry['pool_ttft_p50_ms']),
      decodeUtilPct: poolOk ? cleanPercent(entry['decodeUtilPct'] ?? entry['pool_decode_slot_util_pct']) : null,
      ...parseCapTriple(entry, userOk, poolOk),
    });
  }
  out.sort((a, b) => a.tsMs - b.tsMs);
  return out;
}

const TEL_WIN_SPECS: ReadonlyArray<{ readonly key: QuotaWindowKey; readonly alt: string; readonly defaultHours: number }> = [
  { key: 'w1h', alt: 'w1h', defaultHours: 1 },
  { key: 'w6h', alt: 'w6h', defaultHours: 6 },
  { key: 'w24h', alt: 'w24h', defaultHours: 24 },
  { key: 'w7d', alt: 'w7d', defaultHours: 168 },
  { key: 'peak_hour', alt: 'peakHour', defaultHours: 1 },
];

const cacheHitFromUnc = (tot: number | null, unc: number | null): number | null =>
  tot !== null && tot > 0 && unc !== null ? round2(Math.max(0, Math.min(100, (1 - unc / tot) * 100))) : null;

const uncFromCacheHit = (tot: number | null, pct: number | null): number | null =>
  tot !== null && pct !== null ? Math.max(0, tot * (1 - pct / 100)) : null;

const uncFromCached = (tot: number | null, cached: number | null): number | null =>
  tot !== null && cached !== null ? Math.max(0, tot - cached) : null;

const winRate = (w: SlotWindowRich | null | undefined, v: number | null | undefined): number | null =>
  w && w.durationSeconds > 0 && v != null ? v / w.durationSeconds : null;

const pickCount = (r: Readonly<Record<string, unknown>>, c: string, s: string): number =>
  cleanNonNegCount(pick(r, c, s)) ?? 0;

function parseTelemetryWindow(raw: unknown, defaultHours: number): SlotWindowRich | null {
  if (!isRecord(raw)) return null;
  const user = isRecord(raw['user']) ? raw['user'] : null;
  const pool = isRecord(raw['pool']) ? raw['pool'] : null;
  const userObs = cleanNonNegCount(pick(raw, 'userObservedHours', 'user_observed_hours'));
  const poolObs = cleanNonNegCount(pick(raw, 'poolObservedHours', 'pool_observed_hours'));
  const obs = cleanNonNegCount(raw['observedHours']) ?? poolObs ?? userObs;
  const totalHours = cleanNonNegCount(pick(raw, 'totalHours', 'total_hours')) ?? defaultHours;
  const effHours = Math.max(1, obs && obs > 0 ? obs : totalHours > 0 ? totalHours : defaultHours);
  if (user || pool) {
    const userKnown = user !== null && (userObs === null || userObs > 0 || (nonNegNum(user['requests']) ?? 0) > 0);
    const poolKnown = pool !== null && (poolObs === null || poolObs > 0 || (nonNegNum(pool['requests']) ?? 0) > 0);
    const uN = (s: string, c?: string): number | null => (userKnown ? nonNegNum(user[s] ?? (c ? user[c] : undefined)) : null);
    const pN = (s: string, c?: string): number | null => (poolKnown ? nonNegNum(pool[s] ?? (c ? pool[c] : undefined)) : null);
    const mIn = uN('tokens_in', 'tokensIn');
    const pIn = pN('tokens_in', 'tokensIn');
    const pCachePct = poolKnown ? cleanPercent(pool['cache_hit_pct'] ?? pool['cacheHitPct']) : null;
    return {
      durationSeconds: effHours * 3600,
      tsMs: posTimestamp(pick(raw, 'tsMs', 'ts_ms')),
      observedHours: obs,
      totalHours,
      mineRequests: uN('requests'),
      poolRequests: pN('requests'),
      mineErrors429: uN('errors_429', 'errors429'),
      poolErrors429: pN('denied_429', 'errors429'),
      mineTokensIn: mIn,
      poolTokensIn: pIn,
      mineUncachedIn: uN('tokens_uncached_in', 'tokensUncachedIn') ?? uncFromCached(mIn, uN('tokens_cached', 'tokensCached')),
      poolUncachedIn: pN('tokens_uncached_in', 'tokensUncachedIn') ?? uncFromCacheHit(pIn, pCachePct),
      mineTokensOut: uN('tokens_out', 'tokensOut'),
      poolTokensOut: pN('tokens_out', 'tokensOut'),
      mineTokensThought: uN('tokens_thought', 'tokensThought'),
      poolTokensThought: pN('tokens_thought', 'tokensThought'),
      userCacheHitPct: userKnown ? cleanPercent(user['cache_hit_pct'] ?? user['cacheHitPct']) : null,
      poolCacheHitPct: pCachePct,
      poolDeniedPct: poolKnown ? cleanPercent(pool['denied_pct'] ?? pool['deniedPct']) : null,
      ttftP50Ms: pN('ttft_p50_ms', 'ttftP50Ms'),
      ttftMeanMs: pN('ttft_mean_ms', 'ttftMeanMs'),
      decodeUtilPct: poolKnown ? cleanPercent(pool['decode_slot_util_pct'] ?? pool['decodeUtilPct']) : null,
      smearedCompute: pN('smeared_compute_units', 'smearedCompute'),
      admittedCompute: pN('admitted_compute_units', 'admittedCompute'),
      backendGenTokens: pN('backend_generated_tokens', 'backendGenTokens'),
      gatewayGenTokens: pN('gateway_generated_tokens', 'gatewayGenTokens'),
      capacitySlotsTotal: pool ? nonNegNum(pick(pool, 'capacitySlotsTotal', 'capacity_slots_total')) : null,
      capacitySlotsUsed: pool ? nonNegNum(pick(pool, 'capacitySlotsUsed', 'capacity_slots_used')) : null,
      capacitySlotsOurs: user ? nonNegNum(pick(user, 'capacitySlotsOurs', 'capacity_slots_ours')) : null,
    };
  }
  const mIn = nonNegNum(raw['mineTokensIn']);
  const mUnc = nonNegNum(raw['mineUncachedIn']) ?? uncFromCached(mIn, nonNegNum(raw['mineTokensCached']));
  const pIn = nonNegNum(raw['poolTokensIn']);
  const pCachePct = cleanPercent(raw['cacheHitPct'] ?? raw['poolCacheHitPct']);
  return {
    durationSeconds: (cleanNonNegCount(raw['durationSeconds']) ?? effHours * 3600) || 3600,
    tsMs: posTimestamp(raw['tsMs']),
    observedHours: obs,
    totalHours,
    mineRequests: nonNegNum(raw['mineRequests']),
    poolRequests: nonNegNum(raw['poolRequests']),
    mineErrors429: nonNegNum(raw['mineErrors429']),
    poolErrors429: nonNegNum(raw['poolErrors429']),
    mineTokensIn: mIn,
    poolTokensIn: pIn,
    mineUncachedIn: mUnc,
    poolUncachedIn: nonNegNum(raw['poolUncachedIn']) ?? uncFromCacheHit(pIn, pCachePct),
    mineTokensOut: nonNegNum(raw['mineTokensOut']),
    poolTokensOut: nonNegNum(raw['poolTokensOut']),
    mineTokensThought: nonNegNum(raw['mineTokensThought']),
    poolTokensThought: nonNegNum(raw['poolTokensThought']),
    userCacheHitPct: cleanPercent(raw['userCacheHitPct']) ?? cacheHitFromUnc(mIn, mUnc),
    poolCacheHitPct: pCachePct,
    poolDeniedPct: cleanPercent(raw['poolDeniedPct']),
    ttftP50Ms: nonNegNum(raw['ttftP50Ms']),
    ttftMeanMs: nonNegNum(raw['ttftMeanMs']),
    decodeUtilPct: cleanPercent(raw['decodeUtilPct']),
    smearedCompute: nonNegNum(raw['smearedCompute']),
    admittedCompute: nonNegNum(raw['admittedCompute']),
    backendGenTokens: nonNegNum(raw['backendGenTokens']),
    gatewayGenTokens: nonNegNum(raw['gatewayGenTokens']),
  };
}

/** Builds a normalized `SlotTelemetryDetail` from producer `guardrail_bounds` + `slot_telemetry` + optional `slotDetail`. */
function parseSlotTelemetryDetail(opts: {
  readonly slotId: string;
  readonly slotLabel?: string | null;
  readonly slotTier?: string | null;
  readonly guardrailBounds?: unknown;
  readonly slotTelemetry?: unknown;
  readonly slotDetail?: unknown;
  readonly guardrail?: QuotaGuardrail | null;
  readonly rawSeries24h?: unknown;
}): SlotTelemetryDetail | null {
  const gb = isRecord(opts.guardrailBounds) ? opts.guardrailBounds : null;
  const st = isRecord(opts.slotTelemetry) ? opts.slotTelemetry : null;
  const sd = isRecord(opts.slotDetail) ? opts.slotDetail : null;
  const gr = opts.guardrail ?? null;
  if (!gb && !st && !sd && !gr) return null;

  const src = gb ?? sd ?? {};
  const userSource = strOf(pick(src, 'userSource', 'user_source')) || (sd ? strOf(sd['userSource']) : '') || null;
  const endpointSource =
    strOf(pick(src, 'endpointSource', 'endpoint_source')) || (sd ? strOf(sd['endpointSource']) : '') || null;
  const userOk = userSource ? isSrcAvailable(userSource) : true;
  const poolOk = endpointSource ? isSrcAvailable(endpointSource) : true;
  const rawStatus =
    strOf(src['status'] ?? src['sourceStatus']) ||
    (st ? strOf(st['status']) : '') ||
    'available';
  const sourceStatus = normalizeSourceStatus(rawStatus, userOk, poolOk);
  const telStatusRaw = st ? strOf(st['status']) : sd ? strOf(sd['telemetryStatus']) : '';
  const telemetryStatus = telStatusRaw ? normalizeSourceStatus(telStatusRaw, true, true) : null;

  const fairShare =
    cleanShare(st ? pick(st, 'fairShareFraction', 'fair_share_fraction') : undefined) ??
    cleanShare(sd ? pick(sd, 'fairShareFraction', 'fair_share_fraction') : undefined) ??
    (gr && gr.dims.input_tps.shareFraction > 0 ? cleanShare(gr.dims.input_tps.shareFraction) : null);

  const grHasBounds =
    gr !== null &&
    (gr.dims.qps.shareFraction > 0 ||
      gr.dims.input_tps.shareFraction > 0 ||
      gr.dims.output_tps.shareFraction > 0 ||
      gr.dims.qps.minFloor > 0 ||
      gr.dims.input_tps.minFloor > 0 ||
      gr.dims.output_tps.minFloor > 0);
  const boundsRaw =
    (gb ? gb['bounds'] : undefined) ??
    (sd ? sd['bounds'] : undefined) ??
    (gr && grHasBounds
      ? {
          windowSeconds: 300,
          requireEndpointOverload: gr.requireOverload,
          clampHours: gr.clampHours,
          ...(gr.dims.qps.minFloor > 0 ? { maxQps: gr.dims.qps.minFloor } : {}),
          ...(gr.dims.qps.shareFraction > 0 ? { maxQpsShare: gr.dims.qps.shareFraction } : {}),
          ...(gr.dims.input_tps.minFloor > 0 ? { maxInputTps: gr.dims.input_tps.minFloor } : {}),
          ...(gr.dims.input_tps.shareFraction > 0 ? { maxInputTpsShare: gr.dims.input_tps.shareFraction } : {}),
          ...(gr.dims.output_tps.minFloor > 0 ? { maxOutputTps: gr.dims.output_tps.minFloor } : {}),
          ...(gr.dims.output_tps.shareFraction > 0 ? { maxOutputTpsShare: gr.dims.output_tps.shareFraction } : {}),
        }
      : undefined);
  const bounds = parsePolicyBounds(boundsRaw, fairShare);

  const latest = gb && isRecord(gb['latest']) ? gb['latest'] : sd && isRecord(sd['latest']) ? sd['latest'] : null;
  const winSec = bounds?.windowSeconds ?? 300;
  const windowsRich: Partial<Record<QuotaWindowKey, SlotWindowRich>> = {};

  if (latest) {
    const lp = parsePoint5m(latest, posTimestamp(latest['ts_ms'] ?? latest['tsMs']) ?? 0, userOk, poolOk);
    const mul = (v: number | null): number | null => (v !== null ? v * winSec : null);
    windowsRich.w5m = {
      durationSeconds: winSec,
      tsMs: lp.tsMs > 0 ? lp.tsMs : null,
      observedHours: null,
      totalHours: null,
      mineRequests: lp.mineRequests ?? mul(lp.mineQps),
      poolRequests: mul(lp.poolQps),
      mineErrors429: null,
      poolErrors429: null,
      mineTokensIn: mul(lp.mineInTps),
      poolTokensIn: mul(lp.poolInTps),
      mineUncachedIn: mul(lp.mineUncachedInTps),
      poolUncachedIn: mul(lp.poolUncachedInTps),
      mineTokensOut: mul(lp.mineOutTps),
      poolTokensOut: mul(lp.poolOutTps),
      mineTokensThought: null,
      poolTokensThought: null,
      userCacheHitPct: cacheHitFromUnc(lp.mineInTps, lp.mineUncachedInTps),
      poolCacheHitPct: cacheHitFromUnc(lp.poolInTps, lp.poolUncachedInTps),
      poolDeniedPct: null,
      ttftP50Ms: null,
      ttftMeanMs: null,
      decodeUtilPct:
        lp.capacitySlotsTotal != null && lp.capacitySlotsTotal > 0 && lp.capacitySlotsUsed != null
          ? round2(Math.min(100, (lp.capacitySlotsUsed / lp.capacitySlotsTotal) * 100))
          : null,
      smearedCompute: null,
      admittedCompute: null,
      backendGenTokens: null,
      gatewayGenTokens: null,
      capacitySlotsTotal: lp.capacitySlotsTotal ?? null,
      capacitySlotsUsed: lp.capacitySlotsUsed ?? null,
      capacitySlotsOurs: lp.capacitySlotsOurs ?? null,
    };
  }

  const stWins =
    (st && isRecord(st['windows']) ? st['windows'] : null) ??
    (sd && isRecord(sd['windowsRich']) ? sd['windowsRich'] : null);
  if (stWins) {
    for (const spec of TEL_WIN_SPECS) {
      const parsed = parseTelemetryWindow(stWins[spec.key] ?? stWins[spec.alt], spec.defaultHours);
      if (parsed) windowsRich[spec.key] = parsed;
    }
  }
  if (gr?.windows) {
    for (const spec of TEL_WIN_SPECS) {
      if (!windowsRich[spec.key] && gr.windows[spec.key]) {
        const parsed = parseTelemetryWindow(gr.windows[spec.key], spec.defaultHours);
        if (parsed) windowsRich[spec.key] = parsed;
      }
    }
    if (!windowsRich.w5m && gr.windows.w5m) {
      const parsed = parseTelemetryWindow({ ...gr.windows.w5m, durationSeconds: winSec }, 1);
      if (parsed) windowsRich.w5m = parsed;
    }
  }

  const nonEmptyArr = (v: unknown): unknown => (Array.isArray(v) && v.length > 0 ? v : undefined);
  const series5m = parseSeries5m(
    nonEmptyArr(gb ? pick(gb, 'series24h', 'series_24h') : undefined) ??
      nonEmptyArr(sd ? sd['series5m'] ?? pick(sd, 'series24h', 'series_24h') : undefined) ??
      nonEmptyArr(opts.rawSeries24h) ??
      gr?.series24h,
    userOk,
    poolOk,
  );
  const series1h = parseSeries1h(
    (st ? pick(st, 'series7d', 'series_7d') : undefined) ?? (sd ? sd['series1h'] ?? pick(sd, 'series7d', 'series_7d') : undefined),
    userOk,
    poolOk,
  );

  const denyRaw = (st ? pick(st, 'denyReasons', 'deny_reasons') : undefined) ?? (sd ? sd['denyReasons'] : undefined);
  const denyReasons = Array.isArray(denyRaw) ? denyRaw.map((x) => strOf(x)).filter(Boolean) : [];
  const rawLabels = (st && isRecord(st['labels']) ? st['labels'] : null) ?? (sd && isRecord(sd['labels']) ? sd['labels'] : null);
  const lblEntry = (c: string, s: string): Record<string, string> => {
    const v = rawLabels ? strOf(pick(rawLabels, c, s)) : '';
    return v ? { [c]: v } : {};
  };
  const labels: SlotTelemetryLabels | null = rawLabels
    ? {
        ...lblEntry('computeKpiTitle', 'compute_kpi_title'),
        ...lblEntry('genParityKpiTitle', 'gen_parity_kpi_title'),
        ...lblEntry('genParityPrimary', 'gen_parity_primary'),
        ...lblEntry('genParitySecondary', 'gen_parity_secondary'),
      }
    : null;

  const firstStr = (...vals: unknown[]): string | null => {
    for (const v of vals) {
      const s = strOf(v);
      if (s) return s;
    }
    return null;
  };
  const pickStr = (a: Readonly<Record<string, unknown>> | null, c: string, s: string, fb?: string | null): string | null =>
    firstStr(a ? pick(a, c, s) : null, sd ? pick(sd, c, s) : null, fb);
  const label = firstStr(opts.slotLabel, st?.['label'], sd?.['label']);
  const tier = firstStr(opts.slotTier, sd?.['tier']);
  const endpoint = firstStr(gb?.['endpoint'], st ? pick(st, 'servingPath', 'serving_path') : null, sd?.['endpoint']);
  const endpointDisplay = pickStr(gb, 'endpointDisplay', 'endpoint_display');

  return {
    slotId: opts.slotId,
    label,
    tier,
    endpoint,
    endpointDisplay,
    backingRecipe: pickStr(st, 'backingRecipe', 'backing_recipe'),
    backingModel: pickStr(st, 'backingModel', 'backing_model'),
    backingModelDetail: pickStr(st, 'backingModelDetail', 'backing_model_detail'),
    backingHardware: pickStr(st, 'backingHardware', 'backing_hardware'),
    backingHardwareDetail: pickStr(st, 'backingHardwareDetail', 'backing_hardware_detail'),
    ...(windowsRich.w5m?.capacitySlotsTotal != null
      ? {
          capacitySlotsTotal: windowsRich.w5m.capacitySlotsTotal,
          capacitySlotsUsed: windowsRich.w5m.capacitySlotsUsed ?? null,
          capacitySlotsOurs: windowsRich.w5m.capacitySlotsOurs ?? null,
        }
      : st && nonNegNum(pick(st, 'capacitySlotsTotal', 'capacity_slots_total')) !== null
        ? parseCapTriple(st, true, true)
        : sd
          ? parseCapTriple(sd, true, true)
          : { capacitySlotsTotal: null, capacitySlotsUsed: null, capacitySlotsOurs: null }),
    capacitySlotsNote: pickStr(st, 'capacitySlotsNote', 'capacity_slots_note'),
    quotaPolicy: pickStr(st, 'quotaPolicy', 'quota_policy'),
    fairShareFraction: fairShare ?? bounds?.defaultShareFraction ?? null,
    denyReasons,
    sourceStatus,
    telemetryStatus,
    statusDetail: pickStr(gb, 'statusDetail', 'status_detail'),
    fallbackReason: pickStr(gb, 'fallbackReason', 'fallback_reason'),
    userSource,
    userSourceLabel: pickStr(gb, 'userSourceLabel', 'user_source_label', userSource),
    userSourceAvailable: userOk,
    endpointSource,
    endpointSourceLabel: pickStr(gb, 'endpointSourceLabel', 'endpoint_source_label', endpointSource),
    endpointSourceAvailable: poolOk,
    scopeNote: firstStr(
      gb ? pick(gb, 'agentScopeNote', 'agent_scope_note') : null,
      sd ? pick(sd, 'scopeNote', 'agent_scope_note') : null,
    ),
    sampleTsMs:
      (latest ? posTimestamp(latest['ts_ms'] ?? latest['tsMs']) : null) ??
      (sd ? posTimestamp(pick(sd, 'sampleTsMs', 'sample_ts_ms')) : null) ??
      gr?.sampleTsMs ??
      null,
    overloadErrorRate:
      (latest ? cleanUnitFraction(pick(latest, 'overloadErrorRate', 'overload_error_rate')) : null) ??
      (sd ? cleanUnitFraction(pick(sd, 'overloadErrorRate', 'overload_error_rate')) : null),
    mineRequests5m:
      (latest && userOk ? cleanNonNegCount(pick(latest, 'mineRequests', 'mine_requests')) : null) ??
      (sd && userOk ? cleanNonNegCount(pick(sd, 'mineRequests5m', 'mine_requests_5m')) : null),
    latestUncachedMineTps: userOk
      ? (latest ? nonNegNum(latest['mine_uncached_input_tps'] ?? latest['mineUncachedInTps']) : null) ??
        (sd ? nonNegNum(sd['latestUncachedMineTps']) : null) ??
        winRate(windowsRich.w5m, windowsRich.w5m?.mineUncachedIn)
      : null,
    latestUncachedPoolTps: poolOk
      ? (latest ? nonNegNum(latest['endpoint_uncached_input_tps'] ?? latest['poolUncachedInTps']) : null) ??
        (sd ? nonNegNum(sd['latestUncachedPoolTps']) : null) ??
        winRate(windowsRich.w5m, windowsRich.w5m?.poolUncachedIn)
      : null,
    bounds,
    peak24h: parsePeak24h((gb ? pick(gb, 'peak24h', 'peak_24h') : undefined) ?? (sd ? sd['peak24h'] : undefined)),
    frequency24h: parseFrequency24h(
      (gb ? pick(gb, 'frequency24h', 'frequency_24h') : undefined) ?? (sd ? sd['frequency24h'] : undefined),
    ),
    labels,
    windowsRich,
    series5m,
    series1h,
  };
}

interface ModelSlotAgg {
  readonly slotId: string;
  provider: string;
  surface: string;
  slotLabel: string | null;
  slotTier: string | null;
  gb: Readonly<Record<string, unknown>> | null;
  gbUpdatedMs: number;
  gbSeriesLen: number;
  st: Readonly<Record<string, unknown>> | null;
  stUpdatedMs: number;
  stSeriesLen: number;
  sourceLinks: QuotaSourceLink[];
  updatedMs: number;
}

/** True when a slot's user-scoped telemetry source is usable (not unavailable/errored). */
function isSlotUserTelemetryKnown(detail: SlotTelemetryDetail | null | undefined): boolean {
  if (!detail) return true;
  return detail.userSourceAvailable && detail.sourceStatus !== 'unavailable' && detail.sourceStatus !== 'error';
}

function isSlotPoolTelemetryKnown(detail: SlotTelemetryDetail | null | undefined): boolean {
  if (!detail) return true;
  return detail.endpointSourceAvailable && detail.sourceStatus !== 'unavailable' && detail.sourceStatus !== 'error';
}

/**
 * Dynamic effective ceiling `max(minFloor, shareFraction * max(pool, mine))` when `pool` is observed.
 * When `pool === null` (unobserved/missing denominator), never collapses to `minFloor` — returns `null`
 * unless the policy is an explicit `0%` block with no floor (`shareFraction === 0 && minFloor === 0`).
 */
function computeEffectiveCeiling(
  shareFraction: number | null,
  minFloor: number | null,
  pool: number | null,
  mine: number | null = null,
): number | null {
  if (shareFraction === null) return null;
  const floor = Math.max(0, minFloor ?? 0);
  if (pool === null) return floor === 0 && shareFraction === 0 ? 0 : null;
  if (pool > 0) {
    const effPool = mine !== null && mine > pool ? mine : pool;
    return Math.max(floor, shareFraction * effPool);
  }
  if (floor > 0) return floor;
  return shareFraction === 0 ? 0 : null;
}

function buildShareMetric5m(
  key: SlotMetricKey,
  mine: number | null,
  pool: number | null,
  rule: MetricBoundRule | undefined,
  tsMs: number | null,
): QuotaMetric5m {
  const meta = SLOT_METRIC_META[key];
  const share = rule?.shareFraction ?? null;
  const floor = rule?.minFloor ?? 0;
  const effLevel = computeEffectiveCeiling(share, floor, pool, mine);
  const shareUsage =
    mine !== null && pool !== null
      ? pool > 0
        ? mine / Math.max(pool, mine)
        : mine === 0
          ? 0
          : null
      : null;
  return {
    id: key,
    label: meta.label,
    usage: mine,
    level: effLevel,
    unit: meta.unit,
    shareLimit: share,
    shareUsage,
    pool,
    minFloor: floor > 0 ? floor : null,
    tsMs,
  };
}

/** Evaluates maximum active ratio across policy metrics for a 5m point. */
function pointMaxRatio(pt: SlotSeries5mPoint, bounds: GuardrailPolicyBounds | null): number {
  if (!bounds) return 0;
  let best = 0;
  const check = (key: SlotMetricKey, mine: number | null, pool: number | null): void => {
    const r = bounds.perMetric[key];
    if (!r || mine === null) return;
    const eff = computeEffectiveCeiling(r.shareFraction, r.minFloor, pool, mine);
    if (eff === null) return;
    if (eff > 0) best = Math.max(best, mine / eff);
    else if (mine > 0 || r.shareFraction === 0) best = Math.max(best, 1);
  };
  check('qps', pt.mineQps, pt.poolQps);
  check('input_tps', pt.mineInTps, pt.poolInTps);
  check('uncached_input_tps', pt.mineUncachedInTps, pt.poolUncachedInTps);
  check('output_tps', pt.mineOutTps, pt.poolOutTps);
  if (pt.mineInTps !== null && pt.mineOutTps !== null && pt.poolInTps !== null && pt.poolOutTps !== null) {
    check('total_tps', pt.mineInTps + pt.mineOutTps, pt.poolInTps + pt.poolOutTps);
  }
  return best;
}

/** Collects per-slot metadata from `models` rows and synthesizes canonical `slot:<id>` profiles when absent from `quota_profiles`. */
function collectModelSlotsAndSynthesizeBuckets(
  rawBuckets: readonly Readonly<Record<string, unknown>>[],
  rawModels: readonly Readonly<Record<string, unknown>>[],
  nowMs: number,
): {
  readonly buckets: readonly Readonly<Record<string, unknown>>[];
  readonly detailBySlot: ReadonlyMap<string, SlotTelemetryDetail>;
} {
  const aggs = new Map<string, ModelSlotAgg>();
  for (const raw of rawModels) {
    const r = unwrap(raw);
    const meta = parseJsonRecord(r['meta']);
    const gb = isRecord(meta['guardrail_bounds'])
      ? meta['guardrail_bounds']
      : isRecord(meta['guardrailBounds'])
        ? meta['guardrailBounds']
        : null;
    const st = isRecord(meta['slot_telemetry'])
      ? meta['slot_telemetry']
      : isRecord(meta['slotTelemetry'])
        ? meta['slotTelemetry']
        : null;
    if (!gb && !st) continue;
    const slotId =
      strOf(meta['slot_id']) ||
      strOf(meta['slot_family']) ||
      strOf(meta['slotFamily']) ||
      (gb ? strOf(pick(gb, 'slotId', 'slot_id')) : '') ||
      (st ? strOf(pick(st, 'slotId', 'slot_id')) : '');
    if (!slotId) continue;
    const gbSeries = gb && Array.isArray(pick(gb, 'series24h', 'series_24h')) ? (pick(gb, 'series24h', 'series_24h') as unknown[]).length : 0;
    const stSeries = st && Array.isArray(pick(st, 'series7d', 'series_7d')) ? (pick(st, 'series7d', 'series_7d') as unknown[]).length : 0;
    const label = strOf(meta['slot_label'] ?? meta['slotLabel']) || (st ? strOf(st['label']) : '') || null;
    const tier = strOf(meta['slot_tier'] ?? meta['slotTier']) || null;
    const provider = strOf(r['provider']) || 'default';
    const surface = strOf(r['surface']) || strOf(meta['surface']);
    const links = [
      ...sanitizeSourceLinks(meta['source_links'] ?? meta['sourceLinks']),
      ...(gb ? sanitizeSourceLinks(gb['source_links'] ?? gb['sourceLinks']) : []),
    ];
    const rowUpd = posTimestamp(r['updated_ms']) ?? 0;
    const gbUpd = gb ? posTimestamp(pick(gb, 'updatedMs', 'updated_ms')) ?? rowUpd : 0;
    const stUpd = st ? posTimestamp(pick(st, 'updatedMs', 'updated_ms')) ?? rowUpd : 0;
    const upd = Math.max(gbUpd, stUpd, rowUpd);
    let agg = aggs.get(slotId);
    if (!agg) {
      agg = {
        slotId,
        provider,
        surface,
        slotLabel: label,
        slotTier: tier,
        gb,
        gbUpdatedMs: gbUpd,
        gbSeriesLen: gbSeries,
        st,
        stUpdatedMs: stUpd,
        stSeriesLen: stSeries,
        sourceLinks: links,
        updatedMs: upd,
      };
      aggs.set(slotId, agg);
      continue;
    }
    if (!agg.slotLabel && label) agg.slotLabel = label;
    if (!agg.slotTier && tier) agg.slotTier = tier;
    if (gb && (!agg.gb || gbUpd > agg.gbUpdatedMs || (gbUpd === agg.gbUpdatedMs && gbSeries > agg.gbSeriesLen))) {
      agg.gb = gb;
      agg.gbUpdatedMs = gbUpd;
      agg.gbSeriesLen = gbSeries;
      if (provider) {
        agg.provider = provider;
        if (surface) agg.surface = surface;
      }
    }
    if (st && (!agg.st || stUpd > agg.stUpdatedMs || (stUpd === agg.stUpdatedMs && stSeries > agg.stSeriesLen))) {
      agg.st = st;
      agg.stUpdatedMs = stUpd;
      agg.stSeriesLen = stSeries;
    }
    if (agg.sourceLinks.length === 0 && links.length > 0) agg.sourceLinks = links;
    if (upd > agg.updatedMs) agg.updatedMs = upd;
  }

  if (aggs.size === 0) {
    return { buckets: rawBuckets, detailBySlot: new Map() };
  }

  const existingSlotIds = new Set<string>();
  const existingKeys = new Set<string>();
  for (const raw of rawBuckets) {
    const outer = unwrap(raw);
    const payload = outer['payload'] !== undefined ? parseJsonRecord(outer['payload']) : null;
    const r = payload && Object.keys(payload).length > 0 ? payload : outer;
    const key = strOf(r['bucket_key']) || strOf(outer['bucket_key']);
    if (!key) continue;
    existingKeys.add(key);
    if (key.startsWith('slot:')) existingSlotIds.add(key.slice(5));
    if (Array.isArray(r['constraints'])) {
      for (const c of r['constraints']) {
        if (isRecord(c) && c['kind'] === 'shared_pool_guardrail') {
          const pid = strOf(pick(c, 'pool_id', 'poolId'));
          if (pid) existingSlotIds.add(pid);
        }
      }
    }
    const m = parseJsonRecord(r['meta']);
    const gr = isRecord(m['guardrail']) ? m['guardrail'] : isRecord(r['guardrail']) ? r['guardrail'] : null;
    const sid = gr ? strOf(pick(gr, 'slotId', 'slot_id')) : '';
    if (sid) existingSlotIds.add(sid);
  }

  const detailBySlot = new Map<string, SlotTelemetryDetail>();
  const synthesized: Record<string, unknown>[] = [];

  for (const agg of aggs.values()) {
    const detail = parseSlotTelemetryDetail({
      slotId: agg.slotId,
      slotLabel: agg.slotLabel,
      slotTier: agg.slotTier,
      guardrailBounds: agg.gb,
      slotTelemetry: agg.st,
    });
    if (!detail) continue;
    detailBySlot.set(agg.slotId, detail);

    const bucketKey = `slot:${agg.slotId}`;
    if (existingKeys.has(bucketKey) || existingSlotIds.has(agg.slotId)) continue;

    const bounds = detail.bounds;
    const latestRec = agg.gb && isRecord(agg.gb['latest']) ? agg.gb['latest'] : null;
    const userOk = detail.userSourceAvailable;
    const poolOk = detail.endpointSourceAvailable;

    // Derive active 5m point: prefer peak fresh point in [nowMs - 5m, nowMs + 60s], else latest.
    const latestPt: SlotSeries5mPoint | null = latestRec
      ? {
          ...parsePoint5m(latestRec, posTimestamp(pick(latestRec, 'tsMs', 'ts_ms')) ?? agg.updatedMs, userOk, poolOk),
          mineUncachedInTps: detail.latestUncachedMineTps,
          poolUncachedInTps: detail.latestUncachedPoolTps,
          overloadErrorRate: detail.overloadErrorRate,
          mineRequests: detail.mineRequests5m,
        }
      : detail.series5m.length > 0
        ? detail.series5m[detail.series5m.length - 1]!
        : null;

    let active = latestPt;
    if (active) {
      const isFresh = (ts: number): boolean => ts > 0 && nowMs - ts <= WINDOW_5M_MS && ts - nowMs <= WINDOW_5M_SKEW_MS;
      let activeFresh = isFresh(active.tsMs);
      let activeRatio = activeFresh ? pointMaxRatio(active, bounds) : -1;
      for (const pt of detail.series5m) {
        if (!isFresh(pt.tsMs)) continue;
        const r = pointMaxRatio(pt, bounds);
        if (!activeFresh || r > activeRatio + 1e-12 || (Math.abs(r - activeRatio) <= 1e-12 && pt.tsMs > active.tsMs)) {
          active = pt;
          activeFresh = true;
          activeRatio = r;
        }
      }
    }

    // Fallback rates from w1h when only slot_telemetry is present without guardrail_bounds.latest.
    const w1 = detail.windowsRich.w1h ?? detail.windowsRich.w24h ?? null;
    const w1Sec = w1?.durationSeconds ?? 3600;
    const sampleTsMs = active?.tsMs ?? detail.sampleTsMs ?? (agg.updatedMs > 0 ? agg.updatedMs : null);
    const share = bounds?.defaultShareFraction ?? detail.fairShareFraction ?? null;
    const fallbackRule: MetricBoundRule | null = share !== null ? { minFloor: 0, shareFraction: share } : null;
    const qRule = bounds?.perMetric.qps ?? fallbackRule;
    const inRule = bounds?.perMetric.input_tps ?? fallbackRule;
    const uncRule = bounds?.perMetric.uncached_input_tps ?? inRule;
    const outRule = bounds?.perMetric.output_tps ?? fallbackRule;

    const mQps = active ? active.mineQps : winRate(w1, w1?.mineRequests);
    const pQps = active ? active.poolQps : winRate(w1, w1?.poolRequests);
    const mIn = active ? active.mineInTps : winRate(w1, w1?.mineTokensIn);
    const pIn = active ? active.poolInTps : winRate(w1, w1?.poolTokensIn);
    const sameLat = active && latestPt && active.tsMs === latestPt.tsMs ? latestPt : null;
    const mUnc = active ? active.mineUncachedInTps ?? sameLat?.mineUncachedInTps ?? null : winRate(w1, w1?.mineUncachedIn);
    const pUnc = active ? active.poolUncachedInTps ?? sameLat?.poolUncachedInTps ?? null : winRate(w1, w1?.poolUncachedIn);
    const mOut = active ? active.mineOutTps : w1?.mineTokensOut != null ? (w1.mineTokensOut + (w1.mineTokensThought ?? 0)) / w1Sec : null;
    const pOut = active ? active.poolOutTps : w1?.poolTokensOut != null ? (w1.poolTokensOut + (w1.poolTokensThought ?? 0)) / w1Sec : null;

    const userKnown = isSlotUserTelemetryKnown(detail);
    const poolKnown = isSlotPoolTelemetryKnown(detail);
    // Always emit 5m metric entries whenever policy bounds exist (with `usage: null` when user
    // telemetry is unavailable/errored or no 5m bucket exists, and `pool/level: null` when pool
    // telemetry is missing) so `projectBucketMetrics5m` never backfills fabricated 0% from
    // `guardrail.dims`.
    const g5 = (v: number | null, ok: boolean): number | null => (active && ok ? v : null);
    const m5Unc = g5(mUnc, userKnown);
    const p5Unc = g5(pUnc, poolKnown);
    const m5Ts = active ? sampleTsMs : userKnown ? null : sampleTsMs;
    const metrics5m: QuotaMetric5m[] = [];
    if (qRule) metrics5m.push(buildShareMetric5m('qps', g5(mQps, userKnown), g5(pQps, poolKnown), qRule, m5Ts));
    if (inRule) metrics5m.push(buildShareMetric5m('input_tps', g5(mIn, userKnown), g5(pIn, poolKnown), inRule, m5Ts));
    if (uncRule && active && (m5Unc !== null || p5Unc !== null)) {
      metrics5m.push(buildShareMetric5m('uncached_input_tps', m5Unc, p5Unc, uncRule, m5Ts));
    }
    if (outRule) metrics5m.push(buildShareMetric5m('output_tps', g5(mOut, userKnown), g5(pOut, poolKnown), outRule, m5Ts));

    const windows: Record<string, unknown> = {};
    for (const key of ['w5m', 'w1h', 'w6h', 'w24h', 'w7d', 'peak_hour'] as const) {
      const wr = detail.windowsRich[key];
      if (!wr || wr.mineRequests === null || wr.poolRequests === null) continue;
      const mTok = (wr.mineTokensIn ?? 0) + (wr.mineTokensOut ?? 0) + (wr.mineTokensThought ?? 0);
      const pTok = (wr.poolTokensIn ?? 0) + (wr.poolTokensOut ?? 0) + (wr.poolTokensThought ?? 0);
      const wObj: Record<string, number> = {
        mineRequests: wr.mineRequests,
        poolRequests: wr.poolRequests,
        mineTokensIn: wr.mineTokensIn ?? 0,
        poolTokensIn: wr.poolTokensIn ?? 0,
        mineTokensOut: wr.mineTokensOut ?? 0,
        poolTokensOut: wr.poolTokensOut ?? 0,
      };
      for (const f of ['tsMs', 'observedHours', 'totalHours', 'mineErrors429', 'poolErrors429', 'mineUncachedIn', 'poolUncachedIn', 'mineTokensThought', 'poolTokensThought', 'ttftP50Ms', 'decodeUtilPct'] as const) {
        if (wr[f] !== null) wObj[f] = wr[f]!;
      }
      if (wr.poolRequests > 0) wObj['requestSharePct'] = Math.min(100, (wr.mineRequests / wr.poolRequests) * 100);
      if (pTok > 0) wObj['tokenSharePct'] = Math.min(100, (mTok / pTok) * 100);
      if (wr.poolCacheHitPct !== null) wObj['cacheHitPct'] = wr.poolCacheHitPct;
      windows[key] = wObj;
    }

    const hSrc = detail.windowsRich.w1h ?? detail.windowsRich.w6h ?? detail.windowsRich.w24h;
    const cacheHit = detail.windowsRich.w5m?.poolCacheHitPct ?? hSrc?.poolCacheHitPct ?? null;
    const health =
      cacheHit !== null || hSrc?.ttftP50Ms != null || hSrc?.decodeUtilPct != null
        ? {
            ...(cacheHit !== null ? { cacheHitPct: cacheHit } : {}),
            ...(hSrc?.ttftP50Ms != null ? { ttftP50Ms: hSrc.ttftP50Ms } : {}),
            ...(hSrc?.decodeUtilPct != null ? { decodeUtilPct: hSrc.decodeUtilPct } : {}),
          }
        : undefined;

    const hasDims =
      userKnown && poolKnown && mQps !== null && pQps !== null && mIn !== null && pIn !== null && mOut !== null && pOut !== null;
    const guardrailSeries =
      userKnown && poolKnown
        ? detail.series5m
            .filter(
              (p) =>
                p.mineQps !== null &&
                p.poolQps !== null &&
                p.mineInTps !== null &&
                p.poolInTps !== null &&
                p.mineOutTps !== null &&
                p.poolOutTps !== null,
            )
            .map((p) => ({
              tsMs: p.tsMs,
              mineQps: p.mineQps!,
              poolQps: p.poolQps!,
              mineInTps: p.mineInTps!,
              poolInTps: p.poolInTps!,
              ...(p.mineUncachedInTps !== null ? { mineUncachedInTps: p.mineUncachedInTps } : {}),
              ...(p.poolUncachedInTps !== null ? { poolUncachedInTps: p.poolUncachedInTps } : {}),
              mineOutTps: p.mineOutTps!,
              poolOutTps: p.poolOutTps!,
            }))
        : [];
    const guardrail =
      qRule && inRule && outRule
        ? {
            slotId: agg.slotId,
            updatedMs: agg.updatedMs,
            ...(sampleTsMs !== null ? { sampleTsMs } : {}),
            requireOverload: bounds?.requireEndpointOverload ?? true,
            endpointOverloaded: active?.endpointOverloaded ?? false,
            volumeFloorMet: active?.volumeFloorMet ?? false,
            wouldTrigger: active?.wouldTrigger ?? false,
            ...(bounds?.clampHours != null && bounds.clampHours > 0 ? { clampHours: bounds.clampHours } : {}),
            dims: {
              qps: { mine: hasDims ? mQps : 0, pool: hasDims ? pQps : 0, minFloor: qRule.minFloor, shareFraction: qRule.shareFraction },
              input_tps: { mine: hasDims ? mIn : 0, pool: hasDims ? pIn : 0, minFloor: inRule.minFloor, shareFraction: inRule.shareFraction },
              output_tps: { mine: hasDims ? mOut : 0, pool: hasDims ? pOut : 0, minFloor: outRule.minFloor, shareFraction: outRule.shareFraction },
            },
            series24h: guardrailSeries,
            ...(Object.keys(windows).length > 0 ? { windows } : {}),
            ...(health ? { health } : {}),
            ...(agg.sourceLinks.length > 0 ? { sourceLinks: agg.sourceLinks } : {}),
          }
        : undefined;

    const winSec = bounds?.windowSeconds ?? 300;
    const winLabel =
      winSec % 3600 === 0 ? `${winSec / 3600}h` : winSec % 60 === 0 ? `${winSec / 60}m` : `${winSec}s`;
    const user429Count1h = detail.windowsRich.w1h?.mineErrors429 ?? null;
    const cap429Pct =
      active?.overloadErrorRate != null
        ? round2(active.overloadErrorRate * 100)
        : detail.windowsRich.w1h?.poolDeniedPct ?? null;

    const asOf = agg.updatedMs;
    const unavail = { origin: 'unavailable', reason: 'provider_does_not_report' } as const;
    const rep = (v: number) => ({ origin: 'reported', value: v, as_of_ms: asOf });
    const gAxes = guardrail
      ? (['qps', 'input_tps', 'output_tps'] as const).map((axis) => {
          const d = guardrail.dims[axis];
          const shareVal = userKnown && d.pool > 0 ? rep(d.mine / d.pool) : unavail;
          return {
            axis,
            local_mine: unavail,
            account_mine: userKnown ? rep(d.mine) : unavail,
            pool_total: rep(d.pool),
            share: shareVal,
            limit_share: d.shareFraction > 0 ? d.shareFraction : null,
            min_floor: d.minFloor > 0 ? d.minFloor : null,
          };
        })
      : [];
    const winMs = winLabel === '5m' ? 300_000 : winLabel === '1h' ? 3_600_000 : 86_400_000;

    synthesized.push({
      bucket_key: bucketKey,
      bucket_id: agg.slotId,
      display_name: detail.label ?? (detail.endpointDisplay ? `${agg.slotId} (${detail.endpointDisplay})` : agg.slotId),
      provider: agg.provider,
      surface: agg.surface,
      sharing_scope: 'shared_pool',
      pool_kind: 'slot',
      stale_after_ms: DEFAULT_QUOTA_STALE_AFTER_MS,
      errors_429_tracked: userKnown,
      updated_ms: agg.updatedMs,
      constraints: [
        {
          kind: 'shared_pool_guardrail',
          id: 'guardrail',
          label: `${agg.slotId} fair-share guardrail`,
          pool_id: agg.slotId,
          window_ms: winMs,
          require_overload: guardrail?.requireOverload ?? true,
          endpoint_overloaded: guardrail?.endpointOverloaded ?? false,
          volume_floor_met: guardrail?.volumeFloorMet ?? false,
          would_trigger: guardrail?.wouldTrigger ?? false,
          clamp_hours: guardrail?.clampHours ?? null,
          axes: gAxes,
          source_links: agg.sourceLinks,
        },
      ],
      meta: {
        poolKind: 'slot',
        staleAfterMs: DEFAULT_QUOTA_STALE_AFTER_MS,
        errors429Tracked: userKnown,
        ...(user429Count1h !== null ? { userQuota429Count1h: Math.round(user429Count1h) } : {}),
        ...(cap429Pct !== null ? { capacity429Pct1h: cap429Pct } : {}),
        ...(agg.sourceLinks.length > 0 ? { sourceLinks: agg.sourceLinks } : {}),
        ...(guardrail ? { guardrail } : {}),
        ...(metrics5m.length > 0 ? { metrics5m } : {}),
      },
    });
  }

  return {
    buckets: synthesized.length > 0 ? [...rawBuckets, ...synthesized] : rawBuckets,
    detailBySlot,
  };
}

function mergeWindowsRich(
  base: Readonly<Partial<Record<QuotaWindowKey, SlotWindowRich>>>,
  next: Readonly<Partial<Record<QuotaWindowKey, SlotWindowRich>>>,
): Readonly<Partial<Record<QuotaWindowKey, SlotWindowRich>>> {
  const out: Partial<Record<QuotaWindowKey, SlotWindowRich>> = { ...base };
  for (const [k, n] of Object.entries(next) as [QuotaWindowKey, SlotWindowRich | undefined][]) {
    const b = base[k];
    if (!n) continue;
    const sm = b && n.mineTokensIn !== null && n.mineTokensIn === b.mineTokensIn;
    const sp = b && n.poolTokensIn !== null && n.poolTokensIn === b.poolTokensIn;
    out[k] = b
      ? {
          ...n,
          mineUncachedIn: n.mineUncachedIn ?? (sm ? b.mineUncachedIn : null),
          poolUncachedIn: n.poolUncachedIn ?? (sp ? b.poolUncachedIn : null),
          userCacheHitPct: n.userCacheHitPct ?? (sm ? b.userCacheHitPct : null),
          capacitySlotsTotal: n.capacitySlotsTotal ?? b.capacitySlotsTotal ?? null,
          capacitySlotsUsed: n.capacitySlotsUsed ?? b.capacitySlotsUsed ?? null,
          capacitySlotsOurs: n.capacitySlotsOurs ?? b.capacitySlotsOurs ?? null,
        }
      : n;
  }
  return out;
}

function mergeSeries5mUncached(
  base: readonly SlotSeries5mPoint[],
  next: readonly SlotSeries5mPoint[],
): readonly SlotSeries5mPoint[] {
  if (!next.length) return base;
  if (!base.length) return next;
  const byTs = new Map(base.map((p) => [p.tsMs, p]));
  return next.map((p) => {
    const b = byTs.get(p.tsMs);
    return b
      ? {
          ...p,
          mineUncachedInTps: p.mineUncachedInTps ?? (p.mineInTps === b.mineInTps ? b.mineUncachedInTps : null),
          poolUncachedInTps: p.poolUncachedInTps ?? (p.poolInTps === b.poolInTps ? b.poolUncachedInTps : null),
          capacitySlotsTotal: p.capacitySlotsTotal ?? b.capacitySlotsTotal ?? null,
          capacitySlotsUsed: p.capacitySlotsUsed ?? b.capacitySlotsUsed ?? null,
          capacitySlotsOurs: p.capacitySlotsOurs ?? b.capacitySlotsOurs ?? null,
        }
      : p;
  });
}

/** Parses optional `meta.agent_attachments`, dropping malformed source entries and invalid totals. */
export function parseSlotAgentAttachments(raw: unknown): SlotAgentAttachments | null {
  if (!isRecord(raw)) return null;
  const attachedTotal = cleanNonNegCount(pick(raw, 'attachedTotal', 'attached_total'));
  const active10mTotal = cleanNonNegCount(pick(raw, 'active10mTotal', 'active_10m_total'));
  if (attachedTotal === null || active10mTotal === null) return null;
  const rawList = pick(raw, 'bySource', 'by_source');
  const bySource: SlotAgentSourceCount[] = [];
  if (Array.isArray(rawList)) {
    for (const it of rawList) {
      if (!isRecord(it)) continue;
      const source = strOf(it['source']).trim();
      const attached = cleanNonNegCount(it['attached']);
      const active10m = cleanNonNegCount(pick(it, 'active10m', 'active_10m'));
      if (source && attached !== null && active10m !== null) bySource.push({ source, attached, active10m });
    }
  }
  return { attachedTotal, active10mTotal, bySource, updatedAtMs: posTimestamp(pick(raw, 'updatedAtMs', 'updated_at_ms')) };
}

function fmtAgentPair(att: number, act: number): string {
  return `${formatNumber(att)} attached · ${formatNumber(act)} active (10m)`;
}

function applyMetaCapacity(
  d: SlotTelemetryDetail | null,
  meta: Readonly<Record<string, unknown>>,
): SlotTelemetryDetail | null {
  if (!d) return null;
  const s = (c: string, k: string): string | null => strOf(pick(meta, c, k)) || null;
  const cap = d.capacitySlotsTotal === null ? parseCapTriple(meta, true, true) : null;
  const bm = d.backingModel ?? s('backingModel', 'backing_model');
  const bmd = d.backingModelDetail ?? s('backingModelDetail', 'backing_model_detail');
  const bh = d.backingHardware ?? s('backingHardware', 'backing_hardware');
  const bhd = d.backingHardwareDetail ?? s('backingHardwareDetail', 'backing_hardware_detail');
  const cn = d.capacitySlotsNote ?? s('capacitySlotsNote', 'capacity_slots_note');
  const aa = parseSlotAgentAttachments(pick(meta, 'agentAttachments', 'agent_attachments')) ?? d.agentAttachments ?? null;
  if (
    bm === d.backingModel &&
    bmd === d.backingModelDetail &&
    bh === d.backingHardware &&
    bhd === d.backingHardwareDetail &&
    cn === d.capacitySlotsNote &&
    aa === (d.agentAttachments ?? null) &&
    (!cap || cap.capacitySlotsTotal === null)
  ) {
    return d;
  }
  return {
    ...d,
    backingModel: bm,
    backingModelDetail: bmd,
    backingHardware: bh,
    backingHardwareDetail: bhd,
    capacitySlotsNote: cn,
    agentAttachments: aa,
    ...(cap && cap.capacitySlotsTotal !== null ? cap : {}),
  };
}

/** Resolves `SlotTelemetryDetail` for a bucket from `meta.slotDetail` / `meta.guardrail_bounds` / `meta.slot_telemetry` + model fallback. */
function resolveBucketSlotDetail(
  metaRaw: Readonly<Record<string, unknown>>,
  guardrail: QuotaGuardrail | null,
  modelFallback: SlotTelemetryDetail | undefined,
): SlotTelemetryDetail | null {
  return applyMetaCapacity(resolveBucketSlotDetailCore(metaRaw, guardrail, modelFallback), metaRaw);
}

function resolveBucketSlotDetailCore(
  metaRaw: Readonly<Record<string, unknown>>,
  guardrail: QuotaGuardrail | null,
  modelFallback: SlotTelemetryDetail | undefined,
): SlotTelemetryDetail | null {
  const sd = metaRaw['slotDetail'] ?? metaRaw['slot_detail'];
  const gb = metaRaw['guardrailBounds'] ?? metaRaw['guardrail_bounds'];
  const st = metaRaw['slotTelemetry'] ?? metaRaw['slot_telemetry'];
  const rawSeries24h =
    pick(metaRaw, 'series24h', 'series_24h') ??
    (isRecord(metaRaw['guardrail']) ? pick(metaRaw['guardrail'], 'series24h', 'series_24h') : undefined);
  if (!sd && !gb && !st) {
    if (!guardrail) return modelFallback ?? null;
    const fromGuardrail = parseSlotTelemetryDetail({
      slotId: guardrail.slotId,
      slotLabel: modelFallback?.label ?? null,
      slotTier: modelFallback?.tier ?? null,
      guardrail,
      rawSeries24h,
    });
    if (!modelFallback) return fromGuardrail;
    if (!fromGuardrail) return modelFallback;
    const grSample = guardrail.sampleTsMs ?? guardrail.updatedMs;
    const mfSample = modelFallback.sampleTsMs ?? 0;
    // When an explicit `slot:*` row carries fresher guardrail telemetry than `models.meta`, prefer
    // its sample/windows/series while preserving rich model-attached source status, 7d series & bounds.
    if (grSample > mfSample && isSlotUserTelemetryKnown(modelFallback)) {
      const windowsRich = mergeWindowsRich(modelFallback.windowsRich, fromGuardrail.windowsRich);
      const w5 = windowsRich.w5m;
      return {
        ...modelFallback,
        sampleTsMs: fromGuardrail.sampleTsMs ?? modelFallback.sampleTsMs,
        bounds: modelFallback.bounds ?? fromGuardrail.bounds,
        latestUncachedMineTps: fromGuardrail.latestUncachedMineTps ?? winRate(w5, w5?.mineUncachedIn),
        latestUncachedPoolTps: fromGuardrail.latestUncachedPoolTps ?? winRate(w5, w5?.poolUncachedIn),
        windowsRich,
        series5m: mergeSeries5mUncached(modelFallback.series5m, fromGuardrail.series5m),
      };
    }
    if (modelFallback.series5m.length === 0 && fromGuardrail.series5m.length > 0 && isSlotUserTelemetryKnown(modelFallback)) {
      return { ...modelFallback, series5m: fromGuardrail.series5m };
    }
    return modelFallback;
  }
  const slotId =
    guardrail?.slotId ||
    modelFallback?.slotId ||
    (isRecord(sd) ? strOf(pick(sd, 'slotId', 'slot_id')) : '') ||
    (isRecord(gb) ? strOf(pick(gb, 'slotId', 'slot_id')) : '') ||
    (isRecord(st) ? strOf(pick(st, 'slotId', 'slot_id')) : '');
  if (!slotId) return modelFallback ?? null;
  const parsed = parseSlotTelemetryDetail({
    slotId,
    slotLabel: modelFallback?.label ?? null,
    slotTier: modelFallback?.tier ?? null,
    guardrailBounds: gb,
    slotTelemetry: st,
    slotDetail: sd,
    guardrail,
    rawSeries24h,
  });
  if (!parsed) return modelFallback ?? null;
  if (!modelFallback) return parsed;
  const merged = {
    ...parsed,
    denyReasons: parsed.denyReasons.length > 0 ? parsed.denyReasons : modelFallback.denyReasons,
    windowsRich: mergeWindowsRich(modelFallback.windowsRich, parsed.windowsRich),
    series5m:
      parsed.series5m.length >= modelFallback.series5m.length
        ? mergeSeries5mUncached(modelFallback.series5m, parsed.series5m)
        : modelFallback.series5m,
    series1h: parsed.series1h.length >= modelFallback.series1h.length ? parsed.series1h : modelFallback.series1h,
  } as Record<string, unknown>;
  for (const k of [
    'label', 'tier', 'endpoint', 'endpointDisplay', 'backingRecipe',
    'backingModel', 'backingModelDetail', 'backingHardware', 'backingHardwareDetail',
    'capacitySlotsTotal', 'capacitySlotsUsed', 'capacitySlotsOurs', 'capacitySlotsNote', 'agentAttachments',
    'quotaPolicy', 'bounds', 'peak24h', 'frequency24h', 'labels',
  ] as const) {
    merged[k] = parsed[k] ?? modelFallback[k];
  }
  return merged as unknown as SlotTelemetryDetail;
}

const fmtRate = (v: number | null): string =>
  v === null ? MISSING_VALUE : v === 0 ? '0' : v < 1 ? formatNumber(v, { maxDecimals: 2 }) : formatSI(v);

function formatRatePair(mine: number | null, pool: number | null, unit: string): string {
  return mine === null && pool === null ? MISSING_VALUE : `${fmtRate(mine)} / ${fmtRate(pool)} ${unit}`;
}

function formatSingleRate(v: number | null, unit: string): string {
  return v === null ? MISSING_VALUE : `${fmtRate(v)} ${unit}`;
}

function buildMetricEval(
  key: SlotMetricKey,
  mine: number | null,
  pool: number | null,
  rule: MetricBoundRule | undefined,
  isStale: boolean,
): SlotMetricEval {
  const meta = SLOT_METRIC_META[key];
  const shareFraction = rule?.shareFraction ?? null;
  const minFloor = rule?.minFloor ?? null;
  const levelText =
    shareFraction !== null ? formatPercent(shareFraction, { maxDecimals: shareFraction * 100 % 1 === 0 ? 0 : 1 }) : MISSING_VALUE;
  const effectiveCeiling = computeEffectiveCeiling(shareFraction, minFloor, pool, mine);
  const shareTerm = shareFraction !== null && pool !== null ? shareFraction * Math.max(pool, mine ?? 0) : null;
  const floorVal = Math.max(0, minFloor ?? 0);
  const floorDominates = shareTerm !== null && floorVal > shareTerm + 1e-12 && floorVal > 0;
  const blockedZeroLimit = mine !== null && shareFraction === 0 && floorVal === 0;
  const sharePct =
    mine === null
      ? null
      : pool !== null && pool > 0
        ? round2((mine / Math.max(pool, mine)) * 100)
        : pool === 0 && mine === 0
          ? 0
          : null;
  const pctOfLevel =
    mine === null
      ? null
      : blockedZeroLimit
        ? 100
        : effectiveCeiling !== null && effectiveCeiling > 0
          ? round2((mine / effectiveCeiling) * 100)
          : sharePct !== null && shareFraction !== null && shareFraction > 0
            ? round2(sharePct / shareFraction)
            : pool === 0 && mine === 0 && shareFraction !== null && shareFraction > 0
              ? 0
              : null;
  const tone: QuotaTone =
    pctOfLevel === null
      ? 'neutral'
      : pctOfLevel >= USAGE_5M_DANGER_PCT
        ? 'danger'
        : pctOfLevel >= USAGE_5M_WARN_PCT
          ? 'warn'
          : 'ok';
  const fmtEvalPct = (v: number | null): string =>
    v !== null ? formatPercent(v / 100, { maxDecimals: v > 0 && v < 10 ? 1 : 0 }) : MISSING_VALUE;
  return {
    key,
    label: meta.label,
    shortLabel: meta.shortLabel,
    unit: meta.unit,
    state: mine === null ? 'unavailable' : isStale ? 'stale' : 'available',
    mineRate: mine,
    poolRate: pool,
    minFloor,
    shareFraction,
    effectiveCeiling,
    sharePct,
    pctOfLevel,
    floorDominates,
    tone,
    shareText: fmtEvalPct(sharePct),
    levelText,
    pctOfLevelText: fmtEvalPct(pctOfLevel),
    rateText: mine !== null || pool !== null ? formatRatePair(mine, pool, meta.unit) : MISSING_VALUE,
    ceilingText: formatSingleRate(effectiveCeiling, meta.unit),
  };
}

const WIN_SEC_MAP: Readonly<Record<QuotaWindowId, number>> = { '5m': 300, '1h': 3600, '6h': 21_600, '24h': 86_400, '7d': 604_800 };

/** Evaluates all 5 shared-slot metrics (`qps`, `input_tps`, `uncached_input_tps`, `output_tps`, `total_tps`) for any window. */
export function evaluateSlotMetrics(bucket: ProjectedBucket, windowId: QuotaWindowId): readonly SlotMetricEval[] {
  const detail = bucket.slotDetail;
  const gr = bucket.guardrail;
  const bounds = detail?.bounds ?? null;
  const grShare = (v: number | undefined): number | null => (v != null && v > 0 ? v : null);
  const fallbackShare =
    bounds?.defaultShareFraction ??
    detail?.fairShareFraction ??
    grShare(gr?.dims.input_tps.shareFraction) ??
    null;

  const ruleFor = (key: SlotMetricKey): MetricBoundRule | undefined => {
    const direct = bounds?.perMetric[key];
    if (direct) return direct;
    const m5 = bucket.metrics5m.find((m) => m.id === key);
    if (m5?.shareLimit != null) {
      return { minFloor: m5.minFloor ?? 0, shareFraction: m5.shareLimit };
    }
    if (gr && (key === 'qps' || key === 'input_tps' || key === 'output_tps')) {
      const d = gr.dims[key];
      if (d.shareFraction > 0 || d.minFloor > 0) {
        return { minFloor: d.minFloor, shareFraction: d.shareFraction };
      }
    }
    if (gr && key === 'uncached_input_tps') {
      const d = gr.dims.input_tps;
      if (d.shareFraction > 0 || d.minFloor > 0) {
        return { minFloor: d.minFloor, shareFraction: d.shareFraction };
      }
    }
    if (key === 'total_tps') {
      const grRule = (d: { readonly minFloor: number; readonly shareFraction: number } | undefined) =>
        d && (d.shareFraction > 0 || d.minFloor > 0)
          ? { minFloor: d.minFloor, shareFraction: d.shareFraction }
          : undefined;
      const inR = bounds?.perMetric.input_tps ?? grRule(gr?.dims.input_tps);
      const outR = bounds?.perMetric.output_tps ?? grRule(gr?.dims.output_tps);
      if (inR && outR) {
        return Math.abs(inR.shareFraction - outR.shareFraction) < 1e-9
          ? { minFloor: inR.minFloor + outR.minFloor, shareFraction: inR.shareFraction }
          : undefined;
      }
    }
    return fallbackShare !== null ? { minFloor: 0, shareFraction: fallbackShare } : undefined;
  };

  // When user telemetry source is unavailable or errored, never fabricate 0% utilization from zeroed counters.
  if (!isSlotUserTelemetryKnown(detail)) {
    const byId = windowId === '5m' ? new Map(bucket.metrics5m.map((m) => [m.id, m])) : null;
    const poolKnown = isSlotPoolTelemetryKnown(detail);
    return SLOT_METRIC_KEYS.map((key) => {
      const pool = poolKnown && byId ? (byId.get(key)?.pool ?? null) : null;
      return buildMetricEval(key, null, pool, ruleFor(key), bucket.isStale);
    });
  }

  const evalAll = (
    mQ: number | null, pQ: number | null,
    mI: number | null, pI: number | null,
    mU: number | null, pU: number | null,
    mO: number | null, pO: number | null,
  ): readonly SlotMetricEval[] => {
    const add = (a: number | null, b: number | null): number | null => (a !== null && b !== null ? a + b : null);
    const ev = (k: SlotMetricKey, m: number | null, p: number | null): SlotMetricEval =>
      buildMetricEval(k, m, p, ruleFor(k), bucket.isStale);
    return [ev('qps', mQ, pQ), ev('input_tps', mI, pI), ev('uncached_input_tps', mU, pU), ev('output_tps', mO, pO), ev('total_tps', add(mI, mO), add(pI, pO))];
  };

  if (windowId === '5m') {
    const byId = new Map(bucket.metrics5m.map((m) => [m.id, m]));
    if (byId.size > 0) {
      return SLOT_METRIC_KEYS.map((key) => {
        const m = byId.get(key);
        const rule = ruleFor(key);
        if (m) return buildMetricEval(key, m.usage, m.pool ?? null, rule, bucket.isStale || m.state === 'stale');
        const mIn = byId.get('input_tps');
        if (key === 'uncached_input_tps') {
          const w5 = detail?.windowsRich.w5m;
          const refTs = mIn?.tsMs ?? null;
          if (w5 && (refTs === null || w5.tsMs === null || w5.tsMs === refTs)) {
            const mU = winRate(w5, w5.mineUncachedIn);
            const pU = winRate(w5, w5.poolUncachedIn);
            if (mU !== null || pU !== null) return buildMetricEval(key, mU, pU, rule, bucket.isStale || mIn?.state === 'stale');
          }
        }
        if (key === 'total_tps') {
          const mOut = byId.get('output_tps');
          if (mIn && mOut && mIn.usage !== null && mOut.usage !== null) {
            const pTot = mIn.pool != null && mOut.pool != null ? mIn.pool + mOut.pool : null;
            return buildMetricEval(key, mIn.usage + mOut.usage, pTot, rule, bucket.isStale || mIn.state === 'stale' || mOut.state === 'stale');
          }
        }
        return buildMetricEval(key, null, null, rule, bucket.isStale);
      });
    }
    if (gr) {
      const d = gr.dims;
      return evalAll(d.qps.mine, d.qps.pool, d.input_tps.mine, d.input_tps.pool, detail?.latestUncachedMineTps ?? null, detail?.latestUncachedPoolTps ?? null, d.output_tps.mine, d.output_tps.pool);
    }
  }

  // Multi-window (`1h`, `6h`, `24h`, `7d`, or `5m` fallback) from windowsRich or aggregated series5m/series1h.
  const wr = detail?.windowsRich[`w${windowId}` as QuotaWindowKey] ?? null;
  if (wr && wr.durationSeconds > 0) {
    const r = (v: number | null): number | null => winRate(wr, v);
    const outSum = (o: number | null, t: number | null): number | null => (o !== null ? (o + (t ?? 0)) / wr.durationSeconds : null);
    return evalAll(r(wr.mineRequests), r(wr.poolRequests), r(wr.mineTokensIn), r(wr.poolTokensIn), r(wr.mineUncachedIn), r(wr.poolUncachedIn), outSum(wr.mineTokensOut, wr.mineTokensThought), outSum(wr.poolTokensOut, wr.poolTokensThought));
  }

  const mean = <T,>(pts: readonly T[], fn: (p: T) => number | null, scale = 1): number | null => {
    let sum = 0;
    let n = 0;
    for (const p of pts) {
      const v = fn(p);
      if (v !== null) { sum += v; n += 1; }
    }
    return n > 0 ? sum / (n * scale) : null;
  };
  const s5 = detail?.series5m ?? [];
  if (s5.length > 0 && windowId !== '7d') {
    const cutoff = s5[s5.length - 1]!.tsMs - WIN_SEC_MAP[windowId] * 1000;
    const pts = s5.filter((p) => p.tsMs >= cutoff);
    if (pts.length > 0) {
      return evalAll(mean(pts, (p) => p.mineQps), mean(pts, (p) => p.poolQps), mean(pts, (p) => p.mineInTps), mean(pts, (p) => p.poolInTps), mean(pts, (p) => p.mineUncachedInTps), mean(pts, (p) => p.poolUncachedInTps), mean(pts, (p) => p.mineOutTps), mean(pts, (p) => p.poolOutTps));
    }
  }

  const s1h = detail?.series1h ?? [];
  if (s1h.length > 0 && windowId === '7d') {
    const a = (fn: (p: SlotSeriesHourPoint) => number | null): number | null => mean(s1h, fn, 3600);
    return evalAll(a((p) => p.mineRequests), a((p) => p.poolRequests), a((p) => p.mineTokensIn), a((p) => p.poolTokensIn), a((p) => p.mineUncachedIn), a((p) => p.poolUncachedIn), a((p) => (p.mineTokensOut !== null ? p.mineTokensOut + (p.mineTokensThought ?? 0) : null)), a((p) => (p.poolTokensOut !== null ? p.poolTokensOut + (p.poolTokensThought ?? 0) : null)));
  }

  return SLOT_METRIC_KEYS.map((key) => buildMetricEval(key, null, null, ruleFor(key), bucket.isStale));
}

/** Classifies a shared-slot bucket's active guardrail enforcement state (`ok` / `warn` / `throttled` / `blocked`) & source health. */
export function summarizeGuardrailEnforcement(
  bucket: ProjectedBucket,
  metrics?: readonly SlotMetricEval[],
): GuardrailEnforcementSummary {
  const evals = metrics ?? evaluateSlotMetrics(bucket, '5m');
  const gr = bucket.guardrail;
  const detail = bucket.slotDetail;
  const cooldownModels = bucket.models.filter((m) => m.inCooldown);
  const maxCd = cooldownModels.reduce<number | null>(
    (acc, m) => (m.cooldownRemainingMs !== null && (acc === null || m.cooldownRemainingMs > acc) ? m.cooldownRemainingMs : acc),
    null,
  );
  const allCooldown = bucket.models.length > 0 && cooldownModels.length === bucket.models.length;

  let peakEval: SlotMetricEval | null = null;
  for (const ev of evals) {
    if (ev.pctOfLevel !== null && (!peakEval || ev.pctOfLevel > (peakEval.pctOfLevel ?? -1))) {
      peakEval = ev;
    }
  }
  const peakPct = peakEval?.pctOfLevel ?? (bucket.maxProximity !== null ? round2(bucket.maxProximity * 100) : null);

  let state: GuardrailEnforcement = 'ok';
  let label = 'OK';
  let tone: QuotaTone = 'ok';
  let detailText = 'Within guardrail';

  if (bucket.circuitRemainingMs !== null || allCooldown) {
    state = 'blocked';
    label = 'Blocked';
    tone = 'danger';
    const rem = bucket.circuitRemainingMs ?? maxCd;
    detailText = rem !== null ? `Clamp / cooldown · ${formatShortDuration(rem)} left` : 'Active circuit block';
  } else if (
    gr?.wouldTrigger === true ||
    bucket.health === 'blocked' ||
    bucket.health === 'exhausted' ||
    (peakPct !== null && peakPct >= 100 && (!gr?.requireOverload || gr.endpointOverloaded))
  ) {
    state = 'throttled';
    label = 'Throttled';
    tone = 'danger';
    detailText =
      gr?.clampHours != null && gr.clampHours > 0
        ? `Guardrail tripped · ${formatNumber(gr.clampHours, { maxDecimals: 1 })}h clamp`
        : 'Guardrail threshold exceeded';
  } else if (
    (peakPct !== null && peakPct >= USAGE_5M_WARN_PCT) ||
    cooldownModels.length > 0 ||
    (bucket.userQuota429Count1h !== null && bucket.userQuota429Count1h > 0) ||
    bucket.severity === 'warn' ||
    bucket.severity === 'danger'
  ) {
    state = 'warn';
    label = 'Warning';
    tone = 'warn';
    detailText =
      cooldownModels.length > 0
        ? `${formatNumber(cooldownModels.length)} model${cooldownModels.length === 1 ? '' : 's'} cooling down`
        : peakEval
          ? `${peakEval.shortLabel} at ${peakEval.pctOfLevelText} of ceiling`
          : bucket.reasonText || 'Approaching guardrail';
  } else if (detail?.sourceStatus === 'unavailable' || detail?.sourceStatus === 'error') {
    tone = 'neutral';
    label = 'Unavailable';
    detailText = detail.statusDetail || 'Telemetry source unavailable';
  } else if (gr?.endpointOverloaded) {
    detailText = bucket.poolOverloadIdle ? 'Pool overloaded · 0% yours' : 'Pool overloaded · within ceiling';
  } else if (peakEval && peakEval.pctOfLevel !== null) {
    detailText = `Peak ${peakEval.shortLabel} ${peakEval.pctOfLevelText} of ${peakEval.levelText} ceiling`;
  }

  const share =
    detail?.bounds?.defaultShareFraction ??
    detail?.fairShareFraction ??
    gr?.dims.input_tps.shareFraction ??
    evals.find((e) => e.shareFraction !== null)?.shareFraction ??
    null;
  const allowedSharePct = share !== null ? round2(share * 100) : null;
  const allowedLevelText =
    share !== null ? formatPercent(share, { maxDecimals: share * 100 % 1 === 0 ? 0 : 1 }) : MISSING_VALUE;

  const allMetricsUnknown =
    bucket.metrics5m.length > 0 && bucket.metrics5m.every((m) => m.state === 'unknown' && m.usage === null);
  const userUnknown = !isSlotUserTelemetryKnown(detail) || allMetricsUnknown;
  const sourceStatus: GuardrailSourceStatus =
    detail?.sourceStatus ??
    (allMetricsUnknown
      ? 'unavailable'
      : gr || evals.some((e) => e.mineRate !== null)
        ? 'available'
        : 'unavailable');
  if (state === 'ok' && (userUnknown || sourceStatus === 'unavailable' || sourceStatus === 'error')) {
    tone = 'neutral';
    label = sourceStatus === 'error' ? 'Error' : 'Unavailable';
    detailText =
      detail?.statusDetail ||
      (sourceStatus === 'partial' ? 'User telemetry unavailable' : 'Telemetry source unavailable');
  }
  const sourceLabel =
    sourceStatus === 'available'
      ? 'Available'
      : sourceStatus === 'partial'
        ? 'Partial'
        : sourceStatus === 'error'
          ? 'Error'
          : 'Unavailable';
  const sourceTone: QuotaTone =
    sourceStatus === 'available' ? 'ok' : sourceStatus === 'partial' ? 'warn' : 'neutral';
  const srcParts: string[] = [];
  if (detail?.userSourceLabel) srcParts.push(`You: ${detail.userSourceLabel}`);
  if (detail?.endpointSourceLabel) srcParts.push(`Pool: ${detail.endpointSourceLabel}`);

  return {
    state,
    label,
    tone,
    detail: detailText,
    allowedSharePct,
    allowedLevelText,
    sourceStatus,
    sourceLabel,
    sourceTone,
    sourceProvenance: srcParts.join(' · '),
    cooldownModelsCount: cooldownModels.length,
    maxCooldownRemainingMs: maxCd,
  };
}

function healthToSeverity(h: QuotaHealth): QuotaSeverity {
  if (h === 'blocked' || h === 'exhausted' || h === 'danger') return 'danger';
  if (h === 'warn') return 'warn';
  if (h === 'stale') return 'stale';
  return 'ok';
}

function healthToTone(h: QuotaHealth): QuotaTone {
  if (h === 'blocked' || h === 'exhausted' || h === 'danger') return 'danger';
  if (h === 'warn' || h === 'stale') return 'warn';
  if (h === 'ok') return 'ok';
  return 'neutral';
}

function scopeLabelOf(
  poolKind: QuotaPoolKind,
  scope: QuotaSharingScope,
  constraints: readonly QuotaConstraint[],
): string {
  if (poolKind === 'slot' || hasConstraintKind(constraints, 'shared_pool_guardrail')) return 'Shared slot';
  if (hasConstraintKind(constraints, 'local_capacity')) return 'Local server';
  if (hasConstraintKind(constraints, 'provisioned_capacity')) return 'Provisioned';
  if (
    hasConstraintKind(constraints, 'rate_limit') &&
    !hasConstraintKind(constraints, 'rolling_budget') &&
    !hasConstraintKind(constraints, 'credit_balance')
  ) {
    return scope === 'shared_pool' ? 'Shared rate' : 'Rate limit';
  }
  if (scope === 'shared_pool') return 'Shared pool';
  if (scope === 'shared_user') return 'Per-user shared';
  return 'Per-user';
}

interface UsageBucketStats {
  req5m: number;
  err5m: number;
  tok5m: number;
  has5m: boolean;
  latest5mTsMs: number | null;
  req15m: number;
  err15m: number;
  req1h: number;
  err1h: number;
  has1h: boolean;
  req24h: number;
  reqWin: number;
  tokWin: number;
  cachedWin: number;
  inWin: number;
}

function emptyUsageStats(): UsageBucketStats {
  return {
    req5m: 0,
    err5m: 0,
    tok5m: 0,
    has5m: false,
    latest5mTsMs: null,
    req15m: 0,
    err15m: 0,
    req1h: 0,
    err1h: 0,
    has1h: false,
    req24h: 0,
    reqWin: 0,
    tokWin: 0,
    cachedWin: 0,
    inWin: 0,
  };
}

function addUsage(stats: UsageBucketStats, u: UsageRowInput, nowMs: number, winMs: number): void {
  const age = nowMs - u.ts_ms;
  if (!Number.isFinite(age) || age < -WINDOW_5M_SKEW_MS) return;
  const req = nonNegNum(u.requests) ?? 0;
  const err = nonNegNum(u.errors_429) ?? 0;
  const effReq = Math.max(req, err);
  const tIn = nonNegNum(u.tokens_in) ?? 0;
  const tCached = nonNegNum(u.tokens_cached) ?? 0;
  const tOut = nonNegNum(u.tokens_out) ?? 0;
  const tThought = nonNegNum(u.tokens_thought) ?? 0;
  const tokTotal = tIn + tCached + tOut + tThought;
  if (age <= WINDOW_5M_MS) {
    stats.req5m += effReq;
    stats.err5m += err;
    stats.tok5m += tokTotal;
    stats.has5m = true;
    stats.latest5mTsMs = stats.latest5mTsMs === null ? u.ts_ms : Math.max(stats.latest5mTsMs, u.ts_ms);
  }
  if (age <= WINDOW_15M_MS) {
    stats.req15m += effReq;
    stats.err15m += err;
  }
  if (age <= BURN_WINDOW_MS) {
    stats.req1h += effReq;
    stats.err1h += err;
    stats.has1h = true;
  }
  if (age <= WINDOW_24H_MS) stats.req24h += effReq;
  if (age <= winMs) {
    stats.reqWin += effReq;
    stats.tokWin += tokTotal;
    stats.cachedWin += tCached;
    stats.inWin += tIn + tCached;
  }
}

function unwrapRow(raw: Readonly<Record<string, unknown>>): Readonly<Record<string, unknown>> {
  const fields = raw['fields'];
  return isRecord(fields) ? fields : raw;
}

function escalateHealth(cur: QuotaHealth, cand: QuotaHealth): QuotaHealth {
  return HEALTH_RANK[cand] < HEALTH_RANK[cur] ? cand : cur;
}

function classifyBucketHealth(args: {
  readonly constraintRows: readonly ProjectedConstraintRow[];
  readonly isUnmetered: boolean;
  readonly hasMeteredConstraint: boolean;
  readonly isStale: boolean;
  readonly windowExpired: boolean;
  readonly remainingPct: number | null;
  readonly resetTimeMs: number | null;
  readonly resetHrs: number | null;
  readonly burnPctPerHr: number | null;
  readonly etaHrs: number | null;
  readonly projectedAtResetPct: number | null;
  readonly circuitActive: boolean;
  readonly user429Count1h: number | null;
  readonly user429Pct1h: number | null;
  readonly utilizationPct15m: number | null;
  readonly guardrail: QuotaGuardrail | null;
  readonly maxMetric5m: ProjectedMetric5m | null;
  readonly hasStale5mOnly: boolean;
  readonly maxProximity: number | null;
  readonly mineRequests15m: number;
  readonly userThrottlePct15m: number;
  readonly user429Count15m: number;
  readonly prior: PriorBucketState | undefined;
}): { readonly health: QuotaHealth; readonly severity: QuotaSeverity } {
  const { constraintRows, isStale, windowExpired, remainingPct, projectedAtResetPct } = args;
  if (args.isUnmetered) return { health: 'unmetered', severity: 'ok' };

  const freshGuardrailTrip =
    args.guardrail?.wouldTrigger === true &&
    (args.maxMetric5m !== null || (!args.hasStale5mOnly && !isStale));
  const blockedConstraint = constraintRows.some((r) => r.health === 'blocked');
  if (args.circuitActive || freshGuardrailTrip || blockedConstraint || args.maxMetric5m?.state === 'blocked') {
    return { health: 'blocked', severity: 'danger' };
  }

  // Evaluate every non-expired metered constraint compositionally (worst constraint wins).
  const activeMetered = constraintRows.filter((r) => r.kind !== 'unmetered' && !r.windowExpired);
  if (windowExpired && activeMetered.length === 0) {
    return { health: 'stale', severity: 'stale' };
  }

  if (!args.hasMeteredConstraint) {
    return isStale ? { health: 'stale', severity: 'stale' } : { health: 'ok', severity: 'ok' };
  }

  let health: QuotaHealth = 'ok';
  let burnOnlyEscalation = false;

  for (const row of activeMetered) {
    if (row.health === 'stale') continue;
    // Shared-pool guardrail uses fresh 5m metrics when available (checked below).
    if (row.kind === 'shared_pool_guardrail' && (args.maxMetric5m !== null || args.hasStale5mOnly)) {
      continue;
    }
    if (
      row.kind === 'rolling_budget' &&
      row.health === 'warn' &&
      (row.remainingPct === null || row.remainingPct > 25.0)
    ) {
      if (isStale) continue;
      if (health === 'ok') burnOnlyEscalation = true;
    }
    if (
      row.kind === 'rolling_budget' &&
      row.health === 'danger' &&
      row.remainingPct !== null &&
      row.remainingPct > 10.0 &&
      isStale
    ) {
      health = escalateHealth(health, 'warn');
      continue;
    }
    health = escalateHealth(health, row.health);
  }

  const hasRolling = constraintRows.some((r) => r.kind === 'rolling_budget' || r.kind === 'credit_balance');
  const hasGuardrail = constraintRows.some((r) => r.kind === 'shared_pool_guardrail');
  const hasRate = constraintRows.some((r) => r.kind === 'rate_limit');

  if (hasRolling) {
    if ((args.user429Count1h ?? 0) >= 3 && (args.user429Pct1h ?? 0) >= 5.0) {
      health = escalateHealth(health, 'danger');
      burnOnlyEscalation = false;
    } else if ((args.user429Count1h ?? 0) >= 2 && (args.user429Pct1h ?? 0) >= 2.0) {
      health = escalateHealth(health, 'warn');
      burnOnlyEscalation = false;
    }
  }
  if (hasGuardrail) {
    const pct5m = args.maxMetric5m?.pctOfLevel ?? null;
    if (
      (pct5m !== null && pct5m >= USAGE_5M_DANGER_PCT) ||
      (args.mineRequests15m >= 5 && args.userThrottlePct15m >= 10.0)
    ) {
      health = escalateHealth(health, 'danger');
    } else if (
      (pct5m !== null && pct5m >= USAGE_5M_WARN_PCT) ||
      (args.guardrail?.endpointOverloaded === true && args.mineRequests15m > 0 && pct5m !== null) ||
      (args.mineRequests15m >= 5 && args.userThrottlePct15m >= 2.0)
    ) {
      health = escalateHealth(health, 'warn');
    } else if (args.hasStale5mOnly && health === 'ok') {
      health = 'stale';
    }
  }
  if (hasRate) {
    const pct5m = args.maxMetric5m?.pctOfLevel ?? null;
    if (
      (pct5m !== null && pct5m >= USAGE_5M_DANGER_PCT) ||
      (args.mineRequests15m >= 5 && args.userThrottlePct15m >= 10.0 && args.user429Count15m >= 3)
    ) {
      health = escalateHealth(health, 'danger');
    } else if (
      (pct5m !== null && pct5m >= USAGE_5M_WARN_PCT) ||
      (args.utilizationPct15m !== null && args.utilizationPct15m >= 80.0) ||
      (args.mineRequests15m >= 5 && args.userThrottlePct15m >= 2.0 && args.user429Count15m >= 2)
    ) {
      health = escalateHealth(health, 'warn');
    }
  }

  // Anti-flicker hysteresis within the same reset window (specs/workbench.md).
  const prior = args.prior;
  const crossedReset =
    prior !== undefined &&
    prior.resetTimeMs !== null &&
    args.resetTimeMs !== null &&
    args.resetTimeMs > prior.resetTimeMs;
  if (prior && !crossedReset && !burnOnlyEscalation) {
    if (prior.severity === 'danger' && (health === 'warn' || health === 'ok')) {
      if (hasRolling && remainingPct !== null && remainingPct < 12.0) {
        health = 'danger';
      } else if (hasGuardrail && (args.maxProximity ?? 0) >= 0.95) {
        health = 'danger';
      }
    }
    if ((prior.severity === 'warn' || prior.severity === 'danger') && health === 'ok') {
      if (
        hasRolling &&
        remainingPct !== null &&
        (remainingPct < 28.0 || (!isStale && projectedAtResetPct !== null && projectedAtResetPct < 10.0))
      ) {
        health = 'warn';
      } else if (hasGuardrail && (args.maxProximity ?? 0) >= 0.75) {
        health = 'warn';
      } else if (hasRate && args.utilizationPct15m !== null && args.utilizationPct15m >= 75.0) {
        health = 'warn';
      }
    }
  }

  if (health === 'ok' && (isStale || constraintRows.some((r) => r.health === 'stale'))) {
    health = 'stale';
  }
  return { health, severity: healthToSeverity(health) };
}

// Precedence: (1) explicit `models.quota_dial` (`'default'` or plugin `dial.source`/provider),
// (2) active default model's plugin `dial` wiring when present, (3) max `used / cap` across active metered pools.
// Intentionally independent of the view's selected `windowId` so shared-slot dials stay pinned to trailing 5m.
function resolveQuotaPillState(
  buckets: readonly ProjectedBucket[],
  opts: {
    readonly models: readonly ProjectedModel[];
    readonly defaultModel: string | null;
    readonly quotaDial: string | null;
    readonly suppressedKeys: ReadonlySet<string>;
    readonly disabledBucketKeys: ReadonlySet<string>;
    readonly usage5mErrByBucket: ReadonlyMap<string, { readonly req: number; readonly err: number }>;
    readonly nowMs: number;
  },
): QuotaPillState {
  const allNonHidden = buckets.filter((b) => !b.hidden && b.providerEnabled);
  const totalBuckets = allNonHidden.length;
  const isActive = (b: ProjectedBucket): boolean =>
    !opts.suppressedKeys.has(b.bucketKey) && !opts.disabledBucketKeys.has(b.bucketKey);
  const pre = resolveConfiguredPillOverride(
    buckets,
    allNonHidden,
    isActive,
    opts.models,
    opts.defaultModel,
    opts.quotaDial,
    opts.nowMs,
  );
  if ('health' in pre) return pre;
  const { dialSource, nonHidden } = pre;

  const eligible = nonHidden.filter((b) => b.topbarEligible);
  const sortedEligible = [...eligible].sort(compareBucketsByRisk);
  const capCandidates = nonHidden.filter(
    (b) =>
      !b.isUnmetered &&
      b.hasMeteredConstraint &&
      isActive(b) &&
      (b.topbarEligible || b.scopeCategory === 'shared-slot'),
  );
  const freshCap = capCandidates
    .filter((b) => b.capProximityPct !== null)
    .sort((a, b) => {
      const blk =
        (b.health === 'blocked' || b.maxMetric5m?.state === 'blocked' ? 1 : 0) -
        (a.health === 'blocked' || a.maxMetric5m?.state === 'blocked' ? 1 : 0);
      if (blk !== 0) return blk;
      const diff = (b.capProximityPct ?? -1) - (a.capProximityPct ?? -1);
      return Math.abs(diff) > 1e-6 ? diff : compareBucketsByRisk(a, b);
    });
  const staleSlots = capCandidates.filter(
    (b) => b.capProximityPct === null && (b.hasStale5m || b.dial?.state === 'stale'),
  );
  const blocked =
    sortedEligible.find(
      (b) => b.health === 'blocked' && (b.circuitRemainingMs !== null || b.capProximityPct !== null || (!b.hasStale5m && !b.isStale)),
    ) ?? null;
  const err429 =
    sortedEligible.find((b) => {
      if (!b.errors429Tracked) return false;
      const st = opts.usage5mErrByBucket.get(b.bucketKey);
      if (!st || st.err < 3) return false;
      const rate = st.req > 0 ? (st.err / st.req) * 100 : 100;
      const rateOnly =
        hasConstraintKind(b.constraints, 'rate_limit') &&
        !hasConstraintKind(b.constraints, 'rolling_budget') &&
        !hasConstraintKind(b.constraints, 'shared_pool_guardrail');
      return (st.req >= 5 && rate >= 10) || (!rateOnly && rate >= 5);
    }) ?? null;
  const dangerEl = sortedEligible.find((b) => b.severity === 'danger') ?? null;
  const warnEl = sortedEligible.find((b) => b.severity === 'warn') ?? null;
  const hasStale = sortedEligible.some((b) => b.isStale || b.windowExpired) || staleSlots.length > 0;

  if (freshCap.length > 0) {
    const win = freshCap[0]!;
    const maxPct = win.capProximityPct!;
    const isBlocked = blocked !== null || win.health === 'blocked' || win.maxMetric5m?.state === 'blocked';
    const isExhausted =
      !isBlocked &&
      (win.health === 'exhausted' ||
        win.constraintRows.some((r) => r.kind === 'rolling_budget' && r.remainingPct === 0));
    const health: QuotaHealth =
      isBlocked ? 'blocked'
      : isExhausted ? 'exhausted'
      : maxPct >= DEFAULT_DIAL_DANGER_PCT || err429 || dangerEl
        ? (dangerEl?.health === 'exhausted' ? 'exhausted' : 'danger')
        : maxPct >= DEFAULT_DIAL_WARN_PCT || warnEl ? 'warn'
        : 'ok';
    const severity: QuotaSeverity = health === 'blocked' || health === 'exhausted' || health === 'danger' ? 'danger' : health === 'warn' ? 'warn' : 'ok';
    const { marker, glyph, word } = pillMarkers(health, severity);
    const gov = isBlocked && blocked ? blocked : win;
    const worst =
      isBlocked && blocked ? blocked
      : maxPct < DEFAULT_DIAL_DANGER_PCT && (dangerEl ?? err429) ? (dangerEl ?? err429)!
      : maxPct < DEFAULT_DIAL_WARN_PCT && warnEl ? warnEl
      : win;
    const baseSummary = win.capSummaryText ?? `${formatCompactPct(maxPct)} of cap`;
    const detail = [win.displayName];
    if (win.capMetricLabel) detail.push(win.capMetricLabel);
    if (win.resetInMs !== null) detail.push(`resets ${formatShortDuration(win.resetInMs)}`);
    else if (win.capWindowLabel) detail.push(win.capWindowLabel);
    let headlineText = baseSummary;
    let subheadlineText = detail.join(' · ');
    if (isBlocked && ((blocked && blocked.bucketKey !== win.bucketKey) || win.circuitRemainingMs !== null)) {
      headlineText = `Blocked · ${baseSummary}`;
      subheadlineText = `${gov.displayName} · ${gov.reasonText}`;
    } else if (severity === 'danger' && maxPct < DEFAULT_DIAL_DANGER_PCT && worst.bucketKey !== win.bucketKey) {
      subheadlineText = `${worst.displayName} · ${worst.reasonText} · ${win.displayName}`;
    }
    const extBlocked = isBlocked && blocked !== null && win.maxMetric5m?.state !== 'blocked' && win.capacity !== 0;
    const seen = new Set<string>();
    const orderedPop: ProjectedBucket[] = [];
    for (const b of [
      ...(isBlocked && blocked ? [blocked] : []),
      ...freshCap,
      ...sortedEligible.filter((x) => x.severity !== 'ok' || x.isStale || x.windowExpired),
      ...sortedEligible,
    ]) {
      if (!seen.has(b.bucketKey)) {
        seen.add(b.bucketKey);
        orderedPop.push(b);
      }
    }
    return makePillState({
      health,
      severity,
      tone: severity,
      marker,
      glyph,
      dialSource,
      gaugeFraction: isBlocked ? 1 : (win.capProximityFraction ?? round4(Math.min(1, Math.max(0, maxPct / 100)))),
      capProximityPct: maxPct,
      metricLabel: win.capMetricLabel,
      windowLabel: win.capWindowLabel,
      governingBucket: gov,
      ...buildQuotaTarget(gov.bucketKey, gov.poolKind, null, gov.capWindowLabel),
      headlineText,
      subheadlineText,
      ariaLabel: extBlocked
        ? `Quota: blocked, ${blocked!.displayName} — ${blocked!.reasonText}`
        : `Quota: ${baseSummary}, ${detail.join(', ')}, ${word}`,
      tooltip: extBlocked
        ? `Quota · blocked (${blocked!.displayName}: ${blocked!.reasonText}) · ${baseSummary}`
        : `Quota · ${baseSummary} · ${subheadlineText}`,
      worstBucket: worst,
      popoverBuckets: orderedPop.slice(0, 5),
      hasStale,
      eligibleCount: Math.max(eligible.length, freshCap.length),
      totalBuckets,
    });
  }

  if (eligible.length === 0 && staleSlots.length === 0) {
    const topPools = [...nonHidden].sort(compareBucketsByRisk).slice(0, 5);
    const hasUnknown = nonHidden.some((b) => !b.isUnmetered);
    const sub = hasUnknown ? 'No usage reported' : 'No constrained active pools';
    return makePillState({
      dialSource,
      headlineText: MISSING_VALUE,
      subheadlineText: sub,
      ariaLabel: hasUnknown ? 'Quota: no usage reported' : 'Quota: healthy, no constrained active pools',
      tooltip: `Quota · ${MISSING_VALUE} (${sub.toLowerCase()})`,
      worstBucket: topPools[0] ?? null,
      popoverBuckets: topPools,
      totalBuckets,
    });
  }

  const staleEl = sortedEligible.filter((b) => b.severity === 'stale' || b.hasStale5m);
  const stalePromoted =
    (sortedEligible.length === 0 && staleSlots.length > 0) ||
    (staleEl.length > 0 &&
      (staleEl.length === sortedEligible.length ||
        staleEl.some((b) => b.isDefaultOrFallback || b.activeAgentsCount > 0 || b.hasStale5m)));
  const worst =
    dangerEl ?? warnEl ?? ((staleEl.length > 0 || staleSlots.length > 0) && stalePromoted ? (staleEl[0] ?? staleSlots[0])! : (sortedEligible[0] ?? staleSlots[0])!);
  const health: QuotaHealth = dangerEl ? dangerEl.health : warnEl ? 'warn' : (staleEl.length > 0 || staleSlots.length > 0) && stalePromoted ? 'stale' : 'ok';
  const severity: QuotaSeverity = dangerEl ? 'danger' : warnEl ? 'warn' : health === 'stale' ? 'stale' : 'ok';
  const atRisk = sortedEligible.filter((b) => b.severity !== 'ok' || b.isStale || b.windowExpired);
  const { marker, glyph, word } = pillMarkers(health, severity);
  let staleAge = worst.freshnessText;
  if (severity === 'stale' && worst.metrics5m.length > 0) {
    const newest = worst.metrics5m.reduce<number | null>((a, m) => (m.tsMs !== null ? Math.max(a ?? m.tsMs, m.tsMs) : a), null);
    if (newest !== null) staleAge = formatAgeText(Math.max(0, opts.nowMs - newest), opts.nowMs, newest);
  }
  const fallbackWindow =
    worst.window || (hasConstraintKind(worst.constraints, 'shared_pool_guardrail') ? '5m' : null);
  return makePillState({
    health,
    severity,
    tone: severity === 'danger' || severity === 'warn' ? severity : 'neutral',
    marker,
    glyph,
    dialSource,
    gaugeFraction: health === 'blocked' ? 1 : null,
    capProximityPct: health === 'blocked' ? 100 : null,
    windowLabel: fallbackWindow,
    governingBucket: worst,
    ...buildQuotaTarget(worst.bucketKey, worst.poolKind, null, fallbackWindow),
    headlineText: health === 'blocked' ? 'Blocked' : MISSING_VALUE,
    subheadlineText:
      health === 'blocked' ? `${worst.displayName} · ${worst.reasonText}`
      : severity === 'stale' ? `Stale · ${worst.displayName} (${staleAge})`
      : severity === 'ok' ? 'No usage reported'
      : `${worst.displayName} · ${worst.reasonText}`,
    ariaLabel:
      severity === 'stale' ? `Quota: stale, ${worst.displayName} (${staleAge})`
      : severity === 'ok' ? `Quota: no usage reported (${formatNumber(eligible.length)} active ${eligible.length === 1 ? 'pool' : 'pools'})`
      : `Quota: ${word}, ${worst.displayName} — ${worst.reasonText}`,
    tooltip:
      health === 'blocked' ? `Quota · blocked (${worst.displayName}: ${worst.reasonText})`
      : severity === 'stale' ? `Quota · ${MISSING_VALUE} (stale · ${worst.displayName}: ${staleAge})`
      : severity === 'ok' ? `Quota · ${MISSING_VALUE} (no usage reported)`
      : `Quota · ${MISSING_VALUE} (${word} · ${worst.displayName}: ${worst.reasonText})`,
    worstBucket: worst,
    popoverBuckets: (atRisk.length > 0 ? atRisk : sortedEligible.length > 0 ? sortedEligible : staleSlots).slice(0, 5),
    hasStale,
    eligibleCount: eligible.length,
    totalBuckets,
  });
}

function buildKpiSummary(buckets: readonly ProjectedBucket[]): QuotaKpiSummary {
  const total = buckets.length;
  let blockedCount = 0;
  let lowCount = 0;
  let lowest: ProjectedBucket | null = null;
  let peak5mBucket: ProjectedBucket | null = null;
  let stale5mCount = 0;
  let tracked429Pools = 0;
  let verified429Sum = 0;
  let verified429MaxPct: number | null = null;
  let capacity429Pools = 0;
  let freshPools = 0;
  let stalePools = 0;
  let oldestAgeMs: number | null = null;
  let newestAgeMs: number | null = null;
  let unmeteredCount = 0;
  let resetPassedCount = 0;

  for (const b of buckets) {
    if (b.health === 'blocked') blockedCount++;
    else if (b.health === 'exhausted' || b.health === 'danger' || b.health === 'warn') lowCount++;
    if (b.isUnmetered) unmeteredCount++;
    if (b.windowExpired) resetPassedCount++;

    if (b.remainingPct !== null && !b.windowExpired && !b.isUnmetered) {
      if (lowest === null || b.remainingPct < (lowest.remainingPct ?? 101)) lowest = b;
    }
    if (!b.isUnmetered && b.maxMetric5m !== null && b.maxUsage5mPct !== null) {
      if (peak5mBucket === null || isBetterMetric5m(b.maxMetric5m, peak5mBucket.maxMetric5m)) {
        peak5mBucket = b;
      }
    } else if (b.hasStale5m) {
      stale5mCount++;
    }
    if (b.errors429Tracked && b.userQuota429Count1h !== null) {
      tracked429Pools++;
      verified429Sum += b.userQuota429Count1h;
      if (b.userQuota429Pct1h !== null) {
        verified429MaxPct = verified429MaxPct === null ? b.userQuota429Pct1h : Math.max(verified429MaxPct, b.userQuota429Pct1h);
      }
    }
    if (b.capacity429Pct1h !== null && b.capacity429Pct1h > 0) capacity429Pools++;

    if (b.isStale || b.windowExpired) {
      stalePools++;
      if (b.ageMs !== null) oldestAgeMs = oldestAgeMs === null ? b.ageMs : Math.max(oldestAgeMs, b.ageMs);
    } else {
      freshPools++;
      if (b.ageMs !== null) newestAgeMs = newestAgeMs === null ? b.ageMs : Math.min(newestAgeMs, b.ageMs);
    }
  }

  const constrainedCount = blockedCount + lowCount;
  const parts: string[] = [];
  if (blockedCount > 0) parts.push(`${formatNumber(blockedCount)} blocked`);
  if (lowCount > 0) parts.push(`${formatNumber(lowCount)} low`);
  const constrainedDetail =
    total === 0 ? 'No pools loaded'
    : parts.length > 0 ? parts.join(' · ')
    : 'All visible pools clear';

  let maxUsage5mPct: number | null = null;
  let maxUsage5mText: string = MISSING_VALUE;
  let maxUsage5mDetail = 'No 5m usage reported';
  let maxUsage5mBucketKey: string | null = null;
  let maxUsage5mMetricId: string | null = null;
  let maxUsage5mTone: QuotaTone = 'neutral';
  if (peak5mBucket && peak5mBucket.maxMetric5m && peak5mBucket.maxUsage5mPct !== null) {
    const pm = peak5mBucket.maxMetric5m;
    maxUsage5mPct = peak5mBucket.maxUsage5mPct;
    maxUsage5mText = pm.pctText;
    maxUsage5mBucketKey = peak5mBucket.bucketKey;
    maxUsage5mMetricId = pm.id;
    maxUsage5mTone = pm.tone;
    const rawSuffix = pm.rawPairText ? ` (${pm.rawPairText})` : pm.levelText !== MISSING_VALUE ? ` of ${pm.levelText}` : '';
    maxUsage5mDetail = `${peak5mBucket.displayName} · ${pm.label}${rawSuffix}`;
  } else if (total > 0 && unmeteredCount === total) {
    maxUsage5mText = 'Unmetered';
    maxUsage5mDetail = `${formatNumber(unmeteredCount)} unthrottled ${unmeteredCount === 1 ? 'pool' : 'pools'}`;
  } else if (stale5mCount > 0) {
    maxUsage5mText = MISSING_VALUE;
    maxUsage5mDetail = `Stale · no sample in last 5m (${formatNumber(stale5mCount)} ${stale5mCount === 1 ? 'pool' : 'pools'})`;
  } else if (resetPassedCount > 0 && lowest === null) {
    maxUsage5mText = MISSING_VALUE;
    maxUsage5mDetail = RESET_PASSED_LABEL;
  } else if (lowest && lowest.remainingPct !== null) {
    maxUsage5mText = MISSING_VALUE;
    maxUsage5mDetail = `No 5m metrics · lowest ${formatPct1(lowest.remainingPct)} left (${lowest.displayName})`;
  }

  let lowestDisplayText: string = MISSING_VALUE;
  let lowestDetail = 'No metered limits reported';
  if (lowest && lowest.remainingPct !== null) {
    lowestDisplayText = formatPct1(lowest.remainingPct);
    lowestDetail = lowest.resetInMs !== null
      ? `${lowest.displayName} · resets ${formatShortDuration(lowest.resetInMs)}`
      : lowest.displayName;
  } else if (total > 0 && unmeteredCount === total) {
    lowestDisplayText = 'Unmetered';
    lowestDetail = `${formatNumber(unmeteredCount)} unthrottled ${unmeteredCount === 1 ? 'pool' : 'pools'}`;
  } else if (resetPassedCount > 0) {
    lowestDisplayText = MISSING_VALUE;
    lowestDetail = RESET_PASSED_LABEL;
  }

  const verified429Count1h = tracked429Pools > 0 ? verified429Sum : null;
  const errors429Completeness: 'exact' | 'partial' | 'unknown' =
    tracked429Pools === 0 ? 'unknown' : tracked429Pools < total ? 'partial' : 'exact';
  const rateSuffix =
    verified429MaxPct !== null && tracked429Pools > 0
      ? verified429Sum === 0 ? '0.0% · ' : `peak ${formatPct1(verified429MaxPct)} · `
      : '';
  const capSuffix = capacity429Pools > 0 ? ` · ${formatNumber(capacity429Pools)} w/ capacity 429` : '';
  const errors429Detail =
    tracked429Pools === 0
      ? 'Not tracked by current sources'
      : `${rateSuffix}${formatNumber(tracked429Pools)}/${formatNumber(total)} verified${capSuffix}`;

  const freshnessValue = total === 0 ? MISSING_VALUE : `${formatNumber(freshPools)} / ${formatNumber(total)}`;
  const freshnessCompleteness: 'exact' | 'stale' | 'unknown' =
    total === 0 ? 'unknown' : stalePools > 0 ? 'stale' : 'exact';
  const freshnessDetail =
    total === 0
      ? 'Awaiting first sample'
      : stalePools > 0
        ? oldestAgeMs !== null
          ? `${formatNumber(stalePools)} stale · oldest ${formatShortDuration(oldestAgeMs)} ago`
          : `${formatNumber(stalePools)} stale · awaiting sample`
        : newestAgeMs !== null
          ? `Fresh · updated ${newestAgeMs < 45_000 ? 'just now' : `${formatShortDuration(newestAgeMs)} ago`}`
          : 'All pools within freshness SLA';

  return {
    constrainedCount,
    blockedCount,
    lowCount,
    constrainedDetail,
    maxUsage5mPct,
    maxUsage5mText,
    maxUsage5mDetail,
    maxUsage5mBucketKey,
    maxUsage5mMetricId,
    maxUsage5mTone,
    lowestRemainingPct: lowest?.remainingPct ?? null,
    lowestDisplayText,
    lowestDetail,
    lowestBucketKey: lowest?.bucketKey ?? null,
    tracked429Pools,
    totalVisiblePools: total,
    verified429Count1h,
    verified429MaxPct1h: verified429MaxPct,
    capacity429Pools,
    errors429Detail,
    errors429Completeness,
    freshPools,
    stalePools,
    oldestAgeMs,
    freshnessValue,
    freshnessDetail,
    freshnessCompleteness,
  };
}

/** Projects normalized Store `quota_profiles`, `models`, `quota_snapshots`, `usage_events`, and `agents` rows into a deterministic `QuotaSnapshot`. */
export function evaluateQuotaRisk(
  input: QuotaDataInput,
  opts?: {
    readonly nowMs?: number;
    readonly window?: QuotaWindowId | string;
    readonly previous?: QuotaHysteresisMap;
  },
): QuotaSnapshot {
  const rawNow = opts?.nowMs;
  const nowMs = typeof rawNow === 'number' && Number.isFinite(rawNow) && rawNow > 0 ? Math.trunc(rawNow) : Date.now();
  const windowId = normalizeWindowId(opts?.window);
  const winMs = WINDOW_MS[windowId];
  const routing = input.routing;
  const defaultModel = strOf(routing?.defaultModel) || null;
  const fallbackSet = new Set((routing?.fallbacks ?? []).map((s) => strOf(s)).filter(Boolean));
  const virtualSet = new Set((routing?.virtualTargets ?? []).map((s) => strOf(s)).filter(Boolean));
  const disabledProviders = new Set((routing?.disabledProviders ?? []).map((s) => strOf(s).toLowerCase()).filter(Boolean));
  const covers1h = routing?.covers1hUsage === true;

  // Normalize usage rows and index by bucket_key and model.
  const usageRows: UsageRowInput[] = [];
  const usageByBucket = new Map<string, UsageBucketStats>();
  const usageByModel = new Map<string, UsageBucketStats>();
  for (const raw of input.usage ?? []) {
    const r = unwrapRow(raw);
    const ts = posTimestamp(r['ts_ms']);
    if (ts === null) continue;
    const httpStatus = nonNegNum(r['http_status']);
    const is429Event = httpStatus === 429 || strOf(r['error_kind']) === 'rate_limit';
    const item: UsageRowInput = {
      ts_ms: ts,
      agent_id: strOf(r['agent_id']) || null,
      provider: strOf(r['provider_id']) || strOf(r['provider']) || null,
      bucket_key: strOf(r['quota_bucket']) || strOf(r['bucket_key']) || null,
      model: strOf(r['model_id']) || strOf(r['model']) || null,
      requests: nonNegNum(r['requests']) ?? (r['model_id'] !== undefined ? 1 : null),
      tokens_in: nonNegNum(r['input_tokens']) ?? nonNegNum(r['tokens_in']),
      tokens_cached: nonNegNum(r['cached_tokens']) ?? nonNegNum(r['tokens_cached']),
      tokens_out: nonNegNum(r['output_tokens']) ?? nonNegNum(r['tokens_out']),
      tokens_thought: nonNegNum(r['thinking_tokens']) ?? nonNegNum(r['tokens_thought']),
      errors_429: nonNegNum(r['errors_429']) ?? (r['model_id'] !== undefined ? (is429Event ? 1 : 0) : null),
      latency_ms: nonNegNum(r['latency_ms']),
    };
    usageRows.push(item);
    if (item.bucket_key) {
      let s = usageByBucket.get(item.bucket_key);
      if (!s) usageByBucket.set(item.bucket_key, (s = emptyUsageStats()));
      addUsage(s, item, nowMs, winMs);
    }
    if (item.model) {
      let s = usageByModel.get(item.model);
      if (!s) usageByModel.set(item.model, (s = emptyUsageStats()));
      addUsage(s, item, nowMs, winMs);
    }
  }

  // Index active and assigned agent counts by canonical model ID.
  const { active: activeAgentsByModel, assigned: assignedAgentsByModel } = indexAgentModelCounts(
    input.agents,
    input.models,
    nowMs,
  );

  // Normalize quota_snapshots and index by bucket_key.
  const snapshotRows: QuotaSnapshotInput[] = [];
  const snapshotsByBucket = new Map<string, QuotaSnapshotInput[]>();
  for (const raw of input.snapshots ?? []) {
    const snap = parseQuotaSnapshotRow(raw);
    if (snap === null) continue;
    snapshotRows.push(snap);
    let arr = snapshotsByBucket.get(snap.bucket_key);
    if (!arr) snapshotsByBucket.set(snap.bucket_key, (arr = []));
    arr.push(snap);
  }

  // Project models catalog rows.
  const models: ProjectedModel[] = [];
  const modelsByBucket = new Map<string, ProjectedModel[]>();
  const modelsByBucketId = new Map<string, ProjectedModel[]>();
  const modelsBySlot = new Map<string, ProjectedModel[]>();
  for (const raw of input.models ?? []) {
    const r = unwrapRow(raw);
    const id = strOf(r['id']).replace(/^model:/, '');
    if (!id) continue;
    const meta = parseJsonRecord(r['meta']);
    const provider =
      strOf(r['provider']) ||
      (id.includes(':') ? id.slice(0, id.indexOf(':')) : id.includes('/') ? id.slice(0, id.indexOf('/')) : 'default');
    const rawStatus = strOf(r['status']) || 'live';
    const rawAvail = boolOf(r['available']) ?? !UNAVAILABLE_STATUSES.has(rawStatus.toLowerCase());
    const cooldownUntilMs = posTimestamp(r['cooldown_until']);
    const inCooldown = cooldownUntilMs !== null && cooldownUntilMs > nowMs;
    const cooldownExpired = rawStatus.toLowerCase() === '429_exhausted' && cooldownUntilMs !== null && cooldownUntilMs <= nowMs;
    const status = cooldownExpired ? 'live' : rawStatus;
    const available = (rawAvail || cooldownExpired) && !disabledProviders.has(provider.toLowerCase());
    const healthy = available && !inCooldown && !UNAVAILABLE_STATUSES.has(status.toLowerCase());
    const bucketId = strOf(r['bucket_id']) || null;
    const rawEffKeys = Array.isArray(r['effective_bucket_keys'])
      ? r['effective_bucket_keys']
      : Array.isArray(meta['effective_bucket_keys'])
        ? meta['effective_bucket_keys']
        : [];
    const multiBucketKeys = extractModelBucketKeys(r, meta);
    const effectiveBucketKeys = [
      ...new Set([
        ...multiBucketKeys,
        ...rawEffKeys.map((k) => strOf(k)).filter(Boolean),
      ]),
    ];
    const effSlotKey = effectiveBucketKeys.find((k) => k.startsWith('slot:'));
    const effNonSlotKey = effectiveBucketKeys.find((k) => !k.startsWith('slot:'));
    const explicitBucketKey =
      strOf(meta['bucket_key']) ||
      strOf(r['bucket_key']) ||
      strOf(r['quota_bucket']) ||
      effNonSlotKey ||
      null;
    const bucketKey = explicitBucketKey ?? bucketId;
    const slotId =
      strOf(meta['slot_id']) ||
      strOf(r['slot_id']) ||
      strOf(meta['slot_family']) ||
      strOf(r['slot_family']) ||
      strOf(meta['slotFamily']) ||
      (effSlotKey ? effSlotKey.slice(5) : '') ||
      null;
    const noLimit = boolOf(r['no_limit']) === true || strOf(r['metering']).toUpperCase() === 'NO_LIMIT';
    const quotaPct = noLimit ? null : cleanPercent(r['quota_pct']);
    const rawAliases = Array.isArray(r['aliases']) ? r['aliases'] : meta['aliases'];
    const aliases = Array.isArray(rawAliases)
      ? rawAliases.map((a) => strOf(a)).filter(Boolean)
      : [];
    const endpointLinks: QuotaSourceLink[] = [];
    const seenEndpointUrls = new Set<string>();
    if (Array.isArray(meta['endpoints'])) {
      for (const ep of meta['endpoints']) {
        if (!isRecord(ep)) continue;
        const cfgUrl = sanitizeHttpUrl(ep['config_url']);
        if (cfgUrl && !seenEndpointUrls.has(cfgUrl)) {
          seenEndpointUrls.add(cfgUrl);
          endpointLinks.push({ label: strOf(ep['surface']) || 'Endpoint config', url: cfgUrl });
        }
      }
    }
    if (Array.isArray(r['source_links'])) {
      for (const sl of r['source_links']) {
        if (!isRecord(sl)) continue;
        const slUrl = sanitizeHttpUrl(sl['url']);
        if (slUrl && !seenEndpointUrls.has(slUrl)) {
          seenEndpointUrls.add(slUrl);
          endpointLinks.push({ label: strOf(sl['label']) || 'Source', url: slUrl });
        }
      }
    }
    let tierMaxTokens: number | null = null;
    if (Array.isArray(r['context_tiers'])) {
      for (const t of r['context_tiers']) {
        if (!isRecord(t)) continue;
        const n = cleanNonNegCount(t['max_input_tokens']);
        if (n !== null && (tierMaxTokens === null || n > tierMaxTokens)) tierMaxTokens = n;
      }
    }
    const mu = usageByModel.get(id);
    const colonId = provider ? `${provider}:${id}` : id;
    const slashId = provider ? `${provider}/${id}` : id;
    const isDefault =
      defaultModel === id || defaultModel === colonId || defaultModel === slashId || boolOf(r['is_default']) === true;
    const isFallback = fallbackSet.has(id) || fallbackSet.has(colonId) || fallbackSet.has(slashId);
    const isVirtualTarget = virtualSet.has(id) || virtualSet.has(colonId) || virtualSet.has(slashId);
    const projected: ProjectedModel = {
      id,
      provider,
      displayName: strOf(r['display_name']) || strOf(r['label']) || id,
      tier: strOf(r['tier']) || (noLimit ? 'unlimited' : 'standard'),
      surface: strOf(r['surface']) || strOf(meta['surface']),
      status,
      available,
      healthy,
      inCooldown,
      cooldownUntilMs,
      cooldownRemainingMs: inCooldown && cooldownUntilMs !== null ? Math.max(0, cooldownUntilMs - nowMs) : null,
      lastError: strOf(r['last_error']) || null,
      bucketId,
      explicitBucketKey,
      bucketKey,
      bucketKeys: effectiveBucketKeys,
      slotId,
      inConfig: boolOf(r['in_config']) === true || boolOf(meta['in_config']) === true || isDefault || isFallback || isVirtualTarget,
      isDefault,
      isFallback,
      isVirtualTarget,
      noLimit,
      quotaPct,
      maxTokens: cleanNonNegCount(r['max_tokens']) ?? tierMaxTokens,
      maxOutputTokens: cleanNonNegCount(r['max_output_tokens']),
      costShorthand: strOf(r['cost_shorthand']) || strOf(meta['cost_shorthand']) || strOf(meta['cost_summary']) || null,
      aliases,
      sourceLinks: endpointLinks,
      activeAgents: activeAgentsByModel.get(id) ?? cleanNonNegCount(r['active_agents_count'] ?? r['active_agents']) ?? 0,
      assignedAgents: assignedAgentsByModel.get(id) ?? cleanNonNegCount(r['assigned_agents_count'] ?? r['assigned_agents']) ?? 0,
      requestsWindow: mu?.reqWin ?? 0,
      tokensWindow: mu?.tokWin ?? 0,
      cacheHitPct: mu && mu.inWin > 0 ? round2((mu.cachedWin / mu.inWin) * 100) : null,
      endpoint: parseModelEndpointMeta(r, meta),
    };
    models.push(projected);
    const linkedBucketKeys = new Set<string>();
    if (explicitBucketKey) linkedBucketKeys.add(explicitBucketKey);
    for (const ek of effectiveBucketKeys) {
      if (ek.startsWith('slot:')) {
        const sid = ek.slice(5);
        if (sid) {
          let sarr = modelsBySlot.get(sid);
          if (!sarr) modelsBySlot.set(sid, (sarr = []));
          if (!sarr.includes(projected)) sarr.push(projected);
        }
      } else {
        linkedBucketKeys.add(ek);
      }
    }
    for (const bkey of linkedBucketKeys) {
      let arr = modelsByBucket.get(bkey);
      if (!arr) modelsByBucket.set(bkey, (arr = []));
      if (!arr.includes(projected)) arr.push(projected);
    }
    if (linkedBucketKeys.size === 0 && bucketId) {
      const scopedKey = providerBucketIdKey(provider, bucketId);
      let arr = modelsByBucketId.get(scopedKey);
      if (!arr) modelsByBucketId.set(scopedKey, (arr = []));
      arr.push(projected);
    }
    if (slotId) {
      let arr = modelsBySlot.get(slotId);
      if (!arr) modelsBySlot.set(slotId, (arr = []));
      if (!arr.includes(projected)) arr.push(projected);
    }
  }

  // Project quota_profiles rows (compositional constraints + CapabilityValue provenance).
  const rawBuckets: ProjectedBucket[] = [];
  const disabledBucketKeys = new Set<string>();
  const usage5mErrByBucket = new Map<string, { readonly req: number; readonly err: number }>();
  const nextHysteresis = Object.create(null) as Record<string, PriorBucketState>;
  const hasModelsCatalog = models.length > 0;

  const { buckets: effectiveInputBuckets, detailBySlot } = collectModelSlotsAndSynthesizeBuckets(
    input.profiles ?? [],
    input.models ?? [],
    nowMs,
  );

  for (const raw of effectiveInputBuckets) {
    const profile = parseQuotaProfileRow(raw, DEFAULT_QUOTA_STALE_AFTER_MS);
    if (profile === null) continue;
    const r = unwrapPayloadRecord(raw);
    const bucketKey = profile.bucketKey;
    const metaRaw = profile.meta;
    const constraints = profile.constraints;
    const guardrailConstraint = findSharedGuardrailConstraint(constraints);
    const metaGuardrail = parseGuardrail(metaRaw['guardrail'] ?? r['guardrail']);
    const guardrail = mergeGuardrailFromConstraint(
      guardrailConstraint,
      metaGuardrail,
      profile.updatedMs,
      metaRaw,
      bucketKey,
    );
    const slotLookupId =
      metaGuardrail?.slotId ||
      (bucketKey.startsWith('slot:') ? bucketKey.slice(5) : '') ||
      guardrailConstraint?.poolId ||
      '';
    const slotDetail = resolveBucketSlotDetail(
      metaRaw,
      guardrail,
      slotLookupId ? detailBySlot.get(slotLookupId) : undefined,
    );
    const poolKind = resolvePoolKind(
      bucketKey,
      metaRaw,
      guardrail !== null,
      r['pool_kind'] ?? r['poolKind'],
    );
    const isUnmetered = isUnmeteredOnlyProfile(constraints);
    const hasGuardrail = guardrailConstraint !== null || guardrail !== null;
    const earlyMetrics5m = parseMetrics5m(metaRaw['metrics5m'] ?? metaRaw['metrics_5m'] ?? r['metrics_5m']);
    const hasMeteredConstraint =
      constraints.some((c) => c.kind !== 'unmetered') ||
      hasGuardrail ||
      earlyMetrics5m.length > 0 ||
      isRecord(metaRaw['dial'] ?? r['dial']);
    const noLimit = isUnmetered;
    const provider = profile.provider || 'default';
    const explicitEnabled =
      boolOf(r['provider_enabled']) ??
      boolOf(r['providerEnabled']) ??
      boolOf(metaRaw['provider_enabled']);
    const providerEnabled = explicitEnabled !== false && !disabledProviders.has(provider.toLowerCase());
    const hidden = (boolOf(metaRaw['hidden']) ?? boolOf(r['hidden'])) === true;
    const sharingScope = resolveSharingScope(profile.sharingScope, poolKind);
    const scopeCategory: 'per-user' | 'shared-slot' =
      poolKind === 'slot' || hasGuardrail || slotDetail !== null
        ? 'shared-slot'
        : 'per-user';
    const bucketId = profile.bucketId;
    const displayName = profile.displayName;

    const staleAfterMs = profile.staleAfterMs;
    const updatedMs = profile.updatedMs;
    const ageMs = updatedMs > 0 ? Math.max(0, nowMs - updatedMs) : null;
    const isStale =
      noLimit && updatedMs <= 0 ? false : updatedMs <= 0 || (ageMs !== null && ageMs > staleAfterMs);

    const bucketSnapshots = snapshotsByBucket.get(bucketKey) ?? [];
    const constraintRows = projectProfileConstraints(constraints, bucketSnapshots, nowMs, isStale);
    const bindingConstraint = selectBindingConstraint(constraintRows);
    const primaryBudget = selectPrimaryBudgetRow(constraintRows);

    const capacity = noLimit ? null : (primaryBudget?.limitUnits ?? null);
    const capacityUnit =
      primaryBudget && primaryBudget.unit !== 'fraction' ? primaryBudget.unit : '';
    const window =
      primaryBudget?.windowLabel ||
      bindingConstraint?.windowLabel ||
      '';

    const resetTimeMs =
      noLimit
        ? null
        : (primaryBudget?.resetAtMs ?? bindingConstraint?.resetAtMs ?? null);
    const budgetRows = constraintRows.filter(
      (cr) => cr.kind === 'rolling_budget' || cr.kind === 'credit_balance',
    );
    const windowExpired =
      budgetRows.length > 0 &&
      budgetRows.every((cr) => cr.windowExpired) &&
      (resetTimeMs === null || updatedMs <= resetTimeMs);
    const resetInMs = resetTimeMs !== null && resetTimeMs > nowMs ? resetTimeMs - nowMs : null;

    const rawUnits =
      noLimit || windowExpired ? null : (primaryBudget?.remainingUnits ?? null);
    const explicitUsed =
      noLimit || windowExpired || primaryBudget?.constraint.kind !== 'rolling_budget'
        ? null
        : capValue(primaryBudget.constraint.used);
    const rawRem =
      noLimit
        ? null
        : primaryBudget?.constraint.kind === 'rolling_budget'
          ? (capValue(primaryBudget.constraint.remainingFraction) ?? primaryBudget.remainingFraction)
          : (primaryBudget?.remainingFraction ?? null);
    const remainingFraction = windowExpired ? null : (primaryBudget?.remainingFraction ?? null);
    const remainingPct = windowExpired ? null : (primaryBudget?.remainingPct ?? null);
    const remainingUnitsEst =
      rawUnits !== null
        ? Math.round(rawUnits)
        : capacity !== null && remainingFraction !== null
          ? Math.round(capacity * remainingFraction)
          : null;

    const burnPctPerHr =
      noLimit || windowExpired ? null : (primaryBudget?.burnPctPerHr ?? null);
    const etaHrs =
      noLimit || windowExpired ? null : (primaryBudget?.etaHrs ?? null);
    const resetHrs = resetInMs !== null ? resetInMs / 3_600_000 : null;
    const projectedAtResetPct =
      noLimit || windowExpired ? null : (primaryBudget?.projectedAtResetPct ?? null);

    const circuitOpenUntilMs =
      profile.circuitOpenUntilMs ??
      posTimestamp(metaRaw['circuitOpenUntilMs'] ?? metaRaw['circuit_open_until_ms']);
    const circuitActive = circuitOpenUntilMs !== null && circuitOpenUntilMs > nowMs;
    const circuitRemainingMs =
      circuitActive && circuitOpenUntilMs !== null ? circuitOpenUntilMs - nowMs : null;

    let rateRpm: number | null = null;
    let rateTpm: number | null = null;
    let rateQps: number | null = null;
    for (const c of constraints) {
      if (c.kind !== 'rate_limit') continue;
      for (const ax of c.axes) {
        const lim = capValue(ax.limit);
        if (lim === null) continue;
        if (ax.axis === 'rpm') rateRpm = rateRpm === null ? lim : Math.min(rateRpm, lim);
        else if (ax.axis === 'tpm' || ax.axis === 'itpm') {
          rateTpm = rateTpm === null ? lim : Math.min(rateTpm, lim);
        } else if (ax.axis === 'qps') {
          rateQps = rateQps === null ? lim : Math.min(rateQps, lim);
        }
      }
    }
    const rpmLimit = rateRpm ?? nonNegNum(metaRaw['rpmLimit'] ?? metaRaw['rpm_limit']);
    const tpmLimit = rateTpm ?? nonNegNum(metaRaw['tpmLimit'] ?? metaRaw['tpm_limit']);
    const utilizationPct15m = cleanPercent(
      metaRaw['utilizationPct15m'] ?? metaRaw['utilization_pct_15m'],
    );
    const hs = profile.healthSignals;
    const capacity429Pct1h =
      cleanPercent(hs?.capacity429Pct1h) ??
      cleanPercent(metaRaw['capacity429Pct1h'] ?? metaRaw['capacity_429_pct_1h'] ?? r['capacity429Pct1h']);

    // Link member models by exact meta.bucket_key, provider-scoped bucket_id (only when meta.bucket_key
    // is unset so multi-env/multi-provider buckets sharing a short bucket_id never cross-contaminate),
    // or guardrail slotId (deduplicated).
    const memberSet = new Map<string, ProjectedModel>();
    for (const m of modelsByBucket.get(bucketKey) ?? []) memberSet.set(m.id, m);
    for (const m of modelsByBucketId.get(providerBucketIdKey(provider, bucketId)) ?? []) memberSet.set(m.id, m);
    if (bucketKey !== bucketId) {
      for (const m of modelsByBucketId.get(providerBucketIdKey(provider, bucketKey)) ?? []) memberSet.set(m.id, m);
    }
    if (slotLookupId) {
      for (const m of modelsBySlot.get(slotLookupId) ?? []) memberSet.set(m.id, m);
    }
    const memberModels = [...memberSet.values()];

    // Combine usage rows tied to bucket_key + unbucketed usage rows tied to member model IDs.
    const uStats = emptyUsageStats();
    const bu = usageByBucket.get(bucketKey);
    if (bu) Object.assign(uStats, bu);
    for (const row of usageRows) {
      if (!row.bucket_key && row.model && memberSet.has(row.model)) addUsage(uStats, row, nowMs, winMs);
    }

    // Verified 1h user-quota 429s: strictly when errors429Tracked === true (never fabricate 0 from false/omitted).
    const trackedFlag =
      profile.errors429Tracked ||
      boolOf(metaRaw['errors429Tracked'] ?? metaRaw['errors_429_tracked']) === true;
    const errors429Tracked = trackedFlag;
    let userQuota429Count1h: number | null = null;
    let userQuota429Pct1h: number | null = null;
    if (errors429Tracked) {
      const hsErr = hs ? cleanNonNegCount(capValue(hs.errors429)) : null;
      const explicitCnt =
        cleanNonNegCount(hs?.userQuota429Count1h) ??
        hsErr ??
        cleanNonNegCount(
          metaRaw['userQuota429Count1h'] ?? metaRaw['user_quota_429_count_1h'] ?? r['userQuota429Count1h'],
        );
      const explicitPct =
        cleanPercent(hs?.userQuota429Pct1h) ??
        cleanPercent(
          metaRaw['userQuota429Pct1h'] ?? metaRaw['user_quota_429_pct_1h'] ?? r['userQuota429Pct1h'],
        );
      const hasUsage1h = uStats.has1h || (covers1h && uStats.req24h > 0);
      userQuota429Count1h = explicitCnt ?? (hasUsage1h ? Math.trunc(uStats.err1h) : null);
      if (explicitPct !== null) {
        userQuota429Pct1h = round2(explicitPct);
      } else if (explicitCnt === 0) {
        userQuota429Pct1h = 0;
      } else if (explicitCnt === null && hasUsage1h) {
        const denom = Math.max(uStats.req1h, uStats.err1h);
        userQuota429Pct1h = denom > 0 ? round2(Math.min(100, (uStats.err1h / denom) * 100)) : 0;
      }
    }

    // Trailing-5-minute per-metric usage vs effective allowed level (capability-driven).
    // When a shared slot's user telemetry source is explicitly unavailable/errored, sanitize to
    // `usage: null` so `projectBucketMetrics5m` reports `unknown` (`—`) and never fabricates `0%`.
    const slotUserKnown = isSlotUserTelemetryKnown(slotDetail);
    const parsedMetrics5m = parseMetrics5m(metaRaw['metrics5m'] ?? r['metrics5m']);
    const rawMetrics5m = slotUserKnown
      ? parsedMetrics5m
      : parsedMetrics5m.length > 0
        ? parsedMetrics5m.map((m) => ({ ...m, usage: null, shareUsage: null }))
        : guardrail
          ? DIM_KEYS.map((dk) => ({
              id: dk,
              label: DIM_LABELS[dk],
              usage: null,
              level: null,
              unit: dk === 'qps' ? 'req/s' : 'tok/s',
              shareLimit: guardrail.dims[dk].shareFraction,
              shareUsage: null,
              pool: null,
              minFloor: guardrail.dims[dk].minFloor > 0 ? guardrail.dims[dk].minFloor : null,
              tsMs: guardrail.sampleTsMs ?? (updatedMs > 0 ? updatedMs : null),
            }))
          : [];
    const metrics5m = projectBucketMetrics5m({
      constraints,
      isUnmetered,
      window,
      capacity,
      capacityUnit,
      rawRem,
      remainingUnitsEst,
      windowExpired,
      updatedMs,
      staleAfterMs,
      rpmLimit,
      tpmLimit,
      qpsLimit: rateQps,
      guardrail: slotUserKnown ? guardrail : null,
      rawMetrics5m,
      bucketSnapshots,
      primaryConstraintId: primaryBudget?.id ?? null,
      uStats,
      nowMs,
    });
    let maxMetric5m: ProjectedMetric5m | null = null;
    for (const pm of metrics5m) {
      if (isBetterMetric5m(pm, maxMetric5m)) maxMetric5m = pm;
    }
    const maxUsage5mPct = maxMetric5m?.pctOfLevel ?? null;
    const maxUsage5mFraction = maxMetric5m?.clampedFraction ?? null;
    const hasStale5m = metrics5m.some((m) => m.state === 'stale');
    const hasStale5mOnly = maxMetric5m === null && metrics5m.length > 0 && metrics5m.every((m) => m.state === 'stale');
    if (uStats.has5m && uStats.err5m > 0) {
      usage5mErrByBucket.set(bucketKey, { req: uStats.req5m, err: uStats.err5m });
    }

    // Guardrail proximity & floor status (suppressed when all 5m user metrics are unknown/unavailable).
    const hasUnknown5mOnly =
      metrics5m.length > 0 && metrics5m.every((m) => m.state === 'unknown' && m.usage === null);
    let maxProximity: number | null = null;
    let dominantDim: GuardrailDimKey | null = null;
    let floorProtected = metrics5m.some((m) => m.isFresh5m && m.floorProtected && (m.usage ?? 0) > 0);
    let hasGuardrailMine = metrics5m.some((m) => m.isFresh5m && ((m.usage ?? 0) > 0 || (m.shareUsage ?? 0) > 0));
    if (guardrail && slotUserKnown && !hasUnknown5mOnly) {
      for (const dk of DIM_KEYS) {
        const d = guardrail.dims[dk];
        if (d.mine > 0) hasGuardrailMine = true;
        if (d.minFloor > 0 && d.minFloor >= d.shareFraction * d.pool && d.mine > 0) floorProtected = true;
        if (maxProximity === null || d.proximity > maxProximity) {
          maxProximity = d.proximity;
          dominantDim = dk;
        }
      }
    }
    if (maxProximity === null && hasGuardrail && maxUsage5mPct !== null) {
      maxProximity = round4(maxUsage5mPct / 100);
    }

    const slotW1h = guardrail?.windows?.w1h;
    const slotW24h = guardrail?.windows?.w24h;
    const mineRequests15m =
      cleanNonNegCount(r['mine_requests_15m']) ??
      (uStats.req15m > 0 ? uStats.req15m : hasGuardrailMine ? 1 : 0);
    const mineRequests1h =
      cleanNonNegCount(r['mine_requests_1h']) ??
      (uStats.req1h > 0 ? uStats.req1h : slotW1h ? Math.trunc(slotW1h.mineRequests) : 0);
    const mineRequests24h =
      cleanNonNegCount(r['mine_requests_24h']) ??
      (uStats.req24h > 0 ? uStats.req24h : slotW24h ? Math.trunc(slotW24h.mineRequests) : mineRequests1h);
    const user429Count15m = cleanNonNegCount(r['user_429_count_15m']) ?? Math.trunc(uStats.err15m);
    const userThrottlePct15m =
      cleanPercent(r['user_throttle_pct_15m']) ??
      (uStats.req15m > 0 ? round2(Math.min(100, (uStats.err15m / uStats.req15m) * 100)) : 0);

    const localActive = memberModels.reduce((acc, m) => acc + m.activeAgents, 0);
    const localAssigned = memberModels.reduce((acc, m) => acc + m.assignedAgents, 0);
    const backendActive = cleanNonNegCount(r['active_agents_count'] ?? r['active_agents']);
    const backendAssigned = cleanNonNegCount(r['assigned_agents_count'] ?? r['assigned_agents']);
    const backendWorking = cleanNonNegCount(r['working_agents']);
    const activeAgentsCount = backendActive !== null ? backendActive : localActive;
    const assignedAgentsCount = backendAssigned !== null ? backendAssigned : localAssigned;
    const workingAgentsCount = backendWorking !== null ? backendWorking : activeAgentsCount;
    const isDefaultOrFallback = memberModels.some((m) => m.isDefault || m.isFallback || m.isVirtualTarget);
    const explicitActive = boolOf(r['active']) ?? boolOf(r['in_config']);
    if (explicitActive === false) disabledBucketKeys.add(bucketKey);
    const hasMemberActivity =
      isDefaultOrFallback ||
      memberModels.some((m) => m.inConfig) ||
      activeAgentsCount > 0 ||
      assignedAgentsCount > 0 ||
      mineRequests24h > 0 ||
      mineRequests15m > 0 ||
      guardrail?.wouldTrigger === true;
    const isIdleSlot =
      guardrail !== null && !hasGuardrailMine && !guardrail.wouldTrigger && mineRequests15m === 0 && mineRequests24h === 0 && activeAgentsCount === 0 && assignedAgentsCount === 0 && !isDefaultOrFallback;
    const isActive =
      explicitActive === true ||
      (explicitActive !== false &&
        (hasMemberActivity || (!hasModelsCatalog && !isIdleSlot)));
    const poolOverloadIdle =
      slotUserKnown &&
      !hasUnknown5mOnly &&
      guardrail?.endpointOverloaded === true &&
      !guardrail.wouldTrigger &&
      mineRequests15m === 0 &&
      !hasGuardrailMine;

    const rawDial = parseQuotaDialSignal(metaRaw['dial']);
    const dial = projectQuotaDialSignal(rawDial, {
      bucketKey,
      poolKind,
      updatedMs,
      staleAfterMs,
      window,
      nowMs,
    });
    const capProj = hasUnknown5mOnly
      ? {
          pct: null,
          fraction: null,
          pairText: null,
          summaryText: null,
          metricLabel: null,
          windowLabel: '5m',
          blocked: false,
        }
      : projectBucketCapProximity({
      constraintRows,
      isUnmetered,
      hasMeteredConstraint,
      isStale,
      windowExpired,
      hasStale5m,
      window,
      capacity,
      capacityUnit,
      remainingFraction,
      rawUnits,
      explicitUsed,
      rpmLimit,
      tpmLimit,
      utilizationPct15m,
      maxMetric5m,
      maxProximity,
      dominantDim,
    });

    const meta: QuotaProfileMeta = {
      poolKind,
      staleAfterMs,
      ...(hidden ? { hidden: true } : {}),
      ...(circuitOpenUntilMs !== null ? { circuitOpenUntilMs } : {}),
      ...(rpmLimit !== null ? { rpmLimit } : {}),
      ...(tpmLimit !== null ? { tpmLimit } : {}),
      ...(utilizationPct15m !== null ? { utilizationPct15m } : {}),
      ...(userQuota429Count1h !== null ? { userQuota429Count1h } : {}),
      ...(userQuota429Pct1h !== null ? { userQuota429Pct1h } : {}),
      ...(capacity429Pct1h !== null ? { capacity429Pct1h } : {}),
      ...(errors429Tracked ? { errors429Tracked: true } : {}),
      ...(guardrail ? { guardrail } : {}),
      ...(rawMetrics5m.length > 0 ? { metrics5m: rawMetrics5m } : {}),
      ...(rawDial ? { dial: rawDial } : {}),
      ...(isRecord(metaRaw['provider_quota']) ? { providerQuota: metaRaw['provider_quota'] } : {}),
    };

    const rawHealth = classifyBucketHealth({
      constraintRows,
      isUnmetered,
      hasMeteredConstraint,
      isStale,
      windowExpired,
      remainingPct,
      resetTimeMs,
      resetHrs,
      burnPctPerHr,
      etaHrs,
      projectedAtResetPct,
      circuitActive,
      user429Count1h: userQuota429Count1h,
      user429Pct1h: userQuota429Pct1h,
      utilizationPct15m,
      guardrail,
      maxMetric5m,
      hasStale5mOnly,
      maxProximity,
      mineRequests15m,
      userThrottlePct15m,
      user429Count15m,
      prior:
        opts?.previous && isSafeRecordKey(bucketKey) && Object.hasOwn(opts.previous, bucketKey)
          ? opts.previous[bucketKey]
          : undefined,
    });
    const health: QuotaHealth = capProj.blocked ? 'blocked' : rawHealth.health;
    const severity: QuotaSeverity = capProj.blocked ? 'danger' : rawHealth.severity;

    if (isSafeRecordKey(bucketKey)) {
      nextHysteresis[bucketKey] = { severity, health, resetTimeMs };
    }

    // Collect deduplicated safe http(s):// sourceLinks from guardrail + bucket meta + member models.
    const linkSeen = new Set<string>();
    const sourceLinks: QuotaSourceLink[] = [];
    for (const src of [
      guardrail?.sourceLinks ?? [],
      sanitizeSourceLinks(metaRaw['sourceLinks']),
      memberModels.flatMap((m) => m.sourceLinks),
    ]) {
      for (const link of src) {
        if (!linkSeen.has(link.url)) {
          linkSeen.add(link.url);
          sourceLinks.push(link);
        }
      }
    }

    // Human-readable, tabular-nums display strings (zero fake 0% or fake 0 429s; explicit UnavailableReason).
    const usage5mText: string =
      isUnmetered ? 'Unmetered'
      : maxMetric5m !== null ? maxMetric5m.pctText
      : MISSING_VALUE;
    const usage5mDetailText: string =
      isUnmetered
        ? (bindingConstraint?.secondaryText ?? 'Unmetered')
        : maxMetric5m !== null
          ? `${maxMetric5m.label} · ${maxMetric5m.summaryText}`
          : hasStale5mOnly
            ? `Stale · no sample in last 5m`
            : windowExpired
              ? RESET_PASSED_LABEL
              : (bindingConstraint?.unavailableText ? `N/A · ${bindingConstraint.unavailableText}` : MISSING_VALUE);

    const hasRate = hasConstraintKind(constraints, 'rate_limit');
    let remainingText: string = MISSING_VALUE;
    if (isUnmetered) {
      remainingText = 'Unmetered';
    } else if (windowExpired) {
      remainingText = RESET_PASSED_LABEL;
    } else if (remainingPct !== null) {
      const unitPart =
        remainingUnitsEst !== null && capacity !== null && capacity > 0
          ? ` (${formatSI(remainingUnitsEst)}/${formatSI(capacity)}${capacityUnit ? ` ${capacityUnit}` : ''})`
          : '';
      remainingText = `${formatPct1(remainingPct)}${unitPart}`;
    } else if (hasGuardrail && maxMetric5m !== null) {
      remainingText = `${maxMetric5m.summaryText} · ${maxMetric5m.label}`;
    } else if (hasGuardrail && hasStale5mOnly) {
      remainingText = MISSING_VALUE;
    } else if (hasRate && maxMetric5m !== null) {
      remainingText = `${maxMetric5m.summaryText}`;
    } else if (hasRate && utilizationPct15m !== null) {
      remainingText = `${formatPct1(Math.max(0, 100 - utilizationPct15m))} headroom`;
    } else if (bindingConstraint !== null) {
      remainingText = bindingConstraint.primaryText;
    }

    const resetText =
      isUnmetered ? MISSING_VALUE
      : windowExpired ? 'Reset passed'
      : resetInMs !== null
        ? burnPctPerHr !== null
          ? `${formatShortDuration(resetInMs)} · -${formatNumber(burnPctPerHr, { maxDecimals: 1 })}%/h`
          : formatShortDuration(resetInMs)
        : MISSING_VALUE;
    const resetExactText =
      resetTimeMs !== null ? `${formatDate(resetTimeMs, { style: 'medium' })} (${formatDate(resetTimeMs, { style: 'iso' })})` : '';

    let guardrailText: string = MISSING_VALUE;
    if (circuitRemainingMs !== null) {
      guardrailText = `Circuit open · ${formatShortDuration(circuitRemainingMs)}`;
    } else if (guardrail?.wouldTrigger) {
      const clamp = guardrail.clampHours != null && guardrail.clampHours > 0 ? ` · ${formatNumber(guardrail.clampHours, { maxDecimals: 1 })}h clamp` : '';
      guardrailText = `Guardrail tripped${clamp}`;
    } else if (bindingConstraint?.retryAfterMs != null && bindingConstraint.retryAfterMs > 0) {
      guardrailText = bindingConstraint.primaryText;
    } else if (maxMetric5m?.state === 'blocked') {
      guardrailText = `${maxMetric5m.summaryText} · ${maxMetric5m.label}`;
    } else if (poolOverloadIdle) {
      guardrailText = 'Pool errors (0% yours)';
    } else if (guardrail?.endpointOverloaded) {
      guardrailText = maxMetric5m
        ? `Pool overloaded · ${maxMetric5m.pctText} ${maxMetric5m.label}`
        : 'Pool overloaded';
    } else if (hasGuardrail && maxMetric5m !== null && maxMetric5m.pctOfLevel !== null) {
      const prefix =
        maxMetric5m.pctOfLevel >= USAGE_5M_DANGER_PCT ? 'Critical'
        : maxMetric5m.pctOfLevel >= USAGE_5M_WARN_PCT ? 'Approaching'
        : 'Normal';
      guardrailText = `${prefix} · ${maxMetric5m.pctText} ${maxMetric5m.label}`;
    } else if (hasGuardrail && hasStale5mOnly) {
      guardrailText = 'Stale · >5m old';
    } else if (rpmLimit !== null || tpmLimit !== null || rateQps !== null) {
      const lims: string[] = [];
      if (rateQps !== null) lims.push(`${formatSI(rateQps)} QPS`);
      if (rpmLimit !== null) lims.push(`${formatSI(rpmLimit)} RPM`);
      if (tpmLimit !== null) lims.push(`${formatSI(tpmLimit)} TPM`);
      guardrailText = lims.join(' · ');
    } else if (constraintRows.length > 1) {
      guardrailText = `${formatNumber(constraintRows.length)} constraints`;
    }

    let errors429Text: string = MISSING_VALUE;
    if (errors429Tracked && userQuota429Count1h !== null) {
      errors429Text =
        userQuota429Pct1h !== null
          ? `${formatNumber(userQuota429Count1h)} (${formatPercent(userQuota429Pct1h / 100, { decimals: 1 })})`
          : formatNumber(userQuota429Count1h);
    }
    const capacity429Text =
      capacity429Pct1h !== null ? `Capacity 429: ${formatPercent(capacity429Pct1h / 100, { decimals: 1 })}` : null;

    const ageLabel = formatAgeText(ageMs, nowMs, updatedMs);
    const freshnessText = isStale ? `Stale · ${ageLabel}` : ageLabel;

    const reasonParts: string[] = [];
    if (circuitRemainingMs !== null) {
      reasonParts.push(`blocked, cooldown ${formatShortDuration(circuitRemainingMs)}`);
    } else if (guardrail?.wouldTrigger) {
      reasonParts.push('guardrail tripped');
    } else if (bindingConstraint?.retryAfterMs != null && bindingConstraint.retryAfterMs > 0) {
      reasonParts.push(bindingConstraint.primaryText.toLowerCase());
    } else if (maxMetric5m?.state === 'blocked') {
      reasonParts.push(`blocked (${maxMetric5m.label} ${maxMetric5m.levelText})`);
    } else if (windowExpired) {
      reasonParts.push(RESET_PASSED_LABEL);
    } else if (remainingPct !== null) {
      reasonParts.push(`${formatPct1(remainingPct)} left`);
      if (etaHrs !== null && etaHrs < 12 && burnPctPerHr !== null) {
        reasonParts.push(`~${formatShortDuration(etaHrs * 3_600_000)} at ${formatNumber(burnPctPerHr, { maxDecimals: 1 })}%/h`);
      }
      if (resetInMs !== null) reasonParts.push(`resets ${formatShortDuration(resetInMs)}`);
    } else if (maxMetric5m !== null) {
      reasonParts.push(`${maxMetric5m.summaryText} (${maxMetric5m.label})`);
    } else if (maxProximity !== null && dominantDim !== null) {
      reasonParts.push(`${formatNumber(maxProximity, { decimals: 2 })}× ${DIM_LABELS[dominantDim]} cap`);
    } else if (isUnmetered) {
      reasonParts.push('unmetered');
    } else if (bindingConstraint !== null) {
      reasonParts.push(bindingConstraint.primaryText);
    }
    if (userQuota429Count1h !== null && userQuota429Count1h > 0) {
      reasonParts.push(`${formatNumber(userQuota429Count1h)} 429s (1h)`);
    }
    if (isStale && !windowExpired) reasonParts.push(`Stale · ${ageLabel}`);
    const reasonText = reasonParts.join(' · ') || freshnessText;

    const topbarEligible = providerEnabled && !hidden && hasMeteredConstraint && !isUnmetered && isActive;

    rawBuckets.push({
      bucketKey,
      bucketId,
      displayName,
      provider,
      surface: profile.surface,
      rollupGroup: profile.rollupGroup,
      providerEnabled,
      constraints,
      constraintRows,
      bindingConstraint,
      healthSignals: hs,
      isUnmetered,
      hasMeteredConstraint,
      poolKind,
      sharingScope,
      scopeCategory,
      scopeLabel: scopeLabelOf(poolKind, sharingScope, constraints),
      hidden,
      noLimit,
      capacity,
      capacityUnit,
      window,
      rawRemainingFraction: rawRem,
      remainingFraction,
      remainingPct,
      remainingUnitsEst,
      resetTimeMs,
      resetInMs,
      windowExpired,
      updatedMs,
      ageMs,
      staleAfterMs,
      isStale,
      burnPctPerHr,
      etaHrs,
      projectedAtResetPct,
      circuitOpenUntilMs,
      circuitRemainingMs,
      rpmLimit,
      tpmLimit,
      utilizationPct15m,
      errors429Tracked,
      userQuota429Count1h,
      userQuota429Pct1h,
      capacity429Pct1h,
      guardrail,
      slotDetail,
      metrics5m,
      maxMetric5m,
      maxUsage5mPct,
      maxUsage5mFraction,
      hasStale5m,
      usage5mText,
      usage5mDetailText,
      dial,
      capProximityPct: capProj.pct,
      capProximityFraction: capProj.fraction,
      capUsagePairText: capProj.pairText,
      capSummaryText: capProj.summaryText,
      capMetricLabel: capProj.metricLabel,
      capWindowLabel: capProj.windowLabel,
      maxProximity,
      dominantDim,
      floorProtected,
      poolOverloadIdle,
      sourceLinks,
      meta,
      models: memberModels,
      activeAgentsCount,
      workingAgentsCount,
      assignedAgentsCount,
      mineRequests15m,
      mineRequests1h,
      mineRequests24h,
      requestsWindow: uStats.reqWin,
      tokensWindow: uStats.tokWin,
      isDefaultOrFallback,
      isActive,
      topbarEligible,
      health,
      severity,
      tone: healthToTone(health),
      sortRank: HEALTH_RANK[health],
      remainingText,
      resetText,
      resetExactText,
      guardrailText,
      errors429Text,
      capacity429Text,
      freshnessText,
      reasonText,
    });
  }

  // Step 1.4: suppress circuitOpen topbar eligibility if a same-rollupGroup unthrottled healthy fallback exists
  // and no active agent or default model directly pins this bucket.
  const suppressedKeys = new Set<string>();
  const buckets = rawBuckets.map((b) => {
    if (!b.topbarEligible || b.circuitRemainingMs === null || !b.rollupGroup) return b;
    const pinned = b.activeAgentsCount > 0 || b.models.some((m) => m.isDefault);
    if (pinned) return b;
    const hasHealthySibling = rawBuckets.some(
      (o) =>
        o.bucketKey !== b.bucketKey &&
        o.rollupGroup === b.rollupGroup &&
        o.providerEnabled &&
        !o.hidden &&
        o.severity === 'ok' &&
        o.models.some((m) => m.isFallback && m.healthy),
    );
    if (!hasHealthySibling) return b;
    suppressedKeys.add(b.bucketKey);
    return { ...b, topbarEligible: false };
  });

  buckets.sort(compareBucketsByRisk);
  const visibleBuckets = buckets.filter((b) => !b.hidden);
  const hiddenCount = buckets.length - visibleBuckets.length;
  const idleCount = visibleBuckets.filter((b) => !b.isActive).length;
  const perUser = visibleBuckets.filter((b) => b.scopeCategory === 'per-user').length;
  const sharedSlot = visibleBuckets.filter((b) => b.scopeCategory === 'shared-slot').length;
  const guardrails = visibleBuckets.filter(
    (b) =>
      b.guardrail !== null ||
      hasConstraintKind(b.constraints, 'shared_pool_guardrail') ||
      b.slotDetail != null ||
      b.scopeCategory === 'shared-slot',
  ).length;
  const availableFilters: QuotaScopeFilter[] = ['shared-slot'];

  return {
    nowMs,
    windowId,
    defaultModel,
    buckets,
    visibleBuckets,
    hiddenCount,
    idleCount,
    models,
    snapshots: snapshotRows,
    usage: usageRows,
    scopes: { total: visibleBuckets.length, perUser, sharedSlot, guardrails, availableFilters },
    pill: resolveQuotaPillState(buckets, {
      models,
      defaultModel,
      quotaDial: typeof routing?.quotaDial === 'string' ? routing.quotaDial : null,
      suppressedKeys,
      disabledBucketKeys,
      usage5mErrByBucket,
      nowMs,
    }),
    kpi: buildKpiSummary(visibleBuckets),
    hysteresis: nextHysteresis,
  };
}

/**
 * Returns true when at least one visible profile represents a real shared slot or guardrail pool
 * (not merely a `poolKind: 'model'` profile tagged `shared_pool`), so bare `?view=quota` lands on
 * the compact `Slots` tab only when slot/guardrail telemetry is actually present.
 */
export function hasSharedSlotDefault(snap: QuotaSnapshot): boolean {
  return snap.visibleBuckets.some(
    (b) =>
      b.poolKind === 'slot' ||
      hasConstraintKind(b.constraints, 'shared_pool_guardrail') ||
      b.guardrail !== null ||
      b.slotDetail != null,
  );
}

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

export function normalizeSlotPlotDim(raw: unknown): SlotPlotDimKey {
  const s = typeof raw === 'string' ? raw.trim().toLowerCase() : '';
  return s === 'capacity_slots' ? s : normalizeSlotMetricKey(s);
}

export function normalizeSlotPlotSeries(raw: unknown): SlotPlotSeriesMode {
  const s = typeof raw === 'string' ? raw.trim().toLowerCase() : '';
  return s === 'guardrail' || s === 'mine' || s === 'pool' || s === 'remaining' ? s : DEFAULT_SLOT_PLOT_SERIES;
}

/** Declared `#<tag>` facets surfaced by `models.quota` in omnibox `#` and `?` search. */
export const QUOTA_SEARCH_TAGS: readonly PageSearchTag[] = frz([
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
  key: SlotPlotDimKey,
  bounds: GuardrailPolicyBounds | null,
  fallbackShare: number | null,
): ExtractedSlotPointMetric {
  if (key === 'capacity_slots') {
    return { mine: pt.capacitySlotsOurs ?? null, pool: pt.capacitySlotsUsed ?? null, ceiling: pt.capacitySlotsTotal ?? null, shareFraction: null };
  }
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
  key: SlotPlotDimKey,
  bounds: GuardrailPolicyBounds | null,
  fallbackShare: number | null,
): ExtractedSlotPointMetric {
  if (key === 'capacity_slots') {
    return { mine: pt.capacitySlotsOurs ?? null, pool: pt.capacitySlotsUsed ?? null, ceiling: pt.capacitySlotsTotal ?? null, shareFraction: null };
  }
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
  readonly availableDims?: readonly SlotPlotDimKey[];
  readonly dim?: SlotPlotDimKey;
  readonly title: string;
  readonly note?: string;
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
  readonly chordsFor?: (commandId: string) => readonly string[];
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
      (b.slotDetail?.backingModel?.toLowerCase().includes(lower) ?? false) ||
      (b.slotDetail?.backingHardware?.toLowerCase().includes(lower) ?? false) ||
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
  dim: SlotPlotDimKey,
  cutoff: number,
  nowMs: number,
  preferHourly: boolean,
): ExtractedSlotSeries {
  const detail = b.slotDetail;
  const bounds = detail?.bounds ?? null;
  const isCap = dim === 'capacity_slots';
  const keep = (p: ExtractedSlotPoint): boolean => p.mine !== null || p.pool !== null || (isCap && p.ceiling !== null);
  const step5m = bounds?.windowSeconds ? Math.max(60_000, Math.round(bounds.windowSeconds * 1000)) : STEP_5M_MS;
  const fallbackShare =
    bounds?.defaultShareFraction ?? detail?.fairShareFraction ?? b.guardrail?.dims.input_tps.shareFraction ?? null;
  const fromHourly = (): readonly ExtractedSlotPoint[] => {
    const s1 = (detail?.series1h ?? []).filter((p) => p.tsMs >= cutoff && p.tsMs <= nowMs);
    return s1
      .map((p) => ({ tsMs: p.tsMs, ...extractSlot1hPointMetric(p, dim, bounds, fallbackShare) }))
      .filter(keep);
  };
  const from5m = (): readonly ExtractedSlotPoint[] => {
    const s5 = detail?.series5m ?? [];
    if (s5.length > 0) {
      return s5
        .filter((p) => p.tsMs >= cutoff && p.tsMs <= nowMs)
        .map((p) => ({ tsMs: p.tsMs, ...extractSlot5mPointMetric(p, dim, bounds, fallbackShare) }))
        .filter(keep);
    }
    if (isCap) return [];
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
    readonly dim?: SlotPlotDimKey;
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
  let availableDims = SLOT_PLOT_DIM_KEYS.filter((k) =>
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
      availableDims = SLOT_PLOT_DIM_KEYS.filter((k) =>
        targetSlots.some((b) => extractBucketSlotSeries(b, k, slotCutoff, slotEndMs, preferHourly).pts.length > 0),
      );
    }
  }
  const reqDim = opts?.dim ?? DEFAULT_SLOT_PLOT_DIM;
  const dim: SlotPlotDimKey = opts?.strictDim
    ? reqDim
    : availableDims.includes(reqDim)
      ? reqDim
      : availableDims[0] ?? DEFAULT_SLOT_PLOT_DIM;
  const isCap = dim === 'capacity_slots';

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
  const hasSlotPct = slotSeriesEntries.some((e) =>
    e.pts.some((p) =>
      isCap ? p.ceiling !== null && p.ceiling > 0 && (p.pool !== null || p.mine !== null) : pointPctOfCeiling(p) !== null,
    ),
  );
  const hasSlotPool = slotSeriesEntries.some((e) => e.pts.some((p) => p.pool !== null || (isCap && p.ceiling !== null)));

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
  if (opts?.strictPct ? hasSlotPct : hasSlotMine || (isCap && hasSlotPool)) availableMetrics.push('guardrail');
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

  const dimMeta = SLOT_PLOT_DIM_META[dim];
  const baseWinLabel = winId === '5m' ? '1h · 5m bins' : winId;
  const plotWinLabel = slotAnchoredStale ? `last ${baseWinLabel} captured` : baseWinLabel;
  const xAxis: AxisSpec = { type: 'time', grid: false };
  const mkSpec = (
    m: QuotaPlotMetric,
    title: string,
    marks: PlotMark[],
    y: AxisSpec,
    pointCount: number,
    withDims = true,
    note?: string,
  ): QuotaPlotSpec => ({
    metric: m,
    availableMetrics,
    ...(withDims ? { availableDims, dim } : {}),
    title,
    ...(note ? { note } : {}),
    marks,
    x: xAxis,
    y,
    pointCount,
  });
  const mkSeriesLine = (
    pts: readonly ExtractedSlotPoint[],
    pickV: (p: ExtractedSlotPoint) => number | null,
    tone: 'accent' | 'warn' | 'info',
    label: string,
    gapMs: number,
    type: 'line' | 'area' = 'line',
  ): PlotMark | null => {
    const f = pts.filter((p) => pickV(p) !== null);
    return f.length > 0
      ? { type, data: { t: f.map((p) => p.tsMs), v: f.map((p) => roundRate(pickV(p)!)) }, x: 't', y: 'v', tone, label, curve: 'monotone', gapMs }
      : null;
  };
  const collectMulti = (pickV: (p: ExtractedSlotPoint) => number | null): { xs: number[]; ys: number[]; series: string[]; maxY: number; gapMs: number } => {
    const xs: number[] = [], ys: number[] = [], series: string[] = [];
    let maxY = 0, gapMs = 0;
    for (const entry of slotSeriesEntries) {
      const ds = downsamplePoints(entry.pts, MAX_SLOT_PLOT_POINTS);
      gapMs = Math.max(gapMs, Math.round(entry.stepMs * ds.stride * 1.5));
      for (const p of ds.pts) {
        const v = pickV(p);
        if (v === null) continue;
        xs.push(p.tsMs);
        ys.push(v);
        series.push(entry.bucket.displayName);
        if (v > maxY) maxY = v;
      }
    }
    return { xs, ys, series, maxY, gapMs };
  };
  const buildSingleMine = (only: (typeof slotSeriesEntries)[number], m: 'guardrail' | 'mine'): QuotaPlotSpec => {
    const ds = downsamplePoints(only.pts.filter((p) => p.mine !== null), MAX_SLOT_PLOT_POINTS);
    const gapMs = Math.round(only.stepMs * ds.stride * 1.5);
    const marks: PlotMark[] = [
      mkSeriesLine(ds.pts, (p) => p.mine, 'accent', 'Your rate', gapMs, m === 'mine' ? 'line' : 'area')!,
    ];
    const ceil = mkSeriesLine(ds.pts, (p) => p.ceiling, 'warn', 'Guardrail ceiling', gapMs);
    if (ceil) marks.push(ceil);
    return mkSpec(
      m,
      `${only.bucket.displayName} · ${dimMeta.label} (${plotWinLabel})`,
      marks,
      { type: 'linear', format: 'si', unit: dimMeta.unit, label: dimMeta.label, grid: true },
      ds.pts.length,
    );
  };

  if (isCap && slotSeriesEntries.length > 0 && (metric === 'guardrail' || metric === 'mine' || metric === 'pool')) {
    const single = slotSeriesEntries.length === 1;
    const prefix = single ? slotSeriesEntries[0]!.bucket.displayName : 'Shared slots';
    const pctOf = (v: number | null, t: number | null): number | null =>
      v !== null && t !== null && t > 0 ? round2(Math.min(100, (v / t) * 100)) : null;
    const noteParts = slotSeriesEntries.flatMap((e) => {
      const c = resolveSlotCapacity(e.bucket, winId);
      return c ? [`${e.bucket.displayName}: ${c.countsText} (${c.pctText})`] : [];
    });
    const provNote = slotSeriesEntries.map((e) => e.bucket.slotDetail?.capacitySlotsNote).find(Boolean);
    noteParts.push(provNote || 'Counts show ours / fleet used / total decode slots.');
    const note = noteParts.join(' · ');
    const collectNamed = (
      specs: ReadonlyArray<readonly [string, (p: ExtractedSlotPoint) => number | null]>,
    ): { xs: number[]; ys: number[]; series: string[]; maxY: number; gapMs: number } => {
      const xs: number[] = [], ys: number[] = [], series: string[] = [];
      let maxY = 0, gapMs = 0;
      for (const entry of slotSeriesEntries) {
        const ds = downsamplePoints(entry.pts, MAX_SLOT_PLOT_POINTS);
        gapMs = Math.max(gapMs, Math.round(entry.stepMs * ds.stride * 1.5));
        for (const [suf, fn] of specs) {
          const lbl = suf ? `${entry.bucket.displayName} · ${suf}` : entry.bucket.displayName;
          for (const p of ds.pts) {
            const v = fn(p);
            if (v === null) continue;
            xs.push(p.tsMs);
            ys.push(v);
            series.push(lbl);
            if (v > maxY) maxY = v;
          }
        }
      }
      return { xs, ys, series, maxY, gapMs };
    };
    if (metric === 'guardrail' && (!single || opts?.strictPct)) {
      const marks: PlotMark[] = [];
      let count = 0, maxY = 0;
      if (single) {
        const only = slotSeriesEntries[0]!;
        const ds = downsamplePoints(only.pts, MAX_SLOT_PLOT_POINTS);
        const gapMs = Math.round(only.stepMs * ds.stride * 1.5);
        const fm = mkSeriesLine(ds.pts, (p) => pctOf(p.pool, p.ceiling), 'info', 'Fleet used %', gapMs, 'area');
        const om = mkSeriesLine(ds.pts, (p) => pctOf(p.mine, p.ceiling), 'accent', 'Ours %', gapMs);
        if (fm) marks.push(fm);
        if (om) marks.push(om);
        for (const p of ds.pts) {
          const u = pctOf(p.pool, p.ceiling), o = pctOf(p.mine, p.ceiling);
          if (u !== null || o !== null) count += 1;
          maxY = Math.max(maxY, u ?? 0, o ?? 0);
        }
      } else {
        const c = collectNamed([
          ['used %', (p) => pctOf(p.pool, p.ceiling)],
          ['ours %', (p) => pctOf(p.mine, p.ceiling)],
        ]);
        if (c.xs.length > 0) {
          marks.push({ type: 'line', data: { t: c.xs, pct: c.ys, slot: c.series }, x: 't', y: 'pct', series: 'slot', curve: 'monotone', gapMs: c.gapMs });
        }
        count = c.xs.length;
        maxY = c.maxY;
      }
      if (count === 0) return null;
      if (maxY >= 50) marks.push({ type: 'rule', data: { y: [80] }, y: 'y', tone: 'warn', label: '80% warn' });
      marks.push({ type: 'rule', data: { y: [100] }, y: 'y', tone: 'danger', label: '100% capacity' });
      return mkSpec(
        metric,
        `${prefix} · Decode slots % of total (${plotWinLabel})`,
        marks,
        { type: 'linear', domain: [0, 100], unit: '%', label: '% of total', grid: true },
        count,
        true,
        note,
      );
    }
    if (metric === 'mine') {
      if (single) {
        const only = slotSeriesEntries[0]!;
        const ds = downsamplePoints(only.pts.filter((p) => p.mine !== null), MAX_SLOT_PLOT_POINTS);
        const gapMs = Math.round(only.stepMs * ds.stride * 1.5);
        const om = mkSeriesLine(ds.pts, (p) => p.mine, 'accent', 'Ours (est.)', gapMs, 'area');
        if (!om) return null;
        return mkSpec(metric, `${prefix} · Our decode slots (${plotWinLabel})`, [om], { type: 'linear', unit: 'slots', label: 'Ours (slots)', grid: true }, ds.pts.length, true, note);
      }
      const c = collectNamed([['', (p) => (p.mine !== null ? roundRate(p.mine) : null)]]);
      if (c.xs.length === 0) return null;
      return mkSpec(
        metric,
        `${prefix} · Our decode slots (${plotWinLabel})`,
        [{ type: 'line', data: { t: c.xs, v: c.ys, slot: c.series }, x: 't', y: 'v', series: 'slot', curve: 'monotone', gapMs: c.gapMs }],
        { type: 'linear', unit: 'slots', label: 'Ours (slots)', grid: true },
        c.xs.length,
        true,
        note,
      );
    }
    if (single) {
      const only = slotSeriesEntries[0]!;
      const ds = downsamplePoints(only.pts, MAX_SLOT_PLOT_POINTS);
      const gapMs = Math.round(only.stepMs * ds.stride * 1.5);
      const marks = [
        mkSeriesLine(ds.pts, (p) => p.ceiling, 'warn', 'Total slots', gapMs),
        mkSeriesLine(ds.pts, (p) => p.pool, 'info', 'Fleet used', gapMs, 'area'),
        mkSeriesLine(ds.pts, (p) => p.mine, 'accent', 'Ours (est.)', gapMs),
      ].filter((m): m is PlotMark => m !== null);
      if (marks.length === 0) return null;
      return mkSpec(metric, `${prefix} · Decode slots (${plotWinLabel})`, marks, { type: 'linear', unit: 'slots', label: 'Decode slots', grid: true }, ds.pts.length, true, note);
    }
    const c = collectNamed([
      ['total', (p) => (p.ceiling !== null ? roundRate(p.ceiling) : null)],
      ['used', (p) => (p.pool !== null ? roundRate(p.pool) : null)],
      ['ours', (p) => (p.mine !== null ? roundRate(p.mine) : null)],
    ]);
    if (c.xs.length === 0) return null;
    return mkSpec(
      metric,
      `${prefix} · Decode slots (${plotWinLabel})`,
      [{ type: 'line', data: { t: c.xs, v: c.ys, slot: c.series }, x: 't', y: 'v', series: 'slot', curve: 'monotone', gapMs: c.gapMs }],
      { type: 'linear', unit: 'slots', label: 'Decode slots', grid: true },
      c.xs.length,
      true,
      note,
    );
  }

  if (metric === 'guardrail' && slotSeriesEntries.length > 0) {
    if (slotSeriesEntries.length > 1 || opts?.strictPct) {
      const { xs, ys, series, maxY, gapMs } = collectMulti(pointPctOfCeiling);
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
      return mkSpec(
        metric,
        `${prefix} · ${dimMeta.label} % of ceiling (${plotWinLabel})`,
        marks,
        { type: 'linear', domain: [0, topDomain], unit: '%', label: '% of ceiling', grid: true },
        xs.length,
      );
    }
    return buildSingleMine(slotSeriesEntries[0]!, 'guardrail');
  }

  if (metric === 'mine' && slotSeriesEntries.length > 0) {
    if (slotSeriesEntries.length === 1) return buildSingleMine(slotSeriesEntries[0]!, 'mine');
    const { xs, ys, series, gapMs } = collectMulti((p) => (p.mine !== null ? roundRate(p.mine) : null));
    if (xs.length === 0) return null;
    return mkSpec(
      metric,
      `Shared slots · My ${dimMeta.label} (${plotWinLabel})`,
      [{ type: 'line', data: { t: xs, v: ys, slot: series }, x: 't', y: 'v', series: 'slot', curve: 'monotone', gapMs }],
      { type: 'linear', format: 'si', unit: dimMeta.unit, label: `Mine ${dimMeta.unit}`, grid: true },
      xs.length,
    );
  }

  if (metric === 'pool' && slotSeriesEntries.length > 0) {
    if (slotSeriesEntries.length === 1) {
      const only = slotSeriesEntries[0]!;
      const ds = downsamplePoints(only.pts, MAX_SLOT_PLOT_POINTS);
      const gapMs = Math.round(only.stepMs * ds.stride * 1.5);
      const poolMark = mkSeriesLine(ds.pts, (p) => p.pool, 'info', 'Pool', gapMs);
      if (!poolMark) return null;
      const marks: PlotMark[] = [poolMark];
      const ceilMark = mkSeriesLine(ds.pts, (p) => p.ceiling, 'warn', 'Threshold', gapMs);
      if (ceilMark) marks.push(ceilMark);
      const mineMark = mkSeriesLine(ds.pts, (p) => p.mine, 'accent', 'Your rate', gapMs);
      if (mineMark) marks.push(mineMark);
      return mkSpec(
        metric,
        `${only.bucket.displayName} · Pool ${dimMeta.label} (${plotWinLabel})`,
        marks,
        { type: 'linear', format: 'si', unit: dimMeta.unit, label: dimMeta.unit, grid: true },
        ds.pts.filter((p) => p.pool !== null).length,
      );
    }
    const { xs, ys, series, gapMs } = collectMulti((p) => (p.pool !== null ? roundRate(p.pool) : null));
    if (xs.length === 0) return null;
    return mkSpec(
      metric,
      `Global slot throughput · ${dimMeta.label} (${plotWinLabel})`,
      [{ type: 'line', data: { t: xs, v: ys, slot: series }, x: 't', y: 'v', series: 'slot', curve: 'monotone', gapMs }],
      { type: 'linear', format: 'si', unit: dimMeta.unit, label: `Pool ${dimMeta.unit}`, grid: true },
      xs.length,
    );
  }

  const binCount = Math.min(24, Math.max(4, usagePts.length));
  const step = Math.max(60_000, Math.ceil(winMs / binCount));
  const bins = new Map<number, { req: number; tok: number; err: number }>();
  for (const u of metric === 'errors429' ? tracked429Pts : usagePts) {
    const key = Math.floor(u.ts_ms / step) * step;
    let b = bins.get(key);
    if (!b) bins.set(key, (b = { req: 0, tok: 0, err: 0 }));
    b.req += Math.max(u.requests ?? 0, u.errors_429 ?? 0);
    b.tok += (u.tokens_in ?? 0) + (u.tokens_cached ?? 0) + (u.tokens_out ?? 0) + (u.tokens_thought ?? 0);
    b.err += u.errors_429 ?? 0;
  }
  const keys = [...bins.keys()].sort((a, b) => a - b);
  if (metric === 'errors429') {
    return mkSpec(
      metric,
      `Verified 429 responses (${snapshot.windowId})`,
      [{ type: 'bar', data: { t: keys, v: keys.map((k) => bins.get(k)!.err) }, x: 't', y: 'v', tone: 'danger', label: '429 count' }],
      { type: 'linear', format: 'number', label: '429s', grid: true },
      keys.length,
      false,
    );
  }
  const useTokens = keys.some((k) => bins.get(k)!.tok > 0);
  return mkSpec(
    'usage',
    useTokens ? `Token throughput (${snapshot.windowId})` : `Requests (${snapshot.windowId})`,
    [{ type: 'area', data: { t: keys, v: keys.map((k) => (useTokens ? bins.get(k)!.tok : bins.get(k)!.req)) }, x: 't', y: 'v', tone: 'accent', label: useTokens ? 'Tokens' : 'Requests', curve: 'monotone' }],
    { type: 'linear', format: useTokens ? 'si' : 'number', ...(useTokens ? { unit: 'tok' } : {}), grid: true },
    keys.length,
    false,
  );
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
        const liveChords = (cmd: string): Partial<OmniboxItem> => {
          const cs = opts?.chordsFor?.(cmd);
          return cs?.length ? { chords: cs } : {};
        };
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
            ? { onSelect: () => opts.onOpenQuota!(), ...liveChords('models.quota.open') }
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
            ? { onSelect: () => opts.onRefresh!(), ...liveChords('models.refresh') }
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
              ? { onSelect: () => opts.onOpenQuota!('shared-slot'), ...liveChords('models.guardrails.open') }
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
  readonly metric?: SlotPlotDimKey;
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
    ...(rawMetric !== null ? { metric: normalizeSlotPlotDim(rawMetric) } : {}),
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

// --- Shared-slot guardrails, pill & drawer pure/doc helpers ---
/** Collects active blocks, model cooldowns, and recent guardrail transitions / 429 events across shared-slot buckets. */
export function collectGuardrailTransitions(
  buckets: readonly ProjectedBucket[],
  usage: readonly UsageRowInput[],
  nowMs: number,
  maxItems = 8,
): readonly GuardrailTransitionEvent[] {
  const events: GuardrailTransitionEvent[] = [];
  const modelToBucket = new Map<string, ProjectedBucket>();
  const addEv = (
    b: ProjectedBucket,
    tsMs: number,
    kind: GuardrailTransitionEvent['kind'],
    badge: string,
    summary: string,
    tone: QuotaTone,
  ): void => {
    events.push({ tsMs, kind, bucketKey: b.bucketKey, slotLabel: b.displayName, badge, summary, tone });
  };

  for (const b of buckets) {
    for (const m of b.models) {
      modelToBucket.set(m.id, b);
      if (m.inCooldown && m.cooldownRemainingMs !== null) {
        addEv(b, nowMs, 'cooldown', 'Cooldown', `${m.displayName} cooling down (${formatShortDuration(m.cooldownRemainingMs)} remaining)`, 'warn');
      }
    }
    if (b.circuitRemainingMs !== null) {
      addEv(b, nowMs, 'blocked', 'Blocked', `Circuit breaker open · ${formatShortDuration(b.circuitRemainingMs)} remaining`, 'danger');
    } else if (b.guardrail?.wouldTrigger) {
      const clamp = b.guardrail.clampHours;
      addEv(
        b,
        b.guardrail.sampleTsMs ?? (b.updatedMs || nowMs),
        'throttled',
        'Throttled',
        `Guardrail trigger active${clamp ? ` (${formatNumber(clamp, { maxDecimals: 1 })}h clamp)` : ''}`,
        'danger',
      );
    }

    const detail = b.slotDetail;
    if (detail) {
      let lastTrip: SlotSeries5mPoint | null = null;
      let tripCount = 0;
      let lastOverload: SlotSeries5mPoint | null = null;
      let overloadCount = 0;
      let peakPt: { readonly tsMs: number; readonly pct: number; readonly label: string } | null = null;
      const bounds = detail.bounds;
      for (const pt of detail.series5m) {
        if (pt.wouldTrigger) {
          tripCount += 1;
          lastTrip = pt;
        }
        if (pt.endpointOverloaded) {
          overloadCount += 1;
          lastOverload = pt;
        }
        if (bounds) {
          const r = Math.round(pointMaxRatio(pt, bounds) * 10_000) / 100;
          if (r >= USAGE_5M_WARN_PCT && (!peakPt || r > peakPt.pct)) {
            peakPt = { tsMs: pt.tsMs, pct: r, label: `${formatNumber(r, { maxDecimals: 0 })}% of ceiling` };
          }
        }
      }
      const totalTrips = Math.max(tripCount, detail.frequency24h?.trippedWindows ?? 0);
      if (totalTrips > 0 && !b.guardrail?.wouldTrigger) {
        addEv(
          b,
          lastTrip?.tsMs ?? (b.updatedMs || nowMs),
          'throttled',
          'Tripped (24h)',
          `${formatNumber(totalTrips)} of ${formatNumber(detail.frequency24h?.windowCount ?? Math.max(totalTrips, detail.series5m.length))} 5m windows tripped`,
          'danger',
        );
      }
      if (peakPt) {
        addEv(
          b,
          peakPt.tsMs,
          'near_ceiling',
          'Near ceiling',
          `Reached ${peakPt.label} in trailing 24h`,
          peakPt.pct >= USAGE_5M_DANGER_PCT ? 'danger' : 'warn',
        );
      }
      const totalOvl = Math.max(overloadCount, detail.frequency24h?.overloadedWindows ?? 0);
      const winTotal = detail.frequency24h?.windowCount ?? detail.series5m.length;
      if (totalOvl > 0) {
        const errTxt =
          detail.overloadErrorRate != null && detail.overloadErrorRate > 0
            ? ` · current err ${formatPercent(detail.overloadErrorRate, { maxDecimals: 1 })}`
            : '';
        addEv(
          b,
          lastOverload?.tsMs ?? (b.updatedMs || nowMs),
          'overload',
          'Pool overload',
          `${formatNumber(totalOvl)}${winTotal > 0 ? `/${formatNumber(winTotal)}` : ''} overloaded 5m windows (24h)${errTxt}`,
          b.poolOverloadIdle ? 'neutral' : 'warn',
        );
      }
      const u429 = detail.windowsRich.w24h?.mineErrors429 ?? detail.windowsRich.w1h?.mineErrors429 ?? 0;
      if (u429 > 0) {
        let last429Ts = b.updatedMs || nowMs;
        for (const hp of detail.series1h) {
          if ((hp.mineErrors429 ?? 0) > 0) last429Ts = hp.tsMs;
        }
        addEv(b, last429Ts, 'quota_429', '429', `${formatNumber(Math.round(u429))} user 429s in trailing 24h`, 'warn');
      }
    }
  }

  const reported429 = new Set(events.filter((e) => e.kind === 'quota_429').map((e) => e.bucketKey));
  const byBucket429 = new Map<string, { bucket: ProjectedBucket; count: number; tsMs: number }>();
  const cutoff24 = nowMs - 86_400_000;
  const bucketMap = new Map(buckets.map((b) => [b.bucketKey, b]));
  for (const u of usage) {
    const c = u.errors_429 ?? 0;
    if (c <= 0 || u.ts_ms < cutoff24 || u.ts_ms > nowMs) continue;
    const b = (u.bucket_key ? bucketMap.get(u.bucket_key) : undefined) ?? (u.model ? modelToBucket.get(u.model) : undefined);
    if (!b || !b.errors429Tracked || reported429.has(b.bucketKey)) continue;
    const prev = byBucket429.get(b.bucketKey);
    if (prev) {
      prev.count += c;
      if (u.ts_ms > prev.tsMs) prev.tsMs = u.ts_ms;
    } else {
      byBucket429.set(b.bucketKey, { bucket: b, count: c, tsMs: u.ts_ms });
    }
  }
  for (const { bucket, count, tsMs } of byBucket429.values()) {
    addEv(bucket, tsMs, 'quota_429', '429', `${formatNumber(Math.round(count))} verified user-quota 429s (24h)`, 'warn');
  }

  const kindOrder: Readonly<Record<GuardrailTransitionEvent['kind'], number>> = {
    blocked: 0,
    throttled: 1,
    cooldown: 2,
    quota_429: 3,
    near_ceiling: 4,
    overload: 5,
  };
  events.sort((a, b) => kindOrder[a.kind] - kindOrder[b.kind] || b.tsMs - a.tsMs);
  return events.slice(0, maxItems);
}

export interface RenderSlotGuardrailsOptions {
  readonly snapshot: QuotaSnapshot;
  readonly buckets: readonly ProjectedBucket[];
  readonly window: QuotaWindowId;
  readonly onChangeWindow: (window: QuotaWindowId) => void;
  readonly onInspectPool: (bucketKey: string, focusModelId?: string | null, opener?: HTMLElement | null) => void;
}

const SLOT_WIN_TABS = Object.freeze([
  { id: '5m', label: '5m' },
  { id: '1h', label: '1h' },
  { id: '6h', label: '6h' },
  { id: '24h', label: '24h' },
  { id: '7d', label: '7d' },
]);

const MAX_DATE_MS = 8_640_000_000_000_000;
const SHORT_SPAN_MS = 31 * 86_400_000;
const RANGE_OPTS: Intl.DateTimeFormatOptions = { month: 'short', day: 'numeric', hour: 'numeric', minute: '2-digit' };
const COMPACT_RANGE_OPTS: Intl.DateTimeFormatOptions = {
  month: 'short',
  day: 'numeric',
  hour: '2-digit',
  minute: '2-digit',
  hourCycle: 'h23',
};
let compactRangeFmt: Intl.DateTimeFormat | null = null;
let fullRangeFmt: Intl.DateTimeFormat | null = null;

// Drops date/time commas and padding around the range dash (thin spaces take a full cell in monospace themes).
const tightenRangeLabel = (raw: string): string =>
  raw.replace(/,\s*/g, ' ').replace(/[\s\u2009\u202f]*([–—~～])[\s\u2009\u202f]*/g, '$1').trim();

const validTs = (v: unknown): number | null => {
  const n = posTimestamp(v);
  return n !== null && n <= MAX_DATE_MS ? n : null;
};
const maxTs = (a: number | null, b: number | null): number | null => (b === null ? a : a === null || b > a ? b : a);

/** Resolves the `[startMs, endMs]` span covered by the active window's slot telemetry, or `null` if unavailable. */
export function resolveSlotWindowRange(
  buckets: readonly ProjectedBucket[],
  windowId: QuotaWindowId,
): { readonly startMs: number; readonly endMs: number } | null {
  const spanMs = WINDOW_MS[windowId];
  if (!Number.isFinite(spanMs) || spanMs <= 0) return null;
  const wk = `w${windowId}` as const;
  let exactEnd: number | null = null;
  let fallbackEnd: number | null = null;
  for (const b of buckets) {
    const d = b.slotDetail;
    const gr = b.guardrail;
    const wr = d?.windowsRich[wk] ?? null;
    if (windowId === '5m') {
      const mEnd = b.metrics5m.reduce<number | null>((acc, m) => maxTs(acc, validTs(m.tsMs)), null);
      const sEnd = mEnd ?? validTs(gr?.sampleTsMs) ?? validTs(wr?.tsMs) ?? validTs(d?.sampleTsMs) ?? validTs(d?.series5m.at(-1)?.tsMs);
      if (sEnd !== null) exactEnd = maxTs(exactEnd, sEnd);
      else if (b.metrics5m.length > 0 || gr || wr) fallbackEnd = maxTs(fallbackEnd, validTs(gr?.updatedMs) ?? validTs(b.updatedMs));
      continue;
    }
    const s1hLast = validTs(d?.series1h.at(-1)?.tsMs);
    if (wr && wr.durationSeconds > 0) {
      const wEnd = validTs(wr.tsMs) ?? s1hLast;
      if (wEnd !== null) exactEnd = maxTs(exactEnd, wEnd);
      else fallbackEnd = maxTs(fallbackEnd, validTs(gr?.updatedMs) ?? validTs(b.updatedMs) ?? validTs(gr?.sampleTsMs) ?? validTs(d?.sampleTsMs));
    } else {
      exactEnd = maxTs(exactEnd, windowId === '7d' ? s1hLast : validTs(d?.series5m.at(-1)?.tsMs));
    }
  }
  const endMs = exactEnd !== null && (fallbackEnd === null || fallbackEnd - exactEnd <= WINDOW_MS['5m']) ? exactEnd : fallbackEnd;
  if (endMs === null || endMs - spanMs < -MAX_DATE_MS) return null;
  return { startMs: endMs - spanMs, endMs };
}

/** Formats a `[startMs, endMs]` telemetry span in local time (compact label + full timezone-qualified title). */
export function formatSlotWindowRange(
  startMs: number,
  endMs: number,
): { readonly label: string; readonly title: string } | null {
  if (!Number.isFinite(startMs) || !Number.isFinite(endMs) || Math.abs(startMs) > MAX_DATE_MS || Math.abs(endMs) > MAX_DATE_MS || startMs > endMs) {
    return null;
  }
  try {
    compactRangeFmt ??= new Intl.DateTimeFormat(undefined, COMPACT_RANGE_OPTS);
    fullRangeFmt ??= new Intl.DateTimeFormat(undefined, { ...RANGE_OPTS, year: 'numeric', second: '2-digit', timeZoneName: 'short' });
    // Avoid `formatRange` inserting 4-digit years on short cross-year windows (e.g. Dec 31–Jan 1); `title` keeps them.
    const crossYearShort =
      endMs - startMs <= SHORT_SPAN_MS && new Date(startMs).getFullYear() !== new Date(endMs).getFullYear();
    const rawLabel = crossYearShort
      ? `${compactRangeFmt.format(startMs)}–${compactRangeFmt.format(endMs)}`
      : compactRangeFmt.formatRange(startMs, endMs);
    const label = tightenRangeLabel(rawLabel);
    const title = fullRangeFmt.formatRange(startMs, endMs);
    return !label || label.includes('Invalid Date') || label.includes('NaN') ? null : { label, title };
  } catch {
    return null;
  }
}

function makeBadge(
  doc: Document,
  text: string,
  tone: QuotaTone | 'accent',
  opts?: { readonly dot?: boolean; readonly outline?: boolean; readonly title?: string },
): ImpBadge {
  const b = mkBadge(doc, text, { size: 'sm', tone, ...(opts?.dot ? { dot: true } : {}), ...(opts?.outline ? { variant: 'outline' } : {}) });
  if (opts?.title) b.title = opts.title;
  return b;
}

export function quotaDomEl<K extends keyof HTMLElementTagNameMap>(
  doc: Document,
  tag: K,
  part?: string,
  text?: string,
): HTMLElementTagNameMap[K] {
  const node = doc.createElement(tag);
  if (part) node.setAttribute('data-part', part);
  if (text !== undefined) node.textContent = text;
  return node;
}

function pickPeakEval(evals: readonly SlotMetricEval[]): SlotMetricEval | null {
  let best: SlotMetricEval | null = null;
  for (const ev of evals) {
    if (ev.pctOfLevel === null) continue;
    if (!best || ev.pctOfLevel > (best.pctOfLevel ?? -1)) best = ev;
  }
  return best;
}

function formatCompactRate(v: number | null): string {
  if (v === null) return MISSING_VALUE;
  if (v === 0) return '0';
  if (v < 1) return formatNumber(v, { maxDecimals: 2 });
  if (v < 100) return formatNumber(v, { maxDecimals: 1 });
  return formatSI(v);
}

export interface SlotCapacitySummary {
  readonly total: number | null;
  readonly used: number | null;
  readonly ours: number | null;
  readonly usedPct: number | null;
  readonly oursPct: number | null;
  readonly tone: 'ok' | 'warn' | 'danger' | 'neutral';
  readonly countsText: string;
  readonly pctText: string;
  readonly tooltip: string;
}

function fmtSlots(v: number | null): string {
  if (v === null) return MISSING_VALUE;
  if (v === 0) return '0';
  if (v < 1) return formatNumber(v, { maxDecimals: 2 });
  if (v < 10) return formatNumber(v, { maxDecimals: 1 });
  return formatNumber(Math.round(v));
}

/** Resolves window-scoped decode-slot capacity (`ours / fleet used / total`) for a shared slot. */
export function resolveSlotCapacity(bucket: ProjectedBucket, windowId: QuotaWindowId): SlotCapacitySummary | null {
  const d = bucket.slotDetail;
  if (!d) return null;
  const wr = d.windowsRich[`w${windowId}` as QuotaWindowKey];
  const useWin = wr?.capacitySlotsTotal != null;
  const total = useWin ? wr.capacitySlotsTotal! : d.capacitySlotsTotal;
  const used = useWin ? (wr.capacitySlotsUsed ?? null) : d.capacitySlotsUsed;
  const ours = useWin ? (wr.capacitySlotsOurs ?? null) : d.capacitySlotsOurs;
  if (total === null && used === null && ours === null && !d.capacitySlotsNote) return null;
  const usedPct = total !== null && total > 0 && used !== null ? round2(Math.min(100, (used / total) * 100)) : null;
  const oursPct = total !== null && total > 0 && ours !== null ? round2(Math.min(100, (ours / total) * 100)) : null;
  const oursOfUsed = used !== null && used > 0 && ours !== null ? round2(Math.min(100, (ours / used) * 100)) : null;
  const tone = usedPct === null ? 'neutral' : usedPct >= 95 ? 'danger' : usedPct >= 80 ? 'warn' : 'ok';
  const countsText = `${fmtSlots(ours)} / ${fmtSlots(used)} / ${fmtSlots(total)}`;
  const pctText =
    total === 0
      ? '0 slots'
      : total === null
        ? 'unknown'
        : `${oursPct !== null ? formatPct1(oursPct) : MISSING_VALUE} ours · ${usedPct !== null ? formatPct1(usedPct) : MISSING_VALUE} used`;
  const tip = [`Decode slots (${useWin ? windowId : 'latest'}, ours / fleet used / total): ${countsText}`];
  if (oursPct !== null) {
    tip.push(`ours ${formatPct1(oursPct)} of total${oursOfUsed !== null ? ` (${formatPct1(oursOfUsed)} of used)` : ''}`);
  }
  if (usedPct !== null) tip.push(`fleet ${formatPct1(usedPct)} of total`);
  if (bucket.activeAgentsCount > 0) {
    tip.push(`${formatNumber(bucket.activeAgentsCount)} active agent${bucket.activeAgentsCount === 1 ? '' : 's'} assigned`);
  }
  if (d.capacitySlotsNote) tip.push(d.capacitySlotsNote);
  return { total, used, ours, usedPct, oursPct, tone, countsText, pctText, tooltip: tip.join(' · ') };
}

function renderCompactSlotCard(
  doc: Document,
  bucket: ProjectedBucket,
  evals: readonly SlotMetricEval[],
  enf: GuardrailEnforcementSummary,
  opts: RenderSlotGuardrailsOptions,
  limitingMetricKey: string | null,
): HTMLElement {
  const card = quotaDomEl(doc, 'article', 'slot-card');
  card.dataset['compact'] = '';
  card.dataset['bucketKey'] = bucket.bucketKey;
  card.dataset['enforcement'] = enf.state;
  if (enf.state === 'blocked' || enf.state === 'throttled') card.dataset['alert'] = 'danger';
  else if (enf.state === 'warn') card.dataset['alert'] = 'warn';
  if (limitingMetricKey !== null) card.dataset['limiting'] = '';

  const detail = bucket.slotDetail;
  const gr = bucket.guardrail;
  const peak = pickPeakEval(evals);

  // Single-line compact header: Slot title (click -> drawer) + peak % badge + overload/stale + age.
  const head = quotaDomEl(doc, 'div', 'slot-compact-head');
  const titleBtn = quotaDomEl(doc, 'button', 'slot-title-btn', bucket.displayName);
  titleBtn.type = 'button';
  const ep = detail?.endpointDisplay || detail?.endpoint;
  const headTipParts = [bucket.displayName];
  if (ep && !bucket.displayName.includes(ep)) headTipParts.push(ep);
  if (enf.allowedLevelText !== MISSING_VALUE) headTipParts.push(`${enf.allowedLevelText} share threshold`);
  if (enf.detail) headTipParts.push(enf.detail);
  titleBtn.title = headTipParts.join(' · ');
  titleBtn.addEventListener('click', () => opts.onInspectPool(bucket.bucketKey, null, titleBtn));
  head.append(titleBtn);

  const headBadges = quotaDomEl(doc, 'div', 'slot-compact-badges');
  if (enf.state === 'blocked' || enf.state === 'throttled') {
    headBadges.append(makeBadge(doc, enf.label, 'danger', { dot: true, title: enf.detail }));
  } else if (peak && peak.pctOfLevel !== null) {
    const label =
      limitingMetricKey !== null ? `${peak.pctOfLevelText} · ${peak.shortLabel}` : peak.pctOfLevelText;
    headBadges.append(
      makeBadge(doc, label, peak.tone, {
        dot: peak.tone === 'warn' || peak.tone === 'danger',
        title: `Tightest: ${peak.label} (${peak.shareText} / ${peak.levelText})`,
      }),
    );
  } else if (bucket.isStale) {
    headBadges.append(makeBadge(doc, 'Stale', 'warn', { dot: true, title: bucket.freshnessText }));
  } else {
    headBadges.append(makeBadge(doc, MISSING_VALUE, 'neutral', { title: enf.sourceLabel }));
  }
  if (gr?.endpointOverloaded) {
    headBadges.append(
      makeBadge(doc, 'Ovl', bucket.poolOverloadIdle ? 'neutral' : 'warn', {
        outline: bucket.poolOverloadIdle,
        title: bucket.poolOverloadIdle ? 'Pool overloaded · 0% yours' : 'Pool overloaded',
      }),
    );
  }
  const ageText = bucket.freshnessText && bucket.freshnessText !== MISSING_VALUE ? bucket.freshnessText : '';
  if (ageText) {
    const age = quotaDomEl(doc, 'span', 'slot-compact-age', ageText);
    age.title = `Updated ${ageText}`;
    headBadges.append(age);
  }
  head.append(headBadges);
  card.append(head);

  if (detail?.backingModel || detail?.backingHardware) {
    const meta = quotaDomEl(doc, 'div', 'slot-backing');
    if (detail.backingModel) {
      const m = quotaDomEl(doc, 'span', 'slot-backing-model', detail.backingModel);
      m.title = detail.backingModelDetail ? `${detail.backingModel} · ${detail.backingModelDetail}` : detail.backingModel;
      meta.append(m);
    }
    if (detail.backingHardware) {
      const h = quotaDomEl(doc, 'span', 'slot-backing-hw', detail.backingHardware);
      h.title = detail.backingHardwareDetail ? `${detail.backingHardware} · ${detail.backingHardwareDetail}` : detail.backingHardware;
      meta.append(h);
    }
    card.append(meta);
  }

  // Ultra-dense 5-column metric table: Metric | Total | Thr | Mine | My %
  const table = quotaDomEl(doc, 'div', 'slot-compact-table');
  table.setAttribute('role', 'table');
  table.setAttribute('aria-label', `${bucket.displayName} metrics (${opts.window})`);

  const colHead = quotaDomEl(doc, 'div', 'slot-compact-cols');
  colHead.setAttribute('role', 'row');
  for (const [lbl, tip] of [
    ['Metric', 'Monitored throughput or rate metric'],
    ['Total', 'Total pool rate (req/s or tok/s)'],
    ['Thr', 'Per-user threshold: max(min floor, share × total); * = min floor active'],
    ['Mine', 'Your usage rate (req/s or tok/s)'],
    ['My %', 'Your usage as % of threshold'],
  ] as const) {
    const th = quotaDomEl(doc, 'span', 'slot-compact-th', lbl);
    th.setAttribute('role', 'columnheader');
    th.title = tip;
    colHead.append(th);
  }
  table.append(colHead);

  for (const ev of evals) {
    const row = quotaDomEl(doc, 'div', 'slot-metric-row');
    row.setAttribute('role', 'row');
    row.dataset['compact'] = '';
    row.dataset['metricKey'] = ev.key;
    row.dataset['metricState'] = ev.state;
    if (limitingMetricKey === ev.key) row.dataset['limiting'] = '';
    if (ev.tone === 'warn' || ev.tone === 'danger') row.dataset['tone'] = ev.tone;

    const tipParts = [`${ev.label} (${ev.unit})`];
    if (ev.poolRate !== null) tipParts.push(`Total: ${formatCompactRate(ev.poolRate)} ${ev.unit}`);
    if (ev.effectiveCeiling !== null) {
      tipParts.push(
        `Threshold: ${formatCompactRate(ev.effectiveCeiling)} ${ev.unit}${ev.floorDominates ? ' (min floor active)' : ''}${ev.levelText !== MISSING_VALUE ? ` [${ev.levelText} share]` : ''}`,
      );
    }
    if (ev.mineRate !== null) tipParts.push(`Mine: ${formatCompactRate(ev.mineRate)} ${ev.unit}`);
    if (ev.pctOfLevel !== null) tipParts.push(`My % of thr: ${ev.pctOfLevelText}`);
    row.title = tipParts.join(' · ');

    const lblCell = quotaDomEl(doc, 'span', 'slot-compact-lbl', ev.shortLabel);
    lblCell.setAttribute('role', 'cell');

    const totCell = quotaDomEl(doc, 'span', 'slot-compact-num', formatCompactRate(ev.poolRate));
    totCell.setAttribute('role', 'cell');
    if (ev.poolRate === null) totCell.setAttribute('data-muted', '');

    const thrText =
      ev.effectiveCeiling !== null
        ? `${formatCompactRate(ev.effectiveCeiling)}${ev.floorDominates ? '*' : ''}`
        : MISSING_VALUE;
    const thrCell = quotaDomEl(doc, 'span', 'slot-compact-num', thrText);
    thrCell.setAttribute('role', 'cell');
    if (ev.effectiveCeiling === null) thrCell.setAttribute('data-muted', '');

    const mineCell = quotaDomEl(doc, 'span', 'slot-compact-num', formatCompactRate(ev.mineRate));
    mineCell.setAttribute('role', 'cell');
    if (ev.mineRate === null) mineCell.setAttribute('data-muted', '');

    const pctCell = quotaDomEl(doc, 'span', 'slot-compact-pct', ev.pctOfLevel !== null ? ev.pctOfLevelText : MISSING_VALUE);
    pctCell.setAttribute('role', 'cell');
    if (ev.pctOfLevel === null) pctCell.setAttribute('data-muted', '');
    else if (ev.tone === 'warn' || ev.tone === 'danger') pctCell.dataset['tone'] = ev.tone;

    const bar = quotaDomEl(doc, 'span', 'slot-compact-bar');
    bar.setAttribute('aria-hidden', 'true');
    if (ev.pctOfLevel !== null && ev.pctOfLevel > 0) {
      bar.style.inlineSize = `${Math.min(100, Math.max(0, ev.pctOfLevel))}%`;
      bar.dataset['tone'] = ev.tone;
    }

    row.append(lblCell, totCell, thrCell, mineCell, pctCell, bar);
    table.append(row);
  }
  card.append(table);

  const cap = resolveSlotCapacity(bucket, opts.window);
  if (cap) {
    const capRow = quotaDomEl(doc, 'div', 'slot-capacity-row');
    capRow.title = cap.tooltip;
    if (cap.tone === 'warn' || cap.tone === 'danger') capRow.dataset['tone'] = cap.tone;
    const line = quotaDomEl(doc, 'div', 'slot-capacity-line');
    line.append(
      quotaDomEl(doc, 'span', 'slot-compact-lbl', 'Decode slots'),
      quotaDomEl(doc, 'span', 'slot-capacity-val', cap.countsText),
    );
    const sub = quotaDomEl(doc, 'div', 'slot-capacity-sub');
    const pct = quotaDomEl(doc, 'span', 'slot-capacity-pct', cap.pctText);
    if (cap.tone === 'warn' || cap.tone === 'danger') pct.dataset['tone'] = cap.tone;
    sub.append(quotaDomEl(doc, 'span', undefined, 'ours / used / total'), pct);
    const track = quotaDomEl(doc, 'span', 'slot-capacity-bar');
    track.setAttribute('aria-hidden', 'true');
    const fleet = quotaDomEl(doc, 'span', 'slot-capacity-fleet');
    if (cap.usedPct !== null && cap.usedPct > 0) {
      fleet.style.inlineSize = `${cap.usedPct}%`;
      fleet.dataset['tone'] = cap.tone;
    }
    const ours = quotaDomEl(doc, 'span', 'slot-capacity-ours');
    if (cap.oursPct !== null && cap.oursPct > 0) ours.style.inlineSize = `${cap.oursPct}%`;
    track.append(fleet, ours);
    capRow.append(line, sub, track);
    card.append(capRow);
  }
  const att = detail?.agentAttachments;
  if (att) {
    const aRow = quotaDomEl(doc, 'div', 'slot-agents-row');
    const summary = fmtAgentPair(att.attachedTotal, att.active10mTotal);
    const tip = [`Attached (live, 5m expiry): ${formatNumber(att.attachedTotal)}`, `Active (10m traffic): ${formatNumber(att.active10mTotal)}`];
    if (att.updatedAtMs !== null) tip.push(`Updated ${formatDate(att.updatedAtMs, { style: 'medium' })}`);
    aRow.title = tip.join(' · ');
    const line = quotaDomEl(doc, 'div', 'slot-agents-line');
    line.append(quotaDomEl(doc, 'span', 'slot-compact-lbl', 'Agents'), quotaDomEl(doc, 'span', 'slot-agents-val', summary));
    aRow.append(line);
    if (att.bySource.length > 0) {
      const chips = quotaDomEl(doc, 'div', 'slot-agents-chips');
      for (const s of att.bySource) {
        const cTip = `${s.source}: ${fmtAgentPair(s.attached, s.active10m)}`;
        const chip = makeBadge(doc, `${s.source} ${formatNumber(s.attached)}`, s.active10m > 0 ? 'accent' : 'neutral', {
          dot: s.active10m > 0,
          outline: s.attached === 0 && s.active10m === 0,
          title: cTip,
        });
        chip.setAttribute('data-part', 'slot-agent-chip');
        chip.setAttribute('data-source', s.source);
        chip.setAttribute('data-attached', String(s.attached));
        chip.setAttribute('data-active-10m', String(s.active10m));
        chip.setAttribute('aria-label', cTip);
        chips.append(chip);
      }
      aRow.append(chips);
    }
    card.append(aRow);
  }
  return card;
}

function renderTransitionsSection(
  doc: Document,
  events: readonly GuardrailTransitionEvent[],
  opts: RenderSlotGuardrailsOptions,
): HTMLElement {
  const sec = quotaDomEl(doc, 'section', 'guardrail-transitions');
  const head = quotaDomEl(doc, 'div', 'subsec-head');
  head.append(quotaDomEl(doc, 'h2', 'section-title', 'Active blocks & recent transitions'));
  if (events.length === 0) {
    head.append(quotaDomEl(doc, 'span', 'subsec-note', 'No active blocks, cooldowns, 429s, or trips in trailing 24h'));
    sec.append(head);
    return sec;
  }
  sec.dataset['impStickySection'] = '1';
  head.classList.add('imp-section-sticky-head');
  head.dataset['impStickyHead'] = '1';
  head.dataset['impStickyCollapsed'] = 'false';
  sec.append(head);
  const list = quotaDomEl(doc, 'div', 'transition-list');
  list.setAttribute('role', 'list');
  for (const ev of events) {
    const row = quotaDomEl(doc, 'div', 'transition-row');
    row.setAttribute('role', 'listitem');
    const item = quotaDomEl(doc, 'button', 'transition-item');
    item.type = 'button';
    item.dataset['kind'] = ev.kind;
    item.dataset['bucketKey'] = ev.bucketKey;
    item.append(
      makeBadge(doc, ev.badge, ev.tone, { dot: ev.tone !== 'neutral' }),
      quotaDomEl(doc, 'span', 'transition-slot', ev.slotLabel),
      quotaDomEl(doc, 'span', 'transition-summary', ev.summary),
      quotaDomEl(
          doc,
        'span',
        'transition-age',
        ev.tsMs >= opts.snapshot.nowMs
          ? 'active'
          : formatRelativeTime(ev.tsMs, { now: opts.snapshot.nowMs }),
      ),
    );
    item.addEventListener('click', () => opts.onInspectPool(ev.bucketKey, null, item));
    row.append(item);
    list.append(row);
  }
  sec.append(list);
  return sec;
}

/** Result of `slotGuardrailsSignature`, separating structural DOM state from ticking slot ages. */
export interface SlotGuardrailsSignature {
  /** Data-level fingerprint of all rendered slot-panel DOM except ticking `slot-compact-age` text. */
  readonly sig: string;
  /** Per-slot `[bucketKey, ageText]` pairs in rendered `sortSharedSlotBuckets` order. */
  readonly ages: ReadonlyArray<readonly [string, string]>;
}

/**
 * Computes a zero-DOM, zero-`JSON.stringify` fingerprint matching every rendered field of
 * `renderSlotGuardrailsPanel`. Ticking `slot-compact-age` text is returned separately (with its
 * presence recorded in `sig`) so callers can patch age labels in place via
 * `patchSlotGuardrailsAges` without rebuilding slot cards or recreating `<imp-tabs>`.
 */
export function slotGuardrailsSignature(
  snapshot: QuotaSnapshot,
  buckets: readonly ProjectedBucket[],
  window: QuotaWindowId,
): SlotGuardrailsSignature {
  const slots = sortSharedSlotBuckets(buckets);
  if (slots.length === 0) return { sig: `${window}\0empty`, ages: [] };

  const entries = slots.map((bucket) => {
    const evals = evaluateSlotMetrics(bucket, window);
    const liveEvals = window === '5m' ? evals : evaluateSlotMetrics(bucket, '5m');
    const enf = summarizeGuardrailEnforcement(bucket, liveEvals);
    return { bucket, evals, enf };
  });

  let limiting: { readonly bucketKey: string; readonly metricKey: string; readonly pct: number } | null = null;
  for (const { bucket, evals } of entries) {
    if (bucket.isStale) continue;
    for (const ev of evals) {
      if (ev.pctOfLevel === null || ev.state === 'unavailable' || ev.state === 'stale') continue;
      if (!limiting || ev.pctOfLevel > limiting.pct) {
        limiting = { bucketKey: bucket.bucketKey, metricKey: ev.key, pct: ev.pctOfLevel };
      }
    }
  }

  const range = resolveSlotWindowRange(slots, window);
  const rangeText = range ? formatSlotWindowRange(range.startMs, range.endMs) : null;
  const hasFloor = rangeText ? entries.some((e) => e.evals.some((ev) => ev.floorDominates)) : false;
  const parts: string[] = [
    `${window}\x01${rangeText ? `${rangeText.label}\x02${rangeText.title}\x02${hasFloor ? 1 : 0}` : ''}\x01${limiting ? `${limiting.bucketKey}\x02${limiting.metricKey}` : ''}`,
  ];
  const ages: Array<readonly [string, string]> = [];

  for (const { bucket, evals, enf } of entries) {
    const ep = bucket.slotDetail?.endpointDisplay || bucket.slotDetail?.endpoint || '';
    const peak = pickPeakEval(evals);
    const hasPeak = peak !== null && peak.pctOfLevel !== null;
    const isHardEnf = enf.state === 'blocked' || enf.state === 'throttled';
    const staleBadgeTitle = !isHardEnf && !hasPeak && bucket.isStale ? bucket.freshnessText : '';
    const ageText = bucket.freshnessText && bucket.freshnessText !== MISSING_VALUE ? bucket.freshnessText : '';
    ages.push([bucket.bucketKey, ageText]);
    const peakSig = hasPeak
      ? `${peak.key}\x02${peak.pctOfLevelText}\x02${peak.shortLabel}\x02${peak.label}\x02${peak.tone}\x02${peak.shareText}\x02${peak.levelText}`
      : '';
    const sd = bucket.slotDetail;
    const cap = resolveSlotCapacity(bucket, window);
    const att = sd?.agentAttachments;
    parts.push(
      `S\x01${bucket.bucketKey}\x01${bucket.displayName}\x01${bucket.isStale ? 1 : 0}\x01${ep}\x01${enf.state}\x01${enf.label}\x01${enf.detail}\x01${enf.allowedLevelText}\x01${enf.sourceLabel}\x01${peakSig}\x01${staleBadgeTitle}\x01${bucket.guardrail?.endpointOverloaded ? 1 : 0}\x01${bucket.poolOverloadIdle ? 1 : 0}\x01${ageText ? 1 : 0}\x01${sd?.backingModel ?? ''}\x01${sd?.backingModelDetail ?? ''}\x01${sd?.backingHardware ?? ''}\x01${sd?.backingHardwareDetail ?? ''}\x01${cap ? `${cap.countsText}\x02${cap.pctText}\x02${cap.usedPct ?? ''}\x02${cap.oursPct ?? ''}\x02${cap.tone}\x02${cap.tooltip}` : ''}\x01${att ? `${att.attachedTotal}\x02${att.active10mTotal}\x02${att.updatedAtMs ?? ''}\x02${att.bySource.map((s) => `${s.source}:${s.attached}:${s.active10m}`).join('\x03')}` : ''}`,
    );
    for (const ev of evals) {
      const barPct = ev.pctOfLevel !== null && ev.pctOfLevel > 0 ? Math.min(100, Math.max(0, ev.pctOfLevel)) : '';
      parts.push(
        `M\x01${ev.key}\x01${ev.state}\x01${ev.tone}\x01${ev.label}\x01${ev.shortLabel}\x01${ev.unit}\x01${ev.poolRate !== null ? formatCompactRate(ev.poolRate) : ''}\x01${ev.effectiveCeiling !== null ? formatCompactRate(ev.effectiveCeiling) : ''}\x01${ev.floorDominates ? 1 : 0}\x01${ev.levelText}\x01${ev.mineRate !== null ? formatCompactRate(ev.mineRate) : ''}\x01${ev.pctOfLevel !== null ? `1:${ev.pctOfLevelText}` : '0'}\x01${barPct}`,
      );
    }
  }

  const transitions = collectGuardrailTransitions(slots, snapshot.usage, snapshot.nowMs, 4);
  if (transitions.some((t) => t.kind === 'blocked' || t.kind === 'throttled' || t.kind === 'cooldown')) {
    for (const ev of transitions) {
      const age = ev.tsMs >= snapshot.nowMs ? 'active' : formatRelativeTime(ev.tsMs, { now: snapshot.nowMs });
      parts.push(`T\x01${ev.kind}\x01${ev.bucketKey}\x01${ev.badge}\x01${ev.tone}\x01${ev.slotLabel}\x01${ev.summary}\x01${age}`);
    }
  }
  return { sig: parts.join('\n'), ages };
}

/** Updates rendered `slot-compact-age` labels in place when `slotGuardrailsSignature.sig` matches. */
export function patchSlotGuardrailsAges(
  root: ParentNode,
  ages: ReadonlyArray<readonly [string, string]>,
): void {
  const cards = root.querySelectorAll<HTMLElement>('[data-part="slot-card"]');
  for (let i = 0; i < cards.length && i < ages.length; i += 1) {
    const [bucketKey, ageText] = ages[i]!;
    const card = cards[i]!;
    if (!ageText || card.dataset['bucketKey'] !== bucketKey) continue;
    const ageEl = card.querySelector<HTMLElement>('[data-part="slot-compact-age"]');
    if (!ageEl || ageEl.textContent === ageText) continue;
    ageEl.textContent = ageText;
    ageEl.title = `Updated ${ageText}`;
  }
}


export interface QuotaNavigateDetail {
  readonly url: string;
  readonly view: 'quota' | 'agents' | 'settings';
  readonly params: Readonly<Record<string, string>>;
  readonly pool?: string;
  readonly model?: string;
  readonly replace?: boolean;
}

export function buildQuotaViewUrl(params?: Readonly<Record<string, string | undefined>>): string {
  const sp = new URLSearchParams();
  sp.set('view', 'quota');
  if (params) {
    for (const [k, v] of Object.entries(params)) {
      if (k !== 'view' && typeof v === 'string' && v.length > 0) sp.set(k, v);
    }
  }
  return `?${sp.toString()}`;
}

export interface QuotaRefreshDetail {
  readonly source: 'pill' | 'view' | 'drawer';
}

export const QUOTA_OFFLINE_MSG = 'Unavailable offline';

export function pluginDial(b: ProjectedBucket, pill: QuotaPillState): ProjectedBucket['dial'] {
  return (
    pill.dialMode === 'plugin' &&
    b.dial !== null &&
    pill.dialSource !== null &&
    b.dial.source.toLowerCase() === pill.dialSource.toLowerCase()
  ) ? b.dial : null;
}

export function statusBadge(b: ProjectedBucket, pill: QuotaPillState): readonly [string, QuotaTone] {
  const d = pluginDial(b, pill);
  if (d) {
    if (d.state === 'blocked' || b.circuitRemainingMs !== null || (b.health === 'blocked' && d.isFresh)) {
      return ['Blocked', 'danger'];
    }
    if (d.proximityPct !== null) return [d.pctText, d.tone];
    return d.state === 'stale' ? ['Stale', 'warn'] : [MISSING_VALUE, 'neutral'];
  }
  const h = b.health, cp = b.capProximityPct;
  if (h === 'blocked' || b.maxMetric5m?.state === 'blocked') return ['Blocked', 'danger'];
  if (h === 'exhausted') return ['Exhausted', 'danger'];
  if (cp !== null) {
    const tone: QuotaTone = b.severity === 'danger' || cp >= DEFAULT_DIAL_DANGER_PCT
      ? 'danger'
      : b.severity === 'warn' || cp >= DEFAULT_DIAL_WARN_PCT ? 'warn' : 'ok';
    return [formatCompactPct(cp), tone];
  }
  if (h === 'danger') return ['Critical', 'danger'];
  if (h === 'warn') return ['Low', 'warn'];
  if (h === 'stale') return [b.windowExpired ? 'Reset passed' : 'Stale', 'warn'];
  return [h === 'unmetered' ? 'Unmetered' : MISSING_VALUE, 'neutral'];
}

function compactMetricLabel(label: string, pair: string | null | undefined): string {
  if (!pair) return label;
  const sp = label.lastIndexOf(' ');
  if (sp <= 0) return label;
  return pair.endsWith(label.slice(sp)) ? label.slice(0, sp) : label;
}

function popoverRowSubtitle(b: ProjectedBucket, pill: QuotaPillState): string {
  const d = pluginDial(b, pill);
  if (d) {
    if (d.state === 'stale') return d.summaryText.replace(`${MISSING_VALUE} · `, '');
    if (d.state === 'unknown') return 'No usage reported';
    const parts: string[] = [];
    if (d.label) parts.push(compactMetricLabel(d.label, d.usagePairText));
    if (d.usagePairText) parts.push(d.usagePairText);
    else if (d.state === 'blocked') parts.push(d.summaryText);
    if (d.window && d.window !== pill.windowLabel) parts.push(d.window);
    return parts.join(' · ') || d.summaryText;
  }
  if (b.constraints.some((c) => c.kind === 'rolling_budget') && b.capProximityPct !== null) {
    const parts: string[] = [];
    if (b.capUsagePairText) parts.push(b.capUsagePairText);
    if (b.resetInMs !== null) parts.push(`resets ${formatShortDuration(b.resetInMs)}`);
    else if (b.window && b.window !== pill.windowLabel) parts.push(b.window);
    return parts.join(' · ') || b.reasonText;
  }
  if (b.maxMetric5m !== null && (b.capWindowLabel === null || b.capWindowLabel === '5m')) {
    const m = b.maxMetric5m;
    const base =
      m.state !== 'blocked' && m.rawPairText
        ? `${compactMetricLabel(m.label, m.rawPairText)} · ${m.rawPairText}`
        : `${m.label} · ${m.levelText}`;
    if (b.circuitRemainingMs !== null || b.guardrail?.wouldTrigger) {
      return `${b.reasonText} · ${base}`;
    }
    return base;
  }
  if (b.capMetricLabel && b.capUsagePairText) {
    const lbl = compactMetricLabel(b.capMetricLabel, b.capUsagePairText);
    return b.capWindowLabel && b.capWindowLabel !== pill.windowLabel
      ? `${lbl} · ${b.capUsagePairText} · ${b.capWindowLabel}`
      : `${lbl} · ${b.capUsagePairText}`;
  }
  if (b.capUsagePairText) return b.capUsagePairText;
  if (b.hasStale5m) return `Stale · ${b.freshnessText}`;
  return b.reasonText;
}

export interface QuotaAuxViewRow {
  readonly key: string;
  readonly label: string;
  readonly subtitle?: string;
  readonly badge: string;
  readonly tone: QuotaTone;
  readonly meterPct?: number | null;
  readonly params: Readonly<Record<string, string>>;
}

export interface QuotaAuxViewSnapshot {
  readonly state: 'ready' | 'loading' | 'empty' | 'offline';
  readonly title: string;
  readonly badge?: string;
  readonly badgeTone?: QuotaTone;
  readonly kpi?: string;
  readonly kpiTone?: 'ok' | 'warn' | 'danger';
  readonly sub?: string;
  readonly rows?: readonly QuotaAuxViewRow[];
  readonly totalRows?: number;
  readonly emptyText?: string;
  readonly actionLabel: string;
}

function pillHeaderBadge(p: QuotaPillState): readonly [string, QuotaTone] | null {
  const pct = p.capProximityPct !== null && p.health !== 'blocked' ? formatCompactPct(p.capProximityPct) : null;
  if (p.severity === 'danger') {
    return [
      p.health === 'blocked' ? 'Blocked' : p.health === 'exhausted' ? 'Exhausted' : pct ? `${pct} · Critical` : 'Critical',
      'danger',
    ];
  }
  if (p.severity === 'warn') return [pct ? `${pct} · High` : 'Low', 'warn'];
  if (p.severity === 'stale') return ['Stale', 'neutral'];
  if (p.health === 'unmetered') return ['Unmetered', 'neutral'];
  if (pct !== null) return [pct, 'ok'];
  if (p.hasStale) return ['Stale', 'neutral'];
  return p.totalBuckets > 0 ? [MISSING_VALUE, 'neutral'] : null;
}

function bucketMeterPct(b: ProjectedBucket, p: QuotaPillState): number | null {
  if (b.isUnmetered) return null;
  const pd = pluginDial(b, p);
  return pd ? pd.proximityPct : b.capProximityPct ?? (b.remainingPct !== null && !b.windowExpired ? Math.max(0, 100 - b.remainingPct) : null);
}

const quotaTitle = (p: QuotaPillState): string => (p.windowLabel ? `Quota · ${p.windowLabel}` : 'Quota');

const quotaEmptyText = (p: QuotaPillState): string =>
  p.dialMode === 'plugin' && p.dialSource
    ? `No active pools reported for ${p.dialSource}.`
    : 'No model quota pools configured yet.';

/** Projects a `QuotaSnapshot` into a `<= 5`-row auxiliary view aligned with `models.quota_pill`. */
export function buildQuotaAuxSnapshot(
  snap: QuotaSnapshot | null,
  opts?: { readonly offline?: boolean },
): QuotaAuxViewSnapshot {
  const off = !!opts?.offline, actionLabel = 'Open Quota';
  if (!snap) {
    return { state: off ? 'offline' : 'loading', title: 'Quota', emptyText: off ? 'Quota unavailable offline.' : 'Loading quota…', actionLabel };
  }
  const p = snap.pill, hb = pillHeaderBadge(p), t = p.tone;
  const rows: QuotaAuxViewRow[] = p.popoverBuckets.slice(0, 5).map((b) => {
    const s = popoverRowSubtitle(b, p), [badge, tone] = statusBadge(b, p);
    return {
      key: b.bucketKey, label: b.displayName, ...(s ? { subtitle: s } : {}),
      badge, tone,
      meterPct: bucketMeterPct(b, p),
      params: b.scopeCategory === 'shared-slot' ? { tab: 'slots', focus: b.bucketKey } : { tab: 'slots' },
    };
  });
  return {
    state: rows.length ? 'ready' : 'empty',
    title: quotaTitle(p),
    ...(hb ? { badge: hb[0], badgeTone: off && hb[1] === 'ok' ? 'neutral' : hb[1] } : off ? { badge: 'Offline', badgeTone: 'neutral' } : {}),
    kpi: p.headlineText || MISSING_VALUE,
    ...(t === 'ok' || t === 'warn' || t === 'danger' ? { kpiTone: t } : {}),
    ...(p.subheadlineText ? { sub: p.subheadlineText } : {}),
    rows, totalRows: p.totalBuckets, emptyText: quotaEmptyText(p), actionLabel,
  };
}


export interface ModelSetDefaultDetail {
  readonly modelId: string;
  readonly previousModelId: string | null;
}

const WIN_META: readonly { readonly key: QuotaWindowKey; readonly label: string }[] = [
  { key: 'w5m', label: '5m' },
  { key: 'w1h', label: '1h' },
  { key: 'w6h', label: '6h' },
  { key: 'w24h', label: '24h' },
  { key: 'w7d', label: '7d' },
  { key: 'peak_hour', label: 'Peak 1h' },
];

function formatMetric5mCardDetail(m: ProjectedMetric5m): string {
  if (m.state === 'stale') return m.summaryText;
  if (m.state === 'unknown') return `${MISSING_VALUE} · not reported in last 5m`;
  const parts: string[] = [];
  if (m.rawPairText) {
    parts.push(m.shareLimit !== null ? `${m.rawPairText} level` : m.rawPairText);
  } else if (m.shareLimit !== null) {
    parts.push(`${formatCompactPct(m.shareLimit * 100)} level`);
  }
  const unit = m.unit && m.unit !== '%' ? m.unit : null;
  const isRate = unit !== null && unit.includes('/');
  const fmtAmt = (v: number): string =>
    isRate ? formatRate(v, { unit: unit! }) : unit ? `${formatSI(v)} ${unit}` : formatSI(v);
  if (m.usage !== null && unit !== null) parts.push(`You ${fmtAmt(m.usage)}`);
  if (m.level !== null && unit !== null) {
    const floorNote =
      m.minFloor !== null && m.minFloor > 0
        ? ` (floor ${fmtAmt(m.minFloor)})`
        : '';
    parts.push(`Cap ${fmtAmt(m.level)}${floorNote}`);
  }
  if (m.pool !== null && unit !== null) parts.push(`Pool ${fmtAmt(m.pool)}`);
  return parts.join(' · ') || m.summaryText;
}


const mkBadge = (
  doc: Document,
  text: string,
  opts: { readonly size?: string; readonly tone?: string; readonly variant?: string; readonly dot?: boolean } = {},
): ImpBadge => {
  const b = doc.createElement('imp-badge') as ImpBadge;
  if (opts.size) b.setAttribute('size', opts.size);
  if (opts.tone) b.setAttribute('tone', opts.tone);
  if (opts.variant) b.setAttribute('variant', opts.variant);
  if (opts.dot) b.setAttribute('dot', '');
  b.textContent = text;
  return b;
};

const mkMeter = (
  doc: Document,
  value: number,
  label: string,
  opts: { readonly tone?: 'ok' | 'warn' | 'danger'; readonly thresholds?: boolean } = {},
): ImpMeter => {
  const m = doc.createElement('imp-meter') as ImpMeter;
  m.min = 0;
  m.max = 100;
  m.value = Math.min(100, Math.max(0, value));
  if (opts.tone) m.tone = opts.tone;
  if (opts.thresholds) {
    m.warnAt = USAGE_5M_WARN_PCT;
    m.dangerAt = USAGE_5M_DANGER_PCT;
  }
  m.label = label;
  return m;
};

const quotaMkIcon = (doc: Document, name: string): HTMLElement => {
  const ic = doc.createElement('imp-icon');
  ic.setAttribute('name', name);
  ic.setAttribute('size', 'sm');
  return ic;
};

const mkSec = (doc: Document, heading: string, attrs?: Readonly<Record<string, string>>): HTMLElement => {
  const s = quotaDomEl(doc, 'section', 'section');
  s.dataset['impStickySection'] = '1';
  if (attrs) for (const [k, v] of Object.entries(attrs)) s.setAttribute(k, v);
  const h = quotaDomEl(doc, 'h3', 'section-title', heading);
  h.classList.add('imp-section-sticky-head');
  h.dataset['impStickyHead'] = '1';
  h.dataset['impStickyCollapsed'] = 'false';
  s.append(h);
  return s;
};

const QUOTA_MODEL_ARG_SCHEMA = Object.freeze({
  type: 'object' as const,
  additionalProperties: false,
  required: ['model'],
  properties: { model: { type: 'string' as const } },
});

const quotaMkErr = (msg: string, code: string): Error => Object.assign(new Error(msg), { code });

function buildMetrics5mList(doc: Document, bucket: ProjectedBucket): HTMLDivElement {
  const dimList = quotaDomEl(doc, 'div', 'dim-list');
  const peakId = bucket.maxMetric5m?.id ?? null;
  for (const m of bucket.metrics5m) {
    const card = quotaDomEl(doc, 'div', 'dim-card');
    card.dataset['dim'] = m.id;
    card.dataset['state'] = m.state;
    card.dataset['tone'] = m.tone;
    if (peakId === m.id && m.pctOfLevel !== null) card.dataset['peak'] = '';
    const top = quotaDomEl(doc, 'div', 'dim-top');
    top.append(
      quotaDomEl(doc, 'span', 'dim-label', m.label),
      quotaDomEl(
          doc,
        'span',
        'dim-prox',
        m.state === 'blocked'
          ? 'Blocked'
          : m.pctOfLevel !== null
            ? `${m.pctText} of ${m.levelText}`
            : MISSING_VALUE,
      ),
    );
    card.append(top);
    if (m.pctOfLevel !== null) {
      card.append(mkMeter(doc, m.pctOfLevel, `${m.label} 5m usage of level`, { thresholds: true }));
    }
    card.append(quotaDomEl(doc, 'div', 'dim-detail', formatMetric5mCardDetail(m)));
    dimList.append(card);
  }
  return dimList;
}

const HEALTH_TITLES: Readonly<Record<string, string>> = {
  blocked: 'Blocked',
  exhausted: 'Exhausted',
  danger: 'Critical',
  warn: 'Low',
  unmetered: 'Unmetered',
};

function healthTitle(b: ProjectedBucket): string {
  if (b.health === 'stale') return b.windowExpired ? 'Reset passed' : 'Stale';
  return HEALTH_TITLES[b.health] ?? 'Healthy';
}

function kvRow(doc: Document, label: string, value: string, hint?: string): HTMLDivElement {
  const row = quotaDomEl(doc, 'div', 'kv-row');
  const dd = quotaDomEl(doc, 'dd', undefined, value);
  if (hint) {
    dd.title = hint;
    dd.setAttribute('aria-label', `${value === MISSING_VALUE ? 'Not available' : value} — ${hint}`);
  }
  row.append(quotaDomEl(doc, 'dt', undefined, label), dd);
  return row;
}



export interface QuotaDrawerRenderHost {
  readonly doc: Document;
  readonly header: HTMLElement;
  readonly body: HTMLElement;
  readonly scrollEl: HTMLElement | null;
  readonly bucket: ProjectedBucket | null;
  readonly snap: QuotaSnapshot | null;
  readonly focusedModelId: string | null;
  readonly readOnly: boolean;
  readonly offline: boolean;
  readonly metricWin: QuotaWindowId | null;
  readonly dim: SlotPlotDimKey;
  setMetricWin(w: QuotaWindowId): void;
  setDim(d: SlotPlotDimKey): void;
  rerender(): void;
  onNavigate(detail: QuotaNavigateDetail): void;
  onSetDefault(detail: ModelSetDefaultDetail): void;
}

function buildDrawerWindowTabs(
  doc: Document,
  bucket: ProjectedBucket,
  active: QuotaWindowId,
  onChange: (w: QuotaWindowId) => void,
): ImpTabs | null {
    const wr = bucket.slotDetail?.windowsRich;
    const gw = bucket.guardrail?.windows;
    const avail: Array<{ readonly id: QuotaWindowId; readonly label: string }> = [];
    if (bucket.metrics5m.length > 0 || wr?.w5m || gw?.w5m || bucket.guardrail) avail.push({ id: '5m', label: '5m' });
    if (wr?.w1h || gw?.w1h || (bucket.slotDetail?.series5m.length ?? 0) > 0) avail.push({ id: '1h', label: '1h' });
    if (wr?.w24h || gw?.w24h || (bucket.slotDetail?.series5m.length ?? 0) > 0) avail.push({ id: '24h', label: '24h' });
    if (wr?.w7d || gw?.w7d) avail.push({ id: '7d', label: '7d' });
    if (avail.length <= 1) return null;
    const tabs = doc.createElement('imp-tabs') as ImpTabs;
    tabs.variant = 'pill';
    tabs.tabs = avail;
    tabs.value = avail.some((t) => t.id === active) ? active : avail[0]!.id;
    tabs.setAttribute('data-part', 'drawer-window-tabs');
    tabs.setAttribute('aria-label', 'Drawer metric window');
    tabs.addEventListener('imp-change', (ev) => {
      onChange((ev as CustomEvent<TabsChangeDetail>).detail.value as QuotaWindowId);
    });
    return tabs;
  }

function renderDrawerModelCard(
  host: QuotaDrawerRenderHost,
  m: ProjectedModel,
  currentDefault: string | null,
): HTMLDivElement {
  const { doc } = host;
    const card = quotaDomEl(doc, 'div', 'model-card');
    card.dataset['modelId'] = m.id;
    if (host.focusedModelId === m.id) card.setAttribute('data-highlighted', '');

    const info = quotaDomEl(doc, 'div', 'model-info');
    const top = quotaDomEl(doc, 'div', 'model-top');
    top.append(quotaDomEl(doc, 'span', 'model-name', m.displayName));

    if (m.isDefault) top.append(mkBadge(doc, 'Default', { size: 'sm', tone: 'accent' }));
    else if (m.isFallback) top.append(mkBadge(doc, 'Fallback', { size: 'sm', tone: 'neutral' }));
    if (m.inCooldown) {
      top.append(
        mkBadge(doc, m.cooldownRemainingMs !== null ? `Cooldown ${formatShortDuration(m.cooldownRemainingMs)}` : 'Cooldown', {
          size: 'sm',
          tone: 'danger',
          dot: true,
        }),
      );
    } else if (!m.available) {
      top.append(mkBadge(doc, 'Unavailable', { size: 'sm', tone: 'neutral' }));
    }

    const metaParts: string[] = [];
    if (m.maxTokens !== null && m.maxTokens > 0) metaParts.push(`${formatSI(m.maxTokens)} ctx`);
    if (m.costShorthand) metaParts.push(m.costShorthand);
    if (m.activeAgents > 0) metaParts.push(`${formatNumber(m.activeAgents)} active`);
    if (m.requestsWindow > 0) metaParts.push(`${formatSI(m.requestsWindow)} req`);
    if (m.tokensWindow > 0) metaParts.push(`${formatSI(m.tokensWindow)} tok`);
    if (m.cacheHitPct !== null) metaParts.push(`${formatPercent(m.cacheHitPct / 100, { maxDecimals: 0 })} cached`);

    info.append(top, quotaDomEl(doc, 'code', 'model-id', m.id));
    if (metaParts.length > 0) info.append(quotaDomEl(doc, 'span', 'model-meta', metaParts.join(' · ')));

    const actions = quotaDomEl(doc, 'div', 'model-actions');
    const agentsQuery = `model:${m.id}`;
    const agentsUrl = `?view=agents&q=${encodeURIComponent(agentsQuery)}`;
    const agentsBtn = doc.createElement('imp-button') as ImpButton;
    agentsBtn.variant = 'ghost';
    agentsBtn.size = 'sm';
    agentsBtn.setAttribute('data-part', 'agents-link');
    agentsBtn.dataset['href'] = agentsUrl;
    agentsBtn.textContent = m.activeAgents > 0 ? `Agents (${formatNumber(m.activeAgents)})` : 'Agents';
    agentsBtn.setAttribute('aria-label', `View agents using ${m.displayName}`);
    agentsBtn.addEventListener('click', () => {
      host.onNavigate( {
        url: agentsUrl,
        view: 'agents',
        params: Object.freeze({ view: 'agents', q: agentsQuery }),
        model: m.id,
      });
    });
    actions.append(agentsBtn);

    if (!host.readOnly) {
      const btn = doc.createElement('imp-button') as ImpButton;
      btn.variant = m.isDefault ? 'ghost' : 'outline';
      btn.size = 'sm';
      btn.setAttribute('data-part', 'set-default');
      const off = host.offline;
      btn.disabled = m.isDefault || !m.available || off;
      if (off && !m.isDefault) btn.title = 'Unavailable offline';
      btn.textContent = m.isDefault ? 'Active' : 'Use default';
      btn.setAttribute(
        'aria-label',
        m.isDefault
          ? `${m.displayName} is the default model`
          : `Set ${m.displayName} as default model${off ? ' (Unavailable offline)' : ''}`,
      );
      btn.addEventListener('click', () => {
        if (m.isDefault || !m.available || host.readOnly || host.offline) return;
        host.onSetDefault( {
          modelId: m.id,
          previousModelId: currentDefault,
        });
      });
      actions.append(btn);
    }

    card.append(info, actions);
    return card;
  }

export function renderQuotaDrawerBody(host: QuotaDrawerRenderHost): void {
  const { doc, header, body, bucket, snap } = host;
  const savedScrollTop = host.scrollEl?.scrollTop ?? 0;
    if (!bucket || !snap) {
      header.replaceChildren();
      body.replaceChildren();
      return;
    }

    // Header: Pool title + status/scope badges + provider/window subline.
    const titleRow = quotaDomEl(doc, 'div', 'title-row');
    titleRow.append(
      quotaDomEl(doc, 'h2', 'title', bucket.displayName),
      mkBadge(doc, healthTitle(bucket), { tone: bucket.tone, dot: true }),
      mkBadge(doc, bucket.scopeLabel, { tone: 'neutral', variant: 'outline' }),
    );
    const subParts = [bucket.provider, bucket.surface, bucket.window, bucket.bucketKey].filter(Boolean);
    header.replaceChildren(titleRow, quotaDomEl(doc, 'p', 'subtitle', [...new Set(subParts)].join(' · ')));

    const sections: HTMLElement[] = [];

    // 1. Summary status & limits.
    const summarySec = mkSec(doc, 'Quota & telemetry');
    if (bucket.remainingPct !== null && !bucket.windowExpired && !bucket.isUnmetered) {
      summarySec.append(
        mkMeter(doc, bucket.remainingPct, `${bucket.displayName} remaining`, {
          tone: bucket.severity === 'danger' ? 'danger' : bucket.severity === 'warn' ? 'warn' : 'ok',
        }),
      );
    }

    const dl = quotaDomEl(doc, 'dl', 'kv-grid');
    if (!bucket.isUnmetered) {
      const max5mVal =
        bucket.maxMetric5m !== null
          ? `${bucket.maxMetric5m.summaryText} · ${bucket.maxMetric5m.label}`
          : bucket.hasStale5m
            ? `${MISSING_VALUE} (stale · >5m old)`
            : MISSING_VALUE;
      dl.append(kvRow(doc, 'Max 5m / level', max5mVal));
    }
    if (bucket.isUnmetered || bucket.remainingPct !== null || bucket.windowExpired || bucket.maxMetric5m === null) {
      dl.append(kvRow(doc, 'Remaining', bucket.remainingText));
    }
    if (!bucket.isUnmetered) {
      dl.append(kvRow(doc, 'Reset', bucket.resetText, bucket.resetExactText || undefined));
    }
    if (bucket.burnPctPerHr !== null) {
      dl.append(
        kvRow(
          doc,
          'Burn rate (1h)',
          `-${formatNumber(bucket.burnPctPerHr, { maxDecimals: 1 })}%/h${
            bucket.etaHrs !== null ? ` (~${formatShortDuration(bucket.etaHrs * 3_600_000)} to 0%)` : ''
          }`,
        ),
      );
    }
    if (bucket.circuitRemainingMs !== null) {
      dl.append(kvRow(doc, 'Cooldown', `Circuit open · ${formatShortDuration(bucket.circuitRemainingMs)}`));
    }
    if (bucket.rpmLimit !== null) dl.append(kvRow(doc, 'RPM ceiling', formatSI(bucket.rpmLimit)));
    if (bucket.tpmLimit !== null) dl.append(kvRow(doc, 'TPM ceiling', formatSI(bucket.tpmLimit)));
    if (bucket.utilizationPct15m !== null) {
      dl.append(kvRow(doc, '15m utilization', formatPercent(bucket.utilizationPct15m / 100, { decimals: 1 })));
    }
    dl.append(
      kvRow(
        doc,
        'User-quota 429s (1h)',
        bucket.errors429Text,
        bucket.errors429Tracked ? undefined : UNTRACKED_429_HINT,
      ),
    );
    if (bucket.capacity429Pct1h !== null) {
      dl.append(
        kvRow(
          doc,
          'Endpoint capacity 429s (1h)',
          formatPercent(bucket.capacity429Pct1h / 100, { decimals: 1 }),
          'Shared endpoint saturation, separate from user-quota 429s',
        ),
      );
    }
    dl.append(kvRow(doc, 'Freshness', bucket.freshnessText, `Stale after ${formatShortDuration(bucket.staleAfterMs)}`));
    summarySec.append(dl);
    sections.push(summarySec);

    // 1b. Compositional constraints stack (every constraint on the profile rendered honestly).
    if (bucket.constraintRows.length > 0) {
      const cSec = mkSec(
        doc,
        bucket.constraintRows.length === 1 ? 'Constraint' : `Constraints (${formatNumber(bucket.constraintRows.length)})`,
        { 'data-constraint-stack': String(bucket.constraintRows.length) },
      );
      for (const cr of bucket.constraintRows) {
        const card = quotaDomEl(doc, 'div', 'constraint-card');
        card.setAttribute('data-constraint-kind', cr.kind);
        card.setAttribute('data-constraint-id', cr.id);
        if (cr.unavailableReason !== null) card.setAttribute('data-unavailable-reason', cr.unavailableReason);
        if (cr.isDerived) card.setAttribute('data-derived', 'true');

        const head = quotaDomEl(doc, 'div', 'flag-strip');
        head.append(
          quotaDomEl(doc, 'strong', undefined, cr.label),
          mkBadge(doc, cr.kindLabel, { size: 'sm', variant: 'outline' }),
          mkBadge(doc, cr.primaryText, { size: 'sm', tone: cr.tone }),
        );
        if (cr.isDerived && cr.derivedLabel) {
          head.append(mkBadge(doc, `Derived · ${cr.derivedLabel}`, { size: 'sm', variant: 'outline' }));
        }
        card.append(head);

        if (cr.gaugeFraction !== null && cr.kind !== 'unmetered') {
          card.append(
            mkMeter(
              doc,
              cr.remainingPct !== null && (cr.kind === 'rolling_budget' || cr.kind === 'credit_balance')
                ? cr.remainingPct
                : cr.gaugeFraction * 100,
              cr.label,
              { tone: cr.tone === 'neutral' ? 'ok' : cr.tone },
            ),
          );
        }

        const metaBits = [cr.secondaryText, cr.resetText, cr.burnText, cr.etaText].filter(
          (s): s is string => s !== null && s.length > 0,
        );
        if (metaBits.length > 0) card.append(quotaDomEl(doc, 'p', 'subtitle', metaBits.join(' · ')));

        if (cr.subRows.length > 0) {
          const subDl = quotaDomEl(doc, 'dl', 'kv-grid');
          for (const sr of cr.subRows) {
            const tri =
              sr.localText !== undefined && sr.accountText !== undefined && sr.poolText !== undefined
                ? `Local ${sr.localText} · Account ${sr.accountText} · Pool ${sr.poolText}`
                : null;
            subDl.append(kvRow(doc, sr.label, sr.valueText, [tri, sr.detailText].filter(Boolean).join(' · ') || undefined));
          }
          card.append(subDl);
        }
        cSec.append(card);
      }
      sections.push(cSec);
    }

    // 2. Shared-slot guardrail inspector (strictly capability-driven when guardrail exists).
    if (bucket.guardrail) {
      const g = bucket.guardrail;
      const gSec = mkSec(doc, 'Shared-slot guardrail', { 'data-guardrail-slot': g.slotId });
      const flags = quotaDomEl(doc, 'div', 'flag-strip');
      const addFlag = (text: string, tone: 'neutral' | 'ok' | 'warn' | 'danger'): void => {
        flags.append(mkBadge(doc, text, { size: 'sm', tone, dot: tone !== 'neutral' }));
      };
      const enf = summarizeGuardrailEnforcement(bucket);
      const sd = bucket.slotDetail;
      addFlag(g.wouldTrigger ? 'Would trigger' : enf.state === 'ok' ? 'Within guardrail' : enf.label, g.wouldTrigger ? 'danger' : enf.tone);
      addFlag(
        g.endpointOverloaded ? (bucket.poolOverloadIdle ? 'Pool overloaded (0% yours)' : 'Pool overloaded') : 'Pool nominal',
        g.endpointOverloaded ? (bucket.poolOverloadIdle ? 'neutral' : 'warn') : 'neutral',
      );
      addFlag(g.volumeFloorMet ? 'Volume floor met' : 'Below volume floor', 'neutral');
      if (g.requireOverload) addFlag('Triggers on overload only', 'neutral');
      if (g.clampHours != null && g.clampHours > 0) addFlag(`Clamp ${formatNumber(g.clampHours, { maxDecimals: 1 })}h`, 'warn');
      if (enf.sourceStatus !== 'available') addFlag(`Source: ${enf.sourceLabel}`, enf.sourceTone);
      if (bucket.isStale) addFlag('Stale', 'warn');
      gSec.append(flags);

      if (sd?.statusDetail && enf.sourceStatus !== 'available') gSec.append(quotaDomEl(doc, 'p', 'subtitle', sd.statusDetail));

      const all5mStale = bucket.metrics5m.length > 0 && bucket.metrics5m.every((m) => m.state === 'stale');
      const hasSnapWinData =
        snap.windowId !== '5m' &&
        evaluateSlotMetrics(bucket, snap.windowId).some((ev) => ev.mineRate !== null || ev.poolRate !== null);
      const activeMetricWin: QuotaWindowId =
        host.metricWin ?? (bucket.metrics5m.length > 0 && !(all5mStale && hasSnapWinData) ? '5m' : snap.windowId);
      const mWrap = quotaDomEl(doc, 'div', 'metrics-subsec');
      mWrap.dataset['impStickySection'] = '1';
      const mHead = quotaDomEl(doc, 'div', 'plot-head');
      mHead.classList.add('imp-section-sticky-head');
      mHead.dataset['impStickyHead'] = '1';
      mHead.dataset['impStickyCollapsed'] = 'false';
      mHead.append(
        quotaDomEl(doc, 'h3', 'section-title', activeMetricWin === '5m' ? 'Metrics vs ceiling (5m)' : `Metrics vs ceiling (${activeMetricWin} avg)`),
      );
      const wTabs = buildDrawerWindowTabs(doc, bucket, activeMetricWin, (w) => { host.setMetricWin(w); host.rerender(); });
      if (wTabs) mHead.append(wTabs);
      if (activeMetricWin === '5m' && bucket.metrics5m.length > 0) {
        mWrap.append(mHead, buildMetrics5mList(doc, bucket));
        gSec.append(mWrap);
      } else {
        const list = quotaDomEl(doc, 'div', 'dim-list');
        for (const ev of evaluateSlotMetrics(bucket, activeMetricWin)) {
          const item = quotaDomEl(doc, 'div', 'dim-item');
          item.setAttribute('data-metric-id', ev.key);
          const head = quotaDomEl(doc, 'div', 'dim-head');
          const val = quotaDomEl(
          doc,
            'span',
            'dim-val',
            ev.pctOfLevel !== null ? `${ev.pctOfLevelText} of ceiling (${ev.shareText} / ${ev.levelText})` : MISSING_VALUE,
          );
          if (ev.tone === 'warn' || ev.tone === 'danger') val.dataset['tone'] = ev.tone;
          head.append(quotaDomEl(doc, 'span', 'dim-label', ev.label), val);
          item.append(head);
          if (ev.pctOfLevel !== null) {
            item.append(mkMeter(doc, ev.pctOfLevel, `${ev.label} utilization of ceiling`, { thresholds: true }));
          }
          const parts: string[] = [];
          if (ev.rateText !== MISSING_VALUE) parts.push(`You / Pool: ${ev.rateText}`);
          if (ev.ceilingText !== MISSING_VALUE) parts.push(`Ceiling: ${ev.ceilingText}${ev.floorDominates ? ' (floor)' : ''}`);
          item.append(quotaDomEl(doc, 'div', 'dim-sub', parts.join(' · ') || 'Not available'));
          list.append(item);
        }
        mWrap.append(mHead, list);
        gSec.append(mWrap);
      }

      // Guardrail policy bounds, floors, 24h window frequency & source provenance.
      const pDl = quotaDomEl(doc, 'dl', 'kv-grid');
      if (enf.allowedLevelText !== MISSING_VALUE) pDl.append(kvRow(doc, 'Allowed level', `${enf.allowedLevelText} of pool`));
      if (sd?.bounds) {
        const b = sd.bounds;
        const floors = (
          [
            ['QPS', b.perMetric.qps?.minFloor],
            ['In', b.perMetric.input_tps?.minFloor],
            ['Out', b.perMetric.output_tps?.minFloor],
          ] as const
        )
          .filter(([, v]) => (v ?? 0) > 0)
          .map(([lbl, v]) => `${lbl} ≥ ${formatSI(v!)}/s`);
        if (floors.length > 0) pDl.append(kvRow(doc, 'Minimum floors', floors.join(' · ')));
        if (b.minUserRequestsInWindow != null && b.minUserRequestsInWindow > 0) {
          const cur = sd.mineRequests5m != null ? ` (${formatNumber(sd.mineRequests5m)} in 5m)` : '';
          pDl.append(kvRow(doc, 'Volume floor', `≥ ${formatNumber(b.minUserRequestsInWindow)} req${cur}`));
        }
        if (b.overloadErrorRateThreshold != null) {
          const cur = sd.overloadErrorRate != null ? ` · now ${formatPercent(sd.overloadErrorRate, { maxDecimals: 1 })}` : '';
          pDl.append(kvRow(doc, 'Overload gate', `≥ ${formatPercent(b.overloadErrorRateThreshold, { maxDecimals: 0 })} err${cur}`));
        }
      }
      if (sd?.frequency24h) {
        const fq = sd.frequency24h;
        pDl.append(
          kvRow(
            doc,
            '24h windows',
            `${formatNumber(fq.trippedWindows)}/${formatNumber(fq.windowCount)} tripped · ${formatNumber(fq.overloadedWindows)} overloaded`,
          ),
        );
      }
      if (enf.sourceProvenance) pDl.append(kvRow(doc, 'Telemetry sources', `${enf.sourceLabel} · ${enf.sourceProvenance}`));
      if (sd?.endpoint) pDl.append(kvRow(doc, 'Endpoint', sd.endpoint));
      if (sd?.backingModel) {
        pDl.append(kvRow(doc, 'Underlying model', sd.backingModelDetail ? `${sd.backingModel} · ${sd.backingModelDetail}` : sd.backingModel));
      }
      if (sd?.backingHardware) {
        pDl.append(kvRow(doc, 'Hardware', sd.backingHardwareDetail ? `${sd.backingHardware} · ${sd.backingHardwareDetail}` : sd.backingHardware));
      }
      if (sd?.backingRecipe) pDl.append(kvRow(doc, 'Serving target', sd.backingRecipe));
      if (sd?.quotaPolicy) pDl.append(kvRow(doc, 'Quota policy', sd.quotaPolicy));
      if (sd?.denyReasons && sd.denyReasons.length > 0) pDl.append(kvRow(doc, 'Deny reasons', sd.denyReasons.join(', ')));
      if (pDl.childElementCount > 0) gSec.append(pDl);

      // Endpoint health metrics (when present).
      const dCap = resolveSlotCapacity(bucket, host.metricWin ?? snap.windowId);
      const dAtt = sd?.agentAttachments;
      if (g.health || dCap || dAtt) {
        const hDl = quotaDomEl(doc, 'dl', 'kv-grid');
        if (g.health?.cacheHitPct != null) hDl.append(kvRow(doc, 'Cache hit rate', formatPercent(g.health.cacheHitPct / 100, { decimals: 1 })));
        if (g.health?.ttftP50Ms != null) hDl.append(kvRow(doc, 'TTFT p50', `${formatNumber(Math.round(g.health.ttftP50Ms))} ms`));
        if (dCap) {
          const r = kvRow(doc, 'Decode slots', `${dCap.countsText} (${dCap.pctText})`);
          r.title = dCap.tooltip;
          hDl.append(r);
        }
        if (dAtt) {
          const bd = dAtt.bySource.map((s) => `${s.source} ${formatNumber(s.attached)} (${formatNumber(s.active10m)} active)`).join(' · ');
          const sum = fmtAgentPair(dAtt.attachedTotal, dAtt.active10mTotal);
          hDl.append(kvRow(doc, 'Attached agents', bd ? `${sum} — ${bd}` : sum));
        }
        if (g.health?.decodeUtilPct != null) hDl.append(kvRow(doc, 'Decode utilization', formatPercent(g.health.decodeUtilPct / 100, { decimals: 1 })));
        if (hDl.childElementCount > 0) gSec.append(hDl);
      }

      // Multi-window breakdown (when present).
      if (g.windows) {
        const winEntries = WIN_META.flatMap((wm) => {
          const w = g.windows?.[wm.key];
          return w ? [{ ...wm, data: w }] : [];
        });
        if (winEntries.length > 0) {
          const table = quotaDomEl(doc, 'table', 'window-table');
          const thead = doc.createElement('thead');
          const hr = doc.createElement('tr');
          for (const col of ['Window', 'You / Pool req', 'You / Pool tok', 'Share']) {
            const th = quotaDomEl(doc, 'th', undefined, col);
            th.scope = 'col';
            hr.append(th);
          }
          thead.append(hr);
          const tbody = doc.createElement('tbody');
          for (const { label, data } of winEntries) {
            const tr = doc.createElement('tr');
            const myTok = data.mineTokensIn + data.mineTokensOut + (data.mineTokensThought ?? 0);
            const poolTok = data.poolTokensIn + data.poolTokensOut + (data.poolTokensThought ?? 0);
            const sharePct =
              data.tokenSharePct ??
              data.requestSharePct ??
              (poolTok > 0 ? (myTok / poolTok) * 100 : data.poolRequests > 0 ? (data.mineRequests / data.poolRequests) * 100 : null);
            for (const c of [
              data.observedHours != null && data.totalHours != null ? `${label} (${data.observedHours}/${data.totalHours}h)` : label,
              `${formatSI(data.mineRequests)} / ${formatSI(data.poolRequests)}`,
              `${formatSI(myTok)} / ${formatSI(poolTok)}`,
              sharePct !== null ? formatPercent(sharePct / 100, { decimals: 1 }) : MISSING_VALUE,
            ]) {
              tr.append(quotaDomEl(doc, 'td', undefined, c));
            }
            tbody.append(tr);
          }
          table.append(thead, tbody);
          const tableWrap = quotaDomEl(doc, 'div', 'window-table-scroll');
          tableWrap.append(table);
          gSec.append(tableWrap);
        }
      }
      sections.push(gSec);
    } else if (bucket.metrics5m.length > 0) {
      const mSec = mkSec(doc, 'Trailing 5m metrics', { 'data-metrics-5m': bucket.bucketKey });
      mSec.append(buildMetrics5mList(doc, bucket));
      sections.push(mSec);
    }

    // 3. Conditional per-bucket trend chart (strictly when real samples or slot series exist).
    const hasSlotSeries = Boolean(
      bucket.guardrail?.series24h?.length || bucket.slotDetail?.series5m.length || bucket.slotDetail?.series1h.length,
    );
    const plotSpec = buildQuotaPlotSpec(snap, [bucket], {
      metric: hasSlotSeries ? 'guardrail' : 'remaining',
      dim: host.dim,
      focusBucketKey: bucket.bucketKey,
    });
    if (plotSpec) {
      const pSec = quotaDomEl(doc, 'section', 'section');
      pSec.dataset['impStickySection'] = '1';
      const pHead = quotaDomEl(doc, 'div', 'plot-head');
      pHead.classList.add('imp-section-sticky-head');
      pHead.dataset['impStickyHead'] = '1';
      pHead.dataset['impStickyCollapsed'] = 'false';
      pHead.append(quotaDomEl(doc, 'h3', 'section-title', plotSpec.title));

      if (plotSpec.metric === 'guardrail' || plotSpec.metric === 'pool') {
        const dims = plotSpec.availableDims && plotSpec.availableDims.length > 0
          ? plotSpec.availableDims
          : (['qps', 'input_tps', 'output_tps'] as readonly SlotPlotDimKey[]);
        const tabs = doc.createElement('imp-tabs') as ImpTabs;
        tabs.variant = 'pill';
        tabs.tabs = dims.map((id) => ({ id, label: SLOT_PLOT_DIM_META[id].shortLabel }));
        tabs.value = plotSpec.dim ?? host.dim;
        tabs.setAttribute('aria-label', 'Guardrail dimension');
        tabs.addEventListener('imp-change', (ev) => {
          const val = (ev as CustomEvent<TabsChangeDetail>).detail.value as SlotPlotDimKey;
          if ((SLOT_PLOT_DIM_KEYS as readonly string[]).includes(val)) {
            host.setDim(val);
            host.rerender();
          }
        });
        pHead.append(tabs);
      }

      const plot = doc.createElement('imp-plot') as ImpPlot;
      plot.setAttribute('data-part', 'drawer-plot');
      plot.setProps({
        marks: plotSpec.marks,
        x: plotSpec.x,
        y: plotSpec.y,
        legend: plotSpec.marks.length > 1,
        title: plotSpec.title,
      });
      pSec.append(pHead, plot);
      sections.push(pSec);
    }

    // 4. Member models list with two-way default-model action.
    if (bucket.models.length > 0) {
      const mSec = mkSec(doc, `Member models (${formatNumber(bucket.models.length)})`);
      const list = quotaDomEl(doc, 'div', 'model-list');
      for (const m of bucket.models) list.append(renderDrawerModelCard(host, m, snap.defaultModel));
      mSec.append(list);
      sections.push(mSec);
    }

    // 5. Provenance sourceLinks (strictly validated http(s):// only, omitted when empty).
    if (bucket.sourceLinks.length > 0) {
      const lSec = mkSec(doc, 'Sources');
      const links = quotaDomEl(doc, 'div', 'source-links');
      for (const link of bucket.sourceLinks) {
        const safeHref = sanitizeHttpUrl(link.url);
        if (!safeHref) continue;
        const a = quotaDomEl(doc, 'a', 'source-link');
        a.href = safeHref;
        a.target = '_blank';
        a.rel = 'noopener noreferrer';
        a.append(quotaDomEl(doc, 'span', undefined, link.label), quotaMkIcon(doc, 'external-link'));
        links.append(a);
      }
      if (links.childElementCount > 0) {
        lSec.append(links);
        sections.push(lSec);
      }
    }

    body.replaceChildren(...sections);
    if (savedScrollTop > 0 && host.scrollEl) host.scrollEl.scrollTop = savedScrollTop;
  }

export const IMP_MODELS_QUOTA_DRAWER_TAG = 'imp-models-quota-drawer' as const;
export const MODELS_QUOTA_DETAIL_ID = 'models.quota_detail' as const;
export type QuotaDetailLayoutMode = 'split' | 'drawer' | 'stack';

export function resolveQuotaDetailLayout(viewportWidth: number): QuotaDetailLayoutMode {
  return viewportWidth < 768 ? 'stack' : viewportWidth < 1120 ? 'drawer' : 'split';
}

export const MODELS_QUOTA_DETAIL_MANIFEST: WidgetManifest = frz({
  schemaVersion: 1,
  kind: MODELS_QUOTA_DETAIL_ID,
  title: 'Quota detail',
  description: 'Collapsible quota pool and member-model detail side pane docked beside the Quota view.',
  icon: 'gauge',
  mode: 'module',
  entry: 'ui/dist/quota_drawer.js',
  slot: 'main',
  order: 21,
  capabilities: frz({
    capabilities: frz<readonly Capability[]>([
      'ui.read',
      'ui.navigate',
      'state.read:models',
      'state.read:quota_profiles',
      'state.read:quota_snapshots',
      'state.read:usage_events',
      'plugin.action:models',
    ]),
    reads: frz(['models', 'quota_profiles', 'quota_snapshots', 'usage_events']),
  }),
});

export interface QuotaDetailSource {
  onHostChange(host: HTMLElement | null): void;
  release(host: HTMLElement | null): void;
}

export interface QuotaDetailDock {
  host(): HTMLElement | null;
  attachHost(host: HTMLElement, sig: AbortSignal): void;
  attachSource(source: QuotaDetailSource, sig: AbortSignal): void;
}

const quotaDocks = new WeakMap<object, QuotaDetailDock>();

export function acquireQuotaDetailDock(el: HTMLElement): QuotaDetailDock {
  const scope: object = el.closest('[data-widget="workbench.shell"]') ?? el.ownerDocument;
  let dock = quotaDocks.get(scope);
  if (!dock) {
    let curHost: HTMLElement | null = null;
    let source: QuotaDetailSource | null = null;
    dock = {
      host: () => curHost,
      attachHost(next, sig) {
        if (sig.aborted) return;
        if (curHost && curHost !== next) source?.release(curHost);
        curHost = next;
        source?.onHostChange(next);
        sig.addEventListener('abort', () => {
          if (curHost !== next) return;
          source?.release(next);
          curHost = null;
          source?.onHostChange(null);
        }, { once: true });
      },
      attachSource(next, sig) {
        if (sig.aborted) return;
        source = next;
        if (curHost) next.onHostChange(curHost);
        sig.addEventListener('abort', () => {
          if (source !== next) return;
          next.release(curHost);
          source = null;
        }, { once: true });
      },
    };
    quotaDocks.set(scope, dock);
  }
  return dock;
}

export const mountModelsQuotaDetail: WidgetFactory = (root, ctx) => {
  root.replaceChildren();
  acquireQuotaDetailDock(root).attachHost(root, ctx.signal);
};

export function buildSlotGuardrailsParts(
  doc: Document,
  opts: RenderSlotGuardrailsOptions,
): { readonly topBar: HTMLElement; readonly grid: HTMLElement; readonly transitions: HTMLElement | null } | null {
  const slots = sortSharedSlotBuckets(opts.buckets);
  if (slots.length === 0) return null;

  const entries = slots.map((bucket) => {
    const evals = evaluateSlotMetrics(bucket, opts.window);
    const liveEvals = opts.window === '5m' ? evals : evaluateSlotMetrics(bucket, '5m');
    return { bucket, evals, enf: summarizeGuardrailEnforcement(bucket, liveEvals) };
  });

  let limiting: { readonly bucketKey: string; readonly metricKey: string; readonly pct: number } | null = null;
  for (const { bucket, evals } of entries) {
    if (bucket.isStale) continue;
    for (const ev of evals) {
      if (ev.pctOfLevel === null || ev.state === 'unavailable' || ev.state === 'stale') continue;
      if (!limiting || ev.pctOfLevel > limiting.pct) {
        limiting = { bucketKey: bucket.bucketKey, metricKey: ev.key, pct: ev.pctOfLevel };
      }
    }
  }

  const winTabs = doc.createElement('imp-tabs') as ImpTabs;
  winTabs.variant = 'pill';
  winTabs.tabs = SLOT_WIN_TABS;
  winTabs.value = opts.window;
  winTabs.setAttribute('data-part', 'slot-window-tabs');
  winTabs.setAttribute('aria-label', 'Slot telemetry window');
  winTabs.addEventListener('imp-change', (ev) => {
    const next = (ev as CustomEvent<TabsChangeDetail>).detail.value as QuotaWindowId;
    if (next !== opts.window) opts.onChangeWindow(next);
  });

  const topBar = quotaDomEl(doc, 'div', 'slot-panel-bar');
  topBar.append(winTabs);
  const range = resolveSlotWindowRange(slots, opts.window);
  const rangeText = range ? formatSlotWindowRange(range.startMs, range.endMs) : null;
  if (rangeText) {
    const hasFloor = entries.some((e) => e.evals.some((ev) => ev.floorDominates));
    const rangeEl = quotaDomEl(doc, 'span', 'slot-window-range', rangeText.label);
    rangeEl.title = `${opts.window} data range: ${rangeText.title}${hasFloor ? ' · * = min floor active' : ''}`;
    rangeEl.setAttribute('aria-label', `${opts.window} data range: ${rangeText.title}`);
    topBar.append(rangeEl);
  }

  const grid = quotaDomEl(doc, 'div', 'slot-grid');
  grid.dataset['compact'] = '';
  for (const { bucket, evals, enf } of entries) {
    const limKey = limiting && limiting.bucketKey === bucket.bucketKey ? limiting.metricKey : null;
    grid.append(renderCompactSlotCard(doc, bucket, evals, enf, opts, limKey));
  }

  const tr = collectGuardrailTransitions(slots, opts.snapshot.usage, opts.snapshot.nowMs, 4);
  const transitions = tr.some((t) => t.kind === 'blocked' || t.kind === 'throttled' || t.kind === 'cooldown')
    ? renderTransitionsSection(doc, tr, opts)
    : null;
  return { topBar, grid, transitions };
}

export interface QuotaDrawerShellRefs {
  readonly drawer: ImpDrawer;
  readonly header: HTMLDivElement;
  readonly body: HTMLDivElement;
  readonly refreshBtn: ImpButton;
  readonly refText: HTMLSpanElement;
  readonly closeBtn: ImpButton;
}

export function buildQuotaDrawerShell(host: HTMLElement): QuotaDrawerShellRefs {
  const doc = host.ownerDocument;
  const drawer = doc.createElement('imp-drawer') as ImpDrawer;
  drawer.side = 'end';
  drawer.size = 'md';
  drawer.modal = true;
  drawer.dismissible = true;
  drawer.setAttribute('aria-label', 'Quota pool inspector');

  const header = quotaDomEl(doc, 'div', 'drawer-header');
  header.setAttribute('data-slot', 'header');
  const body = quotaDomEl(doc, 'div', 'drawer-body');
  const footer = quotaDomEl(doc, 'div', 'drawer-footer');
  footer.setAttribute('data-slot', 'footer');

  const refreshBtn = doc.createElement('imp-button') as ImpButton;
  refreshBtn.variant = 'outline';
  refreshBtn.size = 'sm';
  refreshBtn.setAttribute('data-part', 'drawer-refresh');
  refreshBtn.setAttribute('aria-label', 'Refresh quota');
  refreshBtn.title = 'Refresh quota';
  const refText = quotaDomEl(doc, 'span', 'refresh-label', 'Refresh');
  refreshBtn.append(quotaMkIcon(doc, 'refresh-cw'), refText);

  const closeBtn = doc.createElement('imp-button') as ImpButton;
  closeBtn.setAttribute('data-part', 'drawer-close');
  closeBtn.variant = 'secondary';
  closeBtn.size = 'sm';
  closeBtn.textContent = 'Close';

  footer.append(refreshBtn, closeBtn);
  drawer.append(header, body, footer);
  host.replaceChildren(drawer);
  return { drawer, header, body, refreshBtn, refText, closeBtn };
}

export function restoreQuotaDrawerFocus(
  host: HTMLElement,
  isOpen: () => boolean,
  isVisible: (el: HTMLElement) => boolean,
  ownerView: HTMLElement | null,
  prev: HTMLElement | null,
  bk: string | null,
  mid: string | null,
): void {
  const restore = (): boolean => {
    if (!host.isConnected || isOpen()) return true;
    const scope = ownerView ?? host.parentElement;
    let target: HTMLElement | null = prev?.isConnected ? prev : null;
    if (!target && bk && scope) {
      const escBk = CSS.escape(bk);
      const bSel = `[data-part="inspect-btn"][data-bucket-key="${escBk}"]`;
      target =
        (mid ? scope.querySelector<HTMLElement>(`${bSel}[data-model-id="${CSS.escape(mid)}"]`) : null)
        ?? scope.querySelector<HTMLElement>(`${bSel}:not([data-model-id])`)
        ?? scope.querySelector<HTMLElement>(bSel)
        ?? scope.querySelector<HTMLElement>(`[data-part="slot-card"][data-bucket-key="${escBk}"] [data-part="slot-title-btn"]`);
    }
    if (!target || !isVisible(target)) return false;
    target.focus({ preventScroll: true });
    return host.ownerDocument.activeElement === target;
  };
  if (!restore()) {
    queueMicrotask(() => {
      if (!restore()) host.ownerDocument.defaultView?.requestAnimationFrame?.(() => { restore(); });
    });
  }
}

export function buildQuotaDrawerDrivable(h: {
  readonly open: () => boolean;
  readonly bucketKey: () => string | null;
  readonly focusedModelId: () => string | null;
  readonly currentBucket: () => ProjectedBucket | null;
  readonly defaultModel: () => string | null;
  readonly readOnly: () => boolean;
  readonly offline: () => boolean;
  readonly close: () => void;
  readonly onSetDefault: (d: ModelSetDefaultDetail) => void;
  readonly onNavigate: (d: QuotaNavigateDetail) => void;
}): DrivableSpec<JsonObject> {
  return {
    kind: 'quota-drawer',
    label: () => h.currentBucket()?.displayName ?? 'Pool details',
    tainted: h.readOnly,
    state: () => ({
      open: h.open(),
      bucketKey: h.bucketKey(),
      focusedModelId: h.focusedModelId(),
      health: h.currentBucket()?.health ?? null,
      readOnly: h.readOnly(),
    }),
    commands: [
      {
        id: 'quota.drawer.close',
        title: 'Close pool detail drawer',
        description: 'Closes the quota pool inspector drawer and restores focus.',
        door: 'read',
        capabilities: ['ui.read'],
        run: () => { h.close(); },
      },
      {
        id: 'quota.drawer.set_default',
        title: 'Set default model',
        description: 'Sets a healthy member model of this pool as the active default model.',
        door: 'two-way',
        capabilities: ['plugin.action:models'],
        argsSchema: QUOTA_MODEL_ARG_SCHEMA,
        run: (args) => {
          if (h.readOnly()) throw quotaMkErr('Default model changes are disabled in read-only mode', 'E_TAINT_BLOCKED');
          if (h.offline()) throw quotaMkErr(QUOTA_OFFLINE_MSG, 'E_OFFLINE_ONE_WAY');
          const modelId = typeof args['model'] === 'string' ? args['model'].trim() : '';
          const target = h.currentBucket()?.models.find((m) => m.id === modelId);
          if (!target || !target.available) throw quotaMkErr(`Model unavailable in pool: ${modelId}`, 'E_INVALID_ARGS');
          if (!target.isDefault) h.onSetDefault({ modelId: target.id, previousModelId: h.defaultModel() });
        },
      },
      {
        id: 'quota.drawer.view_agents',
        title: 'View agents using model',
        description: 'Cross-links to ?view=agents&q=model:<id> for a member model.',
        door: 'two-way',
        capabilities: ['ui.navigate'],
        argsSchema: QUOTA_MODEL_ARG_SCHEMA,
        run: (args) => {
          const modelId = typeof args['model'] === 'string' ? args['model'].trim() : '';
          if (!modelId) return;
          const q = `model:${modelId}`;
          h.onNavigate({
            url: `?view=agents&q=${encodeURIComponent(q)}`,
            view: 'agents',
            params: frz({ view: 'agents', q }),
            model: modelId,
          });
        },
      },
    ],
  };
}

export const IMP_MODELS_QUOTA_PILL_TAG = 'imp-models-quota-pill' as const;

export interface QuotaPillRowEntry {
  readonly row: ImpRow;
  readonly trail: HTMLSpanElement;
  readonly badge: ImpBadge;
  meter: ImpMeter | null;
}

export interface QuotaPillShellRefs {
  readonly trigger: HTMLButtonElement;
  readonly dialStage: DialStageHandle;
  readonly marker: HTMLSpanElement;
  readonly tooltip: ImpTooltip;
  readonly popover: ImpPopover;
  readonly title: HTMLSpanElement;
  readonly badge: ImpBadge;
  readonly headlineValue: HTMLSpanElement;
  readonly headlineSub: HTMLSpanElement;
  readonly refreshBtn: ImpButton;
  readonly staleRefreshBtn: ImpButton;
  readonly empty: HTMLParagraphElement;
  readonly list: ImpList<ProjectedBucket>;
  readonly meta: HTMLSpanElement;
  readonly viewAll: ImpButton;
}

function createQuotaMarkerSvg(doc: Document, marker: QuotaMarker): SVGSVGElement | null {
  if (marker === 'none') return null;
  const ns = 'http://www.w3.org/2000/svg';
  const sEl = <K extends keyof SVGElementTagNameMap>(tag: K, attrs: Record<string, string>): SVGElementTagNameMap[K] => {
    const n = doc.createElementNS(ns, tag);
    for (const [k, v] of Object.entries(attrs)) n.setAttribute(k, v);
    return n;
  };
  const svg = sEl('svg', { viewBox: '0 0 10 10', width: '9', height: '9', 'data-part': 'marker-glyph' });
  if (marker === 'ring') {
    svg.append(sEl('circle', { cx: '5', cy: '5', r: '3.25', fill: 'none', stroke: 'currentColor', 'stroke-width': '1.75' }));
  } else if (marker === 'triangle') {
    svg.append(sEl('path', { d: 'M5 1.3 9 8.5H1Z', fill: 'currentColor' }));
  } else if (marker === 'dot') {
    svg.append(sEl('circle', { cx: '5', cy: '5', r: '3.6', fill: 'currentColor' }));
  } else {
    svg.append(
      sEl('circle', { cx: '5', cy: '5', r: '3.5', fill: 'none', stroke: 'currentColor', 'stroke-width': '1.75' }),
      sEl('path', { d: 'M2.6 7.4 7.4 2.6', stroke: 'currentColor', 'stroke-width': '1.75', 'stroke-linecap': 'round' }),
    );
  }
  return svg;
}

export function buildQuotaPillShell(
  host: HTMLElement,
  dialStage: DialStageHandle,
  placement: ImpPopover['placement'],
  getSnap: () => QuotaSnapshot,
  rowCache: Map<string, QuotaPillRowEntry>,
): QuotaPillShellRefs {
  const doc = host.ownerDocument;
  const trigger = doc.createElement('button');
  trigger.type = 'button';
  trigger.setAttribute('data-part', 'trigger');
  trigger.setAttribute('aria-haspopup', 'dialog');
  trigger.setAttribute('aria-expanded', 'false');

  const marker = quotaDomEl(doc, 'span', 'marker');
  marker.setAttribute('aria-hidden', 'true');
  marker.hidden = true;
  trigger.append(dialStage.stage, marker);

  const tooltip = doc.createElement('imp-tooltip') as ImpTooltip;
  tooltip.placement = 'bottom';

  const popover = doc.createElement('imp-popover') as ImpPopover;
  popover.placement = placement;
  popover.dataset['auxFor'] = 'quota';
  popover.setAttribute('role', 'dialog');
  popover.setAttribute('aria-label', 'Model quota summary');
  popover.setAttribute('data-part', 'popover');

  const mk = <K extends keyof HTMLElementTagNameMap>(tag: K, part: string, aux = part): HTMLElementTagNameMap[K] => {
    const n = quotaDomEl(doc, tag, `popover-${part}`);
    n.dataset['aux'] = aux;
    return n;
  };
  const mkBtn = (part: string): ImpButton => {
    const b = doc.createElement('imp-button') as ImpButton;
    b.variant = 'ghost';
    b.size = 'sm';
    b.setAttribute('data-part', part);
    return b;
  };

  const head = mk('div', 'header');
  const titleWrap = mk('div', 'title-wrap');
  const title = mk('span', 'title');
  title.textContent = 'Quota';
  const badge = doc.createElement('imp-badge') as ImpBadge;
  badge.setAttribute('size', 'sm');
  badge.setAttribute('dot', '');
  badge.hidden = true;
  titleWrap.append(title, badge);

  const refreshBtn = mkBtn('refresh');
  refreshBtn.iconOnly = true;
  refreshBtn.setAttribute('aria-label', 'Refresh quota');
  refreshBtn.append(quotaMkIcon(doc, 'refresh-cw'));
  head.append(titleWrap, refreshBtn);

  const headline = mk('div', 'headline', 'summary');
  const headlineValue = mk('span', 'headline-value', 'kpi');
  const headlineSub = mk('span', 'headline-sub', 'sub');
  headline.append(headlineValue, headlineSub);

  const empty = mk('p', 'empty');
  empty.hidden = true;

  const list = doc.createElement('imp-list') as ImpList<ProjectedBucket>;
  list.setAttribute('data-part', 'popover-list');
  list.dataset['aux'] = 'list';
  list.setAttribute('aria-label', 'Model quota pools');
  list.selection = 'none';
  list.estimateSize = 38;
  list.itemKey = (bucket) => bucket.bucketKey;
  list.renderItem = (bucket, _index, state) => {
    const curPill = getSnap().pill;
    let entry = rowCache.get(bucket.bucketKey);
    if (!entry) {
      const row = doc.createElement('imp-row') as ImpRow;
      row.setAttribute('data-list-managed', '');
      row.setAttribute('data-part', 'pool-row');
      row.dataset['bucketKey'] = bucket.bucketKey;
      row.interactive = true;

      const trail = quotaDomEl(doc, 'span', 'pool-trailing');
      trail.setAttribute('data-slot', 'trailing');
      trail.dataset['aux'] = 'metric';

      const rowBadge = doc.createElement('imp-badge') as ImpBadge;
      rowBadge.setAttribute('size', 'sm');
      trail.append(rowBadge);
      row.append(trail);
      entry = { row, trail, badge: rowBadge, meter: null };
      rowCache.set(bucket.bucketKey, entry);
    }
    const { row, trail, badge: rowBadge } = entry;
    const sub = popoverRowSubtitle(bucket, curPill);
    if (row.dataset['health'] !== bucket.health) row.dataset['health'] = bucket.health;
    if (row.title !== bucket.displayName) row.title = bucket.displayName;
    if (row.subtitle !== sub) row.subtitle = sub;
    if (row.disabled !== state.disabled) row.disabled = state.disabled;

    const [rowLabel, rowTone] = statusBadge(bucket, curPill);
    if (rowBadge.getAttribute('tone') !== rowTone) rowBadge.setAttribute('tone', rowTone);
    rowBadge.toggleAttribute('dot', rowTone === 'warn' || rowTone === 'danger');
    if (rowBadge.textContent !== rowLabel) rowBadge.textContent = rowLabel;

    const plugDial = pluginDial(bucket, curPill);
    const meterPct = bucketMeterPct(bucket, curPill);
    if (meterPct !== null) {
      let meter = entry.meter;
      if (!meter) {
        meter = doc.createElement('imp-meter') as ImpMeter;
        meter.min = 0;
        meter.max = 100;
        meter.setAttribute('data-part', 'pool-meter');
        trail.append(meter);
        entry.meter = meter;
      }
      const nextVal = Math.min(100, Math.max(0, meterPct));
      if (meter.value !== nextVal) meter.value = nextVal;
      const fixedTone = !plugDial && (rowTone === 'danger' || rowTone === 'warn');
      meter.tone = fixedTone ? rowTone : undefined;
      meter.warnAt = fixedTone ? undefined : (plugDial ? plugDial.warnPct : DEFAULT_DIAL_WARN_PCT);
      meter.dangerAt = fixedTone ? undefined : (plugDial ? plugDial.dangerPct : DEFAULT_DIAL_DANGER_PCT);
      const mLabel = `${bucket.displayName} cap proximity`;
      if (meter.label !== mLabel) meter.label = mLabel;
    } else if (entry.meter) {
      entry.meter.remove();
      entry.meter = null;
    }
    return row;
  };

  const foot = mk('div', 'footer');
  const meta = mk('span', 'meta');
  meta.hidden = true;
  const staleRefreshBtn = mkBtn('refresh-now');
  staleRefreshBtn.hidden = true;
  staleRefreshBtn.append(quotaMkIcon(doc, 'refresh-cw'), quotaDomEl(doc, 'span', undefined, 'Refresh now'));

  const viewAll = mkBtn('view-all');
  viewAll.append(quotaDomEl(doc, 'span', undefined, 'View all'), quotaMkIcon(doc, 'arrow-right'));
  foot.append(meta, staleRefreshBtn, viewAll);

  popover.append(head, headline, empty, list, foot);
  host.replaceChildren(trigger, tooltip, popover);
  return {
    trigger, dialStage, marker, tooltip, popover, title, badge,
    headlineValue, headlineSub, refreshBtn, staleRefreshBtn, empty, list, meta, viewAll,
  };
}

export function syncQuotaPillDom(
  host: HTMLElement,
  refs: QuotaPillShellRefs,
  snap: QuotaSnapshot,
  prevMarker: QuotaMarker,
  prevSig: string,
  rowCache: Map<string, QuotaPillRowEntry>,
  syncDial: (stage: DialStageHandle, frac: number | null, pct: number | null, blocked: boolean) => void,
): { readonly marker: QuotaMarker; readonly sig: string } {
  const { pill } = snap;
  const ds = host.dataset;
  Object.assign(ds, {
    health: pill.health,
    severity: pill.severity,
    tone: pill.tone,
    marker: pill.marker,
    dialMode: pill.dialMode,
  });
  for (const [k, v] of [
    ['dialSource', pill.dialSource],
    ['glyph', pill.glyph],
    ['gauge', pill.gaugeFraction !== null ? String(pill.gaugeFraction) : null],
  ] as const) {
    if (v) ds[k] = v;
    else delete ds[k];
  }

  refs.trigger.setAttribute('aria-label', pill.ariaLabel);
  refs.tooltip.text = pill.tooltip;
  syncDial(refs.dialStage, pill.gaugeFraction, pill.capProximityPct, pill.health === 'blocked');
  refs.title.textContent = quotaTitle(pill);
  refs.headlineValue.textContent = refs.headlineValue.title = pill.headlineText;
  refs.headlineValue.dataset['tone'] = pill.tone;
  refs.headlineSub.textContent = refs.headlineSub.title = pill.subheadlineText;

  let nextMarker = prevMarker;
  refs.marker.hidden = pill.marker === 'none';
  if (prevMarker !== pill.marker) {
    const g = createQuotaMarkerSvg(host.ownerDocument, pill.marker);
    refs.marker.replaceChildren(...(g ? [g] : []));
    nextMarker = pill.marker;
  }

  const hb = pillHeaderBadge(pill);
  refs.badge.hidden = !hb;
  if (hb) {
    refs.badge.setAttribute('tone', hb[1]);
    refs.badge.textContent = hb[0];
  }

  refs.staleRefreshBtn.hidden = !(pill.hasStale || pill.health === 'stale');

  const shown = pill.popoverBuckets.length;
  const showMeta = shown > 0 && pill.totalBuckets > shown;
  refs.meta.hidden = !showMeta;
  const metaTxt = showMeta ? `${shown} of ${pill.totalBuckets}` : '';
  if (refs.meta.textContent !== metaTxt) refs.meta.textContent = metaTxt;

  if (shown === 0) {
    if (prevSig !== '') {
      rowCache.clear();
      refs.list.items = [];
    }
    refs.list.hidden = true;
    refs.empty.hidden = false;
    refs.empty.textContent = quotaEmptyText(pill);
    return { marker: nextMarker, sig: '' };
  }

  refs.empty.hidden = true;
  refs.list.hidden = false;
  const nextSig = JSON.stringify(
    pill.popoverBuckets.map((b) => {
      const pd = pluginDial(b, pill);
      return [
        b.bucketKey, b.displayName, b.health, b.constraints.map((c) => c.kind).join('+'), b.poolKind,
        popoverRowSubtitle(b, pill),
        statusBadge(b, pill),
        bucketMeterPct(b, pill),
        pd ? [pd.source, pd.warnPct, pd.dangerPct, pd.targetUrl, pd.targetParams, pd.targetPool] : null,
      ];
    }),
  );
  if (nextSig !== prevSig) {
    const keep = new Set(pill.popoverBuckets.map((b) => b.bucketKey));
    for (const k of rowCache.keys()) if (!keep.has(k)) rowCache.delete(k);
    refs.list.items = pill.popoverBuckets;
  }
  return { marker: nextMarker, sig: nextSig };
}

export function buildQuotaPillDrivable(h: {
  readonly snap: () => QuotaSnapshot;
  readonly popoverOpen: () => boolean;
  readonly refreshing: () => boolean;
  readonly disabled: () => boolean;
  readonly offline: () => boolean;
  readonly openView: () => void;
  readonly openPopover: () => void;
  readonly closePopover: () => void;
  readonly onRefresh: () => void;
}): DrivableSpec<JsonObject> {
  return {
    kind: 'quota-pill',
    label: () => h.snap().pill.ariaLabel,
    state: () => {
      const p = h.snap().pill;
      return {
        health: p.health, severity: p.severity, tone: p.tone, marker: p.marker,
        dialMode: p.dialMode, dialSource: p.dialSource, gaugeFraction: p.gaugeFraction,
        capProximityPct: p.capProximityPct, governingBucket: p.governingBucket?.bucketKey ?? null,
        metricLabel: p.metricLabel, windowLabel: p.windowLabel, targetPool: p.targetPool,
        targetUrl: p.targetUrl, headline: p.headlineText, hasStale: p.hasStale,
        open: h.popoverOpen(), eligibleCount: p.eligibleCount, totalBuckets: p.totalBuckets,
        refreshing: h.refreshing(),
      };
    },
    commands: [
      {
        id: 'quota.pill.open',
        title: 'Open quota view',
        description: 'Navigates to Quota focused on the active target pool/slot when present.',
        door: 'two-way',
        capabilities: ['ui.navigate'],
        run: h.openView,
      },
      {
        id: 'quota.pill.popover',
        title: 'Toggle quota summary popover',
        description: 'Opens or closes the compact quota summary popover.',
        door: 'read',
        capabilities: ['ui.read'],
        argsSchema: { type: 'object', additionalProperties: false, properties: { open: { type: 'boolean' } } },
        run: (args) => {
          const want = typeof args['open'] === 'boolean' ? args['open'] : !h.popoverOpen();
          if (want) h.openPopover();
          else h.closePopover();
        },
      },
      {
        id: 'quota.pill.refresh',
        title: 'Refresh quota telemetry',
        description: 'Triggers a model catalog and quota telemetry refresh.',
        door: 'two-way',
        capabilities: ['plugin.action:models'],
        run: () => {
          if (h.offline()) throw quotaMkErr(QUOTA_OFFLINE_MSG, 'E_OFFLINE_ONE_WAY');
          if (h.refreshing() || h.disabled()) return;
          h.onRefresh();
        },
      },
    ],
  };
}



export interface ModelsDomHooks {
  readonly toast: (opts: ToastOptions) => unknown;
  readonly createWorkingToasts: (doc: Document, sig: AbortSignal) => WorkingToastScope;
  readonly definePill: () => unknown;
  readonly defineView: () => unknown;
}
let _domHooks: ModelsDomHooks | null = null;
export function _bindModelsDomHooks(h: ModelsDomHooks): void { _domHooks = h; }
const toast = (opts: ToastOptions): unknown => _domHooks?.toast(opts);
const createWorkingToasts = (doc: Document, sig: AbortSignal): WorkingToastScope | null =>
  _domHooks?.createWorkingToasts(doc, sig) ?? null;
const defineModelsQuotaPill = (): unknown => _domHooks?.definePill();
const defineModelsQuotaView = (): unknown => _domHooks?.defineView();
export const IMP_MODELS_QUOTA_VIEW_TAG = 'imp-models-quota-view' as const;

const trimStr = strOf;

export const MODELS_QUOTA_PILL_ID = 'models.quota_pill' as const;
export const MODELS_QUOTA_VIEW_ID = 'models.quota' as const;
const MODELS_QUOTA_TICK_MS = 30_000;
const MODELS_QUOTA_EVENT_DEBOUNCE_MS = 150;
const MODELS_QUOTA_EVENT_MAX_WAIT_MS = 1_000;
const QUOTA_REACTIVE_MIN_INTERVAL_MS = 1_200;
const MODELS_L1_FRESH_MS = 2_000;

const READ_TABLES = frz([
  'models',
  'quota_profiles',
  'quota_snapshots',
  'usage_events',
  'agents',
  'agent',
  'actor',
  'config',
]);

const SHARED_CAPS = Object.freeze<readonly Capability[]>([
  'ui.read',
  'ui.navigate',
  ...READ_TABLES.map((t) => `state.read:${t}` as Capability),
  'plugin.action:models',
]);
const STR_PROP = frz({ type: 'string' } as const);

const MODELS_QUOTA_PILL_CAPABILITIES: CapabilityManifest = frz({
  capabilities: SHARED_CAPS,
  reads: READ_TABLES,
});

export const MODELS_QUOTA_CAPABILITIES: CapabilityManifest = frz({
  capabilities: SHARED_CAPS,
  reads: READ_TABLES,
});

export const MODELS_QUOTA_PARAMS_SCHEMA: JsonSchema = frz({
  type: 'object',
  additionalProperties: true,
  properties: frz({
    view: STR_PROP,
    tab: STR_PROP,
    scope: STR_PROP,
    window: STR_PROP,
    metric: STR_PROP,
    series: STR_PROP,
    slot: STR_PROP,
    status: STR_PROP,
    focus: STR_PROP,
    pool: STR_PROP,
    model: STR_PROP,
    q: STR_PROP,
  }),
});

export const MODELS_QUOTA_PILL_MANIFEST: WidgetManifest = frz({
  schemaVersion: 1,
  kind: MODELS_QUOTA_PILL_ID,
  title: 'Quota',
  description: 'Icon-only cap-proximity quota dial (or active [models].quota_dial plugin metric) with hover summary popover.',
  icon: 'gauge',
  mode: 'module',
  slot: 'bottom-nav',
  order: 50,
  capabilities: MODELS_QUOTA_PILL_CAPABILITIES,
});

export const MODELS_QUOTA_VIEW_MANIFEST: WidgetManifest = frz({
  schemaVersion: 1,
  kind: MODELS_QUOTA_VIEW_ID,
  title: 'Quota',
  description: 'Shared-slot quota, guardrail, historical line-plot, and freshness view.',
  icon: 'gauge',
  mode: 'module',
  slot: 'main',
  order: 20,
  paramsSchema: MODELS_QUOTA_PARAMS_SCHEMA,
  capabilities: MODELS_QUOTA_CAPABILITIES,
});

export interface QuotaProfileHistoryResult {
  readonly snapshots: readonly Readonly<Record<string, unknown>>[];
  readonly profiles: readonly Readonly<Record<string, unknown>>[];
}

export interface QuotaTransport {
  load(window: QuotaWindowId, signal: AbortSignal): Promise<QuotaDataInput>;
  refresh(signal: AbortSignal): Promise<void>;
  setDefaultModel?(modelId: string, signal: AbortSignal): Promise<void>;
  loadBucketHistory?(
    bucketKey: string,
    window: QuotaWindowId,
    signal: AbortSignal,
  ): Promise<QuotaProfileHistoryResult>;
}

export interface ModelsOfflineCachePartition {
  readonly instanceId: string;
  readonly principalHash: string;
  readonly storeId: string;
  readonly dbName?: string;
}

export interface ModelsOfflineCacheLike {
  readonly partition?: ModelsOfflineCachePartition;
  peekPage?<T = unknown>(
    key: string,
    opts?: {
      readonly instanceId?: string;
      readonly principalHash?: string;
      readonly storeId?: string;
      readonly allowStale?: boolean;
    },
  ): { readonly payload: T } | null;
  getPage<T = unknown>(key: string): Promise<{ readonly payload: T } | null>;
  putPage(input: {
    readonly key: string;
    readonly scopeKey: string;
    readonly kind: 'snap';
    readonly payload: unknown;
  }): Promise<boolean>;
  deletePage?(key: string): Promise<void>;
  handleAuthRequired?(): Promise<void>;
}

type ModelsSyncLike = {
  readonly storeId?: string;
  readonly phase?: string;
  readonly authRequired?: boolean;
};

export interface HttpQuotaTransportOptions {
  readonly client?: ImpClient;
  readonly getStoreId?: () => string;
  readonly getInstanceId?: () => string;
  readonly getPrincipalHash?: () => string;
  readonly getViewerUserName?: () => string;
  readonly offlineCache?: ModelsOfflineCacheLike | null;
  readonly getRouting?: () => JsonObject | undefined;
}

const OFFLINE_CACHE_KEY = Symbol.for('imp.offlineCache.v1');
const CACHE_PURGE_CHANNEL = 'imp-ui-v2:cache-purge';
const QUOTA_SNAP_KEY = 'snap:quota_summary';
const UNAVAILABLE_OFFLINE = 'Unavailable offline';
const AUTH_REQUIRED_ERROR = 'Authentication required to load quota telemetry.';
const OFFLINE_QUOTA_ERROR = 'Store connection is offline. Reconnect or retry to load quota telemetry.';
const CATALOG_QUERY = frz({ include_unavailable: 'true' });

function recordList(v: unknown): Record<string, unknown>[] {
  return Array.isArray(v) ? v.filter((x): x is Record<string, unknown> => isRecord(x)) : [];
}

function makeAbortError(): Error {
  return Object.assign(new Error('Aborted'), { name: 'AbortError' });
}

const errMsgOf = (err: unknown): string => (err instanceof Error ? err.message : String(err));

function isAuthError(err: unknown): boolean {
  if (!err || typeof err !== 'object') return false;
  const r = err as { readonly status?: unknown; readonly code?: unknown; readonly name?: unknown };
  return r.status === 401 || r.code === 'auth_required' || r.code === 'HTTP_401' || r.name === 'AuthRequiredError';
}

type ModelsErrKind = 'abort' | 'auth' | 'offline' | 'taint' | 'conflict' | 'error';
interface ModelsErrInfo {
  readonly kind: ModelsErrKind;
  readonly code: string;
  readonly status: number;
  readonly message: string;
}
const CONFLICT_CODES = new Set(['E_CONFIG_CHANGED', 'E_CAS_CONFLICT', 'E_SETTING_LOCKED', 'HTTP_409', 'conflict']);

function classifyModelsError(err: unknown, fallback = ''): ModelsErrInfo {
  const r = isRecord(err) ? err : null;
  const status = typeof r?.['status'] === 'number' ? r['status'] : 0;
  const code = typeof r?.['code'] === 'string' ? r['code'] : '';
  const name = typeof r?.['name'] === 'string' ? r['name'] : '';
  const raw = err instanceof Error ? err.message : typeof r?.['error'] === 'string' ? r['error'] : typeof r?.['message'] === 'string' ? r['message'] : String(err ?? '');
  const message = raw.trim() ? raw : fallback;
  const lossy = !status && (!code || code === 'E_HANDLER_FAILED');
  const kind: ModelsErrKind =
    name === 'AbortError' || code === 'E_ABORTED' ? 'abort'
    : isAuthError(err) || (lossy && /\b(?:HTTP[_ ]?401|auth_required)\b|\(401\)|\b401\b.*unauthorized/i.test(message)) ? 'auth'
    : code === 'E_OFFLINE_ONE_WAY' || message === UNAVAILABLE_OFFLINE ? 'offline'
    : code === 'E_TAINT_BLOCKED' || (lossy && /\bE_TAINT_BLOCKED\b/.test(message)) ? 'taint'
    : status === 409 || CONFLICT_CODES.has(code) || (lossy && /\b(?:HTTP[_ ]?409|E_CONFIG_CHANGED|E_CAS_CONFLICT|E_SETTING_LOCKED)\b|\(409\)|\b409\b.*conflict|conflict.*\b409\b|changed on disk since baseHash/i.test(message)) ? 'conflict'
    : 'error';
  return { kind, code, status, message };
}

interface DefaultOverlay {
  readonly model: Signal<string | null>;
  readonly epoch: () => number;
  readonly gen: () => number;
  readonly pending: Map<string, Promise<void>>;
  begin(model: string, onClear?: () => void): number;
  commit(token: number): void;
  drop(token: number): void;
  prune(startedGen: number): void;
  clear(): void;
}

function createDefaultOverlay(): DefaultOverlay {
  type Entry = { readonly t: number; readonly m: string; g: number; onClear: (() => void) | undefined };
  const model = signal<string | null>(null);
  const pending = new Map<string, Promise<void>>();
  let stack: Entry[] = [], seq = 0, gen = 0, ep = 0;
  const sync = (): void => { model.value = stack.at(-1)?.m ?? null; };
  return {
    model,
    pending,
    epoch: () => ep,
    gen: () => gen,
    begin(m, onClear) {
      const t = ++seq;
      stack.push({ t, m, g: 0, onClear });
      sync();
      return t;
    },
    commit(t) {
      const e = stack.find((x) => x.t === t);
      if (e) { e.g = ++gen; e.onClear = undefined; }
    },
    drop(t) {
      const i = stack.findIndex((x) => x.t === t);
      if (i >= 0) { stack.splice(i, 1); sync(); }
    },
    prune(sg) {
      const next = stack.filter((x) => !(x.g > 0 && x.g <= sg));
      if (next.length !== stack.length) { stack = next; sync(); }
    },
    clear() {
      ep += 1;
      const old = stack;
      stack = [];
      pending.clear();
      model.value = null;
      for (const e of old) e.onClear?.();
    },
  };
}

function stripDefaultFlag(
  models: readonly Readonly<Record<string, unknown>>[],
  optModel: string | null,
): readonly Readonly<Record<string, unknown>>[] {
  return optModel !== null && models.some((m) => m['is_default'])
    ? models.map((m) => (m['is_default'] ? { ...m, is_default: false } : m))
    : models;
}

function resolveDoc(explicit?: Document | null): Document | undefined {
  return explicit ?? (typeof document !== 'undefined' ? document : undefined);
}

interface CmdDefaultOutcome {
  readonly overlays: ReadonlySet<DefaultOverlay>;
  readonly err?: ModelsErrInfo;
  readonly reload?: Promise<void>;
}
const cmdDefaultOutcomes = new Map<string, CmdDefaultOutcome>();
function recordCmdOutcome(opId: string | undefined, out: CmdDefaultOutcome): void {
  if (!opId) return;
  if (cmdDefaultOutcomes.size >= 16) {
    const first = cmdDefaultOutcomes.keys().next().value;
    if (first !== undefined) cmdDefaultOutcomes.delete(first);
  }
  cmdDefaultOutcomes.set(opId, out);
}

function getModelsOfflineCache(explicit?: ModelsOfflineCacheLike | null): ModelsOfflineCacheLike | null {
  if (explicit !== undefined) return explicit;
  const raw = (globalThis as Record<symbol, unknown>)[OFFLINE_CACHE_KEY];
  if (!isRecord(raw)) return null;
  if (typeof raw['getPage'] !== 'function' || typeof raw['putPage'] !== 'function') return null;
  return raw as unknown as ModelsOfflineCacheLike;
}

interface ModelsCacheScope {
  readonly instanceId: string;
  readonly principalHash: string;
  readonly storeId: string;
  readonly viewer: string;
  readonly dbName: string;
  readonly key: string;
}

interface ModelsScopeResolvers {
  readonly getStoreId?: () => string;
  readonly fallbackStoreId?: () => string | undefined;
  readonly getInstanceId?: () => string;
  readonly getPrincipalHash?: () => string;
  readonly getViewerUserName?: () => string;
}

function readCachePartition(cache: ModelsOfflineCacheLike | null): {
  readonly instanceId: string;
  readonly principalHash: string;
  readonly storeId: string;
  readonly dbName: string;
} | null {
  const p = cache?.partition;
  if (!isRecord(p)) return null;
  const instanceId = trimStr(p['instanceId']);
  const principalHash = trimStr(p['principalHash']);
  const storeId = trimStr(p['storeId']);
  if (!instanceId || !principalHash || !storeId) return null;
  return { instanceId, principalHash, storeId, dbName: trimStr(p['dbName']) };
}

function resolveModelsScope(
  client: ImpClient,
  cache: ModelsOfflineCacheLike | null,
  opts?: ModelsScopeResolvers,
): ModelsCacheScope {
  const part = readCachePartition(cache);
  const instanceId = trimStr(opts?.getInstanceId?.()) || trimStr(client.instanceId) || part?.instanceId || 'default';
  const principalHash = trimStr(opts?.getPrincipalHash?.()) || part?.principalHash || 'default';
  const storeId =
    trimStr(opts?.getStoreId?.()) || trimStr(opts?.fallbackStoreId?.()) || part?.storeId || 'default';
  const viewer = trimStr(opts?.getViewerUserName?.());
  const dbName =
    part && part.instanceId === instanceId && part.principalHash === principalHash && part.storeId === storeId
      ? part.dbName
      : '';
  return {
    instanceId,
    principalHash,
    storeId,
    viewer,
    dbName,
    key: `${instanceId}\0${principalHash}\0${storeId}\0${viewer}`,
  };
}

function cacheMatchesScope(
  cache: ModelsOfflineCacheLike | null,
  scope: ModelsCacheScope,
): cache is ModelsOfflineCacheLike {
  if (!cache) return false;
  const part = readCachePartition(cache);
  if (!part) return true;
  return (
    part.instanceId === scope.instanceId &&
    part.principalHash === scope.principalHash &&
    part.storeId === scope.storeId
  );
}

function matchesPurgeTarget(target: PurgeTarget, scope: ModelsCacheScope): boolean {
  if (target === null) return true;
  if (typeof target === 'string') {
    const enc = encodeURIComponent;
    return (
      (scope.dbName !== '' && target === scope.dbName) ||
      target === `imp-ui-v2:${enc(scope.instanceId)}:${enc(scope.principalHash)}:${enc(scope.storeId)}`
    );
  }
  return isRecord(target) && target['instanceId'] === scope.instanceId;
}

function peekQuotaCache(
  cache: ModelsOfflineCacheLike | null,
  scope: ModelsCacheScope,
): { readonly payload: unknown } | null {
  if (!cache || typeof cache.peekPage !== 'function') return null;
  try {
    return cache.peekPage<unknown>(QUOTA_SNAP_KEY, {
      instanceId: scope.instanceId,
      principalHash: scope.principalHash,
      storeId: scope.storeId,
    });
  } catch {
    return null;
  }
}

function wipeOfflineCacheForAuth(cache: ModelsOfflineCacheLike | null): void {
  if (!cache) return;
  try {
    if (typeof cache.handleAuthRequired === 'function') {
      void Promise.resolve(cache.handleAuthRequired()).catch(() => undefined);
    } else if (typeof cache.deletePage === 'function') {
      void Promise.resolve(cache.deletePage(QUOTA_SNAP_KEY)).catch(() => undefined);
    }
  } catch {
    // Best-effort host cache wipe; local in-memory state is already cleared.
  }
}

function withStoreQuery(path: string, extra: Readonly<Record<string, string>>, storeId?: string): string {
  const sp = new URLSearchParams(extra);
  const sid = storeId?.trim() ?? '';
  if (sid && sid !== 'default') sp.set('store_id', sid);
  const qs = sp.toString();
  return qs ? `${path}?${qs}` : path;
}

type ModelsFetchFn = (path: string, init?: RequestInit) => Promise<Response>;
interface ModelsPrefetchCall {
  readonly signal: AbortSignal;
  readonly request: ModelsFetchFn;
  readonly onPromote: () => void;
}
const MODELS_PREFETCH_SYMBOL = Symbol.for('imp.prefetch.v1');
const MODELS_PF_TAB_SEL = '[data-part="slot-window-tabs"] [role="tab"][data-tab-id],[data-part="drawer-window-tabs"] [role="tab"][data-tab-id]';
const MODELS_PF_BUCKET_SEL = '[data-part="inspect-btn"][data-bucket-key],[data-part="slot-title-btn"]';

/** Resolved speculative prefetch target inside `<imp-models-quota-view>`. */
export interface ModelsPrefetchTarget {
  readonly kind: 'window' | 'bucket';
  readonly window: QuotaWindowId;
  readonly bucketKey?: string;
  readonly slotsOnly?: boolean;
  readonly url: string;
}

/** Resolves a hovered/focused Models window tab or bucket/slot trigger to its speculative GET target. */
export function resolveModelsPrefetchTarget(
  target: EventTarget | null,
  root: Pick<Node, 'contains'> | null | undefined,
  opts: {
    readonly window: QuotaWindowId;
    readonly activeBucketKey?: string | null;
    readonly detailOpen?: boolean;
    readonly isSharedSlotKey?: (key: string) => boolean;
    readonly storeId?: string;
  },
): ModelsPrefetchTarget | null {
  const node = target as { closest?: (s: string) => HTMLElement | null } | null;
  if (!node || typeof node.closest !== 'function') return null;
  const tab = node.closest(MODELS_PF_TAB_SEL);
  if (tab && (!root || root.contains(tab))) {
    const raw = tab.dataset['tabId']?.trim();
    if (!raw) return null;
    const win = normalizeWindowId(raw);
    if (win === opts.window) return null;
    if (opts.detailOpen && opts.activeBucketKey && tab.closest('[data-part="drawer-window-tabs"]')) {
      const bk = opts.activeBucketKey.trim();
      const slotsOnly = Boolean(opts.isSharedSlotKey?.(bk));
      return {
        kind: 'bucket', window: win, bucketKey: bk, slotsOnly,
        url: withStoreQuery('/api/usage/series', { window: win, bucket: bk, ...(slotsOnly ? { slots_only: '1' } : {}) }, opts.storeId),
      };
    }
    return { kind: 'window', window: win, url: withStoreQuery('/api/quota/summary', { window: win }, opts.storeId) };
  }
  const btn = node.closest(MODELS_PF_BUCKET_SEL);
  if (!btn || (root && !root.contains(btn))) return null;
  const bk = (btn.dataset['bucketKey'] ?? btn.closest<HTMLElement>('[data-bucket-key]')?.dataset['bucketKey'] ?? '').trim();
  if (!bk || (opts.detailOpen && bk === opts.activeBucketKey)) return null;
  const slotsOnly = Boolean(opts.isSharedSlotKey?.(bk));
  return {
    kind: 'bucket', window: opts.window, bucketKey: bk, slotsOnly,
    url: withStoreQuery('/api/usage/series', { window: opts.window, bucket: bk, ...(slotsOnly ? { slots_only: '1' } : {}) }, opts.storeId),
  };
}

function isModelsDirectStoreCandidate(): boolean {
  return Boolean((globalThis as Record<string, unknown>)['__impDirectStoreConfig'])
    || (typeof document !== 'undefined' && Boolean(document.querySelector?.('meta[name="imp-static-shell"][content="1"]')));
}

async function fetchJsonChecked(
  client: ImpClient,
  url: string,
  init: RequestInit,
  label: string,
  doFetch?: ModelsFetchFn,
): Promise<Record<string, unknown>> {
  let data: unknown;
  if (isModelsDirectStoreCandidate()) {
    const ds = await import('./quota_direct_store.js');
    const cfg = await ds.resolveModelsDirectStore(client, init.signal ?? undefined);
    if (cfg) {
      data = await ds.getModelsViaDirectStore(client, cfg, url, init.signal ?? undefined);
      if (!isRecord(data)) throw new Error(`Invalid ${label} response payload`);
      return data;
    }
  }
  if (doFetch) {
    const res = await doFetch(url, init);
    if (!res.ok) throw Object.assign(new Error(`${label} HTTP ${res.status}`), { status: res.status });
    data = await res.json();
  } else {
    data = await client.json<unknown>(url, init);
  }
  if (!isRecord(data)) throw new Error(`Invalid ${label} response payload`);
  return data;
}

interface InFlightGetEntry {
  readonly scope: ModelsCacheScope;
  readonly ac: AbortController;
  readonly promise: Promise<Record<string, unknown>>;
  onPromote?: (() => void) | undefined;
  waiters: number;
  detached: boolean;
}

interface ModelsL1Entry {
  readonly scope: ModelsCacheScope;
  readonly gen: number;
  readonly ver: number | null;
  readonly data: Record<string, unknown>;
  readonly atMs: number;
  cacheRef: ModelsOfflineCacheLike | null;
  persistedInOc: boolean;
}

interface RegisteredModelsSource {
  readonly optDefault: DefaultOverlay;
  getScope(): ModelsCacheScope;
  isActive(): boolean;
  onPurge(): void;
  onAuthWipe(wipedCaches: Set<ModelsOfflineCacheLike>): void;
  reloadFromHost(): Promise<void>;
}

interface ClientModelsStore {
  readonly inFlight: Map<string, InFlightGetEntry>;
  readonly l1: Map<string, ModelsL1Entry>;
  readonly scopeGen: Map<string, number>;
  readonly storeGen: Map<string, number>;
  readonly sources: Set<RegisteredModelsSource>;
  unsubPurge: (() => void) | null;
  purgeBc: BroadcastChannel | null;
}

const clientModelsStores = new WeakMap<ImpClient, ClientModelsStore>();

function getClientModelsStore(client: ImpClient): ClientModelsStore {
  let st = clientModelsStores.get(client);
  if (!st) {
    st = {
      inFlight: new Map(),
      l1: new Map(),
      scopeGen: new Map(),
      storeGen: new Map(),
      sources: new Set(),
      unsubPurge: null,
      purgeBc: null,
    };
    clientModelsStores.set(client, st);
  }
  return st;
}

function getScopeGen(st: ClientModelsStore, scope: ModelsCacheScope): number {
  return (st.scopeGen.get(scope.key) ?? 0) + (st.storeGen.get(scope.storeId) ?? 0);
}

function bumpScopeGen(st: ClientModelsStore, scopeKey: string): void {
  st.scopeGen.set(scopeKey, (st.scopeGen.get(scopeKey) ?? 0) + 1);
}

function hasActiveSource(st: ClientModelsStore, scopeKey?: string, exclude?: RegisteredModelsSource): boolean {
  for (const s of st.sources) {
    if (s === exclude || !s.isActive()) continue;
    if (scopeKey === undefined || s.getScope().key === scopeKey) return true;
  }
  return false;
}

function dropStoreEntries(
  st: ClientModelsStore,
  match: (scope: ModelsCacheScope) => boolean,
  abortInFlight: boolean,
  abortReason?: unknown,
): void {
  for (const [k, e] of [...st.l1]) {
    if (match(e.scope)) st.l1.delete(k);
  }
  for (const [k, e] of [...st.inFlight]) {
    if (!match(e.scope)) continue;
    e.detached = true;
    st.inFlight.delete(k);
    if (abortInFlight || e.waiters === 0) e.ac.abort(abortReason);
  }
}

function bumpAndDrop(
  st: ClientModelsStore,
  match: (scope: ModelsCacheScope) => boolean,
  abortInFlight: boolean,
  seedKey?: string,
  abortReason?: unknown,
): void {
  const bumped = new Set<string>(seedKey !== undefined ? [seedKey] : []);
  for (const e of st.l1.values()) if (match(e.scope)) bumped.add(e.scope.key);
  for (const e of st.inFlight.values()) if (match(e.scope)) bumped.add(e.scope.key);
  for (const s of st.sources) {
    const sc = s.getScope();
    if (match(sc)) bumped.add(sc.key);
  }
  for (const k of bumped) bumpScopeGen(st, k);
  dropStoreEntries(st, match, abortInFlight, abortReason);
}

function syncPurgeSub(st: ClientModelsStore): void {
  const needed = st.inFlight.size > 0 || st.l1.size > 0 || hasActiveSource(st);
  if (needed) {
    if (!st.unsubPurge) {
      const applyPurge = (target: PurgeTarget): void => {
        const match = (sc: ModelsCacheScope): boolean => matchesPurgeTarget(target, sc);
        bumpAndDrop(st, match, true);
        for (const s of [...st.sources]) {
          if (match(s.getScope())) s.onPurge();
        }
        syncPurgeSub(st);
      };
      st.unsubPurge = onCrossTabPurge(applyPurge);
      try {
        if (typeof BroadcastChannel === 'function') {
          const bc = new BroadcastChannel(CACHE_PURGE_CHANNEL);
          (bc as { unref?(): void }).unref?.();
          bc.onmessage = (ev: MessageEvent) => {
            const d: unknown = ev.data;
            if (!isRecord(d)) return;
            const db = trimStr(d['dbName']);
            const iid = trimStr(d['instanceId']);
            if (db) applyPurge(db);
            else if (iid) applyPurge({ instanceId: iid });
          };
          st.purgeBc = bc;
        }
      } catch {
        st.purgeBc = null;
      }
    }
    return;
  }
  if (st.unsubPurge) {
    const off = st.unsubPurge;
    st.unsubPurge = null;
    off();
  }
  if (st.purgeBc) {
    const bc = st.purgeBc;
    st.purgeBc = null;
    try { bc.close(); } catch { /* ignore */ }
  }
}

function invalidateClientModelsCache(
  client: ImpClient,
  filter: { readonly scopeKey?: string; readonly storeId?: string },
): void {
  const st = getClientModelsStore(client);
  if (filter.scopeKey !== undefined) bumpScopeGen(st, filter.scopeKey);
  else if (filter.storeId !== undefined) {
    st.storeGen.set(filter.storeId, (st.storeGen.get(filter.storeId) ?? 0) + 1);
  }
  dropStoreEntries(
    st,
    (sc) =>
      (filter.scopeKey === undefined || sc.key === filter.scopeKey) &&
      (filter.storeId === undefined || sc.storeId === filter.storeId),
    false,
  );
  syncPurgeSub(st);
}

function wipeClientScopeIfUnused(
  client: ImpClient,
  scopeKey: string,
  exclude?: RegisteredModelsSource,
): void {
  const st = clientModelsStores.get(client);
  if (!st || hasActiveSource(st, scopeKey, exclude)) return;
  bumpScopeGen(st, scopeKey);
  dropStoreEntries(st, (sc) => sc.key === scopeKey, false);
  syncPurgeSub(st);
}

function wipeClientAuth(
  client: ImpClient,
  scope: ModelsCacheScope,
  cache?: ModelsOfflineCacheLike | null,
  reason?: unknown,
): void {
  const st = clientModelsStores.get(client);
  const wipedCaches = new Set<ModelsOfflineCacheLike>();
  if (st) {
    const match = (sc: ModelsCacheScope): boolean =>
      sc.instanceId === scope.instanceId &&
      sc.principalHash === scope.principalHash &&
      (!scope.viewer || sc.viewer === scope.viewer);
    bumpAndDrop(st, match, true, scope.key, reason);
    for (const s of [...st.sources]) {
      if (match(s.getScope())) s.onAuthWipe(wipedCaches);
    }
    syncPurgeSub(st);
  }
  if (cache && !wipedCaches.has(cache) && cacheMatchesScope(cache, scope)) {
    wipedCaches.add(cache);
    wipeOfflineCacheForAuth(cache);
  }
}

function readModelsL1(
  st: ClientModelsStore,
  scope: ModelsCacheScope,
  url: string,
  cache: ModelsOfflineCacheLike | null,
  requireFresh: boolean,
  ver: number | null,
): ModelsL1Entry | null {
  const mapKey = `${scope.key}\0${url}`;
  const entry = st.l1.get(mapKey);
  if (!entry) return null;
  if (entry.gen !== getScopeGen(st, scope)) {
    st.l1.delete(mapKey);
    return null;
  }
  if (
    entry.persistedInOc &&
    entry.cacheRef !== null &&
    (entry.cacheRef !== cache || (typeof cache.peekPage === 'function' && peekQuotaCache(cache, scope) === null))
  ) {
    st.l1.delete(mapKey);
    return null;
  }
  if (requireFresh) {
    if (entry.ver !== ver || Date.now() - entry.atMs > MODELS_L1_FRESH_MS) return null;
  }
  return entry;
}

function writeModelsL1(
  st: ClientModelsStore,
  scope: ModelsCacheScope,
  url: string,
  gen: number,
  ver: number | null,
  data: Record<string, unknown>,
): ModelsL1Entry | null {
  if (data['warming'] === true || gen !== getScopeGen(st, scope)) return null;
  const entry: ModelsL1Entry = {
    scope,
    gen,
    ver,
    data,
    atMs: Date.now(),
    cacheRef: null,
    persistedInOc: false,
  };
  st.l1.set(`${scope.key}\0${url}`, entry);
  syncPurgeSub(st);
  return entry;
}

function singleFlightGet(
  client: ImpClient,
  scope: ModelsCacheScope,
  url: string,
  label: string,
  opts?: {
    readonly signal?: AbortSignal;
    readonly bypassInFlight?: boolean;
    readonly cache?: ModelsOfflineCacheLike | null;
    readonly request?: ModelsFetchFn;
    readonly onPromote?: () => void;
  },
): Promise<Record<string, unknown>> {
  const callerSig = opts?.signal;
  if (callerSig?.aborted) return Promise.reject(makeAbortError());
  const st = getClientModelsStore(client);
  const mapKey = `${scope.key}\0${url}`;
  let entry = st.inFlight.get(mapKey);
  if (opts?.bypassInFlight && entry) {
    entry.detached = true;
    st.inFlight.delete(mapKey);
    entry = undefined;
  }
  if (!entry || entry.detached || entry.ac.signal.aborted) {
    const ac = new AbortController();
    let created!: InFlightGetEntry;
    const promise = fetchJsonChecked(client, url, { cache: 'no-cache', signal: ac.signal }, label, opts?.request).then(
      (data) => {
        if (st.inFlight.get(mapKey) === created) st.inFlight.delete(mapKey);
        syncPurgeSub(st);
        return data;
      },
      (err: unknown) => {
        if (st.inFlight.get(mapKey) === created) st.inFlight.delete(mapKey);
        if ((!ac.signal.aborted || (opts?.request && !created.detached)) && isAuthError(err)) {
          wipeClientAuth(client, scope, opts?.cache, err);
        }
        syncPurgeSub(st);
        throw err;
      },
    );
    promise.catch(() => undefined);
    created = { scope, ac, promise, onPromote: opts?.request ? opts.onPromote : undefined, waiters: 0, detached: false };
    entry = created;
    st.inFlight.set(mapKey, entry);
    syncPurgeSub(st);
  }
  const active = entry;
  active.waiters += 1;
  if (!opts?.request && active.onPromote) { const fn = active.onPromote; active.onPromote = undefined; fn(); }
  return new Promise<Record<string, unknown>>((resolve, reject) => {
    let done = false;
    const onAbort = (): void => {
      if (done) return;
      done = true;
      callerSig?.removeEventListener('abort', onAbort);
      active.ac.signal.removeEventListener('abort', onAbort);
      active.waiters = Math.max(0, active.waiters - 1);
      if (active.waiters === 0) {
        active.detached = true;
        if (st.inFlight.get(mapKey) === active) st.inFlight.delete(mapKey);
        if (!active.ac.signal.aborted) active.ac.abort();
        syncPurgeSub(st);
      }
      const reason =
        !callerSig?.aborted && active.ac.signal.aborted && isAuthError(active.ac.signal.reason)
          ? active.ac.signal.reason
          : makeAbortError();
      reject(reason);
    };
    callerSig?.addEventListener('abort', onAbort, { once: true });
    active.ac.signal.addEventListener('abort', onAbort, { once: true });
    const finish = (): boolean => {
      if (done) return false;
      done = true;
      callerSig?.removeEventListener('abort', onAbort);
      active.ac.signal.removeEventListener('abort', onAbort);
      active.waiters = Math.max(0, active.waiters - 1);
      return true;
    };
    active.promise.then(
      (data) => { if (finish()) resolve(data); },
      (err: unknown) => { if (finish()) reject(err); },
    );
  });
}

/** Creates an `ImpClient`-backed `QuotaTransport` over `/api/quota/summary`, `/api/models/catalog`, `/api/usage/series`, and `/api/models/refresh`. */
export function createHttpQuotaTransport(opts: HttpQuotaTransportOptions = {}): QuotaTransport {
  const fixedClient = opts.client ?? null;
  const resolveClient = (): ImpClient => fixedClient ?? getDefaultImpClient();
  const resolveCtx = (): { cl: ImpClient; scope: ModelsCacheScope; cache: ModelsOfflineCacheLike | null } => {
    const cl = resolveClient();
    const rawCache = getModelsOfflineCache(opts.offlineCache);
    const scope = resolveModelsScope(cl, rawCache, opts);
    return { cl, scope, cache: cacheMatchesScope(rawCache, scope) ? rawCache : null };
  };
  return {
    async load(window, sig) {
      const { cl, scope, cache } = resolveCtx();
      const summaryUrl = withStoreQuery('/api/quota/summary', { window }, scope.storeId);
      const catalogUrl = withStoreQuery('/api/models/catalog', CATALOG_QUERY, scope.storeId);
      const reqOpts = { cache, ...(sig ? { signal: sig } : {}) };
      const [summary, catalog] = await Promise.all([
        singleFlightGet(cl, scope, summaryUrl, 'GET /api/quota/summary', reqOpts),
        singleFlightGet(cl, scope, catalogUrl, 'GET /api/models/catalog', reqOpts),
      ]);
      const baseRouting = extractRoutingFromRow(opts.getRouting?.());
      const defaultModel =
        trimStr(summary['default_model']) ||
        trimStr(catalog['default_model']) ||
        baseRouting?.defaultModel ||
        null;
      return {
        profiles: recordList(summary['quota_profiles']),
        models: recordList(catalog['models']),
        snapshots: [],
        usage: [],
        routing: {
          ...baseRouting,
          defaultModel,
        },
      };
    },
    async loadBucketHistory(bucketKey, window, sig) {
      const { cl, scope, cache } = resolveCtx();
      const url = withStoreQuery('/api/usage/series', { window, bucket: bucketKey }, scope.storeId);
      const data = await singleFlightGet(cl, scope, url, 'GET /api/usage/series', {
        cache,
        ...(sig ? { signal: sig } : {}),
      });
      return {
        snapshots: recordList(data['quota_snapshots']),
        profiles: recordList(data['quota_profiles']),
      };
    },
    async refresh(sig) {
      const { cl, scope, cache } = resolveCtx();
      const url = withStoreQuery('/api/models/refresh', {}, scope.storeId);
      try {
        if (isModelsDirectStoreCandidate()) {
          const ds = await import('./quota_direct_store.js');
          const cfg = await ds.resolveModelsDirectStore(cl, sig);
          if (cfg) {
            await ds.refreshModelsViaDirectStore(cl, cfg, { storeId: scope.storeId, force: true, ...(sig ? { signal: sig } : {}) });
            invalidateClientModelsCache(cl, { scopeKey: scope.key });
            return;
          }
        }
        await cl.json<unknown>(url, {
          method: 'POST',
          headers: { 'content-type': 'application/json' },
          body: '{}',
          ...(sig ? { signal: sig } : {}),
        });
      } catch (err) {
        if (!sig?.aborted && isAuthError(err)) wipeClientAuth(cl, scope, cache);
        throw err;
      }
      invalidateClientModelsCache(cl, { scopeKey: scope.key });
    },
  };
}

export interface RegisterModelsWidgetsOptions {
  readonly now?: () => number;
  readonly tickMs?: number;
  readonly replace?: boolean;
  readonly signal?: AbortSignal;
  readonly client?: ImpClient;
  readonly quotaVersion?: ReadonlySignal<number>;
  readonly catalogVersion?: ReadonlySignal<number>;
  readonly getStoreId?: () => string;
  readonly getInstanceId?: () => string;
  readonly getPrincipalHash?: () => string;
  readonly getViewerUserName?: () => string;
  readonly offlineCache?: ModelsOfflineCacheLike | null;
  readonly prefetch?: PrefetchScheduler;
  readonly sync?: ReadonlySignal<ModelsSyncLike>;
  readonly omnibox?: ImpOmnibox | null;
  readonly registerOmniboxProvider?: (provider: OmniboxProvider, signal: AbortSignal) => void;
  readonly registerOmnibox?: boolean;
  readonly keyEngine?: Pick<KeyEngine, 'chordsFor'>;
  readonly getRouting?: () => JsonObject | undefined;
  readonly routingVersion?: ReadonlySignal<number>;
  readonly readOnly?: boolean;
  readonly onNavigate?: (detail: QuotaNavigateDetail) => void;
  readonly onRefresh?: () => Promise<void> | void;
  readonly onSetDefaultModel?: (modelId: string, previousModelId: string | null) => Promise<void> | void;
  readonly notify?: boolean;
  readonly isOffline?: () => boolean;
  readonly isAuthRequired?: () => boolean;
  readonly document?: Document | null;
  readonly reactiveMinIntervalMs?: number;
}

/** Domain-free plugin widget host interface passed by any v2 shell (`clients/web/core/widgets.ts`). */
export interface ModelsPluginWidgetHost {
  readonly signal: AbortSignal;
  readonly document?: Document;
  readonly client?: ImpClient;
  readonly state?: { readonly sync?: ReadonlySignal<ModelsSyncLike> };
  readonly offlineCache?: ModelsOfflineCacheLike | null;
  readonly prefetch?: PrefetchScheduler;
  readonly quotaVersion?: ReadonlySignal<number>;
  readonly catalogVersion?: ReadonlySignal<number>;
  readonly getStoreId?: () => string;
  readonly getInstanceId?: () => string;
  readonly getPrincipalHash?: () => string;
  readonly getViewerUserName?: () => string;
  readonly omnibox?: ImpOmnibox | null;
  readonly readOnly?: boolean;
  readonly routingVersion?: ReadonlySignal<number>;
  readonly getSetting?: (path: string) => unknown;
  readonly registerOmniboxProvider?: (provider: OmniboxProvider, signal: AbortSignal) => void;
  readonly omniboxConfig?: { readonly enabled?: boolean };
  readonly keyEngine?: Pick<KeyEngine, 'chordsFor'>;
  readonly registerChromeWidget?: (spec: {
    readonly id: 'quota';
    readonly widgetId: string;
    readonly slot?: string;
    readonly order: number;
    readonly icon: string;
    readonly ariaLabel: string;
    readonly viewId: string;
  }) => void;
  readonly navigate?: (params: Readonly<Record<string, string>>, opts?: { readonly replace?: boolean }) => void;
}

export interface ModelsQuotaControllerOptions {
  readonly transport: QuotaTransport;
  readonly now?: () => number;
  readonly initialWindow?: QuotaWindowId;
  readonly pollIntervalMs?: number;
  readonly onNavigate?: (detail: QuotaNavigateDetail) => void;
  readonly onSetDefaultModel?: (modelId: string, previousModelId: string | null) => Promise<void> | void;
  readonly notify?: boolean;
}

export interface ModelsQuotaController {
  readonly snapshot: Signal<QuotaSnapshot>;
  readonly loading: Signal<boolean>;
  readonly refreshing: Signal<boolean>;
  readonly error: Signal<string>;
  readonly window: Signal<QuotaWindowId>;
  readonly omniboxProvider: OmniboxProvider;
  reload(window?: QuotaWindowId): Promise<QuotaSnapshot>;
  refresh(): Promise<QuotaSnapshot>;
  setDefaultModel(modelId: string, previousModelId?: string | null): Promise<void>;
  navigate(detail: QuotaNavigateDetail): void;
  bindPill(pill: ImpModelsQuotaPill, signal: AbortSignal): void;
  bindView(view: ImpModelsQuotaView, signal: AbortSignal): void;
  dispose(): void;
}

/** Reactive chrome-slot indicator shape matching `specs/workbench.md` §2.2 for passive top-right `quota` slot. */
export interface QuotaChromeIndicator {
  readonly severity: QuotaSeverity;
  readonly marker: QuotaSnapshot['pill']['marker'];
  readonly label: string;
  readonly tooltip: string;
}

interface StateFeed {
  readonly snapshot: Signal<QuotaSnapshot>;
  readonly loading: Signal<boolean>;
  readonly error: Signal<string>;
  readonly offline: ReadonlySignal<boolean>;
  readonly window: Signal<QuotaWindowId>;
  readonly optDefault: DefaultOverlay;
  readonly historyLoading?: ReadonlySignal<boolean>;
  readonly historyError?: ReadonlySignal<string>;
  setRefreshError(message: string): void;
  recompute(): QuotaSnapshot;
  reloadNow?(): Promise<void>;
  onAuthRequired?(): void;
  ensureBucketHistory?(bucketKey: string, window: QuotaWindowId, slotsOnly?: boolean): Promise<void>;
  ensureSlotsHistory?(window: QuotaWindowId, force?: boolean): Promise<void>;
}

function isSyncAuthRequired(sync: unknown): boolean {
  return isRecord(sync) && (sync['authRequired'] === true || sync['phase'] === 'paused_auth');
}

function isModelsSyncOffline(sync: unknown): boolean {
  if (!isRecord(sync)) return false;
  const phase = sync['phase'];
  return phase === 'offline' || phase === 'reconnecting' || isSyncAuthRequired(sync);
}

function makeOfflineOneWayError(): Error & { code: 'E_OFFLINE_ONE_WAY' } {
  return Object.assign(new Error(UNAVAILABLE_OFFLINE), { code: 'E_OFFLINE_ONE_WAY' as const });
}

function safeQueryTable(
  state: UiState,
  table: string,
  signal: AbortSignal,
  extra?: Pick<TableQuerySpec, 'orderBy' | 'limit'>,
): () => QueryResult | null {
  if (!state.queryTable) return () => null;
  try {
    const sig = state.queryTable({ kind: 'table', table, ...extra }, { signal });
    return () => {
      try {
        return sig.value;
      } catch {
        return null;
      }
    };
  } catch {
    return () => null;
  }
}

function extractRoutingFromRow(row: JsonObject | undefined): RoutingContext | undefined {
  if (!row || !isRecord(row)) return undefined;
  const src = isRecord(row['models']) ? row['models'] : row;
  const isStr = (x: unknown): x is string => typeof x === 'string';
  const strArr = (v: unknown): string[] | null => (Array.isArray(v) ? v.filter(isStr) : null);
  const defaultModel = [src['default'], src['default_model'], src['defaultModel']].find(isStr) ?? null;
  const fallbacks = strArr(src['fallbacks']) ?? [];
  const disabledProviders =
    strArr(src['disabled_providers'])
    ?? strArr(src['blocked_providers'])
    ?? (isRecord(src['policy']) ? strArr(src['policy']['blocked_providers']) : null)
    ?? [];
  const vmRaw = isRecord(src['virtual_models'])
    ? src['virtual_models']
    : isRecord(src['virtualModels'])
      ? src['virtualModels']
      : null;
  let virtualTargets: string[] | undefined;
  if (vmRaw) {
    const set = new Set<string>();
    for (const v of Object.values(vmRaw)) {
      for (const x of strArr(v) ?? []) set.add(x);
    }
    if (set.size > 0) virtualTargets = [...set];
  }
  const quotaDial = trimStr(src['quota_dial']) || null;
  return {
    defaultModel,
    fallbacks,
    disabledProviders,
    ...(virtualTargets ? { virtualTargets } : {}),
    ...(quotaDial ? { quotaDial } : {}),
  };
}

function mergeRouting(base: RoutingContext | undefined, defaultModel: string | null): RoutingContext | undefined {
  return base || defaultModel
    ? { fallbacks: [], disabledProviders: [], ...base, defaultModel }
    : undefined;
}

interface HttpQuotaFeedSource {
  readonly window: Signal<QuotaWindowId>;
  readonly buckets: Signal<readonly Record<string, unknown>[]>;
  readonly models: Signal<readonly Record<string, unknown>[]>;
  readonly historySamples: Signal<readonly Record<string, unknown>[]>;
  readonly historyBuckets: Signal<readonly Record<string, unknown>[]>;
  readonly historyRollups: Signal<readonly Record<string, unknown>[]>;
  readonly historyLoading: Signal<boolean>;
  readonly historyError: Signal<string>;
  readonly defaultModel: Signal<string | null>;
  readonly optDefault: DefaultOverlay;
  readonly hasLoaded: Signal<boolean>;
  readonly loading: Signal<boolean>;
  readonly fetchError: Signal<string>;
  reload(opts?: { readonly window?: QuotaWindowId; readonly includeCatalog?: boolean }): Promise<void>;
  onReconnect(): void;
  observeSync(sync: unknown, triggerLoad?: boolean): void;
  handleAuthRequired(): void;
  syncScopeAndLoad(): void;
  waitReady(signal?: AbortSignal): Promise<void>;
  ensureBucketHistory(bucketKey: string, window: QuotaWindowId, slotsOnly?: boolean, pf?: ModelsPrefetchCall): Promise<void>;
  ensureSlotsHistory(window: QuotaWindowId, force?: boolean): Promise<void>;
  isActive(): boolean;
  retain(): () => void;
}

interface ActiveFeedLoad {
  readonly scopeKey: string;
  readonly win: QuotaWindowId;
  readonly qVer: number;
  readonly cVer: number;
  readonly gen: number;
  readonly wantSummary: boolean;
  readonly wantCatalog: boolean;
  readonly force: boolean;
  readonly bypassed: boolean;
  readonly offline: boolean;
  readonly promise: Promise<void>;
}

/** Creates the scoped HTTP-backed quota/catalog feed source shared by Models widgets. */
export function createHttpQuotaFeedSource(opts: {
  readonly client: ImpClient;
  readonly getStoreId?: () => string;
  readonly getInstanceId?: () => string;
  readonly getPrincipalHash?: () => string;
  readonly getViewerUserName?: () => string;
  readonly offlineCache?: ModelsOfflineCacheLike | null;
  readonly sync?: ReadonlySignal<ModelsSyncLike>;
  readonly quotaVersion?: ReadonlySignal<number>;
  readonly catalogVersion?: ReadonlySignal<number>;
  readonly initialWindow?: QuotaWindowId;
  readonly signal?: AbortSignal;
  readonly isOffline?: () => boolean;
  readonly isAuthRequired?: () => boolean;
  readonly document?: Document | null;
  readonly reactiveMinIntervalMs?: number;
}): HttpQuotaFeedSource {
  const st = getClientModelsStore(opts.client);
  const winSig = signal<QuotaWindowId>(opts.initialWindow ?? DEFAULT_QUOTA_WINDOW);
  const bucketsSig = signal<readonly Record<string, unknown>[]>([]);
  const modelsSig = signal<readonly Record<string, unknown>[]>([]);
  const historySamplesSig = signal<readonly Record<string, unknown>[]>([]);
  const historyBucketsSig = signal<readonly Record<string, unknown>[]>([]);
  const historyRollupsSig = signal<readonly Record<string, unknown>[]>([]);
  const historyLoadingSig = signal<boolean>(false);
  const historyErrorSig = signal<string>('');
  const defaultModelSig = signal<string | null>(null);
  const optDefault = createDefaultOverlay();
  const hasLoadedSig = signal<boolean>(false);
  const loadingSig = signal<boolean>(true);
  const fetchErrorSig = signal<string>('');

  const SLOTS_HISTORY_KEY = '\0slots';
  const historyByBucket = new Map<
    string,
    {
      readonly key: string;
      readonly samples: readonly Record<string, unknown>[];
      readonly bucketRows: readonly Record<string, unknown>[];
      readonly rollups: readonly Record<string, unknown>[];
    }
  >();
  interface HistoryFlight {
    readonly promise: Promise<void>;
    readonly sig: AbortSignal;
    onPromote?: (() => void) | undefined;
  }
  const historyInFlight = new Map<string, HistoryFlight>();
  let seriesTail: Promise<void> | null = null;
  let slotsHistoryActive: { readonly key: string; readonly promise: Promise<void> } | null = null;
  let slotsHistoryPending: { readonly win: QuotaWindowId; readonly force: boolean } | null = null;
  let slotsHistoryFailedKey = '';
  const enqueueSeries = (fn: () => Promise<void>): Promise<void> => {
    const prev = seriesTail;
    const next = prev ? prev.then(fn, fn) : fn();
    const settled = next.then(() => undefined, () => undefined);
    seriesTail = settled;
    void settled.then(() => {
      if (seriesTail === settled) seriesTail = null;
    });
    return next;
  };
  const visDoc = opts.document !== undefined
    ? opts.document
    : (typeof document !== 'undefined' ? document : null);
  const minIntervalMs = Math.max(0, opts.reactiveMinIntervalMs ?? QUOTA_REACTIVE_MIN_INTERVAL_MS);
  const debounceMs = Math.min(MODELS_QUOTA_EVENT_DEBOUNCE_MS, minIntervalMs);
  const isDocHidden = (): boolean => visDoc?.visibilityState === 'hidden';
  let observedStoreId = trimStr(opts.sync?.peek()?.storeId);
  let observedAuth = isSyncAuthRequired(opts.sync?.peek());
  let observedOffline = isModelsSyncOffline(opts.sync?.peek());
  const scopeResolvers: ModelsScopeResolvers = {
    ...(opts.getStoreId ? { getStoreId: opts.getStoreId } : {}),
    fallbackStoreId: () => trimStr(opts.sync?.peek()?.storeId) || observedStoreId || undefined,
    ...(opts.getInstanceId ? { getInstanceId: opts.getInstanceId } : {}),
    ...(opts.getPrincipalHash ? { getPrincipalHash: opts.getPrincipalHash } : {}),
    ...(opts.getViewerUserName ? { getViewerUserName: opts.getViewerUserName } : {}),
  };
  const readCtx = (): {
    rawCache: ModelsOfflineCacheLike | null;
    scope: ModelsCacheScope;
    cache: ModelsOfflineCacheLike | null;
  } => {
    const rawCache = getModelsOfflineCache(opts.offlineCache);
    const scope = resolveModelsScope(opts.client, rawCache, scopeResolvers);
    return { rawCache, scope, cache: cacheMatchesScope(rawCache, scope) ? rawCache : null };
  };

  let lastCacheRef: ModelsOfflineCacheLike | null = getModelsOfflineCache(opts.offlineCache);
  let activeScope: ModelsCacheScope = resolveModelsScope(opts.client, lastCacheRef, scopeResolvers);
  let ocPersistedRef: ModelsOfflineCacheLike | null = null;
  let refCount = 0;
  let disposed = Boolean(opts.signal?.aborted);
  let authWiped = false;
  let epoch = 0;
  let lifeAc: AbortController | null = null;
  let stopWatch: (() => void) | null = null;
  let loadSeq = 0;
  let loadAc: AbortController | null = null;
  let historyAc: AbortController | null = null;
  let inFlight: ActiveFeedLoad | null = null;
  let hasLoadedSummary = false;
  let hasLoadedCatalog = false;
  let lastSummaryDefault = '';
  let lastCatalogDefault = '';
  let lastCatalogVersion = -1;
  let lastQuotaVersion = -1;
  let lastSummaryGen = -1;
  let lastCatalogGen = -1;
  let lastSummaryKey = '';
  let lastLoadStartedAt = 0;
  let debounceTimer: ReturnType<typeof setTimeout> | null = null;
  let debounceStartedAt = 0;
  let pendingForce = false;
  let pendingCatalog = false;
  let pendingReactive = false;
  let hiddenDirty = false;
  let trailing: { force: boolean; includeCatalog: boolean } | null = null;
  let trailingResolvers: Array<() => void> = [];

  const isAuthReq = (): boolean =>
    Boolean(opts.isAuthRequired?.()) || observedAuth || isSyncAuthRequired(opts.sync?.peek());
  const isOffline = (): boolean =>
    Boolean(opts.isOffline?.()) ||
    isAuthReq() ||
    isModelsSyncOffline(opts.sync?.peek()) ||
    (!opts.isOffline && !opts.sync && observedOffline);
  const qL1Ver = (v: number): number | null => (opts.quotaVersion ? v : null);
  const cL1Ver = (v: number): number | null => (opts.catalogVersion ? v : null);

  const flushTrailingResolvers = (): void => {
    if (trailingResolvers.length === 0) return;
    const list = trailingResolvers;
    trailingResolvers = [];
    for (const r of list) r();
  };

  const clearDebounce = (): void => {
    if (debounceTimer !== null) {
      clearTimeout(debounceTimer);
      debounceTimer = null;
    }
    debounceStartedAt = 0;
    pendingForce = false;
    pendingCatalog = false;
    pendingReactive = false;
  };

  const rebuildHistorySignals = (): void => {
    const samples: Record<string, unknown>[] = [];
    const seenSamples = new Set<string>();
    const bucketsByKey = new Map<string, Record<string, unknown>>();
    const rollupsBySlot = new Map<string, Record<string, unknown>>();
    const ordered = [
      ...(historyByBucket.has(SLOTS_HISTORY_KEY) ? [historyByBucket.get(SLOTS_HISTORY_KEY)!] : []),
      ...[...historyByBucket.entries()].filter(([k]) => k !== SLOTS_HISTORY_KEY).map(([, v]) => v),
    ];
    for (const entry of ordered) {
      for (const s of entry.samples) {
        const bk = trimStr(s['bucket_key']);
        const cid = trimStr(s['constraint_id']);
        const ts = typeof s['ts_ms'] === 'number' ? String(s['ts_ms']) : '';
        const sid = trimStr(s['id']);
        const pk = bk && ts ? `${bk}\0${cid}\0${ts}` : sid ? `id\0${sid}` : '';
        if (pk) {
          if (seenSamples.has(pk)) continue;
          seenSamples.add(pk);
        }
        samples.push(s);
      }
      for (const b of entry.bucketRows) {
        const k = trimStr(b['bucket_key']);
        if (!k) continue;
        const prev = bucketsByKey.get(k);
        bucketsByKey.set(k, prev ? mergeBucketHistoryDetails(prev, b) : b);
      }
      for (const sr of entry.rollups) {
        const sid = trimStr(sr['slot_id']);
        if (sid) rollupsBySlot.set(sid, sr);
      }
    }
    batch(() => {
      historySamplesSig.value = samples;
      historyBucketsSig.value = [...bucketsByKey.values()];
      historyRollupsSig.value = [...rollupsBySlot.values()];
    });
  };

  const wipeLocal = (nextLoading: boolean, nextError: string): void => {
    epoch += 1;
    loadSeq += 1;
    clearDebounce();
    trailing = null;
    flushTrailingResolvers();
    const prevLoad = loadAc;
    loadAc = null;
    inFlight = null;
    prevLoad?.abort();
    const prevHist = historyAc;
    historyAc = null;
    historyInFlight.clear();
    seriesTail = null;
    slotsHistoryActive = null;
    slotsHistoryPending = null;
    slotsHistoryFailedKey = '';
    prevHist?.abort();
    historyByBucket.clear();
    ocPersistedRef = null;
    hasLoadedSummary = false;
    hasLoadedCatalog = false;
    lastSummaryDefault = '';
    lastCatalogDefault = '';
    lastCatalogVersion = -1;
    lastQuotaVersion = -1;
    lastSummaryGen = -1;
    lastCatalogGen = -1;
    lastSummaryKey = '';
    lastLoadStartedAt = 0;
    hiddenDirty = false;
    batch(() => {
      if (bucketsSig.peek().length > 0) bucketsSig.value = [];
      if (modelsSig.peek().length > 0) modelsSig.value = [];
      if (historySamplesSig.peek().length > 0) historySamplesSig.value = [];
      if (historyBucketsSig.peek().length > 0) historyBucketsSig.value = [];
      if (historyRollupsSig.peek().length > 0) historyRollupsSig.value = [];
      historyLoadingSig.value = false;
      historyErrorSig.value = '';
      defaultModelSig.value = null;
      optDefault.clear();
      hasLoadedSig.value = false;
      loadingSig.value = nextLoading;
      fetchErrorSig.value = nextError;
    });
  };

  const applyCachedPayload = (payload: unknown, scope: ModelsCacheScope): boolean => {
    if (!isRecord(payload)) return false;
    if (typeof payload['store_id'] === 'string' && payload['store_id'].trim() !== scope.storeId) return false;
    if (typeof payload['instance_id'] === 'string' && payload['instance_id'].trim() !== scope.instanceId) return false;
    if (typeof payload['principal_hash'] === 'string' && payload['principal_hash'].trim() !== scope.principalHash) {
      return false;
    }
    if (typeof payload['viewer'] === 'string' && payload['viewer'].trim() !== scope.viewer) return false;
    const cBuckets = recordList(payload['quota_profiles']);
    const cModels = recordList(payload['models']);
    if (cBuckets.length === 0 && cModels.length === 0) return false;
    const cDefault = trimStr(payload['default_model']) || null;
    batch(() => {
      bucketsSig.value = cBuckets;
      modelsSig.value = cModels;
      defaultModelSig.value = cDefault;
      hasLoadedSig.value = true;
      loadingSig.value = false;
      fetchErrorSig.value = '';
    });
    return true;
  };

  const syncScope = (checkOcDrop: boolean): boolean => {
    const { rawCache, scope, cache } = readCtx();
    const prevScope = activeScope;
    const scopeChanged = scope.key !== prevScope.key;
    const cacheSwapped = lastCacheRef !== null && rawCache !== lastCacheRef;
    const ocDropped =
      checkOcDrop &&
      ocPersistedRef !== null &&
      (ocPersistedRef !== cache || (typeof cache.peekPage === 'function' && peekQuotaCache(cache, scope) === null));
    activeScope = scope;
    lastCacheRef = rawCache;
    if (scopeChanged || cacheSwapped || ocDropped) {
      wipeLocal(!isAuthReq(), isAuthReq() ? AUTH_REQUIRED_ERROR : '');
      if (scopeChanged || cacheSwapped) {
        wipeClientScopeIfUnused(opts.client, prevScope.key, regSource);
      }
      if (ocDropped && !scopeChanged) {
        invalidateClientModelsCache(opts.client, { scopeKey: scope.key });
      }
      return true;
    }
    return false;
  };

  const hydrateSync = (win: QuotaWindowId): boolean => {
    if (disposed || isAuthReq() || hasLoadedSig.peek()) return false;
    const { scope, cache } = readCtx();
    const summaryUrl = withStoreQuery('/api/quota/summary', { window: win }, scope.storeId);
    const catalogUrl = withStoreQuery('/api/models/catalog', CATALOG_QUERY, scope.storeId);
    const sumL1 = readModelsL1(st, scope, summaryUrl, cache, false, null);
    const catL1 = readModelsL1(st, scope, catalogUrl, cache, false, null);
    const applyL1 = (): boolean => {
      if (!sumL1 && !catL1) return false;
      const lBuckets = sumL1 ? recordList(sumL1.data['quota_profiles']) : [];
      const lModels = catL1 ? recordList(catL1.data['models']) : [];
      if (lBuckets.length === 0 && lModels.length === 0) return false;
      const lDefault = trimStr(sumL1?.data['default_model']) || trimStr(catL1?.data['default_model']) || null;
      if (sumL1?.persistedInOc && sumL1.cacheRef === cache) ocPersistedRef = cache;
      batch(() => {
        bucketsSig.value = lBuckets;
        modelsSig.value = lModels;
        defaultModelSig.value = lDefault;
        hasLoadedSig.value = true;
        loadingSig.value = false;
        fetchErrorSig.value = '';
      });
      return true;
    };
    if (sumL1 && catL1 && applyL1()) return true;
    const hit = peekQuotaCache(cache, scope);
    if (hit && applyCachedPayload(hit.payload, scope)) {
      ocPersistedRef = cache;
      return true;
    }
    return applyL1();
  };

  const handleAuthRequired = (): void => {
    const { scope, cache } = readCtx();
    if (authWiped && !hasLoadedSig.peek() && !inFlight && !optDefault.model.peek() && fetchErrorSig.peek() === AUTH_REQUIRED_ERROR) {
      return;
    }
    wipeClientAuth(opts.client, scope, cache);
    if (!authWiped) {
      authWiped = true;
      wipeLocal(false, AUTH_REQUIRED_ERROR);
    }
  };

  const flushScheduled = (): void => {
    debounceTimer = null;
    debounceStartedAt = 0;
    if (disposed || refCount === 0 || isAuthReq()) {
      pendingForce = false;
      pendingCatalog = false;
      pendingReactive = false;
      flushTrailingResolvers();
      return;
    }
    if (isDocHidden()) {
      hiddenDirty = true;
      pendingReactive = false;
      return;
    }
    const win = winSig.peek();
    if (
      inFlight &&
      !inFlight.offline &&
      inFlight.scopeKey === activeScope.key &&
      inFlight.win === win &&
      loadAc &&
      !loadAc.signal.aborted
    ) {
      pendingReactive = true;
      return;
    }
    const force = pendingForce;
    const includeCatalog = pendingCatalog;
    pendingForce = false;
    pendingCatalog = false;
    pendingReactive = false;
    hiddenDirty = false;
    void runLoad({ window: win, force, includeCatalog });
  };

  const scheduleRefresh = (req?: {
    readonly force?: boolean;
    readonly includeCatalog?: boolean;
    readonly immediate?: boolean;
  }): void => {
    if (disposed || refCount === 0 || isAuthReq()) return;
    if (req?.force) pendingForce = true;
    if (req?.includeCatalog) pendingCatalog = true;
    const win = winSig.peek();
    const qVer = opts.quotaVersion?.peek() ?? 0;
    const cVer = opts.catalogVersion?.peek() ?? 0;
    const curGen = getScopeGen(st, activeScope);
    const upToDate =
      !pendingForce &&
      !pendingCatalog &&
      hasLoadedSummary &&
      hasLoadedCatalog &&
      lastSummaryKey === `${activeScope.key}\0${win}` &&
      qVer === lastQuotaVersion &&
      cVer === lastCatalogVersion &&
      curGen === lastSummaryGen &&
      curGen === lastCatalogGen;
    if (upToDate) {
      clearDebounce();
      return;
    }
    if (isDocHidden()) {
      if (debounceTimer !== null) {
        clearTimeout(debounceTimer);
        debounceTimer = null;
      }
      debounceStartedAt = 0;
      pendingReactive = false;
      hiddenDirty = true;
      return;
    }
    const nowMs = Date.now();
    if (debounceStartedAt === 0) debounceStartedAt = nowMs;
    const debDelay = req?.immediate
      ? 0
      : Math.min(debounceMs, Math.max(0, MODELS_QUOTA_EVENT_MAX_WAIT_MS - (nowMs - debounceStartedAt)));
    const minWait =
      minIntervalMs > 0 && lastLoadStartedAt > 0
        ? Math.max(0, minIntervalMs - (nowMs - lastLoadStartedAt))
        : 0;
    const delay = Math.max(debDelay, minWait);
    if (debounceTimer !== null) clearTimeout(debounceTimer);
    if (delay === 0 && req?.immediate) {
      flushScheduled();
      return;
    }
    debounceTimer = setTimeout(flushScheduled, delay);
  };

  const runLoad = (req?: {
    readonly window?: QuotaWindowId;
    readonly includeCatalog?: boolean;
    readonly force?: boolean;
    readonly bypassInFlight?: boolean;
  }): Promise<void> => {
    if (disposed) return Promise.resolve();
    if (isAuthReq()) {
      handleAuthRequired();
      return Promise.resolve();
    }
    authWiped = false;
    syncScope(true);
    const { scope, cache } = readCtx();
    const win = req?.window ?? winSig.peek();
    const force = req?.force === true;
    const bypassInFlight = req?.bypassInFlight === true;
    if (bypassInFlight) {
      const preGen = getScopeGen(st, scope);
      const preQ = opts.quotaVersion?.peek() ?? 0;
      const preC = opts.catalogVersion?.peek() ?? 0;
      const preWantCat =
        req?.includeCatalog === true || !hasLoadedCatalog || preC !== lastCatalogVersion || preGen !== lastCatalogGen;
      if (
        inFlight &&
        !inFlight.offline &&
        inFlight.bypassed &&
        inFlight.scopeKey === scope.key &&
        inFlight.win === win &&
        inFlight.gen === preGen &&
        inFlight.wantSummary &&
        inFlight.qVer >= preQ &&
        (!preWantCat || (inFlight.wantCatalog && inFlight.cVer >= preC)) &&
        loadAc &&
        !loadAc.signal.aborted
      ) {
        return inFlight.promise;
      }
      clearDebounce();
      trailing = null;
      const prev = loadAc;
      loadAc = null;
      inFlight = null;
      prev?.abort();
      invalidateClientModelsCache(opts.client, { scopeKey: scope.key });
    }
    if (!hasLoadedSig.peek() && !bypassInFlight) hydrateSync(win);

    const qVer = opts.quotaVersion?.peek() ?? 0;
    const cVer = opts.catalogVersion?.peek() ?? 0;
    const curGen = getScopeGen(st, scope);
    const summaryKey = `${scope.key}\0${win}`;
    const wantSummary =
      force || !hasLoadedSummary || summaryKey !== lastSummaryKey || qVer !== lastQuotaVersion || curGen !== lastSummaryGen;
    const wantCatalog =
      req?.includeCatalog === true || !hasLoadedCatalog || cVer !== lastCatalogVersion || curGen !== lastCatalogGen;
    if (!wantSummary && !wantCatalog) {
      if (loadingSig.peek()) loadingSig.value = false;
      return Promise.resolve();
    }

    const offlineNow = isOffline();
    if (
      !bypassInFlight &&
      inFlight &&
      inFlight.offline === offlineNow &&
      inFlight.scopeKey === scope.key &&
      inFlight.win === win &&
      loadAc &&
      !loadAc.signal.aborted
    ) {
      const covers =
        inFlight.gen === curGen &&
        (!force || inFlight.force) &&
        (!wantSummary || (inFlight.wantSummary && inFlight.qVer >= qVer)) &&
        (!wantCatalog || (inFlight.wantCatalog && inFlight.cVer >= cVer));
      if (covers) return inFlight.promise;
      trailing = {
        force: Boolean(trailing?.force) || force,
        includeCatalog: Boolean(trailing?.includeCatalog) || req?.includeCatalog === true,
      };
      return new Promise<void>((resolve) => { trailingResolvers.push(resolve); });
    }

    const joinedOlderCatalog =
      !bypassInFlight &&
      !offlineNow &&
      inFlight !== null &&
      !inFlight.offline &&
      inFlight.scopeKey === scope.key &&
      inFlight.gen === curGen &&
      inFlight.wantCatalog &&
      inFlight.cVer < cVer &&
      wantCatalog;
    const effCVer = joinedOlderCatalog ? inFlight!.cVer : cVer;
    if (joinedOlderCatalog) {
      trailing = { force: Boolean(trailing?.force), includeCatalog: true };
    }

    const myEpoch = epoch;
    const startedOptGen = optDefault.gen();
    const seq = ++loadSeq;
    const prevAc = loadAc;
    const ac = new AbortController();
    loadAc = ac;
    const parentSig = lifeAc?.signal ?? opts.signal;
    const onParentAbort = (): void => ac.abort();
    parentSig?.addEventListener('abort', onParentAbort, { once: true });

    if (!hasLoadedSig.peek()) loadingSig.value = true;
    const isStale = (): boolean => disposed || myEpoch !== epoch || seq !== loadSeq || ac.signal.aborted || isAuthReq();

    const applyCachedAsync = (): Promise<boolean> => {
      if (!cache || hasLoadedSig.peek() || bypassInFlight) return Promise.resolve(false);
      let rawP: Promise<{ readonly payload: unknown } | null>;
      try {
        rawP = Promise.resolve(cache.getPage<unknown>(QUOTA_SNAP_KEY));
      } catch {
        return Promise.resolve(false);
      }
      return rawP
        .catch(() => null)
        .then((hit) => {
          if (isStale() || hasLoadedSig.peek() || !hit) return false;
          if (!applyCachedPayload(hit.payload, scope)) return false;
          if (peekQuotaCache(cache, scope) !== null) ocPersistedRef = cache;
          return true;
        });
    };

    const summaryUrl = withStoreQuery('/api/quota/summary', { window: win }, scope.storeId);
    const catalogUrl = withStoreQuery('/api/models/catalog', CATALOG_QUERY, scope.storeId);
    const cachedPromise = applyCachedAsync();
    let summaryP: Promise<Record<string, unknown> | null> = Promise.resolve(null);
    let catalogP: Promise<Record<string, unknown> | null> = Promise.resolve(null);
    let summaryFromL1: ModelsL1Entry | null = null;
    let catalogFromL1: ModelsL1Entry | null = null;
    if (!offlineNow) {
      const reqOpts = { signal: ac.signal, bypassInFlight, cache };
      if (wantSummary) {
        summaryFromL1 = force ? null : readModelsL1(st, scope, summaryUrl, cache, true, qL1Ver(qVer));
        summaryP = summaryFromL1
          ? Promise.resolve(summaryFromL1.data)
          : singleFlightGet(opts.client, scope, summaryUrl, 'GET /api/quota/summary', reqOpts);
      }
      if (wantCatalog) {
        catalogFromL1 = force ? null : readModelsL1(st, scope, catalogUrl, cache, true, cL1Ver(cVer));
        catalogP = catalogFromL1
          ? Promise.resolve(catalogFromL1.data)
          : singleFlightGet(opts.client, scope, catalogUrl, 'GET /api/models/catalog', reqOpts);
      }
      if ((wantSummary && !summaryFromL1) || (wantCatalog && !catalogFromL1)) {
        lastLoadStartedAt = Date.now();
      }
    }
    // Join shared single-flight GETs (e.g. catalog across a window switch) before aborting the prior load.
    prevAc?.abort();

    const promise = (async () => {
      try {
        if (offlineNow) {
          await cachedPromise;
          if (isStale()) return;
          if (!hasLoadedSig.peek()) {
            batch(() => {
              loadingSig.value = false;
              fetchErrorSig.value = OFFLINE_QUOTA_ERROR;
            });
          } else {
            loadingSig.value = false;
          }
          return;
        }
        const [summary, catalog] = await Promise.all([summaryP, catalogP]);
        if (isStale()) return;
        const nextBuckets = summary ? recordList(summary['quota_profiles']) : bucketsSig.peek();
        const nextModels = catalog ? recordList(catalog['models']) : modelsSig.peek();
        if (summary) lastSummaryDefault = trimStr(summary['default_model']);
        if (catalog) lastCatalogDefault = trimStr(catalog['default_model']);
        const nextDefault = lastSummaryDefault || lastCatalogDefault || null;
        const clearHist = Boolean(summary) && (qVer !== lastQuotaVersion || force) && historyByBucket.size > 0;
        if (clearHist) {
          const keptSlots = historyByBucket.get(SLOTS_HISTORY_KEY);
          historyByBucket.clear();
          if (keptSlots) historyByBucket.set(SLOTS_HISTORY_KEY, keptSlots);
        }
        if (summary) {
          hasLoadedSummary = true;
          lastSummaryKey = summaryKey;
          lastQuotaVersion = qVer;
          lastSummaryGen = curGen;
        }
        if (catalog) {
          hasLoadedCatalog = true;
          lastCatalogVersion = effCVer;
          lastCatalogGen = curGen;
        }
        const sumL1 =
          summary && refCount > 0 && !opts.signal?.aborted
            ? (summaryFromL1 ?? writeModelsL1(st, scope, summaryUrl, curGen, qL1Ver(qVer), summary))
            : null;
        const catL1 =
          catalog && refCount > 0 && !opts.signal?.aborted
            ? (catalogFromL1 ?? writeModelsL1(st, scope, catalogUrl, curGen, cL1Ver(effCVer), catalog))
            : null;
        const loadedFresh = (summary !== null && !summaryFromL1) || (catalog !== null && !catalogFromL1);
        batch(() => {
          if (clearHist) rebuildHistorySignals();
          if (summary) bucketsSig.value = nextBuckets;
          if (catalog) modelsSig.value = nextModels;
          defaultModelSig.value = nextDefault;
          if (loadedFresh) optDefault.prune(startedOptGen);
          hasLoadedSig.value = true;
          loadingSig.value = false;
          fetchErrorSig.value = '';
        });
        const notWarming = summary?.['warming'] !== true && catalog?.['warming'] !== true;
        if (
          cache &&
          refCount > 0 &&
          !opts.signal?.aborted &&
          curGen === getScopeGen(st, scope) &&
          notWarming &&
          loadedFresh
        ) {
          if (nextBuckets.length > 0 || nextModels.length > 0) {
            try {
              void Promise.resolve(
                cache.putPage({
                  key: QUOTA_SNAP_KEY,
                  scopeKey: 'snap',
                  kind: 'snap',
                  payload: {
                    store_id: scope.storeId,
                    instance_id: scope.instanceId,
                    principal_hash: scope.principalHash,
                    viewer: scope.viewer,
                    window: win,
                    quota_profiles: nextBuckets,
                    models: nextModels,
                    default_model: nextDefault,
                  },
                }),
              )
                .then((ok) => {
                  if (!ok || disposed || myEpoch !== epoch) return;
                  if (peekQuotaCache(cache, scope) === null) return;
                  ocPersistedRef = cache;
                  if (sumL1) { sumL1.cacheRef = cache; sumL1.persistedInOc = true; }
                  if (catL1) { catL1.cacheRef = cache; catL1.persistedInOc = true; }
                })
                .catch(() => undefined);
            } catch {
              // Ignore synchronous host cache write failure.
            }
          } else if (hasLoadedSummary && hasLoadedCatalog && typeof cache.deletePage === 'function') {
            ocPersistedRef = null;
            try {
              void Promise.resolve(cache.deletePage(QUOTA_SNAP_KEY)).catch(() => undefined);
            } catch {
              // Ignore synchronous host cache delete failure.
            }
          }
        }
      } catch (err) {
        if (isAuthError(err) && !disposed && myEpoch === epoch) {
          handleAuthRequired();
          return;
        }
        if (!isStale()) {
          const hit = await cachedPromise;
          if (isStale() || hit) return;
          const off = isOffline();
          batch(() => {
            loadingSig.value = false;
            if (!(off && hasLoadedSig.peek())) {
              fetchErrorSig.value = errMsgOf(err);
            }
          });
        }
      } finally {
        parentSig?.removeEventListener('abort', onParentAbort);
        if (seq === loadSeq) {
          inFlight = null;
          loadAc = null;
          if (trailing && !disposed && myEpoch === epoch && refCount > 0 && !isAuthReq()) {
            const tr = trailing;
            trailing = null;
            const waiters = trailingResolvers;
            trailingResolvers = [];
            void runLoad({ window: winSig.peek(), force: tr.force, includeCatalog: tr.includeCatalog }).finally(() => {
              for (const r of waiters) r();
            });
          } else {
            flushTrailingResolvers();
            if (pendingReactive && !disposed && myEpoch === epoch && refCount > 0 && !isAuthReq()) {
              pendingReactive = false;
              scheduleRefresh({ immediate: true });
            }
          }
        }
      }
    })();
    inFlight = {
      scopeKey: scope.key,
      win,
      qVer,
      cVer: effCVer,
      gen: curGen,
      wantSummary,
      wantCatalog,
      force,
      bypassed: bypassInFlight,
      offline: offlineNow,
      promise,
    };
    return promise;
  };

  const saveHistory = (bucket: string, key: string, data: Readonly<Record<string, unknown>>): void => {
    historyByBucket.set(bucket, {
      key,
      samples: recordList(data['quota_snapshots']),
      bucketRows: recordList(data['quota_profiles']),
      rollups: recordList(data['slot_rollups']),
    });
  };
  const nextHistorySig = (): AbortSignal => {
    if (!historyAc || historyAc.signal.aborted) historyAc = new AbortController();
    return historyAc.signal;
  };

  const ensureBucketHistory = (bucketKey: string, win: QuotaWindowId, slotsOnly = false, pf?: ModelsPrefetchCall): Promise<void> => {
    const clean = bucketKey.trim();
    if (!clean || disposed || isOffline()) return Promise.resolve();
    syncScopeAndLoad();
    if (disposed || isOffline()) return Promise.resolve();
    const { scope, cache } = readCtx();
    const qVer = opts.quotaVersion?.peek() ?? 0;
    const curGen = getScopeGen(st, scope);
    const cacheKey = `${scope.key}\0${curGen}\0${clean}\0${win}\0${qVer}\0${slotsOnly ? 1 : 0}`;
    if (historyByBucket.get(clean)?.key === cacheKey) return Promise.resolve();
    const existing = historyInFlight.get(cacheKey);
    if (existing && (pf || !existing.sig.aborted)) {
      if (!pf && existing.onPromote) {
        const promote = existing.onPromote;
        existing.onPromote = undefined;
        promote();
      }
      return existing.promise;
    }
    const hSig = pf?.signal ?? nextHistorySig();
    let entry: HistoryFlight | null = null;
    let promoteFn = pf?.onPromote;
    const runPromote = promoteFn
      ? (): void => {
          const fn = promoteFn;
          promoteFn = undefined;
          if (entry) entry.onPromote = undefined;
          fn?.();
        }
      : undefined;
    const myEpoch = epoch;
    const url = withStoreQuery(
      '/api/usage/series',
      { window: win, bucket: clean, ...(slotsOnly ? { slots_only: '1' } : {}) },
      scope.storeId,
    );
    const job = enqueueSeries(() => {
      if (disposed || hSig.aborted || myEpoch !== epoch || isOffline() || isAuthReq()) {
        return Promise.resolve();
      }
      return singleFlightGet(opts.client, scope, url, 'GET /api/usage/series', {
        signal: hSig, cache, ...(pf ? { request: pf.request, ...(runPromote ? { onPromote: runPromote } : {}) } : {}),
      })
        .then((data) => {
          if (disposed || hSig.aborted || myEpoch !== epoch || isAuthReq()) return;
          if (getScopeGen(st, scope) !== curGen) return;
          saveHistory(clean, cacheKey, data);
          rebuildHistorySignals();
        })
        .catch((err: unknown) => {
          if (!disposed && myEpoch === epoch && isAuthError(err)) handleAuthRequired();
          // Non-fatal otherwise: drawer still renders without trend chart if history endpoint fails.
        });
    }).finally(() => {
      if (entry && historyInFlight.get(cacheKey) === entry) historyInFlight.delete(cacheKey);
    });
    entry = { promise: job, sig: hSig, ...(promoteFn ? { onPromote: runPromote } : {}) };
    historyInFlight.set(cacheKey, entry);
    return job;
  };

  const ensureSlotsHistory = (win: QuotaWindowId, force = false): Promise<void> => {
    if (disposed || isOffline()) return Promise.resolve();
    syncScopeAndLoad();
    if (disposed || isOffline()) return Promise.resolve();
    const histWin: QuotaWindowId = win === '7d' ? '7d' : '24h';
    const { scope, cache } = readCtx();
    const qVer = opts.quotaVersion?.peek() ?? 0;
    let slotStamp = 0;
    for (const b of bucketsSig.peek()) {
      const u = b['updated_ms'];
      if (typeof u === 'number' && u > slotStamp) slotStamp = u;
    }
    const myEpoch = epoch;
    // Key on epoch (bumped by every scope/viewer/auth/purge wipeLocal) + qVer + slotStamp so
    // default-model switches and 409 reloads do not re-fetch unchanged slot history.
    const mkKey = (w: QuotaWindowId): string => `${scope.key}\0${myEpoch}\0slots\0${w}\0${qVer}\0${slotStamp}`;
    const cacheKey = mkKey(histWin);
    if (!force) {
      const curKey = historyByBucket.get(SLOTS_HISTORY_KEY)?.key;
      if (curKey === cacheKey || (histWin === '24h' && curKey === mkKey('7d'))) return Promise.resolve();
      if (slotsHistoryFailedKey === cacheKey) return Promise.resolve();
    }
    if (slotsHistoryActive) {
      if (slotsHistoryActive.key !== cacheKey) slotsHistoryPending = { win, force };
      return slotsHistoryActive.promise;
    }
    const hSig = nextHistorySig();
    slotsHistoryFailedKey = '';
    const url = withStoreQuery('/api/usage/series', { window: histWin, slots_only: '1' }, scope.storeId);
    const job = enqueueSeries(() => {
      if (disposed || hSig.aborted || myEpoch !== epoch || isAuthReq() || isOffline()) {
        if (!disposed && myEpoch === epoch) historyLoadingSig.value = false;
        return Promise.resolve();
      }
      return singleFlightGet(opts.client, scope, url, 'GET /api/usage/series', { signal: hSig, cache })
        .then((data) => {
          if (disposed || hSig.aborted || myEpoch !== epoch || isAuthReq()) return;
          if (activeScope.key !== scope.key) {
            historyLoadingSig.value = false;
            return;
          }
          saveHistory(SLOTS_HISTORY_KEY, cacheKey, data);
          batch(() => {
            historyLoadingSig.value = false;
            historyErrorSig.value = '';
            rebuildHistorySignals();
          });
        })
        .catch((err: unknown) => {
          if (disposed || hSig.aborted || myEpoch !== epoch) return;
          if (isAuthError(err)) {
            handleAuthRequired();
            return;
          }
          slotsHistoryFailedKey = cacheKey;
          batch(() => {
            historyLoadingSig.value = false;
            historyErrorSig.value = errMsgOf(err);
          });
        });
    }).finally(() => {
      if (slotsHistoryActive?.promise !== job) return;
      slotsHistoryActive = null;
      const next = slotsHistoryPending;
      slotsHistoryPending = null;
      if (next && !disposed && myEpoch === epoch && refCount > 0 && !isOffline()) {
        void ensureSlotsHistory(next.win, next.force);
      }
    });
    slotsHistoryActive = { key: cacheKey, promise: job };
    batch(() => {
      historyLoadingSig.value = true;
      historyErrorSig.value = '';
    });
    return job;
  };

  const syncScopeAndLoad = (): void => {
    if (disposed || refCount === 0) return;
    if (isAuthReq()) {
      handleAuthRequired();
      return;
    }
    if (syncScope(false)) {
      const win = winSig.peek();
      if (!hasLoadedSig.peek()) hydrateSync(win);
      void runLoad({ window: win });
    }
  };

  const observeSync = (sync: unknown, triggerLoad = true): void => {
    if (!isRecord(sync)) return;
    const sid = trimStr(sync['storeId']);
    if (sid) observedStoreId = sid;
    const wasAuth = observedAuth;
    observedAuth = isSyncAuthRequired(sync);
    observedOffline = isModelsSyncOffline(sync);
    if (observedAuth) {
      handleAuthRequired();
      return;
    }
    if (wasAuth) authWiped = false;
    if (triggerLoad) syncScopeAndLoad();
    else syncScope(false);
  };

  const onReconnect = (): void => {
    if (disposed || refCount === 0 || isAuthReq()) return;
    authWiped = false;
    if (syncScope(true) || !hasLoadedSig.peek()) {
      void runLoad({ window: winSig.peek(), includeCatalog: true });
      return;
    }
    scheduleRefresh({ force: true, includeCatalog: true });
  };

  const regSource: RegisteredModelsSource = {
    optDefault,
    getScope: () => activeScope,
    isActive: () => refCount > 0 && !disposed,
    onPurge: () => {
      const keepAuthErr = fetchErrorSig.peek() === AUTH_REQUIRED_ERROR ? AUTH_REQUIRED_ERROR : '';
      wipeLocal(false, keepAuthErr);
    },
    onAuthWipe: (wipedCaches) => {
      authWiped = true;
      const { scope, cache } = readCtx();
      wipeLocal(false, AUTH_REQUIRED_ERROR);
      if (cache && !wipedCaches.has(cache) && cacheMatchesScope(cache, scope)) {
        wipedCaches.add(cache);
        wipeOfflineCacheForAuth(cache);
      }
    },
    reloadFromHost: () => {
      if (disposed || refCount === 0 || isAuthReq()) return Promise.resolve();
      hiddenDirty = false;
      clearDebounce();
      return runLoad({ window: winSig.peek(), includeCatalog: true, force: true });
    },
  };

  if (!disposed) {
    opts.signal?.addEventListener(
      'abort',
      () => {
        disposed = true;
        stopWatch?.();
        stopWatch = null;
        lifeAc?.abort();
        lifeAc = null;
        const prevKey = activeScope.key;
        wipeLocal(false, '');
        st.sources.delete(regSource);
        wipeClientScopeIfUnused(opts.client, prevKey, regSource);
        syncPurgeSub(st);
      },
      { once: true },
    );
  }

  const hostAuthSig = opts.sync ? computed(() => isSyncAuthRequired(opts.sync!.value)) : null;
  const hostStoreSig = opts.sync ? computed(() => trimStr(opts.sync!.value?.storeId)) : null;

  const retain = (): (() => void) => {
    if (disposed) return () => {};
    refCount += 1;
    if (refCount === 1) {
      st.sources.add(regSource);
      lifeAc = new AbortController();
      syncPurgeSub(st);
      if (visDoc && typeof visDoc.addEventListener === 'function') {
        visDoc.addEventListener(
          'visibilitychange',
          () => {
            if (!hiddenDirty || isDocHidden() || disposed || refCount <= 0 || lifeAc?.signal.aborted) return;
            hiddenDirty = false;
            scheduleRefresh({ immediate: true });
          },
          { signal: lifeAc.signal },
        );
      }
      let prevWin = winSig.peek();
      let prevQVer = opts.quotaVersion?.peek() ?? 0;
      let prevCVer = opts.catalogVersion?.peek() ?? 0;
      let prevHostAuth = hostAuthSig?.peek() ?? false;
      let initialized = false;
      stopWatch = effect(() => {
        const win = winSig.value;
        const qVer = opts.quotaVersion?.value ?? 0;
        const cVer = opts.catalogVersion?.value ?? 0;
        const hAuth = hostAuthSig?.value ?? false;
        const hStore = hostStoreSig?.value ?? '';
        untrack(() => {
          if (hStore) observedStoreId = hStore;
          const wasHostAuth = prevHostAuth;
          prevHostAuth = hAuth;
          const winChanged = win !== prevWin;
          const verChanged = qVer !== prevQVer || cVer !== prevCVer;
          prevWin = win;
          prevQVer = qVer;
          prevCVer = cVer;
          if (hAuth || isAuthReq()) {
            initialized = true;
            handleAuthRequired();
            return;
          }
          const scopeChanged = syncScope(!initialized);
          if (!initialized || scopeChanged || winChanged || wasHostAuth) {
            initialized = true;
            if (!hasLoadedSig.peek()) hydrateSync(win);
            clearDebounce();
            void runLoad({ window: win });
            return;
          }
          if (verChanged) scheduleRefresh();
        });
      });
    } else if (isAuthReq()) {
      handleAuthRequired();
    } else if (syncScope(true) || (!hasLoadedSummary && !inFlight && !authWiped)) {
      const win = winSig.peek();
      if (!hasLoadedSig.peek()) hydrateSync(win);
      void runLoad({ window: win });
    }
    let released = false;
    return () => {
      if (released) return;
      released = true;
      refCount = Math.max(0, refCount - 1);
      if (refCount === 0) {
        stopWatch?.();
        stopWatch = null;
        lifeAc?.abort();
        lifeAc = null;
        const prevKey = activeScope.key;
        wipeLocal(true, '');
        st.sources.delete(regSource);
        wipeClientScopeIfUnused(opts.client, prevKey, regSource);
        syncPurgeSub(st);
      }
    };
  };

  const waitReady = (sig?: AbortSignal): Promise<void> => {
    if (disposed || hasLoadedSig.peek() || sig?.aborted) return Promise.resolve();
    const p = inFlight?.promise ?? runLoad({ window: winSig.peek() });
    if (!sig) return p;
    return new Promise<void>((resolve) => {
      const onAbort = (): void => resolve();
      sig.addEventListener('abort', onAbort, { once: true });
      void p.finally(() => {
        sig.removeEventListener('abort', onAbort);
        resolve();
      });
    });
  };

  return {
    window: winSig,
    buckets: bucketsSig,
    models: modelsSig,
    historySamples: historySamplesSig,
    historyBuckets: historyBucketsSig,
    historyRollups: historyRollupsSig,
    historyLoading: historyLoadingSig,
    historyError: historyErrorSig,
    defaultModel: defaultModelSig,
    optDefault,
    hasLoaded: hasLoadedSig,
    loading: loadingSig,
    fetchError: fetchErrorSig,
    reload: (r) => {
      hiddenDirty = false;
      return runLoad({ ...r, force: true, bypassInFlight: true });
    },
    onReconnect,
    observeSync,
    handleAuthRequired,
    syncScopeAndLoad,
    waitReady,
    ensureBucketHistory,
    ensureSlotsHistory,
    isActive: () => refCount > 0 && !disposed,
    retain,
  };
}

export function mergeBucketHistoryDetails(
  summaryBucket: Readonly<Record<string, unknown>>,
  historyBucket: Readonly<Record<string, unknown>>,
): Record<string, unknown> {
  const sMeta = isRecord(summaryBucket['meta']) ? summaryBucket['meta'] : {};
  const hMeta = isRecord(historyBucket['meta']) ? historyBucket['meta'] : {};
  const nextMeta: Record<string, unknown> = { ...sMeta };
  for (const key of [
    'source_links',
    'sourceLinks',
    'surface_aggregate_totals',
    'how_usage_affects_quota',
    'mechanics',
    'top_models',
    'aggregate_samples',
    'series24h',
    'series_24h',
    'slot_telemetry',
    'guardrail_bounds',
  ] as const) {
    if (key in hMeta && hMeta[key] !== undefined) nextMeta[key] = hMeta[key];
  }
  if (isRecord(hMeta['windows'])) {
    nextMeta['windows'] = {
      ...hMeta['windows'],
      ...(isRecord(sMeta['windows']) ? sMeta['windows'] : {}),
    };
  }
  const sGuard = isRecord(sMeta['guardrail']) ? sMeta['guardrail'] : null;
  const hGuard = isRecord(hMeta['guardrail']) ? hMeta['guardrail'] : null;
  if (hGuard) {
    const mergedGuard: Record<string, unknown> = { ...(sGuard ?? {}) };
    if ('series24h' in hGuard && hGuard['series24h'] !== undefined) mergedGuard['series24h'] = hGuard['series24h'];
    if ('sourceLinks' in hGuard && hGuard['sourceLinks'] !== undefined) mergedGuard['sourceLinks'] = hGuard['sourceLinks'];
    if ('source_links' in hGuard && hGuard['source_links'] !== undefined) mergedGuard['source_links'] = hGuard['source_links'];
    if (isRecord(hGuard['windows'])) {
      mergedGuard['windows'] = {
        ...(isRecord(sGuard?.['windows']) ? sGuard['windows'] : {}),
        ...hGuard['windows'],
      };
    }
    nextMeta['guardrail'] = mergedGuard;
  }
  return {
    ...summaryBucket,
    ...('source_links' in historyBucket && historyBucket['source_links'] !== undefined
      ? { source_links: historyBucket['source_links'] }
      : {}),
    meta: nextMeta,
  };
}

function slotRollupHistoryRow(sr: Readonly<Record<string, unknown>>): Record<string, unknown> {
  const meta: Record<string, unknown> = {};
  if (isRecord(sr['guardrail_bounds'])) meta['guardrail_bounds'] = sr['guardrail_bounds'];
  if (isRecord(sr['slot_telemetry'])) meta['slot_telemetry'] = sr['slot_telemetry'];
  if (Array.isArray(sr['source_links']) && sr['source_links'].length > 0) meta['source_links'] = sr['source_links'];
  return { meta };
}

function bucketSlotId(row: Readonly<Record<string, unknown>>): string {
  const meta = isRecord(row['meta']) ? row['meta'] : null;
  const gr = meta && isRecord(meta['guardrail']) ? meta['guardrail'] : null;
  const explicit =
    (meta ? trimStr(meta['slot_id']) || trimStr(meta['slotId']) : '') ||
    (gr ? trimStr(gr['slotId']) || trimStr(gr['slot_id']) : '');
  if (explicit) return explicit;
  const bk = trimStr(row['bucket_key']);
  return bk.startsWith('slot:') ? bk.slice(5) : '';
}

function createStateFeed(
  state: UiState,
  lifeSignal: AbortSignal,
  opts: {
    readonly now: () => number;
    readonly tickMs: number;
    readonly initialWindow?: QuotaWindowId;
    readonly getRouting?: () => JsonObject | undefined;
    readonly routingVersion?: ReadonlySignal<number>;
    readonly httpSource?: HttpQuotaFeedSource | null;
    readonly optDefault?: DefaultOverlay;
    readonly syncHttpWindow?: boolean;
    readonly isHidden?: () => boolean;
  },
): StateFeed {
  const normInitial = normalizeWindowId(opts.initialWindow);
  const http = opts.httpSource ?? null;
  const optDefault = http?.optDefault ?? opts.optDefault ?? createDefaultOverlay();
  const syncHttpWin = opts.syncHttpWindow !== false;
  if (http) {
    http.observeSync(state.sync?.peek(), false);
    if (syncHttpWin && opts.initialWindow && http.window.peek() !== normInitial) {
      http.window.value = normInitial;
    }
  }
  const releaseHttp = http && !lifeSignal.aborted ? http.retain() : null;
  if (releaseHttp) {
    lifeSignal.addEventListener('abort', releaseHttp, { once: true });
  }
  const winSig = http && syncHttpWin ? http.window : signal<QuotaWindowId>(normInitial);
  const snapSig = signal<QuotaSnapshot>(evaluateQuotaRisk({}, { nowMs: opts.now(), window: winSig.value }));
  const loadingSig = signal<boolean>(http ? http.loading.peek() : false);
  const errorSig = signal<string>('');
  let refreshErr = '';
  let refreshErrSampleMs: number | null = null;
  let lastSyncErr = '';
  let prev: QuotaHysteresisMap = snapSig.value.hysteresis;

  const newestTs: Pick<TableQuerySpec, 'orderBy' | 'limit'> = {
    orderBy: [{ col: 'ts_ms', dir: 'desc' }],
    limit: 2000,
  };
  const qBuckets = http ? () => null : safeQueryTable(state, 'quota_profiles', lifeSignal);
  const qModels = http ? () => null : safeQueryTable(state, 'models', lifeSignal);
  const qSamples = http ? () => null : safeQueryTable(state, 'quota_snapshots', lifeSignal, newestTs);
  // HTTP mode reads enriched quota/catalog/series endpoints and skips the 2000-row Store usage_events read.
  const qUsage = http ? () => null : safeQueryTable(state, 'usage_events', lifeSignal, newestTs);
  // HTTP and direct-store modes load actors via qAgentNodes and routing via getRouting/HTTP default,
  // avoiding reads of unregistered `agents`/`config` tables while keeping Store-only mode intact.
  const skipAuxTables = Boolean(http) || isModelsDirectStoreCandidate();
  const qAgents = skipAuxTables ? () => null : safeQueryTable(state, 'agents', lifeSignal);
  let qAgentNodes: () => QueryResult | null = () => null;
  if (state.query) {
    try {
      const sig = state.query(
        { kind: 'nodes', anyTags: ['agent', 'actor'], excludeTags: ['task', 'goal', 'message', 'human'] },
        { signal: lifeSignal },
      );
      qAgentNodes = () => {
        try {
          return sig.value;
        } catch {
          return null;
        }
      };
    } catch {
      // Optional when host omits graph node queries.
    }
  }
  let readConfig: () => JsonObject | undefined = () => undefined;
  if (!skipAuxTables && state.row) {
    try {
      const cfgSig = state.row('config', 'models', { signal: lifeSignal });
      readConfig = () => {
        try {
          return cfgSig.value;
        } catch {
          return undefined;
        }
      };
    } catch {
      // Optional when host omits config read capability.
    }
  }

  const tickSig = signal<number>(0);
  if (opts.tickMs > 0 && !lifeSignal.aborted) {
    const timer = setInterval(() => {
      if (!lifeSignal.aborted && !opts.isHidden?.()) tickSig.value += 1;
    }, opts.tickMs);
    lifeSignal.addEventListener('abort', () => clearInterval(timer), { once: true });
  }

  // Track only `sync.phase` (not `lastSeq` or outbox counts) so unrelated Store events such as
  // `models.refresh` and `quota.refresh.started` do not recompute snapshots or churn Quota DOM.
  const syncPhaseSig = computed(() => state.sync?.value?.phase);
  const syncAuthSig = computed(() => isSyncAuthRequired(state.sync?.value));
  const syncStoreSig = computed(() => trimStr(state.sync?.value?.storeId));
  const offlineSig = computed(() => isModelsSyncOffline(state.sync?.value));

  const compute = (): QuotaSnapshot => {
    void tickSig.value;
    void opts.routingVersion?.value;
    const win = winSig.value;
    const bRes = qBuckets();
    const mRes = qModels();
    const sRes = qSamples();
    const uRes = qUsage();
    const aRes = qAgents();
    const anRes = qAgentNodes();
    const cfg = readConfig() ?? opts.getRouting?.();

    let buckets: readonly Readonly<Record<string, unknown>>[];
    let models: readonly Readonly<Record<string, unknown>>[];
    let samples: readonly Readonly<Record<string, unknown>>[];
    let usage: readonly Readonly<Record<string, unknown>>[];
    let isLoading: boolean;
    let syncErr = '';

    if (http) {
      const authReq = syncAuthSig.value;
      untrack(() => {
        if (authReq) {
          http.observeSync(state.sync?.peek(), false);
          http.handleAuthRequired();
        } else {
          http.syncScopeAndLoad();
        }
      });
      const summaryBuckets = http.buckets.value;
      const histBuckets = http.historyBuckets.value;
      const histRollups = http.historyRollups.value;
      const rollupsBySlot = new Map<string, Readonly<Record<string, unknown>>>();
      for (const sr of histRollups) {
        const sid = trimStr(sr['slot_id']);
        if (sid) rollupsBySlot.set(sid, sr);
      }
      const matchedRollups = new Set<string>();
      if (histBuckets.length > 0 || rollupsBySlot.size > 0) {
        const byKey = new Map<string, Readonly<Record<string, unknown>>>();
        for (const hb of histBuckets) {
          const k = typeof hb['bucket_key'] === 'string' ? hb['bucket_key'] : '';
          if (k) byKey.set(k, hb);
        }
        buckets = summaryBuckets.map((sb) => {
          const k = typeof sb['bucket_key'] === 'string' ? sb['bucket_key'] : '';
          const hb = k ? byKey.get(k) : undefined;
          let out: Readonly<Record<string, unknown>> = hb ? mergeBucketHistoryDetails(sb, hb) : sb;
          if (rollupsBySlot.size > 0) {
            const sid = bucketSlotId(out);
            const sr = sid ? rollupsBySlot.get(sid) : undefined;
            if (sr) {
              matchedRollups.add(sid);
              out = mergeBucketHistoryDetails(out, slotRollupHistoryRow(sr));
            }
          }
          return out;
        });
      } else {
        buckets = summaryBuckets;
      }
      const rawModels = http.models.value;
      if (rollupsBySlot.size > matchedRollups.size) {
        const attached = new Set<string>(matchedRollups);
        models = rawModels.map((m) => {
          const mm = isRecord(m['meta']) ? m['meta'] : null;
          const sid = mm ? trimStr(mm['slot_id']) || trimStr(mm['slot_family']) : '';
          if (!sid || attached.has(sid)) return m;
          const sr = rollupsBySlot.get(sid);
          if (!sr) return m;
          attached.add(sid);
          return mergeBucketHistoryDetails(m, slotRollupHistoryRow(sr));
        });
      } else {
        models = rawModels;
      }
      samples = http.historySamples.value;
      usage = [];
      const hasRows = buckets.length > 0 || models.length > 0;
      const syncPhase = syncPhaseSig.value;
      const isOff = syncPhase === 'offline' || syncPhase === 'reconnecting';
      isLoading = http.loading.value && !http.hasLoaded.value && !isOff && !authReq;
      const httpErr = http.fetchError.value;
      if (!isLoading) {
        if (!hasRows && (syncPhase === 'offline' || authReq)) {
          syncErr = authReq ? AUTH_REQUIRED_ERROR : OFFLINE_QUOTA_ERROR;
        } else if (httpErr && !(hasRows && isOff)) {
          syncErr = httpErr;
        }
      }
    } else {
      buckets = bRes?.items ?? [];
      models = mRes?.items ?? [];
      samples = sRes?.items ?? [];
      usage = uRes?.items ?? [];
      const hasRows = buckets.length > 0 || models.length > 0;
      const syncPhase = buckets.length > 0 ? undefined : syncPhaseSig.value;
      const authReq = buckets.length > 0 ? false : syncAuthSig.value;
      const syncFailed =
        syncPhase === 'offline' || syncPhase === 'error' || authReq;
      const isPending = (r: QueryResult | null): boolean =>
        !syncFailed && (r?.completeness === 'loading' || r?.completeness === 'partial-cache');
      isLoading =
        (!hasRows &&
          (isPending(bRes) ||
            isPending(mRes) ||
            (!syncFailed && (syncPhase === 'hydrating' || syncPhase === 'connecting')))) ||
        (buckets.length === 0 && isPending(bRes));

      if (!hasRows && !isLoading && syncFailed) {
        syncErr =
          authReq
            ? AUTH_REQUIRED_ERROR
            : syncPhase === 'offline'
              ? OFFLINE_QUOTA_ERROR
              : 'Unable to sync quota telemetry from Store.';
      }
    }

    const mergedAgents: JsonObject[] = [...(aRes?.items ?? [])];
    if (anRes?.items.length) {
      const seenAgentIds = new Set<string>();
      for (const row of mergedAgents) {
        const rid = typeof row['id'] === 'string' ? row['id'] : (typeof row['agent_id'] === 'string' ? row['agent_id'] : '');
        if (rid) seenAgentIds.add(rid.replace(/^agent:/, ''));
      }
      for (const rawNode of anRes.items) {
        if (rawNode['deleted'] === true) continue;
        const rawId = typeof rawNode['id'] === 'string' ? rawNode['id'] : '';
        if (rawId.startsWith('human:')) continue;
        const tags = Array.isArray(rawNode['tags']) ? rawNode['tags'] : undefined;
        if (
          tags?.includes('human')
          || tags?.includes('task')
          || tags?.includes('goal')
          || tags?.includes('message')
        ) continue;
        if (!rawId.startsWith('agent:') && !tags?.includes('actor')) continue;
        const cleanId = rawId.replace(/^agent:/, '');
        if (!cleanId || seenAgentIds.has(cleanId)) continue;
        const body = isRecord(rawNode['body']) ? (rawNode['body'] as JsonObject) : rawNode;
        seenAgentIds.add(cleanId);
        mergedAgents.push(tags ? { ...body, id: cleanId, tags } : { ...body, id: cleanId });
      }
    }

    const baseRouting = extractRoutingFromRow(cfg);
    const httpDefault = http?.defaultModel.value ?? null;
    const optModel = optDefault.model.value;
    const routing = mergeRouting(baseRouting, optModel ?? baseRouting?.defaultModel ?? httpDefault);

    const next = evaluateQuotaRisk(
      {
        profiles: buckets,
        models: stripDefaultFlag(models, optModel),
        snapshots: samples,
        usage,
        agents: mergedAgents,
        ...(routing ? { routing } : {}),
      },
      { nowMs: opts.now(), window: win, previous: prev },
    );
    prev = next.hysteresis;
    const newestMs = newestTelemetryStamp(next);
    if (
      refreshErr &&
      newestMs > 0 &&
      (refreshErrSampleMs === null || newestMs > refreshErrSampleMs)
    ) {
      refreshErr = '';
      refreshErrSampleMs = null;
    }
    lastSyncErr = syncErr;
    batch(() => {
      loadingSig.value = isLoading;
      errorSig.value = syncErr || refreshErr;
      snapSig.value = next;
    });
    return next;
  };

  const setRefreshError = (message: string): void => {
    const clean = message.trim();
    refreshErr = clean;
    const curMs = newestTelemetryStamp(snapSig.value);
    refreshErrSampleMs = clean && curMs > 0 ? curMs : null;
    errorSig.value = lastSyncErr || clean;
  };

  if (!lifeSignal.aborted) {
    let prevOff = offlineSig.peek();
    let prevSid = syncStoreSig.peek();
    let prevAuth = syncAuthSig.peek();
    const stopReconnect = effect(() => {
      const auth = syncAuthSig.value;
      const sid = syncStoreSig.value;
      const off = offlineSig.value;
      const wasOff = prevOff, wasSid = prevSid, wasAuth = prevAuth;
      prevOff = off;
      prevSid = sid;
      prevAuth = auth;
      untrack(() => {
        if (auth || sid !== wasSid) optDefault.clear();
        if (!http) return;
        if (auth) {
          http.observeSync(state.sync?.peek(), false);
          http.handleAuthRequired();
          return;
        }
        if (wasAuth || sid !== wasSid || off !== wasOff) {
          http.observeSync(state.sync?.peek(), wasAuth || sid !== wasSid);
        }
        if (wasOff && !off) http.onReconnect();
      });
    });
    const stop = effect(() => {
      compute();
    });
    lifeSignal.addEventListener('abort', () => { stop(); stopReconnect(); }, { once: true });
  }

  return {
    snapshot: snapSig,
    loading: loadingSig,
    error: errorSig,
    offline: offlineSig,
    window: winSig,
    optDefault,
    setRefreshError,
    recompute: compute,
    ...(http
      ? {
          historyLoading: http.historyLoading,
          historyError: http.historyError,
          reloadNow: () => http.reload({ window: syncHttpWin ? winSig.peek() : http.window.peek(), includeCatalog: true }),
          onAuthRequired: () => http.handleAuthRequired(),
          ensureBucketHistory: (bucketKey: string, window: QuotaWindowId, slotsOnly?: boolean) =>
            http.ensureBucketHistory(bucketKey, window, slotsOnly),
          ensureSlotsHistory: (window: QuotaWindowId, force?: boolean) =>
            http.ensureSlotsHistory(window, force),
        }
      : {}),
  };
}

export interface ChromeQuotaTopHeadline {
  readonly pct: number | null;
  readonly window: string;
  readonly health: string;
}

function readChromeQuotaTop(
  summary: ChromeSummarySnapshot | null | undefined,
): ChromeQuotaTopHeadline | null {
  const raw = summary?.extras?.['quota_top'];
  if (!isRecord(raw) || typeof raw['health'] !== 'string') return null;
  return { pct: cleanPercent(raw['pct']), window: trimStr(raw['window']), health: raw['health'] };
}

/**
 * Projects a lightweight `QuotaSnapshot` directly from `chrome_summary` `quota_top`
 * (`{ pct, window, health }`, where `pct` is cap-proximity/used percentage in `[0, 100]`) so
 * `models.quota_pill` renders with 0 cold `/api/quota/summary` or `/api/models/catalog` GETs.
 */
export function buildChromeSummaryQuotaSnapshot(
  quotaTop: ChromeQuotaTopHeadline | null | undefined,
  nowMs: number,
  extra?: {
    readonly models?: readonly Readonly<Record<string, unknown>>[];
    readonly routing?: RoutingContext;
    readonly previous?: QuotaHysteresisMap;
  },
): QuotaSnapshot {
  const profiles: Record<string, unknown>[] = [];
  if (quotaTop) {
    const h = quotaTop.health;
    const base = { bucket_key: 'chrome:top', provider: 'quota', display_name: 'Quota', sharing_scope: 'shared_user' };
    if (h === 'unmetered') {
      profiles.push({ ...base, updated_ms: nowMs, constraints: [{ kind: 'unmetered', id: 'top' }] });
    } else {
      const stale = h === 'stale';
      const staleAfterMs = 900_000;
      const obsMs = stale ? Math.max(1, nowMs - staleAfterMs - 60_000) : nowMs;
      const remPct = !stale && quotaTop.pct !== null ? cleanPercent(100 - quotaTop.pct) : null;
      const rem = remPct !== null ? remPct / 100 : (h === 'exhausted' ? 0 : null);
      const wMs = Math.round(parseWindowDurationMs(quotaTop.window) ?? 0);
      profiles.push({
        ...base,
        active: true,
        stale_after_ms: staleAfterMs,
        updated_ms: obsMs,
        ...(h === 'blocked' ? { circuit_open_until_ms: nowMs + 60_000 } : {}),
        constraints: [{
          kind: 'rolling_budget',
          id: 'top',
          ...(wMs ? { window_ms: wMs } : {}),
          ...(rem !== null ? { remaining_fraction: rem } : {}),
        }],
      });
    }
  }
  // `quota_top` is already resolved server-side against `[models].quota_dial`, so do not
  // let a configured plugin dial source filter out the synthetic `chrome:top` bucket.
  const routing = extra?.routing ? { ...extra.routing, quotaDial: 'default' } : undefined;
  return evaluateQuotaRisk(
    {
      ...(profiles.length > 0 ? { profiles } : {}),
      ...(extra?.models && extra.models.length > 0 ? { models: extra.models } : {}),
      ...(routing ? { routing } : {}),
    },
    { nowMs, window: '5m', ...(extra?.previous ? { previous: extra.previous } : {}) },
  );
}

interface PassiveChromePillFeed extends StateFeed {
  hydrateOnDemand(signal?: AbortSignal): Promise<void>;
}

function createPassiveChromePillFeed(
  state: UiState,
  lifeSignal: AbortSignal,
  chromeSummary: ReadonlySignal<ChromeSummarySnapshot | null>,
  http: HttpQuotaFeedSource,
  opts: {
    readonly now: () => number;
    readonly getRouting?: () => JsonObject | undefined;
    readonly routingVersion?: ReadonlySignal<number>;
    readonly optDefault: DefaultOverlay;
    readonly document?: Document | null | undefined;
  },
): PassiveChromePillFeed {
  const { optDefault } = opts;
  const winSig = signal<QuotaWindowId>('5m');
  const snapSig = signal<QuotaSnapshot>(evaluateQuotaRisk({}, { nowMs: opts.now(), window: '5m' }));
  const loadingSig = signal<boolean>(false);
  const errorSig = signal<string>('');
  const syncAuthSig = computed(() => isSyncAuthRequired(state.sync?.value));
  const syncStoreSig = computed(() => trimStr(state.sync?.value?.storeId));
  const offlineSig = computed(() => isModelsSyncOffline(state.sync?.value));
  let prev: QuotaHysteresisMap = snapSig.value.hysteresis;
  let refreshErr = '';
  let hasChromePush = false;
  let demandSeq = -1;
  let fallbackTimer: ReturnType<typeof setTimeout> | null = null;
  const clearFallback = (): void => {
    if (fallbackTimer !== null) {
      clearTimeout(fallbackTimer);
      fallbackTimer = null;
    }
  };

  const compute = (): QuotaSnapshot => {
    void opts.routingVersion?.value;
    const auth = syncAuthSig.value;
    const sid = syncStoreSig.value;
    const cs = chromeSummary.value;
    const validCs = !auth && cs && !(sid && cs.storeId && cs.storeId !== sid) ? cs : null;
    if (validCs) {
      hasChromePush = true;
      clearFallback();
    }
    const baseRouting = extractRoutingFromRow(opts.getRouting?.());
    const optModel = optDefault.model.value;
    const routing = mergeRouting(baseRouting, optModel ?? baseRouting?.defaultModel ?? http.defaultModel.value);
    const loaded = !auth && http.hasLoaded.value;
    const models = loaded ? stripDefaultFlag(http.models.value, optModel) : [];
    const useHttpBuckets =
      loaded && (http.isActive() || !validCs || (demandSeq >= 0 && validCs.seq <= demandSeq));
    const nowMs = opts.now();
    const next = useHttpBuckets
      ? evaluateQuotaRisk(
          {
            profiles: http.buckets.value,
            models,
            ...(routing ? { routing } : {}),
          },
          { nowMs, window: '5m', previous: prev },
        )
      : buildChromeSummaryQuotaSnapshot(readChromeQuotaTop(validCs), nowMs, {
          models,
          ...(routing ? { routing } : {}),
          previous: prev,
        });
    prev = next.hysteresis;
    const syncErr = auth ? AUTH_REQUIRED_ERROR : '';
    batch(() => {
      loadingSig.value = false;
      errorSig.value = syncErr || refreshErr;
      snapSig.value = next;
    });
    return next;
  };

  const hydrateOnDemand = async (sig?: AbortSignal): Promise<void> => {
    if (lifeSignal.aborted || sig?.aborted || syncAuthSig.peek() || offlineSig.peek()) return;
    clearFallback();
    http.observeSync(state.sync?.peek(), false);
    const curSeq = chromeSummary.peek()?.seq ?? 0;
    if (!http.hasLoaded.peek()) {
      await http.waitReady(sig);
    } else if (!http.isActive() && curSeq > demandSeq) {
      await http.reload({ window: '5m', includeCatalog: http.models.peek().length === 0 });
    }
    if (!lifeSignal.aborted && !syncAuthSig.peek()) {
      demandSeq = Math.max(demandSeq, chromeSummary.peek()?.seq ?? curSeq);
      compute();
    }
  };

  const armFallback = (): void => {
    if (hasChromePush || lifeSignal.aborted || syncAuthSig.peek() || offlineSig.peek()) return;
    clearFallback();
    fallbackTimer = setTimeout(() => {
      fallbackTimer = null;
      if (
        !lifeSignal.aborted &&
        !hasChromePush &&
        !syncAuthSig.peek() &&
        !offlineSig.peek() &&
        opts.document?.visibilityState !== 'hidden'
      ) {
        void hydrateOnDemand();
      }
    }, 1_500);
  };

  if (!lifeSignal.aborted) {
    http.observeSync(state.sync?.peek(), false);
    let prevSid = syncStoreSig.peek();
    let prevAuth = syncAuthSig.peek();
    const stopScope = effect(() => {
      const auth = syncAuthSig.value;
      const sid = syncStoreSig.value;
      const wasSid = prevSid, wasAuth = prevAuth;
      prevSid = sid;
      prevAuth = auth;
      untrack(() => {
        if (auth || sid !== wasSid) {
          hasChromePush = false;
          demandSeq = -1;
          refreshErr = '';
          clearFallback();
          optDefault.clear();
        }
        if (auth) {
          http.observeSync(state.sync?.peek(), false);
          http.handleAuthRequired();
          return;
        }
        if (wasAuth || sid !== wasSid) {
          http.observeSync(state.sync?.peek(), false);
          armFallback();
        }
      });
    });
    const stop = effect(() => {
      compute();
    });
    if (!hasChromePush) armFallback();
    lifeSignal.addEventListener(
      'abort',
      () => {
        clearFallback();
        stop();
        stopScope();
      },
      { once: true },
    );
  }

  return {
    snapshot: snapSig,
    loading: loadingSig,
    error: errorSig,
    offline: offlineSig,
    window: winSig,
    optDefault,
    setRefreshError: (message: string) => {
      refreshErr = message.trim();
      errorSig.value = (syncAuthSig.peek() ? AUTH_REQUIRED_ERROR : '') || refreshErr;
    },
    recompute: compute,
    reloadNow: async () => {
      clearFallback();
      await http.reload({ window: '5m', includeCatalog: true });
      if (!lifeSignal.aborted && !syncAuthSig.peek()) {
        demandSeq = Math.max(demandSeq, chromeSummary.peek()?.seq ?? 0);
        compute();
      }
    },
    onAuthRequired: () => http.handleAuthRequired(),
    ensureBucketHistory: (bucketKey: string, window: QuotaWindowId) =>
      http.ensureBucketHistory(bucketKey, window),
    hydrateOnDemand,
  };
}

const QUOTA_OWNED_URL_KEYS: readonly string[] = frz([
  'tab',
  'scope',
  'window',
  'metric',
  'series',
  'slot',
  'status',
  'focus',
  'pool',
  'model',
  'q',
  'section',
]);

function buildQuotaNavDetail(opts: {
  readonly scope?: QuotaScopeFilter;
  readonly focus?: string;
  readonly model?: string;
  readonly q?: string;
  readonly window?: QuotaWindowId;
  readonly metric?: SlotPlotDimKey;
  readonly series?: SlotPlotSeriesMode;
  readonly slot?: string;
  readonly replace?: boolean;
}): QuotaNavigateDetail {
  const params: Record<string, string> = { view: 'quota' };
  if (opts.scope) params['tab'] = 'slots';
  if (opts.window && opts.window !== DEFAULT_QUOTA_WINDOW) params['window'] = opts.window;
  if (opts.metric && opts.metric !== DEFAULT_SLOT_PLOT_DIM) params['metric'] = opts.metric;
  if (opts.series && opts.series !== DEFAULT_SLOT_PLOT_SERIES) params['series'] = opts.series;
  if (opts.slot) params['slot'] = opts.slot;
  if (opts.q) params['q'] = opts.q;
  if (opts.focus) params['focus'] = opts.focus;
  if (opts.model) params['model'] = opts.model;
  return {
    url: formatQuotaRoute({
      ...(opts.scope ? { scope: opts.scope } : {}),
      ...(opts.window ? { window: opts.window } : {}),
      ...(opts.metric ? { metric: opts.metric } : {}),
      ...(opts.series ? { series: opts.series } : {}),
      ...(opts.slot ? { slot: opts.slot } : {}),
      ...(opts.q ? { query: opts.q } : {}),
      ...(opts.focus ? { pool: opts.focus } : {}),
      ...(opts.model ? { model: opts.model } : {}),
    }),
    view: 'quota',
    params: frz(params),
    ...(opts.focus ? { pool: opts.focus } : {}),
    ...(opts.model ? { model: opts.model } : {}),
    ...(opts.replace ? { replace: true } : {}),
  };
}

// Syncs navigation params cleanly, clearing omitted quota-owned keys so filters/tabs/window never
// stick or snap back. Note guardState.local scopes widget keys under `widget:<kind>:url`; multi-view
// shells (e.g. workbench) pass `opts.onNavigate` to bind directly to the top-level URL router.
function applyNavigationToState(
  state: UiState,
  detail: QuotaNavigateDetail,
  onNavigate?: (detail: QuotaNavigateDetail) => void,
): void {
  if (onNavigate) {
    onNavigate(detail);
    return;
  }
  try {
    state.local<string>('url', 'view', '').value = detail.view;
    for (const k of QUOTA_OWNED_URL_KEYS) {
      const next =
        Object.hasOwn(detail.params, k) && typeof detail.params[k] === 'string' ? detail.params[k]! : '';
      state.local<string>('url', k, '').value = next;
    }
    for (const [k, v] of Object.entries(detail.params)) {
      if (k !== 'view' && !QUOTA_OWNED_URL_KEYS.includes(k) && isSafeRecordKey(k)) {
        state.local<string>('url', k, '').value = v;
      }
    }
  } catch {
    // Host is read-only / tainted; bubbling navigation event has already been dispatched.
  }
}

function watchRootTaint(
  root: HTMLElement,
  baseReadOnly: boolean,
  lifeSignal: AbortSignal,
  onChange?: (readOnly: boolean) => void,
): { readonly isReadOnly: () => boolean; readonly forceTaintClamp: () => void } {
  let forced = false;
  const compute = (): boolean =>
    baseReadOnly ||
    forced ||
    root.getAttribute('data-tainted') === 'true' ||
    Boolean(root.closest?.('[data-tainted="true"]'));
  let current = compute();
  onChange?.(current);
  const sync = (): void => {
    const next = compute();
    if (next !== current) {
      current = next;
      onChange?.(next);
    }
  };
  if (!lifeSignal.aborted && typeof MutationObserver === 'function') {
    const obs = new MutationObserver(sync);
    obs.observe(root, { attributes: true, attributeFilter: ['data-tainted'] });
    lifeSignal.addEventListener('abort', () => obs.disconnect(), { once: true });
  }
  return {
    isReadOnly: () => compute(),
    forceTaintClamp: () => {
      forced = true;
      sync();
    },
  };
}

function newestTelemetryStamp(snap: QuotaSnapshot): number {
  let hi = 0;
  for (const b of snap.buckets) {
    if (b.updatedMs !== null && b.updatedMs > hi) hi = b.updatedMs;
    const grMs = b.guardrail?.updatedMs ?? null;
    if (grMs !== null && grMs > hi) hi = grMs;
  }
  for (const s of snap.snapshots) {
    if (s.ts_ms > hi) hi = s.ts_ms;
  }
  return hi;
}

async function runDispatchRefresh(
  ctx: Pick<WidgetContext, 'dispatch' | 'signal'> & { readonly state?: UiState },
  refreshing: Signal<boolean>,
  feed: Pick<StateFeed, 'snapshot' | 'setRefreshError' | 'recompute' | 'reloadNow'>,
  opts: RegisterModelsWidgetsOptions | undefined,
): Promise<void> {
  if (refreshing.value || ctx.signal.aborted) return;
  if (opts?.isOffline?.() || isModelsSyncOffline(ctx.state?.sync?.peek())) {
    if (opts?.notify !== false) toast({ message: UNAVAILABLE_OFFLINE, tone: 'warn', duration: 3000 });
    return;
  }
  const beforeStamp = newestTelemetryStamp(feed.snapshot.value);
  const beforePools = feed.snapshot.value.buckets.length;
  refreshing.value = true;
  try {
    let status: 'updated' | 'partial' | 'no_collector' = 'updated';
    let warnings: string[] = [];
    if (opts?.onRefresh) {
      await opts.onRefresh();
      if (opts.client) {
        const sid = trimStr(opts.getStoreId?.()) || trimStr(ctx.state?.sync?.peek()?.storeId) || 'default';
        invalidateClientModelsCache(opts.client, { storeId: sid });
      }
    } else {
      const res = await ctx.dispatch('models.refresh', {});
      if (!res.ok) throw new Error(res.message);
      if (isRecord(res.value)) {
        const rawStatus = res.value['status'];
        if (rawStatus === 'partial' || rawStatus === 'no_collector' || rawStatus === 'updated') {
          status = rawStatus;
        }
        const rawWarnings = res.value['warnings'];
        if (Array.isArray(rawWarnings)) {
          warnings = rawWarnings.filter((w): w is string => typeof w === 'string' && w.trim().length > 0);
        }
      }
    }
    if (!ctx.signal.aborted && feed.reloadNow) {
      await feed.reloadNow();
    }
    if (!ctx.signal.aborted) {
      const next = feed.recompute();
      const advanced =
        newestTelemetryStamp(next) > beforeStamp || next.buckets.length !== beforePools;
      if (status === 'partial' && warnings.length > 0) {
        const detail = `Partial refresh (${warnings.slice(0, 2).join('; ')})`;
        feed.setRefreshError(detail);
        if (opts?.notify !== false) toast({ message: detail, tone: 'warn', duration: 4000 });
      } else if (status === 'no_collector' && !advanced) {
        const notice =
          warnings[0] ?? 'No active quota collector responded; showing stored telemetry.';
        if (next.buckets.length > 0) feed.setRefreshError(notice);
        if (opts?.notify !== false) toast({ message: notice, tone: 'warn', duration: 3600 });
      } else {
        feed.setRefreshError('');
        if (opts?.notify !== false) toast({ message: 'Quota refreshed', tone: 'neutral', duration: 2200 });
      }
    }
  } catch (err) {
    if (!ctx.signal.aborted) {
      const msg = errMsgOf(err);
      feed.setRefreshError(msg);
      if (opts?.notify !== false) toast({ message: msg, tone: 'danger', duration: 4000 });
    }
  } finally {
    if (!ctx.signal.aborted) refreshing.value = false;
  }
}

function makeModelsErr(info: ModelsErrInfo): Error {
  if (info.kind === 'offline') return makeOfflineOneWayError();
  return Object.assign(
    new Error(info.message),
    info.code ? { code: info.code } : {},
    info.status ? { status: info.status } : {},
  );
}

function settleDefaultErr(
  toasts: WorkingToastScope | null,
  wt: ReturnType<WorkingToastScope['open']>,
  info: ModelsErrInfo,
): void {
  if (!toasts) return;
  if (info.kind === 'auth') { toasts.clear(); return; }
  if (info.kind === 'abort') { toasts.dismiss(wt); return; }
  const off = info.kind === 'offline', conf = info.kind === 'conflict';
  const desc = off ? 'E_OFFLINE_ONE_WAY' : info.kind === 'taint' ? 'E_TAINT_BLOCKED' : undefined;
  toasts.settle(wt, {
    title: off ? UNAVAILABLE_OFFLINE : info.message,
    ...(desc ? { description: desc } : {}),
    tone: off || conf ? 'warn' : 'danger',
    durationMs: off ? 3500 : conf ? 5000 : 4000,
  });
}

function emitOfflineDefault(toasts: WorkingToastScope | null): never {
  toasts?.emit({ title: UNAVAILABLE_OFFLINE, description: 'E_OFFLINE_ONE_WAY', tone: 'warn', durationMs: 3500 });
  throw makeOfflineOneWayError();
}

interface DefaultChangeEnv {
  readonly ctx: Pick<WidgetContext, 'dispatch' | 'signal'> & { readonly state?: UiState };
  readonly feed: Pick<StateFeed, 'optDefault' | 'recompute' | 'reloadNow' | 'onAuthRequired'>;
  readonly opts: RegisterModelsWidgetsOptions | undefined;
  readonly toasts: WorkingToastScope | null;
  readonly onTaintBlocked?: () => void;
}

function applyDefaultModelChange(
  modelId: string,
  previousModelId: string | null,
  env: DefaultChangeEnv,
  fromUndo = false,
): Promise<void> {
  const { ctx, feed, opts, onTaintBlocked } = env;
  const sig = ctx.signal, id = modelId.trim();
  if (!id || sig.aborted) return Promise.resolve();
  const toasts = opts?.notify !== false ? env.toasts : null;
  if (opts?.isOffline?.() || isModelsSyncOffline(ctx.state?.sync?.peek())) {
    try { emitOfflineDefault(toasts); } catch (e) { return Promise.reject(e); }
  }
  const ov = feed.optDefault;
  const existing = ov.model.peek() === id ? ov.pending.get(id) : undefined;
  if (existing) return existing;

  const ep = ov.epoch();
  const wt = toasts?.open(`${fromUndo ? 'Restoring' : 'Setting'} default model to ${id}…`) ?? null;
  const tok = ov.begin(id, () => toasts?.dismiss(wt));
  const onAbort = (): void => { ov.drop(tok); toasts?.dismiss(wt); };
  sig.addEventListener('abort', onAbort, { once: true });
  const dead = (): boolean => sig.aborted || ov.epoch() !== ep;
  const startReload = (cmdOut?: CmdDefaultOutcome, invalidate = false): Promise<void> | null => {
    if (cmdOut?.reload && cmdOut.overlays.has(ov)) return cmdOut.reload;
    if (invalidate && opts?.client) {
      const sid = trimStr(opts.getStoreId?.()) || trimStr(ctx.state?.sync?.peek()?.storeId) || 'default';
      invalidateClientModelsCache(opts.client, { storeId: sid });
    }
    return feed.reloadNow ? feed.reloadNow() : null;
  };

  let done = false;
  let job: Promise<void> | null = null;
  job = (async (): Promise<void> => {
    let cmdOut: CmdDefaultOutcome | undefined;
    try {
      if (opts?.onSetDefaultModel) {
        await opts.onSetDefaultModel(id, previousModelId);
      } else {
        const res = await ctx.dispatch('models.set_default', { model: id });
        cmdOut = cmdDefaultOutcomes.get(res.clientOpId);
        if (cmdOut) cmdDefaultOutcomes.delete(res.clientOpId);
        if (!res.ok) {
          throw cmdOut?.err
            ? makeModelsErr(cmdOut.err)
            : Object.assign(new Error(res.message || `Could not set default model to ${id}`), res.code ? { code: res.code } : {});
        }
      }
    } catch (err) {
      const info = cmdOut?.err ?? classifyModelsError(err, `Could not set default model to ${id}`);
      if (dead()) {
        ov.drop(tok);
        if (info.kind === 'auth') toasts?.clear();
        else toasts?.dismiss(wt);
        throw err;
      }
      if (info.kind === 'auth') {
        ov.clear();
        toasts?.clear();
        feed.onAuthRequired?.();
        throw err;
      }
      ov.drop(tok);
      if (info.kind === 'taint') onTaintBlocked?.();
      settleDefaultErr(toasts, wt, info);
      if (info.kind === 'conflict') {
        const rel = startReload(cmdOut, true);
        if (rel) void rel.finally(() => { if (!dead()) feed.recompute(); });
        else feed.recompute();
      }
      throw err;
    } finally {
      done = true;
      sig.removeEventListener('abort', onAbort);
      if (job && ov.pending.get(id) === job) ov.pending.delete(id);
    }

    if (dead()) {
      ov.drop(tok);
      toasts?.dismiss(wt);
      return;
    }
    if (feed.reloadNow) {
      ov.commit(tok);
      const rel = startReload(cmdOut, Boolean(opts?.onSetDefaultModel))!;
      void rel.finally(() => {
        ov.drop(tok);
        if (!dead()) feed.recompute();
      });
    } else {
      ov.drop(tok);
      feed.recompute();
    }
    toasts?.settle(wt, fromUndo
      ? { title: `Default model restored to ${id}`, tone: 'ok', durationMs: 2500 }
      : {
          title: `Default model set to ${id}`,
          tone: 'ok',
          durationMs: 5000,
          ...(previousModelId && previousModelId !== id
            ? { undo: () => runDefaultModelChangeSafely(previousModelId, id, env, true) }
            : {}),
        });
  })();
  if (!done) ov.pending.set(id, job);
  return job;
}

function runDefaultModelChangeSafely(
  modelId: string,
  previousModelId: string | null,
  env: DefaultChangeEnv,
  fromUndo = false,
): void {
  void applyDefaultModelChange(modelId, previousModelId, env, fromUndo).catch(() => undefined);
}

const activeOmniboxStacks = new WeakMap<ImpOmnibox, OmniboxProvider[]>();

function registerOmniboxOnMount(
  omnibox: ImpOmnibox | null | undefined,
  provider: OmniboxProvider,
  lifeSignal: AbortSignal,
): void {
  if (!omnibox || lifeSignal.aborted) return;
  let stack = activeOmniboxStacks.get(omnibox);
  if (!stack) {
    stack = [];
    activeOmniboxStacks.set(omnibox, stack);
  }
  stack.push(provider);
  omnibox.providers = [...omnibox.providers.filter((p) => p.id !== provider.id), provider];
  lifeSignal.addEventListener(
    'abort',
    () => {
      const idx = stack.indexOf(provider);
      if (idx >= 0) stack.splice(idx, 1);
      const fallback = stack.at(-1);
      const others = omnibox.providers.filter((p) => p.id !== provider.id);
      omnibox.providers = fallback ? [...others, fallback] : others;
    },
    { once: true },
  );
}

/**
 * Standard domain-free v2 plugin UI entrypoint invoked by any `clients/web/core/widgets.ts` shell host
 * (zero cross-plugin imports; `specs/workbench.md` §§1.2, 2.2, 4).
 */
export function _registerWidgets(registry: WidgetRegistry, host: ModelsPluginWidgetHost | undefined, isRootHidden: (root: HTMLElement) => boolean): void {
  const getRouting = host?.getSetting
    ? (): JsonObject | undefined => {
        const raw = host.getSetting!('models');
        return isRecord(raw) ? (raw as JsonObject) : undefined;
      }
    : undefined;
  _registerModelsWidgets(registry, {
    replace: true,
    ...(host?.signal ? { signal: host.signal } : {}),
    ...(host?.document ? { document: host.document } : {}),
    ...(host?.client ? { client: host.client } : {}),
    ...(host?.state?.sync
      ? {
          sync: host.state.sync,
          isOffline: () => isModelsSyncOffline(host.state!.sync!.peek()),
          isAuthRequired: () => isSyncAuthRequired(host.state!.sync!.peek()),
        }
      : {}),
    ...(host?.offlineCache !== undefined ? { offlineCache: host.offlineCache } : {}),
    ...(host?.prefetch ? { prefetch: host.prefetch } : {}),
    ...(host?.quotaVersion ? { quotaVersion: host.quotaVersion } : {}),
    ...(host?.catalogVersion ? { catalogVersion: host.catalogVersion } : {}),
    ...(host?.getStoreId ? { getStoreId: host.getStoreId } : {}),
    ...(host?.getInstanceId ? { getInstanceId: host.getInstanceId } : {}),
    ...(host?.getPrincipalHash ? { getPrincipalHash: host.getPrincipalHash } : {}),
    ...(host?.getViewerUserName ? { getViewerUserName: host.getViewerUserName } : {}),
    ...(host?.omnibox !== undefined ? { omnibox: host.omnibox } : {}),
    ...(host?.readOnly !== undefined ? { readOnly: host.readOnly } : {}),
    ...(host?.registerOmniboxProvider ? { registerOmniboxProvider: host.registerOmniboxProvider } : {}),
    ...(host?.omniboxConfig?.enabled === true ? {} : { registerOmnibox: false }),
    ...(host?.keyEngine ? { keyEngine: host.keyEngine } : {}),
    ...(getRouting ? { getRouting } : {}),
    ...(host?.routingVersion ? { routingVersion: host.routingVersion } : {}),
    ...(host?.navigate
      ? {
          onNavigate: (detail) => {
            // Explicitly clear omitted quota-owned URL keys (especially `focus`, `pool`, `model`,
            // `tab`, `scope`, `window`) so Workbench's merging `workbench.navigate` never carries a
            // stale `&focus=` across tab switches, window changes, or dial clicks.
            const next: Record<string, string> = { view: detail.view };
            if (detail.view === 'quota') {
              for (const k of QUOTA_OWNED_URL_KEYS) next[k] = '';
            }
            for (const [k, v] of Object.entries(detail.params)) {
              if (k !== 'view' && isSafeRecordKey(k)) next[k] = v;
            }
            host.navigate!(next, detail.replace ? { replace: true } : undefined);
          },
        }
      : {}),
  }, isRootHidden);
}

export interface ModelsRefreshResult {
  readonly ok: true;
  readonly status: 'updated' | 'partial' | 'no_collector';
  readonly updated: boolean;
  readonly warnings?: readonly string[];
}

export interface ModelsStoreEventDetail {
  readonly kind: string;
  readonly seq: number;
  readonly payload?: JsonObject;
  readonly syncRead?: Promise<void>;
}

export interface ModelsWorkbenchHost {
  readonly client?: ImpClient;
  readonly document?: Document;
  readonly dispatcher?: Pick<Dispatcher, 'undoStack'>;
  readonly state?: { readonly sync: ReadonlySignal<ModelsSyncLike & { readonly storeEpoch?: number }> };
  readonly offlineCache?: ModelsOfflineCacheLike | null;
  readonly getStoreId?: () => string;
  readonly isOffline?: () => boolean;
  readonly navigateView: (view: string, extra?: Readonly<Record<string, string>>) => void;
  readonly persistSetting?: (
    path: string,
    value: unknown,
    opts?: { readonly reset?: boolean },
  ) => Promise<{
    readonly ok: boolean;
    readonly error?: string;
    readonly status?: number;
    readonly code?: string;
    readonly prevModified?: boolean;
    readonly prevValue?: unknown;
  }>;
  readonly hydrateSettings?: () => Promise<unknown>;
  readonly refreshTables?: (tables: readonly string[]) => Promise<void>;
  readonly subscribeStoreEvents?: (
    listener: (ev: ModelsStoreEventDetail) => void,
    signal: AbortSignal,
  ) => () => void;
  readonly registerPlugin: (contribution: {
    readonly plugin: 'models';
    readonly pageHooks: readonly [{
      readonly id: 'quota';
      readonly auxData?: ReadonlySignal<QuotaAuxViewSnapshot | null>;
      readonly parseSlashArgs: (raw: string) => Readonly<Record<string, string>> | null;
      readonly isDetailOpen: (params: Readonly<Record<string, string>>) => boolean;
      readonly onUnwindDetail: (params: Readonly<Record<string, string>>) => Readonly<Record<string, string>> | null;
      readonly onRefresh: () => Promise<void>;
    }];
    readonly commands: readonly CommandSpec[];
    readonly slashAliases: readonly [{
      readonly slash: 'model';
      readonly title: '/model';
      readonly commandId: 'models.set_default';
      readonly description: string;
      readonly icon: 'terminal';
      readonly parseArgs: (raw: string) => Readonly<Record<string, unknown>>;
    }];
  }) => () => void;
}

const MODELS_REFRESH_ACK_MS = 4_000;
const MODELS_REFRESH_TIMEOUT_MS = 180_000;
const MODELS_QUOTA_SYNC_TABLES: readonly string[] = frz([
  'models',
  'quota_profiles',
  'quota_snapshots',
  'usage_events',
]);

const latestQuotaSnapByDoc = new WeakMap<Document, Signal<QuotaSnapshot | null>>();
function getQuotaAuxSnapSignal(doc: Document): Signal<QuotaSnapshot | null> {
  let s = latestQuotaSnapByDoc.get(doc);
  if (!s) { s = signal<QuotaSnapshot | null>(null); latestQuotaSnapByDoc.set(doc, s); }
  return s;
}

/** Parses `/quota <arg>` into `{ tab }` (`specs/workbench.md` §7.3). */
function parseQuotaSlashArgs(raw: string): Readonly<Record<string, string>> {
  const arg = raw.trim().toLowerCase();
  if (arg === 'models' || arg === 'all' || arg === 'slots' || arg === 'guardrails' || arg === 'guardrail') {
    return { tab: 'slots' };
  }
  return {};
}

/**
 * Standard Workbench plugin entrypoint wiring `models`'s `quota` page hooks and
 * plugin-owned `models.set_default` (`/model`) + `models.refresh` commands (`specs/workbench.md` §7.3).
 */
export function registerWorkbenchPlugin(wb: ModelsWorkbenchHost): () => void {
  const ac = new AbortController();
  const client = wb.client ?? getDefaultImpClient();
  const doc = resolveDoc(wb.document);
  const toasts = doc ? createWorkingToasts(doc, ac.signal) : null;
  let undoSeq = 0;
  let refreshInflight: Promise<ModelsRefreshResult> | null = null;

  const checkOffline = (): boolean =>
    Boolean(wb.isOffline?.()) || isModelsSyncOffline(wb.state?.sync.peek());
  const resolveWbStoreId = (): string =>
    trimStr(wb.getStoreId?.()) || trimStr(wb.state?.sync.peek().storeId) || 'default';
  const sourcesFor = (sid: string): RegisteredModelsSource[] => {
    const st = clientModelsStores.get(client);
    return st ? [...st.sources].filter((s) => s.isActive() && s.getScope().storeId === sid) : [];
  };
  const reloadSources = (sid: string): Promise<void> =>
    Promise.all(sourcesFor(sid).map((s) => s.reloadFromHost())).then(() => undefined);
  const wipeWbAuth = (sid: string): void => {
    if (doc) getQuotaAuxSnapSignal(doc).value = null;
    const rawCache = getModelsOfflineCache(wb.offlineCache);
    wipeClientAuth(client, resolveModelsScope(client, rawCache, { getStoreId: () => sid }), rawCache);
  };
  const syncTablesForRefresh = (): readonly string[] => {
    const st = clientModelsStores.get(client);
    return st && hasActiveSource(st) ? [] : MODELS_QUOTA_SYNC_TABLES;
  };
  let prevWbSid = resolveWbStoreId();
  const stopWbSync = wb.state?.sync && toasts
    ? effect(() => {
        const s = wb.state!.sync.value;
        if (!s) return;
        const sid = trimStr(wb.getStoreId?.()) || trimStr(s.storeId) || 'default';
        if (isSyncAuthRequired(s) || sid !== prevWbSid) {
          prevWbSid = sid;
          untrack(() => toasts.clear());
        }
      })
    : null;

  const runSetDefault = async (
    model: string,
    reset: boolean,
    notifyToast: boolean,
    fromUndo = false,
    cmdSig?: AbortSignal,
    opId?: string,
  ): Promise<{ readonly model: string; readonly reset: boolean; readonly ok?: boolean }> => {
    const ts = notifyToast ? toasts : null;
    if (checkOffline()) emitOfflineDefault(ts);
    const doReset = reset || model.length === 0;
    const fb = doReset ? 'Could not reset default model' : `Could not set default model to ${model}`;
    const sid = resolveWbStoreId();
    if (!wb.persistSetting) {
      const info = classifyModelsError({ error: 'Settings unavailable.' }, fb);
      if (notifyToast) { settleDefaultErr(ts, null, info); return { model, reset, ok: false }; }
      recordCmdOutcome(opId, { overlays: new Set(), err: info });
      throw makeModelsErr(info);
    }
    const wt = ts?.open(doReset ? 'Resetting default model…' : `${fromUndo ? 'Restoring' : 'Setting'} default model to ${model}…`) ?? null;
    const toks = doReset
      ? []
      : sourcesFor(sid).map((s) => [
          s,
          s.optDefault.begin(model, () => { if (s.isActive()) ts?.dismiss(wt); }),
          s.optDefault.epoch(),
        ] as const);
    const dropAll = (): void => { for (const [s, t] of toks) s.optDefault.drop(t); };
    const onAbort = (): void => { dropAll(); ts?.dismiss(wt); };
    ac.signal.addEventListener('abort', onAbort, { once: true });
    cmdSig?.addEventListener('abort', onAbort, { once: true });
    const dead = (): boolean =>
      ac.signal.aborted || Boolean(cmdSig?.aborted) || isSyncAuthRequired(wb.state?.sync.peek()) ||
      resolveWbStoreId() !== sid || toks.some(([s, , ep]) => s.isActive() && s.optDefault.epoch() !== ep);
    const fail = (raw: unknown): { readonly model: string; readonly reset: boolean; readonly ok: false } => {
      const info = classifyModelsError(raw, fb);
      let reload: Promise<void> | undefined;
      let overlays = new Set<DefaultOverlay>();
      if (dead()) {
        onAbort();
      } else if (info.kind === 'auth') {
        dropAll();
        toasts?.clear();
        wipeWbAuth(sid);
      } else {
        dropAll();
        settleDefaultErr(ts, wt, info);
        if (info.kind === 'conflict') {
          invalidateClientModelsCache(client, { storeId: sid });
          void Promise.resolve(wb.hydrateSettings?.()).catch(() => undefined);
          const srcs = sourcesFor(sid);
          if (srcs.length > 0) {
            overlays = new Set(srcs.map((s) => s.optDefault));
            reload = Promise.all(srcs.map((s) => s.reloadFromHost())).then(() => undefined);
          }
        }
      }
      if (notifyToast) return { model, reset, ok: false };
      recordCmdOutcome(opId, { overlays, err: info, ...(reload ? { reload } : {}) });
      throw makeModelsErr(info);
    };
    let res: Awaited<ReturnType<NonNullable<ModelsWorkbenchHost['persistSetting']>>>;
    try {
      res = await wb.persistSetting('models.default', model, { reset: doReset });
    } catch (err) {
      return fail(err);
    } finally {
      ac.signal.removeEventListener('abort', onAbort);
      cmdSig?.removeEventListener('abort', onAbort);
    }
    if (!res.ok) return fail(res);
    invalidateClientModelsCache(client, { storeId: sid });
    if (dead()) { onAbort(); return { model, reset }; }
    for (const [s, t] of toks) s.optDefault.commit(t);
    const srcs = sourcesFor(sid);
    const overlays = new Set(srcs.map((s) => s.optDefault));
    const reload = srcs.length > 0 ? Promise.all(srcs.map((s) => s.reloadFromHost())).then(() => undefined) : undefined;
    if (reload) void reload.finally(dropAll);
    else dropAll();
    recordCmdOutcome(opId, { overlays, ...(reload ? { reload } : {}) });
    const prevModified = Boolean(res.prevModified);
    const prevValue = typeof res.prevValue === 'string' ? res.prevValue : '';
    const changed = doReset ? prevModified : prevValue !== model;
    const undoModel = prevModified && prevValue ? prevValue : '';
    const undoReset = !undoModel;
    if (!fromUndo && wb.dispatcher && changed) {
      wb.dispatcher.undoStack.push({
        id: `models-default-${++undoSeq}`,
        commandId: 'models.set_default',
        label: doReset ? 'Reset default model' : `Set default model to ${model}`,
        timestamp: Date.now(),
        source: 'omnibox',
        undo: async () => { await runSetDefault(undoModel, undoReset, false, true); },
        redo: async () => { await runSetDefault(model, doReset, false, true); },
      });
    }
    const canUndo = !fromUndo && changed;
    ts?.settle(wt, {
      title: doReset ? 'Default model reset' : `Default model: ${model}`,
      tone: 'ok',
      durationMs: canUndo ? 5000 : 2500,
      ...(canUndo ? { undo: () => { void runSetDefault(undoModel, undoReset, true, true).catch(() => undefined); } } : {}),
    });
    return { model, reset };
  };

  const runModelsRefresh = (): Promise<ModelsRefreshResult> => {
    if (checkOffline()) return Promise.reject(makeOfflineOneWayError());
    if (refreshInflight) return refreshInflight;
    const job = (async (): Promise<ModelsRefreshResult> => {
      type WaitOutcome =
        | { kind: 'updated'; warnings: string[]; syncRead?: Promise<void> }
        | { kind: 'failed'; error: string }
        | { kind: 'no_collector' };
      const buffered: ModelsStoreEventDetail[] = [];
      let requestSeq: number | null = null;
      let sawTaggedAck = false;
      let finishWait: ((o: WaitOutcome) => void) | null = null;
      let timer: ReturnType<typeof setTimeout> | undefined;
      const armTimer = (ms: number, fn: () => void): void => {
        if (timer !== undefined) clearTimeout(timer);
        timer = setTimeout(fn, ms);
      };
      const consume = (ev: ModelsStoreEventDetail): void => {
        if (
          ev.kind !== 'quota.updated' &&
          ev.kind !== 'quota.refresh.started' &&
          ev.kind !== 'quota.refresh.failed'
        ) {
          return;
        }
        if (requestSeq === null) {
          buffered.push(ev);
          return;
        }
        const taggedSeq =
          ev.payload && typeof ev.payload['request_seq'] === 'number' && Number.isFinite(ev.payload['request_seq'])
            ? ev.payload['request_seq']
            : null;
        if (taggedSeq !== null ? taggedSeq < requestSeq : ev.seq <= requestSeq) return;
        if (ev.kind === 'quota.refresh.started') {
          if (taggedSeq !== null) sawTaggedAck = true;
          armTimer(MODELS_REFRESH_TIMEOUT_MS, () =>
            finishWait?.({ kind: 'failed', error: 'Quota refresh timed out; keeping last recorded telemetry.' }),
          );
          return;
        }
        if (sawTaggedAck && taggedSeq === null) return;
        if (ev.kind === 'quota.updated') {
          const rawW = ev.payload?.['warnings'];
          const warnings = Array.isArray(rawW)
            ? rawW.filter((w): w is string => typeof w === 'string' && w.trim().length > 0)
            : [];
          finishWait?.({ kind: 'updated', warnings, ...(ev.syncRead ? { syncRead: ev.syncRead } : {}) });
        } else if (ev.kind === 'quota.refresh.failed') {
          const msg =
            ev.payload && typeof ev.payload['error'] === 'string' && ev.payload['error'].trim()
              ? ev.payload['error'].trim()
              : 'Quota refresh failed; keeping last recorded telemetry.';
          finishWait?.({ kind: 'failed', error: msg });
        }
      };
      const unsub = wb.subscribeStoreEvents?.(consume, ac.signal);
      const storeId = resolveWbStoreId();
      try {
        let json: unknown;
        if (isModelsDirectStoreCandidate()) {
          const ds = await import('./quota_direct_store.js');
          const cfg = await ds.resolveModelsDirectStore(client, ac.signal);
          json = cfg
            ? await ds.refreshModelsViaDirectStore(client, cfg, { storeId, force: true, signal: ac.signal })
            : await client.json<unknown>(withStoreQuery('/api/models/refresh', {}, storeId), {
                method: 'POST',
                headers: { 'content-type': 'application/json' },
                body: JSON.stringify({ force: true }),
                signal: ac.signal,
              });
        } else {
          json = await client.json<unknown>(withStoreQuery('/api/models/refresh', {}, storeId), {
            method: 'POST',
            headers: { 'content-type': 'application/json' },
            body: JSON.stringify({ force: true }),
            signal: ac.signal,
          });
        }
        invalidateClientModelsCache(client, { storeId });
        const evObj = isRecord(json) && isRecord(json['event']) ? json['event'] : null;
        const seq =
          evObj && typeof evObj['seq'] === 'number' && Number.isFinite(evObj['seq'])
            ? evObj['seq']
            : undefined;
        if (!wb.subscribeStoreEvents || seq === undefined || ac.signal.aborted) {
          await wb.refreshTables?.(syncTablesForRefresh());
          return { ok: true, status: 'updated', updated: true };
        }
        const outcome = await new Promise<WaitOutcome>((resolve) => {
          let settled = false;
          const settle = (val: WaitOutcome): void => {
            if (settled) return;
            settled = true;
            if (timer !== undefined) {
              clearTimeout(timer);
              timer = undefined;
            }
            ac.signal.removeEventListener('abort', onAbort);
            resolve(val);
          };
          const onAbort = (): void => settle({ kind: 'no_collector' });
          ac.signal.addEventListener('abort', onAbort, { once: true });
          finishWait = settle;
          requestSeq = seq;
          armTimer(MODELS_REFRESH_ACK_MS, () => settle({ kind: 'no_collector' }));
          for (const b of buffered.splice(0)) {
            consume(b);
            if (settled) return;
          }
        });
        await (outcome.kind === 'updated' && outcome.syncRead
          ? outcome.syncRead
          : wb.refreshTables?.(syncTablesForRefresh()));
        invalidateClientModelsCache(client, { storeId });
        if (outcome.kind === 'failed') throw new Error(outcome.error);
        if (outcome.kind === 'no_collector') {
          return {
            ok: true,
            status: 'no_collector',
            updated: false,
            warnings: ['No active quota collector responded; showing stored telemetry.'],
          };
        }
        return outcome.warnings.length > 0
          ? { ok: true, status: 'partial', updated: true, warnings: outcome.warnings }
          : { ok: true, status: 'updated', updated: true };
      } catch (err) {
        if (!ac.signal.aborted && isAuthError(err)) wipeWbAuth(storeId);
        throw err;
      } finally {
        if (timer !== undefined) clearTimeout(timer);
        unsub?.();
      }
    })().finally(() => {
      if (refreshInflight === job) refreshInflight = null;
    });
    refreshInflight = job;
    return job;
  };

  const quotaAuxSig = doc ? getQuotaAuxSnapSignal(doc) : null;
  const quotaAuxData = computed<QuotaAuxViewSnapshot>(() =>
    buildQuotaAuxSnapshot(quotaAuxSig ? quotaAuxSig.value : null, {
      offline: Boolean(wb.isOffline?.()) || isModelsSyncOffline(wb.state?.sync.value),
    }),
  );

  const unregister = wb.registerPlugin({
    plugin: 'models',
    pageHooks: [
      {
        id: 'quota',
        auxData: quotaAuxData,
        parseSlashArgs: parseQuotaSlashArgs,
        isDetailOpen: (p) => p['view'] === 'quota' && Boolean((p['focus'] ?? '') || (p['pool'] ?? '')),
        onUnwindDetail: (p) => (
          (p['focus'] || p['pool'] || p['model'])
            ? { focus: '', pool: '', model: '' }
            : null
        ),
        onRefresh: async () => {
          await runModelsRefresh();
          if (!ac.signal.aborted) await reloadSources(resolveWbStoreId());
        },
      },
    ],
    commands: [
      {
        id: 'models.set_default',
        title: 'Set default model',
        description: 'Persist models.default via /api/settings with full undo support.',
        category: 'Models',
        door: 'two-way',
        capabilities: ['plugin.action:models'],
        expose: { omnibox: false, webmcp: 'direct' },
        run: async (args, cmdCtx) => {
          if (args['openSettings'] === true) {
            wb.navigateView('settings', { section: 'models', q: '' });
            return { openedSettings: true };
          }
          const model = trimStr(args['model']);
          const reset = args['reset'] === true;
          const notifyToast = args['notify'] === true;
          if (!model && !reset) {
            if (checkOffline()) emitOfflineDefault(notifyToast ? toasts : null);
            throw new Error('Model id is required.');
          }
          return runSetDefault(model, reset, notifyToast, false, cmdCtx?.signal, cmdCtx?.clientOpId);
        },
      },
      {
        id: 'models.quota.open',
        title: 'Open Quota',
        description: 'Open the shared-slot Quota view.',
        category: 'Models',
        icon: 'gauge',
        door: 'read',
        capabilities: ['ui.navigate'],
        expose: { omnibox: false, webmcp: 'direct' },
        run: (args) => {
          const scope = trimStr(args['scope']);
          const q = trimStr(args['q']);
          const focus = trimStr(args['focus']);
          const { view: _v, ...extra } = buildQuotaNavDetail({
            ...(scope ? { scope: normalizeScopeFilter(scope) } : {}),
            ...(q ? { q } : {}),
            ...(focus ? { focus } : {}),
          }).params;
          wb.navigateView('quota', extra);
          return { view: 'quota' };
        },
      },
      {
        id: 'models.guardrails.open',
        title: 'Open Slots',
        description: 'Open shared-slot pools, guardrails, and telemetry.',
        category: 'Models',
        icon: 'gauge',
        door: 'read',
        capabilities: ['ui.navigate'],
        expose: { omnibox: false, webmcp: 'direct' },
        run: (args) => {
          const focus = trimStr(args['focus']);
          const { view: _v, ...extra } = buildQuotaNavDetail({
            scope: 'shared-slot',
            ...(focus ? { focus } : {}),
          }).params;
          wb.navigateView('quota', extra);
          return { view: 'quota', tab: 'slots' };
        },
      },
      {
        id: 'models.refresh',
        title: 'Refresh model quota',
        description: 'Refresh model catalog and live quota telemetry.',
        category: 'Models',
        door: 'two-way',
        capabilities: ['plugin.action:models'],
        expose: { omnibox: false, webmcp: 'direct' },
        run: async () => runModelsRefresh(),
      },
    ],
    slashAliases: [
      {
        slash: 'model',
        title: '/model',
        commandId: 'models.set_default',
        description: 'Set default model or open model settings',
        icon: 'terminal',
        parseArgs: (raw: string) => {
          const model = raw.trim();
          return model ? { model, notify: true } : { openSettings: true };
        },
      },
    ],
  });

  return () => {
    stopWbSync?.();
    ac.abort();
    toasts?.clear();
    unregister();
  };
}

/**
 * Registers first-party `models.quota_pill` and `models.quota` widgets (and `models.omnibox.models`
 * when `opts.omnibox` is provided) on a `clients/web/core/widgets.ts` `WidgetRegistry`.
 */
export function _registerModelsWidgets(registry: WidgetRegistry, opts: RegisterModelsWidgetsOptions | undefined, isRootHidden: (root: HTMLElement) => boolean): void {
  const now = opts?.now ?? Date.now;
  const tickMs = opts?.tickMs ?? MODELS_QUOTA_TICK_MS;
  const httpSource = opts?.client
    ? createHttpQuotaFeedSource({
        client: opts.client,
        ...(opts.getStoreId ? { getStoreId: opts.getStoreId } : {}),
        ...(opts.getInstanceId ? { getInstanceId: opts.getInstanceId } : {}),
        ...(opts.getPrincipalHash ? { getPrincipalHash: opts.getPrincipalHash } : {}),
        ...(opts.getViewerUserName ? { getViewerUserName: opts.getViewerUserName } : {}),
        ...(opts.offlineCache !== undefined ? { offlineCache: opts.offlineCache } : {}),
        ...(opts.sync ? { sync: opts.sync } : {}),
        ...(opts.quotaVersion ? { quotaVersion: opts.quotaVersion } : {}),
        ...(opts.catalogVersion ? { catalogVersion: opts.catalogVersion } : {}),
        ...(opts.signal ? { signal: opts.signal } : {}),
        ...(opts.isOffline ? { isOffline: opts.isOffline } : {}),
        ...(opts.isAuthRequired ? { isAuthRequired: opts.isAuthRequired } : {}),
        ...(opts.document !== undefined ? { document: opts.document } : {}),
        ...(opts.reactiveMinIntervalMs !== undefined
          ? { reactiveMinIntervalMs: opts.reactiveMinIntervalMs }
          : {}),
      })
    : null;
  const sharedOpt = httpSource?.optDefault ?? createDefaultOverlay();
  const regShared = {
    trust: 'first-party' as const,
    ...(opts?.replace !== undefined ? { replace: opts.replace } : {}),
    ...(opts?.signal !== undefined ? { signal: opts.signal } : {}),
  };
  const mkEnv = (
    root: HTMLElement,
    ctx: WidgetContext,
    feed: StateFeed,
    onTaintBlocked: () => void,
  ): DefaultChangeEnv => {
    const d = resolveDoc(opts?.document ?? root.ownerDocument);
    return { ctx, feed, opts, toasts: d ? createWorkingToasts(d, ctx.signal) : null, onTaintBlocked };
  };
  const attachOmni = (
    ctx: WidgetContext,
    feed: StateFeed,
    refreshing: Signal<boolean>,
    isReadOnly: () => boolean,
    env: DefaultChangeEnv,
    waitReadyOverride?: (signal: AbortSignal) => Promise<void>,
  ): void => {
    const waitReady = waitReadyOverride ?? (httpSource ? (sig: AbortSignal) => httpSource.waitReady(sig) : undefined);
    const prov = createModelsOmniboxProvider(() => feed.snapshot.value, {
      isReadOnly,
      ...(waitReady ? { waitReady } : {}),
      ...(opts?.keyEngine ? { chordsFor: (id: string) => opts.keyEngine!.chordsFor(id) } : {}),
      onSelectModel: (id) => {
        if (!isReadOnly()) runDefaultModelChangeSafely(id, feed.snapshot.value.defaultModel, env);
      },
      onOpenQuota: (scope, focus) => {
        applyNavigationToState(ctx.state, buildQuotaNavDetail({ ...(scope ? { scope } : {}), ...(focus ? { focus } : {}) }), opts?.onNavigate);
      },
      onRefresh: () => { void runDispatchRefresh(ctx, refreshing, feed, opts); },
    });
    if (opts?.registerOmnibox !== false) {
      if (opts?.registerOmniboxProvider) opts.registerOmniboxProvider(prov, ctx.signal);
      else registerOmniboxOnMount(opts?.omnibox, prov, ctx.signal);
    }
  };

  registry.register(MODELS_QUOTA_PILL_MANIFEST, {
    ...regShared,
    slot: 'bottom-nav',
    order: 50,
    factory(root, ctx) {
      defineModelsQuotaPill();
      const passiveFeed =
        httpSource && ctx.chromeSummary
          ? createPassiveChromePillFeed(ctx.state, ctx.signal, ctx.chromeSummary, httpSource, {
              now,
              ...(opts?.getRouting ? { getRouting: opts.getRouting } : {}),
              ...(opts?.routingVersion ? { routingVersion: opts.routingVersion } : {}),
              optDefault: sharedOpt,
              document: resolveDoc(opts?.document ?? root.ownerDocument),
            })
          : null;
      const feed: StateFeed =
        passiveFeed ??
        createStateFeed(ctx.state, ctx.signal, {
          now,
          tickMs,
          initialWindow: '5m',
          syncHttpWindow: false,
          ...(opts?.getRouting ? { getRouting: opts.getRouting } : {}),
          ...(opts?.routingVersion ? { routingVersion: opts.routingVersion } : {}),
          httpSource,
          optDefault: sharedOpt,
          isHidden: () => isRootHidden(root),
        });
      const refreshing = signal(false);
      const taint = watchRootTaint(root, Boolean(opts?.readOnly), ctx.signal);
      const env = mkEnv(root, ctx, feed, taint.forceTaintClamp);

      const pill = root.ownerDocument.createElement(IMP_MODELS_QUOTA_PILL_TAG) as ImpModelsQuotaPill;
      const auxSig = getQuotaAuxSnapSignal(root.ownerDocument);
      let lastPublishedSnap: QuotaSnapshot | null = null;
      const stop = effect(() => {
        const snap = feed.snapshot.value;
        const isRefreshing = refreshing.value;
        const isOffline = feed.offline.value;
        untrack(() => batch(() => {
          pill.snapshot = snap;
          pill.refreshing = isRefreshing;
          pill.offline = isOffline;
          lastPublishedSnap = snap;
          auxSig.value = snap;
        }));
      });
      root.replaceChildren(pill);
      ctx.signal.addEventListener(
        'abort',
        () => {
          stop();
          if (auxSig.peek() === lastPublishedSnap) auxSig.value = null;
          pill.closePopover();
          root.replaceChildren();
        },
        { once: true },
      );

      attachOmni(
        ctx,
        feed,
        refreshing,
        taint.isReadOnly,
        env,
        passiveFeed ? (sig) => passiveFeed.hydrateOnDemand(sig) : undefined,
      );

      if (passiveFeed) {
        pill.addEventListener(
          'imp-open-change',
          () => {
            if (pill.popoverOpen) void passiveFeed.hydrateOnDemand(ctx.signal);
          },
          { signal: ctx.signal },
        );
      }
      pill.addEventListener(
        'imp-quota-refresh',
        () => {
          void runDispatchRefresh(ctx, refreshing, feed, opts);
        },
        { signal: ctx.signal },
      );
      pill.addEventListener(
        'imp-quota-navigate',
        (ev) => applyNavigationToState(ctx.state, (ev as CustomEvent<QuotaNavigateDetail>).detail, opts?.onNavigate),
        { signal: ctx.signal },
      );
    },
  });

  registry.register(MODELS_QUOTA_VIEW_MANIFEST, {
    ...regShared,
    slot: 'main',
    order: 20,
    factory(root, ctx) {
      defineModelsQuotaView();
      const initRoute = parseQuotaParams(ctx.params.value);
      const isViewHidden = (): boolean => isRootHidden(root);
      const feed = createStateFeed(ctx.state, ctx.signal, {
        now,
        tickMs,
        initialWindow: initRoute.window ?? DEFAULT_QUOTA_WINDOW,
        ...(opts?.getRouting ? { getRouting: opts.getRouting } : {}),
        ...(opts?.routingVersion ? { routingVersion: opts.routingVersion } : {}),
        httpSource,
        optDefault: sharedOpt,
        isHidden: isViewHidden,
      });
      const refreshing = signal(false);

      const view = root.ownerDocument.createElement(IMP_MODELS_QUOTA_VIEW_TAG) as ImpModelsQuotaView;
      const taint = watchRootTaint(root, Boolean(opts?.readOnly), ctx.signal, (ro) => {
        view.readOnly = ro;
      });
      const env = mkEnv(root, ctx, feed, taint.forceTaintClamp);

      const isSharedSlotKey = (key: string): boolean =>
        feed.snapshot.peek().buckets.some(
          (b) => b.scopeCategory === 'shared-slot' && (b.bucketKey === key || b.bucketId === key),
        );
      const maybeLoadSlotsHistory = (win: QuotaWindowId, force = false): void => {
        if (!feed.ensureSlotsHistory || ctx.signal.aborted || isViewHidden()) return;
        if (feed.loading.peek() || feed.offline.peek()) return;
        if (feed.snapshot.peek().scopes.sharedSlot <= 0) return;
        void feed.ensureSlotsHistory(win, force);
      };

      // Seed initial route scope/query/plot state and frame-0 snapshot before connecting so setup() renders once with 0 flash.
      view.scope = 'shared-slot';
      if (initRoute.query) view.query = initRoute.query;
      if (initRoute.metric) view.plotMetric = initRoute.metric;
      if (initRoute.series) view.plotSeries = initRoute.series;
      if (initRoute.slot) view.plotSlot = initRoute.slot;

      const stopSync = effect(() => {
        const snap = feed.snapshot.value;
        const isLoading = feed.loading.value;
        const isRefreshing = refreshing.value;
        const isOffline = feed.offline.value;
        const err = feed.error.value;
        const win = feed.window.value;
        const hLoading = feed.historyLoading?.value ?? false;
        const hErr = feed.historyError?.value ?? '';
        untrack(() => {
          batch(() => {
            view.refreshing = isRefreshing;
            view.offline = isOffline;
            view.error = err;
            view.window = win;
            view.historyLoading = hLoading;
            view.historyError = hErr;
            // Populate snapshot before clearing `loading` so initial hydration never flashes `empty`.
            if (isLoading) {
              view.loading = true;
              view.snapshot = snap;
            } else {
              view.snapshot = snap;
              view.loading = false;
            }
          });
          if (!isLoading && !isOffline && snap.scopes.sharedSlot > 0) {
            maybeLoadSlotsHistory(win, false);
          }
        });
      });
      root.replaceChildren(view);

      let activeBucketKey: string | null = initRoute.pool ?? null;
      const pfGlobal = (globalThis as Record<symbol, unknown>)[MODELS_PREFETCH_SYMBOL];
      const pfShared = opts?.prefetch ?? (
        pfGlobal && typeof pfGlobal === 'object' && typeof (pfGlobal as PrefetchScheduler).intent === 'function'
          ? (pfGlobal as PrefetchScheduler) : null
      );
      const pfSync = opts?.sync ?? ctx.state.sync;
      const pfStoreId = (): string => opts?.getStoreId?.()?.trim() || pfSync?.peek().storeId?.trim() || 'default';
      const pfScopeOf = () => ({
        instanceId: opts?.getInstanceId?.() ?? opts?.client?.instanceId ?? '',
        principal: opts?.getPrincipalHash?.() || opts?.getViewerUserName?.() || '',
        storeId: pfStoreId(),
      });
      const pf = httpSource && opts?.client && typeof opts.client.fetch === 'function'
        ? (pfShared ?? createPrefetchScheduler({
            client: opts.client,
            scope: pfScopeOf(),
            authState: opts.isAuthRequired?.() || isSyncAuthRequired(pfSync?.peek()) ? 'expired' : 'authenticated',
          }))
        : null;
      const pfOwned = new Set<string>();
      const pfBySrc = new Map<'pointer' | 'focus', string>();
      let pfPromoted = '';
      const pfCancel = (): void => {
        if (pf) for (const k of [...pfOwned]) pf.cancel(k);
        pfOwned.clear(); pfBySrc.clear(); pfPromoted = '';
      };
      const pfCancelSrc = (src: 'pointer' | 'focus'): void => {
        const k = pfBySrc.get(src);
        if (!k) return;
        pfBySrc.delete(src);
        if (k !== pfPromoted && ![...pfBySrc.values()].includes(k) && pfOwned.delete(k)) pf?.cancel(k);
      };
      const pfConsume = (k: string): void => {
        if (!pf || !k) return;
        void pf.consume(k);
        pfOwned.delete(k);
        if (pfPromoted === k) pfPromoted = '';
        for (const [s, v] of pfBySrc) if (v === k) pfBySrc.delete(s);
      };
      const pfConsumeBucket = (bk: string, win: QuotaWindowId, slotsOnly: boolean): void => {
        pfConsume(withStoreQuery('/api/usage/series', { window: win, bucket: bk.trim(), ...(slotsOnly ? { slots_only: '1' } : {}) }, pfStoreId()));
      };
      const applyParams = (params: JsonObject): void => {
        httpSource?.syncScopeAndLoad();
        const route = parseQuotaParams(params);
        const nextWindow = route.window ?? DEFAULT_QUOTA_WINDOW;
        if (nextWindow !== feed.window.value) {
          pfConsume(withStoreQuery('/api/quota/summary', { window: nextWindow }, pfStoreId()));
          feed.window.value = nextWindow;
        }
        if (route.pool) {
          activeBucketKey = route.pool;
          const so = isSharedSlotKey(route.pool);
          pfConsumeBucket(route.pool, nextWindow, so);
          void feed.ensureBucketHistory?.(route.pool, nextWindow, so);
        }
        view.applyRoute({
          scope: 'shared-slot',
          window: nextWindow,
          metric: route.metric ?? DEFAULT_SLOT_PLOT_DIM,
          series: route.series ?? DEFAULT_SLOT_PLOT_SERIES,
          slot: route.slot ?? '',
          query: route.query ?? '',
          ...(route.pool ? { pool: route.pool } : {}),
          ...(route.model ? { model: route.model } : {}),
        });
        if (isLegacyQuotaTab(params['tab']) || isLegacyQuotaTab(params['scope']) || params['view'] === 'guardrails') {
          const normalized = buildQuotaNavDetail({
            scope: 'shared-slot',
            ...(route.window ? { window: route.window } : {}),
            ...(route.metric ? { metric: route.metric } : {}),
            ...(route.series ? { series: route.series } : {}),
            ...(route.slot ? { slot: route.slot } : {}),
            ...(route.query ? { q: route.query } : {}),
            ...(route.pool ? { focus: route.pool } : {}),
            ...(route.model ? { model: route.model } : {}),
            replace: true,
          });
          queueMicrotask(() => {
            if (ctx.signal.aborted || ctx.params.value !== params) return;
            applyNavigationToState(ctx.state, normalized, opts?.onNavigate);
          });
        }
      };
      const initParams = ctx.params.value;
      if (
        initRoute.pool ||
        initRoute.model ||
        isLegacyQuotaTab(initParams['tab']) ||
        isLegacyQuotaTab(initParams['scope']) ||
        initParams['view'] === 'guardrails'
      ) {
        applyParams(initParams);
      }
      const unsubParams = ctx.params.subscribe(applyParams);

      try {
        ctx.registerCommand<{ scope?: string; q?: string; focus?: string }>({
          id: 'models.quota.open',
          title: 'Open Quota',
          description: 'Open the shared-slot Quota view',
          door: 'read',
          capabilities: ['ui.navigate'],
          argsSchema: {
            type: 'object',
            additionalProperties: false,
            properties: {
              scope: { type: 'string', enum: ['shared-slot', 'models'] },
              q: { type: 'string' },
              focus: { type: 'string' },
            },
          },
          run: (args) => {
            const scope = args.scope ? normalizeScopeFilter(args.scope) : undefined;
            applyNavigationToState(
              ctx.state,
              buildQuotaNavDetail({
                ...(scope ? { scope } : {}),
                ...(args.q ? { q: args.q } : {}),
                ...(args.focus ? { focus: args.focus } : {}),
              }),
              opts?.onNavigate,
            );
          },
        });
      } catch {
        // Ignore duplicate command registration when multiple quota panes are split.
      }
      try {
        ctx.registerCommand<{ focus?: string }>({
          id: 'models.guardrails.open',
          title: 'Open Slots',
          description: 'Open shared-slot pools, guardrails, and telemetry',
          door: 'read',
          capabilities: ['ui.navigate'],
          argsSchema: {
            type: 'object',
            additionalProperties: false,
            properties: { focus: { type: 'string' } },
          },
          run: (args) => {
            applyNavigationToState(
              ctx.state,
              buildQuotaNavDetail({
                scope: 'shared-slot',
                ...(args.focus ? { focus: args.focus } : {}),
              }),
              opts?.onNavigate,
            );
          },
        });
      } catch {
        // Ignore duplicate command registration when multiple quota panes are split.
      }

      if (opts?.onRefresh) {
        try {
          ctx.registerCommand({
            id: 'models.refresh',
            title: 'Refresh quota',
            description: 'Refresh model catalog and quota telemetry',
            door: 'two-way',
            capabilities: ['plugin.action:models'],
            argsSchema: { type: 'object', additionalProperties: false },
            run: async () => {
              if (opts?.isOffline?.() || isModelsSyncOffline(ctx.state?.sync?.peek())) {
                throw makeOfflineOneWayError();
              }
              await runDispatchRefresh(ctx, refreshing, feed, opts);
            },
          });
        } catch {
          // Tainted or duplicate registration.
        }
      }

      if (opts?.onSetDefaultModel && !taint.isReadOnly()) {
        try {
          ctx.registerCommand<{ model: string }>({
            id: 'models.set_default',
            title: 'Set default model',
            description: 'Switch the active default completion model',
            door: 'two-way',
            capabilities: ['plugin.action:models'],
            argsSchema: {
              type: 'object',
              additionalProperties: false,
              required: ['model'],
              properties: { model: { type: 'string' } },
            },
            run: async (args) => {
              await applyDefaultModelChange(args.model, feed.snapshot.value.defaultModel, env);
            },
          });
        } catch (err) {
          const code = (err as { code?: string })?.code;
          if (code === 'E_TAINT_BLOCKED') taint.forceTaintClamp();
        }
      }

      attachOmni(ctx, feed, refreshing, taint.isReadOnly, env);

      view.addEventListener(
        'imp-quota-refresh',
        () => {
          void runDispatchRefresh(ctx, refreshing, feed, opts).then(() => {
            maybeLoadSlotsHistory(feed.window.peek(), true);
          });
        },
        { signal: ctx.signal },
      );
      view.addEventListener(
        'imp-quota-history-request',
        (ev) => {
          const d = (ev as CustomEvent<QuotaHistoryRequestDetail>).detail;
          maybeLoadSlotsHistory(normalizeWindowId(d?.window ?? feed.window.peek()), Boolean(d?.force));
        },
        { signal: ctx.signal },
      );
      view.addEventListener(
        'imp-quota-inspect',
        (ev) => {
          const d = (ev as CustomEvent<{ readonly bucketKey: string; readonly window: QuotaWindowId }>).detail;
          if (d?.bucketKey) {
            activeBucketKey = d.bucketKey;
            const win = d.window ?? feed.window.value, so = isSharedSlotKey(d.bucketKey);
            pfConsumeBucket(d.bucketKey, win, so);
            void feed.ensureBucketHistory?.(d.bucketKey, win, so);
          }
        },
        { signal: ctx.signal },
      );
      view.addEventListener(
        'imp-quota-window-change',
        (ev) => {
          const nextWin = normalizeWindowId((ev as CustomEvent<QuotaWindowChangeDetail>).detail.window);
          pfConsume(withStoreQuery('/api/quota/summary', { window: nextWin }, pfStoreId()));
          feed.window.value = nextWin;
          if (view.dataset['detailOpen'] === 'true' && activeBucketKey) {
            const so = isSharedSlotKey(activeBucketKey);
            pfConsumeBucket(activeBucketKey, nextWin, so);
            void feed.ensureBucketHistory?.(activeBucketKey, nextWin, so);
          }
        },
        { signal: ctx.signal },
      );
      let stopPfSync: (() => void) | null = null;
      if (pf && httpSource) {
        const doc = root.ownerDocument;
        const pfAllowed = (): boolean =>
          !ctx.signal.aborted && !isViewHidden() && !feed.offline.peek() && !opts?.isAuthRequired?.()
          && !isSyncAuthRequired(pfSync?.peek()) && !doc.hidden && doc.visibilityState !== 'hidden';
        const pfResolve = (t: EventTarget | null) => resolveModelsPrefetchTarget(t, view, {
          window: feed.window.peek(),
          activeBucketKey,
          detailOpen: view.dataset['detailOpen'] === 'true',
          isSharedSlotKey,
          storeId: pfStoreId(),
        });
        const pfArm = (target: EventTarget | null, source: PrefetchIntentSource, src?: 'pointer' | 'focus'): void => {
          const t = pfAllowed() ? pfResolve(target) : null;
          if (!t) { if (src) pfCancelSrc(src); return; }
          if (src) {
            const prev = pfBySrc.get(src);
            if (prev && prev !== t.url) pfCancelSrc(src);
            else if (prev === t.url && pfOwned.has(t.url)) return;
          } else {
            pfPromoted = t.url;
          }
          const ok = pf.intent(t.url, async (pCtx) => {
            try {
              if (!pfAllowed()) return;
              if (t.kind === 'bucket' && t.bucketKey) {
                await httpSource.ensureBucketHistory(t.bucketKey, t.window, Boolean(t.slotsOnly), {
                  signal: pCtx.signal, request: pCtx.fetch, onPromote: () => pfConsume(t.url),
                });
              } else {
                let handledDirect = false;
                if (isModelsDirectStoreCandidate() && opts?.client) {
                  const ds = await import('./quota_direct_store.js');
                  const dsCfg = await ds.resolveModelsDirectStore(opts.client, pCtx.signal);
                  if (dsCfg) {
                    handledDirect = true;
                    try {
                      await ds.getModelsViaDirectStore(opts.client, dsCfg, t.url, pCtx.signal);
                    } catch (err) {
                      const st = isRecord(err) && typeof err['status'] === 'number' ? err['status'] : 0;
                      if (st === 401 && !ctx.signal.aborted) httpSource.handleAuthRequired();
                    }
                  }
                }
                if (!handledDirect) {
                  const res = await pCtx.fetch(t.url, { cache: 'no-cache', headers: { accept: 'application/json' } });
                  if (res.status === 401 && !ctx.signal.aborted) httpSource.handleAuthRequired();
                }
              }
            } finally {
              pfOwned.delete(t.url);
              if (pfPromoted === t.url) pfPromoted = '';
            }
          }, { source, domain: 'quota' });
          if (ok) { pfOwned.add(t.url); if (src) pfBySrc.set(src, t.url); }
          else if (!src && pfPromoted === t.url) pfPromoted = '';
        };
        const pfLeave = (ev: Event, src: 'pointer' | 'focus'): void => {
          const cur = pfResolve(ev.target);
          if (!cur) return;
          const rel = (ev as { readonly relatedTarget?: EventTarget | null }).relatedTarget ?? null;
          if (pfResolve(rel)?.url !== cur.url) pfCancelSrc(src);
        };
        const lo = { passive: true, signal: ctx.signal };
        view.addEventListener('pointerover', (ev) => { if ((ev as Partial<PointerEvent>).pointerType !== 'touch') pfArm(ev.target, 'hover', 'pointer'); }, lo);
        view.addEventListener('pointerout', (ev) => pfLeave(ev, 'pointer'), lo);
        view.addEventListener('pointerleave', () => pfCancelSrc('pointer'), lo);
        view.addEventListener('pointerdown', (ev) => {
          const btn = (ev as Partial<PointerEvent>).button;
          if (btn === undefined || btn === 0) pfArm(ev.target, 'pointerdown');
        }, lo);
        view.addEventListener('focusin', (ev) => pfArm(ev.target, 'keyboard', 'focus'), lo);
        view.addEventListener('focusout', (ev) => pfLeave(ev, 'focus'), lo);
        doc.addEventListener?.('visibilitychange', () => { if (doc.hidden || doc.visibilityState === 'hidden') pfCancel(); }, { signal: ctx.signal });
        if (pfSync) {
          let lastSid = pfStoreId(), lastAuth = isSyncAuthRequired(pfSync.peek());
          stopPfSync = effect(() => {
            const s = pfSync.value, auth = isSyncAuthRequired(s), sid = pfStoreId();
            untrack(() => {
              if (auth !== lastAuth || sid !== lastSid || isModelsSyncOffline(s)) pfCancel();
              if (!pfShared) {
                if (sid !== lastSid) pf.setScope(pfScopeOf());
                if (auth !== lastAuth) pf.setAuthState(auth ? 'expired' : 'authenticated');
              }
              lastSid = sid; lastAuth = auth;
            });
          });
        }
      }
      view.addEventListener(
        'imp-quota-navigate',
        (ev) => applyNavigationToState(ctx.state, (ev as CustomEvent<QuotaNavigateDetail>).detail, opts?.onNavigate),
        { signal: ctx.signal },
      );
      view.addEventListener(
        'imp-model-set-default',
        (ev) => {
          if (taint.isReadOnly()) return;
          const d = (ev as CustomEvent<ModelSetDefaultDetail>).detail;
          runDefaultModelChangeSafely(d.modelId, d.previousModelId, env);
        },
        { signal: ctx.signal },
      );

      ctx.signal.addEventListener(
        'abort',
        () => {
          stopSync();
          stopPfSync?.();
          pfCancel();
          if (!pfShared) pf?.dispose();
          unsubParams();
          view.drawerElement?.close();
          root.replaceChildren();
        },
        { once: true },
      );
    },
  });

  registry.register(MODELS_QUOTA_DETAIL_MANIFEST, {
    ...regShared,
    slot: 'main',
    order: 21,
    factory: mountModelsQuotaDetail,
  });
}

/** Standalone controller backed by an injected `QuotaTransport` (for isolated embedding and unit tests). */
export function createModelsQuotaController(opts: ModelsQuotaControllerOptions): ModelsQuotaController {
  const now = opts.now ?? Date.now;
  const winSig = signal<QuotaWindowId>(normalizeWindowId(opts.initialWindow));
  const snapSig = signal<QuotaSnapshot>(evaluateQuotaRisk({}, { nowMs: now(), window: winSig.value }));
  const loadingSig = signal<boolean>(true);
  const refreshingSig = signal<boolean>(false);
  const errorSig = signal<string>('');
  const lifeAc = new AbortController();
  let loadSeq = 0;
  let loadAc: AbortController | null = null;
  let prev: QuotaHysteresisMap = snapSig.value.hysteresis;

  const navigate = (detail: QuotaNavigateDetail): void => {
    opts.onNavigate?.(detail);
  };

  const reload = async (nextWin?: QuotaWindowId): Promise<QuotaSnapshot> => {
    if (lifeAc.signal.aborted) return snapSig.value;
    const win = nextWin !== undefined ? normalizeWindowId(nextWin) : winSig.value;
    winSig.value = win;
    const seq = ++loadSeq;
    loadAc?.abort();
    const ac = new AbortController();
    loadAc = ac;
    const onAbort = (): void => ac.abort();
    lifeAc.signal.addEventListener('abort', onAbort, { once: true });
    try {
      const data = await opts.transport.load(win, ac.signal);
      if (seq !== loadSeq || lifeAc.signal.aborted) return snapSig.value;
      const snap = evaluateQuotaRisk(data, { nowMs: now(), window: win, previous: prev });
      prev = snap.hysteresis;
      snapSig.value = snap;
      errorSig.value = '';
      loadingSig.value = false;
      return snap;
    } catch (err) {
      if (!ac.signal.aborted && seq === loadSeq && !lifeAc.signal.aborted) {
        errorSig.value = errMsgOf(err);
        loadingSig.value = false;
      }
      return snapSig.value;
    } finally {
      lifeAc.signal.removeEventListener('abort', onAbort);
    }
  };

  const refresh = async (): Promise<QuotaSnapshot> => {
    if (refreshingSig.value || lifeAc.signal.aborted) return snapSig.value;
    refreshingSig.value = true;
    try {
      await opts.transport.refresh(lifeAc.signal);
      const snap = await reload();
      if (opts.notify && !lifeAc.signal.aborted) {
        toast({ message: 'Quota refreshed', tone: 'neutral', duration: 2200 });
      }
      return snap;
    } catch (err) {
      if (!lifeAc.signal.aborted) {
        const msg = errMsgOf(err);
        errorSig.value = msg;
        if (opts.notify !== false) toast({ message: msg, tone: 'danger', duration: 4000 });
      }
      return snapSig.value;
    } finally {
      if (!lifeAc.signal.aborted) refreshingSig.value = false;
    }
  };

  const triggerSetDefault = (id: string, prev?: string | null, fromUndo = false): void => {
    void setDefaultModel(id, prev, fromUndo).catch((err: unknown) => {
      if (lifeAc.signal.aborted) return;
      const msg = errMsgOf(err);
      errorSig.value = msg;
      if (opts.notify !== false) toast({ message: msg, tone: 'danger', duration: 4000 });
    });
  };

  const setDefaultModel = async (
    modelId: string,
    previousModelId: string | null = snapSig.value.defaultModel,
    fromUndo = false,
  ): Promise<void> => {
    const id = modelId.trim();
    if (!id || lifeAc.signal.aborted) return;
    if (opts.onSetDefaultModel) {
      await opts.onSetDefaultModel(id, previousModelId);
    } else if (opts.transport.setDefaultModel) {
      await opts.transport.setDefaultModel(id, lifeAc.signal);
    } else {
      return;
    }
    if (lifeAc.signal.aborted) return;
    await reload();
    if (opts.notify !== false && !fromUndo) {
      toast({
        message: `Default model set to ${id}`,
        tone: 'ok',
        duration: 5000,
        ...(previousModelId && previousModelId !== id
          ? {
              undo: () => {
                triggerSetDefault(previousModelId, id, true);
              },
            }
          : {}),
      });
    }
  };

  if (opts.pollIntervalMs && opts.pollIntervalMs > 0) {
    const timer = setInterval(() => {
      if (!lifeAc.signal.aborted) void reload();
    }, opts.pollIntervalMs);
    lifeAc.signal.addEventListener('abort', () => clearInterval(timer), { once: true });
  }

  const omniboxProvider = createModelsOmniboxProvider(() => snapSig.value, {
    onSelectModel: (id) => {
      triggerSetDefault(id);
    },
    onOpenQuota: (scope, focus) => {
      navigate(
        buildQuotaNavDetail({
          ...(scope ? { scope } : {}),
          ...(focus ? { focus } : {}),
        }),
      );
    },
    onRefresh: () => {
      void refresh();
    },
  });

  const bindPill = (pill: ImpModelsQuotaPill, signal: AbortSignal): void => {
    const stop = effect(() => {
      pill.snapshot = snapSig.value;
      pill.refreshing = refreshingSig.value;
    });
    signal.addEventListener('abort', stop, { once: true });
    pill.addEventListener('imp-quota-refresh', () => void refresh(), { signal });
    pill.addEventListener(
      'imp-quota-navigate',
      (ev) => navigate((ev as CustomEvent<QuotaNavigateDetail>).detail),
      { signal },
    );
  };

  const bindView = (view: ImpModelsQuotaView, signal: AbortSignal): void => {
    const stop = effect(() => {
      const snap = snapSig.value;
      const isLoading = loadingSig.value;
      view.refreshing = refreshingSig.value;
      view.error = errorSig.value;
      view.window = winSig.value;
      if (isLoading) {
        view.loading = true;
        view.snapshot = snap;
      } else {
        view.snapshot = snap;
        view.loading = false;
      }
    });
    signal.addEventListener('abort', stop, { once: true });
    view.addEventListener('imp-quota-refresh', () => void refresh(), { signal });
    view.addEventListener(
      'imp-quota-window-change',
      (ev) => void reload((ev as CustomEvent<QuotaWindowChangeDetail>).detail.window),
      { signal },
    );
    view.addEventListener(
      'imp-quota-navigate',
      (ev) => navigate((ev as CustomEvent<QuotaNavigateDetail>).detail),
      { signal },
    );
    view.addEventListener(
      'imp-model-set-default',
      (ev) => {
        const d = (ev as CustomEvent<ModelSetDefaultDetail>).detail;
        triggerSetDefault(d.modelId, d.previousModelId);
      },
      { signal },
    );
  };

  return {
    snapshot: snapSig,
    loading: loadingSig,
    refreshing: refreshingSig,
    error: errorSig,
    window: winSig,
    omniboxProvider,
    reload,
    refresh,
    setDefaultModel: (id, prevId) => setDefaultModel(id, prevId),
    navigate,
    bindPill,
    bindView,
    dispose(): void {
      loadAc?.abort();
      lifeAc.abort();
    },
  };
}
