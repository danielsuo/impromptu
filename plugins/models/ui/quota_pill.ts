// Topbar 36x36px gauge-icon quota pill + compact risk-sorted <imp-popover> summary (todo/WORKBENCH.md §4.1).

import type { DrivableSpec, JsonObject } from '@imp/core/drivable';
import { type ImpBadge, defineBadge } from '@imp/components/badge';
import { type ImpButton, defineButton } from '@imp/components/button';
import { ImpElement, type PropSpec, defineComponent, svgEl } from '@imp/components/element';
import { defineIcon } from '@imp/components/icon';
import { type ImpList, type ListActivateDetail, defineList } from '@imp/components/list';
import { type ImpMeter, defineMeter } from '@imp/components/meter';
import { type ImpRow, defineRow } from '@imp/components/row';
import '@imp/components/popover';
import '@imp/components/tooltip';
import type { ImpPopover } from '@imp/components/popover';
import type { ImpTooltip } from '@imp/components/tooltip';
import {
  MISSING_VALUE,
} from '@imp/core/format';
import { MOTION_EASING, tierDurationMs } from '@imp/core/motion';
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

const DIAL_CX = 10;
const DIAL_CY = 10;
const DIAL_R = 7.2;
const DIAL_NEEDLE_R = 4.6;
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

function popoverRowSubtitle(b: ProjectedBucket, pill: QuotaPillState): string {
  if (usePluginDial(b, pill)) {
    const d = b.dial!;
    if (d.state === 'stale') return d.summaryText.replace(`${MISSING_VALUE} · `, '');
    if (d.state === 'unknown') return 'No usage reported';
    const parts: string[] = [];
    if (d.label) parts.push(d.label);
    if (d.usagePairText) parts.push(d.usagePairText);
    else if (d.state === 'blocked') parts.push(d.summaryText);
    if (d.window) parts.push(d.window);
    return parts.join(' · ') || d.summaryText;
  }
  if (b.regime === 'windowed_pool' && b.capProximityPct !== null) {
    const parts: string[] = [];
    if (b.capUsagePairText) parts.push(b.capUsagePairText);
    if (b.resetInMs !== null) parts.push(`resets ${formatShortDuration(b.resetInMs)}`);
    else if (b.window) parts.push(b.window);
    return parts.join(' · ') || b.reasonText;
  }
  if (b.maxMetric5m !== null) {
    const m = b.maxMetric5m;
    const base =
      m.state === 'blocked'
        ? `${m.label} · ${m.levelText}`
        : m.rawPairText
          ? `${m.label} · ${m.rawPairText}`
          : `${m.label} · ${m.levelText}`;
    if (b.circuitRemainingMs !== null || b.guardrail?.wouldTrigger) {
      return `${b.reasonText} · ${base}`;
    }
    return base;
  }
  if (b.capUsagePairText) return b.capUsagePairText;
  if (b.hasStale5m) return `Stale · ${b.freshnessText}`;
  return b.reasonText;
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
  });

  declare refreshing: boolean;
  declare disabled: boolean;

  #snapshot: QuotaSnapshot = evaluateQuotaRisk({});
  #trigger: HTMLButtonElement | null = null;
  #dialEl: SVGSVGElement | null = null;
  #dialArcEl: SVGPathElement | null = null;
  #dialNeedleLayer: SVGSVGElement | null = null;
  #dialNeedleEl: SVGLineElement | null = null;
  #dialHubEl: SVGCircleElement | null = null;
  #dialDeg: number | null = null;
  #dialAnim: Animation | null = null;
  #listSig = '';
  #dialEmptyEl: SVGLineElement | null = null;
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
  #viewAllBtn: ImpButton | null = null;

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
    if (this.#popover && this.#trigger && !this.disabled) this.#popover.show(this.#trigger);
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
        if (ev.key === 'ArrowDown') {
          ev.preventDefault();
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
      () => {
        const isOpen = popover.open;
        trigger.setAttribute('aria-expanded', isOpen ? 'true' : 'false');
        tooltip.disabled = isOpen || this.disabled;
        this.toggleAttribute('data-open', isOpen);
        this.bumpEpoch();
      },
      { signal },
    );

    const requestRefresh = (ev?: Event): void => {
      ev?.stopPropagation();
      if (this.refreshing || this.disabled) return;
      this.emit<QuotaRefreshDetail>('imp-quota-refresh', { source: 'pill' });
    };

    this.#refreshBtn!.addEventListener('click', requestRefresh, { signal });
    this.#staleRefreshBtn!.addEventListener('click', requestRefresh, { signal });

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
        const tab = bucket.poolKind === 'slot' ? 'slots' : 'models';
        const params = Object.freeze({ view: 'quota', tab, focus: bucket.bucketKey });
        const url = buildQuotaViewUrl(params);
        this.emit<QuotaNavigateDetail>('imp-quota-navigate', { url, view: 'quota', params, pool: bucket.bucketKey });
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
      trigger.disabled = dis;
      popover.disabled = dis;
      tooltip.disabled = dis || popover.open;
      if (this.#refreshBtn) {
        this.#refreshBtn.loading = busy;
        this.#refreshBtn.disabled = dis;
      }
      if (this.#staleRefreshBtn) {
        this.#staleRefreshBtn.loading = busy;
        this.#staleRefreshBtn.disabled = dis;
      }
      if (this.#listEl) this.#listEl.disabled = dis;
    });

    this.#render();
  }

  protected override teardown(): void {
    this.#dialAnim?.cancel();
    this.#dialAnim = null;
    this.#dialDeg = null;
    this.#listSig = '';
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
            if (this.refreshing || this.disabled) return;
            this.emit<QuotaRefreshDetail>('imp-quota-refresh', { source: 'pill' });
          },
        },
      ],
    };
  }

  #buildDom(): void {
    const doc = this.ownerDocument;

    // Single 36x36px icon-only button: 20x20 cap-proximity dial + non-color CVD marker (zero visible text).
    const trigger = doc.createElement('button');
    trigger.type = 'button';
    trigger.setAttribute('data-part', 'trigger');
    trigger.setAttribute('aria-haspopup', 'dialog');
    trigger.setAttribute('aria-expanded', 'false');

    const dial = svgEl(doc, 'svg', {
      viewBox: '0 0 20 20',
      width: '20',
      height: '20',
      fill: 'none',
      'aria-hidden': 'true',
      'data-part': 'dial',
    });
    const dialTrack = svgEl(doc, 'path', {
      d: DIAL_ARC_PATH,
      pathLength: '100',
      'stroke-width': '2.1',
      'stroke-linecap': 'round',
      'data-part': 'dial-track',
    });
    const dialArc = svgEl(doc, 'path', {
      d: DIAL_ARC_PATH,
      pathLength: '100',
      'stroke-width': '2.2',
      'stroke-linecap': 'round',
      'stroke-dasharray': '0 100',
      'data-part': 'dial-arc',
    });
    dialArc.setAttribute('hidden', '');
    const [nx0, ny0] = dialPoint(DIAL_NEEDLE_R, DIAL_START_DEG);
    const dialNeedle = svgEl(doc, 'line', {
      x1: String(DIAL_CX),
      y1: String(DIAL_CY),
      x2: String(nx0),
      y2: String(ny0),
      'stroke-width': '1.6',
      'stroke-linecap': 'round',
      'data-part': 'dial-needle',
    });
    dialNeedle.setAttribute('hidden', '');
    const dialHub = svgEl(doc, 'circle', {
      cx: String(DIAL_CX),
      cy: String(DIAL_CY),
      r: '1.3',
      'data-part': 'dial-hub',
    });
    dialHub.setAttribute('hidden', '');
    const dialEmpty = svgEl(doc, 'line', {
      x1: '8.3',
      y1: '10',
      x2: '11.7',
      y2: '10',
      'stroke-width': '1.5',
      'stroke-linecap': 'round',
      'data-part': 'dial-empty',
    });
    dial.append(dialTrack, dialArc, dialEmpty);

    // Outer SVG layer for 120Hz GPU-composited needle rotation around (DIAL_CX=10, DIAL_CY=10),
    // capped by a static hub layer so original track -> arc -> needle -> hub z-order is preserved.
    const dialNeedleLayer = svgEl(doc, 'svg', {
      viewBox: '0 0 20 20',
      width: '20',
      height: '20',
      fill: 'none',
      'aria-hidden': 'true',
      'data-part': 'dial-needle-layer',
    });
    dialNeedleLayer.append(dialNeedle);
    const dialHubLayer = svgEl(doc, 'svg', {
      viewBox: '0 0 20 20',
      width: '20',
      height: '20',
      fill: 'none',
      'aria-hidden': 'true',
      'data-part': 'dial-hub-layer',
    });
    dialHubLayer.append(dialHub);

    const dialStage = doc.createElement('span');
    dialStage.setAttribute('data-part', 'dial-stage');
    dialStage.setAttribute('aria-hidden', 'true');
    dialStage.append(dial, dialNeedleLayer, dialHubLayer);

    const marker = doc.createElement('span');
    marker.setAttribute('data-part', 'marker');
    marker.setAttribute('aria-hidden', 'true');
    marker.hidden = true;

    trigger.append(dialStage, marker);

    const tooltip = doc.createElement('imp-tooltip') as ImpTooltip;
    tooltip.placement = 'bottom';

    const popover = doc.createElement('imp-popover') as ImpPopover;
    popover.placement = 'bottom-end';
    popover.setAttribute('role', 'dialog');
    popover.setAttribute('aria-label', 'Model quota summary');
    popover.setAttribute('data-part', 'popover');

    const head = doc.createElement('div');
    head.setAttribute('data-part', 'popover-header');

    const titleWrap = doc.createElement('div');
    titleWrap.setAttribute('data-part', 'popover-title-wrap');

    const title = doc.createElement('span');
    title.setAttribute('data-part', 'popover-title');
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
    const headlineValue = doc.createElement('span');
    headlineValue.setAttribute('data-part', 'popover-headline-value');
    const headlineSub = doc.createElement('span');
    headlineSub.setAttribute('data-part', 'popover-headline-sub');
    headline.append(headlineValue, headlineSub);

    const empty = doc.createElement('p');
    empty.setAttribute('data-part', 'popover-empty');
    empty.hidden = true;

    const list = doc.createElement('imp-list') as ImpList<ProjectedBucket>;
    list.setAttribute('data-part', 'popover-list');
    list.setAttribute('aria-label', 'Model quota pools');
    list.selection = 'none';
    list.estimateSize = 56;
    list.itemKey = (bucket) => bucket.bucketKey;
    list.renderItem = (bucket, _index, state) => {
      const curPill = this.#snapshot.pill;
      const row = doc.createElement('imp-row') as ImpRow;
      row.setAttribute('data-list-managed', '');
      row.setAttribute('data-part', 'pool-row');
      row.dataset['bucketKey'] = bucket.bucketKey;
      row.dataset['health'] = bucket.health;
      row.title = bucket.displayName;
      row.subtitle = popoverRowSubtitle(bucket, curPill);
      row.interactive = true;
      row.disabled = state.disabled;

      const trail = doc.createElement('span');
      trail.setAttribute('data-slot', 'trailing');
      trail.setAttribute('data-part', 'pool-trailing');

      const rowTone = statusBadgeTone(bucket, curPill);
      const rowBadge = doc.createElement('imp-badge') as ImpBadge;
      rowBadge.setAttribute('size', 'sm');
      rowBadge.setAttribute('tone', rowTone);
      if (rowTone === 'warn' || rowTone === 'danger') rowBadge.setAttribute('dot', '');
      rowBadge.textContent = statusBadgeLabel(bucket, curPill);
      trail.append(rowBadge);

      const plugDial = usePluginDial(bucket, curPill) ? bucket.dial : null;
      const meterPct =
        plugDial !== null ? plugDial.proximityPct
        : bucket.capProximityPct !== null ? bucket.capProximityPct
        : bucket.remainingPct !== null && !bucket.windowExpired ? Math.max(0, 100 - bucket.remainingPct)
        : null;
      if (meterPct !== null && bucket.regime !== 'unmetered') {
        const meter = doc.createElement('imp-meter') as ImpMeter;
        meter.min = 0;
        meter.max = 100;
        meter.value = Math.min(100, Math.max(0, meterPct));
        if (plugDial !== null) {
          meter.warnAt = plugDial.warnPct;
          meter.dangerAt = plugDial.dangerPct;
        } else if (rowTone === 'danger' || rowTone === 'warn') {
          meter.tone = rowTone;
        } else {
          meter.warnAt = DEFAULT_DIAL_WARN_PCT;
          meter.dangerAt = DEFAULT_DIAL_DANGER_PCT;
        }
        meter.label = `${bucket.displayName} cap proximity`;
        meter.setAttribute('data-part', 'pool-meter');
        trail.append(meter);
      }

      row.append(trail);
      return row;
    };

    const foot = doc.createElement('div');
    foot.setAttribute('data-part', 'popover-footer');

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
    foot.append(staleRefresh, viewAll);

    popover.append(head, headline, empty, list, foot);
    this.replaceChildren(trigger, tooltip, popover);

    this.#trigger = trigger;
    this.#dialEl = dial;
    this.#dialArcEl = dialArc;
    this.#dialNeedleLayer = dialNeedleLayer;
    this.#dialNeedleEl = dialNeedle;
    this.#dialHubEl = dialHub;
    this.#dialEmptyEl = dialEmpty;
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

    // Update 20x20 trailing-5m dial arc + needle (distinguishes verified 0% green from null `—` neutral).
    const dial = this.#dialEl;
    const dialArc = this.#dialArcEl;
    const dialNeedle = this.#dialNeedleEl;
    const dialHub = this.#dialHubEl;
    const dialEmpty = this.#dialEmptyEl;
    if (dial && dialArc && dialNeedle && dialHub && dialEmpty) {
      if (pill.gaugeFraction === null) {
        this.#dialAnim?.cancel();
        this.#dialAnim = null;
        this.#dialDeg = null;
        dial.removeAttribute('data-gauge');
        dial.removeAttribute('data-fill-pct');
        dialArc.setAttribute('hidden', '');
        dialArc.style.display = 'none';
        dialArc.setAttribute('stroke-dasharray', '0 100');
        dialNeedle.setAttribute('hidden', '');
        dialNeedle.style.display = 'none';
        dialHub.setAttribute('hidden', '');
        dialHub.style.display = 'none';
        dialEmpty.removeAttribute('hidden');
        dialEmpty.style.display = '';
      } else {
        const clamped = Math.min(1, Math.max(0, pill.gaugeFraction));
        const fillPct = Math.round(clamped * 1000) / 10;
        const deg = DIAL_START_DEG + clamped * DIAL_SWEEP_DEG;
        const [nx, ny] = dialPoint(DIAL_NEEDLE_R, deg);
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
        dialNeedle.setAttribute('x2', String(nx));
        dialNeedle.setAttribute('y2', String(ny));
        dialNeedle.removeAttribute('hidden');
        dialNeedle.style.display = '';
        const prevDeg = this.#dialDeg;
        this.#dialDeg = deg;
        const layer = this.#dialNeedleLayer;
        if (prevDeg !== null && layer?.isConnected && typeof layer.animate === 'function') {
          let fromDeg = prevDeg;
          if (this.#dialAnim?.playState === 'running') {
            const m = this.ownerDocument.defaultView?.getComputedStyle(layer).transform.match(/^matrix\(([^,]+),([^,]+)/);
            if (m) {
              const offset = (Math.atan2(Number(m[2]), Number(m[1])) * 180) / Math.PI;
              if (Number.isFinite(offset)) fromDeg = prevDeg + offset;
            }
          }
          const delta = Math.round((fromDeg - deg) * 100) / 100;
          const duration = tierDurationMs('normal', this);
          this.#dialAnim?.cancel();
          this.#dialAnim = duration > 0 && Math.abs(delta) >= 0.5
            ? layer.animate(
                [{ transform: `rotate(${delta}deg)` }, { transform: 'rotate(0deg)' }],
                { duration, easing: MOTION_EASING.standard, fill: 'none' },
              )
            : null;
        }
        dialHub.removeAttribute('hidden');
        dialHub.style.display = '';
        dialEmpty.setAttribute('hidden', '');
        dialEmpty.style.display = 'none';
      }
    }

    if (this.#titleEl) {
      this.#titleEl.textContent = pill.windowLabel ? `Quota · ${pill.windowLabel}` : 'Quota';
    }
    if (this.#headlineValueEl) this.#headlineValueEl.textContent = pill.headlineText;
    if (this.#headlineSubEl) this.#headlineSubEl.textContent = pill.subheadlineText;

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
    const winPctText =
      pill.capProximityPct !== null && pill.health !== 'blocked'
        ? formatCompactPct(pill.capProximityPct)
        : null;
    if (pill.severity === 'danger') {
      badge.hidden = false;
      badge.setAttribute('tone', 'danger');
      badge.textContent =
        pill.health === 'blocked' ? 'Blocked'
        : pill.health === 'exhausted' ? 'Exhausted'
        : winPctText ? `${winPctText} · Critical`
        : 'Critical';
    } else if (pill.severity === 'warn') {
      badge.hidden = false;
      badge.setAttribute('tone', 'warn');
      badge.textContent = winPctText ? `${winPctText} · High` : 'Low';
    } else if (pill.severity === 'stale') {
      badge.hidden = false;
      badge.setAttribute('tone', 'neutral');
      badge.textContent = 'Stale';
    } else if (pill.health === 'unmetered') {
      badge.hidden = false;
      badge.setAttribute('tone', 'neutral');
      badge.textContent = 'Unmetered';
    } else if (winPctText !== null) {
      badge.hidden = false;
      badge.setAttribute('tone', 'ok');
      badge.textContent = winPctText;
    } else if (pill.hasStale) {
      badge.hidden = false;
      badge.setAttribute('tone', 'neutral');
      badge.textContent = 'Stale';
    } else if (pill.totalBuckets > 0) {
      badge.hidden = false;
      badge.setAttribute('tone', 'neutral');
      badge.textContent = MISSING_VALUE;
    } else {
      badge.hidden = true;
    }

    if (this.#staleRefreshBtn) {
      this.#staleRefreshBtn.hidden = !(pill.hasStale || pill.health === 'stale');
    }

    const list = this.#listEl!;
    const empty = this.#emptyEl!;
    if (pill.popoverBuckets.length === 0) {
      if (this.#listSig !== '') {
        this.#listSig = '';
        list.items = [];
      }
      list.hidden = true;
      empty.hidden = false;
      empty.textContent =
        pill.dialMode === 'plugin' && pill.dialSource
          ? `No active pools reported for ${pill.dialSource}.`
          : 'No model quota pools configured yet.';
      return;
    }

    empty.hidden = true;
    list.hidden = false;
    const nextSig = JSON.stringify(
      pill.popoverBuckets.map((b) => {
        const pd = usePluginDial(b, pill) ? b.dial : null;
        const meterPct =
          pd !== null ? pd.proximityPct
          : b.capProximityPct !== null ? b.capProximityPct
          : b.remainingPct !== null && !b.windowExpired ? Math.max(0, 100 - b.remainingPct)
          : null;
        return [
          b.bucketKey, b.displayName, b.health, b.regime, b.poolKind,
          popoverRowSubtitle(b, pill),
          statusBadgeTone(b, pill),
          statusBadgeLabel(b, pill),
          b.regime !== 'unmetered' ? meterPct : null,
          pd ? [pd.source, pd.warnPct, pd.dangerPct, pd.targetUrl, pd.targetParams, pd.targetPool] : null,
        ];
      }),
    );
    if (nextSig === this.#listSig) return;
    this.#listSig = nextSig;
    const active = this.ownerDocument.activeElement;
    const focusedKey =
      active instanceof HTMLElement && list.contains(active)
        ? (active.closest<HTMLElement>('[data-bucket-key]')?.dataset['bucketKey'] ?? null)
        : null;
    list.items = [];
    list.items = pill.popoverBuckets;
    if (focusedKey) {
      const nextRow = list.querySelector<HTMLElement>(`imp-row[data-bucket-key="${CSS.escape(focusedKey)}"]`);
      nextRow?.focus({ preventScroll: true });
    }
  }
}

export function defineModelsQuotaPill(): typeof ImpModelsQuotaPill {
  return defineComponent(IMP_MODELS_QUOTA_PILL_TAG, ImpModelsQuotaPill);
}

defineModelsQuotaPill();
