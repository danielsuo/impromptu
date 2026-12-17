const PALETTE_CSS_ID = 'imp-command-palette-css';
const SHORTCUTS_CSS_ID = 'imp-shortcuts-css';

const PALETTE_CSS = `
  .tmux-floating-widget[data-widget-kind="omni"] { width: min(560px, 100%); flex: 0 0 auto; }
  .w-omni { position: relative; width: 100%; max-width: 560px; margin: 0 auto; box-sizing: border-box; background: var(--imp-surface-base, var(--surface)); border: 1px solid var(--imp-hairline-strong, var(--bd)); border-radius: 12px; box-shadow: var(--shadow-float, 0 10px 28px rgba(0, 0, 0, 0.22)); padding: 6px 10px; display: flex; flex-direction: column; gap: 4px; }
  .w-omni:focus-within { border-color: var(--imp-ring-active, var(--accent)); box-shadow: 0 10px 30px rgba(0, 0, 0, 0.26), 0 0 0 2px color-mix(in oklch, var(--accent) 22%, transparent); }
  .w-omni .imp-composer { margin: 0; align-items: center; }
  .w-omni .imp-composer-input { border-color: transparent; background: transparent; padding: 4px 2px; }
  .w-omni .imp-composer-input:focus { outline: none; border-color: transparent; }
  .w-omni-menu { position: absolute; left: 0; right: 0; bottom: calc(100% + 6px); max-height: min(44vh, 320px); overflow-y: auto; z-index: 60; background: var(--imp-surface-base, var(--surface)); border: 1px solid var(--imp-hairline-strong, var(--bd)); border-radius: 10px; box-shadow: 0 -10px 28px rgba(0, 0, 0, 0.28); padding: 4px; display: flex; flex-direction: column; gap: 2px; }
  @media (min-width: 769px) {
    imp-popup.w-omni-backdrop > .w-omni-dock,
    .w-omni-backdrop > .w-omni-dock.imp-popup-card { padding-top: clamp(48px, 15vh, 140px); }
    .w-omni-dock .w-omni:has(.w-omni-menu:not([hidden])) { border-bottom-left-radius: 0; border-bottom-right-radius: 0; }
    .w-omni-dock .w-omni-menu { top: calc(100% + 2px); bottom: auto; left: -1px; right: -1px; max-height: min(50vh, 380px); border-top: 1px solid var(--imp-hairline, var(--bd)); border-top-left-radius: 0; border-top-right-radius: 0; box-shadow: var(--imp-shadow-dialog, var(--shadow-float)); }
  }
  .w-omni-menu[hidden] { display: none; }
  .w-omni-hint { font-size: var(--imp-fs-xs, 12px); color: var(--muted); padding: 3px 8px; border-bottom: 1px solid var(--imp-hairline, var(--bd)); }
  .w-omni-group { font-size: var(--imp-fs-2xs, 11px); font-weight: 700; letter-spacing: 0.04em; text-transform: uppercase; color: var(--muted); padding: 5px 8px 2px; }
  .w-omni-group:not(:first-of-type) { margin-top: 2px; border-top: 1px solid var(--imp-hairline, var(--bd)); }
  .w-omni-item { display: flex; align-items: center; gap: 8px; width: 100%; text-align: left; background: transparent; border: 1px solid transparent; border-radius: 7px; padding: 6px 8px; color: var(--fg); cursor: pointer; font-size: var(--imp-fs-xs, 12px); min-width: 0; }
  .w-omni-item:active:not(:disabled) { transform: none; background: var(--imp-state-press); }
  .w-omni-ico { display: inline-flex; align-items: center; justify-content: center; width: 16px; height: 16px; flex-shrink: 0; color: var(--muted); }
  .w-omni-item.active .w-omni-ico, .w-omni-item[data-kind="llm"] .w-omni-ico { color: var(--accent); }
  html .w-omni-item:hover, html .w-omni-item.active, .w-omni-item:hover, .w-omni-item.active { background: var(--imp-accent-container, var(--imp-state-selected, rgba(125, 160, 200, 0.2))); border-color: color-mix(in oklch, var(--accent) 32%, transparent); color: var(--fg); }
  .w-omni-kind { font-size: var(--imp-fs-2xs, 11px); font-weight: 700; text-transform: uppercase; padding: 1px 6px; border-radius: 999px; background: var(--imp-surface-high, var(--soft)); border: 1px solid transparent; color: var(--muted); flex-shrink: 0; }
  .w-omni-kind[data-kind="llm"] { color: var(--accent); background: color-mix(in oklch, var(--accent) 14%, transparent); }
  .w-omni-title { font-weight: 600; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; min-width: 0; }
  .w-omni-sub { font-size: var(--imp-fs-xs, 12px); color: var(--muted); margin-left: auto; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; max-width: 42%; flex-shrink: 1; }
  .w-omni-sources-btn { font-size: var(--imp-fs-2xs, 11px); font-weight: 600; padding: 2px 8px; border-radius: 999px; border: 1px solid var(--imp-hairline-strong, var(--bd)); background: var(--imp-surface-high, var(--soft)); color: var(--fg); cursor: pointer; line-height: 1.3; flex-shrink: 0; }
  .w-omni-sources-btn:hover, .w-omni-sources-btn.is-active { border-color: var(--accent); color: var(--accent); }
  .w-omni-menu-hdr { display: flex; align-items: center; justify-content: space-between; gap: 8px; padding: 3px 8px; border-bottom: 1px solid var(--imp-hairline, var(--bd)); }
  .w-omni-menu-hdr .w-omni-hint { padding: 0; border-bottom: 0; flex: 1 1 auto; min-width: 0; }
  .w-omni-sources-panel { border-bottom: 1px solid var(--imp-hairline, var(--bd)); padding: 6px 4px 8px; display: flex; flex-direction: column; gap: 6px; max-height: min(42vh, 280px); overflow-y: auto; }
  .w-omni-inline .w-omni-sources-panel,
  .tmux-floating-widget[data-mobile-omni="1"] .w-omni-sources-panel {
    position: absolute; left: 0; right: 0; bottom: calc(100% + 6px);
    z-index: 61; background: var(--imp-surface-base, var(--surface));
    border: 1px solid var(--imp-hairline-strong, var(--bd)); border-radius: 10px;
    box-shadow: 0 -10px 28px rgba(0, 0, 0, 0.28); padding: 8px;
    max-height: min(44dvh, calc(var(--vv-height, 100dvh) - 140px), 320px);
  }
  .w-omni-sources-panel[hidden] { display: none; }
  .w-omni-sources-hdr { display: flex; align-items: center; justify-content: space-between; gap: 8px; }
  .w-omni-sources-title { font-size: var(--imp-fs-xs, 12px); font-weight: 700; color: var(--fg); }
  .w-omni-sources-cats { display: flex; flex-wrap: wrap; gap: 6px; }
  .w-omni-cat-chip { font-size: var(--imp-fs-2xs, 11px); font-weight: 600; padding: 3px 9px; border-radius: 999px; border: 1px solid var(--imp-hairline-strong, var(--bd)); background: transparent; color: var(--muted); cursor: pointer; }
  .w-omni-cat-chip.is-on { background: var(--imp-accent-container, rgba(125, 160, 200, 0.16)); border-color: color-mix(in oklch, var(--accent) 40%, transparent); color: var(--fg); }
  .w-omni-sources-list { display: flex; flex-direction: column; gap: 2px; }
  .w-omni-source-row { display: flex; align-items: center; justify-content: space-between; gap: 8px; padding: 3px 6px; border-radius: 6px; }
  .w-omni-source-row:hover { background: var(--imp-surface-high, var(--soft)); }
  .w-omni-source-row.is-off { opacity: 0.72; }
  .w-omni-source-switch { margin: 0; flex: 1 1 auto; min-width: 0; }
  .w-omni-source-badges { display: inline-flex; align-items: center; gap: 4px; flex-shrink: 0; }
  @media (max-width: 768px) {
    .w-omni .imp-composer-input { font-size: 16px; }
    .w-omni-sources-btn { min-height: 32px; padding: 4px 10px; touch-action: manipulation; }
    .tmux-floating-widget[data-mobile-omni="1"] { width: 100%; max-width: 560px; flex: 0 0 auto; pointer-events: auto; }
    body:has(imp-popup[data-popup-kind="feedback-modal"]:is(.is-open, .is-leaving):not([hidden])) .tmux-floating-widget[data-mobile-omni="1"],
    body:has(#floatingLayer > .tmux-floating-widget[data-dock="modal"]:not([hidden]) imp-popup:is(.is-open, .is-leaving):not([hidden])) .tmux-floating-widget[data-mobile-omni="1"] {
      opacity: 0;
      pointer-events: none;
    }
    .tmux-floating-widget[data-mobile-omni="1"] .w-omni {
      border-radius: 16px;
      padding: 5px 8px;
      box-shadow: var(--shadow-float, 0 8px 24px rgba(0, 0, 0, 0.22));
      background: var(--imp-surface-base, var(--surface));
    }
    .tmux-floating-widget[data-mobile-omni="1"] .w-omni .imp-composer.is-rich,
    .tmux-floating-widget[data-mobile-omni="1"] .w-omni .imp-composer.is-rich:focus-within {
      width: 100%;
      align-items: stretch;
      border: none;
      background: transparent;
      box-shadow: none;
    }
    .tmux-floating-widget[data-mobile-omni="1"] .w-omni-menu {
      max-height: min(44dvh, calc(var(--vv-height, 100dvh) - 140px), 320px);
    }
    .tmux-floating-widget[data-mobile-omni="1"] .w-omni .imp-cmp-ac-popup,
    .tmux-floating-widget[data-mobile-omni="1"] .w-omni .imp-cmp-emoji-pop {
      max-height: min(220px, calc(var(--vv-height, 100dvh) - 150px));
    }
    .tmux-floating-widget[data-mobile-omni="1"] .w-omni .imp-composer-editor:empty::before {
      display: block;
      white-space: nowrap;
      overflow: hidden;
      text-overflow: ellipsis;
      max-width: 100%;
    }
  }
  @media (pointer: coarse), (max-width: 768px) { .w-omni-bar .w-omni-bar-actions kbd, .w-omni-bar .w-omni-bar-actions > span { display: none; } }
`;

const SHORTCUTS_CSS = `
  .tmux-floating-widget[data-widget-kind="omni"] { width: auto; flex: 0 0 auto; }
  .w-omni-backdrop { z-index: var(--imp-popup-z, var(--imp-z-modal, 60)); padding: 0; }
  body:has(imp-popup[data-popup-kind="feedback-modal"]:is(.is-open, .is-leaving):not([hidden])) .w-omni-backdrop {
    opacity: 0;
    pointer-events: none;
    transition-duration: 0ms;
  }
  .w-omni-backdrop > .w-omni-dock {
    position: fixed;
    left: calc(var(--vv-left, 0px) + 16px);
    width: calc(var(--vv-width, 100%) - 32px);
    max-width: none;
    max-height: none;
    bottom: var(--vv-float-bottom, 20px);
    display: flex;
    justify-content: center;
    align-items: center;
    background: transparent;
    border: 0;
    border-radius: 0;
    box-shadow: none;
    overflow: visible;
    pointer-events: none;
    box-sizing: border-box;
  }
  .w-omni-backdrop > .w-omni-dock > .imp-popup-body {
    width: 100%;
    padding: 0;
    overflow: visible;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: flex-end;
    flex: 1 1 auto;
    pointer-events: none;
  }
  .w-omni-dock .w-omni { pointer-events: auto; }
  @media (min-width: 769px) {
    .w-omni-backdrop > .w-omni-dock {
      top: 0;
      bottom: 0;
      left: 16px;
      width: calc(100% - 32px);
      align-items: center;
      justify-content: flex-start;
      padding-top: clamp(72px, 26vh, 240px);
    }
    .w-omni-backdrop > .w-omni-dock > .imp-popup-body {
      align-items: center;
      justify-content: flex-start;
    }
  }
  .w-omni-bar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 2px 2px 4px;
    border-bottom: 1px solid var(--bd);
    font-size: 11px;
    color: var(--muted);
  }
  .w-omni-bar-title { font-weight: 600; color: var(--fg); }
  .w-omni-bar-actions { display: inline-flex; align-items: center; gap: 6px; margin-left: auto; }
  .w-omni-close {
    padding: 1px 7px;
    font-size: 13px;
    line-height: 1.2;
    border-radius: 6px;
  }
  .w-shortcut-kbd {
    display: inline-flex;
    align-items: center;
    padding: 1px 5px;
    border-radius: 4px;
    border: 1px solid var(--bd);
    background: var(--soft);
    color: var(--muted);
    font-family: ui-monospace, monospace;
    font-size: 10px;
    line-height: 1.3;
  }
  .w-omni-btn {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    gap: 6px;
    min-height: 28px;
    height: 28px;
    padding: 3px 8px;
    font-size: 11px;
    font-weight: 600;
    border-radius: 6px;
    white-space: nowrap;
    flex-shrink: 0;
  }
  .w-omni-btn-icon {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    line-height: 0;
    flex-shrink: 0;
  }
  .w-omni-btn-label {
    font-size: var(--imp-fs-xs, 12px);
    font-weight: 500;
    white-space: nowrap;
  }
  .w-header-actions {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    flex-wrap: nowrap;
    min-width: 0;
    max-width: 100%;
  }
  .w-header-actions > .w-rollup-slot[data-widget-kind="tmux-cmd"] {
    flex: 1 1 auto;
    min-width: 0;
  }
  .w-header-actions > .w-rollup-slot:not([data-widget-kind="tmux-cmd"]) {
    flex: 0 0 auto;
  }
  @media (max-width: 1100px) {
    .w-omni-btn-label,
    .w-omni-btn .w-shortcut-kbd {
      display: none;
    }
    .w-omni-btn {
      min-width: 32px;
      width: 32px;
      padding: 0;
      justify-content: center;
    }
  }
  @media (max-width: 768px) {
    .w-header-actions {
      width: auto;
      gap: 3px;
      flex-wrap: nowrap;
    }
    .w-header-actions > .w-rollup-slot[data-widget-kind="tmux-cmd"] {
      display: none;
    }
    .w-omni-btn {
      min-width: 36px;
      width: 36px;
      height: 36px;
      min-height: 36px;
      padding: 0;
    }
    .w-omni-btn-icon {
      display: inline-flex;
    }
    .w-omni-btn .w-shortcut-kbd,
    .w-omni-btn-label {
      display: none;
    }
  }
  @media (hover: none) and (pointer: coarse) {
    .w-omni-btn-icon {
      display: inline-flex;
    }
    .w-omni-btn .w-shortcut-kbd,
    .w-omni-btn-label {
      display: none;
    }
  }
  .imp-dev-rebuild-btn {
    position: fixed;
    right: 14px;
    bottom: 14px;
    z-index: 58;
    display: inline-flex;
    align-items: center;
    gap: 6px;
    height: 30px;
    padding: 0 12px;
    border-radius: 999px;
    border: 1px solid var(--bd);
    background: var(--card);
    color: var(--fg);
    font-family: var(--mono, monospace);
    font-size: 11px;
    font-weight: 600;
    letter-spacing: 0.01em;
    cursor: pointer;
    box-shadow: var(--imp-shadow-sm, 0 2px 8px color-mix(in oklab, var(--fg) 10%, transparent));
  }
  .imp-dev-rebuild-btn[hidden] { display: none; }
  .imp-dev-rebuild-btn:hover,
  .imp-dev-rebuild-btn[data-status="running"] {
    border-color: var(--accent);
    color: var(--accent);
  }
  .imp-dev-rebuild-btn[data-status="failed"] {
    border-color: var(--bad);
    color: var(--bad);
  }
  .imp-dev-rebuild-popup {
    position: fixed;
    right: 14px;
    bottom: 52px;
    z-index: 62;
    width: min(640px, calc(100vw - 28px));
    max-height: min(440px, calc(100vh - 96px));
    display: flex;
    flex-direction: column;
    border-radius: var(--imp-radius-lg, 12px);
    border: 1px solid var(--bd);
    background: var(--card);
    color: var(--fg);
    box-shadow: var(--imp-shadow-lg, 0 12px 32px color-mix(in oklab, var(--fg) 18%, transparent));
    overflow: hidden;
  }
  .imp-dev-rebuild-popup[hidden] { display: none; }
  .imp-dev-rebuild-hdr {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    padding: 10px 12px;
    border-bottom: 1px solid var(--bd);
    background: var(--bg);
  }
  .imp-dev-rebuild-title-wrap {
    display: flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
  }
  .imp-dev-rebuild-title {
    font-family: var(--mono, monospace);
    font-size: 12px;
    font-weight: 700;
    color: var(--fg);
  }
  .imp-dev-rebuild-badge {
    display: inline-flex;
    align-items: center;
    padding: 2px 8px;
    border-radius: 999px;
    font-size: 11px;
    font-weight: 600;
    background: color-mix(in oklab, var(--muted) 16%, transparent);
    color: var(--muted);
  }
  .imp-dev-rebuild-badge[data-status="running"] {
    background: color-mix(in oklab, var(--accent) 16%, transparent);
    color: var(--accent);
  }
  .imp-dev-rebuild-badge[data-status="succeeded"] {
    background: color-mix(in oklab, var(--working, var(--accent)) 18%, transparent);
    color: var(--working, var(--accent));
  }
  .imp-dev-rebuild-badge[data-status="failed"] {
    background: color-mix(in oklab, var(--bad) 16%, transparent);
    color: var(--bad);
  }
  .imp-dev-rebuild-actions {
    display: flex;
    align-items: center;
    gap: 6px;
  }
  .imp-dev-rebuild-action-btn,
  .imp-dev-rebuild-close-btn {
    height: 26px;
    padding: 0 10px;
    border-radius: var(--imp-radius-sm, 6px);
    border: 1px solid var(--bd);
    background: var(--card);
    color: var(--fg);
    font-size: 11px;
    font-weight: 600;
    cursor: pointer;
  }
  .imp-dev-rebuild-action-btn:hover:not(:disabled),
  .imp-dev-rebuild-close-btn:hover {
    border-color: var(--accent);
    color: var(--accent);
  }
  .imp-dev-rebuild-action-btn:disabled {
    opacity: 0.55;
    cursor: not-allowed;
  }
  .imp-dev-rebuild-log {
    margin: 0;
    padding: 10px 12px;
    flex: 1 1 auto;
    overflow: auto;
    font-family: var(--mono, monospace);
    font-size: 11.5px;
    line-height: 1.48;
    white-space: pre-wrap;
    word-break: break-word;
    background: var(--bg);
    color: var(--fg);
    min-height: 140px;
    max-height: 340px;
  }
`;

/** Injects CSS rules for the Command Palette and global shortcut UI idempotently. */
export function ensurePaletteStyles(): void {
  if (typeof document === 'undefined') return;
  if (!document.getElementById(SHORTCUTS_CSS_ID)) {
    const css = document.createElement('style');
    css.id = SHORTCUTS_CSS_ID;
    css.textContent = SHORTCUTS_CSS;
    document.head.appendChild(css);
  }
  if (!document.getElementById(PALETTE_CSS_ID)) {
    const css = document.createElement('style');
    css.id = PALETTE_CSS_ID;
    css.textContent = PALETTE_CSS;
    document.head.appendChild(css);
  }
}
