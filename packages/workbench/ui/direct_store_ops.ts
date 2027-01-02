// Lazy non-boot Direct-Store mutations, queries, nav-rail writes, auth gate, and shell helpers.
import type { CommandApprovalInput } from '@imp/core/commands';
import { mintClientOpId } from '@imp/core/dispatch';
import type { ImpClient } from '@imp/core/host/client';
import { instanceCachePrefix } from '@imp/core/host/sw';
import type { SyncTransport } from '@imp/core/state';
import { stateOps } from '@imp/core/state_ops';
import {
  type CommitErrorKind,
  type CommitOp,
  type EntityKey,
  type JsonObject,
  type JsonValue,
  type NodeRecord,
  type Precondition,
  getWebStorage,
} from '@imp/core/idb';
import type {
  OpProbeResult,
  TransportCommitRequest,
  TransportCommitResult,
} from '@imp/core/host/store';
import { parseOptionalSourceView } from '@imp/components/omnibox_search';
import type { FeedbackSubmitOutcome, FeedbackSubmitRequest } from './feedback';
import { SAFE_INLINE_IMAGE_MIMES, parseRetryAfterMs as parseHttpRetryAfterMs } from './offline_cache';
import type { CommitReplyOutcome } from './omnibox';
import { PRIMARY_SPACE_ID } from './omnibox_bar';
import { type WorkbenchNavLayout, normalizeSpaceId, normalizeWorkbenchNavLayout, parseOptionalChannelId, sameWorkbenchNavLayout } from './pages';
import type {
  SettingDiagnostic,
  SettingsPatchOp,
  SettingsPatchOptions,
  SettingsPatchOutcome,
  SettingsSnapshot,
  ShortcutDiagnostic,
} from './settings';
import {
  AUTH_REBOOTSTRAP_KEY,
  type DirectCommitOutcome,
  type DirectStoreBinding,
  NAV_RAIL_SETTING_PATH,
  type NavRailSyncState,
  type ParsedNavRailPatch,
  STORE_V1,
  TRANSPORT_NODE_MAX_BODY_BYTES,
  USER_PREFS_MAX_BODY_BYTES,
  USER_PREFS_TAGS,
  type UserNavRailPref,
  type UserNavRailSyncHost,
  asStr,
  asTrim,
  awaitWithAbort,
  clearAuthRebootstrapFlag,
  directStoreRead,
  encodeSqlVal,
  fetchSettingsSnapshotDirect,
  getNavRailSyncState,
  isObj,
  isSafeInt,
  isTruncatedPrefsNode,
  normalizeFeedbackChannel,
  normalizeUserNavRailPref,
  parseStoreSeqHeader,
  resolveStoreEntry,
  storeFetch,
  toNodeRecord,
  writePrefKey,
} from './direct_store';

const isValidClientOpId = (v: unknown): v is string => typeof v === 'string' && stateOps.okId(v);
const USER_PREFS_PRINCIPAL_RE = /^human:[a-z0-9][a-z0-9._-]{0,63}$/;
const NAV_RAIL_SYNC_MAX_CAS_RETRIES = 2;
const BLOB_SHA256_RE = /^[0-9a-f]{64}$/i;
const SAFE_IMAGE_FILENAME_RE = /^(?!\.)(?!.*\.\.)[A-Za-z0-9._-]{1,64}$/;
const SAFE_IMAGE_EXT_RE = /\.(?:png|jpe?g|webp|gif)$/i;
const FEEDBACK_OP_MEMO_MAX = 64;
const feedbackOpCreatedMs = new Map<string, number>();

export async function directStoreQuery<T = unknown>(
  client: ImpClient,
  binding: DirectStoreBinding,
  req:
    | { readonly op: 'tagged_page'; readonly query: Record<string, unknown>; readonly fields?: readonly string[]; readonly max_body_bytes?: number }
    | { readonly op: 'incoming_tree'; readonly query: Record<string, unknown>; readonly fields?: readonly string[]; readonly max_body_bytes?: number }
    | { readonly op: 'active_nodes_page'; readonly after_id?: string | null; readonly limit?: number; readonly fields?: readonly string[]; readonly max_body_bytes?: number },
  opts?: { readonly storeId?: string; readonly signal?: AbortSignal },
): Promise<{ readonly result: T; readonly asOfSeq: number; readonly headers: Headers }> {
  const resp = await storeFetch(client, binding, opts?.storeId, `${STORE_V1}/query`, {
    method: 'POST',
    cache: 'no-store',
    headers: { 'content-type': 'application/json', accept: 'application/json' },
    body: JSON.stringify(req),
    ...(opts?.signal ? { signal: opts.signal } : {}),
  });
  const body: unknown = await resp.json().catch(() => null);
  if (!resp.ok) {
    const msg = isObj(body) && asTrim(body['error']) ? asTrim(body['error']) : `Store query failed (${resp.status})`;
    const code = isObj(body) && asTrim(body['code']) ? asTrim(body['code']) : undefined;
    throw Object.assign(new Error(msg), { status: resp.status, ...(code ? { code } : {}) });
  }
  const obj = isObj(body) ? body : {};
  return {
    result: obj['result'] as T,
    asOfSeq: parseStoreSeqHeader(resp.headers),
    headers: resp.headers,
  };
}

function parseRetryAfterMs(raw: string | null): number | undefined {
  if (!raw) return undefined;
  const s = raw.trim();
  if (/^\d+$/.test(s)) return Math.min(300_000, Math.max(250, Number(s) * 1000));
  const t = Date.parse(s);
  return Number.isFinite(t) ? Math.min(300_000, Math.max(250, t - Date.now())) : undefined;
}

/**
 * Commits pre-built `{ preconditions, ops }` to `POST /api/v1/commit`.
 * Serializes the payload ONCE before any network-drop retry so retries are
 * byte-identical (`compute_commit_request_hash` returns `deduped: true` instead of `409`).
 */
export async function directStoreCommit(
  client: ImpClient,
  binding: DirectStoreBinding,
  req: {
    readonly preconditions?: readonly unknown[];
    readonly ops: readonly unknown[];
    readonly clientOpId?: string;
    readonly storeId?: string;
    readonly storeUid?: string;
    readonly signal?: AbortSignal;
    readonly maxRetries?: number;
    readonly keepalive?: boolean;
  },
): Promise<DirectCommitOutcome> {
  const clientOpId = req.clientOpId ?? mintClientOpId();
  if (!isValidClientOpId(clientOpId)) {
    return { ok: false, status: 400, clientOpId, kind: 'validation', message: 'Invalid client_op_id', retryable: false };
  }
  // Build and serialize ONCE so retries cannot mutate ops/timestamps.
  const serializedBody = JSON.stringify({
    client_op_id: clientOpId,
    preconditions: req.preconditions ?? [],
    ops: req.ops,
  });
  const maxRetries = Math.max(0, Math.min(4, req.maxRetries ?? 1));

  let resp: Response;
  let dataObj: Record<string, unknown> = {};
  for (let attempt = 0; ; attempt++) {
    if (req.signal?.aborted) {
      return { ok: false, status: 0, clientOpId, kind: 'network', message: 'Aborted', retryable: false };
    }
    try {
      resp = await storeFetch(client, binding, req.storeId, `${STORE_V1}/commit`, {
        method: 'POST',
        cache: 'no-store',
        headers: {
          'content-type': 'application/json',
          accept: 'application/json',
          ...(req.storeUid ? { 'x-imp-store-uid': req.storeUid } : {}),
        },
        body: serializedBody,
        ...(req.keepalive && serializedBody.length < 16_384 ? { keepalive: true } : {}),
        ...(req.signal ? { signal: req.signal } : {}),
      });
      const parsed: unknown = await resp.json().catch(() => null);
      dataObj = isObj(parsed) ? parsed : {};
      break;
    } catch (err) {
      if (req.signal?.aborted || attempt >= maxRetries) {
        return {
          ok: false,
          status: 0,
          clientOpId,
          kind: 'network',
          message: err instanceof Error ? err.message : String(err),
          retryable: !req.signal?.aborted,
        };
      }
      await new Promise<void>((resolve) => {
        const tm = setTimeout(resolve, 100 * (attempt + 1));
        req.signal?.addEventListener('abort', () => { clearTimeout(tm); resolve(); }, { once: true });
      });
    }
  }

  const st = resp.status;
  const code = asTrim(dataObj['code']) || undefined;
  const message = asTrim(dataObj['error']) || `HTTP ${st}`;
  const retryAfterMs = parseRetryAfterMs(resp.headers.get('retry-after'));

  if (st === 202) {
    return { ok: false, status: 202, clientOpId, kind: 'unknown', pending: true, message: asTrim(dataObj['error']) || 'Pending', retryable: true, ...(retryAfterMs !== undefined ? { retryAfterMs } : {}) };
  }
  if (resp.ok) {
    const rawHeadSeq = dataObj['head_seq'];
    if (!isSafeInt(rawHeadSeq)) {
      return { ok: false, status: st, clientOpId, kind: 'backend', message: 'Missing CommitResult.head_seq', retryable: false };
    }
    return {
      ok: true,
      status: st,
      clientOpId,
      headSeq: rawHeadSeq,
      ...(dataObj['deduped'] === true ? { deduped: true } : {}),
      ...(Array.isArray(dataObj['nodes']) ? { nodes: dataObj['nodes'] } : {}),
      ...(Array.isArray(dataObj['edges']) ? { edges: dataObj['edges'] } : {}),
      ...(Array.isArray(dataObj['events']) ? { events: dataObj['events'] } : {}),
      ...(Array.isArray(dataObj['table_rows']) ? { tableRows: dataObj['table_rows'] } : {}),
      ...(Array.isArray(dataObj['deleted_rows']) ? { deletedRows: dataObj['deleted_rows'] } : {}),
    };
  }
  if (st === 401) {
    return { ok: false, status: 401, clientOpId, kind: 'auth_required', ...(code ? { code } : {}), message, retryable: false };
  }
  if (st === 403) {
    const vetoed = code === 'E_VETOED' || /veto/i.test(message);
    return { ok: false, status: 403, clientOpId, kind: vetoed ? 'vetoed' : 'permission', ...(code ? { code } : {}), message, retryable: false };
  }
  if (st === 409) {
    if (code === 'E_IDEMPOTENCY_MISMATCH') {
      return { ok: false, status: 409, clientOpId, kind: 'idempotency', code, message, retryable: false };
    }
    if (code === 'E_OP_UNKNOWN') {
      return { ok: false, status: 409, clientOpId, kind: 'unknown', code, message, retryable: false };
    }
    const sv = isSafeInt(dataObj['server_version']) ? dataObj['server_version'] : undefined;
    const seq = isSafeInt(dataObj['seq']) ? dataObj['seq'] : undefined;
    return {
      ok: false,
      status: 409,
      clientOpId,
      kind: 'precondition',
      code: code ?? 'E_PRECONDITION_FAILED',
      message,
      retryable: false,
      ...(dataObj['server_record'] !== undefined ? { serverRecord: dataObj['server_record'] as JsonValue } : {}),
      ...(sv !== undefined ? { serverVersion: sv } : {}),
      ...(seq !== undefined ? { seq } : {}),
    };
  }
  if (st >= 400 && st < 500 && st !== 408 && st !== 429) {
    return { ok: false, status: st, clientOpId, kind: 'validation', ...(code ? { code } : {}), message, retryable: false };
  }
  return {
    ok: false,
    status: st,
    clientOpId,
    kind: st === 508 ? 'depth' : 'backend',
    ...(code ? { code } : {}),
    message,
    retryable: st === 408 || st === 429 || st >= 500,
    ...(retryAfterMs !== undefined ? { retryAfterMs } : {}),
  };
}

export async function dispatchAgentCommand<T = Record<string, unknown>>(
  client: ImpClient,
  binding: DirectStoreBinding,
  opts: {
    readonly op: string;
    readonly door: 'read' | 'two_way' | 'one_way';
    readonly params: Record<string, unknown>;
    readonly storeId?: string;
    readonly targetActor?: string;
    readonly clientOpId?: string;
    readonly timeoutMs?: number;
    readonly ttlMs?: number;
    readonly waitTimeoutMs?: number;
    readonly approval?: CommandApprovalInput;
    readonly signal?: AbortSignal;
  },
): Promise<{ readonly result: T; readonly node: Record<string, unknown>; readonly headSeq: number }> {
  const sig = opts.signal ?? new AbortController().signal;
  const storeId = opts.storeId || 'default';
  const ttlMs = Math.max(5_000, opts.ttlMs ?? 30_000);
  const inlineCmdNodes = new Map<string, { readonly node: NodeRecord; readonly headSeq: number }>();
  let lastNode: Record<string, unknown> = {};
  let lastBodyTruncated = false;
  let commitErr: { readonly status: number; readonly code?: string; readonly kind: string; readonly message: string } | undefined;
  let commitHeadSeq = 0;

  const transport: SyncTransport = {
    connect() {},
    async read(_s, query, readSig) {
      if (query.kind !== 'node') throw new Error(`Unsupported command read kind: ${query.kind}`);
      const cached = inlineCmdNodes.get(query.id);
      if (cached) {
        inlineCmdNodes.delete(query.id);
        if (cached.node.body['body_truncated'] !== true) {
          lastNode = cached.node as unknown as Record<string, unknown>;
          lastBodyTruncated = false;
          return { kind: 'node', node: cached.node, asOfSeq: cached.headSeq } as never;
        }
      }
      const readRes = await directStoreRead<Record<string, unknown>>(
        client,
        binding,
        { Node: { id: query.id } },
        { max_body_bytes: TRANSPORT_NODE_MAX_BODY_BYTES, ...(opts.storeId ? { storeId: opts.storeId } : {}), signal: readSig },
      );
      const rawNode = isObj(readRes.result) && 'Node' in readRes.result ? readRes.result['Node'] : readRes.result;
      if (isObj(rawNode)) lastNode = rawNode;
      lastBodyTruncated = readRes.bodyTruncated === true
        || (isObj(rawNode) && isObj(rawNode['body']) && rawNode['body']['body_truncated'] === true);
      const rec = toNodeRecord(rawNode);
      return { kind: 'node', node: rec, asOfSeq: readRes.asOfSeq || commitHeadSeq } as never;
    },
    async commit(req, commitSig): Promise<TransportCommitResult> {
      const committed = await directStoreCommit(client, binding, {
        preconditions: req.preconditions,
        ops: req.ops,
        clientOpId: req.clientOpId,
        ...(opts.storeId ? { storeId: opts.storeId } : {}),
        signal: commitSig,
      });
      if (!committed.ok) {
        const errKind: CommitErrorKind =
          committed.kind === 'precondition'
          || committed.kind === 'validation'
          || committed.kind === 'permission'
          || committed.kind === 'vetoed'
          || committed.kind === 'idempotency'
          || committed.kind === 'depth'
          || committed.kind === 'backend'
            ? committed.kind
            : 'backend';
        commitErr = {
          status: committed.status,
          ...(committed.code ? { code: committed.code } : {}),
          kind: committed.kind ?? errKind,
          message: committed.message ?? 'Agent command commit failed',
        };
        return {
          ok: false,
          kind: errKind,
          ...(committed.code ? { code: committed.code } : {}),
          message: committed.message ?? 'Agent command commit failed',
          sent: true,
        };
      }
      commitHeadSeq = committed.headSeq ?? 0;
      for (const raw of committed.nodes ?? []) {
        const rec = toNodeRecord(raw);
        if (rec) inlineCmdNodes.set(rec.id, { node: rec, headSeq: commitHeadSeq });
      }
      return { ok: true, headSeq: commitHeadSeq, ...(committed.deduped ? { deduplicated: true } : {}) };
    },
  };

  const { awaitCommandResult, dispatchCommand } = await import('@imp/core/commands');
  const dispatched = await dispatchCommand(transport, {
    storeId,
    op: opts.op,
    door: opts.door,
    params: opts.params as JsonObject,
    ...(opts.clientOpId !== undefined ? { clientOpId: opts.clientOpId } : {}),
    ...(opts.targetActor ? { assignee: opts.targetActor } : {}),
    ...(opts.approval ? { approval: opts.approval } : {}),
    ...(opts.timeoutMs !== undefined ? { timeoutMs: opts.timeoutMs } : {}),
    extraTags: [`op:${opts.op}`],
    ttlMs,
  }, sig);

  if (!dispatched.commit.ok) {
    const ce = commitErr as { readonly status: number; readonly code?: string; readonly kind: string; readonly message: string } | undefined;
    throw Object.assign(new Error(ce?.message ?? dispatched.commit.message), {
      status: ce?.status ?? 400,
      ...(ce?.code ? { code: ce.code } : dispatched.commit.code ? { code: dispatched.commit.code } : {}),
      kind: ce?.kind ?? dispatched.commit.kind,
    });
  }

  const waitTimeoutMs = Math.max(500, opts.waitTimeoutMs ?? 15_000);
  let outcome;
  try {
    outcome = await awaitCommandResult(transport, storeId, dispatched.commandId, sig, { timeoutMs: waitTimeoutMs });
  } catch (err) {
    if ((err as { code?: unknown } | null)?.code === 'E_COMMAND_TIMEOUT') {
      const tags = Array.isArray(lastNode['tags']) ? lastNode['tags'] : [];
      const statusTag = tags.find((t): t is string => typeof t === 'string' && t.startsWith('status:'));
      const commandStatus = statusTag ? statusTag.slice(7) : undefined;
      const body = isObj(lastNode['body']) ? lastNode['body'] : null;
      const claimedBy = typeof body?.['claimed_by'] === 'string' && body['claimed_by'] ? body['claimed_by'] : undefined;
      throw Object.assign(
        new Error(`Command ${opts.op} timed out waiting for the host agent.`),
        {
          status: 504,
          code: 'E_COMMAND_TIMEOUT',
          commandId: dispatched.commandId,
          waitTimeoutMs,
          ...(commandStatus ? { commandStatus } : {}),
          ...(claimedBy ? { claimedBy } : {}),
          ...(opts.targetActor ? { targetActor: opts.targetActor } : {}),
        },
      );
    }
    throw err;
  }
  const lastBody = isObj(lastNode['body']) ? lastNode['body'] : null;
  const bodyTruncated = lastBodyTruncated || lastBody?.['body_truncated'] === true;
  if (outcome.status !== 'succeeded') {
    const errMsg = (typeof outcome.error?.['message'] === 'string' && outcome.error['message'])
      || (typeof outcome.error?.['error'] === 'string' && outcome.error['error'])
      || (bodyTruncated ? `Command ${opts.op} ${outcome.status} (response body was truncated)` : `Command ${opts.op} ${outcome.status}`);
    const errCode = (typeof outcome.error?.['code'] === 'string' && outcome.error['code']) || 'E_AGENT_COMMAND_FAILED';
    const errStatus = errCode === 'E_UPDATE_IN_PROGRESS' ? 409 : errCode === 'E_APPROVAL_REQUIRED' ? 403 : 500;
    const details = isObj(outcome.error?.['details']) ? outcome.error['details'] : undefined;
    const logs = Array.isArray(details?.['logs'])
      ? details['logs'].filter((l): l is string => typeof l === 'string')
      : undefined;
    throw Object.assign(new Error(errMsg), {
      status: errStatus,
      code: errCode,
      commandId: dispatched.commandId,
      commandStatus: outcome.status,
      ...(details ? { details } : {}),
      ...(logs?.length ? { logs } : {}),
    });
  }
  if (bodyTruncated) {
    const bytes = isSafeInt(lastBody?.['body_bytes']) ? ` (${lastBody!['body_bytes']} bytes)` : '';
    throw Object.assign(new Error(`Command ${opts.op} result was truncated${bytes}.`), {
      status: 409,
      code: 'E_BODY_TRUNCATED',
    });
  }
  return {
    result: (outcome.result ?? (lastBody ?? {})) as T,
    node: lastNode,
    headSeq: outcome.headSeq ?? commitHeadSeq,
  };
}

const wirePreToRust = (p: Precondition): unknown => {
  if ('NodeVersion' in p) return { NodeVersion: p.NodeVersion };
  if ('EdgeExists' in p) return { EdgeExists: p.EdgeExists };
  const tv = p.TableVersion;
  return { TableVersion: { table: tv.table, pk: encodeSqlVal(tv.pk), expected: tv.expected } };
};

const wireOpToRust = (op: CommitOp): unknown => {
  if ('TablePut' in op) {
    const vals: Record<string, unknown> = {};
    for (const [k, v] of Object.entries(op.TablePut.values)) vals[k] = encodeSqlVal(v);
    return { TablePut: { ...op.TablePut, pk: encodeSqlVal(op.TablePut.pk), values: vals } };
  }
  if ('TablePatch' in op) {
    const fields: Record<string, unknown> = {};
    for (const [k, v] of Object.entries(op.TablePatch.fields)) fields[k] = encodeSqlVal(v);
    return { TablePatch: { ...op.TablePatch, pk: encodeSqlVal(op.TablePatch.pk), fields } };
  }
  if ('TableDelete' in op) {
    return { TableDelete: { ...op.TableDelete, pk: encodeSqlVal(op.TableDelete.pk) } };
  }
  return op;
};


const READ_MARKERS_TABLE = 'ui_read_markers';
const RM_UTF8 = new TextEncoder();

interface ReadMarkerPrincipalSlot {
  readonly epoch: number;
  principal?: string;
  inflight?: Promise<string | null>;
  ac?: AbortController;
  waiters: number;
}

// Keyed by the per-transport `tripAuth` closure so cached principals stay
// isolated per transport instance and are garbage-collected with it.
const rmPrincipalCache = new WeakMap<object, Map<string, ReadMarkerPrincipalSlot>>();

function readMarkerRowPk(principal: string, scopeKey: string): string {
  return `rm:${RM_UTF8.encode(principal).byteLength}:${principal}:${scopeKey}`;
}

function isRebindableReadMarkerOp(op: CommitOp, preconditions: readonly Precondition[]): boolean {
  if (!('TablePut' in op)) return false;
  const tp = op.TablePut;
  if (tp.table !== READ_MARKERS_TABLE || typeof tp.pk !== 'string') return false;
  const principal = tp.values['principal'];
  const scopeKey = tp.values['scope_key'];
  if (typeof principal !== 'string' || !principal || typeof scopeKey !== 'string' || !scopeKey) return false;
  if (tp.pk !== readMarkerRowPk(principal, scopeKey)) return false;
  if (Object.hasOwn(tp.values, 'id') && tp.values['id'] !== tp.pk) return false;
  // Never rebind a row pinned by a TableVersion precondition from another PK.
  return !preconditions.some(
    (p) => 'TableVersion' in p && p.TableVersion.table === READ_MARKERS_TABLE && p.TableVersion.pk === tp.pk,
  );
}

function rebindReadMarkerOp(
  op: CommitOp,
  preconditions: readonly Precondition[],
  authPrincipal: string,
): CommitOp {
  if (!isRebindableReadMarkerOp(op, preconditions) || !('TablePut' in op)) return op;
  const tp = op.TablePut;
  const scopeKey = tp.values['scope_key'];
  if (tp.values['principal'] === authPrincipal || typeof scopeKey !== 'string') return op;
  const nextPk = readMarkerRowPk(authPrincipal, scopeKey);
  return {
    TablePut: {
      ...tp,
      pk: nextPk,
      values: {
        ...tp.values,
        ...(Object.hasOwn(tp.values, 'id') ? { id: nextPk } : {}),
        principal: authPrincipal,
      },
    },
  };
}

// Outbox read markers may be queued under the static `[ui].user_name` display
// handle (including while offline), whereas Direct-Store enforces self-PK
// ownership against the authenticated caller principal from `/api/auth/status`.
async function resolveReadMarkerPrincipal(opts: {
  readonly client: ImpClient;
  readonly binding: DirectStoreBinding;
  readonly storeId: string;
  readonly storeKey: string;
  readonly cacheOwner: object;
  readonly epoch: number;
  readonly getAuthEpoch: () => number;
  readonly signal: AbortSignal;
}): Promise<string | null> {
  const { client, binding, storeId, storeKey, cacheOwner, epoch, getAuthEpoch, signal } = opts;
  if (signal.aborted) return null;
  let byStore = rmPrincipalCache.get(cacheOwner);
  if (!byStore) {
    byStore = new Map();
    rmPrincipalCache.set(cacheOwner, byStore);
  }
  const map = byStore;
  let slot = map.get(storeKey);
  if (slot && slot.epoch === epoch && slot.principal !== undefined) return slot.principal;
  if (!slot || slot.epoch !== epoch || !slot.inflight) {
    if (slot && slot.epoch !== epoch) slot.ac?.abort();
    const ac = new AbortController();
    const next: ReadMarkerPrincipalSlot = { epoch, ac, waiters: 0 };
    next.inflight = resolveDirectHumanPrincipal(client, binding, storeId, ac.signal).then((p) => {
      delete next.inflight;
      delete next.ac;
      if (map.get(storeKey) !== next) return p;
      if (p !== null && getAuthEpoch() === epoch) next.principal = p;
      else map.delete(storeKey);
      return p;
    });
    slot = next;
    map.set(storeKey, next);
  }
  const active = slot;
  const inflight = active.inflight!;
  active.waiters += 1;
  let released = false;
  return awaitWithAbort(inflight, signal, () => {
    if (released) return;
    released = true;
    active.waiters -= 1;
    if (active.waiters <= 0 && active.inflight) {
      if (map.get(storeKey) === active) map.delete(storeKey);
      active.ac?.abort();
    }
  }).catch(() => null);
}

export async function commitTransportDirect(
  client: ImpClient,
  binding: DirectStoreBinding,
  req: TransportCommitRequest,
  signal: AbortSignal,
  tripAuth: () => void,
  getAuthEpoch: () => number,
): Promise<TransportCommitResult> {
  const wantStore = req.storeId.trim();
  const storeKey = wantStore && wantStore !== 'default' ? wantStore : binding.activeStoreId;
  const hasRm = req.ops.some((op) => isRebindableReadMarkerOp(op, req.preconditions));
  let commitOps = req.ops;
  if (hasRm) {
    if (signal.aborted) {
      return { ok: false, kind: 'network', message: 'Aborted', sent: false };
    }
    const epoch = getAuthEpoch();
    if (epoch < 0) {
      return { ok: false, kind: 'auth_required', message: 'Authentication required', sent: false };
    }
    const authPrincipal = await resolveReadMarkerPrincipal({
      client,
      binding,
      storeId: req.storeId,
      storeKey,
      cacheOwner: tripAuth,
      epoch,
      getAuthEpoch,
      signal,
    });
    if (signal.aborted) {
      return { ok: false, kind: 'network', message: 'Aborted', sent: false };
    }
    if (getAuthEpoch() !== epoch) {
      return { ok: false, kind: 'auth_required', message: 'Authentication required', sent: false };
    }
    if (authPrincipal) {
      commitOps = req.ops.map((op) => rebindReadMarkerOp(op, req.preconditions, authPrincipal));
    }
  }
  const res = await directStoreCommit(client, binding, {
    storeId: req.storeId,
    clientOpId: req.clientOpId,
    preconditions: req.preconditions.map(wirePreToRust),
    ops: commitOps.map(wireOpToRust),
    signal,
  });
  if (res.ok) {
    const newVersions: Record<EntityKey, number> = {};
    const nodeIds: string[] = [];
    for (const n of res.nodes ?? []) {
      const nr = toNodeRecord(n);
      if (nr) {
        nodeIds.push(nr.id);
        newVersions[`node:${nr.id}`] = nr.version;
      }
    }
    return {
      ok: true,
      headSeq: res.headSeq ?? 0,
      ...(nodeIds.length ? { nodeIds } : {}),
      ...(Object.keys(newVersions).length ? { newVersions } : {}),
      ...(res.deduped ? { deduplicated: true } : {}),
    };
  }
  if (res.kind === 'auth_required') {
    rmPrincipalCache.delete(tripAuth);
    tripAuth();
  } else if (hasRm && res.status === 403) {
    rmPrincipalCache.get(tripAuth)?.delete(storeKey);
  }
  return {
    ok: false,
    kind: res.kind ?? 'backend',
    message: res.message ?? 'Commit failed',
    sent: res.status !== 0 || res.kind === 'network',
    ...(res.code ? { code: res.code } : {}),
    ...(res.pending ? { pending: true } : {}),
    ...(res.retryAfterMs !== undefined ? { retryAfterMs: res.retryAfterMs } : {}),
    ...(res.serverRecord !== undefined ? { serverRecord: res.serverRecord } : {}),
    ...(res.serverVersion !== undefined ? { serverVersion: res.serverVersion } : {}),
    ...(res.seq !== undefined ? { seq: res.seq } : {}),
  };
}

export async function probeTransportOpDirect(
  client: ImpClient,
  binding: DirectStoreBinding,
  storeId: string,
  clientOpId: string,
  signal: AbortSignal,
  onAuth: () => Error,
): Promise<OpProbeResult> {
  if (!isValidClientOpId(clientOpId)) throw new Error('Invalid client_op_id');
  const resp = await storeFetch(client, binding, storeId, `${STORE_V1}/ops/${encodeURIComponent(clientOpId)}`, {
    method: 'GET',
    cache: 'no-store',
    headers: { accept: 'application/json' },
    signal,
  });
  if (resp.status === 401) throw onAuth();
  if (resp.status === 404) return { status: 'not_found', committed: false };
  const body: unknown = await resp.json().catch(() => null);
  const rec = isObj(body) && isObj(body['record']) ? body['record'] : {};
  const st = asTrim(rec['status']);
  const outcome = rec['outcome'];
  const bootId = asTrim(rec['boot_id']);
  const code = asTrim(rec['code']);
  if (st === 'committed') {
    return {
      status: 'committed',
      committed: true,
      ...(isSafeInt(rec['seq']) ? { headSeq: rec['seq'] } : {}),
      ...(outcome !== undefined ? { outcome: outcome as JsonObject } : {}),
      ...(bootId ? { bootId } : {}),
      ...(code ? { code } : {}),
    };
  }
  if (st === 'rejected') {
    return {
      status: 'rejected',
      committed: false,
      ...(asTrim(rec['error']) ? { error: asTrim(rec['error']) } : {}),
      ...(outcome !== undefined ? { outcome: outcome as JsonObject } : {}),
      ...(bootId ? { bootId } : {}),
      ...(code ? { code } : {}),
    };
  }
  if (st === 'pending') return { status: 'pending', committed: false, ...(outcome !== undefined ? { outcome: outcome as JsonObject } : {}), ...(bootId ? { bootId } : {}) };
  return { status: 'unknown', committed: false, ...(outcome !== undefined ? { outcome: outcome as JsonObject } : {}), ...(bootId ? { bootId } : {}) };
}

export async function fetchOlderMessagesDirect(
  client: ImpClient,
  binding: DirectStoreBinding,
  req: {
    readonly channel?: string;
    readonly threadRootId?: string;
    readonly cursor: { readonly beforeTs: number; readonly beforeId: string } | null;
    readonly limit?: number;
    readonly storeId?: string;
    readonly signal?: AbortSignal;
  },
): Promise<{ readonly root?: unknown; readonly items: readonly unknown[]; readonly hasMore: boolean; readonly nextCursor: { readonly beforeTs: number; readonly beforeId: string } | null }> {
  const limit = Math.max(1, Math.min(100, Math.trunc(req.limit ?? 75)));
  const callOpts = { ...(req.storeId ? { storeId: req.storeId } : {}), ...(req.signal ? { signal: req.signal } : {}) };
  if (req.threadRootId) {
    const [rootRes, treeRes] = await Promise.all([
      directStoreRead<Record<string, unknown>>(client, binding, { Node: { id: req.threadRootId } }, callOpts),
      directStoreQuery<Record<string, unknown>>(
        client,
        binding,
        {
          op: 'incoming_tree',
          query: {
            root_id: req.threadRootId,
            edge_kinds: ['replies_to'],
            limit,
            ...(req.cursor ? { before_ts: req.cursor.beforeTs, before_id: req.cursor.beforeId } : {}),
          },
        },
        callOpts,
      ),
    ]);
    const rootNode = isObj(rootRes.result) ? rootRes.result['Node'] : undefined;
    const rawItems = Array.isArray(treeRes.result?.['items']) ? treeRes.result['items'] : [];
    const items = rawItems.map((it) => (isObj(it) && 'node' in it ? it['node'] : it));
    const bts = treeRes.result?.['next_before_ts'];
    const bid = typeof treeRes.result?.['next_before_id'] === 'string' ? treeRes.result['next_before_id'] : '';
    const nextCursor = typeof bts === 'number' && Number.isFinite(bts) && bid
      ? { beforeTs: Math.trunc(bts), beforeId: bid }
      : null;
    return {
      ...(rootNode ? { root: rootNode } : {}),
      items,
      hasMore: treeRes.result?.['has_more'] === true && nextCursor !== null,
      nextCursor,
    };
  }
  const ch = (req.channel?.trim() || 'main');
  const qRes = await directStoreQuery<Record<string, unknown>>(
    client,
    binding,
    {
      op: 'tagged_page',
      query: {
        tag: 'message',
        require_tags: [`channel:${ch}`],
        limit,
        ...(req.cursor ? { before_ts: req.cursor.beforeTs, before_id: req.cursor.beforeId } : {}),
      },
    },
    callOpts,
  );
  const rawItems = Array.isArray(qRes.result?.['items']) ? qRes.result['items'] : [];
  const items = rawItems.map((it) => (isObj(it) && 'node' in it ? it['node'] : it));
  const bts = qRes.result?.['next_before_ts'];
  const bid = typeof qRes.result?.['next_before_id'] === 'string' ? qRes.result['next_before_id'] : '';
  const nextCursor = typeof bts === 'number' && Number.isFinite(bts) && bid
    ? { beforeTs: Math.trunc(bts), beforeId: bid }
    : null;
  return {
    items,
    hasMore: qRes.result?.['exhausted'] === false && nextCursor !== null,
    nextCursor,
  };
}

const toNodeHandle = (id: string): string => (/^(human|agent|role|node):/.test(id) ? id : `node:${id}`);

export async function commitReplyDirect(
  client: ImpClient,
  binding: DirectStoreBinding,
  input: {
    readonly clientOpId: string;
    readonly target: { readonly kind: string; readonly threadId?: string | null; readonly taskId?: string };
    readonly body: string;
    readonly mentions: readonly string[];
    readonly attachments: readonly { readonly blobId: string; readonly name: string; readonly mime: string }[];
    readonly channel?: string;
    readonly sourceView?: string;
    readonly storeId?: string;
    readonly storeUid?: string;
  },
  signal?: AbortSignal,
): Promise<{ readonly ok: true; readonly messageId: string; readonly seq?: number; readonly deduped?: boolean } | { readonly ok: false; readonly retryable: boolean; readonly status: number; readonly message: string; readonly code?: string; readonly retryAfterMs?: number }> {
  const ch = (input.channel ?? 'main').trim() || 'main';
  const msgId = `msg:${input.clientOpId}`;
  const { renderBase } = resolveStoreEntry(binding, input.storeId);
  const attLines = input.attachments.map((a) => {
    const url = `${renderBase}${STORE_V1}/blobs/${encodeURIComponent(a.blobId)}`;
    const mime = a.mime.split(';')[0]?.trim().toLowerCase() ?? '';
    return /^image\/(png|jpeg|webp|gif)$/.test(mime) ? `[![${a.name}](${url})](${url})` : `[${a.name}](${url})`;
  });
  const textBody = [input.body, ...attLines].filter((s) => s.length > 0).join('\n\n');
  const tags = ['message', `channel:${ch}`];
  const nodeBody: Record<string, unknown> = {
    body: textBody,
    channel: ch,
    to: [...input.mentions],
    client_op_id: input.clientOpId,
    ...(input.sourceView ? { source_view: input.sourceView } : {}),
  };
  const ops: unknown[] = [{ PutNode: { id: msgId, tags, body: nodeBody } }];
  if (input.target.kind === 'thread' && input.target.threadId) {
    nodeBody['thread_id'] = input.target.threadId;
    ops.push({ PutEdge: { src: msgId, dst: toNodeHandle(input.target.threadId), kind: 'replies_to' } });
  } else if (input.target.kind === 'task' && input.target.taskId) {
    nodeBody['node_id'] = input.target.taskId;
    if (input.target.threadId) nodeBody['thread_id'] = input.target.threadId;
    ops.push({ PutEdge: { src: msgId, dst: toNodeHandle(input.target.threadId || input.target.taskId), kind: 'replies_to' } });
  }
  const res = await directStoreCommit(client, binding, {
    preconditions: [{ NodeVersion: { id: msgId, expected: 0 } }],
    ops,
    clientOpId: input.clientOpId,
    ...(input.storeId ? { storeId: input.storeId } : {}),
    ...(input.storeUid ? { storeUid: input.storeUid } : {}),
    ...(signal ? { signal } : {}),
  });
  if (res.ok) {
    return {
      ok: true,
      messageId: msgId,
      ...(res.headSeq !== undefined ? { seq: res.headSeq } : {}),
      ...(res.deduped ? { deduped: true } : {}),
    };
  }
  return {
    ok: false,
    retryable: Boolean(res.retryable),
    status: res.status,
    message: res.message ?? 'Reply failed',
    ...(res.code ? { code: res.code } : {}),
    ...(res.retryAfterMs !== undefined ? { retryAfterMs: res.retryAfterMs } : {}),
  };
}

export async function uploadBlobDirect(
  client: ImpClient,
  binding: DirectStoreBinding,
  data: BodyInit,
  opts?: { readonly contentType?: string; readonly storeId?: string; readonly signal?: AbortSignal },
): Promise<{ readonly id: string; readonly sha256: string; readonly mime_type: string; readonly size_bytes: number }> {
  const resp = await storeFetch(client, binding, opts?.storeId, `${STORE_V1}/blobs`, {
    method: 'POST',
    headers: { 'content-type': opts?.contentType ?? 'application/octet-stream' },
    body: data,
    ...(opts?.signal ? { signal: opts.signal } : {}),
  });
  const body: unknown = await resp.json().catch(() => null);
  const obj = isObj(body) ? body : {};
  const sha = asTrim(obj['sha256']) || asTrim(obj['id']);
  if (!resp.ok || !sha) {
    const retryAfterMs = parseRetryAfterMs(resp.headers.get('retry-after'));
    throw Object.assign(new Error(asTrim(obj['error']) || `Blob upload failed (${resp.status})`), {
      status: resp.status,
      ...(retryAfterMs !== undefined ? { retryAfterMs } : {}),
    });
  }
  return {
    id: asTrim(obj['id']) || sha,
    sha256: sha,
    mime_type: asTrim(obj['mime_type']) || opts?.contentType || 'application/octet-stream',
    size_bytes: isSafeInt(obj['size_bytes']) ? obj['size_bytes'] : 0,
  };
}

const canonicalFeedbackImageMime = (raw: string): 'image/png' | 'image/jpeg' | 'image/webp' | 'image/gif' => {
  const essence = raw.split(';')[0]?.trim().toLowerCase() ?? '';
  if (essence === 'image/jpeg' || essence === 'image/jpg') return 'image/jpeg';
  if (essence === 'image/webp') return 'image/webp';
  if (essence === 'image/gif') return 'image/gif';
  return 'image/png';
};

const sanitizeFeedbackFilename = (raw: string | undefined, idx: number, mime: string): string => {
  const trimmed = asTrim(raw);
  if (trimmed && SAFE_IMAGE_FILENAME_RE.test(trimmed) && SAFE_IMAGE_EXT_RE.test(trimmed)) {
    return trimmed;
  }
  const ext = mime === 'image/jpeg' ? 'jpg' : mime === 'image/webp' ? 'webp' : mime === 'image/gif' ? 'gif' : 'png';
  const base = trimmed.split(/[/\\]/).pop()?.split('.')[0] ?? '';
  const cleaned = base.slice(0, 32).replace(/[^A-Za-z0-9_-]/g, '_').replace(/^_+|_+$/g, '');
  const stem = cleaned || 'screenshot';
  return `${stem}-${String(idx + 1).padStart(2, '0')}.${ext}`;
};

const formatDirectFeedbackText = (title: string, body: string, context: Record<string, unknown>): string => {
  let out = `**Feedback: ${title}**`;
  const bt = body.trim();
  if (bt) out += `\n\n${bt}`;
  const parts: string[] = [];
  const str = (m: Record<string, unknown>, k: string): string => asStr(m[k]);
  const pane = isObj(context['pane']) ? context['pane'] : null;
  if (pane) {
    const pid = str(pane, 'pane_id') || str(pane, 'id');
    if (pid) parts.push(`pane=${pid}`);
    if (str(pane, 'widget')) parts.push(`widget=${str(pane, 'widget')}`);
    if (str(pane, 'title')) parts.push(`pane_title=${str(pane, 'title')}`);
    if (str(pane, 'plugin_id')) parts.push(`plugin=${str(pane, 'plugin_id')}`);
  }
  if (str(context, 'url')) parts.push(`url=${str(context, 'url')}`);
  if (str(context, 'store_id')) parts.push(`store=${str(context, 'store_id')}`);
  const win = str(context, 'window') || (pane ? str(pane, 'window') || str(pane, 'window_id') : '');
  if (win) parts.push(`window=${win}`);
  if (str(context, 'viewport')) {
    parts.push(`viewport=${str(context, 'viewport')}`);
  } else if (isObj(context['viewport'])) {
    const vp = context['viewport'];
    if (typeof vp['width'] === 'number' && Number.isFinite(vp['width']) && typeof vp['height'] === 'number' && Number.isFinite(vp['height'])) {
      parts.push(`viewport=${Math.trunc(vp['width'])}x${Math.trunc(vp['height'])}`);
    }
  }
  if (str(context, 'thread_id')) parts.push(`thread=${str(context, 'thread_id')}`);
  if (Array.isArray(context['errors']) && context['errors'].length > 0) {
    parts.push(`console_errors=${context['errors'].length}`);
  }
  if (parts.length > 0) out += `\n\n_Context:_ ${parts.join(' · ')}`;
  return out;
};

const readBootFeedbackChannel = (): string | undefined => {
  const g = globalThis as Record<string, unknown>;
  const boot = g['__impBootPlugins'];
  if (isObj(boot)) {
    const ch = normalizeFeedbackChannel(boot['feedback_channel'] ?? boot['feedbackChannel']);
    if (ch) return ch;
  }
  if (typeof document !== 'undefined') {
    const el = document.getElementById?.('imp-mvp-plugins');
    if (el && el.tagName === 'SCRIPT') {
      const raw = el.textContent?.trim() ?? '';
      if (raw) {
        try {
          const parsed: unknown = JSON.parse(raw);
          if (isObj(parsed)) {
            const ch = normalizeFeedbackChannel(parsed['feedback_channel'] ?? parsed['feedbackChannel']);
            if (ch) return ch;
          }
        } catch { /* ignore */ }
      }
    }
  }
  return undefined;
};

const extractPolicyFeedbackChannel = (body: Record<string, unknown>): string | undefined => {
  const direct = normalizeFeedbackChannel(body['ui.feedback.channel'] ?? body['feedback_channel']);
  if (direct) return direct;
  const ui = isObj(body['ui']) ? body['ui'] : null;
  const fb = ui && isObj(ui['feedback']) ? ui['feedback'] : null;
  return fb ? normalizeFeedbackChannel(fb['channel']) : undefined;
};

const resolveFeedbackChannelDirect = async (
  client: ImpClient,
  binding: DirectStoreBinding,
  explicitChannel: string | undefined,
  storeId: string | undefined,
  signal: AbortSignal | undefined,
): Promise<string> => {
  const immediate =
    normalizeFeedbackChannel(explicitChannel)
    ?? readBootFeedbackChannel()
    ?? normalizeFeedbackChannel(binding.feedbackChannel)
    ?? normalizeFeedbackChannel(binding.config.feedbackChannel);
  if (immediate) return immediate;
  try {
    const { result } = await directStoreRead<Record<string, unknown>>(
      client,
      binding,
      { Node: { id: 'policy:store.settings' } },
      { max_body_bytes: TRANSPORT_NODE_MAX_BODY_BYTES, ...(storeId ? { storeId } : {}), ...(signal ? { signal } : {}) },
    );
    const node = isObj(result) && isObj(result['Node']) ? result['Node'] : null;
    if (node && node['deleted'] !== true && isObj(node['body'])) {
      const fromPolicy = extractPolicyFeedbackChannel(node['body']);
      if (fromPolicy) return fromPolicy;
    }
  } catch (err) {
    if (signal?.aborted || (err instanceof Error && err.name === 'AbortError')) throw err;
  }
  return 'main';
};

const memoFeedbackTimestampMs = (memoKey: string): number => {
  const hit = feedbackOpCreatedMs.get(memoKey);
  if (hit !== undefined) return hit;
  const ts = Date.now();
  feedbackOpCreatedMs.set(memoKey, ts);
  while (feedbackOpCreatedMs.size > FEEDBACK_OP_MEMO_MAX) {
    const oldest = feedbackOpCreatedMs.keys().next().value as string | undefined;
    if (oldest === undefined) break;
    feedbackOpCreatedMs.delete(oldest);
  }
  return ts;
};

export interface DirectFeedbackAttachment {
  readonly blob_id: string;
  readonly sha256: string;
  readonly filename: string;
  readonly mime_type: string;
  readonly size_bytes: number;
  readonly url: string;
  readonly width?: number;
  readonly height?: number;
}

export async function submitFeedbackDirect(
  client: ImpClient,
  binding: DirectStoreBinding,
  req: {
    readonly title: string;
    readonly body: string;
    readonly images: readonly { readonly name?: string; readonly data_url?: string; readonly dataUrl?: string; readonly width?: number; readonly height?: number }[];
    readonly clientOpId: string;
    readonly context: unknown;
    readonly channel?: string;
  },
  storeId?: string,
  signal?: AbortSignal,
): Promise<{ readonly ok: true; readonly id: string; readonly seq?: number; readonly deduped?: boolean } | { readonly ok: false; readonly retryable: boolean; readonly status: number; readonly message: string; readonly code?: string; readonly retryAfterMs?: number }> {
  const { entry, renderBase } = resolveStoreEntry(binding, storeId);
  const uploaded: DirectFeedbackAttachment[] = [];
  const seenBlobs = new Set<string>();
  for (const img of req.images) {
    const rawUrl = img.data_url ?? img.dataUrl ?? '';
    const m = /^data:([^;]+);base64,([\s\S]+)$/.exec(rawUrl.trim());
    if (!m) continue;
    const declaredMime = m[1]!;
    const b64 = m[2]!.replace(/\s+/g, '');
    const binStr = typeof atob === 'function' ? atob(b64) : '';
    const bytes = new Uint8Array(binStr.length);
    for (let i = 0; i < binStr.length; i++) bytes[i] = binStr.charCodeAt(i);
    const meta = await uploadBlobDirect(client, binding, bytes, {
      contentType: declaredMime,
      ...(storeId ? { storeId } : {}),
      ...(signal ? { signal } : {}),
    });
    const rawBlobId = (meta.sha256 || meta.id).trim();
    if (!BLOB_SHA256_RE.test(rawBlobId)) {
      throw Object.assign(new Error(`Invalid blob_id returned by store: ${rawBlobId}`), {
        status: 502,
        code: 'E_INVALID_BLOB_ID',
      });
    }
    const blobId = rawBlobId.toLowerCase();
    if (seenBlobs.has(blobId)) continue;
    seenBlobs.add(blobId);
    const mimeType = canonicalFeedbackImageMime(meta.mime_type || declaredMime);
    const filename = sanitizeFeedbackFilename(img.name, uploaded.length, mimeType);
    const sizeBytes = meta.size_bytes > 0 ? meta.size_bytes : bytes.byteLength;
    const width = typeof img.width === 'number' && Number.isFinite(img.width) && img.width > 0 ? Math.trunc(img.width) : undefined;
    const height = typeof img.height === 'number' && Number.isFinite(img.height) && img.height > 0 ? Math.trunc(img.height) : undefined;
    uploaded.push({
      blob_id: blobId,
      sha256: blobId,
      filename,
      mime_type: mimeType,
      size_bytes: sizeBytes,
      url: `${renderBase}${STORE_V1}/blobs/${blobId}`,
      ...(width !== undefined ? { width } : {}),
      ...(height !== undefined ? { height } : {}),
    });
  }
  const channel = await resolveFeedbackChannelDirect(client, binding, req.channel, storeId, signal);
  const title = req.title.trim();
  const body = req.body.trim();
  const context: Record<string, unknown> = isObj(req.context) ? req.context : {};
  const text = formatDirectFeedbackText(title, body, context);
  const nowMs = memoFeedbackTimestampMs(`${entry.id}\0${req.clientOpId}`);
  const fbId = `fb:${req.clientOpId}`;
  const tags: string[] = [
    'message',
    'feedback',
    'status:open',
    ...(uploaded.length > 0 ? ['has-attachments'] : []),
    `channel:${channel}`,
  ];
  const ops: unknown[] = [
    {
      PutNode: {
        id: fbId,
        tags,
        body: {
          title,
          body,
          text,
          status: 'open',
          channel,
          created_at: nowMs,
          created_ms: nowMs,
          updated_ms: nowMs,
          client_op_id: req.clientOpId,
          context,
          attachments: uploaded,
        },
      },
    },
  ];
  for (const att of uploaded) {
    ops.push({ PutEdge: { src: fbId, dst: toNodeHandle(`blob:${att.sha256}`), kind: 'relates_to' } });
  }
  ops.push({
    EmitEvent: {
      kind: 'message',
      target: fbId,
      payload: {
        tags,
        message_id: fbId,
        body: text,
        channel,
      },
    },
  });
  const res = await directStoreCommit(client, binding, {
    preconditions: [{ NodeVersion: { id: fbId, expected: 0 } }],
    ops,
    clientOpId: req.clientOpId,
    ...(storeId ? { storeId } : {}),
    ...(signal ? { signal } : {}),
  });
  if (res.ok) {
    return {
      ok: true,
      id: fbId,
      ...(res.headSeq !== undefined ? { seq: res.headSeq } : {}),
      ...(res.deduped ? { deduped: true } : {}),
    };
  }
  return {
    ok: false,
    retryable: Boolean(res.retryable),
    status: res.status,
    message: res.message ?? 'Feedback failed',
    ...(res.code ? { code: res.code } : {}),
    ...(res.retryAfterMs !== undefined ? { retryAfterMs: res.retryAfterMs } : {}),
  };
}

export async function respondApprovalDirect(
  client: ImpClient,
  binding: DirectStoreBinding,
  input: {
    readonly id: string;
    readonly decision: string;
    readonly amendedTarget?: string;
    readonly ttlSecs?: number;
    readonly nodeVersion?: number;
    readonly storeId?: string;
    readonly clientOpId?: string;
    readonly signal?: AbortSignal;
  },
): Promise<DirectCommitOutcome> {
  const patch: Record<string, unknown> = {
    status: 'resolved',
    decision: input.decision,
    ...(input.decision === 'amend' && input.amendedTarget !== undefined ? { amended_target: input.amendedTarget } : {}),
    ...(typeof input.ttlSecs === 'number' && Number.isFinite(input.ttlSecs) && input.ttlSecs >= 0
      ? { ttl_secs: Math.floor(input.ttlSecs) }
      : {}),
  };
  const preconditions: unknown[] =
    typeof input.nodeVersion === 'number' && input.nodeVersion > 0
      ? [{ NodeVersion: { id: input.id, expected: input.nodeVersion } }]
      : [];
  return directStoreCommit(client, binding, {
    preconditions,
    ops: [
      { PatchNode: { id: input.id, patch } },
      { RemoveTags: { id: input.id, tags: ['status:pending'] } },
      { AddTags: { id: input.id, tags: ['status:resolved'] } },
    ],
    ...(input.clientOpId ? { clientOpId: input.clientOpId } : {}),
    ...(input.storeId ? { storeId: input.storeId } : {}),
    ...(input.signal ? { signal: input.signal } : {}),
  });
}

export async function fetchUiConstructionsDirect(
  client: ImpClient,
  binding: DirectStoreBinding,
  opts?: { readonly storeId?: string; readonly signal?: AbortSignal },
): Promise<readonly unknown[]> {
  const { result } = await directStoreRead<Record<string, unknown>>(
    client,
    binding,
    { Nodes: { tags: ['ui_construction'], limit: 64 } },
    opts,
  );
  return Array.isArray(result['Nodes']) ? result['Nodes'] : [];
}

function validateUserNavRailPatch(
  entry: { readonly op: string; readonly value?: unknown },
): { readonly ok: true; readonly patch: ParsedNavRailPatch } | { readonly ok: false; readonly error: string } {
  if (entry.op === 'unset') {
    return { ok: true, patch: { hasLayout: true, layout: null, hasCollapsed: false, collapsed: false } };
  }
  if (entry.op !== 'set') return { ok: false, error: `unsupported op '${entry.op}' for ui.nav_rail` };
  if (entry.value === null || entry.value === undefined) {
    return { ok: true, patch: { hasLayout: true, layout: null, hasCollapsed: false, collapsed: false } };
  }
  if (!isObj(entry.value)) {
    return { ok: false, error: 'ui.nav_rail must be an object or null' };
  }
  for (const k of Object.keys(entry.value)) {
    if (k !== 'order' && k !== 'unpinned' && k !== 'collapsed') {
      return { ok: false, error: `ui.nav_rail contains unsupported key '${k}'` };
    }
  }
  const hasCollapsed = Object.hasOwn(entry.value, 'collapsed');
  let collapsed = false;
  if (hasCollapsed) {
    const rawCollapsed = entry.value['collapsed'];
    if (rawCollapsed !== null && rawCollapsed !== undefined && typeof rawCollapsed !== 'boolean') {
      return { ok: false, error: 'ui.nav_rail.collapsed must be a boolean or null' };
    }
    collapsed = rawCollapsed === true;
  }
  const hasLayout = Object.hasOwn(entry.value, 'order') || Object.hasOwn(entry.value, 'unpinned') || !hasCollapsed;
  if (!hasLayout) {
    return { ok: true, patch: { hasLayout: false, layout: null, hasCollapsed, collapsed } };
  }
  const rawOrder = entry.value['order'] === undefined || entry.value['order'] === null ? [] : entry.value['order'];
  const rawUnpinned = entry.value['unpinned'] === undefined || entry.value['unpinned'] === null ? [] : entry.value['unpinned'];
  if (!Array.isArray(rawOrder) || !Array.isArray(rawUnpinned)) {
    return { ok: false, error: 'ui.nav_rail.order and ui.nav_rail.unpinned must be arrays of page IDs' };
  }
  const clean = normalizeWorkbenchNavLayout({ pinned: rawOrder, unpinned: rawUnpinned });
  const cleanOrderLen = clean?.pinned.length ?? 0;
  const cleanUnpinnedLen = clean?.unpinned.length ?? 0;
  if (cleanOrderLen !== rawOrder.length || cleanUnpinnedLen !== rawUnpinned.length) {
    return { ok: false, error: 'ui.nav_rail contains invalid, reserved, duplicate, overlapping, or excess page IDs' };
  }
  return { ok: true, patch: { hasLayout: true, layout: clean, hasCollapsed, collapsed } };
}

function sameRawNavRail(a: Record<string, unknown> | null, b: Record<string, unknown>): boolean {
  const bKeys = Object.keys(b);
  if (!a) return bKeys.length === 0;
  const aKeys = Object.keys(a);
  if (aKeys.length !== bKeys.length) return false;
  for (const k of bKeys) {
    if (!Object.hasOwn(a, k)) return false;
    const av = a[k];
    const bv = b[k];
    if (Array.isArray(av) && Array.isArray(bv)) {
      if (av.length !== bv.length || av.some((x, i) => x !== bv[i])) return false;
    } else if (av !== bv) {
      return false;
    }
  }
  return true;
}

/** Resolves the authenticated `human:*` principal and `read_only` flag from `/api/auth/status`. */
export async function resolveDirectHumanAuth(
  client: ImpClient,
  binding: DirectStoreBinding,
  storeId?: string,
  signal?: AbortSignal,
): Promise<{ readonly principal: string; readonly readOnly: boolean } | null> {
  try {
    const resp = await storeFetch(client, binding, storeId, '/api/auth/status', {
      method: 'GET',
      cache: 'no-store',
      headers: { accept: 'application/json' },
      ...(signal ? { signal } : {}),
    });
    if (!resp.ok) return null;
    const body: unknown = await resp.json().catch(() => null);
    if (!isObj(body) || body['authenticated'] !== true) return null;
    const principal = asTrim(body['principal']);
    if (!USER_PREFS_PRINCIPAL_RE.test(principal)) return null;
    return { principal, readOnly: body['read_only'] === true };
  } catch {
    return null;
  }
}

/** Resolves the authenticated `human:*` principal from `/api/auth/status`, or `null` when absent. */
export async function resolveDirectHumanPrincipal(
  client: ImpClient,
  binding: DirectStoreBinding,
  storeId?: string,
  signal?: AbortSignal,
): Promise<string | null> {
  return (await resolveDirectHumanAuth(client, binding, storeId, signal))?.principal ?? null;
}

async function commitUserNavRailPatch(
  client: ImpClient,
  binding: DirectStoreBinding,
  principal: string,
  patch: ParsedNavRailPatch,
  opts?: {
    readonly storeId?: string;
    readonly signal?: AbortSignal;
    readonly clientOpId?: string;
    readonly keepalive?: boolean;
    readonly skipIfUnchanged?: boolean;
  },
): Promise<
  | { readonly ok: true; readonly navRail: UserNavRailPref | null; readonly wrote: boolean }
  | { readonly ok: false; readonly status: number; readonly code?: string; readonly error: string }
> {
  const nodeId = `state:${principal}:ui.prefs`;
  const readOpts = { ...(opts?.storeId ? { storeId: opts.storeId } : {}), ...(opts?.signal ? { signal: opts.signal } : {}) };
  const rd = await directStoreRead<Record<string, unknown>>(
    client,
    binding,
    { Node: { id: nodeId } },
    { ...readOpts, max_body_bytes: USER_PREFS_MAX_BODY_BYTES },
  );
  const existing = isObj(rd.result['Node']) && rd.result['Node']['deleted'] !== true ? rd.result['Node'] : null;
  if (existing && asTrim(existing['owner']) !== principal) {
    return { ok: false, status: 403, code: 'E_FORBIDDEN', error: 'User preferences node is not owned by caller' };
  }
  if (existing && (rd.bodyTruncated || isTruncatedPrefsNode(existing))) {
    return { ok: false, status: 409, code: 'E_BODY_TRUNCATED', error: 'User preferences node exceeded inline read limit' };
  }
  const curVer = existing && isSafeInt(existing['version']) ? existing['version'] : 0;
  const curBody = existing && isObj(existing['body']) ? existing['body'] : {};
  const curNav = isObj(curBody['nav_rail']) ? curBody['nav_rail'] : null;
  const mergedNav: Record<string, unknown> = {};
  if (patch.hasCollapsed) {
    if (patch.collapsed) mergedNav['collapsed'] = true;
  } else if (curNav && typeof curNav['collapsed'] === 'boolean') {
    mergedNav['collapsed'] = curNav['collapsed'];
  }
  if (patch.hasLayout) {
    if (patch.layout && patch.layout.pinned.length > 0) mergedNav['order'] = [...patch.layout.pinned];
    if (patch.layout && patch.layout.unpinned.length > 0) mergedNav['unpinned'] = [...patch.layout.unpinned];
  } else if (curNav) {
    const curLayout = normalizeWorkbenchNavLayout({ pinned: curNav['order'], unpinned: curNav['unpinned'] });
    if (curLayout && curLayout.pinned.length > 0) mergedNav['order'] = [...curLayout.pinned];
    if (curLayout && curLayout.unpinned.length > 0) mergedNav['unpinned'] = [...curLayout.unpinned];
  }
  const hasMerged = Object.keys(mergedNav).length > 0;
  const normMerged = hasMerged ? normalizeUserNavRailPref(mergedNav) : null;
  if (!existing && !hasMerged) {
    return { ok: true, navRail: null, wrote: false };
  }
  if (opts?.skipIfUnchanged && sameRawNavRail(curNav, mergedNav)) {
    return { ok: true, navRail: normMerged, wrote: false };
  }
  const nextBody: Record<string, unknown> = { ...curBody };
  if (hasMerged) nextBody['nav_rail'] = mergedNav;
  else delete nextBody['nav_rail'];
  const res = await directStoreCommit(client, binding, {
    preconditions: [{ NodeVersion: { id: nodeId, expected: curVer } }],
    ops: [
      {
        PutNode: {
          id: nodeId,
          tags: [...USER_PREFS_TAGS],
          owner: principal,
          body: nextBody,
        },
      },
    ],
    ...(opts?.clientOpId ? { clientOpId: opts.clientOpId } : {}),
    ...(opts?.keepalive ? { keepalive: true } : {}),
    ...readOpts,
  });
  if (!res.ok) {
    return {
      ok: false,
      status: res.status,
      ...(res.code ? { code: res.code } : {}),
      error: res.message ?? 'Navigation preferences update failed',
    };
  }
  return { ok: true, navRail: normMerged, wrote: true };
}

function mergePendingNavPatch(cur: ParsedNavRailPatch | null, next: Partial<{ l: WorkbenchNavLayout | null; c: boolean }>): ParsedNavRailPatch {
  const out: ParsedNavRailPatch = cur
    ? { ...cur }
    : { hasLayout: false, layout: null, hasCollapsed: false, collapsed: false };
  if ('l' in next) {
    out.hasLayout = true;
    out.layout = normalizeWorkbenchNavLayout(next.l ?? null);
  }
  if (typeof next.c === 'boolean') {
    out.hasCollapsed = true;
    out.collapsed = next.c;
  }
  return out;
}

function applySavedNavToSnapshot(host: UserNavRailSyncHost, navRail: UserNavRailPref | null): void {
  const snap = host.getSnap?.();
  if (!snap || !host.setSnap) return;
  const prevVals = isObj(snap['values']) ? snap['values'] : {};
  const prevUi = isObj(prevVals['ui']) ? { ...prevVals['ui'] } : {};
  if (navRail) prevUi['nav_rail'] = navRail;
  else delete prevUi['nav_rail'];
  const nextVals: Record<string, unknown> = { ...prevVals };
  if (Object.keys(prevUi).length > 0) nextVals['ui'] = prevUi;
  else delete nextVals['ui'];
  const prevMeta = isObj(snap['meta']) ? snap['meta'] : {};
  const nextMeta = {
    ...prevMeta,
    [NAV_RAIL_SETTING_PATH]: navRail
      ? { source: 'user' as const, modified: true }
      : { source: 'default' as const, modified: false },
  };
  host.setSnap({ ...snap, values: nextVals, meta: nextMeta });
}

export function drainUserNavRailSync(st: NavRailSyncState): Promise<void> {
  if (st.inflight) return st.inflightPromise ?? Promise.resolve();
  const host = st.host;
  if (!host || host.signal.aborted || st.forbidden || !st.pending || host.isOffline()) return Promise.resolve();
  const ep = st.epoch;
  st.inflight = true;
  const fac = new AbortController();
  st.flightAc = fac;
  const onAbort = (): void => fac.abort();
  host.signal.addEventListener('abort', onAbort, { once: true });
  const alive = (): boolean => !host.signal.aborted && !fac.signal.aborted && st.epoch === ep;
  const peekPending = (): ParsedNavRailPatch | null => st.pending;
  const takePending = (): ParsedNavRailPatch | null => { const p = st.pending; st.pending = null; return p; };
  const requeue = (base: ParsedNavRailPatch): void => {
    const newer = peekPending();
    st.pending = newer
      ? mergePendingNavPatch(base, {
          ...(newer.hasLayout ? { l: newer.layout } : {}),
          ...(newer.hasCollapsed ? { c: newer.collapsed } : {}),
        })
      : base;
  };
  const run = (async (): Promise<void> => {
  try {
    while (alive() && peekPending() && !st.forbidden) {
      if (host.isOffline()) break;
      let batch = takePending()!;
      st.inflightLayout = batch.hasLayout;
      st.inflightCollapsed = batch.hasCollapsed;
      if (!st.auth) {
        const auth = await resolveDirectHumanAuth(host.client, host.binding, undefined, fac.signal);
        if (!alive()) break;
        st.auth = auth;
        if (!st.auth) {
          // Re-queue on transient/offline failure; leave local layout intact.
          if (host.isOffline()) requeue(batch);
          break;
        }
      }
      if (st.auth.readOnly) {
        st.forbidden = true;
        st.pending = null;
        break;
      }
      let committed: { readonly navRail: UserNavRailPref | null } | null = null;
      let retryLater = false;
      for (let attempt = 0; attempt <= NAV_RAIL_SYNC_MAX_CAS_RETRIES; attempt++) {
        const newer = takePending();
        if (newer) {
          if (newer.hasLayout) { batch = { ...batch, hasLayout: true, layout: newer.layout }; st.inflightLayout = true; }
          if (newer.hasCollapsed) { batch = { ...batch, hasCollapsed: true, collapsed: newer.collapsed }; st.inflightCollapsed = true; }
        }
        let res: Awaited<ReturnType<typeof commitUserNavRailPatch>>;
        try {
          res = await commitUserNavRailPatch(host.client, host.binding, st.auth.principal, batch, {
            signal: fac.signal,
            keepalive: true,
            skipIfUnchanged: true,
          });
        } catch (err: unknown) {
          const rec = typeof err === 'object' && err !== null ? (err as { status?: unknown; code?: unknown }) : null;
          const status = typeof rec?.status === 'number' ? rec.status : 0;
          const code = typeof rec?.code === 'string' ? rec.code : undefined;
          res = { ok: false, status, ...(code ? { code } : {}), error: err instanceof Error ? err.message : String(err) };
        }
        if (!alive()) return;
        if (res.ok) {
          committed = { navRail: res.navRail };
          break;
        }
        if (res.status === 409 && res.code !== 'E_BODY_TRUNCATED' && attempt < NAV_RAIL_SYNC_MAX_CAS_RETRIES) {
          continue;
        }
        if (res.status === 401) {
          st.auth = null;
          st.pending = null;
          break;
        }
        if (res.status === 403) {
          st.auth = null;
          st.forbidden = true;
          st.pending = null;
          break;
        }
        if (res.status === 0 || res.status >= 500) retryLater = true;
        break;
      }
      if (!alive()) break;
      if (committed) {
        st.writeGen += 1;
        const nextPending = peekPending();
        if (batch.hasLayout && !nextPending?.hasLayout && sameWorkbenchNavLayout(host.getLayout(), batch.layout)) {
          host.applyLayout(batch.layout);
        }
        if (batch.hasCollapsed && !nextPending?.hasCollapsed && host.getCollapsed() === batch.collapsed) {
          writePrefKey(host.storage, `${host.hintKey}:rcfg`, batch.collapsed ? '1' : null);
        }
        if (!nextPending) applySavedNavToSnapshot(host, committed.navRail);
      } else if (retryLater) {
        requeue(batch);
        break;
      }
    }
  } finally {
    host.signal.removeEventListener('abort', onAbort);
    if (st.flightAc === fac) {
      st.flightAc = null;
      st.inflight = false;
      st.inflightPromise = null;
      st.inflightLayout = false;
      st.inflightCollapsed = false;
    }
  }
  })();
  if (st.inflight) st.inflightPromise = run;
  return run;
}

export function enqueueUserNavRailPatch(
  host: UserNavRailSyncHost,
  patch: Partial<{ l: WorkbenchNavLayout | null; c: boolean }>,
): Promise<void> {
  const st = getNavRailSyncState(host.binding);
  st.host = host;
  if (st.forbidden) return Promise.resolve();
  st.writeGen += 1;
  st.pending = mergePendingNavPatch(st.pending, patch);
  if (st.onlineBound !== host.signal && typeof globalThis.addEventListener === 'function') {
    st.onlineBound = host.signal;
    globalThis.addEventListener('online', () => {
      if (st.host && !st.host.signal.aborted && st.pending) void drainUserNavRailSync(st);
    }, { signal: host.signal });
  }
  return drainUserNavRailSync(st);
}

export async function patchSettingsDirect(
  client: ImpClient,
  binding: DirectStoreBinding,
  baseHash: string,
  ops: readonly { readonly op: string; readonly path: string; readonly value?: unknown }[],
  opts?: { readonly storeId?: string; readonly validateOnly?: boolean; readonly signal?: AbortSignal; readonly clientOpId?: string },
): Promise<{
  readonly ok: boolean;
  readonly changedPaths?: readonly string[];
  readonly wrote?: boolean;
  readonly status?: number;
  readonly code?: string;
  readonly error?: string;
  readonly currentBaseHash?: string;
}> {
  const storePatch: Record<string, unknown> = {};
  const hostOps: { readonly op: string; readonly path: string; readonly value?: unknown }[] = [];
  const changedPaths: string[] = [];
  let navRailPatch: ParsedNavRailPatch | null = null;
  for (const entry of ops) {
    changedPaths.push(entry.path);
    if (entry.path === NAV_RAIL_SETTING_PATH) {
      const checked = validateUserNavRailPatch(entry);
      if (!checked.ok) return { ok: false, status: 400, code: 'E_VALIDATION', error: checked.error };
      navRailPatch = mergePendingNavPatch(navRailPatch, {
        ...(checked.patch.hasLayout ? { l: checked.patch.layout } : {}),
        ...(checked.patch.hasCollapsed ? { c: checked.patch.collapsed } : {}),
      });
    } else if (entry.path.startsWith('models.') || entry.path.startsWith('store.') || entry.path.startsWith('channels.')) {
      storePatch[entry.path] = entry.op === 'unset' ? null : (entry.value ?? null);
    } else {
      hostOps.push(entry);
    }
  }
  if (navRailPatch && !opts?.validateOnly) {
    const principal = await resolveDirectHumanPrincipal(client, binding, opts?.storeId, opts?.signal);
    if (!principal) {
      return { ok: false, status: 403, code: 'E_FORBIDDEN', error: 'Authenticated human principal required to update navigation preferences' };
    }
    const res = await commitUserNavRailPatch(client, binding, principal, navRailPatch, {
      ...(opts?.clientOpId && Object.keys(storePatch).length === 0 ? { clientOpId: opts.clientOpId } : {}),
      ...(opts?.storeId ? { storeId: opts.storeId } : {}),
      ...(opts?.signal ? { signal: opts.signal } : {}),
    });
    if (!res.ok) return res;
    getNavRailSyncState(binding).writeGen += 1;
  }
  if (Object.keys(storePatch).length > 0 && !opts?.validateOnly) {
    const m = /^v(\d+)$/.exec(baseHash.trim());
    const expected = m ? Number(m[1]) : 0;
    const res = await directStoreCommit(client, binding, {
      preconditions: m ? [{ NodeVersion: { id: 'policy:store.settings', expected } }] : [],
      ops: [
        {
          PatchNode: {
            id: 'policy:store.settings',
            patch: storePatch,
          },
        },
      ],
      ...(opts?.clientOpId ? { clientOpId: opts.clientOpId } : {}),
      ...(opts?.storeId ? { storeId: opts.storeId } : {}),
      ...(opts?.signal ? { signal: opts.signal } : {}),
    });
    if (!res.ok) {
      return {
        ok: false,
        status: res.status,
        ...(res.code ? { code: res.code } : {}),
        error: res.message ?? 'Settings patch failed',
        ...(res.serverVersion !== undefined ? { currentBaseHash: `v${res.serverVersion}` } : {}),
      };
    }
  }
  if (hostOps.length > 0) {
    await dispatchAgentCommand(client, binding, {
      op: 'settings.patch',
      door: 'two_way',
      params: { baseHash, ops: hostOps, ...(opts?.validateOnly ? { validateOnly: true } : {}) },
      ...(opts?.storeId ? { storeId: opts.storeId } : {}),
      ...(opts?.signal ? { signal: opts.signal } : {}),
    });
  }
  return { ok: true, changedPaths, wrote: !opts?.validateOnly };
}

/** Runs `patchSettingsDirect` and formats the Workbench `SettingsPatchOutcome` envelope. */
export async function patchSettingsOutcomeDirect(
  client: ImpClient,
  binding: DirectStoreBinding,
  baseHash: string,
  ops: ReadonlyArray<{ readonly op: string; readonly path: string; readonly value?: unknown }>,
  opts?: { readonly storeId?: string; readonly validateOnly?: boolean; readonly signal?: AbortSignal; readonly clientOpId?: string },
): Promise<Record<string, unknown>> {
  const res = await patchSettingsDirect(client, binding, baseHash, ops, opts);
  return res.ok
    ? { ok: true, changedPaths: res.changedPaths ?? [], wrote: Boolean(res.wrote), snapshot: await fetchSettingsSnapshotDirect(client, binding, opts?.storeId, opts?.signal) }
    : { ok: false, status: res.status ?? 409, code: res.code ?? 'E_PATCH', error: res.error ?? 'Patch failed', diagnostics: [], ...(res.currentBaseHash ? { currentBaseHash: res.currentBaseHash } : {}) };
}

export async function callPluginWidgetActionDirect(
  client: ImpClient,
  binding: DirectStoreBinding,
  input: {
    readonly clientOpId?: string;
    readonly commandId?: string;
    readonly method?: string;
    readonly plugin?: string;
    readonly action?: string;
    readonly door?: string;
    readonly args?: Record<string, unknown>;
    readonly storeId?: string;
    readonly blockKind?: string;
    readonly scopeId?: string;
    readonly signal?: AbortSignal;
  },
): Promise<unknown> {
  const door: 'read' | 'two_way' | 'one_way' =
    input.door === 'read' ? 'read' : (input.door === 'one-way' || input.door === 'one_way') ? 'one_way' : 'two_way';
  const { result } = await dispatchAgentCommand(client, binding, {
    op: 'plugin.widget_action',
    door,
    params: {
      ...(input.plugin ? { plugin: input.plugin } : {}),
      ...(input.action ? { action: input.action } : {}),
      ...(input.commandId ? { commandId: input.commandId } : {}),
      ...(input.method ? { method: input.method } : {}),
      ...(input.blockKind ? { blockKind: input.blockKind } : {}),
      ...(input.scopeId ? { scopeId: input.scopeId } : {}),
      args: input.args ?? {},
    },
    ...(input.clientOpId ? { clientOpId: input.clientOpId } : {}),
    ...(input.storeId ? { storeId: input.storeId } : {}),
    ...(input.signal ? { signal: input.signal } : {}),
  });
  return result;
}

export async function checkBlobExistsDirect(
  client: ImpClient,
  binding: DirectStoreBinding,
  blobId: string,
  opts?: { readonly storeId?: string; readonly signal?: AbortSignal },
): Promise<boolean> {
  const clean = blobId.trim();
  if (!/^[a-f0-9]{64}$/i.test(clean)) return false;
  const resp = await storeFetch(client, binding, opts?.storeId, `${STORE_V1}/blobs/${encodeURIComponent(clean)}`, {
    method: 'HEAD',
    cache: 'no-store',
    ...(opts?.signal ? { signal: opts.signal } : {}),
  });
  return resp.ok;
}

export async function fetchRecentAttachmentsDirect(
  client: ImpClient,
  binding: DirectStoreBinding,
  opts?: { readonly limit?: number; readonly storeId?: string; readonly signal?: AbortSignal },
): Promise<readonly { readonly blobId: string; readonly name: string; readonly mime: string; readonly sizeBytes: number; readonly updatedAtMs?: number; readonly url: string }[]> {
  const limit = Math.max(1, Math.min(100, Math.trunc(opts?.limit ?? 24)));
  const { result } = await directStoreRead<Record<string, unknown>>(
    client,
    binding,
    { Nodes: { tags: ['blob_ref'], limit } },
    { ...(opts?.storeId ? { storeId: opts.storeId } : {}), ...(opts?.signal ? { signal: opts.signal } : {}) },
  );
  const { renderBase } = resolveStoreEntry(binding, opts?.storeId);
  const rawNodes = Array.isArray(result['Nodes']) ? result['Nodes'] : [];
  const out: { readonly blobId: string; readonly name: string; readonly mime: string; readonly sizeBytes: number; readonly updatedAtMs?: number; readonly url: string }[] = [];
  for (const n of rawNodes) {
    if (!isObj(n) || n['deleted'] === true || !isObj(n['body'])) continue;
    const b = n['body'];
    const sha = asTrim(b['sha256']) || asTrim(b['blob_id']) || asTrim(n['id']).replace(/^blob:/, '');
    if (!/^[a-f0-9]{64}$/i.test(sha)) continue;
    const mime = asTrim(b['mime_type']) || asTrim(b['mime']) || 'application/octet-stream';
    const name = asTrim(b['name']) || sha.slice(0, 12);
    const sizeBytes = isSafeInt(b['size_bytes']) ? b['size_bytes'] : 0;
    out.push({
      blobId: sha,
      name,
      mime,
      sizeBytes,
      ...(typeof n['updated_at'] === 'number' ? { updatedAtMs: n['updated_at'] } : {}),
      url: `${renderBase}${STORE_V1}/blobs/${encodeURIComponent(sha)}`,
    });
  }
  return out;
}

export async function fetchAttachmentSourcesDirect(
  client: ImpClient,
  binding: DirectStoreBinding,
  opts?: { readonly storeId?: string; readonly signal?: AbortSignal },
): Promise<readonly Record<string, unknown>[]> {
  const { result } = await directStoreRead<Record<string, unknown>>(
    client,
    binding,
    { Nodes: { tags: ['attachment_source'], limit: 50 } },
    opts,
  );
  const rawNodes = Array.isArray(result['Nodes']) ? result['Nodes'] : [];
  const out: Record<string, unknown>[] = [];
  for (const n of rawNodes) {
    if (!isObj(n) || n['deleted'] === true || !isObj(n['body'])) continue;
    const b = n['body'];
    const plugin = asTrim(b['plugin']);
    const id = asTrim(b['id']);
    if (!plugin || !id) continue;
    out.push({ ...b, plugin, id, label: asTrim(b['label']) || `${plugin}:${id}` });
  }
  return out;
}

export async function listAttachmentSourceItemsDirect(
  client: ImpClient,
  binding: DirectStoreBinding,
  source: { readonly plugin: string; readonly id: string },
  query: { readonly path: string; readonly query: string; readonly limit: number; readonly signal?: AbortSignal },
): Promise<unknown> {
  const { result } = await dispatchAgentCommand(client, binding, {
    op: 'attachments.source_items',
    door: 'read',
    params: { plugin: source.plugin, id: source.id, path: query.path, query: query.query, limit: query.limit },
    ...(query.signal ? { signal: query.signal } : {}),
  });
  return result;
}

export async function attachSourceItemDirect(
  client: ImpClient,
  binding: DirectStoreBinding,
  source: { readonly plugin: string; readonly id: string },
  itemId: string,
  signal?: AbortSignal,
): Promise<unknown> {
  const { result } = await dispatchAgentCommand(client, binding, {
    op: 'attachments.source_attach',
    door: 'two_way',
    params: { plugin: source.plugin, id: source.id, itemId },
    ...(signal ? { signal } : {}),
  });
  return result;
}

export async function uploadSourceAttachmentDirect(
  client: ImpClient,
  binding: DirectStoreBinding,
  source: { readonly plugin: string; readonly id: string },
  file: File,
  signal?: AbortSignal,
): Promise<unknown> {
  const meta = await uploadBlobDirect(client, binding, file, {
    contentType: file.type || 'application/octet-stream',
    ...(signal ? { signal } : {}),
  });
  const { result } = await dispatchAgentCommand(client, binding, {
    op: 'attachments.source_upload',
    door: 'two_way',
    params: {
      plugin: source.plugin,
      id: source.id,
      blobId: meta.sha256,
      name: file.name,
      mime: meta.mime_type,
      sizeBytes: meta.size_bytes,
    },
    ...(signal ? { signal } : {}),
  });
  return result;
}

export async function fetchStoreHelloDirect(
  client: ImpClient,
  binding: DirectStoreBinding,
  storeId?: string,
  signal?: AbortSignal,
): Promise<unknown> {
  const resp = await storeFetch(client, binding, storeId, '/api/hello', {
    method: 'GET',
    cache: 'no-store',
    headers: { accept: 'application/json' },
    ...(signal ? { signal } : {}),
  });
  if (!resp.ok) throw Object.assign(new Error(`Hello failed (${resp.status})`), { status: resp.status });
  return resp.json().catch(() => null);
}

export async function storeAuthRequestDirect(
  client: ImpClient,
  binding: DirectStoreBinding,
  subPath: string,
  init: RequestInit = {},
  storeId?: string,
): Promise<unknown> {
  const headers = new Headers(init.headers);
  if (!headers.has('accept')) headers.set('accept', 'application/json');
  if (init.body && !headers.has('content-type')) headers.set('content-type', 'application/json');
  const resp = await storeFetch(client, binding, storeId, subPath, {
    cache: 'no-store',
    ...init,
    headers,
  });
  const body: unknown = await resp.json().catch(() => null);
  if (!resp.ok) {
    const msg = isObj(body) && asTrim(body['error']) ? asTrim(body['error']) : `Auth request failed (${resp.status})`;
    const code = isObj(body) && asTrim(body['code']) ? asTrim(body['code']) : undefined;
    throw Object.assign(new Error(msg), { status: resp.status, ...(code ? { code } : {}) });
  }
  return body;
}

export async function fetchProviderSetupDirect(
  client: ImpClient,
  binding: DirectStoreBinding,
  storeId?: string,
  signal?: AbortSignal,
): Promise<{
  readonly kind: 'setup_report';
  readonly generatedAt: string;
  readonly plugins: readonly Record<string, unknown>[];
  readonly summary: { readonly total: number; readonly ready: number; readonly needsSetup: number; readonly disabled: number; readonly failing: number };
}> {
  const { result } = await directStoreRead<Record<string, unknown>>(
    client,
    binding,
    { Nodes: { tags: ['plugin_setup'], limit: 200 } },
    { max_body_bytes: TRANSPORT_NODE_MAX_BODY_BYTES, ...(storeId ? { storeId } : {}), ...(signal ? { signal } : {}) },
  );
  const rawNodes = Array.isArray(result['Nodes']) ? result['Nodes'] : [];
  const plugins: Record<string, unknown>[] = [];
  for (const n of rawNodes) {
    if (!isObj(n) || n['deleted'] === true || !isObj(n['body'])) continue;
    if (asTrim(n['owner']) !== 'agent:lead') continue;
    const id = asTrim(n['id']);
    if (!id.startsWith('plugin_setup:')) continue;
    const idName = id.slice('plugin_setup:'.length);
    const b = n['body'];
    if (b['body_truncated'] === true) {
      throw Object.assign(new Error(`Provider setup node '${id}' was truncated.`), {
        status: 409,
        code: 'E_BODY_TRUNCATED',
      });
    }
    const name = asTrim(b['plugin']) || idName;
    if (!name || name !== idName) continue;
    plugins.push({
      ...b,
      plugin: name,
      enabled: b['enabled'] === true,
    });
  }
  plugins.sort((a, b) => {
    const pa = String(a['plugin']);
    const pb = String(b['plugin']);
    return pa < pb ? -1 : pa > pb ? 1 : 0;
  });
  let ready = 0;
  let needsSetup = 0;
  let disabled = 0;
  let failing = 0;
  for (const p of plugins) {
    const state = asTrim(p['state']);
    if (p['enabled'] !== true) disabled++;
    else if (state === 'error') failing++;
    else if (state === 'ready') ready++;
    else needsSetup++;
  }
  return {
    kind: 'setup_report',
    generatedAt: new Date().toISOString(),
    plugins,
    summary: { total: plugins.length, ready, needsSetup, disabled, failing },
  };
}

export async function runComputerDirect(
  client: ImpClient,
  binding: DirectStoreBinding,
  kind: string,
  args: Record<string, unknown>,
  opts?: { readonly storeId?: string; readonly signal?: AbortSignal },
): Promise<unknown> {
  if (kind === 'refresh_frame' && !args['session_id'] && !args['capture']) {
    const { result } = await directStoreRead<Record<string, unknown>>(
      client,
      binding,
      {
        Snapshot: {
          reads: [
            { Nodes: { tags: ['computer_session'], limit: 20 } },
            { Nodes: { tags: ['inbox', 'status:pending'], limit: 20 } },
          ],
        },
      },
      opts,
    );
    const snap = isObj(result['Snapshot']) ? result['Snapshot'] : {};
    const results = Array.isArray(snap['results']) ? snap['results'] : [];
    const rawSessions = isObj(results[0]) && Array.isArray(results[0]['Nodes']) ? results[0]['Nodes'] : [];
    const rawApprovals = isObj(results[1]) && Array.isArray(results[1]['Nodes']) ? results[1]['Nodes'] : [];
    const { renderBase } = resolveStoreEntry(binding, opts?.storeId);
    const isSafeDirectFrameUrl = (raw: string): boolean => {
      const idx = raw.indexOf(`${STORE_V1}/blobs/`);
      if (idx < 0) return false;
      const prefix = raw.slice(0, idx);
      if (prefix !== '' && !/^(?:\/[A-Za-z0-9._-]+)*\/stores\/[^/?#]+$/.test(prefix)) return false;
      return /^[a-f0-9]{64}(?:[?#].*)?$/i.test(raw.slice(idx + STORE_V1.length + 7));
    };
    const sessions = rawSessions
      .filter((n): n is Record<string, unknown> => isObj(n) && n['deleted'] !== true && isObj(n['body']))
      .map((n) => {
        const b = n['body'] as Record<string, unknown>;
        const sid = asTrim(b['session_id']) || asTrim(n['id']).replace(/^cu:/, '');
        const tainted = b['tainted'] === true;
        const blobSha = asTrim(b['latest_frame_blob_id']);
        const rawFu = asTrim(b['frame_url']);
        const frameUrl = tainted
          ? undefined
          : /^[a-f0-9]{64}$/i.test(blobSha)
            ? `${renderBase}${STORE_V1}/blobs/${encodeURIComponent(blobSha)}`
            : (rawFu && isSafeDirectFrameUrl(rawFu) ? rawFu : undefined);
        return {
          ...b,
          session_id: sid,
          ...(frameUrl ? { frame_url: frameUrl } : { frame_url: '' }),
        };
      });
    const approvals = rawApprovals
      .filter((n): n is Record<string, unknown> => {
        if (!isObj(n) || n['deleted'] === true || !isObj(n['body'])) return false;
        const b = n['body'] as Record<string, unknown>;
        const kindTag = asTrim(b['inbox_kind']) || asTrim(b['kind']);
        return kindTag === 'computer_approval' || kindTag === 'computer_use' || 'approval_id' in b || 'session_id' in b;
      })
      .map((n) => {
        const b = n['body'] as Record<string, unknown>;
        return {
          ...b,
          approval_id: asTrim(b['approval_id']) || asTrim(n['id']),
          node_version: isSafeInt(n['version']) ? n['version'] : 0,
        };
      });
    return { sessions, approvals };
  }
  if (kind === 'approve' || kind === 'deny') {
    const id = asTrim(args['id']) || asTrim(args['approval_id']) || asTrim(args['request_id']);
    if (!id) throw Object.assign(new Error('Missing approval id'), { status: 400 });
    const ver = isSafeInt(args['node_version']) ? args['node_version'] : undefined;
    const out = await respondApprovalDirect(client, binding, {
      id,
      decision: kind === 'approve' ? 'allow_once' : 'deny',
      ...(ver !== undefined ? { nodeVersion: ver } : {}),
      ...(opts?.storeId ? { storeId: opts.storeId } : {}),
      ...(opts?.signal ? { signal: opts.signal } : {}),
    });
    if (!out.ok) {
      throw Object.assign(new Error(out.message ?? 'Approval failed'), { status: out.status, ...(out.code ? { code: out.code } : {}) });
    }
    return { ok: true, id, decision: kind, headSeq: out.headSeq };
  }
  const door: 'read' | 'two_way' | 'one_way' =
    kind === 'refresh_frame' || kind === 'a11y' ? 'read' : kind === 'stop_session' ? 'one_way' : 'two_way';
  const { result } = await dispatchAgentCommand(client, binding, {
    op: `computer.${kind}`,
    door,
    params: args,
    ...(opts?.storeId ? { storeId: opts.storeId } : {}),
    ...(opts?.signal ? { signal: opts.signal } : {}),
  });
  return result;
}

const AUTH_PROBE_TIMEOUT_MS = 3_000;

const readAuthRebootstrapFlag = (win?: Window | null): boolean => {
  try {
    return getWebStorage('session', win ?? (typeof window !== 'undefined' ? window : null))?.getItem(AUTH_REBOOTSTRAP_KEY) === '1';
  } catch {
    return false;
  }
};

const setAuthRebootstrapFlag = (win?: Window | null): boolean => {
  try {
    const ss = getWebStorage('session', win ?? (typeof window !== 'undefined' ? window : null));
    if (!ss) return false;
    ss.setItem(AUTH_REBOOTSTRAP_KEY, '1');
    return true;
  } catch {
    return false;
  }
};

const AUTH_GATE_CSS = `@layer widgets{
.imp-wb-auth-gate{display:grid;place-items:center;min-block-size:100dvh;inline-size:100%;padding:var(--imp-space-5);background:var(--imp-surface-1);color:var(--imp-fg);font-family:var(--imp-font-sans);box-sizing:border-box}
.imp-wb-auth-card{display:flex;flex-direction:column;gap:var(--imp-space-3);inline-size:min(28rem,100%);padding:var(--imp-space-5);border:var(--imp-border-width) solid var(--imp-border-subtle);border-radius:var(--imp-radius-lg);background:var(--imp-surface-2);box-sizing:border-box;min-inline-size:0}
.imp-wb-auth-title{margin:0;font-size:var(--imp-fs-lg);font-weight:var(--imp-fw-semibold);line-height:1.3;color:var(--imp-fg)}
.imp-wb-auth-body,.imp-wb-auth-hint{margin:0;font-size:var(--imp-fs-sm);line-height:1.5;color:var(--imp-fg-muted);overflow-wrap:anywhere}
.imp-wb-auth-hint{font-size:var(--imp-fs-xs)}
.imp-wb-auth-code{padding:0 var(--imp-space-1);border:var(--imp-border-width) solid var(--imp-border-subtle);border-radius:var(--imp-radius-xs);background:var(--imp-surface-3);color:var(--imp-fg);font-family:var(--imp-font-mono);font-size:var(--imp-fs-xs)}
.imp-wb-auth-actions{display:flex;flex-wrap:wrap;align-items:center;gap:var(--imp-space-2);padding-block-start:var(--imp-space-1);min-inline-size:0}
.imp-wb-auth-btn{appearance:none;display:inline-flex;align-items:center;justify-content:center;flex:1 1 10rem;min-inline-size:0;min-block-size:var(--imp-control-md);padding:var(--imp-space-2) var(--imp-space-3);border:var(--imp-border-width) solid var(--imp-border-strong);border-radius:var(--imp-radius-md);background:var(--imp-surface-3);color:var(--imp-fg);font-family:inherit;font-size:var(--imp-fs-sm);font-weight:var(--imp-fw-medium);text-decoration:none;text-align:center;cursor:pointer;touch-action:manipulation;box-sizing:border-box}
.imp-wb-auth-btn-primary{border-color:var(--imp-accent);background:var(--imp-accent-soft);color:var(--imp-on-accent-soft);font-weight:var(--imp-fw-semibold)}
.imp-wb-auth-btn:hover:not(:disabled){border-color:var(--imp-accent)}
.imp-wb-auth-btn:focus-visible{outline:2px solid var(--imp-focus-ring);outline-offset:2px}
.imp-wb-auth-btn:disabled{opacity:0.65;cursor:default}
.imp-wb-auth-status{margin:0;padding:var(--imp-space-2) var(--imp-space-3);border-radius:var(--imp-radius-sm);background:var(--imp-danger-soft);color:var(--imp-on-danger-soft);font-size:var(--imp-fs-xs);line-height:1.45;overflow-wrap:anywhere}
.imp-wb-auth-status[data-tone='ok']{background:var(--imp-ok-soft);color:var(--imp-on-ok-soft)}
.imp-wb-auth-status[hidden]{display:none}
@media (any-pointer:coarse){.imp-wb-auth-btn{min-block-size:var(--imp-touch-min)}}
}`;

const authGateStyled = new WeakSet<Document>();
function ensureAuthGateCss(doc: Document): void {
  if (authGateStyled.has(doc)) return;
  const Ctor = doc.defaultView?.CSSStyleSheet ?? (typeof CSSStyleSheet === 'function' ? CSSStyleSheet : null);
  if (!Ctor || !Array.isArray(doc.adoptedStyleSheets)) return;
  try {
    const sheet = new Ctor();
    sheet.replaceSync(AUTH_GATE_CSS);
    doc.adoptedStyleSheets = [...doc.adoptedStyleSheets, sheet];
    authGateStyled.add(doc);
  } catch { /* ignore in non-CSSOM harnesses */ }
}

async function fetchAuthEndpoint(
  client: Pick<ImpClient, 'fetch'>,
  binding: DirectStoreBinding | null,
  subPath: '/api/auth/status' | '/api/auth/logout',
  method: 'GET' | 'POST',
): Promise<Response> {
  const init: RequestInit = {
    method,
    cache: 'no-store',
    credentials: 'same-origin',
    headers: { accept: 'application/json' },
    signal: AbortSignal.timeout(AUTH_PROBE_TIMEOUT_MS),
  };
  if (binding) {
    const quiet: DirectStoreBinding = { ...binding, onAuthRequired: undefined };
    return storeFetch(client, quiet, undefined, subPath, init);
  }
  return client.fetch(subPath, init);
}

async function probeAuthenticated(
  client: Pick<ImpClient, 'fetch'>,
  binding: DirectStoreBinding | null,
): Promise<'ok' | 'unauth' | 'error'> {
  try {
    const r = await fetchAuthEndpoint(client, binding, '/api/auth/status', 'GET');
    if (r.ok) {
      const d: unknown = await r.json().catch(() => null);
      if (isObj(d) && d['authenticated'] === true) return 'ok';
      if (isObj(d) && d['auth_required'] === true && d['authenticated'] === false) return 'unauth';
    }
    return r.status === 401 ? 'unauth' : 'error';
  } catch {
    return 'error';
  }
}

async function tryClearStaleCookieAndProbe(
  client: Pick<ImpClient, 'fetch'>,
  binding: DirectStoreBinding | null,
): Promise<'ok' | 'unauth' | 'error'> {
  try {
    const logout = await fetchAuthEndpoint(client, binding, '/api/auth/logout', 'POST');
    if (!logout.ok) return 'unauth';
  } catch {
    return 'error';
  }
  return probeAuthenticated(client, binding);
}

export interface DirectStoreAuthExpiredOptions {
  readonly root: HTMLElement;
  readonly client: Pick<ImpClient, 'fetch'>;
  readonly binding?: DirectStoreBinding | null;
  readonly basePath?: string;
  readonly teardown?: () => void;
  readonly navigate?: ((url: string) => void) | null;
  readonly win?: Window | null;
}

/**
 * Replaces the workbench shell with an actionable Sign-in / Pair prompt when a
 * Direct-Store / `StaticUiHost` session fails with `401 Unauthorized`, avoiding
 * both an infinite `Reconnecting…` skeleton loop and an infinite `/` reload loop.
 */
export function renderDirectStoreAuthRequired(opts: DirectStoreAuthExpiredOptions): HTMLElement {
  const { root, client } = opts;
  const doc = root.ownerDocument;
  const binding = opts.binding ?? null;
  const bp = (opts.basePath ?? '').replace(/\/+$/, '');
  const homeUrl = `${bp}/`;
  const pairUrl = `${bp}/pair`;
  ensureAuthGateCss(doc);

  const main = doc.createElement('main');
  main.className = 'imp-wb-auth-gate';
  main.dataset['impAuthRequired'] = '1';
  main.dataset['impSignedOut'] = '1';

  const card = doc.createElement('section');
  card.className = 'imp-wb-auth-card';
  card.setAttribute('aria-labelledby', 'imp-wb-auth-title');

  const title = doc.createElement('h1');
  title.id = 'imp-wb-auth-title';
  title.className = 'imp-wb-auth-title';
  title.textContent = 'Sign in required';

  const body = doc.createElement('p');
  body.className = 'imp-wb-auth-body';
  const storeId = binding?.activeStoreId?.trim() || '';
  if (storeId) {
    const storeCode = doc.createElement('code');
    storeCode.className = 'imp-wb-auth-code';
    storeCode.textContent = storeId;
    body.append(
      'Your session for store ',
      storeCode,
      ' is missing or expired. Reconnect retries are paused until you pair this browser or sign in again.',
    );
  } else {
    body.textContent =
      'Your store session is missing or expired. Reconnect retries are paused until you pair this browser or sign in again.';
  }

  const actions = doc.createElement('div');
  actions.className = 'imp-wb-auth-actions';

  const pairLink = doc.createElement('a');
  pairLink.className = 'imp-wb-auth-btn imp-wb-auth-btn-primary';
  pairLink.dataset['part'] = 'pair-link';
  pairLink.href = pairUrl;
  pairLink.textContent = 'Pair this browser';

  const retryBtn = doc.createElement('button');
  retryBtn.type = 'button';
  retryBtn.className = 'imp-wb-auth-btn';
  retryBtn.dataset['part'] = 'retry-btn';
  retryBtn.textContent = 'Retry connection';

  const hint = doc.createElement('p');
  hint.className = 'imp-wb-auth-hint';
  const cmdCode = doc.createElement('code');
  cmdCode.className = 'imp-wb-auth-code';
  cmdCode.textContent = 'imp pair';
  hint.append('Need a pairing code? Run ', cmdCode, ' in your terminal.');

  const status = doc.createElement('p');
  status.className = 'imp-wb-auth-status';
  status.dataset['part'] = 'auth-status';
  status.setAttribute('role', 'status');
  status.setAttribute('aria-live', 'polite');
  status.hidden = true;

  retryBtn.addEventListener('click', () => {
    if (retryBtn.disabled) return;
    retryBtn.disabled = true;
    retryBtn.textContent = 'Checking\u2026';
    status.hidden = true;
    status.textContent = '';
    void (async () => {
      let res = await probeAuthenticated(client, binding);
      if (res === 'unauth') {
        res = await tryClearStaleCookieAndProbe(client, binding);
      }
      if (!root.contains(main)) return;
      if (res === 'ok') {
        clearAuthRebootstrapFlag(opts.win);
        if (opts.navigate) {
          try { opts.navigate(homeUrl); return; } catch { /* fall through */ }
        }
      }
      retryBtn.disabled = false;
      retryBtn.textContent = 'Retry connection';
      status.hidden = false;
      status.dataset['tone'] = res === 'ok' ? 'ok' : 'danger';
      status.textContent = res === 'ok'
        ? 'Session restored. Reload the page to continue.'
        : res === 'unauth'
          ? 'Still unauthorized (401). Pair this browser or restart your local server.'
          : 'Server unreachable. Check that imp is running and try again.';
    })();
  });

  actions.append(pairLink, retryBtn);
  card.append(title, body, actions, hint, status);
  main.appendChild(card);
  root.replaceChildren(main);
  try { pairLink.focus({ preventScroll: true }); } catch { /* ignore */ }
  return main;
}

/**
 * Handles a confirmed `401` on Direct-Store / `StaticUiHost`: tears down the
 * active shell immediately (stopping SSE/fetch retries and skeleton shimmer),
 * renders the Sign-in / Pair prompt, and performs at most one session-guarded
 * stale-cookie logout + `/api/auth/status` re-bootstrap so a stale `HttpOnly`
 * cookie blocking loopback auto-auth recovers cleanly without ever looping.
 */
export async function handleDirectStoreAuthExpired(
  opts: DirectStoreAuthExpiredOptions,
): Promise<'recovered' | 'prompted'> {
  opts.teardown?.();
  const gate = renderDirectStoreAuthRequired(opts);
  const binding = opts.binding ?? null;
  if (opts.navigate && binding && !readAuthRebootstrapFlag(opts.win) && setAuthRebootstrapFlag(opts.win)) {
    const res = await tryClearStaleCookieAndProbe(opts.client, binding);
    if (res === 'ok' && opts.root.contains(gate)) {
      const homeUrl = `${(opts.basePath ?? '').replace(/\/+$/, '')}/`;
      try { opts.navigate(homeUrl); return 'recovered'; } catch { /* stay on prompt */ }
    }
  }
  return 'prompted';
}


const HOT_RELOAD_SW_CACHE_PREFIX = 'imp-sw-v1:';
const JSON_CT = 'application/json';

const sendSwClearCaches = (sw: ServiceWorker | null | undefined, ms = 120): Promise<void> =>
  new Promise((resolve) => {
    if (!sw) {
      resolve();
      return;
    }
    const mc = new MessageChannel();
    const timer = setTimeout(() => {
      mc.port1.close();
      resolve();
    }, ms);
    mc.port1.onmessage = () => {
      clearTimeout(timer);
      mc.port1.close();
      resolve();
    };
    try {
      sw.postMessage({ type: 'CLEAR_CACHES' }, [mc.port2]);
    } catch {
      clearTimeout(timer);
      mc.port1.close();
      resolve();
    }
  });

export interface ClearSwCachesAndReloadOptions {
  readonly serviceWorker?: ServiceWorkerContainer | null;
  readonly caches?: CacheStorage | null;
  readonly reload: () => void;
  readonly offline?: boolean;
  readonly onOffline?: () => Promise<void> | void;
  readonly stagedVersion?: string | null;
  readonly activateVersion?: (version: string) => Promise<unknown>;
  readonly preserveV2?: boolean;
  readonly instanceId?: string;
}

export async function clearSwCachesAndReloadImpl(
  opts: ClearSwCachesAndReloadOptions,
  boundedWait: <T>(p: Promise<T>, ms: number, fallback: T) => Promise<T>,
): Promise<void> {
  if (opts.offline) {
    if (opts.onOffline) await opts.onOffline();
    else opts.reload();
    return;
  }
  const swc = opts.serviceWorker;
  const cs = opts.caches;
  const staged = opts.stagedVersion?.trim() || '';
  const clearV2 = !staged && !opts.preserveV2;
  const v2Prefix = opts.instanceId ? instanceCachePrefix(opts.instanceId) : null;
  const tasks: Promise<unknown>[] = [];
  if (staged && opts.activateVersion) {
    tasks.push(boundedWait(opts.activateVersion(staged).catch(() => undefined), 300, undefined));
  }
  if (swc) {
    if (clearV2) tasks.push(sendSwClearCaches(swc.controller, 120));
    if (typeof swc.getRegistrations === 'function') {
      tasks.push(
        boundedWait(swc.getRegistrations(), 250, [] as readonly ServiceWorkerRegistration[]).then(
          (regs) =>
            boundedWait(
              Promise.all(
                regs.map((r) => {
                  const updates: Promise<unknown>[] = [r.update().catch(() => undefined)];
                  if (clearV2 && r.active && r.active !== swc.controller) {
                    updates.push(sendSwClearCaches(r.active, 100));
                  }
                  return Promise.all(updates);
                }),
              ),
              350,
              undefined,
            ),
        ),
      );
    }
  }
  if (cs && typeof cs.keys === 'function') {
    tasks.push(
      boundedWait(cs.keys(), 200, [] as string[]).then((keys) =>
        boundedWait(
          Promise.all(
            keys
              .filter((k) => k.startsWith(HOT_RELOAD_SW_CACHE_PREFIX) || (clearV2 && v2Prefix !== null && k.startsWith(v2Prefix)))
              .map((k) => cs.delete(k).catch(() => false)),
          ),
          250,
          undefined,
        ),
      ),
    );
  }
  await boundedWait(Promise.all(tasks), 550, undefined);
  opts.reload();
}

export async function patchSettingsHttp(
  fetchImpl: (path: string, init?: RequestInit) => Promise<Response>,
  baseHash: string,
  ops: readonly SettingsPatchOp[],
  patchOpts?: SettingsPatchOptions,
): Promise<SettingsPatchOutcome> {
  const res = await fetchImpl('/api/settings', {
    method: 'PATCH',
    headers: { 'content-type': JSON_CT, accept: JSON_CT },
    body: JSON.stringify({ clientOpId: mintClientOpId(), baseHash, ops, ...(patchOpts?.validateOnly ? { validateOnly: true } : {}) }),
    ...(patchOpts?.signal ? { signal: patchOpts.signal } : {}),
  });
  const raw: unknown = await res.json().catch(() => ({}));
  const obj = isObj(raw) ? raw : {};
  if (res.ok && obj['ok'] !== false) {
    const snap = isObj(obj['snapshot']) ? obj['snapshot'] : obj;
    if (isObj(snap) && isObj(snap['file']) && Array.isArray(snap['sections'])) {
      return {
        ok: true,
        changedPaths: Array.isArray(obj['changedPaths'])
          ? obj['changedPaths'].filter((x): x is string => typeof x === 'string')
          : [],
        wrote: Boolean(obj['wrote']),
        ...(obj['validatedOnly'] === true ? { validatedOnly: true } : {}),
        snapshot: snap as unknown as SettingsSnapshot,
      };
    }
  }
  const diagnostics: SettingDiagnostic[] = Array.isArray(obj['diagnostics'])
    ? obj['diagnostics'].filter(isObj).map((d) => ({
        path: typeof d['path'] === 'string' ? d['path'] : '',
        code: typeof d['code'] === 'string' ? d['code'] : '',
        message: typeof d['message'] === 'string' ? d['message'] : '',
        ...(typeof d['lockReason'] === 'string' ? { lockReason: d['lockReason'] } : {}),
        ...(typeof d['detailCode'] === 'string' ? { detailCode: d['detailCode'] } : {}),
        ...(isObj(d['shortcut']) ? { shortcut: d['shortcut'] as unknown as ShortcutDiagnostic } : {}),
      }))
    : [];
  return {
    ok: false,
    status: res.status,
    code: typeof obj['code'] === 'string' ? obj['code'] : `HTTP_${res.status}`,
    error: typeof obj['error'] === 'string' ? obj['error'] : `Settings update failed (${res.status})`,
    diagnostics,
    ...(typeof obj['currentBaseHash'] === 'string' ? { currentBaseHash: obj['currentBaseHash'] } : {}),
    ...(isObj(obj['snapshot']) ? { snapshot: obj['snapshot'] as unknown as SettingsSnapshot } : {}),
  };
}

const isNetworkError = (err: unknown): boolean =>
  err instanceof TypeError
  || (err instanceof DOMException && err.name === 'NetworkError')
  || (isObj(err) && err['code'] === 'network_error');

async function postIdemHttp<T>(
  fetchImpl: (path: string, init?: RequestInit) => Promise<Response>,
  url: string,
  opId: string,
  body: unknown,
  pending: string,
  fail: (s: number) => string,
  onOk: (obj: Record<string, unknown>, meta: { seq?: number; deduped?: boolean }) => T,
  sig?: AbortSignal,
  seqOf: (obj: Record<string, unknown>) => unknown = (o) => o['seq'],
  extraHeaders?: Record<string, string>,
) {
  try {
    const res = await fetchImpl(url, {
      method: 'POST',
      headers: { 'content-type': JSON_CT, 'idempotency-key': opId, ...extraHeaders },
      body: JSON.stringify(body),
      ...(sig ? { signal: sig } : {}),
    });
    const raw: unknown = await res.json().catch(() => ({}));
    const obj = isObj(raw) ? raw : {};
    const retryAfterMs = parseHttpRetryAfterMs(res.headers.get('retry-after'));
    const ra = retryAfterMs !== undefined ? { retryAfterMs } : {};
    if (res.status === 202) return { ok: false as const, retryable: true, status: 202, message: pending, ...ra };
    if (res.ok) {
      const rs = seqOf(obj);
      return onOk(obj, {
        ...(typeof rs === 'number' && Number.isSafeInteger(rs) ? { seq: rs } : {}),
        ...(typeof obj['deduped'] === 'boolean' ? { deduped: obj['deduped'] } : {}),
      });
    }
    const code = typeof obj['code'] === 'string' ? obj['code'] : undefined;
    return {
      ok: false as const,
      retryable: res.status === 408 || res.status === 429 || res.status >= 500,
      status: res.status,
      message: typeof obj['error'] === 'string' ? obj['error'] : fail(res.status),
      ...(code ? { code } : {}),
      ...ra,
    };
  } catch (err) {
    return { ok: false as const, retryable: isNetworkError(err), status: 0, message: err instanceof Error ? err.message : String(err) };
  }
}

export async function commitReplyBackend(
  client: ImpClient,
  fetchImpl: (path: string, init?: RequestInit) => Promise<Response>,
  getBinding: () => Promise<DirectStoreBinding | null>,
  input: {
    readonly clientOpId: string;
    readonly target: { readonly kind: string; readonly threadId?: string | null; readonly taskId?: string };
    readonly body: string;
    readonly mentions: readonly string[];
    readonly attachments: readonly { readonly blobId: string; readonly name: string; readonly mime: string }[];
    readonly channel?: string;
    readonly sourceView?: string;
    readonly storeId?: string;
    readonly storeUid?: string;
  },
  sig?: AbortSignal,
): Promise<CommitReplyOutcome> {
  let sourceView: string | undefined;
  try {
    sourceView = parseOptionalSourceView(input.sourceView);
  } catch (err) {
    return { ok: false, retryable: false, status: 400, message: err instanceof Error ? err.message : 'Invalid source_view' };
  }
  let channel: string | undefined;
  try {
    channel = parseOptionalChannelId(input.channel);
  } catch (err) {
    return { ok: false, retryable: false, status: 400, message: err instanceof Error ? err.message : 'Invalid channel' };
  }
  const b = await getBinding();
  if (b) {
    return commitReplyDirect(client, b, { ...input, ...(channel !== undefined ? { channel } : {}), ...(sourceView !== undefined ? { sourceView } : {}) }, sig);
  }
  const attLines = input.attachments.map((a) => {
    const url = `/api/blobs/${a.blobId}`;
    const mime = a.mime.split(';')[0]?.trim().toLowerCase() ?? '';
    return SAFE_INLINE_IMAGE_MIMES.has(mime) ? `[![${a.name}](${url}?w=640)](${url})` : `[${a.name}](${url})`;
  });
  const payload: Record<string, unknown> = {
    body: [input.body, ...attLines].filter((s) => s.length > 0).join('\n\n'),
    to: [...input.mentions],
    client_op_id: input.clientOpId,
    ...(channel !== undefined ? { channel } : {}),
    ...(sourceView !== undefined ? { source_view: sourceView } : {}),
  };
  if (input.target.kind === 'thread') {
    payload['thread_id'] = input.target.threadId;
  } else if (input.target.kind === 'task') {
    payload['node_id'] = input.target.taskId;
    if (input.target.threadId) payload['thread_id'] = input.target.threadId;
  }
  const sid = normalizeSpaceId(input.storeId);
  const replyUrl = sid && sid !== PRIMARY_SPACE_ID ? `/api/reply?store_id=${encodeURIComponent(sid)}` : '/api/reply';
  const extraHdr = input.storeUid ? { 'x-imp-store-uid': input.storeUid } : undefined;
  return postIdemHttp(
    fetchImpl,
    replyUrl,
    input.clientOpId,
    payload,
    'Reply pending',
    (s) => `HTTP ${s}`,
    (obj, meta) => {
      const msgObj = isObj(obj['message']) ? obj['message'] : {};
      return { ok: true as const, messageId: typeof msgObj['id'] === 'string' ? msgObj['id'] : input.clientOpId, ...meta };
    },
    sig,
    (obj) => (typeof obj['seq'] === 'number' ? obj['seq'] : (isObj(obj['event']) ? obj['event']['seq'] : undefined)),
    extraHdr,
  );
}

export async function submitFeedbackHttp(
  fetchImpl: (path: string, init?: RequestInit) => Promise<Response>,
  req: FeedbackSubmitRequest,
  sig?: AbortSignal,
): Promise<FeedbackSubmitOutcome> {
  return postIdemHttp(
    fetchImpl,
    '/api/feedback',
    req.clientOpId,
    {
      title: req.title,
      body: req.body,
      images: req.images,
      client_op_id: req.clientOpId,
      ...(req.context !== null ? { context: req.context } : {}),
    },
    'Feedback pending',
    (s) => `Feedback failed (${s})`,
    (obj, meta) => {
      const taskId = typeof obj['task_id'] === 'string' ? obj['task_id'] : undefined;
      return { ok: true as const, id: typeof obj['id'] === 'string' ? obj['id'] : 'saved', ...(taskId ? { taskId } : {}), ...meta };
    },
    sig,
  );
}

export async function fetchOlderMessagesBackend<M extends { readonly id: string; readonly threadId?: string | null; readonly replyTo?: string | null }>(
  client: ImpClient,
  fetchImpl: (path: string, init?: RequestInit) => Promise<Response>,
  binding: DirectStoreBinding | null,
  req: {
    readonly channel?: string;
    readonly threadRootId?: string;
    readonly cursor: { readonly beforeTs: number; readonly beforeId: string } | null;
    readonly limit?: number;
    readonly viewerUserName?: string;
    readonly signal?: AbortSignal;
  },
  parseMsg: (raw: unknown, viewerUserName?: string) => M | null,
  genericHuman: WeakSet<M>,
): Promise<{ readonly messages: M[]; readonly hasMore: boolean; readonly nextCursor: { readonly beforeTs: number; readonly beforeId: string } | null }> {
  const collect = (root: unknown, list: readonly unknown[]): M[] => {
    const messages: M[] = [];
    if (isObj(root)) {
      const rm = parseMsg(root, req.viewerUserName);
      if (rm) messages.push(rm);
    }
    for (const n of list) {
      const p = parseMsg(n, req.viewerUserName);
      if (!p) continue;
      if (req.threadRootId && p.id !== req.threadRootId && (!p.threadId || !p.replyTo)) {
        const linked = Object.freeze({ ...p, threadId: p.threadId || req.threadRootId, replyTo: p.replyTo || req.threadRootId });
        if (genericHuman.has(p)) genericHuman.add(linked);
        messages.push(linked);
      } else {
        messages.push(p);
      }
    }
    return messages;
  };
  if (binding) {
    const res = await fetchOlderMessagesDirect(client, binding, req);
    return {
      messages: collect(res.root, res.items),
      hasMore: res.hasMore,
      nextCursor: res.nextCursor ? Object.freeze(res.nextCursor) : null,
    };
  }
  const sp = new URLSearchParams();
  if (req.threadRootId) sp.set('thread_root_id', req.threadRootId);
  else sp.set('channel', req.channel?.trim() || 'main');
  sp.set('limit', String(Math.max(1, Math.min(100, Math.trunc(req.limit ?? 75)))));
  if (req.cursor) {
    sp.set('before_ts', String(req.cursor.beforeTs));
    sp.set('before_id', req.cursor.beforeId);
  }
  const res = await fetchImpl(`/api/feed?${sp.toString()}`, {
    method: 'GET',
    cache: 'no-store',
    headers: { accept: JSON_CT },
    ...(req.signal ? { signal: req.signal } : {}),
  });
  if (res.status === 404 && req.threadRootId) return { messages: [], hasMore: false, nextCursor: null };
  if (!res.ok) throw new Error(`GET /api/feed failed (${res.status})`);
  const data: unknown = await res.json();
  if (!isObj(data)) throw new Error('Invalid /api/feed payload');
  const rawList = req.threadRootId ? data['replies'] : data['posts'];
  const rc = isObj(data['next_cursor']) ? data['next_cursor'] : null;
  const bts = rc && typeof rc['before_ts'] === 'number' && Number.isFinite(rc['before_ts']) ? Math.trunc(rc['before_ts']) : null;
  const bid = rc && asTrim(rc['before_id']);
  const nextCursor = bts !== null && bid ? Object.freeze({ beforeTs: bts, beforeId: bid }) : null;
  const hasMore = data['has_more'] === true && nextCursor !== null;
  return {
    messages: collect(req.threadRootId ? data['root'] : null, Array.isArray(rawList) ? rawList : []),
    hasMore,
    nextCursor: hasMore ? nextCursor : null,
  };
}
