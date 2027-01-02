// Bounded direct-Store client (`/api/v1/{query,read,commit}`) and `cos/control` caller.
// Zero interval polling; every Store read clamps `limit <= 200`.

import { type CommandDoor, type ProtocolVerbTransport, dispatchCommand, dispatchProtocolVerb } from '@imp/core/commands';
import { type ImpClient, getDefaultImpClient } from '@imp/core/host/client';
import type { JsonObject } from '@imp/core/idb';
import {
  COS_CONTROL_COMMAND,
  COS_CONTROL_ENDPOINT,
  COS_DEFAULT_QUERY_LIMIT,
  COS_MAX_QUERY_LIMIT,
  COS_NODE_KINDS,
  COS_TAG_KB_PROPOSED,
  COS_TAG_PREF_PROPOSAL,
  type CosControlAction,
  type CosControlReq,
  type CosControlResp,
  type CosRawNode,
  type CosRawSnapshot,
  type CosUndoHint,
  collectObservedScopes,
  cosScopePolicyNodeId,
  isRecord,
  isValidScopeEnvelopeId,
  parseCosControlResp,
} from './cos_model.js';

export type CosFetchFn = (url: string, init?: RequestInit) => Promise<Response>;

export interface CosApiOptions {
  readonly client?: Pick<ImpClient, 'fetch'> & { readonly baseUrl?: string };
  readonly fetch?: CosFetchFn;
  readonly storeId?: string;
  readonly storeBaseUrl?: string;
  readonly controlUrl?: string;
  readonly limitPerKind?: number;
  readonly loadSnapshot?: (signal: AbortSignal) => Promise<CosRawSnapshot>;
  readonly invokeControl?: (req: CosControlReq, signal: AbortSignal) => Promise<CosControlResp>;
  readonly now?: () => number;
}

export class CosApiError extends Error {
  readonly status: number;
  readonly offline: boolean;
  constructor(message: string, status = 0, offline = false) {
    super(message);
    this.name = 'CosApiError';
    this.status = status;
    this.offline = offline;
  }
}

const MAX_PAGES = 4;

const normPrefix = (raw: string | undefined): string => (raw ?? '').trim().replace(/\/+$/, '');

function resolveFetch(opts: CosApiOptions): CosFetchFn {
  if (opts.fetch) return opts.fetch;
  const client = opts.client ?? getDefaultImpClient();
  return client.fetch.bind(client);
}

function parseRawNode(item: unknown): CosRawNode | null {
  if (!isRecord(item)) return null;
  const nr = isRecord(item['node']) ? item['node'] : item;
  if (nr['deleted'] === true) return null;
  const id = typeof nr['id'] === 'string' ? nr['id'].trim() : '';
  if (!id) return null;
  const tags = Array.isArray(nr['tags'])
    ? nr['tags'].filter((t): t is string => typeof t === 'string')
    : [];
  const version =
    typeof nr['version'] === 'number' && Number.isSafeInteger(nr['version']) && nr['version'] >= 0
      ? nr['version']
      : 1;
  const updatedAt =
    typeof nr['updated_at'] === 'number' && Number.isFinite(nr['updated_at'])
      ? nr['updated_at']
      : 0;
  return {
    id,
    tags,
    owner: typeof nr['owner'] === 'string' ? nr['owner'].trim() : '',
    body: isRecord(nr['body']) ? nr['body'] : {},
    version,
    updated_at: updatedAt,
  };
}

function extractErrorMessage(data: unknown, status: number, fallback: string): string {
  if (isRecord(data)) {
    const err = data['error'];
    if (typeof err === 'string' && err.trim()) return err.trim();
    if (isRecord(err) && typeof err['message'] === 'string' && err['message'].trim()) {
      return err['message'].trim();
    }
    if (typeof data['message'] === 'string' && data['message'].trim()) {
      return data['message'].trim();
    }
  }
  return status > 0 ? `${fallback} (HTTP ${status})` : fallback;
}

function readSeq(resp: Response, data: Record<string, unknown>): number | null {
  const hdr = resp.headers?.get?.('x-imp-head-seq')?.trim();
  if (hdr && /^\d+$/.test(hdr)) return Number(hdr);
  const direct = data['head_seq'] ?? (isRecord(data['result']) ? data['result']['head_seq'] : null);
  return typeof direct === 'number' && Number.isSafeInteger(direct) && direct >= 0 ? direct : null;
}

async function postJson(
  fx: CosFetchFn,
  url: string,
  body: unknown,
  signal: AbortSignal,
): Promise<{ readonly resp: Response; readonly data: Record<string, unknown> }> {
  let resp: Response;
  try {
    resp = await fx(url, {
      method: 'POST',
      cache: 'no-store',
      headers: { accept: 'application/json', 'content-type': 'application/json' },
      body: JSON.stringify(body),
      signal,
    });
  } catch (err) {
    if (signal.aborted) throw err;
    const msg = err instanceof Error && err.message ? err.message : 'Network unavailable';
    throw new CosApiError(msg, 0, true);
  }
  const raw: unknown = await resp.json().catch(() => null);
  const data = isRecord(raw) ? raw : {};
  if (!resp.ok) {
    const offline = resp.status === 503 || resp.status === 504;
    throw new CosApiError(
      extractErrorMessage(data, resp.status, 'Request failed'),
      resp.status,
      offline,
    );
  }
  return { resp, data };
}

async function queryTaggedNodes(
  fx: CosFetchFn,
  base: string,
  tags: readonly string[],
  limit: number,
  signal: AbortSignal,
): Promise<{ readonly nodes: readonly CosRawNode[]; readonly seq: number | null }> {
  const primary = tags[0];
  if (!primary) return { nodes: [], seq: null };
  const clamped = Math.max(1, Math.min(COS_MAX_QUERY_LIMIT, Math.trunc(limit)));
  const reqTags = tags.slice(1);
  const out: CosRawNode[] = [];
  let beforeTs: number | undefined;
  let beforeId: string | undefined;
  let seq: number | null = null;
  for (let page = 0; page < MAX_PAGES; page += 1) {
    const { resp, data } = await postJson(
      fx,
      `${base}/api/v1/query`,
      {
        op: 'tagged_page',
        query: {
          tag: primary,
          ...(reqTags.length > 0 ? { require_tags: reqTags } : {}),
          limit: clamped,
          include_out_edges: false,
          ...(beforeTs !== undefined ? { before_ts: beforeTs } : {}),
          ...(beforeId ? { before_id: beforeId } : {}),
        },
      },
      signal,
    );
    const s = readSeq(resp, data);
    if (s !== null) seq = seq === null ? s : Math.max(seq, s);
    const result = isRecord(data['result']) ? data['result'] : {};
    const items = Array.isArray(result['items']) ? result['items'] : [];
    for (const it of items) {
      const node = parseRawNode(it);
      if (node) out.push(node);
    }
    const nextTs =
      typeof result['next_before_ts'] === 'number' && Number.isFinite(result['next_before_ts'])
        ? result['next_before_ts']
        : undefined;
    const nextId =
      typeof result['next_before_id'] === 'string' && result['next_before_id'].trim()
        ? result['next_before_id'].trim()
        : undefined;
    if (
      result['exhausted'] === true ||
      items.length < clamped ||
      (nextTs === undefined && !nextId)
    ) {
      break;
    }
    beforeTs = nextTs;
    beforeId = nextId;
  }
  return { nodes: out, seq };
}

async function readPolicyNode(
  fx: CosFetchFn,
  base: string,
  scopeId: string,
  signal: AbortSignal,
): Promise<CosRawNode | null> {
  const id = cosScopePolicyNodeId(scopeId);
  const { data } = await postJson(
    fx,
    `${base}/api/v1/read`,
    { op: 'read', read: { Node: { id } } },
    signal,
  );
  const result = isRecord(data['result']) ? data['result'] : {};
  return isRecord(result['Node']) ? parseRawNode(result['Node']) : null;
}

/** Loads all 5 CoS Cockpit bands + per-Scope `policy:scope:<id>:cos` nodes directly from Store. */
export async function fetchCosSnapshot(
  opts: CosApiOptions,
  signal: AbortSignal,
): Promise<CosRawSnapshot> {
  if (opts.loadSnapshot) return opts.loadSnapshot(signal);
  const fx = resolveFetch(opts);
  const base = normPrefix(opts.storeBaseUrl);
  const limit = Math.max(
    1,
    Math.min(COS_MAX_QUERY_LIMIT, Math.trunc(opts.limitPerKind ?? COS_DEFAULT_QUERY_LIMIT)),
  );
  const [inbox, drafts, commitments, loopRuns, triggerDefs, loopDefs, loopBindings, proposals] =
    await Promise.all([
      queryTaggedNodes(fx, base, [COS_NODE_KINDS.inbox], limit, signal),
      queryTaggedNodes(fx, base, [COS_NODE_KINDS.draft], limit, signal),
      queryTaggedNodes(fx, base, [COS_NODE_KINDS.commitment], limit, signal),
      queryTaggedNodes(fx, base, [COS_NODE_KINDS.loopRun], limit, signal),
      queryTaggedNodes(fx, base, [COS_NODE_KINDS.triggerDef], limit, signal),
      queryTaggedNodes(fx, base, [COS_NODE_KINDS.loopDef], limit, signal),
      queryTaggedNodes(fx, base, [COS_NODE_KINDS.loopBinding], limit, signal),
      queryTaggedNodes(
        fx,
        base,
        [COS_NODE_KINDS.artifact, COS_TAG_KB_PROPOSED, COS_TAG_PREF_PROPOSAL],
        limit,
        signal,
      ),
    ]);

  let asOfSeq: number | null = null;
  for (const r of [inbox, drafts, commitments, loopRuns, triggerDefs, loopDefs, loopBindings, proposals]) {
    if (r.seq !== null) asOfSeq = asOfSeq === null ? r.seq : Math.max(asOfSeq, r.seq);
  }

  const partial = {
    asOfSeq,
    fetchedAtMs: (opts.now ?? Date.now)(),
    inbox: inbox.nodes,
    drafts: drafts.nodes,
    commitments: commitments.nodes,
    loopRuns: loopRuns.nodes,
    triggerDefs: triggerDefs.nodes,
    loopDefs: loopDefs.nodes,
    loopBindings: loopBindings.nodes,
    proposals: proposals.nodes,
  };
  const scopes = collectObservedScopes(partial);
  const policyEntries = await Promise.all(
    scopes.map(async (sid) => [sid, await readPolicyNode(fx, base, sid, signal)] as const),
  );
  const policies: Record<string, CosRawNode | null> = {};
  for (const [sid, node] of policyEntries) policies[sid] = node;
  return { ...partial, policies };
}

function controlDoor(action: CosControlAction): CommandDoor {
  return action === 'approve_draft' || action === 'cancel_run' ? 'one_way' : 'two_way';
}

function defaultUndoHint(req: CosControlReq): CosUndoHint | undefined {
  if (req.action === 'pause_run' && req.run_id) {
    return {
      action: 'resume_run',
      label: 'Resume loop run',
      endpoint: COS_CONTROL_ENDPOINT,
      payload: {
        action: 'resume_run',
        run_id: req.run_id,
        ...(req.scope_id ? { scope_id: req.scope_id } : {}),
      },
    };
  }
  if (
    (req.action === 'resume_run' ||
      req.action === 'kick_run' ||
      req.action === 'approve_draft' ||
      req.action === 'reject_draft' ||
      req.action === 'edit_draft') &&
    req.run_id
  ) {
    return {
      action: 'pause_run',
      label: req.action === 'approve_draft' ? 'Pause run before draft actuation' : 'Pause loop run',
      endpoint: COS_CONTROL_ENDPOINT,
      payload: {
        action: 'pause_run',
        run_id: req.run_id,
        ...(req.scope_id ? { scope_id: req.scope_id } : {}),
      },
    };
  }
  if (req.action === 'pause_scope' && req.scope_id) {
    return {
      action: 'resume_scope',
      label: 'Resume scope',
      endpoint: COS_CONTROL_ENDPOINT,
      payload: { action: 'resume_scope', scope_id: req.scope_id },
    };
  }
  if (req.action === 'resume_scope' && req.scope_id) {
    return {
      action: 'pause_scope',
      label: 'Pause scope',
      endpoint: COS_CONTROL_ENDPOINT,
      payload: { action: 'pause_scope', scope_id: req.scope_id },
    };
  }
  return undefined;
}

/**
 * Submits a typed human-verified `cos/control` request and validates its `ProofReceipt`.
 * Uses `opts.invokeControl` or `opts.controlUrl` when wired by a host; otherwise queues a
 * canonical Direct-Store `cos.control` `agent_command` via `POST /api/v1/commit`.
 */
export async function sendCosControl(
  opts: CosApiOptions,
  req: CosControlReq,
  signal: AbortSignal,
): Promise<CosControlResp> {
  if (opts.invokeControl) return opts.invokeControl(req, signal);
  const fx = resolveFetch(opts);
  const customUrl = opts.controlUrl?.trim();
  if (customUrl) {
    const { data } = await postJson(fx, customUrl, req, signal);
    return parseCosControlResp(data);
  }

  const base = normPrefix(opts.storeBaseUrl);
  const door = controlDoor(req.action);
  const rawAssignee = req.assignee_agent?.trim() || 'agent:lead';
  const assignee = /^(?:agent|role|human):.+/.test(rawAssignee)
    ? rawAssignee
    : `agent:${rawAssignee}`;
  let outData: Record<string, unknown> = {};
  let headSeq = 0;
  const transport: ProtocolVerbTransport = {
    async commit(creq, sig) {
      const { resp, data } = await postJson(
        fx,
        `${base}/api/v1/commit`,
        {
          preconditions: creq.preconditions,
          ops: creq.ops,
          client_op_id: creq.clientOpId,
        },
        sig,
      );
      outData = data;
      headSeq = readSeq(resp, data) ?? 0;
      return { ok: true, headSeq };
    },
    async read(_s, q, sig) {
      if (q.kind !== 'node') return { kind: 'node', node: null, asOfSeq: 0 } as never;
      const { data } = await postJson(fx, `${base}/api/v1/read`, { op: 'read', read: { Node: { id: q.id } } }, sig);
      const res = isRecord(data['result']) ? data['result'] : {};
      return { kind: 'node', node: isRecord(res['Node']) ? parseRawNode(res['Node']) : null, asOfSeq: 0 } as never;
    },
  };
  const extraTags = req.scope_id && isValidScopeEnvelopeId(req.scope_id) ? [`scope_id:${req.scope_id}`] : undefined;
  const approval = door === 'one_way'
    ? { approvedBy: req.caller_principal, ...(opts.now ? { approvedAtMs: opts.now() } : {}) }
    : undefined;
  const targetRef = req.draft_id?.trim() || req.run_id?.trim() || (req.scope_id ? cosScopePolicyNodeId(req.scope_id) : '');
  const expRev = req.expected_version;
  let commandId: `cmd:${string}` | undefined;
  let clientOpId: string;
  if (targetRef && typeof expRev === 'number' && Number.isSafeInteger(expRev) && expRev > 0) {
    const vr = await dispatchProtocolVerb(
      transport,
      {
        storeId: opts.storeId?.trim() || 'default',
        verb: 'cos.control',
        target_ref: targetRef,
        expected_rev: expRev,
        door,
        params: { ...req } as unknown as JsonObject,
        ...(req.client_op_id ? { clientOpId: req.client_op_id } : {}),
        assignee,
        ...(extraTags ? { extraTags } : {}),
        ...(approval ? { confirmed: true, approval } : {}),
      },
      signal,
    );
    if (!vr.ok) throw new CosApiError(vr.message, vr.status, false);
    commandId = vr.commandId;
    clientOpId = vr.clientOpId;
  } else {
    const dispatched = await dispatchCommand(
      transport,
      {
        storeId: opts.storeId?.trim() || 'default',
        op: COS_CONTROL_COMMAND,
        door,
        params: { ...req } as unknown as JsonObject,
        ...(req.client_op_id ? { clientOpId: req.client_op_id } : {}),
        assignee,
        ...(extraTags ? { extraTags } : {}),
        ...(approval ? { approval } : {}),
      },
      signal,
    );
    commandId = dispatched.commandId;
    clientOpId = dispatched.clientOpId;
  }
  if (isRecord(outData['receipt'])) return parseCosControlResp(outData);
  const undo = defaultUndoHint(req);
  const touched = [
    ...(commandId ? [commandId] : []),
    ...(req.draft_id ? [req.draft_id] : []),
    ...(req.run_id ? [req.run_id] : []),
  ];
  return parseCosControlResp({
    ok: true,
    action: req.action,
    changed: true,
    receipt: {
      op_id: clientOpId,
      store_seq: headSeq,
      door,
      actor: req.caller_principal,
      touched_ids: touched,
      ...(undo ? { undo } : {}),
    },
  });
}

export interface CosCommitmentUpdateReq {
  readonly commitment_id: string;
  readonly caller_principal: string;
  readonly provenance: 'directive';
  readonly expected_version: number;
  readonly snoozed_until_ms?: number | null;
  readonly resolved_at_ms?: number | null;
  readonly scope_id?: string;
  readonly client_op_id?: string;
}

/** Dispatches a CAS-pinned `cos.commitment.update` protocol verb over Direct-Store `/api/v1/commit`. */
export async function sendCosCommitmentUpdate(
  opts: CosApiOptions,
  req: CosCommitmentUpdateReq,
  signal: AbortSignal,
): Promise<{ readonly ok: true; readonly clientOpId: string; readonly commandId?: `cmd:${string}`; readonly headSeq: number }> {
  const fx = resolveFetch(opts);
  const base = normPrefix(opts.storeBaseUrl);
  let headSeq = 0;
  const transport: ProtocolVerbTransport = {
    async commit(creq, sig) {
      const { resp, data } = await postJson(
        fx,
        `${base}/api/v1/commit`,
        { preconditions: creq.preconditions, ops: creq.ops, client_op_id: creq.clientOpId },
        sig,
      );
      headSeq = readSeq(resp, data) ?? 0;
      return { ok: true, headSeq };
    },
    async read(_s, q, sig) {
      if (q.kind !== 'node') return { kind: 'node', node: null, asOfSeq: 0 } as never;
      const { data } = await postJson(fx, `${base}/api/v1/read`, { op: 'read', read: { Node: { id: q.id } } }, sig);
      const res = isRecord(data['result']) ? data['result'] : {};
      return { kind: 'node', node: isRecord(res['Node']) ? parseRawNode(res['Node']) : null, asOfSeq: 0 } as never;
    },
  };
  const params: Record<string, unknown> = {
    commitment_id: req.commitment_id,
    caller_principal: req.caller_principal,
    provenance: req.provenance,
    expected_version: req.expected_version,
    ...(req.snoozed_until_ms !== undefined ? { snoozed_until_ms: req.snoozed_until_ms } : {}),
    ...(req.resolved_at_ms !== undefined ? { resolved_at_ms: req.resolved_at_ms } : {}),
  };
  const vr = await dispatchProtocolVerb(
    transport,
    {
      storeId: opts.storeId?.trim() || 'default',
      verb: 'cos.commitment.update',
      target_ref: req.commitment_id,
      expected_rev: req.expected_version,
      door: 'two_way',
      assignee: 'agent:lead',
      params: params as JsonObject,
      ...(req.client_op_id ? { clientOpId: req.client_op_id } : {}),
      ...(req.scope_id && isValidScopeEnvelopeId(req.scope_id) ? { extraTags: [`scope_id:${req.scope_id}`] } : {}),
      ...(opts.now ? { nowMs: opts.now() } : {}),
    },
    signal,
  );
  if (!vr.ok) throw new CosApiError(vr.message, vr.status, false);
  return { ok: true, clientOpId: vr.clientOpId, ...(vr.commandId ? { commandId: vr.commandId } : {}), headSeq };
}

export interface CosDecisionRespondResp {
  readonly ok: true;
  readonly changed: boolean;
  readonly headSeq: number;
  readonly discussionThreadId?: string;
  readonly channel?: string;
}

/**
 * Commits a non-draft canonical `decision:v1` or legacy `decision_request` response
 * (`decide`, `ask_question`, `start_discussion`) directly via `/api/v1/{read,commit}`.
 * `cos.draft`-linked inbox nodes fail closed (`E_COS_DRAFT_BYPASS`) and must use `cos.control`.
 */
export async function sendCosDecisionRespond(
  opts: CosApiOptions,
  decisionId: string,
  payload: Readonly<Record<string, unknown>>,
  actor: string,
  clientOpId: string,
  signal: AbortSignal,
): Promise<CosDecisionRespondResp> {
  const dc = await import('@imp/components/decision_card');
  const fx = resolveFetch(opts);
  const base = normPrefix(opts.storeBaseUrl);
  const nowMs = opts.now ? opts.now() : Date.now();
  const readNode = async (id: string): Promise<CosRawNode | null> => {
    const { data } = await postJson(fx, `${base}/api/v1/read`, { op: 'read', read: { Node: { id } } }, signal);
    const res = isRecord(data['result']) ? data['result'] : {};
    return isRecord(res['Node']) ? parseRawNode(res['Node']) : null;
  };
  const resolveExistingCh = async (tid: string | undefined, fallback: string | undefined): Promise<string | undefined> => {
    if (!tid) return fallback;
    const tn = await readNode(tid).catch(() => null);
    const saved = typeof tn?.body['channel'] === 'string' ? tn.body['channel'].trim() : '';
    return saved || fallback;
  };
  const explicitActor = actor.trim();
  const node = await readNode(decisionId);
  const action = typeof payload['action'] === 'string' ? payload['action'].trim().toLowerCase() : 'decide';
  const payloadOp = typeof payload['client_op_id'] === 'string' ? payload['client_op_id'].trim() : '';
  const opId = payloadOp || clientOpId.trim();
  const effPayload = action === 'decide' && opId && !payloadOp ? { ...payload, client_op_id: opId } : payload;
  const meta = node && isRecord(node.body['metadata']) ? node.body['metadata'] : null;
  const linkedMid = action !== 'start_discussion' && typeof meta?.['message_id'] === 'string'
    ? meta['message_id'].trim().replace(/^node:/, '')
    : '';
  const linkedMessage = linkedMid && linkedMid !== node?.id ? await readNode(linkedMid).catch(() => null) : null;
  const baseOpts = { allowLegacy: true, ...(linkedMessage ? { linkedMessage } : {}) };
  let built = dc.buildCanonicalDecisionRespondCommit(node, effPayload, explicitActor, nowMs, baseOpts);
  if (!built.ok && built.code === 'E_POLICY_NODE_REQUIRED') {
    if (!explicitActor.startsWith('human:')) {
      throw new CosApiError('policy_grant requires an explicit human:* actor', 403, false);
    }
    const policyNode = await readNode(dc.PROTECTED_ROOT_APPROVALS_NODE_ID);
    built = dc.buildCanonicalDecisionRespondCommit(node, effPayload, explicitActor, nowMs, { ...baseOpts, policyNode });
  }
  if (!built.ok) throw new CosApiError(built.error, built.status, false);
  if (!built.changed) {
    const ch = action === 'start_discussion' ? await resolveExistingCh(built.discussionThreadId, built.channel) : built.channel;
    return {
      ok: true,
      changed: false,
      headSeq: 0,
      ...(built.discussionThreadId ? { discussionThreadId: built.discussionThreadId } : {}),
      ...(ch ? { channel: ch } : {}),
    };
  }
  try {
    const { resp, data } = await postJson(
      fx,
      `${base}/api/v1/commit`,
      { preconditions: built.preconditions, ops: built.ops, client_op_id: opId || clientOpId },
      signal,
    );
    return {
      ok: true,
      changed: data['deduped'] !== true,
      headSeq: readSeq(resp, data) ?? 0,
      ...(built.discussionThreadId ? { discussionThreadId: built.discussionThreadId } : {}),
      ...(built.channel ? { channel: built.channel } : {}),
    };
  } catch (err) {
    if (err instanceof CosApiError && err.status === 409 && (action === 'start_discussion' || (action === 'decide' && Boolean(opId)))) {
      const fresh = await readNode(decisionId);
      const retry = dc.buildCanonicalDecisionRespondCommit(fresh, effPayload, explicitActor, nowMs, baseOpts);
      if (retry.ok && !retry.changed) {
        const ch = await resolveExistingCh(retry.discussionThreadId, retry.channel);
        return {
          ok: true,
          changed: false,
          headSeq: 0,
          ...(retry.discussionThreadId ? { discussionThreadId: retry.discussionThreadId } : {}),
          ...(ch ? { channel: ch } : {}),
        };
      }
    }
    throw err;
  }
}
