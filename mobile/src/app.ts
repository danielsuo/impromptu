// Zone A Light-DOM companion shell UI built exclusively with @imp/{theme,core,components}
// and semantic --imp-* tokens (specs/mobile-native.md §2.4, §3.4–§3.5, §4.2, §6).

import '@imp/components/avatar';
import type { AvatarSize, ImpAvatar } from '@imp/components/avatar';
import '@imp/components/badge';
import type { BadgeTone, ImpBadge } from '@imp/components/badge';
import '@imp/components/button';
import type { ButtonVariant, ImpButton } from '@imp/components/button';
import '@imp/components/callout';
import type { CalloutTone, ImpCallout } from '@imp/components/callout';
import '@imp/components/chip';
import type { ImpChip } from '@imp/components/chip';
import { confirmGate } from '@imp/components/confirm_gate';
import '@imp/components/dialog';
import type { ImpDialog } from '@imp/components/dialog';
import '@imp/components/drawer';
import type { ImpDrawer } from '@imp/components/drawer';
import '@imp/components/feed';
import type { ImpFeed } from '@imp/components/feed';
import '@imp/components/field';
import type { ImpField } from '@imp/components/field';
import '@imp/components/icon';
import type { IconName, ImpIcon } from '@imp/components/icon';
import '@imp/components/input';
import type { ImpInput, InputValueDetail } from '@imp/components/input';
import '@imp/components/list';
import type { ImpList, ListActivateDetail } from '@imp/components/list';
import '@imp/components/menu';
import type { ImpMenu, MenuItem } from '@imp/components/menu';
import '@imp/components/message';
import type { ImpMessage } from '@imp/components/message';
import '@imp/components/omnibox';
import type { ImpOmnibox, OmniboxItem, OmniboxProvider } from '@imp/components/omnibox';
import { clearOmniboxPersistence, setOmniboxPersistenceHost } from '@imp/components/omnibox_helpers';
import '@imp/components/pane';
import type { ImpPane } from '@imp/components/pane';
import '@imp/components/popover';
import type { ImpPopover } from '@imp/components/popover';
import '@imp/components/row';
import type { ImpRow } from '@imp/components/row';
import '@imp/components/select';
import type { ImpSelect, SelectOption } from '@imp/components/select';
import '@imp/components/shell';
import '@imp/components/state_card';
import type { ImpStateCard, StateCardKind } from '@imp/components/state_card';
import '@imp/components/switch';
import type { ImpSwitch, SwitchChangeDetail } from '@imp/components/switch';
import '@imp/components/textarea';
import type { ImpTextarea, TextareaValueDetail } from '@imp/components/textarea';
import { formatRelativeTime } from '@imp/core/format';
import {
  BUILTIN_THEME_IDS,
  DEFAULT_COLOR_SCHEME,
  DEFAULT_THEME_ID,
  THEME_STORAGE_KEY,
  getResolvedTheme,
  listThemes,
  onThemeChange,
  setTheme,
} from '@imp/theme';

import {
  type DemoTab,
  type StatusCardState,
  type ZoneAController,
  type ZoneAState,
  type ZoneAView,
} from './controller.js';
import type { DemoAgent, DemoMessage, DemoSnapshot, DemoTask, DemoTaskPriority, DemoTaskStatus } from './demo.js';
import {
  APP_MAX_PROTO,
  APP_MIN_PROTO,
  APP_VERSION,
  IMP_HOST_VERSION,
  normalizeServerUrl,
} from './discovery.js';
import { ZONE_A_BRIDGE_VERSION } from './host_bridge.js';
import { formatShortCodeInput } from './pairing.js';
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
// Canonical Concept B5 Prompt-Cursor `i` geometry from ui/src/logo.rs (guarded by sync_theme.py --check).
const LOGO_GLYPH_BODY_PATH = 'M24 24H36V52H28V30H24Z';
const LOGO_GLYPH_DOT_X = '28';
const LOGO_GLYPH_DOT_Y = '12';
const LOGO_GLYPH_DOT_SIZE = '8';
const LOGO_GLYPH_DOT_RX = '1.25';
const RAIL_MEDIA = '(min-width: 600px)';
const SPLIT_MEDIA = '(min-width: 900px)';

const STATUS_TONE: Readonly<Record<InstanceStatus, BadgeTone>> = {
  Connected: 'ok',
  Online: 'ok',
  Offline: 'neutral',
  'Re-pair required': 'warn',
  'Update needed': 'warn',
  'Identity changed': 'danger',
};

const TASK_STATUS_LABEL: Readonly<Record<DemoTaskStatus, string>> = {
  todo: 'To do',
  in_progress: 'In progress',
  in_review: 'In review',
  done: 'Done',
};

const TASK_STATUS_TONE: Readonly<Record<DemoTaskStatus, BadgeTone>> = {
  todo: 'neutral',
  in_progress: 'accent',
  in_review: 'info',
  done: 'ok',
};

const TASK_STATUS_OPTIONS: readonly SelectOption[] = [
  { value: 'todo', label: 'To do' },
  { value: 'in_progress', label: 'In progress' },
  { value: 'in_review', label: 'In review' },
  { value: 'done', label: 'Done' },
];

const TASK_PRIORITY_OPTIONS: readonly SelectOption[] = [
  { value: '1', label: 'P1' },
  { value: '2', label: 'P2' },
  { value: '3', label: 'P3' },
];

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

type TaskFilter = 'all' | DemoTaskStatus;

type ThreadFeedItem =
  | { readonly kind: 'message'; readonly id: string; readonly msg: DemoMessage }
  | { readonly kind: 'divider'; readonly id: string; readonly count: number };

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
  readonly rail?: HTMLElement | null;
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

function transportBadge(doc: Document, baseUrl: string): ImpBadge {
  const parsed = normalizeServerUrl(baseUrl, { requireExplicitScheme: true });
  if (parsed.ok && parsed.value.isCleartextLan) {
    return badge(doc, 'Cleartext LAN HTTP', 'warn', { dot: true, size: 'sm' });
  }
  if (parsed.ok && parsed.value.hostKind === 'tailscale_dns') {
    return badge(doc, 'HTTPS · Tailscale', 'ok', { size: 'sm' });
  }
  return badge(doc, 'HTTPS · TLS', 'ok', { size: 'sm' });
}

function kvRow(doc: Document, label: string, value: string, mono = false): [HTMLElement, HTMLElement] {
  const dt = el(doc, 'dt', 'imp-za-kv-key', label);
  const dd = el(doc, 'dd', mono ? 'imp-za-kv-val imp-za-mono' : 'imp-za-kv-val', value);
  return [dt, dd];
}

function shortVersion(v: string): string {
  return v.length > 10 ? v.slice(0, 8) : v;
}

function replyLabel(count: number): string {
  return count === 1 ? '1 reply' : `${count} replies`;
}

function statusPillTone(label: string): BadgeTone {
  if (label.startsWith('Done')) return 'ok';
  if (label.startsWith('In review')) return 'info';
  return 'accent';
}

function agentRoleTone(role: string): BadgeTone {
  const rk = role.toLowerCase();
  if (rk.includes('lead')) return 'accent';
  if (rk.includes('review') || rk.includes('audit')) return 'info';
  return 'neutral';
}

function hasStoredThemePreset(): boolean {
  try {
    return globalThis.localStorage?.getItem(THEME_STORAGE_KEY) !== null;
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

  // Keep <imp-omnibox> drafts and frecency strictly in memory (zero Tier 1/2/3 localStorage I/O).
  setOmniboxPersistenceHost({ persist: false });

  root.classList.add('imp-za');
  const shell = doc.createElement('imp-shell');
  shell.className = 'imp-za-shell';
  shell.dataset['widget'] = 'zone-a.shell';

  const topbarSlot = el(doc, 'header', 'imp-za-topbar-slot');
  topbarSlot.dataset['slot'] = 'topbar';

  const railSlot = el(doc, 'aside', 'imp-za-rail-slot');
  railSlot.dataset['slot'] = 'rail';
  railSlot.hidden = true;

  const mainSlot = el(doc, 'main', 'imp-za-main-slot');
  mainSlot.dataset['slot'] = 'main';

  const bottombarSlot = el(doc, 'footer', 'imp-za-bottombar-slot');
  bottombarSlot.dataset['slot'] = 'bottombar';
  bottombarSlot.hidden = true;

  shell.append(topbarSlot, railSlot, mainSlot, bottombarSlot);
  const overlayHost = el(doc, 'div', 'imp-za-overlays');
  root.replaceChildren(shell, overlayHost);

  let appliedScheme: ThemePref | null = null;
  let prevView: ZoneAView | null = null;
  let suppressRender = false;
  let showQrPaste = false;
  let showTaskFilter = false;
  let demoTaskFilter: TaskFilter = 'all';
  let demoSelectedTaskId: string | null = null;
  let demoSelectedAgentId: string | null = null;
  const demoDrafts = new Map<string, string>();

  const railMq = win?.matchMedia?.(RAIL_MEDIA) ?? null;
  const splitMq = win?.matchMedia?.(SPLIT_MEDIA) ?? null;
  const isRailMode = (): boolean => (railMq ? railMq.matches : (win?.innerWidth ?? 0) >= 600);
  const isSplitMode = (): boolean => (splitMq ? splitMq.matches : (win?.innerWidth ?? 0) >= 900);

  function syncThemeColorMeta(schemePref?: ThemePref): void {
    const scheme = schemePref ?? appliedScheme ?? controller.state.registry.prefs.theme;
    const csMeta = doc.querySelector('meta[name="color-scheme"]');
    if (csMeta) {
      csMeta.setAttribute('content', scheme === 'light' || scheme === 'dark' ? scheme : 'light dark');
    }
    const meta = doc.querySelector('meta[name="theme-color"]');
    if (!meta || !win) return;
    const bg = win.getComputedStyle(topbarSlot).backgroundColor.trim();
    if (bg && bg !== 'transparent') meta.setAttribute('content', bg);
  }

  function syncTheme(pref: ThemePref): void {
    if (appliedScheme === pref) return;
    appliedScheme = pref;
    // persist: false keeps boot and Try Demo free of localStorage writes;
    // Tier 2 InstanceRegistry.prefs.theme is the single source of truth for color scheme.
    setTheme({ scheme: pref }, { persist: false });
    syncThemeColorMeta(pref);
  }

  function clearDemoLocalState(): void {
    showTaskFilter = false;
    demoTaskFilter = 'all';
    demoSelectedTaskId = null;
    demoSelectedAgentId = null;
    demoDrafts.clear();
    clearOmniboxPersistence();
  }

  function mutateDraftQuietly(fn: () => void): void {
    suppressRender = true;
    try {
      fn();
    } finally {
      suppressRender = false;
    }
  }

  function closeOverlays(): void {
    overlayHost.replaceChildren();
  }

  function openRenameDialog(inst: SavedInstance): void {
    closeOverlays();
    const dlg = doc.createElement('imp-dialog') as ImpDialog;
    dlg.setAttribute('size', 'sm');
    dlg.setAttribute('title', 'Rename server alias');
    dlg.setAttribute('description', 'Stored only on this device. Leave blank to use the server name.');
    let draft = inst.alias ?? '';
    const inp = input(doc, {
      value: draft,
      placeholder: inst.display_name ?? new URL(inst.base_url).host,
      maxlength: 80,
      testId: 'rename-alias-input',
      onInput: (v) => {
        draft = v;
      },
    });
    const actions = el(doc, 'div', 'imp-za-dialog-actions');
    actions.dataset['slot'] = 'actions';
    const close = (): void => {
      dlg.open = false;
      dlg.remove();
    };
    actions.append(
      button(doc, 'Cancel', close, { variant: 'ghost' }),
      button(
        doc,
        'Save alias',
        () => {
          close();
          void controller.renameAlias(inst.pairing_id, draft);
        },
        { variant: 'primary', testId: 'rename-alias-save' },
      ),
    );
    dlg.append(field(doc, 'Local alias', inp), actions);
    dlg.addEventListener('imp-close', () => dlg.remove());
    overlayHost.appendChild(dlg);
    dlg.open = true;
  }

  function openReportDialog(inst?: SavedInstance): void {
    closeOverlays();
    const dlg = doc.createElement('imp-dialog') as ImpDialog;
    dlg.setAttribute('size', 'sm');
    dlg.setAttribute('title', 'Report content or issue');
    dlg.setAttribute(
      'description',
      inst
        ? `Report an issue with ${effectiveDisplayName(inst)} (${inst.base_url}) without loading its UI.`
        : 'Report an app issue or unsafe content. AI outputs come from your chosen server.',
    );
    let summary = '';
    const ta = doc.createElement('imp-textarea') as ImpTextarea;
    ta.setAttribute('rows', '4');
    ta.setAttribute('maxlength', '2000');
    ta.setAttribute('placeholder', 'Describe what happened…');
    ta.dataset['testid'] = 'report-summary-input';
    ta.addEventListener('imp-input', (ev) => {
      summary = (ev as CustomEvent<TextareaValueDetail>).detail?.value ?? ta.value;
    });
    const fld = field(doc, 'Summary', ta, { required: true });
    const actions = el(doc, 'div', 'imp-za-dialog-actions');
    actions.dataset['slot'] = 'actions';
    const close = (): void => {
      dlg.open = false;
      dlg.remove();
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
    dlg.append(fld, actions);
    dlg.addEventListener('imp-close', () => dlg.remove());
    overlayHost.appendChild(dlg);
    dlg.open = true;
  }

  function promptDisconnect(inst: SavedInstance): void {
    closeOverlays();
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
    closeOverlays();
    const menu = doc.createElement('imp-menu') as ImpMenu;
    menu.placement = 'bottom-end';
    menu.dataset['testid'] = `server-menu-list-${inst.pairing_id}`;
    const items: MenuItem[] = [];
    if (status === 'Re-pair required') {
      items.push({ id: 'repair', label: 'Re-pair server' });
    }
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
      else if (id === 'rename') openRenameDialog(inst);
      else if (id === 'report') openReportDialog(inst);
      else if (id === 'disconnect') promptDisconnect(inst);
    });
    menu.addEventListener('imp-close', () => menu.remove());
    overlayHost.appendChild(menu);
    menu.show(anchor);
  }

  function openNewTaskDialog(): void {
    closeOverlays();
    const dlg = doc.createElement('imp-dialog') as ImpDialog;
    dlg.setAttribute('size', 'sm');
    dlg.setAttribute('title', 'New demo task');
    dlg.setAttribute('description', 'Stored only in memory for this offline demo session.');
    let titleDraft = '';
    let prioDraft: DemoTaskPriority = 2;
    const close = (): void => {
      dlg.open = false;
      dlg.remove();
    };
    const submit = (): void => {
      const clean = titleDraft.trim();
      if (!clean) {
        titleField.setAttribute('error', 'Enter a task title.');
        return;
      }
      close();
      void controller.createDemoTask(clean, prioDraft);
    };
    const titleInp = input(doc, {
      value: '',
      placeholder: 'Add a demo task…',
      maxlength: 160,
      testId: 'demo-task-input',
      onInput: (v) => {
        titleDraft = v;
        if (v.trim()) titleField.removeAttribute('error');
      },
      onEnter: submit,
    });
    const titleField = field(doc, 'Title', titleInp, { required: true });
    const prioSel = selectControl(doc, {
      options: TASK_PRIORITY_OPTIONS,
      value: String(prioDraft),
      ariaLabel: 'Task priority',
      testId: 'demo-task-priority',
      onChange: (v) => {
        prioDraft = v === '1' ? 1 : v === '3' ? 3 : 2;
      },
    });
    const body = el(doc, 'div', 'imp-za-dialog-body');
    body.append(titleField, field(doc, 'Priority', prioSel));
    const actions = el(doc, 'div', 'imp-za-dialog-actions');
    actions.dataset['slot'] = 'actions';
    actions.append(
      button(doc, 'Cancel', close, { variant: 'ghost' }),
      button(doc, 'Add task', submit, { variant: 'primary', leadingIcon: 'plus', testId: 'demo-add-task-btn' }),
    );
    dlg.append(body, actions);
    dlg.addEventListener('imp-close', () => dlg.remove());
    overlayHost.appendChild(dlg);
    dlg.open = true;
  }

  function resetDemo(): void {
    closeOverlays();
    clearDemoLocalState();
    void controller.resetDemo();
  }

  function exitDemo(): void {
    closeOverlays();
    clearDemoLocalState();
    controller.exitDemo();
  }

  function openChannelsDrawer(snapshot: DemoSnapshot, activeChannel: string): void {
    closeOverlays();
    const drawer = doc.createElement('imp-drawer') as ImpDrawer;
    drawer.side = 'start';
    drawer.setAttribute('size', 'sm');
    drawer.setAttribute('title', 'Channels');
    drawer.dataset['testid'] = 'demo-channels-drawer';

    const list = el(doc, 'div', 'imp-za-drawer-list');
    for (const ch of snapshot.channels) {
      const row = doc.createElement('imp-row') as ImpRow;
      row.title = `#${ch.name}`;
      row.subtitle = ch.topic;
      row.interactive = true;
      row.selected = ch.name === activeChannel;
      row.dataset['testid'] = `demo-channel-${ch.name}`;
      const count = snapshot.messages.filter((m) => m.channel === ch.name && m.threadId === null).length;
      const trail = el(doc, 'span', 'imp-za-tabular', String(count));
      trail.dataset['slot'] = 'trailing';
      row.appendChild(trail);
      row.addEventListener('imp-action', () => {
        drawer.open = false;
        drawer.remove();
        if (controller.state.demo?.tab !== 'channels') controller.setDemoTab('channels');
        controller.setDemoChannel(ch.name);
      });
      list.appendChild(row);
    }

    const footer = el(doc, 'div', 'imp-za-drawer-footer');
    footer.dataset['slot'] = 'footer';
    footer.append(
      button(doc, 'Reset Demo', resetDemo, { variant: 'ghost', leadingIcon: 'refresh-cw' }),
      button(doc, 'Exit to Servers', exitDemo, { variant: 'outline', leadingIcon: 'arrow-left' }),
    );
    drawer.append(list, footer);
    drawer.addEventListener('imp-close', () => drawer.remove());
    overlayHost.appendChild(drawer);
    drawer.show();
  }

  function renderTopbar(crumbs: readonly BreadcrumbItem[], trailing: readonly HTMLElement[] = []): HTMLElement {
    const bar = el(doc, 'div', 'imp-za-topbar');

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
    ]);

    const nodes: HTMLElement[] = [];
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

    const cat = category(doc, 'Pair & Connect');
    const desc = el(doc, 'p', 'imp-za-sec-desc');
    desc.append(
      doc.createTextNode('Pair with a self-hosted Impromptu server using a QR code or an 8-character code from '),
      el(doc, 'code', 'imp-za-inline-code', 'imp pair'),
      doc.createTextNode('.'),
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

    const urlInp = input(doc, {
      value: ob.urlInput,
      type: 'url',
      name: 'server_url',
      inputmode: 'url',
      autocomplete: 'url',
      placeholder: 'https://home.example.ts.net',
      invalid: ob.urlError !== null,
      disabled: ob.busy,
      testId: 'server-url-input',
      onInput: (v) => {
        mutateDraftQuietly(() => controller.setUrlInput(v));
        syncHintSlot(controller.state.onboarding.tailscaleHint);
      },
      onEnter: () => void controller.probeUrl(),
    });
    urlRow.appendChild(
      field(doc, 'Server URL', urlInp, {
        hint: 'Defaults to https://. Cleartext http:// is allowed only on LAN or loopback.',
        error: ob.urlError,
        required: true,
      }),
    );

    const urlActions = el(doc, 'div', 'imp-za-btn-row');
    urlActions.append(
      button(doc, ob.probe.kind === 'probing' ? 'Checking…' : 'Check server', () => void controller.probeUrl(), {
        variant: 'secondary',
        loading: ob.probe.kind === 'probing',
        disabled: ob.busy,
        testId: 'probe-server-btn',
      }),
      button(doc, 'Scan QR', () => void controller.scanQr(), {
        variant: 'outline',
        disabled: ob.busy,
        testId: 'scan-qr-btn',
      }),
    );
    if (!showQrPaste && !ob.qrError) {
      urlActions.appendChild(
        button(
          doc,
          'Paste link',
          () => {
            showQrPaste = true;
            render(controller.state);
          },
          {
            variant: 'ghost',
            leadingIcon: 'link',
            ariaLabel: 'Paste pairing link',
            testId: 'toggle-qr-paste',
          },
        ),
      );
    }
    urlRow.append(urlActions, urlHintSlot);

    if (ob.probe.kind === 'verified') {
      const { url, handshake, compatibility, duplicatePairingId } = ob.probe;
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
      if (handshake.auth_modes.includes('oidc') && compatibility.status === 'compatible') {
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
      urlRow.appendChild(box);
    } else if (ob.probe.kind === 'sso_required') {
      const ssoUrl = ob.probe.url.baseUrl;
      const co = callout(
        doc,
        'info',
        'Proxy SSO sign-in required',
        `Discovery received an identity-provider gate (HTTP ${ob.probe.httpStatus}). Sign in via the isolated auth sheet, then re-check.`,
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
      urlRow.appendChild(co);
    } else if (ob.probe.kind === 'legacy') {
      const legacyUrl = ob.probe.url.baseUrl;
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
      urlRow.appendChild(co);
    } else if (ob.probe.kind === 'unreachable') {
      urlRow.appendChild(
        callout(
          doc,
          'danger',
          ob.probe.tlsFailed ? 'TLS verification failed' : 'Server unreachable',
          ob.probe.error,
          { testId: 'probe-unreachable' },
        ),
      );
    }

    if (showQrPaste || ob.qrError) {
      const qrInp = input(doc, {
        value: ob.qrUriInput,
        placeholder: 'impromptu://pair?v=1&url=…&code=…',
        invalid: ob.qrError !== null,
        testId: 'qr-uri-input',
        onInput: (v) => mutateDraftQuietly(() => controller.setQrUriInput(v)),
        onEnter: () => void controller.handlePairingUri(controller.state.onboarding.qrUriInput),
      });
      const qrActions = el(doc, 'div', 'imp-za-btn-row');
      qrActions.append(
        button(
          doc,
          'Review pairing link',
          () => void controller.handlePairingUri(controller.state.onboarding.qrUriInput),
          { variant: 'secondary', testId: 'qr-uri-submit' },
        ),
        button(
          doc,
          'Hide',
          () => {
            showQrPaste = false;
            if (ob.qrError) controller.setQrUriInput('');
            else render(controller.state);
          },
          { variant: 'ghost' },
        ),
      );
      urlRow.append(field(doc, 'Pairing link', qrInp, { error: ob.qrError }), qrActions);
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
      maxlength: 12,
      invalid: ob.codeError !== null,
      disabled: ob.busy,
      className: 'imp-za-code-input',
      testId: 'pair-code-input',
      onInput: (v, target) => {
        const formatted = formatShortCodeInput(v);
        if (target.value !== formatted) target.value = formatted;
        mutateDraftQuietly(() => controller.setCodeInput(formatted));
      },
      onEnter: () => void controller.prepareCodePairing(),
    });
    const labelInp = input(doc, {
      value: ob.deviceLabel,
      name: 'device_label',
      placeholder: 'Phone',
      maxlength: 64,
      disabled: ob.busy,
      testId: 'device-label-input',
      onInput: (v) => mutateDraftQuietly(() => controller.setDeviceLabel(v)),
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

    // Docked above-the-fold Try Demo + Report bar.
    const dock = el(doc, 'div', 'imp-za-dock');
    dock.dataset['hideOnKb'] = '';
    const dockStart = el(doc, 'div', 'imp-za-dock-start');
    dockStart.append(
      button(doc, 'Try Demo', () => void controller.enterDemo(), {
        variant: 'outline',
        leadingIcon: 'play',
        testId: 'try-demo-btn',
      }),
      el(doc, 'span', 'imp-za-dock-hint', 'Offline · nothing saved'),
    );
    dock.append(
      dockStart,
      iconBtn(doc, 'message-square-warning', 'Report content or issue', () => openReportDialog(), {
        testId: 'report-issue-btn',
      }),
    );

    return {
      topbar,
      main: [scrollPane(doc, 'zone-a.onboarding', 'Connect to your server', nodes, true)],
      bottombar: dock,
    };
  }

  function renderConfirmOrigin(state: ZoneAState): ViewFrame {
    const c = state.pendingConfirmation;
    if (!c) return renderOnboarding(state);

    const topbar = renderTopbar([
      { label: 'Connect', onPress: () => controller.cancelOriginConfirmation(), testId: 'header-back' },
      { label: 'Confirm origin' },
    ]);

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
    row.addEventListener('imp-action', () => void controller.openInstance(inst.pairing_id));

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

    const badges = el(doc, 'div', 'imp-za-badges');
    badges.append(
      transportBadge(doc, inst.base_url),
      badge(doc, `v${inst.handshake.protocol_version} · ${shortVersion(inst.handshake.ui_version)}`, 'neutral', {
        variant: 'outline',
        size: 'sm',
      }),
    );
    const pushModes = supportedPushModes(inst);
    if (pushModes.length > 0) {
      badges.appendChild(
        badge(doc, inst.push.enabled && inst.push.mode ? `Push: ${inst.push.mode}` : 'Push: off', 'info', {
          size: 'sm',
        }),
      );
    }
    if (inst.queued_outbox_count > 0) {
      badges.appendChild(
        badge(doc, `${inst.queued_outbox_count} queued`, 'warn', { size: 'sm', className: 'imp-za-tabular' }),
      );
    }

    const refNow = now();
    const times = el(
      doc,
      'span',
      'imp-za-server-times',
      `Connected ${formatRelativeTime(inst.last_connected_at, { now: refNow })} · Active ${formatRelativeTime(inst.last_active_at, { now: refNow })}`,
    );
    main.append(titleLine, el(doc, 'span', 'imp-za-server-url', inst.base_url), badges, times);

    const trail = icon(doc, 'chevron-right', 'sm');
    trail.dataset['slot'] = 'trailing';
    row.append(av, main, trail);

    const menuBtn = button(doc, 'Actions', () => openServerMenu(menuBtn, inst, status), {
      variant: 'ghost',
      leadingIcon: 'more-horizontal',
      iconOnly: true,
      ariaLabel: `Actions for ${name}`,
      testId: `server-menu-${inst.pairing_id}`,
    });
    head.append(row, menuBtn);
    entry.appendChild(head);

    if (pushModes.length > 0 || status === 'Re-pair required') {
      const sub = el(doc, 'div', 'imp-za-server-sub');
      if (pushModes.length > 0) {
        const optsList: SelectOption[] = [
          { value: 'off', label: 'Off' },
          ...pushModes.map((m) => ({ value: m, label: m === 'e2ee' ? 'Encrypted (E2EE)' : 'Wake only' })),
        ];
        const pushSel = selectControl(doc, {
          options: optsList,
          value: inst.push.enabled && inst.push.mode ? inst.push.mode : 'off',
          ariaLabel: `Push notifications for ${name}`,
          testId: `push-mode-${inst.pairing_id}`,
          onChange: (v) => {
            if (v === 'off' || v === 'e2ee' || v === 'wake') {
              void controller.setPushMode(inst.pairing_id, v as PushMode | 'off');
            }
          },
        });
        const wrap = el(doc, 'div', 'imp-za-server-push');
        wrap.appendChild(
          field(doc, 'Push notifications', pushSel, {
            hint: 'Transient encrypted relay forwarding when enabled.',
          }),
        );
        sub.appendChild(wrap);
      }
      if (status === 'Re-pair required') {
        sub.appendChild(
          button(doc, 'Re-pair', () => controller.showAddServer({ replacingPairingId: inst.pairing_id }), {
            variant: 'secondary',
            leadingIcon: 'lock',
            testId: `repair-${inst.pairing_id}`,
          }),
        );
      }
      entry.appendChild(sub);
    }

    return entry;
  }

  function renderSwitcher(state: ZoneAState): ViewFrame {
    const topbar = renderTopbar(
      [{ label: 'Servers' }],
      [
        iconBtn(doc, 'refresh-cw', 'Refresh server status', () => void controller.refreshStatuses(), {
          testId: 'refresh-servers',
        }),
        iconBtn(doc, 'settings', 'App settings', () => controller.showSettings(), { testId: 'open-settings' }),
      ],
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
      button(doc, 'Try Demo', () => void controller.enterDemo(), {
        variant: 'outline',
        leadingIcon: 'play',
        testId: 'try-demo-btn',
      }),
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
    const topbar = renderTopbar([
      { label: 'Servers', onPress: () => controller.showSwitcher(), testId: 'header-back' },
      { label },
    ]);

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
      actions.appendChild(
        button(doc, 'Disconnect & Revoke', () => promptDisconnect(inst), {
          variant: 'danger',
          leadingIcon: 'trash',
          testId: 'status-disconnect-btn',
        }),
      );
    }
    actions.appendChild(
      button(doc, 'Report issue', () => openReportDialog(inst), {
        variant: 'ghost',
        leadingIcon: 'message-square-warning',
        ariaLabel: 'Report content or issue',
        testId: 'status-report-btn',
      }),
    );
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
    const resolved = getResolvedTheme();
    const backLabel = state.registry.instances.length > 0 ? 'Servers' : 'Connect';
    const topbar = renderTopbar([
      { label: backLabel, onPress: () => controller.showSwitcher(), testId: 'header-back' },
      { label: 'Settings' },
    ]);

    const appCat = category(doc, 'Appearance & Device');
    appCat.appendChild(
      sectionHead(doc, 'App settings', 'Device-only preferences stored outside every paired server.'),
    );

    const presetSel = selectControl(doc, {
      options: buildThemePresetOptions(),
      value: resolved.id,
      ariaLabel: 'Theme preset',
      testId: 'settings-theme-preset-select',
      onChange: (v) => {
        if ((BUILTIN_THEME_IDS as readonly string[]).includes(v)) {
          setTheme({ theme: v, scheme: prefs.theme }, { persist: true });
          syncThemeColorMeta(prefs.theme);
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
    swatches.appendChild(el(doc, 'span', undefined, resolved.id));

    const schemeSel = selectControl(doc, {
      options: SCHEME_OPTIONS,
      value: prefs.theme,
      ariaLabel: 'Appearance theme',
      testId: 'settings-theme-select',
      onChange: (v) => {
        if (v === 'system' || v === 'light' || v === 'dark') {
          if (hasStoredThemePreset()) {
            setTheme({ scheme: v }, { persist: true });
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
      settingRow('Theme', 'ui.theme', 'Active visual theme preset.', [presetSel, swatches], resolved.id !== DEFAULT_THEME_ID),
      settingRow('Color scheme', 'ui.color_scheme', 'Preferred light, dark, or system color scheme.', [schemeSel], prefs.theme !== DEFAULT_COLOR_SCHEME),
      settingRow('Launch behavior', 'app.auto_open_last_instance', 'Resume your last active server when opening the app.', [autoSw], !prefs.auto_open_last_instance),
      settingRow('Device lock', 'app.biometric_lock', 'Prompt for biometrics before opening paired servers.', [bioSw], prefs.biometric_lock),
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
    reportRow.appendChild(
      button(doc, 'Report content or issue', () => openReportDialog(), {
        variant: 'ghost',
        leadingIcon: 'message-square-warning',
        testId: 'report-issue-btn',
      }),
    );
    aboutCat.append(dl, reportRow);

    return {
      topbar,
      main: [scrollPane(doc, 'zone-a.settings', 'Settings', [appCat, aboutCat], false)],
    };
  }

  function renderDemoMessage(msg: DemoMessage, allowReply: boolean): HTMLElement {
    const wrap = el(doc, 'div', 'imp-za-entry');
    wrap.dataset['messageId'] = msg.id;
    const im = doc.createElement('imp-message') as ImpMessage;
    im.author = msg.author;
    if (msg.authorKind === 'agent') im.authorBadge = 'Agent';
    im.timestamp = msg.createdAt;
    im.body = msg.text;

    if (allowReply) {
      const actions = el(doc, 'div', 'imp-za-entry-actions');
      actions.dataset['slot'] = 'actions';
      const replyBtn = el(
        doc,
        'button',
        'imp-za-entry-reply',
        msg.replyCount > 0 ? replyLabel(msg.replyCount) : 'Reply',
      );
      replyBtn.type = 'button';
      replyBtn.dataset['hasReplies'] = msg.replyCount > 0 ? 'true' : 'false';
      replyBtn.dataset['testid'] = `demo-open-thread-${msg.id}`;
      replyBtn.setAttribute(
        'aria-label',
        msg.replyCount > 0 ? `Open thread (${replyLabel(msg.replyCount)})` : `Reply to ${msg.author}`,
      );
      replyBtn.addEventListener('click', () => controller.setDemoThread(msg.id));
      actions.appendChild(replyBtn);
      im.appendChild(actions);
    }

    if (msg.statusLabel) {
      const att = el(doc, 'div');
      att.dataset['slot'] = 'attachments';
      att.appendChild(
        badge(doc, msg.statusLabel, statusPillTone(msg.statusLabel), {
          dot: true,
          size: 'sm',
          className: 'imp-za-status-pill',
          truncate: true,
        }),
      );
      im.appendChild(att);
    }

    wrap.appendChild(im);
    return wrap;
  }

  function renderDemoMenuControl(): [HTMLElement, HTMLElement] {
    const trigger = el(doc, 'button', 'imp-za-demo-trigger');
    trigger.type = 'button';
    trigger.dataset['testid'] = 'demo-menu-btn';
    trigger.setAttribute('aria-label', 'Demo workspace menu');
    trigger.setAttribute('aria-haspopup', 'dialog');
    trigger.append(
      badge(doc, 'Demo', 'info', { dot: true, size: 'sm' }),
      icon(doc, 'chevron-down', 'sm'),
    );

    const pop = doc.createElement('imp-popover') as ImpPopover;
    pop.className = 'imp-za-demo-popover';
    pop.placement = 'bottom-end';
    pop.anchor = trigger;
    pop.dataset['testid'] = 'demo-menu-popover';

    const body = el(doc, 'div', 'imp-za-demo-pop-body');
    body.append(
      el(doc, 'p', 'imp-za-demo-pop-title', 'Offline demo · In-memory'),
      el(
        doc,
        'p',
        'imp-za-demo-pop-desc',
        'Sample channels, tasks, and agents run locally with zero network calls or saved data.',
      ),
    );
    const actions = el(doc, 'div', 'imp-za-demo-pop-actions');
    actions.append(
      button(doc, 'Reset Demo', () => {
        pop.hide();
        resetDemo();
      }, { variant: 'ghost', leadingIcon: 'refresh-cw', testId: 'reset-demo-btn' }),
      button(doc, 'Exit to Servers', () => {
        pop.hide();
        exitDemo();
      }, { variant: 'outline', leadingIcon: 'arrow-left', testId: 'exit-demo-btn' }),
    );
    body.appendChild(actions);
    pop.appendChild(body);
    return [trigger, pop];
  }

  function buildDemoProviders(snapshot: DemoSnapshot, activeChannel: string): readonly OmniboxProvider[] {
    return [
      {
        id: 'demo.mentions',
        triggers: ['@'],
        query: (): readonly OmniboxItem[] =>
          snapshot.agents.map((a) => ({
            id: `agent:${a.id}`,
            label: `@${a.name}`,
            description: a.summary,
            badge: a.role,
            category: 'Agents',
            insertText: `@${a.name} `,
          })),
      },
      {
        id: 'demo.commands',
        triggers: ['/'],
        query: (): readonly OmniboxItem[] => [
          { id: 'cmd:task', label: 'New task', description: 'Create an offline demo task', category: 'Demo', onSelect: () => openNewTaskDialog() },
          { id: 'cmd:channels', label: 'Switch channel', description: 'Open the channels drawer', category: 'Demo', onSelect: () => openChannelsDrawer(snapshot, activeChannel) },
          { id: 'cmd:chat', label: 'Go to Chat', category: 'Navigate', onSelect: () => controller.setDemoTab('channels') },
          { id: 'cmd:tasks', label: 'Go to Tasks', category: 'Navigate', onSelect: () => controller.setDemoTab('tasks') },
          { id: 'cmd:agents', label: 'Go to Agents', category: 'Navigate', onSelect: () => controller.setDemoTab('agents') },
          { id: 'cmd:reset', label: 'Reset Demo', description: 'Restore initial sample data', category: 'Demo', onSelect: resetDemo },
          { id: 'cmd:exit', label: 'Exit to Servers', description: 'Leave the offline demo', category: 'Demo', onSelect: exitDemo },
        ],
      },
      {
        id: 'demo.jump',
        triggers: ['?'],
        query: (): readonly OmniboxItem[] => [
          ...snapshot.channels.map((c) => ({
            id: `ch:${c.name}`,
            label: `#${c.name}`,
            description: c.topic,
            category: 'Channels',
            onSelect: () => {
              controller.setDemoTab('channels');
              controller.setDemoChannel(c.name);
            },
          })),
          ...snapshot.tasks.map((t) => ({
            id: `task:${t.id}`,
            label: t.title,
            description: t.summary,
            badge: TASK_STATUS_LABEL[t.status],
            category: 'Tasks',
            onSelect: () => {
              demoSelectedTaskId = t.id;
              controller.setDemoTab('tasks');
            },
          })),
          ...snapshot.agents.map((a) => ({
            id: `jump-agent:${a.id}`,
            label: `@${a.name}`,
            description: a.lastNote ?? a.summary,
            badge: a.role,
            category: 'Agents',
            onSelect: () => {
              demoSelectedAgentId = a.id;
              controller.setDemoTab('agents');
            },
          })),
        ],
      },
    ];
  }

  function renderSplitHeader(title: string, count: string | null, onClose: () => void, closeLabel: string): HTMLElement {
    const head = el(doc, 'div', 'imp-za-split-header');
    const left = el(doc, 'div', 'imp-za-split-title');
    left.appendChild(el(doc, 'span', undefined, title));
    if (count) left.appendChild(el(doc, 'span', 'imp-za-split-count', count));
    head.append(left, iconBtn(doc, 'x', closeLabel, onClose));
    return head;
  }

  function renderDemoTaskDetail(task: DemoTask, split: boolean): ImpPane {
    const pane = makePane(doc, 'zone-a.demo.task-detail', task.title, split ? 'imp-za-pane imp-za-pane-split' : 'imp-za-pane');
    if (split) {
      pane.appendChild(
        renderSplitHeader(task.id, TASK_STATUS_LABEL[task.status], () => {
          demoSelectedTaskId = null;
          render(controller.state);
        }, 'Close task detail'),
      );
    }
    const scroller = el(doc, 'div', 'imp-za-scroll');
    const body = el(doc, 'div', 'imp-za-detail-body');
    body.dataset['testid'] = 'demo-task-detail';

    const badges = el(doc, 'div', 'imp-za-badges');
    badges.append(
      badge(doc, TASK_STATUS_LABEL[task.status], TASK_STATUS_TONE[task.status], { size: 'sm' }),
      badge(doc, `P${task.priority}`, task.priority === 1 ? 'warn' : 'neutral', { variant: 'outline', size: 'sm' }),
      el(doc, 'span', 'imp-za-task-channel', task.channel),
      badge(doc, `@${task.assignee}`, 'info', { variant: 'outline', size: 'sm' }),
    );
    const stSel = selectControl(doc, {
      options: TASK_STATUS_OPTIONS,
      value: task.status,
      ariaLabel: `Status for ${task.title}`,
      testId: `demo-task-status-${task.id}`,
      onChange: (v) => void controller.setDemoTaskStatus(task.id, v as DemoTaskStatus),
    });
    const dl = el(doc, 'dl', 'imp-za-kv');
    dl.append(
      ...kvRow(doc, 'Task ID', task.id, true),
      ...kvRow(doc, 'Channel', `#${task.channel}`, true),
      ...kvRow(doc, 'Assignee', `@${task.assignee}`, true),
      ...kvRow(doc, 'Priority', `P${task.priority}`, true),
      ...kvRow(doc, 'Updated', formatRelativeTime(task.updatedAt, { now: now() })),
    );
    body.append(
      sectionHead(doc, task.title, null),
      badges,
      el(doc, 'p', 'imp-za-detail-prose', task.summary),
      field(doc, 'Status', stSel),
      dl,
    );
    scroller.appendChild(body);
    pane.appendChild(scroller);
    return pane;
  }

  function renderDemoAgentDetail(agent: DemoAgent, snapshot: DemoSnapshot, split: boolean): ImpPane {
    const pane = makePane(doc, 'zone-a.demo.agent-detail', `@${agent.name}`, split ? 'imp-za-pane imp-za-pane-split' : 'imp-za-pane');
    if (split) {
      pane.appendChild(
        renderSplitHeader(`@${agent.name}`, agent.role, () => {
          demoSelectedAgentId = null;
          render(controller.state);
        }, 'Close agent detail'),
      );
    }
    const scroller = el(doc, 'div', 'imp-za-scroll');
    const body = el(doc, 'div', 'imp-za-detail-body');
    body.dataset['testid'] = 'demo-agent-detail';

    const head = el(doc, 'div', 'imp-za-agent-detail-head');
    const titles = el(doc, 'div', 'imp-za-setting-info');
    const titleLine = el(doc, 'div', 'imp-za-badges');
    titleLine.append(
      el(doc, 'h1', 'imp-za-sec-title', `@${agent.name}`),
      badge(doc, agent.role, agentRoleTone(agent.role), { size: 'sm', className: 'imp-za-agent-role' }),
      badge(doc, agent.status === 'active' ? 'Active' : 'Idle', agent.status === 'active' ? 'ok' : 'neutral', {
        dot: true,
        size: 'sm',
      }),
    );
    titles.append(titleLine, el(doc, 'span', 'imp-za-setting-key', agent.model));
    head.append(avatar(doc, agent.name, 'md'), titles);

    const noteSec = el(doc, 'section', 'imp-za-tasks-section');
    noteSec.appendChild(el(doc, 'h2', 'imp-za-tasks-label', 'Latest note'));
    const noteEl = el(
      doc,
      'p',
      'imp-za-agent-note',
      agent.lastNote ?? `No steering notes yet. Use the prompt below to steer @${agent.name}.`,
    );
    noteEl.dataset['testid'] = 'demo-agent-note';
    noteSec.appendChild(noteEl);

    const assigned = snapshot.tasks.filter((t) => t.assignee === agent.name);
    const taskSec = el(doc, 'section', 'imp-za-tasks-section');
    taskSec.appendChild(el(doc, 'h2', 'imp-za-tasks-label', `Assigned tasks (${assigned.length})`));
    const taskList = el(doc, 'div', 'imp-za-drawer-list');
    for (const t of assigned) {
      const row = doc.createElement('imp-row') as ImpRow;
      row.title = t.title;
      row.subtitle = `${t.id} · #${t.channel}`;
      row.interactive = true;
      const b = badge(doc, TASK_STATUS_LABEL[t.status], TASK_STATUS_TONE[t.status], { size: 'sm' });
      b.dataset['slot'] = 'trailing';
      row.appendChild(b);
      row.addEventListener('imp-action', () => {
        demoSelectedTaskId = t.id;
        controller.setDemoTab('tasks');
      });
      taskList.appendChild(row);
    }
    taskSec.appendChild(taskList);

    body.append(head, el(doc, 'p', 'imp-za-detail-prose', agent.summary), noteSec, taskSec);
    scroller.appendChild(body);
    pane.appendChild(scroller);
    return pane;
  }

  function renderDemo(state: ZoneAState): ViewFrame {
    const demo = state.demo;
    if (!demo) {
      return { topbar: renderTopbar([{ label: 'Demo' }]), main: [] };
    }
    const { snapshot } = demo;
    const rail = isRailMode();
    const split = isSplitMode();
    const [demoTrigger, demoPopover] = renderDemoMenuControl();

    const selectedTask = demoSelectedTaskId
      ? snapshot.tasks.find((t) => t.id === demoSelectedTaskId) ?? null
      : null;
    const selectedAgent = demoSelectedAgentId
      ? snapshot.agents.find((a) => a.id === demoSelectedAgentId) ?? null
      : null;

    let crumbs: BreadcrumbItem[];
    const trailing: HTMLElement[] = [];
    const mainPanes: HTMLElement[] = [];
    let onBack: (() => void) | null = null;
    let draftKey = `ch:${demo.activeChannel}`;
    let placeholder = 'Message · ? · / · @';
    let onSubmit: (text: string) => void = (text) => void controller.postDemoMessage(text);

    if (demo.tab === 'channels') {
      const rootMsg = demo.activeThreadId
        ? snapshot.messages.find((m) => m.id === demo.activeThreadId) ?? null
        : null;
      const replies = rootMsg
        ? snapshot.messages.filter((m) => m.threadId === rootMsg.id)
        : [];

      if (rootMsg) {
        onBack = () => controller.setDemoThread(null);
        draftKey = `th:${rootMsg.id}`;
        placeholder = 'Reply · ? · / · @';
        crumbs = [
          {
            label: 'Chat',
            ariaLabel: 'Switch channel',
            testId: 'demo-channels-btn',
            onPress: () => openChannelsDrawer(snapshot, demo.activeChannel),
          },
          {
            label: demo.activeChannel,
            testId: 'demo-thread-back',
            onPress: () => controller.setDemoThread(null),
          },
          { label: 'Thread' },
        ];
      } else {
        crumbs = [
          { label: 'Chat' },
          {
            label: demo.activeChannel,
            chevron: true,
            ariaLabel: `Channel ${demo.activeChannel}, switch channel`,
            testId: 'demo-channels-btn',
            onPress: () => openChannelsDrawer(snapshot, demo.activeChannel),
          },
        ];
      }

      if (!rootMsg || split) {
        const feedPane = makePane(doc, 'zone-a.demo.feed', `#${demo.activeChannel} messages`);
        const feed = doc.createElement('imp-feed') as ImpFeed<DemoMessage>;
        feed.className = 'imp-za-feed';
        feed.setAttribute('pin', 'bottom');
        feed.dataset['testid'] = 'demo-messages';
        feed.itemKey = (m) => m.id;
        feed.renderItem = (m) => renderDemoMessage(m, true);
        feed.items = snapshot.messages.filter((m) => m.channel === demo.activeChannel && m.threadId === null);
        feedPane.appendChild(feed);
        mainPanes.push(feedPane);
      }

      if (rootMsg) {
        const threadPane = makePane(
          doc,
          'zone-a.demo.thread',
          'Thread',
          split ? 'imp-za-pane imp-za-pane-split' : 'imp-za-pane',
        );
        if (split) {
          threadPane.appendChild(
            renderSplitHeader('Thread', replyLabel(replies.length), () => controller.setDemoThread(null), 'Close thread'),
          );
        }
        const tFeed = doc.createElement('imp-feed') as ImpFeed<ThreadFeedItem>;
        tFeed.className = 'imp-za-feed';
        tFeed.setAttribute('pin', 'bottom');
        tFeed.dataset['testid'] = 'demo-thread';
        tFeed.itemKey = (it) => it.id;
        tFeed.renderItem = (it) =>
          it.kind === 'divider'
            ? el(doc, 'div', 'imp-za-replies-divider', replyLabel(it.count))
            : renderDemoMessage(it.msg, false);
        const items: ThreadFeedItem[] = [
          { kind: 'message', id: rootMsg.id, msg: rootMsg },
          { kind: 'divider', id: `div-${rootMsg.id}`, count: replies.length },
          ...replies.map((msg): ThreadFeedItem => ({ kind: 'message', id: msg.id, msg })),
        ];
        tFeed.items = items;
        threadPane.appendChild(tFeed);
        mainPanes.push(threadPane);
      }
    } else if (demo.tab === 'tasks') {
      draftKey = 'tasks:new';
      placeholder = 'New task · ? · / · @';
      onSubmit = (text) => void controller.createDemoTask(text, 2);

      if (selectedTask) {
        onBack = () => {
          demoSelectedTaskId = null;
          render(controller.state);
        };
        crumbs = [
          { label: 'Tasks', testId: 'demo-task-back', onPress: onBack },
          { label: selectedTask.id },
        ];
      } else {
        crumbs = [{ label: 'Tasks' }];
      }

      if (!selectedTask || split) {
        trailing.push(
          iconBtn(
            doc,
            'filter',
            'Filter tasks',
            () => {
              showTaskFilter = !showTaskFilter;
              render(controller.state);
            },
            { testId: 'demo-task-filter-btn', pressed: showTaskFilter || demoTaskFilter !== 'all' },
          ),
        );
      }
      trailing.push(iconBtn(doc, 'plus', 'New task', openNewTaskDialog, { testId: 'demo-new-task-btn' }));

      if (!selectedTask || split) {
        const pane = makePane(doc, 'zone-a.demo.tasks', 'Tasks');
        if (showTaskFilter) {
          const bar = el(doc, 'div', 'imp-za-filter-bar');
          bar.dataset['testid'] = 'demo-task-filters';
          const filters: readonly { readonly id: TaskFilter; readonly label: string }[] = [
            { id: 'all', label: 'All' },
            { id: 'in_progress', label: 'In progress' },
            { id: 'in_review', label: 'In review' },
            { id: 'todo', label: 'To do' },
            { id: 'done', label: 'Done' },
          ];
          for (const f of filters) {
            const chip = doc.createElement('imp-chip') as ImpChip;
            chip.value = f.id;
            chip.selected = demoTaskFilter === f.id;
            chip.dataset['testid'] = `demo-filter-${f.id}`;
            chip.textContent = f.label;
            chip.addEventListener('imp-change', () => {
              demoTaskFilter = demoTaskFilter === f.id && f.id !== 'all' ? 'all' : f.id;
              render(controller.state);
            });
            bar.appendChild(chip);
          }
          pane.appendChild(bar);
        }

        const filtered = demoTaskFilter === 'all'
          ? snapshot.tasks
          : snapshot.tasks.filter((t) => t.status === demoTaskFilter);
        const live = filtered.filter((t) => t.status !== 'done');
        const done = filtered.filter((t) => t.status === 'done');

        const scroller = el(doc, 'div', 'imp-za-scroll');
        const body = el(doc, 'div', 'imp-za-body');
        body.dataset['testid'] = 'demo-tasks';

        const makeSection = (heading: string, items: readonly DemoTask[]): HTMLElement => {
          const sec = el(doc, 'section', 'imp-za-tasks-section');
          sec.appendChild(el(doc, 'h2', 'imp-za-tasks-label', `${heading} (${items.length})`));
          for (const task of items) {
            const item = el(doc, 'button', 'imp-za-task-item');
            item.type = 'button';
            item.dataset['testid'] = `demo-task-${task.id}`;
            if (selectedTask?.id === task.id) item.dataset['selected'] = 'true';
            const meta = el(doc, 'span', 'imp-za-badges');
            meta.append(
              badge(doc, TASK_STATUS_LABEL[task.status], TASK_STATUS_TONE[task.status], { size: 'sm' }),
              badge(doc, `P${task.priority}`, task.priority === 1 ? 'warn' : 'neutral', { variant: 'outline', size: 'sm' }),
              el(doc, 'span', 'imp-za-task-channel', task.channel),
              badge(doc, `@${task.assignee}`, 'info', { variant: 'outline', size: 'sm' }),
            );
            item.append(
              el(doc, 'span', 'imp-za-task-title', task.title),
              meta,
              el(doc, 'span', 'imp-za-task-summary', task.summary),
            );
            item.addEventListener('click', () => {
              demoSelectedTaskId = task.id;
              render(controller.state);
            });
            sec.appendChild(item);
          }
          return sec;
        };

        if (filtered.length === 0) {
          const empty = doc.createElement('imp-state-card') as ImpStateCard;
          empty.setAttribute('kind', 'empty');
          empty.setAttribute('title', 'No matching tasks');
          empty.setAttribute('description', 'Clear the status filter or add a new demo task.');
          body.appendChild(empty);
        } else {
          if (live.length > 0) body.appendChild(makeSection('Live', live));
          if (done.length > 0) body.appendChild(makeSection('Done', done));
        }
        scroller.appendChild(body);
        pane.appendChild(scroller);
        mainPanes.push(pane);
      }

      if (selectedTask) {
        mainPanes.push(renderDemoTaskDetail(selectedTask, split));
      }
    } else {
      if (selectedAgent) {
        onBack = () => {
          demoSelectedAgentId = null;
          render(controller.state);
        };
        draftKey = `ag:${selectedAgent.id}`;
        placeholder = `Steer @${selectedAgent.name} · ? · / · @`;
        onSubmit = (text) => void controller.steerDemoAgent(selectedAgent.id, text);
        crumbs = [
          { label: 'Agents', testId: 'demo-agent-back', onPress: onBack },
          { label: `@${selectedAgent.name}` },
        ];
      } else {
        crumbs = [{ label: 'Agents' }];
        onSubmit = (text) => {
          const m = /^@([a-z0-9_-]+)\s+(.+)$/is.exec(text);
          const target = m ? snapshot.agents.find((a) => a.name.toLowerCase() === m[1]!.toLowerCase()) : undefined;
          if (target && m?.[2]) {
            void controller.steerDemoAgent(target.id, m[2]);
            return;
          }
          controller.setDemoTab('channels');
          void controller.postDemoMessage(text);
        };
      }

      if (!selectedAgent || split) {
        const pane = makePane(doc, 'zone-a.demo.agents', 'Agents');
        const list = doc.createElement('imp-list') as ImpList<DemoAgent>;
        list.className = 'imp-za-agents-list';
        list.selection = 'none';
        list.estimateSize = 60;
        list.dataset['testid'] = 'demo-agents';
        list.setAttribute('aria-label', 'Demo agents');
        list.itemKey = (a) => a.id;
        list.renderItem = (agent) => {
          const row = doc.createElement('imp-row') as ImpRow;
          row.className = 'imp-za-agent-row';
          row.interactive = true;
          row.selected = selectedAgent?.id === agent.id;
          row.dataset['testid'] = `demo-agent-${agent.id}`;
          const av = avatar(doc, agent.name, 'sm');
          av.dataset['slot'] = 'leading';
          const main = el(doc, 'div', 'imp-za-agent-main');
          const attrs = el(doc, 'div', 'imp-za-agent-attrs');
          attrs.append(
            el(doc, 'span', 'imp-za-agent-id', `@${agent.name}`),
            badge(doc, agent.role, agentRoleTone(agent.role), { size: 'sm', className: 'imp-za-agent-role' }),
            el(doc, 'span', 'imp-za-agent-model', agent.model),
          );
          const work = el(doc, 'div', 'imp-za-agent-work');
          const dot = el(doc, 'span', 'imp-za-agent-dot');
          dot.dataset['status'] = agent.status;
          dot.setAttribute('aria-hidden', 'true');
          work.append(dot, el(doc, 'span', 'imp-za-agent-work-text', agent.lastNote ?? 'Idle'));
          main.append(attrs, work);
          row.append(av, main);
          return row;
        };
        list.items = snapshot.agents;
        list.addEventListener('imp-activate', (ev) => {
          const item = (ev as CustomEvent<ListActivateDetail<DemoAgent>>).detail?.item;
          if (item) {
            demoSelectedAgentId = item.id;
            render(controller.state);
          }
        });
        pane.appendChild(list);
        mainPanes.push(pane);
      }

      if (selectedAgent) {
        mainPanes.push(renderDemoAgentDetail(selectedAgent, snapshot, split));
      }
    }

    trailing.push(demoTrigger, demoPopover);
    const topbar = renderTopbar(crumbs, trailing);

    // Unified Workbench-style navigation (bottom grid < 600px, vertical start rail >= 600px).
    const liveTaskCount = snapshot.tasks.filter((t) => t.status !== 'done').length;
    const activeAgentCount = snapshot.agents.filter((a) => a.status === 'active').length;
    const switchTab = (tab: DemoTab): void => {
      if (tab === demo.tab) {
        if (tab === 'channels' && demo.activeThreadId) controller.setDemoThread(null);
        else if (tab === 'tasks' && demoSelectedTaskId) {
          demoSelectedTaskId = null;
          render(controller.state);
        } else if (tab === 'agents' && demoSelectedAgentId) {
          demoSelectedAgentId = null;
          render(controller.state);
        }
        return;
      }
      controller.setDemoTab(tab);
    };

    const nav = el(doc, 'nav', 'imp-za-nav');
    nav.setAttribute('aria-label', 'Demo navigation');
    nav.dataset['orientation'] = rail ? 'vertical' : 'horizontal';
    nav.dataset['testid'] = 'demo-nav';
    if (!rail) nav.dataset['hideOnKb'] = '';
    nav.append(
      iconBtn(doc, 'arrow-left', 'Back', () => onBack?.(), {
        disabled: onBack === null,
        testId: 'demo-nav-back',
      }),
      iconBtn(doc, 'message-circle', 'Chat', () => switchTab('channels'), {
        active: demo.tab === 'channels',
        testId: 'demo-nav-channels',
      }),
      iconBtn(doc, 'check-square', 'Tasks', () => switchTab('tasks'), {
        active: demo.tab === 'tasks',
        count: liveTaskCount,
        testId: 'demo-nav-tasks',
      }),
      iconBtn(doc, 'cat', 'Agents', () => switchTab('agents'), {
        active: demo.tab === 'agents',
        count: activeAgentCount,
        testId: 'demo-nav-agents',
      }),
    );

    const box = doc.createElement('imp-omnibox') as ImpOmnibox;
    box.mode = 'dock';
    box.placeholder = placeholder;
    box.setAttribute('aria-label', placeholder);
    box.dataset['testid'] = 'demo-omnibox';
    box.providers = buildDemoProviders(snapshot, demo.activeChannel);
    box.value = demoDrafts.get(draftKey) ?? '';
    box.addEventListener('imp-input', (ev) => {
      const val = (ev as CustomEvent<{ readonly value: string }>).detail?.value ?? box.value;
      if (val) demoDrafts.set(draftKey, val);
      else demoDrafts.delete(draftKey);
    });
    box.addEventListener('imp-action', (ev) => {
      const detail = (ev as CustomEvent<{ readonly id: string; readonly value?: string }>).detail;
      if (detail?.id !== 'submit') return;
      const text = (detail.value ?? box.value).trim();
      if (!text) return;
      demoDrafts.delete(draftKey);
      onSubmit(text);
    });

    const omniHost = el(doc, 'div', 'imp-za-omnibox-host');
    omniHost.appendChild(box);

    const bottombar = el(doc, 'div', 'imp-za-bottombar');
    bottombar.dataset['navMode'] = rail ? 'rail' : 'bottom';
    bottombar.appendChild(omniHost);
    if (!rail) bottombar.appendChild(nav);

    return {
      topbar,
      main: mainPanes,
      rail: rail ? nav : null,
      bottombar,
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
      if (prevView === 'demo') clearDemoLocalState();
    }
    prevView = state.view;
    syncTheme(state.registry.prefs.theme);
    root.dataset['zoneAView'] = state.view;
    if (state.view === 'demo' && state.demo) {
      root.dataset['demoTab'] = state.demo.tab;
    } else {
      delete root.dataset['demoTab'];
    }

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
      case 'demo':
        frame = renderDemo(state);
        break;
    }

    topbarSlot.replaceChildren(frame.topbar);
    if (frame.rail) {
      railSlot.hidden = false;
      railSlot.replaceChildren(frame.rail);
    } else {
      railSlot.hidden = true;
      railSlot.replaceChildren();
    }
    mainSlot.replaceChildren(...frame.main);
    if (frame.bottombar) {
      bottombarSlot.hidden = false;
      bottombarSlot.replaceChildren(frame.bottombar);
    } else {
      bottombarSlot.hidden = true;
      bottombarSlot.replaceChildren();
    }
  }

  const onMediaChange = (): void => {
    if (controller.state.view === 'demo') render(controller.state);
  };
  railMq?.addEventListener('change', onMediaChange, { signal: ac.signal });
  splitMq?.addEventListener('change', onMediaChange, { signal: ac.signal });
  const unsubTheme = onThemeChange(() => syncThemeColorMeta());

  const unsub = controller.subscribe(render);
  render(controller.state);

  return () => {
    unsub();
    unsubTheme();
    ac.abort();
    clearOmniboxPersistence();
    setOmniboxPersistenceHost({ persist: true });
    closeOverlays();
    root.replaceChildren();
  };
}
