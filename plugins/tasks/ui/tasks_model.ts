// Pure data model, ranking, semantic-zoom projection & Kahn topological waves for `tasks.board`
// (`specs/tasks.md` §§7.1, 7.2, 7.4, 10.1 M2.2, 11.3). Zero DOM, zero legacy symbols, zero raw `"waiting:"` parsing.

import type { IconName } from '@imp/components/icon';
import {
  type PageSearchItem,
  type PageSearchTag,
  type SearchTagExclude,
  isSearchTagBody,
  sanitizeNodeSearchTag,
} from '@imp/components/omnibox_helpers';
import type { TasksBadgePreset, TasksSummarySnapshot } from './index.js';

export const TASKS_LIST_PATH: string = ['', 'api', 'tasks'].join('/');
export const TASKS_PROPOSAL_RESOLVE_PREFIX: string = ['', 'api', 'tasks', 'proposals'].join('/');

export type TaskStatus =
  | 'todo'
  | 'in_progress'
  | 'in_review'
  | 'approved'
  | 'needs_decision'
  | 'blocked'
  | 'done'
  | 'archived';

export type BlockedKind = 'dependency' | 'external' | 'parked' | 'owner';
export type TaskTab = 'attention' | 'global';
export type TaskDefaultTabSetting = 'auto' | 'attention' | 'global';

export interface TaskDecision {
  readonly id: string;
  readonly kind: string;
  readonly question: string;
  readonly options: readonly string[];
  readonly requested_by: string;
  readonly requested_at_ms: number;
  readonly resume_status?: TaskStatus;
  readonly inbox_id?: string | null;
}

export interface TaskFrontierItem {
  readonly id: string;
  readonly title: string;
  readonly status: TaskStatus;
  readonly active_form?: string | null;
}

export interface TaskRollup {
  readonly direct_counts: Readonly<Record<string, number>>;
  readonly leaf_counts: Readonly<Record<string, number>>;
  readonly leaf_done: number;
  readonly leaf_total: number;
  readonly active_leaves: number;
  readonly live: boolean;
  readonly own_decision: boolean;
  readonly descendant_decisions: number;
  readonly frontier: readonly TaskFrontierItem[];
}

export interface TaskOriginEntry {
  readonly handle: string;
  readonly id: string;
  readonly exists: boolean;
  readonly deleted: boolean;
  readonly title?: string | null;
  readonly text?: string | null;
  readonly author?: string | null;
  readonly stub?: string | null;
}

export interface TaskPrereqEntry {
  readonly id: string;
  readonly exists: boolean;
  readonly deleted?: boolean;
  readonly title?: string | null;
  readonly status?: TaskStatus | null;
  readonly resolved?: boolean;
  readonly stub?: string | null;
}

export interface TaskWaitingEntry {
  readonly kind: 'human' | 'agent' | 'role' | 'external';
  readonly target: string;
  readonly label?: string;
  readonly since_ms?: number | null;
}

export interface TaskDecisionRecord {
  readonly id: string;
  readonly kind: string;
  readonly question: string;
  readonly answer: string;
  readonly resolved_by: string;
  readonly resolved_at_ms: number;
}

export interface TaskRow {
  readonly id: string;
  readonly title: string;
  readonly summary?: string | null;
  readonly description?: string | null;
  readonly status: TaskStatus;
  readonly priority: number;
  readonly owner?: string | null;
  readonly assignee?: string | null;
  readonly dispatched_worker?: string | null;
  readonly dispatched_workers?: readonly string[];
  readonly dispatched_reviewer?: string | null;
  readonly dispatched_reviewers?: readonly string[];
  readonly dispatched_agent?: string | null;
  readonly dispatched_pm?: string | null;
  readonly reviewers?: readonly string[];
  readonly channel?: string | null;
  readonly active_form?: string | null;
  readonly blocked_kind?: BlockedKind | null;
  readonly blocked_reason?: string | null;
  readonly parked_reason?: string | null;
  readonly resolution?: string | null;
  readonly acceptance?: readonly string[];
  readonly steps?: readonly string[];
  readonly file_scopes?: readonly string[];
  readonly is_container: boolean;
  readonly tags: readonly string[];
  readonly version: number;
  readonly updated_at: number;
  readonly parent_id?: string | null;
  readonly children_ids: readonly string[];
  readonly depends_on: readonly string[];
  readonly derived_from: readonly string[];
  readonly origins: readonly TaskOriginEntry[];
  readonly prerequisites: readonly TaskPrereqEntry[];
  readonly rollup?: TaskRollup | null;
  readonly decision?: TaskDecision | null;
  readonly decision_history?: readonly TaskDecisionRecord[];
  readonly waiting_on?: readonly TaskWaitingEntry[];
  readonly descendant_waiting?: readonly TaskWaitingEntry[];
  readonly unblocks_count?: number | null;
}

export interface TaskTimelineEvent {
  readonly id: string;
  readonly kind: string;
  readonly actor: string;
  readonly ts: number;
  readonly summary: string;
}

export interface TaskDetailPayload {
  readonly store_id: string;
  readonly task: TaskRow;
  readonly children: readonly TaskRow[];
  readonly ancestors: readonly TaskRow[];
  readonly relates_to: readonly string[];
  readonly readiness_ready: boolean;
  readonly readiness_unblocks_count: number;
  readonly timeline: readonly TaskTimelineEvent[];
}

export interface TaskProposalMember {
  readonly id: string;
  readonly exists: boolean;
  readonly title?: string | null;
  readonly status?: TaskStatus | null;
}

export interface TaskProposal {
  readonly id: string;
  readonly title: string;
  readonly rule: string;
  readonly score: number | null;
  readonly area: string | null;
  readonly member_ids: readonly string[];
  readonly members: readonly TaskProposalMember[];
  readonly updated_at: number;
  readonly node_version: number;
}

export interface TasksListResponse {
  readonly ok: boolean;
  readonly store_id: string;
  readonly tasks: readonly TaskRow[];
  readonly total: number;
  readonly next_cursor_ts: number | null;
  readonly next_cursor_id: string | null;
  readonly proposals: readonly TaskProposal[];
  readonly dag_epoch: number;
}

export interface TasksBoardRouteParams {
  readonly tab: TaskTab | '';
  readonly focus: string;
  readonly scope: string;
  readonly status: string;
  readonly q: string;
  readonly task: string;
}

export interface AttentionItem {
  readonly kind: 'waiting' | 'blocked_escalation';
  readonly task: TaskRow;
  readonly parentTitle: string | null;
  readonly unblocksCount: number;
  readonly oldestMs: number;
  readonly promptSnippet: string;
}

export interface AttentionQueue {
  readonly waitingOnYou: readonly AttentionItem[];
  readonly blockedEscalations: readonly AttentionItem[];
  readonly proposals: readonly TaskProposal[];
  readonly activeCount: number;
  readonly achievedTodayCount: number;
}

export type AchievedRecencyBucket = 'today' | 'week' | 'older';

export interface AchievedGroup {
  readonly bucket: AchievedRecencyBucket;
  readonly label: string;
  readonly items: readonly ProjectedGlobalItem[];
}

export interface ProjectedGlobalItem {
  readonly task: TaskRow;
  readonly ancestorTrail: readonly { readonly id: string; readonly title: string }[];
  readonly unresolvedPrereqs: readonly TaskPrereqEntry[];
  readonly primaryArea: string | null;
}

export interface GlobalRootLanes {
  readonly live: readonly ProjectedGlobalItem[];
  readonly upNext: readonly ProjectedGlobalItem[];
  readonly achieved: readonly AchievedGroup[];
  readonly achievedTotal: number;
}

export interface WaveItem {
  readonly task: TaskRow;
  readonly crossBranchDeps: readonly TaskPrereqEntry[];
  readonly primaryArea: string | null;
}

export interface KahnWave {
  readonly index: number;
  readonly label: string;
  readonly items: readonly WaveItem[];
}

export interface DrilledContainerView {
  readonly focusId: string;
  readonly focusTask: TaskRow | null;
  readonly ancestors: readonly { readonly id: string; readonly title: string }[];
  readonly waves: readonly KahnWave[];
  readonly achieved: readonly AchievedGroup[];
  readonly achievedTotal: number;
}

export interface ScopeFacetPill {
  readonly id: string;
  readonly label: string;
  readonly count: number;
}

/** Resolved profile destination for an agent or human principal. */
export interface TaskProfileTarget {
  readonly kind: 'agent' | 'human';
  readonly id: string;
}

/** Canonical Workbench navigation patch for an agent or human profile. */
export interface TaskProfileRoute {
  readonly view: 'agents';
  readonly agent: string;
  readonly human: string;
  readonly focus: '';
}

/** Context used to classify bare `@mention` handles into agent vs human profiles. */
export interface TaskProfileContext {
  readonly viewerHandle?: string | undefined;
  readonly knownAgents?: ReadonlySet<string> | undefined;
  readonly knownHumans?: ReadonlySet<string> | undefined;
  readonly lookupKind?: ((handle: string) => 'agent' | 'human' | null) | undefined;
}

/** Optional live Store node/edge overlay supplying dispatched or working principals. */
export interface TaskPrincipalOverlay {
  readonly workingOn?: readonly string[] | undefined;
  readonly assignedTo?: readonly string[] | undefined;
  readonly reviewBy?: readonly string[] | undefined;
  readonly body?: Readonly<Record<string, unknown>> | null | undefined;
}

/** Concrete principals projected for a task (never collapsing fork/scoped/UUID IDs). */
export interface ResolvedTaskPrincipals {
  readonly primary: string;
  readonly owner: string;
  readonly worker: string;
  readonly reviewer: string;
  readonly assignee: string;
  readonly reviewers: readonly string[];
}

export type TaskMentionSpan =
  | { readonly kind: 'text'; readonly text: string }
  | { readonly kind: 'mention'; readonly handle: string; readonly target: string };

const GENERIC_HUMAN_HANDLES: ReadonlySet<string> = new Set(['', 'human', 'owner', 'local', 'user', 'you']);
const SYNTHETIC_PRINCIPAL_RE = /^(?:system|store|unknown)$/i;
const NON_PROFILE_PREFIX_RE = /^(?:system|store|role|node|external):/i;
const NON_HUMAN_PREFIX_RE = /^(?:agent|role|system|store|node|external):/i;
const MENTION_LEAD_SRC = '(^|[^a-zA-Z0-9._%+/=:&?#@\\\\-])';
const MENTION_BODY_SRC =
  '((?:role|human|agent|external|system|store|node):[a-z0-9][a-z0-9._-]{0,127}|[a-z0-9][a-z0-9._-]{0,127})';
const MENTION_TAIL_SRC = '(?![a-zA-Z0-9._@-])';
const MENTION_RE_SRC = `${MENTION_LEAD_SRC}@${MENTION_BODY_SRC}${MENTION_TAIL_SRC}`;
const URL_PREFIX_RE = /(?:[a-z][a-z0-9+.-]*:\/\/|mailto:|www\.|waiting:)/i;
const TRAILING_MENTION_PUNCT_RE = /[.,;:!?)]+$/;

const VALID_STATUSES: ReadonlySet<TaskStatus> = new Set([
  'todo',
  'in_progress',
  'in_review',
  'approved',
  'needs_decision',
  'blocked',
  'done',
  'archived',
]);

const VALID_BLOCKED_KINDS: ReadonlySet<BlockedKind> = new Set([
  'dependency',
  'external',
  'parked',
  'owner',
]);

const LIVE_LEAF_STATUSES: ReadonlySet<TaskStatus> = new Set([
  'in_progress',
  'in_review',
  'approved',
  'needs_decision',
]);

function isRecord(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null && !Array.isArray(v);
}

function asString(v: unknown): string | null {
  return typeof v === 'string' && v.trim().length > 0 ? v.trim() : null;
}

function asStringList(v: unknown): readonly string[] {
  if (!Array.isArray(v)) return [];
  return v.filter((x): x is string => typeof x === 'string' && x.trim().length > 0).map((x) => x.trim());
}

function asFiniteNumber(v: unknown, fallback = 0): number {
  return typeof v === 'number' && Number.isFinite(v) ? v : fallback;
}

export function normalizeTaskStatus(raw: unknown): TaskStatus {
  if (typeof raw !== 'string') return 'todo';
  const clean = raw.trim().toLowerCase() as TaskStatus;
  return VALID_STATUSES.has(clean) ? clean : 'todo';
}

export function normalizeBlockedKind(raw: unknown): BlockedKind | null {
  if (typeof raw !== 'string') return null;
  const clean = raw.trim().toLowerCase() as BlockedKind;
  return VALID_BLOCKED_KINDS.has(clean) ? clean : null;
}

export function isTerminalStatus(status: TaskStatus): boolean {
  return status === 'done' || status === 'archived';
}

export function normalizeDefaultTabSetting(raw: unknown): TaskDefaultTabSetting {
  if (typeof raw !== 'string') return 'auto';
  const clean = raw.trim().toLowerCase();
  if (clean === 'attention' || clean === 'global') return clean;
  return 'auto';
}

export function normalizeTaskTabParam(raw: unknown): TaskTab | '' {
  if (typeof raw !== 'string') return '';
  const clean = raw.trim().toLowerCase();
  if (clean === 'attention' || clean === 'global') return clean;
  return '';
}

/**
 * Computes the initial active tab under `default_tab="auto"` (`specs/tasks.md` §§7, 11.3):
 * - Explicit `param.tab` (`attention` | `global`) always wins.
 * - Non-empty `focus` with empty `param.tab` opens `global` (focused container drill-in).
 * - Explicit `defaultTab` (`attention` | `global`, from config or `summary.defaultTab`) wins when `param.tab` is empty.
 * - When `defaultTab === 'auto'`:
 *   - For `needs_decision` / `attention` presets, open `attention` iff `badgeCount > 0`.
 *   - For `in_progress` / `active` / `open` / `none` / `custom` presets, open `attention` iff `attentionCount > 0`.
 */
export function resolveInitialTasksTab(
  paramTab: TaskTab | '' | undefined,
  defaultTab: TaskDefaultTabSetting,
  summary: TasksSummarySnapshot | null,
  badgeCount: number,
  preset?: TasksBadgePreset | null,
  focus?: string | null,
): TaskTab {
  if (paramTab === 'attention' || paramTab === 'global') return paramTab;
  if (typeof focus === 'string' && focus.trim().length > 0) return 'global';
  const effDefault =
    defaultTab === 'attention' || defaultTab === 'global'
      ? defaultTab
      : summary?.defaultTab === 'attention' || summary?.defaultTab === 'global'
        ? summary.defaultTab
        : 'auto';
  if (effDefault === 'attention' || effDefault === 'global') return effDefault;
  const effPreset = preset ?? summary?.preset ?? 'in_progress';
  if (effPreset !== 'needs_decision' && effPreset !== 'attention') {
    const att = summary?.attentionCount ?? 0;
    return att > 0 ? 'attention' : 'global';
  }
  return badgeCount > 0 ? 'attention' : 'global';
}

export function parseTasksBoardParams(raw: Readonly<Record<string, unknown>>): TasksBoardRouteParams {
  const str = (k: string): string => (typeof raw[k] === 'string' ? raw[k].trim() : '');
  const rawStatus = str('status').toLowerCase();
  return Object.freeze({
    tab: normalizeTaskTabParam(raw['tab']),
    focus: str('focus'),
    scope: str('scope'),
    status: rawStatus === 'all' ? '' : rawStatus,
    q: typeof raw['q'] === 'string' ? raw['q'] : '',
    task: str('task'),
  });
}

export interface TasksListQueryOptions {
  readonly view?: 'attention' | 'global' | 'all' | 'archive';
  readonly focus?: string;
  readonly scope?: 'leaves' | 'roots' | 'all';
  readonly status?: string;
  readonly channel?: string;
  readonly tag?: string;
  readonly q?: string;
  readonly includeArchived?: boolean;
  readonly includeProposals?: boolean;
  readonly limit?: number;
  readonly cursorTs?: number | null;
  readonly cursorId?: string | null;
  readonly storeId?: string;
}

export function buildTasksListUrl(opts: TasksListQueryOptions = {}): string {
  const params = new URLSearchParams();
  if (opts.view) params.set('view', opts.view);
  if (opts.focus) params.set('focus', opts.focus);
  if (opts.scope) params.set('scope', opts.scope);
  if (opts.status) params.set('status', opts.status);
  if (opts.channel) params.set('channel', opts.channel);
  if (opts.tag) params.set('tag', opts.tag);
  if (opts.q && opts.q.trim()) params.set('q', opts.q.trim());
  if (opts.includeArchived !== undefined) params.set('include_archived', opts.includeArchived ? 'true' : 'false');
  if (opts.includeProposals !== undefined) params.set('include_proposals', opts.includeProposals ? 'true' : 'false');
  if (opts.limit !== undefined) params.set('limit', String(opts.limit));
  if (opts.cursorTs != null && opts.cursorId) {
    params.set('cursor_ts', String(opts.cursorTs));
    params.set('cursor_id', opts.cursorId);
  }
  const cleanStore = (opts.storeId ?? '').trim();
  if (cleanStore && cleanStore !== 'default') params.set('store_id', cleanStore);
  const qs = params.toString();
  return qs ? `${TASKS_LIST_PATH}?${qs}` : TASKS_LIST_PATH;
}

export function buildTasksMutationUrl(path: string, storeId?: string): string {
  const clean = (storeId ?? '').trim();
  if (!clean || clean === 'default') return path;
  const sep = path.includes('?') ? '&' : '?';
  return `${path}${sep}store_id=${encodeURIComponent(clean)}`;
}

function inferWaitingKindFromTarget(target: string): TaskWaitingEntry['kind'] | null {
  const s = stripAt(target);
  if (/^agent:/i.test(s)) return 'agent';
  if (/^human:/i.test(s)) return 'human';
  if (/^role:/i.test(s)) return 'role';
  if (/^external:/i.test(s)) return 'external';
  return null;
}

/** Resolves a waiting entry's effective kind, honoring explicit `human:`/`agent:`/`role:`/`external:` prefixes. */
export function resolveWaitingEntryKind(entry: TaskWaitingEntry): TaskWaitingEntry['kind'] {
  if (entry.kind === 'external') return 'external';
  return inferWaitingKindFromTarget(entry.target) ?? entry.kind;
}

function parseWaitingEntries(raw: unknown): readonly TaskWaitingEntry[] {
  if (!Array.isArray(raw)) return [];
  const out: TaskWaitingEntry[] = [];
  for (const item of raw) {
    if (!isRecord(item)) continue;
    const target = asString(item['target']) ?? asString(item['id']) ?? '';
    if (!target) continue;
    const rawKind = asString(item['kind'])?.toLowerCase();
    const kind: TaskWaitingEntry['kind'] =
      rawKind === 'human' || rawKind === 'agent' || rawKind === 'role' || rawKind === 'external'
        ? rawKind
        : (inferWaitingKindFromTarget(target) ?? 'human');
    const label = asString(item['label']) ?? undefined;
    const since_ms = typeof item['since_ms'] === 'number' && Number.isFinite(item['since_ms']) ? item['since_ms'] : null;
    out.push(Object.freeze({ kind, target, ...(label ? { label } : {}), since_ms }));
  }
  return Object.freeze(out);
}

function parseRollup(raw: unknown): TaskRollup | null {
  if (!isRecord(raw)) return null;
  const parseCounts = (obj: unknown): Readonly<Record<string, number>> => {
    const out: Record<string, number> = Object.create(null) as Record<string, number>;
    if (!isRecord(obj)) return out;
    for (const [k, v] of Object.entries(obj)) {
      if (k !== '__proto__' && typeof v === 'number' && Number.isFinite(v)) out[k] = v;
    }
    return Object.freeze(out);
  };
  const frontierRaw = Array.isArray(raw['frontier']) ? raw['frontier'] : [];
  const frontier: TaskFrontierItem[] = [];
  for (const f of frontierRaw) {
    if (!isRecord(f)) continue;
    const id = asString(f['id']);
    const title = asString(f['title']) ?? id;
    if (!id || !title) continue;
    frontier.push(
      Object.freeze({
        id,
        title,
        status: normalizeTaskStatus(f['status']),
        active_form: asString(f['active_form']),
      }),
    );
  }
  return Object.freeze({
    direct_counts: parseCounts(raw['direct_counts']),
    leaf_counts: parseCounts(raw['leaf_counts']),
    leaf_done: asFiniteNumber(raw['leaf_done'], 0),
    leaf_total: asFiniteNumber(raw['leaf_total'], 0),
    active_leaves: asFiniteNumber(raw['active_leaves'], 0),
    live: Boolean(raw['live']),
    own_decision: Boolean(raw['own_decision']),
    descendant_decisions: asFiniteNumber(raw['descendant_decisions'], 0),
    frontier: Object.freeze(frontier),
  });
}

function parseDecision(raw: unknown): TaskDecision | null {
  if (!isRecord(raw)) return null;
  const id = asString(raw['id']) ?? '';
  const question = asString(raw['question']) ?? '';
  if (!id && !question) return null;
  return Object.freeze({
    id,
    kind: asString(raw['kind']) ?? 'question',
    question,
    options: Object.freeze([...asStringList(raw['options'])]),
    requested_by: asString(raw['requested_by']) ?? '',
    requested_at_ms: asFiniteNumber(raw['requested_at_ms'], 0),
    ...(raw['resume_status'] ? { resume_status: normalizeTaskStatus(raw['resume_status']) } : {}),
    inbox_id: asString(raw['inbox_id']),
  });
}

export function parseTaskRow(raw: unknown): TaskRow | null {
  if (!isRecord(raw)) return null;
  const id = asString(raw['id']);
  if (!id) return null;
  const originsRaw = Array.isArray(raw['origins']) ? raw['origins'] : [];
  const origins: TaskOriginEntry[] = [];
  for (const o of originsRaw) {
    if (!isRecord(o)) continue;
    const oid = asString(o['id']) ?? asString(o['handle']) ?? '';
    if (!oid) continue;
    origins.push(
      Object.freeze({
        handle: asString(o['handle']) ?? oid,
        id: oid,
        exists: Boolean(o['exists']),
        deleted: Boolean(o['deleted']),
        title: asString(o['title']),
        text: asString(o['text']),
        author: asString(o['author']),
        stub: asString(o['stub']),
      }),
    );
  }
  const prereqsRaw = Array.isArray(raw['prerequisites']) ? raw['prerequisites'] : [];
  const prerequisites: TaskPrereqEntry[] = [];
  for (const p of prereqsRaw) {
    if (!isRecord(p)) continue;
    const pid = asString(p['id']);
    if (!pid) continue;
    const exists = p['exists'] !== false;
    const deleted = Boolean(p['deleted']);
    const status = p['status'] !== undefined && p['status'] !== null ? normalizeTaskStatus(p['status']) : null;
    const stateStr = asString(p['state']);
    const resolved =
      typeof p['resolved'] === 'boolean'
        ? p['resolved']
        : stateStr !== null
          ? stateStr === 'done'
          : status === 'done';
    prerequisites.push(
      Object.freeze({
        id: pid,
        exists,
        deleted,
        title: asString(p['title']),
        status,
        resolved,
        stub: asString(p['stub']),
      }),
    );
  }
  const histRaw = Array.isArray(raw['decision_history']) ? raw['decision_history'] : [];
  const decision_history: TaskDecisionRecord[] = [];
  for (const h of histRaw) {
    if (!isRecord(h)) continue;
    const hid = asString(h['id']) ?? '';
    const question = asString(h['question']) ?? '';
    const answer = asString(h['answer']) ?? '';
    if (!hid && !question && !answer) continue;
    decision_history.push(
      Object.freeze({
        id: hid,
        kind: asString(h['kind']) ?? 'question',
        question,
        answer,
        resolved_by: asString(h['resolved_by']) ?? '',
        resolved_at_ms: asFiniteNumber(h['resolved_at_ms'], 0),
      }),
    );
  }
  const rawBody = isRecord(raw['body']) ? raw['body'] : null;
  const pickStr = (k: string): string | null => asString(raw[k]) ?? (rawBody ? asString(rawBody[k]) : null);
  const pickList = (k: string): readonly string[] => {
    const top = asStringList(raw[k]);
    return top.length > 0 ? top : (rawBody ? asStringList(rawBody[k]) : []);
  };
  const assignee = pickStr('assignee');
  const dispatchedWorker = pickStr('dispatched_worker');
  const dispatchedWorkers = pickList('dispatched_workers');
  const dispatchedReviewer = pickStr('dispatched_reviewer');
  const dispatchedReviewers = pickList('dispatched_reviewers');
  const dispatchedAgent = pickStr('dispatched_agent');
  const dispatchedPm = pickStr('dispatched_pm');
  const reviewers = pickList('reviewers');
  return Object.freeze({
    id,
    title: asString(raw['title']) ?? id,
    summary: asString(raw['summary']),
    description: asString(raw['description']),
    status: normalizeTaskStatus(raw['status']),
    priority: Math.max(0, Math.min(4, Math.floor(asFiniteNumber(raw['priority'], 2)))),
    owner: pickStr('owner'),
    ...(assignee ? { assignee } : {}),
    ...(dispatchedWorker ? { dispatched_worker: dispatchedWorker } : {}),
    ...(dispatchedWorkers.length > 0 ? { dispatched_workers: Object.freeze([...dispatchedWorkers]) } : {}),
    ...(dispatchedReviewer ? { dispatched_reviewer: dispatchedReviewer } : {}),
    ...(dispatchedReviewers.length > 0 ? { dispatched_reviewers: Object.freeze([...dispatchedReviewers]) } : {}),
    ...(dispatchedAgent ? { dispatched_agent: dispatchedAgent } : {}),
    ...(dispatchedPm ? { dispatched_pm: dispatchedPm } : {}),
    ...(reviewers.length > 0 ? { reviewers: Object.freeze([...reviewers]) } : {}),
    channel: asString(raw['channel']),
    active_form: asString(raw['active_form']),
    blocked_kind: normalizeBlockedKind(raw['blocked_kind']),
    blocked_reason: asString(raw['blocked_reason']),
    parked_reason: asString(raw['parked_reason']),
    resolution: asString(raw['resolution']),
    acceptance: Object.freeze([...asStringList(raw['acceptance'])]),
    steps: Object.freeze([...asStringList(raw['steps'])]),
    file_scopes: Object.freeze([...asStringList(raw['file_scopes'])]),
    is_container: Boolean(raw['is_container']),
    tags: Object.freeze([...asStringList(raw['tags'])]),
    version: asFiniteNumber(raw['version'], 1),
    updated_at: asFiniteNumber(raw['updated_at'], 0),
    parent_id: asString(raw['parent_id']),
    children_ids: Object.freeze([...asStringList(raw['children_ids'])]),
    depends_on: Object.freeze([...asStringList(raw['depends_on'])]),
    derived_from: Object.freeze([...asStringList(raw['derived_from'])]),
    origins: Object.freeze(origins),
    prerequisites: Object.freeze(prerequisites),
    rollup: parseRollup(raw['rollup']),
    decision: parseDecision(raw['decision']),
    decision_history: Object.freeze(decision_history),
    waiting_on: parseWaitingEntries(raw['waiting_on']),
    descendant_waiting: parseWaitingEntries(raw['descendant_waiting']),
    unblocks_count: typeof raw['unblocks_count'] === 'number' && Number.isFinite(raw['unblocks_count'])
      ? Math.max(0, Math.floor(raw['unblocks_count']))
      : null,
  });
}

export function parseTaskDetailResponse(raw: unknown): TaskDetailPayload | null {
  if (!isRecord(raw)) return null;
  const baseTask = parseTaskRow(raw['task']);
  if (!baseTask) return null;
  const topOrigins = parseTaskRow({ id: baseTask.id, origins: raw['origins'] })?.origins ?? baseTask.origins;
  const topPrereqs = parseTaskRow({ id: baseTask.id, prerequisites: raw['prerequisites'] })?.prerequisites ?? baseTask.prerequisites;
  const task: TaskRow = Object.freeze({
    ...baseTask,
    parent_id: asString(raw['parent_id']) ?? baseTask.parent_id ?? null,
    children_ids: asStringList(raw['children_ids']).length > 0 ? Object.freeze([...asStringList(raw['children_ids'])]) : baseTask.children_ids,
    depends_on: asStringList(raw['depends_on']).length > 0 ? Object.freeze([...asStringList(raw['depends_on'])]) : baseTask.depends_on,
    derived_from: asStringList(raw['derived_from']).length > 0 ? Object.freeze([...asStringList(raw['derived_from'])]) : baseTask.derived_from,
    origins: topOrigins.length > 0 ? topOrigins : baseTask.origins,
    prerequisites: topPrereqs.length > 0 ? topPrereqs : baseTask.prerequisites,
  });
  const children: TaskRow[] = [];
  if (Array.isArray(raw['children'])) {
    for (const c of raw['children']) {
      const parsed = parseTaskRow(c);
      if (parsed) children.push(parsed);
    }
  }
  const ancestors: TaskRow[] = [];
  if (Array.isArray(raw['ancestors'])) {
    for (const a of raw['ancestors']) {
      const parsed = parseTaskRow(a);
      if (parsed) ancestors.push(parsed);
    }
  }
  const readiness = isRecord(raw['readiness']) ? raw['readiness'] : null;
  const timeline: TaskTimelineEvent[] = [];
  if (Array.isArray(raw['timeline'])) {
    for (const ev of raw['timeline']) {
      if (!isRecord(ev)) continue;
      const evId = asString(ev['id']) ?? '';
      const kind = asString(ev['kind']) ?? 'event';
      const actor = asString(ev['actor']) ?? 'system';
      const ts = asFiniteNumber(ev['ts'], asFiniteNumber(ev['created_at'], 0));
      const payload = isRecord(ev['payload']) ? ev['payload'] : null;
      const summary =
        asString(ev['summary'])
        ?? asString(ev['comment'])
        ?? (payload ? (asString(payload['comment']) ?? asString(payload['summary'])) : null)
        ?? asString(ev['kind'])
        ?? kind;
      timeline.push(Object.freeze({ id: evId, kind, actor, ts, summary }));
    }
  }
  return Object.freeze({
    store_id: asString(raw['store_id']) ?? 'default',
    task,
    children: Object.freeze(children),
    ancestors: Object.freeze(ancestors),
    relates_to: Object.freeze([...asStringList(raw['relates_to'])]),
    readiness_ready: readiness ? readiness['ready'] !== false : true,
    readiness_unblocks_count: readiness ? asFiniteNumber(readiness['unblocks_count'], 0) : 0,
    timeline: Object.freeze(timeline),
  });
}

let clientOpSeq = 0;
export function mintTaskClientOpId(prefix = 'tasks-ui'): string {
  clientOpSeq += 1;
  return `${prefix}-${Date.now().toString(36)}-${clientOpSeq.toString(36)}`;
}

const MD_FENCE_OPEN_RE = /^ {0,3}(`{3,}|~{3,})(.*)$/;
const MD_ESC_FENCE_OPEN_RE = /^ {0,3}(`{3,}|~{3,})/;
const MD_ESC_BLOCK_AFTER_RE =
  /^(?:\\r\\n|\\n| {0,3}(?:#{1,6}[ \t]|[-*+\u2022][ \t]|\d{1,9}[.)][ \t]|>|`{3,}|~{3,}|\||(?:-{3,}|\*{3,}|_{3,})(?:\\r\\n|\\n|$)))/;
const MD_WIN_DRIVE_RE = /(?:^|[\s"'(\[])[A-Za-z]:\\/;
const MD_WIN_DRIVE_END_RE = /(?:^|[\s"'(\[])[A-Za-z]:$/;
const MD_HR_RE = /^ {0,3}(?:(\*[ \t]*){3,}|(-[ \t]*){3,}|(_[ \t]*){3,})$/;
const MD_ATX_RE = /^ {0,3}#{1,6}[ \t]+(.*?)(?:[ \t]+#+[ \t]*)?$/;
const MD_QUOTE_PREFIX_RE = /^(?: {0,3}>[ \t]?)+/;
const MD_BULLET_PREFIX_RE = /^ {0,3}[-*+\u2022][ \t]+/;
const MD_SINGLE_BLOCK_RE =
  /^ {0,3}(?:#{1,6}[ \t]|[-*+\u2022][ \t]|\d{1,9}[.)][ \t]|>|`{3,}|~{3,})/;

function findExactBacktickRun(s: string, from: number, len: number): number {
  let p = from;
  while (p < s.length) {
    const idx = s.indexOf('`', p);
    if (idx < 0) return -1;
    let end = idx;
    while (end < s.length && s[end] === '`') end += 1;
    if (end - idx === len) return idx;
    p = end;
  }
  return -1;
}

function countBackslashes(s: string, at: number): number {
  let k = at;
  while (k < s.length && s[k] === '\\') k += 1;
  return k - at;
}

function matchEscapedNewline(s: string, afterBs: number): number {
  if (s[afterBs] === 'n') return 1;
  if (s[afterBs] === 'r' && s[afterBs + 1] === '\\' && s[afterBs + 2] === 'n') return 3;
  return 0;
}

function hasUnescapedQuote(s: string): boolean {
  for (let i = 0; i < s.length; i += 1) {
    if (s[i] === '\\') {
      i += 1;
      continue;
    }
    if (s[i] === '"') return true;
  }
  return false;
}

function unescapeQuotesOnly(s: string): string {
  return s.replace(/(\\+)"/g, (_m, bs: string) =>
    bs.length % 2 === 1 ? `${'\\'.repeat((bs.length - 1) / 2)}"` : `${'\\'.repeat(bs.length / 2)}"`,
  );
}

function wrapInlineCodeSpan(code: string): string {
  let maxRun = 0;
  for (let i = 0; i < code.length; ) {
    if (code[i] !== '`') {
      i += 1;
      continue;
    }
    let k = i;
    while (k < code.length && code[k] === '`') k += 1;
    if (k - i > maxRun) maxRun = k - i;
    i = k;
  }
  const fence = '`'.repeat(maxRun + 1);
  const pad = code.startsWith('`') || code.endsWith('`') ? ' ' : '';
  return `${fence}${pad}${code}${pad}${fence}`;
}

/**
 * Normalizes CRLF/CR and decodes double-escaped single-line markdown payloads (e.g. literal `\n`
 * / `\r\n` and uniformly escaped `\"`) while preserving real multi-line text, Windows paths, and
 * literal `\n` inside 1-2-backtick inline code spans.
 */
export function normalizeTaskMarkdown(raw: string): string {
  if (!raw) return '';
  const text = raw.replace(/\r\n?/g, '\n');
  if (text.includes('\n') || !text.includes('\\n')) return text;

  const hasWinDrive = MD_WIN_DRIVE_RE.test(text);
  const decodeQuotes = text.includes('\\"') && !hasUnescapedQuote(text);
  let out = '';
  let lineStart = true;
  let inFence: { readonly ch: string; readonly len: number } | null = null;
  let sawStructuralBreak = false;

  const updateFenceAtLineStart = (pos: number): number => {
    const m = MD_ESC_FENCE_OPEN_RE.exec(text.slice(pos));
    if (!m) return 0;
    const marker = m[1]!;
    const ch = marker[0]!;
    const len = marker.length;
    if (inFence) {
      if (ch === inFence.ch && len >= inFence.len) {
        const rest = text.slice(pos + m[0].length);
        if (/^[ \t]*(?:\\r\\n|\\n|$)/.test(rest)) {
          inFence = null;
          return m[0].length;
        }
      }
      return 0;
    }
    if (ch === '`') {
      const rest = text.slice(pos + m[0].length);
      const nextNl = rest.search(/\\r\\n|\\n/);
      const info = nextNl >= 0 ? rest.slice(0, nextNl) : rest;
      if (info.includes('`')) return 0;
    }
    inFence = { ch, len };
    return m[0].length;
  };

  for (let i = 0; i < text.length; ) {
    if (lineStart) {
      lineStart = false;
      const consumed = updateFenceAtLineStart(i);
      if (consumed > 0) {
        out += text.slice(i, i + consumed);
        i += consumed;
        continue;
      }
    }
    const c = text[i]!;
    if (!inFence && c === '`') {
      let k = i;
      while (k < text.length && text[k] === '`') k += 1;
      const run = k - i;
      if (run <= 2) {
        const end = findExactBacktickRun(text, k, run);
        if (end >= 0) {
          const span = text.slice(i, end + run);
          out += decodeQuotes ? unescapeQuotesOnly(span) : span;
          i = end + run;
          continue;
        }
      }
      out += text.slice(i, k);
      i = k;
      continue;
    }
    if (c === '\\') {
      const bs = countBackslashes(text, i);
      const afterBs = i + bs;
      const nlLen = matchEscapedNewline(text, afterBs);
      if (nlLen > 0) {
        if (bs % 2 === 1) {
          const before = text.slice(0, i);
          const after = text.slice(afterBs + nlLen);
          const prevCh = before[before.length - 1] ?? '';
          const nextCh = after[0] ?? '';
          const isDrive = MD_WIN_DRIVE_END_RE.test(before);
          if (
            inFence !== null
            || MD_ESC_BLOCK_AFTER_RE.test(after)
            || (!isDrive && /[.!?:)\]`]/.test(prevCh) && nextCh !== '' && !/[\s\\]/.test(nextCh))
            || (!hasWinDrive && /[A-Za-z0-9]/.test(prevCh) && /[A-Z]/.test(nextCh))
          ) {
            sawStructuralBreak = true;
          }
          out += `${'\\'.repeat((bs - 1) / 2)}\n`;
          lineStart = true;
        } else {
          out += `${'\\'.repeat(bs / 2)}${nlLen === 3 ? 'r\\n' : 'n'}`;
        }
        i = afterBs + nlLen;
        continue;
      }
      if (decodeQuotes && text[afterBs] === '"') {
        out += `${'\\'.repeat(Math.floor(bs / 2))}"`;
        i = afterBs + 1;
        continue;
      }
      out += text.slice(i, afterBs);
      i = afterBs;
      continue;
    }
    out += c;
    i += 1;
  }

  return sawStructuralBreak ? out : text;
}

/** Returns true when normalized task markdown should render as a block `<imp-markdown>` tree. */
export function hasTaskBlockMarkdown(raw: string): boolean {
  const norm = normalizeTaskMarkdown(raw);
  if (!norm) return false;
  return norm.includes('\n') || MD_SINGLE_BLOCK_RE.test(norm) || MD_HR_RE.test(norm);
}

function stripInlineBlockPrefix(line: string): string {
  let s = line.replace(MD_QUOTE_PREFIX_RE, '');
  const atx = MD_ATX_RE.exec(s);
  if (atx) s = atx[1] ?? '';
  else s = s.replace(MD_BULLET_PREFIX_RE, '');
  return s;
}

/**
 * Flattens block markdown markers, fenced code blocks, and newlines into a single compact line
 * preserving inline formatting (`code`, **bold**, *italic*, ~~del~~, links, and `@mentions`).
 */
export function normalizeTaskInlineMarkdown(raw: string): string {
  const norm = normalizeTaskMarkdown(raw);
  if (!norm) return '';
  if (!norm.includes('\n')) return stripInlineBlockPrefix(norm);

  const parts: string[] = [];
  let fence: { readonly ch: string; readonly len: number; readonly lines: string[] } | null = null;
  const flushFence = (): void => {
    if (!fence) return;
    const joined = fence.lines.map((l) => l.trim()).filter(Boolean).join(' ');
    if (joined) parts.push(wrapInlineCodeSpan(joined));
    fence = null;
  };

  for (const line of norm.split('\n')) {
    if (fence) {
      const trimmed = line.replace(/^ {0,3}/, '').replace(/[ \t]+$/, '');
      if (trimmed.length >= fence.len && trimmed.replaceAll(fence.ch, '') === '') {
        flushFence();
      } else {
        fence.lines.push(line);
      }
      continue;
    }
    const fm = MD_FENCE_OPEN_RE.exec(line);
    if (fm && !(fm[1]![0] === '`' && (fm[2] ?? '').includes('`'))) {
      fence = { ch: fm[1]![0]!, len: fm[1]!.length, lines: [] };
      continue;
    }
    if (!line.trim() || MD_HR_RE.test(line)) continue;
    const cleaned = stripInlineBlockPrefix(line).trim();
    if (cleaned) parts.push(cleaned);
  }
  flushFence();
  return parts.join(' ');
}

/** Formats task acceptance/step entries into a single GFM list (preserving `[x]`/`[~]`/`[ ]` markers). */
export function formatTaskMarkdownList(items: readonly string[]): string {
  const out: string[] = [];
  for (const item of items) {
    const norm = normalizeTaskMarkdown(item).trim();
    if (!norm) continue;
    const lines = norm.split('\n');
    const head = (lines[0] ?? '').replace(MD_BULLET_PREFIX_RE, '');
    out.push(`- ${head}`);
    for (let i = 1; i < lines.length; i += 1) {
      const ln = lines[i]!;
      out.push(ln.trim() ? `  ${ln}` : '');
    }
  }
  return out.join('\n');
}

export function parseTaskProposal(raw: unknown): TaskProposal | null {
  if (!isRecord(raw)) return null;
  const id = asString(raw['id']);
  if (!id) return null;
  const membersRaw = Array.isArray(raw['members']) ? raw['members'] : [];
  const members: TaskProposalMember[] = [];
  for (const m of membersRaw) {
    if (!isRecord(m)) continue;
    const mid = asString(m['id']);
    if (!mid) continue;
    members.push(
      Object.freeze({
        id: mid,
        exists: m['exists'] !== false,
        title: asString(m['title']),
        status: m['status'] != null ? normalizeTaskStatus(m['status']) : null,
      }),
    );
  }
  return Object.freeze({
    id,
    title: asString(raw['title']) ?? id,
    rule: asString(raw['rule']) ?? 'cluster',
    score: typeof raw['score'] === 'number' && Number.isFinite(raw['score']) ? raw['score'] : null,
    area: asString(raw['area']),
    member_ids: Object.freeze([...asStringList(raw['member_ids'])]),
    members: Object.freeze(members),
    updated_at: asFiniteNumber(raw['updated_at'], 0),
    node_version: asFiniteNumber(raw['node_version'], 1),
  });
}

export function parseTasksListResponse(raw: unknown): TasksListResponse | null {
  if (!isRecord(raw)) return null;
  const rawTasks = Array.isArray(raw['tasks']) ? raw['tasks'] : [];
  const tasks: TaskRow[] = [];
  for (const t of rawTasks) {
    const parsed = parseTaskRow(t);
    if (parsed) tasks.push(parsed);
  }
  const rawProps = Array.isArray(raw['proposals']) ? raw['proposals'] : [];
  const proposals: TaskProposal[] = [];
  for (const p of rawProps) {
    const parsed = parseTaskProposal(p);
    if (parsed) proposals.push(parsed);
  }
  return Object.freeze({
    ok: raw['ok'] !== false,
    store_id: asString(raw['store_id']) ?? 'default',
    tasks: Object.freeze(tasks),
    total: asFiniteNumber(raw['total'], tasks.length),
    next_cursor_ts: typeof raw['next_cursor_ts'] === 'number' && Number.isFinite(raw['next_cursor_ts']) ? raw['next_cursor_ts'] : null,
    next_cursor_id: asString(raw['next_cursor_id']),
    proposals: Object.freeze(proposals),
    dag_epoch: asFiniteNumber(raw['dag_epoch'], 0),
  });
}

export function isContainerTask(task: TaskRow): boolean {
  return task.is_container || task.children_ids.length > 0;
}

export function primaryAreaOfTask(task: TaskRow): string | null {
  for (const t of task.tags) {
    if (t.toLowerCase().startsWith('area:')) {
      const rest = t.slice(5).trim();
      if (rest) return rest;
    }
  }
  return task.channel ?? null;
}

export function hasHumanWaiting(task: TaskRow, viewerHandle?: string): boolean {
  const entries = task.waiting_on ?? [];
  if (entries.length === 0) return false;
  const cleanViewer = normalizeHumanHandle(viewerHandle ?? '');
  return entries.some((w) => {
    if (resolveWaitingEntryKind(w) !== 'human') return false;
    if (!cleanViewer) return true;
    const tgt = normalizeHumanHandle(w.target);
    return tgt === cleanViewer || tgt === 'owner' || tgt === 'human';
  });
}

export function hasAnyWaitingOn(task: TaskRow): boolean {
  return (task.waiting_on?.length ?? 0) > 0;
}

export function hasDescendantHumanWaiting(task: TaskRow, viewerHandle?: string): boolean {
  const entries = task.descendant_waiting ?? [];
  if (entries.length === 0) return false;
  const cleanViewer = normalizeHumanHandle(viewerHandle ?? '');
  return entries.some((w) => {
    if (resolveWaitingEntryKind(w) !== 'human') return false;
    if (!cleanViewer) return true;
    const tgt = normalizeHumanHandle(w.target);
    return tgt === cleanViewer || tgt === 'owner' || tgt === 'human';
  });
}

export function isWaitingOnYouTask(task: TaskRow, viewerHandle?: string): boolean {
  if (isTerminalStatus(task.status)) return false;
  if (hasHumanWaiting(task, viewerHandle)) return true;
  if (task.decision != null) return true;
  if (!isContainerTask(task) && task.status === 'needs_decision') return true;
  if (!isContainerTask(task) && task.status === 'blocked' && task.blocked_kind === 'owner') return true;
  return false;
}

export function isBlockedEscalationTask(task: TaskRow, viewerHandle?: string): boolean {
  if (isTerminalStatus(task.status)) return false;
  if (isWaitingOnYouTask(task, viewerHandle)) return false;
  if (task.tags.some((t) => t.toLowerCase() === 'parked')) return false;
  if (task.tags.some((t) => t.toLowerCase() === 'circuit-open')) return true;
  return !isContainerTask(task) && task.status === 'blocked' && task.blocked_kind === 'external';
}

export function computeTransitiveUnblocksMap(tasks: readonly TaskRow[]): ReadonlyMap<string, number> {
  const reverse = new Map<string, string[]>();
  const liveIds = new Set<string>();
  for (const t of tasks) {
    if (!isTerminalStatus(t.status)) liveIds.add(t.id);
  }
  for (const t of tasks) {
    if (isTerminalStatus(t.status)) continue;
    for (const dep of t.depends_on) {
      if (!liveIds.has(dep) || dep === t.id) continue;
      const list = reverse.get(dep) ?? [];
      list.push(t.id);
      reverse.set(dep, list);
    }
  }
  const counts = new Map<string, number>();
  for (const t of tasks) {
    if (typeof t.unblocks_count === 'number') {
      counts.set(t.id, t.unblocks_count);
      continue;
    }
    const visited = new Set<string>([t.id]);
    const queue: string[] = [...(reverse.get(t.id) ?? [])];
    while (queue.length > 0) {
      const cur = queue.shift()!;
      if (visited.has(cur)) continue;
      visited.add(cur);
      for (const nxt of reverse.get(cur) ?? []) {
        if (!visited.has(nxt)) queue.push(nxt);
      }
    }
    counts.set(t.id, Math.max(0, visited.size - 1));
  }
  return counts;
}

export function buildTaskIndex(tasks: readonly TaskRow[]): ReadonlyMap<string, TaskRow> {
  const map = new Map<string, TaskRow>();
  for (const t of tasks) map.set(t.id, t);
  return map;
}

export function buildAttentionQueue(
  tasks: readonly TaskRow[],
  proposals: readonly TaskProposal[],
  opts: { readonly nowMs?: number; readonly viewerHandle?: string } = {},
): AttentionQueue {
  const nowMs = opts.nowMs ?? Date.now();
  const byId = buildTaskIndex(tasks);
  const unblocksMap = computeTransitiveUnblocksMap(tasks);
  const dayStart = startOfLocalDayMs(nowMs);

  const waitingOnYou: AttentionItem[] = [];
  const blockedEscalations: AttentionItem[] = [];
  let activeCount = 0;
  let achievedTodayCount = 0;

  for (const t of tasks) {
    if (t.status === 'done' && t.updated_at >= dayStart) achievedTodayCount += 1;
    if (!isContainerTask(t) && (t.status === 'in_progress' || t.status === 'in_review' || t.status === 'approved')) {
      activeCount += 1;
    }
    const parentTitle = t.parent_id ? (byId.get(t.parent_id)?.title ?? t.parent_id) : null;
    const unblocksCount = unblocksMap.get(t.id) ?? 0;
    const oldestHumanWait = (t.waiting_on ?? [])
      .filter((w) => resolveWaitingEntryKind(w) === 'human' && typeof w.since_ms === 'number' && w.since_ms > 0)
      .reduce<number | null>((acc, w) => (acc === null || (w.since_ms as number) < acc ? (w.since_ms as number) : acc), null);
    const oldestMs = oldestHumanWait ?? (t.decision?.requested_at_ms && t.decision.requested_at_ms > 0 ? t.decision.requested_at_ms : t.updated_at);
    const promptSnippet =
      t.decision?.question ||
      t.blocked_reason ||
      t.parked_reason ||
      t.summary ||
      t.active_form ||
      t.origins.find((o) => o.exists && o.text)?.text ||
      '';

    if (isWaitingOnYouTask(t, opts.viewerHandle)) {
      waitingOnYou.push(
        Object.freeze({ kind: 'waiting', task: t, parentTitle, unblocksCount, oldestMs, promptSnippet }),
      );
    } else if (isBlockedEscalationTask(t, opts.viewerHandle)) {
      blockedEscalations.push(
        Object.freeze({ kind: 'blocked_escalation', task: t, parentTitle, unblocksCount, oldestMs, promptSnippet }),
      );
    }
  }

  const cmpAttention = (a: AttentionItem, b: AttentionItem): number =>
    b.unblocksCount - a.unblocksCount ||
    a.task.priority - b.task.priority ||
    a.oldestMs - b.oldestMs ||
    a.task.id.localeCompare(b.task.id);

  waitingOnYou.sort(cmpAttention);
  blockedEscalations.sort(cmpAttention);

  const sortedProposals = [...proposals].sort(
    (a, b) => (b.score ?? 0) - (a.score ?? 0) || b.updated_at - a.updated_at || a.id.localeCompare(b.id),
  );

  return Object.freeze({
    waitingOnYou: Object.freeze(waitingOnYou),
    blockedEscalations: Object.freeze(blockedEscalations),
    proposals: Object.freeze(sortedProposals),
    activeCount,
    achievedTodayCount,
  });
}

export function startOfLocalDayMs(nowMs: number): number {
  const d = new Date(nowMs);
  d.setHours(0, 0, 0, 0);
  return d.getTime();
}

export function bucketAchievedRecency(updatedAtMs: number, nowMs: number): AchievedRecencyBucket {
  const todayStart = startOfLocalDayMs(nowMs);
  if (updatedAtMs >= todayStart) return 'today';
  const weekStart = todayStart - 6 * 86_400_000;
  if (updatedAtMs >= weekStart) return 'week';
  return 'older';
}

function buildAchievedGroups(
  items: readonly ProjectedGlobalItem[],
  nowMs: number,
): { readonly groups: readonly AchievedGroup[]; readonly total: number } {
  const byBucket: Record<AchievedRecencyBucket, ProjectedGlobalItem[]> = {
    today: [],
    week: [],
    older: [],
  };
  for (const item of items) {
    byBucket[bucketAchievedRecency(item.task.updated_at, nowMs)].push(item);
  }
  const cmpDone = (a: ProjectedGlobalItem, b: ProjectedGlobalItem): number =>
    b.task.updated_at - a.task.updated_at || a.task.id.localeCompare(b.task.id);
  byBucket.today.sort(cmpDone);
  byBucket.week.sort(cmpDone);
  byBucket.older.sort(cmpDone);

  const labels: readonly [AchievedRecencyBucket, string][] = [
    ['today', 'Today'],
    ['week', 'This week'],
    ['older', 'Older'],
  ];
  const groups: AchievedGroup[] = [];
  for (const [bucket, label] of labels) {
    if (byBucket[bucket].length > 0) {
      groups.push(Object.freeze({ bucket, label, items: Object.freeze(byBucket[bucket]) }));
    }
  }
  return Object.freeze({ groups: Object.freeze(groups), total: items.length });
}

export function unresolvedPrereqsOf(
  task: TaskRow,
  byId: ReadonlyMap<string, TaskRow>,
): readonly TaskPrereqEntry[] {
  if (task.prerequisites.length > 0) {
    return task.prerequisites.filter((p) => !p.resolved && p.status !== 'done');
  }
  const out: TaskPrereqEntry[] = [];
  for (const depId of task.depends_on) {
    const dep = byId.get(depId);
    if (!dep) {
      out.push(Object.freeze({ id: depId, exists: false, deleted: false, title: null, status: null, resolved: false, stub: 'Prerequisite unavailable' }));
    } else if (dep.status !== 'done') {
      out.push(Object.freeze({ id: dep.id, exists: true, deleted: false, title: dep.title, status: dep.status, resolved: false }));
    }
  }
  return Object.freeze(out);
}

export function ancestorTrailOf(
  task: TaskRow,
  byId: ReadonlyMap<string, TaskRow>,
): readonly { readonly id: string; readonly title: string }[] {
  const trail: { readonly id: string; readonly title: string }[] = [];
  const seen = new Set<string>([task.id]);
  let curId = task.parent_id;
  while (curId && !seen.has(curId) && trail.length < 12) {
    seen.add(curId);
    const node = byId.get(curId);
    trail.unshift(Object.freeze({ id: curId, title: node?.title ?? curId }));
    curId = node?.parent_id ?? null;
  }
  return Object.freeze(trail);
}

const TASK_TAG_EXCLUDE: SearchTagExclude = {
  tags: new Set(['task', 'waiting']),
  prefixes: ['waiting:', 'status:', 'priority:'],
};

/** Declared `#<tag>` facets surfaced by `tasks.board` inside `<imp-omnibox mode="search">`. */
export const TASK_SEARCH_TAGS: readonly PageSearchTag[] = Object.freeze([
  { tag: 'attention', description: 'Needs decision or blocked escalation', icon: 'alert-circle', alwaysShow: true },
  { tag: 'waiting:me', description: 'Waiting on you', icon: 'user', alwaysShow: true },
  { tag: 'waiting', description: 'Has active wait', icon: 'user' },
  { tag: 'in_progress', description: 'In progress', icon: 'bot', alwaysShow: true },
  { tag: 'in_review', description: 'In review', icon: 'eye', alwaysShow: true },
  { tag: 'blocked', description: 'Blocked', icon: 'alert-triangle', alwaysShow: true },
  { tag: 'todo', description: 'Todo', icon: 'square' },
  { tag: 'approved', description: 'Approved', icon: 'check' },
  { tag: 'needs_decision', description: 'Needs decision', icon: 'alert-circle' },
  { tag: 'done', description: 'Done', icon: 'check-circle', alwaysShow: true },
  { tag: 'archived', description: 'Archived', icon: 'folder' },
  { tag: 'working', description: 'Actively in progress', icon: 'bot' },
  { tag: 'container', description: 'Container task with subtasks', icon: 'folder' },
  { tag: 'proposal', description: 'Proposed grouping', icon: 'folder' },
]);

function formatTaskWaitingTag(entry: TaskWaitingEntry): string | null {
  const kind = resolveWaitingEntryKind(entry);
  const id = stripAt(entry.target).replace(/^(?:human|agent|role|external):/i, '').trim().toLowerCase();
  if (!id) return null;
  const tok = `waiting:${kind}:${id}`;
  return isSearchTagBody(tok) ? tok : null;
}

function collectRealTaskTags(task: TaskRow): string[] {
  const out = new Set<string>();
  for (const raw of task.tags) {
    const t = sanitizeNodeSearchTag(raw, TASK_TAG_EXCLUDE);
    if (t) out.add(t);
  }
  return [...out];
}

/**
 * Collects canonical lowercase `#` search tags for a task, deriving `#waiting*` strictly
 * from typed `waiting_on` / `descendant_waiting` entries (never raw `waiting:*` node tags).
 */
export function collectTaskSearchTags(task: TaskRow, viewerHandle?: string): readonly string[] {
  const out = new Set<string>();
  out.add(task.status);
  out.add(`status:${task.status}`);
  if (Number.isFinite(task.priority)) out.add(`priority:${Math.trunc(task.priority)}`);
  const waitMe = isWaitingOnYouTask(task, viewerHandle);
  if (waitMe || isBlockedEscalationTask(task, viewerHandle)) out.add('attention');
  if (task.status === 'in_progress' || (task.rollup?.active_leaves ?? 0) > 0) out.add('working');
  const entries = [...(task.waiting_on ?? []), ...(task.descendant_waiting ?? [])];
  if (waitMe || entries.length > 0) out.add('waiting');
  if (waitMe) out.add('waiting:me');
  for (const w of entries) {
    const ct = formatTaskWaitingTag(w);
    if (ct) out.add(ct);
  }
  if (isContainerTask(task)) out.add('container');
  if (task.channel) {
    const ch = sanitizeNodeSearchTag(`channel:${task.channel}`, TASK_TAG_EXCLUDE);
    if (ch) out.add(ch);
  }
  for (const t of collectRealTaskTags(task)) out.add(t);
  return [...out];
}

function matchesTaskWaitingToken(task: TaskRow, tok: string, viewerHandle?: string): boolean {
  if (tok === 'waiting:me' || tok === 'waiting:human') {
    return isWaitingOnYouTask(task, viewerHandle);
  }
  const rest = tok.slice('waiting:'.length);
  const entries = [...(task.waiting_on ?? []), ...(task.descendant_waiting ?? [])];
  if (rest.startsWith('@')) {
    const who = stripAgentPrincipal(rest).toLowerCase();
    const active = stripAgentPrincipal(resolveTaskAssignee(task)).toLowerCase();
    return who.length > 0 && (
      entries.some(
        (w) => resolveWaitingEntryKind(w) === 'agent' && stripAgentPrincipal(w.target).toLowerCase() === who,
      )
      || stripAgentPrincipal(task.owner ?? '').toLowerCase() === who
      || (active.length > 0 && active === who)
    );
  }
  if (rest.startsWith('human:') || rest.startsWith('agent:')) {
    return entries.some((w) => formatTaskWaitingTag(w) === tok);
  }
  if (rest.startsWith('role:')) {
    const role = rest.slice(5);
    return entries.some(
      (w) => resolveWaitingEntryKind(w) === 'role' && stripAt(w.target).replace(/^role:/i, '').toLowerCase() === role,
    );
  }
  if (rest.startsWith('external:')) {
    const ext = rest.slice(9);
    return entries.some((w) => resolveWaitingEntryKind(w) === 'external' && w.target.toLowerCase().includes(ext))
      || (task.status === 'blocked' && task.blocked_kind === 'external');
  }
  return entries.some((w) => w.target.toLowerCase().includes(rest));
}

const clipSearchText = (raw: string, max: number): string => {
  const s = raw.replace(/\s+/g, ' ').trim();
  return s.length <= max ? s : `${s.slice(0, max - 1).trimEnd()}\u2026`;
};

/** Builds page-scoped search entries for visible `tasks.board` rows and optional grouping proposals. */
export function buildTaskSearchItems(
  entries: readonly { readonly task: TaskRow; readonly category: string }[],
  opts: {
    readonly viewerHandle?: string;
    readonly proposals?: readonly TaskProposal[];
    readonly formatStatus?: (status: TaskStatus) => string;
    readonly resolveTaskTarget?: (taskId: string) => HTMLElement | null;
    readonly resolveProposalTarget?: (proposalId: string) => HTMLElement | null;
  } = {},
): readonly PageSearchItem[] {
  const out: PageSearchItem[] = [];
  const seen = new Set<string>();
  for (const { task: t, category } of entries) {
    if (seen.has(t.id) || out.length >= 500) continue;
    seen.add(t.id);
    const assignee = resolveTaskAssignee(t);
    const area = primaryAreaOfTask(t) ?? '';
    const st = opts.formatStatus ? opts.formatStatus(t.status) : t.status;
    const prio = `P${Math.trunc(t.priority)}`;
    const realTags = collectRealTaskTags(t);
    const desc = clipSearchText(
      [st, t.id, assignee, area, t.active_form ?? t.summary ?? ''].filter(Boolean).join(' \u00b7 '),
      200,
    );
    const kws = new Set<string>([
      t.id, t.status, st, prio,
      t.owner ?? '', assignee, assignee ? `@${stripAgentPrincipal(assignee)}` : '',
      t.channel ?? '', area, t.active_form ?? '', t.summary ?? '',
      ...realTags,
    ].map((s) => s.trim()).filter(Boolean));
    out.push({
      id: `item:${t.id}`,
      label: clipSearchText(t.title || t.id, 120),
      ...(desc ? { description: desc } : {}),
      category,
      badge: prio,
      icon: 'check-square',
      keywords: [...kws],
      tags: collectTaskSearchTags(t, opts.viewerHandle),
      ...(opts.resolveTaskTarget ? { resolveTarget: () => opts.resolveTaskTarget!(t.id) } : {}),
    });
  }
  for (const p of opts.proposals ?? []) {
    if (out.length >= 500) break;
    const pTags = ['proposal', 'attention'];
    if (p.area) {
      const at = sanitizeNodeSearchTag(`area:${p.area}`, TASK_TAG_EXCLUDE);
      if (at) pTags.push(at);
    }
    const desc = clipSearchText([p.area ?? '', p.rule, `${p.members.length} tasks`].filter(Boolean).join(' \u00b7 '), 200);
    out.push({
      id: `item:${p.id}`,
      label: clipSearchText(p.title || p.id, 120),
      ...(desc ? { description: desc } : {}),
      category: 'Proposed groupings',
      badge: 'Proposal',
      icon: 'folder',
      keywords: [p.id, p.area ?? '', p.rule, ...p.members.map((m) => m.title ?? m.id)].filter(Boolean),
      tags: pTags,
      ...(opts.resolveProposalTarget ? { resolveTarget: () => opts.resolveProposalTarget!(p.id) } : {}),
    });
  }
  return out;
}

export function matchesTaskFilter(
  task: TaskRow,
  filter: Pick<TasksBoardRouteParams, 'scope' | 'status' | 'q'>,
  viewerHandle?: string,
): boolean {
  const scope = filter.scope.trim().toLowerCase();
  if (scope) {
    if (scope === 'waiting:me') {
      if (!isWaitingOnYouTask(task, viewerHandle)) return false;
    } else if (scope.startsWith('area:')) {
      const want = scope.slice(5).trim();
      if (!task.tags.some((t) => t.toLowerCase() === `area:${want}`)) return false;
    } else if (scope.startsWith('channel:')) {
      const want = scope.slice(8).trim();
      if ((task.channel ?? '').toLowerCase() !== want) return false;
    }
  }

  const rawQ = filter.q.trim();
  const tokens = rawQ ? rawQ.split(/\s+/).filter(Boolean) : [];
  const wantStatus = filter.status.trim().toLowerCase();
  if (wantStatus) {
    if (task.status !== wantStatus) return false;
  } else if (
    task.status === 'archived'
    && !tokens.some((t) => {
      const l = t.toLowerCase();
      return l === 'status:archived' || l === '#status:archived' || l === '#archived';
    })
  ) {
    return false;
  }

  if (tokens.length === 0) return true;
  let cachedTags: readonly string[] | null = null;
  for (const rawTok of tokens) {
    const tok = rawTok.toLowerCase();
    if (tok.startsWith('#')) {
      const tag = tok.slice(1);
      if (!tag) continue;
      if (isSearchTagBody(tag)) {
        if (tag.startsWith('waiting:')) {
          if (!matchesTaskWaitingToken(task, tag, viewerHandle)) return false;
          continue;
        }
        if (cachedTags === null) cachedTags = collectTaskSearchTags(task, viewerHandle);
        if (!cachedTags.includes(tag)) return false;
        continue;
      }
    }
    if (tok.startsWith('waiting:')) {
      if (!matchesTaskWaitingToken(task, tok, viewerHandle)) return false;
      continue;
    }
    if (tok.startsWith('status:')) {
      if (task.status !== tok.slice(7)) return false;
      continue;
    }
    if (tok.startsWith('owner:')) {
      const want = tok.slice(6);
      const active = resolveTaskAssignee(task).toLowerCase();
      if (!(task.owner ?? '').toLowerCase().includes(want) && !active.includes(want)) return false;
      continue;
    }
    if (tok.startsWith('area:')) {
      const want = tok.slice(5);
      if (!task.tags.some((t) => t.toLowerCase() === `area:${want}`)) return false;
      continue;
    }
    if (tok.startsWith('channel:')) {
      if ((task.channel ?? '').toLowerCase() !== tok.slice(8)) return false;
      continue;
    }
    const hay = [
      task.id,
      task.title,
      task.summary ?? '',
      task.owner ?? '',
      resolveTaskAssignee(task),
      task.channel ?? '',
      task.active_form ?? '',
      ...task.tags,
    ]
      .join('\n')
      .toLowerCase();
    if (!hay.includes(tok)) return false;
  }
  return true;
}

export function hasActiveBoardFilter(filter: Pick<TasksBoardRouteParams, 'scope' | 'status' | 'q'>): boolean {
  return Boolean(filter.scope.trim() || filter.status.trim() || filter.q.trim());
}

export function isLiveRootTask(task: TaskRow, viewerHandle?: string): boolean {
  if (isTerminalStatus(task.status)) return false;
  if (hasHumanWaiting(task, viewerHandle) || hasDescendantHumanWaiting(task, viewerHandle)) return true;
  if (hasAnyWaitingOn(task) || (task.descendant_waiting?.length ?? 0) > 0) return true;
  if (task.rollup) {
    if (task.rollup.live || task.rollup.own_decision || task.rollup.descendant_decisions > 0) return true;
  }
  if (task.decision != null) return true;
  return LIVE_LEAF_STATUSES.has(task.status);
}

export function projectGlobalRootLanes(
  tasks: readonly TaskRow[],
  opts: {
    readonly filter?: Pick<TasksBoardRouteParams, 'scope' | 'status' | 'q'>;
    readonly nowMs?: number;
    readonly viewerHandle?: string;
  } = {},
): GlobalRootLanes {
  const nowMs = opts.nowMs ?? Date.now();
  const byId = buildTaskIndex(tasks);
  const filter = opts.filter ?? { scope: '', status: '', q: '' };
  const activeFilter = hasActiveBoardFilter(filter);

  const candidates = tasks.filter((t) => {
    if (!activeFilter && t.parent_id) return false;
    return matchesTaskFilter(t, filter, opts.viewerHandle);
  });

  const live: ProjectedGlobalItem[] = [];
  const upNext: ProjectedGlobalItem[] = [];
  const doneItems: ProjectedGlobalItem[] = [];

  for (const t of candidates) {
    const item: ProjectedGlobalItem = Object.freeze({
      task: t,
      ancestorTrail: activeFilter ? ancestorTrailOf(t, byId) : [],
      unresolvedPrereqs: unresolvedPrereqsOf(t, byId),
      primaryArea: primaryAreaOfTask(t),
    });
    if (isTerminalStatus(t.status)) {
      doneItems.push(item);
    } else if (isLiveRootTask(t, opts.viewerHandle)) {
      live.push(item);
    } else {
      upNext.push(item);
    }
  }

  live.sort(
    (a, b) =>
      Number(isWaitingOnYouTask(b.task, opts.viewerHandle)) - Number(isWaitingOnYouTask(a.task, opts.viewerHandle)) ||
      a.task.priority - b.task.priority ||
      Number(isContainerTask(b.task)) - Number(isContainerTask(a.task)) ||
      b.task.updated_at - a.task.updated_at ||
      a.task.id.localeCompare(b.task.id),
  );

  upNext.sort(
    (a, b) =>
      Number(a.unresolvedPrereqs.length > 0) - Number(b.unresolvedPrereqs.length > 0) ||
      a.task.priority - b.task.priority ||
      b.task.updated_at - a.task.updated_at ||
      a.task.id.localeCompare(b.task.id),
  );

  const achieved = buildAchievedGroups(doneItems, nowMs);
  return Object.freeze({
    live: Object.freeze(live),
    upNext: Object.freeze(upNext),
    achieved: achieved.groups,
    achievedTotal: achieved.total,
  });
}

/**
 * Computes 1-level drill-in view for `focus=<container_id>`:
 * - Groups active direct children (`parent_id === focusId`) into topological waves (`Wave 1`, `Wave 2`, ...)
 *   using Kahn's algorithm on the induced `depends_on` subgraph of those siblings.
 * - Cross-branch or deleted/missing prerequisites appear as compact `crossBranchDeps` chips.
 * - Terminal (`done`, and `archived` only if explicitly filtered) children go into collapsed `Achieved`.
 */
export function projectDrilledContainer(
  focusId: string,
  tasks: readonly TaskRow[],
  opts: {
    readonly filter?: Pick<TasksBoardRouteParams, 'scope' | 'status' | 'q'>;
    readonly nowMs?: number;
    readonly viewerHandle?: string;
  } = {},
): DrilledContainerView {
  const nowMs = opts.nowMs ?? Date.now();
  const byId = buildTaskIndex(tasks);
  const focusTask = byId.get(focusId) ?? null;
  const filter = opts.filter ?? { scope: '', status: '', q: '' };
  const ancestors = focusTask
    ? [...ancestorTrailOf(focusTask, byId), Object.freeze({ id: focusTask.id, title: focusTask.title })]
    : [Object.freeze({ id: focusId, title: focusId })];

  const directChildren = tasks.filter(
    (t) => t.parent_id === focusId && matchesTaskFilter(t, filter, opts.viewerHandle),
  );

  const activeChildren: TaskRow[] = [];
  const doneItems: ProjectedGlobalItem[] = [];
  for (const t of directChildren) {
    if (isTerminalStatus(t.status)) {
      doneItems.push(
        Object.freeze({
          task: t,
          ancestorTrail: [],
          unresolvedPrereqs: unresolvedPrereqsOf(t, byId),
          primaryArea: primaryAreaOfTask(t),
        }),
      );
    } else {
      activeChildren.push(t);
    }
  }

  const activeIds = new Set<string>(activeChildren.map((t) => t.id));
  const inDegree = new Map<string, number>();
  const outgoing = new Map<string, string[]>();
  for (const t of activeChildren) {
    inDegree.set(t.id, 0);
    outgoing.set(t.id, []);
  }
  for (const t of activeChildren) {
    const seenDeps = new Set<string>();
    for (const depId of t.depends_on) {
      if (depId === t.id || !activeIds.has(depId) || seenDeps.has(depId)) continue;
      seenDeps.add(depId);
      inDegree.set(t.id, (inDegree.get(t.id) ?? 0) + 1);
      outgoing.get(depId)!.push(t.id);
    }
  }

  const cmpSibling = (a: TaskRow, b: TaskRow): number =>
    Number(isLiveRootTask(b, opts.viewerHandle)) - Number(isLiveRootTask(a, opts.viewerHandle)) ||
    a.priority - b.priority ||
    b.updated_at - a.updated_at ||
    a.id.localeCompare(b.id);

  const activeById = new Map<string, TaskRow>(activeChildren.map((t) => [t.id, t]));
  const waves: KahnWave[] = [];
  let frontier: TaskRow[] = activeChildren.filter((t) => (inDegree.get(t.id) ?? 0) === 0);
  const placed = new Set<string>();

  const toWaveItem = (t: TaskRow): WaveItem => {
    const unresolved = unresolvedPrereqsOf(t, byId);
    const crossBranchDeps = unresolved.filter((p) => !activeIds.has(p.id));
    return Object.freeze({
      task: t,
      crossBranchDeps: Object.freeze(crossBranchDeps),
      primaryArea: primaryAreaOfTask(t),
    });
  };

  while (frontier.length > 0) {
    frontier.sort(cmpSibling);
    const waveIdx = waves.length + 1;
    waves.push(
      Object.freeze({
        index: waveIdx,
        label: `Wave ${waveIdx}`,
        items: Object.freeze(frontier.map(toWaveItem)),
      }),
    );
    const nextFrontier: TaskRow[] = [];
    for (const cur of frontier) {
      placed.add(cur.id);
      for (const nxtId of outgoing.get(cur.id) ?? []) {
        const nextDeg = (inDegree.get(nxtId) ?? 0) - 1;
        inDegree.set(nxtId, nextDeg);
        if (nextDeg === 0 && !placed.has(nxtId)) {
          const nxt = activeById.get(nxtId);
          if (nxt) nextFrontier.push(nxt);
        }
      }
    }
    frontier = nextFrontier;
  }

  const remaining = activeChildren.filter((t) => !placed.has(t.id));
  if (remaining.length > 0) {
    remaining.sort(cmpSibling);
    const waveIdx = waves.length + 1;
    waves.push(
      Object.freeze({
        index: waveIdx,
        label: `Wave ${waveIdx}`,
        items: Object.freeze(remaining.map(toWaveItem)),
      }),
    );
  }

  const achieved = buildAchievedGroups(doneItems, nowMs);
  return Object.freeze({
    focusId,
    focusTask,
    ancestors: Object.freeze(ancestors),
    waves: Object.freeze(waves),
    achieved: achieved.groups,
    achievedTotal: achieved.total,
  });
}

export function collectScopeFacets(tasks: readonly TaskRow[], maxPills = 4): readonly ScopeFacetPill[] {
  const counts = new Map<string, { label: string; count: number }>();
  for (const t of tasks) {
    if (isTerminalStatus(t.status)) continue;
    for (const rawTag of t.tags) {
      if (rawTag.toLowerCase().startsWith('area:')) {
        const name = rawTag.slice(5).trim();
        if (!name) continue;
        const id = `area:${name.toLowerCase()}`;
        const prev = counts.get(id);
        counts.set(id, { label: name, count: (prev?.count ?? 0) + 1 });
      }
    }
    if (t.channel) {
      const ch = t.channel.trim();
      if (ch) {
        const id = `channel:${ch.toLowerCase()}`;
        const prev = counts.get(id);
        counts.set(id, { label: `#${ch}`, count: (prev?.count ?? 0) + 1 });
      }
    }
  }
  return Object.freeze(
    [...counts.entries()]
      .sort((a, b) => b[1].count - a[1].count || a[1].label.localeCompare(b[1].label))
      .slice(0, maxPills)
      .map(([id, meta]) => Object.freeze({ id, label: meta.label, count: meta.count })),
  );
}

export interface TaskFilterState {
  readonly tab: TaskTab;
  readonly scope: string;
  readonly status: string;
  readonly q: string;
}

export interface TaskFilterShortcut {
  readonly id: string;
  readonly label: string;
  readonly icon?: IconName;
  readonly active: boolean;
  readonly count?: number;
}

type StatusShortcutVisibility = 'always' | 'nonempty' | 'active';

const STATUS_SHORTCUT_SPECS: readonly (readonly [TaskStatus, string, IconName | undefined, StatusShortcutVisibility])[] = [
  ['in_progress', 'In progress', 'bot', 'always'],
  ['in_review', 'In review', 'eye', 'always'],
  ['approved', 'Approved', 'check', 'nonempty'],
  ['blocked', 'Blocked', 'alert-triangle', 'always'],
  ['todo', 'Todo', 'square', 'nonempty'],
  ['done', 'Done', 'check-circle', 'always'],
  ['needs_decision', 'Needs decision', 'alert-circle', 'active'],
  ['archived', 'Archived', undefined, 'nonempty'],
];

/** Returns true when filtering requests `done` or `archived` tasks (requiring `include_archived=true` on list fetch). */
export function needsTerminalTaskFetch(status: string, q = ''): boolean {
  const st = status.trim().toLowerCase();
  if (st === 'done' || st === 'archived') return true;
  const rawQ = q.trim().toLowerCase();
  if (!rawQ) return false;
  return rawQ.split(/\s+/).some((tok) =>
    tok === 'status:done' || tok === 'status:archived'
    || tok === '#done' || tok === '#archived'
    || tok === '#status:done' || tok === '#status:archived',
  );
}

/** Returns true when either the Attention view or any `scope`/`status`/`q` filter is active. */
export function hasActiveTaskViewFilter(state: TaskFilterState): boolean {
  return state.tab === 'attention' || hasActiveBoardFilter(state);
}

/** Filters an Attention queue by free-text/structured query `q` while preserving original queue totals. */
export function filterAttentionQueue(
  queue: AttentionQueue,
  q: string,
  viewerHandle?: string,
): AttentionQueue {
  const rawQ = q.trim();
  if (!rawQ) return queue;
  const filter = { scope: '', status: '', q: rawQ };
  const tokens = rawQ.toLowerCase().split(/\s+/).filter(Boolean);
  const matchesProposal = (p: TaskProposal): boolean => {
    const hay = [
      p.id,
      p.title,
      p.area ?? '',
      p.rule,
      ...p.members.map((m) => m.title ?? m.id),
    ].join('\n').toLowerCase();
    return tokens.every((tok) => {
      if (tok === '#') return true;
      if (tok.startsWith('#') && isSearchTagBody(tok.slice(1))) {
        const tag = tok.slice(1);
        if (tag === 'proposal' || tag === 'attention') return true;
        return Boolean(p.area) && tag === `area:${p.area!.toLowerCase()}`;
      }
      return tok.startsWith('area:')
        ? (p.area ?? '').toLowerCase() === tok.slice(5)
        : hay.includes(tok);
    });
  };
  return Object.freeze({
    ...queue,
    waitingOnYou: Object.freeze(queue.waitingOnYou.filter((it) => matchesTaskFilter(it.task, filter, viewerHandle))),
    blockedEscalations: Object.freeze(
      queue.blockedEscalations.filter((it) => matchesTaskFilter(it.task, filter, viewerHandle)),
    ),
    proposals: Object.freeze(queue.proposals.filter(matchesProposal)),
  });
}

function makeShortcut(
  id: string,
  label: string,
  active: boolean,
  count: number,
  icon?: IconName,
): TaskFilterShortcut {
  return Object.freeze({
    id,
    label,
    ...(icon ? { icon } : {}),
    active,
    ...(count > 0 ? { count } : {}),
  });
}

/** Builds `<imp-filter-box>` shortcut descriptors with live counts for `tasks.board`. */
export function buildTaskFilterShortcuts(
  tasks: readonly TaskRow[],
  queue: AttentionQueue,
  state: TaskFilterState,
): readonly TaskFilterShortcut[] {
  const statusCounts = new Map<TaskStatus, number>();
  let openCount = 0;
  for (const t of tasks) {
    statusCounts.set(t.status, (statusCounts.get(t.status) ?? 0) + 1);
    if (!isTerminalStatus(t.status)) openCount += 1;
  }
  const activeScope = state.scope.trim().toLowerCase();
  const activeStatus = state.status.trim().toLowerCase();
  const attentionCount = queue.waitingOnYou.length + queue.blockedEscalations.length + queue.proposals.length;

  const out: TaskFilterShortcut[] = [
    makeShortcut('attention', 'Attention', state.tab === 'attention', attentionCount, 'inbox'),
    makeShortcut('scope:waiting:me', 'Waiting on me', activeScope === 'waiting:me', queue.waitingOnYou.length, 'user'),
  ];

  let sawActiveStatus = !activeStatus;
  for (const [st, label, icon, vis] of STATUS_SHORTCUT_SPECS) {
    const count = statusCounts.get(st) ?? 0;
    const active = activeStatus === st;
    if (active) sawActiveStatus = true;
    if (vis === 'always' || active || (vis === 'nonempty' && count > 0)) {
      out.push(makeShortcut(`status:${st}`, label, active, count, icon));
    }
  }
  if (!sawActiveStatus) {
    out.push(makeShortcut(`status:${activeStatus}`, activeStatus, true, 0));
  }

  const facets = collectScopeFacets(tasks);
  let sawActiveScope = !activeScope || activeScope === 'waiting:me';
  for (const f of facets) {
    const active = activeScope === f.id;
    if (active) sawActiveScope = true;
    if (active || facets.length > 1 || f.count < openCount) {
      out.push(makeShortcut(`scope:${f.id}`, f.label, active, f.count));
    }
  }
  if (!sawActiveScope) {
    const label = activeScope.startsWith('channel:')
      ? `#${activeScope.slice(8)}`
      : activeScope.startsWith('area:')
        ? activeScope.slice(5)
        : activeScope;
    out.push(makeShortcut(`scope:${activeScope}`, label, true, 0));
  }

  return Object.freeze(out);
}

/** Applies a single `<imp-filter-box>` shortcut toggle onto canonical `tab`/`scope`/`status`/`q` state. */
export function applyTaskFilterShortcutToggle(
  state: TaskFilterState,
  id: string,
  active: boolean,
): TaskFilterState {
  if (id === 'attention') {
    return Object.freeze(
      active
        ? { tab: 'attention', scope: '', status: '', q: state.q }
        : { tab: 'global', scope: state.scope, status: state.status, q: state.q },
    );
  }
  if (id.startsWith('scope:')) {
    const val = id.slice(6).trim().toLowerCase();
    if (!val) return state;
    return Object.freeze(
      active
        ? { tab: 'global', scope: val, status: state.status, q: state.q }
        : { ...state, scope: state.scope.trim().toLowerCase() === val ? '' : state.scope },
    );
  }
  if (id.startsWith('status:')) {
    const val = id.slice(7).trim().toLowerCase();
    if (!val) return state;
    return Object.freeze(
      active
        ? { tab: 'global', scope: state.scope, status: val, q: state.q }
        : { ...state, status: state.status.trim().toLowerCase() === val ? '' : state.status },
    );
  }
  return state;
}

function stripAt(raw: string): string {
  return (typeof raw === 'string' ? raw : '').trim().replace(/^@+/, '').trim();
}

/** Returns true when `handle` is empty or a generic human placeholder. */
export function isGenericHumanHandle(handle: string): boolean {
  return GENERIC_HUMAN_HANDLES.has(handle.trim().toLowerCase());
}

/** Normalizes a human handle or email-form principal into a lowercase ASCII display handle. */
export function normalizeHumanHandle(raw: string): string {
  const s = stripAt(raw);
  if (!s || NON_HUMAN_PREFIX_RE.test(s)) return '';
  const noPrefix = s.replace(/^human:/i, '').trim().replace(/^@+/, '');
  const local = noPrefix.split('@')[0] ?? '';
  return local.toLowerCase().replace(/[^a-z0-9._-]/g, '').slice(0, 64);
}

/** Strips leading `@` and `agent:` prefixes while preserving the exact principal ID and casing. */
export function stripAgentPrincipal(raw: string): string {
  const s = stripAt(raw);
  return /^agent:/i.test(s) ? stripAt(s.slice(6)) : s;
}

/** Returns true for synthetic/non-profile handles (`system`, `store`, `unknown`, `role:*`, `node:*`, `external:*`). */
export function isSyntheticTaskPrincipal(raw: string): boolean {
  const s = stripAt(raw);
  if (!s || NON_PROFILE_PREFIX_RE.test(s)) return true;
  const bare = stripAgentPrincipal(s);
  return !bare || SYNTHETIC_PRINCIPAL_RE.test(bare) || NON_PROFILE_PREFIX_RE.test(bare);
}

/** Builds the canonical deep-link URL for an exact agent or human profile. */
export function taskProfileHref(target: TaskProfileTarget): string {
  const q = encodeURIComponent(target.id);
  if (target.kind === 'human') return `/?view=agents&human=${q}`;
  return target.id ? `/?view=agents&agent=${q}` : '/?view=agents';
}

/** Builds the canonical Workbench navigation patch for a resolved agent or human profile. */
export function taskProfileRoute(target: TaskProfileTarget): TaskProfileRoute {
  return target.kind === 'human'
    ? Object.freeze({ view: 'agents', agent: '', human: target.id, focus: '' })
    : Object.freeze({ view: 'agents', agent: target.id, human: '', focus: '' });
}

/** Resolves a principal or `@mention` into an exact agent/human profile target, or `null` when non-profile. */
export function resolveTaskProfileTarget(
  raw: string,
  kindHint?: 'human' | 'agent' | 'role' | 'external' | 'system',
  ctx?: TaskProfileContext,
): TaskProfileTarget | null {
  if (kindHint === 'role' || kindHint === 'external' || kindHint === 'system') return null;
  const s = stripAt(raw);
  if (!s || NON_PROFILE_PREFIX_RE.test(s)) return null;
  const vc = normalizeHumanHandle(ctx?.viewerHandle ?? '');
  const ev = vc && !isGenericHumanHandle(vc) ? vc : '';
  const toHuman = (input: string): TaskProfileTarget | null => {
    const h = normalizeHumanHandle(input);
    if (!h) return input.replace(/^human:/i, '').trim() ? null : { kind: 'human', id: ev || 'owner' };
    return { kind: 'human', id: isGenericHumanHandle(h) ? (ev || h) : h };
  };
  const toAgent = (input: string): TaskProfileTarget | null => {
    const id = stripAgentPrincipal(input);
    return !id || isSyntheticTaskPrincipal(id) || /^human:/i.test(id) || /\s/.test(id)
      ? null
      : { kind: 'agent', id };
  };
  if (/^human:/i.test(s)) return toHuman(s);
  if (/^agent:/i.test(s)) return toAgent(s);
  if (kindHint === 'human') return toHuman(s);
  if (kindHint === 'agent') return toAgent(s);
  if (SYNTHETIC_PRINCIPAL_RE.test(s) || /\s/.test(s)) return null;
  const lower = s.toLowerCase();
  if (isGenericHumanHandle(lower)) return { kind: 'human', id: ev || lower };
  if (ev && lower === ev) return { kind: 'human', id: ev };
  if (ctx?.knownAgents?.has(lower)) return { kind: 'agent', id: s };
  if (ctx?.knownHumans?.has(lower)) return { kind: 'human', id: lower };
  const looked = ctx?.lookupKind?.(s);
  if (looked === 'agent') return { kind: 'agent', id: s };
  if (looked === 'human') return { kind: 'human', id: lower };
  if (s.includes('@')) return toHuman(s);
  // Keep bare VCS `@HEAD` revision refs inert unless explicitly prefixed or a known actor.
  return lower === 'head' ? null : { kind: 'agent', id: s };
}

/** Canonical deduplication key for comparing raw principals (e.g. `agent:worker-1` vs `worker-1`). */
export function taskPrincipalKey(raw: string, ctx?: TaskProfileContext): string {
  const s = stripAt(raw);
  if (!s) return '';
  const t = resolveTaskProfileTarget(s, undefined, ctx);
  return t ? `${t.kind}:${t.id.toLowerCase()}` : `raw:${s.toLowerCase()}`;
}

function pickLastNonEmpty(list: readonly unknown[] | undefined): string {
  if (!list) return '';
  let fallback = '';
  for (let i = list.length - 1; i >= 0; i -= 1) {
    const item = list[i];
    if (typeof item !== 'string') continue;
    const clean = item.trim();
    if (!clean) continue;
    if (!isSyntheticTaskPrincipal(clean)) return clean;
    if (!fallback) fallback = clean;
  }
  return fallback;
}

function pickPrincipalField(body: Readonly<Record<string, unknown>> | null | undefined, key: string): string {
  if (!body) return '';
  const v = body[key];
  if (typeof v === 'string') return v.trim();
  return Array.isArray(v) ? pickLastNonEmpty(v) : '';
}

/**
 * Resolves exact concrete principals for a task, preferring dispatched reviewer (when `in_review`)
 * or dispatched/working agent instances over generic assignee/owner fields.
 */
export function resolveTaskPrincipals(task: TaskRow, overlay?: TaskPrincipalOverlay): ResolvedTaskPrincipals {
  const body = overlay?.body ?? null;
  const reviewer =
    task.dispatched_reviewer?.trim()
    || pickLastNonEmpty(task.dispatched_reviewers)
    || pickPrincipalField(body, 'dispatched_reviewer')
    || pickPrincipalField(body, 'dispatched_reviewers');
  const dispatchedWorker =
    task.dispatched_worker?.trim()
    || pickLastNonEmpty(task.dispatched_workers)
    || task.dispatched_agent?.trim()
    || task.dispatched_pm?.trim()
    || pickPrincipalField(body, 'dispatched_worker')
    || pickPrincipalField(body, 'dispatched_workers')
    || pickPrincipalField(body, 'dispatched_agent')
    || pickPrincipalField(body, 'dispatched_pm');
  const activeWorking = isTerminalStatus(task.status) ? '' : pickLastNonEmpty(overlay?.workingOn);
  const assignee =
    task.assignee?.trim()
    || pickPrincipalField(body, 'assignee')
    || pickLastNonEmpty(overlay?.assignedTo);
  const owner = task.owner?.trim() || pickPrincipalField(body, 'owner');
  const order = task.status === 'in_review'
    ? [reviewer, activeWorking, dispatchedWorker, assignee, owner]
    : [dispatchedWorker, activeWorking, assignee, owner, reviewer];
  const primary = order.find((c) => c.length > 0 && !isSyntheticTaskPrincipal(c)) ?? order.find(Boolean) ?? '';

  const seenRev = new Set<string>();
  const reviewers: string[] = [];
  const pushRev = (raw: string | undefined): void => {
    const clean = raw?.trim() ?? '';
    if (!clean) return;
    const k = taskPrincipalKey(clean);
    if (!k || seenRev.has(k)) return;
    seenRev.add(k);
    reviewers.push(clean);
  };
  pushRev(reviewer);
  for (const r of task.dispatched_reviewers ?? []) pushRev(r);
  if (body) for (const r of asStringList(body['dispatched_reviewers'])) pushRev(r);
  for (const r of task.reviewers ?? []) pushRev(r);
  if (body) for (const r of asStringList(body['reviewers'])) pushRev(r);
  for (const r of overlay?.reviewBy ?? []) pushRev(r);

  return Object.freeze({
    primary,
    owner,
    worker: dispatchedWorker || activeWorking,
    reviewer,
    assignee,
    reviewers: Object.freeze(reviewers),
  });
}

/** Returns the single most concrete active principal ID for a task (or `''`). */
export function resolveTaskAssignee(task: TaskRow, overlay?: TaskPrincipalOverlay): string {
  return resolveTaskPrincipals(task, overlay).primary;
}

/** Collects lowercase known agent/human handle sets from Store actors and explicit task principals. */
export function collectTaskProfileContext(opts: {
  readonly viewerHandle?: string | undefined;
  readonly actors?: Iterable<{ readonly id: string; readonly tags?: readonly string[]; readonly deleted?: boolean }> | undefined;
  readonly tasks?: Iterable<TaskRow> | undefined;
  readonly timeline?: Iterable<TaskTimelineEvent> | undefined;
  readonly lookupKind?: ((handle: string) => 'agent' | 'human' | null) | undefined;
}): TaskProfileContext {
  const knownAgents = new Set<string>();
  const knownHumans = new Set<string>();
  const recordPrefixed = (raw: string | null | undefined, hint?: 'agent' | 'human'): void => {
    if (!raw) return;
    const s = stripAt(raw);
    if (!s || NON_PROFILE_PREFIX_RE.test(s)) return;
    if (/^human:/i.test(s)) {
      const h = normalizeHumanHandle(s);
      if (h && !isGenericHumanHandle(h)) knownHumans.add(h);
    } else if (/^agent:/i.test(s)) {
      const a = stripAgentPrincipal(s).toLowerCase();
      if (a && !isSyntheticTaskPrincipal(a)) knownAgents.add(a);
    } else if (hint === 'human') {
      const h = normalizeHumanHandle(s);
      if (h && !isGenericHumanHandle(h)) knownHumans.add(h);
    } else if (hint === 'agent') {
      const a = stripAgentPrincipal(s).toLowerCase();
      if (a && !isSyntheticTaskPrincipal(a)) knownAgents.add(a);
    }
  };
  for (const a of opts.actors ?? []) {
    if (a.deleted) continue;
    const isH = Boolean(a.tags?.includes('human')) || /^human:/i.test(a.id);
    if (isH) recordPrefixed(a.id, 'human');
    else if (a.tags?.includes('agent') || /^agent:/i.test(a.id)) recordPrefixed(a.id, 'agent');
  }
  const actorHumans = knownHumans.size > 0 ? new Set(knownHumans) : null;
  const recordTaskRef = (raw: string | null | undefined, hint?: 'agent' | 'human'): void => {
    if (!raw) return;
    if (hint === 'agent' && actorHumans?.has(stripAgentPrincipal(raw).toLowerCase())) return;
    recordPrefixed(raw, hint);
  };
  for (const t of opts.tasks ?? []) {
    recordTaskRef(t.owner);
    recordTaskRef(t.assignee);
    recordTaskRef(t.dispatched_worker, 'agent');
    recordTaskRef(t.dispatched_reviewer, 'agent');
    recordTaskRef(t.dispatched_agent, 'agent');
    recordTaskRef(t.dispatched_pm, 'agent');
    for (const r of t.dispatched_workers ?? []) recordTaskRef(r, 'agent');
    for (const r of t.dispatched_reviewers ?? []) recordTaskRef(r, 'agent');
    for (const r of t.reviewers ?? []) recordTaskRef(r);
    recordTaskRef(t.decision?.requested_by);
    for (const h of t.decision_history ?? []) recordTaskRef(h.resolved_by);
    for (const o of t.origins) recordTaskRef(o.author);
    for (const w of [...(t.waiting_on ?? []), ...(t.descendant_waiting ?? [])]) {
      const wk = resolveWaitingEntryKind(w);
      if (wk === 'human' || wk === 'agent') recordTaskRef(w.target, wk);
    }
  }
  for (const ev of opts.timeline ?? []) recordTaskRef(ev.actor);
  return {
    viewerHandle: opts.viewerHandle,
    knownAgents,
    knownHumans,
    lookupKind: opts.lookupKind,
  };
}

/** Replaces fenced (` ``` ` / `~~~`) and inline backtick code spans with spaces, preserving offsets. */
function maskCodeSpans(src: string): string {
  const n = src.length;
  const out: string[] = [];
  let i = 0;
  let bol = true;
  while (i < n) {
    if (bol) {
      let sp = i;
      while (sp < n && sp - i < 3 && src[sp] === ' ') sp += 1;
      const ch = src[sp];
      if (ch === '`' || ch === '~') {
        let fe = sp;
        while (fe < n && src[fe] === ch) fe += 1;
        const flen = fe - sp;
        if (flen >= 3) {
          let le = src.indexOf('\n', fe);
          if (le < 0) le = n;
          if (ch !== '`' || !src.slice(fe, le).includes('`')) {
            let cur = le < n ? le + 1 : n;
            let end = n;
            while (cur < n) {
              let nl = src.indexOf('\n', cur);
              if (nl < 0) nl = n;
              let cs = cur;
              while (cs < nl && cs - cur < 3 && src[cs] === ' ') cs += 1;
              let ce = cs;
              while (ce < nl && src[ce] === ch) ce += 1;
              if (ce - cs >= flen && src.slice(ce, nl).trim() === '') {
                end = nl < n ? nl + 1 : n;
                break;
              }
              cur = nl < n ? nl + 1 : n;
            }
            for (let k = i; k < end; k += 1) out.push(src[k] === '\n' ? '\n' : ' ');
            i = end;
            bol = true;
            continue;
          }
        }
      }
    }
    const c = src[i]!;
    if (c === '`') {
      let te = i;
      while (te < n && src[te] === '`') te += 1;
      const tlen = te - i;
      const closeIdx = findExactBacktickRun(src, te, tlen);
      if (closeIdx >= 0) {
        const closeEnd = closeIdx + tlen;
        for (let k = i; k < closeEnd; k += 1) out.push(src[k] === '\n' ? '\n' : ' ');
        i = closeEnd;
        bol = src[closeEnd - 1] === '\n';
        continue;
      }
      for (let k = i; k < te; k += 1) out.push(src[k]!);
      i = te;
      bol = false;
      continue;
    }
    out.push(c);
    bol = c === '\n';
    i += 1;
  }
  return out.join('');
}

function isInsideUrl(text: string, atStart: number): boolean {
  let i = atStart - 1;
  while (i >= 0 && !/[\s<>"'`]/.test(text[i]!)) i -= 1;
  if (i + 1 >= atStart) return false;
  return URL_PREFIX_RE.test(text.slice(i + 1, atStart));
}

/** Splits plain text into literal and `@mention` spans, skipping emails, URLs, and code spans/blocks. */
export function splitTaskMentionSpans(text: string): readonly TaskMentionSpan[] {
  if (!text.includes('@')) return [{ kind: 'text', text }];
  const scan = text.includes('`') || text.includes('~~~') ? maskCodeSpans(text) : text;
  const re = new RegExp(MENTION_RE_SRC, 'gi');
  const out: TaskMentionSpan[] = [];
  let cursor = 0;
  let m: RegExpExecArray | null;
  while ((m = re.exec(scan)) !== null) {
    const atStart = m.index + (m[1]?.length ?? 0);
    if (isInsideUrl(scan, atStart)) continue;
    const raw = m[2]!;
    const clean = raw.replace(TRAILING_MENTION_PUNCT_RE, '');
    if (!clean || clean.endsWith(':')) continue;
    const trailLen = raw.length - clean.length;
    if (atStart > cursor) out.push({ kind: 'text', text: text.slice(cursor, atStart) });
    out.push({ kind: 'mention', handle: `@${clean}`, target: clean });
    cursor = m.index + m[0].length - trailLen;
  }
  if (cursor < text.length) out.push({ kind: 'text', text: text.slice(cursor) });
  return out;
}
