// Capability-driven Shared slots panel: compact 5-metric slot cards, window switcher,
// active blocks/cooldowns/transitions & slot-scope KPI helpers.

import { MISSING_VALUE, formatNumber, formatPercent, formatRelativeTime, formatSI } from '@imp/core/format';
import type { ImpBadge } from '@imp/components/badge';
import type { ImpTabs, TabsChangeDetail } from '@imp/components/tabs';
import {
  USAGE_5M_DANGER_PCT,
  USAGE_5M_WARN_PCT,
  type GuardrailEnforcementSummary,
  type GuardrailTransitionEvent,
  type ProjectedBucket,
  type QuotaSnapshot,
  type QuotaTone,
  type QuotaWindowId,
  type SlotMetricEval,
  type SlotSeries5mPoint,
  evaluateSlotMetrics,
  formatShortDuration,
  pointMaxRatio,
  summarizeGuardrailEnforcement,
} from './quota_model';
import { sortSharedSlotBuckets } from './quota_query';
import { WINDOW_MS, posTimestamp, type UsageRowInput } from './quota_schema';

/** Collects active blocks, model cooldowns, and recent guardrail transitions / 429 events across shared-slot buckets. */
export function collectGuardrailTransitions(
  buckets: readonly ProjectedBucket[],
  usage: readonly UsageRowInput[],
  nowMs: number,
  maxItems = 8,
): readonly GuardrailTransitionEvent[] {
  const events: GuardrailTransitionEvent[] = [];
  const modelToBucket = new Map<string, ProjectedBucket>();

  for (const b of buckets) {
    for (const m of b.models) {
      modelToBucket.set(m.id, b);
      if (m.inCooldown && m.cooldownRemainingMs !== null) {
        events.push({
          tsMs: nowMs,
          kind: 'cooldown',
          bucketKey: b.bucketKey,
          slotLabel: b.displayName,
          badge: 'Cooldown',
          summary: `${m.displayName} cooling down (${formatShortDuration(m.cooldownRemainingMs)} remaining)`,
          tone: 'warn',
        });
      }
    }
    if (b.circuitRemainingMs !== null) {
      events.push({
        tsMs: nowMs,
        kind: 'blocked',
        bucketKey: b.bucketKey,
        slotLabel: b.displayName,
        badge: 'Blocked',
        summary: `Circuit breaker open · ${formatShortDuration(b.circuitRemainingMs)} remaining`,
        tone: 'danger',
      });
    } else if (b.guardrail?.wouldTrigger) {
      const clamp = b.guardrail.clampHours;
      events.push({
        tsMs: b.guardrail.sampleTsMs ?? (b.updatedMs || nowMs),
        kind: 'throttled',
        bucketKey: b.bucketKey,
        slotLabel: b.displayName,
        badge: 'Throttled',
        summary: `Guardrail trigger active${clamp ? ` (${formatNumber(clamp, { maxDecimals: 1 })}h clamp)` : ''}`,
        tone: 'danger',
      });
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
        events.push({
          tsMs: lastTrip?.tsMs ?? (b.updatedMs || nowMs),
          kind: 'throttled',
          bucketKey: b.bucketKey,
          slotLabel: b.displayName,
          badge: 'Tripped (24h)',
          summary: `${formatNumber(totalTrips)} of ${formatNumber(detail.frequency24h?.windowCount ?? Math.max(totalTrips, detail.series5m.length))} 5m windows tripped`,
          tone: 'danger',
        });
      }
      if (peakPt) {
        events.push({
          tsMs: peakPt.tsMs,
          kind: 'near_ceiling',
          bucketKey: b.bucketKey,
          slotLabel: b.displayName,
          badge: 'Near ceiling',
          summary: `Reached ${peakPt.label} in trailing 24h`,
          tone: peakPt.pct >= USAGE_5M_DANGER_PCT ? 'danger' : 'warn',
        });
      }
      const totalOvl = Math.max(overloadCount, detail.frequency24h?.overloadedWindows ?? 0);
      const winTotal = detail.frequency24h?.windowCount ?? detail.series5m.length;
      if (totalOvl > 0) {
        const errTxt =
          detail.overloadErrorRate != null && detail.overloadErrorRate > 0
            ? ` · current err ${formatPercent(detail.overloadErrorRate, { maxDecimals: 1 })}`
            : '';
        events.push({
          tsMs: lastOverload?.tsMs ?? (b.updatedMs || nowMs),
          kind: 'overload',
          bucketKey: b.bucketKey,
          slotLabel: b.displayName,
          badge: 'Pool overload',
          summary: `${formatNumber(totalOvl)}${winTotal > 0 ? `/${formatNumber(winTotal)}` : ''} overloaded 5m windows (24h)${errTxt}`,
          tone: b.poolOverloadIdle ? 'neutral' : 'warn',
        });
      }
      const u429 = detail.windowsRich.w24h?.mineErrors429 ?? detail.windowsRich.w1h?.mineErrors429 ?? 0;
      if (u429 > 0) {
        let last429Ts = b.updatedMs || nowMs;
        for (const hp of detail.series1h) {
          if ((hp.mineErrors429 ?? 0) > 0) last429Ts = hp.tsMs;
        }
        events.push({
          tsMs: last429Ts,
          kind: 'quota_429',
          bucketKey: b.bucketKey,
          slotLabel: b.displayName,
          badge: '429',
          summary: `${formatNumber(Math.round(u429))} user 429s in trailing 24h`,
          tone: 'warn',
        });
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
    events.push({
      tsMs,
      kind: 'quota_429',
      bucketKey: bucket.bucketKey,
      slotLabel: bucket.displayName,
      badge: '429',
      summary: `${formatNumber(Math.round(count))} verified user-quota 429s (24h)`,
      tone: 'warn',
    });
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

export interface SlotScopeKpis {
  readonly statusLabel: string;
  readonly statusValue: string;
  readonly statusDetail: string;
  readonly statusTone: QuotaTone;
  readonly peakLabel: string;
  readonly peakValue: string;
  readonly peakDetail: string;
  readonly peakTone: QuotaTone;
  readonly peakBucketKey: string | null;
  readonly blocksLabel: string;
  readonly blocksValue: string;
  readonly blocksDetail: string;
  readonly blocksTone: QuotaTone;
  readonly healthLabel: string;
  readonly healthValue: string;
  readonly healthDetail: string;
  readonly healthTone: QuotaTone;
  readonly hasStale: boolean;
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
  const b = doc.createElement('imp-badge') as ImpBadge;
  b.setAttribute('size', 'sm');
  b.setAttribute('tone', tone);
  if (opts?.dot) b.setAttribute('dot', '');
  if (opts?.outline) b.setAttribute('variant', 'outline');
  if (opts?.title) b.title = opts.title;
  b.textContent = text;
  return b;
}

function el<K extends keyof HTMLElementTagNameMap>(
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

/** Computes contextual 4-card KPI strip telemetry for the Shared slots and Guardrails scopes. */
export function computeSlotScopeKpis(
  snapshot: QuotaSnapshot,
  rawSlots: readonly ProjectedBucket[],
  windowId: QuotaWindowId,
): SlotScopeKpis {
  const slots = sortSharedSlotBuckets(rawSlots);
  let blocked = 0;
  let throttled = 0;
  let warn = 0;
  let overloaded = 0;
  let cooldownModels = 0;
  let tripped24h = 0;
  let tracked429 = 0;
  let user429 = 0;
  let stale = 0;
  let partial = 0;
  let unavailable = 0;
  let maxAgeMs: number | null = null;
  let provenance = '';

  let bestPeak: { readonly bucket: ProjectedBucket; readonly metric: SlotMetricEval } | null = null;
  let errorCount = 0;
  let userUnknownCount = 0;
  let localUserFallbackCount = 0;
  let missingUserSourceCount = 0;
  let missingPoolSourceCount = 0;

  for (const b of slots) {
    const evals = evaluateSlotMetrics(b, windowId);
    const liveEvals = windowId === '5m' ? evals : evaluateSlotMetrics(b, '5m');
    // Live guardrail enforcement is always evaluated against trailing 5m policy windows, never diluted by 24h/7d averages.
    const enf = summarizeGuardrailEnforcement(b, liveEvals);
    if (enf.state === 'blocked') blocked += 1;
    else if (enf.state === 'throttled') throttled += 1;
    else if (enf.state === 'warn') warn += 1;
    if (b.guardrail?.endpointOverloaded) overloaded += 1;
    cooldownModels += enf.cooldownModelsCount;
    tripped24h += b.slotDetail?.frequency24h?.trippedWindows ?? b.slotDetail?.peak24h?.triggeredBuckets ?? 0;
    if (b.errors429Tracked && b.userQuota429Count1h !== null) {
      tracked429 += 1;
      user429 += b.userQuota429Count1h;
    }
    const slotStale = b.isStale || (b.hasStale5m && b.maxMetric5m === null);
    if (slotStale) stale += 1;
    if (enf.sourceStatus === 'partial') {
      partial += 1;
      const sd = b.slotDetail;
      if (sd && !sd.userSourceAvailable) missingUserSourceCount += 1;
      else if (sd && !sd.endpointSourceAvailable) missingPoolSourceCount += 1;
      else if (sd?.userSource?.toLowerCase() === 'local') localUserFallbackCount += 1;
    } else if (enf.sourceStatus === 'unavailable' || enf.sourceStatus === 'error') {
      unavailable += 1;
    }
    if (enf.sourceStatus === 'error') errorCount += 1;
    if (enf.label === 'Unavailable' || enf.label === 'Error') userUnknownCount += 1;
    if (b.ageMs !== null && (maxAgeMs === null || b.ageMs > maxAgeMs)) maxAgeMs = b.ageMs;
    if (!provenance && enf.sourceProvenance) provenance = enf.sourceProvenance;

    const peak = pickPeakEval(evals);
    if (peak && (!bestPeak || (peak.pctOfLevel ?? -1) > (bestPeak.metric.pctOfLevel ?? -1))) {
      bestPeak = { bucket: b, metric: peak };
    }
  }

  const total = slots.length;
  const activeAlerts = blocked + throttled + warn;
  const allUnverified = total > 0 && activeAlerts === 0 && (unavailable === total || userUnknownCount === total);
  const statusValue =
    total === 0
      ? MISSING_VALUE
      : blocked > 0
        ? `${formatNumber(blocked)} blocked`
        : throttled > 0
          ? `${formatNumber(throttled)} throttled`
          : warn > 0
            ? `${formatNumber(warn)} warning`
            : allUnverified
              ? errorCount === total
                ? 'Telemetry error'
                : 'Unavailable'
              : 'All clear';
  const statusParts = [`${formatNumber(total)} ${total === 1 ? 'slot' : 'slots'}`];
  if (blocked > 0 && throttled > 0) statusParts.push(`${formatNumber(throttled)} throttled`);
  if ((blocked > 0 || throttled > 0) && warn > 0) statusParts.push(`${formatNumber(warn)} warning`);
  if (overloaded > 0) statusParts.push(`${formatNumber(overloaded)} pool overloaded`);
  else if (allUnverified) statusParts.push('telemetry unavailable');
  else if (activeAlerts === 0 && total > 0) statusParts.push('within guardrails');
  const statusTone: QuotaTone =
    blocked > 0 || throttled > 0
      ? 'danger'
      : warn > 0
        ? 'warn'
        : total > 0 && !allUnverified
          ? 'ok'
          : 'neutral';

  const peakLabel =
    windowId === '5m' ? 'Peak vs ceiling (5m)' : `Top vs ceiling (${windowId} avg)`;
  const peakValue = bestPeak ? `${bestPeak.metric.pctOfLevelText} of ceiling` : MISSING_VALUE;
  const peakDetail = bestPeak
    ? `${bestPeak.bucket.displayName} · ${bestPeak.metric.label} (${bestPeak.metric.shareText} / ${bestPeak.metric.levelText} ceiling)`
    : unavailable === total && total > 0
      ? 'Telemetry unavailable'
      : `No ${windowId} rate reported`;
  const peakTone: QuotaTone = bestPeak ? bestPeak.metric.tone : 'neutral';

  const activeBlocks = blocked + throttled + cooldownModels;
  const blocksValue =
    activeBlocks > 0
      ? `${formatNumber(activeBlocks)} active`
      : tracked429 > 0
        ? formatNumber(user429)
        : total > 0
          ? '0 blocks'
          : MISSING_VALUE;
  const blocksParts: string[] = [];
  if (cooldownModels > 0) blocksParts.push(`${formatNumber(cooldownModels)} in cooldown`);
  if (tracked429 > 0) blocksParts.push(`${formatNumber(user429)} user 429s (1h)`);
  if (tripped24h > 0) blocksParts.push(`${formatNumber(tripped24h)} tripped (24h)`);
  if (blocksParts.length === 0) blocksParts.push('No active blocks or cooldowns');
  const blocksTone: QuotaTone =
    blocked > 0 || throttled > 0 ? 'danger' : cooldownModels > 0 || user429 > 0 || tripped24h > 0 ? 'warn' : 'neutral';

  // Never claim "4/4 fresh" while headline says "Unavailable" — only slots with fresh, available
  // telemetry count as fresh; when partial, state the concise reason up front so narrow viewports
  // still explain why full central telemetry is partial.
  const unavailableOrError = Math.min(total, unavailable);
  const freshCount = Math.max(0, total - Math.max(stale, unavailableOrError));
  const healthValue =
    total === 0
      ? MISSING_VALUE
      : unavailable === total
        ? 'Unavailable'
        : stale > 0
          ? `${formatNumber(stale)} stale`
          : partial > 0
            ? 'Partial'
            : 'Available';
  const healthParts: string[] = [];
  if (total > 0) {
    if (unavailable === total) {
      healthParts.push(`0/${formatNumber(total)} available`);
    } else if (partial > 0 && stale === 0) {
      const partialWhy =
        missingUserSourceCount > 0
          ? 'User telemetry missing'
          : missingPoolSourceCount > 0
            ? 'Pool telemetry missing'
            : localUserFallbackCount > 0
              ? 'Local user fallback'
              : 'Partial sources';
      healthParts.push(partialWhy, `${formatNumber(freshCount)}/${formatNumber(total)} fresh`);
    } else {
      healthParts.push(`${formatNumber(freshCount)}/${formatNumber(total)} fresh`);
    }
  }
  if (maxAgeMs !== null && maxAgeMs > 0) {
    healthParts.push(formatRelativeTime(snapshot.nowMs - maxAgeMs, { now: snapshot.nowMs }));
  }
  if (provenance) healthParts.push(provenance);
  const healthTone: QuotaTone =
    stale > 0 || partial > 0 ? 'warn' : unavailable === total || total === 0 ? 'neutral' : 'ok';

  return {
    statusLabel: 'Guardrail status',
    statusValue,
    statusDetail: statusParts.join(' · '),
    statusTone,
    peakLabel,
    peakValue,
    peakDetail,
    peakTone,
    peakBucketKey: bestPeak?.bucket.bucketKey ?? null,
    blocksLabel: 'Blocks & 429s',
    blocksValue,
    blocksDetail: blocksParts.join(' · '),
    blocksTone,
    healthLabel: 'Telemetry health',
    healthValue,
    healthDetail: healthParts.join(' · ') || 'Awaiting refresh',
    healthTone,
    hasStale: stale > 0,
  };
}

function formatCompactRate(v: number | null): string {
  if (v === null) return MISSING_VALUE;
  if (v === 0) return '0';
  if (v < 1) return formatNumber(v, { maxDecimals: 2 });
  if (v < 100) return formatNumber(v, { maxDecimals: 1 });
  return formatSI(v);
}

function renderCompactSlotCard(
  doc: Document,
  bucket: ProjectedBucket,
  evals: readonly SlotMetricEval[],
  enf: GuardrailEnforcementSummary,
  opts: RenderSlotGuardrailsOptions,
  limitingMetricKey: string | null,
): HTMLElement {
  const card = el(doc, 'article', 'slot-card');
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
  const head = el(doc, 'div', 'slot-compact-head');
  const titleBtn = el(doc, 'button', 'slot-title-btn', bucket.displayName);
  titleBtn.type = 'button';
  const ep = detail?.endpointDisplay || detail?.endpoint;
  const headTipParts = [bucket.displayName];
  if (ep && !bucket.displayName.includes(ep)) headTipParts.push(ep);
  if (enf.allowedLevelText !== MISSING_VALUE) headTipParts.push(`${enf.allowedLevelText} share threshold`);
  if (enf.detail) headTipParts.push(enf.detail);
  titleBtn.title = headTipParts.join(' · ');
  titleBtn.addEventListener('click', () => opts.onInspectPool(bucket.bucketKey, null, titleBtn));
  head.append(titleBtn);

  const headBadges = el(doc, 'div', 'slot-compact-badges');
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
    const age = el(doc, 'span', 'slot-compact-age', ageText);
    age.title = `Updated ${ageText}`;
    headBadges.append(age);
  }
  head.append(headBadges);
  card.append(head);

  // Ultra-dense 5-column metric table: Metric | Total | Thr | Mine | My %
  const table = el(doc, 'div', 'slot-compact-table');
  table.setAttribute('role', 'table');
  table.setAttribute('aria-label', `${bucket.displayName} metrics (${opts.window})`);

  const colHead = el(doc, 'div', 'slot-compact-cols');
  colHead.setAttribute('role', 'row');
  for (const [lbl, tip] of [
    ['Metric', 'Monitored throughput or rate metric'],
    ['Total', 'Total pool rate (req/s or tok/s)'],
    ['Thr', 'Per-user threshold: max(min floor, share × total); * = min floor active'],
    ['Mine', 'Your usage rate (req/s or tok/s)'],
    ['My %', 'Your usage as % of threshold'],
  ] as const) {
    const th = el(doc, 'span', 'slot-compact-th', lbl);
    th.setAttribute('role', 'columnheader');
    th.title = tip;
    colHead.append(th);
  }
  table.append(colHead);

  for (const ev of evals) {
    const row = el(doc, 'div', 'slot-metric-row');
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

    const lblCell = el(doc, 'span', 'slot-compact-lbl', ev.shortLabel);
    lblCell.setAttribute('role', 'cell');

    const totCell = el(doc, 'span', 'slot-compact-num', formatCompactRate(ev.poolRate));
    totCell.setAttribute('role', 'cell');
    if (ev.poolRate === null) totCell.setAttribute('data-muted', '');

    const thrText =
      ev.effectiveCeiling !== null
        ? `${formatCompactRate(ev.effectiveCeiling)}${ev.floorDominates ? '*' : ''}`
        : MISSING_VALUE;
    const thrCell = el(doc, 'span', 'slot-compact-num', thrText);
    thrCell.setAttribute('role', 'cell');
    if (ev.effectiveCeiling === null) thrCell.setAttribute('data-muted', '');

    const mineCell = el(doc, 'span', 'slot-compact-num', formatCompactRate(ev.mineRate));
    mineCell.setAttribute('role', 'cell');
    if (ev.mineRate === null) mineCell.setAttribute('data-muted', '');

    const pctCell = el(doc, 'span', 'slot-compact-pct', ev.pctOfLevel !== null ? ev.pctOfLevelText : MISSING_VALUE);
    pctCell.setAttribute('role', 'cell');
    if (ev.pctOfLevel === null) pctCell.setAttribute('data-muted', '');
    else if (ev.tone === 'warn' || ev.tone === 'danger') pctCell.dataset['tone'] = ev.tone;

    const bar = el(doc, 'span', 'slot-compact-bar');
    bar.setAttribute('aria-hidden', 'true');
    if (ev.pctOfLevel !== null && ev.pctOfLevel > 0) {
      bar.style.inlineSize = `${Math.min(100, Math.max(0, ev.pctOfLevel))}%`;
      bar.dataset['tone'] = ev.tone;
    }

    row.append(lblCell, totCell, thrCell, mineCell, pctCell, bar);
    table.append(row);
  }
  card.append(table);
  return card;
}

function renderTransitionsSection(
  doc: Document,
  events: readonly GuardrailTransitionEvent[],
  opts: RenderSlotGuardrailsOptions,
): HTMLElement {
  const sec = el(doc, 'section', 'guardrail-transitions');
  const head = el(doc, 'div', 'subsec-head');
  head.append(el(doc, 'h2', 'section-title', 'Active blocks & recent transitions'));
  if (events.length === 0) {
    head.append(el(doc, 'span', 'subsec-note', 'No active blocks, cooldowns, 429s, or trips in trailing 24h'));
    sec.append(head);
    return sec;
  }
  sec.append(head);
  const list = el(doc, 'div', 'transition-list');
  list.setAttribute('role', 'list');
  for (const ev of events) {
    const row = el(doc, 'div', 'transition-row');
    row.setAttribute('role', 'listitem');
    const item = el(doc, 'button', 'transition-item');
    item.type = 'button';
    item.dataset['kind'] = ev.kind;
    item.dataset['bucketKey'] = ev.bucketKey;
    item.append(
      makeBadge(doc, ev.badge, ev.tone, { dot: ev.tone !== 'neutral' }),
      el(doc, 'span', 'transition-slot', ev.slotLabel),
      el(doc, 'span', 'transition-summary', ev.summary),
      el(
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
    parts.push(
      `S\x01${bucket.bucketKey}\x01${bucket.displayName}\x01${bucket.isStale ? 1 : 0}\x01${ep}\x01${enf.state}\x01${enf.label}\x01${enf.detail}\x01${enf.allowedLevelText}\x01${enf.sourceLabel}\x01${peakSig}\x01${staleBadgeTitle}\x01${bucket.guardrail?.endpointOverloaded ? 1 : 0}\x01${bucket.poolOverloadIdle ? 1 : 0}\x01${ageText ? 1 : 0}`,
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

/** Renders the compact Shared slots panel for the Quota `Slots` tab. */
export function renderSlotGuardrailsPanel(doc: Document, opts: RenderSlotGuardrailsOptions): HTMLElement {
  const wrap = el(doc, 'div', 'slot-guardrails-panel');
  wrap.dataset['mode'] = 'shared-slot';
  wrap.dataset['compact'] = '';
  const slots = sortSharedSlotBuckets(opts.buckets);
  if (slots.length === 0) return wrap;

  const entries = slots.map((bucket) => {
    const evals = evaluateSlotMetrics(bucket, opts.window);
    const liveEvals = opts.window === '5m' ? evals : evaluateSlotMetrics(bucket, '5m');
    const enf = summarizeGuardrailEnforcement(bucket, liveEvals);
    return { bucket, evals, enf };
  });

  // Highlight the single tightest fresh (slot, metric) across all slots.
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

  // Compact header bar above the slot cards: window switcher + active data date/time range.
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

  const topBar = el(doc, 'div', 'slot-panel-bar');
  topBar.append(winTabs);
  const range = resolveSlotWindowRange(slots, opts.window);
  const rangeText = range ? formatSlotWindowRange(range.startMs, range.endMs) : null;
  if (rangeText) {
    const hasFloor = entries.some((e) => e.evals.some((ev) => ev.floorDominates));
    const rangeEl = el(doc, 'span', 'slot-window-range', rangeText.label);
    rangeEl.title = `${opts.window} data range: ${rangeText.title}${hasFloor ? ' · * = min floor active' : ''}`;
    rangeEl.setAttribute('aria-label', `${opts.window} data range: ${rangeText.title}`);
    topBar.append(rangeEl);
  }
  wrap.append(topBar);

  const grid = el(doc, 'div', 'slot-grid');
  grid.dataset['compact'] = '';
  for (const { bucket, evals, enf } of entries) {
    const limKey = limiting && limiting.bucketKey === bucket.bucketKey ? limiting.metricKey : null;
    grid.append(renderCompactSlotCard(doc, bucket, evals, enf, opts, limKey));
  }
  wrap.append(grid);

  const transitions = collectGuardrailTransitions(slots, opts.snapshot.usage, opts.snapshot.nowMs, 4);
  if (transitions.some((t) => t.kind === 'blocked' || t.kind === 'throttled' || t.kind === 'cooldown')) {
    wrap.append(renderTransitionsSection(doc, transitions, opts));
  }
  return wrap;
}
