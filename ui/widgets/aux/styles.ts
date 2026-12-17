const AUX_STYLE_ID = 'imp-aux-pane-css';

const AUX_PANE_CSS = `@layer widgets {
  .w-aux-inline {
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
  .w-aux-backdrop.imp-popup-backdrop.is-drawer {
    top: var(--imp-drawer-top, 0px);
    opacity: 1;
  }
  .w-aux-drawer.imp-popup-card,
  .w-aux-inline[data-aux-root="drawer"] {
    background: var(--imp-surface-base, var(--surface));
    opacity: 1;
  }
  .w-aux-hdr {
    margin-bottom: 0;
    padding: var(--imp-space-2) var(--imp-space-4);
    border-bottom: 1px solid var(--imp-hairline, var(--bd));
    flex-shrink: 0;
  }
  .w-aux-title {
    margin: 0;
    font-size: var(--imp-fs-base);
    font-weight: 700;
    color: var(--fg);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .w-aux-controls {
    display: flex;
    flex-direction: column;
    gap: var(--imp-space-2);
    padding: var(--imp-space-2) var(--imp-space-4);
    border-bottom: 1px solid var(--imp-hairline, var(--bd));
    background: var(--imp-surface-low, var(--soft));
    flex-shrink: 0;
  }
  .w-aux-sr-label > .imp-field-label {
    position: absolute;
    width: 1px;
    height: 1px;
    overflow: hidden;
    clip-path: inset(50%);
    white-space: nowrap;
  }
  .w-aux-search {
    background: var(--imp-surface-base, var(--surface));
  }
  .w-aux-chips {
    display: flex;
    flex-wrap: wrap;
    gap: var(--imp-space-1);
  }
  .w-aux-scroll {
    flex: 1;
    overflow-y: auto;
    overflow-x: hidden;
    padding: var(--imp-space-3) var(--imp-space-4) max(var(--imp-space-4), env(safe-area-inset-bottom, 0px));
    display: flex;
    flex-direction: column;
    gap: var(--imp-space-2);
    min-width: 0;
  }
  .w-aux-scroll .imp-list {
    display: flex;
    flex-direction: column;
    gap: var(--imp-space-2);
  }
  .w-aux-card {
    border-color: var(--imp-hairline, var(--bd));
    content-visibility: auto;
    contain-intrinsic-size: auto 76px;
  }
  @media (hover: hover) {
    .w-aux-card:hover {
      border-color: var(--imp-ring-active);
    }
  }
  .w-aux-card .imp-card-subtitle,
  .w-aux-detail-kv {
    font-variant-numeric: tabular-nums;
  }
  .w-aux-card .imp-card-body {
    font-size: var(--imp-fs-xs);
    color: var(--muted);
    line-height: 1.45;
    word-break: break-word;
  }
  .w-aux-detail-bar {
    margin-bottom: 0;
    padding-bottom: var(--imp-space-2);
    border-bottom: 1px solid var(--imp-hairline, var(--bd));
    flex-shrink: 0;
    flex-wrap: nowrap;
    max-width: 100%;
    overflow-x: auto;
    scrollbar-width: none;
    gap: 6px;
  }
  .w-aux-detail-bar::-webkit-scrollbar { display: none; }
  .w-aux-detail-bar button {
    white-space: nowrap;
    flex-shrink: 0;
  }
  .w-aux-ver-select {
    min-width: 62px;
    min-height: 28px;
    font-size: var(--imp-fs-xs);
    font-weight: 600;
    font-variant-numeric: tabular-nums;
  }
  .w-aux-detail-meta {
    border-color: var(--imp-hairline, var(--bd));
  }
  .w-aux-detail-kv {
    margin-bottom: 0;
  }
  .w-aux-body {
    font-size: var(--imp-fs-sm);
    line-height: 1.55;
    color: var(--fg);
    word-break: break-word;
    font-variant-numeric: tabular-nums;
    min-width: 0;
  }
  .w-aux-body h1, .w-aux-body h2, .w-aux-body h3 {
    margin: var(--imp-space-3) 0 var(--imp-space-1);
    line-height: 1.3;
  }
  .w-aux-body h1 { font-size: var(--imp-fs-lg); }
  .w-aux-body h2 { font-size: var(--imp-fs-md); }
  .w-aux-body h3 { font-size: var(--imp-fs-base); }
  .w-aux-body p { margin: var(--imp-space-1) 0; }
  .w-aux-body ul { margin: var(--imp-space-1) 0; padding-left: var(--imp-space-4); }
  .w-aux-body pre {
    margin: var(--imp-space-2) 0;
    padding: var(--imp-space-2) var(--imp-space-3);
    border-radius: var(--imp-radius-sm);
    background: var(--imp-surface-low, var(--soft));
    border: 1px solid var(--imp-hairline, var(--bd));
    overflow-x: auto;
    font-size: var(--imp-fs-xs);
    line-height: 1.45;
  }
  .w-aux-body code {
    padding: 1px var(--imp-space-1);
    border-radius: var(--imp-radius-xs);
    background: var(--imp-surface-low, var(--soft));
    font-size: var(--imp-fs-xs);
  }
  .w-aux-body pre code {
    padding: 0;
    background: transparent;
  }
  .w-aux-table-wrap {
    width: 100%;
    max-width: 100%;
    overflow-x: auto;
    margin: var(--imp-space-2) 0;
  }
  .w-aux-body table {
    width: 100%;
    border-collapse: collapse;
    font-size: var(--imp-fs-xs);
    font-variant-numeric: tabular-nums;
  }
  .w-aux-body th,
  .w-aux-body td {
    padding: 5px 8px;
    border-bottom: 1px solid var(--imp-hairline, var(--bd));
    text-align: left;
  }
  .w-aux-body th {
    font-size: var(--imp-fs-2xs, 11px);
    font-weight: 700;
    text-transform: uppercase;
    letter-spacing: 0.03em;
    color: var(--muted);
    background: var(--imp-surface-low, var(--soft));
  }
  .w-aux-html-frame {
    display: block;
    width: 100%;
    max-width: 100%;
    height: 280px;
    min-height: 120px;
    border: 1px solid var(--imp-hairline, var(--bd));
    border-radius: var(--imp-radius-sm);
    background: var(--imp-surface-base, var(--surface));
    color-scheme: light dark;
  }
  :root[data-theme="dark"] .w-aux-html-frame {
    color-scheme: dark;
  }
  :root[data-theme="light"] .w-aux-html-frame {
    color-scheme: light;
  }
  .w-aux-blob-img {
    display: block;
    max-width: 100%;
    height: auto;
    border-radius: var(--imp-radius-sm);
    border: 1px solid var(--imp-hairline, var(--bd));
    margin: var(--imp-space-2) 0;
  }
  .w-aux-form .imp-card {
    border-color: var(--imp-hairline-strong, var(--bd));
  }
  .w-aux-form .imp-card-body {
    display: flex;
    flex-direction: column;
    gap: var(--imp-space-2);
  }
  .w-aux-form-row {
    display: flex;
    gap: var(--imp-space-2);
    flex-wrap: wrap;
  }
  .w-aux-form-row > .imp-field {
    flex: 1 1 140px;
  }
  .w-aux-form-actions {
    margin-bottom: 0;
  }
  .w-aux-body-field .imp-field-textarea {
    min-height: 120px;
    font-family: var(--imp-font-mono);
  }
  .w-aux-link-chip {
    display: inline-flex;
    align-items: center;
    gap: var(--imp-space-1);
    min-height: 22px;
    padding: 1px var(--imp-space-2);
    border-radius: var(--imp-radius-pill);
    border: 1px solid var(--imp-ring-active);
    background: var(--imp-accent-container);
    color: var(--imp-on-accent-container);
    font: inherit;
    font-size: var(--imp-fs-xs);
    font-weight: 600;
    text-decoration: none;
    cursor: pointer;
    vertical-align: baseline;
  }
}`;

/** Injects Aux Pane CSS once into `document.head`. */
export function ensureAuxPaneStyles(): void {
  if (typeof document === 'undefined' || document.getElementById(AUX_STYLE_ID)) return;
  const style = document.createElement('style');
  style.id = AUX_STYLE_ID;
  style.textContent = AUX_PANE_CSS;
  document.head.appendChild(style);
}
