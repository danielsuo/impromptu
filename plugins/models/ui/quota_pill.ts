// Topbar/rail quota dial pill with centered tightest threshold % + compact risk-sorted <imp-popover> summary.

import type { DrivableSpec, JsonObject } from '@imp/core/drivable';
import { type ImpBadge, defineBadge } from '@imp/components/badge';
import { type ImpButton, defineButton } from '@imp/components/button';
import { type DialStageHandle, createDialStage, formatDialPctNumber, syncDialStage } from '@imp/components/dial_helpers';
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

export { formatDialPctNumber };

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

const OFFLINE_MSG = 'Unavailable offline';

function pluginDial(b: ProjectedBucket, pill: QuotaPillState): ProjectedBucket['dial'] {
  return (
    pill.dialMode === 'plugin' &&
    b.dial !== null &&
    pill.dialSource !== null &&
    b.dial.source.toLowerCase() === pill.dialSource.toLowerCase()
  ) ? b.dial : null;
}

function statusBadge(b: ProjectedBucket, pill: QuotaPillState): readonly [string, QuotaTone] {
  const d = pluginDial(b, pill);
  if (d) {
    if (d.state === 'blocked' || b.circuitRemainingMs !== null || (b.health === 'blocked' && d.isFresh)) {
      return ['Blocked', 'danger'];
    }
    if (d.proximityPct !== null) return [d.pctText, d.tone];
    return d.state === 'stale' ? ['Stale', 'warn'] : [MISSING_VALUE, 'neutral'];
  }
  const h = b.health, cp = b.capProximityPct;
  if (h === 'blocked' || b.maxMetric5m?.state === 'blocked') return ['Blocked', 'danger'];
  if (h === 'exhausted') return ['Exhausted', 'danger'];
  if (cp !== null) {
    const tone: QuotaTone = b.severity === 'danger' || cp >= DEFAULT_DIAL_DANGER_PCT
      ? 'danger'
      : b.severity === 'warn' || cp >= DEFAULT_DIAL_WARN_PCT ? 'warn' : 'ok';
    return [formatCompactPct(cp), tone];
  }
  if (h === 'danger') return ['Critical', 'danger'];
  if (h === 'warn') return ['Low', 'warn'];
  if (h === 'stale') return [b.windowExpired ? 'Reset passed' : 'Stale', 'warn'];
  return [h === 'unmetered' ? 'Unmetered' : MISSING_VALUE, 'neutral'];
}

function compactMetricLabel(label: string, pair: string | null | undefined): string {
  if (!pair) return label;
  const sp = label.lastIndexOf(' ');
  if (sp <= 0) return label;
  return pair.endsWith(label.slice(sp)) ? label.slice(0, sp) : label;
}

function popoverRowSubtitle(b: ProjectedBucket, pill: QuotaPillState): string {
  const d = pluginDial(b, pill);
  if (d) {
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
      m.state !== 'blocked' && m.rawPairText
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

function pillHeaderBadge(p: QuotaPillState): readonly [string, QuotaTone] | null {
  const pct = p.capProximityPct !== null && p.health !== 'blocked' ? formatCompactPct(p.capProximityPct) : null;
  if (p.severity === 'danger') {
    return [
      p.health === 'blocked' ? 'Blocked' : p.health === 'exhausted' ? 'Exhausted' : pct ? `${pct} · Critical` : 'Critical',
      'danger',
    ];
  }
  if (p.severity === 'warn') return [pct ? `${pct} · High` : 'Low', 'warn'];
  if (p.severity === 'stale') return ['Stale', 'neutral'];
  if (p.health === 'unmetered') return ['Unmetered', 'neutral'];
  if (pct !== null) return [pct, 'ok'];
  if (p.hasStale) return ['Stale', 'neutral'];
  return p.totalBuckets > 0 ? [MISSING_VALUE, 'neutral'] : null;
}

function bucketMeterPct(b: ProjectedBucket, p: QuotaPillState): number | null {
  if (b.isUnmetered) return null;
  const pd = pluginDial(b, p);
  return pd ? pd.proximityPct : b.capProximityPct ?? (b.remainingPct !== null && !b.windowExpired ? Math.max(0, 100 - b.remainingPct) : null);
}

const quotaTitle = (p: QuotaPillState): string => (p.windowLabel ? `Quota · ${p.windowLabel}` : 'Quota');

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
    const s = popoverRowSubtitle(b, p), [badge, tone] = statusBadge(b, p);
    return {
      key: b.bucketKey, label: b.displayName, ...(s ? { subtitle: s } : {}),
      badge, tone,
      meterPct: bucketMeterPct(b, p),
      params: b.scopeCategory === 'shared-slot' ? { tab: 'slots', focus: b.bucketKey } : { tab: 'slots' },
    };
  });
  return {
    state: rows.length ? 'ready' : 'empty',
    title: quotaTitle(p),
    ...(hb ? { badge: hb[0], badgeTone: off && hb[1] === 'ok' ? 'neutral' : hb[1] } : off ? { badge: 'Offline', badgeTone: 'neutral' } : {}),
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
  #dialStage: DialStageHandle | null = null;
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

    const onEsc = (ev: KeyboardEvent): void => {
      if (ev.key === 'Escape' && popover.open) {
        ev.preventDefault();
        ev.stopPropagation();
        this.closePopover();
        trigger.focus();
      }
    };

    trigger.addEventListener(
      'keydown',
      (ev) => {
        if (this.disabled) return;
        if (!ev.ctrlKey && !ev.metaKey && !ev.altKey && !ev.shiftKey && ev.key === resolveAuxOpenKey(trigger)) {
          ev.preventDefault();
          ev.stopPropagation();
          this.openPopover();
          (popover.querySelector<HTMLElement>('[data-part="pool-row"]')
            ?? popover.querySelector<HTMLElement>('[data-part="view-all"] button, [data-part="view-all"]'))?.focus();
        } else {
          onEsc(ev);
        }
      },
      { signal },
    );

    popover.addEventListener('keydown', onEsc, { signal });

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
        const pd = pluginDial(bucket, this.#snapshot.pill);
        const focus = pd !== null || bucket.scopeCategory === 'shared-slot';
        const params: Readonly<Record<string, string>> = Object.freeze({
          ...(pd ? pd.targetParams : { view: 'quota', tab: 'slots' }),
          ...(focus ? { focus: bucket.bucketKey } : {}),
        });
        this.emit<QuotaNavigateDetail>('imp-quota-navigate', {
          url: buildQuotaViewUrl(params),
          view: 'quota',
          params,
          ...(focus ? { pool: bucket.bucketKey } : {}),
        });
      },
      { signal },
    );

    this.#viewAllBtn!.addEventListener('click', (ev) => { ev.stopPropagation(); this.#navigateToTarget(); }, { signal });

    this.effect(() => {
      const busy = this.refreshing;
      const dis = this.disabled;
      const off = this.offline;
      trigger.disabled = dis;
      popover.disabled = dis;
      tooltip.disabled = dis || popover.open;
      const rb = this.#refreshBtn!, srb = this.#staleRefreshBtn!;
      rb.loading = srb.loading = busy;
      rb.disabled = srb.disabled = dis || off;
      const label = off ? OFFLINE_MSG : busy ? 'Refreshing quota…' : 'Refresh quota';
      rb.setAttribute('aria-label', label);
      rb.title = label;
      srb.title = off ? OFFLINE_MSG : '';
      this.#listEl!.disabled = dis;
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
      state: () => {
        const p = this.#snapshot.pill;
        return {
          health: p.health,
          severity: p.severity,
          tone: p.tone,
          marker: p.marker,
          dialMode: p.dialMode,
          dialSource: p.dialSource,
          gaugeFraction: p.gaugeFraction,
          capProximityPct: p.capProximityPct,
          governingBucket: p.governingBucket?.bucketKey ?? null,
          metricLabel: p.metricLabel,
          windowLabel: p.windowLabel,
          targetPool: p.targetPool,
          targetUrl: p.targetUrl,
          headline: p.headlineText,
          hasStale: p.hasStale,
          open: this.popoverOpen,
          eligibleCount: p.eligibleCount,
          totalBuckets: p.totalBuckets,
          refreshing: this.refreshing,
        };
      },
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
              throw Object.assign(new Error(OFFLINE_MSG), { code: 'E_OFFLINE_ONE_WAY' });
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

    const dialStage = createDialStage(doc);

    const marker = doc.createElement('span');
    marker.setAttribute('data-part', 'marker');
    marker.setAttribute('aria-hidden', 'true');
    marker.hidden = true;

    trigger.append(dialStage.stage, marker);

    const tooltip = doc.createElement('imp-tooltip') as ImpTooltip;
    tooltip.placement = 'bottom';

    const popover = doc.createElement('imp-popover') as ImpPopover;
    popover.placement = resolveAuxPlacement(this);
    popover.dataset['impAux'] = 'hover';
    popover.dataset['auxFor'] = 'quota';
    popover.setAttribute('role', 'dialog');
    popover.setAttribute('aria-label', 'Model quota summary');
    popover.setAttribute('data-part', 'popover');

    const mk = <K extends keyof HTMLElementTagNameMap>(tag: K, part: string, aux = part): HTMLElementTagNameMap[K] => {
      const el = doc.createElement(tag);
      el.setAttribute('data-part', `popover-${part}`);
      el.dataset['aux'] = aux;
      return el;
    };
    const mkBtn = (part: string): ImpButton => {
      const b = doc.createElement('imp-button') as ImpButton;
      b.variant = 'ghost';
      b.size = 'sm';
      b.setAttribute('data-part', part);
      return b;
    };
    const mkIc = (name: string): HTMLElement => {
      const ic = doc.createElement('imp-icon');
      ic.setAttribute('name', name);
      ic.setAttribute('size', 'sm');
      return ic;
    };

    const head = mk('div', 'header');
    const titleWrap = mk('div', 'title-wrap');
    const title = mk('span', 'title');
    title.textContent = 'Quota';

    const badge = doc.createElement('imp-badge') as ImpBadge;
    badge.setAttribute('size', 'sm');
    badge.setAttribute('dot', '');
    badge.hidden = true;
    titleWrap.append(title, badge);

    const refreshBtn = mkBtn('refresh');
    refreshBtn.iconOnly = true;
    refreshBtn.setAttribute('aria-label', 'Refresh quota');
    refreshBtn.append(mkIc('refresh-cw'));

    head.append(titleWrap, refreshBtn);

    const headline = mk('div', 'headline', 'summary');
    const headlineValue = mk('span', 'headline-value', 'kpi');
    const headlineSub = mk('span', 'headline-sub', 'sub');
    headline.append(headlineValue, headlineSub);

    const empty = mk('p', 'empty');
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

      const [rowLabel, rowTone] = statusBadge(bucket, curPill);
      if (rowBadge.getAttribute('tone') !== rowTone) rowBadge.setAttribute('tone', rowTone);
      rowBadge.toggleAttribute('dot', rowTone === 'warn' || rowTone === 'danger');
      if (rowBadge.textContent !== rowLabel) rowBadge.textContent = rowLabel;

      const plugDial = pluginDial(bucket, curPill);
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
        const fixedTone = !plugDial && (rowTone === 'danger' || rowTone === 'warn');
        meter.tone = fixedTone ? rowTone : undefined;
        meter.warnAt = fixedTone ? undefined : (plugDial ? plugDial.warnPct : DEFAULT_DIAL_WARN_PCT);
        meter.dangerAt = fixedTone ? undefined : (plugDial ? plugDial.dangerPct : DEFAULT_DIAL_DANGER_PCT);
        const mLabel = `${bucket.displayName} cap proximity`;
        if (meter.label !== mLabel) meter.label = mLabel;
      } else if (entry.meter) {
        entry.meter.remove();
        entry.meter = null;
      }

      return row;
    };

    const foot = mk('div', 'footer');
    const meta = mk('span', 'meta');
    meta.hidden = true;
    const mkLbl = (txt: string): HTMLSpanElement => {
      const s = doc.createElement('span');
      s.textContent = txt;
      return s;
    };
    const staleRefresh = mkBtn('refresh-now');
    staleRefresh.hidden = true;
    staleRefresh.append(mkIc('refresh-cw'), mkLbl('Refresh now'));

    const viewAll = mkBtn('view-all');
    viewAll.append(mkLbl('View all'), mkIc('arrow-right'));
    foot.append(meta, staleRefresh, viewAll);

    popover.append(head, headline, empty, list, foot);
    this.replaceChildren(trigger, tooltip, popover);

    this.#trigger = trigger;
    this.#dialStage = dialStage;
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

    const ds = this.dataset;
    Object.assign(ds, {
      health: pill.health,
      severity: pill.severity,
      tone: pill.tone,
      marker: pill.marker,
      dialMode: pill.dialMode,
    });
    for (const [k, v] of [
      ['dialSource', pill.dialSource],
      ['glyph', pill.glyph],
      ['gauge', pill.gaugeFraction !== null ? String(pill.gaugeFraction) : null],
    ] as const) {
      if (v) ds[k] = v;
      else delete ds[k];
    }

    trigger.setAttribute('aria-label', pill.ariaLabel);
    this.#tooltip!.text = pill.tooltip;
    syncDialStage(this.#dialStage!, pill.gaugeFraction, pill.capProximityPct, pill.health === 'blocked');
    this.#titleEl!.textContent = quotaTitle(pill);
    const hv = this.#headlineValueEl!, hs = this.#headlineSubEl!;
    hv.textContent = hv.title = pill.headlineText;
    hv.dataset['tone'] = pill.tone;
    hs.textContent = hs.title = pill.subheadlineText;

    const markerEl = this.#markerEl!;
    markerEl.hidden = pill.marker === 'none';
    if (this.#renderedMarker !== pill.marker) {
      const g = createMarkerSvg(doc, pill.marker);
      markerEl.replaceChildren(...(g ? [g] : []));
      this.#renderedMarker = pill.marker;
    }

    const badge = this.#headerBadge!;
    const hb = pillHeaderBadge(pill);
    badge.hidden = !hb;
    if (hb) {
      badge.setAttribute('tone', hb[1]);
      badge.textContent = hb[0];
    }

    this.#staleRefreshBtn!.hidden = !(pill.hasStale || pill.health === 'stale');

    const meta = this.#metaEl!;
    const shown = pill.popoverBuckets.length;
    const showMeta = shown > 0 && pill.totalBuckets > shown;
    meta.hidden = !showMeta;
    const text = showMeta ? `${shown} of ${pill.totalBuckets}` : '';
    if (meta.textContent !== text) meta.textContent = text;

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
        const pd = pluginDial(b, pill);
        return [
          b.bucketKey, b.displayName, b.health, b.constraints.map((c) => c.kind).join('+'), b.poolKind,
          popoverRowSubtitle(b, pill),
          statusBadge(b, pill),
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
