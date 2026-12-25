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
import type {ImpClient} from '@imp/core/host/client.js';
import {isEditableElement, isElementVisible} from '@imp/core/focus.js';
import {copyText} from '@imp/core/format.js';
import {LOADING_DELAY_MS} from '@imp/core/motion.js';
import type {JsonObject, QueryResult} from '@imp/core/mount.js';
import {type ReadonlySignal, batch, computed, effect} from '@imp/core/reactive.js';
import type {JsonValue, NodeRecord} from '@imp/core/state.js';
import type {WidgetContext} from '@imp/core/widgets.js';

import {type SwarmSharedBus, focusOmniboxInput, navigateSwarm, queryNodes, readRouteParam} from './bus.js';
import type {ChannelUnreadToggle} from './mentions.js';
import {
  CHANNEL_QUERY_TAGS,
  CHANNEL_TAG_PREFIX,
  type ChannelActivityMessage,
  type ChatChannelItem,
  MAIN_CHANNEL,
  PLUGIN_CHANNEL_PREFIX,
  type PluginChannelDescriptor,
  USER_CHANNEL_TAG,
  type UserChannelDescriptor,
  buildRoutedAboutIndex,
  buildVisibleChannels,
  createBusUnreadTracker,
  createChannelListController,
  filterMessagesForChannel,
  isValidUserChannelId,
  normalizeChannelParam,
  parseUserChannelNode,
  projectPluginChannels,
  projectUserChannels,
  resolveActiveChannel,
  resolveHiddenChannelFallback,
  resolveMessageChannel,
  resolveNodeChannel,
  resolveRenamedChannelTarget,
  resolveSendChannel,
} from './channels.js';
import {acquireChannelMuteStore, buildChannelLink} from './channel_mute.js';
export {buildChannelLink};
import type {GraphMessage, ReplySummary} from './graph.js';
import {
  UNAVAILABLE_OFFLINE,
  createChannelHttpRequester,
  getChannelPendingLabel,
  getSwarmOutboxState,
  isSwarmSyncOffline,
  isUnsentQueuedChannel,
  wrapChannelsApiWithOutbox,
} from './outbox.js';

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

function isObj(v: unknown): v is Record<string, unknown> {
  return Boolean(v) && typeof v === 'object' && !Array.isArray(v);
}

function asNum(v: unknown, fallback: number): number {
  return typeof v === 'number' && Number.isFinite(v) ? v : fallback;
}

function asStr(v: unknown): string {
  return typeof v === 'string' ? v.trim() : '';
}

function parseChannelRecord(raw: unknown): ChannelApiRecord | null {
  if (!isObj(raw)) return null;
  const id = normalizeChannelParam(asStr(raw['id']));
  if (!id) return null;
  const srcRaw = raw['source'];
  const source: ChannelApiRecord['source'] =
    srcRaw === 'builtin' || srcRaw === 'plugin' || srcRaw === 'user' ? srcRaw : 'user';
  const createdBy = asStr(raw['created_by']);
  const renamedFrom = asStr(raw['renamed_from']);
  const out: Record<string, unknown> = {
    id,
    label: asStr(raw['label']) || id,
    description: asStr(raw['description']),
    source,
    ...(typeof raw['editable'] === 'boolean' && { editable: raw['editable'] }),
    ...(createdBy && { created_by: createdBy }),
    ...(renamedFrom && { renamed_from: renamedFrom }),
  };
  for (const k of ['version', 'created_at', 'updated_at', 'renamed_at', 'message_count', 'task_count', 'subscription_count']) {
    if (Number.isFinite(raw[k])) out[k] = raw[k];
  }
  return out as unknown as ChannelApiRecord;
}

/** Creates the `ImpClient`-backed `/api/channels` client. */
export function createChannelsApiClient(opts?: {
  readonly client?: ImpClient;
  readonly fetchFn?: typeof fetch;
  readonly getStoreId?: () => string | null | undefined;
}): ChannelsApiClient {
  const chPath = (id: string): string => `/api/channels/${encodeURIComponent(id)}`;
  const req = createChannelHttpRequester(opts);
  const asCh = (r: ChannelsApiResult<Record<string, unknown>>): ChannelsApiResult<ChannelApiRecord> => {
    if (!r.ok) return r;
    const data = parseChannelRecord(r.data['channel']);
    return data
      ? { ...r, data }
      : { ok: false, status: r.status, error: 'Malformed channel response.' };
  };

  return {
    getChannel: async (id, signal) => asCh(await req('GET', chPath(id), undefined, signal)),
    createChannel: async (input, signal) => asCh(await req('POST', '/api/channels', {
      name: input.name,
      ...(input.description !== undefined && { description: input.description }),
      ...(input.client_op_id && { client_op_id: input.client_op_id }),
    }, signal)),
    async updateChannel(id, patch, signal) {
      const r = await req('PATCH', chPath(id), {
        ...(patch.name !== undefined && { name: patch.name }),
        ...(patch.description !== undefined && { description: patch.description }),
        ...(patch.expected_version !== undefined && { expected_version: patch.expected_version }),
        ...(patch.client_op_id && { client_op_id: patch.client_op_id }),
      }, signal);
      if (!r.ok) return r;
      const ch = asCh(r);
      if (!ch.ok) return ch;
      return {
        ...r,
        data: {
          channel: ch.data,
          previous_id: normalizeChannelParam(asStr(r.data['previous_id'])) || normalizeChannelParam(id),
          renamed: r.data['renamed'] === true,
          changed: r.data['changed'] === true,
          migrated_messages: asNum(r.data['migrated_messages'], 0),
          migrated_tasks: asNum(r.data['migrated_tasks'], 0),
          migrated_subscriptions: asNum(r.data['migrated_subscriptions'], 0),
        },
      };
    },
    async deleteChannel(id, signal) {
      const r = await req('DELETE', chPath(id), undefined, signal);
      if (!r.ok) return r;
      return {
        ok: true,
        status: r.status,
        data: {
          id: normalizeChannelParam(asStr(r.data['id'])) || normalizeChannelParam(id),
          deleted: r.data['deleted'] === true,
          moved_messages: asNum(r.data['moved_messages'], 0),
          moved_tasks: asNum(r.data['moved_tasks'], 0),
          removed_subscriptions: asNum(r.data['removed_subscriptions'], 0),
        },
      };
    },
  };
}

/** Converts a server-acknowledged user channel record into a `NodeRecord` for pre-SSE overlay sync. */
export function channelRecordToNode(rec: ChannelApiRecord): NodeRecord | null {
  if (rec.source !== 'user') return null;
  const id = normalizeChannelParam(rec.id);
  if (!isValidUserChannelId(id)) return null;
  const nodeId = `${CHANNEL_TAG_PREFIX}${id}`;
  const now = Date.now();
  const createdAt = rec.created_at ?? now;
  const updatedAt = rec.updated_at ?? now;
  const body: Record<string, JsonValue> = {
    name: id,
    label: rec.label || id,
    description: rec.description,
    source: 'user',
    created_at: createdAt,
    updated_at: updatedAt,
  };
  if (rec.created_by) body['created_by'] = rec.created_by;
  if (rec.renamed_from) body['renamed_from'] = rec.renamed_from;
  if (rec.renamed_at !== undefined) body['renamed_at'] = rec.renamed_at;
  return {
    id: nodeId,
    tags: ['channel', nodeId, USER_CHANNEL_TAG],
    owner: rec.created_by || 'human:owner',
    body,
    version: rec.version ?? 1,
    updated_at: updatedAt,
  };
}

/** Tombstone metadata kept until the live Store query reflects a deleted user channel. */
export interface ChannelDeleteMark {
  readonly version: number;
  readonly updatedAt: number;
}

/** Shared pre-SSE overlay state for server-confirmed user-channel mutations. */
export interface ChannelOverlayState {
  readonly upserts: ReadonlyMap<string, NodeRecord>;
  readonly deletes: ReadonlyMap<string, ChannelDeleteMark>;
}

/** Empty immutable channel overlay. */
export const EMPTY_CHANNEL_OVERLAY: ChannelOverlayState = Object.freeze({
  upserts: new Map<string, NodeRecord>(),
  deletes: new Map<string, ChannelDeleteMark>(),
});

function nodeUpdatedAt(n: NodeRecord): number {
  const b = n.body && typeof n.body === 'object' && !Array.isArray(n.body) ? n.body['updated_at'] : undefined;
  return typeof b === 'number' && Number.isFinite(b) ? Math.max(n.updated_at, b) : n.updated_at;
}

/** Prunes confirmed user-channel overlay entries once the live Store query catches up. */
export function reconcileChannelOverlay(
  items: readonly NodeRecord[],
  overlay: ChannelOverlayState,
  complete: boolean,
): ChannelOverlayState {
  if (overlay.upserts.size === 0 && overlay.deletes.size === 0) return overlay;
  const byId = new Map<string, NodeRecord>();
  const renamedFromAt = new Map<string, number>();
  for (const n of items) {
    if (n.deleted) continue;
    byId.set(n.id, n);
    const b = n.body && typeof n.body === 'object' && !Array.isArray(n.body) ? n.body : null;
    const from = typeof b?.['renamed_from'] === 'string' ? b['renamed_from'].trim() : '';
    if (from) {
      const at = typeof b?.['renamed_at'] === 'number' && Number.isFinite(b['renamed_at'])
        ? b['renamed_at']
        : nodeUpdatedAt(n);
      const key = `${CHANNEL_TAG_PREFIX}${from}`;
      if (at > (renamedFromAt.get(key) ?? -Infinity)) renamedFromAt.set(key, at);
    }
  }
  let nextUp: Map<string, NodeRecord> | null = null;
  for (const [id, up] of overlay.upserts) {
    const cur = byId.get(id);
    const upAt = nodeUpdatedAt(up);
    const curValid = Boolean(cur && parseUserChannelNode(cur));
    const caughtUp = Boolean(complete && cur && curValid && (cur.version > up.version || (cur.version === up.version && nodeUpdatedAt(cur) >= upAt)));
    const renamedAway = !cur && (renamedFromAt.get(id) ?? -Infinity) >= upAt;
    if (caughtUp || renamedAway) {
      if (!nextUp) nextUp = new Map(overlay.upserts);
      nextUp.delete(id);
    }
  }
  let nextDel: Map<string, ChannelDeleteMark> | null = null;
  for (const [id, mark] of overlay.deletes) {
    const cur = byId.get(id);
    const recreated = Boolean(cur && (cur.version > mark.version || nodeUpdatedAt(cur) > mark.updatedAt));
    if (recreated || (!cur && complete)) {
      if (!nextDel) nextDel = new Map(overlay.deletes);
      nextDel.delete(id);
    }
  }
  if (!nextUp && !nextDel) return overlay;
  const upserts = nextUp ?? overlay.upserts;
  const deletes = nextDel ?? overlay.deletes;
  return upserts.size === 0 && deletes.size === 0 ? EMPTY_CHANNEL_OVERLAY : { upserts, deletes };
}

/** Merges server-confirmed channel overlay upserts/deletes onto live Store channel nodes. */
export function mergeChannelNodes(
  items: readonly NodeRecord[],
  overlay: ChannelOverlayState,
): readonly NodeRecord[] {
  if (overlay.upserts.size === 0 && overlay.deletes.size === 0) return items;
  const out: NodeRecord[] = [];
  const seen = new Set<string>();
  for (const n of items) {
    const nAt = nodeUpdatedAt(n);
    const del = overlay.deletes.get(n.id);
    if (del && n.version <= del.version && nAt <= del.updatedAt) continue;
    const up = overlay.upserts.get(n.id);
    if (up && (!parseUserChannelNode(n) || up.version > n.version || (up.version === n.version && nodeUpdatedAt(up) > nAt))) {
      out.push(up);
      seen.add(n.id);
      continue;
    }
    out.push(n);
    seen.add(n.id);
  }
  for (const [id, up] of overlay.upserts) {
    if (!seen.has(id)) out.push(up);
  }
  return out;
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
export interface BindFeedChannelsOpts {
  readonly doc: Document;
  readonly host: HTMLElement;
  readonly ctx: Pick<WidgetContext, 'state' | 'dispatch' | 'signal' | 'owner'>;
  readonly bus: SwarmSharedBus;
  readonly paramsSig: ReadonlySignal<JsonObject>;
  readonly inChatSig: ReadonlySignal<boolean>;
  readonly activeThreadSig: ReadonlySignal<string>;
  readonly taskQuery: ReadonlySignal<QueryResult<NodeRecord>>;
  readonly client?: ImpClient;
  readonly api?: ChannelsApiClient;
  readonly getStoreId?: () => string;
  /** Invoked inside the creation `batch()` right after overlay + navigation so callers can seed empty history. */
  readonly onChannelCreated?: (channelId: string, record: ChannelApiRecord) => void;
  /** Optional extra visible unread count for the row menu's Mark as read. */
  readonly getFeedUnread?: (channelId: string) => number;
  /** Invoked right after an explicit per-channel or chat-wide Mark as read. */
  readonly onChannelMarkedRead?: (channelId: string, all?: boolean) => void;
  /** Optional feed filter handle binding the channel breadcrumb and badges to unread/mentions/waiting shortcuts. */
  readonly filter?: {
    readonly shortcutsSig: ReadonlySignal<unknown>;
    readonly waitingCountSig?: ReadonlySignal<number>;
    readonly waitingChannelSig?: ReadonlySignal<string>;
    readonly unreadToggle: ChannelUnreadToggle;
  };
}

/** Reactive channel state, drawer, CRUD overlays, and URL/breadcrumb sync bound to `swarm.feed`. */
export interface FeedChannelsBinding {
  readonly registered: ReadonlySignal<readonly PluginChannelDescriptor[]>;
  readonly userChannels: ReadonlySignal<readonly UserChannelDescriptor[]>;
  readonly visible: ReadonlySignal<readonly ChatChannelItem[]>;
  readonly active: ReadonlySignal<string>;
  /** True while `main` (before first channel snapshot/cache) or a requested channel awaits Store channel hydration. */
  readonly resolving: ReadonlySignal<boolean>;
  readonly routedAbout: ReadonlySignal<ReadonlyMap<string, string>>;
  filter(messages: readonly GraphMessage[]): readonly GraphMessage[];
  emptyDescription(channelId: string): string;
  resolveSend(replyTo: string | null, explicitChannel: string | null): string;
  syncUnread(
    graph: {
      readonly messagesById: ReadonlyMap<string, ChannelActivityMessage>;
      readonly headSeq: number;
      readonly replySummaries?: ReadonlyMap<string, ReplySummary>;
    },
    complete: boolean,
    watermark: number | null,
    selfId: string,
    atBottom?: boolean,
  ): void;
  start(getMessagesById: (track: boolean) => ReadonlyMap<string, GraphMessage>): void;
}

/** Wires channel query, overlay sync, drawer, CRUD, URL fallback, and breadcrumb for `swarm.feed`. */
export function bindFeedChannels(opts: BindFeedChannelsOpts): FeedChannelsBinding {
  const { doc, host, ctx, bus, paramsSig, inChatSig, activeThreadSig, taskQuery } = opts;
  const sig = ctx.signal;
  const chQuery = queryNodes(ctx.state, undefined, sig, CHANNEL_QUERY_TAGS);
  const requested = computed(() => readRouteParam(paramsSig.value, bus.route.value, 'channel', ''));
  const nodes = computed(() => mergeChannelNodes(chQuery.value.items, bus.channelOverlay.value));
  const registered = computed(() => projectPluginChannels(nodes.value));
  const userChannels = computed(() => projectUserChannels(nodes.value));
  const visible = computed(() => buildVisibleChannels(registered.value, userChannels.value));
  const active = computed(() => resolveActiveChannel(requested.value, visible.value));
  let chSeen = false;
  const resolving = computed(() => {
    const comp = chQuery.value.completeness;
    const done = comp === 'complete' || comp === 'stale-offline';
    if (done) chSeen = true;
    const reqNorm = normalizeChannelParam(requested.value);
    const isMain = !reqNorm || reqNorm === MAIN_CHANNEL;
    if (isMain ? (chSeen || nodes.value.length > 0) : active.value === reqNorm) return false;
    return !done;
  });
  const routedAbout = computed(() => buildRoutedAboutIndex(taskQuery.value.items, registered.value, userChannels.value));

  const obState = getSwarmOutboxState(bus);
  const api = opts.api ?? wrapChannelsApiWithOutbox(
    createChannelsApiClient({
      ...(opts.client && { client: opts.client }),
      getStoreId: () => opts.getStoreId?.().trim() || asStr(paramsSig.peek()['store_id']),
    }),
    obState,
    channelRecordToNode,
  );

  const emptyMsgs: ReadonlyMap<string, GraphMessage> = new Map();
  let readMessages: (track: boolean) => ReadonlyMap<string, GraphMessage> = () => emptyMsgs;
  let prevUserChannels: Map<string, UserChannelDescriptor> | undefined;
  let pendingRename: { readonly from: string; readonly to: string } | null = null;
  let menuActiveId = '';
  let openMenuId = '';
  let lastFallbackReq = '';

  const applyOverlay = (
    upsert: ChannelApiRecord | null,
    remove?: { readonly id: string; readonly version?: number; readonly updatedAt?: number },
  ): void => {
    const cur = bus.channelOverlay.peek();
    const upserts = new Map(cur.upserts);
    const deletes = new Map(cur.deletes);
    if (remove) {
      const nid = `${CHANNEL_TAG_PREFIX}${remove.id}`;
      upserts.delete(nid);
      deletes.set(nid, { version: remove.version ?? 1, updatedAt: remove.updatedAt ?? 0 });
    }
    if (upsert) {
      const node = channelRecordToNode(upsert);
      if (node) {
        deletes.delete(node.id);
        upserts.set(node.id, node);
      }
    }
    const cq = chQuery.peek();
    const nextOverlay = reconcileChannelOverlay(
      cq.items,
      { upserts, deletes },
      cq.completeness === 'complete',
    );
    if (nextOverlay !== cur) bus.channelOverlay.value = nextOverlay;
  };

  const mutes = acquireChannelMuteStore(bus);
  const crud = createChannelCrudController(doc, sig, {
    api,
    getExistingIds: () => visible.peek().map((c) => c.id),
    getUnread: (channelId) => Math.max(list.getRawUnread(channelId), opts.getFeedUnread?.(channelId) ?? 0),
    isMuted: (channelId) => mutes.isMuted(channelId),
    isOffline: () => isSwarmSyncOffline(ctx.state.sync?.peek()),
    canRenameOffline: (channelId) => isUnsentQueuedChannel(obState, channelId),
    onMarkRead: (channel) => list.markRead(channel.id),
    onSetMuted: (channel, muted) => { mutes.setMuted(channel.id, muted); },
    getLocalCounts: (channelId) => {
      const reg = registered.peek();
      const users = userChannels.peek();
      const routed = routedAbout.peek();
      let messageCount = 0;
      for (const msg of readMessages(false).values()) {
        if (msg.pending || msg.status === 'failed') continue;
        if (resolveMessageChannel(msg, reg, routed, users) === channelId) messageCount += 1;
      }
      let taskCount = 0;
      for (const t of taskQuery.peek().items) {
        if (t.deleted) continue;
        const b = t.body && typeof t.body === 'object' && !Array.isArray(t.body) ? t.body : null;
        const bch = typeof b?.['channel'] === 'string' ? b['channel'] : undefined;
        if (resolveNodeChannel(t.tags, bch, reg, users) === channelId) taskCount += 1;
      }
      return { messageCount, taskCount, subscriptionCount: 0 };
    },
    onCreated: (rec) => {
      const targetId = normalizeChannelParam(rec.id) || rec.id.trim();
      batch(() => {
        applyOverlay(rec);
        const vis = visible.peek();
        if (bus.activeChannel.peek() !== targetId) bus.activeChannel.value = targetId;
        list.syncCrumb(targetId, vis);
        navigateSwarm(doc, bus, ctx, { view: 'chat', channel: targetId === MAIN_CHANNEL ? '' : targetId, thread: '' });
        opts.onChannelCreated?.(targetId, rec);
        list.update(vis, targetId, inChatSig.peek(), undefined, false);
        list.close('programmatic', false);
      });
      return () => {
        if (sig.aborted || !inChatSig.peek() || list.isOpen || active.peek() !== targetId) return;
        focusOmniboxInput(ctx, doc, sig);
      };
    },
    onUpdated: (payload, prev) => {
      const nextId = payload.channel.id;
      const renamed = nextId !== prev.id;
      const wasViewing = renamed && (
        active.peek() === prev.id || normalizeChannelParam(requested.peek()) === prev.id
      );
      if (wasViewing) pendingRename = { from: prev.id, to: nextId };
      batch(() => {
        if (renamed) mutes.rename(prev.id, nextId);
        applyOverlay(payload.channel, renamed ? prev : undefined);
      });
      if (wasViewing && bus.route.peek().channel !== nextId) {
        navigateSwarm(doc, bus, ctx, { view: 'chat', channel: nextId }, { replace: true });
      }
      if (renamed && list.isOpen) {
        queueMicrotask(() => { if (!sig.aborted) list.focusChannel(nextId); });
      }
    },
    onDeleted: (_payload, prev) => {
      const wasViewing = active.peek() === prev.id
        || normalizeChannelParam(requested.peek()) === prev.id;
      const sseAlreadyReset = !wasViewing && menuActiveId === prev.id && active.peek() === MAIN_CHANNEL;
      if (menuActiveId === prev.id) menuActiveId = '';
      if (pendingRename?.from === prev.id || pendingRename?.to === prev.id) pendingRename = null;
      prevUserChannels?.delete(prev.id);
      batch(() => {
        mutes.setMuted(prev.id, false);
        applyOverlay(null, prev);
      });
      if (wasViewing || sseAlreadyReset) {
        list.close('programmatic');
        if (wasViewing) {
          navigateSwarm(doc, bus, ctx, { view: 'chat', channel: '', thread: '' }, { replace: true });
        }
      } else if (list.isOpen) {
        queueMicrotask(() => { if (!sig.aborted) list.focusChannel(active.peek()); });
      }
    },
  });

  const flt = opts.filter;
  const list = createChannelListController(doc, host, {
    signal: sig,
    bus,
    unreadTracker: createBusUnreadTracker(bus, ctx.state, sig),
    ...(opts.onChannelMarkedRead ? { onMarkRead: opts.onChannelMarkedRead } : {}),
    ...(flt ? { unreadToggle: flt.unreadToggle } : {}),
    ...(obState ? { getPendingLabel: (id) => getChannelPendingLabel(obState, id) } : {}),
    onSelect: (nextId) => {
      batch(() => {
        list.syncCrumb(nextId, visible.peek());
        navigateSwarm(doc, bus, ctx, {
          view: 'chat',
          channel: nextId === MAIN_CHANNEL ? '' : nextId,
          thread: '',
        });
      });
    },
    onCreate: (trigger) => crud.openCreate(trigger),
    onRowMenu: (anchor, channel) => {
      menuActiveId = active.peek() === channel.id ? channel.id : '';
      openMenuId = channel.id;
      crud.openRowMenu(anchor, channel);
    },
    onClose: () => { openMenuId = ''; crud.closeMenu(); },
  });

  return {
    registered,
    userChannels,
    visible,
    active,
    resolving,
    routedAbout,
    filter: (messages) => filterMessagesForChannel(
      messages, active.value, registered.value, routedAbout.value, userChannels.value,
    ),
    emptyDescription: (channelId) => {
      const item = visible.value.find((c) => c.id === channelId);
      return item?.source === 'user'
        ? (item.description || 'Send a message in the omnibox below to start the conversation.')
        : `Activity routed to ${channelId} will appear here.`;
    },
    resolveSend: (replyTo, explicitChannel) => resolveSendChannel({
      replyTo,
      explicitChannel,
      activeChannel: active.peek(),
      registered: registered.peek(),
      userChannels: userChannels.peek(),
      visible: visible.peek(),
      lookupMessage: (id) => readMessages(false).get(id),
      routedAboutIds: routedAbout.peek(),
    }),
    syncUnread: (graph, complete, watermark, selfId, atBottom) => {
      list.syncUnread(
        graph, complete, watermark, selfId, registered.peek(), routedAbout.peek(), atBottom, userChannels.peek(),
      );
    },
    start(getMessagesById) {
      readMessages = getMessagesById;
      effect(() => {
        const cq = chQuery.value;
        const cur = bus.channelOverlay.peek();
        const next = reconcileChannelOverlay(cq.items, cur, cq.completeness === 'complete');
        if (next !== cur) bus.channelOverlay.value = next;
      }, { signal: sig, owner: ctx.owner });

      effect(() => {
        void ctx.state.sync?.value.phase;
        crud.syncOffline();
      }, { signal: sig, owner: ctx.owner });

      effect(() => {
        const vis = visible.value;
        void obState?.outbox.value;
        const reg = registered.value;
        const users = userChannels.value;
        const req = requested.value;
        const reqNorm = normalizeChannelParam(req);
        const act = active.value;
        const openThreadId = activeThreadSig.value.trim();
        const cq = chQuery.value;
        const chComplete = cq.completeness === 'complete';

        const isResolving = resolving.value;
        if (!isResolving && bus.activeChannel.peek() !== act) bus.activeChannel.value = act;
        const inChat = inChatSig.value;
        if (!inChat) crud.closeAll();
        batch(() => {
          if (chComplete && !cq.hasMore) mutes.reconcile(users, (id) => resolveRenamedChannelTarget(id, prevUserChannels, users), prevUserChannels);
          list.update(vis, act, inChat, undefined, Boolean(openThreadId), chComplete && !isResolving);
        });
        if (openMenuId && !vis.some((c) => c.id === openMenuId)) {
          openMenuId = '';
          crud.closeMenu();
        }

        if (pendingRename && (reqNorm !== pendingRename.from || !vis.some((c) => c.id === pendingRename!.to))) {
          pendingRename = null;
        }
        const trackThread = Boolean(openThreadId && (reg.length > 0 || users.length > 0));
        const fb = pendingRename
          ? { key: `${pendingRename.from}->${pendingRename.to}\0${openThreadId}`, patch: { channel: pendingRename.to } }
          : resolveHiddenChannelFallback(
            req, act, openThreadId, vis, reg,
            readMessages(trackThread),
            trackThread ? routedAbout.value : routedAbout.peek(),
            users,
            prevUserChannels,
          );
        if (chComplete) prevUserChannels = new Map(users.map((uc) => [uc.id, uc]));
        if (chComplete && fb) {
          if (fb.patch.channel) pendingRename = { from: reqNorm, to: fb.patch.channel };
          if (lastFallbackReq !== fb.key) {
            lastFallbackReq = fb.key;
            navigateSwarm(doc, bus, ctx, fb.patch, { replace: true });
          }
        } else if (!fb) {
          lastFallbackReq = '';
        }

        if (openThreadId || isResolving) {
          list.syncCrumb(null);
        } else {
          void flt?.shortcutsSig.value;
          void flt?.waitingCountSig?.value;
          void flt?.waitingChannelSig?.value;
          list.syncCrumb(act, vis);
        }
      }, { signal: sig, owner: ctx.owner });
    },
  };
}
