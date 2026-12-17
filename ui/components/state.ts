import {animateHeight} from './motion';

/**
 * Create a 1.75px-stroke SVG icon from path strings.
 * @param {!Array<string>} paths SVG path strings.
 * @param {string=} cls Optional CSS class name.
 * @return {!SVGSVGElement} Created SVG element.
 */
function impStateMakeSvg(paths: string[], cls = ''): SVGSVGElement {
  const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  svg.setAttribute('viewBox', '0 0 24 24');
  svg.setAttribute('width', '16');
  svg.setAttribute('height', '16');
  svg.setAttribute('fill', 'none');
  svg.setAttribute('stroke', 'currentColor');
  svg.setAttribute('stroke-width', '1.75');
  svg.setAttribute('stroke-linecap', 'round');
  svg.setAttribute('stroke-linejoin', 'round');
  svg.setAttribute('aria-hidden', 'true');
  if (cls) svg.setAttribute('class', cls);
  for (const d of paths) {
    const p = document.createElementNS('http://www.w3.org/2000/svg', 'path');
    p.setAttribute('d', d);
    svg.appendChild(p);
  }
  return svg;
}

/** Collapsible hairline section custom element (`<imp-section>`). */
export class ImpSection extends HTMLElement {
  private _built = false;
  private _cfg: SectionConfig = {title: ''};
  private _collapsed = false;
  private _toggleBtn: HTMLButtonElement | null = null;
  private _bodyEl: HTMLDivElement | null = null;

  connectedCallback(): void {
    if (!this._built) this.render();
  }

  set config(cfg: SectionConfig) {
    this._cfg = cfg || {title: ''};
    this._collapsed = Boolean(this._cfg.collapsed);
    this.render();
  }

  get config(): SectionConfig {
    return this._cfg;
  }

  get bodyEl(): HTMLDivElement | null {
    return this._bodyEl;
  }

  setCollapsed(collapsed: boolean, animate = false): void {
    this._collapsed = Boolean(collapsed);
    this.classList.toggle('is-collapsed', this._collapsed);
    if (this._toggleBtn) {
      this._toggleBtn.setAttribute(
        'aria-expanded',
        this._collapsed ? 'false' : 'true',
      );
    }
    if (this._bodyEl) {
      if (animate && this.isConnected) {
        void animateHeight(this._bodyEl, !this._collapsed, {durationMs: 185});
      } else {
        this._bodyEl.hidden = this._collapsed;
      }
    }
  }

  render(): void {
    this._built = true;
    const cfg = this._cfg || {title: ''};
    const collapsible = cfg.collapsible !== false;
    this.innerHTML = '';
    this.classList.add('imp-section');
    this.classList.toggle('is-collapsed', this._collapsed);

    const hdr = document.createElement('div');
    hdr.className = 'imp-section-hdr';

    if (collapsible) {
      const tog = document.createElement('button');
      tog.type = 'button';
      tog.className = 'imp-section-toggle';
      tog.setAttribute('aria-expanded', this._collapsed ? 'false' : 'true');
      tog.appendChild(impStateMakeSvg(['m6 9 6 6 6-6'], 'imp-section-chev'));
      const ttl = document.createElement('span');
      ttl.className = 'imp-section-title';
      ttl.textContent = cfg.title || '';
      tog.appendChild(ttl);
      tog.onclick = () => {
        this.setCollapsed(!this._collapsed, true);
        if (typeof cfg.onToggle === 'function') cfg.onToggle(this._collapsed);
      };
      this._toggleBtn = tog;
      hdr.appendChild(tog);
    } else {
      this._toggleBtn = null;
      const ttl = document.createElement('span');
      ttl.className = 'imp-section-title';
      ttl.textContent = cfg.title || '';
      hdr.appendChild(ttl);
    }

    if (cfg.count !== undefined && cfg.count !== null && cfg.count !== '') {
      const cnt = document.createElement('span');
      cnt.className = 'imp-badge imp-num';
      cnt.textContent = String(cfg.count);
      hdr.appendChild(cnt);
    }
    if (cfg.badge) hdr.appendChild(cfg.badge);

    const actions = (cfg.actions || []).filter((a): a is Node => Boolean(a));
    if (actions.length) {
      const sp = document.createElement('span');
      sp.className = 'imp-spacer';
      hdr.appendChild(sp);
      const actWrap = document.createElement('div');
      actWrap.className = 'imp-section-actions';
      for (const a of actions) actWrap.appendChild(a);
      hdr.appendChild(actWrap);
    }

    const body = document.createElement('div');
    body.className = 'imp-section-body';
    body.hidden = this._collapsed;
    if (cfg.content) body.appendChild(cfg.content);
    this._bodyEl = body;

    this.append(hdr, body);
  }
}

/**
 * Create a collapsible hairline section element (`<imp-section>`).
 * @param {!Object} cfg Section configuration.
 * @return {!ImpSection} Section custom element.
 */
export function createSection(cfg: SectionConfig): ImpSection {
  const el = document.createElement('imp-section') as ImpSection;
  el.config = cfg;
  return el;
}

/** Responsive tabular-numeric KPI summary strip custom element (`<imp-kpi-strip>`). */
export class ImpKpiStrip extends HTMLElement {
  private _built = false;
  private _cfg: KpiStripConfig = {items: []};

  connectedCallback(): void {
    if (!this._built) this.render();
  }

  set config(cfg: KpiStripConfig) {
    this._cfg = cfg || {items: []};
    this.render();
  }

  render(): void {
    this._built = true;
    this.innerHTML = '';
    this.classList.add('imp-kpi-strip');
    for (const item of this._cfg.items || []) {
      const interactive = typeof item.onClick === 'function';
      const cell = document.createElement(interactive ? 'button' : 'div');
      if (cell instanceof HTMLButtonElement) cell.type = 'button';
      const tone =
        item.tone && item.tone !== 'default' ? ` is-${item.tone}` : '';
      cell.className = `imp-kpi-item${interactive ? ' interactive' : ''}${tone}`;
      if (item.title) cell.title = item.title;
      if (interactive && item.onClick) cell.onclick = item.onClick;

      const lbl = document.createElement('span');
      lbl.className = 'imp-kpi-label';
      lbl.textContent = item.label;

      const val = document.createElement('span');
      val.className = 'imp-kpi-val imp-num';
      val.textContent = String(item.value);

      cell.append(lbl, val);
      if (item.delta) {
        const d = document.createElement('span');
        d.className = 'imp-kpi-delta imp-num';
        d.textContent = item.delta;
        cell.appendChild(d);
      }
      this.appendChild(cell);
    }
  }
}

/**
 * Create a responsive KPI strip element (`<imp-kpi-strip>`).
 * @param {!Object} cfg KPI strip configuration.
 * @return {!ImpKpiStrip} KPI strip custom element.
 */
export function createKpiStrip(cfg: KpiStripConfig): ImpKpiStrip {
  const el = document.createElement('imp-kpi-strip') as ImpKpiStrip;
  el.config = cfg;
  return el;
}

/** Unified empty, loading, info, and error state card (`<imp-state-card>`). */
export class ImpStateCard extends HTMLElement {
  private _built = false;
  private _cfg: StateCardConfig = {state: 'empty', title: ''};

  connectedCallback(): void {
    if (!this._built) this.render();
  }

  set config(cfg: StateCardConfig) {
    this._cfg = cfg || {state: 'empty', title: ''};
    this.render();
  }

  render(): void {
    this._built = true;
    const cfg = this._cfg || {state: 'empty', title: ''};
    const st = cfg.state || 'empty';
    this.innerHTML = '';
    this.className = `imp-state-card is-${st}`;
    this.setAttribute('role', st === 'error' ? 'alert' : 'status');

    const iconPaths =
      st === 'error'
        ? [
            'M12 9v4',
            'M12 17h.01',
            'M10.29 3.86 1.82 18a2 2 0 0 0 1.71 3h16.94a2 2 0 0 0 1.71-3L13.71 3.86a2 2 0 0 0-3.42 0Z',
          ]
        : st === 'loading'
          ? ['M21 12a9 9 0 1 1-6.219-8.56']
          : [
              'M3 7v10a2 2 0 0 0 2 2h14a2 2 0 0 0 2-2V9a2 2 0 0 0-2-2h-6l-2-2H5a2 2 0 0 0-2 2Z',
            ];

    const iconWrap = document.createElement('span');
    iconWrap.className = 'imp-state-icon';
    iconWrap.appendChild(
      impStateMakeSvg(iconPaths, st === 'loading' ? 'is-spin' : ''),
    );

    const body = document.createElement('div');
    body.className = 'imp-state-body';
    const ttl = document.createElement('div');
    ttl.className = 'imp-state-title';
    ttl.textContent = cfg.title || '';
    body.appendChild(ttl);

    if (cfg.message) {
      const msg = document.createElement('div');
      msg.className = 'imp-state-msg';
      msg.textContent = cfg.message;
      body.appendChild(msg);
    }

    this.append(iconWrap, body);

    if (cfg.actionLabel && typeof cfg.onAction === 'function') {
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'imp-btn imp-state-action';
      btn.textContent = cfg.actionLabel;
      btn.onclick = cfg.onAction;
      this.appendChild(btn);
    }
  }
}

/**
 * Create a unified empty or error state card (`<imp-state-card>`).
 * @param {!Object} cfg State card configuration.
 * @return {!ImpStateCard} State card custom element.
 */
export function createStateCard(cfg: StateCardConfig): ImpStateCard {
  const el = document.createElement('imp-state-card') as ImpStateCard;
  el.config = cfg;
  return el;
}

/** Loading skeleton placeholder custom element (`<imp-skeleton>`). */
export class ImpSkeleton extends HTMLElement {
  private _built = false;
  private _cfg: SkeletonConfig = {};

  connectedCallback(): void {
    if (!this._built) this.render();
  }

  set config(cfg: SkeletonConfig) {
    this._cfg = cfg || {};
    this.render();
  }

  render(): void {
    this._built = true;
    const variant = this._cfg.variant || 'list';
    const count = Math.max(1, Math.min(12, Number(this._cfg.lines) || 3));
    this.innerHTML = '';
    this.classList.add('imp-skeleton');
    this.classList.remove('is-list', 'is-chart', 'is-kv');
    this.classList.add(`is-${variant}`);
    this.setAttribute('aria-hidden', 'true');

    if (variant === 'chart') {
      const bar = document.createElement('div');
      bar.className = 'imp-skel-block is-chart';
      this.appendChild(bar);
      return;
    }

    if (variant === 'kv') {
      for (let i = 0; i < count; i++) {
        const row = document.createElement('div');
        row.className = 'imp-skel-kv-row';
        const k = document.createElement('span');
        k.className = 'imp-skel-line is-key';
        const v = document.createElement('span');
        v.className = 'imp-skel-line is-val';
        row.append(k, v);
        this.appendChild(row);
      }
      return;
    }

    for (let i = 0; i < count; i++) {
      const line = document.createElement('div');
      line.className = `imp-skel-line${i === count - 1 && count > 1 ? ' is-short' : ''}`;
      this.appendChild(line);
    }
  }
}

/**
 * Create a loading skeleton placeholder (`<imp-skeleton>`).
 * @param {!Object=} cfg Skeleton options (`variant`, `lines`).
 * @return {!ImpSkeleton} Skeleton custom element.
 */
export function createSkeleton(cfg: SkeletonConfig = {}): ImpSkeleton {
  const el = document.createElement('imp-skeleton') as ImpSkeleton;
  el.config = cfg;
  return el;
}
