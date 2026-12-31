// workbench.feedback — Silent pre-dialog secret-masked viewport capture, lazy <imp-canvas-annotator>, and feedback submit.
import { mintClientOpId } from '@imp/core/dispatch';
import { getActiveModalRoot, getResponderChain, getTopFocusLayer, hasOpenOverlay, isElementInert, pushFocusScope } from '@imp/core/focus';
import { type KeyPlatform, detectPlatform } from '@imp/core/key';
import { type ReadonlySignal, type Signal, computed, effect, signal } from '@imp/core/reactive';
import type {
  JsonObject,
  JsonValue,
  OutboxActionExecutor,
  OutboxEntry,
  StateController,
  TransportCommitResult,
} from '@imp/core/state';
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
import {
  type DictationInputElement,
  OMNIBOX_CANCEL_ICON,
  OMNIBOX_SEND_ICON,
  registerDictationTarget,
  syncSendActionButton,
} from '@imp/components/omnibox_helpers';
import '@imp/components/popover';
import type { ImpPopover } from '@imp/components/popover';
import { attachKeyboardScrollAnchor } from '@imp/components/scroll_helpers';
import { type ImpTextarea, defineTextarea } from '@imp/components/textarea';
import { type ImpToast, createWorkingToasts, toast } from '@imp/components/toast';
import {
  ACTION_FEEDBACK_SUBMIT,
  BLOB_ID_RE,
  FEEDBACK_DRAFT_KEY,
  MAX_BLOB_ENTRY_BYTES,
  type OfflineCache,
  blobToBase64DataUrl,
  dataUrlToBlob,
} from './offline_cache';
import {
  FEEDBACK_BUTTON_ID,
  FEEDBACK_DIALOG_ID,
  type FeedbackTriggerGuardOptions,
  attachFeedbackTriggerGuard,
  holdAutoPopovers,
  isFeedbackTriggerHit,
  makeFeedbackBugIcon,
  queryOpenPopovers,
} from './topbar';

import { scrubSecrets } from './shell';

export { scrubSecrets };
export {
  FEEDBACK_BUTTON_ID,
  FEEDBACK_DIALOG_ID,
  type FeedbackTriggerGuardOptions,
  attachFeedbackTriggerGuard,
  holdAutoPopovers,
  isFeedbackTriggerHit,
  makeFeedbackBugIcon,
};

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
  | { readonly ok: true; readonly id: string; readonly taskId?: string; readonly seq?: number; readonly deduped?: boolean }
  | {
      readonly ok: false;
      readonly retryable: boolean;
      readonly message: string;
      readonly status?: number;
      readonly code?: string;
      readonly retryAfterMs?: number;
    };

type SwatchKey = 'danger' | 'warn' | 'accent' | 'ok';
type SwatchToken = '--imp-danger' | '--imp-warn' | '--imp-accent' | '--imp-ok';

interface SwatchDef {
  readonly key: SwatchKey;
  readonly token: SwatchToken;
  readonly name: string;
  readonly label: string;
}

export type FeedbackDestination = 'github' | 'impromptu';

export interface FeedbackRoutingConfig {
  readonly defaultDestination: FeedbackDestination;
  readonly githubRepo: string;
}

export interface GitHubFeedbackIssueInput {
  readonly repo?: string | undefined;
  readonly title: string;
  readonly body: string;
  readonly context: FeedbackContextPayload | null;
  readonly imageCount?: number | undefined;
}

export interface GitHubFeedbackIssue {
  readonly repo: string;
  readonly title: string;
  readonly body: string;
  readonly url: string;
  readonly truncated: boolean;
}

interface FeedbackTransientDraft {
  readonly summary: string;
  readonly details: string;
  readonly destination?: FeedbackDestination | undefined;
  readonly includeCapture: boolean;
  readonly includeContext: boolean;
  readonly shotExpanded: boolean;
  readonly capture: CapturedViewport | null;
  readonly shapes: readonly AnnotatorShape[];
  readonly extraImages: readonly FeedbackImagePayload[];
  readonly savedAtMs: number;
}

export const DEFAULT_FEEDBACK_DESTINATION: FeedbackDestination = 'github';
export const DEFAULT_FEEDBACK_GITHUB_REPO = 'danielsuo/impromptu';
export const GITHUB_FEEDBACK_LABEL = 'feedback';
export const MAX_GITHUB_ISSUE_TITLE_CHARS = 240;
export const MAX_GITHUB_ISSUE_URL_LEN = 7_500;
export const GITHUB_SCREENSHOT_COPIED_MSG =
  'Screenshot copied \u2014 press Cmd/Ctrl+V in the GitHub issue body';
export const MAX_FEEDBACK_BODY = 16_000;
export const MAX_FEEDBACK_IMAGES = 4;
export const MAX_CAPTURE_EDGE_PX = 2560;
export const MAX_CAPTURE_PNG_BYTES = 4 * 1024 * 1024;
export const MAX_FEEDBACK_REQUEST_BYTES = 12 * 1024 * 1024;
export const CAPTURE_TIMEOUT_MS = 250;
export const FEEDBACK_DRAFT_TTL_MS = 10 * 60 * 1000;
/** Minimum (fit-to-stage) zoom multiplier for the feedback screenshot preview. */
export const FEEDBACK_ZOOM_MIN = 1;
/** Maximum zoom multiplier for the feedback screenshot preview. */
export const FEEDBACK_ZOOM_MAX = 5;
/** Multiplicative zoom step for toolbar buttons and keyboard +/- shortcuts. */
export const FEEDBACK_ZOOM_STEP = 1.25;
/** Media query matching compact/coarse-pointer viewports where feedback footer buttons render icon-only. */
export const FEEDBACK_TOUCH_ACTIONS_MEDIA = '(max-width: 34rem), (pointer: coarse)';
const FEEDBACK_WIDE_TOOLBAR_MEDIA = '(min-width: 52rem)';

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
  dictating = false,
): FeedbackActionAffordances {
  const isMac = platform === 'mac';
  const submitBadge = isMac ? '\u2318\u21b5' : 'Ctrl+\u21b5';
  const cancelBadge = 'Esc';
  const cancelBase = dictating ? 'Cancel dictation' : 'Cancel feedback';
  return Object.freeze({
    platform,
    submitBadge,
    submitAriaLabel: touchLayout
      ? 'Send feedback'
      : (isMac ? 'Send feedback (Command+Enter)' : 'Send feedback (Ctrl+Enter)'),
    submitTitle: touchLayout ? 'Send feedback' : `Send feedback (${submitBadge})`,
    submitKeyShortcuts: isMac ? 'Meta+Enter' : 'Control+Enter',
    cancelBadge,
    cancelAriaLabel: touchLayout ? cancelBase : `${cancelBase} (Escape)`,
    cancelTitle: touchLayout ? cancelBase : `${cancelBase} (${cancelBadge})`,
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
]);
const SVG_NS = 'http://www.w3.org/2000/svg';
const XLINK_NS = 'http://www.w3.org/1999/xlink';
const MASK_BLEED_PX = 2;
const SVG_DECODE_TIMEOUT_MS = 1_200;
const PNG_ENCODE_TIMEOUT_MS = 1_500;

const SWATCH_DEFS: readonly SwatchDef[] = [
  { key: 'danger', token: '--imp-danger', name: 'Red', label: 'Red ink' },
  { key: 'warn', token: '--imp-warn', name: 'Amber', label: 'Amber ink' },
  { key: 'accent', token: '--imp-accent', name: 'Blue', label: 'Blue ink' },
  { key: 'ok', token: '--imp-ok', name: 'Green', label: 'Green ink' },
];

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

const GH_OWNER_RE = /^[A-Za-z0-9](?:[A-Za-z0-9-]{0,37}[A-Za-z0-9])?$/;
const GH_REPO_RE = /^[A-Za-z0-9][A-Za-z0-9._-]{0,99}$/;
const GH_COOKIE_LINE_RE = /\b((?:cookie|set-cookie)\s*:\s*)[^\r\n]+/gi;
const GH_EXTRA_QUERY_SECRET_RE =
  /([?&](?:session|session_id|sid|cookie|code|state|jwt|bearer|ticket|nonce|cred|credential|credentials)=)[^&#\s]*/gi;
const GH_SECRET_QUERY_KEY_RE =
  /(?:token|auth|key|secret|password|passwd|sig|session|cookie|cap|code|state|cred|jwt|bearer|ticket|nonce)|^sid$|^thread(?:_id)?$/i;
const GH_JWT_RE = /\beyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\b/g;
const GH_FILE_URI_RE = /\bfile:\/\/[^\s)\x27\x22<>\x60,;]+/gi;
const GH_WIN_PATH_RE = /(^|[\s(\x27\x22\x60=[:])([A-Za-z]:\\[^\s)\x27\x22<>\x60,;:*?|]+)/g;
const GH_POSIX_PATH_RE =
  /(^|[\s(\x27\x22\x60=[:])((?:\/(?:usr\/local\/[^/\s]+\/)?home|\/Users|\/root|\/tmp|\/var\/folders|\/private\/(?:var|tmp)|\/run\/user)\/[^\s)\x27\x22<>\x60,;]+|~\/[^\s)\x27\x22<>\x60,;]+)/g;
const GH_LONE_SURROGATE_RE = /[\uD800-\uDBFF](?![\uDC00-\uDFFF])|(?<![\uD800-\uDBFF])[\uDC00-\uDFFF]/g;
const GH_TRUNC_NOTE = '_[Truncated to fit GitHub URL limit \u2014 paste remaining details if needed.]_';
const MAX_GH_ENV_URL_CHARS = 512;
let destLabelSeq = 0;

function isPlainRecord(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null && !Array.isArray(v);
}

/** Validates and normalizes a feedback destination token (`'github'` or `'impromptu'`). */
export function normalizeFeedbackDestination(raw: unknown): FeedbackDestination | undefined {
  if (typeof raw !== 'string' || /[\x00-\x1f\x7f]/.test(raw)) return undefined;
  const clean = raw.trim().toLowerCase();
  return clean === 'github' || clean === 'impromptu' ? clean : undefined;
}

/** Validates and normalizes a strict GitHub `owner/repo` slug (matching Rust `[ui.feedback].github_repo`). */
export function normalizeFeedbackGitHubRepo(raw: unknown): string | undefined {
  if (typeof raw !== 'string' || /[\x00-\x1f\x7f]/.test(raw)) return undefined;
  const clean = raw.trim();
  const slash = clean.indexOf('/');
  if (slash <= 0 || clean.indexOf('/', slash + 1) !== -1) return undefined;
  const owner = clean.slice(0, slash);
  const repo = clean.slice(slash + 1);
  if (!GH_OWNER_RE.test(owner) || owner.includes('--')) return undefined;
  if (!GH_REPO_RE.test(repo) || repo.includes('..') || repo.toLowerCase().endsWith('.git')) return undefined;
  return `${owner}/${repo}`;
}

function readInlineManifestRecord(doc?: Document | null): Record<string, unknown> | null {
  const el = doc?.getElementById?.('imp-mvp-plugins');
  if (!el || el.tagName !== 'SCRIPT') return null;
  const raw = el.textContent?.trim() ?? '';
  if (!raw) return null;
  try {
    const parsed: unknown = JSON.parse(raw);
    return isPlainRecord(parsed) ? parsed : null;
  } catch {
    return null;
  }
}

/**
 * Resolves effective feedback routing defaults from explicit overrides, `__impDirectStoreConfig`,
 * `__impBootPlugins`, inline `#imp-mvp-plugins`, then OSS defaults (`github` + `danielsuo/impromptu`).
 */
export function resolveFeedbackRoutingConfig(
  doc?: Document | null,
  overrides?: { readonly defaultDestination?: string | undefined; readonly githubRepo?: string | undefined },
): FeedbackRoutingConfig {
  const g = globalThis as Record<string, unknown>;
  const w = (doc?.defaultView ?? null) as unknown as Record<string, unknown> | null;
  const sources: Array<Record<string, unknown> | null> = [
    isPlainRecord(w?.['__impDirectStoreConfig']) ? w['__impDirectStoreConfig'] : null,
    isPlainRecord(g['__impDirectStoreConfig']) ? g['__impDirectStoreConfig'] : null,
    isPlainRecord(w?.['__impBootPlugins']) ? w['__impBootPlugins'] : null,
    isPlainRecord(g['__impBootPlugins']) ? g['__impBootPlugins'] : null,
    readInlineManifestRecord(doc),
  ];
  let defaultDestination = normalizeFeedbackDestination(overrides?.defaultDestination);
  let githubRepo = normalizeFeedbackGitHubRepo(overrides?.githubRepo);
  for (const src of sources) {
    if (!src) continue;
    defaultDestination ??= normalizeFeedbackDestination(
      src['feedbackDefaultDestination'] ?? src['feedback_default_destination'],
    );
    githubRepo ??= normalizeFeedbackGitHubRepo(src['feedbackGitHubRepo'] ?? src['feedback_github_repo']);
    if (defaultDestination && githubRepo) break;
  }
  return Object.freeze({
    defaultDestination: defaultDestination ?? DEFAULT_FEEDBACK_DESTINATION,
    githubRepo: githubRepo ?? DEFAULT_FEEDBACK_GITHUB_REPO,
  });
}

function toWellFormedUtf16(raw: string): string {
  return raw.replace(GH_LONE_SURROGATE_RE, '\uFFFD');
}

/** Redacts secrets, full cookie headers, JWTs, and local filesystem paths for public GitHub issues. */
export function redactForGitHubIssue(raw: string): string {
  if (!raw) return '';
  const pre = toWellFormedUtf16(raw)
    .replace(GH_COOKIE_LINE_RE, '$1[REDACTED]')
    .replace(GH_EXTRA_QUERY_SECRET_RE, '$1[REDACTED]');
  return scrubSecrets(pre)
    .replace(GH_JWT_RE, '[REDACTED]')
    .replace(GH_FILE_URI_RE, '[REDACTED_PATH]')
    .replace(GH_WIN_PATH_RE, '$1[REDACTED_PATH]')
    .replace(GH_POSIX_PATH_RE, '$1[REDACTED_PATH]');
}

/** Strips origin, credentials, hash, and secret query params from a URL for a public GitHub issue. */
export function sanitizeGitHubFeedbackUrl(rawUrl: string): string {
  const trimmed = toWellFormedUtf16(rawUrl).trim();
  if (!trimmed) return '/';
  if (/^file:/i.test(trimmed)) return '[REDACTED_PATH]';
  try {
    const u = new URL(trimmed, 'http://localhost');
    if (u.protocol === 'file:') return '[REDACTED_PATH]';
    let cleanPath = redactForGitHubIssue(u.pathname);
    try {
      const decoded = decodeURIComponent(u.pathname);
      if (decoded !== u.pathname) {
        const redactedDecoded = redactForGitHubIssue(decoded);
        if (redactedDecoded !== decoded) cleanPath = redactedDecoded;
      }
    } catch { /* keep raw redacted pathname on malformed percent-escape */ }
    const cleanParams = new URLSearchParams();
    for (const [k, v] of u.searchParams.entries()) {
      if (GH_SECRET_QUERY_KEY_RE.test(k)) continue;
      cleanParams.append(k, redactForGitHubIssue(v));
    }
    const qs = cleanParams.toString();
    return qs ? `${cleanPath}?${qs}` : cleanPath;
  } catch {
    return redactForGitHubIssue(trimmed);
  }
}

function truncateCodePoints(raw: string, maxChars: number): { readonly text: string; readonly truncated: boolean } {
  const cps = Array.from(toWellFormedUtf16(raw));
  if (cps.length <= maxChars) return { text: cps.join(''), truncated: false };
  if (maxChars <= 1) return { text: maxChars === 1 ? '\u2026' : '', truncated: true };
  return { text: `${cps.slice(0, maxChars - 1).join('').trimEnd()}\u2026`, truncated: true };
}

function fitCodePointPrefix(raw: string, fits: (prefix: string) => boolean): string {
  const cps = Array.from(toWellFormedUtf16(raw));
  let lo = 0;
  let hi = cps.length;
  while (lo < hi) {
    const mid = (lo + hi + 1) >> 1;
    if (fits(cps.slice(0, mid).join(''))) lo = mid;
    else hi = mid - 1;
  }
  return cps.slice(0, lo).join('').trimEnd();
}

function formatInlineCode(raw: string, maxChars = 128): string {
  const clean = redactForGitHubIssue(raw).replace(/[\x60\r\n]+/g, ' ').trim();
  if (!clean) return '';
  return truncateCodePoints(clean, maxChars).text;
}

function encodeGitHubIssueUrl(repo: string, title: string, body: string): string {
  return (
    `https://github.com/${repo}/issues/new` +
    `?title=${encodeURIComponent(title)}` +
    `&body=${encodeURIComponent(body)}` +
    `&labels=${encodeURIComponent(GITHUB_FEEDBACK_LABEL)}`
  );
}

/**
 * Builds a structured, secret-redacted, length-bounded (`<= MAX_GITHUB_ISSUE_URL_LEN`) pre-filled
 * GitHub `issues/new` URL without splitting UTF-16 surrogate pairs or percent-escapes.
 */
export function buildGitHubFeedbackIssue(input: GitHubFeedbackIssueInput): GitHubFeedbackIssue {
  const repo = normalizeFeedbackGitHubRepo(input.repo) ?? DEFAULT_FEEDBACK_GITHUB_REPO;
  const rawTitle = redactForGitHubIssue(input.title).replace(/\s+/g, ' ').trim();
  const titleRes = truncateCodePoints(rawTitle, MAX_GITHUB_ISSUE_TITLE_CHARS);
  let title = titleRes.text;
  let truncated = titleRes.truncated;

  const details = redactForGitHubIssue(input.body).trim();
  const footerParts: string[] = [];
  const imageCount = Math.max(0, Math.floor(input.imageCount ?? 0));
  if (imageCount > 0) {
    const extra = imageCount > 1
      ? ` _(${imageCount} images attached; attach any additional images manually.)_`
      : '';
    footerParts.push(
      `### Screenshot\n_Paste the copied screenshot here (Cmd/Ctrl+V), or attach the downloaded PNG._${extra}`,
    );
  }
  if (input.context !== null) {
    const ctx = input.context;
    const envLines: string[] = [];
    const ver = formatInlineCode(ctx.ui_version, 96);
    if (ver) envLines.push(`- **Impromptu version:** \`${ver}\``);
    const view = formatInlineCode(ctx.view, 64);
    if (view) envLines.push(`- **View:** \`${view}\``);
    const urlPath = formatInlineCode(sanitizeGitHubFeedbackUrl(ctx.url), MAX_GH_ENV_URL_CHARS);
    if (urlPath) envLines.push(`- **URL path:** \`${urlPath}\``);
    const vpW = Number.isFinite(ctx.viewport.width) ? Math.max(0, Math.round(ctx.viewport.width)) : 0;
    const vpH = Number.isFinite(ctx.viewport.height) ? Math.max(0, Math.round(ctx.viewport.height)) : 0;
    const vpMode = formatInlineCode(ctx.viewport.mode, 24);
    const vpDpr = Number.isFinite(ctx.viewport.dpr) && ctx.viewport.dpr > 0 ? `${ctx.viewport.dpr}x` : '';
    const vpMeta = [vpMode, vpDpr].filter(Boolean).join(', ');
    const vpSuffix = vpMeta ? ` (${vpMeta})` : '';
    envLines.push(`- **Viewport:** \`${vpW}x${vpH}\`${vpSuffix}`);
    const themeId = formatInlineCode(ctx.theme.id, 48);
    const themeScheme = formatInlineCode(ctx.theme.scheme, 16);
    if (themeId) {
      const schemeSuffix = themeScheme ? ` (\`${themeScheme}\`)` : '';
      envLines.push(`- **Theme:** \`${themeId}\`${schemeSuffix}`);
    }
    footerParts.push(`### Environment\n${envLines.join('\n')}`);
  }

  const footer = footerParts.join('\n\n');
  const joinBody = (head: string): string => [head, footer].filter(Boolean).join('\n\n');
  let body = joinBody(details);
  let url = encodeGitHubIssueUrl(repo, title, body);

  if (url.length > MAX_GITHUB_ISSUE_URL_LEN) {
    truncated = true;
    const withNote = (prefix: string): string =>
      joinBody(prefix ? `${prefix}\u2026\n\n${GH_TRUNC_NOTE}` : GH_TRUNC_NOTE);
    if (encodeGitHubIssueUrl(repo, title, withNote('')).length <= MAX_GITHUB_ISSUE_URL_LEN) {
      const fitted = fitCodePointPrefix(
        details,
        (prefix) => encodeGitHubIssueUrl(repo, title, withNote(prefix.trimEnd())).length <= MAX_GITHUB_ISSUE_URL_LEN,
      );
      body = withNote(fitted);
    } else {
      const baseBody = withNote('');
      if (encodeGitHubIssueUrl(repo, title, '\u2026').length <= MAX_GITHUB_ISSUE_URL_LEN) {
        const fittedBody = fitCodePointPrefix(
          baseBody,
          (prefix) => encodeGitHubIssueUrl(repo, title, `${prefix.trimEnd()}\u2026`).length <= MAX_GITHUB_ISSUE_URL_LEN,
        );
        body = `${fittedBody}\u2026`;
      } else {
        body = '';
        const fittedTitle = fitCodePointPrefix(
          title,
          (prefix) => encodeGitHubIssueUrl(repo, `${prefix.trimEnd()}\u2026`, '').length <= MAX_GITHUB_ISSUE_URL_LEN,
        );
        title = `${fittedTitle}\u2026`;
      }
    }
    url = encodeGitHubIssueUrl(repo, title, body);
  }

  return Object.freeze({ repo, title, body, url, truncated });
}

export interface PngClipboardDeps {
  readonly clipboard?: { readonly write?: (items: ClipboardItem[]) => Promise<void> } | null | undefined;
  readonly ClipboardItemCtor?: (new (items: Record<string, Blob | PromiseLike<Blob>>) => ClipboardItem) | undefined;
}

/**
 * Attempts to write a PNG `Blob` (or deferred `Promise<Blob>` to preserve transient user
 * activation while flattening annotations) to the clipboard. Never throws or resolves `true`
 * for non-PNG blobs or rejected promises.
 */
export async function copyPngToClipboard(
  source: Blob | Promise<Blob>,
  deps?: PngClipboardDeps,
): Promise<boolean> {
  const isBlob = source instanceof Blob;
  if (!isBlob) source.catch(() => undefined);
  const clip = deps && 'clipboard' in deps ? deps.clipboard : globalThis.navigator?.clipboard;
  const ItemCtor = deps && 'ClipboardItemCtor' in deps
    ? deps.ClipboardItemCtor
    : (globalThis as { ClipboardItem?: PngClipboardDeps['ClipboardItemCtor'] }).ClipboardItem;
  if (typeof clip?.write !== 'function' || typeof ItemCtor !== 'function') return false;
  if (isBlob) {
    if (source.type !== 'image/png') return false;
    try {
      await clip.write([new ItemCtor({ 'image/png': source })]);
      return true;
    } catch {
      return false;
    }
  }
  const pngPromise = source.then((blob) => {
    if (blob.type !== 'image/png') throw new Error('Clipboard copy requires image/png');
    return blob;
  });
  pngPromise.catch(() => undefined);
  let item: ClipboardItem | null = null;
  try {
    item = new ItemCtor({ 'image/png': pngPromise });
  } catch {
    item = null;
  }
  try {
    if (item !== null) {
      await Promise.all([clip.write([item]), pngPromise]);
      return true;
    }
    const blob = await pngPromise;
    await clip.write([new ItemCtor({ 'image/png': blob })]);
    return true;
  } catch {
    return false;
  }
}

function sanitizeDownloadFilename(raw: string, mime: string): string {
  const ext = mime === 'image/jpeg' ? 'jpg' : mime === 'image/webp' ? 'webp' : mime === 'image/gif' ? 'gif' : 'png';
  const base = (raw.split(/[/\\]/).pop() ?? '')
    .replace(/\.[^.]+$/, '')
    .replace(/[^A-Za-z0-9_-]+/g, '-')
    .replace(/^-+|-+$/g, '')
    .slice(0, 48);
  return `${base || 'impromptu-feedback'}.${ext}`;
}

function isPasswordImpInput(el: Element): boolean {
  if (el.tagName.toUpperCase() !== 'IMP-INPUT') return false;
  if ((el.getAttribute('type') ?? '').toLowerCase() === 'password') return true;
  return 'type' in el && (el as { type?: unknown }).type === 'password';
}

function isDirectSecretElement(el: Element): boolean {
  if (el.matches(SECRET_REGION_SELECTOR)) return true;
  if (isPasswordImpInput(el)) return true;
  if (el instanceof HTMLInputElement) {
    if (el.type.toLowerCase() === 'password') return true;
    const ac = el.getAttribute('autocomplete');
    if (ac && SECRET_AUTOCOMPLETE_RE.test(ac)) return true;
  }
  return false;
}

export function isSecretElement(el: Element): boolean {
  if (isDirectSecretElement(el)) return true;
  if (el.closest(SECRET_REGION_SELECTOR) !== null) return true;
  const hostInput = el.closest('imp-input');
  return Boolean(hostInput && isPasswordImpInput(hostInput));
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

function canvasToBlob(canvas: HTMLCanvasElement, type = 'image/png', quality?: number): Promise<Blob | null> {
  return new Promise((resolve) => {
    try {
      canvas.toBlob((blob) => resolve(blob), type, quality);
    } catch {
      resolve(null);
    }
  });
}

function readCssColorAlpha(color: string): number {
  const c = color.trim().toLowerCase();
  if (!c || c === 'transparent') return 0;
  const match =
    /\/\s*([0-9]*\.?[0-9]+)(%?)\s*\)$/.exec(c) ??
    /^(?:rgba|hsla)\([^,]+,[^,]+,[^,]+,\s*([0-9]*\.?[0-9]+)(%?)\s*\)$/.exec(c);
  if (!match) return 1;
  const raw = Number.parseFloat(match[1] ?? '');
  if (!Number.isFinite(raw)) return 1;
  return Math.max(0, Math.min(1, match[2] === '%' ? raw / 100 : raw));
}

function isTransparentColor(c: string): boolean {
  return readCssColorAlpha(c) <= 0;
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
  const rewritten = rewriteViewportUnits(masked, vpW, vpH)
    .replace(/:popover-open\b/g, '[data-imp-capture-popover-open="1"]')
    .replace(/:modal\b/g, '[data-imp-capture-modal="1"]');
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

const KEEP_SELECTOR_RE =
  /&|:(?:scope|host|root|defined|placeholder-shown|autofill|valid|invalid|checked|indeterminate|default|open|dir\(|lang\(|target|user-|in-range|out-of-range|read-only|read-write|required|optional|enabled|disabled|empty)/i;
const STRIP_PSEUDO_EL_RE =
  /::(?:before|after|marker|placeholder|backdrop|selection|file-selector-button|-webkit-[a-z-]+)\b/gi;

function selectorMayMatch(matchRoot: Document | null, sel: string): boolean {
  if (!matchRoot || !sel || KEEP_SELECTOR_RE.test(sel)) return true;
  const normalized = sel
    .replace(/:popover-open\b/g, '[data-imp-capture-popover-open="1"]')
    .replace(/:modal\b/g, '[data-imp-capture-modal="1"]')
    .replace(STRIP_PSEUDO_EL_RE, '');
  if (normalized.includes('::')) return true;
  try {
    return matchRoot.querySelector(normalized) !== null;
  } catch {
    return true;
  }
}

function serializeCssRuleList(
  rules: CSSRuleList,
  matchMedia: (query: string) => boolean,
  vpW: number,
  vpH: number,
  matchRoot: Document | null,
  out: string[],
): void {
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
      if (matchMedia(rule.conditionText)) {
        serializeCssRuleList(rule.cssRules, matchMedia, vpW, vpH, matchRoot, out);
      }
      continue;
    }
    if (ctor === 'CSSScopeRule' && isScopeRule(rule)) {
      if (rule.start && !selectorMayMatch(matchRoot, rule.start)) continue;
      const inner: string[] = [];
      serializeCssRuleList(rule.cssRules, matchMedia, vpW, vpH, matchRoot, inner);
      if (inner.length > 0) {
        const start = rule.start ? ` (${rule.start})` : '';
        const end = rule.end ? ` to (${rule.end})` : '';
        out.push(`@scope${start}${end} {\n${inner.join('\n')}\n}`);
      }
      continue;
    }
    if (ctor === 'CSSLayerBlockRule' && isLayerBlockRule(rule)) {
      const inner: string[] = [];
      serializeCssRuleList(rule.cssRules, matchMedia, vpW, vpH, matchRoot, inner);
      if (inner.length > 0) {
        const header = rule.name ? `@layer ${rule.name}` : '@layer';
        out.push(`${header} {\n${inner.join('\n')}\n}`);
      }
      continue;
    }
    if ((ctor === 'CSSSupportsRule' || ctor === 'CSSContainerRule') && isGroupingConditionRule(rule)) {
      const inner: string[] = [];
      serializeCssRuleList(rule.cssRules, matchMedia, vpW, vpH, matchRoot, inner);
      if (inner.length > 0) {
        const at = ctor === 'CSSSupportsRule' ? '@supports' : '@container';
        out.push(`${at} ${rule.conditionText} {\n${inner.join('\n')}\n}`);
      }
      continue;
    }
    if (rule instanceof CSSStyleRule) {
      if (rule.selectorText.trim() === ':not(:defined)') continue;
      const nested = (rule as CSSStyleRule & { readonly cssRules?: CSSRuleList }).cssRules;
      if ((!nested || nested.length === 0) && !selectorMayMatch(matchRoot, rule.selectorText)) continue;
    }
    const { cssText: ruleCss } = rule;
    out.push(sanitizeCaptureCssLeaf(ruleCss, vpW, vpH));
  }
}

function collectInlinedStyles(
  doc: Document,
  win: Window,
  vpW: number,
  vpH: number,
  matchRoot: Document | null,
): string {
  const chunks: string[] = [];
  const mediaCache = new Map<string, boolean>();
  const matchMedia = (query: string): boolean => {
    let cached = mediaCache.get(query);
    if (cached === undefined) {
      try {
        cached = win.matchMedia(query).matches;
      } catch {
        cached = false;
      }
      mediaCache.set(query, cached);
    }
    return cached;
  };
  const appendSheet = (sheet: CSSStyleSheet): void => {
    if (sheet.disabled) return;
    if (sheet.media.length > 0 && !matchMedia(sheet.media.mediaText)) return;
    let rules: CSSRuleList;
    try {
      rules = sheet.cssRules;
    } catch {
      return;
    }
    serializeCssRuleList(rules, matchMedia, vpW, vpH, matchRoot, chunks);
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
    'html[data-imp-capture="1"] [data-imp-capture-scope-shell="1"]::before, html[data-imp-capture="1"] [data-imp-capture-scope-shell="1"]::after { content: none; display: none; }',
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
  const tag = el.tagName.toUpperCase();
  if (STRIP_CAPTURE_TAGS.has(tag)) return true;
  if (tag === 'IMP-TOOLTIP' && !el.hasAttribute('open')) return true;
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

interface CaptureClipRect {
  readonly left: number;
  readonly top: number;
  readonly right: number;
  readonly bottom: number;
}

const CLIPPING_OVERFLOW_RE = /^(?:hidden|clip|auto|scroll)$/;
const PAINT_CONTAIN_RE = /\b(?:paint|strict|content)\b/;
const FIXED_CONTAIN_RE = /\b(?:layout|paint|strict|content)\b/;
const FIXED_WILL_CHANGE_RE = /\b(?:transform|perspective|filter|backdrop-filter|translate|rotate|scale|contain)\b/;
const MAX_INLINE_DATA_URL_PASSTHROUGH = 65_536;
const WEBP_SNAPSHOT_MIN_PIXELS = 8_192;
const WEBP_SNAPSHOT_QUALITY = 0.85;
const MAX_FALLBACK_TEXT_CHARS = 2_000;

function parseCssPx(raw: string | undefined): number {
  const n = Number.parseFloat(raw || '0');
  return Number.isFinite(n) && n > 0 ? n : 0;
}

function isNonNone(raw: string | undefined): boolean {
  return Boolean(raw && raw !== 'none');
}

function readCaptureViewport(doc: Document, win: Window): { vpW: number; vpH: number; scale: number } {
  const vpW = Math.max(1, Math.round(win.innerWidth || doc.documentElement.clientWidth || 1));
  const vpH = Math.max(1, Math.round(win.innerHeight || doc.documentElement.clientHeight || 1));
  const dpr = Math.min(Math.max(win.devicePixelRatio || 1, 1), 2);
  const scale = Math.min(dpr, MAX_CAPTURE_EDGE_PX / Math.max(vpW, vpH));
  return { vpW, vpH, scale };
}

function isFixedContainingBlock(cs: CSSStyleDeclaration): boolean {
  return (
    isNonNone(cs.transform) ||
    isNonNone(cs.translate) ||
    isNonNone(cs.rotate) ||
    isNonNone(cs.scale) ||
    isNonNone(cs.perspective) ||
    isNonNone(cs.filter) ||
    isNonNone(cs.backdropFilter) ||
    FIXED_CONTAIN_RE.test(cs.contain || '') ||
    FIXED_WILL_CHANGE_RE.test(cs.willChange || '') ||
    (Boolean(cs.containerType) && cs.containerType !== 'normal')
  );
}

function isOpenTopLayerElement(el: Element): boolean {
  if (el instanceof HTMLDialogElement && el.open) return true;
  return el.hasAttribute('popover') && matchesSelectorSafe(el, ':popover-open');
}

function intersectClipRect(a: CaptureClipRect, b: CaptureClipRect): CaptureClipRect | null {
  const left = Math.max(a.left, b.left);
  const top = Math.max(a.top, b.top);
  const right = Math.min(a.right, b.right);
  const bottom = Math.min(a.bottom, b.bottom);
  return right > left && bottom > top ? { left, top, right, bottom } : null;
}

function narrowOverflowClip(
  clip: CaptureClipRect,
  raw: DOMRectReadOnly,
  cs: CSSStyleDeclaration,
): CaptureClipRect | null {
  if (cs.display === 'contents') return clip;
  const paintContained = PAINT_CONTAIN_RE.test(cs.contain || '');
  const clipX = paintContained || CLIPPING_OVERFLOW_RE.test(cs.overflowX || '');
  const clipY = paintContained || CLIPPING_OVERFLOW_RE.test(cs.overflowY || '');
  if (!clipX && !clipY) return clip;
  const left = clipX ? Math.max(clip.left, raw.left + parseCssPx(cs.borderLeftWidth)) : clip.left;
  const right = clipX ? Math.min(clip.right, raw.right - parseCssPx(cs.borderRightWidth)) : clip.right;
  const top = clipY ? Math.max(clip.top, raw.top + parseCssPx(cs.borderTopWidth)) : clip.top;
  const bottom = clipY ? Math.min(clip.bottom, raw.bottom - parseCssPx(cs.borderBottomWidth)) : clip.bottom;
  return right > left && bottom > top ? { left, top, right, bottom } : null;
}

function isMediaVisibleInViewport(
  doc: Document,
  win: Window,
  el: Element,
  rect: DOMRectReadOnly,
  vpW: number,
  vpH: number,
): boolean {
  let clip: CaptureClipRect | null = { left: 0, top: 0, right: vpW, bottom: vpH };
  if (!intersectClipRect(rect, clip)) return false;
  if (isOpenTopLayerElement(el)) return true;
  let curPos = win.getComputedStyle(el).position;
  for (let anc = el.parentElement; anc; anc = anc.parentElement) {
    if (anc === doc.documentElement || anc === doc.body) break;
    const acs = win.getComputedStyle(anc);
    if (Number.parseFloat(acs.opacity || '1') <= 0) return false;
    if (acs.display !== 'contents') {
      const isFixedCb = isFixedContainingBlock(acs);
      const isAbsCb = isFixedCb || acs.position !== 'static';
      const applies = curPos === 'fixed' ? isFixedCb : curPos === 'absolute' ? isAbsCb : true;
      if (applies) {
        clip = narrowOverflowClip(clip, anc.getBoundingClientRect(), acs);
        if (!clip || !intersectClipRect(rect, clip)) return false;
        curPos = acs.position;
      }
    }
    if (isOpenTopLayerElement(anc)) break;
  }
  return true;
}

function makeMediaSpacer(doc: Document, win: Window, live: Element, rect: DOMRectReadOnly): HTMLDivElement | null {
  const cs = win.getComputedStyle(live);
  if (cs.position === 'absolute' || cs.position === 'fixed') return null;
  const spacer = doc.createElement('div');
  spacer.setAttribute('aria-hidden', 'true');
  spacer.style.display = cs.display === 'inline' ? 'inline-block' : cs.display;
  spacer.style.boxSizing = 'border-box';
  spacer.style.inlineSize = `${Number(rect.width.toFixed(2))}px`;
  spacer.style.blockSize = `${Number(rect.height.toFixed(2))}px`;
  spacer.style.flexShrink = '0';
  spacer.style.marginBlockStart = cs.marginBlockStart;
  spacer.style.marginBlockEnd = cs.marginBlockEnd;
  spacer.style.marginInlineStart = cs.marginInlineStart;
  spacer.style.marginInlineEnd = cs.marginInlineEnd;
  if (cs.display === 'inline' || cs.display === 'inline-block') {
    spacer.style.verticalAlign = cs.verticalAlign;
  }
  spacer.style.visibility = 'hidden';
  return spacer;
}

function cullInvisibleMedia(
  doc: Document,
  cloneDoc: Document,
  win: Window,
  live: Element,
  rect: DOMRectReadOnly,
  vpW: number,
  vpH: number,
): { readonly culled: true; readonly node: Element | null } | { readonly culled: false } {
  if (rect.width <= 0 || rect.height <= 0) {
    return { culled: true, node: null };
  }
  if (!isMediaVisibleInViewport(doc, win, live, rect, vpW, vpH)) {
    return { culled: true, node: makeMediaSpacer(cloneDoc, win, live, rect) };
  }
  return { culled: false };
}

/** Computes aspect-ratio-preserving pixel dimensions for snapshotting a visible `<img>` during capture. */
export function computeCaptureImageSize(
  naturalWidth: number,
  naturalHeight: number,
  renderedWidth: number,
  renderedHeight: number,
  scale: number,
  objectFit: string,
): { readonly width: number; readonly height: number } | null {
  if (
    !Number.isFinite(naturalWidth) || naturalWidth <= 0 ||
    !Number.isFinite(naturalHeight) || naturalHeight <= 0 ||
    !Number.isFinite(renderedWidth) || renderedWidth <= 0 ||
    !Number.isFinite(renderedHeight) || renderedHeight <= 0
  ) {
    return null;
  }
  const s = Number.isFinite(scale) && scale > 0 ? scale : 1;
  const maxRatio = Math.min(1, MAX_CAPTURE_EDGE_PX / Math.max(naturalWidth, naturalHeight));
  let desiredRatio: number;
  if (objectFit === 'none') {
    desiredRatio = 1;
  } else {
    const rx = (renderedWidth * s) / naturalWidth;
    const ry = (renderedHeight * s) / naturalHeight;
    desiredRatio = objectFit === 'contain' || objectFit === 'scale-down'
      ? Math.min(rx, ry)
      : Math.max(rx, ry);
  }
  const ratio = Math.min(maxRatio, desiredRatio);
  return {
    width: Math.min(MAX_CAPTURE_EDGE_PX, Math.max(1, Math.round(naturalWidth * ratio))),
    height: Math.min(MAX_CAPTURE_EDGE_PX, Math.max(1, Math.round(naturalHeight * ratio))),
  };
}

interface PendingCaptureMedia {
  readonly target: HTMLImageElement;
  readonly scratch: HTMLCanvasElement | null;
  readonly source: HTMLImageElement | null;
  readonly width: number;
  readonly height: number;
  readonly rectW: number;
  readonly rectH: number;
  readonly preferWebp: boolean;
  readonly fallbackLabel: string | null;
}

interface CaptureCloneCtx {
  readonly doc: Document;
  readonly cloneDoc: Document;
  readonly win: Window;
  readonly vpW: number;
  readonly vpH: number;
  readonly scale: number;
  readonly animatedEls: ReadonlySet<Element>;
  readonly liveByCopy: WeakMap<Element, Element>;
  readonly topLayer: CaptureTopLayerEntry[];
  readonly pendingMedia: PendingCaptureMedia[];
}

function makeFramePlaceholderBox(cloneDoc: Document, width: number, height: number, rawLabel: string): HTMLDivElement {
  const box = cloneDoc.createElement('div');
  box.setAttribute('data-imp-capture-frame', '1');
  if (width > 0) box.style.inlineSize = `${Math.round(width)}px`;
  if (height > 0) box.style.blockSize = `${Math.round(height)}px`;
  box.textContent = scrubSecrets(rawLabel.trim().slice(0, 64));
  return box;
}

function makeFramePlaceholder(cloneDoc: Document, live: Element, fallbackLabel: string): HTMLDivElement {
  const rect = live.getBoundingClientRect();
  const raw = live.getAttribute('title') || live.getAttribute('aria-label') || fallbackLabel;
  return makeFramePlaceholderBox(cloneDoc, rect.width, rect.height, raw);
}

function sanitizeInlineStyle(copy: Element): void {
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
}

function collectAnimatedElements(doc: Document): Set<Element> {
  const out = new Set<Element>();
  if (typeof doc.getAnimations !== 'function') return out;
  for (const a of doc.getAnimations()) {
    const ps = a.playState;
    if (ps !== 'running' && ps !== 'paused' && ps !== 'finished') continue;
    const target = (a.effect as { readonly target?: Element | null } | null)?.target;
    if (target) out.add(target);
  }
  return out;
}

function cloneCaptureElement(ctx: CaptureCloneCtx, live: Element): Element | null {
  if (shouldStripCaptureElement(live)) return null;
  const { doc, cloneDoc, win, vpW, vpH, scale } = ctx;
  const copy = cloneDoc.importNode(live, false);
  // Top-down walk stops at every secret root, so checking the element itself covers its subtree.
  if (isDirectSecretElement(live)) {
    wipeRedactedClone(win, live, copy);
    return copy;
  }
  const tag = live.tagName.toUpperCase();
  if (tag === 'HEAD') return copy;
  sanitizeInlineStyle(copy);

  // Keep an empty shallow shell for `display: none` HTML subtrees so sibling/`nth-child` selectors
  // still match without cloning, scrubbing, or serializing hidden panes (SVG `<defs>` stay intact).
  if (
    live instanceof HTMLElement &&
    copy instanceof HTMLElement &&
    tag !== 'HTML' &&
    tag !== 'BODY' &&
    live.getClientRects().length === 0 &&
    win.getComputedStyle(live).display === 'none'
  ) {
    copy.removeAttribute('src');
    copy.removeAttribute('srcset');
    copy.removeAttribute('value');
    copy.style.display = 'none';
    return copy;
  }

  if (live.matches(FRAME_REGION_SELECTOR)) {
    if (!isNodeRendered(live)) return null;
    return makeFramePlaceholder(cloneDoc, live, 'Sandboxed frame');
  }
  if (live instanceof HTMLCanvasElement) {
    if (!isNodeRendered(live)) return null;
    const rect = live.getBoundingClientRect();
    const cull = cullInvisibleMedia(doc, cloneDoc, win, live, rect, vpW, vpH);
    if (cull.culled) return cull.node;
    const label = live.getAttribute('title') || live.getAttribute('aria-label') || 'Canvas';
    if (live.width > 0 && live.height > 0) {
      try {
        const w = Math.max(1, Math.min(live.width, Math.ceil(rect.width * scale), MAX_CAPTURE_EDGE_PX));
        const h = Math.max(1, Math.min(live.height, Math.ceil(rect.height * scale), MAX_CAPTURE_EDGE_PX));
        const scratch = doc.createElement('canvas');
        scratch.width = w;
        scratch.height = h;
        const sctx = scratch.getContext('2d');
        if (sctx) {
          sctx.drawImage(live, 0, 0, w, h);
          const img = cloneDoc.createElement('img');
          img.alt = '';
          img.style.display = 'block';
          img.style.inlineSize = `${Math.round(rect.width)}px`;
          img.style.blockSize = `${Math.round(rect.height)}px`;
          ctx.pendingMedia.push({
            target: img,
            scratch,
            source: null,
            width: w,
            height: h,
            rectW: rect.width,
            rectH: rect.height,
            preferWebp: false,
            fallbackLabel: label,
          });
          return img;
        }
      } catch {
        // Unreadable canvas — fall back to a clean placeholder so capture remains untainted.
      }
    }
    return makeFramePlaceholderBox(cloneDoc, rect.width, rect.height, label);
  }
  if (live instanceof HTMLImageElement && copy instanceof HTMLImageElement) {
    if (!isNodeRendered(live)) return null;
    const rect = live.getBoundingClientRect();
    const cull = cullInvisibleMedia(doc, cloneDoc, win, live, rect, vpW, vpH);
    if (cull.culled) return cull.node;
    copy.removeAttribute('srcset');
    copy.removeAttribute('loading');
    copy.removeAttribute('decoding');
    const src = live.currentSrc || live.getAttribute('src') || '';
    if (
      src.startsWith('data:image/') &&
      (src.length <= MAX_INLINE_DATA_URL_PASSTHROUGH || /^data:image\/svg\+xml/i.test(src))
    ) {
      copy.setAttribute('src', src);
      return copy;
    }
    const altLabel = live.alt.trim().length > 0
      ? (live.getAttribute('title') || live.getAttribute('aria-label') || live.alt)
      : null;
    if (live.complete && live.naturalWidth > 0 && live.naturalHeight > 0) {
      const size = computeCaptureImageSize(
        live.naturalWidth,
        live.naturalHeight,
        rect.width,
        rect.height,
        scale,
        win.getComputedStyle(live).objectFit,
      );
      if (size) {
        copy.removeAttribute('src');
        ctx.pendingMedia.push({
          target: copy,
          scratch: null,
          source: live,
          width: size.width,
          height: size.height,
          rectW: rect.width,
          rectH: rect.height,
          preferWebp: true,
          fallbackLabel: altLabel,
        });
        return copy;
      }
    }
    return altLabel ? makeFramePlaceholderBox(cloneDoc, rect.width, rect.height, altLabel) : null;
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
    for (let i = 0; i < live.options.length; i++) {
      const liveOpt = live.options[i];
      if (!liveOpt) continue;
      const opt = cloneDoc.importNode(liveOpt, false);
      if (i === idx) opt.setAttribute('selected', '');
      else opt.removeAttribute('selected');
      const txt = liveOpt.textContent ?? '';
      if (txt) opt.textContent = scrubSecrets(txt);
      copy.appendChild(opt);
    }
    return copy;
  }

  // Copy text nodes verbatim now; `scrubCloneTextNodes()` scrubs every node after the modal paints
  // and strictly before `XMLSerializer` runs.
  const finalPairs: (readonly [Element, Element])[] = [];
  for (let node = live.firstChild; node; node = node.nextSibling) {
    if (node.nodeType === 3) {
      const raw = node.nodeValue ?? '';
      if (raw) copy.appendChild(cloneDoc.createTextNode(raw));
    } else if (node.nodeType === 1) {
      const liveKid = node as Element;
      const kept = cloneCaptureElement(ctx, liveKid);
      if (kept) {
        copy.appendChild(kept);
        if (live === doc.body) ctx.liveByCopy.set(kept, liveKid);
        finalPairs.push([liveKid, kept] as const);
      }
    }
  }

  // Bake active WAAPI compositor transforms/opacity (e.g. mid-spring <imp-drawer>/<imp-sheet>
  // and their scrims, whose inline CSS variables stay at the start offset until settle).
  if (ctx.animatedEls.has(live) && live instanceof HTMLElement && copy instanceof HTMLElement) {
    const cs = win.getComputedStyle(live);
    copy.style.transform = cs.transform;
    if (cs.translate && cs.translate !== 'none') copy.style.translate = cs.translate;
    copy.style.opacity = cs.opacity;
  }

  // Preserve scrolled container positions (including RTL negative `scrollLeft`).
  if (
    finalPairs.length > 0 &&
    live !== doc.documentElement &&
    live instanceof HTMLElement &&
    copy instanceof HTMLElement &&
    (live.scrollTop !== 0 || live.scrollLeft !== 0)
  ) {
    const sx = -live.scrollLeft;
    const sy = -live.scrollTop;
    copy.style.overflow = 'hidden';
    // SVG foreignObject lays out with classic scrollbars; avoid reserving a gutter that
    // overlay-scrollbar viewports (e.g. mobile) did not have, which reflows scrolled content.
    const scCs = win.getComputedStyle(live);
    if (scCs.scrollbarGutter && scCs.scrollbarGutter !== 'auto') {
      const borderX = parseCssPx(scCs.borderLeftWidth) + parseCssPx(scCs.borderRightWidth);
      if (live.offsetWidth - live.clientWidth - borderX <= 1) {
        copy.style.scrollbarGutter = 'auto';
      }
    }
    for (const [liveKid, outKid] of finalPairs) {
      if (outKid.parentElement !== copy || !(outKid instanceof HTMLElement)) continue;
      if (outKid.hasAttribute('data-imp-capture-toplayer')) continue;
      const pos = win.getComputedStyle(liveKid).position;
      if (pos === 'fixed' || pos === 'sticky') continue;
      const prev = outKid.style.transform;
      outKid.style.transform = prev && prev !== 'none' ? `translate(${sx}px, ${sy}px) ${prev}` : `translate(${sx}px, ${sy}px)`;
    }
  }

  // Record open top-layer dialogs/popovers so they can be hoisted out of clipped/transformed
  // ancestors and rendered without relying on live `:popover-open` / `:modal` inside foreignObject.
  if (live instanceof HTMLElement && copy instanceof HTMLElement) {
    const isOpenDialog = live instanceof HTMLDialogElement && live.open;
    const isOpenPopover = live.hasAttribute('popover') && matchesSelectorSafe(live, ':popover-open');
    if ((isOpenDialog || isOpenPopover) && isNodeRendered(live)) {
      const isModal = isOpenDialog && matchesSelectorSafe(live, ':modal');
      copy.setAttribute('data-imp-capture-toplayer', '1');
      if (isOpenPopover) copy.setAttribute('data-imp-capture-popover-open', '1');
      if (isModal) copy.setAttribute('data-imp-capture-modal', '1');
      ctx.topLayer.push({
        live,
        copy,
        modal: isModal,
        seq: ctx.topLayer.length,
      });
    }
  }
  return copy;
}

function scrubCloneTextNodes(cloneDoc: Document, root: Element): void {
  // Scrub raw token/credential/URL-password literals in every text node unconditionally
  // so capture scrubbing never drifts from `scrubSecrets()`.
  const walker = cloneDoc.createTreeWalker(root, NodeFilter.SHOW_TEXT);
  for (let node = walker.nextNode(); node; node = walker.nextNode()) {
    const raw = node.nodeValue ?? '';
    if (raw) {
      const clean = scrubSecrets(raw);
      if (clean !== raw) node.nodeValue = clean;
    }
  }
}

async function resolvePendingMedia(
  doc: Document,
  cloneDoc: Document,
  items: readonly PendingCaptureMedia[],
  signal?: AbortSignal,
): Promise<void> {
  for (const item of items) {
    if (signal?.aborted) return;
    let canvas = item.scratch;
    if (!canvas && item.source && item.source.complete && item.source.naturalWidth > 0 && item.source.naturalHeight > 0) {
      try {
        const scratch = doc.createElement('canvas');
        scratch.width = item.width;
        scratch.height = item.height;
        const sctx = scratch.getContext('2d');
        if (sctx) {
          sctx.imageSmoothingEnabled = true;
          sctx.drawImage(item.source, 0, 0, item.width, item.height);
          canvas = scratch;
        }
      } catch {
        canvas = null;
      }
    }
    let dataUrl: string | null = null;
    if (canvas) {
      const useWebp = item.preferWebp && item.width * item.height > WEBP_SNAPSHOT_MIN_PIXELS;
      let blob = useWebp
        ? await canvasToBlob(canvas, 'image/webp', WEBP_SNAPSHOT_QUALITY)
        : await canvasToBlob(canvas);
      if (signal?.aborted) return;
      if (useWebp && (!blob || blob.size === 0 || (blob.type !== 'image/webp' && blob.type !== 'image/png'))) {
        blob = await canvasToBlob(canvas);
        if (signal?.aborted) return;
      }
      if (blob && blob.size > 0) {
        try {
          const url = await blobToDataUrl(blob);
          if (url.startsWith('data:image/png') || (useWebp && url.startsWith('data:image/webp'))) {
            dataUrl = url;
          }
        } catch {
          dataUrl = null;
        }
      }
    }
    if (dataUrl) {
      item.target.setAttribute('src', dataUrl);
    } else if (item.fallbackLabel) {
      const ph = makeFramePlaceholderBox(cloneDoc, item.rectW, item.rectH, item.fallbackLabel);
      if (item.target.style.transform) ph.style.transform = item.target.style.transform;
      item.target.replaceWith(ph);
    } else {
      item.target.remove();
    }
  }
}

const SKIP_SCOPE_SHELL_ATTRS = new Set(['id', 'style', 'popover', 'hidden', 'inert']);
const POPOVER_SURFACE_PROPS = [
  'background-color',
  'color',
  'border-block-start-width',
  'border-block-start-style',
  'border-block-start-color',
  'border-block-end-width',
  'border-block-end-style',
  'border-block-end-color',
  'border-inline-start-width',
  'border-inline-start-style',
  'border-inline-start-color',
  'border-inline-end-width',
  'border-inline-end-style',
  'border-inline-end-color',
  'border-radius',
  'padding-block-start',
  'padding-block-end',
  'padding-inline-start',
  'padding-inline-end',
  'box-shadow',
] as const;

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

  const cloneDoc = body.ownerDocument;
  const tlRoot = cloneDoc.createElement('div');
  tlRoot.setAttribute('data-imp-capture-toplayer-root', '1');

  ordered.forEach(({ live, copy, modal }, idx) => {
    const rect = live.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0) {
      copy.remove();
      return;
    }
    const cs = win.getComputedStyle(live);
    const wasPopover = live.hasAttribute('popover');
    // Only modal dialogs and open popovers render a Top-Layer `::backdrop` (non-modal `<dialog open>` does not).
    const bcs = modal || wasPopover ? win.getComputedStyle(live, '::backdrop') : null;
    const hasBackdropBg = bcs !== null && !isTransparentColor(bcs.backgroundColor);
    if (modal || hasBackdropBg) {
      const bg = hasBackdropBg ? bcs.backgroundColor : theme.colors['--imp-scrim'];
      const bd = cloneDoc.createElement('div');
      bd.setAttribute('data-imp-capture-backdrop', '1');
      bd.style.position = 'fixed';
      bd.style.inset = '0';
      bd.style.backgroundColor = bg;
      bd.style.opacity = bcs?.opacity || '1';
      bd.style.zIndex = String(10_000 + idx * 2);
      bd.style.pointerEvents = 'none';
      tlRoot.append(bd);
    }

    copy.removeAttribute('popover');
    copy.removeAttribute('hidden');
    if (wasPopover) {
      // Preserve UA/author `[popover]` surface styling after stripping `popover` for foreignObject.
      for (const prop of POPOVER_SURFACE_PROPS) {
        const val = cs.getPropertyValue(prop);
        if (val) copy.style.setProperty(prop, val);
      }
      if (!copy.style.overflow) {
        copy.style.overflowX = cs.overflowX;
        copy.style.overflowY = cs.overflowY;
      }
    }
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
    copy.style.translate = 'none';
    copy.style.scale = 'none';
    copy.style.rotate = 'none';
    copy.style.display = cs.display === 'none' ? 'block' : cs.display;
    copy.style.visibility = cs.visibility;
    copy.style.opacity = cs.opacity;
    copy.style.zIndex = String(10_001 + idx * 2);

    // Wrap in shallow `display: contents` shells of ancestor custom elements / `[dir]` / class /
    // `[data-widget]` hosts so `@scope` rules keep matching while escaping overflow/transform/contain.
    let wrapped: HTMLElement = copy;
    for (let p = live.parentElement; p && p !== doc.body && p !== doc.documentElement; p = p.parentElement) {
      if (!p.tagName.includes('-') && !p.hasAttribute('dir') && !p.hasAttribute('class') && !p.hasAttribute('data-widget')) continue;
      const shell = cloneDoc.createElement(p.tagName.toLowerCase());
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

interface ViewportCaptureSnapshot {
  readonly doc: Document;
  readonly win: Window;
  readonly vpW: number;
  readonly vpH: number;
  readonly scale: number;
  readonly outW: number;
  readonly outH: number;
  readonly theme: ResolvedTheme;
  readonly maskedRects: readonly FeedbackMaskRect[];
  readonly cloneDoc: Document | null;
  readonly clone: HTMLElement | null;
  readonly pendingMedia: readonly PendingCaptureMedia[];
}

function yieldToMain(signal?: AbortSignal): Promise<boolean> {
  if (signal?.aborted) return Promise.resolve(false);
  return new Promise((resolve) => {
    const onAbort = (): void => {
      clearTimeout(tid);
      resolve(false);
    };
    const tid = setTimeout(() => {
      signal?.removeEventListener('abort', onAbort);
      resolve(!signal?.aborted);
    }, 0);
    signal?.addEventListener('abort', onAbort, { once: true });
  });
}

function decodeSvgImage(dataUrl: string, timeoutMs: number, signal?: AbortSignal): Promise<HTMLImageElement | null> {
  if (signal?.aborted) return Promise.resolve(null);
  return new Promise((resolve) => {
    let settled = false;
    const img = new Image();
    const onAbort = (): void => {
      img.removeAttribute('src');
      finish(null);
    };
    const finish = (res: HTMLImageElement | null): void => {
      if (settled) return;
      settled = true;
      clearTimeout(tid);
      signal?.removeEventListener('abort', onAbort);
      resolve(res);
    };
    img.decoding = 'async';
    const tid = setTimeout(() => finish(null), timeoutMs);
    signal?.addEventListener('abort', onAbort, { once: true });
    img.onload = () => {
      if (settled) return;
      if (typeof img.decode === 'function') {
        img.decode().then(() => finish(img), () => finish(img));
      } else {
        finish(img);
      }
    };
    img.onerror = () => finish(null);
    img.src = dataUrl;
  });
}

/**
 * Lightweight, read-only pre-dialog snapshot of the visible Light DOM, secret mask rects,
 * scroll offsets, active WAAPI transforms, and open top-layer overlays into an inert document.
 * Heavy scrubbing, media encoding, CSSOM serialization, SVG decode, and PNG encode run later
 * in `rasterizeViewportSnapshot()` after the modal paints.
 */
function snapshotViewportForCapture(doc: Document): ViewportCaptureSnapshot | null {
  const win = doc.defaultView;
  if (!win) return null;
  try {
    const { vpW, vpH, scale } = readCaptureViewport(doc, win);
    const outW = Math.max(1, Math.round(vpW * scale));
    const outH = Math.max(1, Math.round(vpH * scale));
    const theme = getResolvedTheme();
    const maskedRects = collectSecretMaskRects(doc, vpW, vpH);
    const root = doc.documentElement;
    if (typeof XMLSerializer === 'undefined' || !root) {
      return { doc, win, vpW, vpH, scale, outW, outH, theme, maskedRects, cloneDoc: null, clone: null, pendingMedia: [] };
    }
    const cloneDoc = typeof doc.implementation?.createHTMLDocument === 'function'
      ? doc.implementation.createHTMLDocument('')
      : doc;
    const liveByCopy = new WeakMap<Element, Element>();
    const topLayer: CaptureTopLayerEntry[] = [];
    const pendingMedia: PendingCaptureMedia[] = [];
    const cloned = cloneCaptureElement(
      { doc, cloneDoc, win, vpW, vpH, scale, animatedEls: collectAnimatedElements(doc), liveByCopy, topLayer, pendingMedia },
      root,
    );
    if (!(cloned instanceof HTMLElement)) {
      return { doc, win, vpW, vpH, scale, outW, outH, theme, maskedRects, cloneDoc: null, clone: null, pendingMedia: [] };
    }
    cloned.setAttribute('data-imp-capture', '1');
    cloned.style.colorScheme = theme.scheme;
    if (cloneDoc !== doc && cloneDoc.documentElement) {
      cloneDoc.replaceChild(cloned, cloneDoc.documentElement);
    }

    const body = cloned.querySelector('body');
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
        ch.style.transform = prev && prev !== 'none' ? `${tr} ${prev}` : tr;
      }
    }
    if (body instanceof HTMLElement && topLayer.length > 0) {
      hoistCaptureTopLayer(doc, win, body, topLayer, theme);
    }
    return { doc, win, vpW, vpH, scale, outW, outH, theme, maskedRects, cloneDoc, clone: cloned, pendingMedia };
  } catch {
    return null;
  }
}

async function rasterizeSnapshotForeignObject(
  snap: ViewportCaptureSnapshot,
  signal?: AbortSignal,
): Promise<HTMLImageElement | null> {
  const { doc, win, vpW, vpH, outW, outH, theme, cloneDoc, clone, pendingMedia } = snap;
  if (typeof XMLSerializer === 'undefined' || !cloneDoc || !clone || signal?.aborted) return null;

  scrubCloneTextNodes(cloneDoc, clone);
  if (pendingMedia.length > 0) {
    await resolvePendingMedia(doc, cloneDoc, pendingMedia, signal);
    if (signal?.aborted) return null;
  }
  if (!(await yieldToMain(signal))) return null;

  let head = clone.querySelector('head');
  if (!head) {
    head = cloneDoc.createElement('head');
    clone.prepend(head);
  }
  const matchRoot = cloneDoc !== doc ? cloneDoc : null;
  const inlined = collectInlinedStyles(doc, win, vpW, vpH, matchRoot);
  // Detach `clone` from `cloneDoc` before appending `<style>` nodes: `createHTMLDocument('')`
  // inherits the parent document's strict nonced `style-src` CSP, so inserting `<style>` into a
  // connected node triggers blocked-inline CSP violations even though the tree is only serialized.
  if (cloneDoc !== doc && clone.parentNode === cloneDoc) {
    cloneDoc.removeChild(clone);
  }
  if (inlined) {
    const styleEl = cloneDoc.createElement('style');
    styleEl.textContent = inlined;
    head.append(styleEl);
  }
  const settleEl = cloneDoc.createElement('style');
  settleEl.textContent = buildCaptureSettleCss(vpW, vpH, theme);
  head.append(settleEl);

  const xhtml = new XMLSerializer().serializeToString(clone).replace(XML_FORBIDDEN_CHAR_RE, '');
  const svg =
    `<svg xmlns="${SVG_NS}" width="${outW}" height="${outH}" viewBox="0 0 ${vpW} ${vpH}">` +
    `<foreignObject x="0" y="0" width="${vpW}" height="${vpH}">${xhtml}</foreignObject>` +
    '</svg>';
  return decodeSvgImage(`data:image/svg+xml;charset=utf-8,${encodeURIComponent(svg)}`, SVG_DECODE_TIMEOUT_MS, signal);
}

interface FallbackClipState {
  readonly flow: CaptureClipRect | null;
  readonly abs: CaptureClipRect | null;
  readonly fixed: CaptureClipRect | null;
  readonly fixedContained: boolean;
}

interface FallbackStackItem {
  readonly el: Element;
  readonly cs?: CSSStyleDeclaration;
  readonly clips: FallbackClipState;
  readonly isDeferredRoot: boolean;
}

function collectTextLineRects(rg: Range, fallback: DOMRectReadOnly): CaptureClipRect[] {
  const rawList = typeof rg.getClientRects === 'function' ? rg.getClientRects() : null;
  const lines: CaptureClipRect[] = [];
  if (rawList) {
    for (let i = 0; i < rawList.length; i++) {
      const rc = rawList[i]!;
      if (rc.width <= 0 || rc.height <= 0) continue;
      const prev = lines[lines.length - 1];
      if (prev && Math.abs(rc.top - prev.top) <= 2) {
        lines[lines.length - 1] = {
          left: Math.min(prev.left, rc.left),
          top: Math.min(prev.top, rc.top),
          right: Math.max(prev.right, rc.right),
          bottom: Math.max(prev.bottom, rc.bottom),
        };
      } else {
        lines.push({ left: rc.left, top: rc.top, right: rc.right, bottom: rc.bottom });
      }
    }
  }
  if (lines.length === 0) {
    lines.push({ left: fallback.left, top: fallback.top, right: fallback.right, bottom: fallback.bottom });
  }
  return lines;
}

function paintWrappedTextFallback(
  ctx: CanvasRenderingContext2D,
  text: string,
  lines: readonly CaptureClipRect[],
  clip: CaptureClipRect,
  lineH: number,
  noWrap: boolean,
): void {
  const first = lines[0]!;
  const last = lines[lines.length - 1]!;
  const boxAt = (idx: number): { x: number; y: number; maxW: number; h: number } => {
    if (idx < lines.length) {
      const b = lines[idx]!;
      return { x: b.left, y: b.top, maxW: Math.max(8, b.right - b.left + 4), h: Math.max(lineH, b.bottom - b.top) };
    }
    const extra = idx - (lines.length - 1);
    const baseX = lines.length > 1 ? last.left : first.left;
    const baseW = Math.max(
      24,
      (lines.length > 1 ? Math.max(first.right, last.right) - baseX : last.right - last.left) + 4,
    );
    return { x: baseX, y: last.top + extra * lineH, maxW: baseW, h: lineH };
  };
  const flush = (line: string, box: { x: number; y: number; h: number }): void => {
    if (line && box.y + box.h > clip.top && box.y < clip.bottom) {
      ctx.fillText(line, box.x, box.y);
    }
  };
  let lineIdx = 0;
  let box = boxAt(0);
  if (noWrap && lines.length === 1) {
    flush(text, box);
    return;
  }
  let line = '';
  for (const w of text.split(' ')) {
    const next = line ? `${line} ${w}` : w;
    if (line && ctx.measureText(next).width > box.maxW) {
      flush(line, box);
      lineIdx++;
      box = boxAt(lineIdx);
      if (box.y >= clip.bottom) return;
      line = w;
    } else line = next;
  }
  flush(line, box);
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
  const overlays: Element[] = [];
  if (typeof doc.querySelectorAll === 'function') {
    const seen = new Set<Element>();
    for (const sel of ['imp-drawer[open], imp-sheet[open]', 'dialog[open]', ':popover-open']) {
      try {
        for (const el of doc.querySelectorAll(sel)) {
          if (!seen.has(el) && !shouldStripCaptureElement(el) && !el.closest('[data-widget="workbench.feedback"]')) {
            seen.add(el);
            overlays.push(el);
          }
        }
      } catch {
        // Ignore unsupported pseudo-classes in minimal DOMs.
      }
    }
  }
  const overlaySet = new Set(overlays);
  const vpClip: CaptureClipRect = { left: 0, top: 0, right: vpW, bottom: vpH };
  const rootClips: FallbackClipState = { flow: vpClip, abs: vpClip, fixed: vpClip, fixedContained: false };
  const paintPass = (roots: readonly Element[], limit: number, skipOverlays: boolean): void => {
    let painted = 0;
    let visited = 0;
    const visitLimit = limit * 4;
    const runSubtree = (seed: Element, depth: number): void => {
      const stack: FallbackStackItem[] = [{ el: seed, clips: rootClips, isDeferredRoot: true }];
      const deferredFixed: { readonly el: Element; readonly z: number; readonly seq: number }[] = [];
      const pushChildren = (parent: Element, nextClips: FallbackClipState): void => {
        if (!nextClips.flow && !nextClips.abs && !nextClips.fixed) return;
        const len = parent.children.length;
        if (len === 0) return;
        if (len === 1) {
          stack.push({ el: parent.children[0]!, clips: nextClips, isDeferredRoot: false });
          return;
        }
        let sticky: { readonly el: Element; readonly cs: CSSStyleDeclaration }[] | null = null;
        const normal: { readonly el: Element; readonly cs: CSSStyleDeclaration }[] = [];
        for (let k = 0; k < len; k++) {
          const kid = parent.children[k]!;
          const kcs = win.getComputedStyle(kid);
          if (kcs.position === 'sticky') (sticky ??= []).push({ el: kid, cs: kcs });
          else normal.push({ el: kid, cs: kcs });
        }
        // LIFO stack: push sticky first so scrolled siblings paint underneath them.
        if (sticky) {
          for (let k = sticky.length - 1; k >= 0; k--) {
            stack.push({ el: sticky[k]!.el, cs: sticky[k]!.cs, clips: nextClips, isDeferredRoot: false });
          }
        }
        for (let k = normal.length - 1; k >= 0; k--) {
          stack.push({ el: normal[k]!.el, cs: normal[k]!.cs, clips: nextClips, isDeferredRoot: false });
        }
      };
      while (stack.length > 0 && painted < limit && visited < visitLimit) {
        const item = stack.pop()!;
        const { el, clips } = item;
        visited++;
        if (skipOverlays && overlaySet.has(el)) continue;
        if (isSecretElement(el) || shouldStripCaptureElement(el)) continue;
        if (el instanceof HTMLElement && el.hidden) continue;
        const cs = item.cs ?? win.getComputedStyle(el);
        if (cs.display === 'none' || cs.visibility === 'hidden' || Number.parseFloat(cs.opacity || '1') <= 0) continue;
        if (cs.display === 'contents') {
          pushChildren(el, clips);
          continue;
        }
        const pos = cs.position;
        if (pos === 'fixed' && !clips.fixedContained && !item.isDeferredRoot && depth < 8) {
          const parsedZ = Number.parseInt(cs.zIndex || '0', 10);
          const z = Number.isFinite(parsedZ) ? parsedZ : 0;
          if (z >= 0) {
            deferredFixed.push({ el, z, seq: deferredFixed.length });
            continue;
          }
        }
        const elClip = pos === 'fixed' ? clips.fixed : pos === 'absolute' ? clips.abs : clips.flow;
        const raw = el.getBoundingClientRect();
        const isRootBox = el === doc.documentElement || el === doc.body;
        const isFixedCb = !isRootBox && isFixedContainingBlock(cs);
        const isAbsCb = isFixedCb || pos !== 'static';
        const vis = elClip && raw.width > 0 && raw.height > 0 ? intersectClipRect(raw, elClip) : null;
        const innerClip = elClip ? (isRootBox ? elClip : narrowOverflowClip(elClip, raw, cs)) : null;
        const childClips: FallbackClipState = {
          flow: innerClip,
          abs: isAbsCb ? innerClip : clips.abs,
          fixed: isFixedCb ? innerClip : clips.fixed,
          fixedContained: clips.fixedContained || isFixedCb,
        };
        if (!vis) {
          if (raw.width <= 0 || raw.height <= 0) pushChildren(el, childClips);
          continue;
        }
        painted++;
        const vw = vis.right - vis.left;
        const vh = vis.bottom - vis.top;
        if (el.matches(FRAME_REGION_SELECTOR)) {
          ctx.save();
          ctx.beginPath();
          ctx.rect(vis.left, vis.top, vw, vh);
          ctx.clip();
          ctx.fillStyle = c['--imp-surface-2'];
          ctx.fillRect(vis.left, vis.top, vw, vh);
          ctx.strokeStyle = c['--imp-border'];
          ctx.lineWidth = 1;
          ctx.strokeRect(raw.left + 0.5, raw.top + 0.5, Math.max(0, raw.width - 1), Math.max(0, raw.height - 1));
          if (raw.width >= 60 && raw.height >= 20) {
            ctx.fillStyle = c['--imp-fg-muted'];
            ctx.font = `500 11px ${theme.fontSans}`;
            ctx.textBaseline = 'middle';
            ctx.fillText(
              scrubSecrets(el.getAttribute('title') || 'Sandboxed frame').slice(0, 48),
              raw.left + 8,
              raw.top + raw.height / 2,
            );
          }
          ctx.restore();
          continue;
        }
        if (!isTransparentColor(cs.backgroundColor)) {
          ctx.fillStyle = cs.backgroundColor;
          ctx.fillRect(vis.left, vis.top, vw, vh);
        }
        const fillEdge = (color: string, left: number, top: number, right: number, bottom: number): void => {
          if (isTransparentColor(color)) return;
          const edge = intersectClipRect(vis, { left, top, right, bottom });
          if (!edge) return;
          ctx.fillStyle = color;
          ctx.fillRect(edge.left, edge.top, edge.right - edge.left, edge.bottom - edge.top);
        };
        const bt = Math.min(2, parseCssPx(cs.borderTopWidth));
        if (bt > 0) fillEdge(cs.borderTopColor, raw.left, raw.top, raw.right, raw.top + bt);
        const bb = Math.min(2, parseCssPx(cs.borderBottomWidth));
        if (bb > 0) fillEdge(cs.borderBottomColor, raw.left, raw.bottom - bb, raw.right, raw.bottom);
        const bl = Math.min(3, parseCssPx(cs.borderLeftWidth));
        if (bl > 0) fillEdge(cs.borderLeftColor, raw.left, raw.top, raw.left + bl, raw.bottom);
        const br = Math.min(3, parseCssPx(cs.borderRightWidth));
        if (br > 0) fillEdge(cs.borderRightColor, raw.right - br, raw.top, raw.right, raw.bottom);
        const fontSpec = `${cs.fontWeight || '400'} ${cs.fontSize || '13px'} ${cs.fontFamily || theme.fontSans}`;
        if (el instanceof HTMLInputElement || el instanceof HTMLTextAreaElement) {
          const ph = el.value.length === 0 ? scrubSecrets(el.placeholder).slice(0, 80) : '';
          const phClip = ph && raw.width >= 24 && raw.height >= 12
            ? intersectClipRect(vis, { left: raw.left + 4, top: raw.top + 1, right: raw.right - 4, bottom: raw.bottom - 1 })
            : null;
          if (phClip) {
            ctx.save();
            ctx.beginPath();
            ctx.rect(phClip.left, phClip.top, phClip.right - phClip.left, phClip.bottom - phClip.top);
            ctx.clip();
            ctx.fillStyle = c['--imp-fg-subtle'];
            ctx.font = fontSpec;
            ctx.textBaseline = 'middle';
            ctx.fillText(ph, raw.left + 8, raw.top + raw.height / 2);
            ctx.restore();
          }
          continue;
        }
        if (innerClip) {
          const fpx = Math.max(9, Number.parseFloat(cs.fontSize || '13') || 13);
          const lh = Math.max(fpx * 1.25, Number.parseFloat(cs.lineHeight || '') || fpx * 1.4);
          const noWrap = cs.whiteSpace === 'nowrap' || cs.whiteSpace === 'pre';
          for (let ch = el.firstChild; ch; ch = ch.nextSibling) {
            if (ch.nodeType !== 3) continue;
            const rawVal = ch.nodeValue ?? '';
            const start = /^\s*/.exec(rawVal)?.[0].length ?? 0;
            if (start >= rawVal.length) continue;
            const end = rawVal.length - (/\s*$/.exec(rawVal)?.[0].length ?? 0);
            if (end <= start) continue;
            const txt = scrubSecrets(rawVal.slice(start, end).replace(/\s+/g, ' ')).slice(0, MAX_FALLBACK_TEXT_CHARS);
            if (!txt) continue;
            const rg = doc.createRange();
            rg.setStart(ch, start);
            rg.setEnd(ch, end);
            const rawBounds = rg.getBoundingClientRect();
            if (rawBounds.width <= 0 || rawBounds.height <= 0 || !intersectClipRect(rawBounds, innerClip)) continue;
            const lines = collectTextLineRects(rg, rawBounds);
            ctx.save();
            ctx.beginPath();
            ctx.rect(innerClip.left, innerClip.top, innerClip.right - innerClip.left, innerClip.bottom - innerClip.top);
            ctx.clip();
            ctx.fillStyle = cs.color || c['--imp-fg'];
            ctx.font = fontSpec;
            ctx.textBaseline = 'top';
            paintWrappedTextFallback(ctx, txt, lines, innerClip, lh, noWrap);
            ctx.restore();
          }
        }
        pushChildren(el, childClips);
      }
      if (deferredFixed.length > 0 && painted < limit && visited < visitLimit) {
        deferredFixed.sort((a, b) => (a.z - b.z) || (a.seq - b.seq));
        for (const entry of deferredFixed) {
          if (painted >= limit || visited >= visitLimit) break;
          runSubtree(entry.el, depth + 1);
        }
      }
    };
    for (const seed of roots) {
      if (painted >= limit || visited >= visitLimit) break;
      runSubtree(seed, 0);
    }
  };
  if (root) paintPass([root], 700, true);
  if (overlays.length > 0) paintPass(overlays, 300, false);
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

async function rasterizeViewportSnapshot(
  snap: ViewportCaptureSnapshot,
  signal?: AbortSignal,
): Promise<CapturedViewport | null> {
  if (signal?.aborted) return null;
  const { doc, win, vpW, vpH, scale, outW, outH, theme, maskedRects } = snap;
  const raceAc = new AbortController();
  const onAbort = (): void => raceAc.abort();
  signal?.addEventListener('abort', onAbort, { once: true });
  const runSig = raceAc.signal;

  const work = async (): Promise<CapturedViewport | null> => {
    const svgImage = await rasterizeSnapshotForeignObject(snap, runSig);
    if (!(await yieldToMain(runSig))) return null;

    const canvas = doc.createElement('canvas');
    canvas.width = outW;
    canvas.height = outH;
    const ctx = canvas.getContext('2d');
    if (!ctx) return null;
    drawMaskedScene(ctx, doc, win, vpW, vpH, scale, theme, maskedRects, svgImage);

    let blob = await canvasToBlob(canvas);
    if (runSig.aborted) return null;
    if (!blob && svgImage) {
      const fallback = doc.createElement('canvas');
      fallback.width = outW;
      fallback.height = outH;
      const fctx = fallback.getContext('2d');
      if (!fctx) return null;
      drawMaskedScene(fctx, doc, win, vpW, vpH, scale, theme, maskedRects, null);
      blob = await canvasToBlob(fallback);
      if (runSig.aborted) return null;
    }
    if (!blob || blob.size === 0 || blob.size > MAX_CAPTURE_PNG_BYTES) return null;
    const dataUrl = await blobToDataUrl(blob);
    if (runSig.aborted) return null;
    return Object.freeze({ dataUrl, width: outW, height: outH, scale, maskedRects });
  };

  let timer: ReturnType<typeof setTimeout> | undefined;
  try {
    return await Promise.race([
      work(),
      new Promise<null>((resolve) => {
        timer = setTimeout(() => {
          raceAc.abort();
          resolve(null);
        }, SVG_DECODE_TIMEOUT_MS + PNG_ENCODE_TIMEOUT_MS);
        runSig.addEventListener('abort', () => resolve(null), { once: true });
      }),
    ]);
  } catch {
    return null;
  } finally {
    if (timer !== undefined) clearTimeout(timer);
    signal?.removeEventListener('abort', onAbort);
    raceAc.abort();
  }
}

/**
 * Silent Light-DOM viewport capture (zero screen-capture prompt, zero flash).
 * Clones and rasterizes the live viewport via inlined-CSSOM SVG `<foreignObject>` (preserving
 * true typography, borders, radii, icons, scroll positions, and active theme tokens), strips
 * every secret node prior to serialization, clips out every secret bounding box before painting,
 * and overlays opaque `--imp-surface-3` `[REDACTED]` masks over all collected secret regions.
 */
export async function captureSecretMaskedViewport(
  doc: Document,
  signal?: AbortSignal,
): Promise<CapturedViewport | null> {
  if (signal?.aborted) return null;
  const snap = snapshotViewportForCapture(doc);
  if (!snap) return null;
  return rasterizeViewportSnapshot(snap, signal);
}

type AnnotatorModule = typeof import('@imp/components/canvas_annotator');

const LAZY_CSS_TIMEOUT_MS = 2500;
const LAZY_JS_TIMEOUT_MS = 12_000;
const ASSET_HASH_RE = /^[0-9a-f]{16}$/;
const ASSET_PATH_RE = /^(.*)\/assets\/([0-9a-f]{16})\//;
const ANNOTATOR_JS_REL = 'ui/components/canvas_annotator.js';
const ANNOTATOR_CSS_REL = 'ui/components/canvas_annotator.css';
const RASTER_PREVIEW_RE = /^data:image\/(?:png|jpeg|jpg|webp|gif);base64,[a-z0-9+/=\s]+$/i;

export interface AnnotatorAssetUrls {
  readonly hash: string;
  readonly jsUrl: string;
  readonly cssUrl: string;
}

export interface AnnotatorLoaderDeps<T> {
  readonly importPrimary: () => Promise<T>;
  readonly importUrl: (url: string) => Promise<T>;
  readonly loadCss: (cssUrl: string) => Promise<boolean>;
  readonly isValidModule: (mod: unknown) => mod is T;
  readonly timeoutMs?: number;
}

export interface AnnotatorLoadRequest {
  readonly cssUrl: string;
  readonly assetBase: string;
  readonly bootHash: string;
  readonly origin?: string;
  readonly isBundleStale?: () => boolean;
  readonly resolveLatestHash?: (force: boolean) => Promise<string | null>;
}

/** Builds strictly same-origin, root-relative `/assets/<sha16>/` URLs for the lazy annotator. */
export function buildAnnotatorAssetUrls(
  hash: string,
  rawBase: string,
  origin?: string,
): AnnotatorAssetUrls | null {
  const cleanHash = hash.trim().toLowerCase();
  if (!ASSET_HASH_RE.test(cleanHash)) return null;
  let prefix = rawBase.trim();
  if (prefix.length > 0) {
    if (/^https?:\/\//i.test(prefix)) {
      if (!origin) return null;
      try {
        const parsed = new URL(prefix);
        if (parsed.origin !== origin) return null;
        prefix = parsed.pathname;
      } catch {
        return null;
      }
    } else if (!prefix.startsWith('/') || prefix.startsWith('//') || /[\\?#\s]/.test(prefix)) {
      return null;
    }
    prefix = prefix.replace(/\/+$/, '');
    if (prefix.startsWith('//') || /(?:^|\/)\.\.(?:\/|$)/.test(prefix)) return null;
    if (prefix === '/') prefix = '';
  }
  const root = `${prefix}/assets/${cleanHash}`;
  return Object.freeze({
    hash: cleanHash,
    jsUrl: `${root}/${ANNOTATOR_JS_REL}`,
    cssUrl: `${root}/${ANNOTATOR_CSS_REL}`,
  });
}

function parseAnnotatorAssetLocation(
  doc: Document,
  cssUrl: string,
): { readonly base: string; readonly hash: string } {
  const fromCss = ASSET_PATH_RE.exec(cssUrl.trim());
  if (fromCss) return { base: fromCss[1] ?? '', hash: fromCss[2] ?? '' };
  const bundleHref = doc.querySelector('link[data-imp-ui-bundle]')?.getAttribute('href')?.trim() ?? '';
  const fromBundle = ASSET_PATH_RE.exec(bundleHref);
  const metaHash = doc.querySelector('meta[name="imp-asset-manifest"]')?.getAttribute('content')?.trim().toLowerCase() ?? '';
  return {
    base: fromBundle?.[1] ?? '',
    hash: ASSET_HASH_RE.test(metaHash) ? metaHash : (fromBundle?.[2] ?? ''),
  };
}

function withLoadTimeout<T>(promise: Promise<T>, ms: number, message: string): Promise<T> {
  if (!(ms > 0)) return promise;
  return new Promise<T>((resolve, reject) => {
    let settled = false;
    const timer = setTimeout(() => {
      if (settled) return;
      settled = true;
      reject(new Error(message));
    }, ms);
    promise.then(
      (value) => {
        if (settled) return;
        settled = true;
        clearTimeout(timer);
        resolve(value);
      },
      (err: unknown) => {
        if (settled) return;
        settled = true;
        clearTimeout(timer);
        reject(err);
      },
    );
  });
}

/**
 * Single-flight lazy annotator loader that recovers cleanly when the server's
 * `asset_manifest_hash` rotates after page load (hot UI-asset swap, CSS-only
 * update, or deferred reload) or after a transient fetch failure (appending a
 * `?retry=N` query when retrying a previously failed hash so browsers that
 * cache failed ESM module-map entries re-fetch).
 */
export function createAnnotatorLoader<T>(deps: AnnotatorLoaderDeps<T>): {
  load(req: AnnotatorLoadRequest): Promise<T>;
} {
  const timeoutMs = deps.timeoutMs ?? LAZY_JS_TIMEOUT_MS;
  let loaded: T | null = null;
  let inflight: Promise<T> | null = null;
  let activeCssUrl = '';
  let primaryFailed = false;
  const failedHashes = new Set<string>();
  let retrySeq = 0;

  const safeResolveHash = async (req: AnnotatorLoadRequest, force: boolean): Promise<string | null> => {
    if (!req.resolveLatestHash) return null;
    try {
      const raw = await req.resolveLatestHash(force);
      const clean = typeof raw === 'string' ? raw.trim().toLowerCase() : '';
      return ASSET_HASH_RE.test(clean) ? clean : null;
    } catch {
      return null;
    }
  };

  const tryImport = async (
    target: AnnotatorAssetUrls | null,
    usePrimary: boolean,
    cssUrl: string,
    hash: string,
  ): Promise<{ readonly mod: T; readonly cssOk: boolean; readonly cssUrl: string }> => {
    const cssReady = deps.loadCss(cssUrl);
    const jsPromise = usePrimary || !target
      ? deps.importPrimary()
      : deps.importUrl(failedHashes.has(target.hash) ? `${target.jsUrl}?retry=${++retrySeq}` : target.jsUrl);
    let mod: unknown;
    try {
      mod = await withLoadTimeout(jsPromise, timeoutMs, 'Timed out loading screenshot annotator module.');
      if (!deps.isValidModule(mod)) {
        throw new Error('Invalid screenshot annotator module.');
      }
    } catch (err) {
      if (usePrimary || !target) primaryFailed = true;
      if (hash) failedHashes.add(hash);
      throw err;
    }
    const cssOk = await cssReady;
    return { mod, cssOk, cssUrl };
  };

  const load = async (req: AnnotatorLoadRequest): Promise<T> => {
    if (loaded !== null) {
      const css = activeCssUrl || req.cssUrl;
      if (css) await deps.loadCss(css);
      return loaded;
    }
    if (inflight) return inflight;

    const run = (async (): Promise<T> => {
      const bootHash = ASSET_HASH_RE.test(req.bootHash.trim().toLowerCase())
        ? req.bootHash.trim().toLowerCase()
        : '';
      const hadFailure = primaryFailed || failedHashes.size > 0;
      let firstTarget: AnnotatorAssetUrls | null = null;
      let usePrimary = !primaryFailed;
      let firstCss = req.cssUrl;
      let firstHash = bootHash;
      let probedFresh = false;

      if (hadFailure || req.isBundleStale?.()) {
        const latest = await safeResolveHash(req, hadFailure);
        if (hadFailure) probedFresh = true;
        if (latest && latest !== bootHash) {
          const urls = buildAnnotatorAssetUrls(latest, req.assetBase, req.origin);
          if (urls) {
            firstTarget = urls;
            usePrimary = false;
            firstCss = urls.cssUrl;
            firstHash = latest;
          }
        } else if (primaryFailed) {
          const retryHash = latest ?? bootHash;
          const urls = retryHash ? buildAnnotatorAssetUrls(retryHash, req.assetBase, req.origin) : null;
          if (urls) {
            firstTarget = urls;
            usePrimary = false;
            firstCss = urls.cssUrl;
            firstHash = retryHash;
          } else {
            usePrimary = true;
          }
        }
      }

      try {
        const res = await tryImport(firstTarget, usePrimary, firstCss, firstHash);
        loaded = res.mod;
        activeCssUrl = res.cssUrl;
        if (!res.cssOk && req.resolveLatestHash && firstHash) {
          // JS may have hit HTTP/SW cache while lazy CSS missed after a manifest rotation.
          void safeResolveHash(req, true).then((latest) => {
            if (!latest || latest === firstHash) return;
            const next = buildAnnotatorAssetUrls(latest, req.assetBase, req.origin);
            if (next) {
              activeCssUrl = next.cssUrl;
              void deps.loadCss(next.cssUrl);
            }
          });
        }
        return res.mod;
      } catch (firstErr) {
        if (probedFresh || !req.resolveLatestHash) throw firstErr;
        const latest = await safeResolveHash(req, true);
        if (!latest) throw firstErr;
        const next = buildAnnotatorAssetUrls(latest, req.assetBase, req.origin);
        if (!next) throw firstErr;
        const res = await tryImport(next, false, next.cssUrl, next.hash);
        loaded = res.mod;
        activeCssUrl = res.cssUrl;
        return res.mod;
      }
    })();

    inflight = run;
    try {
      return await run;
    } finally {
      if (inflight === run) inflight = null;
    }
  };

  return { load };
}

const lazyCssCancel = new WeakMap<HTMLLinkElement, () => void>();

export function ensureAnnotatorStylesheet(doc: Document, cssUrl: string): Promise<boolean> {
  if (!cssUrl) return Promise.resolve(false);
  const existing = doc.querySelector<HTMLLinkElement>('link[data-imp-lazy="canvas-annotator"]');
  const existingHref = existing?.getAttribute('href') ?? '';
  const canReuse =
    existing !== null &&
    (existingHref === cssUrl || (Boolean(existing.sheet) && existingHref.split('?')[0] === cssUrl)) &&
    existing.dataset['impLazyState'] !== 'error';
  if (existing && !canReuse) {
    lazyCssCancel.get(existing)?.();
    existing.remove();
  }
  const link = canReuse && existing ? existing : (() => {
    const el = doc.createElement('link');
    el.rel = 'stylesheet';
    el.setAttribute('href', cssUrl);
    el.dataset['impLazy'] = 'canvas-annotator';
    doc.head.append(el);
    return el;
  })();
  if (link.sheet) {
    link.dataset['impLazyState'] = 'loaded';
    return Promise.resolve(true);
  }
  if (!doc.defaultView) return Promise.resolve(false);
  return new Promise<boolean>((resolve) => {
    let settled = false;
    const finish = (ok: boolean): void => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      link.removeEventListener('load', onLoad);
      link.removeEventListener('error', onError);
      if (lazyCssCancel.get(link) === onCancel) lazyCssCancel.delete(link);
      link.dataset['impLazyState'] = ok ? 'loaded' : 'error';
      resolve(ok);
    };
    const onLoad = (): void => finish(true);
    const onError = (): void => finish(false);
    const onCancel = (): void => finish(false);
    const timer = setTimeout(onError, LAZY_CSS_TIMEOUT_MS);
    lazyCssCancel.set(link, onCancel);
    link.addEventListener('load', onLoad, { once: true });
    link.addEventListener('error', onError, { once: true });
  });
}

function isAnnotatorModule(mod: unknown): mod is AnnotatorModule {
  if (!mod || typeof mod !== 'object') return false;
  const rec = mod as Record<string, unknown>;
  return typeof rec['IMP_CANVAS_ANNOTATOR_TAG'] === 'string' && typeof rec['ImpCanvasAnnotator'] === 'function';
}

const annotatorLoaders = new WeakMap<Document, ReturnType<typeof createAnnotatorLoader<AnnotatorModule>>>();

function getAnnotatorLoader(doc: Document): ReturnType<typeof createAnnotatorLoader<AnnotatorModule>> {
  let loader = annotatorLoaders.get(doc);
  if (!loader) {
    loader = createAnnotatorLoader<AnnotatorModule>({
      importPrimary: () => import('@imp/components/canvas_annotator'),
      importUrl: (url) => import(url) as Promise<AnnotatorModule>,
      loadCss: (url) => ensureAnnotatorStylesheet(doc, url),
      isValidModule: isAnnotatorModule,
    });
    annotatorLoaders.set(doc, loader);
  }
  return loader;
}

interface AnnotatorLoadOptions {
  readonly isBundleStale?: () => boolean;
  readonly resolveLatestHash?: (force: boolean) => Promise<string | null>;
}

async function lazyLoadAnnotator(
  doc: Document,
  cssUrl: string,
  loadOpts?: AnnotatorLoadOptions,
): Promise<AnnotatorModule> {
  const loc = parseAnnotatorAssetLocation(doc, cssUrl);
  const origin = doc.defaultView?.location?.origin;
  const mod = await getAnnotatorLoader(doc).load({
    cssUrl,
    assetBase: loc.base,
    bootHash: loc.hash,
    ...(origin ? { origin } : {}),
    ...(loadOpts?.isBundleStale ? { isBundleStale: loadOpts.isBundleStale } : {}),
    ...(loadOpts?.resolveLatestHash ? { resolveLatestHash: loadOpts.resolveLatestHash } : {}),
  });
  if (typeof customElements !== 'undefined' && !customElements.get(mod.IMP_CANVAS_ANNOTATOR_TAG)) {
    customElements.define(mod.IMP_CANVAS_ANNOTATOR_TAG, mod.ImpCanvasAnnotator);
  }
  return mod;
}

export interface WorkbenchFeedbackOptions {
  readonly doc: Document;
  readonly annotatorCssUrl: string;
  readonly isAnnotatorBundleStale?: () => boolean;
  readonly resolveAssetManifestHash?: (force: boolean) => Promise<string | null>;
  readonly onError?: (message: string) => void;
  readonly getUiVersion: () => string;
  readonly enabled: ReadonlySignal<boolean>;
  readonly defaultIncludeScreenshot: ReadonlySignal<boolean>;
  readonly defaultDestination?: FeedbackDestination | undefined;
  readonly githubRepo?: string | undefined;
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
  readonly submit: (req: FeedbackSubmitRequest, signal?: AbortSignal) => Promise<FeedbackSubmitOutcome>;
  readonly state: Pick<
    StateController,
    'sync' | 'outbox' | 'enqueue' | 'cancelQueued' | 'dismissOp' | 'registerActionExecutor' | 'retryNow'
  >;
  readonly offlineCache: Pick<
    OfflineCache,
    'stageBlob' | 'releaseBlobPin' | 'getBlob' | 'getDraft' | 'putDraft' | 'deleteDraft'
  >;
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
  restoreFromOutbox(entry: OutboxEntry, opts?: { readonly open?: boolean }): Promise<boolean>;
  clearDraft(): Promise<void>;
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
    target.closest('button, a[href], input, select, textarea, summary, imp-button, imp-checkbox, [role="button"], [role="checkbox"], [role="radio"]'),
  );
}

const FEEDBACK_DRAFT_PIN = `draft:${FEEDBACK_DRAFT_KEY}`;

/**
 * Stages up to 4 feedback screenshots as pinned `blobs` rows (no base64 in `outbox`) and enqueues
 * a durable `feedback.submit` action onto the unified `ui/core` outbox (`specs/offline.md` §5.2).
 */
export async function enqueueFeedbackSubmit(opts: {
  readonly state: Pick<StateController, 'enqueue'>;
  readonly cache: Pick<OfflineCache, 'stageBlob' | 'releaseBlobPin'>;
  readonly req: FeedbackSubmitRequest;
}): Promise<OutboxEntry> {
  const { state, cache, req } = opts;
  const images = req.images.slice(0, MAX_FEEDBACK_IMAGES);
  const encodedBytes = new TextEncoder().encode(
    JSON.stringify({
      title: req.title,
      body: req.body,
      images,
      client_op_id: req.clientOpId,
      ...(req.context !== null ? { context: req.context } : {}),
    }),
  ).byteLength;
  if (encodedBytes > MAX_FEEDBACK_REQUEST_BYTES) {
    throw new Error('Feedback payload exceeds 12 MiB limit.');
  }
  const tempPin = `stage:${req.clientOpId}`;
  const stagedIds: string[] = [];
  const imageRefs: JsonObject[] = [];
  const releaseTemp = async (): Promise<void> => {
    for (const id of new Set(stagedIds)) {
      await cache.releaseBlobPin(id, tempPin).catch(() => undefined);
    }
  };
  try {
    for (const img of images) {
      const blob = dataUrlToBlob(img.data_url);
      if (blob.size > MAX_BLOB_ENTRY_BYTES) {
        throw new Error(`Screenshot '${img.name}' exceeds 8 MiB limit.`);
      }
      const rec = await cache.stageBlob(blob, {
        pinRef: tempPin,
        mime: blob.type,
        filename: img.name || 'screenshot.png',
        maxBytes: MAX_BLOB_ENTRY_BYTES,
      });
      stagedIds.push(rec.id);
      imageRefs.push({ name: img.name || 'screenshot.png', blobId: rec.id, mime: rec.mime });
    }
    const blobRefs = [...new Set(stagedIds)];
    const entry = await state.enqueue({
      clientOpId: req.clientOpId,
      door: 'two-way',
      ops: [],
      ...(blobRefs.length > 0 ? { blobRefs } : {}),
      mergePolicy: 'additive',
      action: {
        kind: ACTION_FEEDBACK_SUBMIT,
        payload: {
          title: req.title,
          body: req.body,
          images: imageRefs,
          context: req.context as unknown as JsonValue,
        },
      },
      label: `Feedback: ${req.title.trim()}`.slice(0, 60),
    });
    await releaseTemp();
    return entry;
  } catch (err) {
    await releaseTemp();
    throw err;
  }
}

/** Outbox executor for `feedback.submit`, re-encoding pinned screenshot blobs to `images[].data_url`. */
export function createFeedbackSubmitExecutor(opts: {
  readonly submit: (req: FeedbackSubmitRequest, signal?: AbortSignal) => Promise<FeedbackSubmitOutcome>;
  readonly getLastSeq: () => number;
  readonly onCommitted?: (clientOpId: string, outcome: Extract<FeedbackSubmitOutcome, { ok: true }>) => void;
  readonly onRetryable?: (clientOpId: string, req: FeedbackSubmitRequest) => void;
  readonly onFailed?: (clientOpId: string, message: string, req: FeedbackSubmitRequest | null) => void;
}): OutboxActionExecutor {
  return async (entry, ctx): Promise<TransportCommitResult> => {
    const p = entry.action?.payload;
    const title = typeof p?.['title'] === 'string' ? p['title'] : '';
    const body = typeof p?.['body'] === 'string' ? p['body'] : '';
    if (!title.trim()) {
      const msg = 'Invalid feedback.submit payload.';
      opts.onFailed?.(entry.clientOpId, msg, null);
      return { ok: false, kind: 'validation', message: msg };
    }
    const rawImages = Array.isArray(p?.['images']) ? p['images'].slice(0, MAX_FEEDBACK_IMAGES) : [];
    const images: FeedbackImagePayload[] = [];
    for (const item of rawImages) {
      if (!item || typeof item !== 'object' || Array.isArray(item)) continue;
      const ir = item as Record<string, unknown>;
      const blobId = typeof ir['blobId'] === 'string' ? ir['blobId'] : '';
      const name = typeof ir['name'] === 'string' && ir['name'] ? ir['name'] : 'screenshot.png';
      const mime = typeof ir['mime'] === 'string' ? ir['mime'] : undefined;
      if (!BLOB_ID_RE.test(blobId)) {
        const msg = 'Invalid feedback screenshot blob reference.';
        opts.onFailed?.(entry.clientOpId, msg, null);
        return { ok: false, kind: 'validation', message: msg };
      }
      const rec = await ctx.getBlob(blobId);
      if (!rec) {
        const msg = `Queued screenshot '${name}' is missing from local storage.`;
        opts.onFailed?.(entry.clientOpId, msg, null);
        return { ok: false, kind: 'validation', message: msg };
      }
      images.push({ name, data_url: await blobToBase64DataUrl(rec.data, mime || rec.mime) });
    }
    const rawCtx = p?.['context'];
    const context = rawCtx && typeof rawCtx === 'object' && !Array.isArray(rawCtx)
      ? (rawCtx as unknown as FeedbackContextPayload)
      : null;
    const req: FeedbackSubmitRequest = { clientOpId: entry.clientOpId, title, body, images, context };
    let aborted = false;
    const onAbort = (): void => {
      if (aborted) return;
      aborted = true;
      opts.onRetryable?.(entry.clientOpId, req);
    };
    if (ctx.signal.aborted) {
      onAbort();
      return { ok: false, kind: 'network', message: 'Request aborted.', sent: false };
    }
    ctx.signal.addEventListener('abort', onAbort, { once: true });
    let res: FeedbackSubmitOutcome;
    try {
      res = await opts.submit(req, ctx.signal);
    } catch (err) {
      res = {
        ok: false,
        retryable: true,
        status: 0,
        message: err instanceof Error && err.message ? err.message : 'Network error while sending feedback.',
      };
    } finally {
      ctx.signal.removeEventListener('abort', onAbort);
    }
    if (aborted) {
      return { ok: false, kind: 'network', message: !res.ok ? res.message : 'Request timed out', sent: true };
    }
    if (res.ok) {
      opts.onCommitted?.(entry.clientOpId, res);
      return {
        ok: true,
        headSeq: typeof res.seq === 'number' && Number.isSafeInteger(res.seq) ? res.seq : opts.getLastSeq(),
        clientOpId: entry.clientOpId,
        ...(res.deduped !== undefined ? { deduped: res.deduped } : {}),
      };
    }
    if (res.status === 401) {
      opts.onRetryable?.(entry.clientOpId, req);
      return { ok: false, kind: 'auth_required', message: res.message, sent: true };
    }
    if (res.code === 'E_OP_UNKNOWN') {
      return { ok: false, kind: 'unknown', code: res.code, message: res.message, sent: true };
    }
    if (res.retryable) {
      opts.onRetryable?.(entry.clientOpId, req);
      return {
        ok: false,
        kind: res.status === 0 ? 'network' : 'backend',
        message: res.message,
        sent: true,
        ...(res.code ? { code: res.code } : {}),
        ...(res.retryAfterMs !== undefined ? { retryAfterMs: res.retryAfterMs } : {}),
      };
    }
    const kind = res.status === 403
      ? 'permission'
      : (res.code === 'E_IDEMPOTENCY_MISMATCH' ? 'idempotency' : 'validation');
    opts.onFailed?.(entry.clientOpId, res.message || 'Could not submit feedback.', req);
    return { ok: false, kind, message: res.message, ...(res.code ? { code: res.code } : {}) };
  };
}

interface PendingFeedbackSend {
  readonly clientOpId: string;
  readonly title: string;
  readonly body: string;
  readonly capture: CapturedViewport | null;
  readonly capturePromise: Promise<CapturedViewport | null> | null;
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

function formatShotLabel(hasCapture: boolean, count: number, capturing = false): string {
  if (capturing && !hasCapture) return 'Capturing screenshot\u2026';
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
  loadOpts?: AnnotatorLoadOptions,
): Promise<{ readonly ok: true; readonly dataUrl: string } | { readonly ok: false; readonly message: string }> {
  let target = liveAnnotator && liveAnnotator.naturalWidth > 0 ? liveAnnotator : null;
  let tempHost: ImpCanvasAnnotator | null = null;
  try {
    if (!target) {
      const mod = await lazyLoadAnnotator(doc, annotatorCssUrl, loadOpts);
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
  const annotatorLoadOpts: AnnotatorLoadOptions = {
    ...(opts.isAnnotatorBundleStale ? { isBundleStale: opts.isAnnotatorBundleStale } : {}),
    ...(opts.resolveAssetManifestHash ? { resolveLatestHash: opts.resolveAssetManifestHash } : {}),
  };
  const isOpen: Signal<boolean> = signal(false);
  const preparingIds: Signal<ReadonlySet<string>> = signal(new Set());
  const setPreparing = (id: string, on: boolean): void => {
    const cur = preparingIds.peek();
    if (cur.has(id) === on) return;
    const next = new Set(cur);
    if (on) next.add(id); else next.delete(id);
    preparingIds.value = next;
  };
  const queuedCount: ReadonlySignal<number> = computed(() => {
    const ob = opts.state.outbox.value;
    const prep = preparingIds.value;
    let n = 0;
    for (const e of ob) {
      if (e.action?.kind === ACTION_FEEDBACK_SUBMIT && (e.status === 'queued' || e.status === 'inflight')) n++;
    }
    for (const id of prep) {
      if (!ob.some((e) => e.clientOpId === id)) n++;
    }
    return n;
  });
  const enqueuedOpIds = new Set<string>();
  const sentOpIds = new Set<string>();
  const recoveryDrafts = new Map<string, FeedbackTransientDraft>();
  const exitPromises = new Map<string, Promise<void>>();
  const notifiedQueued = new Set<string>();
  const committedOpIds = new Set<string>();
  const lastCapture: Signal<CapturedViewport | null> = signal(null);
  let draft: FeedbackTransientDraft | null = null;
  let failedDraftOpId: string | null = null;
  let persistedDraftBlobIds: string[] = [];
  let draftPersistTail: Promise<void> = Promise.resolve();
  let draftVersion = 0;
  let activeDialog: ImpDialog | null = null;
  let activeDialogAc: AbortController | null = null;
  let activeSummary: ImpInput | null = null;
  const isOpening: Signal<boolean> = signal(false);
  let openingSync = false;
  let latestCaptureSeq = 0;

  const persistActiveDraft = (next: FeedbackTransientDraft | null, nextFailedOpId: string | null): void => {
    draft = next;
    failedDraftOpId = nextFailedOpId;
    const ver = ++draftVersion;
    const run = async (): Promise<void> => {
      const prevIds = persistedDraftBlobIds;
      if (!next) {
        persistedDraftBlobIds = [];
        await opts.offlineCache.deleteDraft(FEEDBACK_DRAFT_KEY).catch(() => undefined);
        for (const id of prevIds) {
          await opts.offlineCache.releaseBlobPin(id, FEEDBACK_DRAFT_PIN).catch(() => undefined);
        }
        return;
      }
      const nextIds: string[] = [];
      const stageImg = async (dataUrl: string, filename: string): Promise<{ blobId: string; mime: string } | null> => {
        try {
          const blob = dataUrlToBlob(dataUrl);
          const rec = await opts.offlineCache.stageBlob(blob, {
            pinRef: FEEDBACK_DRAFT_PIN,
            mime: blob.type,
            filename,
            maxBytes: MAX_BLOB_ENTRY_BYTES,
          });
          nextIds.push(rec.id);
          return { blobId: rec.id, mime: rec.mime };
        } catch {
          return null;
        }
      };
      let captureRef: JsonObject | null = null;
      if (next.capture) {
        const st = await stageImg(next.capture.dataUrl, 'viewport.png');
        if (st) {
          captureRef = {
            blobId: st.blobId,
            mime: st.mime,
            width: next.capture.width,
            height: next.capture.height,
            scale: next.capture.scale,
          };
        }
      }
      const extraRefs: JsonObject[] = [];
      for (const extra of next.extraImages.slice(0, MAX_FEEDBACK_IMAGES)) {
        const st = await stageImg(extra.data_url, extra.name || 'image.png');
        if (st) extraRefs.push({ name: extra.name, blobId: st.blobId, mime: st.mime });
      }
      const keep = new Set(nextIds);
      persistedDraftBlobIds = [...keep];
      if (ver === draftVersion) {
        await opts.offlineCache.putDraft(FEEDBACK_DRAFT_KEY, {
          summary: next.summary,
          details: next.details,
          ...(next.destination ? { destination: next.destination } : {}),
          includeCapture: next.includeCapture,
          includeContext: next.includeContext,
          shotExpanded: next.shotExpanded,
          shapes: next.shapes as unknown as JsonValue,
          savedAtMs: next.savedAtMs,
          failedDraftOpId: nextFailedOpId,
          capture: captureRef,
          extraImages: extraRefs,
        }).catch(() => undefined);
      }
      for (const id of prevIds) {
        if (!keep.has(id)) await opts.offlineCache.releaseBlobPin(id, FEEDBACK_DRAFT_PIN).catch(() => undefined);
      }
    };
    draftPersistTail = draftPersistTail.then(run, run);
  };

  void opts.offlineCache.getDraft<JsonObject>(FEEDBACK_DRAFT_KEY).then(async (raw) => {
    if (opts.signal.aborted || !raw || typeof raw !== 'object' || Array.isArray(raw)) return;
    const blobIds: string[] = [];
    const capObj = raw['capture'] && typeof raw['capture'] === 'object' && !Array.isArray(raw['capture'])
      ? (raw['capture'] as Record<string, unknown>)
      : null;
    if (capObj && typeof capObj['blobId'] === 'string') blobIds.push(capObj['blobId']);
    const rawExtras = Array.isArray(raw['extraImages']) ? raw['extraImages'] : [];
    for (const ex of rawExtras) {
      if (ex && typeof ex === 'object' && !Array.isArray(ex)) {
        const bid = (ex as Record<string, unknown>)['blobId'];
        if (typeof bid === 'string') blobIds.push(bid);
      }
    }
    const savedAtMs = typeof raw['savedAtMs'] === 'number' ? raw['savedAtMs'] : 0;
    const savedFailedOpId = typeof raw['failedDraftOpId'] === 'string' ? raw['failedDraftOpId'] : null;
    if (!savedAtMs || Date.now() - savedAtMs > FEEDBACK_DRAFT_TTL_MS || (savedFailedOpId && committedOpIds.has(savedFailedOpId))) {
      await opts.offlineCache.deleteDraft(FEEDBACK_DRAFT_KEY).catch(() => undefined);
      for (const id of blobIds) await opts.offlineCache.releaseBlobPin(id, FEEDBACK_DRAFT_PIN).catch(() => undefined);
      return;
    }
    if (draftVersion !== 0) return;
    let capture: CapturedViewport | null = null;
    if (capObj && typeof capObj['blobId'] === 'string') {
      const rec = await opts.offlineCache.getBlob(capObj['blobId']).catch(() => null);
      if (rec) {
        capture = Object.freeze({
          dataUrl: await blobToBase64DataUrl(rec.data, typeof capObj['mime'] === 'string' ? capObj['mime'] : rec.mime),
          width: typeof capObj['width'] === 'number' ? capObj['width'] : 0,
          height: typeof capObj['height'] === 'number' ? capObj['height'] : 0,
          scale: typeof capObj['scale'] === 'number' ? capObj['scale'] : 1,
          maskedRects: Object.freeze([]),
        });
      }
    }
    const extraImages: FeedbackImagePayload[] = [];
    for (const ex of rawExtras) {
      if (!ex || typeof ex !== 'object' || Array.isArray(ex)) continue;
      const er = ex as Record<string, unknown>;
      if (typeof er['blobId'] !== 'string') continue;
      const rec = await opts.offlineCache.getBlob(er['blobId']).catch(() => null);
      if (rec) {
        extraImages.push({
          name: typeof er['name'] === 'string' ? er['name'] : 'image.png',
          data_url: await blobToBase64DataUrl(rec.data, typeof er['mime'] === 'string' ? er['mime'] : rec.mime),
        });
      }
    }
    if (opts.signal.aborted || draftVersion !== 0) return;
    if (savedFailedOpId && committedOpIds.has(savedFailedOpId)) {
      await opts.offlineCache.deleteDraft(FEEDBACK_DRAFT_KEY).catch(() => undefined);
      for (const id of blobIds) await opts.offlineCache.releaseBlobPin(id, FEEDBACK_DRAFT_PIN).catch(() => undefined);
      return;
    }
    persistedDraftBlobIds = [...new Set(blobIds)];
    const savedDest = normalizeFeedbackDestination(raw['destination']) ?? (savedFailedOpId ? 'impromptu' : undefined);
    draft = Object.freeze({
      summary: typeof raw['summary'] === 'string' ? raw['summary'] : '',
      details: typeof raw['details'] === 'string' ? raw['details'] : '',
      ...(savedDest ? { destination: savedDest } : {}),
      includeCapture: raw['includeCapture'] === true && capture !== null,
      includeContext: raw['includeContext'] !== false,
      shotExpanded: raw['shotExpanded'] === true,
      capture,
      shapes: Object.freeze(Array.isArray(raw['shapes']) ? (raw['shapes'] as unknown as AnnotatorShape[]) : []),
      extraImages: Object.freeze(extraImages),
      savedAtMs,
    });
    failedDraftOpId = typeof raw['failedDraftOpId'] === 'string' ? raw['failedDraftOpId'] : null;
  }).catch(() => undefined);

  const draftFromRequest = (req: FeedbackSubmitRequest): FeedbackTransientDraft => {
    const first = req.images[0];
    return Object.freeze({
      summary: req.title,
      details: req.body,
      destination: 'impromptu',
      includeCapture: Boolean(first),
      includeContext: req.context !== null,
      shotExpanded: false,
      capture: first ? Object.freeze({ dataUrl: first.data_url, width: 0, height: 0, scale: 1, maskedRects: Object.freeze([]) }) : null,
      shapes: Object.freeze([]),
      extraImages: Object.freeze(req.images.slice(1)),
      savedAtMs: Date.now(),
    });
  };

  const workingToasts = createWorkingToasts(doc, opts.signal);
  const pendingSendToasts = new Map<string, ImpToast | null>();
  const takeSendToast = (opId: string): ImpToast | null => {
    const wt = pendingSendToasts.get(opId) ?? null;
    pendingSendToasts.delete(opId);
    return wt;
  };

  const dequeueByOpId = (opId: string): void => {
    workingToasts.dismiss(takeSendToast(opId));
    recoveryDrafts.delete(opId);
    notifiedQueued.delete(opId);
    const entry = opts.state.outbox.peek().find((e) => e.clientOpId === opId);
    if (!entry) return;
    if (entry.status === 'queued' && entry.attempts === 0 && !entry.needsProbe) {
      void opts.state.cancelQueued(opId).catch(() => undefined);
    } else if (entry.status === 'failed' || entry.status === 'unknown') {
      opts.state.dismissOp(opId);
    }
  };

  const afterExit = (opId: string, fn: () => void): void => {
    const p = exitPromises.get(opId);
    if (!p) {
      fn();
      return;
    }
    void p.then(fn, fn);
  };

  const reportSendFailure = (
    rawMessage: string,
    opId: string,
    recoveryDraft: FeedbackTransientDraft,
  ): void => {
    const wt = takeSendToast(opId);
    const saved = Object.freeze({ ...recoveryDraft, savedAtMs: Date.now() });
    if (draft === null) {
      persistActiveDraft(saved, opId);
    }
    if (opts.signal.aborted) {
      workingToasts.dismiss(wt);
      return;
    }
    const trimmed = rawMessage.trim().replace(/[.!?]+$/, '');
    const detail = trimmed ? `${trimmed}. Draft saved.` : 'Draft saved.';
    workingToasts.settle(wt, {
      title: 'Feedback failed to send',
      description: detail,
      tone: 'danger',
      durationMs: 8000,
      action: {
        label: 'Reopen',
        onAction: () => {
          dequeueByOpId(opId);
          void openDialog(true, saved, opId);
        },
      },
    });
  };

  const reportQueuedOffline = (opId: string, recoveryDraft: FeedbackTransientDraft): void => {
    const wt = takeSendToast(opId);
    if (notifiedQueued.has(opId)) {
      workingToasts.dismiss(wt);
      return;
    }
    notifiedQueued.add(opId);
    persistActiveDraft(recoveryDraft, opId);
    if (opts.signal.aborted) {
      workingToasts.dismiss(wt);
      return;
    }
    const live = opts.state.sync.peek().phase === 'live';
    workingToasts.settle(wt, {
      title: live ? 'Feedback queued' : 'Feedback queued offline',
      description: live ? 'Will retry automatically.' : 'Will submit automatically on reconnect.',
      tone: 'warn',
      durationMs: 5000,
      action: {
        label: 'Reopen',
        onAction: () => {
          void openDialog(true, recoveryDraft, opId);
        },
      },
    });
  };

  opts.state.registerActionExecutor(
    ACTION_FEEDBACK_SUBMIT,
    createFeedbackSubmitExecutor({
      submit: opts.submit,
      getLastSeq: () => opts.state.sync.peek().lastSeq,
      onCommitted: (opId, outcome) => {
        committedOpIds.add(opId);
        recoveryDrafts.delete(opId);
        notifiedQueued.delete(opId);
        if (failedDraftOpId === opId) persistActiveDraft(null, null);
        afterExit(opId, () => {
          exitPromises.delete(opId);
          const wt = takeSendToast(opId);
          if (opts.signal.aborted) {
            workingToasts.dismiss(wt);
            return;
          }
          workingToasts.settle(wt, {
            title: `Feedback submitted \u00b7 ${outcome.id}`,
            tone: 'ok',
            durationMs: 4000,
          });
        });
      },
      onRetryable: (opId, req) => {
        if (opts.signal.aborted) {
          workingToasts.dismiss(takeSendToast(opId));
          return;
        }
        const rec = recoveryDrafts.get(opId) ?? draftFromRequest(req);
        recoveryDrafts.set(opId, rec);
        afterExit(opId, () => reportQueuedOffline(opId, rec));
      },
      onFailed: (opId, message, req) => {
        const rec = recoveryDrafts.get(opId) ?? (req ? draftFromRequest(req) : null);
        recoveryDrafts.delete(opId);
        notifiedQueued.delete(opId);
        afterExit(opId, () => {
          exitPromises.delete(opId);
          if (rec) reportSendFailure(message, opId, rec);
          else {
            const wt = takeSendToast(opId);
            if (!opts.signal.aborted) {
              workingToasts.settle(wt, { title: 'Feedback failed to send', description: message, tone: 'danger', durationMs: 8000 });
            } else {
              workingToasts.dismiss(wt);
            }
          }
        });
      },
    }),
    opts.signal,
  );

  effect(() => {
    const ob = opts.state.outbox.value;
    if (enqueuedOpIds.size === 0 || opts.signal.aborted) return;
    for (const opId of [...enqueuedOpIds]) {
      const hit = ob.find((e) => e.clientOpId === opId);
      if (hit && (hit.status === 'inflight' || hit.attempts > 0 || hit.needsProbe)) sentOpIds.add(opId);
      if (hit && (hit.status === 'queued' || hit.status === 'inflight')) continue;
      enqueuedOpIds.delete(opId);
      const wasSent = sentOpIds.delete(opId);
      if (hit?.status === 'unknown') {
        const wt = takeSendToast(opId);
        if (wt) workingToasts.settle(wt, { title: 'Feedback needs review', description: 'Check Sync & Queue before retrying.', tone: 'warn', durationMs: 6000 });
        continue;
      }
      if ((!hit || hit.status === 'acked') && !committedOpIds.has(opId)) {
        const acked = hit?.status === 'acked' || (wasSent && opts.state.sync.peek().phase === 'live');
        recoveryDrafts.delete(opId);
        notifiedQueued.delete(opId);
        if (acked && failedDraftOpId === opId) persistActiveDraft(null, null);
        const wt = takeSendToast(opId);
        if (wt) {
          if (acked) workingToasts.settle(wt, { title: 'Feedback submitted', tone: 'ok', durationMs: 4000 });
          else workingToasts.dismiss(wt);
        }
      }
    }
  }, { signal: opts.signal });

  const submitInBackground = async (job: PendingFeedbackSend): Promise<void> => {
    workingToasts.dismiss(takeSendToast(job.clientOpId));
    const shortTitle = job.title.length > 64 ? `${job.title.slice(0, 61)}\u2026` : job.title;
    pendingSendToasts.set(job.clientOpId, workingToasts.open('Sending feedback\u2026', shortTitle || undefined));
    const hasMedia = Boolean(job.capture || job.capturePromise || job.extraImages.length > 0);
    if (hasMedia) setPreparing(job.clientOpId, true);
    const images: FeedbackImagePayload[] = [];
    let recoveryDraft = job.recoveryDraft;
    try {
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
              annotatorLoadOpts,
            );
          } finally {
            job.releaseDialog();
          }
          if (opts.signal.aborted) return;
          if (!flattened.ok) {
            // Fail closed whenever the user drew annotations (especially `redact`): never upload the
            // un-annotated capture; preserve the exact draft + shapes and offer one-tap Reopen.
            reportSendFailure(flattened.message, job.clientOpId, recoveryDraft);
            return;
          }
          images.push({ name: 'viewport.png', data_url: flattened.dataUrl });
        } else {
          // Yield one paint frame so the compositor exit commits immediately without contention.
          await nextPaintFrame(doc);
          if (opts.signal.aborted) return;
          images.push({ name: 'viewport.png', data_url: job.capture.dataUrl });
        }
      } else if (job.capturePromise) {
        await nextPaintFrame(doc);
        const resolved = await job.capturePromise;
        if (opts.signal.aborted) return;
        if (resolved) {
          images.push({ name: 'viewport.png', data_url: resolved.dataUrl });
          recoveryDraft = Object.freeze({ ...recoveryDraft, includeCapture: true, capture: resolved });
        }
      } else if (job.extraImages.length > 0) {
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

      recoveryDrafts.set(job.clientOpId, recoveryDraft);
      exitPromises.set(job.clientOpId, job.exitPromise);
      try {
        await enqueueFeedbackSubmit({ state: opts.state, cache: opts.offlineCache, req });
        if (opts.state.outbox.peek().some((e) => e.clientOpId === job.clientOpId && (e.status === 'queued' || e.status === 'inflight'))) {
          enqueuedOpIds.add(job.clientOpId);
        }
      } catch (err) {
        recoveryDrafts.delete(job.clientOpId);
        exitPromises.delete(job.clientOpId);
        setPreparing(job.clientOpId, false);
        await job.exitPromise;
        if (opts.signal.aborted) return;
        reportSendFailure(
          err instanceof Error && err.message ? err.message : 'Could not save feedback.',
          job.clientOpId,
          recoveryDraft,
        );
        return;
      }
    } finally {
      if (hasMedia) setPreparing(job.clientOpId, false);
    }
    await job.exitPromise;
    if (opts.signal.aborted) return;
    const stillQueued = opts.state.outbox.peek().some(
      (e) => e.clientOpId === job.clientOpId && e.status === 'queued',
    );
    if (stillQueued && opts.state.sync.peek().phase !== 'live') {
      reportQueuedOffline(job.clientOpId, recoveryDraft);
    }
  };

  const flushQueue = async (): Promise<void> => {
    if (opts.signal.aborted || queuedCount.peek() === 0) return;
    opts.state.retryNow();
  };

  const restoreFromOutbox = async (entry: OutboxEntry, rOpts?: { readonly open?: boolean }): Promise<boolean> => {
    if (opts.signal.aborted || entry.action?.kind !== ACTION_FEEDBACK_SUBMIT) return false;
    const p = entry.action.payload;
    let rec = recoveryDrafts.get(entry.clientOpId) ?? null;
    if (rec) {
      const nextSummary = typeof p['title'] === 'string' ? p['title'] : rec.summary;
      const nextDetails = typeof p['body'] === 'string' ? p['body'] : rec.details;
      if (nextSummary !== rec.summary || nextDetails !== rec.details) {
        rec = Object.freeze({ ...rec, summary: nextSummary, details: nextDetails, savedAtMs: Date.now() });
      }
    } else {
      const title = typeof p['title'] === 'string' ? p['title'] : '';
      const body = typeof p['body'] === 'string' ? p['body'] : '';
      const images: FeedbackImagePayload[] = [];
      const rawImgs = Array.isArray(p['images']) ? p['images'] : [];
      for (const it of rawImgs) {
        if (!it || typeof it !== 'object' || Array.isArray(it)) continue;
        const r = it as Record<string, unknown>;
        const blobId = typeof r['blobId'] === 'string' ? r['blobId'] : '';
        if (!BLOB_ID_RE.test(blobId)) continue;
        const stored = await opts.offlineCache.getBlob(blobId).catch(() => null);
        if (!stored) continue;
        const mime = typeof r['mime'] === 'string' ? r['mime'] : stored.mime;
        const name = typeof r['name'] === 'string' && r['name'] ? r['name'] : stored.filename || 'screenshot.png';
        try {
          images.push({ name, data_url: await blobToBase64DataUrl(stored.data, mime) });
        } catch { /* skip unreadable blob */ }
      }
      const first = images[0];
      rec = Object.freeze({
        summary: title,
        details: body,
        destination: 'impromptu',
        includeCapture: Boolean(first),
        includeContext: p['context'] !== null && p['context'] !== undefined,
        shotExpanded: false,
        capture: first ? Object.freeze({ dataUrl: first.data_url, width: 0, height: 0, scale: 1, maskedRects: Object.freeze([]) }) : null,
        shapes: Object.freeze([]),
        extraImages: Object.freeze(images.slice(1)),
        savedAtMs: Date.now(),
      });
    }
    workingToasts.dismiss(takeSendToast(entry.clientOpId));
    recoveryDrafts.delete(entry.clientOpId);
    notifiedQueued.delete(entry.clientOpId);
    persistActiveDraft(rec, null);
    await draftPersistTail;
    if (rOpts?.open) {
      await openDialog(true, rec, undefined, null);
    }
    return true;
  };

  const clearDraft = async (): Promise<void> => {
    workingToasts.clear();
    pendingSendToasts.clear();
    recoveryDrafts.clear();
    persistActiveDraft(null, null);
    await draftPersistTail;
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
    if (openingSync || isOpening.peek()) return true;
    // Guard re-entrancy without flipping `isOpening` (which writes `aria-busy` and would dirty
    // layout right before the read-only pre-dialog viewport snapshot).
    openingSync = true;
    const releasePopoverHold = holdAutoPopovers(doc);
    let keepPopoverHold = false;

    let prevActive: HTMLElement | null = null;
    let opener: HTMLElement | null = null;
    let context: FeedbackContextPayload;
    let preparedDraft: FeedbackTransientDraft | null = null;
    let consumedFailedOpId: string | null = null;
    let wantCapture = false;
    let captured: CapturedViewport | null = null;
    let pendingSnap: ViewportCaptureSnapshot | null = null;
    try {
      prevActive = doc.activeElement instanceof HTMLElement ? doc.activeElement : null;
      opener = explicitTrigger && explicitTrigger.isConnected ? explicitTrigger : prevActive;
      context = buildFeedbackContext(doc, opts);
      const validDraft =
        draft && Date.now() - draft.savedAtMs <= FEEDBACK_DRAFT_TTL_MS ? draft : null;
      if (!validDraft && draft !== null) {
        persistActiveDraft(null, null);
      }
      preparedDraft =
        explicitDraft ??
        ((restoreDraft || failedDraftOpId !== null) && validDraft !== null ? validDraft : null);
      consumedFailedOpId =
        explicitOpId ?? (preparedDraft !== null && failedDraftOpId !== null ? failedDraftOpId : null);
      if (consumedFailedOpId !== null) {
        dequeueByOpId(consumedFailedOpId);
        if (failedDraftOpId === consumedFailedOpId) {
          persistActiveDraft(null, null);
        }
      }

      // Take only the lightweight visible-DOM snapshot strictly BEFORE mounting the dialog, scrim,
      // or blurring focused controls; rasterization/PNG encoding runs after the modal paints.
      wantCapture = preparedDraft !== null
        ? preparedDraft.includeCapture
        : opts.defaultIncludeScreenshot.peek();
      if (preparedDraft !== null) {
        captured = preparedDraft.capture;
      } else if (wantCapture) {
        pendingSnap = snapshotViewportForCapture(doc);
      }

      defineField();
      defineIcon();
      defineInput();
      defineTextarea();
      defineCheckbox();
      defineButton();
      defineBadge();
      keepPopoverHold = !opts.signal.aborted && !activeDialog?.open && opts.enabled.peek();
    } finally {
      openingSync = false;
      if (!keepPopoverHold) releasePopoverHold();
    }
    if (!keepPopoverHold) return false;
    opts.signal.addEventListener('abort', releasePopoverHold, { once: true });
    const chosenDraft = preparedDraft;
    const useSaved = chosenDraft !== null;
    const myCaptureSeq = ++latestCaptureSeq;
    lastCapture.value = captured;

    const dialogAc = new AbortController();
    opts.signal.addEventListener('abort', () => dialogAc.abort(), { once: true, signal: dialogAc.signal });
    const dlg = doc.createElement('imp-dialog') as ImpDialog;
    dlg.id = FEEDBACK_DIALOG_ID;
    dlg.title = 'Send Feedback';
    dlg.size = 'lg';
    dlg.dataset['widget'] = 'workbench.feedback';
    dlg.setAttribute('data-imp-preserve-overlays', '');

    const form = doc.createElement('div');
    form.className = 'imp-wb-fb-form';
    attachKeyboardScrollAnchor(form, { signal: dialogAc.signal });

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
    let annotatorLoadFailed = false;
    let activeTool: AnnotatorTool = 'box';
    let panMode = false;
    let spaceHeld = false;
    let viewState: FeedbackZoomState = { zoom: FEEDBACK_ZOOM_MIN, panX: 0, panY: 0 };
    let activeSwatchIdx = 0;
    let activeCapture: CapturedViewport | null = wantCapture ? captured : null;
    let capturePending = pendingSnap !== null;
    let captureAc: AbortController | null = null;
    let capturePromise: Promise<CapturedViewport | null> | null = null;
    let captureKeptForSubmit = false;
    const cancelPendingCapture = (): void => {
      if (!capturePending && !captureAc) return;
      capturePending = false;
      capturePromise = null;
      const ac = captureAc;
      captureAc = null;
      ac?.abort();
    };
    let includeCapture = activeCapture !== null || capturePending;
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

    // Dual-destination picker: GitHub Issue (default) vs local Impromptu Store (self-solve).
    const routing = resolveFeedbackRoutingConfig(doc, {
      defaultDestination: opts.defaultDestination,
      githubRepo: opts.githubRepo,
    });
    let destination: FeedbackDestination =
      useSaved && chosenDraft.destination ? chosenDraft.destination : routing.defaultDestination;

    const destWrap = doc.createElement('div');
    destWrap.className = 'imp-wb-fb-dest';
    destWrap.dataset['part'] = 'destination';
    const destHdr = doc.createElement('div');
    destHdr.className = 'imp-wb-fb-dest-hdr';
    const destLabel = doc.createElement('span');
    destLabel.className = 'imp-wb-fb-dest-label';
    destLabel.id = `workbench-feedback-dest-label-${++destLabelSeq}`;
    destLabel.textContent = 'Send to';
    const destHint = doc.createElement('span');
    destHint.className = 'imp-wb-fb-dest-hint';
    destHint.dataset['part'] = 'destination-hint';
    destHdr.append(destLabel, destHint);

    const destGroup = doc.createElement('div');
    destGroup.className = 'imp-wb-fb-dest-group';
    destGroup.setAttribute('role', 'radiogroup');
    destGroup.setAttribute('aria-labelledby', destLabel.id);
    const makeDestBtn = (value: FeedbackDestination, label: string): HTMLButtonElement => {
      const btn = doc.createElement('button');
      btn.type = 'button';
      btn.className = 'imp-wb-fb-dest-btn';
      btn.setAttribute('role', 'radio');
      btn.dataset['action'] = 'select-destination';
      btn.dataset['destination'] = value;
      btn.textContent = label;
      return btn;
    };
    const ghDestBtn = makeDestBtn('github', 'GitHub Issue');
    const impDestBtn = makeDestBtn('impromptu', 'Impromptu (self-solve)');
    destGroup.append(ghDestBtn, impDestBtn);
    destWrap.append(destHdr, destGroup);

    // Post-submit confirmation card for GitHub Issues (always keeps fallback link + screenshot actions).
    const ghReadyEl = doc.createElement('div');
    ghReadyEl.className = 'imp-wb-fb-gh-ready';
    ghReadyEl.dataset['part'] = 'github-ready';
    ghReadyEl.setAttribute('role', 'status');
    ghReadyEl.setAttribute('aria-live', 'polite');
    ghReadyEl.hidden = true;
    const ghReadyTitle = doc.createElement('div');
    ghReadyTitle.className = 'imp-wb-fb-gh-title';
    ghReadyTitle.dataset['part'] = 'github-ready-title';
    const ghReadyNote = doc.createElement('div');
    ghReadyNote.className = 'imp-wb-fb-gh-note';
    ghReadyNote.dataset['part'] = 'github-ready-note';
    const ghReadyShot = doc.createElement('div');
    ghReadyShot.className = 'imp-wb-fb-gh-shot';
    ghReadyShot.dataset['part'] = 'github-screenshot-status';
    ghReadyShot.hidden = true;
    const ghReadyActions = doc.createElement('div');
    ghReadyActions.className = 'imp-wb-fb-gh-actions';
    const ghOpenLink = doc.createElement('a');
    ghOpenLink.className = 'imp-wb-fb-gh-link';
    ghOpenLink.target = '_blank';
    ghOpenLink.rel = 'noopener noreferrer';
    ghOpenLink.dataset['action'] = 'open-github-issue';
    ghOpenLink.textContent = 'Open GitHub issue';
    const ghCopyBtn = doc.createElement('imp-button') as ImpButton;
    ghCopyBtn.size = 'sm';
    ghCopyBtn.variant = 'secondary';
    ghCopyBtn.dataset['action'] = 'copy-screenshot';
    ghCopyBtn.textContent = 'Copy image';
    ghCopyBtn.hidden = true;
    const ghDownloadLink = doc.createElement('a');
    ghDownloadLink.className = 'imp-wb-fb-gh-link imp-wb-fb-gh-link-secondary';
    ghDownloadLink.dataset['action'] = 'download-screenshot';
    ghDownloadLink.textContent = 'Download PNG';
    ghDownloadLink.hidden = true;
    const ghDoneBtn = doc.createElement('imp-button') as ImpButton;
    ghDoneBtn.size = 'sm';
    ghDoneBtn.variant = 'ghost';
    ghDoneBtn.dataset['action'] = 'done-github-issue';
    ghDoneBtn.textContent = 'Done';
    ghReadyActions.append(ghOpenLink, ghCopyBtn, ghDownloadLink, ghDoneBtn);
    ghReadyEl.append(ghReadyTitle, ghReadyNote, ghReadyShot, ghReadyActions);

    let ghSubmitSeq = 0;
    let ghLastUrl = '';
    let ghLastSummary = '';
    let ghLastDetails = '';
    let ghShotBlob: Blob | null = null;
    let ghDownloadUrl: string | null = null;
    const revokeGhDownloadUrl = (): void => {
      if (!ghDownloadUrl) return;
      URL.revokeObjectURL(ghDownloadUrl);
      ghDownloadUrl = null;
    };
    dialogAc.signal.addEventListener('abort', revokeGhDownloadUrl, { once: true });

    const clearGhReady = (resetSubmitted = true): void => {
      if (ghReadyEl.hidden && !ghDownloadUrl && !ghShotBlob) return;
      ghSubmitSeq += 1;
      ghLastUrl = '';
      ghShotBlob = null;
      revokeGhDownloadUrl();
      ghReadyEl.hidden = true;
      delete ghReadyEl.dataset['tone'];
      ghReadyShot.hidden = true;
      ghReadyShot.textContent = '';
      delete ghReadyShot.dataset['state'];
      ghCopyBtn.hidden = true;
      ghDownloadLink.hidden = true;
      ghDownloadLink.removeAttribute('href');
      ghOpenLink.removeAttribute('href');
      if (resetSubmitted && !submitting) submitted = false;
    };

    const getClipboardDeps = (): PngClipboardDeps => {
      const win = doc.defaultView;
      return {
        clipboard: win?.navigator?.clipboard ?? null,
        ClipboardItemCtor: (win as (Window & { ClipboardItem?: PngClipboardDeps['ClipboardItemCtor'] }) | null)?.ClipboardItem,
      };
    };

    ghCopyBtn.addEventListener('imp-action', () => {
      const blob = ghShotBlob;
      if (!blob) return;
      const seq = ghSubmitSeq;
      void copyPngToClipboard(blob, getClipboardDeps()).then((ok) => {
        if (seq !== ghSubmitSeq || dialogAc.signal.aborted) return;
        ghReadyShot.hidden = false;
        ghReadyShot.dataset['state'] = ok ? 'copied' : 'fallback';
        ghReadyShot.textContent = ok
          ? GITHUB_SCREENSHOT_COPIED_MSG
          : 'Clipboard blocked \u2014 use Download PNG to attach the screenshot.';
      });
    }, { signal: dialogAc.signal });

    ghDoneBtn.addEventListener('imp-action', () => {
      if (!dlg.open) return;
      submitted = true;
      dlg.close('close-button');
    }, { signal: dialogAc.signal });

    const syncDestUi = (): void => {
      const isGh = destination === 'github';
      const hasAnyImage =
        (includeCapture && (activeCapture !== null || capturePending)) || extraImages.length > 0;
      dlg.dataset['destination'] = destination;
      ghDestBtn.setAttribute('aria-checked', isGh ? 'true' : 'false');
      ghDestBtn.tabIndex = isGh ? 0 : -1;
      impDestBtn.setAttribute('aria-checked', isGh ? 'false' : 'true');
      impDestBtn.tabIndex = isGh ? -1 : 0;
      if (isGh) {
        destHint.textContent = hasAnyImage
          ? `${routing.githubRepo} \u00b7 copies screenshot`
          : routing.githubRepo;
        destHint.title = `Opens a pre-filled issue on github.com/${routing.githubRepo}`;
      } else {
        destHint.textContent = 'This instance';
        destHint.title = 'Submits to your local Impromptu Store for agents to solve';
      }
    };

    const setDestination = (next: FeedbackDestination, focusBtn = false): void => {
      if (submitting) return;
      if (destination !== next) {
        destination = next;
        clearGhReady(true);
        syncDestUi();
      }
      if (focusBtn) (next === 'github' ? ghDestBtn : impDestBtn).focus();
    };
    ghDestBtn.addEventListener('click', () => setDestination('github'), { signal: dialogAc.signal });
    impDestBtn.addEventListener('click', () => setDestination('impromptu'), { signal: dialogAc.signal });
    destGroup.addEventListener('keydown', (ev: KeyboardEvent) => {
      if (ev.key === 'ArrowLeft' || ev.key === 'ArrowRight' || ev.key === 'ArrowUp' || ev.key === 'ArrowDown') {
        ev.preventDefault();
        setDestination(destination === 'github' ? 'impromptu' : 'github', true);
      }
    }, { signal: dialogAc.signal });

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

    // Keep visually hidden (not display:none/inert) so iOS WKWebView & Safari reliably present
    // the photo/file picker and deliver change/cancel events (matching omnibox.ts).
    const fileInput = doc.createElement('input');
    fileInput.type = 'file';
    fileInput.accept = 'image/png,image/jpeg,image/webp,image/gif';
    fileInput.multiple = true;
    fileInput.className = 'imp-wb-fb-file-input';
    fileInput.tabIndex = -1;
    fileInput.setAttribute('aria-hidden', 'true');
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
      syncZoomUi();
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

    const zoomItems = doc.createElement('div');
    zoomItems.className = 'imp-wb-fb-zoom-items';
    zoomItems.append(panBtn, zoomControls);

    const zoomPopover = doc.createElement('imp-popover') as ImpPopover;
    zoomPopover.id = `${shotBodyId}-zoom`;
    zoomPopover.className = 'imp-wb-fb-zoom-popover';
    zoomPopover.trigger = 'manual';
    zoomPopover.placement = 'top-end';
    zoomPopover.setAttribute('aria-label', 'Zoom and pan controls');

    const zoomToggleBtn = doc.createElement('imp-button') as ImpButton;
    zoomToggleBtn.size = 'sm';
    zoomToggleBtn.variant = 'outline';
    zoomToggleBtn.className = 'imp-wb-fb-zoom-toggle';
    zoomToggleBtn.dataset['action'] = 'toggle-zoom';
    zoomToggleBtn.setAttribute('aria-haspopup', 'true');
    zoomToggleBtn.setAttribute('aria-controls', zoomPopover.id);
    zoomToggleBtn.setAttribute('aria-expanded', 'false');
    const zoomToggleIcon = makeIcon(doc, 'pan', 'imp-wb-fb-zoom-toggle-icon');
    zoomToggleIcon.toggleAttribute('hidden', true);
    const zoomToggleLabel = doc.createElement('span');
    zoomToggleLabel.className = 'imp-wb-fb-zoom-toggle-label';
    zoomToggleLabel.textContent = '100%';
    zoomToggleBtn.append(zoomToggleIcon, zoomToggleLabel);
    zoomPopover.anchor = zoomToggleBtn;
    zoomToggleBtn.addEventListener('imp-action', () => {
      if (!zoomToggleBtn.disabled) zoomPopover.toggle(zoomToggleBtn);
    });
    zoomPopover.addEventListener('imp-open-change', (ev: Event) => {
      ev.stopPropagation();
      zoomToggleBtn.setAttribute('aria-expanded', zoomPopover.open ? 'true' : 'false');
    });
    zoomPopover.addEventListener('imp-close', (ev: Event) => ev.stopPropagation());

    zoomRow.append(zoomToggleBtn, zoomItems);
    const wideToolbarMql = doc.defaultView?.matchMedia?.(FEEDBACK_WIDE_TOOLBAR_MEDIA) ?? null;
    const syncZoomLayout = (): void => {
      const wide = wideToolbarMql ? wideToolbarMql.matches : true;
      zoomToggleBtn.hidden = wide;
      if (wide) {
        if (zoomPopover.open) zoomPopover.hide();
        if (zoomItems.parentElement !== zoomRow) zoomRow.append(zoomItems);
      } else if (zoomItems.parentElement !== zoomPopover) {
        zoomPopover.append(zoomItems);
      }
    };
    syncZoomLayout();
    wideToolbarMql?.addEventListener('change', syncZoomLayout, { signal: dialogAc.signal });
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
      const zoomState = panMode ? `${pct}%, pan active` : (zoomed ? `${pct}%` : '100%, fit');
      zoomToggleLabel.textContent = `${pct}%`;
      zoomToggleLabel.hidden = panMode;
      zoomToggleIcon.toggleAttribute('hidden', !panMode);
      zoomToggleBtn.dataset['active'] = panMode || zoomed ? 'true' : 'false';
      zoomToggleBtn.setAttribute('aria-label', `Zoom and pan (${zoomState})`);
      zoomToggleBtn.title = `Zoom and pan (${zoomState})`;
      zoomToggleBtn.disabled = !hasShot;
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
      if (!includeCapture || !activeCapture || !annotator) return;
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

    const EMPTY_SHOT_TEXT = 'No screenshot attached. Retake the viewport, attach an image, or drop one here.';
    const emptyShot = doc.createElement('div');
    emptyShot.className = 'imp-wb-fb-empty';
    emptyShot.dataset['part'] = 'empty-shot';
    emptyShot.textContent = EMPTY_SHOT_TEXT;

    // Defer connecting the collapsed toolbar/popover custom elements until first expand.
    let shotBodyMounted = false;
    shotCard.append(shotHeader, shotBody);

    const activeMarkCount = (): number =>
      annotator ? annotator.annotations.length : pendingSavedShapes.length;

    const syncShotUi = (): void => {
      const hasShot = includeCapture && activeCapture !== null;
      const isCapturing = includeCapture && capturePending && !hasShot;
      const count = hasShot ? activeMarkCount() : 0;
      if (shotExpanded && !shotBodyMounted) {
        shotBodyMounted = true;
        shotBody.append(toolbarWrap, zoomPopover, stage, emptyShot);
      }
      shotLabel.textContent = formatShotLabel(hasShot, count, isCapturing);
      shotToggle.setAttribute('aria-expanded', shotExpanded ? 'true' : 'false');
      shotCard.dataset['expanded'] = shotExpanded ? 'true' : 'false';
      shotCard.dataset['hasShot'] = hasShot ? 'true' : 'false';
      if (isCapturing) shotCard.dataset['capturing'] = 'true';
      else delete shotCard.dataset['capturing'];
      dlg.dataset['shotExpanded'] = shotExpanded && hasShot ? 'true' : 'false';
      shotBody.hidden = !shotExpanded;
      removeShotBtn.hidden = !hasShot && !isCapturing;
      toolbarWrap.hidden = !hasShot || annotatorLoadFailed;
      toolsRow.hidden = !hasShot || annotatorLoadFailed;
      zoomRow.hidden = !hasShot || annotatorLoadFailed;
      if ((!shotExpanded || !hasShot || annotatorLoadFailed) && zoomPopover.open) zoomPopover.hide();
      stage.hidden = !hasShot;
      emptyShot.hidden = hasShot;
      emptyShot.textContent = isCapturing ? 'Capturing screenshot\u2026' : EMPTY_SHOT_TEXT;
      undoBtn.disabled = !hasShot || !(annotator?.canUndo ?? false);
      clearBtn.disabled = !hasShot || count === 0;
      syncZoomUi();
      syncDestUi();
    };

    const setErr = (msg: string, invalidSummary = false): void => {
      errEl.textContent = msg;
      errEl.hidden = msg.length === 0;
      summaryInput.invalid = invalidSummary;
    };

    const onSummaryInput = (): void => {
      if (summaryInput.invalid && summaryInput.value.trim().length > 0) {
        setErr('');
      }
      if (!ghReadyEl.hidden && summaryInput.value !== ghLastSummary) {
        clearGhReady(true);
      }
      syncSendState();
    };
    const onDetailsInput = (): void => {
      if (!ghReadyEl.hidden && detailsInput.value !== ghLastDetails) {
        clearGhReady(true);
      }
    };
    summaryInput.addEventListener('input', onSummaryInput, { signal: dialogAc.signal });
    summaryInput.addEventListener('imp-input', onSummaryInput, { signal: dialogAc.signal });
    summaryInput.addEventListener('change', onSummaryInput, { signal: dialogAc.signal });
    detailsInput.addEventListener('input', onDetailsInput, { signal: dialogAc.signal });
    detailsInput.addEventListener('imp-input', onDetailsInput, { signal: dialogAc.signal });

    const renderAnnotatorFallback = (
      dataUrl: string,
      shapes: readonly AnnotatorShape[],
      resetHistory: boolean,
    ): void => {
      const box = doc.createElement('div');
      box.className = 'imp-wb-fb-fallback';
      box.dataset['part'] = 'annotator-fallback';
      if (RASTER_PREVIEW_RE.test(dataUrl)) {
        const preview = doc.createElement('img');
        preview.className = 'imp-wb-fb-fallback-img';
        preview.alt = 'Captured screenshot preview (unannotated)';
        preview.decoding = 'async';
        preview.style.aspectRatio = '16 / 10';
        preview.src = dataUrl;
        box.append(preview);
      }
      const bar = doc.createElement('div');
      bar.className = 'imp-wb-fb-fallback-bar';
      const msg = doc.createElement('span');
      msg.className = 'imp-wb-fb-fallback-msg';
      msg.textContent = shapes.length > 0
        ? 'Annotation tools unavailable. Retry to keep saved marks.'
        : 'Annotation tools unavailable. Screenshot stays attached as-is.';
      const retryBtn = doc.createElement('imp-button') as ImpButton;
      retryBtn.size = 'sm';
      retryBtn.variant = 'outline';
      retryBtn.dataset['action'] = 'retry-annotator';
      retryBtn.textContent = 'Retry';
      retryBtn.addEventListener('click', () => {
        if (!includeCapture || !activeCapture) return;
        retryBtn.loading = true;
        retryBtn.disabled = true;
        mountAnnotatorSafe(activeCapture.dataUrl, pendingSavedShapes, resetHistory || annotator === null);
      });
      bar.append(msg, retryBtn);
      box.append(bar);
      stage.replaceChildren(box);
    };

    const handleAnnotatorFailure = (
      err: unknown,
      dataUrl: string,
      shapes: readonly AnnotatorShape[],
      resetHistory: boolean,
    ): void => {
      if (!dlg.isConnected || !includeCapture || !activeCapture) return;
      if (shapes.length > 0 && pendingSavedShapes.length === 0) {
        pendingSavedShapes = [...shapes];
      }
      annotator = null;
      annotatorLoadFailed = true;
      resetViewport();
      setPanMode(false);
      const detail = err instanceof Error ? err.message : String(err ?? 'unknown error');
      const diag = scrubSecrets(`feedback annotator load failed: ${detail}`).slice(0, 512);
      opts.onError?.(diag);
      context = Object.freeze({
        ...context,
        recent_errors: Object.freeze([...context.recent_errors, diag].slice(-25)),
      });
      renderAnnotatorFallback(dataUrl, shapes, resetHistory);
      syncShotUi();
      setErr(
        shapes.length > 0
          ? 'Screenshot annotator failed to load. Retry to apply saved annotations, or remove the screenshot.'
          : 'Screenshot annotator failed to load. Retry, or send feedback with the unannotated screenshot.',
      );
    };

    let replayingInitialShapes = false;
    const mountAnnotator = async (
      src: string,
      initialShapes: readonly AnnotatorShape[] = [],
      resetHistory = false,
      seq = ++mountSeq,
    ): Promise<void> => {
      if (annotatorLoadFailed) setErr('');
      const mod = await lazyLoadAnnotator(doc, opts.annotatorCssUrl, annotatorLoadOpts);
      if (seq !== mountSeq || !dlg.isConnected) return;
      annotatorLoadFailed = false;
      if (!annotator || resetHistory) {
        const el = doc.createElement(mod.IMP_CANVAS_ANNOTATOR_TAG) as ImpCanvasAnnotator;
        el.setAttribute('data-fit-stage', '');
        el.tool = activeTool;
        el.color = resolveActiveColor();
        el.setAttribute('aria-label', 'Annotate feedback screenshot');
        el.addEventListener('imp-change', () => {
          if (!replayingInitialShapes) clearGhReady(true);
          syncShotUi();
        });
        el.addEventListener('imp-load', () => {
          resetViewport();
          syncShotUi();
        });
        el.addEventListener('imp-error', (ev: Event) => {
          if (annotator !== el || !dlg.isConnected || !includeCapture || !activeCapture) return;
          const msg = (ev as CustomEvent<{ readonly message?: string }>).detail?.message || 'Failed to load image';
          const saved = el.annotations.length > 0 ? [...el.annotations] : pendingSavedShapes;
          handleAnnotatorFailure(new Error(msg), activeCapture.dataUrl, saved, true);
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
      if (!annotator) return;
      replayingInitialShapes = true;
      try {
        for (const s of initialShapes) annotator.addShape(s);
      } finally {
        replayingInitialShapes = false;
      }
      pendingSavedShapes = [];
      syncShotUi();
    };

    const mountAnnotatorWithFallback = async (
      dataUrl: string,
      shapes: readonly AnnotatorShape[] = [],
      resetHistory = false,
    ): Promise<void> => {
      const seq = ++mountSeq;
      try {
        await mountAnnotator(dataUrl, shapes, resetHistory, seq);
      } catch (err) {
        if (seq !== mountSeq) return;
        handleAnnotatorFailure(err, dataUrl, shapes, resetHistory);
      }
    };

    const mountAnnotatorSafe = (
      dataUrl: string,
      shapes: readonly AnnotatorShape[] = [],
      resetHistory = false,
    ): void => {
      void mountAnnotatorWithFallback(dataUrl, shapes, resetHistory);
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
      cancelPendingCapture();
      const wasFailed = annotatorLoadFailed;
      annotatorLoadFailed = false;
      includeCapture = false;
      activeCapture = null;
      pendingSavedShapes = [];
      annotator = null;
      stage.replaceChildren();
      resetViewport();
      setPanMode(false);
      shotExpanded = false;
      if (wasFailed) setErr('');
      clearGhReady(true);
      syncShotUi();
      shotToggle.focus({ preventScroll: true });
    });

    retakeBtn.addEventListener('click', () => {
      if (retaking || submitting) return;
      cancelPendingCapture();
      const retakeSeq = ++latestCaptureSeq;
      retaking = true;
      retakeBtn.disabled = true;
      syncSendState();
      if (zoomPopover.open) zoomPopover.hide();
      setErr('');
      void (async () => {
        let fresh: CapturedViewport | null = null;
        const surface = dlg.querySelector('.imp-dialog-surface');
        dlg.dataset['capturing'] = '1';
        if (surface instanceof HTMLElement) surface.hidden = true;
        try {
          await nextPaintFrame(doc);
          context = buildFeedbackContext(doc, opts);
          fresh = await captureSecretMaskedViewport(doc, dialogAc.signal);
        } finally {
          if (surface instanceof HTMLElement) surface.hidden = false;
          delete dlg.dataset['capturing'];
          retaking = false;
          retakeBtn.disabled = false;
          if (!submitting) syncSendState();
        }
        if (!dlg.isConnected) return;
        if (!fresh) {
          includeCapture = activeCapture !== null;
          syncShotUi();
          setErr('Could not capture the viewport. Attach or paste an image instead.');
          return;
        }
        if (retakeSeq === latestCaptureSeq) lastCapture.value = fresh;
        activeCapture = fresh;
        includeCapture = true;
        pendingSavedShapes = [];
        resetViewport();
        shotExpanded = true;
        clearGhReady(true);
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
          clearGhReady(true);
          renderExtras();
        });
        b.append(nameSpan, rm);
        extrasEl.append(b);
      });
      extrasEl.hidden = extraImages.length === 0;
      syncDestUi();
    };
    renderExtras();

    // Grounded full-bleed footer bar: Include UI context (+ live status) on start, [Cancel] [Mic?] [Send] on end.
    const footer = doc.createElement('div');
    footer.className = 'imp-wb-fb-footer';
    footer.dataset['slot'] = 'footer';

    const footerStart = doc.createElement('div');
    footerStart.className = 'imp-wb-fb-footer-start';

    const contextCheck = doc.createElement('imp-checkbox') as ImpCheckbox;
    contextCheck.className = 'imp-wb-fb-context';
    contextCheck.dataset['action'] = 'toggle-context';
    contextCheck.checked = useSaved ? chosenDraft.includeContext : opts.defaultIncludeScreenshot.peek();
    contextCheck.textContent = 'Include UI context';
    contextCheck.addEventListener('imp-change', () => clearGhReady(true), { signal: dialogAc.signal });

    const footerMeta = doc.createElement('div');
    footerMeta.className = 'imp-wb-fb-meta';
    footerMeta.dataset['part'] = 'meta';
    footerMeta.hidden = true;
    footerStart.append(contextCheck, footerMeta);

    const footerActions = doc.createElement('div');
    footerActions.className = 'imp-wb-fb-actions';
    footerActions.dataset['part'] = 'actions';
    const actionPlatform = detectPlatform();
    const touchActionsMql = doc.defaultView?.matchMedia?.(FEEDBACK_TOUCH_ACTIONS_MEDIA) ?? null;

    const makeFooterAction = (
      action: 'cancel' | 'submit',
      part: 'cancel' | 'send',
      iconName: typeof OMNIBOX_CANCEL_ICON | typeof OMNIBOX_SEND_ICON,
      badgeText: string,
      keyShortcuts: string,
    ): ImpButton => {
      const btn = doc.createElement('imp-button') as ImpButton;
      btn.size = 'sm';
      btn.variant = 'ghost';
      btn.dataset['action'] = action;
      btn.dataset['part'] = part;
      btn.dataset['platform'] = actionPlatform;
      btn.setAttribute('aria-keyshortcuts', keyShortcuts);
      const icon = doc.createElement('imp-icon') as ImpIcon;
      icon.name = iconName;
      icon.size = 'md';
      icon.className = 'imp-wb-fb-action-icon';
      icon.setAttribute('aria-hidden', 'true');
      const kbd = doc.createElement('kbd');
      kbd.className = 'imp-wb-fb-kbd';
      kbd.dataset['part'] = 'shortcut';
      kbd.setAttribute('aria-hidden', 'true');
      kbd.textContent = badgeText;
      btn.append(icon, kbd);
      return btn;
    };

    const initialAffordances = getFeedbackActionAffordances(actionPlatform, Boolean(touchActionsMql?.matches));
    const cancelBtn = makeFooterAction(
      'cancel',
      'cancel',
      OMNIBOX_CANCEL_ICON,
      initialAffordances.cancelBadge,
      initialAffordances.cancelKeyShortcuts,
    );
    const sendBtn = makeFooterAction(
      'submit',
      'send',
      OMNIBOX_SEND_ICON,
      initialAffordances.submitBadge,
      initialAffordances.submitKeyShortcuts,
    );
    let dictating = false;
    const syncActionLabels = (): void => {
      const touch = Boolean(touchActionsMql?.matches);
      const aff = getFeedbackActionAffordances(actionPlatform, touch, dictating);
      cancelBtn.setAttribute('aria-label', aff.cancelAriaLabel);
      cancelBtn.title = aff.cancelTitle;
      cancelBtn.iconOnly = touch;
      sendBtn.setAttribute('aria-label', aff.submitAriaLabel);
      sendBtn.title = aff.submitTitle;
      sendBtn.iconOnly = touch;
    };
    const syncSendState = (): void => {
      const ready = !submitting && !retaking && !sendBtn.loading && summaryInput.value.trim().length > 0;
      syncSendActionButton(sendBtn, !ready);
      sendBtn.variant = ready ? 'primary' : 'ghost';
    };
    syncActionLabels();
    syncSendState();
    touchActionsMql?.addEventListener('change', syncActionLabels, { signal: dialogAc.signal });
    footerActions.append(cancelBtn, sendBtn);
    footer.append(footerStart, footerActions);

    syncSwatchUi();
    syncShotUi();
    fieldsWrap.append(summaryField, detailsField);
    form.append(errEl, ghReadyEl, destWrap, fieldsWrap, shotCard, extrasEl);
    dlg.append(form, footer);
    doc.body.append(dlg);

    // Expose Summary (default) and Details to an optional dictation provider (e.g. speech2text)
    // without cross-plugin imports; omitted cleanly when no provider is active.
    const dictationInputs: DictationInputElement[] = [];
    if (summaryInput.inputElement) dictationInputs.push(summaryInput.inputElement);
    if (detailsInput.textareaElement) dictationInputs.push(detailsInput.textareaElement);
    const dictationReg = dictationInputs.length > 0
      ? registerDictationTarget(
          doc,
          {
            root: dlg,
            insertBefore: sendBtn,
            statusContainer: footerMeta,
            inputs: dictationInputs,
            handleEscape: false,
            onActiveChange: (active) => {
              dictating = active;
              syncActionLabels();
            },
          },
          dialogAc.signal,
        )
      : null;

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

    if (pendingSnap !== null) {
      const snap = pendingSnap;
      const ac = new AbortController();
      captureAc = ac;
      const onOuterAbort = (): void => ac.abort();
      opts.signal.addEventListener('abort', onOuterAbort, { once: true });
      const runCapture = (async (): Promise<CapturedViewport | null> => {
        try {
          // Wait until after the modal's first frame paints before rasterizing in the background.
          await nextPaintFrame(doc);
          if (!(await yieldToMain(ac.signal))) return null;
          return await rasterizeViewportSnapshot(snap, ac.signal);
        } finally {
          opts.signal.removeEventListener('abort', onOuterAbort);
        }
      })();
      capturePromise = runCapture;
      void runCapture.then((fresh) => {
        if (ac.signal.aborted || capturePromise !== runCapture) return;
        capturePending = false;
        capturePromise = null;
        captureAc = null;
        if (myCaptureSeq === latestCaptureSeq) lastCapture.value = fresh;
        if (!dlg.isConnected || !dlg.open || !includeCapture) return;
        activeCapture = fresh;
        includeCapture = fresh !== null;
        syncShotUi();
        if (shotExpanded && fresh && !annotator) {
          mountAnnotatorSafe(fresh.dataUrl, pendingSavedShapes);
        }
      });
    }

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
        const usedSlots = (includeCapture && (activeCapture || capturePending) ? 1 : 0) + extraImages.length;
        if (usedSlots >= MAX_FEEDBACK_IMAGES) {
          setErr(`Up to ${MAX_FEEDBACK_IMAGES} images can be attached.`);
          break;
        }
        setErr('');
        const dataUrl = await blobToDataUrl(f);
        if (!dlg.isConnected) return;
        clearGhReady(true);
        if (!includeCapture || (!activeCapture && !capturePending)) {
          activeCapture = Object.freeze({ dataUrl, width: 0, height: 0, scale: 1, maskedRects: Object.freeze([]) });
          includeCapture = true;
          pendingSavedShapes = [];
          shotExpanded = true;
          syncShotUi();
          await mountAnnotatorWithFallback(dataUrl, [], true);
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

    type GitHubShotResult =
      | { readonly kind: 'none' }
      | { readonly kind: 'ready'; readonly blob: Blob; readonly filename: string }
      | { readonly kind: 'withheld' }
      | { readonly kind: 'error' };

    const submitToGitHub = (
      title: string,
      body: string,
      captureSnap: CapturedViewport | null,
      capturePromiseSnap: Promise<CapturedViewport | null> | null,
      shapesSnap: readonly AnnotatorShape[],
      annotatorSnap: ImpCanvasAnnotator | null,
      extrasSnap: readonly FeedbackImagePayload[],
      contextSnap: FeedbackContextPayload | null,
    ): void => {
      const imageCount = (captureSnap || capturePromiseSnap ? 1 : 0) + extrasSnap.length;
      const issue = buildGitHubFeedbackIssue({
        repo: routing.githubRepo,
        title,
        body,
        context: contextSnap,
        imageCount,
      });
      if (!ghReadyEl.hidden && ghLastUrl === issue.url) return;

      clearGhReady(false);
      const seq = ++ghSubmitSeq;
      ghLastUrl = issue.url;
      ghLastSummary = summaryInput.value;
      ghLastDetails = detailsInput.value;

      const decodePayload = (dataUrl: string, name: string): GitHubShotResult => {
        try {
          const blob = dataUrlToBlob(dataUrl);
          return { kind: 'ready', blob, filename: sanitizeDownloadFilename(name, blob.type) };
        } catch {
          return { kind: 'error' };
        }
      };

      let syncShot: GitHubShotResult | null = null;
      let shotPromise: Promise<GitHubShotResult>;
      if (captureSnap && shapesSnap.length === 0) {
        syncShot = decodePayload(captureSnap.dataUrl, 'impromptu-feedback.png');
        shotPromise = Promise.resolve(syncShot);
      } else if (captureSnap && shapesSnap.length > 0) {
        shotPromise = flattenAnnotatedCapture(
          doc,
          opts.annotatorCssUrl,
          captureSnap,
          shapesSnap,
          annotatorSnap,
          annotatorLoadOpts,
        ).then(
          // Fail closed when annotations (especially `redact`) cannot be flattened.
          (flat) => (flat.ok ? decodePayload(flat.dataUrl, 'impromptu-feedback.png') : { kind: 'withheld' as const }),
          () => ({ kind: 'withheld' as const }),
        );
      } else if (capturePromiseSnap) {
        shotPromise = capturePromiseSnap.then(
          (resolved) => {
            if (resolved) return decodePayload(resolved.dataUrl, 'impromptu-feedback.png');
            const firstExtra = extrasSnap[0];
            return firstExtra ? decodePayload(firstExtra.data_url, firstExtra.name) : { kind: 'none' as const };
          },
          () => {
            const firstExtra = extrasSnap[0];
            return firstExtra ? decodePayload(firstExtra.data_url, firstExtra.name) : { kind: 'none' as const };
          },
        );
      } else if (extrasSnap[0]) {
        syncShot = decodePayload(extrasSnap[0].data_url, extrasSnap[0].name);
        shotPromise = Promise.resolve(syncShot);
      } else {
        syncShot = { kind: 'none' };
        shotPromise = Promise.resolve(syncShot);
      }

      // Start clipboard.write synchronously BEFORE window.open so document focus and transient
      // user activation stay valid for both calls.
      let copyPromise: Promise<boolean>;
      if (syncShot) {
        copyPromise = syncShot.kind === 'ready'
          ? copyPngToClipboard(syncShot.blob, getClipboardDeps())
          : Promise.resolve(false);
      } else {
        const blobPromise = shotPromise.then((res) => {
          if (res.kind !== 'ready') throw new Error('Screenshot unavailable');
          return res.blob;
        });
        copyPromise = copyPngToClipboard(blobPromise, getClipboardDeps());
      }

      let openAttempted = false;
      try {
        const win = doc.defaultView;
        if (typeof win?.open === 'function') {
          win.open(issue.url, '_blank', 'noopener,noreferrer');
          openAttempted = true;
        }
      } catch {
        openAttempted = false;
      }

      if (failedDraftOpId === null && draft !== null) {
        persistActiveDraft(null, null);
      }
      submitted = true;

      ghOpenLink.href = issue.url;
      ghReadyTitle.textContent = openAttempted
        ? `GitHub issue opened (${issue.repo})`
        : `GitHub issue ready (${issue.repo})`;
      const noteParts = [
        openAttempted
          ? 'If your browser blocked the new tab, use Open GitHub issue below.'
          : 'Use Open GitHub issue below to continue in a new tab.',
      ];
      if (issue.truncated) noteParts.push('Long text was truncated to fit the URL limit.');
      ghReadyNote.textContent = noteParts.join(' ');
      if (imageCount > 0) {
        ghReadyShot.hidden = false;
        ghReadyShot.dataset['state'] = 'pending';
        ghReadyShot.textContent = 'Preparing screenshot\u2026';
      }
      ghReadyEl.hidden = false;
      form.scrollTop = 0;

      void Promise.all([shotPromise, copyPromise]).then(([shot, copied]) => {
        if (seq !== ghSubmitSeq || dialogAc.signal.aborted) return;
        if (shot.kind === 'none') {
          ghReadyShot.hidden = true;
          delete ghReadyShot.dataset['state'];
          return;
        }
        ghReadyShot.hidden = false;
        if (shot.kind === 'withheld') {
          ghReadyEl.dataset['tone'] = 'warn';
          ghReadyShot.dataset['state'] = 'withheld';
          ghReadyShot.textContent =
            'Could not export annotated screenshot \u2014 unannotated image was withheld.';
          return;
        }
        if (shot.kind === 'error') {
          ghReadyEl.dataset['tone'] = 'warn';
          ghReadyShot.dataset['state'] = 'error';
          ghReadyShot.textContent = 'Could not prepare screenshot for copy or download.';
          return;
        }
        const isPng = shot.blob.type === 'image/png';
        ghShotBlob = shot.blob;
        revokeGhDownloadUrl();
        ghDownloadUrl = URL.createObjectURL(shot.blob);
        ghDownloadLink.href = ghDownloadUrl;
        ghDownloadLink.download = shot.filename;
        ghDownloadLink.textContent = isPng ? 'Download PNG' : 'Download image';
        ghDownloadLink.hidden = false;
        ghCopyBtn.hidden = !isPng;
        const extraSuffix = imageCount > 1
          ? ` (${imageCount - 1} more ${imageCount === 2 ? 'image' : 'images'}: attach manually.)`
          : '';
        if (copied) {
          ghReadyShot.dataset['state'] = 'copied';
          ghReadyShot.textContent = `${GITHUB_SCREENSHOT_COPIED_MSG}${extraSuffix}`;
        } else {
          ghReadyShot.dataset['state'] = 'fallback';
          ghReadyShot.textContent = isPng
            ? `Could not copy screenshot automatically \u2014 use Copy image or Download PNG below.${extraSuffix}`
            : `Download the attached image below to add it to the GitHub issue.${extraSuffix}`;
        }
      });
    };

    const doSubmit = (): void => {
      if (submitting || retaking || !dlg.open || sendBtn.loading) return;
      const rawSummary = summaryInput.value;
      const title = rawSummary.trim();
      if (!title) {
        setErr('Enter a summary before sending.', true);
        summaryInput.inputElement?.focus();
        return;
      }
      if (sendBtn.disabled) return;
      dlg.dispatchEvent(new CustomEvent('imp-before-submit', { bubbles: false }));
      setErr('');

      const rawDetails = detailsInput.value;
      const body = rawDetails.trim().slice(0, MAX_FEEDBACK_BODY);
      const captureSnap = includeCapture ? activeCapture : null;
      const capturePromiseSnap = includeCapture && !captureSnap ? capturePromise : null;
      const shapesSnap: readonly AnnotatorShape[] = captureSnap
        ? Object.freeze(annotator ? [...annotator.annotations] : [...pendingSavedShapes])
        : Object.freeze([]);
      const annotatorSnap = captureSnap && shapesSnap.length > 0 ? annotator : null;
      const extrasSnap: readonly FeedbackImagePayload[] = Object.freeze([...extraImages]);
      const includeContextSnap = contextCheck.checked;
      const contextSnap = includeContextSnap ? context : null;

      if (destination === 'github') {
        submitToGitHub(
          title,
          body,
          captureSnap,
          capturePromiseSnap,
          shapesSnap,
          annotatorSnap,
          extrasSnap,
          contextSnap,
        );
        return;
      }

      submitting = true;
      submitted = true;
      sendBtn.loading = true;
      cancelBtn.disabled = true;
      if (capturePromiseSnap) captureKeptForSubmit = true;
      const shotExpandedSnap = shotExpanded;
      const clientOpId = mintClientOpId();

      const recoveryDraft: FeedbackTransientDraft = Object.freeze({
        summary: rawSummary,
        details: rawDetails,
        destination: 'impromptu',
        includeCapture: captureSnap !== null,
        includeContext: includeContextSnap,
        shotExpanded: shotExpandedSnap,
        capture: captureSnap,
        shapes: shapesSnap,
        extraImages: extrasSnap,
        savedAtMs: Date.now(),
      });

      // Clear any non-failure scratch draft so a fresh reopen starts clean unless this send fails.
      if (failedDraftOpId === null && draft !== null) {
        persistActiveDraft(null, null);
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
        capturePromise: capturePromiseSnap,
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
      if (failedDraftOpId === null && draft !== null) {
        persistActiveDraft(null, null);
      }
      submitted = true;
      dlg.close('close-button');
    };
    const handleCancel = (): void => {
      if (submitting || retaking || !dlg.open || cancelBtn.disabled) return;
      if (dictationReg?.cancelActive()) return;
      doCancel();
    };
    cancelBtn.addEventListener('imp-action', handleCancel, { signal: dialogAc.signal });
    sendBtn.addEventListener('imp-action', doSubmit, { signal: dialogAc.signal });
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
    // Shield topmost Feedback Escape from document-capture listeners on inert background overlays
    // while still yielding to nested popovers (e.g. inside Feedback) and active annotator edits.
    doc.defaultView?.addEventListener('keydown', (ev: KeyboardEvent) => {
      if (imeComposing || ev.key !== 'Escape' || ev.defaultPrevented || ev.isComposing || ev.keyCode === 229) return;
      if (ev.ctrlKey || ev.metaKey || ev.altKey || ev.shiftKey) return;
      if (!dlg.open || !dlg.dismissible || !fbSurface || isElementInert(fbSurface)) return;
      if (getActiveModalRoot(doc) !== fbSurface) return;
      if (panDrag || pinching) return;
      if (annotator && (annotator.querySelector('input:not([hidden])') || matchesSelectorSafe(annotator, ':active'))) return;
      const hasNestedPopover = queryOpenPopovers(doc).some(
        (p) =>
          !p.hasAttribute('data-imp-toast-region') &&
          !p.hasAttribute('data-hud') &&
          !isElementInert(p) &&
          (dlg.contains(p) || getResponderChain(p).includes(dlg)),
      );
      if (hasNestedPopover) return;
      ev.preventDefault();
      ev.stopImmediatePropagation();
      if (dictationReg?.cancelActive()) return;
      dlg.close('escape');
    }, { capture: true, signal: dialogAc.signal });
    doc.addEventListener('keyup', (ev: KeyboardEvent) => {
      if (ev.key === ' ' && spaceHeld) {
        spaceHeld = false;
        delete stage.dataset['spacePan'];
      }
    }, { signal: dialogAc.signal });
    // Dismiss cleanly on browser/mobile Back (`popstate`) so history navigation never leaves
    // an open feedback dialog or stale `inert`/scroll-lock over the previous route.
    doc.defaultView?.addEventListener('popstate', () => {
      if (!dlg.open || !dlg.dismissible || submitting || retaking) return;
      if (zoomPopover.open) zoomPopover.hide();
      dictationReg?.cancelActive();
      dlg.close('escape');
    }, { signal: dialogAc.signal });

    dlg.addEventListener('imp-close', (ev: Event) => {
      if (ev.target !== dlg) return;
      if (zoomPopover.open) zoomPopover.hide();
      dialogAc.abort();
      const shapes = annotator ? [...annotator.annotations] : [...pendingSavedShapes];
      const hasContent =
        summaryInput.value.trim().length > 0 ||
        detailsInput.value.trim().length > 0 ||
        shapes.length > 0 ||
        extraImages.length > 0;
      if (!submitted && hasContent) {
        const savedDraft: FeedbackTransientDraft = Object.freeze({
          summary: summaryInput.value,
          details: detailsInput.value,
          destination,
          includeCapture: includeCapture && activeCapture !== null,
          includeContext: contextCheck.checked,
          shotExpanded,
          capture: activeCapture,
          shapes: Object.freeze(shapes),
          extraImages: Object.freeze([...extraImages]),
          savedAtMs: Date.now(),
        });
        persistActiveDraft(savedDraft, null);
        const savedVer = draftVersion;
        if (includeCapture && !activeCapture && capturePromise) {
          void capturePromise.then((fresh) => {
            if (!fresh || opts.signal.aborted || draftVersion !== savedVer) return;
            persistActiveDraft(Object.freeze({ ...savedDraft, includeCapture: true, capture: fresh }), null);
          });
        } else {
          cancelPendingCapture();
        }
        toast({
          title: 'Draft saved',
          tone: 'neutral',
          durationMs: 5000,
          action: { label: 'Reopen', onAction: () => { void openDialog(true); } },
          document: doc,
        });
      } else if (!captureKeptForSubmit) {
        cancelPendingCapture();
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
        opts.signal.removeEventListener('abort', releasePopoverHold);
        releasePopoverHold();
        if (!activeDialog?.open) {
          const activeModal = getActiveModalRoot(doc);
          const inActiveModal = (el: HTMLElement): boolean =>
            !activeModal || activeModal.contains(el) || getResponderChain(el).includes(activeModal);
          const canFocus = (el: HTMLElement | null): el is HTMLElement =>
            Boolean(el && el.isConnected && !el.hidden && !isElementInert(el) && inActiveModal(el));
          const hasLiveOverlay =
            activeModal !== null ||
            hasOpenOverlay(doc) ||
            queryOpenPopovers(doc).some(
              (p) => !p.hasAttribute('data-imp-toast-region') && !p.hasAttribute('data-hud') && !dlg.contains(p),
            );
          const keepPrev =
            hasLiveOverlay &&
            prevActive !== null &&
            prevActive !== doc.body &&
            prevActive !== doc.documentElement &&
            canFocus(prevActive);
          const restoreTarget = keepPrev
            ? prevActive
            : (canFocus(opener) ? opener : (canFocus(prevActive) ? prevActive : null));
          if (restoreTarget) {
            const ae = doc.activeElement;
            const shouldRestore =
              !ae ||
              ae === doc.body ||
              ae === doc.documentElement ||
              dlg.contains(ae) ||
              (explicitTrigger != null && restoreTarget === explicitTrigger && ae === prevActive);
            if (shouldRestore && ae !== restoreTarget) {
              restoreTarget.focus({ preventScroll: true });
            }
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
    restoreFromOutbox,
    clearDraft,
  };
}
