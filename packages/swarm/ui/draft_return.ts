// Per-sender queued_input draft return, partial-output dedup & CAS claim (specs/multiplayer-and-durable-turns.md).

import { mintClientOpId } from '@imp/core/dispatch.js';
import { getWebStorage } from '@imp/core/idb.js';
import type { JsonObject, MutateInput, NodeRecord, Precondition, SyncTransport } from '@imp/core/state.js';
import type { WidgetContext } from '@imp/core/widgets.js';
import type { AnyUiState, RestoreDraftHandler } from './bus.js';
import type { SwarmOutboxState } from './outbox.js';

export const NODE_KIND_QUEUED_INPUT = 'queued_input' as const;
export const NODE_KIND_TURN_CHECKPOINT = 'turn_checkpoint' as const;

export type QueuedInputStatus = 'queued' | 'placed' | 'returned' | 'claimed' | 'kept';
export type QueuedInputClaimState = 'none' | 'pending' | 'claimed';
export type OnAbortPolicy = 'return' | 'keep';
export type QueuedInputAudience = 'agent' | 'people';

export interface QueuedInputAttachment {
  readonly sha256: string;
  readonly name: string;
  readonly mime: string;
  readonly size?: number;
}

export interface QueuedInputRecord {
  readonly id: string;
  readonly version: number;
  readonly owner: string;
  readonly status: QueuedInputStatus;
  readonly isPrivate: boolean;
  readonly scopeId: string;
  readonly targetAgent: string;
  readonly senderPrincipal: string;
  readonly senderDeviceId: string;
  readonly clientOpId: string;
  readonly audience: QueuedInputAudience;
  readonly onAbort: OnAbortPolicy;
  readonly text: string;
  readonly attachments: readonly QueuedInputAttachment[];
  readonly claimState: QueuedInputClaimState;
  readonly claimedByDevice: string | null;
  readonly returnedFromTurnId: string | null;
  readonly createdAtMs: number;
}

export interface RestoredReturnedDraft {
  readonly queuedInputId: string;
  readonly scopeId: string;
  readonly text: string;
  readonly attachments: readonly {
    readonly blobId: string;
    readonly name: string;
    readonly mime: string;
    readonly size: number;
  }[];
  readonly audience: QueuedInputAudience;
  readonly returnedFromTurnId: string | null;
  readonly clientOpId: string;
}

export type ClaimReturnedDraftResult =
  | { readonly ok: true; readonly claimed: true; readonly draft: RestoredReturnedDraft }
  | { readonly ok: false; readonly claimed: false; readonly conflict: boolean; readonly reason: string };

export interface AbortedPartialCommitInfo {
  readonly messageId: string;
  readonly turnId: string | null;
  readonly lastTraceSeq: number | null;
  readonly text: string;
  readonly threadId: string | null;
}

export type QueuedInputCommitTarget =
  | AnyUiState
  | SwarmOutboxState
  | { readonly storeId?: string; readonly commit: SyncTransport['commit'] };

const Q_STATUSES: readonly QueuedInputStatus[] = ['queued', 'placed', 'returned', 'claimed', 'kept'];
const Q_SHA256_RE = /^[0-9a-f]{64}$/;
const DEVICE_ID_STORAGE_KEY = 'imp.swarm.device_id';
const isObjRec = (v: unknown): v is Record<string, unknown> => typeof v === 'object' && v !== null && !Array.isArray(v);
const asStrVal = (v: unknown): string => (typeof v === 'string' ? v : '');
const nonBlank = (v: unknown): string | null => (typeof v === 'string' && v.trim() ? v.trim() : null);

/** Resolves a stable per-session sender device identifier for CAS draft-return claims. */
export function resolveSenderDeviceId(win: Window | null | undefined, overrideId?: string): string {
  const explicit = overrideId?.trim();
  if (explicit) return explicit;
  const ss = getWebStorage('session', win);
  const stored = ss?.getItem(DEVICE_ID_STORAGE_KEY)?.trim();
  if (stored) return stored;
  const id = `dev_${Math.random().toString(36).slice(2, 10)}`;
  try { ss?.setItem(DEVICE_ID_STORAGE_KEY, id); } catch {}
  return id;
}

/** Delivers a claimed returned draft to the mount handler or falls back to `workbench.draft.restore`. */
export async function deliverRestoredReturnedDraft(
  draft: RestoredReturnedDraft,
  opts: {
    readonly signal: AbortSignal;
    readonly onRestoreDraft?: RestoreDraftHandler | undefined;
    readonly dispatch: WidgetContext['dispatch'];
  },
): Promise<void> {
  if (opts.signal.aborted) return;
  const replyTo = draft.scopeId.startsWith('thread:') ? draft.scopeId.slice(7) : null;
  const payload = {
    key: draft.scopeId,
    text: draft.text,
    replyTo,
    messageId: draft.queuedInputId,
    clientOpId: draft.clientOpId,
    attachments: draft.attachments,
  };
  try {
    if (opts.onRestoreDraft && (await opts.onRestoreDraft(payload)) !== false) return;
  } catch {}
  try {
    await opts.dispatch('workbench.draft.restore', {
      ...payload,
      audience: draft.audience,
      sourceQueuedInputId: draft.queuedInputId,
      ...(draft.returnedFromTurnId ? { returnedFromTurnId: draft.returnedFromTurnId } : {}),
    });
  } catch {}
}

/** Parses a Store `queued_input` node strictly; returns `null` for invalid/deleted/non-matching records. */
export function parseQueuedInputNode(node: NodeRecord): QueuedInputRecord | null {
  if (node.deleted || !node.tags.includes(NODE_KIND_QUEUED_INPUT) || !isObjRec(node.body)) return null;
  const status = Q_STATUSES.find((s) => node.tags.includes(`status:${s}`));
  if (!status) return null;
  const b = node.body;
  const scopeId = asStrVal(b['scope_id']).trim(), targetAgent = asStrVal(b['target_agent']).trim();
  const senderPrincipal = asStrVal(b['sender_principal']).trim() || node.owner;
  const audience = b['audience'], onAbort = b['on_abort'], claim = b['claim_state'], cMs = b['created_at_ms'];
  if (!scopeId || !targetAgent || !senderPrincipal || (audience !== 'agent' && audience !== 'people') || (onAbort !== 'return' && onAbort !== 'keep')) return null;
  const atts: QueuedInputAttachment[] = Array.isArray(b['attachments'])
    ? b['attachments'].flatMap((a): QueuedInputAttachment[] => {
        if (!isObjRec(a)) return [];
        const sha256 = asStrVal(a['sha256']).trim(), name = asStrVal(a['name']).trim();
        if (!Q_SHA256_RE.test(sha256) || !name) return [];
        const sz = typeof a['size'] === 'number' && Number.isFinite(a['size']) && a['size'] >= 0 ? Math.trunc(a['size']) : undefined;
        return [{ sha256, name, mime: asStrVal(a['mime']).trim() || 'application/octet-stream', ...(sz !== undefined ? { size: sz } : {}) }];
      })
    : [];
  return {
    id: node.id, version: node.version, owner: node.owner, status,
    isPrivate: node.tags.includes('visibility:private'), scopeId, targetAgent, senderPrincipal,
    senderDeviceId: asStrVal(b['sender_device_id']).trim(), clientOpId: asStrVal(b['client_op_id']).trim(),
    audience, onAbort, text: asStrVal(b['text']), attachments: atts,
    claimState: claim === 'pending' || claim === 'claimed' ? claim : 'none',
    claimedByDevice: nonBlank(b['claimed_by_device']),
    returnedFromTurnId: nonBlank(b['returned_from_turn_id']),
    createdAtMs: typeof cMs === 'number' && Number.isFinite(cMs) ? Math.trunc(cMs) : node.updated_at,
  };
}

/** Builds a `MutateInput` to enqueue a durable `queued_input` node while an agent turn is running. */
export function buildEnqueueQueuedInputTx(o: {
  readonly id?: string; readonly scopeId: string; readonly targetAgent: string;
  readonly senderPrincipal: string; readonly senderDeviceId: string; readonly audience: QueuedInputAudience;
  readonly onAbort?: OnAbortPolicy; readonly text: string; readonly attachments?: readonly QueuedInputAttachment[];
  readonly clientOpId?: string; readonly createdAtMs?: number;
}): MutateInput {
  const clientOpId = o.clientOpId?.trim() || mintClientOpId(), id = o.id?.trim() || `qinput:${clientOpId}`;
  return {
    clientOpId, door: 'two-way', preconditions: [{ NodeVersion: { id, expected: 0 } }],
    ops: [{
      PutNode: {
        id, tags: [NODE_KIND_QUEUED_INPUT, 'status:queued'],
        body: {
          scope_id: o.scopeId, target_agent: o.targetAgent, sender_principal: o.senderPrincipal,
          sender_device_id: o.senderDeviceId, client_op_id: clientOpId, audience: o.audience,
          on_abort: o.senderPrincipal.startsWith('agent:') ? 'keep' : (o.onAbort ?? 'return'),
          text: o.text,
          attachments: (o.attachments ?? []).map((a) => ({ sha256: a.sha256, name: a.name, mime: a.mime, ...(a.size !== undefined ? { size: a.size } : {}) })),
          claim_state: 'none', claimed_by_device: null, returned_from_turn_id: null, created_at_ms: o.createdAtMs ?? Date.now(),
        },
      },
    }],
  };
}

const queuedCasTx = (id: string, expected: number, patch: JsonObject, rm: string, add: readonly string[], clientOpId?: string): MutateInput => ({
  clientOpId: clientOpId?.trim() || mintClientOpId(), door: 'two-way',
  preconditions: [{ NodeVersion: { id, expected } }],
  ops: [{ PatchNode: { id, patch } }, { RemoveTags: { id, tags: [rm] } }, { AddTags: { id, tags: add } }],
});

/** Builds an atomic CAS transaction withdrawing a `status:queued` `on_abort="return"` input into private `status:returned`. */
export const buildWithdrawQueuedInputTx = (rec: QueuedInputRecord, callerPrincipal: string, clientOpId?: string): MutateInput | null =>
  rec.status === 'queued' && rec.onAbort === 'return' && rec.owner === callerPrincipal.trim()
    ? queuedCasTx(rec.id, rec.version, { claim_state: 'pending' }, 'status:queued', ['status:returned', 'visibility:private'], clientOpId)
    : null;

/** Builds an atomic `Precondition::NodeVersion` CAS claim transaction (`status:returned -> status:claimed`). */
export const buildClaimReturnedQueuedInputTx = (rec: QueuedInputRecord, callerPrincipal: string, deviceId: string, clientOpId?: string): MutateInput | null =>
  deviceId.trim() && rec.status === 'returned' && rec.owner === callerPrincipal.trim() && rec.claimState !== 'claimed'
    ? queuedCasTx(rec.id, rec.version, { claim_state: 'claimed', claimed_by_device: deviceId.trim() }, 'status:returned', ['status:claimed'], clientOpId)
    : null;

async function runQueuedCasCommit(target: QueuedInputCommitTarget, tx: MutateInput, signal?: AbortSignal): Promise<string> {
  const preconditions: readonly Precondition[] = tx.preconditions ?? [], clientOpId = tx.clientOpId ?? mintClientOpId();
  if ('commit' in target) {
    const res = await target.commit({ storeId: target.storeId ?? 'default', clientOpId, preconditions, ops: tx.ops }, signal ?? new AbortController().signal);
    return res.ok ? '' : (res.kind === 'precondition' || res.code === 'E_PRECONDITION_FAILED' ? 'conflict' : res.message);
  }
  try {
    const e = await (target as SwarmOutboxState).mutate({ ...tx, clientOpId });
    return e.status === 'conflict' || (e.status === 'failed' && e.error?.kind === 'precondition')
      ? 'conflict'
      : e.status === 'failed' ? (e.error?.message ?? 'failed') : '';
  } catch (err) {
    const m = err instanceof Error ? err.message : String(err);
    return (isObjRec(err) && (err['kind'] === 'precondition' || err['status'] === 409 || err['code'] === 'E_PRECONDITION_FAILED')) || /precondition|409/i.test(m)
      ? 'conflict' : m;
  }
}

/** Atomically claims a `status:returned` `queued_input` via `NodeVersion` CAS (`INV-MP-05`). */
export async function claimReturnedQueuedInput(opts: {
  readonly transport: QueuedInputCommitTarget; readonly rec: QueuedInputRecord; readonly callerPrincipal: string;
  readonly deviceId: string; readonly activeScopeId?: string; readonly clientOpId?: string;
  readonly onRestore?: (draft: RestoredReturnedDraft) => void | Promise<void>; readonly signal?: AbortSignal;
}): Promise<ClaimReturnedDraftResult> {
  const { rec } = opts;
  if (opts.activeScopeId && rec.scopeId !== opts.activeScopeId) return { ok: false, claimed: false, conflict: false, reason: 'scope' };
  const tx = buildClaimReturnedQueuedInputTx(rec, opts.callerPrincipal, opts.deviceId, opts.clientOpId);
  if (!tx) return { ok: false, claimed: false, conflict: false, reason: 'ineligible' };
  const err = await runQueuedCasCommit(opts.transport, tx, opts.signal);
  if (err) return { ok: false, claimed: false, conflict: err === 'conflict', reason: err };
  const draft: RestoredReturnedDraft = {
    queuedInputId: rec.id, scopeId: rec.scopeId, text: rec.text,
    attachments: rec.attachments.map((a) => ({ blobId: a.sha256, name: a.name, mime: a.mime, size: a.size ?? 0 })),
    audience: rec.audience, returnedFromTurnId: rec.returnedFromTurnId, clientOpId: rec.clientOpId,
  };
  await opts.onRestore?.(draft);
  return { ok: true, claimed: true, draft };
}

/** Extracts committed `status:aborted` partial assistant message nodes (specs/multiplayer-and-durable-turns.md). */
export function extractAbortedPartialMessages(nodes: readonly NodeRecord[]): readonly AbortedPartialCommitInfo[] {
  return nodes.flatMap((n): AbortedPartialCommitInfo[] => {
    if (n.deleted || !n.tags.includes('message') || !n.tags.includes('status:aborted') || !isObjRec(n.body)) return [];
    const b = n.body, seq = b['last_trace_seq'], rawTh = b['thread_id'] ?? b['reply_to'];
    return [{
      messageId: n.id, turnId: nonBlank(b['turn_id']),
      lastTraceSeq: typeof seq === 'number' && Number.isFinite(seq) ? Math.trunc(seq) : null,
      text: asStrVal(b['text']), threadId: typeof rawTh === 'string' && rawTh.trim() ? rawTh.trim().replace(/^node:/, '') : null,
    }];
  });
}

/** Deduplicates live trace preview text against committed `status:aborted` Store `message` nodes (`INV-MP-04`). */
export function shouldSuppressTracePartial(
  trace: { readonly turnId?: string | null; readonly seq?: number | null; readonly text?: string | null },
  committedAborted: readonly AbortedPartialCommitInfo[],
): boolean {
  const tid = nonBlank(trace.turnId), seq = typeof trace.seq === 'number' && Number.isFinite(trace.seq) ? Math.trunc(trace.seq) : null, text = typeof trace.text === 'string' ? trace.text : '';
  return committedAborted.some((m) =>
    (tid && m.turnId === tid) || (seq !== null && m.lastTraceSeq !== null && m.lastTraceSeq >= seq && (!tid || !m.turnId)) || (Boolean(text) && m.text === text && (!tid || !m.turnId || m.turnId === tid)),
  );
}

/** Reconciles dead-agent self-withdrawals and atomic CAS claims for `status:returned` drafts in `activeScopeId`. */
export async function reconcileScopeReturnedDrafts(opts: {
  readonly nodes: readonly NodeRecord[]; readonly activeScopeId: string; readonly callerPrincipal: string;
  readonly deviceId: string; readonly transport: QueuedInputCommitTarget; readonly attemptedKeys: Set<string>;
  readonly onRestore: (draft: RestoredReturnedDraft) => void | Promise<void>; readonly signal?: AbortSignal;
}): Promise<readonly ClaimReturnedDraftResult[]> {
  const scope = opts.activeScopeId.trim(), caller = opts.callerPrincipal.trim();
  if (!scope || !caller || opts.signal?.aborted) return [];
  let abortedCp = false;
  const mine: QueuedInputRecord[] = [];
  for (const node of opts.nodes) {
    if (node.deleted) continue;
    if (node.tags.includes(NODE_KIND_TURN_CHECKPOINT) && node.tags.includes('status:aborted') && isObjRec(node.body)) {
      const b = node.body, cs = asStrVal(b['scope_id']).trim(), ct = asStrVal(b['thread_id']).trim();
      if (cs === scope || (ct && (scope === `thread:${ct}` || scope === ct)) || (!cs && !ct)) abortedCp = true;
    } else {
      const rec = parseQueuedInputNode(node);
      if (rec && rec.scopeId === scope && rec.owner === caller) mine.push(rec);
    }
  }
  mine.sort((a, b) => a.createdAtMs - b.createdAtMs || a.id.localeCompare(b.id));
  const results: ClaimReturnedDraftResult[] = [];
  for (const rec of mine) {
    if (opts.signal?.aborted) break;
    const key = `${rec.status}:${rec.id}:${rec.version}`;
    if (opts.attemptedKeys.has(key)) continue;
    if (abortedCp && rec.status === 'queued' && rec.onAbort === 'return') {
      opts.attemptedKeys.add(key);
      const tx = buildWithdrawQueuedInputTx(rec, caller);
      if (tx) await runQueuedCasCommit(opts.transport, tx, opts.signal);
    } else if (rec.status === 'returned' && rec.claimState !== 'claimed') {
      opts.attemptedKeys.add(key);
      results.push(await claimReturnedQueuedInput({
        transport: opts.transport, rec, callerPrincipal: caller, deviceId: opts.deviceId,
        activeScopeId: scope, onRestore: opts.onRestore, ...(opts.signal ? { signal: opts.signal } : {}),
      }));
    }
  }
  return results;
}
