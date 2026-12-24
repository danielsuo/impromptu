// `tasks.detail` widget + shared HTTP/reactive task mutation runtime (`specs/tasks.md`).
// Zero cross-plugin imports; uses `@imp/core/*`, `@imp/components/*`, and `./tasks_model.js`.

import { type ImpClient, getDefaultImpClient } from '@imp/core/host/client';
import { hasOpenOverlay } from '@imp/core/focus';
import { isSafeUrl } from '@imp/core/format';
import { type ReadonlySignal, effect, signal } from '@imp/core/reactive';
import type {
  EdgeRecord,
  InboundSyncEvent,
  JsonValue,
  MutateInput,
  NodeQuerySpec,
  OutboxActionExecutor,
  OutboxEntry,
  PendingStatus,
  QueryResult,
  SyncStatus,
} from '@imp/core/state';
import type { WidgetContext, WidgetManifest } from '@imp/core/widgets';
import { type BadgeTone, type ImpBadge, defineBadge } from '@imp/components/badge';
import { type ImpButton, defineButton } from '@imp/components/button';
import '@imp/components/drawer';
import type { ImpDrawer } from '@imp/components/drawer';
import { defineIcon } from '@imp/components/icon';
import { type ImpMarkdown, appendMarkdownInline, defineMarkdown } from '@imp/components/markdown';
import { shouldSuppressAutoFocus } from '@imp/components/omnibox_helpers';
import { type ImpSelect, type SelectOption, defineSelect } from '@imp/components/select';
import { type ImpSkeleton, defineSkeleton } from '@imp/components/skeleton';
import { defineStateCard } from '@imp/components/state_card';
import { type ImpToast, type ToastTone, createWorkingToasts } from '@imp/components/toast';

import {
  DEFAULT_TASK_DEFER_MS,
  TASKS_LIST_PATH,
  TASKS_PROPOSAL_RESOLVE_PREFIX,
  WORKBENCH_TASK_TARGET_EVENT,
  type ResolvedTaskPrincipals,
  type TaskBlockerCategory,
  type TaskDecisionCard,
  type TaskDetailPayload,
  type TaskMentionSpan,
  type TaskPrereqEntry,
  type TaskPrincipalOverlay,
  type TaskProfileContext,
  type TaskProfileTarget,
  type TaskRow,
  type TaskStallDiagnosis,
  type TaskStatus,
  type TaskWaitingEntry,
  canonicalWaitTarget,
  collectTaskProfileContext,
  escapeTaskApprovalText,
  formatBlockedByTasks,
  formatTaskCompactDuration,
  formatUnblocksTasks,
  formatTaskMarkdownList,
  hasTaskBlockMarkdown,
  isContainerTask,
  isTerminalStatus,
  isWaitingOnYouTask,
  normalizeHumanHandle,
  normalizeTaskInlineMarkdown,
  normalizeTaskMarkdown,
  doneTaskResolutionKind,
  normalizeTaskRefId,
  normalizeTaskResolutionBadge,
  normalizeTaskStatus,
  taskResolutionLabel,
  parseTaskDetailResponse,
  partitionTaskOrigins,
  resolveTaskAttention,
  resolveTaskBlocker,
  resolveTaskDecisionCard,
  resolveTaskDiscussionThreadId,
  resolveTaskPrincipals,
  resolveTaskProfileTarget,
  resolveTaskStallDiagnosis,
  resolveWaitingEntryKind,
  scopeTaskThreadMessages,
  splitTaskMentionSpans,
  stripAgentPrincipal,
  taskPrincipalKey,
  taskProfileHref,
  taskProfileRoute,
  unresolvedPrereqsOf,
  viewerWaitTargetsOf,
} from './tasks_model.js';
import {
  TASKS_DETAIL_LRU_MAX,
  TASKS_LOADING_DELAY_MS,
  TaskApiError,
  type TaskMutationResult,
  type TaskUpdateInput,
  type TasksCacheScope,
  type TasksCacheScopeInput,
  type TasksOfflineCacheLike,
  type TasksOutboxState,
  acquireTasksCacheLease,
  applyTaskDetailOutboxOverlay,
  buildTaskRetryUpdate,
  buildTaskUnblockUpdate,
  clearTasksMemoryCache,
  createOfflineStateCard,
  createTasksSyncTracker,
  deleteTaskDetailCache,
  getTasksCacheEpoch,
  getTasksMutationGen,
  getTasksOfflineCache,
  getTasksPage,
  hasInFlightTaskDetail,
  hasUnackedTaskCreate,
  invalidateTasksClientEtags,
  invalidateTasksDetailFreshness,
  isTaskNetworkError,
  isTasksOutboxState,
  isTasksSyncAuthRequired,
  markTaskDetailPersisted,
  mergeNewerTaskRow,
  outboxStatusBadge,
  peekTasksOutbox,
  putTaskDetailLru,
  putTasksPage,
  requestTaskDetail,
  requestTaskJson,
  resolveInitialTaskDetail,
  resolveTasksCacheScope,
  resolveTasksLoadState,
  submitTaskDecide,
  submitTaskProposalResolve,
  submitTaskUpdate,
  syncTasksCacheScope,
  tasksDetailCacheKey,
} from './tasks_offline.js';
import { ATTENTION_BUCKET_META, dagStatusGlyph } from './tasks_views.js';

export const TASKS_DETAIL_WIDGET = 'tasks.detail' as const;

export const TASKS_DETAIL_MANIFEST: WidgetManifest = Object.freeze({
  schemaVersion: 1,
  kind: TASKS_DETAIL_WIDGET,
  title: 'Task Detail',
  description: 'Inspect and act on a single task, its dependencies, origins, decisions, and timeline.',
  icon: 'check-square',
  mode: 'module',
  slot: 'view:tasks.detail',
  order: 31,
  capabilities: Object.freeze({
    capabilities: Object.freeze(['ui.read', 'ui.navigate', 'state.read', 'state.write'] as const),
    reads: Object.freeze(['tasks:*', 'sync:*']),
    writes: Object.freeze(['tasks:*']),
  }),
});

export interface TasksStoreNodeLike {
  readonly id: string;
  readonly tags?: readonly string[];
  readonly body?: unknown;
  readonly deleted?: boolean;
}

export interface TasksReadableState {
  readonly sync?: ReadonlySignal<SyncStatus>;
  readonly outbox?: ReadonlySignal<readonly OutboxEntry[]>;
  readonly enqueue?: (tx: MutateInput) => Promise<OutboxEntry>;
  readonly registerActionExecutor?: (kind: string, fn: OutboxActionExecutor, signal?: AbortSignal) => () => void;
  readonly node?: (id: string) => ReadonlySignal<TasksStoreNodeLike | undefined>;
  readonly edges?: (nodeId: string, dir?: 'out' | 'in', kind?: string) => ReadonlySignal<readonly EdgeRecord[]>;
  readonly query?: (
    spec: NodeQuerySpec,
    opts: { readonly signal: AbortSignal },
  ) => ReadonlySignal<QueryResult<TasksStoreNodeLike>>;
}

/** Store sync delta or resync event inspected by Tasks views for selective invalidation. */
export type TasksStoreDeltaEvent = Extract<InboundSyncEvent, { readonly kind: 'delta' | 'resync' }>;
/** Subscribes to live Store sync delta/resync events from the host workbench shell. */
export type TasksSubscribeStoreDelta = (
  listener: (ev: TasksStoreDeltaEvent) => void,
  signal?: AbortSignal,
) => () => void;

const TASKS_RELEVANT_NODE_TAGS: ReadonlySet<string> = new Set([
  'task',
  'proposal',
  'goal',
  'workstream',
  'flywheel_triage',
  'flywheel_binding',
  'flywheel_state',
  'merge_train',
  'tool_access_request',
  'inbox',
  'input_request',
  'decision',
  'friction',
]);

const TASKS_RELEVANT_TAG_PREFIXES = [
  'status:',
  'waiting:',
  'attention:',
  'review:',
  'reviewer:',
  'priority:',
  'goal:',
  'task:',
  'flywheel:',
  'triage:',
  'approval:',
  'decision:',
  'blocked',
  'needs_',
] as const;

const TASKS_NOISE_ID_PREFIXES = [
  'agent:',
  'presence:',
  'wm:',
  'read_marker:',
  'trace:',
  'telemetry:',
  'session:',
  'heartbeat:',
  'quota:',
  'usage:',
] as const;

const TASKS_NOISE_TABLES: ReadonlySet<string> = new Set([
  'usage_events',
  'quota_snapshots',
  'quota_profiles',
  'models',
  'agents',
  'plugins',
  'traces',
  'presence',
]);

const TASKS_NOISE_EVENT_PREFIXES = [
  'agent.',
  'quota.',
  'usage.',
  'models.',
  'presence.',
  'trace.',
  'typing.',
  'read.',
  'reaction.',
] as const;

function hasTasksRelevantTag(tags: readonly string[]): boolean {
  for (const tag of tags) {
    if (TASKS_RELEVANT_NODE_TAGS.has(tag)) return true;
    for (const pfx of TASKS_RELEVANT_TAG_PREFIXES) {
      if (tag.startsWith(pfx)) return true;
    }
  }
  return false;
}

function isTasksNoiseNodeId(id: string): boolean {
  for (const pfx of TASKS_NOISE_ID_PREFIXES) {
    if (id.startsWith(pfx)) return true;
  }
  return false;
}

/**
 * Returns `true` when a Store sync delta/resync can affect `/api/tasks/summary` or `/api/tasks`.
 * Filters out high-frequency `agent:*` heartbeat writes, quota/usage table updates, and unrelated
 * chat message nodes while failing open for `patch_node`/`delete_node` on non-noise node IDs.
 */
export function isTasksRelevantDelta(ev: TasksStoreDeltaEvent): boolean {
  if (ev.kind === 'resync') return true;
  for (const op of ev.ops) {
    switch (op.kind) {
      case 'put_node': {
        const id = op.node.id;
        // `agent:*` heartbeat nodes can inherit `waiting:*` / `task:*` tags; they are never
        // tasks/inbox items themselves, so skip noise-prefixed IDs before matching tags.
        if (isTasksNoiseNodeId(id)) break;
        if (hasTasksRelevantTag(op.node.tags)) return true;
        if (
          id.startsWith('state:flywheel') ||
          id.includes('merge_train') ||
          id.includes('promote_train') ||
          id.startsWith('tool_access')
        ) {
          return true;
        }
        break;
      }
      case 'set_tags':
        if (!isTasksNoiseNodeId(op.id)) return true;
        break;
      case 'patch_node':
      case 'delete_node':
        if (!isTasksNoiseNodeId(op.id)) return true;
        break;
      case 'put_edge':
        if (!isTasksNoiseNodeId(op.edge.src) || op.edge.kind === 'working_on' || op.edge.kind === 'claims') {
          return true;
        }
        break;
      case 'delete_edge':
        if (!isTasksNoiseNodeId(op.src) || op.edgeKind === 'working_on' || op.edgeKind === 'claims') {
          return true;
        }
        break;
      case 'table_put':
        if (!TASKS_NOISE_TABLES.has(op.row.table)) return true;
        break;
      case 'table_patch':
      case 'table_delete':
        if (!TASKS_NOISE_TABLES.has(op.table)) return true;
        break;
      case 'emit_event': {
        const k = op.eventKind;
        if (!TASKS_NOISE_EVENT_PREFIXES.some((pfx) => k.startsWith(pfx))) return true;
        break;
      }
      default:
        break;
    }
  }
  return false;
}

function isTaskDetailRelevantDelta(
  ev: TasksStoreDeltaEvent,
  taskId: string,
  threadIds: ReadonlySet<string>,
): boolean {
  if (ev.kind === 'resync' || isTasksRelevantDelta(ev)) return true;
  for (const op of ev.ops) {
    if (op.kind !== 'put_node') continue;
    const { id, tags, body } = op.node;
    if (isTasksNoiseNodeId(id) || !tags.includes('message')) continue;
    if (threadIds.has(id)) return true;
    for (const tag of tags) {
      if (tag.startsWith('thread:') && threadIds.has(tag.slice(7))) return true;
    }
    if (!isPlainRecord(body)) continue;
    for (const key of ['thread_id', 'node_id', 'parent_id', 'task_id'] as const) {
      const val = body[key];
      if (typeof val === 'string' && val && (val === taskId || threadIds.has(val))) {
        return true;
      }
    }
  }
  return false;
}

const DETAIL_TOUCH_DEFER_MAX_MS = 4_000;

export interface TasksUiHost {
  readonly signal?: AbortSignal;
  readonly document?: Document | null;
  readonly client?: Pick<ImpClient, 'fetch'>;
  readonly state?: TasksReadableState;
  readonly subscribeStoreDelta?: TasksSubscribeStoreDelta;
  readonly minRefreshIntervalMs?: number;
  readonly offlineCache?: TasksOfflineCacheLike | null;
  readonly cacheScope?: TasksCacheScopeInput;
  readonly getSetting?: (path: string) => unknown;
  readonly getViewerUserName?: () => string;
  readonly navigate?: (next: Readonly<Record<string, unknown>>, opts?: { readonly replace?: boolean }) => void;
  readonly registerCommand?: (spec: unknown, sig?: AbortSignal) => () => void;
  readonly registerActionExecutor?: (kind: string, fn: OutboxActionExecutor, sig?: AbortSignal) => () => void;
  readonly notifyMutated?: () => void;
  readonly onRefreshSummary?: () => void;
}

export interface TasksDetailHandle {
  readonly refresh: () => Promise<void>;
  readonly dispose: () => void;
}

/** Shared reactive epoch bumped on every UI-driven task mutation so board + detail + badge stay in lockstep. */
export const tasksMutationEpoch = signal(0);

/** Reactive count of mounted non-standalone `tasks.detail` panes (prevents duplicate inline drawers). */
export const mountedDetailCount = signal(0);

export function hasMountedDetailWidget(): boolean {
  return mountedDetailCount.peek() > 0;
}

export function bumpTasksMutationEpoch(host?: TasksUiHost): void {
  invalidateTasksClientEtags(resolveTasksClient(host));
  tasksMutationEpoch.value = tasksMutationEpoch.peek() + 1;
  host?.notifyMutated?.();
  host?.onRefreshSummary?.();
}

export function resolveTasksClient(host?: Pick<TasksUiHost, 'client'>): Pick<ImpClient, 'fetch'> {
  return host?.client ?? getDefaultImpClient();
}

export function mkTaskEl<K extends keyof HTMLElementTagNameMap>(
  doc: Document, tag: K, cls?: string, text?: string, part?: string,
): HTMLElementTagNameMap[K] {
  const e = doc.createElement(tag);
  if (tag === 'button') (e as HTMLButtonElement).type = 'button';
  if (cls) e.className = cls;
  if (part) e.dataset['part'] = part;
  if (text !== undefined) e.textContent = text;
  return e;
}

export function createTasksWidgetEnv(ctx: WidgetContext, host: TasksUiHost | undefined, sig: AbortSignal, doc: Document) {
  const client = resolveTasksClient(host);
  const outboxState = isTasksOutboxState(host?.state) ? host.state : null;
  const syncSig = host?.state?.sync ?? ctx.state.sync;
  const getCache = (): TasksOfflineCacheLike | null => getTasksOfflineCache(host?.offlineCache);
  const getStoreId = (): string | undefined => syncSig?.peek().storeId;
  const isOffline = (): boolean => syncSig?.peek().phase === 'offline';
  const getViewer = (): string | undefined => {
    const h = host?.getViewerUserName?.();
    if (h) return h;
    const s = ctx.params.peek()['selfId'];
    return typeof s === 'string' && s.trim() ? s.trim() : undefined;
  };
  const getScope = (storeId = getStoreId(), cache = getCache()): TasksCacheScope => {
    const viewer = getViewer();
    return resolveTasksCacheScope({
      client, cache,
      ...(storeId !== undefined ? { storeId } : {}),
      ...(viewer ? { viewer } : {}),
      ...(host?.cacheScope ? { scope: host.cacheScope } : {}),
    });
  };
  const updateTask = (taskId: string, input: TaskUpdateInput) => {
    const storeId = getStoreId();
    return submitTaskUpdate({ client, outbox: outboxState, taskId, input, ...(storeId !== undefined ? { storeId } : {}), signal: sig });
  };
  const patchTaskApi = (t: TaskRow, payload: Record<string, unknown>): Promise<unknown> =>
    postTaskJson(client, 'PATCH', `${TASKS_LIST_PATH}/${encodeURIComponent(t.id)}`, { expected_version: t.version, ...payload }, getStoreId(), sig);
  const toasts = createWorkingToasts(doc, sig);
  const warnOffline = (what = 'complete this action', oneWay = false): void => {
    toasts.emit({ title: 'Unavailable offline', description: `Reconnect to ${what}${oneWay ? ' (E_OFFLINE_ONE_WAY)' : ''}.`, tone: 'warn', durationMs: 3000 });
  };
  const readMutErr = (err: unknown, wt: ImpToast | null, isLive: () => boolean): { status: number; msg: string; safe: string } | null => {
    const status = err instanceof TaskApiError ? err.status : 0;
    if (status === 401) { toasts.dismiss(wt); clearTasksMemoryCache(client, 'auth', getCache()); return null; }
    if (!isLive()) { toasts.dismiss(wt); return null; }
    const msg = err instanceof Error && err.message.trim() ? err.message.trim() : String(err);
    return { status, msg, safe: escapeTaskApprovalText(msg) };
  };
  const settleMutErr = (wt: ImpToast | null, status: number, description: string, title?: string, conflictTitle = 'Task changed \u2014 refreshing'): void => {
    toasts.settle(wt, { title: status === 409 ? conflictTitle : (title ?? 'Action failed'), description, tone: status === 409 ? 'warn' : 'danger', durationMs: 5000 });
  };
  return { client, outboxState, syncSig, getCache, getStoreId, isOffline, getViewer, getScope, updateTask, patchTaskApi, toasts, warnOffline, readMutErr, settleMutErr };
}

export function deferOnOpenSelect(
  root: HTMLElement, sig: AbortSignal, isArmed: () => boolean, setArmed: (v: boolean) => void, rerun: () => void,
): boolean {
  const s = root.querySelector<ImpSelect>('imp-select[open]');
  if (!s) return false;
  if (!isArmed()) {
    setArmed(true);
    s.addEventListener('imp-open-change', () => {
      if (!s.open && isArmed() && !sig.aborted) { setArmed(false); queueMicrotask(() => { if (!sig.aborted) rerun(); }); }
    }, { once: true, signal: sig });
  }
  return true;
}

export function ensureTasksComponents(): void {
  defineBadge();
  defineButton();
  defineIcon();
  defineMarkdown();
  defineSelect();
  defineSkeleton();
  defineStateCard();
}

const TASKS_OVERLAY_SELECTORS = [
  'imp-dialog[open]',
  'imp-confirm-gate[open]',
  'imp-popover[open]',
  'imp-menu[open]',
  'imp-select[open]',
  'imp-sheet[open]',
  'imp-drawer[open]:not([pin="docked"])',
  'imp-omnibox[open]',
  'imp-omnibox[data-page-search]',
  'imp-omnibox [data-part="input"][aria-expanded="true"]',
  '.imp-wb-attach-picker[data-state="open"]',
  'dialog[open]',
  '[data-construct-mode="tab"]',
] as const;

export function hasTasksBlockingOverlay(doc: Document, shell: HTMLElement): boolean {
  if (hasOpenOverlay(doc)) return true;
  for (const sel of TASKS_OVERLAY_SELECTORS) {
    if (shell.querySelector(sel) || doc.querySelector?.(sel)) return true;
  }
  return false;
}

export function createTasksSkeletonEl(
  doc: Document,
  variant: 'rect' | 'text',
  opts: { readonly slot?: string; readonly lines?: number } = {},
): HTMLElement {
  const sk = doc.createElement('imp-skeleton') as ImpSkeleton;
  sk.setAttribute('variant', variant);
  sk.setAttribute('delay', '0');
  if (opts.lines !== undefined) sk.setAttribute('lines', String(opts.lines));
  if (opts.slot) sk.dataset['slot'] = opts.slot;
  return sk;
}

export function statusTone(status: TaskStatus): BadgeTone {
  switch (status) {
    case 'needs_decision':
      return 'warn';
    case 'blocked':
      return 'danger';
    case 'in_progress':
    case 'in_review':
      return 'accent';
    case 'approved':
    case 'done':
      return 'ok';
    case 'archived':
    case 'todo':
    default:
      return 'neutral';
  }
}

export function blockerTone(category: TaskBlockerCategory): BadgeTone {
  switch (category) {
    case 'failure':
      return 'danger';
    case 'waiting':
      return 'warn';
    case 'dependency':
      return 'info';
    case 'parked':
      return 'neutral';
    case 'other':
    default:
      return 'danger';
  }
}

export function statusLabel(status: TaskStatus): string {
  switch (status) {
    case 'todo':
      return 'Todo';
    case 'in_progress':
      return 'In progress';
    case 'in_review':
      return 'In review';
    case 'approved':
      return 'Approved';
    case 'needs_decision':
      return 'Needs decision';
    case 'blocked':
      return 'Blocked';
    case 'done':
      return 'Done';
    case 'archived':
      return 'Archived';
  }
}

const TASK_STATUS_OPTIONS: readonly SelectOption[] = Object.freeze(
  (['todo', 'in_progress', 'in_review', 'approved', 'needs_decision', 'blocked', 'done', 'archived'] as const).map(
    (value) => Object.freeze({ value, label: statusLabel(value) }),
  ),
);

export const TASK_PRIORITY_OPTIONS: readonly SelectOption[] = Object.freeze(
  [0, 1, 2, 3, 4].map((p) => Object.freeze({ value: String(p), label: `P${p}` })),
);

export function priorityTone(priority: number): BadgeTone {
  if (priority === 0) return 'danger';
  if (priority === 1) return 'warn';
  if (priority === 2) return 'info';
  return 'neutral';
}

export function formatRelativeAge(tsMs: number, nowMs = Date.now()): string {
  if (!Number.isFinite(tsMs) || tsMs <= 0) return '';
  const diff = Math.max(0, nowMs - tsMs);
  const mins = Math.floor(diff / 60_000);
  if (mins < 1) return 'just now';
  if (mins < 60) return `${mins}m ago`;
  const hrs = Math.floor(mins / 60);
  if (hrs < 48) return `${hrs}h ago`;
  const days = Math.floor(hrs / 24);
  return `${days}d ago`;
}

export function formatWaitingLabel(entry: TaskWaitingEntry, viewerHandle?: string): string {
  if (entry.label) return entry.label;
  const kind = resolveWaitingEntryKind(entry);
  const cleanViewer = normalizeHumanHandle(viewerHandle ?? '');
  if (kind === 'human') {
    const t = normalizeHumanHandle(entry.target);
    if (!cleanViewer || t === cleanViewer || t === 'owner' || t === 'human') {
      return 'Waiting on you';
    }
    return t ? `Waiting on @${t}` : `Waiting on ${entry.target}`;
  }
  if (kind === 'agent') {
    return `Waiting on @${stripAgentPrincipal(entry.target)}`;
  }
  if (kind === 'role') {
    const role = entry.target.trim().replace(/^@+/, '').replace(/^role:/i, '');
    return `Waiting on role:${role}`;
  }
  return `Waiting on ${entry.target}`;
}

export interface TaskProfileLinkOptions {
  readonly onOpenProfile?: ((target: TaskProfileTarget) => void) | undefined;
  readonly getProfileContext?: (() => TaskProfileContext | undefined) | undefined;
  readonly className?: string | undefined;
  readonly label?: string | undefined;
  readonly signal?: AbortSignal | undefined;
}

/** Options controlling link/mention hydration and lifetime for Tasks markdown helpers. */
export interface TaskMarkdownOptions extends TaskProfileLinkOptions {
  readonly getViewerHandle?: (() => string | undefined) | undefined;
  readonly allowLinks?: boolean | undefined;
}

export interface TaskStoreOverlayReader {
  readonly ensureHydrated: (taskIds: readonly string[]) => void;
  readonly getActors: () => readonly TasksStoreNodeLike[];
  readonly lookupKind: (handle: string) => 'agent' | 'human' | null;
  readonly readOverlay: (taskId: string) => TaskPrincipalOverlay | undefined;
  readonly dispose: () => void;
}

function isPlainRecord(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null && !Array.isArray(v);
}

function safePeek<T>(fn: () => ReadonlySignal<T> | undefined): T | undefined {
  try {
    return fn()?.peek();
  } catch {
    return undefined;
  }
}

function sortedEdgeEnds(edges: readonly EdgeRecord[] | undefined, end: 'src' | 'dst'): readonly string[] {
  if (!edges || edges.length === 0) return [];
  return [...edges]
    .sort((a, b) => a.created_at - b.created_at)
    .map((e) => (end === 'src' ? e.src : e.dst))
    .filter((v) => typeof v === 'string' && v.trim().length > 0);
}

function actorKindSig(items: readonly TasksStoreNodeLike[]): string {
  if (items.length === 0) return '';
  const parts: string[] = [];
  for (const a of items) {
    if (a.deleted) continue;
    const isH = Boolean(a.tags?.includes('human')) || /^human:/i.test(a.id);
    const isA = !isH && (Boolean(a.tags?.includes('agent')) || /^agent:/i.test(a.id));
    if (isH || isA) parts.push(`${isH ? 'h' : 'a'}:${a.id}`);
  }
  parts.sort();
  return parts.join('\0');
}

/** Reads live Store task bodies, `working_on`/`assigned_to`/`review_by` edges, and actor kinds without cross-plugin imports. */
export function createTaskStoreOverlayReader(
  ctx: WidgetContext,
  host: TasksUiHost | undefined,
  sig: AbortSignal,
  onChange: () => void,
): TaskStoreOverlayReader {
  const hostState = host?.state;
  const ctxState = ctx.state as unknown as TasksReadableState | undefined;
  const state: TasksReadableState | undefined =
    hostState && (hostState.node || hostState.edges || hostState.query) ? hostState : (ctxState ?? hostState);
  let actors: readonly TasksStoreNodeLike[] = [];
  let lastActorSig = '';
  let tasksStarted = false;
  let actorsStarted = false;
  const stops: (() => void)[] = [];

  const startQuery = (spec: NodeQuerySpec, onItems?: (items: readonly TasksStoreNodeLike[]) => boolean | void): void => {
    if (!state?.query || sig.aborted) return;
    try {
      const q = state.query(spec, { signal: sig });
      let ready = false;
      stops.push(
        effect(() => {
          const res = q.value;
          const changed = onItems ? onItems(res.items) !== false : true;
          if (ready && changed && !sig.aborted) onChange();
        }),
      );
      ready = true;
    } catch {
      // Capability-restricted or passive host state: fall back to API payload fields.
    }
  };

  return {
    ensureHydrated(taskIds) {
      if (taskIds.length === 0 || !state?.query || sig.aborted) return;
      if (!tasksStarted && taskIds.some((id) => !safePeek(() => state.node?.(id)))) {
        tasksStarted = true;
        startQuery({ kind: 'nodes', tags: ['task'] });
      }
      if (!actorsStarted) {
        actorsStarted = true;
        startQuery({ kind: 'nodes', anyTags: ['actor', 'agent'] }, (items) => {
          actors = items;
          const nextSig = actorKindSig(items);
          if (nextSig === lastActorSig) return false;
          lastActorSig = nextSig;
          return true;
        });
      }
    },
    getActors: () => actors,
    lookupKind(handle) {
      if (!state?.node) return null;
      const lower = handle.toLowerCase();
      const candidates = [`agent:${handle}`, `agent:${lower}`, `human:${lower}`, `human:${handle}`, handle, lower];
      for (const id of candidates) {
        const n = safePeek(() => state.node?.(id));
        if (!n || n.deleted) continue;
        if (n.tags?.includes('human') || /^human:/i.test(n.id)) return 'human';
        if (n.tags?.includes('agent') || /^agent:/i.test(n.id)) return 'agent';
      }
      return null;
    },
    readOverlay(taskId) {
      if (!state) return undefined;
      const node = safePeek(() => state.node?.(taskId));
      const body = node && !node.deleted && isPlainRecord(node.body) ? node.body : null;
      const workingOn = sortedEdgeEnds(safePeek(() => state.edges?.(taskId, 'in', 'working_on')), 'src');
      const assignedTo = sortedEdgeEnds(safePeek(() => state.edges?.(taskId, 'out', 'assigned_to')), 'dst');
      const reviewBy = sortedEdgeEnds(safePeek(() => state.edges?.(taskId, 'out', 'review_by')), 'dst');
      if (!body && workingOn.length === 0 && assignedTo.length === 0 && reviewBy.length === 0) return undefined;
      return { body, workingOn, assignedTo, reviewBy };
    },
    dispose() {
      for (const stop of stops) stop();
      stops.length = 0;
    },
  };
}

/** Navigates to the canonical agent or human profile view via `host.navigate` or `workbench.navigate`. */
export function navigateTaskProfile(
  ctx: WidgetContext,
  host: TasksUiHost | undefined,
  target: TaskProfileTarget,
): void {
  const route = taskProfileRoute(target);
  if (host?.navigate) {
    host.navigate({ ...route });
  } else {
    void ctx.dispatch('workbench.navigate', { ...route });
  }
}

/** Builds a compact signature of `TaskProfileContext` for DOM-preserving SSE refreshes. */
export function taskProfileContextSig(
  ctx: TaskProfileContext,
  probeHandles?: Iterable<string>,
): string {
  const agents = ctx.knownAgents ? [...ctx.knownAgents].sort().join(',') : '';
  const humans = ctx.knownHumans ? [...ctx.knownHumans].sort().join(',') : '';
  let looked = '';
  if (ctx.lookupKind && probeHandles) {
    const seen = new Set<string>();
    const pairs: string[] = [];
    for (const h of probeHandles) {
      if (!h || seen.has(h)) continue;
      seen.add(h);
      const k = ctx.lookupKind(h);
      if (k) pairs.push(`${h}=${k[0]}`);
    }
    if (pairs.length > 0) looked = pairs.sort().join(',');
  }
  return `${normalizeHumanHandle(ctx.viewerHandle ?? '')}|${agents}|${humans}|${looked}`;
}

/** Scopes a profile-context signature strictly to referenced handles so unrelated actor churn stays a no-op. */
function scopedTaskProfileSig(ctx: TaskProfileContext, probeHandles: Iterable<string>): string {
  const seen = new Set<string>();
  const pairs: string[] = [];
  for (const h of probeHandles) {
    if (!h || seen.has(h)) continue;
    seen.add(h);
    const low = h.toLowerCase();
    const kind = ctx.knownAgents?.has(low)
      ? 'a'
      : ctx.knownHumans?.has(low)
        ? 'h'
        : (ctx.lookupKind?.(h)?.[0] ?? '');
    if (kind) pairs.push(`${h}=${kind}`);
  }
  return `${normalizeHumanHandle(ctx.viewerHandle ?? '')}|${pairs.sort().join(',')}`;
}

function addTextProbeHandles(s: string | null | undefined, out: Set<string>): void {
  if (!s || !s.includes('@')) return;
  const text = s.includes('\\n') ? normalizeTaskMarkdown(s) : s;
  for (const sp of splitTaskMentionSpans(text)) {
    if (sp.kind === 'mention' && !sp.target.includes(':')) out.add(sp.target);
  }
}

/** Collects bare `@mention` and principal handles from a task for `lookupKind` signature tracking. */
export function collectTaskProbeHandles(task: TaskRow, principals: ResolvedTaskPrincipals, out: Set<string>): void {
  const addRaw = (s: string | null | undefined): void => {
    const c = s?.trim().replace(/^@+/, '') ?? '';
    if (c && !c.includes(':')) out.add(c);
  };
  addRaw(principals.primary);
  addRaw(principals.owner);
  addRaw(principals.worker);
  addRaw(principals.assignee);
  for (const r of principals.reviewers) addRaw(r);
  addRaw(task.decision?.requested_by);
  addRaw(task.decision?.decider);
  addTextProbeHandles(task.title, out);
  addTextProbeHandles(task.summary, out);
  addTextProbeHandles(task.description, out);
  addTextProbeHandles(task.active_form, out);
  addTextProbeHandles(task.blocked_reason, out);
  addTextProbeHandles(task.parked_reason, out);
  addTextProbeHandles(task.blocker?.summary, out);
  addTextProbeHandles(task.resolution, out);
  addTextProbeHandles(task.decision?.question, out);
  addTextProbeHandles(task.decision?.why_blocked, out);
  addTextProbeHandles(task.decision?.recommendation, out);
  for (const ac of task.acceptance ?? []) addTextProbeHandles(ac, out);
  for (const st of task.steps ?? []) addTextProbeHandles(st, out);
  for (const o of task.origins) {
    addRaw(o.author);
    addTextProbeHandles(o.title, out);
    addTextProbeHandles(o.text, out);
  }
  for (const h of task.decision_history ?? []) {
    addRaw(h.resolved_by);
    addTextProbeHandles(h.question, out);
    addTextProbeHandles(h.answer, out);
  }
  for (const w of [...(task.waiting_on ?? []), ...(task.descendant_waiting ?? [])]) addTextProbeHandles(w.label, out);
  for (const p of task.prerequisites) addTextProbeHandles(p.title, out);
  for (const f of task.rollup?.frontier ?? []) {
    addTextProbeHandles(f.title, out);
    addTextProbeHandles(f.active_form, out);
  }
}

const INLINE_MD_HINT_RE = /[`*_~[\]<!\\]|https?:\/\//i;
const MENTION_SKIP_TAGS: ReadonlySet<string> = new Set([
  'a',
  'button',
  'code',
  'imp-button',
  'imp-code-block',
  'input',
  'kbd',
  'pre',
  'samp',
  'select',
  'svg',
  'textarea',
]);

const isolatedLinkSet = new WeakSet<object>();
const mentionSigCache = new WeakMap<object, string>();
const mentionOptsCache = new WeakMap<object, TaskProfileLinkOptions | undefined>();
const inlineMdSigCache = new WeakMap<object, string>();
const inlineMdOptsCache = new WeakMap<object, TaskMarkdownOptions | undefined>();
const blockMdSigCache = new WeakMap<object, string>();
const blockMdOptsCache = new WeakMap<object, TaskMarkdownOptions | undefined>();
const enhancedBlockSet = new WeakSet<object>();
const delegatedMdSet = new WeakSet<object>();

function isActivationKey(ev: Event): boolean {
  const k = (ev as KeyboardEvent).key;
  return k === 'Enter' || k === ' ';
}

function isModifiedEvent(ev: Event): boolean {
  const me = ev as MouseEvent;
  return Boolean(
    me.metaKey
    || me.ctrlKey
    || me.shiftKey
    || me.altKey
    || (typeof me.button === 'number' && me.button !== 0),
  );
}

function isTextLikeNode(node: Node): boolean {
  return node.nodeType === 3 || (node as { tagName?: string }).tagName === '#TEXT';
}

function makeTextNode(doc: Document, text: string): Node {
  if (typeof doc.createTextNode === 'function') return doc.createTextNode(text);
  const s = mkTaskEl(doc, 'span', '', text);
  return s;
}

function replaceChildWithNodes(parent: Node, target: Node, nodes: readonly Node[]): void {
  if (typeof parent.insertBefore === 'function') {
    for (const n of nodes) parent.insertBefore(n, target);
    parent.removeChild(target);
    return;
  }
  const el = parent as HTMLElement;
  if (typeof el.replaceChildren === 'function') {
    const next: Node[] = [];
    for (const c of Array.from(parent.childNodes)) {
      if (c === target) next.push(...nodes);
      else next.push(c);
    }
    el.replaceChildren(...next);
  }
}

function resolveMdProfileContext(opts: TaskMarkdownOptions | undefined): TaskProfileContext | undefined {
  const ctx = opts?.getProfileContext?.();
  if (ctx) {
    if (ctx.viewerHandle !== undefined || !opts?.getViewerHandle) return ctx;
    return { ...ctx, viewerHandle: opts.getViewerHandle() };
  }
  const viewer = opts?.getViewerHandle?.();
  return viewer !== undefined ? { viewerHandle: viewer } : undefined;
}

function mdProfileCtxSig(
  opts: TaskMarkdownOptions | undefined,
  norm: string,
  allowLinks: boolean,
): string {
  if (!allowLinks || !norm.includes('@')) return '';
  const ctx = resolveMdProfileContext(opts);
  if (!ctx) return '';
  const probes = new Set<string>();
  for (const sp of splitTaskMentionSpans(norm)) {
    if (sp.kind === 'mention' && !sp.target.includes(':')) probes.add(sp.target);
  }
  return scopedTaskProfileSig(ctx, probes);
}

function resolveSpanTargets(
  spans: readonly TaskMentionSpan[],
  ctx: TaskProfileContext | undefined,
): readonly (TaskProfileTarget | null)[] {
  return spans.map((sp) => (sp.kind === 'mention' ? resolveTaskProfileTarget(sp.target, undefined, ctx) : null));
}

function hasLinkableTaskMention(text: string, ctx: TaskProfileContext | undefined): boolean {
  if (!text.includes('@')) return false;
  return splitTaskMentionSpans(text).some(
    (sp) => sp.kind === 'mention' && resolveTaskProfileTarget(sp.target, undefined, ctx) !== null,
  );
}

function isolateTaskAnchor(a: HTMLElement, sig?: AbortSignal, onRun?: () => boolean): void {
  if (isolatedLinkSet.has(a)) return;
  isolatedLinkSet.add(a);
  const lo = sig ? { signal: sig } : undefined;
  const plo: AddEventListenerOptions = sig ? { passive: true, signal: sig } : { passive: true };
  const stop = (ev: Event): void => { ev.stopPropagation(); };
  a.addEventListener('pointerdown', stop, plo);
  a.addEventListener('pointerup', stop, plo);
  a.addEventListener('dblclick', stop, lo);
  a.addEventListener('click', onRun ? (ev) => { ev.stopPropagation(); if (!isModifiedEvent(ev) && onRun()) ev.preventDefault(); } : stop, lo);
  a.addEventListener('keydown', (ev) => {
    if (!isActivationKey(ev)) return;
    ev.stopPropagation();
    if (!onRun) return;
    const k = (ev as KeyboardEvent).key;
    if (k === 'Enter' && isModifiedEvent(ev)) return;
    if (onRun()) ev.preventDefault();
    else if (k === ' ') { ev.preventDefault(); a.click?.(); }
  }, lo);
  a.addEventListener('keyup', (ev) => { if (isActivationKey(ev)) ev.stopPropagation(); }, lo);
}

function buildProfileAnchor(
  doc: Document,
  target: TaskProfileTarget,
  text: string,
  getOpts: () => TaskProfileLinkOptions | undefined,
  className?: string,
  sig?: AbortSignal,
  label?: string,
): HTMLAnchorElement {
  const isAgent = target.kind === 'agent';
  const a = doc.createElement('a');
  a.className = className ? `imp-tasks-principal-ref ${className}` : 'imp-tasks-principal-ref';
  a.setAttribute('href', taskProfileHref(target));
  a.setAttribute(isAgent ? 'data-agent' : 'data-human', target.id);
  if (a.dataset) a.dataset[target.kind] = target.id;
  a.setAttribute('aria-label', label ?? `Open ${isAgent ? 'agent' : 'profile'} @${target.id}`);
  a.textContent = text;
  isolateTaskAnchor(a, sig, () => {
    const fn = getOpts()?.onOpenProfile;
    if (!target.id || !fn) return false;
    fn(target);
    return true;
  });
  return a;
}

/** Creates an accessible, click/pointer-isolated `<a>` link to an exact agent or human profile. */
export function createTaskProfileLink(
  doc: Document,
  target: TaskProfileTarget,
  opts?: TaskProfileLinkOptions,
  text = `@${target.id}`,
): HTMLAnchorElement {
  return buildProfileAnchor(doc, target, text, () => opts, opts?.className, opts?.signal, opts?.label);
}

/** Renders a structured principal as a clickable `@<exact-id>` link, or plain text for non-profile handles. */
export function createTaskPrincipalNode(
  doc: Document,
  raw: string,
  opts?: TaskProfileLinkOptions,
  kindHint?: 'human' | 'agent' | 'role' | 'external' | 'system',
): Node {
  const target = resolveTaskProfileTarget(raw, kindHint, opts?.getProfileContext?.());
  if (!target) return makeTextNode(doc, raw.trim());
  const a = createTaskProfileLink(doc, target, opts, `@${target.id}`);
  a.title = `@${target.id}`;
  return a;
}

/** Renders a compact badge pill for a principal: clickable `<a>` for agent/human, static `<imp-badge>` otherwise. */
export function createTaskPrincipalBadge(
  doc: Document,
  raw: string,
  opts?: TaskProfileLinkOptions,
  tone: 'info' | 'warn' = 'info',
  variant: 'soft' | 'outline' = 'outline',
): HTMLElement {
  const target = resolveTaskProfileTarget(raw, undefined, opts?.getProfileContext?.());
  if (!target) return createBadgeEl(doc, raw.trim(), tone, variant);
  const text = `@${target.id}`;
  const cls = opts?.className ? `imp-tasks-principal-badge ${opts.className}` : 'imp-tasks-principal-badge';
  const a = buildProfileAnchor(doc, target, text, () => opts, cls, opts?.signal, opts?.label);
  a.setAttribute('data-tone', tone);
  a.setAttribute('data-variant', variant);
  a.title = text;
  return a;
}

/** Renders a restrained resolution badge (`Superseded`, `Already shipped`, `Duplicate`) for `status:done` tasks. */
export function createTaskResolutionBadge(
  doc: Document,
  task: Pick<TaskRow, 'status' | 'resolution' | 'superseded_by'>,
  opts?: {
    readonly onOpenTask?: (taskId: string) => void;
    readonly signal?: AbortSignal;
    readonly allowNonDone?: boolean;
  },
): HTMLElement | null {
  const target = normalizeTaskRefId(task.superseded_by);
  const kind = opts?.allowNonDone
    ? (normalizeTaskResolutionBadge(task.resolution) ?? (target ? 'superseded' : null))
    : doneTaskResolutionKind(task);
  if (!kind) return null;
  const label = taskResolutionLabel(kind)!;
  if (!target) {
    const b = createBadgeEl(doc, label, 'neutral', 'outline');
    b.className = 'imp-tasks-resolution-badge';
    b.setAttribute('data-resolution', kind);
    b.title = label;
    return b;
  }
  const text = `${label} → ${target}`;
  const a = mkTaskEl(doc, 'a', 'imp-tasks-resolution-badge imp-tasks-resolution-link');
  a.setAttribute('href', `/?view=tasks&task=${encodeURIComponent(target)}`);
  a.setAttribute('data-resolution', kind);
  a.setAttribute('data-superseded-by', target);
  a.setAttribute('aria-label', `${label} — open replacement task ${target}`);
  a.title = `${label} by ${target}`;
  a.textContent = text;
  isolateTaskAnchor(a, opts?.signal, () => {
    if (!opts?.onOpenTask) return false;
    opts.onOpenTask(target);
    return true;
  });
  return a;
}

/** Renders a `Waiting on ...` pill, linking agents to `&agent=`, humans to `&human=`, and leaving role/external inert. */
export function createTaskWaitingBadge(
  doc: Document,
  entry: TaskWaitingEntry,
  opts?: TaskProfileLinkOptions,
): HTMLElement {
  const ctx = opts?.getProfileContext?.();
  const kind = resolveWaitingEntryKind(entry);
  const tone: 'info' | 'warn' = kind === 'human' ? 'warn' : 'info';
  const label = formatWaitingLabel(entry, ctx?.viewerHandle);
  if (kind === 'role' || kind === 'external') {
    const b = createBadgeEl(doc, label, tone);
    b.title = label;
    return b;
  }
  if (entry.label && hasLinkableTaskMention(entry.label, ctx)) {
    const pill = mkTaskEl(doc, 'span', 'imp-tasks-waiting-pill');
    pill.setAttribute('data-tone', tone);
    pill.title = label;
    setTaskMentionText(pill, entry.label, opts);
    return pill;
  }
  const target = resolveTaskProfileTarget(entry.target, kind, ctx);
  if (!target) {
    const b = createBadgeEl(doc, label, tone);
    b.title = label;
    return b;
  }
  const aria = `${label} — open ${target.kind === 'agent' ? 'agent' : 'profile'} @${target.id}`;
  const a = buildProfileAnchor(doc, target, label, () => opts, 'imp-tasks-principal-badge', opts?.signal, aria);
  a.setAttribute('data-tone', tone);
  a.setAttribute('data-variant', 'soft');
  a.title = label;
  return a;
}

function buildMentionSpanNodes(
  doc: Document,
  spans: readonly TaskMentionSpan[],
  targets: readonly (TaskProfileTarget | null)[],
  getOpts: () => TaskProfileLinkOptions | undefined,
  className?: string,
  sig?: AbortSignal,
): Node[] {
  return spans.map((sp, i) => {
    const t = targets[i];
    return sp.kind === 'mention' && t
      ? buildProfileAnchor(doc, t, sp.handle, getOpts, className, sig)
      : makeTextNode(doc, sp.kind === 'text' ? sp.text : sp.handle);
  });
}

function applyMentionSpansInPlace(
  el: HTMLElement,
  text: string,
  sigCache: WeakMap<object, string>,
  ctx: TaskProfileContext | undefined,
  getOpts: () => TaskProfileLinkOptions | undefined,
  className?: string,
  abortSig?: AbortSignal,
): boolean {
  const prev = sigCache.get(el);
  const setPlain = (): boolean => {
    const sig = `p\0${text}`;
    if (el.textContent === text && (prev === sig || (!prev?.startsWith('l\0') && !el.firstElementChild))) {
      sigCache.set(el, sig);
      return false;
    }
    el.replaceChildren();
    el.textContent = text;
    sigCache.set(el, sig);
    return true;
  };
  const doc = el.ownerDocument;
  if (!text.includes('@') || !doc || typeof doc.createElement !== 'function') {
    return setPlain();
  }
  const spans = splitTaskMentionSpans(text);
  const targets = resolveSpanTargets(spans, ctx);
  let hasLink = false;
  let sig = `l\0${className ?? ''}`;
  for (const t of targets) {
    if (t) {
      hasLink = true;
      sig += `\0${t.kind[0]}:${t.id}`;
    } else {
      sig += '\0t';
    }
  }
  if (!hasLink) return setPlain();
  const kids = el.childNodes;
  if (prev === sig && kids.length === spans.length && targets.every((t, i) => !t || (kids[i] as Element).tagName === 'A')) {
    let changed = false;
    spans.forEach((sp, i) => {
      const want = sp.kind === 'text' ? sp.text : sp.handle;
      if (kids[i]!.textContent !== want) {
        kids[i]!.textContent = want;
        changed = true;
      }
    });
    return changed;
  }
  el.replaceChildren(...buildMentionSpanNodes(doc, spans, targets, getOpts, className, abortSig));
  sigCache.set(el, sig);
  return true;
}

/** Sets `el`'s text while linkifying `@agent` / `@human` mentions in place, preserving `<a>` nodes across updates. */
export function setTaskMentionText(el: HTMLElement, text: string, opts?: TaskProfileLinkOptions): boolean {
  mentionOptsCache.set(el, opts);
  return applyMentionSpansInPlace(
    el,
    text,
    mentionSigCache,
    opts?.getProfileContext?.(),
    () => mentionOptsCache.get(el),
    opts?.className,
    opts?.signal,
  );
}

function hydrateMarkdownSubtree(
  root: Node,
  doc: Document,
  getOpts: () => TaskMarkdownOptions | undefined,
  allowLinks: boolean,
  stripImages: boolean,
): boolean {
  const opts = getOpts();
  const profileCtx = resolveMdProfileContext(opts);
  const sig = opts?.signal;
  let hasAnchor = false;
  const textHits: Node[] = [];
  const unwrapAnchors: HTMLElement[] = [];
  const imageHits: HTMLImageElement[] = [];

  const walk = (node: Node, inAnchor: boolean): void => {
    for (const c of Array.from(node.childNodes)) {
      if (isTextLikeNode(c)) {
        if (!inAnchor && allowLinks && (c.textContent ?? '').includes('@')) textHits.push(c);
        continue;
      }
      const el = c as HTMLElement;
      const tag = (el.tagName ?? '').toLowerCase();
      if (!tag) continue;
      if (stripImages && tag === 'img') {
        imageHits.push(el as HTMLImageElement);
        continue;
      }
      if (tag === 'a') {
        if (allowLinks) {
          isolateTaskAnchor(el, sig);
          hasAnchor = true;
        } else {
          unwrapAnchors.push(el);
        }
        if (stripImages) walk(el, true);
        continue;
      }
      if (MENTION_SKIP_TAGS.has(tag)) continue;
      walk(el, inAnchor);
    }
  };
  walk(root, false);

  for (const img of imageHits) {
    const parent = img.parentNode;
    if (!parent) continue;
    const alt = (img.alt || img.getAttribute?.('alt') || '').trim();
    replaceChildWithNodes(parent, img, alt ? [makeTextNode(doc, alt)] : []);
  }
  for (const a of unwrapAnchors) {
    const parent = a.parentNode;
    if (!parent) continue;
    const kids = Array.from(a.childNodes);
    const sp = mkTaskEl(doc, 'span', 'imp-tasks-md-link-text');
    if (kids.length > 0) {
      for (const k of kids) sp.append(k);
    } else if (a.textContent) {
      sp.textContent = a.textContent;
    }
    replaceChildWithNodes(parent, a, [sp]);
  }
  for (const tn of textHits) {
    const parent = tn.parentNode;
    if (!parent) continue;
    const raw = tn.textContent ?? '';
    const spans = splitTaskMentionSpans(raw);
    const targets = resolveSpanTargets(spans, profileCtx);
    if (!targets.some((t) => t !== null)) continue;
    hasAnchor = true;
    replaceChildWithNodes(parent, tn, buildMentionSpanNodes(doc, spans, targets, getOpts, opts?.className, sig));
  }
  return hasAnchor;
}

function buildInlineMarkdownNodes(
  doc: Document,
  norm: string,
  getOpts: () => TaskMarkdownOptions | undefined,
  allowLinks: boolean,
): { readonly nodes: readonly Node[]; readonly hasAnchor: boolean } {
  const stage = doc.createElement('span');
  if (INLINE_MD_HINT_RE.test(norm) && typeof doc.createTextNode === 'function') {
    appendMarkdownInline(doc, stage, norm, false, 0, false);
  } else {
    stage.append(makeTextNode(doc, norm));
  }
  const hasAnchor = hydrateMarkdownSubtree(stage, doc, getOpts, allowLinks, true);
  return { nodes: Array.from(stage.childNodes), hasAnchor };
}

/** Appends sanitized single-line inline markdown (with isolated links and `@mentions`) to `dst`. */
export function appendTaskInlineMarkdown(
  dst: HTMLElement,
  text: string,
  opts?: TaskMarkdownOptions,
): boolean {
  const norm = normalizeTaskInlineMarkdown(text);
  if (!norm) return false;
  const doc = dst.ownerDocument;
  const allowLinks = opts?.allowLinks !== false;
  const { nodes, hasAnchor } = buildInlineMarkdownNodes(doc, norm, () => opts, allowLinks);
  for (const n of nodes) dst.append(n);
  return hasAnchor;
}

/**
 * Sets `el` to sanitized inline markdown using `@imp/components/markdown`, preserving DOM nodes
 * (and plain-text `@mention` `<a>` identity) across unchanged or text-only SSE updates.
 */
export function setTaskInlineMarkdown(
  el: HTMLElement,
  text: string,
  opts?: TaskMarkdownOptions,
): boolean {
  inlineMdOptsCache.set(el, opts);
  el.classList.add('imp-tasks-md-inline');
  const norm = normalizeTaskInlineMarkdown(text);
  const allowLinks = opts?.allowLinks !== false;
  const prev = inlineMdSigCache.get(el);
  const doc = el.ownerDocument;
  const hasMdHint = INLINE_MD_HINT_RE.test(norm);

  if (!hasMdHint && (!allowLinks || !norm.includes('@'))) {
    const sig = `p\0${norm}`;
    if (prev === sig && el.textContent === norm) return false;
    el.replaceChildren();
    el.textContent = norm;
    inlineMdSigCache.set(el, sig);
    return true;
  }

  if (!hasMdHint && allowLinks) {
    return applyMentionSpansInPlace(
      el,
      norm,
      inlineMdSigCache,
      resolveMdProfileContext(opts),
      () => inlineMdOptsCache.get(el),
      opts?.className,
      opts?.signal,
    );
  }

  const ctxSig = mdProfileCtxSig(opts, norm, allowLinks);
  const sig = `m\0${allowLinks ? '1' : '0'}\0${opts?.className ?? ''}\0${ctxSig}\0${norm}`;
  if (prev === sig) return false;
  const getOpts = (): TaskMarkdownOptions | undefined => inlineMdOptsCache.get(el);
  const { nodes } = buildInlineMarkdownNodes(doc, norm, getOpts, allowLinks);
  el.replaceChildren(...nodes);
  inlineMdSigCache.set(el, sig);
  return true;
}

function attachDelegatedMarkdownIsolation(md: HTMLElement, sig?: AbortSignal): void {
  if (delegatedMdSet.has(md)) return;
  delegatedMdSet.add(md);
  const lo = sig ? { signal: sig } : undefined;
  const findAnchor = (target: EventTarget | null): boolean => {
    let cur = target as Node | null;
    while (cur && cur !== md) {
      if (((cur as HTMLElement).tagName ?? '').toUpperCase() === 'A') return true;
      cur = cur.parentNode;
    }
    return false;
  };
  const stopIfAnchor = (ev: Event): void => {
    if (findAnchor(ev.target)) ev.stopPropagation();
  };
  const plo: AddEventListenerOptions = sig ? { passive: true, signal: sig } : { passive: true };
  md.addEventListener('pointerdown', stopIfAnchor, plo);
  md.addEventListener('pointerup', stopIfAnchor, plo);
  md.addEventListener('dblclick', stopIfAnchor, lo);
  md.addEventListener('click', stopIfAnchor, lo);
  md.addEventListener('keydown', (ev) => {
    if (isActivationKey(ev) && findAnchor(ev.target)) ev.stopPropagation();
  }, lo);
  md.addEventListener('keyup', (ev) => {
    if (isActivationKey(ev) && findAnchor(ev.target)) ev.stopPropagation();
  }, lo);
}

function enhanceBlockMarkdownEl(md: ImpMarkdown): void {
  const doc = md.ownerDocument;
  const getOpts = (): TaskMarkdownOptions | undefined => blockMdOptsCache.get(md);
  const allowLinks = getOpts()?.allowLinks !== false;
  for (const child of Array.from(md.children)) {
    const key = child.classList.contains('imp-md-table-wrap')
      ? (child.firstElementChild ?? child)
      : child;
    if (enhancedBlockSet.has(key)) continue;
    enhancedBlockSet.add(key);
    hydrateMarkdownSubtree(child, doc, getOpts, allowLinks, false);
  }
}

/** Hydrates links and `@mentions` on any `<imp-markdown class="imp-tasks-md">` under `root`. */
export function flushTaskMarkdown(root: HTMLElement): void {
  for (const el of Array.from(root.querySelectorAll('.imp-tasks-md'))) {
    if (el.tagName === 'IMP-MARKDOWN') enhanceBlockMarkdownEl(el as ImpMarkdown);
  }
}

/**
 * Renders sanitized GFM block markdown inside `el` via `<imp-markdown class="imp-tasks-md">`,
 * reusing the existing element and hydrating isolated links and `@mentions` after connect.
 */
export function setTaskBlockMarkdown(
  el: HTMLElement,
  text: string,
  opts?: TaskMarkdownOptions,
  reuseMd?: ImpMarkdown,
): ImpMarkdown {
  const doc = el.ownerDocument;
  const norm = normalizeTaskMarkdown(text);
  const allowLinks = opts?.allowLinks !== false;
  const ctxSig = mdProfileCtxSig(opts, norm, allowLinks);
  const ctxPrefix = `${allowLinks ? '1' : '0'}\0${opts?.className ?? ''}\0${ctxSig}\0`;
  const sig = `${ctxPrefix}${norm}`;
  const candidate =
    reuseMd
    ?? (el.firstElementChild?.tagName === 'IMP-MARKDOWN'
      && el.firstElementChild.classList.contains('imp-tasks-md')
      ? (el.firstElementChild as ImpMarkdown)
      : null);
  const candSig = candidate ? blockMdSigCache.get(candidate) : undefined;
  const existing = candidate && (candSig === undefined || candSig.startsWith(ctxPrefix)) ? candidate : null;
  const md = existing ?? (doc.createElement('imp-markdown') as ImpMarkdown);
  md.classList.add('imp-tasks-md');
  blockMdOptsCache.set(md, opts);
  attachDelegatedMarkdownIsolation(md, opts?.signal);
  el.classList.remove('imp-tasks-md-inline');
  inlineMdSigCache.delete(el);

  if (blockMdSigCache.get(md) !== sig) {
    md.src = norm;
    blockMdSigCache.set(md, sig);
  }
  if (md.parentNode !== el || el.childNodes.length !== 1) {
    el.replaceChildren(md);
  }
  if (md.children.length > 0) {
    enhanceBlockMarkdownEl(md);
  } else if (norm.trim() && !opts?.signal?.aborted) {
    queueMicrotask(() => {
      if (!opts?.signal?.aborted && md.children.length > 0) enhanceBlockMarkdownEl(md);
    });
  }
  return md;
}

/** Renders block `<imp-markdown>` when `text` is multi-line/block, else inline markdown. */
export function setTaskRichMarkdown(
  el: HTMLElement,
  text: string,
  opts?: TaskMarkdownOptions,
): void {
  if (hasTaskBlockMarkdown(text)) {
    setTaskBlockMarkdown(el, text, opts);
  } else {
    setTaskInlineMarkdown(el, text, opts);
  }
}

/**
 * Creates a clickable title/link control with inline markdown; uses `<span role="button">` when
 * rendered content contains `<a>` links or `@mentions` so interactive anchors are never nested in
 * `<button>`.
 */
export function createTaskMarkdownTitleEl(
  doc: Document,
  text: string,
  className: string,
  onActivate: () => void,
  opts?: TaskMarkdownOptions,
): HTMLElement {
  const lo = opts?.signal ? { signal: opts.signal } : undefined;
  const norm = normalizeTaskInlineMarkdown(text);
  const allowLinks = opts?.allowLinks !== false;
  const { nodes, hasAnchor } = buildInlineMarkdownNodes(doc, norm, () => opts, allowLinks);
  const cls = `${className} imp-tasks-md-inline`.trim();
  if (hasAnchor) {
    const span = doc.createElement('span');
    span.className = cls;
    span.setAttribute('role', 'button');
    span.tabIndex = 0;
    span.replaceChildren(...nodes);
    span.addEventListener('click', () => onActivate(), lo);
    span.addEventListener('keydown', (ev) => {
      if (!isActivationKey(ev) || ev.target !== span) return;
      ev.preventDefault();
      onActivate();
    }, lo);
    return span;
  }
  const btn = doc.createElement('button');
  btn.type = 'button';
  btn.className = cls;
  if (nodes.length === 1 && isTextLikeNode(nodes[0]!)) {
    btn.textContent = nodes[0]!.textContent ?? '';
  } else {
    btn.replaceChildren(...nodes);
  }
  btn.addEventListener('click', () => onActivate(), lo);
  return btn;
}

export function createBadgeEl(
  doc: Document,
  text: string,
  tone: BadgeTone = 'neutral',
  variant: 'soft' | 'solid' | 'outline' | 'dot' = 'soft',
): ImpBadge {
  const b = doc.createElement('imp-badge') as ImpBadge;
  b.tone = tone;
  b.variant = variant;
  b.size = 'sm';
  b.textContent = text;
  return b;
}

export function createBtnEl(
  doc: Document,
  label: string,
  opts: {
    readonly variant?: 'primary' | 'secondary' | 'outline' | 'ghost' | 'danger';
    readonly size?: 'sm' | 'md';
    readonly className?: string;
    readonly disabled?: boolean;
    readonly loading?: boolean;
    readonly action?: string;
    readonly title?: string;
    readonly markdown?: boolean;
    readonly onClick?: (ev: Event) => void;
  } = {},
): ImpButton {
  const btn = doc.createElement('imp-button') as ImpButton;
  btn.variant = opts.variant ?? 'secondary';
  btn.size = opts.size ?? 'sm';
  if (opts.markdown) {
    const norm = normalizeTaskInlineMarkdown(label);
    if (INLINE_MD_HINT_RE.test(norm)) {
      const span = mkTaskEl(doc, 'span', 'imp-tasks-btn-label');
      setTaskInlineMarkdown(span, norm, { allowLinks: false });
      btn.append(span);
    } else {
      btn.textContent = norm;
    }
  } else {
    btn.textContent = label;
  }
  if (opts.className) btn.className = opts.className;
  if (opts.loading) btn.loading = true;
  if (opts.disabled) btn.disabled = true;
  if (opts.action) btn.dataset['action'] = opts.action;
  if (opts.title) btn.title = opts.title;
  if (opts.onClick) {
    // `<imp-button>` emits `imp-action` (never `imp-click`) for pointer, touch, Enter/Space, and AT presses.
    btn.addEventListener('imp-action', opts.onClick);
  }
  return btn;
}

/** Returns the button variant for a decision option, highlighting a matched recommendation. */
export function decisionOptionVariant(card: TaskDecisionCard, index: number): 'primary' | 'secondary' {
  if (card.recommendedIndex < 0) return 'primary';
  return index === card.recommendedIndex ? 'primary' : 'secondary';
}

/** Renders the shared 3-part decision packet (`why_blocked`, question, `recommendation`). */
export function renderTaskDecisionPacket(
  doc: Document,
  card: TaskDecisionCard,
  mdOpts: TaskMarkdownOptions,
  opts: {
    readonly embedded?: boolean;
    readonly plainText?: boolean;
    readonly mountMd?: (slot: string, hostEl: HTMLElement, text: string) => void;
  } = {},
): HTMLElement {
  const box = mkTaskEl(doc, 'div', 'imp-tasks-decision-packet', undefined, 'decision-packet');
  if (opts.embedded) box.dataset['embedded'] = 'true';

  const fill = (slot: string, hostEl: HTMLElement, text: string): void => {
    if (opts.plainText) {
      hostEl.textContent = text;
    } else if (opts.mountMd) {
      opts.mountMd(slot, hostEl, text);
    } else {
      setTaskRichMarkdown(hostEl, text, mdOpts);
    }
  };
  const addRow = (part: string, label: string, slot: string, text: string, extraValClass?: string): void => {
    const row = mkTaskEl(doc, 'div', 'imp-tasks-decision-row');
    row.dataset['part'] = part;
    const key = mkTaskEl(doc, 'div', 'imp-tasks-decision-key', label);
    const val = doc.createElement('div');
    val.className = extraValClass ? `imp-tasks-decision-val ${extraValClass}` : 'imp-tasks-decision-val';
    fill(slot, val, text);
    row.append(key, val);
    box.append(row);
  };

  const why = card.whyBlocked;
  const distinctQuestion = Boolean(card.question && (!why || card.question.trim() !== why.trim()));
  if (why) {
    addRow(
      'decision-why-blocked',
      'Why blocked',
      'decision:why',
      why,
      opts.embedded && !distinctQuestion ? 'imp-tasks-decision-question' : undefined,
    );
  }
  if (distinctQuestion) {
    addRow(
      'decision-question',
      'Decision',
      'decision',
      card.question,
      opts.embedded ? 'imp-tasks-decision-question' : undefined,
    );
  }
  if (card.recommendation) {
    addRow('decision-recommendation', 'Recommendation', 'decision:rec', card.recommendation);
  }
  return box;
}

/** Renders the shared plain-English diagnosis block for stalled/failed board cards and detail banners. */
export function renderTaskStallBox(
  doc: Document,
  diag: TaskStallDiagnosis,
  mdOpts: TaskMarkdownOptions,
  opts: {
    readonly embedded?: boolean;
    readonly showDetail?: boolean;
    readonly keepDetailOpen?: boolean;
  } = {},
): HTMLElement {
  const box = mkTaskEl(doc, 'div', 'imp-tasks-stall', undefined, 'stall-box');
  box.dataset['tone'] = diag.tone;
  box.dataset['stallKind'] = diag.kind;
  if (opts.embedded) box.dataset['embedded'] = 'true';

  const headline = mkTaskEl(doc, 'div', 'imp-tasks-stall-headline', diag.headline, 'stall-headline');
  box.append(headline);

  const rows = mkTaskEl(doc, 'div', 'imp-tasks-stall-rows');
  const addRow = (part: string, label: string, fill: (val: HTMLElement) => void, mono = false): void => {
    const row = mkTaskEl(doc, 'div', 'imp-tasks-stall-row');
    row.dataset['part'] = part;
    const key = mkTaskEl(doc, 'span', 'imp-tasks-stall-key', `${label}:`);
    const val = doc.createElement('span');
    val.className = mono ? 'imp-tasks-stall-val is-mono' : 'imp-tasks-stall-val';
    fill(val);
    row.append(key, makeTextNode(doc, ' '), val);
    rows.append(row);
  };

  if (diag.cause && diag.causeLabel) {
    addRow('stall-cause', diag.causeLabel, (val) => { val.textContent = diag.cause!; });
  }
  if (diag.conflicts) {
    addRow('stall-conflicts', 'Conflicts', (val) => { val.textContent = diag.conflicts!; }, true);
  }
  if (diag.actor && diag.actorStatusText) {
    addRow('stall-actor', diag.actorRole, (val) => {
      if (diag.actorState) val.dataset['actorState'] = diag.actorState;
      val.append(
        createTaskPrincipalNode(doc, diag.actor!, mdOpts),
        makeTextNode(doc, ` \u2014 ${diag.actorStatusText!}`),
      );
    });
  }
  if (diag.progress) {
    addRow('stall-progress', 'Progress', (val) => { setTaskInlineMarkdown(val, diag.progress!, mdOpts); });
  }
  if (rows.childNodes.length > 0) box.append(rows);

  const guide = mkTaskEl(doc, 'p', 'imp-tasks-stall-guide', diag.guidance, 'stall-guidance');
  box.append(guide);

  if (opts.showDetail && diag.detail) {
    const det = mkTaskEl(doc, 'details', 'imp-tasks-blocker-details', undefined, 'stall-details');
    det.open = Boolean(opts.keepDetailOpen);
    const sum = mkTaskEl(doc, 'summary', '', 'Full error & context');
    const pre = mkTaskEl(doc, 'pre', 'imp-tasks-blocker-pre', diag.detail);
    det.append(sum, pre);
    box.append(det);
  }

  return box;
}

/** Appends contextual 1-tap stalled/failed actions ordered around `diag.primaryAction`. */
export function appendTaskStallActions(
  doc: Document,
  row: HTMLElement,
  diag: TaskStallDiagnosis,
  opts: {
    readonly deferLabel: string;
    readonly deferDuration: string;
    readonly disabled: boolean;
    readonly onRetry: () => void;
    readonly onUnblock: () => void;
    readonly onPark: () => void;
    readonly onDefer: () => void;
    readonly onInspect?: () => void;
  },
): void {
  type StallAct = 'retry' | 'unblock' | 'inspect' | 'park' | 'defer';
  const order: readonly StallAct[] = diag.primaryAction === 'defer'
    ? ['defer', 'inspect', 'unblock', 'retry', 'park']
    : diag.primaryAction === 'inspect'
      ? ['inspect', 'unblock', 'retry', 'defer', 'park']
      : diag.primaryAction === 'unblock'
        ? ['unblock', 'retry', 'inspect', 'park', 'defer']
        : ['retry', 'unblock', 'inspect', 'park', 'defer'];
  for (const act of order) {
    if (act === 'retry' && !diag.canRetry) continue;
    if (act === 'unblock' && !diag.canUnblock) continue;
    if (act === 'inspect' && !opts.onInspect) continue;
    const isPrimary = act === diag.primaryAction;
    const variant: 'primary' | 'secondary' | 'outline' | 'ghost' = isPrimary
      ? 'primary'
      : act === 'inspect'
        ? 'outline'
        : act === 'retry' || act === 'unblock' || (act === 'defer' && !opts.onInspect)
          ? 'secondary'
          : 'ghost';
    const label = act === 'retry' ? 'Retry'
      : act === 'unblock' ? 'Unblock'
        : act === 'inspect' ? 'Details'
          : act === 'park' ? 'Park'
            : opts.deferLabel;
    const title = act === 'retry'
      ? (diag.actorState === 'working'
        ? 'Requeue task as Todo (a worker is still running)'
        : 'Requeue task as Todo for another attempt')
      : act === 'unblock'
        ? 'Return task to In progress'
        : act === 'inspect'
          ? 'Open full task context, errors, and thread'
          : act === 'park'
            ? 'Hold task as parked and remove from Needs You'
            : `Snooze from Needs You for ${opts.deferDuration}`;
    const onClick = act === 'retry' ? opts.onRetry
      : act === 'unblock' ? opts.onUnblock
        : act === 'inspect' ? opts.onInspect!
          : act === 'park' ? opts.onPark
            : opts.onDefer;
    const btn = createBtnEl(doc, label, {
      variant,
      disabled: act === 'inspect' ? false : opts.disabled,
      title,
      onClick,
    });
    btn.dataset['action'] = act;
    row.append(btn);
  }
}

export async function postTaskJson(
  client: Pick<ImpClient, 'fetch'>,
  method: 'POST' | 'PATCH',
  path: string,
  payload: Record<string, unknown>,
  storeId?: string,
  signal?: AbortSignal,
): Promise<unknown> {
  return requestTaskJson(client, method, path, payload, storeId, signal);
}

export async function fetchTaskDetail(
  client: Pick<ImpClient, 'fetch'>,
  taskId: string,
  storeId?: string,
  signal?: AbortSignal,
): Promise<TaskDetailPayload> {
  return (await requestTaskDetail(client, taskId, storeId, signal)).parsed;
}

export async function submitTaskDecisionOrUnblock(
  client: Pick<ImpClient, 'fetch'>,
  task: TaskRow,
  answer: string,
  storeId?: string,
  signal?: AbortSignal,
  outbox?: TasksOutboxState | null,
): Promise<TaskMutationResult> {
  const trimmed = answer.trim();
  if (!trimmed) throw new Error('Reply text cannot be empty');
  const base = { client, taskId: task.id, ...(outbox !== undefined ? { outbox } : {}), ...(storeId !== undefined ? { storeId } : {}), ...(signal ? { signal } : {}) };
  const d = task.decision;
  if (d) return submitTaskDecide({ ...base, input: { action: 'resolve', answer: trimmed, expected_version: task.version, ...(d.id ? { decision_id: d.id } : {}), ...(d.resume_status ? { resume_status: d.resume_status } : {}) } });
  const resume = task.status === 'blocked' || task.status === 'needs_decision';
  return submitTaskUpdate({ ...base, input: { expected_version: task.version, ...(resume ? { status: 'in_progress' } : {}), reply: trimmed } });
}

export async function deferTask(
  client: Pick<ImpClient, 'fetch'>,
  task: TaskRow,
  deferMs: number,
  storeId?: string,
  signal?: AbortSignal,
): Promise<void> {
  const windowMs = Number.isFinite(deferMs) && deferMs >= 60_000 ? Math.floor(deferMs) : DEFAULT_TASK_DEFER_MS;
  await postTaskJson(
    client,
    'PATCH',
    `${TASKS_LIST_PATH}/${encodeURIComponent(task.id)}`,
    { expected_version: task.version, deferred_until_ms: Date.now() + windowMs },
    storeId,
    signal,
  );
}

export async function resolveTaskProposal(
  client: Pick<ImpClient, 'fetch'>,
  proposalId: string,
  action: 'accept' | 'dismiss' | 'defer',
  storeId?: string,
  title?: string,
  signal?: AbortSignal,
  opts?: {
    readonly expectedVersion?: number;
    readonly memberIds?: readonly string[];
    readonly outbox?: TasksOutboxState | null;
    readonly deferredUntilMs?: number;
  },
): Promise<TaskMutationResult | undefined> {
  if (action === 'defer') {
    await postTaskJson(
      client,
      'POST',
      `${TASKS_PROPOSAL_RESOLVE_PREFIX}/${encodeURIComponent(proposalId)}/resolve`,
      {
        action,
        ...(opts?.expectedVersion !== undefined ? { expected_version: opts.expectedVersion } : {}),
        ...(typeof opts?.deferredUntilMs === 'number' ? { deferred_until_ms: opts.deferredUntilMs } : {}),
      },
      storeId,
      signal,
    );
    return undefined;
  }
  return submitTaskProposalResolve({
    client,
    ...(opts?.outbox !== undefined ? { outbox: opts.outbox } : {}),
    proposalId,
    input: {
      action,
      ...(title && title.trim() ? { title: title.trim() } : {}),
      ...(opts?.expectedVersion !== undefined ? { expected_version: opts.expectedVersion } : {}),
      ...(opts?.memberIds ? { member_ids: opts.memberIds } : {}),
    },
    ...(storeId !== undefined ? { storeId } : {}),
    ...(signal ? { signal } : {}),
  });
}

export type TaskRowPatcher = (cur: TaskRow, ver?: number) => TaskRow;
export interface TaskMutMeta {
  readonly pending: string;
  readonly done: string;
  readonly errorTitle: string;
  readonly tone?: ToastTone;
  readonly requireOnline: boolean;
  readonly patch?: TaskRowPatcher;
}
const NO_ATT = { attention: null, attention_reason: null } as const;
const TASK_ACT = {
  defer: ['Deferring', 'Deferred', 'defer', 1, 1],
  retry: ['Retrying', 'Retry requested for', 'retry', 0, 0],
  unblock: ['Unblocking', 'Unblocked', 'unblock', 0, 0],
  park: ['Parking', 'Parked', 'park', 1, 1],
  decide: ['Sending decision for', 'Decision sent for', 'send decision for', 0, 0],
  reply: ['Sending reply for', 'Reply sent for', 'send reply for', 0, 0],
  thread: ['Sending reply on', 'Reply sent on', 'send reply on', 0, 0],
  approve: ['Approving', 'Approved', 'approve', 0, 1],
  changes: ['Requesting changes on', 'Requested changes on', 'request changes on', 1, 1],
  accept: ['Accepting', 'Accepted', 'accept', 0, 1],
  reject: ['Rejecting', 'Rejected', 'reject', 1, 1],
  clearWait: ['Clearing wait on', 'Cleared wait on', 'clear wait on', 1, 1],
  unparent: ['Unparenting', 'Unparented', 'unparent', 1, 0],
  reopen: ['Reopening', 'Reopened', 'reopen', 0, 0],
  archive: ['Archiving', 'Archived', 'archive', 1, 0],
  title: ['Saving title for', 'Saved title for', 'save title for', 0, 1],
  addDep: ['Adding prerequisite', 'Added prerequisite', 'add prerequisite', 0, 0],
  unlink: ['Unlinking', 'Unlinked', 'unlink', 1, 0],
} as const;
export type TaskActKind = keyof typeof TASK_ACT;
const withStatus = (tags: readonly string[], s: TaskStatus, drop?: (g: string) => boolean): string[] =>
  [...tags.filter((g) => !g.startsWith('status:') && (!drop || !drop(g))), `status:${s}`];
const dropWaits = (r: TaskRow, rm: ReadonlySet<string>): Partial<TaskRow> =>
  r.waiting_on ? { waiting_on: r.waiting_on.filter((w) => !rm.has(canonicalWaitTarget(w))) } : {};
const patchStatus = (s: TaskStatus, at = Date.now()): TaskRowPatcher =>
  (r, v = r.version) => ({ ...r, status: s, version: v, updated_at: at, tags: withStatus(r.tags, s), ...(isTerminalStatus(s) ? NO_ATT : {}) });
export const isQueuedTaskRes = (res: unknown): boolean =>
  Boolean(res && typeof res === 'object' && (res as Record<string, unknown>)['queued'] === true);
export const canClearTaskStall = (t: TaskRow, stallKind?: string | null): boolean =>
  stallKind !== 'conflict_peeled' && !(t.waiting_on ?? []).some((w) => w.kind === 'external');
export const taskRmWait = (waits: readonly string[]): Record<string, unknown> =>
  waits.length > 0 ? { waiting_on: { remove: waits, reason: 'cleared' } } : {};
export function buildTaskAct(
  kind: TaskActKind, id: string, hasOutbox: boolean,
  o?: { readonly waits?: readonly string[]; readonly ms?: number; readonly clear?: boolean; readonly patch?: TaskRowPatcher },
): TaskMutMeta {
  const [p, d, e, neu, onl] = TASK_ACT[kind];
  const at = Date.now(), rm = o?.waits ? new Set(o.waits) : new Set<string>(), clear = Boolean(o?.clear);
  let patch = o?.patch;
  if (!patch) {
    if (kind === 'defer') patch = (r, v = r.version) => ({ ...r, version: v, updated_at: at, deferred_until_ms: at + (o?.ms ?? 0), ...NO_ATT });
    else if (kind === 'retry' || kind === 'unblock') {
      const s: TaskStatus = kind === 'retry' ? 'todo' : 'in_progress';
      patch = (r, v = r.version) => ({ ...r, status: s, version: v, updated_at: at, tags: withStatus(r.tags, s, (g) => g === 'circuit-open' || g === 'parked'), blocked_kind: null, blocked_reason: null, parked_reason: null, parked_stage: null, circuit_open: false, ...(r.blocker && r.blocker.category !== 'dependency' ? { blocker: null } : {}), ...(clear ? NO_ATT : {}) });
    } else if (kind === 'park') {
      patch = (r, v = r.version) => ({ ...r, status: 'blocked', blocked_kind: 'parked', version: v, updated_at: at, tags: [...withStatus(r.tags, 'blocked', (g) => g === 'parked'), 'parked'], ...(clear ? { blocker: null, ...NO_ATT } : {}) });
    } else if (kind === 'decide' || kind === 'reply') {
      patch = (r, v = r.version) => {
        const s = r.decision ? normalizeTaskStatus(r.decision.resume_status ?? 'in_progress') : (r.status === 'blocked' || r.status === 'needs_decision' ? 'in_progress' : r.status);
        return { ...r, status: s, version: v, updated_at: at, tags: withStatus(r.tags, s), ...(r.decision ? { decision: null } : {}), ...dropWaits(r, rm), ...NO_ATT };
      };
    } else if (kind === 'approve' || kind === 'changes') {
      const ok = kind === 'approve';
      patch = (r, v = r.version) => {
        const n = (r.review?.approvals ?? 0) + (ok ? 1 : 0);
        const s = ok ? (n >= (r.review?.required_approvals ?? 1) ? 'approved' : r.status) : (r.status === 'in_review' || r.status === 'approved' ? 'in_progress' : r.status);
        return { ...r, status: s, version: v, updated_at: at, tags: withStatus(r.tags, s), ...(r.review && ok ? { review: { ...r.review, approvals: n } } : {}), ...dropWaits(r, rm), ...NO_ATT };
      };
    } else if (kind === 'accept' || kind === 'reject') {
      const rej = kind === 'reject';
      patch = (r, v = r.version) => {
        const ft = r.tags.filter((g) => g.toLowerCase() !== 'triage');
        return { ...r, ...(rej ? { status: 'archived' as const, resolution: 'wontfix' as const, tags: withStatus(ft, 'archived') } : { tags: ft }), version: v, updated_at: at, ...dropWaits(r, rm), ...NO_ATT };
      };
    } else if (kind === 'clearWait') patch = (r, v = r.version) => ({ ...r, version: v, updated_at: at, ...dropWaits(r, rm), ...NO_ATT });
    else if (kind === 'reopen' || kind === 'archive') patch = patchStatus(kind === 'reopen' ? 'todo' : 'archived', at);
  }
  return { pending: `${p} ${id}\u2026`, done: `${d} ${id}`, errorTitle: `Could not ${e} ${id}`, ...(neu ? { tone: 'neutral' } : {}), requireOnline: Boolean(onl) || !hasOutbox, ...(patch ? { patch } : {}) };
}

function detailDrawerMode(win: Window | null): 'docked' | 'overlay' | 'sheet' {
  if (!win) return 'docked';
  if (win.innerWidth < 768) return 'sheet';
  if (win.innerWidth < 1120) return 'overlay';
  return 'docked';
}

export function mountTasksDetail(
  root: HTMLElement,
  ctx: WidgetContext,
  host?: TasksUiHost,
  options?: { readonly isStandaloneDrawer?: boolean; readonly onClose?: () => void },
): TasksDetailHandle {
  ensureTasksComponents();
  const doc = root.ownerDocument;
  const ac = new AbortController();
  const sig = AbortSignal.any([ctx.signal, ac.signal]);
  const { client, outboxState, syncSig, getCache, getStoreId, isOffline, getViewer, getScope, updateTask, patchTaskApi, toasts: detailToasts, warnOffline, readMutErr, settleMutErr } = createTasksWidgetEnv(ctx, host, sig, doc);
  const hasOb = Boolean(outboxState);
  const mkEl = <K extends keyof HTMLElementTagNameMap>(tag: K, cls?: string, text?: string, part?: string) => mkTaskEl(doc, tag, cls, text, part);
  const act = (k: TaskActKind, id: string, o?: Parameters<typeof buildTaskAct>[3]): TaskMutMeta => buildTaskAct(k, id, hasOb, o);
  const getDeferMs = (): number => {
    const raw = host?.getSetting?.('plugins.tasks.sla.default_defer_ms');
    return typeof raw === 'number' && Number.isFinite(raw) && raw >= 60_000 ? raw : DEFAULT_TASK_DEFER_MS;
  };

  if (!options?.isStandaloneDrawer) {
    mountedDetailCount.value = mountedDetailCount.peek() + 1;
  }

  const navigateRoute = (args: Record<string, string>): void => {
    if (host?.navigate) {
      host.navigate(args);
    } else {
      void ctx.dispatch('workbench.navigate', args);
    }
  };
  const navigateParams = (patch: Record<string, string>): void => {
    navigateRoute({ view: 'tasks', ...patch });
  };

  const closeDetail = (): void => {
    if (options?.onClose) options.onClose();
    else navigateParams({ task: '' });
  };

  // List-detail `<imp-drawer side="end" pin="docked">` keeps `.imp-tasks-detail` as the single
  // bounded scroller inside Workbench's split/drawer-trail/nav-stack pane (zero double scrim/scroll).
  const drawer = doc.createElement('imp-drawer') as ImpDrawer;
  drawer.className = 'imp-tasks-detail-drawer';
  drawer.setAttribute('side', 'end');
  drawer.setAttribute('pin', 'docked');
  drawer.setAttribute('dismissible', 'true');
  drawer.setAttribute('aria-label', 'Task detail drawer');
  drawer.dataset['drawerMode'] = detailDrawerMode(doc.defaultView);
  drawer.setAttribute('open', '');
  drawer.addEventListener('imp-close', (ev) => {
    if (ev.target !== drawer) return;
    if (!sig.aborted && currentTaskId) closeDetail();
  }, { signal: sig });
  if (doc.defaultView) {
    const win = doc.defaultView;
    win.addEventListener('resize', () => {
      const m = detailDrawerMode(win);
      if (drawer.dataset['drawerMode'] !== m) drawer.dataset['drawerMode'] = m;
    }, { signal: sig });
  }

  const shell = mkEl('section', 'imp-tasks-detail');
  shell.setAttribute('aria-label', 'Task detail');
  shell.setAttribute('data-part', 'scroll');
  shell.tabIndex = 0;
  drawer.append(shell);
  root.replaceChildren(drawer);

  const rawInitTask = ctx.params.peek()['task'];
  let currentTaskId = typeof rawInitTask === 'string' ? rawInitTask.trim() : '';
  let baseDetail: TaskDetailPayload | null = null;
  let baseRaw: JsonValue | undefined;
  let baseEtag: string | null = null;
  let baseIsSeed = false;
  let basePatchedAtGen = 0;
  let detail: TaskDetailPayload | null = null;
  let pendingStatus: PendingStatus | null = null;
  let offlineUncached = false;
  let notFound = false;
  let loading = false;
  let skeletonReady = false;
  let skeletonTimer: ReturnType<typeof setTimeout> | null = null;
  let errorMsg: string | null = null;
  let detailScopeGen = 0;
  let detailMutSeq = 0;
  let detailMutGen = 0;
  interface PendingDetailPatch {
    readonly token: number;
    readonly gen: number;
    readonly pending: boolean;
    readonly patch: (cur: TaskDetailPayload) => TaskDetailPayload;
  }
  const pendingDetailPatches = new Map<string, PendingDetailPatch>();
  const inFlightDetailTasks = new Map<string, number>();
  const recomputeDetail = (): void => {
    const pp = currentTaskId && baseDetail ? pendingDetailPatches.get(currentTaskId) : undefined;
    const patched = pp && baseDetail ? pp.patch(baseDetail) : baseDetail;
    const projected = applyTaskDetailOutboxOverlay(currentTaskId, patched, peekTasksOutbox(outboxState), getStoreId());
    detail = projected.detail;
    pendingStatus = projected.pendingStatus;
  };
  let mutating = false;
  const syncMutating = (): void => { mutating = currentTaskId.length > 0 && inFlightDetailTasks.has(currentTaskId); };
  let reqAc: AbortController | null = null;
  let reqPromise: Promise<void> | null = null;
  let reqKey: string | null = null;
  const hasDeltaFilter = typeof host?.subscribeStoreDelta === 'function';
  const detailMinIntervalMs = Math.max(
    0,
    host?.minRefreshIntervalMs ?? (hasDeltaFilter ? 1_200 : 0),
  );
  let reqSeq = -1;
  let reqDeltaGen = -1;
  let relevantDeltaGen = 0;
  let reqMutGen = -1;
  let pendingReload = false;
  let pendingBypassEtag = false;
  let pendingReloadWaiters: Array<() => void> = [];
  const flushPendingReloadWaiters = (): void => {
    if (pendingReloadWaiters.length === 0) return;
    const waiters = pendingReloadWaiters;
    pendingReloadWaiters = [];
    for (const resolve of waiters) resolve();
  };
  const draftsByTask = new Map<string, { readonly thread: string; readonly decision: string }>();
  const initSyncSnap = syncSig?.peek() ?? null;
  const syncTracker = createTasksSyncTracker(initSyncSnap);
  let lastScopeKey = getScope(initSyncSnap?.storeId).key;
  let seqTimer: ReturnType<typeof setTimeout> | null = null;
  let lastSeqLoadAt = 0;
  let hiddenDetailDirty = false;
  let lastShellKey = '';
  let lastThreadKey = '';
  let lastEmittedTargetKey = '';
  let renderedTaskId = '';
  let deferredRender = false;
  let touchActive = false;
  let touchDeferredRender = false;
  let touchTimer: ReturnType<typeof setTimeout> | null = null;
  let editingTitle = false;
  let showFullThread = false;
  let replyMode: 'reply' | 'changes' = 'reply';
  let decisionDraft = '';
  let activeThreadId: string | null = null;
  let activeThreadChannel = 'main';
  let currentProfileCtx: TaskProfileContext = {};
  let ageEls: Array<{ readonly el: HTMLElement; readonly ts: number }> = [];
  let threadAgeEls: Array<{ readonly el: HTMLElement; readonly ts: number }> = [];
  let mdCache = new Map<string, ImpMarkdown>();
  const mdCacheByTask = new Map<string, Map<string, ImpMarkdown>>();
  const setBounded = <V,>(m: Map<string, V>, k: string, v: V): void => {
    m.delete(k); m.set(k, v);
    while (m.size > TASKS_DETAIL_LRU_MAX) {
      const first = m.keys().next().value;
      if (first === undefined) break;
      m.delete(first);
    }
  };
  const saveTaskMdCache = (id: string, m: Map<string, ImpMarkdown>): void => { if (id && m.size) setBounded(mdCacheByTask, id, m); };
  const clearMdCaches = (): void => { mdCache.clear(); mdCacheByTask.clear(); };
  const reconcileChildren = (parent: HTMLElement, desired: readonly Node[]): void => {
    const keep = new Set<Node>(desired);
    for (let i = 0; i < desired.length; i += 1) {
      const node = desired[i]!;
      let cur = parent.childNodes[i] ?? null;
      if (node.parentNode === parent) {
        while (cur && !keep.has(cur)) {
          parent.removeChild(cur);
          cur = parent.childNodes[i] ?? null;
        }
      }
      if (cur === node) continue;
      // Insert new nodes before removing the displaced node so scroll height never drops mid-swap.
      parent.insertBefore(node, cur);
      if (cur && !keep.has(cur)) parent.removeChild(cur);
    }
    while (parent.childNodes.length > desired.length) {
      parent.removeChild(parent.childNodes[parent.childNodes.length - 1]!);
    }
  };
  interface CachedThreadRow {
    readonly key: string;
    readonly el: HTMLElement;
    readonly ageEl: HTMLElement;
    readonly ts: number;
    readonly md: ImpMarkdown;
  }
  const threadRowCache = new Map<string, CachedThreadRow>();

  const emitTaskTarget = (taskId: string, threadId: string | null): void => {
    if (options?.isStandaloneDrawer) return;
    const key = `${taskId}\0${threadId ?? ''}`;
    if (key === lastEmittedTargetKey) return;
    lastEmittedTargetKey = key;
    root.dispatchEvent(
      new CustomEvent(WORKBENCH_TASK_TARGET_EVENT, {
        bubbles: true,
        detail: { taskId, threadId, signal: sig },
      }),
    );
  };

  const refreshAgeEls = (): void => {
    for (const { el, ts } of ageEls) {
      const nextAge = formatRelativeAge(ts);
      if (el.textContent !== nextAge) el.textContent = nextAge;
    }
    for (const { el, ts } of threadAgeEls) {
      const nextAge = formatRelativeAge(ts);
      if (el.textContent !== nextAge) el.textContent = nextAge;
    }
  };

  const mdOpts: TaskMarkdownOptions = {
    onOpenProfile: (target) => navigateTaskProfile(ctx, host, target),
    getProfileContext: () => currentProfileCtx,
    getViewerHandle: getViewer,
    signal: sig,
  };

  const storeReader = createTaskStoreOverlayReader(ctx, host, sig, () => {
    if (detail) render();
  });

  // Persistent <imp-select> controls preserve identity/focus across SSE refreshes
  // and always read the latest `detail.task` (including expected_version) on commit.
  const mkSel = (field: string, ph: string, opts: readonly SelectOption[], onChange: (cur: TaskRow, val: string) => void): ImpSelect => {
    const s = doc.createElement('imp-select') as ImpSelect;
    s.className = 'imp-tasks-select'; s.size = 'sm'; s.placeholder = ph;
    s.dataset['taskField'] = field; s.setAttribute('aria-label', `Task ${field}`); s.options = opts;
    s.addEventListener('imp-change', () => { const c = detail?.task; if (c) onChange(c, s.value); }, { signal: sig });
    return s;
  };
  const updMeta = (id: string, pending: string, done: string, patch: TaskRowPatcher): DetailMutationOpts =>
    ({ requireOnline: !hasOb, pending, done, errorTitle: `Could not update ${id}`, patch });
  const statusSel = mkSel('status', 'Status', TASK_STATUS_OPTIONS, (c, v) => {
    const ns = v as TaskStatus;
    if (ns !== c.status) void runMutation(() => updateTask(c.id, { expected_version: c.version, status: ns }), updMeta(c.id, `Updating ${c.id} status\u2026`, `Updated ${c.id} to ${ns.replace(/_/g, ' ')}`, patchStatus(ns)));
  });
  const prioSel = mkSel('priority', 'P0', TASK_PRIORITY_OPTIONS, (c, v) => {
    const np = Number(v), at = Date.now();
    if (Number.isFinite(np) && np !== c.priority) void runMutation(() => updateTask(c.id, { expected_version: c.version, priority: np }), updMeta(c.id, `Updating ${c.id} priority\u2026`, `Set ${c.id} to P${np}`, (r) => ({ ...r, priority: np, updated_at: at })));
  });

  // Persistent header, footer, and add-dep chrome avoid disconnecting <imp-select> and
  // rebuilding <imp-button> SVG overlays/drivables on warm in-place task-to-task swaps.
  const headEl = mkEl('header', 'imp-tasks-detail-head');
  const headTopEl = mkEl('div', 'imp-tasks-detail-head-top');
  const idEl = mkEl('code', 'imp-tasks-id');
  idEl.title = 'Click to copy task ID';
  idEl.addEventListener('click', () => {
    const id = detail?.task.id;
    if (id) void doc.defaultView?.navigator?.clipboard?.writeText?.(id).catch(() => {});
  }, { signal: sig });
  const badgesEl = mkEl('div', 'imp-tasks-badges');
  const closeBtn = createBtnEl(doc, 'Close', {
    variant: 'ghost',
    title: 'Close detail (Escape)',
    onClick: closeDetail,
  });
  closeBtn.dataset['action'] = 'close-detail';
  headTopEl.append(idEl, badgesEl, closeBtn);
  const controlsEl = mkEl('div', 'imp-tasks-detail-controls');
  const focusExploreBtn = createBtnEl(doc, 'Focus in Explore', {
    variant: 'outline',
    onClick: () => {
      const cur = detail?.task;
      if (cur) navigateParams({ tab: 'explore', focus: cur.id });
    },
  });
  let cachedDeferBtn: ImpButton | null = null;
  let cachedDeferLabel = '';
  const getDeferBtn = (label: string, dur: string, disabled: boolean): ImpButton => {
    if (!cachedDeferBtn || cachedDeferLabel !== label) {
      cachedDeferLabel = label;
      cachedDeferBtn = createBtnEl(doc, label, {
        variant: 'ghost',
        onClick: () => {
          const cur = detail?.task;
          if (!cur) return;
          const ms = getDeferMs();
          void runMutation(() => deferTask(client, cur, ms, getStoreId(), sig), act('defer', cur.id, { ms }));
        },
      });
    }
    cachedDeferBtn.disabled = disabled;
    cachedDeferBtn.title = `Snooze from Needs You for ${dur}`;
    return cachedDeferBtn;
  };
  const makeMutBtn = (
    label: string,
    variant: 'primary' | 'secondary' | 'ghost',
    patch: TaskUpdateInput,
    mkOpts?: (c: TaskRow) => DetailMutationOpts,
  ): ImpButton =>
    createBtnEl(doc, label, {
      variant,
      onClick: () => {
        const c = detail?.task;
        if (c) void runMutation(() => updateTask(c.id, { ...patch, expected_version: c.version }), mkOpts?.(c));
      },
    });
  const unparentOpts = (c: TaskRow): DetailMutationOpts => ({
    ...act('unparent', c.id),
    patchDetail: (d) => ({ ...d, ancestors: [], task: { ...d.task, parent_id: null, updated_at: Date.now() } }),
  });
  const unparentBtn = makeMutBtn('Unparent', 'ghost', { parent_id: '' }, unparentOpts);
  const ungroupBtn = makeMutBtn('Ungroup', 'ghost', { parent_id: '' }, unparentOpts);
  const addDepForm = mkEl('form', 'imp-tasks-reply-form');
  const addDepInput = doc.createElement('input');
  addDepInput.type = 'text';
  addDepInput.className = 'imp-tasks-input';
  addDepInput.placeholder = 'Add prerequisite task ID…';
  const addDepBtn = createBtnEl(doc, 'Add', {
    variant: 'outline',
    onClick: () => addDepForm.requestSubmit(),
  });
  addDepForm.addEventListener('submit', (ev) => {
    ev.preventDefault();
    const cur = detail?.task;
    const depId = addDepInput.value.trim();
    if (!cur || !depId) return;
    void runMutation(() => updateTask(cur.id, { add_depends_on: [depId], expected_version: cur.version }), act('addDep', depId, {
      patch: (r) => ({ ...r, updated_at: Date.now(), depends_on: r.depends_on.includes(depId) ? r.depends_on : [...r.depends_on, depId] }),
    }));
  }, { signal: sig });
  addDepForm.append(addDepInput, addDepBtn);
  const footerEl = mkEl('footer', 'imp-tasks-detail-footer');
  const markDoneBtn = makeMutBtn('Mark Done', 'primary', { status: 'done' }, (c) => updMeta(c.id, `Marking ${c.id} done\u2026`, `Marked ${c.id} done`, patchStatus('done')));
  const reopenBtn = makeMutBtn('Reopen', 'secondary', { status: 'todo' }, (c) => act('reopen', c.id));
  const archiveBtn = makeMutBtn('Archive', 'ghost', { status: 'archived' }, (c) => act('archive', c.id));
  let renderedHeadShape = '';

  // Persistent inline discussion section keeps message rows, draft input, and focus stable
  // across live SSE updates (and supports lazy 0:1 thread creation on first send).
  const threadSec = mkEl('section', 'imp-tasks-detail-section imp-tasks-thread', undefined, 'thread');
  const threadHead = mkEl('div', 'imp-tasks-section-head');
  const threadLbl = mkEl('h3', 'imp-tasks-section-label');
  const threadActs = mkEl('div', 'imp-tasks-chip-row');
  const threadScopeBtn = createBtnEl(doc, 'Show full thread', {
    variant: 'ghost',
    action: 'toggle-thread-scope',
    onClick: () => {
      showFullThread = !showFullThread;
      render();
    },
  });
  threadScopeBtn.hidden = true;
  const threadOpenBtn = createBtnEl(doc, 'Open in Chat', {
    variant: 'ghost',
    action: 'open-thread-chat',
    onClick: () => {
      if (!activeThreadId) return;
      navigateRoute({ view: 'chat', channel: activeThreadChannel, thread: activeThreadId });
    },
  });
  threadOpenBtn.hidden = true;
  threadActs.append(threadScopeBtn, threadOpenBtn);
  threadHead.append(threadLbl, threadActs);
  const threadEmpty = mkEl('p', 'imp-tasks-thread-empty', undefined, 'thread-empty');
  const threadSeedSlot = mkEl('div', 'imp-tasks-detail-seed-slot', undefined, 'seed-slot');
  threadSeedSlot.dataset['seedKind'] = 'thread';
  threadSeedSlot.dataset['state'] = 'quiet';
  threadSeedSlot.setAttribute('aria-hidden', 'true');
  threadSeedSlot.hidden = true;
  const threadList = mkEl('div', 'imp-tasks-thread-list', undefined, 'thread-list');
  const threadForm = mkEl('form', 'imp-tasks-reply-form');
  const threadInput = doc.createElement('input');
  threadInput.type = 'text';
  threadInput.className = 'imp-tasks-input';
  threadInput.dataset['part'] = 'thread-reply';
  threadInput.placeholder = 'Start task discussion…';
  threadInput.setAttribute('aria-label', 'Reply on task thread');
  const threadSendBtn = createBtnEl(doc, 'Send', {
    variant: 'secondary',
    action: 'send-thread-reply',
    onClick: () => threadForm.requestSubmit(),
  });
  threadForm.addEventListener(
    'submit',
    (ev) => {
      ev.preventDefault();
      const cur = detail?.task;
      const val = threadInput.value.trim();
      if (!cur || !val) return;
      void runMutation(async () => {
        const res = await updateTask(cur.id, { reply: val });
        threadInput.value = '';
        const saved = draftsByTask.get(cur.id);
        if (saved) {
          if (saved.decision) draftsByTask.set(cur.id, { thread: '', decision: saved.decision });
          else draftsByTask.delete(cur.id);
        }
        if (shouldSuppressAutoFocus(doc.defaultView)) threadInput.blur();
        return res;
      }, act('thread', cur.id));
    },
    { signal: sig },
  );
  threadForm.append(threadInput, threadSendBtn);
  threadSec.append(threadHead, threadEmpty, threadSeedSlot, threadList, threadForm);

  const saveTaskDraft = (taskId: string): void => {
    if (!taskId) return;
    const liveDec = shell.querySelector<HTMLInputElement>('[data-part="decision-reply"]');
    const dec = liveDec ? liveDec.value : decisionDraft;
    const thr = threadInput.value;
    draftsByTask.delete(taskId);
    if (!thr && !dec) return;
    setBounded(draftsByTask, taskId, { thread: thr, decision: dec });
  };

  const resetThreadDom = (restoreTaskId?: string): void => {
    threadRowCache.clear();
    threadAgeEls = [];
    if (threadList.childNodes.length > 0) threadList.replaceChildren();
    if (threadSeedSlot.childNodes.length > 0) threadSeedSlot.replaceChildren();
    threadSeedSlot.dataset['state'] = 'quiet';
    threadSeedSlot.hidden = true;
    const saved = restoreTaskId ? draftsByTask.get(restoreTaskId) : undefined;
    threadInput.value = saved?.thread ?? '';
    decisionDraft = saved?.decision ?? '';
    activeThreadId = null;
    activeThreadChannel = 'main';
    lastThreadKey = '';
  };

  const fillSeedSlot = (slot: HTMLElement, ready: boolean): void => {
    slot.dataset['state'] = ready ? 'skeleton' : 'quiet';
    if (!ready) {
      if (slot.childNodes.length > 0) slot.replaceChildren();
      return;
    }
    if (slot.childNodes.length === 0) {
      slot.append(createTasksSkeletonEl(doc, 'rect'));
    }
  };

  const makeSeedSlot = (kind: 'body' | 'timeline'): HTMLElement => {
    const slot = mkEl('div', 'imp-tasks-detail-seed-slot', undefined, 'seed-slot');
    slot.dataset['seedKind'] = kind;
    slot.setAttribute('aria-hidden', 'true');
    fillSeedSlot(slot, skeletonReady);
    return slot;
  };

  const fillDetailLoadingSlot = (slot: HTMLElement, ready: boolean): void => {
    slot.dataset['state'] = ready ? 'skeleton' : 'quiet';
    if (!ready) {
      if (slot.childNodes.length > 0) slot.replaceChildren();
      return;
    }
    if (slot.childNodes.length === 0) {
      slot.append(
        createTasksSkeletonEl(doc, 'rect', { slot: 'head' }),
        createTasksSkeletonEl(doc, 'rect', { slot: 'meta' }),
        createTasksSkeletonEl(doc, 'rect', { slot: 'body' }),
      );
    }
  };

  const clearSkeletonTimer = (): void => {
    if (skeletonTimer !== null) {
      clearTimeout(skeletonTimer);
      skeletonTimer = null;
    }
    skeletonReady = false;
  };

  const syncSkeletonTimer = (active: boolean): void => {
    if (!active) {
      clearSkeletonTimer();
      return;
    }
    if (skeletonReady || skeletonTimer !== null || sig.aborted) return;
    skeletonTimer = setTimeout(() => {
      skeletonTimer = null;
      if (sig.aborted || !loading) return;
      skeletonReady = true;
      const coldSlot = shell.querySelector<HTMLElement>('.imp-tasks-detail-loading');
      if (coldSlot && !detail) {
        shell.dataset['loadState'] = 'skeleton';
        fillDetailLoadingSlot(coldSlot, true);
        return;
      }
      if (baseIsSeed && detail) {
        for (const slot of shell.querySelectorAll<HTMLElement>('.imp-tasks-detail-seed-slot')) {
          if (!slot.hidden) fillSeedSlot(slot, true);
        }
      }
    }, TASKS_LOADING_DELAY_MS);
  };

  const syncThreadSection = (
    curDetail: TaskDetailPayload,
    profileSig: string,
    viewer: string | undefined,
    threadKey: string,
    threadMsgs: NonNullable<TaskDetailPayload['thread']>,
    seedPending = false,
  ): void => {
    const t = curDetail.task;
    const threadId = curDetail.discussion_thread_id
      ?? curDetail.thread_id
      ?? resolveTaskDiscussionThreadId(t);
    const threadChannel = curDetail.thread_channel?.trim() || t.channel?.trim() || 'main';
    activeThreadId = threadId;
    activeThreadChannel = threadChannel;
    if (threadKey === lastThreadKey) return;
    lastThreadKey = threadKey;

    const shared = curDetail.shared_thread === true;
    const originIds = t.origins.map((o) => o.id);
    const scoped = scopeTaskThreadMessages(threadMsgs, {
      taskId: t.id,
      threadId,
      originMessageId: t.origin_message_id,
      originIds,
      sharedThread: shared,
    });
    const canToggleScope = scoped.length < threadMsgs.length;
    const shown = showFullThread || !canToggleScope ? threadMsgs : scoped;

    if (threadId) threadSec.dataset['threadId'] = threadId;
    else delete threadSec.dataset['threadId'];
    threadSec.dataset['shared'] = shared ? 'true' : 'false';
    const nextLbl = seedPending && shown.length === 0 ? 'Discussion' : `Discussion (${shown.length})`;
    if (threadLbl.textContent !== nextLbl) threadLbl.textContent = nextLbl;

    threadScopeBtn.hidden = !canToggleScope;
    if (canToggleScope) {
      const scopeText = showFullThread ? 'Scope to task' : `Show full thread (${threadMsgs.length})`;
      if (threadScopeBtn.textContent !== scopeText) threadScopeBtn.textContent = scopeText;
    }
    threadOpenBtn.hidden = !threadId;

    if (shown.length === 0 && seedPending) {
      threadEmpty.hidden = true;
      threadSeedSlot.hidden = false;
      fillSeedSlot(threadSeedSlot, skeletonReady);
    } else if (shown.length === 0) {
      threadSeedSlot.hidden = true;
      fillSeedSlot(threadSeedSlot, false);
      const emptyText = threadMsgs.length > 0
        ? 'No messages scoped to this task yet.'
        : threadId
          ? 'No messages in this thread yet.'
          : 'No discussion yet. Send a reply to start a shared thread.';
      if (threadEmpty.textContent !== emptyText) threadEmpty.textContent = emptyText;
      threadEmpty.hidden = false;
    } else {
      threadSeedSlot.hidden = true;
      fillSeedSlot(threadSeedSlot, false);
      threadEmpty.hidden = true;
    }

    const desired: HTMLElement[] = [];
    const seenIds = new Set<string>();
    const nextAges: Array<{ readonly el: HTMLElement; readonly ts: number }> = [];
    for (const msg of shown) {
      seenIds.add(msg.id);
      const isScopedHit = shared && msg.node_id === t.id;
      const rowKey = JSON.stringify([
        msg.author,
        msg.body,
        msg.node_id ?? '',
        msg.created_at,
        msg.waiting_on,
        isScopedHit,
        profileSig,
        viewer ?? '',
      ]);
      const prev = threadRowCache.get(msg.id);
      if (prev && prev.key === rowKey) {
        if (prev.ts > 0) {
          const nextAge = formatRelativeAge(prev.ts);
          if (prev.ageEl.textContent !== nextAge) prev.ageEl.textContent = nextAge;
          nextAges.push({ el: prev.ageEl, ts: prev.ts });
        }
        desired.push(prev.el);
        continue;
      }
      const mRow = prev?.el ?? doc.createElement('div');
      mRow.className = 'imp-tasks-thread-msg';
      mRow.dataset['msgId'] = msg.id;
      if (isScopedHit) mRow.dataset['scoped'] = 'true';
      else delete mRow.dataset['scoped'];
      const mHead = mkEl('div', 'imp-tasks-thread-msg-head');
      const mMeta = mkEl('div', 'imp-tasks-chip-row');
      mMeta.append(createTaskPrincipalNode(doc, msg.author, mdOpts));
      for (const w of msg.waiting_on) {
        mMeta.append(createTaskWaitingBadge(doc, w, mdOpts));
      }
      const age = mkEl('span', 'imp-tasks-age', formatRelativeAge(msg.created_at));
      if (msg.created_at > 0) nextAges.push({ el: age, ts: msg.created_at });
      mHead.append(mMeta, age);
      const mBody = mkEl('div', 'imp-tasks-thread-msg-body');
      const md = setTaskBlockMarkdown(mBody, msg.body, mdOpts, prev?.md);
      mRow.replaceChildren(mHead, mBody);
      threadRowCache.set(msg.id, { key: rowKey, el: mRow, ageEl: age, ts: msg.created_at, md });
      desired.push(mRow);
    }
    for (const id of [...threadRowCache.keys()]) {
      if (!seenIds.has(id)) threadRowCache.delete(id);
    }
    const desiredSet = new Set<Node>(desired);
    for (const child of Array.from(threadList.childNodes)) {
      if (!desiredSet.has(child)) threadList.removeChild(child);
    }
    for (let i = 0; i < desired.length; i += 1) {
      const want = desired[i]!;
      const curNode = threadList.childNodes[i] ?? null;
      if (curNode !== want) threadList.insertBefore(want, curNode);
    }
    threadAgeEls = nextAges;

    const nextPh = threadId ? 'Reply on task thread…' : 'Start task discussion…';
    if (threadInput.placeholder !== nextPh) threadInput.placeholder = nextPh;
    threadInput.disabled = mutating;
    threadSendBtn.disabled = mutating;
  };

  const render = (): void => {
    const viewer = getViewer();
    let principals: ResolvedTaskPrincipals | null = null;
    let profileSig = '';
    if (detail) {
      storeReader.ensureHydrated([detail.task.id]);
      principals = resolveTaskPrincipals(detail.task, storeReader.readOverlay(detail.task.id));
      currentProfileCtx = collectTaskProfileContext({
        viewerHandle: viewer,
        actors: storeReader.getActors(),
        tasks: [detail.task, ...detail.ancestors, ...detail.children],
        timeline: detail.timeline,
        lookupKind: (h) => storeReader.lookupKind(h),
      });
      const probes = new Set<string>();
      collectTaskProbeHandles(detail.task, principals, probes);
      for (const ev of detail.timeline) {
        const acClean = ev.actor.trim().replace(/^@+/, '');
        if (acClean && !acClean.includes(':')) probes.add(acClean);
        addTextProbeHandles(ev.summary, probes);
      }
      for (const msg of [...(detail.thread ?? []), ...(detail.activity_thread ?? [])]) {
        const auClean = msg.author.trim().replace(/^@+/, '');
        if (auClean && !auClean.includes(':')) probes.add(auClean);
        addTextProbeHandles(msg.body, probes);
      }
      for (const rel of [...detail.ancestors, ...detail.children]) {
        addTextProbeHandles(rel.title, probes);
      }
      for (const rel of [...(detail.related ?? []), ...(detail.unblocks ?? [])]) {
        addTextProbeHandles(rel.title, probes);
      }
      for (const rv of detail.review_history ?? []) {
        const rvClean = rv.reviewer.trim().replace(/^@+/, '');
        if (rvClean && !rvClean.includes(':')) probes.add(rvClean);
        addTextProbeHandles(rv.comment, probes);
      }
      const probeEdges = detail.edges ?? detail.task.edges;
      if (probeEdges) {
        for (const raw of [...probeEdges.assigned_to, ...probeEdges.review_by]) {
          const clean = raw.trim().replace(/^@+/, '');
          if (clean && !clean.includes(':')) probes.add(clean);
        }
      }
      profileSig = scopedTaskProfileSig(currentProfileCtx, probes);
    } else {
      currentProfileCtx = { viewerHandle: viewer };
    }
    const detailOverlayBody = detail ? (storeReader.readOverlay(detail.task.id)?.body ?? null) : null;
    const deferMs = getDeferMs();
    const deferDur = formatTaskCompactDuration(deferMs);
    const deferLabel = `Defer ${deferDur}`;
    const detailBlocker = detail
      ? resolveTaskBlocker(detail.task, {
        viewerHandle: viewer,
        includeDetail: true,
        overlayBody: detailOverlayBody,
      })
      : null;
    const detailAtt = detail
      ? resolveTaskAttention(detail.task, {
        ...(viewer ? { viewerHandle: viewer } : {}),
        unblocksCount: detail.readiness_unblocks_count || detail.task.unblocks_count || 0,
      })
      : null;
    const detailStall = detail && detailAtt?.reason === 'stalled'
      ? resolveTaskStallDiagnosis(detail.task, detailAtt, {
        deferMs,
        includeDetail: true,
        overlayBody: detailOverlayBody,
      })
      : null;
    const resolvedThreadId = detail
      ? (detail.discussion_thread_id ?? detail.thread_id ?? resolveTaskDiscussionThreadId(detail.task))
      : null;
    const resolvedThreadChannel = detail
      ? (detail.thread_channel?.trim() || detail.task.channel?.trim() || 'main')
      : 'main';
    emitTaskTarget(currentTaskId, resolvedThreadId);
    const detailShell = detail
      ? {
        ...detail,
        thread: undefined,
        thread_id: undefined,
        discussion_thread_id: undefined,
        thread_channel: undefined,
        shared_thread: undefined,
      }
      : null;
    const waitingCold = Boolean(currentTaskId) && loading && !detail;
    const seedPending = Boolean(detail) && baseIsSeed && loading;
    syncSkeletonTimer(waitingCold || seedPending);
    const loadState = !currentTaskId
      ? 'empty'
      : resolveTasksLoadState({
        waitingUncached: waitingCold,
        skeletonReady,
        offlineUncached,
        hasError: errorMsg !== null,
        hasLoadedData: detail !== null,
        hasItems: detail !== null,
        isEmpty: detail === null,
      });
    shell.dataset['loadState'] = loadState;
    if (detail && baseIsSeed) shell.dataset['seeded'] = 'true';
    else delete shell.dataset['seeded'];
    if (waitingCold || seedPending) shell.setAttribute('aria-busy', 'true');
    else shell.removeAttribute('aria-busy');
    const shellKey = JSON.stringify([
      currentTaskId,
      waitingCold,
      seedPending,
      offlineUncached && !detail,
      pendingStatus,
      errorMsg,
      mutating,
      editingTitle,
      replyMode,
      viewer ?? '',
      profileSig,
      principals,
      detailBlocker,
      detailStall,
      deferLabel,
      detailShell,
    ]);
    const threadKey = detail
      ? JSON.stringify([
        currentTaskId,
        seedPending,
        showFullThread,
        mutating,
        viewer ?? '',
        profileSig,
        resolvedThreadId,
        resolvedThreadChannel,
        detail.shared_thread === true,
        detail.task.origin_message_id ?? '',
        detail.task.origins.map((o) => o.id),
        detail.thread ?? [],
      ])
      : '';
    const sameTask = currentTaskId.length > 0 && currentTaskId === renderedTaskId;
    if (shellKey === lastShellKey) {
      if (waitingCold) {
        const coldSlot = shell.querySelector<HTMLElement>('.imp-tasks-detail-loading');
        if (coldSlot) fillDetailLoadingSlot(coldSlot, skeletonReady);
      } else if (sameTask && detail && threadKey !== lastThreadKey && threadSec.parentNode) {
        if (touchActive && !mutating) {
          touchDeferredRender = true;
          return;
        }
        const keepTop = shell.scrollTop || 0;
        syncThreadSection(detail, profileSig, viewer, threadKey, detail.thread ?? [], seedPending);
        flushTaskMarkdown(threadSec);
        if (keepTop > 0 && shell.scrollTop !== keepTop) shell.scrollTop = keepTop;
      }
      refreshAgeEls();
      return;
    }
    if (sameTask && detail && !mutating) {
      if (deferOnOpenSelect(shell, sig, () => deferredRender, (v) => { deferredRender = v; }, render)) return;
      if (touchActive && !editingTitle && !errorMsg) {
        touchDeferredRender = true;
        return;
      }
    }
    deferredRender = false;
    touchDeferredRender = false;
    const prevScrollTop = sameTask ? (shell.scrollTop || 0) : 0;
    const prevHist = sameTask ? (shell.querySelector('.imp-tasks-collapsible') as HTMLDetailsElement | null) : null;
    const keepHistOpen = Boolean(prevHist?.open);
    const prevBlockerDet = sameTask
      ? (shell.querySelector('.imp-tasks-detail-blocker')?.querySelector('.imp-tasks-blocker-details') as HTMLDetailsElement | null)
      : null;
    const keepBlockerOpen = Boolean(prevBlockerDet?.open);
    const prevStallDet = sameTask
      ? (shell.querySelector('[data-part="stall-details"]') as HTMLDetailsElement | null)
      : null;
    const keepStallOpen = Boolean(prevStallDet?.open);
    const prevDecInput = sameTask
      ? shell.querySelector<HTMLInputElement>('[data-part="decision-reply"]')
      : null;
    if (prevDecInput) decisionDraft = prevDecInput.value;
    const activeEl = sameTask && detail ? doc.activeElement : null;
    const focusedSel =
      activeEl && statusSel.contains(activeEl)
        ? statusSel
        : activeEl && prioSel.contains(activeEl)
          ? prioSel
          : null;
    const focusedThreadInput = activeEl === threadInput;
    const focusedDecInput = Boolean(prevDecInput && activeEl === prevDecInput);
    if (statusSel.open) statusSel.open = false;
    if (prioSel.open) prioSel.open = false;
    const prevMdMap = sameTask ? mdCache : mdCacheByTask.get(currentTaskId);
    const nextMdCache = new Map<string, ImpMarkdown>();
    const mountCachedMd = (slot: string, hostEl: HTMLElement, text: string): void => {
      const md = setTaskBlockMarkdown(hostEl, text, mdOpts, prevMdMap?.get(slot));
      nextMdCache.set(slot, md);
    };
    lastShellKey = shellKey;
    renderedTaskId = detail ? currentTaskId : '';
    ageEls = [];
    let nextDecInput: HTMLInputElement | null = null;
    const commit = (...nodes: Node[]): void => {
      mdCache = nextMdCache;
      if (detail && currentTaskId) saveTaskMdCache(currentTaskId, nextMdCache);
      shell.replaceChildren(...nodes);
      flushTaskMarkdown(shell);
      // Avoid forcing synchronous layout after replaceChildren when already reset to 0.
      if (sameTask && prevScrollTop > 0 && shell.scrollTop !== prevScrollTop) {
        shell.scrollTop = prevScrollTop;
      }
    };
    if (!currentTaskId) {
      const empty = mkEl('div', 'imp-tasks-detail-empty', 'Select a task to inspect details, dependencies, and history.');
      commit(empty);
      return;
    }

    if (waitingCold) {
      const slot = mkEl('div', 'imp-tasks-detail-loading', undefined, 'detail-loading');
      slot.setAttribute('aria-hidden', 'true');
      fillDetailLoadingSlot(slot, skeletonReady);
      commit(slot);
      return;
    }

    if (offlineUncached && !detail) {
      const card = createOfflineStateCard(
        doc,
        'Task not available offline',
        'This task has not been cached on this device yet. Reconnect to view it.',
      );
      const closeBtn = createBtnEl(doc, 'Close', { variant: 'ghost', onClick: closeDetail });
      closeBtn.dataset['action'] = 'close-detail';
      closeBtn.setAttribute('slot', 'actions');
      card.append(closeBtn);
      commit(card);
      return;
    }

    if (errorMsg && !detail) {
      const errBox = mkEl('div', 'imp-tasks-error');
      const msg = mkEl('span', '', errorMsg);
      const retry = createBtnEl(doc, 'Retry', { onClick: () => void load({ revalidate: true }) });
      const closeBtn = createBtnEl(doc, 'Close', { variant: 'ghost', onClick: closeDetail });
      closeBtn.dataset['action'] = 'close-detail';
      errBox.append(msg, retry, closeBtn);
      commit(errBox);
      return;
    }

    if (!detail || !principals) {
      commit();
      return;
    }
    const t = detail.task;

    const att = detailAtt;
    const viewerWaits = viewerWaitTargetsOf(t, viewer);
    const patchTask = (payload: Record<string, unknown>): Promise<unknown> => patchTaskApi(t, payload);

    // Header (reconciled in place so statusSel, prioSel, closeBtn, and focusExploreBtn stay connected)
    const headShape = `${detail.ancestors.length > 0 ? 1 : 0}:${errorMsg ? 1 : 0}:${editingTitle ? 1 : 0}`;
    const canSwapInPlace = headEl.parentNode === shell
      && footerEl.parentNode === shell
      && (sameTask || renderedHeadShape === headShape);
    renderedHeadShape = headShape;

    if (idEl.textContent !== t.id) idEl.textContent = t.id;

    const badgeNodes: Node[] = [createBadgeEl(doc, statusLabel(t.status), statusTone(t.status))];
    const headResBadge = createTaskResolutionBadge(doc, t, {
      onOpenTask: (taskId) => navigateParams({ task: taskId }),
      signal: sig,
    });
    if (headResBadge) badgeNodes.push(headResBadge);
    badgeNodes.push(createBadgeEl(doc, `P${t.priority}`, priorityTone(t.priority), 'outline'));
    if (att) {
      const bm = ATTENTION_BUCKET_META[att.reason];
      const ab = createBadgeEl(doc, bm.label, bm.tone);
      ab.dataset['part'] = 'attention-badge';
      badgeNodes.push(ab);
    }
    if (isContainerTask(t)) {
      badgeNodes.push(createBadgeEl(doc, 'Container', 'info', 'outline'));
    }
    const obBadge = outboxStatusBadge(pendingStatus);
    if (obBadge) {
      badgeNodes.push(createBadgeEl(doc, obBadge.label, obBadge.tone, 'outline'));
    }
    badgesEl.replaceChildren(...badgeNodes);

    const headNodes: Node[] = [headTopEl];
    if (detail.ancestors.length > 0) {
      const crumbs = mkEl('nav', 'imp-tasks-breadcrumbs');
      crumbs.setAttribute('aria-label', 'Workstream');
      [...detail.ancestors].reverse().forEach((anc, idx) => {
        if (idx > 0) crumbs.append(makeTextNode(doc, ' / '));
        crumbs.append(
          createTaskMarkdownTitleEl(doc, anc.title || anc.id, 'imp-tasks-crumb-btn', () => navigateParams({ tab: 'explore', focus: anc.id }), mdOpts),
        );
      });
      headNodes.push(crumbs);
    }

    if (editingTitle) {
      const tf = mkEl('form', 'imp-tasks-reply-form');
      const ti = doc.createElement('input');
      ti.type = 'text';
      ti.className = 'imp-tasks-input';
      ti.value = t.title;
      ti.setAttribute('aria-label', 'Edit task title');
      ti.disabled = mutating;
      tf.addEventListener('submit', (ev) => {
        ev.preventDefault();
        const nextTitle = ti.value.trim();
        editingTitle = false;
        if (!nextTitle || nextTitle === t.title) { render(); return; }
        const at = Date.now();
        void runMutation(() => patchTask({ title: nextTitle }), act('title', t.id, { patch: (r) => ({ ...r, title: nextTitle, updated_at: at }) }));
      });
      tf.append(
        ti,
        createBtnEl(doc, 'Save', { variant: 'primary', disabled: mutating, onClick: () => tf.requestSubmit() }),
        createBtnEl(doc, 'Cancel', { variant: 'ghost', disabled: mutating, onClick: () => { editingTitle = false; render(); } }),
      );
      headNodes.push(tf);
    } else {
      const titleEl = mkEl('h2', 'imp-tasks-detail-title');
      titleEl.title = 'Double-click to edit title';
      setTaskInlineMarkdown(titleEl, t.title, mdOpts);
      titleEl.addEventListener('dblclick', () => {
        if (mutating) return;
        editingTitle = true;
        render();
        shell.querySelector<HTMLInputElement>('input[aria-label="Edit task title"]')?.focus({ preventScroll: true });
      });
      headNodes.push(titleEl);
    }

    if (errorMsg) {
      const warn = mkEl('div', 'imp-tasks-inline-error', errorMsg);
      headNodes.push(warn);
    }

    // Inline controls & context-sensitive quick actions
    if (statusSel.disabled !== mutating) statusSel.disabled = mutating;
    if (statusSel.value !== t.status) statusSel.value = t.status;
    if (prioSel.disabled !== mutating) prioSel.disabled = mutating;
    const nextPrioStr = String(t.priority);
    if (prioSel.value !== nextPrioStr) prioSel.value = nextPrioStr;

    const controlNodes: Node[] = [statusSel, prioSel];
    if (att?.reason === 'review') {
      controlNodes.push(
        createBtnEl(doc, 'Approve', { variant: 'primary', disabled: mutating, onClick: () => void runMutation(() => patchTask({ verdict: 'approve' }), act('approve', t.id, { waits: viewerWaits })) }),
        createBtnEl(doc, 'Request changes', {
          variant: 'outline', disabled: mutating,
          onClick: () => { replyMode = 'changes'; render(); shell.querySelector<HTMLInputElement>('[data-part="decision-reply"]')?.focus({ preventScroll: true }); },
        }),
      );
    } else if (att?.reason === 'triage') {
      const rmWait = taskRmWait(viewerWaits);
      controlNodes.push(
        createBtnEl(doc, 'Accept', { variant: 'primary', disabled: mutating, onClick: () => void runMutation(() => patchTask({ remove_tags: ['triage'], ...rmWait }), act('accept', t.id, { waits: viewerWaits })) }),
        createBtnEl(doc, 'Reject', { variant: 'danger', disabled: mutating, onClick: () => void runMutation(() => patchTask({ status: 'archived', resolution: 'wontfix', remove_tags: ['triage'], ...rmWait }), act('reject', t.id, { waits: viewerWaits })) }),
      );
    }
    if (att && !detailStall) controlNodes.push(getDeferBtn(deferLabel, deferDur, mutating));
    if (viewerWaits.length > 0) {
      controlNodes.push(createBtnEl(doc, 'Clear wait', { variant: 'ghost', disabled: mutating, onClick: () => void runMutation(() => patchTask(taskRmWait(viewerWaits)), act('clearWait', t.id, { waits: viewerWaits })) }));
    }
    controlNodes.push(focusExploreBtn);
    reconcileChildren(controlsEl, controlNodes);
    headNodes.push(controlsEl);
    reconcileChildren(headEl, headNodes);

    const body = mkEl('div', 'imp-tasks-detail-body');

    const unresolvedPrereqs = unresolvedPrereqsOf(t, new Map());
    const unresolvedCount = Math.max(unresolvedPrereqs.length, detailBlocker?.dependency_count ?? 0);

    // Top-of-detail blocker explanation + expandable full error/context
    if (detailBlocker) {
      const tone = blockerTone(detailBlocker.category);
      const blkCard = mkEl('section', 'imp-tasks-detail-blocker');
      blkCard.setAttribute('data-category', detailBlocker.category);
      blkCard.setAttribute('data-tone', tone);

      const blkHead = mkEl('div', 'imp-tasks-detail-blocker-head');
      const blkTitle = mkEl('span', 'imp-tasks-section-label', t.status === 'blocked' ? 'Why blocked' : 'Prerequisite gate');
      blkHead.append(blkTitle, createBadgeEl(doc, detailBlocker.label, tone, 'outline'));
      if (detailBlocker.circuit_open) {
        blkHead.append(createBadgeEl(doc, 'Circuit open', 'danger', 'outline'));
      }
      if (unresolvedCount > 0 && detailBlocker.category !== 'dependency') {
        blkHead.append(createBadgeEl(doc, formatBlockedByTasks(unresolvedCount), 'info', 'outline'));
      }

      const blkSum = mkEl('p', 'imp-tasks-detail-blocker-summary');
      setTaskInlineMarkdown(blkSum, detailBlocker.summary, mdOpts);
      blkCard.append(blkHead, blkSum);

      if (detailBlocker.detail) {
        const det = mkEl('details', 'imp-tasks-blocker-details');
        det.open = keepBlockerOpen;
        const sum = mkEl('summary', '', detailBlocker.category === 'failure' ? 'Full error & context' : 'Full blocker details');
        const pre = mkEl('pre', 'imp-tasks-blocker-pre', detailBlocker.detail);
        det.append(sum, pre);
        blkCard.append(det);
      }
      body.append(blkCard);
    }

    // Needs You / decision / waiting action banner
    const waitingOnViewer = isWaitingOnYouTask(t, viewer);
    if (t.decision || waitingOnViewer || att) {
      const decCard = mkEl('section', 'imp-tasks-detail-decision');
      if (att) decCard.dataset['attentionReason'] = att.reason;
      if (detailStall && !t.decision) decCard.dataset['tone'] = detailStall.tone;
      const decHead = mkEl('div', 'imp-tasks-section-head');
      const decTitle = mkEl('div', 'imp-tasks-section-label');
      decTitle.textContent = t.decision
        ? 'Decision needed'
        : att
          ? ATTENTION_BUCKET_META[att.reason].label
          : 'Waiting on you';
      decHead.append(decTitle);
      const blast = Math.max(att?.unblocks_count ?? 0, detail.readiness_unblocks_count);
      if (blast > 0) {
        decHead.append(createBadgeEl(doc, `unblocks ${blast} task${blast === 1 ? '' : 's'}`, 'warn', 'outline'));
      }
      decCard.append(decHead);

      const decPacket = resolveTaskDecisionCard({
        question: t.decision?.question,
        why_blocked: t.decision?.why_blocked,
        options: t.decision?.options,
        recommendation: t.decision?.recommendation,
        decider: t.decision?.decider,
        fallbackAsk: att?.ask || t.blocked_reason || t.parked_reason || detailBlocker?.summary || t.summary || 'Reply to unblock this task.',
        fallbackWhyBlocked: t.blocked_reason || t.parked_reason || detailBlocker?.summary,
      });
      if (detailStall && !t.decision) {
        decCard.append(renderTaskStallBox(doc, detailStall, mdOpts, {
          embedded: true,
          showDetail: !detailBlocker?.detail,
          keepDetailOpen: keepStallOpen,
        }));
        const stallRow = mkEl('div', 'imp-tasks-options-row');
        const clear = canClearTaskStall(t, att?.stall_kind);
        appendTaskStallActions(doc, stallRow, detailStall, {
          deferLabel, deferDuration: deferDur, disabled: mutating,
          onRetry: () => void runMutation(() => updateTask(t.id, buildTaskRetryUpdate(t.version)), act('retry', t.id, { clear })),
          onUnblock: () => void runMutation(() => updateTask(t.id, buildTaskUnblockUpdate(t.version)), act('unblock', t.id, { clear })),
          onPark: () => void runMutation(() => patchTask({ status: 'blocked', blocked_kind: 'parked', add_tags: ['parked'] }), act('park', t.id)),
          onDefer: () => void runMutation(() => deferTask(client, t, deferMs, getStoreId(), sig), act('defer', t.id, { ms: deferMs })),
        });
        decCard.append(stallRow);
      } else if (decPacket.structured) {
        decCard.append(
          renderTaskDecisionPacket(doc, decPacket, mdOpts, {
            embedded: true,
            mountMd: mountCachedMd,
          }),
        );
      } else {
        const decQ = mkEl('div', 'imp-tasks-decision-question');
        mountCachedMd('decision', decQ, decPacket.question);
        decCard.append(decQ);
      }
      if (t.decision?.requested_by || decPacket.decider) {
        const decMeta = mkEl('div', 'imp-tasks-decision-meta');
        if (t.decision?.requested_by) {
          decMeta.append(
            makeTextNode(doc, 'Requested by '),
            createTaskPrincipalNode(doc, t.decision.requested_by, mdOpts),
          );
        }
        if (decPacket.decider) {
          decMeta.append(
            makeTextNode(doc, t.decision?.requested_by ? ' · For ' : 'For '),
            createTaskPrincipalNode(doc, decPacket.decider, mdOpts),
          );
        }
        decCard.append(decMeta);
      }

      if (t.decision && decPacket.options.length > 0) {
        const optsRow = mkEl('div', 'imp-tasks-options-row', undefined, 'decision-options');
        for (const [optIdx, optText] of decPacket.options.entries()) {
          const isRec = optIdx === decPacket.recommendedIndex;
          const optBtn = createBtnEl(doc, optText, {
            variant: decisionOptionVariant(decPacket, optIdx),
            className: 'imp-tasks-md-btn',
            markdown: true,
            disabled: mutating,
            ...(isRec ? { title: 'Recommended option' } : {}),
            onClick: () => void runMutation(() => submitTaskDecisionOrUnblock(client, t, optText, getStoreId(), sig, outboxState), act('decide', t.id, { waits: viewerWaits })),
          });
          if (isRec) optBtn.dataset['recommended'] = 'true';
          optsRow.append(optBtn);
        }
        decCard.append(optsRow);
      }

      if (!detailStall || t.decision || waitingOnViewer) {
        const isChanges = replyMode === 'changes' && att?.reason === 'review';
        const replyForm = mkEl('form', 'imp-tasks-reply-form');
        const replyInput = doc.createElement('input');
        replyInput.type = 'text';
        replyInput.className = 'imp-tasks-input';
        replyInput.dataset['part'] = 'decision-reply';
        replyInput.placeholder = isChanges ? 'Note for requested changes…' : 'Write answer or unblock note…';
        replyInput.value = decisionDraft;
        replyInput.disabled = mutating;
        nextDecInput = replyInput;
        const replyBtn = createBtnEl(doc, isChanges ? 'Send changes' : 'Reply', {
          variant: 'secondary',
          disabled: mutating,
          onClick: () => replyForm.requestSubmit(),
        });
        replyForm.addEventListener('submit', (ev) => {
          ev.preventDefault();
          const val = replyInput.value.trim();
          if (!val) return;
          const clearDecDraft = (): void => {
            decisionDraft = '';
            replyInput.value = '';
            const saved = draftsByTask.get(t.id);
            if (saved) {
              if (saved.thread) draftsByTask.set(t.id, { thread: saved.thread, decision: '' });
              else draftsByTask.delete(t.id);
            }
            const liveInp = shell.querySelector<HTMLInputElement>('[data-part="decision-reply"]');
            if (liveInp) {
              liveInp.value = '';
              if (shouldSuppressAutoFocus(doc.defaultView)) liveInp.blur();
            }
          };
          decisionDraft = val;
          if (isChanges) replyMode = 'reply';
          void runMutation(async () => {
            const res = await (isChanges ? patchTask({ verdict: 'changes', reply: val }) : submitTaskDecisionOrUnblock(client, t, val, getStoreId(), sig, outboxState));
            clearDecDraft();
            return res;
          }, {
            ...act(isChanges ? 'changes' : 'reply', t.id, { waits: viewerWaits }),
            onRollback: () => { if (isChanges) replyMode = 'changes'; decisionDraft = val; },
          });
        });
        replyForm.append(replyInput, replyBtn);
        decCard.append(replyForm);
      }
      body.append(decCard);
    }

    // Change / PR & diff card
    const ch = t.change;
    const revHist = detail.review_history ?? [];
    if (ch || revHist.length > 0) {
      const chSec = mkEl('section', 'imp-tasks-change-card', undefined, 'change-card');
      const chHead = mkEl('div', 'imp-tasks-section-head');
      const chLbl = mkEl('h3', 'imp-tasks-section-label', 'Change & diff');
      chHead.append(chLbl);
      if (ch?.state) chHead.append(createBadgeEl(doc, ch.state, ch.promoted_rev ? 'ok' : 'info'));
      chSec.append(chHead);

      const chMeta = mkEl('div', 'imp-tasks-chip-row');
      const changeRef = ch?.submitted_change ?? ch?.pending_change ?? ch?.promoted_rev ?? null;
      if (changeRef) {
        const refEl = mkEl('code', 'imp-tasks-id', changeRef);
        chMeta.append(refEl);
      }
      if (ch?.diff_stat) {
        const ds = ch.diff_stat;
        const filesNote = typeof ds.files === 'number' ? ` · ${ds.files} file${ds.files === 1 ? '' : 's'}` : '';
        chMeta.append(createBadgeEl(doc, `+${ds.additions}/-${ds.deletions}${filesNote}`, 'neutral', 'outline'));
      }
      if (ch?.batch_tier) chMeta.append(createBadgeEl(doc, ch.batch_tier, 'neutral', 'outline'));
      if (ch?.peel_count && ch.peel_count > 0) {
        chMeta.append(createBadgeEl(doc, `peeled ${ch.peel_count}x`, 'danger', 'outline'));
      }
      if (t.review) {
        const q = t.review.required_approvals > 1 ? ` · ${t.review.approvals}/${t.review.required_approvals}` : '';
        chMeta.append(createBadgeEl(doc, `r${t.review.round}${q}`, 'info', 'outline'));
      }
      const diffAvailable = !doc.querySelector?.('.imp-wb-views')
        || Boolean(doc.querySelector('[data-wb-view="diff"]:not([data-wb-disabled="true"])'));
      if (changeRef && diffAvailable) {
        const diffHref = `/?view=diff&change=${encodeURIComponent(changeRef)}&task=${encodeURIComponent(t.id)}`;
        const diffA = mkEl('a', 'imp-tasks-ext-link');
        diffA.setAttribute('href', diffHref);
        diffA.textContent = 'Open diff';
        diffA.addEventListener('click', (ev) => {
          if (isModifiedEvent(ev)) return;
          ev.preventDefault();
          navigateRoute({ view: 'diff', change: changeRef, task: t.id });
        });
        chMeta.append(diffA);
      }
      if (ch?.review_url && isSafeUrl(ch.review_url)) {
        const revA = mkEl('a', 'imp-tasks-ext-link');
        revA.setAttribute('href', ch.review_url);
        revA.setAttribute('target', '_blank');
        revA.setAttribute('rel', 'noopener noreferrer');
        revA.textContent = 'Open review';
        chMeta.append(revA);
      }
      if (chMeta.childNodes.length > 0) chSec.append(chMeta);

      if (ch && ch.conflict_files.length > 0) {
        const cf = mkEl('div', 'imp-tasks-history-row', `Conflicts: ${ch.conflict_files.join(', ')}`);
        chSec.append(cf);
      }
      for (const rv of revHist.slice(-5)) {
        const rr = mkEl('div', 'imp-tasks-history-row');
        rr.append(
          createTaskPrincipalNode(doc, rv.reviewer, mdOpts),
          makeTextNode(doc, ` · ${rv.verdict}${rv.comment ? ` — ${rv.comment}` : ''}`),
        );
        chSec.append(rr);
      }
      body.append(chSec);
    }

    // Metadata + summary + description
    const metaGrid = mkEl('div', 'imp-tasks-meta-grid');
    const addMeta = (k: string, fill: string | ((val: HTMLElement) => void)): HTMLSpanElement => {
      const row = mkEl('div', 'imp-tasks-meta-row');
      const kk = mkEl('span', 'imp-tasks-meta-key', k);
      const vv = mkEl('span', 'imp-tasks-meta-val');
      if (typeof fill === 'string') vv.textContent = fill;
      else fill(vv);
      row.append(kk, vv);
      metaGrid.append(row);
      return vv;
    };
    const resolved = principals;
    const ownerKey = taskPrincipalKey(resolved.owner, currentProfileCtx);
    const workerKey = taskPrincipalKey(resolved.worker, currentProfileCtx);
    const assigneeKey = taskPrincipalKey(resolved.assignee, currentProfileCtx);
    if (resolved.worker && workerKey !== ownerKey) {
      addMeta('Worker', (vv) => vv.append(createTaskPrincipalNode(doc, resolved.worker, mdOpts)));
    }
    if (resolved.assignee && assigneeKey !== ownerKey && assigneeKey !== workerKey) {
      addMeta('Assignee', (vv) => vv.append(createTaskPrincipalNode(doc, resolved.assignee, mdOpts)));
    }
    if (resolved.owner) {
      addMeta('Owner', (vv) => vv.append(createTaskPrincipalNode(doc, resolved.owner, mdOpts)));
    }
    if (resolved.reviewers.length > 0) {
      addMeta(resolved.reviewers.length === 1 ? 'Reviewer' : 'Reviewers', (vv) => {
        resolved.reviewers.forEach((rev, idx) => {
          if (idx > 0) vv.append(makeTextNode(doc, ', '));
          vv.append(createTaskPrincipalNode(doc, rev, mdOpts));
        });
      });
    }
    if (t.channel) addMeta('Channel', `#${t.channel}`);
    if (t.active_form) {
      addMeta(t.status === 'blocked' || detailStall ? 'Last active' : 'Active', (vv) => { setTaskInlineMarkdown(vv, t.active_form!, mdOpts); });
    }
    if (t.blocked_reason) addMeta('Blocked', (vv) => { setTaskInlineMarkdown(vv, t.blocked_reason!, mdOpts); });
    const parkedIsRawError = Boolean(
      t.parked_reason && (detailBlocker?.detail || detailStall?.detail) && (
        t.parked_reason === t.last_promote_error
        || t.parked_reason === t.last_canary_error
        || t.parked_reason === t.last_submit_error
        || t.parked_reason === t.last_dispatch_error
      ),
    );
    if (t.parked_reason && t.parked_reason !== t.blocked_reason && !parkedIsRawError) {
      addMeta('Parked', (vv) => { setTaskInlineMarkdown(vv, t.parked_reason!, mdOpts); });
    }
    const metaResKind = normalizeTaskResolutionBadge(t.resolution);
    const metaSupersededBy = normalizeTaskRefId(t.superseded_by);
    if (t.resolution || metaSupersededBy) {
      addMeta('Resolution', (vv) => {
        if (metaResKind || (!t.resolution && metaSupersededBy)) {
          const badge = createTaskResolutionBadge(doc, t, {
            onOpenTask: (taskId) => navigateParams({ task: taskId }),
            signal: sig,
            allowNonDone: true,
          });
          if (badge) vv.append(badge);
        } else if (t.resolution) {
          setTaskInlineMarkdown(vv, t.resolution, mdOpts);
        }
      });
    }
    if (t.updated_at > 0) {
      const ageVal = addMeta('Updated', formatRelativeAge(t.updated_at));
      ageEls.push({ el: ageVal, ts: t.updated_at });
    }
    if (t.tags.length > 0) addMeta('Tags', t.tags.join(', '));
    addMeta(
      'Readiness',
      detail.readiness_ready
        ? 'Ready'
        : (unresolvedCount > 0 ? formatBlockedByTasks(unresolvedCount) : 'Waiting on prerequisites'),
    );
    if (detail.readiness_unblocks_count > 0) {
      addMeta('Unblocks', `${detail.readiness_unblocks_count} task${detail.readiness_unblocks_count === 1 ? '' : 's'}`);
    }
    body.append(metaGrid);

    if (t.summary || t.description || seedPending) {
      const descSec = mkEl('section', 'imp-tasks-detail-section');
      if (t.summary || t.description) {
        const h = mkEl('h3', 'imp-tasks-section-label', 'Summary');
        descSec.append(h);
      }
      if (t.summary) {
        const sumEl = mkEl('div', 'imp-tasks-prose');
        mountCachedMd('summary', sumEl, t.summary);
        descSec.append(sumEl);
      }
      if (t.description && t.description !== t.summary) {
        const descEl = doc.createElement('div');
        descEl.className = t.summary ? 'imp-tasks-prose imp-tasks-prose-muted' : 'imp-tasks-prose';
        mountCachedMd('description', descEl, t.description);
        descSec.append(descEl);
      } else if (seedPending && !t.description) {
        descSec.append(makeSeedSlot('body'));
      }
      body.append(descSec);
    }

    // Waiting-on badges
    const allWaiting = [...(t.waiting_on ?? []), ...(t.descendant_waiting ?? [])];
    if (allWaiting.length > 0) {
      const wSec = mkEl('section', 'imp-tasks-detail-section');
      const h = mkEl('h3', 'imp-tasks-section-label', 'Waiting on');
      const list = mkEl('div', 'imp-tasks-chip-row');
      for (const w of allWaiting) {
        list.append(createTaskWaitingBadge(doc, w, mdOpts));
      }
      wSec.append(h, list);
      body.append(wSec);
    }

    // Steps & acceptance
    if (t.acceptance && t.acceptance.length > 0) {
      const aSec = mkEl('section', 'imp-tasks-detail-section');
      const h = mkEl('h3', 'imp-tasks-section-label', 'Acceptance criteria');
      const list = mkEl('div', 'imp-tasks-list-md');
      mountCachedMd('acceptance', list, formatTaskMarkdownList(t.acceptance));
      aSec.append(h, list);
      body.append(aSec);
    }

    if (t.steps && t.steps.length > 0) {
      const sSec = mkEl('section', 'imp-tasks-detail-section');
      const h = mkEl('h3', 'imp-tasks-section-label', 'Steps');
      const list = mkEl('div', 'imp-tasks-list-md');
      mountCachedMd('steps', list, formatTaskMarkdownList(t.steps));
      sSec.append(h, list);
      body.append(sSec);
    }

    // Typed edges: Parent & Subtasks (subtask_of / child_of)
    if (detail.ancestors.length > 0 || detail.children.length > 0) {
      const hierSec = mkEl('section', 'imp-tasks-detail-section');
      hierSec.dataset['edgeGroup'] = 'hierarchy';
      const h = mkEl('h3', 'imp-tasks-section-label');
      const childDone = detail.children.filter((c) => c.status === 'done').length;
      const childTotal = detail.children.filter((c) => c.status !== 'archived').length;
      h.textContent = detail.children.length > 0 ? `Hierarchy · ${childDone}/${childTotal} done` : 'Hierarchy';
      hierSec.append(h);

      if (detail.ancestors.length > 0) {
        const parent = detail.ancestors[0]!;
        const pRow = mkEl('div', 'imp-tasks-link-row');
        const pBtn = createTaskMarkdownTitleEl(
          doc,
          `Parent: ${normalizeTaskInlineMarkdown(parent.title)}`,
          'imp-tasks-link-btn',
          () => navigateParams({ task: parent.id }),
          mdOpts,
        );
        const isAutoGrouped = t.tags.some((tag) => tag.toLowerCase() === 'auto_grouped');
        const detachBtn = isAutoGrouped ? ungroupBtn : unparentBtn;
        detachBtn.disabled = mutating;
        pRow.append(pBtn, detachBtn);
        hierSec.append(pRow);
      }

      if (detail.children.length > 0) {
        const cList = mkEl('div', 'imp-tasks-sublist');
        for (const c of detail.children) {
          const cRow = mkEl('div', 'imp-tasks-link-row');
          const cBtn = createTaskMarkdownTitleEl(
            doc,
            c.title,
            'imp-tasks-link-btn',
            () => navigateParams({ task: c.id }),
            mdOpts,
          );
          cRow.append(cBtn, createBadgeEl(doc, `${dagStatusGlyph(c.status, null).glyph} ${statusLabel(c.status)}`, statusTone(c.status)));
          const cb = c.status === 'blocked' ? resolveTaskBlocker(c, { viewerHandle: viewer }) : null;
          if (cb) {
            const note = mkEl('span', 'imp-tasks-frontier-active');
            note.title = cb.summary;
            setTaskInlineMarkdown(note, cb.summary, mdOpts);
            cRow.append(note);
          }
          cList.append(cRow);
          const childResBadge = createTaskResolutionBadge(doc, c, {
            onOpenTask: (taskId) => navigateParams({ task: taskId }),
            signal: sig,
          });
          if (childResBadge) cRow.append(childResBadge);
        }
        hierSec.append(cList);
      }
      body.append(hierSec);
    }

    // Typed edges: Depends on (normalized depends_on / blocks)
    const depSec = mkEl('section', 'imp-tasks-detail-section');
    depSec.dataset['edgeGroup'] = 'depends_on';
    const depH = mkEl('h3', 'imp-tasks-section-label');
    depH.textContent = unresolvedCount > 0
      ? `Depends on · ${formatBlockedByTasks(unresolvedCount)}`
      : 'Depends on';
    depSec.append(depH);

    if (t.prerequisites.length > 0) {
      for (const p of t.prerequisites) {
        const row = mkEl('div', 'imp-tasks-link-row');
        if (p.exists && !p.deleted) {
          const btn = createTaskMarkdownTitleEl(
            doc,
            p.title || p.id,
            'imp-tasks-link-btn',
            () => navigateParams({ task: p.id }),
            mdOpts,
          );
          row.append(
            btn,
            createBadgeEl(doc, p.status ? statusLabel(p.status) : 'Unknown', p.status ? statusTone(p.status) : 'neutral'),
          );
        } else {
          const stub = mkEl('span', 'imp-tasks-stub', p.stub || (p.deleted ? `Deleted prerequisite (${p.id})` : `Prerequisite unavailable (${p.id})`));
          row.append(stub);
        }
        row.append(
          createBtnEl(doc, 'Unlink', {
            variant: 'ghost',
            disabled: mutating,
            onClick: () => void runMutation(() => updateTask(t.id, { remove_depends_on: [p.id], expected_version: t.version }), act('unlink', p.id, {
              patch: (r) => ({ ...r, updated_at: Date.now(), depends_on: r.depends_on.filter((id) => id !== p.id), prerequisites: r.prerequisites.filter((pr) => pr.id !== p.id) }),
            })),
          }),
        );
        depSec.append(row);
      }
    }

    addDepInput.value = '';
    addDepInput.disabled = mutating;
    addDepBtn.disabled = mutating;
    depSec.append(addDepForm);
    body.append(depSec);

    const appendEdgeList = (group: string, label: string, entries: readonly TaskPrereqEntry[]): void => {
      if (entries.length === 0) return;
      const sec = mkEl('section', 'imp-tasks-detail-section');
      sec.dataset['edgeGroup'] = group;
      const h = mkEl('h3', 'imp-tasks-section-label', group === 'unblocks' ? formatUnblocksTasks(entries.length) : `${label} (${entries.length})`);
      sec.append(h);
      for (const e of entries) {
        const row = mkEl('div', 'imp-tasks-link-row');
        if (e.exists && !e.deleted) {
          row.append(
            createTaskMarkdownTitleEl(doc, e.title || e.id, 'imp-tasks-link-btn', () => navigateParams({ task: e.id }), mdOpts),
            createBadgeEl(
              doc,
              e.status ? `${dagStatusGlyph(e.status, null).glyph} ${statusLabel(e.status)}` : e.id,
              e.status ? statusTone(e.status) : 'neutral',
            ),
          );
        } else {
          const stub = mkEl('span', 'imp-tasks-stub', e.stub || `Unavailable (${e.id})`);
          row.append(stub);
        }
        sec.append(row);
      }
      body.append(sec);
    };
    const edges = detail.edges ?? t.edges ?? null;
    const unblockEntries: readonly TaskPrereqEntry[] = detail.unblocks && detail.unblocks.length > 0
      ? detail.unblocks
      : (edges?.unblocks ?? []).map((id) => ({ id, exists: true, title: id, status: null }));
    appendEdgeList('unblocks', 'Unblocks', unblockEntries);
    const relatedEntries: readonly TaskPrereqEntry[] = detail.related && detail.related.length > 0
      ? detail.related
      : detail.relates_to.map((id) => ({ id, exists: true, title: id, status: null }));
    appendEdgeList('relates_to', 'Relates to', relatedEntries);

    if (edges && (edges.assigned_to.length > 0 || edges.review_by.length > 0)) {
      const actSec = mkEl('section', 'imp-tasks-detail-section');
      actSec.dataset['edgeGroup'] = 'actors';
      const ah = mkEl('h3', 'imp-tasks-section-label', 'Actor edges');
      const row = mkEl('div', 'imp-tasks-chip-row');
      for (const a of edges.assigned_to) row.append(createTaskPrincipalBadge(doc, a, mdOpts));
      for (const r of edges.review_by) row.append(createTaskPrincipalBadge(doc, r, mdOpts));
      actSec.append(ah, row);
      body.append(actSec);
    }

    // Derived from (primary origin + "Also linked from" with calm deleted-origin stub)
    if (t.origins.length > 0) {
      const oSec = mkEl('section', 'imp-tasks-detail-section');
      oSec.dataset['edgeGroup'] = 'derived_from';
      const oh = mkEl('h3', 'imp-tasks-section-label', 'Derived from');
      oSec.append(oh);
      const makeOriginRow = (o: TaskRow['origins'][number], isPrimary: boolean): HTMLElement => {
        const row = mkEl('div', 'imp-tasks-origin-row');
        row.dataset['originId'] = o.id;
        if (isPrimary) row.dataset['primary'] = 'true';
        if (o.exists && !o.deleted) {
          const title = mkEl('div', 'imp-tasks-origin-title imp-tasks-md-inline');
          appendTaskInlineMarkdown(title, o.title || 'Origin message', mdOpts);
          if (o.author) {
            const auth = mkEl('span', 'imp-tasks-origin-author');
            auth.append(makeTextNode(doc, ' · '), createTaskPrincipalNode(doc, o.author, mdOpts));
            title.append(auth);
          }
          if (o.thread_id || o.channel) {
            const chName = o.channel ?? t.channel ?? 'main';
            const thId = o.thread_id ?? o.id;
            const link = mkEl('a', 'imp-tasks-ext-link');
            link.setAttribute('href', `/?view=chat&channel=${encodeURIComponent(chName)}&thread=${encodeURIComponent(thId)}`);
            link.textContent = 'Open in Chat';
            link.addEventListener('click', (ev) => {
              if (isModifiedEvent(ev)) return;
              ev.preventDefault();
              navigateRoute({ view: 'chat', channel: chName, thread: thId });
            });
            title.append(makeTextNode(doc, ' · '), link);
          }
          row.append(title);
          if (o.text) {
            const snippet = mkEl('div', 'imp-tasks-origin-text');
            mountCachedMd(`origin:${o.id}`, snippet, o.text);
            row.append(snippet);
          }
        } else {
          const stub = mkEl('span', 'imp-tasks-stub', o.stub || (o.deleted ? 'Origin message deleted' : 'Origin message unavailable'), 'origin-stub');
          row.append(stub);
        }
        return row;
      };
      const { primary, alsoLinked } = partitionTaskOrigins(t.origins, t.origin_message_id);
      if (primary) oSec.append(makeOriginRow(primary, true));
      if (alsoLinked.length > 0) {
        const sub = mkEl('div', 'imp-tasks-origin-subhead', 'Also linked from', 'origins-also-linked');
        oSec.append(sub);
        for (const o of alsoLinked) oSec.append(makeOriginRow(o, false));
      }
      body.append(oSec);
    }

    // Inline shared thread
    const threadMsgs = detail.thread ?? [];
    syncThreadSection(detail, profileSig, viewer, threadKey, threadMsgs, seedPending);
    body.append(threadSec);

    // Collapsed Activity trail (decision history, lifecycle events, and distinct activity thread)
    const activityThreadId = detail.activity_thread_id ?? t.activity_thread_id ?? null;
    const distinctActivityId = activityThreadId && activityThreadId !== resolvedThreadId ? activityThreadId : null;
    const activityMsgs = distinctActivityId ? (detail.activity_thread ?? []) : [];
    const decHistCount = t.decision_history?.length ?? 0;
    const activityCount = decHistCount + detail.timeline.length + activityMsgs.length;
    if (activityCount > 0 || distinctActivityId) {
      const histDetails = mkEl('details', 'imp-tasks-detail-section imp-tasks-collapsible', undefined, 'activity');
      if (keepHistOpen) histDetails.open = true;
      const sum = mkEl('summary', 'imp-tasks-section-label');
      const latestEv = detail.timeline.length > 0 ? detail.timeline[detail.timeline.length - 1] : undefined;
      const latestLabel = latestEv?.kind || (activityMsgs.length > 0 ? 'thread note' : '');
      sum.textContent = latestLabel ? `Activity (${activityCount}) · ${latestLabel}` : `Activity (${activityCount})`;
      histDetails.append(sum);

      if (t.decision_history) {
        for (const rec of t.decision_history) {
          const dRow = mkEl('div', 'imp-tasks-history-row imp-tasks-md-inline');
          appendTaskInlineMarkdown(dRow, rec.question, mdOpts);
          dRow.append(makeTextNode(doc, ' -> '));
          appendTaskInlineMarkdown(dRow, rec.answer, mdOpts);
          if (rec.resolved_by) {
            dRow.append(
              makeTextNode(doc, ' ('),
              createTaskPrincipalNode(doc, rec.resolved_by, mdOpts),
              makeTextNode(doc, ')'),
            );
          }
          histDetails.append(dRow);
        }
      }
      detail.timeline.forEach((ev, idx) => {
        const tRow = mkEl('div', 'imp-tasks-history-row');
        const ageSpan = mkEl('span', '', formatRelativeAge(ev.ts));
        if (ev.ts > 0) ageEls.push({ el: ageSpan, ts: ev.ts });
        tRow.append(
          makeTextNode(doc, `${ev.kind} · `),
          createTaskPrincipalNode(doc, ev.actor, mdOpts),
          makeTextNode(doc, ' · '),
          ageSpan,
        );
        if (ev.summary && ev.summary !== ev.kind) {
          if (hasTaskBlockMarkdown(ev.summary)) {
            const evBody = mkEl('div', 'imp-tasks-history-body');
            mountCachedMd(`timeline:${ev.id || idx}`, evBody, ev.summary);
            tRow.append(evBody);
          } else {
            tRow.classList.add('imp-tasks-md-inline');
            tRow.append(makeTextNode(doc, ' — '));
            appendTaskInlineMarkdown(tRow, ev.summary, mdOpts);
          }
        }
        histDetails.append(tRow);
      });
      if (distinctActivityId) {
        const actCh = t.channel ?? 'main';
        const actLink = mkEl('a', 'imp-tasks-ext-link', undefined, 'activity-thread-link');
        actLink.setAttribute('href', `/?view=chat&channel=${encodeURIComponent(actCh)}&thread=${encodeURIComponent(distinctActivityId)}`);
        actLink.textContent = 'Open activity thread';
        actLink.addEventListener('click', (ev) => {
          if (isModifiedEvent(ev)) return;
          ev.preventDefault();
          navigateRoute({ view: 'chat', channel: actCh, thread: distinctActivityId });
        });
        histDetails.append(actLink);
      }
      for (const msg of activityMsgs) {
        const aRow = mkEl('div', 'imp-tasks-history-row', undefined, 'activity-msg');
        aRow.dataset['msgId'] = msg.id;
        const ageSpan = mkEl('span', '', formatRelativeAge(msg.created_at));
        if (msg.created_at > 0) ageEls.push({ el: ageSpan, ts: msg.created_at });
        aRow.append(
          createTaskPrincipalNode(doc, msg.author, mdOpts),
          makeTextNode(doc, ' · '),
          ageSpan,
        );
        const aBody = mkEl('div', 'imp-tasks-history-body');
        mountCachedMd(`activity:${msg.id}`, aBody, msg.body);
        aRow.append(aBody);
        histDetails.append(aRow);
      }
      body.append(histDetails);
    } else if (seedPending) {
      body.append(makeSeedSlot('timeline'));
    }

    // Footer actions
    const footerNodes: Node[] = [];
    if (!isTerminalStatus(t.status)) {
      markDoneBtn.disabled = mutating;
      footerNodes.push(markDoneBtn);
    } else {
      reopenBtn.disabled = mutating;
      footerNodes.push(reopenBtn);
    }
    if (t.status !== 'archived') {
      archiveBtn.disabled = mutating;
      footerNodes.push(archiveBtn);
    }
    reconcileChildren(footerEl, footerNodes);

    if (canSwapInPlace) {
      mdCache = nextMdCache;
      saveTaskMdCache(currentTaskId, nextMdCache);
      reconcileChildren(shell, [headEl, body, footerEl]);
      flushTaskMarkdown(body);
      if (sameTask && prevScrollTop > 0 && shell.scrollTop !== prevScrollTop) {
        shell.scrollTop = prevScrollTop;
      }
    } else {
      commit(headEl, body, footerEl);
    }
    if (focusedSel && !focusedSel.disabled) {
      focusedSel.focus({ preventScroll: true });
    } else if (!shouldSuppressAutoFocus(doc.defaultView)) {
      if (focusedThreadInput && !threadInput.disabled) {
        threadInput.focus({ preventScroll: true });
      } else if (focusedDecInput && nextDecInput && !nextDecInput.disabled) {
        nextDecInput.focus({ preventScroll: true });
      }
    }
  };

  const cancelActiveRequest = (): void => {
    pendingReload = false; pendingBypassEtag = false;
    flushPendingReloadWaiters();
    const prev = reqAc;
    if (prev) { reqAc = null; reqPromise = null; reqKey = null; prev.abort(); }
  };

  const clearDetailState = (opts: { readonly clearDrafts?: boolean; readonly restoreTaskId?: string } = {}): void => {
    baseDetail = null; baseRaw = undefined; baseEtag = null; baseIsSeed = false; basePatchedAtGen = 0;
    detail = null; pendingStatus = null; offlineUncached = false; notFound = false; loading = false; errorMsg = null;
    clearSkeletonTimer();
    if (opts.clearDrafts) {
      detailScopeGen += 1; detailMutGen += 1;
      pendingDetailPatches.clear(); inFlightDetailTasks.clear(); detailToasts.clear();
      draftsByTask.clear(); clearMdCaches();
      idEl.textContent = ''; badgesEl.replaceChildren(); addDepInput.value = ''; renderedHeadShape = '';
      reconcileChildren(controlsEl, [statusSel, prioSel, focusExploreBtn]);
      reconcileChildren(headEl, [headTopEl, controlsEl]);
    }
    syncMutating();
    resetThreadDom(opts.restoreTaskId);
  };

  const applyFullCandidate = (
    candidate: TaskDetailPayload,
    opts: {
      readonly raw?: JsonValue;
      readonly etag: string | null;
      readonly patchedAtGen: number;
      readonly fromNetwork: boolean;
    },
  ): 'applied' | 'merged' | 'ignored' => {
    if (baseDetail) {
      const curVer = baseDetail.task.version;
      const nextVer = candidate.task.version;
      const curIsNewer = nextVer < curVer
        || (nextVer === curVer && opts.patchedAtGen < basePatchedAtGen);
      if (curIsNewer) {
        if (baseIsSeed) {
          baseDetail = { ...candidate, task: mergeNewerTaskRow(candidate.task, baseDetail.task) };
          baseRaw = undefined;
          baseEtag = null;
          baseIsSeed = false;
          offlineUncached = false;
          notFound = false;
          recomputeDetail();
          return 'merged';
        }
        return 'ignored';
      }
      if (!opts.fromNetwork && !baseIsSeed && nextVer === curVer && opts.patchedAtGen <= basePatchedAtGen) {
        if (baseRaw === undefined && opts.raw !== undefined) {
          baseRaw = opts.raw;
          baseEtag = opts.etag;
        }
        return 'ignored';
      }
    }
    baseDetail = candidate;
    baseRaw = opts.raw;
    baseEtag = opts.etag;
    baseIsSeed = false;
    basePatchedAtGen = opts.patchedAtGen;
    offlineUncached = false;
    notFound = false;
    recomputeDetail();
    return 'applied';
  };

  const syncTaskFromParams = (p: Readonly<Record<string, unknown>>): boolean => {
    const nextId = typeof p['task'] === 'string' ? p['task'].trim() : '';
    const nextScope = getScope();
    const scopeChanged = nextScope.key !== lastScopeKey;
    if (scopeChanged) {
      lastScopeKey = nextScope.key;
      syncTasksCacheScope(client, nextScope);
      if (seqTimer) {
        clearTimeout(seqTimer);
        seqTimer = null;
      }
      cancelActiveRequest();
      currentTaskId = nextId;
      editingTitle = false;
      showFullThread = false;
      replyMode = 'reply';
      renderedTaskId = ''; lastShellKey = '';
      hiddenDetailDirty = false;
      if (shell.scrollTop !== 0) shell.scrollTop = 0;
      clearDetailState({ clearDrafts: true });
      syncTracker.reset(syncSig?.peek() ?? null);
      return true;
    }
    if (nextId !== currentTaskId) {
      saveTaskDraft(currentTaskId);
      currentTaskId = nextId;
      editingTitle = false;
      showFullThread = false;
      replyMode = 'reply';
      hiddenDetailDirty = false;
      if (shell.scrollTop !== 0) shell.scrollTop = 0;
      clearDetailState({ restoreTaskId: nextId });
      return true;
    }
    return false;
  };

  const load = async (lOpts: { readonly trailing?: boolean; readonly bypassEtag?: boolean; readonly revalidate?: boolean } = {}): Promise<void> => {
    if (sig.aborted) return;
    const taskChanged = syncTaskFromParams(ctx.params.peek());
    const initSync = syncSig?.peek();
    const cache = getCache();
    if (isTasksSyncAuthRequired(initSync)) { clearTasksMemoryCache(client, 'auth', cache); return; }
    if (!currentTaskId) { cancelActiveRequest(); clearDetailState(); render(); return; }
    const taskId = currentTaskId;
    const storeId = initSync?.storeId;
    const scope = getScope(storeId, cache);
    syncTasksCacheScope(client, scope);
    lastScopeKey = scope.key;
    const loadKey = `${scope.key}\0${taskId}`;
    const offline = initSync?.phase === 'offline';
    const curSeq = initSync?.lastSeq ?? 0;
    const curMutGen = getTasksMutationGen(client);

    if (!offline && reqAc && !reqAc.signal.aborted && reqKey === loadKey) {
      const wantTrailing = Boolean(lOpts.trailing || lOpts.bypassEtag || pendingReload)
        || (hasDeltaFilter ? relevantDeltaGen !== reqDeltaGen : curSeq !== reqSeq)
        || curMutGen !== reqMutGen;
      if (!wantTrailing && reqPromise) return reqPromise;
      pendingReload = true;
      if (lOpts.bypassEtag) pendingBypassEtag = true;
      return new Promise<void>((resolve) => { pendingReloadWaiters.push(resolve); });
    }
    cancelActiveRequest();

    const myAc = new AbortController();
    reqAc = myAc;
    reqKey = loadKey;
    reqSeq = curSeq;
    const startedDeltaGen = relevantDeltaGen;
    reqDeltaGen = startedDeltaGen;
    reqMutGen = curMutGen;
    const callSig = AbortSignal.any([sig, myAc.signal]);
    const cacheKey = tasksDetailCacheKey(taskId, scope.storeId);
    const startedEpoch = getTasksCacheEpoch(client);
    const startedMutGen = curMutGen;
    const startedDetailMutGen = detailMutGen;
    const hadError = errorMsg !== null;

    if (hasUnackedTaskCreate(peekTasksOutbox(outboxState), taskId)) {
      reqAc = null; reqKey = null; reqPromise = null;
      recomputeDetail();
      loading = false; errorMsg = null; offlineUncached = false; notFound = false;
      clearSkeletonTimer();
      render();
      return;
    }

    if (!offline) syncTracker.markFetchStarted();

    let resolveReq = (): void => {};
    reqPromise = new Promise<void>((r) => { resolveReq = r; });
    try {
      let syncChanged = false;
      const allowFreshPrefetch = !offline
        && !lOpts.trailing
        && !lOpts.bypassEtag
        && !pendingDetailPatches.has(taskId)
        && (!lOpts.revalidate || taskChanged)
        && (initSync?.phase === undefined || initSync.phase === 'live');
      const initHit = resolveInitialTaskDetail(client, scope, taskId, cache, scope.storeId, {
        ...(initSync ? { curSeq } : {}),
        consumePrefetch: allowFreshPrefetch,
      });
      if (initHit) {
        if (initHit.isSeed) {
          if (!baseDetail) {
            baseDetail = initHit.detail;
            baseRaw = undefined;
            baseEtag = null;
            baseIsSeed = true;
            basePatchedAtGen = initHit.patchedAtGen;
            offlineUncached = false;
            notFound = false;
            syncChanged = true;
          } else if (
            initHit.detail.task.version > baseDetail.task.version
            || (initHit.detail.task.version === baseDetail.task.version && initHit.patchedAtGen > basePatchedAtGen)
          ) {
            baseDetail = { ...baseDetail, task: mergeNewerTaskRow(baseDetail.task, initHit.detail.task) };
            baseRaw = undefined;
            baseEtag = null;
            basePatchedAtGen = initHit.patchedAtGen;
            syncChanged = true;
          }
        } else {
          const outcome = applyFullCandidate(initHit.detail, {
            ...(initHit.raw !== undefined ? { raw: initHit.raw } : {}),
            etag: initHit.etag,
            patchedAtGen: initHit.patchedAtGen,
            fromNetwork: false,
          });
          if (outcome !== 'ignored') syncChanged = true;
        }
      }
      recomputeDetail();

      const hasFullBase = baseDetail !== null && !baseIsSeed;
      loading = !offline || (!hasFullBase && cache !== null);
      errorMsg = null;
      if (offline && (hasFullBase || !cache)) {
        loading = false;
        offlineUncached = !detail && !notFound;
        render();
        return;
      }
      if (allowFreshPrefetch && initHit?.freshPrefetch && hasFullBase) {
        loading = false;
        offlineUncached = false;
        notFound = false;
        clearSkeletonTimer();
        syncTracker.markFetchSucceeded(initHit.asOfSeq ?? null);
        if (!detail || syncChanged || hadError || renderedTaskId !== taskId) {
          render();
        }
        return;
      }
      if (!detail || syncChanged || hadError || renderedTaskId !== taskId) {
        render();
      }

      // Join an active single-flight prefetch synchronously before awaiting IDB so it cannot settle or abort first.
      const joinedReq = cache && !hasFullBase && !offline && !lOpts.bypassEtag
        && hasInFlightTaskDetail(client, scope, taskId, storeId)
        ? requestTaskDetail(client, taskId, storeId, callSig, { scope, cache })
        : null;
      joinedReq?.catch(() => undefined);

      let asyncCachedHit = false;
      if (cache && !hasFullBase) {
        const pageP = getTasksPage(cache, cacheKey, scope);
        const hit = joinedReq ? await Promise.race([pageP, joinedReq.then(() => null, () => pageP)]) : await pageP;
        if (callSig.aborted || getTasksCacheEpoch(client) !== startedEpoch) {
          if (joinedReq && !myAc.signal.aborted) myAc.abort();
          return;
        }
        const parsed = hit ? parseTaskDetailResponse(hit.raw) : null;
        if (parsed && hit) {
          const outcome = applyFullCandidate(parsed, {
            raw: hit.raw,
            etag: hit.etag,
            patchedAtGen: 0,
            fromNetwork: false,
          });
          if (outcome !== 'ignored') {
            asyncCachedHit = true;
            if (outcome === 'applied') {
              const wg = putTaskDetailLru(client, scope, parsed, {
                raw: hit.raw,
                etag: hit.etag,
                stale: hit.stale,
                patchedAtGen: 0,
                expectedEpoch: startedEpoch,
              });
              if (wg !== null) {
                markTaskDetailPersisted(client, scope, taskId, wg, cache, cacheKey, startedEpoch);
              }
            }
          }
        }
      }
      if (isOffline()) {
        if (joinedReq) myAc.abort();
        loading = false;
        errorMsg = null;
        offlineUncached = !detail && !notFound;
        render();
        return;
      }
      if (asyncCachedHit) {
        render();
      }

      const canSendEtag = !joinedReq
        && !lOpts.bypassEtag
        && baseDetail !== null
        && !baseIsSeed
        && baseRaw !== undefined
        && baseEtag !== null
        && getTasksMutationGen(client) === startedMutGen;
      const sentRaw = canSendEtag ? baseRaw : undefined;
      const sentParsed = canSendEtag && baseDetail ? baseDetail : undefined;
      const res = await (joinedReq ?? requestTaskDetail(client, taskId, storeId, callSig, {
        scope,
        cache,
        ...(canSendEtag && sentRaw !== undefined && sentParsed
          ? { etag: baseEtag, cachedRaw: sentRaw, cachedParsed: sentParsed }
          : {}),
        ...(lOpts.bypassEtag ? { bypassEtag: true, bypassInFlight: true } : {}),
      }));
      if (callSig.aborted || getTasksCacheEpoch(client) !== startedEpoch) return;
      syncTracker.markFetchSucceeded(res.serverSeq);
      const curLiveSeq = syncSig?.peek().lastSeq ?? 0;
      const seqAdvanced = res.serverSeq !== null && curLiveSeq > res.serverSeq && curLiveSeq > curSeq;
      if (seqAdvanced && (!hasDeltaFilter || relevantDeltaGen !== startedDeltaGen)) {
        pendingReload = true;
      }
      const mutatedMidFlight = getTasksMutationGen(client) > startedMutGen;
      const settledPatch = pendingDetailPatches.get(taskId);
      if (settledPatch && !settledPatch.pending && settledPatch.gen <= startedDetailMutGen) {
        pendingDetailPatches.delete(taskId);
        recomputeDetail();
      }
      loading = false;
      errorMsg = null;
      const freshMeta = mutatedMidFlight
        ? {}
        : {
          fetchedAtMs: Date.now(),
          asOfSeq: res.serverSeq ?? (initSync ? curSeq : null),
          syncSeq: initSync ? curSeq : null,
          fetchedMutGen: startedMutGen,
          prefetched: false,
        };
      if (res.notModified && sentRaw !== undefined && res.raw === sentRaw && baseDetail && !baseIsSeed) {
        if (!mutatedMidFlight) {
          baseEtag = res.etag;
          const wg = putTaskDetailLru(client, scope, baseDetail, {
            ...(baseRaw !== undefined ? { raw: baseRaw } : {}),
            etag: res.etag,
            patchedAtGen: Math.max(basePatchedAtGen, startedMutGen),
            expectedEpoch: startedEpoch,
            ...freshMeta,
          });
          if (cache && wg !== null) {
            markTaskDetailPersisted(client, scope, taskId, wg, cache, cacheKey, startedEpoch);
          }
        }
        render();
        return;
      }
      if (mutatedMidFlight) {
        const newer = resolveInitialTaskDetail(client, scope, taskId, cache, scope.storeId);
        if (
          newer
          && (
            newer.detail.task.version > res.parsed.task.version
            || (newer.detail.task.version === res.parsed.task.version && newer.patchedAtGen > startedMutGen)
          )
        ) {
          if (!baseDetail || newer.detail.task.version >= baseDetail.task.version) {
            baseDetail = { ...res.parsed, task: mergeNewerTaskRow(res.parsed.task, newer.detail.task) };
            baseRaw = undefined;
            baseEtag = null;
            baseIsSeed = false;
            basePatchedAtGen = newer.patchedAtGen;
            recomputeDetail();
          }
          render();
          return;
        }
      }
      const outcome = applyFullCandidate(res.parsed, {
        raw: res.raw,
        etag: mutatedMidFlight ? null : res.etag,
        patchedAtGen: startedMutGen,
        fromNetwork: true,
      });
      if (outcome === 'applied') {
        const writeGen = putTaskDetailLru(client, scope, res.parsed, {
          raw: res.raw,
          etag: mutatedMidFlight ? null : res.etag,
          patchedAtGen: startedMutGen,
          expectedEpoch: startedEpoch,
          ...freshMeta,
        });
        if (cache && !mutatedMidFlight) {
          const asOfSeq = res.serverSeq ?? syncSig?.peek().lastSeq;
          void putTasksPage(client, cache, scope, {
            key: cacheKey,
            scopeKey: 'tasks:detail',
            kind: 'tasks',
            raw: res.raw,
            etag: res.etag,
            expectedEpoch: startedEpoch,
            mirror: false,
            ...(asOfSeq !== undefined ? { asOfSeq } : {}),
          }).then((ok) => {
            if (ok && writeGen !== null) {
              markTaskDetailPersisted(client, scope, taskId, writeGen, cache, cacheKey, startedEpoch);
            }
          });
        }
      }
      render();
    } catch (err: unknown) {
      if (callSig.aborted) return;
      loading = false;
      syncTracker.markFetchFailed();
      if (err instanceof TaskApiError && err.status === 404) {
        notFound = true;
        deleteTaskDetailCache(client, scope, taskId, cache, cacheKey);
        baseDetail = null;
        baseRaw = undefined;
        baseEtag = null;
        baseIsSeed = false;
        basePatchedAtGen = 0;
        recomputeDetail();
      }
      if ((isOffline() || isTaskNetworkError(err)) && !notFound) {
        errorMsg = null;
        offlineUncached = !detail;
      } else {
        offlineUncached = false;
        errorMsg = err instanceof Error ? err.message : String(err);
      }
      render();
    } finally {
      if (reqAc === myAc) {
        reqAc = null;
        reqPromise = null;
        reqKey = null;
        if (pendingReload && !sig.aborted && !myAc.signal.aborted) {
          const nextBypass = pendingBypassEtag;
          const waiters = pendingReloadWaiters;
          pendingReload = false;
          pendingBypassEtag = false;
          pendingReloadWaiters = [];
          void load({ bypassEtag: nextBypass, revalidate: true }).finally(() => {
            for (const resolve of waiters) resolve();
          });
        } else {
          pendingReload = false;
          pendingBypassEtag = false;
          flushPendingReloadWaiters();
        }
      }
      resolveReq();
    }
  };

  interface DetailMutationOpts extends Partial<TaskMutMeta> {
    readonly patchDetail?: (cur: TaskDetailPayload) => TaskDetailPayload;
    readonly onRollback?: () => void;
  }
  let lastEpoch = tasksMutationEpoch.peek();
  const runMutation = async (fn: () => Promise<unknown>, o: DetailMutationOpts = {}): Promise<void> => {
    const id = currentTaskId;
    if (sig.aborted || !id || inFlightDetailTasks.has(id)) return;
    if (o.requireOnline && isOffline()) { warnOffline(); o.onRollback?.(); render(); return; }
    const token = ++detailMutSeq, sc = detailScopeGen;
    const pf = o.patchDetail ?? (o.patch ? (d: TaskDetailPayload) => ({ ...d, task: o.patch!(d.task) }) : null);
    inFlightDetailTasks.set(id, token);
    syncMutating();
    errorMsg = null;
    if (pf && baseDetail) {
      pendingDetailPatches.set(id, { token, gen: ++detailMutGen, pending: true, patch: pf });
      recomputeDetail();
    }
    render();
    const wt = o.pending ? detailToasts.open(o.pending) : null;
    const clearOwn = (): boolean => {
      if (inFlightDetailTasks.get(id) === token) inFlightDetailTasks.delete(id);
      syncMutating();
      return !sig.aborted && detailScopeGen === sc;
    };
    const isCur = (): boolean => currentTaskId === id;
    try {
      const res = await fn();
      if (!clearOwn()) { detailToasts.dismiss(wt); return; }
      const queued = isQueuedTaskRes(res);
      if (pendingDetailPatches.get(id)?.token === token) {
        if (queued || !pf) pendingDetailPatches.delete(id);
        else { invalidateTasksClientEtags(client); pendingDetailPatches.set(id, { token, gen: ++detailMutGen, pending: false, patch: pf }); }
        if (isCur()) recomputeDetail();
      }
      if (o.done) detailToasts.settle(wt, { title: queued ? `${o.done} (queued)` : o.done, tone: o.tone ?? 'ok', durationMs: 3000 });
      else detailToasts.dismiss(wt);
      if (isCur()) render();
      lastEpoch = tasksMutationEpoch.peek() + 1;
      bumpTasksMutationEpoch(host);
      if (isCur()) await load({ trailing: true, bypassEtag: true });
    } catch (err: unknown) {
      const info = readMutErr(err, wt, clearOwn);
      if (!info) return;
      if (pendingDetailPatches.get(id)?.token === token) { pendingDetailPatches.delete(id); if (isCur()) recomputeDetail(); }
      if (isCur()) { o.onRollback?.(); errorMsg = info.msg; render(); }
      settleMutErr(wt, info.status, info.safe, o.errorTitle);
      if (info.status === 409 && isCur()) void load({ trailing: true, bypassEtag: true });
    }
  };

  const releaseLease = acquireTasksCacheLease(client, 'detail', {
    scope: getScope(initSyncSnap?.storeId),
    onWipe: (reason) => {
      if (reason !== 'auth' && reason !== 'purge') return;
      if (seqTimer) { clearTimeout(seqTimer); seqTimer = null; }
      hiddenDetailDirty = false;
      cancelActiveRequest();
      renderedTaskId = ''; lastShellKey = '';
      clearDetailState({ clearDrafts: true });
      if (reason === 'auth' && currentTaskId) errorMsg = 'Authentication required.';
      syncTracker.markFetchFailed();
      if (!sig.aborted) render();
    },
  });

  const unsubParams = ctx.params.subscribe((p) => {
    if (syncTaskFromParams(p)) {
      void load();
    }
  });

  const stopEpoch = effect(() => {
    const ep = tasksMutationEpoch.value;
    if (ep === lastEpoch) return;
    lastEpoch = ep;
    if (currentTaskId) void load({ trailing: true, bypassEtag: true });
  });

  const isDetailHidden = (): boolean => doc.visibilityState === 'hidden';
  const endTouch = (ev?: Event): void => {
    const touches = (ev as TouchEvent | undefined)?.touches;
    if (touches && touches.length > 0) return;
    if (touchTimer) {
      clearTimeout(touchTimer);
      touchTimer = null;
    }
    if (!touchActive) return;
    touchActive = false;
    if (touchDeferredRender && !sig.aborted) {
      touchDeferredRender = false;
      queueMicrotask(() => {
        if (!sig.aborted) render();
      });
    }
  };
  const armTouch = (): void => {
    touchActive = true;
    if (touchTimer) clearTimeout(touchTimer);
    touchTimer = setTimeout(() => endTouch(), DETAIL_TOUCH_DEFER_MAX_MS);
  };
  shell.addEventListener('touchstart', armTouch, { passive: true, signal: sig });
  shell.addEventListener('touchend', endTouch, { passive: true, signal: sig });
  shell.addEventListener('touchcancel', endTouch, { passive: true, signal: sig });
  if (typeof doc.addEventListener === 'function') {
    doc.addEventListener('touchend', endTouch, { passive: true, capture: true, signal: sig });
    doc.addEventListener('touchcancel', endTouch, { passive: true, capture: true, signal: sig });
  }
  doc.defaultView?.addEventListener?.('blur', () => endTouch(), { passive: true, signal: sig });

  const collectActiveThreadIds = (): Set<string> => {
    const ids = new Set<string>();
    const add = (v: string | null | undefined): void => {
      if (v) ids.add(v);
    };
    add(activeThreadId);
    if (detail) {
      add(detail.discussion_thread_id);
      add(detail.thread_id);
      add(detail.activity_thread_id);
      add(detail.task.activity_thread_id);
      add(detail.task.origin_message_id);
      add(resolveTaskDiscussionThreadId(detail.task));
    }
    return ids;
  };
  const scheduleDetailReload = (respectMinInterval: boolean): void => {
    if (sig.aborted || !currentTaskId) return;
    if (isDetailHidden()) {
      hiddenDetailDirty = true;
      return;
    }
    let delay = 180;
    if (respectMinInterval && detailMinIntervalMs > 0 && lastSeqLoadAt > 0) {
      const remain = detailMinIntervalMs - (Date.now() - lastSeqLoadAt);
      if (remain > delay) delay = remain;
    }
    if (seqTimer) {
      if (respectMinInterval && detailMinIntervalMs > 0) return;
      clearTimeout(seqTimer);
    }
    seqTimer = setTimeout(() => {
      seqTimer = null;
      if (sig.aborted || !currentTaskId) return;
      if (isDetailHidden()) {
        hiddenDetailDirty = true;
        return;
      }
      lastSeqLoadAt = Date.now();
      hiddenDetailDirty = false;
      void load({ trailing: true });
    }, delay);
  };
  const stopDelta = hasDeltaFilter
    ? host!.subscribeStoreDelta!((ev) => {
        if (sig.aborted || !currentTaskId) return;
        if (!isTaskDetailRelevantDelta(ev, currentTaskId, collectActiveThreadIds())) return;
        relevantDeltaGen += 1;
        scheduleDetailReload(true);
      }, sig)
    : null;
  if (typeof doc.addEventListener === 'function') {
    doc.addEventListener('visibilitychange', () => {
      if (sig.aborted) return;
      if (isDetailHidden()) {
        endTouch();
        return;
      }
      if (!hiddenDetailDirty || !currentTaskId) return;
      hiddenDetailDirty = false;
      scheduleDetailReload(false);
    }, { signal: sig });
  }

  let firstSyncRun = true;
  const stopSync = syncSig
    ? effect(() => {
        const sync = syncSig.value;
        if (firstSyncRun) {
          firstSyncRun = false;
          return;
        }
        const decision = syncTracker.observe(sync);
        if (decision.action === 'auth_required') {
          clearTasksMemoryCache(client, 'auth', getCache());
          return;
        }
        const nextScope = getScope(sync.storeId);
        const scopeChanged = decision.action === 'store_changed' || nextScope.key !== lastScopeKey;
        if (scopeChanged) {
          lastScopeKey = nextScope.key;
          syncTasksCacheScope(client, nextScope);
          if (seqTimer) {
            clearTimeout(seqTimer);
            seqTimer = null;
          }
          cancelActiveRequest();
          renderedTaskId = ''; lastShellKey = '';
          hiddenDetailDirty = false;
          lastSeqLoadAt = Date.now();
          if (shell.scrollTop !== 0) shell.scrollTop = 0;
          clearDetailState({ clearDrafts: true });
          syncTracker.reset(sync);
          if (currentTaskId) void load();
          return;
        }
        if (decision.recoveredLive) invalidateTasksDetailFreshness(client);
        if (decision.action === 'none' || !currentTaskId) return;
        if (hasDeltaFilter && !decision.recoveredLive) return;
        scheduleDetailReload(!decision.recoveredLive);
      })
    : null;

  let firstOutbox = true;
  const stopOutbox = outboxState
    ? effect(() => {
        void outboxState.outbox.value;
        if (firstOutbox) { firstOutbox = false; return; }
        if (!currentTaskId || sig.aborted) return;
        recomputeDetail();
        render();
      })
    : null;

  const hasBlockingDetailOverlay = (): boolean => hasTasksBlockingOverlay(doc, shell);
  const cancelTitleEdit = (): boolean => {
    if (!editingTitle) return false;
    editingTitle = false;
    render();
    shell.focus({ preventScroll: true });
    return true;
  };
  const onKeyDown = (ev: KeyboardEvent): void => {
    if (
      ev.key !== 'Escape'
      || !currentTaskId
      || ev.defaultPrevented
      || ev.isComposing
      || ev.keyCode === 229
      || ev.ctrlKey
      || ev.metaKey
      || ev.altKey
      || ev.shiftKey
    ) {
      return;
    }
    const target = ev.target as HTMLElement | null;
    const impSel = target?.closest?.('imp-select') as (ImpSelect | null) | undefined;
    if (impSel && (impSel.open || impSel.hasAttribute('open'))) return;
    if (hasBlockingDetailOverlay()) return;
    if (cancelTitleEdit()) {
      ev.preventDefault();
      ev.stopPropagation();
      return;
    }
    if (target) {
      if (target.tagName === 'SELECT') return;
      if (target.tagName === 'INPUT' || target.tagName === 'TEXTAREA') {
        const inp = target as HTMLInputElement | HTMLTextAreaElement;
        if (!inp.readOnly && (inp.value ?? '').length > 0) {
          ev.preventDefault();
          ev.stopPropagation();
          inp.blur?.();
          shell.focus({ preventScroll: true });
          return;
        }
      }
    }
    ev.preventDefault();
    ev.stopPropagation();
    closeDetail();
  };
  shell.addEventListener('keydown', onKeyDown, { signal: sig });
  doc.addEventListener('imp-workbench-escape', (ev: Event) => {
    if (sig.aborted || !currentTaskId || ev.defaultPrevented || hasBlockingDetailOverlay()) return;
    const view = (ev as CustomEvent<{ view?: string }>).detail?.view;
    if (view && view !== 'tasks') return;
    if (cancelTitleEdit()) ev.preventDefault();
  }, { signal: sig });

  let disposed = false;
  const dispose = (): void => {
    if (disposed) return;
    disposed = true;
    if (!options?.isStandaloneDrawer) {
      mountedDetailCount.value = Math.max(0, mountedDetailCount.peek() - 1);
    }
    emitTaskTarget('', null);
    unsubParams();
    stopEpoch();
    stopDelta?.();
    stopSync?.();
    stopOutbox?.();
    storeReader.dispose();
    if (seqTimer) clearTimeout(seqTimer);
    if (touchTimer) clearTimeout(touchTimer);
    touchActive = false;
    touchDeferredRender = false;
    cancelActiveRequest();
    clearDetailState({ clearDrafts: true });
    releaseLease();
    ac.abort();
    drawer.remove();
  };

  sig.addEventListener('abort', dispose, { once: true });
  void load();

  return { refresh: () => load({ revalidate: true }), dispose };
}
