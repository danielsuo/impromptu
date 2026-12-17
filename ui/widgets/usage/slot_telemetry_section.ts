import {
  createBadge,
  createButton,
  createStateCard,
  createTable,
  createTimeseriesChart,
  fmtProx,
  fmtRate,
  formatFreshnessAge,
  formatPtDateTime,
  niceAxisMax,
  type TableColumn,
  type TimeseriesMarker,
  type TimeseriesSeries,
} from '@imp/components';

import {
  computeGuardrailSummary,
  dangerStateInfo,
  formatOverloadGateClause,
  formatPtWindowRange,
  GUARDRAIL_DIM_SHORT,
  SLOT_POOL_PALETTE,
  prioritizeMonitoringLinks,
  resolveSlotTelemetryWindowBounds,
  resolveThresholdPct,
} from './regime';
import type {
  SlotPoolIntervalId,
  SlotRollupItem,
  SlotTelemetryCompareLayer,
  SlotTelemetryInfo,
  SlotTelemetryPoint,
  SlotTelemetryWindow,
  SlotTelemetryWindowId,
  UsageExplorerState,
  UsageQuotaHostAdapter,
} from './types';

/** Callbacks invoked when the user switches the slot pool telemetry window or comparison layer. */
export interface SlotTelemetryCallbacks {
  onSelectWindow: (win: SlotPoolIntervalId) => void;
  onSelectLayer: (layer: SlotTelemetryCompareLayer) => void;
}

const WIN_TABS: ReadonlyArray<{id: SlotTelemetryWindowId; label: string}> = [
  {id: '1h', label: '1h'},
  {id: '6h', label: '6h'},
  {id: '24h', label: '24h'},
  {id: '7d', label: '7d'},
  {id: 'peak_hour', label: 'Peak Hr'},
];

const LAYER_TABS: ReadonlyArray<{
  id: SlotTelemetryCompareLayer;
  label: string;
}> = [
  {id: 'pool', label: 'Total Pool'},
  {id: 'fair_share', label: '25% Pool'},
  {id: 'user', label: 'User'},
];

/** Selects the requested multi-window telemetry slice (`1h`, `6h`, `24h`, `7d`, or `peak_hour`). */
export function pickTelemetryWindow(
  info: SlotTelemetryInfo,
  win: SlotTelemetryWindowId,
): SlotTelemetryWindow {
  switch (win) {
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

function fmtCompactNum(
  v: number | null | undefined,
  host: UsageQuotaHostAdapter,
): string {
  if (v == null || !Number.isFinite(v)) return '—';
  if (v === 0) return '0';
  if (Math.abs(v) < 10) return v.toFixed(1);
  return host.fmtCompact(v);
}

function fmtPoolSharePct(
  userVal: number,
  poolVal: number,
  shareFrac: number,
  hasUser: boolean,
  hasPool: boolean,
): {text: string; tone: 'ok' | 'warn' | 'bad' | 'muted'} {
  if (!hasUser || !hasPool) {
    return {text: '—', tone: 'muted'};
  }
  if (!Number.isFinite(poolVal) || poolVal <= 0) {
    return userVal > 0
      ? {text: '100%+', tone: 'warn'}
      : {text: '—', tone: 'muted'};
  }
  const poolPct = (userVal / poolVal) * 100;
  const threshPct = shareFrac > 0 ? (userVal / (poolVal * shareFrac)) * 100 : poolPct;
  const txt =
    poolPct < 0.1 && userVal > 0
      ? '<0.1%'
      : poolPct >= 10
        ? `${poolPct.toFixed(0)}%`
        : `${poolPct.toFixed(1)}%`;
  const tone = threshPct >= 100 ? 'bad' : threshPct >= 75 ? 'warn' : 'ok';
  return {text: txt, tone};
}

function fmtPctOpt(v: number | null | undefined, digits = 1): string {
  if (v == null || !Number.isFinite(v)) return '—';
  return `${v.toFixed(digits)}%`;
}

function makeTelemetryCard(
  slot: SlotRollupItem,
  info: SlotTelemetryInfo,
  winId: SlotTelemetryWindowId,
  color: string,
  host: UsageQuotaHostAdapter,
  refNowMs: number,
  refreshing: boolean,
): HTMLElement {
  const card = document.createElement('div');
  card.className = 'uq-card slot-pool-telemetry-card';
  card.dataset.slotPoolTelemetryCard = slot.slotId;

  const win = pickTelemetryWindow(info, winId);
  const shareLabel = `${Math.round((info.fairShareFraction || 0.25) * 100)}% Pool`;

  const hdr = document.createElement('div');
  hdr.className = 'uq-card-hdr';

  const titleWrap = document.createElement('div');
  titleWrap.className = 'slot-pool-card-title-wrap';
  const dot = document.createElement('span');
  dot.className = 'uq-dot';
  dot.style.background = color;
  const title = document.createElement('strong');
  title.className = 'slot-pool-card-title';
  title.textContent = slot.label || info.label || slot.slotId;
  titleWrap.append(dot, title);

  if (winId === 'peak_hour' && win.tsMs != null) {
    const pk = createBadge(`Peak ${formatPtDateTime(win.tsMs)}`, { variant: 'pill' });
    pk.classList.add('slot-pool-path-chip', 'uq-mono');
    titleWrap.appendChild(pk);
  }

  const badges = document.createElement('div');
  badges.className = 'slot-pool-card-hdr-actions';
  if (
    win.userObservedHours != null &&
    win.totalHours != null &&
    win.userObservedHours < win.totalHours
  ) {
    const obsBadge = createBadge(
      `Obs ${win.userObservedHours}/${win.totalHours}h`,
      {
        variant: 'neutral',
        title:
          'Local log coverage hours observed in this window; rotated/missing hours render as NULL gaps rather than zero',
      },
    );
    obsBadge.dataset.slotPoolObsBadge = slot.slotId;
    badges.appendChild(obsBadge);
  }
  if (info.quotaPolicy) {
    const policyBadge = createBadge(info.quotaPolicy);
    policyBadge.dataset.slotPoolPolicyBadge = slot.slotId;
    badges.appendChild(policyBadge);
  }
  if (info.status && info.status !== 'ok') {
    badges.appendChild(
      createBadge(info.status === 'partial' ? 'Partial' : 'Local Only', {
        variant: 'state',
        state: info.status === 'partial' ? 'warn' : 'info',
      }),
    );
  }
  hdr.append(titleWrap, badges);

  // Comparison Table: Metric | User | 25% Pool | Total Pool | % Pool
  const table = document.createElement('div');
  table.className = 'slot-pool-tel-table';
  table.dataset.slotPoolTelemetryTable = slot.slotId;

  const tHdr = document.createElement('div');
  tHdr.className = 'slot-pool-tel-row is-hdr';
  for (const [label, right] of [
    ['Metric', false],
    ['User', true],
    [shareLabel, true],
    ['Total Pool', true],
    ['% Pool', true],
  ] as const) {
    const s = document.createElement('span');
    if (right) s.className = 'is-right';
    s.textContent = label;
    tHdr.appendChild(s);
  }
  table.appendChild(tHdr);

  interface CompRow {
    id: string;
    label: string;
    user: string;
    share: string;
    pool: string;
    ratio: {text: string; tone: 'ok' | 'warn' | 'bad' | 'muted'};
    title: string;
  }

  const u = win.user;
  const fs = win.fairShare;
  const p = win.pool;
  const shareFrac = info.fairShareFraction || 0.25;
  const sharePctNum = Math.round(shareFrac * 100);
  const hasUser =
    win.userObservedHours != null
      ? win.userObservedHours > 0
      : info.status !== 'unavailable' || u.requests > 0 || u.errors429 > 0;
  const hasMetric = (obs: number | undefined, val: number): boolean =>
    obs != null ? obs > 0 : info.status !== 'unavailable' || val > 0;
  const hasPoolReq = hasMetric(win.poolObservedHours, p.requests);
  const hasPoolIn = hasMetric(win.poolInObservedHours, p.tokensIn);
  const hasPoolOut = hasMetric(win.poolOutObservedHours, p.tokensOut);
  const hasPoolThink = hasMetric(win.poolThinkObservedHours, p.tokensThought);
  const hasPoolTotal = hasPoolIn && hasPoolOut && hasPoolThink;
  const hasPoolDen = hasMetric(win.poolDeniedObservedHours, p.denied429);
  const hasPoolSm = hasMetric(
    win.poolSmearedObservedHours ?? win.poolComputeObservedHours,
    p.smearedComputeUnits,
  );
  const hasPoolAdm = hasMetric(
    win.poolAdmittedObservedHours ?? win.poolComputeObservedHours,
    p.admittedComputeUnits,
  );
  const hasPoolBg = hasMetric(
    win.poolBackendGenObservedHours,
    p.backendGeneratedTokens,
  );
  const hasPoolGw = hasMetric(
    win.poolGatewayGenObservedHours ??
      (win.poolOutObservedHours != null || win.poolThinkObservedHours != null
        ? (win.poolOutObservedHours ?? 0) + (win.poolThinkObservedHours ?? 0)
        : undefined),
    p.gatewayGeneratedTokens,
  );

  const threshNote = (uv: number, pv: number, sv: number, ok: boolean): string =>
    ok && sv > 0 && pv > 0
      ? ` (${((uv / sv) * 100).toFixed(1)}% of ${sharePctNum}% threshold)`
      : '';
  const userUncached = Math.max(0, u.tokensIn - u.tokensCached);
  const rows: CompRow[] = [
    {
      id: 'requests',
      label: 'Requests',
      user: hasUser ? fmtCompactNum(u.requests, host) : '—',
      share: hasPoolReq ? fmtCompactNum(fs.requests, host) : '—',
      pool: hasPoolReq ? fmtCompactNum(p.requests, host) : '—',
      ratio: fmtPoolSharePct(u.requests, p.requests, shareFrac, hasUser, hasPoolReq),
      title: `Requests admitted: User ${hasUser ? u.requests : '—'} · ${shareLabel} ${hasPoolReq ? fs.requests : '—'} · Pool ${hasPoolReq ? p.requests : '—'}${threshNote(u.requests, p.requests, fs.requests, hasUser && hasPoolReq)}`,
    },
    {
      id: 'tokens_in',
      label: 'Input Tok',
      user: hasUser ? fmtCompactNum(u.tokensIn, host) : '—',
      share: hasPoolIn ? fmtCompactNum(fs.tokensIn, host) : '—',
      pool: hasPoolIn ? fmtCompactNum(p.tokensIn, host) : '—',
      ratio: fmtPoolSharePct(u.tokensIn, p.tokensIn, shareFrac, hasUser, hasPoolIn),
      title: `Prompt/input tokens: User ${hasUser ? `${u.tokensIn} (cached ${u.tokensCached} · uncached ${userUncached})` : '—'} · ${shareLabel} ${hasPoolIn ? fs.tokensIn : '—'} · Pool ${hasPoolIn ? p.tokensIn : '—'}${threshNote(u.tokensIn, p.tokensIn, fs.tokensIn, hasUser && hasPoolIn)}`,
    },
    {
      id: 'tokens_out',
      label: 'Output Tok',
      user: hasUser ? fmtCompactNum(u.tokensOut, host) : '—',
      share: hasPoolOut ? fmtCompactNum(fs.tokensOut, host) : '—',
      pool: hasPoolOut ? fmtCompactNum(p.tokensOut, host) : '—',
      ratio: fmtPoolSharePct(u.tokensOut, p.tokensOut, shareFrac, hasUser, hasPoolOut),
      title: `Output tokens: User ${hasUser ? u.tokensOut : '—'} · ${shareLabel} ${hasPoolOut ? fs.tokensOut : '—'} · Pool ${hasPoolOut ? p.tokensOut : '—'}${threshNote(u.tokensOut, p.tokensOut, fs.tokensOut, hasUser && hasPoolOut)}`,
    },
    {
      id: 'tokens_thought',
      label: 'Thinking Tok',
      user: hasUser ? fmtCompactNum(u.tokensThought, host) : '—',
      share: hasPoolThink ? fmtCompactNum(fs.tokensThought, host) : '—',
      pool: hasPoolThink ? fmtCompactNum(p.tokensThought, host) : '—',
      ratio: fmtPoolSharePct(u.tokensThought, p.tokensThought, shareFrac, hasUser, hasPoolThink),
      title: `Thinking tokens: User ${hasUser ? u.tokensThought : '—'} · ${shareLabel} ${hasPoolThink ? fs.tokensThought : '—'} · Pool ${hasPoolThink ? p.tokensThought : '—'}${threshNote(u.tokensThought, p.tokensThought, fs.tokensThought, hasUser && hasPoolThink)}`,
    },
    {
      id: 'tokens_total',
      label: 'Total Tok',
      user: hasUser ? fmtCompactNum(u.totalTokens, host) : '—',
      share: hasPoolTotal ? fmtCompactNum(fs.totalTokens, host) : '—',
      pool: hasPoolTotal ? fmtCompactNum(p.totalTokens, host) : '—',
      ratio: fmtPoolSharePct(u.totalTokens, p.totalTokens, shareFrac, hasUser, hasPoolTotal),
      title: `Total tokens (in+out+think): User ${hasUser ? u.totalTokens : '—'} · ${shareLabel} ${hasPoolTotal ? fs.totalTokens : '—'} · Pool ${hasPoolTotal ? p.totalTokens : '—'}${threshNote(u.totalTokens, p.totalTokens, fs.totalTokens, hasUser && hasPoolTotal)}`,
    },
    {
      id: 'cache_hit',
      label: 'Cache Hit',
      user: hasUser ? fmtPctOpt(u.cacheHitPct, 1) : '—',
      share: '—',
      pool: fmtPctOpt(p.cacheHitPct, 1),
      ratio: {
        text:
          hasUser && u.cacheHitPct != null && p.cacheHitPct != null
            ? `${u.cacheHitPct - p.cacheHitPct >= 0 ? '+' : ''}${(u.cacheHitPct - p.cacheHitPct).toFixed(1)}pp`
            : '—',
        tone: 'muted',
      },
      title: `Prompt cache hit rate: User ${hasUser ? `${fmtPctOpt(u.cacheHitPct, 1)} (cached ${u.tokensCached} · uncached ${userUncached})` : '—'} · Pool ${fmtPctOpt(p.cacheHitPct, 1)}`,
    },
    {
      id: 'denied_429',
      label: '429 Denials',
      user: hasUser
        ? `${fmtCompactNum(u.errors429, host)}${u.deniedPct != null && u.errors429 > 0 ? ` (${u.deniedPct.toFixed(1)}%)` : ''}`
        : '—',
      share: hasPoolDen ? fmtCompactNum(fs.denied429, host) : '—',
      pool: hasPoolDen
        ? `${fmtCompactNum(p.denied429, host)}${p.deniedPct != null && p.denied429 > 0 ? ` (${p.deniedPct.toFixed(2)}%)` : ''}`
        : '—',
      ratio:
        !hasUser || !hasPoolDen
          ? {text: '—', tone: 'muted'}
          : u.errors429 === 0 && p.denied429 === 0
            ? {text: '0%', tone: 'ok'}
            : fmtPoolSharePct(u.errors429, p.denied429, shareFrac, true, true),
      title:
        `429 denials: User ${hasUser ? u.errors429 : '—'} · ${shareLabel} ${hasPoolDen ? fs.denied429 : '—'} · Pool ${hasPoolDen ? p.denied429 : '—'}` +
        (info.denyReasons.length
          ? ` · Reasons: ${info.denyReasons.join(', ')}`
          : ''),
    },
  ];

  for (const r of rows) {
    const row = document.createElement('div');
    row.className = 'slot-pool-tel-row';
    row.dataset.slotPoolTelemetryRow = r.id;
    row.title = r.title;

    const c0 = document.createElement('span');
    c0.className = 'slot-pool-m-metric';
    c0.textContent = r.label;
    const c1 = document.createElement('span');
    c1.className = 'uq-num is-right';
    c1.textContent = r.user;
    const c2 = document.createElement('span');
    c2.className = 'uq-num is-right uq-muted';
    c2.textContent = r.share;
    const c3 = document.createElement('span');
    c3.className = 'uq-num is-right slot-pool-m-pool';
    c3.textContent = r.pool;
    const c4 = document.createElement('span');
    c4.className = `uq-num is-right slot-pool-m-used is-${r.ratio.tone}`;
    c4.textContent = r.ratio.text;

    row.append(c0, c1, c2, c3, c4);
    table.appendChild(row);
  }

  // Pool Infra Health KPI strip
  const infra = document.createElement('div');
  infra.className = 'slot-pool-tel-infra-grid';
  infra.dataset.slotPoolTelemetryInfra = slot.slotId;

  const lbls = info.labels;
  const kpis: Array<{k: string; v: string; sub: string; title: string}> = [
    {
      k: lbls.computeKpiTitle || 'Pool Compute (Sm / Adm)',
      v: `${hasPoolSm ? fmtCompactNum(p.smearedComputeUnits, host) : '—'} / ${hasPoolAdm ? fmtCompactNum(p.admittedComputeUnits, host) : '—'}`,
      sub: lbls.computeSub || 'Quota compute units',
      title: `Smeared units ${hasPoolSm ? p.smearedComputeUnits : '—'} · Admitted units ${hasPoolAdm ? p.admittedComputeUnits : '—'}`,
    },
    {
      k: lbls.genParityKpiTitle || 'Backend vs Gateway Gen',
      v: `${hasPoolBg ? fmtCompactNum(p.backendGeneratedTokens, host) : '—'} / ${hasPoolGw ? fmtCompactNum(p.gatewayGeneratedTokens, host) : '—'}`,
      sub:
        hasPoolBg && hasPoolGw && p.gatewayGeneratedTokens > 0
          ? `${(p.backendGeneratedTokens / p.gatewayGeneratedTokens).toFixed(2)}x gen ratio`
          : 'Backend vs Out+Think',
      title: `Backend generated tokens ${hasPoolBg ? p.backendGeneratedTokens : '—'} vs gateway out+thought ${hasPoolGw ? p.gatewayGeneratedTokens : '—'}`,
    },
    {
      k: 'TTFT (P50 / Mean)',
      v: `${p.ttftP50Ms != null ? `${Math.round(p.ttftP50Ms)}` : '—'} / ${p.ttftMeanMs != null ? `${Math.round(p.ttftMeanMs)}ms` : '—'}`,
      sub:
        winId === '1h' || winId === 'peak_hour'
          ? 'Exact 1h dist'
          : 'Weighted hourly',
      title:
        'Time to first token (ms): 1h & Peak Hour show exact hourly distribution P50/Mean; 6h/24h/7d show request-weighted hourly median P50 and mean.',
    },
    {
      k: 'Decode Slot Util',
      v: fmtPctOpt(p.decodeSlotUtilPct, 1),
      sub: 'Pool mean occupancy',
      title: `Mean decode slot utilization: ${fmtPctOpt(p.decodeSlotUtilPct, 2)}`,
    },
  ];
  for (const kpi of kpis) {
    const box = document.createElement('div');
    box.className = 'slot-pool-tel-kpi';
    box.title = kpi.title;
    const kEl = document.createElement('div');
    kEl.className = 'slot-pool-tel-kpi-k';
    kEl.textContent = kpi.k;
    const vEl = document.createElement('div');
    vEl.className = 'slot-pool-tel-kpi-v uq-num';
    vEl.textContent = kpi.v;
    const sEl = document.createElement('div');
    sEl.className = 'slot-pool-tel-kpi-sub uq-muted';
    sEl.textContent = kpi.sub;
    box.append(kEl, vEl, sEl);
    infra.appendChild(box);
  }

  const cardWinBounds = resolveSlotTelemetryWindowBounds([info], winId, refNowMs);
  const cardMeta = document.createElement('div');
  cardMeta.className = 'slot-pool-telemetry-card-meta uq-muted uq-num';
  cardMeta.dataset.slotPoolTelemetryCardWindow = slot.slotId;
  const cardUpdatedMs = info.updatedMs ?? refNowMs;
  const cardFresh = refreshing
    ? 'Refreshing…'
    : `Updated ${formatFreshnessAge(Math.max(0, refNowMs - cardUpdatedMs))}`;
  cardMeta.textContent = `${formatPtWindowRange(cardWinBounds.startMs, cardWinBounds.endMs, cardWinBounds.durLabel)} · ${cardFresh}`;
  cardMeta.title = `Sampled window ending ${formatPtDateTime(cardWinBounds.endMs)} · Synced ${formatPtDateTime(cardUpdatedMs)}`;

  const monLinks = prioritizeMonitoringLinks(
    [...slot.sourceLinks, ...(slot.guardrailBounds?.sourceLinks ?? [])],
    { limit: 3 },
  );
  let linksRow: HTMLElement | null = null;
  if (monLinks.length > 0) {
    linksRow = document.createElement('div');
    linksRow.className = 'slot-pool-card-links';
    linksRow.dataset.slotPoolTelemetryLinks = slot.slotId;
    for (const link of monLinks) {
      if (!link.url) continue;
      const a = document.createElement('a');
      a.className = `slot-pool-mon-link${link.kind === 'monitoring' ? ' is-mon' : ''}`;
      a.href = link.url;
      a.target = '_blank';
      a.rel = 'noopener noreferrer';
      a.textContent = link.label;
      a.title = link.url;
      linksRow.appendChild(a);
    }
  }

  card.append(hdr, cardMeta, table, infra);
  if (linksRow) {
    card.appendChild(linksRow);
  }
  return card;
}

interface MetricPlotSpec {
  id: string;
  title: string;
  unit: string;
  yMode?: 'auto' | 'percent';
  kind: 'user_vs_pool' | 'dual_pool' | 'single_pool';
  getUser?: (p: SlotTelemetryPoint) => number | null;
  getPool: (p: SlotTelemetryPoint) => number | null;
  getSecondaryPool?: (p: SlotTelemetryPoint) => number | null;
  primaryLabel?: string;
  secondaryLabel?: string;
  yFmt?: (v: number) => string;
}

function buildMetricPlotCard(
  spec: MetricPlotSpec,
  slotItems: ReadonlyArray<{
    slot: SlotRollupItem;
    info: SlotTelemetryInfo;
    color: string;
  }>,
  singleSlotFocus: boolean,
  layer: SlotTelemetryCompareLayer,
  winId: SlotTelemetryWindowId,
  host: UsageQuotaHostAdapter,
): HTMLElement {
  const card = document.createElement('div');
  card.className = 'uq-card slot-pool-tel-plot-card';
  card.dataset.slotPoolTelemetryPlot = spec.id;

  const hdr = document.createElement('div');
  hdr.className = 'uq-card-hdr';
  const titleEl = document.createElement('strong');
  titleEl.className = 'slot-pool-tel-plot-title';
  titleEl.textContent =
    !singleSlotFocus && spec.kind === 'dual_pool' && spec.primaryLabel
      ? `${spec.title} · ${spec.primaryLabel}`
      : spec.title;

  const leg = document.createElement('div');
  leg.className = 'uq-legend';

  const series: TimeseriesSeries[] = [];
  const markers: TimeseriesMarker[] = [];
  let maxVal = 0;
  let minTs = Number.POSITIVE_INFINITY;
  let maxTs = Number.NEGATIVE_INFINITY;

  const recordPoint = (tsMs: number, val: number | null) => {
    if (tsMs < minTs) minTs = tsMs;
    if (tsMs > maxTs) maxTs = tsMs;
    if (val != null && Number.isFinite(val) && val > maxVal) maxVal = val;
  };

  if (singleSlotFocus && slotItems.length === 1) {
    const {info} = slotItems[0];
    const pts = info.series7d;
    const sharePct = Math.round((info.fairShareFraction || 0.25) * 100);
    const frac = info.fairShareFraction || 0.25;

    if (spec.kind === 'user_vs_pool') {
      const userPts = pts.map((p) => {
        const v = spec.getUser ? spec.getUser(p) : null;
        recordPoint(p.tsMs, v);
        return {tsMs: p.tsMs, value: v};
      });
      const poolPts = pts.map((p) => {
        const v = spec.getPool(p);
        recordPoint(p.tsMs, v);
        return {tsMs: p.tsMs, value: v};
      });
      series.push({
        key: 'user',
        label: 'User',
        color: 'var(--accent)',
        strokeStyle: 'solid',
        strokeWidth: 2,
        fillArea: true,
        fillOpacity: 0.1,
        points: userPts,
      });
      if (spec.yMode !== 'percent') {
        const sharePts = pts.map((p) => {
          const pv = spec.getPool(p);
          const v = pv != null ? pv * frac : null;
          recordPoint(p.tsMs, v);
          return {tsMs: p.tsMs, value: v};
        });
        series.push({
          key: 'fair_share',
          label: `${sharePct}% Pool`,
          color: 'var(--waiting)',
          strokeStyle: 'dashed',
          strokeWidth: 1.75,
          points: sharePts,
        });
      }
      series.push({
        key: 'pool',
        label: 'Total Pool',
        color: 'var(--muted)',
        strokeStyle: 'dotted',
        strokeWidth: 1.75,
        points: poolPts,
      });
    } else if (spec.kind === 'dual_pool') {
      series.push({
        key: 'primary',
        label: spec.primaryLabel || 'Primary',
        color: 'var(--accent)',
        strokeStyle: 'solid',
        strokeWidth: 2,
        fillArea: true,
        fillOpacity: 0.08,
        points: pts.map((p) => {
          const v = spec.getPool(p);
          recordPoint(p.tsMs, v);
          return {tsMs: p.tsMs, value: v};
        }),
      });
      if (spec.getSecondaryPool) {
        series.push({
          key: 'secondary',
          label: spec.secondaryLabel || 'Secondary',
          color: 'var(--waiting)',
          strokeStyle: 'dashed',
          strokeWidth: 1.75,
          points: pts.map((p) => {
            const v = spec.getSecondaryPool!(p);
            recordPoint(p.tsMs, v);
            return {tsMs: p.tsMs, value: v};
          }),
        });
      }
    } else {
      series.push({
        key: 'pool',
        label: spec.primaryLabel || 'Pool',
        color: 'var(--accent)',
        strokeStyle: 'solid',
        strokeWidth: 2,
        fillArea: true,
        fillOpacity: 0.1,
        points: pts.map((p) => {
          const v = spec.getPool(p);
          recordPoint(p.tsMs, v);
          return {tsMs: p.tsMs, value: v};
        }),
      });
    }

    if (winId === 'peak_hour' && info.windows.peakHour.tsMs != null) {
      markers.push({
        key: 'peak-hr',
        tsMs: info.windows.peakHour.tsMs,
        label: 'Peak',
        color: 'var(--waiting)',
      });
    }
  } else {
    for (const item of slotItems) {
      const {slot, info, color} = item;
      const pts = info.series7d;
      const frac = info.fairShareFraction || 0.25;
      const lbl = slot.label || info.label || slot.slotId;

      if (spec.kind === 'user_vs_pool') {
        const sPts = pts.map((p) => {
          let v: number | null = null;
          if (layer === 'user') {
            v = spec.getUser ? spec.getUser(p) : null;
          } else if (layer === 'fair_share' && spec.yMode !== 'percent') {
            const pv = spec.getPool(p);
            v = pv != null ? pv * frac : null;
          } else {
            v = spec.getPool(p);
          }
          recordPoint(p.tsMs, v);
          return {tsMs: p.tsMs, value: v};
        });
        series.push({
          key: `${slot.slotId}:${layer}`,
          label: `${lbl}`,
          color,
          strokeStyle:
            layer === 'fair_share' && spec.yMode !== 'percent'
              ? 'dashed'
              : 'solid',
          strokeWidth: 2,
          points: sPts,
        });
      } else {
        series.push({
          key: `${slot.slotId}:pool`,
          label: lbl,
          color,
          strokeStyle: 'solid',
          strokeWidth: 2,
          points: pts.map((p) => {
            const v = spec.getPool(p);
            recordPoint(p.tsMs, v);
            return {tsMs: p.tsMs, value: v};
          }),
        });
      }
    }
  }

  for (const s of series) {
    const pill = document.createElement('span');
    pill.className = 'uq-legend-pill';
    const sw = document.createElement('span');
    sw.className = `uq-swatch-line${
      s.strokeStyle === 'dotted'
        ? ' is-dotted'
        : s.strokeStyle === 'dashed'
          ? ' is-dashed'
          : ''
    }`;
    sw.style.color = s.color || 'var(--accent)';
    const txt = document.createElement('span');
    txt.textContent = s.label;
    pill.append(sw, txt);
    leg.appendChild(pill);
  }
  hdr.append(titleEl, leg);

  const xLabels =
    Number.isFinite(minTs) && maxTs > minTs
      ? [
          formatPtDateTime(minTs),
          formatPtDateTime(Math.round((minTs + maxTs) / 2)),
          formatPtDateTime(maxTs),
        ]
      : undefined;

  const yMax =
    spec.yMode === 'percent' ? 100 : niceAxisMax(Math.max(maxVal * 1.12, 1));
  const chart = createTimeseriesChart({
    series,
    xLabels,
    yUnit: spec.unit,
    yMode: spec.yMode || 'auto',
    yMin: 0,
    yMax,
    yFmt:
      spec.yFmt ||
      ((v) =>
        spec.yMode === 'percent' ? `${v.toFixed(0)}%` : fmtCompactNum(v, host)),
    markers,
    height: 132,
    emptyText: 'No 7d hourly samples yet',
  });

  card.append(hdr, chart);
  return card;
}

/** Renders one unified Slot Comparison table merging guardrail proximity and window telemetry across slots. */
export function renderUnifiedSlotComparisonTable(
  slots: readonly SlotRollupItem[],
  _slotColors: ReadonlyMap<string, string>,
  winId: SlotPoolIntervalId,
  host: UsageQuotaHostAdapter,
  onSelectSlot: (slotId: string) => void,
): HTMLElement {
  const wrap = document.createElement('div');
  wrap.className = 'uq-card uq-table-wrap';
  wrap.dataset.slotPoolUnifiedTable = '1';

  const winTitle = winId === '5m' ? '5m live' : winId === 'peak_hour' ? 'Peak Hr' : winId;
  const hdr = document.createElement('div');
  hdr.className = 'uq-card-hdr';
  const title = document.createElement('strong');
  const sub = document.createElement('span');
  sub.className = 'uq-muted';

  // Focused single-slot view: canonical Metric | Mine | Pool Total | Trigger Point | % of Cap | % of Pool table
  if (slots.length === 1) {
    const slot = slots[0];
    const gb = slot.guardrailBounds;
    const sum = gb ? computeGuardrailSummary(gb) : null;
    const hasEp = gb ? gb.endpointSource !== 'unavailable' : false;

    interface MetricRow extends Record<string, unknown> {
      id: string;
      metric: string;
      mine: string;
      pool: string;
      trigger: string;
      pctCap: string;
      pctPool: string;
    }

    const metricRows: MetricRow[] = [];
    if (winId === '5m' && sum && gb) {
      title.textContent = `${slot.label || slot.slotId} · Side-by-Side (5m live)`;
      const bounds = gb.bounds;
      const requireOverload = bounds?.requireEndpointOverload !== false;
      const gateClause = formatOverloadGateClause(bounds);
      const hasAnyShare = (['qps', 'input_tps', 'output_tps'] as const).some(
        (id) => resolveThresholdPct(sum.dims[id].theta) != null,
      );
      const hasAnyFloor = (['qps', 'input_tps', 'output_tps'] as const).some(
        (id) => sum.dims[id].minFloor > 0,
      );
      const limitRule =
        hasAnyShare && hasAnyFloor
          ? 'higher of pool share or min floor'
          : hasAnyShare
            ? 'pool share'
            : hasAnyFloor
              ? 'min floor'
              : 'no threshold configured';
      const throttleClause =
        gateClause != null
          ? `; throttles only when ${gateClause}`
          : bounds && (hasAnyShare || hasAnyFloor)
            ? '; throttles when exceeded'
            : '';
      sub.textContent = `Live 5m guardrail check · Mine vs Pool Total (all users) vs Your Limit (${limitRule}${throttleClause})`;
      for (const dimId of ['qps', 'input_tps', 'output_tps'] as const) {
        const d = sum.dims[dimId];
        const unitSuf = d.unit === 'QPS' ? '' : ` ${d.unit}`;
        const effCap = Math.max(d.minFloor, d.nowShareCap);
        const thetaPct = resolveThresholdPct(d.theta);
        const hasFloor = Number.isFinite(d.minFloor) && d.minFloor > 0;
        const hasCap = Number.isFinite(effCap) && effCap > 0;
        const capRule =
          thetaPct != null && hasEp && d.nowShareCap > d.minFloor
            ? hasFloor
              ? `${thetaPct}% pool (floor ${fmtRate(d.minFloor, d.unit)})`
              : `${thetaPct}% pool`
            : hasFloor
              ? `Min floor ${fmtRate(d.minFloor, d.unit)}`
              : '';
        const poolPct =
          hasEp && d.nowTotal > 0
            ? (d.nowVal / d.nowTotal) * 100 < 0.1 && d.nowVal > 0
              ? '<0.1%'
              : `${((d.nowVal / d.nowTotal) * 100).toFixed(1)}%`
            : '—';
        metricRows.push({
          id: dimId,
          metric: d.label,
          mine: `${fmtRate(d.nowVal, d.unit)}${unitSuf}`,
          pool: hasEp ? `${fmtRate(d.nowTotal, d.unit)}${unitSuf}` : '—',
          trigger: hasCap && capRule ? `${fmtRate(effCap, d.unit)}${unitSuf} (${capRule})` : '—',
          pctCap: hasCap ? fmtProx(d.nowProximity) : '—',
          pctPool: poolPct,
        });
      }
      const latestPt = gb.latest ?? gb.series24h[gb.series24h.length - 1] ?? null;
      const poolErr = latestPt && hasEp ? latestPt.overloadErrorPct : null;
      const errGate = requireOverload ? resolveThresholdPct(bounds?.overloadErrorRateThreshold) : null;
      metricRows.push({
        id: 'overload_err',
        metric: 'Overload Err %',
        mine: '—',
        pool: poolErr != null ? `${poolErr.toFixed(1)}%` : '—',
        trigger: errGate != null ? `${errGate}% Ovl Gate` : '—',
        pctCap: latestPt?.endpointOverloaded ? 'Overloaded' : 'OK',
        pctPool: '—',
      });
    } else {
      const info = slot.slotTelemetry;
      const win = info ? pickTelemetryWindow(info, winId === '5m' ? '1h' : winId) : null;
      const effectiveWinTitle = winId === '5m' ? '1h fallback' : winTitle;
      title.textContent = `${slot.label || slot.slotId} · Side-by-Side (${effectiveWinTitle})`;
      const sharePctHdr = resolveThresholdPct(info?.fairShareFraction);
      const shareHdrLabel = sharePctHdr != null ? `${sharePctHdr}% Pool Share` : 'Pool Share';
      sub.textContent =
        winId === '5m'
          ? `Live 5m guardrail bounds unavailable; showing 1h pool & local usage · Mine vs Pool Total (all users) vs ${shareHdrLabel} (reference; throttling checks 5m rates)`
          : `Endpoint pool & deduplicated local usage · Mine vs Pool Total (all users) vs ${shareHdrLabel} (reference; throttling checks 5m rates)`;
      if (win && info) {
        const u = win.user;
        const fs = win.fairShare;
        const p = win.pool;
        const shareFrac = info.fairShareFraction || 0.25;
        const sharePct = Math.round(shareFrac * 100);
        const hasUser =
          win.userObservedHours != null
            ? win.userObservedHours > 0
            : info.status !== 'unavailable' || u.requests > 0;
        const hasPoolReq =
          win.poolObservedHours != null ? win.poolObservedHours > 0 : info.status !== 'unavailable' || p.requests > 0;
        const hasPoolIn =
          win.poolInObservedHours != null ? win.poolInObservedHours > 0 : info.status !== 'unavailable' || p.tokensIn > 0;
        const hasPoolOut =
          win.poolOutObservedHours != null ? win.poolOutObservedHours > 0 : info.status !== 'unavailable' || p.tokensOut > 0;
        const hasPoolThink =
          win.poolThinkObservedHours != null ? win.poolThinkObservedHours > 0 : info.status !== 'unavailable' || p.tokensThought > 0;
        const hasPoolTotal = hasPoolIn && hasPoolOut && hasPoolThink;
        const hasPoolDen =
          win.poolDeniedObservedHours != null ? win.poolDeniedObservedHours > 0 : info.status !== 'unavailable' || p.denied429 > 0;

        const fmtCapPct = (uv: number, sv: number, ok: boolean): string =>
          !ok || sv <= 0 ? '—' : fmtProx(uv / sv);
        const addMetric = (
          id: string,
          metric: string,
          uv: number,
          pv: number,
          sv: number,
          okU: boolean,
          okP: boolean,
        ): void => {
          metricRows.push({
            id,
            metric,
            mine: okU ? fmtCompactNum(uv, host) : '—',
            pool: okP ? fmtCompactNum(pv, host) : '—',
            trigger: okP ? `${fmtCompactNum(sv, host)} (${sharePct}% pool)` : '—',
            pctCap: fmtCapPct(uv, sv, okU && okP),
            pctPool: fmtPoolSharePct(uv, pv, shareFrac, okU, okP).text,
          });
        };
        addMetric('requests', 'Requests', u.requests, p.requests, fs.requests, hasUser, hasPoolReq);
        addMetric('tokens_in', 'Input Tok', u.tokensIn, p.tokensIn, fs.tokensIn, hasUser, hasPoolIn);
        addMetric('tokens_out', 'Output Tok', u.tokensOut, p.tokensOut, fs.tokensOut, hasUser, hasPoolOut);
        addMetric('tokens_thought', 'Thinking Tok', u.tokensThought, p.tokensThought, fs.tokensThought, hasUser, hasPoolThink);
        addMetric(
          'tokens_out_think',
          'Output + Thinking',
          u.tokensOut + u.tokensThought,
          p.tokensOut + p.tokensThought,
          fs.tokensOut + fs.tokensThought,
          hasUser,
          hasPoolOut && hasPoolThink,
        );
        addMetric('tokens_total', 'Total Tok', u.totalTokens, p.totalTokens, fs.totalTokens, hasUser, hasPoolTotal);
        metricRows.push({
          id: 'cache_hit',
          metric: 'Cache Hit %',
          mine: hasUser ? fmtPctOpt(u.cacheHitPct, 1) : '—',
          pool: fmtPctOpt(p.cacheHitPct, 1),
          trigger: '—',
          pctCap: '—',
          pctPool:
            hasUser && u.cacheHitPct != null && p.cacheHitPct != null
              ? `${u.cacheHitPct - p.cacheHitPct >= 0 ? '+' : ''}${(u.cacheHitPct - p.cacheHitPct).toFixed(1)}pp`
              : '—',
        });
        metricRows.push({
          id: 'denials_429',
          metric: '429 Denials',
          mine: hasUser ? fmtCompactNum(u.errors429, host) : '—',
          pool: hasPoolDen ? fmtCompactNum(p.denied429, host) : '—',
          trigger: '—',
          pctCap: '—',
          pctPool: fmtPoolSharePct(u.errors429, p.denied429, shareFrac, hasUser, hasPoolDen).text,
        });
      }
    }

    hdr.append(title, sub);
    if (metricRows.length > 0) {
      const mCols: Array<TableColumn<MetricRow>> = [
        { key: 'metric', label: 'Metric' },
        { key: 'mine', label: 'Mine', numeric: true },
        { key: 'pool', label: 'Pool Total', numeric: true },
        { key: 'trigger', label: 'Your Limit', numeric: true },
        { key: 'pctCap', label: '% of Limit', numeric: true },
        { key: 'pctPool', label: '% of Pool', numeric: true },
      ];
      wrap.append(
        hdr,
        createTable({
          columns: mCols,
          rows: metricRows,
          getKey: (r) => r.id,
        }),
      );
      return wrap;
    }
  }

  title.textContent = `Slot Comparison (${winTitle})`;
  sub.textContent =
    winId === '5m'
      ? '5m live rates & danger proximity across slots (click any slot row for metric breakdown)'
      : 'Danger, guardrail proximity, and User vs Pool telemetry across slots';
  hdr.append(title, sub);

  if (winId === '5m') {
    interface LiveSlotRow extends Record<string, unknown> {
      slotId: string;
      slot: string;
      danger: string;
      nowProx: string;
      peakProx: string;
      qps: string;
      inTps: string;
      outTps: string;
      poolErr: string;
    }
    const liveRows: LiveSlotRow[] = slots.map((slot) => {
      const gb = slot.guardrailBounds;
      const sum = gb ? computeGuardrailSummary(gb) : null;
      const hasEp = gb ? gb.endpointSource !== 'unavailable' : false;
      const latestPt = gb ? (gb.latest ?? gb.series24h[gb.series24h.length - 1] ?? null) : null;
      const fmtPair = (dId: 'qps' | 'input_tps' | 'output_tps'): string => {
        if (!sum) return '—';
        const d = sum.dims[dId];
        return `${fmtRate(d.nowVal, d.unit)} / ${hasEp ? fmtRate(d.nowTotal, d.unit) : '—'}`;
      };
      return {
        slotId: slot.slotId,
        slot: slot.label || slot.slotId,
        danger: sum ? dangerStateInfo(sum).label : 'No data',
        nowProx: sum ? `${(sum.liveProximity * 100).toFixed(1)}% (${GUARDRAIL_DIM_SHORT[sum.liveDim]})` : '—',
        peakProx: sum ? `${(sum.peakProximity * 100).toFixed(1)}% (${GUARDRAIL_DIM_SHORT[sum.peakDim]})` : '—',
        qps: fmtPair('qps'),
        inTps: fmtPair('input_tps'),
        outTps: fmtPair('output_tps'),
        poolErr: latestPt && hasEp ? `${latestPt.overloadErrorPct.toFixed(1)}%` : '—',
      };
    });
    const liveCols: Array<TableColumn<LiveSlotRow>> = [
      { key: 'slot', label: 'Slot' },
      { key: 'danger', label: 'Danger' },
      { key: 'nowProx', label: 'Now %', numeric: true },
      { key: 'peakProx', label: '24h Peak %', numeric: true },
      { key: 'qps', label: 'QPS (Mine / Pool)', numeric: true },
      { key: 'inTps', label: 'In TPS (Mine / Pool)', numeric: true },
      { key: 'outTps', label: 'Out TPS (Mine / Pool)', numeric: true },
      { key: 'poolErr', label: 'Pool Err %', numeric: true },
    ];
    wrap.append(
      hdr,
      createTable({
        columns: liveCols,
        rows: liveRows,
        getKey: (r) => r.slotId,
        onRowClick: (r) => onSelectSlot(String(r.slotId)),
      }),
    );
    return wrap;
  }

  interface UnifiedRow extends Record<string, unknown> {
    slotId: string;
    slot: string;
    danger: string;
    nowProx: string;
    peakProx: string;
    reqs: string;
    tokens: string;
    cacheHit: string;
    err429: string;
    ttft: string;
    decodeUtil: string;
  }

  const rows: UnifiedRow[] = slots.map((slot) => {
    const sum = slot.guardrailBounds ? computeGuardrailSummary(slot.guardrailBounds) : null;
    const danger = sum ? dangerStateInfo(sum).label : 'No data';
    const nowProx = sum
      ? `${(sum.liveProximity * 100).toFixed(1)}% (${GUARDRAIL_DIM_SHORT[sum.liveDim]})`
      : '—';
    const peakProx = sum
      ? `${(sum.peakProximity * 100).toFixed(1)}% (${GUARDRAIL_DIM_SHORT[sum.peakDim]})`
      : '—';

    const info = slot.slotTelemetry;
    const win = info ? pickTelemetryWindow(info, winId) : null;
    const hasUser = win
      ? win.userObservedHours != null
        ? win.userObservedHours > 0
        : info?.status !== 'unavailable' || win.user.requests > 0
      : false;
    const hasPoolReq = win
      ? win.poolObservedHours != null
        ? win.poolObservedHours > 0
        : info?.status !== 'unavailable' || win.pool.requests > 0
      : false;
    const hasPoolTok = win
      ? win.poolInObservedHours != null || win.poolOutObservedHours != null
        ? (win.poolInObservedHours ?? 0) > 0 || (win.poolOutObservedHours ?? 0) > 0
        : info?.status !== 'unavailable' || win.pool.totalTokens > 0
      : false;

    const hasPoolDen = win
      ? win.poolDeniedObservedHours != null
        ? win.poolDeniedObservedHours > 0
        : info?.status !== 'unavailable' || win.pool.denied429 > 0
      : false;

    const localFallback =
      winId === '1h' ? slot.mine1h : winId === '24h' ? slot.mine24h : null;
    const reqs = win
      ? `${hasUser ? fmtCompactNum(win.user.requests, host) : '—'} / ${hasPoolReq ? fmtCompactNum(win.pool.requests, host) : '—'}`
      : localFallback
        ? `${fmtCompactNum(localFallback.reqs, host)} / —`
        : '— / —';
    const tokens = win
      ? `${hasUser ? fmtCompactNum(win.user.totalTokens, host) : '—'} / ${hasPoolTok ? fmtCompactNum(win.pool.totalTokens, host) : '—'}`
      : localFallback
        ? `${fmtCompactNum(localFallback.totalTokens, host)} / —`
        : '— / —';
    const cacheHit = win
      ? `${hasUser ? fmtPctOpt(win.user.cacheHitPct, 1) : '—'} / ${hasPoolReq ? fmtPctOpt(win.pool.cacheHitPct, 1) : '—'}`
      : '—';
    const err429 = win
      ? `${hasUser ? fmtCompactNum(win.user.errors429, host) : '—'} / ${hasPoolDen ? fmtCompactNum(win.pool.denied429, host) : '—'}`
      : localFallback
        ? `${localFallback.errors429} / —`
        : '— / —';
    const ttft = win && win.pool.ttftP50Ms != null ? `${Math.round(win.pool.ttftP50Ms)}ms` : '—';
    const decodeUtil = win ? fmtPctOpt(win.pool.decodeSlotUtilPct, 1) : '—';

    return {
      slotId: slot.slotId,
      slot: slot.label || slot.slotId,
      danger,
      nowProx,
      peakProx,
      reqs,
      tokens,
      cacheHit,
      err429,
      ttft,
      decodeUtil,
    };
  });

  const cols: Array<TableColumn<UnifiedRow>> = [
    { key: 'slot', label: 'Slot' },
    { key: 'danger', label: 'Danger' },
    { key: 'nowProx', label: 'Now %', numeric: true },
    { key: 'peakProx', label: '24h Peak %', numeric: true },
    { key: 'reqs', label: 'Reqs (User / Pool)', numeric: true },
    { key: 'tokens', label: 'Tok (User / Pool)', numeric: true },
    { key: 'cacheHit', label: 'Cache Hit', numeric: true },
    { key: 'err429', label: '429s', numeric: true },
    { key: 'ttft', label: 'TTFT P50', numeric: true },
    { key: 'decodeUtil', label: 'Decode Util', numeric: true },
  ];

  wrap.append(
    hdr,
    createTable({
      columns: cols,
      rows,
      getKey: (r) => r.slotId,
      onRowClick: (r) => onSelectSlot(String(r.slotId)),
    }),
  );
  return wrap;
}

/** Renders per-slot User vs. 25% Share vs. Total Pool comparison cards and 11 per-metric 7d hourly plots. */
export function renderSlotTelemetrySection(
  visibleSlots: readonly SlotRollupItem[],
  slotColors: ReadonlyMap<string, string>,
  state: UsageExplorerState,
  host: UsageQuotaHostAdapter,
  callbacks: SlotTelemetryCallbacks,
  meta?: {
    nowMs?: number;
    refreshing?: boolean;
    lastFetchedAtMs?: number;
    omitSummaryCards?: boolean;
    omitWindowControls?: boolean;
  },
): HTMLElement {
  const sec = document.createElement('div');
  sec.className = 'slot-pool-telemetry-section';
  sec.dataset.slotPoolTelemetrySection = '1';

  const winId: SlotTelemetryWindowId =
    state.slotPoolTelemetryWin === '5m' ? '1h' : state.slotPoolTelemetryWin || '24h';
  const layer: SlotTelemetryCompareLayer = state.slotPoolTelemetryLayer || 'pool';
  const refNowMs = meta?.nowMs && meta.nowMs > 0 ? meta.nowMs : Date.now();
  const refreshing = Boolean(meta?.refreshing);
  const withTelemetry = visibleSlots
    .map((slot) => ({
      slot,
      info: slot.slotTelemetry ?? null,
      color: slotColors.get(slot.slotId) || SLOT_POOL_PALETTE[0],
    }))
    .filter(
      (
        x,
      ): x is {slot: SlotRollupItem; info: SlotTelemetryInfo; color: string} =>
        x.info != null,
    );

  // Header + Window Switcher
  const hdr = document.createElement('div');
  hdr.className = 'slot-pool-telemetry-hdr';

  const left = document.createElement('div');
  left.className = 'slot-pool-telemetry-hdr-left';
  const hTitle = document.createElement('strong');
  hTitle.textContent = '7-Day Pool Telemetry & Quota Comparison';
  const hSub = document.createElement('span');
  hSub.className = 'uq-muted';
  hSub.textContent =
    withTelemetry.length === 1
      ? `Focused on ${withTelemetry[0].slot.label || withTelemetry[0].slot.slotId} · User vs 25% Share vs Total Pool`
      : `Comparing ${withTelemetry.length} slots · User vs 25% of Pool vs Total Pool (1h / 6h / 24h / 7d / Peak Hr)`;
  left.append(hTitle, hSub);

  if (withTelemetry.length > 0) {
    const telBounds = resolveSlotTelemetryWindowBounds(
      withTelemetry.map((x) => x.info),
      winId,
      refNowMs,
    );
    const maxUpdated = withTelemetry.reduce(
      (mx, x) => Math.max(mx, x.info.updatedMs ?? 0),
      0,
    );
    const updatedTs = maxUpdated > 0 ? maxUpdated : meta?.lastFetchedAtMs || refNowMs;
    const winMetaEl = document.createElement('span');
    winMetaEl.className = 'slot-pool-telemetry-window uq-num';
    winMetaEl.dataset.slotPoolTelemetryWindow = '1';
    const freshTxt = refreshing
      ? 'Refreshing…'
      : `Updated ${formatFreshnessAge(Math.max(0, refNowMs - updatedTs))}`;
    const winRangeTxt = telBounds.mixedPeaks
      ? `Per-slot Peak 1h (${formatPtWindowRange(telBounds.startMs, telBounds.endMs, '7d')})`
      : formatPtWindowRange(telBounds.startMs, telBounds.endMs, telBounds.durLabel);
    winMetaEl.textContent = `Window: ${winRangeTxt} · ${freshTxt}`;
    winMetaEl.title = `Selected window ${winRangeTxt} · Synced ${formatPtDateTime(updatedTs)}`;
    left.appendChild(winMetaEl);
  }

  const controls = document.createElement('div');
  controls.className = 'slot-pool-telemetry-controls';

  if (!meta?.omitWindowControls) {
    const winGroup = document.createElement('div');
    winGroup.className = 'slot-pool-seg-group';
    winGroup.setAttribute('role', 'group');
    winGroup.setAttribute('aria-label', 'Telemetry comparison window');
    for (const w of WIN_TABS) {
      const active = winId === w.id;
      const btn = createButton({
        label: w.label,
        variant: active ? 'tonal' : 'ghost',
        size: 'sm',
        pressed: active,
        className: `slot-pool-seg-btn${active ? ' is-active' : ''}`,
        onClick: () => callbacks.onSelectWindow(w.id),
      });
      const inner = (btn.querySelector('button') || btn) as HTMLButtonElement;
      inner.dataset.slotPoolTelemetryWin = w.id;
      winGroup.appendChild(btn);
    }
    controls.appendChild(winGroup);
  }

  if (withTelemetry.length > 1) {
    const layerGroup = document.createElement('div');
    layerGroup.className = 'slot-pool-seg-group';
    layerGroup.setAttribute('role', 'group');
    layerGroup.setAttribute('aria-label', 'All-slot chart series');
    for (const l of LAYER_TABS) {
      const active = layer === l.id;
      const btn = createButton({
        label: l.label,
        variant: active ? 'tonal' : 'ghost',
        size: 'sm',
        pressed: active,
        className: `slot-pool-seg-btn${active ? ' is-active' : ''}`,
        onClick: () => callbacks.onSelectLayer(l.id),
      });
      const inner = (btn.querySelector('button') || btn) as HTMLButtonElement;
      inner.dataset.slotPoolTelemetryLayer = l.id;
      layerGroup.appendChild(btn);
    }
    controls.appendChild(layerGroup);
  }

  hdr.append(left, controls);
  sec.appendChild(hdr);

  if (withTelemetry.length === 0) {
    sec.appendChild(
      createStateCard({
        state: 'empty',
        title: 'Slot pool telemetry pending',
        message:
          'Run model sync to populate 7-day per-slot user vs 25% share vs pool telemetry and serving latency charts.',
      }),
    );
    return sec;
  }

  if (!meta?.omitSummaryCards) {
    // 1. Multi-window User vs 25% Pool vs Total Pool comparison cards
    const cardsGrid = document.createElement('div');
    cardsGrid.className =
      withTelemetry.length === 1 ? 'slot-pool-cards-grid is-single' : 'slot-pool-cards-grid';
    cardsGrid.dataset.slotPoolTelemetryCards = '1';
    for (const item of withTelemetry) {
      cardsGrid.appendChild(
        makeTelemetryCard(
          item.slot,
          item.info,
          winId,
          item.color,
          host,
          refNowMs,
          refreshing,
        ),
      );
    }
    sec.appendChild(cardsGrid);
  }

  // 2. Separate Per-Metric 7-Day Hourly Plots
  const hasSeries = withTelemetry.some((x) => x.info.series7d.length > 0);
  if (hasSeries) {
    const firstLbls = withTelemetry[0]?.info.labels;
    const plotSpecs: MetricPlotSpec[] = [
      {
        id: 'requests_admitted',
        title: 'Requests Admitted (req/h)',
        unit: 'req/h',
        kind: 'user_vs_pool',
        getUser: (p) => p.userRequests,
        getPool: (p) => p.poolRequests,
      },
      {
        id: 'tokens_input',
        title: 'Input Tokens (tok/h)',
        unit: 'tok/h',
        kind: 'user_vs_pool',
        getUser: (p) => p.userTokensIn,
        getPool: (p) => p.poolTokensIn,
      },
      {
        id: 'tokens_output',
        title: 'Output Tokens (tok/h)',
        unit: 'tok/h',
        kind: 'user_vs_pool',
        getUser: (p) => p.userTokensOut,
        getPool: (p) => p.poolTokensOut,
      },
      {
        id: 'tokens_thought',
        title: 'Thinking Tokens (tok/h)',
        unit: 'tok/h',
        kind: 'user_vs_pool',
        getUser: (p) => p.userTokensThought,
        getPool: (p) => p.poolTokensThought,
      },
      {
        id: 'tokens_total',
        title: 'Total Tokens (tok/h)',
        unit: 'tok/h',
        kind: 'user_vs_pool',
        getUser: (p) => p.userTotalTokens,
        getPool: (p) => p.poolTotalTokens,
      },
      {
        id: 'cache_hit_pct',
        title: 'Prompt Cache Hit Rate (%)',
        unit: '%',
        yMode: 'percent',
        kind: 'user_vs_pool',
        getUser: (p) => p.userCacheHitPct,
        getPool: (p) => p.poolCacheHitPct,
      },
      {
        id: 'denials_429',
        title: '429 Denials (req/h)',
        unit: '429/h',
        kind: 'user_vs_pool',
        getUser: (p) => p.userErrors429,
        getPool: (p) => p.poolDenied429,
      },
      {
        id: 'pool_compute_units',
        title: firstLbls?.computeTitle || 'Pool Compute Units (units/h)',
        unit: 'units/h',
        kind: 'dual_pool',
        getPool: (p) => p.poolSmearedComputeUnits,
        getSecondaryPool: (p) => p.poolAdmittedComputeUnits,
        primaryLabel: 'Smeared',
        secondaryLabel: 'Admitted',
      },
      {
        id: 'gen_parity',
        title:
          firstLbls?.genParityTitle ||
          'Backend Gen vs Gateway Out+Think (tok/h)',
        unit: 'tok/h',
        kind: 'dual_pool',
        getPool: (p) => p.poolBackendGeneratedTokens,
        getSecondaryPool: (p) =>
          p.poolTokensOut != null || p.poolTokensThought != null
            ? (p.poolTokensOut ?? 0) + (p.poolTokensThought ?? 0)
            : null,
        primaryLabel: firstLbls?.genParityPrimary || 'Backend Gen',
        secondaryLabel: firstLbls?.genParitySecondary || 'Gateway Out+Think',
      },
      {
        id: 'ttft_ms',
        title: 'TTFT P50 & Mean (ms)',
        unit: 'ms',
        kind: 'dual_pool',
        getPool: (p) => p.poolTtftP50Ms,
        getSecondaryPool: (p) => p.poolTtftMeanMs,
        primaryLabel: 'TTFT P50',
        secondaryLabel: 'TTFT Mean',
        yFmt: (v) => `${Math.round(v)}ms`,
      },
      {
        id: 'decode_slot_util',
        title: 'Decode Slot Utilization (%)',
        unit: '%',
        yMode: 'percent',
        kind: 'single_pool',
        getPool: (p) => p.poolDecodeSlotUtilPct,
        primaryLabel: 'Decode Util %',
      },
    ];

    const plotsGrid = document.createElement('div');
    plotsGrid.className = 'slot-pool-tel-plots-grid';
    plotsGrid.dataset.slotPoolTelemetryPlots = '1';
    const singleFocus = withTelemetry.length === 1;
    const appendPlot = (spec: MetricPlotSpec): void => {
      plotsGrid.appendChild(
        buildMetricPlotCard(
          spec,
          withTelemetry,
          singleFocus,
          layer,
          winId,
          host,
        ),
      );
    };
    const syncCount = typeof requestAnimationFrame === 'function' ? 0 : plotSpecs.length;
    for (let i = 0; i < syncCount; i++) {
      appendPlot(plotSpecs[i]);
    }
    if (syncCount < plotSpecs.length) {
      let cursor = syncCount;
      const pumpPlots = (): void => {
        if (!plotsGrid.isConnected) return;
        const end = Math.min(cursor + 2, plotSpecs.length);
        while (cursor < end) {
          appendPlot(plotSpecs[cursor++]);
        }
        if (cursor < plotSpecs.length) {
          requestAnimationFrame(pumpPlots);
        }
      };
      requestAnimationFrame(() => {
        if (plotsGrid.isConnected) requestAnimationFrame(pumpPlots);
      });
    }
    sec.appendChild(plotsGrid);
  }

  return sec;
}
