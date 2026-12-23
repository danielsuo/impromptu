// Pure capability-driven quota risk, hysteresis, topbar pill & KPI projection (specs/workbench.md §§4.2-4.4).

import { MISSING_VALUE, formatDate, formatNumber, formatPercent, formatSI } from '@imp/core/format';
import {
  BURN_WINDOW_MS,
  DEFAULT_DIAL_DANGER_PCT,
  DEFAULT_DIAL_WARN_PCT,
  DEFAULT_QUOTA_STALE_AFTER_MS,
  DIM_KEYS,
  DIM_LABELS,
  HEALTH_RANK,
  RESET_PASSED_LABEL,
  UNAVAILABLE_STATUSES,
  USAGE_5M_DANGER_PCT,
  USAGE_5M_WARN_PCT,
  WINDOW_5M_MS,
  WINDOW_5M_SKEW_MS,
  WINDOW_15M_MS,
  WINDOW_24H_MS,
  WINDOW_MS,
  type GuardrailDimKey,
  type PriorBucketState,
  type ProjectedBucket,
  type ProjectedMetric5m,
  type ProjectedModel,
  type QuotaBucketMeta,
  type QuotaDataInput,
  type QuotaGuardrail,
  type QuotaHealth,
  type QuotaHysteresisMap,
  type QuotaKpiSummary,
  type QuotaPillState,
  type QuotaPoolKind,
  type QuotaRegime,
  type QuotaSampleInput,
  type QuotaScopeFilter,
  type QuotaSeverity,
  type QuotaSharingScope,
  type QuotaSnapshot,
  type QuotaSourceLink,
  type QuotaTone,
  type QuotaWindowId,
  type UsageRowInput,
  boolOf,
  buildQuotaTarget,
  cleanNonNegCount,
  cleanPercent,
  cleanUnitFraction,
  compareBucketsByRisk,
  computeBurnPctPerHr1h,
  finiteNum,
  formatAgeText,
  formatCompactPct,
  formatPct1,
  formatShortDuration,
  isBetterMetric5m,
  isRecord,
  isSafeRecordKey,
  makePillState,
  nonNegNum,
  normalizeWindowId,
  parseGuardrail,
  parseJsonRecord,
  parseMetrics5m,
  parseQuotaDialSignal,
  pillMarkers,
  posTimestamp,
  projectBucketCapProximity,
  projectBucketMetrics5m,
  projectQuotaDialSignal,
  providerBucketIdKey,
  resolveConfiguredPillOverride,
  resolvePoolKind,
  resolveQuotaRegime,
  resolveSharingScope,
  round2,
  round4,
  sanitizeHttpUrl,
  sanitizeSourceLinks,
  strOf,
} from './quota_schema';
import { indexAgentModelCounts, parseModelEndpointMeta } from './quota_endpoints';
import {
  collectModelSlotsAndSynthesizeBuckets,
  isSlotUserTelemetryKnown,
  resolveBucketSlotDetail,
} from './quota_slots';

export * from './quota_schema';
export * from './quota_slots';
export * from './quota_endpoints';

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

function scopeLabelOf(poolKind: QuotaPoolKind, scope: QuotaSharingScope, regime: QuotaRegime): string {
  if (poolKind === 'slot' || regime === 'shared_guardrail') return 'Shared slot';
  if (regime === 'rate_ceiling') return scope === 'shared_pool' ? 'Shared rate' : 'Rate limit';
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

function classifyBucketHealth(args: {
  readonly regime: QuotaRegime;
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
  const { regime, isStale, windowExpired, remainingPct, resetHrs, burnPctPerHr, etaHrs, projectedAtResetPct } = args;
  if (regime === 'unmetered') return { health: 'unmetered', severity: 'ok' };

  // Active guardrail trip, circuit-open cooldown, or blocked `0%` / `0` level always wins top priority.
  // Stale `wouldTrigger` snapshots without an active `circuitOpenUntilMs` cooldown fall through to stale
  // (static policy `clampHours` is never treated as an active remaining cooldown timer).
  const freshGuardrailTrip =
    args.guardrail?.wouldTrigger === true &&
    (args.maxMetric5m !== null || (!args.hasStale5mOnly && !isStale));
  if (args.circuitActive || freshGuardrailTrip || args.maxMetric5m?.state === 'blocked') {
    return { health: 'blocked', severity: 'danger' };
  }

  // Once the reset window has rolled over since the last sample, never claim exhausted/danger.
  if (windowExpired) return { health: 'stale', severity: 'stale' };

  if (regime === 'unknown') {
    return isStale ? { health: 'stale', severity: 'stale' } : { health: 'ok', severity: 'ok' };
  }

  let health: QuotaHealth = 'ok';
  let burnOnlyEscalation = false;

  if (regime === 'windowed_pool') {
    const u429Danger = (args.user429Count1h ?? 0) >= 3 && (args.user429Pct1h ?? 0) >= 5.0;
    const u429Warn = (args.user429Count1h ?? 0) >= 2 && (args.user429Pct1h ?? 0) >= 2.0;
    const burnDanger =
      remainingPct !== null &&
      remainingPct <= 25.0 &&
      resetHrs !== null &&
      resetHrs >= 0.25 &&
      etaHrs !== null &&
      etaHrs <= Math.min(1.0, 0.5 * resetHrs);
    const burnWarn =
      resetHrs !== null &&
      resetHrs >= 0.25 &&
      burnPctPerHr !== null &&
      burnPctPerHr >= 2.0 &&
      projectedAtResetPct !== null &&
      projectedAtResetPct < 5.0;

    if (remainingPct !== null && remainingPct <= 0) {
      health = 'exhausted';
    } else if ((remainingPct !== null && remainingPct <= 10.0) || u429Danger) {
      health = 'danger';
    } else if (burnDanger && !isStale) {
      health = 'danger';
    } else if ((remainingPct !== null && remainingPct <= 25.0) || u429Warn) {
      health = 'warn';
    } else if (burnWarn) {
      health = isStale ? 'stale' : 'warn';
      burnOnlyEscalation = true;
    }
  } else if (regime === 'shared_guardrail') {
    const pct5m = args.maxMetric5m?.pctOfLevel ?? null;
    if (
      (pct5m !== null && pct5m >= USAGE_5M_DANGER_PCT) ||
      (args.mineRequests15m >= 5 && args.userThrottlePct15m >= 10.0)
    ) {
      health = 'danger';
    } else if (
      (pct5m !== null && pct5m >= USAGE_5M_WARN_PCT) ||
      (args.guardrail?.endpointOverloaded === true && args.mineRequests15m > 0 && pct5m !== null) ||
      (args.mineRequests15m >= 5 && args.userThrottlePct15m >= 2.0)
    ) {
      health = 'warn';
    } else if (args.hasStale5mOnly) {
      health = 'stale';
    }
  } else if (regime === 'rate_ceiling') {
    const pct5m = args.maxMetric5m?.pctOfLevel ?? null;
    if (
      (pct5m !== null && pct5m >= USAGE_5M_DANGER_PCT) ||
      (args.mineRequests15m >= 5 && args.userThrottlePct15m >= 10.0 && args.user429Count15m >= 3)
    ) {
      health = 'danger';
    } else if (
      (pct5m !== null && pct5m >= USAGE_5M_WARN_PCT) ||
      (args.utilizationPct15m !== null && args.utilizationPct15m >= 80.0) ||
      (args.mineRequests15m >= 5 && args.userThrottlePct15m >= 2.0 && args.user429Count15m >= 2)
    ) {
      health = 'warn';
    }
  }

  // Anti-flicker hysteresis within the same reset window (specs/workbench.md §4.3 & §6.2 #5f).
  const prior = args.prior;
  const crossedReset =
    prior !== undefined &&
    prior.resetTimeMs !== null &&
    args.resetTimeMs !== null &&
    args.resetTimeMs > prior.resetTimeMs;
  if (prior && !crossedReset && !burnOnlyEscalation) {
    if (prior.severity === 'danger' && (health === 'warn' || health === 'ok')) {
      if (regime === 'windowed_pool' && remainingPct !== null && remainingPct < 12.0) {
        health = 'danger';
      } else if (regime === 'shared_guardrail' && (args.maxProximity ?? 0) >= 0.95) {
        health = 'danger';
      }
    }
    if ((prior.severity === 'warn' || prior.severity === 'danger') && health === 'ok') {
      if (
        regime === 'windowed_pool' &&
        remainingPct !== null &&
        (remainingPct < 28.0 || (!isStale && projectedAtResetPct !== null && projectedAtResetPct < 10.0))
      ) {
        health = 'warn';
      } else if (regime === 'shared_guardrail' && (args.maxProximity ?? 0) >= 0.75) {
        health = 'warn';
      } else if (regime === 'rate_ceiling' && args.utilizationPct15m !== null && args.utilizationPct15m >= 75.0) {
        health = 'warn';
      }
    }
  }

  if (health === 'ok' && isStale) health = 'stale';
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
      b.regime !== 'unmetered' &&
      b.regime !== 'unknown' &&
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
      return (st.req >= 5 && rate >= 10) || (b.regime !== 'rate_ceiling' && rate >= 5);
    }) ?? null;
  const dangerEl = sortedEligible.find((b) => b.severity === 'danger') ?? null;
  const warnEl = sortedEligible.find((b) => b.severity === 'warn') ?? null;
  const hasStale = sortedEligible.some((b) => b.isStale || b.windowExpired) || staleSlots.length > 0;

  if (freshCap.length > 0) {
    const win = freshCap[0]!;
    const maxPct = win.capProximityPct!;
    const isBlocked = blocked !== null || win.health === 'blocked' || win.maxMetric5m?.state === 'blocked';
    const isExhausted =
      !isBlocked && (win.health === 'exhausted' || (win.regime === 'windowed_pool' && win.remainingPct === 0));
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
      popoverBuckets: orderedPop.slice(0, 6),
      hasStale,
      eligibleCount: Math.max(eligible.length, freshCap.length),
      totalBuckets,
    });
  }

  if (eligible.length === 0 && staleSlots.length === 0) {
    const topPools = [...nonHidden].sort(compareBucketsByRisk).slice(0, 6);
    const hasUnknown = nonHidden.some((b) => b.regime !== 'unmetered');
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

  const staleEl = sortedEligible.filter((b) => b.severity === 'stale');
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
  const fallbackWindow = worst.window || (worst.regime === 'shared_guardrail' ? '5m' : null);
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
    popoverBuckets: (atRisk.length > 0 ? atRisk : sortedEligible.length > 0 ? sortedEligible : staleSlots).slice(0, 6),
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
    if (b.regime === 'unmetered') unmeteredCount++;
    if (b.windowExpired) resetPassedCount++;

    if (b.remainingPct !== null && !b.windowExpired && b.regime !== 'unmetered') {
      if (lowest === null || b.remainingPct < (lowest.remainingPct ?? 101)) lowest = b;
    }
    if (b.regime !== 'unmetered' && b.maxMetric5m !== null && b.maxUsage5mPct !== null) {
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

/** Projects normalized Store `quota_buckets`, `models`, `quota_samples`, `usage`, and `agents` rows into a deterministic `QuotaSnapshot`. */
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
    const item: UsageRowInput = {
      ts_ms: ts,
      agent_id: strOf(r['agent_id']) || null,
      provider: strOf(r['provider']) || null,
      bucket_key: strOf(r['bucket_key']) || null,
      model: strOf(r['model']) || null,
      requests: nonNegNum(r['requests']),
      tokens_in: nonNegNum(r['tokens_in']),
      tokens_cached: nonNegNum(r['tokens_cached']),
      tokens_out: nonNegNum(r['tokens_out']),
      tokens_thought: nonNegNum(r['tokens_thought']),
      errors_429: nonNegNum(r['errors_429']),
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

  // Normalize quota_samples and index by bucket_key.
  const sampleRows: QuotaSampleInput[] = [];
  const samplesByBucket = new Map<string, QuotaSampleInput[]>();
  for (const raw of input.samples ?? []) {
    const r = unwrapRow(raw);
    const bucketKey = strOf(r['bucket_key']);
    const tsMs = posTimestamp(r['ts_ms']);
    if (!bucketKey || tsMs === null) continue;
    const sample: QuotaSampleInput = {
      bucket_key: bucketKey,
      ts_ms: tsMs,
      remaining_fraction: cleanUnitFraction(r['remaining_fraction']),
      remaining_units_est: nonNegNum(r['remaining_units_est']),
      reset_time_ms: posTimestamp(r['reset_time_ms']),
    };
    sampleRows.push(sample);
    let arr = samplesByBucket.get(bucketKey);
    if (!arr) samplesByBucket.set(bucketKey, (arr = []));
    arr.push(sample);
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
    const effectiveBucketKeys = rawEffKeys.map((k) => strOf(k)).filter(Boolean);
    const effSlotKey = effectiveBucketKeys.find((k) => k.startsWith('slot:'));
    const effNonSlotKey = effectiveBucketKeys.find((k) => !k.startsWith('slot:'));
    const explicitBucketKey = strOf(meta['bucket_key']) || strOf(r['bucket_key']) || effNonSlotKey || null;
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

  // Project quota_buckets rows.
  const rawBuckets: ProjectedBucket[] = [];
  const disabledBucketKeys = new Set<string>();
  const usage5mErrByBucket = new Map<string, { readonly req: number; readonly err: number }>();
  const nextHysteresis = Object.create(null) as Record<string, PriorBucketState>;
  const hasModelsCatalog = models.length > 0;

  const { buckets: effectiveInputBuckets, detailBySlot } = collectModelSlotsAndSynthesizeBuckets(
    input.buckets ?? [],
    input.models ?? [],
    nowMs,
  );

  for (const raw of effectiveInputBuckets) {
    const r = unwrapRow(raw);
    const bucketKey = strOf(r['bucket_key']);
    if (!bucketKey) continue;
    const metaRaw = parseJsonRecord(r['meta']);
    const guardrail = parseGuardrail(metaRaw['guardrail'] ?? r['guardrail']);
    const slotLookupId = guardrail?.slotId || (bucketKey.startsWith('slot:') ? bucketKey.slice(5) : '');
    const slotDetail = resolveBucketSlotDetail(metaRaw, guardrail, slotLookupId ? detailBySlot.get(slotLookupId) : undefined);
    const poolKind = resolvePoolKind(bucketKey, metaRaw, guardrail !== null, r['poolKind']);
    const regime = resolveQuotaRegime(r, metaRaw, guardrail !== null);
    const noLimit = regime === 'unmetered';
    const provider = strOf(r['provider']) || 'default';
    const explicitEnabled = boolOf(r['provider_enabled']) ?? boolOf(r['providerEnabled']);
    const providerEnabled = explicitEnabled !== false && !disabledProviders.has(provider.toLowerCase());
    const hidden = (boolOf(metaRaw['hidden']) ?? boolOf(r['hidden'])) === true;
    const sharingScope = resolveSharingScope(strOf(r['sharing_scope']), poolKind);
    const scopeCategory: 'per-user' | 'shared-slot' =
      poolKind === 'slot' || sharingScope === 'shared_pool' || regime === 'shared_guardrail'
        ? 'shared-slot'
        : 'per-user';
    const bucketId = strOf(r['bucket_id']) || bucketKey;
    const displayName = strOf(r['display_name']) || bucketId;
    const capacity = noLimit ? null : nonNegNum(r['capacity']);
    const capacityUnit = strOf(r['capacity_unit']);
    const window = noLimit && strOf(r['window']).toLowerCase() === 'no_limit' ? '' : strOf(r['window']);

    const staleRaw = finiteNum(metaRaw['staleAfterMs']) ?? finiteNum(r['staleAfterMs']);
    const staleAfterMs = staleRaw !== null && staleRaw > 0 ? Math.trunc(staleRaw) : DEFAULT_QUOTA_STALE_AFTER_MS;
    const updatedMs = posTimestamp(r['updated_ms']) ?? 0;
    const ageMs = updatedMs > 0 ? Math.max(0, nowMs - updatedMs) : null;
    const isStale = noLimit && updatedMs <= 0 ? false : updatedMs <= 0 || (ageMs !== null && ageMs > staleAfterMs);

    const resetTimeMs = noLimit ? null : posTimestamp(r['reset_time_ms']);
    const windowExpired = resetTimeMs !== null && resetTimeMs <= nowMs && updatedMs <= resetTimeMs;
    const resetInMs = resetTimeMs !== null && resetTimeMs > nowMs ? resetTimeMs - nowMs : null;

    const rawUnits = noLimit || windowExpired ? null : nonNegNum(r['remaining_units_est']);
    const explicitUsed = noLimit || windowExpired ? null : nonNegNum(r['used_units_est']);
    const explicitRem = noLimit ? null : cleanUnitFraction(r['remaining_fraction']);
    const derivedRem =
      noLimit || capacity === null || capacity <= 0
        ? null
        : rawUnits !== null
          ? Math.min(1, Math.max(0, rawUnits / capacity))
          : explicitUsed !== null
            ? Math.min(1, Math.max(0, 1 - explicitUsed / capacity))
            : null;
    const rawRem = explicitRem ?? derivedRem;
    const remainingFraction = windowExpired ? null : rawRem;
    const remainingPct = remainingFraction !== null ? round2(remainingFraction * 100) : null;
    const remainingUnitsEst =
      rawUnits ??
      (explicitUsed !== null && capacity !== null
        ? Math.max(0, Math.round(capacity - explicitUsed))
        : capacity !== null && remainingFraction !== null
          ? Math.round(capacity * remainingFraction)
          : null);

    const bucketSamples = samplesByBucket.get(bucketKey) ?? [];
    const sampleBurn = computeBurnPctPerHr1h(bucketSamples, nowMs);
    const storedBurn = nonNegNum(r['burn_pct_per_hr']);
    const burnPctPerHr =
      noLimit || windowExpired ? null : sampleBurn ?? (storedBurn !== null && storedBurn > 0 ? round2(storedBurn) : null);
    const etaHrs =
      remainingPct !== null && burnPctPerHr !== null && burnPctPerHr >= 0.5
        ? remainingPct / burnPctPerHr
        : null;
    const resetHrs = resetInMs !== null ? resetInMs / 3_600_000 : null;
    const projectedAtResetPct =
      remainingPct !== null && burnPctPerHr !== null && resetHrs !== null && etaHrs !== null
        ? round2(remainingPct - burnPctPerHr * resetHrs)
        : null;

    const circuitOpenUntilMs = posTimestamp(metaRaw['circuitOpenUntilMs']);
    const circuitActive = circuitOpenUntilMs !== null && circuitOpenUntilMs > nowMs;
    const circuitRemainingMs = circuitActive && circuitOpenUntilMs !== null ? circuitOpenUntilMs - nowMs : null;

    const rpmLimit = nonNegNum(metaRaw['rpmLimit']);
    const tpmLimit = nonNegNum(metaRaw['tpmLimit']);
    const utilizationPct15m = cleanPercent(metaRaw['utilizationPct15m']);
    const capacity429Pct1h = cleanPercent(metaRaw['capacity429Pct1h'] ?? r['capacity429Pct1h']);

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
    const trackedFlag = boolOf(metaRaw['errors429Tracked']) ?? boolOf(r['errors429Tracked']);
    const errors429Tracked = trackedFlag === true;
    let userQuota429Count1h: number | null = null;
    let userQuota429Pct1h: number | null = null;
    if (errors429Tracked) {
      const explicitCnt = cleanNonNegCount(metaRaw['userQuota429Count1h'] ?? r['userQuota429Count1h']);
      const explicitPct = cleanPercent(metaRaw['userQuota429Pct1h'] ?? r['userQuota429Pct1h']);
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
      regime,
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
      guardrail: slotUserKnown ? guardrail : null,
      rawMetrics5m,
      bucketSamples: samplesByBucket.get(bucketKey) ?? [],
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
    if (maxProximity === null && regime === 'shared_guardrail' && maxUsage5mPct !== null) {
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

    const rollupGroup = strOf(r['rollup_group']) || null;
    const rawDial = parseQuotaDialSignal(metaRaw['dial']);
    const dial = projectQuotaDialSignal(rawDial, {
      bucketKey,
      poolKind,
      updatedMs,
      staleAfterMs,
      window,
      nowMs,
    });
    const capProj = projectBucketCapProximity({
      regime,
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

    const meta: QuotaBucketMeta = {
      regime,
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
      ...(trackedFlag !== undefined ? { errors429Tracked } : {}),
      ...(guardrail ? { guardrail } : {}),
      ...(rawMetrics5m.length > 0 ? { metrics5m: rawMetrics5m } : {}),
      ...(rawDial ? { dial: rawDial } : {}),
    };

    const rawHealth = classifyBucketHealth({
      regime,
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

    // Human-readable, tabular-nums display strings (zero fake 0% or fake 0 429s).
    const usage5mText: string =
      regime === 'unmetered' ? 'Unmetered'
      : maxMetric5m !== null ? maxMetric5m.pctText
      : MISSING_VALUE;
    const usage5mDetailText: string =
      regime === 'unmetered'
        ? 'Unmetered'
        : maxMetric5m !== null
          ? `${maxMetric5m.label} · ${maxMetric5m.summaryText}`
          : hasStale5mOnly
            ? `Stale · no sample in last 5m`
            : windowExpired
              ? RESET_PASSED_LABEL
              : MISSING_VALUE;

    let remainingText: string = MISSING_VALUE;
    if (regime === 'unmetered') {
      remainingText = 'Unmetered';
    } else if (windowExpired) {
      remainingText = RESET_PASSED_LABEL;
    } else if (remainingPct !== null) {
      const unitPart =
        remainingUnitsEst !== null && capacity !== null && capacity > 0
          ? ` (${formatSI(remainingUnitsEst)}/${formatSI(capacity)}${capacityUnit ? ` ${capacityUnit}` : ''})`
          : '';
      remainingText = `${formatPct1(remainingPct)}${unitPart}`;
    } else if (regime === 'shared_guardrail' && maxMetric5m !== null) {
      remainingText = `${maxMetric5m.summaryText} · ${maxMetric5m.label}`;
    } else if (regime === 'shared_guardrail' && hasStale5mOnly) {
      remainingText = MISSING_VALUE;
    } else if (regime === 'rate_ceiling' && maxMetric5m !== null) {
      remainingText = `${maxMetric5m.summaryText}`;
    } else if (regime === 'rate_ceiling' && utilizationPct15m !== null) {
      remainingText = `${formatPct1(Math.max(0, 100 - utilizationPct15m))} headroom`;
    }

    const resetText =
      regime === 'unmetered' ? MISSING_VALUE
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
    } else if (maxMetric5m?.state === 'blocked') {
      guardrailText = `${maxMetric5m.summaryText} · ${maxMetric5m.label}`;
    } else if (poolOverloadIdle) {
      guardrailText = 'Pool errors (0% yours)';
    } else if (guardrail?.endpointOverloaded) {
      guardrailText = maxMetric5m
        ? `Pool overloaded · ${maxMetric5m.pctText} ${maxMetric5m.label}`
        : 'Pool overloaded';
    } else if (regime === 'shared_guardrail' && maxMetric5m !== null && maxMetric5m.pctOfLevel !== null) {
      const prefix =
        maxMetric5m.pctOfLevel >= USAGE_5M_DANGER_PCT ? 'Critical'
        : maxMetric5m.pctOfLevel >= USAGE_5M_WARN_PCT ? 'Approaching'
        : 'Normal';
      guardrailText = `${prefix} · ${maxMetric5m.pctText} ${maxMetric5m.label}`;
    } else if (regime === 'shared_guardrail' && hasStale5mOnly) {
      guardrailText = 'Stale · >5m old';
    } else if (rpmLimit !== null || tpmLimit !== null) {
      const lims: string[] = [];
      if (rpmLimit !== null) lims.push(`${formatSI(rpmLimit)} RPM`);
      if (tpmLimit !== null) lims.push(`${formatSI(tpmLimit)} TPM`);
      guardrailText = lims.join(' · ');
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
    } else if (regime === 'unmetered') {
      reasonParts.push('unmetered');
    }
    if (userQuota429Count1h !== null && userQuota429Count1h > 0) {
      reasonParts.push(`${formatNumber(userQuota429Count1h)} 429s (1h)`);
    }
    if (isStale && !windowExpired) reasonParts.push(`Stale · ${ageLabel}`);
    const reasonText = reasonParts.join(' · ') || freshnessText;

    const eligibleRegime = regime === 'windowed_pool' || regime === 'shared_guardrail' || regime === 'rate_ceiling';
    const topbarEligible = providerEnabled && !hidden && eligibleRegime && isActive;

    rawBuckets.push({
      bucketKey,
      bucketId,
      displayName,
      provider,
      surface: strOf(r['surface']),
      rollupGroup,
      providerEnabled,
      regime,
      poolKind,
      sharingScope,
      scopeCategory,
      scopeLabel: scopeLabelOf(poolKind, sharingScope, regime),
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
      b.regime === 'shared_guardrail' ||
      b.slotDetail != null ||
      b.scopeCategory === 'shared-slot',
  ).length;
  const availableFilters: QuotaScopeFilter[] = ['shared-slot', 'models'];

  return {
    nowMs,
    windowId,
    defaultModel,
    buckets,
    visibleBuckets,
    hiddenCount,
    idleCount,
    models,
    samples: sampleRows,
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
 * Returns true when at least one visible bucket represents a real shared slot or guardrail pool
 * (not merely a `poolKind: 'model'` bucket tagged `shared_pool`), so bare `?view=quota` lands on
 * the compact `Slots` tab only when slot/guardrail telemetry is actually present.
 */
export function hasSharedSlotDefault(snap: QuotaSnapshot): boolean {
  return snap.visibleBuckets.some(
    (b) =>
      b.poolKind === 'slot' ||
      b.regime === 'shared_guardrail' ||
      b.guardrail !== null ||
      b.slotDetail != null,
  );
}
