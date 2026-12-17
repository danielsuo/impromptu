const PROJECTS_STYLE_ID = 'imp-project-views-css';

const PROJECTS_CSS = `@layer widgets {
  [data-widget="project-detail"] { container-type: inline-size; container-name: proj-detail; min-width: 0; }
  .w-proj-layout-grid { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: 8px; }
  @container proj-detail (max-width: 519px) {
    .w-proj-layout-grid { grid-template-columns: minmax(0, 1fr); }
  }
  @container proj-detail (min-width: 960px) {
    .w-proj-layout-grid { grid-template-columns: repeat(4, minmax(0, 1fr)); }
  }
  .w-proj-layout-grid .imp-card { height: 100%; }
  .w-proj-layout-grid .imp-card-subtitle { font-variant-numeric: tabular-nums; line-height: 1.35; }
  .w-proj-layout-grid .imp-card-footer { margin-top: auto; border-top: 0; padding-top: 4px; }
  .pane[data-pane-kind="projects"] .w-view-hdr { gap: 6px; align-items: center; }
  .pane[data-pane-kind="projects"] [data-projects-count] { white-space: nowrap; }
  .w-inline-form[hidden] { display: none; }
  .w-proj-path-val { display: inline-flex; align-items: center; gap: 6px; flex-wrap: wrap; max-width: 100%; min-width: 0; }
  .w-proj-path-code { overflow-wrap: anywhere; word-break: normal; font-size: var(--imp-fs-xs, 12px); }
  .imp-btn.w-proj-copy-btn { padding: 1px 7px; font-size: var(--imp-fs-xs, 11px); min-height: 22px; }
  .w-pane-chips { display: flex; flex-wrap: wrap; gap: 4px; }
  .imp-btn.w-pane-chip {
    font-size: var(--imp-fs-xs, 12px); padding: 2px 9px; border-radius: var(--imp-radius-pill, 999px);
    min-height: 24px;
  }
  .imp-btn.w-pane-chip.is-activating,
  .imp-card .imp-btn.is-activating {
    opacity: 0.72;
    cursor: progress;
  }
}
@layer overrides {
  @media (max-width: 960px) {
    .pane[data-pane-kind="projects"] > .pane-hdr,
    .pane[data-pane-kind="project-detail"] > .pane-hdr {
      padding: 4px 6px;
      gap: 2px;
    }
    .pane[data-pane-kind="projects"] > .pane-hdr > .pane-title,
    .pane[data-pane-kind="project-detail"] > .pane-hdr > .pane-title {
      font-size: var(--imp-fs-xs, 12px);
      min-width: max-content;
    }
  }
  @container (max-width: 380px) {
    .pane[data-pane-kind="projects"] > .pane-hdr > .pane-grip,
    .pane[data-pane-kind="project-detail"] > .pane-hdr > .pane-grip {
      display: none;
    }
    .pane[data-pane-kind="projects"] > .pane-hdr > .pane-title,
    .pane[data-pane-kind="project-detail"] > .pane-hdr > .pane-title {
      font-size: var(--imp-fs-xs, 12px);
      min-width: max-content;
    }
    .pane[data-pane-kind="projects"]:not(:hover):not(:focus-within):not(.is-chrome-revealed) > .pane-hdr > .pane-hdr-actions > button[data-action="pane-split-h"],
    .pane[data-pane-kind="projects"]:not(:hover):not(:focus-within):not(.is-chrome-revealed) > .pane-hdr > .pane-hdr-actions > button[data-action="pane-split-v"],
    .pane[data-pane-kind="project-detail"]:not(:hover):not(:focus-within):not(.is-chrome-revealed) > .pane-hdr > .pane-hdr-actions > button[data-action="pane-split-h"],
    .pane[data-pane-kind="project-detail"]:not(:hover):not(:focus-within):not(.is-chrome-revealed) > .pane-hdr > .pane-hdr-actions > button[data-action="pane-split-v"] {
      display: none;
    }
  }
  @media (pointer: fine) {
    @container (max-width: 380px) {
      .pane[data-pane-kind="projects"] > .pane-hdr > .pane-hdr-actions > button.pane-icon-btn,
      .pane[data-pane-kind="project-detail"] > .pane-hdr > .pane-hdr-actions > button.pane-icon-btn {
        width: 22px;
        min-width: 22px;
        height: 22px;
        min-height: 22px;
      }
    }
  }
  @container (max-width: 220px) {
    .pane[data-pane-kind="projects"] > .pane-hdr > .pane-title,
    .pane[data-pane-kind="project-detail"] > .pane-hdr > .pane-title {
      min-width: 0;
    }
  }
}`;

export function ensureProjectsStyles(): void {
  if (typeof document === 'undefined' || document.getElementById(PROJECTS_STYLE_ID)) return;
  const css = document.createElement('style');
  css.id = PROJECTS_STYLE_ID;
  css.textContent = PROJECTS_CSS;
  document.head.appendChild(css);
}
