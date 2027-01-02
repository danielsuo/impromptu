// Zone A Light-DOM companion shell UI built exclusively with @imp/{theme,core,components}
// and semantic --imp-* tokens (specs/mobile-native.md).

import '@imp/components/avatar';
import type { AvatarSize, ImpAvatar } from '@imp/components/avatar';
import '@imp/components/badge';
import type { BadgeTone, ImpBadge } from '@imp/components/badge';
import '@imp/components/button';
import type { ButtonVariant, ImpButton } from '@imp/components/button';
import '@imp/components/callout';
import type { CalloutTone, ImpCallout } from '@imp/components/callout';
import { confirmGate } from '@imp/components/confirm_gate';
import '@imp/components/dialog';
import type { ImpDialog } from '@imp/components/dialog';
import '@imp/components/field';
import type { ImpField } from '@imp/components/field';
import { type IconName, type ImpIcon, makeFeedbackBugIcon } from '@imp/components/icon';
import '@imp/components/input';
import type { ImpInput, InputValueDetail } from '@imp/components/input';
import '@imp/components/menu';
import type { ImpMenu, MenuItem } from '@imp/components/menu';
import { shouldSuppressAutoFocus } from '@imp/components/omnibox_helpers';
import '@imp/components/pane';
import type { ImpPane } from '@imp/components/pane';
import '@imp/components/row';
import type { ImpRow } from '@imp/components/row';
import '@imp/components/select';
import type { ImpSelect, SelectOption } from '@imp/components/select';
import '@imp/components/shell';
import type { ImpShell } from '@imp/components/shell';
import '@imp/components/state_card';
import type { ImpStateCard, StateCardKind } from '@imp/components/state_card';
import '@imp/components/switch';
import type { ImpSwitch, SwitchChangeDetail } from '@imp/components/switch';
import '@imp/components/textarea';
import type { ImpTextarea, TextareaValueDetail } from '@imp/components/textarea';
import { isEditableElement, setFocusRestoreGuard } from '@imp/core/focus';
import { formatDuration, formatRelativeTime } from '@imp/core/format';
import { getWebStorage } from '@imp/core/idb';
import {
  BUILTIN_THEME_IDS,
  DEFAULT_COLOR_SCHEME,
  DEFAULT_THEME_ID,
  THEME_STORAGE_KEY,
  getResolvedTheme,
  getThemePrefs,
  listThemes,
  setTheme,
} from '@imp/theme';

import {
  type ProbeUiState,
  type StatusCardState,
  type TailscaleRetryState,
  type ZoneAController,
  type ZoneAState,
  type ZoneAView,
  resolveActiveBackInstance,
} from './controller.js';
import {
  APP_MAX_PROTO,
  APP_MIN_PROTO,
  APP_VERSION,
  DEVICE_PAIR_DISABLED_HINT,
  IMP_HOST_VERSION,
  isTailscaleHostKind,
  normalizeServerUrl,
} from './discovery.js';
import {
  ZONE_A_BRIDGE_VERSION,
  parseNonNegativePx,
} from './host_bridge';
import { formatShortCodeInput, isPairingUriCandidate } from './pairing';
import {
  type InstanceStatus,
  type PushMode,
  type SavedInstance,
  type ThemePref,
  effectiveDisplayName,
  supportedPushModes,
} from './registry.js';

export interface MountZoneAOptions {
  readonly root: HTMLElement;
  readonly controller: ZoneAController;
  readonly now?: () => number;
  readonly signal?: AbortSignal;
}

const SVG_NS = 'http://www.w3.org/2000/svg';
// Canonical Concept B5 Prompt-Cursor `i` geometry from clients/web/src/logo.rs (guarded by sync_theme.py --check).
const LOGO_GLYPH_BODY_PATH = 'M24 24H36V52H28V30H24Z';
const LOGO_GLYPH_DOT_X = '28';
const LOGO_GLYPH_DOT_Y = '12';
const LOGO_GLYPH_DOT_SIZE = '8';
const LOGO_GLYPH_DOT_RX = '1.25';

const STATUS_TONE: Readonly<Record<InstanceStatus, BadgeTone>> = {
  Connected: 'ok',
  Online: 'ok',
  Offline: 'neutral',
  'Re-pair required': 'warn',
  'Update needed': 'warn',
  'Identity changed': 'danger',
};

const SCHEME_OPTIONS: readonly SelectOption[] = [
  { value: 'system', label: 'System default' },
  { value: 'light', label: 'Light' },
  { value: 'dark', label: 'Dark' },
];

function buildThemePresetOptions(): readonly SelectOption[] {
  return [...listThemes()]
    .sort((a, b) => (a.id === DEFAULT_THEME_ID ? -1 : b.id === DEFAULT_THEME_ID ? 1 : 0))
    .map((t) => ({ value: t.id, label: t.title }));
}

const SWATCH_HUES = ['accent', 'info', 'ok', 'warn', 'literal', 'syntax', 'danger'] as const;

interface BreadcrumbItem {
  readonly label: string;
  readonly onPress?: () => void;
  readonly testId?: string;
  readonly ariaLabel?: string;
  readonly chevron?: boolean;
  readonly expanded?: boolean;
  readonly meta?: string;
}

interface ViewFrame {
  readonly topbar: HTMLElement;
  readonly main: readonly HTMLElement[];
  readonly bottombar?: HTMLElement | null;
}

function el<K extends keyof HTMLElementTagNameMap>(
  doc: Document,
  tag: K,
  className?: string,
  text?: string,
): HTMLElementTagNameMap[K] {
  const node = doc.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined) node.textContent = text;
  return node;
}

/** Inline Concept B5 Prompt-Cursor `i` brand mark painted live via semantic --imp-* tokens. */
function createBrandMark(doc: Document): SVGSVGElement {
  const svg = doc.createElementNS(SVG_NS, 'svg');
  svg.setAttribute('viewBox', '0 0 64 64');
  svg.setAttribute('width', '20');
  svg.setAttribute('height', '20');
  svg.setAttribute('class', 'imp-za-brand-mark');
  svg.setAttribute('data-part', 'brand-mark');
  svg.setAttribute('data-imp-logo-mark', 'brand');
  svg.setAttribute('aria-hidden', 'true');
  svg.setAttribute('focusable', 'false');

  const bg = doc.createElementNS(SVG_NS, 'rect');
  bg.setAttribute('width', '64');
  bg.setAttribute('height', '64');
  bg.setAttribute('rx', '14');
  bg.setAttribute('data-logo-part', 'bg');

  const ring = doc.createElementNS(SVG_NS, 'rect');
  ring.setAttribute('x', '0.75');
  ring.setAttribute('y', '0.75');
  ring.setAttribute('width', '62.5');
  ring.setAttribute('height', '62.5');
  ring.setAttribute('rx', '13.25');
  ring.setAttribute('fill', 'none');
  ring.setAttribute('stroke-width', '1.5');
  ring.setAttribute('data-logo-part', 'ring');

  const dot = doc.createElementNS(SVG_NS, 'rect');
  dot.setAttribute('x', LOGO_GLYPH_DOT_X);
  dot.setAttribute('y', LOGO_GLYPH_DOT_Y);
  dot.setAttribute('width', LOGO_GLYPH_DOT_SIZE);
  dot.setAttribute('height', LOGO_GLYPH_DOT_SIZE);
  dot.setAttribute('rx', LOGO_GLYPH_DOT_RX);
  dot.setAttribute('data-logo-part', 'dot');

  const body = doc.createElementNS(SVG_NS, 'path');
  body.setAttribute('d', LOGO_GLYPH_BODY_PATH);
  body.setAttribute('data-logo-part', 'fg');

  svg.append(bg, ring, dot, body);
  return svg;
}

function icon(doc: Document, name: IconName, size: 'sm' | 'md' | 'lg' = 'md'): ImpIcon {
  const node = doc.createElement('imp-icon') as ImpIcon;
  node.setAttribute('name', name);
  node.setAttribute('size', size);
  node.setAttribute('aria-hidden', 'true');
  return node;
}

function avatar(doc: Document, name: string, size: AvatarSize = 'sm'): ImpAvatar {
  const node = doc.createElement('imp-avatar') as ImpAvatar;
  node.setAttribute('name', name);
  node.setAttribute('size', size);
  return node;
}

function badge(
  doc: Document,
  text: string,
  tone: BadgeTone = 'neutral',
  opts: {
    readonly dot?: boolean;
    readonly variant?: 'soft' | 'solid' | 'outline';
    readonly size?: 'sm' | 'md';
    readonly className?: string;
    readonly corner?: 'top-end' | 'bottom-end';
    readonly truncate?: boolean;
  } = {},
): ImpBadge {
  const node = doc.createElement('imp-badge') as ImpBadge;
  node.setAttribute('tone', tone);
  node.setAttribute('variant', opts.variant ?? 'soft');
  if (opts.size) node.setAttribute('size', opts.size);
  if (opts.dot) node.setAttribute('dot', '');
  if (opts.corner) node.dataset['corner'] = opts.corner;
  if (opts.className) node.className = opts.className;
  if (opts.truncate) node.appendChild(el(doc, 'span', 'imp-za-truncate', text));
  else node.textContent = text;
  return node;
}

function button(
  doc: Document,
  label: string,
  onPress: () => void,
  opts: {
    readonly variant?: ButtonVariant;
    readonly size?: 'sm' | 'md' | 'lg';
    readonly leadingIcon?: IconName;
    readonly disabled?: boolean;
    readonly loading?: boolean;
    readonly testId?: string;
    readonly className?: string;
    readonly type?: 'button' | 'submit';
    readonly ariaLabel?: string;
    readonly iconOnly?: boolean;
  } = {},
): ImpButton {
  const node = doc.createElement('imp-button') as ImpButton;
  node.setAttribute('variant', opts.variant ?? 'secondary');
  node.setAttribute('size', opts.size ?? 'md');
  if (opts.type) node.setAttribute('type', opts.type);
  if (opts.disabled) node.setAttribute('disabled', '');
  if (opts.loading) node.setAttribute('loading', '');
  if (opts.iconOnly) node.setAttribute('icon-only', '');
  if (opts.ariaLabel) node.setAttribute('aria-label', opts.ariaLabel);
  if (opts.testId) node.dataset['testid'] = opts.testId;
  if (opts.className) node.className = opts.className;
  if (opts.leadingIcon) {
    const ic = icon(doc, opts.leadingIcon, opts.iconOnly ? 'md' : 'sm');
    if (!opts.iconOnly) ic.dataset['slot'] = 'leading';
    node.appendChild(ic);
  }
  if (!opts.iconOnly) {
    node.appendChild(doc.createTextNode(label));
  }
  node.addEventListener('imp-action', () => onPress());
  return node;
}

function iconBtn(
  doc: Document,
  iconName: IconName,
  label: string,
  onPress: () => void,
  opts: {
    readonly testId?: string;
    readonly active?: boolean;
    readonly pressed?: boolean;
    readonly disabled?: boolean;
    readonly count?: number;
    readonly countTone?: BadgeTone;
  } = {},
): HTMLButtonElement {
  const btn = el(doc, 'button', 'imp-za-icon-btn');
  btn.type = 'button';
  btn.setAttribute('aria-label', label);
  btn.title = label;
  btn.dataset['icon'] = iconName;
  if (opts.testId) btn.dataset['testid'] = opts.testId;
  if (opts.active) {
    btn.dataset['active'] = 'true';
    btn.setAttribute('aria-current', 'page');
  }
  if (opts.pressed !== undefined) btn.setAttribute('aria-pressed', opts.pressed ? 'true' : 'false');
  if (opts.disabled) btn.disabled = true;
  if (opts.count !== undefined && opts.count > 0) {
    const wrap = el(doc, 'span', 'imp-za-icon-wrap');
    wrap.append(
      icon(doc, iconName, 'md'),
      badge(doc, String(opts.count), opts.countTone ?? 'accent', {
        variant: 'solid',
        size: 'sm',
        corner: 'top-end',
        className: 'imp-za-tabular',
      }),
    );
    btn.appendChild(wrap);
  } else {
    btn.appendChild(icon(doc, iconName, 'md'));
  }
  btn.addEventListener('click', () => {
    if (!btn.disabled) onPress();
  });
  return btn;
}

function callout(
  doc: Document,
  tone: CalloutTone,
  title: string,
  body: string,
  opts: { readonly dismissible?: boolean; readonly onClose?: () => void; readonly testId?: string } = {},
): ImpCallout {
  const node = doc.createElement('imp-callout') as ImpCallout;
  node.setAttribute('tone', tone);
  if (title) node.setAttribute('title', title);
  if (opts.dismissible) node.setAttribute('dismissible', '');
  if (opts.testId) node.dataset['testid'] = opts.testId;
  node.appendChild(el(doc, 'p', 'imp-za-callout-text', body));
  if (opts.onClose) node.addEventListener('imp-close', () => opts.onClose?.());
  return node;
}

function field(
  doc: Document,
  label: string,
  control: HTMLElement,
  opts: { readonly hint?: string | null; readonly error?: string | null; readonly required?: boolean } = {},
): ImpField {
  const node = doc.createElement('imp-field') as ImpField;
  node.setAttribute('label', label);
  if (opts.hint) node.setAttribute('hint', opts.hint);
  if (opts.error) node.setAttribute('error', opts.error);
  if (opts.required) node.setAttribute('required', '');
  node.appendChild(control);
  return node;
}

function input(
  doc: Document,
  opts: {
    readonly value: string;
    readonly placeholder?: string;
    readonly type?: 'text' | 'url';
    readonly name?: string;
    readonly inputmode?: string;
    readonly autocomplete?: string;
    readonly enterkeyhint?: 'enter' | 'done' | 'go' | 'next' | 'previous' | 'search' | 'send';
    readonly maxlength?: number;
    readonly invalid?: boolean;
    readonly disabled?: boolean;
    readonly testId?: string;
    readonly className?: string;
    readonly onInput: (value: string, target: ImpInput) => void;
    readonly onEnter?: () => void;
  },
): ImpInput {
  const node = doc.createElement('imp-input') as ImpInput;
  node.setAttribute('size', 'md');
  node.setAttribute('type', opts.type ?? 'text');
  node.setAttribute('spellcheck', 'false');
  if (opts.placeholder) node.setAttribute('placeholder', opts.placeholder);
  if (opts.name) node.setAttribute('name', opts.name);
  if (opts.inputmode) node.setAttribute('inputmode', opts.inputmode);
  if (opts.autocomplete) node.setAttribute('autocomplete', opts.autocomplete);
  if (opts.enterkeyhint) node.setAttribute('enterkeyhint', opts.enterkeyhint);
  if (opts.maxlength !== undefined) node.setAttribute('maxlength', String(opts.maxlength));
  if (opts.invalid) node.setAttribute('invalid', '');
  if (opts.disabled) node.setAttribute('disabled', '');
  if (opts.testId) node.dataset['testid'] = opts.testId;
  if (opts.className) node.className = opts.className;
  node.value = opts.value;
  node.addEventListener('imp-input', (ev) => {
    const detail = (ev as CustomEvent<InputValueDetail>).detail;
    opts.onInput(detail?.value ?? node.value, node);
  });
  if (opts.onEnter) {
    node.addEventListener('keydown', (ev) => {
      if (ev.key === 'Enter' && !ev.isComposing) {
        ev.preventDefault();
        opts.onEnter?.();
      }
    });
  }
  return node;
}

function selectControl(
  doc: Document,
  opts: {
    readonly options: readonly SelectOption[];
    readonly value: string;
    readonly ariaLabel: string;
    readonly testId?: string;
    readonly onChange: (value: string) => void;
  },
): ImpSelect {
  const node = doc.createElement('imp-select') as ImpSelect;
  node.setAttribute('size', 'md');
  node.setAttribute('aria-label', opts.ariaLabel);
  if (opts.testId) node.dataset['testid'] = opts.testId;
  node.options = opts.options;
  node.value = opts.value;
  node.addEventListener('imp-change', (ev) => {
    const val = (ev as CustomEvent<{ readonly value: string }>).detail?.value;
    if (typeof val === 'string') opts.onChange(val);
  });
  return node;
}

function makePane(doc: Document, widget: string, label: string, className = 'imp-za-pane'): ImpPane {
  const pane = doc.createElement('imp-pane') as ImpPane;
  pane.setAttribute('chrome', 'none');
  pane.setAttribute('widget', widget);
  pane.setAttribute('label', label);
  pane.className = className;
  return pane;
}

function scrollPane(
  doc: Document,
  widget: string,
  label: string,
  children: readonly HTMLElement[],
  narrow = true,
): ImpPane {
  const pane = makePane(doc, widget, label);
  const scroller = el(doc, 'div', 'imp-za-scroll');
  const body = el(doc, 'div', narrow ? 'imp-za-body imp-za-body-narrow' : 'imp-za-body');
  body.append(...children);
  scroller.appendChild(body);
  pane.appendChild(scroller);
  return pane;
}

function sectionHead(doc: Document, title: string, desc: string | HTMLElement | null): HTMLElement {
  const head = el(doc, 'div', 'imp-za-sec-head');
  head.appendChild(el(doc, 'h1', 'imp-za-sec-title', title));
  if (typeof desc === 'string') {
    head.appendChild(el(doc, 'p', 'imp-za-sec-desc', desc));
  } else if (desc) {
    head.appendChild(desc);
  }
  return head;
}

function category(doc: Document, label: string, tone?: 'info' | 'ok' | 'warn'): HTMLElement {
  const sec = el(doc, 'section', 'imp-za-cat');
  if (tone) sec.dataset['tone'] = tone;
  sec.appendChild(el(doc, 'h2', 'imp-za-cat-title', label));
  return sec;
}

/** How a saved server is reached; `insecure` marks unencrypted HTTP on the local network. */
function transportInfo(baseUrl: string): { readonly label: string; readonly insecure: boolean } {
  const parsed = normalizeServerUrl(baseUrl, { requireExplicitScheme: true });
  if (parsed.ok && parsed.value.isCleartextLan) return { label: 'Cleartext LAN HTTP', insecure: true };
  if (parsed.ok && isTailscaleHostKind(parsed.value.hostKind)) return { label: 'HTTPS · Tailscale', insecure: false };
  return { label: 'HTTPS · TLS', insecure: false };
}

function transportBadge(doc: Document, baseUrl: string): ImpBadge {
  const { label, insecure } = transportInfo(baseUrl);
  return badge(doc, label, insecure ? 'warn' : 'ok', { dot: insecure, size: 'sm' });
}

/** `host[:port][/path]` for compact rows; the scheme is covered by the insecure badge. */
function compactAddress(baseUrl: string): string {
  return baseUrl.replace(/^https?:\/\//i, '').replace(/\/+$/, '');
}

function pushModeValue(inst: SavedInstance): PushMode | 'off' {
  return inst.push.enabled && inst.push.mode ? inst.push.mode : 'off';
}

const PUSH_MODE_LABEL: Readonly<Record<PushMode | 'off', string>> = {
  off: 'Off',
  e2ee: 'Encrypted (E2EE)',
  wake: 'Wake only',
};

function kvRow(doc: Document, label: string, value: string, mono = false): [HTMLElement, HTMLElement] {
  const dt = el(doc, 'dt', 'imp-za-kv-key', label);
  const dd = el(doc, 'dd', mono ? 'imp-za-kv-val imp-za-mono' : 'imp-za-kv-val', value);
  return [dt, dd];
}

function shortVersion(v: string): string {
  return v.length > 10 ? v.slice(0, 8) : v;
}

const MODAL_OVERLAY_SELECTOR =
  'imp-dialog[open], imp-confirm-gate[open], imp-menu[open], imp-sheet[open], imp-drawer[open]';

function hasStoredThemePreset(): boolean {
  try {
    return (getWebStorage('local')?.getItem(THEME_STORAGE_KEY) ?? null) !== null;
  } catch {
    return false;
  }
}

/** Mount the Zone A companion shell into `root` and return a teardown function. */
export function mountZoneA(opts: MountZoneAOptions): () => void {
  const { root, controller } = opts;
  const doc = root.ownerDocument;
  const win = doc.defaultView;
  const now = opts.now ?? Date.now;
  const ac = new AbortController();
  opts.signal?.addEventListener('abort', () => ac.abort(), { once: true });

  root.classList.add('imp-za');
  const shell = doc.createElement('imp-shell') as ImpShell;
  shell.className = 'imp-za-shell';
  shell.dataset['widget'] = 'zone-a.shell';

  const topbarSlot = el(doc, 'header', 'imp-za-topbar-slot');
  topbarSlot.dataset['slot'] = 'topbar';

  const mainSlot = el(doc, 'main', 'imp-za-main-slot');
  mainSlot.dataset['slot'] = 'main';

  const bottombarSlot = el(doc, 'footer', 'imp-za-bottombar-slot');
  bottombarSlot.dataset['slot'] = 'bottombar';
  bottombarSlot.hidden = true;

  shell.append(topbarSlot, mainSlot, bottombarSlot);
  const overlayHost = el(doc, 'div', 'imp-za-overlays');
  root.replaceChildren(shell, overlayHost);
  // Prevent modal/menu close focus-restore from jumping into an editable input (e.g. Server URL)
  // and keeping or re-opening the soft keyboard on mobile/coarse viewports (matches Workbench).
  setFocusRestoreGuard((node) => shouldSuppressAutoFocus(node.ownerDocument?.defaultView) && isEditableElement(node));

  let appliedTheme: string | null = null;
  /** The user's own preset while an embedding Workbench's theme is applied on top of it. */
  let ownThemeId: string | null = null;
  let prevView: ZoneAView | null = null;
  let suppressRender = false;
  let showQrPaste = false;

  function syncTheme(state: ZoneAState): void {
    const scheme = state.embed?.scheme ?? state.registry.prefs.theme;
    const wanted = state.embed?.theme;
    const embedTheme = wanted && (BUILTIN_THEME_IDS as readonly string[]).includes(wanted) ? wanted : null;
    const key = `${embedTheme ?? ''}|${scheme}`;
    if (appliedTheme === key) return;
    appliedTheme = key;
    if (embedTheme) ownThemeId ??= getThemePrefs().theme;
    const theme = embedTheme ?? ownThemeId;
    if (!embedTheme) ownThemeId = null;
    // persist: false keeps Zone A boot free of localStorage writes;
    // Tier 2 InstanceRegistry.prefs.theme is the single source of truth for color scheme.
    // @imp/theme updates meta[name="color-scheme"] and meta[name="theme-color"] directly.
    setTheme({ ...(theme ? { theme } : {}), scheme }, { persist: false });
  }

  /** Save the user's own theme choice, then put an embedding Workbench's look back on top. */
  function persistTheme(patch: { readonly theme?: string; readonly scheme: ThemePref }): void {
    const theme = patch.theme ?? ownThemeId;
    setTheme({ scheme: patch.scheme, ...(theme ? { theme } : {}) }, { persist: true });
    if (ownThemeId !== null) {
      ownThemeId = theme;
      appliedTheme = null;
      syncTheme(controller.state);
    }
  }

  /**
   * Expand the embedded view while an overlay is open. The embedding Workbench already shows a
   * Servers top bar, so ours returns only while this view covers the whole window.
   */
  function syncEmbedChrome(): void {
    const expanded = controller.setOverlayOpen(root.querySelector(MODAL_OVERLAY_SELECTOR) !== null);
    const { embed, view } = controller.state;
    topbarSlot.hidden = embed !== null && view === 'switcher' && !expanded;
  }

  function mutateDraftQuietly(fn: () => void): void {
    suppressRender = true;
    try {
      fn();
    } finally {
      suppressRender = false;
    }
  }

  function resetWindowScroll(): void {
    if (!win || typeof win.scrollTo !== 'function') return;
    const scale = win.visualViewport?.scale;
    if (typeof scale === 'number' && scale > 1.01) return;
    if (win.scrollX !== 0 || win.scrollY !== 0) {
      win.scrollTo(0, 0);
    }
  }

  function closeOverlays(): void {
    const active = doc.activeElement as HTMLElement | null;
    if (active && overlayHost.contains(active) && isEditableElement(active)) {
      active.blur();
    }
    for (const btn of root.querySelectorAll<HTMLElement>('[data-part="feedback-trigger"][aria-expanded="true"]')) {
      btn.setAttribute('aria-expanded', 'false');
    }
    overlayHost.replaceChildren();
    resetWindowScroll();
  }

  function prepareDialogOpener(trigger?: HTMLElement | null): void {
    // iOS Safari/WKWebView does not move focus to a tapped <button>, so anchor focus on the
    // trigger before pushFocusScope captures the opener (preventing fallback to Server URL).
    if (trigger?.isConnected) {
      trigger.focus({ preventScroll: true });
      return;
    }
    const active = doc.activeElement as HTMLElement | null;
    if (active && isEditableElement(active)) active.blur();
  }

  function feedbackBtn(inst?: SavedInstance): HTMLButtonElement {
    const btn = el(doc, 'button', 'imp-za-icon-btn imp-za-feedback-btn');
    btn.type = 'button';
    btn.dataset['action'] = 'open-feedback';
    btn.dataset['part'] = 'feedback-trigger';
    btn.dataset['testid'] = 'report-issue-btn';
    btn.setAttribute('aria-haspopup', 'dialog');
    btn.setAttribute('aria-expanded', 'false');
    btn.setAttribute('aria-label', 'Send feedback');
    btn.title = 'Send feedback';
    btn.appendChild(makeFeedbackBugIcon(doc));
    btn.addEventListener('click', () => {
      if (!btn.disabled) openReportDialog(inst, btn);
    });
    return btn;
  }

  function openRenameDialog(inst: SavedInstance, trigger?: HTMLElement | null): void {
    closeOverlays();
    prepareDialogOpener(trigger);
    const dlg = doc.createElement('imp-dialog') as ImpDialog;
    dlg.setAttribute('size', 'sm');
    dlg.setAttribute('title', 'Rename server alias');
    dlg.setAttribute('description', 'Stored only on this device. Leave blank to use the server name.');
    let draft = inst.alias ?? '';
    const inp = input(doc, {
      value: draft,
      placeholder: inst.display_name ?? new URL(inst.base_url).host,
      enterkeyhint: 'done',
      maxlength: 80,
      testId: 'rename-alias-input',
      onInput: (v) => {
        draft = v;
      },
      onEnter: () => save(),
    });
    const actions = el(doc, 'div', 'imp-za-dialog-actions');
    actions.dataset['slot'] = 'actions';
    const teardown = (): void => {
      dlg.remove();
      resetWindowScroll();
    };
    const close = (): void => {
      dlg.open = false;
      teardown();
    };
    const save = (): void => {
      close();
      void controller.renameAlias(inst.pairing_id, draft);
    };
    actions.append(
      button(doc, 'Cancel', close, { variant: 'ghost' }),
      button(doc, 'Save alias', save, { variant: 'primary', testId: 'rename-alias-save' }),
    );
    dlg.append(field(doc, 'Local alias', inp), actions);
    dlg.addEventListener('imp-close', teardown);
    overlayHost.appendChild(dlg);
    dlg.open = true;
  }

  /** Small dialog opened from a server's menu, with one button that closes it. */
  function openServerDialog(
    inst: SavedInstance,
    opts: {
      readonly title: string;
      readonly description: string;
      readonly closeLabel: string;
      readonly testId: string;
      readonly body: HTMLElement;
    },
    trigger?: HTMLElement | null,
  ): ImpDialog {
    closeOverlays();
    prepareDialogOpener(trigger);
    const dlg = doc.createElement('imp-dialog') as ImpDialog;
    dlg.dataset['testid'] = opts.testId;
    dlg.setAttribute('size', 'sm');
    dlg.setAttribute('title', opts.title);
    dlg.setAttribute('description', opts.description);
    const teardown = (): void => {
      if (!dlg.isConnected) return;
      dlg.remove();
      resetWindowScroll();
      // A state change while the dialog was open rebuilds the rows, so the opener may be gone.
      if (trigger && !trigger.isConnected) {
        root
          .querySelector<HTMLElement>(`[data-testid="server-menu-${inst.pairing_id}"]`)
          ?.focus({ preventScroll: true });
      }
    };
    const actions = el(doc, 'div', 'imp-za-dialog-actions');
    actions.dataset['slot'] = 'actions';
    actions.append(
      button(
        doc,
        opts.closeLabel,
        () => {
          dlg.open = false;
          teardown();
        },
        { variant: 'primary', testId: `${opts.testId}-close` },
      ),
    );
    dlg.append(opts.body, actions);
    dlg.addEventListener('imp-close', (ev) => {
      if (ev.target === dlg) teardown();
    });
    overlayHost.appendChild(dlg);
    dlg.open = true;
    return dlg;
  }

  function openPushDialog(inst: SavedInstance, trigger?: HTMLElement | null): void {
    const name = effectiveDisplayName(inst);
    const sel = selectControl(doc, {
      options: (['off', ...supportedPushModes(inst)] as const).map((m) => ({ value: m, label: PUSH_MODE_LABEL[m] })),
      value: pushModeValue(inst),
      ariaLabel: `Push notifications for ${name}`,
      testId: `push-mode-${inst.pairing_id}`,
      onChange: (v) => {
        if (v !== 'off' && v !== 'e2ee' && v !== 'wake') return;
        fld.removeAttribute('error');
        void controller.setPushMode(inst.pairing_id, v).then(() => {
          // The change can be refused or rolled back; show what is actually in effect.
          const { registry, notice } = controller.state;
          const current = registry.instances.find((i) => i.pairing_id === inst.pairing_id);
          if (!current || !sel.isConnected || sel.value === pushModeValue(current)) return;
          sel.value = pushModeValue(current);
          fld.setAttribute('error', notice?.message ?? 'Push notifications could not be updated right now.');
        });
      },
    });
    const fld = field(doc, 'Delivery', sel, { hint: 'Transient encrypted relay forwarding when enabled.' });
    openServerDialog(
      inst,
      {
        title: 'Push notifications',
        description: `Choose how ${name} notifies this device.`,
        closeLabel: 'Done',
        testId: 'push-dialog',
        body: fld,
      },
      trigger,
    );
  }

  function openServerDetailsDialog(inst: SavedInstance, status: InstanceStatus, trigger?: HTMLElement | null): void {
    const refNow = now();
    const sharedSpaceCount = inst.spaces?.filter((sp) => sp.is_shared).length ?? 0;
    const dl = el(doc, 'dl', 'imp-za-kv');
    dl.append(
      ...kvRow(doc, 'Status', status),
      ...kvRow(doc, 'Address', inst.base_url, true),
      ...kvRow(doc, 'Connection', transportInfo(inst.base_url).label),
      ...kvRow(
        doc,
        'Version',
        `protocol v${inst.handshake.protocol_version} · UI ${shortVersion(inst.handshake.ui_version)}`,
        true,
      ),
      ...(inst.principal ? kvRow(doc, 'Account', inst.principal) : []),
      ...(sharedSpaceCount > 0 ? kvRow(doc, 'Shared spaces', String(sharedSpaceCount)) : []),
      ...(supportedPushModes(inst).length > 0
        ? kvRow(doc, 'Push notifications', PUSH_MODE_LABEL[pushModeValue(inst)])
        : []),
      ...(inst.queued_outbox_count > 0 ? kvRow(doc, 'Queued offline', String(inst.queued_outbox_count)) : []),
      ...kvRow(doc, 'Connected', formatRelativeTime(inst.last_connected_at, { now: refNow })),
      ...kvRow(doc, 'Last active', formatRelativeTime(inst.last_active_at, { now: refNow })),
    );
    openServerDialog(
      inst,
      {
        title: effectiveDisplayName(inst),
        description: 'Runs in its own isolated storage and credential partition.',
        closeLabel: 'Close',
        testId: 'server-details',
        body: dl,
      },
      trigger,
    );
  }

  function openReportDialog(inst?: SavedInstance, trigger?: HTMLElement | null): void {
    closeOverlays();
    prepareDialogOpener(trigger);
    const dlg = doc.createElement('imp-dialog') as ImpDialog;
    dlg.dataset['widget'] = 'zone-a.feedback';
    dlg.setAttribute('size', 'sm');
    dlg.setAttribute('title', 'Send Feedback');
    const body = el(doc, 'div', 'imp-za-fb-body');
    const desc = el(
      doc,
      'p',
      'imp-za-fb-desc',
      inst
        ? `Report a bug, issue, or unsafe content with ${effectiveDisplayName(inst)} (${inst.base_url}) without loading its UI.`
        : 'Report a bug, app issue, or unsafe content. AI outputs come from your chosen server.',
    );
    desc.id = 'imp-za-fb-desc';
    let summary = '';
    const ta = doc.createElement('imp-textarea') as ImpTextarea;
    ta.setAttribute('rows', '3');
    ta.setAttribute('maxlength', '2000');
    ta.setAttribute('placeholder', 'Summary of what happened…');
    ta.dataset['testid'] = 'report-summary-input';
    const fld = field(doc, 'Summary', ta, { required: true });
    ta.addEventListener('imp-input', (ev) => {
      summary = (ev as CustomEvent<TextareaValueDetail>).detail?.value ?? ta.value;
      if (summary.trim() && fld.hasAttribute('error')) fld.removeAttribute('error');
    });
    body.append(desc, fld);
    const actions = el(doc, 'div', 'imp-za-dialog-actions imp-za-fb-footer');
    actions.dataset['slot'] = 'actions';
    const teardown = (): void => {
      if (trigger?.dataset['part'] === 'feedback-trigger') trigger.setAttribute('aria-expanded', 'false');
      dlg.remove();
      resetWindowScroll();
    };
    const close = (): void => {
      dlg.open = false;
      teardown();
    };
    actions.append(
      button(doc, 'Cancel', close, { variant: 'ghost' }),
      button(
        doc,
        'Submit report',
        () => {
          if (!summary.trim()) {
            fld.setAttribute('error', 'Enter a short summary before submitting.');
            return;
          }
          close();
          void controller.reportIssue({
            ...(inst ? { pairingId: inst.pairing_id, baseUrl: inst.base_url } : {}),
            summary,
          });
        },
        { variant: 'primary', testId: 'report-submit' },
      ),
    );
    dlg.append(body, actions);
    dlg.addEventListener('imp-close', teardown);
    overlayHost.appendChild(dlg);
    const chrome = dlg.querySelector('.imp-dialog-chrome');
    const titleEl = chrome?.querySelector('.imp-dialog-title');
    if (chrome && titleEl) {
      const titleIcon = icon(doc, 'bug', 'md');
      titleIcon.className = 'imp-za-fb-title-icon';
      chrome.insertBefore(titleIcon, titleEl);
    }
    const closeBtn = chrome?.querySelector('.imp-dialog-close');
    if (closeBtn) closeBtn.setAttribute('aria-label', 'Close feedback');
    dlg.dialogElement?.setAttribute('aria-describedby', desc.id);
    if (trigger?.dataset['part'] === 'feedback-trigger') trigger.setAttribute('aria-expanded', 'true');
    dlg.open = true;
  }

  function promptDisconnect(inst: SavedInstance, trigger?: HTMLElement | null): void {
    closeOverlays();
    prepareDialogOpener(trigger);
    const queued = inst.queued_outbox_count;
    const queuedLine =
      queued > 0
        ? ` ${queued} unsent queued offline ${queued === 1 ? 'item' : 'items'} and any local drafts will be permanently discarded.`
        : ' Any unsent offline drafts and cached data for this server will be permanently discarded.';
    void confirmGate({
      host: overlayHost,
      signal: ac.signal,
      tone: 'danger',
      reversibility: 'one-way',
      title: `Disconnect ${effectiveDisplayName(inst)}?`,
      description: `Revokes this device token when reachable and wipes local credentials, cookies, and cached storage even if offline.${queuedLine}`,
      confirmLabel: 'Disconnect & Revoke',
      cancelLabel: 'Cancel',
      onConfirm: async () => {
        await controller.disconnectInstance(inst.pairing_id);
      },
    });
  }

  function openServerMenu(anchor: HTMLElement, inst: SavedInstance, status: InstanceStatus): void {
    const testId = `server-menu-list-${inst.pairing_id}`;
    const existing = overlayHost.querySelector<ImpMenu>(`imp-menu[data-testid="${testId}"][open]`);
    if (existing) {
      existing.hide();
      existing.remove();
      anchor.setAttribute('aria-expanded', 'false');
      return;
    }
    closeOverlays();
    const menu = doc.createElement('imp-menu') as ImpMenu;
    menu.placement = 'bottom-end';
    menu.dataset['testid'] = testId;
    const items: MenuItem[] = [];
    if (status === 'Re-pair required') {
      items.push({ id: 'repair', label: 'Re-pair server' });
    }
    items.push({ id: 'details', label: 'Server details' });
    if (supportedPushModes(inst).length > 0) items.push({ id: 'push', label: 'Push notifications' });
    items.push(
      { id: 'rename', label: 'Rename alias' },
      { id: 'report', label: 'Report content or issue' },
      { kind: 'separator' },
      { id: 'disconnect', label: 'Disconnect & Revoke', tone: 'danger' },
    );
    menu.items = items;
    menu.addEventListener('imp-action', (ev) => {
      const id = (ev as CustomEvent<{ readonly id: string }>).detail?.id;
      menu.hide();
      menu.remove();
      if (id === 'repair') controller.showAddServer({ replacingPairingId: inst.pairing_id });
      else if (id === 'details') openServerDetailsDialog(inst, status, anchor);
      else if (id === 'push') openPushDialog(inst, anchor);
      else if (id === 'rename') openRenameDialog(inst, anchor);
      else if (id === 'report') openReportDialog(inst, anchor);
      else if (id === 'disconnect') promptDisconnect(inst, anchor);
    });
    menu.addEventListener('imp-close', () => menu.remove());
    overlayHost.appendChild(menu);
    menu.show(anchor);
  }

  function renderTopbar(
    crumbs: readonly BreadcrumbItem[],
    trailing: readonly HTMLElement[] = [],
    leading?: HTMLElement | null,
  ): HTMLElement {
    const bar = el(doc, 'div', 'imp-za-topbar');
    if (leading) bar.appendChild(leading);

    const nav = el(doc, 'nav', 'imp-za-topbar-title');
    nav.setAttribute('aria-label', 'Breadcrumb');
    nav.dataset['depth'] = String(crumbs.length);

    const ol = el(doc, 'ol', 'imp-za-breadcrumb-list');
    crumbs.forEach((crumb, idx) => {
      if (idx > 0) {
        const sep = el(doc, 'li', 'imp-za-breadcrumb-sep', '›');
        sep.setAttribute('aria-hidden', 'true');
        ol.appendChild(sep);
      }
      const isLast = idx === crumbs.length - 1;
      const roleClass = isLast
        ? 'imp-za-breadcrumb-item imp-za-breadcrumb-leaf'
        : idx === 0
          ? 'imp-za-breadcrumb-item imp-za-breadcrumb-root'
          : 'imp-za-breadcrumb-item imp-za-breadcrumb-mid';
      const li = el(doc, 'li', roleClass);
      if (crumb.onPress) {
        const btn = el(doc, 'button', 'imp-za-breadcrumb-link');
        btn.type = 'button';
        if (isLast) btn.dataset['current'] = 'true';
        if (crumb.testId) btn.dataset['testid'] = crumb.testId;
        if (crumb.ariaLabel) btn.setAttribute('aria-label', crumb.ariaLabel);
        if (crumb.expanded !== undefined) btn.setAttribute('aria-expanded', crumb.expanded ? 'true' : 'false');
        btn.appendChild(el(doc, 'span', 'imp-za-breadcrumb-label', crumb.label));
        if (crumb.chevron) btn.appendChild(icon(doc, 'chevron-down', 'sm'));
        btn.addEventListener('click', () => crumb.onPress?.());
        li.appendChild(btn);
      } else {
        const span = el(doc, 'span', isLast ? 'imp-za-breadcrumb-current' : 'imp-za-breadcrumb-text', crumb.label);
        if (isLast) span.setAttribute('aria-current', 'page');
        li.appendChild(span);
      }
      if (isLast && crumb.meta) {
        li.appendChild(el(doc, 'span', 'imp-za-breadcrumb-meta', crumb.meta));
      }
      ol.appendChild(li);
    });
    nav.appendChild(ol);
    bar.appendChild(nav);

    if (trailing.length > 0) {
      const actions = el(doc, 'div', 'imp-za-topbar-actions');
      actions.append(...trailing);
      bar.appendChild(actions);
    }
    return bar;
  }

  function renderNotice(state: ZoneAState): HTMLElement | null {
    if (!state.notice) return null;
    return callout(doc, state.notice.tone, '', state.notice.message, {
      dismissible: true,
      onClose: () => controller.clearNotice(),
      testId: 'zone-a-notice',
    });
  }

  function revealFocusedInScroll(): void {
    const active = doc.activeElement as HTMLElement | null;
    if (!active || !mainSlot.contains(active)) return;
    const scroller = active.closest?.('.imp-za-scroll') as HTMLElement | null;
    if (!scroller) return;
    const target = (active.closest?.('.imp-za-qr-paste') ?? active.closest?.('imp-field') ?? active) as HTMLElement;
    const sr = scroller.getBoundingClientRect();
    const tr = target.getBoundingClientRect();
    if (sr.height <= 0 || tr.height <= 0) return;
    // Scroll only the inner .imp-za-scroll container so iOS WKWebView never pans the outer viewport.
    const cs = win?.getComputedStyle?.(target);
    const top = tr.top - parseNonNegativePx(cs?.scrollMarginBlockStart);
    const bottom = tr.bottom + parseNonNegativePx(cs?.scrollMarginBlockEnd);
    const delta = top < sr.top ? top - sr.top : bottom > sr.bottom ? Math.min(bottom - sr.bottom, top - sr.top) : 0;
    if (Math.abs(delta) >= 1) {
      scroller.scrollTop += delta;
    }
    if (target !== active) {
      const ar = active.getBoundingClientRect();
      const aDelta = ar.top < sr.top ? ar.top - sr.top : ar.bottom > sr.bottom ? Math.min(ar.bottom - sr.bottom, ar.top - sr.top) : 0;
      if (Math.abs(aDelta) >= 1) {
        scroller.scrollTop += aDelta;
      }
    }
    resetWindowScroll();
  }

  function focusInputControl(testId: string): void {
    root
      .querySelector<HTMLElement>(`[data-testid="${testId}"] input, [data-testid="${testId}"] [data-part="control"]`)
      ?.focus({ preventScroll: true });
    revealFocusedInScroll();
  }

  function closeQrPaste(restoreFocus = true): void {
    showQrPaste = false;
    const ob = controller.state.onboarding;
    if (ob.qrError !== null || ob.qrUriInput !== '') {
      controller.setQrUriInput('');
    } else {
      render(controller.state);
    }
    if (restoreFocus) {
      root.querySelector<HTMLElement>('[data-testid="toggle-qr-paste"]')?.focus({ preventScroll: true });
    }
  }

  function submitQrPaste(): void {
    const raw = controller.state.onboarding.qrUriInput;
    showQrPaste = false;
    void controller.handlePairingUri(raw);
  }

  function formatRetryExpiry(expiresAt: number): string {
    const remainingMs = Math.max(1_000, Math.ceil((expiresAt - now()) / 1_000) * 1_000);
    return `Expires in ${formatDuration(remainingMs, { maxDecimals: 0 })}`;
  }

  function renderTailscaleRetryCard(retry: TailscaleRetryState, busy: boolean): ImpStateCard {
    const sc = doc.createElement('imp-state-card') as ImpStateCard;
    sc.className = 'imp-za-retry-card';
    sc.setAttribute('kind', 'offline');
    sc.setAttribute('title', 'Can’t reach Tailscale host');
    sc.setAttribute(
      'description',
      'Make sure Tailscale is installed, signed in to the same tailnet, and connected on this device. Your pairing code stays unconsumed in memory until you retry or cancel.',
    );
    sc.dataset['testid'] = 'tailscale-retry-card';

    const expiryBadge = badge(doc, formatRetryExpiry(retry.expiresAt), 'neutral', {
      size: 'sm',
      className: 'imp-za-tabular',
    });
    expiryBadge.dataset['testid'] = 'tailscale-retry-expiry';
    const meta = el(doc, 'div', 'imp-za-badges imp-za-badges-center');
    meta.append(
      badge(doc, retry.codeKind === 'short_code' ? 'Code held' : 'QR code held', 'warn', { dot: true, size: 'sm' }),
      expiryBadge,
    );
    sc.appendChild(meta);

    const urlEl = el(doc, 'span', 'imp-za-server-url', retry.url.baseUrl);
    urlEl.dir = 'ltr';
    sc.appendChild(urlEl);

    if (retry.error) {
      sc.appendChild(el(doc, 'p', 'imp-za-retry-detail', retry.error));
    }

    const actions = el(doc, 'div', 'imp-za-btn-row imp-za-btn-row-center');
    actions.dataset['slot'] = 'actions';
    actions.append(
      button(doc, retry.retrying ? 'Retrying…' : 'Retry', () => void controller.retryTailscalePairing(), {
        variant: 'primary',
        leadingIcon: 'refresh-cw',
        loading: retry.retrying,
        disabled: retry.retrying || busy,
        testId: 'tailscale-retry-btn',
      }),
      button(
        doc,
        'Cancel',
        () => {
          controller.cancelTailscaleRetry();
          focusInputControl('server-url-input');
        },
        {
          variant: 'ghost',
          testId: 'tailscale-cancel-btn',
        },
      ),
    );
    sc.appendChild(actions);
    return sc;
  }

  function renderProbeStatus(probe: ProbeUiState, suppressUnreachable: boolean): HTMLElement | null {
    if (probe.kind === 'verified') {
      const { url, handshake, compatibility, duplicatePairingId } = probe;
      const box = el(doc, 'div', 'imp-za-probe');
      box.dataset['testid'] = 'probe-verified';
      const head = el(doc, 'div', 'imp-za-row-between');
      head.appendChild(el(doc, 'strong', 'imp-za-probe-name', handshake.display_name ?? url.host));
      const badges = el(doc, 'div', 'imp-za-badges');
      badges.append(
        transportBadge(doc, url.baseUrl),
        badge(
          doc,
          compatibility.status === 'compatible'
            ? `v${handshake.protocol_version} · ${shortVersion(handshake.ui_version)}`
            : 'Update needed',
          compatibility.status === 'compatible' ? 'info' : 'warn',
          { size: 'sm' },
        ),
      );
      box.append(head, badges);
      if (url.isCleartextLan) {
        box.appendChild(
          callout(
            doc,
            'warning',
            'Cleartext LAN connection',
            'Traffic over http:// is not encrypted. Use only on a trusted local network.',
            { testId: 'cleartext-warning' },
          ),
        );
      }
      if (compatibility.status !== 'compatible') {
        box.appendChild(callout(doc, 'warning', 'Update needed', compatibility.message, { testId: 'skew-warning' }));
      } else if (!handshake.auth_modes.includes('device_pair')) {
        box.appendChild(
          callout(doc, 'warning', 'Device pairing disabled', DEVICE_PAIR_DISABLED_HINT, {
            testId: 'device-pair-disabled-warning',
          }),
        );
      }
      if (duplicatePairingId) {
        box.appendChild(
          callout(
            doc,
            'info',
            'Already paired',
            'This exact server is already saved. Pairing again creates a separate isolated device slot.',
            { testId: 'duplicate-warning' },
          ),
        );
      }
      if (
        handshake.auth_modes.includes('oidc') &&
        handshake.oidc !== null &&
        (typeof handshake.oidc['authorization_endpoint'] === 'string' ||
          typeof handshake.oidc['start_endpoint'] === 'string') &&
        compatibility.status === 'compatible'
      ) {
        const ssoRow = el(doc, 'div', 'imp-za-btn-row');
        ssoRow.appendChild(
          button(
            doc,
            'Sign in with SSO',
            () => void controller.openSso({ baseUrl: url.baseUrl, oidc: true }),
            { variant: 'secondary', leadingIcon: 'lock', testId: 'oidc-sso-btn' },
          ),
        );
        box.appendChild(ssoRow);
      }
      return box;
    }
    if (probe.kind === 'sso_required') {
      const ssoUrl = probe.url.baseUrl;
      const co = callout(
        doc,
        'info',
        'Proxy SSO sign-in required',
        `Discovery received an identity-provider gate (HTTP ${probe.httpStatus}). Sign in via the isolated auth sheet, then re-check.`,
        { testId: 'probe-sso' },
      );
      const act = el(doc, 'div', 'imp-za-btn-row');
      act.dataset['slot'] = 'actions';
      act.appendChild(
        button(doc, 'Sign in with SSO', () => void controller.openSso({ baseUrl: ssoUrl, oidc: false }), {
          variant: 'primary',
          leadingIcon: 'lock',
          testId: 'proxy-sso-btn',
        }),
      );
      co.appendChild(act);
      return co;
    }
    if (probe.kind === 'legacy') {
      const legacyUrl = probe.url.baseUrl;
      const co = callout(
        doc,
        'warning',
        'Update needed',
        'Upgrade this Impromptu server to pair with the mobile app.',
        { testId: 'probe-legacy' },
      );
      const act = el(doc, 'div', 'imp-za-btn-row');
      act.dataset['slot'] = 'actions';
      act.appendChild(
        button(doc, 'Open in browser', () => void controller.openExternal(legacyUrl), {
          variant: 'secondary',
          leadingIcon: 'external-link',
          testId: 'legacy-browser-btn',
        }),
      );
      co.appendChild(act);
      return co;
    }
    if (probe.kind === 'unreachable' && !suppressUnreachable) {
      return callout(
        doc,
        'danger',
        probe.tlsFailed ? 'TLS verification failed' : 'Server unreachable',
        probe.error,
        { testId: 'probe-unreachable' },
      );
    }
    return null;
  }

  function renderOnboarding(state: ZoneAState): ViewFrame {
    const ob = state.onboarding;
    const hasServers = state.registry.instances.length > 0;
    const leafLabel = ob.replacingPairingId ? 'Re-pair' : hasServers ? 'Add server' : 'Connect';
    const crumbs: BreadcrumbItem[] = hasServers
      ? [
          { label: 'Servers', onPress: () => controller.showSwitcher(), testId: 'header-back' },
          { label: leafLabel },
        ]
      : [{ label: leafLabel }];

    const topbar = renderTopbar(crumbs, [
      iconBtn(doc, 'settings', 'App settings', () => controller.showSettings(), { testId: 'open-settings' }),
      feedbackBtn(),
    ]);

    const nodes: HTMLElement[] = [];
    if (state.bridgeKind === 'unavailable') {
      nodes.push(
        callout(
          doc,
          'warning',
          'Native host unavailable',
          'Open your Impromptu server directly in your browser or install the PWA to connect.',
          { testId: 'host-unavailable-banner' },
        ),
      );
    }
    const notice = renderNotice(state);
    if (notice) nodes.push(notice);

    if (ob.pairErrorMessage) {
      nodes.push(
        callout(
          doc,
          ob.pairErrorCode === 'rate_limited' ? 'warning' : 'danger',
          ob.pairErrorCode === 'identity_mismatch' ? 'Identity changed' : 'Pairing failed',
          ob.pairErrorMessage,
          { testId: 'pair-error' },
        ),
      );
    }

    const retrySlot = el(doc, 'div', 'imp-za-retry-slot');
    const syncRetrySlot = (retry: TailscaleRetryState | null, busy: boolean): void => {
      if (retry) {
        retrySlot.replaceChildren(renderTailscaleRetryCard(retry, busy));
      } else {
        retrySlot.replaceChildren();
      }
    };
    syncRetrySlot(ob.tailscaleRetry, ob.busy);
    nodes.push(retrySlot);

    const cat = category(doc, 'Pair & Connect');
    const desc = el(doc, 'p', 'imp-za-sec-desc');
    desc.append(
      doc.createTextNode('Pair with a self-hosted Impromptu server using a QR code or an 8-character code from '),
      el(doc, 'code', 'imp-za-inline-code', 'Settings → Paired Devices'),
      doc.createTextNode(' in the server web UI.'),
    );
    cat.appendChild(
      sectionHead(
        doc,
        ob.replacingPairingId ? 'Re-pair server' : hasServers ? 'Add server' : 'Connect to your server',
        desc,
      ),
    );

    // Server address & discovery row.
    const urlRow = el(doc, 'div', 'imp-za-form-row');
    const urlHintSlot = el(doc, 'div', 'imp-za-hint-slot');
    const syncHintSlot = (hint: string | null): void => {
      urlHintSlot.replaceChildren();
      if (hint) {
        urlHintSlot.appendChild(callout(doc, 'info', 'Tailscale HTTPS tip', hint, { testId: 'tailscale-hint' }));
      }
    };
    syncHintSlot(ob.tailscaleHint);

    const probeSlot = el(doc, 'div', 'imp-za-probe-slot');
    const syncProbeSlot = (probe: ProbeUiState, suppressUnreachable: boolean): void => {
      const card = renderProbeStatus(probe, suppressUnreachable);
      if (card) probeSlot.replaceChildren(card);
      else probeSlot.replaceChildren();
    };
    syncProbeSlot(ob.probe, ob.tailscaleRetry !== null);

    let qrInpRef: ImpInput | null = null;
    let codeInpRef: ImpInput | null = null;

    const urlInp = input(doc, {
      value: ob.urlInput,
      type: 'url',
      name: 'server_url',
      inputmode: 'url',
      autocomplete: 'url',
      enterkeyhint: 'next',
      placeholder: 'https://home.example.ts.net',
      invalid: ob.urlError !== null,
      disabled: ob.busy,
      testId: 'server-url-input',
      onInput: (v) => {
        mutateDraftQuietly(() => controller.setUrlInput(v));
        const next = controller.state.onboarding;
        syncHintSlot(next.tailscaleHint);
        if (next.tailscaleRetry === null && retrySlot.childElementCount > 0) {
          retrySlot.replaceChildren();
        }
        syncProbeSlot(next.probe, next.tailscaleRetry !== null);
        if (codeInpRef && codeInpRef.value !== next.codeInput) codeInpRef.value = next.codeInput;
        if (qrInpRef && qrInpRef.value !== next.qrUriInput) qrInpRef.value = next.qrUriInput;
      },
      onEnter: () => {
        if (isPairingUriCandidate(controller.state.onboarding.urlInput)) {
          void controller.probeUrl();
        } else {
          focusInputControl('pair-code-input');
        }
      },
    });
    urlRow.appendChild(
      field(doc, 'Server URL', urlInp, {
        hint: 'Defaults to https://. Cleartext http:// is allowed only on LAN or loopback.',
        error: ob.urlError,
        required: true,
      }),
    );

    const qrPasteOpen = showQrPaste || ob.qrError !== null;
    const qrPasteId = 'imp-za-qr-paste';
    const togglePasteBtn = button(
      doc,
      'Paste link',
      () => {
        if (qrPasteOpen) {
          closeQrPaste(true);
        } else {
          showQrPaste = true;
          render(controller.state);
          focusInputControl('qr-uri-input');
        }
      },
      {
        variant: 'ghost',
        size: 'sm',
        leadingIcon: 'link',
        ariaLabel: 'Paste pairing link',
        testId: 'toggle-qr-paste',
      },
    );
    togglePasteBtn.setAttribute('aria-expanded', qrPasteOpen ? 'true' : 'false');
    if (qrPasteOpen) togglePasteBtn.setAttribute('aria-controls', qrPasteId);

    const urlActions = el(doc, 'div', 'imp-za-btn-row');
    urlActions.append(
      button(doc, ob.probe.kind === 'probing' ? 'Checking…' : 'Check server', () => void controller.probeUrl(), {
        variant: 'secondary',
        size: 'sm',
        loading: ob.probe.kind === 'probing',
        disabled: ob.busy,
        testId: 'probe-server-btn',
      }),
      button(doc, 'Scan QR', () => void controller.scanQr(), {
        variant: 'outline',
        size: 'sm',
        disabled: ob.busy,
        testId: 'scan-qr-btn',
      }),
      togglePasteBtn,
    );
    urlRow.append(urlActions, urlHintSlot, probeSlot);

    if (qrPasteOpen) {
      const qrGroup = el(doc, 'div', 'imp-za-qr-paste');
      qrGroup.id = qrPasteId;
      qrGroup.addEventListener('keydown', (ev) => {
        if (ev.key === 'Escape' && !ev.isComposing && !ev.ctrlKey && !ev.metaKey && !ev.altKey && !ev.shiftKey) {
          ev.preventDefault();
          ev.stopPropagation();
          closeQrPaste(true);
        }
      });
      const qrInp = input(doc, {
        value: ob.qrUriInput,
        placeholder: 'https://…/pair#code=…',
        enterkeyhint: 'go',
        invalid: ob.qrError !== null,
        disabled: ob.busy,
        testId: 'qr-uri-input',
        onInput: (v) => {
          showQrPaste = true;
          mutateDraftQuietly(() => controller.setQrUriInput(v));
        },
        onEnter: submitQrPaste,
      });
      qrInpRef = qrInp;
      const qrActions = el(doc, 'div', 'imp-za-btn-row');
      qrActions.append(
        button(doc, 'Review pairing link', submitQrPaste, {
          variant: 'secondary',
          disabled: ob.busy,
          testId: 'qr-uri-submit',
        }),
        button(doc, 'Hide', () => closeQrPaste(true), { variant: 'ghost', testId: 'qr-uri-hide' }),
      );
      qrGroup.append(
        field(doc, 'Pairing link', qrInp, {
          hint: 'Accepts https://…/pair#code=… or impromptu://pair?v=1&… without camera access.',
          error: ob.qrError,
        }),
        qrActions,
      );
      urlRow.appendChild(qrGroup);
    }
    cat.appendChild(urlRow);

    // Pairing code & device label row.
    const codeRow = el(doc, 'div', 'imp-za-form-row');
    const grid = el(doc, 'div', 'imp-za-form-grid');
    const codeInp = input(doc, {
      value: ob.codeInput,
      name: 'pairing_code',
      placeholder: 'K7M4-P9Q2',
      autocomplete: 'one-time-code',
      enterkeyhint: 'go',
      maxlength: 12,
      invalid: ob.codeError !== null,
      disabled: ob.busy,
      className: 'imp-za-code-input',
      testId: 'pair-code-input',
      onInput: (v, target) => {
        const formatted = formatShortCodeInput(v);
        if (target.value !== formatted) target.value = formatted;
        const hadRetryCard = retrySlot.childElementCount > 0;
        mutateDraftQuietly(() => controller.setCodeInput(formatted));
        const next = controller.state.onboarding;
        if (hadRetryCard && next.tailscaleRetry === null) {
          retrySlot.replaceChildren();
          syncProbeSlot(next.probe, false);
        }
        if (qrInpRef && qrInpRef.value !== next.qrUriInput) qrInpRef.value = next.qrUriInput;
      },
      onEnter: () => void controller.prepareCodePairing(),
    });
    codeInpRef = codeInp;
    const labelInp = input(doc, {
      value: ob.deviceLabel,
      name: 'device_label',
      placeholder: 'Phone',
      enterkeyhint: 'go',
      maxlength: 64,
      disabled: ob.busy,
      testId: 'device-label-input',
      onInput: (v) => mutateDraftQuietly(() => controller.setDeviceLabel(v)),
      onEnter: () => void controller.prepareCodePairing(),
    });
    grid.append(
      field(doc, '8-character code', codeInp, {
        hint: 'Single-use, case-insensitive, expires in 5 min.',
        error: ob.codeError,
        required: true,
      }),
      field(doc, 'Device label', labelInp, { hint: 'Shown in Paired Devices on your server.' }),
    );
    const pairActions = el(doc, 'div', 'imp-za-btn-row');
    pairActions.appendChild(
      button(doc, 'Review origin & pair', () => void controller.prepareCodePairing(), {
        variant: 'primary',
        disabled: ob.busy,
        testId: 'prepare-pair-btn',
      }),
    );
    codeRow.append(grid, pairActions);
    cat.appendChild(codeRow);
    nodes.push(cat);

    nodes.push(
      el(
        doc,
        'p',
        'imp-za-footnote',
        'AI outputs come from the server you connect to. Each paired server runs in its own isolated credential and storage partition.',
      ),
    );

    return {
      topbar,
      main: [scrollPane(doc, 'zone-a.onboarding', 'Connect to your server', nodes, true)],
    };
  }

  function renderConfirmOrigin(state: ZoneAState): ViewFrame {
    const c = state.pendingConfirmation;
    if (!c) return renderOnboarding(state);

    const topbar = renderTopbar(
      [
        { label: 'Connect', onPress: () => controller.cancelOriginConfirmation(), testId: 'header-back' },
        { label: 'Confirm origin' },
      ],
      [feedbackBtn()],
    );

    const nodes: HTMLElement[] = [];
    const cat = category(doc, 'Trust Verification', c.isCleartextLan ? 'warn' : 'info');
    cat.appendChild(
      sectionHead(
        doc,
        'Confirm server origin',
        'Verify every field matches the server you intend to trust before exchanging your pairing code.',
      ),
    );
    nodes.push(cat);

    if (c.isCleartextLan) {
      nodes.push(
        callout(
          doc,
          'warning',
          'Cleartext LAN HTTP warning',
          'This server does not use TLS. Your pairing code and session traffic travel unencrypted on the local network.',
          { testId: 'confirm-cleartext-warning' },
        ),
      );
    }
    if (c.duplicatePairingId) {
      nodes.push(
        callout(
          doc,
          'info',
          'Server already paired',
          'Confirming creates a separate isolated pairing slot for this server.',
        ),
      );
    }
    if (c.handshake.base_path !== c.basePath) {
      nodes.push(
        callout(
          doc,
          'warning',
          'Subpath differs from handshake',
          `Probed path is "${c.basePath || '/'}" while the server reported base_path "${c.handshake.base_path || '/'}".`,
        ),
      );
    }

    const panel = el(doc, 'section', 'imp-za-panel');
    panel.dataset['testid'] = 'origin-confirm-card';
    const badges = el(doc, 'div', 'imp-za-badges');
    badges.append(
      transportBadge(doc, c.baseUrl),
      badge(doc, c.source === 'qr' ? 'QR code' : 'Device code', 'info', { size: 'sm' }),
    );
    const dl = el(doc, 'dl', 'imp-za-kv');
    dl.append(
      ...kvRow(doc, 'Display name', c.displayName ?? '(not set)'),
      ...kvRow(doc, 'Scheme', c.scheme, true),
      ...kvRow(doc, 'Host', c.host, true),
      ...kvRow(doc, 'Port', String(c.port), true),
      ...kvRow(doc, 'Base path', c.basePath || '/', true),
      ...kvRow(doc, 'TLS', c.tls ? 'Enabled (HTTPS)' : 'Disabled (cleartext LAN HTTP)'),
      ...kvRow(doc, 'Instance ID', c.instanceId, true),
      ...kvRow(doc, 'Version', `protocol v${c.protocolVersion} · UI ${shortVersion(c.uiVersion)}`, true),
      ...kvRow(doc, 'Device label', c.deviceLabel),
    );
    panel.append(badges, dl);
    nodes.push(panel);

    const dock = el(doc, 'div', 'imp-za-dock imp-za-dock-end');
    dock.append(
      button(doc, 'Cancel', () => controller.cancelOriginConfirmation(), {
        variant: 'ghost',
        disabled: state.onboarding.busy,
        testId: 'cancel-pair-btn',
      }),
      button(doc, 'Confirm & pair', () => void controller.confirmPairing(c.baseUrl), {
        variant: 'primary',
        leadingIcon: 'lock',
        loading: state.onboarding.busy,
        disabled: state.onboarding.busy,
        testId: 'confirm-pair-btn',
      }),
    );

    return {
      topbar,
      main: [scrollPane(doc, 'zone-a.confirm', 'Confirm server origin', nodes, true)],
      bottombar: dock,
    };
  }

  function renderServerEntry(state: ZoneAState, inst: SavedInstance): HTMLElement {
    const status = state.statuses[inst.pairing_id] ?? 'Offline';
    const isOpening = state.openingPairingId === inst.pairing_id;
    const isActive = state.registry.active_pairing_id === inst.pairing_id;
    const name = effectiveDisplayName(inst);

    const entry = el(doc, 'article', 'imp-za-server-entry');
    entry.dataset['pairingId'] = inst.pairing_id;
    if (isActive) entry.dataset['active'] = 'true';

    const head = el(doc, 'div', 'imp-za-server-head');
    const row = doc.createElement('imp-row') as ImpRow;
    row.className = 'imp-za-server-row';
    row.interactive = true;
    row.disabled = isOpening;
    row.selected = isActive;
    row.setAttribute('aria-label', `Open ${name}`);
    row.dataset['testid'] = `open-server-${inst.pairing_id}`;
    row.addEventListener('imp-action', () => {
      if (state.openedPairingId === inst.pairing_id) {
        void controller.resumeInstance(inst.pairing_id);
      } else {
        void controller.openInstance(inst.pairing_id);
      }
    });

    const av = avatar(doc, name, 'sm');
    av.dataset['slot'] = 'leading';

    const main = el(doc, 'div', 'imp-za-server-main');
    const titleLine = el(doc, 'div', 'imp-za-server-title-line');
    titleLine.appendChild(el(doc, 'span', 'imp-za-server-name', name));
    titleLine.appendChild(badge(doc, status, STATUS_TONE[status], { dot: true, size: 'sm' }));
    if (inst.unread_count > 0) {
      titleLine.appendChild(
        badge(doc, String(inst.unread_count), 'accent', { variant: 'solid', size: 'sm', className: 'imp-za-tabular' }),
      );
    }

    // One line of essentials; everything else is in the menu's Server details dialog.
    const meta = el(doc, 'div', 'imp-za-server-meta');
    const address = el(doc, 'span', 'imp-za-server-address', compactAddress(inst.base_url));
    address.title = inst.base_url;
    meta.appendChild(address);
    if (transportInfo(inst.base_url).insecure) {
      meta.appendChild(badge(doc, 'Insecure HTTP', 'warn', { dot: true, size: 'sm' }));
    }
    if (inst.queued_outbox_count > 0) {
      meta.appendChild(
        badge(doc, `${inst.queued_outbox_count} queued`, 'warn', { size: 'sm', className: 'imp-za-tabular' }),
      );
    }
    meta.appendChild(
      el(doc, 'span', 'imp-za-server-times', formatRelativeTime(inst.last_active_at, { now: now() })),
    );
    main.append(titleLine, meta);
    row.append(av, main);

    const menuBtn = button(doc, 'Actions', () => openServerMenu(menuBtn, inst, status), {
      variant: 'ghost',
      leadingIcon: 'more-horizontal',
      iconOnly: true,
      ariaLabel: `Actions for ${name}`,
      testId: `server-menu-${inst.pairing_id}`,
    });
    menuBtn.setAttribute('aria-haspopup', 'menu');
    menuBtn.setAttribute('aria-expanded', 'false');
    head.append(row, menuBtn);
    entry.appendChild(head);

    if (status === 'Re-pair required') {
      const sub = el(doc, 'div', 'imp-za-server-sub');
      sub.appendChild(
        button(doc, 'Re-pair', () => controller.showAddServer({ replacingPairingId: inst.pairing_id }), {
          variant: 'secondary',
          leadingIcon: 'lock',
          testId: `repair-${inst.pairing_id}`,
        }),
      );
      entry.appendChild(sub);
    }

    if (inst.linked_workbenches && inst.linked_workbenches.length > 0) {
      const linksRow = el(doc, 'div', 'imp-za-btn-row');
      linksRow.dataset['testid'] = `linked-workbenches-${inst.pairing_id}`;
      for (const wb of inst.linked_workbenches) {
        const pairedId = wb.paired_pairing_id ?? null;
        linksRow.appendChild(
          button(
            doc,
            pairedId ? wb.label : `Pair ${wb.label}`,
            () => {
              if (pairedId) {
                void controller.openInstance(pairedId);
              } else {
                controller.showAddServer({ url: wb.url });
              }
            },
            {
              variant: 'ghost',
              leadingIcon: 'external-link',
              testId: `linked-wb-${inst.pairing_id}-${wb.id}`,
            },
          ),
        );
      }
      entry.appendChild(linksRow);
    }

    return entry;
  }

  function renderSwitcher(state: ZoneAState): ViewFrame {
    const backTarget = resolveActiveBackInstance(state);
    let backBtn: HTMLButtonElement | null = null;
    if (backTarget) {
      const backLabel = `Back to ${effectiveDisplayName(backTarget)}`;
      const btn = el(doc, 'button', 'imp-za-icon-btn imp-za-back-btn');
      btn.type = 'button';
      btn.dataset['testid'] = 'switcher-back-btn';
      btn.dataset['action'] = 'nav-back';
      btn.dataset['part'] = 'nav-back';
      btn.dataset['icon'] = 'arrow-left';
      btn.setAttribute('aria-label', backLabel);
      btn.title = backLabel;
      if (state.openingPairingId === backTarget.pairing_id) {
        btn.disabled = true;
        btn.setAttribute('aria-busy', 'true');
      }
      btn.append(icon(doc, 'arrow-left', 'md'));
      btn.addEventListener('click', () => {
        if (!btn.disabled) void controller.resumeInstance(backTarget.pairing_id);
      });
      backBtn = btn;
    }
    const topbar = renderTopbar(
      [{ label: 'Servers' }],
      [
        iconBtn(doc, 'refresh-cw', 'Refresh server status', () => void controller.refreshStatuses(), {
          testId: 'refresh-servers',
        }),
        iconBtn(doc, 'settings', 'App settings', () => controller.showSettings(), { testId: 'open-settings' }),
        feedbackBtn(),
      ],
      backBtn,
    );

    const nodes: HTMLElement[] = [];
    const notice = renderNotice(state);
    if (notice) nodes.push(notice);

    const cat = category(doc, `Paired Servers (${state.registry.instances.length})`, 'ok');
    cat.appendChild(
      sectionHead(
        doc,
        'Servers',
        'Each paired server runs in its own isolated storage and credential partition.',
      ),
    );
    const list = el(doc, 'div', 'imp-za-server-list');
    list.dataset['testid'] = 'server-list';
    for (const inst of state.registry.instances) {
      list.appendChild(renderServerEntry(state, inst));
    }
    cat.appendChild(list);
    nodes.push(cat);

    const dock = el(doc, 'div', 'imp-za-dock imp-za-dock-wide');
    dock.append(
      button(doc, 'Add server', () => controller.showAddServer(), {
        variant: 'primary',
        leadingIcon: 'plus',
        testId: 'add-server-btn',
      }),
    );

    return {
      topbar,
      main: [scrollPane(doc, 'zone-a.switcher', 'Servers', nodes, false)],
      bottombar: dock,
    };
  }

  function renderStatus(state: ZoneAState, cardState: StatusCardState): ViewFrame {
    const inst = state.registry.instances.find((i) => i.pairing_id === cardState.pairingId);
    const label = inst ? effectiveDisplayName(inst) : 'Server status';
    const topbar = renderTopbar(
      [
        { label: 'Servers', onPress: () => controller.showSwitcher(), testId: 'header-back' },
        { label },
      ],
      [feedbackBtn(inst)],
    );

    const sc = doc.createElement('imp-state-card') as ImpStateCard;
    const kind: StateCardKind = cardState.kind === 'offline' ? 'offline' : 'error';
    sc.setAttribute('kind', kind);
    sc.setAttribute('title', cardState.title);
    sc.setAttribute('description', cardState.message);
    if (cardState.kind === 'identity_changed' || cardState.kind === 'tls_failed') {
      sc.setAttribute('icon', 'shield-alert');
    }
    sc.dataset['testid'] = 'status-card';

    const meta = el(doc, 'div', 'imp-za-badges imp-za-badges-center');
    meta.append(
      badge(doc, cardState.badge, STATUS_TONE[cardState.badge], { dot: true, size: 'sm' }),
      badge(
        doc,
        `${cardState.queuedOutboxCount} queued ${cardState.queuedOutboxCount === 1 ? 'write' : 'writes'}`,
        cardState.queuedOutboxCount > 0 ? 'warn' : 'neutral',
        { size: 'sm', className: 'imp-za-tabular' },
      ),
    );
    sc.appendChild(meta);
    if (inst) {
      sc.appendChild(el(doc, 'span', 'imp-za-server-url', inst.base_url));
    }
    if (cardState.observedInstanceId && inst) {
      const dl = el(doc, 'dl', 'imp-za-kv');
      dl.append(
        ...kvRow(doc, 'Expected ID', inst.instance_id, true),
        ...kvRow(doc, 'Observed ID', cardState.observedInstanceId, true),
      );
      sc.appendChild(dl);
    }

    const actions = el(doc, 'div', 'imp-za-btn-row imp-za-btn-row-center');
    actions.dataset['slot'] = 'actions';
    if (cardState.canRetry) {
      actions.appendChild(
        button(doc, 'Retry', () => void controller.retryStatusCard(), {
          variant: 'primary',
          leadingIcon: 'refresh-cw',
          loading: state.openingPairingId === cardState.pairingId,
          testId: 'status-retry-btn',
        }),
      );
    }
    if (cardState.canOpenSso && inst) {
      actions.appendChild(
        button(
          doc,
          'Sign in with SSO',
          () => void controller.openSso({ baseUrl: inst.base_url, pairingId: inst.pairing_id }),
          { variant: 'primary', leadingIcon: 'lock', testId: 'status-sso-btn' },
        ),
      );
    }
    if (cardState.canRepair && inst) {
      actions.appendChild(
        button(doc, 'Re-pair server', () => controller.showAddServer({ replacingPairingId: inst.pairing_id }), {
          variant: 'primary',
          leadingIcon: 'lock',
          testId: 'status-repair-btn',
        }),
      );
    }
    if (cardState.canOpenBrowser && inst) {
      actions.appendChild(
        button(doc, 'Open in browser', () => void controller.openExternal(inst.base_url), {
          variant: 'secondary',
          leadingIcon: 'external-link',
          testId: 'status-browser-btn',
        }),
      );
    }
    actions.appendChild(
      button(doc, 'Switch server', () => controller.showSwitcher(), {
        variant: 'secondary',
        testId: 'status-switcher-btn',
      }),
    );
    if (cardState.canDisconnect && inst) {
      const disconnectBtn: ImpButton = button(doc, 'Disconnect & Revoke', () => promptDisconnect(inst, disconnectBtn), {
        variant: 'danger',
        leadingIcon: 'trash',
        testId: 'status-disconnect-btn',
      });
      actions.appendChild(disconnectBtn);
    }
    const statusReportBtn: ImpButton = button(doc, 'Report issue', () => openReportDialog(inst, statusReportBtn), {
      variant: 'ghost',
      leadingIcon: 'bug',
      ariaLabel: 'Report content or issue',
      testId: 'status-report-btn',
    });
    actions.appendChild(statusReportBtn);
    sc.appendChild(actions);

    const nodes: HTMLElement[] = [sc];
    if (cardState.tailscaleHint) {
      nodes.push(callout(doc, 'info', 'Tailscale HTTPS tip', cardState.tailscaleHint));
    }
    return {
      topbar,
      main: [scrollPane(doc, 'zone-a.status', label, nodes, true)],
    };
  }

  function settingRow(
    title: string,
    key: string,
    desc: string,
    controls: readonly HTMLElement[],
    modified = false,
  ): HTMLElement {
    const row = el(doc, 'div', 'imp-za-setting-row');
    if (modified) row.dataset['modified'] = 'true';
    const info = el(doc, 'div', 'imp-za-setting-info');
    info.append(
      el(doc, 'span', 'imp-za-setting-title', title),
      el(doc, 'span', 'imp-za-setting-key', key),
      el(doc, 'p', 'imp-za-setting-desc', desc),
    );
    const ctl = el(doc, 'div', 'imp-za-setting-ctl');
    ctl.append(...controls);
    row.append(info, ctl);
    return row;
  }

  function renderSettings(state: ZoneAState): ViewFrame {
    const prefs = state.registry.prefs;
    const themeId = ownThemeId ?? getResolvedTheme().id;
    const backLabel = state.registry.instances.length > 0 ? 'Servers' : 'Connect';
    const topbar = renderTopbar(
      [
        { label: backLabel, onPress: () => controller.showSwitcher(), testId: 'header-back' },
        { label: 'Settings' },
      ],
      [feedbackBtn()],
    );

    const appCat = category(doc, 'Appearance & Device');
    appCat.appendChild(
      sectionHead(doc, 'App settings', 'Device-only preferences stored outside every paired server.'),
    );

    const presetSel = selectControl(doc, {
      options: buildThemePresetOptions(),
      value: themeId,
      ariaLabel: 'Theme preset',
      testId: 'settings-theme-preset-select',
      onChange: (v) => {
        if ((BUILTIN_THEME_IDS as readonly string[]).includes(v)) {
          persistTheme({ theme: v, scheme: prefs.theme });
          render(controller.state);
        }
      },
    });
    const swatches = el(doc, 'div', 'imp-za-swatches');
    swatches.appendChild(createBrandMark(doc));
    for (const hue of SWATCH_HUES) {
      const dot = el(doc, 'span', 'imp-za-swatch');
      dot.dataset['hue'] = hue;
      dot.setAttribute('aria-hidden', 'true');
      swatches.appendChild(dot);
    }
    swatches.appendChild(el(doc, 'span', undefined, themeId));

    const schemeSel = selectControl(doc, {
      options: SCHEME_OPTIONS,
      value: prefs.theme,
      ariaLabel: 'Appearance theme',
      testId: 'settings-theme-select',
      onChange: (v) => {
        if (v === 'system' || v === 'light' || v === 'dark') {
          if (hasStoredThemePreset()) {
            persistTheme({ scheme: v });
          }
          void controller.updatePrefs({ theme: v });
        }
      },
    });

    const autoSw = doc.createElement('imp-switch') as ImpSwitch;
    autoSw.checked = prefs.auto_open_last_instance;
    autoSw.dataset['testid'] = 'settings-auto-open';
    autoSw.appendChild(doc.createTextNode('Open last active server on launch'));
    autoSw.addEventListener('imp-change', (ev) => {
      const checked = (ev as CustomEvent<SwitchChangeDetail>).detail?.checked ?? autoSw.checked;
      void controller.updatePrefs({ auto_open_last_instance: checked });
    });

    const bioSw = doc.createElement('imp-switch') as ImpSwitch;
    bioSw.checked = prefs.biometric_lock;
    bioSw.dataset['testid'] = 'settings-biometric';
    bioSw.appendChild(doc.createTextNode('Require biometric unlock'));
    bioSw.addEventListener('imp-change', (ev) => {
      const checked = (ev as CustomEvent<SwitchChangeDetail>).detail?.checked ?? bioSw.checked;
      void controller.updatePrefs({ biometric_lock: checked });
    });

    appCat.append(
      settingRow('Theme', 'ui.theme', 'Active visual theme preset.', [presetSel, swatches], themeId !== DEFAULT_THEME_ID),
      settingRow('Color scheme', 'ui.color_scheme', 'Preferred light, dark, or system color scheme.', [schemeSel], prefs.theme !== DEFAULT_COLOR_SCHEME),
      settingRow('Launch behavior', 'app.auto_open_last_instance', 'Resume your last active server when opening the app.', [autoSw], !prefs.auto_open_last_instance),
      settingRow('Device lock', 'app.biometric_lock', 'Prompt for biometrics before opening paired servers.', [bioSw], prefs.biometric_lock),
    );

    const bundleCat = category(doc, 'Web UI');
    bundleCat.appendChild(
      sectionHead(
        doc,
        'Live UI updates',
        'Verified Impromptu Web UI asset bundles with instant fallback to the app-bundled UI.',
      ),
    );
    const uiStatus = state.uiBundle;
    const isHot = uiStatus?.activeSource === 'hot_reload';
    const pendingVersion = uiStatus && !uiStatus.pinnedToBundled ? uiStatus.pendingUpdateVersion : undefined;
    const sourceBadge = badge(
      doc,
      isHot ? 'Live update' : 'Bundled',
      isHot ? 'accent' : 'neutral',
      { dot: true, size: 'sm' },
    );
    sourceBadge.dataset['testid'] = 'settings-ui-bundle-source';
    const versionText = el(
      doc,
      'span',
      'imp-za-bundle-ver imp-za-mono imp-za-tabular',
      uiStatus
        ? isHot
          ? `${uiStatus.activeVersion} (bundled ${uiStatus.bundledVersion})`
          : uiStatus.bundledVersion
        : 'bundled',
    );
    versionText.dataset['testid'] = 'settings-ui-bundle-version';
    const bundleMeta = el(doc, 'div', 'imp-za-bundle-meta');
    bundleMeta.append(sourceBadge, versionText);
    if (pendingVersion) {
      const pendingBadge = badge(doc, `Ready: ${pendingVersion}`, 'accent', { size: 'sm' });
      pendingBadge.dataset['testid'] = 'settings-ui-bundle-pending';
      bundleMeta.appendChild(pendingBadge);
    }

    const bundleControls: HTMLElement[] = [bundleMeta];
    if (pendingVersion) {
      const pendingActions = el(doc, 'div', 'imp-za-btn-row');
      pendingActions.appendChild(
        button(
          doc,
          state.uiBundleBusy ? 'Updating…' : 'Update UI',
          () => void controller.applyUiBundle(),
          {
            variant: 'primary',
            size: 'sm',
            leadingIcon: 'refresh-cw',
            disabled: state.uiBundleBusy,
            testId: 'settings-ui-bundle-apply',
          },
        ),
      );
      bundleControls.push(pendingActions);
    }

    const bundleActions = el(doc, 'div', 'imp-za-btn-row');
    bundleActions.append(
      button(
        doc,
        state.uiBundleBusy ? 'Checking…' : 'Check for UI update',
        () => void controller.checkUiBundle(),
        {
          variant: 'outline',
          size: 'sm',
          leadingIcon: 'refresh-cw',
          disabled: state.uiBundleBusy || Boolean(uiStatus?.pinnedToBundled),
          testId: 'settings-ui-bundle-check',
        },
      ),
      button(
        doc,
        'Reset cached UI',
        () => void controller.resetUiBundle(),
        {
          variant: 'ghost',
          size: 'sm',
          disabled: state.uiBundleBusy || !isHot,
          testId: 'settings-ui-bundle-reset',
        },
      ),
    );

    const pinSw = doc.createElement('imp-switch') as ImpSwitch;
    pinSw.checked = uiStatus?.pinnedToBundled ?? false;
    pinSw.disabled = state.uiBundleBusy;
    pinSw.dataset['testid'] = 'settings-ui-bundle-pin';
    pinSw.appendChild(doc.createTextNode('Pin to app-bundled UI'));
    pinSw.addEventListener('imp-change', (ev) => {
      const checked = (ev as CustomEvent<SwitchChangeDetail>).detail?.checked ?? pinSw.checked;
      void controller.setUiBundlePinned(checked);
    });

    bundleControls.push(bundleActions);

    bundleCat.append(
      settingRow(
        'Active UI bundle',
        'ui.bundle',
        uiStatus?.lastError
          ? `Last check kept current UI: ${uiStatus.lastError}`
          : pendingVersion
            ? `Verified UI update ${pendingVersion} is staged and ready to reload.`
            : 'Auto-synced with every app update; SHA-256 verified before activation.',
        bundleControls,
        isHot || Boolean(pendingVersion),
      ),
      settingRow(
        'Pin bundled UI',
        'ui.bundle.pin_bundled',
        'Disable live UI hot-reloads and always serve the version shipped in the app binary.',
        [pinSw],
        Boolean(uiStatus?.pinnedToBundled),
      ),
    );

    const aboutCat = category(doc, 'About', 'info');
    const dl = el(doc, 'dl', 'imp-za-kv');
    dl.append(
      ...kvRow(doc, 'App version', APP_VERSION, true),
      ...kvRow(doc, 'Protocol range', `v${APP_MIN_PROTO}–v${APP_MAX_PROTO}`, true),
      ...kvRow(doc, 'ImpHost bridge', `v${IMP_HOST_VERSION}`, true),
      ...kvRow(doc, 'Zone A bridge', `v${ZONE_A_BRIDGE_VERSION} (${state.bridgeKind})`, true),
    );
    const reportRow = el(doc, 'div', 'imp-za-btn-row');
    const settingsReportBtn: ImpButton = button(doc, 'Report content or issue', () => openReportDialog(undefined, settingsReportBtn), {
      variant: 'outline',
      size: 'sm',
      leadingIcon: 'bug',
      testId: 'settings-report-btn',
    });
    reportRow.appendChild(settingsReportBtn);
    aboutCat.append(dl, reportRow);

    const noticeEl = renderNotice(state);
    return {
      topbar,
      main: [
        scrollPane(
          doc,
          'zone-a.settings',
          'Settings',
          [...(noticeEl ? [noticeEl] : []), appCat, bundleCat, aboutCat],
          false,
        ),
      ],
    };
  }

  function renderLocked(state: ZoneAState): ViewFrame {
    const sc = doc.createElement('imp-state-card') as ImpStateCard;
    sc.setAttribute('kind', 'empty');
    sc.setAttribute('icon', 'lock');
    sc.setAttribute('title', 'Impromptu is locked');
    sc.setAttribute('description', 'Unlock with biometrics to open your paired servers.');
    const actions = el(doc, 'div', 'imp-za-btn-row imp-za-btn-row-center');
    actions.dataset['slot'] = 'actions';
    actions.append(
      button(
        doc,
        'Unlock',
        () => {
          void (async () => {
            const ok = await controller.unlockBiometric();
            if (ok) {
              const active = state.registry.active_pairing_id;
              if (active) await controller.openInstance(active);
              else controller.showSwitcher();
            }
          })();
        },
        { variant: 'primary', leadingIcon: 'lock', testId: 'unlock-btn' },
      ),
      button(doc, 'Show servers', () => controller.showSwitcher(), { variant: 'ghost' }),
    );
    sc.appendChild(actions);
    return {
      topbar: renderTopbar([{ label: 'Locked' }]),
      main: [scrollPane(doc, 'zone-a.locked', 'Locked', [sc], true)],
    };
  }

  function renderLoading(): ViewFrame {
    const sc = doc.createElement('imp-state-card') as ImpStateCard;
    sc.setAttribute('kind', 'empty');
    sc.setAttribute('title', 'Loading…');
    sc.setAttribute('description', 'Checking saved servers on this device.');
    return {
      topbar: renderTopbar([{ label: 'Impromptu' }]),
      main: [scrollPane(doc, 'zone-a.loading', 'Loading', [sc], true)],
    };
  }

  function render(state: ZoneAState): void {
    if (suppressRender || ac.signal.aborted) return;
    if (prevView !== null && prevView !== state.view) {
      closeOverlays();
      if (state.view !== 'onboarding') showQrPaste = false;
    }
    prevView = state.view;
    syncTheme(state);
    root.dataset['zoneAView'] = state.view;
    root.toggleAttribute('data-embedded', state.embed !== null);

    let frame: ViewFrame;
    switch (state.view) {
      case 'loading':
        frame = renderLoading();
        break;
      case 'locked':
        frame = renderLocked(state);
        break;
      case 'onboarding':
        frame = renderOnboarding(state);
        break;
      case 'confirm_origin':
        frame = renderConfirmOrigin(state);
        break;
      case 'switcher':
        frame = renderSwitcher(state);
        break;
      case 'status':
        frame = state.statusCard ? renderStatus(state, state.statusCard) : renderSwitcher(state);
        break;
      case 'settings':
        frame = renderSettings(state);
        break;
    }

    topbarSlot.replaceChildren(frame.topbar);
    mainSlot.replaceChildren(...frame.main);
    if (frame.bottombar) {
      bottombarSlot.hidden = false;
      bottombarSlot.replaceChildren(frame.bottombar);
    } else {
      bottombarSlot.hidden = true;
      bottombarSlot.replaceChildren();
    }
    syncEmbedChrome();
  }

  const OverlayObs = win?.MutationObserver;
  const overlayObs = OverlayObs ? new OverlayObs(syncEmbedChrome) : null;
  overlayObs?.observe(overlayHost, { subtree: true, childList: true, attributes: true, attributeFilter: ['open'] });
  ac.signal.addEventListener('abort', () => overlayObs?.disconnect(), { once: true });

  const checkHeldExpiry = (): void => {
    if (doc.visibilityState === 'hidden') return;
    if (controller.expireHeldPairingIfNeeded()) return;
    const retry = controller.state.onboarding.tailscaleRetry;
    const expiryEl = root.querySelector<HTMLElement>('[data-testid="tailscale-retry-expiry"]');
    if (retry && expiryEl) {
      expiryEl.textContent = formatRetryExpiry(retry.expiresAt);
    }
  };
  doc.addEventListener('visibilitychange', checkHeldExpiry, { signal: ac.signal });
  win?.addEventListener('focus', checkHeldExpiry, { signal: ac.signal });
  doc.addEventListener(
    'keydown',
    (ev) => {
      if (ev.key !== 'Escape' || ev.defaultPrevented || ev.altKey || ev.ctrlKey || ev.metaKey || ev.shiftKey) return;
      const cur = controller.state;
      if (cur.view !== 'switcher') return;
      if (
        doc.querySelector(
          'imp-dialog[open], imp-confirm-gate[open], imp-menu[open], imp-sheet[open], imp-drawer[open], imp-popover[open], imp-select[open]',
        )
      ) {
        return;
      }
      const backTarget = resolveActiveBackInstance(cur);
      if (!backTarget || cur.openingPairingId === backTarget.pairing_id) return;
      ev.preventDefault();
      void controller.resumeInstance(backTarget.pairing_id);
    },
    { signal: ac.signal },
  );

  // Keep the outer pinned viewport at (0, 0) while unzoomed; <imp-shell> owns keyboard sizing.
  win?.addEventListener('resize', resetWindowScroll, { passive: true, signal: ac.signal });
  win?.addEventListener('orientationchange', resetWindowScroll, { passive: true, signal: ac.signal });
  win?.addEventListener('scroll', resetWindowScroll, { passive: true, signal: ac.signal });
  mainSlot.addEventListener(
    'focusin',
    (ev) => {
      if (isEditableElement(ev.target as Element | null)) revealFocusedInScroll();
    },
    { passive: true, signal: ac.signal },
  );

  // Keep the focused input or expanded Paste-link panel visible when the soft keyboard shrinks mainSlot.
  let lastMainHeight = 0;
  const ResizeObs = win?.ResizeObserver ?? (typeof ResizeObserver === 'function' ? ResizeObserver : null);
  const mainResizeObs = ResizeObs
    ? new ResizeObs((entries) => {
        resetWindowScroll();
        const nextH = entries[0]?.contentRect.height ?? mainSlot.getBoundingClientRect().height;
        if (lastMainHeight > 0 && nextH > 0 && nextH < lastMainHeight - 1) {
          revealFocusedInScroll();
        }
        lastMainHeight = nextH;
      })
    : null;
  mainResizeObs?.observe(mainSlot);
  ac.signal.addEventListener('abort', () => mainResizeObs?.disconnect(), { once: true });

  const unsub = controller.subscribe(render);
  render(controller.state);

  return () => {
    unsub();
    ac.abort();
    closeOverlays();
    setFocusRestoreGuard(null);
    root.replaceChildren();
  };
}
