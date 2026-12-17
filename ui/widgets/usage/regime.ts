import {formatPtDateTime, formatPtTime, isSafeHttpUrl} from '@imp/components';

import type {
  GuardrailBoundsInfo,
  GuardrailDimId,
  GuardrailDimSummary,
  GuardrailFrequency24h,
  GuardrailPoint,
  GuardrailPointMetrics,
  GuardrailRateBounds,
  GuardrailSummary,
  GuardrailVerdict,
  SlotPoolIntervalId,
  SlotRollupItem,
  SlotTelemetryInfo,
  SlotTelemetryWindow,
  SlotTelemetryWindowId,
  SourceLinkItem,
  UsageSummaryEntityRow,
  WindowRateDimension,
  WindowRateSummary,
} from './types';

const WATCH_PROXIMITY_THRESHOLD = 0.7;

/** Short human-readable labels for each guardrail rate dimension. */
export const GUARDRAIL_DIM_SHORT: Record<GuardrailDimId, string> = {
  qps: 'QPS',
  input_tps: 'In TPS',
  output_tps: 'Out TPS',
};

/** Plain-English dimension labels and units for Layer 1 & Layer 2. */
export const GUARDRAIL_DIM_PLAIN: Record<
  GuardrailDimId,
  { label: string; shortLabel: string; unitLabel: string }
> = {
  qps: { label: 'Requests per second', shortLabel: 'Requests/s', unitLabel: 'req/s' },
  input_tps: { label: 'Input tokens per second', shortLabel: 'Input tok/s', unitLabel: 'in tok/s' },
  output_tps: { label: 'Output tokens per second', shortLabel: 'Output tok/s', unitLabel: 'out tok/s' },
};

/** Converts a positive finite fraction (e.g. 0.25) to a rounded percentage, or null when absent. */
export function resolveThresholdPct(frac: number | null | undefined): number | null {
  if (frac == null || !Number.isFinite(frac) || frac <= 0) return null;
  return Math.round(frac * 100);
}

/**
 * Returns the short pool-overload condition phrase (e.g. `pool errors ≥5%`), or `null` when
 * overload gating is disabled or no overload threshold/requirement is configured.
 */
export function formatOverloadGateClause(
  bounds:
    | {
        overloadErrorRateThreshold?: number | null;
        requireEndpointOverload?: boolean;
      }
    | null
    | undefined,
): string | null {
  if (!bounds || bounds.requireEndpointOverload === false) return null;
  const errGatePct = resolveThresholdPct(bounds.overloadErrorRateThreshold);
  if (errGatePct != null) return `pool errors ≥${errGatePct}%`;
  if (bounds.requireEndpointOverload === true) return 'the pool is overloaded';
  return null;
}

/** Returns true when a dimension's limit is governed by the minimum floor rather than pool share. */
export function isFloorGoverned(dim: GuardrailDimSummary, hasEndpoint: boolean): boolean {
  return (
    !hasEndpoint ||
    dim.nowTotal <= 0 ||
    resolveThresholdPct(dim.theta) == null ||
    dim.nowShareCap < dim.minFloor
  );
}

/** Formats whether the active limit comes from pool share or the minimum activity floor. */
export function formatLimitBasis(
  dim: GuardrailDimSummary,
  hasEndpoint: boolean,
  opts?: { totalLabel?: string; shareCapLabel?: string; floorLabel?: string },
): string {
  const thetaPct = resolveThresholdPct(dim.theta);
  const hasFloor = Number.isFinite(dim.minFloor) && dim.minFloor > 0;
  if (isFloorGoverned(dim, hasEndpoint)) {
    if (thetaPct == null) {
      return hasFloor ? 'Minimum floor' : 'No threshold configured';
    }
    if (!hasFloor) {
      return `${thetaPct}% of shared pool (awaiting pool total)`;
    }
    const shareNote =
      opts?.shareCapLabel && hasEndpoint && dim.nowTotal > 0
        ? `: ${opts.shareCapLabel}`
        : '';
    return `Minimum floor (higher than ${thetaPct}% of shared pool${shareNote})`;
  }
  const base = opts?.totalLabel
    ? `${thetaPct}% of shared pool (${opts.totalLabel} total)`
    : `${thetaPct}% of shared pool`;
  return opts?.floorLabel && hasFloor ? `${base} · above ${opts.floorLabel} min floor` : base;
}

/** Concise plain-English explanation of when guardrail throttling actually triggers. */
export function formatThrottleTriggerNote(
  bounds:
    | {
        windowSeconds?: number;
        minUserRequestsInWindow?: number;
        overloadErrorRateThreshold?: number | null;
        requireEndpointOverload?: boolean;
      }
    | null
    | undefined,
): string {
  if (!bounds) return 'Guardrail trigger threshold unavailable.';
  const winMins = Math.max(1, Math.round((bounds.windowSeconds || 300) / 60));
  const minReqs = Math.max(0, Math.round(bounds.minUserRequestsInWindow || 0));
  const reqClause = minReqs > 0 ? ` (with ≥${minReqs} reqs/${winMins}m)` : '';
  const gateClause = formatOverloadGateClause(bounds);
  if (gateClause == null) {
    return `Throttles if you exceed this${reqClause} over ${winMins}m.`;
  }
  return `Throttles only if you exceed this${reqClause} AND ${gateClause}.`;
}

/** Default OSS-neutral attribution note clarifying that slot agent lists exclude other pool users. */
export const DEFAULT_AGENT_SCOPE_NOTE =
  'Your local agents only — not other pool users; Pool Total counts all users';

/** Returns the provider-supplied agent attribution note, or an OSS-neutral fallback. */
export function resolveAgentScopeNote(slots: readonly SlotRollupItem[]): string {
  for (const s of slots) {
    const note = s.guardrailBounds?.agentScopeNote?.trim();
    if (note) return note;
  }
  return DEFAULT_AGENT_SCOPE_NOTE;
}

/** Canonical `% of Trigger Cap` tone scale (`<70%` green, `70-99%` amber, `>=100%` red). */
export function proximityTone(prox: number): 'ok' | 'warn' | 'bad' {
  if (prox >= 1) return 'bad';
  if (prox >= WATCH_PROXIMITY_THRESHOLD) return 'warn';
  return 'ok';
}

function slotHas24hUsage(s: SlotRollupItem): boolean {
  const w24 = s.slotTelemetry?.windows.w24h;
  const recent24h = s.recentAgents24h !== undefined ? s.recentAgents24h : s.activeAgents;
  return (
    s.mine24h.reqs > 0 ||
    s.mine24h.totalTokens > 0 ||
    (w24 != null && (w24.user.requests > 0 || w24.user.totalTokens > 0)) ||
    recent24h.length > 0
  );
}

/**
 * Resolves the active focused slot, defaulting directly to the first active,
 * 24h-used, or configured slot when `focusKey` is empty or unmatched.
 */
export function resolveFocusedSlot(
  slots: readonly SlotRollupItem[],
  focusKey: string,
): SlotRollupItem | null {
  if (!slots.length) return null;
  const key = focusKey.trim();
  if (key) {
    const exact = slots.find(
      (s) => s.slotId === key || s.endpoint === key || s.label === key,
    );
    if (exact) return exact;
  }
  const activeWithBounds = slots.find(
    (s) =>
      (s.activeAgentsNow !== undefined ? s.activeAgentsNow : s.activeAgents).length > 0 &&
      s.guardrailBounds != null,
  );
  if (activeWithBounds) return activeWithBounds;
  const used24hWithBounds = slots.find(
    (s) => slotHas24hUsage(s) && s.guardrailBounds != null,
  );
  if (used24hWithBounds) return used24hWithBounds;
  const withBounds = slots.find((s) => s.guardrailBounds != null);
  if (withBounds) return withBounds;
  const activeAny = slots.find(
    (s) =>
      (s.activeAgentsNow !== undefined ? s.activeAgentsNow : s.activeAgents).length > 0,
  );
  if (activeAny) return activeAny;
  return slots.find((s) => slotHas24hUsage(s)) ?? slots[0];
}

/** Canonical plain-English 4-state Danger Model label and tone across Shared Model Slots and Quota Pools. */
export function dangerStateInfo(summary: GuardrailSummary | null): {
  label: string;
  tone: 'ok' | 'warn' | 'bad' | 'info';
} {
  if (!summary) return { label: 'Local only', tone: 'info' };
  if (summary.verdict === 'TRIPPED') return { label: 'Throttled', tone: 'bad' };
  if (summary.verdict === 'SLOT OVERLOADED') {
    return {
      label: summary.liveProximity === 0 ? 'Pool errors (0% yours)' : 'Pool errors',
      tone: 'warn',
    };
  }
  if (summary.verdict === 'WATCH') return { label: 'Approaching limit', tone: 'warn' };
  return { label: 'Normal', tone: 'ok' };
}

export const SLOT_POOL_PALETTE = [
  'var(--imp-chart-1)',
  'var(--imp-chart-2)',
  'var(--imp-chart-3)',
  'var(--imp-chart-4)',
  'var(--imp-chart-5)',
  'var(--bad)',
] as const;

const DIM_META: Record<GuardrailDimId, {label: string; unit: string}> = {
  qps: {label: 'QPS', unit: 'QPS'},
  input_tps: {label: 'Input TPS', unit: 'tok/s'},
  output_tps: {label: 'Output TPS', unit: 'tok/s'},
};

/**
 * Strip raw CLI flags, paths, stack traces, or multi-line stderr blobs from provenance text.
 */
export function sanitizeStatusDetail(raw: string | null | undefined): string {
  const s = String(raw || '').trim();
  if (!s) return '';
  if (
    /(?:\bexited\s+-?\d+\b|exit[_ ]?code|stderr|traceback|not_authorized|sql\b.*failed|\/(?:[\w.-]+\/){3,})/i.test(
      s,
    ) ||
    s.includes('\n')
  ) {
    if (/not_authorized|permission|unauthorized|auth/i.test(s)) {
      return 'Central user telemetry requires authorization; showing local collector + endpoint telemetry.';
    }
    if (/timeout|timed out/i.test(s)) {
      return 'Central telemetry query timed out; showing local collector + endpoint telemetry.';
    }
    return 'Central user telemetry unavailable; showing local collector + endpoint telemetry.';
  }
  return s.length > 280 ? `${s.slice(0, 277)}…` : s;
}

/** Options controlling endpoint provenance handling when evaluating a guardrail point. */
export interface GuardrailDimEvalOptions {
  endpointSource?: string;
}

export function computeGuardrailDimPoint(
  pt: GuardrailPoint,
  bounds: GuardrailRateBounds,
  dim: GuardrailDimId,
  opts?: GuardrailDimEvalOptions,
): GuardrailPointMetrics {
  const winSec = Math.max(1, bounds.windowSeconds || 300);
  let mine = 0;
  let total = 0;
  let minFloor = 0;
  let theta = 0;
  let share = 0;

  if (dim === 'qps') {
    mine = Math.max(0, pt.mineQps);
    total = Math.max(0, pt.endpointQps);
    theta = Math.max(0, bounds.maxQpsShare);
    minFloor = Math.max(bounds.maxQps, bounds.minUserRequestsInWindow / winSec);
    share =
      pt.qpsShare > 0
        ? pt.qpsShare
        : total > 0
          ? mine / Math.max(total, mine)
          : 0;
  } else if (dim === 'input_tps') {
    mine = Math.max(0, pt.mineInputTps);
    total = Math.max(0, pt.endpointInputTps);
    theta = Math.max(0, bounds.maxInputTpsShare);
    minFloor = Math.max(0, bounds.maxInputTps);
    share =
      pt.inputTpsShare > 0
        ? pt.inputTpsShare
        : total > 0
          ? mine / Math.max(total, mine)
          : 0;
  } else {
    mine = Math.max(0, pt.mineOutputTps);
    total = Math.max(0, pt.endpointOutputTps);
    theta = Math.max(0, bounds.maxOutputTpsShare);
    minFloor = Math.max(0, bounds.maxOutputTps);
    share =
      pt.outputTpsShare > 0
        ? pt.outputTpsShare
        : total > 0
          ? mine / Math.max(total, mine)
          : 0;
  }

  const shareCap = total > 0 ? theta * Math.max(total, mine) : 0;
  const effectiveCeiling = Math.max(minFloor, shareCap);
  const dimFloor = dim === 'qps' ? bounds.maxQps : minFloor;
  const aboveFloor = pt.volumeFloorMet && mine > dimFloor;
  const aboveShare = total > 0 && share > theta;
  const overBoth = aboveFloor && aboveShare;
  const overloaded = Boolean(pt.endpointOverloaded);
  const tripped = overloaded && overBoth;
  const suppressRemoteHole = total <= 0 && opts?.endpointSource === 'remote';
  const proximity =
    suppressRemoteHole || effectiveCeiling <= 0 ? 0 : mine / effectiveCeiling;
  const gap = Math.max(0, effectiveCeiling - mine);

  return {
    tsMs: pt.tsMs,
    mine,
    total,
    minFloor,
    shareCap,
    effectiveCeiling,
    theta,
    share,
    overloaded,
    aboveFloor,
    aboveShare,
    overBoth,
    tripped,
    proximity,
    gap,
  };
}

export function computeFrequency24h(
  series: readonly GuardrailPoint[],
  bounds: GuardrailRateBounds,
  serverFreq?: GuardrailFrequency24h | null,
  endpointSource?: string,
): GuardrailFrequency24h {
  if (serverFreq && serverFreq.totalBuckets > 0) {
    return serverFreq;
  }
  let overloadedBuckets = 0;
  let aboveFloorBuckets = 0;
  let aboveShareBuckets = 0;
  let overBothDimBuckets = 0;
  let trippedBuckets = 0;
  const dimOpts = endpointSource ? {endpointSource} : undefined;

  for (const pt of series) {
    const q = computeGuardrailDimPoint(pt, bounds, 'qps', dimOpts);
    const i = computeGuardrailDimPoint(pt, bounds, 'input_tps', dimOpts);
    const o = computeGuardrailDimPoint(pt, bounds, 'output_tps', dimOpts);
    if (pt.endpointOverloaded) overloadedBuckets += 1;
    if (q.aboveFloor || i.aboveFloor || o.aboveFloor) aboveFloorBuckets += 1;
    if (q.aboveShare || i.aboveShare || o.aboveShare) aboveShareBuckets += 1;
    if (q.overBoth || i.overBoth || o.overBoth) overBothDimBuckets += 1;
    if (pt.wouldTrigger || q.tripped || i.tripped || o.tripped)
      trippedBuckets += 1;
  }

  return {
    overloadedBuckets,
    aboveFloorBuckets,
    aboveShareBuckets,
    overBothDimBuckets,
    trippedBuckets,
    totalBuckets: series.length,
  };
}

export function computeGuardrailSummary(
  gb: GuardrailBoundsInfo,
): GuardrailSummary {
  const bounds: GuardrailRateBounds = gb.bounds ?? {
    maxQps: 0,
    maxQpsShare: 0,
    maxInputTps: 0,
    maxInputTpsShare: 0,
    maxOutputTps: 0,
    maxOutputTpsShare: 0,
    minUserRequestsInWindow: 0,
    windowSeconds: 300,
    clampHours: null,
    overloadErrorRateThreshold: null,
  };
  const series = Array.isArray(gb.series24h) ? gb.series24h : [];
  const latestRaw =
    gb.latest ?? (series.length > 0 ? series[series.length - 1] : undefined);
  const dimOpts: GuardrailDimEvalOptions = {endpointSource: gb.endpointSource};
  const frequency = computeFrequency24h(
    series,
    bounds,
    gb.frequency24h,
    gb.endpointSource,
  );

  const dims = {} as Record<GuardrailDimId, GuardrailDimSummary>;
  const dimIds: GuardrailDimId[] = ['qps', 'input_tps', 'output_tps'];

  let liveProximity = 0;
  let liveDim: GuardrailDimId = 'qps';
  let peakProximity = 0;
  let peakDim: GuardrailDimId = 'qps';
  let peakGap = 0;
  let peakTsMs = 0;

  for (const dimId of dimIds) {
    const points = series.map((pt) =>
      computeGuardrailDimPoint(pt, bounds, dimId, dimOpts),
    );
    const latest = latestRaw
      ? (points.find((p) => p.tsMs === latestRaw.tsMs) ??
        computeGuardrailDimPoint(latestRaw, bounds, dimId, dimOpts))
      : points[points.length - 1];
    let dimPeakProx = -1;
    let dimPeakGap = 0;
    let dimPeakMine = 0;
    let dimPeakCap = 0;
    let dimPeakTs = 0;
    let aboveFloorCount = 0;
    let aboveShareCount = 0;
    let overBothCount = 0;
    let trippedCount = 0;

    for (const pm of points) {
      if (pm.aboveFloor) aboveFloorCount += 1;
      if (pm.aboveShare) aboveShareCount += 1;
      if (pm.overBoth) overBothCount += 1;
      if (pm.tripped) trippedCount += 1;
      if (pm.proximity > dimPeakProx) {
        dimPeakProx = pm.proximity;
        dimPeakGap = pm.gap;
        dimPeakMine = pm.mine;
        dimPeakCap = pm.effectiveCeiling;
        dimPeakTs = pm.tsMs;
      }
    }

    const effectivePeakProx = Math.max(0, dimPeakProx);
    const meta = DIM_META[dimId];
    const winSec = Math.max(1, bounds.windowSeconds || 300);
    const fallbackFloor =
      dimId === 'qps'
        ? Math.max(bounds.maxQps, bounds.minUserRequestsInWindow / winSec)
        : dimId === 'input_tps'
          ? bounds.maxInputTps
          : bounds.maxOutputTps;
    const fallbackTheta =
      dimId === 'qps'
        ? bounds.maxQpsShare
        : dimId === 'input_tps'
          ? bounds.maxInputTpsShare
          : bounds.maxOutputTpsShare;

    dims[dimId] = {
      id: dimId,
      label: meta.label,
      unit: meta.unit,
      theta: latest ? latest.theta : fallbackTheta,
      minFloor: latest ? latest.minFloor : fallbackFloor,
      nowVal: latest ? latest.mine : 0,
      nowTotal: latest ? latest.total : 0,
      nowShare: latest ? latest.share : 0,
      nowShareCap: latest ? latest.shareCap : 0,
      nowProximity: latest ? latest.proximity : 0,
      peakProximity: effectivePeakProx,
      peakGap: dimPeakGap,
      peakMine: dimPeakMine,
      peakCap: dimPeakCap,
      peakTsMs: dimPeakTs,
      aboveFloorCount,
      aboveShareCount,
      overBothCount,
      trippedCount,
      totalBuckets: points.length,
      points,
    };

    if (latest && latest.proximity >= liveProximity) {
      liveProximity = latest.proximity;
      liveDim = dimId;
    }
    if (effectivePeakProx >= peakProximity) {
      peakProximity = effectivePeakProx;
      peakDim = dimId;
      peakGap = dimPeakGap;
      peakTsMs = dimPeakTs;
    }
  }

  const latestTripped = Boolean(
    latestRaw &&
    (latestRaw.wouldTrigger ||
      computeGuardrailDimPoint(latestRaw, bounds, 'qps', dimOpts).tripped ||
      computeGuardrailDimPoint(latestRaw, bounds, 'input_tps', dimOpts).tripped ||
      computeGuardrailDimPoint(latestRaw, bounds, 'output_tps', dimOpts).tripped),
  );
  const latestOverloaded = Boolean(latestRaw?.endpointOverloaded);

  let verdict: GuardrailVerdict = 'CLEAR';
  let verdictTone: 'ok' | 'warn' | 'bad' = 'ok';
  if (latestTripped) {
    verdict = 'TRIPPED';
    verdictTone = 'bad';
  } else if (latestOverloaded) {
    verdict = 'SLOT OVERLOADED';
    verdictTone = 'warn';
  } else if (liveProximity >= WATCH_PROXIMITY_THRESHOLD) {
    verdict = 'WATCH';
    verdictTone = 'warn';
  }

  return {
    verdict,
    verdictTone,
    liveProximity,
    liveDim,
    peakProximity,
    peakDim,
    peakGap,
    peakTsMs,
    frequency,
    dims,
    sanitizedDetail: sanitizeStatusDetail(gb.statusDetail),
  };
}

function pickSlotTelemetryWindowForInterval(
  info: SlotTelemetryInfo,
  winId: SlotTelemetryWindowId,
): SlotTelemetryWindow {
  switch (winId) {
    case '1h':
      return info.windows.w1h;
    case '6h':
      return info.windows.w6h;
    case '24h':
      return info.windows.w24h;
    case '7d':
      return info.windows.w7d;
    case 'peak_hour':
      return info.windows.peakHour;
    default:
      return info.windows.w24h;
  }
}

export function sliceGuardrailPointsForWindow(
  pts: readonly GuardrailPointMetrics[],
  winId: SlotPoolIntervalId,
  slot: SlotRollupItem,
  summary: GuardrailSummary,
): {pts: readonly GuardrailPointMetrics[]; titlePrefix: string} {
  if (!pts.length) {
    return {
      pts,
      titlePrefix:
        winId === '7d'
          ? '24h (5m guardrail series)'
          : winId === 'peak_hour'
            ? 'Peak hour'
            : winId === '5m'
              ? '5m live'
              : winId,
    };
  }
  if (winId === '24h') return {pts, titlePrefix: '24h'};
  if (winId === '7d') return {pts, titlePrefix: '24h (5m guardrail series)'};

  const lastTs = pts[pts.length - 1].tsMs;
  if (winId === '5m') {
    const winMs = Math.max(
      60_000,
      (slot.guardrailBounds?.bounds?.windowSeconds || 300) * 1000,
    );
    const sliced = pts.filter((p) => p.tsMs >= lastTs - winMs);
    return {
      pts: sliced.length >= 1 ? sliced : pts.slice(-1),
      titlePrefix: '5m live',
    };
  }
  if (winId === '1h') {
    const sliced = pts.filter((p) => p.tsMs > lastTs - 3_600_000);
    return {
      pts: sliced.length >= 1 ? sliced : pts.slice(-1),
      titlePrefix: '1h',
    };
  }
  if (winId === '6h') {
    const sliced = pts.filter((p) => p.tsMs > lastTs - 6 * 3_600_000);
    return {
      pts: sliced.length >= 1 ? sliced : pts.slice(-1),
      titlePrefix: '6h',
    };
  }
  const peakEnd =
    slot.slotTelemetry?.windows.peakHour.tsMs &&
    slot.slotTelemetry.windows.peakHour.tsMs > 0
      ? slot.slotTelemetry.windows.peakHour.tsMs
      : summary.peakTsMs > 0
        ? summary.peakTsMs
        : lastTs;
  const sliced = pts.filter(
    (p) => p.tsMs > peakEnd - 3_600_000 && p.tsMs <= peakEnd,
  );
  return {
    pts: sliced.length >= 2 ? sliced : pts.slice(-Math.min(pts.length, 12)),
    titlePrefix: 'Peak hour',
  };
}

/** True 5-minute request and token totals derived strictly from 5m data (never 1h). */
export interface Live5mTotals {
  windowSeconds: number;
  sharePct: number;
  hasUser: boolean;
  userRequests: number;
  userTokensIn: number;
  userTokensCached: number | null;
  userCacheHitPct: number | null;
  /** Output tokens (includes thinking tokens when derived from guardrail output TPS). */
  userTokensOut: number;
  userTotalTokens: number;
  userErrors429: number | null;
  hasPoolReq: boolean;
  hasPoolIn: boolean;
  hasPoolOut: boolean;
  hasPoolTokens: boolean;
  poolRequests: number;
  poolTokensIn: number;
  poolTokensOut: number;
  poolTotalTokens: number;
  poolCacheHitPct: number | null;
  shareRequests: number;
  shareTokensIn: number;
  shareTokensOut: number;
  shareTotalTokens: number;
}

/**
 * Computes 5-minute request and token totals for a slot without falling back to `1h` data.
 * Prefers the latest 5m guardrail bucket (so totals match `QPS (5m)` / `In tok/s (5m)` /
 * `Out tok/s (5m)`), and falls back to store-aggregated `slot.mine5m` when no guardrail
 * bucket exists. Returns `null` when neither 5m source is available.
 */
export function computeLive5mTotals(slot: SlotRollupItem): Live5mTotals | null {
  const gb = slot.guardrailBounds;
  const latest = gb
    ? (gb.latest ?? gb.series24h[gb.series24h.length - 1] ?? null)
    : null;
  const m5 = slot.mine5m ?? null;
  const shareFrac =
    slot.slotTelemetry?.fairShareFraction ||
    gb?.bounds?.maxInputTpsShare ||
    gb?.bounds?.maxQpsShare ||
    0.25;
  const sharePct = Math.round(shareFrac * 100);

  if (gb && latest) {
    const winSec = Math.max(1, gb.bounds?.windowSeconds || 300);
    const hasGbUser = gb.userSource !== 'unavailable';
    let hasUser = false;
    let userRequests = 0;
    let userTokensIn = 0;
    let userTokensCached: number | null = null;
    let userCacheHitPct: number | null = null;
    let userTokensOut = 0;
    let userTotalTokens = 0;
    if (hasGbUser) {
      hasUser = true;
      userRequests =
        latest.mineRequests > 0
          ? latest.mineRequests
          : Math.round(Math.max(0, latest.mineQps) * winSec);
      userTokensIn = Math.round(Math.max(0, latest.mineInputTps) * winSec);
      if (latest.mineUncachedInputTps != null) {
        const uncached = Math.round(
          Math.max(0, latest.mineUncachedInputTps) * winSec,
        );
        userTokensCached = Math.max(0, userTokensIn - uncached);
        userCacheHitPct =
          userTokensIn > 0 ? (userTokensCached / userTokensIn) * 100 : null;
      }
      userTokensOut = Math.round(Math.max(0, latest.mineOutputTps) * winSec);
      userTotalTokens = userTokensIn + userTokensOut;
    } else if (m5) {
      hasUser = true;
      userRequests = m5.reqs;
      userTokensIn = m5.tokensIn;
      userTokensCached = m5.tokensCached;
      userCacheHitPct =
        m5.cacheHitPct ??
        (m5.tokensIn > 0 ? (m5.tokensCached / m5.tokensIn) * 100 : null);
      userTokensOut = m5.tokensOut + m5.tokensThought;
      userTotalTokens = m5.totalTokens;
    }

    const hasEndpoint = gb.endpointSource !== 'unavailable';
    const poolRequests = Math.round(Math.max(0, latest.endpointQps) * winSec);
    const poolTokensIn = Math.round(
      Math.max(0, latest.endpointInputTps) * winSec,
    );
    const poolTokensOut = Math.round(
      Math.max(0, latest.endpointOutputTps) * winSec,
    );
    const poolTotalTokens = poolTokensIn + poolTokensOut;
    const poolCacheHitPct =
      hasEndpoint &&
      latest.endpointUncachedInputTps != null &&
      poolTokensIn > 0
        ? (Math.max(
            0,
            poolTokensIn -
              Math.round(Math.max(0, latest.endpointUncachedInputTps) * winSec),
          ) /
            poolTokensIn) *
          100
        : null;

    return {
      windowSeconds: winSec,
      sharePct,
      hasUser,
      userRequests,
      userTokensIn,
      userTokensCached,
      userCacheHitPct,
      userTokensOut,
      userTotalTokens,
      userErrors429: m5 ? m5.errors429 : null,
      hasPoolReq: hasEndpoint && poolRequests > 0,
      hasPoolIn: hasEndpoint && poolTokensIn > 0,
      hasPoolOut: hasEndpoint && poolTokensOut > 0,
      hasPoolTokens: hasEndpoint && poolTotalTokens > 0,
      poolRequests,
      poolTokensIn,
      poolTokensOut,
      poolTotalTokens,
      poolCacheHitPct,
      shareRequests: Math.round(poolRequests * shareFrac),
      shareTokensIn: Math.round(poolTokensIn * shareFrac),
      shareTokensOut: Math.round(poolTokensOut * shareFrac),
      shareTotalTokens: Math.round(poolTotalTokens * shareFrac),
    };
  }

  if (m5) {
    return {
      windowSeconds: 300,
      sharePct,
      hasUser: true,
      userRequests: m5.reqs,
      userTokensIn: m5.tokensIn,
      userTokensCached: m5.tokensCached,
      userCacheHitPct:
        m5.cacheHitPct ??
        (m5.tokensIn > 0 ? (m5.tokensCached / m5.tokensIn) * 100 : null),
      userTokensOut: m5.tokensOut + m5.tokensThought,
      userTotalTokens: m5.totalTokens,
      userErrors429: m5.errors429,
      hasPoolReq: false,
      hasPoolIn: false,
      hasPoolOut: false,
      hasPoolTokens: false,
      poolRequests: 0,
      poolTokensIn: 0,
      poolTokensOut: 0,
      poolTotalTokens: 0,
      poolCacheHitPct: null,
      shareRequests: 0,
      shareTokensIn: 0,
      shareTokensOut: 0,
      shareTotalTokens: 0,
    };
  }

  return null;
}

/**
 * Computes window-aware rate metrics (QPS, Input tok/s, Output tok/s, % of threshold)
 * for `5m | 1h | 6h | 24h | 7d | peak_hour`.
 *
 * - `5m`: uses the live 5m guardrail snapshot (`summary.dims[dim].nowVal` / `nowTotal` / `nowProximity`).
 * - `1h` / `6h` / `24h` / `peak_hour`: averages the 5m guardrail series over the matching interval
 *   (falling back to `slotTelemetry.windows.peakHour` when `peak_hour` falls outside the 24h series).
 * - `7d`: derives average QPS / Input tok/s / Output tok/s over 7d from `slotTelemetry.windows.w7d`
 *   when available (so `7d` differs from `24h`), falling back to `24h` guardrail averages otherwise.
 */
export function computeWindowRateSummary(
  slot: SlotRollupItem,
  summary: GuardrailSummary,
  winId: SlotPoolIntervalId,
): WindowRateSummary {
  const gb = slot.guardrailBounds;
  const hasEndpoint = gb ? gb.endpointSource !== 'unavailable' : false;
  const winShort = winId === '5m' ? '5m' : winId === 'peak_hour' ? 'Pk 1h' : winId;
  const winLabel = winId === '5m' ? '5m live' : winId === 'peak_hour' ? 'Peak Hr' : winId;
  const suppressRemoteHole = gb?.endpointSource === 'remote';

  const makeDim = (
    id: GuardrailDimId,
    mine: number,
    total: number,
    d: GuardrailDimSummary,
  ): WindowRateDimension => {
    const theta = Number.isFinite(d.theta) && d.theta > 0 ? d.theta : 0;
    const minFloor = d.minFloor;
    const shareCap = total > 0 ? theta * Math.max(total, mine) : 0;
    const effCap = Math.max(minFloor, shareCap);
    const floorDriven = !hasEndpoint || total <= 0 || theta <= 0 || shareCap < minFloor;
    const zeroHole = suppressRemoteHole && total <= 0;
    const proximity = zeroHole || effCap <= 0 ? 0 : mine / effCap;
    return {
      id,
      unit: d.unit,
      theta,
      minFloor,
      mine,
      total,
      shareCap,
      effCap,
      proximity,
      floorDriven,
    };
  };

  if (winId === '5m') {
    const dims = {} as Record<GuardrailDimId, WindowRateDimension>;
    for (const id of ['qps', 'input_tps', 'output_tps'] as const) {
      const d = summary.dims[id];
      dims[id] = {
        id,
        unit: d.unit,
        theta: d.theta,
        minFloor: d.minFloor,
        mine: d.nowVal,
        total: d.nowTotal,
        shareCap: d.nowShareCap,
        effCap: Math.max(d.minFloor, d.nowShareCap),
        proximity: d.nowProximity,
        floorDriven: isFloorGoverned(d, hasEndpoint),
      };
    }
    return {
      winId,
      winShort,
      winLabel,
      dims,
      dominantDim: summary.liveDim,
      proximity: summary.liveProximity,
    };
  }

  // Derive rates from slotTelemetry window totals for 7d, or for peak_hour when peakEnd precedes the 24h series.
  const telInfo = slot.slotTelemetry;
  const series24hFirstTs =
    gb && gb.series24h.length > 0 ? gb.series24h[0].tsMs : Infinity;
  const peakOutside24h =
    winId === 'peak_hour' &&
    telInfo?.windows.peakHour.tsMs != null &&
    telInfo.windows.peakHour.tsMs > 0 &&
    telInfo.windows.peakHour.tsMs < series24hFirstTs;

  if ((winId === '7d' || peakOutside24h) && telInfo) {
    const telWin = pickSlotTelemetryWindowForInterval(
      telInfo,
      winId === 'peak_hour' ? 'peak_hour' : '7d',
    );
    const hrs = Math.max(1, telWin.totalHours ?? (winId === 'peak_hour' ? 1 : 168));
    const secs = hrs * 3600;
    const hasUser =
      telWin.userObservedHours != null
        ? telWin.userObservedHours > 0
        : telInfo.status !== 'unavailable' || telWin.user.requests > 0;
    const hasPoolReq =
      telWin.poolObservedHours != null
        ? telWin.poolObservedHours > 0
        : telInfo.status !== 'unavailable' || telWin.pool.requests > 0;
    const hasPoolIn =
      telWin.poolInObservedHours != null
        ? telWin.poolInObservedHours > 0
        : telInfo.status !== 'unavailable' || telWin.pool.tokensIn > 0;
    const hasPoolOut =
      telWin.poolOutObservedHours != null
        ? telWin.poolOutObservedHours > 0
        : telInfo.status !== 'unavailable' || telWin.pool.tokensOut > 0;
    const hasPoolThink =
      telWin.poolThinkObservedHours != null
        ? telWin.poolThinkObservedHours > 0
        : telInfo.status !== 'unavailable' || telWin.pool.tokensThought > 0;
    const userSecs =
      telWin.userObservedHours != null && telWin.userObservedHours > 0
        ? telWin.userObservedHours * 3600
        : secs;
    const poolReqSecs =
      telWin.poolObservedHours != null && telWin.poolObservedHours > 0
        ? telWin.poolObservedHours * 3600
        : secs;
    const poolInSecs =
      telWin.poolInObservedHours != null && telWin.poolInObservedHours > 0
        ? telWin.poolInObservedHours * 3600
        : secs;
    const poolOutSecs =
      telWin.poolOutObservedHours != null && telWin.poolOutObservedHours > 0
        ? telWin.poolOutObservedHours * 3600
        : secs;

    if (hasUser || hasPoolReq || hasPoolIn || (hasPoolOut && hasPoolThink)) {
      const dims: Record<GuardrailDimId, WindowRateDimension> = {
        qps: makeDim(
          'qps',
          hasUser ? telWin.user.requests / userSecs : 0,
          hasPoolReq ? telWin.pool.requests / poolReqSecs : 0,
          summary.dims.qps,
        ),
        input_tps: makeDim(
          'input_tps',
          hasUser ? telWin.user.tokensIn / userSecs : 0,
          hasPoolIn ? telWin.pool.tokensIn / poolInSecs : 0,
          summary.dims.input_tps,
        ),
        output_tps: makeDim(
          'output_tps',
          hasUser ? (telWin.user.tokensOut + telWin.user.tokensThought) / userSecs : 0,
          hasPoolOut && hasPoolThink
            ? (telWin.pool.tokensOut + telWin.pool.tokensThought) / poolOutSecs
            : 0,
          summary.dims.output_tps,
        ),
      };
      let dominantDim: GuardrailDimId = 'qps';
      let proximity = 0;
      for (const id of ['qps', 'input_tps', 'output_tps'] as const) {
        if (dims[id].proximity >= proximity) {
          proximity = dims[id].proximity;
          dominantDim = id;
        }
      }
      return {
        winId,
        winShort,
        winLabel,
        dims,
        dominantDim,
        proximity,
      };
    }
  }

  // For 1h / 6h / 24h / peak_hour (and 7d fallback without slotTelemetry), average the 5m guardrail points in that window.
  const dims = {} as Record<GuardrailDimId, WindowRateDimension>;
  let dominantDim: GuardrailDimId = 'qps';
  let proximity = 0;

  for (const id of ['qps', 'input_tps', 'output_tps'] as const) {
    const d = summary.dims[id];
    const sliced = sliceGuardrailPointsForWindow(d.points, winId, slot, summary);
    const pts = sliced.pts;
    if (pts.length > 0) {
      const mine = pts.reduce((acc, p) => acc + p.mine, 0) / pts.length;
      const total = pts.reduce((acc, p) => acc + p.total, 0) / pts.length;
      dims[id] = makeDim(id, mine, total, d);
    } else {
      dims[id] = makeDim(id, d.nowVal, d.nowTotal, d);
    }
    if (dims[id].proximity >= proximity) {
      proximity = dims[id].proximity;
      dominantDim = id;
    }
  }

  return {
    winId,
    winShort,
    winLabel,
    dims,
    dominantDim,
    proximity,
  };
}

export interface GuardrailFreshnessSummary {
  syncedMs: number | null;
  latestWindowMs: number | null;
  displayTsMs: number;
  staleAnchorMs: number;
  isStale: boolean;
  shownTsMs: number;
}

export function evaluateGuardrailFreshness(
  gbs: readonly GuardrailBoundsInfo[],
  refNowMs: number,
  staleThresholdMs = 15 * 60_000,
): GuardrailFreshnessSummary | null {
  const perSlotSynced: number[] = [];
  const perSlotWindow: number[] = [];
  const perSlotDisplay: number[] = [];
  const perSlotAnchor: number[] = [];
  for (const g of gbs) {
    const synced =
      g.updatedMs != null && Number.isFinite(g.updatedMs) && g.updatedMs > 0
        ? g.updatedMs
        : null;
    const lastPt =
      g.series24h.length > 0 ? g.series24h[g.series24h.length - 1].tsMs : 0;
    const rawWin = g.latest?.tsMs && g.latest.tsMs > 0 ? g.latest.tsMs : lastPt;
    const win = Number.isFinite(rawWin) && rawWin > 0 ? rawWin : null;
    const disp = synced ?? win;
    if (disp == null) continue;
    if (synced != null) perSlotSynced.push(synced);
    if (win != null) perSlotWindow.push(win);
    perSlotDisplay.push(disp);
    perSlotAnchor.push(
      synced != null && win != null ? Math.min(synced, win) : disp,
    );
  }
  if (!perSlotDisplay.length) return null;

  const syncedMs = perSlotSynced.length ? Math.max(...perSlotSynced) : null;
  const latestWindowMs = perSlotWindow.length
    ? Math.max(...perSlotWindow)
    : null;
  const displayTsMs = Math.max(...perSlotDisplay);
  const staleAnchorMs = Math.min(...perSlotAnchor);
  const staleAgeMs = Math.max(0, refNowMs - staleAnchorMs);
  const isStale = staleAgeMs > staleThresholdMs;
  const shownTsMs = isStale ? staleAnchorMs : displayTsMs;
  return {
    syncedMs,
    latestWindowMs,
    displayTsMs,
    staleAnchorMs,
    isStale,
    shownTsMs,
  };
}

function ptDayKey(tsMs: number): string {
  const full = formatPtDateTime(tsMs);
  const m = /^([A-Za-z]+\s+\d+)/.exec(full);
  return m ? m[1] : '';
}

/** Format an inclusive `[startMs, endMs]` time window in Pacific Time (`Mon D HH:MM–HH:MM PT` or `Mon D HH:MM–Mon D HH:MM PT`). */
export function formatPtWindowRange(
  startMs: number,
  endMs: number,
  durationLabel?: string,
): string {
  if (
    !Number.isFinite(startMs) ||
    !Number.isFinite(endMs) ||
    startMs <= 0 ||
    endMs <= 0
  ) {
    return durationLabel ? `(${durationLabel})` : '';
  }
  const s = Math.min(startMs, endMs);
  const e = Math.max(startMs, endMs);
  const startFull = formatPtDateTime(s).replace(/\s+PT$/, '');
  const sameDay = ptDayKey(s) !== '' && ptDayKey(s) === ptDayKey(e);
  const core = sameDay
    ? `${startFull}–${formatPtTime(e)}`
    : `${startFull}–${formatPtDateTime(e)}`;
  return durationLabel ? `${core} (${durationLabel})` : core;
}

/** Resolve the sampled `[startMs, endMs]` bounds for 24h guardrail telemetry. */
export function resolveGuardrailWindowBounds(
  gbs: readonly GuardrailBoundsInfo[],
  fallbackNowMs: number,
): {startMs: number; endMs: number; windowSeconds: number} {
  const windowSeconds =
    gbs.find((g) => g.bounds?.windowSeconds && g.bounds.windowSeconds > 0)
      ?.bounds?.windowSeconds ?? 300;
  let minTs = Infinity;
  let maxTs = -Infinity;
  let maxUpdated = 0;
  for (const gb of gbs) {
    if (gb.updatedMs != null && gb.updatedMs > maxUpdated) {
      maxUpdated = gb.updatedMs;
    }
    if (gb.latest?.tsMs && gb.latest.tsMs > maxTs) {
      maxTs = gb.latest.tsMs;
    }
    for (const pt of gb.series24h || []) {
      if (!Number.isFinite(pt.tsMs) || pt.tsMs <= 0) {
        continue;
      }
      if (pt.tsMs < minTs) {
        minTs = pt.tsMs;
      }
      if (pt.tsMs > maxTs) {
        maxTs = pt.tsMs;
      }
    }
  }
  if (Number.isFinite(minTs) && Number.isFinite(maxTs) && maxTs >= minTs) {
    const rawEndMs = maxTs + windowSeconds * 1000;
    const endMs = maxUpdated > 0 ? Math.min(rawEndMs, Math.max(maxTs, maxUpdated)) : rawEndMs;
    return {startMs: minTs, endMs, windowSeconds};
  }
  const endMs = maxUpdated > 0 ? maxUpdated : fallbackNowMs;
  return {startMs: Math.max(0, endMs - 86_400_000), endMs, windowSeconds};
}

const TELEMETRY_WINDOW_HOURS: Record<
  Exclude<SlotTelemetryWindowId, 'peak_hour'>,
  number
> = {
  '1h': 1,
  '6h': 6,
  '24h': 24,
  '7d': 168,
};

/** Resolve the exact `[startMs, endMs]` range represented by a Pool Telemetry window tab. */
export function resolveSlotTelemetryWindowBounds(
  infos: readonly SlotTelemetryInfo[],
  winId: SlotTelemetryWindowId,
  fallbackNowMs: number,
): {startMs: number; endMs: number; durLabel: string; mixedPeaks?: boolean} {
  const HOUR_MS = 3_600_000;
  let maxSeriesTs = -Infinity;
  let maxUpdated = 0;
  for (const info of infos) {
    if (info.updatedMs != null && info.updatedMs > maxUpdated) {
      maxUpdated = info.updatedMs;
    }
    for (const pt of info.series7d || []) {
      if (Number.isFinite(pt.tsMs) && pt.tsMs > maxSeriesTs) {
        maxSeriesTs = pt.tsMs;
      }
    }
  }
  // `slot_telemetry.rs` emits bucket-end timestamps covering `(ts_ms - HOUR_MS, ts_ms]`.
  const seriesEndMs =
    Number.isFinite(maxSeriesTs) && maxSeriesTs > 0
      ? maxSeriesTs
      : maxUpdated > 0
        ? maxUpdated
        : fallbackNowMs;
  if (winId === 'peak_hour') {
    const distinctPeaks = Array.from(
      new Set(
        infos
          .map((i) => i.windows.peakHour.tsMs)
          .filter((t): t is number => t != null && t > 0),
      ),
    );
    if (distinctPeaks.length === 1) {
      const peakTs = distinctPeaks[0];
      return {
        startMs: Math.max(0, peakTs - HOUR_MS),
        endMs: peakTs,
        durLabel: 'Peak 1h',
        mixedPeaks: false,
      };
    }
    if (distinctPeaks.length > 1) {
      return {
        startMs: Math.max(0, seriesEndMs - 168 * HOUR_MS),
        endMs: seriesEndMs,
        durLabel: 'Peak 1h',
        mixedPeaks: true,
      };
    }
  }
  const hrs = winId === 'peak_hour' ? 1 : (TELEMETRY_WINDOW_HOURS[winId] ?? 24);
  const durLabel = winId === 'peak_hour' ? 'Peak 1h' : winId;
  return {
    startMs: Math.max(0, seriesEndMs - hrs * HOUR_MS),
    endMs: seriesEndMs,
    durLabel,
  };
}

/** Deduplicate and sort `SourceLinkItem[]` so clickable `monitoring` dashboard URLs come first. */
export function prioritizeMonitoringLinks(
  links: readonly SourceLinkItem[],
  opts?: {monitoringOnly?: boolean; limit?: number; includeLocalPath?: boolean},
): SourceLinkItem[] {
  const seen = new Set<string>();
  const raw: SourceLinkItem[] = [];
  for (const l of links) {
    const hasHttp = Boolean(l.url && isSafeHttpUrl(l.url));
    const hasPath = Boolean(opts?.includeLocalPath && l.path && !l.url);
    if (!hasHttp && !hasPath) continue;
    if (opts?.monitoringOnly && l.kind !== 'monitoring') continue;
    const dedupeKey = hasHttp ? `url:${l.url}` : `path:${l.path}`;
    if (seen.has(dedupeKey)) continue;
    seen.add(dedupeKey);
    raw.push(l);
  }
  // Disambiguate identical labels from different slots/models using detail/surface context.
  const labelCounts = new Map<string, number>();
  for (const l of raw) {
    const lbl = l.label || l.url || l.path || '';
    labelCounts.set(lbl, (labelCounts.get(lbl) ?? 0) + 1);
  }
  const valid = raw.map((l) => {
    const lbl = l.label || l.url || l.path || '';
    if ((labelCounts.get(lbl) ?? 0) <= 1) return l;
    const tagMatch =
      /metric:req_model=([^·\s]+)/.exec(l.detail || '') ||
      /endpoint=([^·\s]+)/.exec(l.detail || '') ||
      /recipe_id~([^·\s]+)/.exec(l.detail || '');
    const suffix = tagMatch?.[1] || l.surface || '';
    if (!suffix || lbl.includes(suffix)) return l;
    return {...l, label: `${lbl} (${suffix})`};
  });
  valid.sort((a, b) => {
    const rank = (k: string): number =>
      k === 'monitoring' ? 0 : k === 'quota' ? 1 : k === 'api' ? 2 : 3;
    const kr = rank(a.kind) - rank(b.kind);
    if (kr !== 0) return kr;
    return (b.primary ? 1 : 0) - (a.primary ? 1 : 0);
  });
  return opts?.limit != null ? valid.slice(0, opts.limit) : valid;
}

const KNOWN_SOURCE_LABELS: Record<string, string> = {
  impromptu: 'Impromptu',
  gemini_cli: 'Gemini CLI',
  claude_code: 'Claude Code',
  codex: 'Codex CLI',
  collector_1m: 'Collector',
};

/** Formats an observed local client source key into a readable display label. */
export function formatSourceDisplayName(raw: string): string {
  const k = raw.trim().toLowerCase();
  if (!k) return 'Other';
  if (KNOWN_SOURCE_LABELS[k]) return KNOWN_SOURCE_LABELS[k];
  return k
    .split(/[_-]+/)
    .filter(Boolean)
    .map((part) => (part === 'cli' || part === 'ide' ? part.toUpperCase() : part[0].toUpperCase() + part.slice(1)))
    .join(' ');
}

/**
 * Merges `bySource` client rows strictly across the given `slots`.
 * When `perSource` is provided, any sibling local client keys not yet present on
 * these slots are appended with zero counts so client-name discovery stays
 * uniform across slots without misattributing global request totals to a
 * zero-traffic slot.
 */
export function mergeSlotSources(
  slots: readonly SlotRollupItem[],
  perSource?: Record<string, UsageSummaryEntityRow>,
): Array<UsageSummaryEntityRow & { label: string }> {
  const merged = new Map<string, UsageSummaryEntityRow>();
  for (const s of slots) {
    if (!s.bySource) continue;
    for (const [k, row] of Object.entries(s.bySource)) {
      const normKey = k.trim().toLowerCase() || 'unknown';
      const cur = merged.get(normKey);
      if (cur) {
        cur.requests += row.requests;
        cur.tokensIn += row.tokensIn;
        cur.uncachedInputTokens += row.uncachedInputTokens;
        cur.tokensCached += row.tokensCached;
        cur.tokensOut += row.tokensOut;
        cur.tokensThought += row.tokensThought;
        cur.totalTokens += row.totalTokens;
        cur.errors429 += row.errors429;
      } else {
        merged.set(normKey, { ...row, key: normKey });
      }
    }
  }
  if (perSource) {
    for (const k of Object.keys(perSource)) {
      const normKey = k.trim().toLowerCase() || 'unknown';
      if (!merged.has(normKey)) {
        merged.set(normKey, {
          key: normKey,
          requests: 0,
          rpm: 0,
          tokensIn: 0,
          uncachedInputTokens: 0,
          tokensCached: 0,
          tokensOut: 0,
          tokensThought: 0,
          totalTokens: 0,
          errors429: 0,
          latencyP50Ms: null,
          latencyP95Ms: null,
          latencyP99Ms: null,
          sharePct: 0,
        });
      }
    }
  }
  return Array.from(merged.values())
    .sort((a, b) => b.requests - a.requests || b.totalTokens - a.totalTokens || a.key.localeCompare(b.key))
    .map((r) => ({ ...r, label: formatSourceDisplayName(r.key) }));
}

/** Formats an explicit label explaining which local client sources are summed into "Yours". */
export function formatCombinedYoursLabel(
  slots: readonly SlotRollupItem[],
  perSource?: Record<string, UsageSummaryEntityRow>,
): string {
  const rows = mergeSlotSources(slots, perSource);
  const hasGlobal = Boolean(perSource && Object.keys(perSource).length > 0);
  const active = rows.filter((r) => r.requests > 0 || r.totalTokens > 0);
  const chosen = hasGlobal ? rows : active.length > 0 ? active : rows;
  if (!chosen.length) {
    return 'Yours (all local clients totaled)';
  }
  const labels = Array.from(new Set(chosen.map((r) => r.label)));
  return `Yours (${labels.slice(0, 4).join(' + ')} totaled)`;
}

/** Returns a concise human-readable backend endpoint identifier for a slot. */
export function shortEndpointName(slot: SlotRollupItem): string {
  const raw =
    slot.servingPathDisplay ||
    slot.endpointDisplay ||
    slot.guardrailBounds?.endpointDisplay ||
    slot.slotTelemetry?.servingPath ||
    slot.endpoint ||
    slot.guardrailBounds?.endpointKey ||
    '';
  const trimmed = raw.trim();
  if (!trimmed) return '';
  if (trimmed.includes('/') && !trimmed.includes(' · ')) {
    const last = trimmed.split('/').filter(Boolean).pop();
    return last || trimmed;
  }
  return trimmed;
}
