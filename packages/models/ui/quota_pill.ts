import type { DrivableSpec, JsonObject } from '@imp/core/drivable';
import { defineBadge } from '@imp/components/badge';
import { type ImpButton, defineButton } from '@imp/components/button';
import { createDialStage, formatDialPctNumber, syncDialStage } from '@imp/components/dial_helpers';
import { ImpElement, type PropSpec, defineComponent } from '@imp/components/element';
import { defineIcon } from '@imp/components/icon';
import { type ListActivateDetail, defineList } from '@imp/components/list';
import { defineMeter } from '@imp/components/meter';
import { defineRow } from '@imp/components/row';
import { resolveAuxOpenKey, resolveAuxPlacement } from '@imp/components/popover';
import '@imp/components/tooltip';
import {
  IMP_MODELS_QUOTA_PILL_TAG,
  QUOTA_OFFLINE_MSG,
  type ProjectedBucket,
  type QuotaAuxViewRow,
  type QuotaAuxViewSnapshot,
  type QuotaDataInput,
  type QuotaMarker,
  type QuotaNavigateDetail,
  type QuotaPillRowEntry,
  type QuotaPillShellRefs,
  type QuotaRefreshDetail,
  type QuotaSnapshot,
  buildQuotaAuxSnapshot,
  buildQuotaPillDrivable,
  buildQuotaPillShell,
  buildQuotaViewUrl,
  evaluateQuotaRisk,
  pluginDial,
  syncQuotaPillDom,
} from './quota_model';

export {
  IMP_MODELS_QUOTA_PILL_TAG,
  type QuotaAuxViewRow,
  type QuotaAuxViewSnapshot,
  type QuotaNavigateDetail,
  type QuotaRefreshDetail,
  buildQuotaAuxSnapshot,
  buildQuotaViewUrl,
  formatDialPctNumber,
};

export class ImpModelsQuotaPill extends ImpElement {
  static override readonly props: Readonly<Record<string, PropSpec>> = Object.freeze({
    refreshing: { kind: 'boolean' },
    disabled: { kind: 'boolean' },
    offline: { kind: 'boolean' },
  });

  declare refreshing: boolean;
  declare disabled: boolean;
  declare offline: boolean;

  #b: QuotaSnapshot = evaluateQuotaRisk({});
  #r: QuotaPillShellRefs | null = null;
  #refreshBtn: ImpButton | null = null;
  #staleRefreshBtn: ImpButton | null = null;
  #e = '';
  #k: QuotaMarker = 'none';
  readonly #d = new Map<string, QuotaPillRowEntry>();

  get snapshot(): QuotaSnapshot { return this.#b; }
  set snapshot(next: QuotaSnapshot) {
    this.#b = next;
    if (this.isConnected) this.#s();
    this.bumpEpoch();
  }

  get popoverOpen(): boolean { return Boolean(this.#r?.popover.open); }
  set popoverOpen(next: boolean) { if (this.#r) this.#r.popover.open = next; }
  get triggerElement(): HTMLButtonElement | null { return this.#r?.trigger ?? null; }

  setData(input: QuotaDataInput, nowMs?: number): QuotaSnapshot {
    const snap = evaluateQuotaRisk(input, {
      ...(nowMs !== undefined ? { nowMs } : {}),
      previous: this.#b.hysteresis,
    });
    this.snapshot = snap;
    return snap;
  }

  openPopover(): void {
    const r = this.#r;
    if (r && !this.disabled) {
      r.popover.placement = resolveAuxPlacement(r.trigger);
      r.popover.show(r.trigger);
    }
  }

  closePopover(): void { this.#r?.popover.hide(); }

  protected override setup(signal: AbortSignal): void {
    defineIcon(); defineBadge(); defineButton(); defineList(); defineMeter(); defineRow();
    if (!this.#r) {
      this.#r = buildQuotaPillShell(
        this,
        createDialStage(this.ownerDocument),
        resolveAuxPlacement(this),
        () => this.#b,
        this.#d,
      );
      this.#r.popover.dataset['impAux'] = 'hover';
      this.#refreshBtn = this.#r.refreshBtn;
      this.#staleRefreshBtn = this.#r.staleRefreshBtn;
    }
    const { trigger, popover, tooltip, list, viewAll } = this.#r;
    popover.trigger = 'hover';
    popover.placement = resolveAuxPlacement(trigger);
    popover.anchor = trigger;
    tooltip.anchor = trigger;

    trigger.addEventListener('click', () => this.#h(), { signal });
    const onEsc = (ev: KeyboardEvent): void => {
      if (ev.key === 'Escape' && popover.open) {
        ev.preventDefault();
        ev.stopPropagation();
        this.closePopover();
        trigger.focus();
      }
    };
    trigger.addEventListener('keydown', (ev) => {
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
    }, { signal });
    popover.addEventListener('keydown', onEsc, { signal });
    popover.addEventListener('imp-open-change', (ev) => {
      if (ev.target !== popover) return;
      const open = popover.open;
      if (open) popover.placement = resolveAuxPlacement(trigger);
      trigger.setAttribute('aria-expanded', open ? 'true' : 'false');
      tooltip.disabled = open || this.disabled;
      this.toggleAttribute('data-open', open);
      this.bumpEpoch();
    }, { signal });

    const reqRefresh = (ev?: Event): void => {
      ev?.stopPropagation();
      if (!this.refreshing && !this.disabled && !this.offline) {
        this.emit<QuotaRefreshDetail>('imp-quota-refresh', { source: 'pill' });
      }
    };
    const stop = (ev: Event): void => ev.stopPropagation();
    this.#refreshBtn!.addEventListener('imp-action', reqRefresh, { signal });
    this.#refreshBtn!.addEventListener('click', stop, { signal });
    this.#staleRefreshBtn!.addEventListener('imp-action', reqRefresh, { signal });
    this.#staleRefreshBtn!.addEventListener('click', stop, { signal });

    list.addEventListener('imp-activate', (ev) => {
      const bucket = (ev as CustomEvent<ListActivateDetail<ProjectedBucket>>).detail?.item;
      if (!bucket || this.disabled) return;
      this.closePopover();
      const pd = pluginDial(bucket, this.#b.pill);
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
    }, { signal });
    viewAll.addEventListener('click', (ev) => { ev.stopPropagation(); this.#h(); }, { signal });

    this.effect(() => {
      const busy = this.refreshing, dis = this.disabled, off = this.offline;
      trigger.disabled = popover.disabled = list.disabled = dis;
      tooltip.disabled = dis || popover.open;
      const rb = this.#refreshBtn!, srb = this.#staleRefreshBtn!;
      rb.loading = srb.loading = busy;
      rb.disabled = srb.disabled = dis || off;
      const lbl = off ? QUOTA_OFFLINE_MSG : busy ? 'Refreshing quota…' : 'Refresh quota';
      rb.setAttribute('aria-label', lbl);
      rb.title = lbl;
      srb.title = off ? QUOTA_OFFLINE_MSG : '';
    });
    this.#s();
  }

  protected override teardown(): void {
    this.#e = '';
    this.#d.clear();
  }

  protected override drivable(): DrivableSpec<JsonObject> {
    return buildQuotaPillDrivable({
      snap: () => this.#b,
      popoverOpen: () => this.popoverOpen,
      refreshing: () => this.refreshing,
      disabled: () => this.disabled,
      offline: () => this.offline,
      openView: () => this.#h(),
      openPopover: () => this.openPopover(),
      closePopover: () => this.closePopover(),
      onRefresh: () => this.emit<QuotaRefreshDetail>('imp-quota-refresh', { source: 'pill' }),
    });
  }

  #h(): void {
    if (this.disabled) return;
    this.closePopover();
    this.emit<QuotaNavigateDetail>('imp-quota-navigate', {
      url: '?view=quota',
      view: 'quota',
      params: Object.freeze({ view: 'quota' }),
    });
  }

  #s(): void {
    if (!this.#r) return;
    const res = syncQuotaPillDom(this, this.#r, this.#b, this.#k, this.#e, this.#d, syncDialStage);
    this.#k = res.marker;
    this.#e = res.sig;
  }
}

export function defineModelsQuotaPill(): typeof ImpModelsQuotaPill {
  return defineComponent(IMP_MODELS_QUOTA_PILL_TAG, ImpModelsQuotaPill);
}

defineModelsQuotaPill();
