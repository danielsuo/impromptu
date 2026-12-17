const FRICTION_STYLE_ID = 'imp-friction-pane-css';

const FRICTION_PANE_CSS = `@layer widgets {
  .w-friction-inline {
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
  .w-friction-inline[data-friction-root="drawer"] {
    background: transparent;
  }
  .w-friction-hdr {
    margin-bottom: 0;
    padding: var(--imp-space-2) var(--imp-space-4);
    border-bottom: 1px solid var(--imp-hairline, var(--bd));
    flex-shrink: 0;
  }
  .w-friction-title {
    margin: 0;
    font-size: var(--imp-fs-base);
    font-weight: 700;
    color: var(--fg);
    white-space: nowrap;
  }
  .w-friction-summary {
    margin-bottom: 0;
    padding: var(--imp-space-2) var(--imp-space-4);
    border-bottom: 1px solid var(--imp-hairline, var(--bd));
    background: var(--imp-surface-low, var(--soft));
    font-size: var(--imp-fs-xs);
    font-variant-numeric: tabular-nums;
    color: var(--muted);
    flex-shrink: 0;
  }
  .w-friction-scroll {
    flex: 1;
    overflow-y: auto;
    overflow-x: hidden;
    padding: var(--imp-space-3) var(--imp-space-4);
    display: flex;
    flex-direction: column;
    gap: var(--imp-space-3);
    min-width: 0;
  }
  .w-friction-scroll .imp-list {
    display: flex;
    flex-direction: column;
    gap: var(--imp-space-2);
  }
  .w-friction-card {
    border-color: var(--imp-hairline-strong, var(--bd));
  }
  .w-friction-card.is-dismissed {
    opacity: 0.65;
    border-style: dashed;
  }
  .w-friction-card .imp-card-body {
    line-height: 1.5;
    word-break: break-word;
    font-variant-numeric: tabular-nums;
  }
  .w-friction-card-hint {
    margin: var(--imp-space-1) 0 0;
    font-size: var(--imp-fs-xs);
    color: var(--muted);
    word-break: break-word;
  }
  .w-friction-samples {
    margin-top: var(--imp-space-1);
    font-size: var(--imp-fs-xs);
    color: var(--muted);
    font-variant-numeric: tabular-nums;
  }
  .w-friction-samples .imp-list-item {
    padding-left: var(--imp-space-3);
    position: relative;
  }
  .w-friction-samples .imp-list-item::before {
    content: '·';
    position: absolute;
    left: var(--imp-space-1);
    color: var(--muted);
  }
  .w-friction-actions {
    margin-bottom: 0;
  }
}`;

/** Injects Friction & Learning Insights CSS once into `document.head`. */
export function ensureFrictionPaneStyles(): void {
  if (
    typeof document === 'undefined' ||
    document.getElementById(FRICTION_STYLE_ID)
  ) {
    return;
  }
  const style = document.createElement('style');
  style.id = FRICTION_STYLE_ID;
  style.textContent = FRICTION_PANE_CSS;
  document.head.appendChild(style);
}
