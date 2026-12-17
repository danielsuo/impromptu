const ONBOARDING_STYLE_ID = 'imp-onboarding-pane-css';

const ONBOARDING_PANE_CSS = `@layer widgets {
  .w-onboarding-inline {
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
  .w-onboarding-inline[data-onboarding-root="drawer"] {
    background: transparent;
  }
  .w-onboarding-hdr {
    margin-bottom: 0;
    padding: var(--imp-space-3) var(--imp-space-4);
    border-bottom: 1px solid var(--imp-hairline, var(--bd));
    flex-shrink: 0;
  }
  .w-onboarding-title {
    margin: 0;
    font-size: var(--imp-fs-base);
    font-weight: 700;
    color: var(--fg);
    white-space: nowrap;
  }
  .w-onboarding-progress-wrap {
    padding: var(--imp-space-2) var(--imp-space-4);
    border-bottom: 1px solid var(--imp-hairline, var(--bd));
    background: var(--imp-surface-low, var(--soft));
    display: flex;
    flex-direction: column;
    gap: var(--imp-space-1);
    flex-shrink: 0;
  }
  .w-onboarding-progress-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--imp-space-2);
    font-size: var(--imp-fs-xs);
    font-variant-numeric: tabular-nums;
    color: var(--muted);
  }
  .w-onboarding-bar {
    width: 100%;
    height: 6px;
    border-radius: var(--imp-radius-pill);
    background: var(--imp-hairline-strong, var(--bd));
    overflow: hidden;
  }
  .w-onboarding-bar-fill {
    height: 100%;
    border-radius: var(--imp-radius-pill);
    background: var(--accent);
    transition: width var(--imp-dur-normal) var(--imp-ease-out);
  }
  .w-onboarding-scroll {
    flex: 1;
    overflow-y: auto;
    overflow-x: hidden;
    padding: var(--imp-space-3) var(--imp-space-4);
    min-width: 0;
  }
  .w-onboarding-scroll .imp-list {
    display: flex;
    flex-direction: column;
    gap: var(--imp-space-2);
  }
  .w-onboarding-step {
    border-color: var(--imp-hairline-strong, var(--bd));
  }
  .w-onboarding-step .imp-card-body {
    display: flex;
    flex-direction: column;
    gap: var(--imp-space-1);
  }
  .w-onboarding-step-check .imp-field-label {
    font-size: var(--imp-fs-sm);
    font-weight: 700;
    cursor: pointer;
  }
  .w-onboarding-step-desc {
    margin: 0;
    font-size: var(--imp-fs-xs);
    line-height: 1.5;
    color: var(--muted);
    word-break: break-word;
  }
  .w-onboarding-code {
    margin: var(--imp-space-1) 0 0;
    padding: var(--imp-space-1) var(--imp-space-2);
    border-radius: var(--imp-radius-sm);
    background: var(--imp-surface-base, var(--surface));
    border: 1px solid var(--imp-hairline, var(--bd));
    font-family: var(--imp-font-mono);
    font-size: var(--imp-fs-xs);
    color: var(--fg);
    overflow-x: auto;
  }
  .w-onboarding-step-actions {
    margin-bottom: 0;
  }
  .w-onboarding-footer {
    margin-bottom: 0;
    padding: var(--imp-space-2) var(--imp-space-4);
    border-top: 1px solid var(--imp-hairline, var(--bd));
    flex-shrink: 0;
    background: var(--imp-surface-low, var(--soft));
  }
}`;

/** Injects Getting Started / Onboarding CSS once into `document.head`. */
export function ensureOnboardingStyles(): void {
  if (
    typeof document === 'undefined' ||
    document.getElementById(ONBOARDING_STYLE_ID)
  ) {
    return;
  }
  const style = document.createElement('style');
  style.id = ONBOARDING_STYLE_ID;
  style.textContent = ONBOARDING_PANE_CSS;
  document.head.appendChild(style);
}
