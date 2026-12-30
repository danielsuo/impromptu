/**
 * Reusable headless-CDP UI interaction round-trip auditor.
 *
 * Exercises expected user paths using real trusted CDP pointer, touch, swipe,
 * and keyboard events (never synthetic `.click()` or `.show()`-only proxies):
 * - Overlays (menus, popovers, selects, sheets, dialogs, drawers):
 *   open (preferring inner `<imp-icon>` / `<svg>` hit coordinates) ->
 *   re-tap trigger closes and stays closed -> 3rd tap reopens ->
 *   outside/backdrop tap -> optional close button, swipe, Tab, sibling
 *   switch/dismiss-then-open, and action select -> Escape ->
 *   Enter + Escape and Space + Escape, asserting `aria-expanded`, focus
 *   restoration, and zero residual `inert`, `pointer-events: none`,
 *   scroll-lock, or visible scrims.
 * - Disclosures (`[aria-expanded]` buttons and `<summary>`):
 *   tap -> re-tap -> Enter -> Space, asserting state symmetry and focus.
 * - Filters: input or URL-seeded query -> Escape (and optional clear button).
 * - Split/detail panes: open -> Escape unwind and Back-button/history unwind.
 *
 * Zero hardcoded plugin or page IDs; works with any CDP client exposing `send`.
 */

/** Minimal CDP transport accepted by all round-trip helpers. */
export interface RoundtripCdp {
  send(method: string, params?: Record<string, unknown>): Promise<unknown>;
}

/** Pointer input modality used for trusted coordinate gestures. */
export type PointerModality = 'mouse' | 'touch';

/** CSS-pixel coordinate in the current viewport. */
export interface ViewportPoint {
  readonly x: number;
  readonly y: number;
}

/** Axis-aligned bounding rectangle in viewport CSS pixels. */
export interface ViewportRect {
  readonly left: number;
  readonly top: number;
  readonly right: number;
  readonly bottom: number;
  readonly width: number;
  readonly height: number;
}

/** Where inside a trigger to dispatch trusted pointer/touch coordinates. */
export type TriggerHitTarget = 'icon' | 'center' | 'edge';

/** Named keyboard key supported by {@link dispatchKey}. */
export type RoundtripKey =
  | 'Enter'
  | 'Space'
  | 'Escape'
  | 'Tab'
  | 'ArrowDown'
  | 'ArrowUp'
  | 'ArrowLeft'
  | 'ArrowRight'
  | 'Home'
  | 'End';

interface KeyDescriptor {
  readonly key: string;
  readonly code: string;
  readonly vk: number;
  readonly text?: string;
}

// Native `<button>` activation in Chromium CDP requires `text: '\r'` on Enter.
const KEY_DESCRIPTORS: Readonly<Record<RoundtripKey, KeyDescriptor>> = {
  Enter: { key: 'Enter', code: 'Enter', vk: 13, text: '\r' },
  Space: { key: ' ', code: 'Space', vk: 32, text: ' ' },
  Escape: { key: 'Escape', code: 'Escape', vk: 27 },
  Tab: { key: 'Tab', code: 'Tab', vk: 9 },
  ArrowDown: { key: 'ArrowDown', code: 'ArrowDown', vk: 40 },
  ArrowUp: { key: 'ArrowUp', code: 'ArrowUp', vk: 38 },
  ArrowLeft: { key: 'ArrowLeft', code: 'ArrowLeft', vk: 37 },
  ArrowRight: { key: 'ArrowRight', code: 'ArrowRight', vk: 39 },
  Home: { key: 'Home', code: 'Home', vk: 36 },
  End: { key: 'End', code: 'End', vk: 35 },
};

/** Default selector matching open overlay hosts across `@imp/components`. */
export const DEFAULT_OVERLAY_SELECTOR = [
  'imp-menu[open]',
  'imp-popover[open]',
  'imp-select[open]',
  'imp-dialog[open]',
  'imp-confirm-gate[open]',
  'imp-sheet[open]',
  'imp-drawer[open]',
  '[data-state="open"][role="dialog"]',
  '[data-state="open"][role="menu"]',
  '[popover]:popover-open:not(imp-tooltip):not([data-imp-toast-region])',
].join(', ');

/** Default selector matching overlay scrims/backdrops for residue checks. */
export const DEFAULT_SCRIM_SELECTOR = [
  '.imp-sheet-scrim',
  '.imp-drawer-scrim',
  '.imp-dialog-scrim',
  '[data-part="scrim"]',
  '[data-part="backdrop"]',
  '[class*="-scrim"]',
  '[class*="-backdrop"]',
].join(', ');

/** Snapshot of DOM state that must return to baseline after overlay close. */
export interface ResidueSnapshot {
  readonly inertIds: readonly string[];
  readonly pointerNoneIds: readonly string[];
  readonly htmlPointerEvents: string;
  readonly bodyPointerEvents: string;
  readonly htmlOverflow: string;
  readonly bodyOverflow: string;
  readonly htmlOverflowY: string;
  readonly bodyOverflowY: string;
  readonly htmlScrollLockAttrs: readonly string[];
  readonly bodyScrollLockAttrs: readonly string[];
  readonly visibleScrims: readonly string[];
  readonly openOverlays: readonly string[];
}

/** Closed set of violation codes emitted by round-trip auditors. */
export type RoundtripViolationCode =
  | 'trigger_missing'
  | 'open_failed'
  | 'retap_did_not_close'
  | 'retap_reopened'
  | 'reopen_failed'
  | 'outside_point_missing'
  | 'outside_did_not_close'
  | 'close_button_did_not_close'
  | 'swipe_did_not_close'
  | 'tab_did_not_close'
  | 'action_did_not_close'
  | 'escape_did_not_close'
  | 'keyboard_open_failed'
  | 'aria_expanded_mismatch'
  | 'focus_not_restored'
  | 'sibling_switch_failed'
  | 'sibling_dismiss_failed'
  | 'residue'
  | 'disclosure_toggle_failed'
  | 'filter_not_seeded'
  | 'filter_not_cleared'
  | 'detail_not_opened'
  | 'detail_not_closed';

/** Single structured round-trip failure. */
export interface RoundtripViolation {
  readonly code: RoundtripViolationCode;
  readonly step: string;
  readonly message: string;
}

/** Outcome of one audited step. */
export type RoundtripStepStatus =
  | 'passed'
  | 'failed'
  | 'covered-by-modal'
  | 'skipped';

/** Structured report returned by every `audit*Roundtrip` helper. */
export interface RoundtripReport {
  readonly label: string;
  readonly ok: boolean;
  readonly hitInnerIcon: boolean;
  readonly steps: Readonly<Record<string, RoundtripStepStatus>>;
  readonly violations: readonly RoundtripViolation[];
}

/** Sibling-trigger interaction expectation while an overlay is open. */
export interface SiblingTriggerSpec {
  readonly selector: string;
  /**
   * `'switch'`: 1 tap on sibling closes/retargets A and opens B.
   * `'dismiss-then-open'`: 1st outside tap dismisses A (click-swallowing
   * `<imp-menu>`); 2nd tap opens B.
   */
  readonly mode: 'switch' | 'dismiss-then-open';
  /** Optional JS expression returning true when the overlay targets B. */
  readonly isSiblingOpenExpr?: string;
}

/** Touch swipe-to-dismiss specification for sheets and drawers. */
export interface SwipeDismissSpec {
  readonly handleSelector: string;
  readonly direction: 'down' | 'left' | 'right';
  readonly distancePx?: number;
  readonly steps?: number;
  readonly stepDelayMs?: number;
}

/** Configuration for {@link auditOverlayRoundtrip}. */
export interface OverlayRoundtripSpec {
  readonly label: string;
  readonly triggerSelector: string;
  readonly modality: PointerModality;
  readonly overlaySelector?: string;
  readonly scrimSelector?: string;
  readonly hitTarget?: TriggerHitTarget;
  /**
   * `'auto'` (default) re-taps whenever the trigger is directly reachable
   * (not inert and not covered by a modal scrim/panel). `true` requires
   * re-tap even if covered; `false` disables re-tap.
   */
  readonly retap?: boolean | 'auto';
  /**
   * `'auto'` (default) taps outside unless the open overlay is docked
   * (`pin="docked"`) or explicitly marked `dismissible="false"`.
   */
  readonly outsideTap?: boolean | 'auto';
  readonly outsidePoint?: ViewportPoint;
  readonly avoidSelectors?: readonly string[];
  readonly closeButtonSelector?: string;
  readonly swipeDismiss?: SwipeDismissSpec;
  readonly tabDismiss?: boolean;
  readonly actionSelector?: string;
  readonly sibling?: SiblingTriggerSpec;
  readonly keyboardKeys?: ReadonlyArray<'Enter' | 'Space'>;
  /**
   * When `true`, requires `aria-expanded` to be present and equal `'true'` /
   * `'false'`. When `false` (default), checks sync whenever the trigger
   * carries `aria-expanded` at baseline or while open.
   */
  readonly requireAriaExpanded?: boolean;
  readonly checkFocusRestore?: boolean;
  /** Also check focus return after pointer-opened Escape (default `true`). */
  readonly checkPointerEscapeFocus?: boolean;
  readonly timeoutMs?: number;
  /** Quiet window after re-tap close to detect delayed reopen (ms). */
  readonly reopenGuardMs?: number;
}

/** Configuration for {@link auditDisclosureRoundtrip}. */
export interface DisclosureRoundtripSpec {
  readonly label: string;
  readonly triggerSelector: string;
  readonly modality: PointerModality;
  readonly hitTarget?: TriggerHitTarget;
  readonly keyboard?: boolean;
  readonly timeoutMs?: number;
}

/** Configuration for {@link auditFilterEscapeRoundtrip}. */
export interface FilterRoundtripSpec {
  readonly label: string;
  readonly modality?: PointerModality;
  readonly query?: string;
  /** Visible `<input>` selector for real tap + `Input.insertText` + Escape. */
  readonly inputSelector?: string;
  /** Optional clear-button selector tested after the Escape round-trip. */
  readonly clearButtonSelector?: string;
  /** Optional JS statement/expression seeding a filter when no input is used. */
  readonly seedExpr?: string;
  /** Optional JS expression returning the current active filter string. */
  readonly readValueExpr?: string;
  readonly timeoutMs?: number;
}

/** Configuration for {@link auditDetailUnwindRoundtrip}. */
export interface DetailUnwindSpec {
  readonly label: string;
  readonly modality: PointerModality;
  /** JS body (may `await`) opening the detail pane. */
  readonly openExpr?: string;
  /** Alternative visible selector tapped to open the detail pane. */
  readonly openSelector?: string;
  /** JS expression returning `true` while the detail pane is open. */
  readonly isOpenExpr: string;
  /** Optional JS expression returning the active view ID (must stay stable). */
  readonly readViewExpr?: string;
  /** Visible Back button selector tapped with real pointer/touch input. */
  readonly backSelector?: string;
  /** Fallback JS body (e.g. `history.back()`) when no Back button is passed. */
  readonly backExpr?: string;
  /** When `true`, fail if `backSelector` is absent/hidden (default `false`). */
  readonly requireBackButton?: boolean;
  /** Optional selector expected to regain focus after Escape. */
  readonly focusRestoreSelector?: string;
  readonly checkEscape?: boolean;
  readonly timeoutMs?: number;
}

interface CdpEvalResponse {
  readonly result?: { readonly value?: unknown };
  readonly exceptionDetails?: {
    readonly text?: string;
    readonly exception?: { readonly description?: string };
  };
}

interface TriggerProbe {
  readonly found: boolean;
  readonly rect: ViewportRect | null;
  readonly iconRect: ViewportRect | null;
  readonly viewport: { readonly width: number; readonly height: number };
  readonly ariaExpanded: string | null;
  readonly disabled: boolean;
  readonly inert: boolean;
  readonly focused: boolean;
  readonly activeDesc: string;
}

interface OverlayProbe {
  readonly open: boolean;
  readonly newCount: number;
  readonly docked: boolean;
  readonly nonDismissible: boolean;
  readonly tags: readonly string[];
  readonly ariaExpanded: string | null;
  readonly topIsTrigger: boolean;
  readonly triggerInert: boolean;
  readonly topDesc: string;
}

function clipRect(
  rect: ViewportRect,
  viewport: { readonly width: number; readonly height: number },
): ViewportRect | null {
  const left = Math.max(1, rect.left);
  const top = Math.max(1, rect.top);
  const right = Math.min(viewport.width - 1, rect.right);
  const bottom = Math.min(viewport.height - 1, rect.bottom);
  const width = right - left;
  const height = bottom - top;
  if (width <= 0 || height <= 0) return null;
  return { left, top, right, bottom, width, height };
}

/**
 * Selects a trusted hit coordinate inside a trigger, preferring its inner
 * `<imp-icon>` or `<svg>` child so bubbling double-toggle bugs are exposed.
 */
export function chooseTriggerHitPoint(
  triggerRect: ViewportRect,
  iconRect: ViewportRect | null,
  viewport: { readonly width: number; readonly height: number },
  hitTarget: TriggerHitTarget = 'icon',
): { readonly point: ViewportPoint; readonly hitInnerIcon: boolean } | null {
  const clippedTrigger = clipRect(triggerRect, viewport);
  if (!clippedTrigger) return null;
  if (hitTarget === 'icon' && iconRect) {
    const clippedIcon = clipRect(iconRect, viewport);
    if (clippedIcon) {
      return {
        point: {
          x: clippedIcon.left + clippedIcon.width / 2,
          y: clippedIcon.top + clippedIcon.height / 2,
        },
        hitInnerIcon: true,
      };
    }
  }
  if (hitTarget === 'edge') {
    const insetX = Math.min(4, clippedTrigger.width / 4);
    const insetY = Math.min(4, clippedTrigger.height / 4);
    return {
      point: {
        x: clippedTrigger.left + insetX,
        y: clippedTrigger.top + insetY,
      },
      hitInnerIcon: false,
    };
  }
  return {
    point: {
      x: clippedTrigger.left + clippedTrigger.width / 2,
      y: clippedTrigger.top + clippedTrigger.height / 2,
    },
    hitInnerIcon: false,
  };
}

function isLockedOverflow(value: string): boolean {
  return value === 'hidden' || value === 'clip';
}

function addedEntries(
  before: readonly string[],
  after: readonly string[],
): string[] {
  const counts = new Map<string, number>();
  for (const item of before) counts.set(item, (counts.get(item) ?? 0) + 1);
  const out: string[] = [];
  for (const item of after) {
    const rem = counts.get(item) ?? 0;
    if (rem > 0) counts.set(item, rem - 1);
    else out.push(item);
  }
  return out;
}

/**
 * Diffs a post-close {@link ResidueSnapshot} against a pre-open baseline and
 * returns human-readable descriptions of any newly stuck state.
 */
export function diffResidue(
  before: ResidueSnapshot,
  after: ResidueSnapshot,
): string[] {
  const issues: string[] = [];
  const inert = addedEntries(before.inertIds, after.inertIds);
  if (inert.length > 0) issues.push(`stuck inert: ${inert.join(', ')}`);
  if (after.htmlPointerEvents === 'none' && before.htmlPointerEvents !== 'none') {
    issues.push('stuck html pointer-events: none');
  }
  if (after.bodyPointerEvents === 'none' && before.bodyPointerEvents !== 'none') {
    issues.push('stuck body pointer-events: none');
  }
  const ptrNone = addedEntries(before.pointerNoneIds, after.pointerNoneIds);
  if (ptrNone.length > 0) {
    issues.push(`stuck pointer-events: none: ${ptrNone.join(', ')}`);
  }
  if (
    (isLockedOverflow(after.htmlOverflow) && !isLockedOverflow(before.htmlOverflow))
    || (isLockedOverflow(after.htmlOverflowY) && !isLockedOverflow(before.htmlOverflowY))
  ) {
    issues.push(`stuck html scroll-lock (overflow=${after.htmlOverflow}, y=${after.htmlOverflowY})`);
  }
  if (
    (isLockedOverflow(after.bodyOverflow) && !isLockedOverflow(before.bodyOverflow))
    || (isLockedOverflow(after.bodyOverflowY) && !isLockedOverflow(before.bodyOverflowY))
  ) {
    issues.push(`stuck body scroll-lock (overflow=${after.bodyOverflow}, y=${after.bodyOverflowY})`);
  }
  const htmlLocks = addedEntries(before.htmlScrollLockAttrs, after.htmlScrollLockAttrs);
  if (htmlLocks.length > 0) {
    issues.push(`stuck html scroll-lock attr: ${htmlLocks.join(', ')}`);
  }
  const bodyLocks = addedEntries(before.bodyScrollLockAttrs, after.bodyScrollLockAttrs);
  if (bodyLocks.length > 0) {
    issues.push(`stuck body scroll-lock attr: ${bodyLocks.join(', ')}`);
  }
  const scrims = addedEntries(before.visibleScrims, after.visibleScrims);
  if (scrims.length > 0) issues.push(`stuck visible scrim: ${scrims.join(', ')}`);
  const overlays = addedEntries(before.openOverlays, after.openOverlays);
  if (overlays.length > 0) issues.push(`stuck open overlay: ${overlays.join(', ')}`);
  return issues;
}

/**
 * Checks whether an observed `aria-expanded` attribute matches `expected`.
 * Returns `null` when valid, or an error message when mismatched.
 */
export function checkAriaExpanded(
  actual: string | null,
  expected: 'true' | 'false',
  tracked: boolean,
): string | null {
  if (!tracked && actual === null) return null;
  if (actual !== expected) {
    return `expected aria-expanded="${expected}", got ${actual === null ? 'null' : `"${actual}"`}`;
  }
  return null;
}

/** Formats a {@link RoundtripReport} into a concise diagnostic line. */
export function formatRoundtripReport(report: RoundtripReport): string {
  const stepSummary = Object.entries(report.steps)
    .map(([k, v]) => `${k}=${v}`)
    .join(' ');
  if (report.ok) {
    return `PASS ${report.label} (icon=${report.hitInnerIcon}) [${stepSummary}]`;
  }
  const details = report.violations
    .map((v) => `${v.step}:${v.code}: ${v.message}`)
    .join('; ');
  return `FAIL ${report.label} (icon=${report.hitInnerIcon}) [${stepSummary}] -> ${details}`;
}

/** Evaluates an async JS function body in the page via `Runtime.evaluate`. */
async function evalBody(cdp: RoundtripCdp, body: string): Promise<unknown> {
  const raw = (await cdp.send('Runtime.evaluate', {
    expression: `(async () => {\n${body}\n})()`,
    awaitPromise: true,
    returnByValue: true,
  })) as CdpEvalResponse | undefined;
  if (raw?.exceptionDetails) {
    const desc = raw.exceptionDetails.exception?.description
      ?? raw.exceptionDetails.text
      ?? 'Runtime.evaluate failed';
    throw new Error(desc);
  }
  return raw?.result?.value;
}

function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

/** Dispatches a real trusted mouse click or single-finger touch tap. */
export async function dispatchPointerTap(
  cdp: RoundtripCdp,
  point: ViewportPoint,
  modality: PointerModality,
): Promise<void> {
  const x = Math.round(point.x * 10) / 10;
  const y = Math.round(point.y * 10) / 10;
  if (modality === 'touch') {
    await cdp.send('Input.dispatchTouchEvent', {
      type: 'touchStart',
      touchPoints: [{ x, y, id: 1, radiusX: 4, radiusY: 4 }],
    });
    await cdp.send('Input.dispatchTouchEvent', {
      type: 'touchEnd',
      touchPoints: [],
    });
    return;
  }
  await cdp.send('Input.dispatchMouseEvent', {
    type: 'mouseMoved',
    x,
    y,
    button: 'none',
    buttons: 0,
  });
  await cdp.send('Input.dispatchMouseEvent', {
    type: 'mousePressed',
    x,
    y,
    button: 'left',
    buttons: 1,
    clickCount: 1,
  });
  await cdp.send('Input.dispatchMouseEvent', {
    type: 'mouseReleased',
    x,
    y,
    button: 'left',
    buttons: 0,
    clickCount: 1,
  });
}

/** Dispatches a real trusted multi-step touch swipe gesture. */
export async function dispatchTouchSwipe(
  cdp: RoundtripCdp,
  from: ViewportPoint,
  to: ViewportPoint,
  opts: { readonly steps?: number; readonly stepDelayMs?: number } = {},
): Promise<void> {
  const steps = Math.max(2, opts.steps ?? 8);
  const delay = Math.max(0, opts.stepDelayMs ?? 16);
  await cdp.send('Input.dispatchTouchEvent', {
    type: 'touchStart',
    touchPoints: [{ x: from.x, y: from.y, id: 1, radiusX: 6, radiusY: 6 }],
  });
  for (let i = 1; i <= steps; i++) {
    if (delay > 0) await sleep(delay);
    const t = i / steps;
    await cdp.send('Input.dispatchTouchEvent', {
      type: 'touchMove',
      touchPoints: [{
        x: from.x + (to.x - from.x) * t,
        y: from.y + (to.y - from.y) * t,
        id: 1,
        radiusX: 6,
        radiusY: 6,
      }],
    });
  }
  if (delay > 0) await sleep(delay);
  await cdp.send('Input.dispatchTouchEvent', {
    type: 'touchEnd',
    touchPoints: [],
  });
}

/** Dispatches a real trusted keyboard keyDown/keyUp pair. */
export async function dispatchKey(
  cdp: RoundtripCdp,
  key: RoundtripKey,
  modifiers = 0,
): Promise<void> {
  const spec = KEY_DESCRIPTORS[key];
  await cdp.send('Input.dispatchKeyEvent', {
    type: 'keyDown',
    key: spec.key,
    code: spec.code,
    windowsVirtualKeyCode: spec.vk,
    nativeVirtualKeyCode: spec.vk,
    modifiers,
    ...(spec.text !== undefined ? { text: spec.text } : {}),
  });
  await cdp.send('Input.dispatchKeyEvent', {
    type: 'keyUp',
    key: spec.key,
    code: spec.code,
    windowsVirtualKeyCode: spec.vk,
    nativeVirtualKeyCode: spec.vk,
    modifiers,
  });
}

const DOM_HELPERS_JS = `
  const __rtDesc = (el) => {
    if (!(el instanceof Element)) return 'none';
    const tag = el.tagName.toLowerCase();
    const id = el.id ? '#' + el.id : '';
    const part = el.getAttribute('data-part') ? '[data-part=' + el.getAttribute('data-part') + ']' : '';
    const act = el.getAttribute('data-action') ? '[data-action=' + el.getAttribute('data-action') + ']' : '';
    const cls = typeof el.className === 'string' && el.className.trim()
      ? '.' + el.className.trim().split(/\\s+/)[0]
      : '';
    return tag + id + part + act + cls;
  };
  const __rtVis = (el) => {
    if (!(el instanceof HTMLElement) || el.hidden) return false;
    const cs = getComputedStyle(el);
    if (cs.display === 'none' || cs.visibility === 'hidden') return false;
    const r = el.getBoundingClientRect();
    return r.width > 0 && r.height > 0;
  };
  const __rtFind = (sel) => {
    const list = [...document.querySelectorAll(sel)];
    return list.find((el) => __rtVis(el) && !el.inert && !el.closest('[inert]'))
      ?? list.find((el) => __rtVis(el))
      ?? null;
  };
  const __rtRect = (el) => {
    const r = el.getBoundingClientRect();
    return { left: r.left, top: r.top, right: r.right, bottom: r.bottom, width: r.width, height: r.height };
  };
  const __rtOpenOverlays = (ovSel) => {
    const raw = [...document.querySelectorAll(ovSel)].filter((el) => {
      if (!(el instanceof HTMLElement) || el.hidden) return false;
      const cs = getComputedStyle(el);
      if (cs.display === 'none' || cs.visibility === 'hidden') return false;
      const r = el.getBoundingClientRect();
      if (r.width > 0 && r.height > 0) return true;
      const inner = el.querySelector('dialog[open], [role="dialog"], [role="menu"], [role="listbox"], [popover]:popover-open');
      if (inner instanceof HTMLElement) {
        const ir = inner.getBoundingClientRect();
        return ir.width > 0 && ir.height > 0;
      }
      return false;
    });
    return raw.filter((el) => !raw.some((other) => other !== el && other.contains(el)));
  };
  const __rtIsScrim = (el, scrimSel) => el instanceof Element && el.matches(scrimSel);
`;

/** Captures a {@link ResidueSnapshot} of the active document. */
export async function captureResidue(
  cdp: RoundtripCdp,
  overlaySelector = DEFAULT_OVERLAY_SELECTOR,
  scrimSelector = DEFAULT_SCRIM_SELECTOR,
  triggerSelector?: string,
): Promise<ResidueSnapshot> {
  return (await evalBody(cdp, `
    ${DOM_HELPERS_JS}
    const html = document.documentElement;
    const body = document.body;
    const hcs = getComputedStyle(html);
    const bcs = getComputedStyle(body);
    const lockAttrs = (el) => [...el.attributes]
      .filter((a) => /scroll-?lock|modal-open/i.test(a.name))
      .map((a) => a.name + '=' + a.value)
      .sort();
    const inertIds = [...document.querySelectorAll('[inert]')]
      .filter((el) => {
        if (!(el instanceof HTMLElement) || el.hidden || el.closest('[hidden]')) return false;
        const cs = getComputedStyle(el);
        if (cs.display === 'none' || cs.visibility === 'hidden') return false;
        if (el.matches('imp-dialog:not([open]), imp-confirm-gate:not([open]), imp-sheet:not([open]), imp-drawer:not([open])') && el.dataset.state === 'closed') {
          return false;
        }
        return true;
      })
      .map(__rtDesc)
      .sort();
    const ptrSet = new Set();
    for (const el of [...body.children, ...document.querySelectorAll('#shell, main, [style*="pointer-events"]')]) {
      if (!(el instanceof HTMLElement)) continue;
      if (el.hidden) continue;
      const cs = getComputedStyle(el);
      if (cs.display === 'none' || cs.visibility === 'hidden') continue;
      if (cs.pointerEvents === 'none') ptrSet.add(__rtDesc(el));
    }
    const tSel = ${JSON.stringify(triggerSelector ?? null)};
    if (tSel) {
      const t = __rtFind(tSel);
      if (t && getComputedStyle(t).pointerEvents === 'none') ptrSet.add('trigger:' + __rtDesc(t));
    }
    const visibleScrims = [...document.querySelectorAll(${JSON.stringify(scrimSelector)})]
      .filter((el) => {
        if (!(el instanceof HTMLElement) || el.hidden) return false;
        const cs = getComputedStyle(el);
        if (cs.display === 'none' || cs.visibility === 'hidden') return false;
        if (Number.parseFloat(cs.opacity || '1') <= 0.01 && cs.pointerEvents === 'none') return false;
        const r = el.getBoundingClientRect();
        return r.width > 0 && r.height > 0 && cs.pointerEvents !== 'none';
      })
      .map(__rtDesc)
      .sort();
    const openOverlays = __rtOpenOverlays(${JSON.stringify(overlaySelector)}).map(__rtDesc).sort();
    return {
      inertIds,
      pointerNoneIds: [...ptrSet].sort(),
      htmlPointerEvents: hcs.pointerEvents,
      bodyPointerEvents: bcs.pointerEvents,
      htmlOverflow: hcs.overflow,
      bodyOverflow: bcs.overflow,
      htmlOverflowY: hcs.overflowY,
      bodyOverflowY: bcs.overflowY,
      htmlScrollLockAttrs: lockAttrs(html),
      bodyScrollLockAttrs: lockAttrs(body),
      visibleScrims,
      openOverlays,
    };
  `)) as ResidueSnapshot;
}

async function probeTrigger(
  cdp: RoundtripCdp,
  selector: string,
  scrollIntoView = false,
): Promise<TriggerProbe> {
  return (await evalBody(cdp, `
    ${DOM_HELPERS_JS}
    const vp = { width: window.innerWidth, height: window.innerHeight };
    const el = __rtFind(${JSON.stringify(selector)});
    const ae = document.activeElement;
    if (!el) {
      return {
        found: false, rect: null, iconRect: null, viewport: vp,
        ariaExpanded: null, disabled: false, inert: false,
        focused: false, activeDesc: __rtDesc(ae),
      };
    }
    if (${JSON.stringify(scrollIntoView)}) {
      const r0 = el.getBoundingClientRect();
      if (r0.top < 0 || r0.bottom > vp.height || r0.left < 0 || r0.right > vp.width) {
        el.scrollIntoView({ block: 'center', inline: 'nearest' });
      } else {
        const cx = r0.left + r0.width / 2;
        const cy = r0.top + r0.height / 2;
        const top = document.elementFromPoint(cx, cy);
        if (top && top !== el && !el.contains(top)) {
          el.scrollIntoView({ block: 'center', inline: 'nearest' });
        }
      }
    }
    const icon = el.querySelector('imp-icon, svg');
    const ir = icon ? __rtRect(icon) : null;
    return {
      found: true,
      rect: __rtRect(el),
      iconRect: ir && ir.width > 0 && ir.height > 0 ? ir : null,
      viewport: vp,
      ariaExpanded: el.getAttribute('aria-expanded'),
      disabled: el.hasAttribute('disabled') || el.getAttribute('aria-disabled') === 'true',
      inert: Boolean(el.inert || el.closest('[inert]')),
      focused: ae === el || Boolean(ae && el.contains(ae)),
      activeDesc: __rtDesc(ae),
    };
  `)) as TriggerProbe;
}

async function probeOverlay(
  cdp: RoundtripCdp,
  triggerSelector: string,
  overlaySelector: string,
  baseOverlays: readonly string[],
  point: ViewportPoint,
): Promise<OverlayProbe> {
  return (await evalBody(cdp, `
    ${DOM_HELPERS_JS}
    const base = ${JSON.stringify(baseOverlays)};
    const counts = new Map();
    for (const b of base) counts.set(b, (counts.get(b) ?? 0) + 1);
    const all = __rtOpenOverlays(${JSON.stringify(overlaySelector)});
    const fresh = [];
    for (const el of all) {
      const d = __rtDesc(el);
      const rem = counts.get(d) ?? 0;
      if (rem > 0) counts.set(d, rem - 1);
      else fresh.push(el);
    }
    const trig = __rtFind(${JSON.stringify(triggerSelector)});
    const top = document.elementFromPoint(${point.x}, ${point.y});
    const docked = fresh.some((el) => el.getAttribute('pin') === 'docked');
    const nonDismissible = fresh.some((el) =>
      el.getAttribute('dismissible') === 'false'
      || el.getAttribute('data-dismissible') === 'false'
      || el.hasAttribute('no-backdrop-close')
    );
    return {
      open: fresh.length > 0,
      newCount: fresh.length,
      docked,
      nonDismissible,
      tags: fresh.map(__rtDesc),
      ariaExpanded: trig ? trig.getAttribute('aria-expanded') : null,
      topIsTrigger: Boolean(trig && top && (top === trig || trig.contains(top))),
      triggerInert: Boolean(trig && (trig.inert || trig.closest('[inert]'))),
      topDesc: __rtDesc(top),
    };
  `)) as OverlayProbe;
}

async function waitForOverlayState(
  cdp: RoundtripCdp,
  triggerSelector: string,
  overlaySelector: string,
  baseOverlays: readonly string[],
  point: ViewportPoint,
  wantOpen: boolean,
  timeoutMs: number,
): Promise<OverlayProbe> {
  const deadline = Date.now() + timeoutMs;
  let last = await probeOverlay(cdp, triggerSelector, overlaySelector, baseOverlays, point);
  while (last.open !== wantOpen && Date.now() < deadline) {
    await sleep(25);
    last = await probeOverlay(cdp, triggerSelector, overlaySelector, baseOverlays, point);
  }
  return last;
}

async function waitForCleanResidue(
  cdp: RoundtripCdp,
  baseline: ResidueSnapshot,
  overlaySelector: string,
  scrimSelector: string,
  triggerSelector: string,
  timeoutMs: number,
): Promise<string[]> {
  const deadline = Date.now() + Math.min(timeoutMs, 600);
  let issues = diffResidue(
    baseline,
    await captureResidue(cdp, overlaySelector, scrimSelector, triggerSelector),
  );
  while (issues.length > 0 && Date.now() < deadline) {
    await sleep(30);
    issues = diffResidue(
      baseline,
      await captureResidue(cdp, overlaySelector, scrimSelector, triggerSelector),
    );
  }
  return issues;
}

async function waitForTriggerFocus(
  cdp: RoundtripCdp,
  triggerSelector: string,
  timeoutMs: number,
): Promise<TriggerProbe> {
  const deadline = Date.now() + Math.min(timeoutMs, 600);
  let p = await probeTrigger(cdp, triggerSelector);
  while (!p.focused && Date.now() < deadline) {
    await sleep(25);
    p = await probeTrigger(cdp, triggerSelector);
  }
  return p;
}

async function findSafeOutsidePoint(
  cdp: RoundtripCdp,
  triggerSelector: string,
  overlaySelector: string,
  scrimSelector: string,
  baseOverlays: readonly string[],
  avoidSelectors: readonly string[],
): Promise<ViewportPoint | null> {
  return (await evalBody(cdp, `
    ${DOM_HELPERS_JS}
    const vw = window.innerWidth;
    const vh = window.innerHeight;
    const scrimSel = ${JSON.stringify(scrimSelector)};
    const base = ${JSON.stringify(baseOverlays)};
    const counts = new Map();
    for (const b of base) counts.set(b, (counts.get(b) ?? 0) + 1);
    const fresh = [];
    for (const el of __rtOpenOverlays(${JSON.stringify(overlaySelector)})) {
      const d = __rtDesc(el);
      const rem = counts.get(d) ?? 0;
      if (rem > 0) counts.set(d, rem - 1);
      else fresh.push(el);
    }
    const panelRects = [];
    const panelEls = [];
    for (const ov of fresh) {
      const tag = ov.tagName.toLowerCase();
      let panels = [];
      if (tag === 'imp-dialog' || tag === 'imp-confirm-gate') {
        panels = [...ov.querySelectorAll('dialog[open], .imp-dialog-panel, [data-part="panel"]')];
      } else if (tag === 'imp-sheet' || tag === 'imp-drawer') {
        panels = [...ov.querySelectorAll('.imp-sheet-panel, .imp-drawer-panel, [data-part="panel"], [role="dialog"]')];
      } else if (tag === 'imp-select') {
        panels = [...ov.querySelectorAll('[role="listbox"], [popover]:popover-open')];
      }
      const usable = panels.filter((p) => !__rtIsScrim(p, scrimSel) && p.getBoundingClientRect().width > 0 && p.getBoundingClientRect().height > 0);
      if (usable.length > 0) {
        for (const p of usable) { panelEls.push(p); panelRects.push(__rtRect(p)); }
      } else {
        panelEls.push(ov);
        panelRects.push(__rtRect(ov));
      }
    }
    const trig = __rtFind(${JSON.stringify(triggerSelector)});
    const avoidRects = [...panelRects];
    if (trig) avoidRects.push(__rtRect(trig));
    // Controls marked data-imp-preserve-overlays (e.g. screenshot/feedback
    // triggers) intercept pointer hits across scrims instead of dismissing.
    for (const sel of ['[data-imp-preserve-overlays]', ...${JSON.stringify(avoidSelectors)}]) {
      for (const el of document.querySelectorAll(sel)) {
        if (__rtVis(el)) avoidRects.push(__rtRect(el));
      }
    }
    const inRect = (x, y, r, pad) =>
      x >= r.left - pad && x <= r.right + pad && y >= r.top - pad && y <= r.bottom + pad;
    const interactiveSel = 'button, a[href], input, select, textarea, summary, imp-button, imp-chip, imp-select, imp-tab, imp-row, imp-omnibox, [role="button"], [role="tab"], [role="menuitem"], [role="option"], [role="link"], [role="checkbox"], [role="switch"], [role="combobox"], [role="listitem"], [aria-haspopup], [aria-expanded], [contenteditable="true"], [data-action], [tabindex]:not([tabindex="-1"])';
    const isMenuSwallow = fresh.some((el) => el.tagName.toLowerCase() === 'imp-menu');
    const xs = [0.5, 0.25, 0.75, 0.12, 0.88, 0.38, 0.62, 0.04, 0.96];
    const ys = [0.5, 0.3, 0.7, 0.16, 0.82, 0.08, 0.92, 0.02, 0.98];
    let scrimHit = null;
    let neutralHit = null;
    let fallbackHit = null;
    for (const fy of ys) {
      for (const fx of xs) {
        const x = Math.max(4, Math.min(vw - 4, Math.round(vw * fx)));
        const y = Math.max(4, Math.min(vh - 4, Math.round(vh * fy)));
        if (avoidRects.some((r) => inRect(x, y, r, 6))) continue;
        const hit = document.elementFromPoint(x, y);
        if (!hit) continue;
        if (trig && (hit === trig || trig.contains(hit))) continue;
        // Native <dialog>::backdrop reports the <dialog> itself outside its box.
        if (hit instanceof HTMLDialogElement && hit.open && !inRect(x, y, __rtRect(hit), 2)) {
          scrimHit = scrimHit ?? { x, y };
          continue;
        }
        if (__rtIsScrim(hit, scrimSel)) {
          scrimHit = scrimHit ?? { x, y };
          continue;
        }
        if (panelEls.some((p) => p === hit || p.contains(hit))) continue;
        if (!hit.closest(interactiveSel)) {
          neutralHit = neutralHit ?? { x, y };
        } else if (isMenuSwallow) {
          fallbackHit = fallbackHit ?? { x, y };
        }
      }
    }
    return scrimHit ?? neutralHit ?? fallbackHit;
  `)) as ViewportPoint | null;
}

async function waitForOverlaySettled(
  cdp: RoundtripCdp,
  overlaySelector: string,
  baseOverlays: readonly string[],
  maxMs = 450,
): Promise<void> {
  await evalBody(cdp, `
    ${DOM_HELPERS_JS}
    const base = ${JSON.stringify(baseOverlays)};
    const freshList = () => {
      const counts = new Map();
      for (const b of base) counts.set(b, (counts.get(b) ?? 0) + 1);
      const out = [];
      for (const el of __rtOpenOverlays(${JSON.stringify(overlaySelector)})) {
        const d = __rtDesc(el);
        const rem = counts.get(d) ?? 0;
        if (rem > 0) counts.set(d, rem - 1);
        else out.push(el);
      }
      return out;
    };
    const deadline = performance.now() + ${maxMs};
    let prevSig = '';
    let stable = 0;
    while (performance.now() < deadline) {
      await new Promise((r) => requestAnimationFrame(r));
      const fresh = freshList();
      if (fresh.length === 0) return;
      const entering = fresh.some((el) =>
        el.dataset.state === 'entering'
        || Boolean(el.querySelector('[data-state="entering"]'))
      );
      const sig = fresh.map((el) => {
        const r = el.getBoundingClientRect();
        return [r.left, r.top, r.width, r.height].map((n) => Math.round(n * 2)).join(',');
      }).join('|');
      if (!entering && sig === prevSig) {
        stable++;
        if (stable >= 2) return;
      } else {
        stable = 0;
      }
      prevSig = sig;
    }
  `);
}

async function waitFrames(cdp: RoundtripCdp, count: number): Promise<void> {
  await evalBody(cdp, `
    for (let i = 0; i < ${count}; i++) {
      await new Promise((r) => requestAnimationFrame(r));
    }
  `);
}

// Chromium holds a ~150 ms post-tap timer that clears `:active` on the document;
// if it fires between `Space` keyDown and keyUp, native `<button>`/`<summary>`
// drops the click (even if an earlier `Enter` already cleared `:active`).
const TOUCH_ACTIVE_CLEAR_MS = 180;

async function focusTriggerForKeyboard(
  cdp: RoundtripCdp,
  selector: string,
  lastTouchTapMs: number,
): Promise<void> {
  if (lastTouchTapMs > 0) {
    const remaining = TOUCH_ACTIVE_CLEAR_MS - (Date.now() - lastTouchTapMs);
    if (remaining > 0) await sleep(remaining);
  }
  await evalBody(cdp, `
    ${DOM_HELPERS_JS}
    const el = __rtFind(${JSON.stringify(selector)});
    if (!el) return;
    if (${lastTouchTapMs > 0 ? 'true' : 'false'}) {
      const dl = performance.now() + 300;
      while (el.matches(':active') && performance.now() < dl) {
        await new Promise((r) => requestAnimationFrame(r));
      }
    }
    el.focus({ preventScroll: true });
  `);
}

async function forceCloseFreshOverlays(
  cdp: RoundtripCdp,
  overlaySelector: string,
  baseOverlays: readonly string[],
): Promise<void> {
  await dispatchKey(cdp, 'Escape');
  await sleep(60);
  await evalBody(cdp, `
    ${DOM_HELPERS_JS}
    const base = ${JSON.stringify(baseOverlays)};
    const counts = new Map();
    for (const b of base) counts.set(b, (counts.get(b) ?? 0) + 1);
    for (const el of __rtOpenOverlays(${JSON.stringify(overlaySelector)})) {
      const d = __rtDesc(el);
      const rem = counts.get(d) ?? 0;
      if (rem > 0) { counts.set(d, rem - 1); continue; }
      if (typeof el.close === 'function') el.close('programmatic');
      else if (typeof el.hide === 'function') el.hide();
      else if (typeof el.hidePopover === 'function') { try { el.hidePopover(); } catch {} }
      else if ('open' in el) el.open = false;
    }
  `);
  await sleep(60);
}

/**
 * Runs the full trusted-input interaction round-trip on an overlay trigger.
 */
export async function auditOverlayRoundtrip(
  cdp: RoundtripCdp,
  spec: OverlayRoundtripSpec,
): Promise<RoundtripReport> {
  const ovSel = spec.overlaySelector ?? DEFAULT_OVERLAY_SELECTOR;
  const scrimSel = spec.scrimSelector ?? DEFAULT_SCRIM_SELECTOR;
  const timeoutMs = spec.timeoutMs ?? 1500;
  const reopenGuardMs = spec.reopenGuardMs ?? 120;
  const hitTarget = spec.hitTarget ?? 'icon';
  const checkFocus = spec.checkFocusRestore ?? true;
  const checkPtrEscFocus = spec.checkPointerEscapeFocus ?? true;
  const keyboardKeys = spec.keyboardKeys ?? ['Enter', 'Space'];
  const violations: RoundtripViolation[] = [];
  const steps: Record<string, RoundtripStepStatus> = {};
  let hitInnerIcon = false;
  let lastTouchTapMs = 0;

  const fail = (
    step: string,
    code: RoundtripViolationCode,
    message: string,
  ): void => {
    steps[step] = 'failed';
    violations.push({ code, step, message });
  };
  const passIfClean = (step: string): void => {
    if (steps[step] !== 'failed') steps[step] = 'passed';
  };

  const baseline = await captureResidue(cdp, ovSel, scrimSel, spec.triggerSelector);
  const t0 = await probeTrigger(cdp, spec.triggerSelector, true);
  if (!t0.found || !t0.rect || t0.disabled) {
    fail(
      'locate',
      'trigger_missing',
      !t0.found ? `trigger not visible: ${spec.triggerSelector}` : `trigger disabled: ${spec.triggerSelector}`,
    );
    return { label: spec.label, ok: false, hitInnerIcon, steps, violations };
  }
  const hit0 = chooseTriggerHitPoint(t0.rect, t0.iconRect, t0.viewport, hitTarget);
  if (!hit0) {
    fail('locate', 'trigger_missing', `trigger outside viewport: ${spec.triggerSelector}`);
    return { label: spec.label, ok: false, hitInnerIcon, steps, violations };
  }
  hitInnerIcon = hit0.hitInnerIcon;
  let point = hit0.point;
  let trackExpanded = Boolean(spec.requireAriaExpanded) || t0.ariaExpanded !== null;

  const refreshPoint = async (): Promise<ViewportPoint> => {
    const tp = await probeTrigger(cdp, spec.triggerSelector);
    if (tp.found && tp.rect) {
      const h = chooseTriggerHitPoint(tp.rect, tp.iconRect, tp.viewport, hitTarget);
      if (h) point = h.point;
    }
    return point;
  };

  const verifyExpanded = (
    step: string,
    actual: string | null,
    expected: 'true' | 'false',
  ): void => {
    if (actual !== null) trackExpanded = true;
    const msg = checkAriaExpanded(actual, expected, trackExpanded);
    if (msg) fail(step, 'aria_expanded_mismatch', msg);
  };

  const verifyClosed = async (
    step: string,
    code: RoundtripViolationCode,
    opts: { readonly focus?: boolean; readonly guardReopen?: boolean } = {},
  ): Promise<boolean> => {
    const st = await waitForOverlayState(
      cdp, spec.triggerSelector, ovSel, baseline.openOverlays, point, false, timeoutMs,
    );
    if (st.open) {
      fail(step, code, `overlay stayed open: ${st.tags.join(', ')}`);
      await forceCloseFreshOverlays(cdp, ovSel, baseline.openOverlays);
      return false;
    }
    if (opts.guardReopen) {
      await sleep(reopenGuardMs);
      await waitFrames(cdp, 2);
      const later = await probeOverlay(
        cdp, spec.triggerSelector, ovSel, baseline.openOverlays, point,
      );
      if (later.open) {
        fail(step, 'retap_reopened', `overlay reopened after close: ${later.tags.join(', ')}`);
        await forceCloseFreshOverlays(cdp, ovSel, baseline.openOverlays);
        return false;
      }
      verifyExpanded(step, later.ariaExpanded, 'false');
    } else {
      // Allow P1 rAF-scheduled reactive effects to flush before reading aria-expanded.
      await waitFrames(cdp, 2);
      const settled = await probeOverlay(
        cdp, spec.triggerSelector, ovSel, baseline.openOverlays, point,
      );
      verifyExpanded(step, settled.ariaExpanded, 'false');
    }
    if (opts.focus) {
      const fp = await waitForTriggerFocus(cdp, spec.triggerSelector, timeoutMs);
      if (!fp.focused) {
        fail(step, 'focus_not_restored', `focus landed on ${fp.activeDesc}`);
      }
    }
    const res = await waitForCleanResidue(
      cdp, baseline, ovSel, scrimSel, spec.triggerSelector, timeoutMs,
    );
    if (res.length > 0) fail(step, 'residue', res.join('; '));
    passIfClean(step);
    return true;
  };

  const openByTap = async (
    step: string,
    code: 'open_failed' | 'reopen_failed',
  ): Promise<OverlayProbe | null> => {
    const pt = await refreshPoint();
    await dispatchPointerTap(cdp, pt, spec.modality);
    const st = await waitForOverlayState(
      cdp, spec.triggerSelector, ovSel, baseline.openOverlays, pt, true, timeoutMs,
    );
    if (spec.modality === 'touch') lastTouchTapMs = Date.now();
    if (!st.open) {
      fail(step, code, `no overlay opened via ${spec.modality} tap at (${Math.round(pt.x)}, ${Math.round(pt.y)})`);
      return null;
    }
    await waitForOverlaySettled(cdp, ovSel, baseline.openOverlays, Math.min(timeoutMs, 450));
    const settledPt = await refreshPoint();
    const settled = await probeOverlay(
      cdp, spec.triggerSelector, ovSel, baseline.openOverlays, settledPt,
    );
    verifyExpanded(step, settled.ariaExpanded, 'true');
    passIfClean(step);
    return settled;
  };

  try {
    // 1. Initial open via real trusted tap (inner icon preferred).
    let openState = await openByTap('open', 'open_failed');
    if (!openState) {
      return { label: spec.label, ok: false, hitInnerIcon, steps, violations };
    }
    let reopenedOnce = false;

    // 2. Second tap on same trigger closes & stays closed; 3rd tap reopens.
    const retapMode = spec.retap ?? 'auto';
    if (retapMode === false) {
      steps['retap'] = 'skipped';
    } else if (
      retapMode === 'auto'
      && (!openState.topIsTrigger || openState.triggerInert)
    ) {
      steps['retap'] = 'covered-by-modal';
    } else {
      const pt = await refreshPoint();
      await dispatchPointerTap(cdp, pt, spec.modality);
      await verifyClosed('retap', 'retap_did_not_close', { guardReopen: true });
      openState = await openByTap('reopen', 'reopen_failed');
      reopenedOnce = openState !== null;
      if (!openState) {
        return { label: spec.label, ok: false, hitInnerIcon, steps, violations };
      }
    }

    const ensureReopened = async (stepName: string): Promise<OverlayProbe | null> => {
      const name = reopenedOnce ? stepName : 'reopen';
      const next = await openByTap(name, 'reopen_failed');
      if (next) reopenedOnce = true;
      return next;
    };

    // 3. Outside / backdrop tap dismiss.
    const outsideMode = spec.outsideTap ?? 'auto';
    if (
      outsideMode === false
      || (outsideMode === 'auto' && (openState.docked || openState.nonDismissible))
    ) {
      steps['outside'] = 'skipped';
    } else {
      const outPt = spec.outsidePoint ?? await findSafeOutsidePoint(
        cdp, spec.triggerSelector, ovSel, scrimSel, baseline.openOverlays,
        spec.avoidSelectors ?? [],
      );
      if (!outPt) {
        if (outsideMode === true) {
          fail('outside', 'outside_point_missing', 'no safe outside coordinate found');
        } else {
          steps['outside'] = 'skipped';
        }
      } else {
        await dispatchPointerTap(cdp, outPt, spec.modality);
        await verifyClosed('outside', 'outside_did_not_close');
        openState = await ensureReopened('reopen_after_outside');
        if (!openState) {
          return { label: spec.label, ok: false, hitInnerIcon, steps, violations };
        }
      }
    }

    // 4. Optional explicit close / Cancel button.
    if (spec.closeButtonSelector) {
      const cb = await probeTrigger(cdp, spec.closeButtonSelector);
      const cbHit = cb.found && cb.rect
        ? chooseTriggerHitPoint(cb.rect, cb.iconRect, cb.viewport, 'icon')
        : null;
      if (!cbHit) {
        fail('close_button', 'close_button_did_not_close', `close button missing: ${spec.closeButtonSelector}`);
        await forceCloseFreshOverlays(cdp, ovSel, baseline.openOverlays);
      } else {
        await dispatchPointerTap(cdp, cbHit.point, spec.modality);
        await verifyClosed('close_button', 'close_button_did_not_close', { focus: checkFocus });
      }
      openState = await ensureReopened('reopen_after_close_button');
      if (!openState) {
        return { label: spec.label, ok: false, hitInnerIcon, steps, violations };
      }
    }

    // 5. Optional touch swipe-to-dismiss (e.g. mobile sheet / drawer).
    if (spec.swipeDismiss) {
      const sw = spec.swipeDismiss;
      const hp = await probeTrigger(cdp, sw.handleSelector);
      const hHit = hp.found && hp.rect
        ? chooseTriggerHitPoint(hp.rect, null, hp.viewport, 'center')
        : null;
      if (!hHit) {
        fail('swipe', 'swipe_did_not_close', `swipe handle missing: ${sw.handleSelector}`);
        await forceCloseFreshOverlays(cdp, ovSel, baseline.openOverlays);
      } else {
        const dist = sw.distancePx ?? 280;
        const to: ViewportPoint = sw.direction === 'down'
          ? { x: hHit.point.x, y: Math.min(hp.viewport.height - 4, hHit.point.y + dist) }
          : sw.direction === 'left'
            ? { x: Math.max(4, hHit.point.x - dist), y: hHit.point.y }
            : { x: Math.min(hp.viewport.width - 4, hHit.point.x + dist), y: hHit.point.y };
        await dispatchTouchSwipe(cdp, hHit.point, to, {
          steps: sw.steps,
          stepDelayMs: sw.stepDelayMs,
        });
        await verifyClosed('swipe', 'swipe_did_not_close');
      }
      openState = await ensureReopened('reopen_after_swipe');
      if (!openState) {
        return { label: spec.label, ok: false, hitInnerIcon, steps, violations };
      }
    }

    // 6. Optional Tab dismiss (e.g. menu).
    if (spec.tabDismiss) {
      await dispatchKey(cdp, 'Tab');
      await verifyClosed('tab', 'tab_did_not_close');
      openState = await ensureReopened('reopen_after_tab');
      if (!openState) {
        return { label: spec.label, ok: false, hitInnerIcon, steps, violations };
      }
    }

    // 7. Optional sibling trigger (1-tap switch vs dismiss-then-open).
    if (spec.sibling) {
      const sib = spec.sibling;
      const sp = await probeTrigger(cdp, sib.selector, true);
      const sHit = sp.found && sp.rect
        ? chooseTriggerHitPoint(sp.rect, sp.iconRect, sp.viewport, hitTarget)
        : null;
      const sibCode: RoundtripViolationCode =
        sib.mode === 'switch' ? 'sibling_switch_failed' : 'sibling_dismiss_failed';
      if (!sHit) {
        fail('sibling', sibCode, `sibling trigger missing: ${sib.selector}`);
        await forceCloseFreshOverlays(cdp, ovSel, baseline.openOverlays);
      } else {
        const checkSibOpen = async (): Promise<boolean> => {
          if (sib.isSiblingOpenExpr) {
            return Boolean(await evalBody(cdp, `return Boolean(${sib.isSiblingOpenExpr});`));
          }
          const st = await probeOverlay(cdp, sib.selector, ovSel, baseline.openOverlays, sHit.point);
          return st.open && st.ariaExpanded === 'true';
        };
        await dispatchPointerTap(cdp, sHit.point, spec.modality);
        if (sib.mode === 'dismiss-then-open') {
          const closed = await waitForOverlayState(
            cdp, spec.triggerSelector, ovSel, baseline.openOverlays, point, false, timeoutMs,
          );
          await waitFrames(cdp, 2);
          if (closed.open || await checkSibOpen()) {
            fail('sibling', sibCode, 'first outside tap on sibling did not dismiss-only');
          } else {
            verifyExpanded('sibling', closed.ariaExpanded, 'false');
            await dispatchPointerTap(cdp, sHit.point, spec.modality);
            await waitForOverlayState(
              cdp, sib.selector, ovSel, baseline.openOverlays, sHit.point, true, timeoutMs,
            );
            if (!(await checkSibOpen())) {
              fail('sibling', sibCode, 'second tap on sibling did not open sibling overlay');
            }
          }
        } else {
          const deadline = Date.now() + timeoutMs;
          let ok = false;
          while (Date.now() < deadline) {
            const a = await probeTrigger(cdp, spec.triggerSelector);
            if (a.ariaExpanded === 'false' && await checkSibOpen()) {
              ok = true;
              break;
            }
            await sleep(25);
          }
          if (!ok) {
            fail('sibling', sibCode, 'single tap on sibling did not close A and open B');
          }
        }
        await dispatchKey(cdp, 'Escape');
        const sibClosed = await waitForOverlayState(
          cdp, sib.selector, ovSel, baseline.openOverlays, sHit.point, false, timeoutMs,
        );
        if (sibClosed.open) {
          fail('sibling', sibCode, 'Escape did not close sibling overlay');
          await forceCloseFreshOverlays(cdp, ovSel, baseline.openOverlays);
        } else if (checkFocus) {
          const sfp = await waitForTriggerFocus(cdp, sib.selector, timeoutMs);
          if (!sfp.focused) {
            fail('sibling', 'focus_not_restored', `sibling focus landed on ${sfp.activeDesc}`);
          }
        }
        passIfClean('sibling');
      }
      openState = await ensureReopened('reopen_after_sibling');
      if (!openState) {
        return { label: spec.label, ok: false, hitInnerIcon, steps, violations };
      }
    }

    // 8. Optional action-item select closes overlay.
    if (spec.actionSelector) {
      const ap = await probeTrigger(cdp, spec.actionSelector);
      const aHit = ap.found && ap.rect
        ? chooseTriggerHitPoint(ap.rect, ap.iconRect, ap.viewport, 'center')
        : null;
      if (!aHit) {
        fail('action_select', 'action_did_not_close', `action item missing: ${spec.actionSelector}`);
        await forceCloseFreshOverlays(cdp, ovSel, baseline.openOverlays);
      } else {
        await dispatchPointerTap(cdp, aHit.point, spec.modality);
        await verifyClosed('action_select', 'action_did_not_close');
      }
      openState = await ensureReopened('reopen_after_action');
      if (!openState) {
        return { label: spec.label, ok: false, hitInnerIcon, steps, violations };
      }
    }

    // 9. Escape dismiss + focus restore + residue check.
    await dispatchKey(cdp, 'Escape');
    await verifyClosed('escape', 'escape_did_not_close', {
      focus: checkFocus && checkPtrEscFocus,
    });

    // 10. Keyboard Enter / Space open + Escape dismiss + focus restore.
    for (const k of keyboardKeys) {
      const step = k === 'Enter' ? 'key_enter' : 'key_space';
      await focusTriggerForKeyboard(cdp, spec.triggerSelector, lastTouchTapMs);
      await dispatchKey(cdp, k);
      const st = await waitForOverlayState(
        cdp, spec.triggerSelector, ovSel, baseline.openOverlays, point, true, timeoutMs,
      );
      if (!st.open) {
        fail(step, 'keyboard_open_failed', `${k} did not open overlay`);
        continue;
      }
      await waitFrames(cdp, 2);
      const settled = await probeOverlay(
        cdp, spec.triggerSelector, ovSel, baseline.openOverlays, point,
      );
      verifyExpanded(step, settled.ariaExpanded, 'true');
      await dispatchKey(cdp, 'Escape');
      await verifyClosed(step, 'escape_did_not_close', { focus: checkFocus });
    }
  } finally {
    const tail = await probeOverlay(
      cdp, spec.triggerSelector, ovSel, baseline.openOverlays, point,
    );
    if (tail.open) {
      await forceCloseFreshOverlays(cdp, ovSel, baseline.openOverlays);
    }
  }

  return {
    label: spec.label,
    ok: violations.length === 0,
    hitInnerIcon,
    steps,
    violations,
  };
}

interface DisclosureState {
  readonly found: boolean;
  readonly expanded: string | null;
  readonly focused: boolean;
  readonly activeDesc: string;
}

async function readDisclosure(
  cdp: RoundtripCdp,
  selector: string,
): Promise<DisclosureState> {
  return (await evalBody(cdp, `
    ${DOM_HELPERS_JS}
    const el = __rtFind(${JSON.stringify(selector)});
    const ae = document.activeElement;
    if (!el) return { found: false, expanded: null, focused: false, activeDesc: __rtDesc(ae) };
    const expanded = el.tagName === 'SUMMARY'
      ? String(Boolean(el.parentElement && el.parentElement.hasAttribute('open')))
      : el.getAttribute('aria-expanded');
    return {
      found: true,
      expanded,
      focused: ae === el || Boolean(ae && el.contains(ae)),
      activeDesc: __rtDesc(ae),
    };
  `)) as DisclosureState;
}

async function waitForDisclosure(
  cdp: RoundtripCdp,
  selector: string,
  want: 'true' | 'false',
  timeoutMs: number,
): Promise<DisclosureState> {
  const deadline = Date.now() + timeoutMs;
  let cur = await readDisclosure(cdp, selector);
  while (cur.expanded !== want && Date.now() < deadline) {
    await sleep(25);
    cur = await readDisclosure(cdp, selector);
  }
  return cur;
}

/**
 * Verifies symmetric tap -> re-tap and Enter -> Space toggling on a disclosure
 * (`[aria-expanded]` control or `<summary>`), restoring its initial state.
 */
export async function auditDisclosureRoundtrip(
  cdp: RoundtripCdp,
  spec: DisclosureRoundtripSpec,
): Promise<RoundtripReport> {
  const timeoutMs = spec.timeoutMs ?? 1200;
  const hitTarget = spec.hitTarget ?? 'icon';
  const violations: RoundtripViolation[] = [];
  const steps: Record<string, RoundtripStepStatus> = {};
  let hitInnerIcon = false;
  let lastTouchTapMs = 0;
  const fail = (step: string, code: RoundtripViolationCode, message: string): void => {
    steps[step] = 'failed';
    violations.push({ code, step, message });
  };

  const baseline = await captureResidue(
    cdp, DEFAULT_OVERLAY_SELECTOR, DEFAULT_SCRIM_SELECTOR, spec.triggerSelector,
  );
  const t0 = await probeTrigger(cdp, spec.triggerSelector, true);
  const d0 = await readDisclosure(cdp, spec.triggerSelector);
  if (!t0.found || !t0.rect || t0.disabled || (d0.expanded !== 'true' && d0.expanded !== 'false')) {
    fail('locate', 'trigger_missing', `disclosure missing/invalid: ${spec.triggerSelector} (expanded=${d0.expanded})`);
    return { label: spec.label, ok: false, hitInnerIcon, steps, violations };
  }
  const initial = d0.expanded;
  const flipped: 'true' | 'false' = initial === 'true' ? 'false' : 'true';

  const tapToggle = async (step: string, want: 'true' | 'false'): Promise<boolean> => {
    const tp = await probeTrigger(cdp, spec.triggerSelector, true);
    const hit = tp.found && tp.rect
      ? chooseTriggerHitPoint(tp.rect, tp.iconRect, tp.viewport, hitTarget)
      : null;
    if (!hit) {
      fail(step, 'trigger_missing', `disclosure disappeared: ${spec.triggerSelector}`);
      return false;
    }
    if (step === 'tap_toggle') hitInnerIcon = hit.hitInnerIcon;
    await dispatchPointerTap(cdp, hit.point, spec.modality);
    const after = await waitForDisclosure(cdp, spec.triggerSelector, want, timeoutMs);
    if (spec.modality === 'touch') lastTouchTapMs = Date.now();
    if (after.expanded !== want) {
      fail(step, 'disclosure_toggle_failed', `expected expanded="${want}", got "${after.expanded}"`);
      return false;
    }
    steps[step] = 'passed';
    return true;
  };

  if (await tapToggle('tap_toggle', flipped)) {
    await tapToggle('retap_restore', initial);
  }

  if (spec.keyboard !== false) {
    const beforeKb = await readDisclosure(cdp, spec.triggerSelector);
    if (beforeKb.expanded === 'true' || beforeKb.expanded === 'false') {
      const kbStart = beforeKb.expanded;
      const kbFlip: 'true' | 'false' = kbStart === 'true' ? 'false' : 'true';
      await focusTriggerForKeyboard(cdp, spec.triggerSelector, lastTouchTapMs);
      await dispatchKey(cdp, 'Enter');
      const afterEnter = await waitForDisclosure(cdp, spec.triggerSelector, kbFlip, timeoutMs);
      if (afterEnter.expanded !== kbFlip) {
        fail('key_enter', 'disclosure_toggle_failed', `Enter expected "${kbFlip}", got "${afterEnter.expanded}"`);
      } else if (!afterEnter.focused) {
        fail('key_enter', 'focus_not_restored', `focus moved to ${afterEnter.activeDesc}`);
      } else {
        steps['key_enter'] = 'passed';
      }

      const wantSpace: 'true' | 'false' = afterEnter.expanded === 'true' ? 'false' : 'true';
      await focusTriggerForKeyboard(cdp, spec.triggerSelector, lastTouchTapMs);
      await dispatchKey(cdp, 'Space');
      const afterSpace = await waitForDisclosure(cdp, spec.triggerSelector, wantSpace, timeoutMs);
      if (afterSpace.expanded !== wantSpace) {
        fail('key_space', 'disclosure_toggle_failed', `Space expected "${wantSpace}", got "${afterSpace.expanded}"`);
      } else if (!afterSpace.focused) {
        fail('key_space', 'focus_not_restored', `focus moved to ${afterSpace.activeDesc}`);
      } else {
        steps['key_space'] = 'passed';
      }
    }
  }

  const res = await waitForCleanResidue(
    cdp, baseline, DEFAULT_OVERLAY_SELECTOR, DEFAULT_SCRIM_SELECTOR, spec.triggerSelector, timeoutMs,
  );
  if (res.length > 0) fail('residue', 'residue', res.join('; '));

  return {
    label: spec.label,
    ok: violations.length === 0,
    hitInnerIcon,
    steps,
    violations,
  };
}

/**
 * Verifies that an active filter clears cleanly on `Escape` (and via an
 * optional clear button).
 */
export async function auditFilterEscapeRoundtrip(
  cdp: RoundtripCdp,
  spec: FilterRoundtripSpec,
): Promise<RoundtripReport> {
  const timeoutMs = spec.timeoutMs ?? 1200;
  const modality = spec.modality ?? 'mouse';
  const query = spec.query ?? 'zzz-roundtrip';
  const violations: RoundtripViolation[] = [];
  const steps: Record<string, RoundtripStepStatus> = {};
  const fail = (step: string, code: RoundtripViolationCode, message: string): void => {
    steps[step] = 'failed';
    violations.push({ code, step, message });
  };

  const readVal = async (): Promise<{ readonly input: string; readonly state: string }> =>
    (await evalBody(cdp, `
      ${DOM_HELPERS_JS}
      const sel = ${JSON.stringify(spec.inputSelector ?? null)};
      const inp = sel ? __rtFind(sel) : null;
      const input = inp && 'value' in inp ? String(inp.value ?? '') : '';
      const state = ${spec.readValueExpr ? `String((${spec.readValueExpr}) ?? '')` : '""'};
      return { input, state };
    `)) as { readonly input: string; readonly state: string };

  const seed = async (): Promise<boolean> => {
    if (spec.inputSelector) {
      const tp = await probeTrigger(cdp, spec.inputSelector, true);
      const hit = tp.found && tp.rect
        ? chooseTriggerHitPoint(tp.rect, null, tp.viewport, 'center')
        : null;
      if (!hit) {
        fail('seed', 'trigger_missing', `filter input missing: ${spec.inputSelector}`);
        return false;
      }
      await dispatchPointerTap(cdp, hit.point, modality);
      await evalBody(cdp, `
        ${DOM_HELPERS_JS}
        const inp = __rtFind(${JSON.stringify(spec.inputSelector)});
        if (inp instanceof HTMLElement) inp.focus({ preventScroll: true });
      `);
      await cdp.send('Input.insertText', { text: query });
    } else if (spec.seedExpr) {
      await evalBody(cdp, spec.seedExpr);
    }
    const deadline = Date.now() + timeoutMs;
    let cur = await readVal();
    while (cur.input === '' && cur.state === '' && Date.now() < deadline) {
      await sleep(25);
      cur = await readVal();
    }
    if (cur.input === '' && cur.state === '') {
      fail('seed', 'filter_not_seeded', 'filter remained empty after seeding');
      return false;
    }
    steps['seed'] = 'passed';
    return true;
  };

  const waitCleared = async (step: string): Promise<void> => {
    const deadline = Date.now() + timeoutMs;
    let cur = await readVal();
    while ((cur.input !== '' || cur.state !== '') && Date.now() < deadline) {
      await sleep(25);
      cur = await readVal();
    }
    if (cur.input !== '' || cur.state !== '') {
      fail(step, 'filter_not_cleared', `remaining input=${JSON.stringify(cur.input)} state=${JSON.stringify(cur.state)}`);
    } else {
      steps[step] = 'passed';
    }
  };

  if (await seed()) {
    await dispatchKey(cdp, 'Escape');
    await waitCleared('escape_clear');
  }

  if (spec.clearButtonSelector && spec.inputSelector && violations.length === 0) {
    if (await seed()) {
      const cp = await probeTrigger(cdp, spec.clearButtonSelector);
      const cHit = cp.found && cp.rect
        ? chooseTriggerHitPoint(cp.rect, cp.iconRect, cp.viewport, 'icon')
        : null;
      if (!cHit) {
        fail('button_clear', 'filter_not_cleared', `clear button missing: ${spec.clearButtonSelector}`);
      } else {
        await dispatchPointerTap(cdp, cHit.point, modality);
        await waitCleared('button_clear');
      }
    }
  }

  return {
    label: spec.label,
    ok: violations.length === 0,
    hitInnerIcon: false,
    steps,
    violations,
  };
}

/**
 * Verifies that a detail pane unwinds cleanly via `Escape` and via Back
 * (visible Back button or `backExpr`) while preserving the active view.
 */
export async function auditDetailUnwindRoundtrip(
  cdp: RoundtripCdp,
  spec: DetailUnwindSpec,
): Promise<RoundtripReport> {
  const timeoutMs = spec.timeoutMs ?? 1500;
  const violations: RoundtripViolation[] = [];
  const steps: Record<string, RoundtripStepStatus> = {};
  const fail = (step: string, code: RoundtripViolationCode, message: string): void => {
    steps[step] = 'failed';
    violations.push({ code, step, message });
  };

  const baseline = await captureResidue(cdp);
  const readState = async (): Promise<{ readonly open: boolean; readonly view: string }> =>
    (await evalBody(cdp, `
      return {
        open: Boolean(${spec.isOpenExpr}),
        view: ${spec.readViewExpr ? `String((${spec.readViewExpr}) ?? '')` : '""'},
      };
    `)) as { readonly open: boolean; readonly view: string };
  const startView = (await readState()).view;

  const openDetail = async (step: string): Promise<boolean> => {
    if (spec.openSelector) {
      const tp = await probeTrigger(cdp, spec.openSelector, true);
      const hit = tp.found && tp.rect
        ? chooseTriggerHitPoint(tp.rect, tp.iconRect, tp.viewport, 'center')
        : null;
      if (!hit) {
        fail(step, 'trigger_missing', `detail opener missing: ${spec.openSelector}`);
        return false;
      }
      await dispatchPointerTap(cdp, hit.point, spec.modality);
    } else if (spec.openExpr) {
      await evalBody(cdp, spec.openExpr);
    }
    const deadline = Date.now() + timeoutMs;
    let cur = await readState();
    while (!cur.open && Date.now() < deadline) {
      await sleep(25);
      cur = await readState();
    }
    if (!cur.open) {
      fail(step, 'detail_not_opened', 'detail pane did not open');
      return false;
    }
    await waitFrames(cdp, 2);
    return true;
  };

  const verifyUnwound = async (step: string, checkFocus: boolean): Promise<void> => {
    const deadline = Date.now() + timeoutMs;
    let cur = await readState();
    while (cur.open && Date.now() < deadline) {
      await sleep(25);
      cur = await readState();
    }
    if (cur.open) {
      fail(step, 'detail_not_closed', 'detail pane stayed open');
      return;
    }
    if (spec.readViewExpr && cur.view !== startView) {
      fail(step, 'detail_not_closed', `view changed from "${startView}" to "${cur.view}"`);
    }
    if (checkFocus && spec.focusRestoreSelector) {
      const fp = await waitForTriggerFocus(cdp, spec.focusRestoreSelector, timeoutMs);
      if (!fp.focused) {
        fail(step, 'focus_not_restored', `focus landed on ${fp.activeDesc}`);
      }
    }
    const res = await waitForCleanResidue(
      cdp, baseline, DEFAULT_OVERLAY_SELECTOR, DEFAULT_SCRIM_SELECTOR,
      spec.focusRestoreSelector ?? 'body', timeoutMs,
    );
    if (res.length > 0) fail(step, 'residue', res.join('; '));
    if (steps[step] !== 'failed') steps[step] = 'passed';
  };

  if (spec.checkEscape !== false) {
    if (await openDetail('escape')) {
      await dispatchKey(cdp, 'Escape');
      await verifyUnwound('escape', true);
    }
  }

  if (spec.backSelector || spec.backExpr) {
    if (await openDetail('back')) {
      let triggered = false;
      if (spec.backSelector) {
        const bp = await probeTrigger(cdp, spec.backSelector);
        const bHit = bp.found && bp.rect && !bp.disabled
          ? chooseTriggerHitPoint(bp.rect, bp.iconRect, bp.viewport, 'icon')
          : null;
        if (bHit) {
          await dispatchPointerTap(cdp, bHit.point, spec.modality);
          triggered = true;
        } else if (spec.requireBackButton) {
          fail('back', 'detail_not_closed', `back button missing: ${spec.backSelector}`);
        }
      }
      if (!triggered && spec.backExpr && steps['back'] !== 'failed') {
        await evalBody(cdp, spec.backExpr);
        triggered = true;
      }
      if (triggered) {
        await verifyUnwound('back', false);
      } else if (steps['back'] !== 'failed') {
        steps['back'] = 'skipped';
        await dispatchKey(cdp, 'Escape');
      }
    }
  }

  return {
    label: spec.label,
    ok: violations.length === 0,
    hitInnerIcon: false,
    steps,
    violations,
  };
}
