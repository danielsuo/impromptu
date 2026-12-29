import '@imp/components/drawer';
import '@imp/components/dialog';
import { defineBadge } from '@imp/components/badge';
import type { BadgeTone, ImpBadge } from '@imp/components/badge';
import { dispatchCommand } from '@imp/core/commands';
import { getDefaultImpClient } from '@imp/core/host/client';
import type { ImpClient } from '@imp/core/host/client';
import { mintClientOpId } from '@imp/core/dispatch';
import type { CommandContext, CommandSpec } from '@imp/core/dispatch';
import { IDB_PREFIX, formatIdbName, onCrossTabPurge, parseDomainRevEtag } from '@imp/core/idb';
import type { ParsedDomainRevEtag, Precondition, PurgeTarget } from '@imp/core/idb';
import { parseOptionalSourceView, isValidSourceView } from '@imp/components/omnibox_search';
import { createPrefetchScheduler } from '@imp/core/prefetch';
import type { PrefetchClient, PrefetchContext, PrefetchIntentSource, PrefetchScheduler } from '@imp/core/prefetch';
import { effect, untrack, signal, batch, computed, reconcileKeyed } from '@imp/core/reactive';
import type { ReadonlySignal } from '@imp/core/reactive';
import { collectParkedOpIds, mintUuidV7, putEdge, resolveCommitBadge } from '@imp/core/state';
import type { CommitBadge, CommitBadgeContext, CommitOp, JsonObject, JsonValue, MutateInput, NodeRecord, OutboxActionExecutor, OutboxEntry, PendingStatus, SyncStatus, TransportCommitResult, EdgeRecord, InboundSyncEvent, NodeQuerySpec, QueryResult } from '@imp/core/state';
import type { PluginSyncStatus, Signal, ChromeSummarySnapshot } from '@imp/core/mount';
import { hasOpenOverlay, isEditableElement, isRovingTypeaheadActive } from '@imp/core/focus';
import { escapeApprovalText, formatDuration, isSafeUrl, MISSING_VALUE } from '@imp/core/format';
import type { WidgetContext, WidgetManifest, WidgetRegistry } from '@imp/core/widgets';
import { defineButton } from '@imp/components/button';
import type { ImpButton } from '@imp/components/button';
import {
  buildCanonicalDecisionRespondCommit, defineDecisionCard, isCanonicalDecision,
  isCanonicalDecisionStoreNode, isDuplicateDecisionText, normalizeDecisionText,
  parseCanonicalDecisionRespondPath, renderDecisionPacket,
} from '@imp/components/decision_card';
import type {
  CanonicalDecisionData, DecisionMenuLike, DecisionPacketRow,
} from '@imp/components/decision_card';
import type { ImpDrawer } from '@imp/components/drawer';
import { defineIcon } from '@imp/components/icon';
import type { IconName } from '@imp/components/icon';
import { appendMarkdownInline, defineMarkdown } from '@imp/components/markdown';
import type { ImpMarkdown } from '@imp/components/markdown';
import { shouldSuppressAutoFocus, isImeComposing, recoverFilterFocus, registerPageSearch, requestPageSearch, isSearchTagBody, sanitizeNodeSearchTag } from '@imp/components/omnibox_helpers';
import type { PageSearchItem, PageSearchTag, SearchTagExclude } from '@imp/components/omnibox_helpers';
import { defineSelect } from '@imp/components/select';
import type { ImpSelect, SelectOption } from '@imp/components/select';
import { defineSkeleton } from '@imp/components/skeleton';
import type { ImpSkeleton } from '@imp/components/skeleton';
import { defineStateCard } from '@imp/components/state_card';
import type { ImpStateCard } from '@imp/components/state_card';
import { createWorkingToasts, toast } from '@imp/components/toast';
import type { ImpToast, ToastTone, ToastOptions } from '@imp/components/toast';
import type { KeyEngine } from '@imp/core/key';
import { createVirtualizer } from '@imp/core/virtual';
import type { ScrollAlign, Virtualizer } from '@imp/core/virtual';
import { confirmGate } from '@imp/components/confirm_gate';
import type { ImpDialog } from '@imp/components/dialog';
import { createFilterBoxDisclosure, defineFilterBox } from '@imp/components/filter_box';
import type { FilterBoxDisclosureTarget, FilterBoxQueryDetail, FilterBoxToggleDetail, ImpFilterBox } from '@imp/components/filter_box';
import { defineKbd } from '@imp/components/kbd';
import type { ImpKbd } from '@imp/components/kbd';
import { attachStickySections } from '@imp/components/section';
import type { StickySectionsHandle } from '@imp/components/section';
import type { OmniboxItem, OmniboxProvider } from '@imp/components/omnibox';

// Offline page-cache keys, scoped frame-0 SWR, 8-item detail LRU, single-flight GETs & durable causal
// outbox actions for packages/tasks/ui (`specs/offline.md`). Zero cross-plugin imports, zero DOM side effects.



import type { TasksDirectStoreConfig, TaskStatus, BlockedKind, WorkHoldState, ExternalHold, WorkHoldCounts, TaskResolutionBadgeKind, TaskTab, TaskDefaultTabSetting, TasksPipelineWindow, TasksPipelineStageId, TasksExploreLens, TasksExploreHorizon, PromoteGateStatus, PromoteStateSummary, AttentionReason, StallKind, AutoHandlingKind, WorkstreamKind, TaskStageFilter, TaskSlaThresholds, StallActorState, TaskStallInfo, TaskStallPrimaryAction, TaskStallDiagnosis, TaskAttention, TaskAutoHandling, NeedsYouCounts, StageCounts, TaskReviewView, TaskReviewRecord, TaskDiffStat, TaskChangeView, TaskEdgesView, MergeTrainBatch, MergeTrainSummary, TaskTriageFinding, TaskTriageRelatedTask, TaskTriageLink, TaskTriageContext, TaskTriageItem, TaskInboxItem, TaskApprovalDecision, TaskPendingApproval, WorkstreamOriginThread, CriticalBlockerView, WorkstreamView, TaskThreadMessage, TaskBlockerCategory, TaskBlocker, TaskDecision, TaskDecisionCard, TaskFrontierItem, TaskRollup, TaskOriginImagePreview, TaskOriginContext, TaskOriginEntry, TaskPrereqState, TaskPrereqEntry, TaskUnblockEntry, TaskWaitingEntry, TaskDecisionRecord, TaskRow, TaskTimelineEvent, TaskDetailPayload, TaskProposalMember, TaskProposal, TasksListResponse, TasksDegradedStore, TasksBoardRouteParams, ParsedTaskFilterTokens, TaskFilterInput, TaskFilterState, ScopeFacetPill, TaskProfileTarget, TaskProfileRoute, TaskProfileContext, TaskPrincipalOverlay, ResolvedTaskPrincipals, TaskMentionSpan, TasksListQueryOptions, TasksBoardDataInput, TasksBoardRevision, AttentionBucketMeta, NeedsYouTaskEntry, NeedsYouInboxEntry, NeedsYouEntry, NeedsYouBuckets, ExploreViewProjection, TaskFilterShortcut, TasksVirtualGap, TasksVirtualSectionSpec, TasksVirtualAnchor, TasksVirtualHostOptions, TasksVirtualHost } from './tasks_model.js';
export type * from './tasks_model.js';

const frz = Object.freeze;


// Pure data model, parsers, markdown/principal helpers & filter matching for `packages/tasks/ui`
// (`specs/tasks.md`). Zero DOM, zero raw wait-tag parsing.


export const TASKS_LIST_PATH: string = ['', 'api', 'tasks'].join('/');
export const TASKS_PIPELINE_PATH: string = ['', 'api', 'tasks', 'pipeline'].join('/');
export const TASKS_PIPELINE_CONTROL_PATH: string = ['', 'api', 'tasks', 'pipeline', 'control'].join('/');
export const TASKS_PROPOSAL_RESOLVE_PREFIX: string = ['', 'api', 'tasks', 'proposals'].join('/');
export const TASKS_INBOX_PREFIX: string = ['', 'api', 'inbox'].join('/');
export const TASKS_TOOL_ACCESS_KIND = 'tool_access_request' as const;
export const TASKS_TOOL_ACCESS_SYNC_EVENT = 'imp-tool-access-sync' as const;
export const TASKS_TRIAGE_SYNC_EVENT = 'imp-triage-sync' as const;
export const TASKS_DEFAULT_APPROVAL_TTL_SECS = 1800;
export const TASKS_MAX_NET_APPROVAL_TTL_SECS = 14400;
export const TASKS_SHELL_NET_SCOPE_NOTE =
  'Lifts shell network isolation for matching commands (other sandbox guards stay on).';
export const DEFAULT_TASK_DEFER_MS = 4 * 60 * 60 * 1_000;
export const TASK_NUDGE_COOLDOWN_MS = 5 * 60 * 1_000;
export const DONE_WINDOW_30M_MS = 30 * 60 * 1_000;
export const DONE_WINDOW_24H_MS = 24 * 60 * 60 * 1_000;
export const DONE_WINDOW_WEEK_MS = 7 * 24 * 60 * 60 * 1_000;


export const PIPELINE_WINDOWS: readonly TasksPipelineWindow[] = frz(['6h', '24h', '4d', '7d']);
export const PIPELINE_STAGE_IDS: readonly TasksPipelineStageId[] = frz([
  'queued',
  'in_flight',
  'approved',
  'promoting',
  'landed',
]);

export const ATTENTION_REASONS: readonly AttentionReason[] = frz([
  'decision',
  'review',
  'triage',
  'stalled',
]);


export const DEFAULT_TASK_SLA: TaskSlaThresholds = frz({
  in_progress_ms: 1_800_000,
  in_review_ms: 1_800_000,
  approved_ms: 900_000,
  external_ms: 0,
  peel_threshold: 2,
});





























/** Resolved, UI-ready blocker explanation for a blocked or prerequisite-gated task. */


/** Normalized 3-part decision card projection shared by Needs You and tasks.detail. */


















/** Resolved profile destination for an agent or human principal. */

/** Canonical Workbench navigation patch for an agent or human profile. */

/** Context used to classify bare `@mention` handles into agent vs human profiles. */

/** Optional live Store node/edge overlay supplying dispatched or working principals. */

/** Concrete principals projected for a task (never collapsing fork/scoped/UUID IDs). */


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
  'cancelled',
  'archived',
]);

const VALID_BLOCKED_KINDS: ReadonlySet<BlockedKind> = new Set([
  'dependency',
  'external',
  'parked',
  'owner',
]);

const VALID_ATTENTION_REASONS: ReadonlySet<AttentionReason> = new Set(ATTENTION_REASONS);
const VALID_STAGE_FILTERS: ReadonlySet<TaskStageFilter> = new Set([
  'queued', 'in_progress', 'in_review', 'merge_train', 'done', 'blocked',
]);
export const KNOWN_AREA_SLUGS: ReadonlySet<string> = new Set([
  'acp', 'agents', 'claude', 'codemode', 'codex', 'compaction', 'computer', 'core', 'cron', 'diff',
  'docs', 'eval', 'feedback', 'flywheel', 'fs', 'gemini', 'git', 'github', 'imp', 'knowledge',
  'mcp', 'mobile', 'models', 'net', 'postgres_store', 'services', 'shell', 'skills', 'specs',
  'speech2text', 'store', 'store_http', 'swarm', 'tape', 'tasks', 'telemetry', 'turn', 'ui',
  'verifiers', 'views', 'workbench', 'workspace',
]);
const TOP_LEVEL_SCOPE_AREAS: ReadonlySet<string> = new Set([
  'agents', 'core', 'docs', 'eval', 'imp', 'mobile', 'skills', 'specs', 'ui', 'verifiers',
]);

function isRecord(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null && !Array.isArray(v);
}

function asString(v: unknown): string | null {
  return typeof v === 'string' && v.trim().length > 0 ? v.trim() : null;
}

function asRefString(v: unknown): string | null {
  if (typeof v === 'number' && Number.isFinite(v)) return String(v);
  return asString(v);
}

const EMPTY_FROZEN_LIST: readonly never[] = frz([]);
const EMPTY_STR_LIST: readonly string[] = EMPTY_FROZEN_LIST;

function asStringList(v: unknown): readonly string[] {
  if (!Array.isArray(v) || v.length === 0) return EMPTY_STR_LIST;
  const out: string[] = [];
  for (let i = 0; i < v.length; i += 1) {
    const x: unknown = v[i];
    if (typeof x !== 'string') continue;
    const t = x.trim();
    if (t.length > 0) out.push(t);
  }
  return out.length > 0 ? frz(out) : EMPTY_STR_LIST;
}

function asFiniteNumber(v: unknown, fallback = 0): number {
  return typeof v === 'number' && Number.isFinite(v) ? v : fallback;
}

function asOptNumber(v: unknown): number | null {
  return typeof v === 'number' && Number.isFinite(v) ? v : null;
}

function asNonNegInt(v: unknown, fallback = 0): number {
  return typeof v === 'number' && Number.isFinite(v) && v >= 0 ? Math.floor(v) : fallback;
}

function mapFrozen<T>(raw: unknown, fn: (v: unknown) => T | null, limit?: number): readonly T[] {
  if (!Array.isArray(raw) || raw.length === 0) return EMPTY_FROZEN_LIST;
  const out: T[] = [];
  const n = limit !== undefined ? Math.min(raw.length, limit) : raw.length;
  for (let i = 0; i < n; i += 1) {
    const item = fn(raw[i]);
    if (item !== null) out.push(item);
  }
  return out.length > 0 ? frz(out) : EMPTY_FROZEN_LIST;
}

function pickMap<const K extends string, V>(
  raw: Record<string, unknown>,
  keys: readonly K[],
  fn: (v: unknown, k: K) => V,
): Record<K, V> {
  const out = {} as Record<K, V>;
  for (const k of keys) out[k] = fn(raw[k], k);
  return out;
}

const pickStrMap = <K extends string>(raw: Record<string, unknown>, keys: readonly K[]): Record<K, string | null> =>
  pickMap(raw, keys, asString);

const asPriority = (v: unknown): number => Math.max(0, Math.min(4, Math.floor(asFiniteNumber(v, 2))));

function parseCountsMap(obj: unknown): Readonly<Record<string, number>> {
  const out: Record<string, number> = Object.create(null) as Record<string, number>;
  if (!isRecord(obj)) return out;
  for (const [k, v] of Object.entries(obj)) {
    if (k !== '__proto__' && typeof v === 'number' && Number.isFinite(v)) out[k] = v;
  }
  return frz(out);
}

export function normalizeAttentionReason(raw: unknown): AttentionReason | null {
  if (typeof raw !== 'string') return null;
  const clean = raw.trim().toLowerCase() as AttentionReason;
  return VALID_ATTENTION_REASONS.has(clean) ? clean : null;
}

export function normalizeTaskStatus(raw: unknown): TaskStatus {
  if (typeof raw !== 'string') return 'todo';
  const trimmed = raw.trim().toLowerCase();
  const clean = (trimmed === 'canceled' ? 'cancelled' : trimmed) as TaskStatus;
  return VALID_STATUSES.has(clean) ? clean : 'todo';
}

const HOLD_META: Record<WorkHoldState, readonly [string, BadgeTone]> = {
  waiting_on_dep: ['Waiting on dependency', 'neutral'],
  held_external: ['Held externally', 'neutral'],
  awaiting_decision: ['Awaiting decision', 'warn'],
  failed_parked: ['Failed \u00b7 parked', 'danger'],
};

export function normalizeWorkHoldState(raw: unknown): WorkHoldState | null {
  if (typeof raw !== 'string') return null;
  const c = raw.trim().toLowerCase();
  return Object.hasOwn(HOLD_META, c) ? (c as WorkHoldState) : null;
}

export function parseExternalHold(raw: unknown): ExternalHold | null {
  if (!isRecord(raw)) return null;
  const target = asString(raw['target']), reason = asString(raw['reason']);
  if (!target || !reason) return null;
  const setAt = asOptNumber(raw['set_at_ms']);
  return frz({ target, reason, ...(setAt !== null && setAt > 0 ? { set_at_ms: setAt } : {}) });
}

export const workHoldLabel = (h: WorkHoldState): string => HOLD_META[h][0];
export const workHoldTone = (h: WorkHoldState): BadgeTone => HOLD_META[h][1];
export const resolveWorkHoldState = (
  t: Pick<TaskRow, 'status' | 'block_category' | 'external_hold'>,
  fb?: WorkHoldState | null,
): WorkHoldState | null =>
  isTerminalStatus(t.status) ? null : (t.block_category ?? fb ?? (t.external_hold ? 'held_external' : null));

const isCancelledTok = (s: string): boolean => s === 'cancelled' || s === 'canceled';
const stripEllipsis = (s: string): string => s.replace(/(?:\.{3}|\u2026)+\s*$/, '').trim();
export const sameHoldText = (a: string | null | undefined, b: string | null | undefined): boolean => {
  const x = stripEllipsis(a ?? ''), y = stripEllipsis(b ?? '');
  return Boolean(x && y && (isDuplicateDecisionText(x, y) || isDuplicateDecisionText(y, x)));
};

export function normalizeBlockedKind(raw: unknown): BlockedKind | null {
  if (typeof raw !== 'string') return null;
  const clean = raw.trim().toLowerCase() as BlockedKind;
  return VALID_BLOCKED_KINDS.has(clean) ? clean : null;
}

const RESOLUTION_BADGE_LABELS: Readonly<Record<TaskResolutionBadgeKind, string>> = frz({
  superseded: 'Superseded',
  already_shipped: 'Already shipped',
  duplicate: 'Duplicate',
});

/** Normalizes a canonical terminal-done resolution marker (`superseded`, `already_shipped`, `duplicate`). */
export function normalizeTaskResolutionBadge(raw: unknown): TaskResolutionBadgeKind | null {
  if (typeof raw !== 'string') return null;
  const clean = raw.trim().toLowerCase();
  if (clean === 'superseded' || clean === 'already_shipped' || clean === 'duplicate') return clean;
  return null;
}

/** Returns the human-readable badge label for a canonical terminal-done resolution, or `null`. */
export function taskResolutionLabel(raw: unknown): string | null {
  const kind = normalizeTaskResolutionBadge(raw);
  return kind ? RESOLUTION_BADGE_LABELS[kind] : null;
}

/** Resolves a `status:done` task's displayable resolution badge kind (never shown on non-done rows). */
export function doneTaskResolutionKind(
  task: Pick<TaskRow, 'status' | 'resolution' | 'superseded_by'>,
): TaskResolutionBadgeKind | null {
  if (task.status !== 'done') return null;
  return normalizeTaskResolutionBadge(task.resolution)
    ?? (normalizeTaskRefId(task.superseded_by) ? 'superseded' : null);
}

/** Normalizes an optional `superseded_by` task ID or `node:<id>` handle to a bare ID. */
export function normalizeTaskRefId(raw: unknown): string | null {
  const s = asString(raw);
  if (!s) return null;
  const bare = (s.startsWith('node:') ? s.slice(5) : s).trim();
  return bare.length > 0 ? bare : null;
}

export function isTerminalStatus(status: TaskStatus): boolean {
  return status === 'done' || status === 'cancelled' || status === 'archived';
}

/** Normalizes `[plugins.tasks].default_tab` (`global`, `auto`, `attention`, unknown -> `pipeline`). */
export function normalizeDefaultTabSetting(raw: unknown): TaskDefaultTabSetting {
  if (typeof raw !== 'string') return 'pipeline';
  return raw.trim().toLowerCase() === 'explore' ? 'explore' : 'pipeline';
}

/** Normalizes URL `tab` param: empty stays `''`, `pipeline`/`explore` preserved, legacy/unknown -> `pipeline`. */
export function normalizeTaskTabParam(raw: unknown): TaskTab | '' {
  if (typeof raw !== 'string') return '';
  const clean = raw.trim().toLowerCase();
  if (!clean) return '';
  return clean === 'explore' ? 'explore' : 'pipeline';
}

export function normalizePipelineWindow(raw: unknown): TasksPipelineWindow {
  if (typeof raw !== 'string') return '24h';
  const clean = raw.trim().toLowerCase();
  return clean === '6h' || clean === '24h' || clean === '4d' || clean === '7d' ? clean : '24h';
}

export function normalizePipelineStageParam(raw: unknown): TasksPipelineStageId | '' {
  if (typeof raw !== 'string') return '';
  const clean = raw.trim().toLowerCase();
  if (clean === 'working' || clean === 'in_review' || clean === 'in-flight') return 'in_flight';
  if (clean === 'submitted') return 'promoting';
  return (PIPELINE_STAGE_IDS as readonly string[]).includes(clean)
    ? (clean as TasksPipelineStageId)
    : '';
}

export function isPipelineDrawerFocus(focus: string | null | undefined): boolean {
  if (typeof focus !== 'string') return false;
  const lc = focus.trim().toLowerCase();
  return lc.startsWith('lane:') || lc.startsWith('batch:') || lc.startsWith('kpi:');
}

export function isBatchFocus(focus: string | null | undefined): boolean {
  return typeof focus === 'string' && focus.trim().toLowerCase().startsWith('batch:');
}

export function parseBatchFocusId(focus: string | null | undefined): string {
  if (!isBatchFocus(focus)) return '';
  return focus!.trim().slice('batch:'.length).trim();
}

/**
 * Resolves the initial active tab (`Pipeline` | `Explore`, `specs/tasks.md`):
 * - Explicit `paramTab` wins (preserving `pipeline`, `explore`; legacy `global`/`attention`/unknown -> `pipeline`).
 * - Empty `paramTab` with `lane:*`/`batch:*`/`kpi:*` focus opens `pipeline`; other `focus` opens `explore`.
 * - Otherwise uses `defaultTab` (or `summary.defaultTab`), defaulting to `pipeline`.
 */
export function resolveInitialTasksTab(
  paramTab: string | undefined,
  defaultTab: string | null | undefined,
  summary?: { readonly defaultTab?: TaskDefaultTabSetting | null } | null,
  focus?: string | null,
): TaskTab {
  const normParam = normalizeTaskTabParam(paramTab);
  if (normParam) return normParam;
  if (typeof focus === 'string' && focus.trim().length > 0) {
    return isPipelineDrawerFocus(focus) ? 'pipeline' : 'explore';
  }
  if (defaultTab && defaultTab.trim().length > 0) return normalizeDefaultTabSetting(defaultTab);
  if (summary?.defaultTab) return normalizeDefaultTabSetting(summary.defaultTab);
  return 'pipeline';
}

export function parseTaskFilterTokens(raw: string | null | undefined): ParsedTaskFilterTokens {
  let needsYou = false;
  const reasons = new Set<AttentionReason>();
  let owner = '';
  let role = '';
  let completed = false;
  let batch = '';
  let stage: TaskStageFilter | '' = '';
  for (const part of (raw ?? '').split(',')) {
    const t = part.trim();
    if (!t) continue;
    const lc = t.toLowerCase();
    if (lc === 'needs_you') needsYou = true;
    else if (lc === 'completed') completed = true;
    else if (lc === 'waiting_on_me') {
      reasons.add('decision');
      reasons.add('review');
    } else if (lc.startsWith('reason:')) {
      const r = normalizeAttentionReason(lc.slice(7));
      if (r) reasons.add(r);
    } else if (lc.startsWith('owner:')) {
      owner = lc.slice(6).trim();
    } else if (lc.startsWith('role:')) {
      role = lc.slice(5).trim();
    } else if (lc.startsWith('batch:')) {
      batch = t.slice(6).trim();
    } else if (lc.startsWith('stage:')) {
      const st = lc.slice(6).trim() as TaskStageFilter;
      if (VALID_STAGE_FILTERS.has(st)) stage = st;
    }
  }
  return frz({
    needsYou,
    reasons: frz(ATTENTION_REASONS.filter((r) => reasons.has(r))),
    owner,
    role,
    completed,
    batch,
    stage,
  });
}

export function serializeTaskFilterTokens(tokens: Partial<ParsedTaskFilterTokens>): string {
  const out: string[] = [];
  if (tokens.needsYou) out.push('needs_you');
  const seen = new Set(tokens.reasons ?? []);
  for (const r of ATTENTION_REASONS) {
    if (seen.has(r)) out.push(`reason:${r}`);
  }
  if (tokens.owner?.trim()) out.push(`owner:${tokens.owner.trim().toLowerCase()}`);
  if (tokens.role?.trim()) out.push(`role:${tokens.role.trim().toLowerCase().replace(/^role:/, '')}`);
  if (tokens.batch?.trim()) out.push(`batch:${tokens.batch.trim().replace(/^batch:/i, '')}`);
  if (tokens.stage) out.push(`stage:${tokens.stage}`);
  if (tokens.completed) out.push('completed');
  return out.join(',');
}

export function parseTasksBoardParams(raw: Readonly<Record<string, unknown>>): TasksBoardRouteParams {
  const str = (k: string): string => (typeof raw[k] === 'string' ? raw[k].trim() : '');
  const rawTab = str('tab').toLowerCase();
  const isLegacyHealth = rawTab === 'health';
  const tab = normalizeTaskTabParam(rawTab);
  const rawScope = str('scope');
  const rawStatus = str('status').toLowerCase();
  const needsTabRedirect = rawTab.length > 0 && rawTab !== tab;
  const rawSection = str('section').toLowerCase();
  const section = !isLegacyHealth && (rawSection === 'items' || rawSection === 'trends') ? rawSection : '';
  const rawWin = str('window');
  const rawStage = str('stage');
  const rawStore = str('store').toLowerCase();
  const store = rawStore && rawStore !== 'all' ? rawStore : '';
  const parsedFilter = parseTaskFilterTokens(str('filter'));
  const rawLens = str('lens').toLowerCase();
  const lens: TasksExploreLens | '' = rawLens === 'flow' || rawLens === 'asks' ? rawLens : '';
  const rawHorizon = str('horizon').toLowerCase();
  const horizon: TasksExploreHorizon | '' =
    rawHorizon === '24h' || rawHorizon === '7d' || rawHorizon === 'all'
      ? rawHorizon
      : rawHorizon === 'now'
        ? ''
        : (parsedFilter.completed ? 'all' : '');
  return frz({
    tab,
    focus: isLegacyHealth ? '' : str('focus'),
    scope: rawScope.toLowerCase() === 'all' ? '' : rawScope,
    status: rawStatus === 'all' ? '' : rawStatus,
    filter: serializeTaskFilterTokens(parsedFilter),
    q: typeof raw['q'] === 'string' ? raw['q'] : '',
    task: str('task'),
    ...(store ? { store } : {}),
    ...(rawWin ? { window: normalizePipelineWindow(rawWin) } : {}),
    ...(rawStage ? { stage: normalizePipelineStageParam(rawStage) } : {}),
    ...(section ? { section } : {}),
    ...(lens ? { lens } : {}),
    ...(horizon ? { horizon } : {}),
    ...(needsTabRedirect ? { needsTabRedirect: true } : {}),
  });
}


export function buildTasksListUrl(opts: TasksListQueryOptions = {}): string {
  const params = new URLSearchParams();
  if (opts.view) params.set('view', opts.view);
  if (opts.focus) params.set('focus', opts.focus);
  if (opts.scope) params.set('scope', opts.scope);
  if (opts.area) params.set('area', opts.area);
  if (opts.attentionReason) params.set('attention_reason', opts.attentionReason);
  if (opts.owner) params.set('owner', opts.owner);
  if (opts.role) params.set('role', opts.role);
  if (opts.batchId) params.set('batch_id', opts.batchId);
  if (opts.status) params.set('status', opts.status);
  if (opts.channel) params.set('channel', opts.channel);
  if (opts.tag) params.set('tag', opts.tag);
  if (opts.q && opts.q.trim()) params.set('q', opts.q.trim());
  if (opts.fields) params.set('fields', opts.fields);
  if (opts.horizon) params.set('horizon', opts.horizon);
  if (opts.includeCompleted !== undefined) params.set('include_completed', opts.includeCompleted ? 'true' : 'false');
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
  if (!Array.isArray(raw) || raw.length === 0) return EMPTY_FROZEN_LIST;
  const out: TaskWaitingEntry[] = [];
  for (const item of raw) {
    if (!isRecord(item)) continue;
    const target = asString(item['wait_target']) ?? asString(item['target']) ?? asString(item['id']) ?? '';
    if (!target) continue;
    const rawKind = asString(item['kind'])?.toLowerCase();
    const kind: TaskWaitingEntry['kind'] =
      rawKind === 'human' || rawKind === 'agent' || rawKind === 'role' || rawKind === 'external'
        ? rawKind
        : (inferWaitingKindFromTarget(target) ?? 'human');
    const label = asString(item['label']) ?? undefined;
    const since_ms = typeof item['since_ms'] === 'number' && Number.isFinite(item['since_ms']) ? item['since_ms'] : null;
    out.push(frz({ kind, target, ...(label ? { label } : {}), since_ms }));
  }
  return frz(out);
}

function parseRollup(raw: unknown): TaskRollup | null {
  if (!isRecord(raw)) return null;
  const frontier = mapFrozen<TaskFrontierItem>(raw['frontier'], (f) => {
    if (!isRecord(f)) return null;
    const id = asString(f['id']);
    const title = asString(f['title']) ?? id;
    return id && title ? frz({ id, title, status: normalizeTaskStatus(f['status']), active_form: asString(f['active_form']) }) : null;
  });
  return frz({
    direct_counts: parseCountsMap(raw['direct_counts']),
    leaf_counts: parseCountsMap(raw['leaf_counts']),
    leaf_done: asFiniteNumber(raw['leaf_done'], 0),
    leaf_total: asFiniteNumber(raw['leaf_total'], 0),
    active_leaves: asFiniteNumber(raw['active_leaves'], 0),
    live: Boolean(raw['live']),
    own_decision: Boolean(raw['own_decision']),
    descendant_decisions: asFiniteNumber(raw['descendant_decisions'], 0),
    frontier,
  });
}

/** Document event emitted by `tasks.detail` to share the active task's resolved discussion thread ID with Workbench. */
export const WORKBENCH_TASK_TARGET_EVENT = 'imp-workbench-task-target' as const;

function parseDecision(raw: unknown): TaskDecision | null {
  if (!isRecord(raw)) return null;
  const id = asString(raw['id']) ?? '';
  const whyBlocked = asString(raw['why_blocked']);
  const question = asString(raw['question']) ?? whyBlocked ?? '';
  if (!id && !question && !whyBlocked) return null;
  const recommendation = asString(raw['recommendation']);
  const decider = asString(raw['decider']);
  const messageId = asString(raw['message_id']);
  return frz({
    id,
    kind: asString(raw['kind']) ?? 'question',
    question,
    ...(whyBlocked ? { why_blocked: whyBlocked } : {}),
    options: asStringList(raw['options']),
    ...(recommendation ? { recommendation } : {}),
    ...(decider ? { decider } : {}),
    requested_by: asString(raw['requested_by']) ?? '',
    requested_at_ms: asFiniteNumber(raw['requested_at_ms'], 0),
    ...(raw['resume_status'] ? { resume_status: normalizeTaskStatus(raw['resume_status']) } : {}),
    ...(messageId ? { message_id: messageId } : {}),
    inbox_id: asString(raw['inbox_id']),
  });
}

function normDecisionToken(s: string): string {
  return s.trim().replace(/\s+/g, ' ').toLowerCase();
}

/** Returns the index of the option unambiguously matching `recommendation`, or `-1`. */
export function matchRecommendedOptionIndex(
  options: readonly string[],
  recommendation: string | null | undefined,
): number {
  const rec = recommendation ? normDecisionToken(recommendation) : '';
  if (!rec || options.length === 0) return -1;
  let exactIdx = -1;
  let bestPrefixIdx = -1;
  let bestPrefixLen = 0;
  let prefixTie = false;
  for (let i = 0; i < options.length; i += 1) {
    const opt = normDecisionToken(options[i] ?? '');
    if (!opt) continue;
    if (opt === rec) {
      if (exactIdx >= 0) return -1;
      exactIdx = i;
      continue;
    }
    if (rec.startsWith(opt)) {
      const rest = rec.slice(opt.length);
      if (/^(?:[:.,;!]|\s+(?:[\u2014\u2013\-:(]|because\b))/.test(rest)) {
        if (opt.length > bestPrefixLen) {
          bestPrefixIdx = i;
          bestPrefixLen = opt.length;
          prefixTie = false;
        } else if (opt.length === bestPrefixLen) {
          prefixTie = true;
        }
      }
    }
  }
  if (exactIdx >= 0) return exactIdx;
  return prefixTie ? -1 : bestPrefixIdx;
}

/** Projects a normalized 3-part decision card (`why_blocked`, `options[]`, `recommendation`). */
export function resolveTaskDecisionCard(input: {
  readonly question?: string | null | undefined;
  readonly why_blocked?: string | null | undefined;
  readonly options?: readonly string[] | undefined;
  readonly recommendation?: string | null | undefined;
  readonly decider?: string | null | undefined;
  readonly fallbackAsk?: string | null | undefined;
  readonly fallbackWhyBlocked?: string | null | undefined;
}): TaskDecisionCard {
  const rawQ = input.question?.trim() || '';
  const rawRec = input.recommendation?.trim() || null;
  const rawWhy = input.why_blocked?.trim()
    || (rawRec ? (input.fallbackWhyBlocked?.trim() || '') : '')
    || null;
  const options = frz((input.options ?? []).map((o) => o.trim()).filter((o) => o.length > 0));
  const question = rawQ || rawWhy || input.fallbackAsk?.trim() || 'Reply to unblock this task.';
  const whyBlocked = rawWhy;
  const decider = input.decider?.trim() || null;
  const structured = Boolean(whyBlocked || rawRec);
  return frz({
    question,
    whyBlocked,
    options,
    recommendation: rawRec,
    recommendedIndex: matchRecommendedOptionIndex(options, rawRec),
    decider,
    structured,
  });
}

/** Resolves a task's human-facing discussion thread ID, excluding a mirrored `activity_thread_id`. */
export function resolveTaskDiscussionThreadId(task: {
  readonly discussion_thread_id?: string | null;
  readonly activity_thread_id?: string | null;
  readonly thread_id?: string | null;
  readonly origin_thread_id?: string | null;
}): string | null {
  const disc = task.discussion_thread_id?.trim() || '';
  if (disc) return disc;
  const act = task.activity_thread_id?.trim() || '';
  const tid = task.thread_id?.trim() || '';
  if (tid && tid !== act) return tid;
  const orig = task.origin_thread_id?.trim() || '';
  return orig || null;
}

/** Splits `derived_from` origins into the pinned primary origin and secondary "Also linked from" entries. */
export function partitionTaskOrigins(
  origins: readonly TaskOriginEntry[],
  originMessageId?: string | null,
): { readonly primary: TaskOriginEntry | null; readonly alsoLinked: readonly TaskOriginEntry[] } {
  if (origins.length === 0) return { primary: null, alsoLinked: [] };
  const want = originMessageId?.trim().replace(/^node:/, '') ?? '';
  const idx = want ? origins.findIndex((o) => o.id === want || o.handle === `node:${want}`) : 0;
  const primaryIdx = idx >= 0 ? idx : 0;
  const primary = origins[primaryIdx] ?? null;
  const alsoLinked = origins.filter((_, i) => i !== primaryIdx);
  return { primary, alsoLinked };
}

/**
 * Scopes inline discussion messages for `taskId`.
 * In `1:N` shared threads, keeps only `body.node_id === taskId` plus origin messages (or the thread
 * root when no origin ID is known). In `0:1` / `1:1` threads, keeps unscoped Chat replies too while
 * still filtering out messages explicitly tagged with another task's `node_id`.
 */
export function scopeTaskThreadMessages(
  messages: readonly TaskThreadMessage[],
  opts: {
    readonly taskId: string;
    readonly threadId?: string | null | undefined;
    readonly originMessageId?: string | null | undefined;
    readonly originIds?: readonly string[] | undefined;
    readonly sharedThread?: boolean | undefined;
  },
): readonly TaskThreadMessage[] {
  const origins = new Set<string>();
  const primary = opts.originMessageId?.trim().replace(/^node:/, '');
  if (primary) origins.add(primary);
  for (const raw of opts.originIds ?? []) {
    const clean = raw.trim().replace(/^node:/, '');
    if (clean) origins.add(clean);
  }
  const tid = opts.threadId?.trim() || '';
  const shared = opts.sharedThread === true;
  return messages.filter((m) => {
    const nid = m.node_id?.trim() || '';
    if (nid === opts.taskId) return true;
    if (origins.has(m.id)) return true;
    if (shared) return origins.size === 0 && tid.length > 0 && m.id === tid;
    if (tid.length > 0 && m.id === tid) return true;
    return nid.length === 0;
  });
}

function parseOriginImagePreview(raw: unknown): TaskOriginImagePreview | null {
  if (!isRecord(raw)) return null;
  const url = asString(raw['url']);
  const mime_type = asString(raw['mime_type']);
  if (!url || !mime_type) return null;
  const filename = asString(raw['filename']);
  return frz({ url, mime_type, ...(filename ? { filename } : {}) });
}

function parseOriginContext(raw: unknown): TaskOriginContext | null {
  if (!isRecord(raw)) return null;
  const view = asString(raw['view']);
  const url = asString(raw['url']);
  if (!view && !url) return null;
  return frz({ ...(view ? { view } : {}), ...(url ? { url } : {}) });
}

function parseOrigins(raw: unknown): readonly TaskOriginEntry[] {
  return mapFrozen<TaskOriginEntry>(raw, (o) => {
    if (!isRecord(o)) return null;
    const oid = asString(o['id']) ?? asString(o['handle']) ?? '';
    if (!oid) return null;
    const createdAt = asOptNumber(o['created_at_ms']);
    const ctxView = asString(o['context_view']);
    const ctxUrl = asString(o['context_url']);
    const img = parseOriginImagePreview(o['image_preview']);
    return frz({
      handle: asString(o['handle']) ?? oid, id: oid, exists: Boolean(o['exists']), deleted: Boolean(o['deleted']),
      ...pickStrMap(o, ['title', 'text', 'author', 'channel', 'thread_id', 'stub']),
      ...(createdAt !== null ? { created_at_ms: createdAt } : {}),
      ...(typeof o['is_feedback'] === 'boolean' ? { is_feedback: o['is_feedback'] } : {}),
      ...(ctxView ? { context_view: ctxView } : {}),
      ...(ctxUrl ? { context_url: ctxUrl } : {}),
      ...(img ? { image_preview: img } : {}),
    });
  });
}

function parsePrereqState(raw: unknown): TaskPrereqState | null {
  const s = asString(raw)?.toLowerCase();
  return s === 'done' || s === 'submitted' || s === 'unresolved' || s === 'missing' ? s : null;
}

function parsePrereqEntries(raw: unknown): readonly TaskPrereqEntry[] {
  return mapFrozen<TaskPrereqEntry>(raw, (p) => {
    if (!isRecord(p)) return null;
    const id = asString(p['id']);
    if (!id) return null;
    const status = p['status'] != null ? normalizeTaskStatus(p['status']) : null;
    const state = parsePrereqState(p['state']);
    const resolved = typeof p['resolved'] === 'boolean' ? p['resolved'] : (state ?? status) === 'done';
    const resolution = asString(p['resolution']);
    const superseded_by = normalizeTaskRefId(p['superseded_by']);
    return frz({
      id, exists: p['exists'] !== false, deleted: Boolean(p['deleted']),
      title: asString(p['title']), status, resolved, stub: asString(p['stub']),
      ...(state ? { state } : {}),
      ...(resolution ? { resolution } : {}),
      ...(superseded_by ? { superseded_by } : {}),
    });
  });
}

function parseUnblockEntries(raw: unknown): readonly TaskUnblockEntry[] {
  return mapFrozen<TaskUnblockEntry>(raw, (u) => {
    if (!isRecord(u)) return null;
    const id = asString(u['id']);
    if (!id) return null;
    const status = u['status'] != null ? normalizeTaskStatus(u['status']) : null;
    const resolution = asString(u['resolution']);
    const superseded_by = normalizeTaskRefId(u['superseded_by']);
    return frz({
      id,
      exists: u['exists'] !== false,
      deleted: Boolean(u['deleted']),
      title: asString(u['title']),
      status,
      ...(resolution ? { resolution } : {}),
      ...(superseded_by ? { superseded_by } : {}),
    });
  });
}

function parsePromoteStateSummary(raw: unknown): PromoteStateSummary | null {
  if (!isRecord(raw)) return null;
  const stRaw = asString(raw['status'])?.toLowerCase();
  const status: PromoteGateStatus =
    stRaw === 'paused' || stRaw === 'blocked' || stRaw === 'failed' || stRaw === 'active'
      ? stRaw
      : 'active';
  const active = typeof raw['active'] === 'boolean' ? raw['active'] : status === 'active';
  const pause_reason = asString(raw['pause_reason']);
  const blocked_culprit_rev = asOptNumber(raw['blocked_culprit_rev']);
  const last_promoted_rev = asOptNumber(raw['last_promoted_rev']);
  const consecutive_failures = asOptNumber(raw['consecutive_failures']);
  const failed_revs_count = asOptNumber(raw['failed_revs_count']);
  const failed_revs = mapFrozen<number>(raw['failed_revs'], (v) =>
    typeof v === 'number' && Number.isFinite(v) && v > 0 ? Math.floor(v) : null,
  );
  const error_summary = asString(raw['error_summary']);
  const updated_at_ms = asOptNumber(raw['updated_at_ms']);
  return frz({
    status,
    active,
    ...(raw['paused'] === true ? { paused: true } : {}),
    ...(pause_reason ? { pause_reason } : {}),
    ...(blocked_culprit_rev !== null && blocked_culprit_rev > 0 ? { blocked_culprit_rev: Math.floor(blocked_culprit_rev) } : {}),
    ...(last_promoted_rev !== null && last_promoted_rev > 0 ? { last_promoted_rev: Math.floor(last_promoted_rev) } : {}),
    ...(consecutive_failures !== null && consecutive_failures > 0 ? { consecutive_failures: Math.floor(consecutive_failures) } : {}),
    ...(failed_revs_count !== null && failed_revs_count > 0 ? { failed_revs_count: Math.floor(failed_revs_count) } : {}),
    ...(failed_revs.length > 0 ? { failed_revs } : {}),
    ...(error_summary ? { error_summary } : {}),
    ...(updated_at_ms !== null && updated_at_ms > 0 ? { updated_at_ms: Math.floor(updated_at_ms) } : {}),
  });
}

function parseStallInfo(raw: unknown): TaskStallInfo | null {
  if (!isRecord(raw)) return null;
  const out: Record<string, unknown> = {};
  for (const k of ['stage', 'label', 'cause', 'actor', 'actor_tool'] as const) {
    const v = asString(raw[k]);
    if (v) out[k] = v;
  }
  for (const k of ['count', 'limit', 'sla_ms', 'actor_last_seen_ms'] as const) {
    const v = asOptNumber(raw[k]);
    if (v !== null && v > 0) out[k] = k === 'actor_last_seen_ms' ? v : Math.floor(v);
  }
  if (raw['circuit_open'] === true) out['circuit_open'] = true;
  const conflicts = asStringList(raw['conflict_files']);
  if (conflicts.length > 0) out['conflict_files'] = conflicts;
  const st = asString(raw['actor_state']);
  if (st === 'working' || st === 'idle' || st === 'stale' || st === 'offline') out['actor_state'] = st;
  return frz(out as TaskStallInfo);
}

const AUTO_HANDLING_META: Readonly<Record<AutoHandlingKind, readonly [string, string, string]>> = {
  long_running: ['Long-running', '', 'work stops'],
  auto_retrying: ['Auto-retrying', 'automation is retrying this task', 'retries stop'],
  auto_rebasing: ['Auto-rebasing', 'automation is rebasing this change', 'recovery stops'],
  auto_landing: ['Auto-landing', 'the landing train is handling this change', 'the lane pauses or blocks'],
};

function parseStallMeta(raw: Record<string, unknown>) {
  const sk = asString(raw['stall_kind']);
  const stall_kind: StallKind | null =
    sk === 'retry_capped' || sk === 'conflict_peeled' || sk === 'idle_past_sla' ? sk : null;
  const stall = parseStallInfo(raw['stall']);
  return {
    unblocks_count: asNonNegInt(raw['unblocks_count'], 0),
    since_ms: asFiniteNumber(raw['since_ms'], 0),
    ...(stall_kind ? { stall_kind } : {}),
    ...(stall ? { stall } : {}),
    inline_actions: asStringList(raw['inline_actions']),
  };
}

function parseAttention(raw: unknown): TaskAttention | null {
  if (!isRecord(raw)) return null;
  const reason = normalizeAttentionReason(raw['reason']);
  return reason ? frz({ reason, ask: asString(raw['ask']) ?? '', ...parseStallMeta(raw) }) : null;
}

function parseAutoHandling(raw: unknown): TaskAutoHandling | null {
  if (!isRecord(raw)) return null;
  const kind = asString(raw['kind']);
  if (!kind || !Object.hasOwn(AUTO_HANDLING_META, kind)) return null;
  const k = kind as AutoHandlingKind;
  return frz({
    kind: k,
    label: asString(raw['label']) ?? AUTO_HANDLING_META[k][0],
    summary: asString(raw['summary']) ?? '',
    ...parseStallMeta(raw),
  });
}

function parseReviewView(raw: unknown): TaskReviewView | null {
  if (!isRecord(raw)) return null;
  return frz({
    reviewers: asStringList(raw['reviewers']),
    round: Math.max(1, asNonNegInt(raw['round'], 1)),
    approvals: asNonNegInt(raw['approvals'], 0),
    required_approvals: Math.max(1, asNonNegInt(raw['required_approvals'], 1)),
  });
}

function parseChangeView(raw: unknown): TaskChangeView | null {
  if (!isRecord(raw)) return null;
  const dsRaw = isRecord(raw['diff_stat']) ? raw['diff_stat'] : null;
  const diff_stat: TaskDiffStat | null = dsRaw
    ? frz({
        additions: asNonNegInt(dsRaw['additions'], 0),
        deletions: asNonNegInt(dsRaw['deletions'], 0),
        files: asOptNumber(dsRaw['files']),
      })
    : null;
  return frz({
    ...pickMap(raw, ['pending_change', 'submitted_change', 'promoted_rev', 'batch_id'], asRefString),
    ...pickStrMap(raw, ['state', 'batch_phase', 'batch_tier', 'review_url']),
    peel_count: asOptNumber(raw['peel_count']),
    conflict_files: asStringList(raw['conflict_files']),
    diff_stat,
  });
}

function parseEdgesView(raw: unknown): TaskEdgesView | null {
  if (!isRecord(raw)) return null;
  return frz({
    parent_id: asString(raw['parent_id']),
    ...pickMap(raw, ['child_ids', 'depends_on', 'unblocks', 'derived_from', 'relates_to', 'assigned_to', 'review_by', 'working_on'], asStringList),
  });
}

export function parseNeedsYouCounts(raw: unknown): NeedsYouCounts | null {
  if (!isRecord(raw)) return null;
  const decision = asNonNegInt(raw['decision'], 0);
  const review = asNonNegInt(raw['review'], 0);
  const triage = asNonNegInt(raw['triage'], 0);
  const stalled = asNonNegInt(raw['stalled'], 0);
  return frz({
    total: asNonNegInt(raw['total'], decision + review + triage + stalled),
    decision,
    review,
    triage,
    stalled,
  });
}

export function parseStageCounts(raw: unknown): StageCounts | null {
  if (!isRecord(raw)) return null;
  return frz(pickMap(raw, ['blocked', 'in_progress', 'in_review', 'approved', 'submitted', 'todo', 'needs_decision', 'done', 'cancelled'], (v) => asNonNegInt(v, 0)));
}

export function parseWorkHoldCounts(raw: unknown): WorkHoldCounts | null {
  if (!isRecord(raw)) return null;
  return frz(pickMap(raw, ['waiting_on_dep', 'held_external', 'awaiting_decision', 'failed_parked'], (v) => asNonNegInt(v, 0)));
}

export function parseMergeTrainSummary(raw: unknown): MergeTrainSummary | null {
  if (!isRecord(raw)) return null;
  const batches = mapFrozen<MergeTrainBatch>(raw['batches'], (b) => {
    if (!isRecord(b)) return null;
    const batch_id = asRefString(b['batch_id']);
    if (!batch_id) return null;
    const task_ids = asStringList(b['task_ids']);
    return frz({
      batch_id,
      phase: asString(b['phase']) ?? 'assembling/verifying',
      tier: asString(b['tier']),
      task_ids,
      count: asNonNegInt(b['count'], task_ids.length),
      base_rev: asRefString(b['base_rev']),
      target_rev: asRefString(b['target_rev']),
      started_at_ms: asFiniteNumber(b['started_at_ms'], 0),
    });
  });
  const unbatched_count = asNonNegInt(raw['unbatched_count'], 0);
  const batchedSum = batches.reduce((acc, b) => acc + b.count, 0);
  return frz({
    in_train_count: asNonNegInt(raw['in_train_count'], batchedSum + unbatched_count),
    unbatched_count,
    batches,
  });
}

const TRIAGE_VIEW_ID_RE = /^[a-z][a-z0-9_-]{0,31}$/;
const TRIAGE_RESERVED_PARAMS = new Set(['view', 'replace', '__proto__', 'constructor', 'prototype']);

/** Validates an external triage source URL strictly as credential-free `https://`. */
export function isSafeTriageHttpsUrl(raw: string | null | undefined): raw is string {
  if (typeof raw !== 'string') return false;
  const s = raw.trim();
  if (!s.startsWith('https://') || s.length > 2048 || !isSafeUrl(s)) return false;
  if (/[\s\u0000-\u001f\u007f]/.test(s)) return false;
  const host = s.slice('https://'.length).split(/[/?#]/, 1)[0] ?? '';
  return host.length > 0 && !host.includes('@');
}

function parseTriageContext(raw: unknown, trusted: boolean): TaskTriageContext | null {
  if (!isRecord(raw)) return null;
  const findings = mapFrozen<TaskTriageFinding>(raw['findings'], (f) => {
    if (!isRecord(f)) return null;
    const summary = asString(f['summary']);
    return summary ? frz({ summary, location: asString(f['location']), detail: asString(f['detail']) }) : null;
  }, 12);
  const related_tasks = trusted ? mapFrozen<TaskTriageRelatedTask>(raw['related_tasks'], (rt) => {
    if (!isRecord(rt)) return null;
    const id = asString(rt['id']);
    if (!id) return null;
    const rs = asString(rt['status'])?.toLowerCase() as TaskStatus | undefined;
    return frz({ id, exists: Boolean(rt['exists']), title: asString(rt['title']), status: rs && VALID_STATUSES.has(rs) ? rs : null });
  }, 16) : EMPTY_FROZEN_LIST;
  const related_links = mapFrozen<TaskTriageLink>(raw['related_links'], (lk) => {
    if (!isRecord(lk)) return null;
    const label = asString(lk['label']), view = asString(lk['view']);
    if (!label || !view || !TRIAGE_VIEW_ID_RE.test(view)) return null;
    const params: Record<string, string> = Object.create(null) as Record<string, string>;
    if (isRecord(lk['params'])) {
      for (const [k, v] of Object.entries(lk['params'])) {
        if (TRIAGE_VIEW_ID_RE.test(k) && !TRIAGE_RESERVED_PARAMS.has(k) && typeof v === 'string' && v.length <= 256 && !/[\u0000-\u001f\u007f]/.test(v)) params[k] = v;
      }
    }
    return frz({ label, view, params: frz(params), plugin: asString(lk['plugin']) });
  }, 4);
  const cnt = asOptNumber(raw['finding_count']), occ = asOptNumber(raw['occurrence']), seen = asOptNumber(raw['last_seen_at']);
  return frz({
    ...pickStrMap(raw, [
      'kind_label', 'source_label', 'source_description', 'rule_id', 'rule_label', 'severity',
      'headline', 'summary', 'why_it_matters', 'recommendation', 'downsides', 'caveat', 'scope_label',
      'detail', 're_triage_reason', 'accept_hint', 'reject_hint',
    ]),
    automated: trusted && raw['automated'] === true,
    blocks_landing: typeof raw['blocks_landing'] === 'boolean' ? raw['blocks_landing'] : null,
    finding_count: cnt !== null && cnt >= 0 ? Math.floor(cnt) : null,
    occurrence: occ !== null && occ >= 1 ? Math.floor(occ) : null,
    findings,
    file_scopes: frz(asStringList(raw['file_scopes']).slice(0, 12)),
    related_tasks,
    related_links,
    last_seen_at: seen !== null && seen > 0 ? seen : null,
  });
}

function parseTriageItem(raw: unknown): TaskTriageItem | null {
  if (!isRecord(raw)) return null;
  const id = asString(raw['id']);
  if (!id) return null;
  const title = asString(raw['title']) ?? id;
  const trusted = Boolean(raw['trusted']);
  const rawUrl = asString(raw['url']);
  const context = parseTriageContext(raw['context'], trusted);
  return frz({
    id,
    title,
    ask: asString(raw['ask']) ?? title,
    source: asString(raw['source']) ?? 'external',
    kind: asString(raw['kind']) ?? 'issue',
    author: asString(raw['author']),
    trusted,
    priority: asPriority(raw['priority']),
    areas: asStringList(raw['areas']),
    url: isSafeTriageHttpsUrl(rawUrl) ? rawUrl.trim() : null,
    action_path: asString(raw['action_path']),
    expected_revision: asString(raw['expected_revision']),
    updated_at: asFiniteNumber(raw['updated_at'], 0),
    ...(context ? { context } : {}),
  });
}

function parseInboxItem(raw: unknown): TaskInboxItem | null {
  if (!isRecord(raw)) return null;
  const id = asString(raw['id']);
  if (!id) return null;
  const reason = raw['reason'] === 'review' ? 'review' : 'decision';
  const ask = asString(raw['ask']) ?? asString(raw['title']) ?? 'Pending request';
  const confirmPrompt = asString(raw['confirm_prompt']);
  const whyBlocked = asString(raw['why_blocked']);
  const recommendation = asString(raw['recommendation']);
  return frz({
    id,
    reason,
    kind: asString(raw['kind']) ?? 'input_request',
    title: asString(raw['title']) ?? ask,
    ask,
    ...(confirmPrompt ? { confirm_prompt: confirmPrompt } : {}),
    ...(whyBlocked ? { why_blocked: whyBlocked } : {}),
    options: asStringList(raw['options']),
    ...(recommendation ? { recommendation } : {}),
    requester: asString(raw['requester']) ?? '',
    since_ms: asFiniteNumber(raw['since_ms'], 0),
    one_way: Boolean(raw['one_way']),
  });
}

export function isNetTaskApproval(ap: Pick<TaskPendingApproval, 'action' | 'scope' | 'domain'>): boolean {
  if (ap.action?.toLowerCase() === 'net') return true;
  if (ap.scope && ap.scope.toLowerCase().startsWith('net:')) return true;
  return Boolean(ap.domain);
}

export function formatTaskApprovalTtl(ttlSecs: number | null | undefined, isNet: boolean): string {
  const raw = typeof ttlSecs === 'number' && Number.isFinite(ttlSecs)
    ? Math.floor(ttlSecs)
    : TASKS_DEFAULT_APPROVAL_TTL_SECS;
  const clamped = isNet ? Math.min(TASKS_MAX_NET_APPROVAL_TTL_SECS, Math.max(1, raw)) : Math.max(1, raw);
  return formatDuration(clamped * 1000, { maxDecimals: 0 });
}

export function taskApprovalSubject(ap: TaskPendingApproval): string {
  if (isNetTaskApproval(ap)) {
    const scopeNet = ap.scope && ap.scope.toLowerCase().startsWith('net:') ? ap.scope.slice(4).trim() : '';
    return ap.domain ?? ap.target ?? (scopeNet || ap.tool || 'network');
  }
  return ap.target ?? ap.scope ?? ap.tool ?? 'tool';
}

export function isApprovalOnlyAttention(att: TaskAttention | null | undefined): boolean {
  if (!att || att.reason !== 'decision') return false;
  const acts = att.inline_actions;
  return acts.length === 3 && acts.includes('allow_once') && acts.includes('allow_session') && acts.includes('deny');
}

export function parseTaskPendingApproval(raw: unknown): TaskPendingApproval | null {
  if (!isRecord(raw)) return null;
  const id = asString(raw['id']) ?? asString(raw['inbox_node_id']) ?? asString(raw['node_id']);
  if (!id) return null;
  const kind = (asString(raw['inbox_kind']) ?? asString(raw['kind']) ?? TASKS_TOOL_ACCESS_KIND).toLowerCase();
  if (kind !== TASKS_TOOL_ACCESS_KIND) return null;
  const status = (asString(raw['status']) ?? 'pending').toLowerCase();
  const scope = asString(raw['scope']);
  const scopeNet = scope && scope.toLowerCase().startsWith('net:') ? scope.slice(4).trim() : '';
  const action = asString(raw['action'])?.toLowerCase() ?? (scopeNet ? 'net' : null);
  const target = asString(raw['target']);
  const domain = asString(raw['domain']) ?? (action === 'net' ? (scopeNet || target) : null);
  const rawTtl = asOptNumber(raw['ttl_secs']);
  const ttl_secs = rawTtl !== null && rawTtl >= 0 ? Math.trunc(rawTtl) : null;
  return frz({
    id,
    node_version: Math.max(0, Math.trunc(asFiniteNumber(raw['node_version'], 0))),
    status,
    agent: asString(raw['agent']) ?? asString(raw['principal']) ?? asString(raw['requester']) ?? 'agent',
    tool: asString(raw['tool']),
    scope,
    action,
    target,
    domain,
    command: asString(raw['command']),
    reason: asString(raw['reason']) ?? asString(raw['prompt']) ?? asString(raw['ask']) ?? '',
    ttl_secs,
    task_id: asString(raw['task_id']),
    task_title: asString(raw['task_title']),
    updated_ms: asFiniteNumber(raw['updated_ms'] ?? raw['since_ms'], 0),
  });
}

function parseWorkstream(raw: unknown): WorkstreamView | null {
  if (!isRecord(raw)) return null;
  const id = asString(raw['id']);
  if (!id) return null;
  const rk = asString(raw['kind']);
  const kind: WorkstreamKind =
    rk === 'container' || rk === 'thread' || rk === 'chain' || rk === 'standalone' ? rk : 'standalone';
  const cbRaw = isRecord(raw['critical_blocker']) ? raw['critical_blocker'] : null;
  const cbId = cbRaw ? asString(cbRaw['task_id']) : null;
  const critical_blocker: CriticalBlockerView | null = cbRaw && cbId
    ? frz({
        task_id: cbId,
        title: asString(cbRaw['title']) ?? cbId,
        status: cbRaw['status'] != null ? normalizeTaskStatus(cbRaw['status']) : null,
        attention_reason: normalizeAttentionReason(cbRaw['attention_reason']),
        unblocks_count: asNonNegInt(cbRaw['unblocks_count'], 0),
        chain_len: asNonNegInt(cbRaw['chain_len'], 1),
        external: Boolean(cbRaw['external']),
        missing: Boolean(cbRaw['missing']),
      })
    : null;
  const otRaw = isRecord(raw['origin_thread']) ? raw['origin_thread'] : null;
  const otId = otRaw ? asString(otRaw['id']) : null;
  const origin_thread: WorkstreamOriginThread | null = otRaw && otId
    ? frz({ id: otId, channel: asString(otRaw['channel']), title: asString(otRaw['title']) })
    : null;
  return frz({
    id,
    kind,
    title: asString(raw['title']) ?? id,
    done_count: asNonNegInt(raw['done_count'], 0),
    total_count: asNonNegInt(raw['total_count'], 0),
    leaf_counts: parseCountsMap(raw['leaf_counts']),
    active_agents: asStringList(raw['active_agents']),
    critical_blocker,
    areas: asStringList(raw['areas']),
    origin_thread,
    completed: Boolean(raw['completed']),
    task_ids: asStringList(raw['task_ids']),
    updated_at: asFiniteNumber(raw['updated_at'], 0),
    priority: asPriority(raw['priority']),
  });
}

export function parseTaskRow(raw: unknown, opts?: { readonly summaryOnly?: boolean }): TaskRow | null {
  if (!isRecord(raw)) return null;
  const id = asString(raw['id']);
  if (!id) return null;
  const summaryOnly = opts?.summaryOnly === true;
  const origins = parseOrigins(raw['origins']);
  const prerequisites = parsePrereqEntries(raw['prerequisites']);
  const decision_history = mapFrozen<TaskDecisionRecord>(raw['decision_history'], (h) => {
    if (!isRecord(h)) return null;
    const hid = asString(h['id']) ?? '', question = asString(h['question']) ?? '', answer = asString(h['answer']) ?? '';
    if (!hid && !question && !answer) return null;
    const hWhy = asString(h['why_blocked']), hRec = asString(h['recommendation']), hDec = asString(h['decider']);
    return frz({
      id: hid, kind: asString(h['kind']) ?? 'question', question: question || hWhy || '',
      ...(hWhy ? { why_blocked: hWhy } : {}), ...(hRec ? { recommendation: hRec } : {}), ...(hDec ? { decider: hDec } : {}),
      answer, resolved_by: asString(h['resolved_by']) ?? '', resolved_at_ms: asFiniteNumber(h['resolved_at_ms'], 0),
    });
  });
  const rawBody = isRecord(raw['body']) ? raw['body'] : null;
  const pickStr = (k: string): string | null => asString(raw[k]) ?? (rawBody ? asString(rawBody[k]) : null);
  const opt: Record<string, unknown> = {};
  for (const k of [
    'assignee', 'dispatched_worker', 'dispatched_reviewer', 'dispatched_agent', 'dispatched_pm',
    'parked_stage', 'last_promote_error', 'last_canary_error', 'last_submit_error', 'last_dispatch_error',
  ] as const) {
    const v = pickStr(k);
    if (v) opt[k] = v;
  }
  for (const k of ['dispatched_workers', 'dispatched_reviewers', 'reviewers'] as const) {
    const top = asStringList(raw[k]);
    const v = top.length > 0 ? top : (rawBody ? asStringList(rawBody[k]) : EMPTY_STR_LIST);
    if (v.length > 0) opt[k] = v;
  }
  if (raw['circuit_open'] === true || rawBody?.['circuit_open'] === true) opt['circuit_open'] = true;
  const blocker = parseTaskBlocker(raw['blocker']);
  if (blocker) opt['blocker'] = blocker;
  const originContext = parseOriginContext(raw['origin_context'] ?? rawBody?.['origin_context']);
  const includeDesc = !summaryOnly || Object.hasOwn(raw, 'description');
  const includeAcc = !summaryOnly || Object.hasOwn(raw, 'acceptance');
  const includeSteps = !summaryOnly || Object.hasOwn(raw, 'steps');
  const lists = pickMap(raw, ['file_scopes', 'tags', 'children_ids', 'depends_on', 'derived_from'], asStringList);
  const rawSt = raw['status'], rawRes = (asString(raw['resolution']) ?? '').toLowerCase();
  const status = typeof rawSt === 'string' && rawSt.trim()
    ? normalizeTaskStatus(rawSt)
    : (lists.tags.some((g) => { const l = g.toLowerCase(); return isCancelledTok(l) || isCancelledTok(l.replace(/^status:/, '')); }) || isCancelledTok(rawRes) ? 'cancelled' : 'todo');
  const blockCat = normalizeWorkHoldState(raw['block_category']);
  const extHold = parseExternalHold(raw['external_hold'] ?? rawBody?.['external_hold']);
  const humanSum = asString(raw['human_summary']);
  const agentSpec = !summaryOnly || Object.hasOwn(raw, 'agent_spec') ? asString(raw['agent_spec']) : null;
  return frz({
    id,
    title: asString(raw['title']) ?? id,
    ...pickStrMap(raw, ['summary', 'channel', 'active_form', 'resolution', 'parent_id', 'parent_title']),
    ...(includeDesc ? { description: asString(raw['description']) } : {}),
    ...(humanSum ? { human_summary: humanSum } : {}),
    ...(agentSpec ? { agent_spec: agentSpec } : {}),
    ...pickMap(raw, ['owner', 'blocked_reason', 'parked_reason', 'origin_message_id', 'origin_thread_id', 'discussion_thread_id', 'activity_thread_id', 'thread_id'], (_, k) => pickStr(k)),
    ...pickMap(raw, ['created_ms', 'active_form_at_ms', 'stage_entered_ms', 'completed_at_ms', 'deferred_until_ms', 'last_nudged_at_ms'], asOptNumber),
    status,
    priority: asPriority(raw['priority']),
    ...(opt as Partial<TaskRow>),
    ...(includeAcc ? { acceptance: asStringList(raw['acceptance']) } : {}),
    ...(includeSteps ? { steps: asStringList(raw['steps']) } : {}),
    ...lists,
    blocked_kind: normalizeBlockedKind(raw['blocked_kind'] ?? rawBody?.['blocked_kind']),
    ...(blockCat ? { block_category: blockCat } : {}),
    ...(extHold ? { external_hold: extHold } : {}),
    superseded_by: normalizeTaskRefId(pickStr('superseded_by')),
    is_container: Boolean(raw['is_container']),
    version: asFiniteNumber(raw['version'], 1),
    updated_at: asFiniteNumber(raw['updated_at'], 0),
    origins,
    prerequisites,
    ...(Array.isArray(raw['unblocks']) ? { unblocks: parseUnblockEntries(raw['unblocks']) } : {}),
    ...(originContext ? { origin_context: originContext } : {}),
    rollup: parseRollup(raw['rollup']),
    decision: parseDecision(raw['decision'] ?? rawBody?.['decision']),
    decision_history,
    waiting_on: parseWaitingEntries(raw['waiting_on']),
    descendant_waiting: parseWaitingEntries(raw['descendant_waiting']),
    unblocks_count: typeof raw['unblocks_count'] === 'number' && Number.isFinite(raw['unblocks_count'])
      ? Math.max(0, Math.floor(raw['unblocks_count']))
      : null,
    ...(Object.hasOwn(raw, 'attention_reason') ? { attention_reason: normalizeAttentionReason(raw['attention_reason']) } : {}),
    ...(Object.hasOwn(raw, 'attention') ? { attention: parseAttention(raw['attention']) } : {}),
    ...(Object.hasOwn(raw, 'auto_handling') ? { auto_handling: parseAutoHandling(raw['auto_handling']) } : {}),
    ...(Array.isArray(raw['areas']) ? { areas: asStringList(raw['areas']) } : {}),
    review: parseReviewView(raw['review']),
    change: parseChangeView(raw['change']),
    edges: parseEdgesView(raw['edges']),
  });
}

export function parseTaskDetailResponse(raw: unknown): TaskDetailPayload | null {
  if (!isRecord(raw)) return null;
  const baseTask = parseTaskRow(raw['task']);
  if (!baseTask) return null;
  const topOrigins = parseOrigins(raw['origins']);
  const topPrereqs = parsePrereqEntries(raw['prerequisites']);
  const pickIds = (k: string, fb: readonly string[]): readonly string[] => {
    const l = asStringList(raw[k]);
    return l.length > 0 ? l : fb;
  };
  const task: TaskRow = frz({
    ...baseTask,
    parent_id: asString(raw['parent_id']) ?? baseTask.parent_id ?? null,
    superseded_by: normalizeTaskRefId(raw['superseded_by']) ?? baseTask.superseded_by ?? null,
    children_ids: pickIds('children_ids', baseTask.children_ids),
    depends_on: pickIds('depends_on', baseTask.depends_on),
    derived_from: pickIds('derived_from', baseTask.derived_from),
    origins: topOrigins.length > 0 ? topOrigins : baseTask.origins,
    prerequisites: topPrereqs.length > 0 ? topPrereqs : baseTask.prerequisites,
  });
  const readiness = isRecord(raw['readiness']) ? raw['readiness'] : null;
  const timeline = mapFrozen<TaskTimelineEvent>(raw['timeline'], (ev) => {
    if (!isRecord(ev)) return null;
    const kind = asString(ev['kind']) ?? 'event';
    const pl = isRecord(ev['payload']) ? ev['payload'] : null;
    const summary = asString(ev['summary']) ?? asString(ev['comment']) ?? (pl ? (asString(pl['comment']) ?? asString(pl['summary'])) : null) ?? kind;
    return frz({ id: asString(ev['id']) ?? '', kind, actor: asString(ev['actor']) ?? 'system', ts: asFiniteNumber(ev['ts'], asFiniteNumber(ev['created_at'], 0)), summary });
  });
  const review_history = mapFrozen<TaskReviewRecord>(raw['review_history'], (r) => {
    if (!isRecord(r)) return null;
    const verdict = asString(r['verdict']);
    return verdict ? frz({ reviewer: asString(r['reviewer']) ?? 'unknown', verdict, comment: asString(r['comment']), at: asFiniteNumber(r['at'], 0) }) : null;
  });
  const parseThreadList = (val: unknown): readonly TaskThreadMessage[] => mapFrozen(val, (m) => {
    if (!isRecord(m)) return null;
    const id = asString(m['id']), body = typeof m['body'] === 'string' ? m['body'] : '';
    const clientOpId = asString(m['client_op_id'] ?? m['clientOpId']);
    return id && body.trim() ? frz({
      id, author: asString(m['author']) ?? 'unknown', body,
      thread_id: asString(m['thread_id']), node_id: asString(m['node_id']),
      ...(clientOpId ? { client_op_id: clientOpId } : {}),
      waiting_on: parseWaitingEntries(m['waiting_on']), created_at: asFiniteNumber(m['created_at'], 0),
    }) : null;
  });
  const activityThreadId = asString(raw['activity_thread_id']) ?? task.activity_thread_id ?? null;
  const resolvedThreadId = asString(raw['discussion_thread_id'])
    ?? asString(raw['thread_id'])
    ?? resolveTaskDiscussionThreadId({ ...task, activity_thread_id: activityThreadId });
  return frz({
    store_id: asString(raw['store_id']) ?? 'default',
    task,
    children: mapFrozen(raw['children'], parseTaskRow),
    ancestors: mapFrozen(raw['ancestors'], parseTaskRow),
    relates_to: asStringList(raw['relates_to']),
    related: parsePrereqEntries(raw['related']),
    unblocks: raw['unblocks'] === undefined ? (baseTask.unblocks ?? []) : parsePrereqEntries(raw['unblocks']),
    edges: parseEdgesView(raw['edges']) ?? task.edges ?? null,
    review_history,
    thread_id: resolvedThreadId,
    discussion_thread_id: resolvedThreadId,
    thread_channel: asString(raw['thread_channel']),
    shared_thread: raw['shared_thread'] === true,
    thread: parseThreadList(raw['thread']),
    activity_thread_id: activityThreadId,
    activity_thread: parseThreadList(raw['activity_thread']),
    readiness_ready: readiness ? readiness['ready'] !== false : true,
    ...(readiness && typeof readiness['deps_ready'] === 'boolean' ? { readiness_deps_ready: readiness['deps_ready'] } : {}),
    ...(readiness && asString(readiness['reason']) ? { readiness_reason: asString(readiness['reason']) } : {}),
    ...(readiness && normalizeWorkHoldState(readiness['block_category']) ? { readiness_block_category: normalizeWorkHoldState(readiness['block_category']) } : {}),
    ...(readiness && Array.isArray(readiness['blocking_children']) ? { readiness_blocking_children: asStringList(readiness['blocking_children']) } : {}),
    readiness_unblocks_count: readiness ? asFiniteNumber(readiness['unblocks_count'], 0) : 0,
    ...(isCanonicalDecision(raw['canonical_decision']) ? { canonical_decision: raw['canonical_decision'] } : {}),
    nudge_enabled: raw['nudge_enabled'] !== false,
    timeline,
  });
}

/** Returns the active unblock-nudge cooldown deadline, or `null` when ready to nudge. */
export function taskNudgeCooldownUntil(lastMs: number | null | undefined, nowMs = Date.now()): number | null {
  if (typeof lastMs !== 'number' || !Number.isFinite(lastMs) || lastMs <= 0 || lastMs > nowMs + 60_000) return null;
  const until = lastMs + TASK_NUDGE_COOLDOWN_MS;
  return nowMs < until ? until : null;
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
      frz({
        id: mid,
        exists: m['exists'] !== false,
        title: asString(m['title']),
        status: m['status'] != null ? normalizeTaskStatus(m['status']) : null,
      }),
    );
  }
  return frz({
    id,
    title: asString(raw['title']) ?? id,
    rule: asString(raw['rule']) ?? 'cluster',
    score: typeof raw['score'] === 'number' && Number.isFinite(raw['score']) ? raw['score'] : null,
    area: asString(raw['area']),
    member_ids: asStringList(raw['member_ids']),
    members: frz(members),
    updated_at: asFiniteNumber(raw['updated_at'], 0),
    node_version: asFiniteNumber(raw['node_version'], 1),
  });
}

export function parseTasksListResponse(raw: unknown, opts?: { readonly summaryOnly?: boolean }): TasksListResponse | null {
  if (!isRecord(raw)) return null;
  const tasks = mapFrozen(raw['tasks'], (item) => parseTaskRow(item, opts));
  const approvalIds = new Set<string>();
  const pending_approvals = mapFrozen<TaskPendingApproval>(raw['pending_approvals'], (it) => {
    const p = parseTaskPendingApproval(it);
    if (!p || p.status !== 'pending' || approvalIds.has(p.id)) return null;
    approvalIds.add(p.id);
    return p;
  });
  const inbox_items = mapFrozen<TaskInboxItem>(raw['inbox_items'], (it) => {
    const p = parseInboxItem(it);
    return p && !approvalIds.has(p.id) ? p : null;
  });
  const completedCount = asOptNumber(raw['completed_workstream_count']);
  const nextCursorTs = asOptNumber(raw['next_cursor_ts']);
  const nextCursorId = asString(raw['next_cursor_id']);
  const hasMore = typeof raw['has_more'] === 'boolean' ? raw['has_more'] : Boolean(nextCursorId);
  const promoteState = Object.hasOwn(raw, 'promote_state') ? parsePromoteStateSummary(raw['promote_state']) : undefined;
  const stageCounts = parseStageCounts(raw['stage_counts']);
  const holdCounts = parseWorkHoldCounts(raw['hold_counts']);
  const todoReady = asOptNumber(raw['todo_ready_count']);
  const superseded = asOptNumber(raw['superseded_count']);
  return frz({
    ok: raw['ok'] !== false,
    store_id: asString(raw['store_id']) ?? 'default',
    tasks,
    total: asFiniteNumber(raw['total'], tasks.length),
    has_more: hasMore,
    next_cursor_ts: nextCursorTs,
    next_cursor_id: nextCursorId,
    ...(stageCounts ? { stage_counts: stageCounts } : {}),
    ...(holdCounts ? { hold_counts: holdCounts } : {}),
    ...(todoReady !== null ? { todo_ready_count: Math.max(0, Math.floor(todoReady)) } : {}),
    ...(superseded !== null ? { superseded_count: Math.max(0, Math.floor(superseded)) } : {}),
    proposals: mapFrozen(raw['proposals'], parseTaskProposal),
    triage_items: mapFrozen(raw['triage_items'], parseTriageItem),
    inbox_items,
    pending_approvals,
    pending_tool_access_count: asNonNegInt(raw['pending_tool_access_count'], pending_approvals.length),
    merge_train: parseMergeTrainSummary(raw['merge_train']),
    ...(promoteState !== undefined ? { promote_state: promoteState } : {}),
    default_defer_ms: asOptNumber(raw['default_defer_ms']),
    nudge_enabled: raw['nudge_enabled'] !== false,
    ...(Array.isArray(raw['workstreams']) ? { workstreams: mapFrozen(raw['workstreams'], parseWorkstream) } : {}),
    ...(completedCount !== null ? { completed_workstream_count: Math.max(0, Math.floor(completedCount)) } : {}),
    dag_epoch: asFiniteNumber(raw['dag_epoch'], 0),
  });
}

export function isContainerTask(task: TaskRow): boolean {
  return task.is_container || task.children_ids.length > 0;
}

export function extractTaskAreas(task: TaskRow): readonly string[] {
  if (task.areas && task.areas.length > 0) return task.areas;
  let hasSourceTag = false;
  let hasSourceFeedback = false;
  for (const raw of task.tags) {
    const lc = raw.trim().toLowerCase();
    if (lc.startsWith('source:')) {
      hasSourceTag = true;
      if (lc === 'source:feedback' || lc === 'source:human_feedback') hasSourceFeedback = true;
    }
  }
  const out = new Set<string>();
  for (const raw of task.tags) {
    const lc = raw.trim().toLowerCase();
    if (lc.startsWith('area:')) {
      const slug = lc.slice(5).trim();
      if (slug) out.add(slug);
    } else if (KNOWN_AREA_SLUGS.has(lc)) {
      if ((lc === 'feedback' && hasSourceFeedback) || (lc === 'flywheel' && hasSourceTag)) continue;
      out.add(lc);
    }
  }
  for (const raw of task.file_scopes ?? []) {
    const parts = raw.trim().replace(/^\.\//, '').replace(/^\/+/, '').toLowerCase().split('/').filter(Boolean);
    const first = parts[0];
    if (!first) continue;
    if (first === 'packages') {
      const slug = parts[1];
      if (slug && !slug.includes('*') && !slug.includes('.')) out.add(slug);
    } else if (TOP_LEVEL_SCOPE_AREAS.has(first)) {
      out.add(first);
    }
  }
  return [...out].sort();
}

export function primaryAreaOfTask(task: TaskRow): string | null {
  for (const t of task.tags) {
    if (t.toLowerCase().startsWith('area:')) {
      const rest = t.slice(5).trim();
      if (rest) return rest;
    }
  }
  const areas = extractTaskAreas(task);
  if (areas.length > 0) return areas[0]!;
  return task.channel ?? null;
}

export function isViewerHumanTarget(target: string, viewerHandle?: string): boolean {
  const cleanViewer = normalizeHumanHandle(viewerHandle ?? '');
  if (!cleanViewer) return true;
  const tgt = normalizeHumanHandle(target);
  return tgt === cleanViewer || tgt === 'owner' || tgt === 'human';
}

export function canonicalWaitTarget(entry: TaskWaitingEntry): string {
  const kind = resolveWaitingEntryKind(entry);
  const bare = stripAt(entry.target).replace(/^(?:human|agent|role|external):/i, '').trim().toLowerCase();
  return bare ? `${kind}:${bare}` : '';
}

export function viewerWaitTargetsOf(task: TaskRow, viewerHandle?: string): readonly string[] {
  const out: string[] = [];
  for (const w of task.waiting_on ?? []) {
    if (resolveWaitingEntryKind(w) !== 'human' || !isViewerHumanTarget(w.target, viewerHandle)) continue;
    const ct = canonicalWaitTarget(w);
    if (ct && !out.includes(ct)) out.push(ct);
  }
  return out;
}

export function hasHumanWaiting(task: TaskRow, viewerHandle?: string): boolean {
  const entries = task.waiting_on ?? [];
  return entries.some((w) => resolveWaitingEntryKind(w) === 'human' && isViewerHumanTarget(w.target, viewerHandle));
}

export function hasOtherHumanWaiting(task: TaskRow, viewerHandle?: string): boolean {
  const cleanViewer = normalizeHumanHandle(viewerHandle ?? '');
  if (!cleanViewer) return false;
  return (task.waiting_on ?? []).some(
    (w) => resolveWaitingEntryKind(w) === 'human' && !isViewerHumanTarget(w.target, viewerHandle),
  );
}

export function isParkedTask(task: TaskRow): boolean {
  return task.blocked_kind === 'parked' || task.tags.some((t) => t.toLowerCase() === 'parked');
}

export function isWaitingOnYouTask(task: TaskRow, viewerHandle?: string): boolean {
  if (isTerminalStatus(task.status)) return false;
  if (hasHumanWaiting(task, viewerHandle)) return true;
  if (hasOtherHumanWaiting(task, viewerHandle)) return false;
  if (task.decision != null) return true;
  if (!isContainerTask(task) && task.status === 'needs_decision') return true;
  if (!isContainerTask(task) && task.status === 'blocked' && task.blocked_kind === 'owner') return true;
  return false;
}

export function isBlockedEscalationTask(task: TaskRow, viewerHandle?: string): boolean {
  if (isTerminalStatus(task.status)) return false;
  if (isWaitingOnYouTask(task, viewerHandle)) return false;
  if (isParkedTask(task)) return false;
  if (task.tags.some((t) => t.toLowerCase() === 'circuit-open')) return true;
  return !isContainerTask(task) && task.status === 'blocked' && task.blocked_kind === 'external';
}

/** Formats a positive millisecond duration compactly (`30m`, `4h`, `1h 30m`, `2d`). */
export function formatTaskCompactDuration(ms: number): string {
  const mins = Math.max(1, Math.floor(ms / 60_000));
  if (mins < 60) return `${mins}m`;
  const hrs = Math.floor(mins / 60);
  const rem = mins % 60;
  return rem > 0 && hrs < 48 ? `${hrs}h ${rem}m` : hrs < 48 ? `${hrs}h` : `${Math.floor(hrs / 24)}d`;
}

const formatCompactDuration = formatTaskCompactDuration;

const isAutoIneligible = (t: TaskRow): boolean =>
  isTerminalStatus(t.status) || t.status === 'blocked' || isParkedTask(t);

function inferLegacyAutoHandling(task: TaskRow, att: TaskAttention | null | undefined): TaskAutoHandling | null {
  const stall = att?.reason === 'stalled' && !isAutoIneligible(task) ? att.stall : null;
  if (!att || !stall || stall.actor_state !== 'working' || stall.stage === 'external') return null;
  if (stall.circuit_open === true || task.circuit_open === true || task.tags.some((t) => t.toLowerCase() === 'circuit-open')) {
    return null;
  }
  const inRev = task.status === 'in_review';
  const kind: AutoHandlingKind = att.stall_kind === 'conflict_peeled' ? 'auto_rebasing'
    : att.stall_kind === 'retry_capped' && !inRev ? 'auto_retrying' : 'long_running';
  const label = kind === 'long_running' && inRev ? 'Long-running review' : AUTO_HANDLING_META[kind][0];
  return frz({
    kind, label, summary: '',
    unblocks_count: att.unblocks_count,
    since_ms: att.since_ms,
    ...(att.stall_kind ? { stall_kind: att.stall_kind } : {}),
    stall: frz({ ...stall, label }),
    inline_actions: att.inline_actions,
  });
}

/**
 * Resolves a task's passive `TaskAutoHandling` state (no human action needed).
 * Trusts server-projected `task.auto_handling` whenever present (including explicit `null`);
 * falls back to live-actor reclassification for cached pre-upgrade stalled payloads.
 */
export function resolveTaskAutoHandling(task: TaskRow): TaskAutoHandling | null {
  if (isAutoIneligible(task)) return null;
  return task.auto_handling !== undefined ? task.auto_handling : inferLegacyAutoHandling(task, task.attention);
}

/**
 * Resolves a task's typed `TaskAttention` (`specs/tasks.md` §3.3).
 * Trusts server-projected `task.attention` whenever present (including explicit `null`);
 * falls back to typed `waiting_on` / task-field classification for minimal payloads.
 */
export function resolveTaskAttention(
  task: TaskRow,
  opts: {
    readonly viewerHandle?: string;
    readonly nowMs?: number;
    readonly unblocksCount?: number;
    readonly sla?: TaskSlaThresholds;
  } = {},
): TaskAttention | null {
  if (task.attention !== undefined) {
    return task.auto_handling === undefined && inferLegacyAutoHandling(task, task.attention)
      ? null
      : task.attention;
  }
  if (task.attention_reason === null) return null;
  if (isTerminalStatus(task.status) || task.tags.some((t) => t.toLowerCase() === 'superseded')) return null;
  const nowMs = opts.nowMs ?? Date.now();
  if (typeof task.deferred_until_ms === 'number' && task.deferred_until_ms > nowMs) return null;

  const parked = isParkedTask(task);
  const container = isContainerTask(task);
  const unblocks = opts.unblocksCount ?? task.unblocks_count ?? 0;
  const waits = task.waiting_on ?? [];
  const hasViewer = hasHumanWaiting(task, opts.viewerHandle);
  const hasOther = hasOtherHumanWaiting(task, opts.viewerHandle);
  const otherOnly = hasOther && !hasViewer;
  const hasAuto = waits.some((w) => {
    const k = resolveWaitingEntryKind(w);
    return k === 'agent' || k === 'role';
  });
  const extWaits = waits.filter((w) => resolveWaitingEntryKind(w) === 'external');
  const stageMs = task.stage_entered_ms && task.stage_entered_ms > 0 ? task.stage_entered_ms : task.updated_at;
  const oldestViewerWait = waits
    .filter((w) => resolveWaitingEntryKind(w) === 'human' && isViewerHumanTarget(w.target, opts.viewerHandle) && (w.since_ms ?? 0) > 0)
    .reduce<number | null>((acc, w) => (acc === null || w.since_ms! < acc ? w.since_ms! : acc), null);
  const waitSince = oldestViewerWait ?? stageMs;
  const reviewByViewer = (task.edges?.review_by ?? []).some(
    (r) => r.toLowerCase().startsWith('human:') && isViewerHumanTarget(r, opts.viewerHandle),
  );
  const ownDecision = !otherOnly && (task.decision != null || (!container && task.status === 'needs_decision'));
  const ownerHold = !container && !parked && task.status === 'blocked' && task.blocked_kind === 'owner'
    && (hasViewer || (!hasOther && !hasAuto));
  const isReview = task.attention_reason === 'review'
    || (hasViewer && (task.status === 'in_review' || reviewByViewer));
  const isTriage = task.attention_reason === 'triage'
    || (!parked && task.status === 'todo' && task.tags.some((t) => t.toLowerCase() === 'triage') && hasViewer);
  const isDecision = task.attention_reason === 'decision'
    || ownDecision || ownerHold || (hasViewer && !isReview && !isTriage);

  if (isDecision) {
    const since = task.decision?.requested_at_ms && task.decision.requested_at_ms > 0
      ? task.decision.requested_at_ms
      : waitSince;
    const ask = task.decision?.question || task.decision?.why_blocked || task.blocked_reason || task.summary || task.origins.find((o) => o.exists && o.text)?.text || 'Decision needed from you';
    return frz({ reason: 'decision', ask, unblocks_count: unblocks, since_ms: since, inline_actions: ['decide', 'defer'] });
  }
  if (isReview) {
    const ref = task.change?.pending_change;
    const ask = task.summary || (ref ? `Review and sign off on ${ref}` : 'Awaiting your review');
    return frz({ reason: 'review', ask, unblocks_count: unblocks, since_ms: waitSince, inline_actions: ['approve', 'decide', 'defer'] });
  }
  if (isTriage) {
    return frz({
      reason: 'triage',
      ask: task.summary || task.title || 'Intake item awaiting triage',
      unblocks_count: unblocks,
      since_ms: waitSince,
      inline_actions: ['accept', 'reject', 'defer'],
    });
  }
  if (parked || container) return null;
  const lastProg = Math.max(task.updated_at || 0, task.active_form_at_ms || 0, task.stage_entered_ms || 0);
  if (task.tags.some((t) => t.toLowerCase() === 'circuit-open')) {
    return frz({
      reason: 'stalled',
      ask: task.blocked_reason ? `circuit-open · ${task.blocked_reason}` : 'circuit-open',
      unblocks_count: unblocks,
      since_ms: lastProg,
      stall_kind: 'retry_capped',
      inline_actions: ['decide', 'defer'],
    });
  }
  if (task.status === 'blocked' && task.blocked_kind === 'external') {
    return frz({
      reason: 'stalled',
      ask: task.blocked_reason || 'blocked on external failure',
      unblocks_count: unblocks,
      since_ms: lastProg,
      stall_kind: 'retry_capped',
      inline_actions: ['decide', 'defer'],
    });
  }
  const peelThresh = opts.sla?.peel_threshold ?? DEFAULT_TASK_SLA.peel_threshold;
  const peels = task.change?.peel_count ?? 0;
  if (peelThresh > 0 && peels >= peelThresh) {
    const topFile = task.change?.conflict_files[0];
    return frz({
      reason: 'stalled',
      ask: topFile ? `peeled ${peels}x · ${topFile}` : `peeled ${peels}x`,
      unblocks_count: unblocks,
      since_ms: lastProg,
      stall_kind: 'conflict_peeled',
      inline_actions: ['decide', 'defer'],
    });
  }
  if (task.attention_reason === 'stalled') {
    return frz({
      reason: 'stalled',
      ask: task.blocked_reason || 'Stalled — needs review',
      unblocks_count: unblocks,
      since_ms: lastProg,
      stall_kind: 'idle_past_sla',
      inline_actions: ['decide', 'defer'],
    });
  }
  const sla = opts.sla;
  if (!sla || otherOnly || lastProg <= 0) return null;
  if (extWaits.length > 0) {
    if (sla.external_ms <= 0) return null;
    const extSince = extWaits.reduce((acc, w) => (w.since_ms && w.since_ms > 0 ? Math.min(acc, w.since_ms) : acc), lastProg);
    const elapsed = nowMs - extSince;
    if (elapsed >= sla.external_ms) {
      return frz({
        reason: 'stalled',
        ask: `idle ${formatCompactDuration(elapsed)} on external wait`,
        unblocks_count: unblocks,
        since_ms: extSince,
        stall_kind: 'idle_past_sla',
        inline_actions: ['decide', 'defer'],
      });
    }
    return null;
  }
  const stageSla =
    task.status === 'in_progress' ? [sla.in_progress_ms, 'in progress'] as const
    : task.status === 'in_review' ? [sla.in_review_ms, 'in review'] as const
    : task.status === 'approved' ? [sla.approved_ms, 'in approved'] as const
    : null;
  if (stageSla && stageSla[0] > 0 && nowMs - lastProg >= stageSla[0]) {
    return frz({
      reason: 'stalled',
      ask: `idle ${formatCompactDuration(nowMs - lastProg)} ${stageSla[1]}`,
      unblocks_count: unblocks,
      since_ms: lastProg,
      stall_kind: 'idle_past_sla',
      inline_actions: ['decide', 'defer'],
    });
  }
  return null;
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
    const direct = reverse.get(t.id);
    if (!direct || direct.length === 0) {
      counts.set(t.id, 0);
      continue;
    }
    const visited = new Set<string>([t.id]);
    const queue: string[] = [...direct];
    let qi = 0;
    while (qi < queue.length) {
      const cur = queue[qi++]!;
      if (visited.has(cur)) continue;
      visited.add(cur);
      const next = reverse.get(cur);
      if (next) {
        for (const nxt of next) {
          if (!visited.has(nxt)) queue.push(nxt);
        }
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

const MAX_BLOCKER_SUMMARY_CHARS = 160;
const MAX_BLOCKER_DETAIL_CHARS = 16_384;
const VALID_BLOCKER_CATEGORIES: ReadonlySet<TaskBlockerCategory> = new Set([
  'waiting',
  'dependency',
  'parked',
  'failure',
  'other',
]);
const BLOCKER_STAGE_LABELS: Readonly<Record<string, readonly [string, string]>> = frz({
  promote: ['promote', 'Promote failed'],
  canary: ['canary', 'Promote failed'],
  submit: ['submit', 'Submit failed'],
  dispatch: ['dispatch', 'Dispatch failed'],
});
const EMPTY_TASK_INDEX: ReadonlyMap<string, TaskRow> = new Map();

function nonNegInt(n: number): number {
  return Number.isFinite(n) && n > 0 ? Math.floor(n) : 0;
}

/** Formats an aggregate blocked-task count (`1 task blocked`, `3 tasks blocked`). */
export function formatTasksBlocked(count: number): string {
  const n = nonNegInt(count);
  return n === 1 ? '1 task blocked' : `${n} tasks blocked`;
}

/** Formats a per-task prerequisite count (`Blocked by 1 task`, `Blocked by 3 tasks`). */
export function formatBlockedByTasks(count: number): string {
  const n = nonNegInt(count);
  return n === 1 ? 'Blocked by 1 task' : `Blocked by ${n} tasks`;
}

/** Formats a per-task downstream unblock count (`Unblocks 1 task`, `Unblocks 3 tasks`). */
export function formatUnblocksTasks(count: number): string {
  const n = nonNegInt(count);
  return n === 1 ? 'Unblocks 1 task' : `Unblocks ${n} tasks`;
}

function clipChars(raw: string, max: number): string {
  const t = raw.trim();
  if (max <= 0) return '';
  const chars = Array.from(t);
  if (chars.length <= max) return t;
  return `${chars.slice(0, max - 1).join('').trimEnd()}…`;
}

function oneLineBlocker(raw: string, max: number): string {
  return clipChars(raw.replace(/\s+/g, ' '), max);
}

function shortTargetName(tok: string): string {
  const t = tok.trim().replace(/^[`"',;]+|[`"',;]+$/g, '');
  const ci = t.lastIndexOf(':');
  if (ci >= 0 && ci + 1 < t.length) return t.slice(ci + 1);
  const si = t.lastIndexOf('/');
  return si >= 0 && si + 1 < t.length ? t.slice(si + 1) : t;
}

function stripStagePrefix(raw: string): string {
  let s = raw.trimStart();
  const re = /^(?:promote failed|canary failed|submit failed|dispatch failed|error|caused by):/i;
  while (re.test(s)) {
    s = s.replace(re, '').trim();
    if (s.length >= 2 && s.startsWith('"') && s.endsWith('"')) s = s.slice(1, -1);
    else if (s.startsWith('"')) s = s.slice(1);
    s = s.trimStart();
  }
  return s;
}

function trimLogNoise(raw: string): string {
  let s = raw.trim();
  for (const marker of ['; server log tail:', '; run `', '; dev lkg rollback:', ' (initial submit error:']) {
    const idx = s.toLowerCase().indexOf(marker);
    if (idx > 0) s = s.slice(0, idx).trim();
  }
  return s.replace(/"$/, '').trim();
}

/** Condenses a multi-line or escaped execution/submit/promote error into one plain line. */
export function summarizeTaskErrorLine(raw: string, maxChars = MAX_BLOCKER_SUMMARY_CHARS): string {
  const trimmed = raw.trim();
  if (!trimmed) return '';
  const rawLines = trimmed.split(/\r?\n/).map((l) => l.trim()).filter(Boolean);
  const focusRaw = rawLines.find((l) => /^error:/i.test(l))
    ?? rawLines.find((l) => l.toLowerCase().includes(': error:'))
    ?? rawLines[0]
    ?? trimmed;
  const unescaped = focusRaw.includes('\\n') || focusRaw.includes('\\"')
    ? focusRaw.replace(/\\n/g, '\n').replace(/\\"/g, '"')
    : focusRaw;
  const focusLines = unescaped.split(/\r?\n/).map((l) => l.trim()).filter(Boolean);
  const lines = focusLines.length <= 1 && rawLines.length > 1 ? rawLines : focusLines;
  const first = focusLines[0] ?? focusRaw;
  const errIdx = first.toLowerCase().indexOf(': error:');
  const afterErr = stripStagePrefix(errIdx >= 0 ? first.slice(errIdx + 2) : first);

  const mcIdx = afterErr.toLowerCase().indexOf('merge conflict');
  if (mcIdx >= 0) {
    const clause = (afterErr.slice(mcIdx).split(';')[0] ?? '').trim();
    const ci = clause.indexOf(':');
    if (ci >= 0) {
      const files = clause.slice(ci + 1).split(',').map(shortTargetName).filter(Boolean);
      if (files.length > 0) {
        const shown = files.length <= 2 ? files.join(', ') : `${files[0]}, ${files[1]} (+${files.length - 2} more)`;
        return oneLineBlocker(`merge conflict in ${shown}`, maxChars);
      }
    }
    return oneLineBlocker(clause, maxChars);
  }
  const hpIdx = afterErr.toLowerCase().indexOf('failed health probe');
  if (hpIdx >= 0) {
    const clause = afterErr.slice(hpIdx).split(';')[0] ?? '';
    const ci = clause.indexOf(':');
    const cause = ci >= 0 ? clause.slice(ci + 1).trim().replace(/[")]+$/, '') : '';
    if (cause) return oneLineBlocker(cause, maxChars);
  }
  const scIdx = afterErr.toLowerCase().indexOf('turn step cap reached');
  if (scIdx >= 0) {
    const tail = afterErr.slice(scIdx);
    const end = tail.indexOf(']');
    const clean = (end >= 0 ? tail.slice(0, end) : tail).trim();
    if (clean) return oneLineBlocker(clean, maxChars);
  }
  const handoffMarker = 'exited without completing review handoff:';
  const hoIdx = afterErr.toLowerCase().indexOf(handoffMarker);
  if (hoIdx >= 0) {
    const rest = afterErr.slice(hoIdx + handoffMarker.length).trim();
    const inner = rest.startsWith('[') ? rest.slice(1) : rest;
    const closeIdx = rest.startsWith('[') ? inner.lastIndexOf(']') : -1;
    const clean = trimLogNoise(closeIdx >= 0 ? inner.slice(0, closeIdx) : inner);
    if (clean) return oneLineBlocker(clean, maxChars);
  }

  const targets: string[] = [];
  for (const line of lines) {
    const parts = line.split(/\s+/);
    const p0 = parts[0] ?? '';
    const p1 = parts[1] ?? '';
    if ((p1 === 'FAILED' || p1 === 'TIMEOUT') && (p0.includes(':') || p0.includes('/'))) {
      const name = shortTargetName(p0);
      if (name && !targets.includes(name)) targets.push(name);
    } else if (p0 === 'test' && line.endsWith('... FAILED')) {
      const name = shortTargetName(p1);
      if (name && !targets.includes(name)) targets.push(name);
    }
    if (targets.length >= 4) break;
  }
  let countLine = '';
  for (let i = lines.length - 1; i >= 0; i--) {
    const t = lines[i]!.replace(/"$/, '').trim();
    if (/^executed /i.test(t) && /tests:/i.test(t)) {
      const ci = t.indexOf(':');
      if (ci >= 0) { countLine = t.slice(ci + 1).trim().replace(/\.$/, ''); break; }
    } else if (/^test result: failed\./i.test(t)) {
      countLine = t.replace(/^test result: failed\./i, '').split(';').map((s) => s.trim()).filter(Boolean).slice(0, 2).join(', ');
      if (countLine) break;
    }
  }
  if (targets.length > 0) {
    const shown = targets.length <= 2 ? `${targets.join(', ')} failed` : `${targets[0]} (+${targets.length - 1} more) failed`;
    return oneLineBlocker(countLine ? `${shown} (${countLine})` : shown, maxChars);
  }
  if (countLine) return oneLineBlocker(countLine, maxChars);

  for (let i = lines.length - 1; i >= 0; i--) {
    const m = /^invocation failed with message:(.*)$/i.exec(lines[i]!);
    if (m) {
      const clean = trimLogNoise(m[1] ?? '');
      if (clean) return oneLineBlocker(clean, maxChars);
    }
  }

  let candidate = trimLogNoise(afterErr);
  const feIdx = afterErr.toLowerCase().indexOf('failed (exit');
  if (feIdx >= 0) {
    const tail = afterErr.slice(feIdx);
    const cmd = afterErr.slice(0, feIdx).trim().split(/\s+/)[0] ?? '';
    const sep = tail.indexOf('):');
    if (sep >= 0) {
      const rest = trimLogNoise(tail.slice(sep + 2));
      const exitPart = `${tail.slice(0, sep)})`;
      candidate = rest && !rest.includes('PASSED in') ? rest : (cmd ? `${cmd} ${exitPart}` : exitPart);
    } else if (cmd && feIdx > 48) {
      candidate = `${cmd} ${trimLogNoise(tail)}`;
    }
  }
  const cleaned = stripStagePrefix(candidate);
  return oneLineBlocker(cleaned || trimmed, maxChars);
}

/** Parses a server-projected `TaskBlocker` payload. */
export function parseTaskBlocker(raw: unknown): TaskBlocker | null {
  if (!isRecord(raw)) return null;
  const cat = (asString(raw['category']) ?? '').toLowerCase() as TaskBlockerCategory;
  const summary = asString(raw['summary']);
  if (!VALID_BLOCKER_CATEGORIES.has(cat) || !summary) return null;
  const stage = asString(raw['stage']);
  const target = asString(raw['target']);
  const detail = asString(raw['detail']);
  const depCount = typeof raw['dependency_count'] === 'number' ? nonNegInt(raw['dependency_count']) : 0;
  return frz({
    category: cat,
    label: asString(raw['label']) ?? 'Blocked',
    summary,
    ...(stage ? { stage } : {}),
    ...(target ? { target } : {}),
    ...(depCount > 0 ? { dependency_count: depCount } : {}),
    ...(raw['circuit_open'] === true ? { circuit_open: true } : {}),
    ...(detail ? { detail } : {}),
  });
}

function formatPrefixedBlocker(prefix: string, body: string): string {
  const clean = body.trim();
  if (!clean) return clipChars(prefix, MAX_BLOCKER_SUMMARY_CHARS);
  const head = `${prefix}: `;
  const rem = MAX_BLOCKER_SUMMARY_CHARS - Array.from(head).length;
  return rem < 12 ? clipChars(`${head}${clean}`, MAX_BLOCKER_SUMMARY_CHARS) : `${head}${oneLineBlocker(clean, rem)}`;
}

function formatBlockerWaitTarget(entry: TaskWaitingEntry, viewerHandle?: string): string {
  const kind = resolveWaitingEntryKind(entry);
  const cleanViewer = normalizeHumanHandle(viewerHandle ?? '');
  if (kind === 'human') {
    const bare = normalizeHumanHandle(entry.target);
    if (!bare || bare === 'owner' || bare === 'human') return 'owner';
    if (cleanViewer && bare === cleanViewer) return 'you';
    return `@${bare}`;
  }
  if (kind === 'agent') return `@${stripAgentPrincipal(entry.target)}`;
  if (kind === 'role') return `role:${entry.target.trim().replace(/^@+/, '').replace(/^role:/i, '')}`;
  return entry.target.trim().replace(/^external:/i, '');
}

function formatWaitingSummary(target: string, ask: string | null): string {
  const prefix = `Waiting on ${target}`;
  const clean = ask?.trim() ?? '';
  if (!clean) return clipChars(prefix, MAX_BLOCKER_SUMMARY_CHARS);
  if (clean.toLowerCase().startsWith(prefix.toLowerCase())) return oneLineBlocker(clean, MAX_BLOCKER_SUMMARY_CHARS);
  if ((target === 'owner' || target === 'you' || target === 'external') && /^waiting on /i.test(clean)) {
    return oneLineBlocker(clean, MAX_BLOCKER_SUMMARY_CHARS);
  }
  return formatPrefixedBlocker(prefix, clean);
}

function formatDepBlockerSummary(deps: readonly TaskPrereqEntry[]): string {
  const head = formatBlockedByTasks(deps.length);
  const shown = deps.slice(0, 2).map((d) => oneLineBlocker(d.title?.trim() || d.id.trim(), 56)).filter(Boolean);
  if (shown.length === 0) return head;
  const suffix = deps.length > shown.length ? ` (+${deps.length - shown.length} more)` : '';
  return formatPrefixedBlocker(head, `${shown.join(', ')}${suffix}`);
}

function buildBlockerDetail(
  fields: {
    blockedReason: string | null;
    parkedReason: string | null;
    parkedStage: string | null;
    circuitOpen: boolean;
    promote: string | null;
    canary: string | null;
    submit: string | null;
    dispatch: string | null;
    deps: readonly TaskPrereqEntry[];
  },
  summary: string,
): string | null {
  const sections: string[] = [];
  const seen = new Set<string>();
  const push = (heading: string, raw: string | null): void => {
    const v = raw?.trim() ?? '';
    if (!v || seen.has(v)) return;
    seen.add(v);
    const fmt = v.includes('\\n') ? v.replace(/\\n/g, '\n').replace(/\\"/g, '"') : v;
    sections.push(`${heading}:\n${fmt}`);
  };
  const rawErrs = new Set([fields.promote, fields.canary, fields.submit, fields.dispatch].map((s) => s?.trim() ?? '').filter(Boolean));
  if (fields.blockedReason && !rawErrs.has(fields.blockedReason.trim())) push('Blocked reason', fields.blockedReason);
  if (fields.parkedReason && !rawErrs.has(fields.parkedReason.trim())) push('Parked reason', fields.parkedReason);
  if (fields.deps.length > 0) {
    const rows = fields.deps.map((d) => (d.title && d.title !== d.id ? `- ${d.id}: ${d.title}` : `- ${d.id}`));
    sections.push(`Unresolved prerequisites (${fields.deps.length}):\n${rows.join('\n')}`);
  }
  push('Last promote error', fields.promote);
  push('Last canary error', fields.canary);
  push('Last submit error', fields.submit);
  push('Last dispatch error', fields.dispatch);
  const flags: string[] = [];
  if (fields.parkedStage) flags.push(`stage=${fields.parkedStage}`);
  if (fields.circuitOpen) flags.push('circuit_open=true (retry limit reached)');
  if (flags.length > 0) sections.push(`State: ${flags.join(', ')}`);
  if (sections.length === 0) return null;
  const joined = sections.join('\n\n');
  if (sections.length === 1) {
    const idx = joined.indexOf(':\n');
    if (idx >= 0) {
      const body = joined.slice(idx + 2);
      if (!body.includes('\n') && summary.includes(body.trim())) return null;
    }
  }
  return clipChars(joined, MAX_BLOCKER_DETAIL_CHARS);
}

/**
 * Resolves the canonical typed blocker explanation for a blocked or prerequisite-gated task.
 * Mirrors `packages/tasks/src/blocker.rs`; never falls back to stale `active_form`.
 */
export function resolveTaskBlocker(
  task: TaskRow,
  opts: {
    readonly unresolvedPrereqs?: readonly TaskPrereqEntry[] | undefined;
    readonly byId?: ReadonlyMap<string, TaskRow> | undefined;
    readonly viewerHandle?: string | undefined;
    readonly includeDetail?: boolean | undefined;
    readonly overlayBody?: Readonly<Record<string, unknown>> | null | undefined;
  } = {},
): TaskBlocker | null {
  if (isTerminalStatus(task.status)) return null;
  const {
    tags, blockedReason: blockedReasonRaw, parkedReason: parkedReasonRaw, parkedStage,
    promote, canary, submit, dispatch, circuitOpen, hasCancelled,
  } = readTaskFailureFields(task, opts.overlayBody);
  const deps = opts.unresolvedPrereqs ?? unresolvedPrereqsOf(task, opts.byId ?? EMPTY_TASK_INDEX);
  const detailFields = {
    blockedReason: blockedReasonRaw, parkedReason: parkedReasonRaw, parkedStage,
    circuitOpen, promote, canary, submit, dispatch, deps,
  };

  if (task.blocker && task.blocker.summary.trim() && (task.status === 'blocked' || task.blocker.category === 'dependency')) {
    let summary = task.blocker.summary;
    let target = task.blocker.target;
    const cleanViewer = normalizeHumanHandle(opts.viewerHandle ?? '');
    if (task.blocker.category === 'waiting' && cleanViewer && target === `@${cleanViewer}`) {
      const from = `Waiting on @${cleanViewer}`;
      if (summary.startsWith(from)) summary = `Waiting on you${summary.slice(from.length)}`;
      target = 'you';
    }
    const detail = opts.includeDetail
      ? (task.blocker.detail ?? buildBlockerDetail(detailFields, summary))
      : task.blocker.detail;
    return frz({
      ...task.blocker,
      summary,
      ...(target ? { target } : {}),
      ...(detail ? { detail } : {}),
    });
  }

  if (task.status !== 'blocked') {
    if (deps.length === 0) return null;
    const summary = formatDepBlockerSummary(deps);
    const detail = opts.includeDetail && deps.length > 2 ? buildBlockerDetail(detailFields, summary) : null;
    return frz({
      category: 'dependency',
      label: 'Dependency',
      summary,
      dependency_count: deps.length,
      ...(detail ? { detail } : {}),
    });
  }

  const rawErrors = [promote, canary, submit, dispatch].filter((e): e is string => Boolean(e));
  const isStopped = parkedStage?.toLowerCase() === 'stopped';
  const stageMeta = parkedStage ? BLOCKER_STAGE_LABELS[parkedStage.toLowerCase()] : undefined;
  const explicitParked = parkedReasonRaw && (
    isStopped || hasCancelled || (!rawErrors.includes(parkedReasonRaw) && !(circuitOpen && stageMeta && rawErrors.length === 0))
  ) ? parkedReasonRaw : null;
  const explicitBlocked = blockedReasonRaw && !rawErrors.includes(blockedReasonRaw) ? blockedReasonRaw : null;
  const decisionQ = asString(task.decision?.question);

  const failure = pickTaskFailure({
    parkedStage, parkedReason: parkedReasonRaw, circuitOpen, hasCancelled,
    promote, canary, submit, dispatch, includeDispatch: true,
  });
  const failureSummary = failure
    ? (() => {
      const rem = MAX_BLOCKER_SUMMARY_CHARS - failure.label.length - 2;
      let cause: string;
      if (failure.raw) {
        const short = summarizeTaskErrorLine(failure.raw, rem);
        cause = failure.stage === 'canary' && short && !/canary/i.test(short) ? `canary — ${short}` : short;
      } else if (circuitOpen) cause = 'retry limit reached (circuit open)';
      else if (failure.stage === 'canary') cause = 'canary check failed';
      else cause = 'stopped after stage error';
      return formatPrefixedBlocker(failure.label, cause);
    })()
    : null;

  const finish = (
    category: TaskBlockerCategory,
    label: string,
    summary: string,
    stage?: string | null,
    target?: string | null,
  ): TaskBlocker => {
    const detail = opts.includeDetail ? buildBlockerDetail(detailFields, summary) : null;
    return frz({
      category,
      label,
      summary,
      ...(stage ? { stage } : {}),
      ...(target ? { target } : {}),
      ...(deps.length > 0 ? { dependency_count: deps.length } : {}),
      ...(circuitOpen ? { circuit_open: true } : {}),
      ...(detail ? { detail } : {}),
    });
  };

  const rank: Record<string, number> = { human: 0, external: 1, role: 2, agent: 3 };
  const pickWaits = (includeAgents: boolean): TaskWaitingEntry[] =>
    (task.waiting_on ?? [])
      .filter((w) => w.target.trim().length > 0 && (includeAgents || resolveWaitingEntryKind(w) !== 'agent'))
      .sort((a, b) => (rank[resolveWaitingEntryKind(a)] ?? 4) - (rank[resolveWaitingEntryKind(b)] ?? 4));
  const fmtWaits = (list: readonly TaskWaitingEntry[]): string => {
    const first = formatBlockerWaitTarget(list[0]!, opts.viewerHandle);
    if (list.length === 1) return first;
    if (list.length === 2) return `${first}, ${formatBlockerWaitTarget(list[1]!, opts.viewerHandle)}`;
    return `${first} (+${list.length - 1} more)`;
  };

  const waits = pickWaits(false);
  if (waits.length > 0) {
    const target = fmtWaits(waits);
    const ask = decisionQ ?? explicitBlocked ?? explicitParked ?? failureSummary;
    return finish('waiting', 'Waiting', formatWaitingSummary(target, ask), null, target);
  }
  if (decisionQ) {
    return finish('waiting', 'Waiting', formatWaitingSummary('owner', decisionQ), null, 'owner');
  }
  const bk = task.blocked_kind ?? normalizeBlockedKind(opts.overlayBody?.['blocked_kind']);
  if (explicitBlocked) {
    if (bk === 'owner') return finish('waiting', 'Waiting', formatWaitingSummary('owner', explicitBlocked), null, 'owner');
    if (bk === 'external') return finish('waiting', 'Waiting', formatWaitingSummary('external', explicitBlocked), null, 'external');
    if (bk === 'parked') return finish('parked', 'Parked', formatPrefixedBlocker('Parked', explicitBlocked.replace(/^parked:/i, '')), parkedStage);
    if (bk === 'dependency') {
      const s = deps.length > 0 ? formatDepBlockerSummary(deps) : formatPrefixedBlocker('Blocked by dependency', explicitBlocked);
      return finish('dependency', 'Dependency', s);
    }
    return finish('other', 'Blocked', oneLineBlocker(explicitBlocked, MAX_BLOCKER_SUMMARY_CHARS));
  }
  if (isStopped || hasCancelled) {
    const r = (explicitParked ?? (isStopped ? 'stopped by operator' : 'cancelled')).replace(/^parked:/i, '');
    return finish('parked', 'Parked', formatPrefixedBlocker('Parked', r), isStopped ? 'stopped' : null);
  }
  if (deps.length > 0) {
    return finish('dependency', 'Dependency', formatDepBlockerSummary(deps));
  }
  if (explicitParked) {
    return finish('parked', 'Parked', formatPrefixedBlocker('Parked', explicitParked.replace(/^parked:/i, '')), parkedStage);
  }
  if (failure && failureSummary) {
    return finish('failure', failure.label, failureSummary, failure.stage);
  }
  const agentWaits = pickWaits(true);
  if (agentWaits.length > 0) {
    const target = fmtWaits(agentWaits);
    return finish('waiting', 'Waiting', formatWaitingSummary(target, null), null, target);
  }
  if (tags.includes('parked') || bk === 'parked') {
    return finish('parked', 'Parked', 'Parked: no reason recorded', parkedStage);
  }
  if (bk === 'owner') return finish('waiting', 'Waiting', 'Waiting on owner: decision or input needed', null, 'owner');
  if (bk === 'external') return finish('waiting', 'Waiting', 'Waiting on external input', null, 'external');
  if (bk === 'dependency') return finish('dependency', 'Dependency', 'Blocked by prerequisite task');
  const blockedSub = task.rollup?.leaf_counts['blocked'] ?? 0;
  if (isContainerTask(task) && blockedSub > 0) {
    return finish('dependency', 'Dependency', blockedSub === 1 ? '1 subtask blocked' : `${blockedSub} subtasks blocked`);
  }
  return finish('other', 'Blocked', 'Blocked — no reason recorded');
}

function readTaskFailureFields(task: TaskRow, ov: Readonly<Record<string, unknown>> | null | undefined) {
  const pick = (k: 'blocked_reason' | 'parked_reason' | 'parked_stage' | 'last_promote_error' | 'last_canary_error' | 'last_submit_error' | 'last_dispatch_error'): string | null =>
    asString(task[k]) ?? (ov ? asString(ov[k]) : null);
  const tags = task.tags.map((t) => t.toLowerCase());
  return {
    tags,
    blockedReason: pick('blocked_reason'),
    parkedReason: pick('parked_reason'),
    parkedStage: pick('parked_stage'),
    promote: pick('last_promote_error'),
    canary: pick('last_canary_error'),
    submit: pick('last_submit_error'),
    dispatch: pick('last_dispatch_error'),
    circuitOpen: task.circuit_open === true || ov?.['circuit_open'] === true || tags.includes('circuit-open'),
    hasCancelled: tags.includes('cancelled') || tags.includes('canceled'),
  };
}

function pickTaskFailure(fields: {
  parkedStage: string | null;
  parkedReason: string | null;
  circuitOpen: boolean;
  hasCancelled: boolean;
  promote: string | null;
  canary: string | null;
  submit: string | null;
  dispatch: string | null;
  includeDispatch: boolean;
}): { stage: string; label: string; raw: string | null } | null {
  const dispatch = fields.includeDispatch ? fields.dispatch : null;
  const stageMeta = fields.parkedStage ? BLOCKER_STAGE_LABELS[fields.parkedStage.toLowerCase()] : undefined;
  let picked: { stage: string; label: string; raw: string | null } | null = null;
  if (stageMeta) {
    const [st, label] = stageMeta;
    const matched = st === 'promote' ? (fields.promote ?? fields.canary)
      : st === 'canary' ? (fields.canary ?? fields.promote)
        : st === 'submit' ? fields.submit : dispatch;
    if (matched) picked = { stage: st, label, raw: matched };
  }
  if (!picked) {
    if (fields.promote) picked = { stage: 'promote', label: 'Promote failed', raw: fields.promote };
    else if (fields.canary) picked = { stage: 'canary', label: 'Promote failed', raw: fields.canary };
    else if (fields.submit) picked = { stage: 'submit', label: 'Submit failed', raw: fields.submit };
    else if (dispatch) picked = { stage: 'dispatch', label: 'Dispatch failed', raw: dispatch };
    else if (stageMeta) {
      picked = {
        stage: stageMeta[0],
        label: stageMeta[1],
        raw: fields.circuitOpen && !fields.hasCancelled ? fields.parkedReason : null,
      };
    } else if (fields.circuitOpen) {
      picked = { stage: 'dispatch', label: 'Dispatch failed', raw: null };
    }
  }
  if (!fields.includeDispatch && picked?.stage === 'dispatch') return null;
  return picked;
}

const STEP_DONE_RE = /^\s*(?:[-*]\s*)?\[[xX]\]/;
const STEP_CAP_CAUSE_RE = /^turn step cap reached:\s*step\s+(\d+)\s+exceeds\s+max_steps_per_turn\s+(\d+)$/i;
const STEP_ABORT_CAUSE_RE = /^step aborted:\s*(.+)$/i;
const LEGACY_RETRY_ASK_RE = /^retry-capped\s*\((\d+)\/(\d+)(?:\s+(submit))?/i;
const LEGACY_CIRCUIT_ASK_RE = /^circuit-open\s*[·:]\s*(.+)$/i;
const LEGACY_PEEL_ASK_RE = /^peeled\s+(\d+)x(?:\s*·\s*(.+))?$/i;
const LEGACY_IDLE_ASK_RE = /^idle\s+(\d+[mhd](?:\s+\d+m)?)\b/i;

function humanizeStallCause(raw: string): string {
  const clean = raw.trim();
  const cap = STEP_CAP_CAUSE_RE.exec(clean);
  if (cap) return `Hit the ${cap[2]}-step turn limit (step ${cap[1]}) before handing off for review.`;
  const abort = STEP_ABORT_CAUSE_RE.exec(clean);
  if (abort) return `Step aborted: ${abort[1]!.trim()}`;
  return clean;
}

function formatStallProgress(task: TaskRow): string | null {
  const steps = task.steps ?? [];
  const total = steps.length;
  const done = total > 0 ? steps.filter((s) => STEP_DONE_RE.test(s)).length : 0;
  const stepPart = total > 0 ? `${done}/${total} ${total === 1 ? 'step' : 'steps'} done` : '';
  let activePart = '';
  if (task.status === 'approved' && task.change?.state?.trim()) {
    activePart = oneLineBlocker(task.change.state, 120);
  } else if (task.status !== 'blocked' && task.active_form?.trim()) {
    activePart = oneLineBlocker(task.active_form, 120);
  }
  const joined = [stepPart, activePart].filter(Boolean).join(' · ');
  return joined || null;
}

function formatStallActorStatus(state: StallActorState, tool: string | null): string {
  if (state === 'working') return tool ? `still running (${tool})` : 'still running';
  if (state === 'idle') return 'online, idle';
  if (state === 'stale') return 'no recent heartbeat';
  return 'stopped (offline)';
}

/**
 * Builds a plain-English, UI-ready diagnosis and contextual action recommendation for a
 * `stalled` task card or detail banner, including legacy/minimal payloads lacking `attention.stall`.
 */
export function resolveTaskStallDiagnosis(
  task: TaskRow,
  attention: TaskAttention | null | undefined,
  opts: {
    readonly nowMs?: number | undefined;
    readonly deferMs?: number | undefined;
    readonly includeDetail?: boolean | undefined;
    readonly overlayBody?: Readonly<Record<string, unknown>> | null | undefined;
  } = {},
): TaskStallDiagnosis | null {
  if (!attention || attention.reason !== 'stalled') return null;
  const nowMs = opts.nowMs ?? Date.now();
  const deferMs = typeof opts.deferMs === 'number' && Number.isFinite(opts.deferMs) && opts.deferMs >= 60_000
    ? Math.floor(opts.deferMs)
    : DEFAULT_TASK_DEFER_MS;
  const deferLabel = `Defer ${formatTaskCompactDuration(deferMs)}`;
  const stall = attention.stall ?? null;
  const kind: StallKind = attention.stall_kind ?? 'idle_past_sla';
  const ff = readTaskFailureFields(task, opts.overlayBody);
  const { tags, blockedReason, parkedReason, parkedStage, promote, canary, submit, dispatch, hasCancelled } = ff;
  const circuitOpen = stall?.circuit_open === true || ff.circuitOpen;
  const hasSubmitted = Boolean(task.change?.submitted_change);
  const canRetry = !hasSubmitted
    && !(kind === 'idle_past_sla' && (task.status === 'in_review' || task.status === 'approved'));
  const canUnblock = task.status === 'blocked' && !hasSubmitted;

  const actor = stall?.actor ?? null;
  const actorState = stall?.actor_state ?? null;
  const actorTool = stall?.actor_tool ?? null;
  const actorRole: 'Worker' | 'Reviewer' = task.status === 'in_review' ? 'Reviewer' : 'Worker';
  const actorStatusText = actorState ? formatStallActorStatus(actorState, actorTool) : null;
  const progress = formatStallProgress(task);
  const ask = attention.ask.trim();

  const pickFail = (includeDispatch: boolean) => pickTaskFailure({
    parkedStage, parkedReason, circuitOpen, hasCancelled,
    promote, canary, submit, dispatch, includeDispatch,
  });

  let tone: 'danger' | 'warn' = 'danger';
  let badgeLabel = stall?.label ?? 'Stalled';
  let headline = '';
  const setFailCause = (lbl: 'Last error' | 'Prior error', inc: boolean): void => {
    const f = pickFail(inc);
    const rc = stall?.cause ?? (f?.raw ? summarizeTaskErrorLine(f.raw, 200) : null);
    if (rc) { causeLabel = lbl; cause = humanizeStallCause(rc); }
  };
  let causeLabel: 'Why' | 'Prior error' | 'Last error' | null = null;
  let cause: string | null = null;
  let conflicts: string | null = null;
  let primaryAction: TaskStallPrimaryAction = 'retry';
  let guidance = '';
  let allConflicts: readonly string[] = [];

  if (kind === 'retry_capped') {
    const legacy = LEGACY_RETRY_ASK_RE.exec(ask);
    const count = stall?.count ?? (legacy ? Number(legacy[1]) : null);
    const limit = stall?.limit ?? (legacy ? Number(legacy[2]) : null);
    const isExternal = stall?.stage === 'external'
      || (task.status === 'blocked' && task.blocked_kind === 'external' && !tags.includes('circuit-open'));
    const fail = pickFail(true);
    const preferSubmit = (stall?.stage === 'submit' || Boolean(legacy?.[3]))
      && (!fail || fail.stage === 'dispatch');
    const stage = stall?.stage ?? (isExternal ? 'external' : preferSubmit ? 'submit' : (fail?.stage ?? 'dispatch'));
    const failCause = (!preferSubmit && fail?.raw) ? summarizeTaskErrorLine(fail.raw, 200) : null;
    const blockedCause = blockedReason ? summarizeTaskErrorLine(blockedReason, 200) : null;
    let rawCause = stall?.cause ?? (isExternal || tags.includes('circuit-open')
      ? (blockedCause ?? failCause)
      : (failCause ?? blockedCause));
    if (!rawCause && ask) {
      const cm = LEGACY_CIRCUIT_ASK_RE.exec(ask);
      if (cm) {
        rawCause = cm[1]!.trim();
      } else if (
        !/^(?:circuit-open|retry-capped\b|blocked on (?:an )?external failure|stopped after |stalled\s*[—-])/i.test(ask)
      ) {
        rawCause = ask;
      }
    }
    if (isExternal) {
      badgeLabel = stall?.label ?? 'External failure';
      headline = 'Blocked on an external failure';
    } else {
      const noun = stage === 'submit' ? 'submit'
        : stage === 'promote' ? 'promote'
          : stage === 'canary' ? 'canary'
            : 'worker';
      badgeLabel = stall?.label
        ?? (stage === 'submit' ? 'Submit failed'
          : stage === 'promote' || stage === 'canary' ? 'Promote failed'
            : 'Dispatch failed');
      headline = count && limit
        ? `Stopped after ${count} of ${limit} ${noun} ${limit === 1 ? 'attempt' : 'attempts'}`
        : `Stopped after repeated ${noun} failures`;
    }
    causeLabel = 'Why';
    cause = rawCause
      ? humanizeStallCause(rawCause)
      : 'No error message was recorded. Open Details to check the thread and timeline.';
    if (hasSubmitted) {
      primaryAction = 'inspect';
      guidance = 'Change is already submitted. Open Details to inspect the failure, defer, or park to hold.';
    } else if (actorState === 'working') {
      primaryAction = 'defer';
      guidance = `A worker is still running. ${deferLabel} to let it finish, or inspect before retrying.`;
    } else if (isExternal && canUnblock) {
      primaryAction = 'unblock';
      guidance = 'Resume once the external issue clears, ping lead, retry, or park.';
    } else {
      primaryAction = 'retry';
      guidance = 'Auto-retries are paused. Retry to run another attempt, inspect to split or debug, or park to hold.';
    }
  } else if (kind === 'conflict_peeled') {
    const legacy = LEGACY_PEEL_ASK_RE.exec(ask);
    const count = stall?.count ?? (task.change?.peel_count && task.change.peel_count > 0 ? task.change.peel_count : null)
      ?? (legacy ? Number(legacy[1]) : null);
    const changeFiles = task.change?.conflict_files ?? [];
    const stallFiles = stall?.conflict_files ?? [];
    allConflicts = changeFiles.length > 0
      ? changeFiles
      : stallFiles.length > 0
        ? stallFiles
        : (legacy?.[2]?.trim() ? [legacy[2].trim()] : []);
    if (allConflicts.length > 0) {
      const shown = allConflicts.slice(0, 3).join(', ');
      conflicts = allConflicts.length > 3 ? `${shown} (+${allConflicts.length - 3} more)` : shown;
    }
    badgeLabel = stall?.label ?? 'Merge conflict';
    headline = count && count > 0
      ? `Pulled from merge train ${count} ${count === 1 ? 'time' : 'times'} due to conflicts`
      : 'Pulled from merge train due to conflicts';
    setFailCause('Last error', false);
    if (actorState === 'working') {
      primaryAction = 'defer';
      guidance = `A worker is still running. ${deferLabel} to let it finish, or inspect conflicts.`;
    } else if (canRetry) {
      primaryAction = 'retry';
      guidance = 'Retry to requeue for rebase, inspect conflicting files, or park until overlapping work lands.';
    } else {
      primaryAction = 'inspect';
      guidance = 'Open Details to inspect conflicting files, defer, or park until overlapping work lands.';
    }
  } else {
    tone = 'warn';
    const hasExtWait = (task.waiting_on ?? []).some((w) => resolveWaitingEntryKind(w) === 'external');
    const stage = stall?.stage ?? (hasExtWait ? 'external' : task.status);
    const elapsedMs = attention.since_ms > 0 ? Math.max(0, nowMs - attention.since_ms) : 0;
    const elapsedStr = elapsedMs > 0
      ? formatTaskCompactDuration(elapsedMs)
      : (LEGACY_IDLE_ASK_RE.exec(ask)?.[1] ?? '');
    const forPart = elapsedStr ? ` for ${elapsedStr}` : '';
    const slaPart = stall?.sla_ms && stall.sla_ms > 0
      ? ` (${formatTaskCompactDuration(stall.sla_ms)} threshold)`
      : '';
    if (stage === 'external') {
      badgeLabel = stall?.label ?? 'External wait';
      headline = `Waiting on external dependency${forPart}${slaPart}`;
      const rawCause = stall?.cause ?? (blockedReason ? oneLineBlocker(blockedReason, 200) : null);
      if (rawCause) {
        causeLabel = 'Why';
        cause = humanizeStallCause(rawCause);
      }
    } else if (stage === 'in_review') {
      badgeLabel = stall?.label ?? 'Quiet in review';
      headline = `No task update${forPart} while in review${slaPart}`;
    } else if (stage === 'approved' || task.status === 'approved') {
      badgeLabel = stall?.label ?? 'Waiting to land';
      headline = `No task update${forPart} while approved${slaPart}`;
      setFailCause('Last error', false);
    } else {
      badgeLabel = stall?.label ?? 'No recent update';
      headline = `No task update${forPart} while in progress${slaPart}`;
      setFailCause('Prior error', true);
    }
    if (actorState === 'working') {
      primaryAction = 'defer';
      guidance = `${actorRole} is still active — no update was posted yet. ${deferLabel} to keep waiting, or ${canRetry ? 'check Details before retrying.' : 'open Details to check progress.'}`;
    } else if (task.status === 'in_review' || task.status === 'approved') {
      primaryAction = 'inspect';
      guidance = `Ping lead, check Details for ${task.status === 'in_review' ? 'review' : 'landing'} status, ${deferLabel.toLowerCase()}, or park.`;
    } else if (stage === 'external') {
      primaryAction = 'defer';
      guidance = `${deferLabel} while waiting, check Details, or park to hold.`;
    } else if (actorState === 'offline' || actorState === 'stale') {
      primaryAction = canRetry ? 'retry' : 'inspect';
      guidance = 'No active worker update. Retry to requeue, check Details, or park to hold.';
    } else {
      primaryAction = 'inspect';
      guidance = canRetry
        ? `Check Details to see if work is stuck, retry to requeue, or ${deferLabel.toLowerCase()} to wait.`
        : `Check Details to see if work is stuck, ${deferLabel.toLowerCase()} to wait, or park to hold.`;
    }
  }

  let detail: string | null = null;
  if (opts.includeDetail) {
    const includeDispatchDetail = !(kind === 'idle_past_sla'
      && (task.status === 'in_review' || task.status === 'approved'));
    const baseDetail = buildBlockerDetail(
      {
        blockedReason, parkedReason, parkedStage, circuitOpen,
        promote, canary, submit, dispatch: includeDispatchDetail ? dispatch : null, deps: [],
      },
      cause ?? headline,
    );
    const conflictSec = allConflicts.length > 0
      ? `Conflicting files (${allConflicts.length}):\n${allConflicts.map((f) => `- ${f}`).join('\n')}`
      : null;
    const parts = [conflictSec, baseDetail].filter((p): p is string => Boolean(p));
    detail = parts.length > 0 ? clipChars(parts.join('\n\n'), MAX_BLOCKER_DETAIL_CHARS) : null;
  }

  return frz({
    kind,
    tone,
    badgeLabel,
    headline,
    causeLabel,
    cause,
    conflicts,
    actorRole,
    actor,
    actorState,
    actorStatusText,
    progress,
    guidance,
    primaryAction,
    canRetry,
    canUnblock,
    detail,
  });
}

/** Builds a calm, non-alarming diagnosis block for an automatically handled task. */
export function resolveTaskAutoHandlingDiagnosis(
  task: TaskRow,
  auto: TaskAutoHandling | null | undefined,
  opts: {
    readonly nowMs?: number | undefined;
    readonly deferMs?: number | undefined;
    readonly includeDetail?: boolean | undefined;
    readonly overlayBody?: Readonly<Record<string, unknown>> | null | undefined;
  } = {},
): TaskStallDiagnosis | null {
  if (!auto) return null;
  const base = resolveTaskStallDiagnosis(task, { ...auto, reason: 'stalled', ask: '' }, opts);
  if (!base) return null;
  const k = auto.kind;
  const lowerBase = base.headline ? `${base.headline[0]!.toLowerCase()}${base.headline.slice(1)}` : '';
  const headline = auto.summary.trim() || (
    k === 'auto_rebasing' ? `Rebasing automatically \u2014 ${lowerBase}`
      : k === 'auto_retrying' ? 'Retry in progress \u2014 worker is still running'
        : k === 'auto_landing' ? 'Queued for automatic landing'
          : `${task.status === 'in_review' ? 'Still in review' : 'Still running'} \u2014 ${lowerBase}`
  );
  const cause = base.kind === 'retry_capped' && base.cause?.startsWith('No error message was recorded.') ? null : base.cause;
  const [, activeText, stopText] = AUTO_HANDLING_META[k];
  return frz({
    ...base,
    tone: 'info',
    autoHandlingKind: k,
    badgeLabel: auto.label,
    headline,
    causeLabel: !cause ? null : (base.causeLabel === 'Why' ? 'Prior error' : base.causeLabel),
    cause,
    guidance: `No action needed \u2014 ${activeText || `the ${base.actorRole.toLowerCase()} is still active`}. It moves to Needs You if ${stopText}.`,
    primaryAction: 'none',
    canRetry: base.canRetry && k !== 'auto_landing',
  });
}

/** Returns the secondary card subtitle for a task, never exposing stale `active_form` on blocked tasks. */
export function resolveTaskSubtitle(task: TaskRow): string {
  if (task.status === 'blocked') return '';
  return task.active_form || task.human_summary || task.summary || '';
}

export function startOfLocalDayMs(nowMs: number): number {
  const d = new Date(nowMs);
  d.setHours(0, 0, 0, 0);
  return d.getTime();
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
      out.push(frz({ id: depId, exists: false, deleted: false, title: null, status: null, resolved: false, stub: 'Prerequisite unavailable' }));
    } else if (dep.status !== 'done') {
      out.push(frz({ id: dep.id, exists: true, deleted: false, title: dep.title, status: dep.status, resolved: false }));
    }
  }
  return frz(out);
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
    trail.unshift(frz({ id: curId, title: node?.title ?? curId }));
    curId = node?.parent_id ?? null;
  }
  return frz(trail);
}

const TASK_TAG_EXCLUDE: SearchTagExclude = {
  tags: new Set(['task', 'waiting']),
  prefixes: ['waiting:', 'status:', 'priority:'],
};

/** Declared `#<tag>` facets surfaced by `tasks.board` inside `<imp-omnibox mode="search">`. */
export const TASK_SEARCH_TAGS: readonly PageSearchTag[] = frz([
  { tag: 'needs_you', description: 'Needs your action', icon: 'inbox', alwaysShow: true },
  { tag: 'attention', description: 'Needs decision or blocked escalation', icon: 'alert-circle', alwaysShow: true },
  { tag: 'waiting:me', description: 'Waiting on you', icon: 'hourglass', alwaysShow: true },
  { tag: 'waiting', description: 'Has active wait', icon: 'hourglass' },
  { tag: 'reason:decision', description: 'Decision needed', icon: 'alert-circle' },
  { tag: 'reason:review', description: 'Awaiting your review', icon: 'eye' },
  { tag: 'reason:triage', description: 'Awaiting triage', icon: 'inbox' },
  { tag: 'reason:stalled', description: 'Stalled or failed (action needed)', icon: 'alert-triangle' },
  { tag: 'auto_handling', description: 'Auto-handling (no action needed)', icon: 'refresh-cw' },
  { tag: 'in_progress', description: 'In progress', icon: 'bot', alwaysShow: true },
  { tag: 'in_review', description: 'In review', icon: 'eye', alwaysShow: true },
  { tag: 'blocked', description: 'Blocked tasks', icon: 'alert-triangle', alwaysShow: true },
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
  const att = resolveTaskAttention(task, viewerHandle ? { viewerHandle } : {});
  if (att) {
    out.add('needs_you');
    out.add(`reason:${att.reason}`);
  } else if (resolveTaskAutoHandling(task)) {
    out.add('auto_handling');
  }
  if (waitMe || isBlockedEscalationTask(task, viewerHandle) || att !== null) out.add('attention');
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

export function collectTaskActors(task: TaskRow): readonly string[] {
  const out: string[] = [];
  const seen = new Set<string>();
  const push = (raw: string | null | undefined): void => {
    const clean = raw?.trim() ?? '';
    if (!clean) return;
    const lc = clean.toLowerCase();
    if (seen.has(lc)) return;
    seen.add(lc);
    out.push(clean);
  };
  for (const a of task.edges?.assigned_to ?? []) push(a);
  for (const a of task.edges?.working_on ?? []) push(a);
  for (const a of task.edges?.review_by ?? []) push(a);
  push(task.dispatched_worker);
  push(task.dispatched_reviewer);
  push(task.assignee);
  push(task.owner);
  for (const r of task.reviewers ?? []) push(r);
  for (const r of task.review?.reviewers ?? []) push(r);
  return out;
}

export function matchesTaskOwner(task: TaskRow, wantRaw: string, viewerHandle?: string): boolean {
  const want = wantRaw.trim().toLowerCase();
  if (!want) return true;
  const actors = collectTaskActors(task);
  if (want === 'unassigned') {
    return actors.every((a) => a.toLowerCase().startsWith('role:') || isSyntheticTaskPrincipal(a));
  }
  if (want === 'me') {
    return actors.some((a) => {
      const lc = a.toLowerCase();
      if (lc.startsWith('human:')) return isViewerHumanTarget(a, viewerHandle);
      if (lc.includes(':')) return false;
      const cleanViewer = normalizeHumanHandle(viewerHandle ?? '');
      const bare = normalizeHumanHandle(a);
      return bare === 'owner' || bare === 'human' || (Boolean(cleanViewer) && bare === cleanViewer);
    });
  }
  const bare = want.replace(/^@+/, '');
  return actors.some((a) => {
    const al = a.toLowerCase();
    return al === bare
      || al.replace(/^agent:/, '') === bare
      || al.replace(/^human:/, '') === bare;
  });
}

export function matchesTaskRole(task: TaskRow, wantRaw: string): boolean {
  const bare = wantRaw.trim().toLowerCase().replace(/^role:/, '');
  if (!bare) return true;
  const full = `role:${bare}`;
  const inActors = [
    ...(task.edges?.assigned_to ?? []),
    ...(task.edges?.review_by ?? []),
    ...(task.reviewers ?? []),
    ...(task.review?.reviewers ?? []),
  ].some((a) => a.trim().toLowerCase() === full);
  if (inActors) return true;
  return (task.waiting_on ?? []).some(
    (w) => resolveWaitingEntryKind(w) === 'role' && stripAt(w.target).replace(/^role:/i, '').toLowerCase() === bare,
  );
}

export function matchesTaskStage(task: TaskRow, stage: TaskStageFilter, att: TaskAttention | null): boolean {
  switch (stage) {
    case 'queued':
      return task.status === 'todo';
    case 'in_progress':
      return task.status === 'in_progress';
    case 'in_review':
      return task.status === 'in_review';
    case 'merge_train':
      return task.status === 'approved';
    case 'done':
      return task.status === 'done';
    case 'blocked':
      return task.status === 'blocked' || att?.reason === 'stalled';
  }
}

const clipSearchText = (raw: string, max: number): string => {
  const s = raw.replace(/\s+/g, ' ').trim();
  return s.length <= max ? s : `${s.slice(0, max - 1).trimEnd()}\u2026`;
};

/** Builds page-scoped search entries for `tasks.board` rows (incl. collapsed batches/workstreams) & peer items. */
export function buildTaskSearchItems(
  entries: readonly { readonly task: TaskRow; readonly category: string; readonly workstream?: string }[],
  opts: {
    readonly viewerHandle?: string;
    readonly proposals?: readonly TaskProposal[];
    readonly triageItems?: readonly TaskTriageItem[];
    readonly inboxItems?: readonly TaskInboxItem[];
    readonly formatStatus?: (status: TaskStatus) => string;
    readonly resolveTaskTarget?: (taskId: string) => HTMLElement | null;
    readonly resolveProposalTarget?: (proposalId: string) => HTMLElement | null;
    readonly resolvePeerTarget?: (navKey: string) => HTMLElement | null;
    readonly onSelectTask?: (taskId: string) => void;
  } = {},
): readonly PageSearchItem[] {
  const out: PageSearchItem[] = [];
  const seen = new Set<string>();
  for (const { task: t, category, workstream } of entries) {
    if (seen.has(t.id)) continue;
    seen.add(t.id);
    const assignee = resolveTaskAssignee(t);
    const areas = extractTaskAreas(t);
    const area = primaryAreaOfTask(t) ?? '';
    const st = opts.formatStatus ? opts.formatStatus(t.status) : t.status;
    const prio = `P${Math.trunc(t.priority)}`;
    const realTags = collectRealTaskTags(t);
    const att = resolveTaskAttention(t, opts.viewerHandle ? { viewerHandle: opts.viewerHandle } : {});
    const ah = att ? null : resolveTaskAutoHandling(t);
    const reviewers = t.review?.reviewers ?? t.reviewers ?? [];
    const changeRef = t.change?.pending_change ?? t.change?.submitted_change ?? '';
    const blocker = t.status === 'blocked' ? resolveTaskBlocker(t, { viewerHandle: opts.viewerHandle }) : null;
    const line = t.status === 'blocked'
      ? (blocker?.summary ?? 'Blocked — no reason recorded')
      : (t.active_form ?? t.summary ?? '');
    const desc = clipSearchText(
      [st, t.id, assignee, area, workstream ?? '', changeRef, line].filter(Boolean).join(' \u00b7 '),
      200,
    );
    const kws = new Set<string>([
      t.id, t.status, st, prio,
      t.owner ?? '', assignee, assignee ? `@${stripAgentPrincipal(assignee)}` : '',
      ...reviewers,
      t.channel ?? '', area, ...areas, ...areas.map((a) => `area:${a}`),
      workstream ?? '', t.parent_title ?? '',
      att?.reason ?? '', att ? `reason:${att.reason}` : '',
      ah?.label ?? '', ah ? 'auto_handling' : '',
      t.change?.pending_change ?? '', t.change?.submitted_change ?? '',
      t.change?.batch_id ? `batch:${t.change.batch_id}` : '',
      t.status === 'blocked' ? '' : (t.active_form ?? ''),
      blocker?.label ?? '', blocker?.summary ?? '', t.summary ?? '',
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
      ...(opts.onSelectTask ? { onSelect: () => opts.onSelectTask!(t.id) } : {}),
    });
  }
  for (const p of opts.proposals ?? []) {
    const pTags = ['proposal', 'attention', 'needs_you', 'reason:triage'];
    if (p.area) {
      const at = sanitizeNodeSearchTag(`area:${p.area}`, TASK_TAG_EXCLUDE);
      if (at) pTags.push(at);
    }
    const desc = clipSearchText([p.area ?? '', p.rule, `${p.members.length} tasks`].filter(Boolean).join(' \u00b7 '), 200);
    out.push({
      id: `item:${p.id}`,
      label: clipSearchText(p.title || p.id, 120),
      ...(desc ? { description: desc } : {}),
      category: 'Triage',
      badge: 'Proposal',
      icon: 'folder',
      keywords: [p.id, 'triage', p.area ?? '', p.rule, ...p.members.map((m) => m.title ?? m.id)].filter(Boolean),
      tags: pTags,
      ...(opts.resolveProposalTarget ? { resolveTarget: () => opts.resolveProposalTarget!(p.id) } : {}),
    });
  }
  for (const tr of opts.triageItems ?? []) {
    const tc = tr.context;
    const label = tc?.headline || tr.title || tr.id;
    const desc = [
      tc?.kind_label || tr.kind,
      tc?.source_label || tr.source,
      tc?.rule_label ?? '',
      ...tr.areas,
      tc?.summary || tc?.why_it_matters || tr.ask,
    ].filter(Boolean).join(' \u00b7 ');
    out.push({
      id: `item:triage:${tr.id}`,
      label: clipSearchText(label, 120),
      description: clipSearchText(desc, 200),
      category: 'Triage',
      badge: `P${tr.priority}`,
      icon: 'inbox',
      keywords: [
        tr.id, 'triage', tr.title, tr.kind, tr.source, tr.author ?? '', ...tr.areas, tr.ask,
        tc?.kind_label ?? '', tc?.source_label ?? '', tc?.rule_id ?? '', tc?.rule_label ?? '',
        tc?.why_it_matters ?? '', tc?.recommendation ?? '', tc?.downsides ?? '', tc?.caveat ?? '', tc?.scope_label ?? '',
        ...(tc?.file_scopes ?? []),
        ...(tc?.related_tasks.flatMap((rt) => [rt.id, rt.title ?? '']) ?? []),
        ...(tc?.findings.flatMap((f) => [f.summary, f.detail ?? '']) ?? []),
      ].filter(Boolean),
      tags: ['attention', 'needs_you', 'reason:triage', ...tr.areas.map((a) => `area:${a}`)],
      ...(opts.resolvePeerTarget ? { resolveTarget: () => opts.resolvePeerTarget!(`triage:${tr.id}`) } : {}),
    });
  }
  for (const ib of opts.inboxItems ?? []) {
    out.push({
      id: `item:inbox:${ib.id}`,
      label: clipSearchText(ib.title || ib.id, 120),
      description: clipSearchText([ib.kind, ib.requester, ib.ask].filter(Boolean).join(' \u00b7 '), 200),
      category: ib.reason === 'review' ? 'Review' : 'Decision',
      badge: ib.reason === 'review' ? 'Review' : 'Decision',
      icon: ib.reason === 'review' ? 'eye' : 'alert-circle',
      keywords: [ib.id, ib.reason, ib.kind, ib.requester, ib.ask].filter(Boolean),
      tags: ['attention', 'needs_you', `reason:${ib.reason}`],
      ...(opts.resolvePeerTarget ? { resolveTarget: () => opts.resolvePeerTarget!(`inbox:${ib.id}`) } : {}),
    });
  }
  return out;
}

export function matchesTaskFilter(
  task: TaskRow,
  filter: TaskFilterInput,
  viewerHandle?: string,
  opts: {
    readonly attention?: TaskAttention | null;
    readonly nowMs?: number;
    readonly sla?: TaskSlaThresholds;
    readonly batchId?: string | null;
  } = {},
): boolean {
  let cachedAreas: readonly string[] | null = null;
  const areasOf = (): readonly string[] => (cachedAreas ??= extractTaskAreas(task));
  let attResolved = opts.attention !== undefined;
  let cachedAtt: TaskAttention | null = opts.attention ?? null;
  const attOf = (): TaskAttention | null => {
    if (!attResolved) {
      attResolved = true;
      cachedAtt = resolveTaskAttention(task, {
        ...(viewerHandle ? { viewerHandle } : {}),
        ...(opts.nowMs !== undefined ? { nowMs: opts.nowMs } : {}),
        ...(opts.sla ? { sla: opts.sla } : {}),
      });
    }
    return cachedAtt;
  };
  const taskBatch = (opts.batchId !== undefined ? opts.batchId : task.change?.batch_id)?.trim().toLowerCase() ?? '';

  const scope = filter.scope.trim().toLowerCase();
  if (scope && scope !== 'all') {
    if (scope === 'waiting:me') {
      if (!isWaitingOnYouTask(task, viewerHandle)) return false;
    } else if (scope.startsWith('area:')) {
      const want = scope.slice(5).trim();
      if (!areasOf().includes(want)) return false;
    } else if (scope.startsWith('channel:')) {
      const want = scope.slice(8).trim();
      if ((task.channel ?? '').toLowerCase() !== want) return false;
    } else if (scope.startsWith('tag:')) {
      const want = scope.slice(4).trim();
      if (!collectRealTaskTags(task).includes(want)) return false;
    } else if (!areasOf().includes(scope)) {
      return false;
    }
  }

  if (filter.filter && filter.filter.trim()) {
    const ft = parseTaskFilterTokens(filter.filter);
    if (ft.needsYou && attOf() === null) return false;
    if (ft.reasons.length > 0) {
      const a = attOf();
      if (!a || !ft.reasons.includes(a.reason)) return false;
    }
    if (ft.owner && !matchesTaskOwner(task, ft.owner, viewerHandle)) return false;
    if (ft.role && !matchesTaskRole(task, ft.role)) return false;
    if (ft.batch && taskBatch !== ft.batch.toLowerCase()) return false;
    if (ft.stage && !matchesTaskStage(task, ft.stage, ft.stage === 'blocked' ? attOf() : null)) return false;
  }

  const rawQ = filter.q.trim();
  const tokens = rawQ ? rawQ.split(/\s+/).filter(Boolean) : [];
  const rawWantStatus = filter.status.trim().toLowerCase();
  const wantStatus = rawWantStatus === 'canceled' ? 'cancelled' : rawWantStatus;
  if (wantStatus && wantStatus !== 'all') {
    if (task.status !== wantStatus) return false;
  } else if (
    task.status === 'archived'
    && !tokens.some((t) => {
      const l = t.toLowerCase();
      return l === 'status:archived' || l === '#status:archived' || l === '#archived';
    })
  ) {
    return false;
  } else if (
    task.status === 'cancelled'
    && !tokens.some((t) => /^(?:#?status:cancell?ed|#cancell?ed)$/i.test(t))
  ) {
    return false;
  }

  if (tokens.length === 0) return true;
  let cachedTags: readonly string[] | null = null;
  for (const rawTok of tokens) {
    const tok = rawTok.toLowerCase();
    if (tok.startsWith('#')) {
      const rawTag = tok.slice(1);
      if (!rawTag) continue;
      if (rawTag === 'status:cancelled' || rawTag === 'status:canceled' || rawTag === 'cancelled' || rawTag === 'canceled') {
        if (task.status !== 'cancelled') return false;
        continue;
      }
      const tag = rawTag;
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
      const stTok = tok.slice(7) === 'canceled' ? 'cancelled' : tok.slice(7);
      if (task.status !== stTok) return false;
      continue;
    }
    if (tok.startsWith('reason:')) {
      if ((attOf()?.reason ?? '') !== tok.slice(7)) return false;
      continue;
    }
    if (tok.startsWith('owner:')) {
      if (!matchesTaskOwner(task, tok.slice(6), viewerHandle)) return false;
      continue;
    }
    if (tok.startsWith('role:')) {
      if (!matchesTaskRole(task, tok.slice(5))) return false;
      continue;
    }
    if (tok.startsWith('batch:')) {
      if (taskBatch !== tok.slice(6)) return false;
      continue;
    }
    if (tok.startsWith('area:')) {
      if (!areasOf().includes(tok.slice(5))) return false;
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
      task.blocked_reason ?? '',
      task.parked_reason ?? '',
      task.blocker?.summary ?? '',
      task.parent_title ?? '',
      task.change?.pending_change ?? '',
      task.change?.submitted_change ?? '',
      ...areasOf(),
      ...collectRealTaskTags(task),
    ]
      .join('\n')
      .toLowerCase();
    if (!hay.includes(tok)) return false;
  }
  return true;
}

export function hasActiveBoardFilter(filter: TaskFilterInput): boolean {
  const sc = filter.scope.trim().toLowerCase();
  const st = filter.status.trim().toLowerCase();
  return Boolean(
    (sc && sc !== 'all')
    || (st && st !== 'all')
    || filter.q.trim()
    || (filter.filter ?? '').trim(),
  );
}

/** Returns true when any task-narrowing filter (excluding Explore's `completed` toggle) is active. */
export function hasNarrowingTaskFilter(filter: TaskFilterInput): boolean {
  const sc = filter.scope.trim().toLowerCase();
  const st = filter.status.trim().toLowerCase();
  if ((sc && sc !== 'all') || (st && st !== 'all') || filter.q.trim()) return true;
  if (!filter.filter?.trim()) return false;
  const ft = parseTaskFilterTokens(filter.filter);
  return Boolean(ft.needsYou || ft.reasons.length > 0 || ft.owner || ft.role || ft.batch || ft.stage);
}

/** Returns true when filtering requests terminal (`done`, `cancelled`, `archived`) tasks. */
export function needsTerminalTaskFetch(status: string, q = '', filter = ''): boolean {
  const st = status.trim().toLowerCase();
  if (st === 'done' || st === 'cancelled' || st === 'canceled' || st === 'archived') return true;
  if (filter.trim() && parseTaskFilterTokens(filter).stage === 'done') return true;
  const rawQ = q.trim().toLowerCase();
  if (!rawQ) return false;
  return rawQ.split(/\s+/).some((tok) =>
    tok === 'status:done' || tok === 'status:archived'
    || tok === 'status:cancelled' || tok === 'status:canceled'
    || tok === '#done' || tok === '#archived' || tok === '#cancelled' || tok === '#canceled'
    || tok === '#status:done' || tok === '#status:archived'
    || tok === '#status:cancelled' || tok === '#status:canceled',
  );
}

/** Returns true when any `scope`/`status`/`filter`/`q` filter is active on the current Tasks tab. */
export function hasActiveTaskViewFilter(state: TaskFilterState): boolean {
  return hasActiveBoardFilter(state);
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
    ? frz({ view: 'agents', agent: '', human: target.id, focus: '' })
    : frz({ view: 'agents', agent: target.id, human: '', focus: '' });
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

  return frz({
    primary,
    owner,
    worker: dispatchedWorker || activeWorking,
    reviewer,
    assignee,
    reviewers: frz(reviewers),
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

// ---------------------------------------------------------------------------
// O(N) exact revision-tuple diffing (zero full-payload JSON serialization).
// ---------------------------------------------------------------------------

/** Input feeds tracked by `diffTasksBoardRevision` for `tasks.board`. */

/** Compact revision-tuple fingerprint and per-feed monotonic epochs for `tasks.board`. */

const EMPTY_PENDING_SNAPSHOT: ReadonlyMap<string, string> = new Map();
const hasOwn = Object.prototype.hasOwnProperty;

function sameList<T>(
  a: readonly T[] | null | undefined,
  b: readonly T[] | null | undefined,
  eq: (x: T, y: T) => boolean,
): boolean {
  if (a === b) return true;
  if (!a || !b || a.length !== b.length) return false;
  for (let i = 0; i < a.length; i += 1) {
    if (!eq(a[i]!, b[i]!)) return false;
  }
  return true;
}

function sameMap<V>(a: ReadonlyMap<string, V>, b: ReadonlyMap<string, V>): boolean {
  if (a === b) return true;
  if (a.size !== b.size) return false;
  for (const [k, v] of a) {
    if (!b.has(k) || !sameTaskValue(v, b.get(k))) return false;
  }
  return true;
}

/** Exact O(1)-allocation structural equality for plain task records and revision tuples (zero JSON serialization). */
export function sameTaskValue(a: unknown, b: unknown): boolean {
  if (a === b) return true;
  if (typeof a !== 'object' || typeof b !== 'object' || a === null || b === null) {
    return Number.isNaN(a) && Number.isNaN(b);
  }
  if (Array.isArray(a)) {
    if (!Array.isArray(b) || a.length !== b.length) return false;
    for (let i = 0; i < a.length; i += 1) {
      if (a[i] !== b[i] && !sameTaskValue(a[i], b[i])) return false;
    }
    return true;
  }
  if (Array.isArray(b)) return false;
  const ao = a as Readonly<Record<string, unknown>>;
  const bo = b as Readonly<Record<string, unknown>>;
  let aCount = 0;
  for (const k in ao) {
    if (!hasOwn.call(ao, k)) continue;
    if (!hasOwn.call(bo, k)) return false;
    const av = ao[k], bv = bo[k];
    if (av !== bv && !sameTaskValue(av, bv)) return false;
    aCount += 1;
  }
  let bCount = 0;
  for (const k in bo) {
    if (hasOwn.call(bo, k)) bCount += 1;
  }
  return aCount === bCount;
}

/** Exact O(1)-allocation revision-tuple comparison across every `TaskRow` field (header-first). */
export function sameTaskRow(a: TaskRow, b: TaskRow): boolean {
  return a === b || (a.version === b.version && a.updated_at === b.updated_at && a.id === b.id && a.status === b.status && sameTaskValue(a, b));
}

/** Exact revision-tuple comparison across every `TaskProposal` field. */
export function sameTaskProposal(a: TaskProposal, b: TaskProposal): boolean {
  return a === b || (a.id === b.id && a.node_version === b.node_version && a.updated_at === b.updated_at && sameTaskValue(a, b));
}

/** Exact revision-tuple comparison across every `TaskTriageItem` field (including nested context). */
export function sameTaskTriageItem(a: TaskTriageItem, b: TaskTriageItem): boolean {
  return a === b || (a.id === b.id && a.updated_at === b.updated_at && a.expected_revision === b.expected_revision && sameTaskValue(a, b));
}

/** Exact revision-tuple comparison across every `TaskInboxItem` field. */
export function sameTaskInboxItem(a: TaskInboxItem, b: TaskInboxItem): boolean {
  return a === b || (a.id === b.id && a.since_ms === b.since_ms && sameTaskValue(a, b));
}

/** Exact revision-tuple comparison across every `TaskPendingApproval` field. */
export function sameTaskPendingApproval(a: TaskPendingApproval, b: TaskPendingApproval): boolean {
  return a === b || (a.id === b.id && a.node_version === b.node_version && a.updated_ms === b.updated_ms && sameTaskValue(a, b));
}

/** Exact revision-tuple comparison across every `WorkstreamView` field. */
export function sameWorkstreamView(a: WorkstreamView, b: WorkstreamView): boolean {
  return a === b || (a.id === b.id && a.updated_at === b.updated_at && sameTaskValue(a, b));
}

/** Exact O(N) comparison of resolved per-task principal maps without JSON serialization. */
export function sameTaskPrincipalsMap(
  a: ReadonlyMap<string, ResolvedTaskPrincipals>,
  b: ReadonlyMap<string, ResolvedTaskPrincipals>,
): boolean {
  return sameMap(a, b);
}

/**
 * Diffs all `tasks.board` feeds + optimistic outbox `pendingById` against `prev` in O(N) with zero
 * payload stringification, returning a compact fixed-size revision-tuple fingerprint (`sig`).
 */
export function diffTasksBoardRevision(
  prev: TasksBoardRevision | null,
  next: TasksBoardDataInput,
): TasksBoardRevision {
  const ps = prev?.snapshot;
  const tasksChanged = !ps || !sameList(ps.tasks, next.tasks, sameTaskRow);
  const doneChanged = !ps || !sameList(ps.doneTasks, next.doneTasks, sameTaskRow);
  const proposalsChanged = !ps || !sameList(ps.proposals, next.proposals, sameTaskProposal);
  const triageChanged = !ps || !sameList(ps.triageItems, next.triageItems, sameTaskTriageItem);
  const inboxChanged = !ps || !sameList(ps.inboxItems, next.inboxItems, sameTaskInboxItem);
  const approvalsChanged = !ps || !sameList(ps.pendingApprovals, next.pendingApprovals, sameTaskPendingApproval);
  const wsChanged = !ps
    || ps.completedWorkstreamCount !== next.completedWorkstreamCount
    || !sameTaskValue(ps.promoteState ?? null, next.promoteState ?? null)
    || !sameList(ps.workstreams, next.workstreams, sameWorkstreamView);
  const pendingChanged = !ps || !sameMap(ps.pendingById, next.pendingById);
  const changed = tasksChanged || doneChanged || proposalsChanged || triageChanged
    || inboxChanged || approvalsChanged || wsChanged || pendingChanged;

  if (prev && !changed) {
    return prev.changed ? frz({ ...prev, changed: false }) : prev;
  }

  const rev = (prev?.rev ?? 0) + 1;
  const tasksRev = (prev?.tasksRev ?? 0) + (tasksChanged ? 1 : 0);
  const doneRev = (prev?.doneRev ?? 0) + (doneChanged ? 1 : 0);
  const proposalsRev = (prev?.proposalsRev ?? 0) + (proposalsChanged ? 1 : 0);
  const triageRev = (prev?.triageRev ?? 0) + (triageChanged ? 1 : 0);
  const inboxRev = (prev?.inboxRev ?? 0) + (inboxChanged ? 1 : 0);
  const approvalsRev = (prev?.approvalsRev ?? 0) + (approvalsChanged ? 1 : 0);
  const workstreamsRev = (prev?.workstreamsRev ?? 0) + (wsChanged ? 1 : 0);
  const pendingRev = (prev?.pendingRev ?? 0) + (pendingChanged ? 1 : 0);
  const wsLen = next.workstreams === undefined ? -1 : next.workstreams.length;
  const wsDone = next.completedWorkstreamCount === undefined ? -1 : next.completedWorkstreamCount;
  const sig = `r${rev}:${next.tasks.length}:${next.doneTasks.length}:${next.proposals.length}:${next.triageItems.length}:${next.inboxItems.length}:${next.pendingApprovals.length}:${wsLen}:${wsDone}:${next.pendingById.size}`;
  const snapshot: TasksBoardDataInput = frz({
    tasks: next.tasks,
    doneTasks: next.doneTasks,
    proposals: next.proposals,
    triageItems: next.triageItems,
    inboxItems: next.inboxItems,
    pendingApprovals: next.pendingApprovals,
    workstreams: next.workstreams,
    completedWorkstreamCount: next.completedWorkstreamCount,
    ...(next.promoteState !== undefined ? { promoteState: next.promoteState } : {}),
    pendingById: next.pendingById.size > 0 ? new Map(next.pendingById) : EMPTY_PENDING_SNAPSHOT,
  });
  return frz({
    rev,
    sig,
    changed: true,
    tasksRev,
    doneRev,
    proposalsRev,
    triageRev,
    inboxRev,
    approvalsRev,
    workstreamsRev,
    pendingRev,
    snapshot,
  });
}

// Needs You, Explore, facet & shortcut projections, plus shared-scroller
// `createVirtualizer` section host for `packages/tasks/ui` (`specs/tasks.md`).
// Zero top-level DOM side effects, zero cross-plugin imports.




export const ATTENTION_BUCKET_META: Readonly<Record<AttentionReason, AttentionBucketMeta>> = frz({
  decision: frz({ reason: 'decision', label: 'Decision', shortLabel: 'Decision', tone: 'warn', icon: 'alert-circle' }),
  review: frz({ reason: 'review', label: 'Review', shortLabel: 'Review', tone: 'accent', icon: 'eye' }),
  triage: frz({ reason: 'triage', label: 'Triage', shortLabel: 'Triage', tone: 'info', icon: 'inbox' }),
  stalled: frz({ reason: 'stalled', label: 'Stalled / Failed', shortLabel: 'Stalled', tone: 'danger', icon: 'alert-triangle' }),
});
























function cmpNeedsYou(a: NeedsYouEntry, b: NeedsYouEntry): number {
  const ub = b.unblocksCount - a.unblocksCount;
  if (ub !== 0) return ub;
  const pr = a.priority - b.priority;
  if (pr !== 0) return pr;
  const sa = a.sinceMs > 0 ? a.sinceMs : Number.MAX_SAFE_INTEGER;
  const sb = b.sinceMs > 0 ? b.sinceMs : Number.MAX_SAFE_INTEGER;
  if (sa !== sb) return sa - sb;
  return a.key.localeCompare(b.key);
}

function finalizeBuckets(
  decision: NeedsYouEntry[],
  review: NeedsYouEntry[],
  triage: NeedsYouEntry[],
  stalled: NeedsYouEntry[],
): NeedsYouBuckets {
  decision.sort(cmpNeedsYou);
  review.sort(cmpNeedsYou);
  triage.sort(cmpNeedsYou);
  stalled.sort(cmpNeedsYou);
  const taskIds = new Set<string>();
  for (const list of [decision, review, triage, stalled]) {
    for (const e of list) {
      if (e.kind === 'task') taskIds.add(e.task.id);
    }
  }
  const total = decision.length + review.length + triage.length + stalled.length;
  return frz({
    decision: frz(decision),
    review: frz(review),
    triage: frz(triage),
    stalled: frz(stalled),
    total,
    taskIds,
    counts: frz({
      total,
      decision: decision.length,
      review: review.length,
      triage: triage.length,
      stalled: stalled.length,
    }),
  });
}

function resolveTrailAndRoot(
  task: TaskRow,
  byId: ReadonlyMap<string, TaskRow>,
): {
  readonly trail: readonly { readonly id: string; readonly title: string }[];
  readonly parentId: string | null;
  readonly parentTitle: string | null;
  readonly rootId: string | null;
  readonly rootTitle: string | null;
} {
  const rawTrail = ancestorTrailOf(task, byId);
  const trail = rawTrail.map((seg) => {
    if (seg.id === task.parent_id && seg.title === seg.id && task.parent_title) {
      return frz({ id: seg.id, title: task.parent_title });
    }
    return seg;
  });
  const parent = trail.at(-1) ?? null;
  const root = trail[0] ?? null;
  return {
    trail: frz(trail),
    parentId: parent?.id ?? null,
    parentTitle: parent?.title ?? null,
    rootId: root?.id ?? null,
    rootTitle: root?.title ?? null,
  };
}

export function stageEnteredMs(task: TaskRow): number {
  if (typeof task.stage_entered_ms === 'number' && task.stage_entered_ms > 0) return task.stage_entered_ms;
  return task.updated_at || 0;
}

export function completedMs(task: TaskRow): number {
  if (typeof task.completed_at_ms === 'number' && task.completed_at_ms > 0) return task.completed_at_ms;
  return task.updated_at || 0;
}

/** Partitions tasks and optional peer items into the 4 typed `Needs You` buckets (§3.3, §7.1). */
export function buildNeedsYou(
  tasks: readonly TaskRow[],
  opts: {
    readonly proposals?: readonly TaskProposal[];
    readonly triageItems?: readonly TaskTriageItem[];
    readonly inboxItems?: readonly TaskInboxItem[];
    readonly pendingApprovals?: readonly TaskPendingApproval[];
    readonly viewerHandle?: string;
    readonly nowMs?: number;
    readonly sla?: TaskSlaThresholds;
    readonly unblocksMap?: ReadonlyMap<string, number>;
    readonly byId?: ReadonlyMap<string, TaskRow>;
  } = {},
): NeedsYouBuckets {
  const byId = opts.byId ?? buildTaskIndex(tasks);
  const unblocksMap = opts.unblocksMap ?? computeTransitiveUnblocksMap(tasks);
  const nowMs = opts.nowMs ?? Date.now();
  const decision: NeedsYouEntry[] = [];
  const review: NeedsYouEntry[] = [];
  const triage: NeedsYouEntry[] = [];
  const stalled: NeedsYouEntry[] = [];

  const uniqueApprovals: TaskPendingApproval[] = [];
  const seenApprovalIds = new Set<string>();
  const approvalsByTask = new Map<string, TaskPendingApproval[]>();
  const attachedApprovalIds = new Set<string>();
  for (const ap of opts.pendingApprovals ?? []) {
    if (ap.status !== 'pending' || seenApprovalIds.has(ap.id)) continue;
    seenApprovalIds.add(ap.id);
    uniqueApprovals.push(ap);
    if (ap.task_id) {
      const list = approvalsByTask.get(ap.task_id);
      if (list) list.push(ap);
      else approvalsByTask.set(ap.task_id, [ap]);
    }
  }

  for (const task of tasks) {
    const ub = unblocksMap.get(task.id) ?? task.unblocks_count ?? 0;
    let att = resolveTaskAttention(task, {
      ...(opts.viewerHandle ? { viewerHandle: opts.viewerHandle } : {}),
      ...(opts.nowMs !== undefined ? { nowMs: opts.nowMs } : {}),
      ...(opts.sla ? { sla: opts.sla } : {}),
      unblocksCount: ub,
    });
    const taskEligible = !isTerminalStatus(task.status)
      && !task.tags.some((t) => t.toLowerCase() === 'superseded')
      && !(typeof task.deferred_until_ms === 'number' && task.deferred_until_ms > nowMs);
    const linked = taskEligible ? approvalsByTask.get(task.id) : undefined;
    if (linked && linked.length > 0 && (!att || att.reason === 'stalled')) {
      const first = linked[0]!;
      const label = isNetTaskApproval(first) ? 'Network access' : 'Tool access';
      const subj = taskApprovalSubject(first);
      const minSince = linked.reduce(
        (acc, a) => (a.updated_ms > 0 && (acc === 0 || a.updated_ms < acc) ? a.updated_ms : acc),
        0,
      );
      att = frz({
        reason: 'decision',
        ask: first.reason ? `${label}: ${subj} \u2014 ${first.reason}` : `${label}: ${subj}`,
        unblocks_count: ub,
        since_ms: minSince || stageEnteredMs(task),
        inline_actions: frz(['allow_once', 'allow_session', 'deny']),
      });
    } else if (
      (!linked || linked.length === 0)
      && opts.pendingApprovals !== undefined
      && isApprovalOnlyAttention(att)
      && !task.decision
      && task.status !== 'needs_decision'
    ) {
      att = null;
    }
    if (!att) continue;
    let attached: readonly TaskPendingApproval[] | undefined;
    if (linked && linked.length > 0 && att.reason === 'decision') {
      attached = frz([...linked]);
      for (const ap of linked) attachedApprovalIds.add(ap.id);
    }
    const { parentId, parentTitle, rootId, rootTitle } = resolveTrailAndRoot(task, byId);
    const entry: NeedsYouTaskEntry = frz({
      kind: 'task',
      key: `task:${task.id}`,
      reason: att.reason,
      task,
      attention: att,
      parentId,
      parentTitle,
      rootId,
      rootTitle,
      unresolvedPrereqs: unresolvedPrereqsOf(task, byId),
      primaryArea: primaryAreaOfTask(task),
      unblocksCount: att.unblocks_count > 0 ? att.unblocks_count : ub,
      priority: task.priority,
      sinceMs: att.since_ms || stageEnteredMs(task),
      ...(attached ? { pendingApprovals: attached } : {}),
    });
    if (att.reason === 'decision') decision.push(entry);
    else if (att.reason === 'review') review.push(entry);
    else if (att.reason === 'triage') triage.push(entry);
    else stalled.push(entry);
  }

  for (const proposal of opts.proposals ?? []) {
    triage.push(frz({
      kind: 'proposal',
      key: `proposal:${proposal.id}`,
      reason: 'triage',
      proposal,
      unblocksCount: 0,
      priority: 2,
      sinceMs: proposal.updated_at,
    }));
  }

  for (const item of opts.triageItems ?? []) {
    triage.push(frz({
      kind: 'triage',
      key: `triage:${item.id}`,
      reason: 'triage',
      item,
      unblocksCount: 0,
      priority: item.priority,
      sinceMs: item.updated_at,
    }));
  }

  for (const ap of uniqueApprovals) {
    if (attachedApprovalIds.has(ap.id)) continue;
    const subj = taskApprovalSubject(ap);
    const item: TaskInboxItem = frz({
      id: ap.id,
      reason: 'decision',
      kind: TASKS_TOOL_ACCESS_KIND,
      title: `${isNetTaskApproval(ap) ? 'Network access' : 'Tool access'}: ${subj}`,
      ask: ap.reason || subj,
      options: frz([]),
      requester: ap.agent,
      since_ms: ap.updated_ms,
      one_way: false,
    });
    decision.push(frz({
      kind: 'inbox',
      key: `inbox:${ap.id}`,
      reason: 'decision',
      item,
      approval: ap,
      unblocksCount: 0,
      priority: 1,
      sinceMs: ap.updated_ms,
    }));
  }

  for (const item of opts.inboxItems ?? []) {
    if (seenApprovalIds.has(item.id)) continue;
    const entry: NeedsYouInboxEntry = frz({
      kind: 'inbox',
      key: `inbox:${item.id}`,
      reason: item.reason,
      item,
      unblocksCount: 0,
      priority: 1,
      sinceMs: item.since_ms,
    });
    if (item.reason === 'review') review.push(entry);
    else decision.push(entry);
  }

  return finalizeBuckets(decision, review, triage, stalled);
}

function matchesPeerMeta(
  reason: AttentionReason,
  areas: readonly string[],
  extraTags: readonly string[],
  hayParts: readonly string[],
  filter: TaskFilterInput,
): boolean {
  const wantStatus = filter.status.trim().toLowerCase();
  if (wantStatus && wantStatus !== 'all') return false;
  const ft = parseTaskFilterTokens(filter.filter);
  if (ft.owner || ft.role || ft.batch || ft.stage) return false;
  if (ft.reasons.length > 0 && !ft.reasons.includes(reason)) return false;
  const scope = filter.scope.trim().toLowerCase();
  if (scope && scope !== 'all') {
    if (scope === 'waiting:me') {
      if (reason !== 'decision' && reason !== 'review') return false;
    } else if (scope.startsWith('channel:') || scope.startsWith('tag:')) {
      return false;
    } else {
      const wantArea = scope.startsWith('area:') ? scope.slice(5).trim() : scope;
      if (!areas.includes(wantArea)) return false;
    }
  }
  const rawQ = filter.q.trim().toLowerCase();
  if (!rawQ) return true;
  const hay = hayParts.join('\n').toLowerCase();
  const tagSet = new Set(['attention', 'needs_you', `reason:${reason}`, ...extraTags, ...areas.map((a) => `area:${a}`)]);
  for (const tok of rawQ.split(/\s+/).filter(Boolean)) {
    if (tok === '#') continue;
    if (tok.startsWith('#') && isSearchTagBody(tok.slice(1))) {
      if (!tagSet.has(tok.slice(1))) return false;
      continue;
    }
    if (tok.startsWith('reason:')) {
      if (tok.slice(7) !== reason) return false;
      continue;
    }
    if (tok.startsWith('area:')) {
      if (!areas.includes(tok.slice(5))) return false;
      continue;
    }
    if (tok.startsWith('status:') || tok.startsWith('owner:') || tok.startsWith('role:') || tok.startsWith('batch:') || tok.startsWith('channel:') || tok.startsWith('waiting:')) {
      return false;
    }
    if (!hay.includes(tok)) return false;
  }
  return true;
}

export function filterNeedsYou(
  buckets: NeedsYouBuckets,
  filter: TaskFilterInput,
  viewerHandle?: string,
  batchByTask?: ReadonlyMap<string, { readonly id: string; readonly phase: string; readonly tier: string | null }>,
): NeedsYouBuckets {
  if (!hasNarrowingTaskFilter(filter)) return buckets;
  const keep = (e: NeedsYouEntry): boolean => {
    if (e.kind === 'task') {
      if (matchesTaskFilter(e.task, filter, viewerHandle, {
        attention: e.attention,
        ...(batchByTask ? { batchId: batchByTask.get(e.task.id)?.id ?? e.task.change?.batch_id ?? null } : {}),
      })) {
        return true;
      }
      if (e.pendingApprovals && e.pendingApprovals.length > 0) {
        const areas = extractTaskAreas(e.task);
        return e.pendingApprovals.some((ap) => matchesPeerMeta(
          'decision',
          areas,
          [TASKS_TOOL_ACCESS_KIND, ...(isNetTaskApproval(ap) ? ['net'] : [])],
          [ap.id, taskApprovalSubject(ap), ap.domain ?? '', ap.target ?? '', ap.tool ?? '', ap.command ?? '', ap.reason, ap.agent, e.task.id, e.task.title],
          filter,
        ));
      }
      return false;
    }
    if (e.kind === 'proposal') {
      const p = e.proposal;
      const areas = p.area ? [p.area.toLowerCase()] : [];
      return matchesPeerMeta('triage', areas, ['proposal'], [p.id, p.title, p.area ?? '', p.rule, ...p.members.map((m) => m.title ?? m.id)], filter);
    }
    if (e.kind === 'triage') {
      const tr = e.item;
      const tc = tr.context;
      return matchesPeerMeta(
        'triage',
        tr.areas.map((a) => a.toLowerCase()),
        [tr.kind.toLowerCase()],
        [
          tr.id, tr.title, tr.ask, tr.source, tr.kind, tr.author ?? '',
          tc?.headline ?? '', tc?.summary ?? '', tc?.kind_label ?? '', tc?.source_label ?? '',
          tc?.rule_id ?? '', tc?.rule_label ?? '', tc?.why_it_matters ?? '',
          tc?.recommendation ?? '', tc?.downsides ?? '', tc?.caveat ?? '', tc?.scope_label ?? '', tc?.detail ?? '',
          ...(tc?.file_scopes ?? []),
          ...(tc?.related_tasks.flatMap((rt) => [rt.id, rt.title ?? '']) ?? []),
          ...(tc?.findings.flatMap((f) => [f.summary, f.detail ?? '']) ?? []),
        ],
        filter,
      );
    }
    const ib = e.item;
    const ap = e.approval;
    return matchesPeerMeta(
      ib.reason,
      [],
      [ib.kind.toLowerCase(), ...(ap && isNetTaskApproval(ap) ? ['net'] : [])],
      [
        ib.id, ib.title, ib.ask, ib.kind, ib.requester,
        ...(ap ? [ap.domain ?? '', ap.target ?? '', ap.tool ?? '', ap.command ?? '', ap.task_id ?? '', ap.task_title ?? ''] : []),
      ],
      filter,
    );
  };
  return finalizeBuckets(
    buckets.decision.filter(keep),
    buckets.review.filter(keep),
    buckets.triage.filter(keep),
    buckets.stalled.filter(keep),
  );
}

export function collectScopeFacets(tasks: readonly TaskRow[], maxPills = 4): readonly ScopeFacetPill[] {
  const counts = new Map<string, { label: string; count: number }>();
  for (const t of tasks) {
    if (isTerminalStatus(t.status)) continue;
    for (const area of extractTaskAreas(t)) {
      const id = `area:${area}`;
      const prev = counts.get(id);
      counts.set(id, { label: area, count: (prev?.count ?? 0) + 1 });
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
  return frz(
    [...counts.entries()]
      .sort((a, b) => b[1].count - a[1].count || a[1].label.localeCompare(b[1].label))
      .slice(0, maxPills)
      .map(([id, meta]) => frz({ id, label: meta.label, count: meta.count })),
  );
}

type StatusShortcutVisibility = 'always' | 'nonempty' | 'active';

const STATUS_SHORTCUT_SPECS: readonly (readonly [TaskStatus, string, IconName | undefined, StatusShortcutVisibility])[] = [
  ['in_progress', 'In progress', 'bot', 'always'],
  ['in_review', 'In review', 'eye', 'always'],
  ['approved', 'Approved', 'check', 'nonempty'],
  ['blocked', 'Blocked tasks', 'alert-triangle', 'always'],
  ['todo', 'Todo', 'square', 'nonempty'],
  ['done', 'Done', 'check-circle', 'always'],
  ['needs_decision', 'Needs decision', 'alert-circle', 'active'],
  ['cancelled', 'Cancelled', undefined, 'nonempty'],
  ['archived', 'Archived', undefined, 'nonempty'],
];

function makeShortcut(id: string, label: string, active: boolean, count: number, icon?: IconName): TaskFilterShortcut {
  return frz({
    id,
    label,
    ...(icon ? { icon } : {}),
    active,
    ...(count > 0 ? { count } : {}),
  });
}

/** Builds `<imp-filter-box>` / page-search shortcut descriptors with live counts for `tasks.board`. */
export function buildTaskFilterShortcuts(
  tasks: readonly TaskRow[],
  needsYou: NeedsYouBuckets,
  state: TaskFilterState,
  opts: { readonly completedWorkstreamCount?: number; readonly stageCounts?: StageCounts | null } = {},
): readonly TaskFilterShortcut[] {
  const statusCounts = new Map<TaskStatus, number>();
  let openCount = 0;
  for (const t of tasks) {
    statusCounts.set(t.status, (statusCounts.get(t.status) ?? 0) + 1);
    if (!isTerminalStatus(t.status)) openCount += 1;
  }
  const activeScope = state.scope.trim().toLowerCase();
  const activeStatus = state.status.trim().toLowerCase();
  const ft = parseTaskFilterTokens(state.filter);

  const out: TaskFilterShortcut[] = [
    makeShortcut('needs_you', 'Needs You', ft.needsYou, needsYou.total, 'inbox'),
    makeShortcut('scope:waiting:me', 'Waiting on me', activeScope === 'waiting:me', needsYou.counts.decision + needsYou.counts.review, 'hourglass'),
  ];
  for (const r of ATTENTION_REASONS) {
    const meta = ATTENTION_BUCKET_META[r];
    const count = needsYou.counts[r];
    const active = ft.reasons.includes(r);
    if (active || count > 0) {
      out.push(makeShortcut(`reason:${r}`, meta.shortLabel, active, count, meta.icon));
    }
  }
  if (state.tab === 'explore' || ft.completed) {
    out.push(makeShortcut('completed', 'Show completed', ft.completed, opts.completedWorkstreamCount ?? 0, 'check-circle'));
  }

  let sawActiveStatus = !activeStatus;
  for (const [st, label, icon, vis] of STATUS_SHORTCUT_SPECS) {
    const loaded = statusCounts.get(st) ?? 0;
    const count = loaded === 0 && opts.stageCounts && (st === 'done' || st === 'cancelled')
      ? (opts.stageCounts[st] ?? 0)
      : loaded;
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
    const active = activeScope === f.id || (f.id.startsWith('area:') && activeScope === f.id.slice(5));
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

  return frz(out);
}

/** Applies a single shortcut toggle onto canonical `tab`/`scope`/`status`/`filter`/`q` state. */
export function applyTaskFilterShortcutToggle(
  state: TaskFilterState,
  id: string,
  active: boolean,
): TaskFilterState {
  const ft = parseTaskFilterTokens(state.filter);
  if (id === 'needs_you' || id === 'attention') {
    const nextFilter = serializeTaskFilterTokens({
      ...ft,
      needsYou: active,
      ...(active ? { stage: '' } : {}),
    });
    return frz(
      active
        ? { ...state, status: '', filter: nextFilter }
        : { ...state, filter: nextFilter },
    );
  }
  if (id.startsWith('reason:')) {
    const r = normalizeAttentionReason(id.slice(7));
    if (!r) return state;
    const set = new Set(ft.reasons);
    if (active) set.add(r);
    else set.delete(r);
    return frz({
      ...state,
      ...(active ? { status: '' } : {}),
      filter: serializeTaskFilterTokens({ ...ft, reasons: [...set], ...(active ? { stage: '' } : {}) }),
    });
  }
  if (id === 'completed') {
    return frz({ ...state, filter: serializeTaskFilterTokens({ ...ft, completed: active }) });
  }
  if (id.startsWith('owner:')) {
    const val = id.slice(6).trim().toLowerCase();
    return frz({
      ...state,
      filter: serializeTaskFilterTokens({ ...ft, owner: active ? val : (ft.owner === val ? '' : ft.owner), ...(active ? { role: '' } : {}) }),
    });
  }
  if (id.startsWith('role:')) {
    const val = id.slice(5).trim().toLowerCase();
    return frz({
      ...state,
      filter: serializeTaskFilterTokens({ ...ft, role: active ? val : (ft.role === val ? '' : ft.role), ...(active ? { owner: '' } : {}) }),
    });
  }
  if (id.startsWith('scope:')) {
    const val = id.slice(6).trim().toLowerCase();
    if (!val) return state;
    const cur = state.scope.trim().toLowerCase();
    const same = cur === val || (val.startsWith('area:') && cur === val.slice(5));
    return frz(
      active
        ? { ...state, scope: val }
        : { ...state, scope: same ? '' : state.scope },
    );
  }
  if (id.startsWith('status:')) {
    const val = id.slice(7).trim().toLowerCase();
    if (!val) return state;
    return frz(
      active
        ? { ...state, status: val, filter: serializeTaskFilterTokens({ ...ft, stage: '' }) }
        : { ...state, status: state.status.trim().toLowerCase() === val ? '' : state.status },
    );
  }
  return state;
}

// ---------------------------------------------------------------------------
// Keyed DOM reconciliation & shared-scroller multi-section virtualization.
// ---------------------------------------------------------------------------

/** Total rendered-row threshold above which `tasks.board` virtualizes list sections. */
export const TASKS_VIRTUAL_THRESHOLD = 30;
/** Extra rows mounted before and after the visible window in each active virtual section. */
export const TASKS_VIRTUAL_OVERSCAN = 3;

const FALLBACK_VIEWPORT_PX = 720;
const EST_SECTION_CHROME_PX = 36;
const EST_NESTED_HEAD_PX = 64;
const MAX_SYNC_PASSES = 4;
const DEFAULT_GAP_PX: Readonly<Record<TasksVirtualGap, number>> = frz({
  sm: 4,
  md: 8,
  lg: 12,
});







const taskElSeq = new WeakMap<Element, number>();
let nextTaskElSeq = 1;
function taskElKey(el: Element): number {
  let id = taskElSeq.get(el);
  if (id === undefined) {
    id = nextTaskElSeq++;
    taskElSeq.set(el, id);
  }
  return id;
}

/** Reconciles element-only children in place via `reconcileKeyed` (LIS + `moveBefore`, zero wipe). */
export function reconcileTaskElements(parent: HTMLElement, desired: readonly HTMLElement[]): void {
  if (desired.length === 0) {
    if (parent.childNodes.length > 0) parent.replaceChildren();
    return;
  }
  const cur = parent.children;
  if (cur.length === desired.length) {
    let same = true;
    for (let i = 0; i < desired.length; i += 1) {
      if (cur[i] !== desired[i]) {
        same = false;
        break;
      }
    }
    if (same) return;
  }
  reconcileKeyed(parent, desired, taskElKey, (el) => el);
}

/** Returns `true` when `el` is hidden or nested inside a closed `<details>` below `root`. */
export function isTaskNodeHidden(el: HTMLElement, root: HTMLElement): boolean {
  let cur: HTMLElement | null = el;
  while (cur && cur !== root) {
    if (cur.hidden || cur.hasAttribute('hidden')) return true;
    const parent: HTMLElement | null = cur.parentElement;
    if (parent && parent.tagName.toUpperCase() === 'DETAILS' && cur.tagName.toUpperCase() !== 'SUMMARY') {
      if (!(parent as HTMLDetailsElement).open) return true;
    }
    cur = parent;
  }
  return false;
}

function hasHiddenAncestor(el: HTMLElement): boolean {
  let cur: HTMLElement | null = el;
  while (cur) {
    if (cur.hidden || cur.hasAttribute('hidden')) return true;
    cur = cur.parentElement;
  }
  return false;
}

function clearVirtualRowAttrs(el: HTMLElement): void {
  if (el.dataset['vlast'] !== undefined) delete el.dataset['vlast'];
  if (el.dataset['vpinned'] !== undefined) {
    delete el.dataset['vpinned'];
    el.style.removeProperty('inset-block-start');
  }
}

interface MountedVirtualRow {
  el: HTMLElement;
  idx: number;
  renderGen: number;
  isLast: boolean;
  isPinned: boolean;
  pinnedTop: number;
}

interface VirtualSectionState {
  readonly id: string;
  readonly el: HTMLDivElement;
  readonly lead: HTMLDivElement;
  readonly trail: HTMLDivElement;
  ac: AbortController;
  virt: Virtualizer;
  items: readonly unknown[];
  keys: string[];
  render: (item: unknown, index: number) => HTMLElement;
  estimateSize: number;
  gap: TasksVirtualGap;
  overscan: number;
  parentSectionId: string | null;
  parentItemKey: string | null;
  depth: number;
  order: number;
  specGen: number;
  dirty: boolean;
  winStart: number;
  winEnd: number;
  lastPinned: string | null;
  leadPx: number;
  trailPx: number;
  lastTop: number;
  mounted: Map<string, MountedVirtualRow>;
}

/**
 * Coordinates one or more `createVirtualizer` list sections sharing a single bounded scroller
 * (preserving semantic section/bucket/details/workstream wrappers and zero nested scrollbars).
 * Reuses `createVirtualizer.attach` for the single passive scroll + resize observer, pauses while
 * inactive or 0-sized, and disconnects cleanly on `signal` abort.
 */
export function createTasksVirtualHost(opts: TasksVirtualHostOptions): TasksVirtualHost {
  const { scroller, onMount, onUnmount, onReveal, onWidthChange } = opts;
  const doc = scroller.ownerDocument;
  const hostAc = new AbortController();
  const sig = AbortSignal.any([opts.signal, hostAc.signal]);
  const sections = new Map<string, VirtualSectionState>();
  const seenInPass = new Set<string>();
  const gapCache = new Map<TasksVirtualGap, number>();
  const pendingRemeasure = new Map<string, Set<string>>();
  const pinnedBySection = new Map<string, string>();

  let active = opts.isActive ? opts.isActive() : true;
  let disposed = false;
  let inPass = false;
  let syncing = false;
  let suppressAttachNotify = false;
  let renderGen = 0;
  let nextOrder = 0;
  let paneHidden = false;
  let needsMeasure = false;
  let lastWidth = 0;
  let lastVp = 0;
  let lastSyncedScrollTop = -1;
  let expectedScrollTop: number | null = null;
  let savedScrollTop = 0;
  let savedAnchors: readonly TasksVirtualAnchor[] = [];
  let attachAc: AbortController | null = null;
  let detachProbe: (() => void) | null = null;

  const checkHidden = (): boolean => {
    if (!active || (opts.isActive && !opts.isActive())) return true;
    if (doc.visibilityState === 'hidden') return true;
    if (hasHiddenAncestor(scroller)) return true;
    if (typeof scroller.clientHeight === 'number' && scroller.clientHeight <= 0) return true;
    if (typeof scroller.clientWidth === 'number' && scroller.clientWidth <= 0) return true;
    return false;
  };

  const canMeasureLayout = (): boolean =>
    !checkHidden()
    && typeof scroller.clientHeight === 'number'
    && scroller.clientHeight > 0
    && typeof scroller.getBoundingClientRect === 'function';

  const readClientWidth = (): number =>
    typeof scroller.clientWidth === 'number' && scroller.clientWidth > 0 ? scroller.clientWidth : 0;

  const readViewportHeight = (): number =>
    typeof scroller.clientHeight === 'number' && scroller.clientHeight > 0
      ? scroller.clientHeight
      : (lastVp > 0 ? lastVp : FALLBACK_VIEWPORT_PX);

  const readScrollerTop = (): number =>
    scroller.getBoundingClientRect().top + (typeof scroller.clientTop === 'number' ? scroller.clientTop : 0);

  const readScrollPadTop = (): number => {
    const gcs = doc.defaultView?.getComputedStyle;
    if (typeof gcs !== 'function') return 0;
    const raw = parseFloat(gcs.call(doc.defaultView, scroller).scrollPaddingTop || '0');
    return Number.isFinite(raw) && raw > 0 ? raw : 0;
  };

  const readScrollPadBottom = (): number => {
    const gcs = doc.defaultView?.getComputedStyle;
    if (typeof gcs !== 'function') return 0;
    const raw = parseFloat(gcs.call(doc.defaultView, scroller).scrollPaddingBottom || '0');
    return Number.isFinite(raw) && raw > 0 ? raw : 0;
  };

  const setSpacer = (sec: VirtualSectionState, leadPx: number, trailPx: number): void => {
    const l = Math.max(0, Math.round(leadPx * 100) / 100);
    const t = Math.max(0, Math.round(trailPx * 100) / 100);
    if (Math.abs(l - sec.leadPx) >= 0.25) {
      sec.leadPx = l;
      sec.lead.style.setProperty('block-size', `${l}px`);
    }
    if (Math.abs(t - sec.trailPx) >= 0.25) {
      sec.trailPx = t;
      sec.trail.style.setProperty('block-size', `${t}px`);
    }
  };

  const setScrollTop = (next: number): void => {
    const clamped = Math.max(0, next);
    const cur = scroller.scrollTop ?? 0;
    if (Math.abs(cur - clamped) < 0.5) return;
    expectedScrollTop = clamped;
    scroller.scrollTop = clamped;
    expectedScrollTop = scroller.scrollTop ?? clamped;
  };

  const makeVirt = (
    keysRef: () => readonly string[],
    count: number,
    estimateSize: number,
    overscan: number,
    pinnedKey: string | null,
    secSig: AbortSignal,
  ): Virtualizer =>
    createVirtualizer({
      count,
      estimateSize,
      keyFor: (i) => keysRef()[i] ?? String(i),
      overscan,
      pinnedKey,
      signal: secSig,
    });

  const resetSectionVirt = (sec: VirtualSectionState): void => {
    const pk = pinnedBySection.get(sec.id) ?? null;
    sec.ac.abort();
    sec.ac = new AbortController();
    sec.virt = makeVirt(
      () => sec.keys,
      sec.keys.length,
      sec.estimateSize,
      sec.overscan,
      pk,
      AbortSignal.any([sig, sec.ac.signal]),
    );
    sec.winStart = -1;
    sec.winEnd = -1;
  };

  const flagRemeasure = (sectionId: string, key: string): void => {
    let set = pendingRemeasure.get(sectionId);
    if (!set) {
      set = new Set();
      pendingRemeasure.set(sectionId, set);
    }
    set.add(key);
  };

  const destroyChildrenOf = (parentId: string, parentItemKey?: string): void => {
    const doomed: string[] = [];
    for (const sec of sections.values()) {
      if (sec.parentSectionId === parentId && (parentItemKey === undefined || sec.parentItemKey === parentItemKey)) {
        doomed.push(sec.id);
      }
    }
    for (const id of doomed) destroySection(id);
  };

  const destroySection = (id: string): void => {
    const sec = sections.get(id);
    if (!sec) return;
    destroyChildrenOf(id);
    for (const row of sec.mounted.values()) {
      const pe = row.el.parentElement;
      if (pe === sec.el || !pe?.classList.contains('imp-tasks-vlist')) {
        clearVirtualRowAttrs(row.el);
      }
      onUnmount?.(row.el);
    }
    sec.mounted.clear();
    pendingRemeasure.delete(id);
    sec.ac.abort();
    sections.delete(id);
  };

  const getGapPx = (sec: VirtualSectionState, el: HTMLElement, isLast: boolean, isPinned: boolean): number => {
    const cached = gapCache.get(sec.gap);
    if (cached !== undefined) return cached;
    if (!isLast && !isPinned) {
      const gcs = doc.defaultView?.getComputedStyle;
      if (typeof gcs === 'function') {
        const raw = parseFloat(gcs.call(doc.defaultView, el).marginBottom || '');
        if (Number.isFinite(raw) && raw >= 0) {
          gapCache.set(sec.gap, raw);
          return raw;
        }
      }
    }
    return DEFAULT_GAP_PX[sec.gap];
  };

  const readRowHeight = (el: HTMLElement): number => {
    if (typeof el.getBoundingClientRect === 'function') {
      const h = el.getBoundingClientRect().height;
      return Number.isFinite(h) ? h : 0;
    }
    const oh = el.offsetHeight;
    return typeof oh === 'number' && Number.isFinite(oh) ? oh : 0;
  };

  const syncPinnedTop = (sec: VirtualSectionState, row: MountedVirtualRow): void => {
    const top = Math.max(0, Math.round(sec.virt.offsetOf(row.idx) * 100) / 100);
    if (Math.abs(top - row.pinnedTop) >= 0.25) {
      row.pinnedTop = top;
      row.el.style.setProperty('inset-block-start', `${top}px`);
    }
  };

  const syncSectionSpacers = (sec: VirtualSectionState): void => {
    const tot = sec.virt.totalSize;
    if (sec.winStart < 0 || sec.winEnd <= sec.winStart) {
      setSpacer(sec, tot, 0);
    } else {
      const before = sec.virt.offsetOf(sec.winStart);
      const after = Math.max(0, tot - sec.virt.offsetOf(sec.winEnd));
      setSpacer(sec, before, after);
    }
    for (const row of sec.mounted.values()) {
      if (row.isPinned) syncPinnedTop(sec, row);
    }
  };

  const computeWindow = (
    sec: VirtualSectionState,
    secTop: number,
    scrollTop: number,
    vp: number,
    closed: boolean,
  ): { start: number; end: number; before: number; after: number; pinnedIdx: number } => {
    const n = sec.keys.length;
    const tot = sec.virt.totalSize;
    if (n === 0 || closed) {
      return { start: 0, end: 0, before: 0, after: 0, pinnedIdx: -1 };
    }
    const pk = pinnedBySection.get(sec.id) ?? null;
    if (sec.virt.pinnedKey !== pk) sec.virt.setPinnedKey(pk);
    const relTop = scrollTop - secTop;
    const relBot = relTop + vp;
    const margin = sec.overscan * sec.estimateSize;
    if (relBot + margin <= 0 || relTop - margin >= tot) {
      const pi = pk !== null ? sec.virt.indexOfKey(pk) : -1;
      return { start: 0, end: 0, before: tot, after: 0, pinnedIdx: pi };
    }
    const visStart = Math.max(0, Math.min(tot, relTop));
    const visEnd = Math.max(visStart, Math.min(tot, relBot));
    sec.virt.setViewport(visStart, visEnd - visStart);
    const r = sec.virt.range();
    const pi = pk !== null ? sec.virt.indexOfKey(pk) : -1;
    const offPinned = pi >= 0 && (pi < r.startIndex || pi >= r.endIndex) ? pi : -1;
    return {
      start: r.startIndex,
      end: r.endIndex,
      before: r.offsetBefore,
      after: r.offsetAfter,
      pinnedIdx: offPinned,
    };
  };

  interface MeasureTarget {
    readonly sec: VirtualSectionState;
    readonly key: string;
    readonly row: MountedVirtualRow;
  }

  const paintSection = (
    sec: VirtualSectionState,
    secTop: number,
    scrollTop: number,
    vp: number,
    closed: boolean,
    useLayout: boolean,
    measureLeaving: boolean,
    fresh: MeasureTarget[],
  ): void => {
    sec.lastTop = secTop;
    const win = computeWindow(sec, secTop, scrollTop, vp, closed);
    const pk = win.pinnedIdx >= 0 ? (sec.keys[win.pinnedIdx] ?? null) : null;
    if (!sec.dirty && win.start === sec.winStart && win.end === sec.winEnd && pk === sec.lastPinned) {
      setSpacer(sec, win.before, win.after);
      if (pk !== null) {
        const pr = sec.mounted.get(pk);
        if (pr && pr.isPinned) syncPinnedTop(sec, pr);
      }
      return;
    }

    const wantIndices: number[] = [];
    const keep = new Set<string>();
    if (win.pinnedIdx >= 0 && win.pinnedIdx < win.start) {
      wantIndices.push(win.pinnedIdx);
      keep.add(sec.keys[win.pinnedIdx]!);
    }
    for (let i = win.start; i < win.end; i += 1) {
      const k = sec.keys[i]!;
      if (!keep.has(k)) {
        keep.add(k);
        wantIndices.push(i);
      }
    }
    if (win.pinnedIdx >= 0 && win.pinnedIdx >= win.end) {
      const k = sec.keys[win.pinnedIdx]!;
      if (!keep.has(k)) {
        keep.add(k);
        wantIndices.push(win.pinnedIdx);
      }
    }

    // Measure rows leaving the window before detaching so spacers replace their exact in-flow height
    // (no scrollTop adjustment: the leaving row already occupied `nextSize` in the DOM).
    let beforePx = win.before;
    let afterPx = win.after;
    if (measureLeaving && useLayout && !closed && sec.mounted.size > 0) {
      let changed = false;
      for (const [k, row] of sec.mounted) {
        if (keep.has(k) && k !== pk) continue;
        const idx = sec.virt.indexOfKey(k);
        if (idx < 0) continue;
        const h = readRowHeight(row.el);
        if (!(h > 0)) continue;
        const nextSize = h + (row.isLast ? 0 : getGapPx(sec, row.el, row.isLast, row.isPinned));
        if (Math.abs(nextSize - sec.virt.sizeOf(idx)) >= 0.5) {
          sec.virt.measureIndex(idx, nextSize);
          changed = true;
        }
      }
      if (changed) {
        const tot = sec.virt.totalSize;
        if (win.end <= win.start) {
          beforePx = tot;
          afterPx = 0;
        } else {
          beforePx = sec.virt.offsetOf(win.start);
          afterPx = Math.max(0, tot - sec.virt.offsetOf(win.end));
        }
        if (sec.parentSectionId && sec.parentItemKey) {
          flagRemeasure(sec.parentSectionId, sec.parentItemKey);
        }
      }
    }

    const desired: HTMLElement[] = [sec.lead];
    const newlyMounted: HTMLElement[] = [];
    const lastIdx = sec.keys.length - 1;
    const prevMounted = sec.mounted;
    const nextMounted = new Map<string, MountedVirtualRow>();
    const replacedEls: HTMLElement[] = [];

    for (const idx of wantIndices) {
      const k = sec.keys[idx]!;
      const isPinned = idx === win.pinnedIdx;
      const isLast = idx === lastIdx;
      const prev = prevMounted.get(k);
      let el: HTMLElement;
      let isFresh = false;
      if (prev && !sec.dirty && prev.renderGen === sec.specGen) {
        el = prev.el;
      } else {
        el = sec.render(sec.items[idx], idx);
        isFresh = true;
        if (prev && prev.el !== el) {
          replacedEls.push(prev.el);
          newlyMounted.push(el);
        } else if (!prev) {
          newlyMounted.push(el);
        }
      }
      if (isLast) {
        if (el.dataset['vlast'] !== 'true') el.dataset['vlast'] = 'true';
      } else if (el.dataset['vlast'] !== undefined) {
        delete el.dataset['vlast'];
      }
      let pinnedTop = prev?.isPinned && prev.el === el ? prev.pinnedTop : -1;
      if (isPinned) {
        if (el.dataset['vpinned'] !== 'true') el.dataset['vpinned'] = 'true';
        const top = Math.max(0, Math.round(sec.virt.offsetOf(idx) * 100) / 100);
        if (Math.abs(top - pinnedTop) >= 0.25) {
          pinnedTop = top;
          el.style.setProperty('inset-block-start', `${top}px`);
        }
      } else {
        if (el.dataset['vpinned'] !== undefined) {
          delete el.dataset['vpinned'];
          el.style.removeProperty('inset-block-start');
        }
        pinnedTop = -1;
      }
      const row: MountedVirtualRow = { el, idx, renderGen: sec.specGen, isLast, isPinned, pinnedTop };
      nextMounted.set(k, row);
      if (isFresh || (prev && prev.isLast !== isLast)) {
        fresh.push({ sec, key: k, row });
      }
      desired.push(el);
    }
    desired.push(sec.trail);

    reconcileTaskElements(sec.el, desired);
    setSpacer(sec, beforePx, afterPx);

    for (const [k, row] of prevMounted) {
      if (keep.has(k)) continue;
      destroyChildrenOf(sec.id, k);
      const pe = row.el.parentElement;
      if (!pe || pe === sec.el || !pe.classList.contains('imp-tasks-vlist')) {
        clearVirtualRowAttrs(row.el);
      }
      onUnmount?.(row.el);
    }
    for (const oldEl of replacedEls) {
      clearVirtualRowAttrs(oldEl);
      onUnmount?.(oldEl);
    }

    sec.mounted = nextMounted;
    sec.winStart = win.start;
    sec.winEnd = win.end;
    sec.lastPinned = pk;
    sec.dirty = false;

    for (const el of newlyMounted) onMount?.(el);
  };

  const sectionsAtDepth = (depth: number): VirtualSectionState[] => {
    const out: VirtualSectionState[] = [];
    for (const sec of sections.values()) {
      if (sec.depth === depth) out.push(sec);
    }
    if (out.length > 1) out.sort((a, b) => a.order - b.order);
    return out;
  };

  const paintAndMeasure = (
    adjustScroll: boolean,
    measureAll: boolean,
    measureLeaving = false,
    overrideScrollTop?: number,
    forceEstimated = false,
  ): void => {
    if (disposed || sig.aborted || syncing || sections.size === 0) return;
    syncing = true;
    try {
      let needAll = measureAll;
      let checkLeave = measureLeaving;
      for (let pass = 0; pass < MAX_SYNC_PASSES; pass += 1) {
        const useLayout = !forceEstimated && canMeasureLayout();
        const scrollTop = overrideScrollTop !== undefined ? overrideScrollTop : (scroller.scrollTop ?? 0);
        const vp = forceEstimated ? (lastVp > 0 ? lastVp : FALLBACK_VIEWPORT_PX) : readViewportHeight();
        const scTop = useLayout ? readScrollerTop() : 0;
        const fresh: MeasureTarget[] = [];
        let estCursor = 0;
        let recheckTops = false;

        for (let depth = 0; depth < 6; depth += 1) {
          const level = sectionsAtDepth(depth);
          if (level.length === 0) break;
          const closedFlags = new Array<boolean>(level.length);
          const tops = new Array<number>(level.length);
          for (let i = 0; i < level.length; i += 1) {
            const sec = level[i]!;
            const closed = isTaskNodeHidden(sec.el, scroller);
            closedFlags[i] = closed;
            if (closed) {
              tops[i] = 0;
            } else if (useLayout) {
              tops[i] = sec.el.getBoundingClientRect().top - scTop + scrollTop;
            } else if (depth === 0) {
              tops[i] = estCursor;
              estCursor += sec.virt.totalSize + EST_SECTION_CHROME_PX;
            } else {
              const parent = sec.parentSectionId ? sections.get(sec.parentSectionId) : undefined;
              const pIdx = parent && sec.parentItemKey ? parent.virt.indexOfKey(sec.parentItemKey) : -1;
              if (parent && pIdx >= 0) {
                const minParent = EST_NESTED_HEAD_PX + sec.virt.totalSize;
                if (parent.virt.sizeOf(pIdx) < minParent) parent.virt.measureIndex(pIdx, minParent);
                tops[i] = parent.lastTop + parent.virt.offsetOf(pIdx) + EST_NESTED_HEAD_PX;
              } else {
                tops[i] = estCursor;
              }
            }
          }
          for (let i = 0; i < level.length; i += 1) {
            const sec = level[i]!;
            if (!sections.has(sec.id)) continue;
            const wasDirty = sec.dirty || sec.winStart < 0;
            const wasZero = sec.leadPx === 0 && sec.trailPx === 0;
            paintSection(sec, tops[i]!, scrollTop, vp, closedFlags[i]!, useLayout, checkLeave, fresh);
            if (wasDirty || (wasZero && sec.leadPx + sec.trailPx > 0)) recheckTops = true;
          }
          if (inPass) {
            const stale: string[] = [];
            for (const sec of sections.values()) {
              if (sec.depth === depth + 1 && sec.specGen !== renderGen) stale.push(sec.id);
            }
            for (const id of stale) destroySection(id);
          }
        }
        checkLeave = false;
        const postTop = overrideScrollTop !== undefined ? overrideScrollTop : (scroller.scrollTop ?? 0);
        const scrollClamped = overrideScrollTop === undefined && Math.abs(postTop - scrollTop) >= 0.5;
        lastSyncedScrollTop = postTop;

        if (!useLayout) break;
        const mustRepaint = scrollClamped || (recheckTops && sections.size > 1);

        const targets: Array<MeasureTarget & { readonly fromChild: boolean }> = [];
        const seenEls = new Set<HTMLElement>();
        const pushTarget = (t: MeasureTarget, fromChild: boolean): void => {
          if (!seenEls.has(t.row.el) && sections.has(t.sec.id)) {
            seenEls.add(t.row.el);
            targets.push({ ...t, fromChild });
          }
        };
        if (needAll) {
          for (const sec of sections.values()) {
            for (const [key, row] of sec.mounted) pushTarget({ sec, key, row }, false);
          }
        } else {
          for (const t of fresh) pushTarget(t, false);
          for (const [sid, keys] of pendingRemeasure) {
            const sec = sections.get(sid);
            if (!sec) continue;
            for (const key of keys) {
              const row = sec.mounted.get(key);
              if (row) pushTarget({ sec, key, row }, true);
            }
          }
        }
        pendingRemeasure.clear();
        needAll = false;
        if (targets.length === 0) {
          if (mustRepaint) continue;
          break;
        }

        const updates: Array<{
          readonly sec: VirtualSectionState;
          readonly key: string;
          readonly idx: number;
          readonly size: number;
          readonly oldEnd: number;
          readonly fromChild: boolean;
        }> = [];
        for (const { sec, key, row, fromChild } of targets) {
          const h = readRowHeight(row.el);
          if (!(h > 0)) continue;
          const nextSize = h + (row.isLast ? 0 : getGapPx(sec, row.el, row.isLast, row.isPinned));
          const curSize = sec.virt.sizeOf(row.idx);
          if (Math.abs(nextSize - curSize) >= 0.5) {
            updates.push({
              sec,
              key,
              idx: row.idx,
              size: nextSize,
              oldEnd: sec.lastTop + sec.virt.offsetOf(row.idx) + curSize,
              fromChild,
            });
          }
        }
        if (updates.length === 0) {
          if (mustRepaint) continue;
          break;
        }
        if (updates.length > 1) updates.sort((a, b) => a.sec.depth - b.sec.depth || a.idx - b.idx);

        let scrollDelta = 0;
        const adjustedKeys = new Set<string>();
        const changedSecs = new Set<VirtualSectionState>();
        let flaggedParent = false;
        for (const u of updates) {
          const oldSize = u.sec.virt.sizeOf(u.idx);
          const d = u.sec.virt.measureIndex(u.idx, u.size);
          if (adjustScroll && !u.fromChild) {
            const parentAdjusted = Boolean(
              u.sec.parentSectionId
              && u.sec.parentItemKey
              && adjustedKeys.has(`${u.sec.parentSectionId}\0${u.sec.parentItemKey}`),
            );
            if (parentAdjusted) {
              adjustedKeys.add(`${u.sec.id}\0${u.key}`);
            } else {
              const adj = d !== 0 ? d : (scrollTop >= u.oldEnd ? u.size - oldSize : 0);
              if (adj !== 0) {
                scrollDelta += adj;
                adjustedKeys.add(`${u.sec.id}\0${u.key}`);
              }
            }
          }
          changedSecs.add(u.sec);
          if (u.sec.parentSectionId && u.sec.parentItemKey) {
            flagRemeasure(u.sec.parentSectionId, u.sec.parentItemKey);
            flaggedParent = true;
          }
        }
        for (const sec of changedSecs) syncSectionSpacers(sec);
        if (adjustScroll && Math.abs(scrollDelta) >= 0.5) {
          setScrollTop((scroller.scrollTop ?? 0) + scrollDelta);
        }
        const curTop = scroller.scrollTop ?? 0;
        lastSyncedScrollTop = curTop;

        let needAnother = mustRepaint || flaggedParent || Math.abs(scrollDelta) >= 0.5 || sections.size > 1;
        if (!needAnother) {
          for (const sec of changedSecs) {
            const w = computeWindow(sec, sec.lastTop, curTop, vp, false);
            if (w.start !== sec.winStart || w.end !== sec.winEnd) {
              needAnother = true;
              break;
            }
          }
        }
        if (!needAnother) break;
      }
    } finally {
      syncing = false;
    }
  };

  const recordFastScroll = (): void => {
    if (checkHidden()) return;
    const top = scroller.scrollTop ?? 0;
    savedScrollTop = top;
    if (top <= 0 || sections.size === 0) {
      savedAnchors = [];
      return;
    }
    const vp = readViewportHeight();
    const out: TasksVirtualAnchor[] = [];
    for (const sec of sectionsAtDepth(0)) {
      if (sec.keys.length === 0 || sec.winEnd <= sec.winStart) continue;
      const relTop = top - sec.lastTop;
      if (relTop >= sec.virt.totalSize || relTop + vp <= 0) continue;
      const i0 = Math.max(0, sec.virt.indexAtOffset(Math.max(0, relTop)));
      for (let i = i0; i < sec.keys.length && out.length < 4; i += 1) {
        out.push({
          sectionId: sec.id,
          key: sec.keys[i]!,
          relTop: sec.lastTop + sec.virt.offsetOf(i) - top,
        });
      }
      if (out.length >= 4) break;
    }
    savedAnchors = out;
  };

  const pickAnchor = (
    anchors: readonly TasksVirtualAnchor[] | undefined,
  ): { readonly anchor: TasksVirtualAnchor; readonly sec: VirtualSectionState; readonly idx: number } | null => {
    if (!anchors || anchors.length === 0) return null;
    for (const a of anchors) {
      const sec = sections.get(a.sectionId);
      if (!sec || isTaskNodeHidden(sec.el, scroller)) continue;
      const idx = sec.virt.indexOfKey(a.key);
      if (idx >= 0) return { anchor: a, sec, idx };
    }
    return null;
  };

  const restoreToAnchor = (
    hit: { readonly anchor: TasksVirtualAnchor; readonly sec: VirtualSectionState; readonly idx: number },
    measureAll: boolean,
  ): void => {
    const useLayout = canMeasureLayout();
    const secTop = useLayout
      ? hit.sec.el.getBoundingClientRect().top - readScrollerTop() + (scroller.scrollTop ?? 0)
      : hit.sec.lastTop;
    const estTop = Math.max(0, secTop + hit.sec.virt.offsetOf(hit.idx) - hit.anchor.relTop);
    setScrollTop(estTop);
    paintAndMeasure(false, measureAll);
    if (!useLayout) return;
    for (let pass = 0; pass < 2; pass += 1) {
      if (!sections.has(hit.sec.id)) break;
      const row = hit.sec.mounted.get(hit.anchor.key);
      if (!row) {
        const curIdx = hit.sec.virt.indexOfKey(hit.anchor.key);
        if (curIdx < 0) break;
        const curSecTop = hit.sec.el.getBoundingClientRect().top - readScrollerTop() + (scroller.scrollTop ?? 0);
        const retryTop = Math.max(0, curSecTop + hit.sec.virt.offsetOf(curIdx) - hit.anchor.relTop);
        const prev = scroller.scrollTop ?? 0;
        setScrollTop(retryTop);
        if (Math.abs((scroller.scrollTop ?? 0) - prev) < 0.5) break;
        paintAndMeasure(false, false);
        continue;
      }
      const drift = (row.el.getBoundingClientRect().top - readScrollerTop()) - hit.anchor.relTop;
      if (Math.abs(drift) <= 0.5) break;
      const prev = scroller.scrollTop ?? 0;
      setScrollTop(prev + drift);
      if (Math.abs((scroller.scrollTop ?? 0) - prev) < 0.5) break;
      paintAndMeasure(false, false);
    }
  };

  const preSizeSections = (): void => {
    for (const sec of sections.values()) {
      if (!sec.dirty) continue;
      if (sec.mounted.size === 0 || sec.winEnd <= sec.winStart) {
        setSpacer(sec, isTaskNodeHidden(sec.el, scroller) ? 0 : sec.virt.totalSize, 0);
      } else {
        const tot = sec.virt.totalSize;
        const mountedSpan = Math.max(0, sec.mounted.size * sec.estimateSize);
        const needTrail = Math.max(0, tot - sec.leadPx - mountedSpan);
        if (needTrail > sec.trailPx) setSpacer(sec, sec.leadPx, needTrail);
      }
    }
  };

  const handleViewportEvent = (forceRemeasure: boolean): void => {
    if (disposed || sig.aborted || syncing || sections.size === 0) return;
    if (checkHidden()) {
      paneHidden = true;
      if (forceRemeasure) needsMeasure = true;
      return;
    }
    const useLayout = canMeasureLayout();
    const cw = readClientWidth();
    const ch = readViewportHeight();
    const wasHidden = paneHidden;
    const widthChanged = useLayout && lastWidth > 0 && cw > 0 && Math.abs(cw - lastWidth) >= 1;
    const heightChanged = lastVp > 0 && Math.abs(ch - lastVp) >= 1;

    if (wasHidden || widthChanged || heightChanged || needsMeasure || forceRemeasure) {
      const needMeasureAll = widthChanged || heightChanged || needsMeasure || forceRemeasure;
      if (widthChanged) {
        gapCache.clear();
        for (const sec of sections.values()) resetSectionVirt(sec);
      }
      if (cw > 0) lastWidth = cw;
      lastVp = ch;
      paneHidden = false;
      needsMeasure = false;
      const curTop = scroller.scrollTop ?? 0;
      if (wasHidden && savedScrollTop > 0 && curTop === 0) {
        const hit = widthChanged ? pickAnchor(savedAnchors) : null;
        if (hit) {
          restoreToAnchor(hit, true);
        } else {
          setScrollTop(savedScrollTop);
          paintAndMeasure(false, needMeasureAll);
          if (Math.abs((scroller.scrollTop ?? 0) - savedScrollTop) > 0.5) {
            setScrollTop(savedScrollTop);
            paintAndMeasure(false, false);
          }
        }
      } else if (widthChanged && curTop > 0) {
        const hit = pickAnchor(savedAnchors);
        if (hit) restoreToAnchor(hit, true);
        else paintAndMeasure(false, true);
      } else if (needMeasureAll || Math.abs(curTop - lastSyncedScrollTop) >= 0.5) {
        paintAndMeasure(forceRemeasure && !wasHidden && !widthChanged, needMeasureAll);
      }
      recordFastScroll();
      if (wasHidden) onReveal?.();
      else if (widthChanged) onWidthChange?.();
      return;
    }

    const top = scroller.scrollTop ?? 0;
    if (expectedScrollTop !== null) {
      const exp = expectedScrollTop;
      expectedScrollTop = null;
      if (Math.abs(top - exp) < 1) return;
    }
    if (Math.abs(top - lastSyncedScrollTop) < 0.5) return;
    paintAndMeasure(true, false, true);
    recordFastScroll();
  };

  const stopProbe = (): void => {
    detachProbe?.();
    detachProbe = null;
    attachAc?.abort();
    attachAc = null;
  };

  const ensureProbe = (): void => {
    if (disposed || sig.aborted || !active || sections.size === 0) {
      stopProbe();
      return;
    }
    if (detachProbe) return;
    const ac = new AbortController();
    attachAc = ac;
    const pSig = AbortSignal.any([sig, ac.signal]);
    const probe = createVirtualizer({ count: 0, estimateSize: 1, signal: pSig });
    suppressAttachNotify = true;
    try {
      detachProbe = probe.attach(scroller, {
        axis: 'y',
        signal: pSig,
        onChange: () => {
          if (suppressAttachNotify) return;
          handleViewportEvent(false);
        },
      });
    } finally {
      suppressAttachNotify = false;
    }
  };

  const syncHasVirtualAttr = (): void => {
    if (sections.size > 0) {
      if (scroller.dataset['hasVirtual'] !== 'true') scroller.dataset['hasVirtual'] = 'true';
    } else if (scroller.dataset['hasVirtual'] !== undefined) {
      delete scroller.dataset['hasVirtual'];
    }
  };

  const clear = (): void => {
    for (const id of [...sections.keys()]) destroySection(id);
    seenInPass.clear();
    pendingRemeasure.clear();
    pinnedBySection.clear();
    savedAnchors = [];
    savedScrollTop = 0;
    lastSyncedScrollTop = -1;
    syncHasVirtualAttr();
    stopProbe();
  };

  const dispose = (): void => {
    if (disposed) return;
    disposed = true;
    clear();
    hostAc.abort();
  };

  sig.addEventListener('abort', dispose, { once: true });

  return {
    hasSections: () => sections.size > 0,
    isHidden: () => checkHidden(),
    beginPass() {
      if (disposed || sig.aborted) return;
      renderGen += 1;
      nextOrder = 0;
      seenInPass.clear();
      inPass = true;
    },
    mountSection<T>(spec: TasksVirtualSectionSpec<T>): HTMLElement {
      const gap = spec.gap ?? 'md';
      const overscan = spec.overscan ?? TASKS_VIRTUAL_OVERSCAN;
      const parentId = spec.parentSectionId ?? null;
      const parentKey = spec.parentItemKey ?? null;
      const parent = parentId ? sections.get(parentId) : undefined;
      const depth = parent ? parent.depth + 1 : 0;
      const count = spec.items.length;
      const keys = new Array<string>(count);
      for (let i = 0; i < count; i += 1) keys[i] = spec.keyFor(spec.items[i]!, i);
      const renderFn = spec.render as (item: unknown, index: number) => HTMLElement;

      let sec = sections.get(spec.id);
      if (!sec) {
        const el = doc.createElement('div');
        el.className = 'imp-tasks-vlist';
        el.dataset['vlist'] = spec.id;
        el.dataset['gap'] = gap;
        el.dataset['count'] = String(count);
        const lead = doc.createElement('div');
        lead.className = 'imp-tasks-vspacer';
        lead.dataset['part'] = 'spacer-before';
        lead.setAttribute('aria-hidden', 'true');
        const trail = doc.createElement('div');
        trail.className = 'imp-tasks-vspacer';
        trail.dataset['part'] = 'spacer-after';
        trail.setAttribute('aria-hidden', 'true');
        const ac = new AbortController();
        const pk = pinnedBySection.get(spec.id) ?? null;
        let holder: VirtualSectionState | null = null;
        const virt = makeVirt(
          () => holder?.keys ?? keys,
          count,
          spec.estimateSize,
          overscan,
          pk,
          AbortSignal.any([sig, ac.signal]),
        );
        sec = {
          id: spec.id,
          el,
          lead,
          trail,
          ac,
          virt,
          items: spec.items,
          keys,
          render: renderFn,
          estimateSize: spec.estimateSize,
          gap,
          overscan,
          parentSectionId: parentId,
          parentItemKey: parentKey,
          depth,
          order: nextOrder++,
          specGen: renderGen,
          dirty: true,
          winStart: -1,
          winEnd: -1,
          lastPinned: null,
          leadPx: 0,
          trailPx: 0,
          lastTop: 0,
          mounted: new Map(),
        };
        holder = sec;
        setSpacer(sec, virt.totalSize, 0);
        reconcileTaskElements(el, [lead, trail]);
        sections.set(spec.id, sec);
      } else {
        sec.items = spec.items;
        sec.keys = keys;
        sec.render = renderFn;
        sec.estimateSize = spec.estimateSize;
        sec.gap = gap;
        sec.overscan = overscan;
        sec.parentSectionId = parentId;
        sec.parentItemKey = parentKey;
        sec.depth = depth;
        sec.order = nextOrder++;
        sec.specGen = renderGen;
        sec.dirty = true;
        if (sec.el.dataset['gap'] !== gap) sec.el.dataset['gap'] = gap;
        const cntStr = String(count);
        if (sec.el.dataset['count'] !== cntStr) sec.el.dataset['count'] = cntStr;
        const curSec = sec;
        sec.virt.setItems({
          count,
          keyFor: (i) => curSec.keys[i] ?? String(i),
          estimateSize: spec.estimateSize,
        });
        if (sec.mounted.size === 0) setSpacer(sec, sec.virt.totalSize, 0);
      }
      if (inPass) seenInPass.add(spec.id);
      return sec.el;
    },
    commit(cOpts) {
      if (disposed || sig.aborted) {
        inPass = false;
        return;
      }
      for (const sec of [...sections.values()]) {
        if (!sec.parentSectionId && !seenInPass.has(sec.id)) destroySection(sec.id);
      }
      syncHasVirtualAttr();
      if (!cOpts.sameView) {
        savedScrollTop = 0;
        savedAnchors = [];
      }
      if (sections.size === 0) {
        inPass = false;
        savedAnchors = [];
        stopProbe();
        return;
      }
      ensureProbe();
      if (checkHidden()) {
        paneHidden = true;
        needsMeasure = true;
        const estTop = cOpts.sameView ? (cOpts.prevScroll > 0 ? cOpts.prevScroll : savedScrollTop) : 0;
        paintAndMeasure(false, false, false, estTop, true);
        inPass = false;
        return;
      }
      const useLayout = canMeasureLayout();
      const cw = readClientWidth();
      const ch = readViewportHeight();
      const widthChanged = useLayout && lastWidth > 0 && cw > 0 && Math.abs(cw - lastWidth) >= 1;
      if (widthChanged) {
        gapCache.clear();
        for (const sec of sections.values()) resetSectionVirt(sec);
      }
      if (cw > 0) lastWidth = cw;
      lastVp = ch;
      const wasHidden = paneHidden;
      const hadPendingMeasure = needsMeasure;
      paneHidden = false;
      needsMeasure = false;
      preSizeSections();

      const resumeHidden = cOpts.sameView && cOpts.prevScroll <= 0 && wasHidden && savedScrollTop > 0;
      const targetScroll = resumeHidden ? savedScrollTop : cOpts.prevScroll;
      const anchorList = resumeHidden ? savedAnchors : cOpts.anchors;
      const measureAll = widthChanged || hadPendingMeasure;
      const hit = cOpts.sameView && targetScroll > 0 ? pickAnchor(anchorList) : null;
      if (hit) {
        restoreToAnchor(hit, measureAll);
      } else {
        if (!cOpts.sameView) setScrollTop(0);
        else if (targetScroll > 0) setScrollTop(targetScroll);
        paintAndMeasure(false, measureAll);
        if (cOpts.sameView && targetScroll > 0 && Math.abs((scroller.scrollTop ?? 0) - targetScroll) > 0.5) {
          setScrollTop(targetScroll);
          paintAndMeasure(false, false);
        }
      }
      inPass = false;
      recordFastScroll();
    },
    captureAnchors(): readonly TasksVirtualAnchor[] {
      if (disposed || sections.size === 0 || !canMeasureLayout()) return [];
      const sr = scroller.getBoundingClientRect();
      const top = sr.top + (typeof scroller.clientTop === 'number' ? scroller.clientTop : 0);
      const bot = sr.bottom;
      const cands: Array<{ readonly anchor: TasksVirtualAnchor; readonly depth: number; readonly top: number }> = [];
      for (const sec of sections.values()) {
        if (sec.mounted.size === 0 || isTaskNodeHidden(sec.el, scroller)) continue;
        for (const [key, row] of sec.mounted) {
          if (row.isPinned) continue;
          const r = row.el.getBoundingClientRect();
          if (r.bottom > top + 1 && (bot <= top || r.top < bot)) {
            cands.push({ anchor: { sectionId: sec.id, key, relTop: r.top - top }, depth: sec.depth, top: r.top });
          }
        }
      }
      cands.sort((a, b) => {
        const an = a.anchor.relTop <= 24 ? 0 : 1;
        const bn = b.anchor.relTop <= 24 ? 0 : 1;
        return an - bn || b.depth - a.depth || a.top - b.top;
      });
      const first = cands[0];
      if (!first || first.anchor.relTop > 24) return [];
      return cands.slice(0, 4).map((c) => c.anchor);
    },
    sync(remeasureAll = false) {
      handleViewportEvent(remeasureAll);
    },
    remeasure() {
      if (disposed || sig.aborted || sections.size === 0) return;
      if (checkHidden()) {
        paneHidden = true;
        needsMeasure = true;
        return;
      }
      paintAndMeasure(true, true);
      recordFastScroll();
    },
    scrollToKey(sectionId: string, key: string, align: ScrollAlign = 'nearest'): HTMLElement | null {
      if (disposed || sig.aborted) return null;
      const sec = sections.get(sectionId);
      if (!sec || isTaskNodeHidden(sec.el, scroller)) return null;
      const idx = sec.virt.indexOfKey(key);
      if (idx < 0) return null;

      const hidden = checkHidden();
      const useLayout = !hidden && canMeasureLayout();
      if (useLayout) {
        for (const s of sections.values()) {
          if (s.winEnd <= s.winStart && s.leadPx + 0.5 < s.virt.totalSize && !isTaskNodeHidden(s.el, scroller)) {
            setSpacer(s, s.virt.totalSize, 0);
          }
        }
      } else if (sec.winEnd <= sec.winStart && sec.leadPx === 0 && sec.virt.totalSize > 0) {
        paintAndMeasure(false, false, false, hidden ? savedScrollTop : undefined, hidden);
      }
      const vp = hidden ? (lastVp > 0 ? lastVp : FALLBACK_VIEWPORT_PX) : readViewportHeight();
      const padTop = useLayout ? readScrollPadTop() : 0;
      const padBottom = useLayout ? readScrollPadBottom() : 0;
      const effVp = Math.max(1, vp - padTop - padBottom);
      const curTop = hidden ? savedScrollTop : (scroller.scrollTop ?? 0);
      const secTop = useLayout
        ? sec.el.getBoundingClientRect().top - readScrollerTop() + curTop
        : sec.lastTop;

      sec.virt.setViewport(Math.max(0, curTop - secTop), effVp);
      if (sec.virt.scrollToKey(key, { align }) === null) return null;

      const absStart = secTop + sec.virt.offsetOf(idx);
      const size = sec.virt.sizeOf(idx);
      const absEnd = absStart + size;
      let targetTop = curTop;
      if (align === 'start') targetTop = absStart - padTop;
      else if (align === 'end') targetTop = absEnd - (vp - padBottom);
      else if (align === 'center') targetTop = absStart - padTop - (effVp - size) * 0.5;
      else if (absStart < curTop + padTop) targetTop = absStart - padTop;
      else if (absEnd > curTop + vp - padBottom) targetTop = size >= effVp ? absStart - padTop : absEnd - (vp - padBottom);
      targetTop = Math.max(0, targetTop);

      if (hidden) {
        savedScrollTop = targetTop;
        savedAnchors = [{ sectionId, key, relTop: Math.max(0, absStart - targetTop) }];
        needsMeasure = true;
        paintAndMeasure(false, false, false, targetTop, true);
        return sec.mounted.get(key)?.el ?? null;
      }

      setScrollTop(targetTop);
      paintAndMeasure(false, false);
      if (useLayout) {
        for (let pass = 0; pass < 3; pass += 1) {
          const row = sec.mounted.get(key);
          const viewTop = readScrollerTop() + padTop;
          const viewBot = viewTop + effVp;
          if (!row) {
            const nowTop = scroller.scrollTop ?? 0;
            const nowSecTop = sec.el.getBoundingClientRect().top - viewTop + nowTop;
            const retry = Math.max(0, nowSecTop + sec.virt.offsetOf(idx) - (align === 'center' ? effVp * 0.35 : 0));
            setScrollTop(retry);
            if (Math.abs((scroller.scrollTop ?? 0) - nowTop) < 0.5) break;
            paintAndMeasure(false, false);
            continue;
          }
          const er = row.el.getBoundingClientRect();
          let drift = 0;
          if (align === 'start') drift = er.top - viewTop;
          else if (align === 'end') drift = er.bottom - viewBot;
          else if (align === 'center') drift = er.top - (viewTop + (effVp - er.height) * 0.5);
          else if (er.top < viewTop) drift = er.top - viewTop;
          else if (er.bottom > viewBot) drift = er.height >= effVp ? er.top - viewTop : er.bottom - viewBot;
          if (Math.abs(drift) <= 1) break;
          const before = scroller.scrollTop ?? 0;
          setScrollTop(before + drift);
          if (Math.abs((scroller.scrollTop ?? 0) - before) < 0.5) break;
          paintAndMeasure(false, false);
        }
      }
      recordFastScroll();
      return sec.mounted.get(key)?.el ?? null;
    },
    getMounted(sectionId: string, key: string): HTMLElement | null {
      return sections.get(sectionId)?.mounted.get(key)?.el ?? null;
    },
    setPinned(sectionId: string | null, key: string | null) {
      const next = new Map<string, string>();
      let sid = sectionId;
      let k = key;
      while (sid && k) {
        next.set(sid, k);
        const sec = sections.get(sid);
        sid = sec?.parentSectionId ?? null;
        k = sec?.parentItemKey ?? null;
      }
      let changed = next.size !== pinnedBySection.size;
      if (!changed) {
        for (const [s, v] of next) {
          if (pinnedBySection.get(s) !== v) { changed = true; break; }
        }
      }
      if (!changed) return;
      pinnedBySection.clear();
      for (const [s, v] of next) pinnedBySection.set(s, v);
      for (const sec of sections.values()) {
        const pk = pinnedBySection.get(sec.id) ?? null;
        if (sec.virt.pinnedKey !== pk) sec.virt.setPinnedKey(pk);
      }
    },
    setActive(nextActive: boolean, syncNow = true) {
      if (disposed || sig.aborted || active === nextActive) return;
      if (!nextActive) {
        if (!checkHidden()) recordFastScroll();
        active = false;
        paneHidden = true;
        stopProbe();
        return;
      }
      active = true;
      ensureProbe();
      if (syncNow && sections.size > 0) handleViewportEvent(false);
    },
    noteScrollTop(top: number) {
      if (Number.isFinite(top) && top >= 0) savedScrollTop = top;
    },
    clear,
    dispose,
  };
}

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
export const TASKS_PREFETCH_FRESH_MS = 15_000;
export const TASKS_PREFETCH_THREAD_LIMIT = 75;
const TASKS_PREFETCH_SYMBOL = Symbol.for('imp.prefetch.v1');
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
  readonly fetch?: (path: string, init?: RequestInit) => Promise<Response>;
  readonly onPromote?: () => void;
  readonly directStore?: boolean | TasksDirectStoreConfig | undefined;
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
  readonly deferred_until_ms?: number;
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
  readonly action: 'accept' | 'dismiss' | 'defer';
  readonly title?: string;
  readonly expected_version?: number;
  readonly deferred_until_ms?: number;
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
const isUnsent = (e: OutboxEntry): boolean => e.status === 'queued' && e.attempts === 0 && !e.needsProbe;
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
type TasksBoardPeerProvider = (scope: TasksCacheScope) => readonly TaskRow[] | null;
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
  onPromote?: (() => void) | undefined;
  refs: number;
  fgRefs: number;
}

export interface RetainedTaskReply {
  readonly clientOpId: string;
  readonly taskId: string;
  readonly storeId: string;
  readonly replyId?: string | null;
  readonly threadId?: string | null;
  readonly author: string;
  readonly body: string;
  readonly createdAt: number;
  readonly pending?: boolean;
}

const tasksReplyOverlayRev = signal(0);
const bumpTasksReplyOverlay = (): void => { tasksReplyOverlayRev.value = tasksReplyOverlayRev.peek() + 1; };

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
  readonly peerProviders: Set<TasksBoardPeerProvider>;
  readonly pageMirror: Map<string, TasksPageMirrorEntry>;
  readonly inFlight: Map<string, TasksInFlightEntry>;
  readonly wipeListeners: Set<TasksWipeListener>;
  readonly pfWipe: Set<TasksWipeListener>;
  readonly replyOverlays: Map<string, RetainedTaskReply>;
  readonly directDelta: Map<string, TasksDirectDeltaState>;
}

const tasksClientStores = new WeakMap<TasksFetchClient, TasksClientStore>();
const activeTasksClientStores = new Set<TasksClientStore>();
let purgeBc: BroadcastChannel | null = null;

const unref = (h: unknown): void => { (h as { unref?: () => void } | null)?.unref?.(); };
const fin = (v: unknown): number | null => (typeof v === 'number' && Number.isFinite(v) ? v : null);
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
    detailLru: new Map(), boardSeeds: new Map(), seedProviders: new Set(), peerProviders: new Set(),
    pageMirror: new Map(), inFlight: new Map(), wipeListeners: new Set(), pfWipe: new Set(),
    replyOverlays: new Map(), directDelta: new Map(),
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
const storeHasCachedData = (s: TasksClientStore): boolean =>
  s.detailLru.size > 0 || s.boardSeeds.size > 0 || s.pageMirror.size > 0 || s.directDelta.size > 0;

function purgeMatchingDirectDeltas(store: TasksClientStore, target: PurgeTarget): void {
  let dropped = false;
  for (const [k, e] of [...store.directDelta]) {
    if (matchesTasksPurgeTarget(target, e.sc)) { store.directDelta.delete(k); dropped = true; }
  }
  if (dropped) maybeReleasePurgeSubscription(store);
}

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
          } else {
            purgeMatchingDirectDeltas(s, d['dbName'] || { instanceId: d['instanceId'] });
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
    } else {
      purgeMatchingDirectDeltas(store, target);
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
  store.directDelta.clear();
  if (store.replyOverlays.size > 0) {
    store.replyOverlays.clear();
    bumpTasksReplyOverlay();
  }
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
  return frz({ instanceId, principalHash, storeId, dbName, viewer, hasExplicitPrincipal, partitionKey, key });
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

const MAX_TASK_REPLY_OVERLAYS = 64;

function formatTaskReplyAuthor(viewer?: string | null): string {
  const clean = (viewer ?? '').trim().replace(/^@+/, '');
  if (!clean) return 'human:owner';
  return clean.includes(':') ? clean : `human:${clean}`;
}

export function recordTaskReplyOverlay(client: TasksFetchClient, entry: RetainedTaskReply): void {
  const store = getClientStore(client, true);
  store.replyOverlays.delete(entry.clientOpId);
  store.replyOverlays.set(entry.clientOpId, entry);
  while (store.replyOverlays.size > MAX_TASK_REPLY_OVERLAYS) {
    const oldest = store.replyOverlays.keys().next().value;
    if (oldest === undefined) break;
    store.replyOverlays.delete(oldest);
  }
  bumpTasksReplyOverlay();
}

export function confirmTaskReplyOverlay(
  client: TasksFetchClient,
  clientOpId: string,
  replyId?: string | null,
  threadId?: string | null,
  fallback?: Omit<RetainedTaskReply, 'clientOpId' | 'pending' | 'replyId' | 'threadId'>,
): void {
  const store = getClientStore(client, true);
  const prev = store.replyOverlays.get(clientOpId);
  if (!prev && !fallback) return;
  const base = prev ?? { ...fallback!, clientOpId };
  store.replyOverlays.set(clientOpId, {
    ...base,
    pending: false,
    ...(replyId ? { replyId } : {}),
    ...(threadId ? { threadId } : {}),
  });
  bumpTasksReplyOverlay();
}

export function deleteTaskReplyOverlay(client: TasksFetchClient, clientOpId: string): void {
  const store = getClientStore(client, false);
  if (store?.replyOverlays.delete(clientOpId)) bumpTasksReplyOverlay();
}

function deletePendingTaskReplyOverlay(client: TasksFetchClient, clientOpId: string): void {
  const store = getClientStore(client, false);
  if (store?.replyOverlays.get(clientOpId)?.pending === true) {
    store.replyOverlays.delete(clientOpId);
    bumpTasksReplyOverlay();
  }
}

export function pruneConfirmedTaskReplyOverlays(
  client: TasksFetchClient,
  taskId: string,
  storeId: string,
  serverMsgs: readonly TaskThreadMessage[],
): void {
  const store = getClientStore(client, false);
  if (!store || store.replyOverlays.size === 0 || serverMsgs.length === 0) return;
  const sid = storeId || 'default';
  let changed = false;
  for (const [opId, ov] of [...store.replyOverlays]) {
    if (ov.taskId !== taskId || (ov.storeId || 'default') !== sid) continue;
    const hit = serverMsgs.some((m) =>
      (ov.replyId && m.id === ov.replyId)
      || (m.client_op_id && m.client_op_id === opId)
      || (!ov.pending && !ov.replyId && m.body === ov.body && Math.abs(m.created_at - ov.createdAt) < 120_000));
    if (hit) {
      store.replyOverlays.delete(opId);
      changed = true;
    }
  }
  if (changed) bumpTasksReplyOverlay();
}

export function listTaskReplyOverlays(
  client: TasksFetchClient,
  taskId: string,
  storeId = 'default',
): readonly RetainedTaskReply[] {
  const store = getClientStore(client, false);
  if (!store || store.replyOverlays.size === 0) return [];
  const sid = storeId || 'default';
  const out: RetainedTaskReply[] = [];
  for (const ov of store.replyOverlays.values()) {
    if (ov.taskId === taskId && (ov.storeId || 'default') === sid) out.push(ov);
  }
  return out;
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

export const isTasksSyncOffline = (s?: Pick<TasksSyncSnapshot, 'phase' | 'authRequired'> | null): boolean =>
  !!s && (s.phase === 'offline' || s.phase === 'reconnecting' || isTasksSyncAuthRequired(s));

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
  return frz({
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
    readiness_ready: unresolvedPrereqsOf(row, byId ?? new Map()).length === 0
      && row.status !== 'blocked' && row.status !== 'needs_decision' && !isTerminalStatus(row.status)
      && !resolveWorkHoldState(row) && !(row.waiting_on?.length),
    readiness_unblocks_count: Math.max(row.unblocks_count ?? 0, row.attention?.unblocks_count ?? 0, unblockIds.length),
    timeline: [],
  };
}

/** Registers a live board-row seed provider scoped strictly to its owning `tasks.board` mount. */
export function registerTasksBoardSeedProvider(
  client: TasksFetchClient,
  provider: TasksBoardSeedProvider,
  peerProvider?: TasksBoardPeerProvider,
): () => void {
  const store = getClientStore(client, true);
  store.seedProviders.add(provider);
  if (peerProvider) store.peerProviders.add(peerProvider);
  return () => {
    store.seedProviders.delete(provider);
    if (peerProvider) store.peerProviders.delete(peerProvider);
  };
}

function lookupBoardPeerTasks(client: TasksFetchClient, scope: TasksCacheScope): readonly TaskRow[] {
  const store = getClientStore(client, false);
  if (!store || store.peerProviders.size === 0) return [];
  const lists: (readonly TaskRow[])[] = [];
  for (const provider of store.peerProviders) {
    const hit = provider(scope);
    if (hit && hit.length > 0) lists.push(hit);
  }
  if (lists.length === 0) return [];
  if (lists.length === 1) return lists[0]!;
  const defStore = scope.storeId.trim().toLowerCase() || 'default';
  const byId = new Map<string, TaskRow>();
  for (const list of lists) {
    for (const r of list) {
      const k = `${(r.storeId ?? '').trim().toLowerCase() || defStore}\0${r.id}`;
      const prev = byId.get(k);
      if (!prev || r.version >= prev.version) byId.set(k, r);
    }
  }
  return [...byId.values()];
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
  const mergedRow = prev && prev.scopeKey === scope.key ? mergeNewerTaskRow(prev.row, row) : row;
  lruSet(store.boardSeeds, row.id, {
    scopeKey: scope.key,
    row: mergedRow,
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

interface ResolvedDirectStoreConfig {
  readonly storeId: string;
  readonly storeBaseUrl: string;
  readonly principal: string | null;
}

interface StoreRawEdge {
  readonly src: string;
  readonly dst: string;
  readonly kind: string;
  readonly created_at: number;
}

interface StoreRawNode {
  readonly id: string;
  readonly owner: string;
  readonly tags: readonly string[];
  readonly body: Record<string, unknown>;
  readonly version: number;
  readonly updated_at: number;
  readonly deleted?: boolean;
  readonly outEdges: readonly StoreRawEdge[];
  readonly inEdges: readonly StoreRawEdge[];
}

const directStoreClientConfigs = new WeakMap<object, TasksDirectStoreConfig>();
const directStoreStaticConfigPromises = new WeakMap<object, Promise<Readonly<Record<string, unknown>> | null>>();
const directStoreResolvedStaticClients = new WeakMap<object, ResolvedDirectStoreConfig | null>();
const directStoreOpMeta = new Map<string, { readonly ts: number; readonly taskId: string }>();
const STORE_API_V1_PREFIX: string = ['', 'api', 'v1'].join('/');
const DIRECT_STORE_MAX_BODY_BYTES = 1_048_576;
const DIRECT_STORE_MAX_SNAPSHOT_READS = 64;
const DIRECT_STORE_DETAIL_HYDRATE_MAX = 192;
const DIRECT_STORE_NON_NODE_HANDLE_RE = /^(?:agent|human|role|external|table|event|channel|store):/i;
const DIRECT_STORE_DETAIL_NEIGHBOR_EDGES = new Set(['depends_on', 'blocks', 'subtask_of', 'child_of', 'step_of', 'relates_to']);
const TASK_INTERNAL_STATUS_TAG_RE = /^status:/i;
const TASK_INTERNAL_PRIO_TAG_RE = /^priority:/i;
const TASK_WAITING_TAG_RE = /^waiting:([^:]+):(.+)$/i;

function isTruncatedNodeBody(body: unknown): body is Record<string, unknown> {
  return isObj(body) && body['body_truncated'] === true;
}

function truncatedBodyBytesLabel(body: Record<string, unknown>): string {
  const bytes = fin(body['body_bytes']);
  return bytes !== null && bytes >= 0 ? ` (${Math.trunc(bytes)} bytes)` : '';
}

function assertNotTruncatedBody(body: unknown, nodeId: string): void {
  if (!isTruncatedNodeBody(body)) return;
  const label = nodeId ? `node '${nodeId}'` : 'node';
  throw new TaskApiError(
    `Refusing to write ${label}: body was truncated${truncatedBodyBytesLabel(body)} by the direct-store read limit (${DIRECT_STORE_MAX_BODY_BYTES} bytes).`,
    { status: 409, code: 'E_BODY_TRUNCATED' },
  );
}

/** Configures explicit Direct-Store mode (`v1` 6-primitive endpoints) for a `client` or `host` object. */
export function configureTasksDirectStore(target: object, config: boolean | TasksDirectStoreConfig): void {
  if (typeof config === 'boolean') {
    directStoreClientConfigs.set(target, { mode: config ? 'direct' : 'legacy' });
  } else {
    directStoreClientConfigs.set(target, config);
  }
}

function readImplicitDirectStoreConfig(client: object): boolean | TasksDirectStoreConfig | undefined {
  const registered = directStoreClientConfigs.get(client);
  if (registered !== undefined) return registered;
  const c = client as {
    readonly directStore?: boolean | TasksDirectStoreConfig;
    readonly mode?: unknown;
    readonly storeApiPrefix?: unknown;
  };
  if (c.directStore !== undefined) return c.directStore;
  if (c.mode === 'direct' || c.storeApiPrefix === STORE_API_V1_PREFIX) return { mode: 'direct' };
  return undefined;
}

function normalizeDirectStoreConfigInput(
  raw: boolean | TasksDirectStoreConfig | undefined,
): TasksDirectStoreConfig | null {
  if (raw === undefined) return null;
  if (raw === false) return { mode: 'legacy' };
  if (raw === true) return { mode: 'direct' };
  return raw;
}

function hasStaticShellMeta(): boolean {
  try {
    return typeof document !== 'undefined'
      && Boolean(document.querySelector?.('meta[name="imp-static-shell"][content="1"]'));
  } catch {
    return false;
  }
}

/** Returns `true` when Direct-Store mode is active on `client` / `override` (or already resolved via `/config.json`). */
export function isTasksDirectStoreActive(
  client: TasksFetchClient,
  override?: boolean | TasksDirectStoreConfig,
): boolean {
  const ov = normalizeDirectStoreConfigInput(override);
  if (ov) {
    if (ov.mode === 'legacy') return false;
    if (ov.mode === 'direct' || Boolean(ov.storeBaseUrl)) return true;
  }
  const imp = normalizeDirectStoreConfigInput(readImplicitDirectStoreConfig(client));
  if (imp) {
    if (imp.mode === 'legacy') return false;
    if (imp.mode === 'direct' || Boolean(imp.storeBaseUrl)) return true;
  }
  return Boolean(directStoreResolvedStaticClients.get(client));
}

/** Async Direct-Store resolver exported for lazy sub-modules (handles `autoDetect: true`). */
export async function resolveTasksDirectStoreActive(
  client: TasksFetchClient,
  override?: boolean | TasksDirectStoreConfig,
  storeId?: string,
  signal?: AbortSignal,
): Promise<ResolvedDirectStoreConfig | null> {
  return resolveTasksDirectStoreConfig(client, override, storeId, undefined, signal);
}

/** Reads pending `inbox` nodes via Direct-Store `/api/v1/query` (`['inbox', 'status:pending']`) when active, or `null` in legacy mode. */
export async function fetchPendingInboxNodesDirect(
  client: TasksFetchClient,
  storeId: string | undefined,
  signal?: AbortSignal,
): Promise<readonly { readonly id: string; readonly version: number; readonly tags: readonly string[]; readonly body: Readonly<Record<string, unknown>> }[] | null> {
  const cfg = await resolveTasksDirectStoreActive(client, undefined, storeId, signal);
  if (!cfg) return null;
  const page = await fetchStoreTaggedNodes(client, cfg, 'inbox', {
    limit: 100,
    includeOutEdges: false,
    requiredTags: ['status:pending'],
    signal,
  });
  return page.nodes
    .filter((n) => n.tags.some((t) => t.trim().toLowerCase() === 'status:pending'))
    .map((n) => ({ id: n.id, version: n.version, tags: n.tags, body: n.body }));
}

async function probeStaticShellConfig(
  client: TasksFetchClient,
  doFetch?: (path: string, init?: RequestInit) => Promise<Response>,
): Promise<Readonly<Record<string, unknown>> | null> {
  const existing = directStoreStaticConfigPromises.get(client);
  if (existing) return existing;
  let transientFailure = false;
  const p = (async () => {
    try {
      const init: RequestInit = { headers: { accept: 'application/json' } };
      const res = await (doFetch ? doFetch('/config.json', init) : client.fetch('/config.json', init));
      if (res.status >= 500) {
        transientFailure = true;
        return null;
      }
      if (!res.ok) return { stores: [] };
      const raw: unknown = await res.json().catch(() => null);
      return isObj(raw) ? raw : { stores: [] };
    } catch {
      transientFailure = true;
      return null;
    }
  })();
  directStoreStaticConfigPromises.set(client, p);
  const resolved = await p;
  if (transientFailure) directStoreStaticConfigPromises.delete(client);
  return resolved;
}

function resolveDirectStoreFast(
  client: TasksFetchClient,
  override: boolean | TasksDirectStoreConfig | undefined,
  storeId: string | undefined,
): { readonly syncCfg: ResolvedDirectStoreConfig | null; readonly needsProbe: boolean } {
  const ov = normalizeDirectStoreConfigInput(override);
  const imp = normalizeDirectStoreConfigInput(readImplicitDirectStoreConfig(client));
  if (ov?.mode === 'legacy' || (!ov && imp?.mode === 'legacy')) {
    return { syncCfg: null, needsProbe: false };
  }
  const merged: TasksDirectStoreConfig = {
    ...(imp ?? {}),
    ...(ov ?? {}),
  };
  const explicitDirect = merged.mode === 'direct' || Boolean(merged.storeBaseUrl);
  const baseUrl = typeof merged.storeBaseUrl === 'string' ? merged.storeBaseUrl.trim().replace(/\/+$/, '') : '';
  const resolvedStoreId = (storeId ?? merged.storeId ?? '').trim() || 'default';
  const rawPrincipal = typeof merged.principal === 'string' && merged.principal.trim() ? merged.principal.trim() : null;
  const principal = rawPrincipal ?? (clientViewerGetters.get(client)?.()?.trim() || null);

  if (explicitDirect && (baseUrl || merged.autoDetect !== true)) {
    return {
      syncCfg: { storeId: resolvedStoreId, storeBaseUrl: baseUrl, principal },
      needsProbe: false,
    };
  }
  const wantProbe = merged.autoDetect === true || hasStaticShellMeta();
  return { syncCfg: null, needsProbe: wantProbe || explicitDirect };
}

async function resolveTasksDirectStoreConfig(
  client: TasksFetchClient,
  override?: boolean | TasksDirectStoreConfig,
  storeId?: string,
  doFetch?: (path: string, init?: RequestInit) => Promise<Response>,
  _signal?: AbortSignal,
): Promise<ResolvedDirectStoreConfig | null> {
  const fast = resolveDirectStoreFast(client, override, storeId);
  if (fast.syncCfg || !fast.needsProbe) return fast.syncCfg;

  const ov = normalizeDirectStoreConfigInput(override);
  const imp = normalizeDirectStoreConfigInput(readImplicitDirectStoreConfig(client));
  const merged: TasksDirectStoreConfig = {
    ...(imp ?? {}),
    ...(ov ?? {}),
  };
  const explicitDirect = merged.mode === 'direct' || Boolean(merged.storeBaseUrl);
  let baseUrl = typeof merged.storeBaseUrl === 'string' ? merged.storeBaseUrl.trim().replace(/\/+$/, '') : '';
  const explicitStoreId = (merged.storeId ?? (storeId && storeId !== 'default' ? storeId : '')).trim();
  const requestedStoreId = explicitStoreId || (storeId ?? '').trim();
  let resolvedStoreId = requestedStoreId || 'default';
  const rawPrincipal = typeof merged.principal === 'string' && merged.principal.trim() ? merged.principal.trim() : null;
  const principal = rawPrincipal ?? (clientViewerGetters.get(client)?.()?.trim() || null);

  const cfg = await probeStaticShellConfig(client, doFetch);
  const stores = cfg && Array.isArray(cfg['stores']) ? cfg['stores'].filter(isObj) : [];
  if (stores.length > 0) {
    const activeId = asStr(cfg?.['activeStoreId']).trim();
    const targetId = explicitStoreId || activeId || requestedStoreId;
    let picked: Record<string, unknown> | null = targetId
      ? (stores.find((s) => asStr(s['id']).trim() === targetId) ?? null)
      : null;
    if (!picked && explicitStoreId) {
      if (explicitDirect) {
        throw new TaskApiError(`Store '${explicitStoreId}' not found`, { status: 404, code: 'E_UNKNOWN_STORE' });
      }
      directStoreResolvedStaticClients.set(client, null);
      return null;
    }
    if (!picked) {
      picked = stores[0] ?? null;
    }
    if (picked) {
      const pickedUrl = asStr(picked['url']).trim().replace(/\/+$/, '');
      const pickedId = asStr(picked['id']).trim();
      if (pickedId) resolvedStoreId = pickedId;
      if (pickedUrl) baseUrl = pickedUrl;
      const resolved: ResolvedDirectStoreConfig = { storeId: resolvedStoreId, storeBaseUrl: baseUrl, principal };
      directStoreResolvedStaticClients.set(client, resolved);
      return resolved;
    }
  }
  if (!explicitDirect) {
    directStoreResolvedStaticClients.set(client, null);
    return null;
  }
  return { storeId: resolvedStoreId, storeBaseUrl: baseUrl, principal };
}

function storeV1Endpoint(cfg: ResolvedDirectStoreConfig, endpoint: string): string {
  const clean = endpoint.replace(/^\/+/, '');
  return `${cfg.storeBaseUrl}${STORE_API_V1_PREFIX}/${clean}`;
}

async function storeApiPost(
  client: TasksFetchClient,
  cfg: ResolvedDirectStoreConfig,
  endpoint: string,
  payload: Record<string, unknown>,
  opts: {
    readonly fetch?: ((path: string, init?: RequestInit) => Promise<Response>) | undefined;
    readonly signal?: AbortSignal | undefined;
    readonly headers?: Record<string, string> | undefined;
    readonly cache?: TasksOfflineCacheLike | null | undefined;
  } = {},
): Promise<{ readonly data: Record<string, unknown>; readonly res: Response }> {
  const url = storeV1Endpoint(cfg, endpoint);
  const store = getClientStore(client, false);
  const startEpoch = store?.epoch ?? -1;
  const hdrs: Record<string, string> = {
    accept: 'application/json',
    'content-type': 'application/json',
    ...(opts.headers ?? {}),
  };
  let res: Response;
  try {
    const init: RequestInit = {
      method: 'POST',
      headers: hdrs,
      body: JSON.stringify(payload),
      ...(opts.signal ? { signal: opts.signal } : {}),
    };
    res = await (opts.fetch ? opts.fetch(url, init) : client.fetch(url, init));
  } catch (err) {
    throw toTaskApiError(err);
  }
  if (res.status === 401) {
    if (store && store.epoch === startEpoch) {
      wipeClientStore(store, 'auth', { notify: true, clearActiveScope: true, ...(opts.cache !== undefined ? { cache: opts.cache } : {}) });
    }
    throw await readTaskError(res);
  }
  if (opts.signal?.aborted) throw makeAbortError();
  if (!res.ok) throw await readTaskError(res);
  const parsed: unknown = await res.json();
  return { data: isObj(parsed) ? parsed : {}, res };
}

function parseRawEdge(raw: unknown): StoreRawEdge | null {
  if (!isObj(raw)) return null;
  const src = asStr(raw['src']).trim();
  const dst = asStr(raw['dst']).trim();
  const kind = asStr(raw['kind']).trim();
  if (!src || !dst || !kind) return null;
  return {
    src,
    dst,
    kind,
    created_at: typeof raw['created_at'] === 'number' && Number.isFinite(raw['created_at']) ? raw['created_at'] : 0,
  };
}

function stripNodePrefix(raw: string): string {
  const t = raw.trim();
  return t.startsWith('node:') ? t.slice(5).trim() : t;
}

function stripPrincipalPrefix(raw: string): string {
  const t = raw.trim();
  if (t.startsWith('human:')) return t.slice(6).trim();
  if (t.startsWith('agent:')) return t.slice(6).trim();
  if (t.startsWith('@')) return t.slice(1).trim();
  return t;
}

function parseRawEdgeList(raw: unknown): StoreRawEdge[] {
  const out: StoreRawEdge[] = [];
  if (Array.isArray(raw)) {
    for (const e of raw) {
      const pe = parseRawEdge(e);
      if (pe) out.push(pe);
    }
  }
  return out;
}

function parseStoreRawNode(rawItem: unknown): StoreRawNode | null {
  if (!isObj(rawItem)) return null;
  const nodeRaw = isObj(rawItem['node']) ? rawItem['node'] : rawItem;
  const id = asStr(nodeRaw['id']).trim();
  if (!id) return null;
  return {
    id,
    owner: asStr(nodeRaw['owner']).trim(),
    tags: asStrList(nodeRaw['tags']),
    body: isObj(nodeRaw['body']) ? nodeRaw['body'] : {},
    version: fin(nodeRaw['version']) ?? 1,
    updated_at: fin(nodeRaw['updated_at']) ?? 0,
    ...(nodeRaw['deleted'] === true ? { deleted: true } : {}),
    outEdges: parseRawEdgeList(rawItem['out_edges']),
    inEdges: parseRawEdgeList(rawItem['in_edges']),
  };
}

function extractTaskStatusFromNode(node: StoreRawNode): TaskStatus {
  const bodyStatus = asStr(node.body['status']).trim();
  if (bodyStatus) return normalizeTaskStatus(bodyStatus);
  for (const tag of node.tags) {
    if (TASK_INTERNAL_STATUS_TAG_RE.test(tag)) return normalizeTaskStatus(tag.slice(7));
  }
  return 'todo';
}

function extractTaskPriorityFromNode(node: StoreRawNode): number {
  const bp = node.body['priority'];
  if (typeof bp === 'number' && Number.isFinite(bp)) return Math.min(4, Math.max(0, Math.trunc(bp)));
  for (const tag of node.tags) {
    if (TASK_INTERNAL_PRIO_TAG_RE.test(tag)) {
      const n = Number(tag.slice(9));
      if (Number.isFinite(n)) return Math.min(4, Math.max(0, Math.trunc(n)));
    }
  }
  return 2;
}

function extractWaitingFromNode(node: StoreRawNode): Array<{ readonly kind: string; readonly target: string; readonly since_ms: number | null }> {
  if (Array.isArray(node.body['waiting_on']) && node.body['waiting_on'].length > 0) {
    const out: Array<{ readonly kind: string; readonly target: string; readonly since_ms: number | null }> = [];
    for (const w of node.body['waiting_on']) {
      if (!isObj(w)) continue;
      const target = asStr(w['target'] ?? w['wait_target']).trim();
      if (!target) continue;
      const kind = asStr(w['kind']).trim().toLowerCase() || (inferWaitingKindFromTarget(target) ?? 'human');
      const since_ms = typeof w['since_ms'] === 'number' && Number.isFinite(w['since_ms']) ? w['since_ms'] : null;
      out.push({ kind, target, since_ms });
    }
    if (out.length > 0) return out;
  }
  const out: Array<{ readonly kind: string; readonly target: string; readonly since_ms: number | null }> = [];
  for (const tag of node.tags) {
    const m = TASK_WAITING_TAG_RE.exec(tag.trim());
    if (!m) continue;
    const kind = m[1]!.toLowerCase();
    const rest = m[2]!.trim();
    const target = `${kind}:${rest}`;
    out.push({ kind, target, since_ms: node.updated_at || null });
  }
  return out;
}

interface TaskGraphIndex {
  readonly nodes: Map<string, StoreRawNode>;
  readonly childrenByParent: Map<string, string[]>;
  readonly dependsOnByTask: Map<string, string[]>;
  readonly unblocksByTask: Map<string, string[]>;
  readonly derivedFromByTask: Map<string, string[]>;
  readonly relatesToByTask: Map<string, string[]>;
  readonly parentByTask: Map<string, string>;
  readonly approversByTask: Map<string, Set<string>>;
}

function buildTaskGraphIndex(nodes: readonly StoreRawNode[]): TaskGraphIndex {
  const byId = new Map<string, StoreRawNode>();
  for (const n of nodes) byId.set(n.id, n);
  const childrenByParent = new Map<string, string[]>();
  const dependsOnByTask = new Map<string, string[]>();
  const unblocksByTask = new Map<string, string[]>();
  const derivedFromByTask = new Map<string, string[]>();
  const relatesToByTask = new Map<string, string[]>();
  const parentByTask = new Map<string, string>();
  const approversByTask = new Map<string, Set<string>>();

  const addUniq = (map: Map<string, string[]>, key: string, val: string): void => {
    if (!key || !val || key === val) return;
    let list = map.get(key);
    if (!list) { list = []; map.set(key, list); }
    if (!list.includes(val)) list.push(val);
  };

  for (const n of nodes) {
    const bodyParent = stripNodePrefix(asStr(n.body['parent_id']));
    if (bodyParent) {
      parentByTask.set(n.id, bodyParent);
      addUniq(childrenByParent, bodyParent, n.id);
    }
    for (const d of asStrList(n.body['depends_on'])) {
      const depId = stripNodePrefix(d);
      if (depId) {
        addUniq(dependsOnByTask, n.id, depId);
        addUniq(unblocksByTask, depId, n.id);
      }
    }
    for (const d of asStrList(n.body['derived_from'])) {
      const did = stripNodePrefix(d);
      if (did) addUniq(derivedFromByTask, n.id, did);
    }
    for (const e of n.outEdges) {
      const k = e.kind.toLowerCase();
      const dstId = stripNodePrefix(e.dst);
      if (k === 'subtask_of' || k === 'child_of' || k === 'step_of') {
        if (!parentByTask.has(n.id) && dstId) {
          parentByTask.set(n.id, dstId);
          addUniq(childrenByParent, dstId, n.id);
        }
      } else if (k === 'depends_on' && dstId) {
        addUniq(dependsOnByTask, n.id, dstId);
        addUniq(unblocksByTask, dstId, n.id);
      } else if (k === 'blocks' && dstId) {
        addUniq(unblocksByTask, n.id, dstId);
        addUniq(dependsOnByTask, dstId, n.id);
      } else if (k === 'derived_from' && dstId) {
        addUniq(derivedFromByTask, n.id, dstId);
      } else if (k === 'relates_to' && dstId) {
        addUniq(relatesToByTask, n.id, dstId);
      }
    }
    for (const e of n.inEdges) {
      const k = e.kind.toLowerCase();
      const srcId = stripNodePrefix(e.src);
      if (k === 'approves' && srcId) {
        let s = approversByTask.get(n.id);
        if (!s) { s = new Set(); approversByTask.set(n.id, s); }
        s.add(e.src);
      } else if ((k === 'subtask_of' || k === 'child_of' || k === 'step_of') && srcId) {
        addUniq(childrenByParent, n.id, srcId);
      } else if (k === 'depends_on' && srcId) {
        addUniq(unblocksByTask, n.id, srcId);
      } else if (k === 'blocks' && srcId) {
        addUniq(dependsOnByTask, n.id, srcId);
      }
    }
  }
  return {
    nodes: byId,
    childrenByParent,
    dependsOnByTask,
    unblocksByTask,
    derivedFromByTask,
    relatesToByTask,
    parentByTask,
    approversByTask,
  };
}

function taskRefEntry(id: string, idx: TaskGraphIndex, deletedIds?: ReadonlySet<string>): Record<string, unknown> {
  const n = idx.nodes.get(id);
  const isLiveTask = Boolean(n && n.deleted !== true && hasTagLc(n.tags, 'task'));
  const isDeleted = Boolean(n?.deleted === true || deletedIds?.has(id));
  const st = isLiveTask && n ? extractTaskStatusFromNode(n) : null;
  return {
    id,
    exists: isLiveTask,
    deleted: isDeleted,
    title: isLiveTask && n ? (asStr(n.body['title']).trim() || n.id) : null,
    status: st,
    resolved: st === 'done',
  };
}

function computeClientTaskRollup(node: StoreRawNode, idx: TaskGraphIndex, childrenIds: readonly string[]): Record<string, unknown> | null {
  if (!childrenIds.length) return null;
  const direct = childrenIds.map((c) => idx.nodes.get(c)).filter((n): n is StoreRawNode => Boolean(n));
  if (!direct.length) return isObj(node.body['rollup']) ? node.body['rollup'] : null;
  const direct_counts: Record<string, number> = {}, leaf_counts: Record<string, number> = {};
  for (const ch of direct) {
    const cs = extractTaskStatusFromNode(ch);
    if (cs !== 'archived' && cs !== 'cancelled') direct_counts[cs] = (direct_counts[cs] ?? 0) + 1;
  }
  let leaf_done = 0, leaf_total = 0, active_leaves = 0, descendant_decisions = 0;
  const frontier: Array<{ id: string; title: string; status: TaskStatus; active_form: string | null }> = [];
  const vis = new Set<string>([node.id]);
  const walk = (pid: string): void => {
    const kids = (idx.childrenByParent.get(pid) ?? [])
      .map((c) => idx.nodes.get(c))
      .filter((n): n is StoreRawNode => Boolean(n))
      .sort((a, b) => a.id.localeCompare(b.id));
    for (const ch of kids) {
      const st = extractTaskStatusFromNode(ch);
      if (st === 'archived' || st === 'cancelled' || vis.has(ch.id)) continue;
      vis.add(ch.id);
      if ((idx.childrenByParent.get(ch.id) ?? []).some((g) => idx.nodes.has(g))) {
        if (ch.body['decision']) descendant_decisions += 1;
        walk(ch.id);
      } else {
        leaf_counts[st] = (leaf_counts[st] ?? 0) + 1;
        leaf_total += 1;
        if (st === 'done') leaf_done += 1;
        const act = st === 'in_progress' || st === 'in_review' || st === 'approved';
        if (act) active_leaves += 1;
        if (st === 'needs_decision' || ch.body['decision']) descendant_decisions += 1;
        if ((act || st === 'needs_decision') && frontier.length < 3) {
          frontier.push({ id: ch.id, title: asStr(ch.body['title']).trim() || ch.id, status: st, active_form: asStr(ch.body['active_form']).trim() || null });
        }
      }
    }
  };
  walk(node.id);
  return { direct_counts, leaf_counts, leaf_done, leaf_total, active_leaves, live: active_leaves > 0, own_decision: Boolean(node.body['decision']), descendant_decisions, frontier };
}

function storeNodeToTaskJson(
  node: StoreRawNode,
  idx: TaskGraphIndex,
  deletedIds?: ReadonlySet<string>,
): Record<string, unknown> {
  const b = node.body;
  const status = extractTaskStatusFromNode(node);
  const priority = extractTaskPriorityFromNode(node);
  const parentId = idx.parentByTask.get(node.id) ?? null;
  const parentNode = parentId ? idx.nodes.get(parentId) : undefined;
  const parentTitle = parentNode ? (asStr(parentNode.body['title']).trim() || parentNode.id) : (asStr(b['parent_title']).trim() || null);
  const childrenIds = idx.childrenByParent.get(node.id) ?? [...asStrList(b['children_ids'])];
  const rollup = computeClientTaskRollup(node, idx, childrenIds);
  const dependsOn = idx.dependsOnByTask.get(node.id) ?? [...asStrList(b['depends_on'])];
  const unblocksIds = idx.unblocksByTask.get(node.id) ?? [];
  const derivedFrom = idx.derivedFromByTask.get(node.id) ?? [...asStrList(b['derived_from'])];
  const relatesToIds = idx.relatesToByTask.get(node.id) ?? [];
  const prerequisites = dependsOn.map((d) => taskRefEntry(d, idx, deletedIds));
  const ownerEdge = node.outEdges.find((e) => e.kind === 'assigned_to')?.dst ?? '';
  const owner = asStr(b['owner']).trim() || ownerEdge || (node.owner ? node.owner : '');
  const waitingOn = extractWaitingFromNode(node);
  const reviewers = asStrList(b['reviewers']);
  const approvers = idx.approversByTask.get(node.id);
  const reviewRaw = isObj(b['review']) ? b['review'] : null;
  const review = reviewRaw ?? (
    reviewers.length > 0 || (approvers && approvers.size > 0)
      ? {
          reviewers,
          approvals: approvers ? approvers.size : 0,
          required_approvals: typeof b['required_approvals'] === 'number' ? b['required_approvals'] : Math.max(1, reviewers.length),
          round: typeof b['review_round'] === 'number' ? b['review_round'] : 1,
        }
      : null
  );
  const publicTags = node.tags.filter((t) => !TASK_INTERNAL_STATUS_TAG_RE.test(t) && !TASK_INTERNAL_PRIO_TAG_RE.test(t));
  const truncated = isTruncatedNodeBody(b);
  const truncBytes = truncated ? truncatedBodyBytesLabel(b) : '';
  const truncNotice = truncated
    ? `Task body truncated${truncBytes}; exceeds the ${DIRECT_STORE_MAX_BODY_BYTES}-byte direct-store read limit.`
    : null;
  const pendingChange = asRefString(b['pending_change']);
  const submittedChange = asRefString(b['submitted_change']);
  const change = isObj(b['change'])
    ? b['change']
    : (pendingChange || submittedChange
      ? {
          ...(pendingChange ? { pending_change: pendingChange } : {}),
          ...(submittedChange ? { submitted_change: submittedChange } : {}),
        }
      : null);

  return {
    ...b,
    id: node.id,
    title: asStr(b['title']).trim() || (truncated ? `${node.id} (body truncated)` : node.id),
    summary: asStr(b['summary']).trim() || truncNotice,
    description: asStr(b['description']).trim() || truncNotice,
    status,
    priority,
    owner: owner || null,
    channel: asStr(b['channel']).trim() || null,
    is_container: Boolean(b['is_container']) || childrenIds.length > 0,
    tags: publicTags,
    version: node.version,
    updated_at: node.updated_at,
    parent_id: parentId,
    parent_title: parentTitle,
    children_ids: childrenIds,
    rollup,
    depends_on: dependsOn,
    blocks: unblocksIds,
    derived_from: derivedFrom,
    prerequisites,
    waiting_on: waitingOn,
    unblocks_count: unblocksIds.length,
    edges: {
      parent_id: parentId,
      depends_on: dependsOn,
      blocks: unblocksIds,
      derived_from: derivedFrom,
      relates_to: relatesToIds,
    },
    ...(review ? { review } : {}),
    ...(change ? { change } : {}),
  };
}

function storeNodeToProposalJson(node: StoreRawNode): Record<string, unknown> {
  const b = node.body;
  return {
    ...b,
    id: node.id,
    title: asStr(b['title']).trim() || node.id,
    status: asStr(b['status']).trim() || 'pending',
    updated_at: node.updated_at,
    version: node.version,
  };
}

function storeNodeToInboxJson(node: StoreRawNode): Record<string, unknown> {
  const b = node.body;
  return {
    ...b,
    id: node.id,
    kind: asStr(b['kind']).trim() || 'inbox',
    status: asStr(b['status']).trim() || 'pending',
    title: asStr(b['title']).trim() || node.id,
    updated_at: node.updated_at,
    version: node.version,
  };
}

interface StoreResponseSyncMeta {
  readonly u: string | null;
  readonly sv: number | null;
  readonly ep: string | null;
  readonly s: number | null;
  readonly pe: ParsedDomainRevEtag | null;
}

interface StoreTaggedPageResult {
  readonly nodes: readonly StoreRawNode[];
  readonly seq: number | null;
  readonly maxUpdated: number;
  readonly nextBeforeTs: number | null;
  readonly nextBeforeId: string | null;
  readonly sync: StoreResponseSyncMeta;
}

interface TasksDirectDeltaState {
  readonly g: number;
  readonly sc: TasksCacheScope;
  readonly u: string;
  readonly sv: number;
  readonly ep: string;
  readonly ae: number | null;
  readonly vs: string | null;
  readonly rt: string;
  readonly ip: boolean;
  readonly sq: number;
  readonly rq: number;
  readonly nt: number | null;
  readonly ni: string | null;
  readonly tk: Map<string, StoreRawNode>;
  readonly pr: Map<string, StoreRawNode>;
  readonly ib: Map<string, StoreRawNode>;
}

const DIRECT_DELTA_KINDS = sp('node.put node.deleted node.tags_added node.tags_removed edge.put edge.deleted');
const TASK_GRAPH_EDGES = new Set(sp('subtask_of child_of step_of depends_on blocks derived_from relates_to assigned_to approves requests_changes'));
const EMPTY_SYNC: StoreResponseSyncMeta = { u: null, sv: null, ep: null, s: null, pe: null };
const EMPTY_TAGGED_PAGE: StoreTaggedPageResult = { nodes: [], seq: null, maxUpdated: 0, nextBeforeTs: null, nextBeforeId: null, sync: EMPTY_SYNC };

function readStoreSyncMeta(res: Response): StoreResponseSyncMeta {
  const svRaw = readHeader(res, 'x-imp-store-schema-version');
  const sv = svRaw && /^\d+$/.test(svRaw) ? Number(svRaw) : null;
  return {
    u: readHeader(res, 'x-imp-store-uid'),
    sv: sv !== null && Number.isSafeInteger(sv) ? sv : null,
    ep: readHeader(res, 'x-imp-rev-epoch'),
    s: parseServerSeq(res, null),
    pe: parseDomainRevEtag(readHeader(res, 'etag')),
  };
}

async function fetchStoreTaggedNodes(
  client: TasksFetchClient,
  cfg: ResolvedDirectStoreConfig,
  tag: string,
  opts: {
    readonly limit?: number;
    readonly includeOutEdges?: boolean;
    readonly requiredTags?: readonly string[];
    readonly beforeTs?: number | null;
    readonly beforeId?: string | null;
    readonly fetch?: ((path: string, init?: RequestInit) => Promise<Response>) | undefined;
    readonly signal?: AbortSignal | undefined;
    readonly cache?: TasksOfflineCacheLike | null | undefined;
  } = {},
): Promise<StoreTaggedPageResult> {
  const queryObj: Record<string, unknown> = {
    tag,
    ...(opts.requiredTags && opts.requiredTags.length > 0 ? { require_tags: opts.requiredTags } : {}),
    exclusion: { exclude_tags: ['superseded'] },
    include_out_edges: opts.includeOutEdges ?? true,
    include_tag_entries: true,
    limit: opts.limit ?? 500,
    ...(opts.beforeTs !== undefined && opts.beforeTs !== null ? { before_ts: opts.beforeTs } : {}),
    ...(opts.beforeId ? { before_id: opts.beforeId } : {}),
  };
  const { data, res } = await storeApiPost(
    client,
    cfg,
    'query',
    { op: 'tagged_page', query: queryObj, max_body_bytes: DIRECT_STORE_MAX_BODY_BYTES },
    opts,
  );
  const result = isObj(data['result']) ? data['result'] : data;
  const rawItems = Array.isArray(result['items']) ? result['items'] : [];
  const nodes: StoreRawNode[] = [];
  for (const it of rawItems) {
    const parsed = parseStoreRawNode(it);
    if (parsed) nodes.push(parsed);
  }
  const sync = readStoreSyncMeta(res);
  const maxUpdated = nodes.reduce((mx, n) => Math.max(mx, n.updated_at), 0);
  const exhausted = result['exhausted'] !== false;
  const nextBeforeTs = !exhausted && typeof result['next_before_ts'] === 'number' ? result['next_before_ts'] : null;
  const nextBeforeId = !exhausted && typeof result['next_before_id'] === 'string' ? result['next_before_id'] : null;
  return { nodes, seq: sync.s, maxUpdated, nextBeforeTs, nextBeforeId, sync };
}

function taskMatchesQueryFilter(
  t: Record<string, unknown>,
  params: URLSearchParams,
  focusSet: ReadonlySet<string> | null,
): boolean {
  const id = asStr(t['id']);
  if (focusSet && !focusSet.has(id)) return false;
  const status = asStr(t['status']).toLowerCase();
  const statusParam = params.get('status')?.trim().toLowerCase() ?? '';
  if (statusParam) {
    const allowed = statusParam.split(',').map((s) => s.trim()).filter(Boolean);
    if (allowed.length > 0 && !allowed.includes(status)) return false;
  } else {
    if (params.get('include_archived') === 'false' && status === 'archived') return false;
    if (params.get('view')?.trim().toLowerCase() === 'explore' && status === 'done') {
      const h = (params.get('horizon') ?? '').trim().toLowerCase();
      if (h === 'now' || (!h && params.get('include_completed') === 'false')) return false;
      if (h === '24h' || h === '7d') {
        const winMs = h === '24h' ? DONE_WINDOW_24H_MS : DONE_WINDOW_WEEK_MS;
        const cat = typeof t['completed_at_ms'] === 'number' && t['completed_at_ms'] > 0
          ? t['completed_at_ms']
          : asFiniteNumber(t['updated_at'], 0);
        if (cat > 0 && Date.now() - cat > winMs) return false;
      }
    }
  }
  if (params.get('scope')?.trim().toLowerCase() === 'leaves' && t['is_container'] === true) return false;
  const ownerFilter = stripPrincipalPrefix(params.get('owner') ?? '').toLowerCase();
  if (ownerFilter) {
    const rowOwner = stripPrincipalPrefix(asStr(t['owner'])).toLowerCase();
    if (rowOwner !== ownerFilter) return false;
  }
  const chanFilter = (params.get('channel') ?? '').trim().toLowerCase();
  if (chanFilter && asStr(t['channel']).trim().toLowerCase() !== chanFilter) return false;
  const prioFilter = (params.get('priority') ?? '').trim();
  if (prioFilter && /^\d+$/.test(prioFilter) && Number(prioFilter) !== t['priority']) return false;
  const tagFilter = (params.get('tag') ?? '').trim().toLowerCase();
  if (tagFilter) {
    const tags = asStrList(t['tags']).map((x) => x.toLowerCase());
    if (!tags.includes(tagFilter)) return false;
  }
  const q = (params.get('q') ?? '').trim().toLowerCase();
  if (q) {
    const hay = [
      id,
      asStr(t['title']),
      asStr(t['summary']),
      asStr(t['description']),
      asStr(t['owner']),
      asStr(t['channel']),
      ...asStrList(t['tags']),
    ].join('\n').toLowerCase();
    if (!hay.includes(q)) return false;
  }
  return true;
}

function collectFocusSubtree(focusId: string, idx: TaskGraphIndex): Set<string> {
  const out = new Set<string>();
  const q = [focusId];
  while (q.length > 0) {
    const cur = q.shift()!;
    if (out.has(cur)) continue;
    out.add(cur);
    for (const c of idx.childrenByParent.get(cur) ?? []) q.push(c);
  }
  let p = idx.parentByTask.get(focusId);
  while (p && !out.has(p)) {
    out.add(p);
    p = idx.parentByTask.get(p);
  }
  return out;
}

function computeTaskSummaryCounts(
  tasks: readonly Record<string, unknown>[],
  proposals: readonly Record<string, unknown>[],
  inbox: readonly Record<string, unknown>[],
): Record<string, unknown> {
  const now = Date.now();
  let blocked = 0;
  let inProgress = 0;
  let todoReady = 0;
  let inReview = 0;
  let approved = 0;
  let needsDecision = 0;
  let triage = 0;
  let attention = 0;
  let active = 0;
  let open = 0;
  let done30m = 0;
  let done24h = 0;
  let pendingApprovals = 0;

  for (const t of tasks) {
    const st = asStr(t['status']).toLowerCase();
    const tags = asStrList(t['tags']).map((x) => x.toLowerCase());
    if (st === 'done') {
      const cat = typeof t['completed_at_ms'] === 'number' ? t['completed_at_ms'] : asFiniteNumber(t['updated_at'], 0);
      if (cat > 0 && now - cat <= DONE_WINDOW_30M_MS) done30m += 1;
      if (cat > 0 && now - cat <= DONE_WINDOW_24H_MS) done24h += 1;
      continue;
    }
    if (st === 'archived' || st === 'cancelled') continue;
    open += 1;
    if (st === 'blocked') blocked += 1;
    else if (st === 'in_progress') { inProgress += 1; active += 1; }
    else if (st === 'in_review') { inReview += 1; active += 1; }
    else if (st === 'approved') { approved += 1; active += 1; }
    else if (st === 'todo') { todoReady += 1; }
    else if (st === 'needs_decision') { needsDecision += 1; attention += 1; }

    const defUntil = typeof t['deferred_until_ms'] === 'number' ? t['deferred_until_ms'] : 0;
    const isDeferred = defUntil > now;
    if (!isDeferred) {
      if (t['decision'] && st !== 'needs_decision') { needsDecision += 1; attention += 1; }
      else if (st === 'blocked') { attention += 1; }
      else if (tags.includes('triage')) { triage += 1; attention += 1; }
    }
  }

  const pendingProposals = proposals.filter((p) => asStr(p['status']).toLowerCase() === 'pending').length;
  for (const it of inbox) {
    if (asStr(it['status']).toLowerCase() !== 'pending') continue;
    if (asStr(it['kind']).toLowerCase() === TASKS_TOOL_ACCESS_KIND) pendingApprovals += 1;
  }
  const totalNeedsYou = attention + pendingProposals + pendingApprovals;
  const tone = blocked > 0 ? 'danger' : totalNeedsYou > 0 ? 'warn' : 'neutral';
  return {
    count: totalNeedsYou,
    hidden: totalNeedsYou === 0,
    preset: 'needs_you',
    tone,
    blocked_count: blocked,
    in_progress_count: inProgress,
    needs_decision_count: needsDecision,
    attention_count: attention,
    proposal_count: pendingProposals,
    pending_tool_access_count: pendingApprovals,
    active_count: active,
    open_count: open,
    todo_ready_count: todoReady,
    running_count: inProgress,
    done_30m_count: done30m,
    done_24h_count: done24h,
    total: open,
    needs_you_counts: {
      decisions: needsDecision,
      reviews: inReview,
      triage,
      blocked,
      proposals: pendingProposals,
      approvals: pendingApprovals,
      total: totalNeedsYou,
    },
    stage_counts: {
      ready: todoReady,
      running: inProgress,
      review: inReview,
      approved,
      blocked,
      done_30m: done30m,
    },
  };
}

function maxSeqOrNull(...seqs: ReadonlyArray<number | null | undefined>): number | null {
  let best: number | null = null;
  for (const s of seqs) {
    if (typeof s === 'number' && Number.isSafeInteger(s) && s >= 0) {
      best = best === null ? s : Math.max(best, s);
    }
  }
  return best;
}

async function fetchStoreTableRevsTag(
  client: TasksFetchClient,
  cfg: ResolvedDirectStoreConfig,
  tables: readonly string[],
  opts: {
    readonly fetch?: ((path: string, init?: RequestInit) => Promise<Response>) | undefined;
    readonly signal?: AbortSignal | undefined;
    readonly cache?: TasksOfflineCacheLike | null | undefined;
  } = {},
): Promise<string> {
  try {
    const { data } = await storeApiPost(client, cfg, 'table_revs', { tables }, opts);
    const revs = isObj(data['revs']) ? data['revs'] : null;
    if (!revs) return '';
    return tables.map((t) => `${t}=${String(revs[t] ?? 0)}`).join(',');
  } catch (err) {
    if (err instanceof TaskApiError && (err.status === 401 || err.aborted)) {
      throw err;
    }
    return '';
  }
}

function buildDirectEtag(kind: string, storeId: string, serverSeq: number | null, fallbackTs: number, revTag = ''): string {
  const verPart = serverSeq !== null ? `seq:${serverSeq}` : `ts:${fallbackTs}`;
  return revTag ? `W/"${kind}:${storeId}:${verPart}:${revTag}"` : `W/"${kind}:${storeId}:${verPart}"`;
}

const safeSeq = (v: unknown): number | null => (typeof v === 'number' && Number.isSafeInteger(v) && v >= 0 ? v : null);
const extractSnap = (data: Record<string, unknown>): Record<string, unknown> | null =>
  isObj(data['result']) && isObj(data['result']['Snapshot']) ? data['result']['Snapshot'] : isObj(data['Snapshot']) ? data['Snapshot'] : null;
const maybe304 = (opts: TasksJsonGetOptions, etag: string, serverSeq: number | null): TasksJsonGetResult | null =>
  !opts.bypassEtag && opts.etag?.trim() === etag && opts.cachedRaw !== undefined
    ? { status: 304, notModified: true, raw: opts.cachedRaw, etag, serverSeq }
    : null;
const subFetchOpts = (opts: TasksJsonGetOptions) => ({ fetch: opts.fetch, signal: opts.signal, cache: opts.cache });
const hasTagLc = (tags: readonly string[], w: string): boolean => tags.some((t) => t.toLowerCase() === w);
const modEdgeList = (list: readonly StoreRawEdge[], e: StoreRawEdge, dstId: string, put: boolean): StoreRawEdge[] => {
  const out = list.filter((x) => !(x.src === e.src && stripNodePrefix(x.dst) === dstId && (!e.kind || x.kind === e.kind)));
  if (put) out.push(e);
  return out;
};
const scopedTasksEtag = (storeId: string, d: TasksDirectDeltaState, revTag: string): string =>
  `W/"tasks:${storeId}:${d.ep}:${d.ae ?? 0}:${d.vs ?? ''}:r${d.rq}${revTag ? `:${revTag}` : ''}"`;

function evictDeniedTasksList(
  client: TasksFetchClient,
  scope: TasksCacheScope,
  parsedUrl: URL,
  deltaKey: string,
  cache?: TasksOfflineCacheLike | null,
): void {
  const st = getClientStore(client, false);
  if (st) {
    st.directDelta.delete(deltaKey);
    for (const [k, e] of [...st.pageMirror]) if (e.kind === 'tasks' && mirrorMatchesScope(e, scope)) st.pageMirror.delete(k);
    maybeReleasePurgeSubscription(st);
  }
  if (cache && typeof cache.deletePage === 'function' && cacheMatchesScope(cache, scope)) {
    const q = parsedUrl.searchParams, exp = q.get('view')?.trim().toLowerCase() === 'explore';
    const bfk = tasksListFilterKey(q.get('include_archived') === 'true', scope.storeId);
    const rawH = (q.get('horizon') ?? '').trim().toLowerCase();
    const h = rawH === '24h' || rawH === '7d' || rawH === 'all' || rawH === 'now'
      ? rawH
      : (q.get('include_completed') === 'true' ? 'all' : 'now');
    const fk = exp ? `${bfk}&mode=explore&horizon=${h}` : bfk;
    void cache.deletePage(tasksListPageKey(fk, 500, null)).catch(() => undefined);
  }
}

async function tryApplyTasksDirectDelta(
  client: TasksFetchClient,
  cfg: ResolvedDirectStoreConfig,
  ex: TasksDirectDeltaState,
  opts: TasksJsonGetOptions,
): Promise<{ readonly next: TasksDirectDeltaState; readonly revTag: string } | null> {
  const po = subFetchOpts(opts);
  let curSince = ex.sq, revTag = '', ae = ex.ae;
  const evs: Record<string, unknown>[] = [];

  for (let p = 0; p < 4; p += 1) {
    const epP = storeApiPost(client, cfg, 'query', {
      op: 'events_page',
      query: { since_seq: curSince, rev_epoch: ex.ep, ...(ae !== null ? { acl_epoch: ae } : {}), kinds: DIRECT_DELTA_KINDS, limit: 500 },
    }, po);
    let r: { readonly data: Record<string, unknown>; readonly res: Response };
    try {
      if (p === 0) [r, revTag] = await Promise.all([epP, fetchStoreTableRevsTag(client, cfg, ['store_members'], opts)]);
      else r = await epP;
    } catch (err) {
      if (err instanceof TaskApiError && err.status === 400) return null;
      throw err;
    }
    const res = isObj(r.data['result']) ? r.data['result'] : null;
    if ((p === 0 && revTag !== ex.rt) || !res || res['resync_required'] === true || res['truncated'] === true) return null;
    const sy = readStoreSyncMeta(r.res), resAe = safeSeq(res['acl_epoch']);
    if (
      (asStr(res['store_uid']).trim() || sy.u) !== ex.u
      || (safeSeq(res['schema_version']) ?? sy.sv) !== ex.sv
      || (asStr(res['rev_epoch']).trim() || sy.ep) !== ex.ep
      || (ae !== null && (resAe ?? sy.pe?.viewerRev ?? null) !== ae)
      || (sy.u && sy.u !== ex.u) || (sy.sv !== null && sy.sv !== ex.sv) || (sy.ep && sy.ep !== ex.ep)
      || (sy.pe && ((ex.vs && sy.pe.viewerScope !== ex.vs) || (ae !== null && sy.pe.viewerRev !== ae)))
    ) return null;
    if (ae === null) ae = resAe ?? sy.pe?.viewerRev ?? null;
    if (Array.isArray(res['events'])) for (const e of res['events']) if (isObj(e)) evs.push(e);
    const ns = safeSeq(res['next_since']), more = res['has_more'] === true;
    if (ns === null || (more && (ns <= curSince || p === 3))) return null;
    curSince = Math.max(curSince, ns);
    if (!more) break;
  }

  const tk = new Map(ex.tk), pr = new Map(ex.pr), ib = new Map(ex.ib);
  const bf = new Map<string, boolean>(), pendIn = new Map<string, Array<[StoreRawEdge, string, boolean]>>();
  let rq = ex.rq, rmTask = false;
  const clsOf = (tags: readonly string[]) => {
    const x = hasTagLc(tags, 'superseded');
    return { t: !x && hasTagLc(tags, 'task'), p: !x && ex.ip && hasTagLc(tags, 'task_proposal'), i: !x && ex.ip && hasTagLc(tags, 'inbox') };
  };
  const delTask = (id: string): void => {
    if (!tk.delete(id)) return;
    rmTask = true;
    for (const [k, n] of tk) if (n.inEdges.some((e) => stripNodePrefix(e.src) === id)) tk.set(k, { ...n, inEdges: n.inEdges.filter((e) => stripNodePrefix(e.src) !== id) });
  };
  const putMaps = (id: string, node: StoreRawNode | null, c: { t: boolean; p: boolean; i: boolean }): void => {
    if (node && c.t) tk.set(id, node); else delTask(id);
    if (node && c.p) pr.set(id, node); else pr.delete(id);
    if (node && c.i) ib.set(id, node); else ib.delete(id);
  };
  const NONE = { t: false, p: false, i: false };

  for (const rawEv of evs) {
    const seq = safeSeq(rawEv['seq']), k = asStr(rawEv['kind']).trim();
    if (seq === null || seq <= ex.sq || !k) continue;
    const pl = isObj(rawEv['payload']) ? rawEv['payload'] : {}, tgt = asStr(rawEv['target']).trim(), ts = fin(rawEv['created_at']) ?? 0;

    if (k.startsWith('node.')) {
      const id = asStr(pl['id']).trim() || tgt;
      if (!id) continue;
      const cur = tk.get(id) ?? pr.get(id) ?? ib.get(id), ver = fin(pl['version']);
      if (cur && ver !== null && ver < cur.version) continue;
      if (k === 'node.deleted') {
        if (cur || bf.has(id)) { rq = Math.max(rq, seq); putMaps(id, null, NONE); bf.delete(id); }
        continue;
      }
      const tags = k === 'node.put' || Array.isArray(pl['tags'])
        ? asStrList(pl['tags'])
        : k === 'node.tags_added'
          ? [...new Set([...(cur?.tags ?? []), ...asStrList(pl['delta'])])]
          : (cur?.tags ?? []).filter((t) => !asStrList(pl['delta']).includes(t));
      const c = clsOf(tags);
      if (!cur && !c.t && !c.p && !c.i && !bf.has(id)) continue;
      rq = Math.max(rq, seq);
      if (!c.t && !c.p && !c.i) { putMaps(id, null, NONE); bf.delete(id); continue; }
      if (k === 'node.put' ? (pl['body_omitted'] === true || !isObj(pl['body']) || isTruncatedNodeBody(pl['body']) || (c.t && Boolean(cur) && !tk.has(id))) : (!cur || bf.has(id) || (c.t && !tk.has(id)))) {
        bf.set(id, (bf.get(id) ?? false) || c.t);
        if (!c.t) delTask(id);
        if (!c.p) pr.delete(id);
        if (!c.i) ib.delete(id);
        continue;
      }
      bf.delete(id);
      putMaps(
        id,
        k === 'node.put'
          ? { id, owner: asStr(pl['owner']).trim() || cur?.owner || '', tags, body: pl['body'] as Record<string, unknown>, version: ver ?? cur?.version ?? 1, updated_at: ts || cur?.updated_at || 0, outEdges: cur?.outEdges ?? [], inEdges: cur?.inEdges ?? [] }
          : { ...cur!, tags, version: ver ?? cur!.version, updated_at: ts || cur!.updated_at },
        c,
      );
    } else if (k === 'edge.put' || k === 'edge.deleted') {
      const src = asStr(pl['src']).trim(), dst = asStr(pl['dst']).trim() || tgt, ek = asStr(pl['kind']).trim(), ekl = ek.toLowerCase();
      if (!src || !dst || !ek || !TASK_GRAPH_EDGES.has(ekl)) continue;
      const sId = stripNodePrefix(src), dId = stripNodePrefix(dst), sn = tk.get(sId), dn = tk.get(dId), spnd = bf.has(sId), dpnd = bf.has(dId);
      if (!sn && !dn && !spnd && !dpnd) continue;
      rq = Math.max(rq, seq);
      const edge: StoreRawEdge = { src, dst, kind: ek, created_at: ts }, put = k === 'edge.put';
      const inOnly = ekl === 'approves' || ekl === 'requests_changes';
      if (sn) tk.set(sId, { ...sn, outEdges: modEdgeList(sn.outEdges, edge, dId, put) });
      if (dn && (inOnly || (!sn && !spnd) || !put)) tk.set(dId, { ...dn, inEdges: modEdgeList(dn.inEdges, edge, dId, put) });
      else if (dpnd && (inOnly || (!sn && !spnd))) (pendIn.get(dId) ?? (pendIn.set(dId, []), pendIn.get(dId)!)).push([edge, dId, put]);
    }
  }

  if ((rmTask && ex.nt !== null) || bf.size > 50) return null;
  const ents = [...bf.entries()];
  for (let i = 0; i < ents.length; i += 32) {
    const reads: Record<string, unknown>[] = [], b: Array<[string, number, number]> = [];
    for (const [id, needOut] of ents.slice(i, i + 32)) {
      const ns = reads.length; reads.push({ Node: { id } });
      const es = needOut ? reads.length : -1;
      if (needOut) reads.push({ Edges: { src: id } });
      b.push([id, ns, es]);
    }
    const { data } = await storeApiPost(
      client,
      cfg,
      'read',
      { op: 'read', read: { Snapshot: { reads } }, max_body_bytes: DIRECT_STORE_MAX_BODY_BYTES },
      po,
    );
    const snap = extractSnap(data), res = snap && Array.isArray(snap['results']) ? snap['results'] : null;
    if (!res) return null;
    for (const [id, ns, es] of b) {
      const rn = isObj(res[ns]) && isObj(res[ns]!['Node']) ? res[ns]!['Node'] : null;
      const re = es >= 0 && isObj(res[es]) && Array.isArray(res[es]!['Edges']) ? res[es]!['Edges'] : [];
      const pn = rn && rn['deleted'] !== true ? parseStoreRawNode({ node: rn, out_edges: re }) : null;
      if (!pn) { putMaps(id, null, NONE); continue; }
      let inEdges = tk.get(id)?.inEdges ?? [];
      for (const [e, d, put] of pendIn.get(id) ?? []) inEdges = modEdgeList(inEdges, e, d, put);
      putMaps(id, { ...pn, inEdges }, clsOf(pn.tags));
    }
  }
  return rmTask && ex.nt !== null ? null : { next: { ...ex, ae, sq: curSince, rq, tk, pr, ib }, revTag };
}

function projectTasksListRaw(
  cfg: ResolvedDirectStoreConfig,
  parsedUrl: URL,
  taskNodes: readonly StoreRawNode[],
  propNodes: readonly StoreRawNode[],
  inboxNodes: readonly StoreRawNode[],
  nextBeforeTs: number | null,
  nextBeforeId: string | null,
  dagEpoch: number,
): JsonObject {
  const idx = buildTaskGraphIndex(taskNodes);
  const allTasks = taskNodes.map((n) => storeNodeToTaskJson(n, idx));
  const focusParam = (parsedUrl.searchParams.get('focus') ?? '').trim();
  const focusSet = focusParam ? collectFocusSubtree(stripNodePrefix(focusParam), idx) : null;
  const filteredTasks = allTasks.filter((t) => taskMatchesQueryFilter(t, parsedUrl.searchParams, focusSet));
  const limitRaw = Number(parsedUrl.searchParams.get('limit') ?? '');
  const limit = Number.isFinite(limitRaw) && limitRaw > 0 ? Math.min(500, Math.trunc(limitRaw)) : filteredTasks.length;
  const proposals = propNodes.map(storeNodeToProposalJson).filter((p) => asStr(p['status']).toLowerCase() === 'pending');
  const pendingApprovals: Record<string, unknown>[] = [], inboxItems: Record<string, unknown>[] = [];
  for (const n of inboxNodes) {
    const it = storeNodeToInboxJson(n);
    if (asStr(it['status']).toLowerCase() !== 'pending') continue;
    (asStr(it['kind']).toLowerCase() === TASKS_TOOL_ACCESS_KIND ? pendingApprovals : inboxItems).push(it);
  }
  const summaryOnly = (parsedUrl.searchParams.get('fields') ?? '').trim().toLowerCase() === 'summary';
  const pageTasks = filteredTasks.slice(0, limit).map((t) => {
    if (!summaryOnly) return t;
    const { description: _d, acceptance: _a, steps: _s, ...rest } = t;
    return rest;
  });
  const hasMore = Boolean(nextBeforeId) || filteredTasks.length > pageTasks.length;
  return {
    ok: true,
    store_id: cfg.storeId,
    tasks: pageTasks as unknown as JsonValue,
    total: filteredTasks.length,
    has_more: hasMore,
    next_cursor_ts: nextBeforeTs,
    next_cursor_id: nextBeforeId,
    proposals: proposals as unknown as JsonValue,
    triage_items: [] as unknown as JsonValue,
    inbox_items: inboxItems as unknown as JsonValue,
    pending_approvals: pendingApprovals as unknown as JsonValue,
    pending_tool_access_count: pendingApprovals.length,
    nudge_enabled: true,
    dag_epoch: dagEpoch,
  };
}

function tryArmDeltaState(
  g: number,
  sc: TasksCacheScope,
  ip: boolean,
  rt: string,
  taskRes: StoreTaggedPageResult,
  propRes: StoreTaggedPageResult,
  inboxRes: StoreTaggedPageResult,
): TasksDirectDeltaState | null {
  const subs = ip ? [taskRes, propRes, inboxRes] : [taskRes];
  const { u, sv, ep } = taskRes.sync;
  if (!u || sv === null || !ep) return null;
  let sq = Number.MAX_SAFE_INTEGER, ae: number | null = null, vs: string | null = null, dr: number | null = null;
  for (const sub of subs) {
    const s = sub.sync;
    if (s.u !== u || s.sv !== sv || s.ep !== ep || s.s === null) return null;
    if (s.s < sq) sq = s.s;
    if (s.pe) {
      if ((ae !== null && s.pe.viewerRev !== ae) || (vs !== null && s.pe.viewerScope !== vs)) return null;
      ae = s.pe.viewerRev; vs = s.pe.viewerScope;
      dr = dr === null ? s.pe.domainRev : Math.max(dr, s.pe.domainRev);
    }
  }
  return sq < Number.MAX_SAFE_INTEGER
    ? {
        g, sc, u, sv, ep, ae, vs, rt, ip, sq, rq: dr ?? sq, nt: taskRes.nextBeforeTs, ni: taskRes.nextBeforeId,
        tk: new Map(taskRes.nodes.map((n) => [n.id, n])),
        pr: new Map(propRes.nodes.map((n) => [n.id, n])),
        ib: new Map(inboxRes.nodes.map((n) => [n.id, n])),
      }
    : null;
}

async function buildTasksListResponseFromStore(
  client: TasksFetchClient,
  cfg: ResolvedDirectStoreConfig,
  parsedUrl: URL,
  opts: TasksJsonGetOptions,
): Promise<TasksJsonGetResult> {
  const q = parsedUrl.searchParams;
  const includeProps = q.get('include_proposals') !== 'false';
  const beforeTsRaw = Number(q.get('before_ts') ?? q.get('cursor_ts') ?? '');
  const beforeTs = Number.isFinite(beforeTsRaw) && beforeTsRaw > 0 ? Math.trunc(beforeTsRaw) : null;
  const beforeId = (q.get('before_id') ?? q.get('cursor_id') ?? '').trim() || null;
  const uncursored = beforeTs === null && !beforeId;
  const scope = opts.scope ?? resolveTasksCacheScope({
    client, storeId: cfg.storeId, ...(opts.cache !== undefined ? { cache: opts.cache } : {}), ...(cfg.principal ? { viewer: cfg.principal } : {}),
  });
  const store = getClientStore(client, true), startEp = store.epoch, opSeq = ++store.writeSeq;
  const scopePrefix = `${scope.instanceId}\0${scope.principalHash}\0${(q.get('store_id') ?? '').trim() || cfg.storeId}\0${scope.viewer || cfg.principal || ''}\0`;
  for (const k of [...store.directDelta.keys()]) if (!k.startsWith(scopePrefix)) store.directDelta.delete(k);
  const deltaKey = `${scopePrefix}${includeProps ? 1 : 0}`;
  const putDelta = (next: TasksDirectDeltaState): void => {
    if (store.epoch !== startEp) return;
    const cur = store.directDelta.get(deltaKey);
    if (cur && cur.g > opSeq) return;
    store.directDelta.set(deltaKey, { ...next, g: opSeq });
    ensurePurgeSubscription(store);
  };

  try {
    const ex = uncursored && !opts.bypassEtag ? store.directDelta.get(deltaKey) : undefined;
    if (ex) {
      const dr = await tryApplyTasksDirectDelta(client, cfg, ex, opts);
      if (dr) {
        putDelta(dr.next);
        const st = dr.next, etag = scopedTasksEtag(cfg.storeId, st, dr.revTag);
        return maybe304(opts, etag, st.sq) ?? {
          status: 200, notModified: false, etag, serverSeq: st.sq,
          raw: projectTasksListRaw(cfg, parsedUrl, [...st.tk.values()], [...st.pr.values()], [...st.ib.values()], st.nt, st.ni, st.sq),
        };
      }
      if (store.epoch === startEp && store.directDelta.get(deltaKey)?.g === ex.g) store.directDelta.delete(deltaKey);
    }

    const so = subFetchOpts(opts);
    const [taskRes, propRes, inboxRes, revTag] = await Promise.all([
      fetchStoreTaggedNodes(client, cfg, 'task', { limit: 500, includeOutEdges: true, beforeTs, beforeId, ...so }),
      includeProps ? fetchStoreTaggedNodes(client, cfg, 'task_proposal', { limit: 100, includeOutEdges: false, ...so }) : Promise.resolve(EMPTY_TAGGED_PAGE),
      includeProps ? fetchStoreTaggedNodes(client, cfg, 'inbox', { limit: 100, includeOutEdges: false, ...so }) : Promise.resolve(EMPTY_TAGGED_PAGE),
      fetchStoreTableRevsTag(client, cfg, ['store_members'], opts),
    ]);
    const serverSeq = maxSeqOrNull(taskRes.seq, propRes.seq, inboxRes.seq);
    const maxUpdated = Math.max(taskRes.maxUpdated, propRes.maxUpdated, inboxRes.maxUpdated);
    const armed = uncursored ? tryArmDeltaState(opSeq, scope, includeProps, revTag, taskRes, propRes, inboxRes) : null;
    if (armed) putDelta(armed);
    const etag = armed ? scopedTasksEtag(cfg.storeId, armed, revTag) : buildDirectEtag('tasks', cfg.storeId, serverSeq, maxUpdated, revTag);
    return maybe304(opts, etag, serverSeq) ?? {
      status: 200, notModified: false, etag, serverSeq,
      raw: projectTasksListRaw(cfg, parsedUrl, taskRes.nodes, propRes.nodes, inboxRes.nodes, taskRes.nextBeforeTs, taskRes.nextBeforeId, serverSeq ?? maxUpdated),
    };
  } catch (err) {
    if (err instanceof TaskApiError && err.status === 403) evictDeniedTasksList(client, scope, parsedUrl, deltaKey, opts.cache);
    throw err;
  }
}

async function buildTaskDetailResponseFromStore(
  client: TasksFetchClient,
  cfg: ResolvedDirectStoreConfig,
  taskId: string,
  opts: TasksJsonGetOptions,
): Promise<TasksJsonGetResult> {
  const [{ data: readData, res: readRes }, taskPage] = await Promise.all([
    storeApiPost(
      client,
      cfg,
      'read',
      {
        op: 'read',
        read: {
          Snapshot: {
            reads: [
              { Node: { id: taskId } },
              { Edges: { src: taskId } },
              { Edges: { dst: `node:${taskId}` } },
            ],
          },
        },
        max_body_bytes: DIRECT_STORE_MAX_BODY_BYTES,
      },
      opts,
    ),
    fetchStoreTaggedNodes(client, cfg, 'task', { limit: 500, includeOutEdges: true, fetch: opts.fetch, signal: opts.signal, cache: opts.cache }),
  ]);

  const snap = extractSnap(readData);
  const snapResults = snap && Array.isArray(snap['results']) ? snap['results'] : [];
  const nodeHit = isObj(snapResults[0]) && isObj(snapResults[0]['Node']) ? snapResults[0]['Node'] : null;
  const outEdgeRaw = isObj(snapResults[1]) && Array.isArray(snapResults[1]['Edges']) ? snapResults[1]['Edges'] : [];
  const inEdgeRaw = isObj(snapResults[2]) && Array.isArray(snapResults[2]['Edges']) ? snapResults[2]['Edges'] : [];

  const parsedTarget = nodeHit
    ? parseStoreRawNode({ node: nodeHit, out_edges: outEdgeRaw, in_edges: inEdgeRaw })
    : taskPage.nodes.find((n) => n.id === taskId) ?? null;

  if (!parsedTarget) {
    throw new TaskApiError(`Task '${taskId}' not found`, { status: 404, code: 'E_NOT_FOUND' });
  }

  const baseNodes = taskPage.nodes.filter((n) => n.id !== taskId);
  const presentIds = new Set<string>([taskId]);
  for (const n of baseNodes) presentIds.add(n.id);

  // Collect linked task IDs absent from the newest-500 page and hydrate in bounded Snapshot batches.
  const missingIds: string[] = [];
  const seenMissing = new Set<string>();
  const maybeQueueMissing = (raw: string): void => {
    const id = stripNodePrefix(raw);
    if (!id || DIRECT_STORE_NON_NODE_HANDLE_RE.test(id) || presentIds.has(id) || seenMissing.has(id)) return;
    seenMissing.add(id);
    missingIds.push(id);
  };
  maybeQueueMissing(asStr(parsedTarget.body['parent_id']));
  for (const d of asStrList(parsedTarget.body['depends_on'])) maybeQueueMissing(d);
  for (const e of parsedTarget.outEdges) {
    if (DIRECT_STORE_DETAIL_NEIGHBOR_EDGES.has(e.kind.toLowerCase())) maybeQueueMissing(e.dst);
  }
  for (const e of parsedTarget.inEdges) {
    const k = e.kind.toLowerCase();
    if (k !== 'relates_to' && DIRECT_STORE_DETAIL_NEIGHBOR_EDGES.has(k)) maybeQueueMissing(e.src);
  }

  const hydratedNodes: StoreRawNode[] = [];
  const deletedNeighborIds = new Set<string>();
  let hydrateSeq: number | null = null;
  let maxHydratedUpdated = 0;
  let hydrateDegraded = false;
  const toHydrate = missingIds.slice(0, DIRECT_STORE_DETAIL_HYDRATE_MAX);
  for (let i = 0; i < toHydrate.length; i += DIRECT_STORE_MAX_SNAPSHOT_READS) {
    const chunk = toHydrate.slice(i, i + DIRECT_STORE_MAX_SNAPSHOT_READS);
    try {
      const { data: hData, res: hRes } = await storeApiPost(
        client,
        cfg,
        'read',
        {
          op: 'read',
          read: { Snapshot: { reads: chunk.map((id) => ({ Node: { id } })) } },
          max_body_bytes: DIRECT_STORE_MAX_BODY_BYTES,
        },
        opts,
      );
      const hSnap = extractSnap(hData);
      hydrateSeq = maxSeqOrNull(hydrateSeq, parseServerSeq(hRes, null), safeSeq(hSnap?.['seq']));
      const hResults = hSnap && Array.isArray(hSnap['results']) ? hSnap['results'] : [];
      for (let j = 0; j < chunk.length; j += 1) {
        const hit = isObj(hResults[j]) && isObj(hResults[j]!['Node']) ? hResults[j]!['Node'] : null;
        if (!hit) continue;
        if (hit['deleted'] === true) {
          deletedNeighborIds.add(chunk[j]!);
          continue;
        }
        const parsed = parseStoreRawNode({ node: hit });
        if (!parsed) continue;
        if (parsed.deleted === true) {
          deletedNeighborIds.add(parsed.id);
          continue;
        }
        if (hasTagLc(parsed.tags, 'task')) {
          hydratedNodes.push(parsed);
          maxHydratedUpdated = Math.max(maxHydratedUpdated, parsed.updated_at);
        }
      }
    } catch (err) {
      if (err instanceof TaskApiError && (err.status === 401 || err.aborted)) throw err;
      // Preserve graceful Unavailable stubs if a hydration batch fails without poisoning ETag/304.
      hydrateDegraded = true;
    }
  }

  const mergedNodes = [...baseNodes, ...hydratedNodes, parsedTarget];
  const idx = buildTaskGraphIndex(mergedNodes);
  const taskJson = storeNodeToTaskJson(parsedTarget, idx, deletedNeighborIds);

  const threadId = asStr(taskJson['discussion_thread_id'] ?? taskJson['thread_id']).trim();
  const threadMessages: Record<string, unknown>[] = [];
  let treeSeq: number | null = null;
  let maxThreadUpdated = 0;
  if (threadId) {
    try {
      const { data: treeData, res: treeRes } = await storeApiPost(
        client,
        cfg,
        'query',
        {
          op: 'incoming_tree',
          query: {
            root_id: threadId,
            edge_kinds: ['replies_to'],
            exclusion: { exclude_tags: ['superseded'] },
            limit: 100,
          },
          max_body_bytes: DIRECT_STORE_MAX_BODY_BYTES,
        },
        opts,
      );
      treeSeq = parseServerSeq(treeRes, null);
      const treeResBody = isObj(treeData['result']) ? treeData['result'] : treeData;
      const treeItems = Array.isArray(treeResBody['items']) ? treeResBody['items'] : [];
      for (const item of treeItems) {
        const msgNode = parseStoreRawNode(item);
        if (!msgNode) continue;
        maxThreadUpdated = Math.max(maxThreadUpdated, msgNode.updated_at);
        const bodyText = asStr(msgNode.body['text'] ?? msgNode.body['body'] ?? msgNode.body['content']).trim();
        if (!bodyText) continue;
        threadMessages.push({
          id: msgNode.id,
          author: asStr(msgNode.body['author']).trim() || msgNode.owner || 'unknown',
          body: bodyText,
          thread_id: threadId,
          node_id: msgNode.id,
          created_at: msgNode.updated_at,
          ...(asStr(msgNode.body['client_op_id']).trim() ? { client_op_id: asStr(msgNode.body['client_op_id']).trim() } : {}),
        });
      }
    } catch {
      // Linked discussion thread may not exist yet.
    }
  }

  const ancestors: Record<string, unknown>[] = [];
  let curParent = idx.parentByTask.get(taskId);
  const seenAnc = new Set<string>([taskId]);
  while (curParent && !seenAnc.has(curParent)) {
    seenAnc.add(curParent);
    const pn = idx.nodes.get(curParent);
    if (pn) ancestors.unshift(storeNodeToTaskJson(pn, idx));
    curParent = idx.parentByTask.get(curParent);
  }
  const children = (idx.childrenByParent.get(taskId) ?? [])
    .map((cid) => idx.nodes.get(cid))
    .filter((n): n is StoreRawNode => Boolean(n && n.deleted !== true && hasTagLc(n.tags, 'task')))
    .map((n) => storeNodeToTaskJson(n, idx, deletedNeighborIds));
  const relatesTo = idx.relatesToByTask.get(taskId) ?? [];
  const related = relatesTo.map((r) => taskRefEntry(r, idx, deletedNeighborIds));
  const unblocks = (idx.unblocksByTask.get(taskId) ?? []).map((u) => taskRefEntry(u, idx, deletedNeighborIds));

  const snapSeq = safeSeq(snap?.['seq']);
  const serverSeq = maxSeqOrNull(parseServerSeq(readRes, null), snapSeq, taskPage.seq, hydrateSeq, treeSeq);
  const maxEdgeTs = [...parsedTarget.inEdges, ...parsedTarget.outEdges].reduce((mx, e) => Math.max(mx, e.created_at), 0);
  const fallbackTs = Math.max(parsedTarget.updated_at, taskPage.maxUpdated, maxHydratedUpdated, maxThreadUpdated, maxEdgeTs);
  const etag = hydrateDegraded ? null : buildDirectEtag(`task:${taskId}`, cfg.storeId, serverSeq, fallbackTs);
  const hit304 = etag ? maybe304(opts, etag, serverSeq) : null;
  if (hit304) return hit304;

  const reviewHistory = parsedTarget.inEdges
    .filter((e) => e.kind === 'approves' || e.kind === 'requests_changes')
    .map((e) => ({
      reviewer: e.src,
      verdict: e.kind === 'approves' ? 'approve' : 'changes',
      comment: null,
      at: e.created_at,
    }));

  const raw: JsonObject = {
    store_id: cfg.storeId,
    task: taskJson as unknown as JsonValue,
    parent_id: taskJson['parent_id'] as JsonValue,
    children_ids: taskJson['children_ids'] as JsonValue,
    depends_on: taskJson['depends_on'] as JsonValue,
    derived_from: taskJson['derived_from'] as JsonValue,
    prerequisites: taskJson['prerequisites'] as JsonValue,
    children: children as unknown as JsonValue,
    ancestors: ancestors as unknown as JsonValue,
    relates_to: relatesTo as unknown as JsonValue,
    related: related as unknown as JsonValue,
    unblocks: unblocks as unknown as JsonValue,
    review_history: reviewHistory as unknown as JsonValue,
    thread_id: (threadId || null) as JsonValue,
    discussion_thread_id: (threadId || null) as JsonValue,
    thread_channel: taskJson['channel'] as JsonValue,
    shared_thread: false,
    thread: threadMessages as unknown as JsonValue,
    activity_thread_id: null,
    activity_thread: [] as unknown as JsonValue,
    nudge_enabled: true,
    timeline: [] as unknown as JsonValue,
  };
  return { status: 200, notModified: false, raw, etag, serverSeq };
}

async function buildTasksSummaryFromStore(
  client: TasksFetchClient,
  cfg: ResolvedDirectStoreConfig,
  opts: TasksJsonGetOptions,
): Promise<TasksJsonGetResult> {
  const so = subFetchOpts(opts);
  const [taskRes, propRes, inboxRes] = await Promise.all([
    fetchStoreTaggedNodes(client, cfg, 'task', { limit: 500, includeOutEdges: false, ...so }),
    fetchStoreTaggedNodes(client, cfg, 'task_proposal', { limit: 100, includeOutEdges: false, ...so }),
    fetchStoreTaggedNodes(client, cfg, 'inbox', { limit: 100, includeOutEdges: false, ...so }),
  ]);
  const serverSeq = maxSeqOrNull(taskRes.seq, propRes.seq, inboxRes.seq);
  const maxUpdated = Math.max(taskRes.maxUpdated, propRes.maxUpdated, inboxRes.maxUpdated);
  const etag = buildDirectEtag('summary', cfg.storeId, serverSeq, maxUpdated);
  const hit304 = maybe304(opts, etag, serverSeq);
  if (hit304) return hit304;
  const idx = buildTaskGraphIndex(taskRes.nodes);
  const tasks = taskRes.nodes.map((n) => storeNodeToTaskJson(n, idx));
  const proposals = propRes.nodes.map(storeNodeToProposalJson);
  const inbox = inboxRes.nodes.map(storeNodeToInboxJson);
  const raw = {
    ...computeTaskSummaryCounts(tasks, proposals, inbox),
    ...(serverSeq !== null ? { seq: serverSeq } : {}),
  } as unknown as JsonObject;
  return { status: 200, notModified: false, raw, etag, serverSeq };
}

async function buildTasksPipelineFromStore(
  client: TasksFetchClient,
  cfg: ResolvedDirectStoreConfig,
  parsedUrl: URL,
  opts: TasksJsonGetOptions,
): Promise<TasksJsonGetResult> {
  const win = normalizePipelineWindow(parsedUrl.searchParams.get('window'));
  const rawSource = (parsedUrl.searchParams.get('source') ?? '').trim();
  const rawExecutor = (parsedUrl.searchParams.get('executor') ?? '').trim();
  const sourceFilter = rawSource && rawSource.toLowerCase() !== 'all' ? rawSource.toLowerCase() : '';
  const executorFilter = rawExecutor && rawExecutor.toLowerCase() !== 'all' ? rawExecutor.toLowerCase() : '';

  const taskRes = await fetchStoreTaggedNodes(client, cfg, 'task', { limit: 500, includeOutEdges: true, ...subFetchOpts(opts) });
  const serverSeq = taskRes.seq;
  const queryTag = `w=${win}${sourceFilter ? `&s=${encodeURIComponent(sourceFilter)}` : ''}${executorFilter ? `&e=${encodeURIComponent(executorFilter)}` : ''}`;
  const etag = buildDirectEtag('pipeline', cfg.storeId, serverSeq, taskRes.maxUpdated, queryTag);
  const hit304 = maybe304(opts, etag, serverSeq);
  if (hit304) return hit304;
  const nowMs = Date.now();
  const winMs = win === '6h' ? 6 * 3_600_000 : win === '4d' ? 4 * 86_400_000 : win === '7d' ? 7 * 86_400_000 : 24 * 3_600_000;
  const idx = buildTaskGraphIndex(taskRes.nodes);
  const tasks = taskRes.nodes.map((n) => storeNodeToTaskJson(n, idx));

  const resolveDoneCompletedAtMs = (t: Record<string, unknown>, updated: number): number => {
    for (const k of ['landed_at_ms', 'promoted_at_ms', 'completed_at_ms'] as const) {
      const v = fin(t[k]);
      if (v !== null && v > 0) return v;
    }
    return updated;
  };
  const resolveChangeRef = (t: Record<string, unknown>, preferSubmitted: boolean): string | null => {
    const ch = isObj(t['change']) ? t['change'] : null;
    const sub = asRefString(t['submitted_change']) ?? asRefString(ch?.['submitted_change']);
    const pend = asRefString(t['pending_change']) ?? asRefString(ch?.['pending_change']);
    return preferSubmitted ? (sub ?? pend) : (pend ?? sub);
  };

  let queued = 0, ready = 0, dagWaiting = 0, attentionBlocked = 0, working = 0, inReview = 0, approved = 0;
  let landed = 0, landedToday = 0, landedLast1h = 0;
  const items: Record<string, unknown>[] = [];
  for (const t of tasks) {
    const st = asStr(t['status']).toLowerCase();
    const updated = asFiniteNumber(t['updated_at'], 0);
    const sourceVal = asStr(t['channel']) || 'direct';
    const executorVal = asStr(t['owner']) || 'unassigned';
    if (sourceFilter && sourceVal.toLowerCase() !== sourceFilter) continue;
    if (executorFilter && executorVal.toLowerCase() !== executorFilter) continue;
    const hasUnresolved = Array.isArray(t['prerequisites']) && (t['prerequisites'] as unknown[]).some((p) => isObj(p) && p['resolved'] === false);
    if (st === 'done') {
      const completedAt = resolveDoneCompletedAtMs(t, updated);
      const inWindow = completedAt >= nowMs - winMs;
      if (inWindow) landed += 1;
      if (completedAt >= nowMs - 86_400_000) landedToday += 1;
      if (completedAt >= nowMs - 3_600_000) landedLast1h += 1;
      if (!inWindow) continue;
      items.push({
        task_id: t['id'],
        title: t['title'],
        status: st,
        stage: 'landed',
        priority: t['priority'],
        owner: t['owner'] ?? null,
        channel: t['channel'] ?? null,
        source: sourceVal,
        executor: executorVal,
        stage_entered_ms: completedAt,
        landed_ms: completedAt,
        age_ms: Math.max(0, nowMs - completedAt),
        updated_at: updated,
        waiting_reason: null,
        needs_action: false,
        dispatch_parked: false,
        conflict_peeled: false,
        blocks_count: typeof t['unblocks_count'] === 'number' ? t['unblocks_count'] : 0,
        change_ref: resolveChangeRef(t, true),
        blocker_category: null,
        blocker_summary: null,
        tags: Array.isArray(t['tags']) ? t['tags'] : [],
      });
      continue;
    }
    if (st === 'archived' || st === 'cancelled') continue;
    let stageId = 'queued';
    if (st === 'todo') {
      queued += 1;
      if (hasUnresolved) dagWaiting += 1;
      else ready += 1;
    } else if (st === 'in_progress') {
      working += 1;
      stageId = 'in_flight';
    } else if (st === 'in_review') {
      inReview += 1;
      stageId = 'in_flight';
    } else if (st === 'approved') {
      approved += 1;
      stageId = 'approved';
    } else if (st === 'blocked' || st === 'needs_decision') {
      attentionBlocked += 1;
      stageId = 'queued';
    }
    const stageEntered = fin(t['stage_entered_ms']) ?? updated;
    items.push({
      task_id: t['id'],
      title: t['title'],
      status: st,
      stage: stageId,
      priority: t['priority'],
      owner: t['owner'] ?? null,
      channel: t['channel'] ?? null,
      source: sourceVal,
      executor: executorVal,
      stage_entered_ms: stageEntered,
      age_ms: Math.max(0, nowMs - stageEntered),
      updated_at: updated,
      waiting_reason: st === 'blocked' ? (t['blocked_reason'] ?? 'blocked') : null,
      needs_action: st === 'blocked' || st === 'needs_decision' || st === 'in_review',
      dispatch_parked: t['circuit_open'] === true || (Array.isArray(t['tags']) && t['tags'].includes('circuit-open')),
      conflict_peeled: false,
      blocks_count: typeof t['unblocks_count'] === 'number' ? t['unblocks_count'] : 0,
      change_ref: resolveChangeRef(t, false),
      blocker_category: null,
      blocker_summary: t['blocked_reason'] ?? null,
      tags: Array.isArray(t['tags']) ? t['tags'] : [],
    });
  }

  // Keep active items ahead of landed rows (newest landed first) so default All view stays action-first.
  items.sort((a, b) => {
    const aLanded = a['stage'] === 'landed';
    const bLanded = b['stage'] === 'landed';
    if (aLanded !== bLanded) return aLanded ? 1 : -1;
    if (aLanded && bLanded) {
      return asFiniteNumber(b['stage_entered_ms'], 0) - asFiniteNumber(a['stage_entered_ms'], 0)
        || asStr(a['task_id']).localeCompare(asStr(b['task_id']));
    }
    return asFiniteNumber(a['priority'], 2) - asFiniteNumber(b['priority'], 2)
      || asFiniteNumber(a['stage_entered_ms'], 0) - asFiniteNumber(b['stage_entered_ms'], 0)
      || asStr(a['task_id']).localeCompare(asStr(b['task_id']));
  });

  const raw = {
    window: win,
    source: parsedUrl.searchParams.get('source') ?? '',
    executor: parsedUrl.searchParams.get('executor') ?? '',
    now_ms: nowMs,
    warming: false,
    truncated: false,
    control_endpoint: TASKS_PIPELINE_CONTROL_PATH,
    capabilities: {
      dispatch_control: true,
      breaker_reset: true,
      train_control: true,
      swarm_enabled: false,
      flywheel_enabled: false,
      flywheel_running: false,
    },
    summary: {
      active_wip: working + inReview + approved,
      queued,
      ready,
      dag_waiting: dagWaiting,
      attention_blocked: attentionBlocked,
      stopped: 0,
      oldest_ready_age_ms: null,
      working,
      in_review: inReview,
      in_flight: working + inReview,
      workers_active: working,
      workers_max: null,
      reviewers_active: inReview,
      approved,
      approved_in_batch: 0,
      approved_waiting_batch: approved,
      submitted: 0,
      promoting_target_tip: null,
      live_promoted_rev: null,
      landed_in_window: landed,
      landed_today: landedToday,
      landed_last_1h: landedLast1h,
      closed_no_change_in_window: 0,
      changes_per_hr: null,
      rolling_changes_per_hr: null,
      bottleneck_stage: null,
      bottleneck_reason: null,
      cycle_sample_count: 0,
      median_cycle_ms: null,
      p90_cycle_ms: null,
    },
    stages: ([
      ['queued', 'Queued', queued, attentionBlocked, attentionBlocked > 0 ? 'warn' : 'neutral'],
      ['in_flight', 'In Flight', working + inReview, 0, 'neutral'],
      ['approved', 'Approved', approved, 0, 'neutral'],
      ['promoting', 'Promoting', 0, 0, 'neutral'],
      ['landed', 'Landed', landed, 0, 'neutral'],
    ] as const).map(([id, label, count, stalled_count, tone]) => ({ id, label, short_label: label, count, stalled_count, tone, reason: null })),
    lane_health: {
      circuit_breaker: null,
      submit_lane: null,
      promote_lane: null,
      merge_train: null,
    },
    items,
    items_total: items.length,
    items_truncated: false,
    sources: [],
    executors: [],
    pressure_buckets: [],
    throughput_buckets: [],
  } as unknown as JsonObject;
  return { status: 200, notModified: false, raw, etag, serverSeq };
}

async function executeTasksDirectStoreGet(
  client: TasksFetchClient,
  cfg: ResolvedDirectStoreConfig,
  url: string,
  opts: TasksJsonGetOptions,
): Promise<TasksJsonGetResult> {
  const parsedUrl = new URL(url, 'http://imp.local');
  const pathname = parsedUrl.pathname;
  if (pathname === '/api/tasks/summary') {
    return buildTasksSummaryFromStore(client, cfg, opts);
  }
  if (pathname === '/api/tasks/pipeline') {
    return buildTasksPipelineFromStore(client, cfg, parsedUrl, opts);
  }
  if (pathname === '/api/tasks') {
    return buildTasksListResponseFromStore(client, cfg, parsedUrl, opts);
  }
  if (pathname.startsWith('/api/tasks/')) {
    const taskId = decodeURIComponent(pathname.slice('/api/tasks/'.length).replace(/\/.*$/, ''));
    if (taskId) return buildTaskDetailResponseFromStore(client, cfg, taskId, opts);
  }
  throw new TaskApiError(`Unsupported direct-store read path: ${pathname}`, { status: 404, code: 'E_NOT_FOUND' });
}

function resolveStableOpMeta(
  clientOpId: string,
  payload: Record<string, unknown>,
): { readonly ts: number; readonly taskId: string } {
  const existing = directStoreOpMeta.get(clientOpId);
  if (existing) return existing;
  const rawTs = payload['created_ms'] ?? payload['timestamp_ms'];
  const ts = typeof rawTs === 'number' && Number.isFinite(rawTs) ? Math.trunc(rawTs) : Date.now();
  const safeId = clientOpId.replace(/[^A-Za-z0-9._:-]/g, '').slice(0, 48) || String(ts);
  const entry = { ts, taskId: `task-${safeId}` };
  if (directStoreOpMeta.size >= 256) {
    const oldest = directStoreOpMeta.keys().next().value;
    if (oldest !== undefined) directStoreOpMeta.delete(oldest);
  }
  directStoreOpMeta.set(clientOpId, entry);
  return entry;
}

async function executeTasksDirectStoreMutation(
  client: TasksFetchClient,
  cfg: ResolvedDirectStoreConfig,
  path: string,
  payload: Record<string, unknown>,
  signal?: AbortSignal,
): Promise<Record<string, unknown>> {
  const parsedUrl = new URL(buildTasksMutationUrl(path, cfg.storeId), 'http://imp.local');
  const pathname = parsedUrl.pathname;
  assertNotTruncatedBody(payload, asStr(payload['id']).trim() || pathname);
  if (isObj(payload['body'])) assertNotTruncatedBody(payload['body'], asStr(payload['id']).trim() || pathname);
  const clientOpId = typeof payload['client_op_id'] === 'string' && payload['client_op_id'].trim()
    ? payload['client_op_id'].trim()
    : mintClientOpId();
  const stableMeta = resolveStableOpMeta(clientOpId, payload);
  const opTs = stableMeta.ts;
  const expectedVersion = typeof payload['expected_version'] === 'number' && Number.isFinite(payload['expected_version'])
    ? Math.trunc(payload['expected_version'])
    : undefined;
  const preconditions: Record<string, unknown>[] = [];
  const ops: Record<string, unknown>[] = [];
  const viewer = cfg.principal || clientViewerGetters.get(client)?.() || 'user';
  const actorHandle = viewer.includes(':') ? viewer : `human:${viewer}`;
  const out: Record<string, unknown> = {};
  const postCommit = async (
    opId: string,
    pre: readonly unknown[],
    txOps: readonly unknown[],
    sig?: AbortSignal,
  ): Promise<{ readonly data: Record<string, unknown>; readonly headSeq: number }> => {
    for (const op of txOps) {
      if (!isObj(op)) continue;
      if (isObj(op['PutNode'])) assertNotTruncatedBody(op['PutNode']['body'], asStr(op['PutNode']['id']).trim());
      if (isObj(op['PatchNode'])) assertNotTruncatedBody(op['PatchNode']['patch'], asStr(op['PatchNode']['id']).trim());
    }
    const { data } = await storeApiPost(client, cfg, 'commit', { client_op_id: opId, preconditions: pre, ops: txOps }, { signal: sig });
    if (data['ok'] === false) {
      const kind = asStr(data['kind']).toLowerCase();
      const status = kind === 'precondition' ? 409 : kind === 'permission' ? 403 : kind === 'auth_required' ? 401 : 400;
      throw new TaskApiError(asStr(data['message']) || `Commit failed (${kind || 'error'})`, {
        status,
        ...(asStr(data['code']) ? { code: asStr(data['code']) } : {}),
      });
    }
    const headSeq = typeof data['head_seq'] === 'number' ? data['head_seq'] : typeof data['seq'] === 'number' ? data['seq'] : 0;
    return { data, headSeq };
  };
  let cmdCommitData: Record<string, unknown> = {};
  const cmdTransport = {
    async commit(req: { readonly clientOpId: string; readonly preconditions: readonly Precondition[]; readonly ops: readonly CommitOp[] }, sig: AbortSignal): Promise<TransportCommitResult> {
      const res = await postCommit(req.clientOpId, req.preconditions, req.ops, sig);
      cmdCommitData = res.data;
      return { ok: true, headSeq: res.headSeq };
    },
  };

  if (pathname === '/api/tasks') {
    const taskId = asStr(payload['id']).trim() || stableMeta.taskId;
    const status = normalizeTaskStatus(payload['status'] ?? 'todo');
    const priority = typeof payload['priority'] === 'number' && Number.isFinite(payload['priority'])
      ? Math.min(4, Math.max(0, Math.trunc(payload['priority'])))
      : 2;
    const extraTags = asStrList(payload['tags']).filter((t) => t !== 'task' && !TASK_INTERNAL_STATUS_TAG_RE.test(t) && !TASK_INTERNAL_PRIO_TAG_RE.test(t));
    const tags = ['task', `status:${status}`, `priority:${priority}`, ...extraTags];
    const originMsgId = stripNodePrefix(asStr(payload['origin_message_id']));
    const body: Record<string, unknown> = {
      id: taskId,
      title: asStr(payload['title']).trim() || taskId,
      status,
      priority,
      created_ms: opTs,
      stage_entered_ms: opTs,
      ...(typeof payload['summary'] === 'string' ? { summary: payload['summary'] } : {}),
      ...(typeof payload['description'] === 'string' ? { description: payload['description'] } : {}),
      ...(typeof payload['channel'] === 'string' ? { channel: payload['channel'] } : {}),
      ...(typeof payload['owner'] === 'string' ? { owner: payload['owner'] } : {}),
      ...(originMsgId ? { origin_message_id: originMsgId } : {}),
      ...(Array.isArray(payload['acceptance']) ? { acceptance: payload['acceptance'] } : {}),
      ...(Array.isArray(payload['steps']) ? { steps: payload['steps'] } : {}),
    };
    ops.push({ PutNode: { id: taskId, tags, body } });
    const parentId = stripNodePrefix(asStr(payload['parent_id']));
    if (parentId) ops.push({ PutEdge: { src: taskId, dst: `node:${parentId}`, kind: 'subtask_of' } });
    for (const dep of asStrList(payload['depends_on'])) {
      const depId = stripNodePrefix(dep);
      if (depId) ops.push({ PutEdge: { src: taskId, dst: `node:${depId}`, kind: 'depends_on' } });
    }
    const derivedIds = new Set<string>(asStrList(payload['origins']).map(stripNodePrefix).filter(Boolean));
    if (originMsgId) derivedIds.add(originMsgId);
    for (const oid of derivedIds) {
      ops.push({ PutEdge: { src: taskId, dst: `node:${oid}`, kind: 'derived_from' } });
    }
    out['task'] = { ...body, tags, version: 1, updated_at: opTs };
  } else if (pathname.startsWith('/api/tasks/proposals/') && pathname.endsWith('/resolve')) {
    const proposalId = decodeURIComponent(pathname.slice('/api/tasks/proposals/'.length, -'/resolve'.length));
    if (expectedVersion !== undefined) preconditions.push({ NodeVersion: { id: proposalId, expected: expectedVersion } });
    const action = asStr(payload['action']).trim().toLowerCase() || 'accept';
    const nextStatus = action === 'dismiss' ? 'dismissed' : action === 'defer' ? 'deferred' : 'accepted';
    const patch: Record<string, unknown> = {
      status: nextStatus,
      resolved_at_ms: opTs,
      resolved_by: actorHandle,
      ...(typeof payload['deferred_until_ms'] === 'number' ? { deferred_until_ms: payload['deferred_until_ms'] } : {}),
    };
    ops.push({ PatchNode: { id: proposalId, patch } });
    ops.push({ RemoveTags: { id: proposalId, tags: ['status:pending', 'status:deferred', 'status:accepted', 'status:dismissed'] } });
    ops.push({ AddTags: { id: proposalId, tags: [`status:${nextStatus}`] } });
    if (action === 'accept') {
      const taskId = stableMeta.taskId;
      ops.push({
        PutNode: {
          id: taskId,
          tags: ['task', 'status:todo', 'priority:2'],
          body: {
            id: taskId,
            title: asStr(payload['title']).trim() || proposalId,
            status: 'todo',
            priority: 2,
            created_ms: opTs,
            stage_entered_ms: opTs,
          },
        },
      });
      ops.push({ PutEdge: { src: taskId, dst: `node:${proposalId}`, kind: 'derived_from' } });
      out['task_id'] = taskId;
    }
  } else if (pathname === TASKS_PIPELINE_CONTROL_PATH) {
    const ctrlParams: Record<string, unknown> = isObj(payload['params'])
      ? { ...payload['params'] }
      : Object.fromEntries(
          Object.entries(payload).filter(([k]) =>
            k !== 'client_op_id'
            && k !== 'door'
            && k !== 'approval'
            && k !== 'expires_at_ms'
            && k !== 'timeout_ms',
          ),
        );
    const ctrlAction = asStr(ctrlParams['action']).trim().toLowerCase();
    const unparkIds = Array.isArray(ctrlParams['task_ids'])
      ? new Set(ctrlParams['task_ids'].map((v) => asStr(v).trim()).filter(Boolean)).size
      : 0;
    const explicitDoor = asStr(payload['door']).trim().toLowerCase();
    const door = ctrlAction === 'reset_breaker'
      || (ctrlAction === 'unpark_all' && unparkIds > 3)
      || explicitDoor === 'one_way'
      ? 'one_way'
      : 'two_way';
    const rawApproval = isObj(payload['approval']) ? payload['approval'] : null;
    const approval = rawApproval
      ? {
          approvedBy: asStr(rawApproval['approved_by']) || actorHandle,
          approvalRef: asStr(rawApproval['approval_ref']) || 'inline-confirmed',
          ...(typeof rawApproval['approved_at_ms'] === 'number' ? { approvedAtMs: rawApproval['approved_at_ms'] } : { approvedAtMs: opTs }),
        }
      : (door === 'one_way' && ctrlParams['confirmed'] === true
        ? { approvalRef: 'inline-confirmed', approvedBy: actorHandle, approvedAtMs: opTs }
        : undefined);
    const dispatched = await dispatchCommand(cmdTransport, {
      storeId: cfg.storeId || 'default',
      op: 'tasks.pipeline.control',
      door,
      params: ctrlParams as JsonObject,
      clientOpId,
      expiresAtMs: opTs + 300_000,
      preconditions: preconditions as unknown as readonly Precondition[],
      extraTags: ['op:tasks.pipeline.control', 'tasks_pipeline_control'],
      ...(approval ? { approval } : {}),
    }, signal ?? new AbortController().signal);
    return { ok: true, ...out, ...cmdCommitData, seq: dispatched.commit.ok ? dispatched.commit.headSeq : 0 };
  } else if (pathname.startsWith('/api/tasks/')) {
    const rest = pathname.slice('/api/tasks/'.length);
    const slash = rest.indexOf('/');
    const taskId = decodeURIComponent(slash >= 0 ? rest.slice(0, slash) : rest);
    const sub = slash >= 0 ? rest.slice(slash) : '';
    if (expectedVersion !== undefined) preconditions.push({ NodeVersion: { id: taskId, expected: expectedVersion } });

    if (sub === '/nudge') {
      const nudgeChannel = asStr(payload['channel']).trim();
      const nudgeParams: Record<string, unknown> = {
        task_id: taskId,
        actor: actorHandle,
        ...(nudgeChannel ? { channel: nudgeChannel } : {}),
      };
      const dispatched = await dispatchCommand(cmdTransport, {
        storeId: cfg.storeId || 'default',
        op: 'tasks.nudge',
        door: 'two_way',
        params: nudgeParams as JsonObject,
        clientOpId,
        expiresAtMs: opTs + 300_000,
        preconditions: preconditions as unknown as readonly Precondition[],
        extraOps: [{ PatchNode: { id: taskId, patch: { last_nudged_at_ms: opTs } } }] as readonly CommitOp[],
        extraTags: ['op:tasks.nudge', 'tasks_nudge'],
      }, signal ?? new AbortController().signal);
      return { ok: true, last_nudged_at_ms: opTs, cooldown: false, ...cmdCommitData, seq: dispatched.commit.ok ? dispatched.commit.headSeq : 0 };
    } else if (sub === '/link') {
      if (Object.hasOwn(payload, 'parent_id')) {
        const nextParent = stripNodePrefix(asStr(payload['parent_id']));
        try {
          const { data: edgeRead } = await storeApiPost(
            client,
            cfg,
            'read',
            { op: 'read', read: { Edges: { src: taskId, kind: 'subtask_of' } } },
            { signal },
          );
          const er = isObj(edgeRead['result']) ? edgeRead['result'] : edgeRead;
          const oldEdges = Array.isArray(er['Edges']) ? er['Edges'] : [];
          for (const oe of oldEdges) {
            const parsed = parseRawEdge(oe);
            if (parsed && stripNodePrefix(parsed.dst) !== nextParent) {
              ops.push({ DeleteEdge: { src: taskId, dst: parsed.dst, kind: 'subtask_of' } });
            }
          }
        } catch {
          // Best-effort prior parent edge cleanup.
        }
        if (nextParent) {
          ops.push({ PutEdge: { src: taskId, dst: `node:${nextParent}`, kind: 'subtask_of' } });
        }
      }
      for (const dep of asStrList(payload['add_depends_on'])) {
        const depId = stripNodePrefix(dep);
        if (depId) ops.push({ PutEdge: { src: taskId, dst: `node:${depId}`, kind: 'depends_on' } });
      }
      for (const dep of asStrList(payload['remove_depends_on'])) {
        const depId = stripNodePrefix(dep);
        if (depId) ops.push({ DeleteEdge: { src: taskId, dst: `node:${depId}`, kind: 'depends_on' } });
      }
      const explicitTarget = stripNodePrefix(asStr(payload['target_id'] ?? payload['dst']));
      if (explicitTarget) {
        const linkAction = asStr(payload['action']).trim().toLowerCase();
        const kind = asStr(payload['kind'] ?? payload['edge_kind']).trim() || 'relates_to';
        if (linkAction === 'unlink' || linkAction === 'remove') {
          ops.push({ DeleteEdge: { src: taskId, dst: `node:${explicitTarget}`, kind } });
        } else {
          ops.push({ PutEdge: { src: taskId, dst: `node:${explicitTarget}`, kind } });
        }
      }
    } else if (sub === '/decide') {
      const action = asStr(payload['action']).trim().toLowerCase() || 'resolve';
      const resumeStatus = normalizeTaskStatus(payload['resume_status'] ?? 'in_progress');
      if (action === 'request') {
        ops.push({
          PatchNode: {
            id: taskId,
            patch: {
              status: 'needs_decision',
              decision: isObj(payload['decision']) ? payload['decision'] : payload,
            },
          },
        });
        ops.push({ RemoveTags: { id: taskId, tags: ['status:todo', 'status:in_progress', 'status:blocked', 'status:needs_decision'] } });
        ops.push({ AddTags: { id: taskId, tags: ['status:needs_decision'] } });
      } else if (action === 'cancel') {
        ops.push({
          PatchNode: {
            id: taskId,
            patch: { status: resumeStatus, decision: null },
          },
        });
        ops.push({ RemoveTags: { id: taskId, tags: ['status:needs_decision', 'status:blocked'] } });
        ops.push({ AddTags: { id: taskId, tags: [`status:${resumeStatus}`] } });
      } else {
        const answer = asStr(payload['answer']).trim();
        ops.push({
          PatchNode: {
            id: taskId,
            patch: {
              status: resumeStatus,
              decision: null,
              decision_answer: answer,
              decision_resolved_by: actorHandle,
              decision_resolved_at_ms: opTs,
            },
          },
        });
        ops.push({ RemoveTags: { id: taskId, tags: ['status:needs_decision', 'status:blocked'] } });
        ops.push({ AddTags: { id: taskId, tags: [`status:${resumeStatus}`] } });
        if (answer) {
          const msgId = `msg-${clientOpId}`;
          ops.push({
            PutNode: {
              id: msgId,
              tags: ['message', 'task_reply'],
              body: { author: actorHandle, body: answer, task_id: taskId, client_op_id: clientOpId, created_ms: opTs },
            },
          });
          ops.push({ PutEdge: { src: msgId, dst: `node:${taskId}`, kind: 'about' } });
        }
      }
    } else if (sub === '') {
      const patch: Record<string, unknown> = {};
      const addTags: string[] = [...asStrList(payload['add_tags'])];
      const rmTags: string[] = [...asStrList(payload['remove_tags'])];
      let nextStatus: TaskStatus | null = null;
      const verdict = asStr(payload['verdict']).trim().toLowerCase();
      if (verdict === 'approve' || verdict === 'changes') {
        const revId = `review-${clientOpId}`;
        nextStatus = verdict === 'approve' ? 'approved' : 'in_progress';
        ops.push({
          PutNode: {
            id: revId,
            tags: ['review', `verdict:${verdict}`],
            body: {
              task_id: taskId,
              verdict,
              reviewer: actorHandle,
              ...(typeof payload['reply'] === 'string' && payload['reply'].trim() ? { comment: payload['reply'].trim() } : {}),
              created_ms: opTs,
            },
          },
        });
        ops.push({ PutEdge: { src: revId, dst: `node:${taskId}`, kind: 'about' } });
        ops.push({ PutEdge: { src: actorHandle, dst: `node:${taskId}`, kind: verdict === 'approve' ? 'approves' : 'requests_changes' } });
        ops.push({ DeleteEdge: { src: actorHandle, dst: `node:${taskId}`, kind: verdict === 'approve' ? 'requests_changes' : 'approves' } });
      }
      if (typeof payload['status'] === 'string' && payload['status'].trim()) {
        nextStatus = normalizeTaskStatus(payload['status']);
      }
      if (nextStatus) {
        patch['status'] = nextStatus;
        rmTags.push(...ALL_STATUS_TAGS);
        addTags.push(`status:${nextStatus}`);
        if (nextStatus === 'done') patch['completed_at_ms'] = opTs;
      }
      if (typeof payload['priority'] === 'number' && Number.isFinite(payload['priority'])) {
        const np = Math.min(4, Math.max(0, Math.trunc(payload['priority'])));
        patch['priority'] = np;
        for (let i = 0; i < 5; i += 1) rmTags.push(`priority:${i}`);
        addTags.push(`priority:${np}`);
      }
      if (isObj(payload['waiting_on']) && Array.isArray(payload['waiting_on']['remove'])) {
        for (const w of payload['waiting_on']['remove']) {
          const wt = asStr(w).trim();
          if (!wt) continue;
          const bare = wt.toLowerCase().startsWith('waiting:') ? wt.slice(8).trim() : wt;
          if (bare) rmTags.push(`waiting:${bare}`);
        }
      }
      for (const k of ['title', 'summary', 'description', 'owner', 'channel', 'blocked_kind', 'blocked_reason', 'external_hold', 'parked_reason', 'resolution', 'superseded_by', 'deferred_until_ms', 'acceptance', 'steps', 'active_form'] as const) {
        if (Object.hasOwn(payload, k)) patch[k] = payload[k];
      }
      if (payload['clear_external_hold'] === true) patch['external_hold'] = null;
      const replyText = asStr(payload['reply']).trim();
      let resolvedThreadId = asStr(payload['discussion_thread_id'] ?? payload['thread_id']).trim();
      if (replyText && !resolvedThreadId) {
        let existingBody: Record<string, unknown> | null = null;
        try {
          const { data: nodeRead } = await storeApiPost(
            client,
            cfg,
            'read',
            { op: 'read', read: { Node: { id: taskId } }, max_body_bytes: DIRECT_STORE_MAX_BODY_BYTES },
            { signal },
          );
          const nr = isObj(nodeRead['result']) ? nodeRead['result'] : nodeRead;
          const nd = isObj(nr['Node']) ? nr['Node'] : null;
          existingBody = nd && isObj(nd['body']) ? nd['body'] : null;
        } catch {
          // Best-effort existing thread lookup.
        }
        assertNotTruncatedBody(existingBody, taskId);
        resolvedThreadId = existingBody ? asStr(existingBody['discussion_thread_id'] ?? existingBody['thread_id']).trim() : '';
      }
      if (replyText) {
        const threadId = resolvedThreadId || `thr-${taskId}`;
        if (!resolvedThreadId) patch['discussion_thread_id'] = threadId;
        const msgId = `msg-${clientOpId}`;
        ops.push({
          PutNode: {
            id: msgId,
            tags: ['message', 'task_reply'],
            body: { author: actorHandle, body: replyText, task_id: taskId, client_op_id: clientOpId, created_ms: opTs },
          },
        });
        ops.push({ PutEdge: { src: msgId, dst: `node:${taskId}`, kind: 'about' } });
        ops.push({ PutEdge: { src: msgId, dst: `node:${threadId}`, kind: 'replies_to' } });
        out['reply_id'] = msgId;
        out['discussion_thread_id'] = threadId;
      }
      if (Object.keys(patch).length > 0) ops.push({ PatchNode: { id: taskId, patch } });
      if (rmTags.length > 0) ops.push({ RemoveTags: { id: taskId, tags: [...new Set(rmTags)] } });
      if (addTags.length > 0) ops.push({ AddTags: { id: taskId, tags: [...new Set(addTags)] } });
    }
  } else if (pathname.startsWith('/api/inbox/') || pathname.startsWith('/api/flywheel/triage/')) {
    const decisionRespondId = parseCanonicalDecisionRespondPath(pathname);
    if (decisionRespondId) {
      const readRes = await storeApiPost(
        client,
        cfg,
        'read',
        { op: 'read', read: { Node: { id: decisionRespondId } }, max_body_bytes: DIRECT_STORE_MAX_BODY_BYTES },
        { signal },
      );
      const nr = isObj(readRes.data['result']) ? readRes.data['result'] : readRes.data;
      const rawNode = isObj(nr['Node']) ? parseStoreRawNode(nr['Node']) : null;
      if (rawNode) assertNotTruncatedBody(rawNode.body, decisionRespondId);
      const actionKey = asStr(payload['action']).trim().toLowerCase();
      const isDecisionPayload = actionKey === 'decide' || actionKey === 'ask_question';
      if (rawNode && (isCanonicalDecisionStoreNode(rawNode) || (isDecisionPayload && isObj(rawNode.body['decision_packet'])))) {
        const built = buildCanonicalDecisionRespondCommit(rawNode, payload, actorHandle, opTs);
        if (!built.ok) {
          throw new TaskApiError(built.error, { status: built.status, code: built.code });
        }
        if (!built.changed) {
          return { ...built.responseBody, seq: 0 };
        }
        const { data, headSeq } = await postCommit(clientOpId, built.preconditions, built.ops, signal);
        return { ...built.responseBody, ...data, seq: headSeq };
      }
      if (!rawNode && isDecisionPayload) {
        throw new TaskApiError(`Decision inbox item '${decisionRespondId}' not found`, { status: 404, code: 'E_NOT_FOUND' });
      }
    }
    const segs = pathname.split('/').filter(Boolean);
    const isTriage = segs[2] === 'triage';
    const targetId = decodeURIComponent(isTriage ? (segs[3] ?? '') : (segs[2] ?? ''));
    const actionSeg = asStr(payload['action'] ?? (isTriage ? segs[4] : segs[3])).trim().toLowerCase();
    if (targetId) {
      if (expectedVersion !== undefined) preconditions.push({ NodeVersion: { id: targetId, expected: expectedVersion } });
      const nextInboxStatus = actionSeg === 'deny' || actionSeg === 'reject'
        ? 'denied'
        : actionSeg === 'approve'
          ? 'approved'
          : actionSeg === 'defer'
            ? 'deferred'
            : 'resolved';
      ops.push({
        PatchNode: {
          id: targetId,
          patch: {
            ...payload,
            status: asStr(payload['status']).trim() || nextInboxStatus,
            resolved_at_ms: opTs,
            resolved_by: actorHandle,
          },
        },
      });
    }
  }

  if (ops.length === 0) {
    throw new TaskApiError(`Unsupported or empty mutation for ${pathname}`, { status: 400, code: 'E_VALIDATION' });
  }

  const { data, headSeq } = await postCommit(clientOpId, preconditions, ops, signal);
  return { ok: true, ...out, ...data, seq: headSeq };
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
    const doFetch = opts.fetch;
    const fetchOnce = async (hdrs: Record<string, string>): Promise<Response> => {
      let r: Response;
      const init: RequestInit = { headers: hdrs, signal: ac.signal, ...(priority ? { priority } : {}) };
      try {
        r = await (doFetch ? doFetch(url, init) : client.fetch(url, init));
      } catch (err) {
        throw toTaskApiError(err);
      }
      // @imp/core/prefetch aborts ctx.signal via setAuth('expired') right before returning a 401 Response.
      if (r.status === 401 && (!ac.signal.aborted || doFetch)) {
        if (store.epoch === startEpoch) {
          wipeClientStore(store, 'auth', { notify: true, clearActiveScope: true, ...(cacheRef !== undefined ? { cache: cacheRef } : {}) });
        }
        throw await readTaskError(r);
      }
      if (ac.signal.aborted) throw makeAbortError();
      if ((r.ok || r.status === 304) && store.epoch === startEpoch && (created?.fgRefs ?? 0) > 0) {
        store.authBlocked = false;
      }
      return r;
    };
    const run = async (): Promise<TasksJsonGetResult> => {
      try {
        const fast = resolveDirectStoreFast(client, opts.directStore, scope.storeId);
        const directCfg = fast.syncCfg
          ?? (fast.needsProbe
            ? await resolveTasksDirectStoreConfig(client, opts.directStore, scope.storeId, doFetch, ac.signal)
            : null);
        if (directCfg) {
          const directRes = await executeTasksDirectStoreGet(client, directCfg, url, {
            ...opts,
            signal: ac.signal,
            ...(sendEtag ? { etag: sendEtag } : {}),
            ...(cachedRaw !== undefined ? { cachedRaw } : {}),
          });
          if (store.epoch === startEpoch && (created?.fgRefs ?? 0) > 0) {
            store.authBlocked = false;
          }
          return directRes;
        }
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
      hasExplicitPrincipal: scope.hasExplicitPrincipal, startedMutGen, ac, promise,
      onPromote: isPrefetch ? opts.onPromote : undefined, refs: 0, fgRefs: 0,
    };
    if (!finished) store.inFlight.set(flightKey, created);
    entry = created;
  }

  const active = entry;
  active.refs += 1;
  if (!isPrefetch) {
    active.fgRefs += 1;
    if (active.onPromote) { const fn = active.onPromote; active.onPromote = undefined; fn(); }
  }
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
  directStore?: boolean | TasksDirectStoreConfig,
): Promise<Record<string, unknown>> {
  const fast = resolveDirectStoreFast(client, directStore, storeId);
  const directCfg = fast.syncCfg
    ?? (fast.needsProbe
      ? await resolveTasksDirectStoreConfig(client, directStore, storeId, undefined, signal)
      : null);
  if (directCfg) {
    return executeTasksDirectStoreMutation(client, directCfg, path, payload, signal);
  }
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
  readonly fetch?: (path: string, init?: RequestInit) => Promise<Response>;
  readonly onPromote?: () => void;
  readonly directStore?: boolean | TasksDirectStoreConfig | undefined;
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

function getSharedTasksPrefetch(explicit?: PrefetchScheduler): PrefetchScheduler | null {
  if (explicit) return explicit;
  const v = (globalThis as Record<symbol, unknown>)[TASKS_PREFETCH_SYMBOL];
  return v && typeof v === 'object' && typeof (v as PrefetchScheduler).intent === 'function'
    ? (v as PrefetchScheduler)
    : null;
}

/** Canonical linked-thread head URL (`<= 30` replies) matching Swarm's `buildFeedPageUrl`. */
export function buildTaskLinkedThreadUrl(threadId: string, storeId?: string): string {
  const sp = new URLSearchParams();
  const sid = (storeId ?? '').trim();
  if (sid && sid !== 'default') sp.set('store_id', sid);
  sp.set('thread_root_id', threadId.trim());
  sp.set('limit', String(TASKS_PREFETCH_THREAD_LIMIT));
  return `/api/feed?${sp.toString()}`;
}

interface TasksPaneElementLike {
  readonly isConnected?: boolean;
  readonly hidden?: boolean | string;
  readonly parentElement?: TasksPaneElementLike | null;
  hasAttribute?(name: string): boolean;
  getAttribute?(name: string): string | null;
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

export interface TasksDetailPrefetcherOptions {
  readonly client: TasksFetchClient;
  readonly signal: AbortSignal;
  readonly hostSignal?: AbortSignal;
  readonly prefetch?: PrefetchScheduler;
  readonly doc?: Document | null;
  readonly el?: HTMLElement | null;
  readonly sync?: ReadonlySignal<TasksSyncSnapshot> | undefined;
  readonly getCache?: () => TasksOfflineCacheLike | null;
  readonly getScope?: (cache: TasksOfflineCacheLike | null, storeId?: string) => TasksCacheScope;
  readonly getActiveTaskId?: () => string;
  readonly getRowMeta?: (taskId: string) => { readonly version: number; readonly patchedAtGen?: number } | null;
  readonly getLinkedThreadId?: (taskId: string) => string | null;
  readonly canFetchTask?: (taskId: string) => boolean;
  readonly isDisabled?: () => boolean;
  readonly freshMs?: number;
  readonly now?: () => number;
}

export interface TasksDetailPrefetcher {
  readonly scheduler: PrefetchScheduler;
  canPrefetch(): boolean;
  syncScope(): boolean;
  dwell(taskId: string, source?: TasksPrefetchDwellSource): void;
  cancelDwell(source?: TasksPrefetchDwellSource, taskId?: string): void;
  prefetchNow(taskId: string): boolean;
  consume(taskId: string): void;
  yieldToNavigation(opts?: { readonly keepKey?: string }): void;
  cancelAll(): void;
  dispose(): void;
}

/** Binds task-detail + linked-thread (`<= 30` replies) intent prefetch to the shared `@imp/core/prefetch` governor. */
export function createTasksDetailPrefetcher(o: TasksDetailPrefetcherOptions): TasksDetailPrefetcher {
  const { client, el = null, sync } = o, st = getClientStore(client, true);
  const ac = new AbortController(), sig = ac.signal;
  const doc = o.doc !== undefined ? o.doc : (typeof document !== 'undefined' ? document : null);
  const now = o.now ?? Date.now;
  const freshMs = Math.max(0, Math.trunc(o.freshMs ?? TASKS_PREFETCH_FRESH_MS));
  const cacheOf = () => (o.getCache ? o.getCache() : getTasksOfflineCache());
  const readEnv = () => untrack(() => {
    const cache = cacheOf(), storeId = sync?.peek().storeId;
    const scope = o.getScope ? o.getScope(cache, storeId) : resolveTasksCacheScope({ client, cache, ...(storeId !== undefined ? { storeId } : {}) });
    return { cache, storeId, scope };
  });
  const toPfScope = (s: TasksCacheScope) => ({
    instanceId: s.instanceId,
    principal: s.principalHash || s.viewer,
    storeId: s.storeId,
  });
  const shared = getSharedTasksPrefetch(o.prefetch);
  const initEnv = readEnv();
  const scheduler = shared ?? createPrefetchScheduler({
    client: client as PrefetchClient,
    scope: toPfScope(initEnv.scope),
    minFreshMs: freshMs,
    ...(o.now ? { now: o.now } : {}),
  });

  const owned = new Set<string>();
  const bySrc = new Map<TasksPrefetchDwellSource, { readonly id: string; readonly key: string }>();
  const linkedByTask = new Map<string, string>();
  let promotedId = '', ep = 0, dead = false, wasAuth = false, ownedAuthExpired = false;
  let scKey: string | null = null, curC: TasksOfflineCacheLike | null = null;
  let mo: MutationObserver | null = null, offSync: (() => void) | null = null;

  const allowed = (): boolean => {
    if (dead || sig.aborted || o.hostSignal?.aborted || o.isDisabled?.() === true || st.authBlocked) return false;
    if (docHidden(doc) || (el && paneHidden(el))) return false;
    const s = sync?.peek();
    return !s || (!isTasksSyncAuthRequired(s) && s.phase === 'live');
  };
  const dropKey = (k: string): void => {
    if (!owned.delete(k)) return;
    scheduler.cancel(k);
  };
  const dropTask = (id: string, key?: string): void => {
    if (key) dropKey(key);
    const tk = linkedByTask.get(id);
    if (tk) dropKey(tk);
  };
  const cancelDwell = (src?: TasksPrefetchDwellSource, id?: string): void => {
    for (const [s, d] of [...bySrc]) {
      if ((src && s !== src) || (id && d.id !== id)) continue;
      bySrc.delete(s);
      if (d.id !== promotedId && ![...bySrc.values()].some((x) => x.id === d.id)) dropTask(d.id, d.key);
    }
  };
  const cancelAll = (): void => {
    ep++;
    const keys = [...owned].reverse();
    owned.clear();
    bySrc.clear();
    promotedId = '';
    for (const k of keys) scheduler.cancel(k);
  };
  const resetOwnedScheduler = (reason: 'auth' | 'scope', scope?: TasksCacheScope): void => {
    if (shared || dead) return;
    if (reason === 'auth') { ownedAuthExpired = true; scheduler.setAuthState('expired'); return; }
    if (!scope || !scheduler.setScope(toPfScope(scope))) {
      scheduler.setAuthState('unverified');
      if (!st.authBlocked) { ownedAuthExpired = false; scheduler.setAuthState('authenticated'); }
    }
  };
  const syncScope = (): boolean => {
    if (dead) return false;
    const { cache, scope } = readEnv(), pk = scKey, pc = curC, wiped = syncTasksCacheScope(client, scope);
    const chg = wiped || (pk !== null && pk !== scope.key) || (pc !== null && pc !== cache);
    scKey = scope.key; curC = cache;
    if (chg) {
      linkedByTask.clear();
      if (!wiped) cancelAll();
      resetOwnedScheduler('scope', scope);
    }
    return chg;
  };
  const guard = (chk = true): boolean => {
    if (dead || (chk && syncScope())) return false;
    if (!allowed()) { cancelAll(); return false; }
    return true;
  };
  const isDetailFresh = (id: string, env: ReturnType<typeof readEnv>): boolean =>
    hasInFlightTaskDetail(client, env.scope, id, env.storeId)
    || isLruFresh(st, env.scope, id, env.cache, undefined, now(), freshMs, o.getRowMeta?.(id));
  const threadIdOf = (id: string, detail?: TaskDetailPayload): string => {
    if (detail) return (detail.discussion_thread_id ?? detail.thread_id ?? resolveTaskDiscussionThreadId(detail.task) ?? '').trim();
    const lru = st.detailLru.get(id);
    if (lru && lru.scopeKey === scKey) {
      const t = (lru.detail.discussion_thread_id ?? lru.detail.thread_id ?? resolveTaskDiscussionThreadId(lru.detail.task) ?? '').trim();
      if (t) return t;
    }
    return (o.getLinkedThreadId?.(id) ?? '').trim();
  };
  const consume = (raw: string): void => {
    const id = raw.trim();
    if (!id) return;
    const env = readEnv();
    const dk = taskDetailUrl(id, env.storeId);
    void scheduler.consume(dk);
    owned.delete(dk);
    const tid = threadIdOf(id);
    const tk = linkedByTask.get(id) ?? (tid ? buildTaskLinkedThreadUrl(tid, env.storeId ?? env.scope.storeId) : '');
    if (tk) { void scheduler.consume(tk); owned.delete(tk); }
    if (promotedId === id) promotedId = '';
    for (const [s, d] of [...bySrc]) if (d.id === id) bySrc.delete(s);
  };
  const warmThread = (id: string, tid: string, storeId: string | undefined, source?: PrefetchIntentSource): string => {
    const fast = resolveDirectStoreFast(client, undefined, storeId);
    const tk = fast.syncCfg || fast.needsProbe ? `direct:thread:${storeId ?? 'default'}:${tid}` : buildTaskLinkedThreadUrl(tid, storeId);
    const myEp = ep;
    const run = (pCtx: PrefetchContext) => {
      if (ep !== myEp || !allowed()) { owned.delete(tk); return undefined; }
      if (!fast.syncCfg && !fast.needsProbe) {
        return pCtx.fetch(tk, { headers: { accept: 'application/json' }, signal: pCtx.signal }).finally(() => { owned.delete(tk); });
      }
      const p = (async () => {
        const directCfg = fast.syncCfg
          ?? await resolveTasksDirectStoreConfig(client, undefined, storeId, pCtx.fetch, pCtx.signal);
        if (directCfg) {
          return pCtx.fetch(storeV1Endpoint(directCfg, 'query'), {
            method: 'POST',
            headers: { accept: 'application/json', 'content-type': 'application/json' },
            body: JSON.stringify({
              op: 'incoming_tree',
              query: {
                root_id: tid,
                edge_kinds: ['replies_to'],
                exclusion: { exclude_tags: ['superseded'] },
                limit: TASKS_PREFETCH_THREAD_LIMIT,
              },
            }),
            signal: pCtx.signal,
          });
        }
        return pCtx.fetch(buildTaskLinkedThreadUrl(tid, storeId), { headers: { accept: 'application/json' }, signal: pCtx.signal });
      })();
      return p.finally(() => { owned.delete(tk); });
    };
    const ok = source
      ? scheduler.intent(tk, run, { source, domain: `thread:${tid}` })
      : scheduler.lookahead(tk, run, { domain: `thread:${tid}` });
    if (ok) {
      owned.add(tk);
      lruSet(linkedByTask, id, tk, 32);
      return tk;
    }
    return '';
  };
  const fetchOne = async (id: string, key: string, env: ReturnType<typeof readEnv>, pCtx: PrefetchContext, myEp: number): Promise<void> => {
    const cs = pCtx.signal;
    const { cache, storeId, scope } = env, sEp = st.epoch, sMg = st.mutationGen;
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
    const r = await requestTaskDetail(client, id, storeId, cs, {
      scope, cache, prefetch: true, priority: 'low', fetch: pCtx.fetch,
      onPromote: () => { void scheduler.consume(key); owned.delete(key); },
      ...hint,
    });
    if (cs.aborted || ep !== myEp || st.epoch !== sEp || st.mutationGen !== sMg || !allowed()) return;
    const aft = readEnv();
    if (aft.scope.key !== scope.key || aft.cache !== cache) return;
    const m = o.getRowMeta?.(id);
    if (r.parsed.task.id !== id || (m && isNewer(m.version, m.patchedAtGen ?? 0, r.parsed.task.version, sMg))) return;
    const asOfSeq = r.serverSeq ?? null;
    const wg = putTaskDetailLru(client, scope, r.parsed, {
      raw: r.raw, etag: r.etag, patchedAtGen: sMg, expectedEpoch: sEp,
      fetchedAtMs: now(), asOfSeq, syncSeq: null, fetchedMutGen: sMg, prefetched: !r.hadForeground,
    });
    if (wg !== null && cache && !r.hadForeground) {
      const mark = () => markTaskDetailPersisted(client, scope, id, wg, cache, ck, sEp);
      if (r.notModified && inOc) mark();
      else void putTasksPage(client, cache, scope, {
        key: ck, scopeKey: 'tasks:detail', kind: 'tasks', raw: r.raw, etag: r.etag,
        expectedEpoch: sEp, mirror: false, ...(asOfSeq !== null ? { asOfSeq } : {}),
      }).then((ok) => { if (ok && ep === myEp) mark(); });
    }
    const tid = threadIdOf(id, r.parsed);
    if (tid && !r.hadForeground && id !== o.getActiveTaskId?.() && allowed()) {
      warmThread(id, tid, storeId ?? scope.storeId);
    }
  };
  const submit = (raw: string, source: PrefetchIntentSource, src?: TasksPrefetchDwellSource): boolean => {
    const id = raw.trim();
    if (dead || !id) { if (src) cancelDwell(src); return false; }
    syncScope();
    if (!guard(false)) return false;
    if (!shared && ownedAuthExpired && !st.authBlocked) {
      ownedAuthExpired = false;
      scheduler.setAuthState('authenticated');
    }
    if (id === o.getActiveTaskId?.() || (o.canFetchTask && !o.canFetchTask(id))) {
      if (src) cancelDwell(src);
      return false;
    }
    const env = readEnv();
    const inFlight = hasInFlightTaskDetail(client, env.scope, id, env.storeId);
    const fresh = isLruFresh(st, env.scope, id, env.cache, undefined, now(), freshMs, o.getRowMeta?.(id));
    if (src) {
      const cur = bySrc.get(src);
      if (cur && cur.id !== id) cancelDwell(src);
      else if (cur && cur.id === id && owned.has(cur.key)) return true;
    } else {
      promotedId = id;
    }
    if (inFlight && !fresh) {
      const key = taskDetailUrl(id, env.storeId);
      if (!src && owned.has(key)) scheduler.intent(key, () => undefined, { source, domain: 'tasks' });
      else if (!src && promotedId === id) promotedId = '';
      return false;
    }
    if (fresh) {
      const tid = threadIdOf(id);
      const tk = tid ? warmThread(id, tid, env.storeId ?? env.scope.storeId, source) : '';
      if (tk && src) bySrc.set(src, { id, key: tk });
      else if (!tk) { if (src) cancelDwell(src); else if (promotedId === id) promotedId = ''; }
      return Boolean(tk);
    }
    const key = taskDetailUrl(id, env.storeId);
    const myEp = ep;
    const ok = scheduler.intent(key, (pCtx) => {
      if (ep !== myEp || !guard()) { owned.delete(key); return undefined; }
      const curEnv = readEnv();
      if (id === o.getActiveTaskId?.() || (o.canFetchTask && !o.canFetchTask(id)) || isDetailFresh(id, curEnv)) {
        owned.delete(key);
        return undefined;
      }
      return fetchOne(id, key, curEnv, pCtx, myEp).finally(() => {
        owned.delete(key);
        if (promotedId === id) promotedId = '';
      });
    }, { source, domain: 'tasks' });
    if (ok) {
      owned.add(key);
      if (src) bySrc.set(src, { id, key });
    } else if (!src && promotedId === id) {
      promotedId = '';
    }
    return ok;
  };
  const onGate = () => { if (!allowed()) cancelAll(); };
  const onWipe: TasksWipeListener = (reason) => {
    scKey = st.activeScope?.key ?? null;
    curC = null;
    linkedByTask.clear();
    cancelAll();
    if (reason === 'auth') resetOwnedScheduler('auth');
    else resetOwnedScheduler('scope', st.activeScope ?? undefined);
  };
  const dispose = (): void => {
    if (dead) return;
    dead = true;
    st.pfWipe.delete(onWipe);
    offSync?.(); mo?.disconnect();
    offSync = mo = null;
    cancelAll();
    linkedByTask.clear();
    if (!shared) scheduler.dispose();
    o.signal.removeEventListener('abort', dispose);
    o.hostSignal?.removeEventListener('abort', dispose);
    ac.abort();
    maybeReleasePurgeSubscription(st);
  };

  if (o.signal.aborted || o.hostSignal?.aborted) {
    dead = true;
    if (!shared) scheduler.dispose();
    ac.abort();
  } else {
    syncTasksCacheScope(client, initEnv.scope);
    scKey = initEnv.scope.key; curC = initEnv.cache;
    st.pfWipe.add(onWipe);
    ensurePurgeSubscription(st);
    o.signal.addEventListener('abort', dispose, { once: true });
    o.hostSignal?.addEventListener('abort', dispose, { once: true });
    doc?.addEventListener?.('visibilitychange', onGate, { signal: sig });
    const MO = doc?.defaultView?.MutationObserver ?? globalThis.MutationObserver;
    if (el && typeof MO === 'function') {
      try {
        mo = new MO(onGate);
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
            else { st.authBlocked = true; cancelAll(); resetOwnedScheduler('auth'); }
            return;
          }
          if (wasAuth && ph === 'live') {
            wasAuth = false;
            st.authBlocked = false;
            if (!shared && !dead) { ownedAuthExpired = false; scheduler.setAuthState('authenticated'); }
          }
          syncScope();
          if (ph !== 'live') cancelAll();
        });
      });
    }
  }

  return {
    scheduler,
    canPrefetch: allowed,
    syncScope,
    dwell(raw, src = 'pointer') { submit(raw, src === 'pointer' ? 'hover' : 'keyboard', src); },
    cancelDwell,
    prefetchNow(raw) { return submit(raw, 'pointerdown'); },
    consume,
    yieldToNavigation(yo) {
      if (dead) return;
      const keep = yo?.keepKey?.trim() || '';
      if (keep) consume(keep);
      cancelAll();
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
  if (typeof input.deferred_until_ms === 'number' && Number.isFinite(input.deferred_until_ms)) {
    body['deferred_until_ms'] = Math.trunc(input.deferred_until_ms);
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
  if (typeof body['deferred_until_ms'] === 'number') {
    patch['deferred_until_ms'] = body['deferred_until_ms'] > 0 ? body['deferred_until_ms'] : null;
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
  if (typeof input.deferred_until_ms === 'number' && Number.isFinite(input.deferred_until_ms)) {
    body['deferred_until_ms'] = Math.trunc(input.deferred_until_ms);
  }
  const coalesceKey = opts?.allowCoalesce === false ? undefined : `task:prop:${proposalId}`;
  const dependsOn = resolveTaskOutboxDeps(peekTasksOutbox(state), {
    clientOpId,
    targetProposalId: proposalId,
    refIds: input.member_ids ?? [],
    ...(coalesceKey ? { skipUnsentCoalesceKey: coalesceKey } : {}),
  });
  const verb = input.action === 'accept' ? 'Accept' : input.action === 'defer' ? 'Defer' : 'Dismiss';
  return state.enqueue({
    clientOpId,
    door: 'two-way',
    ...(dependsOn.length > 0 ? { dependsOn } : {}),
    ops: [{
      PatchNode: {
        id: proposalId,
        patch: input.action === 'defer'
          ? { deferred_until_ms: body['deferred_until_ms'] ?? now, updated_at_ms: now }
          : { status: input.action === 'accept' ? 'accepted' : 'dismissed', updated_at_ms: now },
      },
    }],
    mergePolicy: 'cas',
    ...(coalesceKey ? { coalesceKey } : {}),
    action: { kind: ACTION_TASK_PROPOSAL_RESOLVE, payload: { id: proposalId, body } },
    label: `${verb} ${proposalId}`.slice(0, 60),
  });
}

function assertNotAborted(signal?: AbortSignal): void {
  if (signal?.aborted) throw new TaskApiError('Request aborted', { status: 0, aborted: true });
}

export async function submitTaskCreate(opts: {
  readonly client: Pick<ImpClient, 'fetch'>;
  readonly outbox?: TasksOutboxState | null;
  readonly input: TaskCreateInput;
  readonly storeId?: string;
  readonly signal?: AbortSignal;
  readonly directStore?: boolean | TasksDirectStoreConfig | undefined;
}): Promise<TaskMutationResult> {
  const { client, outbox, input, storeId, signal, directStore } = opts, now = Date.now();
  assertNotAborted(signal);
  const explicitOpId = input.client_op_id?.trim();
  const clientOpId = explicitOpId || mintClientOpId(now);
  const taskId = input.id?.trim()
    || (explicitOpId ? `task-${explicitOpId.replace(/[^A-Za-z0-9._:-]/g, '').slice(0, 48)}` : mintTaskId(now));
  if (outbox) {
    const queued = await enqueueTaskCreate(outbox, { ...input, id: taskId, client_op_id: clientOpId });
    return { queued: true, clientOpId: queued.entry.clientOpId, taskId: queued.taskId, entry: queued.entry };
  }
  const body = buildCreateBody(input, taskId);
  const data = await requestTaskJson(client, 'POST', TASKS_LIST_PATH, { ...body, client_op_id: clientOpId }, storeId, signal, directStore);
  const created = isObj(data['task']) ? asStr(data['task']['id']) : '';
  return { queued: false, clientOpId, taskId: created || taskId, data };
}

export async function submitTaskUpdate(opts: {
  readonly client: Pick<ImpClient, 'fetch'>;
  readonly outbox?: TasksOutboxState | null;
  readonly taskId: string;
  readonly input: TaskUpdateInput;
  readonly storeId?: string;
  readonly signal?: AbortSignal;
  readonly prepare?: () => Promise<void> | void;
  readonly directStore?: boolean | TasksDirectStoreConfig | undefined;
}): Promise<TaskMutationResult> {
  const { client, outbox, taskId, input, storeId, signal, directStore } = opts;
  assertNotAborted(signal);
  const now = Date.now();
  const clientOpId = input.client_op_id?.trim() || mintClientOpId(now);
  const replyText = typeof input.reply === 'string' ? input.reply.trim() : '';
  const sid = storeId || outbox?.sync.peek().storeId || 'default';
  if (replyText) {
    recordTaskReplyOverlay(client, {
      clientOpId,
      taskId,
      storeId: sid,
      author: formatTaskReplyAuthor(clientViewerGetters.get(client)?.()),
      body: replyText,
      createdAt: now,
      pending: true,
    });
  }
  try {
    if (opts.prepare) await opts.prepare();
    if (outbox) {
      const entry = await enqueueTaskUpdate(outbox, taskId, { ...input, client_op_id: clientOpId });
      // Hand off pending rendering to `state.outbox` as the single source of truth; preserve any
      // `pending: false` ack bridge already recorded if the executor settled synchronously.
      if (replyText) deletePendingTaskReplyOverlay(client, clientOpId);
      return { queued: true, clientOpId: entry.clientOpId, taskId, entry };
    }
    const link = isLinkUpdate(input), body = buildUpdateBody(input, link);
    const data = await requestTaskJson(client, link ? 'POST' : 'PATCH', taskPath(taskId, link ? '/link' : ''), { ...body, client_op_id: clientOpId }, storeId, signal, directStore);
    if (replyText) {
      const replyId = typeof data['reply_id'] === 'string' ? data['reply_id'] : null;
      const threadId = typeof data['discussion_thread_id'] === 'string' ? data['discussion_thread_id'] : null;
      confirmTaskReplyOverlay(client, clientOpId, replyId, threadId);
    }
    return { queued: false, clientOpId, taskId, data };
  } catch (err) {
    if (replyText) deleteTaskReplyOverlay(client, clientOpId);
    throw err;
  }
}

export async function submitTaskDecide(opts: {
  readonly client: Pick<ImpClient, 'fetch'>;
  readonly outbox?: TasksOutboxState | null;
  readonly taskId: string;
  readonly input: TaskDecideInput;
  readonly storeId?: string;
  readonly signal?: AbortSignal;
  readonly directStore?: boolean | TasksDirectStoreConfig | undefined;
}): Promise<TaskMutationResult> {
  const { client, outbox, taskId, input, storeId, signal, directStore } = opts;
  assertNotAborted(signal);
  const clientOpId = input.client_op_id?.trim() || mintClientOpId();
  if (outbox) {
    const entry = await enqueueTaskDecide(outbox, taskId, { ...input, client_op_id: clientOpId });
    return { queued: true, clientOpId: entry.clientOpId, taskId, entry };
  }
  const body: Record<string, unknown> = { action: input.action, client_op_id: clientOpId };
  if (input.decision_id) body['decision_id'] = input.decision_id;
  if (input.answer !== undefined) body['answer'] = input.answer;
  if (input.resume_status !== undefined) body['resume_status'] = input.resume_status;
  if (input.expected_version !== undefined) body['expected_version'] = input.expected_version;
  const data = await requestTaskJson(client, 'POST', taskPath(taskId, '/decide'), body, storeId, signal, directStore);
  return { queued: false, clientOpId, taskId, data };
}

export async function submitTaskProposalResolve(opts: {
  readonly client: Pick<ImpClient, 'fetch'>;
  readonly outbox?: TasksOutboxState | null;
  readonly proposalId: string;
  readonly input: TaskProposalResolveInput;
  readonly storeId?: string;
  readonly signal?: AbortSignal;
  readonly directStore?: boolean | TasksDirectStoreConfig | undefined;
}): Promise<TaskMutationResult> {
  const { client, outbox, proposalId, input, storeId, signal, directStore } = opts;
  assertNotAborted(signal);
  const clientOpId = input.client_op_id?.trim() || mintClientOpId();
  if (outbox) {
    const entry = await enqueueTaskProposalResolve(outbox, proposalId, { ...input, client_op_id: clientOpId });
    return { queued: true, clientOpId: entry.clientOpId, entry };
  }
  const body: Record<string, unknown> = { action: input.action, client_op_id: clientOpId };
  if (input.title && input.title.trim()) body['title'] = input.title.trim();
  if (input.expected_version !== undefined) body['expected_version'] = input.expected_version;
  if (typeof input.deferred_until_ms === 'number' && Number.isFinite(input.deferred_until_ms)) {
    body['deferred_until_ms'] = Math.trunc(input.deferred_until_ms);
  }
  const data = await requestTaskJson(client, 'POST', propPath(proposalId), body, storeId, signal, directStore);
  return { queued: false, clientOpId, data };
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
      if (cur && !(isObj(cur.raw) && isTruncatedNodeBody(cur.raw['task']))) {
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
  readonly directStore?: boolean | TasksDirectStoreConfig | undefined;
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
        opts.directStore,
      );
      if (ctx.signal.aborted) {
        return { ok: false, kind: 'network', message: 'Request timed out', sent: true };
      }
      if (entry.action?.kind === ACTION_TASK_UPDATE && typeof body['reply'] === 'string' && body['reply'].trim()) {
        const tid = asStr(entry.action.payload['id']).trim();
        const replyId = typeof data['reply_id'] === 'string' ? data['reply_id'] : null;
        const threadId = typeof data['discussion_thread_id'] === 'string' ? data['discussion_thread_id'] : null;
        if (tid) {
          confirmTaskReplyOverlay(opts.client, entry.clientOpId, replyId, threadId, {
            taskId: tid,
            storeId: ctx.storeId || 'default',
            author: formatTaskReplyAuthor(clientViewerGetters.get(opts.client)?.()),
            body: body['reply'].trim(),
            createdAt: entry.createdAt,
          });
        }
      }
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
      resolved: hit?.status === 'done',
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
  const hasDefer = typeof body['deferred_until_ms'] === 'number';
  const nextDefer = hasDefer ? (body['deferred_until_ms'] as number > 0 ? body['deferred_until_ms'] as number : null) : undefined;
  const clearAuto = clearBlocker || explicitPark || status === 'blocked' || isTerminalStatus(status) || (nextDefer != null);
  return {
    ...base,
    ...(!clearsCircuit && prevCircuitOpen === true ? { circuit_open: true } : {}),
    ...(!clearsPark && prevParkedStage !== undefined ? { parked_stage: prevParkedStage } : {}),
    ...(nextParkedReason !== undefined ? { parked_reason: nextParkedReason } : {}),
    ...(clearBlocker ? { blocker: null, attention: null } : {}),
    ...(nextDefer !== undefined ? { deferred_until_ms: nextDefer } : {}),
    ...(nextDefer != null ? { attention: null, attention_reason: null } : {}),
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
  readonly parkedIds: ReadonlySet<string>;
} {
  const relevant = outbox.filter((e) => {
    const k = e.action?.kind;
    return k === ACTION_TASK_CREATE || k === ACTION_TASK_UPDATE || k === ACTION_TASK_DECIDE || k === ACTION_TASK_PROPOSAL_RESOLVE;
  });
  if (relevant.length === 0) {
    return { tasks: baseTasks, proposals: baseProposals, pendingById: new Map(), parkedIds: new Set() };
  }
  const parkedOps = collectParkedOpIds(outbox);
  const blockedOps = new Set<string>();
  for (const e of outbox) if (STATUS_RANK[e.status] >= 3) blockedOps.add(e.clientOpId);
  if (blockedOps.size > 0) {
    for (let grew = true; grew;) {
      grew = false;
      for (const e of outbox) {
        if (e.status !== 'acked' && !blockedOps.has(e.clientOpId) && e.dependsOn?.some((d) => blockedOps.has(d))) {
          blockedOps.add(e.clientOpId); grew = true;
        }
      }
    }
  }
  const byId = new Map<string, TaskRow>(baseTasks.map((t) => [t.id, t]));
  const pendingById = new Map<string, PendingStatus>();
  const parkedIds = new Set<string>();
  const hiddenProposals = new Set<string>();
  const propById = baseProposals.length > 0 ? new Map(baseProposals.map((p) => [p.id, p])) : null;
  for (const e of relevant) {
    const k = e.action!.kind;
    const id = asStr(e.action!.payload['id']).trim();
    if (!id) continue;
    recordPending(pendingById, id, e.status);
    const blocked = blockedOps.has(e.clientOpId);
    if (e.status === 'queued' && (blocked || parkedOps.has(e.clientOpId))) parkedIds.add(id);
    if (k === ACTION_TASK_PROPOSAL_RESOLVE) {
      if (!blocked && (e.status === 'queued' || e.status === 'inflight')) {
        hiddenProposals.add(id);
      } else if (e.status === 'acked' && propById) {
        const b = isObj(e.action!.payload['body']) ? e.action!.payload['body'] : null;
        const exp = typeof b?.['expected_version'] === 'number' ? b['expected_version'] : undefined;
        const curP = propById.get(id);
        if (curP && exp !== undefined && curP.node_version <= exp) hiddenProposals.add(id);
      }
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
    if (blocked) continue;
    const cur = byId.get(id);
    if (cur) byId.set(id, patchTaskRow(cur, e, byId));
  }
  const proposals = hiddenProposals.size > 0
    ? baseProposals.filter((p) => !hiddenProposals.has(p.id))
    : baseProposals;
  return { tasks: [...byId.values()], proposals, pendingById, parkedIds };
}

/** Projects pending `task.*` outbox entries and retained replies onto a single task detail. */
export function applyTaskDetailOutboxOverlay(
  taskId: string,
  base: TaskDetailPayload | null,
  outbox: readonly OutboxEntry[],
  storeId = 'default',
  opts?: {
    readonly replyOverlays?: readonly RetainedTaskReply[];
    readonly viewer?: string;
  },
): { readonly detail: TaskDetailPayload | null; readonly pendingStatus: PendingStatus | null; readonly pendingParked: boolean } {
  if (!taskId) return { detail: null, pendingStatus: null, pendingParked: false };
  const seed = base ? [base.task, ...base.ancestors, ...base.children] : [];
  const { tasks, pendingById, parkedIds } = applyTasksOutboxOverlay(seed, [], outbox);
  const pendingStatus = pendingById.get(taskId) ?? null;
  const pendingParked = parkedIds.has(taskId);
  const parkedOps = outbox.length > 0 ? collectParkedOpIds(outbox) : null;
  const baseThread = base?.thread ?? [];
  const overlayByOp = new Map<string, RetainedTaskReply>();
  for (const ov of opts?.replyOverlays ?? []) {
    if (ov.taskId === taskId) overlayByOp.set(ov.clientOpId, ov);
  }
  const outboxReplies = new Map<string, OutboxEntry>();
  for (const e of outbox) {
    if (e.action?.kind !== ACTION_TASK_UPDATE) continue;
    if (asStr(e.action.payload['id']).trim() !== taskId) continue;
    const b = isObj(e.action.payload['body']) ? e.action.payload['body'] : null;
    if (b && typeof b['reply'] === 'string' && b['reply'].trim()) outboxReplies.set(e.clientOpId, e);
  }
  const extraReplies: TaskThreadMessage[] = [];
  let inferredThreadId: string | null = null;
  const allOpIds = new Set<string>([...outboxReplies.keys(), ...overlayByOp.keys()]);
  for (const opId of allOpIds) {
    const ob = outboxReplies.get(opId);
    const ov = overlayByOp.get(opId);
    if (ov?.threadId) inferredThreadId = ov.threadId;
    const alreadyInServer = baseThread.some((m) =>
      (ov?.replyId && m.id === ov.replyId)
      || (m.client_op_id && m.client_op_id === opId)
      || (ov && !ov.pending && !ov.replyId && m.body === ov.body && Math.abs(m.created_at - ov.createdAt) < 120_000));
    if (alreadyInServer) continue;
    const bodyText = ov?.body
      || (ob && isObj(ob.action?.payload['body']) && typeof ob.action!.payload['body']['reply'] === 'string'
        ? ob.action!.payload['body']['reply'].trim()
        : '');
    if (!bodyText) continue;
    const pStatus: PendingStatus | null = ob
      ? (ob.status === 'acked' ? null : ob.status)
      : (ov?.pending ? 'queued' : null);
    const pParked = Boolean(pStatus === 'queued' && parkedOps?.has(opId));
    extraReplies.push(frz({
      id: ov?.replyId || `msg-${opId}`,
      author: ov?.author || formatTaskReplyAuthor(opts?.viewer),
      body: bodyText,
      thread_id: ov?.threadId ?? base?.discussion_thread_id ?? base?.thread_id ?? null,
      node_id: taskId,
      client_op_id: opId,
      ...(pStatus ? { pending_status: pStatus } : {}),
      ...(pParked ? { pending_parked: true } : {}),
      waiting_on: [],
      created_at: ov?.createdAt ?? ob?.createdAt ?? Date.now(),
    }));
  }
  if (tasks === seed && extraReplies.length === 0) return { detail: base, pendingStatus, pendingParked };
  const byId = new Map(tasks.map((t) => [t.id, t]));
  const task = byId.get(taskId) ?? base?.task;
  if (!task) return { detail: base, pendingStatus, pendingParked };
  const childIds = new Set([...(base?.children.map((c) => c.id) ?? []), ...task.children_ids]);
  const children = [...childIds].map((id) => byId.get(id)).filter((c): c is TaskRow => Boolean(c));
  const ancestors = base
    ? (task.parent_id === null ? [] : base.ancestors.map((a) => byId.get(a.id) ?? a))
    : (task.parent_id && byId.has(task.parent_id) ? [byId.get(task.parent_id)!] : []);
  const nextThread = extraReplies.length > 0
    ? frz([...baseThread, ...extraReplies.sort((a, b) => a.created_at - b.created_at)])
    : base?.thread;
  const resolvedTid = base?.discussion_thread_id ?? base?.thread_id ?? inferredThreadId;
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
      ...(nextThread !== undefined ? { thread: nextThread } : {}),
      ...(resolvedTid ? { thread_id: resolvedTid, discussion_thread_id: resolvedTid } : {}),
    },
    pendingStatus,
    pendingParked,
  };
}

export function outboxStatusBadge(status: PendingStatus | null | undefined, ctx?: CommitBadgeContext): CommitBadge | null {
  return resolveCommitBadge(status, ctx);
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

// `tasks.detail` widget + shared HTTP/reactive task mutation runtime (`specs/tasks.md`).
// Zero cross-plugin imports; uses `@imp/core/*`, `@imp/components/*`, and `./tasks_model.js`.



export const TASKS_DETAIL_WIDGET = 'tasks.detail' as const;

export const TASKS_DETAIL_MANIFEST: WidgetManifest = frz({
  schemaVersion: 1,
  kind: TASKS_DETAIL_WIDGET,
  title: 'Task Detail',
  description: 'Inspect and act on a single task, its dependencies, origins, decisions, and timeline.',
  icon: 'check-square',
  mode: 'module',
  slot: 'view:tasks.detail',
  order: 31,
  capabilities: frz({
    capabilities: frz(['ui.read', 'ui.navigate', 'state.read', 'state.write'] as const),
    reads: frz(['tasks:*', 'sync:*']),
    writes: frz(['tasks:*']),
  }),
});

export interface TasksStoreNodeLike {
  readonly id: string;
  readonly tags?: readonly string[];
  readonly body?: unknown;
  readonly deleted?: boolean;
}

export interface TasksReadableState {
  readonly sync?: ReadonlySignal<SyncStatus | PluginSyncStatus>;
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
          id.includes('task_dispatch') ||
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
        if (
          (k === 'table.put' || k === 'table.patch' || k === 'table.deleted')
          && typeof op.payload?.['table'] === 'string'
        ) {
          if (!TASKS_NOISE_TABLES.has(op.payload['table'])) return true;
          break;
        }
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
    if (!isRecord(body)) continue;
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
  readonly view?: ReadonlySignal<string>;
  readonly client?: Pick<ImpClient, 'fetch'>;
  readonly state?: TasksReadableState;
  readonly subscribeStoreDelta?: TasksSubscribeStoreDelta;
  readonly minRefreshIntervalMs?: number;
  readonly offlineCache?: TasksOfflineCacheLike | null;
  readonly prefetch?: PrefetchScheduler;
  readonly setIdleWarmHint?: (kind: 'unread_channel' | 'needs_you', value: string | null) => void;
  readonly cacheScope?: TasksCacheScopeInput;
  readonly getSetting?: (path: string) => unknown;
  readonly getViewerUserName?: () => string;
  readonly navigate?: (next: Readonly<Record<string, unknown>>, opts?: { readonly replace?: boolean }) => void;
  readonly registerCommand?: (spec: unknown, sig?: AbortSignal) => () => void;
  readonly registerActionExecutor?: (kind: string, fn: OutboxActionExecutor, sig?: AbortSignal) => () => void;
  readonly notifyMutated?: () => void;
  readonly onRefreshSummary?: () => void;
  readonly directStore?: boolean | TasksDirectStoreConfig | undefined;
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
  if (host?.directStore !== undefined) configureTasksDirectStore(client, host.directStore);
  const outboxState = isTasksOutboxState(host?.state) ? host.state : null;
  const syncSig = host?.state?.sync ?? ctx.state.sync;
  const getCache = (): TasksOfflineCacheLike | null => getTasksOfflineCache(host?.offlineCache);
  const getStoreId = (): string | undefined => syncSig?.peek().storeId;
  const getSourceView = (): string | undefined => {
    const raw = host?.view?.peek() ?? ctx.params.peek()['view'];
    return isValidSourceView(raw) ? raw : undefined;
  };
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
  const updateTask = (taskId: string, input: TaskUpdateInput, explicitStoreId?: string) => {
    const storeId = explicitStoreId?.trim() || getStoreId();
    return submitTaskUpdate({
      client,
      outbox: outboxState,
      taskId,
      input,
      ...(storeId !== undefined ? { storeId } : {}),
      signal: sig,
      ...(host?.directStore !== undefined ? { directStore: host.directStore } : {}),
    });
  };
  const patchTaskApi = (t: TaskRow, payload: Record<string, unknown>): Promise<unknown> =>
    postTaskJson(client, 'PATCH', `${TASKS_LIST_PATH}/${encodeURIComponent(t.id)}`, { expected_version: t.version, ...payload }, t.storeId?.trim() || getStoreId(), sig, host?.directStore);
  const toasts = createWorkingToasts(doc, sig);
  const warnOffline = (what = 'complete this action', oneWay = false): void => {
    toasts.emit({ title: 'Unavailable offline', description: `Reconnect to ${what}${oneWay ? ' (E_OFFLINE_ONE_WAY)' : ''}.`, tone: 'warn', durationMs: 3000 });
  };
  const readMutErr = (err: unknown, wt: ImpToast | null, isLive: () => boolean): { status: number; msg: string; safe: string } | null => {
    const status = err instanceof TaskApiError ? err.status : 0;
    if (status === 401) { toasts.dismiss(wt); clearTasksMemoryCache(client, 'auth', getCache()); return null; }
    if (!isLive()) { toasts.dismiss(wt); return null; }
    const msg = err instanceof Error && err.message.trim() ? err.message.trim() : String(err);
    return { status, msg, safe: escapeApprovalText(msg) };
  };
  const hasOb = Boolean(outboxState);
  const hasHostDelta = typeof host?.subscribeStoreDelta === 'function';
  const hasDeltaFilter = hasHostDelta || typeof ctx.subscribeScopedDelta === 'function';
  const minIntervalMs = Math.max(0, host?.minRefreshIntervalMs ?? (hasHostDelta ? 1_200 : 0));
  const mkEl = <K extends keyof HTMLElementTagNameMap>(tag: K, cls?: string, text?: string, part?: string) => mkTaskEl(doc, tag, cls, text, part);
  const act = (k: TaskActKind, id: string, o?: Parameters<typeof buildTaskAct>[3]): TaskMutMeta => buildTaskAct(k, id, hasOb, o);
  const settleMutErr = (wt: ImpToast | null, status: number, description: string, title?: string, conflictTitle = 'Task changed \u2014 refreshing'): void => {
    toasts.settle(wt, { title: status === 409 ? conflictTitle : (title ?? 'Action failed'), description, tone: status === 409 ? 'warn' : 'danger', durationMs: 5000 });
  };
  const watchQueuedOp = (
    res: unknown,
    wt: ImpToast | null,
    o: {
      readonly done?: string | undefined;
      readonly desc?: string | undefined;
      readonly tone?: ToastTone | undefined;
      readonly errorTitle?: string | undefined;
      readonly isLive: () => boolean;
      readonly onAcked?: () => void;
      readonly onConflict?: () => void;
    },
  ): void => {
    const opId = res && typeof res === 'object' && typeof (res as Record<string, unknown>)['clientOpId'] === 'string'
      ? (res as Record<string, string>)['clientOpId']!
      : '';
    const desc = o.desc ? { description: o.desc } : {};
    const settleQueued = (cur: ImpToast | null): void => {
      if (o.done) toasts.settle(cur, { title: `${o.done} (queued)`, ...desc, tone: o.tone ?? 'ok', durationMs: 3000 });
      else toasts.dismiss(cur);
    };
    if (!outboxState || !opId) { settleQueued(wt); return; }
    let activeWt: ImpToast | null = wt;
    let sawSent = false;
    let parkedNotified = false;
    let finished = false;
    let stop: (() => void) | null = null;
    const end = (): void => { finished = true; stop?.(); };
    const take = (): ImpToast | null => { const c = activeWt; activeWt = null; return c; };
    stop = effect(() => {
      const ob = outboxState.outbox.value;
      const off = isTasksSyncOffline(syncSig?.value ?? outboxState.sync.value);
      if (finished) return;
      if (!o.isLive()) { toasts.dismiss(take()); end(); return; }
      const hit = ob.find((e) => e.clientOpId === opId);
      if (hit && (hit.status === 'inflight' || hit.attempts > 0 || hit.needsProbe)) sawSent = true;
      if (hit && (hit.status === 'queued' || hit.status === 'inflight')) {
        const parked = hit.status === 'queued' && (off || collectParkedOpIds(ob).has(opId));
        if (parked && !parkedNotified) {
          parkedNotified = true;
          untrack(() => settleQueued(take()));
        }
        return;
      }
      end();
      untrack(() => {
        if (hit?.status === 'conflict') {
          settleMutErr(take(), 409, escapeApprovalText(hit.conflict?.reason || hit.error?.message || 'Needs review'), o.errorTitle);
          if (!off) o.onConflict?.();
        } else if (hit?.status === 'failed' || hit?.status === 'unknown') {
          const msg = escapeApprovalText(hit.error?.message || 'Needs review');
          settleMutErr(take(), hit.status === 'unknown' ? 409 : 0, msg, o.errorTitle, 'Needs review');
        } else if (hit?.status === 'acked' || (sawSent && !off)) {
          const c = take();
          if (c && o.done) toasts.settle(c, { title: o.done, ...desc, tone: o.tone ?? 'ok', durationMs: 3000 });
          else toasts.dismiss(c);
          o.onAcked?.();
        } else {
          toasts.dismiss(take());
        }
      });
    }, { signal: sig });
    if (finished) stop();
  };
  return { client, outboxState, hasOb, hasDeltaFilter, minIntervalMs, syncSig, getCache, getStoreId, getSourceView, isOffline, getViewer, getScope, updateTask, patchTaskApi, toasts, warnOffline, readMutErr, settleMutErr, watchQueuedOp, mkEl, act };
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
  defineDecisionCard();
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

export function fillSkeletonSlot(doc: Document, slot: HTMLElement, ready: boolean, names: readonly string[]): void {
  slot.dataset['state'] = ready ? 'skeleton' : 'quiet';
  if (!ready) { if (slot.childNodes.length > 0) slot.replaceChildren(); return; }
  if (slot.childNodes.length > 0) return;
  for (const name of names) {
    const sk = doc.createElement('imp-skeleton') as ImpSkeleton;
    sk.setAttribute('variant', 'rect');
    sk.setAttribute('delay', '0');
    if (name) sk.dataset['slot'] = name;
    slot.append(sk);
  }
}

export function createSkeletonGate(sig: AbortSignal, isLoading: () => boolean, onReady: () => void) {
  let ready = false, timer: ReturnType<typeof setTimeout> | null = null;
  const clear = (): void => { if (timer !== null) { clearTimeout(timer); timer = null; } ready = false; };
  const sync = (active: boolean): void => {
    if (!active) { clear(); return; }
    if (ready || timer !== null || sig.aborted) return;
    timer = setTimeout(() => { timer = null; if (!sig.aborted && isLoading()) { ready = true; onReady(); } }, TASKS_LOADING_DELAY_MS);
  };
  return { ready: () => ready, clear, sync };
}

export function createReloadQueue() {
  let pending = false, bypass = false, waiters: Array<() => void> = [];
  const take = (): [boolean, boolean, Array<() => void>] => {
    const out: [boolean, boolean, Array<() => void>] = [pending, bypass, waiters];
    pending = false; bypass = false; waiters = [];
    return out;
  };
  const drain = (ws: readonly (() => void)[]): void => { for (const r of ws) r(); };
  return {
    isPending: () => pending,
    enqueue: (bp?: boolean): Promise<void> => { pending = true; if (bp) bypass = true; return new Promise((r) => { waiters.push(r); }); },
    clear: (): void => { drain(take()[2]); },
    finish: (canRun: boolean, run: (bp: boolean) => Promise<void>): boolean => {
      const [p, bp, ws] = take();
      if (p && canRun) { void run(bp).finally(() => drain(ws)); return true; }
      drain(ws);
      return false;
    },
  };
}

export function createReloadTimer(
  doc: Document, sig: AbortSignal, baseMs: number, minMs: number,
  keepOnRespect: boolean, canRun: () => boolean, run: () => void,
) {
  let timer: ReturnType<typeof setTimeout> | null = null, dirty = false, lastAt = 0;
  const hidden = (): boolean => doc.visibilityState === 'hidden';
  const cancel = (): void => { if (timer) { clearTimeout(timer); timer = null; } dirty = false; };
  const schedule = (respect: boolean, fixedMs?: number): void => {
    if (fixedMs !== undefined) {
      if (timer) clearTimeout(timer);
      timer = setTimeout(() => { timer = null; run(); }, fixedMs);
      return;
    }
    if (sig.aborted || !canRun()) return;
    if (hidden()) { dirty = true; return; }
    let delay = baseMs;
    if (respect && minMs > 0 && lastAt > 0) delay = Math.max(delay, minMs - (Date.now() - lastAt));
    if (timer) { if (respect && keepOnRespect) return; clearTimeout(timer); }
    timer = setTimeout(() => {
      timer = null;
      if (sig.aborted || !canRun()) return;
      if (hidden()) { dirty = true; return; }
      lastAt = Date.now(); dirty = false; run();
    }, delay);
  };
  return {
    hidden, cancel, schedule,
    clearDirty: () => { dirty = false; },
    takeDirty: () => { const d = dirty; dirty = false; return d; },
    markLoaded: () => { dirty = false; lastAt = Date.now(); },
  };
}

export function createRouteLink(
  doc: Document, label: string, params: Record<string, string>,
  onNav: (p: Record<string, string>) => void, part?: string, stop = false,
): HTMLAnchorElement {
  const a = mkTaskEl(doc, 'a', 'imp-tasks-ext-link', label, part);
  a.setAttribute('href', `/?${Object.entries(params).map(([k, v]) => `${k}=${encodeURIComponent(v)}`).join('&')}`);
  a.addEventListener('click', (ev) => {
    if (stop) ev.stopPropagation();
    if (isModifiedEvent(ev)) return;
    ev.preventDefault();
    onNav(params);
  });
  return a;
}

const STATUS_META: Record<TaskStatus, readonly [string, BadgeTone]> = {
  todo: ['Todo', 'neutral'],
  in_progress: ['In progress', 'accent'],
  in_review: ['In review', 'accent'],
  approved: ['Approved', 'ok'],
  needs_decision: ['Needs decision', 'warn'],
  blocked: ['Blocked', 'danger'],
  done: ['Done', 'ok'],
  cancelled: ['Cancelled', 'neutral'],
  archived: ['Archived', 'neutral'],
};
export const statusTone = (s: TaskStatus): BadgeTone => STATUS_META[s]?.[1] ?? 'neutral';
export const statusLabel = (s: TaskStatus): string => STATUS_META[s][0];
const statusGlyph = (s: TaskStatus): string =>
  s === 'done' ? '\u2713' : s === 'cancelled' ? '\u2715' : s === 'in_progress' ? '\u25cf' : s === 'in_review' ? '\u25d0' : s === 'approved' ? '\u25b8' : (s === 'blocked' || s === 'needs_decision') ? '!' : s === 'todo' ? '\u25cb' : '?';
export const blockerTone = (c: TaskBlockerCategory): BadgeTone =>
  c === 'waiting' ? 'warn' : c === 'dependency' ? 'info' : c === 'parked' ? 'neutral' : 'danger';

const TASK_STATUS_OPTIONS: readonly SelectOption[] = frz(
  (Object.keys(STATUS_META) as TaskStatus[]).map((value) => frz({ value, label: STATUS_META[value][0] })),
);

export const TASK_PRIORITY_OPTIONS: readonly SelectOption[] = frz(
  [0, 1, 2, 3, 4].map((p) => frz({ value: String(p), label: `P${p}` })),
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
      const body = node && !node.deleted && isRecord(node.body) ? node.body : null;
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
  const d = task.decision;
  for (const r of [principals.primary, principals.owner, principals.worker, principals.assignee, ...principals.reviewers, d?.requested_by, d?.decider]) addRaw(r);
  for (const t of [
    task.title, task.summary, task.description, task.active_form, task.blocked_reason, task.parked_reason,
    task.blocker?.summary, task.resolution, d?.question, d?.why_blocked, d?.recommendation,
    ...(task.acceptance ?? []), ...(task.steps ?? []),
  ]) addTextProbeHandles(t, out);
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

function createWaitingIconEl(doc: Document): HTMLElement {
  const ic = doc.createElement('imp-icon');
  ic.setAttribute('name', 'hourglass');
  ic.setAttribute('size', '12');
  ic.setAttribute('aria-hidden', 'true');
  return ic;
}

function createWaitingBadgeEl(doc: Document, label: string, tone: 'info' | 'warn'): ImpBadge {
  const b = createBadgeEl(doc, '', tone);
  b.append(createWaitingIconEl(doc), makeTextNode(doc, label));
  b.title = label;
  return b;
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
    return createWaitingBadgeEl(doc, label, tone);
  }
  if (entry.label && hasLinkableTaskMention(entry.label, ctx)) {
    const pill = mkTaskEl(doc, 'span', 'imp-tasks-waiting-pill');
    pill.setAttribute('data-tone', tone);
    pill.title = label;
    setTaskMentionText(pill, entry.label, opts);
    pill.insertBefore(createWaitingIconEl(doc), pill.childNodes[0] ?? null);
    return pill;
  }
  const target = resolveTaskProfileTarget(entry.target, kind, ctx);
  if (!target) {
    return createWaitingBadgeEl(doc, label, tone);
  }
  const aria = `${label} — open ${target.kind === 'agent' ? 'agent' : 'profile'} @${target.id}`;
  const a = buildProfileAnchor(doc, target, '', () => opts, 'imp-tasks-principal-badge', opts?.signal, aria);
  a.append(createWaitingIconEl(doc), makeTextNode(doc, label));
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

const TASK_BLOB_PATH_RE = /^((?:\/[A-Za-z0-9._-]+)*\/api\/(?:v1\/)?blobs\/[A-Za-z0-9._-]+)(?:\?([^#]*))?$/;
const TASK_COMPACT_THUMB_MAX_VW = 480;
const TASK_SVG_NAME_RE = /\.svgz?$/i;

export interface TaskBlobThumbTarget {
  readonly thumbUrl: string;
  readonly fullUrl: string;
  readonly thumbWidth: 320 | 640;
}

/**
 * Resolves an inline `/api/blobs/<id>` image URL to the server's canonical `{320, 640}` thumbnail
 * tier (`?w=320|640`) plus its full-resolution click/fallback URL. Returns `null` for non-blob
 * URLs, explicit `thumb=0`/`thumb=false`, unsafe path segments, or SVG filenames.
 */
export function resolveTaskBlobThumb(
  rawSrc: string,
  viewportWidth?: number,
  alt?: string,
): TaskBlobThumbTarget | null {
  const trimmed = rawSrc.trim();
  if (!trimmed || trimmed.startsWith('//')) return null;
  if (alt && TASK_SVG_NAME_RE.test(alt.trim())) return null;
  const m = TASK_BLOB_PATH_RE.exec(trimmed);
  if (!m) return null;
  const pathPart = m[1]!;
  if (pathPart.split('/').some((seg) => seg === '.' || seg === '..')) return null;
  const qs = new URLSearchParams(m[2] ?? '');
  const thumbFlag = qs.get('thumb')?.trim().toLowerCase();
  if (thumbFlag === '0' || thumbFlag === 'false') return null;
  const fullQs = new URLSearchParams(qs);
  fullQs.delete('w');
  fullQs.delete('thumb');
  const fullQ = fullQs.toString();
  const fullUrl = fullQ ? `${pathPart}?${fullQ}` : pathPart;
  const thumbWidth: 320 | 640 =
    typeof viewportWidth === 'number' && viewportWidth > 0 && viewportWidth <= TASK_COMPACT_THUMB_MAX_VW
      ? 320
      : 640;
  const thumbQs = new URLSearchParams(fullQs);
  thumbQs.set('w', String(thumbWidth));
  return { thumbUrl: `${pathPart}?${thumbQs.toString()}`, fullUrl, thumbWidth };
}

function hydrateTaskBlobImage(
  img: HTMLImageElement,
  doc: Document,
  allowLinks: boolean,
  inAnchor: boolean,
  sig?: AbortSignal,
): boolean {
  if (img.dataset?.['blobThumbWired'] === '1') return false;
  const rawSrc = (img.getAttribute?.('src') || img.src || '').trim();
  if (!rawSrc || !TASK_BLOB_PATH_RE.test(rawSrc)) return false;
  const alt = (img.alt || img.getAttribute?.('alt') || '').trim();
  const vw = doc.defaultView?.innerWidth;
  const resolved = resolveTaskBlobThumb(rawSrc, vw, alt);
  const isSvg = TASK_SVG_NAME_RE.test(alt);
  const fullUrl = resolved ? resolved.fullUrl : rawSrc;
  if (img.dataset) {
    img.dataset['blobThumbWired'] = '1';
    img.dataset['fullSrc'] = fullUrl;
  }
  img.loading = 'lazy';
  img.decoding = 'async';
  if (resolved && rawSrc !== resolved.thumbUrl) {
    img.setAttribute('src', resolved.thumbUrl);
  }
  let addedAnchor = false;
  const parent = img.parentNode as HTMLElement | null;
  let ancAnchor: HTMLElement | null = null;
  if (inAnchor) {
    for (let cur = parent; cur; cur = cur.parentNode as HTMLElement | null) {
      if ((cur.tagName ?? '').toLowerCase() === 'a') { ancAnchor = cur; break; }
    }
  }
  if (ancAnchor) {
    const href = (ancAnchor.getAttribute?.('href') ?? '').trim();
    const hrefTarget = resolveTaskBlobThumb(href, vw);
    if (hrefTarget && hrefTarget.fullUrl === fullUrl && href !== fullUrl) {
      ancAnchor.setAttribute('href', fullUrl);
    }
  } else if (allowLinks && !inAnchor && parent) {
    const a = mkTaskEl(doc, 'a', 'imp-tasks-md-img-link');
    a.setAttribute('href', fullUrl);
    a.setAttribute('target', '_blank');
    a.setAttribute('rel', 'noopener noreferrer');
    replaceChildWithNodes(parent, img, [a]);
    a.appendChild(img);
    isolateTaskAnchor(a, sig);
    addedAnchor = true;
  }
  const replaceWithLabel = (): void => {
    const host = img.parentNode;
    if (!host) return;
    const label = alt || 'Attachment';
    replaceChildWithNodes(host, img, [makeTextNode(doc, label)]);
  };
  if (isSvg) {
    replaceWithLabel();
    return addedAnchor;
  }
  if (typeof img.addEventListener === 'function') {
    let triedFallback = img.dataset?.['thumbFallback'] === '1';
    img.addEventListener('error', () => {
      if (resolved && !triedFallback && img.getAttribute?.('src') !== fullUrl) {
        triedFallback = true;
        if (img.dataset) img.dataset['thumbFallback'] = '1';
        img.setAttribute('src', fullUrl);
        return;
      }
      replaceWithLabel();
    }, sig ? { signal: sig } : undefined);
  }
  return addedAnchor;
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
  const inlineImages: Array<{ readonly img: HTMLImageElement; readonly inAnchor: boolean }> = [];

  const walk = (node: Node, inAnchor: boolean): void => {
    for (const c of Array.from(node.childNodes)) {
      if (isTextLikeNode(c)) {
        if (!inAnchor && allowLinks && (c.textContent ?? '').includes('@')) textHits.push(c);
        continue;
      }
      const el = c as HTMLElement;
      const tag = (el.tagName ?? '').toLowerCase();
      if (!tag) continue;
      if (tag === 'img') {
        if (stripImages) imageHits.push(el as HTMLImageElement);
        else inlineImages.push({ img: el as HTMLImageElement, inAnchor });
        continue;
      }
      if (tag === 'a') {
        if (allowLinks) {
          isolateTaskAnchor(el, sig);
          hasAnchor = true;
        } else {
          unwrapAnchors.push(el);
        }
        walk(el, true);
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
  for (const { img, inAnchor } of inlineImages) {
    if (hydrateTaskBlobImage(img, doc, allowLinks, inAnchor, sig)) hasAnchor = true;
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

export function createCommitBadgeEl(doc: Document, badge: CommitBadge): ImpBadge {
  const b = createBadgeEl(doc, badge.label, badge.tone, 'outline');
  b.dataset['part'] = 'outbox-badge';
  b.dataset['commitState'] = badge.state;
  return b;
}

export function createAutoHandlingBadge(doc: Document, label: string): ImpBadge {
  const b = createBadgeEl(doc, label, 'info', 'soft');
  b.dataset['part'] = 'auto-handling-badge';
  b.title = `${label} \u2014 no action needed`;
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
  const why = card.whyBlocked;
  const distinctQuestion = Boolean(
    card.question && (!why || normalizeDecisionText(card.question) !== normalizeDecisionText(why)),
  );
  const rows: DecisionPacketRow[] = [];
  if (why) {
    rows.push({
      part: 'decision-why-blocked',
      label: 'Why blocked',
      slot: 'decision:why',
      text: why,
      exactDedup: true,
      ...(opts.embedded && !distinctQuestion ? { valueClass: 'imp-tasks-decision-question' } : {}),
    });
  }
  if (distinctQuestion) {
    rows.push({
      part: 'decision-question',
      label: 'Decision',
      slot: 'decision',
      text: card.question,
      exactDedup: true,
      ...(opts.embedded ? { valueClass: 'imp-tasks-decision-question' } : {}),
    });
  }
  if (card.recommendation) {
    rows.push({
      part: 'decision-recommendation',
      label: 'Recommendation',
      slot: 'decision:rec',
      text: card.recommendation,
      exactDedup: true,
    });
  }
  return renderDecisionPacket(doc, { rows }, {
    part: 'decision-packet',
    layout: 'stacked',
    ...(opts.embedded ? { embedded: true } : {}),
    ...(opts.plainText ? { plainText: true } : {}),
    renderValue: (slot, hostEl, text) => {
      if (opts.mountMd) opts.mountMd(slot, hostEl, text);
      else setTaskRichMarkdown(hostEl, text, mdOpts);
    },
  });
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
  if (diag.autoHandlingKind) box.dataset['autoHandling'] = diag.autoHandlingKind;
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

export const NUDGE_ACTION = 'nudge-unblock';

/** Updates a `Ping lead` button in place while keeping `<imp-button>`'s overlay intact. */
export function syncNudgeBtn(btn: ImpButton, untilMs: number | null, busy = false, nowMs = Date.now()): void {
  const nudged = untilMs !== null && untilMs > nowMs;
  const lbl = btn.querySelector<HTMLElement>('[data-part="nudge-label"]');
  const text = nudged ? 'Pinged lead' : 'Ping lead';
  if (lbl && lbl.textContent !== text) lbl.textContent = text;
  const title = nudged
    ? `Pinged lead \u2014 try again in ${formatTaskCompactDuration(untilMs - nowMs)}`
    : 'Ping lead to follow up on this task';
  if (btn.title !== title) btn.title = title;
  if (nudged) btn.dataset['nudged'] = 'true';
  else delete btn.dataset['nudged'];
  const dis = nudged || busy;
  if (Boolean(btn.disabled) !== dis) btn.disabled = dis;
}

export function createNudgeBtn(doc: Document, onClick: () => void, untilMs: number | null = null, busy = false): ImpButton {
  const btn = createBtnEl(doc, '', { variant: 'secondary', action: NUDGE_ACTION, onClick });
  btn.append(mkTaskEl(doc, 'span', '', 'Ping lead', 'nudge-label'));
  syncNudgeBtn(btn, untilMs, busy);
  return btn;
}

export function readNudgeRes(res: unknown): { readonly at: number | null; readonly cooldown: boolean } {
  const r = res && typeof res === 'object' ? res as Record<string, unknown> : null;
  const at = r?.['last_nudged_at_ms'];
  return { at: typeof at === 'number' && Number.isFinite(at) && at > 0 ? at : null, cooldown: r?.['cooldown'] === true };
}

export const nudgeTask = (
  client: Pick<ImpClient, 'fetch'>,
  taskId: string,
  storeId?: string,
  signal?: AbortSignal,
  directStore?: boolean | TasksDirectStoreConfig,
): Promise<unknown> =>
  postTaskJson(client, 'POST', `${TASKS_LIST_PATH}/${encodeURIComponent(taskId)}/nudge`, {}, storeId, signal, directStore);

type StallAct = 'retry' | 'unblock' | 'nudge' | 'inspect' | 'park' | 'defer';
const STALL_ORDER: Record<TaskStallDiagnosis['primaryAction'], readonly StallAct[]> = {
  none: ['inspect', 'nudge', 'unblock', 'retry', 'park', 'defer'],
  defer: ['defer', 'inspect', 'nudge', 'unblock', 'retry', 'park'],
  inspect: ['inspect', 'nudge', 'unblock', 'retry', 'defer', 'park'],
  unblock: ['unblock', 'nudge', 'retry', 'inspect', 'park', 'defer'],
  retry: ['retry', 'unblock', 'nudge', 'inspect', 'park', 'defer'],
};

/** Appends contextual 1-tap stalled/failed actions ordered around `diag.primaryAction`. */
export function appendTaskStallActions(
  doc: Document,
  row: HTMLElement,
  diag: TaskStallDiagnosis,
  opts: {
    readonly deferLabel: string;
    readonly deferDuration: string;
    readonly disabled: boolean;
    readonly nudgeUntil?: number | null;
    readonly onRetry: () => void;
    readonly onUnblock: () => void;
    readonly onNudge?: (() => void) | undefined;
    readonly onPark: () => void;
    readonly onDefer: () => void;
    readonly onInspect?: () => void;
  },
): void {
  const isAuto = Boolean(diag.autoHandlingKind);
  const specs: Record<Exclude<StallAct, 'nudge'>, readonly [string, string, (() => void) | undefined, boolean]> = {
    retry: ['Retry', diag.actorState === 'working' ? 'Requeue task as Todo (a worker is still running)' : 'Requeue task as Todo for another attempt', opts.onRetry, diag.canRetry],
    unblock: ['Resume', 'Return task to In progress', opts.onUnblock, diag.canUnblock],
    inspect: ['Details', 'Open full task context, errors, and thread', opts.onInspect, Boolean(opts.onInspect)],
    park: ['Park', isAuto ? 'Hold task as parked and pause automation' : 'Hold task as parked and remove from Needs You', opts.onPark, true],
    defer: [opts.deferLabel, isAuto ? `Snooze monitoring for ${opts.deferDuration}` : `Snooze from Needs You for ${opts.deferDuration}`, opts.onDefer, true],
  };
  for (const act of STALL_ORDER[diag.primaryAction]) {
    if (act === 'nudge') {
      if (opts.onNudge) row.append(createNudgeBtn(doc, opts.onNudge, opts.nudgeUntil ?? null, opts.disabled));
      continue;
    }
    const [label, title, onClick, show] = specs[act];
    if (!show || !onClick) continue;
    const variant = act === diag.primaryAction ? 'primary'
      : act === 'inspect' ? 'outline'
        : act === 'retry' || act === 'unblock' || (act === 'defer' && !opts.onInspect && !isAuto) ? 'secondary' : 'ghost';
    row.append(createBtnEl(doc, label, { variant, action: act, disabled: act !== 'inspect' && opts.disabled, title, onClick }));
  }
}

export async function postTaskJson(
  client: Pick<ImpClient, 'fetch'>,
  method: 'POST' | 'PATCH',
  path: string,
  payload: Record<string, unknown>,
  storeId?: string,
  signal?: AbortSignal,
  directStore?: boolean | TasksDirectStoreConfig,
): Promise<unknown> {
  return requestTaskJson(client, method, path, payload, storeId, signal, directStore);
}

export async function submitTaskDecisionOrUnblock(
  client: Pick<ImpClient, 'fetch'>,
  task: TaskRow,
  answer: string,
  storeId?: string,
  signal?: AbortSignal,
  outbox?: TasksOutboxState | null,
  sourceView?: string,
): Promise<TaskMutationResult> {
  const trimmed = answer.trim();
  if (!trimmed) throw new Error('Reply text cannot be empty');
  const sv = parseOptionalSourceView(sourceView);
  const base = { client, taskId: task.id, ...(outbox !== undefined ? { outbox } : {}), ...(storeId !== undefined ? { storeId } : {}), ...(signal ? { signal } : {}) };
  const d = task.decision;
  if (d) return submitTaskDecide({ ...base, input: { action: 'resolve', answer: trimmed, expected_version: task.version, ...(d.id ? { decision_id: d.id } : {}), ...(d.resume_status ? { resume_status: d.resume_status } : {}) } });
  const resume = task.status === 'blocked' || task.status === 'needs_decision';
  return submitTaskUpdate({ ...base, input: { expected_version: task.version, ...(resume ? { status: 'in_progress' } : {}), reply: trimmed, ...(sv ? { source_view: sv } : {}) } });
}

export async function deferTask(
  client: Pick<ImpClient, 'fetch'>,
  task: TaskRow,
  deferMs: number,
  storeId?: string,
  signal?: AbortSignal,
  outbox?: TasksOutboxState | null,
): Promise<TaskMutationResult> {
  const windowMs = Number.isFinite(deferMs) && deferMs >= 60_000 ? Math.floor(deferMs) : DEFAULT_TASK_DEFER_MS;
  return submitTaskUpdate({
    client,
    ...(outbox !== undefined ? { outbox } : {}),
    taskId: task.id,
    input: { expected_version: task.version, deferred_until_ms: Date.now() + windowMs },
    ...(storeId !== undefined ? { storeId } : {}),
    ...(signal ? { signal } : {}),
  });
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
): Promise<TaskMutationResult> {
  return submitTaskProposalResolve({
    client,
    ...(opts?.outbox !== undefined ? { outbox: opts.outbox } : {}),
    proposalId,
    input: {
      action,
      ...(title && title.trim() ? { title: title.trim() } : {}),
      ...(opts?.expectedVersion !== undefined ? { expected_version: opts.expectedVersion } : {}),
      ...(typeof opts?.deferredUntilMs === 'number' ? { deferred_until_ms: opts.deferredUntilMs } : {}),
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
const NO_ATT = { attention: null, attention_reason: null, auto_handling: null } as const;
const TASK_ACT = {
  defer: ['Deferring', 'Deferred', 'defer', 1, 0],
  retry: ['Retrying', 'Retry requested for', 'retry', 0, 0],
  unblock: ['Resuming', 'Resumed', 'resume', 0, 0],
  nudge: ['Pinging lead for', 'Pinged lead for', 'ping lead for', 0, 1],
  park: ['Parking', 'Parked', 'park', 1, 1],
  hold: ['Holding', 'Held externally', 'hold', 1, 1],
  clearHold: ['Clearing hold on', 'Cleared hold on', 'clear hold on', 1, 1],
  cancel: ['Cancelling', 'Cancelled', 'cancel', 1, 0],
  ask: ['Sending question for', 'Question sent for', 'send question for', 1, 1],
  snooze: ['Snoozing', 'Snoozed', 'snooze', 1, 1],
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
  title: ['Saving title for', 'Saved title for', 'save title for', 0, 0],
  addDep: ['Adding prerequisite', 'Added prerequisite', 'add prerequisite', 0, 0],
  unlink: ['Unlinking', 'Unlinked', 'unlink', 1, 0],
} as const;
export type TaskActKind = keyof typeof TASK_ACT;
const withStatus = (tags: readonly string[], s: TaskStatus, drop?: (g: string) => boolean): string[] =>
  [...tags.filter((g) => !g.startsWith('status:') && (!drop || !drop(g))), `status:${s}`];
const dropWaits = (r: TaskRow, rm: ReadonlySet<string>): Partial<TaskRow> =>
  r.waiting_on ? { waiting_on: r.waiting_on.filter((w) => !rm.has(canonicalWaitTarget(w))) } : {};
const patchStatus = (s: TaskStatus, at = Date.now()): TaskRowPatcher =>
  (r, v = r.version) => ({ ...r, status: s, version: v, updated_at: at, tags: withStatus(r.tags, s), ...(isTerminalStatus(s) ? { ...NO_ATT, block_category: null, external_hold: null } : {}) });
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
      patch = (r, v = r.version) => ({ ...r, status: s, version: v, updated_at: at, tags: withStatus(r.tags, s, (g) => g === 'circuit-open' || g === 'parked'), blocked_kind: null, blocked_reason: null, block_category: null, external_hold: null, parked_reason: null, parked_stage: null, circuit_open: false, ...(r.blocker && r.blocker.category !== 'dependency' ? { blocker: null } : {}), ...(clear ? NO_ATT : {}) });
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
    else if (kind === 'nudge') patch = (r, v = r.version) => ({ ...r, version: v, last_nudged_at_ms: o?.ms ?? at });
  }
  return { pending: `${p} ${id}\u2026`, done: `${d} ${id}`, errorTitle: `Could not ${e} ${id}`, ...(neu ? { tone: 'neutral' } : {}), requireOnline: Boolean(onl) || !hasOutbox, ...(patch ? { patch } : {}) };
}

function detailDrawerMode(win: Window | null): 'docked' | 'overlay' | 'sheet' {
  if (!win) return 'docked';
  if (win.innerWidth < 768) return 'sheet';
  if (win.innerWidth < 1120) return 'overlay';
  return 'docked';
}

/** Canonical shared WorkDrawer entry point (alias of {@link mountTasksDetail}). */
export const mountWorkDrawer = mountTasksDetail;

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
  const { client, outboxState, hasOb, hasDeltaFilter, minIntervalMs: detailMinIntervalMs, syncSig, getCache, getStoreId, getSourceView, isOffline, getViewer, getScope, updateTask, patchTaskApi, toasts: detailToasts, warnOffline, readMutErr, settleMutErr, watchQueuedOp, mkEl, act } = createTasksWidgetEnv(ctx, host, sig, doc);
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
    if (options?.onClose) {
      options.onClose();
      return;
    }
    const patch: Record<string, string> = { task: '' };
    if (ctx.params.peek()['store_id']) patch['store_id'] = '';
    navigateParams(patch);
  };

  // List-detail `<imp-drawer side="end" pin="docked">` keeps `.imp-tasks-detail` as the single
  // bounded scroller inside Workbench's split/drawer-trail/nav-stack pane (zero double scrim/scroll).
  const drawer = doc.createElement('imp-drawer') as ImpDrawer;
  drawer.className = 'imp-tasks-detail-drawer';
  drawer.setAttribute('side', 'end');
  drawer.setAttribute('pin', 'docked');
  drawer.setAttribute('dismissible', 'true');
  drawer.setAttribute('aria-label', 'Task detail drawer');
  drawer.dataset['part'] = 'work-drawer';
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
      stickyDetail.measure();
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
  const resolveDetailStore = (p: Readonly<Record<string, unknown>>, fallback?: string): string | undefined => {
    for (const k of ['store_id', 'store'] as const) {
      const v = typeof p[k] === 'string' ? p[k].trim() : '';
      if (v && v !== 'all') return v;
    }
    return fallback;
  };
  let currentEffStore = resolveDetailStore(ctx.params.peek(), getScope().storeId) ?? '';
  let baseDetail: TaskDetailPayload | null = null;
  let baseRaw: JsonValue | undefined;
  let baseEtag: string | null = null;
  let baseIsSeed = false;
  let basePatchedAtGen = 0;
  let detail: TaskDetailPayload | null = null;
  let pendingStatus: PendingStatus | null = null;
  let pendingParked = false;
  let sentCreateId = '';
  let offlineUncached = false;
  let notFound = false;
  let loading = false;
  let nudgeTimer: ReturnType<typeof setTimeout> | null = null;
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
    const ob = peekTasksOutbox(outboxState);
    if (currentTaskId && ob.some((e) => e.action?.kind === ACTION_TASK_CREATE
      && e.action.payload['id'] === currentTaskId
      && (e.status === 'inflight' || (e.status === 'queued' && (e.attempts > 0 || e.needsProbe))))) {
      sentCreateId = currentTaskId;
    }
    const sid = getStoreId() || 'default';
    if (currentTaskId && patched?.thread?.length) {
      pruneConfirmedTaskReplyOverlays(client, currentTaskId, sid, patched.thread);
    }
    const replyOverlays = currentTaskId ? listTaskReplyOverlays(client, currentTaskId, sid) : [];
    const projected = applyTaskDetailOutboxOverlay(currentTaskId, patched, ob, sid, {
      replyOverlays,
      ...(getViewer() ? { viewer: getViewer()! } : {}),
    });
    detail = projected.detail;
    pendingStatus = projected.pendingStatus;
    pendingParked = projected.pendingParked;
  };
  let mutating = false;
  const syncMutating = (): void => { mutating = currentTaskId.length > 0 && inFlightDetailTasks.has(currentTaskId); };
  let reqAc: AbortController | null = null;
  let reqPromise: Promise<void> | null = null;
  let reqKey: string | null = null;
  let reqSeq = -1;
  let reqDeltaGen = -1;
  let relevantDeltaGen = 0;
  let reqMutGen = -1;
  const reloadQ = createReloadQueue();
  const draftsByTask = new Map<string, { readonly thread: string; readonly decision: string }>();
  const initSyncSnap = syncSig?.peek() ?? null;
  const syncTracker = createTasksSyncTracker(initSyncSnap);
  let lastScopeKey = getScope(initSyncSnap?.storeId).key;
  const reloadT = createReloadTimer(doc, sig, 180, detailMinIntervalMs, detailMinIntervalMs > 0, () => Boolean(currentTaskId), () => { void load({ trailing: true }); });
  let lastShellKey = '';
  let lastThreadKey = '';
  let lastEmittedTargetKey = '';
  let renderedTaskId = '';
  let renderedEffStore = '';
  let renderedScopeKey = '';
  let renderedNbOverlapSig = '';
  let renderedStoreOverlayGen = 0;
  let renderedWithWorkMod = false;
  let parkedTaskId = '';
  let parkedEffStore = '';
  let parkedScopeKey = '';
  let parkedDirty = false;
  let parkedOverlayDirty = false;
  let parkedMutGen = -1;
  let parkedEpoch = -1;
  let parkedNbOverlapSig = '';
  let parkedStoreOverlayGen = 0;
  let parkedSyncedAtMs = 0;
  let storeOverlayGen = 0;
  const resetParked = (): void => {
    parkedTaskId = '';
    parkedEffStore = '';
    parkedScopeKey = '';
    parkedDirty = false;
    parkedOverlayDirty = false;
    parkedMutGen = -1;
    parkedEpoch = -1;
    parkedNbOverlapSig = '';
    parkedStoreOverlayGen = 0;
  };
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

  const emitTaskTarget = (taskId: string, threadId: string | null, label = ''): void => {
    if (options?.isStandaloneDrawer) return;
    const key = `${taskId}\0${threadId ?? ''}\0${label}`;
    if (key === lastEmittedTargetKey) return;
    lastEmittedTargetKey = key;
    root.dispatchEvent(
      new CustomEvent(WORKBENCH_TASK_TARGET_EVENT, {
        bubbles: true,
        detail: { taskId, threadId, ...(label ? { label } : {}), signal: sig },
      }),
    );
  };

  const refreshAgeEls = (): void => {
    for (const { el, ts } of [...ageEls, ...threadAgeEls]) {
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
    storeOverlayGen += 1;
    if (parkedTaskId) parkedOverlayDirty = true;
    if (detail && currentTaskId) render();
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
  const taskSid = (r?: { readonly storeId?: string }): string | undefined => r?.storeId?.trim() || detail?.task.storeId?.trim() || getStoreId();
  const statusSel = mkSel('status', 'Status', TASK_STATUS_OPTIONS, (c, v) => {
    const ns = v as TaskStatus;
    if (ns !== c.status) void runMutation(() => updateTask(c.id, { expected_version: c.version, status: ns }, c.storeId), updMeta(c.id, `Updating ${c.id} status\u2026`, `Updated ${c.id} to ${ns.replace(/_/g, ' ')}`, patchStatus(ns)));
  });
  const prioSel = mkSel('priority', 'P0', TASK_PRIORITY_OPTIONS, (c, v) => {
    const np = Number(v), at = Date.now();
    if (Number.isFinite(np) && np !== c.priority) void runMutation(() => updateTask(c.id, { expected_version: c.version, priority: np }, c.storeId), updMeta(c.id, `Updating ${c.id} priority\u2026`, `Set ${c.id} to P${np}`, (r) => ({ ...r, priority: np, updated_at: at })));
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
  const isMobileViewport = (): boolean => Boolean(doc.defaultView && doc.defaultView.innerWidth < MOBILE_TASK_BP_PX);
  const focusExploreBtn = createBtnEl(doc, 'Focus in Explore', {
    variant: 'outline',
    onClick: () => {
      const cur = detail?.task;
      if (cur) navigateParams({ tab: 'explore', focus: cur.id, ...(isMobileViewport() ? { task: '' } : {}) });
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
          void runMutation(() => deferTask(client, cur, ms, taskSid(cur), sig, outboxState), act('defer', cur.id, { ms }));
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
        if (c) void runMutation(() => updateTask(c.id, { ...patch, expected_version: c.version }, c.storeId), mkOpts?.(c));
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
    void runMutation(() => updateTask(cur.id, { add_depends_on: [depId], expected_version: cur.version }, cur.storeId), act('addDep', depId, {
      patch: (r) => ({ ...r, updated_at: Date.now(), depends_on: r.depends_on.includes(depId) ? r.depends_on : [...r.depends_on, depId] }),
    }));
  }, { signal: sig });
  addDepForm.append(addDepInput, addDepBtn);
  const footerEl = mkEl('footer', 'imp-tasks-detail-footer');
  const markDoneBtn = makeMutBtn('Mark Done', 'primary', { status: 'done' }, (c) => updMeta(c.id, `Marking ${c.id} done\u2026`, `Marked ${c.id} done`, patchStatus('done')));
  const reopenBtn = makeMutBtn('Reopen', 'secondary', { status: 'todo' }, (c) => act('reopen', c.id));
  const cancelBtn = makeMutBtn('Cancel', 'ghost', { status: 'cancelled' }, (c) => act('cancel', c.id, { patch: patchStatus('cancelled') }));
  cancelBtn.dataset['action'] = 'cancel-task';
  const holdBtn = createBtnEl(doc, 'Hold externally', {
    variant: 'ghost',
    action: 'hold-externally',
    onClick: () => {
      if (!currentTaskId) return;
      holdFormOpen = !holdFormOpen;
      render();
      if (holdFormOpen) shell.querySelector<HTMLInputElement>('[data-part="hold-target"]')?.focus({ preventScroll: true });
    },
  });
  const archiveBtn = makeMutBtn('Archive', 'ghost', { status: 'archived' }, (c) => act('archive', c.id));
  let snoozeMenu: DecisionMenuLike | null = null;
  const canonHost = mkEl('div', 'imp-decision-card-body', undefined, 'canonical-decision');
  canonHost.dataset['embedded'] = 'true';
  let holdFormOpen = false;
  let holdTargetDraft = '';
  let holdReasonDraft = '';
  let canonInbox: { readonly taskId: string; readonly key: string; readonly data: CanonicalDecisionData; readonly version?: number } | null = null;
  let canonFetchKey = '';
  let canonAc: AbortController | null = null;
  const loadCanonDecision = (t: TaskRow, effStore: string | undefined, force = false): void => {
    const hold = resolveWorkHoldState(t, detail?.readiness_block_category);
    const iid = t.decision?.inbox_id?.trim() ?? '';
    if ((hold !== 'awaiting_decision' && !iid) || isOffline() || detail?.canonical_decision) return;
    const key = `${effStore ?? ''}\0${t.id}\0${t.version}\0${iid}`;
    if (!force && canonFetchKey === key) return;
    canonFetchKey = key;
    canonAc?.abort();
    const myAc = (canonAc = new AbortController());
    const sc = detailScopeGen;
    void sharedWorkMod.load().then((wm) =>
      wm.fetchTaskCanonicalDecision(client, t.id, iid, effStore, AbortSignal.any([sig, myAc.signal])),
    ).then((hit) => {
      if (canonAc === myAc) canonAc = null;
      if (hit === undefined || myAc.signal.aborted || sig.aborted || detailScopeGen !== sc || currentTaskId !== t.id) return;
      canonInbox = hit ? { taskId: t.id, key, ...hit } : null;
      render();
    }).catch(() => { if (canonAc === myAc) canonAc = null; if (canonFetchKey === key) canonFetchKey = ''; });
  };
  let renderedHeadShape = '';

  // Persistent inline discussion section keeps message rows, draft input, and focus stable
  // across live SSE updates (and supports lazy 0:1 thread creation on first send).
  const stickyDetail: StickySectionsHandle = attachStickySections(shell, { signal: sig });
  const threadSec = mkEl('section', 'imp-tasks-detail-section imp-tasks-thread', undefined, 'thread');
  threadSec.dataset['impStickySection'] = '1';
  const threadHead = mkEl('div', 'imp-tasks-section-head imp-section-sticky-head');
  threadHead.dataset['impStickyHead'] = '1';
  const threadLbl = mkEl('h3', 'imp-tasks-section-label');
  const threadActs = mkEl('div', 'imp-tasks-chip-row');
  const threadScopeBtn = createBtnEl(doc, 'Show full thread', {
    variant: 'ghost',
    action: 'toggle-thread-scope',
    onClick: () => {
      if (!currentTaskId) return;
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
      if (sig.aborted || !cur || !val || inFlightDetailTasks.has(cur.id)) return;
      const sv = getSourceView();
      // Same-frame clear + mobile keyboard dismiss; restored via onRollback on failure.
      threadInput.value = '';
      const saved = draftsByTask.get(cur.id);
      if (saved) {
        if (saved.decision) draftsByTask.set(cur.id, { thread: '', decision: saved.decision });
        else draftsByTask.delete(cur.id);
      }
      if (shouldSuppressAutoFocus(doc.defaultView)) threadInput.blur();
      void runMutation(
        () => updateTask(cur.id, { reply: val, ...(sv ? { source_view: sv } : {}) }, cur.storeId),
        {
          ...act('thread', cur.id),
          onRollback: () => {
            if (!threadInput.value.trim()) threadInput.value = val;
          },
        },
      );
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

  const fillSeedSlot = (slot: HTMLElement, ready: boolean): void => fillSkeletonSlot(doc, slot, ready, ['']);
  const fillDetailLoadingSlot = (slot: HTMLElement, ready: boolean): void => fillSkeletonSlot(doc, slot, ready, ['head', 'meta', 'body']);
  const skel = createSkeletonGate(sig, () => loading, () => {
    const coldSlot = shell.querySelector<HTMLElement>('.imp-tasks-detail-loading');
    if (coldSlot && !detail) { shell.dataset['loadState'] = 'skeleton'; fillDetailLoadingSlot(coldSlot, true); return; }
    if (baseIsSeed && detail) {
      for (const slot of shell.querySelectorAll<HTMLElement>('.imp-tasks-detail-seed-slot')) {
        if (!slot.hidden) fillSeedSlot(slot, true);
      }
    }
  });
  const makeSeedSlot = (kind: 'body' | 'timeline'): HTMLElement => {
    const slot = mkEl('div', 'imp-tasks-detail-seed-slot', undefined, 'seed-slot');
    slot.dataset['seedKind'] = kind;
    slot.setAttribute('aria-hidden', 'true');
    fillSeedSlot(slot, skel.ready());
    return slot;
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
    if (threadId) {
      const thPf = getSharedTasksPrefetch(host?.prefetch);
      if (thPf) void thPf.consume(buildTaskLinkedThreadUrl(threadId, thPf.scope.storeId));
    }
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
      fillSeedSlot(threadSeedSlot, skel.ready());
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
    const seenKeys = new Set<string>();
    const nextAges: Array<{ readonly el: HTMLElement; readonly ts: number }> = [];
    const offNow = isTasksSyncOffline(syncSig?.peek());
    for (const msg of shown) {
      const opKey = msg.client_op_id ? `op:${msg.client_op_id}` : '';
      seenKeys.add(msg.id);
      if (opKey) seenKeys.add(opKey);
      const isScopedHit = shared && msg.node_id === t.id;
      const msgBadge = msg.pending_status
        ? outboxStatusBadge(msg.pending_status, { offline: offNow, attempts: msg.pending_parked ? 1 : 0 })
        : null;
      const rowKey = JSON.stringify([
        msg.author,
        msg.body,
        msg.node_id ?? '',
        msg.created_at,
        msg.waiting_on,
        msgBadge?.state ?? '',
        msgBadge?.label ?? '',
        isScopedHit,
        profileSig,
        viewer ?? '',
      ]);
      const prev = threadRowCache.get(msg.id) ?? (opKey ? threadRowCache.get(opKey) : undefined);
      if (prev && prev.key === rowKey) {
        if (prev.el.dataset['msgId'] !== msg.id) prev.el.dataset['msgId'] = msg.id;
        if (prev.ts > 0) {
          const nextAge = formatRelativeAge(prev.ts);
          if (prev.ageEl.textContent !== nextAge) prev.ageEl.textContent = nextAge;
          nextAges.push({ el: prev.ageEl, ts: prev.ts });
        }
        threadRowCache.set(msg.id, prev);
        if (opKey) threadRowCache.set(opKey, prev);
        desired.push(prev.el);
        continue;
      }
      const mRow = prev?.el ?? doc.createElement('div');
      mRow.className = 'imp-tasks-thread-msg';
      mRow.dataset['msgId'] = msg.id;
      if (msgBadge) mRow.dataset['commitState'] = msgBadge.state;
      else delete mRow.dataset['commitState'];
      if (isScopedHit) mRow.dataset['scoped'] = 'true';
      else delete mRow.dataset['scoped'];
      const mHead = mkEl('div', 'imp-tasks-thread-msg-head');
      const mMeta = mkEl('div', 'imp-tasks-chip-row');
      mMeta.append(createTaskPrincipalNode(doc, msg.author, mdOpts));
      if (msgBadge) mMeta.append(createCommitBadgeEl(doc, msgBadge));
      for (const w of msg.waiting_on) {
        mMeta.append(createTaskWaitingBadge(doc, w, mdOpts));
      }
      const age = mkEl('span', 'imp-tasks-age', formatRelativeAge(msg.created_at));
      if (msg.created_at > 0) nextAges.push({ el: age, ts: msg.created_at });
      mHead.append(mMeta, age);
      const mBody = mkEl('div', 'imp-tasks-thread-msg-body');
      const md = setTaskBlockMarkdown(mBody, msg.body, mdOpts, prev?.md);
      mRow.replaceChildren(mHead, mBody);
      const cached = { key: rowKey, el: mRow, ageEl: age, ts: msg.created_at, md };
      threadRowCache.set(msg.id, cached);
      if (opKey) threadRowCache.set(opKey, cached);
      desired.push(mRow);
    }
    for (const id of [...threadRowCache.keys()]) {
      if (!seenKeys.has(id)) threadRowCache.delete(id);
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

  const renderIfActive = (): void => {
    if (sig.aborted) return;
    if (currentTaskId) render();
    else if (parkedTaskId) parkedDirty = true;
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
    const diagOpts = { deferMs, includeDetail: true, overlayBody: detailOverlayBody };
    const detailStall = detail && detailAtt?.reason === 'stalled'
      ? resolveTaskStallDiagnosis(detail.task, detailAtt, diagOpts)
      : null;
    const detailAuto = detail && !detailAtt ? resolveTaskAutoHandling(detail.task) : null;
    const detailAutoDiag = detail && detailAuto
      ? resolveTaskAutoHandlingDiagnosis(detail.task, detailAuto, diagOpts)
      : null;
    const resolvedThreadId = detail
      ? (detail.discussion_thread_id ?? detail.thread_id ?? resolveTaskDiscussionThreadId(detail.task))
      : null;
    const resolvedThreadChannel = detail
      ? (detail.thread_channel?.trim() || detail.task.channel?.trim() || 'main')
      : 'main';
    emitTaskTarget(
      currentTaskId,
      resolvedThreadId,
      resolvedThreadId ? `${currentTaskId} \u00b7 #${resolvedThreadChannel} thread` : currentTaskId,
    );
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
    skel.sync(waitingCold || seedPending);
    const loadState = !currentTaskId
      ? 'empty'
      : resolveTasksLoadState({
        waitingUncached: waitingCold,
        skeletonReady: skel.ready(),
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
    const detailNudgeUntil = detail ? taskNudgeCooldownUntil(detail.task.last_nudged_at_ms) : null;
    if (nudgeTimer) { clearTimeout(nudgeTimer); nudgeTimer = null; }
    if (detailNudgeUntil !== null) {
      nudgeTimer = setTimeout(() => { nudgeTimer = null; renderIfActive(); }, Math.max(50, detailNudgeUntil - Date.now() + 25));
    }
    const wm = sharedWorkMod.get();
    const nbScope = detail && wm ? getScope(syncSig?.peek()?.storeId) : null;
    const nbPeers = nbScope ? lookupBoardPeerTasks(client, nbScope) : [];
    const nbDetailSid = detail ? detail.store_id.trim() : '';
    const nbStoreId = detail
      ? (detail.task.storeId?.trim() || (nbDetailSid && nbDetailSid.toLowerCase() !== 'default' ? nbDetailSid : currentEffStore) || nbDetailSid)
      : '';
    const nbTask = detail && nbStoreId && !detail.task.storeId?.trim()
      ? { ...detail.task, storeId: nbStoreId }
      : (detail?.task ?? null);
    const nbOverlapSig = nbTask && wm && nbScope
      ? wm.collectDetailFileScopeOverlaps(nbTask, nbPeers, nbScope.storeId).map((o) => `${o.path}:${o.taskIds.join(',')}`).join('|')
      : '';
    const obBadge = outboxStatusBadge(pendingStatus, { offline: isTasksSyncOffline(syncSig?.peek()), attempts: pendingParked ? 1 : 0 });
    const shellKey = JSON.stringify([
      currentTaskId,
      waitingCold,
      seedPending,
      offlineUncached && !detail,
      pendingStatus,
      obBadge?.state ?? '',
      errorMsg,
      mutating,
      editingTitle,
      holdFormOpen,
      Boolean(wm),
      nbOverlapSig,
      canonInbox?.taskId === currentTaskId ? canonInbox : null,
      replyMode,
      viewer ?? '',
      profileSig,
      principals,
      detailBlocker,
      detailStall,
      detailAutoDiag,
      deferLabel,
      detailNudgeUntil !== null,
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
        isTasksSyncOffline(syncSig?.peek()),
        detail.thread ?? [],
      ])
      : '';
    const sameTask = currentTaskId.length > 0
      && currentTaskId === renderedTaskId
      && currentEffStore === renderedEffStore
      && lastScopeKey === renderedScopeKey;
    if (shellKey === lastShellKey) {
      if (waitingCold) {
        const coldSlot = shell.querySelector<HTMLElement>('.imp-tasks-detail-loading');
        if (coldSlot) fillDetailLoadingSlot(coldSlot, skel.ready());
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
      if (sameTask && detail) renderedStoreOverlayGen = storeOverlayGen;
      refreshAgeEls();
      return;
    }
    if (sameTask && detail && !mutating) {
      if (deferOnOpenSelect(shell, sig, () => deferredRender, (v) => { deferredRender = v; }, renderIfActive)) return;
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
    const keepSpecOpen = sameTask && Boolean((shell.querySelector('[data-part="agent-spec"]') as HTMLDetailsElement | null)?.open);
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
    renderedEffStore = detail ? currentEffStore : '';
    renderedScopeKey = detail ? lastScopeKey : '';
    renderedNbOverlapSig = detail ? nbOverlapSig : '';
    renderedStoreOverlayGen = storeOverlayGen;
    renderedWithWorkMod = Boolean(detail && wm);
    ageEls = [];
    let nextDecInput: HTMLInputElement | null = null;
    const commit = (...nodes: Node[]): void => {
      mdCache = nextMdCache;
      if (detail && currentTaskId) saveTaskMdCache(currentTaskId, nextMdCache);
      shell.replaceChildren(...nodes);
      flushTaskMarkdown(shell);
      stickyDetail.measure();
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
      fillDetailLoadingSlot(slot, skel.ready());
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

    const hold = resolveWorkHoldState(t, detail.readiness_block_category);
    const stBadge = createBadgeEl(doc, statusLabel(t.status), t.status === 'blocked' && hold ? HOLD_META[hold][1] : statusTone(t.status));
    stBadge.dataset['status'] = t.status;
    const badgeNodes: Node[] = [stBadge];
    if (hold) {
      const hb = createBadgeEl(doc, HOLD_META[hold][0], HOLD_META[hold][1], 'outline');
      hb.dataset['holdState'] = hold;
      badgeNodes.push(hb);
    }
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
    } else if (detailAuto) {
      badgeNodes.push(createAutoHandlingBadge(doc, detailAuto.label));
    }
    if (isContainerTask(t)) {
      badgeNodes.push(createBadgeEl(doc, 'Container', 'info', 'outline'));
    }
    if (obBadge) {
      badgeNodes.push(createCommitBadgeEl(doc, obBadge));
    }
    badgesEl.replaceChildren(...badgeNodes);

    const headNodes: Node[] = [headTopEl];
    if (detail.ancestors.length > 0) {
      const crumbs = mkEl('nav', 'imp-tasks-breadcrumbs');
      crumbs.setAttribute('aria-label', 'Workstream');
      [...detail.ancestors].reverse().forEach((anc, idx) => {
        if (idx > 0) crumbs.append(makeTextNode(doc, ' / '));
        crumbs.append(
          createTaskMarkdownTitleEl(
            doc,
            anc.title || anc.id,
            'imp-tasks-crumb-btn',
            () => navigateParams({ tab: 'explore', focus: anc.id, ...(isMobileViewport() ? { task: '' } : {}) }),
            mdOpts,
          ),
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
        void runMutation(() => updateTask(t.id, { expected_version: t.version, title: nextTitle }, t.storeId), act('title', t.id, { patch: (r) => ({ ...r, title: nextTitle, updated_at: at }) }));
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
    if (att && !detailStall && hold !== 'held_external') controlNodes.push(getDeferBtn(deferLabel, deferDur, mutating));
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
    const canNudge = detail.nudge_enabled !== false && !isTerminalStatus(t.status);
    const runNudge = (): void => {
      if (!canNudge || taskNudgeCooldownUntil(detail?.task.last_nudged_at_ms) !== null) return;
      let at = Date.now();
      void runMutation(async () => {
        const res = await nudgeTask(client, t.id, taskSid(t), sig);
        at = readNudgeRes(res).at ?? at;
        return res;
      }, act('nudge', t.id, { patch: (r, v = r.version) => ({ ...r, version: v, last_nudged_at_ms: at }) }));
    };

    const runMutOk = async (fn: () => Promise<unknown>, o: DetailMutationOpts): Promise<boolean> => {
      let ok = false;
      await runMutation(async () => { const r = await fn(); ok = true; return r; }, o);
      return ok;
    };
    const runRetry = (): void => {
      const clear = canClearTaskStall(t, att?.stall_kind);
      void runMutation(() => updateTask(t.id, buildTaskRetryUpdate(t.version), t.storeId), act('retry', t.id, { clear }));
    };

    const shownHold: string[] = [];
    const isShown = (s: string | null | undefined): boolean => Boolean(s && shownHold.some((h) => sameHoldText(s, h)));
    if (!wm) void sharedWorkMod.prefetch().then((m) => { if (m) renderIfActive(); });
    const liveCanon = detail.canonical_decision ?? (canonInbox?.taskId === t.id ? canonInbox.data : null);
    const liveCanonVer = detail.canonical_decision ? undefined : (canonInbox?.taskId === t.id ? canonInbox.version : undefined);
    const sid = taskSid(t);
    const sendReply = (reply: string, k: 'ask' | 'decide'): Promise<boolean> => {
      const sv = getSourceView();
      return runMutOk(
        () => patchTask({ reply, ...(sv ? { source_view: sv } : {}) }),
        k === 'ask' ? act('ask', t.id) : act('decide', t.id, { patch: (r, v = r.version) => ({ ...r, version: v, ...NO_ATT }) }),
      );
    };
    const topRes = wm?.renderWorkDrawerTop({
      doc, drawer, body, sig, task: t, hold, blocker: detailBlocker, attAsk: att?.ask,
      hasStall: Boolean(detailStall), unresolvedCount, seedPending, mutating, canNudge,
      nudgeUntil: detailNudgeUntil, keepSpecOpen, keepBlockerOpen,
      holdFormOpen, holdTargetDraft, holdReasonDraft,
      liveCanon, liveCanonVer, canonHost, snoozeMenu, mdOpts, shownHold,
      isOffline, warnOffline, mountMd: mountCachedMd, makeBodySeed: () => makeSeedSlot('body'),
      setHoldDraft: (tg, rs) => { holdTargetDraft = tg; holdReasonDraft = rs; },
      onSaveHold: (eh) => {
        holdFormOpen = false;
        const at = Date.now();
        void runMutation(() => patchTask({ external_hold: eh }), {
          ...act('hold', t.id, { patch: (r, v = r.version) => ({ ...r, version: v, updated_at: at, external_hold: eh, block_category: 'held_external', deferred_until_ms: null, ...NO_ATT }) }),
          onRollback: () => { holdFormOpen = true; holdTargetDraft = eh.target; holdReasonDraft = eh.reason; },
        }).then(() => { if (!holdFormOpen) { holdTargetDraft = ''; holdReasonDraft = ''; } });
      },
      onCancelHold: () => { holdFormOpen = false; render(); },
      onClearHold: () => {
        const at = Date.now();
        void runMutation(
          () => patchTask({ external_hold: null, clear_external_hold: true }),
          act('clearHold', t.id, { patch: (r, v = r.version) => ({ ...r, version: v, updated_at: at, external_hold: null, block_category: null }) }),
        );
      },
      onRetry: runRetry,
      onNudge: runNudge,
      onSnooze: (untilMs, liveId) => {
        const at = Date.now();
        const fn = liveId
          ? () => postTaskJson(client, 'POST', '/api/brief/actions', { action: 'snooze', item_id: `decision:inbox:${liveId}`, until_ms: untilMs }, sid, sig)
          : () => patchTask({ deferred_until_ms: untilMs });
        void runMutation(fn, act('snooze', t.id, { patch: (r, v = r.version) => ({ ...r, version: v, updated_at: at, deferred_until_ms: untilMs, ...NO_ATT }) }));
      },
      onCanonAction: async (sp) => {
        const isAsk = sp.resolves === false;
        const ok = await runMutOk(
          () => postTaskJson(client, 'POST', sp.path, { ...sp.body }, sid, sig),
          isAsk ? act('ask', t.id) : { ...act('decide', t.id, { waits: viewerWaits, patch: (r, v = r.version) => ({ ...r, version: v, ...NO_ATT }) }), requireOnline: true },
        );
        if (ok && !sig.aborted && currentTaskId === t.id) loadCanonDecision(detail?.task ?? t, sid, true);
        return ok;
      },
      onFallbackChoose: (ans) => runMutOk(() => submitTaskDecisionOrUnblock(client, t, ans, sid, sig, outboxState, getSourceView()), act('decide', t.id, { waits: viewerWaits })),
      onFallbackAsk: (q) => sendReply(q, 'ask'),
      onFallbackOther: (txt) => t.decision
        ? runMutOk(() => submitTaskDecisionOrUnblock(client, t, txt, sid, sig, outboxState, getSourceView()), act('decide', t.id, { waits: viewerWaits }))
        : sendReply(txt, 'decide'),
    });
    if (topRes) snoozeMenu = topRes.snoozeMenu;
    const hasWorkCopy = topRes?.hasWorkCopy ?? Boolean(t.human_summary || t.agent_spec);
    const specHasMeta = topRes?.specHasMeta ?? (hasWorkCopy && Boolean(t.agent_spec || t.tags.length || t.file_scopes?.length));
    const renderedCanon = topRes?.renderedCanon ?? false;

    // Needs You / decision / waiting action banner, or calm auto-handling banner
    const waitingOnViewer = isWaitingOnYouTask(t, viewer);
    const showDec = Boolean(renderedCanon || t.decision || waitingOnViewer || att);
    const autoBanner = !showDec && detailAuto && detailAutoDiag ? detailAuto : null;
    if (!renderedCanon && (showDec || autoBanner)) {
      const bannerStall = autoBanner ? detailAutoDiag : (!t.decision ? detailStall : null);
      const decCard = autoBanner
        ? mkEl('section', 'imp-tasks-detail-auto', undefined, 'auto-handling-banner')
        : mkEl('section', 'imp-tasks-detail-decision');
      if (autoBanner) decCard.dataset['autoHandling'] = autoBanner.kind;
      else if (att) decCard.dataset['attentionReason'] = att.reason;
      if (bannerStall) decCard.dataset['tone'] = bannerStall.tone;
      const decHead = mkEl('div', 'imp-tasks-section-head');
      decHead.append(mkEl('div', 'imp-tasks-section-label', autoBanner
        ? `${autoBanner.label} \u2014 no action needed`
        : t.decision
          ? 'Decision needed'
          : att
            ? ATTENTION_BUCKET_META[att.reason].label
            : 'Waiting on you'));
      if (bannerStall && !autoBanner) {
        decHead.append(mkEl('span', 'imp-tasks-stage-note', '\u00b7 Action needed'));
      }
      const blast = Math.max((autoBanner ?? att)?.unblocks_count ?? 0, detail.readiness_unblocks_count);
      if (blast > 0) {
        decHead.append(createBadgeEl(doc, `unblocks ${blast} task${blast === 1 ? '' : 's'}`, autoBanner ? 'info' : 'warn', 'outline'));
      }
      decCard.append(decHead);

      const freshAsk = [att?.ask, t.blocked_reason, t.parked_reason, detailBlocker?.summary, t.summary].find((s) => s && !isShown(s)) || '';
      const freshWhy = [t.blocked_reason, t.parked_reason, detailBlocker?.summary].find((s) => s && !isShown(s)) || undefined;
      const decPacket = autoBanner ? null : resolveTaskDecisionCard({
        question: t.decision?.question,
        why_blocked: t.decision?.why_blocked && !isShown(t.decision.why_blocked) ? t.decision.why_blocked : undefined,
        options: t.decision?.options,
        recommendation: t.decision?.recommendation,
        decider: t.decision?.decider,
        fallbackAsk: freshAsk || (shownHold.length ? '' : 'Reply to unblock this task.'),
        fallbackWhyBlocked: freshWhy,
      });
      if (bannerStall) {
        const stallRow = mkEl('div', 'imp-tasks-options-row');
        const clear = canClearTaskStall(t, (autoBanner ?? att)?.stall_kind);
        appendTaskStallActions(doc, stallRow, bannerStall, {
          deferLabel, deferDuration: deferDur, disabled: mutating, nudgeUntil: detailNudgeUntil,
          onRetry: () => void runMutation(() => updateTask(t.id, buildTaskRetryUpdate(t.version), t.storeId), act('retry', t.id, { clear })),
          onUnblock: () => void runMutation(() => updateTask(t.id, buildTaskUnblockUpdate(t.version), t.storeId), act('unblock', t.id, { clear })),
          onNudge: canNudge ? runNudge : undefined,
          onPark: () => void runMutation(() => patchTask({ status: 'blocked', blocked_kind: 'parked', add_tags: ['parked'] }), act('park', t.id)),
          onDefer: () => void runMutation(() => deferTask(client, t, deferMs, taskSid(t), sig, outboxState), act('defer', t.id, { ms: deferMs })),
        });
        decCard.append(
          renderTaskStallBox(doc, bannerStall, mdOpts, {
            embedded: true,
            showDetail: !detailBlocker?.detail,
            keepDetailOpen: keepStallOpen,
          }),
          stallRow,
        );
      } else if (decPacket?.structured) {
        if (decPacket.question) shownHold.push(decPacket.question);
        if (decPacket.whyBlocked) shownHold.push(decPacket.whyBlocked);
        decCard.append(
          renderTaskDecisionPacket(doc, decPacket, mdOpts, {
            embedded: true,
            mountMd: mountCachedMd,
          }),
        );
      } else if (decPacket && decPacket.question && !isShown(decPacket.question)) {
        shownHold.push(decPacket.question);
        const decQ = mkEl('div', 'imp-tasks-decision-question');
        mountCachedMd('decision', decQ, decPacket.question);
        decCard.append(decQ);
      }
      if (decPacket && (t.decision?.requested_by || decPacket.decider)) {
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

      if (decPacket && t.decision && decPacket.options.length > 0) {
        const optsRow = mkEl('div', 'imp-tasks-options-row', undefined, 'decision-options');
        for (const [optIdx, optText] of decPacket.options.entries()) {
          const isRec = optIdx === decPacket.recommendedIndex;
          const optBtn = createBtnEl(doc, optText, {
            variant: decisionOptionVariant(decPacket, optIdx),
            className: 'imp-tasks-md-btn',
            markdown: true,
            disabled: mutating,
            ...(isRec ? { title: 'Recommended option' } : {}),
            onClick: () => { const sv = getSourceView(); void runMutation(() => submitTaskDecisionOrUnblock(client, t, optText, taskSid(t), sig, outboxState, sv), act('decide', t.id, { waits: viewerWaits })); },
          });
          if (isRec) optBtn.dataset['recommended'] = 'true';
          optsRow.append(optBtn);
        }
        decCard.append(optsRow);
      }

      if (!autoBanner && (!detailStall || t.decision || waitingOnViewer)) {
        const isChanges = replyMode === 'changes' && att?.reason === 'review';
        const replyForm = mkEl('form', 'imp-tasks-reply-form');
        const replyInput = mkEl('input', 'imp-tasks-input', undefined, 'decision-reply');
        replyInput.type = 'text';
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
          const sv = getSourceView();
          void runMutation(async () => {
            const res = await (isChanges ? patchTask({ verdict: 'changes', reply: val, ...(sv ? { source_view: sv } : {}) }) : submitTaskDecisionOrUnblock(client, t, val, taskSid(t), sig, outboxState, sv));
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
    const chSec = wm?.renderWorkChangeCard(doc, t, detail.review_history ?? [], Boolean(detailAuto), mdOpts, navigateRoute);
    if (chSec) body.append(chSec);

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
    if (t.blocked_reason && !isShown(t.blocked_reason)) {
      addMeta('Blocked', (vv) => { vv.classList.add('is-prose'); setTaskInlineMarkdown(vv, t.blocked_reason!, mdOpts); });
      shownHold.push(t.blocked_reason);
    }
    const parkedIsRawError = Boolean(
      t.parked_reason && (detailBlocker?.detail || detailStall?.detail) && (
        t.parked_reason === t.last_promote_error
        || t.parked_reason === t.last_canary_error
        || t.parked_reason === t.last_submit_error
        || t.parked_reason === t.last_dispatch_error
      ),
    );
    if (t.parked_reason && t.parked_reason !== t.blocked_reason && !parkedIsRawError && !isShown(t.parked_reason)) {
      addMeta('Parked', (vv) => { vv.classList.add('is-prose'); setTaskInlineMarkdown(vv, t.parked_reason!, mdOpts); });
      shownHold.push(t.parked_reason);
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
    if (t.tags.length > 0 && !specHasMeta) addMeta('Tags', t.tags.join(', '));
    const readyText = detail.readiness_ready
      ? 'Ready'
      : (detail.readiness_reason && !isShown(detail.readiness_reason))
        ? detail.readiness_reason
        : hold === 'held_external'
          ? (t.external_hold ? `Held externally (${t.external_hold.target})` : HOLD_META.held_external[0])
          : hold
            ? HOLD_META[hold][0]
            : (unresolvedCount > 0 ? formatBlockedByTasks(unresolvedCount) : 'Waiting on prerequisites');
    addMeta('Readiness', readyText);
    if (detail.readiness_unblocks_count > 0) {
      addMeta('Unblocks', `${detail.readiness_unblocks_count} task${detail.readiness_unblocks_count === 1 ? '' : 's'}`);
    }
    body.append(metaGrid);

    if (!hasWorkCopy && (t.summary || t.description || seedPending)) {
      const descSec = mkEl('section', 'imp-tasks-detail-section');
      descSec.dataset['impStickySection'] = '1';
      if (t.summary || t.description) {
        const h = mkEl('h3', 'imp-tasks-section-label imp-section-sticky-head', 'Summary');
        h.dataset['impStickyHead'] = '1';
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

    const mkSec = (heading: string, group?: string): HTMLElement => {
      const s = mkEl('section', 'imp-tasks-detail-section');
      s.dataset['impStickySection'] = '1';
      if (group) s.dataset['edgeGroup'] = group;
      const h = mkEl('h3', 'imp-tasks-section-label imp-section-sticky-head', heading);
      h.dataset['impStickyHead'] = '1';
      s.append(h);
      return s;
    };
    const mkTaskLink = (title: string, id: string) =>
      createTaskMarkdownTitleEl(doc, title, 'imp-tasks-link-btn', () => navigateParams({ task: id }), mdOpts);

    // Waiting-on badges
    const allWaiting = [...(t.waiting_on ?? []), ...(t.descendant_waiting ?? [])];
    if (allWaiting.length > 0) {
      const wSec = mkSec('Waiting on'), list = mkEl('div', 'imp-tasks-chip-row');
      for (const w of allWaiting) list.append(createTaskWaitingBadge(doc, w, mdOpts));
      wSec.append(list);
      body.append(wSec);
    }

    // Steps & acceptance
    for (const [key, label, items] of [['acceptance', 'Acceptance criteria', t.acceptance], ['steps', 'Steps', t.steps]] as const) {
      if (!items?.length) continue;
      const sec = mkSec(label), list = mkEl('div', 'imp-tasks-list-md');
      mountCachedMd(key, list, formatTaskMarkdownList(items));
      sec.append(list);
      body.append(sec);
    }

    // Typed edges: Parent & Subtasks (subtask_of / child_of)
    if (detail.ancestors.length > 0 || detail.children.length > 0) {
      const childDone = detail.children.filter((c) => c.status === 'done').length;
      const childTotal = detail.children.filter((c) => c.status !== 'archived' && c.status !== 'cancelled').length;
      const hierSec = mkSec(detail.children.length > 0 ? `Hierarchy · ${childDone}/${childTotal} done` : 'Hierarchy', 'hierarchy');

      if (detail.ancestors.length > 0) {
        const parent = detail.ancestors[0]!;
        const pRow = mkEl('div', 'imp-tasks-link-row');
        const detachBtn = t.tags.some((tag) => tag.toLowerCase() === 'auto_grouped') ? ungroupBtn : unparentBtn;
        detachBtn.disabled = mutating;
        pRow.append(mkTaskLink(`Parent: ${normalizeTaskInlineMarkdown(parent.title)}`, parent.id), detachBtn);
        hierSec.append(pRow);
      }

      if (detail.children.length > 0) {
        const cList = mkEl('div', 'imp-tasks-sublist');
        for (const c of detail.children) {
          const cRow = mkEl('div', 'imp-tasks-link-row');
          cRow.append(mkTaskLink(c.title, c.id), createBadgeEl(doc, `${statusGlyph(c.status)} ${statusLabel(c.status)}`, statusTone(c.status)));
          const cb = c.status === 'blocked' ? resolveTaskBlocker(c, { viewerHandle: viewer }) : null;
          if (cb) {
            const note = mkEl('span', 'imp-tasks-frontier-active');
            note.title = cb.summary;
            setTaskInlineMarkdown(note, cb.summary, mdOpts);
            cRow.append(note);
          }
          cList.append(cRow);
          const rb = createTaskResolutionBadge(doc, c, { onOpenTask: (taskId) => navigateParams({ task: taskId }), signal: sig });
          if (rb) cRow.append(rb);
        }
        hierSec.append(cList);
      }
      body.append(hierSec);
    }

    // Compact Neighborhood strip (omitted when a task has 0 deps/unblocks/overlaps/superseded/root-hold)
    const edges = detail.edges ?? t.edges ?? null;
    const toEdge = (id: string): TaskPrereqEntry => ({ id, exists: true, title: id, status: null });
    const unblockEntries = detail.unblocks?.length ? detail.unblocks : (edges?.unblocks ?? []).map(toEdge);
    const nbSec = wm?.renderWorkNeighborhood(
      doc, nbTask ?? t, unblockEntries.length, nbPeers, isShown, mkSec, mkTaskLink,
      () => navigateParams({ tab: 'explore', focus: t.id, ...(isMobileViewport() ? { task: '' } : {}) }),
      nbScope?.storeId,
    );
    if (nbSec) body.append(nbSec);

    // Typed edges: Depends on (normalized depends_on / blocks)
    const depSec = mkSec(unresolvedCount > 0 ? `Depends on · ${formatBlockedByTasks(unresolvedCount)}` : 'Depends on', 'depends_on');
    for (const p of t.prerequisites) {
      const row = mkEl('div', 'imp-tasks-link-row');
      const pSup = normalizeTaskRefId(p.superseded_by);
      if (pSup) {
        row.append(mkTaskLink(p.title || p.id, pSup), createBadgeEl(doc, `superseded by ${pSup}`, 'neutral', 'outline'));
      } else if (p.exists && !p.deleted) {
        const badgeLbl = p.state === 'submitted' && p.resolved
          ? 'Submitted (code-unlocked)'
          : (p.status ? statusLabel(p.status) : 'Unknown');
        row.append(mkTaskLink(p.title || p.id, p.id), createBadgeEl(doc, badgeLbl, p.status ? statusTone(p.status) : 'neutral'));
      } else {
        row.append(mkEl('span', 'imp-tasks-stub', p.stub || (p.deleted ? `Deleted (${p.id})` : `Unavailable (${p.id})`)));
      }
      row.append(createBtnEl(doc, 'Unlink', {
        variant: 'ghost', disabled: mutating,
        onClick: () => void runMutation(() => updateTask(t.id, { remove_depends_on: [p.id], expected_version: t.version }, t.storeId), act('unlink', p.id, {
          patch: (r) => ({ ...r, updated_at: Date.now(), depends_on: r.depends_on.filter((id) => id !== p.id), prerequisites: r.prerequisites.filter((pr) => pr.id !== p.id) }),
        })),
      }));
      depSec.append(row);
    }

    addDepInput.value = '';
    addDepInput.disabled = mutating;
    addDepBtn.disabled = mutating;
    depSec.append(addDepForm);
    body.append(depSec);

    const appendEdgeList = (group: string, label: string, entries: readonly TaskPrereqEntry[]): void => {
      if (entries.length === 0) return;
      const sec = mkSec(group === 'unblocks' ? formatUnblocksTasks(entries.length) : `${label} (${entries.length})`, group);
      for (const e of entries) {
        const row = mkEl('div', 'imp-tasks-link-row');
        const eSup = normalizeTaskRefId(e.superseded_by);
        if (eSup) {
          row.append(mkTaskLink(e.title || e.id, eSup), createBadgeEl(doc, `superseded by ${eSup}`, 'neutral', 'outline'));
        } else if (e.exists && !e.deleted) {
          row.append(mkTaskLink(e.title || e.id, e.id), createBadgeEl(doc, e.status ? `${statusGlyph(e.status)} ${statusLabel(e.status)}` : e.id, e.status ? statusTone(e.status) : 'neutral'));
        } else {
          row.append(mkEl('span', 'imp-tasks-stub', e.stub || (e.deleted ? `Deleted (${e.id})` : `Unavailable (${e.id})`)));
        }
        sec.append(row);
      }
      body.append(sec);
    };
    appendEdgeList('unblocks', 'Unblocks', unblockEntries);
    appendEdgeList('relates_to', 'Relates to', detail.related?.length ? detail.related : detail.relates_to.map(toEdge));

    if (edges && (edges.assigned_to.length > 0 || edges.review_by.length > 0)) {
      const actSec = mkSec('Actor edges', 'actors'), row = mkEl('div', 'imp-tasks-chip-row');
      for (const a of [...edges.assigned_to, ...edges.review_by]) row.append(createTaskPrincipalBadge(doc, a, mdOpts));
      actSec.append(row);
      body.append(actSec);
    }

    const oSec = wm?.renderWorkOrigins(doc, t, mdOpts, mkSec, mountCachedMd, navigateRoute);
    if (oSec) body.append(oSec);

    // Inline shared thread
    const threadMsgs = detail.thread ?? [];
    syncThreadSection(detail, profileSig, viewer, threadKey, threadMsgs, seedPending);
    body.append(threadSec);

    const histDetails = wm?.renderWorkActivityTrail(
      doc, detail, resolvedThreadId, keepHistOpen, sig, stickyDetail, ageEls, mdOpts, mountCachedMd, navigateRoute,
    );
    if (histDetails) body.append(histDetails);
    else if (seedPending) body.append(makeSeedSlot('timeline'));

    // Footer actions
    const footerNodes: Node[] = [];
    if (!isTerminalStatus(t.status)) {
      markDoneBtn.disabled = mutating;
      footerNodes.push(markDoneBtn);
      if (hold !== 'held_external') {
        holdBtn.disabled = mutating;
        footerNodes.push(holdBtn);
      }
      cancelBtn.disabled = mutating;
      footerNodes.push(cancelBtn);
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
      stickyDetail.measure();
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
    reloadQ.clear();
    const prev = reqAc;
    if (prev) { reqAc = null; reqPromise = null; reqKey = null; prev.abort(); }
  };

  const clearDetailState = (opts: { readonly clearDrafts?: boolean; readonly restoreTaskId?: string } = {}): void => {
    baseDetail = null; baseRaw = undefined; baseEtag = null; baseIsSeed = false; basePatchedAtGen = 0; parkedSyncedAtMs = 0;
    detail = null; pendingStatus = null; pendingParked = false; sentCreateId = ''; offlineUncached = false; notFound = false; loading = false; errorMsg = null;
    holdFormOpen = false; holdTargetDraft = ''; holdReasonDraft = '';
    canonAc?.abort(); canonAc = null; canonInbox = null; canonFetchKey = '';
    if (snoozeMenu?.open) snoozeMenu.hide();
    skel.clear();
    if (nudgeTimer) { clearTimeout(nudgeTimer); nudgeTimer = null; }
    if (opts.clearDrafts) {
      detailScopeGen += 1; detailMutGen += 1;
      pendingDetailPatches.clear(); inFlightDetailTasks.clear(); detailToasts.clear();
      draftsByTask.clear(); clearMdCaches();
      idEl.textContent = ''; badgesEl.replaceChildren(); canonHost.replaceChildren(); addDepInput.value = ''; renderedHeadShape = '';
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

  const computeNbOverlapSig = (d: TaskDetailPayload | null, effSid: string): string => {
    const wm = sharedWorkMod.get();
    const nbScope = d && wm ? getScope(syncSig?.peek()?.storeId) : null;
    if (!d || !wm || !nbScope) return '';
    const nbPeers = lookupBoardPeerTasks(client, nbScope);
    const nbDetailSid = d.store_id.trim();
    const nbStoreId = d.task.storeId?.trim() || (nbDetailSid && nbDetailSid.toLowerCase() !== 'default' ? nbDetailSid : effSid) || nbDetailSid;
    const nbTask = nbStoreId && !d.task.storeId?.trim() ? { ...d.task, storeId: nbStoreId } : d.task;
    return wm.collectDetailFileScopeOverlaps(nbTask, nbPeers, nbScope.storeId).map((o) => `${o.path}:${o.taskIds.join(',')}`).join('|');
  };

  let warmReopenSkip = false;
  const syncTaskFromParams = (p: Readonly<Record<string, unknown>>): boolean => {
    const nextId = typeof p['task'] === 'string' ? p['task'].trim() : '';
    const nextScope = getScope();
    const nextEffStore = resolveDetailStore(p, nextScope.storeId) ?? '';
    const scopeChanged = nextScope.key !== lastScopeKey;
    if (scopeChanged) {
      lastScopeKey = nextScope.key;
      syncTasksCacheScope(client, nextScope);
      reloadT.cancel();
      cancelActiveRequest();
      currentTaskId = nextId;
      currentEffStore = nextEffStore;
      editingTitle = false;
      showFullThread = false;
      replyMode = 'reply';
      renderedTaskId = ''; renderedEffStore = ''; renderedScopeKey = ''; lastShellKey = '';
      resetParked();
      warmReopenSkip = false;
      if (shell.scrollTop !== 0) shell.scrollTop = 0;
      clearDetailState({ clearDrafts: true });
      syncTracker.reset(syncSig?.peek() ?? null);
      return true;
    }
    if (nextId !== currentTaskId || nextEffStore !== currentEffStore) {
      if (!nextId && currentTaskId) {
        // Keep-alive park: preserve rendered DOM & detail state while pane is hidden so
        // reopening the same unchanged (scopeKey, effStore, taskId) skips full DOM rebuild.
        saveTaskDraft(currentTaskId);
        const hadPendingReload = loading || reloadQ.isPending() || reloadT.takeDirty();
        const canPark = Boolean(
          detail
          && !baseIsSeed
          && renderedTaskId === currentTaskId
          && renderedEffStore === currentEffStore
          && renderedScopeKey === lastScopeKey
          && !errorMsg
          && !offlineUncached
          && !notFound
          && !editingTitle
          && !holdFormOpen
          && !mutating
          && !showFullThread
          && replyMode === 'reply'
          && !deferredRender
          && !touchDeferredRender
          && renderedWithWorkMod
          && sharedWorkMod.get()
          && taskNudgeCooldownUntil(detail.task.last_nudged_at_ms) === null,
        );
        reloadT.cancel();
        cancelActiveRequest();
        if (canonAc) { canonAc.abort(); canonAc = null; canonFetchKey = ''; }
        if (nudgeTimer) { clearTimeout(nudgeTimer); nudgeTimer = null; }
        if (snoozeMenu?.open) snoozeMenu.hide();
        if (statusSel.open) statusSel.open = false;
        if (prioSel.open) prioSel.open = false;
        currentTaskId = '';
        currentEffStore = nextEffStore;
        editingTitle = false;
        showFullThread = false;
        replyMode = 'reply';
        warmReopenSkip = false;
        emitTaskTarget('', null);
        if (canPark) {
          loading = false;
          parkedTaskId = renderedTaskId;
          parkedEffStore = renderedEffStore;
          parkedScopeKey = renderedScopeKey;
          parkedDirty = false;
          parkedOverlayDirty = false;
          if (hadPendingReload) parkedSyncedAtMs = 0;
          parkedMutGen = getTasksMutationGen(client);
          parkedEpoch = getTasksCacheEpoch(client);
          parkedNbOverlapSig = renderedNbOverlapSig;
          parkedStoreOverlayGen = renderedStoreOverlayGen;
          return false;
        }
        resetParked();
        if (shell.scrollTop !== 0) shell.scrollTop = 0;
        clearDetailState();
        return true;
      }
      if (
        nextId
        && !currentTaskId
        && parkedTaskId === nextId
        && parkedEffStore === nextEffStore
        && parkedScopeKey === nextScope.key
        && detail
        && !baseIsSeed
        && renderedTaskId === nextId
        && renderedEffStore === nextEffStore
        && renderedScopeKey === nextScope.key
      ) {
        const initSync = syncSig?.peek();
        const cache = getCache();
        const curEpoch = getTasksCacheEpoch(client);
        const curMutGen = getTasksMutationGen(client);
        const samePrimary = (nextEffStore || 'default') === (nextScope.storeId ?? 'default');
        const offlineNow = initSync?.phase === 'offline';
        const l1Hit = samePrimary && !parkedDirty && curEpoch === parkedEpoch
          ? resolveInitialTaskDetail(client, nextScope, nextId, cache, nextScope.storeId, {
            ...(initSync ? { curSeq: relevantDeltaGen } : {}),
            consumePrefetch: false,
          })
          : null;
        const l1Newer = Boolean(
          l1Hit
          && baseDetail
          && (
            l1Hit.detail.task.version > baseDetail.task.version
            || (l1Hit.detail.task.version === baseDetail.task.version && l1Hit.patchedAtGen > basePatchedAtGen)
            || (!l1Hit.isSeed && l1Hit.etag && baseEtag && l1Hit.etag !== baseEtag)
          ),
        );
        const nbChanged = computeNbOverlapSig(detail, nextEffStore) !== parkedNbOverlapSig;
        const wasOverlayDirty = parkedOverlayDirty;
        const wasDirty = parkedDirty;
        const prevParkedEpoch = parkedEpoch;
        const prevParkedMutGen = parkedMutGen;
        const storeOverlayChanged = storeOverlayGen !== parkedStoreOverlayGen;
        const cleanParked = !wasDirty
          && !wasOverlayDirty
          && !storeOverlayChanged
          && curEpoch === prevParkedEpoch
          && curMutGen === prevParkedMutGen
          && !pendingDetailPatches.has(nextId)
          && !hasUnackedTaskCreate(peekTasksOutbox(outboxState), nextId)
          && !l1Newer
          && !nbChanged
          && !offlineNow
          && !isTasksSyncAuthRequired(initSync);
        currentTaskId = nextId;
        currentEffStore = nextEffStore;
        editingTitle = false;
        showFullThread = false;
        replyMode = 'reply';
        reloadT.clearDirty();
        resetParked();
        if (cleanParked) {
          const resolvedThreadId = detail.discussion_thread_id ?? detail.thread_id ?? resolveTaskDiscussionThreadId(detail.task);
          const resolvedThreadChannel = detail.thread_channel?.trim() || detail.task.channel?.trim() || 'main';
          emitTaskTarget(
            currentTaskId,
            resolvedThreadId,
            resolvedThreadId ? `${currentTaskId} \u00b7 #${resolvedThreadChannel} thread` : currentTaskId,
          );
          refreshAgeEls();
          const recentlySynced = samePrimary
            && parkedSyncedAtMs > 0
            && (Date.now() - parkedSyncedAtMs) <= TASKS_PREFETCH_FRESH_MS
            && (initSync?.phase === undefined || initSync.phase === 'live');
          if ((samePrimary && l1Hit?.freshPrefetch) || recentlySynced) {
            // Fresh unchanged warm reopen: zero DOM rebuild, zero redundant synchronous refetch.
            loadCanonDecision(detail.task, nextEffStore || undefined);
            warmReopenSkip = false;
            return false;
          }
          warmReopenSkip = true;
          return true;
        }
        // Parked DOM exists for the same task, but an overlay/data change happened while closed:
        // keep scroll/DOM slot continuity where possible, or re-apply overlays + re-fetch immediately.
        warmReopenSkip = false;
        if (
          (wasOverlayDirty || storeOverlayChanged || nbChanged)
          && !wasDirty
          && !l1Newer
          && !offlineNow
          && !isTasksSyncAuthRequired(initSync)
          && curEpoch === prevParkedEpoch
          && curMutGen === prevParkedMutGen
        ) {
          recomputeDetail();
          render();
          return true;
        }
        if (shell.scrollTop !== 0) shell.scrollTop = 0;
        clearDetailState({ restoreTaskId: nextId });
        return true;
      }
      saveTaskDraft(currentTaskId);
      resetParked();
      warmReopenSkip = false;
      currentTaskId = nextId;
      currentEffStore = nextEffStore;
      editingTitle = false;
      showFullThread = false;
      replyMode = 'reply';
      reloadT.clearDirty();
      if (shell.scrollTop !== 0) shell.scrollTop = 0;
      clearDetailState({ restoreTaskId: nextId });
      return true;
    }
    return false;
  };

  const load = async (lOpts: { readonly trailing?: boolean; readonly bypassEtag?: boolean; readonly revalidate?: boolean } = {}): Promise<void> => {
    if (sig.aborted) return;
    const taskChanged = syncTaskFromParams(ctx.params.peek());
    const skipSyncRebuild = warmReopenSkip;
    warmReopenSkip = false;
    const initSync = syncSig?.peek();
    const cache = getCache();
    if (isTasksSyncAuthRequired(initSync)) { clearTasksMemoryCache(client, 'auth', cache); return; }
    if (!currentTaskId) { cancelActiveRequest(); resetParked(); clearDetailState(); render(); return; }
    const taskId = currentTaskId;
    const scope = getScope(initSync?.storeId, cache);
    syncTasksCacheScope(client, scope);
    lastScopeKey = scope.key;
    const effStore = resolveDetailStore(ctx.params.peek(), scope.storeId);
    currentEffStore = effStore ?? '';
    const samePrimaryStore = (effStore ?? 'default') === (scope.storeId ?? 'default');
    const loadKey = `${scope.key}\0${effStore ?? ''}\0${taskId}`;
    const offline = initSync?.phase === 'offline';
    const curSeq = relevantDeltaGen;
    const curMutGen = getTasksMutationGen(client);

    if (!offline && reqAc && !reqAc.signal.aborted && reqKey === loadKey) {
      const wantTrailing = Boolean(lOpts.trailing || lOpts.bypassEtag || reloadQ.isPending())
        || (hasDeltaFilter ? relevantDeltaGen !== reqDeltaGen : curSeq !== reqSeq)
        || curMutGen !== reqMutGen;
      if (!wantTrailing && reqPromise) return reqPromise;
      return reloadQ.enqueue(lOpts.bypassEtag);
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
    const cacheKey = tasksDetailCacheKey(taskId, effStore);
    const detailPf = samePrimaryStore ? getSharedTasksPrefetch(host?.prefetch) : null;
    if (detailPf) void detailPf.consume(taskDetailUrl(taskId, effStore));
    const startedEpoch = getTasksCacheEpoch(client);
    const startedMutGen = curMutGen;
    const startedDetailMutGen = detailMutGen;
    const hadError = errorMsg !== null;

    if (hasUnackedTaskCreate(peekTasksOutbox(outboxState), taskId)) {
      reqAc = null; reqKey = null; reqPromise = null;
      recomputeDetail();
      loading = false; errorMsg = null; offlineUncached = false; notFound = false;
      skel.clear();
      render();
      return;
    }

    if (!offline) syncTracker.markFetchStarted();

    let resolveReq = (): void => {};
    reqPromise = new Promise<void>((r) => { resolveReq = r; });
    try {
      let syncChanged = false;
      const allowFreshPrefetch = samePrimaryStore
        && !offline
        && !lOpts.trailing
        && !lOpts.bypassEtag
        && !pendingDetailPatches.has(taskId)
        && (!lOpts.revalidate || taskChanged)
        && (initSync?.phase === undefined || initSync.phase === 'live');
      const initHit = samePrimaryStore
        ? resolveInitialTaskDetail(client, scope, taskId, cache, scope.storeId, {
          ...(initSync ? { curSeq } : {}),
          consumePrefetch: allowFreshPrefetch,
        })
        : null;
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
        skel.clear();
        syncTracker.markFetchSucceeded(initHit.asOfSeq ?? null);
        parkedSyncedAtMs = Date.now();
        if (!detail || syncChanged || hadError || renderedTaskId !== taskId) {
          render();
        }
        return;
      }
      if (!skipSyncRebuild && (!detail || syncChanged || hadError || renderedTaskId !== taskId)) {
        render();
      }

      // Join an active single-flight prefetch synchronously before awaiting IDB so it cannot settle or abort first.
      const joinedReq = samePrimaryStore && cache && !hasFullBase && !offline && !lOpts.bypassEtag
        && hasInFlightTaskDetail(client, scope, taskId, effStore)
        ? requestTaskDetail(client, taskId, effStore, callSig, { scope, cache })
        : null;
      joinedReq?.catch(() => undefined);

      let asyncCachedHit = false;
      if (samePrimaryStore && cache && !hasFullBase) {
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
      const res = await (joinedReq ?? requestTaskDetail(client, taskId, effStore, callSig, {
        scope,
        cache,
        ...(canSendEtag && sentRaw !== undefined && sentParsed
          ? { etag: baseEtag, cachedRaw: sentRaw, cachedParsed: sentParsed }
          : {}),
        ...(lOpts.bypassEtag ? { bypassEtag: true, bypassInFlight: true } : {}),
      }));
      if (callSig.aborted || getTasksCacheEpoch(client) !== startedEpoch) return;
      syncTracker.markFetchSucceeded(res.serverSeq);
      parkedSyncedAtMs = Date.now();
      if (relevantDeltaGen !== startedDeltaGen) {
        void reloadQ.enqueue();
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
        if (!mutatedMidFlight && samePrimaryStore) {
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
        if (!sharedWorkMod.get()) await sharedWorkMod.prefetch();
        if (callSig.aborted) return;
        if (detail) loadCanonDecision(detail.task, effStore);
        render();
        return;
      }
      if (mutatedMidFlight && samePrimaryStore) {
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
      if (outcome === 'applied' && samePrimaryStore) {
        const writeGen = putTaskDetailLru(client, scope, res.parsed, {
          raw: res.raw,
          etag: mutatedMidFlight ? null : res.etag,
          patchedAtGen: startedMutGen,
          expectedEpoch: startedEpoch,
          ...freshMeta,
        });
        if (cache && !mutatedMidFlight) {
          const asOfSeq = res.serverSeq ?? undefined;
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
      if (!sharedWorkMod.get()) await sharedWorkMod.prefetch();
      if (callSig.aborted) return;
      if (detail) loadCanonDecision(detail.task, effStore);
      render();
    } catch (err: unknown) {
      if (callSig.aborted) return;
      loading = false;
      syncTracker.markFetchFailed();
      if (err instanceof TaskApiError && err.status === 404) {
        notFound = true;
        if (samePrimaryStore) deleteTaskDetailCache(client, scope, taskId, cache, cacheKey);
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
        reqAc = null; reqPromise = null; reqKey = null;
        reloadQ.finish(!sig.aborted && !myAc.signal.aborted, (bp) => load({ bypassEtag: bp, revalidate: true }));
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
      if (queued) {
        if (isCur()) render();
        watchQueuedOp(res, wt, {
          done: o.done, tone: o.tone, errorTitle: o.errorTitle,
          isLive: () => !sig.aborted && detailScopeGen === sc,
          onAcked: () => {
            invalidateTasksClientEtags(client);
            if (pf && !pendingDetailPatches.has(id)) {
              pendingDetailPatches.set(id, { token, gen: ++detailMutGen, pending: false, patch: pf });
              if (isCur()) { recomputeDetail(); render(); }
            }
            if (isCur()) void load({ trailing: true, bypassEtag: true });
          },
          onConflict: () => { if (isCur()) void load({ trailing: true, bypassEtag: true }); },
        });
        return;
      }
      if (o.done) {
        const cd = readNudgeRes(res).cooldown;
        detailToasts.settle(wt, { title: cd ? `Lead already pinged for ${id}` : o.done, tone: cd ? 'neutral' : (o.tone ?? 'ok'), durationMs: 3000 });
      } else detailToasts.dismiss(wt);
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
      reloadT.cancel();
      cancelActiveRequest();
      renderedTaskId = ''; renderedEffStore = ''; renderedScopeKey = ''; lastShellKey = '';
      resetParked();
      warmReopenSkip = false;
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
    if (parkedTaskId) parkedDirty = true;
    if (currentTaskId) void load({ trailing: true, bypassEtag: true });
  });
  let lastReplyRev = tasksReplyOverlayRev.peek();
  const stopReplyOverlay = effect(() => {
    const rev = tasksReplyOverlayRev.value;
    if (rev === lastReplyRev) return;
    lastReplyRev = rev;
    if (parkedTaskId) parkedOverlayDirty = true;
    if (!currentTaskId || sig.aborted) return;
    recomputeDetail();
    render();
  }, { lane: 'P0' });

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
      queueMicrotask(renderIfActive);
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
  const stopDelta = typeof host?.subscribeStoreDelta === 'function'
    ? host!.subscribeStoreDelta!((ev) => {
        const activeId = currentTaskId || parkedTaskId;
        if (sig.aborted || !activeId) return;
        if (!isTaskDetailRelevantDelta(ev, activeId, collectActiveThreadIds())) return;
        relevantDeltaGen += 1;
        if (!currentTaskId) { parkedDirty = true; return; }
        reloadT.schedule(true);
      }, sig)
    : subscribeTasksScoped(ctx.subscribeScopedDelta, ['msg:', 'post-'], ['message'], () => {
        if (sig.aborted) return;
        if (!currentTaskId) {
          if (parkedTaskId) { relevantDeltaGen += 1; parkedDirty = true; }
          return;
        }
        relevantDeltaGen += 1; reloadT.schedule(true);
      }, sig);
  if (typeof doc.addEventListener === 'function') {
    doc.addEventListener('visibilitychange', () => {
      if (sig.aborted) return;
      if (reloadT.hidden()) { endTouch(); return; }
      if (currentTaskId && reloadT.takeDirty()) reloadT.schedule(false);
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
          reloadT.cancel();
          cancelActiveRequest();
          renderedTaskId = ''; renderedEffStore = ''; renderedScopeKey = ''; lastShellKey = '';
          resetParked();
          warmReopenSkip = false;
          reloadT.markLoaded();
          if (shell.scrollTop !== 0) shell.scrollTop = 0;
          clearDetailState({ clearDrafts: true });
          syncTracker.reset(sync);
          if (currentTaskId) void load();
          else if (!sig.aborted) render();
          return;
        }
        if (decision.recoveredLive) {
          invalidateTasksDetailFreshness(client);
          if (parkedTaskId) parkedDirty = true;
        }
        if (decision.action === 'none') return;
        if (!currentTaskId) {
          if (parkedTaskId && (!hasDeltaFilter || decision.recoveredLive)) parkedDirty = true;
          return;
        }
        if (hasDeltaFilter && !decision.recoveredLive) return;
        reloadT.schedule(!decision.recoveredLive);
      })
    : null;

  let firstOutbox = true;
  const stopOutbox = outboxState
    ? effect(() => {
        const ob = outboxState.outbox.value;
        if (ob.length > 0) void isTasksSyncOffline(syncSig?.value ?? outboxState.sync.value);
        if (firstOutbox) { firstOutbox = false; return; }
        if (sig.aborted) return;
        if (!currentTaskId) {
          if (parkedTaskId) parkedOverlayDirty = true;
          return;
        }
        const wasActive = pendingStatus === 'queued' || pendingStatus === 'inflight';
        const createDone = sentCreateId === currentTaskId && !hasUnackedTaskCreate(ob, currentTaskId);
        const createAcked = createDone && wasActive && !isTasksSyncOffline(syncSig?.peek() ?? outboxState.sync.peek());
        if (createDone) sentCreateId = '';
        if (createAcked && !baseDetail && detail?.task.id === currentTaskId) {
          baseDetail = detail;
          baseIsSeed = true;
        }
        recomputeDetail();
        render();
        if (createAcked) untrack(() => { void load({ trailing: true, bypassEtag: true }); });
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
    resetParked();
    warmReopenSkip = false;
    emitTaskTarget('', null);
    unsubParams();
    stopEpoch();
    stopReplyOverlay();
    stopDelta?.();
    stopSync?.();
    stopOutbox?.();
    storeReader.dispose();
    reloadT.cancel();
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

// `tasks.board` widget: 2-tab `Pipeline | Explore` navigation, typed `Needs You` strip,
// lazy Pipeline & Explore chunks, list-detail drawer handoff, and guarded keyboard shortcuts (`specs/tasks.md`).
// Zero cross-plugin imports.



export const TASKS_BOARD_WIDGET = 'tasks.board' as const;
const MOBILE_TASK_BP_PX = 768;
const TAB_FILTERS_STORAGE_KEY = 'tasks.tab_filters.v1';
const TASKS_TAB_ITEMS = frz([
  frz({ id: 'pipeline', label: 'Pipeline' }),
  frz({ id: 'explore', label: 'Explore' }),
]);

function makeLazyMod<T>(load: () => Promise<T>): {
  get: () => T | null;
  set: (m: T) => void;
  load: () => Promise<T>;
  prefetch: () => Promise<T | null>;
} {
  let cached: T | null = null;
  let inflight: Promise<T> | null = null;
  const run = (): Promise<T> => {
    if (cached) return Promise.resolve(cached);
    if (!inflight) {
      inflight = load().then((m) => { cached = m; inflight = null; return m; }, (e: unknown) => { inflight = null; throw e; });
    }
    return inflight;
  };
  return { get: () => cached, set: (m) => { cached = m; }, load: run, prefetch: () => run().catch(() => null) };
}

type LazyExploreMod = typeof import('./tasks_explore.js');
type LazyPipelineMod = typeof import('./tasks_pipeline.js');
type LazyWorkMod = typeof import('./tasks_model.js');
const sharedExploreMod = makeLazyMod<LazyExploreMod>(() => import('./tasks_explore.js'));
const sharedPipelineMod = makeLazyMod<LazyPipelineMod>(() => import('./tasks_pipeline.js'));
const sharedWorkMod = makeLazyMod<LazyWorkMod>(() => import('./tasks_model.js'));

export const prefetchTasksExploreModule = (): Promise<LazyExploreMod | null> => sharedExploreMod.prefetch();
export const prefetchTasksPipelineModule = (): Promise<LazyPipelineMod | null> => sharedPipelineMod.prefetch();

export const TASKS_BOARD_MANIFEST: WidgetManifest = frz({
  schemaVersion: 1,
  kind: TASKS_BOARD_WIDGET,
  title: 'Tasks',
  description: 'Pipeline stages, lanes, and typed Needs You, Explore workstream DAG, and list-detail drawer.',
  icon: 'check-square',
  mode: 'module',
  slot: 'view:tasks',
  order: 30,
  capabilities: TASKS_DETAIL_MANIFEST.capabilities,
});

export interface TasksBoardHost extends TasksUiHost {
  readonly getSummary?: () => TasksSummarySnapshot | null;
  readonly ensureSummary?: () => Promise<TasksSummarySnapshot | null> | null;
  readonly summarySignal?: ReadonlySignal<TasksSummarySnapshot | null>;
  readonly getBadgeCount?: () => number;
  readonly forceInlineDetail?: boolean;
  readonly keyEngine?: Pick<KeyEngine, 'chordsFor' | 'formatChord'>;
  readonly loadExploreModule?: () => Promise<LazyExploreMod>;
  readonly loadPipelineModule?: () => Promise<LazyPipelineMod>;
}

export interface TasksBoardHandle {
  readonly refresh: () => Promise<void>;
  readonly getActiveTab: () => TaskTab;
  readonly setTab: (tab: TaskTab) => void;
  readonly dispose: () => void;
}

interface SavedTabFilter {
  readonly scope: string;
  readonly status: string;
  readonly filter: string;
  readonly q: string;
}

const EMPTY_SAVED_FILTER: SavedTabFilter = frz({ scope: '', status: '', filter: '', q: '' });

let tasksFilterSeq = 0;

export interface TasksTopbarSyncOptions {
  readonly wrap: HTMLElement;
  readonly bar: HTMLElement;
  readonly addBtn: HTMLElement;
  readonly soloTabs?: HTMLElement;
  readonly filterBox: FilterBoxDisclosureTarget & { readonly id?: string };
  readonly signal: AbortSignal;
  readonly isActive: () => boolean;
  readonly onAdd: () => void;
  readonly onTabChange?: (tab: TaskTab) => void;
}

/** Syncs `tasks.board`'s `new-task` topbar action and `Pipeline | Explore` tabs into `workbench.shell`. */
export function createTasksTopbarSync(opts: TasksTopbarSyncOptions): {
  readonly sync: (state: {
    readonly inTasks: boolean;
    readonly hideTrigger: boolean;
    readonly activeTab?: TaskTab;
  }) => boolean;
  readonly reset: () => void;
  readonly dismiss: (expectActive?: boolean) => void;
} {
  const { wrap, bar, addBtn, soloTabs, filterBox, signal: sig } = opts;
  let lastSig = '';
  const disclosure = createFilterBoxDisclosure(filterBox, {
    signal: sig,
    isActive: opts.isActive,
    isAlwaysOpen: () => wrap.dataset['inShell'] !== 'true',
    isVisible: () => !bar.hidden,
  });
  const handleTabChange = (id: string): void => {
    if (id === 'pipeline' || id === 'explore') opts.onTabChange?.(id);
  };
  const dispatch = (sigKey: string, detail: Record<string, unknown>): void => {
    if (sig.aborted || sigKey === lastSig) return;
    lastSig = sigKey;
    wrap.dispatchEvent(new CustomEvent('imp-workbench-view-actions', { bubbles: true, detail }));
  };
  return {
    sync({ inTasks, hideTrigger, activeTab }): boolean {
      const inShell = Boolean(wrap.closest('[data-widget="workbench.shell"]'));
      wrap.dataset['inShell'] = inShell ? 'true' : 'false';
      addBtn.hidden = inShell;
      if (soloTabs) soloTabs.hidden = inShell;
      if (inShell) delete addBtn.dataset['action'];
      else addBtn.dataset['action'] = 'new-task';
      if (!inTasks) {
        disclosure.reset();
        untrack(() => {
          if (filterBox.open) filterBox.open = false;
          if (!filterBox.hidden) filterBox.hidden = true;
        });
        bar.hidden = true;
        if (inShell) dispatch('O', { view: 'tasks', signal: sig, actions: [], tabs: null });
        else lastSig = '';
        return false;
      }
      // In shell, omnibox `?` page search owns search/filter UI; keep the docked box collapsed.
      const showFilter = disclosure.sync(false, !inShell);
      bar.hidden = !showFilter;
      if (!inShell) {
        lastSig = '';
        return showFilter;
      }
      if (hideTrigger) {
        dispatch('D', { view: 'tasks', signal: sig, actions: [], tabs: null });
        return showFilter;
      }
      const tabVal = opts.onTabChange ? (activeTab ?? 'pipeline') : '';
      const sigKey = `T:${tabVal}`;
      dispatch(sigKey, {
        view: 'tasks',
        signal: sig,
        actions: [
          {
            id: 'new-task',
            role: 'create',
            icon: 'plus',
            action: 'new-task',
            ariaLabel: 'New task',
            title: 'New task',
            hasPopup: 'dialog',
            onActivate: opts.onAdd,
          },
        ],
        tabs: opts.onTabChange
          ? { ariaLabel: 'Tasks views', value: tabVal, items: TASKS_TAB_ITEMS, onChange: handleTabChange }
          : null,
      });
      return showFilter;
    },
    reset: () => disclosure.reset(),
    dismiss: (expectActive) => disclosure.dismiss(expectActive),
  };
}

function isTasksViewParam(raw: Readonly<Record<string, unknown>>): boolean {
  return typeof raw['view'] !== 'string' || raw['view'] === '' || raw['view'] === 'tasks';
}


interface OptimisticHideEntry {
  readonly pending: boolean;
  readonly gen: number;
  readonly token: number;
}

const OPTIMISTIC_HIDE_CAP = 128;

function setBoundedHide(map: Map<string, OptimisticHideEntry>, id: string, entry: OptimisticHideEntry): void {
  map.delete(id);
  map.set(id, entry);
  if (map.size <= OPTIMISTIC_HIDE_CAP) return;
  for (const [k, v] of map.entries()) {
    if (!v.pending) {
      map.delete(k);
      return;
    }
  }
  const oldest = map.keys().next().value;
  if (oldest !== undefined) map.delete(oldest);
}

function pruneSettledHides(map: Map<string, OptimisticHideEntry>, startedGen: number): void {
  for (const [id, entry] of [...map.entries()]) {
    if (!entry.pending && entry.gen <= startedGen) map.delete(id);
  }
}

function shortToastLabel(raw: string, max = 64): string {
  const clean = escapeApprovalText(raw).replace(/\s+/g, ' ').trim();
  return clean.length > max ? `${clean.slice(0, max - 1)}\u2026` : clean;
}

function sameApiActionPath(endpoint: string, actionPath: string): boolean {
  if (endpoint === actionPath) return true;
  if (!endpoint.startsWith('/api/') || /[?#]/.test(endpoint)) return false;
  const a = endpoint.split('/');
  const b = actionPath.split('/');
  if (a.length !== b.length) return false;
  try {
    return a.every((seg, i) => decodeURIComponent(seg) === decodeURIComponent(b[i]!));
  } catch {
    return false;
  }
}

function extractTriageReopenRevision(res: unknown, actionPath: string): string | null {
  if (!isRecord(res) || !isRecord(res['receipt']) || !isRecord(res['receipt']['undo'])) return null;
  const undo = res['receipt']['undo'];
  if (typeof undo['endpoint'] !== 'string' || !sameApiActionPath(undo['endpoint'], actionPath)) return null;
  const payload = isRecord(undo['payload']) ? undo['payload'] : null;
  if (!payload || payload['action'] !== 'reopen') return null;
  const rev = typeof payload['expected_revision'] === 'string' ? payload['expected_revision'].trim() : '';
  return rev || null;
}

function readSavedFilter(raw: unknown): SavedTabFilter {
  if (!isRecord(raw)) return EMPTY_SAVED_FILTER;
  const s = (k: string): string => (typeof raw[k] === 'string' ? raw[k] : '');
  const parsed = parseTasksBoardParams({ scope: s('scope'), status: s('status'), filter: s('filter'), q: s('q') });
  if (!hasActiveBoardFilter(parsed)) return EMPTY_SAVED_FILTER;
  return frz({ scope: parsed.scope, status: parsed.status, filter: parsed.filter, q: parsed.q });
}

function isSameFilter(a: SavedTabFilter, b: SavedTabFilter): boolean {
  return a.scope === b.scope && a.status === b.status && a.filter === b.filter && a.q === b.q;
}

function wantsArchived(status: string, q: string): boolean {
  return status.trim().toLowerCase() === 'archived'
    || /(?:^|\s)(?:#?status:archived|#archived)(?:\s|$)/i.test(q);
}

const INTERACTIVE_TAGS = new Set(['A', 'BUTTON', 'IMP-BUTTON', 'IMP-SELECT', 'INPUT', 'TEXTAREA', 'SELECT', 'SUMMARY']);
const isActionContainer = (el: Element): boolean =>
  el.classList.contains('imp-tasks-card-actions')
  || el.classList.contains('imp-tasks-options-row')
  || el.classList.contains('imp-tasks-approval-actions');

function isInteractiveDescendant(target: Element | null, boundary: Element): boolean {
  for (let cur = target; cur && cur !== boundary; cur = cur.parentElement) {
    const tag = cur.tagName.toUpperCase(), role = cur.getAttribute('role');
    if (INTERACTIVE_TAGS.has(tag) || tag === 'FORM' || role === 'button' || role === 'link' || isActionContainer(cur)) return true;
  }
  return false;
}

function isInteractiveElement(el: Element | null): boolean {
  if (!el) return false;
  if (INTERACTIVE_TAGS.has(el.tagName.toUpperCase())) return true;
  const role = el.getAttribute('role');
  return role === 'button' || role === 'link' || role === 'tab' || role === 'option' || role === 'menuitem';
}

function isPrefetchExcluded(el: Element): boolean {
  if (isInteractiveElement(el) || isActionContainer(el) || el.hasAttribute('aria-haspopup') || el.classList.contains('imp-tasks-triage-actions')) return true;
  const tag = el.tagName.toUpperCase(), role = el.getAttribute('role');
  return tag === 'FORM' || tag === 'IMP-MENU' || tag === 'IMP-POPOVER' || tag === 'IMP-CHIP'
    || role === 'menu' || role === 'menubar' || role === 'menuitemcheckbox' || role === 'menuitemradio';
}

const isTaskNavKey = (k: string): boolean => k.startsWith('task:');
const setExp = (el: Element | null, open: boolean): void => {
  if (!el) return;
  const w = open ? 'true' : 'false';
  if (el.getAttribute('aria-expanded') !== w) el.setAttribute('aria-expanded', w);
  if (el.getAttribute('data-imp-sticky-head') !== null) {
    const c = open ? 'false' : 'true';
    if (el.getAttribute('data-imp-sticky-collapsed') !== c) el.setAttribute('data-imp-sticky-collapsed', c);
  }
};

function resolveTaskPrefetchTarget(raw: EventTarget | null, root: HTMLElement): string {
  const parent = raw && typeof raw === 'object' && 'parentElement' in raw ? (raw as Node).parentElement : null;
  let cur: Element | null = raw instanceof Element ? raw : (parent instanceof Element ? parent : null);
  if (!cur || !root.contains(cur)) return '';
  for (; cur && cur !== root; cur = cur.parentElement) {
    const nk = cur.getAttribute('data-nav-key');
    if (nk) return isTaskNavKey(nk) ? (cur.getAttribute('data-task-id') ?? nk.slice(5)).trim() : '';
    if (!cur.classList.contains('imp-tasks-card-title-btn') && isPrefetchExcluded(cur)) return '';
  }
  return '';
}

function escAttr(v: string): string {
  return typeof CSS !== 'undefined' && typeof CSS.escape === 'function' ? CSS.escape(v) : v.replace(/["\\]/g, '\\$&');
}

function sortedSetKey(s: ReadonlySet<string> | ReadonlyMap<string, unknown>): string {
  if (s.size === 0) return '';
  if (s.size === 1) return s.keys().next().value ?? '';
  return [...s.keys()].sort().join('\x01');
}

function ensureBoardComponents(): void {
  ensureTasksComponents();
  defineFilterBox();
  defineKbd();
}

export function mountTasksBoard(
  root: HTMLElement,
  ctx: WidgetContext,
  host?: TasksBoardHost,
): TasksBoardHandle {
  ensureBoardComponents();
  const doc = root.ownerDocument;
  const ac = new AbortController();
  const sig = AbortSignal.any([ctx.signal, ac.signal]);
  const { client, outboxState, hasOb, hasDeltaFilter, minIntervalMs: boardMinIntervalMs, syncSig, getCache, getStoreId, getSourceView, isOffline, getViewer, getScope, updateTask, patchTaskApi: patchTask, toasts: boardToasts, warnOffline, readMutErr, settleMutErr, watchQueuedOp, mkEl, act } = createTasksWidgetEnv(ctx, host, sig, doc);

  // Per-tab filter persistence backed strictly by `ctx.state.local('persisted', ...)` (zero raw Web Storage).
  const persistedFilters: Signal<JsonValue> = typeof ctx.state.local === 'function'
    ? ctx.state.local<JsonValue>('persisted', TAB_FILTERS_STORAGE_KEY, null)
    : signal<JsonValue>(null);
  const filterScopeKey = (): string => `${(getStoreId() || 'default').trim()}:${(getViewer() || 'anon').toLowerCase()}`;
  const loadTabFilter = (tab: TaskTab): SavedTabFilter => {
    const all = persistedFilters.peek();
    if (!isRecord(all)) return EMPTY_SAVED_FILTER;
    const bucket = all[filterScopeKey()];
    if (!isRecord(bucket)) return EMPTY_SAVED_FILTER;
    return readSavedFilter(bucket[tab]);
  };
  const saveTabFilter = (tab: TaskTab, next: SavedTabFilter): void => {
    const clean = hasActiveBoardFilter(next) ? next : EMPTY_SAVED_FILTER;
    if (isSameFilter(loadTabFilter(tab), clean)) return;
    const rawAll = persistedFilters.peek();
    const all: Record<string, JsonValue> = isRecord(rawAll) ? { ...(rawAll as Record<string, JsonValue>) } : {};
    const sk = filterScopeKey();
    const rawBucket = all[sk];
    const bucket: Record<string, JsonValue> = isRecord(rawBucket) ? { ...(rawBucket as Record<string, JsonValue>) } : {};
    if (clean === EMPTY_SAVED_FILTER) {
      delete bucket[tab];
    } else {
      bucket[tab] = { scope: clean.scope, status: clean.status, filter: clean.filter, q: clean.q } as JsonObject;
    }
    if (Object.keys(bucket).length === 0) delete all[sk];
    else all[sk] = bucket;
    persistedFilters.value = Object.keys(all).length === 0 ? null : all;
  };
  const filterOfRoute = (r: TasksBoardRouteParams): SavedTabFilter => ({
    scope: r.scope,
    status: r.status,
    filter: r.filter,
    q: r.q,
  });

  const initRawParams = ctx.params.peek();
  let route = parseTasksBoardParams(initRawParams);
  let fetchedSummary: TasksSummarySnapshot | null = null;
  let fetchedSummaryRaw: JsonValue | undefined;
  let fetchedSummaryEtag: string | null = null;
  let userPickedTab = false;
  const getEffectiveSummary = (): TasksSummarySnapshot | null =>
    host?.getSummary?.() ?? host?.summarySignal?.peek() ?? fetchedSummary;
  const getExplicitDefaultTabSetting = (): string | null => {
    const raw = host?.getSetting?.('plugins.tasks.default_tab');
    if (raw === undefined || raw === null) return null;
    const s = String(raw).trim();
    return s.length > 0 ? s : null;
  };
  const getEffectiveDefaultTab = (s: TasksSummarySnapshot | null): string | null => {
    const explicit = getExplicitDefaultTabSetting();
    if (explicit !== null) return normalizeDefaultTabSetting(explicit);
    return s?.defaultTab ?? null;
  };

  const initSyncSnap = syncSig?.peek() ?? null;
  const initCache = getCache();
  const initScope = getScope(initSyncSnap?.storeId, initCache);
  if (getEffectiveSummary() === null && !isTasksSyncAuthRequired(initSyncSnap)) {
    const peekSum = peekTasksPage(client, initCache, tasksSummaryCacheKey(initScope.storeId), initScope);
    const parsedSum = peekSum ? parseTasksSummaryPayload(peekSum.raw) : null;
    if (parsedSum && peekSum) {
      fetchedSummary = parsedSum;
      fetchedSummaryRaw = peekSum.raw;
      fetchedSummaryEtag = peekSum.etag;
    }
  }
  const initSummary = getEffectiveSummary();
  const initExplicitSetting = getExplicitDefaultTabSetting();
  const initHasBoardFilter = hasActiveBoardFilter(route);
  let tabLatched = Boolean(route.tab || route.focus || initHasBoardFilter || initExplicitSetting !== null || initSummary !== null);
  let latchedTab: TaskTab = resolveInitialTasksTab(route.tab, getEffectiveDefaultTab(initSummary), initSummary, route.focus);
  let lastExplicitParamTab: TaskTab | '' = route.tab;

  // Restore saved per-tab filter on bare initial entry (explicit deep-link params always win).
  const tabRedirectPatch = (raw: Readonly<Record<string, unknown>>, tab: TaskTab | ''): Record<string, string> => (
    typeof raw['tab'] === 'string' && raw['tab'].trim().toLowerCase() === 'health'
      ? { tab: tab || 'pipeline', focus: '', section: '', executor: '', source: '' }
      : { tab: tab || 'pipeline' }
  );
  let pendingInitPatch: Record<string, string> | null = null;
  if (route.needsTabRedirect) {
    pendingInitPatch = tabRedirectPatch(initRawParams, route.tab);
  }
  if (!initHasBoardFilter && !route.tab && !route.focus && !route.task) {
    const saved = loadTabFilter(latchedTab);
    if (hasActiveBoardFilter(saved)) {
      route = { ...route, ...saved };
      pendingInitPatch = {
        ...(pendingInitPatch ?? {}),
        ...(saved.scope ? { scope: saved.scope } : {}),
        ...(saved.status ? { status: saved.status } : {}),
        ...(saved.filter ? { filter: saved.filter } : {}),
        ...(saved.q ? { q: saved.q } : {}),
      };
    }
  } else if (initHasBoardFilter) {
    saveTabFilter(latchedTab, filterOfRoute(route));
  }

  type TasksMultiMod = typeof import('./tasks_multi_space.js');
  type TaskSpDesc = import('./tasks_multi_space.js').TaskSpaceDescriptor;
  let tasksMultiMod: TasksMultiMod | null = null;
  let tasksMultiDegraded: readonly TasksDegradedStore[] = [];
  const tasksMultiCache = new Map<string, TasksListResponse>();
  let pipelineDirtyWhileInactive = false;
  const recentCreatedIds = new Set<string>();

  let baseTasks: readonly TaskRow[] = [];
  let baseProposals: readonly TaskProposal[] = [];
  let baseTriageItems: readonly TaskTriageItem[] = [];
  let baseInboxItems: readonly TaskInboxItem[] = [];
  let basePendingApprovals: readonly TaskPendingApproval[] = [];
  let tasks: readonly TaskRow[] = [];
  let proposals: readonly TaskProposal[] = [];
  let pendingById: ReadonlyMap<string, PendingStatus> = new Map();
  let parkedIds: ReadonlySet<string> = new Set();
  const badgeFor = (id: string) => {
    const st = pendingById.get(id);
    return st ? outboxStatusBadge(st, { offline: isTasksSyncOffline(syncSig?.peek()), attempts: parkedIds.has(id) ? 1 : 0 }) : null;
  };
  const badgeKey = (id: string): string => {
    const st = pendingById.get(id);
    return st ? `${st}:${badgeFor(id)?.state ?? ''}` : '';
  };
  let triageItems: readonly TaskTriageItem[] = [];
  let inboxItems: readonly TaskInboxItem[] = [];
  let pendingApprovals: readonly TaskPendingApproval[] = [];
  const inFlightApprovalIds = new Map<string, number>();
  const resolvedApprovalGen = new Map<string, number>();
  let approvalMutationGen = 0;
  interface CachedApprovalCard {
    readonly key: readonly unknown[];
    readonly el: HTMLElement;
    readonly ageEl: HTMLElement | null;
  }
  let approvalCardCache = new Map<string, CachedApprovalCard>();
  let nextApprovalCardCache = new Map<string, CachedApprovalCard>();
  let listMergeTrain: MergeTrainSummary | null = null;
  let listDefaultDeferMs: number | null = null;
  let listNudgeEnabled = true;
  const nudgeAtById = new Map<string, number>();
  let nudgeTimer: ReturnType<typeof setTimeout> | null = null;
  let serverWorkstreams: readonly WorkstreamView[] | undefined;
  let serverCompletedWsCount: number | undefined;
  let serverPromoteState: PromoteStateSummary | null = null;
  let serverStageCounts: StageCounts | null = null;
  let serverHoldCounts: WorkHoldCounts | null = null;
  let hasMoreTasks = false;
  let totalTasks: number | null = null;
  let nextCursorTs: number | null = null;
  let nextCursorId: string | null = null;
  let lastExploreLens: TasksExploreLens | '' = route.lens ?? '';
  let lastExploreHorizon: TasksExploreHorizon | '' = route.horizon ?? '';
  let localExploreMod: LazyExploreMod | null = host?.loadExploreModule ? null : sharedExploreMod.get();
  let localExplorePromise: Promise<LazyExploreMod | null> | null = null;
  let exploreLoadError: string | null = null;
  let localPipelineMod: LazyPipelineMod | null = host?.loadPipelineModule ? null : sharedPipelineMod.get();
  let localPipelineModPromise: Promise<LazyPipelineMod | null> | null = null;
  const openOverlapIds = new Set<string>();
  const simulatedGateIds = new Set<string>();
  const flowUiState: {
    doneExpanded: boolean;
    independentExpanded: boolean | null;
    readonly compassDoneOpen: Set<string>;
  } = { doneExpanded: false, independentExpanded: null, compassDoneOpen: new Set() };
  const supplementalFocusLoaded = new Set<string>();
  let supplementalFocusInFlight: string | null = null;
  let focusReqAc: AbortController | null = null;
  let lastExploreDetailSig = '';
  let loading = true;
  let hasLoadedData = false;
  let loadedModeKey = '';
  let loadedPageKey = '';
  let loadedPageRaw: JsonValue | undefined;
  let loadedPageEtag: string | null = null;
  let offlineUncached = false;
  let olderOfflineUncached = false;

  interface InFlightBoardAction {
    readonly action: string;
    readonly token: number;
  }
  const inFlightBoardActions = new Map<string, InFlightBoardAction>();
  let boardActionSeq = 0;
  let storeGen = 0;
  let storeEpochAc = new AbortController();
  if (sig.aborted) storeEpochAc.abort();
  else sig.addEventListener('abort', () => storeEpochAc.abort(), { once: true });
  const rotateStoreEpoch = (): void => {
    storeGen += 1;
    storeEpochAc.abort();
    storeEpochAc = new AbortController();
    if (sig.aborted) storeEpochAc.abort();
  };
  let taskMutationGen = 0;
  const localTaskPatches = new Map<string, { readonly gen: number; readonly clientGen: number; readonly row: TaskRow }>();
  const pendingTaskPatches = new Map<string, { readonly token: number; readonly patch: (cur: TaskRow) => TaskRow }>();
  const hiddenTriage = new Map<string, OptimisticHideEntry>();
  const hiddenProposals = new Map<string, OptimisticHideEntry>();
  const hiddenInbox = new Map<string, OptimisticHideEntry>();
  const decidePanelBuilders = new WeakMap<HTMLElement, () => HTMLElement>();
  let lastEpoch = tasksMutationEpoch.peek();
  let errorMsg: string | null = null;
  let dataRev: TasksBoardRevision | null = null;
  let dataSig = '';
  let lastBodyKey = '';
  let lastViewKey = '';
  let lastBannerKey = '';
  let lastShortcuts: readonly TaskFilterShortcut[] | null = null;
  let lastBodySummaryTuple: readonly unknown[] | null = null;
  let bodySummaryRev = 0;
  let lastSyncedQ = '';
  let deferredRender = false;
  const expandedWorkstreams = new Set<string>();
  const expandedTriageIds = new Set<string>();
  const inFlightTriageTokens = new Map<string, number>();
  const openDecideKeys = new Set<string>();
  const replyDrafts = new Map<string, string>();

  let cursorKey: string | null = null;
  let pendingDeepLinkTask: string | null = route.task || null;
  let pendingDeepLinkFocus: string | null = route.focus || null;
  let lastLocalOpenedTask: string | null = null;
  let flushingDeepLink = false;
  let preserveScrollOnNextRender = false;
  let lastKnownScrollTop = 0;
  let drawerReturnScrollTop: number | null = null;
  let drawerReturnKey: string | null = null;
  let searchDebounce: ReturnType<typeof setTimeout> | null = null;
  let reqAc: AbortController | null = null;
  let reqPromise: Promise<void> | null = null;
  let reqScopeKey: string | null = null;
  let reqSeq = -1;
  let boardDeltaGen = 0;
  let reqMutGen = -1;
  const reloadQ = createReloadQueue();
  const cancelActiveLoad = (): void => {
    reloadQ.clear();
    const prev = reqAc;
    if (prev) { reqAc = null; reqPromise = null; reqScopeKey = null; prev.abort(); }
    if (focusReqAc) { focusReqAc.abort(); focusReqAc = null; supplementalFocusInFlight = null; }
  };
  const syncTracker = createTasksSyncTracker(initSyncSnap);
  let lastScopeKey = initScope.key;
  const reloadT = createReloadTimer(doc, sig, 160, boardMinIntervalMs, true, () => true, () => { void load(false, { trailing: true }); });
  const notifyOwnMutation = (): void => {
    lastEpoch = tasksMutationEpoch.peek() + 1;
    bumpTasksMutationEpoch(host);
  };
  let inlineDrawerHandle: TasksDetailHandle | null = null;
  let inlineDrawerTaskId = '';
  let currentProfileCtx: TaskProfileContext = {};
  let currentProfileSig = '';
  let currentPrincipals = new Map<string, ResolvedTaskPrincipals>();
  let principalsRev = 0;
  let currentOverlayBlockerSig = '';
  let currentTaskIndex: ReadonlyMap<string, TaskRow> = new Map();
  let lastProfileCacheKey = '';
  let overlayGen = 0;
  let cachedNeedsYou: NeedsYouBuckets | null = null;
  let cachedNeedsYouKey = '';
  let visibleNeedsYouTaskIds: string[] = [];
  let boardInitialized = false;
  const ageMap = new Map<HTMLElement, number>();
  const syncAge = (el: HTMLElement | null, ts: number): void => {
    if (!el || ts <= 0) return;
    const next = formatRelativeAge(ts);
    if (el.textContent !== next) el.textContent = next;
    ageMap.set(el, ts);
  };
  const mkAge = (parent: HTMLElement, ts: number, cls = 'imp-tasks-age'): HTMLElement | null => {
    if (ts <= 0) return null;
    const e = mkEl('span', cls, formatRelativeAge(ts));
    ageMap.set(e, ts);
    parent.append(e);
    return e;
  };
  interface CachedBoardCard {
    readonly key: readonly unknown[];
    readonly el: HTMLElement;
    readonly subEl: HTMLElement | null;
    readonly blockerEl: HTMLElement | null;
    readonly ageEl: HTMLElement | null;
  }
  let cardCache = new Map<string, CachedBoardCard>();
  let nextCardCache = new Map<string, CachedBoardCard>();
  const elCardCacheId = new WeakMap<HTMLElement, string>();
  const elApprovalCacheId = new WeakMap<HTMLElement, string>();
  const saveCardCache = (id: string, entry: CachedBoardCard): void => {
    elCardCacheId.set(entry.el, id);
    nextCardCache.set(id, entry);
  };
  const saveApprovalCache = (id: string, entry: CachedApprovalCard): void => {
    elApprovalCacheId.set(entry.el, id);
    nextApprovalCardCache.set(id, entry);
  };
  let shellCache = new Map<string, HTMLElement>();
  let nextShellCache = new Map<string, HTMLElement>();
  const elShellCacheId = new WeakMap<HTMLElement, string>();
  const reuseShell = <K extends keyof HTMLElementTagNameMap>(
    key: string,
    tag: K,
    init: (el: HTMLElementTagNameMap[K]) => void,
  ): HTMLElementTagNameMap[K] => {
    const prev = shellCache.get(key) as HTMLElementTagNameMap[K] | undefined;
    if (prev) {
      nextShellCache.set(key, prev);
      return prev;
    }
    const el = doc.createElement(tag);
    init(el);
    elShellCacheId.set(el, key);
    nextShellCache.set(key, el);
    return el;
  };
  type NavVirtPath = readonly (readonly [string, string])[];
  interface BoardNavEntry {
    readonly key: string;
    readonly path?: NavVirtPath;
  }
  let navEntries: BoardNavEntry[] = [];
  let navByKey = new Map<string, BoardNavEntry>();
  const pushNav = (key: string, path?: NavVirtPath): void => {
    const entry: BoardNavEntry = {
      key,
      ...(path && path.length > 0 ? { path } : {}),
    };
    navEntries.push(entry);
    if (!navByKey.has(key)) navByKey.set(key, entry);
  };
  let inBodyRender = false;

  const getDeferMs = (): number => {
    const v = listDefaultDeferMs ?? getEffectiveSummary()?.defaultDeferMs ?? DEFAULT_TASK_DEFER_MS;
    return Number.isFinite(v) && v >= 60_000 ? v : DEFAULT_TASK_DEFER_MS;
  };
  const effectiveExploreHorizon = (r: TasksBoardRouteParams): TasksExploreHorizon =>
    r.horizon ?? (parseTaskFilterTokens(r.filter).completed ? 'all' : 'now');
  const isClientPipelineScope = (sc: string): boolean => {
    const s = sc.trim().toLowerCase();
    return s.startsWith('area:') || s === 'waiting:me' || s.startsWith('tag:') || s.startsWith('channel:');
  };
  const fetchModeKey = (tab: TaskTab, r: TasksBoardRouteParams): string => {
    if (tab === 'pipeline') {
      const srvScope = isClientPipelineScope(r.scope) ? '' : r.scope;
      return `pipeline:${normalizePipelineWindow(r.window)}:${srvScope}:${r.store ?? ''}`;
    }
    const h = effectiveExploreHorizon(r);
    const arch = wantsArchived(r.status, r.q) ? '1' : '0';
    return `explore:${h}:${arch}`;
  };
  const getExploreMod = (): LazyExploreMod | null =>
    host?.loadExploreModule ? localExploreMod : (sharedExploreMod.get() ?? localExploreMod);
  const getPipelineMod = (): LazyPipelineMod | null =>
    host?.loadPipelineModule ? localPipelineMod : (sharedPipelineMod.get() ?? localPipelineMod);
  function ensurePipelineMod(): Promise<LazyPipelineMod | null> {
    const ready = getPipelineMod();
    if (ready) return Promise.resolve(ready);
    return (localPipelineModPromise ??= (host?.loadPipelineModule ?? sharedPipelineMod.load)().then((mod) => {
      localPipelineModPromise = null;
      if (sig.aborted) return null;
      localPipelineMod = mod;
      if (!host?.loadPipelineModule) sharedPipelineMod.set(mod);
      return mod;
    }, (err: unknown) => { localPipelineModPromise = null; throw err; }));
  }
  function ensureExploreMod(reRenderOnLoad: boolean): Promise<LazyExploreMod | null> {
    const ready = getExploreMod();
    if (ready) return Promise.resolve(ready);
    if (localExplorePromise) return localExplorePromise;
    exploreLoadError = null;
    const onDone = (): void => {
      if (reRenderOnLoad && latchedTab === 'explore' && inTasksSig.peek()) { lastBodyKey = ''; renderAll(); }
    };
    return (localExplorePromise = (host?.loadExploreModule ?? sharedExploreMod.load)().then((mod) => {
      localExplorePromise = null;
      if (sig.aborted) return null;
      localExploreMod = mod;
      if (!host?.loadExploreModule) sharedExploreMod.set(mod);
      exploreLoadError = null;
      onDone();
      return mod;
    }, (err: unknown) => {
      localExplorePromise = null;
      if (!sig.aborted) {
        exploreLoadError = err instanceof Error && err.message ? err.message : 'Failed to load Explore view.';
        onDone();
      }
      return null;
    }));
  }

  const mdOpts: TaskMarkdownOptions = {
    onOpenProfile: (target) => navigateTaskProfile(ctx, host, target),
    getProfileContext: () => currentProfileCtx,
    getViewerHandle: getViewer,
    signal: sig,
  };

  const rawOverlayState = (host?.state && (host.state.node || host.state.edges || host.state.query))
    ? host.state
    : (ctx.state as unknown as { readonly node?: unknown; readonly edges?: unknown; readonly query?: unknown } | undefined);
  const hasStoreOverlay = Boolean(rawOverlayState?.node || rawOverlayState?.edges);
  const hasPassiveStoreOverlay = hasStoreOverlay && !rawOverlayState?.query;
  const storeReader = createTaskStoreOverlayReader(ctx, host, sig, () => {
    overlayGen += 1;
    if (tasks.length === 0) return;
    renderAll();
  });

  const principalsOf = (t: TaskRow): ResolvedTaskPrincipals =>
    currentPrincipals.get(t.id) ?? resolveTaskPrincipals(t, storeReader.readOverlay(t.id));

  const currentFilterState = (): TaskFilterState => ({
    tab: latchedTab,
    scope: route.scope,
    status: route.status,
    filter: route.filter,
    q: route.q,
  });

  const win = doc.defaultView;
  const inTasksSig = signal(isTasksViewParam(initRawParams));
  const hasFilterSig = signal(hasActiveTaskViewFilter(currentFilterState()));
  const hasTaskSig = signal(Boolean(route.task));
  const activeTabSig = signal<TaskTab>(latchedTab);
  const searchVersion = signal(0);
  const bumpSearchVersion = (): void => { searchVersion.value = searchVersion.peek() + 1; };
  const peekStateSpaces = (): readonly unknown[] | undefined => {
    const sp = (ctx.state as { readonly spaces?: { readonly value: readonly unknown[]; readonly peek?: () => readonly unknown[] } }).spaces;
    return sp?.peek ? sp.peek() : sp?.value;
  };
  const isMobileSig = signal(Boolean(win && win.innerWidth < MOBILE_TASK_BP_PX));
  const syncMobileFlag = (): void => {
    if (!win) return;
    const m = win.innerWidth < MOBILE_TASK_BP_PX;
    if (isMobileSig.peek() !== m) isMobileSig.value = m;
  };
  if (win) {
    win.addEventListener('resize', () => {
      if (!inTasksSig.peek()) return;
      syncMobileFlag();
      stickyBoard.measure();
    }, { signal: sig });
  }

  const shell = mkEl('div', 'imp-tasks-shell');
  shell.setAttribute('data-view', 'tasks');
  if (!inTasksSig.peek()) shell.dataset['paneHidden'] = 'true';
  root.replaceChildren(shell);

  const mainCol = mkEl('div', 'imp-tasks-main');

  // Filter bar: hidden backing state in workbench.shell (page-scoped omnibox owns the UI); inline when standalone.
  const filterBar = mkEl('div', 'imp-tasks-filter-bar');
  filterBar.hidden = true;

  const soloTabs = mkEl('div', 'imp-tasks-solo-tabs');
  soloTabs.setAttribute('role', 'tablist');
  soloTabs.setAttribute('aria-label', 'Tasks views');
  const soloTabBtns: Record<TaskTab, HTMLButtonElement> = {
    pipeline: doc.createElement('button'),
    explore: doc.createElement('button'),
  };
  const soloTabKbds: Array<{ readonly btn: HTMLButtonElement; readonly label: string; readonly cmd: string; readonly kbd: ImpKbd }> = [];
  for (const [id, label] of [['pipeline', 'Pipeline'], ['explore', 'Explore']] as const) {
    const btn = soloTabBtns[id];
    btn.type = 'button';
    btn.className = 'imp-tasks-solo-tab';
    btn.setAttribute('role', 'tab');
    btn.dataset['tabId'] = id;
    const lbl = mkEl('span', '', label);
    const kbd = doc.createElement('imp-kbd') as ImpKbd;
    kbd.className = 'imp-tasks-kbd';
    btn.append(lbl, kbd);
    soloTabKbds.push({ btn, label, cmd: `tasks.tab.${id}`, kbd });
    btn.addEventListener('click', () => setTab(id), { signal: sig });
    soloTabs.append(btn);
  }
  const syncSoloTabKbds = (): void => {
    const ke = host?.keyEngine;
    for (const { btn, label, cmd, kbd } of soloTabKbds) {
      const chord = ke?.chordsFor(cmd)[0] ?? '';
      if (kbd.chord !== chord) kbd.chord = chord;
      if (kbd.hidden !== !chord) kbd.hidden = !chord;
      const next = chord && ke ? `${label} (${ke.formatChord(chord)})` : label;
      if (btn.title !== next) btn.title = next;
    }
  };
  syncSoloTabKbds();
  doc.addEventListener('imp-workbench-keymap', syncSoloTabKbds, { signal: sig });

  const filterBox = doc.createElement('imp-filter-box') as ImpFilterBox;
  filterBox.id = `imp-tasks-filter-${++tasksFilterSeq}`;
  filterBox.className = 'imp-tasks-filter';
  filterBox.size = 'sm';
  filterBox.placeholder = 'Filter tasks, reason:, area:, owner:';
  filterBox.setAttribute('aria-label', 'Filter tasks');

  const newBtn = createBtnEl(doc, '+ New Task', {
    variant: 'primary',
    className: 'imp-tasks-new-btn',
    onClick: () => openCreateDialog(),
  });
  filterBar.append(soloTabs, filterBox, newBtn);

  const topbar = createTasksTopbarSync({
    wrap: shell,
    bar: filterBar,
    addBtn: newBtn,
    soloTabs,
    filterBox,
    signal: sig,
    isActive: () => hasFilterSig.peek() || filterBox.value.trim().length > 0,
    onAdd: () => openCreateDialog(),
    onTabChange: (tab) => setTab(tab),
  });

  const cancelSearchDebounce = (): void => {
    if (searchDebounce) {
      clearTimeout(searchDebounce);
      searchDebounce = null;
    }
  };
  const scheduleSearchUpdate = (nextQ: string): void => {
    cancelSearchDebounce();
    if (nextQ === '') {
      if (route.q !== '') applyFilterState({ ...currentFilterState(), q: '' }, { replace: true });
      return;
    }
    searchDebounce = setTimeout(() => {
      searchDebounce = null;
      if (route.q !== nextQ) applyFilterState({ ...currentFilterState(), q: nextQ }, { replace: true });
    }, 150);
  };
  filterBox.addEventListener('imp-input', (ev) => {
    const d = (ev as CustomEvent<FilterBoxQueryDetail>).detail;
    scheduleSearchUpdate(typeof d?.value === 'string' ? d.value : filterBox.value);
  }, { signal: sig });
  filterBox.addEventListener('imp-toggle', (ev) => {
    const d = (ev as CustomEvent<FilterBoxToggleDetail>).detail;
    if (!d?.id) return;
    const pendingQ = searchDebounce !== null ? filterBox.value : route.q;
    cancelSearchDebounce();
    applyFilterState(applyTaskFilterShortcutToggle({ ...currentFilterState(), q: pendingQ }, d.id, Boolean(d.active)), { replace: true });
  }, { signal: sig });
  filterBox.addEventListener('imp-clear', () => clearAllFilters(false), { signal: sig });

  // Passive `pointerdown` prefetch on standalone and shell Explore/Pipeline tabs for warm frame-0 switches.
  const onLazyTabPointerDown = (ev: Event): void => {
    if (!inTasksSig.peek()) return;
    const btn = (ev.target instanceof Element ? ev.target : null)?.closest?.('button[data-tab-id]') as HTMLElement | null | undefined;
    const tid = btn?.dataset['tabId'];
    if (tid === 'explore') void ensureExploreMod(false);
    else if (tid === 'pipeline') void ensurePipelineMod().catch(() => null);
  };
  soloTabBtns.explore.addEventListener('pointerdown', () => { void ensureExploreMod(false); }, { passive: true, signal: sig });
  soloTabBtns.pipeline.addEventListener('pointerdown', () => { void ensurePipelineMod().catch(() => null); }, { passive: true, signal: sig });
  doc.addEventListener('pointerdown', onLazyTabPointerDown, { passive: true, signal: sig });

  const scrollEl = mkEl('div', 'imp-tasks-scroll', undefined, 'scroll');
  scrollEl.addEventListener('scroll', () => {
    const ch = scrollEl.clientHeight;
    if ((inTasksSig.peek() && (typeof ch !== 'number' || ch > 0)) || (!route.task && typeof ch !== 'number')) {
      lastKnownScrollTop = scrollEl.scrollTop ?? 0;
    }
    prefetcher.cancelDwell('pointer');
  }, { passive: true, signal: sig });
  const bannerBox = mkEl('div', 'imp-tasks-banner');
  const contentEl = mkEl('div', 'imp-tasks-content');
  scrollEl.append(bannerBox, contentEl);
  mainCol.append(filterBar, scrollEl);

  const headerHandlers = new WeakMap<HTMLElement, () => void>();
  const stickyBoard: StickySectionsHandle = attachStickySections(scrollEl, { signal: sig, observeResize: false });
  let stickyMeasureRaf = 0;
  const cancelStickyMeasure = (): void => {
    if (stickyMeasureRaf && win?.cancelAnimationFrame) win.cancelAnimationFrame(stickyMeasureRaf);
    stickyMeasureRaf = 0;
  };
  const schedStickyMeasure = (): void => {
    if (stickyMeasureRaf || sig.aborted || !inTasksSig.peek()) return;
    if (win?.requestAnimationFrame) {
      stickyMeasureRaf = win.requestAnimationFrame(() => {
        stickyMeasureRaf = 0;
        if (!sig.aborted && inTasksSig.peek()) stickyBoard.measure();
      });
    } else {
      stickyBoard.measure();
    }
  };
  const hasStickyNode = (el: HTMLElement): boolean =>
    el.dataset['impStickySection'] !== undefined
    || el.dataset['impStickyHead'] !== undefined
    || el.querySelector('[data-imp-sticky-section], [data-imp-sticky-head]') !== null;
  sig.addEventListener('abort', cancelStickyMeasure, { once: true });
  const virtHost = createTasksVirtualHost({
    scroller: scrollEl,
    signal: sig,
    isActive: () => inTasksSig.peek(),
    onMount: (el) => {
      flushTaskMarkdown(el);
      if (inBodyRender) return;
      syncSelectionIn(el);
      if (hasStickyNode(el)) schedStickyMeasure();
    },
    onUnmount: (el) => {
      if (inBodyRender) {
        if (!el.parentElement) {
          for (const age of el.querySelectorAll<HTMLElement>('.imp-tasks-age')) ageMap.delete(age);
        }
        return;
      }
      const evictEl = (node: HTMLElement): void => {
        const tid = node.dataset['taskId'];
        if (tid) {
          prefetcher.cancelDwell('pointer', tid);
          if (cursorKey !== `task:${tid}`) prefetcher.cancelDwell('focus', tid);
        }
        const cid = elCardCacheId.get(node);
        if (cid && cardCache.get(cid)?.el === node) cardCache.delete(cid);
        const aid = elApprovalCacheId.get(node);
        if (aid && approvalCardCache.get(aid)?.el === node) approvalCardCache.delete(aid);
        const sid = elShellCacheId.get(node);
        if (sid && shellCache.get(sid) === node) shellCache.delete(sid);
      };
      evictEl(el);
      for (const ch of el.querySelectorAll<HTMLElement>('[data-nav-key]')) evictEl(ch);
      for (const age of el.querySelectorAll<HTMLElement>('.imp-tasks-age')) ageMap.delete(age);
      if (el.dataset['impStickySection'] !== undefined || el.dataset['impStickyHead'] !== undefined) {
        schedStickyMeasure();
      }
    },
    onReveal: () => {
      cancelStickyMeasure();
      stickyBoard.measure();
      flushPendingDeepLink();
      syncNeedsYouHint();
    },
    onWidthChange: schedStickyMeasure,
  });
  const pinNavKey = (key: string | null): void => {
    const path = key ? navByKey.get(key)?.path : undefined;
    if (path && path.length > 0) {
      const last = path[path.length - 1]!;
      virtHost.setPinned(last[0], last[1]);
    } else {
      virtHost.setPinned(null, null);
    }
  };
  const canPrefetchTask = (id: string): boolean =>
    !pendingTaskPatches.has(id) && !hasUnackedTaskCreate(peekTasksOutbox(outboxState), id);
  const prefetcher = createTasksDetailPrefetcher({
    client, signal: sig, ...(host?.signal ? { hostSignal: host.signal } : {}),
    ...(host?.prefetch ? { prefetch: host.prefetch } : {}),
    doc, el: shell, sync: syncSig, getCache,
    getScope: (cache, storeId) => getScope(storeId, cache),
    getActiveTaskId: () => route.task,
    getRowMeta: (id) => {
      const row = currentTaskIndex.get(id);
      return row ? { version: row.version, patchedAtGen: localTaskPatches.get(id)?.clientGen ?? 0 } : null;
    },
    getLinkedThreadId: (id) => {
      const row = currentTaskIndex.get(id);
      return row ? resolveTaskDiscussionThreadId(row) : null;
    },
    canFetchTask: canPrefetchTask,
    isDisabled: () => !inTasksSig.peek() || host?.getSetting?.('plugins.tasks.enabled') === false,
  });
  const yieldNav = (keep = route.task): void => prefetcher.yieldToNavigation(keep ? { keepKey: keep } : undefined);
  function syncNeedsYouHint(): void {
    if (!host?.setIdleWarmHint || sig.aborted) return;
    if (!boardInitialized || latchedTab !== 'pipeline' || (!hasLoadedData && !pipelineCtrl?.getData())) {
      host.setIdleWarmHint('needs_you', null);
      return;
    }
    const top = visibleNeedsYouTaskIds.find((id) => id && id !== route.task && canPrefetchTask(id));
    host.setIdleWarmHint('needs_you', top ? taskDetailUrl(top, syncSig?.peek().storeId) : null);
  }
  const passiveLo = { passive: true, signal: sig };
  const pfIdOf = (t: EventTarget | null | undefined): string => resolveTaskPrefetchTarget(t ?? null, contentEl);
  const cancelLeave = (ev: Event, src: 'pointer' | 'focus'): EventTarget | null => {
    const rel = (ev as { relatedTarget?: EventTarget | null }).relatedTarget ?? null;
    const id = pfIdOf(ev.target);
    if (id && pfIdOf(rel) !== id) prefetcher.cancelDwell(src, id);
    return rel;
  };
  contentEl.addEventListener('pointerover', (ev) => {
    if ((ev as Partial<PointerEvent>).pointerType !== 'touch') prefetcher.dwell(pfIdOf(ev.target), 'pointer');
  }, passiveLo);
  contentEl.addEventListener('pointerout', (ev) => { cancelLeave(ev, 'pointer'); }, passiveLo);
  contentEl.addEventListener('pointerleave', () => prefetcher.cancelDwell('pointer'), passiveLo);
  contentEl.addEventListener('pointerdown', (ev) => {
    const pe = ev as Partial<PointerEvent>;
    if (pe.isPrimary === false || (pe.button !== undefined && pe.button !== 0) || pe.metaKey || pe.ctrlKey || pe.shiftKey || pe.altKey) return;
    const id = pfIdOf(ev.target);
    if (id) prefetcher.prefetchNow(id); else prefetcher.cancelDwell('pointer');
  }, passiveLo);
  contentEl.addEventListener('focusin', (ev) => {
    prefetcher.dwell(pfIdOf(ev.target), 'focus');
    if (!virtHost.hasSections()) return;
    const t = ev.target instanceof HTMLElement ? ev.target : null;
    const nav = t?.closest?.('[data-nav-key]') as HTMLElement | null | undefined;
    pinNavKey(nav?.dataset['navKey'] ?? null);
  }, passiveLo);
  contentEl.addEventListener('focusout', (ev) => {
    const rel = cancelLeave(ev, 'focus');
    if (!virtHost.hasSections()) return;
    if (rel instanceof HTMLElement && contentEl.contains(rel)) return;
    virtHost.setPinned(null, null);
  }, passiveLo);
  contentEl.addEventListener('toggle', () => {
    if (!virtHost.hasSections()) return;
    virtHost.remeasure();
  }, { capture: true, signal: sig });

  const inlineDrawerHost = mkEl('aside', 'imp-tasks-inline-drawer');
  inlineDrawerHost.hidden = true;

  // Create-task dialog
  const createDlg = doc.createElement('imp-dialog') as ImpDialog;
  createDlg.title = 'New Task';
  createDlg.size = 'md';
  const createForm = mkEl('form', 'imp-tasks-create-form');
  const makeField = (label: string, inputEl: HTMLElement): HTMLElement => {
    const isSelect = inputEl.tagName === 'IMP-SELECT';
    const wrap = doc.createElement(isSelect ? 'div' : 'label');
    wrap.className = 'imp-tasks-field';
    const lbl = mkEl('span', 'imp-tasks-field-label', label);
    if (isSelect) {
      inputEl.setAttribute('aria-label', label);
      lbl.addEventListener('click', () => inputEl.focus(), { signal: sig });
    }
    wrap.append(lbl, inputEl);
    return wrap;
  };
  const mkTextInput = (placeholder: string, required = false): HTMLInputElement => {
    const el = mkEl('input', 'imp-tasks-input');
    el.type = 'text';
    el.placeholder = placeholder;
    if (required) el.required = true;
    return el;
  };
  const titleInput = mkTextInput('Task title…', true);
  const summaryInput = mkEl('textarea', 'imp-tasks-textarea');
  summaryInput.rows = 3;
  summaryInput.placeholder = 'Optional summary or acceptance context…';
  const prioInput = doc.createElement('imp-select') as ImpSelect;
  prioInput.className = 'imp-tasks-select';
  prioInput.size = 'sm';
  prioInput.placeholder = 'P2';
  prioInput.options = TASK_PRIORITY_OPTIONS;
  prioInput.value = '2';
  const areaInput = mkTextInput('e.g. ui, store, tasks');
  const parentInput = mkTextInput('Optional parent task ID');
  const dependsInput = mkTextInput('Optional comma-separated prerequisite IDs');
  createForm.noValidate = true;

  const createError = mkEl('div', 'imp-tasks-inline-error');
  createError.setAttribute('role', 'alert');
  createError.hidden = true;
  let creating = false;
  const setCreateError = (msg: string): void => {
    createError.textContent = msg;
    createError.hidden = msg.length === 0;
  };
  const createActions = mkEl('div', 'imp-tasks-dialog-actions');
  const cancelCreateBtn = createBtnEl(doc, 'Cancel', {
    variant: 'ghost',
    onClick: () => { if (!creating) createDlg.close('programmatic'); },
  });
  const submitCreateBtn = createBtnEl(doc, 'Create Task', {
    variant: 'primary',
    onClick: () => createForm.requestSubmit(),
  });
  createActions.append(cancelCreateBtn, submitCreateBtn);
  const setCreateBusy = (next: boolean): void => {
    creating = next;
    createDlg.loading = next;
    createDlg.dismissible = !next;
    submitCreateBtn.loading = next;
    submitCreateBtn.disabled = next;
    cancelCreateBtn.disabled = next;
  };
  createForm.append(
    makeField('Title', titleInput),
    makeField('Summary', summaryInput),
    makeField('Priority', prioInput),
    makeField('Area tag', areaInput),
    makeField('Parent ID', parentInput),
    makeField('Depends on', dependsInput),
    createError,
    createActions,
  );
  titleInput.addEventListener('input', () => {
    if (!createError.hidden && titleInput.value.trim()) setCreateError('');
  }, { signal: sig });
  const onCreateInputKeyDown = (ev: KeyboardEvent): void => {
    if (ev.key === 'Enter' && !isImeComposing(ev) && !ev.shiftKey && !ev.metaKey && !ev.ctrlKey && !ev.altKey) {
      ev.preventDefault();
      createForm.requestSubmit();
    }
  };
  for (const inp of [titleInput, areaInput, parentInput, dependsInput]) {
    inp.addEventListener('keydown', onCreateInputKeyDown, { signal: sig });
  }
  createForm.addEventListener('submit', (ev) => {
    ev.preventDefault();
    if (creating || sig.aborted) return;
    const title = titleInput.value.trim();
    if (!title) {
      setCreateError('Please enter a task title.');
      titleInput.focus();
      return;
    }
    setCreateError('');
    setCreateBusy(true);
    void (async () => {
      let createdId = '';
      let createdRes: Awaited<ReturnType<typeof submitTaskCreate>> | null = null;
      const g = storeGen;
      try {
        const summaryVal = summaryInput.value.replace(/\r\n?/g, '\n').trim();
        const areaVal = areaInput.value.trim().replace(/^area:/i, '').trim();
        const deps = dependsInput.value.split(',').map((s) => s.trim()).filter(Boolean);
        const rawPrioStr = String(prioInput.value ?? '').trim();
        const rawPrio = rawPrioStr === '' ? NaN : Number(rawPrioStr);
        const priority = Number.isInteger(rawPrio) && rawPrio >= 0 && rawPrio <= 4 ? rawPrio : 2;
        const parentVal = parentInput.value.trim();
        const storeId = getStoreId();
        const res = await submitTaskCreate({
          client,
          outbox: outboxState,
          input: {
            title,
            priority,
            ...(summaryVal ? { summary: summaryVal } : {}),
            ...(areaVal ? { tags: [`area:${areaVal}`] } : {}),
            ...(parentVal ? { parent_id: parentVal } : {}),
            ...(deps.length > 0 ? { depends_on: deps } : {}),
          },
          ...(storeId !== undefined ? { storeId } : {}),
          signal: sig,
        });
        if (sig.aborted) return;
        createdId = res.taskId ?? '';
        createdRes = res;
        createDlg.close('programmatic');
      } catch (err: unknown) {
        if (err instanceof TaskApiError && err.status === 401) {
          clearTasksMemoryCache(client, 'auth', getCache());
        }
        if (!sig.aborted) setCreateError(err instanceof Error ? err.message : String(err));
        return;
      } finally {
        setCreateBusy(false);
      }
      if (createdRes?.queued) {
        if (createdId) recentCreatedIds.add(createdId);
        reproject();
        const createdSnap = createdId ? tasks.find((r) => r.id === createdId) : undefined;
        watchQueuedOp(createdRes, null, {
          errorTitle: 'Could not create task',
          isLive: () => isLiveGen(g),
          onAcked: () => {
            invalidateTasksClientEtags(client);
            if (createdSnap && !baseTasks.some((r) => r.id === createdSnap.id)) {
              baseTasks = [createdSnap, ...baseTasks];
              reproject();
            }
            void reloadFresh().finally(() => {
              if (createdId && recentCreatedIds.delete(createdId) && !sig.aborted && latchedTab === 'pipeline' && inTasksSig.peek()) {
                renderAll();
              }
            });
          },
          onConflict: () => {
            if (createdId) recentCreatedIds.delete(createdId);
            void reloadFresh();
          },
        });
        if (!sig.aborted && createdId) openTaskDrawer(createdId, `task:${createdId}`);
        return;
      }
      if (createdId) recentCreatedIds.add(createdId);
      notifyOwnMutation();
      await load(false, { trailing: true, bypassEtag: true });
      if (createdId) recentCreatedIds.delete(createdId);
      if (!sig.aborted && createdId) openTaskDrawer(createdId, `task:${createdId}`);
    })();
  }, { signal: sig });
  createDlg.append(createForm);
  shell.append(mainCol, inlineDrawerHost, createDlg);

  function openCreateDialog(prefillParentId?: string): void {
    if (creating || sig.aborted) return;
    titleInput.value = '';
    summaryInput.value = '';
    prioInput.value = '2';
    const sc = route.scope.trim();
    areaInput.value = sc.startsWith('area:')
      ? sc.slice(5)
      : (latchedTab !== 'pipeline' && sc && !sc.includes(':') ? sc : '');
    const foc = route.focus;
    const validParentFocus = foc && !isBatchFocus(foc) && !isPipelineDrawerFocus(foc) && !foc.startsWith('thread:') && !foc.startsWith('chain:') && !foc.startsWith('standalone') ? foc : '';
    parentInput.value = prefillParentId ?? validParentFocus;
    dependsInput.value = '';
    setCreateError('');
    setCreateBusy(false);
    createDlg.show();
    titleInput.focus({ preventScroll: true });
  }

  function navigateRoute(args: Record<string, unknown>, replace = false): void {
    if (host?.navigate) {
      host.navigate(args, { replace });
    } else {
      void ctx.dispatch('workbench.navigate', { ...args, ...(replace ? { replace: true } : {}) });
    }
  }

  function navigatePatch(patch: Partial<Record<keyof TasksBoardRouteParams, string>> & Record<string, string | undefined>, replace = false): void {
    navigateRoute({ view: 'tasks', ...patch }, replace);
  }

  function snapshotDrawerOrigin(key: string | null): void {
    const curTop = scrollEl.scrollTop ?? 0;
    const isVisible = (scrollEl.clientHeight ?? 0) > 0;
    if (isVisible || curTop > 0) lastKnownScrollTop = curTop;
    if (!route.task || drawerReturnScrollTop === null) {
      drawerReturnScrollTop = isVisible || curTop > 0 ? curTop : lastKnownScrollTop;
    }
    if (key) {
      drawerReturnKey = key;
      cursorKey = key;
    }
  }

  function lookupBoardSeedRow(taskId: string): {
    readonly row: TaskRow;
    readonly byId: ReadonlyMap<string, TaskRow>;
    readonly patchedAtGen: number;
  } | null {
    const row = baseTasks.find((t) => t.id === taskId);
    if (!row) return null;
    const byId = buildTaskIndex(baseTasks);
    const patchedAtGen = localTaskPatches.get(taskId)?.clientGen ?? 0;
    return { row, byId, patchedAtGen };
  }

  function openTaskDrawer(taskId: string, triggerKey?: string, storeId?: string): void {
    prefetcher.yieldToNavigation({ keepKey: taskId });
    const seed = lookupBoardSeedRow(taskId);
    const primScope = getScope();
    if (seed && (seed.row.storeId || 'default') === (storeId || primScope.storeId || 'default')) {
      seedTaskDetailFromRow(client, primScope, seed.row, seed.byId, seed.patchedAtGen);
    }
    lastLocalOpenedTask = taskId;
    pendingDeepLinkTask = null;
    snapshotDrawerOrigin(triggerKey ?? cursorKey ?? `task:${taskId}`);
    const patch: Record<string, string> = { task: taskId };
    if (latchedTab === 'pipeline') {
      patch['tab'] = 'pipeline';
      if (route.window) patch['window'] = route.window;
      if (route.stage) patch['stage'] = route.stage;
    }
    if (storeId && storeId !== 'default') patch['store_id'] = storeId;
    else if (ctx.params.peek()['store_id']) patch['store_id'] = '';
    navigatePatch(patch as Partial<Record<keyof TasksBoardRouteParams, string>>);
  }

  function closeTaskDrawer(): void {
    if (!route.task) return;
    const patch: Record<string, string> = { task: '' };
    if (ctx.params.peek()['store_id']) patch['store_id'] = '';
    navigatePatch(patch as Partial<Record<keyof TasksBoardRouteParams, string>>);
  }

  function restoreAfterDrawerClose(): void {
    const savedTop = drawerReturnScrollTop;
    const savedKey = drawerReturnKey;
    drawerReturnScrollTop = null;
    drawerReturnKey = null;
    if (savedKey) cursorKey = savedKey;
    const apply = (): void => {
      if (sig.aborted || route.task) return;
      if (savedTop !== null && scrollEl.scrollTop !== savedTop) {
        scrollEl.scrollTop = savedTop;
      }
      if (virtHost.hasSections()) {
        if (savedTop !== null) virtHost.noteScrollTop(savedTop);
        virtHost.sync(false);
      }
      if (savedKey) {
        let el = contentEl.querySelector<HTMLElement>(`[data-nav-key="${escAttr(savedKey)}"]`);
        if (!el && virtHost.hasSections() && !virtHost.isHidden()) {
          el = scrollToNavKey(savedKey, 'nearest');
        }
        syncSelectionAndCursor();
        if (el && !isTaskNodeHidden(el, contentEl)) {
          el.focus({ preventScroll: true });
        }
      }
    };
    apply();
    if (typeof win?.requestAnimationFrame === 'function') {
      win.requestAnimationFrame(() => apply());
    }
  }

  function applyFilterState(
    next: TaskFilterState,
    opts: { readonly replace?: boolean; readonly collapse?: boolean; readonly clearFocus?: boolean } = {},
  ): void {
    const prevMode = fetchModeKey(latchedTab, route);
    const prevTab = latchedTab;
    const patch: Partial<Record<keyof TasksBoardRouteParams, string>> = {};
    if (next.tab !== prevTab) {
      userPickedTab = true;
      tabLatched = true;
      latchedTab = next.tab;
      lastExplicitParamTab = next.tab;
      patch.tab = next.tab;
    }
    if (next.scope !== route.scope) patch.scope = next.scope;
    if (next.status !== route.status) patch.status = next.status || 'all';
    if (next.filter !== route.filter) patch.filter = next.filter;
    if (next.q !== route.q) patch.q = next.q;
    if (opts.clearFocus && route.focus) patch.focus = '';
    route = {
      ...route,
      ...(patch.tab !== undefined ? { tab: next.tab } : {}),
      ...(patch.focus !== undefined ? { focus: '' } : {}),
      scope: next.scope,
      status: next.status,
      filter: next.filter,
      q: next.q,
    };
    saveTabFilter(next.tab, { scope: next.scope, status: next.status, filter: next.filter, q: next.q });
    const nextMode = fetchModeKey(latchedTab, route);
    yieldNav();
    batch(() => {
      if (opts.collapse) topbar.reset();
      if (prevMode !== nextMode) void load(false);
      else if (latchedTab === 'pipeline') pipelineCtrl?.syncNeedsYou();
      if (Object.keys(patch).length > 0) navigatePatch(patch, opts.replace ?? false);
      renderAll();
    });
  }

  function clearAllFilters(collapse: boolean): void {
    if (latchedTab === 'pipeline') {
      clearPipelineFilters(collapse);
      return;
    }
    cancelSearchDebounce();
    lastSyncedQ = '';
    if (filterBox.value !== '') filterBox.value = '';
    saveTabFilter(latchedTab, EMPTY_SAVED_FILTER);
    applyFilterState(
      { tab: latchedTab, scope: '', status: '', filter: '', q: '' },
      { replace: true, collapse, clearFocus: isBatchFocus(route.focus) },
    );
  }

  function setTab(tab: TaskTab): void {
    if (tab === latchedTab && route.tab === tab) {
      userPickedTab = true;
      tabLatched = true;
      return;
    }
    cancelSearchDebounce();
    saveTabFilter(latchedTab, filterOfRoute(route));
    const saved = tab === latchedTab ? filterOfRoute(route) : loadTabFilter(tab);
    const prevMode = fetchModeKey(latchedTab, route);
    const dropFocus = Boolean(route.focus) && (
      (tab === 'explore' && isPipelineDrawerFocus(route.focus))
      || (tab === 'pipeline' && !isPipelineDrawerFocus(route.focus))
    );
    const dropPipelineParams = latchedTab === 'pipeline' && tab !== 'pipeline';
    const dropExploreParams = latchedTab === 'explore' && tab !== 'explore';
    if (latchedTab === 'explore') {
      lastExploreLens = route.lens ?? '';
      lastExploreHorizon = route.horizon ?? '';
    }
    userPickedTab = true;
    tabLatched = true;
    latchedTab = tab;
    lastExplicitParamTab = tab;
    const patch: Partial<Record<keyof TasksBoardRouteParams, string>> = { tab };
    if (saved.scope !== route.scope) patch.scope = saved.scope;
    if (saved.status !== route.status) patch.status = saved.status || 'all';
    if (saved.filter !== route.filter) patch.filter = saved.filter;
    if (saved.q !== route.q) patch.q = saved.q;
    if (dropFocus) patch.focus = '';
    if (dropPipelineParams) {
      if (route.stage) patch.stage = '';
      if (route.section) patch.section = '';
    }
    if (dropExploreParams) {
      if (route.lens) patch.lens = '';
      if (route.horizon) patch.horizon = '';
    }
    const restoreExploreLens = tab === 'explore' ? lastExploreLens : '';
    const restoreExploreHorizon = tab === 'explore' ? lastExploreHorizon : '';
    if (tab === 'explore') {
      if (restoreExploreLens && restoreExploreLens !== (route.lens ?? '')) patch.lens = restoreExploreLens;
      if (restoreExploreHorizon && restoreExploreHorizon !== (route.horizon ?? '')) patch.horizon = restoreExploreHorizon;
    }
    const { stage: _st, section: _sec, lens: _ln, horizon: _hz, ...strippedRoute } = route;
    const keepPipeline = !dropPipelineParams;
    const keepExplore = !dropExploreParams;
    route = {
      ...strippedRoute,
      ...(keepPipeline && route.stage ? { stage: route.stage } : {}),
      ...(keepPipeline && route.section ? { section: route.section } : {}),
      ...(keepExplore && route.lens ? { lens: route.lens } : {}),
      ...(keepExplore && route.horizon ? { horizon: route.horizon } : {}),
      ...(restoreExploreLens ? { lens: restoreExploreLens } : {}),
      ...(restoreExploreHorizon ? { horizon: restoreExploreHorizon } : {}),
      tab,
      ...saved,
      ...(dropFocus ? { focus: '' } : {}),
    };
    if (filterBox.value !== route.q) {
      lastSyncedQ = route.q;
      filterBox.value = route.q;
    }
    cursorKey = null;
    virtHost.setPinned(null, null);
    if (dropFocus) pendingDeepLinkFocus = null;
    yieldNav();
    batch(() => {
      if (prevMode !== fetchModeKey(latchedTab, route)) void load(false);
      navigatePatch(patch);
      renderAll();
    });
  }

  function setExploreLens(nextLens: TasksExploreLens): void {
    const clean: TasksExploreLens | '' = nextLens === 'map' ? '' : nextLens;
    if ((route.lens ?? '') === clean) return;
    const { lens: _old, ...restRoute } = route;
    route = { ...restRoute, ...(clean ? { lens: clean } : {}) };
    lastExploreLens = clean;
    navigatePatch({ lens: clean }, true);
    renderAll();
  }

  function setExploreHorizon(nextHorizon: TasksExploreHorizon): void {
    const prevMode = fetchModeKey(latchedTab, route);
    const ft = parseTaskFilterTokens(route.filter);
    const nextFilter = ft.completed && nextHorizon !== 'all'
      ? serializeTaskFilterTokens({ ...ft, completed: false })
      : route.filter;
    const clean: TasksExploreHorizon | '' = nextHorizon === 'now' ? '' : nextHorizon;
    const patch: Partial<Record<keyof TasksBoardRouteParams, string>> = { horizon: clean };
    if (nextFilter !== route.filter) patch.filter = nextFilter;
    const { horizon: _old, ...restRoute } = route;
    route = { ...restRoute, filter: nextFilter, ...(clean ? { horizon: clean } : {}) };
    lastExploreHorizon = clean;
    saveTabFilter('explore', filterOfRoute(route));
    yieldNav();
    batch(() => {
      if (prevMode !== fetchModeKey(latchedTab, route)) void load(false);
      navigatePatch(patch, true);
      renderAll();
    });
  }

  function clearExploreFocus(): void {
    if (!route.focus) return;
    pendingDeepLinkFocus = null;
    route = { ...route, focus: '' };
    navigatePatch({ focus: '' }, true);
    renderAll();
  }

  function focusInExplore(focusId: string): void {
    saveTabFilter(latchedTab, filterOfRoute(route));
    const saved = latchedTab === 'explore' ? filterOfRoute(route) : loadTabFilter('explore');
    const prevMode = fetchModeKey(latchedTab, route);
    const clearMobileTask = isMobileSig.peek() && Boolean(route.task);
    userPickedTab = true;
    tabLatched = true;
    latchedTab = 'explore';
    lastExplicitParamTab = 'explore';
    pendingDeepLinkFocus = focusId || null;
    const patch: Partial<Record<keyof TasksBoardRouteParams, string>> = {
      tab: 'explore',
      focus: focusId,
      ...(clearMobileTask ? { task: '' } : {}),
    };
    if (saved.scope !== route.scope) patch.scope = saved.scope;
    if (saved.status !== route.status) patch.status = saved.status || 'all';
    if (saved.filter !== route.filter) patch.filter = saved.filter;
    if (saved.q !== route.q) patch.q = saved.q;
    route = {
      ...route,
      tab: 'explore',
      focus: focusId,
      ...(clearMobileTask ? { task: '' } : {}),
      ...saved,
    };
    yieldNav();
    batch(() => {
      if (prevMode !== fetchModeKey(latchedTab, route)) void load(false);
      else void maybeLoadSupplementalFocus();
      navigatePatch(patch);
      renderAll();
    });
  }

  function syncInlineDrawer(): void {
    const wbShell = shell.closest('[data-widget="workbench.shell"]');
    const hasShellDetailSlot = Boolean(wbShell?.querySelector('[data-widget-slot="tasks.detail"]'));
    const useInline = Boolean(route.task)
      && (host?.forceInlineDetail === true || (!hasShellDetailSlot && !hasMountedDetailWidget()));
    if (!useInline) {
      if (inlineDrawerHandle) {
        inlineDrawerHandle.dispose();
        inlineDrawerHandle = null;
        inlineDrawerTaskId = '';
      }
      if (!inlineDrawerHost.hidden) inlineDrawerHost.hidden = true;
      return;
    }
    if (inlineDrawerHost.hidden) inlineDrawerHost.hidden = false;
    if (!inlineDrawerHandle) {
      inlineDrawerTaskId = route.task;
      inlineDrawerHandle = mountTasksDetail(inlineDrawerHost, ctx, host, {
        isStandaloneDrawer: true,
        onClose: closeTaskDrawer,
      });
    } else if (inlineDrawerTaskId !== route.task) {
      inlineDrawerTaskId = route.task;
      void inlineDrawerHandle.refresh();
    }
  }

  interface BoardOptimisticHandle {
    readonly commit: (res: unknown, queued: boolean) => void;
    readonly rollback: () => void;
    readonly settle?: () => void;
  }

  interface BoardMutationOpts extends Partial<TaskMutMeta> {
    readonly closeDecide?: boolean;
    readonly clearDraft?: boolean;
    readonly desc?: string;
    readonly oneWay?: boolean;
    readonly onOptimistic?: (token: number) => BoardOptimisticHandle | null;
    readonly onSuccessLocal?: (res: unknown) => void;
  }

  function findNeedsYouCard(itemKey: string): HTMLElement | null {
    const ny = contentEl.querySelector<HTMLElement>('[data-part="needs-you"]');
    return (ny ?? contentEl).querySelector<HTMLElement>(`[data-nav-key="${escAttr(itemKey)}"]`);
  }

  const getNudgeUntil = (id: string, now = Date.now()): number | null => taskNudgeCooldownUntil(nudgeAtById.get(id), now);

  function syncCardBusy(card: HTMLElement, itemKey: string): void {
    const active = inFlightBoardActions.get(itemKey)?.action ?? null;
    const busy = active !== null;
    if (busy) {
      if (card.dataset['busy'] !== 'true') card.dataset['busy'] = 'true';
    } else if (card.dataset['busy'] !== undefined) {
      delete card.dataset['busy'];
    }
    const tid = card.dataset['taskId'];
    for (const btn of card.querySelectorAll<ImpButton>('imp-button[data-board-action]')) {
      const ba = btn.dataset['boardAction'];
      if (ba === NUDGE_ACTION) {
        if (btn.loading) btn.loading = false;
        syncNudgeBtn(btn, tid ? getNudgeUntil(tid) : null, busy);
        continue;
      }
      const isSelf = busy && ba === active;
      if (Boolean(btn.loading) !== isSelf) btn.loading = isSelf;
      const wantDisabled = busy && !isSelf;
      if (Boolean(btn.disabled) !== wantDisabled) btn.disabled = wantDisabled;
    }
    for (const inp of card.querySelectorAll<HTMLInputElement>('input[data-board-input]')) {
      if (inp.disabled !== busy) inp.disabled = busy;
    }
  }

  function syncCardBusyByKey(itemKey: string): void {
    for (const card of contentEl.querySelectorAll<HTMLElement>(`[data-nav-key="${escAttr(itemKey)}"]`)) {
      syncCardBusy(card, itemKey);
    }
  }

  function syncNudgeBtns(): void {
    const now = Date.now();
    for (const btn of contentEl.querySelectorAll<ImpButton>(`imp-button[data-action="${NUDGE_ACTION}"]`)) {
      const card = btn.closest<HTMLElement>('[data-task-id]');
      const tid = card?.dataset['taskId'];
      if (tid) syncNudgeBtn(btn, getNudgeUntil(tid, now), inFlightBoardActions.has(card.dataset['navKey'] ?? ''), now);
    }
  }

  function armNudgeTimer(): void {
    if (nudgeTimer) { clearTimeout(nudgeTimer); nudgeTimer = null; }
    if (nudgeAtById.size === 0 || sig.aborted) return;
    const now = Date.now();
    let next = Infinity;
    for (const at of nudgeAtById.values()) {
      const u = taskNudgeCooldownUntil(at, now);
      if (u !== null && u < next) next = u;
    }
    if (next < Infinity) {
      nudgeTimer = setTimeout(() => { nudgeTimer = null; if (!sig.aborted) { syncNudgeBtns(); armNudgeTimer(); } }, Math.max(50, next - now + 25));
    }
  }

  function syncCardDecidePanel(card: HTMLElement, itemKey: string): boolean {
    const actions = card.querySelector<HTMLElement>('.imp-tasks-card-actions');
    const build = actions ? decidePanelBuilders.get(actions) : undefined;
    if (!actions || !build) return false;
    const wantOpen = openDecideKeys.has(itemKey);
    const trigger = actions.querySelector<HTMLElement>('[data-action="decide"]');
    setExp(trigger, wantOpen);
    const existing = actions.querySelector<HTMLElement>('[data-part="decide-panel"]');
    if (wantOpen && !existing) {
      const panel = build();
      panel.dataset['part'] = 'decide-panel';
      actions.append(panel);
      syncCardBusy(card, itemKey);
    } else if (!wantOpen && existing) {
      const hadFocus = doc.activeElement instanceof HTMLElement && existing.contains(doc.activeElement);
      existing.remove();
      if (hadFocus && trigger) trigger.focus({ preventScroll: true });
    }
    return true;
  }

  function makeBoardActionBtn(
    itemKey: string,
    actionId: string,
    label: string,
    opts: Parameters<typeof createBtnEl>[2] = {},
  ): ImpButton {
    const active = inFlightBoardActions.get(itemKey)?.action ?? null;
    const isSelf = active !== null && active === actionId;
    const btn = createBtnEl(doc, label, {
      ...opts,
      action: opts.action ?? actionId,
      loading: isSelf,
      disabled: active !== null && !isSelf,
    });
    btn.dataset['boardAction'] = actionId;
    return btn;
  }

  function extractMutationVersion(res: unknown, fallback: number): number {
    if (!isRecord(res)) return fallback;
    const data = isRecord(res['data']) ? res['data'] : res;
    if (typeof data['node_version'] === 'number' && Number.isFinite(data['node_version'])) {
      return data['node_version'];
    }
    if (isRecord(data['task']) && typeof data['task']['version'] === 'number' && Number.isFinite(data['task']['version'])) {
      return data['task']['version'];
    }
    return fallback;
  }

  const reproject = (): void => {
    recomputeTasks();
    renderAll();
    if (latchedTab === 'pipeline') bumpSearchVersion();
  };
  const reloadFresh = (): Promise<void> => load(false, { trailing: true, bypassEtag: true });
  const isLiveGen = (g: number): boolean => !sig.aborted && storeGen === g;
  const finishMut = (): Promise<void> => { notifyOwnMutation(); return reloadFresh(); };

  function applyLocalTaskPatch(taskId: string, patch: (cur: TaskRow) => TaskRow): void {
    const idx = baseTasks.findIndex((r) => r.id === taskId);
    if (idx < 0) return;
    const nextRow = patch(baseTasks[idx]!);
    taskMutationGen += 1;
    const clientGen = recordTasksLocalRowPatch(client, getScope(), nextRow);
    localTaskPatches.set(taskId, { gen: taskMutationGen, clientGen, row: nextRow });
    if (localTaskPatches.size > 128) {
      const oldest = localTaskPatches.keys().next().value;
      if (oldest !== undefined) localTaskPatches.delete(oldest);
    }
    baseTasks = baseTasks.map((r, i) => (i === idx ? nextRow : r));
    reproject();
  }

  function removalScopeFor(navKey: string): HTMLElement | null {
    const part = navKey.startsWith('auto:') ? 'auto-handling' : 'needs-you';
    return contentEl.querySelector<HTMLElement>(`[data-part="${part}"]`);
  }

  function captureRemovalFocus(navKey: string): string | null {
    const active = doc.activeElement;
    if (!(active instanceof HTMLElement)) return null;
    const scope = removalScopeFor(navKey);
    const card = scope?.querySelector<HTMLElement>(`[data-nav-key="${escAttr(navKey)}"]`) ?? null;
    if (!card || !card.contains(active) || isTaskNodeHidden(card, contentEl)) return null;
    const keys = getNavigableKeys();
    const idx = keys.indexOf(navKey);
    if (idx < 0) return null;
    return keys[idx + 1] ?? keys[idx - 1] ?? null;
  }

  function restoreRemovalFocus(removedKey: string, fallbackKey: string | null): void {
    if (!fallbackKey) return;
    const scope = removalScopeFor(removedKey);
    if (scope?.querySelector(`[data-nav-key="${escAttr(removedKey)}"]`)) return;
    let target = contentEl.querySelector<HTMLElement>(`[data-nav-key="${escAttr(fallbackKey)}"]`);
    if (!target && virtHost.hasSections() && !virtHost.isHidden()) {
      target = scrollToNavKey(fallbackKey, 'nearest');
    }
    if (!target || isTaskNodeHidden(target, contentEl)) return;
    cursorKey = fallbackKey;
    pinNavKey(cursorKey);
    syncSelectionAndCursor();
    target.focus({ preventScroll: true });
  }

  function beginOptimisticTaskPatch(
    itemKey: string, taskId: string, token: number, patch: (cur: TaskRow, nextVersion: number) => TaskRow,
  ): BoardOptimisticHandle | null {
    const baseRow = baseTasks.find((r) => r.id === taskId);
    if (!baseRow) return null;
    const baseVer = baseRow.version;
    const fb = captureRemovalFocus(itemKey);
    taskMutationGen += 1;
    // Keep baseTasks and L1 detail cache at the server version until the write commits.
    pendingTaskPatches.set(taskId, { token, patch: (cur) => patch(cur, cur.version) });
    prefetcher.cancelDwell(undefined, taskId);
    reproject();
    restoreRemovalFocus(itemKey, fb);
    const drop = (): boolean => pendingTaskPatches.get(taskId)?.token === token && pendingTaskPatches.delete(taskId);
    return {
      commit: (res, queued) => {
        if (!drop()) return;
        if (queued) reproject();
        else applyLocalTaskPatch(taskId, (cur) => patch(cur, extractMutationVersion(res, cur.version + 1)));
      },
      rollback: () => { if (drop()) reproject(); },
      settle: () => {
        if (pendingTaskPatches.has(taskId)) return;
        const cur = baseTasks.find((r) => r.id === taskId);
        if (cur && cur.version === baseVer) applyLocalTaskPatch(taskId, (r) => patch(r, r.version + 1));
      },
    };
  }

  function beginOptimisticHide(map: Map<string, OptimisticHideEntry>, itemKey: string, id: string, token: number): BoardOptimisticHandle {
    const fb = captureRemovalFocus(itemKey);
    setBoundedHide(map, id, { pending: true, gen: ++taskMutationGen, token });
    reproject();
    restoreRemovalFocus(itemKey, fb);
    const drop = (): boolean => map.get(id)?.token === token && map.delete(id);
    return {
      commit: (_res, queued) => {
        if (map.get(id)?.token !== token) return;
        if (queued) { map.delete(id); reproject(); return; }
        invalidateTasksClientEtags(client);
        setBoundedHide(map, id, { pending: false, gen: ++taskMutationGen, token });
      },
      rollback: () => { if (drop()) reproject(); },
      settle: () => {
        if (map.has(id)) return;
        setBoundedHide(map, id, { pending: false, gen: ++taskMutationGen, token });
        reproject();
      },
    };
  }

  async function runBoardMutation(itemKey: string, actionId: string, fn: () => Promise<unknown>, opts: BoardMutationOpts = {}): Promise<void> {
    if (sig.aborted || inFlightBoardActions.has(itemKey)) return;
    if (opts.requireOnline && isOffline()) { warnOffline('complete this action', Boolean(opts.oneWay)); return; }
    const token = ++boardActionSeq, g = storeGen;
    inFlightBoardActions.set(itemKey, { action: actionId, token });
    errorMsg = null;
    const opt = opts.onOptimistic ? opts.onOptimistic(token) : null;
    if (!opt) { renderBanner(); syncCardBusyByKey(itemKey); }
    const wt = opts.pending ? boardToasts.open(opts.pending, opts.desc) : null;
    const clearOwn = (): boolean => {
      if (inFlightBoardActions.get(itemKey)?.token === token) inFlightBoardActions.delete(itemKey);
      return isLiveGen(g);
    };
    try {
      const res = await fn();
      if (!clearOwn()) { boardToasts.dismiss(wt); return; }
      if (opts.clearDraft) replyDrafts.delete(itemKey);
      if (opts.closeDecide) openDecideKeys.delete(itemKey);
      const card = findNeedsYouCard(itemKey);
      if (card && opts.closeDecide) { syncCardDecidePanel(card, itemKey); virtHost.remeasure(); }
      syncCardBusyByKey(itemKey);
      const queued = isQueuedTaskRes(res);
      opt?.commit(res, queued);
      if (queued) {
        watchQueuedOp(res, wt, {
          done: opts.done, desc: opts.desc, tone: opts.tone, errorTitle: opts.errorTitle,
          isLive: () => isLiveGen(g),
          onAcked: () => { invalidateTasksClientEtags(client); opt?.settle?.(); void reloadFresh(); },
          onConflict: () => { void reloadFresh(); },
        });
        return;
      }
      opts.onSuccessLocal?.(res);
      if (opts.done) {
        const cd = actionId === NUDGE_ACTION && readNudgeRes(res).cooldown;
        boardToasts.settle(wt, { title: cd ? 'Lead already pinged recently' : opts.done, ...(opts.desc ? { description: opts.desc } : {}), tone: cd ? 'neutral' : (opts.tone ?? 'ok'), durationMs: 3000 });
      } else boardToasts.dismiss(wt);
      await finishMut();
    } catch (err: unknown) {
      const info = readMutErr(err, wt, clearOwn);
      if (!info) return;
      if (info.status === 404 && opt && actionId !== NUDGE_ACTION) {
        opt.commit(undefined, false);
        boardToasts.settle(wt, { title: 'Already resolved', description: info.safe, tone: 'neutral', durationMs: 3500 });
        void reloadFresh();
        return;
      }
      errorMsg = info.msg;
      if (opt) opt.rollback();
      else { syncCardBusyByKey(itemKey); renderBanner(); }
      settleMutErr(wt, info.status, info.safe, opts.errorTitle);
      if (info.status === 409) void reloadFresh();
      else syncNeedsYouHint();
    }
  }

  const runBoardNudge = (itemKey: string, taskId: string, taskStoreId?: string): void => {
    if (!listNudgeEnabled || getNudgeUntil(taskId) !== null) return;
    let at = Date.now();
    const m = act('nudge', taskId, { patch: (r, v = r.version) => ({ ...r, version: v, last_nudged_at_ms: at }) });
    void runBoardMutation(itemKey, NUDGE_ACTION, async () => {
      const res = await nudgeTask(client, taskId, taskStoreId?.trim() || getStoreId(), sig);
      at = readNudgeRes(res).at ?? at;
      return res;
    }, { ...m, onOptimistic: (tk) => beginOptimisticTaskPatch(itemKey, taskId, tk, m.patch!) });
  };
  const makeBoardNudgeBtn = (itemKey: string, taskId: string, taskStoreId?: string): ImpButton => {
    const b = createNudgeBtn(doc, () => runBoardNudge(itemKey, taskId, taskStoreId));
    b.dataset['boardAction'] = NUDGE_ACTION;
    return b;
  };

  function markApprovalResolved(id: string): void {
    resolvedApprovalGen.set(id, ++approvalMutationGen);
    if (resolvedApprovalGen.size > 128) {
      const oldest = resolvedApprovalGen.keys().next().value;
      if (oldest !== undefined) resolvedApprovalGen.delete(oldest);
    }
  }

  function dismissApprovalLocal(id: string): void {
    const na = basePendingApprovals.filter((a) => a.id !== id);
    const ni = baseInboxItems.filter((ib) => ib.id !== id);
    if (na.length === basePendingApprovals.length && ni.length === baseInboxItems.length) return;
    basePendingApprovals = na; baseInboxItems = ni; reproject();
  }

  function emitSync(name: string, detail: Record<string, unknown>): void {
    if (sig.aborted || typeof CustomEvent !== 'function' || typeof doc.dispatchEvent !== 'function') return;
    doc.dispatchEvent(new CustomEvent(name, { detail: { ...detail, storeId: (getStoreId() ?? 'default').trim() || 'default', source: 'tasks' } }));
  }
  const dispatchTriageSync = (kind: 'pending' | 'resolved' | 'rollback' | 'reopened', id: string, action?: 'accept' | 'reject' | 'defer'): void =>
    emitSync(TASKS_TRIAGE_SYNC_EVENT, { kind, id, ...(action ? { action } : {}) });

  async function respondToApproval(ap: TaskPendingApproval, decision: TaskApprovalDecision, cardNavKey?: string): Promise<void> {
    if (sig.aborted || inFlightApprovalIds.has(ap.id)) return;
    if (isOffline()) { warnOffline('respond to access requests', true); return; }
    const token = ++boardActionSeq, g = storeGen;
    const navKey = cardNavKey ?? (ap.task_id ? `task:${ap.task_id}` : `inbox:${ap.id}`);
    const fb = captureRemovalFocus(navKey);
    const fmtTitle = (item: TaskPendingApproval, pending: boolean): string => {
      const clean = escapeApprovalText(taskApprovalSubject(item));
      const subj = clean.length > 64 ? `${clean.slice(0, 61)}\u2026` : clean;
      const ttl = formatTaskApprovalTtl(item.ttl_secs ?? ap.ttl_secs, isNetTaskApproval(item));
      const end = pending ? '\u2026' : '', allow = pending ? 'Allowing' : 'Allowed';
      return decision === 'deny' ? `${pending ? 'Denying' : 'Denied'} ${subj}${end}`
        : `${allow} ${subj} ${decision === 'allow_once' ? 'once' : `for ${ttl}`}${end}`;
    };
    inFlightApprovalIds.set(ap.id, token);
    errorMsg = null;
    reproject();
    restoreRemovalFocus(navKey, fb);
    const wt = boardToasts.open(fmtTitle(ap, true));
    const clearOwn = (): boolean => {
      if (inFlightApprovalIds.get(ap.id) === token) inFlightApprovalIds.delete(ap.id);
      return isLiveGen(g);
    };
    const settleResolved = (t: ToastOptions): void => {
      markApprovalResolved(ap.id);
      invalidateTasksClientEtags(client);
      dismissApprovalLocal(ap.id);
      boardToasts.settle(wt, t);
      emitSync(TASKS_TOOL_ACCESS_SYNC_EVENT, { kind: 'resolved', id: ap.id });
      void finishMut();
    };
    try {
      const raw = await postTaskJson(client, 'POST', `${TASKS_INBOX_PREFIX}/${encodeURIComponent(ap.id)}/respond`, { decision }, ap.storeId?.trim() || getStoreId(), sig);
      if (!clearOwn()) { boardToasts.dismiss(wt); return; }
      const resolved = parseTaskPendingApproval(isRecord(raw) ? raw['item'] : null) ?? ap;
      settleResolved({ title: fmtTitle(resolved, false), tone: decision === 'deny' ? 'neutral' : 'ok', durationMs: 3000 });
    } catch (err: unknown) {
      const info = readMutErr(err, wt, clearOwn);
      if (!info) return;
      if (info.status === 409 || info.status === 404) { settleResolved({ title: 'Already resolved', tone: 'neutral', durationMs: 2500 }); return; }
      if (resolvedApprovalGen.has(ap.id)) { boardToasts.dismiss(wt); reproject(); return; }
      const retryable = isRetryableTaskStatus(info.status);
      errorMsg = info.safe;
      reproject();
      boardToasts.settle(wt, {
        title: retryable ? 'Could not send approval' : 'Approval rejected',
        description: info.safe, tone: 'danger', durationMs: 5000,
        ...(retryable ? { action: { label: 'Retry', onAction: () => { if (storeGen === g) return respondToApproval(basePendingApprovals.find((a) => a.id === ap.id) ?? ap, decision, cardNavKey); return undefined; } } } : {}),
      });
    }
  }

  function makeStateCard(title: string, description: string, action?: HTMLElement): HTMLElement {
    const card = doc.createElement('imp-state-card') as ImpStateCard;
    card.className = 'imp-tasks-empty-state';
    card.kind = 'empty';
    card.title = title;
    card.description = description;
    if (action) card.append(action);
    return card;
  }

  function makeClearBtn(label = 'Clear filters'): HTMLElement {
    return createBtnEl(doc, label, { variant: 'secondary', onClick: () => clearAllFilters(true) });
  }

  function makeWorkstreamChip(rootId: string, rootTitle: string): HTMLElement {
    const btn = mkEl('button', 'imp-tasks-ws-chip');
    btn.dataset['workstreamRef'] = rootId;
    btn.textContent = normalizeTaskInlineMarkdown(rootTitle);
    btn.title = `Open ${rootTitle} in Explore`;
    btn.addEventListener('click', (ev) => {
      ev.stopPropagation();
      focusInExplore(rootId);
    });
    return btn;
  }

  function makePrereqChip(prereq: TaskPrereqEntry, prefix = 'depends on'): HTMLElement {
    if (!prereq.exists || prereq.deleted) {
      const stub = mkEl('span', 'imp-tasks-dep-stub', prereq.stub || (prereq.deleted ? `Deleted prereq (${prereq.id})` : `Prereq unavailable (${prereq.id})`));
      return stub;
    }
    return createBtnEl(doc, `${prefix} ${normalizeTaskInlineMarkdown(prereq.title || prereq.id)}`, {
      variant: 'outline',
      className: 'imp-tasks-dep-chip imp-tasks-md-btn',
      markdown: true,
      onClick: (ev) => {
        ev.stopPropagation();
        openTaskDrawer(prereq.id);
      },
    });
  }

  function renderBanner(): void {
    const summaryTruncated = Boolean(getEffectiveSummary()?.truncated);
    const hasCursor = nextCursorTs != null && nextCursorId != null;
    const isPartial = latchedTab !== 'pipeline' && (hasCursor || summaryTruncated || (totalTasks !== null && tasks.length < totalTasks));
    const hidePartial = !isPartial || (!hasLoadedData && loading) || (tasks.length === 0 && loading);
    const degKey = tasksMultiDegraded.map((d) => `${d.storeId}:${d.status}`).join(',');
    const bannerKey = errorMsg
      ? `E:${errorMsg}`
      : hidePartial
        ? `H:${degKey}`
        : `P:${tasks.length}:${totalTasks ?? ''}:${summaryTruncated ? 1 : 0}:${hasCursor ? 1 : 0}:${loading ? 1 : 0}:${olderOfflineUncached ? 1 : 0}:${degKey}`;
    if (bannerKey === lastBannerKey) return;
    lastBannerKey = bannerKey;
    bannerBox.replaceChildren();
    if (errorMsg) {
      bannerBox.className = 'imp-tasks-banner';
      bannerBox.hidden = false;
      const msg = mkEl('span', '', errorMsg);
      bannerBox.append(msg, createBtnEl(doc, 'Retry', { variant: 'ghost', onClick: () => void load(false) }));
      return;
    }
    const degBar = tasksMultiDegraded.length > 0 && tasksMultiMod
      ? tasksMultiMod.renderTasksDegradedBar(doc, tasksMultiDegraded)
      : null;
    if (hidePartial) {
      if (degBar) {
        bannerBox.className = '';
        bannerBox.hidden = false;
        bannerBox.append(degBar);
      } else {
        bannerBox.hidden = true;
      }
      return;
    }
    bannerBox.className = 'imp-tasks-banner is-info';
    bannerBox.hidden = false;
    if (degBar) bannerBox.append(degBar);
    const msg = doc.createElement('span');
    const totalSuffix = totalTasks !== null ? ` of ${totalTasks}` : '';
    const truncNote = summaryTruncated ? ' (summary truncated at 500+)' : '';
    msg.textContent = `Showing ${tasks.length}${totalSuffix} tasks${truncNote}`;
    bannerBox.append(msg);
    if (hasCursor) {
      if (olderOfflineUncached) {
        const note = mkEl('span', 'imp-tasks-stub', 'Older tasks unavailable offline');
        bannerBox.append(note);
      } else {
        bannerBox.append(createBtnEl(doc, 'Load more', { variant: 'outline', disabled: loading, onClick: () => void load(true) }));
      }
    }
  }

  function toggleDecidePanel(key: string): void {
    const opening = !openDecideKeys.has(key);
    if (opening) openDecideKeys.add(key);
    else openDecideKeys.delete(key);
    const card = findNeedsYouCard(key);
    if (!card || !syncCardDecidePanel(card, key)) {
      lastBodyKey = '';
      renderAll();
    } else {
      virtHost.remeasure();
    }
    if (opening) {
      const cur = card ?? findNeedsYouCard(key);
      cur?.querySelector<HTMLInputElement>('input')?.focus({ preventScroll: true });
    }
  }

  function makeInlineReplyForm(
    draftKey: string,
    placeholder: string,
    submitLabel: string,
    onSubmit: (val: string) => void,
  ): HTMLFormElement {
    const form = mkEl('form', 'imp-tasks-reply-form');
    const inp = doc.createElement('input');
    inp.type = 'text';
    inp.className = 'imp-tasks-input';
    inp.dataset['boardInput'] = 'true';
    inp.placeholder = placeholder;
    inp.setAttribute('aria-label', placeholder);
    inp.value = replyDrafts.get(draftKey) ?? '';
    inp.disabled = inFlightBoardActions.has(draftKey);
    inp.addEventListener('input', () => replyDrafts.set(draftKey, inp.value));
    form.addEventListener('submit', (ev) => {
      ev.preventDefault();
      if (inFlightBoardActions.has(draftKey)) return;
      const val = inp.value.trim();
      if (!val) return;
      replyDrafts.set(draftKey, val);
      onSubmit(val);
    });
    form.append(inp, makeBoardActionBtn(draftKey, 'reply', submitLabel, { variant: 'primary', onClick: () => form.requestSubmit() }));
    return form;
  }

  function resolveCardBlocker(
    t: TaskRow,
    fallbackPrereqs?: readonly TaskPrereqEntry[],
    viewer: string | undefined = getViewer(),
  ) {
    const allUnresolved = unresolvedPrereqsOf(t, currentTaskIndex);
    return resolveTaskBlocker(t, {
      unresolvedPrereqs: allUnresolved.length > 0 ? allUnresolved : (fallbackPrereqs ?? allUnresolved),
      byId: currentTaskIndex,
      viewerHandle: viewer,
      overlayBody: storeReader.readOverlay(t.id)?.body,
    });
  }

  function makeCardBlockerEl(blocker: NonNullable<ReturnType<typeof resolveTaskBlocker>>, hold?: WorkHoldState | null): HTMLElement {
    const el = mkEl('div', 'imp-tasks-card-blocker');
    el.setAttribute('data-category', blocker.category);
    if (hold) el.dataset['holdState'] = hold;
    el.setAttribute('data-tone', hold ? HOLD_META[hold][1] : blockerTone(blocker.category));
    el.title = blocker.summary;
    setTaskInlineMarkdown(el, blocker.summary, mdOpts);
    return el;
  }

  function appendDepsRow(card: HTMLElement, prereqs: readonly TaskPrereqEntry[], prefix?: string): void {
    if (prereqs.length === 0) return;
    const depsRow = mkEl('div', 'imp-tasks-deps-row');
    depsRow.setAttribute('aria-label', formatBlockedByTasks(prereqs.length));
    for (const p of prereqs.slice(0, 3)) depsRow.append(makePrereqChip(p, prefix));
    card.append(depsRow);
  }

  function renderNeedsYouTaskCard(entry: NeedsYouTaskEntry, viewer: string | undefined): HTMLElement {
    const reason = entry.reason;
    const att = entry.attention;
    const stallKind = att.stall_kind;
    const t = entry.task;
    const pr = principalsOf(t);
    const actor = t.decision?.requested_by && !pr.worker && !pr.reviewer ? t.decision.requested_by : pr.primary;
    const deferMs = getDeferMs();
    const deferDur = formatTaskCompactDuration(deferMs);
    const deferLabel = `Defer ${deferDur}`;
    const overlayBody = storeReader.readOverlay(t.id)?.body;
    const stallDiag = reason === 'stalled'
      ? resolveTaskStallDiagnosis(t, att, { deferMs, overlayBody })
      : null;
    const blocker = resolveCardBlocker(t, entry.unresolvedPrereqs, viewer);
    const useBlockerPrompt = !stallDiag && t.status === 'blocked' && blocker !== null && !t.decision?.question;
    const showBlockerLine = !stallDiag && blocker !== null && !useBlockerPrompt;
    const askText = useBlockerPrompt ? blocker.summary : att.ask;
    const askIsBlock = !useBlockerPrompt && hasTaskBlockMarkdown(askText);
    const decCard = reason === 'decision'
      ? resolveTaskDecisionCard({
        question: t.decision?.question,
        why_blocked: t.decision?.why_blocked,
        options: t.decision?.options,
        recommendation: t.decision?.recommendation,
        decider: t.decision?.decider,
        fallbackAsk: askText,
        fallbackWhyBlocked: t.blocked_reason || t.parked_reason || blocker?.summary,
      })
      : null;
    const showDecPacket = Boolean(decCard?.structured && !stallDiag);
    const cacheId = `ny:${t.storeId ?? ''}:${t.id}`;
    const attachedApprovals = entry.pendingApprovals ?? [];
    const approvalOnly = attachedApprovals.length > 0
      && isApprovalOnlyAttention(att)
      && !t.decision
      && t.status !== 'needs_decision';
    const approvalBusy = attachedApprovals.map((a) => inFlightApprovalIds.has(a.id));
    const cardKey: readonly unknown[] = [
      reason, t.version, t.title, t.status, t.priority, entry.parentTitle, entry.rootId, entry.rootTitle,
      t.storeId ?? '', t.storeLabel ?? '', Boolean(t.isShared), Boolean(t.cached), route.store ?? '',
      attachedApprovals, approvalOnly, approvalBusy, approvalOnly ? askText : '',
      entry.unblocksCount, entry.primaryArea, actor, t.decision?.id, t.decision?.options, t.decision?.resume_status,
      showDecPacket ? decCard : null,
      reason === 'triage' ? t.tags : null, t.waiting_on, Boolean(entry.sinceMs > 0),
      t.review, t.change, entry.unresolvedPrereqs, askIsBlock, stallKind ?? '',
      blocker?.category ?? '', blocker?.label ?? '', useBlockerPrompt, showBlockerLine,
      stallDiag, deferLabel, listNudgeEnabled,
      viewer ?? '', currentProfileSig, badgeKey(t.id),
    ];
    const cached = cardCache.get(cacheId);
    if (cached && sameTaskValue(cached.key, cardKey)) {
      if (cached.blockerEl && blocker) {
        if (cached.blockerEl.title !== blocker.summary) cached.blockerEl.title = blocker.summary;
        setTaskInlineMarkdown(cached.blockerEl, blocker.summary, mdOpts);
      }
      if (cached.subEl) {
        if (useBlockerPrompt && cached.subEl.title !== blocker.summary) cached.subEl.title = blocker.summary;
        setTaskRichMarkdown(cached.subEl, askText, mdOpts);
      }
      syncAge(cached.ageEl, entry.sinceMs);
      syncCardDecidePanel(cached.el, entry.key);
      syncCardBusy(cached.el, entry.key);
      saveCardCache(cacheId, cached);
      return cached.el;
    }
    if (approvalOnly) {
      const reused = reuseApprovalCard(cacheId, cardKey, entry.sinceMs);
      if (reused) return reused;
    }

    const card = mkEl('article', 'imp-tasks-card imp-tasks-attention-card');
    card.dataset['taskId'] = t.id;
    card.dataset['attentionReason'] = reason;
    if (stallDiag) card.dataset['stallTone'] = stallDiag.tone;
    card.dataset['navKey'] = entry.key;
    card.tabIndex = -1;
    card.addEventListener('click', (ev) => {
      if (isInteractiveDescendant(ev.target as Element | null, card)) return;
      openTaskDrawer(t.id, entry.key);
    });

    const top = mkEl('div', 'imp-tasks-card-top');
    const titleWrap = mkEl('div', 'imp-tasks-card-title-wrap');
    if (entry.parentTitle) {
      const crumb = mkEl('span', 'imp-tasks-card-parent');
      crumb.title = entry.parentTitle;
      setTaskInlineMarkdown(crumb, `${normalizeTaskInlineMarkdown(entry.parentTitle)} / `, mdOpts);
      titleWrap.append(crumb);
    }
    titleWrap.append(
      mkEl('span', 'imp-tasks-card-id', t.id),
      createTaskMarkdownTitleEl(doc, t.title, 'imp-tasks-card-title-btn', () => openTaskDrawer(t.id, entry.key), mdOpts),
    );

    const meta = mkEl('div', 'imp-tasks-badges');
    meta.append(
      createBadgeEl(doc, statusLabel(t.status), statusTone(t.status)),
      createBadgeEl(doc, `P${t.priority}`, priorityTone(t.priority), 'outline'),
    );
    const attOb = badgeFor(t.id);
    if (attOb) meta.append(createCommitBadgeEl(doc, attOb));
    if (stallDiag) {
      meta.append(createBadgeEl(doc, stallDiag.badgeLabel, stallDiag.tone, 'soft'));
      if (blocker?.category === 'dependency') {
        meta.append(createBadgeEl(doc, blocker.label, blockerTone(blocker.category), 'soft'));
      }
    } else if (blocker && (t.status !== 'blocked' || blocker.label !== 'Blocked')) {
      meta.append(createBadgeEl(doc, blocker.label, blockerTone(blocker.category), 'soft'));
    }
    if (entry.unblocksCount > 0) {
      const blast = createBadgeEl(doc, `unblocks ${entry.unblocksCount} task${entry.unblocksCount === 1 ? '' : 's'}`, 'warn');
      blast.dataset['part'] = 'blast-radius';
      meta.append(blast);
    }
    if (reason === 'review') {
      const ref = t.change?.pending_change ?? t.change?.submitted_change;
      if (ref) {
        const ds = t.change?.diff_stat;
        meta.append(createBadgeEl(doc, ds ? `${ref} +${ds.additions}/-${ds.deletions}` : ref, 'accent', 'outline'));
      }
      if (t.review) meta.append(createBadgeEl(doc, `r${t.review.round}`, 'info', 'outline'));
    } else if (reason === 'triage') {
      const origTag = t.tags.find((tg) => tg.toLowerCase().startsWith('origin:'));
      meta.append(createBadgeEl(doc, origTag ? origTag.slice(7) : 'intake', 'info', 'outline'));
    }
    if (entry.primaryArea) meta.append(createBadgeEl(doc, entry.primaryArea, 'neutral', 'outline'));
    const actorInStallBox = Boolean(
      actor
      && stallDiag?.actor
      && stallDiag.actorStatusText
      && stripAgentPrincipal(actor).toLowerCase() === stripAgentPrincipal(stallDiag.actor).toLowerCase(),
    );
    if (actor && !actorInStallBox) meta.append(createTaskPrincipalBadge(doc, actor, mdOpts, 'info', 'outline'));
    const dupRootChip = Boolean(
      entry.parentTitle
      && entry.rootTitle
      && entry.rootTitle.trim() === entry.parentTitle.trim(),
    );
    if (entry.rootId && entry.rootTitle && !dupRootChip) {
      meta.append(makeWorkstreamChip(entry.rootId, entry.rootTitle));
    }
    const ageEl = mkAge(meta, entry.sinceMs);
    tasksMultiMod?.attachTaskSpaceBadge(doc, meta, t, route.store);
    top.append(titleWrap, meta);
    card.append(top);

    let blockerEl: HTMLElement | null = null;
    if (showBlockerLine && blocker) {
      blockerEl = makeCardBlockerEl(blocker);
      card.append(blockerEl);
    }

    let subEl: HTMLElement | null = null;
    if (stallDiag) {
      card.append(renderTaskStallBox(doc, stallDiag, mdOpts));
    } else if (showDecPacket && decCard) {
      card.append(renderTaskDecisionPacket(doc, decCard, mdOpts));
    } else {
      subEl = mkEl('div', useBlockerPrompt
        ? 'imp-tasks-card-prompt is-clamped imp-tasks-card-blocker'
        : (askIsBlock ? 'imp-tasks-card-prompt' : 'imp-tasks-card-prompt is-clamped'));
      if (useBlockerPrompt) {
        subEl.setAttribute('data-category', blocker.category);
        subEl.setAttribute('data-tone', blockerTone(blocker.category));
        subEl.title = blocker.summary;
      }
      setTaskRichMarkdown(subEl, askText, mdOpts);
      if (!approvalOnly || askText !== att.ask) card.append(subEl);
    }

    appendDepsRow(card, entry.unresolvedPrereqs);

    for (const ap of attachedApprovals) {
      card.append(renderApprovalBlock(ap, { attached: true, showTaskLink: false, navKey: entry.key }));
    }

    if (approvalOnly) {
      saveApprovalCache(cacheId, { key: cardKey, el: card, ageEl });
      return card;
    }

    const itemKey = entry.key;
    const actions = mkEl('div', 'imp-tasks-card-actions');
    const row = mkEl('div', 'imp-tasks-options-row');
    const viewerWaits = viewerWaitTargetsOf(t, viewer);
    const rmWait = taskRmWait(viewerWaits);
    const clearStall = canClearTaskStall(t, stallKind);
    const runAct = (id: string, fn: () => Promise<unknown>, m: TaskMutMeta, extra?: BoardMutationOpts, optimistic = true): void => {
      const p = m.patch;
      void runBoardMutation(itemKey, id, fn, {
        ...m,
        ...(p ? (optimistic
          ? { onOptimistic: (tk) => beginOptimisticTaskPatch(itemKey, t.id, tk, p) }
          : { onSuccessLocal: (res) => applyLocalTaskPatch(t.id, (cur) => p(cur, extractMutationVersion(res, cur.version + 1))) }) : {}),
        ...extra,
      });
    };
    const runDefer = (): void => runAct('defer', () => deferTask(client, t, deferMs, t.storeId?.trim() || getStoreId(), sig, outboxState), act('defer', t.id, { ms: deferMs }), { closeDecide: true });

    if (stallDiag) {
      appendTaskStallActions(doc, row, stallDiag, {
        deferLabel, deferDuration: deferDur, disabled: false,
        onRetry: () => runAct('retry', () => updateTask(t.id, buildTaskRetryUpdate(t.version), t.storeId), act('retry', t.id, { clear: clearStall }), { closeDecide: true }, clearStall),
        onUnblock: () => runAct('unblock', () => updateTask(t.id, buildTaskUnblockUpdate(t.version), t.storeId), act('unblock', t.id, { clear: clearStall }), { closeDecide: true }, clearStall),
        onNudge: listNudgeEnabled ? () => runBoardNudge(itemKey, t.id, t.storeId) : undefined,
        onPark: () => runAct('park', () => patchTask(t, { status: 'blocked', blocked_kind: 'parked', add_tags: ['parked'] }), act('park', t.id, { clear: true }), { closeDecide: true }),
        onDefer: runDefer,
        onInspect: () => openTaskDrawer(t.id, itemKey),
      });
      for (const btn of row.querySelectorAll<ImpButton>('imp-button[data-action]')) {
        const a = btn.dataset['action'];
        if (a && a !== 'inspect') btn.dataset['boardAction'] = a;
      }
    } else {
      if (reason === 'decision') {
        const opts = decCard?.options ?? t.decision?.options ?? [];
        if (opts.length > 0) row.dataset['part'] = 'decision-options';
        for (const [optIdx, optText] of opts.entries()) {
          const isRec = decCard !== null && optIdx === decCard.recommendedIndex;
          const optBtn = makeBoardActionBtn(itemKey, `option:${optIdx}`, optText, {
            variant: decCard ? decisionOptionVariant(decCard, optIdx) : 'primary',
            className: 'imp-tasks-md-btn', markdown: true,
            ...(isRec ? { title: 'Recommended option' } : {}),
            onClick: () => { const sv = getSourceView(); runAct(`option:${optIdx}`, () => submitTaskDecisionOrUnblock(client, t, optText, t.storeId?.trim() || getStoreId(), sig, outboxState, sv), act('decide', t.id, { waits: viewerWaits }), { closeDecide: true }); },
          });
          if (isRec) optBtn.dataset['recommended'] = 'true';
          row.append(optBtn);
        }
        row.append(makeBoardActionBtn(itemKey, 'decide', 'Reply', {
          variant: opts.length > 0 ? 'secondary' : 'primary', title: 'Write a decision reply', onClick: () => toggleDecidePanel(itemKey),
        }));
      } else if (reason === 'review') {
        row.append(
          makeBoardActionBtn(itemKey, 'approve', 'Approve', {
            variant: 'primary',
            onClick: () => runAct('approve', () => patchTask(t, { verdict: 'approve' }), act('approve', t.id, { waits: viewerWaits }), { closeDecide: true }),
          }),
          makeBoardActionBtn(itemKey, 'decide', 'Request changes', { variant: 'secondary', title: 'Request changes with a note', onClick: () => toggleDecidePanel(itemKey) }),
        );
      } else {
        row.append(
          makeBoardActionBtn(itemKey, 'accept', 'Accept', {
            variant: 'primary',
            onClick: () => runAct('accept', () => patchTask(t, { remove_tags: ['triage'], ...rmWait }), act('accept', t.id, { waits: viewerWaits })),
          }),
          makeBoardActionBtn(itemKey, 'reject', 'Reject', {
            variant: 'danger',
            onClick: () => runAct('reject', () => patchTask(t, { status: 'archived', resolution: 'wontfix', remove_tags: ['triage'], ...rmWait }), act('reject', t.id, { waits: viewerWaits })),
          }),
        );
      }
      if (t.status === 'blocked' && listNudgeEnabled) row.append(makeBoardNudgeBtn(itemKey, t.id, t.storeId));
      row.append(makeBoardActionBtn(itemKey, 'defer', deferLabel, { variant: 'ghost', title: `Snooze from Needs You for ${deferDur}`, onClick: runDefer }));
    }
    actions.append(row);

    const hasDecidePanel = !stallDiag && reason !== 'triage';
    if (hasDecidePanel) {
      decidePanelBuilders.set(actions, () => {
        const isRev = reason === 'review';
        return makeInlineReplyForm(
          itemKey,
          isRev ? 'Request changes note…' : 'Write decision reply…',
          isRev ? 'Request changes' : 'Send',
          (val) => {
            const sv = getSourceView();
            runAct('reply',
              () => isRev ? patchTask(t, { verdict: 'changes', reply: val, ...(sv ? { source_view: sv } : {}) }) : submitTaskDecisionOrUnblock(client, t, val, t.storeId?.trim() || getStoreId(), sig, outboxState, sv),
              act(isRev ? 'changes' : 'reply', t.id, { waits: viewerWaits }),
              { closeDecide: true, clearDraft: true });
          },
        );
      });
    }
    card.append(actions);
    if (hasDecidePanel) syncCardDecidePanel(card, itemKey);
    syncCardBusy(card, itemKey);
    saveCardCache(cacheId, { key: cardKey, el: card, subEl, blockerEl, ageEl });
    return card;
  }

  function renderProposalCard(p: TaskProposal): HTMLElement {
    const propKey = `proposal:${p.storeId ?? ''}:${p.id}`;
    const cacheId = `pr:${p.storeId ?? ''}:${p.id}`;
    const cardKey: readonly unknown[] = [p, badgeKey(p.id), currentProfileSig, route.store ?? ''];
    const cached = cardCache.get(cacheId);
    if (cached && sameTaskValue(cached.key, cardKey)) {
      syncAge(cached.ageEl, p.updated_at);
      syncCardBusy(cached.el, propKey);
      saveCardCache(cacheId, cached);
      return cached.el;
    }
    const card = mkEl('article', 'imp-tasks-card imp-tasks-proposal-card imp-tasks-attention-card');
    card.dataset['proposalId'] = p.id;
    card.dataset['attentionReason'] = 'triage';
    card.dataset['navKey'] = propKey;
    card.tabIndex = -1;

    const top = mkEl('div', 'imp-tasks-card-top');
    const title = mkEl('div', 'imp-tasks-proposal-title');
    setTaskInlineMarkdown(title, p.title, mdOpts);
    const meta = mkEl('div', 'imp-tasks-badges');
    meta.append(createBadgeEl(doc, 'proposal', 'info'));
    if (p.area) meta.append(createBadgeEl(doc, p.area, 'neutral', 'outline'));
    if (p.rule) meta.append(createBadgeEl(doc, p.rule, 'neutral', 'outline'));
    const propOb = badgeFor(p.id);
    if (propOb) meta.append(createCommitBadgeEl(doc, propOb));
    const ageEl = mkAge(meta, p.updated_at);
    tasksMultiMod?.attachTaskSpaceBadge(doc, meta, p, route.store);
    top.append(title, meta);
    card.append(top);

    if (p.members.length > 0) {
      const chips = mkEl('div', 'imp-tasks-chip-row');
      for (const m of p.members) {
        if (m.exists) {
          chips.append(createBtnEl(doc, m.title || m.id, {
            variant: 'outline',
            className: 'imp-tasks-md-btn',
            markdown: true,
            onClick: () => openTaskDrawer(m.id, `proposal:${p.id}`),
          }));
        } else {
          const stub = mkEl('span', 'imp-tasks-stub', `Missing (${m.id})`);
          chips.append(stub);
        }
      }
      card.append(chips);
    }

    const propDesc = shortToastLabel(p.title);
    const row = mkEl('div', 'imp-tasks-options-row');
    for (const [a, lbl, variant, ing, ed] of [
      ['accept', 'Accept', 'primary', 'Accepting', 'accepted'],
      ['dismiss', 'Dismiss', 'secondary', 'Dismissing', 'dismissed'],
      ['defer', 'Defer', 'ghost', 'Deferring', 'deferred'],
    ] as const) {
      row.append(makeBoardActionBtn(propKey, a, lbl, {
        variant,
        onClick: () => void runBoardMutation(propKey, a,
          () => resolveTaskProposal(client, p.id, a, p.storeId?.trim() || getStoreId(), undefined, sig, {
            expectedVersion: p.node_version, memberIds: p.member_ids, outbox: outboxState,
            ...(a === 'defer' ? { deferredUntilMs: Date.now() + getDeferMs() } : {}),
          }),
          {
            requireOnline: !hasOb,
            pending: `${ing} proposal\u2026`, done: `Proposal ${ed}`, errorTitle: `Could not ${a} proposal`,
            tone: a === 'accept' ? 'ok' : 'neutral', ...(propDesc ? { desc: propDesc } : {}),
            onOptimistic: (tk) => beginOptimisticHide(hiddenProposals, propKey, p.id, tk),
          }),
      }));
    }
    card.append(row);
    syncCardBusy(card, propKey);
    saveCardCache(cacheId, { key: cardKey, el: card, subEl: null, blockerEl: null, ageEl });
    return card;
  }

  function formatTriageLabel(raw: string): string {
    const clean = raw.trim().replace(/^health:/i, '');
    const lc = clean.toLowerCase();
    if (lc === 'health_finding') return 'Health check';
    if (lc === 'shift_left_ratchet') return 'Recurring defect';
    if (lc === 'pull_request') return 'Pull request';
    if (lc === 'change_list') return 'Inbound change';
    const words = clean.split(/[_-\s]+/).filter(Boolean);
    if (words.length === 0) return 'Intake';
    return words.map((w, i) => (i === 0 ? `${w.charAt(0).toUpperCase()}${w.slice(1)}` : w)).join(' ');
  }

  function escapeTriageMultiline(raw: string): string {
    return raw.split(/\r?\n/).map(escapeApprovalText).join('\n');
  }

  function toggleTriageExpand(id: string, restoreToggleFocus = false): void {
    if (expandedTriageIds.has(id)) expandedTriageIds.delete(id);
    else expandedTriageIds.add(id);
    renderAll();
    if (restoreToggleFocus) {
      const card = contentEl.querySelector<HTMLElement>(`[data-triage-id="${escAttr(id)}"]`);
      card?.querySelector<HTMLElement>('[data-part="triage-toggle"]')?.focus({ preventScroll: true });
    }
  }

  async function undoTriage(tr: TaskTriageItem, actionPath: string, expectedRevision: string, g: number): Promise<void> {
    if (!isLiveGen(g)) return;
    if (isOffline()) { warnOffline('undo triage'); return; }
    const desc = shortToastLabel(tr.context?.headline || tr.title);
    const wt = boardToasts.open('Undoing\u2026', desc || undefined);
    try {
      await postTaskJson(client, 'POST', actionPath, { action: 'reopen', expected_revision: expectedRevision }, tr.storeId?.trim() || getStoreId(), sig);
      if (!isLiveGen(g)) { boardToasts.dismiss(wt); return; }
      if (hiddenTriage.delete(tr.id)) reproject();
      dispatchTriageSync('reopened', tr.id);
      invalidateTasksClientEtags(client);
      boardToasts.settle(wt, { title: 'Restored to triage', ...(desc ? { description: desc } : {}), tone: 'ok', durationMs: 3000 });
      void finishMut();
    } catch (err: unknown) {
      const info = readMutErr(err, wt, () => isLiveGen(g));
      if (!info) return;
      errorMsg = info.safe;
      renderBanner();
      settleMutErr(wt, info.status, info.safe, 'Could not undo', 'Could not undo');
      if (info.status === 409) void reloadFresh();
    }
  }

  async function respondToTriage(tr: TaskTriageItem, actionPath: string, action: 'accept' | 'reject' | 'defer'): Promise<void> {
    if (sig.aborted || inFlightTriageTokens.has(tr.id)) return;
    if (isOffline()) { warnOffline('triage this item'); return; }
    const deferMs = getDeferMs(), deferLabel = formatTaskCompactDuration(deferMs);
    const token = ++boardActionSeq, g = storeGen;
    const desc = shortToastLabel(tr.context?.headline || tr.title);
    const isAcc = action === 'accept', isRej = action === 'reject';
    inFlightTriageTokens.set(tr.id, token);
    errorMsg = null;
    const hide = beginOptimisticHide(hiddenTriage, `triage:${tr.id}`, tr.id, token);
    dispatchTriageSync('pending', tr.id, action);
    const wt = boardToasts.open(isAcc ? 'Accepting \u2014 queuing task\u2026' : isRej ? 'Rejecting\u2026' : `Deferring for ${deferLabel}\u2026`, desc || undefined);
    const clearOwn = (): boolean => {
      if (inFlightTriageTokens.get(tr.id) === token) inFlightTriageTokens.delete(tr.id);
      return isLiveGen(g);
    };
    const commitHide = (): void => { expandedTriageIds.delete(tr.id); hide.commit(undefined, false); dispatchTriageSync('resolved', tr.id, action); };
    const dropHide = (): void => { if (hiddenTriage.get(tr.id)?.token === token) hiddenTriage.delete(tr.id); dispatchTriageSync('rollback', tr.id, action); };
    try {
      const res = await postTaskJson(client, 'POST', actionPath, {
        action,
        ...(tr.expected_revision ? { expected_revision: tr.expected_revision } : {}),
        ...(action === 'defer' ? { defer_until_ms: Date.now() + deferMs } : {}),
      }, tr.storeId?.trim() || getStoreId(), sig);
      if (!clearOwn()) { boardToasts.dismiss(wt); return; }
      commitHide();
      const reopenRev = extractTriageReopenRevision(res, actionPath);
      boardToasts.settle(wt, {
        title: isAcc ? 'Accepted \u2014 task queued' : isRej ? 'Rejected \u2014 closed' : `Deferred for ${deferLabel}`,
        ...(desc ? { description: desc } : {}),
        tone: isAcc ? 'ok' : 'neutral',
        durationMs: reopenRev ? 5000 : 3000,
        ...(reopenRev ? { undoLabel: 'Undo', undo: () => undoTriage(tr, actionPath, reopenRev, g) } : {}),
      });
      void finishMut();
    } catch (err: unknown) {
      const info = readMutErr(err, wt, clearOwn);
      if (!info) return;
      if (info.status === 409 || info.status === 404) {
        if (info.status === 404) {
          commitHide();
          boardToasts.settle(wt, { title: 'Already resolved', description: info.safe, tone: 'neutral', durationMs: 3500 });
        } else {
          dropHide(); recomputeTasks();
          settleMutErr(wt, 409, info.safe, undefined, 'Item changed \u2014 refreshing');
        }
        await finishMut();
        if (!isLiveGen(g)) return;
        errorMsg = info.safe;
        renderAll();
        return;
      }
      dropHide();
      errorMsg = info.safe;
      reproject();
      boardToasts.settle(wt, {
        title: `Could not ${action} item`, description: info.safe, tone: 'danger', durationMs: 5000,
        ...(isRetryableTaskStatus(info.status) ? { action: { label: 'Retry', onAction: () => { if (storeGen === g) void respondToTriage(baseTriageItems.find((it) => it.id === tr.id) ?? tr, actionPath, action); } } } : {}),
      });
    }
  }

  function makeTriageChipBtn(
    label: string,
    opts: { readonly title?: string; readonly variant?: 'task' | 'link' | 'more'; readonly onClick: () => void },
  ): HTMLButtonElement {
    const btn = mkEl('button', 'imp-tasks-triage-chip');
    if (opts.variant) btn.dataset['variant'] = opts.variant;
    if (opts.title) btn.title = opts.title;
    const pill = mkEl('span', 'imp-tasks-triage-chip-pill', label);
    btn.append(pill);
    btn.addEventListener('click', (ev) => {
      ev.stopPropagation();
      opts.onClick();
    });
    return btn;
  }

  function renderTriageCard(tr: TaskTriageItem): HTMLElement {
    const tc = tr.context ?? null;
    const navKey = tr.storeId ? `triage:${tr.storeId}:${tr.id}` : `triage:${tr.id}`;
    const expanded = expandedTriageIds.has(tr.id);
    const busy = inFlightTriageTokens.has(tr.id);
    const deferLabel = formatTaskCompactDuration(getDeferMs());
    const cacheId = `tr:${tr.storeId ?? ''}:${tr.id}`;
    const cardKey: readonly unknown[] = [tr, expanded, busy, deferLabel, currentProfileSig, route.store ?? ''];
    const cached = cardCache.get(cacheId);
    if (cached && sameTaskValue(cached.key, cardKey)) {
      syncAge(cached.ageEl, tr.updated_at);
      saveCardCache(cacheId, cached);
      return cached.el;
    }

    const setTriageText = (el: HTMLElement, text: string): void => {
      if (tr.trusted) setTaskInlineMarkdown(el, text, mdOpts);
      else el.textContent = escapeApprovalText(text);
    };
    const isAutomated = tr.trusted && Boolean(tc?.automated);
    const kindLabel = escapeApprovalText(tc?.kind_label || formatTriageLabel(tr.kind));
    const sourceLabel = escapeApprovalText(tc?.source_label || formatTriageLabel(tr.source));
    const ruleLabel = tc?.rule_label ? escapeApprovalText(tc.rule_label) : '';
    const ruleId = tc?.rule_id ? escapeApprovalText(tc.rule_id) : '';
    const headline = tc?.headline || tr.title;
    const rawSummary = tc ? (tc.summary ?? '') : (tr.ask !== tr.title ? tr.ask : '');
    const summary = rawSummary && rawSummary.trim() !== headline.trim() ? rawSummary : '';
    const findings = tc?.findings ?? [];
    const findingCount = Math.max(tc?.finding_count ?? 0, findings.length);
    const relatedTasks = tr.trusted ? (tc?.related_tasks ?? []) : [];
    const relatedLinks = tc?.related_links ?? [];
    const fileScopes = tc?.file_scopes ?? [];
    const safeUrl = isSafeTriageHttpsUrl(tr.url) ? tr.url.trim() : null;
    const scopeLabel = tc?.scope_label
      ? escapeApprovalText(tc.scope_label)
      : fileScopes.length > 0
        ? escapeApprovalText(fileScopes.length === 1 ? fileScopes[0]! : `${fileScopes[0]!} + ${fileScopes.length - 1} more`)
        : tr.areas.length > 0
          ? escapeApprovalText(tr.areas.slice(0, 2).join(', '))
          : '';
    const detailText = tc?.detail ?? (!tc && tr.ask !== tr.title ? tr.ask : null);
    const actionPath = tr.action_path && tr.action_path.startsWith('/api/') ? tr.action_path : null;
    const acceptHint = tc?.accept_hint || `Creates a P${tr.priority} task for this item.`;
    const rejectHint = tc?.reject_hint || 'Closes this item without creating a task.';
    const isShiftLeft = tr.kind.toLowerCase() === 'shift_left_ratchet';
    const hasDetails = findings.length > 0
      || Boolean(detailText)
      || Boolean(tc?.recommendation)
      || Boolean(tc?.downsides)
      || Boolean(tc?.source_description)
      || relatedTasks.length > 0
      || fileScopes.length > 0
      || Boolean(ruleId)
      || Boolean(tc?.accept_hint)
      || Boolean(tc?.reject_hint);
    const detailsId = `imp-triage-det-${tr.id.replace(/[^a-zA-Z0-9_-]/g, '_')}`;

    const card = mkEl('article', 'imp-tasks-card imp-tasks-attention-card imp-tasks-triage-card');
    card.dataset['triageId'] = tr.id;
    card.dataset['attentionReason'] = 'triage';
    card.dataset['navKey'] = navKey;
    card.dataset['expanded'] = expanded ? 'true' : 'false';
    if (busy) card.dataset['busy'] = 'true';
    card.tabIndex = -1;
    if (hasDetails) {
      card.addEventListener('click', (ev) => {
        const target = ev.target as Element | null;
        if (isInteractiveDescendant(target, card)) return;
        if (target?.closest?.('[data-part="triage-details"]')) return;
        const sel = win?.getSelection?.();
        if (sel && !sel.isCollapsed && String(sel).trim().length > 0) return;
        toggleTriageExpand(tr.id, false);
      });
    }

    // 1. Badges + age row
    const metaRow = mkEl('div', 'imp-tasks-triage-meta-row');
    const meta = mkEl('div', 'imp-tasks-badges');
    meta.append(createBadgeEl(doc, kindLabel, 'info'));
    if (tc?.blocks_landing === true) {
      meta.append(createBadgeEl(doc, 'Blocks landing', 'danger', 'outline'));
    } else if (tc?.blocks_landing === false) {
      meta.append(createBadgeEl(doc, 'Non-blocking', 'neutral', 'outline'));
    }
    if (!tr.trusted) {
      meta.append(createBadgeEl(doc, 'Untrusted', 'warn', 'outline'));
    } else if (!isAutomated) {
      meta.append(createBadgeEl(doc, 'Trusted', 'ok', 'outline'));
    }
    meta.append(createBadgeEl(doc, `P${tr.priority}`, priorityTone(tr.priority), 'outline'));
    if (tc?.re_triage_reason === 'defer_expired') {
      meta.append(createBadgeEl(doc, 'Snooze ended', 'info', 'outline'));
    } else if (tc?.re_triage_reason === 'revision_changed') {
      meta.append(createBadgeEl(doc, 'Updated', 'warn', 'outline'));
    } else if (tc?.re_triage_reason) {
      meta.append(createBadgeEl(doc, escapeApprovalText(formatTriageLabel(tc.re_triage_reason)), 'info', 'outline'));
    }
    const srcParts: string[] = [sourceLabel];
    if (ruleLabel && ruleLabel.toLowerCase() !== sourceLabel.toLowerCase()) srcParts.push(ruleLabel);
    if (ruleId && ruleId.length <= 14 && ruleId.toLowerCase() !== ruleLabel.toLowerCase()) srcParts.push(ruleId);
    if (!isAutomated && tr.author && tr.author.trim() !== tr.source.trim()) {
      srcParts.push(`by ${escapeApprovalText(tr.author.trim())}`);
    }
    metaRow.append(meta, mkEl('span', 'imp-tasks-triage-text', srcParts.join(' \u00b7 '), 'triage-source'));
    const ageEl = mkAge(metaRow, tr.updated_at, 'imp-tasks-age imp-tasks-triage-age');
    tasksMultiMod?.attachTaskSpaceBadge(doc, meta, tr, route.store);
    card.append(metaRow);

    // 2. Headline + compact summary ("What is this?")
    const headWrap = mkEl('div', 'imp-tasks-triage-head');
    const title = mkEl('div', 'imp-tasks-triage-headline', undefined, 'triage-headline');
    setTriageText(title, headline);
    headWrap.append(title);
    if (summary) {
      const sumEl = mkEl('p', 'imp-tasks-triage-summary', undefined, 'triage-summary');
      setTriageText(sumEl, summary);
      headWrap.append(sumEl);
    }
    card.append(headWrap);

    // 3. Plain-English impact ("Why does this matter?") + optional caveat
    if (tc?.why_it_matters) {
      const why = mkEl('div', 'imp-tasks-triage-why', undefined, 'triage-why');
      renderDecisionPacket(doc, {
        rows: [{ label: 'Why it matters:', text: tc.why_it_matters, exactDedup: true }],
      }, {
        host: why,
        part: 'triage-why',
        plainText: !tr.trusted,
        ...(tr.trusted
          ? { renderValue: (_s, el, text) => setTaskInlineMarkdown(el, text, mdOpts) }
          : { formatText: escapeApprovalText }),
      });
      if (!why.hidden) card.append(why);
    }
    if (tc?.caveat) {
      const caveat = mkEl('p', 'imp-tasks-triage-caveat', undefined, 'triage-caveat');
      const key = mkEl('span', 'imp-tasks-triage-key', 'Note: ');
      const body = mkEl('span', '', escapeApprovalText(tc.caveat));
      caveat.append(key, body);
      card.append(caveat);
    }

    // 4. Scope & clickable links ("What does this relate to?")
    const previewTasks = relatedTasks.filter((rt) => rt.exists).slice(0, 3);
    const hiddenTaskCount = relatedTasks.length - previewTasks.length;
    const hasChips = previewTasks.length > 0 || hiddenTaskCount > 0 || relatedLinks.length > 0 || Boolean(safeUrl);
    if (scopeLabel || hasChips) {
      const rel = mkEl('div', 'imp-tasks-triage-related', undefined, 'triage-related');
      const relLabel = mkEl('div', 'imp-tasks-triage-scope');
      const key = mkEl('span', 'imp-tasks-triage-key', scopeLabel ? 'Relates to: ' : 'Relates to');
      relLabel.append(key);
      if (scopeLabel) relLabel.append(doc.createTextNode(scopeLabel));
      rel.append(relLabel);

      if (hasChips) {
        const chips = mkEl('div', 'imp-tasks-triage-chips');
        for (const rt of previewTasks) {
          const safeId = escapeApprovalText(rt.id);
          const safeTitle = rt.title ? `${safeId} \u00b7 ${escapeApprovalText(rt.title)}` : safeId;
          const btn = makeTriageChipBtn(safeId, {
            variant: 'task',
            title: `Open ${safeTitle}`,
            onClick: () => openTaskDrawer(rt.id, navKey),
          });
          btn.dataset['taskLink'] = rt.id;
          chips.append(btn);
        }
        if (hiddenTaskCount > 0 && !expanded) {
          chips.append(makeTriageChipBtn(`+${hiddenTaskCount} more`, {
            variant: 'more',
            title: `Show all ${relatedTasks.length} related tasks`,
            onClick: () => toggleTriageExpand(tr.id, true),
          }));
        }
        for (const lk of relatedLinks) {
          const btn = makeTriageChipBtn(`${escapeApprovalText(lk.label)} \u2192`, {
            variant: 'link',
            title: `Open ${escapeApprovalText(lk.label)}`,
            onClick: () => navigateRoute({ ...lk.params, view: lk.view }),
          });
          btn.dataset['viewLink'] = lk.view;
          chips.append(btn);
        }
        if (safeUrl) {
          const link = mkEl('a', 'imp-tasks-ext-link imp-tasks-triage-chip');
          link.dataset['variant'] = 'link';
          link.setAttribute('href', safeUrl);
          link.setAttribute('target', '_blank');
          link.setAttribute('rel', 'noopener noreferrer');
          const pill = mkEl('span', 'imp-tasks-triage-chip-pill', 'Source \u2197');
          link.append(pill);
          chips.append(link);
        }
        rel.append(chips);
      }
      card.append(rel);
    }

    // 5. Inline expandable evidence & context drawer
    if (hasDetails) {
      const toggle = mkEl('button', 'imp-tasks-triage-toggle', undefined, 'triage-toggle');
      toggle.setAttribute('aria-expanded', expanded ? 'true' : 'false');
      toggle.setAttribute('aria-controls', detailsId);
      const chev = mkEl('span', 'imp-tasks-triage-chev');
      chev.setAttribute('aria-hidden', 'true');
      chev.textContent = expanded ? '\u25be' : '\u25b8';
      const lbl = doc.createElement('span');
      lbl.textContent = expanded
        ? 'Hide details'
        : findingCount > 1
          ? `Details (${findingCount} findings)`
          : 'Details & evidence';
      toggle.append(chev, lbl);
      toggle.addEventListener('click', (ev) => {
        ev.stopPropagation();
        toggleTriageExpand(tr.id, true);
      });
      card.append(toggle);
    }

    if (hasDetails && expanded) {
      const det = doc.createElement('div');
      det.id = detailsId;
      det.className = 'imp-tasks-triage-details';
      det.dataset['part'] = 'triage-details';
      const addSection = (heading: string): HTMLElement => {
        const sec = mkEl('div', 'imp-tasks-triage-sec');
        const h = mkEl('div', 'imp-tasks-triage-sec-label', heading);
        sec.append(h);
        det.append(sec);
        return sec;
      };

      if (findings.length > 0) {
        const heading = findingCount > findings.length
          ? `Showing ${findings.length} of ${findingCount} findings`
          : `Findings (${findings.length})`;
        const sec = addSection(heading);
        const uniqueLocs = new Set(findings.map((f) => f.location ?? '').filter(Boolean));
        const showLoc = uniqueLocs.size > 1 || (uniqueLocs.size === 1 && fileScopes.length !== 1);
        const list = mkEl('ul', 'imp-tasks-triage-findings');
        for (const f of findings) {
          const li = mkEl('li', 'imp-tasks-triage-finding');
          const sEl = mkEl('div', 'imp-tasks-triage-finding-sum');
          setTriageText(sEl, f.summary);
          li.append(sEl);
          if (showLoc && f.location) {
            const loc = mkEl('div', 'imp-tasks-triage-finding-meta', escapeApprovalText(f.location));
            li.append(loc);
          }
          if (f.detail) {
            const dEl = mkEl('div', 'imp-tasks-triage-finding-meta', escapeTriageMultiline(f.detail));
            li.append(dEl);
          }
          list.append(li);
        }
        sec.append(list);
      }

      if (detailText) {
        const sec = addSection(isAutomated ? 'Evidence' : 'Full description');
        if (tr.trusted && !isAutomated) {
          const prose = mkEl('div', 'imp-tasks-prose');
          setTaskRichMarkdown(prose, detailText, mdOpts);
          sec.append(prose);
        } else {
          const pre = mkEl('pre', 'imp-tasks-triage-evidence', escapeTriageMultiline(detailText));
          sec.append(pre);
        }
      }

      if (tc?.recommendation || tc?.downsides) {
        const triageRows: DecisionPacketRow[] = [];
        if (tc.recommendation) {
          triageRows.push({
            part: 'triage-recommendation',
            label: isShiftLeft ? 'Proposed guard' : 'Suggested fix',
            slot: 'triage:rec',
            text: tc.recommendation,
            exactDedup: true,
            valueClass: 'imp-tasks-triage-text',
          });
        }
        if (tc.downsides) {
          triageRows.push({
            part: 'triage-downsides',
            label: 'Downsides & trade-offs',
            slot: 'triage:downsides',
            text: tc.downsides,
            exactDedup: true,
            valueClass: 'imp-tasks-triage-text',
          });
        }
        const triPkt = mkEl('div', 'imp-tasks-triage-packet');
        renderDecisionPacket(doc, { rows: triageRows }, {
          host: triPkt,
          part: '',
          layout: 'stacked',
          plainText: !tr.trusted,
          ...(tr.trusted
            ? { renderValue: (_s, el, text) => setTaskInlineMarkdown(el, text, mdOpts) }
            : { formatText: escapeApprovalText }),
        });
        if (!triPkt.hidden) det.append(triPkt);
      }

      if (relatedTasks.length > 0) {
        const sec = addSection(`Related tasks (${relatedTasks.length})`);
        const list = mkEl('div', 'imp-tasks-triage-task-list');
        for (const rt of relatedTasks) {
          const safeId = escapeApprovalText(rt.id);
          if (!rt.exists) {
            const stub = mkEl('span', 'imp-tasks-stub', `Missing (${safeId})`);
            list.append(stub);
            continue;
          }
          const rowBtn = mkEl('button', 'imp-tasks-triage-task-row');
          rowBtn.dataset['taskLink'] = rt.id;
          const idEl = mkEl('span', 'imp-tasks-triage-task-id', safeId);
          const tEl = mkEl('span', 'imp-tasks-triage-task-title');
          if (rt.title) setTaskInlineMarkdown(tEl, rt.title, { allowLinks: false });
          else tEl.textContent = safeId;
          rowBtn.append(idEl, tEl);
          if (rt.status) {
            rowBtn.append(createBadgeEl(doc, statusLabel(rt.status), statusTone(rt.status), 'outline'));
          }
          rowBtn.addEventListener('click', (ev) => {
            ev.stopPropagation();
            openTaskDrawer(rt.id, navKey);
          });
          list.append(rowBtn);
        }
        sec.append(list);
      }

      const facts: Array<readonly [string, string]> = [];
      if (ruleId) facts.push(['Rule', ruleId]);
      if (tc?.severity) facts.push(['Severity', escapeApprovalText(tc.severity)]);
      if (tc?.occurrence) facts.push(['Occurrence', `#${tc.occurrence}`]);
      if (fileScopes.length > 0) facts.push([isShiftLeft ? 'Target paths' : 'Scope', fileScopes.map(escapeApprovalText).join(', ')]);
      if (tr.updated_at > 0) facts.push(['First seen', formatRelativeAge(tr.updated_at)]);
      if (tc?.last_seen_at && tc.last_seen_at > tr.updated_at + 60_000) {
        facts.push(['Last checked', formatRelativeAge(tc.last_seen_at)]);
      }
      if (tc?.source_description || facts.length > 0) {
        const sec = addSection(isAutomated ? 'About this check' : 'Source & scope');
        if (tc?.source_description) {
          const p = mkEl('p', 'imp-tasks-triage-text', escapeApprovalText(tc.source_description));
          sec.append(p);
        }
        if (facts.length > 0) {
          const dl = mkEl('dl', 'imp-tasks-triage-facts');
          for (const [k, v] of facts) {
            const dt = mkEl('dt', '', k);
            const dd = mkEl('dd', '', v);
            dl.append(dt, dd);
          }
          sec.append(dl);
        }
      }

      if (actionPath) {
        const sec = addSection('What each action does');
        const notes: Array<readonly [string, string]> = [
          ['Accept', escapeApprovalText(acceptHint)],
          ['Reject', escapeApprovalText(rejectHint)],
          [`Defer ${deferLabel}`, `Hides this card for ${deferLabel}, then brings it back if still open.`],
        ];
        for (const [k, v] of notes) {
          const p = mkEl('p', 'imp-tasks-triage-action-note');
          const ks = mkEl('span', 'imp-tasks-triage-key', `${k}: `);
          p.append(ks, doc.createTextNode(v));
          sec.append(p);
        }
      }

      card.append(det);
    }

    // 6. Per-card triage actions
    if (actionPath) {
      const triageActions = mkEl('div', 'imp-tasks-options-row imp-tasks-triage-actions');
      for (const [a, lbl, variant, title] of [
        ['accept', 'Accept', 'primary', escapeApprovalText(acceptHint)],
        ['reject', 'Reject', 'danger', escapeApprovalText(rejectHint)],
        ['defer', `Defer ${deferLabel}`, 'ghost', `Snooze for ${deferLabel}`],
      ] as const) {
        triageActions.append(createBtnEl(doc, lbl, { variant, disabled: busy, title, action: a, onClick: () => void respondToTriage(tr, actionPath, a) }));
      }
      card.append(triageActions);
    }
    saveCardCache(cacheId, { key: cardKey, el: card, subEl: null, blockerEl: null, ageEl });
    return card;
  }

  function renderApprovalBlock(
    ap: TaskPendingApproval,
    opts: { readonly attached: boolean; readonly showTaskLink: boolean; readonly navKey: string },
  ): HTMLElement {
    const isNet = isNetTaskApproval(ap);
    const busy = inFlightApprovalIds.has(ap.id);
    const box = mkEl('div', 'imp-tasks-approval');
    box.dataset['approvalId'] = ap.id;
    box.dataset['action'] = isNet ? 'net' : (ap.action ?? 'tool');
    box.dataset['attached'] = opts.attached ? 'true' : 'false';
    if (busy) box.dataset['busy'] = 'true';

    if (opts.attached) {
      const head = mkEl('div', 'imp-tasks-approval-head');
      const label = mkEl('span', 'imp-tasks-approval-label', isNet ? 'Network access' : 'Tool access');
      const agent = mkEl('span', 'imp-tasks-approval-agent', `@${escapeApprovalText(stripAgentPrincipal(ap.agent) || 'agent')}`, 'agent');
      head.append(label, agent);
      box.append(head);
    }

    const safeSubj = escapeApprovalText(taskApprovalSubject(ap));
    const canExpand = safeSubj.length > 48;
    const domainBtn = mkEl('button', 'imp-tasks-approval-domain', undefined, 'domain');
    domainBtn.dataset['expanded'] = 'false';
    domainBtn.setAttribute('aria-expanded', 'false');
    const domainText = mkEl('span', 'imp-tasks-approval-domain-text', safeSubj);
    domainBtn.append(domainText);
    domainBtn.title = safeSubj;
    domainBtn.disabled = !canExpand;
    if (canExpand) {
      domainBtn.addEventListener('click', (ev) => {
        ev.stopPropagation();
        const next = domainBtn.dataset['expanded'] !== 'true';
        domainBtn.dataset['expanded'] = next ? 'true' : 'false';
        domainBtn.setAttribute('aria-expanded', next ? 'true' : 'false');
      });
    }
    box.append(domainBtn);

    if (opts.showTaskLink && ap.task_id) {
      const tid = ap.task_id;
      const safeId = escapeApprovalText(tid);
      const label = ap.task_title ? `${safeId} \u00b7 ${escapeApprovalText(ap.task_title)}` : safeId;
      const taskBtn = mkEl('button', 'imp-tasks-approval-task', undefined, 'task-link');
      taskBtn.dataset['taskId'] = tid;
      taskBtn.textContent = label;
      taskBtn.title = `Open ${label}`;
      taskBtn.addEventListener('click', (ev) => {
        ev.stopPropagation();
        openTaskDrawer(tid, opts.navKey);
      });
      box.append(taskBtn);
    }

    const safeReason = escapeApprovalText(ap.reason);
    if (safeReason) {
      const reasonEl = mkEl('p', 'imp-tasks-approval-reason', safeReason, 'reason');
      box.append(reasonEl);
    }

    if (ap.command) {
      const cmdEl = mkEl('pre', 'imp-tasks-approval-cmd', escapeApprovalText(ap.command), 'command');
      box.append(cmdEl);
    }

    if (isNet && ap.tool?.toLowerCase() === 'run_shell_command') {
      const noteEl = mkEl('p', 'imp-tasks-approval-note', TASKS_SHELL_NET_SCOPE_NOTE, 'scope-note');
      box.append(noteEl);
    }

    const ttlLabel = formatTaskApprovalTtl(ap.ttl_secs, isNet);
    const row = mkEl('div', 'imp-tasks-approval-actions', undefined, 'actions');
    for (const [dec, lbl, variant, title, aria] of [
      ['allow_once', 'Allow once', 'primary', '', ''],
      ['allow_session', `Allow ${ttlLabel}`, 'secondary', `Allow for session (${ttlLabel})`, `Allow session (${ttlLabel})`],
      ['deny', 'Deny', 'danger', '', ''],
    ] as const) {
      const b = createBtnEl(doc, lbl, { variant, size: 'md', disabled: busy, ...(title ? { title } : {}), onClick: () => void respondToApproval(ap, dec, opts.navKey) });
      b.dataset['decision'] = dec;
      if (aria) b.setAttribute('aria-label', aria);
      row.append(b);
    }
    box.append(row);
    return box;
  }

  function reuseApprovalCard(cacheId: string, cardKey: readonly unknown[], ts: number): HTMLElement | null {
    const cached = approvalCardCache.get(cacheId);
    if (!cached || !sameTaskValue(cached.key, cardKey)) return null;
    syncAge(cached.ageEl, ts);
    saveApprovalCache(cacheId, cached);
    return cached.el;
  }

  function renderApprovalCard(ap: TaskPendingApproval): HTMLElement {
    const navKey = ap.storeId ? `inbox:${ap.storeId}:${ap.id}` : `inbox:${ap.id}`;
    const cacheId = `ap:${ap.storeId ?? ''}:${ap.id}`;
    const busy = inFlightApprovalIds.has(ap.id);
    const cardKey: readonly unknown[] = [ap, busy, route.store ?? ''];
    const reused = reuseApprovalCard(cacheId, cardKey, ap.updated_ms);
    if (reused) return reused;

    const isNet = isNetTaskApproval(ap);
    const card = mkEl('article', 'imp-tasks-card imp-tasks-attention-card');
    card.dataset['inboxId'] = ap.id;
    card.dataset['attentionReason'] = 'decision';
    card.dataset['navKey'] = navKey;
    card.tabIndex = -1;

    const top = mkEl('div', 'imp-tasks-card-top');
    const title = mkEl('div', 'imp-tasks-card-title-wrap', isNet ? 'Network access' : 'Tool access');
    const meta = mkEl('div', 'imp-tasks-badges');
    meta.append(createBadgeEl(doc, isNet ? 'network' : 'tool access', 'warn', 'outline'));
    const agent = mkEl('span', 'imp-tasks-approval-agent', `@${escapeApprovalText(stripAgentPrincipal(ap.agent) || 'agent')}`, 'agent');
    meta.append(agent);
    const ageEl = mkAge(meta, ap.updated_ms);
    tasksMultiMod?.attachTaskSpaceBadge(doc, meta, ap, route.store);
    top.append(title, meta);
    card.append(top, renderApprovalBlock(ap, { attached: false, showTaskLink: true, navKey }));
    saveApprovalCache(cacheId, { key: cardKey, el: card, ageEl });
    return card;
  }

  function renderInboxCard(ib: TaskInboxItem): HTMLElement {
    if (ib.kind.toLowerCase() === TASKS_TOOL_ACCESS_KIND) {
      const fallback = parseTaskPendingApproval({
        id: ib.id,
        kind: TASKS_TOOL_ACCESS_KIND,
        status: 'pending',
        agent: ib.requester || 'agent',
        tool: ib.title,
        reason: ib.ask,
        updated_ms: ib.since_ms,
      });
      if (fallback) return renderApprovalCard(fallback);
    }
    const navKey = ib.storeId ? `inbox:${ib.storeId}:${ib.id}` : `inbox:${ib.id}`;
    const cacheId = `ib:${ib.storeId ?? ''}:${ib.id}`;
    const cardKey: readonly unknown[] = [ib, currentProfileSig, route.store ?? ''];
    const cached = cardCache.get(cacheId);
    if (cached && sameTaskValue(cached.key, cardKey)) {
      syncAge(cached.ageEl, ib.since_ms);
      if (!ib.one_way) syncCardDecidePanel(cached.el, navKey);
      syncCardBusy(cached.el, navKey);
      saveCardCache(cacheId, cached);
      return cached.el;
    }
    const card = mkEl('article', 'imp-tasks-card imp-tasks-attention-card');
    card.dataset['inboxId'] = ib.id;
    card.dataset['attentionReason'] = ib.reason;
    card.dataset['navKey'] = navKey;
    card.tabIndex = -1;

    const top = mkEl('div', 'imp-tasks-card-top');
    const title = mkEl('div', 'imp-tasks-card-title-wrap', ib.title);
    const meta = mkEl('div', 'imp-tasks-badges');
    meta.append(createBadgeEl(doc, ib.kind.replace(/_/g, ' '), ib.one_way ? 'warn' : 'info', 'outline'));
    if (ib.requester) meta.append(createTaskPrincipalBadge(doc, ib.requester, mdOpts, 'info', 'outline'));
    const ageEl = mkAge(meta, ib.since_ms);
    tasksMultiMod?.attachTaskSpaceBadge(doc, meta, ib, route.store);
    top.append(title, meta);
    const ibDec = ib.reason === 'decision'
      ? resolveTaskDecisionCard({
        question: ib.ask,
        why_blocked: ib.why_blocked,
        options: ib.options,
        recommendation: ib.recommendation,
      })
      : null;
    if (ibDec?.structured) {
      card.append(top, renderTaskDecisionPacket(doc, ibDec, mdOpts, { plainText: true }));
    } else {
      const ask = mkEl('div', 'imp-tasks-card-prompt is-oneline', ib.ask);
      card.append(top, ask);
    }

    const ibDesc = shortToastLabel(ib.title || ib.ask);
    const respond = (actionId: string, payload: Record<string, unknown>, opts?: BoardMutationOpts): void => {
      const isDeny = actionId === 'deny';
      const isApprove = actionId === 'approve' || actionId === 'allow_once';
      const isChanges = actionId === 'reply' && ib.reason === 'review';
      void runBoardMutation(
        navKey,
        actionId,
        () => postTaskJson(client, 'POST', `${TASKS_INBOX_PREFIX}/${encodeURIComponent(ib.id)}/respond`, payload, ib.storeId?.trim() || getStoreId(), sig),
        {
          closeDecide: true,
          requireOnline: true,
          ...(ib.one_way ? { oneWay: true } : {}),
          pending: isDeny ? 'Denying\u2026' : isApprove ? 'Approving\u2026' : isChanges ? 'Requesting changes\u2026' : 'Sending response\u2026',
          done: isDeny ? 'Denied' : isApprove ? 'Approved' : isChanges ? 'Changes requested' : 'Response sent',
          tone: isDeny || isChanges ? 'neutral' : 'ok',
          ...(ibDesc ? { desc: ibDesc } : {}),
          errorTitle: 'Could not respond',
          onOptimistic: (token) => beginOptimisticHide(hiddenInbox, navKey, ib.id, token),
          ...opts,
        },
      );
    };
    const actions = mkEl('div', 'imp-tasks-card-actions');
    const row = mkEl('div', 'imp-tasks-options-row');
    if (ib.one_way) {
      const kind = ib.kind.toLowerCase();
      const isDecision = kind === 'decision_request';
      const isApprove = isDecision || kind === 'elevation_request';
      const approveLabel = isApprove ? 'Approve' : 'Allow once';
      const approveDecision = isApprove ? 'approve' : 'allow_once';
      const replyKey = isDecision ? 'answer' : 'decision';
      row.append(
        makeBoardActionBtn(navKey, approveDecision, approveLabel, {
          variant: 'primary',
          onClick: () => {
            if (isOffline()) { warnOffline('approve this action', true); return; }
            const gateStoreGen = storeGen;
            const gateSignal = storeEpochAc.signal;
            const gateTitle = isDecision ? (ib.title.trim() || 'Approve request?') : `Approve ${ib.title}?`;
            void confirmGate({
              title: gateTitle,
              description: ib.confirm_prompt ?? ib.ask,
              confirmLabel: approveLabel,
              tone: 'warn',
              reversibility: 'one-way',
              signal: gateSignal,
            }).then((ok) => { if (ok && !sig.aborted && storeGen === gateStoreGen) respond(approveDecision, { [replyKey]: approveDecision }); });
          },
        }),
        makeBoardActionBtn(navKey, 'deny', 'Deny', { variant: 'danger', onClick: () => respond('deny', { [replyKey]: 'deny' }) }),
      );
    } else if (ib.reason === 'review') {
      row.append(
        makeBoardActionBtn(navKey, 'approve', 'Approve', { variant: 'primary', onClick: () => respond('approve', { verdict: 'approve' }) }),
        makeBoardActionBtn(navKey, 'decide', 'Decide', { variant: 'secondary', onClick: () => toggleDecidePanel(navKey) }),
      );
    } else {
      for (const [optIdx, opt] of ib.options.entries()) {
        const isRec = ibDec !== null && optIdx === ibDec.recommendedIndex;
        const optBtn = makeBoardActionBtn(navKey, `option:${optIdx}`, opt, {
          variant: ibDec ? decisionOptionVariant(ibDec, optIdx) : 'primary',
          ...(isRec ? { title: 'Recommended option' } : {}),
          onClick: () => respond(`option:${optIdx}`, { value: opt }),
        });
        if (isRec) optBtn.dataset['recommended'] = 'true';
        row.append(optBtn);
      }
      row.append(makeBoardActionBtn(navKey, 'decide', 'Decide', { variant: ib.options.length > 0 ? 'secondary' : 'primary', onClick: () => toggleDecidePanel(navKey) }));
    }
    actions.append(row);
    if (!ib.one_way) {
      decidePanelBuilders.set(actions, () => makeInlineReplyForm(
        navKey,
        ib.reason === 'review' ? 'Request changes note…' : 'Write response…',
        ib.reason === 'review' ? 'Request changes' : 'Send',
        (val) => respond('reply', ib.reason === 'review' ? { verdict: 'changes', comment: val } : { value: val }, { clearDraft: true }),
      ));
    }
    card.append(actions);
    if (!ib.one_way) syncCardDecidePanel(card, navKey);
    syncCardBusy(card, navKey);
    saveCardCache(cacheId, { key: cardKey, el: card, subEl: null, blockerEl: null, ageEl });
    return card;
  }

  function renderNeedsYouEntry(entry: NeedsYouEntry, viewer: string | undefined): HTMLElement {
    if (entry.kind === 'task') return renderNeedsYouTaskCard(entry, viewer);
    if (entry.kind === 'proposal') return renderProposalCard(entry.proposal);
    if (entry.kind === 'triage') return renderTriageCard(entry.item);
    if (entry.approval) return renderApprovalCard(entry.approval);
    return renderInboxCard(entry.item);
  }

  function appendMaybeVirtual<T>(
    out: HTMLElement[],
    virtualize: boolean,
    spec: {
      readonly id: string;
      readonly items: readonly T[];
      readonly keyFor: (item: T, index: number) => string;
      readonly render: (item: T, index: number) => HTMLElement;
      readonly estimateSize: number;
      readonly gap?: TasksVirtualGap;
      readonly parentSectionId?: string;
      readonly parentItemKey?: string;
    },
  ): void {
    if (spec.items.length === 0) return;
    if (virtualize) {
      out.push(virtHost.mountSection(spec));
      return;
    }
    for (let i = 0; i < spec.items.length; i += 1) {
      out.push(spec.render(spec.items[i]!, i));
    }
  }

  function syncNodeSelection(el: HTMLElement): void {
    const tid = el.dataset['taskId'];
    if (tid !== undefined) {
      const sel = Boolean(route.task) && tid === route.task;
      if (el.classList.contains('is-selected') !== sel) el.classList.toggle('is-selected', sel);
    }
    const nk = el.dataset['navKey'];
    if (nk !== undefined) {
      if (cursorKey && nk === cursorKey) {
        if (el.dataset['cursor'] !== 'true') el.dataset['cursor'] = 'true';
      } else if (el.dataset['cursor'] !== undefined) {
        delete el.dataset['cursor'];
      }
    }
  }

  function syncSelectionIn(scope: HTMLElement): void {
    syncNodeSelection(scope);
    for (const el of scope.querySelectorAll<HTMLElement>('[data-task-id]')) syncNodeSelection(el);
    for (const el of scope.querySelectorAll<HTMLElement>('[data-nav-key]')) syncNodeSelection(el);
  }

  function syncSelectionAndCursor(): void {
    syncSelectionIn(contentEl);
  }

  function computeExploreProjection(viewer: string | undefined): ExploreViewProjection | null {
    const mod = getExploreMod();
    if (!mod) return null;
    return mod.projectExploreView(tasks, {
      ...(serverWorkstreams !== undefined ? { workstreams: serverWorkstreams } : {}),
      ...(serverCompletedWsCount !== undefined ? { completedWorkstreamCount: serverCompletedWsCount } : {}),
      filter: route,
      focus: route.focus,
      horizon: effectiveExploreHorizon(route),
      ...(viewer ? { viewerHandle: viewer } : {}),
    });
  }

  function syncExploreDetailEvent(proj: ExploreViewProjection | null): void {
    const rawFocus = latchedTab === 'explore' && route.focus && !isBatchFocus(route.focus) ? route.focus : '';
    const focusedWs = rawFocus && proj?.focusedWorkstreamId
      ? proj.workstreams.find((w) => w.id === proj.focusedWorkstreamId)
      : undefined;
    const focusedTask = rawFocus && proj?.focusedTaskId ? proj.byId.get(proj.focusedTaskId) : undefined;
    const detailSig = rawFocus ? `${rawFocus}:${focusedWs?.title ?? ''}:${focusedTask?.title ?? ''}` : '';
    if (detailSig === lastExploreDetailSig) return;
    lastExploreDetailSig = detailSig;
    const segments = rawFocus
      ? [
          ...(focusedWs ? [{ label: focusedWs.title, patch: { focus: focusedWs.id } }] : []),
          ...(focusedTask && focusedTask.id !== focusedWs?.id ? [{ label: focusedTask.id, title: focusedTask.title }] : []),
          ...(!focusedWs && !focusedTask ? [{ label: rawFocus }] : []),
        ]
      : [];
    shell.dispatchEvent(new CustomEvent('imp-workbench-detail', {
      bubbles: true,
      detail: { view: 'tasks', keys: rawFocus ? [rawFocus] : [], segments },
    }));
  }

  async function maybeLoadSupplementalFocus(): Promise<void> {
    if (sig.aborted || latchedTab !== 'explore' || isOffline()) return;
    const focus = route.focus.trim();
    if (!focus || isBatchFocus(focus) || isPipelineDrawerFocus(focus)) return;
    const alreadyHas = baseTasks.some((t) => t.id === focus)
      || (serverWorkstreams?.some((w) => w.id === focus && w.task_ids.every((id) => baseTasks.some((t) => t.id === id))) ?? false);
    if (alreadyHas || supplementalFocusLoaded.has(focus) || supplementalFocusInFlight === focus) return;
    focusReqAc?.abort();
    const myAc = new AbortController();
    focusReqAc = myAc;
    supplementalFocusInFlight = focus;
    const callSig = AbortSignal.any([sig, myAc.signal]);
    const startedEpoch = getTasksCacheEpoch(client);
    try {
      const storeId = getStoreId();
      const cache = getCache();
      const scope = getScope(storeId, cache);
      const url = buildTasksListUrl({
        view: 'explore',
        fields: 'summary',
        horizon: effectiveExploreHorizon(route),
        focus,
        includeArchived: wantsArchived(route.status, route.q),
        includeProposals: false,
        limit: 500,
        ...(storeId ? { storeId } : {}),
      });
      const res = await singleFlightTasksGet(client, url, { scope, cache, signal: callSig });
      if (callSig.aborted || getTasksCacheEpoch(client) !== startedEpoch) return;
      const parsed = parseTasksListResponse(res.raw, { summaryOnly: true });
      supplementalFocusLoaded.add(focus);
      if (parsed && parsed.tasks.length > 0) {
        const merged = new Map(baseTasks.map((t) => [t.id, t]));
        let added = false;
        for (const t of parsed.tasks) {
          if (!merged.has(t.id)) {
            merged.set(t.id, t);
            added = true;
          }
        }
        if (parsed.workstreams && parsed.workstreams.length > 0) {
          const wsMap = new Map((serverWorkstreams ?? []).map((w) => [w.id, w]));
          for (const w of parsed.workstreams) {
            if (!wsMap.has(w.id)) {
              wsMap.set(w.id, w);
              added = true;
            }
          }
          serverWorkstreams = [...wsMap.values()];
        }
        if (added) {
          baseTasks = [...merged.values()];
          recomputeTasks();
          renderAll();
        }
      }
    } catch {
      // Non-fatal: missing-focus banner remains visible if supplemental fetch fails.
    } finally {
      if (focusReqAc === myAc) {
        focusReqAc = null;
        supplementalFocusInFlight = null;
      }
    }
  }

  function syncFilterUi(allNeedsYou: NeedsYouBuckets): void {
    const state = currentFilterState();
    const s = getEffectiveSummary();
    const nextShortcuts = buildTaskFilterShortcuts(tasks, allNeedsYou, state, {
      ...(serverCompletedWsCount !== undefined ? { completedWorkstreamCount: serverCompletedWsCount } : {}),
      stageCounts: s?.stageCounts ?? null,
    });
    for (const id of ['pipeline', 'explore'] as const) {
      const want = latchedTab === id ? 'true' : 'false';
      if (soloTabBtns[id].getAttribute('aria-selected') !== want) {
        soloTabBtns[id].setAttribute('aria-selected', want);
      }
    }
    untrack(() => {
      if (route.q !== lastSyncedQ) {
        lastSyncedQ = route.q;
        if (searchDebounce === null && filterBox.value !== route.q && doc.activeElement !== filterBox.inputElement) {
          filterBox.value = route.q;
        }
      }
      if (!lastShortcuts || !sameTaskValue(lastShortcuts, nextShortcuts)) {
        lastShortcuts = nextShortcuts;
        filterBox.shortcuts = nextShortcuts;
      }
    });
    const nextActive = latchedTab === 'pipeline'
      ? Boolean(route.stage || route.scope || (route.status && route.status !== 'all') || route.filter || route.q.trim())
      : hasActiveTaskViewFilter(state);
    const nextHasTask = Boolean(route.task);
    batch(() => {
      if (hasFilterSig.peek() !== nextActive) hasFilterSig.value = nextActive;
      if (hasTaskSig.peek() !== nextHasTask) hasTaskSig.value = nextHasTask;
      if (activeTabSig.peek() !== latchedTab) activeTabSig.value = latchedTab;
    });
  }

  const fillBoardLoadingSlot = (slot: HTMLElement, ready: boolean): void =>
    fillSkeletonSlot(doc, slot, ready, ['head', 'row', 'row', 'row']);
  const skel = createSkeletonGate(sig, () => loading, () => {
    const slot = contentEl.querySelector<HTMLElement>('.imp-tasks-loading-slot');
    if (slot) { shell.dataset['loadState'] = 'skeleton'; fillBoardLoadingSlot(slot, true); }
  });

  function syncProfileContext(viewer: string | undefined): void {
    const seqPart = hasStoreOverlay ? (syncSig?.peek().storeEpoch ?? 0) : 0;
    const profileCacheKey = `${dataRev?.tasksRev ?? 0}:${dataRev?.doneRev ?? 0}:${dataRev?.proposalsRev ?? 0}:${overlayGen}:${seqPart}:${viewer ?? ''}`;
    if (!hasPassiveStoreOverlay && profileCacheKey === lastProfileCacheKey) return;
    lastProfileCacheKey = profileCacheKey;
    const allForProfile = tasks;
    if (allForProfile.length > 0) storeReader.ensureHydrated(allForProfile.map((t) => t.id));
    currentTaskIndex = buildTaskIndex(allForProfile);
    const nextPrincipals = new Map<string, ResolvedTaskPrincipals>();
    const overlayBlockerParts: string[] = [];
    const probes = new Set<string>();
    for (const t of allForProfile) {
      const ov = hasStoreOverlay ? storeReader.readOverlay(t.id) : undefined;
      const pr = resolveTaskPrincipals(t, ov);
      nextPrincipals.set(t.id, pr);
      if (hasStoreOverlay) collectTaskProbeHandles(t, pr, probes);
      if (t.status === 'blocked' && !t.blocker && ov?.body) {
        const b = resolveTaskBlocker(t, { byId: currentTaskIndex, viewerHandle: viewer, overlayBody: ov.body });
        if (b) overlayBlockerParts.push(`${t.id}:${b.category}:${b.summary}`);
      } else if (t.attention?.reason === 'stalled' && !t.attention.stall?.cause && ov?.body) {
        const sd = resolveTaskStallDiagnosis(t, t.attention, { overlayBody: ov.body });
        if (sd?.cause) overlayBlockerParts.push(`${t.id}:stall:${sd.cause}`);
      } else if (t.auto_handling && !t.auto_handling.stall?.cause && ov?.body) {
        const ad = resolveTaskAutoHandlingDiagnosis(t, t.auto_handling, { overlayBody: ov.body });
        if (ad?.cause) overlayBlockerParts.push(`${t.id}:auto:${ad.cause}`);
      }
    }
    if (hasStoreOverlay) {
      for (const p of proposals) {
        if (p.title.includes('@')) {
          const text = p.title.includes('\\n') ? normalizeTaskMarkdown(p.title) : p.title;
          for (const sp of splitTaskMentionSpans(text)) {
            if (sp.kind === 'mention' && !sp.target.includes(':')) probes.add(sp.target);
          }
        }
      }
    }
    if (!sameTaskPrincipalsMap(currentPrincipals, nextPrincipals)) principalsRev += 1;
    currentPrincipals = nextPrincipals;
    currentOverlayBlockerSig = overlayBlockerParts.join('\x01');
    currentProfileCtx = collectTaskProfileContext({
      viewerHandle: viewer,
      actors: storeReader.getActors(),
      tasks: allForProfile,
      lookupKind: (h) => storeReader.lookupKind(h),
    });
    currentProfileSig = taskProfileContextSig(currentProfileCtx, hasStoreOverlay ? probes : undefined);
  }

  function renderBody(viewer: string | undefined): void {
    syncProfileContext(viewer);

    const curModeKey = fetchModeKey(latchedTab, route);
    const waitingMode = loading && loadedModeKey !== curModeKey && !isOffline();
    const hasItems = tasks.length > 0 || proposals.length > 0 || triageItems.length > 0 || inboxItems.length > 0 || pendingApprovals.length > 0;
    const exploreMod = getExploreMod();
    const exploreModPending = !exploreMod && exploreLoadError === null;
    const exploreProj = exploreMod ? computeExploreProjection(viewer) : null;
    const waitingExplore = waitingMode
      && (
        (tasks.length === 0 && serverWorkstreams === undefined)
        || (exploreProj !== null && exploreProj.workstreams.length === 0)
      );
    const showLoading = (loading && ((!hasLoadedData && !hasItems) || waitingExplore))
      || exploreModPending;
    const preState = resolveTasksLoadState({
      waitingUncached: showLoading,
      skeletonReady: skel.ready(),
      offlineUncached,
      hasError: errorMsg !== null || exploreLoadError !== null,
      hasLoadedData,
      hasItems,
    });
    const showOffline = preState === 'offline';
    const showErrorOnly = preState === 'error';
    skel.sync(showLoading);
    if (showLoading) {
      if (shell.getAttribute('aria-busy') !== 'true') shell.setAttribute('aria-busy', 'true');
    } else if (shell.hasAttribute('aria-busy')) {
      shell.removeAttribute('aria-busy');
    }
    if (shell.dataset['tab'] !== latchedTab) shell.dataset['tab'] = latchedTab;
    const viewKey = `${latchedTab}\0${route.lens ?? ''}\0${route.horizon ?? ''}\0${route.focus}\0${route.scope}\0${route.status}\0${route.filter}\0${route.q}`;
    const s = getEffectiveSummary();
    const deferMs = getDeferMs();
    const summaryTuple: readonly unknown[] = [
      s?.runningCount, s?.done30mCount, s?.done24hCount, s?.stageCounts, s?.holdCounts, serverStageCounts, serverHoldCounts, listMergeTrain ?? s?.mergeTrain ?? null, deferMs,
    ];
    if (!lastBodySummaryTuple || !sameTaskValue(lastBodySummaryTuple, summaryTuple)) {
      lastBodySummaryTuple = summaryTuple;
      bodySummaryRev += 1;
    }
    const uiSig = [
      sortedSetKey(expandedWorkstreams),
      sortedSetKey(openOverlapIds),
      sortedSetKey(simulatedGateIds),
      flowUiState.doneExpanded ? '1' : '0',
      flowUiState.independentExpanded === null ? '' : (flowUiState.independentExpanded ? '1' : '0'),
      sortedSetKey(flowUiState.compassDoneOpen),
      hasMoreTasks ? '1' : '0',
      loading ? '1' : '0',
      exploreMod ? '1' : '0',
      exploreLoadError ?? '',
      sortedSetKey(expandedTriageIds),
      sortedSetKey(inFlightTriageTokens),
      String(deferMs),
      listNudgeEnabled ? '1' : '0',
      sortedSetKey(inFlightApprovalIds),
      pendingById.size > 0 ? `${isTasksSyncOffline(syncSig?.peek()) ? '1' : '0'}:${sortedSetKey(parkedIds)}` : '',
    ].join('\x02');
    const focusWait = Boolean(route.focus) && waitingMode ? 1 : 0;
    // `route.task`, `openDecideKeys`, and `inFlightBoardActions` are excluded so drawer, Decide, and busy updates stay in place.
    const bodyKey = `${showLoading ? 1 : 0}\0${showOffline ? 1 : 0}\0${showErrorOnly ? 1 : 0}\0${focusWait}\0${olderOfflineUncached ? 1 : 0}\0${viewKey}\0${viewer ?? ''}\0${startOfLocalDayMs(Date.now())}\0${currentProfileSig}\0${principalsRev}\0${currentOverlayBlockerSig}\0${bodySummaryRev}\0${uiSig}\0${dataSig}`;
    if (bodyKey === lastBodyKey) {
      preserveScrollOnNextRender = false;
      if (showLoading) {
        if (shell.dataset['loadState'] !== preState) shell.dataset['loadState'] = preState;
        const slot = contentEl.querySelector<HTMLElement>('.imp-tasks-loading-slot');
        if (slot) fillBoardLoadingSlot(slot, skel.ready());
      }
      syncSelectionAndCursor();
      for (const [el, ts] of ageMap) {
        const nextAge = formatRelativeAge(ts);
        if (el.textContent !== nextAge) el.textContent = nextAge;
      }
      syncNudgeBtns();
      return;
    }

    const sameView = viewKey === lastViewKey;
    const keepScroll = sameView || preserveScrollOnNextRender;
    if (sameView && inFlightBoardActions.size === 0 && inFlightTriageTokens.size === 0) {
      if (deferOnOpenSelect(contentEl, sig, () => deferredRender, (v) => { deferredRender = v; }, renderAll)) return;
    }
    deferredRender = false;
    preserveScrollOnNextRender = false;
    lastBodyKey = bodyKey;
    lastViewKey = viewKey;
    bumpSearchVersion();
    const prevScroll = scrollEl.scrollTop ?? 0;
    const prevAnchors = keepScroll && prevScroll > 0 ? virtHost.captureAnchors() : [];
    const prevFocus = doc.activeElement instanceof HTMLElement && contentEl.contains(doc.activeElement)
      ? doc.activeElement
      : null;
    const prevFocusNavKey = (prevFocus?.closest?.('[data-nav-key]') as HTMLElement | null | undefined)?.dataset['navKey'] ?? null;
    ageMap.clear();
    nextCardCache = new Map();
    nextApprovalCardCache = new Map();
    nextShellCache = new Map();
    navEntries = [];
    navByKey = new Map();
    visibleNeedsYouTaskIds = [];
    inBodyRender = true;

    const finishNonContent = (state: string, kids: readonly HTMLElement[]): void => {
      if (shell.dataset['loadState'] !== state) shell.dataset['loadState'] = state;
      virtHost.clear();
      stickyBoard.setObserveResize(true);
      reconcileTaskElements(contentEl, kids);
      stickyBoard.measure();
      cardCache = nextCardCache;
      approvalCardCache = nextApprovalCardCache;
      shellCache = nextShellCache;
      inBodyRender = false;
    };

    if (exploreModPending) {
      if (inTasksSig.peek() && !isTasksSyncAuthRequired(syncSig?.peek())) {
        void ensureExploreMod(true);
      }
      finishNonContent('quiet', []);
      return;
    }

    if (!exploreMod && exploreLoadError !== null) {
      finishNonContent('error', [
        makeStateCard(
          'Unable to load Explore',
          exploreLoadError,
          createBtnEl(doc, 'Retry', {
            variant: 'secondary',
            onClick: () => {
              exploreLoadError = null;
              lastBodyKey = '';
              void ensureExploreMod(true);
              renderAll();
            },
          }),
        ),
      ]);
      return;
    }

    if (showLoading) {
      const slot = mkEl('div', 'imp-tasks-loading-slot', undefined, 'board-loading');
      slot.setAttribute('aria-hidden', 'true');
      fillBoardLoadingSlot(slot, skel.ready());
      finishNonContent(preState, [slot]);
      return;
    }

    if (showOffline) {
      finishNonContent('offline', [
        createOfflineStateCard(
          doc,
          'Tasks not cached yet',
          'Tasks have not been cached on this device yet. Reconnect to load them.',
        ),
      ]);
      return;
    }

    if (showErrorOnly || !exploreMod || !exploreProj) {
      finishNonContent('error', []);
      return;
    }

    try {
      virtHost.beginPass();
      const nextState = exploreMod.renderExploreView({
        doc,
        contentEl,
        signal: sig,
        route,
        proj: exploreProj,
        promoteState: serverPromoteState,
        stageCounts: serverStageCounts ?? s?.stageCounts ?? null,
        holdCounts: serverHoldCounts ?? s?.holdCounts ?? null,
        waitingMode,
        hasMoreTasks,
        totalTasks,
        loadingMore: loading,
        loadMore: () => { void load(true); },
        expandedWorkstreams,
        openOverlapIds,
        simulatedGateIds,
        flowUiState,
        nudgeEnabled: listNudgeEnabled,
        isNudgeCoolingDown: (id) => getNudgeUntil(id) !== null,
        nudgeTask: (id, sid) => runBoardNudge(`task:${id}`, id, sid),
        currentProfileSig,
        mdOpts,
        stickyBoard,
        headerHandlers,
        isInteractiveDescendant,
        reuseShell,
        getCachedHead: (id, key) => {
          const hit = cardCache.get(id);
          if (hit && sameTaskValue(hit.key, key)) {
            saveCardCache(id, hit);
            return hit.el;
          }
          return null;
        },
        setCachedHead: (id, key, el) => {
          saveCardCache(id, { key, el, subEl: null, blockerEl: null, ageEl: null });
        },
        pushNav,
        appendMaybeVirtual,
        resolveCardBlocker,
        makeClearBtn,
        makeStateCard,
        openTaskDrawer,
        focusInExplore,
        navigateRoute,
        clearFocus: clearExploreFocus,
        setLens: setExploreLens,
        setHorizon: setExploreHorizon,
        openPipeline: () => setTab('pipeline'),
        openCreateDialog,
        requestRender: (preserveScroll?: boolean) => {
          if (preserveScroll) preserveScrollOnNextRender = true;
          renderAll();
        },
      });
      syncExploreDetailEvent(exploreProj);
      if (shell.dataset['loadState'] !== nextState) shell.dataset['loadState'] = nextState;
      pinNavKey(prevFocusNavKey);
      virtHost.commit({ sameView: keepScroll, prevScroll, anchors: prevAnchors });
    } finally {
      cardCache = nextCardCache;
      approvalCardCache = nextApprovalCardCache;
      shellCache = nextShellCache;
      inBodyRender = false;
    }
    syncSelectionAndCursor();
    flushTaskMarkdown(contentEl);
    stickyBoard.setObserveResize(!virtHost.hasSections());
    cancelStickyMeasure();
    stickyBoard.measure();
    if (!virtHost.hasSections() && keepScroll && prevScroll > 0 && scrollEl.scrollTop !== prevScroll) {
      scrollEl.scrollTop = prevScroll;
    }
    if (prevFocus && prevFocus.isConnected && doc.activeElement !== prevFocus) {
      prevFocus.focus({ preventScroll: true });
    } else if (prevFocus && !prevFocus.isConnected && prevFocus.dataset['navKey']) {
      const repl = contentEl.querySelector<HTMLElement>(`[data-nav-key="${escAttr(prevFocus.dataset['navKey'])}"]`);
      if (repl && !isTaskNodeHidden(repl, contentEl)) repl.focus({ preventScroll: true });
    }
  }

  type LazyPipelineCtrl = import('./tasks_pipeline.js').TasksPipelineController;
  let pipelineCtrl: LazyPipelineCtrl | null = null;
  let pipelineLoadPromise: Promise<LazyPipelineCtrl | null> | null = null;
  let pipelineLoadFailed = false;
  const currentPipelineRoute = (): import('./tasks_pipeline.js').PipelineRouteInput => ({
    window: normalizePipelineWindow(route.window),
    stage: normalizePipelineStageParam(route.stage),
    scope: route.scope,
    status: route.status,
    filter: route.filter,
    focus: route.focus,
    q: route.q,
    task: route.task,
    section: route.section ?? '',
    store: route.store ?? '',
  });
  const refreshCachedNeedsYou = (viewer: string | undefined): NeedsYouBuckets => {
    const nyKey = `${dataRev?.tasksRev ?? 0}:${dataRev?.proposalsRev ?? 0}:${dataRev?.triageRev ?? 0}:${dataRev?.inboxRev ?? 0}:${dataRev?.approvalsRev ?? 0}:${viewer ?? ''}:${Math.floor(Date.now() / 5_000)}`;
    if (!cachedNeedsYou || cachedNeedsYouKey !== nyKey) {
      cachedNeedsYouKey = nyKey;
      cachedNeedsYou = buildNeedsYou(tasks, {
        proposals, triageItems, inboxItems, pendingApprovals,
        ...(viewer ? { viewerHandle: viewer } : {}),
      });
    }
    return cachedNeedsYou;
  };
  const resetPipelineFilterState = (): void => {
    cancelSearchDebounce();
    lastSyncedQ = '';
    if (filterBox.value !== '') filterBox.value = '';
    saveTabFilter('pipeline', EMPTY_SAVED_FILTER);
    route = { ...route, q: '', scope: '', stage: '', status: '', filter: '' };
  };
  const clearPipelineFilters = (collapse: boolean): void => {
    const hadServerSource = Boolean(route.scope && !isClientPipelineScope(route.scope));
    resetPipelineFilterState();
    if (collapse) topbar.reset();
    navigatePatch({ q: '', scope: '', stage: '', status: 'all', filter: '' }, true);
    if (hadServerSource) void load(false);
    else renderAll();
  };
  function mountPipelineCtrlSync(mod: LazyPipelineMod): LazyPipelineCtrl {
    if (pipelineCtrl) return pipelineCtrl;
    pipelineCtrl = mod.mountTasksPipeline({
      doc, container: contentEl, client, signal: sig,
      getScope: () => getScope(),
      getOfflineCache: () => getCache(),
      isOffline: () => isOffline(),
      isAuthRequired: () => isTasksSyncAuthRequired(syncSig?.peek()),
      isMobile: () => isMobileSig.peek(),
      isActive: () => inTasksSig.peek() && latchedTab === 'pipeline',
      getViewer: () => getViewer(),
      getNeedsYou: () => cachedNeedsYou,
      getOptimisticInput: () => ({
        tasks, outbox: outboxState, recentCreatedIds, pendingById, pendingTaskPatches, localTaskPatches,
      }),
      getSummary: () => getEffectiveSummary(),
      hasHostSummary: () => (host?.getSummary?.() ?? host?.summarySignal?.peek() ?? null) !== null,
      ensureHostSummary: () => host?.ensureSummary?.() ?? null,
      onSummary: (sumSnap) => {
        if ((host?.getSummary?.() ?? host?.summarySignal?.peek() ?? null) === null) fetchedSummary = sumSnap;
        const flipped = applyColdSummaryTabIfNeeded(getEffectiveSummary());
        if (flipped) void load(false);
        return flipped;
      },
      onNeedsYouData: (parsed) => {
        if (latchedTab !== 'pipeline') return;
        if (parsed) {
          baseTasks = localTaskPatches.size > 0
            ? parsed.tasks.map((row) => {
                const lp = localTaskPatches.get(row.id);
                if (!lp) return row;
                if (row.version > lp.row.version) {
                  localTaskPatches.delete(row.id);
                  return row;
                }
                if (row.version === lp.row.version && row.attention === null && lp.row.attention === null && (row.last_nudged_at_ms ?? 0) >= (lp.row.last_nudged_at_ms ?? 0)) {
                  localTaskPatches.delete(row.id);
                  return row;
                }
                return lp.row;
              })
            : parsed.tasks;
          baseProposals = parsed.proposals;
          baseTriageItems = parsed.triage_items;
          baseInboxItems = resolvedApprovalGen.size > 0
            ? parsed.inbox_items.filter((ib) => !resolvedApprovalGen.has(ib.id))
            : parsed.inbox_items;
          basePendingApprovals = resolvedApprovalGen.size > 0
            ? parsed.pending_approvals.filter((ap) => !resolvedApprovalGen.has(ap.id))
            : parsed.pending_approvals;
          if (parsed.default_defer_ms !== null) listDefaultDeferMs = parsed.default_defer_ms;
          listNudgeEnabled = parsed.nudge_enabled !== false;
        } else if (!hasLoadedData || !loadedModeKey) {
          baseTasks = []; baseProposals = []; baseTriageItems = []; baseInboxItems = []; basePendingApprovals = [];
        } else {
          return;
        }
        loadedModeKey = ''; loadedPageKey = ''; loadedPageRaw = undefined; loadedPageEtag = null;
        recomputeTasks();
        if (inTasksSig.peek()) {
          renderAll();
          bumpSearchVersion();
        }
      },
      getStateSpaces: peekStateSpaces,
      onDegradedStores: (degraded, msMod) => {
        tasksMultiDegraded = degraded;
        if (msMod) tasksMultiMod = msMod;
        if (latchedTab === 'pipeline' && inTasksSig.peek()) renderBanner();
      },
      onClearFilters: () => { resetPipelineFilterState(); syncFilterUi(cachedNeedsYou ?? buildNeedsYou([], {})); },
      onRevealTask: (tid) => revealTaskRow(tid, true, 'center'),
      onRevealProposal: (pid) =>
        revealNavKeyForSearch(`proposal:${pid}`) ?? contentEl.querySelector<HTMLElement>(`[data-proposal-id="${escAttr(pid)}"]`),
      onRevealPeer: (key) => revealNavKeyForSearch(key),
      onNavigatePatch: (patch, replace) => navigatePatch(patch as Partial<Record<keyof TasksBoardRouteParams, string>>, replace ?? true),
      onNavigateUrl: (url) => {
        if (typeof host?.navigate === 'function') {
          const p: Record<string, string> = {};
          new URL(url, 'http://imp.local').searchParams.forEach((v, k) => { p[k] = v; });
          host.navigate(p);
        } else {
          win?.location.assign(url);
        }
      },
      onOpenTask: (taskId, navKey, storeId) => {
        openTaskDrawer(taskId, navKey, storeId);
        route = { ...route, tab: 'pipeline', task: taskId };
        renderAll();
      },
      onStateChange: (st) => {
        if (latchedTab === 'pipeline' && inTasksSig.peek()) {
          if (shell.dataset['loadState'] !== st) shell.dataset['loadState'] = st;
          stickyBoard.measure();
        }
      },
      onSearchInvalidate: () => { bumpSearchVersion(); },
      ...(host?.directStore !== undefined ? { directStore: host.directStore } : {}),
    });
    return pipelineCtrl;
  }
  function ensurePipelineCtrl(autoLoad = true): Promise<LazyPipelineCtrl | null> {
    if (pipelineCtrl) return Promise.resolve(pipelineCtrl);
    const readyMod = getPipelineMod();
    if (readyMod) {
      const ctrl = mountPipelineCtrlSync(readyMod);
      if (autoLoad && inTasksSig.peek() && latchedTab === 'pipeline') {
        ctrl.syncRoute(currentPipelineRoute(), { reload: true });
      }
      return Promise.resolve(ctrl);
    }
    if (pipelineLoadPromise) return pipelineLoadPromise;
    pipelineLoadFailed = false;
    pipelineLoadPromise = ensurePipelineMod().then((mod) => {
      pipelineLoadPromise = null;
      if (sig.aborted || !mod) return null;
      const ctrl = mountPipelineCtrlSync(mod);
      if (autoLoad && latchedTab === 'pipeline' && inTasksSig.peek()) {
        ctrl.syncRoute(currentPipelineRoute(), { reload: true });
        renderAll();
      }
      return ctrl;
    }, (err: unknown) => {
      pipelineLoadPromise = null;
      pipelineLoadFailed = true;
      if (!sig.aborted && latchedTab === 'pipeline') {
        errorMsg = err instanceof Error && err.message ? err.message : 'Failed to load pipeline tab.';
        renderAll();
      }
      return null;
    });
    return pipelineLoadPromise;
  }

  function renderAll(renderOpts?: { readonly skipPipelineReload?: boolean }): void {
    const viewer = getViewer();
    if (latchedTab === 'pipeline') {
      const isInTasks = inTasksSig.peek();
      if (!isInTasks) {
        pipelineCtrl?.setActive(false);
        return;
      }
      if (shell.dataset['tab'] !== 'pipeline') shell.dataset['tab'] = 'pipeline';
      syncExploreDetailEvent(null);
      if (!pipelineCtrl && !pipelineLoadFailed && !isTasksSyncAuthRequired(syncSig?.peek())) {
        const readyMod = getPipelineMod();
        if (readyMod) mountPipelineCtrlSync(readyMod);
      }
      pipelineCtrl?.setActive(true);
      pipelineCtrl?.syncMobile(isMobileSig.peek());
      const allNy = refreshCachedNeedsYou(viewer);
      syncFilterUi(allNy);
      renderBanner();
      virtHost.clear();
      stickyBoard.setObserveResize(true);
      lastBodyKey = '';
      navEntries = [];
      navByKey = new Map();
      visibleNeedsYouTaskIds = [];
      if (pipelineCtrl) {
        let nySec: HTMLElement | null = null;
        if (allNy.total > 0) {
          syncProfileContext(viewer);
          ageMap.clear();
          nextCardCache = new Map();
          nextApprovalCardCache = new Map();
          nextShellCache = new Map();
          inBodyRender = true;
          try {
            pipelineCtrl.syncRoute(currentPipelineRoute(), { reload: false });
            nySec = pipelineCtrl.renderNeedsYou({
              ny: allNy,
              viewer,
              deferMs: getDeferMs(),
              renderEntry: (entry, v) => {
                if (entry.kind === 'task' && visibleNeedsYouTaskIds.length < 8) visibleNeedsYouTaskIds.push(entry.task.id);
                return renderNeedsYouEntry(entry, v);
              },
              anchorCollapse: (el) => stickyBoard.anchorCollapse(el),
              onToggle: () => renderAll(),
            });
          } finally {
            cardCache = nextCardCache;
            approvalCardCache = nextApprovalCardCache;
            shellCache = nextShellCache;
            inBodyRender = false;
          }
        }
        pipelineCtrl.syncRoute(currentPipelineRoute(), renderOpts?.skipPipelineReload ? { reload: false } : undefined);
        const kids = nySec ? [nySec, pipelineCtrl.root] : [pipelineCtrl.root];
        reconcileTaskElements(contentEl, kids);
        if (nySec) flushTaskMarkdown(nySec);
        syncSelectionAndCursor();
        stickyBoard.measure();
        const pst = errorMsg !== null && !pipelineCtrl.getData() ? 'error' : pipelineCtrl.getLoadState();
        if (shell.dataset['loadState'] !== pst) shell.dataset['loadState'] = pst;
      } else {
        const fallbackSt = errorMsg !== null ? 'error' : 'quiet';
        if (shell.dataset['loadState'] !== fallbackSt) shell.dataset['loadState'] = fallbackSt;
        reconcileTaskElements(contentEl, []);
        stickyBoard.measure();
        if (!renderOpts?.skipPipelineReload && !pipelineLoadFailed && !isTasksSyncAuthRequired(syncSig?.peek())) {
          void ensurePipelineCtrl(true);
        }
      }
      syncInlineDrawer();
      syncNeedsYouHint();
      return;
    }
    pipelineCtrl?.setActive(false);
    const allNy = refreshCachedNeedsYou(viewer);
    syncFilterUi(allNy);
    renderBanner();
    renderBody(viewer);
    flushPendingDeepLink();
    syncInlineDrawer();
    syncNeedsYouHint();
  }

  function applyColdSummaryTabIfNeeded(summary: TasksSummarySnapshot | null): boolean {
    if (tabLatched || userPickedTab || summary === null) return false;
    const prev = latchedTab;
    latchedTab = resolveInitialTasksTab(route.tab, getEffectiveDefaultTab(summary), summary, route.focus);
    tabLatched = true;
    return latchedTab !== prev;
  }

  function syncDataRevision(): void {
    dataRev = diffTasksBoardRevision(dataRev, {
      tasks,
      doneTasks: [],
      proposals,
      triageItems,
      inboxItems,
      pendingApprovals,
      workstreams: serverWorkstreams,
      completedWorkstreamCount: serverCompletedWsCount,
      promoteState: serverPromoteState,
      pendingById,
    });
    dataSig = dataRev.sig;
  }

  function recomputeTasks(): void {
    const patchedBase = pendingTaskPatches.size > 0
      ? baseTasks.map((r) => {
          const pp = pendingTaskPatches.get(r.id);
          return pp ? pp.patch(r) : r;
        })
      : baseTasks;
    const projected = applyTasksOutboxOverlay(patchedBase, baseProposals, peekTasksOutbox(outboxState));
    tasks = projected.tasks;
    proposals = hiddenProposals.size > 0
      ? projected.proposals.filter((p) => !hiddenProposals.has(p.id))
      : projected.proposals;
    triageItems = hiddenTriage.size > 0
      ? baseTriageItems.filter((it) => !hiddenTriage.has(it.id))
      : baseTriageItems;
    inboxItems = hiddenInbox.size > 0 || inFlightApprovalIds.size > 0
      ? baseInboxItems.filter((ib) => !hiddenInbox.has(ib.id) && !inFlightApprovalIds.has(ib.id))
      : baseInboxItems;
    pendingApprovals = inFlightApprovalIds.size > 0
      ? basePendingApprovals.filter((ap) => !inFlightApprovalIds.has(ap.id))
      : basePendingApprovals;
    pendingById = projected.pendingById;
    parkedIds = projected.parkedIds;
    nudgeAtById.clear();
    for (const r of tasks) {
      if (typeof r.last_nudged_at_ms === 'number' && r.last_nudged_at_ms > 0) nudgeAtById.set(r.id, r.last_nudged_at_ms);
    }
    armNudgeTimer();
    syncDataRevision();
  }

  function resetBoardState(): void {
    baseTasks = []; baseProposals = []; baseTriageItems = []; triageItems = [];
    baseInboxItems = []; inboxItems = []; basePendingApprovals = []; pendingApprovals = [];
    expandedTriageIds.clear(); resolvedApprovalGen.clear(); inFlightApprovalIds.clear(); inFlightBoardActions.clear();
    inFlightTriageTokens.clear(); pendingTaskPatches.clear(); hiddenTriage.clear(); hiddenProposals.clear(); hiddenInbox.clear();
    boardToasts.clear();
    localTaskPatches.clear(); openDecideKeys.clear(); replyDrafts.clear();
    pipelineDirtyWhileInactive = false;
    recentCreatedIds.clear();
    tasksMultiDegraded = [];
    approvalMutationGen += 1; rotateStoreEpoch(); taskMutationGen += 1;
    hasLoadedData = false; loading = false; offlineUncached = false; olderOfflineUncached = false;
    errorMsg = null; nextCursorTs = null; nextCursorId = null; totalTasks = null;
    fetchedSummary = null; fetchedSummaryRaw = undefined; fetchedSummaryEtag = null;
    loadedModeKey = ''; loadedPageKey = '';
    loadedPageRaw = undefined; loadedPageEtag = null;
    listMergeTrain = null; listDefaultDeferMs = null; listNudgeEnabled = true;
    serverWorkstreams = undefined; serverCompletedWsCount = undefined; serverPromoteState = null; serverStageCounts = null; serverHoldCounts = null;
    hasMoreTasks = false; openOverlapIds.clear(); simulatedGateIds.clear(); flowUiState.compassDoneOpen.clear(); supplementalFocusLoaded.clear();
    lastBodyKey = ''; lastBannerKey = '';
    dataRev = null; lastProfileCacheKey = ''; cachedNeedsYou = null; cachedNeedsYouKey = '';
    visibleNeedsYouTaskIds = [];
    prefetcher.cancelAll();
    lastBodySummaryTuple = null; lastShortcuts = null;
    cardCache.clear(); approvalCardCache.clear(); shellCache.clear(); ageMap.clear();
    navEntries = []; navByKey = new Map();
    virtHost.clear();
    skel.clear();
    reloadT.cancel();
    pipelineCtrl?.resetForScopeChange();
    recomputeTasks();
  }

  const raceAbortNull = <T,>(p: Promise<T | null>, s: AbortSignal): Promise<T | null> =>
    s.aborted ? Promise.resolve(null) : new Promise((resolve) => {
      const done = (v: T | null): void => { s.removeEventListener('abort', onAbort); resolve(v); };
      const onAbort = (): void => resolve(null);
      s.addEventListener('abort', onAbort, { once: true });
      p.then(done, () => done(null));
    });

  async function load(append: boolean, lOpts: { readonly trailing?: boolean; readonly bypassEtag?: boolean } = {}): Promise<void> {
    if (sig.aborted) return;
    const initSync = syncSig?.peek();
    const cache = getCache();
    if (isTasksSyncAuthRequired(initSync)) { clearTasksMemoryCache(client, 'auth', cache); return; }
    const storeId = initSync?.storeId;
    const scope = getScope(storeId, cache);
    if (scope.key !== lastScopeKey) {
      lastScopeKey = scope.key;
      syncTasksCacheScope(client, scope);
      cancelActiveLoad();
      resetBoardState();
      syncTracker.reset(initSync ?? null);
    } else {
      syncTasksCacheScope(client, scope);
    }
    if (latchedTab === 'pipeline' && !append) {
      cancelActiveLoad();
      if (!inTasksSig.peek()) { pipelineDirtyWhileInactive = true; return; }
      pipelineDirtyWhileInactive = false;
      const offlinePipe = initSync?.phase === 'offline';
      if (!offlinePipe) syncTracker.markFetchStarted();
      const ctrl = await ensurePipelineCtrl(false);
      if (ctrl && !sig.aborted && latchedTab === 'pipeline' && inTasksSig.peek() && !isTasksSyncAuthRequired(syncSig?.peek())) {
        ctrl.setActive(true);
        ctrl.syncRoute(currentPipelineRoute(), { reload: false });
        renderAll({ skipPipelineReload: true });
        await ctrl.refresh({ force: true, ...(lOpts.bypassEtag ? { bypassEtag: true } : {}) });
        if (!sig.aborted && latchedTab === 'pipeline' && inTasksSig.peek()) {
          if (ctrl.getLoadState() === 'error') {
            syncTracker.markFetchFailed();
          } else {
            syncTracker.markFetchSucceeded(syncSig?.peek()?.lastSeq ?? null);
          }
          renderAll({ skipPipelineReload: true });
        }
      } else if (!offlinePipe) {
        syncTracker.markFetchFailed();
      }
      return;
    }
    const isExplore = latchedTab === 'explore';
    const exploreHorizon = effectiveExploreHorizon(route);
    const includeArchived = wantsArchived(route.status, route.q);
    const modeKey = fetchModeKey(latchedTab, route);
    const loadKey = `${scope.key}\0${modeKey}`;
    const offline = initSync?.phase === 'offline';
    const curSeq = boardDeltaGen;
    const curMutGen = getTasksMutationGen(client);
    if (!append && !offline && reqAc && !reqAc.signal.aborted && reqScopeKey === loadKey) {
      const wantTrailing = Boolean(lOpts.trailing || lOpts.bypassEtag || reloadQ.isPending())
        || curSeq !== reqSeq
        || curMutGen !== reqMutGen;
      if (!wantTrailing && reqPromise) return reqPromise;
      return reloadQ.enqueue(lOpts.bypassEtag);
    }
    cancelActiveLoad();
    const myAc = new AbortController();
    reqAc = myAc;
    reqScopeKey = append ? null : loadKey;
    reqSeq = curSeq;
    reqMutGen = curMutGen;
    const callSig = AbortSignal.any([sig, myAc.signal]);
    const cursor = append && nextCursorTs != null && nextCursorId
      ? { beforeTs: nextCursorTs, beforeId: nextCursorId }
      : null;
    const baseFilterKey = tasksListFilterKey(includeArchived, scope.storeId);
    const filterKey = isExplore
      ? `${baseFilterKey}&mode=explore&horizon=${exploreHorizon}`
      : baseFilterKey;
    const parseOpts = isExplore ? { summaryOnly: true } as const : undefined;
    const scopeKey = tasksListScopeKey(filterKey);
    const pageKey = tasksListPageKey(filterKey, 500, cursor);
    const summaryKey = tasksSummaryCacheKey(scope.storeId);
    const startedEpoch = getTasksCacheEpoch(client);
    const startedMutGen = curMutGen;
    const startedApprovalGen = approvalMutationGen;
    const startedTaskGen = taskMutationGen;
    const applyParsed = (
      parsed: NonNullable<ReturnType<typeof parseTasksListResponse>>,
      fromNetwork: boolean,
    ): boolean => {
      const patchRow = (row: TaskRow): TaskRow => {
        const lp = localTaskPatches.get(row.id);
        if (!lp || (fromNetwork && lp.gen <= startedTaskGen)) return row;
        return lp.row;
      };
      if (append) {
        const merged = new Map(baseTasks.map((t) => [t.id, t]));
        for (const t of parsed.tasks) merged.set(t.id, patchRow(t));
        baseTasks = [...merged.values()];
      } else {
        baseTasks = localTaskPatches.size > 0 ? parsed.tasks.map(patchRow) : parsed.tasks;
        supplementalFocusLoaded.clear();
        if (fromNetwork) {
          for (const [id, lp] of [...localTaskPatches.entries()]) {
            if (lp.gen <= startedTaskGen) localTaskPatches.delete(id);
          }
        }
        baseProposals = parsed.proposals;
        baseTriageItems = parsed.triage_items;
        if (fromNetwork) {
          pruneSettledHides(hiddenProposals, startedTaskGen);
          pruneSettledHides(hiddenTriage, startedTaskGen);
          pruneSettledHides(hiddenInbox, startedTaskGen);
        }
        const keepApproval = (id: string): boolean => {
          const rGen = resolvedApprovalGen.get(id);
          if (rGen === undefined) return true;
          return fromNetwork && rGen <= startedApprovalGen;
        };
        baseInboxItems = parsed.inbox_items.filter((ib) => keepApproval(ib.id));
        basePendingApprovals = parsed.pending_approvals.filter((ap) => keepApproval(ap.id));
        if (fromNetwork) {
          for (const [id, rGen] of [...resolvedApprovalGen.entries()]) {
            if (rGen <= startedApprovalGen) resolvedApprovalGen.delete(id);
          }
        }
        listMergeTrain = parsed.merge_train;
        listDefaultDeferMs = parsed.default_defer_ms;
        listNudgeEnabled = parsed.nudge_enabled !== false;
        serverWorkstreams = isExplore ? parsed.workstreams : undefined;
        serverPromoteState = isExplore ? (parsed.promote_state ?? null) : null;
        serverStageCounts = parsed.stage_counts ?? null;
        serverHoldCounts = parsed.hold_counts ?? null;
        if (parsed.completed_workstream_count !== undefined) {
          serverCompletedWsCount = parsed.completed_workstream_count;
        } else if (!isExplore) {
          serverCompletedWsCount = undefined;
        }
      }
      hasLoadedData = true;
      loadedModeKey = modeKey;
      offlineUncached = false;
      olderOfflineUncached = false;
      totalTasks = parsed.total;
      nextCursorTs = parsed.next_cursor_ts;
      nextCursorId = parsed.next_cursor_id;
      hasMoreTasks = parsed.has_more ?? Boolean(parsed.next_cursor_id);
      recomputeTasks();
      return applyColdSummaryTabIfNeeded(getEffectiveSummary());
    };

    if (!append && !offline) syncTracker.markFetchStarted();

    let resolveReq = (): void => {};
    reqPromise = new Promise<void>((r) => { resolveReq = r; });
    try {
      loading = true;
      errorMsg = null;
      let cachedHit = false;
      let cachedStale = false;
      let peekedPage = false;
      const needCacheRead = append || !hasLoadedData || loadedModeKey !== modeKey || offline;
      let needColdSummary = !append && getEffectiveSummary() === null;

      if (needColdSummary) {
        const peekSum = peekTasksPage(client, cache, summaryKey, scope);
        const parsedSum = peekSum ? parseTasksSummaryPayload(peekSum.raw) : null;
        if (parsedSum && peekSum) {
          fetchedSummary = parsedSum;
          fetchedSummaryRaw = peekSum.raw;
          fetchedSummaryEtag = peekSum.etag;
          needColdSummary = false;
          if (applyColdSummaryTabIfNeeded(getEffectiveSummary()) && fetchModeKey(latchedTab, route) !== modeKey) {
            reqAc = null;
            reqPromise = null;
            reqScopeKey = null;
            await load(false, lOpts);
            return;
          }
        }
      }

      if (needCacheRead) {
        const peekHit = peekTasksPage(client, cache, pageKey, scope);
        const parsedPeek = peekHit ? parseTasksListResponse(peekHit.raw, parseOpts) : null;
        if (parsedPeek && peekHit) {
          peekedPage = true;
          cachedHit = true;
          cachedStale = peekHit.stale;
          if (!append) {
            loadedPageKey = pageKey;
            loadedPageRaw = peekHit.raw;
            loadedPageEtag = peekHit.etag;
          }
          applyParsed(parsedPeek, false);
        }
      } else if (!append && loadedPageKey === pageKey && cache) {
        const peekCheck = peekTasksPage(client, cache, pageKey, scope);
        if (peekCheck && peekCheck.etag === null) loadedPageEtag = null;
      }

      if (peekedPage && (offline || (append && !cachedStale))) {
        loading = false;
        errorMsg = null;
        renderAll();
        return;
      }
      if (offline && !cache) {
        loading = false;
        errorMsg = null;
        if (append) olderOfflineUncached = true;
        else if (!hasLoadedData) offlineUncached = true;
        renderAll();
        return;
      }

      const hasHostSummaryNow = (host?.getSummary?.() ?? host?.summarySignal?.peek() ?? null) !== null;
      const delegatedSummary = !append && !hasHostSummaryNow ? (host?.ensureSummary?.() ?? null) : null;
      const shouldAwaitCache = Boolean(cache && ((needCacheRead && !peekedPage) || (needColdSummary && !delegatedSummary)));
      if (peekedPage) {
        loading = false;
        renderAll();
      } else if (!append && (lastBodyKey === '' || !hasLoadedData)) {
        renderAll();
      }

      if (shouldAwaitCache && cache) {
        const [pageHit, sumHit] = await Promise.all([
          needCacheRead && !peekedPage ? getTasksPage(cache, pageKey, scope) : Promise.resolve(null),
          needColdSummary && !delegatedSummary ? getTasksPage(cache, summaryKey, scope) : Promise.resolve(null),
        ]);
        if (callSig.aborted || getTasksCacheEpoch(client) !== startedEpoch) return;
        if (sumHit && fetchedSummary === null) {
          const parsedSum = parseTasksSummaryPayload(sumHit.raw);
          if (parsedSum) {
            fetchedSummary = parsedSum;
            fetchedSummaryRaw = sumHit.raw;
            fetchedSummaryEtag = sumHit.etag;
          }
        }
        const parsedPage = pageHit ? parseTasksListResponse(pageHit.raw, parseOpts) : null;
        if (parsedPage && pageHit) {
          cachedHit = true;
          cachedStale = pageHit.stale;
          if (!append) {
            loadedPageKey = pageKey;
            loadedPageRaw = pageHit.raw;
            loadedPageEtag = pageHit.etag;
          }
          const flipped = applyParsed(parsedPage, false);
          if (flipped && fetchModeKey(latchedTab, route) !== modeKey) {
            reqAc = null;
            reqPromise = null;
            reqScopeKey = null;
            await load(false, lOpts);
            return;
          }
        }
      }

      if (isOffline() || (append && cachedHit && !cachedStale)) {
        loading = false;
        errorMsg = null;
        if (isOffline() && !cachedHit) {
          if (append) olderOfflineUncached = true;
          else if (!hasLoadedData) offlineUncached = true;
        }
        renderAll();
        return;
      }
      if (cachedHit && !peekedPage) {
        loading = false;
        renderAll();
      }

      const url = buildTasksListUrl({
        view: isExplore ? 'explore' : 'all',
        ...(isExplore ? { fields: 'summary', horizon: exploreHorizon } : {}),
        includeArchived,
        includeProposals: !isExplore,
        limit: 500,
        ...(cursor ? { cursorTs: cursor.beforeTs, cursorId: cursor.beforeId } : {}),
        ...(storeId ? { storeId } : {}),
      });
      const hasHostSummary = (host?.getSummary?.() ?? host?.summarySignal?.peek() ?? null) !== null;
      let summaryPromise: Promise<TasksSummarySnapshot | null> = Promise.resolve(null);
      if (!append && !hasHostSummary) {
        const delegated = delegatedSummary ?? host?.ensureSummary?.() ?? null;
        if (delegated) {
          summaryPromise = raceAbortNull(delegated, callSig);
        } else {
          const useSumEtag = !lOpts.bypassEtag && fetchedSummaryRaw !== undefined ? fetchedSummaryEtag : null;
          const sentSumRaw = useSumEtag ? fetchedSummaryRaw : undefined;
          summaryPromise = singleFlightTasksGet(client, buildTasksSummaryUrl(storeId), {
            scope,
            cache,
            signal: callSig,
            ...(useSumEtag && sentSumRaw !== undefined ? { etag: useSumEtag, cachedRaw: sentSumRaw } : {}),
            ...(lOpts.bypassEtag ? { bypassEtag: true, bypassInFlight: true } : {}),
          })
            .then((sr) => {
              if (callSig.aborted || getTasksCacheEpoch(client) !== startedEpoch) return null;
              if (sr.notModified && sentSumRaw !== undefined && sr.raw === sentSumRaw && fetchedSummary !== null) {
                fetchedSummaryEtag = sr.etag;
                return fetchedSummary;
              }
              const parsedSum = parseTasksSummaryPayload(sr.raw);
              if (parsedSum) {
                fetchedSummaryRaw = sr.raw;
                fetchedSummaryEtag = sr.etag;
                void putTasksPage(client, cache, scope, {
                  key: summaryKey,
                  scopeKey: 'snap',
                  kind: 'snap',
                  raw: sr.raw,
                  etag: sr.etag,
                  expectedEpoch: startedEpoch,
                });
              }
              return parsedSum;
            })
            .catch(() => null);
        }
      }

      const stSpaces = peekStateSpaces();
      const gCfg = (globalThis as { readonly __impDirectStoreConfig?: { readonly stores?: readonly unknown[] } }).__impDirectStoreConfig;
      const maybeMulti = !append && (
        (Array.isArray(stSpaces) && stSpaces.length >= 2)
        || (Array.isArray(gCfg?.stores) && gCfg.stores.length >= 2)
        || Boolean(route.store)
      );
      if (maybeMulti) {
        const ms = tasksMultiMod ?? (tasksMultiMod = await import('./tasks_multi_space.js'));
        if (callSig.aborted || getTasksCacheEpoch(client) !== startedEpoch) return;
        const spaces = await ms.discoverTaskSpaces({ client, stateSpaces: stSpaces ?? null, signal: callSig });
        if (callSig.aborted || getTasksCacheEpoch(client) !== startedEpoch) return;
        if (spaces.length >= 2) {
          const [multiParsed] = await Promise.all([
            ms.fetchMultiSpaceTasks({
              spaces,
              ...(route.store ? { activeSpaceId: route.store } : {}),
              cachedByStore: tasksMultiCache,
              onRevokeStore: (sid: string) => { tasksMultiCache.delete(sid); },
              signal: callSig,
              fetchSpace: async (sp: TaskSpDesc, spSig: AbortSignal) => {
                const spUrl = buildTasksListUrl({
                  view: isExplore ? 'explore' : 'all',
                  ...(isExplore ? { fields: 'summary', horizon: exploreHorizon } : {}),
                  includeArchived,
                  includeProposals: !isExplore,
                  limit: 500,
                  storeId: sp.id,
                });
                const spScope = getScope(sp.id, cache);
                const spRes = await singleFlightTasksGet(client, spUrl, {
                  scope: spScope,
                  cache,
                  signal: spSig,
                  directStore: { autoDetect: true, storeId: sp.id, ...(sp.url ? { storeBaseUrl: sp.url } : {}) },
                  ...(lOpts.bypassEtag ? { bypassEtag: true, bypassInFlight: true } : {}),
                });
                const p = parseTasksListResponse(spRes.raw, parseOpts);
                if (p) tasksMultiCache.set(sp.id, p);
                return p;
              },
            }),
            isExplore && !getExploreMod() ? ensureExploreMod(false) : Promise.resolve(null),
          ]);
          if (callSig.aborted || getTasksCacheEpoch(client) !== startedEpoch) return;
          tasksMultiDegraded = multiParsed.degraded_stores ?? [];
          loadedPageKey = pageKey;
          loadedPageRaw = undefined;
          loadedPageEtag = null;
          const tabFlipped = applyParsed(multiParsed, true);
          loading = false;
          errorMsg = null;
          renderAll();
          if (tabFlipped && fetchModeKey(latchedTab, route) !== loadedModeKey) void load(false);
          return;
        }
        tasksMultiDegraded = [];
      }

      const canSendListEtag = !append && !lOpts.bypassEtag && hasLoadedData
        && loadedModeKey === modeKey && loadedPageKey === pageKey
        && loadedPageRaw !== undefined && loadedPageEtag !== null
        && localTaskPatches.size === 0 && pendingTaskPatches.size === 0
        && hiddenTriage.size === 0 && hiddenProposals.size === 0 && hiddenInbox.size === 0
        && inFlightApprovalIds.size === 0 && resolvedApprovalGen.size === 0
        && getTasksMutationGen(client) === startedMutGen;
      const sentListRaw = canSendListEtag ? loadedPageRaw : undefined;
      const exploreModPromise = isExplore && !getExploreMod()
        ? ensureExploreMod(false)
        : Promise.resolve(getExploreMod());
      const [res, coldSummary] = await Promise.all([
        singleFlightTasksGet(client, url, {
          scope,
          cache,
          signal: callSig,
          ...(canSendListEtag && sentListRaw !== undefined ? { etag: loadedPageEtag, cachedRaw: sentListRaw } : {}),
          ...(lOpts.bypassEtag ? { bypassEtag: true, bypassInFlight: true } : {}),
        }),
        summaryPromise,
        exploreModPromise,
      ]);
      if (callSig.aborted || getTasksCacheEpoch(client) !== startedEpoch) return;
      if (!append) syncTracker.markFetchSucceeded(res.serverSeq);
      if (coldSummary !== null) fetchedSummary = coldSummary;
      const mutatedMidFlight = taskMutationGen > startedTaskGen
        || approvalMutationGen > startedApprovalGen
        || getTasksMutationGen(client) > startedMutGen;

      if (!append && res.notModified && sentListRaw !== undefined && res.raw === sentListRaw && hasLoadedData && loadedModeKey === modeKey) {
        if (!mutatedMidFlight) loadedPageEtag = res.etag;
        const tabFlipped = applyColdSummaryTabIfNeeded(getEffectiveSummary());
        loading = false;
        errorMsg = null;
        renderAll();
        if (tabFlipped && fetchModeKey(latchedTab, route) !== loadedModeKey) {
          void load(false);
        } else if (isExplore) {
          void maybeLoadSupplementalFocus();
        }
        return;
      }

      const parsed = parseTasksListResponse(res.raw, parseOpts);
      if (!parsed) throw new Error('Invalid tasks list payload');
      if (!append) {
        loadedPageKey = pageKey;
        loadedPageRaw = mutatedMidFlight ? undefined : res.raw;
        loadedPageEtag = mutatedMidFlight ? null : res.etag;
      }
      if (!mutatedMidFlight) {
        const asOfSeq = res.serverSeq ?? undefined;
        void putTasksPage(client, cache, scope, {
          key: pageKey,
          scopeKey,
          kind: 'tasks',
          raw: res.raw,
          etag: res.etag,
          expectedEpoch: startedEpoch,
          ...(asOfSeq !== undefined ? { asOfSeq } : {}),
        });
      }
      const tabFlipped = applyParsed(parsed, true);
      loading = false;
      errorMsg = null;
      renderAll();
      if (tabFlipped && fetchModeKey(latchedTab, route) !== loadedModeKey) {
        void load(false);
      } else if (isExplore && !append) {
        void maybeLoadSupplementalFocus();
      }
    } catch (err: unknown) {
      if (callSig.aborted) return;
      loading = false;
      if (!append) syncTracker.markFetchFailed();
      if (err instanceof TaskApiError && err.status === 403) {
        if (!append) { loadedPageRaw = undefined; loadedPageEtag = null; }
        const st = getClientStore(client, false);
        if (st?.pageMirror.get(pageKey)?.scopeKey === scope.key) st.pageMirror.delete(pageKey);
        if (cache && typeof cache.deletePage === 'function' && cacheMatchesScope(cache, scope)) {
          void cache.deletePage(pageKey).catch(() => undefined);
        }
      }
      if (isOffline() || isTaskNetworkError(err)) {
        errorMsg = null;
        if (append) olderOfflineUncached = true;
        else if (!hasLoadedData) offlineUncached = true;
      } else {
        errorMsg = err instanceof Error ? err.message : String(err);
      }
      renderAll();
    } finally {
      if (reqAc === myAc) {
        reqAc = null; reqPromise = null; reqScopeKey = null;
        const alive = !sig.aborted && !myAc.signal.aborted;
        if (!reloadQ.finish(alive, (bp) => load(false, { bypassEtag: bp }))) {
          if (!sig.aborted && (pendingDeepLinkFocus || pendingDeepLinkTask)) flushPendingDeepLink();
          if (alive) syncNeedsYouHint();
        }
      }
      resolveReq();
    }
  }
  function scrollToNavKey(key: string, align: ScrollAlign = 'nearest'): HTMLElement | null {
    const entry = navByKey.get(key);
    if (entry?.path && entry.path.length > 0) {
      const lastIdx = entry.path.length - 1;
      for (let i = 0; i <= lastIdx; i += 1) {
        const [sid, itemKey] = entry.path[i]!;
        if (i < lastIdx) {
          const pm = virtHost.getMounted(sid, itemKey);
          if (!pm || pm.dataset['vpinned'] === 'true') {
            if (!virtHost.scrollToKey(sid, itemKey, 'start')) return null;
          }
        } else {
          const existing = virtHost.getMounted(sid, itemKey);
          if (existing && existing.dataset['vpinned'] !== 'true' && existing.dataset['navKey'] !== key) {
            const sub = existing.querySelector<HTMLElement>(`[data-nav-key="${escAttr(key)}"]`);
            if (sub) {
              if (!virtHost.isHidden()) {
                sub.scrollIntoView?.({ block: align });
                virtHost.sync(false);
              }
              return sub;
            }
          }
          const mounted = virtHost.scrollToKey(sid, itemKey, align);
          if (!mounted) return null;
          if (mounted.dataset['navKey'] === key) return mounted;
          const sub = mounted.querySelector<HTMLElement>(`[data-nav-key="${escAttr(key)}"]`);
          if (sub && !virtHost.isHidden()) {
            sub.scrollIntoView?.({ block: align });
            virtHost.sync(false);
          }
          return sub;
        }
      }
    }
    return contentEl.querySelector<HTMLElement>(`[data-nav-key="${escAttr(key)}"]`);
  }

  function revealNavKeyForSearch(key: string): HTMLElement | null {
    const el = scrollToNavKey(key, 'center');
    if (!el) return null;
    cursorKey = el.dataset['navKey'] ?? key;
    pinNavKey(cursorKey);
    syncSelectionAndCursor();
    return el;
  }

  // Reveal helper for PageSearchSource & deep links: auto-expands collapsed workstream or Pipeline row.
  function revealTaskRow(taskId: string, openDrawerFallback: boolean, align: ScrollAlign = 'center'): HTMLElement | null {
    const viewer = getViewer();
    if (latchedTab === 'pipeline') {
      const nyHit = contentEl.querySelector<HTMLElement>(`[data-part="needs-you"] [data-task-id="${escAttr(taskId)}"]`);
      const el = nyHit ?? pipelineCtrl?.revealTask(taskId) ?? contentEl.querySelector<HTMLElement>(`[data-task-id="${escAttr(taskId)}"]`);
      if (el) {
        cursorKey = el.dataset['navKey'] ?? `task:${taskId}`;
        syncSelectionAndCursor();
        return el;
      }
      if (openDrawerFallback) openTaskDrawer(taskId);
      return null;
    }
    let changed = false;
    const ep = computeExploreProjection(viewer);
    const ws = ep?.wsByTaskId.get(taskId);
    if (ep && ws && !expandedWorkstreams.has(ws.id) && ep.focusedWorkstreamId !== ws.id) {
      expandedWorkstreams.add(ws.id);
      changed = true;
    }
    if (changed) renderAll();
    const navKey = `task:${taskId}`;
    const entry = navByKey.get(navKey);
    const el = (entry?.path ? scrollToNavKey(navKey, align) : null)
      ?? contentEl.querySelector<HTMLElement>(`[data-task-id="${escAttr(taskId)}"]`);
    if (el) {
      cursorKey = el.dataset['navKey'] ?? navKey;
      pinNavKey(cursorKey);
      syncSelectionAndCursor();
      return el;
    }
    if (openDrawerFallback) openTaskDrawer(taskId);
    return null;
  }

  function revealTaskForSearch(taskId: string): HTMLElement | null {
    return revealTaskRow(taskId, true, 'center');
  }

  function focusDeepLinkTarget(el: HTMLElement): void {
    const ae = doc.activeElement;
    if (ae && ae !== doc.body && ae !== doc.documentElement && !contentEl.contains(ae)) return;
    if (isEditableElement(ae)) return;
    el.focus({ preventScroll: true });
  }

  function flushPendingDeepLink(): void {
    if (sig.aborted || flushingDeepLink || !hasLoadedData || !inTasksSig.peek()) return;
    if (!pendingDeepLinkFocus && !pendingDeepLinkTask) return;
    const settled = !loading && !reqAc;
    if (shell.dataset['loadState'] !== 'content') {
      if (settled) {
        pendingDeepLinkFocus = null;
        pendingDeepLinkTask = null;
      }
      return;
    }
    const largeBoard = virtHost.hasSections()
      || tasks.length > TASKS_VIRTUAL_THRESHOLD
      || (serverWorkstreams?.length ?? 0) > TASKS_VIRTUAL_THRESHOLD;
    if (!largeBoard) {
      if (settled) {
        pendingDeepLinkFocus = null;
        pendingDeepLinkTask = null;
      }
      return;
    }
    if (virtHost.isHidden()) return;
    flushingDeepLink = true;
    try {
      if (pendingDeepLinkFocus) {
        const foc = pendingDeepLinkFocus;
        if (route.focus !== foc) {
          pendingDeepLinkFocus = null;
        } else {
          let targetKey: string | null = null;
          let align: ScrollAlign = 'center';
          if (isBatchFocus(foc)) {
            const bid = (parseBatchFocusId(foc) ?? '').toLowerCase();
            const hit = navEntries.find((e) => e.key.toLowerCase() === `batch:batch:${bid}`);
            if (hit) { targetKey = hit.key; align = 'start'; }
          } else if (navByKey.has(`task:${foc}`)) {
            targetKey = `task:${foc}`;
          } else if (navByKey.has(`ws:${foc}`)) {
            targetKey = `ws:${foc}`;
            align = 'start';
          }
          const el = targetKey ? scrollToNavKey(targetKey, align) : null;
          if (el) {
            pendingDeepLinkFocus = null;
            if (targetKey && !navByKey.get(targetKey)?.path) {
              el.scrollIntoView?.({ block: align });
              virtHost.sync(false);
            }
            cursorKey = el.dataset['navKey'] ?? targetKey;
            pinNavKey(cursorKey);
            syncSelectionAndCursor();
            focusDeepLinkTarget(el);
          } else if (settled) {
            pendingDeepLinkFocus = null;
          }
        }
      }
      if (pendingDeepLinkTask) {
        const tid = pendingDeepLinkTask;
        if (route.task !== tid) {
          pendingDeepLinkTask = null;
        } else {
          const already = contentEl.querySelector<HTMLElement>(`[data-task-id="${escAttr(tid)}"]`);
          const align: ScrollAlign = already && already.dataset['vpinned'] !== 'true' ? 'nearest' : 'center';
          const el = revealTaskRow(tid, false, align);
          if (el) {
            pendingDeepLinkTask = null;
            if (!navByKey.get(`task:${tid}`)?.path) {
              el.scrollIntoView?.({ block: align });
              virtHost.sync(false);
            }
            focusDeepLinkTarget(el);
          } else if (settled) {
            pendingDeepLinkTask = null;
          }
        }
      }
    } finally {
      flushingDeepLink = false;
    }
  }

  // Keyboard navigation (`1`/`2`, `j`/`k`, `ArrowDown`/`ArrowUp`, `Enter`, `/`, `Escape`; `3` unbound).
  function getNavigableKeys(): readonly string[] {
    if (!virtHost.hasSections()) {
      return [...contentEl.querySelectorAll<HTMLElement>('[data-nav-key]')]
        .filter((el) => !isTaskNodeHidden(el, contentEl))
        .map((el) => el.dataset['navKey'] ?? '')
        .filter(Boolean);
    }
    return navEntries.map((e) => e.key);
  }

  function resolveActiveCursorEl(): HTMLElement | null {
    if (!cursorKey) return null;
    const entry = navByKey.get(cursorKey);
    const mounted = contentEl.querySelector<HTMLElement>(`[data-nav-key="${escAttr(cursorKey)}"]`);
    if (mounted) return isTaskNodeHidden(mounted, contentEl) ? null : mounted;
    if (!entry?.path) return null;
    const el = scrollToNavKey(cursorKey, 'nearest');
    return el && !isTaskNodeHidden(el, contentEl) ? el : null;
  }

  function moveCursor(delta: 1 | -1): void {
    const keys = getNavigableKeys();
    if (keys.length === 0) return;
    const curIdx = cursorKey ? keys.indexOf(cursorKey) : -1;
    const nextIdx = curIdx < 0
      ? (delta > 0 ? 0 : keys.length - 1)
      : Math.max(0, Math.min(keys.length - 1, curIdx + delta));
    const nextKey = keys[nextIdx]!;
    const entry = navByKey.get(nextKey);
    const target = scrollToNavKey(nextKey, 'nearest');
    if (!target) return;
    const prevCursor = cursorKey;
    cursorKey = target.dataset['navKey'] ?? nextKey;
    if (prevCursor && prevCursor !== cursorKey && isTaskNavKey(prevCursor)) {
      prefetcher.cancelDwell('focus', prevCursor.slice(5));
    }
    pinNavKey(cursorKey);
    syncSelectionAndCursor();
    target.focus({ preventScroll: true });
    prefetcher.dwell(isTaskNavKey(cursorKey) ? cursorKey.slice(5) : '', 'focus');
    if (!entry?.path) {
      target.scrollIntoView?.({ block: 'nearest' });
      if (virtHost.hasSections()) {
        virtHost.sync(false);
      } else if (typeof target.getBoundingClientRect === 'function' && typeof scrollEl.getBoundingClientRect === 'function') {
        const stuck = contentEl.querySelectorAll<HTMLElement>('[data-imp-sticky-stuck="true"]');
        if (stuck.length > 0) {
          let maxBottom = scrollEl.getBoundingClientRect().top;
          for (const h of stuck) {
            const hb = h.getBoundingClientRect().bottom;
            if (hb > maxBottom) maxBottom = hb;
          }
          const tr = target.getBoundingClientRect();
          if (tr.top < maxBottom && scrollEl.scrollTop > 0) {
            scrollEl.scrollTop = Math.max(0, scrollEl.scrollTop - (maxBottom - tr.top) - 4);
          }
        }
      }
    }
  }

  function activateNavRow(el: HTMLElement): void {
    if (el.classList.contains('tp-item-row')) {
      el.click();
      return;
    }
    const key = el.dataset['navKey'] ?? '';
    if (isTaskNavKey(key)) {
      openTaskDrawer(key.slice(5), key);
    } else {
      el.click();
    }
  }

  function openPageSearch(): void {
    if (requestPageSearch({ scopeRoot: shell, actionId: 'filter' })) return;
    if (!filterBar.hidden) {
      (filterBox.inputElement ?? filterBox).focus({ preventScroll: true });
    }
  }

  function stepTransientEscape(): boolean {
    if (shell.dataset['inShell'] === 'true' && filterBox.open) {
      filterBox.close('escape');
      return true;
    }
    if (openDecideKeys.size > 0) {
      const keys = [...openDecideKeys];
      openDecideKeys.clear();
      let needsFull = false;
      for (const key of keys) {
        const card = findNeedsYouCard(key);
        if (card && !syncCardDecidePanel(card, key)) needsFull = true;
      }
      if (needsFull) {
        lastBodyKey = '';
        renderAll();
      } else {
        virtHost.remeasure();
      }
      return true;
    }
    if (latchedTab === 'explore' && !route.task && !route.focus && simulatedGateIds.size > 0) {
      simulatedGateIds.clear();
      renderAll();
      return true;
    }
    return false;
  }

  function stepEscape(): boolean {
    if (stepTransientEscape()) return true;
    if (latchedTab === 'pipeline' && !route.task && pipelineCtrl?.stepEscape()) return true;
    if (route.task) {
      closeTaskDrawer();
      return true;
    }
    if (latchedTab === 'pipeline' && pipelineCtrl?.stepEscape()) return true;
    if (route.focus) {
      const cur = isBatchFocus(route.focus) ? undefined : tasks.find((t) => t.id === route.focus);
      const parentId = cur?.parent_id && cur.parent_id !== route.focus ? cur.parent_id : '';
      route = { ...route, focus: parentId };
      navigatePatch({ focus: parentId }, true);
      renderAll();
      return true;
    }
    if (shell.dataset['inShell'] !== 'true' && (hasFilterSig.peek() || filterBox.active || filterBox.value.length > 0)) {
      const prev = doc.activeElement;
      topbar.dismiss(false);
      clearAllFilters(false);
      recoverFilterFocus(doc, prev, shell);
      return true;
    }
    return false;
  }

  const hasBlockingOverlay = (): boolean => Boolean(createDlg.open) || hasTasksBlockingOverlay(doc, shell);
  const isBlockedKeyTarget = (rawTarget: Element | null, isPlainEsc = false): boolean => {
    const impSel = rawTarget?.closest?.('imp-select') as (ImpSelect | null) | undefined;
    return Boolean(
      isEditableElement(rawTarget)
      || isRovingTypeaheadActive(rawTarget)
      || rawTarget?.closest?.('imp-omnibox, imp-composer, imp-filter-box, [data-focus-capture]:not([data-focus-capture="false"])')
      || (impSel && (!isPlainEsc || impSel.open || impSel.hasAttribute('open'))),
    );
  };

  // Remappable chords live in packages/tasks/plugin.toml [[ui.shortcuts]] over the shared Workbench KeyEngine.
  const registerBoardCmd = typeof host?.registerCommand === 'function'
    ? (spec: CommandSpec): void => { host.registerCommand!(spec, sig); }
    : typeof ctx.registerCommand === 'function'
      ? (spec: CommandSpec): void => { ctx.registerCommand(spec); }
      : null;
  if (registerBoardCmd) {
    const cmds = [
      ['tasks.tab.pipeline', 'Tasks: Pipeline', 'Switch to the Pipeline Tasks tab.', () => setTab('pipeline')],
      ['tasks.tab.explore', 'Tasks: Explore', 'Switch to the Explore Tasks tab.', () => setTab('explore')],
      ['tasks.search', 'Tasks: Search', 'Open page-scoped Tasks search.', () => openPageSearch()],
      ['tasks.cursor.next', 'Tasks: Next row', 'Move cursor to the next visible Tasks row.', () => moveCursor(1)],
      ['tasks.cursor.prev', 'Tasks: Previous row', 'Move cursor to the previous visible Tasks row.', () => moveCursor(-1)],
      ['tasks.row.open', 'Tasks: Open row', 'Open or toggle the active Tasks row.', () => {
        const el = resolveActiveCursorEl();
        if (el) activateNavRow(el);
      }],
    ] as const;
    for (const [id, title, description, fn] of cmds) {
      registerBoardCmd({
        id,
        title,
        description,
        category: 'Tasks',
        door: 'read',
        capabilities: ['ui.navigate'],
        run: (_args: Record<string, unknown>, cmdCtx?: CommandContext) => {
          if (sig.aborted || !inTasksSig.peek()) return { value: false };
          if (cmdCtx?.source === 'keyboard') {
            const t = cmdCtx.target ?? doc.activeElement;
            if (isBlockedKeyTarget(t) || isEditableElement(doc.activeElement) || hasBlockingOverlay()) return { value: false };
          }
          fn();
          return { value: true };
        },
      });
    }
  }

  const handledKeyEvents = new WeakSet<Event>();
  const onBoardKeyDown = (ev: KeyboardEvent): void => {
    if (handledKeyEvents.has(ev)) return;
    handledKeyEvents.add(ev);
    if (sig.aborted || !inTasksSig.peek()) return;
    if (ev.defaultPrevented || isImeComposing(ev)) return;
    if (ev.ctrlKey || ev.metaKey || ev.altKey) return;
    const rawTarget = (ev.target instanceof Element ? ev.target : null) ?? doc.activeElement;
    const isPlainEsc = ev.key === 'Escape' && !ev.shiftKey;
    if (isBlockedKeyTarget(rawTarget, isPlainEsc) || hasBlockingOverlay()) return;
    if ((ev.key === 'ArrowDown' || ev.key === 'ArrowUp') && rawTarget && scrollEl.contains(rawTarget)) {
      ev.preventDefault();
      moveCursor(ev.key === 'ArrowDown' ? 1 : -1);
      return;
    }
    if (ev.key === 'Enter' && !ev.shiftKey) {
      if (rawTarget instanceof HTMLElement && rawTarget.dataset['navKey'] && contentEl.contains(rawTarget)) {
        ev.preventDefault();
        activateNavRow(rawTarget);
        return;
      }
      if (isInteractiveElement(rawTarget)) return;
      const active = resolveActiveCursorEl();
      if (active) {
        ev.preventDefault();
        activateNavRow(active);
      }
      return;
    }
    if (isPlainEsc && stepEscape()) {
      ev.preventDefault();
    }
  };
  shell.addEventListener('keydown', onBoardKeyDown, { signal: sig });
  doc.addEventListener('keydown', onBoardKeyDown, { signal: sig });
  doc.addEventListener('imp-workbench-escape', (ev: Event) => {
    if (sig.aborted || !inTasksSig.peek() || ev.defaultPrevented || hasBlockingOverlay()) return;
    if (stepTransientEscape()) ev.preventDefault();
  }, { signal: sig });

  const stopTopbar = effect(() => {
    topbar.sync({
      inTasks: inTasksSig.value,
      hideTrigger: hasTaskSig.value && isMobileSig.value,
      activeTab: activeTabSig.value,
    });
  });

  const releaseLease = acquireTasksCacheLease(client, 'board', {
    scope: initScope,
    onWipe: (reason) => {
      if (reason !== 'auth' && reason !== 'purge') return;
      cancelActiveLoad();
      resetBoardState();
      if (reason === 'auth') {
        persistedFilters.value = null;
        errorMsg = 'Authentication required.';
      }
      syncTracker.markFetchFailed();
      if (!sig.aborted) renderAll();
    },
  });
  const unregisterSeedProvider = registerTasksBoardSeedProvider(
    client,
    (taskId, scope) => {
      if (sig.aborted || scope.key !== getScope().key) return null;
      return lookupBoardSeedRow(taskId);
    },
    (scope) => {
      if (sig.aborted || !hasLoadedData || scope.key !== lastScopeKey || scope.key !== getScope().key) return null;
      return tasks;
    },
  );

  const stopDetailCount = effect(() => {
    void mountedDetailCount.value;
    if (boardInitialized && route.task) syncInlineDrawer();
  });

  const unsubParams = ctx.params.subscribe((raw) => {
    if (!boardInitialized) return;
    const nextScope = getScope();
    const scopeChanged = nextScope.key !== lastScopeKey;
    if (scopeChanged) {
      lastScopeKey = nextScope.key;
      syncTasksCacheScope(client, nextScope);
      cancelActiveLoad();
      resetBoardState();
      syncTracker.reset(syncSig?.peek() ?? null);
    }
    const wasInTasks = inTasksSig.peek();
    const nextInTasks = isTasksViewParam(raw);
    if (!nextInTasks) {
      cancelSearchDebounce();
      prefetcher.cancelAll();
      pipelineCtrl?.setActive(false);
      virtHost.setActive(false);
      cancelStickyMeasure();
      stickyBoard.setActive(false);
      if (shell.dataset['paneHidden'] !== 'true') shell.dataset['paneHidden'] = 'true';
      if (wasInTasks) inTasksSig.value = false;
      if (scopeChanged) renderAll();
      return;
    }
    let next = parseTasksBoardParams(raw);
    const prevMode = fetchModeKey(latchedTab, route);
    const prevFocus = route.focus;
    const prevTask = route.task;
    const prevTab = latchedTab;

    if (!prevTask && next.task && drawerReturnScrollTop === null) {
      snapshotDrawerOrigin(cursorKey ?? `task:${next.task}`);
    }

    if (next.tab && next.tab !== lastExplicitParamTab) {
      lastExplicitParamTab = next.tab;
      userPickedTab = true;
      tabLatched = true;
      latchedTab = next.tab;
    } else if (!next.tab) {
      const hadExplicitTab = lastExplicitParamTab !== '';
      lastExplicitParamTab = '';
      if (next.focus && next.focus !== prevFocus) {
        latchedTab = isPipelineDrawerFocus(next.focus) ? 'pipeline' : 'explore';
        tabLatched = true;
      } else if (hadExplicitTab) {
        const s = getEffectiveSummary();
        latchedTab = resolveInitialTasksTab('', getEffectiveDefaultTab(s), s, next.focus);
        tabLatched = true;
      }
    }

    let replacePatch: Record<string, string> | null = null;
    if (next.needsTabRedirect) {
      replacePatch = tabRedirectPatch(raw, next.tab);
    }
    if (!wasInTasks && !next.filter) {
      const saved = loadTabFilter(latchedTab);
      if (saved.filter && saved.scope === next.scope && saved.status === next.status && saved.q === next.q) {
        next = { ...next, filter: saved.filter };
        replacePatch = { ...(replacePatch ?? {}), filter: saved.filter };
      }
    } else if (wasInTasks && prevTab === latchedTab) {
      saveTabFilter(latchedTab, filterOfRoute(next));
    }

    const prevRoute = route;
    const externalQChanged = next.q !== prevRoute.q;
    route = next;
    if (externalQChanged) {
      cancelSearchDebounce();
      lastSyncedQ = next.q;
      if (filterBox.value !== next.q) filterBox.value = next.q;
    }

    if (next.focus !== prevFocus) {
      pendingDeepLinkFocus = next.focus || null;
    }
    if (next.task !== prevTask) {
      if (next.task) {
        if (lastLocalOpenedTask === next.task) {
          lastLocalOpenedTask = null;
          pendingDeepLinkTask = null;
        } else {
          pendingDeepLinkTask = next.task;
        }
      } else {
        lastLocalOpenedTask = null;
        pendingDeepLinkTask = null;
      }
    }

    const tabHasData = latchedTab === 'pipeline' ? Boolean(pipelineCtrl?.getData()) : hasLoadedData;
    const needLoad = scopeChanged
      || (latchedTab === 'pipeline' && pipelineDirtyWhileInactive)
      || prevMode !== fetchModeKey(latchedTab, route)
      || (!tabHasData && !reqAc && !offlineUncached && !errorMsg && !(latchedTab === 'pipeline' && pipelineLoadPromise));
    const sameView = prevTab === latchedTab && next.focus === prevRoute.focus && next.scope === prevRoute.scope
      && next.status === prevRoute.status && next.filter === prevRoute.filter && next.q === prevRoute.q
      && next.lens === prevRoute.lens && next.horizon === prevRoute.horizon
      && next.window === prevRoute.window && next.stage === prevRoute.stage && next.section === prevRoute.section
      && (next.store ?? '') === (prevRoute.store ?? '');
    const taskOnlyChange = !needLoad && wasInTasks && !scopeChanged && (lastBodyKey !== '' || latchedTab === 'pipeline') && sameView;

    if (!wasInTasks) {
      if (shell.dataset['paneHidden'] !== undefined) delete shell.dataset['paneHidden'];
      syncMobileFlag();
    }
    if (!wasInTasks || !sameView || next.task !== prevTask) yieldNav(next.task);
    batch(() => {
      if (!inTasksSig.peek()) inTasksSig.value = true;
      if (!wasInTasks) {
        virtHost.setActive(true, false);
        stickyBoard.setActive(true);
      }
      if (needLoad) void load(false);
      else if (latchedTab === 'pipeline') pipelineCtrl?.syncNeedsYou();
      else if (latchedTab === 'explore' && next.focus && next.focus !== prevFocus) void maybeLoadSupplementalFocus();
      if (taskOnlyChange) {
        const nextHasTask = Boolean(route.task);
        if (hasTaskSig.peek() !== nextHasTask) hasTaskSig.value = nextHasTask;
        if (latchedTab === 'pipeline') pipelineCtrl?.syncRoute(currentPipelineRoute());
        syncSelectionAndCursor();
        flushPendingDeepLink();
        syncInlineDrawer();
      } else {
        renderAll(needLoad ? { skipPipelineReload: true } : undefined);
      }
      if (replacePatch) navigatePatch(replacePatch, true);
    });
    if (!wasInTasks && virtHost.hasSections()) virtHost.sync(false);
    if (prevTask && !next.task) restoreAfterDrawerClose();
    if (taskOnlyChange && next.task !== prevTask) syncNeedsYouHint();
  });

  const stopEpoch = effect(() => {
    const ep = tasksMutationEpoch.value;
    if (ep === lastEpoch) return;
    lastEpoch = ep;
    untrack(() => { void load(false, { trailing: true, bypassEtag: true }); });
  });

  let lastSummaryTuple: readonly unknown[] = [
    initSummary?.truncated, initSummary?.runningCount, initSummary?.done30mCount,
    initSummary?.done24hCount, initSummary?.stageCounts, initSummary?.holdCounts, initSummary?.mergeTrain,
    initSummary?.needsYouCounts, initSummary?.pendingToolAccessCount, initSummary?.proposalCount, initSummary?.attentionCount,
  ];
  const stopSummary = host?.summarySignal
    ? effect(() => {
        const s = host.summarySignal!.value;
        if (s === null) return;
        const flipped = applyColdSummaryTabIfNeeded(s);
        const nextTuple: readonly unknown[] = [
          s.truncated, s.runningCount, s.done30mCount, s.done24hCount, s.stageCounts, s.holdCounts, s.mergeTrain,
          s.needsYouCounts, s.pendingToolAccessCount, s.proposalCount, s.attentionCount,
        ];
        if (flipped || !sameTaskValue(lastSummaryTuple, nextTuple)) {
          lastSummaryTuple = nextTuple;
          untrack(() => {
            if (flipped && fetchModeKey(latchedTab, route) !== loadedModeKey) void load(false);
            else if (latchedTab === 'pipeline') {
              if (!inTasksSig.peek()) pipelineDirtyWhileInactive = true;
              else pipelineCtrl?.syncNeedsYou(true);
            }
            renderAll();
          });
        }
      })
    : null;

  let firstSyncRun = true;
  let lastSyncPhase = initSyncSnap?.phase;
  const scheduleDeltaReload = (): void => {
    boardDeltaGen += 1;
    if (latchedTab === 'pipeline' && !inTasksSig.peek()) {
      pipelineDirtyWhileInactive = true;
      return;
    }
    reloadT.schedule(true);
  };
  const stopDelta = typeof host?.subscribeStoreDelta === 'function'
    ? host.subscribeStoreDelta((ev) => {
        if (!sig.aborted && isTasksRelevantDelta(ev)) scheduleDeltaReload();
      }, sig)
    : subscribeTasksScoped(ctx.subscribeScopedDelta, ['goal:', 'goal-'], ['goal'], () => {
        if (!sig.aborted) scheduleDeltaReload();
      }, sig);
  if (typeof doc.addEventListener === 'function') {
    doc.addEventListener('visibilitychange', () => {
      if (sig.aborted || reloadT.hidden()) return;
      if (virtHost.hasSections() && inTasksSig.peek()) virtHost.sync(false);
      if (reloadT.takeDirty()) reloadT.schedule(false);
      else syncNeedsYouHint();
    }, { signal: sig });
  }
  const stopSync = syncSig
    ? effect(() => {
        const sync = syncSig.value;
        const becameLive = lastSyncPhase !== 'live' && sync.phase === 'live';
        lastSyncPhase = sync.phase;
        if (firstSyncRun) {
          firstSyncRun = false;
          return;
        }
        const decision = syncTracker.observe(sync);
        if (decision.action === 'auth_required') {
          persistedFilters.value = null;
          clearTasksMemoryCache(client, 'auth', getCache());
          return;
        }
        const nextScope = getScope(sync.storeId);
        const scopeChanged = decision.action === 'store_changed' || nextScope.key !== lastScopeKey;
        if (scopeChanged) {
          lastScopeKey = nextScope.key;
          syncTasksCacheScope(client, nextScope);
          cancelActiveLoad();
          resetBoardState();
          syncTracker.reset(sync);
          reloadT.markLoaded();
          untrack(() => { void load(false); });
          return;
        }
        if (decision.recoveredLive) invalidateTasksDetailFreshness(client);
        if (decision.action === 'none' || (hasDeltaFilter && !decision.recoveredLive)) {
          if (becameLive && hasLoadedData) syncNeedsYouHint();
          return;
        }
        if (decision.recoveredLive) olderOfflineUncached = false;
        reloadT.schedule(!decision.recoveredLive);
      })
    : null;

  let firstOutbox = true;
  const stopOutbox = outboxState
    ? effect(() => {
        const ob = outboxState.outbox.value;
        if (ob.length > 0) void isTasksSyncOffline(syncSig?.value ?? outboxState.sync.value);
        if (firstOutbox) { firstOutbox = false; return; }
        if (sig.aborted) return;
        untrack(() => { reproject(); });
      })
    : null;

  if (typeof doc.addEventListener === 'function') {
    doc.addEventListener(TASKS_TOOL_ACCESS_SYNC_EVENT, (ev: Event) => {
      if (sig.aborted) return;
      const detail = (ev as CustomEvent<{
        readonly kind?: string;
        readonly id?: string;
        readonly storeId?: string;
        readonly source?: string;
      } | undefined>).detail;
      if (!detail || detail.source === 'tasks') return;
      const curStore = (getStoreId() ?? 'default').trim() || 'default';
      if (detail.storeId && detail.storeId !== curStore) return;
      if (detail.kind === 'resolved' && detail.id) {
        markApprovalResolved(detail.id);
        dismissApprovalLocal(detail.id);
      } else if (detail.kind === 'requested' && detail.id) {
        resolvedApprovalGen.delete(detail.id);
      }
      reloadT.schedule(false, 60);
    }, { signal: sig });
  }

  let disposed = false;
  const dispose = (): void => {
    if (disposed) return;
    disposed = true;
    unsubParams();
    stopTopbar();
    stopDetailCount();
    stopEpoch();
    stopSummary?.();
    stopSync?.();
    stopDelta?.();
    stopOutbox?.();
    prefetcher.dispose();
    virtHost.dispose();
    cardCache.clear();
    approvalCardCache.clear();
    shellCache.clear();
    ageMap.clear();
    navEntries = [];
    navByKey.clear();
    dataRev = null;
    storeReader.dispose();
    if (searchDebounce) clearTimeout(searchDebounce);
    reloadT.cancel();
    if (nudgeTimer) clearTimeout(nudgeTimer);
    skel.clear();
    inlineDrawerHandle?.dispose();
    inlineDrawerHandle = null;
    pipelineCtrl?.dispose();
    pipelineCtrl = null;
    boardToasts.clear();
    cancelActiveLoad();
    unregisterSeedProvider();
    releaseLease();
    storeEpochAc.abort();
    ac.abort();
    shell.remove();
  };

  registerPageSearch(shell, {
    id: 'tasks.board',
    label: 'Search Tasks',
    placeholder: 'Search tasks or #tag\u2026',
    version: searchVersion,
    filterActive: hasFilterSig,
    getTags: () => {
      if (latchedTab === 'pipeline' && pipelineCtrl) return pipelineCtrl.getSearchTags();
      if (latchedTab === 'explore') {
        const em = getExploreMod();
        const ep = em ? computeExploreProjection(getViewer()) : null;
        if (em && ep) return em.buildExploreSearchTags(ep.facets);
      }
      return TASK_SEARCH_TAGS;
    },
    getFilter: () => route.q,
    applyFilter: (q) => {
      cancelSearchDebounce();
      const next: TaskFilterState = { ...currentFilterState(), q };
      topbar.dismiss(hasActiveBoardFilter(next));
      applyFilterState(next, { replace: true });
    },
    clearFilter: () => {
      topbar.dismiss(false);
      if (latchedTab === 'pipeline') {
        clearPipelineFilters(false);
        return;
      }
      clearAllFilters(false);
    },
    getItems: (query?: string) => {
      if (latchedTab === 'pipeline') {
        return pipelineCtrl ? pipelineCtrl.getSearchItems(typeof query === 'string' ? query : '') : [];
      }
      const viewer = getViewer();
      const entries: Array<{ readonly task: TaskRow; readonly category: string; readonly workstream?: string }> = [];
      const ep = computeExploreProjection(viewer);
      if (ep) {
        for (const ws of ep.workstreams) {
          for (const tid of ws.task_ids) {
            const t = ep.byId.get(tid);
            if (!t) continue;
            if (ep.hasTaskFilter && !ep.matchedTaskIds.has(tid)) continue;
            entries.push({ task: t, category: ws.title, workstream: ws.title });
          }
        }
      }
      return buildTaskSearchItems(entries, {
        ...(viewer ? { viewerHandle: viewer } : {}),
        formatStatus: statusLabel,
        resolveTaskTarget: revealTaskForSearch,
        resolveProposalTarget: (id) =>
          revealNavKeyForSearch(`proposal:${id}`)
          ?? contentEl.querySelector<HTMLElement>(`[data-proposal-id="${escAttr(id)}"]`),
        resolvePeerTarget: (key) => revealNavKeyForSearch(key),
      });
    },
  }, sig);

  sig.addEventListener('abort', dispose, { once: true });
  recomputeTasks();
  boardInitialized = true;
  void load(false);
  if (lastBodyKey === '' && !sig.aborted) renderAll();
  if (pendingInitPatch) navigatePatch(pendingInitPatch, true);

  return {
    refresh: () => load(false),
    getActiveTab: () => latchedTab,
    setTab,
    dispose,
  };
}

export function registerBoardWidgets(registry: WidgetRegistry, host?: TasksBoardHost): void {
  ensureBoardComponents();
  if (isTasksOutboxState(host?.state)) {
    registerTaskOutboxExecutors({
      state: host.state,
      client: resolveTasksClient(host),
      ...(host.registerActionExecutor ? { registerActionExecutor: host.registerActionExecutor } : {}),
      onCommitted: () => bumpTasksMutationEpoch(host),
      ...(host.signal ? { signal: host.signal } : {}),
    });
  }
  registry.register(TASKS_BOARD_MANIFEST, {
    trust: 'first-party',
    replace: true,
    ...(host?.signal ? { signal: host.signal } : {}),
    factory(root: HTMLElement, ctx: WidgetContext): void {
      mountTasksBoard(root, ctx, host);
    },
  });
  registry.register(TASKS_DETAIL_MANIFEST, {
    trust: 'first-party',
    replace: true,
    ...(host?.signal ? { signal: host.signal } : {}),
    factory(root: HTMLElement, ctx: WidgetContext): void {
      mountTasksDetail(root, ctx, host);
    },
  });
}

// packages/tasks/ui — Tasks bottom-nav/rail slot, live attention badge watcher, `tasks.board`, & `tasks.detail`
// (`specs/tasks.md`).
// Zero cross-plugin imports: depends only on `@imp/core/*`, `@imp/components/*`, and structural Workbench host interfaces.

export const TASKS_NAV_SLOT_ID = 'tasks' as const;
export const TASKS_NAV_ORDER = 30;
export const TASKS_SUMMARY_PATH: string = ['', 'api', 'tasks', 'summary'].join('/');
export const DEFAULT_TASKS_BADGE_CAP = 99;

export type TasksBadgePreset =
  | 'in_progress'
  | 'needs_you'
  | 'waiting_on_me'
  | 'needs_decision'
  | 'attention'
  | 'active'
  | 'open'
  | 'custom'
  | 'none';

export type TasksBadgeConcreteTone = 'neutral' | 'accent' | 'ok' | 'warn' | 'danger';
export type TasksBadgeTone = 'auto' | TasksBadgeConcreteTone;

export interface TasksBadgeConfig {
  readonly preset: TasksBadgePreset;
  readonly tone: TasksBadgeTone;
  readonly cap: number;
  readonly hasExplicitPreset: boolean;
  readonly hasExplicitTone: boolean;
  readonly hasExplicitCap: boolean;
}

export interface TasksSummarySnapshot {
  readonly count: number | null;
  readonly hidden: boolean;
  readonly preset: TasksBadgePreset | null;
  readonly tone: TasksBadgeConcreteTone | null;
  readonly cap: number | null;
  readonly ariaLabel: string | null;
  readonly defaultTab?: TaskDefaultTabSetting | null;
  readonly inProgressCount: number | null;
  readonly blockedCount: number | null;
  readonly needsDecisionCount: number | null;
  readonly attentionCount: number | null;
  readonly proposalCount: number | null;
  readonly pendingToolAccessCount?: number | null;
  readonly activeCount: number | null;
  readonly openCount: number | null;
  readonly customCount: number | null;
  readonly total: number | null;
  readonly truncated: boolean;
  readonly needsYouCounts?: NeedsYouCounts | null;
  readonly stageCounts?: StageCounts | null;
  readonly holdCounts?: WorkHoldCounts | null;
  readonly todoReadyCount?: number | null;
  readonly supersededCount?: number | null;
  readonly runningCount?: number | null;
  readonly done30mCount?: number | null;
  readonly done24hCount?: number | null;
  readonly defaultDeferMs?: number | null;
  readonly mergeTrain?: MergeTrainSummary | null;
}

export interface TasksChromeSecondaryBadge {
  readonly tone: TasksBadgeConcreteTone;
  readonly count: number;
  readonly cap: number;
}

export interface TasksChromeIndicator {
  readonly tone: TasksBadgeConcreteTone;
  readonly count: number;
  readonly cap: number;
  readonly secondary?: TasksChromeSecondaryBadge;
  readonly tooltip: string;
  readonly ariaLabel: string;
}

export interface TasksPageUnwindContext {
  readonly state: {
    readonly edges?: (
      id: string,
      dir: 'out' | 'in' | 'both',
      kind?: string,
    ) => { readonly peek: () => readonly { readonly dst?: string }[] };
  };
}

export type TasksAuxTone = 'neutral' | 'accent' | 'ok' | 'warn' | 'danger';

export interface TasksAuxViewRow {
  readonly key: string;
  readonly label: string;
  readonly subtitle?: string;
  readonly value?: string;
  readonly badge?: string;
  readonly tone?: TasksAuxTone;
  readonly params?: Readonly<Record<string, string>>;
}

export interface TasksAuxViewSnapshot {
  readonly state: 'ready' | 'loading' | 'empty' | 'offline';
  readonly title: string;
  readonly badge?: string;
  readonly badgeTone?: TasksAuxTone;
  readonly rows?: readonly TasksAuxViewRow[];
  readonly emptyText?: string;
  readonly meta?: string;
  readonly actionLabel: string;
}

export interface TasksPageRuntimeHook {
  readonly id: 'tasks';
  readonly indicator: ReadonlySignal<TasksChromeIndicator | null>;
  readonly auxData?: ReadonlySignal<TasksAuxViewSnapshot | null>;
  readonly renderAuxView?: (container: HTMLElement, ctx: { readonly signal: AbortSignal }) => void;
  readonly parseSlashArgs?: (raw: string) => Readonly<Record<string, string>> | null;
  readonly onUnwindDetail?: (
    params: Readonly<Record<string, string>>,
    ctx: TasksPageUnwindContext,
  ) => Readonly<Record<string, string>> | null;
  readonly detailReplyCommandId?: string;
}

export interface TasksSlashAliasSpec {
  readonly slash: 'task';
  readonly title: '/task';
  readonly commandId: 'tasks.create';
  readonly description: string;
  readonly icon: 'plus';
  readonly parseArgs: (raw: string) => Readonly<Record<string, string>>;
}

export interface TasksWorkbenchPluginContribution {
  readonly plugin: 'tasks';
  readonly pageHooks: readonly [TasksPageRuntimeHook];
  readonly slashAliases: readonly [TasksSlashAliasSpec];
}

const TASK_ID_SLASH_RE = /^task-[a-z0-9][a-z0-9_-]*$/i;

/** Parses `/tasks [pipeline|explore|global|attention|<focus>]` slash command arguments. */
export function parseTasksSlashArgs(raw: string): Record<string, string> {
  const arg = raw.trim();
  if (!arg) return {};
  const lower = arg.toLowerCase();
  if (lower === 'global' || lower === 'pipeline') return { tab: 'pipeline' };
  if (lower === 'attention') return { tab: 'pipeline', filter: 'needs_you' };
  if (lower === 'explore') return { tab: 'explore' };
  if (lower.startsWith('pipeline ')) {
    const sub = arg.slice('pipeline '.length).trim();
    const subLc = sub.toLowerCase();
    if (subLc === '6h' || subLc === '24h' || subLc === '4d' || subLc === '7d') {
      return { tab: 'pipeline', window: subLc };
    }
    if (subLc.startsWith('lane:') || subLc.startsWith('batch:') || subLc.startsWith('kpi:')) {
      return { tab: 'pipeline', focus: sub };
    }
    return { tab: 'pipeline', stage: subLc };
  }
  return { focus: arg };
}

/** Parses `/task [task-<id>|<title>]` slash command arguments (open existing ID or quick-create title). */
export function parseTaskSlashArgs(raw: string): Record<string, string> {
  const arg = raw.trim();
  if (!arg) return {};
  if (TASK_ID_SLASH_RE.test(arg)) return { task: arg };
  return { title: arg };
}

/** Unwinds `tasks` detail route: closes open `task` drawer first (clearing `store_id`), resets `batch:`/`lane:`/`kpi:`, else walks `focus` up `subtask_of`. */
export function unwindTasksPageDetail(
  params: Readonly<Record<string, string>>,
  ctx: TasksPageUnwindContext,
): Readonly<Record<string, string>> | null {
  const curTask = params['task'] ?? '';
  if (curTask) {
    return params['store_id'] ? { task: '', store_id: '' } : { task: '' };
  }
  const curFocus = params['focus'] ?? '';
  if (!curFocus) return null;
  const focusLc = curFocus.toLowerCase();
  if (focusLc.startsWith('batch:') || focusLc.startsWith('lane:') || focusLc.startsWith('kpi:')) {
    return { focus: '' };
  }
  const rawDst = (ctx.state.edges?.(curFocus, 'out', 'subtask_of').peek()[0]?.dst ?? '').trim();
  const parentId = rawDst.startsWith('node:') ? rawDst.slice(5).trim() : rawDst;
  const nextFocus = parentId && parentId !== curFocus ? parentId : '';
  return { focus: nextFocus };
}

export interface TasksWorkbenchHost {
  readonly client?: Pick<ImpClient, 'fetch'>;
  readonly state?: { readonly sync: ReadonlySignal<SyncStatus | PluginSyncStatus> };
  readonly chromeSummary?: ReadonlySignal<ChromeSummarySnapshot | null>;
  readonly subscribeStoreDelta?: TasksSubscribeStoreDelta;
  readonly document?: Document | null;
  readonly offlineCache?: TasksOfflineCacheLike | null;
  readonly cacheScope?: TasksCacheScopeInput;
  readonly getViewerUserName?: () => string;
  readonly settingsSnapshot?: ReadonlySignal<unknown>;
  readonly view?: ReadonlySignal<string>;
  readonly directStore?: boolean | TasksDirectStoreConfig | undefined;
  readonly registerPlugin: (contribution: TasksWorkbenchPluginContribution) => () => void;
}

export interface TasksSummaryWatcherOptions {
  readonly client?: Pick<ImpClient, 'fetch'>;
  readonly state?: { readonly sync: ReadonlySignal<SyncStatus | PluginSyncStatus> };
  readonly chromeSummary?: ReadonlySignal<ChromeSummarySnapshot | null>;
  readonly subscribeStoreDelta?: TasksSubscribeStoreDelta;
  readonly document?: Document | null;
  readonly minRefreshIntervalMs?: number;
  readonly offlineCache?: TasksOfflineCacheLike | null;
  readonly cacheScope?: TasksCacheScopeInput;
  readonly getViewerUserName?: () => string;
  readonly settingsSnapshot?: ReadonlySignal<unknown>;
  readonly view?: ReadonlySignal<string>;
  readonly initialSummary?: TasksSummarySnapshot | null;
  readonly initialPreset?: TasksBadgePreset;
  readonly initialTone?: TasksBadgeTone;
  readonly initialCap?: number;
  readonly pollOnSeq?: boolean;
  readonly signal?: AbortSignal;
  readonly directStore?: boolean | TasksDirectStoreConfig | undefined;
}

export interface TasksSummaryWatcher {
  readonly summary: ReadonlySignal<TasksSummarySnapshot | null>;
  readonly preset: ReadonlySignal<TasksBadgePreset>;
  readonly config: ReadonlySignal<TasksBadgeConfig>;
  readonly indicator: ReadonlySignal<TasksChromeIndicator | null>;
  refresh: (forceProbe?: boolean) => Promise<void>;
  setSummary: (next: TasksSummarySnapshot | null) => void;
  setPreset: (next: TasksBadgePreset) => void;
  setTone: (next: TasksBadgeTone) => void;
  setCap: (next: number) => void;
  dispose: () => void;
}

const VALID_PRESETS: ReadonlySet<TasksBadgePreset> = new Set([
  'in_progress',
  'needs_you',
  'waiting_on_me',
  'needs_decision',
  'attention',
  'active',
  'open',
  'custom',
  'none',
]);

const VALID_TONES: ReadonlySet<TasksBadgeConcreteTone> = new Set([
  'neutral',
  'accent',
  'ok',
  'warn',
  'danger',
]);

const DEFAULT_PRESET_TONE: Readonly<Record<TasksBadgePreset, TasksBadgeConcreteTone>> = frz({
  in_progress: 'accent',
  needs_you: 'warn',
  waiting_on_me: 'warn',
  needs_decision: 'warn',
  attention: 'warn',
  active: 'accent',
  open: 'neutral',
  custom: 'accent',
  none: 'neutral',
});


function readNonNegInt(v: unknown): number | null {
  if (typeof v !== 'number' || !Number.isFinite(v) || v < 0) return null;
  return Math.floor(v);
}

function clampBadgeCap(raw: unknown): number | null {
  if (typeof raw !== 'number' || !Number.isFinite(raw)) return null;
  const n = Math.floor(raw);
  if (n < 1) return 1;
  if (n > 999) return 999;
  return n;
}

function parsePresetOrNull(raw: unknown): TasksBadgePreset | null {
  if (typeof raw !== 'string') return null;
  const clean = raw.trim().toLowerCase() as TasksBadgePreset;
  return VALID_PRESETS.has(clean) ? clean : null;
}

function parseConcreteToneOrNull(raw: unknown): TasksBadgeConcreteTone | null {
  if (typeof raw !== 'string') return null;
  const clean = raw.trim().toLowerCase() as TasksBadgeConcreteTone;
  return VALID_TONES.has(clean) ? clean : null;
}

/** Normalizes `[plugins.tasks.badge].preset` config strings (`'in_progress'` default). */
export function normalizeTasksBadgePreset(raw: unknown): TasksBadgePreset {
  return parsePresetOrNull(raw) ?? 'in_progress';
}

/** Normalizes `[plugins.tasks.badge].tone` config strings (`'auto'` default). */
export function normalizeTasksBadgeTone(raw: unknown): TasksBadgeTone {
  if (typeof raw !== 'string') return 'auto';
  const clean = raw.trim().toLowerCase();
  if (clean === 'auto') return 'auto';
  return parseConcreteToneOrNull(clean) ?? 'auto';
}

/** Normalizes `[plugins.tasks.badge].cap` (`1..=999`, default `99`). */
export function normalizeTasksBadgeCap(raw: unknown): number {
  return clampBadgeCap(raw) ?? DEFAULT_TASKS_BADGE_CAP;
}

/** Builds the tasks summary URL with optional `store_id` query param for non-default stores. */
export function buildTasksSummaryUrl(storeId: string | undefined): string {
  const clean = (storeId ?? '').trim();
  if (!clean || clean === 'default') return TASKS_SUMMARY_PATH;
  return `${TASKS_SUMMARY_PATH}?store_id=${encodeURIComponent(clean)}`;
}

/** Parses `TaskBadgeSummary` (top-level, nested `badge`, or partial count fields). */
export function parseTasksSummaryPayload(raw: unknown): TasksSummarySnapshot | null {
  if (!isRecord(raw)) return null;
  const badge = isRecord(raw['badge']) ? raw['badge'] : raw;

  const count = readNonNegInt(badge['count']);
  const hidden = typeof badge['hidden'] === 'boolean' ? badge['hidden'] : count === 0;
  const preset = parsePresetOrNull(badge['preset']);
  const tone = parseConcreteToneOrNull(badge['tone']);
  const cap = clampBadgeCap(badge['cap']);
  const rawAria = badge['aria_label'] ?? badge['ariaLabel'];
  const ariaLabel = typeof rawAria === 'string' && rawAria.trim().length > 0 ? rawAria.trim() : null;
  const rawDefaultTab = raw['default_tab'] ?? raw['defaultTab'] ?? badge['default_tab'] ?? badge['defaultTab'];
  const defaultTab = typeof rawDefaultTab === 'string' ? normalizeDefaultTabSetting(rawDefaultTab) : null;

  const inProgressCount = readNonNegInt(
    badge['in_progress_count'] ?? badge['inProgressCount'] ?? raw['in_progress_count'] ?? raw['inProgressCount'],
  );
  const blockedCount = readNonNegInt(
    badge['blocked_count'] ?? badge['blockedCount'] ?? raw['blocked_count'] ?? raw['blockedCount'],
  );
  const needsDecisionCount = readNonNegInt(
    badge['needs_decision_count']
      ?? badge['needsDecisionCount']
      ?? raw['needs_decision_count']
      ?? raw['waiting_on_you']
      ?? raw['waitingOnYou'],
  );
  const attentionCount = readNonNegInt(
    badge['attention_count'] ?? badge['attentionCount'] ?? raw['attention_count'],
  );
  const proposalCount = readNonNegInt(
    badge['proposal_count'] ?? badge['proposalCount'] ?? raw['proposal_count'],
  );
  const pendingToolAccessCount = readNonNegInt(
    raw['pending_tool_access_count']
      ?? raw['pendingToolAccessCount']
      ?? badge['pending_tool_access_count']
      ?? badge['pendingToolAccessCount'],
  );
  const activeCount = readNonNegInt(
    badge['active_count'] ?? badge['activeCount'] ?? raw['active_count'] ?? raw['active'],
  );
  const openCount = readNonNegInt(
    badge['open_count'] ?? badge['openCount'] ?? raw['open_count'],
  );
  const customCount = readNonNegInt(
    badge['custom_count'] ?? badge['customCount'] ?? raw['custom_count'],
  );
  const total = readNonNegInt(badge['total'] ?? raw['total']);
  const truncated = Boolean(badge['truncated'] ?? raw['truncated']);
  const needsYouCounts = parseNeedsYouCounts(raw['needs_you_counts'] ?? raw['needsYouCounts']);
  const stageCounts = parseStageCounts(raw['stage_counts'] ?? raw['stageCounts']);
  const holdCounts = parseWorkHoldCounts(raw['hold_counts'] ?? raw['holdCounts']);
  const todoReadyCount = readNonNegInt(raw['todo_ready_count'] ?? raw['todoReadyCount']);
  const supersededCount = readNonNegInt(raw['superseded_count'] ?? raw['supersededCount']);
  const runningCount = readNonNegInt(raw['running_count'] ?? raw['runningCount']);
  const done30mCount = readNonNegInt(raw['done_30m_count'] ?? raw['done30mCount']);
  const done24hCount = readNonNegInt(raw['done_24h_count'] ?? raw['done24hCount']);
  const defaultDeferMs = readNonNegInt(raw['default_defer_ms'] ?? raw['defaultDeferMs']);
  const mergeTrain = parseMergeTrainSummary(raw['merge_train'] ?? raw['mergeTrain']);

  if (
    count === null
    && inProgressCount === null
    && blockedCount === null
    && needsDecisionCount === null
    && attentionCount === null
    && activeCount === null
    && openCount === null
    && customCount === null
    && needsYouCounts === null
    && pendingToolAccessCount === null
  ) {
    return null;
  }

  return frz({
    count,
    hidden,
    preset,
    tone,
    cap,
    ariaLabel,
    defaultTab,
    inProgressCount,
    blockedCount,
    needsDecisionCount,
    attentionCount,
    proposalCount,
    pendingToolAccessCount,
    activeCount,
    openCount,
    customCount,
    total,
    truncated,
    needsYouCounts,
    stageCounts,
    ...(holdCounts ? { holdCounts } : {}),
    todoReadyCount,
    ...(supersededCount !== null ? { supersededCount } : {}),
    runningCount,
    done30mCount,
    done24hCount,
    defaultDeferMs,
    mergeTrain,
  });
}

function collectBadgeFields(snap: unknown): readonly { readonly path: string; readonly value: unknown }[] {
  if (!isRecord(snap)) return [];
  const sections = snap['sections'];
  if (!Array.isArray(sections)) return [];
  const out: { readonly path: string; readonly value: unknown }[] = [];
  for (const sec of sections) {
    if (!isRecord(sec)) continue;
    const fields = sec['fields'];
    if (!Array.isArray(fields)) continue;
    for (const field of fields) {
      if (!isRecord(field)) continue;
      const path = typeof field['path'] === 'string' ? field['path'] : '';
      if (
        path === 'plugins.tasks.badge'
        || path.startsWith('plugins.tasks.badge.')
        || path === 'tasks.badge'
        || path.startsWith('tasks.badge.')
        || path === 'tasks.badge_preset'
        || path === 'plugins.tasks.badge_preset'
      ) {
        out.push({ path, value: field['effectiveValue'] });
      }
    }
  }
  return out;
}

/** Extracts `[plugins.tasks.badge]` preset, tone, and cap from Workbench `SettingsSnapshot`. */
export function resolveTasksBadgeConfigFromSettings(snap: unknown): TasksBadgeConfig {
  const fields = collectBadgeFields(snap);
  let preset: TasksBadgePreset = 'in_progress';
  let tone: TasksBadgeTone = 'auto';
  let cap = DEFAULT_TASKS_BADGE_CAP;
  let hasExplicitPreset = false;
  let hasExplicitTone = false;
  let hasExplicitCap = false;

  for (const { path, value } of fields) {
    if (
      path === 'plugins.tasks.badge.preset'
      || path === 'tasks.badge.preset'
      || path === 'tasks.badge_preset'
      || path === 'plugins.tasks.badge_preset'
    ) {
      preset = normalizeTasksBadgePreset(value);
      hasExplicitPreset = value !== undefined && value !== null;
    } else if (path === 'plugins.tasks.badge.tone' || path === 'tasks.badge.tone') {
      tone = normalizeTasksBadgeTone(value);
      hasExplicitTone = value !== undefined && value !== null;
    } else if (path === 'plugins.tasks.badge.cap' || path === 'tasks.badge.cap') {
      const clamped = clampBadgeCap(value);
      if (clamped !== null) {
        cap = clamped;
        hasExplicitCap = true;
      }
    }
  }

  return frz({ preset, tone, cap, hasExplicitPreset, hasExplicitTone, hasExplicitCap });
}

/** Stable signature of all `[plugins.tasks.badge]` settings fields for change-triggered re-fetch. */
export function resolveTasksBadgeSettingsSignature(snap: unknown): string {
  const fields = collectBadgeFields(snap);
  if (fields.length === 0) return '';
  return [...fields]
    .sort((a, b) => a.path.localeCompare(b.path))
    .map((f) => `${f.path}=${JSON.stringify(f.value ?? null)}`)
    .join(';');
}

/** Extracts `[plugins.tasks.badge].preset` from a rolled-up Workbench `SettingsSnapshot`. */
export function resolveTasksBadgePresetFromSettings(snap: unknown): TasksBadgePreset {
  return resolveTasksBadgeConfigFromSettings(snap).preset;
}

function formatPresetAriaLabel(preset: TasksBadgePreset, count: number): string {
  if (count < 1 || preset === 'none') return 'Tasks';
  switch (preset) {
    case 'in_progress':
      return `Tasks · ${count} in progress`;
    case 'needs_you':
      return `Tasks · ${count} need you`;
    case 'waiting_on_me':
      return `Tasks · ${count} waiting on you`;
    case 'needs_decision':
      return `Tasks · ${count} waiting on decision`;
    case 'attention':
      return `Tasks · ${count} need attention`;
    case 'active':
      return `Tasks · ${count} active`;
    case 'open':
      return `Tasks · ${count} open`;
    case 'custom':
      return `Tasks · ${count} matching`;
  }
}

function selectPresetCount(summary: TasksSummarySnapshot, preset: TasksBadgePreset): number | null {
  switch (preset) {
    case 'none':
      return 0;
    case 'in_progress':
      return summary.inProgressCount ?? (summary.preset === 'in_progress' ? summary.count : null);
    case 'needs_you':
      return summary.needsYouCounts?.total
        ?? (summary.preset === 'needs_you' ? summary.count : (summary.attentionCount ?? summary.pendingToolAccessCount ?? null));
    case 'waiting_on_me':
      return summary.needsYouCounts
        ? summary.needsYouCounts.decision + summary.needsYouCounts.review + summary.needsYouCounts.triage
        : (summary.preset === 'waiting_on_me' ? summary.count : (summary.needsDecisionCount ?? summary.pendingToolAccessCount ?? null));
    case 'needs_decision':
      return summary.needsDecisionCount
        ?? (summary.preset === 'needs_decision' ? summary.count : (summary.pendingToolAccessCount ?? null));
    case 'attention':
      return summary.attentionCount
        ?? summary.needsDecisionCount
        ?? (summary.preset === 'attention' ? summary.count : (summary.pendingToolAccessCount ?? null));
    case 'active':
      return summary.activeCount ?? (summary.preset === 'active' ? summary.count : null);
    case 'open':
      return summary.openCount
        ?? (summary.preset === 'open' ? summary.count : null)
        ?? (summary.needsDecisionCount !== null || summary.activeCount !== null
          ? (summary.needsDecisionCount ?? 0) + (summary.activeCount ?? 0)
          : null);
    case 'custom':
      return summary.customCount ?? (summary.preset === 'custom' ? summary.count : null);
  }
}

/** Pure projection from `(summary, config)` to the Workbench nav `ChromeIndicator`. */
export function buildTasksBadgeIndicator(
  summary: TasksSummarySnapshot | null,
  presetOrConfig: TasksBadgePreset | TasksBadgeConfig,
): TasksChromeIndicator | null {
  const cfg: TasksBadgeConfig = typeof presetOrConfig === 'string'
    ? {
        preset: presetOrConfig,
        tone: 'auto',
        cap: DEFAULT_TASKS_BADGE_CAP,
        hasExplicitPreset: true,
        hasExplicitTone: false,
        hasExplicitCap: false,
      }
    : presetOrConfig;

  const effectivePreset: TasksBadgePreset = cfg.hasExplicitPreset ? cfg.preset : (summary?.preset ?? cfg.preset);
  const effectiveCap = clampBadgeCap(cfg.hasExplicitCap ? cfg.cap : (summary?.cap ?? cfg.cap)) ?? DEFAULT_TASKS_BADGE_CAP;

  if (effectivePreset === 'none' || !summary) {
    return frz({
      tone: 'neutral',
      count: 0,
      cap: effectiveCap,
      tooltip: 'Tasks',
      ariaLabel: 'Tasks',
    });
  }

  const presetMatchesServer = summary.preset === null || summary.preset === effectivePreset;
  const presetCount = selectPresetCount(summary, effectivePreset);
  const rawCount = presetMatchesServer && summary.count !== null
    ? (summary.hidden ? 0 : summary.count)
    : (presetCount ?? 0);
  const count = Math.max(0, rawCount);

  const tone: TasksBadgeConcreteTone = cfg.hasExplicitTone && cfg.tone !== 'auto'
    ? cfg.tone
    : cfg.tone !== 'auto'
      ? cfg.tone
      : (presetMatchesServer && summary.tone ? summary.tone : DEFAULT_PRESET_TONE[effectivePreset]);

  // Brief owns the sole primary-nav attention badge (decisions + approvals); keep blocked and
  // approval counts on TasksSummarySnapshot for in-view surfaces rather than a secondary nav pill.
  const primaryLabel = presetMatchesServer && summary.ariaLabel && count > 0
    ? summary.ariaLabel
    : formatPresetAriaLabel(effectivePreset, count);

  return frz({
    tone,
    count,
    cap: effectiveCap,
    tooltip: primaryLabel,
    ariaLabel: primaryLabel,
  });
}

const clientViewerGetters = new WeakMap<Pick<ImpClient, 'fetch'>, () => string>();
const watcherEnsureMap = new WeakMap<TasksSummaryWatcher, () => Promise<TasksSummarySnapshot | null>>();

/**
 * Watches the tasks summary push/endpoint, scoped Store deltas, and `[plugins.tasks.badge]` settings.
 * Degrades cleanly on `404` (pre-M1.4 backend) to `count = 0` with zero console errors,
 * and re-fetches automatically on settings reloads, store switches, Store commits, or opening `Tasks`.
 */
export function createTasksSummaryWatcher(opts: TasksSummaryWatcherOptions = {}): TasksSummaryWatcher {
  if (opts.client && opts.directStore !== undefined) configureTasksDirectStore(opts.client, opts.directStore);
  const ac = new AbortController();
  const onOuterAbort = (): void => ac.abort();
  opts.signal?.addEventListener('abort', onOuterAbort, { once: true });

  const getCache = (): TasksOfflineCacheLike | null => getTasksOfflineCache(opts.offlineCache);
  const getScope = (storeId?: string, cache = getCache()): TasksCacheScope => {
    const viewer = opts.getViewerUserName?.() ?? (opts.client ? clientViewerGetters.get(opts.client)?.() : undefined);
    return resolveTasksCacheScope({
      ...(opts.client ? { client: opts.client } : {}),
      cache,
      ...(storeId !== undefined ? { storeId } : {}),
      ...(viewer ? { viewer } : {}),
      ...(opts.cacheScope ? { scope: opts.cacheScope } : {}),
    });
  };

  const summary = signal<TasksSummarySnapshot | null>(opts.initialSummary ?? null);
  const manualPreset = signal<TasksBadgePreset | null>(opts.initialPreset ?? null);
  const manualTone = signal<TasksBadgeTone | null>(opts.initialTone ?? null);
  const manualCap = signal<number | null>(
    opts.initialCap !== undefined ? normalizeTasksBadgeCap(opts.initialCap) : null,
  );

  const config = computed<TasksBadgeConfig>(() => {
    const fromSettings = resolveTasksBadgeConfigFromSettings(opts.settingsSnapshot?.value ?? null);
    return frz({
      preset: manualPreset.value ?? fromSettings.preset,
      tone: manualTone.value ?? fromSettings.tone,
      cap: manualCap.value ?? fromSettings.cap,
      hasExplicitPreset: manualPreset.value !== null || fromSettings.hasExplicitPreset,
      hasExplicitTone: (manualTone.value !== null && manualTone.value !== 'auto') || fromSettings.hasExplicitTone,
      hasExplicitCap: manualCap.value !== null || fromSettings.hasExplicitCap,
    });
  });
  const preset = computed<TasksBadgePreset>(() => config.value.preset);
  const indicator = computed<TasksChromeIndicator | null>(() =>
    buildTasksBadgeIndicator(summary.value, config.value),
  );

  const visDoc = opts.document !== undefined
    ? opts.document
    : (typeof document !== 'undefined' ? document : null);
  const hasDeltaFilter = typeof opts.subscribeStoreDelta === 'function';
  const minIntervalMs = Math.max(
    0,
    opts.minRefreshIntervalMs ?? (hasDeltaFilter ? 1_200 : 0),
  );
  let endpointMissing = false, disposed = false, lastRefreshStartedAt = 0;
  let inFlight: AbortController | null = null, inFlightPromise: Promise<void> | null = null;
  let inFlightScopeKey: string | null = null, inFlightScope: TasksCacheScope | null = null, inFlightSeq = -1, inFlightMutGen = -1;
  let pendingRefresh = false, pendingForceProbe = false, pendingBypassEtag = false, pendingWaiters: Array<() => void> = [];
  let cachedRaw: JsonValue | undefined, cachedEtag: string | null = null, cachedScopeKey: string | null = null, fetchedScopeKey: string | null = null;
  let timer: ReturnType<typeof setTimeout> | null = null, timerForceProbe = false, timerBypassEtag = false;
  let hiddenDirty = false, hiddenForceProbe = false, hiddenBypassEtag = false;
  const saveSummary = (sc: TasksCacheScope, cache: TasksOfflineCacheLike | null, raw: JsonValue, etag: string | null, epoch: number, seq: number | null): void => {
    if (opts.client && cache) void putTasksPage(opts.client, cache, sc, { key: tasksSummaryCacheKey(sc.storeId), scopeKey: 'snap', kind: 'snap', raw, etag, expectedEpoch: epoch, ...(seq !== null ? { asOfSeq: seq } : {}) });
  };

  const initSyncSnap = opts.state?.sync.peek() ?? null, syncTracker = createTasksSyncTracker(initSyncSnap);
  const flushPendingWaiters = (): void => { for (const r of pendingWaiters.splice(0)) r(); };
  const clearCachedSummary = (): void => { cachedRaw = undefined; cachedEtag = cachedScopeKey = fetchedScopeKey = null; };
  const resetScheduled = (): void => {
    if (timer !== null) { clearTimeout(timer); timer = null; }
    timerForceProbe = timerBypassEtag = hiddenDirty = hiddenForceProbe = hiddenBypassEtag = false;
  };

  const seedFromPeek = (scope: TasksCacheScope, cache: TasksOfflineCacheLike | null, storeId?: string): boolean => {
    const hit = peekTasksPage(opts.client, cache, tasksSummaryCacheKey(storeId), scope);
    if (!hit) return false;
    const parsed = parseTasksSummaryPayload(hit.raw);
    if (!parsed) return false;
    cachedRaw = hit.raw;
    cachedEtag = hit.etag;
    cachedScopeKey = scope.partitionKey;
    summary.value = parsed;
    return true;
  };

  const releaseLease = opts.client
    ? acquireTasksCacheLease(opts.client, 'watcher', {
        scope: getScope(initSyncSnap?.storeId),
        onWipe: (reason) => {
          if (reason !== 'auth' && reason !== 'purge') return;
          resetScheduled();
          pendingRefresh = false; pendingForceProbe = false; pendingBypassEtag = false;
          flushPendingWaiters();
          inFlight?.abort();
          inFlight = null; inFlightPromise = null; inFlightScopeKey = null; inFlightScope = null;
          clearCachedSummary();
          summary.value = null;
          syncTracker.markFetchFailed();
        },
      })
    : null;

  if (summary.peek() === null && !isTasksSyncAuthRequired(initSyncSnap)) {
    const initCache = getCache();
    seedFromPeek(getScope(initSyncSnap?.storeId, initCache), initCache, initSyncSnap?.storeId);
  }

  const runRefresh = async (
    forceProbe = false,
    rOpts: { readonly trailing?: boolean; readonly bypassEtag?: boolean } = {},
  ): Promise<void> => {
    if (disposed || ac.signal.aborted || !opts.client) return;
    if (endpointMissing && !forceProbe) return;
    const client = opts.client;
    const initSync = opts.state?.sync.peek();
    const cache = getCache();
    if (isTasksSyncAuthRequired(initSync)) { clearTasksMemoryCache(client, 'auth', cache); return; }
    const scope = getScope(initSync?.storeId, cache);
    syncTasksCacheScope(client, scope, { fromWatcher: true });
    const scopeKey = scope.partitionKey;
    if (cachedScopeKey !== null && cachedScopeKey !== scopeKey) {
      clearCachedSummary();
      summary.value = null;
    }
    const offline = initSync?.phase === 'offline';
    const curSeq = watcherDeltaGen;
    const curMutGen = getTasksMutationGen(client);
    if (inFlight && !inFlight.signal.aborted && inFlightScopeKey === scopeKey && !offline) {
      const wantTrailing = Boolean(rOpts.trailing || rOpts.bypassEtag || pendingRefresh)
        || curSeq !== inFlightSeq
        || curMutGen !== inFlightMutGen;
      if (!wantTrailing && inFlightPromise) return inFlightPromise;
      pendingRefresh = true;
      if (forceProbe) pendingForceProbe = true;
      if (rOpts.bypassEtag) pendingBypassEtag = true;
      return new Promise<void>((resolve) => { pendingWaiters.push(resolve); });
    }
    if (inFlight) {
      pendingRefresh = false;
      pendingForceProbe = false;
      pendingBypassEtag = false;
      flushPendingWaiters();
      inFlight.abort();
    }
    lastRefreshStartedAt = Date.now();
    hiddenDirty = false;
    hiddenForceProbe = false;
    hiddenBypassEtag = false;
    const reqAc = new AbortController();
    inFlight = reqAc;
    inFlightScopeKey = scopeKey;
    inFlightScope = scope;
    inFlightSeq = curSeq;
    inFlightMutGen = curMutGen;
    const onAcAbort = (): void => {
      pendingRefresh = false;
      pendingForceProbe = false;
      pendingBypassEtag = false;
      flushPendingWaiters();
      reqAc.abort();
    };
    ac.signal.addEventListener('abort', onAcAbort, { once: true });
    const startedEpoch = getTasksCacheEpoch(client);
    if (!offline) syncTracker.markFetchStarted();

    let resolveReq = (): void => {};
    inFlightPromise = new Promise<void>((r) => { resolveReq = r; });
    try {
      const storeId = initSync?.storeId;
      const cacheKey = tasksSummaryCacheKey(storeId);
      let peeked = false;
      if (summary.peek() === null || cachedScopeKey !== scopeKey) {
        peeked = seedFromPeek(scope, cache, storeId);
      }
      if (!peeked && cache && (summary.peek() === null || offline)) {
        const hit = await getTasksPage(cache, cacheKey, scope);
        if (disposed || reqAc.signal.aborted || getTasksCacheEpoch(client) !== startedEpoch) return;
        const cached = hit ? parseTasksSummaryPayload(hit.raw) : null;
        if (cached && hit) {
          cachedRaw = hit.raw;
          cachedEtag = hit.etag;
          cachedScopeKey = scopeKey;
          summary.value = cached;
        }
      }
      if (offline || opts.state?.sync.peek().phase === 'offline') return;
      const useEtag = !rOpts.bypassEtag && cachedScopeKey === scopeKey && cachedRaw !== undefined ? cachedEtag : null;
      const res = await singleFlightTasksGet(client, buildTasksSummaryUrl(storeId), {
        scope,
        cache,
        signal: reqAc.signal,
        ...(useEtag && cachedRaw !== undefined ? { etag: useEtag, cachedRaw } : {}),
        ...(rOpts.bypassEtag ? { bypassEtag: true, bypassInFlight: true } : {}),
        ...(opts.directStore !== undefined ? { directStore: opts.directStore } : {}),
      });
      if (disposed || reqAc.signal.aborted || getTasksCacheEpoch(client) !== startedEpoch) return;
      endpointMissing = false;
      fetchedScopeKey = scopeKey;
      syncTracker.markFetchSucceeded(res.serverSeq);
      if (res.notModified && cachedRaw !== undefined && res.raw === cachedRaw && summary.peek() !== null) {
        cachedEtag = res.etag;
        return;
      }
      const parsed = parseTasksSummaryPayload(res.raw);
      if (parsed) {
        cachedRaw = res.raw; cachedEtag = res.etag; cachedScopeKey = scopeKey; summary.value = parsed;
        saveSummary(scope, cache, res.raw, res.etag, startedEpoch, res.serverSeq);
      }
    } catch (err: unknown) {
      if (disposed || reqAc.signal.aborted) return;
      if (err instanceof TaskApiError && err.status === 404) {
        endpointMissing = true;
        clearCachedSummary();
        fetchedScopeKey = scopeKey;
        summary.value = null;
        syncTracker.markFetchSucceeded(null);
        return;
      }
      syncTracker.markFetchFailed();
      // Graceful offline/abort fallback: leave last known summary intact and emit zero console errors.
    } finally {
      ac.signal.removeEventListener('abort', onAcAbort);
      if (inFlight === reqAc) {
        inFlight = null;
        inFlightPromise = null;
        inFlightScopeKey = null;
        inFlightScope = null;
        if (pendingRefresh && !disposed && !ac.signal.aborted && !reqAc.signal.aborted) {
          const nextForce = pendingForceProbe;
          const nextBypass = pendingBypassEtag;
          const waiters = pendingWaiters;
          pendingRefresh = false;
          pendingForceProbe = false;
          pendingBypassEtag = false;
          pendingWaiters = [];
          void runRefresh(nextForce, { bypassEtag: nextBypass }).finally(() => {
            for (const resolve of waiters) resolve();
          });
        } else {
          pendingRefresh = false;
          pendingForceProbe = false;
          pendingBypassEtag = false;
          flushPendingWaiters();
        }
      }
      resolveReq();
    }
  };

  const refresh = (forceProbe = false): Promise<void> =>
    runRefresh(forceProbe, forceProbe ? { trailing: true, bypassEtag: true } : {});

  let watcherDeltaGen = 0, hasChromePush = false;
  let stopSeq: (() => void) | null = null, stopChrome: (() => void) | null = null, stopDelta: (() => void) | null = null;
  let stopSettings: (() => void) | null = null, stopView: (() => void) | null = null, bootFallbackTimer: ReturnType<typeof setTimeout> | null = null;
  const clearBootFallback = (): void => { if (bootFallbackTimer !== null) { clearTimeout(bootFallbackTimer); bootFallbackTimer = null; } };
  if (opts.chromeSummary) {
    stopChrome = effect(() => {
      const cs = opts.chromeSummary!.value, raw = cs?.tasks as JsonValue | null | undefined;
      const cur = (opts.state?.sync.peek().storeId ?? '').trim();
      const parsed = !disposed && raw && !(cur && cs!.storeId && cs!.storeId !== cur) ? parseTasksSummaryPayload(raw) : null;
      if (!parsed) return;
      hasChromePush = true; clearBootFallback(); resetScheduled(); endpointMissing = false; summary.value = parsed;
      const cache = getCache();
      if (cache && opts.client) saveSummary(getScope(cs!.storeId || cur || undefined, cache), cache, raw!, null, getTasksCacheEpoch(opts.client), cs!.seq);
    });
  }
  if (opts.client && opts.pollOnSeq !== false) {
    let firstSyncRun = true;
    const isHidden = (): boolean => visDoc?.visibilityState === 'hidden';
    const armBootOrRefresh = (fp = false): void => {
      if (!opts.chromeSummary || opts.state?.sync.peek().phase === 'offline') { if (!hasChromePush) void runRefresh(opts.chromeSummary ? false : fp); return; }
      if (hasChromePush) return;
      clearBootFallback();
      bootFallbackTimer = setTimeout(() => { bootFallbackTimer = null; if (!disposed && !hasChromePush && !isHidden()) void runRefresh(fp); }, 1_500);
    };
    const scheduleRefresh = (forceProbe = false, respectMinInterval = false, bypassEtag = false): void => {
      if (disposed) return;
      if (isHidden()) {
        hiddenDirty = true;
        if (forceProbe) hiddenForceProbe = true;
        if (bypassEtag) hiddenBypassEtag = true;
        return;
      }
      if (forceProbe) timerForceProbe = true;
      if (bypassEtag) timerBypassEtag = true;
      let delay = 60;
      if (respectMinInterval && minIntervalMs > 0 && lastRefreshStartedAt > 0) {
        const remain = minIntervalMs - (Date.now() - lastRefreshStartedAt);
        if (remain > delay) delay = remain;
      }
      if (timer !== null) {
        if (respectMinInterval && !forceProbe) return;
        clearTimeout(timer);
      }
      timer = setTimeout(() => {
        timer = null;
        const fp = timerForceProbe;
        const bp = timerBypassEtag;
        timerForceProbe = false;
        timerBypassEtag = false;
        if (isHidden()) {
          hiddenDirty = true;
          if (fp) hiddenForceProbe = true;
          if (bp) hiddenBypassEtag = true;
          return;
        }
        void runRefresh(fp, { trailing: true, bypassEtag: bp });
      }, delay);
    };
    if (opts.state?.sync) {
      stopSeq = effect(() => {
        const sync = opts.state!.sync.value;
        if (firstSyncRun) {
          firstSyncRun = false;
          if (isTasksSyncAuthRequired(sync)) {
            clearTasksMemoryCache(opts.client, 'auth', getCache());
            return;
          }
          armBootOrRefresh(false);
          return;
        }
        const decision = syncTracker.observe(sync);
        if (decision.action === 'none') return;
        if (decision.action === 'auth_required') {
          hasChromePush = false;
          clearBootFallback();
          clearTasksMemoryCache(opts.client, 'auth', getCache());
          return;
        }
        if (decision.action === 'store_changed') {
          hasChromePush = false;
          resetScheduled();
          endpointMissing = false;
          clearCachedSummary();
          summary.value = null;
          armBootOrRefresh(true);
          return;
        }
        if (hasChromePush || (hasDeltaFilter && !decision.recoveredLive)) return;
        // Reconnected to live.
        scheduleRefresh(false, !decision.recoveredLive);
      });
    } else {
      armBootOrRefresh(false);
    }
    if (hasDeltaFilter) {
      stopDelta = opts.subscribeStoreDelta!((ev) => {
        if (disposed || hasChromePush || !isTasksRelevantDelta(ev)) return;
        watcherDeltaGen += 1;
        scheduleRefresh(false, true);
      }, ac.signal);
    }
    if (opts.settingsSnapshot) {
      let lastSettingsSig: string | null = null;
      stopSettings = effect(() => {
        const snap = opts.settingsSnapshot!.value;
        // Skip unhydrated null boot snapshots so initial settings hydration does not duplicate summary GETs.
        if (snap === null || snap === undefined) return;
        const sig = resolveTasksBadgeSettingsSignature(snap);
        if (lastSettingsSig === null) {
          lastSettingsSig = sig;
          return;
        }
        if (sig === lastSettingsSig) return;
        lastSettingsSig = sig;
        scheduleRefresh(true, false, true);
      });
    }
    if (opts.view) {
      let lastView: string | null = null;
      stopView = effect(() => {
        const v = opts.view!.value;
        if (lastView === null) {
          lastView = v;
          return;
        }
        if (v === lastView) return;
        lastView = v;
        if (v === 'tasks') void runRefresh(endpointMissing, { trailing: false });
      });
    }
    if (visDoc && typeof visDoc.addEventListener === 'function') {
      visDoc.addEventListener('visibilitychange', () => {
        if (disposed || !hiddenDirty || isHidden()) return;
        const fp = hiddenForceProbe;
        const bp = hiddenBypassEtag;
        hiddenDirty = false;
        hiddenForceProbe = false;
        hiddenBypassEtag = false;
        scheduleRefresh(fp, false, bp);
      }, { signal: ac.signal });
      visDoc.addEventListener(TASKS_TOOL_ACCESS_SYNC_EVENT, (ev: Event) => {
        const detail = (ev as CustomEvent<{ readonly storeId?: string } | undefined>).detail;
        const curStore = (opts.state?.sync.peek().storeId ?? 'default').trim() || 'default';
        if (detail?.storeId && detail.storeId !== curStore) return;
        scheduleRefresh(false, false);
      }, { signal: ac.signal });
    }
    ac.signal.addEventListener('abort', () => {
      if (timer !== null) {
        clearTimeout(timer);
        timer = null;
      }
      clearBootFallback();
      stopDelta?.();
      stopDelta = null;
    }, { once: true });
  }

  const watcher: TasksSummaryWatcher = {
    summary,
    preset,
    config,
    indicator,
    refresh,
    setSummary(next) { summary.value = next; },
    setPreset(next) { manualPreset.value = next; },
    setTone(next) { manualTone.value = next; },
    setCap(next) { manualCap.value = normalizeTasksBadgeCap(next); },
    dispose() {
      if (disposed) return;
      disposed = true;
      stopSeq?.();
      stopChrome?.();
      clearBootFallback();
      stopSettings?.();
      stopView?.();
      resetScheduled();
      pendingRefresh = false; pendingForceProbe = false; pendingBypassEtag = false;
      flushPendingWaiters();
      inFlight?.abort();
      inFlight = null; inFlightPromise = null; inFlightScopeKey = null; inFlightScope = null;
      clearCachedSummary();
      releaseLease?.();
      opts.signal?.removeEventListener('abort', onOuterAbort);
      ac.abort();
    },
  };
  watcherEnsureMap.set(watcher, async () => {
    if (disposed || ac.signal.aborted) return summary.peek();
    const cur = summary.peek();
    if (cur !== null) return cur;
    const scope = getScope(opts.state?.sync.peek().storeId);
    const scopeKey = scope.partitionKey;
    const matchesFlight = inFlightScopeKey === scopeKey || Boolean(
      inFlightScope
      && inFlightScope.viewer === ''
      && !inFlightScope.hasExplicitPrincipal
      && !scope.hasExplicitPrincipal
      && inFlightScope.instanceId === scope.instanceId
      && inFlightScope.storeId === scope.storeId,
    );
    if (inFlight && !inFlight.signal.aborted && matchesFlight && inFlightPromise) {
      await inFlightPromise;
      return summary.peek();
    }
    if (fetchedScopeKey === scopeKey || endpointMissing) return summary.peek();
    await runRefresh(false, { trailing: false });
    return summary.peek();
  });
  return watcher;
}

function readTasksSettingFromSnapshot(snap: unknown, targetPath: string): unknown {
  if (!isRecord(snap)) return undefined;
  const sections = snap['sections'];
  if (!Array.isArray(sections)) return undefined;
  const altPath = targetPath.startsWith('plugins.') ? targetPath.slice('plugins.'.length) : `plugins.${targetPath}`;
  for (const sec of sections) {
    if (!isRecord(sec)) continue;
    const fields = sec['fields'];
    if (!Array.isArray(fields)) continue;
    for (const field of fields) {
      if (!isRecord(field)) continue;
      const p = typeof field['path'] === 'string' ? field['path'] : '';
      if (p === targetPath || p === altPath) {
        return field['effectiveValue'];
      }
    }
  }
  return undefined;
}

interface ActiveSummaryWatcherRef {
  readonly watcher: TasksSummaryWatcher;
  readonly client: Pick<ImpClient, 'fetch'> | null;
}

const latestTasksSummaryWatcherSig = signal<ActiveSummaryWatcherRef | null>(null);
let latestTasksSettingsSnapshot: ReadonlySignal<unknown> | null = null;
let latestTasksSubscribeDelta: TasksSubscribeStoreDelta | undefined;

function matchSummaryWatcher(
  ref: ActiveSummaryWatcherRef | null,
  client: Pick<ImpClient, 'fetch'> | null,
): TasksSummaryWatcher | null {
  if (!ref) return null;
  if (ref.client !== null && client !== null && ref.client !== client) return null;
  return ref.watcher;
}

const safeCnt = (v: number | null | undefined): number | null =>
  typeof v === 'number' && Number.isFinite(v) && v >= 0 ? Math.trunc(v) : null;

/** Projects `TasksSummarySnapshot` into a 5-row auxiliary view (`'—'` for missing counts, never fake `0`). */
export function buildTasksAuxSnapshot(
  s: TasksSummarySnapshot | null,
  opts?: { readonly offline?: boolean },
): TasksAuxViewSnapshot {
  const off = !!opts?.offline, base = { title: 'Tasks', actionLabel: 'Open Tasks' };
  if (!s) return { ...base, state: off ? 'offline' : 'loading', emptyText: off ? 'Tasks unavailable offline.' : 'Loading tasks…' };
  const sc = s.stageCounts, ny = safeCnt(s.needsYouCounts?.total) ?? safeCnt(s.attentionCount) ?? safeCnt(s.needsDecisionCount);
  const bl = safeCnt(sc?.blocked) ?? safeCnt(s.blockedCount), op = safeCnt(s.openCount), dn = safeCnt(s.done24hCount);
  const row = (key: string, label: string, n: number | null, tone: TasksAuxTone | null, status = key, filter = ''): TasksAuxViewRow => ({
    key, label, params: { tab: 'pipeline', status, filter },
    ...(n === null ? { value: MISSING_VALUE } : n > 0 && tone ? { badge: String(n), tone } : { value: String(n) }),
  });
  const mp = [op !== null ? `${op} open` : '', dn !== null ? `${dn} done 24h` : ''].filter(Boolean).join(' · ');
  return {
    ...base,
    state: 'ready',
    ...(ny ? { badge: `${ny} need you`, badgeTone: 'warn' as const }
      : bl ? { badge: `${bl} blocked`, badgeTone: 'danger' as const }
      : off ? { badge: 'Offline', badgeTone: 'neutral' as const } : {}),
    rows: [
      row('needs_you', 'Needs you', ny, 'warn', 'all', 'needs_you'),
      row('in_progress', 'In progress', safeCnt(sc?.in_progress) ?? safeCnt(s.inProgressCount), 'accent'),
      row('in_review', 'In review', safeCnt(sc?.in_review), 'accent'),
      row('blocked', 'Blocked', bl, 'danger'),
      row('todo', 'To do', safeCnt(sc?.todo) ?? safeCnt(s.todoReadyCount), null),
    ],
    ...(mp ? { meta: mp } : {}),
  };
}

/** Builds and registers the eager `tasks` bottom-nav chrome slot (`order: 30`, `icon: 'check-square'`). */
export function createTasksNavPlugin(
  wb: TasksWorkbenchHost,
  opts: TasksSummaryWatcherOptions = {},
): { readonly watcher: TasksSummaryWatcher; readonly dispose: () => void } {
  const merged = { ...wb, ...Object.fromEntries(Object.entries(opts).filter(([, v]) => v !== undefined)) } as TasksSummaryWatcherOptions;
  const settingsSnap = merged.settingsSnapshot ?? null, subDelta = merged.subscribeStoreDelta, watcherClient = merged.client;
  const watcher = createTasksSummaryWatcher(merged);
  latestTasksSummaryWatcherSig.value = { watcher, client: watcherClient ?? null };
  latestTasksSettingsSnapshot = settingsSnap;
  latestTasksSubscribeDelta = subDelta;

  const auxData = computed<TasksAuxViewSnapshot>(() =>
    buildTasksAuxSnapshot(watcher.summary.value, {
      offline: merged.state?.sync.value.phase === 'offline',
    }),
  );

  const unregister = wb.registerPlugin({
    plugin: 'tasks',
    pageHooks: [
      {
        id: TASKS_NAV_SLOT_ID,
        indicator: watcher.indicator,
        auxData,
        renderAuxView: () => {
          if (watcher.summary.peek() === null && merged.state?.sync.peek().phase !== 'offline') {
            void watcher.refresh();
          }
        },
        parseSlashArgs: parseTasksSlashArgs,
        onUnwindDetail: unwindTasksPageDetail,
        detailReplyCommandId: 'tasks.reply',
      },
    ],
    slashAliases: [
      {
        slash: 'task',
        title: '/task',
        commandId: 'tasks.create',
        description: 'Open task-<id> or quick-create a task',
        icon: 'plus',
        parseArgs: parseTaskSlashArgs,
      },
    ],
  });

  return {
    watcher,
    dispose() {
      if (latestTasksSummaryWatcherSig.peek()?.watcher === watcher) {
        latestTasksSummaryWatcherSig.value = null;
        latestTasksSettingsSnapshot = null;
        latestTasksSubscribeDelta = undefined;
      }
      unregister();
      watcher.dispose();
    },
  };
}

export interface TasksGoProviderOptions {
  readonly signal: AbortSignal;
  readonly omniboxConfig?: { readonly enabled?: boolean };
  readonly view?: ReadonlySignal<string>;
  readonly state?: TasksReadableState;
  readonly navigate?: (next: Readonly<Record<string, unknown>>, opts?: { readonly replace?: boolean }) => void;
}

export interface TasksRegisterWidgetsHost extends TasksBoardHost {
  readonly document?: Document;
  readonly view?: ReadonlySignal<string>;
  readonly omniboxConfig?: { readonly enabled?: boolean };
  readonly registerOmniboxProvider?: (provider: OmniboxProvider, signal: AbortSignal) => void;
}

const TASK_GO_SLICES: readonly {
  readonly id: string;
  readonly label: string;
  readonly description: string;
  readonly icon: string;
  readonly badge: string;
  readonly tab: 'pipeline' | 'explore';
  readonly status: string;
  readonly filter: string;
}[] = frz([
  { id: 'pipeline', label: 'Pipeline', description: 'Pipeline stages, lanes, items, and trends & dwell', icon: 'activity', badge: 'View', tab: 'pipeline', status: 'all', filter: '' },
  { id: 'explore', label: 'Explore', description: 'Workstream containers and task DAG', icon: 'folder', badge: 'View', tab: 'explore', status: 'all', filter: '' },
  { id: 'needs_you', label: 'Needs You', description: 'Decisions, reviews, triage, and halted stalls', icon: 'alert-circle', badge: 'Queue', tab: 'pipeline', status: 'all', filter: 'needs_you' },
  { id: 'triage', label: 'Triage', description: 'Pending triage items', icon: 'inbox', badge: 'Queue', tab: 'pipeline', status: 'all', filter: 'reason:triage' },
  { id: 'blocked', label: 'Blocked', description: 'Blocked tasks waiting to resume', icon: 'alert-triangle', badge: 'Queue', tab: 'pipeline', status: 'blocked', filter: '' },
  { id: 'in_review', label: 'In Review', description: 'Tasks awaiting review', icon: 'eye', badge: 'Queue', tab: 'pipeline', status: 'in_review', filter: '' },
  { id: 'in_progress', label: 'In Progress', description: 'Active tasks currently running', icon: 'play', badge: 'Queue', tab: 'pipeline', status: 'in_progress', filter: '' },
  { id: 'todo', label: 'To Do', description: 'Queued and ready tasks', icon: 'check-square', badge: 'Queue', tab: 'pipeline', status: 'todo', filter: '' },
  { id: 'done', label: 'Done', description: 'Completed tasks', icon: 'check-circle', badge: 'Queue', tab: 'pipeline', status: 'done', filter: '' },
]);

const TASK_CONTAINER_TAG = 'task:container';
const MAX_TASK_GO_CONTAINERS = 32;

function trimTaskField(rec: Record<string, unknown> | null, key: string): string {
  const v = rec?.[key];
  return typeof v === 'string' ? v.trim() : '';
}

/**
 * Creates the opt-in `tasks.omnibox.go` provider (`>`) exposing Tasks sub-views,
 * status queues, and lazily queried top-level container workstreams.
 */
export function createTasksGoProvider(opts: TasksGoProviderOptions): OmniboxProvider {
  if (opts.omniboxConfig?.enabled !== true) {
    return { id: 'tasks.omnibox.go', triggers: ['>'], query: () => [] };
  }
  const { signal: lifeSig, state } = opts;
  let tasksQ: ReadonlySignal<QueryResult<TasksStoreNodeLike>> | null = null;
  let queryAttempted = false;
  const ensureTasksQuery = (): ReadonlySignal<QueryResult<TasksStoreNodeLike>> | null => {
    if (queryAttempted || lifeSig.aborted || typeof state?.query !== 'function') return tasksQ;
    queryAttempted = true;
    try {
      tasksQ = state.query({ kind: 'nodes', tags: ['task'] }, { signal: lifeSig });
    } catch {
      tasksQ = null;
    }
    return tasksQ;
  };
  if (opts.view && !lifeSig.aborted) {
    const stopView = effect(() => {
      if (opts.view!.value === 'tasks') ensureTasksQuery();
    });
    lifeSig.addEventListener('abort', stopView, { once: true });
  }
  const edgeCount = (id: string, dir: 'in' | 'out'): number => {
    if (typeof state?.edges !== 'function') return 0;
    try {
      return state.edges(id, dir, 'subtask_of').peek().length;
    } catch {
      return 0;
    }
  };

  return {
    id: 'tasks.omnibox.go',
    triggers: ['>'],
    query: ({ query, signal: reqSig }) => {
      if (reqSig.aborted || lifeSig.aborted) return [];
      const inTasks = (opts.view?.peek() ?? '').trim().toLowerCase() === 'tasks';
      const hasQuery = query.trim().length > 0;
      if (!inTasks && !hasQuery) return [];
      const out: OmniboxItem[] = TASK_GO_SLICES.map((s, idx) => ({
        id: `tasks.go:${s.id}`,
        label: s.label,
        description: s.description,
        category: 'Tasks',
        icon: s.icon,
        badge: s.badge,
        keywords: [s.id, s.label, 'task', 'tasks', s.tab],
        scoreBoost: (inTasks ? 560 : 120) - idx,
        onSelect: () => {
          opts.navigate?.({ view: 'tasks', tab: s.tab, status: s.status, filter: s.filter, focus: '', task: '', q: '' });
        },
      }));
      const q = ensureTasksQuery();
      if (!q) return out;
      const containers: Array<{ readonly id: string; readonly title: string; readonly status: string; readonly ts: number }> = [];
      for (const n of q.peek().items) {
        if (!n || n.deleted) continue;
        const tags = Array.isArray(n.tags) ? n.tags : [];
        if (!tags.includes('task')) continue;
        const body = isRecord(n.body) ? n.body : null;
        const status = (tags.find((t) => t.startsWith('status:'))?.slice(7) || trimTaskField(body, 'status') || 'todo').trim().toLowerCase();
        if (status === 'archived' || (!hasQuery && status === 'done')) continue;
        const isContainer = tags.includes(TASK_CONTAINER_TAG)
          || (body !== null && body['rollup'] !== undefined && body['rollup'] !== null)
          || body?.['is_container'] === true
          || edgeCount(n.id, 'in') > 0;
        if (!isContainer) continue;
        if (trimTaskField(body, 'parent_id') || edgeCount(n.id, 'out') > 0) continue;
        const rawTs = (n as { readonly updated_at?: unknown }).updated_at;
        const ts = typeof rawTs === 'number' && Number.isFinite(rawTs) ? rawTs : 0;
        const title = trimTaskField(body, 'title') || trimTaskField(body, 'summary') || n.id;
        containers.push({ id: n.id, title, status, ts });
      }
      containers
        .sort((a, b) => b.ts - a.ts || a.id.localeCompare(b.id))
        .slice(0, MAX_TASK_GO_CONTAINERS)
        .forEach((c, idx) => {
          out.push({
            id: `tasks.go:container:${c.id}`,
            label: c.title.length <= 68 ? c.title : `${c.title.slice(0, 67)}\u2026`,
            description: `${c.id} \u00b7 ${c.status}`,
            category: 'Workstreams',
            icon: 'folder',
            badge: c.status,
            keywords: [c.id, c.title, c.status, 'container', 'workstream', 'task'],
            scoreBoost: (inTasks ? 490 : 110) - Math.min(25, idx),
            onSelect: () => {
              opts.navigate?.({ view: 'tasks', tab: 'explore', focus: c.id, task: '' });
            },
          });
        });
      return out;
    },
  };
}

const MAX_TASK_OMNIBOX_ITEMS = 32;

function clipOmniboxTitle(title: string): string {
  return title.length <= 68 ? title : `${title.slice(0, 67)}\u2026`;
}

const SAFE_TASK_RASTER_MIMES: ReadonlySet<string> = new Set([
  'image/png',
  'image/jpeg',
  'image/webp',
  'image/gif',
]);

function formatTaskReplyBody(rawBody: string, rawAttachments: unknown, blobBaseUrl = ''): string {
  const lines: string[] = [];
  if (rawBody.length > 0) lines.push(rawBody);
  if (Array.isArray(rawAttachments)) {
    for (const a of rawAttachments) {
      if (!isRecord(a)) continue;
      const blobId = trimTaskField(a, 'blobId');
      const name = trimTaskField(a, 'name') || blobId;
      const mime = trimTaskField(a, 'mime').split(';')[0]?.trim().toLowerCase() ?? '';
      if (!blobId) continue;
      const url = blobBaseUrl
        ? `${blobBaseUrl}/${encodeURIComponent(blobId)}`
        : `/api/blobs/${encodeURIComponent(blobId)}`;
      if (SAFE_TASK_RASTER_MIMES.has(mime)) {
        const thumbUrl = `${url}?w=640`;
        lines.push(`[![${name}](${thumbUrl})](${url})`);
      } else {
        lines.push(`[${name}](${url})`);
      }
    }
  }
  return lines.join('\n\n');
}

/**
 * Creates the opt-in `tasks.omnibox` provider (`?`) indexing live tasks lazily and
 * deep-linking selections directly into `/?view=tasks&task=<id>`.
 */
export function createTasksOmniboxProvider(opts: TasksGoProviderOptions): OmniboxProvider {
  if (opts.omniboxConfig?.enabled !== true) {
    return { id: 'tasks.omnibox', triggers: ['?'], query: () => [] };
  }
  const { signal: lifeSig, state } = opts;
  let tasksQ: ReadonlySignal<QueryResult<TasksStoreNodeLike>> | null = null;
  let queryAttempted = false;
  const ensureTasksQuery = (): ReadonlySignal<QueryResult<TasksStoreNodeLike>> | null => {
    if (queryAttempted || lifeSig.aborted || typeof state?.query !== 'function') return tasksQ;
    queryAttempted = true;
    try {
      tasksQ = state.query({ kind: 'nodes', tags: ['task'] }, { signal: lifeSig });
    } catch {
      tasksQ = null;
    }
    return tasksQ;
  };
  return {
    id: 'tasks.omnibox',
    triggers: ['?'],
    query: ({ query, signal: reqSig }) => {
      if (reqSig.aborted || lifeSig.aborted) return [];
      const inTasks = (opts.view?.peek() ?? '').trim().toLowerCase() === 'tasks';
      const hasQuery = query.trim().length > 0;
      if (!inTasks && !hasQuery) return [];
      const q = ensureTasksQuery();
      if (!q) return [];
      const rows: Array<{
        readonly id: string;
        readonly title: string;
        readonly status: string;
        readonly owner: string;
        readonly ts: number;
      }> = [];
      for (const n of q.peek().items) {
        if (!n || n.deleted) continue;
        const tags = Array.isArray(n.tags) ? n.tags : [];
        if (!tags.includes('task') || tags.includes('superseded')) continue;
        const body = isRecord(n.body) ? n.body : null;
        const status = (tags.find((t) => t.startsWith('status:'))?.slice(7) || trimTaskField(body, 'status') || 'todo').trim().toLowerCase();
        if (!hasQuery && (status === 'archived' || status === 'done')) continue;
        const rawOwner = trimTaskField(body, 'owner') || trimTaskField(body, 'dispatched_worker');
        const owner = rawOwner.replace(/^(?:agent|human):/i, '');
        const rawTs = (n as { readonly updated_at?: unknown }).updated_at;
        const ts = typeof rawTs === 'number' && Number.isFinite(rawTs) ? rawTs : 0;
        const title = trimTaskField(body, 'title') || trimTaskField(body, 'summary') || n.id;
        rows.push({ id: n.id, title, status, owner, ts });
      }
      const qTokens = hasQuery ? query.trim().toLowerCase().split(/\s+/).filter(Boolean) : [];
      const matchesTokens = (r: { readonly id: string; readonly title: string; readonly status: string; readonly owner: string }): number => {
        if (qTokens.length === 0) return 0;
        const hay = `${r.id} ${r.title} ${r.status} ${r.owner} task`.toLowerCase();
        return qTokens.every((tok) => hay.includes(tok)) ? 1 : 0;
      };
      return rows
        .sort((a, b) => matchesTokens(b) - matchesTokens(a) || b.ts - a.ts || a.id.localeCompare(b.id))
        .slice(0, MAX_TASK_OMNIBOX_ITEMS)
        .map((r): OmniboxItem => ({
          id: `tasks.item:${r.id}`,
          label: clipOmniboxTitle(r.title),
          description: [r.id, r.status, r.owner ? `@${r.owner}` : ''].filter(Boolean).join(' \u00b7 '),
          category: 'Tasks',
          icon: 'check-square',
          badge: r.status,
          keywords: [r.id, r.title, r.status, r.owner, 'task'],
          updatedMs: r.ts,
          scoreBoost: r.status === 'needs_decision' ? 80 : (r.status === 'in_progress' || r.status === 'in_review' ? 65 : 35),
          onSelect: () => {
            opts.navigate?.({ view: 'tasks', task: r.id });
          },
        }));
    },
  };
}

/** Registers `tasks.board` and `tasks.detail` v2 widgets, commands, and omnibox providers with Workbench. */
export function registerWidgets(registry: WidgetRegistry, host?: TasksRegisterWidgetsHost): void {
  const hostClient = host?.client ?? null;
  if (hostClient && host?.directStore !== undefined) configureTasksDirectStore(hostClient, host.directStore);
  if (hostClient && host?.getViewerUserName) {
    const getter = host.getViewerUserName;
    clientViewerGetters.set(hostClient, getter);
    host.signal?.addEventListener('abort', () => {
      if (clientViewerGetters.get(hostClient) === getter) clientViewerGetters.delete(hostClient);
    }, { once: true });
  }
  if (hostClient && host?.signal) {
    host.signal.addEventListener('abort', () => {
      clearTasksMemoryCache(hostClient, 'unmount');
    }, { once: true });
  }
  const peekWatcher = (): TasksSummaryWatcher | null =>
    matchSummaryWatcher(latestTasksSummaryWatcherSig.peek(), hostClient);
  const summarySignal = host?.summarySignal ?? computed<TasksSummarySnapshot | null>(
    () => matchSummaryWatcher(latestTasksSummaryWatcherSig.value, hostClient)?.summary.value ?? null,
  );
  const subscribeStoreDelta = host?.subscribeStoreDelta ?? (peekWatcher() ? latestTasksSubscribeDelta : undefined);
  const mergedHost: TasksBoardHost = {
    ...host,
    summarySignal,
    ...(subscribeStoreDelta ? { subscribeStoreDelta } : {}),
    getSetting: host?.getSetting ?? ((path) => {
      const fromSnap = readTasksSettingFromSnapshot(latestTasksSettingsSnapshot?.peek(), path);
      if (fromSnap !== undefined) return fromSnap;
      if (path === 'plugins.tasks.default_tab' || path === 'tasks.default_tab') {
        return peekWatcher()?.summary.peek()?.defaultTab ?? undefined;
      }
      return undefined;
    }),
    getSummary: host?.getSummary ?? (() => peekWatcher()?.summary.peek() ?? null),
    ensureSummary: host?.ensureSummary ?? (() => {
      const w = peekWatcher();
      const fn = w ? watcherEnsureMap.get(w) : undefined;
      return fn ? fn() : null;
    }),
    getBadgeCount: host?.getBadgeCount ?? (() => peekWatcher()?.indicator.peek()?.count ?? 0),
    onRefreshSummary: () => {
      host?.onRefreshSummary?.();
      void peekWatcher()?.refresh(true);
    },
  };
  registerBoardWidgets(registry, mergedHost);
  if (typeof host?.registerCommand === 'function') {
    const outbox = isTasksOutboxState(host.state) ? host.state : null;
    const resolveClient = (): Pick<ImpClient, 'fetch'> => resolveTasksClient(host);
    const resolveStoreId = (): string | undefined => host.state?.sync?.peek().storeId;
    host.registerCommand({
      id: 'tasks.pipeline',
      title: 'Tasks: Pipeline',
      description: 'Open Tasks directly on the Pipeline stages, lanes, items, and trends view.',
      category: 'Tasks',
      icon: 'activity',
      door: 'read',
      capabilities: ['ui.navigate'],
      run: (args: Readonly<Record<string, unknown>>) => {
        const win = typeof args['window'] === 'string' ? args['window'].trim().toLowerCase() : '';
        const stage = typeof args['stage'] === 'string' ? args['stage'].trim().toLowerCase() : '';
        const focus = typeof args['focus'] === 'string' ? args['focus'].trim() : '';
        host.navigate?.({
          view: 'tasks',
          tab: 'pipeline',
          ...(win ? { window: win } : {}),
          ...(stage ? { stage } : {}),
          ...(focus ? { focus } : {}),
        });
        return { tab: 'pipeline' };
      },
    }, host.signal);
    host.registerCommand({
      id: 'tasks.create',
      title: 'Open or create task',
      description: 'Open a task by ID (task-<id>) or quick-create a standalone task and open it in Tasks.',
      category: 'Tasks',
      icon: 'plus',
      door: 'two-way',
      capabilities: ['state.write'],
      expose: { omnibox: false, webmcp: 'never' },
      run: async (args: Readonly<Record<string, unknown>>) => {
        const task = typeof args['task'] === 'string' ? args['task'].trim() : '';
        if (task) {
          host.navigate?.({ view: 'tasks', task });
          return { taskId: task };
        }
        const title = typeof args['title'] === 'string' ? args['title'].trim() : '';
        if (!title) {
          host.navigate?.({ view: 'tasks' });
          return null;
        }
        const storeId = resolveStoreId();
        try {
          const res = await submitTaskCreate({
            client: resolveClient(),
            outbox,
            input: { title },
            ...(storeId !== undefined ? { storeId } : {}),
            ...(host.signal ? { signal: host.signal } : {}),
            ...(host.directStore !== undefined ? { directStore: host.directStore } : {}),
          });
          bumpTasksMutationEpoch(mergedHost);
          if (res.taskId) host.navigate?.({ view: 'tasks', task: res.taskId });
          return { taskId: res.taskId ?? null, queued: res.queued, clientOpId: res.clientOpId };
        } catch (err: unknown) {
          if (host.document) {
            const msg = err instanceof Error && err.message ? err.message : 'failed';
            toast({ title: `Could not create task: ${msg}`, tone: 'danger', durationMs: 4500, document: host.document });
          }
          throw err;
        }
      },
    }, host.signal);
    host.registerCommand({
      id: 'tasks.reply',
      title: 'Reply to task',
      description: 'Post a reply to a task discussion thread, creating it lazily on first send.',
      category: 'Tasks',
      icon: 'message-circle',
      door: 'two-way',
      capabilities: ['state.write'],
      expose: { omnibox: false, webmcp: 'never' },
      run: async (args: Readonly<Record<string, unknown>>, cmdCtx?: { readonly prepare?: () => Promise<void> | void }) => {
        const taskId = typeof args['taskId'] === 'string' ? args['taskId'].trim() : '';
        if (!taskId) throw new Error('taskId is required');
        const sourceView = parseOptionalSourceView(args['sourceView']);
        const rawBody = typeof args['body'] === 'string' ? args['body'].trim() : '';
        const client = resolveClient();
        const storeId = resolveStoreId();
        const resolvedDirect = await resolveTasksDirectStoreActive(client, host?.directStore, storeId, host.signal);
        const blobBaseUrl = resolvedDirect ? `${resolvedDirect.storeBaseUrl}${STORE_API_V1_PREFIX}/blobs` : '';
        const fullBody = formatTaskReplyBody(rawBody, args['attachments'], blobBaseUrl);
        if (!fullBody) return null;
        const clientOpId = typeof args['clientOpId'] === 'string' && args['clientOpId'].trim()
          ? args['clientOpId'].trim()
          : undefined;
        const res = await submitTaskUpdate({
          client,
          outbox,
          taskId,
          input: {
            reply: fullBody,
            ...(sourceView ? { source_view: sourceView } : {}),
            ...(clientOpId ? { client_op_id: clientOpId } : {}),
          },
          ...(storeId !== undefined ? { storeId } : {}),
          ...(host.signal ? { signal: host.signal } : {}),
          ...(cmdCtx?.prepare ? { prepare: cmdCtx.prepare } : {}),
          ...(host.directStore !== undefined ? { directStore: host.directStore } : {}),
        });
        bumpTasksMutationEpoch(mergedHost);
        const replyId = typeof res.data?.['reply_id'] === 'string' ? res.data['reply_id'] : null;
        const discussionThreadId = typeof res.data?.['discussion_thread_id'] === 'string'
          ? res.data['discussion_thread_id']
          : null;
        return { taskId, queued: res.queued, clientOpId: res.clientOpId, replyId, discussionThreadId };
      },
    }, host.signal);
  }
  if (host?.registerOmniboxProvider && host.signal && host.omniboxConfig?.enabled === true) {
    const provOpts: TasksGoProviderOptions = {
      signal: host.signal,
      omniboxConfig: host.omniboxConfig,
      ...(host.view ? { view: host.view } : {}),
      ...(host.state ? { state: host.state } : {}),
      ...(host.navigate ? { navigate: host.navigate } : {}),
    };
    host.registerOmniboxProvider(createTasksGoProvider(provOpts), host.signal);
    host.registerOmniboxProvider(createTasksOmniboxProvider(provOpts), host.signal);
  }
}

/** Standard Workbench v2 plugin entrypoint invoked by `packages/workbench/ui/shell.ts`. */
export function registerWorkbenchPlugin(wb: TasksWorkbenchHost): () => void {
  const { dispose } = createTasksNavPlugin(wb);
  return dispose;
}
