const PLUGIN_GRAPH_CSS_ID = 'imp-plugin-graph-css';

const PLUGIN_GRAPH_CSS = `@layer widgets {
  .pg-shell { display: flex; flex-direction: column; gap: var(--imp-space-2); }
  .pg-toolbar { display: flex; flex-wrap: wrap; align-items: center; gap: var(--imp-space-2); }
  .pg-filter-bar { display: flex; flex-wrap: wrap; align-items: center; gap: var(--imp-space-2); }
  .pg-health-strip {
    display: flex; flex-wrap: wrap; align-items: center; gap: 6px;
    padding: 6px 8px; border-radius: var(--imp-radius-md);
    background: var(--imp-surface-low, var(--soft));
    border: 1px solid var(--imp-hairline, var(--bd));
  }
  .pg-health-pill {
    display: inline-flex; align-items: center; gap: 5px;
    padding: 3px 8px; border-radius: var(--imp-radius-pill, 999px);
    font-size: var(--imp-fs-xs); font-family: ui-monospace, monospace;
    border: 1px solid var(--imp-hairline, var(--bd));
    background: var(--imp-surface-base, var(--surface)); color: var(--fg);
    cursor: pointer;
  }
  .pg-health-pill[data-passed="1"] { border-color: color-mix(in oklch, var(--ok) 45%, transparent); }
  .pg-health-pill[data-passed="0"] {
    border-color: color-mix(in oklch, var(--bad) 60%, transparent);
    color: var(--bad); font-weight: 600;
  }
  .pg-health-dot { width: 7px; height: 7px; border-radius: 50%; display: inline-block; background: var(--ok); }
  .pg-health-pill[data-passed="0"] .pg-health-dot { background: var(--bad); }
  .pg-health-actions { margin-left: auto; display: inline-flex; align-items: center; gap: 6px; }
  .pg-kind-select {
    padding: 4px 8px; font-size: var(--imp-fs-xs);
    border-radius: var(--imp-radius-md); border: 1px solid var(--imp-hairline-strong, var(--bd));
    background: var(--imp-surface-base, var(--soft)); color: var(--fg);
  }
  .pg-zoom-group { display: inline-flex; align-items: center; gap: 4px; margin-left: auto; }
  .pg-legend {
    display: flex; flex-wrap: wrap; align-items: center; gap: var(--imp-space-2) var(--imp-space-3);
    font-size: var(--imp-fs-xs); color: var(--muted);
    padding: var(--imp-space-1) var(--imp-space-2);
    border-radius: var(--imp-radius-sm); background: var(--imp-surface-low, var(--soft));
  }
  .pg-legend-item { display: inline-flex; align-items: center; gap: 5px; }
  .pg-legend-swatch { width: 10px; height: 3px; border-radius: 2px; display: inline-block; }
  .pg-legend-swatch.is-bus { background: var(--accent); }
  .pg-legend-swatch.is-tbl { background: var(--warn); }
  .pg-legend-swatch.is-cap { background: var(--ok); }
  .pg-legend-swatch.is-state { background: color-mix(in oklch, var(--accent) 55%, var(--warn)); }
  .pg-legend-swatch.is-bad { background: var(--bad); }
  .pg-search {
    min-width: 170px; flex: 0 1 240px; padding: 4px 10px; font-size: var(--imp-fs-xs);
    border-radius: var(--imp-radius-md); border: 1px solid var(--imp-hairline-strong, var(--bd));
    background: var(--imp-surface-base, var(--soft)); color: var(--fg);
  }
  .pg-split {
    display: grid; grid-template-columns: minmax(0, 1.55fr) minmax(300px, 1fr);
    gap: var(--imp-space-2); align-items: stretch;
  }
  .pg-canvas-card {
    position: relative; border: 1px solid transparent;
    border-radius: var(--imp-radius-md); background: var(--imp-surface-low, var(--soft));
    min-height: 360px; max-height: 560px; overflow: auto;
  }
  .pg-svg { display: block; width: 100%; height: auto; min-height: 356px; user-select: none; transform-origin: top left; }
  .pg-lane-hdr {
    font-size: 12px; font-weight: 700; letter-spacing: 0.05em; text-transform: uppercase;
    fill: var(--muted);
  }
  .pg-lane-sep { stroke: var(--imp-hairline, var(--bd)); stroke-dasharray: 3 4; stroke-width: 1; opacity: 0.55; }
  .pg-edge {
    fill: none; stroke-width: 1.5; opacity: 0.22; cursor: pointer;
    transition: opacity 120ms ease, stroke-width 120ms ease;
  }
  .pg-edge:hover { opacity: 0.95; stroke-width: 2.2; }
  .pg-edge.kind-emits, .pg-edge.kind-consumes, .pg-edge.kind-widget_subscribes { stroke: var(--accent); }
  .pg-edge.kind-owns_table, .pg-edge.kind-writes_table, .pg-edge.kind-reads_table, .pg-edge.kind-widget_table { stroke: var(--warn); }
  .pg-edge.kind-provides_tool, .pg-edge.kind-provides_widget, .pg-edge.kind-provides_layout, .pg-edge.kind-provides_skill, .pg-edge.kind-provides_model, .pg-edge.kind-provides_group { stroke: var(--ok); }
  .pg-edge.kind-writes_state, .pg-edge.kind-reads_state { stroke: color-mix(in oklch, var(--accent) 55%, var(--warn)); stroke-dasharray: 4 2; }
  .pg-edge.kind-requires { stroke: var(--fg); stroke-dasharray: 6 3; opacity: 0.35; }
  .pg-edge.kind-cross_scope_relay { stroke: var(--accent); stroke-width: 2.2; stroke-dasharray: 7 3; opacity: 0.72; }
  .pg-edge.kind-plugin_dep { stroke: var(--accent); stroke-dasharray: 5 3; stroke-width: 1.8; }
  .pg-edge.kind-provides_source { stroke: var(--muted); }
  .pg-edge.is-denied, .pg-edge.is-issue { stroke: var(--bad); stroke-dasharray: 3 3; opacity: 0.82; stroke-width: 2; }
  .pg-edge.is-dimmed { opacity: 0.1; }
  .pg-edge.is-highlighted { opacity: 0.95; stroke-width: 2.5; }
  @keyframes pg-wire-pulse {
    0% { stroke-width: 3.4; opacity: 1; }
    100% { stroke-width: 1.5; opacity: 0.32; }
  }
  .pg-edge.is-live-pulse { opacity: 1; stroke-width: 3.2; animation: pg-wire-pulse 900ms ease-out; }
  .pg-node { cursor: pointer; transition: opacity 120ms ease; }
  .pg-node.is-dimmed { opacity: 0.22; }
  .pg-node-rect {
    fill: var(--imp-surface-low, var(--surface));
    stroke: var(--imp-hairline-strong, var(--bd)); stroke-width: 1.25;
  }
  .pg-node.kind-plugin .pg-node-rect, .pg-node.kind-group .pg-node-rect { fill: var(--imp-surface-high, var(--surface)); stroke-width: 1.6; }
  .pg-node.is-issue .pg-node-rect { stroke: var(--bad); stroke-width: 2; }
  .pg-node.is-live-pulse .pg-node-rect { stroke: var(--accent); stroke-width: 2.6; }
  .pg-node.kind-core .pg-node-rect { stroke: var(--accent); stroke-dasharray: 4 2; }
  .pg-node.is-highlighted .pg-node-rect { stroke: var(--accent); stroke-width: 2; }
  .pg-node[data-selected="1"] .pg-node-rect {
    stroke: var(--accent); stroke-width: 2.4;
    fill: var(--imp-accent-container, var(--imp-surface-high, var(--surface)));
  }
  .pg-node-title { font-size: 12px; font-weight: 600; fill: var(--fg); font-family: ui-monospace, monospace; }
  .pg-node-sub { font-size: 12px; fill: var(--muted); }
  .pg-node-badge { font-size: 12px; font-weight: 700; text-transform: uppercase; fill: var(--muted); }
  .pg-dot { fill: var(--muted); }
  .pg-dot.running, .pg-dot.active { fill: var(--ok); }
  .pg-dot.starting, .pg-dot.stopping { fill: var(--warn); }
  .pg-dot.error, .pg-dot.denied { fill: var(--bad); }
  .pg-tooltip {
    position: sticky; bottom: 8px; left: 8px; margin: 8px; max-width: 340px;
    pointer-events: none; z-index: 4; padding: 8px 10px;
    border-radius: var(--imp-radius-md); border: 1px solid var(--imp-hairline-strong, var(--bd));
    background: var(--imp-surface-high, var(--surface)); color: var(--fg);
    font-size: var(--imp-fs-xs); box-shadow: var(--shadow-float);
  }
  .pg-tooltip[hidden] { display: none; }
  .pg-inspector {
    border: 1px solid transparent; border-radius: var(--imp-radius-md);
    background: var(--imp-surface-low, var(--soft)); padding: var(--imp-space-2) var(--imp-space-3);
    display: flex; flex-direction: column; gap: var(--imp-space-2);
    max-height: 560px; overflow: auto; min-width: 0;
  }
  .pg-insp-hdr { display: flex; flex-wrap: wrap; align-items: center; gap: 6px; border-bottom: 1px solid var(--imp-hairline, var(--bd)); padding-bottom: 6px; }
  .pg-insp-title { font-family: ui-monospace, monospace; font-size: var(--imp-fs-sm); font-weight: 700; color: var(--fg); }
  .pg-chip-list { display: flex; flex-wrap: wrap; gap: 5px; }
  .imp-btn.pg-chip {
    min-height: 24px; padding: 2px 8px; border-radius: var(--imp-radius-pill);
    font-size: var(--imp-fs-xs); font-family: ui-monospace, monospace;
    max-width: 100%; overflow: hidden; text-overflow: ellipsis;
  }
  .imp-btn.pg-chip.is-impact { border-color: color-mix(in oklch, var(--warn) 55%, transparent); color: var(--warn); }
  .imp-btn.pg-chip.is-denied { border-color: color-mix(in oklch, var(--bad) 55%, transparent); color: var(--bad); }
  .pg-impact-box {
    padding: 8px 10px; border-radius: var(--imp-radius-md);
    border: 1px solid color-mix(in oklch, var(--warn) 40%, transparent);
    background: var(--imp-warn-container, var(--surface));
    display: flex; flex-direction: column; gap: 6px;
  }
  .pg-schema-details {
    border: 1px solid var(--imp-hairline, var(--bd)); border-radius: var(--imp-radius-sm);
    padding: 5px 8px; background: var(--imp-surface-base, var(--soft)); font-size: var(--imp-fs-xs);
  }
  .pg-schema-details summary { cursor: pointer; font-family: ui-monospace, monospace; font-weight: 600; }
  .pg-schema-pre {
    margin: 6px 0 0 0; font-family: ui-monospace, monospace; font-size: var(--imp-fs-xs);
    white-space: pre-wrap; word-break: break-word; color: var(--muted);
  }
  @media (max-width: 860px) {
    .pg-split { grid-template-columns: 1fr; }
    .pg-canvas-card, .pg-inspector { max-height: 440px; }
  }
  @media (pointer: coarse), (max-width: 768px) {
    .pg-toolbar [role='tab'] {
      min-height: 36px;
      height: auto;
      padding: 6px 12px;
      border-radius: var(--imp-radius-pill, 999px);
    }
  }
  .pg-group-row {
    display: flex; flex-wrap: wrap; align-items: center; gap: 6px;
    padding: 6px 8px; border-radius: var(--imp-radius-sm);
    border: 1px solid var(--imp-hairline, var(--bd));
    background: var(--imp-surface-base, var(--soft)); font-size: var(--imp-fs-xs);
  }
  .pg-wire-box {
    display: flex; flex-direction: column; gap: 6px;
    padding: 8px 10px; border-radius: var(--imp-radius-md);
    border: 1px solid var(--imp-hairline, var(--bd));
    background: var(--imp-surface-base, var(--soft));
  }
  .pg-wire-hdr { display: flex; align-items: center; gap: 6px; font-size: var(--imp-fs-xs); }
  .pg-wire-list { display: flex; flex-direction: column; gap: 4px; max-height: 190px; overflow: auto; }
  @media (prefers-reduced-motion: reduce) {
    .pg-edge, .pg-node { transition: none; }
    .pg-edge.is-live-pulse { animation: none; }
  }
}`;

export function ensurePluginGraphStyles(): void {
  if (typeof document === 'undefined' || document.getElementById(PLUGIN_GRAPH_CSS_ID)) return;
  const css = document.createElement('style');
  css.id = PLUGIN_GRAPH_CSS_ID;
  css.textContent = PLUGIN_GRAPH_CSS;
  document.head.appendChild(css);
}
