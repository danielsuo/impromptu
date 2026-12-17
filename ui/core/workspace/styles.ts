const CSS_ID = 'imp-pane-ux-css';

/**
 * Inject workspace shell, switcher, collapse, drag, mobile/fold responsive,
 * and accessibility/tap-target styles.
 *
 * Uses zero raw hex colors and zero importance overrides: base styles
 * live in `@layer widgets`, while viewport/collapse/reduced-motion overrides
 * use unlayered high-specificity selectors to win cleanly over `ui/tmux`'s
 * unlayered kernel defaults.
 */
export function ensureWorkspaceStyles(): void {
  if (typeof document === 'undefined' || document.getElementById(CSS_ID)) return;
  const css = document.createElement('style');
  css.id = CSS_ID;
  css.textContent = `@layer widgets {
      .tmux-responsive-shell {
        display: flex; flex-direction: column; flex: 1; min-width: 0; min-height: 0; gap: 2px;
      }
      .pane-switcher {
        position: relative;
        display: flex; align-items: stretch; gap: 4px; overflow: hidden;
        padding: 0 6px; flex: 0 0 auto; min-height: 38px; height: 38px;
        border-bottom: 1px solid var(--imp-hairline, var(--bd));
        background: var(--imp-surface-low, var(--surface));
      }
      .pane-switcher-tabs {
        position: relative;
        display: flex; align-items: stretch; gap: 2px; overflow-x: auto; overflow-y: hidden;
        flex: 1 1 auto; min-width: 0; scrollbar-width: none;
      }
      .pane-switcher-tabs[data-scroll-right="1"]:not([data-scroll-left="1"]) {
        -webkit-mask-image: linear-gradient(to right, black 0%, black calc(100% - 20px), transparent 100%);
        mask-image: linear-gradient(to right, black 0%, black calc(100% - 20px), transparent 100%);
      }
      .pane-switcher-tabs[data-scroll-left="1"]:not([data-scroll-right="1"]) {
        -webkit-mask-image: linear-gradient(to right, transparent 0%, black 20px, black 100%);
        mask-image: linear-gradient(to right, transparent 0%, black 20px, black 100%);
      }
      .pane-switcher-tabs[data-scroll-left="1"][data-scroll-right="1"] {
        -webkit-mask-image: linear-gradient(to right, transparent 0%, black 20px, black calc(100% - 20px), transparent 100%);
        mask-image: linear-gradient(to right, transparent 0%, black 20px, black calc(100% - 20px), transparent 100%);
      }
      .pane-switcher-tabs::-webkit-scrollbar { display: none; }
      .pane-pill {
        flex: 0 0 auto; font-size: 12px; font-weight: 500; padding: 0 10px;
        min-height: 36px; border: 0; border-bottom: 2px solid transparent; border-radius: 0;
        background: transparent; color: var(--muted);
        white-space: nowrap; cursor: pointer; touch-action: manipulation;
        display: inline-flex; align-items: center;
      }
      .pane-pill.companion { color: var(--fg); border-bottom-color: color-mix(in oklab, var(--accent) 45%, transparent); }
      .pane-pill.active {
        background: transparent; color: var(--fg); border-color: transparent;
        border-bottom-color: var(--accent); font-weight: 600;
      }
      .pane-switcher-more {
        flex: 0 0 auto; align-self: center;
        min-width: 32px; min-height: 32px; width: 32px; height: 32px; padding: 0;
        display: inline-flex; align-items: center; justify-content: center;
        border-radius: var(--imp-radius-sm, 6px); border: 1px solid transparent;
        background: transparent; color: var(--muted); cursor: pointer; touch-action: manipulation;
      }
      .pane-switcher-more:hover {
        background: var(--imp-state-hover, color-mix(in oklab, var(--accent) 10%, transparent));
        color: var(--fg);
      }
      @media (max-width: 768px), (pointer: coarse) {
        .pane-switcher {
          min-height: 44px;
          height: 44px;
          background: var(--imp-surface-base, var(--surface));
        }
        .pane-switcher-more {
          position: relative;
          isolation: isolate;
          min-width: 44px; min-height: 44px; width: 44px; height: 44px;
          background: transparent;
          border-color: transparent;
        }
        .pane-switcher-more::before {
          content: '';
          position: absolute;
          inset: 6px;
          border-radius: var(--imp-radius-md, 8px);
          background: transparent;
          z-index: -1;
        }
        .pane-switcher-more:hover {
          background: transparent;
        }
        .pane-switcher-more:hover::before,
        .pane-switcher-more:active::before {
          background: var(--imp-state-hover, color-mix(in oklab, var(--accent) 10%, transparent));
        }
      }
      body.has-single-pane-win #stage .pane:not(.is-collapsed) > .pane-hdr,
      body:not(.has-zoomed-pane) #stage .phone-pane-slot.is-single > .pane:not(.is-collapsed) > .pane-hdr {
        display: none;
      }
      .pane-stage-body {
        display: flex; flex: 1; min-width: 0; min-height: 0;
      }
      .pane, .pane-body, .split, .split-child {
        min-width: 0;
      }
      .pane-hdr {
        container-type: inline-size;
        width: 100%;
        touch-action: pan-y; min-height: 40px; padding: 4px 8px; gap: 3px; box-sizing: border-box;
      }
      .pane-hdr button, .pane-hdr .pane-split-select {
        height: 28px; min-height: 28px; box-sizing: border-box;
      }
      .pane-hdr button.pane-icon-btn {
        width: 28px; min-width: 28px; padding: 0;
        display: inline-flex; align-items: center; justify-content: center; flex-shrink: 0;
      }
      .pane-hdr-actions {
        display: inline-flex; align-items: center; gap: 2px; flex-shrink: 0;
        opacity: 0.88;
        transition: opacity var(--imp-dur-fast, 140ms) var(--imp-ease-out, ease);
      }
      .pane:hover .pane-hdr-actions,
      .pane:focus-within .pane-hdr-actions,
      .pane.is-chrome-revealed .pane-hdr-actions,
      .pane-hdr:hover .pane-hdr-actions,
      .pane-hdr:focus-within .pane-hdr-actions {
        opacity: 1;
      }
      .pane-hdr > .pane-hdr-actions > button.pane-icon-btn {
        width: 22px; min-width: 22px; height: 22px; min-height: 22px; padding: 0;
        border-radius: var(--imp-radius-sm, 5px);
        color: var(--muted);
      }
      .pane-hdr > .pane-hdr-actions > button.pane-icon-btn:hover,
      .pane-hdr > .pane-hdr-actions > button.pane-icon-btn:focus-visible {
        color: var(--fg);
      }
      .pane-hdr > .pane-hdr-actions > button.pane-icon-btn.active {
        color: var(--accent);
        background: var(--imp-state-hover, color-mix(in oklab, var(--accent) 12%, transparent));
      }
      .pane-more-wrap {
        position: relative; display: inline-flex; align-items: center; flex-shrink: 0;
      }
      .pane-more-menu {
        max-height: min(320px, 65dvh);
        overflow-y: auto;
      }
      .pane-more-menu .imp-menu-item:disabled {
        font-size: 11px;
        font-weight: 700;
        text-transform: uppercase;
        letter-spacing: 0.05em;
        color: var(--muted);
        opacity: 0.85;
        padding: 6px 10px 3px;
        cursor: default;
      }
      .pane-hdr input, .pane-hdr textarea {
        user-select: text; -webkit-user-select: text;
      }
      .pane-grip {
        display: none; align-items: center; justify-content: center; flex: 0 0 auto;
        min-width: 28px; min-height: 26px; padding: 0 7px; margin-right: 4px;
        border-radius: 6px; border: 1px solid transparent;
        background: transparent; color: var(--muted);
        font-size: 13px; font-weight: 700; line-height: 1; letter-spacing: -1px;
        cursor: grab; touch-action: none;
        user-select: none; -webkit-user-select: none; -webkit-touch-callout: none;
        transition: background 140ms ease, color 140ms ease, opacity 140ms ease;
      }
      body.has-reorderable-panes .pane-grip,
      body.has-multi-pane .pane-grip {
        display: inline-flex;
      }
      .pane-grip:hover {
        opacity: 1; color: var(--fg); background: var(--imp-state-hover, color-mix(in oklab, var(--accent) 12%, transparent));
      }
      .pane-grip:active,
      .pane.is-pane-holding .pane-grip,
      .pane.is-dragged-pane .pane-grip {
        opacity: 1; background: color-mix(in oklab, var(--accent) 18%, transparent);
        color: var(--accent); cursor: grabbing;
      }
      @media (max-width: 768px), (pointer: coarse) {
        .pane-hdr { min-height: 44px; }
        .pane-hdr button.pane-icon-btn,
        .pane-grip {
          position: relative;
          min-width: 36px; min-height: 36px;
        }
        .pane-hdr > .pane-hdr-actions > button.pane-icon-btn {
          width: 26px; min-width: 26px; height: 26px; min-height: 26px;
        }
        .pane-hdr button.pane-icon-btn::after,
        .pane-grip::after {
          content: '';
          position: absolute;
          inset: -4px;
        }
        .pane-hdr > .pane-hdr-actions > button.pane-icon-btn::after {
          inset: -6px -1px;
        }
        .pane-grip {
          padding: 0 9px; font-size: 15px;
        }
      }
      body.has-reorderable-panes .pane-pill[data-pane-id] {
        cursor: grab; user-select: none; -webkit-user-select: none; -webkit-touch-callout: none;
      }
      .pane-hdr button, .pane-hdr select, .pane-hdr input {
        cursor: pointer; touch-action: manipulation;
      }
      .pane.is-pane-holding {
        outline: 2px solid var(--accent); transform: scale(0.988);
        transition: transform 120ms ease, box-shadow 120ms ease;
      }
      .pane.is-dragged-pane {
        box-shadow: var(--shadow-float, 0 20px 48px oklch(0.06 0.015 252 / 0.38)), 0 0 0 2px var(--accent);
        opacity: 0.96; will-change: transform;
      }
      .pane.is-dragged-pane .pane-hdr {
        box-shadow: inset 0 -2px 0 var(--accent);
      }
      .pane-drop-slot {
        flex: 1; min-width: 0; min-height: 60px; border-radius: 8px;
        border: 2px dashed var(--bd); background: color-mix(in oklab, var(--accent) 7%, transparent);
        display: flex; align-items: flex-end; justify-content: center; padding: 12px;
        color: var(--muted); font-size: 12px; font-weight: 600;
        transition: border-color 140ms ease, background 140ms ease;
      }
      .pane-drop-slot.is-target {
        border-color: var(--accent); background: color-mix(in oklab, var(--accent) 16%, transparent); color: var(--fg);
      }
      .pane-switcher.is-drop-zone {
        border: 1px dashed var(--accent); border-radius: 10px; padding: 4px;
        background: color-mix(in oklab, var(--accent) 9%, transparent);
      }
      .pane-pill.is-pill-holding {
        transform: scale(1.04); box-shadow: 0 0 0 2px var(--accent);
        transition: transform 100ms ease;
      }
      .pane-pill.is-dragged-pill {
        box-shadow: var(--shadow-float, 0 10px 24px oklch(0.06 0.015 252 / 0.32)), 0 0 0 2px var(--accent);
        opacity: 0.96; will-change: transform;
      }
      .pane-pill.is-drop-target {
        border-color: var(--accent); background: color-mix(in oklab, var(--accent) 24%, transparent);
        color: var(--fg); transform: scale(1.08);
        box-shadow: 0 4px 12px color-mix(in oklab, var(--accent) 28%, transparent);
      }
      .pane-pill-drop-slot {
        flex: 0 0 auto; border-radius: 999px; border: 1.5px dashed var(--accent);
        background: color-mix(in oklab, var(--accent) 11%, transparent);
      }
      body[data-viewport-mode="phone"] .stage,
      body[data-viewport-mode="fold"] .stage {
        flex: 1; min-width: 0; min-height: 0; display: flex;
      }
      .pane-stage-body.is-phone-stack {
        flex-direction: column; gap: 0; background: var(--imp-surface-canvas);
        overflow-y: auto; overflow-x: hidden;
        -webkit-overflow-scrolling: touch; overscroll-behavior-y: contain;
        padding: 0;
      }
      .phone-pane-slot {
        flex: 1 1 0px; min-height: var(--imp-phone-min-h, 185px);
        display: flex; flex-direction: column; min-width: 0;
      }
      .pane-stage-body.is-phone-stack[data-pane-count="2"] > .phone-pane-slot,
      .phone-pane-slot[data-stack-resized="1"] {
        min-height: 96px;
      }
      .phone-pane-slot.is-single {
        flex: 1 1 auto; min-height: 0;
      }
      .pane-hdr button,
      .pane-hdr .pane-hdr-actions,
      .pane-hdr .pane-more-wrap {
        position: relative;
        z-index: 5;
      }
      .gutter:focus-visible,
      .phone-stack-gutter:focus-visible {
        outline: 2px solid var(--accent);
        outline-offset: 1px;
        background: color-mix(in oklch, var(--accent) 45%, var(--imp-surface-canvas));
      }
      .phone-stack-gutter {
        position: relative; flex: 0 0 2px; height: 2px; min-height: 2px;
        background: var(--imp-surface-canvas);
        cursor: row-resize; touch-action: none;
        user-select: none; -webkit-user-select: none;
      }
      .phone-stack-gutter::before {
        content: ''; position: absolute; left: 0; right: 0; top: -8px; bottom: -8px; z-index: 4;
      }
      .phone-stack-gutter::after {
        content: ''; position: absolute; left: 50%; top: 50%;
        width: 34px; height: 3px; border-radius: 999px;
        transform: translate(-50%, -50%);
        background: var(--imp-hairline-strong, var(--bd));
        opacity: 0.65;
        transition: opacity 120ms ease, background-color 120ms ease, width 120ms ease;
      }
      .phone-stack-gutter.dragging,
      .phone-stack-gutter:hover {
        background: color-mix(in oklch, var(--accent) 32%, var(--imp-surface-canvas));
      }
      .phone-stack-gutter.dragging::after,
      .phone-stack-gutter:hover::after {
        background: var(--accent); opacity: 1; width: 48px; height: 4px;
      }
      body[data-viewport-mode="phone"] .pane-switcher-tabs .pane-pill,
      .is-phone-stack .pane-switcher-tabs .pane-pill {
        min-height: 44px; display: inline-flex; align-items: center; flex-shrink: 0;
      }
      .pane > .pane-body {
        opacity: 1;
      }
      .pane.is-collapsed > .pane-body {
        display: none;
        opacity: 0;
      }
      .pane.is-collapsed.is-collapsed-h > .pane-hdr {
        @starting-style { opacity: 0.72; transform: scale(0.97); }
        transition:
          opacity var(--imp-dur-fast, 150ms) var(--imp-ease-out, cubic-bezier(0.23, 1, 0.32, 1)),
          transform var(--imp-dur-fast, 150ms) var(--imp-spring-snappy, cubic-bezier(0.2, 0.9, 0.3, 1.05));
      }
      .stage.is-stage-activating {
        opacity: 0.76;
        transition: opacity var(--imp-dur-fast, 120ms) ease;
      }
      .pane.is-collapsed.is-collapsed-vertical > .pane-hdr {
        border-bottom: 0;
      }
      .gutter.is-collapsed-gutter {
        pointer-events: none; opacity: 0.4;
      }
      .pane.is-collapsed.is-collapsed-h > .pane-hdr {
        flex: 1 1 auto; flex-direction: column; align-items: center; justify-content: flex-start;
        gap: 10px; padding: 8px 4px; border-bottom: 0; width: 100%; height: 100%; cursor: pointer;
      }
      .pane.is-collapsed.is-collapsed-h > .pane-hdr > .pane-collapse-btn {
        width: 28px; height: 28px; padding: 0;
        display: inline-flex; align-items: center; justify-content: center; flex: 0 0 auto;
      }
      .pane.is-collapsed.is-collapsed-h > .pane-hdr > .pane-title {
        writing-mode: vertical-rl; text-orientation: mixed;
        min-width: 0; min-height: 0; flex: 1 1 auto;
        overflow: hidden; text-overflow: ellipsis; white-space: nowrap;
        display: flex; align-items: center; font-size: 12px;
      }
      .pane.is-collapsed.is-collapsed-left > .pane-hdr > .pane-title {
        transform: rotate(180deg);
      }
      .pane-hdr > .pane-title {
        min-width: 72px; flex: 1 1 auto; overflow: hidden; text-overflow: ellipsis; white-space: nowrap;
      }
      .pane-hdr > .pill {
        flex: 0 1 auto;
        min-width: 0;
        max-width: 110px;
        overflow: hidden;
        text-overflow: ellipsis;
        white-space: nowrap;
      }
      .pane-hdr.is-narrow-pane > .pill {
        display: none;
      }
      @media (max-width: 900px) {
        .pane-hdr > .pill { display: none; }
      }
      .pane-hdr > .pane-split-select {
        flex: 0 1 88px;
        min-width: 64px;
      }
      @container (max-width: 340px) {
        .pane-hdr > .pane-split-select {
          display: none;
        }
      }
      body[data-viewport-mode="phone"] .pane-hdr {
        min-height: 44px;
      }
      body[data-viewport-mode="phone"] .pane-grip {
        min-width: 34px; min-height: 32px; padding: 0 9px; font-size: 15px;
      }
      body[data-viewport-mode="phone"] .pane-hdr > .pill,
      body[data-viewport-mode="phone"] .pane-hdr > button[title="Split horizontal"]:not(.pane-icon-btn),
      body[data-viewport-mode="phone"] .pane-hdr > button[title="Split vertical"]:not(.pane-icon-btn) {
        display: none;
      }
      body[data-viewport-mode="phone"] .pane-hdr > .pane-split-select {
        max-width: 76px;
      }
      body[data-viewport-mode="phone"] .pane-body {
        touch-action: pan-y; -webkit-overflow-scrolling: touch;
      }
      body[data-viewport-mode="fold"] .pane-hdr {
        min-width: 0; max-width: 100%; overflow: hidden; gap: 3px;
      }
      body[data-viewport-mode="fold"] .pane-hdr > .pane-title {
        min-width: 48px;
      }
      body[data-viewport-mode="fold"] .pane-hdr .pane-toolbar {
        min-width: 0; flex: 0 1 auto; overflow-x: auto; scrollbar-width: none;
      }
      body[data-viewport-mode="fold"] .pane-hdr .pane-toolbar::-webkit-scrollbar {
        display: none;
      }
      body[data-viewport-mode="fold"] .pane-hdr .pane-icon-btn {
        flex-shrink: 0;
      }
      @container (max-width: 300px) {
        .pane-hdr {
          padding: 4px 6px;
          gap: 2px;
        }
        body[data-viewport-mode] .pane-hdr > .pane-title,
        .pane-hdr > .pane-title {
          min-width: 0;
        }
        .pane-hdr > .imp-pane-dec-actions {
          min-width: 0;
          flex: 0 1 auto;
          overflow-x: auto;
          scrollbar-width: none;
        }
        .pane-hdr > .imp-pane-dec-actions::-webkit-scrollbar {
          display: none;
        }
        body:not([data-viewport-mode="phone"]) .pane-hdr > .pane-grip {
          min-width: 18px;
          width: 18px;
          padding: 0;
          margin-right: 1px;
        }
        .pane-hdr > .pane-collapse-btn {
          width: 22px;
          min-width: 22px;
          height: 22px;
          min-height: 22px;
        }
        .pane:not(:hover):not(:focus-within):not(.is-chrome-revealed) > .pane-hdr > .pane-hdr-actions > button[data-action="pane-split-h"],
        .pane:not(:hover):not(:focus-within):not(.is-chrome-revealed) > .pane-hdr > .pane-hdr-actions > button[data-action="pane-split-v"] {
          display: none;
        }
      }
      body.is-slack-mobile-nav .stage,
      body.is-slack-mobile-nav .pane-stage-body {
        flex: 1; min-width: 0; min-height: 0; display: flex;
      }
      body.is-slack-mobile-nav .slack-nav-slot > .pane > .pane-hdr {
        display: none;
      }
      body.is-slack-mobile-nav .pane-body {
        padding: 0 4px 4px; touch-action: pan-y; -webkit-overflow-scrolling: touch; min-height: 0;
      }
      @media (max-height: 540px) {
        body[data-viewport-mode="phone"] .pane-stage-body.is-phone-stack > .phone-pane-slot,
        body[data-viewport-mode="phone"] .pane-stage-body > .phone-pane-slot.is-single {
          --imp-phone-min-h: 0px;
          min-height: 0;
        }
        body.is-slack-mobile-nav main { padding: 0; }
        body.is-slack-mobile-nav .slack-nav-slot .pane-hdr { padding: 2px 6px; }
        body.is-slack-mobile-nav .slack-nav-slot .pane-body { padding: 0 4px 4px; gap: 0; }
      }
    }
    @layer overrides {
      body[data-viewport-mode="phone"] .pane-switcher .pane-pill,
      body[data-viewport-mode="phone"] .pane-switcher .pane-pill-stack,
      body[data-viewport-mode="phone"] .pane-switcher .pane-pill-zoom {
        min-height: 44px;
        display: inline-flex;
        align-items: center;
      }
    }
    /* Unlayered cascade overrides winning cleanly over ui/tmux kernel defaults via specificity */
    .app #stage .pane-hdr > button[title="Split horizontal"]:not(.pane-icon-btn),
    .app #stage .pane-hdr > button[title="Split vertical"]:not(.pane-icon-btn),
    .app #stage .pane-hdr > button[title="Toggle zoom"]:not(.pane-icon-btn),
    .app #stage .pane-hdr > button.danger[title="Close pane"]:not(.pane-icon-btn),
    .app #stage .pane-hdr > .pane-split-select {
      display: none;
    }
    body.is-pane-dragging,
    body.is-pane-dragging * {
      cursor: grabbing;
      user-select: none;
      -webkit-user-select: none;
      -webkit-touch-callout: none;
    }
    body.is-gutter-dragging iframe {
      pointer-events: none;
    }
    body[data-viewport-mode="phone"] .app > main,
    body[data-viewport-mode="fold"] .app > main,
    body.is-slack-mobile-nav .app > main {
      display: flex;
      overflow: hidden;
    }
    body[data-viewport-mode="phone"] .app #stage .pane,
    body[data-viewport-mode="fold"] .app #stage .pane,
    body[data-viewport-mode="phone"] .app #stage .phone-pane-slot > .pane {
      min-height: 0;
      max-height: none;
    }
    body[data-viewport-mode="phone"] .app #stage .phone-pane-slot.is-single > .pane,
    body[data-viewport-mode="phone"] .app #stage .phone-pane-slot:not(.is-single) > .pane {
      flex: 1 1 0px;
      min-height: 0;
      max-height: none;
    }
    .app #stage .phone-pane-slot.is-slot-collapsed {
      position: relative;
      z-index: 5;
      flex: 0 0 auto;
      min-height: 0;
    }
    body[data-viewport-mode="phone"] .app #stage .phone-pane-slot:not(.is-single) > .pane.is-collapsed {
      flex: 1 1 auto;
      height: auto;
      min-height: 0;
      max-height: none;
    }
    .app #stage .pane.is-collapsed {
      min-height: 0;
    }
    .app #stage .pane.is-collapsed.is-collapsed-vertical {
      flex: 1 1 auto;
      width: 100%;
      height: auto;
    }
    .app #stage .split-child.is-expanded-split-sibling,
    body[data-viewport-mode="fold"] .app #stage .fold-split > .split-child.is-expanded-split-sibling {
      flex: 1 1 0%;
    }
    .app #stage .split-child.is-collapsed-split-v {
      flex: 0 0 auto;
      min-height: 0;
      max-height: 44px;
      min-width: 0;
    }
    .app #stage .split-child.is-collapsed-split-h,
    body[data-viewport-mode="fold"] .app #stage .fold-split > .split-child.is-collapsed-split-h {
      flex: 0 0 38px;
      width: 38px;
      min-width: 0;
      max-width: 38px;
      min-height: 0;
    }
    .app #stage .pane.is-collapsed.is-collapsed-h {
      flex: 1 1 auto;
      width: 38px;
      min-width: 0;
      max-width: 38px;
      min-height: 0;
      cursor: pointer;
    }
    .app #stage .pane.is-collapsed.is-collapsed-h > .pane-hdr > *:not(.pane-collapse-btn):not(.pane-title) {
      display: none;
    }
    body[data-viewport-mode="fold"] .app #stage .split.horizontal.fold-split {
      flex-direction: row;
      gap: 0;
    }
    body[data-viewport-mode="fold"] .app #stage .fold-split > .gutter {
      display: block;
    }
    body[data-viewport-mode="fold"] .app #stage .fold-split > .split-child {
      min-height: 0;
      min-width: 260px;
      max-width: 100%;
      overflow: hidden;
    }
    body.is-slack-mobile-nav .app #stage .slack-nav-slot {
      flex: 1 1 auto;
      min-width: 0;
      min-height: 0;
      display: flex;
      flex-direction: column;
    }
    body.is-slack-mobile-nav .app #stage .slack-nav-slot > .pane {
      flex: 1 1 auto;
      min-height: 0;
      max-height: none;
    }
    body.is-slack-mobile-nav .app #stage .slack-nav-slot .pane-hdr > .pane-grip,
    body.is-slack-mobile-nav .app #stage .slack-nav-slot .pane-hdr > .pane-collapse-btn,
    body.is-slack-mobile-nav .app #stage .slack-nav-slot .pane-hdr > .pane-split-select,
    body.is-slack-mobile-nav .app #stage .slack-nav-slot .pane-hdr > .pill,
    body.is-slack-mobile-nav .app #stage .slack-nav-slot .pane-hdr > button[title="Split horizontal"]:not(.pane-icon-btn),
    body.is-slack-mobile-nav .app #stage .slack-nav-slot .pane-hdr > button[title="Split vertical"]:not(.pane-icon-btn) {
      display: none;
    }
    body.is-slack-mobile-nav .pane-body,
    body.is-slack-mobile-nav .slack-nav-slot .pane-body {
      padding: 0 4px 4px;
      gap: 0;
    }
    body.is-slack-mobile-nav .w-slack-ch-hdr,
    body.is-slack-mobile-nav .w-slack-feed-hdr,
    body.is-slack-mobile-nav .w-slack-thread-hdr {
      min-height: 44px;
      margin: 0 -8px;
      padding: 0 12px 0 4px;
      background: var(--imp-surface-base, var(--surface));
      border-bottom: 1px solid var(--imp-hairline, var(--bd));
    }
    body.is-slack-mobile-nav .w-slack-ch-hdr {
      margin: 0 -4px;
      padding: 0 12px;
    }
    body.is-slack-mobile-nav .w-slack-hdr-left {
      gap: 4px;
    }
    body.is-slack-mobile-nav .w-slack-back {
      position: relative;
      isolation: isolate;
      min-width: 44px;
      min-height: 44px;
      height: 44px;
      padding: 0 8px 0 4px;
      background: transparent;
      border-color: transparent;
      color: var(--accent);
      font-size: 13px;
      font-weight: 600;
      gap: 4px;
    }
    body.is-slack-mobile-nav .w-slack-back:hover,
    body.is-slack-mobile-nav .w-slack-back:active {
      background: transparent;
      border-color: transparent;
    }
    body.is-slack-mobile-nav .w-slack-back::before {
      content: '';
      position: absolute;
      inset: 6px 2px;
      border-radius: var(--imp-radius-sm, 6px);
      background: transparent;
      z-index: -1;
      transition: background-color var(--imp-dur-fast, 140ms) var(--imp-ease-out, ease);
    }
    body.is-slack-mobile-nav .w-slack-back:hover::before,
    body.is-slack-mobile-nav .w-slack-back:active::before {
      background: var(--imp-state-hover, color-mix(in oklab, var(--accent) 10%, transparent));
    }
    .app #stage:is([data-window-chrome="window"], [data-window-chrome="none"]) > .tmux-responsive-shell {
      gap: 0;
    }
    .app #stage .pane:not(.is-collapsed):is([data-chrome="window"], [data-chrome="none"]) > .pane-hdr {
      display: none;
    }
    .app #stage .pane:is([data-chrome="window"], [data-chrome="none"]):where(:not(.is-dragged-pane)),
    body.has-multi-pane .app #stage .pane:is([data-chrome="window"], [data-chrome="none"]):not(.active):where(:not(.is-dragged-pane)),
    body.has-multi-pane .app #stage .pane:is([data-chrome="window"], [data-chrome="none"]).active:where(:not(.is-dragged-pane)) {
      border: 0 solid transparent;
      border-radius: 0;
      box-shadow: none;
    }
    .app #stage .pane:is([data-chrome="window"], [data-chrome="none"]):not([data-surface]),
    body.has-multi-pane .app #stage .pane:is([data-chrome="window"], [data-chrome="none"]):not([data-surface]):not(.active),
    body.has-multi-pane .app #stage .pane:is([data-chrome="window"], [data-chrome="none"]):not([data-surface]).active {
      background: var(--imp-surface-base);
    }
    .app #stage .pane[data-surface="canvas"],
    body.has-multi-pane .app #stage .pane[data-surface="canvas"]:not(.active),
    body.has-multi-pane .app #stage .pane[data-surface="canvas"].active {
      background: var(--imp-surface-canvas);
    }
    .app #stage .pane[data-surface="low"],
    body.has-multi-pane .app #stage .pane[data-surface="low"]:not(.active),
    body.has-multi-pane .app #stage .pane[data-surface="low"].active {
      background: var(--imp-surface-low);
    }
    .app #stage .pane[data-surface="base"],
    body.has-multi-pane .app #stage .pane[data-surface="base"]:not(.active),
    body.has-multi-pane .app #stage .pane[data-surface="base"].active {
      background: var(--imp-surface-base);
    }
    .app #stage .pane[data-surface="high"],
    body.has-multi-pane .app #stage .pane[data-surface="high"]:not(.active),
    body.has-multi-pane .app #stage .pane[data-surface="high"].active {
      background: var(--imp-surface-high);
    }
    .app #stage .pane:is([data-chrome="window"], [data-chrome="none"]):focus-visible {
      outline: 2px solid var(--imp-focus-ring, var(--accent));
      outline-offset: -2px;
    }
    .app #stage:is([data-window-chrome="window"], [data-window-chrome="none"]) .gutter {
      flex: 0 0 1px;
      background: var(--imp-hairline);
    }
    .app #stage:is([data-window-chrome="window"], [data-window-chrome="none"]) .gutter.horizontal::before {
      inset: 0 -4px;
    }
    .app #stage:is([data-window-chrome="window"], [data-window-chrome="none"]) .gutter.vertical::before {
      inset: -4px 0;
    }
    .app #stage:is([data-window-chrome="window"], [data-window-chrome="none"]) .gutter:not(:hover):not(.dragging):not(:focus-visible)::after {
      opacity: 0;
    }
    .app #stage:is([data-window-chrome="window"], [data-window-chrome="none"]) .gutter:is(:hover, .dragging, :focus-visible) {
      background: var(--accent);
    }
    .app #stage:is([data-window-chrome="window"], [data-window-chrome="none"]) .phone-stack-gutter {
      flex: 0 0 1px;
      height: 1px;
      min-height: 1px;
      background: var(--imp-hairline);
    }
    .app #stage:is([data-window-chrome="window"], [data-window-chrome="none"]) .phone-stack-gutter:not(:hover):not(.dragging):not(:focus-visible)::after {
      opacity: 0;
    }
    .app #stage:is([data-window-chrome="window"], [data-window-chrome="none"]) .phone-stack-gutter:is(:hover, .dragging, :focus-visible) {
      background: var(--accent);
    }
    .imp-shell-overlay-layer {
      display: contents;
    }
    .w-shell-overlay-card {
      background: var(--imp-surface-base, var(--surface));
      border-color: var(--imp-hairline-strong, var(--bd));
      box-shadow: var(--shadow-float);
      overflow: hidden;
    }
    .w-shell-overlay-card.is-pane-popout {
      max-width: min(1080px, 94vw);
      max-height: min(88dvh, 840px);
    }
    .w-shell-overlay-card .w-shell-overlay-body {
      padding: var(--imp-space-3, 12px);
      display: flex;
      flex-direction: column;
      flex: 1 1 auto;
      min-height: 0;
      min-width: 0;
      overflow: auto;
      overscroll-behavior: contain;
    }
    .w-shell-overlay-card .w-shell-overlay-body:has(> .imp-feed-composer),
    .w-shell-overlay-card .w-shell-overlay-body:has(> .imp-message-feed),
    .w-shell-overlay-card .w-shell-overlay-body:has(> [data-widget] > .imp-message-feed),
    .w-shell-overlay-card .w-shell-overlay-body:has(> [data-agent-detail-wrap] > .imp-feed-composer) {
      overflow: hidden;
      padding-bottom: 0;
    }
    .w-shell-overlay-card .w-shell-overlay-body > :only-child {
      flex: 1 1 auto;
      min-height: 0;
    }
    @media (max-width: 768px) {
      .w-shell-overlay-card.is-pane-popout {
        width: 100%;
        max-width: 100vw;
        max-height: min(88dvh, calc(100dvh - var(--imp-space-5, 20px)));
      }
      .imp-popup-backdrop[data-mobile-sheet="1"] .w-shell-overlay-card .imp-popup-hdr imp-button:has([data-action="overlay-toggle-mode"]),
      .imp-popup-backdrop[data-mobile-sheet="1"] .w-shell-overlay-card .imp-popup-hdr [data-action="overlay-toggle-mode"] {
        display: none;
      }
    }
    body[data-viewport-mode="phone"] .app > header {
      padding: 0 1px;
      gap: 0;
    }
    body[data-viewport-mode="phone"] .app > header .w-window-bar,
    body[data-viewport-mode="phone"] .app > header .w-win-tabs-row {
      gap: 0;
    }
    body[data-viewport-mode="phone"] .app > header .w-rollup-slot[data-widget-kind="nav-trail"] {
      max-width: 44px;
    }
    body[data-viewport-mode="phone"] .app > header .w-win-mobile-label {
      padding: 0 2px 0 0;
      margin-right: 0;
      max-width: none;
      font-size: 12px;
      letter-spacing: -0.015em;
    }
    body[data-viewport-mode="phone"] .app > header .w-rollup-slot[data-widget-kind="pet-pill"] {
      margin-right: 4px;
    }
    body[data-viewport-mode="phone"] .app > header .w-rollup-slot[data-widget-kind="pet-pill"] .imp-pet-pill {
      min-width: 36px;
      padding: 0 4px 0 3px;
      gap: 2px;
    }
    body[data-viewport-mode="phone"] .app > header .w-inbox-toggle-btn,
    body[data-viewport-mode="phone"] .app > header .w-friction-toggle-btn {
      width: 40px;
      min-width: 40px;
      padding: 0;
    }
    body[data-viewport-mode="phone"] .app > header .w-inbox-toggle-btn::before,
    body[data-viewport-mode="phone"] .app > header .w-friction-toggle-btn::before {
      inset: 6px 2px;
    }
    body[data-viewport-mode="phone"] .app > header .w-inbox-toggle-btn .w-inbox-badge,
    body[data-viewport-mode="phone"] .app > header .w-friction-toggle-btn .w-inbox-badge {
      right: 1px;
    }
    body[data-viewport-mode="phone"] .app > header:has(.w-inbox-badge:not([hidden])) .w-nav-back,
    body[data-viewport-mode="phone"] .app > header:has(.w-inbox-badge:not([hidden])) .w-omni-btn,
    body[data-viewport-mode="phone"] .app > header:has(.w-inbox-badge:not([hidden])) .hdr-icon-btn {
      width: 36px;
      min-width: 36px;
    }
    body[data-viewport-mode="phone"] .app > header:has(.w-inbox-badge:not([hidden])) .w-mobile-feedback-btn,
    body[data-viewport-mode="phone"] .app > header:has(.w-inbox-badge:not([hidden])) .w-inbox-toggle-btn {
      width: 40px;
      min-width: 40px;
    }
    body[data-viewport-mode="phone"] .app > header:has(.w-inbox-badge:not([hidden])) .w-nav-back::before,
    body[data-viewport-mode="phone"] .app > header:has(.w-inbox-badge:not([hidden])) .w-omni-btn::before,
    body[data-viewport-mode="phone"] .app > header:has(.w-inbox-badge:not([hidden])) .hdr-icon-btn::before {
      inset: 6px 2px;
    }
    body[data-viewport-mode="phone"] .app > header:has(.w-inbox-badge:not([hidden])) .w-mobile-feedback-btn::before,
    body[data-viewport-mode="phone"] .app > header:has(.w-inbox-badge:not([hidden])) .w-inbox-toggle-btn::before {
      inset: 6px 4px;
    }
    @media (max-width: 460px) {
      body[data-viewport-mode="phone"] .app > header:has(.w-inbox-badge:not([hidden])) .w-rollup-slot[data-widget-kind="info-btn"] {
        display: none;
      }
      body[data-viewport-mode="phone"] .app > header:has(.w-inbox-badge:not([hidden])) .w-win-mobile-label {
        font-size: 11.5px;
        padding: 0 1px 0 0;
      }
      body[data-viewport-mode="phone"] .app > header:has(.w-inbox-badge:not([hidden])) .w-nav-back,
      body[data-viewport-mode="phone"] .app > header:has(.w-inbox-badge:not([hidden])) .w-omni-btn,
      body[data-viewport-mode="phone"] .app > header:has(.w-inbox-badge:not([hidden])) .hdr-icon-btn {
        width: 33px;
        min-width: 33px;
      }
      body[data-viewport-mode="phone"] .app > header:has(.w-inbox-badge:not([hidden])) .w-nav-back::before,
      body[data-viewport-mode="phone"] .app > header:has(.w-inbox-badge:not([hidden])) .w-omni-btn::before,
      body[data-viewport-mode="phone"] .app > header:has(.w-inbox-badge:not([hidden])) .hdr-icon-btn::before {
        inset: 6px 1px;
      }
    }
    @media (max-width: 420px) {
      body[data-viewport-mode="phone"] .app > header:has(.w-inbox-badge:not([hidden])) .w-nav-back,
      body[data-viewport-mode="phone"] .app > header:has(.w-inbox-badge:not([hidden])) .w-omni-btn,
      body[data-viewport-mode="phone"] .app > header:has(.w-inbox-badge:not([hidden])) .w-inbox-toggle-btn,
      body[data-viewport-mode="phone"] .app > header:has(.w-inbox-badge:not([hidden])) .hdr-icon-btn {
        width: 30px;
        min-width: 30px;
      }
      body[data-viewport-mode="phone"] .app > header:has(.w-inbox-badge:not([hidden])) .w-mobile-feedback-btn {
        width: 40px;
        min-width: 40px;
      }
      body[data-viewport-mode="phone"] .app > header:has(.w-inbox-badge:not([hidden])) .w-nav-back::before,
      body[data-viewport-mode="phone"] .app > header:has(.w-inbox-badge:not([hidden])) .w-omni-btn::before,
      body[data-viewport-mode="phone"] .app > header:has(.w-inbox-badge:not([hidden])) .w-inbox-toggle-btn::before,
      body[data-viewport-mode="phone"] .app > header:has(.w-inbox-badge:not([hidden])) .hdr-icon-btn::before {
        inset: 6px 1px;
      }
      body[data-viewport-mode="phone"] .app > header:has(.w-inbox-badge:not([hidden])) .w-mobile-feedback-btn::before {
        inset: 6px 4px;
      }
      body[data-viewport-mode="phone"] .app > header .w-rollup-slot[data-widget-kind="nav-trail"] {
        max-width: 40px;
      }
      body[data-viewport-mode="phone"] .app > header .w-win-mobile-label {
        font-size: 11.5px;
        padding: 0 1px 0 0;
      }
      body[data-viewport-mode="phone"] .app > header .w-rollup-slot[data-widget-kind="pet-pill"] .imp-pet-pill {
        min-width: 34px;
        padding: 0 3px 0 2px;
        gap: 1px;
      }
      body[data-viewport-mode="phone"] .app > header:has(.w-inbox-badge:not([hidden])) .w-rollup-slot[data-widget-kind="nav-trail"],
      body[data-viewport-mode="phone"] .app > header:has(.w-inbox-badge:not([hidden])) .w-rollup-slot[data-widget-kind="info-btn"],
      body[data-viewport-mode="phone"] .app > header:has(.w-inbox-badge:not([hidden])) .w-rollup-slot[data-widget-kind="refresh"] {
        display: none;
      }
    }
    @media (prefers-reduced-motion: reduce) {
      .app #stage .pane > .pane-body,
      .app #stage .pane.is-collapsed.is-collapsed-h > .pane-hdr,
      .app #stage .stage.is-stage-activating,
      .app .stage.is-stage-activating {
        transition: none;
      }
    }`;
  document.head.appendChild(css);
}
