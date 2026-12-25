// Topbar/rail quota dial pill with centered tightest threshold % + compact risk-sorted <imp-popover> summary.

import type { DrivableSpec, JsonObject } from '@imp/core/drivable';
import { type ImpBadge, defineBadge } from '@imp/components/badge';
import { type ImpButton, defineButton } from '@imp/components/button';
import { ImpElement, type PropSpec, defineComponent, svgEl } from '@imp/components/element';
import { defineIcon } from '@imp/components/icon';
import { type ImpList, type ListActivateDetail, defineList } from '@imp/components/list';
import { type ImpMeter, defineMeter } from '@imp/components/meter';
import { type ImpRow, defineRow } from '@imp/components/row';
import { type ImpPopover, resolveAuxOpenKey, resolveAuxPlacement } from '@imp/components/popover';
import '@imp/components/tooltip';
import type { ImpTooltip } from '@imp/components/tooltip';
import {
  MISSING_VALUE,
} from '@imp/core/format';
import {
  DEFAULT_DIAL_DANGER_PCT,
  DEFAULT_DIAL_WARN_PCT,
  type ProjectedBucket,
  type QuotaDataInput,
  type QuotaMarker,
  type QuotaPillState,
  type QuotaSnapshot,
  type QuotaTone,
  evaluateQuotaRisk,
  formatCompactPct,
  formatShortDuration,
} from './quota_model';

const DIAL_CX = 16;
const DIAL_CY = 16;
const DIAL_R = 14;
const DIAL_START_DEG = 135;
const DIAL_SWEEP_DEG = 270;
const DIAL_ARC_PATH = describeDialTrack();

function dialPoint(radius: number, deg: number): readonly [number, number] {
  const rad = (deg * Math.PI) / 180;
  return [
    Math.round((DIAL_CX + radius * Math.cos(rad)) * 100) / 100,
    Math.round((DIAL_CY + radius * Math.sin(rad)) * 100) / 100,
  ];
}

function describeDialTrack(): string {
  const [x0, y0] = dialPoint(DIAL_R, DIAL_START_DEG);
  const [x1, y1] = dialPoint(DIAL_R, DIAL_START_DEG + DIAL_SWEEP_DEG);
  return `M ${x0} ${y0} A ${DIAL_R} ${DIAL_R} 0 1 1 ${x1} ${y1}`;
}

export const IMP_MODELS_QUOTA_PILL_TAG = 'imp-models-quota-pill' as const;

export interface QuotaNavigateDetail {
  readonly url: string;
  readonly view: 'quota' | 'agents' | 'settings';
  readonly params: Readonly<Record<string, string>>;
  readonly pool?: string;
  readonly model?: string;
  readonly replace?: boolean;
}

export function buildQuotaViewUrl(params?: Readonly<Record<string, string | undefined>>): string {
  const sp = new URLSearchParams();
  sp.set('view', 'quota');
  if (params) {
    for (const [k, v] of Object.entries(params)) {
      if (k !== 'view' && typeof v === 'string' && v.length > 0) sp.set(k, v);
    }
  }
  return `?${sp.toString()}`;
}

/** Formats the compact numeric label centered inside the 32x32 dial (without `%`), keeping non-zero `<0.5%` distinct from `0%`. */
export function formatDialPctNumber(pct: number | null, blocked = false): string | null {
  if (blocked) return '100';
  if (pct === null || !Number.isFinite(pct)) return null;
  const clean = Math.max(0, pct);
  if (clean === 0) return '0';
  const rounded = Math.round(clean);
  return rounded === 0 ? '<1' : String(rounded);
}

export interface QuotaRefreshDetail {
  readonly source: 'pill' | 'view' | 'drawer';
}

function usePluginDial(b: ProjectedBucket, pill: QuotaPillState): boolean {
  return (
    pill.dialMode === 'plugin' &&
    b.dial !== null &&
    pill.dialSource !== null &&
    b.dial.source.toLowerCase() === pill.dialSource.toLowerCase()
  );
}

function isPluginDialBlocked(b: ProjectedBucket, d: NonNullable<ProjectedBucket['dial']>): boolean {
  return d.state === 'blocked' || b.circuitRemainingMs !== null || (b.health === 'blocked' && d.isFresh);
}

function statusBadgeLabel(b: ProjectedBucket, pill: QuotaPillState): string {
  if (usePluginDial(b, pill)) {
    const d = b.dial!;
    if (isPluginDialBlocked(b, d)) return 'Blocked';
    if (d.proximityPct !== null) return d.pctText;
    if (d.state === 'stale') return 'Stale';
    return MISSING_VALUE;
  }
  if (b.health === 'blocked' || b.maxMetric5m?.state === 'blocked') return 'Blocked';
  if (b.health === 'exhausted') return 'Exhausted';
  if (b.capProximityPct !== null) return formatCompactPct(b.capProximityPct);
  switch (b.health) {
    case 'danger':
      return 'Critical';
    case 'warn':
      return 'Low';
    case 'stale':
      return b.windowExpired ? 'Reset passed' : 'Stale';
    case 'unmetered':
      return 'Unmetered';
    default:
      return MISSING_VALUE;
  }
}

function statusBadgeTone(b: ProjectedBucket, pill: QuotaPillState): QuotaTone {
  if (usePluginDial(b, pill)) {
    const d = b.dial!;
    if (isPluginDialBlocked(b, d)) return 'danger';
    if (d.proximityPct !== null) return d.tone;
    return d.state === 'stale' ? 'warn' : 'neutral';
  }
  if (b.health === 'blocked' || b.maxMetric5m?.state === 'blocked') return 'danger';
  if (b.capProximityPct !== null) {
    if (b.severity === 'danger' || b.capProximityPct >= DEFAULT_DIAL_DANGER_PCT) return 'danger';
    if (b.severity === 'warn' || b.capProximityPct >= DEFAULT_DIAL_WARN_PCT) return 'warn';
    return 'ok';
  }
  if (b.health === 'exhausted' || b.health === 'danger') return 'danger';
  if (b.health === 'warn' || b.health === 'stale') return 'warn';
  return 'neutral';
}

function compactMetricLabel(label: string, pair: string | null | undefined): string {
  if (!pair) return label;
  const sp = label.lastIndexOf(' ');
  if (sp <= 0) return label;
  return pair.endsWith(label.slice(sp)) ? label.slice(0, sp) : label;
}

function popoverRowSubtitle(b: ProjectedBucket, pill: QuotaPillState): string {
  if (usePluginDial(b, pill)) {
    const d = b.dial!;
    if (d.state === 'stale') return d.summaryText.replace(`${MISSING_VALUE} · `, '');
    if (d.state === 'unknown') return 'No usage reported';
    const parts: string[] = [];
    if (d.label) parts.push(compactMetricLabel(d.label, d.usagePairText));
    if (d.usagePairText) parts.push(d.usagePairText);
    else if (d.state === 'blocked') parts.push(d.summaryText);
    if (d.window && d.window !== pill.windowLabel) parts.push(d.window);
    return parts.join(' · ') || d.summaryText;
  }
  if (b.constraints.some((c) => c.kind === 'rolling_budget') && b.capProximityPct !== null) {
    const parts: string[] = [];
    if (b.capUsagePairText) parts.push(b.capUsagePairText);
    if (b.resetInMs !== null) parts.push(`resets ${formatShortDuration(b.resetInMs)}`);
    else if (b.window && b.window !== pill.windowLabel) parts.push(b.window);
    return parts.join(' · ') || b.reasonText;
  }
  if (b.maxMetric5m !== null && (b.capWindowLabel === null || b.capWindowLabel === '5m')) {
    const m = b.maxMetric5m;
    const base =
      m.state === 'blocked'
        ? `${m.label} · ${m.levelText}`
        : m.rawPairText
          ? `${compactMetricLabel(m.label, m.rawPairText)} · ${m.rawPairText}`
          : `${m.label} · ${m.levelText}`;
    if (b.circuitRemainingMs !== null || b.guardrail?.wouldTrigger) {
      return `${b.reasonText} · ${base}`;
    }
    return base;
  }
  if (b.capMetricLabel && b.capUsagePairText) {
    const lbl = compactMetricLabel(b.capMetricLabel, b.capUsagePairText);
    return b.capWindowLabel && b.capWindowLabel !== pill.windowLabel
      ? `${lbl} · ${b.capUsagePairText} · ${b.capWindowLabel}`
      : `${lbl} · ${b.capUsagePairText}`;
  }
  if (b.capUsagePairText) return b.capUsagePairText;
  if (b.hasStale5m) return `Stale · ${b.freshnessText}`;
  return b.reasonText;
}

export interface QuotaAuxViewRow {
  readonly key: string;
  readonly label: string;
  readonly subtitle?: string;
  readonly badge: string;
  readonly tone: QuotaTone;
  readonly meterPct?: number | null;
  readonly params: Readonly<Record<string, string>>;
}

export interface QuotaAuxViewSnapshot {
  readonly state: 'ready' | 'loading' | 'empty' | 'offline';
  readonly title: string;
  readonly badge?: string;
  readonly badgeTone?: QuotaTone;
  readonly kpi?: string;
  readonly kpiTone?: 'ok' | 'warn' | 'danger';
  readonly sub?: string;
  readonly rows?: readonly QuotaAuxViewRow[];
  readonly totalRows?: number;
  readonly emptyText?: string;
  readonly actionLabel: string;
}

function pillHeaderBadge(p: QuotaPillState): { readonly text: string; readonly tone: QuotaTone } | null {
  const pct = p.capProximityPct !== null && p.health !== 'blocked' ? formatCompactPct(p.capProximityPct) : null;
  if (p.severity === 'danger') {
    return {
      tone: 'danger',
      text: p.health === 'blocked' ? 'Blocked' : p.health === 'exhausted' ? 'Exhausted' : pct ? `${pct} · Critical` : 'Critical',
    };
  }
  if (p.severity === 'warn') return { tone: 'warn', text: pct ? `${pct} · High` : 'Low' };
  if (p.severity === 'stale') return { tone: 'neutral', text: 'Stale' };
  if (p.health === 'unmetered') return { tone: 'neutral', text: 'Unmetered' };
  if (pct !== null) return { tone: 'ok', text: pct };
  if (p.hasStale) return { tone: 'neutral', text: 'Stale' };
  return p.totalBuckets > 0 ? { tone: 'neutral', text: MISSING_VALUE } : null;
}

function bucketMeterPct(b: ProjectedBucket, p: QuotaPillState): number | null {
  if (b.isUnmetered) return null;
  const pd = usePluginDial(b, p) ? b.dial : null;
  return pd ? pd.proximityPct : b.capProximityPct ?? (b.remainingPct !== null && !b.windowExpired ? Math.max(0, 100 - b.remainingPct) : null);
}

const quotaEmptyText = (p: QuotaPillState): string =>
  p.dialMode === 'plugin' && p.dialSource
    ? `No active pools reported for ${p.dialSource}.`
    : 'No model quota pools configured yet.';

/** Projects a `QuotaSnapshot` into a `<= 5`-row auxiliary view aligned with `models.quota_pill`. */
export function buildQuotaAuxSnapshot(
  snap: QuotaSnapshot | null,
  opts?: { readonly offline?: boolean },
): QuotaAuxViewSnapshot {
  const off = !!opts?.offline, actionLabel = 'Open Quota';
  if (!snap) {
    return { state: off ? 'offline' : 'loading', title: 'Quota', emptyText: off ? 'Quota unavailable offline.' : 'Loading quota…', actionLabel };
  }
  const p = snap.pill, hb = pillHeaderBadge(p), t = p.tone;
  const rows: QuotaAuxViewRow[] = p.popoverBuckets.slice(0, 5).map((b) => {
    const s = popoverRowSubtitle(b, p);
    return {
      key: b.bucketKey, label: b.displayName, ...(s ? { subtitle: s } : {}),
      badge: statusBadgeLabel(b, p), tone: statusBadgeTone(b, p),
      meterPct: bucketMeterPct(b, p),
      params: b.scopeCategory === 'shared-slot' ? { tab: 'slots', focus: b.bucketKey } : { tab: 'slots' },
    };
  });
  return {
    state: rows.length ? 'ready' : 'empty',
    title: p.windowLabel ? `Quota · ${p.windowLabel}` : 'Quota',
    ...(hb ? { badge: hb.text, badgeTone: off && hb.tone === 'ok' ? 'neutral' : hb.tone } : off ? { badge: 'Offline', badgeTone: 'neutral' } : {}),
    kpi: p.headlineText || MISSING_VALUE,
    ...(t === 'ok' || t === 'warn' || t === 'danger' ? { kpiTone: t } : {}),
    ...(p.subheadlineText ? { sub: p.subheadlineText } : {}),
    rows, totalRows: p.totalBuckets, emptyText: quotaEmptyText(p), actionLabel,
  };
}

function createMarkerSvg(doc: Document, marker: QuotaMarker): SVGSVGElement | null {
  if (marker === 'none') return null;
  const svg = svgEl(doc, 'svg', { viewBox: '0 0 10 10', width: '9', height: '9', 'data-part': 'marker-glyph' });
  if (marker === 'ring') {
    svg.append(svgEl(doc, 'circle', { cx: '5', cy: '5', r: '3.25', fill: 'none', stroke: 'currentColor', 'stroke-width': '1.75' }));
  } else if (marker === 'triangle') {
    svg.append(svgEl(doc, 'path', { d: 'M5 1.3 9 8.5H1Z', fill: 'currentColor' }));
  } else if (marker === 'dot') {
    svg.append(svgEl(doc, 'circle', { cx: '5', cy: '5', r: '3.6', fill: 'currentColor' }));
  } else {
    svg.append(
      svgEl(doc, 'circle', { cx: '5', cy: '5', r: '3.5', fill: 'none', stroke: 'currentColor', 'stroke-width': '1.75' }),
      svgEl(doc, 'path', { d: 'M2.6 7.4 7.4 2.6', stroke: 'currentColor', 'stroke-width': '1.75', 'stroke-linecap': 'round' }),
    );
  }
  return svg;
}

export class ImpModelsQuotaPill extends ImpElement {
  static override readonly props: Readonly<Record<string, PropSpec>> = Object.freeze({
    refreshing: { kind: 'boolean' },
    disabled: { kind: 'boolean' },
    offline: { kind: 'boolean' },
  });

  declare refreshing: boolean;
  declare disabled: boolean;
  declare offline: boolean;

  #snapshot: QuotaSnapshot = evaluateQuotaRisk({});
  #trigger: HTMLButtonElement | null = null;
  #dialEl: SVGSVGElement | null = null;
  #dialArcEl: SVGPathElement | null = null;
  #dialPctEl: HTMLSpanElement | null = null;
  #dialPctNumEl: HTMLSpanElement | null = null;
  #dialPctSymEl: HTMLSpanElement | null = null;
  #listSig = '';
  #markerEl: HTMLSpanElement | null = null;
  #renderedMarker: QuotaMarker = 'none';
  #tooltip: ImpTooltip | null = null;
  #popover: ImpPopover | null = null;
  #titleEl: HTMLSpanElement | null = null;
  #headerBadge: ImpBadge | null = null;
  #headlineValueEl: HTMLSpanElement | null = null;
  #headlineSubEl: HTMLSpanElement | null = null;
  #refreshBtn: ImpButton | null = null;
  #staleRefreshBtn: ImpButton | null = null;
  #listEl: ImpList<ProjectedBucket> | null = null;
  #emptyEl: HTMLParagraphElement | null = null;
  #metaEl: HTMLSpanElement | null = null;
  #viewAllBtn: ImpButton | null = null;
  readonly #rowCache = new Map<string, { row: ImpRow; trail: HTMLSpanElement; badge: ImpBadge; meter: ImpMeter | null }>();

  get snapshot(): QuotaSnapshot {
    return this.#snapshot;
  }

  set snapshot(next: QuotaSnapshot) {
    this.#snapshot = next;
    if (this.isConnected) this.#render();
    this.bumpEpoch();
  }

  get popoverOpen(): boolean {
    return Boolean(this.#popover?.open);
  }

  set popoverOpen(next: boolean) {
    if (this.#popover) this.#popover.open = next;
  }

  get triggerElement(): HTMLButtonElement | null {
    return this.#trigger;
  }

  setData(input: QuotaDataInput, nowMs?: number): QuotaSnapshot {
    const snap = evaluateQuotaRisk(input, {
      ...(nowMs !== undefined ? { nowMs } : {}),
      previous: this.#snapshot.hysteresis,
    });
    this.snapshot = snap;
    return snap;
  }

  openPopover(): void {
    if (this.#popover && this.#trigger && !this.disabled) {
      this.#popover.placement = resolveAuxPlacement(this.#trigger);
      this.#popover.show(this.#trigger);
    }
  }

  closePopover(): void {
    this.#popover?.hide();
  }

  protected override setup(signal: AbortSignal): void {
    defineIcon();
    defineBadge();
    defineButton();
    defineList();
    defineMeter();
    defineRow();

    if (!this.#trigger) this.#buildDom();
    const trigger = this.#trigger!;
    const popover = this.#popover!;
    const tooltip = this.#tooltip!;

    popover.trigger = 'hover';
    popover.placement = resolveAuxPlacement(trigger);
    popover.anchor = trigger;
    tooltip.anchor = trigger;

    trigger.addEventListener(
      'click',
      () => this.#navigateToTarget(),
      { signal },
    );

    trigger.addEventListener(
      'keydown',
      (ev) => {
        if (this.disabled) return;
        if (!ev.ctrlKey && !ev.metaKey && !ev.altKey && !ev.shiftKey && ev.key === resolveAuxOpenKey(trigger)) {
          ev.preventDefault();
          ev.stopPropagation();
          this.openPopover();
          const first =
            popover.querySelector<HTMLElement>('[data-part="pool-row"]') ??
            popover.querySelector<HTMLElement>('[data-part="view-all"] button, [data-part="view-all"]');
          first?.focus();
        } else if (ev.key === 'Escape' && popover.open) {
          ev.preventDefault();
          ev.stopPropagation();
          this.closePopover();
          trigger.focus();
        }
      },
      { signal },
    );

    popover.addEventListener(
      'keydown',
      (ev) => {
        if (ev.key === 'Escape' && popover.open) {
          ev.preventDefault();
          ev.stopPropagation();
          this.closePopover();
          trigger.focus();
        }
      },
      { signal },
    );

    popover.addEventListener(
      'imp-open-change',
      (ev) => {
        if (ev.target !== popover) return;
        const isOpen = popover.open;
        if (isOpen) popover.placement = resolveAuxPlacement(trigger);
        trigger.setAttribute('aria-expanded', isOpen ? 'true' : 'false');
        tooltip.disabled = isOpen || this.disabled;
        this.toggleAttribute('data-open', isOpen);
        this.bumpEpoch();
      },
      { signal },
    );

    const requestRefresh = (ev?: Event): void => {
      ev?.stopPropagation();
      if (this.refreshing || this.disabled || this.offline) return;
      this.emit<QuotaRefreshDetail>('imp-quota-refresh', { source: 'pill' });
    };

    const stopClick = (ev: Event): void => ev.stopPropagation();
    this.#refreshBtn!.addEventListener('imp-action', requestRefresh, { signal });
    this.#refreshBtn!.addEventListener('click', stopClick, { signal });
    this.#staleRefreshBtn!.addEventListener('imp-action', requestRefresh, { signal });
    this.#staleRefreshBtn!.addEventListener('click', stopClick, { signal });

    this.#listEl!.addEventListener(
      'imp-activate',
      (ev) => {
        const bucket = (ev as CustomEvent<ListActivateDetail<ProjectedBucket>>).detail?.item;
        if (!bucket || this.disabled) return;
        this.closePopover();
        if (usePluginDial(bucket, this.#snapshot.pill) && bucket.dial) {
          const focusParams: Record<string, string> = { ...bucket.dial.targetParams, focus: bucket.bucketKey };
          const focusUrl = buildQuotaViewUrl(focusParams);
          this.emit<QuotaNavigateDetail>('imp-quota-navigate', {
            url: focusUrl,
            view: 'quota',
            params: Object.freeze(focusParams),
            pool: bucket.bucketKey,
          });
          return;
        }
        const params = Object.freeze(
          bucket.scopeCategory === 'shared-slot'
            ? { view: 'quota', tab: 'slots', focus: bucket.bucketKey }
            : { view: 'quota', tab: 'slots' },
        );
        const url = buildQuotaViewUrl(params);
        this.emit<QuotaNavigateDetail>('imp-quota-navigate', {
          url,
          view: 'quota',
          params,
          ...(bucket.scopeCategory === 'shared-slot' ? { pool: bucket.bucketKey } : {}),
        });
      },
      { signal },
    );

    this.#viewAllBtn!.addEventListener(
      'click',
      (ev) => {
        ev.stopPropagation();
        this.closePopover();
        this.emit<QuotaNavigateDetail>('imp-quota-navigate', {
          url: '?view=quota',
          view: 'quota',
          params: Object.freeze({ view: 'quota' }),
        });
      },
      { signal },
    );

    this.effect(() => {
      const busy = this.refreshing;
      const dis = this.disabled;
      const off = this.offline;
      trigger.disabled = dis;
      popover.disabled = dis;
      tooltip.disabled = dis || popover.open;
      if (this.#refreshBtn) {
        this.#refreshBtn.loading = busy;
        this.#refreshBtn.disabled = dis || off;
        const label = off ? 'Unavailable offline' : busy ? 'Refreshing quota…' : 'Refresh quota';
        this.#refreshBtn.setAttribute('aria-label', label);
        this.#refreshBtn.title = label;
      }
      if (this.#staleRefreshBtn) {
        this.#staleRefreshBtn.loading = busy;
        this.#staleRefreshBtn.disabled = dis || off;
        this.#staleRefreshBtn.title = off ? 'Unavailable offline' : '';
      }
      if (this.#listEl) this.#listEl.disabled = dis;
    });

    this.#render();
  }

  protected override teardown(): void {
    this.#listSig = '';
    this.#rowCache.clear();
  }

  protected override drivable(): DrivableSpec<JsonObject> {
    return {
      kind: 'quota-pill',
      label: () => this.#snapshot.pill.ariaLabel,
      state: () => ({
        health: this.#snapshot.pill.health,
        severity: this.#snapshot.pill.severity,
        tone: this.#snapshot.pill.tone,
        marker: this.#snapshot.pill.marker,
        dialMode: this.#snapshot.pill.dialMode,
        dialSource: this.#snapshot.pill.dialSource,
        gaugeFraction: this.#snapshot.pill.gaugeFraction,
        capProximityPct: this.#snapshot.pill.capProximityPct,
        governingBucket: this.#snapshot.pill.governingBucket?.bucketKey ?? null,
        metricLabel: this.#snapshot.pill.metricLabel,
        windowLabel: this.#snapshot.pill.windowLabel,
        targetPool: this.#snapshot.pill.targetPool,
        targetUrl: this.#snapshot.pill.targetUrl,
        headline: this.#snapshot.pill.headlineText,
        hasStale: this.#snapshot.pill.hasStale,
        open: this.popoverOpen,
        eligibleCount: this.#snapshot.pill.eligibleCount,
        totalBuckets: this.#snapshot.pill.totalBuckets,
        refreshing: this.refreshing,
      }),
      commands: [
        {
          id: 'quota.pill.open',
          title: 'Open quota view',
          description: 'Navigates to Quota focused on the active target pool/slot when present.',
          door: 'two-way',
          capabilities: ['ui.navigate'],
          run: () => this.#navigateToTarget(),
        },
        {
          id: 'quota.pill.popover',
          title: 'Toggle quota summary popover',
          description: 'Opens or closes the compact quota summary popover.',
          door: 'read',
          capabilities: ['ui.read'],
          argsSchema: {
            type: 'object',
            additionalProperties: false,
            properties: { open: { type: 'boolean' } },
          },
          run: (args) => {
            const want = typeof args['open'] === 'boolean' ? args['open'] : !this.popoverOpen;
            if (want) this.openPopover();
            else this.closePopover();
          },
        },
        {
          id: 'quota.pill.refresh',
          title: 'Refresh quota telemetry',
          description: 'Triggers a model catalog and quota telemetry refresh.',
          door: 'two-way',
          capabilities: ['plugin.action:models'],
          run: () => {
            if (this.offline) {
              throw Object.assign(new Error('Unavailable offline'), { code: 'E_OFFLINE_ONE_WAY' });
            }
            if (this.refreshing || this.disabled) return;
            this.emit<QuotaRefreshDetail>('imp-quota-refresh', { source: 'pill' });
          },
        },
      ],
    };
  }

  #buildDom(): void {
    const doc = this.ownerDocument;

    // Single trigger button: 32x32 thin arc ring + centered rounded % of tightest threshold + bottom-gap CVD marker.
    const trigger = doc.createElement('button');
    trigger.type = 'button';
    trigger.setAttribute('data-part', 'trigger');
    trigger.setAttribute('aria-haspopup', 'dialog');
    trigger.setAttribute('aria-expanded', 'false');

    const dial = svgEl(doc, 'svg', {
      viewBox: '0 0 32 32',
      width: '32',
      height: '32',
      fill: 'none',
      'aria-hidden': 'true',
      'data-part': 'dial',
    });
    const dialTrack = svgEl(doc, 'path', {
      d: DIAL_ARC_PATH,
      pathLength: '100',
      'stroke-width': '2',
      'stroke-linecap': 'round',
      'data-part': 'dial-track',
    });
    const dialArc = svgEl(doc, 'path', {
      d: DIAL_ARC_PATH,
      pathLength: '100',
      'stroke-width': '2.1',
      'stroke-linecap': 'round',
      'stroke-dasharray': '0 100',
      'data-part': 'dial-arc',
    });
    dialArc.setAttribute('hidden', '');
    dial.append(dialTrack, dialArc);

    const dialPct = doc.createElement('span');
    dialPct.setAttribute('data-part', 'dial-pct');
    dialPct.setAttribute('aria-hidden', 'true');
    const dialPctNum = doc.createElement('span');
    dialPctNum.setAttribute('data-part', 'dial-pct-num');
    dialPctNum.textContent = MISSING_VALUE;
    const dialPctSym = doc.createElement('span');
    dialPctSym.setAttribute('data-part', 'dial-pct-sym');
    dialPctSym.textContent = '';
    dialPctSym.hidden = true;
    dialPct.append(dialPctNum, dialPctSym);

    const dialStage = doc.createElement('span');
    dialStage.setAttribute('data-part', 'dial-stage');
    dialStage.setAttribute('aria-hidden', 'true');
    dialStage.append(dial, dialPct);

    const marker = doc.createElement('span');
    marker.setAttribute('data-part', 'marker');
    marker.setAttribute('aria-hidden', 'true');
    marker.hidden = true;

    trigger.append(dialStage, marker);

    const tooltip = doc.createElement('imp-tooltip') as ImpTooltip;
    tooltip.placement = 'bottom';

    const popover = doc.createElement('imp-popover') as ImpPopover;
    popover.placement = resolveAuxPlacement(this);
    popover.dataset['impAux'] = 'hover';
    popover.dataset['auxFor'] = 'quota';
    popover.setAttribute('role', 'dialog');
    popover.setAttribute('aria-label', 'Model quota summary');
    popover.setAttribute('data-part', 'popover');

    const head = doc.createElement('div');
    head.setAttribute('data-part', 'popover-header');
    head.dataset['aux'] = 'header';

    const titleWrap = doc.createElement('div');
    titleWrap.setAttribute('data-part', 'popover-title-wrap');
    titleWrap.dataset['aux'] = 'title-wrap';

    const title = doc.createElement('span');
    title.setAttribute('data-part', 'popover-title');
    title.dataset['aux'] = 'title';
    title.textContent = 'Quota';

    const badge = doc.createElement('imp-badge') as ImpBadge;
    badge.setAttribute('size', 'sm');
    badge.setAttribute('dot', '');
    badge.hidden = true;
    titleWrap.append(title, badge);

    const refreshBtn = doc.createElement('imp-button') as ImpButton;
    refreshBtn.variant = 'ghost';
    refreshBtn.size = 'sm';
    refreshBtn.iconOnly = true;
    refreshBtn.setAttribute('aria-label', 'Refresh quota');
    refreshBtn.setAttribute('data-part', 'refresh');
    const refreshIcon = doc.createElement('imp-icon');
    refreshIcon.setAttribute('name', 'refresh-cw');
    refreshIcon.setAttribute('size', 'sm');
    refreshBtn.append(refreshIcon);

    head.append(titleWrap, refreshBtn);

    const headline = doc.createElement('div');
    headline.setAttribute('data-part', 'popover-headline');
    headline.dataset['aux'] = 'summary';
    const headlineValue = doc.createElement('span');
    headlineValue.setAttribute('data-part', 'popover-headline-value');
    headlineValue.dataset['aux'] = 'kpi';
    const headlineSub = doc.createElement('span');
    headlineSub.setAttribute('data-part', 'popover-headline-sub');
    headlineSub.dataset['aux'] = 'sub';
    headline.append(headlineValue, headlineSub);

    const empty = doc.createElement('p');
    empty.setAttribute('data-part', 'popover-empty');
    empty.dataset['aux'] = 'empty';
    empty.hidden = true;

    const list = doc.createElement('imp-list') as ImpList<ProjectedBucket>;
    list.setAttribute('data-part', 'popover-list');
    list.dataset['aux'] = 'list';
    list.setAttribute('aria-label', 'Model quota pools');
    list.selection = 'none';
    list.estimateSize = 38;
    list.itemKey = (bucket) => bucket.bucketKey;
    list.renderItem = (bucket, _index, state) => {
      const curPill = this.#snapshot.pill;
      let entry = this.#rowCache.get(bucket.bucketKey);
      if (!entry) {
        const row = doc.createElement('imp-row') as ImpRow;
        row.setAttribute('data-list-managed', '');
        row.setAttribute('data-part', 'pool-row');
        row.dataset['bucketKey'] = bucket.bucketKey;
        row.interactive = true;

        const trail = doc.createElement('span');
        trail.setAttribute('data-slot', 'trailing');
        trail.setAttribute('data-part', 'pool-trailing');
        trail.dataset['aux'] = 'metric';

        const rowBadge = doc.createElement('imp-badge') as ImpBadge;
        rowBadge.setAttribute('size', 'sm');
        trail.append(rowBadge);
        row.append(trail);
        entry = { row, trail, badge: rowBadge, meter: null };
        this.#rowCache.set(bucket.bucketKey, entry);
      }
      const { row, trail, badge: rowBadge } = entry;
      const sub = popoverRowSubtitle(bucket, curPill);
      if (row.dataset['health'] !== bucket.health) row.dataset['health'] = bucket.health;
      if (row.title !== bucket.displayName) row.title = bucket.displayName;
      if (row.subtitle !== sub) row.subtitle = sub;
      if (row.disabled !== state.disabled) row.disabled = state.disabled;

      const rowTone = statusBadgeTone(bucket, curPill);
      const rowLabel = statusBadgeLabel(bucket, curPill);
      if (rowBadge.getAttribute('tone') !== rowTone) rowBadge.setAttribute('tone', rowTone);
      rowBadge.toggleAttribute('dot', rowTone === 'warn' || rowTone === 'danger');
      if (rowBadge.textContent !== rowLabel) rowBadge.textContent = rowLabel;

      const plugDial = usePluginDial(bucket, curPill) ? bucket.dial : null;
      const meterPct = bucketMeterPct(bucket, curPill);
      if (meterPct !== null) {
        let meter = entry.meter;
        if (!meter) {
          meter = doc.createElement('imp-meter') as ImpMeter;
          meter.min = 0;
          meter.max = 100;
          meter.setAttribute('data-part', 'pool-meter');
          trail.append(meter);
          entry.meter = meter;
        }
        const nextVal = Math.min(100, Math.max(0, meterPct));
        if (meter.value !== nextVal) meter.value = nextVal;
        if (plugDial !== null) {
          meter.tone = undefined;
          meter.warnAt = plugDial.warnPct;
          meter.dangerAt = plugDial.dangerPct;
        } else if (rowTone === 'danger' || rowTone === 'warn') {
          meter.warnAt = undefined;
          meter.dangerAt = undefined;
          meter.tone = rowTone;
        } else {
          meter.tone = undefined;
          meter.warnAt = DEFAULT_DIAL_WARN_PCT;
          meter.dangerAt = DEFAULT_DIAL_DANGER_PCT;
        }
        const mLabel = `${bucket.displayName} cap proximity`;
        if (meter.label !== mLabel) meter.label = mLabel;
      } else if (entry.meter) {
        entry.meter.remove();
        entry.meter = null;
      }

      return row;
    };

    const foot = doc.createElement('div');
    foot.setAttribute('data-part', 'popover-footer');
    foot.dataset['aux'] = 'footer';

    const meta = doc.createElement('span');
    meta.setAttribute('data-part', 'popover-meta');
    meta.dataset['aux'] = 'meta';
    meta.hidden = true;

    const staleRefresh = doc.createElement('imp-button') as ImpButton;
    staleRefresh.variant = 'ghost';
    staleRefresh.size = 'sm';
    staleRefresh.setAttribute('data-part', 'refresh-now');
    staleRefresh.hidden = true;
    const staleRefreshIcon = doc.createElement('imp-icon');
    staleRefreshIcon.setAttribute('name', 'refresh-cw');
    staleRefreshIcon.setAttribute('size', 'sm');
    const staleRefreshLabel = doc.createElement('span');
    staleRefreshLabel.textContent = 'Refresh now';
    staleRefresh.append(staleRefreshIcon, staleRefreshLabel);

    const viewAll = doc.createElement('imp-button') as ImpButton;
    viewAll.variant = 'ghost';
    viewAll.size = 'sm';
    viewAll.setAttribute('data-part', 'view-all');
    const viewLabel = doc.createElement('span');
    viewLabel.textContent = 'View all';
    const arrow = doc.createElement('imp-icon');
    arrow.setAttribute('name', 'arrow-right');
    arrow.setAttribute('size', 'sm');
    viewAll.append(viewLabel, arrow);
    foot.append(meta, staleRefresh, viewAll);

    popover.append(head, headline, empty, list, foot);
    this.replaceChildren(trigger, tooltip, popover);

    this.#trigger = trigger;
    this.#dialEl = dial;
    this.#dialArcEl = dialArc;
    this.#dialPctEl = dialPct;
    this.#dialPctNumEl = dialPctNum;
    this.#dialPctSymEl = dialPctSym;
    this.#markerEl = marker;
    this.#tooltip = tooltip;
    this.#popover = popover;
    this.#titleEl = title;
    this.#headerBadge = badge;
    this.#headlineValueEl = headlineValue;
    this.#headlineSubEl = headlineSub;
    this.#refreshBtn = refreshBtn;
    this.#staleRefreshBtn = staleRefresh;
    this.#emptyEl = empty;
    this.#listEl = list;
    this.#metaEl = meta;
    this.#viewAllBtn = viewAll;
  }

  #navigateToTarget(): void {
    if (this.disabled) return;
    // Single-action topbar dial contract: tapping the quota dial navigates strictly to `?view=quota`
    // without attaching `&focus=` or auto-opening a detail slide-over modal.
    this.closePopover();
    this.emit<QuotaNavigateDetail>('imp-quota-navigate', {
      url: '?view=quota',
      view: 'quota',
      params: Object.freeze({ view: 'quota' }),
    });
  }

  #render(): void {
    const doc = this.ownerDocument;
    const { pill } = this.#snapshot;
    const trigger = this.#trigger;
    if (!trigger) return;

    this.dataset['health'] = pill.health;
    this.dataset['severity'] = pill.severity;
    this.dataset['tone'] = pill.tone;
    this.dataset['marker'] = pill.marker;
    this.dataset['dialMode'] = pill.dialMode;
    if (pill.dialSource) this.dataset['dialSource'] = pill.dialSource;
    else delete this.dataset['dialSource'];
    if (pill.glyph) this.dataset['glyph'] = pill.glyph;
    else delete this.dataset['glyph'];
    if (pill.gaugeFraction !== null) this.dataset['gauge'] = String(pill.gaugeFraction);
    else delete this.dataset['gauge'];

    trigger.setAttribute('aria-label', pill.ariaLabel);
    if (this.#tooltip) this.#tooltip.text = pill.tooltip;

    // Update 32x32 dial arc + centered rounded % (distinguishes verified 0% ok from null `—` neutral).
    const dial = this.#dialEl;
    const dialArc = this.#dialArcEl;
    const dialPct = this.#dialPctEl;
    const dialPctNum = this.#dialPctNumEl;
    const dialPctSym = this.#dialPctSymEl;
    if (dial && dialArc && dialPct && dialPctNum && dialPctSym) {
      if (pill.gaugeFraction === null) {
        dial.removeAttribute('data-gauge');
        dial.removeAttribute('data-fill-pct');
        dialArc.setAttribute('hidden', '');
        dialArc.style.display = 'none';
        dialArc.setAttribute('stroke-dasharray', '0 100');
        dialPct.removeAttribute('data-wide');
        dialPct.setAttribute('data-empty', '');
        dialPctNum.textContent = MISSING_VALUE;
        dialPctSym.textContent = '';
        dialPctSym.hidden = true;
      } else {
        const clamped = Math.min(1, Math.max(0, pill.gaugeFraction));
        const rawPct =
          pill.capProximityPct !== null && Number.isFinite(pill.capProximityPct)
            ? Math.max(0, pill.capProximityPct)
            : clamped * 100;
        const fillPct = rawPct > 0 ? Math.max(0.1, Math.round(clamped * 1000) / 10) : Math.round(clamped * 1000) / 10;
        const numStr = formatDialPctNumber(rawPct, pill.health === 'blocked') ?? MISSING_VALUE;
        dial.setAttribute('data-gauge', String(clamped));
        dial.setAttribute('data-fill-pct', String(fillPct));
        if (fillPct > 0) {
          dialArc.removeAttribute('hidden');
          dialArc.style.display = '';
          dialArc.setAttribute('stroke-dasharray', `${fillPct} 100`);
        } else {
          dialArc.setAttribute('hidden', '');
          dialArc.style.display = 'none';
          dialArc.setAttribute('stroke-dasharray', '0 100');
        }
        dialPct.removeAttribute('data-empty');
        dialPct.toggleAttribute('data-wide', numStr.length >= 3);
        dialPctNum.textContent = numStr;
        dialPctSym.textContent = '%';
        dialPctSym.hidden = false;
      }
    }

    if (this.#titleEl) {
      this.#titleEl.textContent = pill.windowLabel ? `Quota · ${pill.windowLabel}` : 'Quota';
    }
    if (this.#headlineValueEl) {
      this.#headlineValueEl.textContent = pill.headlineText;
      this.#headlineValueEl.title = pill.headlineText;
      this.#headlineValueEl.dataset['tone'] = pill.tone;
    }
    if (this.#headlineSubEl) {
      this.#headlineSubEl.textContent = pill.subheadlineText;
      this.#headlineSubEl.title = pill.subheadlineText;
    }

    const markerEl = this.#markerEl!;
    if (pill.marker === 'none') {
      markerEl.hidden = true;
      if (this.#renderedMarker !== 'none') {
        markerEl.replaceChildren();
        this.#renderedMarker = 'none';
      }
    } else {
      markerEl.hidden = false;
      if (this.#renderedMarker !== pill.marker) {
        const g = createMarkerSvg(doc, pill.marker);
        markerEl.replaceChildren(...(g ? [g] : []));
        this.#renderedMarker = pill.marker;
      }
    }

    const badge = this.#headerBadge!;
    const hb = pillHeaderBadge(pill);
    if (hb) {
      badge.hidden = false;
      badge.setAttribute('tone', hb.tone);
      badge.textContent = hb.text;
    } else {
      badge.hidden = true;
    }

    if (this.#staleRefreshBtn) {
      this.#staleRefreshBtn.hidden = !(pill.hasStale || pill.health === 'stale');
    }

    if (this.#metaEl) {
      const shown = pill.popoverBuckets.length;
      const showMeta = shown > 0 && pill.totalBuckets > shown;
      this.#metaEl.hidden = !showMeta;
      const text = showMeta ? `${shown} of ${pill.totalBuckets}` : '';
      if (this.#metaEl.textContent !== text) this.#metaEl.textContent = text;
    }

    const list = this.#listEl!;
    const empty = this.#emptyEl!;
    if (pill.popoverBuckets.length === 0) {
      if (this.#listSig !== '') {
        this.#listSig = '';
        this.#rowCache.clear();
        list.items = [];
      }
      list.hidden = true;
      empty.hidden = false;
      empty.textContent = quotaEmptyText(pill);
      return;
    }

    empty.hidden = true;
    list.hidden = false;
    const nextSig = JSON.stringify(
      pill.popoverBuckets.map((b) => {
        const pd = usePluginDial(b, pill) ? b.dial : null;
        return [
          b.bucketKey, b.displayName, b.health, b.constraints.map((c) => c.kind).join('+'), b.poolKind,
          popoverRowSubtitle(b, pill),
          statusBadgeTone(b, pill),
          statusBadgeLabel(b, pill),
          bucketMeterPct(b, pill),
          pd ? [pd.source, pd.warnPct, pd.dangerPct, pd.targetUrl, pd.targetParams, pd.targetPool] : null,
        ];
      }),
    );
    if (nextSig === this.#listSig) return;
    this.#listSig = nextSig;
    const keep = new Set(pill.popoverBuckets.map((b) => b.bucketKey));
    for (const k of this.#rowCache.keys()) {
      if (!keep.has(k)) this.#rowCache.delete(k);
    }
    list.items = pill.popoverBuckets;
  }
}

export function defineModelsQuotaPill(): typeof ImpModelsQuotaPill {
  return defineComponent(IMP_MODELS_QUOTA_PILL_TAG, ImpModelsQuotaPill);
}

defineModelsQuotaPill();
