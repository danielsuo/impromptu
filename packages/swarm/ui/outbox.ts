// Unified causal outbox helpers for swarm messages, reactions, channels & read markers (specs/offline.md).

import { type ImpClient, createImpClient, getDefaultImpClient } from '@imp/core/host/client.js';
import { mintClientOpId } from '@imp/core/dispatch.js';
import type { FilterBoxDisclosureTarget, FilterBoxShortcut, createFilterBoxDisclosure } from '@imp/components/filter_box.js';
import type { PageSearchTag } from '@imp/components/omnibox_helpers.js';
import { VIEW_TAG_PREFIX, isValidSourceView, sourceViewFromTags } from '@imp/components/omnibox_search.js';
import { onCrossTabPurge } from '@imp/core/idb.js';
import type { UiState as MountUiState } from '@imp/core/mount.js';
import { type BoundaryOwner, type ReadonlySignal, batch, effect, untrack } from '@imp/core/reactive.js';
import {
  type CancelQueuedOptions,
  type CancelQueuedResult,
  type CommitBadge,
  type CommitOp,
  type ConflictChoice,
  type EditQueuedPatch,
  type EditQueuedResult,
  type JsonObject,
  type JsonValue,
  type MutateInput,
  type NodeRecord,
  type OutboxActionExecutor,
  type OutboxEntry,
  type TransportCommitResult,
  type UiState as FullUiState,
  collectParkedOpIds,
  putEdge,
} from '@imp/core/state.js';
import type {
  ChannelApiRecord,
  ChannelCreateInput,
  ChannelUpdatePayload,
  ChannelsApiClient,
  ChannelsApiResult,
} from './channel_crud.js';
import {
  type SwarmCachePartition,
  getSharedOfflineCache,
  invalidateSwarmGet,
  normalizeChannelParam,
  resolveSwarmPartition,
  singleFlightGet,
  swarmFetch,
  wipeSwarmAuth,
} from './channel_mute.js';
import {
  type InlineOutboxHooks,
  type InlineOutboxState,
  UNAVAILABLE_OFFLINE,
  collectSwarmDependents,
  formatPendingBadge,
  isSwarmSyncOffline,
  syncInlineOutboxBar,
} from './history_cache.js';
import type { ChatFilterShortcuts } from './channel_mute.js';
import type { ComposerAudienceController, ComposerAudienceSyncContext } from './composer_audience.js';
import type { GraphMessage } from './graph.js';
import { MENTION_BADGE_ICON, UNREAD_BADGE_ICON, WAITING_BADGE_ICON } from './mentions.js';
import type { PersistedThreadReadState, ThreadReadStore } from './message_status.js';
import { formatHumanPrincipal, isGenericHumanHandle, normalizeUserHandle } from './tokens.js';

export {
  type InlineOutboxHooks,
  type InlineOutboxState,
  UNAVAILABLE_OFFLINE,
  collectSwarmDependents,
  formatPendingBadge,
  isSwarmSyncOffline,
  syncInlineOutboxBar,
};

export const ACTION_BLOB_UPLOAD = 'blob.upload' as const;
const ACTION_CHANNEL_CREATE = 'channel.create' as const;
const ACTION_CHANNEL_UPDATE = 'channel.update' as const;
export const ACTION_BTW_SEND = 'swarm.btw.send' as const;
export const TABLE_UI_READ_MARKERS = 'ui_read_markers' as const;
export const READ_MARKERS_LOCAL_KEY = 'swarm.read.v1' as const;
const MAX_READ_MARKER_SCOPE_KEY_BYTES = 256;

const SHA256_RE = /^[0-9a-f]{64}$/;
const BAD_SCOPE_RE = /[\s\u0000-\u001f\u007f-\u009f]/;
const PROTO_KEYS = new Set(['__proto__', 'constructor', 'prototype']);
const ENC = new TextEncoder();
const OFFLINE_QUEUED = Symbol('offline-queued');
const POLICY_CODES = new Set([
  'E_CAPABILITY_DENIED',
  'E_TAINT_BLOCKED',
  'E_PROTO_KEY',
  'E_PRECONDITION_FAILED',
  'E_INVALID_ARGS',
]);

type AnyState = MountUiState | FullUiState;

export interface SwarmOutboxState {
  readonly sync: FullUiState['sync'];
  readonly outbox: FullUiState['outbox'];
  enqueue(tx: MutateInput): Promise<OutboxEntry>;
  mutate(tx: MutateInput): Promise<OutboxEntry>;
  editQueued?(clientOpId: string, patch: EditQueuedPatch): Promise<EditQueuedResult>;
  cancelQueued?(clientOpId: string, opts?: CancelQueuedOptions): Promise<CancelQueuedResult>;
  resolveConflict?(clientOpId: string, choice: ConflictChoice): Promise<void>;
  checkUnknown?(clientOpId: string): Promise<OutboxEntry | undefined>;
  retryUnknown?(clientOpId: string): Promise<OutboxEntry | undefined>;
  dismissOp?(clientOpId: string): void;
  registerActionExecutor?(kind: string, fn: OutboxActionExecutor, signal?: AbortSignal): () => void;
  local: FullUiState['local'];
  node?: FullUiState['node'];
}

const busOutboxStates = new WeakMap<object, SwarmOutboxState>();

const isObj = (v: unknown): v is Record<string, unknown> =>
  typeof v === 'object' && v !== null && !Array.isArray(v);
const asStr = (v: unknown): string => (typeof v === 'string' ? v : '');
const isPending = (status: string): boolean => status === 'queued' || status === 'inflight';
const isUnsent = (e: OutboxEntry): boolean => e.status === 'queued' && e.attempts === 0 && !e.needsProbe;

export function isSwarmOutboxState(state: unknown): state is SwarmOutboxState {
  if (!isObj(state)) return false;
  return Boolean(state['sync'] && state['outbox'])
    && typeof state['enqueue'] === 'function'
    && typeof state['mutate'] === 'function'
    && typeof state['local'] === 'function';
}

export function bindSwarmOutboxState(bus: object, state: SwarmOutboxState, sig: AbortSignal): void {
  if (sig.aborted) return;
  busOutboxStates.set(bus, state);
  sig.addEventListener('abort', () => {
    if (busOutboxStates.get(bus) === state) busOutboxStates.delete(bus);
  }, { once: true });
}

export function getSwarmOutboxState(bus: object): SwarmOutboxState | null {
  return busOutboxStates.get(bus) ?? null;
}

function peekOutboxOrNull(state: AnyState | SwarmOutboxState, bus?: object): readonly OutboxEntry[] | null {
  try {
    const raw = (state as Partial<FullUiState>).outbox?.peek();
    if (Array.isArray(raw)) return raw as readonly OutboxEntry[];
  } catch { /* capability-guarded state */ }
  const bound = bus ? busOutboxStates.get(bus) : undefined;
  if (bound && bound !== state) {
    try {
      const raw = bound.outbox.peek();
      if (Array.isArray(raw)) return raw;
    } catch { /* ignore */ }
  }
  return null;
}

function peekOutboxSafe(state: AnyState | SwarmOutboxState, bus?: object): readonly OutboxEntry[] {
  return peekOutboxOrNull(state, bus) ?? [];
}

function isPolicyDenial(err: unknown): boolean {
  if (!isObj(err)) return false;
  const code = err['code'];
  if (typeof code === 'string' && POLICY_CODES.has(code)) return true;
  const msg = err['message'];
  return typeof msg === 'string' && [...POLICY_CODES].some((c) => msg.includes(c));
}

const LEGACY_REPLY_EDGE = 'reply_to';
const CANONICAL_REPLY_EDGE = 'replies_to';
const SWARM_MESSAGE_WRITE_SCOPES = new Set([
  'message',
  CANONICAL_REPLY_EDGE,
  'mentions',
  'cites',
  'about',
  'message_reactions',
]);

function hasErrorCode(err: unknown, code: string): boolean {
  if (!isObj(err)) return false;
  return err['code'] === code || (typeof err['message'] === 'string' && err['message'].includes(code));
}

function isLegacyReplyEdgeKind(kind: unknown): boolean {
  return typeof kind === 'string' && kind.trim().toLowerCase() === LEGACY_REPLY_EDGE;
}

/** Rewrites retired `PutEdge.kind` (`reply_to`) to typed canonical `replies_to`, preserving `DeleteEdge` and body metadata. */
function canonicalizeReplyEdgeOps(ops: readonly CommitOp[]): readonly CommitOp[] {
  let changed = false;
  const next = ops.map((op): CommitOp => {
    if (!('PutEdge' in op) || !isLegacyReplyEdgeKind((op.PutEdge as { readonly kind?: unknown }).kind)) return op;
    changed = true;
    return putEdge(op.PutEdge.src, op.PutEdge.dst, CANONICAL_REPLY_EDGE);
  });
  return changed ? next : ops;
}

function isLegacyReplyOnlySwarmEntry(entry: OutboxEntry): boolean {
  if (!entry.ops.length || (entry.status !== 'failed' && entry.status !== 'unknown')) return false;
  let sawLegacy = false;
  for (const op of entry.ops) {
    if ('PutEdge' in op) {
      if (isLegacyReplyEdgeKind(op.PutEdge.kind)) { sawLegacy = true; continue; }
      if (!op.PutEdge.kind || !SWARM_MESSAGE_WRITE_SCOPES.has(op.PutEdge.kind)) return false;
    } else if ('DeleteEdge' in op) {
      if (!op.DeleteEdge.kind || !SWARM_MESSAGE_WRITE_SCOPES.has(op.DeleteEdge.kind)) return false;
    } else if ('EmitEvent' in op) {
      if (!SWARM_MESSAGE_WRITE_SCOPES.has(op.EmitEvent.kind)) return false;
    } else if ('PutNode' in op) {
      const tags = op.PutNode.tags;
      if (!tags?.length || !tags.every((t) => SWARM_MESSAGE_WRITE_SCOPES.has(t) || (t.startsWith('channel:') && t.length > 8))) return false;
    } else {
      return false;
    }
  }
  return sawLegacy;
}

/**
 * Clears a stale failed/unknown legacy `reply_to` message entry from the bound host outbox
 * when `guardState.dismissOp` rejects solely because manifests now declare `replies_to`.
 */
export function dismissLegacyReplyOutboxOp(state: AnyState, bus: object, clientOpId: string): boolean {
  const bound = busOutboxStates.get(bus) as (SwarmOutboxState & Partial<Pick<FullUiState, 'dismissOp'>>) | undefined;
  if (!bound || bound === state || typeof bound.dismissOp !== 'function') return false;
  try {
    const entry = bound.outbox.peek().find((e) => e.clientOpId === clientOpId);
    if (!entry || !isLegacyReplyOnlySwarmEntry(entry)) return false;
    bound.dismissOp(clientOpId);
    return true;
  } catch {
    return false;
  }
}

/**
 * Dismisses `clientOpId` via `state.dismissOp`, rethrowing `E_TAINT_BLOCKED`.
 * Returns `true` when `deferLegacy` is set and a legacy `reply_to` fallback dismiss is deferred.
 */
export function tryDismissSwarmOutboxOp(
  state: AnyState,
  bus: object,
  clientOpId: string,
  deferLegacy = false,
): boolean {
  const dismiss = (state as Partial<FullUiState>).dismissOp;
  if (typeof dismiss !== 'function') return false;
  try {
    dismiss.call(state, clientOpId);
  } catch (err) {
    if (hasErrorCode(err, 'E_TAINT_BLOCKED')) throw err;
    if (hasErrorCode(err, 'E_CAPABILITY_DENIED')) {
      if (deferLegacy) return true;
      dismissLegacyReplyOutboxOp(state, bus, clientOpId);
    }
  }
  return false;
}

/** Recovers canonical `replyTo`, topic `tags`, and `role:` mentions when retrying a persisted outbox message. */
export function extractRetryMessageExtras(
  state: AnyState,
  bus: object,
  clientOpId: string,
  msg: { readonly id: string; readonly replyTo: string | null; readonly tags: readonly string[]; readonly mentions: readonly string[]; readonly sourceView?: string },
): { readonly replyTo: string | null; readonly tags?: readonly string[]; readonly knownRoles?: ReadonlySet<string>; readonly sourceView?: string } {
  const stale = peekOutboxSafe(state, bus).find((e) => e.clientOpId === clientOpId);
  const staleOps = stale ? canonicalizeReplyEdgeOps(stale.ops) : [];
  const stalePut = staleOps.find((o) => 'PutNode' in o && o.PutNode.id === msg.id);
  const tags = stalePut && 'PutNode' in stalePut && Array.isArray(stalePut.PutNode.body['tags'])
    ? stalePut.PutNode.body['tags'].filter((t): t is string => typeof t === 'string' && !t.trim().toLowerCase().startsWith(VIEW_TAG_PREFIX))
    : msg.tags.filter((t) => t !== 'message' && !t.startsWith('channel:') && !t.trim().toLowerCase().startsWith(VIEW_TAG_PREFIX));
  const staleNodeTags = stalePut && 'PutNode' in stalePut && Array.isArray(stalePut.PutNode.tags)
    ? stalePut.PutNode.tags
    : null;
  const sourceView = staleNodeTags
    ? sourceViewFromTags(staleNodeTags)
    : (isValidSourceView(msg.sourceView) ? msg.sourceView : undefined);
  const roles = new Set<string>();
  for (const mn of msg.mentions) if (mn.startsWith('role:')) roles.add(mn.slice(5).toLowerCase());
  let replyTo = msg.replyTo;
  for (const op of staleOps) {
    if (!('PutEdge' in op) || op.PutEdge.src !== msg.id) continue;
    if (op.PutEdge.kind === 'mentions' && op.PutEdge.dst.startsWith('role:')) {
      roles.add(op.PutEdge.dst.slice(5).toLowerCase());
    } else if (!replyTo && op.PutEdge.kind === CANONICAL_REPLY_EDGE && op.PutEdge.dst.startsWith('node:')) {
      replyTo = op.PutEdge.dst.slice(5);
    }
  }
  return {
    replyTo,
    ...(tags.length ? { tags } : {}),
    ...(roles.size ? { knownRoles: roles } : {}),
    ...(sourceView ? { sourceView } : {}),
  };
}

export function parseRetryAfterMs(raw: string | null | undefined, nowMs = Date.now()): number | undefined {
  const s = (raw ?? '').trim();
  if (!s) return undefined;
  const ms = /^\d+(?:\.\d+)?$/.test(s) ? Number(s) * 1_000 : Date.parse(s) - nowMs;
  return Number.isFinite(ms) ? Math.max(250, Math.min(300_000, Math.round(ms))) : undefined;
}

function isRetryableHttpStatus(status: number): boolean {
  return status === 0 || status === 202 || status === 408 || status === 429 || status >= 500;
}

function entryCreatesNode(e: OutboxEntry, nodeId: string): boolean {
  if (e.ops.some((op) => 'PutNode' in op && op.PutNode.id === nodeId)) return true;
  if (e.action?.kind === ACTION_BTW_SEND && asStr(e.action.payload['branch_id']) === nodeId) return true;
  return e.action?.kind === 'reply.send' && (e.clientOpId === nodeId || `msg-${e.clientOpId}` === nodeId);
}

function entryCreatesChannel(e: OutboxEntry, normCh: string): boolean {
  if (e.action?.kind !== ACTION_CHANNEL_CREATE) return false;
  const name = normalizeChannelParam(asStr(e.action.payload['name']));
  return name === normCh || e.ops.some((op) => 'PutNode' in op && op.PutNode.id === `channel:${normCh}`);
}

/** Resolves causal `dependsOn` (queued parent, `blob.upload`, `channel.create`) and pinned `blobRefs` for a message. */
export function resolveMessageOutboxDeps(opts: {
  readonly state: AnyState;
  readonly bus?: object;
  readonly clientOpId: string;
  readonly replyTo?: string | null | undefined;
  readonly channel?: string | null | undefined;
  readonly attachments?: readonly { readonly blobId: string }[] | undefined;
  readonly pendingSends?: readonly { readonly input: { readonly id: string }; readonly entry: OutboxEntry }[] | undefined;
  readonly dismissedOpIds?: ReadonlySet<string> | undefined;
}): { readonly dependsOn: string[]; readonly blobRefs: string[] } {
  const deps = new Set<string>();
  const blobRefs = new Set<string>();
  const replyTo = opts.replyTo?.trim() || '';
  const normCh = normalizeChannelParam(opts.channel);
  const wantBlobs = new Set(
    (opts.attachments ?? []).map((a) => a.blobId).filter((id) => SHA256_RE.test(id)),
  );
  const skip = (id: string): boolean => id === opts.clientOpId || Boolean(opts.dismissedOpIds?.has(id));

  for (const e of peekOutboxSafe(opts.state, opts.bus)) {
    if (e.status === 'acked' || skip(e.clientOpId)) continue;
    if (replyTo && entryCreatesNode(e, replyTo)) deps.add(e.clientOpId);
    if (normCh && normCh !== 'main' && entryCreatesChannel(e, normCh)) deps.add(e.clientOpId);
    if (wantBlobs.size > 0 && e.action?.kind === ACTION_BLOB_UPLOAD) {
      const pid = asStr(e.action.payload['blobId']);
      for (const bid of wantBlobs) {
        if (pid === bid || e.blobRefs?.includes(bid)) {
          deps.add(e.clientOpId);
          blobRefs.add(bid);
        }
      }
    }
  }
  if (replyTo && opts.pendingSends) {
    for (const p of opts.pendingSends) {
      if (p.input.id === replyTo && isPending(p.entry.status) && !skip(p.entry.clientOpId)) {
        deps.add(p.entry.clientOpId);
      }
    }
  }
  return { dependsOn: [...deps], blobRefs: [...blobRefs] };
}

/** True only when a send can immediately hit the live server without waiting on queued outbox dependencies. */
export function canRecordOptimisticWake(
  state: AnyState,
  author: string,
  opts: {
    readonly clientOpId: string;
    readonly replyTo?: string | null;
    readonly channel?: string | null;
    readonly attachments?: readonly { readonly blobId: string }[];
  },
): boolean {
  if ((state.sync?.peek().phase ?? 'live') !== 'live' || author.startsWith('agent:')) return false;
  return resolveMessageOutboxDeps({ state, ...opts }).dependsOn.length === 0;
}

/** Suppresses optimistic agent wakes while offline or for messages sitting back in `queued` awaiting retry/deps. */
export function filterLiveOptimisticWakes<T extends { readonly messageId: string }>(
  state: AnyState,
  wakes: readonly T[],
): readonly T[] {
  if (wakes.length === 0) return wakes;
  const phase = state.sync?.value.phase ?? 'live';
  if (phase !== 'live') return [];
  let outbox: readonly OutboxEntry[] = [];
  try {
    const raw = (state as Partial<FullUiState>).outbox?.value;
    if (Array.isArray(raw)) outbox = raw as readonly OutboxEntry[];
  } catch {
    return wakes;
  }
  if (outbox.length === 0) return wakes;
  return wakes.filter((w) => !outbox.some(
    (e) => entryCreatesNode(e, w.messageId)
      && (e.status === 'failed' || e.status === 'conflict' || e.status === 'unknown'
        || (e.status === 'queued' && (e.attempts > 0 || e.needsProbe || e.dependsOn.length > 0))),
  ));
}

function asEntry(raw: unknown, fallback: OutboxEntry): OutboxEntry {
  return isObj(raw) && typeof raw['status'] === 'string'
    ? (raw as unknown as OutboxEntry)
    : { ...fallback, status: 'acked' };
}

function callMutateSync(full: FullUiState, tx: MutateInput): Promise<OutboxEntry> {
  try {
    return Promise.resolve(full.mutate(tx));
  } catch (err) {
    return Promise.reject(err);
  }
}

function attachSettlement(
  full: FullUiState,
  tx: MutateInput,
  fallback: OutboxEntry,
  onSettled: (entry: OutboxEntry, removed?: boolean) => void,
  onReject: (err: unknown) => OutboxEntry,
  bus?: object,
): Promise<OutboxEntry> {
  return callMutateSync(full, tx).then((raw) => {
    const entry = asEntry(raw, fallback);
    const snap = isPending(entry.status) ? peekOutboxOrNull(full, bus) : null;
    const removed = snap !== null && !snap.some((e) => e.clientOpId === entry.clientOpId);
    onSettled(entry, removed);
    return entry;
  }, onReject);
}

/**
 * Submits a message `MutateInput` outbox-first: persists via same-frame `state.enqueue()` (online or
 * offline, rolling back on IDB/policy failure) and observes settlement asynchronously; falls back to
 * `state.mutate()` only when `enqueue` is unavailable or the op is `one-way`.
 */
export async function submitSwarmMessageTx(opts: {
  readonly state: AnyState;
  readonly bus?: object;
  readonly tx: MutateInput;
  readonly placeholder: OutboxEntry;
  readonly onSettled: (entry: OutboxEntry, removed?: boolean) => void;
  readonly onRollback: () => void;
}): Promise<OutboxEntry> {
  const { state, bus, placeholder, onSettled, onRollback } = opts;
  const canonOps = canonicalizeReplyEdgeOps(opts.tx.ops);
  const tx = canonOps === opts.tx.ops ? opts.tx : { ...opts.tx, ops: canonOps };
  const full = state as FullUiState;
  const isOffline = state.sync !== undefined && state.sync.peek().phase !== 'live';
  const onReject = (err: unknown): OutboxEntry => {
    if (isPolicyDenial(err)) {
      onRollback();
      throw err;
    }
    if (isObj(err) && err['code'] === 'E_DISPOSED') {
      onRollback();
      return placeholder;
    }
    const failed: OutboxEntry = {
      ...placeholder,
      status: 'failed',
      attempts: 1,
      error: { kind: 'backend', message: err instanceof Error ? err.message : String(err) },
    };
    onSettled(failed);
    return failed;
  };

  if (tx.door !== 'one-way' && typeof full.enqueue === 'function') {
    let queued: OutboxEntry;
    try {
      queued = asEntry(await full.enqueue(tx), placeholder);
    } catch (err) {
      onRollback();
      throw err;
    }
    onSettled(queued);
    if (isPending(queued.status)) {
      const snap = peekOutboxOrNull(state, bus);
      const still = snap?.find((e) => e.clientOpId === queued.clientOpId);
      if (snap === null || Boolean(still && isPending(still.status))) {
        void attachSettlement(full, { ...tx, clientOpId: queued.clientOpId }, queued, onSettled, onReject, bus)
          .catch(() => undefined);
      } else if (still) {
        onSettled(still);
        return still;
      } else {
        const acked: OutboxEntry = { ...queued, status: 'acked', ackSeq: 0 };
        onSettled(acked, true);
        return acked;
      }
    }
    return queued;
  }

  const settled = attachSettlement(full, tx, placeholder, onSettled, onReject, bus);

  if (isOffline) {
    const gate = Promise.resolve().then(() => Promise.resolve()).then((): typeof OFFLINE_QUEUED => OFFLINE_QUEUED);
    const raced = await Promise.race([settled, gate]);
    if (raced === OFFLINE_QUEUED) {
      void settled.catch(() => undefined);
      return placeholder;
    }
    return raced;
  }
  return settled;
}

export const reactionCoalesceKey = (msgId: string, reactionKey: string): string =>
  `rx:${msgId}:${reactionKey}`;

/** Builds a reaction `MutateInput` with UUIDv7 `clientOpId`, `coalesceKey`, and causal `dependsOn`. */
function buildReactionTx(
  state: AnyState,
  msgId: string,
  reactionKey: string,
  ops: readonly CommitOp[],
  createdAt = Date.now(),
  bus?: object,
): MutateInput {
  const clientOpId = mintClientOpId(createdAt);
  const coalesceKey = reactionCoalesceKey(msgId, reactionKey);
  const deps = new Set<string>();
  for (const e of peekOutboxSafe(state, bus)) {
    if (e.status === 'acked' || e.clientOpId === clientOpId) continue;
    if (entryCreatesNode(e, msgId)) deps.add(e.clientOpId);
    else if (e.coalesceKey === coalesceKey && !isUnsent(e)) deps.add(e.clientOpId);
  }
  return {
    clientOpId,
    door: 'two-way',
    preconditions: [],
    mergePolicy: 'additive',
    coalesceKey,
    ...(deps.size > 0 ? { dependsOn: [...deps] } : {}),
    ops,
    label: `React ${reactionKey}`.slice(0, 60),
  };
}

/** Submits a reaction toggle without blocking offline toggles on server settlement (enabling coalesceKey collapse). */
export async function submitReactionTx(opts: {
  readonly state: AnyState;
  readonly bus?: object;
  readonly msgId: string;
  readonly reactionKey: string;
  readonly ops: readonly CommitOp[];
  readonly createdAt: number;
  readonly onAcked: (res: unknown) => void;
  readonly onFailed: () => void;
  readonly onEnqueued?: () => void;
}): Promise<boolean> {
  const full = opts.state as FullUiState;
  const tx = buildReactionTx(opts.state, opts.msgId, opts.reactionKey, opts.ops, opts.createdAt, opts.bus);
  const clientOpId = tx.clientOpId!;
  const handleTerminal = async (res: unknown): Promise<boolean> => {
    const status = isObj(res) && 'status' in res ? String(res['status']) : 'acked';
    if (status === 'acked') {
      opts.onAcked(res);
      return true;
    }
    if (isPending(status)) return true;
    const targetId = isObj(res) && typeof res['clientOpId'] === 'string' ? res['clientOpId'] : clientOpId;
    try {
      if (status === 'conflict') {
        await full.resolveConflict?.(targetId, 'take-server');
        full.dismissOp?.(targetId);
      } else if (status === 'failed' || status === 'unknown') {
        full.dismissOp?.(targetId);
      }
    } catch { /* slot already cleared or restricted */ }
    opts.onFailed();
    return false;
  };

  if (typeof full.enqueue === 'function') {
    try {
      const pending = full.enqueue(tx);
      opts.onEnqueued?.();
      const queued = await pending;
      const status = isObj(queued) && 'status' in queued ? String(queued['status']) : 'queued';
      if (status === 'acked') {
        opts.onAcked(queued);
        return true;
      }
      if (isPending(status)) {
        const qid = queued.clientOpId || clientOpId;
        const snap = peekOutboxOrNull(opts.state, opts.bus);
        const still = snap?.find((e) => e.clientOpId === qid);
        if (snap === null || Boolean(still && isPending(still.status))) {
          void callMutateSync(full, { ...tx, clientOpId: qid })
            .then(handleTerminal, (err: unknown) => {
              if (!(isObj(err) && err['code'] === 'E_DISPOSED')) opts.onFailed();
            });
        } else if (still) {
          return await handleTerminal(still);
        } else {
          opts.onAcked({ ...queued, status: 'acked' });
        }
        return true;
      }
      return await handleTerminal(queued);
    } catch {
      opts.onEnqueued?.();
      opts.onFailed();
      return false;
    }
  }

  try {
    const p = full.mutate(tx);
    opts.onEnqueued?.();
    return await handleTerminal(await p);
  } catch {
    opts.onEnqueued?.();
    opts.onFailed();
    return false;
  }
}

/** Shared `ImpClient` JSON request helper for `/api/channels*` (forwarding `Idempotency-Key`, `seq`, `code`, `Retry-After`). */
export function createChannelHttpRequester(opts?: {
  readonly client?: ImpClient;
  readonly fetchFn?: typeof fetch;
  readonly getStoreId?: () => string | null | undefined;
}) {
  const cl0 = opts?.client ?? (opts?.fetchFn ? createImpClient({ fetch: opts.fetchFn }) : null);
  return async (
    method: 'GET' | 'POST' | 'PATCH' | 'DELETE',
    path: string,
    body?: Record<string, unknown>,
    signal?: AbortSignal,
  ): Promise<ChannelsApiResult<Record<string, unknown>>> => {
    const cl = cl0 ?? (typeof globalThis.fetch === 'function' ? getDefaultImpClient() : null);
    if (!cl) return { ok: false, status: 0, error: 'Network client unavailable.' };
    const sid = (opts?.getStoreId?.() ?? '').trim();
    const url = !sid || sid === 'default' ? path : `${path}?store_id=${encodeURIComponent(sid)}`;
    const opId = typeof body?.['client_op_id'] === 'string' ? body['client_op_id'] : '';
    const cache = opts?.fetchFn ? null : getSharedOfflineCache();
    let ok: boolean, status: number, headers: Headers | null, text = '', parsed: unknown = null;
    try {
      if (method === 'GET') {
        const r = await singleFlightGet(cl, url, { storeId: sid, signal, cache });
        ok = r.ok; status = r.status; headers = r.headers; text = r.text; parsed = r.json;
      } else {
        const res = await swarmFetch(cl, url, {
          method,
          cache: 'no-store',
          headers: {
            accept: 'application/json',
            ...(body && { 'content-type': 'application/json' }),
            ...(opId && { 'idempotency-key': opId }),
          },
          ...(body && { body: JSON.stringify(body) }),
          ...(signal && { signal }),
        });
        ok = res.ok; status = res.status; headers = res.headers;
        if (status === 401) wipeSwarmAuth(cache, sid);
        if (ok) invalidateSwarmGet(cl, path.startsWith('/api/channels') ? '/api/channels' : '/api/feed');
        try {
          text = await res.text();
          if (text) parsed = JSON.parse(text);
        } catch {
          parsed = null;
        }
      }
    } catch (err) {
      const aborted = err instanceof Error && err.name === 'AbortError';
      const error = aborted
        ? 'Request cancelled.'
        : (err instanceof Error && err.message ? err.message : 'Network request failed.');
      return { ok: false, status: 0, error, ...(aborted && { aborted: true }) };
    }
    const retryAfterMs = parseRetryAfterMs(headers?.get('retry-after') ?? null);
    const obj = isObj(parsed) ? parsed : null;
    const code = obj ? asStr(obj['code']) : '';
    if (status === 202) {
      return {
        ok: false,
        status: 202,
        error: 'Channel request pending.',
        ...(code && { code }),
        ...(retryAfterMs !== undefined && { retryAfterMs }),
      };
    }
    if (!ok) {
      const error = (obj && (asStr(obj['error']) || asStr(obj['message'])))
        || text.trim()
        || `Request failed (${status}).`;
      const sv = obj && typeof obj['server_version'] === 'number' ? obj['server_version'] : undefined;
      return {
        ok: false,
        status,
        error,
        ...(code && { code }),
        ...(retryAfterMs !== undefined && { retryAfterMs }),
        ...(sv !== undefined && { serverVersion: sv }),
      };
    }
    const seq = obj && typeof obj['seq'] === 'number' && Number.isSafeInteger(obj['seq']) ? obj['seq'] : undefined;
    const deduped = obj && typeof obj['deduped'] === 'boolean' ? obj['deduped'] : undefined;
    return {
      ok: true,
      status,
      data: obj ?? {},
      ...(seq !== undefined && { seq }),
      ...(deduped !== undefined && { deduped }),
    };
  };
}

function makeOptimisticChannel(id: string, description: string, now: number, version = 1): ChannelApiRecord {
  return {
    id,
    label: id,
    description,
    source: 'user',
    editable: true,
    version,
    created_at: now,
    updated_at: now,
  };
}

function rewriteChannelInOps(ops: readonly CommitOp[], oldId: string, newId: string): { ops: CommitOp[]; changed: boolean } {
  const oldTag = `channel:${oldId}`;
  const newTag = `channel:${newId}`;
  let changed = false;
  const swapTags = (tags: readonly string[]): string[] => tags.map((t) => {
    if (t === oldTag) { changed = true; return newTag; }
    return t;
  });
  const next = ops.map((op): CommitOp => {
    if ('PutNode' in op) {
      const p = op.PutNode;
      const tags = p.tags ? swapTags(p.tags) : undefined;
      let body = p.body;
      if (normalizeChannelParam(asStr(body['channel'])) === oldId) {
        body = { ...body, channel: newId };
        changed = true;
      }
      return { PutNode: { ...p, ...(tags ? { tags } : {}), body } };
    }
    if ('PatchNode' in op && op.PatchNode.id === oldTag) {
      changed = true;
      return { PatchNode: { ...op.PatchNode, id: newTag } };
    }
    if ('AddTags' in op) return { AddTags: { ...op.AddTags, tags: swapTags(op.AddTags.tags) } };
    if ('RemoveTags' in op) return { RemoveTags: { ...op.RemoveTags, tags: swapTags(op.RemoveTags.tags) } };
    if ('EmitEvent' in op && op.EmitEvent.payload && normalizeChannelParam(asStr(op.EmitEvent.payload['channel'])) === oldId) {
      changed = true;
      return { EmitEvent: { ...op.EmitEvent, payload: { ...op.EmitEvent.payload, channel: newId } } };
    }
    return op;
  });
  return { ops: next, changed };
}

async function enqueueChannelCreate(
  state: SwarmOutboxState,
  input: ChannelCreateInput,
  toNode: (rec: ChannelApiRecord) => NodeRecord | null,
): Promise<{ readonly entry: OutboxEntry; readonly record: ChannelApiRecord }> {
  const name = normalizeChannelParam(input.name);
  const description = input.description ?? '';
  const now = Date.now();
  const record = makeOptimisticChannel(name, description, now, 1);
  const node = toNode(record);
  const entry = await state.enqueue({
    clientOpId: input.client_op_id || mintClientOpId(now),
    door: 'two-way',
    ops: node ? [{ PutNode: { id: node.id, tags: node.tags, body: node.body } }] : [],
    mergePolicy: 'additive',
    action: { kind: ACTION_CHANNEL_CREATE, payload: { name, description } },
    label: `Create > ${name}`.slice(0, 60),
  });
  return { entry, record };
}

async function enqueueChannelUpdate(
  state: SwarmOutboxState,
  id: string,
  patch: {
    readonly description: string;
    readonly expected_version?: number;
    readonly client_op_id?: string;
    readonly allowCoalesce?: boolean;
  },
): Promise<{ readonly entry: OutboxEntry; readonly record: ChannelApiRecord }> {
  const normId = normalizeChannelParam(id);
  const now = Date.now();
  const coalesceKey = `ch:upd:${normId}`;
  const outbox = peekOutboxSafe(state);
  const isChUpd = (e: OutboxEntry): boolean =>
    e.action?.kind === ACTION_CHANNEL_UPDATE && normalizeChannelParam(asStr(e.action.payload['id'])) === normId;
  const lastUpd = [...outbox].reverse().find((e) => e.status !== 'acked' && isChUpd(e));
  const useCoalesce = patch.allowCoalesce !== false
    && (!lastUpd || (lastUpd.coalesceKey === coalesceKey && isUnsent(lastUpd)) || !outbox.some((e) => e.coalesceKey === coalesceKey && isUnsent(e)));
  const priorUnsent = useCoalesce && lastUpd?.coalesceKey === coalesceKey && isUnsent(lastUpd) ? lastUpd : undefined;
  const priorExp = priorUnsent?.action && typeof priorUnsent.action.payload['expected_version'] === 'number'
    ? priorUnsent.action.payload['expected_version']
    : undefined;
  const expectedVersion = priorExp ?? patch.expected_version;
  const deps = new Set<string>();
  for (const e of outbox) {
    if (e.status === 'acked' || e === priorUnsent) continue;
    if (entryCreatesChannel(e, normId) || isChUpd(e)) deps.add(e.clientOpId);
  }
  const entry = await state.enqueue({
    clientOpId: patch.client_op_id || mintClientOpId(now),
    door: 'two-way',
    ...(deps.size > 0 ? { dependsOn: [...deps] } : {}),
    ops: [{ PatchNode: { id: `channel:${normId}`, patch: { description: patch.description, updated_at: now } } }],
    mergePolicy: 'cas',
    ...(useCoalesce ? { coalesceKey } : {}),
    action: {
      kind: ACTION_CHANNEL_UPDATE,
      payload: {
        id: normId,
        description: patch.description,
        ...(expectedVersion !== undefined ? { expected_version: expectedVersion } : {}),
      },
    },
    label: `Update > ${normId}`.slice(0, 60),
  });
  return { entry, record: makeOptimisticChannel(normId, patch.description, now, expectedVersion ?? 1) };
}

async function editUnsentChannelCreate(
  state: SwarmOutboxState,
  createOp: OutboxEntry,
  oldId: string,
  newId: string,
  description: string,
  toNode: (rec: ChannelApiRecord) => NodeRecord | null,
): Promise<ChannelApiRecord | null> {
  if (!state.editQueued) return null;
  const now = Date.now();
  const record = makeOptimisticChannel(newId, description, now, 1);
  const node = toNode(record);
  const edited = await state.editQueued(createOp.clientOpId, {
    payload: { name: newId, description },
    ops: node ? [{ PutNode: { id: node.id, tags: node.tags, body: node.body } }] : [],
    label: `Create > ${newId}`.slice(0, 60),
  });
  if (!edited.ok) return null;
  if (newId !== oldId) {
    const outbox = peekOutboxSafe(state);
    const tree = new Set<string>([createOp.clientOpId]);
    for (let grew = true; grew;) {
      grew = false;
      for (const e of outbox) {
        if (!tree.has(e.clientOpId) && e.dependsOn.some((d) => tree.has(d))) {
          tree.add(e.clientOpId);
          grew = true;
        }
      }
    }
    for (const e of outbox) {
      if (e.clientOpId === createOp.clientOpId || !tree.has(e.clientOpId) || !isUnsent(e)) continue;
      const rw = rewriteChannelInOps(e.ops, oldId, newId);
      let payload: JsonObject | undefined;
      if (e.action) {
        const p = e.action.payload;
        if (normalizeChannelParam(asStr(p['channel'])) === oldId) payload = { ...p, channel: newId };
        else if (e.action.kind === ACTION_CHANNEL_UPDATE && normalizeChannelParam(asStr(p['id'])) === oldId) {
          payload = { ...p, id: newId };
        }
      }
      if (rw.changed || payload) {
        await state.editQueued(e.clientOpId, {
          ...(rw.changed ? { ops: rw.ops } : {}),
          ...(payload ? { payload } : {}),
        });
      }
    }
  }
  return record;
}

/** Wraps a `ChannelsApiClient` so offline/retryable creates and description-only CAS updates queue durably. */
export function wrapChannelsApiWithOutbox(
  base: ChannelsApiClient,
  state: SwarmOutboxState | null,
  toNode: (rec: ChannelApiRecord) => NodeRecord | null,
): ChannelsApiClient {
  if (!state) return base;
  const isLive = (): boolean => {
    const s = state.sync.peek();
    return s.phase === 'live' && s.authRequired !== true;
  };
  const mkUpd = (channel: ChannelApiRecord, previous_id: string, renamed: boolean): ChannelsApiResult<ChannelUpdatePayload> => ({
    ok: true,
    status: 202,
    data: { channel, previous_id, renamed, changed: true, migrated_messages: 0, migrated_tasks: 0, migrated_subscriptions: 0 },
  });
  return {
    getChannel: (id, sig) => base.getChannel(id, sig),
    deleteChannel: (id, sig) => isLive()
      ? base.deleteChannel(id, sig)
      : Promise.resolve({ ok: false, status: 0, error: UNAVAILABLE_OFFLINE, code: 'E_OFFLINE_ONE_WAY' }),
    async createChannel(input, sig) {
      if (sig?.aborted) return { ok: false, status: 0, error: 'Aborted', aborted: true };
      const withId: ChannelCreateInput = {
        name: normalizeChannelParam(input.name) || input.name,
        description: input.description ?? '',
        client_op_id: input.client_op_id || mintClientOpId(),
      };
      try {
        const { record } = await enqueueChannelCreate(state, withId, toNode);
        return { ok: true, status: 202, data: record };
      } catch (err) {
        return { ok: false, status: 0, error: err instanceof Error ? err.message : String(err) };
      }
    },
    async updateChannel(id, patch, sig) {
      if (sig?.aborted) return { ok: false, status: 0, error: 'Aborted', aborted: true };
      const oldId = normalizeChannelParam(id);
      const nextName = patch.name !== undefined ? normalizeChannelParam(patch.name) : oldId;
      const isRename = nextName !== oldId;
      const unsentCreate = peekOutboxSafe(state).find(
        (e) => isUnsent(e) && e.action?.payload['attempted'] !== true && entryCreatesChannel(e, oldId),
      );
      if (unsentCreate) {
        const desc = patch.description ?? asStr(unsentCreate.action?.payload['description']);
        const edited = await editUnsentChannelCreate(state, unsentCreate, oldId, nextName, desc, toNode);
        if (edited) return mkUpd(edited, oldId, isRename);
      }
      const client_op_id = patch.client_op_id || mintClientOpId();
      if (isRename) {
        if (!isLive()) return { ok: false, status: 0, error: 'Renaming a channel is unavailable offline.', code: 'E_OFFLINE_ONE_WAY' };
        return base.updateChannel(id, { ...patch, client_op_id }, sig);
      }
      try {
        const { record } = await enqueueChannelUpdate(state, oldId, {
          description: patch.description ?? '',
          ...(patch.expected_version !== undefined ? { expected_version: patch.expected_version } : {}),
          client_op_id,
        });
        return mkUpd(record, oldId, false);
      } catch (err) {
        return { ok: false, status: 0, error: err instanceof Error ? err.message : String(err) };
      }
    },
  };
}

export function mapChannelFailure<T>(res: Extract<ChannelsApiResult<T>, { ok: false }>): TransportCommitResult {
  if (res.status === 401) return { ok: false, kind: 'auth_required', message: res.error, sent: true };
  if (res.status === 403) return { ok: false, kind: 'permission', message: res.error };
  if (res.code === 'E_OP_UNKNOWN') return { ok: false, kind: 'unknown', code: res.code, message: res.error, sent: true };
  if (res.code === 'E_IDEMPOTENCY_MISMATCH') return { ok: false, kind: 'idempotency', code: res.code, message: res.error };
  if (res.status === 409) {
    return {
      ok: false,
      kind: 'precondition',
      code: res.code || 'E_CAS_CONFLICT',
      message: res.error,
      ...(res.serverVersion !== undefined ? { serverVersion: res.serverVersion } : {}),
    };
  }
  if (isRetryableHttpStatus(res.status)) {
    return {
      ok: false,
      kind: res.status === 0 ? 'network' : 'backend',
      message: res.error,
      sent: true,
      ...(res.code ? { code: res.code } : {}),
      ...(res.retryAfterMs !== undefined ? { retryAfterMs: res.retryAfterMs } : {}),
    };
  }
  return { ok: false, kind: 'validation', message: res.error, ...(res.code ? { code: res.code } : {}) };
}

/** Registers `channel.create` and `channel.update` executors on the unified `ui/core` outbox. */
export function registerChannelOutboxExecutors(opts: {
  readonly state: SwarmOutboxState;
  readonly api: ChannelsApiClient;
  readonly toNode: (rec: ChannelApiRecord) => NodeRecord | null;
  readonly registerActionExecutor?: (kind: string, fn: OutboxActionExecutor, sig?: AbortSignal) => () => void;
  readonly onCommitted?: (rec: ChannelApiRecord) => void;
  readonly signal?: AbortSignal;
}): () => void {
  const reg = opts.registerActionExecutor ?? opts.state.registerActionExecutor?.bind(opts.state);
  if (!reg) return () => {};
  const offCreate = reg(ACTION_CHANNEL_CREATE, async (entry, ctx) => {
    const p = entry.action?.payload;
    const name = normalizeChannelParam(asStr(p?.['name']));
    if (!name) return { ok: false, kind: 'validation', message: 'Invalid channel.create payload.' };
    const description = asStr(p?.['description']);
    const res = await opts.api.createChannel({ name, description, client_op_id: entry.clientOpId }, ctx.signal);
    if (ctx.signal.aborted) return { ok: false, kind: 'network', message: 'Request timed out', sent: true };
    if (!res.ok) return mapChannelFailure(res);
    opts.onCommitted?.(res.data);
    return {
      ok: true,
      headSeq: res.seq ?? 0,
      clientOpId: entry.clientOpId,
      ...(res.deduped !== undefined ? { deduped: res.deduped } : {}),
    };
  }, opts.signal);
  const offUpdate = reg(ACTION_CHANNEL_UPDATE, async (entry, ctx) => {
    const p = entry.action?.payload;
    const id = normalizeChannelParam(asStr(p?.['id']));
    if (!id) return { ok: false, kind: 'validation', message: 'Invalid channel.update payload.' };
    const description = asStr(p?.['description']);
    const expected_version = typeof p?.['expected_version'] === 'number' ? p['expected_version'] : undefined;
    const res = await opts.api.updateChannel(id, {
      description,
      ...(expected_version !== undefined ? { expected_version } : {}),
      client_op_id: entry.clientOpId,
    }, ctx.signal);
    if (ctx.signal.aborted) return { ok: false, kind: 'network', message: 'Request timed out', sent: true };
    if (!res.ok) {
      const mapped = mapChannelFailure(res);
      if (!mapped.ok && mapped.kind === 'precondition') {
        const cur = await opts.api.getChannel(id, ctx.signal).catch(() => null);
        if (cur?.ok) {
          const serverNode = opts.toNode(cur.data);
          return {
            ...mapped,
            ...(serverNode ? { serverNode, serverVersion: serverNode.version } : {}),
          };
        }
      }
      return mapped;
    }
    opts.onCommitted?.(res.data.channel);
    return {
      ok: true,
      headSeq: res.seq ?? 0,
      clientOpId: entry.clientOpId,
      ...(res.deduped !== undefined ? { deduped: res.deduped } : {}),
    };
  }, opts.signal);
  return () => { offCreate(); offUpdate(); };
}

/** Deterministic PK matching Rust `impromptu_swarm::read_marker_row_pk` (`rm:<utf8_len>:<principal>:<scope_key>`). */
export function readMarkerRowPk(principal: string, scopeKey: string): string {
  return `rm:${ENC.encode(principal).byteLength}:${principal}:${scopeKey}`;
}

function isValidReadMarkerScopeKey(raw: string): boolean {
  const s = raw.trim();
  return s.length > 0
    && !PROTO_KEYS.has(s)
    && !s.includes('://')
    && !BAD_SCOPE_RE.test(s)
    && ENC.encode(s).byteLength <= MAX_READ_MARKER_SCOPE_KEY_BYTES;
}

const channelReadScopeKey = (channelId: string): string => {
  const c = normalizeChannelParam(channelId);
  return !c || c === 'main' ? 'main' : `channel:${c}`;
};

const channelThreadsScopeKey = (channelId: string): string => {
  const c = normalizeChannelParam(channelId);
  return `threads:${c || 'main'}`;
};

const threadReadScopeKey = (rootId: string): string => `thread:${rootId.trim()}`;

const RM_MONO_SEQ_MAX = 1e11;
const serverSeededByStore = new WeakMap<ThreadReadStore, Map<string, number>>();
const sameRmSpace = (a: number, b: number): boolean =>
  a <= 0 || b <= 0 || (a >= RM_MONO_SEQ_MAX) === (b >= RM_MONO_SEQ_MAX);
const putMax = (m: Map<string, number>, k: string, v: number): void => {
  if (v > (m.get(k) ?? -1)) m.set(k, v);
};
const noteServerSeeded = (store: ThreadReadStore, k: string, v: number): void => {
  let m = serverSeededByStore.get(store);
  if (!m) { m = new Map(); serverSeededByStore.set(store, m); }
  putMax(m, k, v);
};
const firstStateSeq = (st: PersistedThreadReadState | null): number => {
  if (!st) return 0;
  if (st.b > 0) return st.b;
  for (const c of Object.values(st.t)) if (c.s > 0) return c.s;
  if (st.c) for (const c of Object.values(st.c)) if (c.s > 0) return c.s;
  return 0;
};
const minMapVal = (m: ReadonlyMap<string, number>): number => {
  let lo = Number.POSITIVE_INFINITY;
  for (const v of m.values()) if (v < lo) lo = v;
  return lo;
};

function clearReadStores(
  channelRead: ThreadReadStore,
  threadRead: ThreadReadStore,
  obState: Pick<SwarmOutboxState, 'local'> | null,
): void {
  serverSeededByStore.delete(channelRead);
  serverSeededByStore.delete(threadRead);
  if (obState) {
    try {
      const ls = obState.local<Record<string, JsonValue>>('persisted', READ_MARKERS_LOCAL_KEY, {});
      const cur = ls.peek();
      if (isObj(cur) && Object.keys(cur).length > 0) ls.value = {};
    } catch { /* tainted */ }
  }
  channelRead.restore(null);
  threadRead.restore(null);
}

function normalizeReadMarkerPrincipal(raw?: string): string {
  const p = formatHumanPrincipal(raw, raw).trim();
  const idx = p.indexOf(':');
  if (idx <= 0) return 'human:owner';
  const kind = p.slice(0, idx);
  const id = p.slice(idx + 1);
  if ((kind !== 'human' && kind !== 'agent') || !id || id.includes(':') || !isValidReadMarkerScopeKey(id)) {
    return 'human:owner';
  }
  return p;
}

/** Updates `local['swarm.read.v1']` monotonically and enqueues a coalesced `quiet` `ui_read_markers` `TablePut`. */
export async function enqueueReadMarker(
  state: Pick<SwarmOutboxState, 'outbox' | 'enqueue' | 'local'>,
  opts: {
    readonly principal?: string;
    readonly scopeKey: string;
    readonly lastReadSeq: number;
    readonly clientOpId?: string;
  },
): Promise<OutboxEntry | null> {
  const scopeKey = opts.scopeKey.trim();
  if (!isValidReadMarkerScopeKey(scopeKey)) return null;
  if (!Number.isFinite(opts.lastReadSeq) || opts.lastReadSeq < 0) return null;
  const incoming = Math.trunc(opts.lastReadSeq);
  if (!Number.isSafeInteger(incoming)) return null;
  const principal = normalizeReadMarkerPrincipal(opts.principal);
  const localSig = state.local<Record<string, JsonValue>>('persisted', READ_MARKERS_LOCAL_KEY, {});
  const curMap = localSig.peek();
  const prevRaw = isObj(curMap) && Object.hasOwn(curMap, scopeKey) ? curMap[scopeKey] : undefined;
  const prevLocal = typeof prevRaw === 'number' && Number.isSafeInteger(prevRaw) && prevRaw >= 0 ? prevRaw : -1;
  const coalesceKey = `read:${scopeKey}`;
  let prevQueued = -1;
  for (const e of peekOutboxSafe(state as AnyState)) {
    if (e.coalesceKey !== coalesceKey || e.status === 'acked') continue;
    const op = e.ops[0];
    const v = op && 'TablePut' in op ? op.TablePut.values['last_read_seq'] : undefined;
    if (typeof v === 'number' && Number.isSafeInteger(v) && v > prevQueued) prevQueued = v;
  }
  if (incoming <= prevLocal && incoming <= prevQueued) return null;
  if (incoming <= prevLocal && prevQueued < 0) return null;
  const nextSeq = Math.max(incoming, prevLocal, prevQueued);
  if (nextSeq > prevLocal) {
    localSig.value = { ...(isObj(curMap) ? curMap : {}), [scopeKey]: nextSeq };
  }
  const pk = readMarkerRowPk(principal, scopeKey);
  return state.enqueue({
    clientOpId: opts.clientOpId || mintClientOpId(),
    door: 'two-way',
    preconditions: [],
    mergePolicy: 'monotonic',
    coalesceKey,
    quiet: true,
    ops: [{
      TablePut: {
        table: TABLE_UI_READ_MARKERS,
        pk,
        values: { id: pk, principal, scope_key: scopeKey, last_read_seq: nextSeq },
        silent: true,
      },
    }],
  });
}

/** Syncs post-hydration per-channel/per-thread read-cursor advances to `swarm.read.v1` and `ui_read_markers`. */
export function attachReadMarkerSync(opts: {
  readonly state: SwarmOutboxState;
  readonly channelRead: ThreadReadStore;
  readonly threadRead: ThreadReadStore;
  readonly getViewerUserName?: () => string;
  readonly signal: AbortSignal;
}): void {
  if (opts.signal.aborted) return;
  const watch = (store: ThreadReadStore, isChannel: boolean): void => {
    let seededSid: string | null = null;
    let seededUid = '';
    let prevBase = -1;
    const seen = new Map<string, number>();
    const collect = (st: PersistedThreadReadState): Array<[string, number]> => {
      const out: Array<[string, number]> = [];
      for (const [k, cur] of Object.entries(st.t)) {
        if (cur && Number.isFinite(cur.s) && cur.s >= 0) {
          out.push([isChannel ? channelReadScopeKey(k) : threadReadScopeKey(k), Math.trunc(cur.s)]);
        }
      }
      if (st.c) {
        for (const [k, cur] of Object.entries(st.c)) {
          if (cur && Number.isFinite(cur.s) && cur.s >= 0) {
            out.push([isChannel ? channelReadScopeKey(k) : channelThreadsScopeKey(k), Math.trunc(cur.s)]);
          }
        }
      }
      return out;
    };
    effect(() => {
      const st = store.state.value;
      if (opts.signal.aborted) return;
      if (!st) {
        seededSid = null;
        seededUid = '';
        prevBase = -1;
        seen.clear();
        serverSeededByStore.delete(store);
        return;
      }
      untrack(() => {
        const entries = collect(st);
        const base = Number.isFinite(st.b) && st.b >= 0 ? Math.trunc(st.b) : -1;
        const uid = st.uid ?? '';
        if (seededSid !== st.sid || (seededUid && uid && seededUid !== uid)) {
          seededSid = st.sid;
          seededUid = uid;
          prevBase = base;
          seen.clear();
          serverSeededByStore.delete(store);
          for (const [k, s] of entries) seen.set(k, Math.max(seen.get(k) ?? -1, s));
          if (isChannel && base >= 0) seen.set('main', Math.max(seen.get('main') ?? -1, base));
          return;
        }
        if (!seededUid && uid) seededUid = uid;
        if (isChannel && base > prevBase) {
          entries.push(['main', base]);
          prevBase = base;
        }
        const srv = serverSeededByStore.get(store);
        const principal = opts.getViewerUserName?.();
        for (const [scopeKey, s] of entries) {
          const prevSeen = seen.get(scopeKey) ?? 0;
          const prev = Math.max(prevSeen, srv?.get(scopeKey) ?? 0);
          if (s <= 0 || s <= prev) {
            if (s > prevSeen) seen.set(scopeKey, s);
            continue;
          }
          seen.set(scopeKey, s);
          void enqueueReadMarker(opts.state, {
            ...(principal ? { principal } : {}),
            scopeKey,
            lastReadSeq: s,
          }).catch(() => undefined);
        }
      });
    }, { signal: opts.signal, lane: 'P0' });
  };
  watch(opts.channelRead, true);
  watch(opts.threadRead, false);
}

export interface MergeServerReadMarkersOptions {
  readonly bus?: object;
  readonly state?: Pick<SwarmOutboxState, 'local'>;
  readonly channelRead: ThreadReadStore;
  readonly threadRead: ThreadReadStore;
  readonly markers?: Readonly<Record<string, number>>;
  readonly storeId: string;
  readonly storeUid?: string;
  readonly channel?: string;
  readonly refSeq?: number;
  readonly fromCache?: boolean;
  readonly onReset?: () => void;
}

/** Monotonically merges caller-scoped server `ui_read_markers` without rewinding local state or echoing commits. */
export function mergeServerReadMarkers(opts: MergeServerReadMarkersOptions): boolean {
  const { channelRead, threadRead, markers } = opts;
  const sid = opts.storeId.trim() || 'default';
  const uid = opts.storeUid?.trim() || undefined;
  const fromCache = opts.fromCache === true;
  const obState = opts.state ?? (opts.bus ? getSwarmOutboxState(opts.bus) : null);
  let chCur = channelRead.state.peek();
  let thCur = threadRead.state.peek();
  const mismatch = (chCur !== null && chCur.sid !== sid)
    || (thCur !== null && thCur.sid !== sid)
    || Boolean(uid && ((chCur?.uid && chCur.uid !== uid) || (thCur?.uid && thCur.uid !== uid)));
  if (mismatch && fromCache) return false;

  let changed = false;
  batch(() => {
    if (mismatch) {
      opts.onReset?.();
      clearReadStores(channelRead, threadRead, obState);
      chCur = null;
      thCur = null;
      changed = true;
    }
    if (!markers) return;
    const rawRef = typeof opts.refSeq === 'number' && Number.isFinite(opts.refSeq) && opts.refSeq > 0 ? opts.refSeq : 0;
    const ref = rawRef || firstStateSeq(chCur) || firstStateSeq(thCur);
    const chRef = chCur?.b ?? 0;
    const thRef = thCur?.b ?? 0;
    const chFloors = new Map<string, number>();
    const thChFloors = new Map<string, number>();
    const thFloors = new Map<string, number>();
    const localUp = new Map<string, number>();

    for (const k of Object.keys(markers)) {
      if (!isValidReadMarkerScopeKey(k)) continue;
      const v = markers[k];
      if (typeof v !== 'number' || !Number.isSafeInteger(v) || v <= 0 || !sameRmSpace(ref, v)) continue;
      if (k === 'main' || k.startsWith('channel:')) {
        const ch = k === 'main' ? 'main' : normalizeChannelParam(k);
        if (!ch || PROTO_KEYS.has(ch) || !sameRmSpace(chRef, v)) continue;
        putMax(chFloors, ch, v);
        putMax(localUp, channelReadScopeKey(ch), v);
      } else if (k.startsWith('threads:')) {
        const ch = normalizeChannelParam(k.slice(8));
        if (!ch || PROTO_KEYS.has(ch) || !sameRmSpace(thRef, v)) continue;
        putMax(thChFloors, ch, v);
        putMax(localUp, channelThreadsScopeKey(ch), v);
      } else if (k.startsWith('thread:')) {
        const tid = k.slice(7).trim();
        if (!tid || PROTO_KEYS.has(tid) || !sameRmSpace(thRef, v)) continue;
        putMax(thFloors, tid, v);
        putMax(localUp, threadReadScopeKey(tid), v);
      }
    }

    // Recover legacy per-channel thread floors when local read state is missing or wiped to `b: 0`
    // and behind the server channel cursor (without clobbering passive-scroll reloads or `threads:<ch>`).
    for (const [ch, s] of chFloors) {
      if (thChFloors.has(ch) || !sameRmSpace(thRef, s)) continue;
      const thWiped = !thCur || (thCur.b === 0 && !(thCur.c && Object.hasOwn(thCur.c, ch)));
      const chBehind = !chCur || (chCur.b === 0 && (channelRead.cursorFor(ch)?.s ?? 0) < s);
      if (thWiped && chBehind) thChFloors.set(ch, s);
    }

    if (!chFloors.size && !thChFloors.size && !thFloors.size) return;

    const activeCh = normalizeChannelParam(opts.channel) || 'main';
    const chInit = !chCur && chFloors.has(activeCh) ? minMapVal(chFloors) : undefined;
    const thInit = !thCur && thChFloors.has(activeCh) ? minMapVal(thChFloors) : undefined;

    for (const [ch, s] of chFloors) noteServerSeeded(channelRead, channelReadScopeKey(ch), s);
    if (chInit !== undefined) noteServerSeeded(channelRead, 'main', chInit);
    for (const [ch, s] of thChFloors) noteServerSeeded(threadRead, channelThreadsScopeKey(ch), s);
    for (const [tid, s] of thFloors) noteServerSeeded(threadRead, threadReadScopeKey(tid), s);

    if (obState && localUp.size > 0) {
      try {
        const ls = obState.local<Record<string, JsonValue>>('persisted', READ_MARKERS_LOCAL_KEY, {});
        const cur = ls.peek();
        const base = isObj(cur) ? cur : {};
        let next: Record<string, JsonValue> | null = null;
        for (const [k, s] of localUp) {
          const prev = Object.hasOwn(base, k) && typeof base[k] === 'number' ? base[k] as number : -1;
          if (s > prev) (next ??= { ...base })[k] = s;
        }
        if (next) ls.value = next;
      } catch { /* tainted */ }
    }

    if (chFloors.size > 0) {
      const prevB = chCur?.b ?? -1;
      if (channelRead.mergeFloors({
        storeId: sid,
        ...(uid ? { storeUid: uid } : {}),
        ...(chInit !== undefined ? { initBase: chInit } : {}),
        threads: chFloors,
      })) {
        changed = true;
        const afterB = channelRead.state.peek()?.b ?? -1;
        if (afterB > prevB) noteServerSeeded(channelRead, 'main', Math.trunc(afterB));
      }
    }
    if (thFloors.size > 0 || thChFloors.size > 0) {
      if (threadRead.mergeFloors({
        storeId: sid,
        ...(uid ? { storeUid: uid } : {}),
        ...(thInit !== undefined ? { initBase: thInit } : {}),
        ...(thFloors.size > 0 ? { threads: thFloors } : {}),
        ...(thChFloors.size > 0 ? { channels: thChFloors } : {}),
      })) changed = true;
    }
  });
  return changed;
}

export interface BindReadStoreResetOptions {
  readonly bus?: { readonly liveStoreResetGen?: ReadonlySignal<number> };
  readonly state?: Pick<SwarmOutboxState, 'local'>;
  readonly channelRead: ThreadReadStore;
  readonly threadRead: ThreadReadStore;
  readonly sync?: ReadonlySignal<{ readonly storeId?: string }>;
  readonly getViewer?: () => string;
  readonly getPartition?: () => Partial<SwarmCachePartition> | undefined;
  readonly onReset?: () => void;
  readonly signal: AbortSignal;
}

/** Wipes read stores and `swarm.read.v1` on `store_changed`, store/principal switch, or sign-out purge. */
export function bindReadStoreReset(opts: BindReadStoreResetOptions): void {
  const { signal: sig } = opts;
  if (sig.aborted) return;
  const normViewer = (raw?: string): string => {
    const h = normalizeUserHandle(raw ?? '');
    return h && !isGenericHumanHandle(h) ? h : '';
  };
  let prevPart: SwarmCachePartition | null = null;
  let prevHadCache = false;
  let prevViewer = '';
  let prevResetGen: number | null = null;
  const wipe = (): void => {
    if (sig.aborted) return;
    untrack(() => batch(() => {
      opts.onReset?.();
      clearReadStores(opts.channelRead, opts.threadRead, opts.state ?? (opts.bus ? getSwarmOutboxState(opts.bus) : null));
    }));
  };
  onCrossTabPurge((target) => {
    const hit = target === null
      || (typeof target === 'string' && (!prevPart?.dbName || prevPart.dbName === target))
      || (typeof target === 'object' && (!prevPart || target.instanceId === prevPart.instanceId));
    if (hit) wipe();
  }, sig);
  effect(() => {
    const sid = opts.sync?.value?.storeId?.trim() || 'default';
    const cache = getSharedOfflineCache();
    const part = resolveSwarmPartition(cache, sid, opts.getPartition?.());
    const viewer = normViewer(opts.getViewer?.());
    const rGen = opts.bus?.liveStoreResetGen?.value ?? 0;
    const compareCache = prevHadCache || !cache;
    const partChanged = prevPart !== null && (
      prevPart.storeId !== part.storeId
      || (compareCache && (prevPart.instanceId !== part.instanceId || prevPart.principalHash !== part.principalHash))
    );
    const viewerChanged = Boolean(prevViewer && viewer && prevViewer !== viewer);
    const storeReset = prevResetGen !== null && rGen !== prevResetGen;
    prevPart = part;
    prevHadCache = cache !== null;
    if (viewer) prevViewer = viewer;
    prevResetGen = rGen;
    if (partChanged || viewerChanged || storeReset) wipe();
  }, { signal: sig, lane: 'P0' });
}

export function isUnsentQueuedChannel(state: SwarmOutboxState | null, channelId: string): boolean {
  if (!state) return false;
  const id = normalizeChannelParam(channelId);
  return peekOutboxSafe(state).some((e) => isUnsent(e) && e.action?.payload['attempted'] !== true && entryCreatesChannel(e, id));
}

export function getChannelPendingLabel(state: SwarmOutboxState | null, channelId: string): string {
  if (!state) return '';
  const id = normalizeChannelParam(channelId);
  const list = peekOutboxSafe(state);
  let hit: OutboxEntry | null = null;
  let parked = false;
  let parkedIds: ReadonlySet<string> | null = null;
  for (const e of list) {
    if (e.status === 'acked') continue;
    if (entryCreatesChannel(e, id) || (e.action?.kind === ACTION_CHANNEL_UPDATE && normalizeChannelParam(asStr(e.action.payload['id'])) === id)) {
      if (e.status === 'queued' && (parkedIds ??= collectParkedOpIds(list)).has(e.clientOpId)) parked = true;
      hit = e;
      if (e.status === 'conflict' || e.status === 'unknown' || e.status === 'failed') break;
    }
  }
  return hit
    ? formatPendingBadge(hit.status, {
        offline: isSwarmSyncOffline(state.sync.peek()),
        attempts: parked ? 1 : hit.attempts,
        needsProbe: hit.needsProbe,
      }).label
    : '';
}

export function collectPendingReactionStates(state: AnyState, track: boolean, bus?: object): ReadonlyMap<string, CommitBadge> {
  const out = new Map<string, CommitBadge>();
  let list: readonly OutboxEntry[] | null = null;
  let syncSrc: AnyState | SwarmOutboxState = state;
  try {
    const sig = (state as Partial<FullUiState>).outbox;
    const raw = sig ? (track ? sig.value : sig.peek()) : null;
    if (Array.isArray(raw)) list = raw;
  } catch { /* guarded state */ }
  if (!list && bus) {
    const bound = busOutboxStates.get(bus);
    if (bound && bound !== state) {
      try {
        const raw = track ? bound.outbox.value : bound.outbox.peek();
        if (Array.isArray(raw)) { list = raw; syncSrc = bound; }
      } catch { /* ignore */ }
    }
  }
  if (list && list.length > 0) {
    const offline = isSwarmSyncOffline(track ? syncSrc.sync?.value : syncSrc.sync?.peek());
    let parkedIds: ReadonlySet<string> | null = null;
    for (const e of list) {
      if (e.status === 'acked' || !e.coalesceKey?.startsWith('rx:')) continue;
      const prev = out.get(e.coalesceKey);
      if (prev?.state === 'review') continue;
      const next = formatPendingBadge(e.status, {
        offline,
        attempts: prev?.state === 'queued' || (e.status === 'queued' && (parkedIds ??= collectParkedOpIds(list)).has(e.clientOpId)) ? 1 : e.attempts,
        needsProbe: e.needsProbe,
      });
      out.set(e.coalesceKey, next);
    }
  }
  return out;
}

export function collectPendingReactionKeys(state: AnyState, track: boolean): ReadonlySet<string> {
  return new Set(collectPendingReactionStates(state, track).keys());
}

function chIsObj(v: unknown): v is Record<string, unknown> {
  return Boolean(v) && typeof v === 'object' && !Array.isArray(v);
}

function chAsNum(v: unknown, fallback: number): number {
  return typeof v === 'number' && Number.isFinite(v) ? v : fallback;
}

function chAsStr(v: unknown): string {
  return typeof v === 'string' ? v.trim() : '';
}

function parseChannelRecord(raw: unknown): ChannelApiRecord | null {
  if (!chIsObj(raw)) return null;
  const id = normalizeChannelParam(chAsStr(raw['id']));
  if (!id) return null;
  const srcRaw = raw['source'];
  const source: ChannelApiRecord['source'] =
    srcRaw === 'builtin' || srcRaw === 'plugin' || srcRaw === 'user' ? srcRaw : 'user';
  const createdBy = chAsStr(raw['created_by']);
  const renamedFrom = chAsStr(raw['renamed_from']);
  const out: Record<string, unknown> = {
    id,
    label: chAsStr(raw['label']) || id,
    description: chAsStr(raw['description']),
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
          previous_id: normalizeChannelParam(chAsStr(r.data['previous_id'])) || normalizeChannelParam(id),
          renamed: r.data['renamed'] === true,
          changed: r.data['changed'] === true,
          migrated_messages: chAsNum(r.data['migrated_messages'], 0),
          migrated_tasks: chAsNum(r.data['migrated_tasks'], 0),
          migrated_subscriptions: chAsNum(r.data['migrated_subscriptions'], 0),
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
          id: normalizeChannelParam(chAsStr(r.data['id'])) || normalizeChannelParam(id),
          deleted: r.data['deleted'] === true,
          moved_messages: chAsNum(r.data['moved_messages'], 0),
          moved_tasks: chAsNum(r.data['moved_tasks'], 0),
          removed_subscriptions: chAsNum(r.data['removed_subscriptions'], 0),
        },
      };
    },
  };
}

export const CHAT_SEARCH_TAGS: readonly PageSearchTag[] = Object.freeze([
  { tag: 'unread', description: 'Unread messages or replies', icon: UNREAD_BADGE_ICON, alwaysShow: true },
  { tag: 'working', description: 'Active agent turn or linked work', icon: 'bot', alwaysShow: true },
  { tag: 'waiting:me', description: 'Waiting on you', icon: 'hourglass', alwaysShow: true },
  { tag: 'waiting', description: 'Has active wait', icon: 'hourglass' },
  { tag: 'mention', description: 'Mentions you', icon: MENTION_BADGE_ICON, alwaysShow: true },
  { tag: 'attachment', description: 'Has attachment', icon: 'paperclip', alwaysShow: true },
]);

/** Builds the `<imp-filter-box>` shortcut descriptors for Chat in `waiting > mention > unread` order. */
export function buildChatFilterShortcuts(
  active: ChatFilterShortcuts,
  counts?: { readonly unread?: number; readonly mentions?: number; readonly working?: number; readonly waiting?: number },
): readonly FilterBoxShortcut[] {
  return ([
    ['waiting', 'Waiting on me', WAITING_BADGE_ICON],
    ['mentions', 'Mentions', MENTION_BADGE_ICON],
    ['unread', 'Unread', UNREAD_BADGE_ICON],
    ['working', 'Working', 'bot'],
  ] as const).map(([id, label, icon]) => {
    const count = counts?.[id] ?? 0;
    return { id, label, icon, active: active[id], ...(count > 0 ? { count } : {}) };
  });
}

/** Keeps `swarm.feed`'s docked `<imp-filter-box>` collapsed in `workbench.shell` (omnibox `?` owns search/filter UI). */
export function makeFeedTopbarSync(
  opts: {
    readonly wrap: HTMLElement;
    readonly bar: HTMLElement;
    readonly filterBox: FilterBoxDisclosureTarget & { readonly id?: string };
    readonly signal: AbortSignal;
    readonly isActive: () => boolean;
  },
  makeDisclosure: typeof createFilterBoxDisclosure,
): {
  readonly sync: (state: {
    readonly inChat: boolean;
    readonly hasFilter: boolean;
    readonly hasUnread: boolean;
  }) => boolean;
  readonly reset: () => void;
  readonly dismiss: (expectActive?: boolean) => void;
} {
  const { wrap, bar, filterBox, signal: sig } = opts;
  let lastSig = '';
  const disclosure = makeDisclosure(filterBox, {
    signal: sig,
    isActive: opts.isActive,
    isAlwaysOpen: () => false,
    isVisible: () => !bar.hidden,
  });
  const dispatch = (sigKey: string, detail: Record<string, unknown>): void => {
    if (sigKey === lastSig) return;
    lastSig = sigKey;
    wrap.dispatchEvent(new CustomEvent('imp-workbench-view-actions', { bubbles: true, detail }));
  };
  return {
    sync({ inChat, hasFilter, hasUnread }): boolean {
      const inShell = Boolean(wrap.closest('[data-widget="workbench.shell"]'));
      wrap.dataset['inShell'] = inShell ? 'true' : 'false';
      if (!inChat) {
        disclosure.reset();
        untrack(() => disclosure.sync(false, false));
        bar.hidden = true;
        if (inShell) dispatch('C', { view: 'chat', signal: sig, actions: [], tabs: null });
        return false;
      }
      // In shell, omnibox `?` page search owns the filter UI; keep the docked bar collapsed.
      const showFilter = disclosure.sync(!inShell && hasFilter, false);
      bar.hidden = !showFilter && (inShell || !hasUnread);
      if (inShell) dispatch('C', { view: 'chat', signal: sig, actions: [], tabs: null });
      return showFilter;
    },
    reset: () => disclosure.reset(),
    dismiss: (expectActive) => disclosure.dismiss(expectActive),
  };
}

type AudienceMod = typeof import('./composer_audience.js');
type AudienceUiState = MountUiState | FullUiState;

/** Fast eager check for `>= 2` distinct humans so single-human sessions keep `composer_audience.js` unloaded. */
function hasMultiHuman(
  actors: readonly NodeRecord[],
  msgs: readonly GraphMessage[],
  selfId: string,
): boolean {
  const seen = new Set<string>();
  const add = (raw: string, skipOwner?: boolean): boolean => {
    const h = raw.replace(/^human:/i, '').trim().toLowerCase();
    return Boolean(h && (!skipOwner || h !== 'owner') && seen.add(h).size > 1);
  };
  add(selfId, true);
  return actors.some((n) => !n.deleted && (n.id.startsWith('human:') || n.tags.includes('human')) && add(n.id))
    || msgs.some((m) => m.authorKind === 'human' && add(m.author));
}

export interface AudienceSendScope {
  readonly channel?: string;
  readonly threadId?: string;
  readonly isBranch?: boolean;
}

export type FeedAudienceSendResolver = (
  state: AudienceUiState,
  rawAudience: unknown,
  text: string,
  actors: readonly NodeRecord[],
  scope?: AudienceSendScope,
) => Promise<AudienceUiState | null> | null;

const defaultAudienceLoad = (): Promise<AudienceMod> => import('./composer_audience.js');
const audModCache = new WeakMap<() => Promise<AudienceMod>, Promise<AudienceMod>>();
const busFeedAudience = new WeakMap<object, FeedAudienceSendResolver>();

const loadAudienceMod = (load: () => Promise<AudienceMod> = defaultAudienceLoad): Promise<AudienceMod> => {
  let p = audModCache.get(load);
  if (!p) {
    p = load().catch((e) => {
      if (audModCache.get(load) === p) audModCache.delete(load);
      throw e;
    });
    audModCache.set(load, p);
  }
  return p;
};

const normAud = (raw: unknown): 'people' | 'agent' | null => {
  if (typeof raw !== 'string') return null;
  const v = raw.trim().toLowerCase();
  return v === 'people' || v === 'humans' || v === 'side_chat' ? 'people' : v === 'agent' ? 'agent' : null;
};
const normAudCh = (ch?: string): string => ch?.trim().toLowerCase() || 'main';
const normAudTid = (tid?: string): string => tid?.trim() || '';

/** Lazily mounts `composer_audience.js` on multi-human feeds and resolves per-send audience wrapping. */
export function bindFeedAudience(
  host: HTMLElement,
  sig: AbortSignal,
  read: () => ComposerAudienceSyncContext,
  owner?: BoundaryOwner,
  load: () => Promise<AudienceMod> = defaultAudienceLoad,
  bus?: object | null,
): FeedAudienceSendResolver {
  let ctrl: ComposerAudienceController | null = null;
  let curCh = 'main';
  let curTid = '';
  const loadMod = (): Promise<AudienceMod> => loadAudienceMod(load);
  effect(() => {
    const c = read();
    curCh = normAudCh(c.channel);
    curTid = normAudTid(c.threadId);
    if (ctrl) { ctrl.sync(c); return; }
    if (!hasMultiHuman(c.actors, c.messages, c.selfId)) return;
    void loadMod().then((m) => {
      if (!sig.aborted) {
        const latest = untrack(read);
        curCh = normAudCh(latest.channel);
        curTid = normAudTid(latest.threadId);
        ctrl = m.syncAudience(ctrl, host, sig, latest);
      }
    }, () => {});
  }, owner ? { signal: sig, owner } : { signal: sig });
  const resolve: FeedAudienceSendResolver = (state, rawAudience, text, actors, scope) => {
    const explicit = normAud(rawAudience);
    if (explicit === 'agent') return null;
    if (explicit !== 'people') {
      if (sig.aborted || scope?.isBranch || ctrl?.audience() !== 'people') return null;
      if (scope && (scope.channel !== undefined || scope.threadId !== undefined)) {
        if (normAudCh(scope.channel) !== curCh || normAudTid(scope.threadId) !== curTid) return null;
      }
    }
    return loadMod().then((m) => m.peopleSendState(state, rawAudience, ctrl, text, actors));
  };
  if (bus && !sig.aborted) {
    busFeedAudience.set(bus, resolve);
    sig.addEventListener('abort', () => {
      if (busFeedAudience.get(bus) === resolve) busFeedAudience.delete(bus);
    }, { once: true });
  }
  return resolve;
}

/** Resolves audience wrapping for global `swarm.message.send` using explicit `rawAudience` or the active `bus` feed toggle. */
export function resolveSwarmAudienceSend(
  bus: object | null | undefined,
  state: AudienceUiState,
  rawAudience: unknown,
  text: string,
  actors: readonly NodeRecord[],
  scope?: AudienceSendScope,
  load: () => Promise<AudienceMod> = defaultAudienceLoad,
): Promise<AudienceUiState | null> | null {
  const active = bus ? busFeedAudience.get(bus) : undefined;
  if (active && load === defaultAudienceLoad) return active(state, rawAudience, text, actors, scope);
  const explicit = normAud(rawAudience);
  if (explicit === 'agent') return null;
  if (explicit === 'people') {
    return loadAudienceMod(load).then((m) => m.peopleSendState(state, rawAudience, null, text, actors));
  }
  return active ? active(state, rawAudience, text, actors, scope) : null;
}
