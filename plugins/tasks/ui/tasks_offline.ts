// Offline page-cache keys, scoped frame-0 SWR, 8-item detail LRU, single-flight GETs & durable causal
// outbox actions for plugins/tasks/ui (`specs/offline.md`). Zero cross-plugin imports, zero DOM side effects.

import type { BadgeTone } from '@imp/components/badge';
import type { ImpClient } from '@imp/core/host/client';
import { mintClientOpId } from '@imp/core/dispatch';
import { IDB_PREFIX, type PurgeTarget, formatIdbName, onCrossTabPurge } from '@imp/core/idb';
import { parseOptionalSourceView } from '@imp/components/omnibox_search';
import { type IdleDeadlineLike, type Queue, createQueue } from '@imp/core/queue';
import { type ReadonlySignal, effect, untrack } from '@imp/core/reactive';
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
import type { PluginSyncStatus } from '@imp/core/mount';

import {
  type TaskDetailPayload,
  type TaskPrereqEntry,
  type TaskProposal,
  type TaskRow,
  type TaskStatus,
  type TasksPipelineWindow,
  TASKS_LIST_PATH,
  TASKS_PIPELINE_PATH,
  TASKS_PROPOSAL_RESOLVE_PREFIX,
  buildTasksMutationUrl,
  isTerminalStatus,
  normalizePipelineWindow,
  normalizeTaskStatus,
  parseTaskDetailResponse,
  parseTaskRow,
  resolveTaskDiscussionThreadId,
  unresolvedPrereqsOf,
} from './tasks_model.js';

export const ACTION_TASK_CREATE = 'task.create' as const;
export const ACTION_TASK_UPDATE = 'task.update' as const;
export const ACTION_TASK_DECIDE = 'task.decide' as const;
export const ACTION_TASK_PROPOSAL_RESOLVE = 'task.proposal_resolve' as const;
export const TASKS_SUMMARY_SNAP_KEY = 'snap:tasks_summary' as const;
export const TASKS_PIPELINE_SNAP_KEY = 'snap:tasks_pipeline' as const;

export function tasksPipelineScopeKey(storeId?: string): string {
  const sid = (storeId ?? '').trim();
  return sid && sid !== 'default'
    ? `${TASKS_PIPELINE_SNAP_KEY}:store=${encodeURIComponent(sid)}`
    : TASKS_PIPELINE_SNAP_KEY;
}

export function tasksPipelineCacheKey(
  window?: string,
  source?: string,
  storeId?: string,
): string {
  const win: TasksPipelineWindow = normalizePipelineWindow(window);
  const src = (source ?? '').trim().toLowerCase();
  const normSrc = !src || src === 'all' ? 'all' : src;
  return `${tasksPipelineScopeKey(storeId)}:w=${win}:s=${encodeURIComponent(normSrc)}`;
}

export function buildTasksPipelineUrl(opts: {
  readonly window?: string;
  readonly source?: string;
  readonly executor?: string;
  readonly tzOffsetMin?: number;
  readonly storeId?: string;
} = {}): string {
  const qs = new URLSearchParams();
  qs.set('window', normalizePipelineWindow(opts.window));
  const src = (opts.source ?? '').trim();
  if (src && src.toLowerCase() !== 'all') qs.set('source', src);
  const ex = (opts.executor ?? '').trim();
  if (ex && ex.toLowerCase() !== 'all') qs.set('executor', ex);
  if (typeof opts.tzOffsetMin === 'number' && Number.isFinite(opts.tzOffsetMin)) {
    qs.set('tz_offset_min', String(Math.max(-840, Math.min(840, Math.trunc(opts.tzOffsetMin)))));
  }
  const sid = (opts.storeId ?? '').trim();
  if (sid && sid !== 'default') qs.set('store_id', sid);
  return `${TASKS_PIPELINE_PATH}?${qs.toString()}`;
}
export const TASKS_LOADING_DELAY_MS = 120;
export const TASKS_DETAIL_LRU_MAX = 8;
export const TASKS_PREFETCH_DWELL_MS = 80;
export const TASKS_PREFETCH_MAX_CONCURRENCY = 2;
export const TASKS_PREFETCH_IDLE_TOP_N = 5;
export const TASKS_PREFETCH_FRESH_MS = 15_000;
export const TASKS_PREFETCH_NAV_YIELD_MS = 200;
const TASKS_PAGE_MIRROR_MAX = 8;
const TASKS_BOARD_SEED_MAX = 64;
const PANE_ATTRS = ['hidden', 'data-pane-hidden', 'data-pane-inactive'];
const TASKS_SWR_META_KEY = '_imp_swr';
const INITIAL_HELLO_GRACE_MS = 2_000;
const STORE_WEAK_ETAG_SEQ_RE = /^W\/"[^":]+:(\d+):[^":]+:[0-9a-f]+"$/;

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

export interface TasksOfflineCachePartition {
  readonly instanceId: string;
  readonly principalHash: string;
  readonly storeId: string;
  readonly dbName?: string;
}

export interface TasksCacheScopeInput {
  readonly instanceId?: string;
  readonly principalHash?: string;
  readonly storeId?: string;
}

export interface TasksPeekPageOptions extends TasksCacheScopeInput {
  readonly storeUid?: string | null;
  readonly schemaVersion?: number;
  readonly allowStale?: boolean;
  readonly maxAgeMs?: number;
}

export interface TasksCachedPageHit<T = JsonValue> {
  readonly payload: T;
  readonly stale?: boolean;
  readonly asOfSeq?: number;
  readonly storeUid?: string | null;
  readonly schemaVersion?: number;
}

/** Minimal structural contract for the host-published offline page cache (`specs/offline.md`). */
export interface TasksOfflineCacheLike {
  readonly partition?: TasksOfflineCachePartition;
  peekPage?<T = JsonValue>(key: string, opts?: TasksPeekPageOptions): TasksCachedPageHit<T> | null;
  getPage<T = JsonValue>(key: string): Promise<TasksCachedPageHit<T> | null>;
  putPage(input: {
    readonly key: string;
    readonly scopeKey: string;
    readonly kind: 'feed' | 'thread' | 'tasks' | 'snap';
    readonly payload: JsonValue;
    readonly asOfSeq?: number;
    readonly pinned?: 0 | 1;
    readonly stale?: boolean;
  }): Promise<boolean>;
  deletePage?(key: string): Promise<void>;
  handleAuthRequired?(): Promise<void>;
}

export interface TasksCacheScope {
  readonly instanceId: string;
  readonly principalHash: string;
  readonly storeId: string;
  readonly dbName: string;
  readonly viewer: string;
  readonly hasExplicitPrincipal: boolean;
  readonly partitionKey: string;
  readonly key: string;
}

export type TasksLoadState =
  | 'quiet'
  | 'skeleton'
  | 'offline'
  | 'error'
  | 'content'
  | 'empty'
  | 'empty_filtered';

export interface TasksLoadStateInput {
  readonly waitingUncached: boolean;
  readonly skeletonReady: boolean;
  readonly offlineUncached: boolean;
  readonly hasError: boolean;
  readonly hasLoadedData: boolean;
  readonly hasItems: boolean;
  readonly isEmpty?: boolean;
  readonly hasActiveFilter?: boolean;
}

export type TasksCacheWipeReason = 'auth' | 'purge' | 'scope' | 'unmount' | 'manual';
export type TasksCacheLeaseKind = 'board' | 'detail' | 'watcher';

export interface TasksCachedPageResult {
  readonly raw: JsonValue;
  readonly etag: string | null;
  readonly stale: boolean;
  readonly source: 'offline_cache' | 'memory';
}

export interface TasksJsonGetOptions {
  readonly scope?: TasksCacheScope;
  readonly cache?: TasksOfflineCacheLike | null;
  readonly signal?: AbortSignal;
  readonly etag?: string | null;
  readonly cachedRaw?: JsonValue;
  readonly bypassInFlight?: boolean;
  readonly bypassEtag?: boolean;
  readonly priority?: RequestPriority;
  readonly prefetch?: boolean;
}

export interface TasksJsonGetResult {
  readonly status: number;
  readonly notModified: boolean;
  readonly raw: JsonValue;
  readonly etag: string | null;
  readonly serverSeq: number | null;
  readonly hadForeground?: boolean;
}

export interface TaskDetailInitialHit {
  readonly detail: TaskDetailPayload;
  readonly isSeed: boolean;
  readonly raw?: JsonValue;
  readonly etag: string | null;
  readonly stale: boolean;
  readonly patchedAtGen: number;
  readonly source: 'lru' | 'offline_cache' | 'seed';
  readonly freshPrefetch?: boolean;
  readonly asOfSeq?: number | null;
}

export interface ResolveInitialTaskDetailOptions {
  readonly curSeq?: number;
  readonly nowMs?: number;
  readonly freshMs?: number;
  readonly consumePrefetch?: boolean;
}

export interface TasksBoardSeedLookup {
  readonly row: TaskRow;
  readonly byId?: ReadonlyMap<string, TaskRow>;
  readonly patchedAtGen?: number;
}

export interface TasksSyncDecision {
  readonly action: 'none' | 'auth_required' | 'store_changed' | 'reload';
  readonly recoveredLive: boolean;
}

export interface TasksSyncSnapshot {
  readonly storeId: string;
  readonly phase?: string | undefined;
  readonly storeEpoch?: number | undefined;
  readonly authRequired?: boolean | undefined;
}

export interface TasksSyncTracker {
  observe(sync: TasksSyncSnapshot, nowMs?: number): TasksSyncDecision;
  markFetchStarted(): void;
  markFetchSucceeded(serverSeq?: number | null, nowMs?: number): void;
  markFetchFailed(): void;
  reset(sync?: TasksSyncSnapshot | null): void;
}

/** Minimal structural contract for the unified `ui/core` causal outbox (`specs/offline.md`). */
export interface TasksOutboxState {
  readonly sync: ReadonlySignal<SyncStatus | PluginSyncStatus>;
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
  readonly source_view?: string;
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

type TasksFetchClient = Pick<ImpClient, 'fetch'>;

interface TasksPageMirrorEntry {
  readonly scopeKey: string;
  readonly partitionKey: string;
  readonly viewer: string;
  readonly kind: 'feed' | 'thread' | 'tasks' | 'snap';
  readonly raw: JsonValue;
  etag: string | null;
  stale: boolean;
  readonly writeGen: number;
  persistedInOc: TasksOfflineCacheLike | null;
}

interface TasksDetailLruEntry {
  readonly scopeKey: string;
  readonly detail: TaskDetailPayload;
  readonly raw?: JsonValue;
  etag: string | null;
  stale: boolean;
  readonly patchedAtGen: number;
  readonly writeGen: number;
  persistedInOc: TasksOfflineCacheLike | null;
  ocPayloadRef: unknown;
  at: number | null;
  seq: number | null;
  sSeq: number | null;
  mGen: number;
  pf: boolean;
}

interface TasksBoardSeedEntry {
  readonly scopeKey: string;
  readonly row: TaskRow;
  readonly byId?: ReadonlyMap<string, TaskRow>;
  readonly patchedAtGen: number;
}

type TasksBoardSeedProvider = (taskId: string, scope: TasksCacheScope) => TasksBoardSeedLookup | null;
type TasksWipeListener = (reason: TasksCacheWipeReason) => void;

interface TasksInFlightEntry {
  readonly key: string;
  readonly partitionKey: string;
  readonly url: string;
  readonly viewer: string;
  readonly hasExplicitPrincipal: boolean;
  readonly startedMutGen: number;
  readonly ac: AbortController;
  readonly promise: Promise<TasksJsonGetResult>;
  refs: number;
  fgRefs: number;
}

interface TasksClientStore {
  activeScope: TasksCacheScope | null;
  epoch: number;
  mutationGen: number;
  writeSeq: number;
  authBlocked: boolean;
  boardLeases: number;
  detailLeases: number;
  watcherLeases: number;
  unsubPurge: (() => void) | null;
  readonly detailLru: Map<string, TasksDetailLruEntry>;
  readonly boardSeeds: Map<string, TasksBoardSeedEntry>;
  readonly seedProviders: Set<TasksBoardSeedProvider>;
  readonly pageMirror: Map<string, TasksPageMirrorEntry>;
  readonly inFlight: Map<string, TasksInFlightEntry>;
  readonly wipeListeners: Set<TasksWipeListener>;
  readonly pfWipe: Set<TasksWipeListener>;
}

const tasksClientStores = new WeakMap<TasksFetchClient, TasksClientStore>();
const activeTasksClientStores = new Set<TasksClientStore>();
let purgeBc: BroadcastChannel | null = null;

const unref = (h: unknown): void => { (h as { unref?: () => void } | null)?.unref?.(); };
const fin = (v: unknown): number | null => (typeof v === 'number' && Number.isFinite(v) ? v : null);
const nn = (v: number | undefined, d: number): number => Math.max(0, Math.trunc(v ?? d));
const isNewer = (v: number, g: number, cv: number, cg: number): boolean => v > cv || (v === cv && g > cg);
const fireWipe = (fns: Set<TasksWipeListener>, r: TasksCacheWipeReason): void => {
  for (const f of [...fns]) { try { f(r); } catch { /* isolate listener */ } }
};

function getClientStore(client: TasksFetchClient, create: true): TasksClientStore;
function getClientStore(client: TasksFetchClient, create: false): TasksClientStore | undefined;
function getClientStore(client: TasksFetchClient, create: boolean): TasksClientStore | undefined {
  const existing = tasksClientStores.get(client);
  if (existing || !create) return existing;
  const store: TasksClientStore = {
    activeScope: null, epoch: 0, mutationGen: 0, writeSeq: 0, authBlocked: false,
    boardLeases: 0, detailLeases: 0, watcherLeases: 0, unsubPurge: null,
    detailLru: new Map(), boardSeeds: new Map(), seedProviders: new Set(),
    pageMirror: new Map(), inFlight: new Map(), wipeListeners: new Set(), pfWipe: new Set(),
  };
  tasksClientStores.set(client, store);
  return store;
}

function safeFormatDbName(principalHash: string, storeId: string, instanceId: string): string {
  try {
    return formatIdbName(principalHash, storeId, instanceId);
  } catch {
    return '';
  }
}

function matchesTasksPurgeTarget(target: PurgeTarget, scope: TasksCacheScope | null): boolean {
  if (target === null) return true;
  if (!scope) return false;
  if (typeof target === 'string') {
    if (scope.dbName && target === scope.dbName) return true;
    const formatted = safeFormatDbName(scope.principalHash, scope.storeId, scope.instanceId);
    return Boolean(formatted && target === formatted);
  }
  return isObj(target) && target.instanceId === scope.instanceId;
}

const totalLeases = (s: TasksClientStore): number => s.boardLeases + s.detailLeases + s.watcherLeases;
const viewLeases = (s: TasksClientStore): number => s.boardLeases + s.detailLeases;
const storeHasCachedData = (s: TasksClientStore): boolean => s.detailLru.size > 0 || s.boardSeeds.size > 0 || s.pageMirror.size > 0;

function ensurePurgeSubscription(store: TasksClientStore): void {
  activeTasksClientStores.add(store);
  if (!purgeBc && typeof BroadcastChannel === 'function') {
    try {
      const bc = new BroadcastChannel(`${IDB_PREFIX}:cache-purge`);
      unref(bc);
      bc.onmessage = (ev: MessageEvent) => {
        const d: unknown = ev.data;
        if (!isObj(d) || typeof d['dbName'] !== 'string' || typeof d['instanceId'] !== 'string') return;
        for (const s of [...activeTasksClientStores]) {
          const sc = s.activeScope;
          if (sc && (matchesTasksPurgeTarget(d['dbName'], sc) || ((!sc.dbName || !d['dbName']) && d['instanceId'] === sc.instanceId))) {
            wipeClientStore(s, 'purge', { notify: true, clearActiveScope: true });
          }
        }
      };
      purgeBc = bc;
    } catch { /* ignore */ }
  }
  if (store.unsubPurge) return;
  store.unsubPurge = onCrossTabPurge((target) => {
    if (matchesTasksPurgeTarget(target, store.activeScope)) {
      wipeClientStore(store, 'purge', { notify: true, clearActiveScope: true });
    }
  });
}

function maybeReleasePurgeSubscription(store: TasksClientStore): void {
  if (totalLeases(store) > 0 || store.pfWipe.size > 0 || storeHasCachedData(store)) return;
  if (store.unsubPurge) {
    const off = store.unsubPurge;
    store.unsubPurge = null;
    off();
  }
  activeTasksClientStores.delete(store);
  if (!activeTasksClientStores.size && purgeBc) {
    try { purgeBc.close(); } catch { /* ignore */ }
    purgeBc = null;
  }
}

function notifyHostAuthWipe(cache?: TasksOfflineCacheLike | null): void {
  if (typeof cache?.handleAuthRequired !== 'function') return;
  try { void cache.handleAuthRequired().catch(() => undefined); } catch { /* best-effort after local wipe */ }
}

function wipeClientStore(
  store: TasksClientStore,
  reason: TasksCacheWipeReason,
  opts: {
    readonly notify?: boolean;
    readonly clearActiveScope?: boolean;
    readonly nextScope?: TasksCacheScope;
    readonly clearAuthBlock?: boolean;
    readonly keepSummarySnaps?: boolean;
    readonly cache?: TasksOfflineCacheLike | null;
  } = {},
): void {
  store.epoch += 1;
  if (reason === 'auth') store.authBlocked = true;
  else if (reason === 'manual' || reason === 'unmount' || opts.clearAuthBlock) store.authBlocked = false;
  store.detailLru.clear();
  store.boardSeeds.clear();
  if (opts.keepSummarySnaps) {
    for (const [k, entry] of [...store.pageMirror.entries()]) {
      if (entry.kind !== 'snap') store.pageMirror.delete(k);
    }
  } else {
    store.pageMirror.clear();
  }
  const abortPf: TasksInFlightEntry[] = [];
  for (const [k, e] of [...store.inFlight]) {
    if (!e.fgRefs) { store.inFlight.delete(k); abortPf.push(e); }
  }
  if (reason === 'auth' || reason === 'purge') store.inFlight.clear();
  if (opts.nextScope !== undefined) store.activeScope = opts.nextScope;
  else if (opts.clearActiveScope) store.activeScope = null;
  if (reason === 'auth') notifyHostAuthWipe(opts.cache);
  fireWipe(store.pfWipe, reason);
  for (const e of abortPf) if (!e.ac.signal.aborted) e.ac.abort();
  if (opts.notify) fireWipe(store.wipeListeners, reason);
  maybeReleasePurgeSubscription(store);
}

function lruSet<V>(map: Map<string, V>, key: string, value: V, max: number): void {
  if (map.has(key)) map.delete(key);
  map.set(key, value);
  while (map.size > max) {
    const oldest = map.keys().next().value;
    if (oldest === undefined) break;
    map.delete(oldest);
  }
}

function lruTouch<V>(map: Map<string, V>, key: string, value: V): void {
  map.delete(key);
  map.set(key, value);
}

function readClientInstanceId(client?: TasksFetchClient | null): string {
  if (!client || typeof client !== 'object') return '';
  const raw = (client as { readonly instanceId?: unknown }).instanceId;
  return typeof raw === 'string' ? raw.trim() : '';
}

/** Resolves the canonical `(instanceId, principalHash, storeId)` + viewer cache scope. */
export function resolveTasksCacheScope(opts: {
  readonly client?: TasksFetchClient | null;
  readonly cache?: TasksOfflineCacheLike | null;
  readonly storeId?: string;
  readonly viewer?: string;
  readonly scope?: TasksCacheScopeInput;
} = {}): TasksCacheScope {
  const part = opts.cache?.partition;
  const instanceId = (opts.scope?.instanceId ?? part?.instanceId ?? readClientInstanceId(opts.client)).trim() || 'default';
  const explicitPrincipal = (opts.scope?.principalHash ?? part?.principalHash ?? '').trim();
  const viewer = (opts.viewer ?? '').trim().toLowerCase();
  const hasExplicitPrincipal = explicitPrincipal.length > 0;
  const principalHash = hasExplicitPrincipal ? explicitPrincipal : (viewer ? `viewer:${viewer}` : 'anon');
  const storeId = (opts.scope?.storeId ?? opts.storeId ?? part?.storeId ?? '').trim() || 'default';
  const partitionKey = [instanceId, principalHash, storeId].map(encodeURIComponent).join(':');
  const key = `${partitionKey}\0${viewer}`;
  const dbName = part?.dbName?.trim() || safeFormatDbName(principalHash, part?.storeId?.trim() || storeId, instanceId);
  return Object.freeze({ instanceId, principalHash, storeId, dbName, viewer, hasExplicitPrincipal, partitionKey, key });
}

function isWatcherCompatibleScope(prev: TasksCacheScope, next: TasksCacheScope): boolean {
  return next.viewer === ''
    && prev.hasExplicitPrincipal === next.hasExplicitPrincipal
    && prev.instanceId === next.instanceId
    && prev.storeId === next.storeId
    && (!next.hasExplicitPrincipal || prev.principalHash === next.principalHash);
}

/**
 * Aligns a client's in-memory L1 caches to `scope`, wiping the 8-item detail LRU,
 * board-row seeds, and page mirror synchronously whenever `(instanceId, principalHash, storeId)`
 * or the active viewer changes. Returns `true` when a prior scope was wiped.
 */
export function syncTasksCacheScope(
  client: TasksFetchClient,
  scope: TasksCacheScope,
  opts: { readonly fromWatcher?: boolean } = {},
): boolean {
  const store = getClientStore(client, true);
  const prev = store.activeScope;
  if (!prev) {
    store.activeScope = scope;
    return false;
  }
  if (prev.key === scope.key) return false;
  if (opts.fromWatcher && isWatcherCompatibleScope(prev, scope)) return false;
  // A viewer-less watcher seeded the initial scope before board/detail attached with its viewer handle.
  if (
    !opts.fromWatcher
    && scope.viewer !== ''
    && isWatcherCompatibleScope(scope, prev)
    && !store.detailLru.size
    && !store.boardSeeds.size
    && (scope.hasExplicitPrincipal
      ? [...store.pageMirror.values()].every((e) => e.kind === 'snap')
      : !store.pageMirror.size)
  ) {
    store.activeScope = scope;
    return false;
  }
  wipeClientStore(store, 'scope', {
    notify: false,
    nextScope: scope,
    clearAuthBlock: prev.instanceId !== scope.instanceId || prev.principalHash !== scope.principalHash,
  });
  return true;
}

/** Acquires a ref-counted L1 cache lease; releasing the last board/detail lease wipes the detail LRU & seeds synchronously. */
export function acquireTasksCacheLease(
  client: TasksFetchClient,
  kind: TasksCacheLeaseKind,
  opts: {
    readonly scope?: TasksCacheScope;
    readonly onWipe?: TasksWipeListener;
  } = {},
): () => void {
  const store = getClientStore(client, true);
  if (kind === 'board') store.boardLeases += 1;
  else if (kind === 'detail') store.detailLeases += 1;
  else store.watcherLeases += 1;
  if (opts.onWipe) store.wipeListeners.add(opts.onWipe);
  if (opts.scope) {
    syncTasksCacheScope(client, opts.scope, { fromWatcher: kind === 'watcher' });
  }
  ensurePurgeSubscription(store);
  let done = false;
  return () => {
    if (done) return;
    done = true;
    if (opts.onWipe) store.wipeListeners.delete(opts.onWipe);
    if (kind === 'board') { if (!(store.boardLeases = Math.max(0, store.boardLeases - 1))) store.boardSeeds.clear(); }
    else if (kind === 'detail') store.detailLeases = Math.max(0, store.detailLeases - 1);
    else store.watcherLeases = Math.max(0, store.watcherLeases - 1);
    const view = kind === 'board' || kind === 'detail';
    if (!totalLeases(store)) wipeClientStore(store, 'unmount', { notify: false, clearActiveScope: true });
    else if (view && !viewLeases(store)) wipeClientStore(store, 'unmount', { notify: false, clearActiveScope: false, keepSummarySnaps: true });
    else maybeReleasePurgeSubscription(store);
  };
}

export function clearTasksMemoryCache(
  client?: TasksFetchClient | null, reason: TasksCacheWipeReason = 'manual', cache?: TasksOfflineCacheLike | null,
): void {
  const opt = { notify: reason === 'auth' || reason === 'purge', clearActiveScope: true, ...(cache !== undefined && { cache }) };
  if (client) {
    const s = getClientStore(client, false);
    s ? wipeClientStore(s, reason, opt) : reason === 'auth' && notifyHostAuthWipe(cache);
    return;
  }
  for (const s of [...activeTasksClientStores]) wipeClientStore(s, reason, opt);
}

export const getTasksCacheEpoch = (c: TasksFetchClient): number => getClientStore(c, false)?.epoch ?? 0;
export const getTasksMutationGen = (c: TasksFetchClient): number => getClientStore(c, false)?.mutationGen ?? 0;

function clearDetailFresh(s: TasksClientStore | undefined, dropEtag: boolean): void {
  if (!s) return;
  for (const e of s.detailLru.values()) {
    if (dropEtag) e.etag = null;
    e.at = null;
    e.pf = false;
  }
}

/** Clears L1 detail prefetch/TTL freshness while keeping payloads and ETags for 304 SWR. */
export function invalidateTasksDetailFreshness(client: TasksFetchClient): void {
  clearDetailFresh(getClientStore(client, false), false);
}

/** Bumps the client's mutation generation and drops cached ETags while keeping L1 payloads for zero-flash SWR. */
export function invalidateTasksClientEtags(client: TasksFetchClient): number {
  const store = getClientStore(client, true);
  store.mutationGen += 1;
  clearDetailFresh(store, true);
  for (const e of store.pageMirror.values()) e.etag = null;
  return store.mutationGen;
}

export const resolveTasksLoadState = (x: TasksLoadStateInput): TasksLoadState =>
  x.waitingUncached ? (x.skeletonReady ? 'skeleton' : 'quiet')
    : !x.hasLoadedData && !x.hasItems && (x.offlineUncached || x.hasError) ? (x.offlineUncached ? 'offline' : 'error')
    : x.isEmpty ? (x.hasActiveFilter ? 'empty_filtered' : 'empty') : 'content';

export const isTasksSyncAuthRequired = (s?: Pick<TasksSyncSnapshot, 'phase' | 'authRequired'> | null): boolean =>
  !!s && (s.authRequired === true || s.phase === 'paused_auth');

const sp = (s: string): string[] => s.split(' '),
  TP = sp('task: task- proposal: goal: goal- triage: inbox: approval: approve: decision: flywheel: friction:'),
  TX = sp('agent: presence: wm: read_marker: trace: telemetry: session: heartbeat: quota: usage:'),
  TT = sp('task proposal task_proposal goal workstream flywheel_triage flywheel_binding flywheel_state merge_train tool_access_request inbox input_request approval review decision friction status: waiting: attention: review: reviewer: priority: goal: task: flywheel: triage: approval: decision: blocked blocked: needs_decision needs_review needs_triage'),
  TB = sp('flywheel_triage flywheel_state flywheel_bindings tool_access_requests approvals'),
  TE = sp('task. tasks. proposal. goal. flywheel. triage. tool_access. approval. inbox. decision.'),
  act = (action: TasksSyncDecision['action'], recoveredLive = false): TasksSyncDecision => ({ action, recoveredLive }),
  S0 = act('none'), SR = act('reload', true);

export const subscribeTasksScoped = (
  sub: ((f: object, fn: () => void, sig?: AbortSignal) => () => void) | undefined,
  p: readonly string[], t: readonly string[], fn: () => void, sig: AbortSignal,
): (() => void) | null => sub
  ? sub({ prefixes: [...TP, ...p], excludePrefixes: TX, tags: [...TT, ...t], tables: TB, eventKinds: TE }, fn, sig)
  : null;

export function createTasksSyncTracker(initial?: TasksSyncSnapshot | null): TasksSyncTracker {
  let sid = '', ph = '', ep = 0, okAt = 0, wl = false, wo = false, wa = false, tr = false, bs = false, fl = false;
  const init = (s?: TasksSyncSnapshot | null): void => {
    sid = s?.storeId ?? ''; ph = s?.phase ?? ''; ep = fin(s?.storeEpoch) ?? 0;
    wa = isTasksSyncAuthRequired(s); wl = ph === 'live'; wo = ph === 'offline'; tr = bs = fl = false; okAt = 0;
  };
  init(initial);
  return {
    observe(s, now = Date.now()) {
      const np = s.phase ?? '', ne = fin(s.storeEpoch) ?? 0;
      if (isTasksSyncAuthRequired(s)) { sid = s.storeId; ph = np; ep = ne; wa = wo = fl = true; tr = bs = false; return act('auth_required'); }
      if (s.storeId !== sid || ne !== ep) { init(s); return act('store_changed'); }
      const pp = ph, pa = wa, fr = tr && !fl, rc = pp === 'reconnecting' && !wl && !wo && !pa && fr && (bs || (okAt > 0 && now - okAt <= INITIAL_HELLO_GRACE_MS));
      ph = np; ep = ne; wa = false;
      if (np === 'offline') { wo = true; return S0; }
      if (np !== 'live') return S0;
      wl = true; wo = false;
      return pp === 'offline' || pa || (pp === 'reconnecting' && !rc) || (!fr && (rc || pp === 'hydrating' || pp === 'connecting')) ? SR : S0;
    },
    markFetchStarted() { tr = bs = true; fl = false; },
    markFetchSucceeded(_s, now = Date.now()) { tr = true; bs = fl = false; okAt = now; },
    markFetchFailed() { bs = false; fl = true; },
    reset: init,
  };
}

function cacheMatchesScope(cache: TasksOfflineCacheLike, scope: TasksCacheScope): boolean {
  const part = cache.partition;
  if (!part) return true;
  if (part.instanceId.trim() !== scope.instanceId) return false;
  if (part.principalHash.trim() !== scope.principalHash) return false;
  const partStore = part.storeId.trim() || 'default';
  // Workbench mounts one default-partitioned OfflineCache whose keys encode non-default storeIds;
  // any explicitly non-default partition must match scope.storeId verbatim.
  return partStore === scope.storeId || partStore === 'default';
}

function buildPeekOpts(cache: TasksOfflineCacheLike, scope: TasksCacheScope): TasksPeekPageOptions | undefined {
  const part = cache.partition;
  if (!part) return undefined;
  const partStore = part.storeId.trim() || 'default';
  return {
    instanceId: scope.instanceId,
    principalHash: scope.principalHash,
    storeId: partStore === 'default' ? partStore : scope.storeId,
  };
}

function peekOfflineCacheRaw(
  cache: TasksOfflineCacheLike | null | undefined,
  key: string,
  scope: TasksCacheScope,
): TasksCachedPageHit<JsonValue> | null {
  if (!cache || typeof cache.peekPage !== 'function' || !cacheMatchesScope(cache, scope)) return null;
  try {
    return cache.peekPage<JsonValue>(key, buildPeekOpts(cache, scope));
  } catch {
    return null;
  }
}

/** Keeps top-level `tasks`/`proposals` intact so host `stripDeletedNode` continues working on cached pages. */
function wrapTasksCachedPayload(raw: JsonValue, scope: TasksCacheScope, etag: string | null): JsonValue {
  if (!isObj(raw)) return raw;
  const meta: Record<string, JsonValue> = { v: 1, scope: scope.partitionKey };
  if (scope.viewer) meta['viewer'] = scope.viewer;
  if (etag) meta['etag'] = etag;
  if (Array.isArray(raw['tasks'])) meta['tc'] = raw['tasks'].length;
  if (Array.isArray(raw['proposals'])) meta['pc'] = raw['proposals'].length;
  return { ...(raw as Record<string, JsonValue>), [TASKS_SWR_META_KEY]: meta };
}

function unwrapTasksCachedPayload(
  payload: JsonValue,
  scope: TasksCacheScope,
  stale: boolean,
): { readonly raw: JsonValue; readonly etag: string | null } | null {
  if (!isObj(payload)) return { raw: payload, etag: null };
  if (!Object.hasOwn(payload, TASKS_SWR_META_KEY)) {
    const sid = typeof payload['store_id'] === 'string' ? payload['store_id'].trim() : '';
    return sid && sid !== scope.storeId ? null : { raw: payload, etag: null };
  }
  const meta = payload[TASKS_SWR_META_KEY];
  if (!isObj(meta) || meta['v'] !== 1 || meta['scope'] !== scope.partitionKey) return null;
  const metaViewer = typeof meta['viewer'] === 'string' ? meta['viewer'] : '';
  if (metaViewer && scope.viewer && metaViewer !== scope.viewer) return null;
  const { [TASKS_SWR_META_KEY]: _drop, ...rest } = payload as Record<string, JsonValue>;
  const rawEtag = typeof meta['etag'] === 'string' && meta['etag'].trim() ? meta['etag'].trim() : null;
  const tcMismatch = typeof meta['tc'] === 'number' && Array.isArray(rest['tasks']) && rest['tasks'].length !== meta['tc'];
  const pcMismatch = typeof meta['pc'] === 'number' && Array.isArray(rest['proposals']) && rest['proposals'].length !== meta['pc'];
  return { raw: rest, etag: stale || tcMismatch || pcMismatch ? null : rawEtag };
}

function mirrorMatchesScope(entry: TasksPageMirrorEntry, scope: TasksCacheScope): boolean {
  if (entry.scopeKey === scope.key) return true;
  return entry.kind === 'snap'
    && scope.hasExplicitPrincipal
    && entry.partitionKey === scope.partitionKey
    && (entry.viewer === '' || scope.viewer === '');
}

/** Synchronously reads a cached Tasks page from host L1 `peekPage` (or scoped in-memory mirror before IDB settles). */
export function peekTasksPage(
  client: TasksFetchClient | null | undefined,
  cache: TasksOfflineCacheLike | null | undefined,
  key: string,
  scope: TasksCacheScope,
): TasksCachedPageResult | null {
  const store = client ? getClientStore(client, false) : undefined;
  const ocHit = peekOfflineCacheRaw(cache, key, scope);
  const rawMem = store?.pageMirror.get(key);
  const mem = rawMem && mirrorMatchesScope(rawMem, scope) ? rawMem : undefined;
  if (mem && cache && mem.persistedInOc === cache && !ocHit) {
    // Host L1 dropped/purged/deleted this entry; never resurrect it from the local mirror.
    store!.pageMirror.delete(key);
    return null;
  }
  if (ocHit) {
    const stale = ocHit.stale === true;
    const unwrapped = unwrapTasksCachedPayload(ocHit.payload, scope, stale);
    if (unwrapped) {
      if (mem && mem.persistedInOc === null && !stale) {
        // Newer in-flight putPage has not yet committed to host L1.
        lruTouch(store!.pageMirror, key, mem);
        return { raw: mem.raw, etag: mem.etag, stale: mem.stale, source: 'memory' };
      }
      const etag = unwrapped.etag === null
        ? null
        : (mem && mem.persistedInOc === cache ? mem.etag : unwrapped.etag);
      return { raw: unwrapped.raw, etag, stale, source: 'offline_cache' };
    }
  }
  if (mem && store) {
    lruTouch(store.pageMirror, key, mem);
    return { raw: mem.raw, etag: mem.etag, stale: mem.stale, source: 'memory' };
  }
  return null;
}

/** Reads a cached Tasks page asynchronously from `offlineCache.getPage` with fail-closed scope verification. */
export async function getTasksPage(
  cache: TasksOfflineCacheLike | null | undefined,
  key: string,
  scope: TasksCacheScope,
): Promise<TasksCachedPageResult | null> {
  if (!cache || !cacheMatchesScope(cache, scope)) return null;
  const hit = await cache.getPage<JsonValue>(key).catch(() => null);
  if (!hit || !cacheMatchesScope(cache, scope)) return null;
  const stale = hit.stale === true;
  const unwrapped = unwrapTasksCachedPayload(hit.payload, scope, stale);
  return unwrapped ? { raw: unwrapped.raw, etag: unwrapped.etag, stale, source: 'offline_cache' } : null;
}

/** Persists a Tasks page into the scoped in-memory mirror (if leased) and host `offlineCache.putPage`. */
export function putTasksPage(
  client: TasksFetchClient | null | undefined,
  cache: TasksOfflineCacheLike | null | undefined,
  scope: TasksCacheScope,
  input: {
    readonly key: string;
    readonly scopeKey: string;
    readonly kind: 'tasks' | 'snap';
    readonly raw: JsonValue;
    readonly etag?: string | null;
    readonly asOfSeq?: number;
    readonly stale?: boolean;
    readonly expectedEpoch?: number;
    readonly mirror?: boolean;
  },
): Promise<boolean> {
  const store = client ? getClientStore(client, false) : undefined;
  if (store && input.expectedEpoch !== undefined && store.epoch !== input.expectedEpoch) {
    return Promise.resolve(false);
  }
  const etag = input.etag?.trim() || null;
  const stale = input.stale === true;
  let memEntry: TasksPageMirrorEntry | null = null;
  const canMirror = Boolean(
    store
    && input.mirror !== false
    && (viewLeases(store) > 0 || (input.kind === 'snap' && store.watcherLeases > 0))
    && (!store.activeScope || store.activeScope.key === scope.key || (input.kind === 'snap' && isWatcherCompatibleScope(store.activeScope, scope))),
  );
  if (canMirror && store) {
    if (!store.activeScope) store.activeScope = scope;
    memEntry = {
      scopeKey: scope.key,
      partitionKey: scope.partitionKey,
      viewer: scope.viewer,
      kind: input.kind,
      raw: input.raw,
      etag,
      stale,
      writeGen: ++store.writeSeq,
      persistedInOc: null,
    };
    lruSet(store.pageMirror, input.key, memEntry, TASKS_PAGE_MIRROR_MAX);
  }
  if (!cache || !cacheMatchesScope(cache, scope)) return Promise.resolve(false);
  const startEpoch = store?.epoch ?? 0;
  const wrapped = wrapTasksCachedPayload(input.raw, scope, etag);
  return cache.putPage({
    key: input.key,
    scopeKey: input.scopeKey,
    kind: input.kind,
    payload: wrapped,
    ...(input.asOfSeq !== undefined ? { asOfSeq: input.asOfSeq } : {}),
    ...(stale ? { stale: true } : {}),
  }).then((ok) => {
    if (
      ok
      && store
      && memEntry
      && store.epoch === startEpoch
      && store.pageMirror.get(input.key)?.writeGen === memEntry.writeGen
      && peekOfflineCacheRaw(cache, input.key, scope) !== null
    ) {
      memEntry.persistedInOc = cache;
    }
    return ok;
  }).catch(() => false);
}

/** Merges a newer-version `TaskRow` over an older detailed row without dropping omitted detail-only fields. */
export function mergeNewerTaskRow(older: TaskRow, newer: TaskRow): TaskRow {
  return Object.freeze({
    ...older,
    ...newer,
    ...(newer.description === undefined && older.description !== undefined ? { description: older.description } : {}),
    ...(newer.summary === undefined && older.summary !== undefined ? { summary: older.summary } : {}),
    ...(newer.acceptance === undefined && older.acceptance !== undefined ? { acceptance: older.acceptance } : {}),
    ...(newer.steps === undefined && older.steps !== undefined ? { steps: older.steps } : {}),
    ...(newer.decision_history === undefined && older.decision_history !== undefined ? { decision_history: older.decision_history } : {}),
    ...(newer.origins.length === 0 && older.origins.length > 0 && newer.derived_from.length === older.derived_from.length
      ? { origins: older.origins }
      : {}),
  });
}

function toSeedPrereq(id: string, byId?: ReadonlyMap<string, TaskRow>): TaskPrereqEntry {
  const hit = byId?.get(id);
  return {
    id,
    exists: true,
    title: hit?.title ?? id,
    status: hit?.status ?? null,
    ...(hit ? { resolved: hit.status === 'done' } : {}),
  };
}

/** Builds a frame-0 partial `TaskDetailPayload` from a board `TaskRow` (including ancestor crumbs to prevent CLS). */
export function buildTaskDetailSeed(
  row: TaskRow,
  byId?: ReadonlyMap<string, TaskRow>,
  storeId = 'default',
): TaskDetailPayload {
  const ancestors: TaskRow[] = [];
  const seen = new Set<string>([row.id]);
  let pid = row.parent_id?.trim() || '';
  while (pid && !seen.has(pid) && ancestors.length < 16) {
    seen.add(pid);
    const parent = byId?.get(pid);
    if (!parent) break;
    ancestors.push(parent);
    pid = parent.parent_id?.trim() || '';
  }
  if (ancestors.length === 0 && row.parent_id?.trim()) {
    const parentId = row.parent_id.trim();
    const stub = parseTaskRow({
      id: parentId,
      title: row.parent_title?.trim() || parentId,
      status: 'in_progress',
      is_container: true,
    });
    if (stub) ancestors.push(stub);
  }
  const children: TaskRow[] = [];
  if (byId) {
    for (const cid of row.children_ids) {
      const child = byId.get(cid);
      if (child) children.push(child);
    }
  }
  const edges = row.edges ?? null;
  const relatesTo = edges?.relates_to ? [...edges.relates_to] : [];
  const unblockIds = edges?.unblocks ?? [];
  const discussionThreadId = resolveTaskDiscussionThreadId(row);
  return {
    store_id: storeId.trim() || 'default',
    task: row,
    children,
    ancestors,
    relates_to: relatesTo,
    ...(relatesTo.length > 0 ? { related: relatesTo.map((id) => toSeedPrereq(id, byId)) } : {}),
    ...(unblockIds.length > 0 ? { unblocks: unblockIds.map((id) => toSeedPrereq(id, byId)) } : {}),
    ...(edges ? { edges } : {}),
    ...(discussionThreadId ? { thread_id: discussionThreadId, discussion_thread_id: discussionThreadId } : {}),
    ...(row.channel ? { thread_channel: row.channel } : {}),
    ...(row.activity_thread_id !== undefined ? { activity_thread_id: row.activity_thread_id } : {}),
    readiness_ready: unresolvedPrereqsOf(row, byId ?? new Map()).length === 0,
    readiness_unblocks_count: Math.max(row.unblocks_count ?? 0, row.attention?.unblocks_count ?? 0, unblockIds.length),
    timeline: [],
  };
}

/** Registers a live board-row seed provider scoped strictly to its owning `tasks.board` mount. */
export function registerTasksBoardSeedProvider(
  client: TasksFetchClient,
  provider: TasksBoardSeedProvider,
): () => void {
  const store = getClientStore(client, true);
  store.seedProviders.add(provider);
  return () => {
    store.seedProviders.delete(provider);
  };
}

/** Records a board-row seed for instant frame-0 `tasks.detail` painting without overwriting higher-version seeds. */
export function seedTaskDetailFromRow(
  client: TasksFetchClient,
  scope: TasksCacheScope,
  row: TaskRow,
  byId?: ReadonlyMap<string, TaskRow>,
  patchedAtGen = 0,
): void {
  const store = getClientStore(client, true);
  syncTasksCacheScope(client, scope);
  const prev = store.boardSeeds.get(row.id);
  if (prev && prev.scopeKey === scope.key && isNewer(prev.row.version, prev.patchedAtGen, row.version, patchedAtGen)) return;
  lruSet(store.boardSeeds, row.id, {
    scopeKey: scope.key,
    row,
    ...(byId ? { byId } : {}),
    patchedAtGen,
  }, TASKS_BOARD_SEED_MAX);
  ensurePurgeSubscription(store);
}

/** Records a local post-mutation/optimistic board-row patch and advances any older L1 detail entry for the same task. */
export function recordTasksLocalRowPatch(
  client: TasksFetchClient,
  scope: TasksCacheScope,
  row: TaskRow,
  byId?: ReadonlyMap<string, TaskRow>,
): number {
  const gen = invalidateTasksClientEtags(client);
  seedTaskDetailFromRow(client, scope, row, byId, gen);
  const store = getClientStore(client, true);
  const cur = store.detailLru.get(row.id);
  if (cur && cur.scopeKey === scope.key && row.version >= cur.detail.task.version) {
    store.detailLru.set(row.id, {
      scopeKey: scope.key,
      detail: { ...cur.detail, task: mergeNewerTaskRow(cur.detail.task, row) },
      etag: null,
      stale: true,
      patchedAtGen: gen,
      writeGen: ++store.writeSeq,
      persistedInOc: cur.persistedInOc,
      ocPayloadRef: null,
      at: null, seq: null, sSeq: null, mGen: gen, pf: false,
    });
  }
  return gen;
}

/** Inserts or promotes a full `TaskDetailPayload` in the bounded 8-item scoped L1 LRU (never downgrading `version`). */
export function putTaskDetailLru(
  client: TasksFetchClient,
  scope: TasksCacheScope,
  detail: TaskDetailPayload,
  opts: {
    readonly raw?: JsonValue;
    readonly etag?: string | null;
    readonly stale?: boolean;
    readonly patchedAtGen?: number;
    readonly expectedEpoch?: number;
    readonly persistedInOc?: TasksOfflineCacheLike | null;
    readonly ocPayloadRef?: unknown;
    readonly fetchedAtMs?: number | null;
    readonly asOfSeq?: number | null;
    readonly syncSeq?: number | null;
    readonly fetchedMutGen?: number;
    readonly prefetched?: boolean;
  } = {},
): number | null {
  const store = getClientStore(client, true);
  if (opts.expectedEpoch !== undefined) {
    if (store.epoch !== opts.expectedEpoch) return null;
    if (store.activeScope && store.activeScope.key !== scope.key && !isWatcherCompatibleScope(scope, store.activeScope)) {
      return null;
    }
  }
  syncTasksCacheScope(client, scope);
  const taskId = detail.task.id;
  if (!taskId) return null;
  const patchedAtGen = opts.patchedAtGen ?? 0;
  const prev = store.detailLru.get(taskId);
  if (prev && prev.scopeKey === scope.key && isNewer(prev.detail.task.version, prev.patchedAtGen, detail.task.version, patchedAtGen)) return null;
  const writeGen = ++store.writeSeq, stale = opts.stale === true;
  const at = stale ? null : fin(opts.fetchedAtMs), seq = fin(opts.asOfSeq);
  lruSet(store.detailLru, taskId, {
    scopeKey: scope.key, detail, ...(opts.raw !== undefined ? { raw: opts.raw } : {}),
    etag: opts.etag?.trim() || null, stale, patchedAtGen, writeGen,
    persistedInOc: opts.persistedInOc ?? null, ocPayloadRef: opts.ocPayloadRef ?? null,
    at, seq, sSeq: opts.syncSeq !== undefined ? fin(opts.syncSeq) : seq,
    mGen: opts.fetchedMutGen ?? store.mutationGen, pf: Boolean(opts.prefetched && at !== null),
  }, TASKS_DETAIL_LRU_MAX);
  ensurePurgeSubscription(store);
  return writeGen;
}

/** Binds an existing 8-item LRU entry to host `offlineCache` L1 once `putPage` commits so later host wipes drop it. */
export function markTaskDetailPersisted(
  client: TasksFetchClient,
  scope: TasksCacheScope,
  taskId: string,
  writeGen: number,
  cache: TasksOfflineCacheLike,
  cacheKey: string,
  expectedEpoch: number,
): void {
  const store = getClientStore(client, false);
  if (!store || store.epoch !== expectedEpoch) return;
  const entry = store.detailLru.get(taskId);
  if (!entry || entry.scopeKey !== scope.key || entry.writeGen !== writeGen) return;
  const ocHit = peekOfflineCacheRaw(cache, cacheKey, scope);
  if (!ocHit) return;
  entry.persistedInOc = cache;
  entry.ocPayloadRef = ocHit.payload;
}

/** Evicts a single task from the scoped 8-item L1 detail LRU and board-row seeds (e.g. on HTTP 404). */
export function deleteTaskDetailCache(
  client: TasksFetchClient,
  scope: TasksCacheScope,
  taskId: string,
  cache?: TasksOfflineCacheLike | null,
  cacheKey?: string,
): void {
  const store = getClientStore(client, false);
  if (store) {
    if (store.detailLru.get(taskId)?.scopeKey === scope.key) store.detailLru.delete(taskId);
    if (store.boardSeeds.get(taskId)?.scopeKey === scope.key) store.boardSeeds.delete(taskId);
    if (cacheKey && store.pageMirror.get(cacheKey)?.scopeKey === scope.key) store.pageMirror.delete(cacheKey);
    maybeReleasePurgeSubscription(store);
  }
  if (cache && cacheKey && typeof cache.deletePage === 'function' && cacheMatchesScope(cache, scope)) {
    void cache.deletePage(cacheKey).catch(() => undefined);
  }
}

/** Returns task IDs currently in the client's 8-item L1 detail LRU in oldest-to-newest order. */
export function getTasksDetailLruKeys(client: TasksFetchClient, scope?: TasksCacheScope): readonly string[] {
  const store = getClientStore(client, false);
  if (!store) return [];
  if (!scope) return [...store.detailLru.keys()];
  const out: string[] = [];
  for (const [id, entry] of store.detailLru.entries()) {
    if (entry.scopeKey === scope.key) out.push(id);
  }
  return out;
}

function lookupBoardSeed(store: TasksClientStore | undefined, taskId: string, scope: TasksCacheScope): TasksBoardSeedEntry | null {
  if (!store) return null;
  let best: TasksBoardSeedEntry | null = null;
  const saved = store.boardSeeds.get(taskId);
  if (saved && saved.scopeKey === scope.key) best = saved;
  for (const provider of store.seedProviders) {
    const hit = provider(taskId, scope);
    if (!hit || hit.row.id !== taskId) continue;
    const gen = hit.patchedAtGen ?? 0;
    if (
      !best
      || hit.row.version > best.row.version
      || (hit.row.version === best.row.version && gen >= best.patchedAtGen)
    ) {
      best = { scopeKey: scope.key, row: hit.row, ...(hit.byId ? { byId: hit.byId } : {}), patchedAtGen: gen };
    }
  }
  return best;
}

function isEntryFresh(
  st: TasksClientStore,
  e: TasksDetailLruEntry,
  curSeq: number | undefined,
  nowMs = Date.now(),
  freshMs = TASKS_PREFETCH_FRESH_MS,
): boolean {
  if (e.stale || e.at === null || e.mGen !== st.mutationGen) return false;
  const age = nowMs - e.at;
  if (age < 0 || age > Math.max(0, freshMs)) return false;
  if (curSeq !== undefined && Number.isFinite(curSeq) && e.seq !== null) {
    if (curSeq > e.seq || (e.sSeq !== null && curSeq < e.sSeq)) return false;
  }
  return true;
}

function isLruFresh(
  st: TasksClientStore,
  scope: TasksCacheScope,
  id: string,
  cache: TasksOfflineCacheLike | null,
  curSeq: number | undefined,
  nowMs: number,
  freshMs: number,
  meta?: { readonly version: number; readonly patchedAtGen?: number } | null,
): boolean {
  const e = st.detailLru.get(id);
  if (!e || e.scopeKey !== scope.key) return false;
  if (cache && e.persistedInOc === cache) {
    const oc = peekOfflineCacheRaw(cache, tasksDetailCacheKey(id, scope.storeId), scope);
    if (!oc) { st.detailLru.delete(id); st.boardSeeds.delete(id); return false; }
    if (oc.stale === true) return false;
  }
  if (!isEntryFresh(st, e, curSeq, nowMs, freshMs)) return false;
  const cv = e.detail.task.version, cg = e.patchedAtGen;
  if (meta && isNewer(meta.version, meta.patchedAtGen ?? 0, cv, cg)) return false;
  const sd = st.boardSeeds.get(id);
  return !(sd && sd.scopeKey === scope.key && isNewer(sd.row.version, sd.patchedAtGen, cv, cg));
}

/**
 * Synchronously resolves frame-0 task detail from (1) the scoped 8-item L1 LRU,
 * (2) host `offlineCache.peekPage`, or (3) a scoped board-row seed, enforcing
 * version/optimistic monotonicity so stale entries never overwrite newer data.
 */
export function resolveInitialTaskDetail(
  client: TasksFetchClient,
  scope: TasksCacheScope,
  taskId: string,
  cache: TasksOfflineCacheLike | null | undefined,
  storeId?: string,
  opts?: ResolveInitialTaskDetailOptions,
): TaskDetailInitialHit | null {
  if (!taskId) return null;
  const store = getClientStore(client, false);
  const cacheKey = tasksDetailCacheKey(taskId, storeId ?? scope.storeId);
  const ocRawHit = peekOfflineCacheRaw(cache, cacheKey, scope);

  let lru = store?.detailLru.get(taskId);
  if (lru && lru.scopeKey !== scope.key) lru = undefined;
  let droppedByHost = false;
  if (lru && cache && lru.persistedInOc === cache && !ocRawHit) {
    store!.detailLru.delete(taskId);
    store!.boardSeeds.delete(taskId);
    lru = undefined;
    droppedByHost = true;
  }

  let full: TaskDetailInitialHit | null = null;
  if (lru && store) {
    lruTouch(store.detailLru, taskId, lru);
    full = {
      detail: lru.detail, isSeed: false, ...(lru.raw !== undefined ? { raw: lru.raw } : {}),
      etag: lru.etag, stale: lru.stale, patchedAtGen: lru.patchedAtGen, source: 'lru',
      ...(lru.seq !== null ? { asOfSeq: lru.seq } : {}),
    };
  }
  if (ocRawHit && (!lru || lru.ocPayloadRef !== ocRawHit.payload)) {
    const stale = ocRawHit.stale === true;
    const unwrapped = unwrapTasksCachedPayload(ocRawHit.payload, scope, stale);
    const parsed = unwrapped ? parseTaskDetailResponse(unwrapped.raw) : null;
    if (parsed && unwrapped && (!full || parsed.task.version > full.detail.task.version)) {
      if (store && viewLeases(store) > 0) {
        putTaskDetailLru(client, scope, parsed, {
          raw: unwrapped.raw, etag: unwrapped.etag, stale, patchedAtGen: 0,
          persistedInOc: cache ?? null, ocPayloadRef: ocRawHit.payload,
        });
      }
      full = { detail: parsed, isSeed: false, raw: unwrapped.raw, etag: unwrapped.etag, stale, patchedAtGen: 0, source: 'offline_cache' };
    }
  }
  if (full && lru && lru.persistedInOc === cache && ocRawHit?.stale === true && !full.stale) {
    full = { ...full, stale: true, etag: null };
  }

  const seed = droppedByHost ? null : lookupBoardSeed(store, taskId, scope);
  if (full) {
    if (seed && isNewer(seed.row.version, seed.patchedAtGen, full.detail.task.version, full.patchedAtGen)) {
      return {
        detail: { ...full.detail, task: mergeNewerTaskRow(full.detail.task, seed.row) },
        isSeed: false, etag: null, stale: true,
        patchedAtGen: Math.max(full.patchedAtGen, seed.patchedAtGen), source: full.source,
      };
    }
    if (full.source === 'lru' && !full.stale && store && lru?.pf && isEntryFresh(store, lru, opts?.curSeq, opts?.nowMs, opts?.freshMs)) {
      if (opts?.consumePrefetch) lru.pf = false;
      return { ...full, freshPrefetch: true };
    }
    return full;
  }
  if (seed) {
    return {
      detail: buildTaskDetailSeed(seed.row, seed.byId, scope.storeId),
      isSeed: true,
      etag: null,
      stale: true,
      patchedAtGen: seed.patchedAtGen,
      source: 'seed',
    };
  }
  return null;
}

function readHeader(res: Response, name: string): string | null {
  try {
    const v = res.headers?.get?.(name);
    return typeof v === 'string' && v.trim() ? v.trim() : null;
  } catch {
    return null;
  }
}

function parseServerSeq(res: Response, etag: string | null): number | null {
  const hdr = readHeader(res, 'x-imp-store-seq');
  if (hdr && /^\d+$/.test(hdr)) {
    const n = Number(hdr);
    if (Number.isSafeInteger(n) && n >= 0) return n;
  }
  if (etag) {
    const m = STORE_WEAK_ETAG_SEQ_RE.exec(etag);
    if (m?.[1]) {
      const n = Number(m[1]);
      if (Number.isSafeInteger(n) && n >= 0) return n;
    }
  }
  return null;
}

function makeAbortError(): TaskApiError {
  return new TaskApiError('Request cancelled.', { status: 0, aborted: true });
}

const isJoinableFlight = (store: TasksClientStore, entry: TasksInFlightEntry): boolean =>
  !entry.ac.signal.aborted && (entry.fgRefs > 0 || entry.startedMutGen === store.mutationGen);

function findCompatibleFlight(store: TasksClientStore, scope: TasksCacheScope, url: string): TasksInFlightEntry | undefined {
  const exact = store.inFlight.get(`${scope.key}\0${url}`);
  if (exact && isJoinableFlight(store, exact)) return exact;
  if (!scope.hasExplicitPrincipal) return undefined;
  for (const entry of store.inFlight.values()) {
    if (
      isJoinableFlight(store, entry)
      && entry.hasExplicitPrincipal
      && entry.partitionKey === scope.partitionKey
      && entry.url === url
      && (entry.viewer === '' || scope.viewer === '')
    ) {
      return entry;
    }
  }
  return undefined;
}

const taskPath = (id: string, sub = ''): string => `${TASKS_LIST_PATH}/${encodeURIComponent(id)}${sub}`;
const propPath = (id: string): string => `${TASKS_PROPOSAL_RESOLVE_PREFIX}/${encodeURIComponent(id)}/resolve`;
const taskDetailUrl = (id: string, storeId?: string): string => buildTasksMutationUrl(taskPath(id), storeId);

/** Returns `true` when a joinable single-flight `GET /api/tasks/<id>` is currently active. */
export function hasInFlightTaskDetail(
  client: TasksFetchClient,
  scope: TasksCacheScope,
  taskId: string,
  storeId?: string,
): boolean {
  if (!taskId) return false;
  const store = getClientStore(client, false);
  return Boolean(store && findCompatibleFlight(store, scope, taskDetailUrl(taskId, storeId)));
}

/**
 * Coalesces identical concurrent `/api/tasks*` GETs per `(client, scope, url)` with
 * ref-counted abort isolation (aborting one caller never aborts sibling callers),
 * conditional `If-None-Match` ETag/304 support, and synchronous L1 wipe on HTTP 401.
 */
export function singleFlightTasksGet(
  client: TasksFetchClient,
  url: string,
  opts: TasksJsonGetOptions = {},
): Promise<TasksJsonGetResult> {
  const callerSig = opts.signal;
  if (callerSig?.aborted) return Promise.reject(makeAbortError());
  const scope = opts.scope ?? resolveTasksCacheScope({ client, ...(opts.cache !== undefined ? { cache: opts.cache } : {}) });
  const store = getClientStore(client, true);
  const flightKey = `${scope.key}\0${url}`;
  const isPrefetch = opts.prefetch === true;

  let entry = opts.bypassInFlight ? undefined : findCompatibleFlight(store, scope, url);
  if (!entry) {
    const ac = new AbortController();
    const startEpoch = store.epoch;
    const startedMutGen = store.mutationGen;
    const priority = opts.priority ?? (isPrefetch ? 'low' : undefined);
    const sendEtag = !opts.bypassEtag && opts.cachedRaw !== undefined ? (opts.etag?.trim() || null) : null;
    const cachedRaw = sendEtag ? opts.cachedRaw : undefined;
    const cacheRef = opts.cache;
    const headers: Record<string, string> = { accept: 'application/json' };
    if (sendEtag) headers['if-none-match'] = sendEtag;
    let created: TasksInFlightEntry | null = null;
    let finished = false;
    const fetchOnce = async (hdrs: Record<string, string>): Promise<Response> => {
      let r: Response;
      try {
        r = await client.fetch(url, { headers: hdrs, signal: ac.signal, ...(priority ? { priority } : {}) });
      } catch (err) {
        throw toTaskApiError(err);
      }
      if (ac.signal.aborted) throw makeAbortError();
      if (r.status === 401) {
        if (store.epoch === startEpoch) {
          wipeClientStore(store, 'auth', { notify: true, clearActiveScope: true, ...(cacheRef !== undefined ? { cache: cacheRef } : {}) });
        }
        throw await readTaskError(r);
      }
      if ((r.ok || r.status === 304) && store.epoch === startEpoch && (created?.fgRefs ?? 0) > 0) {
        store.authBlocked = false;
      }
      return r;
    };
    const run = async (): Promise<TasksJsonGetResult> => {
      try {
        let res = await fetchOnce(headers);
        let etag = readHeader(res, 'etag');
        if (res.status === 304) {
          if (cachedRaw !== undefined) {
            const outEtag = etag ?? sendEtag;
            return { status: 304, notModified: true, raw: cachedRaw, etag: outEtag, serverSeq: parseServerSeq(res, outEtag) };
          }
          res = await fetchOnce({ accept: 'application/json' });
          etag = readHeader(res, 'etag');
        }
        if (!res.ok) throw await readTaskError(res);
        const raw = (await res.json()) as JsonValue;
        return { status: res.status, notModified: false, raw, etag, serverSeq: parseServerSeq(res, etag) };
      } finally {
        finished = true;
        if (created && store.inFlight.get(flightKey) === created) store.inFlight.delete(flightKey);
      }
    };
    const promise = run();
    promise.catch(() => undefined);
    created = {
      key: flightKey, partitionKey: scope.partitionKey, url, viewer: scope.viewer,
      hasExplicitPrincipal: scope.hasExplicitPrincipal, startedMutGen, ac, promise, refs: 0, fgRefs: 0,
    };
    if (!finished) store.inFlight.set(flightKey, created);
    entry = created;
  }

  const active = entry;
  active.refs += 1;
  if (!isPrefetch) active.fgRefs += 1;
  return new Promise<TasksJsonGetResult>((resolve, reject) => {
    let settled = false;
    const onAbort = (): void => {
      if (settled) return;
      settled = true;
      active.refs = Math.max(0, active.refs - 1);
      if (!isPrefetch) active.fgRefs = Math.max(0, active.fgRefs - 1);
      if (active.refs === 0) {
        if (store.inFlight.get(active.key) === active) store.inFlight.delete(active.key);
        active.ac.abort();
      }
      reject(makeAbortError());
    };
    callerSig?.addEventListener('abort', onAbort, { once: true });
    const settle = (fn: () => void): void => {
      if (settled) return;
      settled = true;
      active.refs = Math.max(0, active.refs - 1);
      callerSig?.removeEventListener('abort', onAbort);
      fn();
    };
    active.promise.then(
      (v) => settle(() => resolve(isPrefetch && active.fgRefs > 0 ? { ...v, hadForeground: true } : v)),
      (e: unknown) => settle(() => reject(e)),
    );
  });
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
  if (res.status === 401) {
    clearTasksMemoryCache(client, 'auth');
  }
  if (res.status === 202 || !res.ok) {
    throw await readTaskError(res);
  }
  const parsed: unknown = await res.json();
  return isObj(parsed) ? parsed : {};
}

export interface RequestTaskDetailOptions {
  readonly scope?: TasksCacheScope;
  readonly cache?: TasksOfflineCacheLike | null;
  readonly etag?: string | null;
  readonly cachedRaw?: JsonValue;
  readonly cachedParsed?: TaskDetailPayload;
  readonly bypassInFlight?: boolean;
  readonly bypassEtag?: boolean;
  readonly priority?: RequestPriority;
  readonly prefetch?: boolean;
}

/** Fetches a single task detail payload via single-flight GET (returning parsed, raw JSON, and ETag metadata). */
export async function requestTaskDetail(
  client: Pick<ImpClient, 'fetch'>,
  taskId: string,
  storeId?: string,
  signal?: AbortSignal,
  opts?: RequestTaskDetailOptions,
): Promise<{
  readonly parsed: TaskDetailPayload;
  readonly raw: JsonValue;
  readonly etag: string | null;
  readonly notModified: boolean;
  readonly serverSeq: number | null;
  readonly hadForeground?: boolean;
}> {
  const url = taskDetailUrl(taskId, storeId);
  const scope = opts?.scope ?? resolveTasksCacheScope({
    client,
    ...(opts?.cache !== undefined ? { cache: opts.cache } : {}),
    ...(storeId !== undefined ? { storeId } : {}),
  });
  const res = await singleFlightTasksGet(client, url, { ...opts, scope, ...(signal ? { signal } : {}) });
  const parsed = res.notModified && opts?.cachedParsed && opts.cachedRaw !== undefined && res.raw === opts.cachedRaw
    ? opts.cachedParsed
    : parseTaskDetailResponse(res.raw);
  if (!parsed) throw new Error('Invalid task detail payload');
  return {
    parsed, raw: res.raw, etag: res.etag, notModified: res.notModified, serverSeq: res.serverSeq,
    ...(res.hadForeground ? { hadForeground: true } : {}),
  };
}

export type TasksPrefetchDwellSource = 'pointer' | 'focus';

export interface TasksNetworkConnectionLike {
  readonly saveData?: boolean;
  readonly effectiveType?: string;
  readonly type?: string;
  readonly metered?: boolean;
  readonly expensive?: boolean;
  readonly isExpensive?: boolean;
  readonly isConstrained?: boolean;
  addEventListener?(type: string, fn: () => void, opts?: { readonly signal?: AbortSignal }): void;
  removeEventListener?(type: string, fn: () => void): void;
}

export interface TasksNavigatorLike {
  readonly onLine?: boolean;
  readonly connection?: TasksNetworkConnectionLike | null;
}

export interface TasksPaneElementLike {
  readonly isConnected?: boolean;
  readonly hidden?: boolean | string;
  readonly parentElement?: TasksPaneElementLike | null;
  hasAttribute?(name: string): boolean;
  getAttribute?(name: string): string | null;
}

export interface TasksPrefetchGateInput {
  readonly client?: TasksFetchClient | null | undefined;
  readonly doc?: {
    readonly hidden?: boolean;
    readonly visibilityState?: string;
    readonly defaultView?: { readonly navigator?: TasksNavigatorLike } | null;
  } | null | undefined;
  readonly el?: TasksPaneElementLike | null | undefined;
  readonly nav?: TasksNavigatorLike | null | undefined;
  readonly connection?: TasksNetworkConnectionLike | null | undefined;
  readonly sync?: Pick<TasksSyncSnapshot, 'phase' | 'authRequired'> | null | undefined;
  readonly hidden?: boolean | undefined;
  readonly online?: boolean | undefined;
  readonly authBlocked?: boolean | undefined;
  readonly disabled?: boolean | undefined;
  readonly paused?: boolean | undefined;
}

function paneHidden(el: TasksPaneElementLike): boolean {
  if (el.isConnected === false) return true;
  for (let c: TasksPaneElementLike | null | undefined = el; c; c = c.parentElement) {
    if (c.hidden || c.hasAttribute?.('hidden') || c.getAttribute?.(PANE_ATTRS[1]!) === 'true' || c.getAttribute?.(PANE_ATTRS[2]!) === 'true') return true;
  }
  return false;
}

const docHidden = (d: { readonly hidden?: boolean; readonly visibilityState?: string } | null | undefined): boolean =>
  Boolean(d && (d.hidden === true || d.visibilityState === 'hidden'));

/** Returns `true` strictly when online, live-synced, visible, unconstrained (no `saveData` / `<= 3g`), and authed. */
export function canTasksPrefetch(i: TasksPrefetchGateInput = {}): boolean {
  if (i.disabled || i.paused || i.authBlocked || i.online === false) return false;
  if (i.client && getClientStore(i.client, false)?.authBlocked) return false;
  const d = 'doc' in i ? i.doc : (typeof document !== 'undefined' ? document : null);
  const n = ('nav' in i ? i.nav : (d?.defaultView?.navigator ?? globalThis.navigator)) as TasksNavigatorLike | null | undefined;
  const s = i.sync, c = 'connection' in i ? i.connection : n?.connection;
  if (n?.onLine === false || (i.hidden ?? docHidden(d)) || (i.el && paneHidden(i.el))) return false;
  if (s && (isTasksSyncAuthRequired(s) || s.phase !== 'live')) return false;
  return !c || !(
    c.saveData === true || c.type === 'none'
    || (typeof c.effectiveType === 'string' && /^(?:slow-2g|2g|3g)$/i.test(c.effectiveType.trim()))
    || c.metered === true || c.expensive === true || c.isExpensive === true || c.isConstrained === true
  );
}

export interface TasksDetailPrefetcherOptions {
  readonly client: TasksFetchClient;
  readonly signal: AbortSignal;
  readonly hostSignal?: AbortSignal;
  readonly doc?: Document | null;
  readonly el?: HTMLElement | null;
  readonly sync?: ReadonlySignal<TasksSyncSnapshot> | undefined;
  readonly getCache?: () => TasksOfflineCacheLike | null;
  readonly getScope?: (cache: TasksOfflineCacheLike | null, storeId?: string) => TasksCacheScope;
  readonly getActiveTaskId?: () => string;
  readonly getRowMeta?: (taskId: string) => { readonly version: number; readonly patchedAtGen?: number } | null;
  readonly canFetchTask?: (taskId: string) => boolean;
  readonly isBusy?: () => boolean;
  readonly isPrimaryLoading?: () => boolean;
  readonly isDisabled?: () => boolean;
  readonly getNavigator?: () => TasksNavigatorLike | null | undefined;
  readonly maxConcurrency?: number;
  readonly dwellMs?: number;
  readonly freshMs?: number;
  readonly navYieldMs?: number;
  readonly idleFallbackMs?: number;
  readonly idleTimeoutMs?: number;
  readonly now?: () => number;
}

export interface TasksDetailPrefetcher {
  readonly activeCount: number;
  readonly queuedCount: number;
  readonly pendingDwellCount: number;
  canPrefetch(): boolean;
  syncScope(): boolean;
  dwell(taskId: string, source?: TasksPrefetchDwellSource): void;
  cancelDwell(source?: TasksPrefetchDwellSource, taskId?: string): void;
  prefetchNow(taskId: string): boolean;
  scheduleIdle(taskIds: readonly string[]): void;
  deferIdle(ms?: number): void;
  yieldToNavigation(opts?: { readonly keepKey?: string; readonly ms?: number }): void;
  resume(): void;
  cancelAll(clearCooldown?: boolean): void;
  dispose(): void;
}

type IdleWin = {
  readonly requestIdleCallback?: (cb: (d: IdleDeadlineLike) => void, o?: { readonly timeout: number }) => number;
  readonly cancelIdleCallback?: (id: number) => void;
  readonly requestAnimationFrame?: (cb: (ts: number) => void) => number;
  readonly cancelAnimationFrame?: (id: number) => void;
  readonly MutationObserver?: typeof MutationObserver;
  readonly navigator?: TasksNavigatorLike;
};

interface ActivePf { readonly ac: AbortController; idle: boolean; done: boolean; }

/** Creates a tenant-fenced, network-gated, bounded 2-way intent & P2 idle task-detail prefetcher. */
export function createTasksDetailPrefetcher(o: TasksDetailPrefetcherOptions): TasksDetailPrefetcher {
  const { client, el = null, sync } = o, st = getClientStore(client, true);
  const ac = new AbortController(), sig = ac.signal;
  const doc = o.doc !== undefined ? o.doc : (typeof document !== 'undefined' ? document : null);
  const win = doc?.defaultView ?? null, w = win as unknown as IdleWin | null, iw = (w ?? globalThis) as unknown as IdleWin;
  const now = o.now ?? Date.now;
  const maxC = Math.max(1, Math.min(TASKS_PREFETCH_MAX_CONCURRENCY, Math.trunc(o.maxConcurrency ?? TASKS_PREFETCH_MAX_CONCURRENCY)));
  const dwellMs = nn(o.dwellMs, TASKS_PREFETCH_DWELL_MS), freshMs = nn(o.freshMs, TASKS_PREFETCH_FRESH_MS);
  const yieldMs = nn(o.navYieldMs, TASKS_PREFETCH_NAV_YIELD_MS), idleFb = nn(o.idleFallbackMs, 250);
  const idleTo = Math.max(idleFb, nn(o.idleTimeoutMs, 1_500));

  const dw = new Map<TasksPrefetchDwellSource, { k: string; t: ReturnType<typeof setTimeout> }>();
  const act = new Map<string, ActivePf>(), cd = new Map<string, number>();
  let cdGen = st.mutationGen, iq: string[] = [], lq: string[] = [], p2: Queue | null = null;
  let rafId: number | null = null, dt: ReturnType<typeof setTimeout> | null = null, yt: ReturnType<typeof setTimeout> | null = null;
  let yUntil = 0, ep = 0, dead = false, wasAuth = false;
  let scKey: string | null = null, curC: TasksOfflineCacheLike | null = null;
  let conn: TasksNetworkConnectionLike | null = null, mo: MutationObserver | null = null, offSync: (() => void) | null = null;

  const setT = (fn: () => void, ms: number) => { const t = setTimeout(fn, ms); unref(t); return t; };
  const clrT = (t: ReturnType<typeof setTimeout> | null): null => { if (t !== null) clearTimeout(t); return null; };
  const cacheOf = () => (o.getCache ? o.getCache() : getTasksOfflineCache());
  const readEnv = () => untrack(() => {
    const cache = cacheOf(), storeId = sync?.peek().storeId;
    const scope = o.getScope ? o.getScope(cache, storeId) : resolveTasksCacheScope({ client, cache, ...(storeId !== undefined ? { storeId } : {}) });
    return { cache, storeId, scope };
  });
  const navOf = () => (o.getNavigator ? o.getNavigator() : (w?.navigator ?? (globalThis.navigator as TasksNavigatorLike | undefined))) ?? null;
  const onGate = () => { if (!allowed()) cancelAll(); };
  const bindConn = (n: TasksNetworkConnectionLike | null) => {
    if (dead || n === conn) return;
    conn?.removeEventListener?.('change', onGate);
    (conn = n)?.addEventListener?.('change', onGate, { signal: sig });
  };
  const allowed = (): boolean => {
    if (dead || sig.aborted || o.hostSignal?.aborted) return false;
    const nav = navOf(), c = nav?.connection ?? null;
    bindConn(c);
    return canTasksPrefetch({ client, doc, el, nav, connection: c, sync: sync?.peek(), disabled: o.isDisabled?.() === true });
  };
  const cancelDwell = (src?: TasksPrefetchDwellSource, id?: string): void => {
    for (const [s, d] of [...dw]) {
      if ((!src || s === src) && (!id || d.k === id)) { clearTimeout(d.t); dw.delete(s); }
    }
    if (id && iq.includes(id) && ![...dw.values()].some((d) => d.k === id)) iq = iq.filter((k) => k !== id);
  };
  const stopIdle = () => {
    dt = clrT(dt);
    if (rafId !== null) { w?.cancelAnimationFrame?.(rafId); rafId = null; }
    if (p2) { const q = p2; p2 = null; q.dispose(); }
  };
  const drop = (k: string, e: ActivePf, abort: boolean) => {
    if (e.done) return;
    e.done = true;
    if (act.get(k) === e) act.delete(k);
    if (abort) e.ac.abort();
  };
  const cancelAll = (clrCd = false): void => {
    ep++; cancelDwell(); stopIdle(); yt = clrT(yt); yUntil = 0; iq = []; lq = [];
    if (clrCd) { cd.clear(); cdGen = st.mutationGen; }
    for (const [k, e] of [...act]) drop(k, e, true);
  };
  const syncScope = (): boolean => {
    if (dead) return false;
    const { cache, scope } = readEnv(), pk = scKey, pc = curC, wiped = syncTasksCacheScope(client, scope);
    const chg = wiped || (pk !== null && pk !== scope.key) || (pc !== null && pc !== cache);
    scKey = scope.key; curC = cache;
    if (chg && !wiped) cancelAll(true);
    return chg;
  };
  const guard = (chk = true): boolean => {
    if (dead || (chk && syncScope())) return false;
    if (!allowed()) { cancelAll(); return false; }
    return true;
  };
  const skip = (id: string, env = readEnv()): boolean => {
    if (!id || id === o.getActiveTaskId?.() || act.has(id)) return true;
    if (cdGen !== st.mutationGen) { cd.clear(); cdGen = st.mutationGen; }
    const exp = cd.get(id);
    if (exp !== undefined) { if (now() < exp) return true; cd.delete(id); }
    if ((o.canFetchTask && !o.canFetchTask(id)) || hasInFlightTaskDetail(client, env.scope, id, env.storeId)) return true;
    return isLruFresh(st, env.scope, id, env.cache, undefined, now(), freshMs, o.getRowMeta?.(id));
  };
  const armYield = () => {
    const rem = yUntil - now();
    if (dead || yt !== null || rem <= 0 || (!iq.length && !lq.length)) return;
    yt = setT(() => { yt = null; if (guard(false)) { pump(false, false); armIdle(); } }, rem);
  };
  const idleArmed = () => Boolean(p2 || rafId !== null || dt !== null);
  const runP2 = () => {
    if (!lq.length || p2 || act.size >= maxC || !guard(false)) return;
    if (now() < yUntil || o.isBusy?.()) { armIdle(); return; }
    const q = createQueue({
      idleFallbackMs: idleFb, idleTimeoutMs: idleTo, onError: () => {},
      host: {
        now, setTimeout: (cb, ms) => setT(cb, ms) as unknown as number, clearTimeout: (id) => clearTimeout(id),
        requestIdleCallback: iw.requestIdleCallback?.bind(iw), cancelIdleCallback: iw.cancelIdleCallback?.bind(iw),
        isHidden: () => docHidden(doc) || Boolean(el && paneHidden(el)), onVisibilityChange: () => () => {},
      },
    });
    (p2 = q).schedule('P2', () => {
      if (p2 === q) { p2 = null; q.dispose(); }
      if (!guard()) return;
      if (now() < yUntil || o.isBusy?.()) armIdle(); else pump(true, false);
    }, { key: 'pf', droppable: true, signal: sig });
  };
  const armIdle = () => {
    if (!lq.length || idleArmed() || act.size >= maxC || !guard(false)) return;
    if (now() < yUntil) { armYield(); return; }
    if (o.isBusy?.()) { dt = setT(() => { dt = null; armIdle(); }, yieldMs || 50); return; }
    if (typeof w?.requestAnimationFrame === 'function') rafId = w.requestAnimationFrame(() => { rafId = null; runP2(); });
    else runP2();
  };
  const fetchOne = async (id: string, env: ReturnType<typeof readEnv>, cs: AbortSignal, myEp: number): Promise<boolean> => {
    const { cache, storeId, scope } = env, sEp = st.epoch, sMg = st.mutationGen, sSeq: number | undefined = undefined;
    const ck = tasksDetailCacheKey(id, scope.storeId), lru = st.detailLru.get(id);
    let hint: { etag: string; cachedRaw: JsonValue; cachedParsed?: TaskDetailPayload } | null = null, inOc = false;
    if (lru && lru.scopeKey === scope.key) {
      if (!lru.stale && lru.etag && lru.raw !== undefined) {
        hint = { etag: lru.etag, cachedRaw: lru.raw, cachedParsed: lru.detail };
        inOc = Boolean(cache && lru.persistedInOc === cache);
      }
    } else {
      const oc = peekOfflineCacheRaw(cache, ck, scope);
      const u = oc && oc.stale !== true ? unwrapTasksCachedPayload(oc.payload, scope, false) : null;
      if (u?.etag) { hint = { etag: u.etag, cachedRaw: u.raw }; inOc = true; }
    }
    const r = await requestTaskDetail(client, id, storeId, cs, { scope, cache, prefetch: true, priority: 'low', ...hint });
    if (cs.aborted || ep !== myEp || st.epoch !== sEp || st.mutationGen !== sMg || !allowed()) return true;
    const aft = readEnv();
    if (aft.scope.key !== scope.key || aft.cache !== cache) return true;
    const m = o.getRowMeta?.(id);
    if (r.parsed.task.id !== id || (m && isNewer(m.version, m.patchedAtGen ?? 0, r.parsed.task.version, sMg))) return false;
    const asOfSeq = r.serverSeq ?? sSeq ?? null;
    const wg = putTaskDetailLru(client, scope, r.parsed, {
      raw: r.raw, etag: r.etag, patchedAtGen: sMg, expectedEpoch: sEp,
      fetchedAtMs: now(), asOfSeq, syncSeq: sSeq ?? null, fetchedMutGen: sMg, prefetched: !r.hadForeground,
    });
    if (wg === null || !cache || r.hadForeground) return true;
    const mark = () => markTaskDetailPersisted(client, scope, id, wg, cache, ck, sEp);
    if (r.notModified && inOc) mark();
    else void putTasksPage(client, cache, scope, {
      key: ck, scopeKey: 'tasks:detail', kind: 'tasks', raw: r.raw, etag: r.etag,
      expectedEpoch: sEp, mirror: false, ...(asOfSeq !== null ? { asOfSeq } : {}),
    }).then((ok) => { if (ok && ep === myEp) mark(); });
    return true;
  };
  const launch = (id: string, idle: boolean, env: ReturnType<typeof readEnv>) => {
    if (skip(id, env)) return;
    const e: ActivePf = { ac: new AbortController(), idle, done: false };
    const sEp = st.epoch, myEp = ep, sk = env.scope.key;
    act.set(id, e);
    const fail = () => {
      if (freshMs > 0 && !e.ac.signal.aborted && ep === myEp && st.epoch === sEp && scKey === sk) lruSet(cd, id, now() + freshMs, 64);
    };
    fetchOne(id, env, e.ac.signal, myEp).then(
      (ok) => { if (!ok) fail(); },
      (err: unknown) => { if (!(err instanceof TaskApiError && err.aborted)) fail(); },
    ).finally(() => {
      if (e.done) return;
      drop(id, e, false);
      if (!dead) { if (iq.length) pump(false, false); else if (lq.length) armIdle(); }
    });
  };
  const pump = (idle: boolean, force: boolean) => {
    if (!guard()) return;
    if (now() < yUntil) { armYield(); return; }
    const env = readEnv();
    if (force || !o.isPrimaryLoading?.()) {
      while (act.size < maxC && iq.length) {
        launch(iq.shift()!, false, env);
        if (force && o.isPrimaryLoading?.()) break;
      }
    }
    if (idle && !o.isBusy?.()) while (act.size < maxC && lq.length) launch(lq.shift()!, true, env);
    if (act.size < maxC && lq.length) armIdle();
  };
  const push = (id: string, front: boolean): boolean => {
    const ex = act.get(id);
    if (ex) { if (front) ex.idle = false; return false; }
    if (skip(id)) return false;
    iq = iq.filter((k) => k !== id); lq = lq.filter((k) => k !== id);
    if (front) iq.unshift(id); else iq.push(id);
    if (iq.length > 8) { if (front) iq.pop(); else iq.shift(); }
    if (front && act.size >= maxC) {
      let v: [string, ActivePf] | undefined;
      for (const p of act) if (p[1].idle) v = p;
      v ??= act.entries().next().value;
      if (v) drop(v[0], v[1], true);
    }
    pump(false, front);
    return true;
  };
  const deferIdle = (ms = yieldMs): void => {
    if (dead || (!lq.length && !idleArmed())) return;
    stopIdle();
    if (lq.length && allowed()) dt = setT(() => { dt = null; armIdle(); }, nn(ms, yieldMs));
  };
  const onWipe: TasksWipeListener = () => { scKey = st.activeScope?.key ?? null; curC = null; cancelAll(true); };
  const dispose = (): void => {
    if (dead) return;
    dead = true;
    st.pfWipe.delete(onWipe);
    offSync?.(); mo?.disconnect();
    conn?.removeEventListener?.('change', onGate);
    offSync = mo = conn = null;
    cancelAll(true);
    o.signal.removeEventListener('abort', dispose);
    o.hostSignal?.removeEventListener('abort', dispose);
    ac.abort();
    maybeReleasePurgeSubscription(st);
  };

  if (o.signal.aborted || o.hostSignal?.aborted) { dead = true; ac.abort(); }
  else {
    const init = readEnv();
    syncTasksCacheScope(client, init.scope);
    scKey = init.scope.key; curC = init.cache;
    st.pfWipe.add(onWipe);
    ensurePurgeSubscription(st);
    o.signal.addEventListener('abort', dispose, { once: true });
    o.hostSignal?.addEventListener('abort', dispose, { once: true });
    doc?.addEventListener?.('visibilitychange', onGate, { signal: sig });
    win?.addEventListener?.('offline', () => cancelAll(), { signal: sig });
    win?.addEventListener?.('pagehide', () => cancelAll(), { signal: sig });
    bindConn(navOf()?.connection ?? null);
    if (el && typeof iw.MutationObserver === 'function') {
      try {
        mo = new iw.MutationObserver(onGate);
        for (let c: HTMLElement | null = el; c; c = c.parentElement) {
          mo.observe(c, { attributes: true, attributeFilter: PANE_ATTRS });
          if (c === doc?.body) break;
        }
      } catch { mo = null; }
    }
    if (sync) {
      offSync = effect(() => {
        const s = sync.value, auth = isTasksSyncAuthRequired(s), ph = s.phase;
        untrack(() => {
          if (auth) {
            wasAuth = true;
            if (!st.wipeListeners.size && !st.authBlocked) clearTasksMemoryCache(client, 'auth', cacheOf());
            else { st.authBlocked = true; cancelAll(true); }
            return;
          }
          if (wasAuth && ph === 'live') { wasAuth = false; st.authBlocked = false; }
          syncScope();
          if (ph !== 'live') cancelAll();
        });
      });
    }
  }

  return {
    get activeCount() { return act.size; },
    get queuedCount() { return iq.length + lq.length; },
    get pendingDwellCount() { return dw.size; },
    canPrefetch: allowed,
    syncScope,
    dwell(raw, src = 'pointer') {
      const id = raw.trim();
      if (dead || !id) { cancelDwell(src); return; }
      syncScope();
      if (!guard(false)) return;
      if (skip(id)) { cancelDwell(src); return; }
      const cur = dw.get(src);
      if (cur?.k === id) return;
      if (cur) clearTimeout(cur.t);
      const t = setT(() => {
        if (dw.get(src)?.t === t) dw.delete(src);
        if (guard()) push(id, false);
      }, dwellMs);
      dw.set(src, { k: id, t });
    },
    cancelDwell,
    prefetchNow(raw) {
      const id = raw.trim();
      if (dead || !id) return false;
      syncScope();
      cancelDwell(undefined, id);
      if (!guard(false)) return false;
      yt = clrT(yt); yUntil = 0;
      const ok = push(id, true);
      if (lq.length || p2 || rafId !== null) deferIdle();
      return ok;
    },
    scheduleIdle(ids) {
      if (dead) return;
      syncScope();
      if (!guard(false)) return;
      const env = readEnv(), aid = o.getActiveTaskId?.() ?? '', seen = new Set<string>(), next: string[] = [];
      for (const raw of ids) {
        if (seen.size >= TASKS_PREFETCH_IDLE_TOP_N) break;
        const id = raw.trim();
        if (!id || id === aid || seen.has(id) || (o.canFetchTask && !o.canFetchTask(id))) continue;
        seen.add(id);
        if (!iq.includes(id) && !skip(id, env)) next.push(id);
      }
      if (next.length === lq.length && next.every((id, i) => id === lq[i]) && (!next.length || idleArmed() || yt !== null || act.size >= maxC)) return;
      stopIdle();
      lq = next;
      if (lq.length) armIdle();
    },
    deferIdle,
    yieldToNavigation(yo) {
      if (dead) return;
      const keep = yo?.keepKey?.trim() || '';
      cancelDwell(); stopIdle(); yt = clrT(yt); iq = [];
      if (keep) lq = lq.filter((k) => k !== keep);
      for (const [k, e] of [...act]) if (k === keep) e.idle = false; else drop(k, e, true);
      const ms = nn(yo?.ms, yieldMs);
      yUntil = ms > 0 ? now() + ms : 0;
      if (yUntil) armYield();
    },
    resume() {
      if (!guard(false)) return;
      if (iq.length) pump(false, false);
      if (lq.length) armIdle();
    },
    cancelAll,
    dispose,
  };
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
  for (const k of ['summary', 'description', 'status', 'owner', 'channel'] as const) {
    if (input[k]) body[k] = input[k];
  }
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
  const sourceView = parseOptionalSourceView(input.source_view);
  const hasReply = typeof input.reply === 'string' && input.reply.trim().length > 0;
  if (sourceView !== undefined && (link || !hasReply)) {
    throw new Error('source_view requires a non-empty reply');
  }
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
  for (const k of ['title', 'summary', 'description', 'status', 'priority', 'parked_reason', 'comment', 'reply'] as const) {
    if (input[k] !== undefined) body[k] = input[k];
  }
  if (sourceView !== undefined) body['source_view'] = sourceView;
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
  const hasReply = typeof input.reply === 'string' && input.reply.trim().length > 0;
  const coalesceKey = link || hasReply || opts?.allowCoalesce === false ? undefined : `task:upd:${taskId}`;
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
    mergePolicy: hasReply && input.expected_version === undefined ? 'additive' : 'cas',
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

async function tryLive(
  client: TasksFetchClient,
  outbox: TasksOutboxState | null | undefined,
  depOpts: Parameters<typeof resolveTaskOutboxDeps>[1],
  method: 'POST' | 'PATCH',
  path: string,
  body: Record<string, unknown>,
  storeId?: string,
  signal?: AbortSignal,
): Promise<{ data?: Record<string, unknown>; tried: boolean }> {
  if (outbox && (outbox.sync.peek().phase !== 'live' || resolveTaskOutboxDeps(peekTasksOutbox(outbox), depOpts).length > 0)) {
    return { tried: false };
  }
  try {
    return { data: await requestTaskJson(client, method, path, body, storeId, signal), tried: true };
  } catch (err) {
    if (!outbox || !shouldQueueAfterError(err, signal)) throw err;
    return { tried: true };
  }
}

export async function submitTaskCreate(opts: {
  readonly client: Pick<ImpClient, 'fetch'>;
  readonly outbox?: TasksOutboxState | null;
  readonly input: TaskCreateInput;
  readonly storeId?: string;
  readonly signal?: AbortSignal;
}): Promise<TaskMutationResult> {
  const { client, outbox, input, storeId, signal } = opts, now = Date.now();
  const taskId = input.id?.trim() || mintTaskId(now), clientOpId = input.client_op_id?.trim() || mintClientOpId(now);
  const body = buildCreateBody(input, taskId);
  const refIds = [asStr(body['parent_id']), ...asStrList(body['depends_on']), asStr(body['origin_message_id']), ...asStrList(body['origins'])];
  const live = await tryLive(client, outbox, { clientOpId, refIds }, 'POST', TASKS_LIST_PATH, { ...body, client_op_id: clientOpId }, storeId, signal);
  if (live.data) {
    const created = isObj(live.data['task']) ? asStr(live.data['task']['id']) : '';
    return { queued: false, clientOpId, taskId: created || taskId, data: live.data };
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
  const { client, outbox, taskId, input, storeId, signal } = opts, link = isLinkUpdate(input);
  const clientOpId = input.client_op_id?.trim() || mintClientOpId(), body = buildUpdateBody(input, link);
  const refIds = link ? [asStr(body['parent_id']), ...asStrList(body['add_depends_on'])] : [];
  const live = await tryLive(client, outbox, { clientOpId, targetTaskId: taskId, refIds }, link ? 'POST' : 'PATCH', taskPath(taskId, link ? '/link' : ''), { ...body, client_op_id: clientOpId }, storeId, signal);
  if (live.data) return { queued: false, clientOpId, taskId, data: live.data };
  const entry = await enqueueTaskUpdate(outbox!, taskId, { ...input, client_op_id: clientOpId }, { allowCoalesce: !live.tried });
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
  const live = await tryLive(client, outbox, { clientOpId, targetTaskId: taskId }, 'POST', taskPath(taskId, '/decide'), body, storeId, signal);
  if (live.data) return { queued: false, clientOpId, taskId, data: live.data };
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
  const live = await tryLive(client, outbox, { clientOpId, targetProposalId: proposalId, refIds: input.member_ids ?? [] }, 'POST', propPath(proposalId), body, storeId, signal);
  if (live.data) return { queued: false, clientOpId, data: live.data };
  const entry = await enqueueTaskProposalResolve(outbox!, proposalId, { ...input, client_op_id: clientOpId }, { allowCoalesce: !live.tried });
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
        : 0;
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
  const bind = (
    kind: string,
    fn: (p: { id: string; body: JsonObject }, e: OutboxEntry) => readonly ['POST' | 'PATCH', string, string?],
  ) => reg(kind, async (e, ctx) => {
    const p = readBody(e);
    if (!p) return { ok: false, kind: 'validation', message: `Invalid ${kind} payload.` };
    const [m, path, cid] = fn(p, e);
    return run(e, ctx, m, path, p.body, cid);
  }, opts.signal);
  const offs = [
    bind(ACTION_TASK_CREATE, () => ['POST', TASKS_LIST_PATH]),
    bind(ACTION_TASK_UPDATE, (p, e) => {
      const link = e.action?.payload['mode'] === 'link';
      return [link ? 'POST' : 'PATCH', taskPath(p.id, link ? '/link' : ''), p.id];
    }),
    bind(ACTION_TASK_DECIDE, (p) => ['POST', taskPath(p.id, '/decide'), p.id]),
    bind(ACTION_TASK_PROPOSAL_RESOLVE, (p) => ['POST', propPath(p.id)]),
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
    return { ...cur, status: resume, decision: null, attention: null, attention_reason: null, updated_at: updatedAt };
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
  const clearAuto = clearBlocker || explicitPark || status === 'blocked' || isTerminalStatus(status);
  return {
    ...base,
    ...(!clearsCircuit && prevCircuitOpen === true ? { circuit_open: true } : {}),
    ...(!clearsPark && prevParkedStage !== undefined ? { parked_stage: prevParkedStage } : {}),
    ...(nextParkedReason !== undefined ? { parked_reason: nextParkedReason } : {}),
    ...(clearBlocker ? { blocker: null, attention: null } : {}),
    ...(clearAuto ? { auto_handling: null } : {}),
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
      ...(base ?? {}),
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
