import {createButton} from '@imp/components';
import type {
  ObsModelsDataApi,
  ObsModelsUiPrimitives,
  ObsQuotaSample,
} from './obs_types';

/** Registers the Models & Quota Observatory sparkline and UI primitives. */
export function initObsSparkline(): void {
  const D = (): ObsModelsDataApi =>
    (window as unknown as { __IMP_MODELS_DATA: ObsModelsDataApi }).__IMP_MODELS_DATA;
  const SVG_NS = 'http://www.w3.org/2000/svg';

  function mkBtn(label: string, onClick: (e?: MouseEvent) => void, cls = 'mobs-btn', disabled = false): HTMLElement {
    const isPrimary = cls.includes('mobs-btn-primary');
    const isXs = cls.includes('mobs-btn-xs');
    return createButton({
      label,
      variant: isPrimary ? 'filled' : 'outlined',
      size: isXs ? 'sm' : 'md',
      className: cls,
      disabled,
      onClick,
    });
  }

  function mkStatus(label: string, cls = 'mobs-status', titleText = '', dot = true): HTMLElement {
    const state =
      cls.includes('is-live')
        ? 'ok'
        : cls.includes('is-bad')
          ? 'bad'
          : cls.includes('is-warn')
            ? 'warn'
            : 'idle';
    const badge = document.createElement('span');
    badge.className = `imp-badge imp-state-pill ${state}${cls ? ` ${cls}` : ''}${dot ? ' mobs-status-with-dot' : ''}`;
    if (titleText) badge.title = titleText;
    badge.textContent = label;
    return badge;
  }

  function renderSparklineSvg(
    samples: ObsQuotaSample[],
    fallbackPct: number | null,
    noLimit: boolean,
    muted = false,
  ): SVGSVGElement {
    const svg = document.createElementNS(SVG_NS, 'svg');
    svg.setAttribute('class', 'mobs-sparkline');
    svg.setAttribute('viewBox', '0 0 120 26');
    svg.setAttribute('preserveAspectRatio', 'xMidYMid meet');
    svg.setAttribute('aria-label', '24h remaining % headroom sparkline');

    const title = document.createElementNS(SVG_NS, 'title');
    if (noLimit) {
      title.textContent = muted ? 'Bucket unmetered (model currently unavailable)' : '24h remaining %: Unmetered (NO_LIMIT)';
      svg.appendChild(title);
      const line = document.createElementNS(SVG_NS, 'line');
      line.setAttribute('x1', '2');
      line.setAttribute('y1', '4');
      line.setAttribute('x2', '118');
      line.setAttribute('y2', '4');
      line.setAttribute('stroke', muted ? 'var(--muted)' : 'var(--ok)');
      line.setAttribute('stroke-width', '2');
      if (muted) line.setAttribute('stroke-dasharray', '3 3');
      svg.appendChild(line);
      return svg;
    }

    const pts = samples.filter((s) => s.remainingPct != null).sort((a, b) => a.tsMs - b.tsMs);
    if (pts.length >= 2) {
      const minTs = pts[0].tsMs;
      const span = Math.max(1, pts[pts.length - 1].tsMs - minTs);
      const coords = pts.map((p) => {
        const x = 2 + ((p.tsMs - minTs) / span) * 116;
        const pct = Math.max(0, Math.min(100, p.remainingPct ?? 0));
        const y = 24 - (pct / 100) * 21;
        return { x: Number(x.toFixed(1)), y: Number(y.toFixed(1)), pct };
      });
      const lastPct = coords[coords.length - 1].pct;
      const minPct = Math.min(...coords.map((c) => c.pct));
      const maxPct = Math.max(...coords.map((c) => c.pct));
      const stroke = muted ? 'var(--muted)' : D().barColor(lastPct, false);
      title.textContent = `24h remaining %: ${lastPct.toFixed(1)}% now (${minPct.toFixed(1)}%–${maxPct.toFixed(1)}% over ${pts.length} samples)`;
      svg.appendChild(title);

      const mid = document.createElementNS(SVG_NS, 'line');
      mid.setAttribute('x1', '2');
      mid.setAttribute('y1', '13.5');
      mid.setAttribute('x2', '118');
      mid.setAttribute('y2', '13.5');
      mid.setAttribute('stroke', 'var(--imp-hairline, var(--bd))');
      mid.setAttribute('stroke-width', '1');
      mid.setAttribute('stroke-dasharray', '2 2');
      svg.appendChild(mid);

      const area = document.createElementNS(SVG_NS, 'polygon');
      const polyPts = coords.map((c) => `${c.x},${c.y}`).join(' ');
      area.setAttribute('points', `2,24 ${polyPts} 118,24`);
      area.setAttribute('fill', stroke);
      area.setAttribute('fill-opacity', muted ? '0.08' : '0.16');
      svg.appendChild(area);

      const line = document.createElementNS(SVG_NS, 'polyline');
      line.setAttribute('fill', 'none');
      line.setAttribute('stroke', stroke);
      line.setAttribute('stroke-width', '1.8');
      line.setAttribute('points', polyPts);
      svg.appendChild(line);

      const dot = document.createElementNS(SVG_NS, 'circle');
      const last = coords[coords.length - 1];
      dot.setAttribute('cx', String(last.x));
      dot.setAttribute('cy', String(last.y));
      dot.setAttribute('r', '2.3');
      dot.setAttribute('fill', stroke);
      svg.appendChild(dot);
      return svg;
    }

    const pct = fallbackPct ?? (pts.length === 1 ? pts[0].remainingPct : null);
    const y = pct != null ? Number((24 - (Math.max(0, Math.min(100, pct)) / 100) * 21).toFixed(1)) : 14;
    title.textContent = pct != null && !muted ? `24h remaining %: ${pct.toFixed(1)}% (No 24h history)` : 'No 24h quota samples yet';
    svg.appendChild(title);
    const base = document.createElementNS(SVG_NS, 'line');
    base.setAttribute('x1', '2');
    base.setAttribute('y1', String(y));
    base.setAttribute('x2', '118');
    base.setAttribute('y2', String(y));
    base.setAttribute('stroke', muted ? 'var(--muted)' : D().barColor(pct, false));
    base.setAttribute('stroke-width', '1.5');
    base.setAttribute('stroke-dasharray', '3 3');
    svg.appendChild(base);
    return svg;
  }

  const g = window as unknown as { __IMP_MODELS_UI?: ObsModelsUiPrimitives };
  g.__IMP_MODELS_UI = { mkBtn, mkStatus, renderSparklineSvg };

}
