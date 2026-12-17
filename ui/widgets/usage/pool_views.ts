import {
  createBadge,
  createButton,
  createDetailKV,
  createStateCard,
  createTable,
  createTimeseriesChart,
  fmtDurationMs,
  fmtRate,
  formatPtTime,
  niceAxisMax,
  resolveQuotaRegime,
  type TableColumn,
  type TimeseriesBand,
  type TimeseriesMarker,
  type TimeseriesSeries,
  type TimeseriesThreshold,
} from '@imp/components';
import {
  computeGuardrailSummary,
  dangerStateInfo,
  formatLimitBasis,
  GUARDRAIL_DIM_PLAIN,
  proximityTone,
} from './regime';
import type {
  CatalogModelItem,
  QuotaBucketItem,
  QuotaHistoryPayload,
  QuotaRegime,
  SlotRollupItem,
  UsageQuotaHostAdapter,
} from './types';

export interface PoolViewCallbacks {
  onSelectPool: (key: string) => void;
  onOpenGuardrail: (slotId: string) => void;
  onExplorePoolUsage: (query: string) => void;
}

interface PoolEntry {
  key: string;
  label: string;
  surfaceTag: string;
  provider: string;
  regime: QuotaRegime;
  urgency: number;
  dangerTone?: 'ok' | 'warn' | 'bad' | 'idle';
  utilText: string;
  rateText: string;
  resetOrGateText: string;
  usageText: string;
  reqs24h: number;
  agentsCount: number;
  isHiddenOrIdle: boolean;
  bucket: QuotaBucketItem | null;
  slot: SlotRollupItem | null;
  model: CatalogModelItem | null;
}

function extractPoolSurfaceTag(bucketKey: string, provider: string): string {
  const parts = bucketKey.split(':').map((p) => p.trim()).filter(Boolean);
  if (parts.length >= 3) return parts[1];
  if (parts.length === 2 && parts[0].toLowerCase() === provider.toLowerCase()) return '';
  return '';
}

function fmtBucketMins(count: number, total: number): string {
  const mins = count * 5;
  if (mins === 0) return `0m of 24h (0/${total} 5m bins)`;
  if (mins < 60) return `${mins}m of 24h (${count}/${total} 5m bins)`;
  return `${(mins / 60).toFixed(1)}h of 24h (${count}/${total} 5m bins)`;
}

export { formatPtTime };

const REGIME_LABELS: Record<QuotaRegime, string> = {
  shared_guardrail: 'Shared Guardrail',
  windowed_pool: 'Windowed Pool',
  rate_ceiling: 'Rate Ceiling',
  unmetered: 'Unmetered',
  unknown: 'Quota Unknown',
};

function regimeTone(
  r: QuotaRegime,
  urgency: number,
  dangerTone?: 'ok' | 'warn' | 'bad' | 'idle',
): 'ok' | 'warn' | 'bad' | 'idle' {
  if (r === 'unmetered' || r === 'unknown') return 'idle';
  if (dangerTone) return dangerTone;
  return proximityTone(urgency);
}

function fmtEtaToExhaust(etaMs: number | null, resetTimeMs: number | null): string {
  if (etaMs == null || etaMs <= 0) return 'Not burning out';
  if (etaMs >= 1e12) {
    return formatPtTime(etaMs) || fmtDurationMs(Math.max(0, etaMs - Date.now()));
  }
  const dur = fmtDurationMs(etaMs);
  if (resetTimeMs != null && resetTimeMs > Date.now()) {
    const msToReset = resetTimeMs - Date.now();
    return `${dur} (${etaMs <= msToReset ? 'before reset' : 'after reset'})`;
  }
  return dur;
}

function buildPoolEntries(
  payload: QuotaHistoryPayload,
  host: UsageQuotaHostAdapter,
): PoolEntry[] {
  const entries: PoolEntry[] = [];
  const seenKeys = new Set<string>();
  const labelCounts = new Map<string, number>();
  for (const b of payload.quotaBuckets) {
    const raw = (b.label || b.bucketKey).trim();
    labelCounts.set(raw, (labelCounts.get(raw) || 0) + 1);
  }

  for (const b of payload.quotaBuckets) {
    const matchedModel =
      payload.models.find((m) => m.bucketKey === b.bucketKey) || null;
    const matchedSlot =
      payload.slotRollups.find(
        (s) =>
          s.bucketKey === b.bucketKey ||
          s.slotId === b.bucketKey ||
          (matchedModel?.slotId ? s.slotId === matchedModel.slotId : false),
      ) || null;
    const gb = b.guardrailBounds || matchedSlot?.guardrailBounds || null;
    const regime = resolveQuotaRegime(matchedModel, b, gb);
    seenKeys.add(b.bucketKey);
    if (matchedSlot?.slotId) seenKeys.add(matchedSlot.slotId);

    const perBucketUsage = payload.perBucket?.[b.bucketKey] || null;
    const reqs24h = perBucketUsage?.requests ?? matchedSlot?.mine24h.reqs ?? 0;
    const tok24h = perBucketUsage?.totalTokens ?? matchedSlot?.mine24h.totalTokens ?? 0;
    const agentsCount =
      b.activeAgents.length ||
      b.activeAgentsCount ||
      matchedSlot?.activeAgents.length ||
      0;

    let urgency = 0;
    let dangerTone: 'ok' | 'warn' | 'bad' | 'idle' | undefined;
    let utilText = regime === 'unmetered' ? 'Unmetered' : 'Quota unknown';
    let rateText = '—';
    let resetOrGateText = regime === 'unmetered' ? 'No cap' : 'Unmeasured';

    if (regime === 'shared_guardrail' && gb) {
      const gs = computeGuardrailSummary(gb);
      const danger = dangerStateInfo(gs);
      urgency =
        gs.verdict === 'TRIPPED'
          ? Math.max(1, gs.liveProximity, gs.peakProximity)
          : Math.max(gs.liveProximity, gs.peakProximity);
      dangerTone = danger.tone === 'info' ? 'idle' : danger.tone;
      utilText = `Peak ${(gs.peakProximity * 100).toFixed(1)}% of your limit`;
      rateText = `Now ${(gs.liveProximity * 100).toFixed(1)}%`;
      resetOrGateText = danger.label;
    } else if (regime === 'windowed_pool') {
      const rem = b.remainingPct ?? (b.remainingFraction != null ? b.remainingFraction * 100 : null);
      const used = rem != null ? Math.max(0, 100 - rem) : b.usedPct ?? 0;
      urgency = used / 100;
      utilText = rem != null ? `${rem.toFixed(0)}% left` : 'Active';
      rateText = b.burnPctPerHr != null ? `${b.burnPctPerHr.toFixed(1)}%/hr` : '0%/hr';
      resetOrGateText = b.resetTimeMs
        ? `Reset ${formatPtTime(b.resetTimeMs) || 'scheduled'}`
        : b.window || 'Windowed';
    } else if (regime === 'rate_ceiling') {
      const cap = b.capacity;
      const err429 =
        matchedSlot?.capacity429Pct ??
        b.aggregateCapacity429Pct ??
        matchedModel?.aggregateCapacity429Pct ??
        0;
      const rpm = matchedSlot?.mine1h.rpm ?? b.aggregateRpm ?? 0;
      urgency = Math.min(1, err429 / 10);
      utilText = cap != null ? `Cap ${cap} ${b.capacityUnit}` : 'Rate capped';
      rateText = `${rpm.toFixed(1)} RPM`;
      resetOrGateText = err429 > 0 ? `${err429.toFixed(1)}% 429` : 'Healthy';
    }

    const baseLabel = (b.label || b.bucketKey).trim();
    const surfaceTag = extractPoolSurfaceTag(b.bucketKey, b.provider);
    const displayLabel =
      surfaceTag && ((labelCounts.get(baseLabel) || 0) > 1 || !baseLabel.toLowerCase().includes(surfaceTag.toLowerCase()))
        ? `${baseLabel} · ${surfaceTag}`
        : baseLabel;

    const usageBits: string[] = [];
    if (reqs24h > 0) usageBits.push(`${host.fmtCompact(reqs24h)} req`);
    if (tok24h > 0) usageBits.push(`${host.fmtCompact(tok24h)} tok`);
    if (agentsCount > 0) usageBits.push(`${agentsCount} ag`);
    const usageText = usageBits.length ? usageBits.join(' · ') : 'Idle';

    const looksHidden = /\(hidden\)|^unclassified$/i.test(baseLabel);
    const remPctVal = b.remainingPct ?? (b.remainingFraction != null ? b.remainingFraction * 100 : null);
    const isUntouchedFull =
      regime === 'windowed_pool' &&
      remPctVal != null &&
      remPctVal >= 99.5 &&
      (b.burnPctPerHr == null || b.burnPctPerHr < 0.05) &&
      reqs24h === 0 &&
      agentsCount === 0;

    entries.push({
      key: b.bucketKey,
      label: displayLabel,
      surfaceTag,
      provider: b.provider,
      regime,
      urgency,
      dangerTone,
      utilText,
      rateText,
      resetOrGateText,
      usageText,
      reqs24h,
      agentsCount,
      isHiddenOrIdle: (looksHidden || isUntouchedFull) && reqs24h === 0 && agentsCount === 0,
      bucket: b,
      slot: matchedSlot,
      model: matchedModel,
    });
  }

  for (const s of payload.slotRollups) {
    const key = s.bucketKey || s.slotId;
    if (seenKeys.has(key)) continue;
    const matchedModel = payload.models.find((m) => m.slotId === s.slotId) || null;
    const regime = resolveQuotaRegime(matchedModel, null, s.guardrailBounds);
    seenKeys.add(key);

    let urgency = 0;
    let dangerTone: 'ok' | 'warn' | 'bad' | 'idle' | undefined;
    let utilText = `${s.mine24h.reqs} reqs`;
    let rateText = `${s.mine1h.rpm.toFixed(1)} RPM`;
    let resetOrGateText = s.capacity429Pct ? `${s.capacity429Pct.toFixed(1)}% 429` : 'Unmetered';
    if (regime === 'shared_guardrail' && s.guardrailBounds) {
      const gs = computeGuardrailSummary(s.guardrailBounds);
      const danger = dangerStateInfo(gs);
      urgency =
        gs.verdict === 'TRIPPED'
          ? Math.max(1, gs.liveProximity, gs.peakProximity)
          : Math.max(gs.liveProximity, gs.peakProximity);
      dangerTone = danger.tone === 'info' ? 'idle' : danger.tone;
      utilText = `Peak ${(gs.peakProximity * 100).toFixed(1)}% of your limit`;
      rateText = `Now ${(gs.liveProximity * 100).toFixed(1)}%`;
      resetOrGateText = danger.label;
    }
    const usageBits: string[] = [];
    if (s.mine24h.reqs > 0) usageBits.push(`${host.fmtCompact(s.mine24h.reqs)} req`);
    if (s.activeAgents.length > 0) usageBits.push(`${s.activeAgents.length} ag`);

    entries.push({
      key,
      label: s.label || s.slotId,
      surfaceTag: '',
      provider: s.provider,
      regime,
      urgency,
      dangerTone,
      utilText,
      rateText,
      resetOrGateText,
      usageText: usageBits.length ? usageBits.join(' · ') : 'Idle',
      reqs24h: s.mine24h.reqs,
      agentsCount: s.activeAgents.length,
      isHiddenOrIdle: false,
      bucket: null,
      slot: s,
      model: matchedModel,
    });
  }

  return entries.sort(
    (a, b) =>
      Number(a.isHiddenOrIdle) - Number(b.isHiddenOrIdle) ||
      b.urgency - a.urgency ||
      b.reqs24h - a.reqs24h ||
      b.agentsCount - a.agentsCount,
  );
}

function renderSelectedPoolDetail(
  entry: PoolEntry,
  payload: QuotaHistoryPayload,
  host: UsageQuotaHostAdapter,
  cb: PoolViewCallbacks,
): HTMLElement {
  const card = document.createElement('div');
  card.className = 'uq-card';
  card.dataset.poolRegime = entry.regime;

  const hdr = document.createElement('div');
  hdr.className = 'uq-card-hdr';
  const titleWrap = document.createElement('div');
  titleWrap.className = 'uq-actions-row';
  const strong = document.createElement('strong');
  strong.textContent = entry.label;
  const badge = createBadge(REGIME_LABELS[entry.regime], {
    variant: 'state',
    state: regimeTone(entry.regime, entry.urgency, entry.dangerTone),
  });
  titleWrap.append(strong, badge);

  const ctas = document.createElement('div');
  ctas.className = 'uq-actions-row';
  if (entry.regime === 'shared_guardrail') {
    const slotId = entry.slot?.slotId || entry.bucket?.guardrailBounds?.slotId || entry.key;
    ctas.appendChild(
      createButton({
        label: 'Open in Slot Pools & Guardrails →',
        variant: 'filled',
        size: 'sm',
        onClick: () => cb.onOpenGuardrail(slotId),
      }),
    );
  }
  ctas.appendChild(
    createButton({
      label: 'Explore in Usage →',
      variant: 'tonal',
      size: 'sm',
      onClick: () => cb.onExplorePoolUsage(`pool:${entry.key}`),
    }),
  );
  hdr.append(titleWrap, ctas);
  card.appendChild(hdr);

  if (entry.regime === 'shared_guardrail') {
    const gb = entry.bucket?.guardrailBounds || entry.slot?.guardrailBounds;
    const gs = gb ? computeGuardrailSummary(gb) : null;
    const danger = dangerStateInfo(gs);
    const ld = gs ? gs.dims[gs.liveDim] : null;
    const hasEp = gb ? gb.endpointSource !== 'unavailable' : false;
    const limitSummary = ld
      ? (() => {
          const ldPlain = GUARDRAIL_DIM_PLAIN[ld.id];
          const effCap = Math.max(ld.minFloor, ld.nowShareCap);
          const basis = formatLimitBasis(ld, hasEp, {
            totalLabel: `${fmtRate(ld.nowTotal, ld.unit)} ${ldPlain.unitLabel}`,
            shareCapLabel: `${fmtRate(ld.nowShareCap, ld.unit)} ${ldPlain.unitLabel}`,
          });
          return `${fmtRate(effCap, ld.unit)} ${ldPlain.unitLabel} — ${basis}`;
        })()
      : '—';
    card.appendChild(
      createDetailKV([
        ['Status', gs ? danger.label : 'Shared Guardrail'],
        ['Current rate', gs ? `${(gs.liveProximity * 100).toFixed(1)}% of your limit` : '—'],
        ['Your limit', limitSummary],
        ['24h peak', gs ? `${(gs.peakProximity * 100).toFixed(1)}% of your limit` : '—'],
        [
          '24h throttled',
          gs
            ? fmtBucketMins(gs.frequency.trippedBuckets, gs.frequency.totalBuckets || 288)
            : '—',
        ],
      ]),
    );
    return card;
  }

  if (entry.regime === 'unmetered') {
    const unmeteredBadge = createBadge('Unmetered — no finite quota cap', {
      variant: 'state',
      state: 'ok',
    });
    const reqs24 = entry.slot?.mine24h.reqs ?? entry.model?.mineReqs1h ?? 0;
    const tok24 = entry.slot?.mine24h.totalTokens ?? entry.model?.mineTokens24h ?? 0;
    card.append(
      unmeteredBadge,
      createDetailKV([
        ['Provider', entry.provider || '—'],
        ['24h Requests', host.fmtCompact(reqs24)],
        ['24h Tokens', host.fmtCompact(tok24)],
        ['Your Agents', entry.bucket?.activeAgents.join(', ') || 'None'],
      ]),
    );
    return card;
  }

  if (entry.regime === 'windowed_pool' && entry.bucket) {
    const b = entry.bucket;
    const remPct =
      b.remainingPct ?? (b.remainingFraction != null ? b.remainingFraction * 100 : null);
    const runway = document.createElement('div');
    runway.className = 'uq-runway-grid';
    const tiles: Array<[string, string]> = [
      [
        'Remaining',
        remPct != null
          ? `${remPct.toFixed(1)}%${b.capacity != null ? ` (${host.fmtCompact((remPct / 100) * b.capacity)} ${b.capacityUnit})` : ''}`
          : '—',
      ],
      ['Burn Rate', b.burnPctPerHr != null ? `${b.burnPctPerHr.toFixed(2)}%/hr` : '—'],
      ['ETA to Exhaust', fmtEtaToExhaust(b.etaToExhaustMs, b.resetTimeMs)],
      ['Reset (PT)', b.resetTimeMs ? formatPtTime(b.resetTimeMs) : b.window || '—'],
    ];
    for (const [lbl, val] of tiles) {
      const tile = document.createElement('div');
      tile.className = 'uq-runway-tile';
      const l = document.createElement('span');
      l.className = 'uq-runway-lbl';
      l.textContent = lbl;
      const v = document.createElement('span');
      v.className = 'uq-runway-val';
      v.textContent = val;
      tile.append(l, v);
      runway.appendChild(tile);
    }
    card.appendChild(runway);

    const bucketSamples = payload.samples
      .filter((s) => s.bucketKey === b.bucketKey && s.remainingPct != null)
      .sort((a, c) => a.tsMs - c.tsMs);
    if (bucketSamples.length > 0) {
      const markers: TimeseriesMarker[] = b.resetTimeMs
        ? [
            {
              key: 'reset',
              tsMs: b.resetTimeMs,
              label: `Reset ${formatPtTime(b.resetTimeMs)}`,
              color: 'var(--working)',
              strokeStyle: 'dashed',
            },
          ]
        : [];
      const remainingPts: Array<{ tsMs: number; value: number | null }> = [];
      for (let idx = 0; idx < bucketSamples.length; idx++) {
        const s = bucketSamples[idx];
        const prev = idx > 0 ? bucketSamples[idx - 1] : null;
        if (
          prev &&
          prev.remainingPct != null &&
          s.remainingPct != null &&
          s.remainingPct - prev.remainingPct >= 15 &&
          s.tsMs > prev.tsMs
        ) {
          remainingPts.push({
            tsMs: Math.round((prev.tsMs + s.tsMs) / 2),
            value: null,
          });
        }
        remainingPts.push({ tsMs: s.tsMs, value: s.remainingPct });
      }
      const series: TimeseriesSeries[] = [
        {
          key: 'remaining',
          label: 'Remaining %',
          color: 'var(--accent)',
          fillArea: true,
          fillOpacity: 0.12,
          points: remainingPts,
        },
      ];
      if (b.burnPctPerHr != null && b.burnPctPerHr > 0 && remPct != null) {
        const lastSample = bucketSamples[bucketSamples.length - 1];
        const endTs = b.resetTimeMs && b.resetTimeMs > lastSample.tsMs
          ? b.resetTimeMs
          : lastSample.tsMs + 4 * 3_600_000;
        const hrs = (endTs - lastSample.tsMs) / 3_600_000;
        const projEnd = Math.max(0, remPct - b.burnPctPerHr * hrs);
        series.push({
          key: 'projection',
          label: 'Linear burn projection',
          color: 'var(--waiting)',
          strokeStyle: 'dashed',
          points: [
            { tsMs: lastSample.tsMs, value: remPct },
            { tsMs: endTs, value: projEnd },
          ],
        });
      }
      card.appendChild(
        createTimeseriesChart({
          series,
          yMode: 'percent',
          yUnit: '%',
          yMin: 0,
          yMax: 100,
          markers,
          height: 210,
          ariaLabel: `${entry.label} depletion history`,
        }),
      );
    }
    card.appendChild(
      createDetailKV([
        ['Weights', b.weightsText || '—'],
        ['Co-Tenants', b.topModels.join(', ') || '—'],
      ]),
    );
    return card;
  }

  // rate_ceiling (scope strictly to pool's models via byAgentSeries; never plot global unfiltered RPM)
  const cap = entry.bucket?.capacity ?? null;
  const ceilingThresholds: TimeseriesThreshold[] =
    cap != null && cap > 0
      ? [{ key: 'cap', value: cap, label: `Ceiling ${cap}`, color: 'var(--bad)', strokeStyle: 'dashed' }]
      : [];
  const poolModels = new Set<string>([
    ...(entry.bucket?.topModels || []),
    ...(entry.slot?.variants || []),
    ...(entry.model ? [entry.model.id] : []),
  ]);
  const poolMatch = (m: string): boolean =>
    poolModels.has(m) || (entry.bucket != null && m === entry.bucket.bucketKey);

  const byTs = new Map<number, { reqs: number; errs429: number }>();
  for (const ag of payload.byAgentSeries) {
    if (ag.isOthers || !poolMatch(ag.lastModel)) continue;
    for (const pt of ag.points) {
      const cur = byTs.get(pt.tsMs) || { reqs: 0, errs429: 0 };
      cur.reqs += pt.requests;
      cur.errs429 += pt.errors429;
      byTs.set(pt.tsMs, cur);
    }
  }
  const sortedTs = Array.from(byTs.keys()).sort((a, b) => a - b);
  const stepMs =
    sortedTs.length >= 2 ? Math.max(60_000, sortedTs[1] - sortedTs[0]) : 60_000;
  const stepMins = Math.max(1, stepMs / 60_000);
  const pts = sortedTs.map((tsMs) => {
    const v = byTs.get(tsMs)!;
    return {
      tsMs,
      requestsPerMin: v.reqs / stepMins,
      errors429: v.errs429,
    };
  });

  const rateBands: TimeseriesBand[] = [];
  let bandStart: number | null = null;
  let bandEnd = 0;
  for (const pt of pts) {
    if (pt.errors429 > 0) {
      if (bandStart == null) {
        bandStart = pt.tsMs;
        bandEnd = pt.tsMs + stepMs;
      } else if (pt.tsMs <= bandEnd + stepMs * 0.5) {
        bandEnd = pt.tsMs + stepMs;
      } else {
        rateBands.push({
          key: `429-${rateBands.length}`,
          startTsMs: bandStart,
          endTsMs: bandEnd,
          tone: 'bad',
          color: 'var(--chart-overload-band)',
          minWidthPx: 3,
        });
        bandStart = pt.tsMs;
        bandEnd = pt.tsMs + stepMs;
      }
    } else if (bandStart != null) {
      rateBands.push({
        key: `429-${rateBands.length}`,
        startTsMs: bandStart,
        endTsMs: bandEnd,
        tone: 'bad',
        color: 'var(--chart-overload-band)',
        minWidthPx: 3,
      });
      bandStart = null;
    }
  }
  if (bandStart != null) {
    rateBands.push({
      key: `429-${rateBands.length}`,
      startTsMs: bandStart,
      endTsMs: bandEnd,
      tone: 'bad',
      color: 'var(--chart-overload-band)',
      minWidthPx: 3,
    });
  }

  const maxRpm = pts.reduce((m, p) => Math.max(m, p.requestsPerMin), cap || 1);
  card.appendChild(
    createTimeseriesChart({
      series: pts.length
        ? [
            {
              key: 'rpm',
              label: 'Mine RPM',
              color: 'var(--accent)',
              fillArea: true,
              fillOpacity: 0.1,
              points: pts.map((p) => ({ tsMs: p.tsMs, value: p.requestsPerMin })),
            },
          ]
        : [],
      yUnit: 'req/m',
      yMin: 0,
      yMax: niceAxisMax(maxRpm * 1.15),
      thresholds: ceilingThresholds,
      bands: rateBands,
      height: 210,
      ariaLabel: `${entry.label} rate ceiling chart`,
      emptyText: 'No pool-scoped rate samples in selected time window.',
    }),
  );
  const rpm1h = entry.slot?.mine1h.rpm ?? entry.bucket?.aggregateRpm;
  const cap429 = entry.slot?.capacity429Pct ?? entry.bucket?.aggregateCapacity429Pct;
  const user429 = entry.slot?.userQuota429Pct ?? entry.bucket?.aggregateUserQuota429Pct;
  const err5xx = entry.slot?.errors5xxPct ?? entry.bucket?.aggregateErrors5xxPct;
  card.appendChild(
    createDetailKV([
      ['Mine 1h RPM', rpm1h != null ? rpm1h.toFixed(2) : '—'],
      ['Capacity 429 %', host.fmtPct(cap429)],
      ['User Quota 429 %', host.fmtPct(user429)],
      ['5xx %', host.fmtPct(err5xx)],
    ]),
  );
  return card;
}

export function renderPoolViews(
  payload: QuotaHistoryPayload,
  focusKey: string,
  host: UsageQuotaHostAdapter,
  cb: PoolViewCallbacks,
): HTMLElement {
  const root = document.createElement('div');
  root.className = 'uq-stack';
  root.dataset.usageMode = 'pools';

  const entries = buildPoolEntries(payload, host);
  if (!entries.length) {
    root.appendChild(
      createStateCard({
        state: 'empty',
        title: 'No quota pools or slots discovered',
        message: 'Pools and rate ceilings appear once model discovery populates Store buckets.',
      }),
    );
    return root;
  }

  const selected = entries.find((e) => e.key === focusKey) || entries[0];
  const activeEntries = entries.filter((e) => !e.isHiddenOrIdle);
  const idleEntries = entries.filter((e) => e.isHiddenOrIdle);
  const primaryEntries = activeEntries.length > 0 ? activeEntries : entries;

  interface PoolTableRow extends Record<string, unknown> {
    key: string;
    pool: string;
    regime: string;
    util: string;
    rate: string;
    gate: string;
    usage: string;
  }
  const toRows = (list: PoolEntry[]): PoolTableRow[] =>
    list.map((e) => ({
      key: e.key,
      pool: e.label,
      regime: REGIME_LABELS[e.regime],
      util: e.utilText,
      rate: e.rateText,
      gate: e.resetOrGateText,
      usage: e.usageText,
    }));
  const cols: TableColumn<PoolTableRow>[] = [
    { key: 'pool', label: 'Pool', width: '27%' },
    { key: 'util', label: 'Headroom / Limit', numeric: true, width: '17%' },
    { key: 'rate', label: 'Burn / Now', numeric: true, width: '12%' },
    { key: 'gate', label: 'Reset', width: '16%' },
    { key: 'usage', label: 'My 24h Usage', numeric: true, width: '14%' },
    { key: 'regime', label: 'Regime', width: '14%' },
  ];

  const renderPoolTable = (list: PoolEntry[]): HTMLElement => {
    const rows = toRows(list);
    const tbl = createTable({
      columns: cols,
      rows,
      onRowClick: (row) => cb.onSelectPool(String(row.key)),
    });
    const trEls = tbl.querySelectorAll('tbody tr');
    trEls.forEach((tr, idx) => {
      if (rows[idx]?.key === selected.key) tr.classList.add('is-focused');
    });
    return tbl;
  };

  const tableCard = document.createElement('div');
  tableCard.className = 'uq-card uq-table-wrap';
  tableCard.appendChild(renderPoolTable(primaryEntries));

  root.append(tableCard, renderSelectedPoolDetail(selected, payload, host, cb));

  if (activeEntries.length > 0 && idleEntries.length > 0) {
    const det = document.createElement('details');
    det.className = 'uq-idle-pools-details';
    det.dataset.idlePoolsToggle = '1';
    if (idleEntries.some((e) => e.key === selected.key)) {
      det.open = true;
    }
    const sum = document.createElement('summary');
    sum.textContent = `${idleEntries.length} idle / hidden pools (100% left or unclassified)`;
    det.appendChild(sum);
    const idleWrap = document.createElement('div');
    idleWrap.className = 'uq-table-wrap';
    idleWrap.appendChild(renderPoolTable(idleEntries));
    det.appendChild(idleWrap);
    root.appendChild(det);
  }
  return root;
}
