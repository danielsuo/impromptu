/**
 * Pure token-driven stylesheet for the `@imp/components` Component Gallery (`ui/widgets/gallery/`).
 * Zero hardcoded color literals — inherits 100% of surfaces, ink, accents, focus rings, and
 * motion curves from `@imp/tokens.css` across both light and dark color schemes.
 */

/** Theme selector mode for the live `@imp/components` gallery. */
export type GalleryThemeMode = 'light' | 'dark' | 'system';
/** Simultaneous interactive state inspection mode across gallery specimens. */
export type GalleryStateMode = 'default' | 'hover' | 'focus' | 'empty' | 'loading';

/** Single primitive specimen descriptor rendered inside a gallery category grid. */
export interface GallerySpecimenDef {
  readonly id: string;
  readonly tag: string;
  readonly title: string;
  readonly category: GalleryCategoryId;
  readonly summary: string;
  readonly render: (state: GalleryStateMode, hooks: GallerySpecimenHooks) => HTMLElement;
}

/** Category identifier grouping related `@imp/components` primitives. */
export type GalleryCategoryId =
  | 'core-styles'
  | 'actions'
  | 'inputs'
  | 'surfaces'
  | 'status'
  | 'data'
  | 'feeds'
  | 'charts';

/** Display metadata for one gallery category section. */
export interface GalleryCategoryDef {
  readonly id: GalleryCategoryId;
  readonly label: string;
  readonly description: string;
}

/** Host callbacks passed into each specimen renderer. */
export interface GallerySpecimenHooks {
  readonly notify: (msg: string, tone?: 'info' | 'ok' | 'warn' | 'bad') => void;
  readonly isReducedMotion: () => boolean;
}

/** Ordered category definitions for the `@imp/components` gallery. */
export const GALLERY_CATEGORIES: readonly GalleryCategoryDef[] = [
  {
    id: 'core-styles',
    label: 'Core Styles & Visual Grammar',
    description: 'Canonical OKLCH 60/30/10 semantic palette, tonal containers, typography scale, spacing, and radii.',
  },
  {
    id: 'actions',
    label: 'Actions & Navigation',
    description: 'Buttons, icons, tabs, filter chips, and pane toolbars.',
  },
  {
    id: 'inputs',
    label: 'Inputs & Composition',
    description: 'Form fields, boolean filter bars, rich composers, and feed reply bars.',
  },
  {
    id: 'surfaces',
    label: 'Surfaces & Overlays',
    description: 'Elevation cards, collapsible sections, keyboard menus, popups, and FABs.',
  },
  {
    id: 'status',
    label: 'Status & Feedback',
    description: 'Badges, presence dots, banners, state cards, skeletons, toasts, and pull-to-refresh.',
  },
  {
    id: 'data',
    label: 'Data & Collections',
    description: 'KPI strips, key-value metadata, keyed rows/lists, sortable tables, boards, and streams.',
  },
  {
    id: 'feeds',
    label: 'Feeds & Markdown',
    description: 'content-visibility virtualized feeds, message feeds, and worker-highlighted markdown.',
  },
  {
    id: 'charts',
    label: 'Charts, Doors & Motion',
    description: 'Single-axis time-series, SVG sparklines, proposal bars, One-Way doors, and springs.',
  },
];

const GALLERY_STYLE_ID = 'imp-components-gallery-styles';

/** Token-only stylesheet rules for the `@imp/components` gallery shell and state previews. */
export const GALLERY_CSS = `
.imp-gal-shell {
  box-sizing: border-box;
  display: flex;
  flex-direction: column;
  min-height: 100%;
  background: var(--imp-surface-canvas);
  color: var(--fg);
  font-family: var(--imp-font-sans);
  font-size: var(--imp-fs-base);
}
.imp-gal-shell.is-standalone {
  height: 100dvh;
  overflow-y: auto;
  overflow-x: hidden;
}
.imp-gal-shell.is-embedded {
  height: 100%;
  overflow-y: auto;
  overflow-x: hidden;
}
.imp-gal-header {
  position: sticky;
  top: 0;
  z-index: var(--imp-z-sticky);
  display: flex;
  flex-direction: column;
  gap: var(--imp-space-2);
  padding: var(--imp-space-3) var(--imp-space-4);
  background: var(--imp-surface-low);
  border-bottom: 1px solid var(--imp-hairline-strong);
}
.imp-gal-title-row {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: var(--imp-space-2) var(--imp-space-3);
}
.imp-gal-title-wrap {
  display: flex;
  align-items: baseline;
  flex-wrap: wrap;
  gap: var(--imp-space-2);
  min-width: 0;
}
.imp-gal-title {
  margin: 0;
  font-size: var(--imp-fs-lg);
  font-weight: 650;
  letter-spacing: -0.015em;
  color: var(--fg);
}
.imp-gal-subtitle {
  font-size: var(--imp-fs-xs);
  color: var(--muted);
  font-variant-numeric: tabular-nums;
}
.imp-gal-controls {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--imp-space-2);
}
.imp-gal-seg {
  display: inline-flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 2px;
  padding: 2px;
  border-radius: var(--imp-radius-md);
  background: var(--imp-surface-base);
  border: 1px solid var(--imp-hairline);
}
.imp-gal-seg-label {
  padding: 0 var(--imp-space-2);
  font-size: var(--imp-fs-2xs);
  font-weight: 600;
  text-transform: uppercase;
  letter-spacing: 0.04em;
  color: var(--muted);
}
.imp-gal-seg-btn {
  appearance: none;
  border: 1px solid transparent;
  background: transparent;
  color: var(--muted);
  font-family: inherit;
  font-size: var(--imp-fs-xs);
  font-weight: 500;
  line-height: 1.2;
  padding: var(--imp-space-1) var(--imp-space-2);
  border-radius: var(--imp-radius-sm);
  cursor: pointer;
  transition:
    background var(--imp-dur-instant) var(--imp-ease-out),
    color var(--imp-dur-instant) var(--imp-ease-out);
}
.imp-gal-seg-btn:hover {
  background: var(--imp-state-hover);
  color: var(--fg);
}
.imp-gal-seg-btn[aria-pressed="true"] {
  background: var(--imp-accent-container);
  color: var(--imp-on-accent-container);
  border-color: var(--imp-hairline-strong);
  font-weight: 600;
}
.imp-gal-seg-btn:focus-visible {
  outline: 2px solid var(--accent);
  outline-offset: 1px;
}
.imp-gal-body {
  display: flex;
  flex-direction: column;
  gap: var(--imp-space-5);
  padding: var(--imp-space-4);
  max-width: 1480px;
  width: 100%;
  margin: 0 auto;
  box-sizing: border-box;
}
.imp-gal-cat {
  display: flex;
  flex-direction: column;
  gap: var(--imp-space-3);
}
.imp-gal-cat-hdr {
  display: flex;
  flex-wrap: wrap;
  align-items: baseline;
  justify-content: space-between;
  gap: var(--imp-space-2);
  padding-bottom: var(--imp-space-1);
  border-bottom: 1px solid var(--imp-hairline);
}
.imp-gal-cat-title {
  margin: 0;
  font-size: var(--imp-fs-md);
  font-weight: 620;
  color: var(--fg);
}
.imp-gal-cat-desc {
  font-size: var(--imp-fs-xs);
  color: var(--muted);
}
.imp-gal-grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(min(100%, 420px), 1fr));
  gap: var(--imp-space-3);
  align-items: start;
}
.imp-gal-specimen {
  display: flex;
  flex-direction: column;
  gap: var(--imp-space-2);
  padding: var(--imp-space-3);
  border-radius: var(--imp-radius-lg);
  background: var(--imp-surface-base);
  border: 1px solid var(--imp-hairline);
  min-width: 0;
}
.imp-gal-specimen.is-wide {
  grid-column: 1 / -1;
}
.imp-gal-spec-hdr {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--imp-space-2);
  min-width: 0;
}
.imp-gal-spec-title {
  margin: 0;
  font-size: var(--imp-fs-sm);
  font-weight: 600;
  color: var(--fg);
}
.imp-gal-spec-tag {
  font-family: var(--imp-font-mono);
  font-size: var(--imp-fs-2xs);
  color: var(--muted);
  background: var(--imp-surface-low);
  border: 1px solid var(--imp-hairline);
  border-radius: var(--imp-radius-xs);
  padding: 2px 6px;
  white-space: nowrap;
}
.imp-gal-spec-desc {
  margin: 0;
  font-size: var(--imp-fs-xs);
  color: var(--muted);
}
.imp-gal-stage {
  display: flex;
  flex-direction: column;
  gap: var(--imp-space-2);
  padding: var(--imp-space-2);
  border-radius: var(--imp-radius-md);
  background: var(--imp-surface-low);
  border: 1px solid var(--imp-hairline);
  min-width: 0;
  position: relative;
}
.imp-gal-row {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--imp-space-2);
}
.imp-gal-icon-grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(76px, 1fr));
  gap: var(--imp-space-1);
}
.imp-gal-icon-cell {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: var(--imp-space-1);
  padding: var(--imp-space-1);
  border-radius: var(--imp-radius-sm);
  background: var(--imp-surface-base);
  border: 1px solid var(--imp-hairline);
  font-family: var(--imp-font-mono);
  font-size: var(--imp-fs-2xs);
  color: var(--muted);
  text-align: center;
  overflow: hidden;
  text-overflow: ellipsis;
}
.imp-gal-fab-box {
  position: relative;
  min-height: 68px;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--imp-space-2);
  padding: var(--imp-space-2) var(--imp-space-3);
}
.imp-gal-fab-box .imp-fab {
  position: static;
  inset: auto;
}
.imp-gal-toast-box {
  position: relative;
  min-height: 44px;
  display: flex;
  flex-direction: column;
  gap: var(--imp-space-2);
}
.imp-gal-toast-box .imp-toast {
  position: static;
  inset: auto;
}
.imp-gal-feed-box {
  height: 220px;
  overflow-y: auto;
  border-radius: var(--imp-radius-sm);
  background: var(--imp-surface-base);
  border: 1px solid var(--imp-hairline);
}
.imp-gal-msgfeed-box {
  display: flex;
  flex-direction: column;
  height: 280px;
  border-radius: var(--imp-radius-sm);
  background: var(--imp-surface-base);
  border: 1px solid var(--imp-hairline);
  overflow: hidden;
}
.imp-gal-motion-track {
  position: relative;
  height: 26px;
  border-radius: var(--imp-radius-pill);
  background: var(--imp-surface-base);
  border: 1px solid var(--imp-hairline);
  overflow: hidden;
  display: flex;
  align-items: center;
  padding: 0 var(--imp-space-2);
}
.imp-gal-motion-puck {
  width: 16px;
  height: 16px;
  border-radius: var(--imp-radius-pill);
  background: var(--accent);
}
.imp-gal-motion-label {
  margin-left: auto;
  font-family: var(--imp-font-mono);
  font-size: var(--imp-fs-2xs);
  color: var(--muted);
}
.imp-gal-shell.is-reduced-motion {
  --imp-dur-instant: 0ms;
  --imp-dur-fast: 0ms;
  --imp-dur-normal: 0ms;
  --imp-dur-slow: 0ms;
  --imp-dur-enter: 0ms;
  --imp-dur-exit: 0ms;
  --imp-dur-spring: 0ms;
}
/* Simultaneous hover-state inspection across interactive primitives */
.imp-gal-shell[data-gallery-state="hover"] .imp-gal-stage button:not(:disabled),
.imp-gal-shell[data-gallery-state="hover"] .imp-gal-stage .imp-chip:not(:disabled),
.imp-gal-shell[data-gallery-state="hover"] .imp-gal-stage .imp-card.is-interactive:not([aria-disabled="true"]),
.imp-gal-shell[data-gallery-state="hover"] .imp-gal-stage .imp-row,
.imp-gal-shell[data-gallery-state="hover"] .imp-gal-stage .imp-feed-item {
  background-color: var(--imp-state-hover);
  border-color: var(--imp-hairline-strong);
}
.imp-gal-shell[data-gallery-state="hover"] .imp-gal-stage .imp-btn-filled:not(:disabled) {
  background-color: var(--accent);
  filter: brightness(1.06);
}
/* Simultaneous focus-ring inspection across interactive primitives */
.imp-gal-shell[data-gallery-state="focus"] .imp-gal-stage button:not(:disabled),
.imp-gal-shell[data-gallery-state="focus"] .imp-gal-stage input:not(:disabled),
.imp-gal-shell[data-gallery-state="focus"] .imp-gal-stage select:not(:disabled),
.imp-gal-shell[data-gallery-state="focus"] .imp-gal-stage textarea:not(:disabled),
.imp-gal-shell[data-gallery-state="focus"] .imp-gal-stage [tabindex="0"]:not([aria-disabled="true"]) {
  outline: 2px solid var(--accent);
  outline-offset: 2px;
}
.imp-gal-swatches {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(118px, 1fr));
  gap: var(--imp-space-2);
}
.imp-gal-swatch {
  display: flex;
  flex-direction: column;
  gap: 2px;
  padding: var(--imp-space-2);
  border-radius: var(--imp-radius-md);
  border: 1px solid var(--imp-hairline-strong);
  font-family: var(--imp-font-mono);
  font-size: var(--imp-fs-2xs);
}
.imp-gal-type-list {
  display: flex;
  flex-direction: column;
  gap: var(--imp-space-1);
}
.imp-gal-type-row {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  gap: var(--imp-space-2);
  padding: var(--imp-space-1) var(--imp-space-2);
  border-radius: var(--imp-radius-sm);
  background: var(--imp-surface-base);
  border: 1px solid var(--imp-hairline);
}
.imp-gal-type-meta {
  font-family: var(--imp-font-mono);
  font-size: var(--imp-fs-2xs);
  color: var(--muted);
  font-variant-numeric: tabular-nums;
  white-space: nowrap;
}
.imp-gal-radii-row {
  display: flex;
  flex-wrap: wrap;
  gap: var(--imp-space-2);
}
.imp-gal-radius-chip {
  padding: var(--imp-space-1) var(--imp-space-2);
  background: var(--imp-surface-high);
  border: 1px solid var(--imp-hairline-strong);
  font-family: var(--imp-font-mono);
  font-size: var(--imp-fs-2xs);
  color: var(--fg);
}
`;

/** Inject the gallery stylesheet into `document.head` once. */
export function ensureGalleryStyles(): void {
  if (typeof document === 'undefined') return;
  if (document.getElementById(GALLERY_STYLE_ID)) return;
  const style = document.createElement('style');
  style.id = GALLERY_STYLE_ID;
  style.textContent = GALLERY_CSS;
  document.head.appendChild(style);
}
