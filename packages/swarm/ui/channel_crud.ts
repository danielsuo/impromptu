// Lightweight user-channel CRUD validation, HTTP client, optimistic overlay, and
// `<imp-dialog>` / `<imp-menu>` controls for `swarm.feed`'s channel drawer.

import '@imp/components/dialog.js';
import '@imp/components/menu.js';

import {defineButton, type ImpButton} from '@imp/components/button.js';
import {defineCallout, type ImpCallout} from '@imp/components/callout.js';
import type {ImpDialog} from '@imp/components/dialog.js';
import {defineField, type ImpField} from '@imp/components/field.js';
import {defineInput, type ImpInput} from '@imp/components/input.js';
import type {ImpMenu, MenuItem} from '@imp/components/menu.js';
import {shouldSuppressAutoFocus} from '@imp/components/omnibox_helpers.js';
import {defineStack, type ImpStack} from '@imp/components/stack.js';
import {showToast} from '@imp/components/toast.js';
import {isEditableElement, isElementVisible} from '@imp/core/focus.js';
import {copyText} from '@imp/core/format.js';
import type {ImpClient} from '@imp/core/host/client.js';
import {LOADING_DELAY_MS} from '@imp/core/motion.js';

import {
  type BindFeedChannelsOpts,
  type ChannelDeleteMark,
  type ChannelOverlayState,
  type ChatChannelItem,
  EMPTY_CHANNEL_OVERLAY,
  type FeedChannelsBinding,
  MAIN_CHANNEL,
  PLUGIN_CHANNEL_PREFIX,
  bindFeedChannels,
  channelRecordToNode,
  isValidUserChannelId,
  mergeChannelNodes,
  normalizeChannelParam,
  reconcileChannelOverlay,
} from './channels.js';
import {UNAVAILABLE_OFFLINE, createChannelsApiClient} from './outbox.js';
export {
  type BindFeedChannelsOpts,
  type ChannelDeleteMark,
  type ChannelOverlayState,
  EMPTY_CHANNEL_OVERLAY,
  type FeedChannelsBinding,
  bindFeedChannels,
  channelRecordToNode,
  createChannelsApiClient,
  mergeChannelNodes,
  reconcileChannelOverlay,
};

/** Builds a canonical shareable URL for a Chat channel, preserving an explicit `store_id` param. */
export function buildChannelLink(channelId: string, baseHref?: string): string {
  const norm = normalizeChannelParam(channelId) || 'main';
  const rel = norm === 'main' ? '/' : `/?channel=${encodeURIComponent(norm)}`;
  if (!baseHref) return rel;
  try {
    const u = new URL(baseHref);
    const sid = u.searchParams.get('store_id');
    u.search = '';
    u.hash = '';
    if (sid) u.searchParams.set('store_id', sid);
    if (norm !== 'main') u.searchParams.set('channel', norm);
    return u.toString();
  } catch {
    return rel;
  }
}

/** Maximum byte/character length for a canonical user channel name (matches backend `MAX_CHANNEL_LEN`). */
export const MAX_USER_CHANNEL_LEN = 64;
/** Maximum Unicode scalar length for an optional user channel topic/description. */
export const MAX_CHANNEL_DESCRIPTION_CHARS = 240;

const CONTROL_CHAR_RE = /[\u0000-\u001f\u007f-\u009f]/;

/** Live content and subscription counts reported for a user channel. */
export interface ChannelUsageCounts {
  readonly messageCount: number;
  readonly taskCount: number;
  readonly subscriptionCount: number;
}

/** Wire record returned by `/api/channels` and `/api/channels/{id}`. */
export interface ChannelApiRecord {
  readonly id: string;
  readonly label: string;
  readonly description: string;
  readonly source: 'builtin' | 'user' | 'plugin';
  readonly editable?: boolean;
  readonly version?: number;
  readonly created_at?: number;
  readonly updated_at?: number;
  readonly created_by?: string;
  readonly renamed_from?: string;
  readonly renamed_at?: number;
  readonly message_count?: number;
  readonly task_count?: number;
  readonly subscription_count?: number;
}

/** Payload for `POST /api/channels`. */
export interface ChannelCreateInput {
  readonly name: string;
  readonly description?: string;
  readonly client_op_id?: string;
}

/** Payload for `PATCH /api/channels/{id}`. */
export interface ChannelUpdateInput {
  readonly name?: string;
  readonly description?: string;
  readonly expected_version?: number;
  readonly client_op_id?: string;
}

/** Response payload for `PATCH /api/channels/{id}`. */
export interface ChannelUpdatePayload {
  readonly channel: ChannelApiRecord;
  readonly previous_id: string;
  readonly renamed: boolean;
  readonly changed: boolean;
  readonly migrated_messages: number;
  readonly migrated_tasks: number;
  readonly migrated_subscriptions: number;
}

/** Response payload for `DELETE /api/channels/{id}`. */
export interface ChannelDeletePayload {
  readonly id: string;
  readonly deleted: boolean;
  readonly moved_messages: number;
  readonly moved_tasks: number;
  readonly removed_subscriptions: number;
}

/** Discriminated HTTP result returned by `ChannelsApiClient`. */
export type ChannelsApiResult<T> =
  | { readonly ok: true; readonly status: number; readonly data: T; readonly seq?: number; readonly deduped?: boolean }
  | {
      readonly ok: false;
      readonly status: number;
      readonly error: string;
      readonly code?: string;
      readonly retryAfterMs?: number;
      readonly serverVersion?: number;
      readonly aborted?: boolean;
    };

/** Transport interface for user-channel CRUD endpoints. */
export interface ChannelsApiClient {
  getChannel(id: string, signal?: AbortSignal): Promise<ChannelsApiResult<ChannelApiRecord>>;
  createChannel(input: ChannelCreateInput, signal?: AbortSignal): Promise<ChannelsApiResult<ChannelApiRecord>>;
  updateChannel(id: string, patch: ChannelUpdateInput, signal?: AbortSignal): Promise<ChannelsApiResult<ChannelUpdatePayload>>;
  deleteChannel(id: string, signal?: AbortSignal): Promise<ChannelsApiResult<ChannelDeletePayload>>;
}

/** Validation outcome for channel form fields. */
export type ChannelFieldValidation =
  | { readonly ok: true; readonly value: string }
  | { readonly ok: false; readonly error: string };

/** Validates and normalizes a user channel name identically to backend `parse_user_channel_name`. */
export function validateUserChannelName(
  raw: string,
  opts?: { readonly existingIds?: Iterable<string>; readonly currentId?: string | null },
): ChannelFieldValidation {
  const norm = normalizeChannelParam(raw);
  if (!norm) {
    return { ok: false, error: 'Channel name is required.' };
  }
  if (norm === MAIN_CHANNEL) {
    return { ok: false, error: "'main' is the built-in default channel and cannot be used." };
  }
  if (norm.startsWith(PLUGIN_CHANNEL_PREFIX)) {
    return { ok: false, error: "The 'imp::' prefix is reserved for plugin-managed channels." };
  }
  if (norm.length > MAX_USER_CHANNEL_LEN) {
    return { ok: false, error: `Channel name must be at most ${MAX_USER_CHANNEL_LEN} characters.` };
  }
  if (!isValidUserChannelId(norm)) {
    return {
      ok: false,
      error: "Start and end with a letter or number; use only lowercase letters, numbers, '-', or '_'.",
    };
  }
  const current = opts?.currentId ? normalizeChannelParam(opts.currentId) : '';
  if (opts?.existingIds && norm !== current) {
    for (const existing of opts.existingIds) {
      if (normalizeChannelParam(existing) === norm) {
        return { ok: false, error: `Channel > ${norm} already exists.` };
      }
    }
  }
  return { ok: true, value: norm };
}

/** Validates an optional single-line channel topic/description (`<= 240` Unicode scalar values). */
export function validateChannelDescription(raw: string): ChannelFieldValidation {
  const clean = raw.trim();
  if (CONTROL_CHAR_RE.test(clean)) {
    return { ok: false, error: 'Topic must be a single line without control characters.' };
  }
  const len = [...clean].length;
  if (len > MAX_CHANNEL_DESCRIPTION_CHARS) {
    return { ok: false, error: `Topic must be at most ${MAX_CHANNEL_DESCRIPTION_CHARS} characters (got ${len}).` };
  }
  return { ok: true, value: clean };
}

function plural(count: number, singular: string, pluralWord = `${singular}s`): string {
  return `${count} ${count === 1 ? singular : pluralWord}`;
}

/** Formats the confirmation-dialog impact summary for deleting a user channel. */
export function formatChannelDeleteImpact(counts: ChannelUsageCounts): string {
  const msgs = Math.max(0, Math.floor(counts.messageCount));
  const tasks = Math.max(0, Math.floor(counts.taskCount));
  const subs = Math.max(0, Math.floor(counts.subscriptionCount));
  if (msgs === 0 && tasks === 0 && subs === 0) {
    return 'This channel is empty. Deleting it removes it from the channel list.';
  }
  const moved: string[] = [];
  if (msgs > 0) moved.push(plural(msgs, 'message'));
  if (tasks > 0) moved.push(plural(tasks, 'task'));
  const sentences: string[] = [];
  if (moved.length > 0) {
    sentences.push(`${moved.join(' and ')} will move to > main so no history is lost.`);
  }
  if (subs > 0) {
    sentences.push(`${plural(subs, 'subscription')} will be removed.`);
  }
  return sentences.join(' ');
}

/** Dependencies wired into `createChannelCrudController`. */
export interface ChannelCrudDeps {
  readonly api: ChannelsApiClient;
  readonly getExistingIds: () => readonly string[];
  readonly getLocalCounts: (channelId: string) => ChannelUsageCounts;
  readonly getUnread?: (channelId: string) => number;
  readonly isMuted?: (channelId: string) => boolean;
  readonly isOffline?: () => boolean;
  readonly canRenameOffline?: (channelId: string) => boolean;
  readonly onMarkRead?: (channel: ChatChannelItem) => void;
  readonly onSetMuted?: (channel: ChatChannelItem, muted: boolean) => void;
  readonly onCopyLink?: (channel: ChatChannelItem) => void;
  readonly onCreated: (channel: ChannelApiRecord) => (() => void) | void;
  readonly onUpdated: (payload: ChannelUpdatePayload, previous: ChatChannelItem) => void;
  readonly onDeleted: (payload: ChannelDeletePayload, previous: ChatChannelItem) => void;
  readonly portalHost?: HTMLElement;
}

/** Imperative handle for opening channel create, edit, delete, and row-menu overlays. */
export interface ChannelCrudController {
  openCreate(trigger?: HTMLElement | null): void;
  openEdit(channel: ChatChannelItem, trigger?: HTMLElement | null): void;
  openDelete(channel: ChatChannelItem, trigger?: HTMLElement | null): void;
  openRowMenu(anchor: HTMLElement, channel: ChatChannelItem): void;
  syncOffline(): void;
  closeMenu(): void;
  closeAll(): void;
}

function isEditableUserChannel(ch: ChatChannelItem): boolean {
  return ch.source === 'user' && isValidUserChannelId(ch.id);
}

/** Builds scoped row-menu actions; Edit/Delete are strictly limited to mutable user channels. */
export function buildChannelRowMenuItems(
  channel: ChatChannelItem,
  opts: {
    readonly unread?: number;
    readonly muted?: boolean;
    readonly offline?: boolean;
    readonly onMarkRead?: () => void;
    readonly onToggleMute?: () => void;
    readonly onCopyLink?: () => void;
    readonly onEdit?: () => void;
    readonly onDelete?: () => void;
  },
): MenuItem[] {
  const items: MenuItem[] = [];
  if (opts.onMarkRead) {
    items.push({ id: 'mark-read', label: 'Mark as read', disabled: !((opts.unread ?? 0) > 0), onSelect: opts.onMarkRead });
  }
  if (opts.onToggleMute) {
    items.push({ id: 'toggle-mute', label: opts.muted ? 'Unmute channel' : 'Mute channel', onSelect: opts.onToggleMute });
  }
  if (opts.onCopyLink) {
    items.push({ id: 'copy-link', label: 'Copy link', onSelect: opts.onCopyLink });
  }
  if (isEditableUserChannel(channel) && (opts.onEdit || opts.onDelete)) {
    if (items.length > 0) items.push({ kind: 'separator' });
    if (opts.onEdit) items.push({ id: 'edit', label: 'Edit channel\u2026', onSelect: opts.onEdit });
    if (opts.onDelete) {
      items.push(opts.offline
        ? { id: 'delete', label: `Delete channel\u2026 (${UNAVAILABLE_OFFLINE})`, tone: 'danger', disabled: true }
        : { id: 'delete', label: 'Delete channel\u2026', tone: 'danger', onSelect: opts.onDelete });
    }
  }
  return items;
}

function focusInput(el: ImpInput): void {
  const inner = el.querySelector<HTMLInputElement>('input');
  (inner ?? el).focus({ preventScroll: true });
}

/**
 * Lazily mounts compact `<imp-dialog>` (create/edit & delete-confirm) and `<imp-menu>`
 * (scoped per-row channel actions) overlays. Zero DOM is attached until first use.
 */
export function createChannelCrudController(
  doc: Document,
  sig: AbortSignal,
  deps: ChannelCrudDeps,
): ChannelCrudController {
  let mounted = false;
  let formDlg: ImpDialog | null = null;
  let formErr: ImpCallout | null = null;
  let formErrText: HTMLSpanElement | null = null;
  let nameField: ImpField | null = null;
  let nameInput: ImpInput | null = null;
  let descField: ImpField | null = null;
  let descInput: ImpInput | null = null;
  let submitBtn: ImpButton | null = null;
  let submitLabel: HTMLSpanElement | null = null;
  let cancelBtn: ImpButton | null = null;

  let delDlg: ImpDialog | null = null;
  let delImpact: ImpCallout | null = null;
  let delImpactText: HTMLSpanElement | null = null;
  let delErr: ImpCallout | null = null;
  let delErrText: HTMLSpanElement | null = null;
  let delConfirmBtn: ImpButton | null = null;
  let delCancelBtn: ImpButton | null = null;

  let rowMenu: ImpMenu | null = null;

  let formMode: 'create' | 'edit' = 'create';
  let editTarget: ChatChannelItem | null = null;
  let formBusy = false;
  let formReturnFocus: HTMLElement | null = null;

  let delTarget: ChatChannelItem | null = null;
  let delBusy = false;
  let delReqSeq = 0;
  let delReturnFocus: HTMLElement | null = null;

  const restoreFocus = (el: HTMLElement | null): void => {
    if (!el || sig.aborted || !el.isConnected || !isElementVisible(el)) return;
    if (shouldSuppressAutoFocus(doc.defaultView) && (isEditableElement(el) || Boolean(el.closest?.('imp-omnibox, imp-composer')))) return;
    el.focus({ preventScroll: true });
  };

  let formBusyTimer: ReturnType<typeof setTimeout> | null = null;
  let formBusyShown = false;
  let delBusyTimer: ReturnType<typeof setTimeout> | null = null;
  let delBusyShown = false;

  const clearFormBusyTimer = (): void => {
    if (formBusyTimer !== null) { clearTimeout(formBusyTimer); formBusyTimer = null; }
  };
  const clearDelBusyTimer = (): void => {
    if (delBusyTimer !== null) { clearTimeout(delBusyTimer); delBusyTimer = null; }
  };
  const isRenameLocked = (): boolean =>
    formMode === 'edit' && Boolean(editTarget && deps.isOffline?.() && !deps.canRenameOffline?.(editTarget.id));
  const setFormControlsDisabled = (disabled: boolean): void => {
    const rl = isRenameLocked();
    if (nameInput) {
      nameInput.disabled = disabled || rl;
      nameInput.title = rl ? UNAVAILABLE_OFFLINE : '';
    }
    if (descInput) descInput.disabled = disabled;
    if (cancelBtn) cancelBtn.disabled = disabled;
  };

  const setFormBusy = (busy: boolean): void => {
    formBusy = busy;
    clearFormBusyTimer();
    if (formDlg) {
      formDlg.loading = busy;
      formDlg.dismissible = !busy;
    }
    if (submitBtn) submitBtn.loading = busy;
    if (busy) {
      formBusyShown = false;
      // Defer disabled-opacity dimming past LOADING_DELAY_MS so fast creates do not flash.
      formBusyTimer = setTimeout(() => {
        formBusyTimer = null;
        if (!sig.aborted && formBusy) {
          formBusyShown = true;
          setFormControlsDisabled(true);
        }
      }, LOADING_DELAY_MS);
    } else {
      formBusyShown = false;
      setFormControlsDisabled(false);
    }
  };

  const finishFormBusyForExit = (): void => {
    const shown = formBusyShown || Boolean(submitBtn?.hasAttribute('data-loading-shown'));
    formBusy = false;
    clearFormBusyTimer();
    // Cancel pending <120ms busy transitions immediately; keep already-visible busy chrome steady through exit.
    if (!shown) setFormBusy(false);
  };

  const setFormError = (msg: string): void => {
    if (!formErr || !formErrText) return;
    formErrText.textContent = msg;
    formErr.hidden = !msg;
  };

  const setDelBusy = (busy: boolean): void => {
    delBusy = busy;
    clearDelBusyTimer();
    if (delDlg) {
      delDlg.loading = busy;
      delDlg.dismissible = !busy;
    }
    if (delConfirmBtn) {
      const off = Boolean(deps.isOffline?.());
      delConfirmBtn.loading = busy;
      delConfirmBtn.disabled = off;
      delConfirmBtn.title = off ? UNAVAILABLE_OFFLINE : '';
    }
    if (busy) {
      delBusyShown = false;
      delBusyTimer = setTimeout(() => {
        delBusyTimer = null;
        if (!sig.aborted && delBusy) {
          delBusyShown = true;
          if (delCancelBtn) delCancelBtn.disabled = true;
        }
      }, LOADING_DELAY_MS);
    } else {
      delBusyShown = false;
      if (delCancelBtn) delCancelBtn.disabled = false;
    }
  };

  const finishDelBusyForExit = (): void => {
    const shown = delBusyShown || Boolean(delConfirmBtn?.hasAttribute('data-loading-shown'));
    delBusy = false;
    clearDelBusyTimer();
    if (!shown) setDelBusy(false);
  };

  const setDelError = (msg: string): void => {
    if (!delErr || !delErrText) return;
    delErrText.textContent = msg;
    delErr.hidden = !msg;
  };

  const applyDeleteImpact = (counts: ChannelUsageCounts): void => {
    if (!delImpact || !delImpactText) return;
    const hasContent = counts.messageCount > 0 || counts.taskCount > 0 || counts.subscriptionCount > 0;
    delImpact.tone = hasContent ? 'warning' : 'info';
    delImpactText.textContent = formatChannelDeleteImpact(counts);
  };

  const submitForm = async (): Promise<void> => {
    if (sig.aborted || formBusy || !formDlg?.open || !nameField || !nameInput || !descField || !descInput) return;
    nameField.error = '';
    descField.error = '';
    setFormError('');

    const current = formMode === 'edit' ? editTarget : null;
    if (formMode === 'edit' && (!current || !isEditableUserChannel(current))) {
      setFormError('This channel cannot be edited.');
      return;
    }

    const nameCheck = validateUserChannelName(nameInput.value, {
      existingIds: deps.getExistingIds(),
      currentId: current?.id ?? null,
    });
    if (!nameCheck.ok) {
      nameField.error = nameCheck.error;
      focusInput(nameInput);
      return;
    }
    const descCheck = validateChannelDescription(descInput.value);
    if (!descCheck.ok) {
      descField.error = descCheck.error;
      focusInput(descInput);
      return;
    }

    setFormBusy(true);
    if (formMode === 'create') {
      const res = await deps.api.createChannel(
        { name: nameCheck.value, description: descCheck.value },
        sig,
      );
      if (sig.aborted) return;
      if (!res.ok) {
        setFormBusy(false);
        if (res.status === 409 || (res.status === 400 && /name/i.test(res.error))) {
          nameField.error = res.error;
          focusInput(nameInput);
        } else if (res.status === 400 && /topic/i.test(res.error)) {
          descField.error = res.error;
          focusInput(descInput);
        } else {
          setFormError(res.error);
        }
        return;
      }
      // Keep exit-frame visuals steady; clear already-shown busy chrome once the dialog finishes exiting.
      finishFormBusyForExit();
      formReturnFocus = null;
      const afterExit = deps.onCreated(res.data);
      formDlg.close('programmatic', {
        restoreFocus: false,
        onExited: () => {
          if (!sig.aborted && formDlg && !formDlg.open) setFormBusy(false);
          afterExit?.();
        },
      });
      return;
    }

    const prev = current!;
    const res = await deps.api.updateChannel(
      prev.id,
      {
        name: nameCheck.value,
        description: descCheck.value,
        ...(typeof prev.version === 'number' ? { expected_version: prev.version } : {}),
      },
      sig,
    );
    if (sig.aborted) return;
    if (!res.ok) {
      setFormBusy(false);
      if (res.status === 409 && /already exists/i.test(res.error)) {
        nameField.error = res.error;
        focusInput(nameInput);
      } else if (res.status === 400 && /name/i.test(res.error)) {
        nameField.error = res.error;
        focusInput(nameInput);
      } else if (res.status === 400 && /topic/i.test(res.error)) {
        descField.error = res.error;
        focusInput(descInput);
      } else {
        setFormError(res.error);
      }
      return;
    }
    finishFormBusyForExit();
    if (res.data.renamed) formReturnFocus = null;
    formDlg.close('programmatic', {
      onExited: () => {
        if (!sig.aborted && formDlg && !formDlg.open) setFormBusy(false);
      },
    });
    deps.onUpdated(res.data, prev);
  };

  const confirmDelete = async (): Promise<void> => {
    if (sig.aborted || delBusy || !delDlg?.open || !delTarget) return;
    if (deps.isOffline?.()) { setDelError(UNAVAILABLE_OFFLINE); return; }
    const target = delTarget;
    setDelError('');
    setDelBusy(true);
    const res = await deps.api.deleteChannel(target.id, sig);
    if (sig.aborted) return;
    if (!res.ok) {
      setDelBusy(false);
      setDelError(res.error);
      return;
    }
    finishDelBusyForExit();
    delReturnFocus = null;
    delDlg.close('programmatic', {
      onExited: () => {
        if (!sig.aborted && delDlg && !delDlg.open) setDelBusy(false);
      },
    });
    deps.onDeleted(res.data, target);
  };

  const ensureMounted = (): void => {
    if (mounted || sig.aborted) return;
    mounted = true;
    defineButton();
    defineCallout();
    defineField();
    defineInput();
    defineStack();

    const portal = deps.portalHost ?? doc.body;

    // --- Create / Edit dialog ---
    const fd = doc.createElement('imp-dialog') as ImpDialog;
    fd.className = 'swarm-channel-dialog swarm-channel-ui';
    fd.dataset['part'] = 'channel-form-dialog';
    fd.size = 'sm';

    const form = doc.createElement('form');
    form.noValidate = true;
    const stack = doc.createElement('imp-stack') as ImpStack;
    stack.gap = '3';

    const fe = doc.createElement('imp-callout') as ImpCallout;
    fe.tone = 'danger';
    fe.dataset['part'] = 'form-error';
    fe.hidden = true;
    const feText = doc.createElement('span');
    fe.appendChild(feText);

    const ni = doc.createElement('imp-input') as ImpInput;
    ni.name = 'name';
    ni.placeholder = 'e.g. design';
    ni.dataset['field'] = 'channel-name';
    ni.setAttribute('autocomplete', 'off');
    const nf = doc.createElement('imp-field') as ImpField;
    nf.label = 'Name';
    nf.hint = "Lowercase letters, numbers, '-' or '_' (max 64).";
    nf.required = true;
    nf.dataset['part'] = 'channel-name-field';
    nf.appendChild(ni);

    const di = doc.createElement('imp-input') as ImpInput;
    di.name = 'description';
    di.placeholder = 'Optional short topic';
    di.dataset['field'] = 'channel-description';
    const df = doc.createElement('imp-field') as ImpField;
    df.label = 'Topic';
    df.hint = `Optional, up to ${MAX_CHANNEL_DESCRIPTION_CHARS} characters.`;
    df.dataset['part'] = 'channel-description-field';
    df.appendChild(di);

    const cb = doc.createElement('imp-button') as ImpButton;
    cb.variant = 'ghost';
    cb.type = 'button';
    cb.dataset['action'] = 'cancel-channel-form';
    cb.textContent = 'Cancel';

    const sb = doc.createElement('imp-button') as ImpButton;
    sb.variant = 'primary';
    sb.type = 'submit';
    sb.dataset['action'] = 'submit-channel-form';
    const sbLabel = doc.createElement('span');
    sbLabel.textContent = 'Create channel';
    sb.appendChild(sbLabel);

    const actions = doc.createElement('imp-stack') as ImpStack;
    actions.direction = 'row';
    actions.gap = '2';
    actions.justify = 'end';
    actions.wrap = true;
    actions.append(cb, sb);

    stack.append(fe, nf, df, actions);
    form.appendChild(stack);
    form.addEventListener('beforeinput', (ev) => {
      if (formBusy) ev.preventDefault();
    }, { signal: sig });
    fd.appendChild(form);

    ni.addEventListener('imp-input', () => {
      if (nf.error) nf.error = '';
      if (!fe.hidden) setFormError('');
    }, { signal: sig });
    di.addEventListener('imp-input', () => {
      if (df.error) df.error = '';
      if (!fe.hidden) setFormError('');
    }, { signal: sig });
    const onFieldKeyDown = (ev: KeyboardEvent): void => {
      if (ev.key === 'Enter' && !ev.isComposing && !ev.shiftKey && !ev.metaKey && !ev.ctrlKey && !ev.altKey) {
        ev.preventDefault();
        void submitForm();
      }
    };
    ni.addEventListener('keydown', onFieldKeyDown, { signal: sig });
    di.addEventListener('keydown', onFieldKeyDown, { signal: sig });
    form.addEventListener('submit', (ev) => {
      ev.preventDefault();
      void submitForm();
    }, { signal: sig });
    sb.addEventListener('imp-action', () => {
      if (typeof form.requestSubmit !== 'function') void submitForm();
    }, { signal: sig });
    cb.addEventListener('imp-action', () => {
      if (!formBusy) fd.close('programmatic');
    }, { signal: sig });
    fd.addEventListener('imp-close', () => {
      const target = formReturnFocus;
      formReturnFocus = null;
      restoreFocus(target);
    }, { signal: sig });

    // --- Delete confirmation dialog ---
    const dd = doc.createElement('imp-dialog') as ImpDialog;
    dd.className = 'swarm-channel-dialog swarm-channel-ui';
    dd.dataset['part'] = 'channel-delete-dialog';
    dd.size = 'sm';

    const dStack = doc.createElement('imp-stack') as ImpStack;
    dStack.gap = '3';

    const dImp = doc.createElement('imp-callout') as ImpCallout;
    dImp.tone = 'info';
    dImp.dataset['part'] = 'delete-impact';
    const dImpText = doc.createElement('span');
    dImp.appendChild(dImpText);

    const dErr = doc.createElement('imp-callout') as ImpCallout;
    dErr.tone = 'danger';
    dErr.dataset['part'] = 'delete-error';
    dErr.hidden = true;
    const dErrText = doc.createElement('span');
    dErr.appendChild(dErrText);

    const dCancel = doc.createElement('imp-button') as ImpButton;
    dCancel.variant = 'ghost';
    dCancel.type = 'button';
    dCancel.dataset['action'] = 'cancel-delete-channel';
    dCancel.textContent = 'Cancel';

    const dConfirm = doc.createElement('imp-button') as ImpButton;
    dConfirm.variant = 'danger';
    dConfirm.type = 'button';
    dConfirm.dataset['action'] = 'confirm-delete-channel';
    dConfirm.textContent = 'Delete channel';

    const dActions = doc.createElement('imp-stack') as ImpStack;
    dActions.direction = 'row';
    dActions.gap = '2';
    dActions.justify = 'end';
    dActions.wrap = true;
    dActions.append(dCancel, dConfirm);

    dStack.append(dImp, dErr, dActions);
    dd.appendChild(dStack);

    dCancel.addEventListener('imp-action', () => {
      if (!delBusy) dd.close('programmatic');
    }, { signal: sig });
    dConfirm.addEventListener('imp-action', () => {
      void confirmDelete();
    }, { signal: sig });
    dd.addEventListener('imp-close', () => {
      delReqSeq += 1;
      const target = delReturnFocus;
      delReturnFocus = null;
      restoreFocus(target);
    }, { signal: sig });

    // --- Shared row actions menu ---
    const menu = doc.createElement('imp-menu') as ImpMenu;
    menu.className = 'swarm-channel-menu swarm-channel-ui';
    menu.dataset['part'] = 'channel-row-menu';
    menu.placement = 'bottom-end';
    menu.trigger = 'manual';
    menu.addEventListener('imp-close', () => { menu.anchor = null; }, { signal: sig });

    portal.append(fd, dd, menu);

    formDlg = fd;
    formErr = fe;
    formErrText = feText;
    nameField = nf;
    nameInput = ni;
    descField = df;
    descInput = di;
    submitBtn = sb;
    submitLabel = sbLabel;
    cancelBtn = cb;
    delDlg = dd;
    delImpact = dImp;
    delImpactText = dImpText;
    delErr = dErr;
    delErrText = dErrText;
    delConfirmBtn = dConfirm;
    delCancelBtn = dCancel;
    rowMenu = menu;
  };

  const openForm = (mode: 'create' | 'edit', channel: ChatChannelItem | null, trigger?: HTMLElement | null): void => {
    if (sig.aborted) return;
    if (mode === 'edit' && (!channel || !isEditableUserChannel(channel))) return;
    ensureMounted();
    if (!formDlg || !nameField || !nameInput || !descField || !descInput || !submitBtn || !submitLabel) return;
    if (rowMenu?.open) rowMenu.hide();
    formMode = mode;
    editTarget = mode === 'edit' ? channel : null;
    formReturnFocus = trigger ?? (doc.activeElement instanceof HTMLElement ? doc.activeElement : null);
    nameField.error = '';
    descField.error = '';
    setFormError('');
    setFormBusy(false);
    if (mode === 'create') {
      formDlg.title = 'New channel';
      formDlg.description = 'Create a channel for a focused conversation.';
      nameInput.value = '';
      descInput.value = '';
      submitLabel.textContent = 'Create channel';
    } else {
      const ch = channel!;
      formDlg.title = `Edit > ${ch.label}`;
      formDlg.description = isRenameLocked()
        ? `Renaming is ${UNAVAILABLE_OFFLINE.toLowerCase()}; topic edits queue for sync.`
        : 'Renaming moves existing messages, tasks, and subscriptions automatically.';
      nameInput.value = ch.id;
      descInput.value = ch.description;
      submitLabel.textContent = 'Save changes';
    }
    formDlg.show();
    queueMicrotask(() => {
      if (!sig.aborted && formDlg?.open && nameInput) focusInput(nameInput);
    });
  };

  const openDelete = (channel: ChatChannelItem, trigger?: HTMLElement | null): void => {
    if (sig.aborted || !isEditableUserChannel(channel)) return;
    if (deps.isOffline?.()) {
      showToast({ message: UNAVAILABLE_OFFLINE, tone: 'warn', durationMs: 2_500, document: doc });
      return;
    }
    ensureMounted();
    if (!delDlg || !delCancelBtn) return;
    if (rowMenu?.open) rowMenu.hide();
    delTarget = channel;
    delReturnFocus = trigger ?? (doc.activeElement instanceof HTMLElement ? doc.activeElement : null);
    setDelError('');
    setDelBusy(false);
    delDlg.title = `Delete > ${channel.label}?`;
    delDlg.description = 'The channel will be removed for everyone.';
    const localCounts = deps.getLocalCounts(channel.id);
    applyDeleteImpact(localCounts);
    delDlg.show();
    queueMicrotask(() => {
      if (!sig.aborted && delDlg?.open && delCancelBtn) delCancelBtn.focus({ preventScroll: true });
    });
    const reqId = ++delReqSeq;
    void deps.api.getChannel(channel.id, sig).then((res) => {
      if (sig.aborted || reqId !== delReqSeq || !delDlg?.open || !res.ok) return;
      applyDeleteImpact({
        messageCount: res.data.message_count ?? localCounts.messageCount,
        taskCount: res.data.task_count ?? localCounts.taskCount,
        subscriptionCount: res.data.subscription_count ?? localCounts.subscriptionCount,
      });
    });
  };

  const closeMenu = (): void => {
    if (rowMenu?.open) rowMenu.hide();
  };

  const closeAll = (): void => {
    clearFormBusyTimer();
    clearDelBusyTimer();
    delReqSeq += 1;
    formReturnFocus = null;
    delReturnFocus = null;
    closeMenu();
    if (formDlg?.open) formDlg.open = false;
    if (delDlg?.open) delDlg.open = false;
  };

  sig.addEventListener('abort', () => {
    closeAll();
    formDlg?.remove();
    delDlg?.remove();
    rowMenu?.remove();
    formDlg = null;
    delDlg = null;
    rowMenu = null;
    mounted = false;
  }, { once: true });

  return {
    openCreate: (trigger) => openForm('create', null, trigger),
    openEdit: (channel, trigger) => openForm('edit', channel, trigger),
    openDelete,
    openRowMenu: (anchor, channel) => {
      if (sig.aborted) return;
      ensureMounted();
      if (!rowMenu) return;
      if (rowMenu.open && rowMenu.anchor === anchor) {
        rowMenu.hide();
        return;
      }
      const muted = Boolean(deps.isMuted?.(channel.id));
      const items = buildChannelRowMenuItems(channel, {
        unread: deps.getUnread?.(channel.id) ?? 0,
        muted,
        offline: Boolean(deps.isOffline?.()),
        ...(deps.onMarkRead ? { onMarkRead: () => deps.onMarkRead?.(channel) } : {}),
        ...(deps.onSetMuted ? { onToggleMute: () => deps.onSetMuted?.(channel, !muted) } : {}),
        onCopyLink: () => {
          if (deps.onCopyLink) { deps.onCopyLink(channel); return; }
          void copyText(buildChannelLink(channel.id, doc.defaultView?.location?.href)).then((ok) => {
            if (sig.aborted) return;
            showToast({
              message: ok ? `Copied link to > ${channel.label}` : 'Could not copy channel link',
              tone: ok ? 'neutral' : 'warn',
              durationMs: 2_500,
              document: doc,
            });
          });
        },
        onEdit: () => openForm('edit', channel, anchor),
        onDelete: () => openDelete(channel, anchor),
      });
      if (items.length === 0) return;
      rowMenu.setAttribute('aria-label', `Channel options for > ${channel.label}`);
      rowMenu.items = items;
      rowMenu.show(anchor);
    },
    syncOffline: () => {
      if (formDlg?.open) setFormControlsDisabled(formBusyShown);
      if (delDlg?.open && delConfirmBtn) {
        const off = Boolean(deps.isOffline?.());
        delConfirmBtn.disabled = off;
        delConfirmBtn.title = off ? UNAVAILABLE_OFFLINE : '';
      }
    },
    closeMenu,
    closeAll,
  };
}

/** Dependencies for `bindFeedChannels`. */

// --- Option B Direct-Store (/api/v1/* + agent_command) lazy adapter ---
import {
  type StoreRawEdge,
  type StoreRawNode,
  type SwarmDirectStoreConfig,
  type SwarmResolvedDirectStore,
  DS_ENC,
  SWARM_BRIEF_ACTIONS_PATH,
  SWARM_NODES_PREFIX,
  SWARM_REPLY_PATH,
  TERMINAL_BINDING_PHASE_TAGS,
  TERMINAL_TASK_TAGS,
  V1_MAX_BODY_BYTES,
  buildBriefPayload,
  buildModelCatalog,
  collectActiveSnoozes,
  deriveSwarmCompositeMeta,
  dispatchSwarmDirectCommand,
  dsIsRec,
  dsNumOf,
  dsStrArr,
  dsStrOf,
  jsonResp,
  opMetaFor,
  probeSwarmDirectOp,
  resolveSwarmDirectStore,
  respondWithCompositeEtag,
  sha256HexCanonicalJson,
  v1Post,
  v1QueryIncomingTree,
  v1QueryNodes,
  v1ReadEdges,
  v1ReadNode,
  v1TableQuery,
} from './swarm_aux.js';
export {
  type SwarmDirectStoreConfig,
  type SwarmResolvedDirectStore,
  dispatchSwarmDirectCommand,
  probeSwarmDirectOp,
  resolveSwarmDirectStore,
  sha256HexCanonicalJson,
};

function nodeCreatedTs(n: StoreRawNode): number {
  return dsNumOf(n.body['created_at'], n.updated_at);
}

function nodeChannelOf(n: StoreRawNode): string {
  const b = dsStrOf(n.body['channel']).trim();
  if (b) return b;
  for (const t of n.tags) if (t.startsWith('channel:') && t.length > 8) return t.slice(8);
  return 'main';
}

function mapRawNodeToWire(n: StoreRawNode): Record<string, unknown> {
  return {
    id: n.id,
    owner: n.owner,
    tags: n.tags,
    body: n.body,
    version: n.version,
    updated_at: n.updated_at,
    created_at: nodeCreatedTs(n),
  };
}

function extractWaitingOnFromNode(n: StoreRawNode): Record<string, unknown>[] {
  if (Array.isArray(n.body['waiting_on'])) return n.body['waiting_on'].filter(dsIsRec);
  const out: Record<string, unknown>[] = [];
  for (const t of n.tags) {
    if (!t.startsWith('waiting:')) continue;
    const rawTarget = t.slice('waiting:'.length);
    const col = rawTarget.indexOf(':');
    const kind = col > 0 ? rawTarget.slice(0, col) : 'human';
    const id = col > 0 ? rawTarget.slice(col + 1) : rawTarget;
    out.push({ kind, id, wait_target: rawTarget });
  }
  return out;
}

function mapUserChannelRecord(n: StoreRawNode): Record<string, unknown> | null {
  if (!n.id.startsWith('channel:') || !n.tags.includes('user_channel')) return null;
  const id = n.id.slice('channel:'.length);
  return {
    id,
    label: dsStrOf(n.body['label'], dsStrOf(n.body['name'], id)),
    description: dsStrOf(n.body['description']),
    source: 'user',
    editable: true,
    version: n.version,
    created_at: nodeCreatedTs(n),
    updated_at: dsNumOf(n.body['updated_at'], n.updated_at),
    ...(typeof n.body['created_by'] === 'string' ? { created_by: n.body['created_by'] } : {}),
  };
}

function mapPluginChannelRecord(n: StoreRawNode): Record<string, unknown> | null {
  if (!n.id.startsWith('channel:') || !n.tags.includes('plugin_channel')) return null;
  const id = n.id.slice('channel:'.length);
  return {
    id,
    label: dsStrOf(n.body['label'], id),
    description: dsStrOf(n.body['description']),
    source: 'plugin',
    editable: false,
    version: n.version,
  };
}

function mapActorToAgentRecord(n: StoreRawNode): Record<string, unknown> {
  const b = n.body;
  const id = dsStrOf(b['id'], n.id.replace(/^actor:|^agent:/, ''));
  const roleTag = n.tags.find((t) => t.startsWith('role:'))?.slice(5);
  const typeTag = n.tags.find((t) => t.startsWith('type:'))?.slice(5);
  return {
    id,
    name: dsStrOf(b['name'], id),
    role: dsStrOf(b['role'], roleTag ?? 'worker'),
    agent_type: dsStrOf(b['agent_type'], typeTag ?? dsStrOf(b['kind'], 'codex')),
    model: dsStrOf(b['model']),
    status: dsStrOf(b['status'], n.tags.includes('status:stopped') ? 'stopped' : 'idle'),
    tags: n.tags,
    version: n.version,
    updated_at: n.updated_at,
    ...(dsIsRec(b['spec']) ? { spec: b['spec'] } : {}),
  };
}

function dedupeRawEdges(allEdges: readonly StoreRawEdge[]): StoreRawEdge[] {
  const out: StoreRawEdge[] = [];
  const seen = new Set<string>();
  for (const e of allEdges) {
    const k = `${e.src}\0${e.dst}\0${e.kind}`;
    if (seen.has(k)) continue;
    seen.add(k);
    out.push(e);
  }
  return out;
}

function buildThreadFeedPayload(
  rootNode: StoreRawNode,
  replyNodes: readonly StoreRawNode[],
  allEdges: readonly StoreRawEdge[],
  hasMore: boolean,
  nextBeforeTs?: number,
  nextBeforeId?: string,
): Record<string, unknown> {
  const rid = rootNode.id;
  let headTs = nodeCreatedTs(rootNode);
  const replies = replyNodes.map((n) => {
    const ts = nodeCreatedTs(n);
    if (ts > headTs) headTs = ts;
    const w = mapRawNodeToWire(n);
    const b = n.body;
    const hasAnchor = ['thread_id', 'threadId', 'reply_to', 'replyTo', 'parent_id', 'parentId']
      .some((k) => dsStrOf(b[k]).trim().length > 0);
    if (!hasAnchor) w['body'] = { ...b, thread_id: rid };
    return w;
  });
  const nextCursor = hasMore && nextBeforeTs !== undefined && nextBeforeId
    ? { before_ts: nextBeforeTs, before_id: nextBeforeId }
    : null;
  return {
    ok: true,
    thread_root_id: rid,
    channel: nodeChannelOf(rootNode),
    root: mapRawNodeToWire(rootNode),
    replies,
    edges: dedupeRawEdges(allEdges),
    child_branches: [],
    thread_origins: [],
    has_more: Boolean(nextCursor),
    next_cursor: nextCursor,
    head_ts: headTs,
  };
}

function buildChannelFeedPayload(
  channel: string,
  limit: number,
  beforeTs: number | undefined,
  beforeId: string | undefined,
  msgNodes: readonly StoreRawNode[],
  allEdges: readonly StoreRawEdge[],
  incomingSummaries: Readonly<Record<string, Record<string, unknown>>>,
  exhausted: boolean,
  nextBeforeTs: number | undefined,
  nextBeforeId: string | undefined,
  markerRows: readonly Record<string, unknown>[],
  wakeNodes: readonly StoreRawNode[],
  principal: string,
  isHead: boolean,
): Record<string, unknown> {
  const readMarkers: Record<string, number> = {};
  for (const r of markerRows) {
    const p = dsStrOf(r['principal']).trim();
    const sk = dsStrOf(r['scope_key']).trim();
    const seq = r['last_read_seq'];
    if ((!p || p === principal) && sk && typeof seq === 'number' && Number.isSafeInteger(seq) && seq >= 0) {
      readMarkers[sk] = Math.max(readMarkers[sk] ?? 0, seq);
    }
  }
  const byId = new Map<string, StoreRawNode>();
  for (const n of msgNodes) byId.set(n.id, n);
  const uniqEdges = dedupeRawEdges(allEdges);
  const replyEdges = new Map<string, string>();
  for (const e of uniqEdges) if (e.kind === 'replies_to') replyEdges.set(e.src, e.dst.replace(/^node:/, ''));
  const rootOf = (n: StoreRawNode): string => {
    const bThread = dsStrOf(n.body['thread_id']).trim();
    if (bThread && bThread !== n.id) return bThread;
    let cur = n.id;
    const seen = new Set<string>([cur]);
    for (let i = 0; i < 8; i++) {
      const parent = replyEdges.get(cur) ?? dsStrOf(byId.get(cur)?.body['reply_to']).trim();
      if (!parent || seen.has(parent)) break;
      seen.add(parent);
      cur = parent;
    }
    return cur === n.id ? '' : cur;
  };
  const replySummaries: Record<string, Record<string, unknown>> = {};
  for (const [id, inc] of Object.entries(incomingSummaries)) {
    const cnt = dsNumOf(inc['count'], 0);
    if (cnt <= 0) continue;
    const lastTs = typeof inc['last_created_at'] === 'number' && Number.isFinite(inc['last_created_at']) ? inc['last_created_at'] : null;
    const lastId = dsStrOf(inc['last_id']).trim();
    const owners = dsStrArr(inc['owners']).slice(0, 3);
    replySummaries[id] = {
      count: Math.trunc(cnt),
      ...(lastTs !== null ? { last_reply_at: lastTs, latest_at: lastTs } : {}),
      ...(lastId ? { last_reply_id: lastId } : {}),
      authors: owners,
    };
  }
  let headTs = 0;
  const roots: StoreRawNode[] = [];
  for (const n of msgNodes) {
    const ts = nodeCreatedTs(n);
    if (ts > headTs) headTs = ts;
    const rid = rootOf(n);
    if (rid) {
      if (!incomingSummaries[rid]) {
        const s = (replySummaries[rid] ?? (replySummaries[rid] = { count: 0, latest_at: 0, replies: [] })) as {
          count: number; latest_at: number; last_reply_at?: number; replies: Array<{ id: string; seq: number; author: string }>;
        };
        s.count += 1;
        if (ts > s.latest_at) { s.latest_at = ts; s.last_reply_at = ts; }
        const rawSeq = n.body['seq'];
        if (typeof rawSeq === 'number' && Number.isSafeInteger(rawSeq) && rawSeq >= 0) {
          s.replies.push({ id: n.id, seq: rawSeq, author: dsStrOf(n.body['author'], n.owner) });
        }
      }
    } else if (nodeChannelOf(n) === channel) {
      roots.push(n);
    }
  }
  const beforePred = (n: StoreRawNode): boolean => {
    if (beforeTs === undefined) return true;
    const ts = nodeCreatedTs(n);
    return ts < beforeTs || (ts === beforeTs && (!beforeId || n.id < beforeId));
  };
  const filtered = roots.filter(beforePred).sort((a, b) => nodeCreatedTs(b) - nodeCreatedTs(a) || (b.id < a.id ? -1 : 1));
  const page = filtered.slice(0, limit);
  const last = page[page.length - 1];
  const more = filtered.length > limit || !exhausted;
  const srvCur = nextBeforeTs !== undefined && nextBeforeId ? { before_ts: nextBeforeTs, before_id: nextBeforeId } : null;
  const lastCur = last ? { before_ts: nodeCreatedTs(last), before_id: last.id } : null;
  const nextCursor = more ? (filtered.length <= limit ? (srvCur ?? lastCur) : (lastCur ?? srvCur)) : null;
  const postIds = new Set(page.map((p) => p.id));
  return {
    ok: true,
    channel,
    posts: page.map(mapRawNodeToWire),
    edges: uniqEdges.filter((e) => postIds.has(e.src) || postIds.has(e.dst.replace(/^node:/, ''))),
    reply_summaries: replySummaries,
    has_more: Boolean(nextCursor),
    next_cursor: nextCursor,
    head_ts: headTs,
    ...(isHead ? { read_markers: readMarkers, queued_wakes: wakeNodes.map(mapRawNodeToWire) } : {}),
  };
}

function readScopeScopeKeyForTarget(path: string, targetId: string): string {
  if (path.startsWith('/api/channels/')) return !targetId || targetId === 'main' ? 'main' : `channel:${targetId}`;
  return `thread:${targetId}`;
}

async function putMonotonicReadMarker(
  client: Pick<ImpClient, 'fetch'> & { readonly baseUrl?: string },
  ds: SwarmResolvedDirectStore,
  principal: string,
  scopeKey: string,
  incomingSeq: number,
  clientOpId: string,
  sig?: AbortSignal,
): Promise<{ readonly resp: Response; readonly data: Record<string, unknown> }> {
  const pk = `rm:${DS_ENC.encode(principal).byteLength}:${principal}:${scopeKey}`;
  const clamped = Math.max(0, Math.trunc(incomingSeq));
  const tbl = await v1TableQuery(client, ds, 'ui_read_markers', sig, 200);
  if (!tbl.resp.ok) return { resp: tbl.resp, data: tbl.data };
  let existingSeq = 0;
  let existingVer: number | undefined;
  for (let i = 0; i < tbl.rows.length; i++) {
    const r = tbl.rows[i]!;
    if (dsStrOf(r['id']) === pk || (dsStrOf(r['principal']) === principal && dsStrOf(r['scope_key']) === scopeKey)) {
      const s = r['last_read_seq'];
      if (typeof s === 'number' && Number.isSafeInteger(s) && s > existingSeq) existingSeq = s;
      existingVer = tbl.rowVersions[i];
      break;
    }
  }
  const nextSeq = Math.max(existingSeq, clamped);
  const preconditions = existingVer !== undefined
    ? [{ TableVersion: { table: 'ui_read_markers', pk: { Text: pk }, expected: existingVer } }]
    : [];
  return v1Post(client, ds, 'commit', {
    preconditions,
    ops: [{
      TablePut: {
        table: 'ui_read_markers',
        pk: { Text: pk },
        values: {
          id: { Text: pk },
          principal: { Text: principal },
          scope_key: { Text: scopeKey },
          last_read_seq: { Int: nextSeq },
        },
        silent: true,
      },
    }],
    client_op_id: clientOpId,
  }, sig);
}

export async function swarmDirectFetch(
  client: Pick<ImpClient, 'fetch'> & { readonly baseUrl?: string; readonly directStore?: boolean | SwarmDirectStoreConfig; readonly mode?: unknown },
  url: string,
  init?: RequestInit,
  fx?: (u: string, i?: RequestInit) => Promise<Response>,
): Promise<Response | null> {
  const ds = await resolveSwarmDirectStore(client, undefined, fx);
  if (!ds) return null;
  const sig = init?.signal ?? new AbortController().signal;
  const method = (init?.method ?? 'GET').toUpperCase();
  const parsedUrl = new URL(url, 'http://localhost');
  const path = parsedUrl.pathname;
  const principal = ds.principal?.includes(':') ? ds.principal : `human:${ds.principal || 'owner'}`;

  let body: Record<string, unknown> = {};
  if (typeof init?.body === 'string' && init.body.trim()) {
    try {
      const p: unknown = JSON.parse(init.body);
      if (dsIsRec(p)) body = p;
    } catch { /* ignore */ }
  }

  if (method === 'GET' || method === 'HEAD') {
    const inm = init?.headers ? new Headers(init.headers).get('if-none-match') : null;
    if (path === '/api/channels') {
      const [uRes, pRes] = await Promise.all([
        v1QueryNodes(client, ds, ['user_channel'], sig, 200, fx),
        v1QueryNodes(client, ds, ['plugin_channel'], sig, 200, fx),
      ]);
      for (const r of [uRes, pRes]) if (!r.resp.ok) return jsonResp(r.resp.status, r.data);
      const channels: Record<string, unknown>[] = [{ id: 'main', label: 'main', description: '', source: 'builtin', editable: false }];
      for (const n of uRes.nodes) { const c = mapUserChannelRecord(n); if (c) channels.push(c); }
      for (const n of pRes.nodes) { const c = mapPluginChannelRecord(n); if (c) channels.push(c); }
      return jsonResp(200, { ok: true, channels });
    }
    if (path.startsWith('/api/channels/')) {
      const cid = decodeURIComponent(path.slice('/api/channels/'.length).split('/')[0] ?? '');
      const rd = await v1ReadNode(client, ds, `channel:${cid}`, sig, fx);
      if (!rd.resp.ok) return jsonResp(rd.resp.status, rd.data);
      const c = rd.node ? (mapUserChannelRecord(rd.node) ?? mapPluginChannelRecord(rd.node)) : null;
      if (!c) return jsonResp(404, { error: `Channel '${cid}' not found` });
      return jsonResp(200, { ok: true, channel: c });
    }
    if (path === '/api/feed') {
      const limit = Math.max(1, Math.min(200, Math.trunc(Number(parsedUrl.searchParams.get('limit') ?? '75') || 75)));
      const beforeTsRaw = parsedUrl.searchParams.get('before_ts');
      const beforeTsNum = beforeTsRaw !== null && beforeTsRaw.trim() !== '' ? Number(beforeTsRaw) : Number.NaN;
      const hasCursor = Number.isFinite(beforeTsNum);
      const beforeTs = hasCursor ? Math.trunc(beforeTsNum) : undefined;
      const beforeId = hasCursor ? (parsedUrl.searchParams.get('before_id')?.trim() || undefined) : undefined;
      const threadRootId = parsedUrl.searchParams.get('thread_root_id')?.trim() ?? '';
      if (threadRootId) {
        const startRes = await v1ReadNode(client, ds, threadRootId, sig, fx, null);
        if (!startRes.resp.ok) return jsonResp(startRes.resp.status, startRes.data);
        if (!startRes.node) return jsonResp(404, { ok: false, error: 'Thread root not found' });
        let rootNode = startRes.node;
        const walkResps: Response[][] = [[startRes.resp]];
        const seen = new Set<string>([rootNode.id]);
        for (let hop = 0; hop < 8 && !rootNode.tags.includes('branch'); hop++) {
          const edRes = await v1ReadEdges(client, ds, rootNode.id, 'replies_to', sig, fx);
          if (!edRes.resp.ok) return jsonResp(edRes.resp.status, edRes.data);
          walkResps.push([edRes.resp]);
          const parentId = edRes.edges[0]?.dst.replace(/^node:/, '').trim()
            || dsStrOf(rootNode.body['reply_to']).trim()
            || dsStrOf(rootNode.body['thread_id']).trim();
          if (!parentId || seen.has(parentId)) break;
          seen.add(parentId);
          const pRes = await v1ReadNode(client, ds, parentId, sig, fx, null);
          if (!pRes.resp.ok) return jsonResp(pRes.resp.status, pRes.data);
          walkResps.push([pRes.resp]);
          if (!pRes.node) break;
          rootNode = pRes.node;
        }
        const treeRes = await v1QueryIncomingTree(client, ds, {
          root_id: rootNode.id,
          edge_kinds: ['replies_to'],
          exclusion: { exclude_tags: ['superseded'] },
          limit,
          ...(beforeTs !== undefined ? { before_ts: beforeTs } : {}),
          ...(beforeId ? { before_id: beforeId } : {}),
        }, sig, fx, null);
        if (!treeRes.resp.ok) return jsonResp(treeRes.resp.status, treeRes.data);
        const meta = await deriveSwarmCompositeMeta('feed:thread', {
          root: rootNode.id, req: threadRootId, limit,
          ...(beforeTs !== undefined ? { before_ts: beforeTs } : {}),
          ...(beforeId ? { before_id: beforeId } : {}),
        }, ds.storeId, [...walkResps, [treeRes.resp]]);
        return respondWithCompositeEtag(inm, meta, () =>
          buildThreadFeedPayload(rootNode, treeRes.nodes, treeRes.edges, treeRes.hasMore, treeRes.nextBeforeTs, treeRes.nextBeforeId));
      }
      const channel = normalizeChannelParam(parsedUrl.searchParams.get('channel')) || 'main';
      const sourceView = parsedUrl.searchParams.get('source_view')?.trim() || '';
      const chGroups: Response[][] = [];
      let otherChannels: string[] = [];
      if (channel === 'main') {
        const [uCh, pCh] = await Promise.all([
          v1QueryNodes(client, ds, ['user_channel'], sig, 200, fx, { maxPages: 1 }),
          v1QueryNodes(client, ds, ['plugin_channel'], sig, 200, fx, { maxPages: 1 }),
        ]);
        for (const r of [uCh, pCh]) if (!r.resp.ok) return jsonResp(r.resp.status, r.data);
        chGroups.push([...uCh.resps], [...pCh.resps]);
        const cids = new Set<string>();
        for (const n of uCh.nodes) { const c = mapUserChannelRecord(n); const id = dsStrOf(c?.['id']).trim(); if (id && id !== 'main') cids.add(`channel:${id}`); }
        for (const n of pCh.nodes) { const c = mapPluginChannelRecord(n); const id = dsStrOf(c?.['id']).trim(); if (id && id !== 'main') cids.add(`channel:${id}`); }
        otherChannels = [...cids].sort();
      }
      const excludeTags = ['superseded', 'ephemeral', 'deleted', ...otherChannels];
      const reqTags = channel === 'main'
        ? (sourceView ? [`view:${sourceView}`] : [])
        : [`channel:${channel}`, ...(sourceView ? [`view:${sourceView}`] : [])];
      const msgP = v1QueryNodes(client, ds, ['message', ...reqTags], sig, limit, fx, {
        maxPages: 1,
        exclusion: { exclude_tags: excludeTags },
        excludeOutEdgeKinds: ['replies_to', 'forked_from'],
        ...(beforeTs !== undefined ? { beforeTs } : {}),
        ...(beforeId ? { beforeId } : {}),
        incomingSummary: { edge_kinds: ['replies_to'], exclusion: { exclude_tags: ['superseded'] }, max_owners: 3, max_descendants: 200 },
      });
      const [mRes, rmRes, wRes] = !hasCursor
        ? await Promise.all([
          msgP,
          v1TableQuery(client, ds, 'ui_read_markers', sig, 200, fx),
          v1QueryNodes(client, ds, ['swarm_wake'], sig, 100, fx, { maxPages: 1 }),
        ])
        : [await msgP, null, null] as const;
      if (!mRes.resp.ok) return jsonResp(mRes.resp.status, mRes.data);
      if (wRes && !wRes.resp.ok) return jsonResp(wRes.resp.status, wRes.data);
      if (rmRes && (rmRes.resp.status === 401 || rmRes.resp.status === 403)) return jsonResp(rmRes.resp.status, rmRes.data);
      const groups: (readonly Response[])[] = [
        ...chGroups,
        mRes.resps,
        ...(rmRes ? [[rmRes.resp]] : []),
        ...(wRes ? [wRes.resps] : []),
      ];
      const meta = await deriveSwarmCompositeMeta('feed:channel', {
        channel, limit, principal: !hasCursor ? principal : '',
        ...(sourceView ? { source_view: sourceView } : {}),
        ...(beforeTs !== undefined ? { before_ts: beforeTs } : {}),
        ...(beforeId ? { before_id: beforeId } : {}),
      }, ds.storeId, groups);
      return respondWithCompositeEtag(inm, meta, () => buildChannelFeedPayload(
        channel, limit, beforeTs, beforeId, mRes.nodes, mRes.edges, mRes.summaries, mRes.exhausted,
        mRes.nextBeforeTs, mRes.nextBeforeId, rmRes?.rows ?? [], wRes?.nodes ?? [], principal, !hasCursor,
      ));
    }
    if (path.startsWith(SWARM_NODES_PREFIX) && path.endsWith('/body')) {
      const id = decodeURIComponent(path.slice(SWARM_NODES_PREFIX.length, -'/body'.length));
      const rd = await v1ReadNode(client, ds, id, sig, fx);
      if (!rd.resp.ok) return jsonResp(rd.resp.status, rd.data);
      if (!rd.node) return jsonResp(404, { error: `Node '${id}' not found` });
      return jsonResp(200, {
        ok: true,
        id: rd.node.id,
        body: rd.node.body,
        text: dsStrOf(rd.node.body['text'], dsStrOf(rd.node.body['body'])),
        version: rd.node.version,
        updated_at: rd.node.updated_at,
      });
    }
    if (path === '/api/waiting') {
      const [tRes, mRes] = await Promise.all([
        v1QueryNodes(client, ds, ['task'], sig, 200, fx, { maxPages: 2, exclusion: { exclude_tags: [...TERMINAL_TASK_TAGS] } }),
        v1QueryNodes(client, ds, ['message'], sig, 200, fx, { maxPages: 2, exclusion: { exclude_tags: ['superseded', 'deleted'] } }),
      ]);
      for (const r of [tRes, mRes]) if (!r.resp.ok) return jsonResp(r.resp.status, r.data);
      const items: Record<string, unknown>[] = [];
      for (const n of [...tRes.nodes, ...mRes.nodes]) {
        const waits = extractWaitingOnFromNode(n);
        if (waits.length > 0) items.push({ ...mapRawNodeToWire(n), waiting_on: waits });
      }
      return jsonResp(200, { ok: true, store_id: ds.storeId, items });
    }
    if (path === '/api/brief') {
      const [tRes, bRes, iRes, ovRes] = await Promise.all([
        v1QueryNodes(client, ds, ['task'], sig, 200, fx, { maxPages: 2, exclusion: { exclude_tags: [...TERMINAL_TASK_TAGS] } }),
        v1QueryNodes(client, ds, ['triage:pending'], sig, 200, fx, { maxPages: 2, exclusion: { exclude_tags: [...TERMINAL_BINDING_PHASE_TAGS] } }),
        v1QueryNodes(client, ds, ['inbox', 'status:pending'], sig, 200, fx, { maxPages: 2 }),
        v1ReadNode(client, ds, `state:${principal}:swarm.brief.default`, sig, fx),
      ]);
      for (const r of [tRes, bRes, iRes, ovRes]) if (!r.resp.ok) return jsonResp(r.resp.status, r.data);
      const now = Date.now();
      const snz = collectActiveSnoozes(ovRes.node, now, iRes.nodes);
      const meta = await deriveSwarmCompositeMeta('brief', { principal, snoozed: snz.ids }, ds.storeId, [tRes.resps, bRes.resps, iRes.resps, [ovRes.resp]]);
      const headSeq = Number(meta.headers['x-imp-store-seq'] ?? '0') || 0;
      const truncated = !tRes.exhausted || !bRes.exhausted || !iRes.exhausted;
      return respondWithCompositeEtag(inm, meta, () => buildBriefPayload(
        tRes.nodes, bRes.nodes, iRes.nodes, ovRes.node, now, snz.ids, snz.nextExpiryMs,
        extractWaitingOnFromNode, { storeId: ds.storeId, principal, headSeq, truncated },
      ));
    }
    if (path === '/api/agents') {
      const [aRes, rRes] = await Promise.all([
        v1QueryNodes(client, ds, ['actor'], sig, 200, fx),
        v1QueryNodes(client, ds, ['agent_runtime'], sig, 200, fx),
      ]);
      for (const r of [aRes, rRes]) if (!r.resp.ok) return jsonResp(r.resp.status, r.data);
      return jsonResp(200, {
        ok: true,
        agents: aRes.nodes.map(mapActorToAgentRecord),
        agent_types: rRes.nodes.map((n) => ({ id: dsStrOf(n.body['runtime_id'], n.id), label: dsStrOf(n.body['display_name'], n.id), ui_order: dsNumOf(n.body['ui_order'], 0) })),
      });
    }
    if (path.startsWith('/api/agents/')) {
      const id = decodeURIComponent(path.slice('/api/agents/'.length).split('/')[0] ?? '');
      let rd = await v1ReadNode(client, ds, id.includes(':') ? id : `agent:${id}`, sig, fx);
      if (!rd.resp.ok) return jsonResp(rd.resp.status, rd.data);
      if (!rd.node && !id.includes(':')) {
        rd = await v1ReadNode(client, ds, `actor:${id}`, sig, fx);
        if (!rd.resp.ok) return jsonResp(rd.resp.status, rd.data);
      }
      if (!rd.node) return jsonResp(404, { error: `Agent '${id}' not found` });
      return jsonResp(200, { ok: true, agent: mapActorToAgentRecord(rd.node) });
    }
    if (path === '/api/roles/pools') {
      const [pRes, sRes] = await Promise.all([
        v1QueryNodes(client, ds, ['role_pool'], sig, 200, fx),
        v1ReadNode(client, ds, 'state:human:owner:swarm.pool.stopped', sig, fx),
      ]);
      for (const r of [pRes, sRes]) if (!r.resp.ok) return jsonResp(r.resp.status, r.data);
      const meta = await deriveSwarmCompositeMeta('roles/pools', {}, ds.storeId, [pRes.resps, [sRes.resp]]);
      return respondWithCompositeEtag(inm, meta, () => ({
        ok: true,
        pools: pRes.nodes.map((n) => ({
          role: dsStrOf(n.body['role'], n.id),
          lifecycle: dsStrOf(n.body['lifecycle'], 'scoped'),
          ...n.body,
        })),
        stopped: sRes.node?.body ?? {},
      }));
    }
    if (path === '/api/models/catalog') {
      const [mRes, rRes] = await Promise.all([
        v1TableQuery(client, ds, 'models', sig, 1000, fx),
        v1QueryNodes(client, ds, ['agent_runtime'], sig, 200, fx),
      ]);
      if (!mRes.resp.ok && mRes.resp.status !== 400 && mRes.resp.status !== 404) {
        return jsonResp(mRes.resp.status, mRes.data);
      }
      if (!rRes.resp.ok) return jsonResp(rRes.resp.status, rRes.data);
      return jsonResp(200, { ok: true, models: buildModelCatalog(mRes.rows, rRes.nodes) });
    }
    if (path.startsWith('/api/ops/')) {
      const opId = decodeURIComponent(path.slice('/api/ops/'.length));
      const pRes = await probeSwarmDirectOp(client, ds, opId, sig, fx);
      return jsonResp(pRes.httpStatus ?? (pRes.status === 'unknown' ? 409 : pRes.status === 'missing' ? 404 : 200), pRes);
    }
    return jsonResp(404, { ok: false, code: 'E_DIRECT_STORE_UNSUPPORTED_ROUTE', error: `Unsupported Direct-Store GET ${path}` });
  }

  if (path === '/api/read' && method === 'POST') {
    const { resp, data } = await v1Post(client, ds, 'read', { op: 'read', read: body, max_body_bytes: V1_MAX_BODY_BYTES }, sig, fx);
    if (!resp.ok) return jsonResp(resp.status, data);
    return jsonResp(200, dsIsRec(data['result']) ? data['result'] : {});
  }

  const hdrOpId = init?.headers ? (new Headers(init.headers).get('idempotency-key') ?? '') : '';
  const randOpId = typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function'
    ? `op_${crypto.randomUUID()}`
    : `op_${Date.now()}_${Math.random().toString(36).slice(2, 10)}`;
  const clientOpId = dsStrOf(body['client_op_id'], hdrOpId).trim() || randOpId;
  const meta = await opMetaFor(clientOpId);

  if (path === '/api/channels' && method === 'POST') {
    const name = dsStrOf(body['name']).trim().toLowerCase().replace(/^#/, '');
    const description = dsStrOf(body['description']).trim();
    const nodeId = `channel:${name}`;
    const nodeBody = { name, label: name, description, source: 'user', created_by: principal, created_at: meta.tsMs, updated_at: meta.tsMs };
    const { resp, data } = await v1Post(client, ds, 'commit', {
      preconditions: [{ NodeVersion: { id: nodeId, expected: 0 } }],
      ops: [{ PutNode: { id: nodeId, tags: ['channel', 'user_channel', nodeId], body: nodeBody } }],
      client_op_id: clientOpId,
    }, sig);
    if (!resp.ok) return jsonResp(resp.status, data);
    const headSeq = dsNumOf(data['head_seq'], 0);
    return jsonResp(200, {
      ok: true,
      seq: headSeq,
      head_seq: headSeq,
      deduped: data['deduped'] === true,
      channel: { id: name, ...nodeBody, editable: true, version: 1 },
    });
  }

  if (path.startsWith('/api/channels/') && path.endsWith('/read') && method === 'POST') {
    const cid = decodeURIComponent(path.slice('/api/channels/'.length, -'/read'.length));
    const scopeKey = readScopeScopeKeyForTarget(path, cid);
    const seqVal = dsNumOf(body['seq'], dsNumOf(body['last_read_seq'], 0));
    const { resp, data } = await putMonotonicReadMarker(client, ds, principal, scopeKey, seqVal, clientOpId, sig);
    if (!resp.ok) return jsonResp(resp.status, data);
    const headSeq = dsNumOf(data['head_seq'], 0);
    return jsonResp(200, { ok: true, seq: headSeq, head_seq: headSeq });
  }

  if (path.startsWith('/api/channels/') && (method === 'PATCH' || method === 'DELETE')) {
    const cid = decodeURIComponent(path.slice('/api/channels/'.length));
    if (method === 'DELETE') {
      const { resp, data } = await dispatchSwarmDirectCommand(client, ds, 'channel.delete', 'one_way', { id: cid }, clientOpId, [], [], sig);
      if (!resp.ok) return jsonResp(resp.status, data);
      const headSeq = dsNumOf(data['head_seq'], 0);
      return jsonResp(200, { ok: true, id: cid, deleted: true, moved_messages: 0, moved_tasks: 0, removed_subscriptions: 0, seq: headSeq, head_seq: headSeq });
    }
    const nextName = dsStrOf(body['name']).trim().toLowerCase().replace(/^#/, '');
    if (nextName && nextName !== cid) {
      const { resp, data } = await dispatchSwarmDirectCommand(client, ds, 'channel.rename', 'two_way', { id: cid, ...body }, clientOpId, [], [], sig);
      if (!resp.ok) return jsonResp(resp.status, data);
      const headSeq = dsNumOf(data['head_seq'], 0);
      return jsonResp(200, { ok: true, seq: headSeq, head_seq: headSeq, previous_id: cid, renamed: true, changed: true, channel: { id: nextName, label: nextName, description: dsStrOf(body['description']), source: 'user', editable: true } });
    }
    const rd = await v1ReadNode(client, ds, `channel:${cid}`, sig);
    if (!rd.resp.ok) return jsonResp(rd.resp.status, rd.data);
    if (!rd.node) return jsonResp(404, { error: `Channel '${cid}' not found` });
    const expVer = typeof body['expected_version'] === 'number' ? body['expected_version'] : rd.node.version;
    const nextBody = { ...rd.node.body, description: dsStrOf(body['description'], dsStrOf(rd.node.body['description'])), updated_at: meta.tsMs };
    const { resp, data } = await v1Post(client, ds, 'commit', {
      preconditions: [{ NodeVersion: { id: rd.node.id, expected: expVer } }],
      ops: [{ PutNode: { id: rd.node.id, tags: rd.node.tags, body: nextBody } }],
      client_op_id: clientOpId,
    }, sig);
    if (!resp.ok) return jsonResp(resp.status, data);
    const headSeq = dsNumOf(data['head_seq'], 0);
    return jsonResp(200, { ok: true, seq: headSeq, head_seq: headSeq, previous_id: cid, renamed: false, changed: true, channel: mapUserChannelRecord({ ...rd.node, body: nextBody, version: rd.node.version + 1 }) });
  }

  if ((path === SWARM_REPLY_PATH || (path.startsWith(SWARM_NODES_PREFIX) && path.endsWith('/reply'))) && method === 'POST') {
    const nodeTarget = path.startsWith(SWARM_NODES_PREFIX) ? decodeURIComponent(path.slice(SWARM_NODES_PREFIX.length, -'/reply'.length)) : '';
    const replyTo = dsStrOf(body['node_id'], nodeTarget).trim();
    let threadId = dsStrOf(body['thread_id']).trim();
    if (!threadId && replyTo) {
      const parentRd = await v1ReadNode(client, ds, replyTo, sig);
      threadId = dsStrOf(parentRd.node?.body['thread_id']).trim() || replyTo;
    }
    const channel = dsStrOf(body['channel'], 'main').trim() || 'main';
    const text = dsStrOf(body['body'], dsStrOf(body['text']));
    const tags = ['message', ...(channel !== 'main' ? [`channel:${channel}`] : [])];
    const msgBody = {
      text,
      body: text,
      author: principal,
      channel,
      ...(threadId ? { thread_id: threadId } : {}),
      ...(replyTo ? { reply_to: replyTo } : {}),
      ...(Array.isArray(body['attachments']) ? { attachments: body['attachments'] } : {}),
      ...(Array.isArray(body['mentions']) ? { mentions: body['mentions'] } : {}),
      created_at: meta.tsMs,
    };
    const ops: Record<string, unknown>[] = [{ PutNode: { id: meta.msgId, tags, body: msgBody } }];
    if (replyTo) ops.push({ PutEdge: { src: meta.msgId, dst: `node:${replyTo}`, kind: 'replies_to' } });
    const { resp, data } = await v1Post(client, ds, 'commit', {
      preconditions: [{ NodeVersion: { id: meta.msgId, expected: 0 } }],
      ops,
      client_op_id: clientOpId,
    }, sig);
    if (!resp.ok) return jsonResp(resp.status, data);
    const headSeq = dsNumOf(data['head_seq'], 0);
    return jsonResp(200, { ok: true, id: meta.msgId, seq: headSeq, head_seq: headSeq, deduped: data['deduped'] === true });
  }

  if (path.startsWith(SWARM_NODES_PREFIX) && path.endsWith('/read') && method === 'POST') {
    const nid = decodeURIComponent(path.slice(SWARM_NODES_PREFIX.length, -'/read'.length));
    const scopeKey = readScopeScopeKeyForTarget(path, nid);
    const seqVal = dsNumOf(body['seq'], dsNumOf(body['last_read_seq'], 0));
    const { resp, data } = await putMonotonicReadMarker(client, ds, principal, scopeKey, seqVal, clientOpId, sig);
    if (!resp.ok) return jsonResp(resp.status, data);
    const headSeq = dsNumOf(data['head_seq'], 0);
    return jsonResp(200, { ok: true, seq: headSeq, head_seq: headSeq });
  }

  if (path.startsWith(SWARM_NODES_PREFIX) && path.endsWith('/waiting') && method === 'POST') {
    const nid = decodeURIComponent(path.slice(SWARM_NODES_PREFIX.length, -'/waiting'.length));
    const rd = await v1ReadNode(client, ds, nid, sig, fx);
    if (!rd.resp.ok) return jsonResp(rd.resp.status, rd.data);
    if (!rd.node) return jsonResp(404, { error: `Node '${nid}' not found` });
    const removeSet = new Set(dsStrArr(body['remove']).map((s) => s.trim().replace(/^waiting:/, '')).filter(Boolean));
    const removedWaitTags = rd.node.tags.filter((t) => t.startsWith('waiting:') && removeSet.has(t.slice('waiting:'.length)));
    const remainingWaitTags = rd.node.tags.filter((t) => t.startsWith('waiting:') && !removeSet.has(t.slice('waiting:'.length)));
    const remainingHasHuman = remainingWaitTags.some(
      (t) => t.startsWith('waiting:human:') || t === 'waiting:role:human' || t === 'waiting:role:owner' || t === 'waiting:role:admin',
    );
    const remainingEmpty = remainingWaitTags.length === 0;
    const removedAttnTags = removedWaitTags.length > 0 && !remainingHasHuman
      ? rd.node.tags.filter((t) => t.startsWith('attention:') && (remainingEmpty || t !== 'attention:stalled'))
      : [];
    const tagsToRemove = [...removedWaitTags, ...removedAttnTags];
    const prevWaits = extractWaitingOnFromNode(rd.node);
    const nextWaits = prevWaits.filter((w) => !removeSet.has(dsStrOf(w['wait_target'])));
    const hasBodyWaits = Array.isArray(rd.node.body['waiting_on']) && nextWaits.length !== prevWaits.length;
    if (tagsToRemove.length === 0 && !hasBodyWaits) {
      return jsonResp(200, { ok: true, version: rd.node.version, changed: false, waiting_on: nextWaits });
    }
    const ops: Record<string, unknown>[] = [];
    if (tagsToRemove.length > 0) {
      ops.push({ RemoveTags: { id: rd.node.id, tags: tagsToRemove, actor: principal } });
    }
    if (hasBodyWaits) {
      ops.push({ PatchNode: { id: rd.node.id, patch: { waiting_on: nextWaits, updated_at: meta.tsMs }, actor: principal } });
    }
    const reason = dsStrOf(body['reason']).trim() || 'cleared';
    const requester = rd.node.owner && rd.node.owner !== 'store' ? rd.node.owner : '';
    for (const tag of removedWaitTags) {
      const target = tag.slice('waiting:'.length);
      const col = target.indexOf(':');
      const targetKind = col > 0 ? target.slice(0, col) : 'unknown';
      if (targetKind === 'human' || targetKind === 'agent' || targetKind === 'role') {
        ops.push({ DeleteEdge: { actor: principal, src: rd.node.id, dst: target, kind: 'awaits' } });
      }
      ops.push({
        EmitEvent: {
          kind: 'wait.resolved',
          actor: principal,
          target: rd.node.id,
          payload: {
            node_id: rd.node.id,
            tag,
            wait_target: target,
            target_kind: targetKind,
            resolved_by: principal,
            reason,
            ...(requester ? { requester } : {}),
          },
        },
      });
    }
    const { resp, data } = await v1Post(client, ds, 'commit', {
      preconditions: [{ NodeVersion: { id: rd.node.id, expected: rd.node.version } }],
      ops,
      client_op_id: clientOpId,
    }, sig, fx);
    if (!resp.ok) return jsonResp(resp.status, data);
    const nextVersion = rd.node.version + (tagsToRemove.length > 0 ? 1 : 0) + (hasBodyWaits ? 1 : 0);
    return jsonResp(200, { ok: true, version: nextVersion, changed: true, waiting_on: nextWaits });
  }

  if (path === SWARM_BRIEF_ACTIONS_PATH && method === 'POST') {
    const action = dsStrOf(body['action']).trim();
    const itemId = dsStrOf(body['item_id']).trim();
    if (action === 'dismiss' || action === 'undismiss' || action === 'snooze' || action === 'unsnooze') {
      const ovId = `state:${principal}:swarm.brief.default`;
      const rd = await v1ReadNode(client, ds, ovId, sig);
      if (!rd.resp.ok) return jsonResp(rd.resp.status, rd.data);
      const prevBody = rd.node?.body ?? { schema_version: 1, snoozed: {}, dismissed: {} };
      const snoozed = { ...(dsIsRec(prevBody['snoozed']) ? prevBody['snoozed'] : {}) };
      const dismissed = { ...(dsIsRec(prevBody['dismissed']) ? prevBody['dismissed'] : {}) };
      if (action === 'dismiss') dismissed[itemId] = { revision: dsStrOf(body['revision'], '1'), at_ms: meta.tsMs };
      if (action === 'undismiss') delete dismissed[itemId];
      if (action === 'snooze') snoozed[itemId] = { until_ms: dsNumOf(body['until_ms'], meta.tsMs + 86_400_000) };
      if (action === 'unsnooze') delete snoozed[itemId];
      const nextBody = { schema_version: 1, snoozed, dismissed };
      const { resp, data } = await v1Post(client, ds, 'commit', {
        preconditions: rd.node ? [{ NodeVersion: { id: ovId, expected: rd.node.version } }] : [{ NodeVersion: { id: ovId, expected: 0 } }],
        ops: [{ PutNode: { id: ovId, tags: ['state'], body: nextBody } }],
        client_op_id: clientOpId,
      }, sig);
      return resp.ok ? jsonResp(200, { ok: true, head_seq: dsNumOf(data['head_seq'], 0) }) : jsonResp(resp.status, data);
    }
    const door = action === 'approve' || action === 'reject' ? 'one_way' : 'two_way';
    const { resp, data } = await dispatchSwarmDirectCommand(client, ds, `brief.${action || 'action'}`, door, body, clientOpId, [], [], sig);
    return resp.ok ? jsonResp(200, { ok: true, head_seq: dsNumOf(data['head_seq'], 0) }) : jsonResp(resp.status, data);
  }

  if (path.startsWith('/api/tasks/') && method === 'PATCH') {
    const tid = decodeURIComponent(path.slice('/api/tasks/'.length).split('/')[0] ?? '');
    const rd = await v1ReadNode(client, ds, tid, sig);
    if (!rd.resp.ok) return jsonResp(rd.resp.status, rd.data);
    if (!rd.node) return jsonResp(404, { error: `Task '${tid}' not found` });
    const nextBody = { ...rd.node.body, ...body, updated_at_ms: meta.tsMs };
    const { resp, data } = await v1Post(client, ds, 'commit', {
      preconditions: [{ NodeVersion: { id: rd.node.id, expected: rd.node.version } }],
      ops: [{ PutNode: { id: rd.node.id, tags: rd.node.tags, body: nextBody } }],
      client_op_id: clientOpId,
    }, sig);
    return resp.ok ? jsonResp(200, { ok: true, head_seq: dsNumOf(data['head_seq'], 0) }) : jsonResp(resp.status, data);
  }

  if (method === 'POST') {
    const pathSegs = path.replace(/\/+$/, '').split('/').filter(Boolean);
    if (pathSegs.length === 4 && pathSegs[0] === 'api' && pathSegs[1] === 'inbox' && pathSegs[3] === 'respond') {
      const dcMod = await import('@imp/components/decision_card.js');
      const inboxId = dcMod.parseCanonicalDecisionRespondPath(path);
      if (!inboxId) return jsonResp(400, { ok: false, code: 'E_VALIDATION', error: 'Invalid decision inbox path' });
      const rd = await v1ReadNode(client, ds, inboxId, sig, fx, null);
      if (!rd.resp.ok) return jsonResp(rd.resp.status, rd.data);
      const built = dcMod.buildCanonicalDecisionRespondCommit(rd.node, body, principal, meta.tsMs);
      if (!built.ok) return jsonResp(built.status, { ok: false, code: built.code, error: built.error });
      if (!built.changed) return jsonResp(200, built.responseBody);
      const { resp, data } = await v1Post(client, ds, 'commit', {
        preconditions: built.preconditions,
        ops: built.ops,
        client_op_id: clientOpId,
      }, sig, fx);
      if (!resp.ok) return jsonResp(resp.status, data);
      const headSeq = dsNumOf(data['head_seq'], 0);
      return jsonResp(200, {
        ...built.responseBody,
        seq: headSeq,
        head_seq: headSeq,
        deduped: data['deduped'] === true,
      });
    }
  }

  if (path.startsWith('/api/agents') || path.startsWith('/api/roles/pools')) {
    const isPool = path.startsWith('/api/roles/pools');
    const rest = (isPool ? path.slice('/api/roles/pools'.length) : path.slice('/api/agents'.length)).replace(/^\/+/, '');
    const parts = rest ? rest.split('/').map((s) => decodeURIComponent(s)) : [];
    const target = parts[0] ?? '';
    const sub = parts[1] ?? '';
    const op = isPool
      ? (method === 'DELETE' ? 'role_pool.delete' : `role_pool.${sub || 'update'}`)
      : (method === 'POST' && !target ? 'agent.create' : method === 'DELETE' ? 'agent.delete' : method === 'PATCH' ? 'agent.update' : `agent.${sub || 'action'}`);
    const door: 'two_way' | 'one_way' = method === 'DELETE' ? 'one_way' : 'two_way';
    const cmdParams = { ...(target ? { [isPool ? 'role' : 'id']: target } : {}), ...body };
    const { resp, data } = await dispatchSwarmDirectCommand(client, ds, op, door, cmdParams, clientOpId, [], [], sig);
    if (!resp.ok) return jsonResp(resp.status, data);
    const headSeq = dsNumOf(data['head_seq'], 0);
    if (method === 'DELETE') return jsonResp(200, { ok: true, deleted: true, head_seq: headSeq });
    if (isPool && sub === 'model') {
      const m = dsStrOf(body['model']);
      return jsonResp(200, {
        ok: true,
        head_seq: headSeq,
        role: target,
        model: m,
        updated_role_model: true,
        pool: { role: target, lifecycle: 'scoped', effective_model: m, config_writable: true, model_editable: true },
      });
    }
    if (sub === 'stop' || sub === 'resume') {
      return jsonResp(200, {
        ok: true,
        head_seq: headSeq,
        principal: target,
        action: sub,
        paused: sub === 'stop',
        stopped: sub === 'stop',
      });
    }
    return jsonResp(200, { ok: true, head_seq: headSeq, agent: { id: target || dsStrOf(body['id']), ...cmdParams } });
  }

  return jsonResp(404, { ok: false, code: 'E_DIRECT_STORE_UNSUPPORTED_ROUTE', error: `Unsupported Direct-Store ${method} ${path}` });
}
