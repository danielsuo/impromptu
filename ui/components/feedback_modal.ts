import {createBanner} from './banner';
import {createBugIconSvg} from './feedback_fab';
import {createPopup} from './popup';
import {showToast} from './toast';

const FEEDBACK_MODAL_STYLE_ID = 'imp-feedback-modal-css';
const MAX_FEEDBACK_ERRS = 25;

interface FeedbackErrorEntry {
  at: string;
  message: string;
}

const feedbackErrorRing: FeedbackErrorEntry[] = [];
let feedbackDiagInstalled = false;

/** Install window error/rejection listeners once for feedback diagnostics. */
export function installFeedbackDiagnostics(): void {
  if (feedbackDiagInstalled || typeof window === 'undefined') return;
  feedbackDiagInstalled = true;
  const push = (message: string): void => {
    feedbackErrorRing.push({
      at: new Date().toISOString(),
      message: message.slice(0, 400),
    });
    if (feedbackErrorRing.length > MAX_FEEDBACK_ERRS) {
      feedbackErrorRing.splice(0, feedbackErrorRing.length - MAX_FEEDBACK_ERRS);
    }
  };
  window.addEventListener('error', (ev: ErrorEvent) => {
    push(`error: ${ev.message || 'unknown'}`);
  });
  window.addEventListener('unhandledrejection', (ev: PromiseRejectionEvent) => {
    const reason =
      ev.reason instanceof Error
        ? ev.reason.message
        : String(ev.reason || 'rejection');
    push(`rejection: ${reason}`);
  });
}

installFeedbackDiagnostics();

const FEEDBACK_MODAL_CSS = `
  .w-fb-veil {
    z-index: var(--imp-z-feedback, 300);
    background: var(--imp-scrim);
  }
  html body:has(imp-popup[data-fb-modal="1"].is-open:not([hidden])) .w-omni-backdrop.is-open,
  html body:has(imp-popup[data-fb-modal="1"].is-open:not([hidden])) .imp-pet-popover:not([hidden]),
  html body:has(imp-popup[data-fb-modal="1"].is-open:not([hidden])) .mp-backdrop.is-open {
    opacity: 0;
    pointer-events: none;
  }
  .w-fb-veil[popover] {
    margin: 0;
    border: 0;
    width: auto;
    height: auto;
    max-width: none;
    max-height: none;
    overflow: visible;
  }
  .w-fb-sheet {
    width: min(720px, 92vw);
    max-height: min(92dvh, 980px);
  }
  @media (min-width: 960px) {
    .w-fb-sheet:has([data-fb-shot-expanded="1"]) {
      width: min(1040px, 94vw);
    }
  }
  .w-fb-sheet.is-drop-active {
    border-color: var(--accent);
    box-shadow: 0 0 0 2px var(--accent), var(--shadow-float);
  }
  .w-fb-hdr {
    padding: 12px 16px;
  }
  .w-fb-hdr-title {
    font-weight: 700;
    font-size: 13px;
    display: inline-flex;
    align-items: center;
    gap: 6px;
    flex: 1 1 auto;
    min-width: 0;
    overflow: hidden;
  }
  .w-fb-hdr-title .pill {
    font-weight: 500;
    flex: 0 1 auto;
    min-width: 0;
    max-width: 280px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .w-fb-hdr-title svg { width: 16px; height: 16px; display: block; flex-shrink: 0; }
  .w-fb-hdr [data-fb-close="1"] { flex-shrink: 0; }
  .w-fb-pane-wrap {
    display: flex;
    flex-direction: column;
    gap: 10px;
    height: 100%;
    min-height: 0;
    overflow: hidden;
  }
  .w-fb-pane-wrap.is-drop-active {
    outline: 2px dashed var(--accent);
    outline-offset: -4px;
    border-radius: 8px;
  }
  .w-fb-body {
    padding: 0;
    overflow: hidden;
    display: flex;
    flex-direction: column;
    min-height: 0;
    flex: 1;
  }
  .w-fb-compose-slot,
  .w-fb-triage-slot {
    display: flex;
    flex-direction: column;
    flex: 1;
    min-height: 0;
    overflow: hidden;
  }
  .w-fb-compose-slot[hidden],
  .w-fb-triage-slot[hidden] {
    display: none;
  }
  .w-fb-mode-switch {
    display: inline-flex;
    align-items: center;
    gap: 2px;
    padding: 2px;
    border-radius: 7px;
    background: var(--soft);
    border: 1px solid var(--bd);
    margin-right: 6px;
    flex-shrink: 0;
  }
  .w-fb-mode-btn {
    border: none;
    background: transparent;
    color: var(--muted);
    font-size: 11px;
    font-weight: 600;
    padding: 3px 8px;
    border-radius: 5px;
    cursor: pointer;
    line-height: 1.2;
  }
  .w-fb-mode-btn.is-active {
    background: var(--imp-surface-base, var(--surface));
    color: var(--fg);
    box-shadow: var(--shadow-border);
  }
  .w-fb-form {
    display: flex;
    flex-direction: column;
    flex: 1;
    min-height: 0;
    height: 100%;
  }
  .w-fb-scroll {
    padding: 14px 16px;
    overflow: auto;
    scrollbar-gutter: stable;
    display: flex;
    flex-direction: column;
    gap: 14px;
    min-height: 0;
    flex: 1;
  }
  .w-fb-field { display: flex; flex-direction: column; gap: 6px; flex-shrink: 0; }
  .w-fb-label {
    font-size: 11px;
    font-weight: 600;
    color: var(--muted);
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: 4px 8px;
  }
  .w-fb-input, .w-fb-textarea {
    width: 100%;
    min-width: 0;
    font: inherit;
    line-height: 1.45;
    color: var(--fg);
    background: var(--imp-surface-container-lowest, var(--surface));
    border: 1px solid var(--imp-hairline-strong, var(--bd));
    border-radius: 8px;
    padding: 8px 11px;
  }
  .w-fb-input:focus, .w-fb-textarea:focus {
    outline: none;
    border-color: var(--accent);
    box-shadow: 0 0 0 2px color-mix(in oklch, var(--accent) 22%, transparent);
  }
  .w-fb-hint-muted { font-weight: 400; color: var(--muted); font-size: var(--imp-fs-xs, 12px); }
  .w-fb-summary-ta { min-height: 38px; max-height: 96px; resize: none; overflow-y: auto; }
  .w-fb-textarea { min-height: 68px; resize: vertical; }
  .w-fb-shot-box {
    border: 1px solid var(--bd);
    border-radius: 8px;
    background: var(--bg);
    overflow: hidden;
    display: flex;
    flex-direction: column;
    flex-shrink: 0;
  }
  .w-fb-shot-hdr {
    display: flex;
    flex-wrap: nowrap;
    align-items: center;
    justify-content: space-between;
    gap: 6px;
    padding: 6px 10px;
    background: var(--soft);
    border-bottom: 1px solid var(--bd);
  }
  .w-fb-shot-actions {
    display: inline-flex;
    flex-wrap: nowrap;
    align-items: center;
    gap: 4px;
    margin-left: auto;
    flex-shrink: 0;
  }
  .w-fb-shot-box[data-fb-shot-expanded="0"] .w-fb-shot-hdr {
    border-bottom: none;
  }
  .w-fb-sr-only {
    position: absolute;
    width: 1px;
    height: 1px;
    padding: 0;
    margin: -1px;
    overflow: hidden;
    clip-path: inset(50%);
    white-space: nowrap;
    border: 0;
  }
  .w-fb-shot-icon-btn {
    min-width: 32px;
    width: 32px;
    height: 32px;
    padding: 0;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    flex-shrink: 0;
    border-radius: 6px;
    position: relative;
  }
  .w-fb-shot-icon-btn svg {
    width: 16px;
    height: 16px;
    display: block;
    pointer-events: none;
  }
  .w-fb-shot-icon-btn:hover,
  .w-fb-shot-icon-btn:focus-visible {
    border-color: var(--accent);
    background: var(--surface);
  }
  .w-fb-shot-icon-btn.is-danger:hover,
  .w-fb-shot-icon-btn.is-danger:focus-visible {
    color: var(--bad);
    border-color: color-mix(in oklch, var(--bad) 55%, transparent);
    background: color-mix(in oklch, var(--bad) 12%, transparent);
  }
  @media (pointer: coarse) {
    .w-fb-shot-icon-btn {
      min-width: 44px;
      width: 44px;
      height: 44px;
    }
  }
  .w-fb-shot-toggle {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font-weight: 600;
    font-size: 12px;
    background: transparent;
    border: none;
    padding: 2px 4px;
    color: var(--fg);
  }
  .w-fb-toolbar {
    display: flex;
    flex-wrap: nowrap;
    align-items: center;
    gap: 4px;
    padding: 5px 8px;
    min-height: 40px;
    overflow-x: auto;
    scrollbar-width: none;
    background: var(--surface);
    border-bottom: 1px solid var(--bd);
  }
  .w-fb-toolbar::-webkit-scrollbar { display: none; }
  .w-fb-group { display: inline-flex; align-items: center; gap: 4px; flex-shrink: 0; }
  .w-fb-tool-btn { font-size: 11px; padding: 3px 7px; }
  .w-fb-icon-btn {
    min-width: 30px;
    width: 30px;
    height: 30px;
    padding: 0;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    flex-shrink: 0;
    border-radius: 6px;
  }
  .w-fb-icon-btn svg {
    width: 16px;
    height: 16px;
    display: block;
  }
  .w-fb-icon-btn[disabled] {
    opacity: 0.4;
    cursor: default;
  }
  .w-fb-canvas-stage {
    position: relative;
    height: clamp(380px, 56dvh, 664px);
    min-height: 360px;
    max-height: min(68dvh, 720px);
    overflow: hidden;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: 8px;
    background: var(--bg);
    touch-action: none;
  }
  .w-fb-canvas-stage canvas {
    max-width: 100%;
    max-height: calc(100% - 2px);
    border-radius: 6px;
    border: 1px solid var(--bd);
    display: block;
    outline: none;
  }
  .w-fb-zoom-hud {
    position: absolute;
    right: 12px;
    bottom: 12px;
    z-index: 2;
    display: inline-flex;
    align-items: center;
    gap: 4px;
    padding: 4px 8px;
    border-radius: 999px;
    border: 1px solid var(--bd);
    background: color-mix(in oklab, var(--surface) 88%, transparent);
    color: var(--fg);
    font-size: 11px;
    font-weight: 600;
    font-variant-numeric: tabular-nums;
    cursor: pointer;
    box-shadow: var(--shadow-pane);
    touch-action: manipulation;
  }
  .w-fb-zoom-hud:hover {
    border-color: var(--accent);
  }
  .w-fb-zoom-hud[hidden] {
    display: none;
  }
  .w-fb-drop-hint {
    padding: 24px 14px;
    text-align: center;
    color: var(--muted);
    font-size: 12px;
  }
  .w-fb-banner {
    padding: 7px 10px;
    border-radius: 6px;
    font-size: 12px;
    border: 1px solid var(--bd);
    background: var(--soft);
  }
  .w-fb-banner.err { border-color: var(--bad); color: var(--bad); }
  .w-fb-banner.ok { border-color: var(--ok); }
  html[data-theme="light"] .w-fb-modal { color-scheme: light; }
  html[data-theme="dark"] .w-fb-modal { color-scheme: dark; }
  .w-fb-modal {
    border-radius: var(--imp-radius-lg, 10px);
    border: 1px solid var(--imp-hairline-strong, var(--bd));
    box-shadow: var(--shadow-float);
  }
  .w-fb-modal, .w-fb-body { scrollbar-width: thin; scrollbar-color: var(--bd) transparent; }
  @media (pointer: coarse), (max-width: 768px) {
    .w-fb-btn { min-height: var(--imp-touch-min, 44px); }
  }
  .w-fb-footer {
    display: flex;
    flex-wrap: nowrap;
    align-items: center;
    gap: 8px;
    padding: 10px 12px;
    background: var(--soft);
    border-top: 1px solid var(--bd);
    flex-shrink: 0;
    min-width: 0;
  }
  .w-fb-footer button {
    flex-shrink: 0;
    white-space: nowrap;
  }
  .w-fb-footer .pill {
    flex-shrink: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .w-fb-diag-label {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font-size: 12px;
    color: var(--muted);
    min-width: 0;
    flex-shrink: 1;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .w-fb-diag-label input[type="checkbox"] {
    flex-shrink: 0;
    padding: 0;
    margin: 0;
    width: 15px;
    height: 15px;
  }
  .w-fb-lbl-compact { display: none; }
  @media (max-width: 640px), (max-height: 600px) {
    .w-fb-veil { padding: 8px; }
    .w-fb-sheet { width: 100%; max-height: 94dvh; }
    .w-fb-scroll { padding: 10px 12px; gap: 8px; }
    .w-fb-textarea { min-height: 54px; }
    .w-fb-canvas-stage { height: clamp(180px, 40dvh, 280px); min-height: 180px; max-height: 44dvh; }
    .w-fb-canvas-stage canvas { max-width: 100%; max-height: 100%; }
  }
  @media (max-width: 540px) {
    .w-fb-hdr { padding: 10px 14px; }
    .w-fb-scroll { padding: 12px 14px; gap: 12px; }
    .w-fb-shot-hdr { gap: 6px; padding: 6px 8px; }
    .w-fb-shot-toggle { justify-content: flex-start; min-width: 0; white-space: nowrap; }
    .w-fb-footer { padding: 10px 14px; gap: 8px; }
    .w-fb-footer button { padding: 5px 9px; font-size: 12px; }
    .w-fb-footer .pill { max-width: 72px; font-size: 10px; padding: 1px 4px; }
    .w-fb-diag-label { font-size: 11px; gap: 4px; }
    .w-fb-lbl-full { display: none; }
    .w-fb-lbl-compact { display: inline; }
  }
  @media (prefers-reduced-motion: reduce) {
    .w-fb-veil, .w-fb-sheet { transition: none; transform: none; }
  }
`;

/** Inject scoped feedback modal CSS once into document.head. */
export function ensureFeedbackModalStyles(): void {
  if (
    typeof document === 'undefined' ||
    document.getElementById(FEEDBACK_MODAL_STYLE_ID)
  ) {
    return;
  }
  const style = document.createElement('style');
  style.id = FEEDBACK_MODAL_STYLE_ID;
  style.textContent = FEEDBACK_MODAL_CSS;
  document.head.appendChild(style);
}

/**
 * Resolve the core IMP helper bridge when mounted inside the Impromptu UI.
 * @return {?ImpApi} Global IMP API if available.
 */
function getImpApi(): ImpApi | null {
  return typeof window !== 'undefined' && window.IMP ? window.IMP : null;
}

/**
 * Locate the newest rendered `<imp-toast>` DOM node matching `expectedText`.
 * @param {string} expectedText Exact toast text to match.
 * @return {?HTMLElement} Matching toast element if present.
 */
function findFeedbackToastEl(expectedText: string): HTMLElement | null {
  if (typeof document === 'undefined') return null;
  for (const sel of [
    '#floatingLayer [data-widget-kind="toast"] .w-toast-stack imp-toast',
    '#imp-toast-stack imp-toast',
  ]) {
    const nodes = document.querySelectorAll<HTMLElement>(sel);
    for (let i = nodes.length - 1; i >= 0; i--) {
      if (nodes[i].textContent === expectedText) return nodes[i];
    }
  }
  return null;
}

/**
 * Show a dashboard toast notification via IMP.toast or IMP_COMPONENTS.showToast.
 * @param {string} text Toast text.
 * @param {string=} level Severity level ('info' | 'ok' | 'warn' | 'err').
 * @param {number=} durationMs Auto-dismiss duration in milliseconds.
 * @param {string=} fbState Feedback lifecycle tag stored on `data-fb-toast`.
 * @return {?HTMLElement} Created toast element if found in DOM.
 */
function notifyFeedbackToast(
  text: string,
  level: ToastLevel = 'info',
  durationMs?: number,
  fbState: string = level,
): HTMLElement | null {
  const imp = getImpApi();
  if (imp && typeof imp.toast === 'function') {
    imp.toast(text, level, durationMs);
  } else {
    showToast(text, level, durationMs);
  }
  const toastEl = findFeedbackToastEl(text);
  if (toastEl) {
    toastEl.dataset.fbToast = fbState;
  }
  return toastEl;
}

/**
 * Replace an in-flight feedback toast in-place with the final ok/err toast.
 * @param {?HTMLElement} pendingEl Pending toast node to dismiss synchronously.
 * @param {string} text Final toast message.
 * @param {string} level Final severity level ('ok' | 'err').
 * @param {number} durationMs Auto-dismiss duration in milliseconds.
 */
function finishFeedbackToast(
  pendingEl: HTMLElement | null,
  text: string,
  level: 'ok' | 'err',
  durationMs: number,
): void {
  const replaced = Boolean(pendingEl && pendingEl.isConnected);
  if (pendingEl && pendingEl.isConnected) {
    if (pendingEl.parentElement?.id === 'imp-toast-stack') {
      pendingEl.remove();
    } else {
      pendingEl.click();
    }
  }
  const nextEl = notifyFeedbackToast(text, level, durationMs, level);
  if (nextEl && replaced) {
    nextEl.dataset.fbMorphed = '1';
  }
}

/**
 * Create the header bug icon SVG via shared feedback_fab helper or fallback path.
 * @return {!SVGSVGElement} Bug icon SVG element.
 */
function buildModalBugIcon(): SVGSVGElement {
  return createBugIconSvg();
}

type ShotActionKind = 'capture' | 'grab' | 'attach' | 'clear';

/**
 * Create a compact 16x16 inline SVG icon for screenshot header actions.
 * @param {string} kind Action kind ('capture' | 'grab' | 'attach' | 'clear').
 * @return {!SVGSVGElement} Action icon SVG element.
 */
function buildShotActionSvg(kind: ShotActionKind): SVGSVGElement {
  const ns = 'http://www.w3.org/2000/svg';
  const svg = document.createElementNS(ns, 'svg');
  svg.setAttribute('viewBox', '0 0 24 24');
  svg.setAttribute('fill', 'none');
  svg.setAttribute('stroke', 'currentColor');
  svg.setAttribute('stroke-width', '1.8');
  svg.setAttribute('stroke-linecap', 'round');
  svg.setAttribute('stroke-linejoin', 'round');
  svg.setAttribute('aria-hidden', 'true');
  const addPath = (d: string): void => {
    const p = document.createElementNS(ns, 'path');
    p.setAttribute('d', d);
    svg.appendChild(p);
  };
  const addCircle = (cx: string, cy: string, r: string): void => {
    const c = document.createElementNS(ns, 'circle');
    c.setAttribute('cx', cx);
    c.setAttribute('cy', cy);
    c.setAttribute('r', r);
    svg.appendChild(c);
  };
  const addRect = (
    x: string,
    y: string,
    w: string,
    h: string,
    rx: string,
  ): void => {
    const r = document.createElementNS(ns, 'rect');
    r.setAttribute('x', x);
    r.setAttribute('y', y);
    r.setAttribute('width', w);
    r.setAttribute('height', h);
    r.setAttribute('rx', rx);
    svg.appendChild(r);
  };
  if (kind === 'capture') {
    addPath(
      'M23 19a2 2 0 0 1-2 2H3a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h4l2-3h6l2 3h4a2 2 0 0 1 2 2z',
    );
    addCircle('12', '13', '4');
  } else if (kind === 'grab') {
    addRect('2', '3', '20', '14', '2');
    addPath('M8 21h8');
    addPath('M12 17v4');
  } else if (kind === 'attach') {
    addRect('3', '3', '18', '18', '2');
    addCircle('8.5', '8.5', '1.5');
    addPath('m21 15-5-5L5 21');
  } else {
    addPath('M3 6h18');
    addPath('M19 6v14a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V6');
    addPath('M8 6V4a2 2 0 0 1 2-2h4a2 2 0 0 1 2 2v2');
    addPath('M10 11v6');
    addPath('M14 11v6');
  }
  return svg;
}

/**
 * Convert screenshot header buttons into compact inline SVG icon buttons with sr-only labels.
 * @param {!HTMLElement} shotBox Root `.w-fb-shot-box` element.
 */
function iconizeShotBoxActions(shotBox: HTMLElement): void {
  const actionsEl = shotBox.querySelector<HTMLElement>('.w-fb-shot-actions');
  if (!actionsEl) return;
  let applying = false;
  const apply = (): void => {
    if (applying) return;
    applying = true;
    try {
      const specs: Array<{
        sel: string;
        kind: ShotActionKind;
        fallback: string;
      }> = [
        {
          sel: '[data-fb-capture="1"]',
          kind: 'capture',
          fallback: 'Retake Viewport',
        },
        {sel: '[data-fb-screen="1"]', kind: 'grab', fallback: 'Grab Screen'},
        {sel: '[data-fb-upload="1"]', kind: 'attach', fallback: 'Attach Image'},
        {sel: '[data-fb-clear-shot="1"]', kind: 'clear', fallback: 'Remove'},
      ];
      for (const sp of specs) {
        const btn = actionsEl.querySelector<HTMLButtonElement>(sp.sel);
        if (!btn) continue;
        const label =
          btn.querySelector('.w-fb-sr-only')?.textContent?.trim() ||
          btn.getAttribute('aria-label')?.trim() ||
          btn.textContent?.trim() ||
          sp.fallback;
        btn.classList.add('w-fb-shot-icon-btn');
        if (sp.kind === 'clear') btn.classList.add('is-danger');
        btn.setAttribute('aria-label', label);
        btn.setAttribute('title', label);
        if (btn.dataset.fbIconized === '1' && btn.querySelector('svg')) {
          continue;
        }
        btn.textContent = '';
        btn.appendChild(buildShotActionSvg(sp.kind));
        const sr = document.createElement('span');
        sr.className = 'w-fb-sr-only';
        sr.textContent = label;
        btn.appendChild(sr);
        btn.dataset.fbIconized = '1';
      }
    } finally {
      applying = false;
    }
  };
  apply();
  if (typeof MutationObserver === 'function') {
    const obs = new MutationObserver(() => apply());
    obs.observe(actionsEl, {
      childList: true,
      characterData: true,
      subtree: true,
    });
  }
}

/**
 * Normalize optional pane/widget context to non-empty structured fields.
 * @param {?FeedbackPaneContext=} pane Raw pane context.
 * @return {?FeedbackPaneContext} Cleaned pane context or null.
 */
function cleanPaneContext(
  pane?: FeedbackPaneContext | null,
): FeedbackPaneContext | null {
  if (!pane) return null;
  const out: FeedbackPaneContext = {
    pane_id: pane.pane_id || '',
    widget: pane.widget || '',
  };
  if (pane.title) out.title = pane.title;
  if (pane.window) out.window = pane.window;
  if (pane.window_id) out.window_id = pane.window_id;
  if (pane.plugin_id) out.plugin_id = pane.plugin_id;
  return out;
}

/**
 * Collect runtime UI context and recent client errors for feedback reports.
 * @param {?TmuxWidgetContext} ctx Widget context.
 * @param {?FeedbackPaneContext=} pane Optional scoped pane/widget context.
 * @return {!Object} Context payload.
 */
function gatherFeedbackContext(
  ctx?: TmuxWidgetContext | null,
  pane?: FeedbackPaneContext | null,
): Record<string, unknown> {
  const st = getImpApi()?.state?.();
  const cleanPane = cleanPaneContext(pane);
  const out: Record<string, unknown> = {
    url:
      typeof window !== 'undefined'
        ? window.location.pathname + window.location.search
        : '',
    store_id: st?.active_store_id || '',
    window:
      cleanPane?.window ||
      cleanPane?.window_id ||
      ctx?.win?.name ||
      ctx?.win?.id ||
      '',
    viewport: `${window.innerWidth || 0}x${window.innerHeight || 0}`,
    user_agent: typeof navigator !== 'undefined' ? navigator.userAgent : '',
    errors: feedbackErrorRing.slice(-10),
    captured_at: new Date().toISOString(),
    scope: cleanPane ? 'pane' : 'viewport',
  };
  if (cleanPane) out.pane = cleanPane;
  return out;
}

interface FeedbackDraftSnapshot {
  title: string;
  body: string;
  includeDiag: boolean;
  pane: FeedbackPaneContext | null;
  targetEl: HTMLElement | null;
  shotUrl: string | null;
  ops: FeedbackDrawOp[];
}

class FeedbackComposer {
  private hostEl: HTMLElement;
  private ctx: TmuxWidgetContext | null;
  private pane: FeedbackPaneContext | null;
  private opts: FeedbackComposerOptions;
  private editor: FeedbackCanvasEditor;
  private title = '';
  private body = '';
  private includeDiag = true;
  private restoredFailedDraft = false;
  private resetGen = 0;
  private banner: {
    kind: 'ok' | 'err' | 'info';
    text: string;
    showDownload?: boolean;
  } | null = null;
  private winAbort = new AbortController();

  constructor(
    hostEl: HTMLElement,
    ctx?: TmuxWidgetContext | null,
    opts: FeedbackComposerOptions = {},
  ) {
    this.hostEl = hostEl;
    this.ctx = ctx ?? null;
    this.pane = null;
    this.opts = opts;
    this.editor = new FeedbackCanvasEditor(
      Boolean(opts.isModal),
      () => {
        if (!this.isClosingModal()) this.render();
      },
      (msg) => {
        this.banner = {kind: 'err', text: msg};
        if (!this.isClosingModal()) this.render();
      },
    );
    this.setTarget(opts.targetEl, opts.pane);
    this.bindHostEvents();
    this.bindWindowEvents();
    this.render();
    if (opts.autoCapture) {
      void this.editor.runAutoCapture(false);
    }
  }

  setContext(ctx?: TmuxWidgetContext | null): void {
    this.ctx = ctx ?? null;
  }

  setTarget(
    targetEl?: HTMLElement | null,
    pane?: FeedbackPaneContext | null,
  ): void {
    const nextPane = cleanPaneContext(pane);
    if (this.restoredFailedDraft) {
      if (!targetEl && !pane) return;
      const sameScope = nextPane
        ? Boolean(this.pane) &&
          nextPane.pane_id === this.pane?.pane_id &&
          nextPane.widget === this.pane?.widget
        : !this.pane && (targetEl ?? null) === this.editor.targetEl;
      if (!sameScope) this.restoredFailedDraft = false;
    }
    this.pane = nextPane;
    this.editor.targetEl = targetEl ?? null;
    const pid = this.pane?.pane_id;
    this.editor.targetResolver = this.pane
      ? () =>
          pid
            ? document.querySelector<HTMLElement>(
                `#stage .pane[data-pane-id="${CSS.escape(pid)}"]`,
              )
            : null
      : null;
  }

  prepareForOpen(autoCapture = true): void {
    const openGen = (this.resetGen += 1);
    if (this.restoredFailedDraft) {
      this.restoredFailedDraft = false;
      this.editor.shotExpanded = false;
      this.render();
      return;
    }
    this.banner = null;
    this.editor.shotExpanded = false;
    if (autoCapture) {
      this.editor.reset();
      this.editor.capturing = true;
    }
    const capGen = this.editor.captureGen;
    this.render();
    if (autoCapture) {
      const startCapture = (): void => {
        if (
          this.resetGen !== openGen ||
          this.editor.captureGen !== capGen ||
          !this.isLive()
        ) {
          return;
        }
        void this.editor.runAutoCapture(false);
      };
      if (typeof requestAnimationFrame === 'function') {
        requestAnimationFrame(() => {
          window.setTimeout(startCapture, 480);
        });
      } else {
        startCapture();
      }
    }
  }

  private clearStateOnly(): void {
    this.title = '';
    this.body = '';
    this.restoredFailedDraft = false;
    this.banner = null;
    this.editor.reset();
  }

  private isClosingModal(): boolean {
    if (!this.opts.isModal || this.isLive()) return false;
    const popup = this.hostEl.closest('imp-popup');
    return Boolean(popup && !popup.hasAttribute('hidden'));
  }

  private scheduleRenderWhenHidden(gen: number, skipIfRestored = false): void {
    const popup = this.hostEl.closest('imp-popup') as ImpPopupElement | null;
    if (popup && typeof popup.waitForClose === 'function') {
      void popup.waitForClose().then(() => {
        if (
          this.resetGen === gen &&
          !this.isLive() &&
          (!skipIfRestored || !this.restoredFailedDraft)
        ) {
          this.render();
        }
      });
    } else if (!this.isClosingModal()) {
      this.render();
    }
  }

  private dismissAndReset(): void {
    if (!this.opts.isModal) {
      this.reset();
      if (this.opts.onClose) this.opts.onClose();
      return;
    }
    const gen = ++this.resetGen;
    this.clearStateOnly();
    if (this.opts.onClose) this.opts.onClose();
    this.scheduleRenderWhenHidden(gen, true);
  }

  reset(): void {
    this.resetGen += 1;
    this.clearStateOnly();
    this.render();
  }

  triggerAutoCapture(): void {
    void this.editor.runAutoCapture(true);
  }

  focusTitle(): void {
    const el = this.hostEl.querySelector<HTMLTextAreaElement>(
      '[data-fb-title="1"]',
    );
    el?.focus();
  }

  destroy(): void {
    this.winAbort.abort();
  }

  private isLive(): boolean {
    if (!this.hostEl.isConnected) return false;
    return this.opts.isActive ? this.opts.isActive() : true;
  }

  private isKeyboardOwner(): boolean {
    if (!this.isLive()) return false;
    if (this.opts.isModal) return true;
    return this.hostEl.contains(document.activeElement);
  }

  private bindHostEvents(): void {
    const sig = this.winAbort.signal;
    const dropEl = this.hostEl.closest<HTMLElement>('.w-fb-body') ?? this.hostEl;
    dropEl.addEventListener(
      'dragover',
      (ev: DragEvent) => {
        if (this.opts.isActive && !this.opts.isActive()) return;
        if (ev.dataTransfer?.types?.includes('Files')) {
          ev.preventDefault();
          dropEl.classList.add('is-drop-active');
        }
      },
      {signal: sig},
    );
    dropEl.addEventListener(
      'dragleave',
      () => {
        dropEl.classList.remove('is-drop-active');
      },
      {signal: sig},
    );
    dropEl.addEventListener(
      'drop',
      (ev: DragEvent) => {
        dropEl.classList.remove('is-drop-active');
        if (this.opts.isActive && !this.opts.isActive()) return;
        const file = ev.dataTransfer?.files?.[0];
        if (file && file.type.startsWith('image/')) {
          ev.preventDefault();
          this.banner = null;
          void this.editor.attachFile(file);
        }
      },
      {signal: sig},
    );
    dropEl.addEventListener(
      'paste',
      (ev: ClipboardEvent) => {
        if (this.opts.isActive && !this.opts.isActive()) return;
        const items = ev.clipboardData?.items;
        if (!items) return;
        for (const item of Array.from(items)) {
          if (item.type.startsWith('image/')) {
            const f = item.getAsFile();
            if (f) {
              ev.preventDefault();
              this.banner = null;
              void this.editor.attachFile(f);
              break;
            }
          }
        }
      },
      {signal: sig},
    );
  }

  private bindWindowEvents(): void {
    const sig = this.winAbort.signal;
    window.addEventListener(
      'keydown',
      (ev: KeyboardEvent) => {
        if (!this.isKeyboardOwner() || ev.defaultPrevented || ev.isComposing) {
          return;
        }
        const active = document.activeElement;
        const typing = isFeedbackTypingEl(active);

        if (
          (ev.metaKey || ev.ctrlKey) &&
          !ev.shiftKey &&
          !ev.altKey &&
          ev.key.toLowerCase() === 'z'
        ) {
          if (!typing && this.editor.undoOp()) {
            ev.preventDefault();
            ev.stopPropagation();
          }
          return;
        }

        if (
          (ev.code === 'Space' || ev.key === ' ') &&
          !typing &&
          this.editor.shotImg &&
          this.editor.shotExpanded
        ) {
          ev.preventDefault();
          this.editor.setSpaceHeld(true);
          return;
        }

        const isEnter =
          ev.key === 'Enter' ||
          ev.code === 'Enter' ||
          ev.code === 'NumpadEnter' ||
          ev.keyCode === 13;
        if (isEnter) {
          if (ev.metaKey || ev.ctrlKey) {
            ev.preventDefault();
            ev.stopPropagation();
            this.submitFeedback();
            return;
          }
          if (!ev.shiftKey && !ev.altKey) {
            const tag = active ? active.tagName : '';
            if (
              tag !== 'TEXTAREA' &&
              tag !== 'BUTTON' &&
              tag !== 'SELECT' &&
              tag !== 'A'
            ) {
              ev.preventDefault();
              ev.stopPropagation();
              this.submitFeedback();
              return;
            }
          }
        }
      },
      {signal: sig},
    );
    window.addEventListener(
      'keyup',
      (ev: KeyboardEvent) => {
        if (ev.code === 'Space' || ev.key === ' ') {
          if (this.editor.spaceHeld) ev.preventDefault();
          this.editor.setSpaceHeld(false);
        }
      },
      {signal: sig},
    );
    window.addEventListener(
      'blur',
      () => {
        this.editor.setSpaceHeld(false);
      },
      {signal: sig},
    );
    window.addEventListener(
      'resize',
      () => {
        if (this.isLive() && this.editor.shotImg) this.editor.redrawCanvas();
      },
      {signal: sig},
    );
  }

  private buildContext(): Record<string, unknown> {
    const cleanPane = cleanPaneContext(this.pane);
    return this.includeDiag
      ? gatherFeedbackContext(this.ctx, cleanPane)
      : cleanPane
        ? {scope: 'pane', pane: cleanPane}
        : {};
  }

  private exportImagesFast(): Array<{name: string; data_url: string}> {
    const name =
      this.pane || this.editor.targetEl
        ? 'pane-screenshot.png'
        : 'screenshot.png';
    if (
      this.editor.shotImg &&
      this.editor.ops.length === 0 &&
      this.editor.shotUrl?.startsWith('data:image/')
    ) {
      return [{name, data_url: this.editor.shotUrl}];
    }
    try {
      return this.editor.exportImages();
    } catch {
      if (this.editor.shotUrl?.startsWith('data:image/')) {
        return [{name, data_url: this.editor.shotUrl}];
      }
      return [];
    }
  }

  private restoreFailedDraft(
    draft: FeedbackDraftSnapshot,
    bannerText: string,
  ): void {
    if (this.winAbort.signal.aborted) return;
    if (this.title.trim() || this.body.trim() || this.editor.shotUrl) return;
    const gen = ++this.resetGen;
    this.title = draft.title;
    this.body = draft.body;
    this.includeDiag = draft.includeDiag;
    this.restoredFailedDraft = false;
    this.setTarget(draft.targetEl, draft.pane);
    this.banner = {kind: 'err', text: bannerText, showDownload: true};
    this.restoredFailedDraft = true;
    if (draft.shotUrl) {
      this.editor.loadShotUrl(draft.shotUrl, false);
      this.editor.ops = draft.ops.map((op) =>
        op.kind === 'pen' ? {...op, pts: op.pts.map((p) => ({...p}))} : {...op},
      );
    }
    if (this.isClosingModal()) {
      this.scheduleRenderWhenHidden(gen, false);
    } else {
      this.render();
    }
  }

  private submitFeedback(): void {
    if (!this.isLive()) return;
    const trimmedTitle = this.title.trim();
    if (!trimmedTitle) {
      this.banner = {kind: 'err', text: 'Please enter a short summary title.'};
      this.render();
      this.focusTitle();
      return;
    }
    const imp = getImpApi();
    if (!imp) {
      this.banner = {
        kind: 'err',
        text: 'Feedback API unavailable. Download the bundle instead.',
        showDownload: true,
      };
      this.render();
      return;
    }
    const draftSnapshot: FeedbackDraftSnapshot = {
      title: this.title,
      body: this.body,
      includeDiag: this.includeDiag,
      pane: this.pane ? {...this.pane} : null,
      targetEl: this.editor.targetEl,
      shotUrl: this.editor.shotUrl,
      ops: this.editor.ops.map((op) =>
        op.kind === 'pen' ? {...op, pts: op.pts.map((p) => ({...p}))} : {...op},
      ),
    };
    const activeStoreId = imp.state?.()?.active_store_id;
    const storeId =
      typeof activeStoreId === 'string' && activeStoreId.trim()
        ? activeStoreId.trim()
        : undefined;
    const payload = {
      title: trimmedTitle,
      body: this.body.trim(),
      images: this.exportImagesFast(),
      context: this.buildContext(),
      ...(storeId ? {store_id: storeId} : {}),
    };

    // Dismiss modal immediately (0ms) so the user is never blocked on network/subprocess I/O,
    // keeping visible modal DOM intact during exit animation and morphing the toast in-place.
    this.dismissAndReset();
    const FEEDBACK_API_TIMEOUT_MS = 35_000;
    const pendingToastEl = notifyFeedbackToast(
      'Sending feedback…',
      'info',
      FEEDBACK_API_TIMEOUT_MS,
      'pending',
    );

    const apiOpts: ApiRequestOptions & {skipStateRefresh?: boolean} = {
      method: 'POST',
      body: payload,
      timeoutMs: FEEDBACK_API_TIMEOUT_MS,
      skipStateRefresh: true,
    };
    const submitUrl = storeId
      ? `/api/feedback?store_id=${encodeURIComponent(storeId)}`
      : '/api/feedback';
    void imp
      .api<{ok?: boolean; error?: string}>(submitUrl, apiOpts)
      .then((res) => {
        if (res.ok && res.data?.ok) {
          finishFeedbackToast(pendingToastEl, 'Feedback sent', 'ok', 4000);
          if (typeof window !== 'undefined') {
            window.dispatchEvent(
              new CustomEvent('imp:feedback-saved', {detail: res.data}),
            );
          }
          return;
        }
        const err =
          res.data?.error ||
          (res.status ? `Request failed (${res.status})` : 'Network error');
        this.restoreFailedDraft(
          draftSnapshot,
          `Could not send feedback: ${err}`,
        );
        finishFeedbackToast(
          pendingToastEl,
          `Feedback failed: ${err}`,
          'err',
          6000,
        );
      })
      .catch((err: unknown) => {
        const msg =
          err instanceof Error ? err.message : String(err || 'network error');
        this.restoreFailedDraft(
          draftSnapshot,
          `Could not send feedback: ${msg}`,
        );
        finishFeedbackToast(
          pendingToastEl,
          `Feedback failed: ${msg}`,
          'err',
          6000,
        );
      });
  }

  private downloadBundle(): void {
    const payload = {
      title: this.title.trim() || 'Feedback',
      body: this.body.trim(),
      context: this.buildContext(),
      exported_at: new Date().toISOString(),
    };
    const jsonBlob = new Blob([JSON.stringify(payload, null, 2)], {
      type: 'application/json',
    });
    const a = document.createElement('a');
    a.href = URL.createObjectURL(jsonBlob);
    a.download = `impromptu-feedback-${Date.now()}.json`;
    a.click();
    URL.revokeObjectURL(a.href);
    const png = this.editor.exportPngDataUrl();
    if (png) {
      const imgA = document.createElement('a');
      imgA.href = png;
      imgA.download = `impromptu-screenshot-${Date.now()}.png`;
      imgA.click();
    }
    this.dismissAndReset();
    notifyFeedbackToast('Feedback bundle downloaded', 'ok');
  }

  private syncSummaryHeight(titleInp: HTMLTextAreaElement): void {
    if (!titleInp.value) {
      if (titleInp.style.height) titleInp.style.height = '';
      return;
    }
    titleInp.style.height = 'auto';
    if (titleInp.scrollHeight > 0) {
      titleInp.style.height = `${Math.min(titleInp.scrollHeight, 96)}px`;
    }
  }

  private renderFields(scrollEl: HTMLElement): {
    titleInp: HTMLTextAreaElement;
    bodyTa: HTMLTextAreaElement;
  } {
    const titleField = document.createElement('div');
    titleField.className = 'w-fb-field';
    const titleLbl = document.createElement('div');
    titleLbl.className = 'w-fb-label';
    const titleTxt = document.createElement('span');
    titleTxt.textContent = 'Summary';
    titleLbl.appendChild(titleTxt);

    const titleInp = document.createElement('textarea');
    titleInp.rows = 1;
    titleInp.className = 'w-fb-input w-fb-summary-ta';
    titleInp.setAttribute('data-fb-title', '1');
    titleInp.setAttribute('data-fb-focus', 'title');
    titleInp.enterKeyHint = 'send';
    titleInp.setAttribute('enterkeyhint', 'send');
    titleInp.setAttribute('autocomplete', 'off');
    titleInp.placeholder = 'Short summary of what happened';
    titleInp.value = this.title;
    let lastShiftEnter = false;
    titleInp.oninput = () => {
      this.title = titleInp.value;
      this.syncSummaryHeight(titleInp);
      const sb = this.hostEl.querySelector<HTMLButtonElement>(
        '[data-fb-submit="1"]',
      );
      if (sb) sb.disabled = !this.title.trim();
    };
    titleInp.onkeydown = (ev: KeyboardEvent) => {
      const isEnter =
        ev.key === 'Enter' ||
        ev.code === 'Enter' ||
        ev.code === 'NumpadEnter' ||
        ev.keyCode === 13;
      lastShiftEnter = isEnter && ev.shiftKey;
      if (isEnter && !ev.shiftKey && !ev.altKey && !ev.isComposing) {
        ev.preventDefault();
        ev.stopPropagation();
        this.submitFeedback();
      }
    };
    titleInp.addEventListener('beforeinput', (ev: InputEvent) => {
      if (
        !lastShiftEnter &&
        (ev.inputType === 'insertLineBreak' ||
          ev.inputType === 'insertParagraph')
      ) {
        ev.preventDefault();
        this.submitFeedback();
      }
      lastShiftEnter = false;
    });
    titleField.append(titleLbl, titleInp);
    scrollEl.appendChild(titleField);

    const bodyField = document.createElement('div');
    bodyField.className = 'w-fb-field';
    const bodyLbl = document.createElement('div');
    bodyLbl.className = 'w-fb-label';
    const bodyName = document.createElement('span');
    bodyName.textContent = 'Details';
    const bodyHint = document.createElement('span');
    bodyHint.className = 'w-fb-hint-muted';
    bodyHint.textContent = 'Drop or paste an image';
    bodyLbl.append(bodyName, bodyHint);

    const bodyTa = document.createElement('textarea');
    bodyTa.className = 'w-fb-textarea';
    bodyTa.setAttribute('data-fb-body', '1');
    bodyTa.setAttribute('data-fb-focus', 'body');
    bodyTa.placeholder =
      'Steps to reproduce, expected vs. actual behavior, or suggestions...';
    bodyTa.value = this.body;
    bodyTa.oninput = () => {
      this.body = bodyTa.value;
    };
    bodyTa.onkeydown = (ev: KeyboardEvent) => {
      const isEnter =
        ev.key === 'Enter' ||
        ev.code === 'Enter' ||
        ev.code === 'NumpadEnter' ||
        ev.keyCode === 13;
      if ((ev.metaKey || ev.ctrlKey) && isEnter && !ev.isComposing) {
        ev.preventDefault();
        ev.stopPropagation();
        this.submitFeedback();
      }
    };
    bodyField.append(bodyLbl, bodyTa);
    scrollEl.appendChild(bodyField);
    return {titleInp, bodyTa};
  }

  private mkResponsiveBtn(
    fullLabel: string,
    compactLabel: string,
    attrs: Record<string, string | null | undefined>,
    type: 'button' | 'submit',
    onClick?: (e: MouseEvent) => void,
  ): HTMLButtonElement {
    const btn = document.createElement('button');
    btn.type = type;
    for (const [k, v] of Object.entries(attrs)) {
      if (v != null) btn.setAttribute(k, v);
    }
    const full = document.createElement('span');
    full.className = 'w-fb-lbl-full';
    full.textContent = fullLabel;
    const compact = document.createElement('span');
    compact.className = 'w-fb-lbl-compact';
    compact.textContent = compactLabel;
    btn.append(full, compact);
    if (onClick) btn.onclick = onClick;
    return btn;
  }

  private renderFooter(formEl: HTMLElement): void {
    const footer = document.createElement('div');
    footer.className = 'w-fb-footer';
    const diagId = 'imp-fb-diag-chk';
    const diagWrap = document.createElement('label');
    diagWrap.className = 'w-fb-diag-label';
    diagWrap.htmlFor = diagId;
    const diagChk = document.createElement('input');
    diagChk.type = 'checkbox';
    diagChk.id = diagId;
    diagChk.setAttribute('data-fb-diag', '1');
    diagChk.checked = this.includeDiag;
    diagChk.onchange = () => {
      this.includeDiag = diagChk.checked;
    };
    diagWrap.append(diagChk, 'Include UI context');
    footer.appendChild(diagWrap);

    const spacer = document.createElement('span');
    spacer.className = 'spacer';
    footer.appendChild(spacer);
    footer.appendChild(
      this.mkResponsiveBtn(
        'Download Bundle',
        'Bundle',
        {'data-fb-download': '1'},
        'button',
        () => this.downloadBundle(),
      ),
    );
    const submitBtn = this.mkResponsiveBtn(
      'Send Feedback',
      'Send',
      {class: 'active', 'data-fb-submit': '1'},
      'submit',
    );
    submitBtn.disabled = !this.title.trim();
    footer.appendChild(submitBtn);
    formEl.appendChild(footer);
  }

  private render(): void {
    const activeTag = document.activeElement?.getAttribute('data-fb-focus');
    this.hostEl.innerHTML = '';

    const formEl = document.createElement('form');
    formEl.className = 'w-fb-form';
    formEl.setAttribute('data-fb-form', '1');
    formEl.noValidate = true;
    formEl.onsubmit = (ev: SubmitEvent) => {
      ev.preventDefault();
      ev.stopPropagation();
      this.submitFeedback();
    };

    const scrollEl = document.createElement('div');
    scrollEl.className = 'w-fb-scroll';

    if (this.banner) {
      const tone = this.banner.kind === 'err' ? 'bad' : this.banner.kind;
      const bannerEl = createBanner({
        tone,
        message: this.banner.text,
        actionLabel: this.banner.showDownload ? 'Download Bundle' : undefined,
        onAction: this.banner.showDownload
          ? () => this.downloadBundle()
          : undefined,
      });
      bannerEl.setAttribute('data-fb-banner', this.banner.kind);
      bannerEl.setAttribute('role', 'status');
      scrollEl.appendChild(bannerEl);
    }

    const {titleInp, bodyTa} = this.renderFields(scrollEl);
    const shotBox = this.editor.renderShotBox();
    iconizeShotBoxActions(shotBox);
    scrollEl.appendChild(shotBox);
    formEl.appendChild(scrollEl);
    this.renderFooter(formEl);
    this.hostEl.appendChild(formEl);
    if (this.title) {
      this.syncSummaryHeight(titleInp);
      if (typeof requestAnimationFrame === 'function') {
        requestAnimationFrame(() => this.syncSummaryHeight(titleInp));
      }
    }

    if (activeTag === 'title') titleInp.focus();
    else if (activeTag === 'body') bodyTa.focus();
    else if (activeTag === 'canvas') {
      this.hostEl
        .querySelector<HTMLCanvasElement>('[data-fb-canvas="1"]')
        ?.focus({preventScroll: true});
    }
  }
}

/**
 * Mount a standalone feedback composer inside an arbitrary host container.
 * @param {!HTMLElement} hostEl Target container element.
 * @param {?TmuxWidgetContext} ctx Widget context.
 * @param {!Object=} opts Optional composer options.
 * @return {!Object} Controller handle for the mounted composer.
 */
export function mountFeedbackComposer(
  hostEl: HTMLElement,
  ctx?: TmuxWidgetContext | null,
  opts: FeedbackComposerOptions = {},
): FeedbackComposerController {
  ensureFeedbackModalStyles();
  const composer = new FeedbackComposer(hostEl, ctx, opts);
  return {
    triggerAutoCapture: () => composer.triggerAutoCapture(),
    focusTitle: () => composer.focusTitle(),
    reset: () => composer.reset(),
    prepareForOpen: (autoCapture?: boolean) =>
      composer.prepareForOpen(autoCapture),
    setContext: (nextCtx?: TmuxWidgetContext | null) =>
      composer.setContext(nextCtx),
    setTarget: (
      targetEl?: HTMLElement | null,
      pane?: FeedbackPaneContext | null,
    ) => composer.setTarget(targetEl, pane),
    destroy: () => composer.destroy(),
  };
}

/** Standalone feedback modal with screenshot annotation (`<imp-feedback-modal>`). */
export class ImpFeedbackModal extends HTMLElement {
  private _built = false;
  private _open = false;
  private _mode: 'compose' | 'triage' = 'compose';
  private _cfg: FeedbackModalConfig = {};
  private _popup: ImpPopupElement | null = null;
  private _paneBadge: HTMLElement | null = null;
  private _titleTextNode: Text | null = null;
  private _modeSwitchEl: HTMLElement | null = null;
  private _composeSlot: HTMLElement | null = null;
  private _triageSlot: HTMLElement | null = null;
  private _disposeTriage: (() => void) | null = null;
  private _ctrl: FeedbackComposerController | null = null;

  connectedCallback(): void {
    ensureFeedbackModalStyles();
    if (!this._built) {
      this._renderShell();
    }
  }

  disconnectedCallback(): void {
    if (this._popup?.isOpen()) {
      this._popup.close();
    }
    this._disposeTriage?.();
    this._disposeTriage = null;
    this._ctrl?.destroy();
    this._ctrl = null;
    this._popup = null;
    this._composeSlot = null;
    this._triageSlot = null;
    this._modeSwitchEl = null;
    this._built = false;
  }

  set config(cfg: FeedbackModalConfig) {
    this._cfg = cfg || {};
    this._ctrl?.setContext(this._cfg.context);
    this._ctrl?.setTarget(this._cfg.targetEl ?? null, this._cfg.pane ?? null);
    this._syncModeSwitchVisibility();
    this._syncPaneBadge();
  }

  get config(): FeedbackModalConfig {
    return this._cfg;
  }

  isOpen(): boolean {
    return this._open;
  }

  setMode(mode: 'compose' | 'triage'): void {
    if (!this._built) this._renderShell();
    const nextMode: 'compose' | 'triage' =
      mode === 'triage' && typeof this._cfg.renderTriage === 'function'
        ? 'triage'
        : 'compose';
    this._mode = nextMode;
    if (this._composeSlot) {
      if (nextMode === 'compose') this._composeSlot.removeAttribute('hidden');
      else this._composeSlot.setAttribute('hidden', 'hidden');
    }
    if (this._triageSlot) {
      if (nextMode === 'triage') {
        this._triageSlot.removeAttribute('hidden');
        this._disposeTriage?.();
        this._disposeTriage = this._cfg.renderTriage
          ? this._cfg.renderTriage(this._triageSlot, {
              onSwitchToCompose: () => this.setMode('compose'),
            })
          : null;
      } else {
        this._disposeTriage?.();
        this._disposeTriage = null;
        this._triageSlot.setAttribute('hidden', 'hidden');
        this._triageSlot.innerHTML = '';
      }
    }
    if (this._titleTextNode) {
      this._titleTextNode.textContent =
        nextMode === 'triage' ? 'Feedback Triage' : 'Send Feedback';
    }
    if (this._modeSwitchEl) {
      this._modeSwitchEl
        .querySelectorAll<HTMLButtonElement>('[data-fb-mode]')
        .forEach((btn) => {
          const active = btn.dataset.fbMode === nextMode;
          btn.classList.toggle('is-active', active);
          btn.setAttribute('aria-selected', active ? 'true' : 'false');
        });
    }
  }

  open(): void {
    if (!this._built) this._renderShell();
    this.setMode('compose');
    this._open = true;
    this._syncPaneBadge();
    this._ctrl?.prepareForOpen(this._cfg.autoCapture !== false);
    this._popup?.open();
    this._cfg.onOpenChange?.(true);
    const reduced =
      typeof window !== 'undefined' &&
      typeof window.matchMedia === 'function' &&
      window.matchMedia('(prefers-reduced-motion: reduce)').matches;
    setTimeout(() => {
      if (this._open) this.focusTitle();
    }, reduced ? 20 : 220);
  }

  close(): void {
    if (this._popup?.isOpen()) {
      this._popup.close();
      return;
    }
    this._handleClosed();
  }

  private _handleClosed(): void {
    const wasOpen = this._open;
    this._open = false;
    this._disposeTriage?.();
    this._disposeTriage = null;
    if (this._triageSlot) {
      this._triageSlot.innerHTML = '';
    }
    if (wasOpen) {
      this._cfg.onOpenChange?.(false);
    }
  }

  reset(): void {
    this._ctrl?.reset();
  }

  focusTitle(): void {
    if (this._mode === 'compose') {
      this._ctrl?.focusTitle();
    }
  }

  private _syncModeSwitchVisibility(): void {
    const el = this._modeSwitchEl;
    if (!el) return;
    if (typeof this._cfg.renderTriage === 'function') {
      el.removeAttribute('hidden');
    } else {
      el.setAttribute('hidden', 'hidden');
      if (this._mode === 'triage') this.setMode('compose');
    }
  }

  private _syncPaneBadge(): void {
    const badge = this._paneBadge;
    if (!badge) return;
    if (!this._open && this._popup && !this._popup.hasAttribute('hidden')) {
      return;
    }
    const p = this._cfg.pane;
    if (p && (p.widget || p.pane_id || p.title)) {
      const lbl =
        p.title && p.widget && p.title !== p.widget
          ? `${p.title} · ${p.widget}`
          : p.title || p.widget || p.pane_id;
      const showPlugin = Boolean(
        p.plugin_id && !p.widget?.startsWith(`${p.plugin_id}:`),
      );
      badge.textContent = showPlugin ? `${lbl} (${p.plugin_id})` : lbl;
      badge.removeAttribute('hidden');
    } else {
      badge.textContent = '';
      badge.setAttribute('hidden', 'hidden');
    }
  }

  private _renderShell(): void {
    ensureFeedbackModalStyles();
    this._built = true;
    this.innerHTML = '';

    const popup = createPopup({
      className: 'w-fb-veil',
      cardClassName: 'w-fb-sheet',
      title: 'Send Feedback',
      open: false,
      topLayer: true,
      onClose: () => this._handleClosed(),
    });
    popup.setAttribute('data-fb-modal', '1');
    popup.setAttribute('data-popup-kind', 'feedback-modal');
    popup.setAttribute('hidden', 'hidden');

    const hdr = popup.cardEl?.querySelector<HTMLElement>('.imp-popup-hdr');
    if (hdr) hdr.classList.add('w-fb-hdr');
    const hdrTitle =
      popup.cardEl?.querySelector<HTMLElement>('.imp-popup-title');
    if (hdrTitle) {
      hdrTitle.classList.add('w-fb-hdr-title');
      hdrTitle.textContent = '';
      const paneBadge = document.createElement('span');
      paneBadge.className = 'pill';
      paneBadge.setAttribute('data-fb-pane-badge', '1');
      paneBadge.setAttribute('hidden', 'hidden');
      this._paneBadge = paneBadge;
      const titleNode = document.createTextNode('Send Feedback');
      this._titleTextNode = titleNode;
      hdrTitle.append(buildModalBugIcon(), titleNode, paneBadge);
    }
    const closeBtn =
      popup.cardEl?.querySelector<HTMLElement>('.imp-popup-close');
    if (closeBtn) {
      closeBtn.setAttribute('data-fb-close', '1');
      closeBtn.setAttribute('aria-label', 'Close feedback');
      if (hdr) {
        const modeSwitch = document.createElement('div');
        modeSwitch.className = 'w-fb-mode-switch';
        modeSwitch.setAttribute('role', 'tablist');
        modeSwitch.setAttribute('aria-label', 'Feedback view');
        for (const [id, label] of [
          ['compose', 'Compose'],
          ['triage', 'Triage'],
        ] as const) {
          const btn = document.createElement('button');
          btn.type = 'button';
          btn.className = `w-fb-mode-btn${id === 'compose' ? ' is-active' : ''}`;
          btn.setAttribute('role', 'tab');
          btn.setAttribute('data-fb-mode', id);
          btn.setAttribute('aria-selected', id === 'compose' ? 'true' : 'false');
          btn.textContent = label;
          btn.onclick = () => this.setMode(id);
          modeSwitch.appendChild(btn);
        }
        this._modeSwitchEl = modeSwitch;
        hdr.insertBefore(modeSwitch, closeBtn);
        this._syncModeSwitchVisibility();
      }
    }

    const body = popup.bodyEl!;
    body.classList.add('w-fb-body');
    const composeSlot = document.createElement('div');
    composeSlot.className = 'w-fb-compose-slot';
    const triageSlot = document.createElement('div');
    triageSlot.className = 'w-fb-triage-slot';
    triageSlot.setAttribute('hidden', 'hidden');
    body.append(composeSlot, triageSlot);
    this._composeSlot = composeSlot;
    this._triageSlot = triageSlot;

    this._popup = popup;
    this._ctrl = mountFeedbackComposer(composeSlot, this._cfg.context, {
      autoCapture: false,
      isModal: true,
      isActive: () => this._open && this._mode === 'compose',
      targetEl: this._cfg.targetEl ?? null,
      pane: this._cfg.pane ?? null,
      onClose: () => this.close(),
    });
    this._syncPaneBadge();
    this.appendChild(popup);
  }
}

/**
 * Create a configured `<imp-feedback-modal>` element.
 * @param {!Object=} cfg Feedback modal configuration options.
 * @return {!ImpFeedbackModal} Configured feedback modal custom element.
 */
export function createFeedbackModal(
  cfg: FeedbackModalConfig = {},
): ImpFeedbackModal {
  const el = document.createElement('imp-feedback-modal') as ImpFeedbackModal;
  el.config = cfg;
  return el;
}

/** Register `W['feedback-modal']` on `window.TMUX_WIDGETS` idempotently. */
export function registerFeedbackModalWidget(): void {
  ensureFeedbackModalStyles();
  if (typeof window === 'undefined') return;
  const W = (window.TMUX_WIDGETS = window.TMUX_WIDGETS || {});
  if (W['feedback-modal']) return;
  W['feedback-modal'] = (
    body: HTMLElement,
    pane: TmuxPane,
    ctx: TmuxWidgetContext,
  ) => {
    body.innerHTML = '';
    const spec = (pane?.spec || {}) as Record<string, unknown>;
    const insidePopup =
      pane?.id === 'popup-inner' || Boolean(body.closest('.w-popup-body'));
    if (
      !insidePopup &&
      (pane?.floating || spec.mode === 'floating') &&
      spec.mode !== 'inline'
    ) {
      const modal = createFeedbackModal({
        context: ctx,
        autoCapture: spec.auto_capture !== false,
      });
      modal.setAttribute('data-feedback-modal-widget', '1');
      body.appendChild(modal);
      if (spec.open === true) modal.open();
      return;
    }
    const wrap = document.createElement('div');
    wrap.className = 'w-fb-pane-wrap';
    wrap.setAttribute('data-feedback-pane', '1');
    body.appendChild(wrap);
    mountFeedbackComposer(wrap, ctx, {autoCapture: spec.auto_capture === true});
  };
}

registerFeedbackModalWidget();
