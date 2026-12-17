const BRANCH_STYLE_ID = 'imp-branches-pane-css';

const BRANCH_PANE_CSS = `@layer widgets {
  .w-branch-inline {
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
  .w-branch-inline[data-branch-root="drawer"] {
    background: transparent;
  }
  .w-branch-hdr {
    margin-bottom: 0;
    padding: var(--imp-space-2) var(--imp-space-4);
    border-bottom: 1px solid var(--imp-hairline, var(--bd));
    flex-shrink: 0;
  }
  .w-branch-title {
    margin: 0;
    font-size: var(--imp-fs-base);
    font-weight: 700;
    color: var(--fg);
    white-space: nowrap;
  }
  .w-branch-crumbs {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--imp-space-1);
    padding: var(--imp-space-2) var(--imp-space-4);
    border-bottom: 1px solid var(--imp-hairline, var(--bd));
    background: var(--imp-surface-low, var(--soft));
    font-size: var(--imp-fs-xs);
    font-variant-numeric: tabular-nums;
    flex-shrink: 0;
  }
  .w-branch-crumb {
    border-radius: var(--imp-radius-sm);
    max-width: 180px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .w-branch-sep {
    color: var(--muted);
    font-weight: 600;
  }
  .w-branch-switcher {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--imp-space-1);
    padding: var(--imp-space-2) var(--imp-space-4);
    border-bottom: 1px solid var(--imp-hairline, var(--bd));
    font-variant-numeric: tabular-nums;
    flex-shrink: 0;
  }
  .w-branch-scroll {
    flex: 1;
    overflow-y: auto;
    overflow-x: hidden;
    padding: var(--imp-space-3) var(--imp-space-4);
    display: flex;
    flex-direction: column;
    gap: var(--imp-space-2);
    min-width: 0;
  }
  .w-branch-scroll .imp-list {
    display: flex;
    flex-direction: column;
    gap: var(--imp-space-2);
  }
  .w-branch-summary-card {
    border-color: var(--imp-hairline-strong, var(--bd));
  }
  .w-branch-summary-list {
    margin-top: var(--imp-space-1);
    font-size: var(--imp-fs-xs);
    color: var(--muted);
  }
  .w-branch-summary-list .imp-list-item {
    padding-left: var(--imp-space-3);
    position: relative;
  }
  .w-branch-summary-list .imp-list-item::before {
    content: '·';
    position: absolute;
    left: var(--imp-space-1);
    color: var(--muted);
  }
  .w-branch-msg {
    border-color: var(--imp-hairline, var(--bd));
  }
  .w-branch-msg.is-inherited {
    border-style: dashed;
  }
  .w-branch-msg .imp-card-body {
    line-height: 1.5;
    white-space: pre-wrap;
    word-break: break-word;
    font-variant-numeric: tabular-nums;
  }
  .w-branch-fork-box {
    border-color: var(--imp-ring-active);
  }
  .w-branch-fork-box .imp-card-body {
    display: flex;
    flex-direction: column;
    gap: var(--imp-space-2);
  }
  .w-branch-reply-dock {
    display: flex;
    flex-direction: column;
    gap: var(--imp-space-1);
    padding: var(--imp-space-2) var(--imp-space-4);
    border-top: 1px solid var(--imp-hairline, var(--bd));
    background: var(--imp-surface-low, var(--soft));
    flex-shrink: 0;
  }
  .w-branch-reply-field > .imp-field-label {
    position: absolute;
    width: 1px;
    height: 1px;
    overflow: hidden;
    clip-path: inset(50%);
    white-space: nowrap;
  }
  .w-branch-reply-field .imp-field-textarea {
    min-height: 52px;
    background: var(--imp-surface-base, var(--surface));
  }
  .w-branch-actions {
    margin-bottom: 0;
  }
}`;

/** Injects Thread Branches & Forking CSS once into `document.head`. */
export function ensureBranchPaneStyles(): void {
  if (
    typeof document === 'undefined' ||
    document.getElementById(BRANCH_STYLE_ID)
  ) {
    return;
  }
  const style = document.createElement('style');
  style.id = BRANCH_STYLE_ID;
  style.textContent = BRANCH_PANE_CSS;
  document.head.appendChild(style);
}
