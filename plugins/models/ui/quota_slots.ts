// Capability-driven shared-slot & guardrail hydration, 5-metric multi-window evaluation, policy bounds,
// enforcement status, source-health classification, and recent transition projection (100% OSS-pure).

import { MISSING_VALUE, formatNumber, formatPercent, formatSI } from '@imp/core/format';
import {
  DEFAULT_QUOTA_STALE_AFTER_MS,
  USAGE_5M_DANGER_PCT,
  USAGE_5M_WARN_PCT,
  WINDOW_5M_MS,
  WINDOW_5M_SKEW_MS,
  type ProjectedBucket,
  type QuotaGuardrail,
  type QuotaMetric5m,
  type QuotaSourceLink,
  type QuotaTone,
  type QuotaWindowId,
  type SlotWindowKey,
  boolOf,
  cleanNonNegCount,
  cleanPercent,
  cleanUnitFraction,
  finiteNum,
  formatShortDuration,
  isRecord,
  nonNegNum,
  parseJsonRecord,
  posTimestamp,
  round2,
  sanitizeSourceLinks,
  strOf,
} from './quota_schema';

export type SlotMetricKey = 'qps' | 'input_tps' | 'uncached_input_tps' | 'output_tps' | 'total_tps';
export type GuardrailEnforcement = 'ok' | 'warn' | 'throttled' | 'blocked';
export type GuardrailSourceStatus = 'available' | 'partial' | 'unavailable' | 'error';

export const SLOT_METRIC_KEYS: readonly SlotMetricKey[] = Object.freeze([
  'qps',
  'input_tps',
  'uncached_input_tps',
  'output_tps',
  'total_tps',
]);

export interface SlotMetricMeta {
  readonly key: SlotMetricKey;
  readonly label: string;
  readonly shortLabel: string;
  readonly unit: 'req/s' | 'tok/s';
  readonly countUnit: 'req' | 'tok';
}

export const SLOT_METRIC_META: Readonly<Record<SlotMetricKey, SlotMetricMeta>> = Object.freeze({
  qps: Object.freeze({ key: 'qps', label: 'QPS', shortLabel: 'QPS', unit: 'req/s', countUnit: 'req' }),
  input_tps: Object.freeze({ key: 'input_tps', label: 'Input tok/s', shortLabel: 'Input', unit: 'tok/s', countUnit: 'tok' }),
  uncached_input_tps: Object.freeze({
    key: 'uncached_input_tps',
    label: 'Uncached input tok/s',
    shortLabel: 'Uncached',
    unit: 'tok/s',
    countUnit: 'tok',
  }),
  output_tps: Object.freeze({ key: 'output_tps', label: 'Output tok/s', shortLabel: 'Output', unit: 'tok/s', countUnit: 'tok' }),
  total_tps: Object.freeze({ key: 'total_tps', label: 'Total tok/s', shortLabel: 'Total', unit: 'tok/s', countUnit: 'tok' }),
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
}

export interface SlotTelemetryLabels {
  readonly computeKpiTitle?: string;
  readonly genParityKpiTitle?: string;
  readonly genParityPrimary?: string;
  readonly genParitySecondary?: string;
}

export interface SlotTelemetryDetail {
  readonly slotId: string;
  readonly label: string | null;
  readonly tier: string | null;
  readonly endpoint: string | null;
  readonly endpointDisplay: string | null;
  readonly backingRecipe: string | null;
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
  readonly windowsRich: Readonly<Partial<Record<SlotWindowKey, SlotWindowRich>>>;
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
    return {
      windowSeconds: 300,
      minEndpointQps: null,
      overloadErrorRateThreshold: null,
      requireEndpointOverload: true,
      minUserRequestsInWindow: null,
      clampHours: null,
      defaultShareFraction: fallbackShare,
      perMetric: {
        qps: { minFloor: 0, shareFraction: fallbackShare },
        input_tps: { minFloor: 0, shareFraction: fallbackShare },
        uncached_input_tps: { minFloor: 0, shareFraction: fallbackShare },
        output_tps: { minFloor: 0, shareFraction: fallbackShare },
        total_tps: { minFloor: 0, shareFraction: fallbackShare },
      },
    };
  }
  const winSec = cleanNonNegCount(pick(raw, 'windowSeconds', 'window_seconds')) ?? 300;
  const qpsFloor = nonNegNum(pick(raw, 'maxQps', 'max_qps'));
  const qpsShare = cleanShare(pick(raw, 'maxQpsShare', 'max_qps_share')) ?? fallbackShare;
  const inFloor = nonNegNum(pick(raw, 'maxInputTps', 'max_input_tps'));
  const inShare = cleanShare(pick(raw, 'maxInputTpsShare', 'max_input_tps_share')) ?? fallbackShare;
  const uncFloor = nonNegNum(pick(raw, 'maxUncachedInputTps', 'max_uncached_input_tps')) ?? inFloor;
  const uncShare = cleanShare(pick(raw, 'maxUncachedInputTpsShare', 'max_uncached_input_tps_share')) ?? inShare;
  const outFloor = nonNegNum(pick(raw, 'maxOutputTps', 'max_output_tps'));
  const outShare = cleanShare(pick(raw, 'maxOutputTpsShare', 'max_output_tps_share')) ?? fallbackShare;
  const totFloorRaw = nonNegNum(pick(raw, 'maxTotalTps', 'max_total_tps'));
  const totFloor = totFloorRaw ?? (inFloor !== null && outFloor !== null ? inFloor + outFloor : null);
  const totShare =
    cleanShare(pick(raw, 'maxTotalTpsShare', 'max_total_tps_share')) ??
    (inShare !== null && outShare !== null && Math.abs(inShare - outShare) < 1e-6 ? inShare : null);
  const perMetric: Partial<Record<SlotMetricKey, MetricBoundRule>> = {};
  if (qpsShare !== null) perMetric.qps = { minFloor: qpsFloor ?? 0, shareFraction: qpsShare };
  if (inShare !== null) perMetric.input_tps = { minFloor: inFloor ?? 0, shareFraction: inShare };
  if (uncShare !== null) perMetric.uncached_input_tps = { minFloor: uncFloor ?? 0, shareFraction: uncShare };
  if (outShare !== null) perMetric.output_tps = { minFloor: outFloor ?? 0, shareFraction: outShare };
  if (totShare !== null) perMetric.total_tps = { minFloor: totFloor ?? 0, shareFraction: totShare };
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
  const bucketCount = cleanNonNegCount(pick(raw, 'bucketCount', 'bucket_count')) ?? 0;
  return {
    bucketCount,
    overloadedBuckets: cleanNonNegCount(pick(raw, 'overloadedBuckets', 'overloaded_buckets')) ?? 0,
    triggeredBuckets: cleanNonNegCount(pick(raw, 'triggeredBuckets', 'triggered_buckets')) ?? 0,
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
  const windowCount = cleanNonNegCount(pick(raw, 'windowCount', 'window_count')) ?? 0;
  if (windowCount <= 0) return null;
  const perMetric: Partial<Record<SlotMetricKey, GuardrailFreqDim>> = {};
  for (const key of SLOT_METRIC_KEYS) {
    const d = raw[key];
    if (!isRecord(d)) continue;
    perMetric[key] = {
      aboveFloorWindows: cleanNonNegCount(pick(d, 'aboveFloorWindows', 'above_floor_windows')) ?? 0,
      aboveShareWindows: cleanNonNegCount(pick(d, 'aboveShareWindows', 'above_share_windows')) ?? 0,
      aboveBothWindows: cleanNonNegCount(pick(d, 'aboveBothWindows', 'above_both_windows')) ?? 0,
      trippedWindows: cleanNonNegCount(pick(d, 'trippedWindows', 'tripped_windows')) ?? 0,
      closestProximity: nonNegNum(pick(d, 'closestProximity', 'closest_proximity')),
      closestTsMs: posTimestamp(pick(d, 'closestTsMs', 'closest_ts_ms')),
    };
  }
  return {
    windowCount,
    overloadedWindows: cleanNonNegCount(pick(raw, 'overloadedWindows', 'overloaded_windows')) ?? 0,
    volumeFloorWindows: cleanNonNegCount(pick(raw, 'volumeFloorWindows', 'volume_floor_windows')) ?? 0,
    aboveFloorWindows: cleanNonNegCount(pick(raw, 'aboveFloorWindows', 'above_floor_windows')) ?? 0,
    aboveShareWindows: cleanNonNegCount(pick(raw, 'aboveShareWindows', 'above_share_windows')) ?? 0,
    aboveBothWindows: cleanNonNegCount(pick(raw, 'aboveBothWindows', 'above_both_windows')) ?? 0,
    trippedWindows: cleanNonNegCount(pick(raw, 'trippedWindows', 'tripped_windows')) ?? 0,
    perMetric,
  };
}

function parseSeries5m(raw: unknown, userOk: boolean, poolOk: boolean): readonly SlotSeries5mPoint[] {
  if (!Array.isArray(raw)) return [];
  const out: SlotSeries5mPoint[] = [];
  for (const entry of raw) {
    if (!isRecord(entry)) continue;
    const tsMs = posTimestamp(pick(entry, 'tsMs', 'ts_ms'));
    if (tsMs === null) continue;
    out.push({
      tsMs,
      mineQps: userOk ? nonNegNum(pick(entry, 'mineQps', 'mine_qps')) : null,
      poolQps: poolOk ? nonNegNum(entry['poolQps'] ?? entry['endpoint_qps'] ?? entry['pool_qps']) : null,
      mineInTps: userOk ? nonNegNum(entry['mineInTps'] ?? entry['mine_input_tps'] ?? entry['mine_in_tps']) : null,
      poolInTps: poolOk ? nonNegNum(entry['poolInTps'] ?? entry['endpoint_input_tps'] ?? entry['pool_in_tps']) : null,
      mineUncachedInTps: userOk
        ? nonNegNum(entry['mineUncachedInTps'] ?? entry['mine_uncached_input_tps'])
        : null,
      poolUncachedInTps: poolOk
        ? nonNegNum(entry['poolUncachedInTps'] ?? entry['endpoint_uncached_input_tps'])
        : null,
      mineOutTps: userOk ? nonNegNum(entry['mineOutTps'] ?? entry['mine_output_tps'] ?? entry['mine_out_tps']) : null,
      poolOutTps: poolOk ? nonNegNum(entry['poolOutTps'] ?? entry['endpoint_output_tps'] ?? entry['pool_out_tps']) : null,
      overloadErrorRate: cleanUnitFraction(pick(entry, 'overloadErrorRate', 'overload_error_rate')),
      endpointOverloaded: boolOf(pick(entry, 'endpointOverloaded', 'endpoint_overloaded')) === true,
      mineRequests: userOk ? cleanNonNegCount(pick(entry, 'mineRequests', 'mine_requests')) : null,
      volumeFloorMet: boolOf(pick(entry, 'volumeFloorMet', 'volume_floor_met')) === true,
      wouldTrigger: boolOf(pick(entry, 'wouldTrigger', 'would_trigger')) === true,
    });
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
    const uCached = uNum(entry['mineTokensCached'] ?? entry['user_tokens_cached']);
    const pIn = pNum(entry['poolTokensIn'] ?? entry['pool_tokens_in']);
    const pOrig = pNum(entry['poolOrigPrefillTokens'] ?? entry['pool_orig_prefill_tokens']);
    const pHit = pNum(entry['poolCacheHitTokens'] ?? entry['pool_cache_hit_tokens']);
    const pHitPct = poolOk ? cleanPercent(entry['poolCacheHitPct'] ?? entry['pool_cache_hit_pct']) : null;
    const pUncached =
      pNum(entry['poolUncachedIn'] ?? entry['pool_uncached_in']) ??
      (pOrig !== null && pHit !== null
        ? Math.max(0, pOrig - pHit)
        : pHitPct !== null && pIn !== null && pIn > 0
          ? Math.max(0, pIn * (1 - pHitPct / 100))
          : null);
    out.push({
      tsMs,
      mineRequests: uNum(entry['mineRequests'] ?? entry['user_requests']),
      poolRequests: pNum(entry['poolRequests'] ?? entry['pool_requests']),
      mineErrors429: uNum(entry['mineErrors429'] ?? entry['user_errors_429']),
      poolErrors429: pNum(entry['poolErrors429'] ?? entry['pool_denied_429']),
      mineTokensIn: uIn,
      mineUncachedIn:
        uNum(entry['mineUncachedIn'] ?? entry['user_uncached_in']) ??
        (uIn !== null && uCached !== null ? Math.max(0, uIn - uCached) : null),
      poolTokensIn: pIn,
      poolUncachedIn: pUncached,
      mineTokensOut: uNum(entry['mineTokensOut'] ?? entry['user_tokens_out']),
      poolTokensOut: pNum(entry['poolTokensOut'] ?? entry['pool_tokens_out']),
      mineTokensThought: uNum(entry['mineTokensThought'] ?? entry['user_tokens_thought']),
      poolTokensThought: pNum(entry['poolTokensThought'] ?? entry['pool_tokens_thought']),
      poolCacheHitPct: pHitPct,
      ttftP50Ms: pNum(entry['ttftP50Ms'] ?? entry['pool_ttft_p50_ms']),
      decodeUtilPct: poolOk ? cleanPercent(entry['decodeUtilPct'] ?? entry['pool_decode_slot_util_pct']) : null,
    });
  }
  out.sort((a, b) => a.tsMs - b.tsMs);
  return out;
}

const TEL_WIN_SPECS: ReadonlyArray<{ readonly key: SlotWindowKey; readonly alt: string; readonly defaultHours: number }> = [
  { key: 'w1h', alt: 'w1h', defaultHours: 1 },
  { key: 'w6h', alt: 'w6h', defaultHours: 6 },
  { key: 'w24h', alt: 'w24h', defaultHours: 24 },
  { key: 'w7d', alt: 'w7d', defaultHours: 168 },
  { key: 'peak_hour', alt: 'peakHour', defaultHours: 1 },
];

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
    const mIn = userKnown ? nonNegNum(user['tokens_in'] ?? user['tokensIn']) : null;
    const mCached = userKnown ? nonNegNum(user['tokens_cached'] ?? user['tokensCached']) : null;
    const pIn = poolKnown ? nonNegNum(pool['tokens_in'] ?? pool['tokensIn']) : null;
    const pCachePct = poolKnown ? cleanPercent(pool['cache_hit_pct'] ?? pool['cacheHitPct']) : null;
    const pUncached =
      poolKnown
        ? nonNegNum(pool['tokens_uncached_in'] ?? pool['tokensUncachedIn']) ??
          (pIn !== null && pCachePct !== null ? Math.max(0, pIn * (1 - pCachePct / 100)) : null)
        : null;
    return {
      durationSeconds: effHours * 3600,
      tsMs: posTimestamp(pick(raw, 'tsMs', 'ts_ms')),
      observedHours: obs,
      totalHours,
      mineRequests: userKnown ? nonNegNum(user['requests']) : null,
      poolRequests: poolKnown ? nonNegNum(pool['requests']) : null,
      mineErrors429: userKnown ? nonNegNum(user['errors_429'] ?? user['errors429']) : null,
      poolErrors429: poolKnown ? nonNegNum(pool['denied_429'] ?? pool['errors429']) : null,
      mineTokensIn: mIn,
      poolTokensIn: pIn,
      mineUncachedIn: userKnown
        ? nonNegNum(user['tokens_uncached_in'] ?? user['tokensUncachedIn']) ??
          (mIn !== null && mCached !== null ? Math.max(0, mIn - mCached) : null)
        : null,
      poolUncachedIn: pUncached,
      mineTokensOut: userKnown ? nonNegNum(user['tokens_out'] ?? user['tokensOut']) : null,
      poolTokensOut: poolKnown ? nonNegNum(pool['tokens_out'] ?? pool['tokensOut']) : null,
      mineTokensThought: userKnown ? nonNegNum(user['tokens_thought'] ?? user['tokensThought']) : null,
      poolTokensThought: poolKnown ? nonNegNum(pool['tokens_thought'] ?? pool['tokensThought']) : null,
      userCacheHitPct: userKnown ? cleanPercent(user['cache_hit_pct'] ?? user['cacheHitPct']) : null,
      poolCacheHitPct: pCachePct,
      poolDeniedPct: poolKnown ? cleanPercent(pool['denied_pct'] ?? pool['deniedPct']) : null,
      ttftP50Ms: poolKnown ? nonNegNum(pool['ttft_p50_ms'] ?? pool['ttftP50Ms']) : null,
      ttftMeanMs: poolKnown ? nonNegNum(pool['ttft_mean_ms'] ?? pool['ttftMeanMs']) : null,
      decodeUtilPct: poolKnown ? cleanPercent(pool['decode_slot_util_pct'] ?? pool['decodeUtilPct']) : null,
      smearedCompute: poolKnown ? nonNegNum(pool['smeared_compute_units'] ?? pool['smearedCompute']) : null,
      admittedCompute: poolKnown ? nonNegNum(pool['admitted_compute_units'] ?? pool['admittedCompute']) : null,
      backendGenTokens: poolKnown ? nonNegNum(pool['backend_generated_tokens'] ?? pool['backendGenTokens']) : null,
      gatewayGenTokens: poolKnown ? nonNegNum(pool['gateway_generated_tokens'] ?? pool['gatewayGenTokens']) : null,
    };
  }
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
    mineTokensIn: nonNegNum(raw['mineTokensIn']),
    poolTokensIn: pIn,
    mineUncachedIn: nonNegNum(raw['mineUncachedIn']),
    poolUncachedIn:
      nonNegNum(raw['poolUncachedIn']) ??
      (pIn !== null && pCachePct !== null ? Math.max(0, pIn * (1 - pCachePct / 100)) : null),
    mineTokensOut: nonNegNum(raw['mineTokensOut']),
    poolTokensOut: nonNegNum(raw['poolTokensOut']),
    mineTokensThought: nonNegNum(raw['mineTokensThought']),
    poolTokensThought: nonNegNum(raw['poolTokensThought']),
    userCacheHitPct: cleanPercent(raw['userCacheHitPct']),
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
export function parseSlotTelemetryDetail(opts: {
  readonly slotId: string;
  readonly slotLabel?: string | null;
  readonly slotTier?: string | null;
  readonly guardrailBounds?: unknown;
  readonly slotTelemetry?: unknown;
  readonly slotDetail?: unknown;
  readonly guardrail?: QuotaGuardrail | null;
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
    (gr ? cleanShare(gr.dims.input_tps.shareFraction) : null);

  const boundsRaw =
    (gb ? gb['bounds'] : undefined) ??
    (sd ? sd['bounds'] : undefined) ??
    (gr
      ? {
          windowSeconds: 300,
          requireEndpointOverload: gr.requireOverload,
          clampHours: gr.clampHours,
          maxQps: gr.dims.qps.minFloor,
          maxQpsShare: gr.dims.qps.shareFraction,
          maxInputTps: gr.dims.input_tps.minFloor,
          maxInputTpsShare: gr.dims.input_tps.shareFraction,
          maxOutputTps: gr.dims.output_tps.minFloor,
          maxOutputTpsShare: gr.dims.output_tps.shareFraction,
        }
      : undefined);
  const bounds = parsePolicyBounds(boundsRaw, fairShare);

  const latest = gb && isRecord(gb['latest']) ? gb['latest'] : sd && isRecord(sd['latest']) ? sd['latest'] : null;
  const winSec = bounds?.windowSeconds ?? 300;
  const windowsRich: Partial<Record<SlotWindowKey, SlotWindowRich>> = {};

  if (latest) {
    const mIn = userOk ? nonNegNum(latest['mine_input_tps'] ?? latest['mineInTps']) : null;
    const pIn = poolOk ? nonNegNum(latest['endpoint_input_tps'] ?? latest['poolInTps']) : null;
    const mUnc = userOk ? nonNegNum(latest['mine_uncached_input_tps'] ?? latest['mineUncachedInTps']) : null;
    const pUnc = poolOk ? nonNegNum(latest['endpoint_uncached_input_tps'] ?? latest['poolUncachedInTps']) : null;
    const mOut = userOk ? nonNegNum(latest['mine_output_tps'] ?? latest['mineOutTps']) : null;
    const pOut = poolOk ? nonNegNum(latest['endpoint_output_tps'] ?? latest['poolOutTps']) : null;
    const mQps = userOk ? nonNegNum(latest['mine_qps'] ?? latest['mineQps']) : null;
    const pQps = poolOk ? nonNegNum(latest['endpoint_qps'] ?? latest['poolQps']) : null;
    const mReq = userOk
      ? cleanNonNegCount(latest['mine_requests'] ?? latest['mineRequests']) ?? (mQps !== null ? mQps * winSec : null)
      : null;
    windowsRich.w5m = {
      durationSeconds: winSec,
      tsMs: posTimestamp(latest['ts_ms'] ?? latest['tsMs']),
      observedHours: null,
      totalHours: null,
      mineRequests: mReq,
      poolRequests: pQps !== null ? pQps * winSec : null,
      mineErrors429: null,
      poolErrors429: null,
      mineTokensIn: mIn !== null ? mIn * winSec : null,
      poolTokensIn: pIn !== null ? pIn * winSec : null,
      mineUncachedIn: mUnc !== null ? mUnc * winSec : null,
      poolUncachedIn: pUnc !== null ? pUnc * winSec : null,
      mineTokensOut: mOut !== null ? mOut * winSec : null,
      poolTokensOut: pOut !== null ? pOut * winSec : null,
      mineTokensThought: null,
      poolTokensThought: null,
      userCacheHitPct:
        mIn !== null && mIn > 0 && mUnc !== null ? round2(Math.max(0, Math.min(100, (1 - mUnc / mIn) * 100))) : null,
      poolCacheHitPct:
        pIn !== null && pIn > 0 && pUnc !== null ? round2(Math.max(0, Math.min(100, (1 - pUnc / pIn) * 100))) : null,
      poolDeniedPct: null,
      ttftP50Ms: null,
      ttftMeanMs: null,
      decodeUtilPct: null,
      smearedCompute: null,
      admittedCompute: null,
      backendGenTokens: null,
      gatewayGenTokens: null,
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

  const series5m = parseSeries5m(
    (gb ? pick(gb, 'series24h', 'series_24h') : undefined) ??
      (sd ? sd['series5m'] ?? pick(sd, 'series24h', 'series_24h') : undefined) ??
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
  const label = firstStr(opts.slotLabel, st?.['label'], sd?.['label']);
  const tier = firstStr(opts.slotTier, sd?.['tier']);
  const endpoint = firstStr(gb?.['endpoint'], st ? pick(st, 'servingPath', 'serving_path') : null, sd?.['endpoint']);
  const endpointDisplay = firstStr(
    gb ? pick(gb, 'endpointDisplay', 'endpoint_display') : null,
    sd ? pick(sd, 'endpointDisplay', 'endpoint_display') : null,
  );

  return {
    slotId: opts.slotId,
    label,
    tier,
    endpoint,
    endpointDisplay,
    backingRecipe: firstStr(
      st ? pick(st, 'backingRecipe', 'backing_recipe') : null,
      sd ? pick(sd, 'backingRecipe', 'backing_recipe') : null,
    ),
    quotaPolicy: firstStr(
      st ? pick(st, 'quotaPolicy', 'quota_policy') : null,
      sd ? pick(sd, 'quotaPolicy', 'quota_policy') : null,
    ),
    fairShareFraction: fairShare ?? bounds?.defaultShareFraction ?? null,
    denyReasons,
    sourceStatus,
    telemetryStatus,
    statusDetail: firstStr(
      gb ? pick(gb, 'statusDetail', 'status_detail') : null,
      sd ? pick(sd, 'statusDetail', 'status_detail') : null,
    ),
    fallbackReason: firstStr(
      gb ? pick(gb, 'fallbackReason', 'fallback_reason') : null,
      sd ? pick(sd, 'fallbackReason', 'fallback_reason') : null,
    ),
    userSource,
    userSourceLabel: firstStr(
      gb ? pick(gb, 'userSourceLabel', 'user_source_label') : null,
      sd ? pick(sd, 'userSourceLabel', 'user_source_label') : null,
      userSource,
    ),
    userSourceAvailable: userOk,
    endpointSource,
    endpointSourceLabel: firstStr(
      gb ? pick(gb, 'endpointSourceLabel', 'endpoint_source_label') : null,
      sd ? pick(sd, 'endpointSourceLabel', 'endpoint_source_label') : null,
      endpointSource,
    ),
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
    latestUncachedMineTps:
      (latest && userOk ? nonNegNum(latest['mine_uncached_input_tps'] ?? latest['mineUncachedInTps']) : null) ??
      (sd && userOk ? nonNegNum(sd['latestUncachedMineTps']) : null),
    latestUncachedPoolTps:
      (latest && poolOk ? nonNegNum(latest['endpoint_uncached_input_tps'] ?? latest['poolUncachedInTps']) : null) ??
      (sd && poolOk ? nonNegNum(sd['latestUncachedPoolTps']) : null),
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
export function isSlotUserTelemetryKnown(detail: SlotTelemetryDetail | null | undefined): boolean {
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
export function computeEffectiveCeiling(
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
export function pointMaxRatio(pt: SlotSeries5mPoint, bounds: GuardrailPolicyBounds | null): number {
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

/** Collects per-slot metadata from `models` rows and synthesizes canonical `slot:<id>` buckets when absent from `quota_buckets`. */
export function collectModelSlotsAndSynthesizeBuckets(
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
    const r = unwrap(raw);
    const key = strOf(r['bucket_key']);
    if (!key) continue;
    existingKeys.add(key);
    if (key.startsWith('slot:')) existingSlotIds.add(key.slice(5));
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
          tsMs: posTimestamp(pick(latestRec, 'tsMs', 'ts_ms')) ?? agg.updatedMs,
          mineQps: userOk ? nonNegNum(pick(latestRec, 'mineQps', 'mine_qps')) : null,
          poolQps: poolOk ? nonNegNum(latestRec['endpoint_qps'] ?? latestRec['poolQps']) : null,
          mineInTps: userOk ? nonNegNum(latestRec['mine_input_tps'] ?? latestRec['mineInTps']) : null,
          poolInTps: poolOk ? nonNegNum(latestRec['endpoint_input_tps'] ?? latestRec['poolInTps']) : null,
          mineUncachedInTps: detail.latestUncachedMineTps,
          poolUncachedInTps: detail.latestUncachedPoolTps,
          mineOutTps: userOk ? nonNegNum(latestRec['mine_output_tps'] ?? latestRec['mineOutTps']) : null,
          poolOutTps: poolOk ? nonNegNum(latestRec['endpoint_output_tps'] ?? latestRec['poolOutTps']) : null,
          overloadErrorRate: detail.overloadErrorRate,
          endpointOverloaded: boolOf(pick(latestRec, 'endpointOverloaded', 'endpoint_overloaded')) === true,
          mineRequests: detail.mineRequests5m,
          volumeFloorMet: boolOf(pick(latestRec, 'volumeFloorMet', 'volume_floor_met')) === true,
          wouldTrigger: boolOf(pick(latestRec, 'wouldTrigger', 'would_trigger')) === true,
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

    const mQps = active ? active.mineQps : w1?.mineRequests != null ? w1.mineRequests / w1Sec : null;
    const pQps = active ? active.poolQps : w1?.poolRequests != null ? w1.poolRequests / w1Sec : null;
    const mIn = active ? active.mineInTps : w1?.mineTokensIn != null ? w1.mineTokensIn / w1Sec : null;
    const pIn = active ? active.poolInTps : w1?.poolTokensIn != null ? w1.poolTokensIn / w1Sec : null;
    const mUnc =
      active
        ? active.mineUncachedInTps ?? (latestPt && active.tsMs === latestPt.tsMs ? latestPt.mineUncachedInTps : null)
        : w1?.mineUncachedIn != null
          ? w1.mineUncachedIn / w1Sec
          : null;
    const pUnc =
      active
        ? active.poolUncachedInTps ?? (latestPt && active.tsMs === latestPt.tsMs ? latestPt.poolUncachedInTps : null)
        : w1?.poolUncachedIn != null
          ? w1.poolUncachedIn / w1Sec
          : null;
    const mOut =
      active
        ? active.mineOutTps
        : w1?.mineTokensOut != null
          ? (w1.mineTokensOut + (w1.mineTokensThought ?? 0)) / w1Sec
          : null;
    const pOut =
      active
        ? active.poolOutTps
        : w1?.poolTokensOut != null
          ? (w1.poolTokensOut + (w1.poolTokensThought ?? 0)) / w1Sec
          : null;

    const userKnown = isSlotUserTelemetryKnown(detail);
    const poolKnown = isSlotPoolTelemetryKnown(detail);
    // Always emit 5m metric entries whenever policy bounds exist (with `usage: null` when user
    // telemetry is unavailable/errored or no 5m bucket exists, and `pool/level: null` when pool
    // telemetry is missing) so `projectBucketMetrics5m` never backfills fabricated 0% from
    // `guardrail.dims`.
    const m5Qps = active && userKnown ? mQps : null;
    const p5Qps = active && poolKnown ? pQps : null;
    const m5In = active && userKnown ? mIn : null;
    const p5In = active && poolKnown ? pIn : null;
    const m5Unc = active && userKnown ? mUnc : null;
    const p5Unc = active && poolKnown ? pUnc : null;
    const m5Out = active && userKnown ? mOut : null;
    const p5Out = active && poolKnown ? pOut : null;
    const m5Ts = active ? sampleTsMs : userKnown ? null : sampleTsMs;
    const metrics5m: QuotaMetric5m[] = [];
    if (qRule) metrics5m.push(buildShareMetric5m('qps', m5Qps, p5Qps, qRule, m5Ts));
    if (inRule) metrics5m.push(buildShareMetric5m('input_tps', m5In, p5In, inRule, m5Ts));
    if (uncRule && active && (m5Unc !== null || p5Unc !== null)) {
      metrics5m.push(buildShareMetric5m('uncached_input_tps', m5Unc, p5Unc, uncRule, m5Ts));
    }
    if (outRule) metrics5m.push(buildShareMetric5m('output_tps', m5Out, p5Out, outRule, m5Ts));

    const windows: Record<string, unknown> = {};
    for (const key of ['w5m', 'w1h', 'w6h', 'w24h', 'w7d', 'peak_hour'] as const) {
      const wr = detail.windowsRich[key];
      if (!wr || wr.mineRequests === null || wr.poolRequests === null) continue;
      const mTok = (wr.mineTokensIn ?? 0) + (wr.mineTokensOut ?? 0) + (wr.mineTokensThought ?? 0);
      const pTok = (wr.poolTokensIn ?? 0) + (wr.poolTokensOut ?? 0) + (wr.poolTokensThought ?? 0);
      windows[key] = {
        ...(wr.tsMs !== null ? { tsMs: wr.tsMs } : {}),
        ...(wr.observedHours !== null ? { observedHours: wr.observedHours } : {}),
        ...(wr.totalHours !== null ? { totalHours: wr.totalHours } : {}),
        mineRequests: wr.mineRequests,
        poolRequests: wr.poolRequests,
        ...(wr.mineErrors429 !== null ? { mineErrors429: wr.mineErrors429 } : {}),
        ...(wr.poolErrors429 !== null ? { poolErrors429: wr.poolErrors429 } : {}),
        mineTokensIn: wr.mineTokensIn ?? 0,
        poolTokensIn: wr.poolTokensIn ?? 0,
        mineTokensOut: wr.mineTokensOut ?? 0,
        poolTokensOut: wr.poolTokensOut ?? 0,
        ...(wr.mineTokensThought !== null ? { mineTokensThought: wr.mineTokensThought } : {}),
        ...(wr.poolTokensThought !== null ? { poolTokensThought: wr.poolTokensThought } : {}),
        ...(wr.poolRequests > 0 ? { requestSharePct: Math.min(100, (wr.mineRequests / wr.poolRequests) * 100) } : {}),
        ...(pTok > 0 ? { tokenSharePct: Math.min(100, (mTok / pTok) * 100) } : {}),
        ...(wr.poolCacheHitPct !== null ? { cacheHitPct: wr.poolCacheHitPct } : {}),
        ...(wr.ttftP50Ms !== null ? { ttftP50Ms: wr.ttftP50Ms } : {}),
        ...(wr.decodeUtilPct !== null ? { decodeUtilPct: wr.decodeUtilPct } : {}),
      };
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

    synthesized.push({
      bucket_key: bucketKey,
      bucket_id: agg.slotId,
      display_name: detail.label ?? (detail.endpointDisplay ? `${agg.slotId} (${detail.endpointDisplay})` : agg.slotId),
      provider: agg.provider,
      surface: agg.surface,
      sharing_scope: 'shared_pool',
      window: winLabel,
      updated_ms: agg.updatedMs,
      meta: {
        regime: 'shared_guardrail',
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

/** Resolves `SlotTelemetryDetail` for a bucket from `meta.slotDetail` / `meta.guardrail_bounds` / `meta.slot_telemetry` + model fallback. */
export function resolveBucketSlotDetail(
  metaRaw: Readonly<Record<string, unknown>>,
  guardrail: QuotaGuardrail | null,
  modelFallback: SlotTelemetryDetail | undefined,
): SlotTelemetryDetail | null {
  const sd = metaRaw['slotDetail'] ?? metaRaw['slot_detail'];
  const gb = metaRaw['guardrailBounds'] ?? metaRaw['guardrail_bounds'];
  const st = metaRaw['slotTelemetry'] ?? metaRaw['slot_telemetry'];
  if (!sd && !gb && !st) {
    if (!guardrail) return modelFallback ?? null;
    const fromGuardrail = parseSlotTelemetryDetail({
      slotId: guardrail.slotId,
      slotLabel: modelFallback?.label ?? null,
      slotTier: modelFallback?.tier ?? null,
      guardrail,
    });
    if (!modelFallback) return fromGuardrail;
    if (!fromGuardrail) return modelFallback;
    const grSample = guardrail.sampleTsMs ?? guardrail.updatedMs;
    const mfSample = modelFallback.sampleTsMs ?? 0;
    // When an explicit `slot:*` row carries fresher guardrail telemetry than `models.meta`, prefer
    // its sample/windows/series while preserving rich model-attached source status, 7d series & bounds.
    if (grSample > mfSample && isSlotUserTelemetryKnown(modelFallback)) {
      return {
        ...modelFallback,
        sampleTsMs: fromGuardrail.sampleTsMs ?? modelFallback.sampleTsMs,
        bounds: modelFallback.bounds ?? fromGuardrail.bounds,
        windowsRich: { ...modelFallback.windowsRich, ...fromGuardrail.windowsRich },
        series5m: fromGuardrail.series5m.length > 0 ? fromGuardrail.series5m : modelFallback.series5m,
      };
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
  });
  if (!parsed) return modelFallback ?? null;
  if (!modelFallback) return parsed;
  return {
    ...parsed,
    label: parsed.label ?? modelFallback.label,
    tier: parsed.tier ?? modelFallback.tier,
    endpoint: parsed.endpoint ?? modelFallback.endpoint,
    endpointDisplay: parsed.endpointDisplay ?? modelFallback.endpointDisplay,
    backingRecipe: parsed.backingRecipe ?? modelFallback.backingRecipe,
    quotaPolicy: parsed.quotaPolicy ?? modelFallback.quotaPolicy,
    denyReasons: parsed.denyReasons.length > 0 ? parsed.denyReasons : modelFallback.denyReasons,
    bounds: parsed.bounds ?? modelFallback.bounds,
    peak24h: parsed.peak24h ?? modelFallback.peak24h,
    frequency24h: parsed.frequency24h ?? modelFallback.frequency24h,
    labels: parsed.labels ?? modelFallback.labels,
    windowsRich: { ...modelFallback.windowsRich, ...parsed.windowsRich },
    series5m: parsed.series5m.length >= modelFallback.series5m.length ? parsed.series5m : modelFallback.series5m,
    series1h: parsed.series1h.length >= modelFallback.series1h.length ? parsed.series1h : modelFallback.series1h,
  };
}

function formatRatePair(mine: number | null, pool: number | null, unit: string): string {
  if (mine === null && pool === null) return MISSING_VALUE;
  const fmt = (v: number): string =>
    v === 0 ? '0' : v < 1 ? formatNumber(v, { maxDecimals: 2 }) : formatSI(v);
  const mStr = mine !== null ? fmt(mine) : MISSING_VALUE;
  const pStr = pool !== null ? fmt(pool) : MISSING_VALUE;
  return `${mStr} / ${pStr} ${unit}`;
}

function formatSingleRate(v: number | null, unit: string): string {
  if (v === null) return MISSING_VALUE;
  const num = v === 0 ? '0' : v < 1 ? formatNumber(v, { maxDecimals: 2 }) : formatSI(v);
  return `${num} ${unit}`;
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

function windowToSlotKey(windowId: QuotaWindowId): SlotWindowKey {
  switch (windowId) {
    case '5m':
      return 'w5m';
    case '1h':
      return 'w1h';
    case '6h':
      return 'w6h';
    case '24h':
      return 'w24h';
    case '7d':
      return 'w7d';
  }
}

/** Evaluates all 5 shared-slot metrics (`qps`, `input_tps`, `uncached_input_tps`, `output_tps`, `total_tps`) for any window. */
export function evaluateSlotMetrics(bucket: ProjectedBucket, windowId: QuotaWindowId): readonly SlotMetricEval[] {
  const detail = bucket.slotDetail;
  const gr = bucket.guardrail;
  const bounds = detail?.bounds ?? null;
  const fallbackShare =
    bounds?.defaultShareFraction ?? detail?.fairShareFraction ?? gr?.dims.input_tps.shareFraction ?? null;

  const ruleFor = (key: SlotMetricKey): MetricBoundRule | undefined => {
    const direct = bounds?.perMetric[key];
    if (direct) return direct;
    const m5 = bucket.metrics5m.find((m) => m.id === key);
    if (m5?.shareLimit != null) {
      return { minFloor: m5.minFloor ?? 0, shareFraction: m5.shareLimit };
    }
    if (gr && (key === 'qps' || key === 'input_tps' || key === 'output_tps')) {
      const d = gr.dims[key];
      return { minFloor: d.minFloor, shareFraction: d.shareFraction };
    }
    if (gr && key === 'uncached_input_tps') {
      return { minFloor: gr.dims.input_tps.minFloor, shareFraction: gr.dims.input_tps.shareFraction };
    }
    if (key === 'total_tps') {
      const inR = bounds?.perMetric.input_tps ?? (gr ? { minFloor: gr.dims.input_tps.minFloor, shareFraction: gr.dims.input_tps.shareFraction } : undefined);
      const outR = bounds?.perMetric.output_tps ?? (gr ? { minFloor: gr.dims.output_tps.minFloor, shareFraction: gr.dims.output_tps.shareFraction } : undefined);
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

  if (windowId === '5m') {
    const byId = new Map(bucket.metrics5m.map((m) => [m.id, m]));
    if (byId.size > 0) {
      return SLOT_METRIC_KEYS.map((key) => {
        const m = byId.get(key);
        const rule = ruleFor(key);
        if (m) {
          const mine = m.usage;
          const pool = m.pool ?? null;
          return buildMetricEval(key, mine, pool, rule, bucket.isStale || m.state === 'stale');
        }
        if (key === 'total_tps') {
          const mIn = byId.get('input_tps');
          const mOut = byId.get('output_tps');
          if (mIn && mOut && mIn.usage !== null && mOut.usage !== null) {
            const pTot = mIn.pool != null && mOut.pool != null ? mIn.pool + mOut.pool : null;
            return buildMetricEval(
              key,
              mIn.usage + mOut.usage,
              pTot,
              rule,
              bucket.isStale || mIn.state === 'stale' || mOut.state === 'stale',
            );
          }
        }
        return buildMetricEval(key, null, null, rule, bucket.isStale);
      });
    }
    if (gr) {
      const mUnc = detail?.latestUncachedMineTps ?? null;
      const pUnc = detail?.latestUncachedPoolTps ?? null;
      return [
        buildMetricEval('qps', gr.dims.qps.mine, gr.dims.qps.pool, ruleFor('qps'), bucket.isStale),
        buildMetricEval('input_tps', gr.dims.input_tps.mine, gr.dims.input_tps.pool, ruleFor('input_tps'), bucket.isStale),
        buildMetricEval('uncached_input_tps', mUnc, pUnc, ruleFor('uncached_input_tps'), bucket.isStale),
        buildMetricEval('output_tps', gr.dims.output_tps.mine, gr.dims.output_tps.pool, ruleFor('output_tps'), bucket.isStale),
        buildMetricEval(
          'total_tps',
          gr.dims.input_tps.mine + gr.dims.output_tps.mine,
          gr.dims.input_tps.pool + gr.dims.output_tps.pool,
          ruleFor('total_tps'),
          bucket.isStale,
        ),
      ];
    }
  }

  // Multi-window (`1h`, `6h`, `24h`, `7d`, or `5m` fallback) from windowsRich or aggregated series5m.
  const wk = windowToSlotKey(windowId);
  const wr = detail?.windowsRich[wk] ?? null;
  if (wr && wr.durationSeconds > 0) {
    const sec = wr.durationSeconds;
    const rate = (v: number | null): number | null => (v !== null ? v / sec : null);
    const mIn = rate(wr.mineTokensIn);
    const pIn = rate(wr.poolTokensIn);
    const mOut =
      wr.mineTokensOut !== null ? (wr.mineTokensOut + (wr.mineTokensThought ?? 0)) / sec : null;
    const pOut =
      wr.poolTokensOut !== null ? (wr.poolTokensOut + (wr.poolTokensThought ?? 0)) / sec : null;
    const mTot = mIn !== null && mOut !== null ? mIn + mOut : null;
    const pTot = pIn !== null && pOut !== null ? pIn + pOut : null;
    return [
      buildMetricEval('qps', rate(wr.mineRequests), rate(wr.poolRequests), ruleFor('qps'), bucket.isStale),
      buildMetricEval('input_tps', mIn, pIn, ruleFor('input_tps'), bucket.isStale),
      buildMetricEval('uncached_input_tps', rate(wr.mineUncachedIn), rate(wr.poolUncachedIn), ruleFor('uncached_input_tps'), bucket.isStale),
      buildMetricEval('output_tps', mOut, pOut, ruleFor('output_tps'), bucket.isStale),
      buildMetricEval('total_tps', mTot, pTot, ruleFor('total_tps'), bucket.isStale),
    ];
  }

  // Aggregate from 5m series when window summary is absent (e.g. 1h/6h/24h over series24h).
  const winSecMap: Readonly<Record<QuotaWindowId, number>> = { '5m': 300, '1h': 3600, '6h': 21_600, '24h': 86_400, '7d': 604_800 };
  const s5 = detail?.series5m ?? [];
  if (s5.length > 0 && windowId !== '7d') {
    const anchor = s5[s5.length - 1]!.tsMs;
    const cutoff = anchor - winSecMap[windowId] * 1000;
    const pts = s5.filter((p) => p.tsMs >= cutoff);
    if (pts.length > 0) {
      const avg = (fn: (p: SlotSeries5mPoint) => number | null): number | null => {
        let sum = 0;
        let n = 0;
        for (const p of pts) {
          const v = fn(p);
          if (v !== null) {
            sum += v;
            n += 1;
          }
        }
        return n > 0 ? sum / n : null;
      };
      const mIn = avg((p) => p.mineInTps);
      const pIn = avg((p) => p.poolInTps);
      const mOut = avg((p) => p.mineOutTps);
      const pOut = avg((p) => p.poolOutTps);
      return [
        buildMetricEval('qps', avg((p) => p.mineQps), avg((p) => p.poolQps), ruleFor('qps'), bucket.isStale),
        buildMetricEval('input_tps', mIn, pIn, ruleFor('input_tps'), bucket.isStale),
        buildMetricEval('uncached_input_tps', avg((p) => p.mineUncachedInTps), avg((p) => p.poolUncachedInTps), ruleFor('uncached_input_tps'), bucket.isStale),
        buildMetricEval('output_tps', mOut, pOut, ruleFor('output_tps'), bucket.isStale),
        buildMetricEval(
          'total_tps',
          mIn !== null && mOut !== null ? mIn + mOut : null,
          pIn !== null && pOut !== null ? pIn + pOut : null,
          ruleFor('total_tps'),
          bucket.isStale,
        ),
      ];
    }
  }

  const s1h = detail?.series1h ?? [];
  if (s1h.length > 0 && windowId === '7d') {
    const avg1h = (fn: (p: SlotSeriesHourPoint) => number | null): number | null => {
      let sum = 0;
      let n = 0;
      for (const p of s1h) {
        const v = fn(p);
        if (v !== null) {
          sum += v;
          n += 1;
        }
      }
      return n > 0 ? sum / (n * 3600) : null;
    };
    const mIn = avg1h((p) => p.mineTokensIn);
    const pIn = avg1h((p) => p.poolTokensIn);
    const mOut = avg1h((p) => (p.mineTokensOut !== null ? p.mineTokensOut + (p.mineTokensThought ?? 0) : null));
    const pOut = avg1h((p) => (p.poolTokensOut !== null ? p.poolTokensOut + (p.poolTokensThought ?? 0) : null));
    return [
      buildMetricEval('qps', avg1h((p) => p.mineRequests), avg1h((p) => p.poolRequests), ruleFor('qps'), bucket.isStale),
      buildMetricEval('input_tps', mIn, pIn, ruleFor('input_tps'), bucket.isStale),
      buildMetricEval('uncached_input_tps', avg1h((p) => p.mineUncachedIn), avg1h((p) => p.poolUncachedIn), ruleFor('uncached_input_tps'), bucket.isStale),
      buildMetricEval('output_tps', mOut, pOut, ruleFor('output_tps'), bucket.isStale),
      buildMetricEval(
        'total_tps',
        mIn !== null && mOut !== null ? mIn + mOut : null,
        pIn !== null && pOut !== null ? pIn + pOut : null,
        ruleFor('total_tps'),
        bucket.isStale,
      ),
    ];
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
