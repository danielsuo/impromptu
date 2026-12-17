const FEEDBACK_HOST_STYLE_ID = 'imp-feedback-widget-css';

const FEEDBACK_HOST_CSS = `@layer widgets {
  .w-fb-float-root {
    position: fixed;
    inset: 0;
    z-index: calc(var(--imp-z-dock, 40) + 4);
    pointer-events: none;
  }
  .w-fb-popup-veil {
    z-index: var(--imp-z-feedback, 300);
  }
  .tmux-floating-layer:has(.w-fb-veil:is(.is-open, .is-leaving):not([hidden])),
  .tmux-floating-layer:has(.w-fb-popup-veil:is(.is-open, .is-leaving):not([hidden])),
  .tmux-floating-layer:has(imp-popup[data-popup-kind="feedback"]:is(.is-open, .is-leaving):not([hidden])),
  .tmux-floating-layer:has(imp-popup[data-popup-kind="feedback-modal"]:is(.is-open, .is-leaving):not([hidden])),
  .tmux-floating-layer:has(imp-popup[data-popup-kind="feedback-triage"]:is(.is-open, .is-leaving):not([hidden])),
  .w-fb-float-root:has(.w-fb-veil:is(.is-open, .is-leaving):not([hidden])) {
    z-index: var(--imp-z-feedback, 300);
  }
  .tmux-floating-layer:has(.w-fb-veil:is(.is-open, .is-leaving):not([hidden])) [data-widget-kind="toast"],
  .tmux-floating-layer:has(.w-fb-popup-veil:is(.is-open, .is-leaving):not([hidden])) [data-widget-kind="toast"],
  .tmux-floating-layer:has(imp-popup[data-popup-kind="feedback"]:is(.is-open, .is-leaving):not([hidden])) [data-widget-kind="toast"],
  .tmux-floating-layer:has(imp-popup[data-popup-kind="feedback-modal"]:is(.is-open, .is-leaving):not([hidden])) [data-widget-kind="toast"],
  .tmux-floating-layer:has(imp-popup[data-popup-kind="feedback-triage"]:is(.is-open, .is-leaving):not([hidden])) [data-widget-kind="toast"],
  body:has(.w-fb-veil:is(.is-open, .is-leaving):not([hidden])) .tmux-toast-layer,
  body:has(.w-fb-popup-veil:is(.is-open, .is-leaving):not([hidden])) .tmux-toast-layer,
  body:has(imp-popup[data-popup-kind="feedback"]:is(.is-open, .is-leaving):not([hidden])) .tmux-toast-layer,
  body:has(imp-popup[data-popup-kind="feedback-modal"]:is(.is-open, .is-leaving):not([hidden])) .tmux-toast-layer,
  body:has(imp-popup[data-popup-kind="feedback-triage"]:is(.is-open, .is-leaving):not([hidden])) .tmux-toast-layer,
  body:has(.w-fb-veil:is(.is-open, .is-leaving):not([hidden])) .imp-toast-stack,
  body:has(.w-fb-popup-veil:is(.is-open, .is-leaving):not([hidden])) .imp-toast-stack,
  body:has(imp-popup[data-popup-kind="feedback"]:is(.is-open, .is-leaving):not([hidden])) .imp-toast-stack,
  body:has(imp-popup[data-popup-kind="feedback-modal"]:is(.is-open, .is-leaving):not([hidden])) .imp-toast-stack,
  body:has(imp-popup[data-popup-kind="feedback-triage"]:is(.is-open, .is-leaving):not([hidden])) .imp-toast-stack {
    z-index: var(--imp-z-feedback-toast, 310);
  }
  [data-widget-kind="toast"][popover],
  .tmux-toast-layer[popover] {
    margin: 0;
    border: 0;
    padding: 0;
    background: transparent;
    color: inherit;
    width: auto;
    height: auto;
    max-width: min(360px, calc(100vw - 32px));
    inset: auto auto var(--vv-toast-bottom, calc(16px + env(safe-area-inset-bottom, 0px))) calc(var(--vv-left, 0px) + 16px);
    overflow: visible;
  }
  .w-fb-triage {
    display: flex;
    flex-direction: column;
    gap: 10px;
    height: 100%;
    min-height: 0;
    padding: 12px 14px;
    overflow: hidden;
    color: var(--fg);
  }
  .w-fb-triage-bar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 8px;
    flex-shrink: 0;
  }
  .w-fb-triage-search {
    flex: 1 1 180px;
    min-width: 140px;
    height: 30px;
    padding: 4px 10px;
    border-radius: 6px;
    border: 1px solid var(--imp-hairline-strong, var(--bd));
    background: var(--imp-surface-base, var(--surface));
    color: var(--fg);
    font-size: 12px;
  }
  .w-fb-triage-split {
    display: grid;
    grid-template-columns: minmax(220px, 0.92fr) minmax(260px, 1.2fr);
    gap: 12px;
    flex: 1;
    min-height: 0;
    overflow: hidden;
  }
  @media (max-width: 680px) {
    .w-fb-triage-split {
      grid-template-columns: 1fr;
      grid-template-rows: minmax(140px, 0.85fr) minmax(180px, 1.15fr);
    }
  }
  .w-fb-triage-list {
    display: flex;
    flex-direction: column;
    gap: 6px;
    overflow: auto;
    min-height: 0;
    padding-right: 2px;
  }
  .w-fb-triage-detail {
    display: flex;
    flex-direction: column;
    gap: 10px;
    overflow: auto;
    min-height: 0;
    padding: 12px;
    border-radius: 8px;
    border: 1px solid var(--imp-hairline, var(--bd));
    background: var(--imp-surface-low, var(--soft));
  }
  .w-fb-triage-detail-hdr {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: 8px;
  }
  .w-fb-triage-detail-title {
    margin: 0;
    font-size: 14px;
    font-weight: 700;
    line-height: 1.35;
    word-break: break-word;
  }
  .w-fb-triage-body {
    white-space: pre-wrap;
    word-break: break-word;
    font-size: 12.5px;
    line-height: 1.45;
    padding: 8px 10px;
    border-radius: 6px;
    background: var(--imp-surface-base, var(--surface));
    border: 1px solid var(--imp-hairline, var(--bd));
  }
  .w-fb-triage-shots {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(120px, 1fr));
    gap: 8px;
  }
  .w-fb-triage-shot-link {
    display: flex;
    flex-direction: column;
    gap: 4px;
    padding: 4px;
    border-radius: 6px;
    border: 1px solid var(--imp-hairline, var(--bd));
    background: var(--imp-surface-base, var(--surface));
    color: var(--muted);
    font-size: 11px;
    text-decoration: none;
  }
  .w-fb-triage-shot-link img {
    width: 100%;
    height: 84px;
    object-fit: cover;
    border-radius: 4px;
    display: block;
  }
  .w-fb-triage-note-wrap {
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  .w-fb-triage-note-lbl {
    font-size: 11px;
    font-weight: 600;
    color: var(--muted);
  }
  .w-fb-triage-note {
    width: 100%;
    min-height: 54px;
    resize: vertical;
    padding: 6px 8px;
    border-radius: 6px;
    border: 1px solid var(--imp-hairline-strong, var(--bd));
    background: var(--imp-surface-base, var(--surface));
    color: var(--fg);
    font-size: 12px;
    font-family: inherit;
    box-sizing: border-box;
  }
  .w-fb-triage-actions {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
    align-items: center;
  }
}`;

/** Injects CSS rules for the floating feedback host container idempotently. */
export function ensureFeedbackHostStyles(): void {
  if (typeof document === 'undefined') return;
  if (document.getElementById(FEEDBACK_HOST_STYLE_ID)) return;
  const css = document.createElement('style');
  css.id = FEEDBACK_HOST_STYLE_ID;
  css.textContent = FEEDBACK_HOST_CSS;
  document.head.appendChild(css);
}
