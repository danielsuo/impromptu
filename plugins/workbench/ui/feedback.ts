// workbench.feedback — Silent pre-dialog secret-masked viewport capture, lazy <imp-canvas-annotator>, and feedback submit.
import { mintClientOpId } from '@imp/core/dispatch';
import { getResponderChain, getTopFocusLayer, pushFocusScope } from '@imp/core/focus';
import { type KeyPlatform, detectPlatform } from '@imp/core/key';
import { type ReadonlySignal, type Signal, signal } from '@imp/core/reactive';
import { type ResolvedTheme, getResolvedTheme, onThemeChange } from '@imp/theme';
import { type ImpBadge, defineBadge } from '@imp/components/badge';
import { type ImpButton, defineButton } from '@imp/components/button';
import type { AnnotatorShape, AnnotatorTool, ImpCanvasAnnotator } from '@imp/components/canvas_annotator';
import { type ImpCheckbox, defineCheckbox } from '@imp/components/checkbox';
import '@imp/components/dialog';
import type { ImpDialog } from '@imp/components/dialog';
import { type ImpField, defineField } from '@imp/components/field';
import { type ImpIcon, defineIcon } from '@imp/components/icon';
import { type ImpInput, defineInput } from '@imp/components/input';
import { type ImpTextarea, defineTextarea } from '@imp/components/textarea';
import { toast } from '@imp/components/toast';

export interface FeedbackMaskRect {
  readonly x: number;
  readonly y: number;
  readonly width: number;
  readonly height: number;
}

export interface CapturedViewport {
  readonly dataUrl: string;
  readonly width: number;
  readonly height: number;
  readonly scale: number;
  readonly maskedRects: readonly FeedbackMaskRect[];
}

export interface FeedbackImagePayload {
  readonly name: string;
  readonly data_url: string;
}

export interface FeedbackContextPayload {
  readonly url: string;
  readonly view: string;
  readonly thread_id: string;
  readonly focused_pane: string;
  readonly viewport: {
    readonly width: number;
    readonly height: number;
    readonly dpr: number;
    readonly mode: string;
  };
  readonly theme: {
    readonly id: string;
    readonly scheme: string;
    readonly contrast: string;
    readonly density: number;
  };
  readonly ui_version: string;
  readonly sync: {
    readonly phase: string;
    readonly last_seq: number;
    readonly pending_count: number;
  };
  readonly recent_errors: readonly string[];
}

export interface FeedbackSubmitRequest {
  readonly clientOpId: string;
  readonly title: string;
  readonly body: string;
  readonly images: readonly FeedbackImagePayload[];
  readonly context: FeedbackContextPayload | null;
}

export type FeedbackSubmitOutcome =
  | { readonly ok: true; readonly id: string; readonly taskId?: string }
  | { readonly ok: false; readonly retryable: boolean; readonly message: string };

type SwatchKey = 'danger' | 'warn' | 'accent' | 'ok';
type SwatchToken = '--imp-danger' | '--imp-warn' | '--imp-accent' | '--imp-ok';

interface SwatchDef {
  readonly key: SwatchKey;
  readonly token: SwatchToken;
  readonly name: string;
  readonly label: string;
}

interface FeedbackTransientDraft {
  readonly summary: string;
  readonly details: string;
  readonly includeCapture: boolean;
  readonly includeContext: boolean;
  readonly shotExpanded: boolean;
  readonly capture: CapturedViewport | null;
  readonly shapes: readonly AnnotatorShape[];
  readonly extraImages: readonly FeedbackImagePayload[];
  readonly savedAtMs: number;
}

export const MAX_FEEDBACK_BODY = 16_000;
export const MAX_FEEDBACK_IMAGES = 4;
export const MAX_CAPTURE_EDGE_PX = 2560;
export const MAX_CAPTURE_PNG_BYTES = 4 * 1024 * 1024;
export const CAPTURE_TIMEOUT_MS = 250;
export const FEEDBACK_DRAFT_TTL_MS = 10 * 60 * 1000;
/** DOM id for the fixed top-right topbar feedback trigger button. */
export const FEEDBACK_BUTTON_ID = 'imp-wb-feedback-btn';
/** Canonical DOM id for the active feedback modal dialog. */
export const FEEDBACK_DIALOG_ID = 'workbench-feedback-dialog';
/** Minimum (fit-to-stage) zoom multiplier for the feedback screenshot preview. */
export const FEEDBACK_ZOOM_MIN = 1;
/** Maximum zoom multiplier for the feedback screenshot preview. */
export const FEEDBACK_ZOOM_MAX = 5;
/** Multiplicative zoom step for toolbar buttons and keyboard +/- shortcuts. */
export const FEEDBACK_ZOOM_STEP = 1.25;
/** Media query matching compact/coarse-pointer viewports where feedback footer buttons show touch labels. */
export const FEEDBACK_TOUCH_ACTIONS_MEDIA = '(max-width: 34rem), (pointer: coarse)';

/** Platform-aware shortcut badge & accessibility copy for feedback modal footer actions. */
export interface FeedbackActionAffordances {
  readonly platform: KeyPlatform;
  readonly submitBadge: string;
  readonly submitAriaLabel: string;
  readonly submitTitle: string;
  readonly submitKeyShortcuts: string;
  readonly cancelBadge: string;
  readonly cancelAriaLabel: string;
  readonly cancelTitle: string;
  readonly cancelKeyShortcuts: string;
}

/** Resolves desktop shortcut badges and accessible labels for feedback modal footer actions. */
export function getFeedbackActionAffordances(
  platform: KeyPlatform = detectPlatform(),
  touchLayout = false,
): FeedbackActionAffordances {
  const isMac = platform === 'mac';
  const submitBadge = isMac ? '\u2318\u21b5' : 'Ctrl+\u21b5';
  const cancelBadge = 'Esc';
  return Object.freeze({
    platform,
    submitBadge,
    submitAriaLabel: touchLayout
      ? 'Send feedback'
      : (isMac ? 'Send feedback (Command+Enter)' : 'Send feedback (Ctrl+Enter)'),
    submitTitle: touchLayout ? 'Send feedback' : `Send feedback (${submitBadge})`,
    submitKeyShortcuts: isMac ? 'Meta+Enter' : 'Control+Enter',
    cancelBadge,
    cancelAriaLabel: touchLayout ? 'Cancel feedback' : 'Cancel feedback (Escape)',
    cancelTitle: touchLayout ? 'Cancel feedback' : `Cancel feedback (${cancelBadge})`,
    cancelKeyShortcuts: 'Escape',
  });
}

/** Returns true for an unmodified, non-IME, non-repeat Cmd+Enter or Ctrl+Enter submit chord. */
export function isFeedbackSubmitKeyEvent(
  ev: Pick<
    KeyboardEvent,
    'key' | 'metaKey' | 'ctrlKey' | 'altKey' | 'shiftKey' | 'isComposing' | 'keyCode' | 'repeat' | 'defaultPrevented'
  >,
): boolean {
  if (ev.defaultPrevented || ev.repeat || ev.isComposing || ev.keyCode === 229) return false;
  if (ev.key !== 'Enter' || ev.altKey || ev.shiftKey) return false;
  return ev.metaKey !== ev.ctrlKey;
}

/** Zoom/pan transform state relative to the centered 1x fit-to-stage canvas. */
export interface FeedbackZoomState {
  readonly zoom: number;
  readonly panX: number;
  readonly panY: number;
}

/** Stage viewport and untransformed fitted canvas dimensions (CSS px). */
export interface FeedbackZoomMetrics {
  readonly viewW: number;
  readonly viewH: number;
  readonly baseW: number;
  readonly baseH: number;
}

/** Clamps screenshot preview zoom into [1, 5] and pan so the image stays anchored inside the stage. */
export function clampFeedbackZoomPan(
  state: FeedbackZoomState,
  metrics: FeedbackZoomMetrics,
): FeedbackZoomState {
  const rawZ = Number.isFinite(state.zoom) ? state.zoom : FEEDBACK_ZOOM_MIN;
  const zoom = rawZ <= FEEDBACK_ZOOM_MIN + 0.001
    ? FEEDBACK_ZOOM_MIN
    : Math.min(FEEDBACK_ZOOM_MAX, rawZ);
  const maxX = Math.max(0, (Math.max(0, metrics.baseW) * zoom - Math.max(0, metrics.viewW)) / 2);
  const maxY = Math.max(0, (Math.max(0, metrics.baseH) * zoom - Math.max(0, metrics.viewH)) / 2);
  const rawX = zoom === FEEDBACK_ZOOM_MIN || !Number.isFinite(state.panX) ? 0 : state.panX;
  const rawY = zoom === FEEDBACK_ZOOM_MIN || !Number.isFinite(state.panY) ? 0 : state.panY;
  const panX = Math.min(maxX, Math.max(-maxX, rawX));
  const panY = Math.min(maxY, Math.max(-maxY, rawY));
  return { zoom, panX: panX === 0 ? 0 : panX, panY: panY === 0 ? 0 : panY };
}

/** Computes a clamped zoom/pan update keeping the focal point (relative to stage center) pinned. */
export function zoomFeedbackAtPoint(
  current: FeedbackZoomState,
  nextZoom: number,
  focalX: number,
  focalY: number,
  metrics: FeedbackZoomMetrics,
  nextFocalX = focalX,
  nextFocalY = focalY,
): FeedbackZoomState {
  const target = Number.isFinite(nextZoom) ? nextZoom : current.zoom;
  const zoom = Math.min(FEEDBACK_ZOOM_MAX, Math.max(FEEDBACK_ZOOM_MIN, target));
  const ratio = current.zoom > 0 ? zoom / current.zoom : 1;
  const panX = nextFocalX - (focalX - current.panX) * ratio;
  const panY = nextFocalY - (focalY - current.panY) * ratio;
  return clampFeedbackZoomPan({ zoom, panX, panY }, metrics);
}

export const SECRET_REGION_SELECTOR = [
  'input[type="password"]',
  'imp-input[type="password"]',
  '[data-imp-secret]',
  '[data-secret]',
  '[data-setting-control="secret"]',
].join(', ');

const ALLOWED_FEEDBACK_IMAGE_MIMES = new Set(['image/png', 'image/jpeg', 'image/webp', 'image/gif']);

const SECRET_AUTOCOMPLETE_RE = /\b(?:current-password|new-password|one-time-code)\b/i;
const FRAME_REGION_SELECTOR = 'imp-frame, iframe';
const STRIP_CAPTURE_TAGS = new Set([
  'SCRIPT',
  'NOSCRIPT',
  'STYLE',
  'LINK',
  'TEMPLATE',
  'OBJECT',
  'EMBED',
  'VIDEO',
  'AUDIO',
  'SOURCE',
  'TRACK',
  'IMP-TOOLTIP',
]);
const SVG_NS = 'http://www.w3.org/2000/svg';
const XLINK_NS = 'http://www.w3.org/1999/xlink';
const MASK_BLEED_PX = 2;
const SVG_DECODE_TIMEOUT_MS = 750;
const PNG_ENCODE_TIMEOUT_MS = 1_500;

const SWATCH_DEFS: readonly SwatchDef[] = [
  { key: 'danger', token: '--imp-danger', name: 'Red', label: 'Red ink' },
  { key: 'warn', token: '--imp-warn', name: 'Amber', label: 'Amber ink' },
  { key: 'accent', token: '--imp-accent', name: 'Blue', label: 'Blue ink' },
  { key: 'ok', token: '--imp-ok', name: 'Green', label: 'Green ink' },
];

const PEM_BLOCK_RE = /-----BEGIN [A-Z0-9 ]+-----[\s\S]*?-----END [A-Z0-9 ]+-----/g;
const AUTH_HEADER_RE = /\b(authorization\s*[=:]\s*)(?:(?:Bearer|Basic)\s+)?[^\s,;}\]]+/gi;
const BEARER_RE = /\b(Bearer|Basic)\s+[A-Za-z0-9._~+/=-]{6,}/gi;
const PREFIXED_KEY_RE =
  /\b(?:(?:sk|pk|rk|ghp|gho|ghs|github_pat|glpat|xox[abprs])[-_][A-Za-z0-9_-]{7,}|AIza[A-Za-z0-9_-]{8,})\b/g;
const URL_CRED_RE = /([a-z][a-z0-9+.-]*:\/\/[^/\s:@]+:)[^@\s/]+(@)/gi;
const QUERY_SECRET_RE = /([?&](?:token|auth|auth_token|access_token|api_key|apikey|key|secret|password|sig|signature)=)[^&#\s]*/gi;
const KV_SECRET_RE =
  /\b([a-z0-9_.-]*(?:api[_-]?key|auth[_-]?token|access[_-]?token|refresh[_-]?token|client[_-]?secret|private[_-]?key|password|passwd|secret|token))\s*([=:])\s*(?:"[^"]*"|'[^']*'|[^\s,;}\]]+)/gi;
const CSS_URL_RE = /url\(\s*(?:"([^"]*)"|'([^']*)'|([^'")\s]+))\s*\)/gi;
const CSS_VP_UNIT_RE = /(?<![a-z0-9_.-])(-?\d+(?:\.\d+)?)[sdl]?v(w|h|i|b|min|max)\b/gi;
const XML_FORBIDDEN_CHAR_RE = /[\x00-\x08\x0B\x0C\x0E-\x1F\uFFFE\uFFFF]/g;

type FeedbackIconName =
  | 'bug'
  | 'chevron'
  | 'camera'
  | 'image'
  | 'trash'
  | 'box'
  | 'arrow'
  | 'pen'
  | 'redact'
  | 'pan'
  | 'zoomIn'
  | 'zoomOut'
  | 'undo'
  | 'clear';

const ICON_PATHS: Readonly<Record<FeedbackIconName, readonly string[]>> = {
  bug: [
    'M8 2l1.88 1.88',
    'M14.12 3.88L16 2',
    'M9 7.13v-1a3 3 0 1 1 6 0v1',
    'M12 20c-3.3 0-6-2.7-6-6v-3a4 4 0 0 1 4-4h4a4 4 0 0 1 4 4v3c0 3.3-2.7 6-6 6Z',
    'M12 20v-9',
    'M6.53 9C4.6 8.8 3 7.1 3 5',
    'M6 13H2',
    'M3 21c0-2.1 1.7-3.9 3.8-4',
    'M20.97 5c0 2.1-1.6 3.8-3.5 4',
    'M22 13h-4',
    'M17.2 17c2.1.1 3.8 1.9 3.8 4',
  ],
  chevron: ['M9 18l6-6-6-6'],
  camera: [
    'M14.5 4h-5L7 7H4a2 2 0 0 0-2 2v9a2 2 0 0 0 2 2h16a2 2 0 0 0 2-2V9a2 2 0 0 0-2-2h-3l-2.5-3Z',
    'M15 13a3 3 0 1 1-6 0 3 3 0 0 1 6 0Z',
  ],
  image: [
    'M5 3h14a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2Z',
    'M10.5 8.5a1.5 1.5 0 1 1-3 0 1.5 1.5 0 0 1 3 0Z',
    'M21 15l-5-5L5 21',
  ],
  trash: [
    'M3 6h18',
    'M8 6V4a1 1 0 0 1 1-1h6a1 1 0 0 1 1 1v2',
    'M19 6v14a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V6',
    'M10 11v6',
    'M14 11v6',
  ],
  box: ['M5 5h14a2 2 0 0 1 2 2v10a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V7a2 2 0 0 1 2-2Z'],
  arrow: ['M6 18L18 6', 'M9 6h9v9'],
  pen: ['M17 3a2.83 2.83 0 0 1 4 4L8 20l-5 1 1-5Z'],
  redact: [
    'M5 5h14a2 2 0 0 1 2 2v10a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V7a2 2 0 0 1 2-2Z',
    'M4 15L14 5',
    'M7 19L19 7',
    'M13 19l7-7',
  ],
  pan: [
    'M18 11V6a2 2 0 0 0-4 0v5',
    'M14 10V4a2 2 0 0 0-4 0v6',
    'M10 10.5V6a2 2 0 0 0-4 0v8',
    'M18 8a2 2 0 1 1 4 0v6a8 8 0 0 1-8 8h-2c-2.8 0-4.5-.86-5.99-2.34l-3.6-3.6a2 2 0 0 1 2.83-2.82L7 15',
  ],
  zoomIn: [
    'M11 19a8 8 0 1 0 0-16 8 8 0 0 0 0 16Z',
    'M21 21l-4.35-4.35',
    'M11 8v6',
    'M8 11h6',
  ],
  zoomOut: [
    'M11 19a8 8 0 1 0 0-16 8 8 0 0 0 0 16Z',
    'M21 21l-4.35-4.35',
    'M8 11h6',
  ],
  undo: ['M9 14L4 9l5-5', 'M4 9h10.5a5.5 5.5 0 0 1 0 11H12'],
  clear: [
    'M7 21h12',
    'M5.5 13.5l8-8a2.12 2.12 0 0 1 3 0l4 4a2.12 2.12 0 0 1 0 3L13 20H8l-2.5-2.5a2.83 2.83 0 0 1 0-4Z',
    'M15 18l-6.5-6.5',
  ],
};

function makeIcon(doc: Document, name: FeedbackIconName, className?: string): SVGSVGElement {
  const svg = doc.createElementNS(SVG_NS, 'svg');
  svg.setAttribute('viewBox', '0 0 24 24');
  svg.setAttribute('fill', 'none');
  svg.setAttribute('stroke', 'currentColor');
  svg.setAttribute('stroke-width', '1.75');
  svg.setAttribute('stroke-linecap', 'round');
  svg.setAttribute('stroke-linejoin', 'round');
  svg.setAttribute('aria-hidden', 'true');
  svg.setAttribute('focusable', 'false');
  svg.setAttribute('class', className ? `imp-wb-fb-icon ${className}` : 'imp-wb-fb-icon');
  for (const d of ICON_PATHS[name]) {
    const path = doc.createElementNS(SVG_NS, 'path');
    path.setAttribute('d', d);
    svg.append(path);
  }
  return svg;
}

/** Scrubs credentials, bearer tokens, prefixed API keys, PEM blocks, and secret query/KV values. */
export function scrubSecrets(raw: string): string {
  if (!raw) return '';
  return raw
    .replace(PEM_BLOCK_RE, '[REDACTED_PRIVATE_KEY]')
    .replace(URL_CRED_RE, '$1[REDACTED]$2')
    .replace(QUERY_SECRET_RE, '$1[REDACTED]')
    .replace(AUTH_HEADER_RE, '$1[REDACTED]')
    .replace(BEARER_RE, '$1 [REDACTED]')
    .replace(KV_SECRET_RE, '$1$2[REDACTED]')
    .replace(PREFIXED_KEY_RE, '[REDACTED]');
}

export function sanitizeFeedbackUrl(rawUrl: string): string {
  try {
    const u = new URL(rawUrl);
    u.username = '';
    u.password = '';
    u.hash = '';
    for (const k of [...u.searchParams.keys()]) {
      if (/(?:token|auth|key|secret|password|passwd|sig|session|cap)/i.test(k)) {
        u.searchParams.set(k, '[REDACTED]');
      }
    }
    return scrubSecrets(`${u.pathname}${u.search}`);
  } catch {
    return scrubSecrets(rawUrl);
  }
}

function isPasswordImpInput(el: Element): boolean {
  if (el.tagName.toUpperCase() !== 'IMP-INPUT') return false;
  if ((el.getAttribute('type') ?? '').toLowerCase() === 'password') return true;
  return 'type' in el && (el as { type?: unknown }).type === 'password';
}

export function isSecretElement(el: Element): boolean {
  if (el.matches(SECRET_REGION_SELECTOR) || el.closest(SECRET_REGION_SELECTOR) !== null) return true;
  if (isPasswordImpInput(el)) return true;
  const hostInput = el.closest('imp-input');
  if (hostInput && isPasswordImpInput(hostInput)) return true;
  if (el instanceof HTMLInputElement) {
    if (el.type.toLowerCase() === 'password') return true;
    const ac = el.getAttribute('autocomplete');
    if (ac && SECRET_AUTOCOMPLETE_RE.test(ac)) return true;
  }
  return false;
}

function clampRect(raw: DOMRectReadOnly, vpW: number, vpH: number, bleed = 0): FeedbackMaskRect | null {
  if (raw.width <= 0 || raw.height <= 0) return null;
  const x0 = Math.max(0, Math.floor(raw.left - bleed));
  const y0 = Math.max(0, Math.floor(raw.top - bleed));
  const x1 = Math.min(vpW, Math.ceil(raw.right + bleed));
  const y1 = Math.min(vpH, Math.ceil(raw.bottom + bleed));
  if (x1 <= x0 || y1 <= y0) return null;
  return Object.freeze({ x: x0, y: y0, width: x1 - x0, height: y1 - y0 });
}

function isNodeRendered(el: Element): boolean {
  if (el instanceof HTMLElement && el.hidden) return false;
  const cs = el.ownerDocument.defaultView?.getComputedStyle(el);
  if (!cs) return true;
  return cs.display !== 'none' && cs.visibility !== 'hidden' && Number.parseFloat(cs.opacity || '1') > 0;
}

/** Collects every visible secret region bounding box before any viewport pixel is painted. */
export function collectSecretMaskRects(doc: Document, vpW: number, vpH: number): readonly FeedbackMaskRect[] {
  const rects: FeedbackMaskRect[] = [];
  const seen = new Set<Element>();
  const addIfRendered = (el: Element): void => {
    if (seen.has(el)) return;
    seen.add(el);
    if (!isNodeRendered(el)) return;
    const r = clampRect(el.getBoundingClientRect(), vpW, vpH, MASK_BLEED_PX);
    if (r) rects.push(r);
  };
  for (const el of doc.querySelectorAll(SECRET_REGION_SELECTOR)) addIfRendered(el);
  for (const el of doc.querySelectorAll('input[autocomplete], imp-input')) {
    if (isSecretElement(el)) addIfRendered(el);
  }
  return Object.freeze(rects);
}

function blobToDataUrl(blob: Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const fr = new FileReader();
    fr.onload = () => (typeof fr.result === 'string' ? resolve(fr.result) : reject(new Error('Invalid image data')));
    fr.onerror = () => reject(fr.error ?? new Error('Read failed'));
    fr.readAsDataURL(blob);
  });
}

function canvasToBlob(canvas: HTMLCanvasElement): Promise<Blob | null> {
  return new Promise((resolve) => {
    try {
      canvas.toBlob((blob) => resolve(blob), 'image/png');
    } catch {
      resolve(null);
    }
  });
}

function isTransparentColor(c: string): boolean {
  if (!c || c === 'transparent') return true;
  if (c.startsWith('rgba(') && /,\s*0(?:\.0+)?\s*\)$/.test(c)) return true;
  if (/\/\s*0(?:\.0+)?%?\s*\)$/.test(c)) return true;
  return false;
}

function isSafeInlineAssetUrl(target: string): boolean {
  const t = target.trim();
  return /^data:/i.test(t) || t.startsWith('#');
}

function hasUnsafeInlineUrl(css: string): boolean {
  let unsafe = false;
  css.replace(CSS_URL_RE, (_full, dq?: string, sq?: string, uq?: string) => {
    if (!isSafeInlineAssetUrl(dq ?? sq ?? uq ?? '')) unsafe = true;
    return '';
  });
  return unsafe;
}

function rewriteViewportUnits(segment: string, vpW: number, vpH: number): string {
  return segment.replace(CSS_VP_UNIT_RE, (full, rawNum: string, rawAxis: string) => {
    const n = Number.parseFloat(rawNum);
    if (!Number.isFinite(n)) return full;
    const axis = rawAxis.toLowerCase();
    const basis =
      axis === 'w' || axis === 'i'
        ? vpW
        : axis === 'h' || axis === 'b'
          ? vpH
          : axis === 'min'
            ? Math.min(vpW, vpH)
            : Math.max(vpW, vpH);
    return `${Number(((n * basis) / 100).toFixed(2))}px`;
  });
}

function sanitizeCaptureCssLeaf(css: string, vpW: number, vpH: number): string {
  // Strip non-data/non-fragment `url(...)` references and rewrite viewport units outside preserved
  // `url(data:...)` spans so base64 payloads are never mutated.
  const preserved: string[] = [];
  const masked = css.replace(CSS_URL_RE, (full, dq?: string, sq?: string, uq?: string) => {
    if (!isSafeInlineAssetUrl(dq ?? sq ?? uq ?? '')) return 'none';
    const idx = preserved.push(full) - 1;
    return `__IMP_CAPTURE_URL_${idx}__`;
  });
  const rewritten = rewriteViewportUnits(masked, vpW, vpH);
  return preserved.length === 0
    ? rewritten
    : rewritten.replace(/__IMP_CAPTURE_URL_(\d+)__/g, (_m, idx: string) => preserved[Number(idx)] ?? 'none');
}

interface ScopeRuleLike extends CSSRule {
  readonly start: string | null;
  readonly end: string | null;
  readonly cssRules: CSSRuleList;
}

interface GroupingConditionRuleLike extends CSSRule {
  readonly conditionText: string;
  readonly cssRules: CSSRuleList;
}

interface LayerBlockRuleLike extends CSSRule {
  readonly name: string;
  readonly cssRules: CSSRuleList;
}

function isScopeRule(rule: CSSRule): rule is ScopeRuleLike {
  return 'cssRules' in rule && 'start' in rule && 'end' in rule;
}

function isGroupingConditionRule(rule: CSSRule): rule is GroupingConditionRuleLike {
  return 'cssRules' in rule && 'conditionText' in rule;
}

function isLayerBlockRule(rule: CSSRule): rule is LayerBlockRuleLike {
  return 'cssRules' in rule && 'name' in rule && !('selectorText' in rule);
}

function serializeCssRuleList(rules: CSSRuleList, win: Window, vpW: number, vpH: number, out: string[]): void {
  for (let i = 0; i < rules.length; i++) {
    const rule = rules[i];
    if (!rule) continue;
    const ctor = rule.constructor.name;
    if (ctor === 'CSSStartingStyleRule' || ctor === 'CSSImportRule') continue;
    if (ctor === 'CSSFontFaceRule') {
      const { cssText: faceCss } = rule;
      if (!/url\(\s*['"]?(?!data:)/i.test(faceCss)) out.push(faceCss);
      continue;
    }
    if (ctor === 'CSSMediaRule' && isGroupingConditionRule(rule)) {
      let matches = false;
      try {
        matches = win.matchMedia(rule.conditionText).matches;
      } catch {
        matches = false;
      }
      if (matches) serializeCssRuleList(rule.cssRules, win, vpW, vpH, out);
      continue;
    }
    if (ctor === 'CSSScopeRule' && isScopeRule(rule)) {
      const inner: string[] = [];
      serializeCssRuleList(rule.cssRules, win, vpW, vpH, inner);
      if (inner.length > 0) {
        const start = rule.start ? ` (${rule.start})` : '';
        const end = rule.end ? ` to (${rule.end})` : '';
        out.push(`@scope${start}${end} {\n${inner.join('\n')}\n}`);
      }
      continue;
    }
    if (ctor === 'CSSLayerBlockRule' && isLayerBlockRule(rule)) {
      const inner: string[] = [];
      serializeCssRuleList(rule.cssRules, win, vpW, vpH, inner);
      if (inner.length > 0) {
        const header = rule.name ? `@layer ${rule.name}` : '@layer';
        out.push(`${header} {\n${inner.join('\n')}\n}`);
      }
      continue;
    }
    if ((ctor === 'CSSSupportsRule' || ctor === 'CSSContainerRule') && isGroupingConditionRule(rule)) {
      const inner: string[] = [];
      serializeCssRuleList(rule.cssRules, win, vpW, vpH, inner);
      if (inner.length > 0) {
        const at = ctor === 'CSSSupportsRule' ? '@supports' : '@container';
        out.push(`${at} ${rule.conditionText} {\n${inner.join('\n')}\n}`);
      }
      continue;
    }
    if (rule instanceof CSSStyleRule && rule.selectorText.trim() === ':not(:defined)') continue;
    const { cssText: ruleCss } = rule;
    out.push(sanitizeCaptureCssLeaf(ruleCss, vpW, vpH));
  }
}

function collectInlinedStyles(doc: Document, win: Window, vpW: number, vpH: number): string {
  const chunks: string[] = [];
  const appendSheet = (sheet: CSSStyleSheet): void => {
    if (sheet.disabled) return;
    if (sheet.media.length > 0) {
      try {
        if (!win.matchMedia(sheet.media.mediaText).matches) return;
      } catch {
        return;
      }
    }
    let rules: CSSRuleList;
    try {
      rules = sheet.cssRules;
    } catch {
      return;
    }
    serializeCssRuleList(rules, win, vpW, vpH, chunks);
  };
  for (let i = 0; i < doc.styleSheets.length; i++) {
    const sheet = doc.styleSheets[i];
    if (sheet) appendSheet(sheet);
  }
  if (Array.isArray(doc.adoptedStyleSheets)) {
    for (const sheet of doc.adoptedStyleSheets) appendSheet(sheet);
  }
  return chunks.join('\n');
}

function buildCaptureSettleCss(vpW: number, vpH: number, theme: ResolvedTheme): string {
  const c = theme.colors;
  return [
    `html[data-imp-capture="1"] { inline-size: ${vpW}px; block-size: ${vpH}px; margin: 0; overflow: hidden; color-scheme: ${theme.scheme}; background: ${c['--imp-bg']}; }`,
    `html[data-imp-capture="1"] > body { inline-size: ${vpW}px; block-size: ${vpH}px; margin: 0; overflow: hidden; }`,
    'html[data-imp-capture="1"], html[data-imp-capture="1"] *, html[data-imp-capture="1"] *::before, html[data-imp-capture="1"] *::after { transition: none; animation-duration: 0s; animation-delay: 0s; content-visibility: visible; caret-color: transparent; }',
    `html[data-imp-capture="1"] [data-imp-capture-redacted="1"] { background: ${c['--imp-surface-3']}; color: transparent; border-color: ${c['--imp-border']}; box-shadow: none; user-select: none; }`,
    'html[data-imp-capture="1"] [data-imp-capture-redacted="1"]::before, html[data-imp-capture="1"] [data-imp-capture-redacted="1"]::after { content: none; display: none; background: none; }',
    `html[data-imp-capture="1"] [data-imp-capture-frame="1"] { display: flex; align-items: center; justify-content: center; box-sizing: border-box; padding: 8px 12px; background: ${c['--imp-surface-2']}; border: 1px solid ${c['--imp-border']}; border-radius: 6px; color: ${c['--imp-fg-muted']}; font: 500 11px/1.3 ${theme.fontSans}; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }`,
    'html[data-imp-capture="1"] dialog[open] { position: fixed; z-index: 9999; }',
    'html[data-imp-capture="1"] [data-imp-capture-toplayer-root="1"] { position: fixed; inset: 0; z-index: 9999; pointer-events: none; overflow: visible; transform: none; }',
    'html[data-imp-capture="1"] [data-imp-capture-scope-shell="1"] { display: contents; position: static; transform: none; filter: none; contain: none; clip-path: none; overflow: visible; }',
  ].join('\n');
}

function matchesSelectorSafe(el: Element, selector: string): boolean {
  if (typeof el.matches !== 'function') return false;
  try {
    return el.matches(selector);
  } catch {
    return false;
  }
}

interface CaptureTopLayerEntry {
  readonly live: HTMLElement;
  readonly copy: HTMLElement;
  readonly modal: boolean;
  readonly seq: number;
}

function shouldStripCaptureElement(el: Element): boolean {
  if (STRIP_CAPTURE_TAGS.has(el.tagName.toUpperCase())) return true;
  if (el.id === FEEDBACK_DIALOG_ID) return true;
  if (el instanceof HTMLElement) {
    if (el.dataset['widget'] === 'workbench.feedback') return true;
    if (el.hasAttribute('popover')) {
      try {
        if (!el.matches(':popover-open')) return true;
      } catch {
        return true;
      }
    }
  }
  if (el instanceof HTMLDialogElement && !el.open) return true;
  return false;
}

function wipeRedactedClone(win: Window, live: Element, copy: Element): void {
  const rect = live.getBoundingClientRect();
  const cs = win.getComputedStyle(live);
  copy.replaceChildren();
  for (const name of copy.getAttributeNames()) {
    const lower = name.toLowerCase();
    if (
      lower.startsWith('data-') ||
      lower.startsWith('aria-') ||
      lower === 'value' ||
      lower === 'placeholder' ||
      lower === 'title' ||
      lower === 'alt' ||
      lower === 'src' ||
      lower === 'srcset' ||
      lower === 'href' ||
      lower === 'xlink:href'
    ) {
      copy.removeAttribute(name);
    }
  }
  copy.removeAttributeNS(XLINK_NS, 'href');
  if (copy instanceof HTMLInputElement) copy.setAttribute('type', 'text');
  if (copy instanceof HTMLElement) {
    if (cs.display === 'inline') copy.style.display = 'inline-block';
    if (rect.width > 0 && rect.height > 0) {
      const wPx = `${Number(rect.width.toFixed(2))}px`;
      const hPx = `${Number(rect.height.toFixed(2))}px`;
      copy.style.boxSizing = 'border-box';
      copy.style.inlineSize = wPx;
      copy.style.blockSize = hPx;
      copy.style.minInlineSize = wPx;
      copy.style.minBlockSize = hPx;
      copy.style.flexShrink = '0';
    }
    copy.style.background = 'none';
    copy.style.backgroundColor = 'transparent';
    copy.style.backgroundImage = 'none';
    copy.style.color = 'transparent';
    copy.style.borderColor = 'transparent';
    copy.style.outlineColor = 'transparent';
    copy.style.boxShadow = 'none';
    copy.style.textShadow = 'none';
    copy.style.maskImage = 'none';
    copy.style.borderImageSource = 'none';
    copy.style.filter = 'none';
    copy.style.content = 'none';
    copy.style.visibility = 'hidden';
  } else if (copy instanceof SVGElement) {
    for (const attr of ['fill', 'stroke', 'filter', 'mask']) copy.removeAttribute(attr);
    copy.style.fill = 'none';
    copy.style.stroke = 'none';
    copy.style.filter = 'none';
    copy.style.maskImage = 'none';
    copy.style.visibility = 'hidden';
  }
  copy.setAttribute('data-imp-capture-redacted', '1');
}

function snapshotImageToDataUrl(doc: Document, img: HTMLImageElement): string | null {
  const src = img.currentSrc || img.getAttribute('src') || '';
  if (src.startsWith('data:image/')) return src;
  if (!img.complete || img.naturalWidth <= 0 || img.naturalHeight <= 0) return null;
  const w = Math.min(img.naturalWidth, MAX_CAPTURE_EDGE_PX);
  const h = Math.min(img.naturalHeight, MAX_CAPTURE_EDGE_PX);
  try {
    const scratch = doc.createElement('canvas');
    scratch.width = Math.max(1, w);
    scratch.height = Math.max(1, h);
    const sctx = scratch.getContext('2d');
    if (!sctx) return null;
    sctx.drawImage(img, 0, 0, scratch.width, scratch.height);
    const url = scratch.toDataURL('image/png');
    return url.startsWith('data:image/png') ? url : null;
  } catch {
    return null;
  }
}

function makeFramePlaceholder(doc: Document, live: Element, fallbackLabel: string): HTMLDivElement {
  const box = doc.createElement('div');
  box.setAttribute('data-imp-capture-frame', '1');
  const rect = live.getBoundingClientRect();
  if (rect.width > 0) box.style.inlineSize = `${Math.round(rect.width)}px`;
  if (rect.height > 0) box.style.blockSize = `${Math.round(rect.height)}px`;
  const raw = live.getAttribute('title') || live.getAttribute('aria-label') || fallbackLabel;
  box.textContent = scrubSecrets(raw.trim().slice(0, 64));
  return box;
}

function prepareCapturePair(
  doc: Document,
  win: Window,
  live: Element,
  copy: Element,
  liveByCopy: WeakMap<Element, Element>,
  topLayer: CaptureTopLayerEntry[],
): Element | null {
  if (shouldStripCaptureElement(live)) {
    copy.remove();
    return null;
  }
  if (isSecretElement(live)) {
    wipeRedactedClone(win, live, copy);
    return copy;
  }
  if (live.matches(FRAME_REGION_SELECTOR)) {
    if (!isNodeRendered(live)) {
      copy.remove();
      return null;
    }
    const ph = makeFramePlaceholder(doc, live, 'Sandboxed frame');
    copy.replaceWith(ph);
    return ph;
  }
  if (live instanceof HTMLCanvasElement) {
    if (!isNodeRendered(live)) {
      copy.remove();
      return null;
    }
    const rect = live.getBoundingClientRect();
    if (live.width > 0 && live.height > 0 && rect.width > 0 && rect.height > 0) {
      try {
        const url = live.toDataURL('image/png');
        if (url.startsWith('data:image/png')) {
          const img = doc.createElement('img');
          img.src = url;
          img.alt = '';
          img.style.display = 'block';
          img.style.inlineSize = `${Math.round(rect.width)}px`;
          img.style.blockSize = `${Math.round(rect.height)}px`;
          copy.replaceWith(img);
          return img;
        }
      } catch {
        // Tainted canvas — replace with a clean placeholder so capture remains untainted.
      }
    }
    const ph = makeFramePlaceholder(doc, live, 'Canvas');
    copy.replaceWith(ph);
    return ph;
  }
  if ((copy instanceof HTMLElement || copy instanceof SVGElement) && copy.hasAttribute('style')) {
    const inline = copy.getAttribute('style') ?? '';
    if (hasUnsafeInlineUrl(inline)) {
      copy.style.backgroundImage = 'none';
      copy.style.maskImage = 'none';
      copy.style.borderImageSource = 'none';
      copy.style.listStyleImage = 'none';
      copy.style.cursor = 'auto';
      copy.style.filter = 'none';
      copy.style.content = 'normal';
    }
  }
  if (live instanceof HTMLImageElement && copy instanceof HTMLImageElement) {
    if (!isNodeRendered(live)) {
      copy.remove();
      return null;
    }
    copy.removeAttribute('srcset');
    copy.removeAttribute('loading');
    copy.removeAttribute('decoding');
    const safeUrl = snapshotImageToDataUrl(doc, live);
    if (safeUrl) {
      copy.setAttribute('src', safeUrl);
      return copy;
    }
    if (live.alt.trim().length > 0) {
      const ph = makeFramePlaceholder(doc, live, live.alt);
      copy.replaceWith(ph);
      return ph;
    }
    copy.remove();
    return null;
  }
  if (live.namespaceURI === SVG_NS) {
    for (const attr of ['href', 'xlink:href']) {
      const val = copy.getAttribute(attr)?.trim();
      if (val && !val.startsWith('#') && !/^data:image\//i.test(val)) {
        copy.removeAttribute(attr);
        if (attr === 'xlink:href') copy.removeAttributeNS(XLINK_NS, 'href');
      }
    }
  }

  if (live instanceof HTMLInputElement && copy instanceof HTMLInputElement) {
    copy.removeAttribute('autofocus');
    const kind = live.type.toLowerCase();
    if (kind === 'checkbox' || kind === 'radio') {
      if (live.checked) copy.setAttribute('checked', '');
      else copy.removeAttribute('checked');
    } else if (kind !== 'file' && kind !== 'hidden' && kind !== 'password') {
      if (live.value) copy.setAttribute('value', scrubSecrets(live.value));
      else copy.removeAttribute('value');
      if (live.placeholder) {
        const cleanPh = scrubSecrets(live.placeholder);
        if (cleanPh !== live.placeholder) copy.setAttribute('placeholder', cleanPh);
      }
    } else {
      copy.removeAttribute('value');
    }
    return copy;
  }
  if (live instanceof HTMLTextAreaElement && copy instanceof HTMLTextAreaElement) {
    copy.removeAttribute('autofocus');
    if (live.placeholder) {
      const cleanPh = scrubSecrets(live.placeholder);
      if (cleanPh !== live.placeholder) copy.setAttribute('placeholder', cleanPh);
    }
    copy.textContent = live.value ? scrubSecrets(live.value) : '';
    return copy;
  }
  if (live instanceof HTMLSelectElement && copy instanceof HTMLSelectElement) {
    copy.removeAttribute('autofocus');
    const idx = live.selectedIndex;
    for (let i = 0; i < copy.options.length; i++) {
      const opt = copy.options[i];
      if (!opt) continue;
      if (i === idx) opt.setAttribute('selected', '');
      else opt.removeAttribute('selected');
      const txt = opt.textContent ?? '';
      if (txt) {
        const cleanTxt = scrubSecrets(txt);
        if (cleanTxt !== txt) opt.textContent = cleanTxt;
      }
    }
    return copy;
  }

  // Scrub raw token/credential/URL-password literals in every direct text node unconditionally
  // so capture scrubbing never drifts from `scrubSecrets()`.
  for (let node = copy.firstChild; node; node = node.nextSibling) {
    if (node.nodeType === 3) {
      const raw = node.nodeValue ?? '';
      if (raw) {
        const clean = scrubSecrets(raw);
        if (clean !== raw) node.nodeValue = clean;
      }
    }
  }

  // Snapshot paired element children before recursion mutates `copy.children`, tracking
  // replacement nodes so replaced `<canvas>`/`<img>`/`<iframe>` children preserve scroll offsets.
  const count = Math.min(live.children.length, copy.children.length);
  const childPairs: (readonly [Element, Element])[] = [];
  for (let i = 0; i < count; i++) {
    childPairs.push([live.children[i]!, copy.children[i]!] as const);
  }
  const finalPairs: (readonly [Element, Element])[] = [];
  for (const [liveKid, copyKid] of childPairs) {
    const kept = prepareCapturePair(doc, win, liveKid, copyKid, liveByCopy, topLayer);
    if (kept) {
      liveByCopy.set(kept, liveKid);
      finalPairs.push([liveKid, kept] as const);
    }
  }

  // Preserve scrolled container positions (including RTL negative `scrollLeft`).
  if (
    live !== doc.documentElement &&
    live instanceof HTMLElement &&
    copy instanceof HTMLElement &&
    (live.scrollTop !== 0 || live.scrollLeft !== 0)
  ) {
    const sx = -live.scrollLeft;
    const sy = -live.scrollTop;
    copy.style.overflow = 'hidden';
    for (const [liveKid, outKid] of finalPairs) {
      if (outKid.parentElement !== copy || !(outKid instanceof HTMLElement)) continue;
      if (outKid.hasAttribute('data-imp-capture-toplayer')) continue;
      const pos = win.getComputedStyle(liveKid).position;
      if (pos === 'fixed' || pos === 'sticky') continue;
      const prev = outKid.style.transform;
      outKid.style.transform = prev ? `translate(${sx}px, ${sy}px) ${prev}` : `translate(${sx}px, ${sy}px)`;
    }
  }

  // Record open top-layer dialogs/popovers so they can be hoisted out of clipped/transformed
  // ancestors and rendered without relying on live `:popover-open` / `:modal` inside foreignObject.
  if (live instanceof HTMLElement && copy instanceof HTMLElement) {
    const isOpenDialog = live instanceof HTMLDialogElement && live.open;
    const isOpenPopover = live.hasAttribute('popover') && matchesSelectorSafe(live, ':popover-open');
    if ((isOpenDialog || isOpenPopover) && isNodeRendered(live)) {
      copy.setAttribute('data-imp-capture-toplayer', '1');
      topLayer.push({
        live,
        copy,
        modal: isOpenDialog && matchesSelectorSafe(live, ':modal'),
        seq: topLayer.length,
      });
    }
  }
  return copy;
}

const SKIP_SCOPE_SHELL_ATTRS = new Set(['id', 'style', 'popover', 'hidden', 'inert']);

function hoistCaptureTopLayer(
  doc: Document,
  win: Window,
  body: HTMLElement,
  entries: readonly CaptureTopLayerEntry[],
  theme: ResolvedTheme,
): void {
  if (entries.length === 0) return;
  const isAnchoredIn = (child: HTMLElement, ancestor: HTMLElement): boolean =>
    ancestor.contains(child) || getResponderChain(child).includes(ancestor);
  const ordered = [...entries].sort((a, b) => {
    if (a.live !== b.live) {
      if (isAnchoredIn(b.live, a.live)) return -1;
      if (isAnchoredIn(a.live, b.live)) return 1;
    }
    if (a.modal !== b.modal) return a.modal ? 1 : -1;
    const escA = Number(a.live.dataset['impEsc'] ?? 0) || 0;
    const escB = Number(b.live.dataset['impEsc'] ?? 0) || 0;
    if (escA !== escB) return escA - escB;
    return a.seq - b.seq;
  });

  const tlRoot = doc.createElement('div');
  tlRoot.setAttribute('data-imp-capture-toplayer-root', '1');

  ordered.forEach(({ live, copy, modal }, idx) => {
    const rect = live.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0) {
      copy.remove();
      return;
    }
    const cs = win.getComputedStyle(live);
    if (modal) {
      const bcs = win.getComputedStyle(live, '::backdrop');
      const bg = !isTransparentColor(bcs.backgroundColor)
        ? bcs.backgroundColor
        : theme.colors['--imp-scrim'];
      const bd = doc.createElement('div');
      bd.setAttribute('data-imp-capture-backdrop', '1');
      bd.style.position = 'fixed';
      bd.style.inset = '0';
      bd.style.backgroundColor = bg;
      bd.style.opacity = bcs.opacity || '1';
      bd.style.zIndex = String(10_000 + idx * 2);
      bd.style.pointerEvents = 'none';
      tlRoot.append(bd);
    }

    copy.removeAttribute('popover');
    copy.removeAttribute('hidden');
    for (const prop of [
      'inset-inline',
      'inset-inline-start',
      'inset-inline-end',
      'inset-block',
      'inset-block-start',
      'inset-block-end',
      'position-anchor',
      'position-area',
      'position-try-fallbacks',
    ]) {
      copy.style.removeProperty(prop);
    }
    copy.style.position = 'fixed';
    copy.style.inset = `${Number(rect.top.toFixed(2))}px auto auto ${Number(rect.left.toFixed(2))}px`;
    copy.style.margin = '0';
    copy.style.boxSizing = 'border-box';
    copy.style.inlineSize = `${Number(rect.width.toFixed(2))}px`;
    copy.style.blockSize = `${Number(rect.height.toFixed(2))}px`;
    copy.style.minInlineSize = '0';
    copy.style.minBlockSize = '0';
    copy.style.maxInlineSize = 'none';
    copy.style.maxBlockSize = 'none';
    copy.style.transform = 'none';
    copy.style.display = cs.display === 'none' ? 'block' : cs.display;
    copy.style.visibility = cs.visibility;
    copy.style.opacity = cs.opacity;
    copy.style.zIndex = String(10_001 + idx * 2);

    // Wrap in shallow `display: contents` shells of ancestor custom elements / `[dir]` hosts so
    // `@scope (imp-*)` rules keep matching while escaping ancestor overflow/transform/contain.
    let wrapped: HTMLElement = copy;
    for (let p = live.parentElement; p && p !== doc.body && p !== doc.documentElement; p = p.parentElement) {
      if (!p.tagName.includes('-') && !p.hasAttribute('dir')) continue;
      const shell = doc.createElement(p.tagName.toLowerCase());
      for (const name of p.getAttributeNames()) {
        const lower = name.toLowerCase();
        if (SKIP_SCOPE_SHELL_ATTRS.has(lower) || lower.startsWith('on')) continue;
        if (lower === 'open' && p.tagName === 'DIALOG') continue;
        const val = p.getAttribute(name);
        if (val !== null) shell.setAttribute(name, scrubSecrets(val));
      }
      if (p instanceof HTMLElement && p.style.length > 0) {
        for (let i = 0; i < p.style.length; i++) {
          const prop = p.style.item(i);
          if (prop.startsWith('--')) {
            const val = p.style.getPropertyValue(prop);
            if (!hasUnsafeInlineUrl(val)) shell.style.setProperty(prop, val);
          }
        }
      }
      shell.setAttribute('data-imp-capture-scope-shell', '1');
      shell.style.display = 'contents';
      shell.append(wrapped);
      wrapped = shell;
    }
    tlRoot.append(wrapped);
  });

  if (tlRoot.childElementCount > 0) body.append(tlRoot);
}

function decodeSvgImage(dataUrl: string, timeoutMs: number): Promise<HTMLImageElement | null> {
  return new Promise((resolve) => {
    let settled = false;
    const finish = (img: HTMLImageElement | null): void => {
      if (settled) return;
      settled = true;
      clearTimeout(tid);
      resolve(img);
    };
    const img = new Image();
    img.decoding = 'sync';
    const tid = setTimeout(() => finish(null), timeoutMs);
    img.onload = () => finish(img);
    img.onerror = () => finish(null);
    img.src = dataUrl;
  });
}

async function rasterizeViewportForeignObject(
  doc: Document,
  win: Window,
  vpW: number,
  vpH: number,
  outW: number,
  outH: number,
  theme: ResolvedTheme,
): Promise<HTMLImageElement | null> {
  if (typeof XMLSerializer === 'undefined') return null;
  const root = doc.documentElement;
  if (!root) return null;
  const clone = root.cloneNode(true);
  if (!(clone instanceof HTMLElement)) return null;

  const liveByCopy = new WeakMap<Element, Element>();
  const topLayer: CaptureTopLayerEntry[] = [];
  prepareCapturePair(doc, win, root, clone, liveByCopy, topLayer);
  clone.setAttribute('data-imp-capture', '1');
  clone.style.colorScheme = theme.scheme;

  let head = clone.querySelector('head');
  if (!head) {
    head = doc.createElement('head');
    clone.prepend(head);
  }
  const inlined = collectInlinedStyles(doc, win, vpW, vpH);
  if (inlined) {
    const styleEl = doc.createElement('style');
    styleEl.textContent = inlined;
    head.append(styleEl);
  }
  const settleEl = doc.createElement('style');
  settleEl.textContent = buildCaptureSettleCss(vpW, vpH, theme);
  head.append(settleEl);

  const body = clone.querySelector('body');
  const docScrollX = win.scrollX || root.scrollLeft || 0;
  const docScrollY = win.scrollY || root.scrollTop || 0;
  if ((docScrollX !== 0 || docScrollY !== 0) && body instanceof HTMLElement) {
    const tr = `translate(${-docScrollX}px, ${-docScrollY}px)`;
    for (let i = 0; i < body.children.length; i++) {
      const ch = body.children[i];
      if (!(ch instanceof HTMLElement)) continue;
      if (ch.hasAttribute('data-imp-capture-toplayer')) continue;
      const liveCh = liveByCopy.get(ch);
      if (liveCh && win.getComputedStyle(liveCh).position === 'fixed') continue;
      const prev = ch.style.transform;
      ch.style.transform = prev ? `${tr} ${prev}` : tr;
    }
  }
  if (body instanceof HTMLElement && topLayer.length > 0) {
    hoistCaptureTopLayer(doc, win, body, topLayer, theme);
  }

  const xhtml = new XMLSerializer().serializeToString(clone).replace(XML_FORBIDDEN_CHAR_RE, '');
  const svg =
    `<svg xmlns="${SVG_NS}" width="${outW}" height="${outH}" viewBox="0 0 ${vpW} ${vpH}">` +
    `<foreignObject x="0" y="0" width="${vpW}" height="${vpH}">${xhtml}</foreignObject>` +
    '</svg>';
  return decodeSvgImage(`data:image/svg+xml;charset=utf-8,${encodeURIComponent(svg)}`, SVG_DECODE_TIMEOUT_MS);
}

function paintWrappedTextFallback(
  ctx: CanvasRenderingContext2D,
  text: string,
  x: number,
  y: number,
  maxW: number,
  maxY: number,
  lineH: number,
): void {
  let line = '';
  let cy = y;
  for (const w of text.split(' ')) {
    const next = line ? `${line} ${w}` : w;
    if (line && ctx.measureText(next).width > maxW) {
      ctx.fillText(line, x, cy);
      cy += lineH;
      if (cy + lineH * 0.5 > maxY) return;
      line = w;
    } else line = next;
  }
  if (line && cy <= maxY) ctx.fillText(line, x, cy);
}

function paintViewportFallback2d(
  ctx: CanvasRenderingContext2D,
  doc: Document,
  win: Window,
  vpW: number,
  vpH: number,
  theme: ResolvedTheme,
): void {
  const c = theme.colors;
  const root = doc.body ?? doc.getElementById('imp-root');
  const stack: Element[] = root ? [root] : [];
  for (let painted = 0; stack.length > 0 && painted < 700; ) {
    const el = stack.pop()!;
    if (isSecretElement(el) || shouldStripCaptureElement(el) || !isNodeRendered(el)) continue;
    const r = clampRect(el.getBoundingClientRect(), vpW, vpH);
    if (!r) continue;
    painted++;
    if (el.matches(FRAME_REGION_SELECTOR)) {
      ctx.fillStyle = c['--imp-surface-2'];
      ctx.fillRect(r.x, r.y, r.width, r.height);
      ctx.strokeStyle = c['--imp-border'];
      ctx.lineWidth = 1;
      ctx.strokeRect(r.x + 0.5, r.y + 0.5, Math.max(0, r.width - 1), Math.max(0, r.height - 1));
      if (r.width >= 60 && r.height >= 20) {
        ctx.fillStyle = c['--imp-fg-muted'];
        ctx.font = `500 11px ${theme.fontSans}`;
        ctx.textBaseline = 'middle';
        ctx.fillText(scrubSecrets((el.getAttribute('title') || 'Sandboxed frame').slice(0, 48)), r.x + 8, r.y + r.height / 2);
      }
      continue;
    }
    const cs = win.getComputedStyle(el);
    if (!isTransparentColor(cs.backgroundColor)) {
      ctx.fillStyle = cs.backgroundColor;
      ctx.fillRect(r.x, r.y, r.width, r.height);
    }
    const bt = Math.min(2, Number.parseFloat(cs.borderTopWidth || '0'));
    if (bt > 0 && !isTransparentColor(cs.borderTopColor)) { ctx.fillStyle = cs.borderTopColor; ctx.fillRect(r.x, r.y, r.width, bt); }
    const bb = Math.min(2, Number.parseFloat(cs.borderBottomWidth || '0'));
    if (bb > 0 && !isTransparentColor(cs.borderBottomColor)) { ctx.fillStyle = cs.borderBottomColor; ctx.fillRect(r.x, r.y + r.height - bb, r.width, bb); }
    const bl = Math.min(3, Number.parseFloat(cs.borderLeftWidth || '0'));
    if (bl > 0 && !isTransparentColor(cs.borderLeftColor)) { ctx.fillStyle = cs.borderLeftColor; ctx.fillRect(r.x, r.y, bl, r.height); }
    const fontSpec = `${cs.fontWeight || '400'} ${cs.fontSize || '13px'} ${cs.fontFamily || theme.fontSans}`;
    if (el instanceof HTMLInputElement || el instanceof HTMLTextAreaElement) {
      const ph = el.value.length === 0 ? scrubSecrets(el.placeholder.slice(0, 80)) : '';
      if (ph && r.width >= 24 && r.height >= 12) {
        ctx.save(); ctx.beginPath(); ctx.rect(r.x + 4, r.y + 1, r.width - 8, r.height - 2); ctx.clip();
        ctx.fillStyle = c['--imp-fg-subtle']; ctx.font = fontSpec; ctx.textBaseline = 'middle';
        ctx.fillText(ph, r.x + 8, r.y + r.height / 2); ctx.restore();
      }
      continue;
    }
    const fpx = Math.max(9, Number.parseFloat(cs.fontSize || '13') || 13);
    const lh = Math.max(fpx * 1.25, Number.parseFloat(cs.lineHeight || '') || fpx * 1.4);
    for (let ch = el.firstChild; ch; ch = ch.nextSibling) {
      if (ch.nodeType !== 3) continue;
      const txt = scrubSecrets((ch.nodeValue ?? '').replace(/\s+/g, ' ').trim());
      if (!txt) continue;
      const rg = doc.createRange(); rg.selectNodeContents(ch);
      const tr = clampRect(rg.getBoundingClientRect(), vpW, vpH);
      if (!tr) continue;
      ctx.save(); ctx.beginPath(); ctx.rect(r.x, r.y, r.width, r.height); ctx.clip();
      ctx.fillStyle = cs.color || c['--imp-fg']; ctx.font = fontSpec; ctx.textBaseline = 'top';
      paintWrappedTextFallback(ctx, txt.slice(0, 360), tr.x, tr.y, Math.max(24, tr.width + 4), r.y + r.height, lh);
      ctx.restore();
    }
    for (let k = el.children.length - 1; k >= 0; k--) stack.push(el.children[k]!);
  }
}

function paintRedactedBoxes(
  ctx: CanvasRenderingContext2D,
  rects: readonly FeedbackMaskRect[],
  fill: string,
  border: string,
  labelColor: string,
  fontMono: string,
): void {
  for (const r of rects) {
    ctx.save();
    ctx.fillStyle = fill;
    ctx.fillRect(r.x, r.y, r.width, r.height);
    ctx.strokeStyle = border;
    ctx.lineWidth = 1;
    ctx.strokeRect(r.x + 0.5, r.y + 0.5, Math.max(0, r.width - 1), Math.max(0, r.height - 1));
    if (r.width >= 68 && r.height >= 14) {
      ctx.beginPath();
      ctx.rect(r.x + 2, r.y + 1, r.width - 4, r.height - 2);
      ctx.clip();
      ctx.fillStyle = labelColor;
      ctx.font = `500 10px ${fontMono}`;
      ctx.textBaseline = 'middle';
      ctx.fillText('[REDACTED]', r.x + 6, r.y + r.height / 2);
    }
    ctx.restore();
  }
}

function drawMaskedScene(
  ctx: CanvasRenderingContext2D,
  doc: Document,
  win: Window,
  vpW: number,
  vpH: number,
  scale: number,
  theme: ResolvedTheme,
  maskedRects: readonly FeedbackMaskRect[],
  svgImage: HTMLImageElement | null,
): void {
  const c = theme.colors;
  ctx.setTransform(1, 0, 0, 1, 0, 0);
  ctx.scale(scale, scale);
  ctx.fillStyle = c['--imp-bg'];
  ctx.fillRect(0, 0, vpW, vpH);

  // Clip each secret rect individually so nested or overlapping secret elements intersect
  // exclusions instead of flipping `evenodd` winding back to included.
  ctx.save();
  for (const r of maskedRects) {
    ctx.beginPath();
    ctx.rect(0, 0, vpW, vpH);
    ctx.rect(r.x, r.y, r.width, r.height);
    ctx.clip('evenodd');
  }
  if (svgImage) {
    ctx.imageSmoothingEnabled = true;
    ctx.drawImage(svgImage, 0, 0, vpW, vpH);
  } else {
    paintViewportFallback2d(ctx, doc, win, vpW, vpH, theme);
  }
  ctx.restore();

  paintRedactedBoxes(
    ctx,
    maskedRects,
    c['--imp-surface-3'],
    c['--imp-border'],
    c['--imp-fg-muted'],
    theme.fontMono,
  );
}

/**
 * Silent Light-DOM viewport capture (zero screen-capture prompt, zero flash).
 * Clones and rasterizes the live viewport via inlined-CSSOM SVG `<foreignObject>` (preserving
 * true typography, borders, radii, icons, scroll positions, and active theme tokens), strips
 * every secret node prior to serialization, clips out every secret bounding box before painting,
 * and overlays opaque `--imp-surface-3` `[REDACTED]` masks over all collected secret regions.
 */
export async function captureSecretMaskedViewport(doc: Document): Promise<CapturedViewport | null> {
  const win = doc.defaultView;
  if (!win) return null;
  const vpW = Math.max(1, Math.round(win.innerWidth || doc.documentElement.clientWidth || 1));
  const vpH = Math.max(1, Math.round(win.innerHeight || doc.documentElement.clientHeight || 1));
  const dpr = Math.min(Math.max(win.devicePixelRatio || 1, 1), 2);
  const edgeCap = MAX_CAPTURE_EDGE_PX / Math.max(vpW, vpH);
  const scale = Math.min(dpr, edgeCap);
  const outW = Math.max(1, Math.round(vpW * scale));
  const outH = Math.max(1, Math.round(vpH * scale));

  const work = async (): Promise<CapturedViewport | null> => {
    const theme = getResolvedTheme();
    const maskedRects = collectSecretMaskRects(doc, vpW, vpH);

    const canvas = doc.createElement('canvas');
    canvas.width = outW;
    canvas.height = outH;
    const ctx = canvas.getContext('2d');
    if (!ctx) return null;

    const svgImage = await rasterizeViewportForeignObject(doc, win, vpW, vpH, outW, outH, theme);
    drawMaskedScene(ctx, doc, win, vpW, vpH, scale, theme, maskedRects, svgImage);

    let blob = await canvasToBlob(canvas);
    if (!blob && svgImage) {
      const fallback = doc.createElement('canvas');
      fallback.width = outW;
      fallback.height = outH;
      const fctx = fallback.getContext('2d');
      if (!fctx) return null;
      drawMaskedScene(fctx, doc, win, vpW, vpH, scale, theme, maskedRects, null);
      blob = await canvasToBlob(fallback);
    }
    if (!blob || blob.size === 0 || blob.size > MAX_CAPTURE_PNG_BYTES) return null;
    const dataUrl = await blobToDataUrl(blob);
    return Object.freeze({ dataUrl, width: outW, height: outH, scale, maskedRects });
  };

  let timer: ReturnType<typeof setTimeout> | undefined;
  try {
    return await Promise.race([
      work(),
      new Promise<null>((resolve) => {
        timer = setTimeout(() => resolve(null), CAPTURE_TIMEOUT_MS + PNG_ENCODE_TIMEOUT_MS);
      }),
    ]);
  } catch {
    return null;
  } finally {
    if (timer !== undefined) clearTimeout(timer);
  }
}

type AnnotatorModule = typeof import('@imp/components/canvas_annotator');
let annotatorPromise: Promise<AnnotatorModule> | null = null;

const LAZY_CSS_TIMEOUT_MS = 2500;

function ensureAnnotatorStylesheet(doc: Document, cssUrl: string): Promise<void> {
  if (!cssUrl) return Promise.resolve();
  const existing = doc.querySelector('link[data-imp-lazy="canvas-annotator"]');
  const link = existing instanceof HTMLLinkElement ? existing : (() => {
    const el = doc.createElement('link');
    el.rel = 'stylesheet';
    el.href = cssUrl;
    el.dataset['impLazy'] = 'canvas-annotator';
    doc.head.append(el);
    return el;
  })();
  if (link.sheet || !doc.defaultView) return Promise.resolve();
  return new Promise<void>((resolve) => {
    let settled = false;
    const done = (): void => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      link.removeEventListener('load', done);
      link.removeEventListener('error', done);
      resolve();
    };
    const timer = setTimeout(done, LAZY_CSS_TIMEOUT_MS);
    link.addEventListener('load', done, { once: true });
    link.addEventListener('error', done, { once: true });
  });
}

async function lazyLoadAnnotator(doc: Document, cssUrl: string): Promise<AnnotatorModule> {
  const cssReady = ensureAnnotatorStylesheet(doc, cssUrl);
  if (!annotatorPromise) {
    annotatorPromise = import('@imp/components/canvas_annotator').catch((err: unknown) => {
      annotatorPromise = null;
      throw err;
    });
  }
  const [mod] = await Promise.all([annotatorPromise, cssReady]);
  if (!customElements.get(mod.IMP_CANVAS_ANNOTATOR_TAG)) {
    customElements.define(mod.IMP_CANVAS_ANNOTATOR_TAG, mod.ImpCanvasAnnotator);
  }
  return mod;
}

export interface WorkbenchFeedbackOptions {
  readonly doc: Document;
  readonly annotatorCssUrl: string;
  readonly getUiVersion: () => string;
  readonly enabled: ReadonlySignal<boolean>;
  readonly defaultIncludeScreenshot: ReadonlySignal<boolean>;
  readonly getSnapshotMeta: () => {
    readonly url: string;
    readonly view: string;
    readonly threadId: string;
    readonly focusedPane: string;
    readonly viewportMode: string;
    readonly syncPhase: string;
    readonly lastSeq: number;
    readonly pendingCount: number;
  };
  readonly getRecentErrors: () => readonly string[];
  readonly submit: (req: FeedbackSubmitRequest) => Promise<FeedbackSubmitOutcome>;
  readonly openSettings: () => void;
  readonly signal: AbortSignal;
}

export interface WorkbenchFeedbackController {
  readonly open: ReadonlySignal<boolean>;
  readonly opening: ReadonlySignal<boolean>;
  readonly queuedCount: ReadonlySignal<number>;
  readonly lastCapture: ReadonlySignal<CapturedViewport | null>;
  openDialog(trigger?: HTMLElement | null): Promise<boolean>;
  flushQueue(): Promise<void>;
}

export function buildFeedbackContext(
  doc: Document,
  opts: Pick<WorkbenchFeedbackOptions, 'getUiVersion' | 'getSnapshotMeta' | 'getRecentErrors'>,
): FeedbackContextPayload {
  const win = doc.defaultView;
  const theme = getResolvedTheme();
  const meta = opts.getSnapshotMeta();
  return Object.freeze({
    url: sanitizeFeedbackUrl(meta.url),
    view: scrubSecrets(meta.view),
    thread_id: scrubSecrets(meta.threadId),
    focused_pane: scrubSecrets(meta.focusedPane),
    viewport: Object.freeze({
      width: Math.round(win?.innerWidth ?? 0),
      height: Math.round(win?.innerHeight ?? 0),
      dpr: Number((win?.devicePixelRatio ?? 1).toFixed(2)),
      mode: meta.viewportMode,
    }),
    theme: Object.freeze({
      id: theme.id,
      scheme: theme.scheme,
      contrast: theme.contrast,
      density: theme.density,
    }),
    ui_version: scrubSecrets(opts.getUiVersion()),
    sync: Object.freeze({
      phase: meta.syncPhase,
      last_seq: meta.lastSeq,
      pending_count: meta.pendingCount,
    }),
    recent_errors: Object.freeze(opts.getRecentErrors().slice(-25).map((e) => scrubSecrets(e).slice(0, 512))),
  });
}

function isEditableTextTarget(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false;
  if (target instanceof HTMLTextAreaElement || target.isContentEditable) return true;
  if (target instanceof HTMLInputElement) {
    const t = target.type.toLowerCase();
    return t !== 'checkbox' && t !== 'radio' && t !== 'button' && t !== 'file';
  }
  return false;
}

function isSpaceActivatableTarget(target: EventTarget | null): boolean {
  if (!(target instanceof Element)) return false;
  return Boolean(
    target.closest('button, a[href], input, select, textarea, summary, imp-button, imp-checkbox, [role="button"], [role="checkbox"]'),
  );
}

interface QueuedFeedbackEntry {
  readonly req: FeedbackSubmitRequest;
  readonly recoveryDraft: FeedbackTransientDraft;
}

interface PendingFeedbackSend {
  readonly clientOpId: string;
  readonly title: string;
  readonly body: string;
  readonly capture: CapturedViewport | null;
  readonly shapes: readonly AnnotatorShape[];
  readonly liveAnnotator: ImpCanvasAnnotator | null;
  readonly extraImages: readonly FeedbackImagePayload[];
  readonly context: FeedbackContextPayload | null;
  readonly recoveryDraft: FeedbackTransientDraft;
  readonly exitPromise: Promise<void>;
  readonly releaseDialog: () => void;
}

const DIALOG_EXIT_FALLBACK_MS = 420;
const FRAME_DEFER_FALLBACK_MS = 34;
const OFFSCREEN_ANNOTATOR_TIMEOUT_MS = 3_000;
let feedbackDialogSeq = 0;

function formatShotLabel(hasCapture: boolean, count: number): string {
  if (!hasCapture) return 'No screenshot';
  if (count === 0) return 'Screenshot attached';
  return `Screenshot (${count} ${count === 1 ? 'mark' : 'marks'})`;
}

function nextPaintFrame(doc: Document): Promise<void> {
  const win = doc.defaultView;
  if (!win || typeof win.requestAnimationFrame !== 'function') {
    return new Promise((resolve) => {
      setTimeout(resolve, 0);
    });
  }
  return new Promise((resolve) => {
    let settled = false;
    const finish = (): void => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      resolve();
    };
    const timer = setTimeout(finish, FRAME_DEFER_FALLBACK_MS);
    win.requestAnimationFrame(() => finish());
  });
}

function waitDialogExit(dialog: ImpDialog): Promise<void> {
  const surface = dialog.dialogElement;
  if (!surface || !surface.isConnected || surface.hidden || surface.dataset['state'] === 'closed') {
    return Promise.resolve();
  }
  const win = dialog.ownerDocument.defaultView;
  const rootEl = dialog.ownerDocument.documentElement;
  const motionAttr = rootEl?.getAttribute('data-motion');
  const reduced =
    motionAttr === 'reduce' ||
    motionAttr === 'reduced' ||
    Boolean(win?.matchMedia?.('(prefers-reduced-motion: reduce)').matches);
  if (reduced) return Promise.resolve();
  const active =
    typeof surface.getAnimations === 'function'
      ? surface.getAnimations().filter((a) => {
          if (a.playState === 'finished' || a.playState === 'idle') return false;
          const timing = a.effect?.getComputedTiming();
          return !timing || (Number.isFinite(Number(timing.endTime)) && Number(timing.endTime) > Number(a.currentTime ?? 0));
        })
      : [];
  if (active.length === 0) return Promise.resolve();
  return new Promise((resolve) => {
    let settled = false;
    const finish = (): void => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      resolve();
    };
    const timer = setTimeout(finish, DIALOG_EXIT_FALLBACK_MS);
    void Promise.allSettled(active.map((a) => a.finished)).then(() => {
      queueMicrotask(finish);
    });
  });
}

async function flattenAnnotatedCapture(
  doc: Document,
  annotatorCssUrl: string,
  capture: CapturedViewport,
  shapes: readonly AnnotatorShape[],
  liveAnnotator: ImpCanvasAnnotator | null,
): Promise<{ readonly ok: true; readonly dataUrl: string } | { readonly ok: false; readonly message: string }> {
  let target = liveAnnotator && liveAnnotator.naturalWidth > 0 ? liveAnnotator : null;
  let tempHost: ImpCanvasAnnotator | null = null;
  try {
    if (!target) {
      const mod = await lazyLoadAnnotator(doc, annotatorCssUrl);
      if (!doc.body) {
        return { ok: false, message: 'Could not flatten screenshot annotations.' };
      }
      const el = doc.createElement(mod.IMP_CANVAS_ANNOTATOR_TAG) as ImpCanvasAnnotator;
      el.setAttribute('data-fit-stage', '');
      el.setAttribute('aria-hidden', 'true');
      el.inert = true;
      el.style.position = 'fixed';
      el.style.insetBlockStart = '0';
      el.style.insetInlineStart = '0';
      el.style.inlineSize = '1px';
      el.style.blockSize = '1px';
      el.style.opacity = '0';
      el.style.pointerEvents = 'none';
      tempHost = el;
      const loaded = new Promise<boolean>((resolve) => {
        let done = false;
        const settle = (ok: boolean): void => {
          if (done) return;
          done = true;
          clearTimeout(timer);
          resolve(ok);
        };
        const timer = setTimeout(() => settle(false), OFFSCREEN_ANNOTATOR_TIMEOUT_MS);
        el.addEventListener('imp-load', () => settle(true), { once: true });
        el.addEventListener('imp-error', () => settle(false), { once: true });
      });
      doc.body.append(el);
      el.src = capture.dataUrl;
      if (!(await loaded) || el.naturalWidth <= 0) {
        return { ok: false, message: 'Could not flatten screenshot annotations.' };
      }
      for (const shape of shapes) {
        if (!el.addShape(shape)) {
          return { ok: false, message: 'Could not apply screenshot annotations.' };
        }
      }
      target = el;
    }

    let exported: Blob;
    try {
      exported = await target.exportBlob('image/png');
    } catch {
      return { ok: false, message: 'Could not export annotated screenshot.' };
    }
    if (exported.size === 0) {
      return { ok: false, message: 'Annotated screenshot export was empty.' };
    }
    if (exported.size > MAX_CAPTURE_PNG_BYTES) {
      return { ok: false, message: 'Annotated screenshot exceeds 4 MiB.' };
    }
    return { ok: true, dataUrl: await blobToDataUrl(exported) };
  } catch {
    return { ok: false, message: 'Could not export annotated screenshot.' };
  } finally {
    tempHost?.remove();
  }
}

export function createWorkbenchFeedback(opts: WorkbenchFeedbackOptions): WorkbenchFeedbackController {
  const { doc } = opts;
  const isOpen: Signal<boolean> = signal(false);
  const queued: QueuedFeedbackEntry[] = [];
  const queuedCount: Signal<number> = signal(0);
  const lastCapture: Signal<CapturedViewport | null> = signal(null);
  let draft: FeedbackTransientDraft | null = null;
  let failedDraftOpId: string | null = null;
  let activeDialog: ImpDialog | null = null;
  let activeDialogAc: AbortController | null = null;
  let activeSummary: ImpInput | null = null;
  let draining = false;
  const isOpening: Signal<boolean> = signal(false);

  const safeSubmit = async (req: FeedbackSubmitRequest): Promise<FeedbackSubmitOutcome> => {
    try {
      return await opts.submit(req);
    } catch (err) {
      const message = err instanceof Error && err.message ? err.message : 'Network error while sending feedback.';
      return { ok: false, retryable: true, message };
    }
  };

  const dequeueByOpId = (opId: string): void => {
    const idx = queued.findIndex((entry) => entry.req.clientOpId === opId);
    if (idx >= 0) {
      queued.splice(idx, 1);
      queuedCount.value = queued.length;
    }
  };

  const reportSendFailure = (
    rawMessage: string,
    opId: string,
    recoveryDraft: FeedbackTransientDraft,
  ): void => {
    const saved = Object.freeze({ ...recoveryDraft, savedAtMs: Date.now() });
    if (draft === null) {
      draft = saved;
      failedDraftOpId = opId;
    }
    if (opts.signal.aborted) return;
    const trimmed = rawMessage.trim().replace(/[.!?]+$/, '');
    const detail = trimmed ? `${trimmed}. Draft saved.` : 'Draft saved.';
    toast({
      title: 'Feedback failed to send',
      message: detail,
      tone: 'danger',
      durationMs: 8000,
      action: {
        label: 'Reopen',
        onAction: () => {
          dequeueByOpId(opId);
          void openDialog(true, saved, opId);
        },
      },
      document: doc,
    });
  };

  const submitInBackground = async (job: PendingFeedbackSend): Promise<void> => {
    const images: FeedbackImagePayload[] = [];
    if (job.capture) {
      if (job.shapes.length > 0) {
        // Keep 100% of DPR-2 canvas flatten/PNG encode work off the exit transition frames.
        await job.exitPromise;
        let flattened:
          | { readonly ok: true; readonly dataUrl: string }
          | { readonly ok: false; readonly message: string };
        try {
          flattened = await flattenAnnotatedCapture(
            doc,
            opts.annotatorCssUrl,
            job.capture,
            job.shapes,
            job.liveAnnotator,
          );
        } finally {
          job.releaseDialog();
        }
        if (opts.signal.aborted) return;
        if (!flattened.ok) {
          // Fail closed whenever the user drew annotations (especially `redact`): never upload the
          // un-annotated capture; preserve the exact draft + shapes and offer one-tap Reopen.
          reportSendFailure(flattened.message, job.clientOpId, job.recoveryDraft);
          return;
        }
        images.push({ name: 'viewport.png', data_url: flattened.dataUrl });
      } else {
        // Yield one paint frame so the compositor exit commits immediately without contention.
        await nextPaintFrame(doc);
        if (opts.signal.aborted) return;
        images.push({ name: 'viewport.png', data_url: job.capture.dataUrl });
      }
    } else {
      await nextPaintFrame(doc);
      if (opts.signal.aborted) return;
    }

    for (const extra of job.extraImages) {
      if (images.length >= MAX_FEEDBACK_IMAGES) break;
      images.push(extra);
    }

    const req: FeedbackSubmitRequest = {
      clientOpId: job.clientOpId,
      title: job.title,
      body: job.body,
      images,
      context: job.context,
    };

    const [outcome] = await Promise.all([safeSubmit(req), job.exitPromise]);
    if (opts.signal.aborted) return;
    if (outcome.ok) {
      toast({
        title: `Feedback submitted \u00b7 ${outcome.id}`,
        tone: 'ok',
        durationMs: 4000,
        document: doc,
      });
      return;
    }
    if (outcome.retryable) {
      queued.push({ req, recoveryDraft: job.recoveryDraft });
      queuedCount.value = queued.length;
      toast({
        title: 'Feedback queued offline',
        message: 'Will submit automatically on reconnect.',
        tone: 'warn',
        durationMs: 5000,
        action: {
          label: 'Reopen',
          onAction: () => {
            void openDialog(true, job.recoveryDraft, job.clientOpId);
          },
        },
        document: doc,
      });
      draft = job.recoveryDraft;
      failedDraftOpId = job.clientOpId;
      return;
    }
    reportSendFailure(
      outcome.message || 'Could not submit feedback.',
      job.clientOpId,
      job.recoveryDraft,
    );
  };

  const flushQueue = async (): Promise<void> => {
    if (draining || queued.length === 0) return;
    draining = true;
    try {
      while (queued.length > 0) {
        const head = queued[0]!;
        const res = await safeSubmit(head.req);
        if (res.ok) {
          queued.shift();
          queuedCount.value = queued.length;
          if (failedDraftOpId === head.req.clientOpId) {
            draft = null;
            failedDraftOpId = null;
          }
          if (!opts.signal.aborted) {
            toast({ title: `Feedback submitted \u00b7 ${res.id}`, tone: 'ok', durationMs: 4000, document: doc });
          }
          continue;
        }
        if (res.retryable) break;
        queued.shift();
        queuedCount.value = queued.length;
        reportSendFailure(res.message, head.req.clientOpId, head.recoveryDraft);
      }
    } finally {
      draining = false;
    }
  };

  const openDialog = async (
    restoreDraft = false,
    explicitDraft?: FeedbackTransientDraft,
    explicitOpId?: string,
    explicitTrigger?: HTMLElement | null,
  ): Promise<boolean> => {
    if (!opts.enabled.peek()) {
      toast({
        title: 'Feedback disabled',
        tone: 'neutral',
        durationMs: 4000,
        action: { label: 'Open Settings', onAction: () => opts.openSettings() },
        document: doc,
      });
      return false;
    }

    if (opts.signal.aborted) return false;
    if (activeDialog?.open) {
      activeSummary?.inputElement?.focus();
      return true;
    }
    if (isOpening.peek()) return true;
    isOpening.value = true;

    let prevActive: HTMLElement | null = null;
    let opener: HTMLElement | null = null;
    let context: FeedbackContextPayload;
    let preparedDraft: FeedbackTransientDraft | null = null;
    let consumedFailedOpId: string | null = null;
    let wantCapture = false;
    let captured: CapturedViewport | null = null;
    try {
      defineField();
      defineIcon();
      defineInput();
      defineTextarea();
      defineCheckbox();
      defineButton();
      defineBadge();

      prevActive = doc.activeElement instanceof HTMLElement ? doc.activeElement : null;
      opener = explicitTrigger && explicitTrigger.isConnected ? explicitTrigger : prevActive;
      context = buildFeedbackContext(doc, opts);
      const validDraft =
        draft && Date.now() - draft.savedAtMs <= FEEDBACK_DRAFT_TTL_MS ? draft : null;
      if (!validDraft) {
        draft = null;
        failedDraftOpId = null;
      }
      preparedDraft =
        explicitDraft ??
        ((restoreDraft || failedDraftOpId !== null) && validDraft !== null ? validDraft : null);
      consumedFailedOpId =
        explicitOpId ?? (preparedDraft !== null && failedDraftOpId !== null ? failedDraftOpId : null);
      if (consumedFailedOpId !== null) {
        dequeueByOpId(consumedFailedOpId);
        if (failedDraftOpId === consumedFailedOpId) {
          draft = null;
          failedDraftOpId = null;
        }
      }

      // Silent secret-masked capture strictly BEFORE mounting the dialog or scrim.
      wantCapture = preparedDraft !== null
        ? preparedDraft.includeCapture
        : opts.defaultIncludeScreenshot.peek();
      captured = preparedDraft !== null
        ? preparedDraft.capture
        : (wantCapture ? await captureSecretMaskedViewport(doc) : null);
    } finally {
      isOpening.value = false;
    }
    if (opts.signal.aborted || activeDialog?.open || !opts.enabled.peek()) return false;
    const chosenDraft = preparedDraft;
    const useSaved = chosenDraft !== null;
    lastCapture.value = captured;

    const dialogAc = new AbortController();
    const dlg = doc.createElement('imp-dialog') as ImpDialog;
    dlg.id = FEEDBACK_DIALOG_ID;
    dlg.title = 'Send Feedback';
    dlg.size = 'lg';
    dlg.dataset['widget'] = 'workbench.feedback';
    dlg.setAttribute('data-imp-preserve-overlays', '');

    const form = doc.createElement('div');
    form.className = 'imp-wb-fb-form';

    const fieldsWrap = doc.createElement('div');
    fieldsWrap.className = 'imp-wb-fb-fields';

    const errEl = doc.createElement('div');
    errEl.className = 'imp-wb-fb-error';
    errEl.dataset['part'] = 'error';
    errEl.setAttribute('role', 'alert');
    errEl.hidden = true;

    const summaryField = doc.createElement('imp-field') as ImpField;
    summaryField.className = 'imp-wb-fb-field';
    summaryField.setAttribute('label', 'Summary');
    const summaryInput = doc.createElement('imp-input') as ImpInput;
    summaryInput.type = 'text';
    summaryInput.placeholder = 'Summary of what happened';
    summaryInput.setAttribute('aria-label', 'Summary');
    if (useSaved) summaryInput.value = chosenDraft.summary;
    summaryField.append(summaryInput);

    const detailsField = doc.createElement('imp-field') as ImpField;
    detailsField.className = 'imp-wb-fb-field';
    detailsField.setAttribute('label', 'Details');
    const detailsHint = doc.createElement('span');
    detailsHint.className = 'imp-wb-fb-hint';
    detailsHint.dataset['slot'] = 'actions';
    detailsHint.textContent = 'Drop or paste an image';
    const detailsInput = doc.createElement('imp-textarea') as ImpTextarea;
    detailsInput.rows = 2;
    detailsInput.maxRows = 6;
    detailsInput.placeholder = 'Steps to reproduce, expected vs. actual behavior, or suggestions\u2026';
    detailsInput.maxLength = MAX_FEEDBACK_BODY;
    detailsInput.setAttribute('aria-label', 'Details');
    if (useSaved) detailsInput.value = chosenDraft.details;
    detailsField.append(detailsHint, detailsInput);

    let annotator: ImpCanvasAnnotator | null = null;
    let activeTool: AnnotatorTool = 'box';
    let panMode = false;
    let spaceHeld = false;
    let viewState: FeedbackZoomState = { zoom: FEEDBACK_ZOOM_MIN, panX: 0, panY: 0 };
    let activeSwatchIdx = 0;
    let activeCapture: CapturedViewport | null = wantCapture ? captured : null;
    let includeCapture = activeCapture !== null;
    // Start with the captured screenshot section collapsed by default on fresh opens; silent
    // capture remains attached on submit unless removed, and <imp-canvas-annotator> mounts on expand.
    let shotExpanded = useSaved ? chosenDraft.shotExpanded : false;
    let pendingSavedShapes: readonly AnnotatorShape[] = useSaved ? chosenDraft.shapes : [];
    let extraImages: FeedbackImagePayload[] = useSaved ? [...chosenDraft.extraImages] : [];
    let submitted = false;
    let submitting = false;
    let retaking = false;
    let holdDialogForExport = false;
    let closeExitPromise: Promise<void> | null = null;
    let mountSeq = 0;

    // Unified screenshot & annotation card: disclosure header, compact icon toolbar, spacious stage.
    const shotCard = doc.createElement('div');
    shotCard.className = 'imp-wb-fb-shot';
    shotCard.dataset['part'] = 'screenshot-card';

    const shotHeader = doc.createElement('div');
    shotHeader.className = 'imp-wb-fb-shot-hdr';

    const shotToggle = doc.createElement('button');
    shotToggle.type = 'button';
    shotToggle.className = 'imp-wb-fb-shot-toggle';
    shotToggle.dataset['action'] = 'toggle-screenshot';
    const shotChevron = makeIcon(doc, 'chevron', 'imp-wb-fb-chevron');
    const shotLabel = doc.createElement('span');
    shotLabel.className = 'imp-wb-fb-shot-label';
    shotLabel.dataset['part'] = 'shot-label';
    shotToggle.append(shotChevron, shotLabel);

    const fileInput = doc.createElement('input');
    fileInput.type = 'file';
    fileInput.accept = 'image/png,image/jpeg,image/webp,image/gif';
    fileInput.multiple = true;
    fileInput.hidden = true;
    fileInput.dataset['part'] = 'file-input';

    const makeIconBtn = (
      icon: FeedbackIconName,
      label: string,
      titleText: string,
      extra?: { readonly action?: string; readonly tool?: AnnotatorTool | 'pan' },
    ): ImpButton => {
      const btn = doc.createElement('imp-button') as ImpButton;
      btn.size = 'sm';
      btn.variant = 'outline';
      btn.iconOnly = true;
      btn.className = 'imp-wb-fb-icon-btn';
      btn.setAttribute('aria-label', label);
      btn.title = titleText;
      if (extra?.action) btn.dataset['action'] = extra.action;
      if (extra?.tool) btn.dataset['tool'] = extra.tool;
      btn.append(makeIcon(doc, icon));
      return btn;
    };

    const shotActions = doc.createElement('div');
    shotActions.className = 'imp-wb-fb-shot-actions';
    const retakeBtn = makeIconBtn('camera', 'Retake screenshot', 'Retake screenshot', { action: 'retake' });
    const attachBtn = makeIconBtn('image', 'Attach image', 'Attach image', { action: 'attach' });
    const removeShotBtn = makeIconBtn('trash', 'Remove screenshot', 'Remove screenshot', { action: 'remove-screenshot' });
    shotActions.append(retakeBtn, attachBtn, removeShotBtn);
    shotHeader.append(shotToggle, fileInput, shotActions);

    const shotBodyId = `workbench-feedback-shot-${++feedbackDialogSeq}`;
    shotToggle.setAttribute('aria-controls', shotBodyId);

    const shotBody = doc.createElement('div');
    shotBody.id = shotBodyId;
    shotBody.className = 'imp-wb-fb-shot-body';
    shotBody.dataset['part'] = 'screenshot-body';

    const toolbarWrap = doc.createElement('div');
    toolbarWrap.className = 'imp-wb-fb-toolbar-wrap';

    const toolsRow = doc.createElement('div');
    toolsRow.className = 'imp-wb-fb-tools';
    toolsRow.setAttribute('role', 'toolbar');
    toolsRow.setAttribute('aria-label', 'Annotation tools');

    const drawGroup = doc.createElement('div');
    drawGroup.className = 'imp-wb-fb-group';
    drawGroup.setAttribute('role', 'group');
    drawGroup.setAttribute('aria-label', 'Markup tools');

    const toolSpecs: readonly { readonly id: AnnotatorTool; readonly icon: FeedbackIconName; readonly label: string; readonly hint: string }[] = [
      { id: 'box', icon: 'box', label: 'Box', hint: 'Box (B)' },
      { id: 'arrow', icon: 'arrow', label: 'Arrow', hint: 'Arrow (A)' },
      { id: 'pen', icon: 'pen', label: 'Pen', hint: 'Pen (P)' },
      { id: 'redact', icon: 'redact', label: 'Redact', hint: 'Redact (R)' },
    ];
    const toolButtons = new Map<AnnotatorTool, ImpButton>();

    const swatchGroup = doc.createElement('div');
    swatchGroup.className = 'imp-wb-fb-swatches';
    swatchGroup.setAttribute('role', 'group');
    swatchGroup.setAttribute('aria-label', 'Ink color');
    const swatchBtns: HTMLButtonElement[] = [];

    const colorCycleBtn = doc.createElement('imp-button') as ImpButton;
    colorCycleBtn.size = 'sm';
    colorCycleBtn.variant = 'outline';
    colorCycleBtn.iconOnly = true;
    colorCycleBtn.className = 'imp-wb-fb-icon-btn imp-wb-fb-color-cycle';
    colorCycleBtn.dataset['action'] = 'cycle-color';
    const cycleRing = doc.createElement('span');
    cycleRing.className = 'imp-wb-fb-color-ring';
    cycleRing.dataset['impSwatch'] = '';
    cycleRing.setAttribute('aria-hidden', 'true');
    colorCycleBtn.append(cycleRing);

    const resolveActiveColor = (): string => getResolvedTheme().colors[SWATCH_DEFS[activeSwatchIdx]!.token];

    const syncSwatchUi = (): void => {
      const current = SWATCH_DEFS[activeSwatchIdx]!;
      swatchBtns.forEach((btn, idx) => {
        btn.setAttribute('aria-pressed', idx === activeSwatchIdx ? 'true' : 'false');
      });
      colorCycleBtn.dataset['swatch'] = current.key;
      colorCycleBtn.setAttribute('aria-label', `Ink color: ${current.name}`);
      colorCycleBtn.title = `Ink color: ${current.name} (click to cycle)`;
      const muted = panMode || activeTool === 'redact';
      swatchGroup.dataset['muted'] = muted ? 'true' : 'false';
      colorCycleBtn.dataset['muted'] = muted ? 'true' : 'false';
      if (annotator) annotator.color = resolveActiveColor();
    };

    const panBtn = makeIconBtn('pan', 'Pan', 'Pan screenshot (H, or Space+drag)', { tool: 'pan', action: 'pan' });
    panBtn.setAttribute('aria-pressed', 'false');

    const stage = doc.createElement('div');
    stage.className = 'imp-wb-fb-stage';
    stage.dataset['part'] = 'stage';

    const syncToolButtons = (): void => {
      for (const [id, btn] of toolButtons) {
        btn.setAttribute('aria-pressed', !panMode && id === activeTool ? 'true' : 'false');
      }
      panBtn.setAttribute('aria-pressed', panMode ? 'true' : 'false');
      if (panMode) stage.dataset['panMode'] = 'true';
      else delete stage.dataset['panMode'];
      syncSwatchUi();
    };

    const selectTool = (next: AnnotatorTool): void => {
      panMode = false;
      activeTool = next;
      if (annotator) annotator.tool = next;
      syncToolButtons();
    };

    const setPanMode = (next: boolean): void => {
      panMode = next;
      syncToolButtons();
    };

    for (const spec of toolSpecs) {
      const btn = makeIconBtn(spec.icon, spec.label, spec.hint, { tool: spec.id });
      btn.setAttribute('aria-pressed', spec.id === activeTool ? 'true' : 'false');
      btn.addEventListener('click', () => selectTool(spec.id));
      toolButtons.set(spec.id, btn);
      drawGroup.append(btn);
    }

    SWATCH_DEFS.forEach((sw, idx) => {
      const sb = doc.createElement('button');
      sb.type = 'button';
      sb.className = 'imp-wb-fb-swatch';
      sb.dataset['swatch'] = sw.key;
      sb.setAttribute('aria-label', sw.label);
      sb.title = sw.label;
      sb.setAttribute('aria-pressed', idx === activeSwatchIdx ? 'true' : 'false');
      const dot = doc.createElement('span');
      dot.className = 'imp-wb-fb-swatch-dot';
      dot.dataset['impSwatch'] = '';
      dot.setAttribute('aria-hidden', 'true');
      sb.append(dot);
      sb.addEventListener('click', () => {
        activeSwatchIdx = idx;
        syncSwatchUi();
      });
      swatchBtns.push(sb);
      swatchGroup.append(sb);
    });

    colorCycleBtn.addEventListener('click', () => {
      activeSwatchIdx = (activeSwatchIdx + 1) % SWATCH_DEFS.length;
      syncSwatchUi();
    });

    onThemeChange(() => syncSwatchUi(), { signal: dialogAc.signal });

    const toolSep = doc.createElement('span');
    toolSep.className = 'imp-wb-fb-sep';
    toolSep.setAttribute('aria-hidden', 'true');

    const toolSpacer = doc.createElement('span');
    toolSpacer.className = 'imp-wb-fb-spacer';
    toolSpacer.setAttribute('aria-hidden', 'true');

    const historyGroup = doc.createElement('div');
    historyGroup.className = 'imp-wb-fb-group';
    historyGroup.setAttribute('role', 'group');
    historyGroup.setAttribute('aria-label', 'Annotation history');
    const undoBtn = makeIconBtn('undo', 'Undo', 'Undo last mark', { action: 'undo' });
    const clearBtn = makeIconBtn('clear', 'Clear marks', 'Clear all marks', { action: 'clear' });
    undoBtn.disabled = true;
    clearBtn.disabled = true;
    undoBtn.addEventListener('click', () => {
      annotator?.undo();
    });
    clearBtn.addEventListener('click', () => {
      annotator?.clear();
    });
    historyGroup.append(undoBtn, clearBtn);

    toolsRow.append(drawGroup, toolSep, swatchGroup, colorCycleBtn, toolSpacer, historyGroup);

    const zoomRow = doc.createElement('div');
    zoomRow.className = 'imp-wb-fb-zoom';
    zoomRow.setAttribute('role', 'toolbar');
    zoomRow.setAttribute('aria-label', 'Zoom and pan controls');

    panBtn.addEventListener('click', () => setPanMode(!panMode));

    const zoomSpacer = doc.createElement('span');
    zoomSpacer.className = 'imp-wb-fb-zoom-spacer';
    zoomSpacer.setAttribute('aria-hidden', 'true');

    const zoomControls = doc.createElement('div');
    zoomControls.className = 'imp-wb-fb-group';
    zoomControls.setAttribute('role', 'group');
    zoomControls.setAttribute('aria-label', 'Zoom level');

    const zoomOutBtn = makeIconBtn('zoomOut', 'Zoom out', 'Zoom out (-)', { action: 'zoom-out' });
    const zoomResetBtn = doc.createElement('imp-button') as ImpButton;
    zoomResetBtn.size = 'sm';
    zoomResetBtn.variant = 'outline';
    zoomResetBtn.className = 'imp-wb-fb-zoom-readout';
    zoomResetBtn.dataset['action'] = 'zoom-reset';
    zoomResetBtn.title = 'Reset zoom to fit (0)';
    const zoomLabel = doc.createElement('span');
    zoomLabel.className = 'imp-wb-fb-zoom-label';
    zoomLabel.textContent = '100%';
    zoomResetBtn.append(zoomLabel);
    const zoomInBtn = makeIconBtn('zoomIn', 'Zoom in', 'Zoom in (+)', { action: 'zoom-in' });
    zoomControls.append(zoomOutBtn, zoomResetBtn, zoomInBtn);
    zoomRow.append(panBtn, zoomSpacer, zoomControls);
    toolbarWrap.append(toolsRow, zoomRow);

    const getAnnotStage = (): HTMLElement | null =>
      annotator?.querySelector<HTMLElement>("[data-part='stage']") ?? null;
    const getAnnotCanvas = (): HTMLCanvasElement | null =>
      annotator?.querySelector<HTMLCanvasElement>("[data-part='canvas']") ?? null;
    const readZoomMetrics = (): FeedbackZoomMetrics | null => {
      const st = getAnnotStage();
      const cv = getAnnotCanvas();
      if (!st || !cv || cv.hidden) return null;
      const viewW = st.clientWidth;
      const viewH = st.clientHeight;
      const baseW = cv.offsetWidth;
      const baseH = cv.offsetHeight;
      if (viewW <= 0 || viewH <= 0 || baseW <= 0 || baseH <= 0) return null;
      return { viewW, viewH, baseW, baseH };
    };

    const syncZoomUi = (): void => {
      const hasShot = includeCapture && activeCapture !== null;
      const zoomed = viewState.zoom > FEEDBACK_ZOOM_MIN + 0.001;
      const pct = Math.round(viewState.zoom * 100);
      zoomLabel.textContent = `${pct}%`;
      zoomResetBtn.setAttribute(
        'aria-label',
        zoomed ? `Reset zoom to fit (${pct}%)` : 'Zoom 100% (fit)',
      );
      zoomOutBtn.disabled = !hasShot || !zoomed;
      zoomInBtn.disabled = !hasShot || viewState.zoom >= FEEDBACK_ZOOM_MAX - 0.001;
      zoomResetBtn.disabled = !hasShot || (!zoomed && viewState.panX === 0 && viewState.panY === 0);
      panBtn.disabled = !hasShot;
      stage.dataset['zoom'] = String(Number(viewState.zoom.toFixed(3)));
      stage.dataset['panX'] = String(Number(viewState.panX.toFixed(2)));
      stage.dataset['panY'] = String(Number(viewState.panY.toFixed(2)));
      stage.dataset['zoomed'] = zoomed ? 'true' : 'false';
      const cv = getAnnotCanvas();
      if (cv) {
        cv.style.transform = zoomed || viewState.panX !== 0 || viewState.panY !== 0
          ? `translate3d(${viewState.panX.toFixed(2)}px, ${viewState.panY.toFixed(2)}px, 0) scale(${viewState.zoom.toFixed(4)})`
          : '';
      }
    };

    const applyZoomState = (next: FeedbackZoomState): void => {
      const m = readZoomMetrics();
      viewState = m ? clampFeedbackZoomPan(next, m) : { zoom: FEEDBACK_ZOOM_MIN, panX: 0, panY: 0 };
      syncZoomUi();
    };

    const zoomAtClient = (
      nextZoom: number,
      clientX?: number,
      clientY?: number,
      nextClientX = clientX,
      nextClientY = clientY,
    ): void => {
      const st = getAnnotStage();
      const m = readZoomMetrics();
      if (!st || !m) return;
      const sr = st.getBoundingClientRect();
      const cx = sr.left + sr.width / 2;
      const cy = sr.top + sr.height / 2;
      const fx = clientX === undefined ? 0 : clientX - cx;
      const fy = clientY === undefined ? 0 : clientY - cy;
      const nfx = nextClientX === undefined ? fx : nextClientX - cx;
      const nfy = nextClientY === undefined ? fy : nextClientY - cy;
      viewState = zoomFeedbackAtPoint(viewState, nextZoom, fx, fy, m, nfx, nfy);
      syncZoomUi();
    };

    const panBy = (dx: number, dy: number): void => {
      if (viewState.zoom <= FEEDBACK_ZOOM_MIN + 0.001) return;
      applyZoomState({ zoom: viewState.zoom, panX: viewState.panX + dx, panY: viewState.panY + dy });
    };

    const activeTouches = new Map<number, { readonly x: number; readonly y: number }>();
    let pinching = false;
    let suppressTouchUntilEmpty = false;
    let prevPinch: { readonly dist: number; readonly midX: number; readonly midY: number } | null = null;
    let panDrag: { readonly pointerId: number; readonly lastX: number; readonly lastY: number } | null = null;
    let cancelingAnnotator = false;

    const releaseStageCapture = (pointerId: number): void => {
      try {
        if (stage.hasPointerCapture?.(pointerId)) stage.releasePointerCapture(pointerId);
      } catch {
        // Ignore synthetic events without active pointer capture.
      }
    };

    const clearStageGestures = (): void => {
      if (panDrag) releaseStageCapture(panDrag.pointerId);
      for (const id of activeTouches.keys()) releaseStageCapture(id);
      panDrag = null;
      activeTouches.clear();
      pinching = false;
      suppressTouchUntilEmpty = false;
      prevPinch = null;
      delete stage.dataset['panning'];
    };

    const resetViewport = (): void => {
      clearStageGestures();
      viewState = { zoom: FEEDBACK_ZOOM_MIN, panX: 0, panY: 0 };
      syncZoomUi();
    };

    const readPinchPair = (): { readonly dist: number; readonly midX: number; readonly midY: number } | null => {
      const iter = activeTouches.values();
      const a = iter.next().value;
      const b = iter.next().value;
      if (!a || !b) return null;
      return {
        dist: Math.hypot(b.x - a.x, b.y - a.y),
        midX: (a.x + b.x) / 2,
        midY: (a.y + b.y) / 2,
      };
    };

    const abortAnnotatorStroke = (pointerId: number): void => {
      const cv = getAnnotCanvas();
      if (!cv || typeof PointerEvent !== 'function') return;
      cancelingAnnotator = true;
      try {
        cv.dispatchEvent(new PointerEvent('pointercancel', {
          pointerId,
          pointerType: 'touch',
          bubbles: false,
          cancelable: false,
        }));
      } finally {
        cancelingAnnotator = false;
      }
    };

    zoomOutBtn.addEventListener('click', () => zoomAtClient(viewState.zoom / FEEDBACK_ZOOM_STEP));
    zoomInBtn.addEventListener('click', () => zoomAtClient(viewState.zoom * FEEDBACK_ZOOM_STEP));
    zoomResetBtn.addEventListener('click', () => resetViewport());

    stage.addEventListener('wheel', (ev: WheelEvent) => {
      if (!includeCapture || !activeCapture || !readZoomMetrics()) return;
      ev.preventDefault();
      ev.stopPropagation();
      const st = getAnnotStage();
      const unit = ev.deltaMode === 1 ? 16 : ev.deltaMode === 2 ? (st?.clientHeight || 300) : 1;
      const dy = Math.min(240, Math.max(-240, ev.deltaY * unit));
      if (dy === 0) return;
      const factor = Math.exp(-dy * (ev.ctrlKey ? 0.01 : 0.0025));
      zoomAtClient(viewState.zoom * factor, ev.clientX, ev.clientY);
    }, { passive: false, signal: dialogAc.signal });

    stage.addEventListener('auxclick', (ev: MouseEvent) => {
      if (ev.button === 1) ev.preventDefault();
    }, { signal: dialogAc.signal });

    stage.addEventListener('pointerdown', (ev: PointerEvent) => {
      if (!includeCapture || !activeCapture) return;
      if (ev.pointerType === 'touch') {
        activeTouches.set(ev.pointerId, { x: ev.clientX, y: ev.clientY });
        if (activeTouches.size >= 2) {
          if (panDrag) {
            releaseStageCapture(panDrag.pointerId);
            panDrag = null;
          }
          for (const id of activeTouches.keys()) {
            if (id !== ev.pointerId) abortAnnotatorStroke(id);
            try { stage.setPointerCapture?.(id); } catch { /* synthetic */ }
          }
          pinching = true;
          suppressTouchUntilEmpty = true;
          prevPinch = readPinchPair();
          stage.dataset['panning'] = 'true';
          ev.preventDefault();
          ev.stopPropagation();
          return;
        }
        if (suppressTouchUntilEmpty) {
          ev.preventDefault();
          ev.stopPropagation();
          return;
        }
      }
      const isMiddle = ev.pointerType === 'mouse' && ev.button === 1;
      const isPrimary = ev.pointerType !== 'mouse' || ev.button === 0;
      if (isMiddle || (isPrimary && (panMode || spaceHeld))) {
        ev.preventDefault();
        ev.stopPropagation();
        panDrag = { pointerId: ev.pointerId, lastX: ev.clientX, lastY: ev.clientY };
        stage.dataset['panning'] = 'true';
        try { stage.setPointerCapture?.(ev.pointerId); } catch { /* synthetic */ }
      }
    }, { capture: true, signal: dialogAc.signal });

    stage.addEventListener('pointermove', (ev: PointerEvent) => {
      if (ev.pointerType === 'touch' && activeTouches.has(ev.pointerId)) {
        activeTouches.set(ev.pointerId, { x: ev.clientX, y: ev.clientY });
        if (pinching && activeTouches.size >= 2) {
          ev.preventDefault();
          ev.stopPropagation();
          const cur = readPinchPair();
          if (cur && prevPinch) {
            if (prevPinch.dist > 4 && cur.dist > 4) {
              zoomAtClient(
                viewState.zoom * (cur.dist / prevPinch.dist),
                prevPinch.midX,
                prevPinch.midY,
                cur.midX,
                cur.midY,
              );
            } else {
              panBy(cur.midX - prevPinch.midX, cur.midY - prevPinch.midY);
            }
          }
          prevPinch = cur;
          return;
        }
        if (suppressTouchUntilEmpty) {
          ev.preventDefault();
          ev.stopPropagation();
          return;
        }
      }
      if (panDrag && ev.pointerId === panDrag.pointerId) {
        ev.preventDefault();
        ev.stopPropagation();
        const dx = ev.clientX - panDrag.lastX;
        const dy = ev.clientY - panDrag.lastY;
        panDrag = { pointerId: panDrag.pointerId, lastX: ev.clientX, lastY: ev.clientY };
        panBy(dx, dy);
      }
    }, { capture: true, signal: dialogAc.signal });

    const endStagePointer = (ev: PointerEvent): void => {
      if (cancelingAnnotator) return;
      let consumed = false;
      if (ev.pointerType === 'touch' && activeTouches.delete(ev.pointerId)) {
        if (suppressTouchUntilEmpty) consumed = true;
        releaseStageCapture(ev.pointerId);
        if (activeTouches.size < 2) {
          pinching = false;
          prevPinch = null;
        }
        if (activeTouches.size === 0) {
          suppressTouchUntilEmpty = false;
          if (!panDrag) delete stage.dataset['panning'];
        }
      }
      if (panDrag && ev.pointerId === panDrag.pointerId) {
        panDrag = null;
        consumed = true;
        releaseStageCapture(ev.pointerId);
        if (!pinching) delete stage.dataset['panning'];
      }
      if (consumed) {
        ev.preventDefault();
        ev.stopPropagation();
      }
    };

    // Listen on `doc` so uncaptured letterbox touches that lift outside `stage` never leak in `activeTouches`.
    doc.addEventListener('pointerup', endStagePointer, { capture: true, signal: dialogAc.signal });
    doc.addEventListener('pointercancel', endStagePointer, { capture: true, signal: dialogAc.signal });
    stage.addEventListener('lostpointercapture', (ev: PointerEvent) => {
      if (ev.target === stage && panDrag && ev.pointerId === panDrag.pointerId) {
        panDrag = null;
        if (!pinching) delete stage.dataset['panning'];
      }
    }, { signal: dialogAc.signal });

    let stageRo: ResizeObserver | null = null;
    if (typeof ResizeObserver === 'function') {
      stageRo = new ResizeObserver(() => {
        if (viewState.zoom > FEEDBACK_ZOOM_MIN + 0.001) {
          const m = readZoomMetrics();
          if (m) {
            viewState = clampFeedbackZoomPan(viewState, m);
            syncZoomUi();
          }
        }
      });
      stageRo.observe(stage);
      dialogAc.signal.addEventListener('abort', () => stageRo?.disconnect(), { once: true });
    }

    doc.defaultView?.addEventListener('blur', () => {
      spaceHeld = false;
      delete stage.dataset['spacePan'];
      clearStageGestures();
    }, { signal: dialogAc.signal });

    const emptyShot = doc.createElement('div');
    emptyShot.className = 'imp-wb-fb-empty';
    emptyShot.dataset['part'] = 'empty-shot';
    emptyShot.textContent = 'No screenshot attached. Retake the viewport, attach an image, or drop one here.';

    shotBody.append(toolbarWrap, stage, emptyShot);
    shotCard.append(shotHeader, shotBody);

    const activeMarkCount = (): number =>
      annotator ? annotator.annotations.length : pendingSavedShapes.length;

    const syncShotUi = (): void => {
      const hasShot = includeCapture && activeCapture !== null;
      const count = hasShot ? activeMarkCount() : 0;
      shotLabel.textContent = formatShotLabel(hasShot, count);
      shotToggle.setAttribute('aria-expanded', shotExpanded ? 'true' : 'false');
      shotCard.dataset['expanded'] = shotExpanded ? 'true' : 'false';
      shotCard.dataset['hasShot'] = hasShot ? 'true' : 'false';
      dlg.dataset['shotExpanded'] = shotExpanded && hasShot ? 'true' : 'false';
      shotBody.hidden = !shotExpanded;
      removeShotBtn.hidden = !hasShot;
      toolbarWrap.hidden = !hasShot;
      toolsRow.hidden = !hasShot;
      zoomRow.hidden = !hasShot;
      stage.hidden = !hasShot;
      emptyShot.hidden = hasShot;
      undoBtn.disabled = !hasShot || !(annotator?.canUndo ?? false);
      clearBtn.disabled = !hasShot || count === 0;
      syncZoomUi();
    };

    const setErr = (msg: string, invalidSummary = false): void => {
      errEl.textContent = msg;
      errEl.hidden = msg.length === 0;
      summaryInput.invalid = invalidSummary;
    };

    summaryInput.addEventListener('input', () => {
      if (summaryInput.invalid && summaryInput.value.trim().length > 0) {
        setErr('');
      }
    });

    const mountAnnotator = async (
      src: string,
      initialShapes: readonly AnnotatorShape[] = [],
      resetHistory = false,
    ): Promise<void> => {
      const seq = ++mountSeq;
      const mod = await lazyLoadAnnotator(doc, opts.annotatorCssUrl);
      if (seq !== mountSeq || !dlg.isConnected) return;
      if (!annotator || resetHistory) {
        const el = doc.createElement(mod.IMP_CANVAS_ANNOTATOR_TAG) as ImpCanvasAnnotator;
        el.setAttribute('data-fit-stage', '');
        el.tool = activeTool;
        el.color = resolveActiveColor();
        el.setAttribute('aria-label', 'Annotate feedback screenshot');
        el.addEventListener('imp-change', () => syncShotUi());
        el.addEventListener('imp-load', () => {
          resetViewport();
          syncShotUi();
        });
        annotator = el;
        stage.replaceChildren(el);
        const innerStage = getAnnotStage();
        if (innerStage) stageRo?.observe(innerStage);
      }
      resetViewport();
      annotator.tool = activeTool;
      annotator.color = resolveActiveColor();
      annotator.src = src;
      for (const s of initialShapes) annotator.addShape(s);
      pendingSavedShapes = [];
      syncShotUi();
    };

    const mountAnnotatorSafe = (
      dataUrl: string,
      shapes: readonly AnnotatorShape[] = [],
      resetHistory = false,
    ): void => {
      void mountAnnotator(dataUrl, shapes, resetHistory).catch(() => {
        setErr('Screenshot annotator failed to load. Remove the screenshot or retake to retry.');
      });
    };

    shotToggle.addEventListener('click', () => {
      shotExpanded = !shotExpanded;
      syncShotUi();
      if (shotExpanded && includeCapture && activeCapture && !annotator) {
        mountAnnotatorSafe(activeCapture.dataUrl, pendingSavedShapes);
      }
    });

    removeShotBtn.addEventListener('click', () => {
      mountSeq++;
      includeCapture = false;
      activeCapture = null;
      pendingSavedShapes = [];
      annotator = null;
      stage.replaceChildren();
      resetViewport();
      setPanMode(false);
      shotExpanded = false;
      syncShotUi();
      shotToggle.focus({ preventScroll: true });
    });

    retakeBtn.addEventListener('click', () => {
      if (retaking || submitting) return;
      retaking = true;
      retakeBtn.disabled = true;
      sendBtn.disabled = true;
      setErr('');
      void (async () => {
        let fresh: CapturedViewport | null = null;
        const surface = dlg.querySelector('.imp-dialog-surface');
        dlg.dataset['capturing'] = '1';
        if (surface instanceof HTMLElement) surface.hidden = true;
        try {
          await new Promise<void>((resolve) => {
            const win = doc.defaultView;
            if (win) win.requestAnimationFrame(() => resolve());
            else resolve();
          });
          context = buildFeedbackContext(doc, opts);
          fresh = await captureSecretMaskedViewport(doc);
        } finally {
          if (surface instanceof HTMLElement) surface.hidden = false;
          delete dlg.dataset['capturing'];
          retaking = false;
          retakeBtn.disabled = false;
          if (!submitting) sendBtn.disabled = false;
        }
        if (!dlg.isConnected) return;
        if (!fresh) {
          setErr('Could not capture the viewport. Attach or paste an image instead.');
          return;
        }
        lastCapture.value = fresh;
        activeCapture = fresh;
        includeCapture = true;
        pendingSavedShapes = [];
        resetViewport();
        shotExpanded = true;
        syncShotUi();
        mountAnnotatorSafe(fresh.dataUrl, [], true);
        retakeBtn.focus({ preventScroll: true });
      })();
    });

    attachBtn.addEventListener('click', () => {
      fileInput.value = '';
      fileInput.click();
    });

    const extrasEl = doc.createElement('div');
    extrasEl.className = 'imp-wb-fb-extras';
    extrasEl.hidden = true;
    const renderExtras = (): void => {
      extrasEl.replaceChildren();
      extraImages.forEach((img, idx) => {
        const b = doc.createElement('imp-badge') as ImpBadge;
        b.size = 'sm';
        b.tone = 'neutral';
        b.className = 'imp-wb-fb-chip';
        const nameSpan = doc.createElement('span');
        nameSpan.className = 'imp-wb-fb-chip-name';
        nameSpan.textContent = img.name;
        const rm = doc.createElement('button');
        rm.type = 'button';
        rm.className = 'imp-wb-fb-chip-remove';
        rm.setAttribute('aria-label', `Remove ${img.name}`);
        rm.textContent = '\u00d7';
        rm.addEventListener('click', () => {
          extraImages = extraImages.filter((_, j) => j !== idx);
          renderExtras();
        });
        b.append(nameSpan, rm);
        extrasEl.append(b);
      });
      extrasEl.hidden = extraImages.length === 0;
    };
    renderExtras();

    // Grounded full-bleed footer bar: Include UI context on start, Cancel + Send Feedback on end.
    const footer = doc.createElement('div');
    footer.className = 'imp-wb-fb-footer';
    footer.dataset['slot'] = 'footer';

    const contextCheck = doc.createElement('imp-checkbox') as ImpCheckbox;
    contextCheck.className = 'imp-wb-fb-context';
    contextCheck.dataset['action'] = 'toggle-context';
    contextCheck.checked = useSaved ? chosenDraft.includeContext : opts.defaultIncludeScreenshot.peek();
    contextCheck.textContent = 'Include UI context';

    const footerActions = doc.createElement('div');
    footerActions.className = 'imp-wb-fb-actions';
    const actionPlatform = detectPlatform();
    const touchActionsMql = doc.defaultView?.matchMedia?.(FEEDBACK_TOUCH_ACTIONS_MEDIA) ?? null;

    const makeFooterAction = (
      action: 'cancel' | 'submit',
      variant: 'outline' | 'primary',
      iconName: 'x' | 'send',
      touchLabel: string,
      badgeText: string,
      keyShortcuts: string,
    ): ImpButton => {
      const btn = doc.createElement('imp-button') as ImpButton;
      btn.size = 'sm';
      btn.variant = variant;
      btn.dataset['action'] = action;
      btn.dataset['platform'] = actionPlatform;
      btn.setAttribute('aria-keyshortcuts', keyShortcuts);
      const icon = doc.createElement('imp-icon') as ImpIcon;
      icon.name = iconName;
      icon.size = 'sm';
      icon.className = 'imp-wb-fb-action-icon';
      icon.setAttribute('aria-hidden', 'true');
      const kbd = doc.createElement('kbd');
      kbd.className = 'imp-wb-fb-kbd';
      kbd.dataset['part'] = 'shortcut';
      kbd.setAttribute('aria-hidden', 'true');
      kbd.textContent = badgeText;
      const label = doc.createElement('span');
      label.className = 'imp-wb-fb-action-label';
      label.textContent = touchLabel;
      btn.append(icon, kbd, label);
      return btn;
    };

    const initialAffordances = getFeedbackActionAffordances(actionPlatform, Boolean(touchActionsMql?.matches));
    const cancelBtn = makeFooterAction(
      'cancel',
      'outline',
      'x',
      'Cancel',
      initialAffordances.cancelBadge,
      initialAffordances.cancelKeyShortcuts,
    );
    const sendBtn = makeFooterAction(
      'submit',
      'primary',
      'send',
      'Send',
      initialAffordances.submitBadge,
      initialAffordances.submitKeyShortcuts,
    );
    const syncActionLabels = (): void => {
      const aff = getFeedbackActionAffordances(actionPlatform, Boolean(touchActionsMql?.matches));
      cancelBtn.setAttribute('aria-label', aff.cancelAriaLabel);
      cancelBtn.title = aff.cancelTitle;
      sendBtn.setAttribute('aria-label', aff.submitAriaLabel);
      sendBtn.title = aff.submitTitle;
    };
    syncActionLabels();
    touchActionsMql?.addEventListener('change', syncActionLabels, { signal: dialogAc.signal });
    footerActions.append(cancelBtn, sendBtn);
    footer.append(contextCheck, footerActions);

    fieldsWrap.append(summaryField, detailsField);
    form.append(errEl, fieldsWrap, shotCard, extrasEl);
    dlg.append(form, footer);
    doc.body.append(dlg);

    // Prepend leading feedback icon to dialog header and label close control cleanly.
    const chrome = dlg.querySelector('.imp-dialog-chrome');
    const titleEl = chrome?.querySelector('.imp-dialog-title');
    if (chrome && titleEl) {
      chrome.insertBefore(makeIcon(doc, 'bug', 'imp-wb-fb-title-icon'), titleEl);
    }
    const closeBtn = chrome?.querySelector('.imp-dialog-close');
    if (closeBtn instanceof HTMLButtonElement) {
      closeBtn.setAttribute('aria-label', 'Close feedback');
      closeBtn.title = 'Close (Esc)';
    }

    syncSwatchUi();
    syncShotUi();

    summaryInput.dataset['initialFocus'] = 'true';
    summaryInput.addEventListener(
      'focusout',
      () => {
        delete summaryInput.dataset['initialFocus'];
      },
      { once: true, signal: dialogAc.signal },
    );
    activeDialog = dlg;
    activeDialogAc = dialogAc;
    activeSummary = summaryInput;
    isOpen.value = true;
    const overConfirm = getTopFocusLayer(doc) === 'confirm';
    dlg.show();
    // When opened above a `confirm`-layer modal (e.g. <imp-confirm-gate>, rank 6 > modal rank 5),
    // push a matching `confirm` scope (without a duplicate onDismiss/CloseWatcher) so syncInert()
    // and the Tab trap keep Feedback interactive above it instead of deadlocking both dialogs.
    const fbSurface = dlg.dialogElement;
    if (overConfirm && fbSurface) {
      pushFocusScope(fbSurface, {
        layer: 'confirm',
        trap: true,
        modal: true,
        initialFocus: () => summaryInput.inputElement ?? fbSurface,
        restoreFocus: false,
        signal: dialogAc.signal,
      });
    }
    queueMicrotask(() => summaryInput.inputElement?.focus({ preventScroll: true }));

    if (shotExpanded && includeCapture && activeCapture) {
      mountAnnotatorSafe(activeCapture.dataUrl, pendingSavedShapes);
    }

    const ingestImageFiles = async (files: FileList | null): Promise<void> => {
      if (!files) return;
      for (const f of Array.from(files)) {
        const mime = f.type.toLowerCase();
        if (!ALLOWED_FEEDBACK_IMAGE_MIMES.has(mime)) {
          if (mime.startsWith('image/')) {
            setErr('Only PNG, JPEG, WebP, and GIF images are supported.');
          }
          continue;
        }
        if (f.size > MAX_CAPTURE_PNG_BYTES) {
          setErr('Attached image exceeds the 4 MiB limit.');
          continue;
        }
        const usedSlots = (includeCapture && activeCapture ? 1 : 0) + extraImages.length;
        if (usedSlots >= MAX_FEEDBACK_IMAGES) {
          setErr(`Up to ${MAX_FEEDBACK_IMAGES} images can be attached.`);
          break;
        }
        setErr('');
        const dataUrl = await blobToDataUrl(f);
        if (!dlg.isConnected) return;
        if (!includeCapture || !activeCapture) {
          activeCapture = Object.freeze({ dataUrl, width: 0, height: 0, scale: 1, maskedRects: Object.freeze([]) });
          includeCapture = true;
          pendingSavedShapes = [];
          shotExpanded = true;
          syncShotUi();
          try {
            await mountAnnotator(dataUrl, [], true);
          } catch {
            setErr('Screenshot annotator failed to load. Remove the screenshot or retry.');
          }
        } else {
          extraImages = [...extraImages, { name: f.name || `image-${extraImages.length + 1}.png`, data_url: dataUrl }];
          renderExtras();
        }
      }
    };

    fileInput.addEventListener('change', () => {
      void ingestImageFiles(fileInput.files);
    });
    dlg.addEventListener('paste', (ev: ClipboardEvent) => {
      const files = ev.clipboardData?.files;
      if (files && Array.from(files).some((f) => f.type.startsWith('image/'))) {
        void ingestImageFiles(files);
      }
    });
    dlg.addEventListener('dragover', (ev: DragEvent) => {
      if (ev.dataTransfer?.types.includes('Files')) {
        ev.preventDefault();
        shotCard.dataset['dropActive'] = 'true';
      }
    });
    dlg.addEventListener('dragleave', (ev: DragEvent) => {
      if (!(ev.relatedTarget instanceof Node) || !dlg.contains(ev.relatedTarget)) {
        delete shotCard.dataset['dropActive'];
      }
    });
    dlg.addEventListener('drop', (ev: DragEvent) => {
      delete shotCard.dataset['dropActive'];
      if (ev.dataTransfer?.files.length) {
        ev.preventDefault();
        void ingestImageFiles(ev.dataTransfer.files);
      }
    });

    const doSubmit = (): void => {
      if (submitting || retaking || !dlg.open || sendBtn.disabled || sendBtn.loading) return;
      const rawSummary = summaryInput.value;
      const title = rawSummary.trim();
      if (!title) {
        setErr('Enter a summary before sending.', true);
        summaryInput.inputElement?.focus();
        return;
      }
      setErr('');
      submitting = true;
      submitted = true;
      sendBtn.loading = true;
      cancelBtn.disabled = true;

      const rawDetails = detailsInput.value;
      const body = rawDetails.trim().slice(0, MAX_FEEDBACK_BODY);
      const captureSnap = includeCapture ? activeCapture : null;
      const shapesSnap: readonly AnnotatorShape[] = captureSnap
        ? Object.freeze(annotator ? [...annotator.annotations] : [...pendingSavedShapes])
        : Object.freeze([]);
      const annotatorSnap = captureSnap && shapesSnap.length > 0 ? annotator : null;
      const extrasSnap: readonly FeedbackImagePayload[] = Object.freeze([...extraImages]);
      const includeContextSnap = contextCheck.checked;
      const contextSnap = includeContextSnap ? context : null;
      const shotExpandedSnap = shotExpanded;
      const clientOpId = mintClientOpId();

      const recoveryDraft: FeedbackTransientDraft = Object.freeze({
        summary: rawSummary,
        details: rawDetails,
        includeCapture: captureSnap !== null,
        includeContext: includeContextSnap,
        shotExpanded: shotExpandedSnap,
        capture: captureSnap,
        shapes: shapesSnap,
        extraImages: extrasSnap,
        savedAtMs: Date.now(),
      });

      // Clear any non-failure scratch draft so a fresh reopen starts clean unless this send fails.
      if (failedDraftOpId === null) {
        draft = null;
      }

      holdDialogForExport = annotatorSnap !== null;
      dlg.dataset['dismissKind'] = 'send';
      dlg.close('programmatic');
      const exitPromise = closeExitPromise ?? Promise.resolve();

      void submitInBackground({
        clientOpId,
        title,
        body,
        capture: captureSnap,
        shapes: shapesSnap,
        liveAnnotator: annotatorSnap,
        extraImages: extrasSnap,
        context: contextSnap,
        recoveryDraft,
        exitPromise,
        releaseDialog: () => {
          holdDialogForExport = false;
          if (dlg.isConnected) dlg.remove();
        },
      });
    };

    let imeComposing = false;
    dlg.addEventListener('compositionstart', () => { imeComposing = true; }, { signal: dialogAc.signal });
    dlg.addEventListener('compositionend', () => { imeComposing = false; }, { signal: dialogAc.signal });

    const doCancel = (): void => {
      if (submitting || retaking || !dlg.open || cancelBtn.disabled) return;
      if (failedDraftOpId === null) {
        draft = null;
      }
      submitted = true;
      dlg.close('close-button');
    };
    cancelBtn.addEventListener('click', doCancel);
    sendBtn.addEventListener('click', doSubmit);
    // Capture Cmd/Ctrl+Enter before focused <imp-button> press handlers consume Enter,
    // while still honoring active IME composition (including Safari compositionend ordering).
    dlg.addEventListener('keydown', (ev: KeyboardEvent) => {
      if (imeComposing || !isFeedbackSubmitKeyEvent(ev)) return;
      ev.preventDefault();
      ev.stopPropagation();
      doSubmit();
    }, { capture: true, signal: dialogAc.signal });
    dlg.addEventListener('keydown', (ev: KeyboardEvent) => {
      if (imeComposing || ev.isComposing || ev.keyCode === 229) return;
      if (isEditableTextTarget(ev.target)) return;
      if ((ev.metaKey || ev.ctrlKey) && !ev.altKey && annotator && includeCapture && activeCapture) {
        if (ev.defaultPrevented) return;
        const k = ev.key.toLowerCase();
        if (k === 'z') {
          ev.preventDefault();
          if (ev.shiftKey) annotator.redo();
          else annotator.undo();
          return;
        }
        if (k === 'y' && ev.ctrlKey && !ev.metaKey && !ev.shiftKey) {
          ev.preventDefault();
          annotator.redo();
          return;
        }
      }
      if (!ev.metaKey && !ev.ctrlKey && !ev.altKey && shotExpanded && includeCapture && activeCapture) {
        if (ev.key === ' ' && !isSpaceActivatableTarget(ev.target)) {
          ev.preventDefault();
          spaceHeld = true;
          stage.dataset['spacePan'] = 'true';
          return;
        }
        const k = ev.key.toLowerCase();
        if (k === 'b') { ev.preventDefault(); selectTool('box'); }
        else if (k === 'a') { ev.preventDefault(); selectTool('arrow'); }
        else if (k === 'p') { ev.preventDefault(); selectTool('pen'); }
        else if (k === 'r') { ev.preventDefault(); selectTool('redact'); }
        else if (k === 'h') { ev.preventDefault(); setPanMode(!panMode); }
        else if (ev.key === '+' || ev.key === '=') { ev.preventDefault(); zoomAtClient(viewState.zoom * FEEDBACK_ZOOM_STEP); }
        else if (ev.key === '-' || ev.key === '_') { ev.preventDefault(); zoomAtClient(viewState.zoom / FEEDBACK_ZOOM_STEP); }
        else if (ev.key === '0') { ev.preventDefault(); resetViewport(); }
      }
    });
    doc.addEventListener('keyup', (ev: KeyboardEvent) => {
      if (ev.key === ' ' && spaceHeld) {
        spaceHeld = false;
        delete stage.dataset['spacePan'];
      }
    }, { signal: dialogAc.signal });

    dlg.addEventListener('imp-close', () => {
      dialogAc.abort();
      const shapes = annotator ? [...annotator.annotations] : [...pendingSavedShapes];
      const hasContent =
        summaryInput.value.trim().length > 0 ||
        detailsInput.value.trim().length > 0 ||
        shapes.length > 0 ||
        extraImages.length > 0;
      if (!submitted && hasContent) {
        failedDraftOpId = null;
        draft = Object.freeze({
          summary: summaryInput.value,
          details: detailsInput.value,
          includeCapture,
          includeContext: contextCheck.checked,
          shotExpanded,
          capture: activeCapture,
          shapes: Object.freeze(shapes),
          extraImages: Object.freeze([...extraImages]),
          savedAtMs: Date.now(),
        });
        toast({
          title: 'Draft saved',
          tone: 'neutral',
          durationMs: 5000,
          action: { label: 'Reopen', onAction: () => { void openDialog(true); } },
          document: doc,
        });
      }
      isOpen.value = false;
      if (activeDialogAc === dialogAc) activeDialogAc = null;
      if (activeDialog === dlg) activeDialog = null;
      if (activeSummary === summaryInput) activeSummary = null;
      // Free the canonical dialog ID immediately so rapid reopen never creates duplicate IDs while
      // the GPU-composited exit transition completes. Keep `data-widget="workbench.feedback"` so
      // `feedback.css` exit rules (`[data-dismiss-kind='send'] .imp-dialog-surface[data-state='exiting']`)
      // stay matched through the entire exit transition!
      dlg.removeAttribute('id');
      const exitDone = waitDialogExit(dlg).then(() => {
        if (!holdDialogForExport && dlg.isConnected) {
          dlg.remove();
        }
        if (!activeDialog?.open && opener && opener.isConnected && !opener.hidden) {
          const ae = doc.activeElement;
          const shouldRestore =
            !ae ||
            ae === doc.body ||
            ae === doc.documentElement ||
            dlg.contains(ae) ||
            (explicitTrigger != null && opener === explicitTrigger && ae === prevActive);
          if (shouldRestore && ae !== opener) {
            opener.focus({ preventScroll: true });
          }
        }
      });
      closeExitPromise = exitDone;
    }, { once: true });

    return true;
  };

  opts.signal.addEventListener('abort', () => {
    activeDialogAc?.abort();
    activeDialogAc = null;
    activeDialog?.remove();
    activeDialog = null;
    activeSummary = null;
    isOpen.value = false;
    isOpening.value = false;
  }, { once: true });

  return {
    open: isOpen,
    opening: isOpening,
    queuedCount,
    lastCapture,
    openDialog: (trigger) => openDialog(false, undefined, undefined, trigger),
    flushQueue,
  };
}

/** Builds the stroked multi-part inline SVG bug icon with grouped hover-animated parts. */
export function makeFeedbackBugIcon(doc: Document): SVGSVGElement {
  const svg = doc.createElementNS(SVG_NS, 'svg');
  svg.setAttribute('viewBox', '0 0 24 24');
  svg.setAttribute('fill', 'none');
  svg.setAttribute('stroke', 'currentColor');
  svg.setAttribute('stroke-width', '1.5');
  svg.setAttribute('stroke-linecap', 'round');
  svg.setAttribute('stroke-linejoin', 'round');
  svg.setAttribute('aria-hidden', 'true');
  svg.setAttribute('focusable', 'false');
  svg.setAttribute('class', 'imp-wb-fb-bug-svg');

  const addPath = (parent: SVGGElement, d: string): void => {
    const p = doc.createElementNS(SVG_NS, 'path');
    p.setAttribute('d', d);
    parent.append(p);
  };
  const addDot = (parent: SVGGElement, cx: string, cy: string, r: string): void => {
    const c = doc.createElementNS(SVG_NS, 'circle');
    c.setAttribute('cx', cx);
    c.setAttribute('cy', cy);
    c.setAttribute('r', r);
    c.setAttribute('fill', 'currentColor');
    c.setAttribute('stroke', 'none');
    parent.append(c);
  };

  const legsA = doc.createElementNS(SVG_NS, 'g');
  legsA.setAttribute('class', 'imp-bug-legs-a');
  addPath(legsA, 'M8.1 11.4L4.7 9.6');
  addPath(legsA, 'M16.5 14.2H20.1');
  addPath(legsA, 'M8.1 16.9L4.8 19.0');

  const legsB = doc.createElementNS(SVG_NS, 'g');
  legsB.setAttribute('class', 'imp-bug-legs-b');
  addPath(legsB, 'M15.9 11.4L19.3 9.6');
  addPath(legsB, 'M7.5 14.2H3.9');
  addPath(legsB, 'M15.9 16.9L19.2 19.0');

  const body = doc.createElementNS(SVG_NS, 'g');
  body.setAttribute('class', 'imp-bug-body');

  const antL = doc.createElementNS(SVG_NS, 'g');
  antL.setAttribute('class', 'imp-bug-ant-l');
  addPath(antL, 'M10.2 6.8L8.2 3.8');
  addDot(antL, '7.9', '3.5', '0.65');

  const antR = doc.createElementNS(SVG_NS, 'g');
  antR.setAttribute('class', 'imp-bug-ant-r');
  addPath(antR, 'M13.8 6.8L15.8 3.8');
  addDot(antR, '16.1', '3.5', '0.65');

  // Cute rounded head sitting atop the segmented carapace.
  addPath(body, 'M9.1 9.0a2.9 2.9 0 0 1 5.8 0');

  const shell = doc.createElementNS(SVG_NS, 'rect');
  shell.setAttribute('x', '7.5');
  shell.setAttribute('y', '8.8');
  shell.setAttribute('width', '9');
  shell.setAttribute('height', '11.4');
  shell.setAttribute('rx', '4.5');
  body.append(shell);

  addPath(body, 'M7.9 12.1h8.2');
  addPath(body, 'M12 12.1v8.0');
  addDot(body, '10.1', '15.0', '0.55');
  addDot(body, '13.9', '15.0', '0.55');
  addDot(body, '10.2', '17.5', '0.45');
  addDot(body, '13.8', '17.5', '0.45');

  body.prepend(antL, antR);
  svg.append(legsA, legsB, body);
  return svg;
}
