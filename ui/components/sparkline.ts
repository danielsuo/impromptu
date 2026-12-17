const SPARK_SVG_NS = 'http://www.w3.org/2000/svg';

export interface SparklineConfig {
  values: readonly (number | null | undefined)[];
  width?: number;
  height?: number;
  tone?: 'accent' | 'ok' | 'warn' | 'bad';
  label?: string;
  unit?: string;
  explain?: string;
  fill?: boolean;
  showMinMax?: boolean;
  className?: string;
}

/** Pure SVG sparkline custom element (`<imp-sparkline>`) using CSS tokens and honest null handling. */
export class ImpSparkline extends HTMLElement {
  private _built = false;
  private _cfg: SparklineConfig = {values: []};

  connectedCallback(): void {
    if (!this._built) this.render();
  }

  set config(cfg: SparklineConfig) {
    this._cfg = cfg || {values: []};
    this.render();
  }

  get config(): SparklineConfig {
    return this._cfg;
  }

  set values(values: readonly (number | null | undefined)[]) {
    this._cfg = {...this._cfg, values: values || []};
    this.render();
  }

  render(): void {
    this._built = true;
    const cfg = this._cfg;
    const width = Math.max(48, Math.round(cfg.width || 120));
    const height = Math.max(18, Math.round(cfg.height || 28));
    const pad = 2;
    const tone = cfg.tone || 'accent';

    this.className = ['imp-sparkline', `is-${tone}`, cfg.className || '']
      .filter(Boolean)
      .join(' ');
    this.replaceChildren();

    const numeric: Array<{idx: number; val: number}> = [];
    const rawValues = cfg.values || [];
    for (let i = 0; i < rawValues.length; i++) {
      const v = rawValues[i];
      if (typeof v === 'number' && Number.isFinite(v)) {
        numeric.push({idx: i, val: v});
      }
    }

    const svg = document.createElementNS(SPARK_SVG_NS, 'svg');
    svg.setAttribute('viewBox', `0 0 ${width} ${height}`);
    svg.setAttribute('width', String(width));
    svg.setAttribute('height', String(height));
    svg.classList.add('imp-sparkline-svg');
    svg.setAttribute('role', 'img');

    const unitSuffix = cfg.unit ? ` ${cfg.unit}` : '';
    const latest = numeric.length ? numeric[numeric.length - 1].val : null;
    const ariaLabel = cfg.label
      ? latest != null
        ? `${cfg.label}: ${latest}${unitSuffix}`
        : `${cfg.label}: no data`
      : latest != null
        ? `Sparkline latest ${latest}${unitSuffix}`
        : 'Sparkline: no data';
    svg.setAttribute('aria-label', ariaLabel);

    const titleEl = document.createElementNS(SPARK_SVG_NS, 'title');
    titleEl.textContent = cfg.explain
      ? `${ariaLabel} (${cfg.explain})`
      : ariaLabel;
    svg.appendChild(titleEl);

    if (!numeric.length) {
      const line = document.createElementNS(SPARK_SVG_NS, 'line');
      line.setAttribute('x1', String(pad));
      line.setAttribute('x2', String(width - pad));
      line.setAttribute('y1', String(height / 2));
      line.setAttribute('y2', String(height / 2));
      line.classList.add('imp-sparkline-empty-line');
      svg.appendChild(line);
      this.appendChild(svg);
      return;
    }

    let min = numeric[0].val;
    let max = numeric[0].val;
    for (const pt of numeric) {
      if (pt.val < min) min = pt.val;
      if (pt.val > max) max = pt.val;
    }
    const span = max - min || 1;
    const denomX = Math.max(1, rawValues.length - 1);
    const innerW = width - pad * 2;
    const innerH = height - pad * 2;

    const coords = numeric.map((pt) => {
      const x =
        numeric.length === 1 ? width / 2 : pad + (pt.idx / denomX) * innerW;
      const y =
        max === min
          ? height / 2
          : pad + innerH - ((pt.val - min) / span) * innerH;
      return {x: Number(x.toFixed(2)), y: Number(y.toFixed(2))};
    });

    if (cfg.fill && coords.length >= 2) {
      const area = document.createElementNS(SPARK_SVG_NS, 'polygon');
      const pts = [
        `${coords[0].x},${height - pad}`,
        ...coords.map((c) => `${c.x},${c.y}`),
        `${coords[coords.length - 1].x},${height - pad}`,
      ].join(' ');
      area.setAttribute('points', pts);
      area.classList.add('imp-sparkline-area');
      svg.appendChild(area);
    }

    if (coords.length >= 2) {
      const poly = document.createElementNS(SPARK_SVG_NS, 'polyline');
      poly.setAttribute('fill', 'none');
      poly.setAttribute('points', coords.map((c) => `${c.x},${c.y}`).join(' '));
      poly.classList.add('imp-sparkline-line');
      svg.appendChild(poly);
    }

    const last = coords[coords.length - 1];
    const dot = document.createElementNS(SPARK_SVG_NS, 'circle');
    dot.setAttribute('cx', String(last.x));
    dot.setAttribute('cy', String(last.y));
    dot.setAttribute('r', '2.25');
    dot.classList.add('imp-sparkline-dot');
    svg.appendChild(dot);

    this.appendChild(svg);

    if (cfg.showMinMax || cfg.explain) {
      const meta = document.createElement('span');
      meta.className = 'imp-sparkline-meta imp-num';
      const parts: string[] = [];
      if (cfg.showMinMax) {
        parts.push(`min ${min}${unitSuffix} · max ${max}${unitSuffix}`);
      }
      if (cfg.explain) parts.push(cfg.explain);
      meta.textContent = parts.join(' · ');
      this.appendChild(meta);
    }
  }
}

/**
 * Create a pure SVG `<imp-sparkline>` element.
 * @param {!Object} cfg Sparkline configuration options.
 * @return {!ImpSparkline} Sparkline custom element.
 */
export function createSparkline(cfg: SparklineConfig): ImpSparkline {
  const el = document.createElement('imp-sparkline') as ImpSparkline;
  el.config = cfg;
  return el;
}
