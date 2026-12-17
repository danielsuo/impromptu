import {createIcon} from './icon';
import {animateHeight} from './motion';

/** Semantic status banner custom element (`<imp-banner>`). */
export class ImpBanner extends HTMLElement {
  private _built = false;
  private _cfg: BannerConfig = {message: ''};

  connectedCallback(): void {
    this.classList.add('imp-banner');
    if (!this._built) this.render();
  }

  set config(cfg: BannerConfig) {
    this._cfg = cfg || {message: ''};
    this.render();
  }

  get config(): BannerConfig {
    return this._cfg;
  }

  render(): void {
    this._built = true;
    const cfg = this._cfg || {message: ''};
    const tone: BannerTone =
      cfg.tone === 'ok' || cfg.tone === 'warn' || cfg.tone === 'bad'
        ? cfg.tone
        : 'info';

    this.classList.add('imp-banner');
    this.classList.remove('is-info', 'is-ok', 'is-warn', 'is-bad');
    this.classList.add(`is-${tone}`);
    this.setAttribute(
      'role',
      tone === 'bad' || tone === 'warn' ? 'alert' : 'status',
    );
    this.setAttribute(
      'aria-live',
      tone === 'bad' || tone === 'warn' ? 'assertive' : 'polite',
    );

    const iconName: IconName =
      tone === 'ok'
        ? 'check'
        : tone === 'warn'
          ? 'warn'
          : tone === 'bad'
            ? 'error'
            : 'info';

    this.replaceChildren();
    const iconWrap = document.createElement('span');
    iconWrap.className = 'imp-banner-icon';
    iconWrap.appendChild(createIcon(iconName, 16));
    this.appendChild(iconWrap);

    const body = document.createElement('div');
    body.className = 'imp-banner-body';
    if (cfg.title) {
      const t = document.createElement('div');
      t.className = 'imp-banner-title';
      t.textContent = String(cfg.title);
      body.appendChild(t);
    }
    const msg = document.createElement('div');
    msg.className = 'imp-banner-msg';
    if (cfg.message instanceof Node) {
      msg.appendChild(cfg.message);
    } else {
      msg.textContent = String(cfg.message || '');
    }
    body.appendChild(msg);
    this.appendChild(body);

    if (cfg.actionLabel && typeof cfg.onAction === 'function') {
      const act = document.createElement('button');
      act.type = 'button';
      act.className = 'imp-banner-action';
      act.textContent = String(cfg.actionLabel);
      act.onclick = () => cfg.onAction?.();
      this.appendChild(act);
    }

    if (cfg.dismissible) {
      const closeBtn = document.createElement('button');
      closeBtn.type = 'button';
      closeBtn.className = 'imp-banner-dismiss';
      closeBtn.setAttribute('aria-label', 'Dismiss notice');
      closeBtn.appendChild(createIcon('close', 14));
      closeBtn.onclick = () => {
        if (this.isConnected) {
          void animateHeight(this, false, {
            durationMs: 160,
            onComplete: () => cfg.onDismiss?.(),
          });
        } else {
          this.hidden = true;
          cfg.onDismiss?.();
        }
      };
      this.appendChild(closeBtn);
    }
  }
}

/**
 * Create a semantic inline banner (`info`, `ok`, `warn`, `bad`).
 * @param {!Object} cfg Banner configuration options.
 * @return {!ImpBanner} Banner custom element.
 */
export function createBanner(cfg: BannerConfig): ImpBanner {
  const el = document.createElement('imp-banner') as ImpBanner;
  el.config = cfg;
  return el;
}
