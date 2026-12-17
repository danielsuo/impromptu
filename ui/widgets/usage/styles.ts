const USAGE_STYLE_ID = 'imp-usage-quota-css';

const USAGE_QUOTA_CSS = `@layer widgets {
  .uq-shell {
    display: flex;
    flex-direction: column;
    gap: var(--imp-space-3, 12px);
    padding: var(--imp-space-3, 12px);
    min-width: 0;
    container-type: inline-size;
    container-name: uq;
    color: var(--fg);
  }
  .uq-header {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--imp-space-2, 8px);
    min-height: 36px;
  }
  .uq-header-left {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--imp-space-2, 8px);
    min-width: 0;
    min-height: 32px;
  }
  .uq-shell .imp-filter-bar {
    min-height: 36px;
  }
  .uq-shell .imp-filter-count {
    font-variant-numeric: tabular-nums;
  }
  .uq-header .imp-tablist {
    flex-wrap: nowrap;
    overflow-x: auto;
    max-width: 100%;
    scrollbar-width: none;
  }
  .uq-header .imp-tablist::-webkit-scrollbar {
    display: none;
  }
  .uq-header .imp-tab {
    flex-shrink: 0;
    white-space: nowrap;
  }
  .uq-title {
    margin: 0;
    font-size: var(--imp-fs-md, 1rem);
    font-weight: 700;
    letter-spacing: -0.01em;
  }
  .uq-tw-strip {
    display: inline-flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--imp-space-1, 4px);
  }
  .uq-header-right {
    display: inline-flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px;
    min-width: 0;
  }
  .uq-freshness-pill {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    font-size: var(--imp-fs-2xs, 0.6875rem);
    color: var(--muted);
    white-space: nowrap;
    font-variant-numeric: tabular-nums;
  }
  .uq-freshness-pill.is-live::before {
    content: '';
    width: 6px;
    height: 6px;
    border-radius: 999px;
    background: var(--working, var(--ok));
    flex-shrink: 0;
  }
  .uq-freshness-pill[hidden] {
    display: none;
  }
  .uq-refresh-error {
    font-size: var(--imp-fs-2xs, 0.6875rem);
    font-weight: 600;
    color: var(--bad);
    max-width: 100%;
    overflow-wrap: anywhere;
  }
  .uq-refresh-error[hidden] {
    display: none;
  }
  .uq-tw-strip[hidden] {
    display: none;
  }
  .imp-btn.uq-btn-pill {
    min-height: 28px;
    padding: 4px 10px;
    border-radius: var(--imp-radius-pill, 999px);
    font-size: var(--imp-fs-xs, 0.75rem);
  }
  .imp-btn.uq-btn-pill.is-active,
  .imp-btn.uq-btn-pill[aria-pressed='true'] {
    border-color: var(--accent);
    background: var(--imp-state-selected, var(--soft));
    color: var(--accent);
  }
  .uq-controls {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--imp-space-2, 8px);
    padding: var(--imp-space-2, 8px);
    min-height: 48px;
    border-radius: var(--imp-radius-md, 10px);
    border: 1px solid var(--imp-hairline, var(--bd));
    background: var(--imp-surface-low, var(--soft));
  }
  .uq-ctrl-group {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px;
    min-width: 0;
  }
  .uq-metric-field {
    flex-direction: row;
    align-items: center;
    gap: 6px;
  }
  .uq-metric-field > .imp-field-label,
  .uq-ctrl-lbl {
    font-size: var(--imp-fs-2xs);
    font-weight: 600;
    color: var(--muted);
    text-transform: uppercase;
    letter-spacing: 0.05em;
  }
  .uq-metric-field .imp-field-select.uq-select {
    width: auto;
    min-width: 148px;
    max-width: 240px;
    min-height: 30px;
  }
  .uq-card {
    display: flex;
    flex-direction: column;
    gap: var(--imp-space-2, 8px);
    padding: var(--imp-space-3, 12px);
    border-radius: var(--imp-radius-md, 10px);
    border: 1px solid var(--imp-hairline, var(--bd));
    background: var(--imp-surface-base, var(--surface));
    min-width: 0;
  }
  .uq-card-hdr {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--imp-space-2, 8px);
  }
  .uq-legend {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px;
  }
  .uq-legend-pill {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    min-height: 24px;
    padding: 2px 9px;
    border-radius: var(--imp-radius-pill, 999px);
    border: 1px solid var(--imp-hairline, var(--bd));
    background: var(--imp-surface-low, var(--soft));
    color: var(--fg);
    font: inherit;
    font-size: var(--imp-fs-2xs, 0.6875rem);
    cursor: pointer;
  }
  .uq-legend-pill.is-hidden {
    opacity: 0.48;
    text-decoration: line-through;
  }
  .uq-dot {
    width: var(--imp-space-2);
    height: var(--imp-space-2);
    border-radius: var(--imp-radius-pill);
    flex-shrink: 0;
  }
  .uq-swatch-line {
    width: 14px;
    height: 0;
    border-top: 2px solid currentColor;
    flex-shrink: 0;
  }
  .uq-swatch-line.is-dotted {
    border-top-style: dotted;
  }
  .uq-swatch-line.is-dashed {
    border-top-style: dashed;
  }
  .uq-swatch-band {
    width: 10px;
    height: 10px;
    border-radius: var(--imp-radius-xs);
    background: var(--chart-overload-band);
    border: 1px solid var(--bad);
    flex-shrink: 0;
  }
  .uq-counters-grid {
    display: grid;
    grid-template-columns: repeat(4, minmax(0, 1fr));
    gap: var(--imp-space-2, 8px);
  }
  .uq-counter-btn {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: 2px;
    padding: 8px 10px;
    min-height: 52px;
    border-radius: var(--imp-radius-sm, 6px);
    border: 1px solid var(--imp-hairline, var(--bd));
    background: var(--imp-surface-low, var(--soft));
    color: var(--fg);
    font: inherit;
    text-align: left;
    cursor: pointer;
    font-variant-numeric: tabular-nums;
  }
  .uq-counter-btn:hover,
  .uq-counter-btn.is-active {
    border-color: var(--accent);
    background: var(--imp-state-selected, var(--soft));
  }
  .uq-counter-btn.is-neutral {
    border-color: var(--imp-hairline, var(--bd));
    background: var(--imp-surface-low, var(--soft));
    color: var(--fg);
  }
  .uq-counter-btn.is-neutral .uq-counter-val {
    color: var(--fg);
  }
  .uq-counter-val {
    font-size: var(--imp-fs-base, 0.875rem);
    font-weight: 700;
  }
  .uq-counter-lbl {
    font-size: var(--imp-fs-2xs, 0.6875rem);
    color: var(--muted);
  }
  .uq-runway-grid {
    display: grid;
    grid-template-columns: repeat(4, minmax(0, 1fr));
    gap: var(--imp-space-2, 8px);
  }
  .uq-runway-tile {
    display: flex;
    flex-direction: column;
    gap: 2px;
    padding: 8px 10px;
    border-radius: var(--imp-radius-sm, 6px);
    border: 1px solid var(--imp-hairline, var(--bd));
    background: var(--imp-surface-low, var(--soft));
    font-variant-numeric: tabular-nums;
  }
  .uq-runway-lbl {
    font-size: var(--imp-fs-2xs, 0.6875rem);
    color: var(--muted);
  }
  .uq-runway-val {
    font-size: var(--imp-fs-base, 0.875rem);
    font-weight: 700;
  }
  .uq-provenance,
  .uq-freshness {
    font-size: var(--imp-fs-2xs, 0.6875rem);
    color: var(--muted);
    display: inline-flex;
    align-items: center;
    gap: 6px;
    padding: 2px 8px;
    border-radius: var(--imp-radius-pill, 999px);
    background: var(--imp-surface-low, var(--soft));
    border: 1px solid var(--imp-hairline, var(--bd));
    max-width: 100%;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .uq-clamp-footer {
    display: flex;
    flex-direction: column;
    align-items: stretch;
    gap: 6px;
    padding: 8px 10px;
    border-radius: var(--imp-radius-sm, 6px);
    background: var(--imp-surface-low, var(--soft));
    border: 1px solid var(--imp-hairline, var(--bd));
    font-size: var(--imp-fs-xs, 0.75rem);
    color: var(--muted);
  }
  .uq-clamp-rule-text {
    line-height: 1.4;
    overflow-wrap: anywhere;
  }
  .uq-sources-drawer {
    border-top: 1px solid color-mix(in srgb, var(--imp-hairline, var(--bd)) 65%, transparent);
    padding-top: 6px;
  }
  .uq-sources-summary {
    cursor: pointer;
    font-size: var(--imp-fs-2xs, 0.6875rem);
    font-weight: 600;
    color: var(--accent);
    user-select: none;
    list-style: none;
  }
  .uq-sources-summary::-webkit-details-marker {
    display: none;
  }
  .uq-sources-summary::before {
    content: '▸ ';
    display: inline-block;
  }
  .uq-sources-drawer[open] > .uq-sources-summary::before {
    content: '▾ ';
  }
  .uq-sources-list {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px;
    padding-top: 6px;
  }
  .uq-source-local {
    display: inline-flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 4px;
    padding: 2px 7px;
    border-radius: var(--imp-radius-pill, 999px);
    border: 1px solid var(--imp-hairline, var(--bd));
    background: var(--imp-surface, var(--card));
    font-size: var(--imp-fs-2xs, 0.6875rem);
    color: var(--fg);
    max-width: 100%;
    overflow-wrap: anywhere;
  }
  .uq-source-local > code {
    font-size: var(--imp-fs-2xs, 0.6875rem);
    color: var(--muted);
  }
  .uq-stack {
    display: flex;
    flex-direction: column;
    gap: var(--imp-space-2, 8px);
  }
  .uq-split {
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: var(--imp-space-2, 8px);
  }
  .uq-mono {
    font-family: var(--imp-font-mono, ui-monospace, monospace);
    font-size: var(--imp-fs-xs, 0.75rem);
  }
  .uq-num {
    font-variant-numeric: tabular-nums;
  }
  .uq-muted {
    color: var(--muted);
    font-size: var(--imp-fs-xs, 0.75rem);
  }
  .uq-scroll-x {
    overflow-x: auto;
    max-width: 100%;
  }
  .uq-slot-strip {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
  }
  .uq-all-slots-grid {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(230px, 1fr));
    gap: 6px;
  }
  .uq-all-slot-row {
    display: flex;
    flex-direction: column;
    gap: 5px;
    padding: 8px 10px;
    border-radius: var(--imp-radius-sm, 6px);
    border: 1px solid var(--imp-hairline, var(--bd));
    background: var(--imp-surface-low, var(--soft));
    color: var(--fg);
    font: inherit;
    text-align: left;
    cursor: pointer;
    min-width: 0;
    transition: border-color var(--imp-dur-fast) var(--imp-ease-out), background var(--imp-dur-fast) var(--imp-ease-out);
  }
  .uq-all-slot-row:hover {
    border-color: var(--accent);
    background: var(--imp-state-hover, var(--soft));
  }
  .uq-all-slot-hdr {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 6px;
    min-width: 0;
  }
  .uq-all-slot-title {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    min-width: 0;
    flex: 1 1 auto;
    white-space: nowrap;
    overflow: hidden;
  }
  .uq-all-slot-title strong {
    white-space: nowrap;
    flex-shrink: 0;
  }
  .uq-all-slot-path {
    font-size: var(--imp-fs-2xs, 0.6875rem);
    color: var(--muted);
    padding: 1px 6px;
    border-radius: var(--imp-radius-pill, 999px);
    background: var(--imp-surface-base, var(--surface));
    border: 1px solid var(--imp-hairline, var(--bd));
    min-width: 0;
    max-width: 100%;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .uq-all-slot-metrics {
    display: grid;
    grid-template-columns: repeat(4, minmax(0, 1fr));
    gap: 4px;
    font-size: var(--imp-fs-xs, 0.75rem);
  }
  .uq-all-slot-metric {
    display: flex;
    flex-direction: column;
    min-width: 0;
  }
  .uq-actions-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--imp-space-2, 8px);
  }
  .uq-table-wrap {
    min-width: 0;
    max-width: 100%;
    min-height: 170px;
  }
  .uq-chart-card {
    min-height: 294px;
  }
  .uq-chart-card imp-timeseries-chart {
    display: block;
    height: 230px;
    min-height: 230px;
  }
  .uq-chart-card imp-timeseries-chart > svg.imp-ts-svg {
    height: 230px;
  }
  .uq-skeleton-line {
    height: 14px;
    border-radius: var(--imp-radius-sm, 6px);
    background: color-mix(in srgb, var(--muted) 18%, transparent);
  }
  .uq-skeleton-line.is-lg {
    height: 22px;
    width: 65%;
  }
  .uq-skeleton-line.is-sm {
    height: 12px;
    width: 45%;
  }
  .uq-skeleton-chart {
    height: 230px;
    border-radius: var(--imp-radius-sm, 6px);
    background: color-mix(in srgb, var(--muted) 10%, transparent);
  }
  .uq-table-wrap .imp-table td {
    white-space: nowrap;
  }
  @media (max-width: 960px) and (min-width: 721px) {
    .uq-table-wrap .imp-table {
      width: 100%;
      table-layout: auto;
    }
    .uq-table-wrap .imp-table th,
    .uq-table-wrap .imp-table .imp-th-btn {
      white-space: normal;
      font-size: 10px;
      line-height: 1.05;
      letter-spacing: -0.025em;
      gap: 1px;
    }
    .uq-table-wrap .imp-table .imp-th-btn {
      padding: 0;
      max-width: 42px;
      white-space: normal;
      overflow-wrap: anywhere;
    }
    .uq-table-wrap .imp-table th {
      padding: var(--imp-space-1) 0;
    }
    .uq-table-wrap .imp-table td {
      padding: var(--imp-space-1) 1px;
      font-size: 10px;
      letter-spacing: -0.03em;
    }
    .uq-table-wrap .imp-table .uq-share-bar {
      width: 14px;
    }
    .uq-table-wrap .imp-table th:first-child,
    .uq-table-wrap .imp-table td:first-child {
      max-width: 62px;
      width: 62px;
      overflow: hidden;
      text-overflow: ellipsis;
    }
    .uq-table-wrap .uq-entity-cell {
      max-width: 100%;
      overflow: hidden;
    }
    .uq-table-wrap .uq-entity-cell > span:last-child {
      overflow: hidden;
      text-overflow: ellipsis;
    }
  }
  @media (min-width: 961px) {
    @container uq (max-width: 940px) and (min-width: 680px) {
      .uq-table-wrap .imp-table th,
      .uq-table-wrap .imp-table td {
        padding: 5px 5px;
        font-size: var(--imp-fs-2xs, 11px);
      }
      .uq-table-wrap .imp-table th:first-child,
      .uq-table-wrap .imp-table td:first-child {
        max-width: 210px;
        overflow: hidden;
        text-overflow: ellipsis;
      }
    }
  }
  .uq-table-wrap tbody tr {
    cursor: pointer;
    transition: opacity var(--imp-dur-fast) var(--imp-ease-out), background var(--imp-dur-fast) var(--imp-ease-out);
  }
  .uq-table-wrap tbody tr.is-focused {
    background: var(--imp-state-selected, var(--soft));
    box-shadow: inset 3px 0 0 var(--accent);
  }
  .uq-table-wrap tbody tr.is-dimmed {
    opacity: 0.45;
  }
  .uq-table-wrap tbody tr.is-dimmed:hover {
    opacity: 0.85;
  }
  .uq-entity-cell {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    white-space: nowrap;
  }
  .uq-focus-summary {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font-size: var(--imp-fs-xs, 0.75rem);
    color: var(--muted);
    font-variant-numeric: tabular-nums;
  }
  .slot-pool-quick-strip {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px;
  }
  .slot-pool-quick-pill {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    min-height: 28px;
    padding: 4px 9px;
    border-radius: var(--imp-radius-pill, 999px);
    border: 1px solid var(--imp-hairline, var(--bd));
    background: var(--imp-surface-base, var(--surface));
    color: var(--fg);
    font: inherit;
    font-size: var(--imp-fs-xs, 0.75rem);
    cursor: pointer;
    transition: border-color var(--imp-dur-fast) var(--imp-ease-out), background var(--imp-dur-fast) var(--imp-ease-out);
  }
  .slot-pool-quick-pill:hover {
    border-color: var(--accent);
  }
  .slot-pool-quick-pill.is-active {
    border-color: var(--accent);
    background: var(--imp-state-selected, var(--soft));
  }
  .slot-pool-quick-name {
    font-weight: 600;
  }
  .slot-pool-quick-status {
    font-size: var(--imp-fs-2xs, 0.6875rem);
    font-weight: 700;
  }
  .slot-pool-quick-status.is-ok { color: var(--working); }
  .slot-pool-quick-status.is-warn { color: var(--waiting); }
  .slot-pool-quick-status.is-bad { color: var(--bad); }
  .slot-pool-quick-status.is-info { color: var(--accent); }
  .slot-pool-cards-grid {
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: var(--imp-space-2, 8px);
  }
  .slot-pool-card {
    container-type: inline-size;
    container-name: slot-pool-card;
    cursor: pointer;
    transition: border-color var(--imp-dur-fast) var(--imp-ease-out), background var(--imp-dur-fast) var(--imp-ease-out);
    gap: 8px;
    padding: 10px;
  }
  .slot-pool-card:hover {
    border-color: var(--accent);
  }
  .slot-pool-card.is-focused {
    border-color: var(--accent);
    box-shadow: inset 0 0 0 1px var(--accent);
  }
  .slot-pool-card-title-wrap {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 6px;
    min-width: 0;
  }
  .slot-pool-card-focus-btn {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    padding: 0;
    border: 0;
    background: transparent;
    color: inherit;
    font: inherit;
    cursor: pointer;
    text-align: left;
    border-radius: var(--imp-radius-xs);
  }
  .slot-pool-card-hdr-actions {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    flex-shrink: 0;
  }
  .slot-pool-card-title {
    font-size: var(--imp-fs-sm);
    font-weight: 700;
  }
  .slot-pool-path-chip {
    color: var(--muted);
  }
  .slot-pool-primary-ep-row {
    display: flex;
    align-items: baseline;
    justify-content: space-between;
    gap: 6px;
    min-width: 0;
  }
  .slot-pool-card-endpoint {
    font-size: var(--imp-fs-2xs, 0.6875rem);
    line-height: 1.25;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    min-width: 0;
    max-width: 56%;
    text-align: right;
  }
  .slot-pool-matrix {
    display: grid;
    grid-template-columns: minmax(0, 1fr) auto auto auto auto;
    column-gap: 6px;
    row-gap: 4px;
    min-width: 0;
  }
  .slot-pool-matrix-hdr,
  .slot-pool-matrix-row,
  .slot-pool-matrix-cells {
    display: grid;
    grid-column: 1 / -1;
    grid-template-columns: subgrid;
    align-items: baseline;
    min-width: 0;
  }
  .slot-pool-matrix-hdr {
    align-items: end;
    font-size: 10px;
    font-weight: 700;
    line-height: 1.1;
    text-transform: uppercase;
    letter-spacing: 0.02em;
    color: var(--muted);
    padding-bottom: 2px;
    border-bottom: 1px solid var(--imp-hairline, var(--bd));
  }
  .slot-pool-matrix-hdr > span {
    white-space: nowrap;
  }
  .slot-pool-matrix-hdr .is-right {
    text-align: right;
    justify-self: end;
  }
  .slot-pool-matrix-row {
    row-gap: 3px;
    padding: 2px 0;
  }
  .slot-pool-matrix-cells {
    font-size: var(--imp-fs-2xs, 0.6875rem);
    line-height: 1.25;
  }
  @container slot-pool-card (max-width: 365px) {
    .slot-pool-matrix {
      column-gap: 5px;
    }
    .slot-pool-matrix-hdr > .slot-pool-m-hdr-pct {
      white-space: normal;
      width: 3.4em;
      min-width: min-content;
      line-height: 1.05;
    }
    .slot-pool-matrix-cells {
      font-size: 10px;
    }
  }
  .slot-pool-m-metric {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    font-weight: 600;
    color: var(--muted);
    white-space: nowrap;
  }
  .slot-pool-m-num {
    justify-self: end;
    text-align: right;
    font-weight: 600;
    color: var(--fg);
    white-space: nowrap;
  }
  .slot-pool-m-pool {
    color: var(--muted);
  }
  .slot-pool-m-cap {
    display: inline-flex;
    align-items: center;
    justify-content: flex-end;
    justify-self: end;
    gap: 3px;
    text-align: right;
    font-weight: 600;
    color: var(--fg);
    white-space: nowrap;
  }
  .slot-pool-rule-tag {
    font-size: 10px;
    font-weight: 700;
    padding: 0 3px;
    border-radius: var(--imp-radius-xs);
    background: var(--imp-surface-low);
    border: 1px solid var(--imp-hairline);
    color: var(--muted);
    line-height: 1.35;
  }
  .slot-pool-m-used {
    justify-self: end;
    text-align: right;
    font-weight: 700;
    white-space: nowrap;
  }
  .slot-pool-m-used.is-ok { color: var(--working); }
  .slot-pool-m-used.is-warn { color: var(--waiting); }
  .slot-pool-m-used.is-bad { color: var(--bad); }
  .slot-pool-m-used.is-muted { color: var(--muted); }
  .slot-pool-gauge-track {
    grid-column: 1 / -1;
    position: relative;
    height: 4px;
    border-radius: var(--imp-radius-pill, 999px);
    background: var(--imp-surface-low, var(--soft));
    overflow: hidden;
  }
  .slot-pool-gauge-pool {
    position: absolute;
    inset: 0 auto 0 0;
    background: color-mix(in oklch, var(--muted) 32%, transparent);
    border-radius: inherit;
  }
  .slot-pool-gauge-pool.is-over {
    background: color-mix(in oklch, var(--bad) 55%, transparent);
  }
  .slot-pool-gauge-mine {
    position: absolute;
    inset: 0 auto 0 0;
    border-radius: inherit;
    background: var(--accent);
  }
  .slot-pool-gauge-mine.is-warn {
    background: var(--waiting);
  }
  .slot-pool-gauge-mine.is-bad {
    background: var(--bad);
  }
  .slot-pool-gauge-tick {
    position: absolute;
    top: -1px;
    bottom: -1px;
    width: 2px;
    background: var(--waiting, var(--warn));
    transform: translateX(-1px);
  }
  .slot-pool-hazard-strip {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 4px;
  }
  .slot-pool-card-footer {
    margin-top: auto;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding-top: 4px;
    border-top: 1px solid var(--imp-hairline, var(--bd));
  }
  .slot-pool-footer-meta {
    font-size: var(--imp-fs-2xs, 0.6875rem);
  }
  .uq-glance-grid {
    display: grid;
    grid-template-columns: repeat(3, minmax(0, 1fr));
    gap: var(--imp-space-2, 8px);
  }
  .uq-glance-card {
    display: flex;
    flex-direction: column;
    gap: 4px;
    padding: 10px 12px;
    min-height: 90px;
    border-radius: var(--imp-radius-md, 10px);
    border: 1px solid var(--imp-hairline, var(--bd));
    background: var(--imp-surface-base, var(--surface));
    min-width: 0;
  }
  .uq-glance-card.is-clickable {
    cursor: pointer;
    transition: border-color var(--imp-dur-fast) var(--imp-ease-out);
  }
  .uq-glance-card.is-clickable:hover {
    border-color: var(--accent);
  }
  .uq-glance-k {
    font-size: var(--imp-fs-2xs, 0.6875rem);
    font-weight: 700;
    text-transform: uppercase;
    letter-spacing: 0.04em;
    color: var(--muted);
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 6px;
  }
  .uq-glance-v {
    font-size: var(--imp-fs-lg, 1.125rem);
    font-weight: 700;
    color: var(--fg);
    font-variant-numeric: tabular-nums;
    line-height: 1.2;
  }
  .uq-glance-v.is-ok { color: var(--working, var(--ok)); }
  .uq-glance-v.is-warn { color: var(--waiting, var(--warn)); }
  .uq-glance-v.is-bad { color: var(--bad); }
  .uq-glance-sub {
    font-size: var(--imp-fs-xs, 0.75rem);
    color: var(--muted);
    line-height: 1.35;
    overflow-wrap: anywhere;
  }
  .uq-limit-strip {
    display: flex;
    flex-wrap: wrap;
    gap: 6px 14px;
    padding: 8px 10px;
    border-radius: var(--imp-radius-sm, 6px);
    background: var(--imp-surface-low, var(--soft));
    font-size: var(--imp-fs-xs, 0.75rem);
    font-variant-numeric: tabular-nums;
  }
  .uq-limit-item {
    display: inline-flex;
    align-items: baseline;
    gap: 5px;
  }
  .uq-limit-lbl { color: var(--muted); font-weight: 600; }
  .uq-limit-val { color: var(--fg); font-weight: 700; }
  .slot-pool-bar-legend {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px 14px;
    font-size: var(--imp-fs-2xs, 0.6875rem);
    color: var(--muted);
    padding: 0 2px;
  }
  .slot-pool-legend-item {
    display: inline-flex;
    align-items: center;
    gap: 5px;
  }
  .slot-pool-legend-swatch {
    display: inline-block;
    width: var(--imp-space-3);
    height: 6px;
    border-radius: var(--imp-radius-xs);
  }
  .slot-pool-legend-swatch.is-mine { background: var(--accent); }
  .slot-pool-legend-swatch.is-pool { background: color-mix(in oklch, var(--muted) 45%, transparent); }
  .slot-pool-legend-swatch.is-cap { width: 2px; height: 11px; background: var(--waiting, var(--warn)); border-radius: var(--imp-radius-xs); }
  .slot-pool-legend-swatch.is-over { background: var(--bad); }
  [data-usage-mode="pools"] > .uq-card.uq-table-wrap {
    max-height: clamp(220px, 34vh, 330px);
    overflow-y: auto;
  }
  [data-usage-mode="pools"] > .uq-card.uq-table-wrap .imp-table thead th {
    position: sticky;
    top: 0;
    z-index: 2;
    background: var(--imp-surface-base, var(--surface));
  }
  @container uq (min-width: 700px) {
    [data-usage-mode="pools"] .uq-table-wrap .imp-table {
      width: 100%;
      table-layout: fixed;
    }
    [data-usage-mode="pools"] .uq-table-wrap .imp-table th {
      white-space: normal;
      line-height: 1.15;
    }
    [data-usage-mode="pools"] .uq-table-wrap .imp-table td {
      overflow: hidden;
      text-overflow: ellipsis;
    }
    [data-usage-mode="pools"] .uq-table-wrap .imp-table td:nth-child(4) {
      white-space: normal;
      overflow-wrap: break-word;
    }
  }
  @container uq (max-width: 1040px) and (min-width: 700px) {
    [data-usage-mode="pools"] .uq-table-wrap .imp-table th,
    [data-usage-mode="pools"] .uq-table-wrap .imp-table td {
      padding: 5px 5px;
      font-size: var(--imp-fs-2xs, 11px);
    }
  }
  .uq-idle-pools-details {
    border: 1px solid var(--imp-hairline, var(--bd));
    border-radius: var(--imp-radius-md, 10px);
    background: var(--imp-surface-low, var(--soft));
    padding: 8px 12px;
  }
  .uq-idle-pools-details > summary {
    display: flex;
    align-items: center;
    gap: 6px;
    cursor: pointer;
    font-size: var(--imp-fs-xs, 0.75rem);
    font-weight: 600;
    color: var(--muted);
    list-style: none;
  }
  .uq-idle-pools-details > summary::-webkit-details-marker {
    display: none;
  }
  .uq-idle-pools-details > summary::before {
    content: '▸';
    display: inline-block;
    transition: transform var(--imp-dur-fast, 150ms) var(--imp-ease-out, ease);
  }
  .uq-idle-pools-details[open] > summary {
    margin-bottom: 8px;
  }
  .uq-idle-pools-details[open] > summary::before {
    transform: rotate(90deg);
  }
  @container uq (max-width: 760px) {
    .uq-glance-grid {
      grid-template-columns: minmax(0, 1fr);
    }
  }
  @media (max-width: 760px) {
    .uq-glance-grid {
      grid-template-columns: minmax(0, 1fr);
    }
  }
  @media (max-width: 640px) {
    .uq-shell {
      padding: var(--imp-space-2, 8px);
      gap: var(--imp-space-2, 8px);
    }
    .uq-tw-strip {
      flex-wrap: nowrap;
      overflow-x: auto;
      scrollbar-width: none;
      -webkit-overflow-scrolling: touch;
      max-width: 100%;
    }
    .uq-tw-strip::-webkit-scrollbar { display: none; }
    .uq-tw-strip > * { flex: 0 0 auto; }
    .slot-pool-view {
      gap: 6px;
    }
    .slot-pool-quick-strip {
      display: grid;
      grid-template-columns: repeat(2, minmax(0, 1fr));
      gap: 4px;
    }
    .slot-pool-quick-pill {
      min-height: 24px;
      padding: 3px 7px;
      font-size: var(--imp-fs-2xs, 0.6875rem);
      justify-content: space-between;
    }
    .slot-pool-quick-name {
      overflow: hidden;
      text-overflow: ellipsis;
      white-space: nowrap;
    }
    .slot-pool-bar-legend {
      gap: 2px var(--imp-space-2);
      font-size: var(--imp-fs-2xs);
    }
    .slot-pool-cards-grid {
      grid-template-columns: minmax(0, 1fr);
      gap: 6px;
    }
    .slot-pool-card {
      padding: 7px 9px;
      gap: 4px;
    }
    .slot-pool-card .uq-card-hdr {
      gap: 4px;
    }
    .slot-pool-card .imp-btn {
      min-height: 24px;
      padding: 2px 7px;
      font-size: var(--imp-fs-2xs, 0.6875rem);
    }
    .slot-pool-matrix {
      row-gap: 2px;
    }
    .slot-pool-matrix-row {
      padding: 1px 0;
      row-gap: 2px;
    }
    .uq-counters-grid,
    .uq-runway-grid {
      grid-template-columns: repeat(2, minmax(0, 1fr));
    }
    .uq-all-slots-grid {
      grid-template-columns: minmax(0, 1fr);
    }
    .uq-all-slot-metrics {
      grid-template-columns: repeat(2, minmax(0, 1fr));
    }
    .uq-split {
      grid-template-columns: minmax(0, 1fr);
    }
    .uq-btn-pill,
    .uq-select {
      min-height: 36px;
    }
  }

  .slot-pool-guardrail-section {
    display: flex;
    flex-direction: column;
    gap: 10px;
    padding-top: 10px;
    border-top: 1px solid var(--imp-hairline, var(--bd));
    content-visibility: auto;
    contain-intrinsic-size: auto 360px;
  }

  .slot-pool-guardrail-hdr {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    justify-content: space-between;
    gap: var(--imp-space-2);
    font-size: var(--imp-fs-sm);
  }

  .slot-pool-telemetry-section {
    display: flex;
    flex-direction: column;
    gap: 10px;
    padding-top: 10px;
    border-top: 1px solid var(--imp-hairline);
  }
  .slot-pool-telemetry-hdr {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--imp-space-2);
  }
  .slot-pool-telemetry-hdr-left {
    display: flex;
    flex-direction: column;
    gap: 2px;
    font-size: var(--imp-fs-sm);
  }
  .slot-pool-telemetry-controls {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px;
  }
  .slot-pool-seg-group {
    display: inline-flex;
    align-items: center;
    border: 1px solid var(--imp-hairline);
    border-radius: var(--imp-radius-pill);
    background: var(--imp-surface-low);
    padding: 2px;
    gap: 2px;
  }
  .slot-pool-seg-btn > button,
  button.slot-pool-seg-btn {
    min-height: var(--imp-space-6);
    padding: 2px var(--imp-space-2);
    border-radius: var(--imp-radius-pill);
    font-size: var(--imp-fs-2xs);
  }
  .slot-pool-seg-btn.is-active > button,
  button.slot-pool-seg-btn.is-active {
    box-shadow: var(--shadow-border);
  }
  .slot-pool-cards-grid.is-single {
    grid-template-columns: minmax(0, 1fr);
  }
  .slot-pool-topbar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
  }
  .slot-pool-topbar-right {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 8px;
  }
  .slot-pool-overview-grid {
    grid-template-columns: repeat(4, minmax(0, 1fr));
  }
  @media (max-width: 1280px) {
    .slot-pool-overview-grid {
      grid-template-columns: repeat(2, minmax(0, 1fr));
    }
  }
  @media (max-width: 680px) {
    .slot-pool-overview-grid {
      grid-template-columns: minmax(0, 1fr);
    }
  }
  .slot-pool-compact-card {
    gap: 6px;
    padding: 10px;
  }
  .slot-pool-compact-prox-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px;
  }
  .slot-pool-compact-cap {
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  .slot-pool-compact-cap-meta {
    display: flex;
    align-items: baseline;
    justify-content: space-between;
    gap: 6px;
    font-size: var(--imp-fs-xs, 0.75rem);
  }
  .slot-pool-compact-pool-line {
    font-size: var(--imp-fs-xs, 0.75rem);
  }
  .slot-pool-compact-footer {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding-top: 2px;
    border-top: 1px solid color-mix(in srgb, var(--imp-hairline, var(--bd)) 65%, transparent);
  }
  .slot-pool-compact-agents {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 4px;
    min-width: 0;
  }
  .slot-pool-tier2 {
    gap: var(--imp-space-2, 8px);
  }
  .slot-pool-drawer {
    padding: 0;
    gap: 0;
    overflow: hidden;
  }
  .slot-pool-drawer-toggle {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    width: 100%;
    padding: 10px 12px;
    border: 0;
    background: transparent;
    color: var(--fg);
    font: inherit;
    text-align: left;
    cursor: pointer;
  }
  .slot-pool-drawer-toggle:hover {
    background: var(--imp-state-hover, var(--soft));
  }
  .slot-pool-drawer-toggle > strong {
    flex-shrink: 0;
  }
  .slot-pool-drawer-toggle > .uq-muted {
    flex: 1 1 auto;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .slot-pool-drawer-chev {
    flex-shrink: 0;
    font-size: var(--imp-fs-xs, 0.75rem);
    font-weight: 600;
    color: var(--accent);
  }
  .slot-pool-drawer-body {
    padding: 0 12px 12px;
    border-top: 1px solid var(--imp-hairline, var(--bd));
  }
  .slot-pool-drawer-body[hidden] {
    display: none;
  }
  .slot-pool-telemetry-card {
    gap: 8px;
    padding: 10px 12px;
  }
  .slot-pool-tel-table {
    display: flex;
    flex-direction: column;
    gap: 2px;
  }
  .slot-pool-tel-row {
    display: grid;
    grid-template-columns: minmax(74px, 1.05fr) minmax(56px, 0.9fr) minmax(56px, 0.9fr) minmax(60px, 0.95fr) minmax(46px, 0.7fr);
    align-items: center;
    gap: 6px;
    padding: 3px 0;
    font-size: var(--imp-fs-xs, 0.75rem);
    border-bottom: 1px solid color-mix(in srgb, var(--imp-hairline, var(--bd)) 55%, transparent);
  }
  .slot-pool-tel-row.is-hdr {
    font-size: var(--imp-fs-2xs, 0.6875rem);
    font-weight: 700;
    color: var(--muted);
    text-transform: uppercase;
    letter-spacing: 0.03em;
    border-bottom: 1px solid var(--imp-hairline, var(--bd));
  }
  .slot-pool-tel-row:last-child {
    border-bottom: 0;
  }
  .slot-pool-tel-row .is-right {
    text-align: right;
  }
  .slot-pool-tel-infra-grid {
    display: grid;
    grid-template-columns: repeat(4, minmax(0, 1fr));
    gap: 6px;
    padding-top: 4px;
    border-top: 1px solid var(--imp-hairline, var(--bd));
  }
  .slot-pool-tel-kpi {
    display: flex;
    flex-direction: column;
    gap: 1px;
    padding: 5px 7px;
    border-radius: var(--imp-radius-sm, 6px);
    background: var(--imp-surface-low, var(--soft));
    min-width: 0;
  }
  .slot-pool-tel-kpi-k {
    font-size: var(--imp-fs-2xs);
    font-weight: 700;
    color: var(--muted);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .slot-pool-tel-kpi-v {
    font-size: var(--imp-fs-xs);
    font-weight: 700;
    color: var(--fg);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .slot-pool-tel-kpi-sub {
    font-size: var(--imp-fs-2xs);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .slot-pool-tel-plots-grid {
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: var(--imp-space-2, 8px);
  }
  .slot-pool-tel-plot-card {
    padding: 8px 10px;
    gap: 6px;
    min-width: 0;
    content-visibility: auto;
    contain-intrinsic-size: auto 248px;
  }
  .slot-pool-tel-plot-title {
    font-size: var(--imp-fs-xs, 0.75rem);
  }
  @media (max-width: 760px) {
    .slot-pool-tel-plots-grid {
      grid-template-columns: minmax(0, 1fr);
    }
    .slot-pool-tel-infra-grid {
      grid-template-columns: repeat(2, minmax(0, 1fr));
    }
  }
  .slot-pool-status-bar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: 4px 12px;
    padding: 6px 10px;
    border-radius: var(--imp-radius-sm, 6px);
    background: var(--imp-surface-low, var(--soft));
    border: 1px solid var(--imp-hairline, var(--bd));
    font-size: var(--imp-fs-2xs, 0.6875rem);
  }
  .slot-pool-status-left {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 4px 10px;
    min-width: 0;
  }
  .slot-pool-scope-pill {
    flex-shrink: 0;
  }
  .slot-pool-status-window {
    color: var(--fg);
    font-weight: 600;
  }
  .slot-pool-status-freshness {
    color: var(--muted);
    font-weight: 600;
  }
  .slot-pool-status-freshness.is-stale {
    color: var(--waiting);
  }
  .slot-pool-tile-grid {
    display: grid;
    grid-template-columns: repeat(3, minmax(0, 1fr));
    gap: var(--imp-space-2, 8px);
  }
  .slot-pool-tile {
    display: flex;
    flex-direction: column;
    gap: 2px;
    padding: 8px 10px;
    border-radius: var(--imp-radius-sm, 6px);
    background: var(--imp-surface-low, var(--soft));
    border: 1px solid var(--imp-hairline, var(--bd));
    min-width: 0;
  }
  .slot-pool-tile-k {
    font-size: var(--imp-fs-2xs, 0.6875rem);
    font-weight: 600;
    color: var(--muted);
    text-transform: uppercase;
    letter-spacing: 0.03em;
  }
  .slot-pool-tile-v {
    font-size: var(--imp-fs-base, 0.875rem);
    font-weight: 700;
    color: var(--fg);
    overflow-wrap: anywhere;
  }
  .slot-pool-tile-sub {
    font-size: var(--imp-fs-2xs, 0.6875rem);
    color: var(--muted);
    line-height: 1.3;
    overflow-wrap: anywhere;
  }
  .slot-pool-links-strip {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px;
  }
  .slot-pool-link-btn {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    padding: 3px 9px;
    border-radius: var(--imp-radius-sm, 6px);
    border: 1px solid var(--imp-hairline, var(--bd));
    background: var(--imp-surface-low, var(--soft));
    color: var(--accent);
    font-size: var(--imp-fs-xs, 0.75rem);
    font-weight: 600;
    text-decoration: none;
    max-width: 100%;
    overflow-wrap: anywhere;
  }
  .slot-pool-link-btn:hover {
    border-color: var(--accent);
    background: var(--imp-state-hover, var(--soft));
    text-decoration: none;
  }
  .slot-pool-floor-note {
    font-size: var(--imp-fs-xs, 0.75rem);
    color: var(--muted);
    line-height: 1.4;
    padding: 6px 10px;
    border-radius: var(--imp-radius-sm, 6px);
    background: var(--imp-surface-low, var(--soft));
    border: 1px solid var(--imp-hairline, var(--bd));
  }
  .slot-pool-guardrail-header {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: 6px 10px;
  }
  .slot-pool-guardrail-controls {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px;
  }
  .slot-pool-dim-group {
    display: inline-flex;
    align-items: center;
    gap: 3px;
    flex-wrap: wrap;
  }
  .slot-pool-guardrail-chart-wrap {
    min-width: 0;
    width: 100%;
  }
  .slot-pool-drawer-hint {
    font-size: var(--imp-fs-2xs, 0.6875rem);
    color: var(--muted);
    margin: 6px 0;
  }
  .slot-pool-raw-kv {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(220px, 1fr));
    gap: 6px 12px;
    padding: 6px 0;
    font-size: var(--imp-fs-xs, 0.75rem);
  }
  .slot-pool-raw-kv-row {
    display: flex;
    flex-direction: column;
    gap: 1px;
    min-width: 0;
  }
  .slot-pool-raw-kv-k {
    font-size: var(--imp-fs-2xs, 0.6875rem);
    color: var(--muted);
    font-weight: 600;
  }
  .slot-pool-raw-kv-v {
    color: var(--fg);
    overflow-wrap: anywhere;
  }
  .slot-pool-raw-agents-wrap {
    display: flex;
    flex-direction: column;
    gap: 4px;
    padding-top: 6px;
    border-top: 1px solid color-mix(in srgb, var(--imp-hairline, var(--bd)) 65%, transparent);
  }
  .slot-pool-raw-agents-list {
    display: flex;
    flex-wrap: wrap;
    gap: 4px;
  }
  .slot-pool-floor-toggle {
    cursor: pointer;
    font: inherit;
    line-height: inherit;
    border: 1px solid color-mix(in oklch, var(--waiting) 45%, transparent);
    transition: border-color var(--imp-dur-fast) var(--imp-ease-out), background var(--imp-dur-fast) var(--imp-ease-out);
  }
  .slot-pool-floor-toggle:hover,
  .slot-pool-floor-toggle[aria-expanded='true'] {
    border-color: var(--waiting);
    background: color-mix(in oklch, var(--waiting) 18%, var(--imp-surface-base));
  }
  .slot-pool-floor-explainer {
    display: flex;
    flex-direction: column;
    gap: 3px;
    padding: 7px 9px;
    border-radius: var(--imp-radius-sm, 6px);
    background: var(--imp-surface-low, var(--soft));
    border: 1px solid color-mix(in oklch, var(--waiting) 40%, var(--imp-hairline, var(--bd)));
    font-size: var(--imp-fs-2xs, 0.6875rem);
    line-height: 1.35;
  }
  .slot-pool-floor-explainer[hidden] {
    display: none;
  }
  .slot-pool-floor-explainer-title {
    font-weight: 700;
    color: var(--fg);
  }
  .slot-pool-floor-explainer-meta {
    font-weight: 600;
    color: var(--accent);
  }
  .slot-pool-floor-explainer-rule {
    color: var(--muted);
  }
  .slot-pool-card-links {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 4px 8px;
    padding-top: 2px;
  }
  .slot-pool-mon-link {
    display: inline-flex;
    align-items: center;
    padding: 2px 7px;
    border-radius: var(--imp-radius-pill, 999px);
    border: 1px solid var(--imp-hairline, var(--bd));
    background: var(--imp-surface-low, var(--soft));
    color: var(--accent);
    font-size: var(--imp-fs-2xs, 0.6875rem);
    font-weight: 600;
    text-decoration: none;
    max-width: 100%;
    overflow-wrap: anywhere;
  }
  .slot-pool-mon-link:hover {
    border-color: var(--accent);
    text-decoration: underline;
  }
  .slot-pool-footer-fresh {
    font-size: var(--imp-fs-2xs, 0.6875rem);
    white-space: nowrap;
    flex-shrink: 0;
  }
  .slot-pool-telemetry-window,
  .slot-pool-telemetry-card-meta {
    font-size: var(--imp-fs-2xs, 0.6875rem);
    color: var(--muted);
    font-weight: 600;
  }
  .uq-counter-sub {
    font-size: var(--imp-fs-2xs, 0.6875rem);
    line-height: 1.2;
  }
  .slot-pool-sub-details {
    border: 1px solid var(--bd);
    border-radius: var(--imp-radius-sm, 6px);
    padding: 8px 10px;
    background: var(--soft, rgba(128,128,128,0.04));
  }
  .slot-pool-sub-details > summary {
    cursor: pointer;
    font-weight: 600;
    font-size: var(--imp-fs-xs, 12px);
    color: var(--muted);
    user-select: none;
  }
  .slot-pool-sub-details[open] > summary {
    margin-bottom: 8px;
    color: var(--fg);
  }
  .slot-pool-layer1-primary {
    font-size: var(--imp-fs-sm, 0.875rem);
    font-weight: 700;
    line-height: 1.25;
  }
  .slot-pool-layer1-primary.is-ok { color: var(--working); }
  .slot-pool-layer1-primary.is-warn { color: var(--waiting); }
  .slot-pool-layer1-primary.is-bad { color: var(--bad); }
  .slot-pool-layer2-card {
    gap: var(--imp-space-3, 12px);
  }
  .slot-pool-layer2-metrics {
    display: flex;
    flex-direction: column;
    gap: 6px;
    padding: 8px 10px;
    border: 1px solid var(--imp-hairline, var(--bd));
    border-radius: var(--imp-radius-sm, 6px);
    background: var(--imp-surface-low, var(--soft));
  }
  .slot-pool-layer2-metrics-hdr {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    justify-content: space-between;
    gap: 4px 10px;
    font-size: var(--imp-fs-xs, 0.75rem);
  }
  .slot-pool-promoted-links {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px;
  }
  .slot-pool-plain-tiles {
    display: grid;
    grid-template-columns: repeat(3, minmax(0, 1fr));
    gap: var(--imp-space-2, 8px);
  }
  .slot-pool-plain-tile {
    display: flex;
    flex-direction: column;
    gap: 4px;
    min-width: 0;
    padding: 10px 12px;
    border: 1px solid var(--imp-hairline, var(--bd));
    border-radius: var(--imp-radius-sm, 6px);
    background: var(--imp-surface-low, var(--soft));
  }
  .slot-pool-plain-tile-k {
    font-size: var(--imp-fs-2xs, 0.6875rem);
    font-weight: 600;
    color: var(--muted);
  }
  .slot-pool-plain-tile-v {
    font-size: var(--imp-fs-lg, 1.125rem);
    font-weight: 700;
    line-height: 1.2;
    color: var(--fg);
  }
  .slot-pool-plain-tile-v.is-ok { color: var(--working); }
  .slot-pool-plain-tile-v.is-warn { color: var(--waiting); }
  .slot-pool-plain-tile-v.is-bad { color: var(--bad); }
  .slot-pool-plain-tile-sub {
    font-size: var(--imp-fs-2xs, 0.6875rem);
    line-height: 1.35;
  }
  .slot-pool-tile-actions {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px;
    margin-top: 2px;
  }
  .slot-pool-floor-callout {
    display: flex;
    flex-direction: column;
    gap: 3px;
    padding: 8px 12px;
    border: 1px solid var(--imp-hairline, var(--bd));
    border-left: 3px solid var(--waiting);
    border-radius: var(--imp-radius-sm, 6px);
    background: var(--imp-surface-low, var(--soft));
  }
  .slot-pool-floor-callout-title {
    font-size: var(--imp-fs-xs, 0.75rem);
    font-weight: 700;
    color: var(--fg);
  }
  .slot-pool-floor-callout-body {
    font-size: var(--imp-fs-xs, 0.75rem);
    line-height: 1.4;
  }
  @media (max-width: 640px) {
    .slot-pool-plain-tiles {
      grid-template-columns: minmax(0, 1fr);
    }
    .uq-shell {
      padding: 4px 8px 56px;
      gap: 4px;
    }
    .slot-pool-overview-grid .slot-pool-card.is-focused {
      order: -1;
    }
    .slot-pool-layer2-metrics .imp-table th,
    .slot-pool-layer2-metrics .imp-table td {
      padding: 4px 4px;
      font-size: 10.5px;
      white-space: normal;
    }
    .slot-pool-tel-row {
      grid-template-columns: minmax(58px, 1fr) minmax(44px, 0.85fr) minmax(44px, 0.85fr) minmax(48px, 0.9fr) minmax(38px, 0.7fr);
      gap: 4px;
      font-size: var(--imp-fs-2xs, 0.6875rem);
    }
    .slot-pool-tile-grid {
      grid-template-columns: minmax(0, 1fr);
    }
    .slot-pool-raw-kv {
      grid-template-columns: minmax(0, 1fr);
    }
    .uq-header {
      min-height: 0;
      padding: 0;
      gap: 2px 6px;
    }
    .uq-header-left {
      min-height: 0;
      gap: 2px 6px;
      width: 100%;
    }
    .uq-header .imp-tablist {
      flex-wrap: wrap;
      overflow-x: visible;
      gap: 2px;
      width: 100%;
    }
    .uq-header .imp-tab {
      padding: 4px 6px;
      font-size: var(--imp-fs-2xs, 0.6875rem);
    }
    .uq-title {
      font-size: var(--imp-fs-sm, 0.875rem);
    }
    .uq-header-right {
      width: 100%;
      justify-content: space-between;
      gap: 6px;
    }
    .uq-glance-card {
      min-height: 0;
      padding: 8px 10px;
      gap: 2px;
    }
    .uq-header-right .imp-btn {
      min-height: 22px;
      padding: 1px 7px;
      font-size: 10.5px;
    }
    .slot-pool-view {
      gap: 2px;
    }
    .slot-pool-topbar {
      gap: 2px;
    }
    .slot-pool-topbar-right {
      width: 100%;
    }
    .slot-pool-topbar-right .slot-pool-seg-group {
      flex-wrap: nowrap;
      overflow-x: auto;
      scrollbar-width: none;
      max-width: 100%;
    }
    .slot-pool-topbar-right .slot-pool-seg-group::-webkit-scrollbar { display: none; }
    .slot-pool-topbar-right .slot-pool-seg-btn { flex: 0 0 auto; }
    .slot-pool-quick-strip {
      display: grid;
      grid-template-columns: repeat(2, minmax(0, 1fr));
      width: 100%;
      gap: 2px;
    }
    .slot-pool-quick-pill {
      min-height: 19px;
      padding: 1px 6px;
    }
    .slot-pool-status-bar {
      flex-direction: row;
      flex-wrap: nowrap;
      overflow-x: auto;
      scrollbar-width: none;
      white-space: nowrap;
      align-items: center;
      gap: 6px;
      padding: 1px 6px;
      font-size: 10px;
      line-height: 1.1;
    }
    .slot-pool-status-bar::-webkit-scrollbar { display: none; }
    .slot-pool-status-left { flex-wrap: nowrap; flex: 0 0 auto; }
    .slot-pool-bar-legend {
      flex-wrap: nowrap;
      overflow-x: auto;
      scrollbar-width: none;
      white-space: nowrap;
      gap: 6px;
      font-size: 10px;
      line-height: 1.1;
    }
    .slot-pool-bar-legend::-webkit-scrollbar { display: none; }
    .slot-pool-legend-item { flex: 0 0 auto; }
    .slot-pool-cards-grid {
      gap: 4px;
    }
    .slot-pool-card {
      padding: 3px 7px;
      gap: 1px;
    }
    .slot-pool-card .uq-card-hdr {
      gap: 4px;
      line-height: 1.1;
    }
    .slot-pool-card-title {
      font-size: 12px;
    }
    .slot-pool-card .imp-btn {
      min-height: 18px;
      padding: 0 6px;
      font-size: 10px;
    }
    .slot-pool-compact-cap {
      gap: 1px;
    }
    .slot-pool-compact-cap .slot-pool-gauge-track {
      display: none;
    }
    .slot-pool-layer1-primary {
      font-size: 11.5px;
      line-height: 1.1;
    }
    .slot-pool-card-endpoint {
      font-size: 10px;
      line-height: 1.1;
    }
    .slot-pool-matrix {
      row-gap: 1px;
    }
    .slot-pool-matrix-hdr {
      font-size: 10px;
      line-height: 1.1;
      padding-bottom: 0;
    }
    .slot-pool-matrix-row {
      padding: 0;
      row-gap: 1px;
    }
    .slot-pool-matrix-cells {
      font-size: 10px;
      line-height: 1.1;
    }
    .slot-pool-gauge-track,
    .slot-pool-m-track {
      height: 2px;
    }
    .slot-pool-compact-pool-line {
      font-size: 10px;
      line-height: 1.1;
    }
    .slot-pool-compact-footer {
      padding-top: 1px;
    }
    .slot-pool-card-links {
      gap: 2px 5px;
      padding-top: 0;
    }
    .slot-pool-mon-link {
      padding: 1px 5px;
      font-size: 10px;
    }
    .slot-pool-card-footer {
      font-size: 10px;
      gap: 2px 6px;
    }
    .slot-pool-topbar,
    .slot-pool-topbar-right,
    .slot-pool-seg-group {
      max-width: 100%;
      flex-wrap: wrap;
    }
    .slot-pool-seg-btn > button,
    button.slot-pool-seg-btn {
      padding: 2px 7px;
      font-size: 10.5px;
    }
    .slot-pool-compact-cap-meta {
      flex-wrap: wrap;
      gap: 2px 6px;
      font-size: 11px;
    }
    .slot-pool-drawer-toggle {
      flex-wrap: wrap;
      padding: 8px 10px;
      gap: 4px 8px;
    }
    .slot-pool-drawer-toggle > .uq-muted {
      white-space: normal;
      flex: 1 1 100%;
      order: 3;
      font-size: 11px;
    }
    .uq-provenance,
    .uq-freshness {
      white-space: normal;
      overflow-wrap: anywhere;
      font-size: 10.5px;
    }
  }
  @media (max-width: 640px) and (min-height: 600px) {
    .slot-pool-status-bar {
      flex-wrap: wrap;
      overflow-x: visible;
      white-space: normal;
      gap: 2px 8px;
      padding: 4px 8px;
      line-height: 1.3;
    }
    .slot-pool-status-left {
      flex-wrap: wrap;
      flex: 1 1 auto;
      gap: 2px 8px;
    }
    .slot-pool-bar-legend {
      flex-wrap: wrap;
      overflow-x: visible;
      white-space: normal;
      gap: 3px 10px;
      line-height: 1.3;
    }
    .slot-pool-legend-item {
      flex: 0 1 auto;
      min-width: 0;
      max-width: 100%;
    }
    .slot-pool-legend-swatch {
      flex-shrink: 0;
    }
  }
}`;

export function ensureUsageQuotaStyles(): void {
  if (
    typeof document === 'undefined' ||
    document.getElementById(USAGE_STYLE_ID)
  ) {
    return;
  }
  const css = document.createElement('style');
  css.id = USAGE_STYLE_ID;
  css.textContent = USAGE_QUOTA_CSS;
  document.head.appendChild(css);
}
