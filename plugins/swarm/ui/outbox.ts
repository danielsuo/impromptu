// Unified causal outbox helpers for swarm messages, reactions, channels & read markers (specs/offline.md §5.2, M2.3-M2.4).

import { type ImpClient, createImpClient, getDefaultImpClient } from '@imp/core/client.js';
import { mintClientOpId } from '@imp/core/dispatch.js';
import type { UiState as MountUiState } from '@imp/core/mount.js';
import { effect, untrack } from '@imp/core/reactive.js';
import type {
  CommitOp,
  EditQueuedPatch,
  EditQueuedResult,
  JsonObject,
  JsonValue,
  MutateInput,
  NodeRecord,
  OutboxActionExecutor,
  OutboxEntry,
  TransportCommitResult,
  UiState as FullUiState,
} from '@imp/core/state.js';
import type {
  ChannelApiRecord,
  ChannelCreateInput,
  ChannelUpdatePayload,
  ChannelsApiClient,
  ChannelsApiResult,
} from './channel_crud.js';
import { normalizeChannelParam } from './channel_mute.js';
import type { PersistedThreadReadState, ThreadReadStore } from './message_status.js';
import { formatHumanPrincipal } from './tokens.js';

export const ACTION_BLOB_UPLOAD = 'blob.upload' as const;
export const ACTION_CHANNEL_CREATE = 'channel.create' as const;
export const ACTION_CHANNEL_UPDATE = 'channel.update' as const;
export const TABLE_UI_READ_MARKERS = 'ui_read_markers' as const;
export const READ_MARKERS_LOCAL_KEY = 'swarm.read.v1' as const;
export const MAX_READ_MARKER_SCOPE_KEY_BYTES = 256;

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
  registerActionExecutor?(kind: string, fn: OutboxActionExecutor, signal?: AbortSignal): () => void;
  local: FullUiState['local'];
  node?: FullUiState['node'];
}

const busOutboxStates = new WeakMap<object, SwarmOutboxState>();

const isObj = (v: unknown): v is Record<string, unknown> =>
  typeof v === 'object' && v !== null && !Array.isArray(v);
const asStr = (v: unknown): string => (typeof v === 'string' ? v : '');
const isPending = (status: string): boolean => status === 'queued' || status === 'inflight';
const isUnsent = (e: OutboxEntry): boolean => e.status === 'queued' && e.attempts === 0;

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

export function peekOutboxSafe(state: AnyState | SwarmOutboxState, bus?: object): readonly OutboxEntry[] {
  return peekOutboxOrNull(state, bus) ?? [];
}

export function isPolicyDenial(err: unknown): boolean {
  if (!isObj(err)) return false;
  const code = err['code'];
  if (typeof code === 'string' && POLICY_CODES.has(code)) return true;
  const msg = err['message'];
  return typeof msg === 'string' && [...POLICY_CODES].some((c) => msg.includes(c));
}

export function parseRetryAfterMs(raw: string | null | undefined, nowMs = Date.now()): number | undefined {
  const s = (raw ?? '').trim();
  if (!s) return undefined;
  const ms = /^\d+(?:\.\d+)?$/.test(s) ? Number(s) * 1_000 : Date.parse(s) - nowMs;
  return Number.isFinite(ms) ? Math.max(250, Math.min(300_000, Math.round(ms))) : undefined;
}

export function isRetryableHttpStatus(status: number): boolean {
  return status === 0 || status === 202 || status === 408 || status === 429 || status >= 500;
}

function entryCreatesNode(e: OutboxEntry, nodeId: string): boolean {
  if (e.ops.some((op) => 'PutNode' in op && op.PutNode.id === nodeId)) return true;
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
        || (e.status === 'queued' && (e.attempts > 0 || e.dependsOn.length > 0))),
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
 * Submits a message `MutateInput`: when offline, persists via same-frame `state.enqueue()` (rolling back
 * on IDB/policy failure) and observes settlement asynchronously; when live, awaits `state.mutate()`.
 */
export async function submitSwarmMessageTx(opts: {
  readonly state: AnyState;
  readonly bus?: object;
  readonly tx: MutateInput;
  readonly placeholder: OutboxEntry;
  readonly onSettled: (entry: OutboxEntry, removed?: boolean) => void;
  readonly onRollback: () => void;
}): Promise<OutboxEntry> {
  const { state, bus, tx, placeholder, onSettled, onRollback } = opts;
  const full = state as FullUiState;
  const isOffline = state.sync !== undefined && state.sync.peek().phase !== 'live';
  const onReject = (err: unknown): OutboxEntry => {
    if (isPolicyDenial(err)) {
      onRollback();
      throw err;
    }
    if (isObj(err) && err['code'] === 'E_DISPOSED') return placeholder;
    const failed: OutboxEntry = {
      ...placeholder,
      status: 'failed',
      attempts: 1,
      error: { kind: 'backend', message: err instanceof Error ? err.message : String(err) },
    };
    onSettled(failed);
    return failed;
  };

  if (isOffline && typeof full.enqueue === 'function') {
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
      if (snap === null ? state.sync?.peek().phase !== 'live' : Boolean(still && isPending(still.status))) {
        void attachSettlement(full, { ...tx, clientOpId: queued.clientOpId }, queued, onSettled, onReject, bus)
          .catch(() => undefined);
      } else if (still) {
        onSettled(still);
      } else if (snap !== null) {
        onSettled({ ...queued, status: 'acked' }, true);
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
export function buildReactionTx(
  state: AnyState,
  msgId: string,
  reactionKey: string,
  ops: readonly CommitOp[],
  createdAt = Date.now(),
): MutateInput {
  const clientOpId = mintClientOpId(createdAt);
  const coalesceKey = reactionCoalesceKey(msgId, reactionKey);
  const deps = new Set<string>();
  for (const e of peekOutboxSafe(state)) {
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
  readonly msgId: string;
  readonly reactionKey: string;
  readonly ops: readonly CommitOp[];
  readonly createdAt: number;
  readonly onAcked: (res: unknown) => void;
  readonly onFailed: () => void;
  readonly onEnqueued?: () => void;
}): Promise<boolean> {
  const full = opts.state as FullUiState;
  const tx = buildReactionTx(opts.state, opts.msgId, opts.reactionKey, opts.ops, opts.createdAt);
  const clientOpId = tx.clientOpId!;
  const isOffline = opts.state.sync !== undefined && opts.state.sync.peek().phase !== 'live';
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

  if (isOffline && typeof full.enqueue === 'function') {
    try {
      const queued = await full.enqueue(tx);
      opts.onEnqueued?.();
      const status = isObj(queued) && 'status' in queued ? String(queued['status']) : 'queued';
      if (status === 'acked') {
        opts.onAcked(queued);
        return true;
      }
      if (isPending(status)) {
        const qid = queued.clientOpId || clientOpId;
        const snap = peekOutboxOrNull(opts.state);
        const still = snap?.find((e) => e.clientOpId === qid);
        if (snap === null ? opts.state.sync?.peek().phase !== 'live' : Boolean(still && isPending(still.status))) {
          void callMutateSync(full, { ...tx, clientOpId: qid })
            .then(handleTerminal, (err: unknown) => {
              if (!(isObj(err) && err['code'] === 'E_DISPOSED')) opts.onFailed();
            });
        } else if (still) {
          return await handleTerminal(still);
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
    const fn = cl.fetch.bind(cl);
    let res: Response;
    try {
      res = await fn(url, {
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
    } catch (err) {
      const aborted = err instanceof Error && err.name === 'AbortError';
      const error = aborted
        ? 'Request cancelled.'
        : (err instanceof Error && err.message ? err.message : 'Network request failed.');
      return { ok: false, status: 0, error, ...(aborted && { aborted: true }) };
    }
    const retryAfterMs = parseRetryAfterMs(res.headers.get('retry-after'));
    let text = '';
    let parsed: unknown = null;
    try {
      text = await res.text();
      if (text) parsed = JSON.parse(text);
    } catch {
      parsed = null;
    }
    const obj = isObj(parsed) ? parsed : null;
    const code = obj ? asStr(obj['code']) : '';
    if (res.status === 202) {
      return {
        ok: false,
        status: 202,
        error: 'Channel request pending.',
        ...(code && { code }),
        ...(retryAfterMs !== undefined && { retryAfterMs }),
      };
    }
    if (!res.ok) {
      const error = (obj && (asStr(obj['error']) || asStr(obj['message'])))
        || text.trim()
        || `Request failed (${res.status}).`;
      const sv = obj && typeof obj['server_version'] === 'number' ? obj['server_version'] : undefined;
      return {
        ok: false,
        status: res.status,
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
      status: res.status,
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

export async function enqueueChannelCreate(
  state: SwarmOutboxState,
  input: ChannelCreateInput,
  toNode: (rec: ChannelApiRecord) => NodeRecord | null,
  opts?: { readonly attemptedLive?: boolean },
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
    action: {
      kind: ACTION_CHANNEL_CREATE,
      payload: { name, description, ...(opts?.attemptedLive ? { attempted: true } : {}) },
    },
    label: `Create #${name}`.slice(0, 60),
  });
  return { entry, record };
}

export async function enqueueChannelUpdate(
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
    label: `Update #${normId}`.slice(0, 60),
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
    label: `Create #${newId}`.slice(0, 60),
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
  const isLive = (): boolean => state.sync.peek().phase === 'live';
  const mkUpd = (channel: ChannelApiRecord, previous_id: string, renamed: boolean): ChannelsApiResult<ChannelUpdatePayload> => ({
    ok: true,
    status: 202,
    data: { channel, previous_id, renamed, changed: true, migrated_messages: 0, migrated_tasks: 0, migrated_subscriptions: 0 },
  });
  return {
    getChannel: (id, sig) => base.getChannel(id, sig),
    deleteChannel: (id, sig) => base.deleteChannel(id, sig),
    async createChannel(input, sig) {
      const client_op_id = input.client_op_id || mintClientOpId();
      const withId: ChannelCreateInput = {
        name: normalizeChannelParam(input.name) || input.name,
        description: input.description ?? '',
        client_op_id,
      };
      let attemptedLive = false;
      if (isLive()) {
        attemptedLive = true;
        const res = await base.createChannel(withId, sig);
        if (res.ok || res.aborted || sig?.aborted || !isRetryableHttpStatus(res.status)) return res;
      }
      try {
        const { record } = await enqueueChannelCreate(state, withId, toNode, { attemptedLive });
        return { ok: true, status: 202, data: record };
      } catch (err) {
        return { ok: false, status: 0, error: err instanceof Error ? err.message : String(err) };
      }
    },
    async updateChannel(id, patch, sig) {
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
        if (!isLive()) return { ok: false, status: 0, error: 'Renaming a channel is unavailable offline.' };
        return base.updateChannel(id, { ...patch, client_op_id }, sig);
      }
      const description = patch.description ?? '';
      const hasPending = peekOutboxSafe(state).some(
        (e) => e.status !== 'acked' && (
          entryCreatesChannel(e, oldId)
          || (e.action?.kind === ACTION_CHANNEL_UPDATE && normalizeChannelParam(asStr(e.action.payload['id'])) === oldId)
        ),
      );
      let attemptedLive = false;
      if (isLive() && !hasPending) {
        attemptedLive = true;
        const res = await base.updateChannel(id, {
          description,
          ...(patch.expected_version !== undefined ? { expected_version: patch.expected_version } : {}),
          client_op_id,
        }, sig);
        if (res.ok || res.aborted || sig?.aborted || !isRetryableHttpStatus(res.status)) return res;
      }
      try {
        const { record } = await enqueueChannelUpdate(state, oldId, {
          description,
          ...(patch.expected_version !== undefined ? { expected_version: patch.expected_version } : {}),
          client_op_id,
          allowCoalesce: !attemptedLive,
        });
        return mkUpd(record, oldId, false);
      } catch (err) {
        return { ok: false, status: 0, error: err instanceof Error ? err.message : String(err) };
      }
    },
  };
}

function mapChannelFailure<T>(res: Extract<ChannelsApiResult<T>, { ok: false }>): TransportCommitResult {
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
  const lastSeq = (): number => opts.state.sync.peek().lastSeq;
  const offCreate = reg(ACTION_CHANNEL_CREATE, async (entry, ctx) => {
    const p = entry.action?.payload;
    const name = normalizeChannelParam(asStr(p?.['name']));
    if (!name) return { ok: false, kind: 'validation', message: 'Invalid channel.create payload.' };
    const description = asStr(p?.['description']);
    const res = await opts.api.createChannel({ name, description, client_op_id: entry.clientOpId }, ctx.signal);
    if (!res.ok) return mapChannelFailure(res);
    opts.onCommitted?.(res.data);
    return {
      ok: true,
      headSeq: res.seq ?? lastSeq(),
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
      headSeq: res.seq ?? lastSeq(),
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

export function isValidReadMarkerScopeKey(raw: string): boolean {
  const s = raw.trim();
  return s.length > 0
    && !PROTO_KEYS.has(s)
    && !s.includes('://')
    && !BAD_SCOPE_RE.test(s)
    && ENC.encode(s).byteLength <= MAX_READ_MARKER_SCOPE_KEY_BYTES;
}

export const channelReadScopeKey = (channelId: string): string => {
  const c = normalizeChannelParam(channelId);
  return !c || c === 'main' ? 'main' : `channel:${c}`;
};

export const threadReadScopeKey = (rootId: string): string => `thread:${rootId.trim()}`;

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
            out.push([channelReadScopeKey(k), Math.trunc(cur.s)]);
          }
        }
      }
      return out;
    };
    effect(() => {
      const st = store.state.value;
      if (!st || opts.signal.aborted) return;
      untrack(() => {
        const entries = collect(st);
        const base = Number.isFinite(st.b) && st.b >= 0 ? Math.trunc(st.b) : -1;
        if (seededSid !== st.sid) {
          seededSid = st.sid;
          prevBase = base;
          seen.clear();
          for (const [k, s] of entries) seen.set(k, Math.max(seen.get(k) ?? -1, s));
          if (isChannel && base >= 0) seen.set('main', Math.max(seen.get('main') ?? -1, base));
          return;
        }
        if (isChannel && base > prevBase) {
          entries.push(['main', base]);
          prevBase = base;
        }
        const principal = opts.getViewerUserName?.();
        for (const [scopeKey, s] of entries) {
          const prev = seen.get(scopeKey) ?? 0;
          if (s <= 0 || s <= prev) continue;
          seen.set(scopeKey, s);
          void enqueueReadMarker(opts.state, {
            ...(principal ? { principal } : {}),
            scopeKey,
            lastReadSeq: s,
          }).catch(() => undefined);
        }
      });
    }, { signal: opts.signal });
  };
  watch(opts.channelRead, true);
  watch(opts.threadRead, false);
}
