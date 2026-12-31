import type { DrivableSpec, JsonObject } from '@imp/core/drivable';
import { isElementVisible } from '@imp/core/focus';
import { resolveViewportTier } from '@imp/core/layout';
import { defineBadge } from '@imp/components/badge';
import { type ImpButton, defineButton } from '@imp/components/button';
import '@imp/components/drawer';
import { ImpElement, type PropSpec, defineComponent } from '@imp/components/element';
import { defineIcon } from '@imp/components/icon';
import { defineMeter } from '@imp/components/meter';
import { definePlot } from '@imp/components/plot';
import { type StickySectionsHandle, attachStickySections } from '@imp/components/section';
import { defineTabs } from '@imp/components/tabs';
import {
  IMP_MODELS_QUOTA_DRAWER_TAG,
  MODELS_QUOTA_DETAIL_ID,
  MODELS_QUOTA_DETAIL_MANIFEST,
  QUOTA_OFFLINE_MSG,
  type ModelSetDefaultDetail,
  type ProjectedBucket,
  type QuotaDetailDock,
  type QuotaDetailLayoutMode,
  type QuotaDetailSource,
  type QuotaDrawerShellRefs,
  type QuotaNavigateDetail,
  type QuotaRefreshDetail,
  type QuotaSnapshot,
  type QuotaWindowId,
  type SlotPlotDimKey,
  acquireQuotaDetailDock,
  buildQuotaDrawerDrivable,
  buildQuotaDrawerShell,
  mountModelsQuotaDetail,
  resolveQuotaDetailLayout,
  restoreQuotaDrawerFocus,
} from './quota_model';

export {
  IMP_MODELS_QUOTA_DRAWER_TAG,
  MODELS_QUOTA_DETAIL_ID,
  MODELS_QUOTA_DETAIL_MANIFEST,
  type ModelSetDefaultDetail,
  type QuotaDetailDock,
  type QuotaDetailLayoutMode,
  type QuotaDetailSource,
  acquireQuotaDetailDock,
  mountModelsQuotaDetail,
  resolveQuotaDetailLayout,
};

export class ImpModelsQuotaDrawer extends ImpElement {
  static override readonly props: Readonly<Record<string, PropSpec>> = Object.freeze({
    refreshing: { kind: 'boolean' },
    readOnly: { kind: 'boolean', attr: 'read-only' },
    offline: { kind: 'boolean' },
  });

  declare refreshing: boolean;
  declare readOnly: boolean;
  declare offline: boolean;

  #r: QuotaDrawerShellRefs | null = null;
  #refreshBtn: ImpButton | null = null;
  #c: QuotaSnapshot | null = null;
  #b: string | null = null;
  #d: string | null = null;
  #f: HTMLElement | null = null;
  #m: HTMLElement | null = null;
  #h: SlotPlotDimKey = 'input_tps';
  #n: QuotaWindowId | null = null;
  #st: StickySectionsHandle | null = null;
  #rb: typeof import('./quota_providers.js').renderQuotaDrawerBody | 0 | 1 = 0;

  static #cachedRb: typeof import('./quota_providers.js').renderQuotaDrawerBody | null = null;
  static #preloadPromise: Promise<void> | null = null;

  static preload(): Promise<void> {
    if (ImpModelsQuotaDrawer.#cachedRb) return Promise.resolve();
    if (!ImpModelsQuotaDrawer.#preloadPromise) {
      ImpModelsQuotaDrawer.#preloadPromise = import('./quota_providers.js').then(
        (m) => { ImpModelsQuotaDrawer.#cachedRb = m.renderQuotaDrawerBody; },
        () => { ImpModelsQuotaDrawer.#preloadPromise = null; },
      );
    }
    return ImpModelsQuotaDrawer.#preloadPromise;
  }

  #preload(): void {
    if (ImpModelsQuotaDrawer.#cachedRb) {
      this.#rb = ImpModelsQuotaDrawer.#cachedRb;
      return;
    }
    if (this.#rb !== 0) return;
    this.#rb = 1;
    void ImpModelsQuotaDrawer.preload().then(() => {
      this.#rb = ImpModelsQuotaDrawer.#cachedRb ?? 0;
      if (this.isConnected && this.#c && this.#b && typeof this.#rb === 'function') this.#e();
    });
  }

  setOwnerView(view: HTMLElement | null): void { this.#m = view; }
  connectedMoveCallback(): void { this.#g(); }

  syncDocked(): void {
    const was = this.dataset['paneDocked'] === 'true';
    this.#g();
    if (!was && this.dataset['paneDocked'] === 'true' && this.open && this.#d) this.#o(this.#d);
  }

  get open(): boolean { return Boolean(this.#r?.drawer.open); }
  get bucketKey(): string | null { return this.#b; }
  get focusedModelId(): string | null { return this.#d; }
  get currentBucket(): ProjectedBucket | null {
    return this.#c && this.#b ? this.#c.buckets.find((b) => b.bucketKey === this.#b) ?? null : null;
  }

  inspect(snapshot: QuotaSnapshot, bucketKey: string, focusModelId: string | null = null, opener: HTMLElement | null = null): void {
    const switching = bucketKey !== this.#b || focusModelId !== this.#d;
    this.#c = snapshot;
    this.#b = bucketKey;
    this.#d = focusModelId;
    if (opener) {
      this.#f = opener;
    } else {
      const a = this.ownerDocument.activeElement;
      const out = a instanceof HTMLElement && a !== this.ownerDocument.body && !this.contains(a) ? a : null;
      this.#f = out ?? (switching ? null : this.#f);
    }
    const b = this.currentBucket;
    if (b?.dominantDim) this.#h = b.dominantDim;
    if (this.isConnected) {
      this.#g();
      if (switching && this.#r) this.#r.drawer.scrollTop = 0;
      this.#e();
      this.#r?.drawer.show();
      if (focusModelId) this.#o(focusModelId);
    }
    this.bumpEpoch();
  }

  #g(): void {
    const w = this.ownerDocument.defaultView?.innerWidth ?? 1280;
    const shell = this.closest('[data-widget="workbench.shell"]');
    const sel = `[data-widget-slot="${MODELS_QUOTA_DETAIL_ID}"]`;
    const paneDocked = Boolean(this.closest(sel));
    const hasSlot = paneDocked || Boolean(shell?.querySelector(sel));
    const mobileDocked = Boolean(shell) && resolveViewportTier(w) === 'mobile';
    this.dataset['mobileDocked'] = mobileDocked ? 'true' : 'false';
    this.dataset['paneDocked'] = paneDocked ? 'true' : 'false';
    this.dataset['layout'] = resolveQuotaDetailLayout(w);
    if (hasSlot && !paneDocked) this.dataset['dockPending'] = 'true';
    else delete this.dataset['dockPending'];
    if (this.#r) {
      const nextPin = mobileDocked || hasSlot ? 'docked' : 'none';
      if (this.#r.drawer.pin !== nextPin) this.#r.drawer.pin = nextPin;
    }
    this.#st?.setActive(!(mobileDocked && !paneDocked));
  }

  updateSnapshot(snapshot: QuotaSnapshot): void {
    this.#c = snapshot;
    if (this.isConnected && (this.open || (this.#b !== null && !this.currentBucket))) this.#e();
    this.bumpEpoch();
  }

  close(): void { this.#r?.drawer.close(); }

  protected override setup(signal: AbortSignal): void {
    defineBadge(); defineButton(); defineIcon(); defineMeter(); definePlot(); defineTabs();
    this.#preload();
    if (!this.#r) {
      this.#r = buildQuotaDrawerShell(this);
      this.#refreshBtn = this.#r.refreshBtn;
    }
    this.#st = attachStickySections(this.#r.drawer, { signal });
    signal.addEventListener('abort', () => { this.#st = null; }, { once: true });
    this.#g();
    this.ownerDocument.defaultView?.addEventListener('resize', () => this.#g(), { passive: true, signal });
    this.#r.drawer.addEventListener('imp-close', (ev) => {
      if (ev.target !== this.#r?.drawer) return;
      const prev = this.#f;
      this.#f = null;
      restoreQuotaDrawerFocus(this, () => this.open, isElementVisible, this.#m, prev, this.#b, this.#d);
      this.emit('imp-quota-drawer-close', {
        bucketKey: this.#b,
        reason: (ev as CustomEvent<{ reason?: string }>).detail?.reason ?? 'dismiss',
      });
      this.bumpEpoch();
    }, { signal });
    this.#refreshBtn!.addEventListener('imp-action', () => {
      if (!this.refreshing && !this.offline) this.emit<QuotaRefreshDetail>('imp-quota-refresh', { source: 'drawer' });
    }, { signal });
    this.#r.closeBtn.addEventListener('click', () => this.close(), { signal });
    this.effect(() => {
      const busy = this.refreshing, off = this.offline, rb = this.#refreshBtn;
      if (rb) {
        rb.loading = busy;
        rb.disabled = off;
        const lbl = off ? QUOTA_OFFLINE_MSG : busy ? 'Refreshing quota…' : 'Refresh quota';
        rb.setAttribute('aria-label', lbl);
        rb.title = lbl;
      }
      if (this.#r) this.#r.refText.textContent = busy ? 'Refreshing…' : 'Refresh';
    });
    this.effect(() => {
      const ro = this.readOnly;
      void this.offline;
      this.toggleAttribute('data-read-only', ro);
      if (this.open && this.#c && this.#b) this.#e();
    });
    if (this.#c && this.#b) this.#e();
  }

  protected override drivable(): DrivableSpec<JsonObject> {
    return buildQuotaDrawerDrivable({
      open: () => this.open,
      bucketKey: () => this.#b,
      focusedModelId: () => this.#d,
      currentBucket: () => this.currentBucket,
      defaultModel: () => this.#c?.defaultModel ?? null,
      readOnly: () => this.readOnly,
      offline: () => this.offline,
      close: () => this.close(),
      onSetDefault: (d) => this.emit<ModelSetDefaultDetail>('imp-model-set-default', d),
      onNavigate: (d) => this.emit<QuotaNavigateDetail>('imp-quota-navigate', d),
    });
  }

  #o(modelId: string): void {
    this.#r?.body.querySelector<HTMLElement>(`[data-model-id="${CSS.escape(modelId)}"]`)?.scrollIntoView?.({ block: 'nearest' });
  }

  #e(): void {
    if (!this.#r) return;
    const b = this.currentBucket;
    if (!b || !this.#c) {
      this.#r.header.replaceChildren();
      this.#r.body.replaceChildren();
      return;
    }
    if (typeof this.#rb !== 'function') {
      if (ImpModelsQuotaDrawer.#cachedRb) {
        this.#rb = ImpModelsQuotaDrawer.#cachedRb;
      } else {
        this.#preload();
        return;
      }
    }
    this.#rb({
      doc: this.ownerDocument,
      header: this.#r.header,
      body: this.#r.body,
      scrollEl: this.#r.drawer,
      bucket: b,
      snap: this.#c,
      focusedModelId: this.#d,
      readOnly: this.readOnly,
      offline: this.offline,
      metricWin: this.#n,
      dim: this.#h,
      setMetricWin: (w) => { this.#n = w; },
      setDim: (d) => { this.#h = d; },
      rerender: () => this.#e(),
      onNavigate: (d) => this.emit<QuotaNavigateDetail>('imp-quota-navigate', d),
      onSetDefault: (d) => this.emit<ModelSetDefaultDetail>('imp-model-set-default', d),
    });
    this.#st?.measure();
    if (this.open && this.dataset['mobileDocked'] === 'true' && this.dataset['paneDocked'] === 'false') {
      this.emit('imp-open-change', { open: true });
    }
    if (this.#d) this.#o(this.#d);
  }
}

export function defineModelsQuotaDrawer(): typeof ImpModelsQuotaDrawer {
  return defineComponent(IMP_MODELS_QUOTA_DRAWER_TAG, ImpModelsQuotaDrawer);
}

defineModelsQuotaDrawer();
