const AGENTS_STYLE_ID = 'imp-agent-manager-css';

const AGENT_MANAGER_CSS = `@layer widgets {
  .am-toolbar { display: flex; flex-direction: column; align-items: stretch; gap: var(--imp-space-1); padding: var(--imp-space-2); border-radius: var(--imp-radius-md); border: 1px solid transparent; background: var(--imp-surface-low, var(--soft)); }
  .am-toolbar-main { display: flex; flex-wrap: wrap; align-items: center; gap: var(--imp-space-1) var(--imp-space-2); width: 100%; min-width: 0; }
  .am-filter { flex: 1 1 150px; min-width: 120px; font-size: var(--imp-fs-xs); min-height: 28px; }
  .am-toolbar-btns { display: inline-flex; align-items: center; gap: var(--imp-space-1); flex: 0 0 auto; flex-wrap: nowrap; }
  .am-toolbar .imp-btn { white-space: nowrap; flex: 0 0 auto; }
  .am-bulk-bar { display: flex; flex-wrap: wrap; align-items: center; gap: var(--imp-space-1); width: 100%; padding-top: var(--imp-space-1); border-top: 1px solid var(--imp-hairline, var(--bd)); }
  .am-bulk-bar[hidden] { display: none; }
  .am-bulk-res { display: flex; align-items: center; justify-content: space-between; gap: var(--imp-space-2); padding: var(--imp-space-2); border-radius: var(--imp-radius-sm); border: 1px solid transparent; background: var(--imp-surface-high, var(--soft)); font-size: var(--imp-fs-xs); }
  .am-bulk-res[hidden] { display: none; }
  .am-bulk-res.ok { border-color: color-mix(in oklch, var(--working) 45%, transparent); }
  .am-bulk-res.err { border-color: color-mix(in oklch, var(--bad) 45%, transparent); color: var(--bad); }
  .am-bulk-close { padding: 1px var(--imp-space-2); font-size: var(--imp-fs-xs); }
  .am-group { border-top: 1px solid var(--imp-hairline, var(--bd)); padding: var(--imp-space-2) 0; background: transparent; }
  .am-group:first-child { border-top: 0; padding-top: 2px; }
  .am-group.is-attention { border-top: 1px solid color-mix(in srgb, var(--waiting) 45%, var(--bd)); padding-left: 0; }
  .am-group.is-attention.is-err { border-top-color: color-mix(in srgb, var(--bad) 50%, var(--bd)); }
  .am-group.is-attention > .imp-section-hdr { background: color-mix(in srgb, var(--waiting) 8%, var(--soft)); border-radius: var(--imp-radius-sm); padding: var(--imp-space-1) var(--imp-space-2); }
  .am-group.is-attention.is-err > .imp-section-hdr { background: color-mix(in srgb, var(--bad) 8%, var(--soft)); }
  .am-attention-row { display: flex; align-items: center; gap: var(--imp-space-2); flex-wrap: wrap; padding: var(--imp-space-1) var(--imp-space-2); border-radius: var(--imp-radius-sm); border: 1px solid transparent; background: var(--imp-warn-container, var(--soft)); color: var(--imp-on-warn-container, var(--fg)); font-size: var(--imp-fs-xs); }
  .am-attention-row.is-err { background: var(--imp-bad-container, var(--soft)); color: var(--imp-on-bad-container, var(--fg)); }
  .am-attention-msg { flex: 1 1 auto; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .am-group-body { display: flex; flex-direction: column; gap: var(--imp-space-1); padding-top: var(--imp-space-1); }
  .am-role-group { border-top: 1px dashed var(--imp-hairline, var(--bd)); padding: var(--imp-space-1) 0 0; }
  .am-role-group:first-child { border-top: 0; padding-top: 0; }
  .am-role-group > .imp-section-hdr .imp-section-title { font-size: var(--imp-fs-xs); font-weight: 600; color: var(--muted); }
  .am-role-body { display: flex; flex-direction: column; gap: var(--imp-space-1); padding-top: var(--imp-space-1); }
  [data-widget="agent-manager"] { container-type: inline-size; }
  .am-row-lead { display: inline-flex; align-items: center; gap: var(--imp-space-2); flex: 0 0 auto; }
  .am-row-badges { display: inline-flex; align-items: center; gap: var(--imp-space-1); flex-wrap: nowrap; flex: 0 0 auto; }
  .am-row-trailing { display: inline-flex; align-items: center; gap: var(--imp-space-1); flex: 0 1 auto; min-width: 0; max-width: 100%; flex-wrap: nowrap; }
  .am-seen { white-space: nowrap; flex: 0 0 auto; }
  .am-agent-row .imp-row-top { flex-wrap: nowrap; gap: var(--imp-space-2); min-width: 0; }
  .am-agent-row .imp-row-trigger { flex: 0 0 auto; min-width: 0; max-width: 48%; overflow: hidden; }
  .am-agent-row .imp-row-title { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .am-agent-row .imp-spacer { flex: 1 1 4px; min-width: 0; }
  .am-agent-row .row-model-sel { flex: 0 1 auto; min-width: 0; max-width: 100%; min-height: 28px; overflow: hidden; }
  .am-agent-row .am-more-btn { flex: 0 0 auto; }
  .am-agent-row:has(.imp-menu.is-open) { z-index: 60; }
  .am-row-extra { display: flex; flex-direction: column; gap: var(--imp-space-1); margin-top: var(--imp-space-1); }
  .am-row-extra[hidden] { display: none; }
  .am-row-work { display: flex; align-items: center; gap: var(--imp-space-1); flex-wrap: wrap; font-size: var(--imp-fs-xs); }
  .am-telemetry { display: flex; flex-wrap: wrap; align-items: center; gap: var(--imp-space-2); font-size: var(--imp-fs-xs); font-variant-numeric: tabular-nums; }
  .am-telemetry[hidden] { display: none; }
  .am-more-btn { min-width: 28px; padding: 2px 6px; font-weight: 700; }
  .am-ctx-wrap { display: inline-flex; align-items: center; gap: var(--imp-space-1); }
  .am-ctx-track { width: 58px; height: 6px; border-radius: var(--imp-radius-pill); background: var(--imp-surface-highest, var(--soft)); border: 1px solid transparent; overflow: hidden; }
  .am-ctx-fill { display: block; width: 100%; height: 100%; border-radius: var(--imp-radius-pill); background: var(--accent); transform-origin: left center; transition: transform var(--imp-dur-fast) var(--imp-ease-out); }
  .am-ctx-fill.warn { background: var(--waiting); }
  .am-ctx-fill.bad { background: var(--bad); }
  .am-advisor { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: var(--imp-space-2); padding: var(--imp-space-1) var(--imp-space-2); border-radius: var(--imp-radius-sm); border: 1px solid transparent; background: var(--imp-warn-container, var(--soft)); color: var(--imp-on-warn-container, var(--fg)); font-size: var(--imp-fs-xs); }
  .am-advisor.is-p0 { background: var(--imp-bad-container, var(--soft)); color: var(--imp-on-bad-container, var(--fg)); }
  .am-notice { font-size: var(--imp-fs-xs); padding: var(--imp-space-2); border-radius: var(--imp-radius-sm); border: 1px solid transparent; background: var(--imp-surface-low, var(--soft)); }
  .am-notice.is-warn { color: var(--imp-on-warn-container, var(--waiting)); background: var(--imp-warn-container, var(--soft)); }
  .am-notice.is-bad { color: var(--imp-on-bad-container, var(--bad)); background: var(--imp-bad-container, var(--soft)); }
  .am-refresh-bar { display: flex; align-items: center; justify-content: space-between; gap: 8px; padding: 0 2px; min-height: 0; }
  .am-refresh-bar:has(> .imp-ptr-status.is-idle:only-child) { display: none; height: 0; min-height: 0; margin: 0; padding: 0; overflow: hidden; opacity: 0; visibility: hidden; pointer-events: none; }
  [data-am-summary] { container-type: inline-size; min-height: 24px; }
  [data-am-summary] .imp-kpi-strip { display: flex; flex-wrap: nowrap; overflow-x: auto; scrollbar-width: none; align-items: center; gap: 4px 6px; }
  [data-am-summary] .imp-kpi-strip::-webkit-scrollbar { display: none; }
  [data-am-summary] .imp-kpi-item {
    flex: 0 0 auto; flex-direction: row; align-items: baseline; gap: 5px;
    padding: 3px 8px; border-radius: var(--imp-radius-pill, 999px);
  }
  [data-am-summary] .imp-kpi-label { font-size: 11px; }
  [data-am-summary] .imp-kpi-val { font-size: 12px; line-height: 1.25; }
  [data-am-summary] .imp-kpi-delta { font-size: 11px; max-width: 180px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  @container (max-width: 480px) {
    [data-am-summary] .imp-kpi-delta { display: none; }
    .am-seen { display: none; }
    .am-agent-row { padding: 4px 8px; }
    .am-agent-row .imp-row-top { gap: var(--imp-space-1); }
    .am-agent-row .imp-row-trigger { min-height: 28px; padding: 0; max-width: 40%; }
    .am-agent-row .am-row-trailing { gap: var(--imp-space-1); }
    .am-agent-row .row-model-sel { max-width: 215px; padding: 2px 6px; font-size: 11px; }
  }
  @container (max-width: 360px) {
    .am-agent-row .am-telemetry { gap: 4px 6px; }
    .am-agent-row .am-telemetry .am-tel-headroom.nolimit,
    .am-agent-row .am-telemetry .am-tel-usage { display: none; }
    .am-agent-row .am-ctx-track { width: 40px; }
    .am-agent-row .am-row-trailing { gap: 4px; }
    .am-group-body, .am-role-body { gap: 4px; }
  }
  @container (max-width: 320px) {
    .pane[data-pane-kind="agent-manager"]:not(:hover):not(:focus-within):not(.is-chrome-revealed) > .pane-hdr > .pane-hdr-actions > button[data-action="pane-popout"] {
      display: none;
    }
    .pane[data-pane-kind="agent-manager"] > .pane-hdr > .pane-title {
      font-size: 12px;
      letter-spacing: -0.01em;
    }
  }
  @media (max-width: 768px) {
    [data-widget="agent-manager"] .am-seen { display: none; }
  }
  @media (max-width: 520px) {
    [data-widget="agent-manager"] { gap: 4px; }
    [data-widget="agent-manager"] .am-toolbar { padding: 6px; gap: 6px; }
    [data-widget="agent-manager"] .am-toolbar-main { gap: 4px; }
    [data-widget="agent-manager"] .am-filter { flex: 1 1 130px; min-width: 100px; min-height: 28px; padding: 2px 6px; font-size: 11px; }
    [data-widget="agent-manager"] .am-toolbar .imp-btn,
    [data-widget="agent-manager"] .am-toolbar button { min-height: 26px; padding: 3px 8px; font-size: 11px; white-space: nowrap; }
    [data-widget="agent-manager"] [data-am-offline-note] { display: none; }
    [data-widget="agent-manager"] [data-am-summary] .imp-kpi-strip { gap: 3px 4px; }
    [data-widget="agent-manager"] [data-am-summary] .imp-kpi-item { padding: 2px 6px; gap: 4px; }
    [data-widget="agent-manager"] [data-am-summary] .imp-kpi-label { font-size: 10px; }
    [data-widget="agent-manager"] [data-am-summary] .imp-kpi-val { font-size: 11px; }
    [data-widget="agent-manager"] .am-group,
    [data-widget="agent-manager"] .am-role-group { padding: 1px 0; }
    [data-widget="agent-manager"] .am-group > .imp-section-hdr,
    [data-widget="agent-manager"] .am-role-group > .imp-section-hdr { height: 22px; min-height: 18px; padding: 0 2px; line-height: 1.1; overflow: hidden; }
    [data-widget="agent-manager"] .imp-section-hdr input[type="checkbox"] { width: 14px; height: 14px; min-height: 14px; padding: 0; margin: 0; flex: 0 0 auto; }
    [data-widget="agent-manager"] .imp-section-toggle,
    [data-widget="agent-manager"] .imp-section-actions button { min-height: 18px; height: 20px; padding: 0 4px; font-size: 11px; line-height: 18px; }
    [data-widget="agent-manager"] .imp-section-hdr .imp-badge { padding: 0 5px; font-size: 10px; line-height: 15px; min-height: 15px; }
    [data-widget="agent-manager"] .am-group > .imp-section-hdr .imp-section-title,
    [data-widget="agent-manager"] .am-role-group > .imp-section-hdr .imp-section-title { font-size: 11px; line-height: 1.1; }
    [data-widget="agent-manager"] .am-group-body,
    [data-widget="agent-manager"] .am-role-body { padding-top: 1px; gap: 2px; }
    [data-widget="agent-manager"] .am-agent-row { padding: 4px 8px; }
    [data-widget="agent-manager"] .am-agent-row .imp-row-top { gap: 4px; }
    [data-widget="agent-manager"] .am-agent-row .imp-row-trigger { min-height: 28px; padding: 0; }
    [data-widget="agent-manager"] .am-row-extra { gap: 2px; margin-top: 2px; }
    [data-widget="agent-manager"] .am-more-btn { min-width: 26px; min-height: 26px; padding: 2px 6px; font-size: 11px; }
  }
  .pane[data-pane-kind="agent-detail"] [data-agent-detail-wrap="1"] {
    padding-bottom: var(--imp-composer-dock-bottom, max(12px, calc(env(safe-area-inset-bottom, 0px) + 8px)));
  }
  .ad-wrap {
    display: flex;
    flex-direction: column;
    flex: 1 1 auto;
    min-height: 0;
    height: 100%;
    overflow: hidden;
  }
  .ad-top {
    display: flex;
    flex-direction: column;
    gap: 5px;
    padding-bottom: 6px;
    border-bottom: 1px solid var(--imp-hairline, var(--bd));
  }
  .ad-top > .imp-toolbar:first-child { min-height: 28px; }
  .ad-top .imp-kv { gap: 2px 10px; }
  .ad-traj-bar { display: flex; align-items: center; min-width: 0; min-height: 32px; }
  .ad-traj-bar[hidden] { display: none; min-height: 0; }
  .ad-traj-bar > .imp-toolbar { width: 100%; gap: 4px; }
  .ad-traj-bar .imp-chip,
  .ad-traj-bar button {
    min-height: 26px;
    height: auto;
    padding: 3px 9px;
    font-size: var(--imp-fs-xs);
    line-height: 1.25;
  }
  .ad-traj-feed { padding: 4px 2px 4px 0; gap: 6px; }
  @media (max-width: 640px) {
    .ad-top { gap: 3px; padding-bottom: 4px; }
    .ad-top .imp-kv {
      display: grid;
      grid-template-columns: auto minmax(0, 1fr) auto minmax(0, 1fr);
      gap: 2px 8px;
      font-size: 11px;
    }
    .ad-top .imp-kv .imp-kv-row { display: contents; }
    .ad-top .imp-toolbar { gap: 4px; }
    .ad-top button { min-height: 26px; padding: 2px 8px; }
  }
  [data-widget="agent-manager"] .w-inline-form select { font-size: var(--imp-fs-xs); }
  @media (hover: hover) {
    .am-agent-row:hover { border-color: color-mix(in srgb, var(--accent) 45%, var(--bd)); }
  }
  @media (prefers-reduced-motion: reduce) {
    .am-ctx-fill, .am-group, .am-agent-row, .am-bulk-bar { transition: none; animation: none; }
  }
}

/* Unlayered specificity overrides winning over workspace coarse/mobile chrome & model_picker defaults */
.pane[data-pane-kind="agent-detail"] .ad-wrap,
.pane[data-pane-kind="agent-detail"] .ad-top,
.pane[data-pane-kind="agent-detail"] .ad-top .imp-toolbar,
.pane[data-pane-kind="agent-detail"] .ad-traj-bar {
  min-width: 0;
  max-width: 100%;
}
.pane[data-pane-kind="agent-detail"] .ad-top .imp-toolbar .imp-badge {
  max-width: 100%;
  overflow: hidden;
  text-overflow: ellipsis;
}

.pane[data-pane-kind="agent-manager"]:not(.is-collapsed) > .pane-hdr.is-narrow-pane,
.pane[data-pane-kind="agents"]:not(.is-collapsed) > .pane-hdr.is-narrow-pane {
  padding: 4px 6px;
  gap: 2px;
}
@media (max-width: 900px) {
  .pane[data-pane-kind="agent-manager"]:not(.is-collapsed) > .pane-hdr,
  .pane[data-pane-kind="agents"]:not(.is-collapsed) > .pane-hdr {
    padding: 4px 6px;
    gap: 2px;
  }
}

@container (max-width: 340px) {
  .pane[data-pane-kind="agent-manager"]:not(.is-collapsed) > .pane-hdr > .pane-grip,
  .pane[data-pane-kind="agents"]:not(.is-collapsed) > .pane-hdr > .pane-grip {
    width: 14px;
    min-width: 14px;
    padding: 0;
    margin-right: 0;
  }
  .pane[data-pane-kind="agent-manager"]:not(.is-collapsed) > .pane-hdr > button.pane-collapse-btn.pane-icon-btn,
  .pane[data-pane-kind="agents"]:not(.is-collapsed) > .pane-hdr > button.pane-collapse-btn.pane-icon-btn {
    width: 22px;
    min-width: 22px;
    height: 22px;
    min-height: 22px;
  }
  .pane[data-pane-kind="agent-manager"]:not(.is-collapsed) > .pane-hdr > .pane-hdr-actions,
  .pane[data-pane-kind="agents"]:not(.is-collapsed) > .pane-hdr > .pane-hdr-actions {
    gap: 1px;
  }
  .pane[data-pane-kind="agent-manager"]:not(.is-collapsed) > .pane-hdr > .pane-hdr-actions > button.pane-icon-btn,
  .pane[data-pane-kind="agents"]:not(.is-collapsed) > .pane-hdr > .pane-hdr-actions > button.pane-icon-btn {
    width: 22px;
    min-width: 22px;
    height: 22px;
    min-height: 22px;
  }
  .pane[data-pane-kind="agent-manager"]:not(.is-collapsed):not(:hover):not(:focus-within):not(.is-chrome-revealed) > .pane-hdr > .pane-hdr-actions > button[data-action="pane-split-h"],
  .pane[data-pane-kind="agent-manager"]:not(.is-collapsed):not(:hover):not(:focus-within):not(.is-chrome-revealed) > .pane-hdr > .pane-hdr-actions > button[data-action="pane-split-v"],
  .pane[data-pane-kind="agent-manager"]:not(.is-collapsed):not(:hover):not(:focus-within):not(.is-chrome-revealed) > .pane-hdr > .pane-hdr-actions > button[data-action="pane-popout"],
  .pane[data-pane-kind="agents"]:not(.is-collapsed):not(:hover):not(:focus-within):not(.is-chrome-revealed) > .pane-hdr > .pane-hdr-actions > button[data-action="pane-split-h"],
  .pane[data-pane-kind="agents"]:not(.is-collapsed):not(:focus-within):not(:hover):not(.is-chrome-revealed) > .pane-hdr > .pane-hdr-actions > button[data-action="pane-split-v"],
  .pane[data-pane-kind="agents"]:not(.is-collapsed):not(:hover):not(:focus-within):not(.is-chrome-revealed) > .pane-hdr > .pane-hdr-actions > button[data-action="pane-popout"] {
    display: none;
  }
  .pane[data-pane-kind="agent-manager"]:not(.is-collapsed) > .pane-hdr > .pane-title,
  .pane[data-pane-kind="agents"]:not(.is-collapsed) > .pane-hdr > .pane-title {
    min-width: 0;
    font-size: 12px;
    letter-spacing: -0.015em;
  }
}

@container (max-width: 480px) {
  [data-widget="agent-manager"] .am-agent-row[data-agent-id] {
    padding: 4px 8px;
  }
  [data-widget="agent-manager"] .am-agent-row[data-agent-id] .imp-row-top {
    gap: 4px;
  }
  [data-widget="agent-manager"] .am-agent-row[data-agent-id] .imp-row-trigger {
    min-height: 28px;
    padding: 0;
    max-width: 30%;
    gap: 4px;
  }
  [data-widget="agent-manager"] .am-agent-row[data-agent-id] .am-row-lead {
    gap: 4px;
  }
  [data-widget="agent-manager"] .am-agent-row[data-agent-id] [data-am-select-agent] {
    width: 14px;
    height: 14px;
    min-height: 14px;
    padding: 0;
    margin: 0;
    flex: 0 0 auto;
  }
  [data-widget="agent-manager"] .am-agent-row[data-agent-id] .am-row-trailing {
    gap: 4px;
    flex: 0 1 auto;
    min-width: 0;
  }
  [data-widget="agent-manager"] .am-agent-row[data-agent-id] .am-row-trailing > .imp-button-host > .am-more-btn,
  [data-widget="agent-manager"] .am-agent-row[data-agent-id] .am-more-btn {
    min-width: 24px;
    min-height: 26px;
    padding: 2px 5px;
    font-size: 11px;
  }
  [data-widget="agent-manager"] .am-agent-row[data-agent-id] .row-model-sel {
    flex: 0 1 auto;
    min-width: 0;
    max-width: min(230px, 100%);
    padding: 2px 6px;
    font-size: 11px;
    gap: 4px;
  }
  [data-widget="agent-manager"] .am-agent-row[data-agent-id] .row-model-sel .mp-btn-meta {
    gap: 3px;
  }
  [data-widget="agent-manager"] .am-agent-row[data-agent-id] .row-model-sel .mp-btn-meta .mp-pill {
    display: inline-flex;
    padding: 0 5px;
    font-size: 10.5px;
    line-height: 1.35;
  }
}

@container (max-width: 390px) {
  [data-widget="agent-manager"] .am-agent-row[data-agent-id] {
    padding: 1px 6px;
  }
  [data-widget="agent-manager"] .am-agent-row[data-agent-id] .imp-row-top {
    flex-wrap: wrap;
    align-items: center;
    gap: 2px 4px;
  }
  [data-widget="agent-manager"] .am-agent-row[data-agent-id] .am-row-lead {
    order: 0;
    flex: 0 0 auto;
  }
  [data-widget="agent-manager"] .am-agent-row[data-agent-id] .imp-row-trigger {
    order: 1;
    flex: 1 1 0;
    min-width: 0;
    max-width: none;
    min-height: 20px;
  }
  [data-widget="agent-manager"] .am-agent-row[data-agent-id] .am-row-badges {
    order: 2;
    flex: 0 0 auto;
  }
  [data-widget="agent-manager"] .am-agent-row[data-agent-id] .imp-spacer {
    display: none;
  }
  [data-widget="agent-manager"] .am-agent-row[data-agent-id] .am-row-trailing {
    display: contents;
  }
  [data-widget="agent-manager"] .am-agent-row[data-agent-id] .am-row-trailing > .imp-button-host {
    order: 4;
    flex: 0 0 auto;
  }
  [data-widget="agent-manager"] .am-agent-row[data-agent-id] .am-row-trailing > .imp-button-host > .am-more-btn,
  [data-widget="agent-manager"] .am-agent-row[data-agent-id] .am-more-btn {
    min-width: 24px;
    min-height: 20px;
    height: 22px;
    padding: 0 4px;
  }
  [data-widget="agent-manager"] .am-agent-row[data-agent-id] .row-model-sel {
    order: 5;
    flex: 1 1 100%;
    width: 100%;
    max-width: 100%;
    min-height: 27px;
  }
}`;

export function ensureAgentsStyles(): void {
  if (typeof document === 'undefined' || document.getElementById(AGENTS_STYLE_ID)) return;
  const css = document.createElement('style');
  css.id = AGENTS_STYLE_ID;
  css.textContent = AGENT_MANAGER_CSS;
  document.head.appendChild(css);
}
