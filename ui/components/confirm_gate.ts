import {createBadge} from './badge';
import {createBanner} from './banner';
import {createButton} from './button';
import {createDetailKV} from './detail_kv';
import {createPopup, type ImpPopup} from './popup';

export interface ConfirmGateConfig {
  id?: string;
  title: string;
  summary: string;
  bannerTitle?: string;
  target?: string;
  actionLabel?: string;
  cancelLabel?: string;
  confirmAction?: string;
  cancelAction?: string;
  popupAttrs?: Record<string, string>;
  tone?: 'warn' | 'bad';
  capabilities?: readonly string[];
  details?: DetailKVPair[];
  open?: boolean;
  onConfirm?: () => void | Promise<void>;
  onCancel?: () => void;
}

/**
 * Parent-owned One-Way door confirmation modal (`<imp-confirm-gate>`).
 * Renders action blast radius, target, and capabilities via `<imp-popup>` + `<imp-banner>`.
 */
export class ImpConfirmGate extends HTMLElement {
  private _built = false;
  private _cfg: ConfirmGateConfig = {title: 'Confirm action', summary: ''};
  private _popup: ImpPopup | null = null;
  private _settled = false;

  connectedCallback(): void {
    if (!this._built) this.render();
  }

  disconnectedCallback(): void {
    this._popup = null;
  }

  set config(cfg: ConfirmGateConfig) {
    this._cfg = cfg || this._cfg;
    this._settled = false;
    this.render();
  }

  get config(): ConfirmGateConfig {
    return this._cfg;
  }

  open(): void {
    this._settled = false;
    if (!this._built) this.render();
    this._popup?.open();
  }

  close(): void {
    this._popup?.close();
  }

  render(): void {
    this._built = true;
    const cfg = this._cfg;
    this.className = 'imp-confirm-gate';
    this.replaceChildren();

    const tone = cfg.tone || 'warn';
    const body = document.createElement('div');
    body.className = 'imp-confirm-gate-body';

    const banner = createBanner({
      tone,
      title: cfg.bannerTitle ?? 'One-way action requires confirmation',
      message: cfg.summary || 'This operation cannot be automatically undone.',
    });
    body.appendChild(banner);

    const pairs: DetailKVPair[] = [];
    if (cfg.target) pairs.push(['Target', cfg.target]);
    if (cfg.details && cfg.details.length) {
      for (const pair of cfg.details) pairs.push(pair);
    }
    if (pairs.length) {
      body.appendChild(createDetailKV(pairs));
    }

    if (cfg.capabilities && cfg.capabilities.length) {
      const capWrap = document.createElement('div');
      capWrap.className = 'imp-confirm-gate-caps';
      for (const cap of cfg.capabilities) {
        const badge = createBadge(cap, {
          variant: 'state',
          state: tone === 'bad' ? 'offline' : 'stale',
        });
        badge.dataset.capability = cap;
        capWrap.appendChild(badge);
      }
      body.appendChild(capWrap);
    }

    const footer = document.createElement('div');
    footer.className = 'imp-confirm-gate-actions';

    const cancelBtn = createButton({
      label: cfg.cancelLabel || 'Cancel',
      variant: 'outlined',
      onClick: () => {
        if (this._settled) return;
        this._settled = true;
        this._popup?.close();
        cfg.onCancel?.();
      },
    });
    cancelBtn.dataset.confirmGateCancel = '1';
    if (cfg.cancelAction) {
      (cancelBtn.buttonElement || cancelBtn).setAttribute(
        'data-action',
        cfg.cancelAction,
      );
    }

    const confirmBtn = createButton({
      label: cfg.actionLabel || 'Confirm',
      variant: tone === 'bad' ? 'danger' : 'filled',
      onClick: () => {
        if (this._settled) return;
        this._settled = true;
        this._popup?.close();
        void cfg.onConfirm?.();
      },
    });
    confirmBtn.dataset.confirmGateConfirm = '1';
    if (cfg.confirmAction) {
      (confirmBtn.buttonElement || confirmBtn).setAttribute(
        'data-action',
        cfg.confirmAction,
      );
    }

    footer.append(cancelBtn, confirmBtn);
    body.appendChild(footer);

    const popup = createPopup({
      id: cfg.id,
      title: cfg.title || 'Confirm action',
      variant: tone === 'bad' ? 'danger' : 'modal',
      open: cfg.open !== false,
      className: 'imp-confirm-gate-popup',
      content: body,
      onClose: () => {
        if (this._settled) return;
        this._settled = true;
        cfg.onCancel?.();
      },
    });
    popup.setAttribute('data-confirm-gate', '1');
    if (cfg.popupAttrs) {
      for (const [attr, val] of Object.entries(cfg.popupAttrs)) {
        popup.setAttribute(attr, val);
      }
    }
    this._popup = popup;
    this.appendChild(popup);
  }
}

/**
 * Create a parent-owned `<imp-confirm-gate>` element.
 * @param {!Object} cfg Confirmation gate configuration.
 * @return {!ImpConfirmGate} Confirm gate custom element.
 */
export function createConfirmGate(cfg: ConfirmGateConfig): ImpConfirmGate {
  const el = document.createElement('imp-confirm-gate') as ImpConfirmGate;
  el.config = cfg;
  return el;
}

/**
 * Mount and open a One-Way confirmation gate in the current parent document,
 * resolving `true` only if the user explicitly confirms.
 * @param {!Object} cfg Confirmation gate configuration.
 * @return {!Promise<boolean>} Resolution promise (`true` = confirmed, `false` = cancelled).
 */
export function openConfirmGate(
  cfg: Omit<ConfirmGateConfig, 'open' | 'onConfirm' | 'onCancel'>,
): Promise<boolean> {
  if (typeof document === 'undefined' || !document.body) {
    return Promise.resolve(false);
  }
  if (cfg.id) {
    const stale = document.getElementById(cfg.id);
    if (stale) (stale.closest('imp-confirm-gate') || stale).remove();
  }
  return new Promise<boolean>((resolve) => {
    let done = false;
    const host = createConfirmGate({
      ...cfg,
      open: true,
      onConfirm: () => {
        if (done) return;
        done = true;
        resolve(true);
        window.setTimeout(() => host.remove(), 220);
      },
      onCancel: () => {
        if (done) return;
        done = true;
        resolve(false);
        window.setTimeout(() => host.remove(), 220);
      },
    });
    document.body.appendChild(host);
  });
}
