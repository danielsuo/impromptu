/** Shared Quota Utilization (% Used & Burn Rate), multi-series SVG chart, and Source Links. */
import {
  createBanner,
  createButton,
  createStateCard,
  createTimeseriesChart,
  fmtDurationCompact,
  isSafeHttpUrl,
  kindBadgeLabel,
  patchText,
  type ImpTimeseriesChart,
  type TimeseriesChartConfig,
  type TimeseriesSeries,
} from '@imp/components';

const QUOTA_PANEL_STYLE_ID = 'imp-quota-panel-css';
const QUOTA_PANEL_CSS = `@layer widgets {
  .imp-src-links { display: flex; flex-wrap: wrap; gap: 6px 10px; align-items: center; min-width: 0; max-width: 100%; }
  .imp-src-links.is-compact { gap: var(--imp-space-1) var(--imp-space-2); }
  .imp-src-pill {
    display: inline-flex; flex-wrap: wrap; align-items: center; gap: var(--imp-space-1); min-height: var(--imp-space-6); max-width: 100%; min-width: 0;
    box-sizing: border-box; padding: 2px 0; font-size: var(--imp-fs-xs); color: var(--fg);
    font-family: var(--imp-font-mono);
  }
  .imp-src-links.is-compact .imp-src-pill { min-height: 22px; font-size: var(--imp-fs-2xs); }
  .imp-src-kind { flex-shrink: 0; font-size: var(--imp-fs-2xs); font-weight: 600; color: var(--muted); }
  .imp-src-pill.is-local .imp-src-kind { color: var(--working); }
  .imp-src-pill.is-quota .imp-src-kind { color: var(--waiting); }
  .imp-src-anchor { color: var(--accent); text-decoration: none; font-weight: 600; overflow-wrap: anywhere; min-width: 0; }
  .imp-src-anchor:hover { text-decoration: underline; }
  .imp-src-lbl { font-weight: 600; color: var(--fg); }
  .imp-src-path { font-size: var(--imp-fs-2xs); color: var(--muted); overflow-wrap: anywhere; min-width: 0; max-width: 100%; }
  .imp-src-copy { flex-shrink: 0; }
  .imp-src-more, .imp-src-empty { font-size: var(--imp-fs-2xs); color: var(--muted); }
  .imp-qmap-model-btn {
    border: 0; padding: 0 2px; background: transparent; color: var(--accent); font: inherit;
    font-family: var(--imp-font-mono); font-weight: 600; cursor: pointer; text-decoration: underline;
  }
  .imp-qrow-sources { margin-top: var(--imp-space-1); }
  .w-usage-legend { display: flex; flex-wrap: wrap; gap: 6px; margin-top: 6px; }
  .w-usage-legend-pill {
    display: inline-flex; align-items: center; gap: var(--imp-space-1); padding: 2px var(--imp-space-2); border-radius: var(--imp-radius-pill);
    border: 1px solid var(--imp-hairline); background: var(--imp-surface-low);
    color: var(--fg); font: inherit; font-size: var(--imp-fs-2xs); cursor: pointer;
  }
  .w-usage-legend-pill.is-hidden { opacity: 0.45; text-decoration: line-through; }
  .w-usage-dot { width: var(--imp-space-2); height: var(--imp-space-2); border-radius: var(--imp-radius-pill); flex-shrink: 0; }
  .w-usage-qmap { display: flex; flex-wrap: wrap; align-items: center; gap: 6px; margin: 6px 0; }
  .w-usage-ctrl-lbl { font-size: var(--imp-fs-2xs); font-weight: 600; color: var(--muted); }
  .w-usage-qmap-chip {
    display: inline-flex; flex-wrap: wrap; align-items: center; gap: var(--imp-space-1); padding: var(--imp-space-1) var(--imp-space-2); border-radius: var(--imp-radius-sm);
    font-size: var(--imp-fs-2xs); background: var(--imp-surface-low); border: 1px solid var(--imp-hairline);
  }
  .w-usage-qmap-chip.is-nolimit { border-color: color-mix(in oklch, var(--working) 35%, transparent); }
  .w-usage-nolimit-banner {
    padding: var(--imp-space-2) 10px; border-radius: var(--imp-radius-sm); font-size: var(--imp-fs-xs); color: var(--fg);
    background: var(--imp-surface-low); border: 1px solid var(--imp-hairline);
  }
  .w-usage-qbars { display: flex; flex-direction: column; gap: 6px; margin-top: var(--imp-space-2); }
  .w-usage-qrow {
    padding: var(--imp-space-2) 10px; border-radius: var(--imp-radius-sm); background: var(--imp-surface-low);
    border: 1px solid var(--imp-hairline); display: flex; flex-direction: column; gap: var(--imp-space-1);
  }
  .w-usage-qrow.is-active-bucket { border-color: color-mix(in oklch, var(--accent) 45%, var(--imp-hairline)); }
  .w-usage-qrow-top, .w-usage-qrow-bot { display: flex; justify-content: space-between; align-items: center; gap: var(--imp-space-2); flex-wrap: wrap; font-size: var(--imp-fs-xs); }
  .w-usage-qrow-bot { font-size: var(--imp-fs-2xs); color: var(--muted); }
  .w-usage-qname { display: inline-flex; flex-wrap: wrap; align-items: center; gap: var(--imp-space-1); min-width: 0; font-weight: 600; }
  .w-usage-qbadge {
    display: inline-flex; align-items: center; gap: 2px; padding: 2px 6px; border-radius: var(--imp-radius-xs);
    font-size: var(--imp-fs-2xs); font-weight: 600; background: var(--imp-surface-high); color: var(--muted);
  }
  .w-usage-qbadge.is-active {
    color: var(--working); background: color-mix(in oklch, var(--working) 12%, var(--imp-surface-base));
  }
  .w-usage-qrow-bar { display: grid; grid-template-columns: minmax(72px, 1fr) auto; gap: var(--imp-space-2); align-items: center; min-width: 0; }
  .w-usage-qval { white-space: nowrap; font-size: var(--imp-fs-2xs); font-weight: 600; color: var(--fg); text-align: right; font-variant-numeric: tabular-nums; }
  .w-usage-qtrack { height: 6px; border-radius: var(--imp-radius-pill); background: var(--imp-surface-high); overflow: hidden; }
  .w-usage-qfill { width: 100%; height: 100%; border-radius: var(--imp-radius-pill); transform-origin: left center; transition: transform var(--imp-dur-normal) var(--imp-ease-out); }
  .w-usage-qfill.is-nolimit { opacity: 0.45; }
}`;

/** Inject quota panel & source links CSS once into document.head. */
export function ensureQuotaPanelStyles(): void {
  if (typeof document === 'undefined' || document.getElementById(QUOTA_PANEL_STYLE_ID)) return;
  const style = document.createElement('style');
  style.id = QUOTA_PANEL_STYLE_ID;
  style.textContent = QUOTA_PANEL_CSS;
  document.head.appendChild(style);
}

ensureQuotaPanelStyles();

const QUOTA_CHART_COLORS = [
  'var(--imp-chart-1)',
  'var(--imp-chart-2)',
  'var(--imp-chart-3)',
  'var(--imp-chart-4)',
  'var(--imp-chart-5)',
  'var(--imp-chart-6)',
  'var(--imp-chart-7)',
  'var(--imp-chart-8)',
];

/** Reconcile keyed child elements in-place without flickering. */
function reconcileKeyed<T, E extends Element>(
  parent: Element,
  items: T[],
  keyOf: (item: T) => string,
  attrName: string,
  createEl: (key: string) => E,
  updateEl: (el: E, item: T, idx: number) => void,
  startAfter: Element | null = null,
): void {
  const existing = new Map<string, E>();
  const stale: Element[] = [];
  for (const child of Array.from(parent.children)) {
    if (startAfter && child === startAfter) continue;
    const k = child.getAttribute(attrName);
    if (k !== null) existing.set(k, child as E);
    else if (!startAfter) stale.push(child);
  }
  const wanted = new Set<string>(items.map(keyOf));
  for (const el of stale) el.remove();
  for (const [k, el] of existing) if (!wanted.has(k)) el.remove();
  let cursor: Element | null = startAfter ? startAfter.nextElementSibling : parent.firstElementChild;
  for (let i = 0; i < items.length; i++) {
    const item = items[i];
    const key = keyOf(item);
    let el = existing.get(key);
    if (!el) {
      el = createEl(key);
      el.setAttribute(attrName, key);
    }
    updateEl(el, item, i);
    if (el !== cursor) parent.insertBefore(el, cursor);
    cursor = el.nextElementSibling;
  }
}

/** Copy text to clipboard and temporarily update the trigger button label. */
function copyToClipboard(text: string, btn: HTMLButtonElement): void {
  const orig = btn.textContent || 'Copy';
  const finish = (ok: boolean): void => {
    btn.textContent = ok ? 'Copied' : 'Failed';
    window.setTimeout(() => {
      if (btn.isConnected) btn.textContent = orig;
    }, 1200);
  };
  if (navigator.clipboard?.writeText) {
    void navigator.clipboard.writeText(text).then(() => finish(true), () => finish(false));
  } else {
    finish(false);
  }
}

/**
 * Render clickable monitoring, config, API, and copyable local source links.
 * @param {?Array<*>} links
 * @param {*=} opts
 * @return {!HTMLElement}
 */
export function renderSourceLinks(
  links: readonly ImpSourceLink[] | null | undefined,
  opts?: { compact?: boolean; limit?: number; emptyText?: string },
): HTMLElement {
  const wrap = document.createElement('div');
  wrap.className = opts?.compact ? 'imp-src-links is-compact' : 'imp-src-links';
  const list = Array.isArray(links) ? links.filter((l) => l && (isSafeHttpUrl(l.url) || Boolean(l.path))) : [];
  const cap = opts?.limit && opts.limit > 0 ? opts.limit : list.length;
  const shown = list.slice(0, cap);
  if (shown.length === 0) {
    if (opts?.emptyText) {
      const empty = document.createElement('span');
      empty.className = 'imp-src-empty';
      empty.textContent = opts.emptyText;
      wrap.appendChild(empty);
    }
    return wrap;
  }
  for (const item of shown) {
    const kind = String(item.kind || 'src').toLowerCase();
    const chip = document.createElement('span');
    chip.className = `imp-src-pill is-${kind.replace(/[^a-z0-9_-]/g, '')}`;
    const tipParts = [item.detail, item.surface, item.url || item.path].filter(Boolean);
    if (tipParts.length) chip.title = tipParts.join(' · ');

    const badge = document.createElement('span');
    badge.className = 'imp-src-kind';
    badge.textContent = kindBadgeLabel(kind);
    chip.appendChild(badge);

    if (isSafeHttpUrl(item.url)) {
      const a = document.createElement('a');
      a.className = 'imp-src-anchor';
      a.href = String(item.url);
      a.target = '_blank';
      a.rel = 'noopener noreferrer';
      a.textContent = item.label || String(item.url);
      chip.appendChild(a);
    } else {
      const lbl = document.createElement('span');
      lbl.className = 'imp-src-lbl';
      lbl.textContent = item.label || 'Local';
      const code = document.createElement('code');
      code.className = 'imp-src-path';
      code.textContent = String(item.path || '');
      chip.append(lbl, code);
      if (item.path) {
        const cp = createButton({
          label: 'Copy',
          variant: 'outlined',
          size: 'sm',
          className: 'imp-src-copy',
          onClick: (ev) => {
            ev.preventDefault();
            ev.stopPropagation();
            const inner = (cp.querySelector('button') || cp) as HTMLButtonElement;
            copyToClipboard(String(item.path), inner);
          },
        });
        chip.appendChild(cp);
      }
    }
    wrap.appendChild(chip);
  }
  if (list.length > shown.length) {
    const more = document.createElement('span');
    more.className = 'imp-src-more';
    more.textContent = `+${list.length - shown.length} more`;
    wrap.appendChild(more);
  }
  return wrap;
}

type QuotaPlotOpts = ImpMultiSeriesOpts & { yUnit?: string };

/**
 * Render a multi-series SVG time-series chart by delegating to `<imp-timeseries-chart>`.
 * @param {?HTMLElement} container
 * @param {!Array<*>} seriesList
 * @param {!Array<string>} xLabels
 * @param {*=} opts
 */
export function renderMultiSeriesSvg(
  container: HTMLElement | null,
  seriesList: readonly ImpSvgSeries[],
  xLabels: readonly string[],
  opts?: QuotaPlotOpts,
): void {
  if (!container) return;
  const mappedSeries: TimeseriesSeries[] = seriesList.map((s) => ({
    key: s.key,
    label: s.label,
    color: s.color,
    values: s.values,
    points: s.points,
    hidden: s.hidden,
  }));
  const cfg: TimeseriesChartConfig = {
    series: mappedSeries,
    xLabels,
    xDomain: opts?.xDomain,
    yUnit: opts?.yUnit,
    yMode: opts?.yMode,
    yFmt: opts?.yFmt,
    emptyText: opts?.emptyText,
    splitDropThreshold: opts?.splitDropThreshold,
    thresholds: (opts?.thresholdLines || []).map((t, idx) => ({
      key: `${idx}:${t.label || ''}`,
      value: t.value,
      label: t.label,
      color: t.color,
    })),
  };
  const existing = container.firstElementChild as ImpTimeseriesChart | null;
  if (existing && existing.tagName.toLowerCase() === 'imp-timeseries-chart') {
    existing.config = cfg;
    return;
  }
  container.replaceChildren(createTimeseriesChart(cfg));
}

/**
 * Map active and assigned agents onto normalized quota buckets.
 * @param {!Array<*>} buckets
 * @param {!Array<*>} agents
 * @param {!Array<*>=} catalogModels
 * @param {string=} defaultModel
 * @return {!ImpAgentBucketResolution}
 */
export function resolveAgentBuckets(
  buckets: readonly ImpQuotaBucketView[],
  agents: ReadonlyArray<Record<string, unknown>>,
  catalogModels?: ReadonlyArray<{ id: string; aliases?: readonly string[]; primaryBucketKey?: string; buckets?: readonly string[]; bucket?: string }>,
  defaultModel?: string,
): ImpAgentBucketResolution {
  const byBucket = new Map<string, ImpBucketAgentBinding>();
  const modelToBuckets = new Map<string, string[]>();
  const knownBuckets = new Set(buckets.map((b) => b.bucketKey));
  const canon = new Map<string, string>();
  for (const b of buckets) {
    if (b.bucketKey) canon.set(b.bucketKey, b.bucketKey);
    if (b.bucketId && !canon.has(b.bucketId)) canon.set(b.bucketId, b.bucketKey);
  }
  const addModelBucket = (rawId: unknown, rawB: string): void => {
    const id = typeof rawId === 'string' ? rawId.trim() : '';
    const bkey = canon.get(rawB) || rawB;
    if (!id || !bkey) return;
    for (const key of [id, id.toLowerCase()]) {
      const arr = modelToBuckets.get(key) || [];
      if (!arr.includes(bkey)) arr.push(bkey);
      modelToBuckets.set(key, arr);
    }
  };
  for (const m of catalogModels || []) {
    const pb = m.primaryBucketKey || m.bucket || (m.buckets && m.buckets[0]) || '';
    if (pb) {
      addModelBucket(m.id, pb);
      for (const al of m.aliases || []) addModelBucket(al, pb);
    }
  }
  const matchBucket = (rawModel: string): string => {
    const m = rawModel.trim();
    if (!m) return '';
    const direct = modelToBuckets.get(m) || modelToBuckets.get(m.toLowerCase());
    if (direct && direct.length) return direct[0];
    const colonIdx = m.indexOf(':');
    const bare = colonIdx > 0 ? m.slice(colonIdx + 1) : m;
    const viaBare = modelToBuckets.get(bare) || modelToBuckets.get(bare.toLowerCase());
    if (viaBare && viaBare.length) return viaBare[0];
    if (knownBuckets.has(m)) return m;
    for (const bk of knownBuckets) {
      if (bk.endsWith(`:${bare}`) || bk.endsWith(`/${bare}`)) return bk;
    }
    return '';
  };
  const ensure = (k: string): ImpBucketAgentBinding => {
    let b = byBucket.get(k);
    if (!b) {
      b = { activeCount: 0, assignedCount: 0, activeModels: new Map(), assignedModels: new Map() };
      byBucket.set(k, b);
    }
    return b;
  };
  for (const ag of agents) {
    const meta = (ag.meta && typeof ag.meta === 'object' ? ag.meta : {}) as Record<string, unknown>;
    const spec = (ag.spec && typeof ag.spec === 'object' ? ag.spec : {}) as Record<string, unknown>;
    const rawM = String(meta.runtime_model || spec.model || ag.model || meta.model || defaultModel || '').trim();
    const metaB = typeof meta.bucket_key === 'string' ? meta.bucket_key.trim() : '';
    const bkey = (rawM ? matchBucket(rawM) : '') || (canon.get(metaB) || metaB);
    if (!bkey) continue;
    const isActive = ag.online !== undefined ? Boolean(ag.online) : (!ag.offline && !ag.stale);
    const bind = ensure(bkey);
    bind.assignedCount += 1;
    if (rawM) bind.assignedModels.set(rawM, (bind.assignedModels.get(rawM) || 0) + 1);
    if (isActive) {
      bind.activeCount += 1;
      if (rawM) bind.activeModels.set(rawM, (bind.activeModels.get(rawM) || 0) + 1);
    }
  }
  for (const qb of buckets) {
    if (qb.activeAgentsCount > 0 || qb.assignedAgentsCount > 0) {
      const bind = ensure(qb.bucketKey);
      bind.activeCount = Math.max(bind.activeCount, qb.activeAgentsCount);
      bind.assignedCount = Math.max(bind.assignedCount, qb.assignedAgentsCount, bind.activeCount);
    }
  }
  let totalActiveMapped = 0;
  let totalAssignedMapped = 0;
  for (const v of byBucket.values()) {
    totalActiveMapped += v.activeCount;
    totalAssignedMapped += v.assignedCount;
  }
  const sig = [...byBucket.entries()]
    .sort((a, b) => a[0].localeCompare(b[0]))
    .map(([k, v]) => `${k}:${v.activeCount}/${v.assignedCount}:${[...v.activeModels.entries()].map(([m, c]) => `${m}=${c}`).sort().join(',')}`)
    .join(';') + `|ag=${agents.length}`;
  return {
    byBucket,
    totalAgents: agents.length,
    totalActiveMapped,
    totalAssignedMapped,
    useAssignedFallback: totalActiveMapped === 0 && totalAssignedMapped > 0,
    signature: sig,
  };
}

/**
 * Format a model-count map into a concise summary string.
 * @param {!Map<string, number>} models
 * @return {string}
 */
function fmtModelMap(models: Map<string, number>): string {
  const entries = [...models.entries()].sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0]));
  if (!entries.length) return '';
  if (entries.length === 1) return entries[0][0];
  const head = entries.slice(0, 2).map(([m, c]) => `${m} ×${c}`).join(', ');
  return entries.length > 2 ? `${head}, +${entries.length - 2}` : head;
}

/**
 * Normalize snapshot and history quota buckets into shared Quota Utilization views.
 * @param {!Array<*>} snapBuckets
 * @param {!Array<*>} histBuckets
 * @param {!Array<*>} samples
 * @return {!Array<!ImpQuotaBucketView>}
 */
export function buildQuotaBucketViews(
  snapBuckets: ReadonlyArray<Record<string, unknown>>,
  histBuckets: ReadonlyArray<Record<string, unknown>>,
  samples: ReadonlyArray<Record<string, unknown>>,
): ImpQuotaBucketView[] {
  const histMap = new Map<string, Record<string, unknown>>();
  for (const hb of histBuckets) {
    const k = String(hb.bucket_key || '');
    if (k) histMap.set(k, hb);
  }
  const sampleMap = new Map<string, Array<{ tsMs: number; remainingFraction: number }>>();
  for (const s of samples) {
    const k = String(s.bucket_key || '');
    const rf = typeof s.remaining_fraction === 'number'
      ? s.remaining_fraction
      : typeof s.remaining_pct === 'number' ? Math.max(0, Math.min(1, s.remaining_pct / 100)) : null;
    if (!k || rf == null) continue;
    const arr = sampleMap.get(k) || [];
    arr.push({ tsMs: Number(s.ts_ms || 0), remainingFraction: rf });
    sampleMap.set(k, arr);
  }
  const numOpt = (v: unknown): number | null => (typeof v === 'number' && Number.isFinite(v) ? v : null);
  return snapBuckets.map((b) => {
    const bkey = String(b.bucketKey ?? b.bucket_key ?? '');
    const hb = histMap.get(bkey);
    const noLim = Boolean(hb?.no_limit ?? b.noLimit ?? b.no_limit);
    const remPct = noLim ? 100 : (numOpt(hb?.remaining_pct) ?? numOpt(b.remainingPct ?? b.remaining_pct));
    const usedPct = noLim
      ? 0
      : (numOpt(hb?.used_pct) ?? numOpt(b.usedPct ?? b.used_pct) ?? (remPct != null ? Math.max(0, 100 - remPct) : null));
    const burn = numOpt(hb?.burn_pct_per_hr) ?? numOpt(b.burnPctPerHr ?? b.burn_pct_per_hr);
    const absBurn = burn != null ? Math.abs(burn) : null;
    const etaMs =
      numOpt(hb?.eta_exhaust_ms) ??
      (remPct != null && absBurn != null && absBurn > 0.05 ? (remPct / absBurn) * 3_600_000 : null);
    const meta = (hb?.meta && typeof hb.meta === 'object'
      ? hb.meta
      : (b.meta && typeof b.meta === 'object' ? b.meta : {})) as Record<string, unknown>;
    const rawLinks = (b.sourceLinks ?? hb?.source_links ?? meta.source_links) as ImpSourceLink[] | undefined;
    return {
      bucketKey: bkey,
      bucketId: String(b.bucketId ?? b.bucket_id ?? bkey),
      surface: String(b.surface ?? hb?.surface ?? ''),
      displayName: String(b.displayName ?? b.display_name ?? b.bucketId ?? bkey),
      noLimit: noLim,
      usedPct,
      remainingPct: remPct,
      usedUnitsEst: numOpt(hb?.used_units_est) ?? numOpt(b.usedUnitsEst ?? b.used_units_est),
      capacity: numOpt(hb?.capacity) ?? numOpt(b.capacity),
      capacityUnit: String(hb?.capacity_unit ?? b.capacityUnit ?? b.capacity_unit ?? ''),
      burnPctPerHr: absBurn,
      burnWindowLabel: String(hb?.burn_window_label ?? b.burnWindowLabel ?? b.burn_window_label ?? meta.burn_window_label ?? ''),
      sharedModelCount: numOpt(hb?.shared_model_count ?? b.sharedModelCount ?? b.shared_model_count ?? meta.shared_model_count),
      estWeightedUnits1h: numOpt(hb?.est_weighted_units_1h ?? b.estWeightedUnits1h ?? b.est_weighted_units_1h ?? meta.est_weighted_units_1h),
      estWeightedUnits24h: numOpt(hb?.est_weighted_units_24h ?? b.estWeightedUnits24h ?? b.est_weighted_units_24h ?? meta.est_weighted_units_24h),
      etaExhaustMs: etaMs,
      resetInMs: numOpt(hb?.reset_in_ms) ?? numOpt(b.resetInMs ?? b.reset_in_ms),
      activeAgentsCount: Number(b.activeAgentsCount ?? b.active_agents_count ?? 0),
      assignedAgentsCount: Number(b.assignedAgentsCount ?? b.assigned_agents_count ?? 0),
      history: (sampleMap.get(bkey) || []).sort((x, y) => x.tsMs - y.tsMs),
      sourceLinks: Array.isArray(rawLinks) ? rawLinks : [],
    };
  });
}

/**
 * Format a Unix timestamp in milliseconds as HH:MM PT.
 * @param {number} tsMs
 * @return {string}
 */
function shortPtTime(tsMs: number): string {
  return new Date(tsMs).toLocaleTimeString('en-US', {
    timeZone: 'America/Los_Angeles',
    hour: '2-digit',
    minute: '2-digit',
    hour12: false,
  }) + ' PT';
}

/** Reconcile Active Agents' Quota Mapping chips in place. */
function patchQuotaMapping(
  mapEl: HTMLElement | null,
  mapList: readonly ImpQuotaBucketView[],
  res: ImpAgentBucketResolution,
  countOf: (bkey: string) => number,
  modelsOf: (bkey: string) => Map<string, number>,
  verbOf: (n: number) => string,
  onSelectModel?: (modelId: string) => void,
): void {
  if (!mapEl) return;
  let lbl = mapEl.querySelector<HTMLElement>('.w-usage-ctrl-lbl');
  if (!lbl) {
    lbl = document.createElement('span');
    lbl.className = 'w-usage-ctrl-lbl';
    lbl.textContent = "Active Agents' Quota Mapping:";
    mapEl.replaceChildren(lbl);
  }
  if (mapList.length > 0) {
    reconcileKeyed(
      mapEl,
      [...mapList],
      (qb) => qb.bucketKey,
      'data-qmap-key',
      () => {
        const chip = document.createElement('span');
        chip.className = 'w-usage-qmap-chip';
        return chip;
      },
      (chip, qb) => {
        const cnt = countOf(qb.bucketKey);
        const mEntries = [...modelsOf(qb.bucketKey).entries()].sort((a, b) => b[1] - a[1]);
        const status = qb.noLimit ? 'NO_LIMIT · Unmetered' : `${(qb.usedPct ?? 0).toFixed(1)}% used`;
        const sig = `${qb.bucketKey}|${status}|${cnt}|${mEntries.map(([m, c]) => `${m}:${c}`).join(',')}`;
        chip.classList.toggle('is-nolimit', qb.noLimit);
        if (chip.dataset.mapSig !== sig) {
          chip.dataset.mapSig = sig;
          chip.replaceChildren();
          const bkCode = document.createElement('code');
          bkCode.textContent = qb.bucketKey;
          const stB = document.createElement('b');
          stB.textContent = ` ${status}`;
          const tail = document.createTextNode(cnt > 0 ? ` ← ${cnt} ${verbOf(cnt)}` : ' · 0 agents assigned');
          chip.append(bkCode, stB, tail);
          if (mEntries.length > 0) {
            chip.appendChild(document.createTextNode(' ('));
            mEntries.slice(0, 3).forEach(([mid, mc], idx) => {
              if (idx > 0) chip.appendChild(document.createTextNode(', '));
              const txt = mEntries.length > 1 ? `${mid} ×${mc}` : mid;
              if (onSelectModel) {
                const btn = document.createElement('button');
                btn.type = 'button';
                btn.className = 'imp-qmap-model-btn';
                btn.textContent = txt;
                btn.onclick = () => onSelectModel(mid);
                chip.appendChild(btn);
              } else {
                const mcEl = document.createElement('code');
                mcEl.textContent = txt;
                chip.appendChild(mcEl);
              }
            });
            chip.appendChild(document.createTextNode(')'));
          }
        }
      },
      lbl,
    );
  } else {
    const hint = res.totalAgents > 0
      ? `No active agent model mapped to a quota bucket (${res.totalAgents} agents in store) — showing account-wide pools.`
      : 'No active agents in store — showing account-wide pools.';
    reconcileKeyed(
      mapEl,
      [{ key: '__empty', hint }],
      (x) => x.key,
      'data-qmap-key',
      () => {
        const s = document.createElement('span');
        s.className = 'w-usage-card-sub';
        return s;
      },
      (s, x) => patchText(s, x.hint),
      lbl,
    );
  }
}

/** Render the % Used multi-series SVG chart and interactive legend pills. */
function patchQuotaPlot(
  plotEl: HTMLElement | null,
  finiteQ: readonly ImpQuotaBucketView[],
  noLimitQ: readonly ImpQuotaBucketView[],
  modelsOf: (bkey: string) => Map<string, number>,
  opts: ImpQuotaUtilizationOpts,
): void {
  if (!plotEl) return;
  const plotBuckets = finiteQ.slice(0, 8);
  if (!plotBuckets.length) {
    if (noLimitQ.length > 0) {
      const mTags = [...new Set(noLimitQ.flatMap((qb) => [...modelsOf(qb.bucketKey).keys()]))];
      const msgFrag = document.createDocumentFragment();
      msgFrag.appendChild(document.createTextNode('Active agents'));
      if (mTags.length) {
        msgFrag.appendChild(document.createTextNode(' ('));
        mTags.forEach((m, idx) => {
          if (idx > 0) msgFrag.appendChild(document.createTextNode(', '));
          const c = document.createElement('code');
          c.textContent = m;
          msgFrag.appendChild(c);
        });
        msgFrag.appendChild(document.createTextNode(')'));
      }
      msgFrag.appendChild(document.createTextNode(' run on '));
      const nlCode = document.createElement('code');
      nlCode.textContent = 'NO_LIMIT';
      msgFrag.appendChild(nlCode);
      msgFrag.appendChild(document.createTextNode(' ('));
      noLimitQ.forEach((qb, idx) => {
        if (idx > 0) msgFrag.appendChild(document.createTextNode(', '));
        const c = document.createElement('code');
        c.textContent = qb.bucketKey;
        msgFrag.appendChild(c);
      });
      msgFrag.appendChild(
        document.createTextNode('). Switch to All Account Pools above to inspect shared provider pools.'),
      );
      const b = createBanner({
        tone: 'info',
        title: '0% Finite Cap Burn — Active Agents Run on NO_LIMIT',
        message: msgFrag,
      });
      b.classList.add('w-usage-nolimit-banner');
      plotEl.replaceChildren(b);
    } else {
      plotEl.replaceChildren(
        createStateCard({
          state: 'empty',
          title: 'No finite quota buckets match the current filter.',
        }),
      );
    }
    return;
  }
  const tsSet = new Set<number>();
  for (const qb of plotBuckets) for (const hp of qb.history) tsSet.add(hp.tsMs);
  const qTsList = [...tsSet].sort((a, b) => a - b);
  const minTs = qTsList[0] ?? 0;
  const maxTs = qTsList[qTsList.length - 1] ?? minTs;
  const xDomain = qTsList.length ? { minTs, maxTs } : undefined;
  const xLbls = qTsList.length >= 2
    ? [shortPtTime(minTs), shortPtTime(Math.round((minTs + maxTs) / 2)), shortPtTime(maxTs)]
    : qTsList.length === 1
      ? [shortPtTime(minTs)]
      : [];
  const seriesList: ImpSvgSeries[] = plotBuckets.map((qb, i) => {
    const ownPts = qb.history.map((hp) => ({
      tsMs: hp.tsMs,
      value: Math.max(0, Math.min(100, (1 - hp.remainingFraction) * 100)),
    }));
    if (!ownPts.length && qb.usedPct != null && qTsList.length) {
      ownPts.push({ tsMs: maxTs, value: qb.usedPct });
    }
    const lbl = qb.displayName || qb.bucketId || qb.bucketKey;
    return {
      key: `q:${qb.bucketKey}`,
      label: qb.surface ? `${lbl} (${qb.surface})` : lbl,
      color: QUOTA_CHART_COLORS[i % QUOTA_CHART_COLORS.length],
      values: ownPts.map((p) => p.value),
      points: ownPts,
      hidden: opts.hiddenSeries.has(`q:${qb.bucketKey}`),
    };
  });
  let chartBox = plotEl.querySelector<HTMLElement>('[data-qchart-box]');
  let legBox = plotEl.querySelector<HTMLElement>('[data-qchart-legend]');
  if (!chartBox || !legBox) {
    plotEl.replaceChildren();
    chartBox = document.createElement('div');
    chartBox.setAttribute('data-qchart-box', '1');
    legBox = document.createElement('div');
    legBox.className = 'w-usage-legend';
    legBox.setAttribute('data-qchart-legend', '1');
    plotEl.append(chartBox, legBox);
  }
  renderMultiSeriesSvg(chartBox, seriesList, xLbls, { yMode: 'percent', yFmt: (v) => `${Math.round(v)}%`, xDomain, splitDropThreshold: 15 });
  reconcileKeyed(
    legBox,
    seriesList,
    (s) => s.key,
    'data-qleg-key',
    (key) => {
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'w-usage-legend-pill';
      const dot = document.createElement('span');
      dot.className = 'w-usage-dot';
      btn.append(dot, document.createElement('span'));
      btn.onclick = () => {
        if (opts.hiddenSeries.has(key)) opts.hiddenSeries.delete(key);
        else opts.hiddenSeries.add(key);
        opts.onToggleSeries?.(key);
      };
      return btn;
    },
    (btn, s) => {
      btn.classList.toggle('is-hidden', s.hidden);
      const dot = btn.firstElementChild as HTMLElement;
      if (dot) dot.style.background = s.color;
      patchText(btn.lastElementChild, s.label);
    },
  );
}

/** Reconcile per-bucket Quota Utilization bars, burn/ETA telemetry, and source links. */
function patchQuotaBars(
  barsEl: HTMLElement | null,
  ordered: ImpQuotaBucketView[],
  countOf: (bkey: string) => number,
  modelsOf: (bkey: string) => Map<string, number>,
  verbOf: (n: number) => string,
): void {
  if (!barsEl) return;
  if (!ordered.length) {
    barsEl.replaceChildren(
      createStateCard({
        state: 'empty',
        title: 'No quota buckets in this view.',
      }),
    );
    return;
  }
  reconcileKeyed(
    barsEl,
    ordered,
    (qb) => qb.bucketKey,
    'data-qrow-key',
    (key) => {
      const el = document.createElement('div');
      el.className = 'w-usage-qrow';
      el.setAttribute('data-qrow-key', key);
      el.setAttribute('data-mdet-bucket', key);
      el.innerHTML =
        '<div class="w-usage-qrow-top"><div class="w-usage-qname"><strong data-q-name></strong> <code data-q-id></code> <span class="w-usage-card-sub" data-q-surf></span></div><span class="w-usage-qbadge" data-q-agents></span></div>' +
        '<div class="w-usage-qrow-bar"><div class="w-usage-qtrack"><div class="w-usage-qfill" data-q-fill></div></div><div class="w-usage-qval imp-num" data-q-pct></div></div>' +
        '<div class="w-usage-qrow-bot"><span class="imp-num" data-q-units></span><span class="imp-num" data-q-burn></span></div>' +
        '<div class="imp-qrow-sources" data-q-sources></div>';
      return el;
    },
    (el, qb) => {
      const cnt = countOf(qb.bucketKey);
      const mTxt = fmtModelMap(modelsOf(qb.bucketKey));
      el.classList.toggle('is-active-bucket', cnt > 0);
      el.classList.toggle('is-nolimit', qb.noLimit);
      const disp = qb.displayName || '';
      const bid = qb.bucketId || qb.bucketKey;
      const nameEl = el.querySelector<HTMLElement>('[data-q-name]');
      const idEl = el.querySelector<HTMLElement>('[data-q-id]');
      if (nameEl && idEl) {
        if (disp && disp !== bid) {
          patchText(nameEl, disp);
          nameEl.style.display = '';
          patchText(idEl, bid);
        } else {
          patchText(nameEl, '');
          nameEl.style.display = 'none';
          patchText(idEl, bid);
        }
      }
      patchText(el.querySelector('[data-q-surf]'), qb.surface || '');
      const agEl = el.querySelector('[data-q-agents]') as HTMLElement | null;
      if (agEl) {
        agEl.classList.toggle('is-active', cnt > 0);
        agEl.classList.toggle('is-shared', cnt <= 0);
        patchText(
          agEl,
          cnt > 0
            ? `${cnt} ${verbOf(cnt)}${mTxt ? ` (${mTxt})` : ''}`
            : '0 active agents · shared account pool',
        );
      }
      const pct = qb.noLimit ? 0 : Math.max(0, Math.min(100, qb.usedPct ?? 0));
      patchText(el.querySelector('[data-q-pct]'), qb.noLimit ? 'NO_LIMIT' : `${pct.toFixed(1)}% used`);
      const fill = el.querySelector<HTMLElement>('[data-q-fill]');
      if (fill) {
        const scale = qb.noLimit ? 1 : Math.max(0.01, Math.min(1, pct / 100));
        fill.classList.toggle('is-nolimit', qb.noLimit);
        fill.style.transform = `scaleX(${scale.toFixed(4)})`;
        fill.style.background = qb.noLimit
          ? 'var(--working)'
          : pct >= 85 ? 'var(--bad)' : pct >= 60 ? 'var(--waiting)' : 'var(--working)';
      }
      const unitsParts: string[] = [];
      unitsParts.push(
        qb.noLimit
          ? 'NO_LIMIT · Unmetered pool (0% finite cap burn)'
          : qb.capacity != null && qb.usedUnitsEst != null
            ? `${Math.round(qb.usedUnitsEst).toLocaleString()}/${Math.round(qb.capacity).toLocaleString()} ${qb.capacityUnit || ''}`.trim()
            : qb.capacityUnit || 'pool',
      );
      if (qb.sharedModelCount != null && qb.sharedModelCount > 1) {
        unitsParts.push(`Shared across ${qb.sharedModelCount} models`);
      }
      patchText(el.querySelector('[data-q-units]'), unitsParts.join(' · '));
      const burnParts: string[] = [];
      const burnVal = qb.burnPctPerHr != null ? Math.abs(qb.burnPctPerHr) : null;
      const remVal = qb.remainingPct != null ? qb.remainingPct : (qb.usedPct != null ? Math.max(0, 100 - qb.usedPct) : null);
      const etaMs = qb.etaExhaustMs ?? (burnVal != null && burnVal > 0.05 && remVal != null && remVal > 0 ? (remVal / burnVal) * 3_600_000 : null);
      if (!qb.noLimit && burnVal != null && burnVal > 0) {
        burnParts.push(`${burnVal.toFixed(1)}%/hr${qb.burnWindowLabel ? ` (${qb.burnWindowLabel})` : ''}`);
      }
      if (!qb.noLimit && etaMs != null && etaMs > 0 && (qb.resetInMs == null || qb.resetInMs <= 0 || etaMs <= qb.resetInMs)) {
        burnParts.push(`ETA ~${fmtDurationCompact(etaMs)}`);
      }
      if (qb.resetInMs != null) burnParts.push(`resets ${fmtDurationCompact(qb.resetInMs)}`);
      patchText(el.querySelector('[data-q-burn]'), burnParts.join(' · ') || '—');
      const srcHost = el.querySelector<HTMLElement>('[data-q-sources]');
      if (srcHost) {
        const srcSig = JSON.stringify(qb.sourceLinks || []);
        if (srcHost.dataset.srcSig !== srcSig) {
          srcHost.dataset.srcSig = srcSig;
          srcHost.replaceChildren(
            qb.sourceLinks && qb.sourceLinks.length > 0
              ? renderSourceLinks(qb.sourceLinks, { compact: true, limit: 6 })
              : document.createTextNode(''),
          );
        }
      }
    },
  );
}

/** Render the shared Quota Utilization panel (% Used chart, scope toggle, mapping, and bars). */
export function renderQuotaUtilizationPanel(
  targets: {
    subEl: HTMLElement | null;
    mapEl: HTMLElement | null;
    plotEl: HTMLElement | null;
    barsEl: HTMLElement | null;
    modelBtn?: HTMLButtonElement | null;
    activeBtn?: HTMLButtonElement | null;
    allBtn?: HTMLButtonElement | null;
  },
  opts: ImpQuotaUtilizationOpts,
): void {
  const { buckets, resolution: res, scope } = opts;
  const modelKeySet = new Set((opts.modelBucketKeys || []).filter(Boolean));
  const countOf = (bkey: string): number => {
    const b = res.byBucket.get(bkey);
    return b ? (res.useAssignedFallback ? b.assignedCount : b.activeCount) : 0;
  };
  const modelsOf = (bkey: string): Map<string, number> => {
    const b = res.byBucket.get(bkey);
    return b ? (res.useAssignedFallback ? b.assignedModels : b.activeModels) : new Map();
  };
  const verbOf = (n: number): string =>
    res.useAssignedFallback ? (n === 1 ? 'assigned agent' : 'assigned agents') : (n === 1 ? 'active agent' : 'active agents');

  const modelBuckets = buckets.filter((b) => modelKeySet.has(b.bucketKey));
  const activeBuckets = buckets
    .filter((b) => countOf(b.bucketKey) > 0)
    .sort((a, b) => countOf(b.bucketKey) - countOf(a.bucketKey) || Number(a.noLimit) - Number(b.noLimit) || (b.usedPct ?? 0) - (a.usedPct ?? 0));
  const hasActive = activeBuckets.length > 0;
  const effectiveScope: 'model' | 'active' | 'all' =
    scope === 'model' && modelBuckets.length > 0
      ? 'model'
      : scope === 'active' && hasActive
        ? 'active'
        : 'all';
  const scoped =
    effectiveScope === 'model'
      ? modelBuckets
      : effectiveScope === 'active'
        ? activeBuckets
        : buckets;

  if (targets.modelBtn) {
    targets.modelBtn.hidden = modelBuckets.length === 0;
    targets.modelBtn.classList.toggle('active', effectiveScope === 'model');
    targets.modelBtn.setAttribute('aria-pressed', effectiveScope === 'model' ? 'true' : 'false');
  }
  if (targets.activeBtn) {
    targets.activeBtn.classList.toggle('active', effectiveScope === 'active');
    targets.activeBtn.setAttribute('aria-pressed', effectiveScope === 'active' ? 'true' : 'false');
  }
  if (targets.allBtn) {
    targets.allBtn.textContent = `All Account Pools (${buckets.length})`;
    targets.allBtn.classList.toggle('active', effectiveScope === 'all');
    targets.allBtn.setAttribute('aria-pressed', effectiveScope === 'all' ? 'true' : 'false');
  }

  patchQuotaMapping(
    targets.mapEl,
    effectiveScope === 'model' ? modelBuckets : activeBuckets,
    res,
    countOf,
    modelsOf,
    verbOf,
    opts.onSelectModel,
  );
  const finiteQ = scoped
    .filter((b) => !b.noLimit && b.usedPct != null)
    .sort((a, b) => (countOf(b.bucketKey) > 0 ? 1 : 0) - (countOf(a.bucketKey) > 0 ? 1 : 0) || (b.usedPct ?? 0) - (a.usedPct ?? 0));
  const noLimitQ = scoped.filter((b) => b.noLimit).sort((a, b) => countOf(b.bucketKey) - countOf(a.bucketKey));
  const hiddenCount = Math.max(0, buckets.length - scoped.length);

  if (targets.subEl) {
    const scopeLabel = effectiveScope === 'model' ? 'This Model' : effectiveScope === 'active' ? 'Active Agents Only' : 'All Account Pools';
    patchText(
      targets.subEl,
      `${scopeLabel} · ${noLimitQ.length} NO_LIMIT (Unmetered) · ${finiteQ.length} finite${hiddenCount ? ` · ${hiddenCount} shared pools hidden` : ''}`,
    );
  }
  patchQuotaPlot(targets.plotEl, finiteQ, noLimitQ, modelsOf, opts);
  patchQuotaBars(targets.barsEl, [...finiteQ, ...noLimitQ], countOf, modelsOf, verbOf);
}

if (typeof window !== 'undefined') {
  window.IMP_COMPONENTS = Object.assign(window.IMP_COMPONENTS || {}, {
    renderSourceLinks,
    buildQuotaBucketViews,
    renderMultiSeriesSvg,
    resolveAgentBuckets,
    renderQuotaUtilizationPanel,
  });
}
