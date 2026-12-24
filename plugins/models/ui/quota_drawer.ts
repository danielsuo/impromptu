// Slide-over pool, shared-slot guardrail, provenance & member-model detail drawer (specs/workbench.md).

import type { Capability } from '@imp/core/doors';
import type { DrivableSpec, JsonObject } from '@imp/core/drivable';
import { isElementVisible } from '@imp/core/focus';
import { MISSING_VALUE, formatNumber, formatPercent, formatRate, formatSI } from '@imp/core/format';
import { resolveViewportTier } from '@imp/core/layout';
import type { WidgetFactory, WidgetManifest } from '@imp/core/widgets';
import { type ImpBadge, defineBadge } from '@imp/components/badge';
import { type ImpButton, defineButton } from '@imp/components/button';
import '@imp/components/drawer';
import type { ImpDrawer } from '@imp/components/drawer';
import { ImpElement, type PropSpec, defineComponent } from '@imp/components/element';
import { defineIcon } from '@imp/components/icon';
import { type ImpMeter, defineMeter } from '@imp/components/meter';
import { type ImpPlot, definePlot } from '@imp/components/plot';
import { type ImpTabs, type TabsChangeDetail, defineTabs } from '@imp/components/tabs';
import {
  SLOT_METRIC_KEYS,
  SLOT_METRIC_META,
  type ProjectedBucket,
  type ProjectedMetric5m,
  type ProjectedModel,
  type QuotaSnapshot,
  type QuotaWindowId,
  type SlotMetricKey,
  type QuotaWindowKey,
  UNTRACKED_429_HINT,
  USAGE_5M_DANGER_PCT,
  USAGE_5M_WARN_PCT,
  evaluateSlotMetrics,
  formatCompactPct,
  formatShortDuration,
  sanitizeHttpUrl,
  summarizeGuardrailEnforcement,
} from './quota_model';
import { buildQuotaPlotSpec } from './quota_query';
import type { QuotaNavigateDetail, QuotaRefreshDetail } from './quota_pill';

export const IMP_MODELS_QUOTA_DRAWER_TAG = 'imp-models-quota-drawer' as const;
export const MODELS_QUOTA_DETAIL_ID = 'models.quota_detail' as const;
export type QuotaDetailLayoutMode = 'split' | 'drawer' | 'stack';

/** Resolves the Quota detail responsive band matching Workbench's 768/1120 px split breakpoints. */
export function resolveQuotaDetailLayout(viewportWidth: number): QuotaDetailLayoutMode {
  if (viewportWidth < 768) return 'stack';
  if (viewportWidth < 1120) return 'drawer';
  return 'split';
}

export const MODELS_QUOTA_DETAIL_MANIFEST: WidgetManifest = Object.freeze({
  schemaVersion: 1,
  kind: MODELS_QUOTA_DETAIL_ID,
  title: 'Quota detail',
  description: 'Collapsible quota pool and member-model detail side pane docked beside the Quota view.',
  icon: 'gauge',
  mode: 'module',
  entry: 'ui/dist/quota_drawer.js',
  slot: 'main',
  order: 21,
  capabilities: Object.freeze({
    capabilities: Object.freeze<readonly Capability[]>([
      'ui.read',
      'ui.navigate',
      'state.read:models',
      'state.read:quota_profiles',
      'state.read:quota_snapshots',
      'state.read:usage_events',
      'plugin.action:models',
    ]),
    reads: Object.freeze(['models', 'quota_profiles', 'quota_snapshots', 'usage_events']),
  }),
});

export interface QuotaDetailSource {
  onHostChange(host: HTMLElement | null): void;
  release(host: HTMLElement | null): void;
}

export interface QuotaDetailDock {
  host(): HTMLElement | null;
  attachHost(host: HTMLElement, sig: AbortSignal): void;
  attachSource(source: QuotaDetailSource, sig: AbortSignal): void;
}

const quotaDocks = new WeakMap<object, QuotaDetailDock>();

/** Returns the shell-scoped (or document-scoped) dock linking `models.quota` to `models.quota_detail`. */
export function acquireQuotaDetailDock(el: HTMLElement): QuotaDetailDock {
  const scope: object = el.closest('[data-widget="workbench.shell"]') ?? el.ownerDocument;
  let dock = quotaDocks.get(scope);
  if (!dock) {
    let curHost: HTMLElement | null = null;
    let source: QuotaDetailSource | null = null;
    dock = {
      host: () => curHost,
      attachHost(next, sig) {
        if (sig.aborted) return;
        if (curHost && curHost !== next) source?.release(curHost);
        curHost = next;
        source?.onHostChange(next);
        sig.addEventListener('abort', () => {
          if (curHost !== next) return;
          source?.release(next);
          curHost = null;
          source?.onHostChange(null);
        }, { once: true });
      },
      attachSource(next, sig) {
        if (sig.aborted) return;
        source = next;
        if (curHost) next.onHostChange(curHost);
        sig.addEventListener('abort', () => {
          if (source !== next) return;
          next.release(curHost);
          source = null;
        }, { once: true });
      },
    };
    quotaDocks.set(scope, dock);
  }
  return dock;
}

/** Hosts `models.quota`'s docked `<imp-models-quota-drawer>` inside Workbench's `.imp-wb-page-split` detail pane. */
export const mountModelsQuotaDetail: WidgetFactory = (root, ctx) => {
  root.replaceChildren();
  acquireQuotaDetailDock(root).attachHost(root, ctx.signal);
};

export interface ModelSetDefaultDetail {
  readonly modelId: string;
  readonly previousModelId: string | null;
}

const WIN_META: readonly { readonly key: QuotaWindowKey; readonly label: string }[] = [
  { key: 'w5m', label: '5m' },
  { key: 'w1h', label: '1h' },
  { key: 'w6h', label: '6h' },
  { key: 'w24h', label: '24h' },
  { key: 'w7d', label: '7d' },
  { key: 'peak_hour', label: 'Peak 1h' },
];

function formatMetric5mCardDetail(m: ProjectedMetric5m): string {
  if (m.state === 'stale') return m.summaryText;
  if (m.state === 'unknown') return `${MISSING_VALUE} · not reported in last 5m`;
  const parts: string[] = [];
  if (m.rawPairText) {
    parts.push(m.shareLimit !== null ? `${m.rawPairText} level` : m.rawPairText);
  } else if (m.shareLimit !== null) {
    parts.push(`${formatCompactPct(m.shareLimit * 100)} level`);
  }
  const unit = m.unit && m.unit !== '%' ? m.unit : null;
  const isRate = unit !== null && unit.includes('/');
  const fmtAmt = (v: number): string =>
    isRate ? formatRate(v, { unit: unit! }) : unit ? `${formatSI(v)} ${unit}` : formatSI(v);
  if (m.usage !== null && unit !== null) parts.push(`You ${fmtAmt(m.usage)}`);
  if (m.level !== null && unit !== null) {
    const floorNote =
      m.minFloor !== null && m.minFloor > 0
        ? ` (floor ${fmtAmt(m.minFloor)})`
        : '';
    parts.push(`Cap ${fmtAmt(m.level)}${floorNote}`);
  }
  if (m.pool !== null && unit !== null) parts.push(`Pool ${fmtAmt(m.pool)}`);
  return parts.join(' · ') || m.summaryText;
}

function buildMetrics5mList(doc: Document, bucket: ProjectedBucket): HTMLDivElement {
  const dimList = doc.createElement('div');
  dimList.setAttribute('data-part', 'dim-list');
  const peakId = bucket.maxMetric5m?.id ?? null;
  for (const m of bucket.metrics5m) {
    const card = doc.createElement('div');
    card.setAttribute('data-part', 'dim-card');
    card.dataset['dim'] = m.id;
    card.dataset['state'] = m.state;
    card.dataset['tone'] = m.tone;
    if (peakId === m.id && m.pctOfLevel !== null) card.dataset['peak'] = '';

    const top = doc.createElement('div');
    top.setAttribute('data-part', 'dim-top');
    const name = doc.createElement('span');
    name.setAttribute('data-part', 'dim-label');
    name.textContent = m.label;
    const prox = doc.createElement('span');
    prox.setAttribute('data-part', 'dim-prox');
    prox.textContent =
      m.state === 'blocked'
        ? 'Blocked'
        : m.pctOfLevel !== null
          ? `${m.pctText} of ${m.levelText}`
          : MISSING_VALUE;
    top.append(name, prox);
    card.append(top);

    if (m.pctOfLevel !== null) {
      const meter = doc.createElement('imp-meter') as ImpMeter;
      meter.min = 0;
      meter.max = 100;
      meter.value = Math.min(100, Math.max(0, m.pctOfLevel));
      meter.warnAt = USAGE_5M_WARN_PCT;
      meter.dangerAt = USAGE_5M_DANGER_PCT;
      meter.label = `${m.label} 5m usage of level`;
      card.append(meter);
    }

    const detail = doc.createElement('div');
    detail.setAttribute('data-part', 'dim-detail');
    detail.textContent = formatMetric5mCardDetail(m);
    card.append(detail);
    dimList.append(card);
  }
  return dimList;
}

function healthTitle(b: ProjectedBucket): string {
  switch (b.health) {
    case 'blocked':
      return 'Blocked';
    case 'exhausted':
      return 'Exhausted';
    case 'danger':
      return 'Critical';
    case 'warn':
      return 'Low';
    case 'stale':
      return b.windowExpired ? 'Reset passed' : 'Stale';
    case 'unmetered':
      return 'Unmetered';
    default:
      return 'Healthy';
  }
}

function kvRow(doc: Document, label: string, value: string, hint?: string): HTMLDivElement {
  const row = doc.createElement('div');
  row.setAttribute('data-part', 'kv-row');
  const dt = doc.createElement('dt');
  dt.textContent = label;
  const dd = doc.createElement('dd');
  dd.textContent = value;
  if (hint) {
    dd.title = hint;
    dd.setAttribute('aria-label', `${value === MISSING_VALUE ? 'Not available' : value} — ${hint}`);
  }
  row.append(dt, dd);
  return row;
}

function sectionHeading(doc: Document, text: string): HTMLHeadingElement {
  const h = doc.createElement('h3');
  h.setAttribute('data-part', 'section-title');
  h.textContent = text;
  return h;
}

export class ImpModelsQuotaDrawer extends ImpElement {
  static override readonly props: Readonly<Record<string, PropSpec>> = Object.freeze({
    refreshing: { kind: 'boolean' },
    readOnly: { kind: 'boolean', attr: 'read-only' },
    offline: { kind: 'boolean' },
  });

  declare refreshing: boolean;
  declare readOnly: boolean;
  declare offline: boolean;

  #drawer: ImpDrawer | null = null;
  #headerEl: HTMLDivElement | null = null;
  #bodyEl: HTMLDivElement | null = null;
  #refreshBtn: ImpButton | null = null;
  #refreshLabel: HTMLSpanElement | null = null;
  #closeBtn: ImpButton | null = null;
  #snapshot: QuotaSnapshot | null = null;
  #bucketKey: string | null = null;
  #focusModelId: string | null = null;
  #opener: HTMLElement | null = null;
  #ownerView: HTMLElement | null = null;
  #seriesDim: SlotMetricKey = 'input_tps';
  #metricWindow: QuotaWindowId | null = null;

  setOwnerView(view: HTMLElement | null): void {
    this.#ownerView = view;
  }

  connectedMoveCallback(): void {
    this.#syncMobileDocked();
  }

  syncDocked(): void {
    const wasDocked = this.dataset['paneDocked'] === 'true';
    this.#syncMobileDocked();
    if (!wasDocked && this.dataset['paneDocked'] === 'true' && this.open && this.#focusModelId) {
      this.#scrollToModel(this.#focusModelId);
    }
  }

  get open(): boolean {
    return Boolean(this.#drawer?.open);
  }

  get bucketKey(): string | null {
    return this.#bucketKey;
  }

  get focusedModelId(): string | null {
    return this.#focusModelId;
  }

  get currentBucket(): ProjectedBucket | null {
    if (!this.#snapshot || !this.#bucketKey) return null;
    return this.#snapshot.buckets.find((b) => b.bucketKey === this.#bucketKey) ?? null;
  }

  inspect(
    snapshot: QuotaSnapshot,
    bucketKey: string,
    focusModelId: string | null = null,
    opener: HTMLElement | null = null,
  ): void {
    const switchingTarget = bucketKey !== this.#bucketKey || focusModelId !== this.#focusModelId;
    this.#snapshot = snapshot;
    this.#bucketKey = bucketKey;
    this.#focusModelId = focusModelId;
    if (opener) {
      this.#opener = opener;
    } else {
      const active = this.ownerDocument.activeElement;
      const outsideActive =
        active instanceof HTMLElement && active !== this.ownerDocument.body && !this.contains(active)
          ? active
          : null;
      this.#opener = outsideActive ?? (switchingTarget ? null : this.#opener);
    }
    const b = this.currentBucket;
    if (b?.dominantDim) this.#seriesDim = b.dominantDim;
    if (this.isConnected) {
      this.#syncMobileDocked();
      if (switchingTarget && this.#drawer) this.#drawer.scrollTop = 0;
      this.#render();
      this.#drawer?.show();
      if (focusModelId) this.#scrollToModel(focusModelId);
    }
    this.bumpEpoch();
  }

  #syncMobileDocked(): void {
    const win = this.ownerDocument.defaultView;
    const width = win?.innerWidth ?? 1280;
    const shell = this.closest('[data-widget="workbench.shell"]');
    const inShell = Boolean(shell);
    const slotSel = `[data-widget-slot="${MODELS_QUOTA_DETAIL_ID}"]`;
    const paneDocked = Boolean(this.closest(slotSel));
    const hasSlot = paneDocked || Boolean(shell?.querySelector(slotSel));
    const mobileDocked = inShell && resolveViewportTier(width) === 'mobile';
    const docked = mobileDocked || hasSlot;
    this.dataset['mobileDocked'] = mobileDocked ? 'true' : 'false';
    this.dataset['paneDocked'] = paneDocked ? 'true' : 'false';
    this.dataset['layout'] = resolveQuotaDetailLayout(width);
    if (hasSlot && !paneDocked) this.dataset['dockPending'] = 'true';
    else delete this.dataset['dockPending'];
    if (this.#drawer) {
      const nextPin = docked ? 'docked' : 'none';
      if (this.#drawer.pin !== nextPin) {
        this.#drawer.pin = nextPin;
      }
    }
  }

  updateSnapshot(snapshot: QuotaSnapshot): void {
    this.#snapshot = snapshot;
    if (this.isConnected && (this.open || (this.#bucketKey !== null && !this.currentBucket))) this.#render();
    this.bumpEpoch();
  }

  close(): void {
    this.#drawer?.close();
  }

  protected override setup(signal: AbortSignal): void {
    defineBadge();
    defineButton();
    defineIcon();
    defineMeter();
    definePlot();
    defineTabs();

    if (!this.#drawer) this.#buildDom();
    this.#syncMobileDocked();
    this.ownerDocument.defaultView?.addEventListener(
      'resize',
      () => this.#syncMobileDocked(),
      { passive: true, signal },
    );
    this.#drawer!.addEventListener(
      'imp-close',
      (ev) => {
        if (ev.target !== this.#drawer) return;
        const prev = this.#opener;
        const bk = this.#bucketKey;
        const mid = this.#focusModelId;
        this.#opener = null;
        const restore = (): boolean => {
          if (!this.isConnected || this.open) return true;
          const scope = this.#ownerView ?? this.parentElement;
          let target: HTMLElement | null = prev?.isConnected ? prev : null;
          if (!target && bk && scope) {
            const escBk = CSS.escape(bk);
            const bSel = `[data-part="inspect-btn"][data-bucket-key="${escBk}"]`;
            target =
              (mid ? scope.querySelector<HTMLElement>(`${bSel}[data-model-id="${CSS.escape(mid)}"]`) : null)
              ?? scope.querySelector<HTMLElement>(`${bSel}:not([data-model-id])`)
              ?? scope.querySelector<HTMLElement>(bSel)
              ?? scope.querySelector<HTMLElement>(`[data-part="slot-card"][data-bucket-key="${escBk}"] [data-part="slot-title-btn"]`);
          }
          if (!target || !isElementVisible(target)) return false;
          target.focus({ preventScroll: true });
          return this.ownerDocument.activeElement === target;
        };
        if (!restore()) {
          queueMicrotask(() => {
            if (!restore()) {
              this.ownerDocument.defaultView?.requestAnimationFrame?.(() => { restore(); });
            }
          });
        }
        this.emit('imp-quota-drawer-close', {
          bucketKey: this.#bucketKey,
          reason: (ev as CustomEvent<{ reason?: string }>).detail?.reason ?? 'dismiss',
        });
        this.bumpEpoch();
      },
      { signal },
    );
    this.#refreshBtn!.addEventListener(
      'imp-action',
      () => {
        if (!this.refreshing && !this.offline) this.emit<QuotaRefreshDetail>('imp-quota-refresh', { source: 'drawer' });
      },
      { signal },
    );
    this.#closeBtn!.addEventListener('click', () => this.close(), { signal });
    this.effect(() => {
      const busy = this.refreshing;
      const off = this.offline;
      if (this.#refreshBtn) {
        this.#refreshBtn.loading = busy;
        this.#refreshBtn.disabled = off;
        const label = off ? 'Unavailable offline' : busy ? 'Refreshing quota…' : 'Refresh quota';
        this.#refreshBtn.setAttribute('aria-label', label);
        this.#refreshBtn.title = label;
      }
      if (this.#refreshLabel) this.#refreshLabel.textContent = busy ? 'Refreshing…' : 'Refresh';
    });
    this.effect(() => {
      const ro = this.readOnly;
      void this.offline;
      this.toggleAttribute('data-read-only', ro);
      if (this.open && this.#snapshot && this.#bucketKey) this.#render();
    });
    if (this.#snapshot && this.#bucketKey) this.#render();
  }

  protected override drivable(): DrivableSpec<JsonObject> {
    return {
      kind: 'quota-drawer',
      label: () => this.currentBucket?.displayName ?? 'Pool details',
      tainted: () => this.readOnly,
      state: () => ({
        open: this.open,
        bucketKey: this.#bucketKey,
        focusedModelId: this.#focusModelId,
        health: this.currentBucket?.health ?? null,
        readOnly: this.readOnly,
      }),
      commands: [
        {
          id: 'quota.drawer.close',
          title: 'Close pool detail drawer',
          description: 'Closes the quota pool inspector drawer and restores focus.',
          door: 'read',
          capabilities: ['ui.read'],
          run: () => {
            this.close();
          },
        },
        {
          id: 'quota.drawer.set_default',
          title: 'Set default model',
          description: 'Sets a healthy member model of this pool as the active default model.',
          door: 'two-way',
          capabilities: ['plugin.action:models'],
          argsSchema: {
            type: 'object',
            additionalProperties: false,
            required: ['model'],
            properties: { model: { type: 'string' } },
          },
          run: (args) => {
            if (this.readOnly) {
              throw Object.assign(new Error('Default model changes are disabled in read-only mode'), {
                code: 'E_TAINT_BLOCKED',
              });
            }
            if (this.offline) {
              throw Object.assign(new Error('Unavailable offline'), { code: 'E_OFFLINE_ONE_WAY' });
            }
            const modelId = typeof args['model'] === 'string' ? args['model'].trim() : '';
            const bucket = this.currentBucket;
            const target = bucket?.models.find((m) => m.id === modelId);
            if (!target || !target.available) {
              throw Object.assign(new Error(`Model unavailable in pool: ${modelId}`), {
                code: 'E_INVALID_ARGS',
              });
            }
            if (!target.isDefault) {
              this.emit<ModelSetDefaultDetail>('imp-model-set-default', {
                modelId: target.id,
                previousModelId: this.#snapshot?.defaultModel ?? null,
              });
            }
          },
        },
        {
          id: 'quota.drawer.view_agents',
          title: 'View agents using model',
          description: 'Cross-links to ?view=agents&q=model:<id> for a member model.',
          door: 'two-way',
          capabilities: ['ui.navigate'],
          argsSchema: {
            type: 'object',
            additionalProperties: false,
            required: ['model'],
            properties: { model: { type: 'string' } },
          },
          run: (args) => {
            const modelId = typeof args['model'] === 'string' ? args['model'].trim() : '';
            if (!modelId) return;
            const q = `model:${modelId}`;
            const params = Object.freeze({ view: 'agents', q });
            this.emit<QuotaNavigateDetail>('imp-quota-navigate', {
              url: `?view=agents&q=${encodeURIComponent(q)}`,
              view: 'agents',
              params,
              model: modelId,
            });
          },
        },
      ],
    };
  }

  #buildDom(): void {
    const doc = this.ownerDocument;
    const drawer = doc.createElement('imp-drawer') as ImpDrawer;
    drawer.side = 'end';
    drawer.size = 'md';
    drawer.modal = true;
    drawer.dismissible = true;
    drawer.setAttribute('aria-label', 'Quota pool inspector');

    const header = doc.createElement('div');
    header.setAttribute('data-slot', 'header');
    header.setAttribute('data-part', 'drawer-header');

    const body = doc.createElement('div');
    body.setAttribute('data-part', 'drawer-body');

    const footer = doc.createElement('div');
    footer.setAttribute('data-slot', 'footer');
    footer.setAttribute('data-part', 'drawer-footer');

    const refreshBtn = doc.createElement('imp-button') as ImpButton;
    refreshBtn.variant = 'outline';
    refreshBtn.size = 'sm';
    refreshBtn.setAttribute('data-part', 'drawer-refresh');
    refreshBtn.setAttribute('aria-label', 'Refresh quota');
    refreshBtn.title = 'Refresh quota';
    const refIcon = doc.createElement('imp-icon');
    refIcon.setAttribute('name', 'refresh-cw');
    refIcon.setAttribute('size', 'sm');
    const refText = doc.createElement('span');
    refText.setAttribute('data-part', 'refresh-label');
    refText.textContent = 'Refresh';
    refreshBtn.append(refIcon, refText);

    const closeBtn = doc.createElement('imp-button') as ImpButton;
    closeBtn.setAttribute('data-part', 'drawer-close');
    closeBtn.variant = 'secondary';
    closeBtn.size = 'sm';
    closeBtn.textContent = 'Close';

    footer.append(refreshBtn, closeBtn);
    drawer.append(header, body, footer);
    this.replaceChildren(drawer);

    this.#drawer = drawer;
    this.#headerEl = header;
    this.#bodyEl = body;
    this.#refreshBtn = refreshBtn;
    this.#refreshLabel = refText;
    this.#closeBtn = closeBtn;
  }

  #buildDrawerWinTabs(doc: Document, bucket: ProjectedBucket, active: QuotaWindowId): ImpTabs | null {
    const wr = bucket.slotDetail?.windowsRich;
    const gw = bucket.guardrail?.windows;
    const avail: Array<{ readonly id: QuotaWindowId; readonly label: string }> = [];
    if (bucket.metrics5m.length > 0 || wr?.w5m || gw?.w5m || bucket.guardrail) avail.push({ id: '5m', label: '5m' });
    if (wr?.w1h || gw?.w1h || (bucket.slotDetail?.series5m.length ?? 0) > 0) avail.push({ id: '1h', label: '1h' });
    if (wr?.w24h || gw?.w24h || (bucket.slotDetail?.series5m.length ?? 0) > 0) avail.push({ id: '24h', label: '24h' });
    if (wr?.w7d || gw?.w7d) avail.push({ id: '7d', label: '7d' });
    if (avail.length <= 1) return null;
    const tabs = doc.createElement('imp-tabs') as ImpTabs;
    tabs.variant = 'pill';
    tabs.tabs = avail;
    tabs.value = avail.some((t) => t.id === active) ? active : avail[0]!.id;
    tabs.setAttribute('data-part', 'drawer-window-tabs');
    tabs.setAttribute('aria-label', 'Drawer metric window');
    tabs.addEventListener('imp-change', (ev) => {
      this.#metricWindow = (ev as CustomEvent<TabsChangeDetail>).detail.value as QuotaWindowId;
      this.#render();
    });
    return tabs;
  }

  #scrollToModel(modelId: string): void {
    const card = this.#bodyEl?.querySelector<HTMLElement>(`[data-model-id="${CSS.escape(modelId)}"]`);
    card?.scrollIntoView?.({ block: 'nearest' });
  }

  #render(): void {
    const doc = this.ownerDocument;
    const header = this.#headerEl;
    const body = this.#bodyEl;
    const bucket = this.currentBucket;
    const snap = this.#snapshot;
    if (!header || !body) return;

    const savedScrollTop = this.#drawer?.scrollTop ?? 0;

    if (!bucket || !snap) {
      header.replaceChildren();
      body.replaceChildren();
      return;
    }

    // Header: Pool title + status/scope badges + provider/window subline.
    const titleRow = doc.createElement('div');
    titleRow.setAttribute('data-part', 'title-row');
    const title = doc.createElement('h2');
    title.setAttribute('data-part', 'title');
    title.textContent = bucket.displayName;

    const statusBadge = doc.createElement('imp-badge') as ImpBadge;
    statusBadge.setAttribute('tone', bucket.tone);
    statusBadge.setAttribute('dot', '');
    statusBadge.textContent = healthTitle(bucket);

    const scopeBadge = doc.createElement('imp-badge') as ImpBadge;
    scopeBadge.setAttribute('tone', 'neutral');
    scopeBadge.setAttribute('variant', 'outline');
    scopeBadge.textContent = bucket.scopeLabel;

    titleRow.append(title, statusBadge, scopeBadge);

    const sub = doc.createElement('p');
    sub.setAttribute('data-part', 'subtitle');
    const subParts = [bucket.provider, bucket.surface, bucket.window, bucket.bucketKey].filter(Boolean);
    sub.textContent = [...new Set(subParts)].join(' · ');
    header.replaceChildren(titleRow, sub);

    const sections: HTMLElement[] = [];

    // 1. Summary status & limits.
    const summarySec = doc.createElement('section');
    summarySec.setAttribute('data-part', 'section');
    summarySec.append(sectionHeading(doc, 'Quota & telemetry'));

    if (bucket.remainingPct !== null && !bucket.windowExpired && !bucket.isUnmetered) {
      const meter = doc.createElement('imp-meter') as ImpMeter;
      meter.min = 0;
      meter.max = 100;
      meter.value = bucket.remainingPct;
      meter.tone = bucket.severity === 'danger' ? 'danger' : bucket.severity === 'warn' ? 'warn' : 'ok';
      meter.label = `${bucket.displayName} remaining`;
      summarySec.append(meter);
    }

    const dl = doc.createElement('dl');
    dl.setAttribute('data-part', 'kv-grid');
    if (!bucket.isUnmetered) {
      const max5mVal =
        bucket.maxMetric5m !== null
          ? `${bucket.maxMetric5m.summaryText} · ${bucket.maxMetric5m.label}`
          : bucket.hasStale5m
            ? `${MISSING_VALUE} (stale · >5m old)`
            : MISSING_VALUE;
      dl.append(kvRow(doc, 'Max 5m / level', max5mVal));
    }
    if (bucket.isUnmetered || bucket.remainingPct !== null || bucket.windowExpired || bucket.maxMetric5m === null) {
      dl.append(kvRow(doc, 'Remaining', bucket.remainingText));
    }
    if (!bucket.isUnmetered) {
      dl.append(kvRow(doc, 'Reset', bucket.resetText, bucket.resetExactText || undefined));
    }
    if (bucket.burnPctPerHr !== null) {
      const burnStr = `-${formatNumber(bucket.burnPctPerHr, { maxDecimals: 1 })}%/h${
        bucket.etaHrs !== null ? ` (~${formatShortDuration(bucket.etaHrs * 3_600_000)} to 0%)` : ''
      }`;
      dl.append(kvRow(doc, 'Burn rate (1h)', burnStr));
    }
    if (bucket.circuitRemainingMs !== null) {
      dl.append(kvRow(doc, 'Cooldown', `Circuit open · ${formatShortDuration(bucket.circuitRemainingMs)}`));
    }
    if (bucket.rpmLimit !== null) dl.append(kvRow(doc, 'RPM ceiling', formatSI(bucket.rpmLimit)));
    if (bucket.tpmLimit !== null) dl.append(kvRow(doc, 'TPM ceiling', formatSI(bucket.tpmLimit)));
    if (bucket.utilizationPct15m !== null) {
      dl.append(kvRow(doc, '15m utilization', formatPercent(bucket.utilizationPct15m / 100, { decimals: 1 })));
    }
    dl.append(
      kvRow(
        doc,
        'User-quota 429s (1h)',
        bucket.errors429Text,
        bucket.errors429Tracked ? undefined : UNTRACKED_429_HINT,
      ),
    );
    if (bucket.capacity429Pct1h !== null) {
      dl.append(
        kvRow(
          doc,
          'Endpoint capacity 429s (1h)',
          formatPercent(bucket.capacity429Pct1h / 100, { decimals: 1 }),
          'Shared endpoint saturation, separate from user-quota 429s',
        ),
      );
    }
    dl.append(
      kvRow(
        doc,
        'Freshness',
        bucket.freshnessText,
        `Stale after ${formatShortDuration(bucket.staleAfterMs)}`,
      ),
    );
    summarySec.append(dl);
    sections.push(summarySec);

    // 1b. Compositional constraints stack (every constraint on the profile rendered honestly).
    if (bucket.constraintRows.length > 0) {
      const cSec = doc.createElement('section');
      cSec.setAttribute('data-part', 'section');
      cSec.setAttribute('data-constraint-stack', String(bucket.constraintRows.length));
      cSec.append(
        sectionHeading(
          doc,
          bucket.constraintRows.length === 1
            ? 'Constraint'
            : `Constraints (${formatNumber(bucket.constraintRows.length)})`,
        ),
      );
      for (const cr of bucket.constraintRows) {
        const card = doc.createElement('div');
        card.setAttribute('data-part', 'constraint-card');
        card.setAttribute('data-constraint-kind', cr.kind);
        card.setAttribute('data-constraint-id', cr.id);
        if (cr.unavailableReason !== null) {
          card.setAttribute('data-unavailable-reason', cr.unavailableReason);
        }
        if (cr.isDerived) card.setAttribute('data-derived', 'true');

        const head = doc.createElement('div');
        head.setAttribute('data-part', 'flag-strip');
        const nameEl = doc.createElement('strong');
        nameEl.textContent = cr.label;
        const kindBadge = doc.createElement('imp-badge') as ImpBadge;
        kindBadge.setAttribute('size', 'sm');
        kindBadge.setAttribute('variant', 'outline');
        kindBadge.textContent = cr.kindLabel;
        const valBadge = doc.createElement('imp-badge') as ImpBadge;
        valBadge.setAttribute('size', 'sm');
        valBadge.setAttribute('tone', cr.tone);
        valBadge.textContent = cr.primaryText;
        head.append(nameEl, kindBadge, valBadge);
        if (cr.isDerived && cr.derivedLabel) {
          const derBadge = doc.createElement('imp-badge') as ImpBadge;
          derBadge.setAttribute('size', 'sm');
          derBadge.setAttribute('variant', 'outline');
          derBadge.textContent = `Derived · ${cr.derivedLabel}`;
          head.append(derBadge);
        }
        card.append(head);

        if (cr.gaugeFraction !== null && cr.kind !== 'unmetered') {
          const m = doc.createElement('imp-meter') as ImpMeter;
          m.min = 0;
          m.max = 100;
          m.value =
            cr.remainingPct !== null && (cr.kind === 'rolling_budget' || cr.kind === 'credit_balance')
              ? cr.remainingPct
              : Math.min(100, Math.max(0, cr.gaugeFraction * 100));
          m.tone = cr.tone === 'neutral' ? 'ok' : cr.tone;
          m.label = cr.label;
          card.append(m);
        }

        const metaBits = [cr.secondaryText, cr.resetText, cr.burnText, cr.etaText].filter(
          (s): s is string => s !== null && s.length > 0,
        );
        if (metaBits.length > 0) {
          const p = doc.createElement('p');
          p.setAttribute('data-part', 'subtitle');
          p.textContent = metaBits.join(' · ');
          card.append(p);
        }

        if (cr.subRows.length > 0) {
          const subDl = doc.createElement('dl');
          subDl.setAttribute('data-part', 'kv-grid');
          for (const sr of cr.subRows) {
            const tri =
              sr.localText !== undefined && sr.accountText !== undefined && sr.poolText !== undefined
                ? `Local ${sr.localText} · Account ${sr.accountText} · Pool ${sr.poolText}`
                : null;
            const note = [tri, sr.detailText].filter(Boolean).join(' · ') || undefined;
            subDl.append(kvRow(doc, sr.label, sr.valueText, note));
          }
          card.append(subDl);
        }
        cSec.append(card);
      }
      sections.push(cSec);
    }

    // 2. Shared-slot guardrail inspector (strictly capability-driven when guardrail exists).
    if (bucket.guardrail) {
      const g = bucket.guardrail;
      const gSec = doc.createElement('section');
      gSec.setAttribute('data-part', 'section');
      gSec.setAttribute('data-guardrail-slot', g.slotId);
      gSec.append(sectionHeading(doc, 'Shared-slot guardrail'));

      const flags = doc.createElement('div');
      flags.setAttribute('data-part', 'flag-strip');
      const addFlag = (text: string, tone: 'neutral' | 'ok' | 'warn' | 'danger'): void => {
        const b = doc.createElement('imp-badge') as ImpBadge;
        b.setAttribute('size', 'sm');
        b.setAttribute('tone', tone);
        if (tone !== 'neutral') b.setAttribute('dot', '');
        b.textContent = text;
        flags.append(b);
      };
      const enf = summarizeGuardrailEnforcement(bucket);
      const sd = bucket.slotDetail;
      addFlag(g.wouldTrigger ? 'Would trigger' : enf.state === 'ok' ? 'Within guardrail' : enf.label, g.wouldTrigger ? 'danger' : enf.tone);
      addFlag(
        g.endpointOverloaded ? (bucket.poolOverloadIdle ? 'Pool overloaded (0% yours)' : 'Pool overloaded') : 'Pool nominal',
        g.endpointOverloaded ? (bucket.poolOverloadIdle ? 'neutral' : 'warn') : 'neutral',
      );
      addFlag(g.volumeFloorMet ? 'Volume floor met' : 'Below volume floor', 'neutral');
      if (g.requireOverload) addFlag('Triggers on overload only', 'neutral');
      if (g.clampHours != null && g.clampHours > 0) {
        addFlag(`Clamp ${formatNumber(g.clampHours, { maxDecimals: 1 })}h`, 'warn');
      }
      if (enf.sourceStatus !== 'available') {
        addFlag(`Source: ${enf.sourceLabel}`, enf.sourceTone);
      }
      if (bucket.isStale) addFlag('Stale', 'warn');
      gSec.append(flags);

      if (sd?.statusDetail && enf.sourceStatus !== 'available') {
        const note = doc.createElement('p');
        note.setAttribute('data-part', 'subtitle');
        note.textContent = sd.statusDetail;
        gSec.append(note);
      }

      // Window-switchable metric share vs ceiling list (5m renders bucket.metrics5m policy dims with
      // `total_tps` appended via evaluateSlotMetrics on 1h/6h/24h/7d; when 5m telemetry is all stale
      // and the caller opened the drawer from a wider window with data, default to that window).
      const all5mStale =
        bucket.metrics5m.length > 0 && bucket.metrics5m.every((m) => m.state === 'stale');
      const hasSnapWinData =
        snap.windowId !== '5m' &&
        evaluateSlotMetrics(bucket, snap.windowId).some((ev) => ev.mineRate !== null || ev.poolRate !== null);
      const defaultMetricWin: QuotaWindowId =
        bucket.metrics5m.length > 0 && !(all5mStale && hasSnapWinData) ? '5m' : snap.windowId;
      const activeMetricWin: QuotaWindowId = this.#metricWindow ?? defaultMetricWin;
      const winHeading =
        activeMetricWin === '5m'
          ? 'Metrics vs ceiling (5m)'
          : `Metrics vs ceiling (${activeMetricWin} avg)`;
      const mHead = doc.createElement('div');
      mHead.setAttribute('data-part', 'plot-head');
      mHead.append(sectionHeading(doc, winHeading));
      const wTabs = this.#buildDrawerWinTabs(doc, bucket, activeMetricWin);
      if (wTabs) mHead.append(wTabs);
      if (activeMetricWin === '5m' && bucket.metrics5m.length > 0) {
        gSec.append(mHead, buildMetrics5mList(doc, bucket));
      } else {
        const evals = evaluateSlotMetrics(bucket, activeMetricWin);
        const list = doc.createElement('div');
        list.setAttribute('data-part', 'dim-list');
        for (const ev of evals) {
          const item = doc.createElement('div');
          item.setAttribute('data-part', 'dim-item');
          item.setAttribute('data-metric-id', ev.key);
          const head = doc.createElement('div');
          head.setAttribute('data-part', 'dim-head');
          const lbl = doc.createElement('span');
          lbl.setAttribute('data-part', 'dim-label');
          lbl.textContent = ev.label;
          const val = doc.createElement('span');
          val.setAttribute('data-part', 'dim-val');
          val.textContent =
            ev.pctOfLevel !== null
              ? `${ev.pctOfLevelText} of ceiling (${ev.shareText} / ${ev.levelText})`
              : MISSING_VALUE;
          if (ev.tone === 'warn' || ev.tone === 'danger') val.dataset['tone'] = ev.tone;
          head.append(lbl, val);
          item.append(head);
          if (ev.pctOfLevel !== null) {
            const mtr = doc.createElement('imp-meter') as ImpMeter;
            mtr.min = 0;
            mtr.max = 100;
            mtr.value = Math.min(100, Math.max(0, ev.pctOfLevel));
            mtr.warnAt = USAGE_5M_WARN_PCT;
            mtr.dangerAt = USAGE_5M_DANGER_PCT;
            mtr.label = `${ev.label} utilization of ceiling`;
            item.append(mtr);
          }
          const sub = doc.createElement('div');
          sub.setAttribute('data-part', 'dim-sub');
          const parts: string[] = [];
          if (ev.rateText !== MISSING_VALUE) parts.push(`You / Pool: ${ev.rateText}`);
          if (ev.ceilingText !== MISSING_VALUE) {
            parts.push(`Ceiling: ${ev.ceilingText}${ev.floorDominates ? ' (floor)' : ''}`);
          }
          sub.textContent = parts.join(' · ') || 'Not available';
          item.append(sub);
          list.append(item);
        }
        gSec.append(mHead, list);
      }

      // Guardrail policy bounds, floors, 24h window frequency & source provenance.
      const pDl = doc.createElement('dl');
      pDl.setAttribute('data-part', 'kv-grid');
      if (enf.allowedLevelText !== MISSING_VALUE) {
        pDl.append(kvRow(doc, 'Allowed level', `${enf.allowedLevelText} of pool`));
      }
      if (sd?.bounds) {
        const b = sd.bounds;
        const floors: string[] = [];
        if ((b.perMetric.qps?.minFloor ?? 0) > 0) floors.push(`QPS ≥ ${formatSI(b.perMetric.qps!.minFloor)}/s`);
        if ((b.perMetric.input_tps?.minFloor ?? 0) > 0) floors.push(`In ≥ ${formatSI(b.perMetric.input_tps!.minFloor)}/s`);
        if ((b.perMetric.output_tps?.minFloor ?? 0) > 0) floors.push(`Out ≥ ${formatSI(b.perMetric.output_tps!.minFloor)}/s`);
        if (floors.length > 0) pDl.append(kvRow(doc, 'Minimum floors', floors.join(' · ')));
        if (b.minUserRequestsInWindow != null && b.minUserRequestsInWindow > 0) {
          const cur = sd.mineRequests5m != null ? ` (${formatNumber(sd.mineRequests5m)} in 5m)` : '';
          pDl.append(kvRow(doc, 'Volume floor', `≥ ${formatNumber(b.minUserRequestsInWindow)} req${cur}`));
        }
        if (b.overloadErrorRateThreshold != null) {
          const cur = sd.overloadErrorRate != null ? ` · now ${formatPercent(sd.overloadErrorRate, { maxDecimals: 1 })}` : '';
          pDl.append(
            kvRow(
              doc,
              'Overload gate',
              `≥ ${formatPercent(b.overloadErrorRateThreshold, { maxDecimals: 0 })} err${cur}`,
            ),
          );
        }
      }
      if (sd?.frequency24h) {
        const fq = sd.frequency24h;
        pDl.append(
          kvRow(
            doc,
            '24h windows',
            `${formatNumber(fq.trippedWindows)}/${formatNumber(fq.windowCount)} tripped · ${formatNumber(fq.overloadedWindows)} overloaded`,
          ),
        );
      }
      if (enf.sourceProvenance) {
        pDl.append(kvRow(doc, 'Telemetry sources', `${enf.sourceLabel} · ${enf.sourceProvenance}`));
      }
      if (sd?.endpoint) pDl.append(kvRow(doc, 'Endpoint', sd.endpoint));
      if (sd?.backingRecipe) pDl.append(kvRow(doc, 'Serving target', sd.backingRecipe));
      if (sd?.quotaPolicy) pDl.append(kvRow(doc, 'Quota policy', sd.quotaPolicy));
      if (sd?.denyReasons && sd.denyReasons.length > 0) {
        pDl.append(kvRow(doc, 'Deny reasons', sd.denyReasons.join(', ')));
      }
      if (pDl.childElementCount > 0) gSec.append(pDl);

      // Endpoint health metrics (when present).
      if (g.health) {
        const hDl = doc.createElement('dl');
        hDl.setAttribute('data-part', 'kv-grid');
        if (g.health.cacheHitPct != null) {
          hDl.append(kvRow(doc, 'Cache hit rate', formatPercent(g.health.cacheHitPct / 100, { decimals: 1 })));
        }
        if (g.health.ttftP50Ms != null) {
          hDl.append(kvRow(doc, 'TTFT p50', `${formatNumber(Math.round(g.health.ttftP50Ms))} ms`));
        }
        if (g.health.decodeUtilPct != null) {
          hDl.append(kvRow(doc, 'Decode utilization', formatPercent(g.health.decodeUtilPct / 100, { decimals: 1 })));
        }
        if (hDl.childElementCount > 0) gSec.append(hDl);
      }

      // Multi-window breakdown (when present).
      if (g.windows) {
        const winEntries = WIN_META.flatMap((wm) => {
          const w = g.windows?.[wm.key];
          return w ? [{ ...wm, data: w }] : [];
        });
        if (winEntries.length > 0) {
          const table = doc.createElement('table');
          table.setAttribute('data-part', 'window-table');
          const thead = doc.createElement('thead');
          const hr = doc.createElement('tr');
          for (const col of ['Window', 'You / Pool req', 'You / Pool tok', 'Share']) {
            const th = doc.createElement('th');
            th.scope = 'col';
            th.textContent = col;
            hr.append(th);
          }
          thead.append(hr);
          const tbody = doc.createElement('tbody');
          for (const { label, data } of winEntries) {
            const tr = doc.createElement('tr');
            const winText =
              data.observedHours != null && data.totalHours != null
                ? `${label} (${data.observedHours}/${data.totalHours}h)`
                : label;
            const myTok = data.mineTokensIn + data.mineTokensOut + (data.mineTokensThought ?? 0);
            const poolTok = data.poolTokensIn + data.poolTokensOut + (data.poolTokensThought ?? 0);
            const sharePct =
              data.tokenSharePct ??
              data.requestSharePct ??
              (poolTok > 0 ? (myTok / poolTok) * 100 : data.poolRequests > 0 ? (data.mineRequests / data.poolRequests) * 100 : null);
            const cells = [
              winText,
              `${formatSI(data.mineRequests)} / ${formatSI(data.poolRequests)}`,
              `${formatSI(myTok)} / ${formatSI(poolTok)}`,
              sharePct !== null ? formatPercent(sharePct / 100, { decimals: 1 }) : MISSING_VALUE,
            ];
            for (const c of cells) {
              const td = doc.createElement('td');
              td.textContent = c;
              tr.append(td);
            }
            tbody.append(tr);
          }
          table.append(thead, tbody);
          const tableWrap = doc.createElement('div');
          tableWrap.setAttribute('data-part', 'window-table-scroll');
          tableWrap.append(table);
          gSec.append(tableWrap);
        }
      }
      sections.push(gSec);
    } else if (bucket.metrics5m.length > 0) {
      const mSec = doc.createElement('section');
      mSec.setAttribute('data-part', 'section');
      mSec.setAttribute('data-metrics-5m', bucket.bucketKey);
      mSec.append(sectionHeading(doc, 'Trailing 5m metrics'), buildMetrics5mList(doc, bucket));
      sections.push(mSec);
    }

    // 3. Conditional per-bucket trend chart (strictly when real samples or slot series exist).
    const hasSlotSeries = Boolean(
      bucket.guardrail?.series24h?.length || bucket.slotDetail?.series5m.length || bucket.slotDetail?.series1h.length,
    );
    const plotMetric = hasSlotSeries ? 'guardrail' : 'remaining';
    const plotSpec = buildQuotaPlotSpec(snap, [bucket], {
      metric: plotMetric,
      dim: this.#seriesDim,
      focusBucketKey: bucket.bucketKey,
    });
    if (plotSpec) {
      const pSec = doc.createElement('section');
      pSec.setAttribute('data-part', 'section');
      const pHead = doc.createElement('div');
      pHead.setAttribute('data-part', 'plot-head');
      pHead.append(sectionHeading(doc, plotSpec.title));

      if (plotSpec.metric === 'guardrail' || plotSpec.metric === 'pool') {
        const dims = plotSpec.availableDims && plotSpec.availableDims.length > 0
          ? plotSpec.availableDims
          : (['qps', 'input_tps', 'output_tps'] as readonly SlotMetricKey[]);
        const tabs = doc.createElement('imp-tabs') as ImpTabs;
        tabs.variant = 'pill';
        tabs.tabs = dims.map((id) => ({ id, label: SLOT_METRIC_META[id].shortLabel }));
        tabs.value = plotSpec.dim ?? this.#seriesDim;
        tabs.setAttribute('aria-label', 'Guardrail dimension');
        tabs.addEventListener('imp-change', (ev) => {
          const val = (ev as CustomEvent<TabsChangeDetail>).detail.value as SlotMetricKey;
          if ((SLOT_METRIC_KEYS as readonly string[]).includes(val)) {
            this.#seriesDim = val;
            this.#render();
          }
        });
        pHead.append(tabs);
      }

      const plot = doc.createElement('imp-plot') as ImpPlot;
      plot.setAttribute('data-part', 'drawer-plot');
      plot.setProps({
        marks: plotSpec.marks,
        x: plotSpec.x,
        y: plotSpec.y,
        legend: plotSpec.marks.length > 1,
        title: plotSpec.title,
      });
      pSec.append(pHead, plot);
      sections.push(pSec);
    }

    // 4. Member models list with two-way default-model action.
    if (bucket.models.length > 0) {
      const mSec = doc.createElement('section');
      mSec.setAttribute('data-part', 'section');
      mSec.append(sectionHeading(doc, `Member models (${formatNumber(bucket.models.length)})`));
      const list = doc.createElement('div');
      list.setAttribute('data-part', 'model-list');
      for (const m of bucket.models) {
        list.append(this.#renderModelCard(doc, m, snap.defaultModel));
      }
      mSec.append(list);
      sections.push(mSec);
    }

    // 5. Provenance sourceLinks (strictly validated http(s):// only, omitted when empty).
    if (bucket.sourceLinks.length > 0) {
      const lSec = doc.createElement('section');
      lSec.setAttribute('data-part', 'section');
      lSec.append(sectionHeading(doc, 'Sources'));
      const links = doc.createElement('div');
      links.setAttribute('data-part', 'source-links');
      for (const link of bucket.sourceLinks) {
        const safeHref = sanitizeHttpUrl(link.url);
        if (!safeHref) continue;
        const a = doc.createElement('a');
        a.href = safeHref;
        a.target = '_blank';
        a.rel = 'noopener noreferrer';
        a.setAttribute('data-part', 'source-link');
        const span = doc.createElement('span');
        span.textContent = link.label;
        const ico = doc.createElement('imp-icon');
        ico.setAttribute('name', 'external-link');
        ico.setAttribute('size', 'sm');
        a.append(span, ico);
        links.append(a);
      }
      if (links.childElementCount > 0) {
        lSec.append(links);
        sections.push(lSec);
      }
    }

    body.replaceChildren(...sections);
    if (savedScrollTop > 0 && this.#drawer) {
      this.#drawer.scrollTop = savedScrollTop;
    }
  }

  #renderModelCard(doc: Document, m: ProjectedModel, currentDefault: string | null): HTMLDivElement {
    const card = doc.createElement('div');
    card.setAttribute('data-part', 'model-card');
    card.dataset['modelId'] = m.id;
    if (this.#focusModelId === m.id) card.setAttribute('data-highlighted', '');

    const info = doc.createElement('div');
    info.setAttribute('data-part', 'model-info');

    const top = doc.createElement('div');
    top.setAttribute('data-part', 'model-top');
    const name = doc.createElement('span');
    name.setAttribute('data-part', 'model-name');
    name.textContent = m.displayName;
    top.append(name);

    if (m.isDefault) {
      const b = doc.createElement('imp-badge') as ImpBadge;
      b.setAttribute('size', 'sm');
      b.setAttribute('tone', 'accent');
      b.textContent = 'Default';
      top.append(b);
    } else if (m.isFallback) {
      const b = doc.createElement('imp-badge') as ImpBadge;
      b.setAttribute('size', 'sm');
      b.setAttribute('tone', 'neutral');
      b.textContent = 'Fallback';
      top.append(b);
    }
    if (m.inCooldown) {
      const b = doc.createElement('imp-badge') as ImpBadge;
      b.setAttribute('size', 'sm');
      b.setAttribute('tone', 'danger');
      b.setAttribute('dot', '');
      b.textContent = m.cooldownRemainingMs !== null ? `Cooldown ${formatShortDuration(m.cooldownRemainingMs)}` : 'Cooldown';
      top.append(b);
    } else if (!m.available) {
      const b = doc.createElement('imp-badge') as ImpBadge;
      b.setAttribute('size', 'sm');
      b.setAttribute('tone', 'neutral');
      b.textContent = 'Unavailable';
      top.append(b);
    }

    const code = doc.createElement('code');
    code.setAttribute('data-part', 'model-id');
    code.textContent = m.id;

    const metaParts: string[] = [];
    if (m.maxTokens !== null && m.maxTokens > 0) metaParts.push(`${formatSI(m.maxTokens)} ctx`);
    if (m.costShorthand) metaParts.push(m.costShorthand);
    if (m.activeAgents > 0) metaParts.push(`${formatNumber(m.activeAgents)} active`);
    if (m.requestsWindow > 0) metaParts.push(`${formatSI(m.requestsWindow)} req`);
    if (m.tokensWindow > 0) metaParts.push(`${formatSI(m.tokensWindow)} tok`);
    if (m.cacheHitPct !== null) metaParts.push(`${formatPercent(m.cacheHitPct / 100, { maxDecimals: 0 })} cached`);

    info.append(top, code);
    if (metaParts.length > 0) {
      const meta = doc.createElement('span');
      meta.setAttribute('data-part', 'model-meta');
      meta.textContent = metaParts.join(' · ');
      info.append(meta);
    }

    const actions = doc.createElement('div');
    actions.setAttribute('data-part', 'model-actions');

    const agentsQuery = `model:${m.id}`;
    const agentsUrl = `?view=agents&q=${encodeURIComponent(agentsQuery)}`;
    const agentsBtn = doc.createElement('imp-button') as ImpButton;
    agentsBtn.variant = 'ghost';
    agentsBtn.size = 'sm';
    agentsBtn.setAttribute('data-part', 'agents-link');
    agentsBtn.dataset['href'] = agentsUrl;
    agentsBtn.textContent = m.activeAgents > 0 ? `Agents (${formatNumber(m.activeAgents)})` : 'Agents';
    agentsBtn.setAttribute('aria-label', `View agents using ${m.displayName}`);
    agentsBtn.addEventListener('click', () => {
      this.emit<QuotaNavigateDetail>('imp-quota-navigate', {
        url: agentsUrl,
        view: 'agents',
        params: Object.freeze({ view: 'agents', q: agentsQuery }),
        model: m.id,
      });
    });
    actions.append(agentsBtn);

    if (!this.readOnly) {
      const btn = doc.createElement('imp-button') as ImpButton;
      btn.variant = m.isDefault ? 'ghost' : 'outline';
      btn.size = 'sm';
      btn.setAttribute('data-part', 'set-default');
      const off = this.offline;
      btn.disabled = m.isDefault || !m.available || off;
      if (off && !m.isDefault) btn.title = 'Unavailable offline';
      btn.textContent = m.isDefault ? 'Active' : 'Use default';
      btn.setAttribute(
        'aria-label',
        m.isDefault
          ? `${m.displayName} is the default model`
          : off
            ? `Set ${m.displayName} as default model (Unavailable offline)`
            : `Set ${m.displayName} as default model`,
      );
      btn.addEventListener('click', () => {
        if (m.isDefault || !m.available || this.readOnly || this.offline) return;
        this.emit<ModelSetDefaultDetail>('imp-model-set-default', {
          modelId: m.id,
          previousModelId: currentDefault,
        });
      });
      actions.append(btn);
    }

    card.append(info, actions);
    return card;
  }
}

export function defineModelsQuotaDrawer(): typeof ImpModelsQuotaDrawer {
  return defineComponent(IMP_MODELS_QUOTA_DRAWER_TAG, ImpModelsQuotaDrawer);
}

defineModelsQuotaDrawer();
