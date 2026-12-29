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

export {
  type SwarmDirectStoreConfig,
  type SwarmResolvedDirectStore,
  dispatchSwarmDirectCommand,
  probeSwarmDirectOp,
  resolveSwarmDirectStore,
  sha256HexCanonicalJson,
  swarmDirectFetch,
} from './swarm_direct.js';
