const INBOX_STYLE_ID = 'imp-inbox-pane-css';

const INBOX_PANE_CSS = `@layer widgets {
  .w-inbox-inline {
    display: flex;
    flex-direction: column;
    flex: 1 1 auto;
    height: 100%;
    min-height: 0;
    min-width: 0;
    background: var(--imp-surface-base, var(--surface));
    color: var(--fg);
    overflow: hidden;
  }
  .w-inbox-inline[data-inbox-root="drawer"] {
    background: transparent;
  }
  .w-inbox-hdr {
    margin-bottom: 0;
    padding: var(--imp-space-2) var(--imp-space-4);
    border-bottom: 1px solid var(--imp-hairline, var(--bd));
    flex-shrink: 0;
  }
  .w-inbox-title {
    margin: 0;
    font-size: var(--imp-fs-base);
    font-weight: 700;
    color: var(--fg);
    white-space: nowrap;
  }
  .w-inbox-tabs {
    padding: var(--imp-space-2) var(--imp-space-4);
    border-bottom: 1px solid var(--imp-hairline, var(--bd));
    background: var(--imp-surface-low, var(--soft));
    flex-shrink: 0;
    min-height: 44px;
  }
  .w-inbox-filters {
    display: flex;
    gap: var(--imp-space-1);
    padding: var(--imp-space-2) var(--imp-space-4);
    border-bottom: 1px solid var(--imp-hairline, var(--bd));
    background: var(--imp-surface-base, var(--surface));
    flex-shrink: 0;
    flex-wrap: nowrap;
    overflow-x: auto;
    max-width: 100%;
    scrollbar-width: none;
    align-items: center;
    min-height: 44px;
  }
  .w-inbox-filters::-webkit-scrollbar {
    display: none;
  }
  .w-inbox-filter-btn {
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
    flex-shrink: 0;
  }
  .w-inbox-scroll {
    flex: 1;
    overflow-y: auto;
    overflow-x: hidden;
    padding: var(--imp-space-3) var(--imp-space-4);
    display: flex;
    flex-direction: column;
    gap: var(--imp-space-3);
    min-width: 0;
  }
  .w-inbox-scroll .imp-list {
    display: flex;
    flex-direction: column;
    gap: var(--imp-space-3);
  }
  .w-inbox-card {
    border-color: var(--imp-hairline-strong, var(--bd));
  }
  .w-inbox-card .imp-card-body {
    display: flex;
    flex-direction: column;
    gap: var(--imp-space-2);
  }
  .w-inbox-meta {
    display: flex;
    align-items: center;
    gap: var(--imp-space-1);
    font-size: var(--imp-fs-xs);
    font-variant-numeric: tabular-nums;
    color: var(--muted);
    flex-wrap: wrap;
  }
  .w-inbox-prompt {
    margin: 0;
    font-size: var(--imp-fs-sm);
    line-height: 1.5;
    color: var(--fg);
    font-weight: 500;
    word-break: break-word;
  }
  .w-inbox-object-form {
    display: flex;
    flex-direction: column;
    gap: var(--imp-space-2);
  }
  .w-inbox-sr-label > .imp-field-label {
    position: absolute;
    width: 1px;
    height: 1px;
    overflow: hidden;
    clip-path: inset(50%);
    white-space: nowrap;
  }
  .w-inbox-choices {
    display: flex;
    flex-wrap: wrap;
    gap: var(--imp-space-1);
  }
  .w-inbox-choice {
    border-radius: var(--imp-radius-sm);
    padding: var(--imp-space-1) var(--imp-space-3);
    font-size: var(--imp-fs-xs);
  }
  .w-inbox-media-box {
    border: 1px dashed var(--imp-hairline-strong, var(--bd));
  }
  .w-inbox-media-chips {
    display: flex;
    flex-wrap: wrap;
    gap: var(--imp-space-1);
  }
  .w-inbox-actions {
    margin-bottom: 0;
  }
  .w-inbox-answer-pre {
    margin: 0;
    padding: var(--imp-space-2) var(--imp-space-3);
    border-radius: var(--imp-radius-sm);
    border: 1px solid var(--imp-hairline, var(--bd));
    background: var(--imp-surface-base, var(--surface));
    font-size: var(--imp-fs-xs);
    font-variant-numeric: tabular-nums;
    overflow-x: auto;
    white-space: pre-wrap;
    word-break: break-word;
  }
}`;

/** Injects Inbox Input Prompt CSS once into `document.head`. */
export function ensureInboxPaneStyles(): void {
  if (typeof document === 'undefined' || document.getElementById(INBOX_STYLE_ID)) {
    return;
  }
  const style = document.createElement('style');
  style.id = INBOX_STYLE_ID;
  style.textContent = INBOX_PANE_CSS;
  document.head.appendChild(style);
}
