import {
  createBadge,
  createButton,
  createStateCard,
  createTable,
  createTimeseriesChart,
  fmtProx,
  fmtRate,
  formatPtDateTime,
  formatPtTime,
  isSafeHttpUrl,
  niceAxisMax,
  type TimeseriesBand,
  type TimeseriesBreachFill,
  type TimeseriesSeries,
  type TimeseriesThreshold,
} from '@imp/components';
import {pickTelemetryWindow} from './slot_telemetry_section';
import {
  computeGuardrailSummary,
  computeLive5mTotals,
  computeWindowRateSummary,
  dangerStateInfo,
  DEFAULT_AGENT_SCOPE_NOTE,
  formatCombinedYoursLabel,
  formatLimitBasis,
  formatOverloadGateClause,
  formatPtWindowRange,
  formatThrottleTriggerNote,
  GUARDRAIL_DIM_PLAIN,
  SLOT_POOL_PALETTE,
  mergeSlotSources,
  prioritizeMonitoringLinks,
  proximityTone,
  resolveAgentScopeNote,
  resolveFocusedSlot,
  resolveGuardrailWindowBounds,
  resolveThresholdPct,
  sanitizeStatusDetail,
  shortEndpointName,
  sliceGuardrailPointsForWindow,
} from './regime';
import type {
  GuardrailDimSummary,
  GuardrailSummary,
  SlotPoolIntervalId,
  SlotRollupItem,
  SlotTelemetryWindowId,
  SlotVariantRow,
  SourceLinkItem,
  UsageExplorerState,
  UsageQuotaHostAdapter,
  UsageSummaryEntityRow,
} from './types';

export interface GuardrailViewCallbacks {
  onSelectSlot: (slotId: string) => void;
  onToggleHighlight: (
    mode: 'all' | 'overloaded' | 'above_floor' | 'above_share' | 'tripped',
  ) => void;
  onExploreSlotUsage: (slotId: string) => void;
  onSwitchAgents: (slotId: string) => void;
}

function slotActiveAgentsNow(slot: SlotRollupItem): string[] {
  return slot.activeAgentsNow !== undefined
    ? slot.activeAgentsNow
    : slot.activeAgents;
}

function slotRecentAgents24h(slot: SlotRollupItem): string[] {
  return slot.recentAgents24h !== undefined
    ? slot.recentAgents24h
    : slot.activeAgents;
}

function slotUser24hReqsAndTokens(slot: SlotRollupItem): {
  reqs: number;
  tokens: number;
} {
  const w24 = slot.slotTelemetry?.windows.w24h;
  if (w24 && ((w24.userObservedHours ?? 0) > 0 || w24.user.requests > 0)) {
    return {reqs: w24.user.requests, tokens: w24.user.totalTokens};
  }
  return {reqs: slot.mine24h.reqs, tokens: slot.mine24h.totalTokens};
}

function formatBySourceSummary(
  slots: readonly SlotRollupItem[],
  host: UsageQuotaHostAdapter,
  perSource?: Record<string, UsageSummaryEntityRow>,
): string {
  const allRows = mergeSlotSources(slots, perSource);
  const activeRows = allRows.filter((r) => r.requests > 0 || r.totalTokens > 0);
  if (activeRows.length > 0) {
    const fmtSrcRow = (r: (typeof allRows)[number]): string =>
      r.totalTokens > 0
        ? `${r.label}: ${host.fmtCompact(r.requests)} req (${host.fmtCompact(r.totalTokens)} tok)`
        : `${r.label}: ${host.fmtCompact(r.requests)} req`;
    const parts = allRows.slice(0, 4).map((r) =>
      r.requests > 0 || r.totalTokens > 0 ? fmtSrcRow(r) : `${r.label}: 0 req`,
    );
    return parts.join(' · ');
  }
  const totalReqs = slots.reduce(
    (acc, s) => acc + slotUser24hReqsAndTokens(s).reqs,
    0,
  );
  if (totalReqs > 0) {
    return `${host.fmtCompact(totalReqs)} requests in last 24 hours`;
  }
  if (allRows.length > 0) {
    return `0 local requests on this slot (${allRows
      .slice(0, 4)
      .map((r) => r.label)
      .join(' + ')} totaled)`;
  }
  return 'No local requests in last 24 hours';
}

function buildPromotedMonitoringButtons(
  links: readonly SourceLinkItem[],
): HTMLElement | null {
  const monitoringLinks = prioritizeMonitoringLinks(links, {
    monitoringOnly: true,
    limit: 3,
  });
  if (!monitoringLinks.length) return null;
  const row = document.createElement('div');
  row.className = 'slot-pool-promoted-links';
  row.dataset.slotPoolPromotedLinks = '1';
  for (const link of monitoringLinks) {
    if (!link.url || !isSafeHttpUrl(link.url)) continue;
    const a = document.createElement('a');
    a.className = 'slot-pool-mon-link uq-source-link is-mon';
    a.href = link.url;
    a.target = '_blank';
    a.rel = 'noopener noreferrer';
    a.textContent = `${link.label || 'Monitoring'} ↗`;
    const tipParts = [link.detail, link.surface, link.url].filter(Boolean);
    if (tipParts.length) a.title = tipParts.join(' · ');
    row.appendChild(a);
  }
  return row.childElementCount > 0 ? row : null;
}

function coalesceRuns<T extends {tsMs: number}>(
  pts: readonly T[],
  stepMs: number,
  pred: (p: T) => boolean,
): Array<{startTsMs: number; endTsMs: number}> {
  const runs: Array<{startTsMs: number; endTsMs: number}> = [];
  let curStart: number | null = null;
  let curEnd = 0;
  for (let i = 0; i < pts.length; i += 1) {
    const p = pts[i];
    if (pred(p)) {
      if (curStart == null) {
        curStart = p.tsMs;
        curEnd = p.tsMs + stepMs;
      } else if (p.tsMs <= curEnd + stepMs * 0.5) {
        curEnd = p.tsMs + stepMs;
      } else {
        runs.push({startTsMs: curStart, endTsMs: curEnd});
        curStart = p.tsMs;
        curEnd = p.tsMs + stepMs;
      }
    } else if (curStart != null) {
      runs.push({startTsMs: curStart, endTsMs: curEnd});
      curStart = null;
    }
  }
  if (curStart != null) runs.push({startTsMs: curStart, endTsMs: curEnd});
  return runs;
}

function makeDimChart(
  dim: GuardrailDimSummary,
  slot: SlotRollupItem,
  state: UsageExplorerState,
  summary: GuardrailSummary,
): HTMLElement {
  const wrap = document.createElement('div');
  wrap.className = 'uq-card slot-pool-primary-chart';
  wrap.dataset.guardrailChart = dim.id;

  const winId: SlotPoolIntervalId = state.slotPoolTelemetryWin || '24h';
  const sliced = sliceGuardrailPointsForWindow(
    dim.points,
    winId,
    slot,
    summary,
  );
  const plain = GUARDRAIL_DIM_PLAIN[dim.id];
  const hdr = document.createElement('div');
  hdr.className = 'uq-card-hdr';
  const title = document.createElement('div');
  title.className = 'uq-actions-row';
  const strong = document.createElement('strong');
  strong.textContent = `${sliced.titlePrefix} ${plain.label} (${plain.unitLabel})`;
  title.appendChild(strong);

  const overloadThreshold =
    slot.guardrailBounds?.bounds?.overloadErrorRateThreshold ?? null;
  const overloadLabel =
    overloadThreshold != null && overloadThreshold > 0
      ? `Pool errors (≥${Math.round(overloadThreshold * 100)}%)`
      : 'Pool errors';

  const legend = document.createElement('div');
  legend.className = 'uq-legend';
  const thetaPct = resolveThresholdPct(dim.theta);
  const requireOverload =
    slot.guardrailBounds?.bounds?.requireEndpointOverload !== false;
  const legItems: Array<{
    label: string;
    color: string;
    kind: 'solid' | 'dotted' | 'dashed' | 'band';
    title: string;
  }> = [
    {
      label: 'Your usage',
      color: 'var(--accent)',
      kind: 'solid',
      title: 'Your own agents and tools only (excludes other pool users)',
    },
  ];
  if (thetaPct != null) {
    legItems.push({
      label: `${thetaPct}% of pool`,
      color: 'var(--chart-threshold)',
      kind: 'dotted',
      title: `Fair-share allowance: ${thetaPct}% of all-user pool traffic`,
    });
  }
  if (dim.minFloor > 0) {
    legItems.push({
      label: `Min floor: ${fmtRate(dim.minFloor, dim.unit)} ${plain.unitLabel}`,
      color: 'var(--waiting)',
      kind: 'dashed',
      title: 'Minimum activity floor: your limit is never lower than this',
    });
  }
  legItems.push({
    label: overloadLabel,
    color: 'var(--bad)',
    kind: 'band',
    title: requireOverload
      ? 'Shaded when the shared pool is returning errors (required to trigger throttling)'
      : 'Shaded when the shared pool is returning errors',
  });
  for (const li of legItems) {
    const item = document.createElement('span');
    item.className = 'uq-legend-pill';
    item.title = li.title;
    const sw = document.createElement('span');
    if (li.kind === 'band') {
      sw.className = 'uq-swatch-band';
    } else {
      sw.className = `uq-swatch-line${
        li.kind === 'dotted'
          ? ' is-dotted'
          : li.kind === 'dashed'
            ? ' is-dashed'
            : ''
      }`;
      sw.style.color = li.color;
    }
    const txt = document.createElement('span');
    txt.textContent = li.label;
    item.append(sw, txt);
    legend.appendChild(item);
  }
  hdr.append(title, legend);

  const pts = sliced.pts;
  const stepMs =
    pts.length >= 2 ? Math.max(60_000, pts[1].tsMs - pts[0].tsMs) : 300_000;
  const hl = state.guardrailHighlight;
  const bandColor =
    hl === 'above_floor' || hl === 'above_share'
      ? 'var(--chart-breach-warn)'
      : 'var(--chart-overload-band)';
  const bandTone: 'warn' | 'bad' =
    hl === 'above_floor' || hl === 'above_share' ? 'warn' : 'bad';
  const bands: TimeseriesBand[] = coalesceRuns(pts, stepMs, (p) =>
    hl === 'all'
      ? p.tripped || (p.overloaded && p.mine > 0)
      : hl === 'overloaded'
        ? p.overloaded
        : hl === 'above_floor'
          ? p.aboveFloor
          : hl === 'above_share'
            ? p.aboveShare
            : p.tripped,
  ).map((run, idx) => ({
    key: `band-${dim.id}-${idx}`,
    startTsMs: run.startTsMs,
    endTsMs: run.endTsMs,
    tone: bandTone,
    color: bandColor,
    minWidthPx: 3,
  }));

  const mineSeries: TimeseriesSeries = {
    key: 'mine',
    label: `Your usage (${plain.unitLabel})`,
    color: 'var(--accent)',
    strokeStyle: 'solid',
    strokeWidth: 2,
    fillArea: true,
    fillOpacity: 0.1,
    points: pts.map((p) => ({tsMs: p.tsMs, value: p.mine})),
  };
  const capSeries: TimeseriesSeries | null =
    thetaPct != null
      ? {
          key: 'share_cap',
          label: `${thetaPct}% of pool`,
          color: 'var(--chart-threshold)',
          strokeStyle: 'dotted',
          strokeWidth: 1.75,
          points: pts.map((p) => ({
            tsMs: p.tsMs,
            value: p.total > 0 ? p.shareCap : null,
          })),
        }
      : null;
  // Render threshold reference line without inline SVG text so `Min floor` never collides with the data curve.
  const thresholds: TimeseriesThreshold[] =
    dim.minFloor > 0
      ? [
          {
            key: `floor-${dim.id}`,
            value: dim.minFloor,
            label: '',
            color: 'var(--waiting)',
            strokeStyle: 'dashed',
            strokeWidth: 1.5,
          },
        ]
      : [];
  const breachFills: TimeseriesBreachFill[] = [
    {
      key: `breach-warn-${dim.id}`,
      seriesKey: 'mine',
      ceilingValues: pts.map((p) => p.effectiveCeiling),
      activeMask: pts.map((p) => p.overBoth && !p.tripped),
      tone: 'warn',
      fillColor: 'var(--chart-breach-warn)',
      strokeColor: 'var(--waiting)',
    },
    {
      key: `breach-bad-${dim.id}`,
      seriesKey: 'mine',
      ceilingValues: pts.map((p) => p.effectiveCeiling),
      activeMask: pts.map((p) => p.tripped),
      tone: 'bad',
      fillColor: 'var(--chart-breach-bad)',
      strokeColor: 'var(--bad)',
      showBreachDots: true,
    },
  ];

  const maxObserved = pts.reduce(
    (m, p) => Math.max(m, p.mine, p.shareCap, p.minFloor),
    dim.minFloor,
  );
  const yMax = niceAxisMax(maxObserved * 1.15);

  let minTs = Infinity;
  let maxTs = -Infinity;
  const byTs = new Map<number, (typeof pts)[number]>();
  for (const pt of pts) {
    byTs.set(pt.tsMs, pt);
    if (Number.isFinite(pt.tsMs) && pt.tsMs > 0) {
      if (pt.tsMs < minTs) minTs = pt.tsMs;
      if (pt.tsMs > maxTs) maxTs = pt.tsMs;
    }
  }
  const xLabels =
    Number.isFinite(minTs) && maxTs > minTs
      ? [
          formatPtDateTime(minTs),
          formatPtTime(Math.round((minTs + maxTs) / 2)),
          formatPtDateTime(maxTs),
        ]
      : Number.isFinite(minTs)
        ? [formatPtDateTime(minTs)]
        : undefined;

  const chart = createTimeseriesChart({
    series: capSeries ? [mineSeries, capSeries] : [mineSeries],
    xLabels,
    yUnit: plain.unitLabel,
    yScale: 'linear',
    yMin: 0,
    yMax,
    yFmt: (v) => fmtRate(v, dim.unit),
    formatTime: formatPtDateTime,
    bands,
    thresholds,
    breachFills,
    height: 200,
    syncGroup: 'guardrail-all3',
    ariaLabel: `${slot.label} ${plain.label} ${sliced.titlePrefix} trend chart`,
    emptyText: `No ${sliced.titlePrefix} ${plain.label.toLowerCase()} samples recorded for ${slot.label}.`,
    formatTooltip: (ctx) => {
      const p =
        (ctx.tsMs != null ? byTs.get(ctx.tsMs) : undefined) ?? pts[ctx.index];
      if (!p) {
        return {title: ctx.timeLabel || ''};
      }
      const gateState = p.tripped
        ? 'Throttled (all 3 conditions met)'
        : p.overBoth
          ? 'Above floor & share (pool healthy)'
          : p.overloaded
            ? 'Pool errors (your usage is safe)'
            : 'Normal';
      const lines = [
        `Your usage: ${fmtRate(p.mine, dim.unit)} ${plain.unitLabel} (${(p.share * 100).toFixed(1)}% of pool)`,
        `Pool total: ${fmtRate(p.total, dim.unit)} ${plain.unitLabel}`,
      ];
      if (thetaPct != null) {
        lines.push(`${thetaPct}% of pool: ${fmtRate(p.shareCap, dim.unit)} ${plain.unitLabel}`);
      }
      if (p.minFloor > 0) {
        lines.push(`Minimum floor: ${fmtRate(p.minFloor, dim.unit)} ${plain.unitLabel}`);
      }
      lines.push(
        p.effectiveCeiling > 0
          ? `Status: ${fmtProx(p.proximity)} of your limit · ${gateState}`
          : `Status: ${gateState}`,
      );
      return {
        title: `${formatPtDateTime(p.tsMs) || ctx.timeLabel} · ${plain.label}`,
        lines,
      };
    },
  });

  wrap.append(hdr, chart);
  return wrap;
}

function shortVerdictInfo(summary: GuardrailSummary): {
  label: string;
  tone: 'ok' | 'warn' | 'bad';
} {
  const info = dangerStateInfo(summary);
  return {
    label: info.label,
    tone: info.tone === 'info' ? 'ok' : info.tone,
  };
}

function makePlainTile(opts: {
  id: string;
  label: string;
  value: string;
  sub: string;
  tone?: 'ok' | 'warn' | 'bad';
  extraEl?: HTMLElement | null;
}): HTMLElement {
  const tile = document.createElement('div');
  tile.className = 'slot-pool-plain-tile';
  tile.dataset.slotPoolTile = opts.id;

  const k = document.createElement('div');
  k.className = 'slot-pool-plain-tile-k';
  k.textContent = opts.label;

  const v = document.createElement('div');
  v.className = `slot-pool-plain-tile-v uq-num${opts.tone ? ` is-${opts.tone}` : ''}`;
  v.textContent = opts.value;

  const sub = document.createElement('div');
  sub.className = 'slot-pool-plain-tile-sub uq-muted uq-num';
  sub.textContent = opts.sub;

  tile.append(k, v, sub);
  if (opts.extraEl) tile.appendChild(opts.extraEl);
  return tile;
}

function buildMinimumFloorCallout(opts: {
  thetaPct: number | null;
  windowSeconds: number;
  qpsFloor: number;
  inFloor: number;
  outFloor: number;
  minUserRequests: number;
  overloadErrorRateThreshold: number | null;
  requireEndpointOverload?: boolean;
}): HTMLElement {
  const box = document.createElement('div');
  box.className = 'slot-pool-floor-callout';
  box.dataset.slotPoolFloorExplainer = '1';

  const title = document.createElement('div');
  title.className = 'slot-pool-floor-callout-title';
  title.textContent = 'How Your Limit & Minimum Activity Floor Work';

  const body = document.createElement('div');
  body.className = 'slot-pool-floor-callout-body uq-muted';
  const winMins = Math.max(1, Math.round(opts.windowSeconds / 60));
  const minReqs = Math.max(0, Math.round(opts.minUserRequests));
  const floorParts: string[] = [];
  if (opts.qpsFloor > 0) floorParts.push(`${fmtRate(opts.qpsFloor, 'QPS')} req/s`);
  if (opts.inFloor > 0) floorParts.push(`${fmtRate(opts.inFloor, 'tok/s')} in tok/s`);
  if (opts.outFloor > 0) floorParts.push(`${fmtRate(opts.outFloor, 'tok/s')} out tok/s`);
  const hasFloor = floorParts.length > 0;
  const floors = floorParts.join(' · ');
  const hasShare = opts.thetaPct != null;
  const limitIntro =
    hasShare && hasFloor
      ? `One limit per metric: the higher of your ${opts.thetaPct}% pool share (fair share) or the minimum floor (${floors}).`
      : hasShare
        ? `One limit per metric: your ${opts.thetaPct}% pool share (fair share).`
        : hasFloor
          ? `One limit per metric: the minimum floor (${floors}).`
          : 'No rate threshold is configured for this slot.';
  const rateCond =
    hasShare && hasFloor
      ? `a rate above both ${opts.thetaPct}% of the pool and its minimum floor`
      : hasShare
        ? `a rate above ${opts.thetaPct}% of the pool`
        : hasFloor
          ? 'a rate above its minimum floor'
          : null;
  const gateClause = formatOverloadGateClause({
    overloadErrorRateThreshold: opts.overloadErrorRateThreshold,
    requireEndpointOverload: opts.requireEndpointOverload,
  });
  const triggerText =
    rateCond == null
      ? ''
      : gateClause == null
        ? ` Throttling triggers when you exceed ${hasShare && hasFloor ? 'both' : 'that limit'}${minReqs > 0 ? ` with at least ${minReqs} requests` : ''} over ${winMins} min.`
        : ` Going over it never throttles you on a healthy pool — throttling triggers only when all hold over ${winMins} min: ${gateClause}, ${minReqs > 0 ? `at least ${minReqs} requests from you, ` : ''}and ${rateCond}.`;
  body.textContent = `${limitIntro}${triggerText}`;

  box.append(title, body);
  return box;
}

function makeSlotSelectorStrip(
  guardrailSlots: readonly SlotRollupItem[],
  slotColors: ReadonlyMap<string, string>,
  summaryMap: ReadonlyMap<string, GuardrailSummary>,
  focusedSlotId: string | null,
  cb: GuardrailViewCallbacks,
): HTMLElement {
  const strip = document.createElement('div');
  strip.className = 'uq-slot-strip';
  strip.setAttribute('role', 'group');
  strip.setAttribute('aria-label', 'Guardrail slots');

  for (const s of guardrailSlots) {
    const isFocused = focusedSlotId === s.slotId;
    const sum = summaryMap.get(s.slotId);
    const pill = document.createElement('button');
    pill.type = 'button';
    pill.className = `slot-pool-quick-pill${isFocused ? ' is-active' : ''}`;
    pill.dataset.slotPill = s.slotId;
    pill.setAttribute('aria-pressed', isFocused ? 'true' : 'false');

    const dot = document.createElement('span');
    dot.className = 'uq-dot';
    dot.style.background = slotColors.get(s.slotId) || 'var(--accent)';

    const name = document.createElement('span');
    name.className = 'slot-pool-quick-name';
    name.textContent = s.label || s.slotId;

    pill.append(dot, name);
    if (sum) {
      const sv = shortVerdictInfo(sum);
      const st = document.createElement('span');
      st.className = `slot-pool-quick-status is-${sv.tone} uq-num`;
      st.textContent =
        sv.tone === 'bad' || sum.verdict === 'SLOT OVERLOADED'
          ? sv.label
          : `${sv.label} ${fmtProx(sum.liveProximity)}`;
      pill.title = `${s.label || s.slotId}: ${sv.label} · ${fmtProx(sum.liveProximity)} of your 5m live limit (${GUARDRAIL_DIM_PLAIN[sum.liveDim].shortLabel}, not % of pool total)`;
      pill.appendChild(st);
    }
    pill.addEventListener('click', () => cb.onSelectSlot(s.slotId));
    strip.appendChild(pill);
  }
  return strip;
}

type CounterDef = {
  id: 'overloaded' | 'above_floor' | 'above_share' | 'tripped';
  count: number;
  label: string;
  sub?: string;
  tip?: string;
  neutral?: boolean;
};

function fmtIntervalDur(buckets: number): string {
  const mins = buckets * 5;
  if (mins === 0) return '0m';
  if (mins < 60) return `${mins}m`;
  const hrs = mins / 60;
  return Number.isInteger(hrs) ? `${hrs}h` : `${hrs.toFixed(1)}h`;
}

function buildCountersGrid(
  counterDefs: readonly CounterDef[],
  totalN: number,
  state: UsageExplorerState,
  cb: GuardrailViewCallbacks,
): HTMLElement {
  const countersGrid = document.createElement('div');
  countersGrid.className = 'uq-counters-grid';
  for (const cd of counterDefs) {
    const active = state.guardrailHighlight === cd.id;
    const btn = document.createElement('button');
    btn.type = 'button';
    btn.className = `uq-counter-btn${active ? ' is-active' : ''}${cd.neutral ? ' is-neutral' : ''}`;
    btn.setAttribute('aria-pressed', active ? 'true' : 'false');
    btn.dataset.guardrailCounter = cd.id;
    btn.dataset.guardrailCounterTone = cd.neutral ? 'neutral' : 'status';
    btn.title =
      cd.tip ||
      `${cd.label}: ${cd.count} of ${totalN} 5-minute intervals in 24h`;
    const val = document.createElement('span');
    val.className = 'uq-counter-val';
    val.textContent = `${fmtIntervalDur(cd.count)} / 24h`;
    const lbl = document.createElement('span');
    lbl.className = 'uq-counter-lbl';
    lbl.textContent = cd.label;
    btn.append(val, lbl);
    if (cd.sub) {
      const sub = document.createElement('span');
      sub.className = 'uq-counter-sub uq-muted uq-num';
      sub.textContent = cd.sub;
      btn.appendChild(sub);
    }
    btn.addEventListener('click', () =>
      cb.onToggleHighlight(active ? 'all' : cd.id),
    );
    countersGrid.appendChild(btn);
  }
  return countersGrid;
}

/** Builds the collapsible Active Agents & Model Variants drawer for a guardrail card. */
export function buildAgentVariantZone4(opts: {
  reqs: number;
  totalTokens: number;
  activeAgents: readonly string[];
  recentAgents?: readonly string[];
  variants: readonly SlotVariantRow[];
  emptyAgentsText: string;
  agentScopeNote?: string;
  exploreSlotId: string;
  switchSlotId: string | null;
  host: UsageQuotaHostAdapter;
  cb: GuardrailViewCallbacks;
}): HTMLElement {
  const {
    reqs,
    totalTokens,
    activeAgents,
    recentAgents,
    variants,
    emptyAgentsText,
    agentScopeNote,
    exploreSlotId,
    switchSlotId,
    host,
    cb,
  } = opts;
  const zone4 = document.createElement('div');
  zone4.className = 'uq-card';
  zone4.dataset.guardrailZone = '4';
  const z4Hdr = document.createElement('div');
  z4Hdr.className = 'uq-card-hdr';
  const z4Title = document.createElement('strong');
  z4Title.textContent = `Your Agents & Variant Spend (${reqs} reqs · ${host.fmtCompact(totalTokens)} tok / 24h)`;
  const z4Actions = document.createElement('div');
  z4Actions.className = 'uq-actions-row';
  z4Actions.appendChild(
    createButton({
      label: 'Explore in Usage →',
      variant: 'tonal',
      size: 'sm',
      onClick: () => cb.onExploreSlotUsage(exploreSlotId),
    }),
  );
  if (switchSlotId != null) {
    z4Actions.appendChild(
      createButton({
        label: 'Switch Agents…',
        variant: 'ghost',
        size: 'sm',
        onClick: () => cb.onSwitchAgents(switchSlotId),
      }),
    );
  }
  z4Hdr.append(z4Title, z4Actions);

  const split = document.createElement('div');
  split.className = 'uq-split';
  const agentsBox = document.createElement('div');
  agentsBox.className = 'uq-stack';
  const agLbl = document.createElement('span');
  agLbl.className = 'uq-ctrl-lbl';
  agLbl.textContent = `Your local agents active now (${activeAgents.length})`;
  const agScope = document.createElement('span');
  agScope.className = 'uq-muted';
  agScope.dataset.guardrailAgentScope = '1';
  agScope.textContent = agentScopeNote?.trim() || DEFAULT_AGENT_SCOPE_NOTE;
  const agRow = document.createElement('div');
  agRow.className = 'uq-actions-row';
  if (activeAgents.length) {
    for (const ag of activeAgents) {
      agRow.appendChild(createBadge(ag, {variant: 'state', state: 'working'}));
    }
  } else {
    const emptyAg = document.createElement('span');
    emptyAg.className = 'uq-muted';
    emptyAg.textContent = emptyAgentsText;
    agRow.appendChild(emptyAg);
  }
  agentsBox.append(agLbl, agScope, agRow);

  const recentList = recentAgents ?? [];
  const activeSet = new Set(activeAgents);
  const historicalOnly = recentList.filter((ag) => !activeSet.has(ag));
  if (historicalOnly.length > 0) {
    const histLbl = document.createElement('span');
    histLbl.className = 'uq-ctrl-lbl';
    histLbl.textContent = `Your agents seen in last 24h (${recentList.length})`;
    const histRow = document.createElement('div');
    histRow.className = 'uq-actions-row';
    histRow.dataset.guardrailRecentAgents = '1';
    for (const ag of historicalOnly) {
      histRow.appendChild(createBadge(ag, {variant: 'pill'}));
    }
    agentsBox.append(histLbl, histRow);
  }

  const varBox = document.createElement('div');
  varBox.className = 'uq-stack uq-table-wrap';
  const varLbl = document.createElement('span');
  varLbl.className = 'uq-ctrl-lbl';
  varLbl.textContent = 'By Variant (24h)';
  varBox.appendChild(varLbl);
  if (variants.length) {
    interface VarRow extends Record<string, unknown> {
      model: string;
      reqs: string;
      tokens: string;
      errs: string;
    }
    varBox.appendChild(
      createTable({
        columns: [
          {key: 'model', label: 'Variant'},
          {key: 'reqs', label: 'Reqs', numeric: true},
          {key: 'tokens', label: 'Tokens', numeric: true},
          {key: 'errs', label: '429s', numeric: true},
        ],
        rows: variants.map(
          (v): VarRow => ({
            model: v.model,
            reqs: host.fmtCompact(v.reqs),
            tokens: host.fmtCompact(v.totalTokens),
            errs: String(v.errors429 || 0),
          }),
        ),
      }),
    );
  } else {
    const emptyVar = document.createElement('span');
    emptyVar.className = 'uq-muted';
    emptyVar.textContent = 'No variant breakdown recorded in the last 24h.';
    varBox.appendChild(emptyVar);
  }

  split.append(agentsBox, varBox);
  zone4.append(z4Hdr, split);
  return zone4;
}

/** Optional presentation flags when embedding the guardrail view inside the unified Shared Model Slots tab. */
export interface RenderGuardrailViewOptions {
  hideSlotPills?: boolean;
  nested?: boolean;
  nowMs?: number;
  perSource?: Record<string, UsageSummaryEntityRow>;
}

function fmtCompactCount(v: number, host: UsageQuotaHostAdapter): string {
  if (!Number.isFinite(v)) return '—';
  if (v === 0) return '0';
  if (Math.abs(v) < 10) return Number.isInteger(v) ? String(v) : v.toFixed(1);
  return host.fmtCompact(v);
}

function buildLayer2MetricBreakdown(
  slot: SlotRollupItem,
  summary: GuardrailSummary,
  winId: SlotPoolIntervalId,
  host: UsageQuotaHostAdapter,
  perSource?: Record<string, UsageSummaryEntityRow>,
): HTMLElement {
  const box = document.createElement('div');
  box.className = 'slot-pool-layer2-metrics uq-table-wrap';
  box.dataset.slotPoolLayer2Metrics = slot.slotId;

  const winTitle =
    winId === '5m' ? '5m live' : winId === 'peak_hour' ? 'Peak Hr' : winId;
  const epName = shortEndpointName(slot);
  const yoursLabel = formatCombinedYoursLabel([slot], perSource);

  const hdr = document.createElement('div');
  hdr.className = 'slot-pool-layer2-metrics-hdr';
  const title = document.createElement('strong');
  title.textContent = `${slot.label || slot.slotId} · ${winTitle} Metrics vs Your Limit & Pool Total`;
  const sub = document.createElement('span');
  sub.className = 'uq-muted';
  sub.textContent = `${yoursLabel}${epName ? ` · Endpoint: ${epName}` : ''}`;
  hdr.append(title, sub);
  box.appendChild(hdr);

  const gb = slot.guardrailBounds!;
  const hasEndpoint = gb.endpointSource !== 'unavailable';

  interface L2Row extends Record<string, unknown> {
    id: string;
    metric: string;
    yours: string;
    threshold: string;
    total: string;
    pct: string;
  }

  const rows: L2Row[] = [];
  const winRates = computeWindowRateSummary(slot, summary, winId);
  for (const [dimId, lbl] of [
    ['qps', `QPS (${winTitle})`],
    ['input_tps', `Input tok/s (${winTitle})`],
    ['output_tps', `Output tok/s (${winTitle})`],
  ] as const) {
    const d = winRates.dims[dimId];
    const thetaPct = resolveThresholdPct(d.theta);
    const hasCap = Number.isFinite(d.effCap) && d.effCap > 0;
    const basis = d.floorDriven || thetaPct == null ? 'Floor' : `${thetaPct}% pool`;
    rows.push({
      id: dimId,
      metric: lbl,
      yours: `${fmtRate(d.mine, d.unit)}`,
      threshold: hasCap ? `${fmtRate(d.effCap, d.unit)} (${basis})` : '—',
      total: hasEndpoint ? `${fmtRate(d.total, d.unit)}` : '—',
      pct: hasCap ? fmtProx(d.proximity) : '—',
    });
  }

  const latestPt = gb.latest ?? gb.series24h[gb.series24h.length - 1] ?? null;
  const errGatePct =
    gb.bounds?.requireEndpointOverload === false
      ? null
      : resolveThresholdPct(gb.bounds?.overloadErrorRateThreshold);
  const errThreshStr = errGatePct != null ? `${errGatePct}% ovl` : '—';
  const poolErrStr =
    hasEndpoint && latestPt ? `${latestPt.overloadErrorPct.toFixed(1)}%` : '—';

  const telInfo = slot.slotTelemetry;
  const telWin =
    winId !== '5m' && telInfo
      ? pickTelemetryWindow(telInfo, winId as SlotTelemetryWindowId)
      : null;
  const winTag = winId === 'peak_hour' ? 'Peak 1h' : winId;
  const pctVsShare = (uv: number, sv: number, ok: boolean): string =>
    !ok || sv <= 0 ? '—' : fmtProx(uv / sv);

  if (winId === '5m') {
    const live5m = computeLive5mTotals(slot);
    if (live5m) {
      const sp = live5m.sharePct;
      rows.push({
        id: 'requests_5m',
        metric: 'Requests (5m)',
        yours: live5m.hasUser ? fmtCompactCount(live5m.userRequests, host) : '—',
        threshold: live5m.hasPoolReq
          ? `${fmtCompactCount(live5m.shareRequests, host)} (${sp}%)`
          : '—',
        total: live5m.hasPoolReq
          ? fmtCompactCount(live5m.poolRequests, host)
          : '—',
        pct: pctVsShare(
          live5m.userRequests,
          live5m.shareRequests,
          live5m.hasUser && live5m.hasPoolReq,
        ),
      });
      rows.push({
        id: 'tokens_total_5m',
        metric: 'Total Tokens (5m)',
        yours: live5m.hasUser
          ? fmtCompactCount(live5m.userTotalTokens, host)
          : '—',
        threshold: live5m.hasPoolTokens
          ? `${fmtCompactCount(live5m.shareTotalTokens, host)} (${sp}%)`
          : '—',
        total: live5m.hasPoolTokens
          ? fmtCompactCount(live5m.poolTotalTokens, host)
          : '—',
        pct: pctVsShare(
          live5m.userTotalTokens,
          live5m.shareTotalTokens,
          live5m.hasUser && live5m.hasPoolTokens,
        ),
      });
      const cacheSub =
        live5m.hasUser &&
        live5m.userTokensIn > 0 &&
        live5m.userTokensCached != null
          ? ` (${fmtCompactCount(live5m.userTokensCached, host)} cached${live5m.userCacheHitPct != null ? ` · ${live5m.userCacheHitPct.toFixed(0)}%` : ''})`
          : '';
      rows.push({
        id: 'tokens_in_5m',
        metric: 'Input / Cached (5m)',
        yours: live5m.hasUser
          ? `${fmtCompactCount(live5m.userTokensIn, host)}${cacheSub}`
          : '—',
        threshold: live5m.hasPoolIn
          ? `${fmtCompactCount(live5m.shareTokensIn, host)} (${sp}%)`
          : '—',
        total: live5m.hasPoolIn
          ? `${fmtCompactCount(live5m.poolTokensIn, host)}${live5m.poolCacheHitPct != null ? ` (${live5m.poolCacheHitPct.toFixed(0)}% hit)` : ''}`
          : '—',
        pct: pctVsShare(
          live5m.userTokensIn,
          live5m.shareTokensIn,
          live5m.hasUser && live5m.hasPoolIn,
        ),
      });
      rows.push({
        id: 'tokens_out_5m',
        metric: 'Output + Thinking (5m)',
        yours: live5m.hasUser
          ? fmtCompactCount(live5m.userTokensOut, host)
          : '—',
        threshold: live5m.hasPoolOut
          ? `${fmtCompactCount(live5m.shareTokensOut, host)} (${sp}%)`
          : '—',
        total: live5m.hasPoolOut
          ? fmtCompactCount(live5m.poolTokensOut, host)
          : '—',
        pct: pctVsShare(
          live5m.userTokensOut,
          live5m.shareTokensOut,
          live5m.hasUser && live5m.hasPoolOut,
        ),
      });
      const e429 = live5m.userErrors429;
      const errStatus = latestPt?.endpointOverloaded
        ? e429 != null && e429 > 0
          ? `Overloaded · ${fmtCompactCount(e429, host)} 429s`
          : 'Overloaded'
        : e429 != null && e429 > 0
          ? `${fmtCompactCount(e429, host)} 429s`
          : 'OK';
      rows.push({
        id: 'errors_429_5m',
        metric: 'Errors / 429s (5m)',
        yours: e429 != null ? fmtCompactCount(e429, host) : '—',
        threshold: errThreshStr,
        total: poolErrStr,
        pct: errStatus,
      });
    } else {
      for (const [id, metric] of [
        ['requests_5m', 'Requests (5m)'],
        ['tokens_total_5m', 'Total Tokens (5m)'],
        ['tokens_in_5m', 'Input / Cached (5m)'],
        ['tokens_out_5m', 'Output + Thinking (5m)'],
      ] as const) {
        rows.push({id, metric, yours: '—', threshold: '—', total: '—', pct: '—'});
      }
      rows.push({
        id: 'errors_429_5m',
        metric: 'Errors / 429s (5m)',
        yours: '—',
        threshold: errThreshStr,
        total: poolErrStr,
        pct: latestPt?.endpointOverloaded ? 'Overloaded' : 'OK',
      });
    }
  } else if (telWin && telInfo) {
    const u = telWin.user;
    const fs = telWin.fairShare;
    const p = telWin.pool;
    const sharePct = Math.round((telInfo.fairShareFraction || 0.25) * 100);
    const hasUser =
      telWin.userObservedHours != null
        ? telWin.userObservedHours > 0
        : telInfo.status !== 'unavailable' || u.requests > 0;
    const hasPoolReq =
      telWin.poolObservedHours != null
        ? telWin.poolObservedHours > 0
        : telInfo.status !== 'unavailable' || p.requests > 0;
    const hasPoolIn =
      telWin.poolInObservedHours != null
        ? telWin.poolInObservedHours > 0
        : telInfo.status !== 'unavailable' || p.tokensIn > 0;
    const hasPoolOut =
      telWin.poolOutObservedHours != null
        ? telWin.poolOutObservedHours > 0
        : telInfo.status !== 'unavailable' || p.tokensOut > 0;
    const hasPoolThink =
      telWin.poolThinkObservedHours != null
        ? telWin.poolThinkObservedHours > 0
        : telInfo.status !== 'unavailable' || p.tokensThought > 0;
    const hasPoolDen =
      telWin.poolDeniedObservedHours != null
        ? telWin.poolDeniedObservedHours > 0
        : telInfo.status !== 'unavailable' || p.denied429 > 0;

    rows.push({
      id: `requests_${winTag}`,
      metric: `Requests (${winTag})`,
      yours: hasUser ? fmtCompactCount(u.requests, host) : '—',
      threshold: hasPoolReq
        ? `${fmtCompactCount(fs.requests, host)} (${sharePct}%)`
        : '—',
      total: hasPoolReq ? fmtCompactCount(p.requests, host) : '—',
      pct: pctVsShare(u.requests, fs.requests, hasUser && hasPoolReq),
    });
    rows.push({
      id: `tokens_total_${winTag}`,
      metric: `Total Tokens (${winTag})`,
      yours: hasUser ? fmtCompactCount(u.totalTokens, host) : '—',
      threshold:
        hasPoolIn && hasPoolOut
          ? `${fmtCompactCount(fs.totalTokens, host)} (${sharePct}%)`
          : '—',
      total:
        hasPoolIn && hasPoolOut ? fmtCompactCount(p.totalTokens, host) : '—',
      pct: pctVsShare(
        u.totalTokens,
        fs.totalTokens,
        hasUser && hasPoolIn && hasPoolOut,
      ),
    });
    const cacheSub =
      hasUser && u.tokensIn > 0
        ? ` (${fmtCompactCount(u.tokensCached, host)} cached${u.cacheHitPct != null ? ` · ${u.cacheHitPct.toFixed(0)}%` : ''})`
        : '';
    rows.push({
      id: `tokens_in_${winTag}`,
      metric: `Input / Cached (${winTag})`,
      yours: hasUser ? `${fmtCompactCount(u.tokensIn, host)}${cacheSub}` : '—',
      threshold: hasPoolIn
        ? `${fmtCompactCount(fs.tokensIn, host)} (${sharePct}%)`
        : '—',
      total: hasPoolIn
        ? `${fmtCompactCount(p.tokensIn, host)}${p.cacheHitPct != null ? ` (${p.cacheHitPct.toFixed(0)}% hit)` : ''}`
        : '—',
      pct: pctVsShare(u.tokensIn, fs.tokensIn, hasUser && hasPoolIn),
    });
    rows.push({
      id: `tokens_out_${winTag}`,
      metric: `Output + Thinking (${winTag})`,
      yours: hasUser
        ? fmtCompactCount(u.tokensOut + u.tokensThought, host)
        : '—',
      threshold:
        hasPoolOut && hasPoolThink
          ? `${fmtCompactCount(fs.tokensOut + fs.tokensThought, host)} (${sharePct}%)`
          : '—',
      total:
        hasPoolOut && hasPoolThink
          ? fmtCompactCount(p.tokensOut + p.tokensThought, host)
          : '—',
      pct: pctVsShare(
        u.tokensOut + u.tokensThought,
        fs.tokensOut + fs.tokensThought,
        hasUser && hasPoolOut && hasPoolThink,
      ),
    });
    const errStatus = latestPt?.endpointOverloaded
      ? hasUser && u.errors429 > 0
        ? `Overloaded · ${fmtCompactCount(u.errors429, host)} 429s`
        : 'Overloaded'
      : hasUser && u.errors429 > 0
        ? `${fmtCompactCount(u.errors429, host)} 429s`
        : 'OK';
    rows.push({
      id: `errors_429_${winTag}`,
      metric: `Errors / 429s (${winTag})`,
      yours: hasUser ? fmtCompactCount(u.errors429, host) : '—',
      threshold: errThreshStr,
      total: hasPoolDen
        ? `${fmtCompactCount(p.denied429, host)} (${poolErrStr})`
        : poolErrStr,
      pct: errStatus,
    });
  } else {
    const local = winId === '1h' ? slot.mine1h : slot.mine24h;
    const lbl = winId === '1h' ? '1h' : '24h';
    rows.push({
      id: `requests_${lbl}`,
      metric: `Requests (${lbl})`,
      yours: fmtCompactCount(local.reqs, host),
      threshold: '—',
      total: '—',
      pct: '—',
    });
    rows.push({
      id: `tokens_total_${lbl}`,
      metric: `Total Tokens (${lbl})`,
      yours: fmtCompactCount(local.totalTokens, host),
      threshold: '—',
      total: '—',
      pct: '—',
    });
    rows.push({
      id: `tokens_in_${lbl}`,
      metric: `Input / Cached (${lbl})`,
      yours: `${fmtCompactCount(local.tokensIn, host)} (${fmtCompactCount(local.tokensCached, host)} cached)`,
      threshold: '—',
      total: '—',
      pct: '—',
    });
    rows.push({
      id: `tokens_out_${lbl}`,
      metric: `Output + Thinking (${lbl})`,
      yours: fmtCompactCount(local.tokensOut + local.tokensThought, host),
      threshold: '—',
      total: '—',
      pct: '—',
    });
    rows.push({
      id: `errors_429_${lbl}`,
      metric: `Errors / 429s (${lbl} local)`,
      yours: fmtCompactCount(local.errors429, host),
      threshold: errThreshStr,
      total: poolErrStr,
      pct: latestPt?.endpointOverloaded ? 'Overloaded' : 'OK',
    });
  }

  box.appendChild(
    createTable({
      columns: [
        {key: 'metric', label: 'Metric'},
        {key: 'yours', label: 'Yours (totaled)', numeric: true},
        {key: 'threshold', label: 'Your Limit', numeric: true},
        {key: 'total', label: 'Pool Total', numeric: true},
        {key: 'pct', label: '% of Limit', numeric: true},
      ],
      rows,
      getKey: (r) => r.id,
    }),
  );
  return box;
}

function buildLayer2EndpointBreakdown(
  slot: SlotRollupItem,
  summary: GuardrailSummary,
  winId: SlotPoolIntervalId,
  host: UsageQuotaHostAdapter,
  perSource?: Record<string, UsageSummaryEntityRow>,
): HTMLElement | null {
  const eps = (slot.byEndpoint || []).filter(
    (e) =>
      e.endpoint &&
      (e.mine1h.reqs > 0 ||
        e.mine24h.reqs > 0 ||
        e.mine1h.totalTokens > 0 ||
        e.mine24h.totalTokens > 0 ||
        (e.allUsers?.reqs1h ?? 0) > 0 ||
        (e.allUsers?.reqs24h ?? 0) > 0 ||
        (e.allUsers?.tokens24h ?? 0) > 0),
  );
  if (!eps.length) return null;

  const use1h = winId === '5m' || winId === '1h';
  const has24hTotals = eps.some(
    (e) => e.allUsers?.reqs24h != null || e.allUsers?.tokens24h != null,
  );
  const show1h = use1h || !has24hTotals;
  const winTag = show1h ? '1h' : '24h';
  const rawTheta = summary.dims.qps.theta;
  const rawTelShare = slot.slotTelemetry?.fairShareFraction;
  const shareFrac =
    resolveThresholdPct(rawTheta) != null
      ? rawTheta
      : resolveThresholdPct(rawTelShare) != null
        ? (rawTelShare as number)
        : 0;
  const sharePct = resolveThresholdPct(shareFrac);
  const qpsFloor = Number.isFinite(summary.dims.qps.minFloor) && summary.dims.qps.minFloor > 0
    ? summary.dims.qps.minFloor
    : 0;
  const inTpsFloor =
    Number.isFinite(summary.dims.input_tps.minFloor) && summary.dims.input_tps.minFloor > 0
      ? summary.dims.input_tps.minFloor
      : 0;
  const hasAnyFloor = qpsFloor > 0 || inTpsFloor > 0;
  const winSecs = show1h ? 3_600 : 86_400;
  const epName = shortEndpointName(slot);
  const yoursLabel = formatCombinedYoursLabel([slot], perSource);

  const sorted = [...eps].sort((a, b) => {
    const am = show1h ? a.mine1h.reqs : a.mine24h.reqs;
    const bm = show1h ? b.mine1h.reqs : b.mine24h.reqs;
    if (bm !== am) return bm - am;
    const at = show1h
      ? (a.allUsers?.reqs1h ?? 0)
      : (a.allUsers?.reqs24h ?? a.allUsers?.reqs1h ?? 0);
    const bt = show1h
      ? (b.allUsers?.reqs1h ?? 0)
      : (b.allUsers?.reqs24h ?? b.allUsers?.reqs1h ?? 0);
    return bt - at || a.endpoint.localeCompare(b.endpoint);
  });

  interface EpRow extends Record<string, unknown> {
    id: string;
    endpoint: string;
    yours: string;
    threshold: string;
    total: string;
    pct: string;
  }

  const rows: EpRow[] = [];
  for (const ep of sorted) {
    const mine = show1h ? ep.mine1h : ep.mine24h;
    const all = ep.allUsers;
    const totalReqs = show1h ? (all?.reqs1h ?? null) : (all?.reqs24h ?? null);
    const totalTok = !show1h ? (all?.tokens24h ?? null) : null;
    const mineQps = mine.reqs / winSecs;
    const totalQps = totalReqs != null ? totalReqs / winSecs : null;
    const shareReqs = totalReqs != null ? totalReqs * shareFrac : null;
    const shareTok = totalTok != null ? totalTok * shareFrac : null;

    const yoursParts = [`${fmtCompactCount(mine.reqs, host)} req`];
    if (show1h && mine.reqs > 0) {
      yoursParts.push(`${fmtRate(mineQps, 'QPS')} req/s`);
    }
    if (mine.totalTokens > 0 || totalTok != null) {
      yoursParts.push(`${fmtCompactCount(mine.totalTokens, host)} tok`);
    }
    if (mine.errors429 > 0) {
      yoursParts.push(`${fmtCompactCount(mine.errors429, host)} 429s`);
    }

    let threshTxt = '—';
    let pctTxt = '—';
    if (shareReqs != null && totalQps != null) {
      const shareQps = totalQps * shareFrac;
      const floorDriven = sharePct == null || (qpsFloor > 0 && shareQps < qpsFloor);
      const effReqs = floorDriven ? qpsFloor * winSecs : shareReqs;
      const tParts: string[] = [];
      let reqRatio: number | null = null;
      if (effReqs > 0) {
        const basis = floorDriven ? 'Floor' : `${sharePct}%`;
        tParts.push(`${fmtCompactCount(effReqs, host)} req (${basis})`);
        reqRatio = mine.reqs / effReqs;
      }
      let tokRatio: number | null = null;
      if (shareTok != null && totalTok != null && totalTok > 0) {
        const shareTokRate = shareTok / winSecs;
        const tokFloorDriven = sharePct == null || (inTpsFloor > 0 && shareTokRate < inTpsFloor);
        const effTok = tokFloorDriven ? inTpsFloor * winSecs : shareTok;
        if (effTok > 0) {
          const showTokBasis = tParts.length === 0 || tokFloorDriven !== floorDriven;
          tParts.push(
            `${fmtCompactCount(effTok, host)} tok${showTokBasis ? ` (${tokFloorDriven ? 'Floor' : `${sharePct}%`})` : ''}`,
          );
          tokRatio = mine.totalTokens / effTok;
        }
      }
      if (tParts.length > 0) {
        threshTxt = tParts.join(' · ');
        pctTxt = fmtProx(Math.max(reqRatio ?? 0, tokRatio ?? 0));
      }
    }

    const totalParts: string[] = [];
    if (totalReqs != null) {
      totalParts.push(`${fmtCompactCount(totalReqs, host)} req`);
      if (show1h && totalQps != null && totalQps > 0) {
        totalParts.push(`${fmtRate(totalQps, 'QPS')} req/s`);
      }
    }
    if (totalTok != null) {
      totalParts.push(`${fmtCompactCount(totalTok, host)} tok`);
    }
    const errPct = (all?.capacity429Pct ?? 0) + (all?.errors5xxPct ?? 0);
    if (errPct >= 0.1) {
      totalParts.push(`${errPct.toFixed(errPct >= 10 ? 0 : 1)}% err`);
    }

    rows.push({
      id: ep.endpoint,
      endpoint: ep.endpoint,
      yours: yoursParts.join(' · '),
      threshold: threshTxt,
      total: totalParts.length ? totalParts.join(' · ') : '—',
      pct: pctTxt,
    });
  }

  // Pooled total row so the user sees how per-endpoint figures roll up to the shared pool guardrail.
  const sumMineReqs = sorted.reduce(
    (s, e) => s + (show1h ? e.mine1h.reqs : e.mine24h.reqs),
    0,
  );
  const sumMineTok = sorted.reduce(
    (s, e) => s + (show1h ? e.mine1h.totalTokens : e.mine24h.totalTokens),
    0,
  );
  const anyAllReqs = sorted.some((e) =>
    show1h ? e.allUsers?.reqs1h != null : e.allUsers?.reqs24h != null,
  );
  const sumAllReqs = sorted.reduce(
    (s, e) =>
      s + (show1h ? (e.allUsers?.reqs1h ?? 0) : (e.allUsers?.reqs24h ?? 0)),
    0,
  );
  const anyAllTok =
    !show1h && sorted.some((e) => e.allUsers?.tokens24h != null);
  const sumAllTok = !show1h
    ? sorted.reduce((s, e) => s + (e.allUsers?.tokens24h ?? 0), 0)
    : 0;
  if (sorted.length > 1 && anyAllReqs) {
    const shareReqs = sumAllReqs * shareFrac;
    const floorReqs = qpsFloor > 0 ? qpsFloor * winSecs : 0;
    const floorDriven = sharePct == null || floorReqs > shareReqs;
    const effReqs = Math.max(shareReqs, floorReqs);
    const tParts: string[] = [];
    let reqRatio: number | null = null;
    if (effReqs > 0) {
      tParts.push(
        `${fmtCompactCount(effReqs, host)} req (${floorDriven ? 'Floor' : `${sharePct}%`})`,
      );
      reqRatio = sumMineReqs / effReqs;
    }
    let tokRatio: number | null = null;
    if (anyAllTok && sumAllTok > 0) {
      const shareTok = sumAllTok * shareFrac;
      const floorTok = inTpsFloor > 0 ? inTpsFloor * winSecs : 0;
      const tokFloorDriven = sharePct == null || floorTok > shareTok;
      const effTok = Math.max(shareTok, floorTok);
      if (effTok > 0) {
        const showTokBasis = tParts.length === 0 || tokFloorDriven !== floorDriven;
        tParts.push(
          `${fmtCompactCount(effTok, host)} tok${showTokBasis ? ` (${tokFloorDriven ? 'Floor' : `${sharePct}%`})` : ''}`,
        );
        tokRatio = sumMineTok / effTok;
      }
    }
    const yParts = [`${fmtCompactCount(sumMineReqs, host)} req`];
    if (sumMineTok > 0 || anyAllTok) {
      yParts.push(`${fmtCompactCount(sumMineTok, host)} tok`);
    }
    const pParts = [`${fmtCompactCount(sumAllReqs, host)} req`];
    if (anyAllTok) {
      pParts.push(`${fmtCompactCount(sumAllTok, host)} tok`);
    }
    rows.push({
      id: '__all_endpoints__',
      endpoint: `All endpoints (${sorted.length})`,
      yours: yParts.join(' · '),
      threshold: tParts.length > 0 ? tParts.join(' · ') : '—',
      total: pParts.join(' · '),
      pct: tParts.length > 0 ? fmtProx(Math.max(reqRatio ?? 0, tokRatio ?? 0)) : '—',
    });
  }

  const box = document.createElement('div');
  box.className = 'slot-pool-layer2-metrics slot-pool-layer2-endpoints uq-table-wrap';
  box.dataset.slotPoolLayer2Endpoints = slot.slotId;

  const hdr = document.createElement('div');
  hdr.className = 'slot-pool-layer2-metrics-hdr';
  const title = document.createElement('strong');
  title.textContent = `${slot.label || slot.slotId} · By Endpoint (${winTag})`;
  const sub = document.createElement('span');
  sub.className = 'uq-muted';
  const basisLabel =
    sharePct != null && hasAnyFloor
      ? `${sharePct}% / Floor`
      : sharePct != null
        ? `${sharePct}% share`
        : hasAnyFloor
          ? 'Floor'
          : '';
  sub.textContent = `${yoursLabel}${epName ? ` · Shared pool: ${epName}` : ''}${basisLabel ? ` · ${basisLabel}` : ''}`;
  hdr.append(title, sub);
  box.appendChild(hdr);

  box.appendChild(
    createTable({
      columns: [
        {key: 'endpoint', label: 'Endpoint'},
        {key: 'yours', label: 'Yours (totaled)', numeric: true},
        {key: 'threshold', label: 'Your Limit', numeric: true},
        {key: 'total', label: 'Endpoint Total', numeric: true},
        {key: 'pct', label: '% of Limit', numeric: true},
      ],
      rows,
      getKey: (r) => r.id,
    }),
  );
  return box;
}

export function renderGuardrailView(
  slots: readonly SlotRollupItem[],
  state: UsageExplorerState,
  host: UsageQuotaHostAdapter,
  cb: GuardrailViewCallbacks,
  opts?: RenderGuardrailViewOptions,
): HTMLElement {
  const root = document.createElement('div');
  root.className = 'uq-stack';
  if (opts?.nested) {
    root.dataset.guardrailSection = '1';
  } else {
    root.dataset.usageMode = 'guardrails';
  }

  const guardrailSlots = slots.filter((s) => s.guardrailBounds != null);
  if (!guardrailSlots.length) {
    root.appendChild(
      createStateCard({
        state: 'empty',
        title: 'No shared slot limits reported yet',
        message:
          'Shared slot details appear here once telemetry collects limit bounds.',
      }),
    );
    return root;
  }

  const slotColors = new Map<string, string>();
  slots.forEach((s, idx) => {
    slotColors.set(s.slotId, SLOT_POOL_PALETTE[idx % SLOT_POOL_PALETTE.length]);
  });
  const summaryMap = new Map<string, GuardrailSummary>();
  for (const s of guardrailSlots) {
    summaryMap.set(s.slotId, computeGuardrailSummary(s.guardrailBounds!));
  }

  const activeSlot =
    resolveFocusedSlot(guardrailSlots, state.focus) ?? guardrailSlots[0];

  if (!opts?.hideSlotPills && !opts?.nested && guardrailSlots.length > 1) {
    root.appendChild(
      makeSlotSelectorStrip(
        guardrailSlots,
        slotColors,
        summaryMap,
        activeSlot.slotId,
        cb,
      ),
    );
  }

  // Focused Single-Slot Layer 2 Plain-English Card
  const gb = activeSlot.guardrailBounds!;
  const summary = summaryMap.get(activeSlot.slotId)!;
  const color = slotColors.get(activeSlot.slotId) || 'var(--accent)';
  const singleState = shortVerdictInfo(summary);
  const hasEndpoint = gb.endpointSource !== 'unavailable';

  const card = document.createElement('div');
  card.className = 'uq-card slot-pool-layer2-card';
  card.dataset.slotPoolSelectedCard = activeSlot.slotId;

  const hdr = document.createElement('div');
  hdr.className = 'uq-card-hdr';
  const titleWrap = document.createElement('div');
  titleWrap.className = 'uq-actions-row';
  const dot = document.createElement('span');
  dot.className = 'uq-dot';
  dot.style.background = color;
  const slotHeading = document.createElement('strong');
  slotHeading.textContent = activeSlot.label || activeSlot.slotId;
  const verdictBadge = createBadge(singleState.label, {
    variant: 'state',
    state: singleState.tone,
  });
  verdictBadge.dataset.guardrailVerdict = summary.verdict;
  titleWrap.append(dot, slotHeading, verdictBadge);

  const rawPath = activeSlot.endpoint || gb.endpointKey || '';
  const pathLabel =
    activeSlot.servingPathDisplay ||
    activeSlot.endpointDisplay ||
    rawPath.split('/').filter(Boolean).pop() ||
    rawPath;
  if (pathLabel) {
    const pathBadge = createBadge(pathLabel, {variant: 'pill'});
    pathBadge.classList.add('slot-pool-layer2-path', 'uq-mono');
    titleWrap.appendChild(pathBadge);
  }

  const slotLinks = [...activeSlot.sourceLinks, ...gb.sourceLinks];
  const promotedBtns = buildPromotedMonitoringButtons(slotLinks);
  hdr.appendChild(titleWrap);
  if (promotedBtns) hdr.appendChild(promotedBtns);
  card.appendChild(hdr);

  const winId: SlotPoolIntervalId = state.slotPoolTelemetryWin || '24h';
  const winRates = computeWindowRateSummary(activeSlot, summary, winId);
  const ld = summary.dims[winRates.dominantDim];
  const wd = winRates.dims[winRates.dominantDim];
  const ldPlain = GUARDRAIL_DIM_PLAIN[ld.id];
  const thetaPct = resolveThresholdPct(wd.theta);
  const effCap = wd.effCap;
  const winDisplayLabel = winId === '5m' ? 'recent 5m' : winRates.winLabel;

  const rateSub =
    (summary.verdict === 'SLOT OVERLOADED' && winRates.proximity === 0
      ? '0% of your limit · pool errors are from other users'
      : `${fmtProx(winRates.proximity)} of your limit (${winDisplayLabel}) · 24h peak ${fmtProx(summary.peakProximity)}`) +
    ` · Pool total: ${hasEndpoint ? `${fmtRate(wd.total, wd.unit)} ${ldPlain.unitLabel}` : '—'}`;

  const bounds = gb.bounds;
  const limitBasis = formatLimitBasis(
    {
      ...ld,
      nowVal: wd.mine,
      nowTotal: wd.total,
      nowShareCap: wd.shareCap,
      nowProximity: wd.proximity,
      minFloor: wd.minFloor,
      theta: wd.theta,
    },
    hasEndpoint,
    {
      totalLabel: `${fmtRate(wd.total, wd.unit)} ${ldPlain.unitLabel}`,
      shareCapLabel: `${fmtRate(wd.shareCap, wd.unit)} ${ldPlain.unitLabel}`,
      floorLabel: `${fmtRate(wd.minFloor, wd.unit)} ${ldPlain.unitLabel}`,
    },
  );
  const limitTriggerEl = document.createElement('div');
  limitTriggerEl.className = 'slot-pool-plain-tile-sub uq-muted';
  limitTriggerEl.dataset.slotPoolTriggerNote = '1';
  limitTriggerEl.textContent = formatThrottleTriggerNote(bounds);

  const activeNow = slotActiveAgentsNow(activeSlot);
  const recent24h = slotRecentAgents24h(activeSlot);
  const agentScopeNote = resolveAgentScopeNote([activeSlot]);
  const whoActions = document.createElement('div');
  whoActions.className = 'slot-pool-tile-actions';
  whoActions.append(
    createButton({
      label: 'Explore usage →',
      variant: 'ghost',
      size: 'sm',
      onClick: () => cb.onExploreSlotUsage(activeSlot.slotId),
    }),
    createButton({
      label: 'Switch agents…',
      variant: 'ghost',
      size: 'sm',
      onClick: () => cb.onSwitchAgents(activeSlot.slotId),
    }),
  );

  const tilesGrid = document.createElement('div');
  tilesGrid.className = 'slot-pool-plain-tiles';
  tilesGrid.dataset.slotPoolPlainTiles = '1';
  tilesGrid.append(
    makePlainTile({
      id: 'rate',
      label: winId === '5m' ? 'Your recent rate' : `Your recent rate (${winRates.winLabel})`,
      value: `${fmtRate(wd.mine, wd.unit)} ${ldPlain.unitLabel}`,
      sub: rateSub,
      tone: proximityTone(winRates.proximity),
    }),
    makePlainTile({
      id: 'limit',
      label: winId === '5m' ? 'Your limit' : `Your limit (${winRates.winLabel})`,
      value: effCap > 0 ? `${fmtRate(effCap, wd.unit)} ${ldPlain.unitLabel}` : '—',
      sub: limitBasis,
      extraEl: limitTriggerEl,
    }),
    makePlainTile({
      id: 'who',
      label: 'Your agents & tools on this slot (not other users)',
      value: `${activeNow.length} of your agents active now · ${recent24h.length} in 24h`,
      sub: `${agentScopeNote} · ${formatCombinedYoursLabel([activeSlot], opts?.perSource)}: ${formatBySourceSummary([activeSlot], host, opts?.perSource)}`,
      extraEl: whoActions,
    }),
  );
  card.appendChild(tilesGrid);

  card.appendChild(
    buildLayer2MetricBreakdown(
      activeSlot,
      summary,
      winId,
      host,
      opts?.perSource,
    ),
  );

  const epBreakdown = buildLayer2EndpointBreakdown(
    activeSlot,
    summary,
    winId,
    host,
    opts?.perSource,
  );
  if (epBreakdown) {
    card.appendChild(epBreakdown);
  }

  card.appendChild(
    buildMinimumFloorCallout({
      thetaPct,
      windowSeconds: bounds?.windowSeconds || 300,
      qpsFloor: summary.dims.qps.minFloor,
      inFloor: summary.dims.input_tps.minFloor,
      outFloor: summary.dims.output_tps.minFloor,
      minUserRequests: bounds?.minUserRequestsInWindow || 0,
      overloadErrorRateThreshold: bounds?.overloadErrorRateThreshold ?? null,
      requireEndpointOverload: bounds?.requireEndpointOverload,
    }),
  );

  // All 3 clean 24h linear trend charts (Requests/sec, Input tokens/sec, Output tokens/sec)
  const chartsStack = document.createElement('div');
  chartsStack.className = 'uq-stack';
  for (const dimId of ['qps', 'input_tps', 'output_tps'] as const) {
    chartsStack.appendChild(
      makeDimChart(summary.dims[dimId], activeSlot, state, summary),
    );
  }
  card.appendChild(chartsStack);
  root.appendChild(card);
  return root;
}

/** Renders Layer 3 guardrail tables, interval counters, and clamp rules for Technical Details. */
export function renderGuardrailLayer3Details(
  slots: readonly SlotRollupItem[],
  state: UsageExplorerState,
  cb: GuardrailViewCallbacks,
  opts?: {nowMs?: number},
): HTMLElement | null {
  const guardrailSlots = slots.filter((s) => s.guardrailBounds != null);
  if (!guardrailSlots.length) return null;

  const root = document.createElement('div');
  root.className = 'uq-stack';
  root.dataset.slotPoolLayer3Guardrails = '1';

  const summaryMap = new Map<string, GuardrailSummary>();
  for (const s of guardrailSlots) {
    summaryMap.set(s.slotId, computeGuardrailSummary(s.guardrailBounds!));
  }

  const refNowMs =
    opts?.nowMs != null && Number.isFinite(opts.nowMs) && opts.nowMs > 0
      ? opts.nowMs
      : Date.now();
  const activeSlot =
    resolveFocusedSlot(guardrailSlots, state.focus) ?? guardrailSlots[0];
  const gb = activeSlot.guardrailBounds!;
  const summary = summaryMap.get(activeSlot.slotId)!;

  const ld = summary.dims[summary.liveDim];
  const thetaPct = resolveThresholdPct(ld.theta);
  const totalN = summary.frequency.totalBuckets || gb.series24h.length || 288;
  const floorDesc = `>${fmtRate(summary.dims.qps.minFloor, 'QPS')} req/s · >${fmtRate(summary.dims.input_tps.minFloor, 'tok/s')} in tok/s · >${fmtRate(summary.dims.output_tps.minFloor, 'tok/s')} out tok/s`;
  root.appendChild(
    buildCountersGrid(
      [
        {
          id: 'overloaded',
          count: summary.frequency.overloadedBuckets,
          label: 'Pool errors (24h)',
        },
        {
          id: 'above_floor',
          count: summary.frequency.aboveFloorBuckets,
          label: 'Above minimum floor (24h)',
          sub: floorDesc,
          neutral: true,
          tip: `5m rate exceeded minimum activity floor (${floorDesc}). Neutral signal — never throttles on its own.`,
        },
        {
          id: 'above_share',
          count: summary.frequency.aboveShareBuckets,
          label: thetaPct != null ? `Over ${thetaPct}% share (24h)` : 'Over pool share (24h)',
        },
        {
          id: 'tripped',
          count: summary.frequency.trippedBuckets,
          label: 'Throttled (24h)',
        },
      ],
      totalN,
      state,
      cb,
    ),
  );

  const bounds = gb.bounds;
  const slotWinBounds = resolveGuardrailWindowBounds([gb], refNowMs);
  const slotWinStr = formatPtWindowRange(
    slotWinBounds.startMs,
    slotWinBounds.endMs,
  );
  const clampRateParts = bounds
    ? [
        bounds.maxQps > 0 ? `${fmtRate(bounds.maxQps, 'QPS')} req/s` : '',
        bounds.maxInputTps > 0
          ? `${fmtRate(bounds.maxInputTps, 'tok/s')} in tok/s`
          : '',
        bounds.maxOutputTps > 0
          ? `${fmtRate(bounds.maxOutputTps, 'tok/s')} out tok/s`
          : '',
      ].filter(Boolean)
    : [];
  const clampBar = document.createElement('div');
  clampBar.className = 'uq-clamp-footer';
  const clampRule = document.createElement('div');
  clampRule.className = 'uq-clamp-rule-text uq-num';
  clampRule.textContent =
    `Window: ${slotWinStr}` +
    (bounds?.clampHours != null
      ? ` · Post-throttle limit: ${bounds.clampHours}h${clampRateParts.length ? ` at ${clampRateParts.join(' · ')}` : ''}`
      : '');
  clampBar.appendChild(clampRule);
  root.appendChild(clampBar);
  return root;
}

/** Renders raw identifiers, links, and 24h agent chips for the Raw Technical Details drawer. */
export function renderRawTechnicalDetails(
  slots: readonly SlotRollupItem[],
  focusedSlot: SlotRollupItem | null,
): HTMLElement {
  const wrap = document.createElement('div');
  wrap.className = 'uq-stack';
  wrap.dataset.slotPoolRawTechnical = '1';

  const targetSlots = focusedSlot ? [focusedSlot] : slots;
  const kvGrid = document.createElement('div');
  kvGrid.className = 'slot-pool-raw-kv';
  const addKv = (k: string, v: string): void => {
    if (!v) return;
    const row = document.createElement('div');
    row.className = 'slot-pool-raw-kv-row';
    const kEl = document.createElement('span');
    kEl.className = 'slot-pool-raw-kv-k';
    kEl.textContent = k;
    const vEl = document.createElement('span');
    vEl.className = 'slot-pool-raw-kv-v uq-mono';
    vEl.textContent = v;
    row.append(kEl, vEl);
    kvGrid.appendChild(row);
  };

  addKv('Slot IDs', targetSlots.map((s) => s.slotId).join(', '));
  addKv(
    'Serving paths',
    Array.from(
      new Set(
        targetSlots
          .map((s) => s.endpoint || s.guardrailBounds?.endpointKey || '')
          .filter(Boolean),
      ),
    ).join(', '),
  );
  addKv(
    'User source',
    Array.from(
      new Set(
        targetSlots
          .map(
            (s) =>
              s.guardrailBounds?.userSourceLabel ||
              s.guardrailBounds?.userSource ||
              '',
          )
          .filter(Boolean),
      ),
    ).join(', '),
  );
  addKv(
    'Pool source',
    Array.from(
      new Set(
        targetSlots
          .map(
            (s) =>
              s.guardrailBounds?.endpointSourceLabel ||
              s.guardrailBounds?.endpointSource ||
              '',
          )
          .filter(Boolean),
      ),
    ).join(', '),
  );
  const statusDetails = Array.from(
    new Set(
      targetSlots
        .map((s) => sanitizeStatusDetail(s.guardrailBounds?.statusDetail))
        .filter(Boolean),
    ),
  );
  if (statusDetails.length) addKv('Status detail', statusDetails.join(' · '));
  wrap.appendChild(kvGrid);

  const allLinks = prioritizeMonitoringLinks(
    targetSlots.flatMap((s) => [
      ...s.sourceLinks,
      ...(s.guardrailBounds?.sourceLinks || []),
    ]),
    {includeLocalPath: true},
  );
  if (allLinks.length) {
    const linksWrap = document.createElement('div');
    linksWrap.className = 'slot-pool-raw-agents-wrap';
    const linksHdr = document.createElement('div');
    linksHdr.className = 'uq-muted';
    linksHdr.textContent = `All monitoring & data links (${allLinks.length})`;
    const list = document.createElement('div');
    list.className = 'uq-sources-list';
    for (const link of allLinks) {
      if (link.url && isSafeHttpUrl(link.url)) {
        const a = document.createElement('a');
        a.className = 'slot-pool-mon-link';
        a.href = link.url;
        a.target = '_blank';
        a.rel = 'noopener noreferrer';
        a.textContent = `${link.label || link.target} ↗`;
        if (link.detail) a.title = link.detail;
        list.appendChild(a);
      } else {
        const chip = document.createElement('span');
        chip.className = 'uq-source-local';
        const name = document.createElement('strong');
        name.textContent = link.label || link.kind || 'Local';
        const code = document.createElement('code');
        code.textContent = link.path || link.target;
        chip.append(name, code);
        list.appendChild(chip);
      }
    }
    linksWrap.append(linksHdr, list);
    wrap.appendChild(linksWrap);
  }

  return wrap;
}
