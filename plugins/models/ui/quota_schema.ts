// Boundary-safe types, quota_buckets.meta / guardrail / URL sanitizers & 1h burn-rate math (todo/WORKBENCH.md §§4.2-4.4).

import {
  MISSING_VALUE,
  formatPercent,
  formatRelativeTime,
  formatSI,
} from '@imp/core/format';
import type { SlotMetricEval, SlotTelemetryDetail } from './quota_slots';

export const DEFAULT_QUOTA_STALE_AFTER_MS = 900_000;
export const COARSE_QUOTA_STALE_AFTER_MS = 2_700_000;
export const MODELS_OMNIBOX_PROVIDER_ID = 'models.omnibox.models' as const;
export const UNTRACKED_429_HINT = '429 rate limits not tracked for this source';
export const RESET_PASSED_LABEL = 'Reset passed · awaiting refresh';

export const BURN_WINDOW_MS = 3_600_000;
const MIN_BURN_SPAN_MS = 600_000;
const MIN_BURN_DROP_PCT = 1.0;
export const WINDOW_5M_MS = 300_000;
export const WINDOW_5M_SKEW_MS = 60_000;
export const WINDOW_15M_MS = 900_000;
export const WINDOW_24H_MS = 86_400_000;
export const USAGE_5M_WARN_PCT = 75;
export const USAGE_5M_DANGER_PCT = 90;
export const DEFAULT_DIAL_WARN_PCT = 75;
export const DEFAULT_DIAL_DANGER_PCT = 90;
/** Reserved `models.quota_dial` value forcing generic max cap-proximity across active metered pools. */
export const QUOTA_DIAL_DEFAULT_MODE = 'default' as const;
const PROTO_KEYS = new Set(['__proto__', 'constructor', 'prototype']);

export type QuotaRegime = 'windowed_pool' | 'shared_guardrail' | 'rate_ceiling' | 'unmetered' | 'unknown';
export type QuotaPoolKind = 'model' | 'slot';
export type QuotaSharingScope = 'isolated' | 'shared_user' | 'shared_pool';
export type QuotaSeverity = 'ok' | 'stale' | 'warn' | 'danger';
export type QuotaHealth = 'blocked' | 'exhausted' | 'danger' | 'warn' | 'stale' | 'ok' | 'unmetered' | 'empty';
export type QuotaMarker = 'none' | 'ring' | 'triangle' | 'dot' | 'blocked';
export type QuotaChromeGlyph = 'dot' | 'triangle' | 'ring';
export type QuotaTone = 'neutral' | 'ok' | 'warn' | 'danger';
/** Active scope tab in the simplified two-tab Quota view (`Slots` or `Models`). */
export type QuotaScopeFilter = 'shared-slot' | 'models';
export type QuotaWindowId = '5m' | '1h' | '6h' | '24h' | '7d';
export type GuardrailDimKey = 'qps' | 'input_tps' | 'output_tps';
export type SlotWindowKey = 'w5m' | 'w1h' | 'w6h' | 'w24h' | 'w7d' | 'peak_hour';
export type Metric5mState = 'ok' | 'warn' | 'danger' | 'blocked' | 'stale' | 'unknown';
export type QuotaDialMode = 'default' | 'plugin';

export interface GuardrailDim {
  readonly mine: number;
  readonly pool: number;
  readonly minFloor: number;
  readonly shareFraction: number;
  readonly effectiveCeiling: number;
  readonly proximity: number;
}

export interface GuardrailSeriesPoint {
  readonly tsMs: number;
  readonly mineQps: number;
  readonly poolQps: number;
  readonly mineInTps: number;
  readonly poolInTps: number;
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
  readonly windows?: Readonly<Partial<Record<SlotWindowKey, SlotWindowSummary>>>;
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

export interface QuotaBucketMeta {
  readonly regime?: QuotaRegime;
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
}

export interface QuotaSampleInput {
  readonly bucket_key: string;
  readonly ts_ms: number;
  readonly remaining_fraction?: number | null;
  readonly remaining_units_est?: number | null;
  readonly reset_time_ms?: number | null;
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
  readonly buckets?: readonly Readonly<Record<string, unknown>>[];
  readonly models?: readonly Readonly<Record<string, unknown>>[];
  readonly samples?: readonly Readonly<Record<string, unknown>>[];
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
  readonly regime: QuotaRegime;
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
  readonly meta: QuotaBucketMeta;
  readonly models: readonly ProjectedModel[];
  readonly activeAgentsCount: number;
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
  readonly samples: readonly QuotaSampleInput[];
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

const VALID_REGIMES = new Set<QuotaRegime>(['windowed_pool', 'shared_guardrail', 'rate_ceiling', 'unmetered', 'unknown']);
const SHORT_RATE_UNITS = new Set(['rpm', 'tpm', 'qps', 'qpm', 'rps', 'tps']);
const SHORT_RATE_WINDOWS = new Set(['1s', '10s', '30s', '60s', '1m', '5m', '10m', '15m', 'per_minute', 'per_second']);
export const UNAVAILABLE_STATUSES = new Set([
  'exhausted', '429_exhausted', 'dead', 'error', 'unavailable',
  'no_access', 'non_agent', 'excluded', 'deprecated', 'unsupported',
]);
export const ACTIVE_AGENT_STATUSES = new Set(['working', 'running', 'busy', 'streaming', 'thinking', 'active', 'in_progress']);
export const DIM_KEYS: readonly GuardrailDimKey[] = ['qps', 'input_tps', 'output_tps'];
export const DIM_LABELS: Readonly<Record<GuardrailDimKey, string>> = {
  qps: 'QPS',
  input_tps: 'in tok/s',
  output_tps: 'out tok/s',
};
const SLOT_WINDOW_KEYS: readonly SlotWindowKey[] = ['w5m', 'w1h', 'w6h', 'w24h', 'w7d', 'peak_hour'];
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
export const WINDOW_MS: Readonly<Record<QuotaWindowId, number>> = {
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

export function isSafeRecordKey(key: string): boolean {
  return key !== '__proto__' && key !== 'constructor' && key !== 'prototype';
}

export function providerBucketIdKey(provider: string, bucketId: string): string {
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
    jsonRecordCache.set(cacheKey, Object.freeze(clean));
  }
  return clean;
}

export function strOf(v: unknown): string {
  return typeof v === 'string' ? v.trim() : '';
}

export function boolOf(v: unknown): boolean | undefined {
  if (typeof v === 'boolean') return v;
  if (v === 1) return true;
  if (v === 0) return false;
  return undefined;
}

export function finiteNum(v: unknown): number | null {
  return typeof v === 'number' && Number.isFinite(v) ? v : null;
}

export function nonNegNum(v: unknown): number | null {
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

export function cleanNonNegCount(v: unknown): number | null {
  const n = nonNegNum(v);
  return n === null ? null : Math.trunc(n);
}

export function posTimestamp(v: unknown): number | null {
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
    out.push({
      tsMs,
      mineQps: nonNegNum(p['mineQps']) ?? 0,
      poolQps: nonNegNum(p['poolQps']) ?? 0,
      mineInTps: nonNegNum(p['mineInTps']) ?? 0,
      poolInTps: nonNegNum(p['poolInTps']) ?? 0,
      mineOutTps: nonNegNum(p['mineOutTps']) ?? 0,
      poolOutTps: nonNegNum(p['poolOutTps']) ?? 0,
    });
  }
  out.sort((a, b) => a.tsMs - b.tsMs);
  return out;
}

function parseSlotWindows(raw: unknown): Readonly<Partial<Record<SlotWindowKey, SlotWindowSummary>>> | undefined {
  if (!isRecord(raw)) return undefined;
  const out: Partial<Record<SlotWindowKey, SlotWindowSummary>> = {};
  let count = 0;
  for (const key of SLOT_WINDOW_KEYS) {
    const w = raw[key];
    if (!isRecord(w)) continue;
    const tsMs = posTimestamp(w['tsMs']);
    const obs = cleanNonNegCount(w['observedHours']);
    const tot = cleanNonNegCount(w['totalHours']);
    const m429 = nonNegNum(w['mineErrors429']);
    const p429 = nonNegNum(w['poolErrors429']);
    const mTh = nonNegNum(w['mineTokensThought']);
    const pTh = nonNegNum(w['poolTokensThought']);
    const rSh = cleanPercent(w['requestSharePct']);
    const tSh = cleanPercent(w['tokenSharePct']);
    const ch = cleanPercent(w['cacheHitPct']);
    const ttft = nonNegNum(w['ttftP50Ms']);
    const dec = cleanPercent(w['decodeUtilPct']);
    out[key] = {
      ...(tsMs !== null ? { tsMs } : {}),
      ...(obs !== null ? { observedHours: obs } : {}),
      ...(tot !== null ? { totalHours: tot } : {}),
      mineRequests: nonNegNum(w['mineRequests']) ?? 0,
      poolRequests: nonNegNum(w['poolRequests']) ?? 0,
      ...(m429 !== null ? { mineErrors429: m429 } : {}),
      ...(p429 !== null ? { poolErrors429: p429 } : {}),
      mineTokensIn: nonNegNum(w['mineTokensIn']) ?? 0,
      poolTokensIn: nonNegNum(w['poolTokensIn']) ?? 0,
      mineTokensOut: nonNegNum(w['mineTokensOut']) ?? 0,
      poolTokensOut: nonNegNum(w['poolTokensOut']) ?? 0,
      ...(mTh !== null ? { mineTokensThought: mTh } : {}),
      ...(pTh !== null ? { poolTokensThought: pTh } : {}),
      ...(rSh !== null ? { requestSharePct: rSh } : {}),
      ...(tSh !== null ? { tokenSharePct: tSh } : {}),
      ...(ch !== null ? { cacheHitPct: ch } : {}),
      ...(ttft !== null ? { ttftP50Ms: ttft } : {}),
      ...(dec !== null ? { decodeUtilPct: dec } : {}),
    };
    count++;
  }
  return count > 0 ? out : undefined;
}

export function parseGuardrail(raw: unknown): QuotaGuardrail | null {
  if (!isRecord(raw)) return null;
  const slotId = strOf(raw['slotId']);
  const dimsObj = raw['dims'];
  if (!slotId || !isRecord(dimsObj)) return null;
  const qps = parseGuardrailDim(dimsObj['qps']);
  const inputTps = parseGuardrailDim(dimsObj['input_tps']);
  const outputTps = parseGuardrailDim(dimsObj['output_tps']);
  if (!qps || !inputTps || !outputTps) return null;
  const series = parseGuardrailSeries(raw['series24h']);
  const windows = parseSlotWindows(raw['windows']);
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

export function parseMetrics5m(raw: unknown): readonly QuotaMetric5m[] {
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
    out.push({
      id,
      label,
      usage: nonNegNum(item['usage']),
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

function isShortRateWindow(window: string, capacityUnit: string): boolean {
  const u = capacityUnit.trim().toLowerCase();
  if (SHORT_RATE_UNITS.has(u) || u.endsWith('/min') || u.endsWith('/s')) return true;
  return SHORT_RATE_WINDOWS.has(window.trim().toLowerCase());
}

export function resolvePoolKind(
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

export function resolveSharingScope(rawScope: string, poolKind: QuotaPoolKind): QuotaSharingScope {
  const s = rawScope.trim().toLowerCase();
  if (s.startsWith('isolated')) return 'isolated';
  if (s === 'shared_pool' || s.includes('pool') || s.includes('slot') || poolKind === 'slot') return 'shared_pool';
  if (s === 'shared_user' || s.startsWith('shared')) return 'shared_user';
  return 'isolated';
}

export function resolveQuotaRegime(
  row: Readonly<Record<string, unknown>>,
  meta: Readonly<Record<string, unknown>>,
  hasGuardrail: boolean,
): QuotaRegime {
  const noLimit = boolOf(row['no_limit']) === true;
  const window = strOf(row['window']);
  if (noLimit || window.toLowerCase() === 'no_limit') return 'unmetered';
  const explicit = (strOf(meta['regime']) || strOf(row['regime'])) as QuotaRegime;
  if (VALID_REGIMES.has(explicit)) return explicit;
  if (hasGuardrail) return 'shared_guardrail';
  const parsedMetrics = parseMetrics5m(meta['metrics5m']);
  const hasShareMetric = parsedMetrics.some((m) => m.shareLimit !== null);
  const parsedDial = parseQuotaDialSignal(meta['dial']);
  const isSlot = strOf(meta['poolKind']) === 'slot' || strOf(row['bucket_key']).startsWith('slot:');
  if (isSlot && (hasShareMetric || parsedDial !== null)) {
    return 'shared_guardrail';
  }
  const hasRate =
    nonNegNum(meta['rpmLimit']) !== null ||
    nonNegNum(meta['tpmLimit']) !== null ||
    cleanPercent(meta['utilizationPct15m']) !== null;
  if (hasRate || isShortRateWindow(window, strOf(row['capacity_unit']))) return 'rate_ceiling';
  const hasPool =
    cleanUnitFraction(row['remaining_fraction']) !== null ||
    nonNegNum(row['remaining_units_est']) !== null ||
    posTimestamp(row['reset_time_ms']) !== null ||
    nonNegNum(row['capacity']) !== null ||
    parsedMetrics.length > 0 ||
    parsedDial !== null;
  return hasPool ? 'windowed_pool' : 'unknown';
}

/** Computes 1h post-reset burn rate (`%/h`) gated on `>= 2` samples spanning `>= 10 min` and `>= 1%` net drop. */
export function computeBurnPctPerHr1h(samples: readonly QuotaSampleInput[], nowMs: number): number | null {
  const cutoff = nowMs - BURN_WINDOW_MS;
  const pts: Array<readonly [number, number]> = [];
  for (const s of samples) {
    const f = cleanUnitFraction(s.remaining_fraction);
    if (f === null || !Number.isFinite(s.ts_ms) || s.ts_ms < cutoff || s.ts_ms > nowMs) continue;
    pts.push([s.ts_ms, f]);
  }
  if (pts.length < 2) return null;
  pts.sort((a, b) => a[0] - b[0]);
  let seg: Array<readonly [number, number]> = [];
  for (const pt of pts) {
    const prev = seg[seg.length - 1];
    if (prev && pt[0] === prev[0] && Math.abs(pt[1] - prev[1]) <= 1e-9) continue;
    if (prev && pt[1] > prev[1] + 1e-4) seg = [];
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
  return s === '5m' || s === '1h' || s === '6h' || s === '24h' || s === '7d' ? s : '24h';
}

const LEGACY_QUOTA_TABS = new Set([
  'all', 'user', 'per-user', 'per_user', 'rules', 'rule', 'guardrails', 'guardrail', 'buckets', 'bucket',
]);

/** Returns true for removed Quota tab/scope bookmark values that normalize to `slots`. */
export function isLegacyQuotaTab(raw: unknown): boolean {
  return LEGACY_QUOTA_TABS.has(strOf(raw).toLowerCase());
}

export function normalizeScopeFilter(raw: unknown): QuotaScopeFilter {
  const s = strOf(raw).toLowerCase();
  if (s === 'models' || s === 'model' || s === 'endpoints' || s === 'endpoint') return 'models';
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

export function formatPct1(pct: number): string {
  return formatPercent(pct / 100, { decimals: pct > 0 && pct < 10 ? 1 : pct % 1 === 0 ? 0 : 1 });
}

/** Formats a non-negative percentage cleanly without trailing `.0` (`10%`, `2.5%`, `1.75%`, `120%`, `0%`). */
export function formatCompactPct(pct: number): string {
  if (!Number.isFinite(pct) || pct < 0) return MISSING_VALUE;
  const r = Math.round(pct * 100) / 100;
  if (r === 0) return '0%';
  if (Math.abs(r - Math.round(r)) < 1e-6) return `${Math.round(r)}%`;
  const r1 = Math.round(r * 10) / 10;
  if (Math.abs(r - r1) < 1e-6 || r >= 100) return `${r1.toFixed(1)}%`;
  return `${r.toFixed(2)}%`;
}

/** Parses compact window strings (`'5m'`, `'300s'`, `'1m'`, `'20h'`, `'7d'`) to ms, or `null`. */
export function parseWindowDurationMs(raw: string): number | null {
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

export function isFresh5mTimestamp(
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

function computeSampleDrop5m(samples: readonly QuotaSampleInput[], nowMs: number): readonly [number, number] | null {
  const cutoff = nowMs - WINDOW_5M_MS;
  const maxTs = nowMs + WINDOW_5M_SKEW_MS;
  const pts: Array<readonly [number, number]> = [];
  for (const s of samples) {
    const f = cleanUnitFraction(s.remaining_fraction);
    if (f === null || !Number.isFinite(s.ts_ms) || s.ts_ms < cutoff || s.ts_ms > maxTs) continue;
    pts.push([s.ts_ms, f]);
  }
  if (pts.length < 2) return null;
  pts.sort((a, b) => a[0] - b[0]);
  let seg: Array<readonly [number, number]> = [];
  for (const pt of pts) {
    const prev = seg[seg.length - 1];
    if (prev && pt[1] > prev[1] + 1e-4) seg = [];
    seg.push(pt);
  }
  if (seg.length < 2 || seg[seg.length - 1]![0] <= seg[0]![0]) return null;
  return [round2(Math.max(0, (seg[0]![1] - seg[seg.length - 1]![1]) * 100)), seg[seg.length - 1]![0]];
}

export function isBetterMetric5m(candidate: ProjectedMetric5m, current: ProjectedMetric5m | null): boolean {
  if (candidate.pctOfLevel === null) return false;
  if (current === null || current.pctOfLevel === null) return true;
  if (candidate.state === 'blocked' && current.state !== 'blocked') return true;
  if (current.state === 'blocked' && candidate.state !== 'blocked') return false;
  if (Math.abs(candidate.pctOfLevel - current.pctOfLevel) > 1e-6) return candidate.pctOfLevel > current.pctOfLevel;
  return (candidate.shareUsage ?? -1) > (current.shareUsage ?? -1) + 1e-9;
}

export function projectBucketMetrics5m(args: {
  readonly regime: QuotaRegime;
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
  readonly guardrail: QuotaGuardrail | null;
  readonly rawMetrics5m: readonly QuotaMetric5m[];
  readonly bucketSamples: readonly QuotaSampleInput[];
  readonly uStats: Usage5mSlice;
  readonly nowMs: number;
}): readonly ProjectedMetric5m[] {
  const { regime, guardrail, rawMetrics5m, uStats, nowMs } = args;
  if (regime === 'unmetered') return [];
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

  if (regime === 'rate_ceiling') {
    if (uStats.has5m) {
      if (args.rpmLimit !== null) push('rpm', 'RPM', uStats.req5m / winMins, args.rpmLimit, 'rpm', uStats.latest5mTsMs);
      if (args.tpmLimit !== null) push('tpm', 'TPM', uStats.tok5m / winMins, args.tpmLimit, 'tpm', uStats.latest5mTsMs);
      if (out.length === 0 && args.capacity !== null) {
        const perSec = unitLc === 'qps' || unitLc === 'rps' || unitLc === 'tps' || unitLc.endsWith('/s');
        const isTok = unitLc === 'tpm' || unitLc === 'tps' || unitLc.startsWith('tok');
        const usage = (isTok ? uStats.tok5m : uStats.req5m) / (perSec ? winSecs : winMins);
        const label = args.capacityUnit ? args.capacityUnit.toUpperCase() : perSec ? 'QPS' : 'RPM';
        push(perSec ? (isTok ? 'tps' : 'qps') : isTok ? 'tpm' : 'rpm', label, usage, args.capacity, args.capacityUnit || (perSec ? 'req/s' : 'rpm'), uStats.latest5mTsMs);
      }
    } else if (!args.windowExpired && args.rawRem !== null && winDurMs !== null && winDurMs <= WINDOW_5M_MS) {
      const cap = args.capacity !== null && args.capacity > 0 && args.remainingUnitsEst !== null ? args.capacity : null;
      push('window', args.capacityUnit || 'Usage', cap !== null ? Math.max(0, cap - args.remainingUnitsEst!) : round2((1 - args.rawRem) * 100), cap ?? 100, cap !== null ? args.capacityUnit || null : '%', fallbackTs);
    }
  } else if (regime === 'windowed_pool' && !args.windowExpired) {
    if (args.rawRem !== null && winDurMs !== null && winDurMs <= WINDOW_5M_MS) {
      const cap = args.capacity !== null && args.capacity > 0 && args.remainingUnitsEst !== null ? args.capacity : null;
      push('window', args.capacityUnit || 'Window usage', cap !== null ? Math.max(0, cap - args.remainingUnitsEst!) : round2((1 - args.rawRem) * 100), cap ?? 100, cap !== null ? args.capacityUnit || null : '%', fallbackTs);
    } else if (uStats.has5m && args.capacity !== null) {
      if (unitLc === '' || unitLc === 'req' || unitLc === 'reqs' || unitLc === 'requests') {
        push('requests', 'Requests', uStats.req5m, args.capacity, args.capacityUnit || 'req', uStats.latest5mTsMs);
      } else if (unitLc === 'tok' || unitLc === 'tokens') {
        push('tokens', 'Tokens', uStats.tok5m, args.capacity, args.capacityUnit, uStats.latest5mTsMs);
      }
    } else {
      const drop = computeSampleDrop5m(args.bucketSamples, nowMs);
      if (drop !== null) push('burn_5m', '5m consumption', drop[0], 100, '%', drop[1]);
    }
  }
  return out;
}

const DEFAULT_QUOTA_TARGET_PARAMS: Readonly<Record<string, string>> = Object.freeze({ view: 'quota' });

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
export function buildQuotaTarget(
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
      targetParams: Object.freeze(params),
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

/** Parses and validates a vendor-neutral `QuotaBucketMeta.dial` plugin signal, or returns `null`. */
export function parseQuotaDialSignal(raw: unknown): QuotaDialSignal | null {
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

/** Projects a bucket's vendor-neutral generic cap proximity (`used / cap`, i.e. `1 - remaining`). */
export function projectBucketCapProximity(args: {
  readonly regime: QuotaRegime;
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
  const { regime, maxMetric5m } = args;
  if (regime === 'unmetered' || regime === 'unknown') return empty;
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

  if (regime === 'shared_guardrail') {
    if (maxMetric5m !== null && maxMetric5m.pctOfLevel !== null) {
      if (maxMetric5m.state === 'blocked') {
        return fromBlocked(maxMetric5m.unit, maxMetric5m.label, '5m', maxMetric5m.summaryText);
      }
      return fromPct(maxMetric5m.pctOfLevel, maxMetric5m.rawPairText, maxMetric5m.label, '5m', maxMetric5m.summaryText);
    }
    if (!args.isStale && !args.hasStale5m && args.maxProximity !== null) {
      return fromPct(args.maxProximity * 100, null, args.dominantDim ? DIM_DISPLAY_LABELS[args.dominantDim] : null, winLabel);
    }
  } else if (regime === 'windowed_pool') {
    if (!args.windowExpired && !args.isStale) {
      if (args.capacity === 0) return fromBlocked(args.capacityUnit || null, null, winLabel);
      if (args.capacity !== null && args.capacity > 0 && (args.explicitUsed !== null || args.rawUnits !== null || args.remainingFraction !== null)) {
        const used =
          args.explicitUsed !== null ? args.explicitUsed
          : args.rawUnits !== null ? Math.max(0, args.capacity - args.rawUnits)
          : Math.max(0, args.capacity * (1 - args.remainingFraction!));
        const ratio =
          args.explicitUsed !== null ? args.explicitUsed / args.capacity
          : args.remainingFraction !== null ? Math.max(0, 1 - args.remainingFraction)
          : used / args.capacity;
        const pct = ratio * 100;
        if (maxMetric5m !== null && maxMetric5m.pctOfLevel !== null && maxMetric5m.pctOfLevel > pct + 1e-6) {
          return fromPct(maxMetric5m.pctOfLevel, maxMetric5m.rawPairText, maxMetric5m.label, winLabel);
        }
        return fromPct(pct, fmtCapPair(used, args.capacity, args.capacityUnit || null), null, winLabel);
      }
      if (args.remainingFraction !== null) {
        return fromPct((1 - args.remainingFraction) * 100, null, null, winLabel);
      }
    }
    if (!args.windowExpired && maxMetric5m !== null && maxMetric5m.pctOfLevel !== null && maxMetric5m.id !== 'burn_5m') {
      if (maxMetric5m.state === 'blocked') return fromBlocked(maxMetric5m.unit, maxMetric5m.label, winLabel);
      return fromPct(maxMetric5m.pctOfLevel, maxMetric5m.rawPairText, maxMetric5m.label, winLabel);
    }
  } else if (regime === 'rate_ceiling') {
    let best: BucketCapProjection = empty;
    const consider = (cand: BucketCapProjection): void => {
      if (cand.pct === null) return;
      if (cand.blocked || best.pct === null || (!best.blocked && cand.pct > best.pct)) best = cand;
    };
    if (maxMetric5m !== null && maxMetric5m.pctOfLevel !== null) {
      consider(
        maxMetric5m.state === 'blocked'
          ? fromBlocked(maxMetric5m.unit, maxMetric5m.label, '5m')
          : fromPct(maxMetric5m.pctOfLevel, maxMetric5m.rawPairText, maxMetric5m.label, winLabel || '5m'),
      );
    }
    if (!args.isStale && !args.windowExpired) {
      if (args.capacity === 0) consider(fromBlocked(args.capacityUnit || null, null, winLabel));
      else if (args.rpmLimit === 0) consider(fromBlocked('rpm', 'RPM', winLabel || '1m'));
      else if (args.tpmLimit === 0) consider(fromBlocked('tpm', 'TPM', winLabel || '1m'));
      if (args.capacity !== null && args.capacity > 0 && (args.explicitUsed !== null || args.rawUnits !== null || args.remainingFraction !== null)) {
        const used =
          args.explicitUsed !== null ? args.explicitUsed
          : args.rawUnits !== null ? Math.max(0, args.capacity - args.rawUnits)
          : Math.max(0, args.capacity * (1 - args.remainingFraction!));
        const ratio =
          args.explicitUsed !== null ? args.explicitUsed / args.capacity
          : args.remainingFraction !== null ? Math.max(0, 1 - args.remainingFraction)
          : used / args.capacity;
        consider(fromPct(ratio * 100, fmtCapPair(used, args.capacity, args.capacityUnit || null), null, winLabel));
      } else if (args.remainingFraction !== null) {
        consider(fromPct((1 - args.remainingFraction) * 100, null, null, winLabel));
      }
      if (args.utilizationPct15m !== null) {
        consider(fromPct(args.utilizationPct15m, null, null, winLabel || '15m'));
      }
    }
    if (best.pct !== null) return best;
  }

  return empty;
}

export function pillMarkers(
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

export function makePillState(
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

export function resolveAutoPluginDialSource(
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
  if (ownBucket !== null && ownBucket.regime !== 'unknown' && ownBucket.regime !== 'unmetered') return null;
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
  const popoverBuckets = ordered.slice(0, 6);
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
  const label = primary ? primary.displayName : source;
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

const isZeroBlockedEval = (e: SlotMetricEval): boolean =>
  e.mineRate !== null && e.shareFraction === 0 && (e.minFloor ?? 0) <= 0;

/** Aligns shared-slot dial/cap projections to the active non-5m window's peak displayed metric. */
export function alignBucketsToSlotWindow(
  buckets: readonly ProjectedBucket[],
  windowId: QuotaWindowId,
  nowMs: number,
  evalSlot: (b: ProjectedBucket, w: QuotaWindowId) => readonly SlotMetricEval[],
): readonly ProjectedBucket[] {
  if (windowId === '5m') return buckets;
  const peaks = new Map<string, SlotMetricEval | null>();
  const sources = new Set<string>();
  const rank = (e: SlotMetricEval): number => (e.state === 'available' ? 2 : 0) + (isZeroBlockedEval(e) ? 1 : 0);
  let any = false;
  for (const b of buckets) {
    if (b.hidden || !b.providerEnabled || b.regime === 'unmetered' || b.regime === 'unknown') continue;
    if (b.poolKind !== 'slot' && b.regime !== 'shared_guardrail' && !b.guardrail && !b.slotDetail) continue;
    let best: SlotMetricEval | null = null;
    for (const e of evalSlot(b, windowId)) {
      if (e.state === 'unavailable' || e.pctOfLevel === null || !Number.isFinite(e.pctOfLevel)) continue;
      if (!best || rank(e) > rank(best) || (rank(e) === rank(best) && e.pctOfLevel > best.pctOfLevel!)) best = e;
    }
    peaks.set(b.bucketKey, best);
    if (best) {
      any = true;
      if (b.dial) sources.add(b.dial.source.toLowerCase());
    }
  }
  if (!any) return buckets;
  const targetRoute = windowId === '24h' ? null : `?view=quota&tab=slots&window=${windowId}`;
  return buckets.map((b) => {
    const peak = peaks.get(b.bucketKey);
    if (peak === undefined) return b;
    const d = b.dial;
    const setDial = d !== null && d.window !== windowId && (peak !== null || sources.has(d.source.toLowerCase()));
    const setCap = b.regime === 'shared_guardrail' && b.capWindowLabel !== windowId;
    if (!setDial && !setCap) return b;
    const blk = peak !== null && peak.state === 'available' && isZeroBlockedEval(peak);
    const sig = projectQuotaDialSignal({
      source: setDial ? d.source : '',
      value: peak?.mineRate ?? null,
      cap: blk ? 0 : (peak?.effectiveCeiling ?? null),
      ratio: peak && !blk ? peak.pctOfLevel! / 100 : null,
      unit: peak?.unit ?? null,
      label: peak?.label ?? null,
      window: windowId,
      targetPool: setDial ? d.targetPool : null,
      targetRoute,
      warnPct: setDial ? d.warnPct : null,
      dangerPct: setDial ? d.dangerPct : null,
    }, { ...b, window: windowId, nowMs })!;
    const dial = setDial ? sig : d;
    if (!setCap) return { ...b, dial };
    return {
      ...b, dial,
      capProximityPct: sig.proximityPct, capProximityFraction: sig.clampedFraction,
      capUsagePairText: sig.usagePairText, capSummaryText: sig.proximityPct !== null ? sig.summaryText : null,
      capMetricLabel: sig.label, capWindowLabel: sig.window,
      ...(blk ? { health: 'blocked' as const, severity: 'danger' as const, tone: 'danger' as const } : {}),
    };
  });
}

export function resolveConfiguredPillOverride(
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
  if (nonHidden.length > 0 && nonHidden.every((b) => b.regime === 'unmetered')) {
    const topPools = [...nonHidden].sort(compareBucketsByRisk).slice(0, 6);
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
