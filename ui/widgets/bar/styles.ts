const BAR_CSS_ID = 'imp-bar-widgets-css';
const FLOATING_CSS_ID = 'imp-floating-widgets-css';

const BAR_CSS = `
  .w-win-tabs { position: relative; }
  .w-win-tab { position: relative; z-index: 1; }
  .w-win-tab-indicator { bottom: 0; }
  .w-layout-picker-wrap {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    min-width: 0;
  }
  select[data-action="window-select"].is-activating {
    opacity: 0.78;
    border-color: var(--imp-ring-active, var(--accent));
  }
  .w-layout-picker-busy {
    display: inline-block;
    width: 10px;
    height: 10px;
    flex: 0 0 auto;
    border-radius: 999px;
    border: 1.5px solid color-mix(in oklch, var(--accent) 30%, transparent);
    border-top-color: var(--accent);
    animation: imp-bar-spin 650ms linear infinite;
  }
  .w-layout-picker-busy[hidden] { display: none; }
  .w-omni-btn {
    display: inline-flex; align-items: center; gap: 6px;
    min-height: 28px; height: 28px; padding: 3px 8px; white-space: nowrap;
  }
  .w-omni-btn-icon,
  header .w-omni-btn .w-omni-btn-icon { display: inline-flex; align-items: center; justify-content: center; line-height: 0; flex-shrink: 0; }
  .w-omni-btn-label { font-size: var(--imp-fs-xs, 12px); font-weight: 500; white-space: nowrap; }
  .w-inbox-toggle-btn,
  .w-aux-toggle-btn {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    white-space: nowrap;
  }
  .w-inbox-toggle-btn svg,
  .w-aux-toggle-btn svg {
    display: block;
    flex-shrink: 0;
  }
  .w-inbox-badge {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    min-width: 16px;
    height: 16px;
    padding: 0 5px;
    border-radius: 999px;
    background: var(--accent);
    color: var(--imp-surface-base, var(--surface));
    font-size: 10.5px;
    font-weight: 700;
    line-height: 1;
  }
  .w-inbox-badge[hidden] {
    display: none;
  }
  .w-onboarding-dock {
    flex: 0 0 auto;
    display: flex;
    align-items: center;
    justify-content: flex-start;
    padding: 2px 10px 3px;
    border-top: 1px solid var(--imp-hairline, var(--bd));
    background: var(--imp-surface-canvas, var(--bg));
  }
  .w-onboarding-dock:has(> .w-onboarding-nudge[hidden]) {
    display: none;
  }
  .w-onboarding-nudge {
    position: fixed;
    bottom: 14px;
    left: 14px;
    z-index: var(--imp-z-popover, 45);
    display: inline-flex;
    align-items: center;
    gap: 6px;
    max-width: min(320px, calc(100vw - 120px));
    padding: 5px 8px 5px 12px;
    border-radius: var(--imp-radius-pill, 999px);
    border: 1px solid color-mix(in oklch, var(--accent) 40%, var(--imp-hairline, var(--bd)));
    background: color-mix(in oklch, var(--imp-surface-bar, var(--panel)) 94%, var(--accent) 6%);
    color: var(--fg);
    box-shadow: var(--imp-shadow-md, 0 6px 18px color-mix(in oklch, var(--fg) 14%, transparent));
    font-size: 12px;
    font-weight: 600;
  }
  .w-onboarding-dock > .w-onboarding-nudge {
    position: static;
    z-index: auto;
    max-width: 100%;
    padding: 3px 8px 3px 10px;
    box-shadow: none;
  }
  .w-onboarding-nudge[hidden] {
    display: none;
  }
  .w-onboarding-nudge-open {
    all: unset;
    cursor: pointer;
    display: inline-flex;
    align-items: center;
    gap: 6px;
    color: var(--fg);
    white-space: nowrap;
  }
  .w-onboarding-nudge-open:hover {
    color: var(--accent);
  }
  .w-onboarding-nudge-dismiss {
    all: unset;
    cursor: pointer;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 20px;
    height: 20px;
    border-radius: 999px;
    color: var(--muted);
    font-size: 14px;
    line-height: 1;
  }
  .w-onboarding-nudge-dismiss:hover {
    background: var(--soft);
    color: var(--fg);
  }
  @media (max-width: 640px) {
    .w-onboarding-dock,
    .w-onboarding-nudge {
      display: none;
    }
  }
  .w-mobile-feedback-btn {
    display: inline-flex; align-items: center; gap: 5px;
    min-height: 28px; height: 28px; padding: 3px 8px; white-space: nowrap;
  }
  .w-mobile-feedback-btn-icon,
  header .w-mobile-feedback-btn .w-mobile-feedback-btn-icon { display: inline-flex; align-items: center; justify-content: center; line-height: 0; flex-shrink: 0; }
  .w-mobile-feedback-btn svg { width: 14px; height: 14px; display: block; flex-shrink: 0; }
  .w-mobile-feedback-btn-label { font-size: var(--imp-fs-xs, 12px); font-weight: 500; white-space: nowrap; }
  header .w-mobile-feedback-btn:hover,
  header .w-mobile-feedback-btn:focus-visible { color: var(--bad); }
  .w-header-actions > .w-rollup-slot[data-widget-kind="pet-pill"]:empty,
  .w-header-actions > .w-rollup-slot[data-widget-kind="pet-pill"]:has(> [hidden]),
  .w-header-actions > .w-rollup-slot[data-widget-kind="friction-toggle"]:has(> [hidden]),
  .w-header-actions > .w-rollup-slot[data-widget-kind="update-pill"]:empty,
  .w-header-actions > .w-rollup-slot[data-widget-kind="update-pill"]:has(> [hidden]),
  .w-header-actions > .w-rollup-slot[data-widget-kind="update-pill"][hidden] {
    display: none;
  }
  .w-update-pill-float-host {
    position: fixed;
    top: auto;
    bottom: var(--imp-update-float-bottom, calc(16px + env(safe-area-inset-bottom, 0px)));
    left: calc(var(--vv-left, 0px) + 12px);
    width: calc(var(--vv-width, 100vw) - 24px);
    display: flex;
    justify-content: center;
    align-items: flex-end;
    pointer-events: none;
    z-index: var(--imp-z-popover, 50);
  }
  .w-update-pill-float-host[hidden] {
    display: none;
  }
  .w-update-pill-float {
    pointer-events: auto;
    display: inline-flex;
    align-items: center;
    max-width: min(360px, 100%);
    min-height: 32px;
    border-radius: var(--imp-radius-pill, 999px);
    border: 1px solid color-mix(in oklch, var(--accent) 42%, var(--imp-hairline-strong, var(--bd)));
    background: color-mix(in oklch, var(--imp-surface-base, var(--surface)) 94%, var(--accent) 6%);
    box-shadow: var(--shadow-float);
    backdrop-filter: blur(12px);
    -webkit-backdrop-filter: blur(12px);
    overflow: hidden;
  }
  .w-update-pill-float .w-update-pill {
    position: relative;
    display: inline-flex;
    align-items: center;
    gap: 6px;
    min-height: 32px;
    height: 32px;
    max-width: 100%;
    padding: 0 10px 0 12px;
    border: 0;
    border-radius: 0;
    background: transparent;
    color: var(--fg);
    font: inherit;
    font-size: 12px;
    font-weight: 600;
    line-height: 1;
    cursor: pointer;
    white-space: nowrap;
    min-width: 0;
  }
  .w-update-pill-float .w-update-pill:hover {
    background: var(--imp-state-hover, var(--soft));
  }
  .w-update-pill-float .w-update-pill:focus-visible {
    outline: 2px solid var(--accent);
    outline-offset: -2px;
  }
  .w-update-pill-float .w-update-pill:disabled {
    opacity: 0.72;
    cursor: progress;
  }
  .w-update-pill-float .w-update-pill-icon {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    color: var(--accent);
    line-height: 0;
    flex-shrink: 0;
  }
  .w-update-pill-float .w-update-pill svg {
    width: 15px;
    height: 15px;
    display: block;
    flex-shrink: 0;
  }
  .w-update-pill-float .w-update-pill-label {
    display: inline;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    min-width: 0;
  }
  .w-update-pill-float .w-update-pill-ver {
    color: var(--muted);
    font-weight: 500;
    font-size: 11px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    max-width: 112px;
    flex-shrink: 1;
  }
  .w-update-pill-float .w-update-pill-dot {
    position: static;
    width: 6px;
    height: 6px;
    border-radius: 999px;
    background: var(--accent);
    box-shadow: none;
    flex-shrink: 0;
  }
  .w-update-pill-dismiss {
    position: relative;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 30px;
    min-width: 30px;
    height: 32px;
    padding: 0 4px 0 0;
    border: 0;
    border-left: 1px solid color-mix(in oklch, var(--imp-hairline, var(--bd)) 70%, transparent);
    background: transparent;
    color: var(--muted);
    font: inherit;
    font-size: 15px;
    line-height: 1;
    cursor: pointer;
    flex-shrink: 0;
  }
  .w-update-pill-dismiss:hover {
    color: var(--fg);
    background: var(--imp-state-hover, var(--soft));
  }
  .w-update-pill-dismiss:focus-visible {
    outline: 2px solid var(--accent);
    outline-offset: -2px;
  }
  .w-update-pill-dismiss[hidden] {
    display: none;
  }
  @media (max-width: 480px) {
    .w-update-pill-float .w-update-pill-ver {
      display: none;
    }
    .w-update-pill-dismiss::after {
      content: '';
      position: absolute;
      inset: -6px -4px;
    }
  }
  .w-update-pill {
    position: relative;
    display: inline-flex; align-items: center; gap: 5px;
    min-height: 28px; height: 28px; max-width: 156px;
    padding: 0 9px;
    border-radius: var(--imp-radius-pill, 999px);
    border: 1px solid var(--imp-hairline, var(--bd));
    background: var(--imp-surface-high, var(--soft));
    color: var(--accent);
    font: inherit; font-size: 11px; font-weight: 600; line-height: 1;
    cursor: pointer; white-space: nowrap; flex-shrink: 0;
  }
  .w-update-pill:hover {
    border-color: color-mix(in oklch, var(--accent) 45%, var(--bd));
    background: var(--imp-state-hover, var(--soft));
  }
  .w-update-pill:disabled { opacity: 0.65; cursor: progress; }
  .w-update-pill-icon,
  header .w-update-pill .w-update-pill-icon {
    display: inline-flex; align-items: center; justify-content: center;
    line-height: 0; flex-shrink: 0;
  }
  .w-update-pill svg { width: 16px; height: 16px; display: block; flex-shrink: 0; }
  .w-update-pill-label {
    overflow: hidden; text-overflow: ellipsis; white-space: nowrap; min-width: 0;
  }
  .w-update-pill-dot {
    width: 6px; height: 6px; border-radius: 999px;
    background: var(--accent); flex-shrink: 0;
  }
  .w-update-popup > .imp-popup-card { min-width: min(400px, 92vw); max-width: min(560px, 94vw); }
  .w-update-popup .imp-kv-key { min-width: 112px; }
  .w-update-popup .imp-kv-val {
    font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
    font-size: 12px;
    word-break: break-word;
  }
  .w-info-btn { position: relative; }
  .hdr-icon-btn.w-nav-shortcut-btn.active,
  .hdr-icon-btn.w-settings-btn.active {
    background: var(--imp-accent-container);
    border-color: color-mix(in oklab, var(--accent) 44%, var(--bd));
    color: var(--imp-on-accent-container, var(--accent));
    box-shadow: inset 0 -2px 0 var(--accent);
  }
  .w-info-btn-dot {
    display: none;
    position: absolute;
    top: 4px;
    right: 4px;
    width: 6px;
    height: 6px;
    border-radius: 999px;
    background: var(--accent);
    box-shadow: 0 0 0 1.5px var(--imp-surface-bar, var(--panel));
    pointer-events: none;
  }
  .w-info-btn[data-update-available="1"] .w-info-btn-dot { display: block; }
  .w-friction-toggle-btn { position: relative; }
  .w-friction-toggle-btn .w-inbox-badge {
    position: absolute;
    top: -2px;
    right: -3px;
    min-width: 14px;
    height: 14px;
    padding: 0 3px;
    font-size: 9.5px;
    box-shadow: 0 0 0 1.5px var(--imp-surface-bar, var(--panel));
    pointer-events: none;
  }
  .w-update-dialog { display: flex; flex-direction: column; gap: 10px; }
  .w-update-dialog .imp-banner { flex-wrap: wrap; }
  .w-update-dialog .imp-banner-body { min-width: min(240px, 100%); }
  .w-update-progress {
    display: flex;
    flex-direction: column;
    gap: 8px;
  }
  .w-update-progress .imp-state-card {
    padding: 9px 11px;
    border-radius: var(--imp-radius-md, 8px);
    background: color-mix(in oklch, var(--imp-info-container, var(--soft)) 75%, transparent);
    border: 1px solid color-mix(in oklch, var(--accent) 26%, var(--imp-hairline, var(--bd)));
    align-items: center;
  }
  .w-update-progress .imp-state-icon {
    color: var(--accent);
  }
  .w-update-elapsed {
    flex: 0 0 auto;
    font-size: 11px;
    font-weight: 600;
    color: var(--muted);
    padding: 2px 7px;
    border-radius: var(--imp-radius-pill, 999px);
    background: var(--imp-surface-base, var(--surface));
    border: 1px solid var(--imp-hairline, var(--bd));
  }
  .w-update-stages {
    display: grid;
    grid-template-columns: repeat(4, minmax(0, 1fr));
    gap: 5px;
  }
  .w-update-stage {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    min-height: 24px;
    padding: 0 6px;
    border-radius: var(--imp-radius-sm, 6px);
    font-size: 11px;
    font-weight: 600;
    border: 1px solid var(--imp-hairline, var(--bd));
    color: var(--muted);
    background: var(--imp-surface-low, var(--soft));
    white-space: nowrap;
  }
  .w-update-stage.is-active {
    color: var(--accent);
    border-color: color-mix(in oklch, var(--accent) 52%, var(--bd));
    background: color-mix(in oklch, var(--accent) 12%, var(--imp-surface-base, var(--surface)));
  }
  .w-update-stage.is-done {
    color: var(--ok);
    border-color: color-mix(in oklch, var(--ok) 40%, var(--bd));
    background: color-mix(in oklch, var(--ok) 10%, var(--imp-surface-base, var(--surface)));
  }
  .w-update-log-box {
    border: 1px solid var(--imp-hairline, var(--bd));
    border-radius: var(--imp-radius-md, 8px);
    background: var(--imp-surface-low, var(--soft));
    padding: 6px 8px;
  }
  .w-update-log-box[hidden] { display: none; }
  .w-update-details {
    margin-top: 2px;
    border-top: 1px solid var(--imp-hairline, var(--bd));
    padding-top: 6px;
  }
  .w-update-details-summary {
    font-size: 11.5px;
    font-weight: 600;
    color: var(--muted);
    cursor: pointer;
    user-select: none;
    list-style: none;
    display: inline-flex;
    align-items: center;
    gap: 5px;
  }
  .w-update-details-summary::-webkit-details-marker { display: none; }
  .w-update-details-summary::before {
    content: '▸';
    display: inline-block;
    transition: transform 140ms ease;
  }
  .w-update-details[open] > .w-update-details-summary::before {
    transform: rotate(90deg);
  }
  .w-update-details-summary:hover { color: var(--fg); }
  .w-update-details-body { margin-top: 6px; }
  .w-update-actions {
    display: flex;
    flex-wrap: wrap;
    align-items: flex-start;
    justify-content: space-between;
    gap: 8px;
    padding-top: 8px;
    border-top: 1px solid var(--imp-hairline, var(--bd));
  }
  .w-update-actions.is-confirm {
    justify-content: flex-end;
    align-items: center;
  }
  .w-update-actions-primary {
    margin-left: auto;
    display: flex;
    align-items: center;
    gap: 6px;
  }
  .w-update-advanced {
    position: relative;
  }
  .w-update-adv-toggle {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    min-height: 28px;
    padding: 0 10px;
    border-radius: var(--imp-radius-sm, 6px);
    border: 1px solid var(--imp-hairline-strong, var(--bd));
    background: var(--imp-surface-low, var(--surface));
    color: var(--muted);
    font-size: 12px;
    font-weight: 600;
    cursor: pointer;
    user-select: none;
    list-style: none;
  }
  .w-update-adv-toggle::-webkit-details-marker { display: none; }
  .w-update-adv-toggle::after {
    content: '▾';
    font-size: 10px;
    opacity: 0.8;
  }
  .w-update-advanced[open] > .w-update-adv-toggle {
    color: var(--fg);
    background: var(--imp-surface-high, var(--soft));
  }
  .w-update-adv-toggle:hover {
    color: var(--fg);
    background: var(--imp-state-hover, var(--soft));
  }
  .w-update-adv-panel {
    margin-top: 6px;
    display: flex;
    flex-direction: column;
    min-width: 210px;
    padding: 4px;
    border-radius: var(--imp-radius-md, 8px);
    border: 1px solid var(--imp-hairline-strong, var(--bd));
    background: var(--imp-surface-high, var(--soft));
    gap: 2px;
  }
  .w-update-adv-item {
    display: flex;
    align-items: center;
    width: 100%;
    text-align: left;
    min-height: 30px;
    padding: 4px 9px;
    border: 0;
    border-radius: var(--imp-radius-sm, 6px);
    background: transparent;
    color: var(--fg);
    font: inherit;
    font-size: 12px;
    font-weight: 500;
    cursor: pointer;
  }
  .w-update-adv-item:hover {
    background: var(--imp-state-hover, var(--panel));
  }
  @media (max-width: 480px) {
    .w-update-adv-item { min-height: 36px; }
    .w-update-adv-toggle { min-height: 34px; }
  }
  .imp-menu.w-bar-menu { max-height: min(65vh, 380px); overflow-y: auto; min-width: 204px; }
  .imp-menu.w-bar-menu .imp-menu-item[data-section-top="1"] {
    border-top: 1px solid var(--imp-hairline, var(--bd));
    margin-top: 2px;
    padding-top: 6px;
  }
  @media (max-width: 1480px) and (min-width: 769px) {
    .w-header-actions { gap: 4px; }
    .w-inbox-toggle-label,
    .w-aux-toggle-label,
    header .w-update-pill-label {
      display: none;
    }
    .w-inbox-toggle-btn,
    .w-aux-toggle-btn {
      padding: 4px 8px;
      gap: 0;
    }
  }
  @media (max-width: 1360px) and (min-width: 769px) {
    .w-omni-btn .w-shortcut-kbd,
    .w-mobile-feedback-btn-label {
      display: none;
    }
    .w-omni-btn {
      padding: 4px 8px;
    }
    .w-mobile-feedback-btn {
      padding: 4px 8px;
      gap: 0;
    }
  }
  @media (max-width: 1100px) {
    .w-omni-btn-label,
    .w-omni-btn .w-shortcut-kbd,
    .w-mobile-feedback-btn-label,
    .w-inbox-toggle-label,
    .w-aux-toggle-label,
    header .w-update-pill-label { display: none; }
    .w-omni-btn,
    .w-mobile-feedback-btn,
    .w-inbox-toggle-btn,
    .w-aux-toggle-btn,
    header .w-update-pill { min-width: 32px; width: 32px; padding: 0; gap: 0; justify-content: center; }
    .w-inbox-toggle-btn { position: relative; }
    .w-inbox-toggle-btn .w-inbox-badge {
      position: absolute; top: 2px; right: 2px;
      min-width: 14px; height: 14px; padding: 0 3px; font-size: 9.5px;
      box-shadow: 0 0 0 1.5px var(--imp-surface-bar, var(--panel));
      pointer-events: none;
    }
    header .w-header-actions { gap: 3px; }
    header .w-update-pill-dot {
      position: absolute; top: 4px; right: 4px;
      box-shadow: 0 0 0 1.5px var(--imp-surface-bar, var(--panel));
    }
  }
  @media (max-width: 920px) and (min-width: 769px) {
    .w-omni-btn,
    .w-mobile-feedback-btn,
    .w-inbox-toggle-btn,
    .w-aux-toggle-btn,
    header .w-update-pill { min-width: 28px; width: 28px; }
    header .w-header-actions { gap: 2px; }
    .w-nav-back-txt { display: none; }
    .w-nav-back { padding: 3px 6px; }
    .w-window-bar { gap: 2px; }
    .w-window-bar select { max-width: 60px; }
  }
  @media (max-width: 768px) {
    header {
      padding: 0 6px;
      height: 48px;
      min-height: 48px;
      max-height: 48px;
      gap: 2px;
    }
    header .w-header-actions { gap: 0; flex-shrink: 0; }
    header .w-win-mobile-label {
      display: block; flex: 0 1 auto; min-width: 0;
      max-width: min(148px, 100%); height: 44px; min-height: 44px;
      padding: 0 6px; margin-right: 4px;
      font-family: inherit; font-size: 14px; font-weight: 600; line-height: 44px; color: var(--fg);
      white-space: nowrap; overflow: hidden; text-overflow: ellipsis;
      user-select: none;
    }
    header .w-rollup-slot[data-widget-kind="pet-pill"] {
      margin-right: 4px;
    }
    header .w-rollup-slot[data-widget-kind="pet-pill"] .imp-pet-pill {
      position: relative;
      min-height: 30px; height: 30px; min-width: 44px;
      padding: 0 8px 0 6px;
      border-radius: var(--imp-radius-pill, 999px);
      background-color: var(--imp-surface-high, var(--soft));
      border: 1px solid var(--imp-hairline, var(--bd));
    }
    header .w-rollup-slot[data-widget-kind="pet-pill"] .imp-pet-pill::after {
      content: '';
      position: absolute;
      inset: -7px -2px;
    }
    header .w-nav-back,
    header .w-omni-btn,
    header .w-mobile-feedback-btn,
    header .w-update-pill,
    header .hdr-icon-btn {
      position: relative;
      isolation: isolate;
      width: 44px; min-width: 44px; height: 44px; min-height: 44px;
      padding: 0; justify-content: center;
      background-color: transparent;
      border-color: transparent;
      color: var(--fg);
    }
    header .w-update-pill {
      width: 38px; min-width: 38px;
      color: var(--accent);
    }
    header .w-inbox-toggle-btn,
    header .w-aux-toggle-btn {
      position: relative;
      isolation: isolate;
      width: auto; min-width: 38px; height: 44px; min-height: 44px;
      padding: 0 6px; gap: 3px; justify-content: center;
      font-size: 12px; font-weight: 500;
      background-color: transparent;
      border-color: transparent;
      color: var(--fg);
    }
    header .w-update-pill-dot {
      top: 10px; right: 7px;
    }
    header .w-info-btn-dot {
      top: 10px; right: 10px;
    }
    header .w-friction-toggle-btn .w-inbox-badge {
      top: 5px; right: 4px;
    }
    header .w-nav-back::before,
    header .w-omni-btn::before,
    header .w-mobile-feedback-btn::before,
    header .w-update-pill::before,
    header .w-inbox-toggle-btn::before,
    header .w-aux-toggle-btn::before,
    header .hdr-icon-btn::before {
      content: '';
      position: absolute;
      inset: 6px;
      border-radius: var(--imp-radius-md, 8px);
      background: transparent;
      z-index: -1;
      transition: background-color var(--imp-dur-fast, 140ms) var(--imp-ease-out, ease);
    }
    header .w-inbox-toggle-btn::before,
    header .w-aux-toggle-btn::before {
      inset: 6px 2px;
    }
    header .w-nav-back:not(:disabled):hover::before,
    header .w-nav-back:not(:disabled):active::before,
    header .w-omni-btn:hover::before,
    header .w-omni-btn:active::before,
    header .w-mobile-feedback-btn:hover::before,
    header .w-mobile-feedback-btn:active::before,
    header .w-update-pill:hover::before,
    header .w-update-pill:active::before,
    header .w-inbox-toggle-btn:hover::before,
    header .w-inbox-toggle-btn:active::before,
    header .w-aux-toggle-btn:hover::before,
    header .w-aux-toggle-btn:active::before,
    header .hdr-icon-btn:hover::before,
    header .hdr-icon-btn:active::before {
      background: var(--imp-state-hover, var(--imp-surface-high));
    }
    header .hdr-icon-btn.w-nav-shortcut-btn.active,
    header .hdr-icon-btn.w-settings-btn.active {
      background-color: transparent;
      border-color: transparent;
      color: var(--imp-on-accent-container, var(--accent));
      box-shadow: none;
    }
    header .hdr-icon-btn.w-nav-shortcut-btn.active::before,
    header .hdr-icon-btn.w-settings-btn.active::before {
      background: var(--imp-accent-container);
      box-shadow: inset 0 -2px 0 var(--accent);
    }
    header .w-nav-back:focus-visible,
    header .w-omni-btn:focus-visible,
    header .w-mobile-feedback-btn:focus-visible,
    header .w-update-pill:focus-visible,
    header .w-inbox-toggle-btn:focus-visible,
    header .w-aux-toggle-btn:focus-visible,
    header .hdr-icon-btn:focus-visible {
      outline: none;
    }
    header .w-nav-back:focus-visible::before,
    header .w-omni-btn:focus-visible::before,
    header .w-mobile-feedback-btn:focus-visible::before,
    header .w-update-pill:focus-visible::before,
    header .w-inbox-toggle-btn:focus-visible::before,
    header .w-aux-toggle-btn:focus-visible::before,
    header .hdr-icon-btn:focus-visible::before {
      background: var(--imp-state-hover, var(--imp-surface-high));
      box-shadow: 0 0 0 2px var(--accent);
    }
    header .w-nav-back:disabled {
      opacity: 0.32;
      background-color: transparent;
    }
  }
  @media (max-width: 640px) {
    .w-inbox-toggle-label,
    .w-aux-toggle-label {
      display: none;
    }
    .app > header {
      padding: 0 2px;
      gap: 2px;
    }
    .app > header .w-window-bar {
      gap: 2px;
    }
    .app > header .w-header-actions {
      gap: 0;
    }
    .app > header .w-win-tabs-row {
      gap: 0;
    }
    .app > header .w-win-mobile-label {
      padding: 0 2px;
      margin-right: 0;
      font-size: 13px;
      line-height: 44px;
    }
    .app > header .w-window-bar > .w-rollup-slot:has(> .widget-body:empty),
    .app > header .w-header-actions > .w-rollup-slot:has(> .widget-body:empty),
    .app > header .w-rollup-slot[data-widget-kind="aux-toggle"],
    .app > header .w-rollup-slot[data-widget-kind="inbox-toggle"]:has(.w-inbox-badge[hidden]) {
      display: none;
    }
    .app > header .w-inbox-toggle-btn {
      width: 40px;
      min-width: 40px;
      height: 44px;
      min-height: 44px;
      padding: 0;
      gap: 0;
      justify-content: center;
    }
    .app > header .w-inbox-toggle-btn .w-inbox-badge {
      position: absolute;
      top: 5px;
      right: 2px;
      min-width: 14px;
      height: 14px;
      padding: 0 3px;
      font-size: 9.5px;
      box-shadow: 0 0 0 1.5px var(--imp-surface-bar, var(--panel));
      pointer-events: none;
    }
    .app > header .w-rollup-slot[data-widget-kind="pet-pill"] {
      margin-right: 4px;
    }
    .app > header .w-rollup-slot[data-widget-kind="pet-pill"] .imp-pet-pill {
      min-width: 40px;
      padding: 0 5px 0 4px;
      gap: 2px;
    }
  }
  @media (max-width: 460px) {
    .app > header {
      padding: 0 2px;
      gap: 2px;
    }
    .app > header .w-window-bar { gap: 1px; min-width: 0; }
    .app > header .w-win-mobile-label {
      font-size: 12.5px;
      padding: 0 2px 0 0;
    }
    .app > header .w-nav-back,
    .app > header .w-omni-btn,
    .app > header .hdr-icon-btn {
      width: 36px; min-width: 36px; height: 44px; min-height: 44px;
    }
    .app > header .w-mobile-feedback-btn,
    .app > header .w-inbox-toggle-btn {
      width: 40px; min-width: 40px; height: 44px; min-height: 44px;
    }
    header .w-info-btn-dot {
      top: 10px; right: 6px;
    }
    header .w-friction-toggle-btn .w-inbox-badge {
      top: 5px; right: 2px;
    }
    header .w-nav-back::before,
    header .w-omni-btn::before,
    header .hdr-icon-btn::before {
      inset: 6px 2px;
    }
    header .w-mobile-feedback-btn::before,
    header .w-inbox-toggle-btn::before {
      inset: 6px 4px;
    }
  }
  @media (max-width: 420px) {
    .app > header {
      padding: 0 2px;
      gap: 1px;
    }
    .app > header .w-window-bar { gap: 1px; min-width: 0; }
    .app > header .w-header-actions { gap: 0; }
    .app > header .w-win-mobile-label {
      max-width: 100%; padding: 0 1px 0 0; margin-right: 0; font-size: 11.5px; line-height: 44px;
    }
    .app > header .w-nav-back,
    .app > header .w-omni-btn,
    .app > header .w-inbox-toggle-btn,
    .app > header .hdr-icon-btn {
      width: 30px; min-width: 30px; height: 44px; min-height: 44px;
    }
    .app > header .w-mobile-feedback-btn {
      width: 40px; min-width: 40px; height: 44px; min-height: 44px;
    }
    header .w-update-pill {
      width: 30px; min-width: 30px; height: 44px; min-height: 44px;
    }
    header .w-update-pill-dot {
      top: 10px; right: 4px;
    }
    header .w-info-btn-dot {
      top: 10px; right: 4px;
    }
    header .w-friction-toggle-btn .w-inbox-badge {
      top: 5px; right: 0;
    }
    header .w-nav-back::before,
    header .w-omni-btn::before,
    header .w-inbox-toggle-btn::before,
    header .w-aux-toggle-btn::before,
    header .hdr-icon-btn::before {
      inset: 6px 1px;
    }
    header .w-mobile-feedback-btn::before {
      inset: 6px 4px;
    }
    header .w-update-pill::before {
      inset: 6px 1px;
    }
  }
  @keyframes imp-bar-spin { to { transform: rotate(360deg); } }
  @media (prefers-reduced-motion: reduce) {
    .w-win-tab-indicator { transition: none; }
    .w-layout-picker-busy { animation: none; }
  }
`;

const FLOATING_CSS = `
  .w-header-winbar {
    display: flex; align-items: center; flex: 1 1 auto; min-width: 0; overflow: hidden;
  }
  .w-window-bar {
    display: flex; flex-wrap: nowrap; align-items: center; gap: 6px;
    padding: 0; width: 100%; min-width: 0; min-height: 30px;
    background: transparent; border: 0; border-radius: 0; box-shadow: none;
    pointer-events: auto; font-size: var(--imp-fs-xs, 12px); overflow: hidden;
  }
  .w-nav-back { display: inline-flex; align-items: center; gap: 4px; padding: 3px 8px; min-height: 28px; height: 28px; font-weight: 600; flex-shrink: 0; white-space: nowrap; }
  .w-nav-back:disabled { opacity: 0.45; cursor: not-allowed; }
  .w-nav-trail-history { display: inline-flex; align-items: center; padding: 2px 6px; min-height: 24px; height: 24px; font-size: var(--imp-fs-2xs, 11px); font-weight: 600; color: var(--muted); border-radius: var(--imp-radius-pill, 999px); flex-shrink: 0; white-space: nowrap; }
  .w-nav-trail-history[hidden] { display: none; }
  .w-nav-trail-group { display: flex; align-items: center; gap: 4px; flex-wrap: nowrap; min-width: 0; }
  .w-win-tabs-row { display: flex; align-items: center; gap: 4px; min-width: 0; width: 100%; }
  .w-win-tabs { display: flex; align-items: center; gap: 4px; flex-wrap: nowrap; overflow-x: auto; scrollbar-width: none; min-width: 0; flex: 1 1 auto; }
  .w-win-tabs::-webkit-scrollbar { display: none; }
  .w-win-tabs[data-scroll-left="1"][data-scroll-right="0"] {
    -webkit-mask-image: linear-gradient(to right, transparent, black 18px);
    mask-image: linear-gradient(to right, transparent, black 18px);
  }
  .w-win-tabs[data-scroll-left="0"][data-scroll-right="1"] {
    -webkit-mask-image: linear-gradient(to right, black calc(100% - 18px), transparent);
    mask-image: linear-gradient(to right, black calc(100% - 18px), transparent);
  }
  .w-win-tabs[data-scroll-left="1"][data-scroll-right="1"] {
    -webkit-mask-image: linear-gradient(to right, transparent, black 18px, black calc(100% - 18px), transparent);
    mask-image: linear-gradient(to right, transparent, black 18px, black calc(100% - 18px), transparent);
  }
  .w-win-actions { display: inline-flex; align-items: center; gap: 4px; flex-shrink: 0; }
  .w-win-tab, .w-win-new, .w-win-save, .w-win-layouts-btn, .w-win-more-btn, .w-win-pane-btn { flex-shrink: 0; white-space: nowrap; min-height: 28px; height: 28px; padding: 3px 8px; }
  .w-win-tab[hidden], .w-win-more-btn[hidden], .w-win-pane-btn[hidden] { display: none; }
  .w-win-layouts-btn, .w-win-more-btn, .w-win-pane-btn { display: inline-flex; align-items: center; gap: 4px; }
  .w-win-pane-btn { padding: 3px 6px; justify-content: center; color: var(--muted); border-color: transparent; background: transparent; }
  .w-win-pane-btn:hover { color: var(--fg); background: var(--imp-state-hover, var(--soft)); }
  .w-win-more-btn { font-size: var(--imp-fs-2xs, 11px); font-weight: 600; padding: 3px 6px; }
  .w-win-mobile-label { display: none; }
  .w-window-bar > .w-rollup-slot[data-widget-kind="nav-trail"] { flex: 0 0 auto; min-width: 0; }
  .w-window-bar > .w-rollup-slot[data-widget-kind="window-tabs"] { flex: 1 1 auto; min-width: 0; overflow: hidden; }
  .w-window-bar > .w-rollup-slot[data-widget-kind="layout-picker"],
  .w-window-bar > .w-rollup-slot[data-widget-kind="store-picker"] { flex: 0 0 auto; }
  .w-window-bar select { font-size: var(--imp-fs-xs, 12px); max-width: min(144px, 11vw); min-width: 0; min-height: 28px; height: 28px; padding: 2px 22px 2px 7px; }
  .w-window-bar select[data-action="store-select"] { max-width: min(156px, 12vw); text-overflow: ellipsis; }
  @media (max-width: 1480px) and (min-width: 769px) {
    .w-window-bar { gap: 4px; }
    .w-win-tabs { gap: 2px; }
    .w-win-tab { padding: 3px 5px; font-size: 11.5px; }
    .w-win-layouts-btn { padding: 3px 6px; }
    .w-nav-back { padding: 3px 6px; }
    .w-nav-back-txt { display: none; }
    .w-window-bar select { max-width: min(108px, 8.5vw); }
  }
  @media (max-width: 1360px) and (min-width: 769px) {
    .w-window-bar select[data-action="store-select"] { max-width: min(110px, 9vw); }
  }
  @media (max-width: 1150px) {
    .w-window-bar { gap: 4px; }
    .w-win-tabs { gap: 2px; }
    .w-win-tab { padding: 3px 5px; font-size: 11.5px; }
    .w-win-layouts-btn { padding: 3px 6px; }
    .w-nav-back { padding: 3px 6px; }
    .w-window-bar select { max-width: 72px; }
  }
  .w-win-tab.active {
    background: var(--imp-surface-high, var(--soft)); border-color: transparent;
    color: var(--fg); font-weight: 600;
  }
  .w-toast-stack { display: flex; flex-direction: column; gap: 6px; pointer-events: none; }
  .w-toast-stack .tmux-toast { pointer-events: auto; }
  .imp-popup-backdrop:not(.is-drawer):not(.is-sheet) > .w-popup-card:not(.is-pane-popout) {
    width: var(--imp-popup-width, min(860px, 100%));
    max-height: var(--imp-popup-height, min(84dvh, 760px));
  }
  .w-popup-body { min-height: 160px; }
  .w-edge-row { cursor: pointer; border-radius: 6px; transition: background-color var(--imp-dur-fast, 150ms) var(--imp-ease-out, ease); }
  @media (hover: hover) {
    .w-edge-row:hover { background: color-mix(in srgb, var(--accent) 12%, transparent); }
  }
  @media (prefers-reduced-motion: reduce) {
    .w-edge-row {
      transition: none;
      animation: none;
    }
  }
  @media (max-width: 768px) {
    .w-header-winbar {
      position: static; flex: 1 1 0%; min-width: 0; height: auto;
      background: transparent; border: 0; padding: 0; overflow: hidden;
    }
    .w-window-bar {
      flex-wrap: nowrap; overflow: hidden;
      padding: 0; gap: 4px; min-height: 44px; max-height: 44px;
    }
    .w-window-bar > .w-rollup-slot { flex: 0 0 auto; }
    .w-window-bar > .w-rollup-slot[data-widget-kind="nav-trail"] { min-width: 0; max-width: 48px; }
    .w-win-actions,
    .w-win-tabs,
    .w-window-bar > .w-rollup-slot[data-widget-kind="layout-picker"] { display: none; }
    .w-window-bar > .w-rollup-slot[data-widget-kind="window-tabs"] {
      margin-left: 0; flex: 0 1 auto; min-width: 0; max-width: 100%; overflow: hidden;
    }
    .w-window-bar > .w-rollup-slot[data-widget-kind="window-tabs"]:has(.w-win-tabs[data-win-count="0"]),
    .w-window-bar > .w-rollup-slot[data-widget-kind="window-tabs"]:has(.w-win-tabs[data-win-count="1"]) {
      display: none;
    }
    .w-win-tabs-row { width: 100%; max-width: 100%; min-width: 0; gap: 4px; overflow: hidden; }
    .w-nav-trail-group { flex-wrap: nowrap; overflow: hidden; max-width: 100%; }
    .w-nav-back {
      width: 44px; min-width: 44px; height: 44px; min-height: 44px; font-size: 14px; padding: 0; justify-content: center; flex-shrink: 0;
    }
    .w-nav-back-txt,
    .w-nav-trail-history { display: none; }
    .w-win-mobile-label {
      display: inline-block; flex: 0 1 auto; min-width: 0; max-width: 100%;
      padding: 0 4px; font-size: 13px; font-weight: 600; line-height: 44px;
      color: var(--fg); white-space: nowrap; overflow: hidden; text-overflow: ellipsis;
    }
    .w-window-bar select {
      height: 36px; min-height: 36px; font-size: 12px; padding: 4px 20px 4px 7px; background-position: right 6px center; white-space: nowrap; flex: 0 0 auto;
      width: auto; min-width: 58px; max-width: 92px; display: inline-block; line-height: 26px; overflow: hidden; text-overflow: ellipsis;
    }
    .w-window-bar select[data-action="store-select"] { flex: 0 0 auto; width: auto; min-width: 68px; max-width: 104px; }
  }
`;

/** Injects CSS rules for the bar & floating navigation widgets idempotently. */
export function ensureBarStyles(): void {
  if (typeof document === 'undefined') return;
  if (!document.getElementById(BAR_CSS_ID)) {
    const css = document.createElement('style');
    css.id = BAR_CSS_ID;
    css.textContent = BAR_CSS;
    document.head.appendChild(css);
  }
  if (!document.getElementById(FLOATING_CSS_ID)) {
    const css = document.createElement('style');
    css.id = FLOATING_CSS_ID;
    css.textContent = FLOATING_CSS;
    document.head.appendChild(css);
  }
}
