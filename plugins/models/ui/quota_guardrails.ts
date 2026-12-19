// Capability-driven Shared slots & Guardrails view panel: 5-metric multi-window slot cards,
// policy bounds/floors/ceilings table, enforcement badges, active blocks/cooldowns, transitions & telemetry health.

import { MISSING_VALUE, formatNumber, formatPercent, formatRelativeTime, formatSI } from '@imp/core/format';
import type { ImpBadge } from '@imp/components/badge';
import type { ImpButton } from '@imp/components/button';
import type { ImpMeter } from '@imp/components/meter';
import type { ImpTabs, TabsChangeDetail } from '@imp/components/tabs';
import {
  USAGE_5M_DANGER_PCT,
  USAGE_5M_WARN_PCT,
  type GuardrailEnforcementSummary,
  type GuardrailTransitionEvent,
  type ProjectedBucket,
  type ProjectedModel,
  type QuotaScopeFilter,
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
import type { UsageRowInput } from './quota_schema';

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
  readonly scope: QuotaScopeFilter;
  readonly window: QuotaWindowId;
  readonly readOnly: boolean;
  readonly onChangeWindow: (window: QuotaWindowId) => void;
  readonly onChangeScope: (scope: QuotaScopeFilter) => void;
  readonly onInspectPool: (bucketKey: string, focusModelId?: string | null, opener?: HTMLElement | null) => void;
  readonly onSetDefaultModel: (modelId: string) => void;
  readonly onViewAgents: (modelId: string) => void;
}

const SLOT_WIN_TABS = Object.freeze([
  { id: '5m', label: '5m' },
  { id: '1h', label: '1h' },
  { id: '6h', label: '6h' },
  { id: '24h', label: '24h' },
  { id: '7d', label: '7d' },
]);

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

function renderSlotCard(
  doc: Document,
  bucket: ProjectedBucket,
  evals: readonly SlotMetricEval[],
  enf: GuardrailEnforcementSummary,
  opts: RenderSlotGuardrailsOptions,
): HTMLElement {
  const card = el(doc, 'article', 'slot-card');
  card.dataset['bucketKey'] = bucket.bucketKey;
  card.dataset['enforcement'] = enf.state;
  if (enf.state === 'blocked' || enf.state === 'throttled') card.dataset['alert'] = 'danger';
  else if (enf.state === 'warn') card.dataset['alert'] = 'warn';

  const detail = bucket.slotDetail;
  const gr = bucket.guardrail;

  // Card header: title + enforcement/overload/freshness/source badges + Inspect button.
  const head = el(doc, 'div', 'slot-card-head');
  const titleWrap = el(doc, 'div', 'slot-card-title-wrap');
  const titleRow = el(doc, 'div', 'slot-card-title-row');
  const titleBtn = el(doc, 'button', 'slot-title-btn', bucket.displayName);
  titleBtn.type = 'button';
  titleBtn.addEventListener('click', () => opts.onInspectPool(bucket.bucketKey, null, titleBtn));
  titleRow.append(titleBtn, makeBadge(doc, enf.label, enf.tone, { dot: enf.tone !== 'neutral', title: enf.detail }));

  if (gr?.endpointOverloaded) {
    titleRow.append(
      makeBadge(
        doc,
        bucket.poolOverloadIdle ? 'Pool overloaded · 0% yours' : 'Pool overloaded',
        bucket.poolOverloadIdle ? 'neutral' : 'warn',
        { outline: bucket.poolOverloadIdle },
      ),
    );
  }
  if (bucket.isStale) {
    titleRow.append(makeBadge(doc, 'Stale', 'warn', { dot: true, title: bucket.freshnessText }));
  }
  if (enf.sourceStatus !== 'available') {
    titleRow.append(
      makeBadge(doc, enf.sourceLabel, enf.sourceTone, {
        outline: true,
        ...(detail?.statusDetail ? { title: detail.statusDetail } : {}),
      }),
    );
  }
  titleWrap.append(titleRow);

  const subParts: string[] = [];
  const ep = detail?.endpointDisplay || detail?.endpoint;
  if (ep && !bucket.displayName.includes(ep)) subParts.push(ep);
  if (enf.allowedLevelText !== MISSING_VALUE) subParts.push(`${enf.allowedLevelText} ceiling`);
  if (bucket.window) subParts.push(`${bucket.window} window`);
  if (gr?.clampHours != null && gr.clampHours > 0) {
    subParts.push(`${formatNumber(gr.clampHours, { maxDecimals: 1 })}h clamp`);
  }
  if (bucket.freshnessText && bucket.freshnessText !== MISSING_VALUE) subParts.push(bucket.freshnessText);
  if (subParts.length > 0) {
    titleWrap.append(el(doc, 'p', 'slot-card-sub', subParts.join(' · ')));
  }

  const inspectBtn = doc.createElement('imp-button') as ImpButton;
  inspectBtn.variant = 'outline';
  inspectBtn.size = 'sm';
  inspectBtn.setAttribute('data-part', 'inspect-btn');
  inspectBtn.dataset['bucketKey'] = bucket.bucketKey;
  inspectBtn.setAttribute('aria-label', `Inspect ${bucket.displayName}`);
  inspectBtn.textContent = 'Details';
  inspectBtn.addEventListener('click', () => opts.onInspectPool(bucket.bucketKey, null, inspectBtn));
  head.append(titleWrap, inspectBtn);
  card.append(head);

  // 5-metric utilization vs dynamic guardrail level rows.
  const metricsGrid = el(doc, 'div', 'slot-metrics');
  metricsGrid.setAttribute('role', 'list');
  metricsGrid.setAttribute('aria-label', `${bucket.displayName} metrics (${opts.window})`);
  for (const ev of evals) {
    const row = el(doc, 'div', 'slot-metric-row');
    row.setAttribute('role', 'listitem');
    row.dataset['metricKey'] = ev.key;
    row.dataset['metricState'] = ev.state;
    const tipParts = [ev.label];
    if (ev.rateText !== MISSING_VALUE) tipParts.push(`You / Pool: ${ev.rateText}`);
    if (ev.ceilingText !== MISSING_VALUE) {
      tipParts.push(`Allowed ceiling: ${ev.ceilingText}${ev.floorDominates ? ' (min floor active)' : ''}`);
    }
    row.title = tipParts.join(' · ');

    const lbl = el(doc, 'span', 'slot-metric-label', ev.shortLabel);
    const barCell = el(doc, 'div', 'slot-metric-bar');
    if (ev.pctOfLevel !== null) {
      const meter = doc.createElement('imp-meter') as ImpMeter;
      meter.min = 0;
      meter.max = 100;
      meter.value = Math.min(100, Math.max(0, ev.pctOfLevel));
      meter.warnAt = USAGE_5M_WARN_PCT;
      meter.dangerAt = USAGE_5M_DANGER_PCT;
      meter.label = `${bucket.displayName} ${ev.label}`;
      barCell.append(meter);
    } else {
      barCell.append(el(doc, 'span', 'slot-metric-empty'));
    }

    const shareVal = el(doc, 'span', 'slot-metric-share');
    if (ev.state === 'unavailable') {
      shareVal.textContent = MISSING_VALUE;
      shareVal.setAttribute('data-muted', '');
    } else if (ev.shareText !== MISSING_VALUE && ev.levelText !== MISSING_VALUE) {
      shareVal.textContent = `${ev.shareText} / ${ev.levelText}`;
    } else if (ev.shareText !== MISSING_VALUE) {
      shareVal.textContent = ev.shareText;
    } else if (ev.poolRate === null) {
      shareVal.textContent = MISSING_VALUE;
      shareVal.setAttribute('data-muted', '');
    } else {
      shareVal.textContent = ev.pctOfLevelText;
    }
    if (ev.tone === 'warn' || ev.tone === 'danger') shareVal.dataset['tone'] = ev.tone;

    const pctVal = el(doc, 'span', 'slot-metric-pct');
    if (ev.pctOfLevel !== null) {
      pctVal.textContent = ev.floorDominates ? `${ev.pctOfLevelText} · floor` : ev.pctOfLevelText;
      if (ev.tone === 'warn' || ev.tone === 'danger') pctVal.dataset['tone'] = ev.tone;
    } else {
      pctVal.textContent = MISSING_VALUE;
      pctVal.setAttribute('data-muted', '');
    }

    const rateVal = el(doc, 'span', 'slot-metric-rate', ev.rateText);
    if (ev.rateText === MISSING_VALUE) rateVal.setAttribute('data-muted', '');

    row.append(lbl, barCell, shareVal, pctVal, rateVal);
    metricsGrid.append(row);
  }
  card.append(metricsGrid);

  // Global slot utilization, headroom, reset/cooldown & source health strip.
  const winStats =
    detail?.windowsRich[
      opts.window === '5m' ? 'w5m' : opts.window === '1h' ? 'w1h' : opts.window === '6h' ? 'w6h' : opts.window === '7d' ? 'w7d' : 'w24h'
    ] ?? detail?.windowsRich.w1h;
  const cachePct = winStats?.poolCacheHitPct ?? gr?.health?.cacheHitPct ?? null;
  const ttftMs = winStats?.ttftP50Ms ?? detail?.windowsRich.w1h?.ttftP50Ms ?? gr?.health?.ttftP50Ms ?? null;
  const decodePct = winStats?.decodeUtilPct ?? detail?.windowsRich.w1h?.decodeUtilPct ?? gr?.health?.decodeUtilPct ?? null;
  const ovlPct =
    detail?.overloadErrorRate != null
      ? detail.overloadErrorRate * 100
      : bucket.capacity429Pct1h;

  const statsStrip = el(doc, 'div', 'slot-stats');
  const addStat = (k: string, v: string, tone?: QuotaTone): void => {
    const item = el(doc, 'span', 'slot-stat');
    item.append(el(doc, 'span', 'slot-stat-k', k));
    const val = el(doc, 'span', 'slot-stat-v', v);
    if (tone && tone !== 'neutral' && tone !== 'ok') val.dataset['tone'] = tone;
    item.append(val);
    statsStrip.append(item);
  };
  if (cachePct !== null) addStat('Cache', formatPercent(cachePct / 100, { maxDecimals: 1 }));
  if (ttftMs !== null) addStat('TTFT', `${formatNumber(Math.round(ttftMs))}ms`);
  if (decodePct !== null) {
    addStat('Decode', formatPercent(decodePct / 100, { maxDecimals: 1 }), decodePct >= 85 ? 'warn' : undefined);
  }
  if (ovlPct !== null) {
    addStat('Pool err', formatPercent(ovlPct / 100, { maxDecimals: 1 }), ovlPct >= 5 && !bucket.poolOverloadIdle ? 'warn' : undefined);
  }
  if (bucket.circuitRemainingMs !== null) {
    addStat('Block', formatShortDuration(bucket.circuitRemainingMs), 'danger');
  } else if (enf.maxCooldownRemainingMs !== null) {
    addStat('Cooldown', formatShortDuration(enf.maxCooldownRemainingMs), 'warn');
  } else if (bucket.resetInMs !== null) {
    addStat('Reset', formatShortDuration(bucket.resetInMs));
  }
  if (bucket.errors429Tracked && bucket.userQuota429Count1h !== null) {
    addStat('429 (1h)', formatNumber(bucket.userQuota429Count1h), bucket.userQuota429Count1h > 0 ? 'warn' : undefined);
  }
  if (statsStrip.childElementCount > 0) card.append(statsStrip);

  // Footer: member models (clickable + Set as Default) & active agent cross-link.
  if (bucket.models.length > 0 || bucket.activeAgentsCount > 0) {
    const foot = el(doc, 'div', 'slot-card-foot');
    const chips = el(doc, 'div', 'slot-model-chips');
    const sortedModels = rankSlotModels(bucket.models);
    const shown = sortedModels.slice(0, 3);
    for (const m of shown) {
      const chip = el(doc, 'button', 'slot-model-chip');
      chip.type = 'button';
      chip.dataset['modelId'] = m.id;
      if (m.isDefault) chip.dataset['default'] = '';
      if (m.inCooldown) chip.dataset['cooldown'] = '';
      const suffix = m.isDefault ? ' · default' : m.inCooldown ? ' · cooldown' : '';
      chip.textContent = `${m.displayName}${suffix}`;
      chip.title = `${m.id} — inspect or set default`;
      chip.addEventListener('click', () => opts.onInspectPool(bucket.bucketKey, m.id, chip));
      chips.append(chip);
    }
    if (sortedModels.length > shown.length) {
      const more = el(doc, 'button', 'slot-model-more', `+${formatNumber(sortedModels.length - shown.length)} more`);
      more.type = 'button';
      more.addEventListener('click', () => opts.onInspectPool(bucket.bucketKey, null, more));
      chips.append(more);
    }
    foot.append(chips);

    const actions = el(doc, 'div', 'slot-foot-actions');
    if (bucket.activeAgentsCount > 0) {
      const activeModel = sortedModels.find((m) => m.activeAgents > 0) ?? sortedModels[0];
      const agBtn = el(
        doc,
        'button',
        'slot-agents-link',
        `${formatNumber(bucket.activeAgentsCount)} active ${bucket.activeAgentsCount === 1 ? 'agent' : 'agents'}`,
      );
      agBtn.type = 'button';
      if (activeModel) {
        agBtn.dataset['modelId'] = activeModel.id;
        agBtn.addEventListener('click', () => opts.onViewAgents(activeModel.id));
      }
      actions.append(agBtn);
    }
    const candidate = !opts.readOnly ? sortedModels.find((m) => m.healthy && m.available && !m.isDefault) : undefined;
    const hasDefault = sortedModels.some((m) => m.isDefault);
    if (candidate && !hasDefault) {
      const setBtn = doc.createElement('imp-button') as ImpButton;
      setBtn.variant = 'ghost';
      setBtn.size = 'sm';
      setBtn.setAttribute('data-part', 'slot-set-default');
      setBtn.dataset['modelId'] = candidate.id;
      setBtn.textContent = 'Set as Default';
      setBtn.setAttribute('aria-label', `Set ${candidate.displayName} as default model`);
      setBtn.addEventListener('click', () => opts.onSetDefaultModel(candidate.id));
      actions.append(setBtn);
    }
    if (actions.childElementCount > 0) foot.append(actions);
    card.append(foot);
  }

  return card;
}

function rankSlotModels(models: readonly ProjectedModel[]): readonly ProjectedModel[] {
  return [...models].sort((a, b) => {
    if (a.isDefault !== b.isDefault) return a.isDefault ? -1 : 1;
    if (a.activeAgents !== b.activeAgents) return b.activeAgents - a.activeAgents;
    if (a.inConfig !== b.inConfig) return a.inConfig ? -1 : 1;
    if (a.inCooldown !== b.inCooldown) return a.inCooldown ? -1 : 1;
    return a.id.localeCompare(b.id);
  });
}

function formatFloorsSummary(bucket: ProjectedBucket): string {
  const pm = bucket.slotDetail?.bounds?.perMetric;
  const gr = bucket.guardrail;
  const q = pm?.qps?.minFloor ?? gr?.dims.qps.minFloor ?? 0;
  const i = pm?.input_tps?.minFloor ?? gr?.dims.input_tps.minFloor ?? 0;
  const o = pm?.output_tps?.minFloor ?? gr?.dims.output_tps.minFloor ?? 0;
  const parts: string[] = [];
  if (q > 0) parts.push(`QPS ≥ ${formatSI(q)}/s`);
  if (i > 0) parts.push(`In ≥ ${formatSI(i)}/s`);
  if (o > 0) parts.push(`Out ≥ ${formatSI(o)}/s`);
  return parts.join(' · ') || 'No min floor';
}

function formatGatesSummary(bucket: ProjectedBucket): string {
  const b = bucket.slotDetail?.bounds;
  const gr = bucket.guardrail;
  const parts: string[] = [];
  if (b?.windowSeconds) {
    parts.push(b.windowSeconds % 60 === 0 ? `${b.windowSeconds / 60}m` : `${b.windowSeconds}s`);
  } else if (bucket.window) {
    parts.push(bucket.window);
  }
  if (b?.minUserRequestsInWindow != null && b.minUserRequestsInWindow > 0) {
    const met = gr?.volumeFloorMet ? 'met' : 'below';
    parts.push(`≥${formatNumber(b.minUserRequestsInWindow)} req (${met})`);
  } else if (gr) {
    parts.push(gr.volumeFloorMet ? 'Vol floor met' : 'Below vol floor');
  }
  const reqOvl = b?.requireEndpointOverload ?? gr?.requireOverload ?? false;
  if (reqOvl) {
    const thr =
      b?.overloadErrorRateThreshold != null
        ? ` ≥${formatPercent(b.overloadErrorRateThreshold, { maxDecimals: 0 })}`
        : '';
    parts.push(`Overload${thr}`);
  } else if (gr) {
    parts.push('Always enforced');
  }
  const clamp = b?.clampHours ?? gr?.clampHours ?? null;
  if (clamp !== null && clamp > 0) {
    parts.push(`${formatNumber(clamp, { maxDecimals: 1 })}h clamp`);
  }
  return parts.join(' · ') || MISSING_VALUE;
}

function renderPolicySection(
  doc: Document,
  entries: ReadonlyArray<{
    readonly bucket: ProjectedBucket;
    readonly evals: readonly SlotMetricEval[];
    readonly enf: GuardrailEnforcementSummary;
  }>,
  opts: RenderSlotGuardrailsOptions,
): HTMLElement {
  const sec = el(doc, 'section', 'guardrail-policy');
  const head = el(doc, 'div', 'subsec-head');
  head.append(el(doc, 'h2', 'section-title', 'Guardrail policy & enforcement'));
  sec.append(head);

  const scroller = el(doc, 'div', 'policy-scroll');
  const table = el(doc, 'table', 'policy-table');
  table.setAttribute('aria-label', 'Shared-slot guardrail rules and enforcement status');
  const thead = doc.createElement('thead');
  const hr = doc.createElement('tr');
  for (const col of [
    'Slot',
    'Enforcement',
    'Level & floors',
    'Gates & clamp',
    opts.window === '5m' ? 'Peak (5m)' : `Top (${opts.window} avg)`,
    '24h windows',
    'Telemetry health',
    'Models & agents',
  ]) {
    const th = doc.createElement('th');
    th.scope = 'col';
    th.textContent = col;
    hr.append(th);
  }
  thead.append(hr);

  const tbody = doc.createElement('tbody');
  for (const { bucket, evals, enf } of entries) {
    const tr = doc.createElement('tr');
    tr.dataset['bucketKey'] = bucket.bucketKey;
    tr.dataset['enforcement'] = enf.state;
    const detail = bucket.slotDetail;

    // 1. Slot
    const tdSlot = doc.createElement('td');
    const sBtn = el(doc, 'button', 'slot-title-btn', bucket.displayName);
    sBtn.type = 'button';
    sBtn.addEventListener('click', () => opts.onInspectPool(bucket.bucketKey, null, sBtn));
    tdSlot.append(sBtn);
    const ep = detail?.endpointDisplay || detail?.endpoint;
    if (ep && !bucket.displayName.includes(ep)) {
      tdSlot.append(el(doc, 'div', 'policy-sub', ep));
    }

    // 2. Enforcement
    const tdEnf = doc.createElement('td');
    const enfRow = el(doc, 'div', 'policy-badges');
    enfRow.append(makeBadge(doc, enf.label, enf.tone, { dot: enf.tone !== 'neutral' }));
    if (bucket.guardrail?.endpointOverloaded) {
      enfRow.append(
        makeBadge(doc, 'Overloaded', bucket.poolOverloadIdle ? 'neutral' : 'warn', { outline: true }),
      );
    }
    tdEnf.append(enfRow);
    if (bucket.circuitRemainingMs !== null) {
      tdEnf.append(el(doc, 'div', 'policy-sub', `Block ${formatShortDuration(bucket.circuitRemainingMs)}`));
    } else if (enf.cooldownModelsCount > 0) {
      const cd = enf.maxCooldownRemainingMs !== null ? ` · ${formatShortDuration(enf.maxCooldownRemainingMs)}` : '';
      tdEnf.append(el(doc, 'div', 'policy-sub', `${formatNumber(enf.cooldownModelsCount)} cooldown${cd}`));
    }

    // 3. Level & floors
    const tdBounds = doc.createElement('td');
    const floorActive = evals.some((e) => e.floorDominates && (e.mineRate ?? 0) > 0);
    tdBounds.append(
      el(
        doc,
        'div',
        'policy-main',
        enf.allowedLevelText !== MISSING_VALUE
          ? `${enf.allowedLevelText} ceiling${floorActive ? ' · floor active' : ''}`
          : MISSING_VALUE,
      ),
      el(doc, 'div', 'policy-sub', formatFloorsSummary(bucket)),
    );

    // 4. Gates & clamp
    const tdGates = doc.createElement('td');
    tdGates.append(el(doc, 'div', 'policy-main', formatGatesSummary(bucket)));
    if (detail?.denyReasons && detail.denyReasons.length > 0) {
      tdGates.append(el(doc, 'div', 'policy-sub', detail.denyReasons.join(', ')));
    }

    // 5. Peak vs ceiling in active window
    const tdPeak = doc.createElement('td');
    const peak = pickPeakEval(evals);
    if (peak) {
      const pm = el(
        doc,
        'div',
        'policy-main',
        `${peak.shareText} / ${peak.levelText} (${peak.pctOfLevelText} of ceiling)`,
      );
      if (peak.tone === 'warn' || peak.tone === 'danger') pm.dataset['tone'] = peak.tone;
      tdPeak.append(pm, el(doc, 'div', 'policy-sub', `${peak.shortLabel} · ${peak.rateText}`));
    } else {
      const pm = el(doc, 'div', 'policy-main', MISSING_VALUE);
      pm.setAttribute('data-muted', '');
      tdPeak.append(pm);
    }

    // 6. 24h evaluation window counts & peak
    const td24 = doc.createElement('td');
    const fq = detail?.frequency24h;
    const pk = detail?.peak24h;
    if (fq) {
      td24.append(
        el(doc, 'div', 'policy-main', `${formatNumber(fq.trippedWindows)}/${formatNumber(fq.windowCount)} tripped`),
      );
      const sub24: string[] = [];
      if (fq.overloadedWindows > 0) sub24.push(`${formatNumber(fq.overloadedWindows)} overloaded`);
      if (fq.aboveFloorWindows > 0) sub24.push(`${formatNumber(fq.aboveFloorWindows)} above floor`);
      if (pk) {
        const maxSh = Math.max(pk.maxQpsShare ?? 0, pk.maxInputTpsShare ?? 0, pk.maxOutputTpsShare ?? 0);
        if (maxSh > 0) sub24.push(`peak ${formatPercent(maxSh, { maxDecimals: 1 })} share`);
      }
      td24.append(el(doc, 'div', 'policy-sub', sub24.join(' · ') || '0 overloaded'));
    } else {
      const m = el(doc, 'div', 'policy-main', MISSING_VALUE);
      m.setAttribute('data-muted', '');
      td24.append(m);
    }

    // 7. Telemetry & source health
    const tdHealth = doc.createElement('td');
    const hBadges = el(doc, 'div', 'policy-badges');
    hBadges.append(
      makeBadge(doc, enf.sourceLabel, enf.sourceTone, {
        dot: enf.sourceTone !== 'neutral',
        ...(detail?.statusDetail ? { title: detail.statusDetail } : {}),
      }),
    );
    if (bucket.isStale) {
      hBadges.append(makeBadge(doc, 'Stale', 'warn', { outline: true }));
    }
    tdHealth.append(hBadges);
    const hSub = [enf.sourceProvenance, bucket.freshnessText].filter((s) => s && s !== MISSING_VALUE).join(' · ');
    if (hSub) tdHealth.append(el(doc, 'div', 'policy-sub', hSub));
    if (detail?.statusDetail && enf.sourceStatus !== 'available') {
      tdHealth.title = detail.statusDetail;
    }

    // 8. Member models & active agents
    const tdModels = doc.createElement('td');
    const ranked = rankSlotModels(bucket.models);
    if (ranked.length > 0) {
      const mRow = el(doc, 'div', 'policy-models');
      const primary = ranked[0]!;
      const mBtn = el(
        doc,
        'button',
        'slot-model-chip',
        `${primary.displayName}${primary.isDefault ? ' · default' : ''}`,
      );
      mBtn.type = 'button';
      mBtn.dataset['modelId'] = primary.id;
      mBtn.addEventListener('click', () => opts.onInspectPool(bucket.bucketKey, primary.id, mBtn));
      mRow.append(mBtn);
      if (ranked.length > 1) {
        const cntBtn = el(doc, 'button', 'slot-model-more', `+${formatNumber(ranked.length - 1)}`);
        cntBtn.type = 'button';
        cntBtn.setAttribute('aria-label', `View all ${formatNumber(ranked.length)} models in ${bucket.displayName}`);
        cntBtn.addEventListener('click', () => opts.onInspectPool(bucket.bucketKey, null, cntBtn));
        mRow.append(cntBtn);
      }
      const hasDefault = ranked.some((m) => m.isDefault);
      const setTarget =
        !opts.readOnly && !hasDefault ? ranked.find((m) => m.healthy && m.available && !m.isDefault) : undefined;
      if (setTarget) {
        const defBtn = el(doc, 'button', 'policy-default-btn', 'Set as Default');
        defBtn.type = 'button';
        defBtn.dataset['modelId'] = setTarget.id;
        defBtn.setAttribute('aria-label', `Set ${setTarget.displayName} as default model`);
        defBtn.addEventListener('click', () => opts.onSetDefaultModel(setTarget.id));
        mRow.append(defBtn);
      }
      if (bucket.activeAgentsCount > 0) {
        const activeM = ranked.find((m) => m.activeAgents > 0) ?? primary;
        const agLink = el(
          doc,
          'button',
          'slot-agents-link',
          `${formatNumber(bucket.activeAgentsCount)} active`,
        );
        agLink.type = 'button';
        agLink.dataset['modelId'] = activeM.id;
        agLink.addEventListener('click', () => opts.onViewAgents(activeM.id));
        mRow.append(agLink);
      }
      tdModels.append(mRow);
    } else {
      const m = el(doc, 'span', 'policy-main', MISSING_VALUE);
      m.setAttribute('data-muted', '');
      tdModels.append(m);
    }

    tr.append(tdSlot, tdEnf, tdBounds, tdGates, tdPeak, td24, tdHealth, tdModels);
    tbody.append(tr);
  }

  table.append(thead, tbody);
  scroller.append(table);
  sec.append(scroller);
  return sec;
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

/** Renders the complete Shared slots & Guardrails workspace panel for `scope === 'shared-slot' | 'guardrails'`. */
export function renderSlotGuardrailsPanel(doc: Document, opts: RenderSlotGuardrailsOptions): HTMLElement {
  const wrap = el(doc, 'div', 'slot-guardrails-panel');
  wrap.dataset['mode'] = opts.scope;
  const slots = sortSharedSlotBuckets(opts.buckets);
  if (slots.length === 0) return wrap;

  const entries = slots.map((bucket) => {
    const evals = evaluateSlotMetrics(bucket, opts.window);
    const liveEvals = opts.window === '5m' ? evals : evaluateSlotMetrics(bucket, '5m');
    const enf = summarizeGuardrailEnforcement(bucket, liveEvals);
    return { bucket, evals, enf };
  });

  // Compact header bar: policy summary + instant 5m/1h/6h/24h/7d window tabs + quick Guardrails <-> Shared slots switch.
  const bar = el(doc, 'div', 'slot-panel-bar');
  const noteParts: string[] = [];
  const shares = [...new Set(entries.map((e) => e.enf.allowedLevelText).filter((s) => s !== MISSING_VALUE))];
  if (shares.length === 1) noteParts.push(`Dynamic ceiling: ${shares[0]} pool share`);
  else if (shares.length > 1) noteParts.push(`Dynamic ceilings: ${shares.join(' / ')}`);
  const allOverloadOnly = entries.every((e) => e.bucket.guardrail?.requireOverload !== false);
  if (allOverloadOnly && entries.some((e) => e.bucket.guardrail !== null)) {
    noteParts.push('enforced on pool overload');
  }
  const degraded = entries.find((e) => e.bucket.slotDetail?.statusDetail && e.enf.sourceStatus !== 'available');
  if (degraded?.bucket.slotDetail?.statusDetail) {
    noteParts.push(degraded.bucket.slotDetail.statusDetail);
  }
  bar.append(el(doc, 'p', 'slot-panel-note', noteParts.join(' · ') || 'Shared-slot utilization & guardrails'));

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
  bar.append(winTabs);
  wrap.append(bar);

  const transitions = collectGuardrailTransitions(slots, opts.snapshot.usage, opts.snapshot.nowMs, 8);
  if (opts.scope === 'guardrails') {
    wrap.append(
      renderPolicySection(doc, entries, opts),
      renderTransitionsSection(doc, transitions, opts),
    );
  }

  // 5-metric per-slot cards grid (shown on both Shared slots and Guardrails for full parity).
  const cardsSec = el(doc, 'section', 'slot-cards-section');
  const cardsHead = el(doc, 'div', 'subsec-head');
  cardsHead.append(
    el(
      doc,
      'h2',
      'section-title',
      `Shared slot pools · 5-metric utilization (${opts.window === '5m' ? '5m' : `${opts.window} avg`})`,
    ),
  );
  if (opts.scope === 'shared-slot') {
    const policyBtn = doc.createElement('imp-button') as ImpButton;
    policyBtn.variant = 'ghost';
    policyBtn.size = 'sm';
    policyBtn.setAttribute('data-part', 'open-guardrails-btn');
    policyBtn.textContent = 'Guardrail rules & blocks';
    policyBtn.addEventListener('click', () => opts.onChangeScope('guardrails'));
    cardsHead.append(policyBtn);
  }
  cardsSec.append(cardsHead);

  const grid = el(doc, 'div', 'slot-grid');
  for (const { bucket, evals, enf } of entries) {
    grid.append(renderSlotCard(doc, bucket, evals, enf, opts));
  }
  cardsSec.append(grid);
  wrap.append(cardsSec);

  if (opts.scope === 'shared-slot' && transitions.length > 0) {
    wrap.append(renderTransitionsSection(doc, transitions, opts));
  }

  return wrap;
}
