// `tasks.detail` widget + shared HTTP/reactive task mutation runtime (`specs/tasks.md` §§7.3, 7.4, 10.1 M2.2).
// Zero cross-plugin imports; uses `@imp/core/*`, `@imp/components/*`, and `./tasks_model.js`.

import { type ImpClient, getDefaultImpClient } from '@imp/core/client';
import { isSafeUrl } from '@imp/core/format';
import { type ReadonlySignal, effect, signal } from '@imp/core/reactive';
import type {
  EdgeRecord,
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
import { type ImpSelect, type SelectOption, defineSelect } from '@imp/components/select';
import { defineStateCard } from '@imp/components/state_card';

import {
  DEFAULT_TASK_DEFER_MS,
  TASKS_LIST_PATH,
  TASKS_PROPOSAL_RESOLVE_PREFIX,
  type ResolvedTaskPrincipals,
  type TaskBlockerCategory,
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
  collectTaskProfileContext,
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
  taskResolutionLabel,
  parseTaskDetailResponse,
  resolveTaskAttention,
  resolveTaskBlocker,
  resolveTaskPrincipals,
  resolveTaskProfileTarget,
  resolveTaskStallDiagnosis,
  resolveWaitingEntryKind,
  splitTaskMentionSpans,
  stripAgentPrincipal,
  taskPrincipalKey,
  taskProfileHref,
  taskProfileRoute,
  unresolvedPrereqsOf,
  viewerWaitTargetsOf,
} from './tasks_model.js';
import {
  TaskApiError,
  type TaskUpdateInput,
  type TasksOfflineCacheLike,
  type TasksOutboxState,
  applyTaskDetailOutboxOverlay,
  buildTaskRetryUpdate,
  buildTaskUnblockUpdate,
  createOfflineStateCard,
  getTasksOfflineCache,
  hasUnackedTaskCreate,
  isTaskNetworkError,
  isTasksOutboxState,
  outboxStatusBadge,
  peekTasksOutbox,
  requestTaskDetail,
  requestTaskJson,
  submitTaskDecide,
  submitTaskProposalResolve,
  submitTaskUpdate,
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

export interface TasksUiHost {
  readonly signal?: AbortSignal;
  readonly client?: Pick<ImpClient, 'fetch'>;
  readonly state?: TasksReadableState;
  readonly offlineCache?: TasksOfflineCacheLike | null;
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
  tasksMutationEpoch.value = tasksMutationEpoch.peek() + 1;
  host?.notifyMutated?.();
  host?.onRefreshSummary?.();
}

export function ensureTasksComponents(): void {
  defineBadge();
  defineButton();
  defineIcon();
  defineMarkdown();
  defineSelect();
  defineStateCard();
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
  addTextProbeHandles(task.title, out);
  addTextProbeHandles(task.summary, out);
  addTextProbeHandles(task.description, out);
  addTextProbeHandles(task.active_form, out);
  addTextProbeHandles(task.blocked_reason, out);
  addTextProbeHandles(task.parked_reason, out);
  addTextProbeHandles(task.blocker?.summary, out);
  addTextProbeHandles(task.resolution, out);
  addTextProbeHandles(task.decision?.question, out);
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
  const s = doc.createElement('span');
  s.textContent = text;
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
  let probes: Set<string> | undefined;
  if (ctx.lookupKind && norm.includes('@')) {
    probes = new Set<string>();
    for (const sp of splitTaskMentionSpans(norm)) {
      if (sp.kind === 'mention' && !sp.target.includes(':')) probes.add(sp.target);
    }
  }
  return taskProfileContextSig(ctx, probes);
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

function isolateTaskAnchor(a: HTMLElement, sig?: AbortSignal): void {
  if (isolatedLinkSet.has(a)) return;
  isolatedLinkSet.add(a);
  const lo = sig ? { signal: sig } : undefined;
  const stop = (ev: Event): void => {
    ev.stopPropagation();
  };
  a.addEventListener('pointerdown', stop, lo);
  a.addEventListener('pointerup', stop, lo);
  a.addEventListener('dblclick', stop, lo);
  a.addEventListener('click', stop, lo);
  a.addEventListener('keydown', (ev) => {
    if (isActivationKey(ev)) ev.stopPropagation();
  }, lo);
  a.addEventListener('keyup', (ev) => {
    if (isActivationKey(ev)) ev.stopPropagation();
  }, lo);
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
  isolatedLinkSet.add(a);
  const lo = sig ? { signal: sig } : undefined;
  const run = (): boolean => {
    const fn = getOpts()?.onOpenProfile;
    if (!target.id || !fn) return false;
    fn(target);
    return true;
  };
  const stop = (ev: Event): void => {
    ev.stopPropagation();
  };
  a.addEventListener('pointerdown', stop, lo);
  a.addEventListener('pointerup', stop, lo);
  a.addEventListener('dblclick', stop, lo);
  a.addEventListener('click', (ev) => {
    ev.stopPropagation();
    if (!isModifiedEvent(ev) && run()) ev.preventDefault();
  }, lo);
  a.addEventListener('keydown', (ev) => {
    if (!isActivationKey(ev)) return;
    ev.stopPropagation();
    if ((ev as KeyboardEvent).key === 'Enter' && isModifiedEvent(ev)) return;
    if (run()) ev.preventDefault();
    else if ((ev as KeyboardEvent).key === ' ') {
      ev.preventDefault();
      a.click?.();
    }
  }, lo);
  a.addEventListener('keyup', (ev) => {
    if (isActivationKey(ev)) ev.stopPropagation();
  }, lo);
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
  const a = doc.createElement('a');
  a.className = 'imp-tasks-resolution-badge imp-tasks-resolution-link';
  a.setAttribute('href', `/?view=tasks&task=${encodeURIComponent(target)}`);
  a.setAttribute('data-resolution', kind);
  a.setAttribute('data-superseded-by', target);
  a.setAttribute('aria-label', `${label} — open replacement task ${target}`);
  a.title = `${label} by ${target}`;
  a.textContent = text;
  isolatedLinkSet.add(a);
  const lo = opts?.signal ? { signal: opts.signal } : undefined;
  const stop = (ev: Event): void => {
    ev.stopPropagation();
  };
  const open = (): boolean => {
    if (!opts?.onOpenTask) return false;
    opts.onOpenTask(target);
    return true;
  };
  a.addEventListener('pointerdown', stop, lo);
  a.addEventListener('pointerup', stop, lo);
  a.addEventListener('dblclick', stop, lo);
  a.addEventListener('click', (ev) => {
    ev.stopPropagation();
    if (!isModifiedEvent(ev) && open()) ev.preventDefault();
  }, lo);
  a.addEventListener('keydown', (ev) => {
    if (!isActivationKey(ev)) return;
    ev.stopPropagation();
    if ((ev as KeyboardEvent).key === 'Enter' && isModifiedEvent(ev)) return;
    if (open()) ev.preventDefault();
    else if ((ev as KeyboardEvent).key === ' ') {
      ev.preventDefault();
      a.click?.();
    }
  }, lo);
  a.addEventListener('keyup', (ev) => {
    if (isActivationKey(ev)) ev.stopPropagation();
  }, lo);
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
    const pill = doc.createElement('span');
    pill.className = 'imp-tasks-waiting-pill';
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
    const sp = doc.createElement('span');
    sp.className = 'imp-tasks-md-link-text';
    if (kids.length > 0) {
      for (const k of kids) sp.appendChild(k);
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
    stage.appendChild(makeTextNode(doc, norm));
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
  for (const n of nodes) dst.appendChild(n);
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
  md.addEventListener('pointerdown', stopIfAnchor, lo);
  md.addEventListener('pointerup', stopIfAnchor, lo);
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
      const span = doc.createElement('span');
      span.className = 'imp-tasks-btn-label';
      setTaskInlineMarkdown(span, norm, { allowLinks: false });
      btn.appendChild(span);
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
  const box = doc.createElement('div');
  box.className = 'imp-tasks-stall';
  box.dataset['part'] = 'stall-box';
  box.dataset['tone'] = diag.tone;
  box.dataset['stallKind'] = diag.kind;
  if (opts.embedded) box.dataset['embedded'] = 'true';

  const headline = doc.createElement('div');
  headline.className = 'imp-tasks-stall-headline';
  headline.dataset['part'] = 'stall-headline';
  headline.textContent = diag.headline;
  box.appendChild(headline);

  const rows = doc.createElement('div');
  rows.className = 'imp-tasks-stall-rows';
  const addRow = (part: string, label: string, fill: (val: HTMLElement) => void, mono = false): void => {
    const row = doc.createElement('div');
    row.className = 'imp-tasks-stall-row';
    row.dataset['part'] = part;
    const key = doc.createElement('span');
    key.className = 'imp-tasks-stall-key';
    key.textContent = `${label}:`;
    const val = doc.createElement('span');
    val.className = mono ? 'imp-tasks-stall-val is-mono' : 'imp-tasks-stall-val';
    fill(val);
    row.append(key, makeTextNode(doc, ' '), val);
    rows.appendChild(row);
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
  if (rows.childNodes.length > 0) box.appendChild(rows);

  const guide = doc.createElement('p');
  guide.className = 'imp-tasks-stall-guide';
  guide.dataset['part'] = 'stall-guidance';
  guide.textContent = diag.guidance;
  box.appendChild(guide);

  if (opts.showDetail && diag.detail) {
    const det = doc.createElement('details');
    det.className = 'imp-tasks-blocker-details';
    det.dataset['part'] = 'stall-details';
    det.open = Boolean(opts.keepDetailOpen);
    const sum = doc.createElement('summary');
    sum.textContent = 'Full error & context';
    const pre = doc.createElement('pre');
    pre.className = 'imp-tasks-blocker-pre';
    pre.textContent = diag.detail;
    det.append(sum, pre);
    box.appendChild(det);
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
    row.appendChild(btn);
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
): Promise<void> {
  const trimmed = answer.trim();
  if (!trimmed) throw new Error('Reply text cannot be empty');
  if (task.decision) {
    await submitTaskDecide({
      client,
      ...(outbox !== undefined ? { outbox } : {}),
      taskId: task.id,
      input: {
        action: 'resolve',
        ...(task.decision.id ? { decision_id: task.decision.id } : {}),
        answer: trimmed,
        expected_version: task.version,
        ...(task.decision.resume_status ? { resume_status: task.decision.resume_status } : {}),
      },
      ...(storeId !== undefined ? { storeId } : {}),
      ...(signal ? { signal } : {}),
    });
  } else {
    const shouldResume = task.status === 'blocked' || task.status === 'needs_decision';
    await submitTaskUpdate({
      client,
      ...(outbox !== undefined ? { outbox } : {}),
      taskId: task.id,
      input: {
        expected_version: task.version,
        ...(shouldResume ? { status: 'in_progress' } : {}),
        reply: trimmed,
      },
      ...(storeId !== undefined ? { storeId } : {}),
      ...(signal ? { signal } : {}),
    });
  }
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
): Promise<void> {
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
    return;
  }
  await submitTaskProposalResolve({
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
  const client = host?.client ?? getDefaultImpClient();
  const outboxState = isTasksOutboxState(host?.state) ? host.state : null;
  const syncSig = host?.state?.sync ?? ctx.state.sync;
  const getCache = (): TasksOfflineCacheLike | null => getTasksOfflineCache(host?.offlineCache);
  const getStoreId = (): string | undefined => syncSig?.peek().storeId;
  const isOffline = (): boolean => syncSig?.peek().phase === 'offline';
  const getViewer = (): string | undefined => {
    const fromHost = host?.getViewerUserName?.();
    if (fromHost) return fromHost;
    const selfId = ctx.params.peek()['selfId'];
    return typeof selfId === 'string' && selfId.trim() ? selfId.trim() : undefined;
  };
  const getDeferMs = (): number => {
    const raw = host?.getSetting?.('plugins.tasks.sla.default_defer_ms');
    return typeof raw === 'number' && Number.isFinite(raw) && raw >= 60_000 ? raw : DEFAULT_TASK_DEFER_MS;
  };
  const updateTask = (taskId: string, input: TaskUpdateInput) => {
    const storeId = getStoreId();
    return submitTaskUpdate({
      client,
      outbox: outboxState,
      taskId,
      input,
      ...(storeId !== undefined ? { storeId } : {}),
      signal: sig,
    });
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
  drawer.addEventListener('imp-close', () => {
    if (!sig.aborted && currentTaskId) closeDetail();
  }, { signal: sig });
  if (doc.defaultView) {
    const win = doc.defaultView;
    win.addEventListener('resize', () => {
      const m = detailDrawerMode(win);
      if (drawer.dataset['drawerMode'] !== m) drawer.dataset['drawerMode'] = m;
    }, { signal: sig });
  }

  const shell = doc.createElement('section');
  shell.className = 'imp-tasks-detail';
  shell.setAttribute('aria-label', 'Task detail');
  shell.setAttribute('data-part', 'scroll');
  shell.tabIndex = 0;
  drawer.appendChild(shell);
  root.replaceChildren(drawer);

  const rawInitTask = ctx.params.peek()['task'];
  let currentTaskId = typeof rawInitTask === 'string' ? rawInitTask.trim() : '';
  let baseDetail: TaskDetailPayload | null = null;
  let detail: TaskDetailPayload | null = null;
  let pendingStatus: PendingStatus | null = null;
  let offlineUncached = false;
  let notFound = false;
  let loading = false;
  let errorMsg: string | null = null;
  const recomputeDetail = (): void => {
    const projected = applyTaskDetailOutboxOverlay(currentTaskId, baseDetail, peekTasksOutbox(outboxState), getStoreId());
    detail = projected.detail;
    pendingStatus = projected.pendingStatus;
  };
  let mutating = false;
  let reqAc: AbortController | null = null;
  let lastRenderKey = '';
  let renderedTaskId = '';
  let deferredRender = false;
  let editingTitle = false;
  let showFullThread = false;
  let replyMode: 'reply' | 'changes' = 'reply';
  let currentProfileCtx: TaskProfileContext = {};
  let ageEls: Array<{ readonly el: HTMLElement; readonly ts: number }> = [];
  let mdCache = new Map<string, ImpMarkdown>();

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
  const statusSel = doc.createElement('imp-select') as ImpSelect;
  statusSel.className = 'imp-tasks-select';
  statusSel.size = 'sm';
  statusSel.placeholder = 'Status';
  statusSel.dataset['taskField'] = 'status';
  statusSel.setAttribute('aria-label', 'Task status');
  statusSel.options = TASK_STATUS_OPTIONS;
  statusSel.addEventListener(
    'imp-change',
    () => {
      const cur = detail?.task;
      if (!cur) return;
      const nextStatus = statusSel.value as TaskStatus;
      if (nextStatus === cur.status) return;
      void runMutation(() => updateTask(cur.id, { expected_version: cur.version, status: nextStatus }));
    },
    { signal: sig },
  );

  const prioSel = doc.createElement('imp-select') as ImpSelect;
  prioSel.className = 'imp-tasks-select';
  prioSel.size = 'sm';
  prioSel.placeholder = 'P0';
  prioSel.dataset['taskField'] = 'priority';
  prioSel.setAttribute('aria-label', 'Task priority');
  prioSel.options = TASK_PRIORITY_OPTIONS;
  prioSel.addEventListener(
    'imp-change',
    () => {
      const cur = detail?.task;
      if (!cur) return;
      const nextPrio = Number(prioSel.value);
      if (!Number.isFinite(nextPrio) || nextPrio === cur.priority) return;
      void runMutation(() => updateTask(cur.id, { expected_version: cur.version, priority: nextPrio }));
    },
    { signal: sig },
  );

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
      for (const rel of [...detail.ancestors, ...detail.children]) {
        addTextProbeHandles(rel.title, probes);
      }
      profileSig = taskProfileContextSig(currentProfileCtx, probes);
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
    const renderKey = JSON.stringify([
      currentTaskId,
      loading && !detail,
      offlineUncached && !detail,
      pendingStatus,
      errorMsg,
      mutating,
      editingTitle,
      showFullThread,
      replyMode,
      viewer ?? '',
      profileSig,
      principals,
      detailBlocker,
      detailStall,
      deferLabel,
      detail,
    ]);
    if (renderKey === lastRenderKey) {
      for (const { el, ts } of ageEls) {
        const nextAge = formatRelativeAge(ts);
        if (el.textContent !== nextAge) el.textContent = nextAge;
      }
      return;
    }
    const sameTask = currentTaskId.length > 0 && currentTaskId === renderedTaskId;
    if (sameTask && detail && !mutating) {
      const openSel = shell.querySelector<ImpSelect>('imp-select[open]');
      if (openSel) {
        if (!deferredRender) {
          deferredRender = true;
          openSel.addEventListener(
            'imp-open-change',
            () => {
              if (!openSel.open && deferredRender && !sig.aborted) {
                deferredRender = false;
                queueMicrotask(() => {
                  if (!sig.aborted) render();
                });
              }
            },
            { once: true, signal: sig },
          );
        }
        return;
      }
    }
    deferredRender = false;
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
    const activeEl = sameTask && detail ? doc.activeElement : null;
    const focusedSel =
      activeEl && statusSel.contains(activeEl)
        ? statusSel
        : activeEl && prioSel.contains(activeEl)
          ? prioSel
          : null;
    if (statusSel.open) statusSel.open = false;
    if (prioSel.open) prioSel.open = false;
    const nextMdCache = new Map<string, ImpMarkdown>();
    const mountCachedMd = (slot: string, hostEl: HTMLElement, text: string): void => {
      const md = setTaskBlockMarkdown(hostEl, text, mdOpts, sameTask ? mdCache.get(slot) : undefined);
      nextMdCache.set(slot, md);
    };
    lastRenderKey = renderKey;
    renderedTaskId = detail ? currentTaskId : '';
    ageEls = [];
    const commit = (...nodes: Node[]): void => {
      mdCache = nextMdCache;
      shell.replaceChildren(...nodes);
      flushTaskMarkdown(shell);
      const targetTop = sameTask ? prevScrollTop : 0;
      if (shell.scrollTop !== targetTop) shell.scrollTop = targetTop;
    };
    if (!currentTaskId) {
      const empty = doc.createElement('div');
      empty.className = 'imp-tasks-detail-empty';
      empty.textContent = 'Select a task to inspect details, dependencies, and history.';
      commit(empty);
      return;
    }

    if (loading && !detail) {
      const card = doc.createElement('imp-state-card') as HTMLElement & { kind: string; heading: string; description: string };
      card.kind = 'loading';
      card.heading = `Loading ${currentTaskId}`;
      card.description = 'Fetching task details, dependencies, and timeline…';
      commit(card);
      return;
    }

    if (offlineUncached && !detail) {
      const card = createOfflineStateCard(
        doc,
        'Task not available offline',
        'This task has not been cached on this device yet. Reconnect to view it.',
      );
      const closeBtn = createBtnEl(doc, 'Close', { variant: 'ghost', onClick: closeDetail });
      closeBtn.setAttribute('slot', 'actions');
      card.appendChild(closeBtn);
      commit(card);
      return;
    }

    if (errorMsg && !detail) {
      const errBox = doc.createElement('div');
      errBox.className = 'imp-tasks-error';
      const msg = doc.createElement('span');
      msg.textContent = errorMsg;
      const retry = createBtnEl(doc, 'Retry', { onClick: () => void load() });
      const closeBtn = createBtnEl(doc, 'Close', { variant: 'ghost', onClick: closeDetail });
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
    const patchTask = (payload: Record<string, unknown>): Promise<unknown> =>
      postTaskJson(client, 'PATCH', `${TASKS_LIST_PATH}/${encodeURIComponent(t.id)}`, { expected_version: t.version, ...payload }, getStoreId(), sig);

    // Header
    const head = doc.createElement('header');
    head.className = 'imp-tasks-detail-head';

    const headTop = doc.createElement('div');
    headTop.className = 'imp-tasks-detail-head-top';

    const idEl = doc.createElement('code');
    idEl.className = 'imp-tasks-id';
    idEl.textContent = t.id;
    idEl.title = 'Click to copy task ID';
    idEl.addEventListener('click', () => {
      void doc.defaultView?.navigator?.clipboard?.writeText?.(t.id).catch(() => {});
    });

    const badges = doc.createElement('div');
    badges.className = 'imp-tasks-badges';
    badges.append(createBadgeEl(doc, statusLabel(t.status), statusTone(t.status)));
    const headResBadge = createTaskResolutionBadge(doc, t, {
      onOpenTask: (taskId) => navigateParams({ task: taskId }),
      signal: sig,
    });
    if (headResBadge) badges.append(headResBadge);
    badges.append(createBadgeEl(doc, `P${t.priority}`, priorityTone(t.priority), 'outline'));
    if (att) {
      const bm = ATTENTION_BUCKET_META[att.reason];
      const ab = createBadgeEl(doc, bm.label, bm.tone);
      ab.dataset['part'] = 'attention-badge';
      badges.append(ab);
    }
    if (isContainerTask(t)) {
      badges.append(createBadgeEl(doc, 'Container', 'info', 'outline'));
    }
    const obBadge = outboxStatusBadge(pendingStatus);
    if (obBadge) {
      badges.append(createBadgeEl(doc, obBadge.label, obBadge.tone, 'outline'));
    }

    const closeBtn = createBtnEl(doc, 'Close', {
      variant: 'ghost',
      title: 'Close detail (Escape)',
      onClick: closeDetail,
    });
    closeBtn.dataset['action'] = 'close-detail';
    headTop.append(idEl, badges, closeBtn);

    if (detail.ancestors.length > 0) {
      const crumbs = doc.createElement('nav');
      crumbs.className = 'imp-tasks-breadcrumbs';
      crumbs.setAttribute('aria-label', 'Workstream');
      [...detail.ancestors].reverse().forEach((anc, idx) => {
        if (idx > 0) crumbs.appendChild(makeTextNode(doc, ' / '));
        crumbs.appendChild(
          createTaskMarkdownTitleEl(doc, anc.title || anc.id, 'imp-tasks-crumb-btn', () => navigateParams({ tab: 'explore', focus: anc.id }), mdOpts),
        );
      });
      head.append(headTop, crumbs);
    } else {
      head.appendChild(headTop);
    }

    if (editingTitle) {
      const tf = doc.createElement('form');
      tf.className = 'imp-tasks-reply-form';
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
        void runMutation(() => patchTask({ title: nextTitle }));
      });
      tf.append(
        ti,
        createBtnEl(doc, 'Save', { variant: 'primary', disabled: mutating, onClick: () => tf.requestSubmit() }),
        createBtnEl(doc, 'Cancel', { variant: 'ghost', disabled: mutating, onClick: () => { editingTitle = false; render(); } }),
      );
      head.appendChild(tf);
    } else {
      const titleEl = doc.createElement('h2');
      titleEl.className = 'imp-tasks-detail-title';
      titleEl.title = 'Double-click to edit title';
      setTaskInlineMarkdown(titleEl, t.title, mdOpts);
      titleEl.addEventListener('dblclick', () => {
        if (mutating) return;
        editingTitle = true;
        render();
        shell.querySelector<HTMLInputElement>('input[aria-label="Edit task title"]')?.focus({ preventScroll: true });
      });
      head.appendChild(titleEl);
    }

    if (errorMsg) {
      const warn = doc.createElement('div');
      warn.className = 'imp-tasks-inline-error';
      warn.textContent = errorMsg;
      head.appendChild(warn);
    }

    // Inline controls & context-sensitive quick actions
    const controls = doc.createElement('div');
    controls.className = 'imp-tasks-detail-controls';

    statusSel.disabled = mutating;
    statusSel.value = t.status;
    prioSel.disabled = mutating;
    prioSel.value = String(t.priority);

    controls.append(statusSel, prioSel);
    if (att?.reason === 'review') {
      controls.append(
        createBtnEl(doc, 'Approve', { variant: 'primary', disabled: mutating, onClick: () => void runMutation(() => patchTask({ verdict: 'approve' })) }),
        createBtnEl(doc, 'Request changes', {
          variant: 'outline',
          disabled: mutating,
          onClick: () => {
            replyMode = 'changes';
            render();
            shell.querySelector<HTMLInputElement>('[data-part="decision-reply"]')?.focus({ preventScroll: true });
          },
        }),
      );
    } else if (att?.reason === 'triage') {
      const rmWait = viewerWaits.length > 0 ? { waiting_on: { remove: viewerWaits, reason: 'cleared' } } : {};
      controls.append(
        createBtnEl(doc, 'Accept', { variant: 'primary', disabled: mutating, onClick: () => void runMutation(() => patchTask({ remove_tags: ['triage'], ...rmWait })) }),
        createBtnEl(doc, 'Reject', { variant: 'danger', disabled: mutating, onClick: () => void runMutation(() => patchTask({ status: 'archived', resolution: 'wontfix', remove_tags: ['triage'], ...rmWait })) }),
      );
    }
    if (att && !detailStall) {
      controls.append(
        createBtnEl(doc, deferLabel, {
          variant: 'ghost',
          disabled: mutating,
          title: `Snooze from Needs You for ${deferDur}`,
          onClick: () => void runMutation(() => deferTask(client, t, deferMs, getStoreId(), sig)),
        }),
      );
    }
    if (viewerWaits.length > 0) {
      controls.append(
        createBtnEl(doc, 'Clear wait', {
          variant: 'ghost',
          disabled: mutating,
          onClick: () => void runMutation(() => patchTask({ waiting_on: { remove: viewerWaits, reason: 'cleared' } })),
        }),
      );
    }
    controls.append(
      createBtnEl(doc, 'Focus in Explore', {
        variant: 'outline',
        onClick: () => navigateParams({ tab: 'explore', focus: t.id }),
      }),
    );
    head.appendChild(controls);

    const body = doc.createElement('div');
    body.className = 'imp-tasks-detail-body';

    const unresolvedPrereqs = unresolvedPrereqsOf(t, new Map());
    const unresolvedCount = Math.max(unresolvedPrereqs.length, detailBlocker?.dependency_count ?? 0);

    // Top-of-detail blocker explanation + expandable full error/context
    if (detailBlocker) {
      const tone = blockerTone(detailBlocker.category);
      const blkCard = doc.createElement('section');
      blkCard.className = 'imp-tasks-detail-blocker';
      blkCard.setAttribute('data-category', detailBlocker.category);
      blkCard.setAttribute('data-tone', tone);

      const blkHead = doc.createElement('div');
      blkHead.className = 'imp-tasks-detail-blocker-head';
      const blkTitle = doc.createElement('span');
      blkTitle.className = 'imp-tasks-section-label';
      blkTitle.textContent = t.status === 'blocked' ? 'Why blocked' : 'Prerequisite gate';
      blkHead.append(blkTitle, createBadgeEl(doc, detailBlocker.label, tone, 'outline'));
      if (detailBlocker.circuit_open) {
        blkHead.append(createBadgeEl(doc, 'Circuit open', 'danger', 'outline'));
      }
      if (unresolvedCount > 0 && detailBlocker.category !== 'dependency') {
        blkHead.append(createBadgeEl(doc, formatBlockedByTasks(unresolvedCount), 'info', 'outline'));
      }

      const blkSum = doc.createElement('p');
      blkSum.className = 'imp-tasks-detail-blocker-summary';
      setTaskInlineMarkdown(blkSum, detailBlocker.summary, mdOpts);
      blkCard.append(blkHead, blkSum);

      if (detailBlocker.detail) {
        const det = doc.createElement('details');
        det.className = 'imp-tasks-blocker-details';
        det.open = keepBlockerOpen;
        const sum = doc.createElement('summary');
        sum.textContent = detailBlocker.category === 'failure' ? 'Full error & context' : 'Full blocker details';
        const pre = doc.createElement('pre');
        pre.className = 'imp-tasks-blocker-pre';
        pre.textContent = detailBlocker.detail;
        det.append(sum, pre);
        blkCard.appendChild(det);
      }
      body.appendChild(blkCard);
    }

    // Needs You / decision / waiting action banner
    const waitingOnViewer = isWaitingOnYouTask(t, viewer);
    if (t.decision || waitingOnViewer || att) {
      const decCard = doc.createElement('section');
      decCard.className = 'imp-tasks-detail-decision';
      if (att) decCard.dataset['attentionReason'] = att.reason;
      if (detailStall && !t.decision) decCard.dataset['tone'] = detailStall.tone;
      const decHead = doc.createElement('div');
      decHead.className = 'imp-tasks-section-head';
      const decTitle = doc.createElement('div');
      decTitle.className = 'imp-tasks-section-label';
      decTitle.textContent = t.decision
        ? 'Decision needed'
        : att
          ? ATTENTION_BUCKET_META[att.reason].label
          : 'Waiting on you';
      decHead.appendChild(decTitle);
      const blast = Math.max(att?.unblocks_count ?? 0, detail.readiness_unblocks_count);
      if (blast > 0) {
        decHead.appendChild(createBadgeEl(doc, `unblocks ${blast} task${blast === 1 ? '' : 's'}`, 'warn', 'outline'));
      }
      decCard.appendChild(decHead);

      if (detailStall && !t.decision) {
        decCard.appendChild(renderTaskStallBox(doc, detailStall, mdOpts, {
          embedded: true,
          showDetail: !detailBlocker?.detail,
          keepDetailOpen: keepStallOpen,
        }));
        const stallRow = doc.createElement('div');
        stallRow.className = 'imp-tasks-options-row';
        appendTaskStallActions(doc, stallRow, detailStall, {
          deferLabel,
          deferDuration: deferDur,
          disabled: mutating,
          onRetry: () => void runMutation(() => updateTask(t.id, buildTaskRetryUpdate(t.version))),
          onUnblock: () => void runMutation(() => updateTask(t.id, buildTaskUnblockUpdate(t.version))),
          onPark: () => void runMutation(() => patchTask({ status: 'blocked', blocked_kind: 'parked', add_tags: ['parked'] })),
          onDefer: () => void runMutation(() => deferTask(client, t, deferMs, getStoreId(), sig)),
        });
        decCard.appendChild(stallRow);
      } else {
        const decQ = doc.createElement('div');
        decQ.className = 'imp-tasks-decision-question';
        mountCachedMd(
          'decision',
          decQ,
          t.decision?.question || att?.ask || t.blocked_reason || t.parked_reason || detailBlocker?.summary || t.summary || 'Reply to unblock this task.',
        );
        decCard.appendChild(decQ);
      }
      if (t.decision?.requested_by) {
        const decMeta = doc.createElement('div');
        decMeta.className = 'imp-tasks-decision-meta';
        decMeta.append(
          makeTextNode(doc, 'Requested by '),
          createTaskPrincipalNode(doc, t.decision.requested_by, mdOpts),
        );
        decCard.appendChild(decMeta);
      }

      if (t.decision && t.decision.options.length > 0) {
        const optsRow = doc.createElement('div');
        optsRow.className = 'imp-tasks-options-row';
        for (const optText of t.decision.options) {
          optsRow.appendChild(
            createBtnEl(doc, optText, {
              variant: 'primary',
              className: 'imp-tasks-md-btn',
              markdown: true,
              disabled: mutating,
              onClick: () => {
                void runMutation(() => submitTaskDecisionOrUnblock(client, t, optText, getStoreId(), sig, outboxState));
              },
            }),
          );
        }
        decCard.appendChild(optsRow);
      }

      if (!detailStall || t.decision || waitingOnViewer) {
        const isChanges = replyMode === 'changes' && att?.reason === 'review';
        const replyForm = doc.createElement('form');
        replyForm.className = 'imp-tasks-reply-form';
        const replyInput = doc.createElement('input');
        replyInput.type = 'text';
        replyInput.className = 'imp-tasks-input';
        replyInput.dataset['part'] = 'decision-reply';
        replyInput.placeholder = isChanges ? 'Note for requested changes…' : 'Write answer or unblock note…';
        replyInput.disabled = mutating;
        const replyBtn = createBtnEl(doc, isChanges ? 'Send changes' : 'Reply', {
          variant: 'secondary',
          disabled: mutating,
          onClick: () => replyForm.requestSubmit(),
        });
        replyForm.addEventListener('submit', (ev) => {
          ev.preventDefault();
          const val = replyInput.value.trim();
          if (!val) return;
          if (isChanges) {
            replyMode = 'reply';
            void runMutation(() => patchTask({ verdict: 'changes', reply: val }));
          } else {
            void runMutation(() => submitTaskDecisionOrUnblock(client, t, val, getStoreId(), sig, outboxState));
          }
        });
        replyForm.append(replyInput, replyBtn);
        decCard.appendChild(replyForm);
      }
      body.appendChild(decCard);
    }

    // Change / PR & diff card (§7.4 item 3)
    const ch = t.change;
    const revHist = detail.review_history ?? [];
    if (ch || revHist.length > 0) {
      const chSec = doc.createElement('section');
      chSec.className = 'imp-tasks-change-card';
      chSec.dataset['part'] = 'change-card';
      const chHead = doc.createElement('div');
      chHead.className = 'imp-tasks-section-head';
      const chLbl = doc.createElement('h3');
      chLbl.className = 'imp-tasks-section-label';
      chLbl.textContent = 'Change & diff';
      chHead.appendChild(chLbl);
      if (ch?.state) chHead.appendChild(createBadgeEl(doc, ch.state, ch.promoted_rev ? 'ok' : 'info'));
      chSec.appendChild(chHead);

      const chMeta = doc.createElement('div');
      chMeta.className = 'imp-tasks-chip-row';
      const changeRef = ch?.submitted_change ?? ch?.pending_change ?? ch?.promoted_rev ?? null;
      if (changeRef) {
        const refEl = doc.createElement('code');
        refEl.className = 'imp-tasks-id';
        refEl.textContent = changeRef;
        chMeta.appendChild(refEl);
      }
      if (ch?.diff_stat) {
        const ds = ch.diff_stat;
        const filesNote = typeof ds.files === 'number' ? ` · ${ds.files} file${ds.files === 1 ? '' : 's'}` : '';
        chMeta.appendChild(createBadgeEl(doc, `+${ds.additions}/-${ds.deletions}${filesNote}`, 'neutral', 'outline'));
      }
      if (ch?.batch_tier) chMeta.appendChild(createBadgeEl(doc, ch.batch_tier, 'neutral', 'outline'));
      if (ch?.peel_count && ch.peel_count > 0) {
        chMeta.appendChild(createBadgeEl(doc, `peeled ${ch.peel_count}x`, 'danger', 'outline'));
      }
      if (t.review) {
        const q = t.review.required_approvals > 1 ? ` · ${t.review.approvals}/${t.review.required_approvals}` : '';
        chMeta.appendChild(createBadgeEl(doc, `r${t.review.round}${q}`, 'info', 'outline'));
      }
      if (changeRef) {
        const diffHref = `/?view=diff&change=${encodeURIComponent(changeRef)}`;
        const diffA = doc.createElement('a');
        diffA.className = 'imp-tasks-ext-link';
        diffA.setAttribute('href', diffHref);
        diffA.textContent = 'Open diff';
        diffA.addEventListener('click', (ev) => {
          if (isModifiedEvent(ev)) return;
          ev.preventDefault();
          navigateRoute({ view: 'diff', change: changeRef });
        });
        chMeta.appendChild(diffA);
      }
      if (ch?.review_url && isSafeUrl(ch.review_url)) {
        const revA = doc.createElement('a');
        revA.className = 'imp-tasks-ext-link';
        revA.setAttribute('href', ch.review_url);
        revA.setAttribute('target', '_blank');
        revA.setAttribute('rel', 'noopener noreferrer');
        revA.textContent = 'Open review';
        chMeta.appendChild(revA);
      }
      if (chMeta.childNodes.length > 0) chSec.appendChild(chMeta);

      if (ch && ch.conflict_files.length > 0) {
        const cf = doc.createElement('div');
        cf.className = 'imp-tasks-history-row';
        cf.textContent = `Conflicts: ${ch.conflict_files.join(', ')}`;
        chSec.appendChild(cf);
      }
      for (const rv of revHist.slice(-5)) {
        const rr = doc.createElement('div');
        rr.className = 'imp-tasks-history-row';
        rr.append(
          createTaskPrincipalNode(doc, rv.reviewer, mdOpts),
          makeTextNode(doc, ` · ${rv.verdict}${rv.comment ? ` — ${rv.comment}` : ''}`),
        );
        chSec.appendChild(rr);
      }
      body.appendChild(chSec);
    }

    // Metadata + summary + description
    const metaGrid = doc.createElement('div');
    metaGrid.className = 'imp-tasks-meta-grid';
    const addMeta = (k: string, fill: string | ((val: HTMLElement) => void)): HTMLSpanElement => {
      const row = doc.createElement('div');
      row.className = 'imp-tasks-meta-row';
      const kk = doc.createElement('span');
      kk.className = 'imp-tasks-meta-key';
      kk.textContent = k;
      const vv = doc.createElement('span');
      vv.className = 'imp-tasks-meta-val';
      if (typeof fill === 'string') vv.textContent = fill;
      else fill(vv);
      row.append(kk, vv);
      metaGrid.appendChild(row);
      return vv;
    };
    const resolved = principals;
    const ownerKey = taskPrincipalKey(resolved.owner, currentProfileCtx);
    const workerKey = taskPrincipalKey(resolved.worker, currentProfileCtx);
    const assigneeKey = taskPrincipalKey(resolved.assignee, currentProfileCtx);
    if (resolved.worker && workerKey !== ownerKey) {
      addMeta('Worker', (vv) => vv.appendChild(createTaskPrincipalNode(doc, resolved.worker, mdOpts)));
    }
    if (resolved.assignee && assigneeKey !== ownerKey && assigneeKey !== workerKey) {
      addMeta('Assignee', (vv) => vv.appendChild(createTaskPrincipalNode(doc, resolved.assignee, mdOpts)));
    }
    if (resolved.owner) {
      addMeta('Owner', (vv) => vv.appendChild(createTaskPrincipalNode(doc, resolved.owner, mdOpts)));
    }
    if (resolved.reviewers.length > 0) {
      addMeta(resolved.reviewers.length === 1 ? 'Reviewer' : 'Reviewers', (vv) => {
        resolved.reviewers.forEach((rev, idx) => {
          if (idx > 0) vv.appendChild(makeTextNode(doc, ', '));
          vv.appendChild(createTaskPrincipalNode(doc, rev, mdOpts));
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
          if (badge) vv.appendChild(badge);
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
    body.appendChild(metaGrid);

    if (t.summary || t.description) {
      const descSec = doc.createElement('section');
      descSec.className = 'imp-tasks-detail-section';
      const h = doc.createElement('h3');
      h.className = 'imp-tasks-section-label';
      h.textContent = 'Summary';
      descSec.appendChild(h);
      if (t.summary) {
        const sumEl = doc.createElement('div');
        sumEl.className = 'imp-tasks-prose';
        mountCachedMd('summary', sumEl, t.summary);
        descSec.appendChild(sumEl);
      }
      if (t.description && t.description !== t.summary) {
        const descEl = doc.createElement('div');
        descEl.className = t.summary ? 'imp-tasks-prose imp-tasks-prose-muted' : 'imp-tasks-prose';
        mountCachedMd('description', descEl, t.description);
        descSec.appendChild(descEl);
      }
      body.appendChild(descSec);
    }

    // Waiting-on badges
    const allWaiting = [...(t.waiting_on ?? []), ...(t.descendant_waiting ?? [])];
    if (allWaiting.length > 0) {
      const wSec = doc.createElement('section');
      wSec.className = 'imp-tasks-detail-section';
      const h = doc.createElement('h3');
      h.className = 'imp-tasks-section-label';
      h.textContent = 'Waiting on';
      const list = doc.createElement('div');
      list.className = 'imp-tasks-chip-row';
      for (const w of allWaiting) {
        list.appendChild(createTaskWaitingBadge(doc, w, mdOpts));
      }
      wSec.append(h, list);
      body.appendChild(wSec);
    }

    // Steps & acceptance
    if (t.acceptance && t.acceptance.length > 0) {
      const aSec = doc.createElement('section');
      aSec.className = 'imp-tasks-detail-section';
      const h = doc.createElement('h3');
      h.className = 'imp-tasks-section-label';
      h.textContent = 'Acceptance criteria';
      const list = doc.createElement('div');
      list.className = 'imp-tasks-list-md';
      mountCachedMd('acceptance', list, formatTaskMarkdownList(t.acceptance));
      aSec.append(h, list);
      body.appendChild(aSec);
    }

    if (t.steps && t.steps.length > 0) {
      const sSec = doc.createElement('section');
      sSec.className = 'imp-tasks-detail-section';
      const h = doc.createElement('h3');
      h.className = 'imp-tasks-section-label';
      h.textContent = 'Steps';
      const list = doc.createElement('div');
      list.className = 'imp-tasks-list-md';
      mountCachedMd('steps', list, formatTaskMarkdownList(t.steps));
      sSec.append(h, list);
      body.appendChild(sSec);
    }

    // Typed edges: Parent & Subtasks (subtask_of / child_of)
    if (detail.ancestors.length > 0 || detail.children.length > 0) {
      const hierSec = doc.createElement('section');
      hierSec.className = 'imp-tasks-detail-section';
      hierSec.dataset['edgeGroup'] = 'hierarchy';
      const h = doc.createElement('h3');
      h.className = 'imp-tasks-section-label';
      const childDone = detail.children.filter((c) => c.status === 'done').length;
      const childTotal = detail.children.filter((c) => c.status !== 'archived').length;
      h.textContent = detail.children.length > 0 ? `Hierarchy · ${childDone}/${childTotal} done` : 'Hierarchy';
      hierSec.appendChild(h);

      if (detail.ancestors.length > 0) {
        const parent = detail.ancestors[0]!;
        const pRow = doc.createElement('div');
        pRow.className = 'imp-tasks-link-row';
        const pBtn = createTaskMarkdownTitleEl(
          doc,
          `Parent: ${normalizeTaskInlineMarkdown(parent.title)}`,
          'imp-tasks-link-btn',
          () => navigateParams({ task: parent.id }),
          mdOpts,
        );
        const isAutoGrouped = t.tags.some((tag) => tag.toLowerCase() === 'auto_grouped');
        const unparentBtn = createBtnEl(doc, isAutoGrouped ? 'Ungroup' : 'Unparent', {
          variant: 'ghost',
          disabled: mutating,
          onClick: () => {
            void runMutation(() => updateTask(t.id, { parent_id: '', expected_version: t.version }));
          },
        });
        pRow.append(pBtn, unparentBtn);
        hierSec.appendChild(pRow);
      }

      if (detail.children.length > 0) {
        const cList = doc.createElement('div');
        cList.className = 'imp-tasks-sublist';
        for (const c of detail.children) {
          const cRow = doc.createElement('div');
          cRow.className = 'imp-tasks-link-row';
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
            const note = doc.createElement('span');
            note.className = 'imp-tasks-frontier-active';
            note.title = cb.summary;
            setTaskInlineMarkdown(note, cb.summary, mdOpts);
            cRow.appendChild(note);
          }
          cList.appendChild(cRow);
          const childResBadge = createTaskResolutionBadge(doc, c, {
            onOpenTask: (taskId) => navigateParams({ task: taskId }),
            signal: sig,
          });
          if (childResBadge) cRow.append(childResBadge);
        }
        hierSec.appendChild(cList);
      }
      body.appendChild(hierSec);
    }

    // Typed edges: Depends on (normalized depends_on / blocks)
    const depSec = doc.createElement('section');
    depSec.className = 'imp-tasks-detail-section';
    depSec.dataset['edgeGroup'] = 'depends_on';
    const depH = doc.createElement('h3');
    depH.className = 'imp-tasks-section-label';
    depH.textContent = unresolvedCount > 0
      ? `Depends on · ${formatBlockedByTasks(unresolvedCount)}`
      : 'Depends on';
    depSec.appendChild(depH);

    if (t.prerequisites.length > 0) {
      for (const p of t.prerequisites) {
        const row = doc.createElement('div');
        row.className = 'imp-tasks-link-row';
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
          const stub = doc.createElement('span');
          stub.className = 'imp-tasks-stub';
          stub.textContent = p.stub || (p.deleted ? `Deleted prerequisite (${p.id})` : `Prerequisite unavailable (${p.id})`);
          row.appendChild(stub);
        }
        row.appendChild(
          createBtnEl(doc, 'Unlink', {
            variant: 'ghost',
            disabled: mutating,
            onClick: () => {
              void runMutation(() => updateTask(t.id, { remove_depends_on: [p.id], expected_version: t.version }));
            },
          }),
        );
        depSec.appendChild(row);
      }
    }

    const addDepForm = doc.createElement('form');
    addDepForm.className = 'imp-tasks-reply-form';
    const addDepInput = doc.createElement('input');
    addDepInput.type = 'text';
    addDepInput.className = 'imp-tasks-input';
    addDepInput.placeholder = 'Add prerequisite task ID…';
    addDepInput.disabled = mutating;
    const addDepBtn = createBtnEl(doc, 'Add', {
      variant: 'outline',
      disabled: mutating,
      onClick: () => addDepForm.requestSubmit(),
    });
    addDepForm.addEventListener('submit', (ev) => {
      ev.preventDefault();
      const depId = addDepInput.value.trim();
      if (!depId) return;
      void runMutation(() => updateTask(t.id, { add_depends_on: [depId], expected_version: t.version }));
    });
    addDepForm.append(addDepInput, addDepBtn);
    depSec.appendChild(addDepForm);
    body.appendChild(depSec);

    const appendEdgeList = (group: string, label: string, entries: readonly TaskPrereqEntry[]): void => {
      if (entries.length === 0) return;
      const sec = doc.createElement('section');
      sec.className = 'imp-tasks-detail-section';
      sec.dataset['edgeGroup'] = group;
      const h = doc.createElement('h3');
      h.className = 'imp-tasks-section-label';
      h.textContent = group === 'unblocks' ? formatUnblocksTasks(entries.length) : `${label} (${entries.length})`;
      sec.appendChild(h);
      for (const e of entries) {
        const row = doc.createElement('div');
        row.className = 'imp-tasks-link-row';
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
          const stub = doc.createElement('span');
          stub.className = 'imp-tasks-stub';
          stub.textContent = e.stub || `Unavailable (${e.id})`;
          row.appendChild(stub);
        }
        sec.appendChild(row);
      }
      body.appendChild(sec);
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
      const actSec = doc.createElement('section');
      actSec.className = 'imp-tasks-detail-section';
      actSec.dataset['edgeGroup'] = 'actors';
      const ah = doc.createElement('h3');
      ah.className = 'imp-tasks-section-label';
      ah.textContent = 'Actor edges';
      const row = doc.createElement('div');
      row.className = 'imp-tasks-chip-row';
      for (const a of edges.assigned_to) row.appendChild(createTaskPrincipalBadge(doc, a, mdOpts));
      for (const r of edges.review_by) row.appendChild(createTaskPrincipalBadge(doc, r, mdOpts));
      actSec.append(ah, row);
      body.appendChild(actSec);
    }

    // Derived from (origins with deleted-origin stub handling)
    if (t.origins.length > 0) {
      const oSec = doc.createElement('section');
      oSec.className = 'imp-tasks-detail-section';
      oSec.dataset['edgeGroup'] = 'derived_from';
      const oh = doc.createElement('h3');
      oh.className = 'imp-tasks-section-label';
      oh.textContent = 'Derived from';
      oSec.appendChild(oh);
      for (const o of t.origins) {
        const row = doc.createElement('div');
        row.className = 'imp-tasks-origin-row';
        if (o.exists && !o.deleted) {
          const title = doc.createElement('div');
          title.className = 'imp-tasks-origin-title imp-tasks-md-inline';
          appendTaskInlineMarkdown(title, o.title || o.handle, mdOpts);
          if (o.author) {
            const auth = doc.createElement('span');
            auth.className = 'imp-tasks-origin-author';
            auth.append(makeTextNode(doc, ' · '), createTaskPrincipalNode(doc, o.author, mdOpts));
            title.appendChild(auth);
          }
          if (o.thread_id || o.channel) {
            const chName = o.channel ?? t.channel ?? 'main';
            const thId = o.thread_id ?? o.id;
            const link = doc.createElement('a');
            link.className = 'imp-tasks-ext-link';
            link.setAttribute('href', `/?view=chat&channel=${encodeURIComponent(chName)}&thread=${encodeURIComponent(thId)}`);
            link.textContent = 'Open in Chat';
            link.addEventListener('click', (ev) => {
              if (isModifiedEvent(ev)) return;
              ev.preventDefault();
              navigateRoute({ view: 'chat', channel: chName, thread: thId });
            });
            title.append(makeTextNode(doc, ' · '), link);
          }
          row.appendChild(title);
          if (o.text) {
            const snippet = doc.createElement('div');
            snippet.className = 'imp-tasks-origin-text';
            mountCachedMd(`origin:${o.id}`, snippet, o.text);
            row.appendChild(snippet);
          }
        } else {
          const stub = doc.createElement('span');
          stub.className = 'imp-tasks-stub';
          stub.textContent = o.stub || (o.deleted ? `Origin message deleted (${o.handle})` : `Origin unavailable (${o.handle})`);
          row.appendChild(stub);
        }
        oSec.appendChild(row);
      }
      body.appendChild(oSec);
    }

    // Inline shared thread (§7.4 item 5)
    const threadMsgs = detail.thread ?? [];
    const threadId = detail.thread_id ?? t.discussion_thread_id ?? t.thread_id ?? null;
    if (threadMsgs.length > 0 || threadId) {
      const thSec = doc.createElement('section');
      thSec.className = 'imp-tasks-detail-section imp-tasks-thread';
      thSec.dataset['part'] = 'thread';
      const scoped = threadMsgs.filter(
        (m) => !m.node_id || m.node_id === t.id || m.id === t.origin_message_id || m.id === threadId,
      );
      const shown = showFullThread || scoped.length === threadMsgs.length ? threadMsgs : scoped;
      const thHead = doc.createElement('div');
      thHead.className = 'imp-tasks-section-head';
      const thLbl = doc.createElement('h3');
      thLbl.className = 'imp-tasks-section-label';
      thLbl.textContent = `Thread (${shown.length})`;
      const thActs = doc.createElement('div');
      thActs.className = 'imp-tasks-chip-row';
      if (scoped.length < threadMsgs.length) {
        thActs.appendChild(
          createBtnEl(doc, showFullThread ? 'Scope to task' : `Show full thread (${threadMsgs.length})`, {
            variant: 'ghost',
            onClick: () => { showFullThread = !showFullThread; render(); },
          }),
        );
      }
      if (threadId) {
        thActs.appendChild(
          createBtnEl(doc, 'Open in Chat', {
            variant: 'ghost',
            onClick: () => navigateRoute({ view: 'chat', channel: t.channel ?? 'main', thread: threadId }),
          }),
        );
      }
      thHead.append(thLbl, thActs);
      thSec.appendChild(thHead);

      for (const msg of shown) {
        const mRow = doc.createElement('div');
        mRow.className = 'imp-tasks-thread-msg';
        mRow.dataset['msgId'] = msg.id;
        const mHead = doc.createElement('div');
        mHead.className = 'imp-tasks-thread-msg-head';
        const age = doc.createElement('span');
        age.className = 'imp-tasks-age';
        age.textContent = formatRelativeAge(msg.created_at);
        if (msg.created_at > 0) ageEls.push({ el: age, ts: msg.created_at });
        mHead.append(createTaskPrincipalNode(doc, msg.author, mdOpts), age);
        const mBody = doc.createElement('div');
        mBody.className = 'imp-tasks-thread-msg-body';
        mountCachedMd(`thread:${msg.id}`, mBody, msg.body);
        mRow.append(mHead, mBody);
        thSec.appendChild(mRow);
      }

      const thForm = doc.createElement('form');
      thForm.className = 'imp-tasks-reply-form';
      const thInput = doc.createElement('input');
      thInput.type = 'text';
      thInput.className = 'imp-tasks-input';
      thInput.placeholder = 'Reply on task thread…';
      thInput.setAttribute('aria-label', 'Reply on task thread');
      thInput.disabled = mutating;
      thForm.addEventListener('submit', (ev) => {
        ev.preventDefault();
        const val = thInput.value.trim();
        if (!val) return;
        void runMutation(() => patchTask({ reply: val }));
      });
      thForm.append(
        thInput,
        createBtnEl(doc, 'Send', { variant: 'secondary', disabled: mutating, onClick: () => thForm.requestSubmit() }),
      );
      thSec.appendChild(thForm);
      body.appendChild(thSec);
    }

    // Decision history + timeline
    if ((t.decision_history && t.decision_history.length > 0) || detail.timeline.length > 0) {
      const histDetails = doc.createElement('details');
      histDetails.className = 'imp-tasks-detail-section imp-tasks-collapsible';
      if (keepHistOpen) histDetails.open = true;
      const sum = doc.createElement('summary');
      sum.className = 'imp-tasks-section-label';
      sum.textContent = `History & timeline (${(t.decision_history?.length ?? 0) + detail.timeline.length})`;
      histDetails.appendChild(sum);

      if (t.decision_history) {
        for (const rec of t.decision_history) {
          const dRow = doc.createElement('div');
          dRow.className = 'imp-tasks-history-row imp-tasks-md-inline';
          appendTaskInlineMarkdown(dRow, rec.question, mdOpts);
          dRow.appendChild(makeTextNode(doc, ' -> '));
          appendTaskInlineMarkdown(dRow, rec.answer, mdOpts);
          if (rec.resolved_by) {
            dRow.append(
              makeTextNode(doc, ' ('),
              createTaskPrincipalNode(doc, rec.resolved_by, mdOpts),
              makeTextNode(doc, ')'),
            );
          }
          histDetails.appendChild(dRow);
        }
      }
      detail.timeline.forEach((ev, idx) => {
        const tRow = doc.createElement('div');
        tRow.className = 'imp-tasks-history-row';
        const ageSpan = doc.createElement('span');
        ageSpan.textContent = formatRelativeAge(ev.ts);
        if (ev.ts > 0) ageEls.push({ el: ageSpan, ts: ev.ts });
        tRow.append(
          makeTextNode(doc, `${ev.kind} · `),
          createTaskPrincipalNode(doc, ev.actor, mdOpts),
          makeTextNode(doc, ' · '),
          ageSpan,
        );
        if (ev.summary && ev.summary !== ev.kind) {
          if (hasTaskBlockMarkdown(ev.summary)) {
            const evBody = doc.createElement('div');
            evBody.className = 'imp-tasks-history-body';
            mountCachedMd(`timeline:${ev.id || idx}`, evBody, ev.summary);
            tRow.appendChild(evBody);
          } else {
            tRow.classList.add('imp-tasks-md-inline');
            tRow.appendChild(makeTextNode(doc, ' — '));
            appendTaskInlineMarkdown(tRow, ev.summary, mdOpts);
          }
        }
        histDetails.appendChild(tRow);
      });
      body.appendChild(histDetails);
    }

    // Footer actions
    const footer = doc.createElement('footer');
    footer.className = 'imp-tasks-detail-footer';
    if (!isTerminalStatus(t.status)) {
      footer.append(
        createBtnEl(doc, 'Mark Done', {
          variant: 'primary',
          disabled: mutating,
          onClick: () => {
            void runMutation(() => updateTask(t.id, { expected_version: t.version, status: 'done' }));
          },
        }),
      );
    } else {
      footer.append(
        createBtnEl(doc, 'Reopen', {
          variant: 'secondary',
          disabled: mutating,
          onClick: () => {
            void runMutation(() => updateTask(t.id, { expected_version: t.version, status: 'todo' }));
          },
        }),
      );
    }
    if (t.status !== 'archived') {
      footer.append(
        createBtnEl(doc, 'Archive', {
          variant: 'ghost',
          disabled: mutating,
          onClick: () => {
            void runMutation(() => updateTask(t.id, { expected_version: t.version, status: 'archived' }));
          },
        }),
      );
    }

    commit(head, body, footer);
    if (focusedSel && !focusedSel.disabled) {
      focusedSel.focus({ preventScroll: true });
    }
  };

  const load = async (): Promise<void> => {
    if (sig.aborted || !currentTaskId) {
      baseDetail = null;
      detail = null;
      pendingStatus = null;
      offlineUncached = false;
      notFound = false;
      loading = false;
      errorMsg = null;
      render();
      return;
    }
    reqAc?.abort();
    reqAc = new AbortController();
    const callSig = AbortSignal.any([sig, reqAc.signal]);
    const storeId = getStoreId();
    const cache = getCache();
    const cacheKey = tasksDetailCacheKey(currentTaskId, storeId);
    const hadError = errorMsg !== null;
    recomputeDetail();
    if (hasUnackedTaskCreate(peekTasksOutbox(outboxState), currentTaskId)) {
      loading = false;
      errorMsg = null;
      offlineUncached = false;
      notFound = false;
      render();
      return;
    }
    loading = true;
    errorMsg = null;
    if (!detail || hadError) render();
    let cachedHit = false;
    if (cache && (!baseDetail || isOffline())) {
      const hit = await cache.getPage(cacheKey).catch(() => null);
      if (callSig.aborted) return;
      const parsed = hit ? parseTaskDetailResponse(hit.payload) : null;
      if (parsed) {
        cachedHit = true;
        baseDetail = parsed;
        offlineUncached = false;
        notFound = false;
        recomputeDetail();
      }
    }
    if (isOffline()) {
      loading = false;
      errorMsg = null;
      offlineUncached = !detail && !notFound;
      render();
      return;
    }
    if (cachedHit) {
      loading = false;
      render();
    }
    try {
      const { parsed, raw } = await requestTaskDetail(client, currentTaskId, storeId, callSig);
      if (callSig.aborted) return;
      baseDetail = parsed;
      notFound = false;
      offlineUncached = false;
      recomputeDetail();
      loading = false;
      errorMsg = null;
      if (cache) {
        const asOfSeq = syncSig?.peek().lastSeq;
        void cache.putPage({
          key: cacheKey,
          scopeKey: 'tasks:detail',
          kind: 'tasks',
          payload: raw,
          ...(asOfSeq !== undefined ? { asOfSeq } : {}),
        }).catch(() => undefined);
      }
      render();
    } catch (err: unknown) {
      if (callSig.aborted) return;
      loading = false;
      if (err instanceof TaskApiError && err.status === 404) notFound = true;
      if ((isOffline() || isTaskNetworkError(err)) && !notFound) {
        errorMsg = null;
        offlineUncached = !detail;
      } else {
        offlineUncached = false;
        errorMsg = err instanceof Error ? err.message : String(err);
      }
      render();
    }
  };

  let lastEpoch = tasksMutationEpoch.peek();
  const runMutation = async (fn: () => Promise<unknown>): Promise<void> => {
    if (mutating || sig.aborted) return;
    mutating = true;
    errorMsg = null;
    render();
    try {
      await fn();
      if (sig.aborted) return;
      mutating = false;
      render();
      lastEpoch = tasksMutationEpoch.peek() + 1;
      bumpTasksMutationEpoch(host);
      await load();
    } catch (err: unknown) {
      if (sig.aborted) return;
      mutating = false;
      errorMsg = err instanceof Error ? err.message : String(err);
      render();
    }
  };

  const unsubParams = ctx.params.subscribe((p) => {
    const nextId = typeof p['task'] === 'string' ? p['task'].trim() : '';
    if (nextId !== currentTaskId) {
      currentTaskId = nextId;
      baseDetail = null;
      detail = null;
      pendingStatus = null;
      offlineUncached = false;
      notFound = false;
      editingTitle = false;
      showFullThread = false;
      replyMode = 'reply';
      shell.scrollTop = 0;
      void load();
    }
  });

  const stopEpoch = effect(() => {
    const ep = tasksMutationEpoch.value;
    if (ep === lastEpoch) return;
    lastEpoch = ep;
    if (currentTaskId) void load();
  });

  let lastStoreId = syncSig?.peek().storeId ?? '';
  let lastSeq = syncSig?.peek().lastSeq ?? -1;
  let lastPhase = syncSig?.peek().phase ?? '';
  let seqTimer: ReturnType<typeof setTimeout> | null = null;
  const stopSync = syncSig
    ? effect(() => {
        const sync = syncSig.value;
        const storeChanged = sync.storeId !== lastStoreId;
        const becameLive = sync.phase === 'live' && lastPhase !== 'live' && lastPhase !== '';
        lastPhase = sync.phase;
        if (!storeChanged && !becameLive && (sync.lastSeq === lastSeq || sync.lastSeq <= 0)) return;
        lastStoreId = sync.storeId;
        lastSeq = sync.lastSeq;
        if (!currentTaskId) return;
        if (storeChanged) {
          if (seqTimer) {
            clearTimeout(seqTimer);
            seqTimer = null;
          }
          baseDetail = null;
          detail = null;
          pendingStatus = null;
          offlineUncached = false;
          notFound = false;
          renderedTaskId = '';
          shell.scrollTop = 0;
          void load();
          return;
        }
        if (seqTimer) clearTimeout(seqTimer);
        seqTimer = setTimeout(() => {
          seqTimer = null;
          void load();
        }, 180);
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

  const onKeyDown = (ev: KeyboardEvent): void => {
    if (ev.key === 'Escape' && currentTaskId && !ev.defaultPrevented) {
      const target = ev.target as HTMLElement | null;
      if (
        target &&
        (target.tagName === 'INPUT' ||
          target.tagName === 'TEXTAREA' ||
          target.tagName === 'SELECT' ||
          target.closest('imp-select'))
      ) {
        return;
      }
      if (shell.querySelector('imp-select[open]')) return;
      ev.stopPropagation();
      closeDetail();
    }
  };
  shell.addEventListener('keydown', onKeyDown, { signal: sig });

  let disposed = false;
  const dispose = (): void => {
    if (disposed) return;
    disposed = true;
    if (!options?.isStandaloneDrawer) {
      mountedDetailCount.value = Math.max(0, mountedDetailCount.peek() - 1);
    }
    unsubParams();
    stopEpoch();
    stopSync?.();
    stopOutbox?.();
    storeReader.dispose();
    if (seqTimer) clearTimeout(seqTimer);
    reqAc?.abort();
    ac.abort();
    drawer.remove();
  };

  sig.addEventListener('abort', dispose, { once: true });
  void load();

  return { refresh: load, dispose };
}
