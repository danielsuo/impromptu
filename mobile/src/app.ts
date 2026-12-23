// Zone A Light-DOM companion shell UI built exclusively with @imp/{theme,core,components}
// and semantic --imp-* tokens (specs/mobile-native.md §2.4, §3.4–§3.5, §4.2, §6).

import '@imp/components/avatar';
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
import '@imp/components/icon';
import type { IconName, ImpIcon } from '@imp/components/icon';
import '@imp/components/input';
import type { ImpInput, InputValueDetail } from '@imp/components/input';
import '@imp/components/select';
import type { ImpSelect, SelectOption } from '@imp/components/select';
import '@imp/components/state_card';
import type { ImpStateCard, StateCardKind } from '@imp/components/state_card';
import '@imp/components/switch';
import type { ImpSwitch, SwitchChangeDetail } from '@imp/components/switch';
import '@imp/components/tabs';
import type { ImpTabs, TabItem, TabsChangeDetail } from '@imp/components/tabs';
import '@imp/components/textarea';
import type { ImpTextarea, TextareaValueDetail } from '@imp/components/textarea';
import { formatRelativeTime } from '@imp/core/format';
import { setTheme } from '@imp/theme';

import {
  type DemoTab,
  type StatusCardState,
  type ZoneAController,
  type ZoneAState,
} from './controller.js';
import type { DemoTaskPriority, DemoTaskStatus } from './demo.js';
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

const STATUS_TONE: Readonly<Record<InstanceStatus, BadgeTone>> = {
  Connected: 'ok',
  Online: 'ok',
  Offline: 'neutral',
  'Re-pair required': 'warn',
  'Update needed': 'warn',
  'Identity changed': 'danger',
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

const THEME_OPTIONS: readonly SelectOption[] = [
  { value: 'system', label: 'System default' },
  { value: 'light', label: 'Light' },
  { value: 'dark', label: 'Dark' },
];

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

function icon(doc: Document, name: IconName, size: 'sm' | 'md' | 'lg' = 'md'): ImpIcon {
  const node = doc.createElement('imp-icon') as ImpIcon;
  node.setAttribute('name', name);
  node.setAttribute('size', size);
  node.setAttribute('aria-hidden', 'true');
  return node;
}

function badge(
  doc: Document,
  text: string,
  tone: BadgeTone = 'neutral',
  opts: { readonly dot?: boolean; readonly variant?: 'soft' | 'solid' | 'outline'; readonly className?: string } = {},
): ImpBadge {
  const node = doc.createElement('imp-badge') as ImpBadge;
  node.setAttribute('tone', tone);
  node.setAttribute('variant', opts.variant ?? 'soft');
  if (opts.dot) node.setAttribute('dot', '');
  if (opts.className) node.className = opts.className;
  node.textContent = text;
  return node;
}

function button(
  doc: Document,
  label: string,
  onPress: () => void,
  opts: {
    readonly variant?: ButtonVariant;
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
  node.setAttribute('size', 'lg');
  if (opts.type) node.setAttribute('type', opts.type);
  if (opts.disabled) node.setAttribute('disabled', '');
  if (opts.loading) node.setAttribute('loading', '');
  if (opts.iconOnly) node.setAttribute('icon-only', '');
  if (opts.ariaLabel) node.setAttribute('aria-label', opts.ariaLabel);
  if (opts.testId) node.dataset['testid'] = opts.testId;
  if (opts.className) node.className = opts.className;
  if (opts.leadingIcon) {
    const ic = icon(doc, opts.leadingIcon, 'md');
    if (!opts.iconOnly) ic.dataset['slot'] = 'leading';
    node.appendChild(ic);
  }
  if (!opts.iconOnly) {
    node.appendChild(doc.createTextNode(label));
  }
  node.addEventListener('imp-action', () => onPress());
  return node;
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
  node.setAttribute('size', 'lg');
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
  node.setAttribute('size', 'lg');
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

function transportBadge(doc: Document, baseUrl: string): ImpBadge {
  const parsed = normalizeServerUrl(baseUrl, { requireExplicitScheme: true });
  if (parsed.ok && parsed.value.isCleartextLan) {
    return badge(doc, 'Cleartext LAN HTTP', 'warn', { dot: true });
  }
  if (parsed.ok && parsed.value.hostKind === 'tailscale_dns') {
    return badge(doc, 'HTTPS · Tailscale', 'ok');
  }
  return badge(doc, 'HTTPS · TLS', 'ok');
}

function kvRow(doc: Document, label: string, value: string, mono = false): [HTMLElement, HTMLElement] {
  const dt = el(doc, 'dt', 'imp-za-kv-key', label);
  const dd = el(doc, 'dd', mono ? 'imp-za-kv-val imp-za-mono' : 'imp-za-kv-val', value);
  return [dt, dd];
}

function shortVersion(v: string): string {
  return v.length > 10 ? v.slice(0, 8) : v;
}

/** Mount the Zone A companion shell into `root` and return a teardown function. */
export function mountZoneA(opts: MountZoneAOptions): () => void {
  const { root, controller } = opts;
  const doc = root.ownerDocument;
  const now = opts.now ?? Date.now;
  const ac = new AbortController();
  opts.signal?.addEventListener('abort', () => ac.abort(), { once: true });

  root.classList.add('imp-za');
  const stage = el(doc, 'div', 'imp-za-stage');
  const overlayHost = el(doc, 'div', 'imp-za-overlays');
  root.replaceChildren(stage, overlayHost);

  let appliedTheme: ThemePref | null = null;
  let suppressRender = false;
  let demoMessageDraft = '';
  let demoTaskDraft = '';
  let demoTaskPriority: DemoTaskPriority = 2;
  const demoAgentDrafts = new Map<string, string>();
  let showQrPaste = false;

  function syncTheme(pref: ThemePref): void {
    if (appliedTheme === pref) return;
    appliedTheme = pref;
    // persist: false keeps Zone A and Try Demo free of unintended localStorage writes;
    // Tier 2 InstanceRegistry.prefs.theme is the single source of truth.
    setTheme({ scheme: pref }, { persist: false });
  }

  function mutateDraftQuietly(fn: () => void): void {
    suppressRender = true;
    try {
      fn();
    } finally {
      suppressRender = false;
    }
  }

  function openRenameDialog(inst: SavedInstance): void {
    overlayHost.replaceChildren();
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
    overlayHost.replaceChildren();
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

  function renderHeader(
    title: string,
    subtitle: string | null,
    opts: { readonly backLabel?: string; readonly onBack?: () => void; readonly trailing?: HTMLElement[] } = {},
  ): HTMLElement {
    const header = el(doc, 'header', 'imp-za-header');
    const top = el(doc, 'div', 'imp-za-header-row');
    const left = el(doc, 'div', 'imp-za-header-start');
    if (opts.onBack) {
      left.appendChild(
        button(doc, opts.backLabel ?? 'Back', opts.onBack, {
          variant: 'ghost',
          leadingIcon: 'arrow-left',
          testId: 'header-back',
        }),
      );
    } else {
      const brand = el(doc, 'div', 'imp-za-brand');
      brand.append(icon(doc, 'terminal', 'lg'), el(doc, 'span', 'imp-za-brand-name', 'Impromptu'));
      left.appendChild(brand);
    }
    top.appendChild(left);
    if (opts.trailing && opts.trailing.length > 0) {
      const right = el(doc, 'div', 'imp-za-header-actions');
      right.append(...opts.trailing);
      top.appendChild(right);
    }
    header.appendChild(top);
    const heading = el(doc, 'h1', 'imp-za-title', title);
    header.appendChild(heading);
    if (subtitle) header.appendChild(el(doc, 'p', 'imp-za-subtitle', subtitle));
    return header;
  }

  function renderNotice(state: ZoneAState): HTMLElement | null {
    if (!state.notice) return null;
    return callout(doc, state.notice.tone, '', state.notice.message, {
      dismissible: true,
      onClose: () => controller.clearNotice(),
      testId: 'zone-a-notice',
    });
  }

  function renderOnboarding(state: ZoneAState): HTMLElement[] {
    const ob = state.onboarding;
    const hasServers = state.registry.instances.length > 0;
    const nodes: HTMLElement[] = [];

    nodes.push(
      renderHeader(
        ob.replacingPairingId ? 'Re-pair server' : hasServers ? 'Add server' : 'Connect to your server',
        'Pair with a self-hosted Impromptu instance using a QR code or an 8-character code from imp pair.',
        {
          ...(hasServers ? { backLabel: 'Servers', onBack: () => controller.showSwitcher() } : {}),
          trailing: [
            button(doc, 'Settings', () => controller.showSettings(), {
              variant: 'ghost',
              leadingIcon: 'settings',
              iconOnly: true,
              ariaLabel: 'App settings',
              testId: 'open-settings',
            }),
          ],
        },
      ),
    );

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

    const card = el(doc, 'section', 'imp-za-card');
    card.appendChild(el(doc, 'h2', 'imp-za-section-title', '1. Server address'));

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
      onEnter: () => {
        void controller.probeUrl();
      },
    });
    card.appendChild(
      field(doc, 'Server URL', urlInp, {
        hint: 'Defaults to https://. Cleartext http:// is allowed only on local LAN or loopback.',
        error: ob.urlError,
        required: true,
      }),
    );

    const urlActions = el(doc, 'div', 'imp-za-btn-row');
    urlActions.append(
      button(doc, ob.probe.kind === 'probing' ? 'Checking…' : 'Check server', () => void controller.probeUrl(), {
        variant: 'primary',
        loading: ob.probe.kind === 'probing',
        disabled: ob.busy,
        testId: 'probe-server-btn',
        className: 'imp-za-grow',
      }),
      button(doc, 'Scan QR', () => void controller.scanQr(), {
        variant: 'secondary',
        disabled: ob.busy,
        testId: 'scan-qr-btn',
      }),
    );
    card.appendChild(urlActions);
    card.appendChild(urlHintSlot);

    // Inline discovery status.
    if (ob.probe.kind === 'verified') {
      const { url, handshake, compatibility, duplicatePairingId } = ob.probe;
      const box = el(doc, 'div', 'imp-za-probe-box');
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
        box.appendChild(
          button(
            doc,
            'Sign in with SSO',
            () => void controller.openSso({ baseUrl: url.baseUrl, oidc: true }),
            { variant: 'secondary', leadingIcon: 'lock', testId: 'oidc-sso-btn', className: 'imp-za-full' },
          ),
        );
      }
      card.appendChild(box);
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
      card.appendChild(co);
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
      card.appendChild(co);
    } else if (ob.probe.kind === 'unreachable') {
      card.appendChild(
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
      card.appendChild(field(doc, 'Pairing link', qrInp, { error: ob.qrError }));
      card.appendChild(
        button(
          doc,
          'Review pairing link',
          () => void controller.handlePairingUri(controller.state.onboarding.qrUriInput),
          { variant: 'secondary', className: 'imp-za-full', testId: 'qr-uri-submit' },
        ),
      );
    } else {
      card.appendChild(
        button(
          doc,
          'Paste pairing link',
          () => {
            showQrPaste = true;
            render(controller.state);
          },
          { variant: 'ghost', leadingIcon: 'link', className: 'imp-za-full', testId: 'toggle-qr-paste' },
        ),
      );
    }
    nodes.push(card);

    // Step 2: 8-char device code + label.
    const codeCard = el(doc, 'section', 'imp-za-card');
    codeCard.appendChild(el(doc, 'h2', 'imp-za-section-title', '2. Pairing code'));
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
    codeCard.appendChild(
      field(doc, '8-character code', codeInp, {
        hint: 'Single-use code from imp pair (case-insensitive, expires in 5 minutes).',
        error: ob.codeError,
        required: true,
      }),
    );

    const labelInp = input(doc, {
      value: ob.deviceLabel,
      name: 'device_label',
      placeholder: 'Phone',
      maxlength: 64,
      disabled: ob.busy,
      testId: 'device-label-input',
      onInput: (v) => mutateDraftQuietly(() => controller.setDeviceLabel(v)),
    });
    codeCard.appendChild(field(doc, 'Device label', labelInp, { hint: 'Shown in Paired Devices on your server.' }));

    codeCard.appendChild(
      button(doc, 'Review origin & pair', () => void controller.prepareCodePairing(), {
        variant: 'primary',
        disabled: ob.busy,
        className: 'imp-za-full',
        testId: 'prepare-pair-btn',
      }),
    );
    nodes.push(codeCard);

    // Offline Try Demo + Report footer.
    const footer = el(doc, 'footer', 'imp-za-footer');
    footer.append(
      button(doc, 'Try Demo', () => void controller.enterDemo(), {
        variant: 'outline',
        leadingIcon: 'play',
        className: 'imp-za-full',
        testId: 'try-demo-btn',
      }),
      el(
        doc,
        'p',
        'imp-za-footnote',
        'Explore sample channels, threads, tasks, and agents offline. Nothing is saved or sent. AI outputs come from the server you connect to.',
      ),
      button(doc, 'Report content or issue', () => openReportDialog(), {
        variant: 'ghost',
        leadingIcon: 'message-square-warning',
        className: 'imp-za-full',
        testId: 'report-issue-btn',
      }),
    );
    nodes.push(footer);
    return nodes;
  }

  function renderConfirmOrigin(state: ZoneAState): HTMLElement[] {
    const c = state.pendingConfirmation;
    if (!c) return renderOnboarding(state);
    const nodes: HTMLElement[] = [
      renderHeader(
        'Confirm server origin',
        'Verify every field below matches the server you intend to trust before exchanging your pairing code.',
        { backLabel: 'Cancel', onBack: () => controller.cancelOriginConfirmation() },
      ),
    ];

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

    const card = el(doc, 'section', 'imp-za-card');
    card.dataset['testid'] = 'origin-confirm-card';
    const badges = el(doc, 'div', 'imp-za-badges');
    badges.append(
      transportBadge(doc, c.baseUrl),
      badge(doc, c.source === 'qr' ? 'QR code' : 'Device code', 'info'),
    );
    card.appendChild(badges);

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
    card.appendChild(dl);

    const actions = el(doc, 'div', 'imp-za-btn-stack');
    actions.append(
      button(doc, 'Confirm & pair', () => void controller.confirmPairing(c.baseUrl), {
        variant: 'primary',
        leadingIcon: 'lock',
        loading: state.onboarding.busy,
        disabled: state.onboarding.busy,
        className: 'imp-za-full',
        testId: 'confirm-pair-btn',
      }),
      button(doc, 'Cancel', () => controller.cancelOriginConfirmation(), {
        variant: 'ghost',
        disabled: state.onboarding.busy,
        className: 'imp-za-full',
        testId: 'cancel-pair-btn',
      }),
    );
    card.appendChild(actions);
    nodes.push(card);
    return nodes;
  }

  function renderServerCard(state: ZoneAState, inst: SavedInstance): HTMLElement {
    const status = state.statuses[inst.pairing_id] ?? 'Offline';
    const isOpening = state.openingPairingId === inst.pairing_id;
    const isActive = state.registry.active_pairing_id === inst.pairing_id;
    const card = el(doc, 'article', 'imp-za-card imp-za-server-card');
    card.dataset['pairingId'] = inst.pairing_id;
    if (isActive) card.dataset['active'] = 'true';

    const openBtn = el(doc, 'button', 'imp-za-server-open');
    openBtn.type = 'button';
    openBtn.disabled = isOpening;
    openBtn.dataset['testid'] = `open-server-${inst.pairing_id}`;
    openBtn.addEventListener('click', () => void controller.openInstance(inst.pairing_id));

    const titleRow = el(doc, 'span', 'imp-za-row-between');
    titleRow.appendChild(el(doc, 'span', 'imp-za-server-name', effectiveDisplayName(inst)));
    const rightMeta = el(doc, 'span', 'imp-za-server-trailing');
    if (inst.unread_count > 0) {
      rightMeta.appendChild(
        badge(doc, String(inst.unread_count), 'accent', { variant: 'solid', className: 'imp-za-tabular' }),
      );
    }
    rightMeta.appendChild(icon(doc, 'chevron-right', 'md'));
    titleRow.appendChild(rightMeta);

    const urlLine = el(doc, 'span', 'imp-za-server-url imp-za-mono', inst.base_url);
    const badges = el(doc, 'span', 'imp-za-badges');
    badges.append(
      badge(doc, status, STATUS_TONE[status], { dot: true }),
      transportBadge(doc, inst.base_url),
      badge(doc, `v${inst.handshake.protocol_version} · ${shortVersion(inst.handshake.ui_version)}`, 'neutral'),
    );
    const pushModes = supportedPushModes(inst);
    if (pushModes.length > 0) {
      badges.appendChild(
        badge(doc, inst.push.enabled && inst.push.mode ? `Push: ${inst.push.mode}` : 'Push: off', 'info'),
      );
    }
    if (inst.queued_outbox_count > 0) {
      badges.appendChild(
        badge(doc, `${inst.queued_outbox_count} queued`, 'warn', { className: 'imp-za-tabular' }),
      );
    }

    const refNow = now();
    const times = el(
      doc,
      'span',
      'imp-za-server-times',
      `Connected ${formatRelativeTime(inst.last_connected_at, { now: refNow })} · Active ${formatRelativeTime(inst.last_active_at, { now: refNow })}`,
    );

    openBtn.append(titleRow, urlLine, badges, times);
    card.appendChild(openBtn);

    if (pushModes.length > 0) {
      const optsList: SelectOption[] = [
        { value: 'off', label: 'Off' },
        ...pushModes.map((m) => ({ value: m, label: m === 'e2ee' ? 'Encrypted (E2EE)' : 'Wake only' })),
      ];
      const pushSel = selectControl(doc, {
        options: optsList,
        value: inst.push.enabled && inst.push.mode ? inst.push.mode : 'off',
        ariaLabel: `Push notifications for ${effectiveDisplayName(inst)}`,
        testId: `push-mode-${inst.pairing_id}`,
        onChange: (v) => {
          if (v === 'off' || v === 'e2ee' || v === 'wake') {
            void controller.setPushMode(inst.pairing_id, v as PushMode | 'off');
          }
        },
      });
      card.appendChild(
        field(doc, 'Push notifications', pushSel, {
          hint: 'Uses transient encrypted relay forwarding when enabled.',
        }),
      );
    }

    const actions = el(doc, 'div', 'imp-za-card-actions');
    if (status === 'Re-pair required') {
      actions.appendChild(
        button(doc, 'Re-pair', () => controller.showAddServer({ replacingPairingId: inst.pairing_id }), {
          variant: 'primary',
          testId: `repair-${inst.pairing_id}`,
        }),
      );
    }
    actions.append(
      button(doc, 'Rename', () => openRenameDialog(inst), {
        variant: 'ghost',
        leadingIcon: 'edit',
        testId: `rename-${inst.pairing_id}`,
      }),
      button(doc, 'Report', () => openReportDialog(inst), {
        variant: 'ghost',
        leadingIcon: 'message-square-warning',
        testId: `report-${inst.pairing_id}`,
      }),
      button(doc, 'Disconnect & Revoke', () => promptDisconnect(inst), {
        variant: 'danger',
        leadingIcon: 'trash',
        testId: `disconnect-${inst.pairing_id}`,
      }),
    );
    card.appendChild(actions);
    return card;
  }

  function renderSwitcher(state: ZoneAState): HTMLElement[] {
    const nodes: HTMLElement[] = [
      renderHeader('Servers', 'Each paired server runs in its own isolated storage and credential partition.', {
        trailing: [
          button(doc, 'Refresh', () => void controller.refreshStatuses(), {
            variant: 'ghost',
            leadingIcon: 'refresh-cw',
            iconOnly: true,
            ariaLabel: 'Refresh server status',
            testId: 'refresh-servers',
          }),
          button(doc, 'Settings', () => controller.showSettings(), {
            variant: 'ghost',
            leadingIcon: 'settings',
            iconOnly: true,
            ariaLabel: 'App settings',
            testId: 'open-settings',
          }),
        ],
      }),
    ];

    const notice = renderNotice(state);
    if (notice) nodes.push(notice);

    const list = el(doc, 'div', 'imp-za-list');
    list.dataset['testid'] = 'server-list';
    for (const inst of state.registry.instances) {
      list.appendChild(renderServerCard(state, inst));
    }
    nodes.push(list);

    const footer = el(doc, 'footer', 'imp-za-footer');
    footer.append(
      button(doc, 'Add server', () => controller.showAddServer(), {
        variant: 'primary',
        leadingIcon: 'plus',
        className: 'imp-za-full',
        testId: 'add-server-btn',
      }),
      button(doc, 'Try Demo', () => void controller.enterDemo(), {
        variant: 'outline',
        leadingIcon: 'play',
        className: 'imp-za-full',
        testId: 'try-demo-btn',
      }),
    );
    nodes.push(footer);
    return nodes;
  }

  function renderStatus(state: ZoneAState, cardState: StatusCardState): HTMLElement[] {
    const inst = state.registry.instances.find((i) => i.pairing_id === cardState.pairingId);
    const nodes: HTMLElement[] = [
      renderHeader(
        inst ? effectiveDisplayName(inst) : 'Server status',
        inst ? inst.base_url : null,
        { backLabel: 'Servers', onBack: () => controller.showSwitcher() },
      ),
    ];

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
    meta.appendChild(badge(doc, cardState.badge, STATUS_TONE[cardState.badge], { dot: true }));
    meta.appendChild(
      badge(
        doc,
        `${cardState.queuedOutboxCount} queued ${cardState.queuedOutboxCount === 1 ? 'write' : 'writes'}`,
        cardState.queuedOutboxCount > 0 ? 'warn' : 'neutral',
        { className: 'imp-za-tabular' },
      ),
    );
    sc.appendChild(meta);

    if (cardState.observedInstanceId && inst) {
      const dl = el(doc, 'dl', 'imp-za-kv');
      dl.append(
        ...kvRow(doc, 'Expected ID', inst.instance_id, true),
        ...kvRow(doc, 'Observed ID', cardState.observedInstanceId, true),
      );
      sc.appendChild(dl);
    }

    const actions = el(doc, 'div', 'imp-za-btn-stack imp-za-full');
    actions.dataset['slot'] = 'actions';
    if (cardState.canRetry) {
      actions.appendChild(
        button(doc, 'Retry', () => void controller.retryStatusCard(), {
          variant: 'primary',
          leadingIcon: 'refresh-cw',
          loading: state.openingPairingId === cardState.pairingId,
          className: 'imp-za-full',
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
          { variant: 'primary', leadingIcon: 'lock', className: 'imp-za-full', testId: 'status-sso-btn' },
        ),
      );
    }
    if (cardState.canRepair && inst) {
      actions.appendChild(
        button(doc, 'Re-pair server', () => controller.showAddServer({ replacingPairingId: inst.pairing_id }), {
          variant: 'primary',
          leadingIcon: 'lock',
          className: 'imp-za-full',
          testId: 'status-repair-btn',
        }),
      );
    }
    if (cardState.canOpenBrowser && inst) {
      actions.appendChild(
        button(doc, 'Open in browser', () => void controller.openExternal(inst.base_url), {
          variant: 'secondary',
          leadingIcon: 'external-link',
          className: 'imp-za-full',
          testId: 'status-browser-btn',
        }),
      );
    }
    actions.appendChild(
      button(doc, 'Switch server', () => controller.showSwitcher(), {
        variant: 'secondary',
        className: 'imp-za-full',
        testId: 'status-switcher-btn',
      }),
    );
    if (cardState.canDisconnect && inst) {
      actions.appendChild(
        button(doc, 'Disconnect & Revoke', () => promptDisconnect(inst), {
          variant: 'danger',
          leadingIcon: 'trash',
          className: 'imp-za-full',
          testId: 'status-disconnect-btn',
        }),
      );
    }
    actions.appendChild(
      button(doc, 'Report content or issue', () => openReportDialog(inst), {
        variant: 'ghost',
        leadingIcon: 'message-square-warning',
        className: 'imp-za-full',
        testId: 'status-report-btn',
      }),
    );
    sc.appendChild(actions);
    nodes.push(sc);

    if (cardState.tailscaleHint) {
      nodes.push(callout(doc, 'info', 'Tailscale HTTPS tip', cardState.tailscaleHint));
    }
    return nodes;
  }

  function renderSettings(state: ZoneAState): HTMLElement[] {
    const prefs = state.registry.prefs;
    const nodes: HTMLElement[] = [
      renderHeader('App settings', 'Device-only preferences stored outside every paired server.', {
        backLabel: state.registry.instances.length > 0 ? 'Servers' : 'Back',
        onBack: () => controller.showSwitcher(),
      }),
    ];

    const card = el(doc, 'section', 'imp-za-card');
    const themeSel = selectControl(doc, {
      options: THEME_OPTIONS,
      value: prefs.theme,
      ariaLabel: 'Appearance theme',
      testId: 'settings-theme-select',
      onChange: (v) => {
        if (v === 'system' || v === 'light' || v === 'dark') {
          void controller.updatePrefs({ theme: v });
        }
      },
    });
    card.appendChild(field(doc, 'Appearance', themeSel));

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

    card.append(autoSw, bioSw);
    nodes.push(card);

    const about = el(doc, 'section', 'imp-za-card');
    about.appendChild(el(doc, 'h2', 'imp-za-section-title', 'About'));
    const dl = el(doc, 'dl', 'imp-za-kv');
    dl.append(
      ...kvRow(doc, 'App version', APP_VERSION, true),
      ...kvRow(doc, 'Protocol range', `v${APP_MIN_PROTO}–v${APP_MAX_PROTO}`, true),
      ...kvRow(doc, 'ImpHost bridge', `v${IMP_HOST_VERSION}`, true),
      ...kvRow(doc, 'Zone A bridge', `v${ZONE_A_BRIDGE_VERSION} (${state.bridgeKind})`, true),
    );
    about.appendChild(dl);
    about.appendChild(
      button(doc, 'Report content or issue', () => openReportDialog(), {
        variant: 'ghost',
        leadingIcon: 'message-square-warning',
        className: 'imp-za-full',
      }),
    );
    nodes.push(about);
    return nodes;
  }

  function renderDemo(state: ZoneAState): HTMLElement[] {
    const demo = state.demo;
    if (!demo) return [];
    const { snapshot } = demo;
    const nodes: HTMLElement[] = [];

    const banner = el(doc, 'header', 'imp-za-demo-bar');
    const bannerTop = el(doc, 'div', 'imp-za-row-between');
    const titleWrap = el(doc, 'div', 'imp-za-brand');
    titleWrap.append(
      el(doc, 'h1', 'imp-za-demo-title', 'Impromptu'),
      badge(doc, 'Demo', 'accent', { variant: 'solid' }),
    );
    bannerTop.appendChild(titleWrap);
    bannerTop.appendChild(badge(doc, 'Offline · In-memory', 'info'));
    const bannerActions = el(doc, 'div', 'imp-za-btn-row');
    bannerActions.append(
      button(
        doc,
        'Reset Demo',
        () => {
          demoMessageDraft = '';
          demoTaskDraft = '';
          demoAgentDrafts.clear();
          void controller.resetDemo();
        },
        { variant: 'secondary', leadingIcon: 'refresh-cw', testId: 'reset-demo-btn' },
      ),
      button(doc, 'Exit to Servers', () => controller.exitDemo(), {
        variant: 'outline',
        leadingIcon: 'arrow-left',
        testId: 'exit-demo-btn',
        className: 'imp-za-grow',
      }),
    );
    banner.append(bannerTop, bannerActions);
    nodes.push(banner);

    const tabs = doc.createElement('imp-tabs') as ImpTabs;
    tabs.setAttribute('variant', 'pill');
    const tabItems: TabItem[] = [
      { id: 'channels', label: 'Channels', badge: snapshot.channels.length },
      { id: 'tasks', label: 'Tasks', badge: snapshot.tasks.length },
      { id: 'agents', label: 'Agents', badge: snapshot.agents.length },
    ];
    tabs.tabs = tabItems;
    tabs.value = demo.tab;
    tabs.dataset['testid'] = 'demo-tabs';
    tabs.addEventListener('imp-change', (ev) => {
      const next = (ev as CustomEvent<TabsChangeDetail>).detail?.value;
      if (next === 'channels' || next === 'tasks' || next === 'agents') {
        controller.setDemoTab(next as DemoTab);
      }
    });
    nodes.push(tabs);

    const refNow = now();
    if (demo.tab === 'channels') {
      const chanSel = selectControl(doc, {
        options: snapshot.channels.map((c) => ({ value: c.name, label: `#${c.name}`, description: c.topic })),
        value: demo.activeChannel,
        ariaLabel: 'Demo channel',
        testId: 'demo-channel-select',
        onChange: (v) => controller.setDemoChannel(v),
      });
      const activeChan = snapshot.channels.find((c) => c.name === demo.activeChannel);
      nodes.push(field(doc, 'Channel', chanSel, { hint: activeChan?.topic ?? null }));

      if (demo.activeThreadId) {
        nodes.push(
          button(doc, `Back to #${demo.activeChannel}`, () => controller.setDemoThread(null), {
            variant: 'ghost',
            leadingIcon: 'arrow-left',
            testId: 'demo-thread-back',
          }),
        );
      }

      const visible = demo.activeThreadId
        ? snapshot.messages.filter((m) => m.id === demo.activeThreadId || m.threadId === demo.activeThreadId)
        : snapshot.messages.filter((m) => m.channel === demo.activeChannel && m.threadId === null);

      const feed = el(doc, 'div', 'imp-za-list');
      feed.dataset['testid'] = 'demo-messages';
      for (const msg of visible) {
        const card = el(doc, 'article', 'imp-za-card imp-za-msg');
        const head = el(doc, 'div', 'imp-za-row-between');
        const who = el(doc, 'div', 'imp-za-brand');
        const av = doc.createElement('imp-avatar');
        av.setAttribute('name', msg.author);
        av.setAttribute('size', 'sm');
        who.append(av, el(doc, 'strong', 'imp-za-msg-author', msg.author));
        head.append(who, el(doc, 'span', 'imp-za-msg-time', formatRelativeTime(msg.createdAt, { now: refNow })));
        card.append(head, el(doc, 'p', 'imp-za-msg-body', msg.text));
        if (!demo.activeThreadId) {
          const label = msg.replyCount === 1 ? '1 reply' : msg.replyCount > 1 ? `${msg.replyCount} replies` : 'Reply';
          card.appendChild(
            button(doc, label, () => controller.setDemoThread(msg.id), {
              variant: 'ghost',
              leadingIcon: 'message-circle',
              testId: `demo-open-thread-${msg.id}`,
            }),
          );
        }
        feed.appendChild(card);
      }
      nodes.push(feed);

      const compose = el(doc, 'div', 'imp-za-card');
      const send = (): void => {
        const text = demoMessageDraft.trim();
        if (!text) return;
        demoMessageDraft = '';
        void controller.postDemoMessage(text);
      };
      const msgInp = input(doc, {
        value: demoMessageDraft,
        placeholder: demo.activeThreadId ? 'Reply in thread…' : `Message #${demo.activeChannel}…`,
        testId: 'demo-message-input',
        onInput: (v) => {
          demoMessageDraft = v;
        },
        onEnter: send,
      });
      compose.append(
        field(doc, demo.activeThreadId ? 'Thread reply' : 'New message', msgInp),
        button(doc, 'Send', send, {
          variant: 'primary',
          leadingIcon: 'send',
          className: 'imp-za-full',
          testId: 'demo-send-btn',
        }),
      );
      nodes.push(compose);
    } else if (demo.tab === 'tasks') {
      const addCard = el(doc, 'section', 'imp-za-card');
      const create = (): void => {
        const title = demoTaskDraft.trim();
        if (!title) return;
        demoTaskDraft = '';
        void controller.createDemoTask(title, demoTaskPriority);
      };
      const titleInp = input(doc, {
        value: demoTaskDraft,
        placeholder: 'Add a demo task…',
        testId: 'demo-task-input',
        onInput: (v) => {
          demoTaskDraft = v;
        },
        onEnter: create,
      });
      const prioSel = selectControl(doc, {
        options: TASK_PRIORITY_OPTIONS,
        value: String(demoTaskPriority),
        ariaLabel: 'Task priority',
        testId: 'demo-task-priority',
        onChange: (v) => {
          demoTaskPriority = v === '1' ? 1 : v === '3' ? 3 : 2;
        },
      });
      addCard.append(
        field(doc, 'New task', titleInp),
        field(doc, 'Priority', prioSel),
        button(doc, 'Add task', create, {
          variant: 'primary',
          leadingIcon: 'plus',
          className: 'imp-za-full',
          testId: 'demo-add-task-btn',
        }),
      );
      nodes.push(addCard);

      const list = el(doc, 'div', 'imp-za-list');
      list.dataset['testid'] = 'demo-tasks';
      for (const task of snapshot.tasks) {
        const card = el(doc, 'article', 'imp-za-card');
        const head = el(doc, 'div', 'imp-za-row-between');
        head.append(
          el(doc, 'strong', 'imp-za-server-name', task.title),
          badge(doc, `P${task.priority}`, task.priority === 1 ? 'warn' : 'neutral'),
        );
        card.append(
          head,
          el(doc, 'p', 'imp-za-msg-body', task.summary),
          el(doc, 'span', 'imp-za-msg-time', `Assigned to ${task.assignee}`),
        );
        const stSel = selectControl(doc, {
          options: TASK_STATUS_OPTIONS,
          value: task.status,
          ariaLabel: `Status for ${task.title}`,
          testId: `demo-task-status-${task.id}`,
          onChange: (v) => void controller.setDemoTaskStatus(task.id, v as DemoTaskStatus),
        });
        card.appendChild(field(doc, 'Status', stSel));
        list.appendChild(card);
      }
      nodes.push(list);
    } else {
      const list = el(doc, 'div', 'imp-za-list');
      list.dataset['testid'] = 'demo-agents';
      for (const agent of snapshot.agents) {
        const card = el(doc, 'article', 'imp-za-card');
        const head = el(doc, 'div', 'imp-za-row-between');
        const who = el(doc, 'div', 'imp-za-brand');
        who.append(icon(doc, 'bot', 'md'), el(doc, 'strong', 'imp-za-server-name', agent.name));
        head.append(
          who,
          badge(doc, agent.status === 'active' ? 'Active' : 'Idle', agent.status === 'active' ? 'ok' : 'neutral', {
            dot: true,
          }),
        );
        card.append(
          head,
          badge(doc, `Role: ${agent.role}`, 'info'),
          el(doc, 'p', 'imp-za-msg-body', agent.summary),
        );
        if (agent.lastNote) {
          card.appendChild(el(doc, 'p', 'imp-za-agent-note', `Latest note: ${agent.lastNote}`));
        }
        const sendNote = (): void => {
          const note = (demoAgentDrafts.get(agent.id) ?? '').trim();
          if (!note) return;
          demoAgentDrafts.delete(agent.id);
          void controller.steerDemoAgent(agent.id, note);
        };
        const noteInp = input(doc, {
          value: demoAgentDrafts.get(agent.id) ?? '',
          placeholder: `Send a note to ${agent.name}…`,
          testId: `demo-agent-input-${agent.id}`,
          onInput: (v) => demoAgentDrafts.set(agent.id, v),
          onEnter: sendNote,
        });
        card.append(
          field(doc, 'Steer note', noteInp),
          button(doc, 'Send note', sendNote, {
            variant: 'secondary',
            leadingIcon: 'send',
            className: 'imp-za-full',
            testId: `demo-agent-send-${agent.id}`,
          }),
        );
        list.appendChild(card);
      }
      nodes.push(list);
    }

    return nodes;
  }

  function renderLocked(state: ZoneAState): HTMLElement[] {
    const sc = doc.createElement('imp-state-card') as ImpStateCard;
    sc.setAttribute('kind', 'empty');
    sc.setAttribute('icon', 'lock');
    sc.setAttribute('title', 'Impromptu is locked');
    sc.setAttribute('description', 'Unlock with biometrics to open your paired servers.');
    const actions = el(doc, 'div', 'imp-za-btn-stack imp-za-full');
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
        { variant: 'primary', leadingIcon: 'lock', className: 'imp-za-full', testId: 'unlock-btn' },
      ),
      button(doc, 'Show servers', () => controller.showSwitcher(), {
        variant: 'ghost',
        className: 'imp-za-full',
      }),
    );
    sc.appendChild(actions);
    return [renderHeader('Locked', null), sc];
  }

  function render(state: ZoneAState): void {
    if (suppressRender || ac.signal.aborted) return;
    syncTheme(state.registry.prefs.theme);
    root.dataset['zoneAView'] = state.view;
    let children: HTMLElement[];
    switch (state.view) {
      case 'loading':
        children = [renderHeader('Loading…', 'Checking saved servers on this device.')];
        break;
      case 'locked':
        children = renderLocked(state);
        break;
      case 'onboarding':
        children = renderOnboarding(state);
        break;
      case 'confirm_origin':
        children = renderConfirmOrigin(state);
        break;
      case 'switcher':
        children = renderSwitcher(state);
        break;
      case 'status':
        children = state.statusCard ? renderStatus(state, state.statusCard) : renderSwitcher(state);
        break;
      case 'settings':
        children = renderSettings(state);
        break;
      case 'demo':
        children = renderDemo(state);
        break;
    }
    stage.replaceChildren(...children);
  }

  const unsub = controller.subscribe(render);
  render(controller.state);

  return () => {
    unsub();
    ac.abort();
    overlayHost.replaceChildren();
    stage.replaceChildren();
  };
}
