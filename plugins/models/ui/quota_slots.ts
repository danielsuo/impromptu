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
  type QuotaWindowKey,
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
export function parseSlotTelemetryDetail(opts: {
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

/** Collects per-slot metadata from `models` rows and synthesizes canonical `slot:<id>` profiles when absent from `quota_profiles`. */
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
        }
      : p;
  });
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
  for (const k of ['label', 'tier', 'endpoint', 'endpointDisplay', 'backingRecipe', 'quotaPolicy', 'bounds', 'peak24h', 'frequency24h', 'labels'] as const) {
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
