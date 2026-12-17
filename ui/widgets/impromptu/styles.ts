const IMPROMPTU_STYLE_ID = 'imp-impromptu-views-css';

const IMP_PANE_KINDS =
  ':is([data-pane-kind="nodes"], [data-pane-kind="node-detail"], [data-pane-kind="conversation"], [data-pane-kind="health"], [data-pane-kind="roadmap"])';
const DETAIL_BODY =
  ':is(.pane[data-pane-kind="node-detail"] .pane-body, [data-preserve-dom="node-detail"])';
const COMPACT_PANE_HDR_CSS = `
    body:not([data-viewport-mode="phone"]) .app .pane${IMP_PANE_KINDS}:not(.is-collapsed-h) > .pane-hdr > .pane-grip {
      width: 24px;
      min-width: 24px;
      padding: 0;
      margin-right: 2px;
    }
    .app .pane${IMP_PANE_KINDS}:not(.is-collapsed-h) > .pane-hdr > .spacer {
      display: none;
    }
    .app .pane${IMP_PANE_KINDS}:not(.is-collapsed-h) > .pane-hdr > button.pane-collapse-btn {
      width: 22px;
      min-width: 22px;
    }
    .app .pane${IMP_PANE_KINDS} > .pane-hdr > .pane-hdr-actions > button[data-action="pane-split-h"],
    .app .pane${IMP_PANE_KINDS} > .pane-hdr > .pane-hdr-actions > button[data-action="pane-split-v"],
    .app .pane${IMP_PANE_KINDS} > .pane-hdr > .pane-hdr-actions > button[data-action="pane-popout"] {
      display: none;
    }`;

const IMPROMPTU_VIEWS_CSS = `@layer widgets {
  .w-view-hdr { display: flex; flex-wrap: wrap; align-items: center; gap: 6px; padding-bottom: 6px; border-bottom: 1px solid var(--imp-hairline, var(--bd)); }
  .w-pill-row { display: flex; flex-wrap: wrap; align-items: center; gap: 4px; }
  .w-pill-btn {
    font-size: var(--imp-fs-xs, 12px); padding: 2px 9px; border-radius: 999px;
    border: 1px solid transparent; background: var(--imp-surface-high, var(--soft)); color: var(--fg); cursor: pointer;
    transition: border-color var(--imp-dur-fast, 150ms) var(--imp-ease-out, ease), background-color var(--imp-dur-fast, 150ms) var(--imp-ease-out, ease), color var(--imp-dur-fast, 150ms) var(--imp-ease-out, ease);
  }
  .w-pill-btn.active { background: var(--accent); border-color: transparent; color: var(--accent-fg); font-weight: 600; }
  @media (hover: hover) {
    .w-pill-btn:hover:not(.active) { background: color-mix(in oklch, var(--fg) 6%, var(--imp-surface-high, var(--soft))); }
  }
  .w-table { width: 100%; border-collapse: collapse; font-size: var(--imp-fs-xs, 12px); }
  .w-table th, .w-table td { text-align: left; padding: 5px 6px; border-bottom: 1px solid var(--imp-hairline, var(--bd)); }
  .w-table th.imp-num, .w-table td.imp-num { text-align: right; }
  .w-table th { color: var(--muted); font-weight: 600; font-size: var(--imp-fs-xs, 12px); }
  .w-card {
    padding: 7px 10px; border-radius: 8px; border: 1px solid transparent;
    background: var(--imp-surface-low, var(--soft)); display: flex; flex-direction: column; gap: 5px;
  }
  .w-card.selected { border-color: var(--imp-ring-active, var(--accent)); background: var(--imp-state-selected, var(--soft)); box-shadow: inset 2px 0 0 var(--accent); }
  .w-card-top { display: flex; flex-wrap: wrap; align-items: center; gap: 6px; }
  .w-card-actions { display: flex; flex-wrap: wrap; align-items: center; gap: 5px; }
  .w-inline-form { display: flex; flex-wrap: wrap; align-items: center; gap: 6px; padding: 7px; border-radius: 8px; border: 1px solid transparent; background: var(--imp-surface-low, var(--soft)); }
  .w-inline-form input, .w-inline-form select { font-size: var(--imp-fs-xs, 12px); min-height: 28px; max-width: 100%; min-width: 120px; flex: 1 1 120px; }
  .w-inline-form button { flex: 0 0 auto; min-height: 28px; }
  .w-card select, .w-card input:not([type="checkbox"]):not([type="radio"]) { font-size: var(--imp-fs-xs, 12px); min-height: 28px; max-width: 100%; min-width: 120px; }
  .w-warn-box { padding: 6px 9px; border-radius: 6px; border: 1px solid transparent; background: var(--imp-warn-container, var(--soft)); color: var(--imp-on-warn-container, var(--fg)); font-size: var(--imp-fs-xs, 12px); }
  .w-btn-primary { background: var(--accent); border-color: transparent; color: var(--accent-fg); font-weight: 600; }
  .w-btn-danger { border-color: var(--bad); color: var(--bad); }
  .w-proj-layout-grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(175px, 1fr)); gap: 8px; }
  body:not([data-viewport-mode="phone"]) #stage .split.horizontal > .split-child:has(> .split.vertical > .split-child > .pane[data-pane-kind="health"] [data-empty-pane="1"]):has(> .split.vertical > .split-child > .pane[data-pane-kind="roadmap"] [data-empty-pane="1"]) {
    flex: 0 1 210px;
    max-width: 240px;
    min-width: 170px;
  }
  .w-empty-compact { font-size: var(--imp-fs-xs, 12px); color: var(--muted); padding: 6px 8px; border-radius: 6px; background: var(--imp-surface-low, var(--soft)); }
  .pane[data-pane-kind="conversation"] .pane-body { padding: 4px 8px; }
  .pane[data-pane-kind="conversation"] .imp-feed-composer-body { flex: 1 1 0%; overflow: hidden; }
  .pane[data-pane-kind="conversation"] .w-conv-feed { contain: strict; }
  /* Virtualize leading heavy blocks inside very long markdown reports (trailing
     blocks stay eager so bottom-pinning never shifts on content-visibility unlock). */
  .pane[data-pane-kind="conversation"] .w-conv-msg-body > .imp-md-body > [data-cv-block="1"] {
    flex-shrink: 0;
    content-visibility: auto;
    contain-intrinsic-size: auto 200px;
    overflow-clip-margin: 12px;
  }
  .pane[data-pane-kind="conversation"] .w-conv-composer-wrap { padding-bottom: var(--imp-composer-dock-bottom, max(12px, calc(env(safe-area-inset-bottom, 0px) + 8px))); }
  .pane[data-pane-kind="conversation"] .pane-body > .w-stack { gap: 4px; }
  .pane[data-pane-kind="conversation"] .imp-toolbar { margin: 0; min-height: 24px; }
  .w-copy-id-btn { display: inline-block; max-width: 100%; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; background: transparent; border: 1px solid var(--imp-hairline, var(--bd)); border-radius: 5px; padding: 1px 6px; font-family: ui-monospace, monospace; font-size: var(--imp-fs-xs, 12px); color: var(--fg); cursor: pointer; }
  .w-copy-id-btn:hover { border-color: var(--accent); color: var(--accent); }
  .pane[data-pane-kind="nodes"] .w-nodes-counts {
    white-space: nowrap; font-variant-numeric: tabular-nums;
  }
  .pane[data-pane-kind="nodes"] .pane-body > .w-stack {
    display: flex; flex-direction: column; min-height: 0; height: 100%;
  }
  .pane[data-pane-kind="nodes"] .w-list {
    flex: 1 1 0%; min-height: 0; overflow-y: auto;
    contain: strict;
  }
  .pane[data-pane-kind="nodes"] .w-list > imp-row {
    flex-shrink: 0;
  }
  .pane[data-pane-kind="nodes"] .w-list > imp-row:nth-child(n+13) {
    content-visibility: auto;
    contain-intrinsic-size: auto 88px;
  }
  .pane[data-pane-kind="roadmap"] .w-card {
    flex-shrink: 0;
    content-visibility: auto;
    contain-intrinsic-size: auto 240px;
  }
  .pane[data-pane-kind="health"] .w-card {
    flex-shrink: 0;
    content-visibility: auto;
    contain-intrinsic-size: auto 72px;
  }
  .pane[data-pane-kind="roadmap"] .pane-body,
  .pane[data-pane-kind="health"] .pane-body {
    contain: layout style paint;
  }
  .pane[data-pane-kind="roadmap"] .w-view-hdr { gap: 5px; }
  .pane[data-pane-kind="roadmap"] .w-view-hdr input[type="search"] { min-width: 112px; }
  .pane[data-pane-kind="roadmap"] .w-pill-row { flex-wrap: nowrap; overflow-x: auto; max-width: 100%; scrollbar-width: none; }
  .pane[data-pane-kind="roadmap"] .w-pill-row::-webkit-scrollbar { display: none; }
  .pane[data-pane-kind="roadmap"] .w-pill-btn { white-space: nowrap; flex-shrink: 0; }
  .pane[data-pane-kind="node-detail"] .pane-body > .w-stack { gap: 5px; }
  .pane[data-pane-kind="node-detail"] .imp-kv { gap: 2px; margin-bottom: 2px; }
  .pane[data-pane-kind="node-detail"] .imp-toolbar { margin: 0; flex-wrap: wrap; }
  .pane[data-pane-kind="node-detail"] .w-inline-form { padding: 5px 7px; }
  ${DETAIL_BODY},
  ${DETAIL_BODY} > *,
  ${DETAIL_BODY} :is(.w-stack, .imp-kv, .imp-kv-row, .imp-kv-val, .imp-toolbar, .imp-section, .imp-section-body, [data-node-deps], [data-node-tags], [data-node-edges], [data-sim-node], [data-similar-box], details, .imp-md-codeblock-wrap) {
    min-width: 0;
    max-width: 100%;
  }
  ${DETAIL_BODY} :is(.imp-md-codeblock-wrap, [data-node-desc], [data-node-steps]) {
    flex-shrink: 0;
  }
  ${DETAIL_BODY} :is(.imp-toolbar strong, .imp-kv-val, .w-node-desc, [data-node-desc], [data-node-steps], [data-node-steps] > *, [data-node-steps] .w-stack > *, [data-node-deps], [data-node-tags], [data-node-edges], [data-similar-box], .imp-md-body, .imp-md-content, .imp-md-p, .imp-md-heading, .imp-md-quote, .imp-md-list, .imp-md-list > li) {
    min-width: 0;
    max-width: 100%;
    overflow-wrap: anywhere;
  }
  ${DETAIL_BODY} :is(code, .imp-md-code, .imp-md-link, a) {
    max-width: 100%;
    overflow-wrap: anywhere;
  }
  ${DETAIL_BODY} :is(.imp-md-code, [data-node-steps] code) {
    white-space: pre-wrap;
  }
  ${DETAIL_BODY} :is(.imp-md-chip, .w-link) {
    min-width: 0;
    max-width: 100%;
    white-space: normal;
    overflow-wrap: anywhere;
    text-align: left;
  }
  ${DETAIL_BODY} :is(pre, .imp-md-codeblock, .w-pre) {
    min-width: 0;
    max-width: 100%;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
    overflow-x: auto;
  }
  ${DETAIL_BODY} :is(pre, .imp-md-codeblock, .w-pre) code {
    white-space: inherit;
    overflow-wrap: anywhere;
  }
  .pane[data-pane-kind="health"] .pane-body > .w-stack { gap: 5px; }
  .pane[data-pane-kind="health"] .imp-kpi-strip { grid-template-columns: repeat(auto-fit, minmax(94px, 1fr)); gap: 4px; }
  .pane[data-pane-kind="health"] .imp-kpi-item { padding: 4px 7px; gap: 1px; }
  .pane[data-pane-kind="health"] .imp-kpi-label { font-size: 10px; line-height: 1.15; }
  .pane[data-pane-kind="health"] .imp-kpi-val { font-size: 15px; line-height: 1.15; }
  .pane[data-pane-kind="health"] .w-table th,
  .pane[data-pane-kind="health"] .w-table td { padding: 3px 6px; }
  @media (max-width: 1024px) {
    .pane[data-pane-kind="nodes"] .w-pill-row { flex-wrap: nowrap; overflow-x: auto; max-width: 100%; scrollbar-width: none; }
    .pane[data-pane-kind="nodes"] .w-pill-row::-webkit-scrollbar { display: none; }
    .pane[data-pane-kind="nodes"] .w-pill-btn { white-space: nowrap; flex-shrink: 0; padding-inline: var(--imp-space-2, 8px); }
  }
  @media (max-width: 768px) {
    .pane[data-pane-kind="nodes"] .w-view-hdr { gap: 4px; padding-bottom: 4px; }
    .pane[data-pane-kind="nodes"] .w-pill-row { flex-wrap: nowrap; overflow-x: auto; max-width: 100%; scrollbar-width: none; }
    .pane[data-pane-kind="nodes"] .w-pill-row::-webkit-scrollbar { display: none; }
    .pane[data-pane-kind="nodes"] .w-pill-btn { white-space: nowrap; flex-shrink: 0; padding: 2px 8px; }
    .pane[data-pane-kind="nodes"] imp-row { padding: 4px 8px; gap: 5px; }
    body:has(#stage .pane-switcher .pane-pill[data-pane-id]) .pane[data-pane-kind="nodes"] button[data-action="open-detail-pane"],
    body:has(#stage .pane-switcher .pane-pill[data-pane-id]) .pane[data-pane-kind="nodes"] .imp-toolbar:has(> button[data-action="open-detail-pane"]:only-child),
    body[data-viewport-mode="phone"]:has(#stage .pane-switcher) .pane[data-pane-kind="nodes"] button[data-action="open-detail-pane"],
    body[data-viewport-mode="phone"]:has(#stage .pane-switcher) .pane[data-pane-kind="nodes"] .imp-toolbar:has(> button[data-action="open-detail-pane"]:only-child) { display: none; }
  }
  @media (prefers-reduced-motion: reduce) {
    .w-pill-btn { transition: none; }
  }
}
@layer overrides {
  body:not([data-viewport-mode="phone"]) .app .pane[data-pane-kind="conversation"] > .pane-hdr {
    min-height: 28px;
    padding: 2px 8px;
  }
  body:not([data-viewport-mode="phone"]) .app .pane[data-pane-kind="conversation"] .w-conv-composer-wrap {
    padding-bottom: 4px;
  }
  body[data-viewport-mode="fold"] .app .pane${IMP_PANE_KINDS}:not(.is-collapsed-h) > .pane-hdr {
    padding-inline: 6px;
    gap: 2px;
  }
  @container (max-width: 390px) {${COMPACT_PANE_HDR_CSS}
  }
  @media (max-width: 768px), (pointer: coarse) {
    @container (max-width: 425px) {${COMPACT_PANE_HDR_CSS}
    }
  }
  @container (max-width: 310px) {
    body:not([data-viewport-mode="phone"]) .app .pane${IMP_PANE_KINDS}:not(.is-collapsed-h) > .pane-hdr > .pane-grip {
      width: 18px;
      min-width: 18px;
      margin-right: 1px;
    }
    .app .pane${IMP_PANE_KINDS}:not(.is-collapsed-h) > .pane-hdr > .pane-title {
      min-width: 0;
      font-size: var(--imp-fs-xs, 12px);
    }
    .app .pane${IMP_PANE_KINDS}:not(.is-collapsed-h) > .pane-hdr > .pane-hdr-actions > button.pane-icon-btn {
      width: 22px;
      min-width: 22px;
    }
  }
}
/* Unlayered specificity beats tokens.css's unlayered coarse-pointer .w-pill-btn padding while keeping 36px height and 6px gap. */
@media (pointer: coarse), (max-width: 768px) {
  .app .pane[data-pane-kind="nodes"] [data-nodes-scope-bar] .w-pill-row > .w-pill-btn {
    padding-inline: var(--imp-space-2, 8px);
  }
}`;

export function ensureImpromptuStyles(): void {
  if (typeof document === 'undefined' || document.getElementById(IMPROMPTU_STYLE_ID)) return;
  const css = document.createElement('style');
  css.id = IMPROMPTU_STYLE_ID;
  css.textContent = IMPROMPTU_VIEWS_CSS;
  document.head.appendChild(css);
}
