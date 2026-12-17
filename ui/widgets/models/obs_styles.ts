/** Registers the Models & Quota Observatory stylesheet injector. */
export function initObsStyles(): void {
  const CSS_ID = 'imp-models-widget-css';

  function ensureModelsStyles(): void {
    if (document.getElementById(CSS_ID)) return;
    const usage2ColCss = (row: number): string => `
.mobs-td-usage {
  grid-column: 1 / -1; grid-row: ${row}; justify-self: stretch; min-width: 0;
  display: block; padding-left: var(--imp-space-6);
  font-size: var(--imp-fs-2xs); line-height: 1.2; color: var(--muted);
}
.mobs-td-usage .mobs-mine-total-cell {
  display: flex; flex-direction: row; flex-wrap: wrap;
  gap: 2px 6px; align-items: baseline;
  font-size: var(--imp-fs-2xs); line-height: 1.2;
}
.mobs-td-usage .mobs-mine-total-row { white-space: nowrap; }`;
    const stackedTableCss = `
.mobs-table > thead { display: none; }
.mobs-table, .mobs-table > tbody { display: flex; flex-direction: column; width: 100%; }
.mobs-model-row {
  display: grid; grid-template-columns: var(--imp-touch-min) minmax(0, 1fr) auto 30px;
  align-items: center; gap: 2px 6px;
  padding: var(--imp-space-1) 6px;
  border-bottom: 1px solid var(--imp-hairline);
}
.mobs-model-row:not(.is-expanded):not(.hidden) {
  content-visibility: auto;
  contain-intrinsic-size: auto 44px;
}
.mobs-model-row:last-child { border-bottom: none; }
.mobs-model-row.is-expanded { border-bottom-color: transparent; }
.mobs-model-row.is-selected { box-shadow: inset 3px 0 0 var(--accent); }
.mobs-model-row.is-selected > td:first-child { box-shadow: none; }
.mobs-model-row > td { padding: 0; min-width: 0; border-bottom: none; }
.mobs-root .mobs-td-star {
  width: var(--imp-touch-min); min-height: var(--imp-touch-min); padding: 0;
  display: flex; align-items: center; justify-content: center;
}
.mobs-star-btn, .mobs-star-btn > button {
  min-width: var(--imp-touch-min); min-height: var(--imp-touch-min);
  width: var(--imp-touch-min); height: 100%; opacity: 1;
}
.mobs-root .mobs-td-toggle { width: 30px; padding: 0; }
.mobs-td-model { min-width: 0; }
.mobs-td-quota { min-width: 0; justify-self: end; }
${usage2ColCss(2)}
.mobs-td-cost { display: none; }
.mobs-model-detail-row { display: block; width: 100%; }
.mobs-model-detail-row > td { display: block; width: 100%; padding: 6px var(--imp-space-2) var(--imp-space-2); }
.mobs-surface-lanes { grid-template-columns: minmax(0, 1fr); }
.mobs-bucket-rem { margin-left: 0; }`;
    const narrowRowCss = `
.mobs-model-row {
  grid-template-columns: var(--imp-touch-min) minmax(0, 1fr) var(--imp-space-6);
  gap: 0 var(--imp-space-1); padding: 2px 6px;
}
.mobs-model-row:not(.is-expanded):not(.hidden) {
  contain-intrinsic-size: auto 76px;
}
.mobs-model-row.is-selected { box-shadow: inset 3px 0 0 var(--accent); }
.mobs-model-row.is-selected > td:first-child { box-shadow: none; }
.mobs-model-summary-line { gap: 0 var(--imp-space-1); flex-wrap: nowrap; overflow: hidden; min-height: 28px; }
.mobs-model-id { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.mobs-td-model .mobs-chip { padding: 0 var(--imp-space-1); font-size: var(--imp-fs-2xs); flex-shrink: 0; }
.mobs-root .mobs-td-star { grid-column: 1; grid-row: 1 / 3; align-self: stretch; width: var(--imp-touch-min); min-height: var(--imp-touch-min); }
.mobs-td-model { grid-column: 2; grid-row: 1; }
.mobs-root .mobs-td-toggle { grid-column: 3; grid-row: 1; width: var(--imp-space-6); }
.mobs-expand-btn, .mobs-expand-btn > button { min-width: var(--imp-space-6); width: var(--imp-space-6); padding: 2px; }
.mobs-td-quota { grid-column: 2 / 4; grid-row: 2; justify-self: start; min-height: 20px; }
${usage2ColCss(3)}
.mobs-td-usage .mobs-mine-total-cell { flex-wrap: nowrap; overflow: hidden; text-overflow: ellipsis; min-height: 16px; }`;
    const epTableCardCss = `
.mobs-ep-table-wrap { border: none; background: transparent; overflow-x: visible; }
.mobs-ep-table, .mobs-ep-table tbody { display: flex; flex-direction: column; gap: 6px; width: 100%; }
.mobs-ep-table thead { display: none; }
.mobs-ep-table tbody tr {
  display: grid; grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: var(--imp-space-1) 10px;
  padding: var(--imp-space-2) 10px; border-radius: var(--imp-radius-sm);
  border: 1px solid var(--imp-hairline); background: var(--imp-surface-base);
}
.mobs-ep-table tbody td {
  display: flex; align-items: baseline; justify-content: space-between; gap: 6px;
  padding: 2px var(--imp-space-1); border-bottom: none; white-space: normal;
  text-align: right; min-width: 0; border-radius: var(--imp-radius-xs);
}
.mobs-ep-table tbody td:nth-child(1) {
  grid-column: 1; grid-row: 1; justify-content: flex-start; text-align: left;
  padding: 0 0 var(--imp-space-1); border-bottom: 1px solid var(--imp-hairline); border-radius: 0;
}
.mobs-ep-table tbody td:nth-child(8) {
  grid-column: 2; grid-row: 1; justify-content: flex-end; text-align: right;
  padding: 0 0 var(--imp-space-1); border-bottom: 1px solid var(--imp-hairline); border-radius: 0;
}
.mobs-ep-table tbody td:nth-child(2) { grid-column: 1; grid-row: 2; }
.mobs-ep-table tbody td:nth-child(3) { grid-column: 1; grid-row: 3; }
.mobs-ep-table tbody td:nth-child(4) { grid-column: 1; grid-row: 4; }
.mobs-ep-table tbody td:nth-child(5) { grid-column: 2; grid-row: 2; }
.mobs-ep-table tbody td:nth-child(6) { grid-column: 2; grid-row: 3; }
.mobs-ep-table tbody td:nth-child(7) { grid-column: 2; grid-row: 4; }
.mobs-ep-table tbody td::before {
  content: attr(data-label); color: var(--muted); font-size: var(--imp-fs-2xs);
  font-weight: 600; text-align: left; flex-shrink: 0;
}
.mobs-ep-table tbody td:nth-child(1)::before,
.mobs-ep-table tbody td:nth-child(8)::before { display: none; }
.mobs-ep-table tbody td.mobs-cmp-mine { background: color-mix(in oklch, var(--accent) 4%, transparent); }
.mobs-ep-table tbody td.mobs-cmp-all { background: color-mix(in oklch, var(--ok) 4%, transparent); }`;

    const css = document.createElement('style');
    css.id = CSS_ID;
    css.textContent = `@layer widgets {
.mobs-root {
  display: flex; flex-direction: column; gap: var(--imp-space-1);
  container-type: inline-size; container-name: mobs;
  min-width: 0; color: var(--fg); font-size: var(--imp-fs-base);
  padding-bottom: calc(64px + var(--imp-space-1));
}
.mobs-root.mobs-root [hidden], .mobs-root .mobs-btn[hidden] { display: none; }
.mobs-hdr {
  display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between;
  gap: var(--imp-space-1) var(--imp-space-2); padding-bottom: var(--imp-space-1);
  border-bottom: 1px solid var(--bd);
}
.mobs-hdr-left, .mobs-hdr-right { display: flex; flex-wrap: wrap; align-items: center; gap: 6px; min-width: 0; }
.mobs-hdr-meta { min-width: 0; }
@container mobs (min-width: 780px) {
  .mobs-root .mobs-hdr { flex-wrap: nowrap; min-height: 36px; }
  .mobs-root .mobs-hdr-left { flex: 1 1 0; min-width: 0; flex-wrap: nowrap; }
  .mobs-root .mobs-hdr-meta { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; flex: 0 1 auto; }
  .mobs-root .mobs-hdr-right { flex-shrink: 0; flex-wrap: nowrap; }
}
.mobs-title { margin: 0; font-weight: 700; font-size: var(--imp-fs-md); line-height: 1.2; }
.mobs-status, .mobs-root .imp-badge.mobs-status {
  display: inline-flex; align-items: center; gap: var(--imp-space-1);
  font-size: var(--imp-fs-xs); font-weight: 600;
  color: var(--muted); white-space: nowrap;
  background: transparent; border: 0; padding: 0; min-height: 0; border-radius: 0;
}
.mobs-status-dot {
  width: 6px; height: 6px; border-radius: var(--imp-radius-pill);
  flex-shrink: 0; background: currentColor;
}
.mobs-status-with-dot::before {
  content: ''; width: 6px; height: 6px; border-radius: var(--imp-radius-pill);
  flex-shrink: 0; background: currentColor;
}
.mobs-status.is-live, .mobs-root .imp-badge.mobs-status.is-live, .mobs-ok { color: var(--ok); }
.mobs-status.is-warn, .mobs-root .imp-badge.mobs-status.is-warn, .mobs-warn { color: var(--warn); }
.mobs-status.is-bad, .mobs-root .imp-badge.mobs-status.is-bad { color: var(--bad); }
.mobs-status.is-accent, .mobs-root .imp-badge.mobs-status.is-accent { color: var(--accent); }
.mobs-bad { color: var(--bad); font-weight: 700; }
.mobs-btn-xs > button, button.mobs-btn-xs { min-height: 28px; padding: 2px var(--imp-space-2); font-size: var(--imp-fs-xs); }
.mobs-btn-icon > button, button.mobs-btn-icon { min-width: 28px; padding: 2px 6px; }
.mobs-table-wrap, .mobs-ep-table-wrap, .mobs-cmp-wrap { scrollbar-width: thin; scrollbar-color: var(--bd) transparent; }
@media (pointer: coarse), (max-width: 768px) { .mobs-btn-primary, .mobs-btn-primary > button { min-height: var(--imp-touch-min); } }
.mobs-advisor { min-width: 0; }
.mobs-toolbar-card { display: flex; flex-direction: column; gap: var(--imp-space-1); min-width: 0; }
.mobs-filter-shell { display: flex; flex-wrap: wrap; align-items: center; gap: 6px; width: 100%; min-width: 0; }
.mobs-filter-shell > imp-filter-bar { flex: 1 1 320px; min-width: 0; max-width: 100%; }
.mobs-out-of-filter { margin-top: 6px; }
.mobs-spark-wrap { display: flex; flex-direction: column; align-items: flex-end; gap: 2px; flex-shrink: 0; min-width: 120px; min-height: 44px; }
.mobs-spark-cap { font-size: var(--imp-fs-xs); color: var(--muted); white-space: nowrap; }
.mobs-buckets { display: flex; flex-direction: column; gap: 6px; }
.mobs-bucket {
  border: 1px solid transparent; border-radius: var(--imp-radius-md);
  background: var(--imp-surface-low); overflow: hidden;
}
.mobs-bucket.is-shared { box-shadow: inset 3px 0 0 color-mix(in oklch, var(--warn) 65%, transparent); }
.mobs-bucket.is-iso { box-shadow: inset 3px 0 0 color-mix(in oklch, var(--ok) 65%, transparent); }
.mobs-bucket > summary.mobs-bucket-head {
  padding: 6px 10px; background: var(--imp-surface-high);
  cursor: pointer; list-style: none;
  display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: 6px;
}
.mobs-bucket.is-shared > summary.mobs-bucket-head { background: var(--imp-warn-container); }
.mobs-bucket.is-iso > summary.mobs-bucket-head { background: var(--imp-ok-container); }
.mobs-bucket > summary.mobs-bucket-head::-webkit-details-marker { display: none; }
.mobs-bucket-title { display: flex; flex-wrap: wrap; align-items: center; gap: 6px; min-width: 0; font-size: var(--imp-fs-sm); }
.mobs-bucket-chev {
  display: inline-block; font-size: var(--imp-fs-xs); color: var(--muted);
  transition: transform var(--imp-dur-fast) var(--imp-ease-out);
}
.mobs-bucket[open] .mobs-bucket-chev { transform: rotate(90deg); }
.mobs-bucket-rem { display: flex; flex-wrap: wrap; align-items: center; gap: var(--imp-space-2); margin-left: auto; font-size: var(--imp-fs-xs); font-variant-numeric: tabular-nums; }
.mobs-mini-bar, .mobs-bar-wrap {
  height: 6px; border-radius: var(--imp-radius-pill);
  border: 1px solid transparent; background: var(--imp-surface-highest); overflow: hidden;
}
.mobs-mini-bar { width: 72px; display: inline-block; }
.mobs-bar-wrap { width: 100%; }
.mobs-bar-fill {
  width: 100%; height: 100%; display: block; transform-origin: left center;
  transition: transform var(--imp-dur-normal) var(--imp-ease-out);
}
.mobs-sparkline { width: 120px; height: 26px; display: block; flex-shrink: 0; }
.mobs-bucket-body { border-top: 1px solid var(--imp-hairline); display: flex; flex-direction: column; }
.mobs-bucket-strip {
  padding: 6px var(--imp-space-2); background: var(--imp-surface-base);
  border-bottom: 1px solid var(--imp-hairline);
  display: flex; flex-direction: column; gap: var(--imp-space-1); font-size: var(--imp-fs-xs);
}
.mobs-bucket-strip-top { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: var(--imp-space-2); }
.mobs-bucket-strip-meter { flex: 1 1 220px; min-width: 0; display: flex; flex-direction: column; gap: var(--imp-space-1); }
.mobs-bucket-rules { display: flex; flex-wrap: wrap; gap: var(--imp-space-1) var(--imp-space-2); color: var(--muted); font-size: var(--imp-fs-xs); }
.mobs-table-wrap {
  width: 100%; overflow-x: clip; border: 1px solid transparent;
  border-radius: var(--imp-radius-md); background: var(--imp-surface-low);
  contain: layout style; scrollbar-gutter: stable;
}
.mobs-table { width: 100%; border-collapse: separate; border-spacing: 0; font-size: var(--imp-fs-sm); }
.mobs-table, .mobs-table > thead, .mobs-table > tbody { display: flex; flex-direction: column; width: 100%; }
.mobs-table > thead { position: sticky; top: 0; z-index: 2; }
.mobs-table > thead > tr,
.mobs-model-row {
  display: grid;
  grid-template-columns: 36px minmax(0, 32fr) minmax(0, 23fr) minmax(0, 26fr) minmax(0, 19fr) 34px;
  align-items: center;
  width: 100%;
}
.mobs-table > thead > tr {
  background: var(--imp-surface-high);
  border-bottom: 1px solid var(--imp-hairline);
}
.mobs-table > thead > tr > th {
  text-align: left; padding: var(--imp-space-1) 6px;
  color: var(--muted); min-width: 0;
  font-size: var(--imp-fs-xs); font-weight: 700; white-space: nowrap;
}
.mobs-table .mobs-th-star { text-align: center; }
.mobs-table .mobs-th-toggle { text-align: center; }
.mobs-th-btn {
  appearance: none; background: none; border: 0; padding: 0; color: inherit;
  font: inherit; font-weight: 700; cursor: pointer; display: inline-flex;
  align-items: center; gap: var(--imp-space-1);
}
.mobs-th-btn.is-sorted { color: var(--fg); }
.mobs-model-row {
  cursor: pointer;
  min-height: 54px;
  border-bottom: 1px solid var(--imp-hairline);
  touch-action: manipulation; -webkit-tap-highlight-color: transparent;
}
.mobs-model-row:not(.is-expanded):not(.hidden) {
  content-visibility: auto;
  contain-intrinsic-size: auto 54px;
}
.mobs-root .mobs-model-row.hidden, .mobs-root .mobs-model-detail-row.hidden, .mobs-root .mobs-bucket.hidden, .mobs-root .mobs-table.hidden, .mobs-root .mobs-flat-empty.hidden {
  display: none;
}
.mobs-skeleton-wrap {
  display: flex; flex-direction: column; gap: var(--imp-space-2); padding: var(--imp-space-2);
  min-height: 760px;
  border: 1px solid var(--bd); border-radius: var(--imp-radius-md); background: var(--surface);
}
.mobs-flat-empty { display: block; padding: 6px; }
.mobs-model-row.is-starred { background: color-mix(in oklch, var(--warn) 7%, var(--imp-surface-base)); }
.mobs-model-row.is-expanded { background: var(--imp-surface-low); border-bottom-color: transparent; }
.mobs-model-row.is-selected { background: color-mix(in oklch, var(--accent) 10%, transparent); box-shadow: inset 3px 0 0 var(--accent); }
.mobs-model-row.is-selected > td:first-child { box-shadow: none; }
.mobs-model-row > td { padding: 2px 6px; min-width: 0; }
.mobs-model-row:last-child { border-bottom: none; }
.mobs-model-row > .mobs-td-star {
  display: flex; align-items: center; justify-content: center; padding: 0;
  user-select: none; -webkit-user-select: none;
}
.mobs-model-row > .mobs-td-toggle {
  display: flex; align-items: center; justify-content: center;
  padding: 2px var(--imp-space-1); user-select: none; -webkit-user-select: none;
}
.mobs-star-btn, .mobs-star-btn > button { color: var(--muted); min-width: 36px; min-height: 36px; font-size: 14px; line-height: 1; }
.mobs-star-btn.is-starred, .mobs-star-btn.is-starred > button { color: var(--warn); }
.mobs-expand-btn, .mobs-expand-btn > button { color: var(--muted); min-width: 28px; min-height: 28px; font-size: 13px; line-height: 1; }
.mobs-td-model { min-width: 0; overflow: hidden; }
.mobs-td-quota { min-width: 0; overflow: hidden; }
.mobs-td-usage { min-width: 0; overflow: hidden; font-variant-numeric: tabular-nums; font-size: var(--imp-fs-xs); }
.mobs-usage-col { display: contents; }
.mobs-usage-line { display: flex; flex-wrap: nowrap; align-items: center; gap: 2px var(--imp-space-1); line-height: 1.2; white-space: nowrap; }
.mobs-usage-lbl { font-weight: 700; color: var(--muted); font-size: var(--imp-fs-2xs); }
.mobs-td-cost { min-width: 0; overflow: hidden; }
.mobs-model-summary-line { display: flex; flex-wrap: wrap; align-items: center; gap: 0 6px; min-width: 0; }
.mobs-model-id { min-width: 0; overflow-wrap: break-word; }
.mobs-model-name-btn {
  appearance: none; display: inline-flex; align-items: center; background: transparent;
  border: 0; padding: 0; margin: 0; min-height: 28px;
  font: inherit; line-height: 1.2; font-weight: 700;
  color: inherit; text-align: left; cursor: pointer; touch-action: manipulation; user-select: none;
}
.mobs-summary-status, .mobs-lane-summary { font-variant-numeric: tabular-nums; }
.mobs-quota-lanes-summary { display: flex; flex-wrap: wrap; align-items: center; gap: 2px 10px; min-width: 0; }
.mobs-lane-name { font-weight: 600; color: var(--muted); }
.mobs-cost-compact { white-space: normal; overflow-wrap: anywhere; font-variant-numeric: tabular-nums; }
.mobs-model-detail-row { display: block; width: 100%; border-bottom: 1px solid var(--imp-hairline); }
.mobs-model-detail-row:last-child { border-bottom: none; }
.mobs-model-detail-row.is-starred > td { background: color-mix(in oklch, var(--warn) 7%, var(--imp-surface-low)); }
.mobs-td-detail { display: block; width: 100%; padding: 6px var(--imp-space-2) var(--imp-space-2); background: var(--imp-surface-base); min-width: 0; }
.mobs-detail-panel { display: flex; flex-direction: column; gap: 6px; min-width: 0; }
.mobs-detail-meta { display: flex; flex-wrap: wrap; align-items: center; gap: var(--imp-space-1) 6px; min-width: 0; }
.mobs-detail-name { font-weight: 600; font-size: var(--imp-fs-xs); color: var(--fg); }
.mobs-detail-lane, .mobs-surface-lane {
  display: flex; flex-direction: column; gap: var(--imp-space-1); min-width: 0;
  padding: 6px var(--imp-space-2); border-radius: var(--imp-radius-sm);
  border: 1px solid transparent; background: var(--imp-surface-low);
}
.mobs-model-col { display: flex; flex-direction: column; gap: var(--imp-space-1); min-width: 0; }
.mobs-quota-top { display: flex; flex-wrap: wrap; align-items: center; gap: 6px var(--imp-space-2); min-width: 0; }
.mobs-quota-headroom {
  display: inline-flex; flex-wrap: wrap; align-items: center; gap: 6px;
  min-width: 0; max-width: 100%; font-size: var(--imp-fs-xs); font-variant-numeric: tabular-nums;
}
.mobs-quota-headline { font-weight: 700; color: var(--fg); font-variant-numeric: tabular-nums; }
.mobs-quota-detail {
  display: flex; flex-direction: column; gap: var(--imp-space-1); min-width: 0;
  overflow-wrap: anywhere; font-size: var(--imp-fs-xs); font-variant-numeric: tabular-nums;
}
.mobs-quota-rules { color: var(--muted); font-size: var(--imp-fs-xs); line-height: 1.35; overflow-wrap: anywhere; }
.mobs-surface-lanes { display: grid; grid-template-columns: repeat(auto-fit, minmax(250px, 1fr)); gap: 6px; min-width: 0; }
.mobs-surface-lane-hdr { display: flex; flex-wrap: wrap; align-items: center; gap: var(--imp-space-1); }
.mobs-surface-status-lanes { display: flex; flex-direction: column; gap: 6px; min-width: 0; }
.mobs-surface-status-lane { display: flex; flex-direction: column; gap: 2px; min-width: 0; }
.mobs-cost-limits { margin-top: 2px; line-height: 1.35; }
.mobs-chip-row { display: flex; flex-wrap: wrap; align-items: center; gap: var(--imp-space-1) var(--imp-space-2); }
.mobs-chip { font-family: var(--imp-font-mono); max-width: 100%; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.mobs-mono { font-family: var(--imp-font-mono); font-size: var(--imp-fs-xs); }
.mobs-muted { color: var(--muted); font-size: var(--imp-fs-xs); }
.mobs-status-details { margin-top: 2px; }
.mobs-status-details > summary { font-size: var(--imp-fs-xs); color: var(--accent); cursor: pointer; user-select: none; }
.mobs-status-box {
  margin-top: var(--imp-space-1); padding: 6px var(--imp-space-2);
  border-radius: var(--imp-radius-sm); background: var(--imp-surface-high);
  font-size: var(--imp-fs-xs); display: flex; flex-direction: column; gap: var(--imp-space-1); overflow-wrap: anywhere;
}
.mobs-ep-item {
  display: flex; flex-direction: column; gap: var(--imp-space-1);
  padding-top: var(--imp-space-1); border-top: 1px dashed var(--imp-hairline);
}
.mobs-ep-item:first-child { padding-top: 0; border-top: 0; }
.mobs-ep-url-row { display: flex; align-items: center; gap: 6px; min-width: 0; }
.mobs-ep-url { flex: 1 1 auto; min-width: 0; overflow-wrap: anywhere; font-family: var(--imp-font-mono); font-size: var(--imp-fs-xs); color: var(--fg); }
.mobs-ep-link { color: var(--accent); text-decoration: underline; font-family: var(--imp-font-mono); font-size: var(--imp-fs-xs); }
@media (hover: hover) {
  .mobs-model-name-btn:hover { color: var(--accent); text-decoration: underline; }
  .mobs-model-row:hover { background: var(--imp-surface-low); }
  .mobs-star-btn:hover, .mobs-star-btn > button:hover { color: var(--warn); background: color-mix(in oklch, var(--warn) 10%, transparent); }
  .mobs-th-btn:hover { color: var(--fg); }
}
@media (pointer: coarse) {
  .mobs-btn, .mobs-btn > button, .mobs-model-name-btn { min-height: 36px; }
  .mobs-btn-xs, .mobs-btn-xs > button { min-height: var(--imp-touch-min); }
  .mobs-td-star { width: var(--imp-touch-min); }
  .mobs-star-btn, .mobs-star-btn > button { min-width: var(--imp-touch-min); min-height: var(--imp-touch-min); opacity: 1; }
  .mobs-expand-btn, .mobs-expand-btn > button { min-width: 36px; min-height: 36px; opacity: 1; }
}
@media (max-width: 860px) {
  .mobs-th-cost, .mobs-td-cost { display: none; }
  .mobs-table > thead > tr,
  .mobs-model-row {
    grid-template-columns: 36px minmax(0, 38fr) minmax(0, 28fr) minmax(0, 34fr) 34px;
  }
}
@container mobs (max-width: 680px) {
  .mobs-th-cost, .mobs-td-cost { display: none; }
  .mobs-table > thead > tr,
  .mobs-model-row {
    grid-template-columns: 36px minmax(0, 38fr) minmax(0, 28fr) minmax(0, 34fr) 34px;
  }
}
@media (max-width: 720px) {
  .mobs-root { gap: var(--imp-space-1); }
  .mobs-hdr { gap: var(--imp-space-1) 6px; padding-bottom: var(--imp-space-1); }
  .mobs-hdr-left, .mobs-hdr-right { gap: var(--imp-space-1); }
  ${stackedTableCss}
}
@container mobs (max-width: 600px) { ${stackedTableCss} }
@media (max-width: 520px) {
  .mobs-root { gap: 2px; }
  .mobs-hdr { gap: 2px 6px; padding-bottom: 2px; flex-wrap: wrap; }
  .mobs-hdr .mobs-title { display: none; }
  .mobs-hdr-left { flex-wrap: nowrap; overflow: hidden; flex: 0 1 auto; }
  .mobs-hdr-left .mobs-muted { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; min-width: 0; }
  .mobs-hdr-right { flex-wrap: wrap; flex: 1 1 auto; justify-content: flex-end; gap: var(--imp-space-1); }
  .mobs-hdr-right .mobs-btn, .mobs-hdr-right .mobs-btn > button { padding: 2px var(--imp-space-2); min-height: 26px; font-size: var(--imp-fs-2xs); }
  ${narrowRowCss}
  ${epTableCardCss}
}
@media (prefers-reduced-motion: reduce) {
  .mobs-root .mobs-bucket-chev, .mobs-root .mobs-bar-fill, .mobs-root .mobs-btn, .mobs-root .mobs-star-btn {
    transition: none; transform: none;
  }
}
.mobs-cmp-wrap {
  display: flex; flex-direction: column; gap: var(--imp-space-1); width: 100%; overflow-x: auto;
  border-radius: var(--imp-radius-sm); border: 1px solid var(--imp-hairline);
  background: var(--imp-surface-base);
}
.mobs-cmp-tbl:not(.mdet-ep-table) {
  display: table; width: 100%; table-layout: fixed; border-collapse: collapse;
  font-size: var(--imp-fs-xs); font-variant-numeric: tabular-nums;
}
.mobs-cmp-tbl:not(.mdet-ep-table) > thead { display: table-header-group; }
.mobs-cmp-tbl:not(.mdet-ep-table) > tbody { display: table-row-group; }
.mobs-cmp-tbl:not(.mdet-ep-table) > thead > tr,
.mobs-cmp-tbl:not(.mdet-ep-table) > tbody > tr { display: table-row; }
.mobs-cmp-tbl:not(.mdet-ep-table) th,
.mobs-cmp-tbl:not(.mdet-ep-table) td { display: table-cell; vertical-align: middle; }
.mobs-cmp-tbl th {
  text-align: left; padding: var(--imp-space-1) 6px; background: var(--imp-surface-high);
  color: var(--muted); font-weight: 700;
  border-bottom: 1px solid var(--imp-hairline); white-space: nowrap;
}
.mobs-cmp-tbl:not(.mdet-ep-table) th:first-child,
.mobs-cmp-tbl:not(.mdet-ep-table) td.mobs-cmp-metric { width: 44%; white-space: normal; overflow-wrap: anywhere; }
.mobs-cmp-tbl:not(.mdet-ep-table) th.mobs-cmp-mine,
.mobs-cmp-tbl:not(.mdet-ep-table) td.mobs-cmp-mine,
.mobs-cmp-tbl:not(.mdet-ep-table) th.mobs-cmp-all,
.mobs-cmp-tbl:not(.mdet-ep-table) td.mobs-cmp-all { width: 28%; white-space: normal; overflow-wrap: anywhere; }
.mobs-cmp-tbl td { padding: var(--imp-space-1) 6px; border-bottom: 1px solid var(--imp-hairline); white-space: normal; }
.mobs-cmp-tbl tr:last-child td { border-bottom: none; }
.mobs-cmp-tbl .num, .mobs-ep-table .num { text-align: right; }
.mobs-cmp-tbl .mobs-cmp-mine { background: color-mix(in oklch, var(--accent) 4%, transparent); font-weight: 600; }
.mobs-cmp-tbl th.mobs-cmp-mine { color: var(--accent); }
.mobs-cmp-tbl .mobs-cmp-all { background: color-mix(in oklch, var(--ok) 4%, transparent); }
.mobs-cmp-note { padding: 0 var(--imp-space-2) 6px; font-size: var(--imp-fs-2xs); }
.mobs-usage-compare {
  display: flex; flex-direction: column; gap: 6px;
  padding: 6px var(--imp-space-2); border-radius: var(--imp-radius-sm);
  background: var(--imp-surface-low); font-size: var(--imp-fs-xs); font-variant-numeric: tabular-nums;
}
.mobs-usage-compare-hdr { font-weight: 600; color: var(--fg); display: flex; align-items: center; gap: 6px; flex-wrap: wrap; }
.mobs-view-tabs { align-self: flex-start; }
.mobs-adv-mobile-bar, .mobs-mobile-filters-btn { display: none; }
.mobs-adv-body { display: flex; flex-direction: column; gap: 6px; width: 100%; }
@container mobs (max-width: 520px) {
  .mobs-root.mobs-root { padding: var(--imp-space-1) var(--imp-space-2); gap: var(--imp-space-1); }
  .mobs-root .mobs-hdr { flex-wrap: wrap; align-items: center; gap: 4px 6px; overflow-x: visible; padding-bottom: 4px; }
  .mobs-hdr::-webkit-scrollbar, .mobs-toolbar-card .imp-filter-chips::-webkit-scrollbar, .mobs-view-tabs::-webkit-scrollbar { display: none; }
  .mobs-root .mobs-hdr-left { flex-shrink: 0; gap: var(--imp-space-1); }
  .mobs-root .mobs-hdr-left .mobs-title, .mobs-root .mobs-hdr-left .mobs-muted, .mobs-root .mobs-hdr-meta { display: none; }
  .mobs-root .mobs-hdr-left .mobs-status { flex-shrink: 0; }
  .mobs-root .mobs-hdr-right { flex-wrap: wrap; flex: 1 1 100%; justify-content: flex-start; gap: var(--imp-space-1); }
  .mobs-hdr-right .mobs-btn, .mobs-hdr-right .mobs-btn > button { padding: 2px 6px; min-height: var(--imp-space-6); font-size: var(--imp-fs-2xs); }
  .mobs-view-tabs { padding: 2px; gap: 2px; flex-wrap: nowrap; overflow-x: auto; max-width: 100%; scrollbar-width: none; }
  .mobs-root .mobs-view-tab { font-size: var(--imp-fs-2xs); min-height: 28px; padding: 2px 6px; white-space: nowrap; }
  .mobs-root .mobs-advisor { padding: var(--imp-space-1) var(--imp-space-2); gap: var(--imp-space-1); }
  .mobs-adv-mobile-bar { display: flex; align-items: center; justify-content: space-between; gap: var(--imp-space-2); width: 100%; min-height: var(--imp-touch-min); }
  .mobs-adv-mobile-bar.is-bad .mobs-adv-mobile-summary { color: var(--bad); }
  .mobs-adv-mobile-bar.is-warn .mobs-adv-mobile-summary { color: var(--warn); }
  .mobs-adv-mobile-summary { font-size: var(--imp-fs-xs); font-weight: 700; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .mobs-root .mobs-adv-toggle-btn, .mobs-root .mobs-adv-toggle-btn > button,
  .mobs-root .mobs-mobile-filters-btn, .mobs-root .mobs-mobile-filters-btn > button {
    flex: 0 0 auto; min-height: var(--imp-touch-min); min-width: var(--imp-touch-min);
    padding: 0 var(--imp-space-3); font-size: var(--imp-fs-xs); font-weight: 600; white-space: nowrap;
  }
  .mobs-root .mobs-advisor[data-mobile-expanded="0"] .mobs-adv-body { display: none; }
  .mobs-root .mobs-toolbar-card { position: relative; z-index: 20; padding: var(--imp-space-1) 6px; }
  .mobs-root .mobs-filter-shell { position: relative; display: flex; flex-wrap: nowrap; align-items: center; gap: 6px; }
  .mobs-toolbar-card .imp-filter-bar { flex: 1 1 auto; min-width: 0; display: flex; flex-wrap: nowrap; align-items: center; gap: 6px; }
  .mobs-toolbar-card .imp-filter-search-wrap { flex: 1 1 auto; min-width: 0; width: 100%; }
  .mobs-toolbar-card .imp-filter-search { width: 100%; min-height: var(--imp-touch-min); padding: 0 10px; }
  .mobs-toolbar-card .imp-filter-input { min-height: var(--imp-space-10); height: var(--imp-space-10); width: 100%; min-width: 0; padding: 2px 0; font-size: var(--imp-fs-sm); }
  .mobs-root .mobs-mobile-filters-btn { display: inline-flex; align-items: center; justify-content: center; flex: 0 0 auto; }
  .mobs-mobile-filters-btn.active, .mobs-mobile-filters-btn.active > button { border-color: color-mix(in oklch, var(--accent) 45%, var(--bd)); color: var(--accent); }
  .mobs-root .mobs-toolbar-card[data-mobile-filters-open="0"] .imp-filter-controls,
  .mobs-root .mobs-toolbar-card[data-mobile-filters-open="0"] .imp-filter-chips,
  .mobs-root .mobs-toolbar-card[data-mobile-filters-open="0"] [data-mobs-toggle-all="1"] { display: none; }
  .mobs-root .mobs-toolbar-card[data-mobile-filters-open="1"] .imp-filter-controls {
    position: absolute; top: calc(100% + 4px); left: 0; right: 0; z-index: 25;
    display: flex; flex-wrap: wrap; align-items: center; gap: 6px;
    padding: 8px; border-radius: var(--imp-radius-md);
    border: 1px solid var(--imp-hairline-strong, var(--bd));
    background: var(--imp-surface-high);
    box-shadow: 0 10px 24px color-mix(in srgb, var(--fg) 18%, transparent);
  }
  .mobs-root .mobs-toolbar-card[data-mobile-filters-open="1"] [data-mobs-toggle-all="1"] { display: none; }
  .mobs-toolbar-card .imp-filter-chips { display: flex; flex-wrap: nowrap; overflow-x: auto; max-width: 100%; gap: var(--imp-space-1); scrollbar-width: none; padding-bottom: 2px; }
  .mobs-toolbar-card .imp-chip { flex: 0 0 auto; min-height: 36px; padding: var(--imp-space-1) 10px; font-size: var(--imp-fs-xs); white-space: nowrap; }
  .mobs-toolbar-card .imp-filter-select, .mobs-toolbar-card .imp-btn { min-height: var(--imp-space-10); height: var(--imp-space-10); padding: 2px var(--imp-space-2); font-size: var(--imp-fs-xs); }
  .mobs-root .mobs-table thead th { padding: var(--imp-space-1) 6px; }
  ${narrowRowCss}
}
@container mobs (max-width: 420px) {
  .mobs-root .mobs-adv-mobile-bar, .mobs-root .mobs-adv-toggle-btn, .mobs-root .mobs-adv-toggle-btn > button,
  .mobs-root .mobs-mobile-filters-btn, .mobs-root .mobs-mobile-filters-btn > button,
  .mobs-root .mobs-toolbar-card .imp-filter-search { min-height: var(--imp-space-10); }
}
.mobs-backends-grid { display: grid; grid-template-columns: repeat(auto-fill, minmax(220px, 1fr)); gap: 10px; }
.mobs-backend-card, .mobs-slot-card { min-width: 0; }
.mobs-slot-card .imp-card-body { display: flex; flex-direction: column; gap: 6px; }
.mobs-empty-prov-details { border: 1px solid var(--imp-hairline); border-radius: var(--imp-radius-md); background: var(--imp-surface-low); padding: 6px 10px; }
.mobs-empty-prov-details > summary { cursor: pointer; font-size: var(--imp-fs-xs); color: var(--muted); font-weight: 600; list-style: none; display: flex; align-items: center; gap: 6px; }
.mobs-empty-prov-details[open] > summary { margin-bottom: var(--imp-space-2); }
.mobs-limit-cell { display: flex; flex-direction: column; gap: 2px; font-size: var(--imp-fs-xs); font-variant-numeric: tabular-nums; }
.mobs-limit-primary { font-weight: 600; color: var(--fg); white-space: nowrap; }
.mobs-limit-primary.is-bad { color: var(--bad); }
.mobs-limit-primary.is-warn { color: var(--warn); }
.mobs-limit-primary.is-live { color: var(--ok); }
.mobs-limit-sub { font-size: var(--imp-fs-2xs); color: var(--muted); white-space: nowrap; }
.mobs-view-panel { display: flex; flex-direction: column; gap: var(--imp-space-2); }
.mobs-scope-banner {
  display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between;
  gap: 6px var(--imp-space-3); padding: 6px 10px;
  border-radius: var(--imp-radius-sm); background: var(--imp-surface-low);
  border: 1px solid var(--imp-hairline); font-size: var(--imp-fs-xs);
}
.mobs-inferred-chip { text-transform: uppercase; letter-spacing: 0.05em; }
.mobs-slot-grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(260px, 1fr)); gap: var(--imp-space-2); }
.mobs-slot-guard {
  display: flex; align-items: center; justify-content: space-between; gap: 6px; flex-wrap: wrap;
  padding: var(--imp-space-1) var(--imp-space-2); border-radius: var(--imp-radius-xs);
  background: var(--imp-surface-low); border: 1px solid var(--imp-hairline);
  font-size: var(--imp-fs-xs); font-variant-numeric: tabular-nums;
}
.mobs-slot-ep-list { font-size: var(--imp-fs-xs); font-variant-numeric: tabular-nums; }
.mobs-slot-ep-row {
  display: flex; align-items: center; justify-content: space-between; gap: var(--imp-space-2); flex-wrap: wrap;
  padding: var(--imp-space-1) 6px; border-radius: var(--imp-radius-xs);
  background: var(--imp-surface-low);
}
.mobs-slot-variants summary { cursor: pointer; font-size: var(--imp-fs-xs); color: var(--accent); user-select: none; }
.mobs-ep-table-wrap { width: 100%; overflow-x: auto; border-radius: var(--imp-radius-sm); background: var(--imp-surface-base); }
.mobs-ep-table { width: 100%; border-collapse: collapse; font-size: var(--imp-fs-2xs); font-variant-numeric: tabular-nums; }
.mobs-ep-table th {
  text-align: left; padding: var(--imp-space-1); color: var(--muted); font-weight: 700;
  line-height: 1.2; background: var(--imp-surface-high);
  border-bottom: 1px solid var(--imp-hairline); white-space: normal;
}
.mobs-ep-table td { padding: var(--imp-space-1); border-bottom: 1px solid var(--imp-hairline); white-space: nowrap; }
.mobs-ep-table td:first-child, .mobs-ep-table td:nth-child(4) { white-space: normal; }
.mobs-ep-table tr:last-child td { border-bottom: none; }
.mobs-mine-total-cell { display: flex; flex-direction: column; gap: 2px; min-width: 0; font-size: var(--imp-fs-xs); line-height: 1.35; font-variant-numeric: tabular-nums; }
.mobs-mine-total-row { display: flex; align-items: baseline; justify-content: flex-start; gap: var(--imp-space-1); flex-wrap: nowrap; white-space: nowrap; }
.mobs-mine-total-lbl { color: var(--muted); font-size: var(--imp-fs-2xs); font-weight: 600; }
.mobs-mine-total-val { color: var(--fg); font-weight: 600; }
.mobs-slot-metrics { display: flex; flex-wrap: wrap; gap: var(--imp-space-1) 6px; }
.mobs-slot-metric-chip { font-family: var(--imp-font-mono); white-space: nowrap; }
.mobs-exp-sections { display: flex; flex-direction: column; gap: var(--imp-space-2); min-width: 0; }
.mobs-exp-sec {
  display: flex; flex-direction: column; gap: 6px;
  padding: var(--imp-space-2) 10px; border-radius: var(--imp-radius-sm);
  background: var(--imp-surface-base); border: 1px solid var(--imp-hairline); min-width: 0;
}
.mobs-exp-sec-hdr { display: flex; align-items: center; justify-content: space-between; gap: var(--imp-space-2); flex-wrap: wrap; }
.mobs-exp-sec-title {
  display: inline-flex; align-items: center; gap: 6px;
  font-size: var(--imp-fs-2xs); font-weight: 700;
  text-transform: uppercase; letter-spacing: 0.05em; color: var(--muted); margin: 0;
}
.mobs-exp-ep-list { display: flex; flex-direction: column; gap: var(--imp-space-1); min-width: 0; }
.mobs-exp-ep-row {
  display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between;
  gap: 6px 10px; padding: var(--imp-space-1) var(--imp-space-2);
  border-radius: var(--imp-radius-xs); background: var(--imp-surface-low);
  border: 1px solid var(--imp-hairline); font-size: var(--imp-fs-xs); min-width: 0;
}
.mobs-exp-ep-meta { display: flex; flex-wrap: wrap; align-items: center; gap: 6px; min-width: 0; }
.mobs-exp-ep-host { max-width: 240px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; font-family: var(--imp-font-mono); font-size: var(--imp-fs-2xs); color: var(--muted); }
.mobs-exp-actions { display: flex; flex-wrap: wrap; align-items: center; justify-content: flex-end; gap: 6px; padding-top: 2px; }
.mobs-exp-sources summary { cursor: pointer; font-size: var(--imp-fs-xs); font-weight: 600; color: var(--muted); user-select: none; }
.mobs-exp-sources[open] summary { margin-bottom: 6px; color: var(--fg); }
.mobs-exp-health-lines { display: flex; flex-direction: column; gap: var(--imp-space-1); font-size: var(--imp-fs-xs); color: var(--fg); }
@container mobs (max-width: 680px) {
  ${epTableCardCss}
  .mobs-mine-total-cell { font-size: var(--imp-fs-2xs); line-height: 1.2; }
  .mobs-exp-ep-host { max-width: 170px; }
  .mobs-exp-actions { justify-content: flex-start; }
}
.mobs-root .mobs-advisor[hidden] { display: none; }
.mobs-root .mobs-adv-banner-row { display: flex; align-items: center; flex-wrap: wrap; gap: var(--imp-space-2); width: 100%; }
.mobs-root .mobs-adv-banner-row imp-banner { flex: 1 1 320px; min-width: 0; }
.mobs-root .mobs-adv-select-field { flex: 0 1 auto; min-width: 0; }
.mobs-root .mobs-adv-select-field > .imp-field-label { position: absolute; width: 1px; height: 1px; overflow: hidden; clip-path: inset(50%); white-space: nowrap; }
.mobs-root .mobs-adv-banner-row .imp-field-select { width: auto; max-width: 240px; flex: 0 1 auto; min-width: 0; }
.mobs-root .mobs-rollups-tab.active {
  background: var(--imp-accent-container);
  color: var(--imp-on-accent-container);
  border-color: color-mix(in oklab, var(--accent) 45%, transparent);
  font-weight: 600;
}
@container mobs (max-width: 520px) {
  .mobs-root { gap: var(--imp-space-1); }
  .mobs-root .mobs-hdr { padding-bottom: 2px; gap: 2px 6px; }
  .mobs-root .mobs-adv-banner-row { gap: var(--imp-space-1); }
  .mobs-root .mobs-adv-banner-row imp-banner { padding: var(--imp-space-1) var(--imp-space-2); gap: var(--imp-space-1) var(--imp-space-2); line-height: 1.2; }
  .mobs-root .mobs-adv-banner-row .imp-banner-action { min-height: 28px; padding: 2px var(--imp-space-2); }
  .mobs-root .mobs-adv-banner-row .mobs-adv-select-field { flex: 1 1 160px; }
  .mobs-root .mobs-adv-banner-row .imp-field-select { min-height: 28px; height: 28px; padding: 2px var(--imp-space-6) 2px var(--imp-space-2); width: 100%; max-width: none; min-width: 0; }
}
@media (pointer: coarse), (max-width: 768px) {
  .mobs-root .mobs-adv-banner-row select,
  .mobs-root .mobs-adv-banner-row button { min-height: var(--imp-touch-min); box-sizing: border-box; }
  .mobs-root .mobs-adv-banner-row select { font-size: var(--imp-fs-xs); }
}
}`;
    document.head.appendChild(css);
  }

  const g = window as unknown as { __IMP_MODELS_STYLES?: () => void };
  g.__IMP_MODELS_STYLES = ensureModelsStyles;

}
