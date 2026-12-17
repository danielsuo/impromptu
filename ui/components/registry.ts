import {ImpBadge, ImpStatusDot} from './badge';
import {ImpBanner} from './banner';
import {ImpBoard} from './board';
import {ImpButton} from './button';
import {ImpCard} from './card';
import {ImpComposer} from './composer';
import {ImpConfirmGate} from './confirm_gate';
import {ensureConstructionStyles} from './construction';
import {ImpDetailKV} from './detail_kv';
import {ImpFab} from './fab';
import {ImpFeed} from './feed';
import {ImpFeedComposer} from './feed_composer';
import {ImpField} from './field';
import {ImpFilterBar} from './filter_bar';
import {ImpIcon} from './icon';
import {ImpRow} from './item_row';
import {ImpList} from './list';
import {ImpMenu} from './menu';
import {ImpMessageFeed} from './message_feed';
import {ImpPopup} from './popup';
import {ImpProposalBar} from './proposal_bar';
import {ImpPullToRefresh, ensurePullToRefreshStyles} from './pull_to_refresh';
import {ImpSparkline} from './sparkline';
import {ImpKpiStrip, ImpSection, ImpSkeleton, ImpStateCard} from './state';
import {ImpStreamLog} from './stream_log';
import {ImpTable} from './table';
import {ImpTabs} from './tabs';
import {ImpTimeseriesChart, ensureTimeseriesChartStyles} from './timeseries_chart';
import {ImpToast} from './toast';
import {ImpToolbar} from './toolbar';

export const COMPONENT_CSS = `@layer base {
  [hidden] { display: none !important; }
}
@layer components {
  .imp-spacer { flex: 1; }
  .imp-num { font-variant-numeric: tabular-nums; }
  .imp-icon { display: inline-flex; align-items: center; justify-content: center; flex: 0 0 auto; line-height: 0; }
  .imp-icon-svg { display: block; flex-shrink: 0; }
  .imp-icon-spin { animation: imp-spin 0.9s linear infinite; }
  @keyframes imp-spin { to { transform: rotate(360deg); } }
  @keyframes imp-bug-body-rock {
    0%, 100% { transform: translateY(0) rotate(-1.5deg); }
    50% { transform: translateY(-0.55px) rotate(1.5deg); }
  }
  @keyframes imp-bug-ant-l {
    0%, 100% { transform: rotate(-9deg); }
    50% { transform: rotate(9deg); }
  }
  @keyframes imp-bug-ant-r {
    0%, 100% { transform: rotate(9deg); }
    50% { transform: rotate(-9deg); }
  }
  @keyframes imp-bug-leg-l {
    0%, 100% { transform: rotate(-16deg) translateY(-0.6px); }
    50% { transform: rotate(16deg) translateY(0.6px); }
  }
  @keyframes imp-bug-leg-r {
    0%, 100% { transform: rotate(16deg) translateY(-0.6px); }
    50% { transform: rotate(-16deg) translateY(0.6px); }
  }
  [data-imp-icon-anim="gear-spin"] svg,
  svg[data-imp-icon-anim="gear-spin"] {
    transform-origin: center;
    animation: imp-spin 0.9s linear infinite;
  }
  [data-imp-icon-anim="refresh-spin"] svg,
  svg[data-imp-icon-anim="refresh-spin"] {
    transform-origin: center;
    animation: imp-spin 0.8s linear infinite;
  }
  .w-settings-btn svg {
    transition: transform var(--imp-dur-enter, 200ms) var(--imp-spring-linear, cubic-bezier(0.2, 0.9, 0.3, 1.05));
    transform-origin: center;
  }
  @media (hover: hover) and (pointer: fine) {
    .w-settings-btn:hover:not(:disabled):not([data-imp-icon-anim="gear-spin"]) svg {
      transform: rotate(30deg);
    }
  }
  :is(
    [data-imp-icon-anim="bug-scurry"],
    .w-feedback-btn:focus-visible,
    .w-feedback-btn:active,
    .w-mobile-feedback-btn:focus-visible,
    .w-mobile-feedback-btn:active,
    button.w-fb-fab:focus-visible:not(.dragging),
    button.w-fb-fab.is-pressed:not(.dragging),
    button.w-fb-fab:active:not(.dragging),
    .imp-fb-fab:focus-visible:not(.dragging),
    .imp-fb-fab.is-pressed:not(.dragging),
    .imp-fb-fab:active:not(.dragging)
  ) :is(svg .imp-bug-body, svg path:nth-child(3), svg path:nth-child(4), svg path:nth-child(5)) {
    transform-box: fill-box;
    transform-origin: 50% 50%;
    animation: imp-bug-body-rock 0.44s ease-in-out infinite;
  }
  :is(
    [data-imp-icon-anim="bug-scurry"],
    .w-feedback-btn:focus-visible,
    .w-feedback-btn:active,
    .w-mobile-feedback-btn:focus-visible,
    .w-mobile-feedback-btn:active,
    button.w-fb-fab:focus-visible:not(.dragging),
    button.w-fb-fab.is-pressed:not(.dragging),
    button.w-fb-fab:active:not(.dragging),
    .imp-fb-fab:focus-visible:not(.dragging),
    .imp-fb-fab.is-pressed:not(.dragging),
    .imp-fb-fab:active:not(.dragging)
  ) :is(svg .imp-bug-ant-l, svg path:nth-child(1)) {
    transform-box: fill-box;
    transform-origin: 100% 100%;
    animation: imp-bug-ant-l 0.44s ease-in-out infinite;
  }
  :is(
    [data-imp-icon-anim="bug-scurry"],
    .w-feedback-btn:focus-visible,
    .w-feedback-btn:active,
    .w-mobile-feedback-btn:focus-visible,
    .w-mobile-feedback-btn:active,
    button.w-fb-fab:focus-visible:not(.dragging),
    button.w-fb-fab.is-pressed:not(.dragging),
    button.w-fb-fab:active:not(.dragging),
    .imp-fb-fab:focus-visible:not(.dragging),
    .imp-fb-fab.is-pressed:not(.dragging),
    .imp-fb-fab:active:not(.dragging)
  ) :is(svg .imp-bug-ant-r, svg path:nth-child(2)) {
    transform-box: fill-box;
    transform-origin: 0% 100%;
    animation: imp-bug-ant-r 0.44s ease-in-out infinite;
  }
  :is(
    [data-imp-icon-anim="bug-scurry"],
    .w-feedback-btn:focus-visible,
    .w-feedback-btn:active,
    .w-mobile-feedback-btn:focus-visible,
    .w-mobile-feedback-btn:active,
    button.w-fb-fab:focus-visible:not(.dragging),
    button.w-fb-fab.is-pressed:not(.dragging),
    button.w-fb-fab:active:not(.dragging),
    .imp-fb-fab:focus-visible:not(.dragging),
    .imp-fb-fab.is-pressed:not(.dragging),
    .imp-fb-fab:active:not(.dragging)
  ) :is(svg .imp-bug-leg-l1, svg .imp-bug-leg-l3, svg path:nth-child(6), svg path:nth-child(8)) {
    transform-box: fill-box;
    transform-origin: 100% 50%;
    animation: imp-bug-leg-l 0.42s ease-in-out 0s infinite;
  }
  :is(
    [data-imp-icon-anim="bug-scurry"],
    .w-feedback-btn:focus-visible,
    .w-feedback-btn:active,
    .w-mobile-feedback-btn:focus-visible,
    .w-mobile-feedback-btn:active,
    button.w-fb-fab:focus-visible:not(.dragging),
    button.w-fb-fab.is-pressed:not(.dragging),
    button.w-fb-fab:active:not(.dragging),
    .imp-fb-fab:focus-visible:not(.dragging),
    .imp-fb-fab.is-pressed:not(.dragging),
    .imp-fb-fab:active:not(.dragging)
  ) :is(svg .imp-bug-leg-l2, svg path:nth-child(7)) {
    transform-box: fill-box;
    transform-origin: 100% 50%;
    animation: imp-bug-leg-l 0.42s ease-in-out -0.21s infinite;
  }
  :is(
    [data-imp-icon-anim="bug-scurry"],
    .w-feedback-btn:focus-visible,
    .w-feedback-btn:active,
    .w-mobile-feedback-btn:focus-visible,
    .w-mobile-feedback-btn:active,
    button.w-fb-fab:focus-visible:not(.dragging),
    button.w-fb-fab.is-pressed:not(.dragging),
    button.w-fb-fab:active:not(.dragging),
    .imp-fb-fab:focus-visible:not(.dragging),
    .imp-fb-fab.is-pressed:not(.dragging),
    .imp-fb-fab:active:not(.dragging)
  ) :is(svg .imp-bug-leg-r2, svg path:nth-child(10)) {
    transform-box: fill-box;
    transform-origin: 0% 50%;
    animation: imp-bug-leg-r 0.42s ease-in-out 0s infinite;
  }
  :is(
    [data-imp-icon-anim="bug-scurry"],
    .w-feedback-btn:focus-visible,
    .w-feedback-btn:active,
    .w-mobile-feedback-btn:focus-visible,
    .w-mobile-feedback-btn:active,
    button.w-fb-fab:focus-visible:not(.dragging),
    button.w-fb-fab.is-pressed:not(.dragging),
    button.w-fb-fab:active:not(.dragging),
    .imp-fb-fab:focus-visible:not(.dragging),
    .imp-fb-fab.is-pressed:not(.dragging),
    .imp-fb-fab:active:not(.dragging)
  ) :is(svg .imp-bug-leg-r1, svg .imp-bug-leg-r3, svg path:nth-child(9), svg path:nth-child(11)) {
    transform-box: fill-box;
    transform-origin: 0% 50%;
    animation: imp-bug-leg-r 0.42s ease-in-out -0.21s infinite;
  }
  @media (hover: hover) and (pointer: fine), (pointer: none) {
    :is(.w-feedback-btn, .w-mobile-feedback-btn, button.w-fb-fab:not(.dragging):not(.is-touch), .imp-fb-fab:not(.dragging):not(.is-touch)):hover :is(svg .imp-bug-body, svg path:nth-child(3), svg path:nth-child(4), svg path:nth-child(5)) {
      transform-box: fill-box;
      transform-origin: 50% 50%;
      animation: imp-bug-body-rock 0.44s ease-in-out infinite;
    }
    :is(.w-feedback-btn, .w-mobile-feedback-btn, button.w-fb-fab:not(.dragging):not(.is-touch), .imp-fb-fab:not(.dragging):not(.is-touch)):hover :is(svg .imp-bug-ant-l, svg path:nth-child(1)) {
      transform-box: fill-box;
      transform-origin: 100% 100%;
      animation: imp-bug-ant-l 0.44s ease-in-out infinite;
    }
    :is(.w-feedback-btn, .w-mobile-feedback-btn, button.w-fb-fab:not(.dragging):not(.is-touch), .imp-fb-fab:not(.dragging):not(.is-touch)):hover :is(svg .imp-bug-ant-r, svg path:nth-child(2)) {
      transform-box: fill-box;
      transform-origin: 0% 100%;
      animation: imp-bug-ant-r 0.44s ease-in-out infinite;
    }
    :is(.w-feedback-btn, .w-mobile-feedback-btn, button.w-fb-fab:not(.dragging):not(.is-touch), .imp-fb-fab:not(.dragging):not(.is-touch)):hover :is(svg .imp-bug-leg-l1, svg .imp-bug-leg-l3, svg path:nth-child(6), svg path:nth-child(8)) {
      transform-box: fill-box;
      transform-origin: 100% 50%;
      animation: imp-bug-leg-l 0.42s ease-in-out 0s infinite;
    }
    :is(.w-feedback-btn, .w-mobile-feedback-btn, button.w-fb-fab:not(.dragging):not(.is-touch), .imp-fb-fab:not(.dragging):not(.is-touch)):hover :is(svg .imp-bug-leg-l2, svg path:nth-child(7)) {
      transform-box: fill-box;
      transform-origin: 100% 50%;
      animation: imp-bug-leg-l 0.42s ease-in-out -0.21s infinite;
    }
    :is(.w-feedback-btn, .w-mobile-feedback-btn, button.w-fb-fab:not(.dragging):not(.is-touch), .imp-fb-fab:not(.dragging):not(.is-touch)):hover :is(svg .imp-bug-leg-r2, svg path:nth-child(10)) {
      transform-box: fill-box;
      transform-origin: 0% 50%;
      animation: imp-bug-leg-r 0.42s ease-in-out 0s infinite;
    }
    :is(.w-feedback-btn, .w-mobile-feedback-btn, button.w-fb-fab:not(.dragging):not(.is-touch), .imp-fb-fab:not(.dragging):not(.is-touch)):hover :is(svg .imp-bug-leg-r1, svg .imp-bug-leg-r3, svg path:nth-child(9), svg path:nth-child(11)) {
      transform-box: fill-box;
      transform-origin: 0% 50%;
      animation: imp-bug-leg-r 0.42s ease-in-out -0.21s infinite;
    }
  }
  .imp-sliding-indicator {
    position: absolute;
    left: 0;
    pointer-events: none;
    opacity: 0;
    will-change: transform, opacity;
  }
  .imp-sliding-indicator[data-indicator-mode="underline"] {
    bottom: 0;
    height: 2px;
    width: 1px;
    background: var(--accent);
    transform-origin: 0 50%;
    z-index: 2;
    transition:
      transform var(--imp-dur-enter, 200ms) var(--imp-spring-settled, var(--imp-spring-snappy, cubic-bezier(0.2, 0.9, 0.3, 1.05))),
      opacity var(--imp-dur-fast, 140ms) ease;
  }
  .imp-sliding-indicator[data-indicator-mode="pill"] {
    top: 0;
    border-radius: 7px;
    background: var(--imp-surface-high, var(--soft));
    z-index: 0;
    transition:
      transform var(--imp-dur-enter, 200ms) var(--imp-spring-settled, var(--imp-spring-snappy, cubic-bezier(0.2, 0.9, 0.3, 1.05))),
      width var(--imp-dur-enter, 200ms) var(--imp-spring-settled, var(--imp-spring-snappy, cubic-bezier(0.2, 0.9, 0.3, 1.05))),
      height var(--imp-dur-enter, 200ms) var(--imp-spring-settled, var(--imp-spring-snappy, cubic-bezier(0.2, 0.9, 0.3, 1.05))),
      opacity var(--imp-dur-fast, 140ms) ease;
  }
  .imp-tabs.is-pills .imp-sliding-indicator[data-indicator-mode="pill"] {
    border-radius: 999px;
    background: var(--imp-accent-container, color-mix(in oklch, var(--accent) 16%, var(--surface)));
    box-shadow: inset 0 0 0 1px color-mix(in oklch, var(--accent) 40%, transparent);
  }
  .imp-sliding-indicator.is-ready { opacity: 1; }
  .imp-button-host { display: inline-flex; vertical-align: middle; }
  .imp-btn {
    display: inline-flex; align-items: center; justify-content: center; gap: 5px;
    padding: 5px 10px; min-height: 30px; border-radius: var(--imp-radius-sm, 6px); border: 1px solid transparent;
    background: var(--imp-surface-high, var(--soft)); color: var(--fg); font: inherit; font-size: var(--imp-fs-xs, 12px); font-weight: 500;
    cursor: pointer; line-height: 1.25;
    touch-action: manipulation; -webkit-tap-highlight-color: transparent;
    transition: background-color var(--imp-dur-fast, 150ms) var(--imp-ease-out, cubic-bezier(0.23, 1, 0.32, 1)),
      border-color var(--imp-dur-fast, 150ms) var(--imp-ease-out, cubic-bezier(0.23, 1, 0.32, 1)),
      color var(--imp-dur-fast, 150ms) var(--imp-ease-out, cubic-bezier(0.23, 1, 0.32, 1)),
      transform var(--imp-dur-fast, 140ms) var(--imp-ease-out, cubic-bezier(0.16, 1, 0.3, 1));
  }
  .imp-btn:active:not(:disabled) { transform: scale(0.99); }
  .imp-btn:disabled { opacity: 0.5; cursor: default; }
  .imp-btn-sm { min-height: 26px; padding: 3px 8px; }
  .imp-btn-md { min-height: 32px; padding: 6px 12px; font-size: var(--imp-fs-sm, 13px); }
  .imp-btn-icon { width: 32px; min-width: 32px; height: 32px; min-height: 32px; padding: 0; }
  .imp-btn.is-primary, .imp-btn-filled { background: var(--accent); border-color: transparent; color: var(--accent-fg); }
  .imp-btn-tonal { background: var(--imp-surface-high, var(--soft)); border-color: transparent; color: var(--fg); }
  .imp-btn-tonal[aria-pressed="true"] { background: var(--imp-accent-container); color: var(--imp-on-accent-container); border-color: color-mix(in oklch, var(--accent) 36%, transparent); }
  .imp-btn-outlined { background: transparent; border-color: var(--imp-outline, var(--bd)); color: var(--fg); }
  .imp-btn-ghost { background: transparent; border-color: transparent; color: var(--muted); }
  .imp-btn.is-danger, .imp-btn-danger { background: var(--imp-bad-container); border-color: color-mix(in oklch, var(--bad) 32%, transparent); color: var(--imp-on-bad-container); }
  .imp-card {
    display: flex; flex-direction: column; gap: var(--imp-space-2, 8px);
    padding: 10px; border-radius: var(--imp-radius-lg, 10px);
    border: 1px solid transparent;
    background: var(--imp-surface-low, var(--soft)); color: var(--fg);
  }
  .imp-card.is-low { background: var(--imp-surface-low, var(--soft)); }
  .imp-card.is-base { background: var(--imp-surface-base, var(--surface)); }
  .imp-card.is-high { background: var(--imp-surface-high, var(--soft)); }
  .imp-card.is-interactive { cursor: pointer; touch-action: manipulation; -webkit-tap-highlight-color: transparent; transition: border-color var(--imp-dur-fast, 150ms) var(--imp-ease-out, ease), background-color var(--imp-dur-fast, 150ms) var(--imp-ease-out, ease); }
  .imp-card.is-interactive:active { transform: none; background-color: var(--imp-state-press); }
  .imp-card.is-selected { border-color: var(--imp-ring-active, var(--accent)); background: var(--imp-state-selected, var(--soft)); }
  .imp-card-hdr { display: flex; align-items: flex-start; gap: 8px; }
  .imp-card-head-text { flex: 1; min-width: 0; display: flex; flex-direction: column; gap: 2px; }
  .imp-card-title { font-weight: 600; font-size: var(--imp-fs-sm, 13px); color: var(--fg); }
  .imp-card-subtitle { font-size: var(--imp-fs-xs, 12px); color: var(--muted); }
  .imp-card-actions { display: inline-flex; align-items: center; gap: 6px; flex: 0 0 auto; }
  .imp-card-body { font-size: var(--imp-fs-sm, 13px); color: var(--fg); min-width: 0; }
  .imp-card-footer { padding-top: var(--imp-space-2, 8px); border-top: 1px solid var(--imp-hairline); font-size: var(--imp-fs-xs, 12px); color: var(--muted); }
  .imp-banner {
    display: flex; align-items: flex-start; flex-wrap: wrap; gap: 8px 10px;
    padding: 8px 11px; border-radius: var(--imp-radius-md, 8px);
    border: 1px solid transparent;
    background: var(--imp-info-container); color: var(--imp-on-info-container);
    font-size: var(--imp-fs-xs, 12px); line-height: 1.45;
  }
  .imp-banner.is-ok { background: var(--imp-ok-container); color: var(--imp-on-ok-container); border-color: transparent; }
  .imp-banner.is-warn { background: var(--imp-warn-container); color: var(--imp-on-warn-container); border-color: transparent; }
  .imp-banner.is-bad { background: var(--imp-bad-container); color: var(--imp-on-bad-container); border-color: transparent; }
  .imp-banner-icon { display: inline-flex; align-items: center; padding-top: 1px; flex: 0 0 auto; }
  .imp-banner-body { flex: 1 1 180px; min-width: 0; display: flex; flex-direction: column; gap: 2px; }
  .imp-banner-title { font-weight: 600; }
  .imp-banner-msg { overflow-wrap: anywhere; }
  .imp-banner-action, .imp-banner-dismiss {
    flex: 0 0 auto; min-height: 26px; padding: 3px 8px; border-radius: var(--imp-radius-sm, 6px);
    border: 1px solid currentColor; background: transparent; color: inherit; font: inherit; font-weight: 600; cursor: pointer;
    touch-action: manipulation; -webkit-tap-highlight-color: transparent;
    transition: background-color var(--imp-dur-fast, 150ms) var(--imp-ease-out, cubic-bezier(0.23, 1, 0.32, 1)),
      transform var(--imp-dur-fast, 140ms) var(--imp-ease-out, cubic-bezier(0.16, 1, 0.3, 1));
  }
  .imp-banner-action:active:not(:disabled), .imp-banner-dismiss:active:not(:disabled) { transform: scale(0.99); }
  .imp-banner-dismiss { border-color: transparent; padding: 3px 5px; display: inline-flex; align-items: center; justify-content: center; }
  .imp-menu {
    position: absolute; top: calc(100% + 4px); right: 0; z-index: var(--imp-z-popover, 50);
    min-width: 172px; max-width: min(260px, calc(100vw - 16px)); padding: 4px;
    background: var(--imp-surface-base, var(--surface)); color: var(--fg);
    border: 1px solid var(--bd); border-radius: var(--imp-radius-md, 8px);
    box-shadow: var(--shadow-float); display: none; flex-direction: column; gap: 2px;
    transform-origin: var(--transform-origin, top right);
    opacity: 0; transform: translateY(-4px) scale(0.96); pointer-events: none;
    transition:
      opacity var(--imp-dur-exit, 140ms) var(--imp-ease-emphasized-accel, cubic-bezier(0.3, 0, 0.8, 0.15)),
      transform var(--imp-dur-exit, 140ms) var(--imp-ease-emphasized-accel, cubic-bezier(0.3, 0, 0.8, 0.15)),
      display var(--imp-dur-exit, 140ms) allow-discrete;
  }
  .imp-menu[hidden] { display: none; }
  .imp-menu.is-leaving:not([hidden]) {
    display: flex; pointer-events: none;
  }
  .imp-menu.is-open:not([hidden]) {
    display: flex; opacity: 1; transform: scale(1); pointer-events: auto;
    transition-duration: var(--imp-dur-enter, 200ms);
    transition-timing-function: var(--imp-spring-spatial, cubic-bezier(0.38, 1.21, 0.22, 1));
  }
  .imp-menu-item {
    display: flex; align-items: center; gap: 8px; width: 100%; min-height: 30px;
    padding: 5px 8px; border: 0; border-radius: var(--imp-radius-sm, 6px);
    background: transparent; color: var(--fg); font: inherit; font-size: var(--imp-fs-xs, 12px);
    text-align: left; cursor: pointer; justify-content: flex-start;
    touch-action: manipulation; -webkit-tap-highlight-color: transparent;
    transition: background-color var(--imp-dur-fast, 150ms) var(--imp-ease-out, cubic-bezier(0.23, 1, 0.32, 1));
  }
  .imp-menu-item:active:not(:disabled) { transform: none; background: var(--imp-state-press); }
  .imp-menu-item:disabled { opacity: 0.45; cursor: not-allowed; }
  .imp-menu-item:hover:not(:disabled) { background: var(--imp-state-hover); }
  .imp-menu-item:focus-visible { outline: 2px solid var(--accent); outline-offset: -2px; }
  .imp-menu-item.is-selected { background: var(--imp-state-selected); font-weight: 600; }
  .imp-menu-item.is-danger { color: var(--bad); }
  .imp-menu-item.is-danger:hover:not(:disabled) { background: color-mix(in oklch, var(--bad) 12%, transparent); color: var(--bad); }
  .imp-menu-item-icon { display: inline-flex; align-items: center; flex: 0 0 auto; }
  .imp-menu-item-label { flex: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .imp-toolbar { display: flex; flex-wrap: wrap; align-items: center; gap: 6px; margin-bottom: 6px; font-size: 12px; }
  .imp-toolbar input { font: inherit; font-size: 12px; padding: 4px 8px; border: 1px solid var(--imp-hairline-strong, var(--bd)); border-radius: 6px; background: var(--imp-surface-low, var(--surface)); color: var(--fg); }
  .imp-toolbar select { font: inherit; font-size: 12px; min-height: 28px; max-width: 100%; min-width: 0; }
  .imp-row { position: relative; padding: 6px 9px; border: 1px solid transparent; border-radius: 8px; margin-bottom: 3px; background: var(--imp-surface-low, var(--surface)); font-size: 12px; display: block; transition: background-color var(--imp-dur-fast, 140ms) var(--imp-ease-out, ease), border-color var(--imp-dur-fast, 140ms) var(--imp-ease-out, ease); }
  .imp-row.interactive { cursor: pointer; touch-action: manipulation; -webkit-tap-highlight-color: transparent; }
  .imp-row.interactive:active:not(:has(.imp-row-control:active, .imp-row-control :active)) { transform: none; background-color: var(--imp-state-press); }
  .imp-row.interactive.selected:active:not(:has(.imp-row-control:active, .imp-row-control :active)) { background-color: var(--imp-state-selected, var(--soft)); }
  .imp-row.selected { border-color: var(--imp-ring-active, var(--accent)); background: var(--imp-state-selected, var(--soft)); }
  .imp-row .imp-reveal-on-row { opacity: 0.25; transition: opacity 140ms ease; }
  @media (hover: none), (pointer: coarse) {
    .imp-row .imp-reveal-on-row { opacity: 0.85; }
  }
  .imp-row:hover .imp-reveal-on-row,
  .imp-row:focus-within .imp-reveal-on-row,
  .imp-row.selected .imp-reveal-on-row { opacity: 1; }
  .imp-row-surface { display: block; min-width: 0; }
  .imp-row-top { display: flex; align-items: center; gap: 6px; flex-wrap: wrap; }
  .imp-row-trigger {
    appearance: none; background: transparent; border: 0; padding: 0; margin: 0;
    font: inherit; color: inherit; text-align: left; cursor: pointer;
    touch-action: manipulation; -webkit-tap-highlight-color: transparent;
    display: inline-flex; align-items: center; gap: 6px; min-width: 0;
  }
  .imp-row-trigger:active { transform: none; }
  .imp-row-trigger::after { content: ''; position: absolute; inset: 0; border-radius: inherit; }
  .imp-row-trigger:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; border-radius: 4px; }
  .imp-row-control,
  .imp-row-top [data-node-row-tags],
  .imp-row-top > :not(.imp-row-trigger):has(button, a, input, select),
  .imp-row-top > button:not(.imp-row-trigger),
  .imp-row-top > a,
  .imp-row-top > input,
  .imp-row-top > select,
  .imp-row-extra button,
  .imp-row-extra a,
  .imp-row-extra input,
  .imp-row-extra select { position: relative; z-index: 1; pointer-events: auto; }
  .imp-row.interactive .imp-row-top > imp-badge,
  .imp-row.interactive .imp-row-top > imp-dot,
  .imp-row.interactive .imp-row-sub { pointer-events: none; }
  .imp-row-title { font-size: 12px; word-break: break-word; }
  .imp-row-sub { color: var(--muted); font-size: 11px; margin-top: 2px; word-break: break-word; }
  .imp-dot { width: 8px; height: 8px; border-radius: 50%; display: inline-block; flex: 0 0 auto; background: var(--muted); }
  .imp-dot.working, .imp-dot.in_progress, .imp-dot.active { background: var(--working); }
  .imp-dot.idle, .imp-dot.todo { background: var(--accent); }
  .imp-dot.stale, .imp-dot.blocked, .imp-dot.in_review { background: var(--waiting); }
  .imp-dot.offline, .imp-dot.error, .imp-dot.dead { background: var(--bad); }
  .imp-dot.done { background: var(--muted); }
  .imp-badge { display: inline-flex; align-items: center; white-space: nowrap; padding: 1px 7px; border-radius: 999px; font-size: 11px; font-weight: 500; font-variant-numeric: tabular-nums; border: 1px solid transparent; color: var(--muted); background: var(--imp-surface-high, var(--soft)); }
  .imp-state-pill { font-weight: 600; }
  .imp-state-pill.working, .imp-state-pill.in_progress, .imp-state-pill.active { color: var(--working); background: color-mix(in oklch, var(--working) 12%, var(--imp-surface-base, var(--surface))); border-color: color-mix(in oklch, var(--working) 35%, transparent); }
  .imp-state-pill.idle, .imp-state-pill.todo { color: var(--accent); background: color-mix(in oklch, var(--accent) 11%, var(--imp-surface-base, var(--surface))); border-color: color-mix(in oklch, var(--accent) 35%, transparent); }
  .imp-state-pill.stale, .imp-state-pill.blocked, .imp-state-pill.in_review { color: var(--waiting); background: color-mix(in oklch, var(--waiting) 12%, var(--imp-surface-base, var(--surface))); border-color: color-mix(in oklch, var(--waiting) 35%, transparent); }
  .imp-state-pill.offline, .imp-state-pill.error, .imp-state-pill.dead { color: var(--bad); background: color-mix(in oklch, var(--bad) 12%, var(--imp-surface-base, var(--surface))); border-color: color-mix(in oklch, var(--bad) 35%, transparent); }
  .imp-kv { display: flex; flex-direction: column; gap: 3px; font-size: 12px; margin-bottom: 6px; }
  .imp-kv-row { display: flex; gap: 6px; align-items: baseline; flex-wrap: wrap; }
  .imp-kv-key { color: var(--muted); min-width: 78px; font-weight: 600; }
  .imp-kv-val { word-break: break-word; flex: 1; min-width: 0; }
  .imp-stream { display: flex; flex-direction: column; gap: 4px; font-size: 11px; max-height: 100%; overflow: auto; }
  .imp-stream-line { padding: 3px 6px; border-bottom: 1px solid var(--imp-hairline, var(--bd)); white-space: pre-wrap; word-break: break-word; }
  .imp-empty { color: var(--muted); font-size: 12px; padding: 4px 0; }
  .imp-field { display: flex; flex-direction: column; gap: 4px; min-width: 0; }
  .imp-field-label { font-size: 12px; font-weight: 600; color: var(--fg); }
  .imp-field-req { color: var(--bad); }
  .imp-field-control {
    width: 100%; box-sizing: border-box; min-height: 32px; padding: 6px 8px;
    border: 1px solid var(--imp-hairline-strong, var(--bd)); border-radius: 7px; background: var(--imp-surface-low, var(--surface)); color: var(--fg);
    font: inherit; font-size: 12.5px;
    transition: border-color 140ms ease, box-shadow 140ms ease, background-color 140ms ease;
  }
  select.imp-field-select {
    background-color: var(--imp-surface-high, var(--soft));
    border-color: transparent;
    border-radius: var(--imp-radius-sm, 6px);
    padding: 4px 26px 4px 10px;
  }
  @supports not (appearance: base-select) {
    select.imp-field-select {
      background-image: var(--select-chev);
      background-repeat: no-repeat;
      background-position: right 8px center;
      background-size: 12px 12px;
    }
  }
  .imp-field-textarea { min-height: 68px; resize: vertical; }
  .imp-field-control::placeholder, .imp-composer-input::placeholder, .imp-cmp-emoji-search::placeholder { color: color-mix(in oklch, var(--fg) 66%, var(--surface)); opacity: 1; }
  .imp-field-control:focus-visible { outline: none; border-color: var(--accent); box-shadow: 0 0 0 2px color-mix(in srgb, var(--accent) 26%, transparent); }
  .imp-field.has-error .imp-field-control { border-color: var(--bad); }
  .imp-field-check-row { display: inline-flex; align-items: center; gap: 8px; min-height: 28px; }
  .imp-field-checkbox { width: 16px; height: 16px; margin: 0; accent-color: var(--accent); }
  .imp-field-hint { font-size: 11px; color: var(--muted); }
  .imp-field-err { font-size: 11px; color: var(--bad); font-weight: 500; }
  .imp-tabs { display: flex; align-items: center; justify-content: space-between; gap: 8px; flex-wrap: wrap; min-width: 0; }
  .imp-tablist { position: relative; display: inline-flex; align-items: center; gap: 4px; flex-wrap: wrap; min-width: 0; }
  .imp-tab {
    position: relative; z-index: 1;
    display: inline-flex; align-items: center; gap: 5px; padding: 5px 10px;
    border-radius: 7px; border: 1px solid transparent; background: transparent;
    color: var(--muted); font: inherit; font-size: 12px; font-weight: 600; cursor: pointer;
    white-space: nowrap; flex-shrink: 0;
    touch-action: manipulation; -webkit-tap-highlight-color: transparent;
    transition: transform var(--imp-dur-fast, 140ms) var(--imp-ease-out, cubic-bezier(0.16, 1, 0.3, 1)), background-color 140ms ease, color 140ms ease, border-color 140ms ease;
  }
  .imp-tab:active:not(:disabled) { transform: scale(0.99); }
  .imp-tab.is-active { background: var(--imp-surface-high, var(--soft)); color: var(--fg); border-color: transparent; }
  .imp-tabs.is-pills .imp-tab { border-radius: 999px; border-color: transparent; background: var(--imp-surface-high, var(--soft)); }
  .imp-tabs.is-pills .imp-tab.is-active { background: var(--imp-accent-container, color-mix(in oklch, var(--accent) 16%, var(--surface))); color: var(--imp-on-accent-container, var(--fg)); border-color: color-mix(in oklch, var(--accent) 40%, transparent); }
  .imp-tabs.is-pills .imp-tablist[data-indicator-ready="1"] > .imp-tab.is-active { background: transparent; border-color: transparent; }
  .imp-tab-badge { font-size: 11px; font-variant-numeric: tabular-nums; padding: 0 5px; border-radius: 999px; background: var(--imp-surface-base, var(--surface)); border: 1px solid transparent; color: var(--muted); }
  .imp-tabs-actions { display: inline-flex; align-items: center; gap: 4px; flex-shrink: 0; }
  .imp-chip {
    display: inline-flex; align-items: center; gap: 4px; padding: 2px 10px; min-height: 24px;
    font-size: 11px; font-weight: 600; border-radius: 999px;
    border: 1px solid transparent; background: var(--imp-surface-high, var(--soft)); color: var(--muted); cursor: pointer;
    touch-action: manipulation; -webkit-tap-highlight-color: transparent;
    transition: transform var(--imp-dur-fast, 140ms) var(--imp-ease-out, cubic-bezier(0.16, 1, 0.3, 1)), background-color 140ms ease, color 140ms ease, border-color 140ms ease;
  }
  .imp-chip:active:not(:disabled) { transform: scale(0.99); }
  .imp-chip.active, .imp-chip[aria-pressed="true"] { background: var(--imp-accent-container, color-mix(in oklch, var(--accent) 16%, var(--surface))); color: var(--imp-on-accent-container, var(--fg)); border-color: color-mix(in oklch, var(--accent) 40%, transparent); }
  .imp-section { display: block; border-top: 1px solid var(--imp-hairline, var(--bd)); padding: 8px 0; }
  .imp-section:first-child { border-top: none; padding-top: 2px; }
  .imp-section-hdr { display: flex; align-items: center; gap: 6px; min-height: 28px; }
  .imp-section-toggle {
    display: inline-flex; align-items: center; gap: 5px; padding: 2px 0; border: 0;
    background: transparent; color: var(--fg); font: inherit; font-size: 12px; font-weight: 700; cursor: pointer;
    touch-action: manipulation; -webkit-tap-highlight-color: transparent;
    transition: transform var(--imp-dur-fast, 140ms) var(--imp-ease-out, cubic-bezier(0.16, 1, 0.3, 1));
  }
  .imp-section-toggle:active:not(:disabled) { transform: scale(0.99); }
  .imp-section-title { font-size: 12px; font-weight: 700; }
  .imp-section-chev { transition: transform 160ms var(--imp-ease-out, cubic-bezier(0.23, 1, 0.32, 1)); }
  .imp-section.is-collapsed .imp-section-chev { transform: rotate(-90deg); }
  .imp-section-actions { display: inline-flex; align-items: center; gap: 4px; }
  .imp-section-body { padding-top: 6px; }
  .imp-kpi-strip { display: grid; grid-template-columns: repeat(auto-fit, minmax(112px, 1fr)); gap: 5px; }
  .imp-kpi-item {
    display: flex; flex-direction: column; gap: 2px; padding: 6px 9px; text-align: left;
    border: 1px solid transparent; border-radius: 8px; background: var(--imp-surface-low, var(--soft)); color: var(--fg);
  }
  .imp-kpi-item.interactive { cursor: pointer; touch-action: manipulation; -webkit-tap-highlight-color: transparent; transition: background-color var(--imp-dur-fast, 140ms) var(--imp-ease-out, ease); }
  .imp-kpi-item.interactive:active:not(:disabled) { transform: none; background-color: var(--imp-state-press); }
  .imp-kpi-label { font-size: 11px; font-weight: 600; text-transform: uppercase; letter-spacing: 0.03em; color: var(--muted); }
  .imp-kpi-val { font-size: 18px; font-weight: 700; line-height: 1.2; font-variant-numeric: tabular-nums; }
  .imp-kpi-item.is-ok .imp-kpi-val { color: var(--working); }
  .imp-kpi-item.is-warn .imp-kpi-val { color: var(--waiting); }
  .imp-kpi-item.is-bad .imp-kpi-val { color: var(--bad); }
  .imp-kpi-item.is-accent .imp-kpi-val { color: var(--accent); }
  .imp-kpi-delta { font-size: 11px; color: var(--muted); }
  .imp-state-card {
    display: flex; align-items: center; gap: 10px; padding: 9px 12px;
    border: 1px solid transparent; border-radius: 8px; background: var(--imp-surface-low, var(--soft)); color: var(--fg);
  }
  .imp-state-card.is-error { border-color: transparent; background: var(--imp-bad-container, color-mix(in oklch, var(--bad) 12%, var(--imp-surface-base, var(--surface)))); }
  .imp-state-icon { flex-shrink: 0; color: var(--muted); display: inline-flex; }
  .imp-state-card.is-error .imp-state-icon { color: var(--bad); }
  .imp-state-body { flex: 1 1 auto; min-width: 0; }
  .imp-state-title { font-size: 12.5px; font-weight: 600; }
  .imp-state-msg { font-size: 11.5px; color: var(--muted); margin-top: 2px; }
  .imp-state-action { flex-shrink: 0; }
  @keyframes imp-spin { to { transform: rotate(360deg); } }
  .imp-state-icon svg.is-spin { animation: imp-spin 1s linear infinite; }
  @keyframes imp-skel-pulse { 0%, 100% { opacity: 0.55; } 50% { opacity: 1; } }
  .imp-skeleton { display: flex; flex-direction: column; gap: 6px; padding: 4px 0; }
  .imp-skel-line, .imp-skel-block {
    border-radius: 6px; background: color-mix(in srgb, var(--muted) 16%, var(--soft));
    animation: imp-skel-pulse 1.4s ease-in-out infinite;
  }
  .imp-skel-line { height: 12px; width: 100%; }
  .imp-skel-line.is-short { width: 62%; }
  .imp-skel-kv-row { display: flex; gap: 8px; align-items: center; }
  .imp-skel-line.is-key { width: 78px; flex-shrink: 0; }
  .imp-skel-line.is-val { flex: 1; }
  .imp-skel-block.is-chart { height: 110px; width: 100%; }
  .imp-composer { position: relative; display: flex; gap: 6px; align-items: flex-end; margin: 6px 0; }
  .imp-composer-input { flex: 1; min-width: 0; min-height: 30px; max-height: 140px; resize: none; padding: 5px 8px; border: 1px solid var(--bd); border-radius: 6px; background: var(--surface); color: var(--fg); font: inherit; font-size: 12px; line-height: 1.35; }
  .imp-composer-input:focus { outline: 1px solid var(--accent); border-color: var(--accent); }
  .imp-composer-btn { padding: 5px 10px; border-radius: 6px; border: 1px solid var(--accent); background: var(--accent); color: var(--accent-fg); font: inherit; font-size: 12px; font-weight: 600; cursor: pointer; display: inline-flex; align-items: center; gap: 5px; touch-action: manipulation; -webkit-tap-highlight-color: transparent; transition: transform var(--imp-dur-fast, 140ms) var(--imp-ease-out, cubic-bezier(0.16, 1, 0.3, 1)), filter 140ms ease; }
  .imp-composer-btn:active:not(:disabled) { transform: scale(0.99); }
  .imp-composer-btn:disabled { opacity: 0.5; cursor: default; }
  .imp-composer.is-rich { flex-direction: column; align-items: stretch; gap: 0; border: 1px solid var(--imp-hairline-strong, var(--bd)); border-radius: 12px; background: var(--imp-surface-low, var(--surface)); margin: 0; overflow: visible; transition: border-color 140ms ease, box-shadow 140ms ease, background-color 140ms ease; }
  .imp-composer.is-rich:focus-within { border-color: var(--imp-ring-active, var(--accent)); box-shadow: 0 0 0 2px color-mix(in oklch, var(--accent) 18%, transparent); background: var(--imp-surface-base, var(--surface)); }
  .imp-composer.is-rich.is-dragover { border-color: var(--accent); background: color-mix(in oklch, var(--accent) 7%, var(--imp-surface-base, var(--surface))); }
  .imp-composer.is-rich .imp-composer-input { flex: 1; min-width: 0; border: none; border-radius: 0; background: transparent; min-height: 28px; max-height: 180px; padding: 4px 6px; }
  .imp-composer.is-rich .imp-composer-input:focus { outline: none; }
  .imp-composer-editor { min-height: 28px; max-height: 180px; overflow-y: auto; white-space: pre-wrap; word-break: break-word; line-height: 1.42; }
  .imp-composer-editor:empty::before { content: attr(data-placeholder); color: color-mix(in oklch, var(--fg) 66%, var(--surface)); pointer-events: none; }
  .imp-composer-editor strong { font-weight: 700; }
  .imp-composer-editor em { font-style: italic; }
  .imp-composer-editor del { text-decoration: line-through; opacity: 0.85; }
  .imp-composer-editor u { text-decoration: underline; }
  .imp-composer-editor code { font-family: ui-monospace, monospace; font-size: 0.92em; padding: 1px 4px; border-radius: 4px; background: var(--imp-surface-high, var(--soft)); border: 1px solid transparent; }
  .imp-composer-editor pre { margin: 4px 0; padding: 7px 9px; border-radius: 7px; background: var(--imp-surface-high, var(--soft)); border: 1px solid transparent; overflow-x: auto; }
  .imp-composer-editor pre code { padding: 0; border: none; background: transparent; font-size: 12px; display: block; }
  .imp-composer-editor blockquote { margin: 3px 0; padding: 2px 0 2px 10px; border-left: 3px solid var(--accent); color: var(--muted); }
  .imp-composer-editor ul, .imp-composer-editor ol { margin: 3px 0; padding-left: 20px; }
  .imp-composer-editor a { color: var(--accent); text-decoration: underline; }
  .imp-cmp-fmt-bar { display: flex; flex-wrap: wrap; align-items: center; gap: 2px; padding: 4px 8px; border-bottom: 1px solid var(--imp-hairline, var(--bd)); background: transparent; border-radius: 9px 9px 0 0; }
  .imp-cmp-fmt-btn { min-width: 28px; height: 28px; padding: 0 6px; border: 1px solid transparent; border-radius: 6px; background: transparent; color: var(--fg); font-size: 12px; line-height: 1; cursor: pointer; display: inline-flex; align-items: center; justify-content: center; transition: transform 90ms var(--imp-ease-out, cubic-bezier(0.23, 1, 0.32, 1)), background-color 140ms ease; }
  .imp-cmp-fmt-btn:hover { background: var(--imp-state-hover, var(--surface)); border-color: transparent; }
  .imp-cmp-fmt-bold { font-weight: 800; }
  .imp-cmp-fmt-italic { font-style: italic; font-family: Georgia, serif; }
  .imp-cmp-fmt-underline { text-decoration: underline; }
  .imp-cmp-fmt-strike { text-decoration: line-through; }
  .imp-cmp-fmt-code, .imp-cmp-fmt-codeblock { font-family: ui-monospace, monospace; font-size: 11px; }
  .imp-cmp-sep { width: 1px; height: 14px; background: var(--imp-hairline-strong, var(--bd)); margin: 0 3px; }
  .imp-cmp-attach-bar { display: flex; flex-wrap: wrap; gap: 6px; padding: 6px 10px 4px; border-top: 1px dashed var(--imp-hairline-strong, var(--bd)); }
  .imp-cmp-attach-chip { display: inline-flex; align-items: center; gap: 6px; padding: 3px 6px; border-radius: 7px; border: 1px solid transparent; background: var(--imp-surface-high, var(--soft)); font-size: 11px; max-width: 220px; }
  .imp-cmp-attach-thumb { width: 28px; height: 28px; object-fit: cover; border-radius: 4px; flex-shrink: 0; outline: 1px solid color-mix(in srgb, var(--fg) 12%, transparent); outline-offset: -1px; }
  .imp-cmp-attach-kind { font-size: 11px; font-weight: 700; padding: 2px 4px; border-radius: 4px; background: var(--imp-surface-base, var(--surface)); border: 1px solid transparent; color: var(--muted); }
  .imp-cmp-attach-name { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; font-weight: 500; }
  .imp-cmp-attach-size { color: var(--muted); font-size: 11px; font-variant-numeric: tabular-nums; flex-shrink: 0; }
  .imp-cmp-attach-rm { border: none; background: transparent; color: var(--muted); cursor: pointer; font-size: 14px; line-height: 1; padding: 0 2px; }
  .imp-cmp-attach-rm:hover { color: var(--bad); }
  .imp-cmp-main-row { display: flex; align-items: flex-end; gap: 4px; padding: 4px 6px; min-width: 0; }
  .imp-cmp-row-end { display: inline-flex; align-items: center; gap: 4px; flex-shrink: 0; }
  .imp-cmp-actions { display: flex; align-items: center; gap: 6px; padding: 2px 8px 6px 6px; }
  .imp-cmp-tools-pop {
    position: absolute; left: 0; bottom: calc(100% + 6px); z-index: 46; padding: 4px;
    background: var(--imp-surface-base, var(--surface)); border: 1px solid var(--imp-hairline-strong, var(--bd)); border-radius: 10px; box-shadow: var(--shadow-float, 0 10px 28px rgba(0, 0, 0, 0.22));
    display: inline-flex; align-items: center; gap: 2px;
    transform-origin: var(--transform-origin, bottom left);
    transition: opacity 160ms var(--imp-ease-out, cubic-bezier(0.23, 1, 0.32, 1)), transform 160ms var(--imp-ease-out, cubic-bezier(0.23, 1, 0.32, 1));
  }
  .imp-cmp-tool-btn { min-width: 28px; width: 28px; height: 28px; padding: 0; border: 1px solid transparent; border-radius: 8px; background: transparent; color: var(--muted); font-size: 13px; font-weight: 600; cursor: pointer; display: inline-flex; align-items: center; justify-content: center; touch-action: manipulation; -webkit-tap-highlight-color: transparent; transition: transform var(--imp-dur-fast, 140ms) var(--imp-ease-out, cubic-bezier(0.16, 1, 0.3, 1)), background-color 140ms ease, color 140ms ease, border-color 140ms ease; }
  .imp-cmp-tool-btn:active:not(:disabled) { transform: scale(0.99); }
  .imp-cmp-tool-btn.active, .imp-cmp-more-btn.is-open { background: color-mix(in oklch, var(--accent) 14%, var(--imp-surface-base, var(--surface))); color: var(--accent); border-color: transparent; }
  .imp-cmp-more-btn svg { transition: transform 160ms var(--imp-ease-out, cubic-bezier(0.23, 1, 0.32, 1)); }
  .imp-cmp-more-btn.is-open svg { transform: rotate(45deg); }
  .imp-cmp-tool-btn.is-recording { color: var(--bad); border-color: var(--bad); }
  .imp-cmp-tool-btn:disabled { opacity: 0.4; cursor: default; }
  .imp-cmp-send-group { display: inline-flex; align-items: stretch; gap: 0; border-radius: 8px; overflow: hidden; border: none; transition: opacity 140ms ease; }
  .imp-composer.is-rich .imp-composer-btn { border: none; border-radius: 0; margin: 0; padding: 0 11px; min-height: 28px; font-weight: 600; transition: background-color 140ms ease, color 140ms ease, transform var(--imp-dur-fast, 140ms) var(--imp-ease-out, cubic-bezier(0.16, 1, 0.3, 1)); }
  .imp-composer.is-rich .imp-composer-btn.is-icon-only { width: 28px; min-width: 28px; height: 28px; min-height: 28px; padding: 0; justify-content: center; }
  .imp-composer.is-rich .imp-cmp-send-caret { border: none; border-radius: 0; margin: 0; border-left: 1px solid color-mix(in oklch, var(--accent-fg) 24%, transparent); background: var(--accent); color: var(--accent-fg); padding: 0 6px; min-height: 28px; cursor: pointer; display: inline-flex; align-items: center; justify-content: center; touch-action: manipulation; -webkit-tap-highlight-color: transparent; transition: transform var(--imp-dur-fast, 140ms) var(--imp-ease-out, cubic-bezier(0.16, 1, 0.3, 1)), filter 140ms ease, background-color 140ms ease, color 140ms ease; }
  .imp-composer.is-rich .imp-cmp-send-group.is-empty .imp-composer-btn,
  .imp-composer.is-rich .imp-cmp-send-group.is-empty .imp-cmp-send-caret { background: var(--imp-surface-high, var(--soft)); color: var(--muted); }
  .imp-composer.is-rich .imp-cmp-send-group.is-empty .imp-cmp-send-caret { border-left-color: var(--imp-hairline-strong, var(--bd)); }
  .imp-cmp-send-caret:active:not(:disabled) { transform: scale(0.99); }
  .imp-cmp-send-caret:focus-visible, .imp-cmp-send-opt:focus-visible { outline: 2px solid var(--accent); outline-offset: -2px; }
  .imp-cmp-ac-popup { position: absolute; left: 0; right: 0; bottom: calc(100% + 6px); z-index: 45; max-height: 220px; overflow: auto; overscroll-behavior: contain; background: var(--imp-surface-base, var(--surface)); border: 1px solid var(--imp-hairline-strong, var(--bd)); border-radius: 9px; box-shadow: var(--shadow-float, 0 10px 28px rgba(0, 0, 0, 0.22)); padding: 4px; display: flex; flex-direction: column; gap: 2px; transition: none !important; animation: none !important; }
  .imp-cmp-ac-hdr { font-size: 11px; font-weight: 700; text-transform: uppercase; letter-spacing: 0.04em; color: var(--muted); padding: 3px 8px; }
  .imp-cmp-ac-item { display: flex; align-items: center; gap: 6px; width: 100%; text-align: left; padding: 5px 8px; border: none; border-radius: 6px; background: transparent; color: var(--fg); font-size: 12px; cursor: pointer; }
  .imp-cmp-ac-item:hover, .imp-cmp-ac-item.is-selected { background: color-mix(in srgb, var(--accent) 14%, transparent); }
  .imp-cmp-ac-item:active:not(:disabled) { transform: none; background: var(--imp-state-press); }
  .imp-cmp-ac-label { font-family: ui-monospace, monospace; font-weight: 600; }
  .imp-cmp-ac-badge { font-size: 11px; font-variant-numeric: tabular-nums; padding: 0 5px; border-radius: 999px; border: 1px solid transparent; color: var(--muted); background: var(--imp-surface-high, var(--soft)); }
  .imp-cmp-ac-detail { margin-left: auto; font-size: 11px; color: var(--muted); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .imp-cmp-emoji-pop {
    position: absolute; left: 8px; bottom: calc(100% + 6px); z-index: 46; width: min(312px, 94vw);
    background: var(--imp-surface-base, var(--surface)); border: 1px solid var(--imp-hairline-strong, var(--bd)); border-radius: 10px; box-shadow: var(--shadow-float, 0 10px 28px rgba(0, 0, 0, 0.24));
    display: flex; flex-direction: column; overflow: hidden;
    transform-origin: var(--transform-origin, bottom left);
    transition: opacity 160ms var(--imp-ease-out, cubic-bezier(0.23, 1, 0.32, 1)), transform 160ms var(--imp-ease-out, cubic-bezier(0.23, 1, 0.32, 1));
  }
  .imp-cmp-emoji-search-wrap { padding: 7px 7px 5px; border-bottom: 1px solid var(--imp-hairline, var(--bd)); background: var(--imp-surface-base, var(--surface)); }
  .imp-cmp-emoji-search { width: 100%; box-sizing: border-box; padding: 5px 8px; border-radius: 6px; border: 1px solid transparent; background: var(--imp-surface-high, var(--soft)); color: var(--fg); font: inherit; font-size: 12px; outline: none; }
  .imp-cmp-emoji-search:focus { border-color: var(--accent); }
  .imp-cmp-emoji-tabs { display: flex; align-items: center; gap: 2px; padding: 4px 6px; border-bottom: 1px solid var(--imp-hairline, var(--bd)); background: var(--imp-surface-low, var(--soft)); overflow-x: auto; }
  .imp-cmp-emoji-tab { flex: 1 0 auto; min-width: 26px; height: 24px; border: 1px solid transparent; border-radius: 5px; background: transparent; font-size: 14px; line-height: 1; cursor: pointer; display: inline-flex; align-items: center; justify-content: center; }
  .imp-cmp-emoji-tab:hover { background: var(--imp-surface-base, var(--surface)); }
  .imp-cmp-emoji-tab.active { background: var(--imp-surface-base, var(--surface)); border-color: var(--imp-ring-active, var(--accent)); }
  .imp-cmp-emoji-body { max-height: 230px; overflow-y: auto; overscroll-behavior: contain; padding: 6px; display: flex; flex-direction: column; gap: 8px; }
  .imp-cmp-emoji-sec-hdr { font-size: 11px; font-weight: 700; text-transform: uppercase; letter-spacing: 0.04em; color: var(--muted); padding: 2px 4px 4px; }
  .imp-cmp-emoji-grid { display: grid; grid-template-columns: repeat(8, 1fr); gap: 2px; }
  .imp-cmp-emoji-btn { height: 30px; border: 1px solid transparent; border-radius: 6px; background: transparent; font-size: 17px; line-height: 1; cursor: pointer; display: inline-flex; align-items: center; justify-content: center; }
  .imp-cmp-emoji-btn:hover, .imp-cmp-emoji-btn.is-selected { background: color-mix(in srgb, var(--accent) 14%, var(--soft)); border-color: color-mix(in srgb, var(--accent) 45%, transparent); }
  .imp-cmp-emoji-empty { padding: 18px 8px; text-align: center; font-size: 12px; color: var(--muted); }
  .imp-cmp-send-menu {
    position: absolute; top: auto; right: 0; bottom: calc(100% + 6px); z-index: var(--imp-z-popover, 60); min-width: 210px; padding: 4px;
    background: var(--imp-surface-base, var(--surface)); border: 1px solid var(--imp-hairline-strong, var(--bd)); border-radius: 9px; box-shadow: var(--shadow-float, 0 10px 28px rgba(0, 0, 0, 0.22));
    flex-direction: column; gap: 2px;
    transform-origin: var(--transform-origin, bottom right);
    transition: opacity 160ms var(--imp-ease-out, cubic-bezier(0.23, 1, 0.32, 1)), transform 160ms var(--imp-ease-out, cubic-bezier(0.23, 1, 0.32, 1));
  }
  .imp-cmp-send-opt { display: flex; align-items: center; justify-content: space-between; gap: 10px; padding: 6px 8px; border: none; border-radius: 6px; background: transparent; color: var(--fg); font-size: 12px; cursor: pointer; text-align: left; }
  .imp-cmp-send-opt:hover { background: var(--imp-state-hover, var(--soft)); }
  .imp-cmp-send-opt:active:not(:disabled) { transform: none; background: var(--imp-state-press); }
  .imp-cmp-send-kbd { font-size: 11px; color: var(--muted); font-family: ui-monospace, monospace; }
  .imp-composer .hidden { display: none !important; }
  .imp-fab { width: 42px; height: 42px; border-radius: 50%; border: 1px solid var(--accent); background: var(--accent); color: var(--accent-fg); font-size: 22px; line-height: 1; font-weight: 600; box-shadow: var(--shadow-float, 0 6px 18px rgba(0, 0, 0, 0.25)); cursor: pointer; display: inline-flex; align-items: center; justify-content: center; touch-action: manipulation; -webkit-tap-highlight-color: transparent; transition: transform var(--imp-dur-fast, 140ms) var(--imp-ease-out, cubic-bezier(0.16, 1, 0.3, 1)), filter 140ms ease; }
  .imp-fab:active:not(:disabled) { transform: scale(0.99); }
  .imp-popup-backdrop {
    position: fixed; inset: 0; z-index: var(--imp-popup-z, var(--imp-z-modal, 60)); overscroll-behavior: contain;
    background: var(--imp-scrim); display: none; align-items: center; justify-content: center;
    padding: max(16px, env(safe-area-inset-top, 0px)) max(16px, env(safe-area-inset-right, 0px)) max(16px, var(--imp-bottom-chrome-h, env(safe-area-inset-bottom, 0px))) max(16px, env(safe-area-inset-left, 0px));
    opacity: 0; pointer-events: none;
    transition:
      opacity var(--imp-dur-exit, 140ms) var(--imp-ease-emphasized-accel, cubic-bezier(0.3, 0, 0.8, 0.15)),
      display var(--imp-dur-exit, 140ms) allow-discrete;
  }
  .imp-popup-backdrop[popover] {
    margin: 0; border: 0; width: auto; height: auto; max-width: none; max-height: none; overflow: visible;
  }
  .imp-popup-backdrop.is-leaving:not([hidden]) {
    display: flex; pointer-events: none;
    will-change: opacity;
  }
  .imp-popup-backdrop:is(.is-open, .is-leaving) > .imp-popup-card {
    will-change: transform, opacity;
  }
  .imp-popup-backdrop.is-open {
    display: flex; opacity: 1; pointer-events: auto;
    transition-duration: var(--imp-dur-enter, 200ms);
    transition-timing-function: var(--imp-ease-emphasized-decel, cubic-bezier(0.05, 0.7, 0.1, 1));
  }
  .imp-popup-card {
    width: var(--imp-popup-width, var(--imp-popup-default-w, min(520px, 100%)));
    height: var(--imp-popup-height, auto);
    max-width: 100%; max-height: 82dvh; min-width: 0; display: flex; flex-direction: column;
    background: var(--imp-surface-base, var(--surface)); color: var(--fg); border: 1px solid var(--imp-hairline-strong, var(--bd)); border-radius: var(--imp-radius-xl, 12px);
    box-shadow: var(--shadow-float); overflow: hidden; box-sizing: border-box;
    transform-origin: var(--transform-origin, center);
    opacity: 0; transform: translateY(8px) scale(0.96);
    transition:
      opacity var(--imp-dur-exit, 140ms) var(--imp-ease-emphasized-accel, cubic-bezier(0.3, 0, 0.8, 0.15)),
      transform var(--imp-dur-exit, 140ms) var(--imp-ease-emphasized-accel, cubic-bezier(0.3, 0, 0.8, 0.15));
  }
  .imp-popup-backdrop.is-open > .imp-popup-card,
  .imp-popup-backdrop.is-open .imp-popup-card {
    opacity: 1; transform: none;
    transition-duration: var(--imp-dur-enter, 200ms);
    transition-timing-function: var(--imp-spring-spatial, cubic-bezier(0.38, 1.21, 0.22, 1));
  }
  .imp-popup-backdrop.is-drawer {
    top: var(--imp-drawer-top, 0px);
    padding: 0; align-items: stretch; justify-content: flex-end;
    background: color-mix(in oklch, var(--imp-scrim) 58%, transparent);
    transition-property: display;
    transition-duration: 0s;
  }
  .imp-popup-backdrop.is-drawer:is(.is-open, .is-leaving:not([hidden])) {
    opacity: 1;
  }
  .imp-popup-backdrop.is-drawer[data-side="left"] {
    justify-content: flex-start;
  }
  .imp-popup-backdrop.is-drawer > .imp-popup-card {
    width: var(--imp-popup-width, var(--imp-popup-default-w, min(540px, 94vw)));
    height: var(--imp-popup-height, 100%);
    max-width: 100vw; max-height: calc(100dvh - var(--imp-drawer-top, 0px));
    background: var(--imp-surface-base, var(--surface));
    border-radius: 0; border-top: 0; border-bottom: 0; border-right: 0;
    border-left: 1px solid var(--imp-hairline-strong, var(--bd));
    padding-top: env(safe-area-inset-top, 0px);
    padding-bottom: var(--imp-bottom-chrome-h, env(safe-area-inset-bottom, 0px));
    contain: layout style;
    opacity: 1;
    transform: translate3d(100%, 0, 0);
    transition-property: transform;
  }
  .imp-popup-backdrop.is-drawer[data-side="left"] > .imp-popup-card {
    border-left: 0; border-right: 1px solid var(--imp-hairline-strong, var(--bd));
    transform: translate3d(-100%, 0, 0);
  }
  .imp-popup-backdrop.is-drawer > .imp-popup-card:has(.imp-feed-composer-dock) {
    padding-bottom: 0;
  }
  .imp-popup-backdrop.is-drawer.is-open > .imp-popup-card {
    transform: none;
    transition-timing-function: var(--imp-ease-drawer, cubic-bezier(0.22, 1, 0.36, 1));
  }
  .imp-popup-sheet-handle {
    display: none; align-items: center; justify-content: center; flex: 0 0 auto;
    min-height: 24px; padding: 8px 0 4px; cursor: grab;
    touch-action: none; user-select: none; -webkit-user-select: none;
  }
  .imp-popup-sheet-handle:active { cursor: grabbing; }
  .imp-popup-sheet-pill {
    width: 36px; height: 4px; border-radius: var(--imp-radius-pill, 999px);
    background: color-mix(in oklab, var(--muted) 48%, transparent);
    transition: background-color var(--imp-dur-fast, 140ms) var(--imp-ease-out, ease);
  }
  .imp-popup-sheet-handle:hover > .imp-popup-sheet-pill,
  .imp-popup-card[data-sheet-dragging="1"] > .imp-popup-sheet-handle > .imp-popup-sheet-pill {
    background: color-mix(in oklab, var(--fg) 52%, transparent);
  }
  .imp-popup-backdrop.is-sheet {
    padding: max(12px, env(safe-area-inset-top, 0px)) env(safe-area-inset-right, 0px) 0 env(safe-area-inset-left, 0px);
    align-items: flex-end; justify-content: stretch;
  }
  .imp-popup-backdrop.is-sheet > .imp-popup-card {
    width: 100%; max-width: 100vw;
    height: var(--imp-popup-height, auto);
    max-height: min(90dvh, calc(100dvh - max(20px, env(safe-area-inset-top, 0px))));
    border-radius: var(--imp-radius-xl, 14px) var(--imp-radius-xl, 14px) 0 0;
    border-left: 0; border-right: 0; border-bottom: 0;
    border-top: 1px solid var(--imp-hairline-strong, var(--bd));
    padding-top: 0;
    padding-bottom: var(--imp-bottom-chrome-h, env(safe-area-inset-bottom, 0px));
    contain: layout style;
    transform: translate3d(0, 36px, 0);
  }
  .imp-popup-backdrop.is-sheet > .imp-popup-card:has(.imp-feed-composer:not(.is-composer-top) > .imp-feed-composer-dock, .w-conv-composer-wrap, .w-am-composer-wrap) {
    padding-bottom: 0;
  }
  .imp-popup-backdrop.is-sheet.is-open > .imp-popup-card {
    transform: none;
    transition-timing-function: var(--imp-ease-drawer, cubic-bezier(0.22, 1, 0.36, 1));
  }
  .imp-popup-backdrop.is-sheet > .imp-popup-card > .imp-popup-sheet-handle {
    display: flex;
  }
  .imp-popup-card[data-sheet-dragging="1"],
  .imp-popup-backdrop.is-open > .imp-popup-card[data-sheet-dragging="1"] {
    transition: none;
  }
  @media (max-width: 768px) {
    .imp-popup-backdrop.is-drawer > .imp-popup-card,
    .imp-popup-backdrop.is-drawer[data-side="left"] > .imp-popup-card {
      width: 100vw; border-left: 0; border-right: 0;
    }
    .imp-popup-backdrop[data-mobile-sheet="1"] {
      padding: max(12px, env(safe-area-inset-top, 0px)) env(safe-area-inset-right, 0px) 0 env(safe-area-inset-left, 0px);
      align-items: flex-end; justify-content: stretch;
      background: var(--imp-scrim);
    }
    .imp-popup-backdrop[data-mobile-sheet="1"] > .imp-popup-card,
    .imp-popup-backdrop.is-drawer[data-mobile-sheet="1"] > .imp-popup-card,
    .imp-popup-backdrop.is-drawer[data-mobile-sheet="1"][data-side="left"] > .imp-popup-card {
      width: 100%; max-width: 100vw;
      height: min(88dvh, calc(100% - max(12px, env(safe-area-inset-top, 0px))));
      max-height: min(90dvh, calc(100% - max(12px, env(safe-area-inset-top, 0px))));
      border-radius: var(--imp-radius-xl, 14px) var(--imp-radius-xl, 14px) 0 0;
      border-left: 0; border-right: 0; border-bottom: 0;
      border-top: 1px solid var(--imp-hairline-strong, var(--bd));
      padding-top: 0;
      padding-bottom: var(--imp-bottom-chrome-h, env(safe-area-inset-bottom, 0px));
      transform: translate3d(0, 36px, 0);
    }
    .imp-popup-backdrop[data-mobile-sheet="1"] > .imp-popup-card:has(.imp-feed-composer:not(.is-composer-top) > .imp-feed-composer-dock, .w-conv-composer-wrap, .w-am-composer-wrap) {
      padding-bottom: 0;
    }
    .imp-popup-backdrop[data-mobile-sheet="1"].is-open > .imp-popup-card {
      transform: none;
      transition-timing-function: var(--imp-ease-drawer, cubic-bezier(0.22, 1, 0.36, 1));
    }
    .imp-popup-backdrop[data-mobile-sheet="1"] > .imp-popup-card > .imp-popup-sheet-handle {
      display: flex;
    }
    .imp-popup-backdrop[data-mobile-sheet="1"].is-open > .imp-popup-card[data-sheet-dragging="1"] {
      transition: none;
    }
  }
  .imp-popup-backdrop.is-danger .imp-popup-card { border-top: 4px solid var(--bad); }
  .imp-popup-hdr { display: flex; align-items: center; gap: 8px; padding: 8px 12px; background: var(--imp-surface-low, var(--soft)); border-bottom: 1px solid var(--imp-hairline, var(--bd)); font-weight: 600; flex: 0 0 auto; min-width: 0; }
  .imp-popup-title { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .imp-popup-hdr :is(button, .imp-btn, imp-button, .imp-button-host) { flex: 0 0 auto; white-space: nowrap; }
  .imp-popup-close { padding: 3px 6px; min-width: 28px; min-height: 28px; flex: 0 0 auto; }
  .imp-popup-body { padding: 12px; overflow: auto; overscroll-behavior: contain; display: flex; flex-direction: column; gap: 8px; flex: 1 1 auto; min-height: 0; min-width: 0; }
  .imp-popup-body:has(> .imp-feed-composer),
  .imp-popup-body:has(> .imp-message-feed),
  .imp-popup-body:has(> [data-widget] > .imp-message-feed),
  .imp-popup-body:has(> [data-agent-detail-wrap] > .imp-feed-composer) {
    overflow: hidden;
    padding-bottom: 0;
  }
  .imp-popup-backdrop.is-flush-body > .imp-popup-card > .imp-popup-body {
    padding: 0; gap: 0; overflow: hidden;
  }
  .imp-toast-stack { position: fixed; left: 16px; bottom: var(--vv-toast-bottom, calc(16px + env(safe-area-inset-bottom, 0px))); z-index: var(--imp-z-toast, 80); display: flex; flex-direction: column; gap: 6px; pointer-events: none; }
  .imp-toast-stack[popover] {
    margin: 0; border: 0; padding: 0; background: transparent; color: inherit;
    width: auto; height: auto; max-width: min(360px, calc(100vw - 32px));
    inset: auto auto var(--vv-toast-bottom, calc(16px + env(safe-area-inset-bottom, 0px))) 16px; overflow: visible;
  }
  .imp-toast {
    pointer-events: auto; padding: 8px 12px; border-radius: 9px; background-color: var(--imp-surface-base, var(--surface)); color: var(--fg);
    border: 1px solid var(--imp-hairline-strong, var(--bd)); box-shadow: var(--shadow-float, 0 8px 24px rgba(0, 0, 0, 0.2)); font-size: 12px; cursor: pointer;
    touch-action: manipulation; -webkit-tap-highlight-color: transparent;
    opacity: 1; transform: translateY(0) scale(1);
    transition:
      opacity var(--imp-dur-enter, 200ms) var(--imp-ease-emphasized-decel, cubic-bezier(0.05, 0.7, 0.1, 1)),
      transform var(--imp-dur-enter, 200ms) var(--imp-spring-spatial, cubic-bezier(0.38, 1.21, 0.22, 1)),
      background-color var(--imp-dur-enter, 200ms) var(--imp-ease-out, cubic-bezier(0.23, 1, 0.32, 1)),
      border-color var(--imp-dur-enter, 200ms) var(--imp-ease-out, cubic-bezier(0.23, 1, 0.32, 1)),
      color var(--imp-dur-enter, 200ms) var(--imp-ease-out, cubic-bezier(0.23, 1, 0.32, 1));
  }
  .imp-toast[data-fb-morphed="1"] {
    @starting-style {
      opacity: 1;
      transform: translateY(0) scale(1);
      background-color: var(--imp-surface-base, var(--surface));
      border-color: var(--imp-hairline-strong, var(--bd));
      color: var(--fg);
    }
  }
  .imp-toast.is-leaving {
    opacity: 0; transform: translateY(12px) scale(0.96); pointer-events: none;
    transition-duration: var(--imp-dur-exit, 140ms);
    transition-timing-function: var(--imp-ease-emphasized-accel, cubic-bezier(0.3, 0, 0.8, 0.15));
  }
  .imp-toast.ok,
  .tmux-toast.imp-toast.ok {
    border-color: color-mix(in oklch, var(--ok, var(--working)) 74%, transparent);
    background-color: var(--imp-ok-container, color-mix(in oklch, var(--ok) 22%, var(--surface)));
    color: var(--imp-on-ok-container, var(--fg));
    font-weight: 500;
  }
  .imp-toast.warn,
  .tmux-toast.imp-toast.warn {
    border-color: color-mix(in oklch, var(--warn, var(--waiting)) 65%, transparent);
  }
  .imp-toast.err,
  .tmux-toast.imp-toast.err {
    border-color: color-mix(in oklch, var(--bad) 74%, transparent);
    background-color: var(--imp-bad-container, color-mix(in oklch, var(--bad) 22%, var(--surface)));
    color: var(--imp-on-bad-container, var(--fg));
    font-weight: 500;
  }
  @media (hover: hover) and (pointer: fine) {
    .imp-row.interactive:hover, .imp-card.is-interactive:hover { background: var(--imp-surface-high, var(--soft)); }
    .imp-kpi-item.interactive:hover { background: var(--imp-surface-high, var(--soft)); }
    .imp-btn:hover:not(:disabled) { background: color-mix(in oklch, var(--fg) 6%, var(--imp-surface-high, var(--soft))); }
    .imp-btn.is-primary:hover:not(:disabled), .imp-btn-filled:hover:not(:disabled) { filter: brightness(1.06); background: var(--accent); }
    .imp-btn-ghost:hover:not(:disabled) { background: var(--imp-state-hover); color: var(--fg); }
    .imp-menu-item:hover:not(:disabled) { background: var(--imp-state-hover); }
    .imp-menu-item.is-danger:hover:not(:disabled) { background: var(--imp-bad-container); color: var(--bad); }
    .imp-cmp-tool-btn:hover:not(:disabled) { background: var(--imp-state-hover, var(--soft)); color: var(--fg); }
    .imp-cmp-send-caret:hover { filter: brightness(1.08); }
    .imp-fab:hover { filter: brightness(1.08); }
    .imp-tab:hover:not(:disabled) { color: var(--fg); background: var(--imp-state-hover, var(--soft)); }
    .imp-chip:hover:not(:disabled) { background: color-mix(in oklch, var(--fg) 6%, var(--imp-surface-high, var(--soft))); color: var(--fg); }
  }
  @media (max-width: 960px), (pointer: coarse) {
    .imp-tablist { flex-wrap: nowrap; overflow-x: auto; max-width: 100%; scrollbar-width: none; }
    .imp-tablist::-webkit-scrollbar { display: none; }
  }
  @media (max-width: 768px) {
    .imp-composer-input, input.imp-field-control, textarea.imp-field-control { font-size: 16px; }
    select.imp-field-select { font-size: 12px; }
  }
  @media (max-width: 768px), (pointer: coarse) {
    .imp-cmp-send-caret, .imp-cmp-send-menu { display: none !important; }
    .imp-cmp-send-group { border-radius: 8px; overflow: visible; }
    .imp-cmp-main-row { padding: 4px 6px; gap: 4px; }
    .imp-composer.is-rich .imp-composer-input,
    .imp-composer-editor {
      min-height: 32px;
      line-height: 22px;
      padding: 5px 4px;
    }
    .imp-cmp-tools-pop { gap: 4px; padding: 4px 6px; }
    .imp-cmp-actions { padding: 2px 8px 6px 6px; gap: 6px; }
    .imp-cmp-fmt-btn, .imp-tab, .imp-chip, .imp-field-control,
    .imp-btn, .imp-menu-item, .imp-popup-close, .imp-banner-action, .imp-banner-dismiss {
      min-height: 44px; min-width: 44px;
    }
    .imp-cmp-tool-btn {
      position: relative;
      min-width: 32px;
      width: 32px;
      height: 32px;
      min-height: 32px;
      padding: 0;
    }
    .imp-cmp-tool-btn::after { content: ''; position: absolute; inset: -6px -4px; }
    .imp-composer.is-rich .imp-composer-btn { min-height: 32px; padding: 0 12px; border-radius: 8px; font-size: 13px; }
    .imp-composer.is-rich .imp-composer-btn.is-icon-only {
      position: relative;
      width: 32px;
      min-width: 32px;
      height: 32px;
      min-height: 32px;
      padding: 0;
      border-radius: 8px;
      justify-content: center;
    }
    .imp-composer.is-rich .imp-composer-btn.is-icon-only::after { content: ''; position: absolute; inset: -6px; }
    .imp-row.interactive .imp-row-trigger, .imp-section-toggle { min-height: 44px; }
  }
  @media (prefers-reduced-motion: reduce) {
    .imp-btn, .imp-row, .imp-card, .imp-menu, .imp-field-control, .imp-tab, .imp-chip, .imp-section-toggle, .imp-section-chev,
    .imp-kpi-item.interactive, .imp-composer-btn, .imp-cmp-fmt-btn, .imp-cmp-tool-btn, .imp-cmp-more-btn svg, .imp-cmp-tools-pop,
    .imp-cmp-send-caret, .imp-cmp-emoji-pop, .imp-cmp-send-menu, .imp-fab,
    .imp-popup-backdrop, .imp-popup-card, .imp-toast, .imp-sliding-indicator, .w-settings-btn svg {
      transition: none !important;
      animation: none !important;
    }
    .imp-skel-line, .imp-skel-block, .imp-state-icon svg.is-spin, .imp-icon-spin,
    [data-imp-icon-anim] svg, [data-imp-icon-anim] svg *, svg[data-imp-icon-anim],
    .w-feedback-btn svg *, .w-mobile-feedback-btn svg *, button.w-fb-fab svg *, .imp-fb-fab svg * {
      animation: none !important;
      transform: none !important;
    }
  }
  .imp-list { display: flex; flex-direction: column; gap: var(--imp-space-1, 4px); min-width: 0; }
  .imp-list.imp-list-gap-none { gap: 0; }
  .imp-list.imp-list-gap-sm { gap: var(--imp-space-1, 4px); }
  .imp-list.imp-list-gap-md { gap: var(--imp-space-2, 8px); }
  .imp-list-item { min-width: 0; }
  .imp-feed { display: flex; flex-direction: column; gap: 0; min-width: 0; min-height: 0; overflow: auto; overflow-anchor: none; }
  .imp-feed-item {
    position: relative;
    display: flex; flex-direction: column; gap: 2px; min-width: 0; flex-shrink: 0;
    padding: 6px 8px;
    border-bottom: 1px solid color-mix(in oklab, var(--imp-hairline, var(--bd)) 70%, transparent);
    content-visibility: auto;
    contain-intrinsic-size: auto var(--imp-feed-item-intrinsic-size, 64px);
    transition: background-color var(--imp-dur-fast, 140ms) var(--imp-ease-out, ease), box-shadow var(--imp-dur-fast, 140ms) var(--imp-ease-out, ease);
  }
  .imp-feed-item.is-grouped {
    --imp-feed-item-intrinsic-size: 36px;
    padding-top: 2px; padding-left: 31px;
  }
  .imp-feed-item.is-grouped > .imp-feed-actions { top: 1px; }
  .imp-feed[data-virtualize="0"] > .imp-feed-item,
  .imp-feed-item[data-cv-hold="1"],
  .imp-feed-item:focus-within { content-visibility: visible; }
  /* Match the containment implied by content-visibility: auto so releasing a
     cv-hold or blurring does not toggle the layout/paint containment boundary
     (which triggers a full-pane Blink layout-shift and transient h-scrollbar). */
  .imp-feed:not([data-virtualize="0"]) > .imp-feed-item[data-cv-hold="1"],
  .imp-feed:not([data-virtualize="0"]) > .imp-feed-item:focus-within { contain: layout style paint; }
  .imp-feed[data-virtualize="0"] > .imp-feed-item { contain-intrinsic-size: none; }
  .imp-feed-item.has-next-grouped { border-bottom-color: transparent; padding-bottom: 2px; }
  .imp-feed-item.is-interactive { cursor: pointer; }
  @media (hover: hover) and (pointer: fine) {
    .imp-feed-item.is-interactive:hover,
    .imp-feed-item:hover { background: var(--imp-state-hover, var(--soft)); }
  }
  .imp-feed-item.is-unread:not(.is-selected) { background: color-mix(in oklch, var(--accent) 4%, transparent); }
  .imp-feed-item.is-unread .imp-feed-author,
  .imp-feed-item.is-unread .imp-feed-title { font-weight: 700; }
  .imp-feed-item.is-mentioned:not(.is-selected) {
    background: color-mix(in oklch, var(--accent) 7%, transparent);
    box-shadow: inset 2px 0 0 var(--accent);
  }
  .imp-feed-item.is-selected {
    border-bottom-color: transparent;
    background: var(--imp-state-selected, var(--imp-accent-container, var(--soft)));
    box-shadow: inset 2px 0 0 var(--accent);
  }
  .imp-feed-item.is-optimistic { opacity: 0.72; border: 1px dashed var(--imp-hairline-strong, var(--bd)); }
  .imp-feed-unread-dot {
    width: 6px; height: 6px; border-radius: 999px; background: var(--accent);
    flex-shrink: 0; display: inline-block;
  }
  .imp-feed-compact-meta {
    display: flex; align-items: center; gap: 5px; min-height: 14px;
  }
  .imp-feed-gutter-time {
    font-size: var(--imp-fs-2xs, 10px); color: var(--muted);
    font-family: ui-monospace, monospace; font-variant-numeric: tabular-nums;
    opacity: 0; transition: opacity var(--imp-dur-fast, 140ms) ease;
  }
  .imp-feed-item.is-grouped:hover .imp-feed-gutter-time,
  .imp-feed-item.is-grouped:focus-within .imp-feed-gutter-time { opacity: 1; }
  .imp-feed-hdr { display: flex; align-items: center; gap: 5px; flex-wrap: wrap; min-width: 0; min-height: 18px; }
  .imp-feed-title { font-size: 13px; font-weight: 600; color: var(--fg); line-height: 1.3; margin-top: 1px; }
  .imp-feed-attachments { margin-top: 4px; min-width: 0; }
  .imp-feed-actions {
    position: absolute; top: 4px; right: 6px; z-index: 2;
    display: inline-flex; align-items: center; gap: 2px; padding: 2px;
    border-radius: var(--imp-radius-sm, 6px);
    border: 1px solid var(--imp-hairline-strong, var(--bd));
    background: var(--imp-surface-base, var(--surface));
    box-shadow: 0 2px 8px color-mix(in oklch, var(--fg) 10%, transparent);
    opacity: 0; pointer-events: none;
    transition: opacity var(--imp-dur-fast, 140ms) ease;
  }
  .imp-feed-item:hover > .imp-feed-actions,
  .imp-feed-item:focus-within > .imp-feed-actions { opacity: 1; pointer-events: auto; }
  @media (pointer: coarse), (hover: none) {
    .imp-feed-actions { position: static; align-self: flex-end; opacity: 1; pointer-events: auto; box-shadow: none; }
    .imp-feed-gutter-time { opacity: 0.72; }
  }
  .imp-feed-action-btn {
    display: inline-flex; align-items: center; gap: 4px;
    padding: 3px 6px; min-height: 24px; border: 0; border-radius: 5px;
    background: transparent; color: var(--muted); font: inherit;
    font-size: var(--imp-fs-2xs, 11px); font-weight: 600; cursor: pointer;
    touch-action: manipulation;
  }
  .imp-feed-action-btn:hover { background: var(--imp-state-hover, var(--soft)); color: var(--fg); }
  .imp-feed-action-btn.is-accent { color: var(--accent); }
  .imp-feed-action-btn.is-danger { color: var(--bad); }
  .imp-feed-action-btn.is-danger:hover { background: var(--imp-bad-container, var(--soft)); }
  .imp-feed-reply-btn {
    display: inline-flex; align-items: center; gap: 5px;
    padding: 2px 8px; min-height: 24px; border-radius: 999px;
    border: 1px solid var(--imp-hairline, var(--bd));
    background: var(--imp-surface-low, var(--soft)); color: var(--fg);
    font: inherit; font-size: var(--imp-fs-xs, 11.5px); font-weight: 600;
    cursor: pointer; touch-action: manipulation;
  }
  .imp-feed-reply-btn:hover { border-color: var(--accent); color: var(--accent); }
  .imp-feed-reply-btn.has-unread {
    border-color: color-mix(in oklch, var(--accent) 42%, transparent);
    background: var(--imp-accent-container, color-mix(in oklch, var(--accent) 14%, var(--surface)));
    color: var(--imp-on-accent-container, var(--accent));
  }
  .imp-feed-reply-btn.is-empty { color: var(--muted); font-weight: 500; }
  .imp-feed-reply-count { font-variant-numeric: tabular-nums; }
  .imp-feed-reply-meta { color: var(--muted); font-weight: 500; font-variant-numeric: tabular-nums; }
  .imp-feed-reply-btn.has-unread .imp-feed-reply-meta { color: inherit; opacity: 0.85; }
  .imp-feed-reply-preview {
    min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap;
    font-size: var(--imp-fs-xs, 11.5px); color: var(--muted);
  }
  .imp-feed-divider {
    display: flex; align-items: center; gap: 8px; padding: 6px 8px; flex-shrink: 0;
    color: var(--accent); font-size: var(--imp-fs-2xs, 10.5px); font-weight: 700;
    letter-spacing: 0.03em; text-transform: uppercase; user-select: none;
  }
  .imp-feed-divider::before,
  .imp-feed-divider::after {
    content: ''; flex: 1 1 auto; height: 1px;
    background: color-mix(in oklch, var(--accent) 42%, transparent);
  }
  .imp-feed-divider-label { flex: 0 0 auto; }
  .imp-feed-avatar {
    width: 18px; height: 18px; border-radius: 999px;
    display: inline-flex; align-items: center; justify-content: center;
    font-size: 9px; font-weight: 700; letter-spacing: -0.02em; flex-shrink: 0; user-select: none;
  }
  .imp-feed-avatar.is-human {
    background: var(--imp-accent-container, color-mix(in oklch, var(--accent) 14%, var(--surface)));
    color: var(--imp-on-accent-container, var(--accent));
  }
  .imp-feed-avatar.is-agent { background: var(--imp-surface-high, var(--soft)); color: var(--fg); }
  .imp-feed-author {
    font-weight: 700; font-size: 12px; color: var(--fg); line-height: 1.2; min-height: 0;
    background: transparent; border: 0; padding: 0; font-family: inherit;
  }
  .imp-feed-author.is-interactive { color: var(--accent); cursor: pointer; }
  .imp-feed-author.is-interactive:hover { text-decoration: underline; }
  .imp-feed-role {
    font-size: 10px; font-weight: 600; padding: 0 5px; border-radius: 999px;
    background: var(--imp-surface-high, var(--soft)); color: var(--muted);
    text-transform: lowercase; line-height: 15px; flex-shrink: 0;
  }
  .imp-feed-time {
    font-size: var(--imp-fs-xs, 11px); color: var(--muted);
    font-family: ui-monospace, monospace; font-variant-numeric: tabular-nums;
    line-height: 1.2; flex-shrink: 0;
  }
  .imp-feed-chips { display: inline-flex; align-items: center; gap: 4px; flex-wrap: wrap; min-width: 0; }
  .imp-feed-chip {
    display: inline-flex; align-items: center; font-size: 10px; line-height: 15px;
    padding: 0 6px; border-radius: 999px; border: 0;
    background: var(--imp-surface-high, var(--soft)); color: var(--muted);
    font-family: ui-monospace, monospace; white-space: nowrap;
  }
  .imp-feed-chip.is-accent {
    background: var(--imp-accent-container, color-mix(in oklch, var(--accent) 14%, var(--surface)));
    color: var(--imp-on-accent-container, var(--accent));
  }
  .imp-feed-chip.is-ok {
    background: color-mix(in oklch, var(--working) 12%, var(--imp-surface-base, var(--surface)));
    color: var(--working);
  }
  .imp-feed-chip.is-warn {
    background: color-mix(in oklch, var(--waiting) 12%, var(--imp-surface-base, var(--surface)));
    color: var(--waiting);
  }
  .imp-feed-chip.is-bad {
    background: color-mix(in oklch, var(--bad) 12%, var(--imp-surface-base, var(--surface)));
    color: var(--bad);
  }
  .imp-feed-chip.is-interactive { cursor: pointer; }
  .imp-feed-chip.is-interactive:hover { filter: brightness(1.06); text-decoration: underline; }
  .imp-feed-trailing { margin-left: auto; display: inline-flex; align-items: center; gap: 4px; flex-shrink: 0; }
  .imp-feed-body {
    font-size: 13px; line-height: 1.38; overflow-wrap: anywhere; color: var(--fg);
    display: flex; flex-direction: column; gap: 2px;
  }
  .imp-feed-p { white-space: pre-wrap; margin: 0; }
  .imp-feed-foot { display: flex; align-items: center; gap: 6px; flex-wrap: wrap; margin-top: 2px; min-width: 0; }
  .imp-feed-composer {
    display: flex;
    flex-direction: column;
    flex: 1 1 auto;
    min-width: 0;
    min-height: 0;
    height: 100%;
    gap: 4px;
    overflow: visible;
  }
  .imp-feed-composer-hdr { flex: 0 0 auto; min-width: 0; }
  .imp-feed-composer-body {
    flex: 1 1 auto;
    min-width: 0;
    min-height: 0;
    display: flex;
    flex-direction: column;
    overflow-y: auto;
    overscroll-behavior: contain;
  }
  .imp-feed-composer-body > .imp-feed { flex: 1 1 auto; min-height: 0; }
  .imp-feed-composer-banner { flex: 0 0 auto; min-width: 0; }
  .imp-feed-composer-banner:empty,
  .imp-feed-composer-banner:has(> .hidden) { display: none; }
  .imp-feed-composer-dock {
    flex: 0 0 auto;
    min-width: 0;
    border-top: none;
    padding: 3px 0 var(--imp-composer-dock-bottom, max(12px, calc(var(--imp-bottom-chrome-h, env(safe-area-inset-bottom, 0px)) + 8px)));
  }
  .imp-feed-composer.is-composer-top > .imp-feed-composer-dock {
    padding: 3px 0 6px;
    border-bottom: 1px solid var(--imp-hairline, var(--bd));
  }
  .imp-feed-composer-dock .imp-composer { margin: 0; }
  .imp-feed-composer .hidden { display: none; }
  .pane-body:has(> .imp-feed-composer),
  .pane-body:has(> .imp-message-feed),
  .pane-body:has(> [data-widget] > .imp-message-feed),
  .pane-body:has(> [data-agent-detail-wrap] > .imp-feed-composer) {
    display: flex;
    flex-direction: column;
    overflow: hidden;
    padding-bottom: 0;
  }
  .imp-message-feed {
    display: flex; flex-direction: column; flex: 1 1 auto;
    min-width: 0; min-height: 0; height: 100%; overflow: hidden;
  }
  .imp-mf-shell-body { overflow: hidden; }
  .imp-mf-viewport {
    position: relative; flex: 1 1 auto; min-width: 0; min-height: 0;
    display: flex; flex-direction: column; overflow: hidden;
  }
  .imp-mf-viewport::before {
    content: ''; position: absolute; top: 0; left: 0; right: 0; height: 1px; z-index: 4;
    background: var(--imp-hairline-strong, var(--bd)); opacity: 0; pointer-events: none;
    transition: opacity var(--imp-dur-fast, 140ms) ease;
  }
  .imp-mf-viewport[data-scrolled="1"]::before { opacity: 1; }
  .imp-mf-ptr { flex: 1 1 auto; min-height: 0; }
  .imp-mf-scroller {
    display: flex; flex-direction: column; flex: 1 1 auto; min-height: 0;
    overflow-y: auto; overscroll-behavior-y: contain; overflow-anchor: none;
    scroll-padding-top: 4px;
  }
  .imp-mf-feed { overflow: visible; flex: 1 0 auto; }
  .imp-mf-feed:empty { display: none; flex: 0 0 auto; }
  .imp-mf-history-wrap {
    display: flex; justify-content: center; padding: 6px 8px 4px; flex: 0 0 auto;
  }
  .imp-mf-history-wrap.hidden { display: none; }
  .imp-mf-history-status {
    align-self: center; font-size: var(--imp-fs-xs, 11.5px); color: var(--muted);
    padding: 4px 10px; border-radius: 999px; border: 1px solid transparent;
    background: var(--imp-surface-low, var(--soft)); font-family: inherit;
    flex-shrink: 0; user-select: none;
  }
  .imp-mf-history-status.is-loading {
    color: var(--accent); background: var(--imp-accent-container, var(--soft));
  }
  .imp-mf-history-status.is-interactive { cursor: pointer; font-weight: 600; }
  .imp-mf-history-status.is-interactive:hover {
    border-color: var(--accent); color: var(--accent);
  }
  .imp-mf-leading, .imp-mf-trailing { flex: 0 0 auto; min-width: 0; }
  .imp-mf-leading.hidden, .imp-mf-trailing.hidden { display: none; }
  .imp-mf-jump-latest {
    position: absolute; left: 50%; bottom: 10px; z-index: 8;
    transform: translateX(-50%);
    display: inline-flex; align-items: center; gap: 5px;
    padding: 6px 11px; min-height: 30px; border-radius: 999px;
    border: 1px solid var(--imp-hairline-strong, var(--bd));
    background: var(--imp-surface-base, var(--surface)); color: var(--fg);
    font: inherit; font-size: 12px; font-weight: 600; cursor: pointer;
    box-shadow: 0 3px 10px color-mix(in srgb, var(--fg) 14%, transparent);
    transition: opacity 0.14s ease, transform 0.14s ease, border-color 0.14s ease;
    touch-action: manipulation;
  }
  .imp-mf-jump-latest > * { pointer-events: none; }
  .imp-mf-jump-latest:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }
  .imp-mf-jump-latest.has-unseen {
    border-color: var(--accent); background: var(--accent); color: var(--accent-fg);
  }
  .imp-mf-jump-latest.hidden { display: none; }
  @media (hover: hover) and (pointer: fine) {
    .imp-mf-jump-latest:hover { border-color: var(--accent); color: var(--accent); }
    .imp-mf-jump-latest.has-unseen:hover { color: var(--accent-fg); filter: brightness(1.06); }
  }
  @media (max-width: 768px) {
    .imp-mf-jump-latest { bottom: 8px; min-height: 34px; padding: 6px 12px; }
  }
  @media (prefers-reduced-motion: reduce) {
    .imp-mf-jump-latest, .imp-mf-viewport::before, .imp-feed-item, .imp-feed-actions, .imp-feed-gutter-time { transition: none; }
  }
  .imp-md-body {
    display: flex; flex-direction: column; gap: 4px; min-width: 0;
    font-size: 13px; line-height: 1.44; color: var(--fg); overflow-wrap: anywhere;
  }
  .imp-md-p { white-space: pre-wrap; margin: 0; }
  .imp-md-heading { font-weight: 700; color: var(--fg); line-height: 1.3; margin-top: 2px; }
  .imp-md-heading.is-h1 { font-size: 15px; }
  .imp-md-heading.is-h2 { font-size: 14px; }
  .imp-md-heading.is-h3, .imp-md-heading.is-h4 { font-size: 13px; }
  .imp-md-hr { border: 0; border-top: 1px solid var(--imp-hairline-strong, var(--bd)); margin: 4px 0; }
  .imp-md-quote {
    margin: 2px 0; padding: 2px 0 2px 10px; white-space: pre-wrap;
    border-left: 3px solid var(--accent); color: var(--muted);
  }
  .imp-md-list { margin: 2px 0; padding-left: 20px; display: flex; flex-direction: column; gap: 2px; }
  .imp-md-code {
    font-family: ui-monospace, monospace; font-size: 0.9em;
    padding: 1px 3px; border-radius: 4px;
    background: var(--imp-surface-high, var(--soft)); color: var(--fg);
  }
  .imp-md-codeblock-wrap {
    display: flex; flex-direction: column; min-width: 0; margin: 2px 0;
    border: 1px solid var(--imp-hairline-strong, var(--bd));
    border-radius: var(--imp-radius-md, 8px);
    background: var(--imp-surface-low, var(--soft)); overflow: hidden;
  }
  .imp-md-codeblock-hdr {
    display: flex; align-items: center; justify-content: space-between; gap: 8px;
    padding: 4px 8px; border-bottom: 1px solid var(--imp-hairline, var(--bd));
    background: var(--imp-surface-high, var(--soft));
  }
  .imp-md-codeblock-lang {
    font-family: ui-monospace, monospace; font-size: var(--imp-fs-2xs, 10.5px);
    color: var(--muted); text-transform: lowercase;
  }
  .imp-md-code-copy {
    display: inline-flex; align-items: center; gap: 4px;
    padding: 2px 7px; border-radius: 5px; border: 1px solid transparent;
    background: transparent; color: var(--muted); font: inherit;
    font-size: var(--imp-fs-2xs, 11px); font-weight: 600; cursor: pointer;
    touch-action: manipulation;
  }
  .imp-md-code-copy:hover {
    background: var(--imp-surface-base, var(--surface)); color: var(--fg);
    border-color: var(--imp-hairline, var(--bd));
  }
  .imp-md-code-copy[data-copied="1"] { color: var(--working); }
  .imp-md-codeblock {
    margin: 0; padding: 8px 10px; overflow-x: auto;
    font-family: ui-monospace, monospace; font-size: 12px; line-height: 1.42; color: var(--fg);
  }
  .imp-md-codeblock code { font-family: inherit; font-size: inherit; }
  .imp-md-tok.is-kw { color: color-mix(in oklab, var(--imp-chart-4, var(--accent)) 82%, var(--fg)); }
  .imp-md-tok.is-str { color: var(--working); }
  .imp-md-tok.is-com { color: var(--muted); font-style: italic; }
  .imp-md-tok.is-num { color: color-mix(in oklab, var(--imp-chart-8, var(--waiting)) 82%, var(--fg)); font-variant-numeric: tabular-nums; }
  .imp-md-tok.is-type { color: color-mix(in oklab, var(--imp-chart-5, var(--info)) 82%, var(--fg)); }
  .imp-md-tok.is-fn { color: var(--accent); }
  .imp-md-tok.is-attr { color: var(--waiting); }
  .imp-md-tok.is-add { color: var(--working); background: color-mix(in oklab, var(--working) 11%, transparent); border-radius: 2px; }
  .imp-md-tok.is-del { color: var(--bad); background: color-mix(in oklab, var(--bad) 11%, transparent); border-radius: 2px; }
  .imp-md-link { color: var(--accent); text-decoration: underline; }
  .imp-md-mention {
    display: inline; padding: 0 4px; border-radius: 4px; font-weight: 600;
    background: var(--imp-accent-container, color-mix(in oklch, var(--accent) 14%, var(--surface)));
    color: var(--imp-on-accent-container, var(--accent));
    border: 0; font-family: inherit; font-size: inherit;
  }
  .imp-md-mention.is-interactive { cursor: pointer; }
  .imp-md-mention.is-interactive:hover { text-decoration: underline; }
  .imp-md-chip {
    display: inline-flex; align-items: center; padding: 0 6px; border-radius: 999px;
    border: 1px solid color-mix(in oklch, var(--accent) 26%, transparent);
    background: var(--imp-accent-container, color-mix(in oklch, var(--accent) 12%, var(--surface)));
    color: var(--imp-on-accent-container, var(--accent));
    font: inherit; font-size: 0.92em; font-weight: 600; cursor: pointer;
  }
  .imp-md-chip:hover { text-decoration: underline; }
  .imp-md-watermark {
    font-size: var(--imp-fs-2xs, 11px); color: var(--muted);
  }
  .imp-md-watermark-sum {
    cursor: pointer; display: inline-flex; align-items: center; gap: 4px;
    padding: 1px 6px; border-radius: 999px;
    background: var(--imp-surface-high, var(--soft)); color: var(--muted);
    font-family: ui-monospace, monospace; list-style: none;
  }
  .imp-md-watermark-detail {
    margin-top: 3px; font-family: ui-monospace, monospace; color: var(--muted);
  }
  .imp-md-content { display: flex; flex-direction: column; gap: 4px; min-width: 0; }
  .imp-md-body.is-collapsible.is-collapsed .imp-md-content {
    max-height: calc(var(--imp-md-collapse-lines, 8) * 1.44em);
    overflow: hidden;
    mask-image: linear-gradient(to bottom, black 68%, transparent 100%);
  }
  .imp-md-collapse-toggle {
    align-self: flex-start; padding: 2px 8px; border-radius: 999px;
    border: 1px solid var(--imp-hairline-strong, var(--bd));
    background: var(--imp-surface-low, var(--soft)); color: var(--accent);
    font: inherit; font-size: var(--imp-fs-xs, 11.5px); font-weight: 600;
    cursor: pointer; touch-action: manipulation;
  }
  .imp-md-collapse-toggle:hover { border-color: var(--accent); }
  .imp-md-attachments { display: flex; flex-wrap: wrap; gap: 6px; align-items: center; }
  .imp-md-att-img-btn {
    padding: 0; border: 1px solid var(--imp-hairline-strong, var(--bd));
    border-radius: var(--imp-radius-sm, 6px); background: var(--imp-surface-low, var(--soft));
    overflow: hidden; cursor: pointer; display: inline-flex;
  }
  .imp-md-att-img { display: block; max-width: 180px; max-height: 120px; object-fit: cover; }
  .imp-md-lightbox-img { display: block; max-width: 100%; max-height: 70vh; margin: 0 auto; border-radius: 6px; }
  .imp-md-att-file {
    display: inline-flex; align-items: center; gap: 5px;
    padding: 4px 8px; border-radius: var(--imp-radius-sm, 6px);
    border: 1px solid var(--imp-hairline-strong, var(--bd));
    background: var(--imp-surface-low, var(--soft)); color: var(--fg);
    font-size: var(--imp-fs-xs, 11.5px); text-decoration: none;
  }
  .imp-md-att-file:hover { border-color: var(--accent); color: var(--accent); }
  .imp-table-wrap { display: block; width: 100%; max-width: 100%; overflow-x: auto; min-width: 0; -webkit-overflow-scrolling: touch; scrollbar-width: thin; scrollbar-color: var(--bd) transparent; }
  .imp-table { width: 100%; border-collapse: collapse; font-size: var(--imp-fs-xs, 12px); color: var(--fg); }
  .imp-table-caption { text-align: left; font-size: var(--imp-fs-xs, 12px); font-weight: 600; color: var(--muted); padding: 0 0 6px; }
  .imp-table th, .imp-table td { padding: calc(6px * var(--imp-density, 1)) 8px; border-bottom: 1px solid var(--imp-hairline, var(--bd)); text-align: left; vertical-align: middle; }
  .imp-table th { font-size: var(--imp-fs-2xs, 11px); font-weight: 700; text-transform: uppercase; letter-spacing: 0.03em; color: var(--muted); white-space: nowrap; }
  .imp-table td.is-numeric, .imp-table td.imp-num { white-space: nowrap; font-variant-numeric: tabular-nums; }
  .imp-table [data-align="right"] { text-align: right; }
  .imp-table [data-align="center"] { text-align: center; }
  .imp-table tr.is-clickable { cursor: pointer; }
  .imp-table tr.is-clickable:hover { background: var(--imp-state-hover, var(--soft)); }
  .imp-table-sort-btn { display: inline-flex; align-items: center; gap: 4px; border: 0; padding: 0; background: transparent; color: inherit; font: inherit; font-weight: inherit; text-transform: inherit; letter-spacing: inherit; cursor: pointer; }
  .imp-null { color: var(--muted); }
  .imp-board { display: grid; grid-template-columns: repeat(auto-fit, minmax(210px, 1fr)); gap: var(--imp-space-2, 8px); align-items: start; min-width: 0; }
  .imp-board-lane { display: flex; flex-direction: column; gap: var(--imp-space-2, 8px); padding: var(--imp-space-2, 8px); border-radius: var(--imp-radius-lg, 10px); background: var(--imp-surface-low, var(--soft)); border: 1px solid var(--imp-hairline, var(--bd)); min-width: 0; }
  .imp-board-lane-hdr { display: flex; align-items: center; justify-content: space-between; gap: 6px; }
  .imp-board-lane-title { font-size: var(--imp-fs-xs, 12px); font-weight: 700; color: var(--fg); }
  .imp-board-lane-body { display: flex; flex-direction: column; gap: 6px; min-width: 0; }
  .imp-board-item { min-width: 0; }
  .imp-board-empty { font-size: var(--imp-fs-xs, 12px); color: var(--muted); padding: 6px 2px; }
  .imp-sparkline { display: inline-flex; flex-direction: column; gap: 2px; vertical-align: middle; color: var(--accent); }
  .imp-sparkline.is-ok { color: var(--ok); }
  .imp-sparkline.is-warn { color: var(--warn); }
  .imp-sparkline.is-bad { color: var(--bad); }
  .imp-sparkline-svg { display: block; overflow: visible; }
  .imp-sparkline-line { stroke: currentColor; stroke-width: 1.75; stroke-linecap: round; stroke-linejoin: round; }
  .imp-sparkline-area { fill: color-mix(in oklch, currentColor 14%, transparent); }
  .imp-sparkline-dot { fill: currentColor; }
  .imp-sparkline-empty-line { stroke: var(--bd); stroke-width: 1; stroke-dasharray: 2 2; }
  .imp-sparkline-meta { font-size: var(--imp-fs-2xs, 11px); color: var(--muted); }
  .imp-filter-bar { display: flex; flex-wrap: wrap; align-items: center; gap: 6px; min-width: 0; }
  .imp-filter-controls { display: contents; }
  .imp-filter-search-wrap { position: relative; display: flex; flex: 1 1 180px; min-width: 140px; }
  .imp-filter-search { position: relative; display: inline-flex; align-items: center; gap: 6px; width: 100%; min-width: 0; padding: 0 8px; border: 1px solid var(--imp-hairline-strong, var(--bd)); border-radius: var(--imp-radius-sm, 6px); background: var(--imp-surface-low, var(--surface)); color: var(--muted); }
  .imp-filter-search:focus-within { border-color: var(--accent); color: var(--fg); }
  .imp-filter-input { border: 0; background: transparent; padding: 4px 0; min-height: 28px; width: 100%; min-width: 0; box-shadow: none; }
  .imp-filter-input:focus-visible { box-shadow: none; }
  .imp-filter-ac { position: absolute; left: 0; right: 0; top: calc(100% + 4px); bottom: auto; z-index: 60; max-width: calc(100vw - 24px); box-sizing: border-box; display: flex; flex-direction: column; gap: 2px; padding: 4px; max-height: 240px; overflow-y: auto; border: 1px solid var(--imp-hairline-strong, var(--bd)); border-radius: var(--imp-radius-md, 8px); background: var(--imp-surface-high, var(--surface)); box-shadow: var(--imp-shadow-md, 0 8px 24px color-mix(in oklch, var(--fg) 14%, transparent)); }
  .imp-filter-ac[hidden] { display: none; }
  .imp-filter-ac-item { display: flex; align-items: center; gap: 8px; width: 100%; text-align: left; border: 0; border-radius: var(--imp-radius-sm, 6px); padding: 6px 8px; background: transparent; color: var(--fg); cursor: pointer; font-size: var(--imp-fs-xs, 12px); }
  .imp-filter-ac-item:hover, .imp-filter-ac-item.active { background: var(--imp-surface-mid, var(--soft)); color: var(--fg); }
  .imp-filter-ac-kind { flex: 0 0 auto; font-size: var(--imp-fs-2xs, 10px); text-transform: uppercase; letter-spacing: 0.04em; padding: 1px 5px; border-radius: 999px; background: color-mix(in oklch, var(--accent) 14%, transparent); color: var(--accent); font-weight: 600; }
  .imp-filter-ac-label { flex: 0 0 auto; font-weight: 600; color: var(--fg); font-family: var(--mono, ui-monospace, monospace); }
  .imp-filter-ac-desc { flex: 1 1 auto; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; color: var(--muted); font-size: var(--imp-fs-2xs, 11px); }
  .imp-filter-chips { display: inline-flex; flex-wrap: wrap; align-items: center; gap: 4px; }
  .imp-filter-group, .imp-filter-sort { width: auto; min-height: 28px; }
  .imp-filter-count {
    display: inline-flex; align-items: center; gap: 3px;
    font-size: var(--imp-fs-2xs, 11px); font-weight: 600; color: var(--muted);
    padding: 2px 8px; border-radius: var(--imp-radius-pill, 999px);
    border: 1px solid var(--imp-hairline, var(--bd));
    background: var(--imp-surface-low, var(--soft));
    white-space: nowrap; font-variant-numeric: tabular-nums;
  }
  .imp-filter-count::after { content: ' matches'; }
  .imp-filter-count[data-count="1"]::after { content: ' match'; }
  @media (pointer: coarse), (max-width: 768px) {
    .imp-filter-search-wrap { flex: 1 1 100%; }
    .imp-filter-search { min-height: 44px; }
    .imp-filter-input { font-size: 16px; min-height: 36px; }
    .imp-filter-group, .imp-filter-sort, .imp-filter-ac-item { min-height: 44px; }
  }
  .imp-proposal-bar { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: 8px; padding: 8px 10px; border-radius: var(--imp-radius-md, 8px); border: 1px solid var(--imp-hairline-strong, var(--bd)); background: var(--imp-surface-low, var(--soft)); font-size: var(--imp-fs-xs, 12px); }
  .imp-proposal-meta { display: flex; flex-wrap: wrap; align-items: center; gap: 6px; min-width: 0; }
  .imp-proposal-provenance { font-weight: 600; color: var(--fg); }
  .imp-proposal-summary { color: var(--muted); }
  .imp-proposal-caps { display: inline-flex; flex-wrap: wrap; gap: 4px; }
  .imp-proposal-actions { display: inline-flex; flex-wrap: wrap; align-items: center; gap: 6px; }
  .imp-confirm-gate-body { display: flex; flex-direction: column; gap: 10px; }
  .imp-confirm-gate-caps { display: flex; flex-wrap: wrap; gap: 6px; }
  .imp-confirm-gate-actions { display: flex; justify-content: flex-end; gap: 8px; padding-top: 4px; }
}`;

/** Inject shared component styles once into document.head. */
export function ensureComponentStyles(): void {
  if (
    typeof document === 'undefined' ||
    document.getElementById('imp-components-css')
  )
    return;
  const style = document.createElement('style');
  style.id = 'imp-components-css';
  style.textContent = COMPONENT_CSS;
  document.head.appendChild(style);
}

/** Register all pure Impromptu custom elements idempotently. */
export function registerPureComponents(): void {
  ensureComponentStyles();
  ensurePullToRefreshStyles();
  ensureTimeseriesChartStyles();
  ensureConstructionStyles();
  if (typeof customElements === 'undefined') return;
  const defs: Array<[string, CustomElementConstructor]> = [
    ['imp-icon', ImpIcon],
    ['imp-button', ImpButton],
    ['imp-card', ImpCard],
    ['imp-banner', ImpBanner],
    ['imp-menu', ImpMenu],
    ['imp-composer', ImpComposer],
    ['imp-badge', ImpBadge],
    ['imp-dot', ImpStatusDot],
    ['imp-row', ImpRow],
    ['imp-toolbar', ImpToolbar],
    ['imp-field', ImpField],
    ['imp-tabs', ImpTabs],
    ['imp-section', ImpSection],
    ['imp-kpi-strip', ImpKpiStrip],
    ['imp-state-card', ImpStateCard],
    ['imp-skeleton', ImpSkeleton],
    ['imp-stream', ImpStreamLog],
    ['imp-kv', ImpDetailKV],
    ['imp-popup', ImpPopup],
    ['imp-pull-to-refresh', ImpPullToRefresh],
    ['imp-toast', ImpToast],
    ['imp-fab', ImpFab],
    ['imp-list', ImpList],
    ['imp-feed', ImpFeed],
    ['imp-feed-composer', ImpFeedComposer],
    ['imp-message-feed', ImpMessageFeed],
    ['imp-table', ImpTable],
    ['imp-board', ImpBoard],
    ['imp-sparkline', ImpSparkline],
    ['imp-timeseries-chart', ImpTimeseriesChart],
    ['imp-filter-bar', ImpFilterBar],
    ['imp-proposal-bar', ImpProposalBar],
    ['imp-confirm-gate', ImpConfirmGate],
  ];
  for (const [tag, cls] of defs) {
    if (!customElements.get(tag)) customElements.define(tag, cls);
  }
}
