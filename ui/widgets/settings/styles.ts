const SETTINGS_STYLE_ID = 'imp-settings-widget-css';

const SETTINGS_WIDGET_CSS = `@layer widgets {
  .w-settings-pane { display: flex; flex-direction: column; gap: var(--imp-space-2); height: 100%; min-height: 0; contain: layout style; }
  .w-settings-panel { display: contents; }
  .w-settings-pane [hidden], .w-settings-panel[hidden] { display: none; }
  .w-settings-dialog-body { display: flex; flex-direction: column; gap: var(--imp-space-2); }
  .w-settings-sr-label > .imp-field-label {
    position: absolute; width: 1px; height: 1px; overflow: hidden; clip-path: inset(50%); white-space: nowrap;
  }
  .w-settings-hdr {
    display: flex; flex-direction: column; gap: var(--imp-space-2);
    padding: var(--imp-space-2); border: 1px solid var(--imp-hairline-strong, var(--bd)); border-radius: var(--imp-radius-md);
    background: var(--imp-surface-low, var(--soft));
  }
  .w-settings-hdr-top, .w-settings-hdr-bar {
    display: flex; flex-wrap: wrap; align-items: center; gap: var(--imp-space-2); width: 100%; min-width: 0;
  }
  .w-settings-theme-row { margin-top: var(--imp-space-1); }
  .w-settings-theme-field { flex-direction: row; align-items: center; gap: var(--imp-space-2); }
  .w-settings-theme-field > .imp-field-label { font-size: var(--imp-fs-xs); font-weight: 600; color: var(--muted); }
  .w-settings-hdr .imp-field-select {
    background-color: var(--imp-surface-base, var(--surface));
    border-color: var(--imp-hairline-strong, var(--bd));
    color: var(--fg);
  }
  .w-settings-pane .imp-btn-outlined {
    background: var(--imp-surface-base, var(--surface));
    border-color: var(--imp-hairline-strong, var(--bd));
    color: var(--fg);
  }
  @media (hover: hover) {
    .w-settings-pane .imp-btn-outlined:hover:not(:disabled) {
      background: var(--imp-state-hover, var(--imp-surface-high));
      border-color: var(--imp-outline, var(--bd));
      color: var(--fg);
    }
  }
  .w-settings-hdr-actions { display: inline-flex; align-items: center; gap: var(--imp-space-1); margin-left: auto; flex-shrink: 0; }
  .w-settings-hdr-actions[hidden] { display: none; }
  .w-settings-h1 { margin: 0; font-size: var(--imp-fs-md); font-weight: 700; line-height: 1.3; }
  .w-settings-path { font-family: var(--imp-font-mono); font-size: var(--imp-fs-xs); color: var(--muted); word-break: normal; overflow-wrap: anywhere; }
  .w-settings-hdr-bar .imp-tabs { flex: 1 1 280px; min-width: 0; max-width: 100%; overflow: visible; }
  .w-settings-hdr-bar .imp-tablist {
    display: flex; flex-wrap: nowrap; align-items: center; gap: var(--imp-space-1);
    overflow-x: auto; overflow-y: hidden; max-width: 100%; scrollbar-width: none; -webkit-overflow-scrolling: touch; min-width: 0;
    scroll-padding-inline: var(--imp-space-3); padding: 1px var(--imp-space-3) 2px 0;
  }
  .w-settings-hdr-bar .imp-tablist::-webkit-scrollbar { display: none; }
  .w-settings-hdr-bar .imp-tablist [role="tab"] { white-space: nowrap; flex-shrink: 0; }
  @media (max-width: 560px) {
    .w-settings-hdr-bar .imp-tablist {
      gap: 2px;
      padding-inline-end: var(--imp-space-4);
    }
    .w-settings-hdr-bar .imp-tablist [role="tab"] {
      padding: 0 var(--imp-space-2);
      font-size: var(--imp-fs-xs);
    }
  }
  .w-settings-stores { display: grid; grid-template-columns: repeat(auto-fit, minmax(260px, 1fr)); gap: var(--imp-space-2); }
  .w-settings-store-card { border-color: var(--imp-hairline, var(--bd)); background: var(--imp-surface-base, var(--surface)); min-width: 0; }
  .w-settings-store-card .imp-card-title { font-family: var(--imp-font-mono); font-size: var(--imp-fs-xs); }
  .w-settings-store-card .imp-card-body { display: flex; flex-direction: column; gap: var(--imp-space-2); }
  .w-settings-sources { display: flex; flex-wrap: wrap; gap: var(--imp-space-1); min-width: 0; max-width: 100%; }
  .w-settings-chip {
    font-size: var(--imp-fs-xs); padding: 2px var(--imp-space-2); border-radius: var(--imp-radius-pill);
    border: 1px solid var(--imp-hairline-strong, var(--bd)); background: var(--imp-surface-base, var(--surface));
    color: light-dark(var(--fg), var(--muted)); max-width: 100%; white-space: nowrap; overflow: hidden; text-overflow: ellipsis;
    box-sizing: border-box; font-variant-numeric: tabular-nums;
  }
  .w-settings-update-chip {
    color: var(--imp-on-accent-container); background: var(--imp-accent-container);
    border-color: var(--imp-ring-active); font-weight: 600;
  }
  .w-settings-scroll { flex: 1; min-height: 0; overflow: auto; display: flex; flex-direction: column; gap: var(--imp-space-2); padding-right: 2px; scrollbar-width: thin; scrollbar-color: var(--bd) transparent; contain: layout style; overflow-anchor: none; }
  .w-settings-tabs .imp-tab.is-active {
    background: light-dark(var(--imp-surface-base), var(--imp-surface-highest));
    border-color: var(--imp-hairline-strong);
    box-shadow: inset 0 -2px 0 var(--accent);
    color: var(--fg);
    font-weight: 600;
  }
  .w-settings-tabs .imp-tablist[data-indicator-ready="1"] > .imp-tab.is-active {
    box-shadow: none;
  }
  .w-settings-toolbar {
    margin-bottom: 0;
    padding: var(--imp-space-2); border-radius: var(--imp-radius-md);
    background: var(--imp-surface-low, var(--soft)); border: 1px solid var(--imp-hairline-strong, var(--bd));
  }
  .w-settings-search-field { flex: 1 1 180px; min-width: 0; }
  .w-settings-search-field .imp-field-control {
    font-family: var(--imp-font-mono); font-size: var(--imp-fs-xs);
    background: var(--imp-surface-base, var(--surface));
  }
  .w-settings-search-meta { font-size: var(--imp-fs-xs); color: var(--muted); white-space: nowrap; font-variant-numeric: tabular-nums; }
  .w-settings-section {
    border: 1px solid var(--imp-hairline-strong, var(--bd)); border-radius: var(--imp-radius-md);
    background: var(--imp-surface-low, var(--surface)); padding: var(--imp-space-2) var(--imp-space-3);
    display: flex; flex-direction: column; gap: var(--imp-space-2);
    content-visibility: auto; contain-intrinsic-size: auto 44px; contain: layout style;
  }
  .w-settings-section-hdr {
    display: flex; flex-wrap: wrap; align-items: center; gap: var(--imp-space-1) var(--imp-space-2);
    border-bottom: 1px solid var(--imp-hairline, var(--bd)); padding-bottom: var(--imp-space-1); cursor: pointer; user-select: none;
  }
  .w-settings-section[data-collapsed="1"] > .w-settings-section-hdr { border-bottom-color: transparent; padding-bottom: 0; }
  .w-settings-section-toggle {
    display: inline-flex; align-items: center; gap: var(--imp-space-1);
    background: transparent; border: 0; padding: 0; color: inherit; cursor: pointer;
    font: inherit; text-align: left; min-width: 0; border-radius: var(--imp-radius-xs);
  }
  .w-settings-section-chev {
    display: inline-flex; align-items: center; justify-content: center;
    width: 14px; height: 14px; font-size: var(--imp-fs-xs); color: var(--muted);
    transition: transform var(--imp-dur-fast) var(--imp-ease-out); flex-shrink: 0;
  }
  .w-settings-section[data-collapsed="0"] > .w-settings-section-hdr .w-settings-section-chev { transform: rotate(90deg); color: var(--accent); }
  .w-settings-section-title { font-family: var(--imp-font-mono); font-weight: 700; font-size: var(--imp-fs-sm); color: var(--accent); overflow-wrap: anywhere; }
  .w-settings-section-meta { font-variant-numeric: tabular-nums; }
  .w-settings-section-actions { display: inline-flex; flex-wrap: wrap; align-items: center; gap: var(--imp-space-1); margin-left: auto; }
  .w-settings-section-body { display: flex; flex-direction: column; gap: var(--imp-space-2); min-width: 0; }
  .w-settings-subhost {
    display: flex; flex-direction: column; gap: var(--imp-space-2);
    padding-left: var(--imp-space-2); border-left: 2px solid var(--imp-hairline, var(--bd)); min-width: 0;
  }
  .w-settings-fields { display: grid; grid-template-columns: repeat(auto-fit, minmax(260px, 1fr)); gap: var(--imp-space-2); align-items: start; }
  .w-settings-fields .imp-field.is-json, .w-settings-fields .imp-field.is-full { grid-column: 1 / -1; }
  .w-settings-fields .imp-field-label { font-family: var(--imp-font-mono); font-size: var(--imp-fs-xs); color: var(--fg); word-break: break-word; }
  .w-settings-fields .imp-field-control { font-family: var(--imp-font-mono); font-size: var(--imp-fs-xs); background: var(--imp-surface-base, var(--soft)); font-variant-numeric: tabular-nums; }
  .w-settings-fields .imp-field-hint, .w-settings-fields .imp-field-err { font-size: var(--imp-fs-xs); }
  .w-settings-desc { font-size: var(--imp-fs-xs); color: var(--muted); }
  .w-settings-quick-toggles {
    display: flex; flex-wrap: wrap; align-items: center; gap: var(--imp-space-1) var(--imp-space-3);
    padding-top: var(--imp-space-1); border-top: 1px solid var(--imp-hairline, var(--bd));
  }
  .w-settings-quick-toggles .imp-field { gap: var(--imp-space-1); }
  .w-settings-quick-toggles .imp-field-label { font-size: var(--imp-fs-xs); font-weight: 600; }
  .w-settings-raw-bar { margin-bottom: 0; }
  .w-settings-raw-field { flex: 1; display: flex; flex-direction: column; min-height: 0; }
  .w-settings-raw {
    flex: 1; min-height: 320px; width: 100%; resize: vertical;
    font-family: var(--imp-font-mono); font-size: var(--imp-fs-xs); line-height: 1.45;
    background: var(--imp-surface-low, var(--surface)); color: var(--fg);
    border: 1px solid var(--imp-hairline-strong, var(--bd)); border-radius: var(--imp-radius-md); padding: var(--imp-space-3);
  }
  .w-plugin-path-field { flex: 1 1 260px; min-width: 180px; }
  .w-plugin-row-card { border-color: var(--imp-hairline, var(--bd)); }
  .w-plugin-row-card .imp-card-body { display: flex; flex-direction: column; gap: var(--imp-space-1); }
  .w-plugin-row-bar { margin-bottom: 0; }
  .w-plugin-toggle .imp-field-label { font-weight: 600; }
  .w-plugin-state.running { border-color: var(--ok); color: var(--ok); }
  .w-plugin-state.starting, .w-plugin-state.stopping { border-color: var(--warn); color: var(--warn); }
  .w-plugin-state.error { border-color: var(--bad); color: var(--bad); }
  .w-plugin-meta { display: flex; flex-wrap: wrap; align-items: center; gap: var(--imp-space-2); font-size: var(--imp-fs-xs); color: var(--muted); font-variant-numeric: tabular-nums; }
  .w-settings-pane .w-card-actions { margin-bottom: 0; }
  .w-settings-prompt-actions { margin-bottom: 0; margin-top: var(--imp-space-1); }
  @media (hover: hover) {
    .w-plugin-toggle:hover { color: var(--accent); }
    .w-settings-pane .w-settings-remove-btn:hover,
    .w-settings-pane [data-action="plugin-remove"]:hover,
    .w-settings-pane [data-action="skill-path-remove"]:hover {
      color: var(--bad);
      border-color: color-mix(in oklch, var(--bad) 55%, transparent);
      background: var(--imp-bad-container);
    }
  }
  @media (prefers-reduced-motion: reduce) {
    .w-settings-pane *, .w-settings-pane *::before, .w-settings-pane *::after {
      transition: none; animation: none;
    }
  }
  .w-insp-card, .w-insp-card > .imp-card-body {
    display: flex; flex-direction: column; gap: var(--imp-space-2); min-width: 0; max-width: 100%;
  }
  .w-insp-summary, .w-insp-chips {
    display: flex; flex-wrap: wrap; align-items: center; gap: var(--imp-space-1); min-width: 0; max-width: 100%;
  }
  .w-insp-warnings { display: flex; flex-direction: column; gap: var(--imp-space-1); min-width: 0; }
  .w-insp-facet-tabs { min-width: 0; max-width: 100%; overflow: hidden; }
  .w-insp-facet-tabs .imp-tablist {
    display: flex; flex-wrap: nowrap; align-items: center; gap: var(--imp-space-1);
    overflow-x: auto; max-width: 100%; scrollbar-width: none; -webkit-overflow-scrolling: touch; min-width: 0;
  }
  .w-insp-facet-tabs .imp-tablist::-webkit-scrollbar { display: none; }
  .w-insp-facet-tabs .imp-tablist [role="tab"] { white-space: nowrap; flex-shrink: 0; }
  .w-insp-toolbar { gap: var(--imp-space-2); min-width: 0; }
  .w-insp-body, .w-insp-body .imp-list, .w-insp-scratch, .w-insp-form {
    display: flex; flex-direction: column; gap: var(--imp-space-2); min-width: 0; max-width: 100%;
  }
  .w-insp-item, .w-insp-result-card {
    border-color: var(--imp-hairline, var(--bd));
    background: var(--imp-surface-base, var(--surface));
    min-width: 0; max-width: 100%; box-sizing: border-box;
  }
  .w-insp-item .imp-card-title, .w-insp-result-card .imp-card-title {
    font-family: var(--imp-font-mono); font-size: var(--imp-fs-xs); overflow-wrap: anywhere;
  }
  .w-insp-item .imp-card-subtitle {
    font-size: var(--imp-fs-xs); font-variant-numeric: tabular-nums; overflow-wrap: anywhere;
  }
  .w-insp-item .imp-card-body, .w-insp-result-card .imp-card-body {
    display: flex; flex-direction: column; gap: var(--imp-space-1); min-width: 0;
  }
  .w-insp-item .imp-detail-kv, .w-insp-item .imp-toolbar, .w-insp-form .imp-toolbar { margin-bottom: 0; }
  .w-insp-item-compact { padding: var(--imp-space-1) var(--imp-space-2); }
  .w-insp-desc { font-size: var(--imp-fs-xs); color: var(--fg); line-height: 1.45; overflow-wrap: anywhere; }
  .w-insp-val {
    font-family: var(--imp-font-mono); font-size: var(--imp-fs-xs);
    padding: 1px var(--imp-space-1); border-radius: var(--imp-radius-xs);
    background: var(--imp-surface-low, var(--soft)); color: var(--fg);
    max-width: 100%; overflow-wrap: anywhere; font-variant-numeric: tabular-nums;
  }
  .w-insp-pre {
    margin: 0; padding: var(--imp-space-2); border-radius: var(--imp-radius-sm);
    border: 1px solid var(--imp-hairline, var(--bd));
    background: var(--imp-surface-low, var(--soft)); color: var(--fg);
    font-family: var(--imp-font-mono); font-size: var(--imp-fs-xs); line-height: 1.45;
    max-width: 100%; max-height: 280px; overflow: auto; box-sizing: border-box;
    font-variant-numeric: tabular-nums;
  }
  .w-insp-probe-bar { border-color: var(--imp-hairline, var(--bd)); min-width: 0; }
  .w-insp-probe-bar .imp-card-body { display: flex; flex-direction: column; gap: var(--imp-space-1); }
  .w-insp-layers {
    display: grid; grid-template-columns: repeat(auto-fit, minmax(170px, 1fr));
    gap: var(--imp-space-2); min-width: 0; max-width: 100%;
  }
  .w-insp-layer-card { border-color: var(--imp-hairline, var(--bd)); min-width: 0; opacity: 0.78; }
  .w-insp-layer-card.is-loaded { background: var(--imp-surface-base, var(--surface)); opacity: 1; }
  .w-insp-layer-card .imp-card-subtitle { font-family: var(--imp-font-mono); font-size: var(--imp-fs-xs); overflow-wrap: anywhere; }
  .w-insp-code-field .imp-field-textarea {
    font-family: var(--imp-font-mono); font-size: var(--imp-fs-xs); line-height: 1.45;
    background: var(--imp-surface-base, var(--surface));
  }
  .w-insp-details summary { font-size: var(--imp-fs-xs); color: var(--muted); cursor: pointer; }
  @media (max-width: 640px) {
    .w-settings-fields, .w-insp-layers { grid-template-columns: 1fr; gap: var(--imp-space-2); }
  }
}`;

export function ensureSettingsStyles(): void {
  if (typeof document === 'undefined' || document.getElementById(SETTINGS_STYLE_ID)) return;
  const css = document.createElement('style');
  css.id = SETTINGS_STYLE_ID;
  css.textContent = SETTINGS_WIDGET_CSS;
  document.head.appendChild(css);
}
