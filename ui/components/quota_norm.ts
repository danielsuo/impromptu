/**
 * Shared capability-driven quota regime classification across Models and Usage surfaces.
 * Zero provider/model-slug hardcoding: determines UX strictly from telemetry capabilities.
 */

export type QuotaRegimeKind =
  | 'shared_guardrail'
  | 'windowed_pool'
  | 'rate_ceiling'
  | 'unmetered'
  | 'unknown';

/** Minimal guardrail metadata shape consumed by `resolveQuotaRegime`. */
export interface QuotaRegimeGuardrailLike {
  bounds?: unknown;
  series24h?: unknown[] | null;
  slotId?: string | null;
  latest?: unknown;
}

/** Minimal quota bucket shape consumed by `resolveQuotaRegime`. */
export interface QuotaRegimeBucketLike {
  window?: string | null;
  capacity?: number | null;
  capacityUnit?: string | null;
  noLimit?: boolean | null;
  remainingFraction?: number | null;
  remainingPct?: number | null;
  resetTimeMs?: number | null;
  burnPctPerHr?: number | null;
  rpmLimit?: number | null;
  tpmLimit?: number | null;
  aggregateCapacity429Pct?: number | null;
  guardrailBounds?: QuotaRegimeGuardrailLike | null;
}

/** Minimal catalog model shape consumed by `resolveQuotaRegime`. */
export interface QuotaRegimeModelLike {
  noLimit?: boolean | null;
  quotaPct?: number | null;
  rpmLimit?: number | null;
  tpmLimit?: number | null;
  aggregateCapacity429Pct?: number | null;
  metering?: string | null;
  slotFamily?: unknown;
  guardrailBounds?: QuotaRegimeGuardrailLike | null;
}

/** Classify a model/bucket telemetry payload into its capability-driven UX regime. */
export function resolveQuotaRegime(
  model: QuotaRegimeModelLike | null | undefined,
  bucket?: QuotaRegimeBucketLike | null | undefined,
  guardrailBounds?: QuotaRegimeGuardrailLike | null | undefined,
): QuotaRegimeKind {
  const gb = guardrailBounds ?? bucket?.guardrailBounds ?? model?.guardrailBounds ?? null;
  if (
    gb &&
    (gb.bounds != null ||
      (Array.isArray(gb.series24h) && gb.series24h.length > 0) ||
      Boolean(gb.slotId) ||
      gb.latest != null)
  ) {
    return 'shared_guardrail';
  }

  const cap = bucket?.capacity;
  const hasFiniteCap = typeof cap === 'number' && Number.isFinite(cap) && cap > 0;
  const winStr = String(bucket?.window || '');
  const capUnit = String(bucket?.capacityUnit || '');
  const isPerSecondOrMinute =
    /\b(1m|rpm|qps|tps|tpm|sec)\b/i.test(winStr) ||
    /\/(?:min|s|sec)|rpm|qps|tps|tpm/i.test(capUnit);
  const hasWindowedPoolSignals =
    (Boolean(bucket && !bucket.noLimit) &&
      (bucket?.remainingFraction != null ||
        bucket?.remainingPct != null ||
        bucket?.resetTimeMs != null ||
        bucket?.burnPctPerHr != null ||
        model?.quotaPct != null ||
        (/\b\d+[hdw]\b/i.test(winStr) && hasFiniteCap))) ||
    (!bucket && !model?.noLimit && model?.quotaPct != null);

  const agg429 = model?.aggregateCapacity429Pct ?? bucket?.aggregateCapacity429Pct;
  if (
    (isPerSecondOrMinute && (hasFiniteCap || agg429 != null)) ||
    (model?.rpmLimit ?? 0) > 0 ||
    (model?.tpmLimit ?? 0) > 0 ||
    (bucket?.rpmLimit ?? 0) > 0 ||
    (bucket?.tpmLimit ?? 0) > 0
  ) {
    return 'rate_ceiling';
  }
  if (hasWindowedPoolSignals && !isPerSecondOrMinute) {
    return 'windowed_pool';
  }
  if (model?.slotFamily) {
    return 'shared_guardrail';
  }
  if (!bucket?.noLimit && !model?.noLimit && hasFiniteCap) {
    return 'rate_ceiling';
  }
  if (
    !bucket?.noLimit &&
    !model?.noLimit &&
    typeof agg429 === 'number' &&
    agg429 > 0
  ) {
    return 'rate_ceiling';
  }
  const metering = String(model?.metering || '').trim().toUpperCase();
  const isCliUnmetered = capUnit.trim().toUpperCase() === 'CLI' && !hasFiniteCap;
  if (Boolean(bucket?.noLimit) || Boolean(model?.noLimit) || metering === 'NO_LIMIT' || isCliUnmetered) {
    return 'unmetered';
  }
  return 'unknown';
}
