import {
  createBadge,
  createButton,
  createStateCard,
  fmtProx,
  fmtRate,
  formatFreshnessAge,
  formatPtDateTime,
} from '@imp/components';

import {
  buildAgentVariantZone4,
  renderGuardrailLayer3Details,
  renderGuardrailView,
  renderRawTechnicalDetails,
  type GuardrailViewCallbacks,
} from './guardrail_view';
import {
  pickTelemetryWindow,
  renderSlotTelemetrySection,
  renderUnifiedSlotComparisonTable,
  type SlotTelemetryCallbacks,
} from './slot_telemetry_section';
import {
  computeGuardrailSummary,
  computeLive5mTotals,
  computeWindowRateSummary,
  dangerStateInfo,
  evaluateGuardrailFreshness,
  formatCombinedYoursLabel,
  formatOverloadGateClause,
  formatPtWindowRange,
  formatThrottleTriggerNote,
  GUARDRAIL_DIM_PLAIN,
  SLOT_POOL_PALETTE,
  proximityTone,
  resolveAgentScopeNote,
  resolveFocusedSlot,
  resolveGuardrailWindowBounds,
  resolveSlotTelemetryWindowBounds,
  resolveThresholdPct,
  sanitizeStatusDetail,
  shortEndpointName,
} from './regime';
import type {
  GuardrailSummary,
  SlotPoolIntervalId,
  QuotaHistoryPayload,
  SlotRollupItem,
  SlotTelemetryInfo,
  SlotTelemetryWindowId,
  SlotVariantRow,
  UsageExplorerState,
  UsageQuotaHostAdapter,
  UsageSummaryEntityRow,
} from './types';

const SLOT_POOL_STALE_MS = 45 * 60_000;

export interface SlotPoolViewCallbacks {
  onSelectSlot: (slotId: string) => void;
  onOpenGuardrail: (slotId: string) => void;
  onForceRefresh?: () => void;
  loading?: boolean;
  refreshing?: boolean;
  lastFetchedAtMs?: number;
  expandedFloorSlots?: ReadonlySet<string>;
  onToggleFloorExplainer?: (slotId: string) => void;
  comparisonOpen?: boolean;
  onToggleComparisonDrawer?: () => void;
  telemetryOpen?: boolean;
  onToggleTelemetryDrawer?: () => void;
  agentsOpen?: boolean;
  onToggleAgentsDrawer?: () => void;
  guardrail?: GuardrailViewCallbacks;
  telemetry?: SlotTelemetryCallbacks;
}

const TOP_WIN_TABS: ReadonlyArray<{ id: SlotPoolIntervalId; label: string }> = [
  { id: '5m', label: '5m live' },
  { id: '1h', label: '1h' },
  { id: '6h', label: '6h' },
  { id: '24h', label: '24h' },
  { id: '7d', label: '7d' },
  { id: 'peak_hour', label: 'Peak Hr' },
];

export function isSlotPool(slot: SlotRollupItem): boolean {
  const sid = slot.slotId.toLowerCase();
  const gsid = (slot.guardrailBounds?.slotId || '').toLowerCase();
  return (
    /(?:^|[-_])slot\d+(?:$|[-_])/i.test(sid) ||
    /(?:^|[-_])slot\d+(?:$|[-_])/i.test(gsid)
  );
}

function slotSortKey(slotId: string): [number, string] {
  const m = /(?:^|[-_])slot(\d+)/i.exec(slotId);
  return [m ? Number(m[1]) : 999, slotId];
}

/** Filters to numbered/pool-backed slots and sorts them in canonical slot order (`slot1..N`). */
export function selectSlotPools(
  slots: readonly SlotRollupItem[],
): SlotRollupItem[] {
  return slots.filter(isSlotPool).sort((a, b) => {
    const [na, sa] = slotSortKey(a.slotId);
    const [nb, sb] = slotSortKey(b.slotId);
    return na !== nb ? na - nb : sa.localeCompare(sb);
  });
}

/** Selects both slot pools and any other guardrail-backed slots in canonical display order. */
export function selectSlotPoolsAndGuardrails(
  slots: readonly SlotRollupItem[],
): SlotRollupItem[] {
  return slots
    .filter(
      (s) =>
        isSlotPool(s) || s.guardrailBounds != null || s.slotTelemetry != null,
    )
    .sort((a, b) => {
      const aSlotPool = isSlotPool(a) ? 0 : 1;
      const bSlotPool = isSlotPool(b) ? 0 : 1;
      if (aSlotPool !== bSlotPool) return aSlotPool - bSlotPool;
      const [na, sa] = slotSortKey(a.slotId);
      const [nb, sb] = slotSortKey(b.slotId);
      return na !== nb ? na - nb : sa.localeCompare(sb);
    });
}

function slotActiveAgentsNow(slot: SlotRollupItem): string[] {
  return slot.activeAgentsNow !== undefined ? slot.activeAgentsNow : slot.activeAgents;
}

function slotRecentAgents24h(slot: SlotRollupItem): string[] {
  return slot.recentAgents24h !== undefined ? slot.recentAgents24h : slot.activeAgents;
}

function slotUser24hTotals(slot: SlotRollupItem): {
  reqs: number;
  tokens: number;
  errs: number;
} {
  const w24 = slot.slotTelemetry?.windows.w24h;
  if (w24 && ((w24.userObservedHours ?? 0) > 0 || w24.user.requests > 0)) {
    return {
      reqs: w24.user.requests,
      tokens: w24.user.totalTokens,
      errs: w24.user.errors429,
    };
  }
  return {
    reqs: slot.mine24h.reqs,
    tokens: slot.mine24h.totalTokens,
    errs: slot.mine24h.errors429,
  };
}

function slotWindowUserTotals(
  slot: SlotRollupItem,
  winId: SlotPoolIntervalId,
): { reqs: number; winShort: string } {
  if (winId === '5m') {
    const live5m = computeLive5mTotals(slot);
    if (live5m && live5m.hasUser) {
      return { reqs: live5m.userRequests, winShort: '5m' };
    }
    return { reqs: slot.mine1h.reqs, winShort: '1h' };
  }
  if (winId === '1h') {
    const w1 = slot.slotTelemetry?.windows.w1h;
    if (w1 && ((w1.userObservedHours ?? 0) > 0 || w1.user.requests > 0)) {
      return { reqs: w1.user.requests, winShort: '1h' };
    }
    return { reqs: slot.mine1h.reqs, winShort: '1h' };
  }
  if (winId === '6h') {
    const w6 = slot.slotTelemetry?.windows.w6h;
    if (w6 && ((w6.userObservedHours ?? 0) > 0 || w6.user.requests > 0)) {
      return { reqs: w6.user.requests, winShort: '6h' };
    }
    return { reqs: slotUser24hTotals(slot).reqs, winShort: '24h' };
  }
  if (winId === '7d') {
    const w7 = slot.slotTelemetry?.windows.w7d;
    if (w7 && ((w7.userObservedHours ?? 0) > 0 || w7.user.requests > 0)) {
      return { reqs: w7.user.requests, winShort: '7d' };
    }
    return { reqs: slotUser24hTotals(slot).reqs, winShort: '24h' };
  }
  if (winId === 'peak_hour') {
    const wp = slot.slotTelemetry?.windows.peakHour;
    if (wp && ((wp.userObservedHours ?? 0) > 0 || wp.user.requests > 0)) {
      return { reqs: wp.user.requests, winShort: 'peak 1h' };
    }
    return { reqs: slotUser24hTotals(slot).reqs, winShort: '24h' };
  }
  return { reqs: slotUser24hTotals(slot).reqs, winShort: '24h' };
}

function formatSlotPoolAgentsLine(
  slot: SlotRollupItem,
  winId: SlotPoolIntervalId,
  host: UsageQuotaHostAdapter,
): string {
  const activeNow = slotActiveAgentsNow(slot);
  const recent24h = slotRecentAgents24h(slot);
  const wt = slotWindowUserTotals(slot, winId);
  const reqLabel =
    winId === '24h'
      ? `${host.fmtCompact(wt.reqs)} requests`
      : `${host.fmtCompact(wt.reqs)} reqs (${wt.winShort})`;
  return `${activeNow.length} of your agents active now · ${recent24h.length} in 24h · ${reqLabel}`;
}

function fmtCompactZero(v: number, host: UsageQuotaHostAdapter): string {
  if (!Number.isFinite(v)) return '—';
  if (v === 0) return '0';
  if (Math.abs(v) < 10) return Number.isInteger(v) ? String(v) : v.toFixed(1);
  return host.fmtCompact(v);
}

function appendDualGaugeBar(
  parent: HTMLElement,
  mineVal: number,
  poolVal: number,
  threshVal: number,
  tone: 'ok' | 'warn' | 'bad',
  hasPool: boolean,
): void {
  const denom = Math.max(threshVal * 1.25, hasPool ? poolVal : 0, mineVal, 1e-9);
  const track = document.createElement('div');
  track.className = 'slot-pool-gauge-track';
  track.dataset.slotPoolGaugeTrack = '1';
  if (hasPool && poolVal > 0) {
    const poolFill = document.createElement('div');
    poolFill.className = 'slot-pool-gauge-pool';
    poolFill.style.width = `${Math.min(100, Math.max(2, (poolVal / denom) * 100))}%`;
    track.appendChild(poolFill);
  }
  if (mineVal > 0) {
    const mineFill = document.createElement('div');
    mineFill.className = `slot-pool-gauge-mine is-${tone}`;
    mineFill.style.width = `${Math.min(100, Math.max(2, (mineVal / denom) * 100))}%`;
    track.appendChild(mineFill);
  }
  if (threshVal > 0) {
    const tick = document.createElement('div');
    tick.className = 'slot-pool-gauge-tick';
    tick.style.left = `${Math.min(99, Math.max(2, (threshVal / denom) * 100))}%`;
    track.appendChild(tick);
  }
  parent.appendChild(track);
}

function fmtPoolTotalShare(mine: number, total: number): string {
  if (!Number.isFinite(mine) || !Number.isFinite(total) || total <= 0) {
    return 'pool total unavailable';
  }
  if (mine <= 0) return '0% of pool total';
  const ratio = mine / total;
  return ratio * 100 < 0.1 ? '<0.1% of pool total' : `${fmtProx(ratio)} of pool total`;
}

interface MatrixRowSpec {
  id: string;
  label: string;
  yours: string;
  thresh: string;
  threshTag?: string;
  total: string;
  used: string;
  usedTip: string;
  tone: 'ok' | 'warn' | 'bad' | 'muted';
  title: string;
  bar?: { mine: number; pool: number; thresh: number; hasPool: boolean };
}

function resolveCombinedSources(
  payload: QuotaHistoryPayload,
): Record<string, UsageSummaryEntityRow> {
  return payload.perSource24h && Object.keys(payload.perSource24h).length > 0
    ? payload.perSource24h
    : payload.perSource;
}

function buildCompactSlotMatrix(
  slot: SlotRollupItem,
  summary: GuardrailSummary | null,
  winId: SlotPoolIntervalId,
  host: UsageQuotaHostAdapter,
  perSource?: Record<string, UsageSummaryEntityRow>,
): HTMLElement {
  const matrix = document.createElement('div');
  matrix.className = 'slot-pool-matrix';
  matrix.dataset.slotPoolMatrix = slot.slotId;

  const yoursTitle = formatCombinedYoursLabel([slot], perSource);
  const hdr = document.createElement('div');
  hdr.className = 'slot-pool-matrix-hdr';
  const gb = slot.guardrailBounds;
  const bounds = gb?.bounds;
  const requireOverload = bounds?.requireEndpointOverload !== false;
  const errGatePct = requireOverload ? resolveThresholdPct(bounds?.overloadErrorRateThreshold) : null;
  const gateClause = formatOverloadGateClause(bounds);
  const slotSharePct =
    resolveThresholdPct(bounds?.maxQpsShare) ??
    resolveThresholdPct(bounds?.maxInputTpsShare) ??
    resolveThresholdPct(bounds?.maxOutputTpsShare);
  const slotHasFloor = Boolean(
    bounds &&
      (bounds.maxQps > 0 ||
        bounds.maxInputTps > 0 ||
        bounds.maxOutputTps > 0 ||
        bounds.minUserRequestsInWindow > 0),
  );
  const allowanceDesc =
    slotSharePct != null && slotHasFloor
      ? `higher of ${slotSharePct}% pool share or minimum floor`
      : slotSharePct != null
        ? `${slotSharePct}% pool share`
        : slotHasFloor
          ? 'minimum activity floor'
          : 'configured guardrail threshold';
  const pctThrottleNote =
    gateClause != null
      ? ` 100% means you reached your limit; throttles only while ${gateClause}.`
      : bounds
        ? ' 100% means you reached your limit and throttling can trigger.'
        : '';
  const pctHdrTip = `Yours ÷ Limit — % of your threshold/limit, not % of Total pool.${pctThrottleNote}`;
  const limitGateHint = gateClause != null ? ' (overload gate on the 429 row)' : '';
  for (const [lbl, cls, tip] of [
    ['Metric', '', 'Metric rates and totals for the selected time window'],
    ['Yours', 'is-right', `${yoursTitle} — your account only, not other pool users`],
    [
      'Limit',
      'is-right',
      `Your threshold/limit: ${allowanceDesc}${limitGateHint}. ${formatThrottleTriggerNote(bounds)}`,
    ],
    ['Total', 'is-right', 'Shared pool total across all users (aggregate only)'],
    ['% of Limit', 'is-right slot-pool-m-hdr-pct', pctHdrTip],
  ] as const) {
    const sp = document.createElement('span');
    if (cls) sp.className = cls;
    sp.textContent = lbl;
    sp.title = tip;
    hdr.appendChild(sp);
  }
  matrix.appendChild(hdr);

  const hasEndpoint = gb ? gb.endpointSource !== 'unavailable' : false;
  const rows: MatrixRowSpec[] = [];
  const winShort = winId === 'peak_hour' ? 'Pk 1h' : winId;
  const rateWinShort = winShort;

  if (summary && gb) {
    const winRates = computeWindowRateSummary(slot, summary, winId);
    for (const [dimId, lbl] of [
      ['qps', `QPS (${rateWinShort})`],
      ['input_tps', `In tok/s (${rateWinShort})`],
      ['output_tps', `Out tok/s (${rateWinShort})`],
    ] as const) {
      const d = winRates.dims[dimId];
      const thetaPct = resolveThresholdPct(d.theta);
      const hasFloor = Number.isFinite(d.minFloor) && d.minFloor > 0;
      const hasCap = Number.isFinite(d.effCap) && d.effCap > 0;
      const tone = hasCap ? proximityTone(d.proximity) : 'muted';
      const basisTip = !hasCap
        ? 'no threshold configured'
        : d.floorDriven || thetaPct == null
          ? thetaPct != null
            ? `min floor — higher than ${thetaPct}% pool share`
            : 'min floor'
          : hasFloor
            ? `${thetaPct}% fair share of pool — above min floor ${fmtRate(d.minFloor, d.unit)}`
            : `${thetaPct}% fair share of pool`;
      const yoursStr = fmtRate(d.mine, d.unit);
      const threshStr = hasCap ? fmtRate(d.effCap, d.unit) : '—';
      const usedStr = hasCap ? fmtProx(d.proximity) : '—';
      const usedTip = !hasCap
        ? `${usedStr} (no limit configured)`
        : gb.endpointSource === 'remote' && d.total <= 0
          ? `${usedStr} (remote pool total is 0; proximity suppressed)`
          : `${usedStr} of your limit (${yoursStr} ÷ ${threshStr}; ${hasEndpoint ? fmtPoolTotalShare(d.mine, d.total) : 'pool total unavailable'})`;
      rows.push({
        id: dimId,
        label: lbl,
        yours: yoursStr,
        thresh: threshStr,
        threshTag: !hasCap ? undefined : d.floorDriven || thetaPct == null ? 'Floor' : `${thetaPct}%`,
        total: hasEndpoint ? fmtRate(d.total, d.unit) : '—',
        used: usedStr,
        usedTip,
        tone,
        title: `${lbl} · ${yoursTitle}: ${yoursStr} · Your limit: ${threshStr} (${basisTip}) · Pool total (all users): ${hasEndpoint ? fmtRate(d.total, d.unit) : '—'} · ${usedTip}`,
        bar: hasCap ? { mine: d.mine, pool: d.total, thresh: d.effCap, hasPool: hasEndpoint } : undefined,
      });
    }
  }

  const telInfo = slot.slotTelemetry;
  const telWin =
    winId !== '5m' && telInfo
      ? pickTelemetryWindow(telInfo, winId as SlotTelemetryWindowId)
      : null;
  const live5m = winId === '5m' ? computeLive5mTotals(slot) : null;
  if (winId === '5m') {
    if (live5m) {
      const uTok = live5m.userTotalTokens;
      const fsTok = live5m.shareTotalTokens;
      const pTok = live5m.poolTotalTokens;
      const hasRatio = live5m.hasUser && live5m.hasPoolTokens && fsTok > 0;
      const tokRatio = hasRatio ? uTok / fsTok : 0;
      const yoursStr = live5m.hasUser ? fmtCompactZero(uTok, host) : '—';
      const limitStr = live5m.hasPoolTokens ? fmtCompactZero(fsTok, host) : '—';
      const usedStr = hasRatio ? fmtProx(tokRatio) : '—';
      const usedTip = hasRatio
        ? `${usedStr} of ${live5m.sharePct}% pool-share limit (${yoursStr} ÷ ${limitStr}; ${fmtPoolTotalShare(uTok, pTok)}; reference only — throttling checks 5m rates)`
        : 'Limit percentage unavailable (missing 5m user or pool token total)';
      const cachedTip =
        live5m.userTokensCached != null ? ` · cached ${live5m.userTokensCached}` : '';
      rows.push({
        id: 'tokens',
        label: 'Tok (5m)',
        yours: yoursStr,
        thresh: limitStr,
        threshTag: live5m.hasPoolTokens ? `${live5m.sharePct}%` : undefined,
        total: live5m.hasPoolTokens ? fmtCompactZero(pTok, host) : '—',
        used: usedStr,
        usedTip,
        tone: hasRatio ? proximityTone(tokRatio) : 'muted',
        title: `Tokens (5m) · ${yoursTitle}: ${live5m.hasUser ? `${uTok} (in ${live5m.userTokensIn}${cachedTip} · out ${live5m.userTokensOut})` : '—'} · ${live5m.sharePct}% pool share (reference; throttling checks 5m rates): ${live5m.hasPoolTokens ? fsTok : '—'} · Pool total (all users): ${live5m.hasPoolTokens ? pTok : '—'} · ${usedTip}`,
        bar: hasRatio
          ? { mine: uTok, pool: pTok, thresh: fsTok, hasPool: true }
          : undefined,
      });
    } else {
      rows.push({
        id: 'tokens',
        label: 'Tok (5m)',
        yours: '—',
        thresh: '—',
        total: '—',
        used: '—',
        usedTip: 'Limit percentage unavailable (no 5-minute token totals recorded yet)',
        tone: 'muted',
        title: 'No 5-minute token totals recorded yet',
      });
    }
  } else if (telWin && telInfo) {
    const sharePct = Math.round((telInfo.fairShareFraction || 0.25) * 100);
    const hasUser =
      telWin.userObservedHours != null
        ? telWin.userObservedHours > 0
        : telInfo.status !== 'unavailable' || telWin.user.requests > 0;
    const hasPoolIn =
      telWin.poolInObservedHours != null
        ? telWin.poolInObservedHours > 0
        : telInfo.status !== 'unavailable' || telWin.pool.tokensIn > 0;
    const hasPoolOut =
      telWin.poolOutObservedHours != null
        ? telWin.poolOutObservedHours > 0
        : telInfo.status !== 'unavailable' || telWin.pool.tokensOut > 0;
    const hasPoolTotal = hasPoolIn && hasPoolOut;
    const uTok = telWin.user.totalTokens;
    const fsTok = telWin.fairShare.totalTokens;
    const pTok = telWin.pool.totalTokens;
    const hasRatio = hasUser && hasPoolTotal && fsTok > 0;
    const tokRatio = hasRatio ? uTok / fsTok : 0;
    const yoursStr = hasUser ? fmtCompactZero(uTok, host) : '—';
    const limitStr = hasPoolTotal ? fmtCompactZero(fsTok, host) : '—';
    const usedStr = hasRatio ? fmtProx(tokRatio) : '—';
    const usedTip = hasRatio
      ? `${usedStr} of ${sharePct}% pool-share limit (${yoursStr} ÷ ${limitStr}; ${fmtPoolTotalShare(uTok, pTok)}; reference only — throttling checks 5m rates)`
      : 'Limit percentage unavailable (missing user or pool token total)';
    rows.push({
      id: 'tokens',
      label: `Tok (${winShort})`,
      yours: yoursStr,
      thresh: limitStr,
      threshTag: hasPoolTotal ? `${sharePct}%` : undefined,
      total: hasPoolTotal ? fmtCompactZero(pTok, host) : '—',
      used: usedStr,
      usedTip,
      tone: hasRatio ? proximityTone(tokRatio) : 'muted',
      title: `Tokens (${winShort}) · ${yoursTitle}: ${hasUser ? uTok : '—'} (in ${telWin.user.tokensIn} · cached ${telWin.user.tokensCached} · out ${telWin.user.tokensOut}) · ${sharePct}% pool share (reference; throttling checks 5m rates): ${hasPoolTotal ? fsTok : '—'} · Pool total (all users): ${hasPoolTotal ? pTok : '—'} · ${usedTip}`,
      bar: hasRatio
        ? { mine: uTok, pool: pTok, thresh: fsTok, hasPool: true }
        : undefined,
    });
  } else {
    const local = winId === '1h' ? slot.mine1h : slot.mine24h;
    const lbl = winId === '1h' ? '1h' : '24h';
    rows.push({
      id: 'tokens',
      label: `Tok (${lbl})`,
      yours: fmtCompactZero(local.totalTokens, host),
      thresh: '—',
      total: '—',
      used: '—',
      usedTip: 'Limit percentage unavailable (local usage only; no shared pool limit data)',
      tone: 'muted',
      title: `Tokens (${lbl}) · ${yoursTitle}: ${local.totalTokens} (in ${local.tokensIn} · cached ${local.tokensCached} · out ${local.tokensOut})`,
    });
  }

  const latestPt = gb ? (gb.latest ?? gb.series24h[gb.series24h.length - 1] ?? null) : null;
  const hasPoolDen = Boolean(
    telWin &&
      telInfo &&
      (telWin.poolDeniedObservedHours != null
        ? telWin.poolDeniedObservedHours > 0
        : telInfo.status !== 'unavailable' || telWin.pool.denied429 > 0),
  );
  const hasUserErr = Boolean(
    telWin &&
      telInfo &&
      (telWin.userObservedHours != null
        ? telWin.userObservedHours > 0
        : telInfo.status !== 'unavailable' || telWin.user.errors429 > 0),
  );
  const user429: number | null =
    winId === '5m'
      ? (slot.mine5m != null ? slot.mine5m.errors429 : null)
      : telWin && hasUserErr
        ? telWin.user.errors429
        : winId === '1h'
          ? slot.mine1h.errors429
          : slot.mine24h.errors429;
  const user429Count = user429 ?? 0;
  const poolErrPctStr =
    hasEndpoint && latestPt
      ? `${latestPt.overloadErrorPct.toFixed(latestPt.overloadErrorPct >= 10 || latestPt.overloadErrorPct === 0 ? 0 : 1)}%`
      : '';
  const poolErrStr =
    winId !== '5m' && telWin && hasPoolDen
      ? `${fmtCompactZero(telWin.pool.denied429, host)}${poolErrPctStr ? ` · ${poolErrPctStr}` : ''}`
      : hasEndpoint && latestPt
        ? `${latestPt.overloadErrorPct.toFixed(1)}%`
        : '—';
  const errThreshStr = errGatePct != null ? `${errGatePct}% ovl` : '—';
  const errGateTip = !requireOverload
    ? 'Overload gate: not required'
    : errGatePct != null
      ? `Overload gate (required to trigger throttling): ${errThreshStr}`
      : gateClause != null
        ? 'Overload gate: required (threshold not reported)'
        : 'Overload gate: not configured';
  const ovlActive = Boolean(latestPt?.endpointOverloaded);
  const errTone: 'ok' | 'warn' | 'bad' =
    ovlActive && user429Count > 0
      ? 'bad'
      : ovlActive || user429Count > 0
        ? 'warn'
        : 'ok';
  const errStatusLabel = ovlActive
    ? user429Count > 0
      ? `Ovl · ${fmtCompactZero(user429Count, host)}`
      : 'Ovl'
    : user429Count > 0
      ? `${fmtCompactZero(user429Count, host)} err`
      : 'OK';
  const hasLivePoolErr = hasEndpoint && latestPt != null;
  const poolGateStatus = !hasLivePoolErr
    ? 'pool error rate unavailable'
    : !requireOverload
      ? 'overload gate not required'
      : errGatePct != null
        ? `pool below ${errGatePct}% overload gate`
        : gateClause != null
          ? 'pool not overloaded'
          : 'overload gate not configured';
  const poolGateLead =
    hasLivePoolErr && requireOverload && errGatePct != null
      ? `Below ${errGatePct}% pool overload gate`
      : poolGateStatus.charAt(0).toUpperCase() + poolGateStatus.slice(1);
  const ovlLead =
    errGatePct != null
      ? `Pool overload gate reached (≥${errGatePct}% live errors)`
      : 'Pool overloaded';
  const errUsedTip = ovlActive
    ? `${ovlLead}${user429Count > 0 ? ` with ${user429Count} of your 429s` : ''} — status, not a % of limit`
    : user429Count > 0
      ? `${user429Count} of your 429/error responses in ${winShort}; ${poolGateStatus} — status, not a % of limit`
      : `${poolGateLead} with ${user429 != null ? '0' : 'no recorded'} errors from you — status, not a % of limit`;
  rows.push({
    id: 'errors',
    label: winId !== '5m' && telWin && hasPoolDen ? `429 (${winShort})` : 'Err / 429',
    yours: user429 != null ? fmtCompactZero(user429, host) : '—',
    thresh: errThreshStr,
    total: poolErrStr,
    used: errStatusLabel,
    usedTip: errUsedTip,
    tone: errTone,
    title: `Errors / 429s (${winShort}) · ${yoursTitle}: ${user429 != null ? user429 : '—'} · ${errGateTip} · Pool: ${winId !== '5m' && telWin && hasPoolDen ? `${telWin.pool.denied429} 429s` : '—'}${hasEndpoint && latestPt ? ` (${latestPt.overloadErrorPct.toFixed(1)}% live err)` : ''}`,
  });

  for (const r of rows) {
    const rowEl = document.createElement('div');
    rowEl.className = 'slot-pool-matrix-row';
    rowEl.dataset.slotPoolMatrixRow = r.id;
    rowEl.title = r.title;

    const cells = document.createElement('div');
    cells.className = 'slot-pool-matrix-cells uq-num';

    const c0 = document.createElement('span');
    c0.className = 'slot-pool-m-metric';
    c0.textContent = r.label;
    c0.title = r.title;

    const c1 = document.createElement('span');
    c1.className = 'slot-pool-m-num';
    c1.textContent = r.yours;

    const c2 = document.createElement('span');
    c2.className = 'slot-pool-m-cap';
    const c2Val = document.createElement('span');
    c2Val.textContent = r.thresh;
    c2.appendChild(c2Val);
    if (r.threshTag) {
      const tag = document.createElement('span');
      tag.className = 'slot-pool-rule-tag';
      tag.textContent = r.threshTag;
      c2.appendChild(tag);
    }

    const c3 = document.createElement('span');
    c3.className = 'slot-pool-m-num slot-pool-m-pool';
    c3.textContent = r.total;

    const c4 = document.createElement('span');
    c4.className = `slot-pool-m-used is-${r.tone}`;
    c4.textContent = r.used;
    c4.title = r.usedTip;
    c4.setAttribute('aria-label', r.usedTip);

    cells.append(c0, c1, c2, c3, c4);
    rowEl.appendChild(cells);
    if (r.bar) {
      appendDualGaugeBar(rowEl, r.bar.mine, r.bar.pool, r.bar.thresh, r.tone === 'muted' ? 'ok' : r.tone, r.bar.hasPool);
    }
    matrix.appendChild(rowEl);
  }

  return matrix;
}

function resolveSlotPoolStatusWindowLabel(
  slots: readonly SlotRollupItem[],
  winId: SlotPoolIntervalId,
  refNowMs: number,
): string {
  const gbs = slots
    .map((s) => s.guardrailBounds)
    .filter((g): g is NonNullable<typeof g> => g != null);
  const winBounds = resolveGuardrailWindowBounds(gbs, refNowMs);
  const endMs = winBounds.endMs;
  if (winId === '5m') {
    const start = Math.max(winBounds.startMs, endMs - 5 * 60_000);
    return `Last 5 minutes (${formatPtWindowRange(start, endMs)})`;
  }
  if (winId === '1h') {
    const start = Math.max(winBounds.startMs, endMs - 3_600_000);
    return `Last 1 hour (${formatPtWindowRange(start, endMs)})`;
  }
  if (winId === '6h') {
    const start = Math.max(winBounds.startMs, endMs - 6 * 3_600_000);
    return `Last 6 hours (${formatPtWindowRange(start, endMs)})`;
  }
  if (winId === '7d') {
    const infos = slots
      .map((s) => s.slotTelemetry)
      .filter((t): t is SlotTelemetryInfo => t != null);
    const b7 = infos.length
      ? resolveSlotTelemetryWindowBounds(infos, '7d', refNowMs)
      : { startMs: endMs - 7 * 86_400_000, endMs };
    return `Last 7 days (${formatPtWindowRange(b7.startMs, b7.endMs)})`;
  }
  if (winId === 'peak_hour') {
    const infos = slots
      .map((s) => s.slotTelemetry)
      .filter((t): t is SlotTelemetryInfo => t != null);
    if (infos.length) {
      const bp = resolveSlotTelemetryWindowBounds(infos, 'peak_hour', refNowMs);
      if (bp.mixedPeaks) {
        return `Peak hour per slot (within ${formatPtWindowRange(bp.startMs, bp.endMs)})`;
      }
      return `Peak hour (${formatPtWindowRange(bp.startMs, bp.endMs)})`;
    }
    return `Peak hour (${formatPtWindowRange(winBounds.startMs, winBounds.endMs)})`;
  }
  return `Last 24 hours (${formatPtWindowRange(winBounds.startMs, endMs)})`;
}

function collectAgentsAndVariants(
  slots: readonly SlotRollupItem[],
  focusedSlot: SlotRollupItem | null,
): {
  reqs: number;
  totalTokens: number;
  activeAgents: string[];
  recentAgents: string[];
  variants: SlotVariantRow[];
  emptyAgentsText: string;
  exploreSlotId: string;
  switchSlotId: string | null;
} {
  const targetSlots = focusedSlot ? [focusedSlot] : slots;
  let reqs = 0;
  let totalTokens = 0;
  const agentsNow = new Set<string>();
  const agents24h = new Set<string>();
  const varMap = new Map<string, SlotVariantRow>();

  for (const s of targetSlots) {
    const t = slotUser24hTotals(s);
    reqs += t.reqs;
    totalTokens += t.tokens;
    for (const ag of slotActiveAgentsNow(s)) {
      agentsNow.add(ag);
    }
    for (const ag of slotRecentAgents24h(s)) {
      agents24h.add(ag);
    }
    for (const v of s.variantBreakdown) {
      const cur = varMap.get(v.model);
      if (cur) {
        cur.reqs += v.reqs;
        cur.tokensIn += v.tokensIn;
        cur.uncachedInputTokens += v.uncachedInputTokens;
        cur.tokensCached += v.tokensCached;
        cur.tokensOut += v.tokensOut;
        cur.tokensThought += v.tokensThought;
        cur.totalTokens += v.totalTokens;
        cur.errors429 += v.errors429;
      } else {
        varMap.set(v.model, { ...v });
      }
    }
  }

  return {
    reqs,
    totalTokens,
    activeAgents: Array.from(agentsNow),
    recentAgents: Array.from(agents24h),
    variants: Array.from(varMap.values()).sort(
      (a, b) => b.totalTokens - a.totalTokens || b.reqs - a.reqs,
    ),
    emptyAgentsText: focusedSlot
      ? 'None of your agents currently bound to this slot.'
      : 'None of your agents currently bound across these slots.',
    exploreSlotId: focusedSlot ? focusedSlot.slotId : '',
    switchSlotId: focusedSlot ? focusedSlot.slotId : null,
  };
}

function buildSlotCapBarElement(
  slot: SlotRollupItem,
  summary: GuardrailSummary | null,
  winId: SlotPoolIntervalId,
  epLine: HTMLElement,
): HTMLElement {
  const capWrap = document.createElement('div');
  capWrap.className = 'slot-pool-compact-cap';
  capWrap.dataset.slotPoolCapBar = slot.slotId;
  const primaryRow = document.createElement('div');
  primaryRow.className = 'slot-pool-primary-ep-row';
  if (summary) {
    const winRates = computeWindowRateSummary(slot, summary, winId);
    const ld = winRates.dims[winRates.dominantDim];
    const proxTxt =
      summary.verdict === 'SLOT OVERLOADED' && winRates.proximity === 0
        ? '0%'
        : fmtProx(winRates.proximity);
    const limitPhrase =
      winId === '5m'
        ? `${proxTxt} of your limit`
        : `${proxTxt} of your limit (${winRates.winShort})`;

    const primaryLine = document.createElement('div');
    primaryLine.className = `slot-pool-layer1-primary uq-num is-${proximityTone(winRates.proximity)}`;
    primaryLine.dataset.slotPoolPrimaryMetric = slot.slotId;
    primaryLine.textContent = limitPhrase;
    const thetaPct = resolveThresholdPct(ld.theta);
    const hasFloor = Number.isFinite(ld.minFloor) && ld.minFloor > 0;
    const limitDesc =
      thetaPct != null && hasFloor
        ? `Your limit is the higher of ${thetaPct}% pool share or the minimum floor (currently ${ld.floorDriven ? 'min floor' : `${thetaPct}% pool share`}).`
        : thetaPct != null
          ? `Your limit is ${thetaPct}% of the shared pool.`
          : hasFloor
            ? 'Your limit is the minimum activity floor.'
            : 'No limit threshold configured.';
    primaryLine.title = `${limitDesc} ${formatThrottleTriggerNote(slot.guardrailBounds?.bounds)}`;
    primaryRow.append(primaryLine, epLine);

    const track = document.createElement('div');
    track.className = 'slot-pool-gauge-track';
    track.dataset.slotPoolGaugeTrack = '1';
    const denom = Math.max(ld.effCap * 1.25, ld.mine, 1e-9);
    if (ld.mine > 0) {
      const mineFill = document.createElement('div');
      mineFill.className = `slot-pool-gauge-mine is-${proximityTone(ld.proximity)}`;
      mineFill.style.width = `${Math.min(100, Math.max(2, (ld.mine / denom) * 100))}%`;
      track.appendChild(mineFill);
    }
    const tick = document.createElement('div');
    tick.className = 'slot-pool-gauge-tick';
    tick.style.left = `${Math.min(99, Math.max(2, (ld.effCap / denom) * 100))}%`;
    track.appendChild(tick);

    capWrap.append(primaryRow, track);
  } else {
    const primaryLine = document.createElement('div');
    primaryLine.className = 'slot-pool-layer1-primary uq-muted';
    primaryLine.textContent = 'Local usage only · no shared limit data';
    primaryRow.append(primaryLine, epLine);
    capWrap.appendChild(primaryRow);
  }
  return capWrap;
}

/** Updates the slot pool telemetry table/drawer and topbar window state in place. */
export function updateSlotPoolTelemetryInPlace(
  root: HTMLElement,
  payload: QuotaHistoryPayload,
  state: UsageExplorerState,
  host: UsageQuotaHostAdapter,
  callbacks: SlotPoolViewCallbacks,
): boolean {
  const slotPools = selectSlotPoolsAndGuardrails(payload.slotRollups);
  if (!slotPools.length) return false;
  const slotColor = new Map<string, string>();
  slotPools.forEach((slot, idx) => {
    slotColor.set(slot.slotId, SLOT_POOL_PALETTE[idx % SLOT_POOL_PALETTE.length]);
  });
  const focusedSlot = resolveFocusedSlot(slotPools, state.focus);
  const visibleSlots = focusedSlot ? [focusedSlot] : slotPools;
  const refNowMs = payload.nowMs > 0 ? payload.nowMs : Date.now();
  const winId: SlotPoolIntervalId = state.slotPoolTelemetryWin || '24h';

  let updatedAny = false;
  const winBtns = root.querySelectorAll<HTMLButtonElement>('[data-slot-pool-telemetry-win]');
  winBtns.forEach((btn) => {
    const active = btn.dataset.slotPoolTelemetryWin === winId;
    btn.setAttribute('aria-pressed', active ? 'true' : 'false');
    btn.classList.toggle('is-active', active);
    btn.classList.toggle('imp-btn-tonal', active);
    btn.classList.toggle('imp-btn-ghost', !active);
    updatedAny = true;
  });

  const compMetaEl = root.querySelector<HTMLElement>('[data-slot-pool-drawer-toggle="comparison"] .uq-muted');
  if (compMetaEl) {
    const activeWinLbl = TOP_WIN_TABS.find((t) => t.id === winId)?.label || winId;
    const slotLbl = focusedSlot ? focusedSlot.label || focusedSlot.slotId : `${visibleSlots.length} slots`;
    compMetaEl.textContent = `${slotLbl} · ${activeWinLbl} · 24h interval counters & slot comparison`;
    updatedAny = true;
  }

  const existingUnified = root.querySelector<HTMLElement>(
    '[data-slot-pool-drawer-body="comparison"] > [data-slot-pool-unified-table="1"]',
  );
  if (existingUnified) {
    existingUnified.replaceWith(
      renderUnifiedSlotComparisonTable(
        visibleSlots,
        slotColor,
        winId,
        host,
        callbacks.onSelectSlot,
      ),
    );
    updatedAny = true;
  }

  const existingMultiTable = root.querySelector<HTMLElement>(
    '[data-slot-pool-comparison="1"] [data-slot-pool-unified-table="1"]',
  );
  if (existingMultiTable && slotPools.length > 1) {
    existingMultiTable.replaceWith(
      renderUnifiedSlotComparisonTable(
        slotPools,
        slotColor,
        winId,
        host,
        callbacks.onSelectSlot,
      ),
    );
    updatedAny = true;
  }

  const winRangeEl = root.querySelector<HTMLElement>('[data-slot-pool-window-range="1"]');
  if (winRangeEl) {
    winRangeEl.textContent = resolveSlotPoolStatusWindowLabel(
      visibleSlots.length > 0 ? visibleSlots : slotPools,
      winId,
      refNowMs,
    );
    updatedAny = true;
  }

  const combinedSources = resolveCombinedSources(payload);
  const legendStrong = root.querySelector<HTMLElement>(
    '[data-slot-pool-bar-legend="1"] strong',
  );
  if (legendStrong) {
    legendStrong.textContent = formatCombinedYoursLabel(slotPools, combinedSources);
    updatedAny = true;
  }

  for (const slot of slotPools) {
    const capWrapEl = root.querySelector<HTMLElement>(
      `[data-slot-pool-cap-bar="${slot.slotId}"]`,
    );
    const epLineEl = root.querySelector<HTMLElement>(
      `[data-slot-pool-endpoint-line="${slot.slotId}"]`,
    );
    if (capWrapEl && epLineEl) {
      const summary = slot.guardrailBounds
        ? computeGuardrailSummary(slot.guardrailBounds)
        : null;
      capWrapEl.replaceWith(buildSlotCapBarElement(slot, summary, winId, epLineEl));
      updatedAny = true;
    }
    const agLineEl = root.querySelector<HTMLElement>(
      `[data-slot-pool-agents-line="${slot.slotId}"]`,
    );
    if (agLineEl) {
      agLineEl.textContent = formatSlotPoolAgentsLine(slot, winId, host);
      updatedAny = true;
    }
    const matrixEl = root.querySelector<HTMLElement>(
      `[data-slot-pool-matrix="${slot.slotId}"]`,
    );
    if (matrixEl) {
      const summary = slot.guardrailBounds
        ? computeGuardrailSummary(slot.guardrailBounds)
        : null;
      matrixEl.replaceWith(
        buildCompactSlotMatrix(slot, summary, winId, host, combinedSources),
      );
      updatedAny = true;
    }
  }

  if (updateSlotPoolGuardrailInPlace(root, payload, state, host, callbacks)) {
    updatedAny = true;
  }

  const existing = root.querySelector<HTMLElement>('[data-slot-pool-telemetry-section="1"]');
  if (existing) {
    const next = renderSlotTelemetrySection(
      visibleSlots,
      slotColor,
      state,
      host,
      callbacks.telemetry || { onSelectWindow: () => {}, onSelectLayer: () => {} },
      {
        nowMs: refNowMs,
        refreshing: callbacks.refreshing,
        lastFetchedAtMs: callbacks.lastFetchedAtMs,
        omitSummaryCards: true,
        omitWindowControls: true,
      },
    );
    existing.replaceWith(next);
    updatedAny = true;
  }
  return updatedAny;
}

/** Updates the slot pool guardrail regime section in place when toggling slot or highlight focus. */
export function updateSlotPoolGuardrailInPlace(
  root: HTMLElement,
  payload: QuotaHistoryPayload,
  state: UsageExplorerState,
  host: UsageQuotaHostAdapter,
  callbacks: SlotPoolViewCallbacks,
): boolean {
  if (!callbacks.guardrail) return false;
  const existing = root.querySelector<HTMLElement>('[data-slot-pool-guardrail-section="1"]');
  if (!existing) return false;
  const slotPools = selectSlotPoolsAndGuardrails(payload.slotRollups);
  if (!slotPools.length) return false;
  const focusedSlot = resolveFocusedSlot(slotPools, state.focus);
  const hasBounds = focusedSlot
    ? focusedSlot.guardrailBounds != null
    : slotPools.some((s) => s.guardrailBounds != null);
  if (!hasBounds) return false;
  const nextSec = document.createElement('div');
  nextSec.className = 'slot-pool-guardrail-section';
  nextSec.dataset.slotPoolGuardrailSection = '1';
  nextSec.appendChild(
    renderGuardrailView(slotPools, state, host, callbacks.guardrail, {
      nested: true,
      hideSlotPills: true,
      nowMs: payload.nowMs,
      perSource: resolveCombinedSources(payload),
    }),
  );
  existing.replaceWith(nextSec);

  const existingLayer3 = root.querySelector<HTMLElement>('[data-slot-pool-layer3-guardrails="1"]');
  if (existingLayer3) {
    const nextL3 = renderGuardrailLayer3Details(slotPools, state, callbacks.guardrail, {
      nowMs: payload.nowMs,
    });
    if (nextL3) existingLayer3.replaceWith(nextL3);
  }
  return true;
}

export function renderSlotPoolView(
  payload: QuotaHistoryPayload,
  state: UsageExplorerState,
  host: UsageQuotaHostAdapter,
  callbacks: SlotPoolViewCallbacks,
): HTMLElement {
  const wrap = document.createElement('div');
  wrap.className = 'uq-stack slot-pool-view';
  wrap.dataset.usageMode = 'slots';

  const slotPools = selectSlotPoolsAndGuardrails(payload.slotRollups);
  if (slotPools.length === 0) {
    if (callbacks.loading) {
      wrap.appendChild(
        createStateCard({
          state: 'loading',
          title: 'Warming slot pool & guardrail telemetry…',
          message:
            'Fetching model registry and shared slot telemetry for this Store. Slot cards will appear automatically once telemetry responds.',
        }),
      );
      return wrap;
    }
    wrap.appendChild(
      createStateCard({
        state: 'empty',
        title: 'No slot pools or guardrail-backed slots discovered',
        message:
          'No slot telemetry or guardrail definitions were found in this Store. Use Explore Usage or Quota Pools for general model telemetry.',
      }),
    );
    return wrap;
  }

  const slotColor = new Map<string, string>();
  const slotSummaryMap = new Map<string, GuardrailSummary | null>();
  slotPools.forEach((slot, idx) => {
    slotColor.set(slot.slotId, SLOT_POOL_PALETTE[idx % SLOT_POOL_PALETTE.length]);
    slotSummaryMap.set(
      slot.slotId,
      slot.guardrailBounds
        ? computeGuardrailSummary(slot.guardrailBounds)
        : null,
    );
  });

  const focusedSlot = resolveFocusedSlot(slotPools, state.focus);
  const visibleSlots = focusedSlot ? [focusedSlot] : slotPools;
  const refNowMs = payload.nowMs > 0 ? payload.nowMs : Date.now();
  const winId: SlotPoolIntervalId = state.slotPoolTelemetryWin || '24h';

  // ── Tier 1.1: Single Top Slot Selector Strip + Window Selector ──
  const topBar = document.createElement('div');
  topBar.className = 'slot-pool-topbar';
  topBar.dataset.slotPoolTopbar = '1';

  const quickStrip = document.createElement('div');
  quickStrip.className = 'slot-pool-quick-strip';
  quickStrip.dataset.slotPoolQuickStrip = '1';
  quickStrip.setAttribute('role', 'group');
  quickStrip.setAttribute('aria-label', 'Slot pool selector');

  for (const slot of slotPools) {
    const summary = slotSummaryMap.get(slot.slotId) || null;
    const ds = dangerStateInfo(summary);
    const isFocused = focusedSlot?.slotId === slot.slotId;
    const pill = document.createElement('button');
    pill.type = 'button';
    pill.className = `slot-pool-quick-pill${isFocused ? ' is-active' : ''}`;
    pill.dataset.slotPoolQuickPill = slot.slotId;
    pill.setAttribute('aria-pressed', isFocused ? 'true' : 'false');

    const dot = document.createElement('span');
    dot.className = 'uq-dot';
    dot.style.background = slotColor.get(slot.slotId) || 'var(--accent)';

    const name = document.createElement('span');
    name.className = 'slot-pool-quick-name';
    name.textContent = slot.label || slot.slotId;

    const status = document.createElement('span');
    status.className = `slot-pool-quick-status is-${ds.tone} uq-num`;
    status.textContent =
      ds.tone === 'bad'
        ? ds.label
        : summary
          ? summary.verdict === 'SLOT OVERLOADED' && summary.liveProximity === 0
            ? ds.label
            : `${ds.label} ${fmtProx(summary.liveProximity)}`
          : ds.label;

    pill.title = summary
      ? `${slot.label || slot.slotId}: ${ds.label} · ${fmtProx(summary.liveProximity)} of your 5m live limit (${GUARDRAIL_DIM_PLAIN[summary.liveDim].shortLabel}, not % of pool total)`
      : `${slot.label || slot.slotId}: ${ds.label}`;
    pill.append(dot, name, status);
    pill.addEventListener('click', () => callbacks.onSelectSlot(slot.slotId));
    quickStrip.appendChild(pill);
  }

  const visibleGbs = visibleSlots
    .map((s) => s.guardrailBounds)
    .filter((g): g is NonNullable<typeof g> => g != null);
  const allGbs = slotPools
    .map((s) => s.guardrailBounds)
    .filter((g): g is NonNullable<typeof g> => g != null);
  const statusGbs = visibleGbs.length > 0 ? visibleGbs : allGbs;
  const freshInfo = evaluateGuardrailFreshness(statusGbs, refNowMs, SLOT_POOL_STALE_MS);
  const latestSlotTelMs = visibleSlots.reduce(
    (mx, s) => Math.max(mx, s.slotTelemetry?.updatedMs ?? 0),
    0,
  );
  const effectiveUpdatedMs =
    freshInfo?.shownTsMs ??
    (latestSlotTelMs > 0 ? latestSlotTelMs : callbacks.lastFetchedAtMs || refNowMs);
  const freshAge = formatFreshnessAge(Math.max(0, refNowMs - effectiveUpdatedMs));

  const topRight = document.createElement('div');
  topRight.className = 'slot-pool-topbar-right';
  const winGroup = document.createElement('div');
  winGroup.className = 'slot-pool-seg-group';
  winGroup.setAttribute('role', 'group');
  winGroup.setAttribute('aria-label', 'Telemetry interval');
  for (const w of TOP_WIN_TABS) {
    const active = winId === w.id;
    const btn = createButton({
      label: w.label,
      variant: active ? 'tonal' : 'ghost',
      size: 'sm',
      pressed: active,
      className: `slot-pool-seg-btn${active ? ' is-active' : ''}`,
      onClick: () => callbacks.telemetry?.onSelectWindow(w.id),
    });
    const inner = (btn.querySelector('button') || btn) as HTMLButtonElement;
    inner.dataset.slotPoolTelemetryWin = w.id;
    winGroup.appendChild(btn);
  }
  topRight.appendChild(winGroup);

  topBar.append(quickStrip, topRight);
  wrap.appendChild(topBar);

  // Single honest context bar
  const statusBar = document.createElement('div');
  statusBar.className = 'slot-pool-status-bar';
  statusBar.dataset.slotPoolStatusBar = '1';

  const statusLeft = document.createElement('div');
  statusLeft.className = 'slot-pool-status-left';

  const winSpan = document.createElement('span');
  winSpan.className = 'slot-pool-status-window uq-num';
  winSpan.dataset.slotPoolWindowRange = '1';
  winSpan.textContent = resolveSlotPoolStatusWindowLabel(
    visibleSlots.length > 0 ? visibleSlots : slotPools,
    winId,
    refNowMs,
  );
  statusLeft.appendChild(winSpan);

  const freshEl = document.createElement('span');
  freshEl.className = `slot-pool-status-freshness uq-num${freshInfo?.isStale ? ' is-stale' : ''}`;
  freshEl.dataset.slotPoolFreshness = '1';
  freshEl.dataset.slotPoolStale = freshInfo?.isStale ? '1' : '0';
  if (callbacks.refreshing) {
    freshEl.textContent = 'Refreshing live telemetry…';
  } else if (freshInfo?.isStale) {
    freshEl.textContent = `Delayed · ${freshAge} (${formatPtDateTime(effectiveUpdatedMs)})`;
  } else {
    freshEl.textContent = `Data synced ${freshAge} (${formatPtDateTime(effectiveUpdatedMs)})`;
  }
  statusLeft.appendChild(freshEl);

  const anyLocalScope = statusGbs.some((g) => g.userSource === 'local');
  const anyCentralScope = statusGbs.some((g) => g.userSource === 'central');
  const scopeLabel =
    anyCentralScope && !anyLocalScope
      ? 'Scope: All machines'
      : 'Scope: This machine only';
  const scopeDetails = Array.from(
    new Set(
      statusGbs
        .map((g) => sanitizeStatusDetail(g.statusDetail) || g.userSourceLabel)
        .filter(Boolean),
    ),
  );
  const scopePill = createBadge(scopeLabel, {
    variant: 'pill',
    title:
      scopeDetails.join(' · ') ||
      (anyCentralScope && !anyLocalScope
        ? 'Central user-wide telemetry across all machines.'
        : 'Telemetry collected from this machine only.'),
  });
  scopePill.classList.add('slot-pool-scope-pill');
  scopePill.dataset.slotPoolScopePill = '1';

  statusBar.append(statusLeft, scopePill);
  wrap.appendChild(statusBar);

  // Source-totaling & gauge legend (explicitly surfaces which local clients sum into Yours)
  const combinedSources = resolveCombinedSources(payload);
  const legendBar = document.createElement('div');
  legendBar.className = 'slot-pool-bar-legend';
  legendBar.dataset.slotPoolBarLegend = '1';
  const combinedItem = document.createElement('span');
  combinedItem.className = 'slot-pool-legend-item';
  const combinedText = document.createElement('strong');
  combinedText.textContent = formatCombinedYoursLabel(slotPools, combinedSources);
  combinedItem.appendChild(combinedText);
  legendBar.appendChild(combinedItem);
  const legendBounds =
    (focusedSlot?.guardrailBounds ?? slotPools.find((s) => s.guardrailBounds)?.guardrailBounds)
      ?.bounds;
  const legendSharePct =
    resolveThresholdPct(legendBounds?.maxQpsShare) ??
    resolveThresholdPct(legendBounds?.maxInputTpsShare) ??
    resolveThresholdPct(legendBounds?.maxOutputTpsShare);
  const legendHasFloor = Boolean(
    legendBounds &&
      (legendBounds.maxQps > 0 ||
        legendBounds.maxInputTps > 0 ||
        legendBounds.maxOutputTps > 0 ||
        legendBounds.minUserRequestsInWindow > 0),
  );
  const legendCapText =
    legendSharePct != null && legendHasFloor
      ? `Limit: higher of ${legendSharePct}% share or min floor`
      : legendSharePct != null
        ? `Limit: ${legendSharePct}% pool share`
        : legendHasFloor
          ? 'Limit: min floor'
          : 'Limit: active threshold';
  const legendCapTip =
    legendSharePct != null && legendHasFloor
      ? `Each metric uses one soft allowance: max(${legendSharePct}% fair share of pool, minimum activity floor).`
      : legendSharePct != null
        ? `Each metric uses a ${legendSharePct}% fair-share allowance of the shared pool.`
        : legendHasFloor
          ? 'Each metric uses its configured minimum activity floor (no pool-share threshold set).'
          : 'Active guardrail threshold when configured.';
  const legendGateClause = formatOverloadGateClause(legendBounds);
  const legendOverText =
    legendGateClause != null
      ? `≥100% of limit (throttles only if ${legendGateClause})`
      : legendBounds
        ? '≥100% of limit (throttles when exceeded)'
        : '≥100% of limit';
  for (const [cls, text, tip] of [
    ['is-mine', 'Yours', 'Your own local agents and tools totaled'],
    ['is-pool', 'Pool Total (all users)', 'Aggregate traffic across every user sharing this slot'],
    ['is-cap', legendCapText, legendCapTip],
    ['is-over', legendOverText, formatThrottleTriggerNote(legendBounds)],
  ] as const) {
    const item = document.createElement('span');
    item.className = 'slot-pool-legend-item';
    item.title = tip;
    const sw = document.createElement('span');
    sw.className = `slot-pool-legend-swatch ${cls}`;
    item.append(sw, document.createTextNode(text));
    legendBar.appendChild(item);
  }
  wrap.appendChild(legendBar);

  // ── Layer 1: 4 Glanceable Slot Overview Cards (0 unexplained acronyms) ──
  const cardsGrid = document.createElement('div');
  cardsGrid.className = 'slot-pool-cards-grid slot-pool-overview-grid';
  cardsGrid.dataset.slotPoolCards = '1';

  for (const slot of slotPools) {
    const color = slotColor.get(slot.slotId) || 'var(--accent)';
    const summary = slotSummaryMap.get(slot.slotId) || null;
    const isFocused = focusedSlot?.slotId === slot.slotId;
    const hasEndpoint = slot.guardrailBounds?.endpointSource !== 'unavailable';

    const card = document.createElement('div');
    card.className = `uq-card slot-pool-card slot-pool-compact-card${isFocused ? ' is-focused' : ''}`;
    card.dataset.slotPoolCard = slot.slotId;
    const selectSlot = (): void => callbacks.onSelectSlot(slot.slotId);
    card.addEventListener('click', (ev) => {
      if ((ev.target as Element | null)?.closest('button, a, imp-button')) {
        return;
      }
      selectSlot();
    });

    // Header: slot dot + plain name + plain-English verdict badge (no raw path chips in Layer 1)
    const hdr = document.createElement('div');
    hdr.className = 'uq-card-hdr';
    const titleWrap = document.createElement('div');
    titleWrap.className = 'slot-pool-card-title-wrap';
    const focusBtn = document.createElement('button');
    focusBtn.type = 'button';
    focusBtn.className = 'slot-pool-card-focus-btn';
    focusBtn.dataset.slotPoolFocusBtn = slot.slotId;
    focusBtn.setAttribute('aria-pressed', isFocused ? 'true' : 'false');
    focusBtn.addEventListener('click', selectSlot);
    const dot = document.createElement('span');
    dot.className = 'uq-dot';
    dot.style.background = color;
    const title = document.createElement('strong');
    title.className = 'slot-pool-card-title';
    title.textContent = slot.label || slot.slotId;
    focusBtn.append(dot, title);
    titleWrap.appendChild(focusBtn);

    const ds = dangerStateInfo(summary);
    const dangerBadge = createBadge(ds.label, {
      variant: 'state',
      state: ds.tone,
    });
    dangerBadge.dataset.slotPoolDangerBadge = slot.slotId;
    hdr.append(titleWrap, dangerBadge);

    const epName = shortEndpointName(slot);
    const fullEp = slot.endpoint || slot.guardrailBounds?.endpointKey || '';
    const activeEps = (slot.byEndpoint || [])
      .filter((e) =>
        winId === '5m' || winId === '1h'
          ? e.mine1h.reqs > 0 || e.mine1h.totalTokens > 0
          : e.mine24h.reqs > 0 || e.mine24h.totalTokens > 0,
      )
      .map((e) => e.endpoint);
    const allEpNames = (slot.byEndpoint || []).map((e) => e.endpoint);
    const epLine = document.createElement('span');
    epLine.className = 'slot-pool-card-endpoint uq-mono uq-muted';
    epLine.dataset.slotPoolEndpointLine = slot.slotId;
    epLine.textContent = epName ? `Endpoint: ${epName}` : 'Endpoint: local only';
    const epTipParts = [
      fullEp,
      activeEps.length
        ? `Yours via: ${activeEps.join(', ')}`
        : allEpNames.length
          ? `Surfaces: ${allEpNames.join(', ')}`
          : '',
    ].filter(Boolean);
    if (epTipParts.length) epLine.title = epTipParts.join(' · ');

    // Primary Metric + Progress Bar
    const capWrap = buildSlotCapBarElement(slot, summary, winId, epLine);

    // Clean plain-English sub-lines (0 acronyms)
    const activeNow = slotActiveAgentsNow(slot);

    const peakLine = document.createElement('div');
    peakLine.className = 'slot-pool-compact-pool-line uq-muted uq-num';
    peakLine.dataset.slotPoolPeakLine = slot.slotId;
    if (summary) {
      const poolNote =
        summary.verdict === 'TRIPPED' || summary.verdict === 'SLOT OVERLOADED'
          ? ' · Shared pool returning errors'
          : hasEndpoint
            ? ' · Pool healthy'
            : '';
      peakLine.textContent = `24h peak: ${fmtProx(summary.peakProximity)} of your limit${poolNote}`;
    } else {
      peakLine.textContent = 'No shared pool telemetry';
    }

    const agentsLine = document.createElement('div');
    agentsLine.className = 'slot-pool-compact-pool-line uq-muted uq-num';
    agentsLine.dataset.slotPoolAgentsLine = slot.slotId;
    agentsLine.textContent = formatSlotPoolAgentsLine(slot, winId, host);
    agentsLine.title = resolveAgentScopeNote([slot]);

    // Footer: active agents + Focus button
    const footer = document.createElement('div');
    footer.className = 'slot-pool-compact-footer';
    footer.dataset.slotPoolCardFooter = slot.slotId;
    const agWrap = document.createElement('div');
    agWrap.className = 'slot-pool-compact-agents';
    if (activeNow.length > 0) {
      for (const ag of activeNow.slice(0, 2)) {
        agWrap.appendChild(
          createBadge(ag, {
            variant: 'state',
            state: 'working',
            title: `Your local agent active in the last 5m (${ag})`,
          }),
        );
      }
      if (activeNow.length > 2) {
        agWrap.appendChild(
          createBadge(`+${activeNow.length - 2}`, {
            variant: 'pill',
            title: `More of your active local agents: ${activeNow.slice(2).join(', ')}`,
          }),
        );
      }
    } else {
      const none = document.createElement('span');
      none.className = 'uq-muted';
      none.textContent = 'None of your agents active';
      none.title = resolveAgentScopeNote([slot]);
      agWrap.appendChild(none);
    }

    const focusAction = createButton({
      label: isFocused ? 'Selected' : 'Inspect →',
      variant: isFocused ? 'tonal' : 'ghost',
      size: 'sm',
      onClick: (ev) => {
        ev.stopPropagation();
        callbacks.onOpenGuardrail(slot.slotId);
      },
    });
    const focusInner = focusAction.querySelector('button');
    if (focusInner) focusInner.dataset.slotPoolOpenGuardrail = slot.slotId;

    const matrixEl = buildCompactSlotMatrix(
      slot,
      summary,
      winId,
      host,
      combinedSources,
    );

    footer.append(agWrap, focusAction);
    card.append(hdr, capWrap, matrixEl, peakLine, agentsLine, footer);
    cardsGrid.appendChild(card);
  }
  wrap.appendChild(cardsGrid);

  // ── Layer 2: Selected Slot Plain-English Card ──
  const tier2 = document.createElement('div');
  tier2.className = 'uq-stack slot-pool-tier2';
  tier2.dataset.slotPoolTier2 = '1';

  if (callbacks.guardrail) {
    const guardrailSection = document.createElement('div');
    guardrailSection.className = 'slot-pool-guardrail-section';
    guardrailSection.dataset.slotPoolGuardrailSection = '1';
    const hasBounds = focusedSlot
      ? focusedSlot.guardrailBounds != null
      : slotPools.some((s) => s.guardrailBounds != null);
    if (hasBounds) {
      guardrailSection.appendChild(
        renderGuardrailView(slotPools, state, host, callbacks.guardrail, {
          nested: true,
          hideSlotPills: true,
          nowMs: payload.nowMs,
          perSource: combinedSources,
        }),
      );
    } else {
      const slotName = focusedSlot ? focusedSlot.label || focusedSlot.slotId : '';
      guardrailSection.appendChild(
        createStateCard({
          state: 'empty',
          title: slotName
            ? `Shared slot limits pending for ${slotName}`
            : 'Shared slot limits pending',
          message: slotName
            ? `${slotName} is discovered, but no shared limit telemetry has synced for this slot yet.`
            : 'Shared model slots are discovered; shared limits and 24-hour trends appear here once telemetry syncs.',
        }),
      );
    }
    tier2.appendChild(guardrailSection);
  }

  // ── Layer 3: Collapsible Drawers (ALL collapsed by default) ──
  // 3.1: Technical Metrics & Interval Comparison Drawer (closed by default)
  const compDrawer = document.createElement('div');
  compDrawer.className = 'uq-card slot-pool-drawer';
  compDrawer.dataset.slotPoolComparisonDrawer = '1';

  let compOpen = Boolean(callbacks.comparisonOpen);
  const compBtn = document.createElement('button');
  compBtn.type = 'button';
  compBtn.className = 'slot-pool-drawer-toggle';
  compBtn.dataset.slotPoolDrawerToggle = 'comparison';
  compBtn.setAttribute('aria-expanded', compOpen ? 'true' : 'false');

  const compTitle = document.createElement('strong');
  compTitle.textContent = 'Technical Metrics & Interval Comparison';
  const compMeta = document.createElement('span');
  compMeta.className = 'uq-muted uq-num';
  const activeWinLbl = TOP_WIN_TABS.find((t) => t.id === winId)?.label || winId;
  const focusedLbl = focusedSlot ? focusedSlot.label || focusedSlot.slotId : `${visibleSlots.length} slots`;
  compMeta.textContent = `${focusedLbl} · ${activeWinLbl} · 24h interval counters & slot comparison`;
  const compChev = document.createElement('span');
  compChev.className = 'slot-pool-drawer-chev';
  compChev.textContent = compOpen ? 'Hide ▴' : 'Show ▾';
  compBtn.append(compTitle, compMeta, compChev);

  const compBody = document.createElement('div');
  compBody.className = 'slot-pool-drawer-body uq-stack';
  compBody.dataset.slotPoolDrawerBody = 'comparison';
  compBody.hidden = !compOpen;

  const mountComparison = (): void => {
    if (compBody.childElementCount > 0) return;
    compBody.appendChild(
      renderUnifiedSlotComparisonTable(
        visibleSlots,
        slotColor,
        winId,
        host,
        callbacks.onSelectSlot,
      ),
    );
    if (callbacks.guardrail) {
      const layer3Gr = renderGuardrailLayer3Details(slotPools, state, callbacks.guardrail, {
        nowMs: payload.nowMs,
      });
      if (layer3Gr) compBody.appendChild(layer3Gr);
    }
    if (slotPools.length > 1) {
      const multiCmp = document.createElement('details');
      multiCmp.className = 'slot-pool-sub-details';
      multiCmp.dataset.slotPoolComparison = '1';
      const sum = document.createElement('summary');
      sum.textContent = `Slot Comparison (${slotPools.length} slots)`;
      multiCmp.appendChild(sum);
      multiCmp.appendChild(
        renderUnifiedSlotComparisonTable(
          slotPools,
          slotColor,
          winId,
          host,
          callbacks.onSelectSlot,
        ),
      );
      compBody.appendChild(multiCmp);
    }
  };
  if (compOpen) mountComparison();

  compBtn.addEventListener('click', () => {
    if (callbacks.onToggleComparisonDrawer) {
      callbacks.onToggleComparisonDrawer();
    } else {
      compOpen = !compOpen;
      compBtn.setAttribute('aria-expanded', compOpen ? 'true' : 'false');
      compChev.textContent = compOpen ? 'Hide ▴' : 'Show ▾';
      compBody.hidden = !compOpen;
      if (compOpen) mountComparison();
    }
  });

  compDrawer.append(compBtn, compBody);
  tier2.appendChild(compDrawer);

  // Tier 2.3: Collapsible Telemetry (11 charts) Drawer (closed by default)
  if (callbacks.telemetry || visibleSlots.some((s) => s.slotTelemetry != null)) {
    const telDrawer = document.createElement('div');
    telDrawer.className = 'uq-card slot-pool-drawer';
    telDrawer.dataset.slotPoolTelemetryDrawer = '1';

    let telOpen = Boolean(callbacks.telemetryOpen);
    const telBtn = document.createElement('button');
    telBtn.type = 'button';
    telBtn.className = 'slot-pool-drawer-toggle';
    telBtn.dataset.slotPoolDrawerToggle = 'telemetry';
    telBtn.setAttribute('aria-expanded', telOpen ? 'true' : 'false');

    const telTitle = document.createElement('strong');
    telTitle.textContent = '7d Serving Health (11 charts)';
    const telMeta = document.createElement('span');
    telMeta.className = 'uq-muted';
    telMeta.textContent = '7-day hourly requests, tokens, cache hit, 429s, compute, TTFT, decode util';
    const telChev = document.createElement('span');
    telChev.className = 'slot-pool-drawer-chev';
    telChev.textContent = telOpen ? 'Hide ▴' : 'Show ▾';
    telBtn.append(telTitle, telMeta, telChev);

    const telBody = document.createElement('div');
    telBody.className = 'slot-pool-drawer-body';
    telBody.dataset.slotPoolDrawerBody = 'telemetry';
    telBody.hidden = !telOpen;

    const mountTelemetry = (): void => {
      if (telBody.childElementCount > 0) return;
      telBody.appendChild(
        renderSlotTelemetrySection(
          visibleSlots,
          slotColor,
          state,
          host,
          callbacks.telemetry || {
            onSelectWindow: () => {},
            onSelectLayer: () => {},
          },
          {
            nowMs: refNowMs,
            refreshing: callbacks.refreshing,
            lastFetchedAtMs: callbacks.lastFetchedAtMs,
            omitSummaryCards: true,
            omitWindowControls: true,
          },
        ),
      );
    };
    if (telOpen) mountTelemetry();

    telBtn.addEventListener('click', () => {
      if (callbacks.onToggleTelemetryDrawer) {
        callbacks.onToggleTelemetryDrawer();
      } else {
        telOpen = !telOpen;
        telBtn.setAttribute('aria-expanded', telOpen ? 'true' : 'false');
        telChev.textContent = telOpen ? 'Hide ▴' : 'Show ▾';
        telBody.hidden = !telOpen;
        if (telOpen) mountTelemetry();
      }
    });

    telDrawer.append(telBtn, telBody);
    tier2.appendChild(telDrawer);
  }

  // Tier 2.4: Collapsible Active Agents (24h) Drawer (closed by default)
  const agInfo = collectAgentsAndVariants(slotPools, focusedSlot);
  const agDrawer = document.createElement('div');
  agDrawer.className = 'uq-card slot-pool-drawer';
  agDrawer.dataset.slotPoolAgentsDrawer = '1';

  let agOpen = Boolean(callbacks.agentsOpen);
  const agBtn = document.createElement('button');
  agBtn.type = 'button';
  agBtn.className = 'slot-pool-drawer-toggle';
  agBtn.dataset.slotPoolDrawerToggle = 'agents';
  agBtn.setAttribute('aria-expanded', agOpen ? 'true' : 'false');

  const agTitle = document.createElement('strong');
  agTitle.textContent = `Your Agents & Technical Details`;
  const agMeta = document.createElement('span');
  agMeta.className = 'uq-muted uq-num';
  agMeta.textContent = `${agInfo.activeAgents.length} of your agents active now · ${agInfo.recentAgents.length} in 24h · ${host.fmtCompact(agInfo.reqs)} req · raw IDs & links`;
  const agChev = document.createElement('span');
  agChev.className = 'slot-pool-drawer-chev';
  agChev.textContent = agOpen ? 'Hide ▴' : 'Show ▾';
  agBtn.append(agTitle, agMeta, agChev);

  const agBody = document.createElement('div');
  agBody.className = 'slot-pool-drawer-body uq-stack';
  agBody.dataset.slotPoolDrawerBody = 'agents';
  agBody.hidden = !agOpen;

  const mountAgents = (): void => {
    if (agBody.childElementCount > 0) return;
    const grCb: GuardrailViewCallbacks = callbacks.guardrail || {
      onSelectSlot: callbacks.onSelectSlot,
      onToggleHighlight: () => {},
      onExploreSlotUsage: () => {},
      onSwitchAgents: () => {},
    };
    agBody.appendChild(renderRawTechnicalDetails(slotPools, focusedSlot));
    agBody.appendChild(
      buildAgentVariantZone4({
        reqs: agInfo.reqs,
        totalTokens: agInfo.totalTokens,
        activeAgents: agInfo.activeAgents,
        recentAgents: agInfo.recentAgents,
        variants: agInfo.variants,
        emptyAgentsText: agInfo.emptyAgentsText,
        agentScopeNote: resolveAgentScopeNote(focusedSlot ? [focusedSlot] : slotPools),
        exploreSlotId: agInfo.exploreSlotId,
        switchSlotId: agInfo.switchSlotId,
        host,
        cb: grCb,
      }),
    );
  };
  if (agOpen) mountAgents();

  agBtn.addEventListener('click', () => {
    if (callbacks.onToggleAgentsDrawer) {
      callbacks.onToggleAgentsDrawer();
    } else {
      agOpen = !agOpen;
      agBtn.setAttribute('aria-expanded', agOpen ? 'true' : 'false');
      agChev.textContent = agOpen ? 'Hide ▴' : 'Show ▾';
      agBody.hidden = !agOpen;
      if (agOpen) mountAgents();
    }
  });

  agDrawer.append(agBtn, agBody);
  tier2.appendChild(agDrawer);

  wrap.appendChild(tier2);
  return wrap;
}
