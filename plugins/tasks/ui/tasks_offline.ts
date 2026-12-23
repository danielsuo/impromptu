// Offline page-cache keys, SWR helpers & durable causal outbox actions for plugins/tasks/ui
// (`specs/offline.md` §§4.2, 4.3, 5.2, M2.5). Zero cross-plugin imports, zero DOM side effects.

import type { BadgeTone } from '@imp/components/badge';
import type { ImpClient } from '@imp/core/client';
import { mintClientOpId } from '@imp/core/dispatch';
import type { ReadonlySignal } from '@imp/core/reactive';
import {
  type CommitOp,
  type JsonObject,
  type JsonValue,
  type MutateInput,
  type NodeRecord,
  type OutboxActionExecutor,
  type OutboxEntry,
  type PendingStatus,
  type SyncStatus,
  type TransportCommitResult,
  mintUuidV7,
  putEdge,
} from '@imp/core/state';

import {
  type TaskDetailPayload,
  type TaskPrereqEntry,
  type TaskProposal,
  type TaskRow,
  type TaskStatus,
  TASKS_LIST_PATH,
  TASKS_PROPOSAL_RESOLVE_PREFIX,
  buildTasksMutationUrl,
  isTerminalStatus,
  normalizeTaskStatus,
  parseTaskDetailResponse,
} from './tasks_model.js';

export const ACTION_TASK_CREATE = 'task.create' as const;
export const ACTION_TASK_UPDATE = 'task.update' as const;
export const ACTION_TASK_DECIDE = 'task.decide' as const;
export const ACTION_TASK_PROPOSAL_RESOLVE = 'task.proposal_resolve' as const;
export const TASKS_SUMMARY_SNAP_KEY = 'snap:tasks_summary' as const;

const OFFLINE_CACHE_KEY = Symbol.for('imp.offlineCache.v1');
const STATUS_RANK: Readonly<Record<PendingStatus, number>> = {
  acked: 0,
  queued: 1,
  inflight: 2,
  failed: 3,
  unknown: 4,
  conflict: 5,
};
const ALL_STATUS_TAGS: readonly string[] = [
  'status:todo',
  'status:in_progress',
  'status:in_review',
  'status:approved',
  'status:needs_decision',
  'status:blocked',
  'status:done',
  'status:archived',
];

/** Minimal structural contract for the host-published offline page cache (`specs/offline.md` §4.2). */
export interface TasksOfflineCacheLike {
  getPage<T = JsonValue>(key: string): Promise<{ readonly payload: T; readonly stale?: boolean } | null>;
  putPage(input: {
    readonly key: string;
    readonly scopeKey: string;
    readonly kind: 'feed' | 'thread' | 'tasks' | 'snap';
    readonly payload: JsonValue;
    readonly asOfSeq?: number;
    readonly pinned?: 0 | 1;
    readonly stale?: boolean;
  }): Promise<boolean>;
}

/** Minimal structural contract for the unified `ui/core` causal outbox (`specs/offline.md` §5.1). */
export interface TasksOutboxState {
  readonly sync: ReadonlySignal<SyncStatus>;
  readonly outbox: ReadonlySignal<readonly OutboxEntry[]>;
  enqueue(tx: MutateInput): Promise<OutboxEntry>;
  registerActionExecutor?(kind: string, fn: OutboxActionExecutor, signal?: AbortSignal): () => void;
}

export interface TaskPageCursor {
  readonly beforeTs: number;
  readonly beforeId: string;
}

export interface TaskCreateInput {
  readonly id?: string;
  readonly title: string;
  readonly summary?: string;
  readonly description?: string;
  readonly status?: TaskStatus;
  readonly priority?: number;
  readonly owner?: string;
  readonly channel?: string;
  readonly tags?: readonly string[];
  readonly parent_id?: string;
  readonly depends_on?: readonly string[];
  readonly origin_message_id?: string;
  readonly origins?: readonly string[];
  readonly client_op_id?: string;
}

export interface TaskUpdateInput {
  readonly expected_version?: number;
  readonly title?: string;
  readonly summary?: string;
  readonly description?: string;
  readonly status?: TaskStatus;
  readonly priority?: number;
  readonly parked_reason?: string;
  readonly add_tags?: readonly string[];
  readonly remove_tags?: readonly string[];
  readonly comment?: string;
  readonly reply?: string;
  readonly parent_id?: string;
  readonly add_depends_on?: readonly string[];
  readonly remove_depends_on?: readonly string[];
  readonly client_op_id?: string;
}

const UNPARK_REMOVE_TAGS: readonly string[] = ['parked', 'circuit-open'];

/** Canonical task-retry mutation: requeues to `todo` and clears `parked` + `circuit-open` state. */
export function buildTaskRetryUpdate(expectedVersion?: number): TaskUpdateInput {
  return {
    ...(expectedVersion !== undefined ? { expected_version: expectedVersion } : {}),
    status: 'todo',
    parked_reason: '',
    remove_tags: UNPARK_REMOVE_TAGS,
    comment: 'Retry requested',
  };
}

/** Canonical task-unblock mutation: moves to `in_progress` and clears `parked` + `circuit-open`. */
export function buildTaskUnblockUpdate(expectedVersion?: number): TaskUpdateInput {
  return {
    ...(expectedVersion !== undefined ? { expected_version: expectedVersion } : {}),
    status: 'in_progress',
    parked_reason: '',
    remove_tags: UNPARK_REMOVE_TAGS,
  };
}

export interface TaskDecideInput {
  readonly action: 'resolve' | 'request' | 'cancel';
  readonly decision_id?: string;
  readonly answer?: string;
  readonly expected_version?: number;
  readonly resume_status?: TaskStatus;
  readonly client_op_id?: string;
}

export interface TaskProposalResolveInput {
  readonly action: 'accept' | 'dismiss';
  readonly title?: string;
  readonly expected_version?: number;
  readonly member_ids?: readonly string[];
  readonly client_op_id?: string;
}

export interface TaskMutationResult {
  readonly queued: boolean;
  readonly clientOpId: string;
  readonly taskId?: string;
  readonly data?: Record<string, unknown>;
  readonly entry?: OutboxEntry;
}

export class TaskApiError extends Error {
  readonly status: number;
  readonly code?: string;
  readonly retryAfterMs?: number;
  readonly serverVersion?: number;
  readonly serverNode?: NodeRecord;
  readonly aborted?: boolean;

  constructor(
    message: string,
    opts: {
      readonly status: number;
      readonly code?: string;
      readonly retryAfterMs?: number;
      readonly serverVersion?: number;
      readonly serverNode?: NodeRecord;
      readonly aborted?: boolean;
    },
  ) {
    super(message);
    this.name = 'TaskApiError';
    this.status = opts.status;
    if (opts.code) this.code = opts.code;
    if (opts.retryAfterMs !== undefined) this.retryAfterMs = opts.retryAfterMs;
    if (opts.serverVersion !== undefined) this.serverVersion = opts.serverVersion;
    if (opts.serverNode) this.serverNode = opts.serverNode;
    if (opts.aborted) this.aborted = true;
  }
}

const isObj = (v: unknown): v is Record<string, unknown> =>
  typeof v === 'object' && v !== null && !Array.isArray(v);
const asStr = (v: unknown): string => (typeof v === 'string' ? v : '');
const asStrList = (v: unknown): string[] =>
  Array.isArray(v) ? v.filter((x): x is string => typeof x === 'string' && x.trim().length > 0).map((x) => x.trim()) : [];
const isUnsent = (e: OutboxEntry): boolean => e.status === 'queued' && e.attempts === 0;
const normStore = (storeId?: string): string => {
  const s = (storeId ?? '').trim();
  return s && s !== 'default' ? s : '';
};
const clampLimit = (limit: number): number =>
  Math.max(1, Math.min(100, Number.isFinite(limit) ? Math.trunc(limit) : 75));
const fmtCursor = (cursor?: TaskPageCursor | null): string =>
  cursor && cursor.beforeId ? `${cursor.beforeTs}:${encodeURIComponent(cursor.beforeId)}` : 'head';
const safeTags = (tags: readonly string[]): string[] =>
  [...new Set(tags.map((t) => t.trim()).filter((t) => t.length > 0 && !t.startsWith('wl:')))];

export function mintTaskId(nowMs = Date.now()): string {
  return `task-${mintUuidV7(nowMs)}`;
}

export function tasksSummaryCacheKey(storeId?: string): string {
  const sid = normStore(storeId);
  return sid ? `${TASKS_SUMMARY_SNAP_KEY}:${encodeURIComponent(sid)}` : TASKS_SUMMARY_SNAP_KEY;
}

export function tasksListFilterKey(includeArchived: boolean, storeId?: string): string {
  const sid = normStore(storeId);
  return `view=all&archived=${includeArchived ? '1' : '0'}&proposals=1${sid ? `&store=${sid}` : ''}`;
}

export function tasksListScopeKey(filterKey: string): string {
  return `tasks:list:${encodeURIComponent(filterKey)}`;
}

export function tasksListPageKey(filterKey: string, limit: number, cursor?: TaskPageCursor | null): string {
  return `${tasksListScopeKey(filterKey)}:l${clampLimit(limit)}:c${fmtCursor(cursor)}`;
}

export function tasksDetailCacheKey(taskId: string, storeId?: string): string {
  const sid = normStore(storeId);
  return `tasks:detail:${encodeURIComponent(sid ? `${sid}:${taskId}` : taskId)}`;
}

export function getTasksOfflineCache(explicit?: TasksOfflineCacheLike | null): TasksOfflineCacheLike | null {
  if (explicit !== undefined) return explicit;
  const raw = (globalThis as Record<symbol, unknown>)[OFFLINE_CACHE_KEY];
  if (!isObj(raw)) return null;
  return typeof raw['getPage'] === 'function' && typeof raw['putPage'] === 'function'
    ? (raw as unknown as TasksOfflineCacheLike)
    : null;
}

export function isTasksOutboxState(state: unknown): state is TasksOutboxState {
  if (!isObj(state)) return false;
  return Boolean(state['sync'] && state['outbox']) && typeof state['enqueue'] === 'function';
}

export function peekTasksOutbox(state?: TasksOutboxState | null): readonly OutboxEntry[] {
  if (!state) return [];
  try {
    const raw = state.outbox.peek();
    return Array.isArray(raw) ? raw : [];
  } catch {
    return [];
  }
}

export function isTaskNetworkError(err: unknown): boolean {
  if (err instanceof TaskApiError) return err.status === 0 && !err.aborted;
  return err instanceof TypeError;
}

export function isRetryableTaskStatus(status: number): boolean {
  return status === 0 || status === 202 || status === 408 || status === 429 || status >= 500;
}

function parseRetryAfterMs(raw: string | null | undefined, nowMs = Date.now()): number | undefined {
  const s = (raw ?? '').trim();
  if (!s) return undefined;
  const ms = /^\d+(?:\.\d+)?$/.test(s) ? Number(s) * 1_000 : Date.parse(s) - nowMs;
  return Number.isFinite(ms) ? Math.max(250, Math.min(300_000, Math.round(ms))) : undefined;
}

function parseNodeRecord(raw: unknown): NodeRecord | undefined {
  if (!isObj(raw) || typeof raw['id'] !== 'string' || !Array.isArray(raw['tags']) || !isObj(raw['body'])) {
    return undefined;
  }
  const version = raw['version'];
  if (typeof version !== 'number' || !Number.isSafeInteger(version) || version < 0) return undefined;
  return {
    id: raw['id'],
    tags: raw['tags'].filter((t): t is string => typeof t === 'string'),
    owner: typeof raw['owner'] === 'string' ? raw['owner'] : '',
    body: raw['body'] as JsonObject,
    version,
    updated_at: typeof raw['updated_at'] === 'number' ? raw['updated_at'] : 0,
    ...(raw['deleted'] === true ? { deleted: true } : {}),
  };
}

export function taskRowToNodeRecord(task: TaskRow): NodeRecord {
  const body: Record<string, JsonValue> = {
    title: task.title,
    status: task.status,
    priority: task.priority,
    updated_at_ms: task.updated_at,
    decision: task.decision ? (task.decision as unknown as JsonObject) : null,
  };
  if (task.summary != null) body['summary'] = task.summary;
  if (task.description != null) body['description'] = task.description;
  if (task.parent_id != null) body['parent_id'] = task.parent_id;
  return {
    id: task.id,
    tags: [...task.tags],
    owner: task.owner ?? '',
    body,
    version: Math.max(0, Math.trunc(task.version)),
    updated_at: task.updated_at,
  };
}

async function readTaskError(res: Response): Promise<TaskApiError> {
  const retryAfterMs = parseRetryAfterMs(res.headers.get('retry-after'));
  let msg = res.status === 202 ? 'Task request pending.' : `Request failed (HTTP ${res.status})`;
  let code: string | undefined;
  let serverVersion: number | undefined;
  let serverNode: NodeRecord | undefined;
  try {
    const raw: unknown = await res.json();
    if (isObj(raw)) {
      if (typeof raw['error'] === 'string' && raw['error'].trim()) msg = raw['error'];
      else if (typeof raw['message'] === 'string' && raw['message'].trim()) msg = raw['message'];
      if (typeof raw['code'] === 'string' && raw['code'].trim()) code = raw['code'].trim();
      if (typeof raw['server_version'] === 'number' && Number.isFinite(raw['server_version'])) {
        serverVersion = raw['server_version'];
      }
      serverNode = parseNodeRecord(raw['server_record']);
    }
  } catch {
    // Fallback to HTTP status message.
  }
  return new TaskApiError(msg, {
    status: res.status,
    ...(code ? { code } : {}),
    ...(retryAfterMs !== undefined ? { retryAfterMs } : {}),
    ...(serverVersion !== undefined ? { serverVersion } : {}),
    ...(serverNode ? { serverNode } : {}),
  });
}

function toTaskApiError(err: unknown): TaskApiError {
  if (err instanceof TaskApiError) return err;
  const aborted = err instanceof Error && err.name === 'AbortError';
  return new TaskApiError(
    aborted ? 'Request cancelled.' : (err instanceof Error && err.message ? err.message : String(err)),
    { status: 0, ...(aborted ? { aborted: true } : {}) },
  );
}

/** Sends an idempotent JSON mutation to a tasks endpoint with `client_op_id` + `Idempotency-Key`. */
export async function requestTaskJson(
  client: Pick<ImpClient, 'fetch'>,
  method: 'POST' | 'PATCH',
  path: string,
  payload: Record<string, unknown>,
  storeId?: string,
  signal?: AbortSignal,
): Promise<Record<string, unknown>> {
  const url = buildTasksMutationUrl(path, storeId);
  const clientOpId = typeof payload['client_op_id'] === 'string' && payload['client_op_id'].trim()
    ? payload['client_op_id'].trim()
    : mintClientOpId();
  let res: Response;
  try {
    res = await client.fetch(url, {
      method,
      headers: {
        accept: 'application/json',
        'content-type': 'application/json',
        'idempotency-key': clientOpId,
      },
      body: JSON.stringify({ ...payload, client_op_id: clientOpId }),
      ...(signal ? { signal } : {}),
    });
  } catch (err) {
    throw toTaskApiError(err);
  }
  if (res.status === 202 || !res.ok) {
    throw await readTaskError(res);
  }
  const parsed: unknown = await res.json();
  return isObj(parsed) ? parsed : {};
}

/** Fetches a single task detail payload from the server (returning both parsed and raw JSON for caching). */
export async function requestTaskDetail(
  client: Pick<ImpClient, 'fetch'>,
  taskId: string,
  storeId?: string,
  signal?: AbortSignal,
): Promise<{ readonly parsed: TaskDetailPayload; readonly raw: JsonValue }> {
  const url = buildTasksMutationUrl(`${TASKS_LIST_PATH}/${encodeURIComponent(taskId)}`, storeId);
  let res: Response;
  try {
    res = await client.fetch(url, {
      headers: { accept: 'application/json' },
      ...(signal ? { signal } : {}),
    });
  } catch (err) {
    throw toTaskApiError(err);
  }
  if (!res.ok) {
    throw await readTaskError(res);
  }
  const raw = (await res.json()) as JsonValue;
  const parsed = parseTaskDetailResponse(raw);
  if (!parsed) throw new Error('Invalid task detail payload');
  return { parsed, raw };
}

function entryCreatesNode(e: OutboxEntry, nodeId: string): boolean {
  if (e.action?.kind === ACTION_TASK_CREATE && asStr(e.action.payload['id']) === nodeId) return true;
  if (e.action?.kind === 'reply.send' && (e.clientOpId === nodeId || `msg-${e.clientOpId}` === nodeId)) return true;
  return e.ops.some((op) => 'PutNode' in op && op.PutNode.id === nodeId);
}

function entryTargetsTask(e: OutboxEntry, taskId: string): boolean {
  const k = e.action?.kind;
  return (k === ACTION_TASK_CREATE || k === ACTION_TASK_UPDATE || k === ACTION_TASK_DECIDE)
    && asStr(e.action?.payload['id']) === taskId;
}

export function hasUnackedTaskCreate(outbox: readonly OutboxEntry[], taskId: string): boolean {
  return outbox.some(
    (e) => e.status !== 'acked' && e.action?.kind === ACTION_TASK_CREATE && asStr(e.action.payload['id']) === taskId,
  );
}

/** Resolves causal `dependsOn` onto queued parent/prereq/origin creates and prior unacked ops on `targetTaskId`. */
export function resolveTaskOutboxDeps(
  outbox: readonly OutboxEntry[],
  opts: {
    readonly clientOpId: string;
    readonly refIds?: readonly string[];
    readonly targetTaskId?: string;
    readonly targetProposalId?: string;
    readonly skipUnsentCoalesceKey?: string;
  },
): string[] {
  const refs = new Set((opts.refIds ?? []).map((s) => s.trim().replace(/^node:/, '')).filter(Boolean));
  const deps = new Set<string>();
  for (const e of outbox) {
    if (e.status === 'acked' || e.clientOpId === opts.clientOpId) continue;
    if (opts.skipUnsentCoalesceKey && e.coalesceKey === opts.skipUnsentCoalesceKey && isUnsent(e)) continue;
    if (opts.targetTaskId && entryTargetsTask(e, opts.targetTaskId)) deps.add(e.clientOpId);
    if (
      opts.targetProposalId
      && e.action?.kind === ACTION_TASK_PROPOSAL_RESOLVE
      && asStr(e.action.payload['id']) === opts.targetProposalId
    ) {
      deps.add(e.clientOpId);
    }
    for (const rid of refs) {
      if (entryCreatesNode(e, rid)) deps.add(e.clientOpId);
    }
  }
  return [...deps];
}

function buildCreateBody(input: TaskCreateInput, id: string): JsonObject {
  const body: Record<string, JsonValue> = {
    id,
    title: input.title,
    priority: input.priority ?? 2,
  };
  if (input.summary) body['summary'] = input.summary;
  if (input.description) body['description'] = input.description;
  if (input.status) body['status'] = input.status;
  if (input.owner) body['owner'] = input.owner;
  if (input.channel) body['channel'] = input.channel;
  const tags = input.tags ? safeTags(input.tags) : [];
  if (tags.length > 0) body['tags'] = tags;
  if (input.parent_id?.trim()) body['parent_id'] = input.parent_id.trim();
  const deps = input.depends_on ? [...new Set(asStrList(input.depends_on))] : [];
  if (deps.length > 0) body['depends_on'] = deps;
  if (input.origin_message_id?.trim()) body['origin_message_id'] = input.origin_message_id.trim();
  const origins = input.origins ? [...new Set(asStrList(input.origins))] : [];
  if (origins.length > 0) body['origins'] = origins;
  return body;
}

function buildCreateOps(body: JsonObject, now: number): CommitOp[] {
  const id = asStr(body['id']);
  const status = normalizeTaskStatus(body['status'] ?? 'todo');
  const priority = typeof body['priority'] === 'number' ? body['priority'] : 2;
  const tags = safeTags(['task', `status:${status}`, `priority:${priority}`, ...asStrList(body['tags'])]);
  const parentId = asStr(body['parent_id']).trim();
  const nodeBody: Record<string, JsonValue> = {
    title: asStr(body['title']),
    status,
    priority,
    created_ms: now,
    updated_at_ms: now,
    ...(typeof body['summary'] === 'string' ? { summary: body['summary'] } : {}),
    ...(typeof body['description'] === 'string' ? { description: body['description'] } : {}),
    ...(parentId ? { parent_id: parentId } : {}),
  };
  const ops: CommitOp[] = [{ PutNode: { id, tags, body: nodeBody } }];
  if (parentId) ops.push(putEdge(id, `node:${parentId}`, 'subtask_of'));
  for (const dep of asStrList(body['depends_on'])) {
    ops.push(putEdge(id, `node:${dep}`, 'depends_on'));
  }
  const origs = new Set<string>(asStrList(body['origins']));
  const origMsg = asStr(body['origin_message_id']).trim();
  if (origMsg) origs.add(origMsg);
  for (const o of origs) {
    ops.push(putEdge(id, `node:${o.replace(/^node:/, '')}`, 'derived_from'));
  }
  return ops;
}

export async function enqueueTaskCreate(
  state: TasksOutboxState,
  input: TaskCreateInput,
): Promise<{ readonly entry: OutboxEntry; readonly taskId: string }> {
  const now = Date.now();
  const taskId = input.id?.trim() || mintTaskId(now);
  const clientOpId = input.client_op_id?.trim() || mintClientOpId(now);
  const body = buildCreateBody(input, taskId);
  const refIds = [
    asStr(body['parent_id']),
    ...asStrList(body['depends_on']),
    asStr(body['origin_message_id']),
    ...asStrList(body['origins']),
  ];
  const dependsOn = resolveTaskOutboxDeps(peekTasksOutbox(state), { clientOpId, refIds });
  const entry = await state.enqueue({
    clientOpId,
    door: 'two-way',
    ...(dependsOn.length > 0 ? { dependsOn } : {}),
    ops: buildCreateOps(body, now),
    mergePolicy: 'additive',
    action: { kind: ACTION_TASK_CREATE, payload: { id: taskId, body } },
    label: `Create task: ${input.title.trim()}`.slice(0, 60),
  });
  return { entry, taskId };
}

function isLinkUpdate(input: TaskUpdateInput): boolean {
  return input.parent_id !== undefined
    || (input.add_depends_on !== undefined && input.add_depends_on.length > 0)
    || (input.remove_depends_on !== undefined && input.remove_depends_on.length > 0);
}

function buildUpdateBody(input: TaskUpdateInput, link: boolean): JsonObject {
  const body: Record<string, JsonValue> = {};
  if (input.expected_version !== undefined) body['expected_version'] = input.expected_version;
  if (link) {
    if (input.parent_id !== undefined) body['parent_id'] = input.parent_id.trim();
    const addD = asStrList(input.add_depends_on);
    const remD = asStrList(input.remove_depends_on);
    if (addD.length > 0) body['add_depends_on'] = addD;
    if (remD.length > 0) body['remove_depends_on'] = remD;
    return body;
  }
  if (input.title !== undefined) body['title'] = input.title;
  if (input.summary !== undefined) body['summary'] = input.summary;
  if (input.description !== undefined) body['description'] = input.description;
  if (input.status !== undefined) body['status'] = input.status;
  if (input.priority !== undefined) body['priority'] = input.priority;
  if (input.parked_reason !== undefined) body['parked_reason'] = input.parked_reason;
  if (input.comment !== undefined) body['comment'] = input.comment;
  if (input.reply !== undefined) body['reply'] = input.reply;
  const addT = input.add_tags ? safeTags(input.add_tags) : [];
  const remT = input.remove_tags ? safeTags(input.remove_tags) : [];
  if (addT.length > 0) body['add_tags'] = addT;
  if (remT.length > 0) body['remove_tags'] = remT;
  return body;
}

function mergePatchBodies(prev: JsonObject, next: JsonObject): JsonObject {
  const out: Record<string, JsonValue> = { ...prev, ...next };
  if (typeof prev['expected_version'] === 'number') out['expected_version'] = prev['expected_version'];
  const addSet = new Set(asStrList(prev['add_tags']));
  const remSet = new Set(asStrList(prev['remove_tags']));
  for (const t of asStrList(next['remove_tags'])) { addSet.delete(t); remSet.add(t); }
  for (const t of asStrList(next['add_tags'])) { remSet.delete(t); addSet.add(t); }
  if (addSet.size > 0) out['add_tags'] = [...addSet]; else delete out['add_tags'];
  if (remSet.size > 0) out['remove_tags'] = [...remSet]; else delete out['remove_tags'];
  return out;
}

function buildUpdateOps(taskId: string, body: JsonObject, link: boolean, now: number): CommitOp[] {
  if (link) {
    const ops: CommitOp[] = [{ PatchNode: { id: taskId, patch: { updated_at_ms: now } } }];
    const parentId = typeof body['parent_id'] === 'string' ? body['parent_id'].trim() : undefined;
    if (parentId) ops.push(putEdge(taskId, `node:${parentId}`, 'subtask_of'));
    for (const d of asStrList(body['add_depends_on'])) {
      ops.push(putEdge(taskId, `node:${d}`, 'depends_on'));
    }
    for (const d of asStrList(body['remove_depends_on'])) {
      ops.push({ DeleteEdge: { src: taskId, dst: `node:${d}`, kind: 'depends_on' } });
    }
    return ops;
  }
  const patch: Record<string, JsonValue> = { updated_at_ms: now };
  for (const k of ['title', 'summary', 'description', 'status', 'priority'] as const) {
    if (body[k] !== undefined) patch[k] = body[k]!;
  }
  const parkedReason = typeof body['parked_reason'] === 'string' ? body['parked_reason'].trim() : undefined;
  const add = new Set(safeTags(asStrList(body['add_tags'])));
  const rem = new Set(safeTags(asStrList(body['remove_tags'])));
  if (parkedReason !== undefined) {
    patch['parked_reason'] = parkedReason.length > 0 ? parkedReason : null;
    if (parkedReason.length > 0) {
      rem.delete('parked');
      add.add('parked');
    } else {
      add.delete('parked');
      rem.add('parked');
    }
  }
  const explicitPark = (parkedReason !== undefined && parkedReason.length > 0)
    || add.has('parked')
    || add.has('circuit-open');
  const nextStatus = typeof body['status'] === 'string' ? normalizeTaskStatus(body['status']) : undefined;
  if (nextStatus === 'todo' && !explicitPark) {
    rem.add('parked');
    rem.add('circuit-open');
    patch['parked_reason'] = null;
  }
  if (rem.has('parked') && !add.has('circuit-open')) rem.add('circuit-open');
  if (rem.has('parked')) {
    patch['parked'] = null;
    patch['parked_stage'] = null;
    if (nextStatus !== undefined && nextStatus !== 'blocked' && patch['blocked_kind'] === undefined) {
      patch['blocked_kind'] = null;
    }
  }
  if (rem.has('circuit-open')) patch['circuit_open'] = null;
  const ops: CommitOp[] = [{ PatchNode: { id: taskId, patch } }];
  if (nextStatus !== undefined) {
    const nextTag = `status:${nextStatus}`;
    for (const st of ALL_STATUS_TAGS) if (st !== nextTag) rem.add(st);
    add.add(nextTag);
  }
  if (rem.size > 0) ops.push({ RemoveTags: { id: taskId, tags: [...rem] } });
  if (add.size > 0) ops.push({ AddTags: { id: taskId, tags: [...add] } });
  return ops;
}

export async function enqueueTaskUpdate(
  state: TasksOutboxState,
  taskId: string,
  input: TaskUpdateInput,
  opts?: { readonly allowCoalesce?: boolean },
): Promise<OutboxEntry> {
  const now = Date.now();
  const link = isLinkUpdate(input);
  const clientOpId = input.client_op_id?.trim() || mintClientOpId(now);
  const outbox = peekTasksOutbox(state);
  const coalesceKey = link || opts?.allowCoalesce === false ? undefined : `task:upd:${taskId}`;
  // Only fold into a prior unsent PATCH when no later op (e.g. decide/link) targets the same task.
  let canCoalesce = false;
  let body = buildUpdateBody(input, link);
  if (coalesceKey) {
    const lastTaskOp = [...outbox].reverse().find((e) => e.status !== 'acked' && entryTargetsTask(e, taskId));
    if (lastTaskOp && lastTaskOp.coalesceKey === coalesceKey && isUnsent(lastTaskOp)) {
      const prevBody = lastTaskOp.action?.payload['body'];
      if (isObj(prevBody)) body = mergePatchBodies(prevBody as JsonObject, body);
      canCoalesce = true;
    }
  }
  const refIds = link ? [asStr(body['parent_id']), ...asStrList(body['add_depends_on'])] : [];
  const dependsOn = resolveTaskOutboxDeps(outbox, {
    clientOpId,
    targetTaskId: taskId,
    refIds,
    ...(canCoalesce && coalesceKey ? { skipUnsentCoalesceKey: coalesceKey } : {}),
  });
  return state.enqueue({
    clientOpId,
    door: 'two-way',
    ...(dependsOn.length > 0 ? { dependsOn } : {}),
    ops: buildUpdateOps(taskId, body, link, now),
    mergePolicy: 'cas',
    ...(coalesceKey && (canCoalesce || !outbox.some((e) => e.coalesceKey === coalesceKey && isUnsent(e)))
      ? { coalesceKey }
      : {}),
    action: {
      kind: ACTION_TASK_UPDATE,
      payload: { id: taskId, ...(link ? { mode: 'link' } : {}), body },
    },
    label: `Update ${taskId}`.slice(0, 60),
  });
}

export async function enqueueTaskDecide(
  state: TasksOutboxState,
  taskId: string,
  input: TaskDecideInput,
): Promise<OutboxEntry> {
  const now = Date.now();
  const clientOpId = input.client_op_id?.trim() || mintClientOpId(now);
  const body: Record<string, JsonValue> = { action: input.action };
  if (input.decision_id) body['decision_id'] = input.decision_id;
  if (input.answer !== undefined) body['answer'] = input.answer;
  if (input.expected_version !== undefined) body['expected_version'] = input.expected_version;
  const resumeStatus = input.resume_status ?? 'in_progress';
  const dependsOn = resolveTaskOutboxDeps(peekTasksOutbox(state), { clientOpId, targetTaskId: taskId });
  const patch: Record<string, JsonValue> = {
    updated_at_ms: now,
    ...(input.action === 'resolve' ? { decision: null, status: resumeStatus } : {}),
  };
  return state.enqueue({
    clientOpId,
    door: 'two-way',
    ...(dependsOn.length > 0 ? { dependsOn } : {}),
    ops: [{ PatchNode: { id: taskId, patch } }],
    mergePolicy: 'cas',
    action: {
      kind: ACTION_TASK_DECIDE,
      payload: {
        id: taskId,
        body,
        ...(input.action === 'resolve' ? { resume_status: resumeStatus } : {}),
      },
    },
    label: `Decide ${taskId}`.slice(0, 60),
  });
}

export async function enqueueTaskProposalResolve(
  state: TasksOutboxState,
  proposalId: string,
  input: TaskProposalResolveInput,
  opts?: { readonly allowCoalesce?: boolean },
): Promise<OutboxEntry> {
  const now = Date.now();
  const clientOpId = input.client_op_id?.trim() || mintClientOpId(now);
  const body: Record<string, JsonValue> = { action: input.action };
  if (input.title && input.title.trim()) body['title'] = input.title.trim();
  if (input.expected_version !== undefined) body['expected_version'] = input.expected_version;
  const coalesceKey = opts?.allowCoalesce === false ? undefined : `task:prop:${proposalId}`;
  const dependsOn = resolveTaskOutboxDeps(peekTasksOutbox(state), {
    clientOpId,
    targetProposalId: proposalId,
    refIds: input.member_ids ?? [],
    ...(coalesceKey ? { skipUnsentCoalesceKey: coalesceKey } : {}),
  });
  return state.enqueue({
    clientOpId,
    door: 'two-way',
    ...(dependsOn.length > 0 ? { dependsOn } : {}),
    ops: [{
      PatchNode: {
        id: proposalId,
        patch: { status: input.action === 'accept' ? 'accepted' : 'dismissed', updated_at_ms: now },
      },
    }],
    mergePolicy: 'cas',
    ...(coalesceKey ? { coalesceKey } : {}),
    action: { kind: ACTION_TASK_PROPOSAL_RESOLVE, payload: { id: proposalId, body } },
    label: `${input.action === 'accept' ? 'Accept' : 'Dismiss'} ${proposalId}`.slice(0, 60),
  });
}

function shouldQueueAfterError(err: unknown, signal?: AbortSignal): boolean {
  if (signal?.aborted) return false;
  const apiErr = toTaskApiError(err);
  return !apiErr.aborted && isRetryableTaskStatus(apiErr.status);
}

export async function submitTaskCreate(opts: {
  readonly client: Pick<ImpClient, 'fetch'>;
  readonly outbox?: TasksOutboxState | null;
  readonly input: TaskCreateInput;
  readonly storeId?: string;
  readonly signal?: AbortSignal;
}): Promise<TaskMutationResult> {
  const { client, outbox, input, storeId, signal } = opts;
  const now = Date.now();
  const taskId = input.id?.trim() || mintTaskId(now);
  const clientOpId = input.client_op_id?.trim() || mintClientOpId(now);
  const body = buildCreateBody(input, taskId);
  const refIds = [
    asStr(body['parent_id']),
    ...asStrList(body['depends_on']),
    asStr(body['origin_message_id']),
    ...asStrList(body['origins']),
  ];
  const hasDeps = outbox
    ? resolveTaskOutboxDeps(peekTasksOutbox(outbox), { clientOpId, refIds }).length > 0
    : false;
  const isLive = !outbox || outbox.sync.peek().phase === 'live';
  if (isLive && !hasDeps) {
    try {
      const data = await requestTaskJson(
        client,
        'POST',
        TASKS_LIST_PATH,
        { ...body, client_op_id: clientOpId },
        storeId,
        signal,
      );
      const created = isObj(data['task']) ? asStr(data['task']['id']) : '';
      return { queued: false, clientOpId, taskId: created || taskId, data };
    } catch (err) {
      if (!outbox || !shouldQueueAfterError(err, signal)) throw err;
    }
  }
  const queued = await enqueueTaskCreate(outbox!, { ...input, id: taskId, client_op_id: clientOpId });
  return { queued: true, clientOpId: queued.entry.clientOpId, taskId: queued.taskId, entry: queued.entry };
}

export async function submitTaskUpdate(opts: {
  readonly client: Pick<ImpClient, 'fetch'>;
  readonly outbox?: TasksOutboxState | null;
  readonly taskId: string;
  readonly input: TaskUpdateInput;
  readonly storeId?: string;
  readonly signal?: AbortSignal;
}): Promise<TaskMutationResult> {
  const { client, outbox, taskId, input, storeId, signal } = opts;
  const link = isLinkUpdate(input);
  const clientOpId = input.client_op_id?.trim() || mintClientOpId();
  const body = buildUpdateBody(input, link);
  const refIds = link ? [asStr(body['parent_id']), ...asStrList(body['add_depends_on'])] : [];
  const hasDeps = outbox
    ? resolveTaskOutboxDeps(peekTasksOutbox(outbox), { clientOpId, targetTaskId: taskId, refIds }).length > 0
    : false;
  const isLive = !outbox || outbox.sync.peek().phase === 'live';
  let attemptedLive = false;
  if (isLive && !hasDeps) {
    attemptedLive = true;
    const path = `${TASKS_LIST_PATH}/${encodeURIComponent(taskId)}${link ? '/link' : ''}`;
    try {
      const data = await requestTaskJson(
        client,
        link ? 'POST' : 'PATCH',
        path,
        { ...body, client_op_id: clientOpId },
        storeId,
        signal,
      );
      return { queued: false, clientOpId, taskId, data };
    } catch (err) {
      if (!outbox || !shouldQueueAfterError(err, signal)) throw err;
    }
  }
  const entry = await enqueueTaskUpdate(outbox!, taskId, { ...input, client_op_id: clientOpId }, { allowCoalesce: !attemptedLive });
  return { queued: true, clientOpId: entry.clientOpId, taskId, entry };
}

export async function submitTaskDecide(opts: {
  readonly client: Pick<ImpClient, 'fetch'>;
  readonly outbox?: TasksOutboxState | null;
  readonly taskId: string;
  readonly input: TaskDecideInput;
  readonly storeId?: string;
  readonly signal?: AbortSignal;
}): Promise<TaskMutationResult> {
  const { client, outbox, taskId, input, storeId, signal } = opts;
  const clientOpId = input.client_op_id?.trim() || mintClientOpId();
  const body: Record<string, unknown> = { action: input.action, client_op_id: clientOpId };
  if (input.decision_id) body['decision_id'] = input.decision_id;
  if (input.answer !== undefined) body['answer'] = input.answer;
  if (input.expected_version !== undefined) body['expected_version'] = input.expected_version;
  const hasDeps = outbox
    ? resolveTaskOutboxDeps(peekTasksOutbox(outbox), { clientOpId, targetTaskId: taskId }).length > 0
    : false;
  const isLive = !outbox || outbox.sync.peek().phase === 'live';
  if (isLive && !hasDeps) {
    try {
      const data = await requestTaskJson(
        client,
        'POST',
        `${TASKS_LIST_PATH}/${encodeURIComponent(taskId)}/decide`,
        body,
        storeId,
        signal,
      );
      return { queued: false, clientOpId, taskId, data };
    } catch (err) {
      if (!outbox || !shouldQueueAfterError(err, signal)) throw err;
    }
  }
  const entry = await enqueueTaskDecide(outbox!, taskId, { ...input, client_op_id: clientOpId });
  return { queued: true, clientOpId: entry.clientOpId, taskId, entry };
}

export async function submitTaskProposalResolve(opts: {
  readonly client: Pick<ImpClient, 'fetch'>;
  readonly outbox?: TasksOutboxState | null;
  readonly proposalId: string;
  readonly input: TaskProposalResolveInput;
  readonly storeId?: string;
  readonly signal?: AbortSignal;
}): Promise<TaskMutationResult> {
  const { client, outbox, proposalId, input, storeId, signal } = opts;
  const clientOpId = input.client_op_id?.trim() || mintClientOpId();
  const body: Record<string, unknown> = { action: input.action, client_op_id: clientOpId };
  if (input.title && input.title.trim()) body['title'] = input.title.trim();
  if (input.expected_version !== undefined) body['expected_version'] = input.expected_version;
  const hasDeps = outbox
    ? resolveTaskOutboxDeps(peekTasksOutbox(outbox), {
        clientOpId,
        targetProposalId: proposalId,
        refIds: input.member_ids ?? [],
      }).length > 0
    : false;
  const isLive = !outbox || outbox.sync.peek().phase === 'live';
  let attemptedLive = false;
  if (isLive && !hasDeps) {
    attemptedLive = true;
    try {
      const data = await requestTaskJson(
        client,
        'POST',
        `${TASKS_PROPOSAL_RESOLVE_PREFIX}/${encodeURIComponent(proposalId)}/resolve`,
        body,
        storeId,
        signal,
      );
      return { queued: false, clientOpId, data };
    } catch (err) {
      if (!outbox || !shouldQueueAfterError(err, signal)) throw err;
    }
  }
  const entry = await enqueueTaskProposalResolve(
    outbox!,
    proposalId,
    { ...input, client_op_id: clientOpId },
    { allowCoalesce: !attemptedLive },
  );
  return { queued: true, clientOpId: entry.clientOpId, entry };
}

async function mapTaskFailure(
  rawErr: unknown,
  opts: {
    readonly client: Pick<ImpClient, 'fetch'>;
    readonly taskId?: string;
    readonly storeId: string;
    readonly signal: AbortSignal;
  },
): Promise<TransportCommitResult> {
  const err = toTaskApiError(rawErr);
  if (err.status === 401) return { ok: false, kind: 'auth_required', message: err.message, sent: true };
  if (err.status === 403) return { ok: false, kind: 'permission', message: err.message };
  if (err.code === 'E_OP_UNKNOWN') return { ok: false, kind: 'unknown', code: err.code, message: err.message, sent: true };
  if (err.code === 'E_IDEMPOTENCY_MISMATCH') {
    return { ok: false, kind: 'idempotency', code: err.code, message: err.message };
  }
  if (err.status === 409 || err.code === 'E_CAS_CONFLICT' || err.code === 'E_CYCLE') {
    let serverNode = err.serverNode;
    let serverVersion = err.serverVersion;
    if (!serverNode && opts.taskId) {
      const cur = await requestTaskDetail(opts.client, opts.taskId, opts.storeId, opts.signal).catch(() => null);
      if (cur) {
        serverNode = taskRowToNodeRecord(cur.parsed.task);
        serverVersion = serverNode.version;
      }
    }
    return {
      ok: false,
      kind: 'precondition',
      code: err.code || 'E_CAS_CONFLICT',
      message: err.message,
      ...(serverVersion !== undefined ? { serverVersion } : {}),
      ...(serverNode ? { serverNode } : {}),
    };
  }
  if (isRetryableTaskStatus(err.status)) {
    return {
      ok: false,
      kind: err.status === 0 ? 'network' : 'backend',
      message: err.message,
      sent: true,
      ...(err.code ? { code: err.code } : {}),
      ...(err.retryAfterMs !== undefined ? { retryAfterMs: err.retryAfterMs } : {}),
    };
  }
  return { ok: false, kind: 'validation', message: err.message, ...(err.code ? { code: err.code } : {}) };
}

/** Registers `task.{create,update,decide,proposal_resolve}` executors on the unified `ui/core` outbox. */
export function registerTaskOutboxExecutors(opts: {
  readonly state: TasksOutboxState;
  readonly client: Pick<ImpClient, 'fetch'>;
  readonly registerActionExecutor?: (kind: string, fn: OutboxActionExecutor, sig?: AbortSignal) => () => void;
  readonly onCommitted?: (kind: string, entry: OutboxEntry, data: Record<string, unknown>) => void;
  readonly signal?: AbortSignal;
}): () => void {
  const reg = opts.registerActionExecutor ?? opts.state.registerActionExecutor?.bind(opts.state);
  if (!reg) return () => {};
  const run = async (
    entry: OutboxEntry,
    ctx: { readonly storeId: string; readonly signal: AbortSignal },
    method: 'POST' | 'PATCH',
    path: string,
    body: JsonObject,
    conflictTaskId?: string,
  ): Promise<TransportCommitResult> => {
    try {
      const data = await requestTaskJson(
        opts.client,
        method,
        path,
        { ...body, client_op_id: entry.clientOpId },
        ctx.storeId,
        ctx.signal,
      );
      opts.onCommitted?.(entry.action?.kind ?? '', entry, data);
      const seq = typeof data['seq'] === 'number' && Number.isSafeInteger(data['seq'])
        ? data['seq']
        : opts.state.sync.peek().lastSeq;
      const deduped = typeof data['deduped'] === 'boolean' ? data['deduped'] : undefined;
      return {
        ok: true,
        headSeq: seq,
        clientOpId: entry.clientOpId,
        ...(deduped !== undefined ? { deduped } : {}),
      };
    } catch (err) {
      return mapTaskFailure(err, {
        client: opts.client,
        ...(conflictTaskId ? { taskId: conflictTaskId } : {}),
        storeId: ctx.storeId,
        signal: ctx.signal,
      });
    }
  };
  const readBody = (entry: OutboxEntry): { id: string; body: JsonObject } | null => {
    const p = entry.action?.payload;
    if (!p || !isObj(p['body'])) return null;
    const id = asStr(p['id']).trim();
    return id ? { id, body: p['body'] as JsonObject } : null;
  };
  const offs = [
    reg(ACTION_TASK_CREATE, async (entry, ctx) => {
      const parsed = readBody(entry);
      if (!parsed) return { ok: false, kind: 'validation', message: 'Invalid task.create payload.' };
      return run(entry, ctx, 'POST', TASKS_LIST_PATH, parsed.body);
    }, opts.signal),
    reg(ACTION_TASK_UPDATE, async (entry, ctx) => {
      const parsed = readBody(entry);
      if (!parsed) return { ok: false, kind: 'validation', message: 'Invalid task.update payload.' };
      const link = entry.action?.payload['mode'] === 'link';
      const path = `${TASKS_LIST_PATH}/${encodeURIComponent(parsed.id)}${link ? '/link' : ''}`;
      return run(entry, ctx, link ? 'POST' : 'PATCH', path, parsed.body, parsed.id);
    }, opts.signal),
    reg(ACTION_TASK_DECIDE, async (entry, ctx) => {
      const parsed = readBody(entry);
      if (!parsed) return { ok: false, kind: 'validation', message: 'Invalid task.decide payload.' };
      return run(entry, ctx, 'POST', `${TASKS_LIST_PATH}/${encodeURIComponent(parsed.id)}/decide`, parsed.body, parsed.id);
    }, opts.signal),
    reg(ACTION_TASK_PROPOSAL_RESOLVE, async (entry, ctx) => {
      const parsed = readBody(entry);
      if (!parsed) return { ok: false, kind: 'validation', message: 'Invalid task.proposal_resolve payload.' };
      return run(
        entry,
        ctx,
        'POST',
        `${TASKS_PROPOSAL_RESOLVE_PREFIX}/${encodeURIComponent(parsed.id)}/resolve`,
        parsed.body,
      );
    }, opts.signal),
  ];
  return () => { for (const off of offs) off(); };
}

function recordPending(map: Map<string, PendingStatus>, id: string, status: PendingStatus): void {
  if (status === 'acked') return;
  const prev = map.get(id);
  if (!prev || STATUS_RANK[status] > STATUS_RANK[prev]) map.set(id, status);
}

function makeOptimisticTaskRow(id: string, body: JsonObject, createdAt: number, index: ReadonlyMap<string, TaskRow>): TaskRow {
  const status = normalizeTaskStatus(body['status'] ?? 'todo');
  const priority = typeof body['priority'] === 'number' ? body['priority'] : 2;
  const parentId = asStr(body['parent_id']).trim() || null;
  const deps = asStrList(body['depends_on']);
  const prerequisites: TaskPrereqEntry[] = deps.map((depId) => {
    const hit = index.get(depId);
    return {
      id: depId,
      exists: true,
      title: hit?.title ?? depId,
      status: hit?.status ?? null,
      resolved: hit ? isTerminalStatus(hit.status) && hit.status !== 'archived' : false,
    };
  });
  const origs = new Set(asStrList(body['origins']));
  const origMsg = asStr(body['origin_message_id']).trim();
  if (origMsg) origs.add(origMsg);
  return {
    id,
    title: asStr(body['title']) || id,
    summary: typeof body['summary'] === 'string' ? body['summary'] : null,
    description: typeof body['description'] === 'string' ? body['description'] : null,
    status,
    priority,
    owner: typeof body['owner'] === 'string' ? body['owner'] : null,
    channel: typeof body['channel'] === 'string' ? body['channel'] : null,
    is_container: false,
    tags: safeTags(['task', `status:${status}`, `priority:${priority}`, ...asStrList(body['tags'])]),
    version: 1,
    updated_at: createdAt,
    parent_id: parentId,
    children_ids: [],
    depends_on: deps,
    derived_from: [...origs],
    origins: [],
    prerequisites,
    decision: null,
  };
}

function patchTaskRow(cur: TaskRow, entry: OutboxEntry, index: ReadonlyMap<string, TaskRow>): TaskRow {
  const kind = entry.action?.kind;
  const body = isObj(entry.action?.payload['body']) ? (entry.action!.payload['body'] as JsonObject) : null;
  if (!body) return cur;
  const exp = typeof body['expected_version'] === 'number' ? body['expected_version'] : undefined;
  if (entry.status === 'acked' && (exp === undefined || cur.version > exp)) return cur;
  const updatedAt = Math.max(cur.updated_at, entry.createdAt);
  if (kind === ACTION_TASK_DECIDE) {
    if (body['action'] !== 'resolve') return cur;
    const resume = normalizeTaskStatus(entry.action?.payload['resume_status'] ?? cur.decision?.resume_status ?? 'in_progress');
    return { ...cur, status: resume, decision: null, updated_at: updatedAt };
  }
  if (entry.action?.payload['mode'] === 'link') {
    const depSet = new Set(cur.depends_on);
    for (const d of asStrList(body['remove_depends_on'])) depSet.delete(d);
    for (const d of asStrList(body['add_depends_on'])) depSet.add(d);
    const deps = [...depSet];
    const prevById = new Map(cur.prerequisites.map((p) => [p.id, p]));
    const prerequisites = deps.map((d): TaskPrereqEntry => {
      const existing = prevById.get(d);
      if (existing) return existing;
      const hit = index.get(d);
      return { id: d, exists: true, title: hit?.title ?? d, status: hit?.status ?? null, resolved: hit?.status === 'done' };
    });
    const parentId = typeof body['parent_id'] === 'string' ? (body['parent_id'].trim() || null) : cur.parent_id;
    return {
      ...cur,
      parent_id: parentId ?? null,
      depends_on: deps,
      prerequisites,
      ...(cur.blocker?.category === 'dependency' ? { blocker: null } : {}),
      updated_at: updatedAt,
    };
  }
  const tagSet = new Set(cur.tags);
  const remTags = asStrList(body['remove_tags']);
  const addTags = asStrList(body['add_tags']);
  for (const t of remTags) tagSet.delete(t);
  for (const t of addTags) tagSet.add(t);
  const rawParked = typeof body['parked_reason'] === 'string' ? body['parked_reason'].trim() : undefined;
  const explicitPark = (rawParked !== undefined && rawParked.length > 0)
    || addTags.some((t) => t === 'parked' || t === 'circuit-open');
  const requestedStatus = typeof body['status'] === 'string' ? normalizeTaskStatus(body['status']) : undefined;
  const status = requestedStatus ?? cur.status;
  const clearsPark = !explicitPark && (
    requestedStatus === 'todo'
    || (cur.status === 'blocked' && requestedStatus === 'in_progress')
    || (rawParked !== undefined && rawParked.length === 0)
    || remTags.includes('parked')
  );
  const clearsCircuit = !addTags.includes('circuit-open') && (
    clearsPark
    || remTags.includes('circuit-open')
  );
  if (rawParked !== undefined && rawParked.length > 0) tagSet.add('parked');
  if (clearsPark) tagSet.delete('parked');
  if (clearsCircuit) tagSet.delete('circuit-open');
  if (requestedStatus !== undefined) {
    for (const st of ALL_STATUS_TAGS) tagSet.delete(st);
    tagSet.add(`status:${status}`);
  }
  const { circuit_open: prevCircuitOpen, parked_stage: prevParkedStage, ...base } = cur;
  const nextParkedReason = rawParked !== undefined
    ? (rawParked.length > 0 ? rawParked : null)
    : (clearsPark ? null : cur.parked_reason);
  const clearBlocker = (clearsPark || clearsCircuit) && status !== 'blocked';
  return {
    ...base,
    ...(!clearsCircuit && prevCircuitOpen === true ? { circuit_open: true } : {}),
    ...(!clearsPark && prevParkedStage !== undefined ? { parked_stage: prevParkedStage } : {}),
    ...(nextParkedReason !== undefined ? { parked_reason: nextParkedReason } : {}),
    ...(clearBlocker ? { blocker: null, attention: null } : {}),
    ...(typeof body['title'] === 'string' ? { title: body['title'] } : {}),
    ...(typeof body['summary'] === 'string' ? { summary: body['summary'] } : {}),
    ...(typeof body['description'] === 'string' ? { description: body['description'] } : {}),
    status,
    ...(typeof body['priority'] === 'number' ? { priority: body['priority'] } : {}),
    tags: [...tagSet],
    updated_at: updatedAt,
  };
}

/** Projects pending `task.*` outbox entries onto cached/remote board rows & proposals. */
export function applyTasksOutboxOverlay(
  baseTasks: readonly TaskRow[],
  baseProposals: readonly TaskProposal[],
  outbox: readonly OutboxEntry[],
): {
  readonly tasks: readonly TaskRow[];
  readonly proposals: readonly TaskProposal[];
  readonly pendingById: ReadonlyMap<string, PendingStatus>;
} {
  const relevant = outbox.filter((e) => {
    const k = e.action?.kind;
    return k === ACTION_TASK_CREATE || k === ACTION_TASK_UPDATE || k === ACTION_TASK_DECIDE || k === ACTION_TASK_PROPOSAL_RESOLVE;
  });
  if (relevant.length === 0) {
    return { tasks: baseTasks, proposals: baseProposals, pendingById: new Map() };
  }
  const byId = new Map<string, TaskRow>(baseTasks.map((t) => [t.id, t]));
  const pendingById = new Map<string, PendingStatus>();
  const hiddenProposals = new Set<string>();
  for (const e of relevant) {
    const k = e.action!.kind;
    const id = asStr(e.action!.payload['id']).trim();
    if (!id) continue;
    recordPending(pendingById, id, e.status);
    if (k === ACTION_TASK_PROPOSAL_RESOLVE) {
      if (e.status === 'queued' || e.status === 'inflight') hiddenProposals.add(id);
      continue;
    }
    if (k === ACTION_TASK_CREATE) {
      const body = isObj(e.action!.payload['body']) ? (e.action!.payload['body'] as JsonObject) : null;
      if (body && !byId.has(id)) {
        const row = makeOptimisticTaskRow(id, body, e.createdAt, byId);
        byId.set(id, row);
        if (row.parent_id) {
          const parent = byId.get(row.parent_id);
          if (parent && !parent.children_ids.includes(id)) {
            byId.set(parent.id, { ...parent, is_container: true, children_ids: [...parent.children_ids, id] });
          }
        }
      }
      continue;
    }
    const cur = byId.get(id);
    if (cur) byId.set(id, patchTaskRow(cur, e, byId));
  }
  const proposals = hiddenProposals.size > 0
    ? baseProposals.filter((p) => !hiddenProposals.has(p.id))
    : baseProposals;
  return { tasks: [...byId.values()], proposals, pendingById };
}

/** Projects pending `task.*` outbox entries onto a single task detail (synthesizing queued `task.create` rows). */
export function applyTaskDetailOutboxOverlay(
  taskId: string,
  base: TaskDetailPayload | null,
  outbox: readonly OutboxEntry[],
  storeId = 'default',
): { readonly detail: TaskDetailPayload | null; readonly pendingStatus: PendingStatus | null } {
  if (!taskId) return { detail: null, pendingStatus: null };
  const seed = base ? [base.task, ...base.ancestors, ...base.children] : [];
  const { tasks, pendingById } = applyTasksOutboxOverlay(seed, [], outbox);
  const pendingStatus = pendingById.get(taskId) ?? null;
  if (tasks === seed) return { detail: base, pendingStatus };
  const byId = new Map(tasks.map((t) => [t.id, t]));
  const task = byId.get(taskId);
  if (!task) return { detail: base, pendingStatus };
  const childIds = new Set([...(base?.children.map((c) => c.id) ?? []), ...task.children_ids]);
  const children = [...childIds].map((id) => byId.get(id)).filter((c): c is TaskRow => Boolean(c));
  const ancestors = base
    ? (task.parent_id === null ? [] : base.ancestors.map((a) => byId.get(a.id) ?? a))
    : (task.parent_id && byId.has(task.parent_id) ? [byId.get(task.parent_id)!] : []);
  return {
    detail: {
      store_id: base?.store_id ?? (storeId || 'default'),
      task,
      children,
      ancestors,
      relates_to: base?.relates_to ?? [],
      readiness_ready: base?.readiness_ready ?? task.prerequisites.every((p) => p.resolved === true),
      readiness_unblocks_count: base?.readiness_unblocks_count ?? 0,
      timeline: base?.timeline ?? [],
    },
    pendingStatus,
  };
}

export function outboxStatusBadge(status: PendingStatus | null | undefined): { readonly label: string; readonly tone: BadgeTone } | null {
  switch (status) {
    case 'queued':
      return { label: 'Queued', tone: 'neutral' };
    case 'inflight':
      return { label: 'Sending…', tone: 'info' };
    case 'conflict':
    case 'unknown':
      return { label: 'Needs review', tone: 'warn' };
    case 'failed':
      return { label: 'Failed', tone: 'danger' };
    default:
      return null;
  }
}

export function createOfflineStateCard(doc: Document, title: string, description: string): HTMLElement {
  const card = doc.createElement('imp-state-card') as HTMLElement & {
    kind: string;
    icon: string;
    description: string;
  };
  card.kind = 'offline';
  card.icon = 'wifi-off';
  card.setAttribute('title', title);
  card.description = description;
  return card;
}
