import {createBadge} from './badge';
import {createButton} from './button';

export interface ProposalBarConfig {
  title?: string;
  summary?: string;
  provenance?: string;
  capabilities?: readonly string[];
  pinned?: boolean;
  hasUndo?: boolean;
  busy?: boolean;
  onKeep?: () => void;
  onPin?: () => void;
  onRefine?: () => void;
  onUndo?: () => void;
  onSaveAsSkill?: () => void;
  className?: string;
}

/**
 * Quiet provenance + capability badge + `[Keep] [Pin] [Refine] [Undo] [Save as Skill]` bar (`<imp-proposal-bar>`).
 */
export class ImpProposalBar extends HTMLElement {
  private _built = false;
  private _cfg: ProposalBarConfig = {};

  connectedCallback(): void {
    if (!this._built) this.render();
  }

  set config(cfg: ProposalBarConfig) {
    this._cfg = cfg || {};
    this.render();
  }

  get config(): ProposalBarConfig {
    return this._cfg;
  }

  render(): void {
    this._built = true;
    const cfg = this._cfg;
    this.className = ['imp-proposal-bar', cfg.className || '']
      .filter(Boolean)
      .join(' ');
    this.setAttribute('role', 'region');
    this.setAttribute('aria-label', cfg.title || 'Generated surface controls');
    this.replaceChildren();

    const meta = document.createElement('div');
    meta.className = 'imp-proposal-meta';

    const prov = document.createElement('span');
    prov.className = 'imp-proposal-provenance';
    prov.textContent = cfg.provenance || 'Proposed surface';
    meta.appendChild(prov);

    if (cfg.summary) {
      const sum = document.createElement('span');
      sum.className = 'imp-proposal-summary';
      sum.textContent = cfg.summary;
      meta.appendChild(sum);
    }

    if (cfg.capabilities && cfg.capabilities.length) {
      const caps = document.createElement('div');
      caps.className = 'imp-proposal-caps';
      for (const cap of cfg.capabilities) {
        const badge = createBadge({label: cap});
        badge.dataset.capability = cap;
        caps.appendChild(badge);
      }
      meta.appendChild(caps);
    }

    const actions = document.createElement('div');
    actions.className = 'imp-proposal-actions';
    const disabled = Boolean(cfg.busy);

    if (typeof cfg.onKeep === 'function') {
      const btn = createButton({
        label: 'Keep',
        size: 'sm',
        variant: 'filled',
        disabled,
        onClick: () => cfg.onKeep?.(),
      });
      btn.dataset.proposalAction = 'keep';
      actions.appendChild(btn);
    }
    if (typeof cfg.onPin === 'function') {
      const btn = createButton({
        label: cfg.pinned ? 'Pinned' : 'Pin',
        size: 'sm',
        variant: 'tonal',
        pressed: Boolean(cfg.pinned),
        disabled,
        onClick: () => cfg.onPin?.(),
      });
      btn.dataset.proposalAction = 'pin';
      actions.appendChild(btn);
    }
    if (typeof cfg.onRefine === 'function') {
      const btn = createButton({
        label: 'Refine',
        size: 'sm',
        variant: 'outlined',
        disabled,
        onClick: () => cfg.onRefine?.(),
      });
      btn.dataset.proposalAction = 'refine';
      actions.appendChild(btn);
    }
    if (typeof cfg.onUndo === 'function' && cfg.hasUndo !== false) {
      const btn = createButton({
        label: 'Undo',
        size: 'sm',
        variant: 'ghost',
        disabled,
        onClick: () => cfg.onUndo?.(),
      });
      btn.dataset.proposalAction = 'undo';
      actions.appendChild(btn);
    }
    if (typeof cfg.onSaveAsSkill === 'function') {
      const btn = createButton({
        label: 'Save as Skill',
        size: 'sm',
        variant: 'outlined',
        disabled,
        onClick: () => cfg.onSaveAsSkill?.(),
      });
      btn.dataset.proposalAction = 'save-skill';
      actions.appendChild(btn);
    }

    this.append(meta, actions);
  }
}

/**
 * Create an `<imp-proposal-bar>` primitive for generated surface provenance and actions.
 * @param {!Object} cfg Proposal bar configuration options.
 * @return {!ImpProposalBar} Proposal bar custom element.
 */
export function createProposalBar(cfg: ProposalBarConfig): ImpProposalBar {
  const el = document.createElement('imp-proposal-bar') as ImpProposalBar;
  el.config = cfg;
  return el;
}
