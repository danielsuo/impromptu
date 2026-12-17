/** Status indicator dot custom element (`<imp-dot>`). */
export class ImpStatusDot extends HTMLElement {
  static get observedAttributes(): string[] {
    return ['state'];
  }

  connectedCallback(): void {
    this.sync();
  }

  attributeChangedCallback(): void {
    this.sync();
  }

  sync(): void {
    const st = (this.getAttribute('state') || 'idle').trim();
    const prev = this.dataset.impDotState;
    if (prev && prev !== st) this.classList.remove(prev);
    if (!this.classList.contains('imp-dot')) this.classList.add('imp-dot');
    if (st) {
      if (!this.classList.contains(st)) this.classList.add(st);
      if (prev !== st) this.dataset.impDotState = st;
    }
    if (this.getAttribute('aria-hidden') !== 'true') {
      this.setAttribute('aria-hidden', 'true');
    }
  }
}

/** Pill/state badge custom element (`<imp-badge>`). */
export class ImpBadge extends HTMLElement {
  static get observedAttributes(): string[] {
    return ['variant', 'state'];
  }

  connectedCallback(): void {
    this.sync();
  }

  attributeChangedCallback(): void {
    this.sync();
  }

  sync(): void {
    const variant = this.getAttribute('variant') || 'pill';
    const state = (this.getAttribute('state') || '').trim();
    const prev = this.dataset.impBadgeState;
    const isState = variant === 'state';
    if (prev && prev !== state) this.classList.remove(prev);
    if (!this.classList.contains('imp-badge')) this.classList.add('imp-badge');
    if (this.classList.contains('imp-state-pill') !== isState) {
      this.classList.toggle('imp-state-pill', isState);
    }
    if (this.classList.contains('imp-pill') === isState) {
      this.classList.toggle('imp-pill', !isState);
    }
    if (state) {
      if (!this.classList.contains(state)) this.classList.add(state);
      if (prev !== state) this.dataset.impBadgeState = state;
    } else if (prev !== undefined) {
      delete this.dataset.impBadgeState;
    }
  }
}

/**
 * Create a status indicator dot element.
 * @param {string} state Status state name.
 * @return {!HTMLElement} Status dot element.
 */
export function createStatusDot(state: string): ImpStatusDot {
  const el = document.createElement('imp-dot') as ImpStatusDot;
  el.setAttribute('state', state || 'idle');
  return el;
}

/**
 * Create a status or metadata badge pill element.
 * @param {*} text Badge label text.
 * @param {!Object=} opts Optional badge display options.
 * @return {!HTMLElement} Badge element.
 */
export function createBadge(text: unknown, opts: BadgeOptions = {}): ImpBadge {
  const el = document.createElement('imp-badge') as ImpBadge;
  if (opts.variant) el.setAttribute('variant', opts.variant);
  if (opts.state) el.setAttribute('state', opts.state);
  if (opts.title) el.title = opts.title;
  el.textContent = text == null ? '' : String(text);
  return el;
}
