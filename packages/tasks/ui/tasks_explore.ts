// Lazy-loaded Tasks Explore tab (`/?view=tasks&tab=explore`, `specs/tasks.md`).
// Owns Explore projection, product-surface Map territories, file_scopes collision radar,
// vertical Flow dependency rail with 0 ms client-side domino simulation, Task Compass hourglass,
// reusable safe-raster ?w=320 thumbnail helper, and single-row lens + horizon bar.
// Zero cross-plugin imports: depends only on @imp/core/*, @imp/components/*, and packages/tasks/ui/*.

import { defineCallout } from '@imp/components/callout';
import type { ImpCallout } from '@imp/components/callout';
import { renderIconSvg } from '@imp/components/icon';
import type { PageSearchTag } from '@imp/components/omnibox_helpers';
import '@imp/components/popover';
import type { ImpPopover } from '@imp/components/popover';
import { defineTabs } from '@imp/components/tabs';
import type { ImpTabs, TabItem, TabsChangeDetail } from '@imp/components/tabs';
import type { BadgeTone } from '@imp/components/badge';
import type { StickySectionsHandle } from '@imp/components/section';

import {
  ATTENTION_BUCKET_META,
  ATTENTION_REASONS,
  DONE_WINDOW_24H_MS,
  DONE_WINDOW_WEEK_MS,
  TASK_SEARCH_TAGS,
  TASKS_VIRTUAL_THRESHOLD,
  buildTaskIndex,
  collectTaskActors,
  completedMs,
  computeTransitiveUnblocksMap,
  createBadgeEl,
  createBtnEl,
  createRouteLink,
  createTaskPrincipalBadge,
  extractTaskAreas,
  formatTasksBlocked,
  hasNarrowingTaskFilter,
  isContainerTask,
  isSyntheticTaskPrincipal,
  isTerminalStatus,
  matchesTaskFilter,
  matchesTaskOwner,
  mkTaskEl,
  normalizeHumanHandle,
  normalizeTaskRefId,
  parseTaskFilterTokens,
  partitionTaskOrigins,
  priorityTone,
  reconcileTaskElements,
  resolveTaskAttention,
  resolveTaskDiscussionThreadId,
  resolveWaitingEntryKind,
  setTaskInlineMarkdown,
  statusLabel,
  statusTone,
  stripAgentPrincipal,
  unresolvedPrereqsOf,
} from './index.js';
import type {
  AsksInitiativeGroup,
  AsksItem,
  AsksPartition,
  AsksThreadGroup,
  AsksViewProjection,
  AsksWalkGroup,
  AsksWalkStop,
  AttentionReason,
  CompassNeighborEntry,
  CompassRootHold,
  CriticalBlockerView,
  ExploreFacets,
  ExploreMapPulse,
  ExploreOverlapEntry,
  ExploreTerritory,
  ExploreViewProjection,
  FlowGateGroup,
  FlowGateGroupId,
  FlowRailRow,
  FlowSimulationResult,
  FlowTaskSimStatus,
  FlowViewProjection,
  PromoteStateSummary,
  ScopeFacetPill,
  StageCounts,
  TaskAttention,
  TaskBlocker,
  TaskCompassProjection,
  TaskFilterInput,
  TaskMarkdownOptions,
  TaskOriginEntry,
  TaskOriginImagePreview,
  TaskPrereqEntry,
  TaskPrereqState,
  TaskRow,
  TaskSlaThresholds,
  TaskStatus,
  TasksBoardRouteParams,
  TasksExploreHorizon,
  TasksExploreLens,
  TasksVirtualGap,
  TasksVirtualSectionSpec,
  WorkHoldCounts,
  WorkstreamKind,
  WorkstreamOriginThread,
  WorkstreamView,
} from './tasks_model.js';
import { formatLeafCountsSummary, isBoilerplateFileScope, normalizeScopePath, normalizeTaskStoreKey, renderLeafCountsSummary } from './tasks_model.js';
export { isBoilerplateFileScope };

const frz = Object.freeze;
const MAX_TASK_DEPTH = 8;
const MAX_FLOW_LANES = 4;
const EST_WORKSTREAM_ROW_PX = 52;
const EST_MAP_TASK_ROW_PX = 44;
const EST_FLOW_ROW_PX = 46;
const MAX_AUTO_EXPAND_TERRITORIES = 8;
const MAX_AUTO_EXPAND_NODES = 60;
const FEEDBACK_WALK_MAX_GAP_MS = 1_200_000;
const SEG_STATUS_ORDER = ['done', 'approved', 'in_review', 'in_progress', 'todo', 'blocked'] as const;

export const IMPLEMENTED_EXPLORE_LENSES: readonly TasksExploreLens[] = frz(['map', 'flow', 'asks']);

const EXPLORE_LENS_TABS: readonly TabItem[] = frz([
  frz({ id: 'map', label: 'Map' }),
  frz({ id: 'flow', label: 'Flow' }),
  frz({ id: 'asks', label: 'Asks' }),
]);

interface HorizonChoice {
  readonly id: TasksExploreHorizon;
  readonly label: string;
  readonly detail: string;
}

const EXPLORE_HORIZON_CHOICES: readonly HorizonChoice[] = frz([
  frz({ id: 'now', label: 'Now', detail: 'Active open work' }),
  frz({ id: '24h', label: '24h', detail: 'Active + landed in 24h' }),
  frz({ id: '7d', label: '7d', detail: 'Active + landed in 7d' }),
  frz({ id: 'all', label: 'All', detail: 'Active + all completed' }),
]);

const HORIZON_LABEL: Readonly<Record<TasksExploreHorizon, string>> = frz({
  now: 'Now',
  '24h': '24h',
  '7d': '7d',
  all: 'All',
});

const SURFACE_DISPLAY_LABELS: Readonly<Record<string, string>> = frz({
  acp: 'ACP',
  agents: 'Agents',
  brief: 'Brief',
  chat: 'Chat',
  claude: 'Claude',
  codemode: 'Codemode',
  codex: 'Codex',
  compaction: 'Compaction',
  computer: 'Computer',
  core: 'Core',
  cron: 'Cron',
  diff: 'Diff',
  docs: 'Docs',
  eval: 'Eval',
  feedback: 'Feedback',
  flywheel: 'Flywheel',
  fs: 'Filesystem',
  gemini: 'Gemini',
  general: 'General',
  git: 'Git',
  github: 'GitHub',
  imp: 'Imp CLI',
  knowledge: 'Knowledge',
  mcp: 'MCP',
  mobile: 'Mobile',
  models: 'Models',
  net: 'Network',
  postgres_store: 'Postgres Store',
  quota: 'Quota',
  runtimes: 'Runtimes',
  services: 'Services',
  settings: 'Settings',
  shell: 'Shell',
  skills: 'Skills',
  specs: 'Specs',
  speech2text: 'Voice',
  store: 'Store',
  store_http: 'Store HTTP',
  swarm: 'Swarm',
  tape: 'Tape',
  tasks: 'Tasks',
  telemetry: 'Telemetry',
  turn: 'Turn',
  ui: 'UI',
  verifiers: 'Verifiers',
  views: 'Views',
  workbench: 'Workbench',
  workspace: 'Workspace',
});

const LEGACY_WRAPPER_RE = /^goal-autoh?-/i;
const SAFE_RASTER_MIME_RE = /^image\/(png|jpeg|webp|gif)$/i;
const UNSAFE_URL_CHARS_RE = /[\s\x00-\x1f\x7f\\]/;
const BLOB_ENDPOINT_RE = /^\/api\/(?:v1\/)?blobs\/[A-Za-z0-9._-]+$/;
const SVG_NS = 'http://www.w3.org/2000/svg';

let exploreComponentsDefined = false;
function ensureExploreComponents(): void {
  if (exploreComponentsDefined) return;
  exploreComponentsDefined = true;
  defineTabs();
  defineCallout();
}

export function resolveExploreLens(raw: TasksExploreLens | string | null | undefined): TasksExploreLens {
  const clean = typeof raw === 'string' ? raw.trim().toLowerCase() : '';
  return (IMPLEMENTED_EXPLORE_LENSES as readonly string[]).includes(clean)
    ? (clean as TasksExploreLens)
    : 'map';
}

export function resolveExploreHorizon(
  raw: TasksExploreHorizon | string | null | undefined,
  filter?: string,
): TasksExploreHorizon {
  const clean = typeof raw === 'string' ? raw.trim().toLowerCase() : '';
  if (clean === 'now' || clean === '24h' || clean === '7d' || clean === 'all') return clean;
  if (filter && parseTaskFilterTokens(filter).completed) return 'all';
  return 'now';
}

export function horizonWindowMs(horizon: TasksExploreHorizon): number | null {
  if (horizon === '24h') return DONE_WINDOW_24H_MS;
  if (horizon === '7d') return DONE_WINDOW_WEEK_MS;
  return null;
}

export function formatSurfaceTitle(slug: string): string {
  const clean = slug.trim().toLowerCase();
  if (!clean) return 'General';
  const mapped = SURFACE_DISPLAY_LABELS[clean];
  if (mapped) return mapped;
  return clean
    .split(/[-_:]+/)
    .filter(Boolean)
    .map((p) => p.charAt(0).toUpperCase() + p.slice(1))
    .join(' ') || clean;
}

/**
 * Validates a relative raster image preview URL and appends `w=320` on `/api/blobs/<id>` and
 * direct-Store v1 blob endpoints while preserving existing query parameters (e.g. `store=`).
 * Rejects protocol-relative (`//`), backslash (`/\`), control/whitespace characters, dot segments,
 * and non-raster MIME types (`image/{png,jpeg,webp,gif}` only).
 */
export function resolveSafeRasterThumbUrl(
  preview: TaskOriginImagePreview | null | undefined,
): string | null {
  if (!preview) return null;
  const mime = typeof preview.mime_type === 'string' ? preview.mime_type.trim() : '';
  if (!SAFE_RASTER_MIME_RE.test(mime)) return null;
  const raw = typeof preview.url === 'string' ? preview.url.trim() : '';
  if (!raw || !raw.startsWith('/') || raw.startsWith('//') || raw.startsWith('/\\')) return null;
  if (UNSAFE_URL_CHARS_RE.test(raw)) return null;
  const hashIdx = raw.indexOf('#');
  const withoutHash = hashIdx >= 0 ? raw.slice(0, hashIdx) : raw;
  const hashPart = hashIdx >= 0 ? raw.slice(hashIdx) : '';
  const qIdx = withoutHash.indexOf('?');
  const pathPart = qIdx >= 0 ? withoutHash.slice(0, qIdx) : withoutHash;
  const queryPart = qIdx >= 0 ? withoutHash.slice(qIdx + 1) : '';
  if (!pathPart || pathPart.split('/').some((seg) => seg === '.' || seg === '..')) return null;
  if (BLOB_ENDPOINT_RE.test(pathPart)) {
    const qs = new URLSearchParams(queryPart);
    if (!qs.has('w') && !qs.has('thumb')) qs.set('w', '320');
    const serialized = qs.toString();
    return serialized ? `${pathPart}?${serialized}${hashPart}` : `${pathPart}${hashPart}`;
  }
  return raw;
}

/**
 * Creates a sized, lazy-loaded safe-raster thumbnail element with explicit `width`/`height`
 * and an `onerror` fallback to a calm stub (`0` broken `<img>` elements left in the DOM).
 * Reusable across `Task Compass` (S2) and `Asks` feedback walks (S3).
 */
export function createSafeRasterThumbEl(
  doc: Document,
  preview: TaskOriginImagePreview | null | undefined,
  opts: {
    readonly width?: number;
    readonly height?: number;
    readonly className?: string;
    readonly label?: string;
    readonly fallbackText?: string;
  } = {},
): HTMLElement | null {
  const safeUrl = resolveSafeRasterThumbUrl(preview);
  if (!safeUrl) return null;
  const w = Math.max(16, Math.round(opts.width ?? 96));
  const h = Math.max(16, Math.round(opts.height ?? 64));
  const wrap = mkTaskEl(doc, 'span', opts.className ? `imp-tasks-origin-thumb-wrap ${opts.className}` : 'imp-tasks-origin-thumb-wrap');
  wrap.dataset['part'] = 'origin-thumb';
  const img = doc.createElement('img');
  img.className = 'imp-tasks-origin-thumb';
  img.width = w;
  img.height = h;
  img.setAttribute('width', String(w));
  img.setAttribute('height', String(h));
  img.loading = 'lazy';
  img.decoding = 'async';
  img.setAttribute('loading', 'lazy');
  img.setAttribute('decoding', 'async');
  img.alt = opts.label || preview?.filename || 'Origin screenshot preview';
  img.src = safeUrl;
  img.addEventListener('error', () => {
    const stub = mkTaskEl(doc, 'span', 'imp-tasks-origin-thumb-stub', opts.fallbackText ?? 'Preview unavailable');
    stub.dataset['part'] = 'origin-thumb-fallback';
    stub.title = 'Preview unavailable';
    stub.setAttribute('aria-label', 'Preview unavailable');
    if (img.parentNode === wrap) {
      wrap.replaceChildren(stub);
    }
  }, { once: true });
  wrap.append(img);
  return wrap;
}

function scopePathsOverlap(a: string, b: string): string | null {
  const la = a.toLowerCase();
  const lb = b.toLowerCase();
  if (la === lb) return a;
  const globPrefix = (s: string): string | null => {
    if (s.endsWith('/**')) return s.slice(0, -2);
    if (s.endsWith('/*')) return s.slice(0, -1);
    return null;
  };
  const pa = globPrefix(la);
  const pb = globPrefix(lb);
  if (pa && lb.startsWith(pa)) return b;
  if (pb && la.startsWith(pb)) return a;
  return null;
}

function isSupersededTag(t: TaskRow): boolean {
  return t.tags.some((tag) => tag.toLowerCase() === 'superseded');
}

function isOpenLeaf(t: TaskRow): boolean {
  return !isContainerTask(t) && !isTerminalStatus(t.status) && !isSupersededTag(t);
}

function isSubmittedAwaitingPromote(t: TaskRow): boolean {
  return t.status === 'approved' && Boolean(t.change?.submitted_change);
}

function buildNormalizedDeps(tasks: readonly TaskRow[]): {
  readonly deps: Map<string, Set<string>>;
  readonly unblocks: Map<string, Set<string>>;
  readonly selfLoops: Set<string>;
} {
  const deps = new Map<string, Set<string>>();
  const unblocks = new Map<string, Set<string>>();
  const selfLoops = new Set<string>();
  const add = (dep: string, prereq: string): void => {
    if (!dep || !prereq) return;
    if (dep === prereq) {
      selfLoops.add(dep);
      return;
    }
    let ds = deps.get(dep);
    if (!ds) { ds = new Set(); deps.set(dep, ds); }
    ds.add(prereq);
    let us = unblocks.get(prereq);
    if (!us) { us = new Set(); unblocks.set(prereq, us); }
    us.add(dep);
  };
  for (const t of tasks) {
    for (const p of t.depends_on) add(t.id, p);
    for (const p of t.edges?.depends_on ?? []) add(t.id, p);
    for (const p of t.prerequisites) add(t.id, p.id);
    for (const d of t.edges?.unblocks ?? []) add(d, t.id);
    for (const d of t.unblocks ?? []) add(d.id, t.id);
  }
  return { deps, unblocks, selfLoops };
}

function hasDependencyPath(
  fromId: string,
  toId: string,
  deps: ReadonlyMap<string, ReadonlySet<string>>,
  cache: Map<string, Set<string>>,
): boolean {
  let reach = cache.get(fromId);
  if (!reach) {
    reach = new Set<string>();
    const q = [...(deps.get(fromId) ?? [])];
    while (q.length > 0) {
      const cur = q.shift()!;
      if (reach.has(cur)) continue;
      reach.add(cur);
      for (const nxt of deps.get(cur) ?? []) {
        if (!reach.has(nxt)) q.push(nxt);
      }
    }
    cache.set(fromId, reach);
  }
  return reach.has(toId);
}

/** Detects concurrent non-done/non-submitted open leaves sharing non-boilerplate `file_scopes` without a `depends_on` edge. */
export function detectFileScopeOverlaps(
  tasks: readonly TaskRow[],
  allDeps?: ReadonlyMap<string, ReadonlySet<string>>,
): { readonly overlaps: readonly ExploreOverlapEntry[]; readonly overlapTaskCount: number } {
  const candidates = tasks.filter((t) =>
    !isContainerTask(t)
    && !isTerminalStatus(t.status)
    && !t.change?.submitted_change
    && !t.tags.some((tag) => tag.toLowerCase() === 'superseded'),
  );
  if (candidates.length < 2) return { overlaps: frz([]), overlapTaskCount: 0 };

  const deps = allDeps ?? buildNormalizedDeps(tasks).deps;
  const reachCache = new Map<string, Set<string>>();
  const scopesByTask = new Map<string, readonly string[]>();
  for (const t of candidates) {
    const clean: string[] = [];
    const seen = new Set<string>();
    for (const raw of t.file_scopes ?? []) {
      if (isBoilerplateFileScope(raw)) continue;
      const norm = normalizeScopePath(raw);
      const key = norm.toLowerCase();
      if (!seen.has(key)) {
        seen.add(key);
        clean.push(norm);
      }
    }
    if (clean.length > 0) scopesByTask.set(t.id, clean);
  }

  const scopedTasks = candidates.filter((t) => scopesByTask.has(t.id));
  if (scopedTasks.length < 2) return { overlaps: frz([]), overlapTaskCount: 0 };

  const byPath = new Map<string, { label: string; ids: Set<string> }>();
  const involved = new Set<string>();
  for (let i = 0; i < scopedTasks.length; i += 1) {
    const a = scopedTasks[i]!;
    const aStore = normalizeTaskStoreKey(a);
    const aScopes = scopesByTask.get(a.id)!;
    for (let j = i + 1; j < scopedTasks.length; j += 1) {
      const b = scopedTasks[j]!;
      if (normalizeTaskStoreKey(b) !== aStore) continue;
      if (hasDependencyPath(a.id, b.id, deps, reachCache) || hasDependencyPath(b.id, a.id, deps, reachCache)) {
        continue;
      }
      const bScopes = scopesByTask.get(b.id)!;
      for (const sa of aScopes) {
        for (const sb of bScopes) {
          const shared = scopePathsOverlap(sa, sb);
          if (!shared) continue;
          const pk = shared.toLowerCase();
          let entry = byPath.get(pk);
          if (!entry) {
            entry = { label: shared, ids: new Set<string>() };
            byPath.set(pk, entry);
          }
          entry.ids.add(a.id);
          entry.ids.add(b.id);
          involved.add(a.id);
          involved.add(b.id);
        }
      }
    }
  }

  const overlaps = [...byPath.values()]
    .filter((e) => e.ids.size >= 2)
    .sort((a, b) => b.ids.size - a.ids.size || a.label.localeCompare(b.label))
    .map((e) => frz({ path: e.label, taskIds: frz([...e.ids].sort()) }));
  return { overlaps: frz(overlaps), overlapTaskCount: involved.size };
}

function resolveTaskSurface(task: TaskRow): string {
  const ctxView = task.origin_context?.view?.trim().toLowerCase();
  if (ctxView) return ctxView;
  for (const o of task.origins) {
    const ov = o.context_view?.trim().toLowerCase();
    if (ov) return ov;
  }
  for (const raw of task.tags) {
    const lc = raw.trim().toLowerCase();
    if (lc.startsWith('area:')) {
      const slug = lc.slice(5).trim();
      if (slug) return slug;
    }
  }
  const areas = extractTaskAreas(task);
  if (areas.length > 0) return areas[0]!;
  if (task.channel) {
    const ch = task.channel.trim().toLowerCase().replace(/^imp::/, '');
    if (ch && ch !== 'main') return ch;
  }
  return 'general';
}

function canonicalAgentHandle(raw: string): string {
  const trimmed = raw.trim().replace(/^@+/, '');
  if (!trimmed) return '';
  const lc = trimmed.toLowerCase();
  if (lc.startsWith('human:')) return trimmed;
  if (lc.startsWith('agent:')) return `agent:${trimmed.slice(6).trim()}`;
  return `agent:${trimmed}`;
}

export function formatCriticalBlockerLabel(cb: CriticalBlockerView): string {
  if (cb.attention_reason) {
    const short = ATTENTION_BUCKET_META[cb.attention_reason].shortLabel;
    const suffix = cb.unblocks_count > 0
      ? ` \u00b7 unblocks ${cb.unblocks_count} task${cb.unblocks_count === 1 ? '' : 's'}`
      : '';
    return `${short} \u00b7 ${cb.task_id}${suffix}`;
  }
  if (cb.missing) return `Missing prereq ${cb.task_id}`;
  return `Blocked by ${cb.task_id}`;
}

/** Deterministic 3-tier client fallback workstream grouping mirroring `project_workstreams`. */
export function buildFallbackWorkstreams(
  tasks: readonly TaskRow[],
  attentions: ReadonlyMap<string, TaskAttention>,
  unblocksMap: ReadonlyMap<string, number>,
): readonly WorkstreamView[] {
  const live = tasks.filter((t) => !t.tags.some((tag) => tag.toLowerCase() === 'superseded'));
  const byId = buildTaskIndex(live);
  const { deps, unblocks } = buildNormalizedDeps(live);
  const parentOf = (t: TaskRow): string | null => t.parent_id ?? t.edges?.parent_id ?? null;
  const parentsWithLiveChild = new Set<string>();
  for (const t of live) {
    const pid = parentOf(t);
    if (pid) parentsWithLiveChild.add(pid);
  }
  const isContainerInFallback = (t: TaskRow): boolean => isContainerTask(t) || parentsWithLiveChild.has(t.id);

  const makeWs = (
    id: string,
    kind: WorkstreamKind,
    title: string,
    memberIds: string[],
    originThread: WorkstreamOriginThread | null,
  ): WorkstreamView => {
    const uniq = [...new Set(memberIds)].sort();
    const memberSet = new Set(uniq);
    const leafCounts: Record<string, number> = {};
    let doneCount = 0;
    let totalCount = 0;
    let nonTerminal = 0;
    let updatedAt = 0;
    let priority = 4;
    const areaScores = new Map<string, number>();
    const agentByKey = new Map<string, string>();
    const leaves: TaskRow[] = [];

    const addAgent = (raw: string): void => {
      const c = raw.trim();
      if (!c || isSyntheticTaskPrincipal(c)) return;
      const canon = canonicalAgentHandle(c);
      const key = canon.toLowerCase();
      if (key && !agentByKey.has(key)) agentByKey.set(key, canon);
    };

    for (const tid of uniq) {
      const t = byId.get(tid);
      if (!t) continue;
      updatedAt = Math.max(updatedAt, t.updated_at);
      priority = Math.min(priority, t.priority);
      const isLeaf = !isContainerInFallback(t);
      const areaWeight = isLeaf && !isTerminalStatus(t.status) ? 10 : 1;
      for (const a of extractTaskAreas(t)) areaScores.set(a, (areaScores.get(a) ?? 0) + areaWeight);
      if (!isLeaf) {
        if (tid === id && !isTerminalStatus(t.status) && t.owner) addAgent(t.owner);
        continue;
      }
      leaves.push(t);
      if (t.status === 'archived' || t.status === 'cancelled') continue;
      totalCount += 1;
      leafCounts[t.status] = (leafCounts[t.status] ?? 0) + 1;
      if (t.status === 'done') doneCount += 1;
      else nonTerminal += 1;
      if (!isTerminalStatus(t.status) && t.status !== 'todo') {
        const edgeActors = [
          ...(t.edges?.working_on ?? []),
          ...(t.edges?.assigned_to ?? []),
          ...(t.edges?.review_by ?? []),
        ];
        for (const raw of edgeActors) addAgent(raw);
        if (t.status !== 'approved') {
          for (const raw of [
            t.dispatched_worker ?? '',
            t.dispatched_reviewer ?? '',
            t.assignee ?? '',
            t.owner ?? '',
          ]) {
            addAgent(raw);
          }
        }
      }
    }

    const memo = new Map<string, number>();
    const chainLen = (tid: string, seen: Set<string>): number => {
      const hit = memo.get(tid);
      if (hit !== undefined) return hit;
      let best = 0;
      for (const nxt of unblocks.get(tid) ?? []) {
        if (!memberSet.has(nxt) || seen.has(nxt)) continue;
        const nt = byId.get(nxt);
        if (!nt || isTerminalStatus(nt.status)) continue;
        seen.add(nxt);
        best = Math.max(best, chainLen(nxt, seen));
        seen.delete(nxt);
      }
      memo.set(tid, 1 + best);
      return 1 + best;
    };

    let bestBlocker: CriticalBlockerView | null = null;
    const consider = (cand: CriticalBlockerView): void => {
      if (!bestBlocker) { bestBlocker = cand; return; }
      const score = (c: CriticalBlockerView): number =>
        (c.attention_reason ? 1_000_000 : 0) + c.chain_len * 1_000 + c.unblocks_count;
      if (score(cand) > score(bestBlocker) || (score(cand) === score(bestBlocker) && cand.task_id.localeCompare(bestBlocker.task_id) < 0)) {
        bestBlocker = cand;
      }
    };
    for (const tid of uniq) {
      const t = byId.get(tid);
      if (!t || isTerminalStatus(t.status)) continue;
      const att = attentions.get(tid) ?? null;
      const isInternalContainer = isContainerInFallback(t);
      if (att || t.status === 'needs_decision' || (!isInternalContainer && t.status === 'blocked')) {
        consider(frz({
          task_id: tid,
          title: t.title,
          status: t.status,
          attention_reason: att?.reason ?? null,
          unblocks_count: unblocksMap.get(tid) ?? 0,
          chain_len: chainLen(tid, new Set([tid])),
          external: false,
          missing: false,
        }));
      }
      for (const p of unresolvedPrereqsOf(t, byId)) {
        if (memberSet.has(p.id)) continue;
        const pt = byId.get(p.id);
        const patt = attentions.get(p.id) ?? null;
        const missing = !p.exists || Boolean(p.deleted) || p.status === 'archived' || p.status === 'cancelled';
        if (missing || patt || p.status === 'blocked' || t.status === 'blocked') {
          consider(frz({
            task_id: p.id,
            title: p.title ?? pt?.title ?? p.id,
            status: p.status ?? pt?.status ?? null,
            attention_reason: patt?.reason ?? null,
            unblocks_count: unblocksMap.get(p.id) ?? 1,
            chain_len: 1 + chainLen(tid, new Set([tid])),
            external: true,
            missing,
          }));
        }
      }
    }

    const areas = [...areaScores.entries()]
      .sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0]))
      .map(([a]) => a);
    const completed = leaves.length > 0 && nonTerminal === 0 && (totalCount > 0 || leaves.every((l) => isTerminalStatus(l.status)));
    return frz({
      id,
      kind,
      title,
      done_count: doneCount,
      total_count: totalCount,
      leaf_counts: frz(leafCounts),
      active_agents: frz([...agentByKey.values()].sort()),
      critical_blocker: bestBlocker,
      areas: frz(areas),
      origin_thread: originThread,
      completed,
      task_ids: frz(uniq),
      updated_at: updatedAt,
      priority,
    });
  };

  const assigned = new Set<string>();
  const out: WorkstreamView[] = [];

  // Tier 1: container roots with >= 1 live descendant (collapsing <=1-child legacy auto-wrappers at read time).
  const groups = new Map<string, string[]>();
  for (const t of live) {
    let cur = t.id;
    const seen = new Set([cur]);
    for (let hop = 0; hop < MAX_TASK_DEPTH; hop += 1) {
      const node = byId.get(cur);
      const pid = node ? parentOf(node) : null;
      if (!pid || seen.has(pid)) break;
      if (!byId.has(pid) && !node?.parent_title) break;
      seen.add(pid);
      cur = pid;
    }
    if (cur !== t.id) {
      const list = groups.get(cur) ?? [];
      list.push(t.id);
      groups.set(cur, list);
    }
  }
  for (const [rootId, members] of groups) {
    const rootNode = byId.get(rootId);
    const isLegacyWrapper = LEGACY_WRAPPER_RE.test(rootId);
    if (isLegacyWrapper && members.length <= 1) {
      if (rootNode) assigned.add(rootId);
      continue;
    }
    if (rootNode) members.push(rootId);
    for (const m of members) assigned.add(m);
    const firstChild = members.map((m) => byId.get(m)).find((n) => n?.parent_id === rootId && n.parent_title);
    const title = rootNode?.title ?? firstChild?.parent_title ?? rootId;
    const otId = rootNode?.origin_thread_id;
    out.push(makeWs(rootId, 'container', title, members, otId ? { id: otId, channel: rootNode?.channel ?? null } : null));
  }

  // Tier 2: origin-thread clusters (>= 2 ungrouped root tasks).
  const byThread = new Map<string, string[]>();
  for (const t of live) {
    if (assigned.has(t.id)) continue;
    const ot = t.origin_thread_id ?? t.origins.find((o) => o.thread_id)?.thread_id ?? null;
    if (!ot) continue;
    const list = byThread.get(ot) ?? [];
    list.push(t.id);
    byThread.set(ot, list);
  }
  for (const [tid, members] of byThread) {
    if (members.length < 2) continue;
    for (const m of members) assigned.add(m);
    const first = byId.get(members[0]!);
    const lead = pickLeadMember(members, byId) ?? first;
    const orig = first?.origins.find((o) => o.exists && (o.title || o.text));
    const explicitTitle = cleanWorkstreamTitle(orig?.title);
    const title = explicitTitle ?? cleanWorkstreamTitle(lead?.title) ?? tid;
    const channel = orig ? (orig.channel ?? null) : (first?.channel ?? null);
    out.push(makeWs(`thread:${tid}`, 'thread', title, members, {
      id: tid,
      channel,
      ...(explicitTitle ? { title: explicitTitle } : {}),
    }));
  }

  // Tier 3: weakly connected dependency chains (>= 2) + standalone singletons.
  const remaining = new Set(live.filter((t) => !assigned.has(t.id)).map((t) => t.id));
  const visited = new Set<string>();
  const activeSolo: string[] = [];
  const doneSolo: string[] = [];
  for (const start of [...remaining].sort()) {
    if (visited.has(start)) continue;
    visited.add(start);
    const comp = [start];
    const q = [start];
    while (q.length > 0) {
      const cur = q.shift()!;
      for (const map of [deps, unblocks]) {
        for (const nbr of map.get(cur) ?? []) {
          if (remaining.has(nbr) && !visited.has(nbr)) {
            visited.add(nbr);
            comp.push(nbr);
            q.push(nbr);
          }
        }
      }
    }
    comp.sort();
    if (comp.length >= 2) {
      const head = comp[0]!;
      out.push(makeWs(`chain:${head}`, 'chain', byId.get(head)?.title ?? head, comp, null));
    } else if (isTerminalStatus(byId.get(start)!.status)) {
      doneSolo.push(start);
    } else {
      activeSolo.push(start);
    }
  }
  if (activeSolo.length > 0) out.push(makeWs('standalone', 'standalone', 'Standalone', activeSolo, null));
  if (doneSolo.length > 0) out.push(makeWs('standalone-completed', 'standalone', 'Standalone (completed)', doneSolo, null));

  out.sort((a, b) => {
    if (a.completed !== b.completed) return a.completed ? 1 : -1;
    const sa = a.kind === 'standalone' ? 1 : 0;
    const sb = b.kind === 'standalone' ? 1 : 0;
    if (sa !== sb) return sa - sb;
    const na = a.critical_blocker?.attention_reason ? 0 : 1;
    const nb = b.critical_blocker?.attention_reason ? 0 : 1;
    if (na !== nb) return na - nb;
    const ua = a.critical_blocker?.unblocks_count ?? 0;
    const ub = b.critical_blocker?.unblocks_count ?? 0;
    if (ua !== ub) return ub - ua;
    const act = (w: WorkstreamView): number =>
      (w.leaf_counts['in_progress'] ?? 0) + (w.leaf_counts['in_review'] ?? 0) + (w.leaf_counts['approved'] ?? 0);
    if (act(a) !== act(b)) return act(b) - act(a);
    return a.priority - b.priority || b.updated_at - a.updated_at || a.id.localeCompare(b.id);
  });
  return frz(out);
}

/** Collects normalized, deduplicated Explore facets (zero duplicate `agent:foo` vs `foo` labels). */
export function collectExploreFacets(
  tasks: readonly TaskRow[],
  attentions: ReadonlyMap<string, TaskAttention>,
  viewerHandle?: string,
): ExploreFacets {
  const areaCounts = new Map<string, number>();
  const reasonCounts: Record<AttentionReason, number> = { decision: 0, review: 0, triage: 0, stalled: 0 };
  const ownerCounts = new Map<string, { label: string; count: number }>();
  const roleCounts = new Map<string, number>();
  let meCount = 0;
  let unassignedCount = 0;

  for (const t of tasks) {
    if (t.status === 'archived' || t.status === 'cancelled') continue;
    for (const a of extractTaskAreas(t)) areaCounts.set(a, (areaCounts.get(a) ?? 0) + 1);
    const att = attentions.get(t.id);
    if (att) reasonCounts[att.reason] += 1;
    if (matchesTaskOwner(t, 'me', viewerHandle)) meCount += 1;
    if (matchesTaskOwner(t, 'unassigned', viewerHandle)) unassignedCount += 1;
    const seenOwner = new Set<string>();
    const seenRole = new Set<string>();
    for (const raw of collectTaskActors(t)) {
      const lc = raw.toLowerCase();
      if (lc.startsWith('role:')) {
        const bare = lc.slice(5).trim();
        if (bare && !seenRole.has(bare)) {
          seenRole.add(bare);
          roleCounts.set(bare, (roleCounts.get(bare) ?? 0) + 1);
        }
        continue;
      }
      if (isSyntheticTaskPrincipal(raw)) continue;
      const isHuman = lc.startsWith('human:');
      const bare = (isHuman ? raw.slice(6) : stripAgentPrincipal(raw)).trim();
      if (!bare) continue;
      const key = isHuman ? `owner:human:${bare.toLowerCase()}` : `owner:${bare.toLowerCase()}`;
      if (seenOwner.has(key)) continue;
      seenOwner.add(key);
      const label = `@${bare}`;
      ownerCounts.set(key, { label, count: (ownerCounts.get(key)?.count ?? 0) + 1 });
    }
    for (const w of t.waiting_on ?? []) {
      if (resolveWaitingEntryKind(w) !== 'role') continue;
      const bare = w.target.trim().toLowerCase().replace(/^role:/, '');
      if (bare && !seenRole.has(bare)) {
        seenRole.add(bare);
        roleCounts.set(bare, (roleCounts.get(bare) ?? 0) + 1);
      }
    }
  }

  const areas = [...areaCounts.entries()]
    .sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0]))
    .map(([id, count]) => frz({ id, label: id, count }));
  const nyTotal = reasonCounts.decision + reasonCounts.review + reasonCounts.triage + reasonCounts.stalled;
  const reasons: ScopeFacetPill[] = [
    frz({ id: 'needs_you', label: 'Any Needs You', count: nyTotal }),
    ...ATTENTION_REASONS.map((r) =>
      frz({ id: `reason:${r}`, label: ATTENTION_BUCKET_META[r].label, count: reasonCounts[r] }),
    ),
  ];
  const owners: ScopeFacetPill[] = [];
  if (meCount > 0) owners.push(frz({ id: 'owner:me', label: 'Me', count: meCount }));
  if (unassignedCount > 0) owners.push(frz({ id: 'owner:unassigned', label: 'Unassigned', count: unassignedCount }));
  for (const [bare, count] of [...roleCounts.entries()].sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0]))) {
    owners.push(frz({ id: `role:${bare}`, label: `role:${bare}`, count }));
  }
  // Deduplicate by lowercase label so `human:alice` and `alice` also never collide visually.
  const seenLabels = new Set<string>();
  for (const [id, meta] of [...ownerCounts.entries()].sort((a, b) => b[1].count - a[1].count || a[1].label.localeCompare(b[1].label))) {
    const lk = meta.label.toLowerCase();
    if (seenLabels.has(lk)) continue;
    seenLabels.add(lk);
    owners.push(frz({ id, label: meta.label, count: meta.count }));
  }
  return frz({
    areas: frz(areas),
    reasons: frz(reasons),
    owners: frz(owners),
  });
}

function buildTerritoryFromWorkstream(
  ws: WorkstreamView,
  surfaceKey: string,
  openLeafRows: readonly TaskRow[],
  doneLeafRows: readonly TaskRow[],
  matchedTaskIds: ReadonlySet<string>,
  cutoffMs: number | null,
  deps: ReadonlyMap<string, ReadonlySet<string>>,
): ExploreTerritory {
  let runningCount = 0;
  let promotingCount = 0;
  let mergingCount = 0;
  let reviewCount = 0;
  let queuedCount = 0;
  let blockedCount = 0;
  let matchedOpenCount = 0;
  for (const t of openLeafRows) {
    if (matchedTaskIds.has(t.id)) matchedOpenCount += 1;
    if (t.status === 'in_progress') runningCount += 1;
    else if (t.status === 'approved') {
      if (t.change?.submitted_change) promotingCount += 1;
      else mergingCount += 1;
    } else if (t.status === 'in_review') reviewCount += 1;
    else if (t.status === 'blocked' || t.status === 'needs_decision') blockedCount += 1;
    else if (t.status === 'todo') queuedCount += 1;
  }
  const landedRows = cutoffMs !== null
    ? doneLeafRows.filter((t) => completedMs(t) >= cutoffMs)
    : doneLeafRows;
  const { overlaps, overlapTaskCount } = detectFileScopeOverlaps(openLeafRows, deps);
  return frz({
    id: ws.id,
    surfaceKey,
    title: cleanWorkstreamTitle(ws.title) ?? ws.id,
    workstream: ws,
    openTaskIds: frz(openLeafRows.map((t) => t.id)),
    landedTaskIds: frz(landedRows.map((t) => t.id)),
    openCount: openLeafRows.length,
    runningCount,
    promotingCount,
    mergingCount,
    reviewCount,
    queuedCount,
    blockedCount,
    landedInWindowCount: landedRows.length,
    matchedOpenCount,
    overlaps,
    overlapTaskCount,
  });
}

function makeSurfaceWorkstream(
  slug: string,
  members: readonly TaskRow[],
  attentions: ReadonlyMap<string, TaskAttention>,
  unblocksMap: ReadonlyMap<string, number>,
): WorkstreamView {
  const leafCounts: Record<string, number> = {};
  let doneCount = 0;
  let totalCount = 0;
  let nonTerminal = 0;
  let updatedAt = 0;
  let priority = 4;
  const agentByKey = new Map<string, string>();
  let bestBlocker: CriticalBlockerView | null = null;
  for (const t of members) {
    updatedAt = Math.max(updatedAt, t.updated_at);
    priority = Math.min(priority, t.priority);
    if (!isContainerTask(t) && t.status !== 'archived' && t.status !== 'cancelled') {
      totalCount += 1;
      leafCounts[t.status] = (leafCounts[t.status] ?? 0) + 1;
      if (t.status === 'done') doneCount += 1;
      else nonTerminal += 1;
      if (!isTerminalStatus(t.status) && t.status !== 'todo') {
        for (const raw of [
          ...(t.edges?.working_on ?? []),
          ...(t.edges?.assigned_to ?? []),
          ...(t.edges?.review_by ?? []),
          ...(t.status !== 'approved' ? [t.dispatched_worker ?? '', t.dispatched_reviewer ?? '', t.assignee ?? '', t.owner ?? ''] : []),
        ]) {
          const c = raw.trim();
          if (!c || isSyntheticTaskPrincipal(c)) continue;
          const canon = canonicalAgentHandle(c);
          const k = canon.toLowerCase();
          if (k && !agentByKey.has(k)) agentByKey.set(k, canon);
        }
      }
      if (!isTerminalStatus(t.status)) {
        const att = attentions.get(t.id) ?? null;
        if (att || t.status === 'blocked') {
          const cand: CriticalBlockerView = frz({
            task_id: t.id,
            title: t.title,
            status: t.status,
            attention_reason: att?.reason ?? null,
            unblocks_count: unblocksMap.get(t.id) ?? 0,
            chain_len: 1,
            external: false,
            missing: false,
          });
          if (
            !bestBlocker
            || (cand.attention_reason ? 1 : 0) > (bestBlocker.attention_reason ? 1 : 0)
            || cand.unblocks_count > bestBlocker.unblocks_count
          ) {
            bestBlocker = cand;
          }
        }
      }
    }
  }
  return frz({
    id: `surface:${slug}`,
    kind: 'standalone',
    title: formatSurfaceTitle(slug),
    done_count: doneCount,
    total_count: totalCount,
    leaf_counts: frz(leafCounts),
    active_agents: frz([...agentByKey.values()].sort()),
    critical_blocker: bestBlocker,
    areas: slug === 'general' ? frz([]) : frz([slug]),
    origin_thread: null,
    completed: totalCount > 0 && nonTerminal === 0,
    task_ids: frz(members.map((t) => t.id).sort()),
    updated_at: updatedAt,
    priority,
  });
}

/** Projects the `Explore` tab Map territories, workstream cards, focus resolution, and live facet counts. */
export function projectExploreView(
  tasks: readonly TaskRow[],
  opts: {
    readonly workstreams?: readonly WorkstreamView[];
    readonly completedWorkstreamCount?: number;
    readonly filter?: TaskFilterInput;
    readonly focus?: string;
    readonly horizon?: TasksExploreHorizon;
    readonly viewerHandle?: string;
    readonly nowMs?: number;
    readonly sla?: TaskSlaThresholds;
  } = {},
): ExploreViewProjection {
  const filter = opts.filter ?? { scope: '', status: '', filter: '', q: '' };
  const horizon = resolveExploreHorizon(opts.horizon, filter.filter);
  const includeCompleted = horizon !== 'now';
  const hasTaskFilter = hasNarrowingTaskFilter(filter);
  const nowMs = opts.nowMs ?? Date.now();
  const winMs = horizonWindowMs(horizon);
  const cutoffMs = winMs !== null ? nowMs - winMs : null;

  const statusLc = filter.status.trim().toLowerCase();
  const wantArchived = statusLc === 'archived'
    || /(?:^|\s)(?:#?status:archived|#archived)(?:\s|$)/i.test(filter.q);
  const wantCancelled = statusLc === 'cancelled' || statusLc === 'canceled'
    || /(?:^|\s)(?:#?status:cancell?ed|#cancell?ed)(?:\s|$)/i.test(filter.q);
  const scopedTasks = wantArchived && wantCancelled
    ? tasks
    : tasks.filter((t) => (wantArchived || t.status !== 'archived') && (wantCancelled || t.status !== 'cancelled'));
  const byId = buildTaskIndex(scopedTasks);
  const { deps } = buildNormalizedDeps(scopedTasks);
  const unblocksMap = computeTransitiveUnblocksMap(scopedTasks);
  const attentions = new Map<string, TaskAttention>();
  for (const t of scopedTasks) {
    const att = resolveTaskAttention(t, {
      ...(opts.viewerHandle ? { viewerHandle: opts.viewerHandle } : {}),
      nowMs,
      ...(opts.sla ? { sla: opts.sla } : {}),
      unblocksCount: unblocksMap.get(t.id) ?? 0,
    });
    if (att) attentions.set(t.id, att);
  }

  const rawWs = opts.workstreams ?? buildFallbackWorkstreams(scopedTasks, attentions, unblocksMap);

  // Partition active standalone singletons, Tier-2 `thread` workstreams (owned by `Asks`), AND
  // Tier-3 `chain` workstreams (owned by `Flow`) into product-surface territories, while preserving
  // container initiatives, server-resolved `origin_thread` metadata, and exact N/N open-leaf coverage.
  const allOpenLeaves = scopedTasks.filter(isOpenLeaf);
  const coveredOpenIds = new Set<string>();
  const coveredSurfaceDoneIds = new Set<string>();
  const originThreadsById = new Map<string, WorkstreamOriginThread>();
  const expandedWs: WorkstreamView[] = [];
  const completedWsAll: WorkstreamView[] = [];
  const surfaceBuckets = new Map<string, TaskRow[]>();

  const pushSurfaceMember = (t: TaskRow): void => {
    const slug = resolveTaskSurface(t);
    const list = surfaceBuckets.get(slug);
    if (list) list.push(t);
    else surfaceBuckets.set(slug, [t]);
  };

  for (const ws of rawWs) {
    if (ws.origin_thread?.id && !originThreadsById.has(ws.origin_thread.id)) {
      originThreadsById.set(ws.origin_thread.id, ws.origin_thread);
    }
    if (ws.completed) {
      completedWsAll.push(ws);
      continue;
    }
    if (ws.kind === 'standalone' || ws.kind === 'chain' || ws.kind === 'thread') {
      for (const tid of ws.task_ids) {
        const t = byId.get(tid);
        if (!t || isContainerTask(t) || isSupersededTag(t)) continue;
        if (isTerminalStatus(t.status)) {
          if (includeCompleted && t.status === 'done' && !coveredSurfaceDoneIds.has(t.id)) {
            coveredSurfaceDoneIds.add(t.id);
            pushSurfaceMember(t);
          }
          continue;
        }
        if (coveredOpenIds.has(t.id)) continue;
        coveredOpenIds.add(t.id);
        pushSurfaceMember(t);
      }
      continue;
    }
    const dedupIds: string[] = [];
    for (const tid of ws.task_ids) {
      const t = byId.get(tid);
      if (t && !isContainerTask(t) && !isTerminalStatus(t.status)) {
        if (coveredOpenIds.has(t.id)) continue;
        coveredOpenIds.add(t.id);
      }
      dedupIds.push(tid);
    }
    expandedWs.push(dedupIds.length === ws.task_ids.length ? ws : frz({ ...ws, task_ids: frz(dedupIds) }));
  }

  // Guarantee 100% open-leaf coverage so every open leaf absent from `workstreams` joins its primary surface.
  for (const t of allOpenLeaves) {
    if (coveredOpenIds.has(t.id)) continue;
    coveredOpenIds.add(t.id);
    pushSurfaceMember(t);
  }

  const surfaceWsList: WorkstreamView[] = [];
  for (const [slug, members] of surfaceBuckets.entries()) {
    const hasOpen = members.some((m) => !isTerminalStatus(m.status));
    if (!hasOpen) continue;
    surfaceWsList.push(makeSurfaceWorkstream(slug, members, attentions, unblocksMap));
  }
  surfaceWsList.sort((a, b) =>
    (b.total_count - b.done_count) - (a.total_count - a.done_count)
    || a.priority - b.priority
    || b.updated_at - a.updated_at
    || a.id.localeCompare(b.id),
  );

  const activeWsAll: WorkstreamView[] = [...expandedWs, ...surfaceWsList];
  const allWs: WorkstreamView[] = [...activeWsAll, ...completedWsAll];
  const wsByTaskId = new Map<string, WorkstreamView>();
  for (const ws of allWs) {
    for (const tid of ws.task_ids) {
      if (!wsByTaskId.has(tid)) wsByTaskId.set(tid, ws);
    }
  }

  const rawFocus = (opts.focus ?? '').trim();
  const focus = rawFocus && !rawFocus.toLowerCase().startsWith('batch:') ? rawFocus : '';
  let focusedWorkstreamId: string | null = null;
  let focusedTaskId: string | null = null;
  if (focus) {
    const direct = allWs.find((w) => w.id === focus);
    if (direct) {
      focusedWorkstreamId = direct.id;
      if (byId.has(focus)) focusedTaskId = focus;
    } else if (byId.has(focus)) {
      focusedTaskId = focus;
      focusedWorkstreamId = wsByTaskId.get(focus)?.id ?? null;
    } else {
      const owner = wsByTaskId.get(focus);
      if (owner) {
        focusedWorkstreamId = owner.id;
        focusedTaskId = focus;
      }
    }
  }
  const missingFocus = focus && !focusedWorkstreamId && !focusedTaskId ? focus : null;

  const matchedTaskIds = new Set<string>();
  for (const t of scopedTasks) {
    if (matchesTaskFilter(t, filter, opts.viewerHandle, { attention: attentions.get(t.id) ?? null, nowMs })) {
      matchedTaskIds.add(t.id);
    }
  }

  const visibleActiveWs = activeWsAll.filter((ws) => {
    if (!hasTaskFilter) return true;
    return ws.task_ids.some((tid) => matchedTaskIds.has(tid));
  });

  const visibleCompletedWs = completedWsAll.filter((ws) => {
    const isFocused = focusedWorkstreamId === ws.id;
    if (!includeCompleted && !isFocused) return false;
    if (cutoffMs !== null && !isFocused) {
      const hasRecent = ws.task_ids.some((tid) => {
        const t = byId.get(tid);
        return Boolean(t && t.status === 'done' && completedMs(t) >= cutoffMs);
      });
      if (!hasRecent && ws.task_ids.some((tid) => byId.has(tid))) return false;
    }
    if (!hasTaskFilter) return true;
    return ws.task_ids.some((tid) => matchedTaskIds.has(tid));
  });

  const territories: ExploreTerritory[] = [];
  let running = 0;
  let promoting = 0;
  let merging = 0;
  let review = 0;
  let queued = 0;
  let blocked = 0;
  let landedInWindow = 0;
  let matchedOpen = 0;
  let coveredOpen = 0;

  for (const ws of visibleActiveWs) {
    const openRows: TaskRow[] = [];
    const doneRows: TaskRow[] = [];
    for (const tid of ws.task_ids) {
      const t = byId.get(tid);
      if (!t || isContainerTask(t)) continue;
      if (t.status === 'done') doneRows.push(t);
      else if (!isTerminalStatus(t.status)) openRows.push(t);
    }
    const surfaceKey = ws.id.startsWith('surface:')
      ? ws.id.slice('surface:'.length)
      : (ws.areas[0] ?? (openRows[0] ? resolveTaskSurface(openRows[0]) : 'general'));
    const terr = buildTerritoryFromWorkstream(ws, surfaceKey, openRows, doneRows, matchedTaskIds, cutoffMs, deps);
    territories.push(terr);
    coveredOpen += terr.openCount;
    running += terr.runningCount;
    promoting += terr.promotingCount;
    merging += terr.mergingCount;
    review += terr.reviewCount;
    queued += terr.queuedCount;
    blocked += terr.blockedCount;
    landedInWindow += terr.landedInWindowCount;
    matchedOpen += terr.matchedOpenCount;
  }

  for (const ws of visibleCompletedWs) {
    for (const tid of ws.task_ids) {
      const t = byId.get(tid);
      if (t && !isContainerTask(t) && t.status === 'done' && (cutoffMs === null || completedMs(t) >= cutoffMs)) {
        landedInWindow += 1;
      }
    }
  }

  const pulse: ExploreMapPulse = frz({
    openTotal: hasTaskFilter ? coveredOpen : allOpenLeaves.length,
    coveredOpen,
    running,
    promoting,
    merging,
    review,
    queued,
    blocked,
    landedInWindow,
    matchedOpen,
  });

  const visibleAll = [...visibleActiveWs, ...visibleCompletedWs];
  const completedCount = opts.completedWorkstreamCount ?? completedWsAll.length;
  const facetTasks = includeCompleted
    ? scopedTasks
    : scopedTasks.filter((t) => {
        const w = wsByTaskId.get(t.id);
        return !w || !w.completed;
      });
  const facets = collectExploreFacets(facetTasks, attentions, opts.viewerHandle);

  return frz({
    workstreams: frz(visibleAll),
    territories: frz(territories),
    completedWorkstreams: frz(visibleCompletedWs),
    pulse,
    horizon,
    completedCount,
    includeCompleted,
    matchedTaskIds,
    hasTaskFilter,
    focusedWorkstreamId,
    focusedTaskId,
    missingFocus,
    wsByTaskId,
    originThreadsById,
    byId,
    attentions,
    facets,
  });
}

/** Builds Explore-specific `?` `PageSearchSource` tags including live areas, owners, and roles. */
export function buildExploreSearchTags(facets: ExploreFacets): readonly PageSearchTag[] {
  const out: PageSearchTag[] = [...TASK_SEARCH_TAGS];
  const seen = new Set(out.map((t) => t.tag));
  for (const a of facets.areas.slice(0, 16)) {
    const tag = `area:${a.id}`;
    if (seen.has(tag)) continue;
    seen.add(tag);
    out.push({ tag, description: `Area ${a.label} (${a.count})`, icon: 'folder' });
  }
  for (const o of facets.owners.slice(0, 16)) {
    const tag = o.id;
    if (seen.has(tag)) continue;
    seen.add(tag);
    out.push({ tag, description: `${o.label} (${o.count})`, icon: 'user' });
  }
  return frz(out);
}

export function dagStatusGlyph(status: TaskStatus | null, attention: TaskAttention | null): {
  readonly glyph: string;
  readonly tone: BadgeTone;
} {
  if (status === 'done') return { glyph: '\u2713', tone: 'ok' };
  if (attention) return { glyph: '!', tone: ATTENTION_BUCKET_META[attention.reason].tone };
  switch (status) {
    case 'in_progress':
      return { glyph: '\u25cf', tone: 'accent' };
    case 'in_review':
      return { glyph: '\u25d0', tone: 'info' };
    case 'approved':
      return { glyph: '\u25b8', tone: 'ok' };
    case 'blocked':
      return { glyph: '!', tone: 'danger' };
    case 'needs_decision':
      return { glyph: '!', tone: 'warn' };
    case 'todo':
      return { glyph: '\u25cb', tone: 'neutral' };
    default:
      return { glyph: '?', tone: 'neutral' };
  }
}

interface OpenPrereqMeta {
  readonly id: string;
  readonly state: TaskPrereqState;
  readonly codeUnlocked: boolean;
  readonly awaitingPromote: boolean;
}

function classifyPrereqEntry(
  prereqId: string,
  hint: TaskPrereqEntry | undefined,
  byId: ReadonlyMap<string, TaskRow>,
): {
  readonly done: boolean;
  readonly state: TaskPrereqState;
  readonly codeUnlocked: boolean;
  readonly awaitingPromote: boolean;
  readonly open: boolean;
} {
  const peer = byId.get(prereqId);
  if (peer?.status === 'done' || hint?.state === 'done' || hint?.status === 'done') {
    return { done: true, state: 'done', codeUnlocked: true, awaitingPromote: false, open: false };
  }
  const isSubmitted = hint?.state === 'submitted' || (peer ? isSubmittedAwaitingPromote(peer) : false);
  if (isSubmitted) {
    const codeUnlocked = hint?.resolved !== undefined ? hint.resolved : true;
    return { done: false, state: 'submitted', codeUnlocked, awaitingPromote: true, open: true };
  }
  if (peer && !isTerminalStatus(peer.status) && !isSupersededTag(peer)) {
    return { done: false, state: 'unresolved', codeUnlocked: false, awaitingPromote: false, open: true };
  }
  if (hint && (!hint.exists || hint.deleted || hint.state === 'missing')) {
    return { done: false, state: 'missing', codeUnlocked: false, awaitingPromote: false, open: false };
  }
  if (peer && isTerminalStatus(peer.status)) {
    return { done: true, state: 'done', codeUnlocked: true, awaitingPromote: false, open: false };
  }
  return { done: false, state: 'missing', codeUnlocked: false, awaitingPromote: false, open: false };
}

function detectOpenCycles(
  nodeIds: readonly string[],
  openPrereqsById: ReadonlyMap<string, readonly string[]>,
  selfLoops: ReadonlySet<string>,
): Set<string> {
  const cycleIds = new Set<string>();
  for (const id of nodeIds) {
    if (selfLoops.has(id)) cycleIds.add(id);
  }
  // Tarjan's strongly connected components over open dependency edges (linear O(V + E)).
  let nextIdx = 0;
  const index = new Map<string, number>();
  const lowlink = new Map<string, number>();
  const onStack = new Set<string>();
  const stack: string[] = [];
  const nodeSet = new Set(nodeIds);

  const strongConnect = (v: string): void => {
    index.set(v, nextIdx);
    lowlink.set(v, nextIdx);
    nextIdx += 1;
    stack.push(v);
    onStack.add(v);

    for (const w of openPrereqsById.get(v) ?? []) {
      if (!nodeSet.has(w)) continue;
      if (!index.has(w)) {
        strongConnect(w);
        lowlink.set(v, Math.min(lowlink.get(v)!, lowlink.get(w)!));
      } else if (onStack.has(w)) {
        lowlink.set(v, Math.min(lowlink.get(v)!, index.get(w)!));
      }
    }

    if (lowlink.get(v) === index.get(v)) {
      const comp: string[] = [];
      for (;;) {
        const w = stack.pop()!;
        onStack.delete(w);
        comp.push(w);
        if (w === v) break;
      }
      if (comp.length >= 2) {
        for (const id of comp) cycleIds.add(id);
      }
    }
  };

  for (const id of nodeIds) {
    if (!index.has(id)) strongConnect(id);
  }
  return cycleIds;
}

interface FlowGraphContext {
  readonly byId: ReadonlyMap<string, TaskRow>;
  readonly openLeaves: readonly TaskRow[];
  readonly openSet: ReadonlySet<string>;
  readonly openPrereqMeta: ReadonlyMap<string, readonly OpenPrereqMeta[]>;
  readonly openPrereqs: ReadonlyMap<string, readonly string[]>;
  readonly openUnblocks: ReadonlyMap<string, readonly string[]>;
  readonly cycleIds: ReadonlySet<string>;
  readonly openEdgeCount: number;
  readonly doneAncestors: readonly TaskRow[];
}

function buildFlowGraphContext(tasks: readonly TaskRow[]): FlowGraphContext {
  const byId = buildTaskIndex(tasks);
  const openLeaves = tasks.filter(isOpenLeaf);
  const openSet = new Set(openLeaves.map((t) => t.id));
  const { deps, unblocks, selfLoops } = buildNormalizedDeps(tasks);

  const openPrereqMeta = new Map<string, readonly OpenPrereqMeta[]>();
  const openPrereqs = new Map<string, readonly string[]>();
  const openUnblocksMut = new Map<string, Set<string>>();
  for (const t of openLeaves) openUnblocksMut.set(t.id, new Set());

  let openEdgeCount = 0;
  for (const t of openLeaves) {
    const hintById = new Map(t.prerequisites.map((p) => [p.id, p]));
    const rawDeps = deps.get(t.id) ?? new Set<string>();
    const metaList: OpenPrereqMeta[] = [];
    const openIds: string[] = [];
    for (const pid of [...rawDeps].sort()) {
      if (!openSet.has(pid)) continue;
      const cls = classifyPrereqEntry(pid, hintById.get(pid), byId);
      if (!cls.open) continue;
      metaList.push(frz({
        id: pid,
        state: cls.state,
        codeUnlocked: cls.codeUnlocked,
        awaitingPromote: cls.awaitingPromote,
      }));
      openIds.push(pid);
      openUnblocksMut.get(pid)?.add(t.id);
      openEdgeCount += 1;
    }
    openPrereqMeta.set(t.id, frz(metaList));
    openPrereqs.set(t.id, frz(openIds));
  }

  for (const t of openLeaves) {
    for (const depId of unblocks.get(t.id) ?? []) {
      if (!openSet.has(depId) || depId === t.id) continue;
      const cur = openPrereqs.get(depId) ?? [];
      if (!cur.includes(t.id)) {
        const depTask = byId.get(depId)!;
        const hint = depTask.prerequisites.find((p) => p.id === t.id);
        const cls = classifyPrereqEntry(t.id, hint, byId);
        if (!cls.open) continue;
        const nextIds = [...cur, t.id].sort();
        openPrereqs.set(depId, frz(nextIds));
        const nextMeta = [...(openPrereqMeta.get(depId) ?? []), frz({
          id: t.id,
          state: cls.state,
          codeUnlocked: cls.codeUnlocked,
          awaitingPromote: cls.awaitingPromote,
        })].sort((a, b) => a.id.localeCompare(b.id));
        openPrereqMeta.set(depId, frz(nextMeta));
        openUnblocksMut.get(t.id)?.add(depId);
        openEdgeCount += 1;
      }
    }
  }

  const openUnblocks = new Map<string, readonly string[]>();
  for (const [id, set] of openUnblocksMut) {
    openUnblocks.set(id, frz([...set].sort()));
  }

  const cycleIds = detectOpenCycles(openLeaves.map((t) => t.id), openPrereqs, selfLoops);

  const doneSeen = new Set<string>();
  const doneAncestors: TaskRow[] = [];
  const q: string[] = openLeaves.map((t) => t.id);
  const walked = new Set<string>(q);
  while (q.length > 0) {
    const cur = q.shift()!;
    for (const pid of deps.get(cur) ?? []) {
      if (walked.has(pid)) continue;
      walked.add(pid);
      const pt = byId.get(pid);
      if (pt && pt.status === 'done' && !isContainerTask(pt) && !doneSeen.has(pt.id)) {
        doneSeen.add(pt.id);
        doneAncestors.push(pt);
        q.push(pt.id);
      } else if (pt && openSet.has(pt.id)) {
        q.push(pt.id);
      }
    }
  }
  doneAncestors.sort((a, b) => completedMs(b) - completedMs(a) || a.id.localeCompare(b.id));

  return {
    byId,
    openLeaves,
    openSet,
    openPrereqMeta,
    openPrereqs,
    openUnblocks,
    cycleIds,
    openEdgeCount,
    doneAncestors: frz(doneAncestors),
  };
}

/**
 * Pure `0 ms` client-side domino BFS simulation ("What-if it lands?").
 * Zero Store writes or RPCs. Enforces exact diamond/multi-parent semantics: a task flips to
 * `ready` only when ALL of its open prerequisites are satisfied (done, resolved code-unlocked
 * submitted, or simulated). Self-loops and multi-node cycles terminate cleanly with `inCycle: true`.
 */
export function simulateFlowDominoes(
  tasks: readonly TaskRow[],
  simulatedIds: Iterable<string>,
  precomputed?: FlowGraphContext,
): FlowSimulationResult {
  const ctx = precomputed ?? buildFlowGraphContext(tasks);
  const simSet = new Set<string>();
  for (const raw of simulatedIds) {
    if (ctx.openSet.has(raw)) simSet.add(raw);
  }
  const simSorted = [...simSet].sort();
  const cycleSorted = [...ctx.cycleIds].sort();
  const byTaskId: Record<string, FlowTaskSimStatus> = Object.create(null) as Record<string, FlowTaskSimStatus>;

  const directFreed = new Set<string>();
  const transitiveFreed = new Set<string>();
  const partialSet = new Set<string>();

  if (simSet.size === 0) {
    for (const t of ctx.openLeaves) {
      const meta = ctx.openPrereqMeta.get(t.id) ?? [];
      const codeUnlockedBy = meta.filter((m) => m.codeUnlocked).map((m) => m.id);
      const remaining = meta.filter((m) => !m.codeUnlocked).map((m) => m.id);
      byTaskId[t.id] = frz({
        state: 'none',
        remainingBlockerIds: frz(remaining),
        afterSimulatedIds: frz([]),
        codeUnlockedBy: frz(codeUnlockedBy),
        inCycle: ctx.cycleIds.has(t.id),
      });
    }
    return frz({
      simulatedIds: frz([]),
      byTaskId: frz(byTaskId),
      directFreedIds: frz([]),
      transitiveFreedIds: frz([]),
      partialIds: frz([]),
      cycleTaskIds: frz(cycleSorted),
    });
  }

  for (const id of simSorted) {
    const meta = ctx.openPrereqMeta.get(id) ?? [];
    byTaskId[id] = frz({
      state: 'landed',
      remainingBlockerIds: frz([]),
      afterSimulatedIds: frz([]),
      codeUnlockedBy: frz(meta.filter((m) => m.codeUnlocked).map((m) => m.id)),
      inCycle: ctx.cycleIds.has(id),
    });
  }

  for (const t of ctx.openLeaves) {
    if (simSet.has(t.id) || ctx.cycleIds.has(t.id)) continue;
    const meta = ctx.openPrereqMeta.get(t.id) ?? [];
    if (meta.length === 0) continue;
    const touchesSim = meta.some((m) => simSet.has(m.id));
    if (!touchesSim) continue;
    const remaining = meta.filter((m) => !simSet.has(m.id) && !m.codeUnlocked).map((m) => m.id);
    if (remaining.length === 0) {
      directFreed.add(t.id);
      byTaskId[t.id] = frz({
        state: 'ready',
        remainingBlockerIds: frz([]),
        afterSimulatedIds: frz(meta.filter((m) => simSet.has(m.id)).map((m) => m.id)),
        codeUnlockedBy: frz(meta.filter((m) => m.codeUnlocked && !simSet.has(m.id)).map((m) => m.id)),
        inCycle: false,
      });
    }
  }

  const reachable = new Set<string>([...simSet, ...directFreed]);
  let progressed = true;
  let guard = 0;
  const maxPasses = ctx.openLeaves.length + 1;
  while (progressed && guard < maxPasses) {
    progressed = false;
    guard += 1;
    for (const t of ctx.openLeaves) {
      if (reachable.has(t.id) || ctx.cycleIds.has(t.id)) continue;
      const meta = ctx.openPrereqMeta.get(t.id) ?? [];
      if (meta.length === 0) continue;
      const touchesReachable = meta.some((m) => reachable.has(m.id));
      if (!touchesReachable) continue;
      const remaining = meta.filter((m) => !reachable.has(m.id) && !m.codeUnlocked).map((m) => m.id);
      if (remaining.length === 0) {
        const afterIds = meta.filter((m) => directFreed.has(m.id) || transitiveFreed.has(m.id)).map((m) => m.id);
        transitiveFreed.add(t.id);
        reachable.add(t.id);
        byTaskId[t.id] = frz({
          state: 'next',
          remainingBlockerIds: frz([]),
          afterSimulatedIds: frz(afterIds.length > 0 ? afterIds : meta.filter((m) => simSet.has(m.id)).map((m) => m.id)),
          codeUnlockedBy: frz(meta.filter((m) => m.codeUnlocked && !reachable.has(m.id)).map((m) => m.id)),
          inCycle: false,
        });
        progressed = true;
      }
    }
  }

  for (const t of ctx.openLeaves) {
    if (byTaskId[t.id]) continue;
    const meta = ctx.openPrereqMeta.get(t.id) ?? [];
    const inCycle = ctx.cycleIds.has(t.id);
    const touches = meta.some((m) => reachable.has(m.id));
    const remaining = meta.filter((m) => !reachable.has(m.id) && !m.codeUnlocked).map((m) => m.id);
    const codeUnlockedBy = meta.filter((m) => m.codeUnlocked && !reachable.has(m.id)).map((m) => m.id);
    if (touches && !inCycle && remaining.length > 0) {
      partialSet.add(t.id);
      byTaskId[t.id] = frz({
        state: 'partial',
        remainingBlockerIds: frz(remaining),
        afterSimulatedIds: frz(meta.filter((m) => reachable.has(m.id)).map((m) => m.id)),
        codeUnlockedBy: frz(codeUnlockedBy),
        inCycle: false,
      });
    } else {
      byTaskId[t.id] = frz({
        state: 'none',
        remainingBlockerIds: frz(remaining),
        afterSimulatedIds: frz([]),
        codeUnlockedBy: frz(codeUnlockedBy),
        inCycle,
      });
    }
  }

  return frz({
    simulatedIds: frz(simSorted),
    byTaskId: frz(byTaskId),
    directFreedIds: frz([...directFreed].sort()),
    transitiveFreedIds: frz([...transitiveFreed].sort()),
    partialIds: frz([...partialSet].sort()),
    cycleTaskIds: frz(cycleSorted),
  });
}

function gateGroupOf(t: TaskRow): FlowGateGroupId {
  if (isSubmittedAwaitingPromote(t)) return 'promote';
  if (t.status === 'in_review' || t.status === 'approved') return 'review';
  return 'active';
}

const FLOW_GROUP_META: Readonly<Record<FlowGateGroupId, string>> = frz({
  promote: 'Awaiting promote',
  review: 'Review / awaiting submit',
  active: 'In progress / blocked',
});

/**
 * Projects the vertical `Flow` rail over all open leaves with `0` cut open `depends_on` edges,
 * `100%` open-leaf reachability, collapsed `done` ancestors, and `0 ms` domino simulation.
 */
export function projectFlowView(
  tasks: readonly TaskRow[],
  opts: {
    readonly simulatedIds?: Iterable<string>;
    readonly filter?: TaskFilterInput;
    readonly viewerHandle?: string;
    readonly nowMs?: number;
    readonly sla?: TaskSlaThresholds;
    readonly attentions?: ReadonlyMap<string, TaskAttention>;
    readonly matchedTaskIds?: ReadonlySet<string>;
    readonly hasTaskFilter?: boolean;
    readonly promoteState?: PromoteStateSummary | null;
  } = {},
): FlowViewProjection {
  const ctx = buildFlowGraphContext(tasks);
  const simulation = simulateFlowDominoes(tasks, opts.simulatedIds ?? [], ctx);
  const nowMs = opts.nowMs ?? Date.now();
  const filter = opts.filter ?? { scope: '', status: '', filter: '', q: '' };
  const hasTaskFilter = opts.hasTaskFilter ?? hasNarrowingTaskFilter(filter);

  const unblocksMap = computeTransitiveUnblocksMap(tasks);
  const attentions = opts.attentions ?? (() => {
    const m = new Map<string, TaskAttention>();
    for (const t of tasks) {
      const att = resolveTaskAttention(t, {
        ...(opts.viewerHandle ? { viewerHandle: opts.viewerHandle } : {}),
        nowMs,
        ...(opts.sla ? { sla: opts.sla } : {}),
        unblocksCount: unblocksMap.get(t.id) ?? 0,
      });
      if (att) m.set(t.id, att);
    }
    return m;
  })();

  const matchedTaskIds = opts.matchedTaskIds ?? (() => {
    const s = new Set<string>();
    for (const t of tasks) {
      if (matchesTaskFilter(t, filter, opts.viewerHandle, { attention: attentions.get(t.id) ?? null, nowMs })) {
        s.add(t.id);
      }
    }
    return s;
  })();

  const transDownCount = new Map<string, number>();
  for (const t of ctx.openLeaves) {
    const seen = new Set<string>();
    const q = [...(ctx.openUnblocks.get(t.id) ?? [])];
    while (q.length > 0) {
      const cur = q.shift()!;
      if (cur === t.id || seen.has(cur)) continue;
      seen.add(cur);
      for (const nxt of ctx.openUnblocks.get(cur) ?? []) {
        if (nxt !== t.id && !seen.has(nxt)) q.push(nxt);
      }
    }
    transDownCount.set(t.id, seen.size);
  }

  const gateRoots: TaskRow[] = [];
  const alsoPromoting: TaskRow[] = [];
  const independent: TaskRow[] = [];
  const gateIdSet = new Set<string>();

  for (const t of ctx.openLeaves) {
    const up = ctx.openPrereqs.get(t.id) ?? [];
    const down = ctx.openUnblocks.get(t.id) ?? [];
    if (up.length === 0 && down.length > 0) {
      gateRoots.push(t);
      gateIdSet.add(t.id);
    } else if (up.length === 0 && down.length === 0 && !ctx.cycleIds.has(t.id)) {
      if (isSubmittedAwaitingPromote(t)) alsoPromoting.push(t);
      else independent.push(t);
    }
  }

  const reachableFromGates = new Set<string>();
  const markReach = (rootId: string): void => {
    const q = [rootId];
    while (q.length > 0) {
      const cur = q.shift()!;
      if (reachableFromGates.has(cur)) continue;
      reachableFromGates.add(cur);
      for (const nxt of ctx.openUnblocks.get(cur) ?? []) {
        if (!reachableFromGates.has(nxt)) q.push(nxt);
      }
    }
  };
  for (const g of gateRoots) markReach(g.id);

  const orphaned = ctx.openLeaves
    .filter((t) => !reachableFromGates.has(t.id) && !alsoPromoting.includes(t) && !independent.includes(t))
    .sort((a, b) => a.priority - b.priority || a.id.localeCompare(b.id));
  for (const o of orphaned) {
    if (reachableFromGates.has(o.id)) continue;
    gateRoots.push(o);
    gateIdSet.add(o.id);
    markReach(o.id);
  }

  const groupOrder: Record<FlowGateGroupId, number> = { promote: 0, review: 1, active: 2 };
  gateRoots.sort((a, b) =>
    groupOrder[gateGroupOf(a)] - groupOrder[gateGroupOf(b)]
    || (transDownCount.get(b.id) ?? 0) - (transDownCount.get(a.id) ?? 0)
    || a.priority - b.priority
    || a.id.localeCompare(b.id),
  );
  alsoPromoting.sort((a, b) => a.priority - b.priority || a.id.localeCompare(b.id));
  independent.sort((a, b) => a.priority - b.priority || b.updated_at - a.updated_at || a.id.localeCompare(b.id));

  const placed = new Set<string>();
  const rowsByGroup: Record<FlowGateGroupId, FlowRailRow[]> = {
    promote: [],
    review: [],
    active: [],
  };

  const makeRow = (
    t: TaskRow,
    isGate: boolean,
    depth: number,
    lane: number,
    parentLane: number,
    isLastChild: boolean,
    activeLanes: readonly number[],
    primaryParentId: string | null,
  ): FlowRailRow => {
    const att = attentions.get(t.id) ?? null;
    const { glyph, tone } = dagStatusGlyph(t.status, att);
    const meta = ctx.openPrereqMeta.get(t.id) ?? [];
    const openPrereqIds = meta.map((m) => m.id);
    const coBlockerIds = primaryParentId
      ? openPrereqIds.filter((id) => id !== primaryParentId)
      : [];
    const codeUnlocked = meta.length > 0 && meta.every((m) => m.codeUnlocked);
    const awaitingLivePromote = meta.some((m) => m.awaitingPromote);
    const matched = !hasTaskFilter || matchedTaskIds.has(t.id);
    const sim = simulation.byTaskId[t.id] ?? frz({
      state: 'none' as const,
      remainingBlockerIds: frz([]),
      afterSimulatedIds: frz([]),
      codeUnlockedBy: frz([]),
      inCycle: ctx.cycleIds.has(t.id),
    });
    return frz({
      task: t,
      isGate,
      depth,
      lane,
      parentLane,
      isLastChild,
      activeLanes: frz(activeLanes),
      unblocksTotal: transDownCount.get(t.id) ?? 0,
      directUnblocks: (ctx.openUnblocks.get(t.id) ?? []).length,
      openPrereqIds: frz(openPrereqIds),
      coBlockerIds: frz(coBlockerIds),
      codeUnlocked,
      awaitingLivePromote,
      inCycle: ctx.cycleIds.has(t.id),
      attention: att,
      glyph,
      tone,
      matched,
      dimmed: hasTaskFilter && !matched,
      sim,
    });
  };

  for (const gate of gateRoots) {
    if (placed.has(gate.id)) continue;
    const gid = gateGroupOf(gate);
    const groupRows = rowsByGroup[gid];

    const visit = (
      node: TaskRow,
      isGate: boolean,
      depth: number,
      lane: number,
      parentLane: number,
      isLastChild: boolean,
      continuingLanes: readonly number[],
      primaryParentId: string | null,
    ): void => {
      placed.add(node.id);
      const rawChildren = (ctx.openUnblocks.get(node.id) ?? [])
        .filter((cid) => !placed.has(cid) && !gateIdSet.has(cid))
        .map((cid) => ctx.byId.get(cid))
        .filter((c): c is TaskRow => c !== undefined)
        .sort((a, b) =>
          (ctx.openPrereqs.get(a.id)?.length ?? 0) - (ctx.openPrereqs.get(b.id)?.length ?? 0)
          || (transDownCount.get(b.id) ?? 0) - (transDownCount.get(a.id) ?? 0)
          || a.priority - b.priority
          || a.id.localeCompare(b.id),
        );
      const children: TaskRow[] = [];
      for (const ch of rawChildren) {
        if (!placed.has(ch.id)) {
          placed.add(ch.id);
          children.push(ch);
        }
      }
      groupRows.push(makeRow(node, isGate, depth, lane, parentLane, isLastChild, continuingLanes, primaryParentId));
      const nextLane = Math.min(lane + 1, MAX_FLOW_LANES - 1);
      children.forEach((child, idx) => {
        const last = idx === children.length - 1;
        const childCont = last
          ? continuingLanes
          : [...new Set([...continuingLanes, lane])].sort((x, y) => x - y);
        visit(child, false, depth + 1, nextLane, lane, last, childCont, node.id);
      });
    };

    visit(gate, true, 0, 0, 0, true, [], null);
  }

  // Under an active filter, retain every matched task AND its on-chain open ancestors (dimmed)
  // so no filtered Flow chain ever renders with missing intermediate steps.
  const keepInFilter = new Set<string>();
  if (hasTaskFilter) {
    const q: string[] = [];
    for (const t of ctx.openLeaves) {
      if (matchedTaskIds.has(t.id)) {
        keepInFilter.add(t.id);
        q.push(t.id);
      }
    }
    while (q.length > 0) {
      const cur = q.shift()!;
      for (const pid of ctx.openPrereqs.get(cur) ?? []) {
        if (!keepInFilter.has(pid)) {
          keepInFilter.add(pid);
          q.push(pid);
        }
      }
    }
  }

  const groups: FlowGateGroup[] = [];
  let coveredOpen = 0;
  let heldCount = 0;
  for (const gid of ['promote', 'review', 'active'] as const) {
    const rawRows = rowsByGroup[gid];
    const extraProm = gid === 'promote'
      ? (hasTaskFilter ? alsoPromoting.filter((t) => matchedTaskIds.has(t.id)) : alsoPromoting)
      : [];
    const rows = hasTaskFilter
      ? rawRows.filter((r) => keepInFilter.has(r.task.id))
      : rawRows;
    if (rows.length === 0 && extraProm.length === 0) continue;
    let freesNow = 0;
    let freesNext = 0;
    let gateCount = 0;
    for (const r of rows) {
      coveredOpen += 1;
      if (r.isGate) gateCount += 1;
      else heldCount += 1;
      if (r.sim.state === 'ready') freesNow += 1;
      else if (r.sim.state === 'next') freesNext += 1;
    }
    coveredOpen += extraProm.length;
    groups.push(frz({
      id: gid,
      label: FLOW_GROUP_META[gid],
      gateCount: gateCount + extraProm.length,
      freesNow,
      freesNext,
      rows: frz(rows),
      alsoPromoting: frz(extraProm),
    }));
  }

  const visibleIndependent = hasTaskFilter
    ? independent.filter((t) => matchedTaskIds.has(t.id))
    : independent;
  coveredOpen += visibleIndependent.length;

  return frz({
    groups: frz(groups),
    independent: frz(visibleIndependent),
    doneAncestors: ctx.doneAncestors,
    openTotal: hasTaskFilter ? coveredOpen : ctx.openLeaves.length,
    coveredOpen,
    gateCount: gateRoots.length + alsoPromoting.length,
    heldCount,
    openEdgeCount: ctx.openEdgeCount,
    cutEdgeCount: 0,
    cycleTaskIds: simulation.cycleTaskIds,
    simulation,
    hasTaskFilter,
  });
}

function resolveSupersededTarget(
  entry: { readonly resolution?: string | null | undefined; readonly superseded_by?: string | null | undefined } | undefined,
  peer: TaskRow | undefined,
): string | null {
  return normalizeTaskRefId(entry?.superseded_by) ?? normalizeTaskRefId(peer?.superseded_by) ?? null;
}

const TASK_AUDIT_CREATED_RE = /^\[task\]\s+\S+\s+(?:(created)(?:\s*\([^)]*\))?|\([^)]*\))\s*:\s*(.+)$/i;
const TASK_AUDIT_BY_RE = /\s+by\s+(?:@|(?:agent|human|role|system):)[A-Za-z0-9._:-]+$/;

/**
 * Strips raw `[task] <id> created [(...)]: <subject> [by <actor>]` (and `[task] <id> (<meta>):`)
 * audit prefixes while rejecting status/review-only `[task]` audit posts (mirrors `workstreams.rs`).
 */
export function cleanWorkstreamTitle(raw: string | null | undefined): string | null {
  const trimmed = (raw ?? '').trim();
  if (!trimmed) return null;
  if (!/^\[task\](?:\s|$)/i.test(trimmed)) return trimmed;
  const firstLine = (trimmed.split(/\r?\n/, 1)[0] ?? '').trim();
  const m = TASK_AUDIT_CREATED_RE.exec(firstLine);
  if (!m) return null;
  let subject = (m[2] ?? '').trim();
  if (m[1]) {
    const stripped = subject.replace(TASK_AUDIT_BY_RE, '').trim();
    if (stripped) subject = stripped;
  }
  return subject && !/^\[task\]/i.test(subject) ? subject : null;
}

function pickLeadMember(ids: readonly string[], byId: ReadonlyMap<string, TaskRow>): TaskRow | undefined {
  let best: TaskRow | undefined;
  for (const id of ids) {
    const t = byId.get(id);
    if (!t) continue;
    if (!best) { best = t; continue; }
    const td = Number(isTerminalStatus(t.status)) - Number(isTerminalStatus(best.status));
    if (td !== 0) { if (td < 0) best = t; continue; }
    if (t.priority !== best.priority) { if (t.priority < best.priority) best = t; continue; }
    const tu = t.updated_at ?? 0, bu = best.updated_at ?? 0;
    if (tu !== bu) { if (tu > bu) best = t; continue; }
    if (t.id < best.id) best = t;
  }
  return best;
}

/**
 * Projects the single-task `Task Compass` hourglass (North: origin + prereqs, Center: focused task
 * + root-cause hold, South: direct + transitive unlock tree + subtasks, East/West: file_scopes
 * overlaps + relates_to + superseded_by lineage).
 */
export function projectTaskCompass(
  taskId: string,
  tasks: readonly TaskRow[],
  opts: {
    readonly wsByTaskId?: ReadonlyMap<string, WorkstreamView>;
    readonly attentions?: ReadonlyMap<string, TaskAttention>;
    readonly promoteState?: PromoteStateSummary | null;
  } = {},
): TaskCompassProjection | null {
  const byId = buildTaskIndex(tasks);
  const task = byId.get(taskId);
  if (!task) return null;

  const { deps, unblocks, selfLoops } = buildNormalizedDeps(tasks);
  const openLeaves = tasks.filter(isOpenLeaf);
  const openSet = new Set(openLeaves.map((t) => t.id));
  const openPrereqsMap = new Map<string, readonly string[]>();
  for (const t of openLeaves) {
    openPrereqsMap.set(t.id, [...(deps.get(t.id) ?? [])].filter((id) => openSet.has(id)).sort());
  }
  const cycleIds = detectOpenCycles(openLeaves.map((t) => t.id), openPrereqsMap, selfLoops);
  const inCycle = cycleIds.has(task.id);

  const prereqHintById = new Map(task.prerequisites.map((p) => [p.id, p]));
  const allPrereqIds = [...new Set([
    ...task.depends_on,
    ...(task.edges?.depends_on ?? []),
    ...task.prerequisites.map((p) => p.id),
  ])].filter((id) => id !== task.id).sort();

  const openPrereqs: CompassNeighborEntry[] = [];
  const donePrereqs: CompassNeighborEntry[] = [];
  for (const pid of allPrereqIds) {
    const hint = prereqHintById.get(pid);
    const peer = byId.get(pid);
    const deleted = Boolean(hint?.deleted);
    const exists = hint ? (hint.exists && !deleted) : Boolean(peer);
    const status = hint?.status ?? peer?.status ?? null;
    const sup = resolveSupersededTarget(hint, peer);
    const cls = classifyPrereqEntry(pid, hint, byId);
    const stub = sup
      ? `Superseded by ${sup}`
      : deleted
        ? `Deleted (${pid})`
        : !exists
          ? (hint?.stub ?? `Unavailable (${pid})`)
          : null;
    const entry: CompassNeighborEntry = frz({
      id: pid,
      title: hint?.title ?? peer?.title ?? pid,
      status,
      exists,
      deleted,
      state: cls.state,
      resolved: hint?.resolved ?? (cls.done || cls.codeUnlocked),
      codeUnlocked: cls.codeUnlocked && !cls.done,
      resolution: hint?.resolution ?? peer?.resolution ?? null,
      supersededBy: sup,
      stub,
    });
    if (cls.done || (sup && status === 'done')) donePrereqs.push(entry);
    else openPrereqs.push(entry);
  }

  const unblockHintById = new Map((task.unblocks ?? []).map((u) => [u.id, u]));
  const directUnblockIds = [...new Set([
    ...(unblocks.get(task.id) ?? []),
    ...(task.edges?.unblocks ?? []),
    ...(task.unblocks ?? []).map((u) => u.id),
  ])].filter((id) => id !== task.id).sort();

  const buildDownstreamEntry = (id: string, depth: number, viaId: string | null): CompassNeighborEntry => {
    const hint = unblockHintById.get(id);
    const peer = byId.get(id);
    const deleted = Boolean(hint?.deleted);
    const exists = hint ? (hint.exists && !deleted) : Boolean(peer);
    const status = hint?.status ?? peer?.status ?? null;
    const sup = resolveSupersededTarget(hint, peer);
    const peerDeps = peer ? [...(deps.get(peer.id) ?? [])] : [];
    const peerHintById = peer ? new Map(peer.prerequisites.map((p) => [p.id, p])) : new Map<string, TaskPrereqEntry>();
    const coBlockers: string[] = [];
    for (const dp of peerDeps) {
      if (dp === task.id || dp === viaId) continue;
      const cls = classifyPrereqEntry(dp, peerHintById.get(dp), byId);
      if (cls.open && !cls.codeUnlocked) coBlockers.push(dp);
    }
    coBlockers.sort();
    const readyNext = depth === 1 && exists && status !== null && !isTerminalStatus(status) && coBlockers.length === 0;
    const stub = sup
      ? `Superseded by ${sup}`
      : deleted
        ? `Deleted (${id})`
        : !exists
          ? `Unavailable (${id})`
          : null;
    return frz({
      id,
      title: hint?.title ?? peer?.title ?? id,
      status,
      exists,
      deleted,
      resolution: hint?.resolution ?? peer?.resolution ?? null,
      supersededBy: sup,
      stub,
      depth,
      readyNext,
      coBlockerIds: frz(coBlockers),
      viaId,
    });
  };

  const directUnblocks: CompassNeighborEntry[] = [];
  const transitiveUnblocks: CompassNeighborEntry[] = [];
  const visitedDown = new Set<string>([task.id]);
  const bfsQ: Array<{ id: string; depth: number; viaId: string | null }> = [];
  for (const did of directUnblockIds) {
    if (visitedDown.has(did)) continue;
    visitedDown.add(did);
    const peer = byId.get(did);
    if (peer && isTerminalStatus(peer.status) && !resolveSupersededTarget(unblockHintById.get(did), peer)) continue;
    directUnblocks.push(buildDownstreamEntry(did, 1, null));
    bfsQ.push({ id: did, depth: 1, viaId: did });
  }
  while (bfsQ.length > 0) {
    const cur = bfsQ.shift()!;
    for (const nxt of [...(unblocks.get(cur.id) ?? [])].sort()) {
      if (visitedDown.has(nxt)) continue;
      visitedDown.add(nxt);
      const peer = byId.get(nxt);
      if (peer && isTerminalStatus(peer.status) && !resolveSupersededTarget(undefined, peer)) continue;
      transitiveUnblocks.push(buildDownstreamEntry(nxt, cur.depth + 1, cur.id));
      if (cur.depth < MAX_TASK_DEPTH) bfsQ.push({ id: nxt, depth: cur.depth + 1, viaId: cur.id });
    }
  }

  let rootHold: CompassRootHold | null = null;
  if (inCycle) {
    rootHold = frz({
      kind: 'cycle',
      label: 'Dependency cycle',
      detail: `${task.id} participates in a circular dependency chain.`,
      taskId: task.id,
    });
  } else if (isSubmittedAwaitingPromote(task) && opts.promoteState && shouldShowPromoteGateBanner(opts.promoteState, 1)) {
    const info = describePromoteGateBanner(opts.promoteState, 1);
    rootHold = frz({
      kind: 'promote',
      label: info.title,
      detail: info.detail,
      taskId: task.id,
    });
  } else if (openPrereqs.length > 0) {
    const primaryOpen = openPrereqs.find((p) => p.exists && !p.deleted) ?? openPrereqs[0]!;
    let leafId = primaryOpen.id;
    const walked = new Set<string>([task.id, leafId]);
    for (let hop = 0; hop < MAX_TASK_DEPTH; hop += 1) {
      const curNode = byId.get(leafId);
      if (!curNode) break;
      const upOpen = [...(deps.get(curNode.id) ?? [])].filter((id) => openSet.has(id) && !walked.has(id)).sort();
      if (upOpen.length === 0) break;
      leafId = upOpen[0]!;
      walked.add(leafId);
    }
    const leafTask = byId.get(leafId);
    if (leafTask && isSubmittedAwaitingPromote(leafTask)) {
      const promoteNote = opts.promoteState && shouldShowPromoteGateBanner(opts.promoteState, 1)
        ? describePromoteGateBanner(opts.promoteState, 1).detail
        : `Submitted (${leafTask.change?.submitted_change ?? 'change'}) awaiting live promote`;
      rootHold = frz({
        kind: 'promote',
        label: `Root hold: ${leafTask.id} awaiting promote`,
        detail: promoteNote,
        taskId: leafTask.id,
      });
    } else if (leafTask) {
      rootHold = frz({
        kind: 'blocker',
        label: `Root hold: ${leafTask.id} (${statusLabel(leafTask.status)})`,
        detail: leafTask.blocked_reason || leafTask.title,
        taskId: leafTask.id,
      });
    } else {
      const missingEntry = openPrereqs.find((p) => p.id === leafId);
      rootHold = frz({
        kind: 'blocker',
        label: `Root hold: ${leafId}`,
        detail: missingEntry?.stub ?? `Waiting on ${leafId}`,
        taskId: leafId,
      });
    }
  } else if (task.status === 'blocked' && task.blocked_reason) {
    rootHold = frz({
      kind: 'blocker',
      label: 'Blocked',
      detail: task.blocked_reason,
      taskId: task.id,
    });
  }

  const allOverlaps = detectFileScopeOverlaps(tasks, deps).overlaps;
  const overlaps = allOverlaps
    .filter((ov) => ov.taskIds.includes(task.id))
    .map((ov) => frz({ path: ov.path, taskIds: frz(ov.taskIds.filter((id) => id !== task.id)) }))
    .filter((ov) => ov.taskIds.length > 0);

  const relatesTo: CompassNeighborEntry[] = [...new Set(task.edges?.relates_to ?? [])]
    .sort()
    .map((rid) => {
      const peer = byId.get(rid);
      return frz({
        id: rid,
        title: peer?.title ?? rid,
        status: peer?.status ?? null,
        exists: Boolean(peer),
        deleted: false,
      });
    });

  const parentId = task.parent_id ?? task.edges?.parent_id ?? null;
  const parentPeer = parentId ? byId.get(parentId) : undefined;
  const parentTask: CompassNeighborEntry | null = parentId
    ? frz({
        id: parentId,
        title: parentPeer?.title ?? task.parent_title ?? parentId,
        status: parentPeer?.status ?? null,
        exists: Boolean(parentPeer),
        deleted: false,
      })
    : null;

  const childIdSet = new Set<string>([...task.children_ids, ...(task.edges?.child_ids ?? [])]);
  for (const t of tasks) {
    if ((t.parent_id ?? t.edges?.parent_id) === task.id) childIdSet.add(t.id);
  }
  const childTasks: CompassNeighborEntry[] = [...childIdSet]
    .sort()
    .map((cid) => {
      const peer = byId.get(cid);
      return frz({
        id: cid,
        title: peer?.title ?? cid,
        status: peer?.status ?? null,
        exists: Boolean(peer),
        deleted: false,
        supersededBy: normalizeTaskRefId(peer?.superseded_by),
      });
    });

  const supId = normalizeTaskRefId(task.superseded_by);
  const supPeer = supId ? byId.get(supId) : undefined;
  const supersededBy: CompassNeighborEntry | null = supId
    ? frz({
        id: supId,
        title: supPeer?.title ?? supId,
        status: supPeer?.status ?? null,
        exists: Boolean(supPeer),
        deleted: false,
      })
    : null;

  const supersedes: CompassNeighborEntry[] = tasks
    .filter((t) => t.id !== task.id && normalizeTaskRefId(t.superseded_by) === task.id)
    .sort((a, b) => a.id.localeCompare(b.id))
    .map((t) => frz({
      id: t.id,
      title: t.title,
      status: t.status,
      exists: true,
      deleted: false,
      supersededBy: task.id,
    }));

  const ownerWs = opts.wsByTaskId?.get(task.id);
  const surfaceSlug = resolveTaskSurface(task);

  return frz({
    task,
    territoryId: ownerWs?.id ?? `surface:${surfaceSlug}`,
    territoryTitle: ownerWs?.title ?? formatSurfaceTitle(surfaceSlug),
    parentTask,
    childTasks: frz(childTasks),
    origins: task.origins,
    openPrereqs: frz(openPrereqs),
    donePrereqs: frz(donePrereqs),
    directUnblocks: frz(directUnblocks),
    transitiveUnblocks: frz(transitiveUnblocks),
    totalUnblocksCount: directUnblocks.length + transitiveUnblocks.length,
    overlaps: frz(overlaps),
    relatesTo: frz(relatesTo),
    supersededBy,
    supersedes: frz(supersedes),
    rootHold,
    inCycle,
    attention: opts.attentions?.get(task.id) ?? null,
  });
}

const NON_HUMAN_AUTHOR_PREFIX_RE = /^(?:agent|role|system|store|node|external|bot|ci):/i;
const NON_HUMAN_AUTHOR_EXACT_RE = /^(?:system|store|unknown|bot|ci|automated|flywheel|health)$/i;

function extractHumanFeedbackAuthor(raw: string | null | undefined): string | null {
  const trimmed = typeof raw === 'string' ? raw.trim() : '';
  if (!trimmed) return null;
  if (isSyntheticTaskPrincipal(trimmed) || NON_HUMAN_AUTHOR_PREFIX_RE.test(trimmed)) return null;
  const bare = normalizeHumanHandle(trimmed);
  if (!bare || NON_HUMAN_AUTHOR_EXACT_RE.test(bare)) return null;
  return bare;
}

function formatResolutionBadge(resolution: string | null | undefined): string | null {
  const clean = typeof resolution === 'string' ? resolution.trim().toLowerCase() : '';
  if (!clean) return null;
  return clean.replace(/_/g, ' ');
}

function formatShortClock(ms: number): string {
  const d = new Date(ms);
  const hh = String(d.getUTCHours()).padStart(2, '0');
  const mm = String(d.getUTCMinutes()).padStart(2, '0');
  return `${hh}:${mm}`;
}

function formatWalkSpan(startMs: number, endMs: number): string {
  const s = formatShortClock(startMs);
  const e = formatShortClock(endMs);
  const mins = Math.max(0, Math.round((endMs - startMs) / 60_000));
  if (mins === 0) return `${s} (<1m)`;
  return `${s}\u2013${e} (${mins}m)`;
}

function resolveContainerInitiativeRoots(
  scopedTasks: readonly TaskRow[],
  byId: ReadonlyMap<string, TaskRow>,
): {
  readonly rootByTaskId: Map<string, string>;
  readonly rootMeta: Map<string, {
    readonly storeKey: string;
    readonly containerId: string;
    readonly title: string;
    readonly totalLeaves: number;
    readonly doneLeaves: number;
    readonly originThreadId: string | null;
    readonly originChannel: string | null;
  }>;
} {
  const parentOf = (t: TaskRow): string | null => t.parent_id ?? t.edges?.parent_id ?? null;
  const rootByTaskId = new Map<string, string>();
  const leafBuckets = new Map<string, { storeKey: string; containerId: string; leaves: TaskRow[] }>();

  for (const t of scopedTasks) {
    if (isContainerTask(t) || isSupersededTag(t) || t.status === 'archived' || t.status === 'cancelled') continue;
    let cur = t.id;
    const seen = new Set([cur]);
    for (let hop = 0; hop < MAX_TASK_DEPTH; hop += 1) {
      const node = byId.get(cur);
      const pid = node ? parentOf(node) : null;
      if (!pid || seen.has(pid)) break;
      if (!byId.has(pid) && !node?.parent_title) break;
      seen.add(pid);
      cur = pid;
    }
    if (cur !== t.id) {
      const sk = normalizeTaskStoreKey(t);
      const key = `${sk}\0${cur}`;
      let b = leafBuckets.get(key);
      if (!b) {
        b = { storeKey: sk, containerId: cur, leaves: [] };
        leafBuckets.set(key, b);
      }
      b.leaves.push(t);
    }
  }

  const rootMeta = new Map<string, {
    readonly storeKey: string;
    readonly containerId: string;
    readonly title: string;
    readonly totalLeaves: number;
    readonly doneLeaves: number;
    readonly originThreadId: string | null;
    readonly originChannel: string | null;
  }>();

  for (const [key, b] of leafBuckets) {
    const rootNode = byId.get(b.containerId);
    const isLegacyWrapper = LEGACY_WRAPPER_RE.test(b.containerId);
    if (isLegacyWrapper && b.leaves.length <= 1) continue;
    const declaredTotal = Math.max(
      b.leaves.length,
      rootNode?.rollup?.leaf_total ?? 0,
      rootNode?.children_ids?.length ?? 0,
    );
    if (b.leaves.length < 2 && (isLegacyWrapper || declaredTotal < 2)) continue;
    const doneLeaves = Math.max(
      b.leaves.filter((l) => l.status === 'done').length,
      rootNode?.rollup?.leaf_done ?? 0,
    );
    const firstChild = b.leaves.find((n) => n.parent_id === b.containerId && n.parent_title);
    const title = rootNode?.title ?? firstChild?.parent_title ?? b.containerId;
    const rootPrimary = rootNode ? partitionTaskOrigins(rootNode.origins, rootNode.origin_message_id).primary : null;
    const liveRootOrigin = rootPrimary && rootPrimary.exists && !rootPrimary.deleted ? rootPrimary : null;
    const originThreadId = rootNode?.origin_thread_id?.trim() || liveRootOrigin?.thread_id?.trim() || null;
    const originChannel = originThreadId
      ? (liveRootOrigin ? (liveRootOrigin.channel ?? 'main') : (rootNode?.channel ?? 'main'))
      : null;
    rootMeta.set(key, {
      storeKey: b.storeKey,
      containerId: b.containerId,
      title,
      totalLeaves: Math.max(declaredTotal, b.leaves.length),
      doneLeaves,
      originThreadId,
      originChannel,
    });
    for (const l of b.leaves) rootByTaskId.set(l.id, key);
  }
  return { rootByTaskId, rootMeta };
}

function summarizeAsksGroupStatus(items: readonly AsksItem[]): { readonly label: string; readonly tone: BadgeTone } {
  const open = items.filter((i) => !isTerminalStatus(i.task.status));
  if (open.length === 0) return { label: 'done', tone: 'ok' };
  if (open.some((i) => i.task.status === 'blocked' || i.task.status === 'needs_decision')) {
    return { label: 'blocked', tone: 'danger' };
  }
  if (open.some((i) => isSubmittedAwaitingPromote(i.task))) return { label: 'promoting', tone: 'info' };
  if (open.some((i) => i.task.status === 'in_review')) return { label: 'in review', tone: 'info' };
  if (open.some((i) => i.task.status === 'in_progress')) return { label: 'running', tone: 'accent' };
  if (open.some((i) => i.task.status === 'approved')) return { label: 'approved', tone: 'ok' };
  return { label: 'queued', tone: 'neutral' };
}

function buildAsksItem(
  t: TaskRow,
  originThreadsById: ReadonlyMap<string, WorkstreamOriginThread>,
  matchedTaskIds: ReadonlySet<string>,
  hasTaskFilter: boolean,
): AsksItem {
  const { primary: origin } = partitionTaskOrigins(t.origins, t.origin_message_id);
  const liveOrigin = origin && origin.exists && !origin.deleted ? origin : null;
  const originStub = origin && (!origin.exists || origin.deleted)
    ? (origin.stub || (origin.deleted ? 'Origin message deleted' : 'Origin message unavailable'))
    : null;
  const authorHandle = extractHumanFeedbackAuthor(liveOrigin?.author);
  const isFeedback = liveOrigin?.is_feedback === true;
  const createdAtMs = typeof liveOrigin?.created_at_ms === 'number'
    && Number.isFinite(liveOrigin.created_at_ms)
    && liveOrigin.created_at_ms > 0
    ? liveOrigin.created_at_ms
    : null;
  const contextView = (liveOrigin?.context_view ?? t.origin_context?.view ?? null)?.trim().toLowerCase() || null;
  const contextUrl = (liveOrigin?.context_url ?? t.origin_context?.url ?? null)?.trim() || null;
  const rawPreview = liveOrigin?.image_preview ?? null;
  const safeUrl = resolveSafeRasterThumbUrl(rawPreview);
  const imagePreview = safeUrl && rawPreview ? rawPreview : null;
  const hasUnsafeOrMissingPreview = Boolean((rawPreview && !safeUrl) || originStub);
  const originThreadId = (
    t.origin_thread_id?.trim()
    || liveOrigin?.thread_id?.trim()
    || (liveOrigin ? liveOrigin.id.trim() : '')
    || ''
  ) || null;
  let originChannel: string | null = null;
  if (originThreadId) {
    const serverOt = originThreadsById.get(originThreadId);
    if (serverOt) originChannel = serverOt.channel ?? 'main';
    else if (liveOrigin) originChannel = liveOrigin.channel ?? 'main';
    else originChannel = t.channel ?? 'main';
  }
  const changeRef = t.change?.submitted_change
    ?? t.change?.promoted_rev
    ?? t.change?.pending_change
    ?? null;
  const resolutionLabel = formatResolutionBadge(t.resolution);
  const storeKey = normalizeTaskStoreKey(t);
  const matched = !hasTaskFilter || matchedTaskIds.has(t.id);
  return frz({
    task: t,
    origin,
    authorHandle,
    isFeedback,
    createdAtMs,
    contextView,
    contextUrl,
    imagePreview,
    hasUnsafeOrMissingPreview,
    originStub,
    originThreadId,
    originChannel,
    changeRef,
    resolutionLabel,
    storeKey,
    matched,
    dimmed: hasTaskFilter && !matched,
  });
}

function partitionAsksLeaves(
  leafTasks: readonly TaskRow[],
  allLeaves: readonly TaskRow[],
  containerInfo: ReturnType<typeof resolveContainerInitiativeRoots>,
  originThreadsById: ReadonlyMap<string, WorkstreamOriginThread>,
  matchedTaskIds: ReadonlySet<string>,
  hasTaskFilter: boolean,
): AsksPartition {
  const items = leafTasks.map((t) => buildAsksItem(t, originThreadsById, matchedTaskIds, hasTaskFilter));
  const assigned = new Set<string>();

  // Tier 1: Multi-child active initiative / container leaves (excluding collapsed <=1-child legacy wrappers).
  const initBuckets = new Map<string, AsksItem[]>();
  for (const item of items) {
    const rootKey = containerInfo.rootByTaskId.get(item.task.id);
    if (!rootKey) continue;
    assigned.add(item.task.id);
    const list = initBuckets.get(rootKey);
    if (list) list.push(item);
    else initBuckets.set(rootKey, [item]);
  }
  const initiatives: AsksInitiativeGroup[] = [];
  for (const [rootKey, groupItems] of initBuckets) {
    if (hasTaskFilter && !groupItems.some((i) => i.matched)) continue;
    const meta = containerInfo.rootMeta.get(rootKey)!;
    const sorted = groupItems.slice().sort((a, b) => a.task.priority - b.task.priority || a.task.id.localeCompare(b.task.id));
    const openCount = sorted.filter((i) => !isTerminalStatus(i.task.status)).length;
    const doneInGroup = sorted.filter((i) => i.task.status === 'done').length;
    const serverOt = meta.originThreadId ? originThreadsById.get(meta.originThreadId) : undefined;
    initiatives.push(frz({
      id: `init:${meta.containerId}`,
      storeKey: meta.storeKey,
      containerId: meta.containerId,
      title: meta.title,
      items: frz(sorted),
      openCount,
      doneCount: Math.max(meta.doneLeaves, doneInGroup),
      totalCount: Math.max(meta.totalLeaves, sorted.length),
      originThreadId: meta.originThreadId,
      originChannel: serverOt ? (serverOt.channel ?? 'main') : meta.originChannel,
      matchedCount: sorted.filter((i) => i.matched).length,
    }));
  }
  initiatives.sort((a, b) => b.openCount - a.openCount || b.items.length - a.items.length || a.containerId.localeCompare(b.containerId));

  // Tier 2: Feedback walks (>= 2 remaining same-author, same-space human feedback tasks within <= 20 min gap).
  const fbByAuthorSpace = new Map<string, AsksItem[]>();
  for (const item of items) {
    if (assigned.has(item.task.id)) continue;
    if (!item.isFeedback || !item.authorHandle || item.createdAtMs === null) continue;
    const key = `${item.storeKey}\0${item.authorHandle}`;
    const list = fbByAuthorSpace.get(key);
    if (list) list.push(item);
    else fbByAuthorSpace.set(key, [item]);
  }
  const walks: AsksWalkGroup[] = [];
  for (const [, bucket] of fbByAuthorSpace) {
    const sorted = bucket.slice().sort((a, b) => (a.createdAtMs! - b.createdAtMs!) || a.task.id.localeCompare(b.task.id));
    const runs: AsksItem[][] = [];
    for (const item of sorted) {
      const prevRun = runs[runs.length - 1];
      const prevItem = prevRun?.[prevRun.length - 1];
      if (prevRun && prevItem && item.createdAtMs! - prevItem.createdAtMs! <= FEEDBACK_WALK_MAX_GAP_MS) {
        prevRun.push(item);
      } else {
        runs.push([item]);
      }
    }
    for (const run of runs) {
      if (run.length < 2) continue;
      for (const it of run) assigned.add(it.task.id);
      if (hasTaskFilter && !run.some((i) => i.matched)) continue;
      const first = run[0]!;
      const last = run[run.length - 1]!;
      const stopOrder: string[] = [];
      const stopCounts = new Map<string, number>();
      for (const it of run) {
        const view = it.contextView || resolveTaskSurface(it.task);
        if (!stopCounts.has(view)) stopOrder.push(view);
        stopCounts.set(view, (stopCounts.get(view) ?? 0) + 1);
      }
      const stops: AsksWalkStop[] = stopOrder.map((view) => frz({
        view,
        label: formatSurfaceTitle(view),
        count: stopCounts.get(view)!,
      }));
      walks.push(frz({
        id: `walk:${first.authorHandle}:${first.createdAtMs}`,
        storeKey: first.storeKey,
        authorKey: first.authorHandle!,
        authorLabel: `@${first.authorHandle!}`,
        startMs: first.createdAtMs!,
        endMs: last.createdAtMs!,
        spanMs: Math.max(0, last.createdAtMs! - first.createdAtMs!),
        stops: frz(stops),
        items: frz(run),
        runningCount: run.filter((i) => i.task.status === 'in_progress').length,
        doneCount: run.filter((i) => i.task.status === 'done').length,
        screenshotCount: run.filter((i) => i.imagePreview !== null).length,
        matchedCount: run.filter((i) => i.matched).length,
      }));
    }
  }
  walks.sort((a, b) => b.endMs - a.endMs || b.items.length - a.items.length || a.id.localeCompare(b.id));

  // Count total done siblings per thread across all loaded leaves for accurate `done/total` ratios on active threads.
  const allThreadDoneCounts = new Map<string, number>();
  for (const t of allLeaves) {
    if (t.status !== 'done') continue;
    const { primary } = partitionTaskOrigins(t.origins, t.origin_message_id);
    const live = primary && primary.exists && !primary.deleted ? primary : null;
    const tid = t.origin_thread_id?.trim() || live?.thread_id?.trim() || (live ? live.id.trim() : '');
    if (!tid) continue;
    const k = `${normalizeTaskStoreKey(t)}\0${tid}`;
    allThreadDoneCounts.set(k, (allThreadDoneCounts.get(k) ?? 0) + 1);
  }

  // Tier 3: Shared conversation / feedback threads (>= 2 remaining tasks sharing origin_thread_id).
  const byThread = new Map<string, AsksItem[]>();
  for (const item of items) {
    if (assigned.has(item.task.id) || !item.originThreadId) continue;
    const key = `${item.storeKey}\0${item.originThreadId}`;
    const list = byThread.get(key);
    if (list) list.push(item);
    else byThread.set(key, [item]);
  }
  const threads: AsksThreadGroup[] = [];
  for (const [key, bucket] of byThread) {
    if (bucket.length < 2) continue;
    for (const it of bucket) assigned.add(it.task.id);
    if (hasTaskFilter && !bucket.some((i) => i.matched)) continue;
    const sorted = bucket.slice().sort((a, b) => a.task.priority - b.task.priority || a.task.id.localeCompare(b.task.id));
    const first = sorted[0]!;
    const threadId = first.originThreadId!;
    const serverOt = originThreadsById.get(threadId);
    const liveItemOrigin = sorted.find((i) => i.origin && i.origin.exists && !i.origin.deleted)?.origin ?? null;
    const channel = serverOt
      ? (serverOt.channel ?? 'main')
      : liveItemOrigin
        ? (liveItemOrigin.channel ?? 'main')
        : (first.originChannel ?? 'main');
    const title = cleanWorkstreamTitle(serverOt?.title)
      || cleanWorkstreamTitle(liveItemOrigin?.title)
      || cleanWorkstreamTitle(first.task.title)
      || threadId;
    const openCount = sorted.filter((i) => !isTerminalStatus(i.task.status)).length;
    const doneInBucket = sorted.filter((i) => i.task.status === 'done').length;
    const doneCount = openCount > 0 ? Math.max(doneInBucket, allThreadDoneCounts.get(key) ?? 0) : doneInBucket;
    const totalCount = openCount > 0 ? openCount + doneCount : sorted.length;
    const st = summarizeAsksGroupStatus(sorted);
    threads.push(frz({
      id: `thread:${threadId}`,
      storeKey: first.storeKey,
      threadId,
      channel,
      title,
      items: frz(sorted),
      openCount,
      doneCount,
      totalCount,
      statusSummary: st.label,
      statusTone: st.tone,
      matchedCount: sorted.filter((i) => i.matched).length,
    }));
  }
  threads.sort((a, b) => b.openCount - a.openCount || b.items.length - a.items.length || a.threadId.localeCompare(b.threadId));

  // Tier 4: Solo asks (all remaining 1-task feedback / thread / unlinked leaves).
  const solo: AsksItem[] = [];
  for (const item of items) {
    if (assigned.has(item.task.id)) continue;
    assigned.add(item.task.id);
    if (hasTaskFilter && !item.matched) continue;
    solo.push(item);
  }
  solo.sort((a, b) => {
    const fa = a.isFeedback ? 0 : 1;
    const fb = b.isFeedback ? 0 : 1;
    if (fa !== fb) return fa - fb;
    return a.task.priority - b.task.priority || b.task.updated_at - a.task.updated_at || a.task.id.localeCompare(b.task.id);
  });

  const walksLeafCount = walks.reduce((acc, w) => acc + w.items.length, 0);
  const threadsLeafCount = threads.reduce((acc, th) => acc + th.items.length, 0);
  const initiativesLeafCount = initiatives.reduce((acc, ini) => acc + ini.items.length, 0);
  const soloLeafCount = solo.length;
  const screenshotCount = walks.reduce((acc, w) => acc + w.screenshotCount, 0)
    + threads.reduce((acc, th) => acc + th.items.filter((i) => i.imagePreview !== null).length, 0)
    + initiatives.reduce((acc, ini) => acc + ini.items.filter((i) => i.imagePreview !== null).length, 0)
    + solo.filter((i) => i.imagePreview !== null).length;

  return frz({
    walks: frz(walks),
    threads: frz(threads),
    initiatives: frz(initiatives),
    solo: frz(solo),
    walksLeafCount,
    threadsLeafCount,
    initiativesLeafCount,
    soloLeafCount,
    screenshotCount,
    totalLeaves: walksLeafCount + threadsLeafCount + initiativesLeafCount + soloLeafCount,
  });
}

/**
 * Projects the read-time `Asks` lens (`lens=asks`, `0` Store writes) with exact `N/N` open-leaf
 * coverage across 4 deterministic tiers (multi-child initiatives -> `<= 20m` human feedback walks
 * -> shared true-channel threads -> solo asks) plus per-task `completed_at_ms` horizon receipts.
 */
export function projectAsksView(
  tasks: readonly TaskRow[],
  opts: {
    readonly horizon?: TasksExploreHorizon;
    readonly filter?: TaskFilterInput;
    readonly viewerHandle?: string;
    readonly nowMs?: number;
    readonly sla?: TaskSlaThresholds;
    readonly attentions?: ReadonlyMap<string, TaskAttention>;
    readonly matchedTaskIds?: ReadonlySet<string>;
    readonly hasTaskFilter?: boolean;
    readonly originThreadsById?: ReadonlyMap<string, WorkstreamOriginThread>;
  } = {},
): AsksViewProjection {
  const filter = opts.filter ?? { scope: '', status: '', filter: '', q: '' };
  const horizon = resolveExploreHorizon(opts.horizon, filter.filter);
  const hasTaskFilter = opts.hasTaskFilter ?? hasNarrowingTaskFilter(filter);
  const nowMs = opts.nowMs ?? Date.now();
  const winMs = horizonWindowMs(horizon);
  const cutoffMs = winMs !== null ? nowMs - winMs : null;

  const statusLc = filter.status.trim().toLowerCase();
  const wantArchived = statusLc === 'archived'
    || /(?:^|\s)(?:#?status:archived|#archived)(?:\s|$)/i.test(filter.q);
  const wantCancelled = statusLc === 'cancelled' || statusLc === 'canceled'
    || /(?:^|\s)(?:#?status:cancell?ed|#cancell?ed)(?:\s|$)/i.test(filter.q);
  const scopedTasks = wantArchived && wantCancelled
    ? tasks
    : tasks.filter((t) => (wantArchived || t.status !== 'archived') && (wantCancelled || t.status !== 'cancelled'));
  const byId = buildTaskIndex(scopedTasks);
  const unblocksMap = computeTransitiveUnblocksMap(scopedTasks);
  const attentions = opts.attentions ?? (() => {
    const m = new Map<string, TaskAttention>();
    for (const t of scopedTasks) {
      const att = resolveTaskAttention(t, {
        ...(opts.viewerHandle ? { viewerHandle: opts.viewerHandle } : {}),
        nowMs,
        ...(opts.sla ? { sla: opts.sla } : {}),
        unblocksCount: unblocksMap.get(t.id) ?? 0,
      });
      if (att) m.set(t.id, att);
    }
    return m;
  })();

  const matchedTaskIds = opts.matchedTaskIds ?? (() => {
    const s = new Set<string>();
    for (const t of scopedTasks) {
      if (matchesTaskFilter(t, filter, opts.viewerHandle, { attention: attentions.get(t.id) ?? null, nowMs })) {
        s.add(t.id);
      }
    }
    return s;
  })();

  const originThreadsById = opts.originThreadsById ?? new Map<string, WorkstreamOriginThread>();
  const containerInfo = resolveContainerInitiativeRoots(scopedTasks, byId);
  const allLeaves = scopedTasks.filter((t) => !isContainerTask(t) && !isSupersededTag(t) && t.status !== 'archived' && t.status !== 'cancelled');
  const openLeaves = allLeaves.filter((t) => !isTerminalStatus(t.status));
  const activePart = partitionAsksLeaves(openLeaves, allLeaves, containerInfo, originThreadsById, matchedTaskIds, hasTaskFilter);

  const receiptMode = horizon !== 'now';
  const doneInWindow = receiptMode
    ? allLeaves.filter((t) => t.status === 'done' && (cutoffMs === null || completedMs(t) >= cutoffMs))
    : [];
  const receipts = receiptMode
    ? partitionAsksLeaves(doneInWindow, allLeaves, containerInfo, originThreadsById, matchedTaskIds, hasTaskFilter)
    : frz({
        walks: frz([]),
        threads: frz([]),
        initiatives: frz([]),
        solo: frz([]),
        walksLeafCount: 0,
        threadsLeafCount: 0,
        initiativesLeafCount: 0,
        soloLeafCount: 0,
        screenshotCount: 0,
        totalLeaves: 0,
      });

  return frz({
    horizon,
    receiptMode,
    walks: activePart.walks,
    threads: activePart.threads,
    initiatives: activePart.initiatives,
    solo: activePart.solo,
    walksLeafCount: activePart.walksLeafCount,
    threadsLeafCount: activePart.threadsLeafCount,
    initiativesLeafCount: activePart.initiativesLeafCount,
    soloLeafCount: activePart.soloLeafCount,
    screenshotCount: activePart.screenshotCount + receipts.screenshotCount,
    openTotal: hasTaskFilter ? activePart.totalLeaves : openLeaves.length,
    coveredOpen: activePart.totalLeaves,
    receipts,
    landedInWindowTotal: receipts.totalLeaves,
    hasTaskFilter,
  });
}

export function shouldShowPromoteGateBanner(
  promoteState: PromoteStateSummary | null | undefined,
  promotingCount: number,
): boolean {
  if (!promoteState) return false;
  if (promoteState.status !== 'active') return true;
  return (promoteState.failed_revs_count ?? 0) > 0 && promotingCount > 0;
}

export function describePromoteGateBanner(
  promoteState: PromoteStateSummary,
  promotingCount: number,
): { readonly tone: 'warning' | 'danger'; readonly title: string; readonly detail: string } {
  const tone: 'warning' | 'danger' =
    promoteState.status === 'blocked' || promoteState.status === 'failed' ? 'danger' : 'warning';
  const title = promoteState.status === 'paused'
    ? 'Promote paused'
    : promoteState.status === 'blocked'
      ? 'Promote blocked'
      : promoteState.status === 'failed'
        ? 'Promote failed'
        : 'Promote held';
  const parts: string[] = [];
  if (promotingCount > 0) parts.push(`${promotingCount} submitted awaiting promote`);
  if (promoteState.blocked_culprit_rev) parts.push(`culprit rev ${promoteState.blocked_culprit_rev}`);
  if ((promoteState.failed_revs_count ?? 0) > 0) {
    const c = promoteState.failed_revs_count!;
    const revs = promoteState.failed_revs && promoteState.failed_revs.length > 0
      ? ` (${promoteState.failed_revs.slice(-2).join(', ')})`
      : '';
    parts.push(`${c} failed rev${c === 1 ? '' : 's'}${revs}`);
  }
  if (promoteState.pause_reason) parts.push(promoteState.pause_reason);
  if (promoteState.error_summary) parts.push(promoteState.error_summary);
  if (parts.length === 0) {
    parts.push(promoteState.status === 'paused' ? 'Landing train is paused.' : 'Landing train requires attention.');
  }
  return { tone, title, detail: parts.join(' \u00b7 ') };
}

function formatSegBreakdown(ws: WorkstreamView): string {
  const parts: string[] = [];
  for (const st of SEG_STATUS_ORDER) {
    const cnt = ws.leaf_counts[st] ?? 0;
    if (cnt > 0) parts.push(`${cnt} ${statusLabel(st).toLowerCase()}`);
  }
  return parts.length > 0
    ? `${ws.total_count} tasks: ${parts.join(', ')}`
    : `${ws.total_count} tasks`;
}

function formatTerritorySub(terr: ExploreTerritory): string {
  const parts: string[] = [];
  if (terr.runningCount > 0) parts.push(`${terr.runningCount} running`);
  if (terr.promotingCount > 0) parts.push(`${terr.promotingCount} promoting`);
  if (terr.mergingCount > 0) parts.push(`${terr.mergingCount} merging`);
  if (terr.reviewCount > 0) parts.push(`${terr.reviewCount} in review`);
  if (terr.queuedCount > 0) parts.push(`${terr.queuedCount} queued`);
  if (terr.blockedCount > 0) parts.push(formatTasksBlocked(terr.blockedCount));
  if (parts.length === 0) {
    return `${terr.workstream.done_count}/${terr.workstream.total_count} done`;
  }
  return parts.join(' \u00b7 ');
}

function formatPulseSummary(pulse: ExploreMapPulse, horizon: TasksExploreHorizon, hasFilter: boolean): string {
  const parts: string[] = [`${pulse.openTotal} open`];
  if (pulse.running > 0) parts.push(`${pulse.running} running`);
  if (pulse.promoting > 0) parts.push(`${pulse.promoting} promoting`);
  if (pulse.merging > 0) parts.push(`${pulse.merging} merging`);
  if (pulse.review > 0) parts.push(`${pulse.review} in review`);
  if (pulse.queued > 0) parts.push(`${pulse.queued} queued`);
  if (pulse.blocked > 0) parts.push(`${pulse.blocked} blocked`);
  if (horizon !== 'now' && pulse.landedInWindow > 0) {
    parts.push(`+${pulse.landedInWindow} landed`);
  }
  if (hasFilter) {
    parts.push(`${pulse.matchedOpen} match${pulse.matchedOpen === 1 ? '' : 'es'}`);
  }
  return parts.join(' \u00b7 ');
}

export type ExploreNavVirtPath = readonly (readonly [string, string])[];

export interface ExploreFlowUiState {
  doneExpanded: boolean;
  independentExpanded: boolean | null;
  readonly compassDoneOpen: Set<string>;
}

export interface ExploreRenderHost {
  readonly doc: Document;
  readonly contentEl: HTMLElement;
  readonly signal: AbortSignal;
  readonly route: TasksBoardRouteParams;
  readonly proj: ExploreViewProjection;
  readonly promoteState: PromoteStateSummary | null;
  readonly stageCounts?: StageCounts | null;
  readonly holdCounts?: WorkHoldCounts | null;
  readonly waitingMode: boolean;
  readonly hasMoreTasks: boolean;
  readonly totalTasks: number | null;
  readonly loadingMore: boolean;
  readonly loadMore: () => void;
  readonly expandedWorkstreams: Set<string>;
  readonly openOverlapIds: Set<string>;
  readonly simulatedGateIds: Set<string>;
  readonly flowUiState: ExploreFlowUiState;
  readonly nudgeEnabled: boolean;
  readonly isNudgeCoolingDown: (taskId: string) => boolean;
  readonly nudgeTask: (taskId: string, storeId?: string) => void;
  readonly currentProfileSig: string;
  readonly mdOpts: TaskMarkdownOptions;
  readonly stickyBoard: StickySectionsHandle;
  readonly headerHandlers: WeakMap<HTMLElement, () => void>;
  readonly isInteractiveDescendant: (target: Element | null, boundary: Element) => boolean;
  readonly reuseShell: <K extends keyof HTMLElementTagNameMap>(
    key: string,
    tag: K,
    init: (el: HTMLElementTagNameMap[K]) => void,
  ) => HTMLElementTagNameMap[K];
  readonly getCachedHead: (id: string, key: readonly unknown[]) => HTMLElement | null;
  readonly setCachedHead: (id: string, key: readonly unknown[], el: HTMLElement) => void;
  readonly pushNav: (key: string, path: ExploreNavVirtPath) => void;
  readonly appendMaybeVirtual: <T>(
    out: HTMLElement[],
    virtualize: boolean,
    spec: TasksVirtualSectionSpec<T> & { readonly gap?: TasksVirtualGap },
  ) => void;
  readonly resolveCardBlocker: (t: TaskRow) => TaskBlocker | null;
  readonly makeClearBtn: () => HTMLElement;
  readonly makeStateCard: (title: string, desc: string, action?: HTMLElement) => HTMLElement;
  readonly openTaskDrawer: (taskId: string, navKey?: string) => void;
  readonly focusInExplore: (focusId: string) => void;
  readonly navigateRoute: (params: Record<string, string>) => void;
  readonly clearFocus: () => void;
  readonly setLens: (lens: TasksExploreLens) => void;
  readonly setHorizon: (horizon: TasksExploreHorizon) => void;
  readonly openPipeline: () => void;
  readonly openCreateDialog: () => void;
  readonly requestRender: (preserveScroll?: boolean) => void;
}

const horizonPopoverCallbacks = new WeakMap<HTMLElement, { setHorizon: (h: TasksExploreHorizon) => void }>();
const lensTabsCallbacks = new WeakMap<HTMLElement, { setLens: (l: TasksExploreLens) => void }>();
const gateCallbacks = new WeakMap<HTMLElement, { openPipeline: () => void; openFlow: () => void }>();

function createFlowRailSvg(doc: Document, row: FlowRailRow): SVGSVGElement {
  const step = 12;
  const width = Math.max(24, (MAX_FLOW_LANES + 1) * step);
  const height = 40;
  const svg = doc.createElementNS(SVG_NS, 'svg') as unknown as SVGSVGElement;
  svg.setAttribute('class', 'imp-tasks-flow-rail-svg');
  svg.setAttribute('viewBox', `0 0 ${width} ${height}`);
  svg.setAttribute('width', String(width));
  svg.setAttribute('height', String(height));
  svg.setAttribute('aria-hidden', 'true');
  svg.setAttribute('focusable', 'false');

  const xOf = (lane: number): number => 8 + Math.min(lane, MAX_FLOW_LANES - 1) * step;
  const cy = height / 2;

  for (const lane of row.activeLanes) {
    const lx = xOf(lane);
    const line = doc.createElementNS(SVG_NS, 'line');
    line.setAttribute('x1', String(lx));
    line.setAttribute('y1', '-12');
    line.setAttribute('x2', String(lx));
    line.setAttribute('y2', String(height + 12));
    line.setAttribute('class', 'imp-tasks-flow-line');
    svg.append(line);
  }

  const nx = xOf(row.lane);
  if (!row.isGate) {
    const px = xOf(row.parentLane);
    const path = doc.createElementNS(SVG_NS, 'path');
    const d = row.isLastChild
      ? `M ${px} -12 L ${px} ${cy} L ${nx} ${cy}`
      : `M ${px} -12 L ${px} ${height + 12} M ${px} ${cy} L ${nx} ${cy}`;
    path.setAttribute('d', d);
    path.setAttribute('class', 'imp-tasks-flow-elbow');
    svg.append(path);
  } else if (row.directUnblocks > 0) {
    const stem = doc.createElementNS(SVG_NS, 'line');
    stem.setAttribute('x1', String(nx));
    stem.setAttribute('y1', String(cy));
    stem.setAttribute('x2', String(nx));
    stem.setAttribute('y2', String(height + 12));
    stem.setAttribute('class', 'imp-tasks-flow-line');
    svg.append(stem);
  }

  const dot = doc.createElementNS(SVG_NS, 'circle');
  dot.setAttribute('cx', String(nx));
  dot.setAttribute('cy', String(cy));
  dot.setAttribute('r', row.isGate ? '4.5' : '3.5');
  dot.setAttribute('class', 'imp-tasks-flow-dot');
  svg.append(dot);
  return svg;
}

function renderFlowLens(
  host: ExploreRenderHost,
  rootKids: HTMLElement[],
  hasActiveFilter: boolean,
): 'content' | 'empty' | 'empty_filtered' {
  const { doc, proj, simulatedGateIds, flowUiState } = host;
  const allTasks = [...proj.byId.values()];
  for (const id of [...simulatedGateIds]) {
    const t = proj.byId.get(id);
    if (!t || !isOpenLeaf(t)) simulatedGateIds.delete(id);
  }

  const flow = projectFlowView(allTasks, {
    simulatedIds: simulatedGateIds,
    filter: host.route,
    attentions: proj.attentions,
    matchedTaskIds: proj.matchedTaskIds,
    hasTaskFilter: proj.hasTaskFilter,
    promoteState: host.promoteState,
  });

  if (flow.openTotal === 0) {
    if (hasActiveFilter) {
      rootKids.push(host.makeStateCard(
        'No matching dependency flows',
        'No open tasks match the active filter query.',
        host.makeClearBtn(),
      ));
      return 'empty_filtered';
    }
    if (proj.completedCount > 0) {
      rootKids.push(host.makeStateCard(
        'No open dependency chains',
        `All ${proj.completedCount} workstream${proj.completedCount === 1 ? '' : 's'} are complete.`,
        createBtnEl(doc, `Show all (${proj.completedCount})`, {
          variant: 'secondary',
          onClick: () => host.setHorizon('all'),
        }),
      ));
    } else {
      rootKids.push(host.makeStateCard(
        'No open tasks yet',
        'Create tasks with prerequisites to inspect dependency gates and domino simulations.',
        createBtnEl(doc, '+ New Task', { variant: 'primary', onClick: () => host.openCreateDialog() }),
      ));
    }
    return 'empty';
  }

  const summaryBar = mkTaskEl(doc, 'div', 'imp-tasks-flow-summary');
  summaryBar.dataset['part'] = 'flow-summary';
  const sumLeft = mkTaskEl(
    doc,
    'span',
    'imp-tasks-explore-pulse-text',
    `${flow.gateCount} blocking ${flow.gateCount === 1 ? 'task' : 'tasks'} \u00b7 ${flow.heldCount} waiting \u00b7 ${flow.openEdgeCount} open ${flow.openEdgeCount === 1 ? 'dependency' : 'dependencies'}`,
  );
  const sumRight = mkTaskEl(doc, 'div', 'imp-tasks-flow-summary-actions');

  const promoteGroup = flow.groups.find((g) => g.id === 'promote');
  if (promoteGroup) {
    const promGateIds = [
      ...promoteGroup.rows.filter((r) => r.isGate).map((r) => r.task.id),
      ...promoteGroup.alsoPromoting.map((t) => t.id),
    ];
    if (promGateIds.length > 0) {
      const allSim = promGateIds.every((id) => simulatedGateIds.has(id));
      const simPromBtn = mkTaskEl(doc, 'button', allSim ? 'imp-tasks-sim-btn is-active' : 'imp-tasks-sim-btn', allSim ? 'Sim: Promote \u2713' : 'Sim: Promote');
      simPromBtn.dataset['part'] = 'flow-sim-promote';
      simPromBtn.setAttribute('aria-pressed', allSim ? 'true' : 'false');
      simPromBtn.title = 'Simulate all awaiting-promote tasks landing (read-only, 0 ms)';
      simPromBtn.addEventListener('click', () => {
        if (allSim) {
          for (const id of promGateIds) simulatedGateIds.delete(id);
        } else {
          for (const id of promGateIds) simulatedGateIds.add(id);
        }
        host.requestRender(true);
      });
      sumRight.append(simPromBtn);
    }
  }

  if (flow.doneAncestors.length > 0) {
    const doneBtn = mkTaskEl(
      doc,
      'button',
      'imp-tasks-flow-done-toggle',
      `${flow.doneAncestors.length} done ${flowUiState.doneExpanded ? '\u25be' : '\u25b8'}`,
    );
    doneBtn.dataset['part'] = 'flow-done-toggle';
    doneBtn.setAttribute('aria-expanded', flowUiState.doneExpanded ? 'true' : 'false');
    doneBtn.addEventListener('click', () => {
      flowUiState.doneExpanded = !flowUiState.doneExpanded;
      host.requestRender(true);
    });
    sumRight.append(doneBtn);
  }

  const cov = mkTaskEl(doc, 'span', 'imp-tasks-explore-coverage', `${flow.coveredOpen}/${flow.openTotal}`);
  cov.dataset['part'] = 'explore-coverage';
  cov.title = `Open-leaf coverage: ${flow.coveredOpen} of ${flow.openTotal}`;
  sumRight.append(cov);

  summaryBar.append(sumLeft, sumRight);
  rootKids.push(summaryBar);

  if (flow.simulation.simulatedIds.length > 0) {
    const simBar = mkTaskEl(doc, 'div', 'imp-tasks-sim-banner');
    simBar.dataset['part'] = 'flow-sim-banner';
    const nSim = flow.simulation.simulatedIds.length;
    const nNow = flow.simulation.directFreedIds.length;
    const nNext = flow.simulation.transitiveFreedIds.length;
    const nPart = flow.simulation.partialIds.length;
    const parts = [
      `What-if simulation (read-only): ${nSim} gate${nSim === 1 ? '' : 's'}`,
      `frees ${nNow} now`,
    ];
    if (nNext > 0) parts.push(`${nNext} next`);
    if (nPart > 0) parts.push(`${nPart} partial`);
    simBar.append(mkTaskEl(doc, 'span', 'imp-tasks-sim-banner-text', parts.join(' \u00b7 ')));
    const clrBtn = mkTaskEl(doc, 'button', 'imp-tasks-sim-clear-btn', 'Clear');
    clrBtn.dataset['action'] = 'clear-sim';
    clrBtn.setAttribute('aria-label', 'Clear domino simulation');
    clrBtn.addEventListener('click', () => {
      simulatedGateIds.clear();
      host.requestRender(true);
    });
    simBar.append(clrBtn);
    rootKids.push(simBar);
  }

  if (flow.cycleTaskIds.length > 0) {
    const cyc = mkTaskEl(doc, 'div', 'imp-tasks-banner is-warn');
    cyc.dataset['part'] = 'flow-cycle-banner';
    cyc.textContent = `Circular dependency detected across ${flow.cycleTaskIds.length} task${flow.cycleTaskIds.length === 1 ? '' : 's'}: ${flow.cycleTaskIds.slice(0, 4).join(', ')}${flow.cycleTaskIds.length > 4 ? '\u2026' : ''}`;
    rootKids.push(cyc);
  }

  if (flowUiState.doneExpanded && flow.doneAncestors.length > 0) {
    const donePanel = mkTaskEl(doc, 'section', 'imp-tasks-flow-done-panel');
    donePanel.dataset['part'] = 'flow-done-panel';
    donePanel.append(mkTaskEl(doc, 'div', 'imp-tasks-section-label', `Completed ancestors (${flow.doneAncestors.length})`));
    const doneList = mkTaskEl(doc, 'div', 'imp-tasks-flow-done-list');
    for (const dt of flow.doneAncestors.slice(0, 40)) {
      const btn = mkTaskEl(doc, 'button', 'imp-tasks-flow-done-row');
      btn.dataset['taskId'] = dt.id;
      btn.append(mkTaskEl(doc, 'span', 'imp-tasks-flow-row-id', `\u2713 ${dt.id}`));
      const tSpan = mkTaskEl(doc, 'span', 'imp-tasks-flow-row-title');
      setTaskInlineMarkdown(tSpan, dt.title, { allowLinks: false });
      btn.append(tSpan);
      btn.addEventListener('click', () => host.focusInExplore(dt.id));
      doneList.append(btn);
    }
    if (flow.doneAncestors.length > 40) {
      doneList.append(mkTaskEl(doc, 'span', 'imp-tasks-ws-sub', `+${flow.doneAncestors.length - 40} more completed ancestors`));
    }
    donePanel.append(doneList);
    rootKids.push(donePanel);
  }

  const renderFlowRow = (row: FlowRailRow): HTMLElement => {
    const t = row.task;
    const el = mkTaskEl(doc, 'div', 'imp-tasks-flow-row');
    el.dataset['taskId'] = t.id;
    el.dataset['tone'] = row.tone;
    el.dataset['simState'] = row.sim.state;
    if (row.isGate) el.classList.add('is-gate');
    if (row.dimmed) el.classList.add('is-dimmed');
    if (row.inCycle) el.classList.add('is-cycle');
    if (row.sim.state !== 'none') el.classList.add(`is-sim-${row.sim.state}`);
    el.style.setProperty('--_flow-lane', String(row.lane));

    el.append(createFlowRailSvg(doc, row));

    const mainBtn = mkTaskEl(doc, 'button', 'imp-tasks-flow-row-main');
    mainBtn.dataset['navKey'] = `task:${t.id}`;
    mainBtn.dataset['taskId'] = t.id;
    const depAria = row.openPrereqIds.length > 0 ? ` depends on ${row.openPrereqIds.join(', ')}` : ' root gate';
    const simAria = row.sim.state !== 'none' ? ` (simulated ${row.sim.state})` : '';
    mainBtn.setAttribute('aria-label', `${t.id}: ${t.title}${depAria}${simAria}`);
    const idPrefix = row.glyph === '\u25cf' || row.glyph === '\u25cb' ? '' : `${row.glyph} `;
    mainBtn.append(mkTaskEl(doc, 'span', 'imp-tasks-flow-row-id', `${idPrefix}${t.id}`));
    const titleSpan = mkTaskEl(doc, 'span', 'imp-tasks-flow-row-title');
    setTaskInlineMarkdown(titleSpan, t.title, { allowLinks: false });
    mainBtn.append(titleSpan);
    if (row.isGate && t.change?.submitted_change) {
      mainBtn.append(mkTaskEl(doc, 'span', 'imp-tasks-flow-row-ref', t.change.submitted_change));
    } else if (row.isGate && t.change?.pending_change) {
      mainBtn.append(mkTaskEl(doc, 'span', 'imp-tasks-flow-row-ref', t.change.pending_change));
    }
    mainBtn.addEventListener('click', () => host.focusInExplore(t.id));
    el.append(mainBtn);

    const cues = mkTaskEl(doc, 'div', 'imp-tasks-flow-row-cues');
    if (row.inCycle) {
      cues.append(createBadgeEl(doc, 'cycle', 'danger', 'soft'));
    } else if (row.sim.state === 'landed') {
      cues.append(createBadgeEl(doc, 'sim landed', 'accent', 'soft'));
    } else if (row.sim.state === 'ready') {
      cues.append(createBadgeEl(doc, 'ready!', 'ok', 'soft'));
    } else if (row.sim.state === 'next') {
      const afterLbl = row.sim.afterSimulatedIds.length > 0
        ? `after ${row.sim.afterSimulatedIds[0]}`
        : 'next';
      cues.append(createBadgeEl(doc, afterLbl, 'info', 'soft'));
    } else if (row.sim.state === 'partial') {
      const rem = row.sim.remainingBlockerIds;
      const remLbl = rem.length <= 2 ? `+${rem.join(',')}` : `+${rem.length} open`;
      cues.append(createBadgeEl(doc, remLbl, 'warn', 'soft'));
    } else if (!row.isGate) {
      if (row.codeUnlocked && row.awaitingLivePromote) {
        cues.append(createBadgeEl(doc, 'code-unlocked', 'info', 'outline'));
      } else if (row.coBlockerIds.length > 0) {
        const coLbl = row.coBlockerIds.length <= 2
          ? `+${row.coBlockerIds.join(',')}`
          : `+${row.coBlockerIds.length} deps`;
        cues.append(createBadgeEl(doc, coLbl, 'neutral', 'outline'));
      }
    }

    if (row.isGate) {
      const isSim = simulatedGateIds.has(t.id);
      const simBtn = mkTaskEl(
        doc,
        'button',
        isSim ? 'imp-tasks-flow-sim-toggle is-active' : 'imp-tasks-flow-sim-toggle',
        row.unblocksTotal > 0 ? `\u2192 ${row.unblocksTotal}` : 'Sim',
      );
      simBtn.dataset['part'] = 'gate-sim-toggle';
      simBtn.dataset['gateId'] = t.id;
      simBtn.setAttribute('aria-pressed', isSim ? 'true' : 'false');
      simBtn.setAttribute('aria-label', `${isSim ? 'Stop simulating' : 'Simulate'} ${t.id} landing`);
      simBtn.title = isSim
        ? `Stop simulating ${t.id}`
        : `What if ${t.id} lands? (unblocks ${row.unblocksTotal})`;
      simBtn.addEventListener('click', (ev) => {
        ev.stopPropagation();
        if (simulatedGateIds.has(t.id)) simulatedGateIds.delete(t.id);
        else simulatedGateIds.add(t.id);
        host.requestRender(true);
      });
      cues.append(simBtn);
    }

    if (cues.childNodes.length > 0) el.append(cues);
    return el;
  };

  for (const grp of flow.groups) {
    const sec = mkTaskEl(doc, 'section', 'imp-tasks-flow-group');
    sec.dataset['flowGroup'] = grp.id;
    sec.dataset['impStickySection'] = '1';

    const head = mkTaskEl(doc, 'div', 'imp-tasks-flow-group-head imp-section-sticky-head');
    head.dataset['impStickyHead'] = '1';
    head.dataset['impStickyCollapsed'] = 'false';
    head.append(mkTaskEl(doc, 'span', 'imp-tasks-flow-group-title', `${grp.label} (${grp.gateCount})`));
    if (grp.freesNow > 0 || grp.freesNext > 0) {
      const fParts: string[] = [];
      if (grp.freesNow > 0) fParts.push(`frees ${grp.freesNow} now`);
      if (grp.freesNext > 0) fParts.push(`${grp.freesNext} next`);
      head.append(mkTaskEl(doc, 'span', 'imp-tasks-flow-group-frees', fParts.join(', ')));
    }
    sec.append(head);

    const list = mkTaskEl(doc, 'div', 'imp-tasks-flow-list');
    const listKids: HTMLElement[] = [];
    const virt = grp.rows.length > TASKS_VIRTUAL_THRESHOLD;
    const sid = `e:fl:${grp.id}`;
    for (const r of grp.rows) {
      host.pushNav(`task:${r.task.id}`, virt ? [[sid, r.task.id]] : []);
    }
    host.appendMaybeVirtual(listKids, virt, {
      id: sid,
      items: grp.rows,
      keyFor: (r) => r.task.id,
      render: renderFlowRow,
      estimateSize: EST_FLOW_ROW_PX,
    });
    list.append(...listKids);
    sec.append(list);

    if (grp.alsoPromoting.length > 0) {
      const also = mkTaskEl(doc, 'div', 'imp-tasks-flow-also');
      also.append(mkTaskEl(doc, 'span', 'imp-tasks-ws-sub', 'Also promoting (0 blocked):'));
      for (const pt of grp.alsoPromoting) {
        const b = mkTaskEl(doc, 'button', 'imp-tasks-overlap-task-btn', pt.id);
        b.dataset['taskId'] = pt.id;
        b.title = pt.title;
        b.addEventListener('click', () => host.focusInExplore(pt.id));
        also.append(b);
      }
      sec.append(also);
    }
    rootKids.push(sec);
  }

  if (flow.independent.length > 0) {
    const indOpen = flowUiState.independentExpanded ?? (flow.groups.length === 0 || hasActiveFilter);
    const indSec = mkTaskEl(doc, 'section', 'imp-tasks-flow-group imp-tasks-flow-independent');
    indSec.dataset['flowGroup'] = 'independent';
    indSec.dataset['impStickySection'] = '1';

    const indHead = mkTaskEl(doc, 'div', 'imp-tasks-flow-group-head imp-section-sticky-head');
    indHead.dataset['impStickyHead'] = '1';
    indHead.dataset['impStickyCollapsed'] = indOpen ? 'false' : 'true';
    const indToggle = mkTaskEl(
      doc,
      'button',
      'imp-tasks-flow-ind-toggle',
      `${indOpen ? '\u25be' : '\u25b8'} Independent \u00b7 no open deps (${flow.independent.length})`,
    );
    indToggle.dataset['part'] = 'flow-independent-toggle';
    indToggle.setAttribute('aria-expanded', indOpen ? 'true' : 'false');
    indToggle.addEventListener('click', () => {
      if (indOpen) host.stickyBoard.anchorCollapse(indHead);
      flowUiState.independentExpanded = !indOpen;
      host.requestRender(true);
    });
    indHead.append(indToggle);
    indSec.append(indHead);

    if (indOpen) {
      const indList = mkTaskEl(doc, 'div', 'imp-tasks-flow-list');
      const indKids: HTMLElement[] = [];
      const virtInd = flow.independent.length > TASKS_VIRTUAL_THRESHOLD;
      const indSid = 'e:fl:ind';
      for (const t of flow.independent) {
        host.pushNav(`task:${t.id}`, virtInd ? [[indSid, t.id]] : []);
      }
      host.appendMaybeVirtual(indKids, virtInd, {
        id: indSid,
        items: flow.independent,
        keyFor: (t) => t.id,
        render: (t) => {
          const att = proj.attentions.get(t.id) ?? null;
          const { glyph, tone } = dagStatusGlyph(t.status, att);
          const btn = mkTaskEl(doc, 'button', 'imp-tasks-flow-ind-row');
          btn.dataset['taskId'] = t.id;
          btn.dataset['navKey'] = `task:${t.id}`;
          btn.dataset['tone'] = tone;
          btn.append(mkTaskEl(doc, 'span', 'imp-tasks-flow-row-id', `${glyph} ${t.id}`));
          const titleSpan = mkTaskEl(doc, 'span', 'imp-tasks-flow-row-title');
          setTaskInlineMarkdown(titleSpan, t.title, { allowLinks: false });
          btn.append(titleSpan);
          btn.append(createBadgeEl(doc, statusLabel(t.status), statusTone(t.status), 'soft'));
          btn.addEventListener('click', () => host.focusInExplore(t.id));
          return btn;
        },
        estimateSize: EST_FLOW_ROW_PX,
      });
      indList.append(...indKids);
      indSec.append(indList);
    }
    rootKids.push(indSec);
  }

  const hint = mkTaskEl(doc, 'div', 'imp-tasks-explore-legend', 'Select a \u2192 count to simulate finishing that task \u00b7 select a task to see its dependencies');
  hint.dataset['part'] = 'flow-hint';
  rootKids.push(hint);

  return 'content';
}

function appendExploreLoadMore(host: ExploreRenderHost, rootKids: HTMLElement[]): void {
  if (!host.hasMoreTasks) return;
  const { doc, proj } = host;
  const moreWrap = mkTaskEl(doc, 'div', 'imp-tasks-explore-more-row');
  moreWrap.dataset['part'] = 'explore-load-more';
  const loadedCount = proj.byId.size;
  const lbl = host.loadingMore
    ? 'Loading more\u2026'
    : (host.totalTasks != null && host.totalTasks > loadedCount
        ? `Load more tasks (${loadedCount} of ${host.totalTasks})`
        : 'Load more tasks');
  moreWrap.append(createBtnEl(doc, lbl, {
    variant: 'outline',
    action: 'load-more-explore',
    disabled: host.loadingMore,
    onClick: () => host.loadMore(),
  }));
  rootKids.push(moreWrap);
}

function lensDisplayLabel(lens: TasksExploreLens): string {
  return lens === 'flow' ? 'Flow' : lens === 'asks' ? 'Asks' : 'Map';
}

function formatAsksPulseSummary(asks: AsksViewProjection): string {
  const parts: string[] = [];
  if (asks.walks.length > 0) parts.push(`${asks.walks.length} walk${asks.walks.length === 1 ? '' : 's'}`);
  if (asks.threads.length > 0) parts.push(`${asks.threads.length} thread${asks.threads.length === 1 ? '' : 's'}`);
  if (asks.initiatives.length > 0) {
    parts.push(`${asks.initiatives.length} initiative${asks.initiatives.length === 1 ? '' : 's'}`);
  }
  if (asks.solo.length > 0) parts.push(`${asks.solo.length} solo`);
  if (parts.length === 0) parts.push('0 open asks');
  if (asks.receiptMode) {
    parts.push(`${asks.landedInWindowTotal} shipped (${HORIZON_LABEL[asks.horizon]})`);
  }
  if (asks.screenshotCount > 0) {
    parts.push(`${asks.screenshotCount} shot${asks.screenshotCount === 1 ? '' : 's'}`);
  }
  return parts.join(' \u00b7 ');
}

function renderAsksLens(
  host: ExploreRenderHost,
  rootKids: HTMLElement[],
  hasActiveFilter: boolean,
): 'content' | 'empty' | 'empty_filtered' {
  const { doc, proj } = host;
  const activeHorizon = proj.horizon;
  const allTasks = [...proj.byId.values()];
  const asks = projectAsksView(allTasks, {
    horizon: activeHorizon,
    filter: host.route,
    attentions: proj.attentions,
    matchedTaskIds: proj.matchedTaskIds,
    hasTaskFilter: proj.hasTaskFilter,
    originThreadsById: proj.originThreadsById,
  });

  // 5-state contract: filtered-empty vs horizon-receipt-empty vs genuine empty.
  if (asks.openTotal === 0 && (!asks.receiptMode || asks.landedInWindowTotal === 0)) {
    if (hasActiveFilter) {
      rootKids.push(host.makeStateCard(
        'No matching asks',
        'No feedback walks, threads, initiatives, or solo asks match the active filter query.',
        host.makeClearBtn(),
      ));
      return 'empty_filtered';
    }
    if (asks.receiptMode) {
      const emptyCard = host.makeStateCard(
        activeHorizon === '24h'
          ? 'Nothing shipped in the last 24h'
          : activeHorizon === '7d'
            ? 'Nothing shipped in the last 7d'
            : 'No completed asks yet',
        'Switch to a wider horizon or inspect active work.',
        activeHorizon === '24h'
          ? createBtnEl(doc, 'Show 7d', { variant: 'secondary', onClick: () => host.setHorizon('7d') })
          : createBtnEl(doc, 'Show Now', { variant: 'secondary', onClick: () => host.setHorizon('now') }),
      );
      emptyCard.dataset['part'] = 'asks-receipts-empty';
      rootKids.push(emptyCard);
      return 'empty';
    }
    if (proj.completedCount > 0) {
      rootKids.push(host.makeStateCard(
        'No active asks',
        `All ${proj.completedCount} workstream${proj.completedCount === 1 ? '' : 's'} are complete.`,
        createBtnEl(doc, 'Show 24h receipts', { variant: 'secondary', onClick: () => host.setHorizon('24h') }),
      ));
    } else {
      rootKids.push(host.makeStateCard(
        'No asks yet',
        'File feedback or start a thread to track asks and shipped receipts here.',
        createBtnEl(doc, '+ New Task', { variant: 'primary', onClick: () => host.openCreateDialog() }),
      ));
    }
    return 'empty';
  }

  // Namespaced expansion state stored in `host.expandedWorkstreams` (covered by `uiSig` / `bodyKey`).
  const isGroupOpen = (storeKey: string, groupId: string, defaultOpen: boolean): boolean => {
    const ok = `asks:${storeKey}:${groupId}`;
    const ck = `asks:!:${storeKey}:${groupId}`;
    if (host.expandedWorkstreams.has(ok)) return true;
    if (host.expandedWorkstreams.has(ck)) return false;
    return defaultOpen;
  };
  const toggleGroup = (storeKey: string, groupId: string, currentlyOpen: boolean, headEl?: HTMLElement | null): void => {
    const ok = `asks:${storeKey}:${groupId}`;
    const ck = `asks:!:${storeKey}:${groupId}`;
    if (currentlyOpen) {
      if (headEl) host.stickyBoard.anchorCollapse(headEl);
      host.expandedWorkstreams.delete(ok);
      host.expandedWorkstreams.add(ck);
    } else {
      host.expandedWorkstreams.delete(ck);
      host.expandedWorkstreams.add(ok);
    }
    host.requestRender(true);
  };

  // Compact pulse bar + exact N/N open-leaf coverage receipt.
  const pulseRow = mkTaskEl(doc, 'div', 'imp-tasks-explore-pulse');
  pulseRow.dataset['part'] = 'asks-pulse';
  pulseRow.append(mkTaskEl(doc, 'span', 'imp-tasks-explore-pulse-text', formatAsksPulseSummary(asks)));
  const cov = mkTaskEl(doc, 'span', 'imp-tasks-explore-coverage', `${asks.coveredOpen}/${asks.openTotal}`);
  cov.dataset['part'] = 'explore-coverage';
  cov.title = `Open-leaf coverage: ${asks.coveredOpen} of ${asks.openTotal}`;
  pulseRow.append(cov);
  rootKids.push(pulseRow);

  const diffAvailable = !doc.querySelector?.('.imp-wb-views')
    || Boolean(doc.querySelector('[data-wb-view="diff"]:not([data-wb-disabled="true"])'));

  const renderAsksItemRow = (item: AsksItem, receiptRow: boolean, showChannelLink: boolean): HTMLElement => {
    const t = item.task;
    const att = proj.attentions.get(t.id) ?? null;
    const { glyph, tone } = dagStatusGlyph(t.status, att);
    const row = mkTaskEl(doc, 'div', receiptRow ? 'imp-tasks-asks-row is-receipt' : 'imp-tasks-asks-row');
    row.dataset['taskId'] = t.id;
    row.dataset['tone'] = tone;
    if (item.dimmed) row.classList.add('is-dimmed');
    if (proj.focusedTaskId === t.id) row.classList.add('is-focused');

    if (item.imagePreview) {
      const thumb = createSafeRasterThumbEl(doc, item.imagePreview, {
        width: 40,
        height: 28,
        className: 'imp-tasks-asks-thumb',
        label: item.imagePreview.filename || t.title,
        fallbackText: 'N/A',
      });
      if (thumb) row.append(thumb);
    } else if (item.hasUnsafeOrMissingPreview) {
      const stub = mkTaskEl(doc, 'span', 'imp-tasks-origin-thumb-stub imp-tasks-asks-thumb-stub', 'N/A');
      stub.dataset['part'] = 'origin-thumb-stub';
      stub.title = item.originStub || 'Origin preview unavailable';
      stub.setAttribute('aria-label', item.originStub || 'Origin preview unavailable');
      row.append(stub);
    }

    const mainBtn = mkTaskEl(doc, 'button', 'imp-tasks-asks-row-main');
    mainBtn.dataset['taskId'] = t.id;
    mainBtn.dataset['navKey'] = `task:${t.id}`;
    const metaBits: string[] = [];
    if (item.createdAtMs !== null) metaBits.push(formatShortClock(item.createdAtMs));
    if (item.contextView) metaBits.push(`/${item.contextView}`);
    if (item.originStub) metaBits.push(item.originStub);
    const titleWrap = mkTaskEl(doc, 'span', 'imp-tasks-asks-row-text');
    const titleLine = mkTaskEl(doc, 'span', 'imp-tasks-asks-row-title');
    titleLine.append(mkTaskEl(doc, 'span', 'imp-tasks-flow-row-id', `${glyph} `));
    const titleSpan = mkTaskEl(doc, 'span', 'imp-tasks-flow-row-title');
    setTaskInlineMarkdown(titleSpan, t.title, { allowLinks: false });
    titleLine.append(titleSpan);
    titleWrap.append(titleLine);
    if (metaBits.length > 0) {
      titleWrap.append(mkTaskEl(doc, 'span', 'imp-tasks-asks-row-sub', metaBits.join(' \u00b7 ')));
    }
    mainBtn.append(titleWrap);
    mainBtn.title = `${t.id} \u00b7 ${statusLabel(t.status)} \u2014 ${t.title}`;
    mainBtn.addEventListener('click', (ev) => {
      ev.stopPropagation();
      host.openTaskDrawer(t.id, `task:${t.id}`);
    });

    const cues = mkTaskEl(doc, 'div', 'imp-tasks-asks-row-cues');
    if (receiptRow && item.changeRef) {
      if (diffAvailable) {
        const chBtn = mkTaskEl(doc, 'button', 'imp-tasks-asks-change-btn', item.changeRef);
        chBtn.dataset['part'] = 'asks-change-ref';
        chBtn.title = `Open diff ${item.changeRef}`;
        chBtn.addEventListener('click', (ev) => {
          ev.stopPropagation();
          host.navigateRoute({ view: 'diff', change: item.changeRef!, task: t.id });
        });
        cues.append(chBtn);
      } else {
        cues.append(mkTaskEl(doc, 'code', 'imp-tasks-asks-change-code', item.changeRef));
      }
    }
    if (receiptRow && item.resolutionLabel) {
      cues.append(createBadgeEl(doc, item.resolutionLabel, 'ok', 'outline'));
    }
    if (showChannelLink && item.originThreadId && item.originChannel) {
      cues.append(createRouteLink(
        doc,
        `#${item.originChannel}`,
        { view: 'chat', channel: item.originChannel, thread: item.originThreadId },
        (p) => host.navigateRoute(p),
        'asks-origin-link',
        true,
      ));
    }
    if (!receiptRow) {
      const stateLbl = isSubmittedAwaitingPromote(t) ? 'promoting' : statusLabel(t.status).toLowerCase();
      cues.append(createBadgeEl(doc, stateLbl, isSubmittedAwaitingPromote(t) ? 'info' : statusTone(t.status), 'soft'));
    }
    const compassBtn = mkTaskEl(doc, 'button', 'imp-tasks-compass-jump-btn', '\u25ce');
    compassBtn.dataset['part'] = 'compass-jump';
    compassBtn.setAttribute('aria-label', `Focus ${t.id} in Task Compass`);
    compassBtn.title = `Focus ${t.id} in Task Compass`;
    compassBtn.addEventListener('click', (ev) => {
      ev.stopPropagation();
      host.focusInExplore(t.id);
    });
    cues.append(compassBtn);

    row.append(mainBtn, cues);
    return row;
  };

  const renderPartition = (part: AsksPartition, scopePrefix: string, receiptMode: boolean, container: HTMLElement[]): void => {
    // 1. Feedback walks (storyboard with route breadcrumbs, time span, and sized safe-raster thumbs).
    part.walks.forEach((walk, idx) => {
      const gid = `${scopePrefix}${walk.id}`;
      const isOpen = isGroupOpen(walk.storeKey, gid, idx === 0 || (hasActiveFilter && walk.matchedCount > 0));
      const sec = mkTaskEl(doc, 'section', 'imp-tasks-asks-group imp-tasks-asks-walk');
      sec.dataset['part'] = 'asks-walk';
      sec.dataset['asksGroupId'] = gid;
      sec.dataset['impStickySection'] = '1';

      const head = mkTaskEl(doc, 'div', 'imp-tasks-asks-head imp-section-sticky-head');
      head.dataset['impStickyHead'] = '1';
      head.dataset['impStickyCollapsed'] = isOpen ? 'false' : 'true';
      head.dataset['expanded'] = isOpen ? 'true' : 'false';
      const doToggle = (): void => toggleGroup(walk.storeKey, gid, isOpen, head);
      head.addEventListener('click', (ev) => {
        if (host.isInteractiveDescendant(ev.target as Element | null, head)) return;
        doToggle();
      });

      const toggleBtn = mkTaskEl(doc, 'button', 'imp-tasks-asks-toggle');
      toggleBtn.setAttribute('aria-expanded', isOpen ? 'true' : 'false');
      toggleBtn.dataset['navKey'] = `ws:${gid}`;
      host.pushNav(`ws:${gid}`, []);
      toggleBtn.addEventListener('click', (ev) => {
        ev.stopPropagation();
        doToggle();
      });
      const chev = mkTaskEl(doc, 'span', 'imp-tasks-chevron', isOpen ? '\u25be' : '\u25b8');
      chev.setAttribute('aria-hidden', 'true');
      const titleText = `${walk.authorLabel} walk \u00b7 ${formatWalkSpan(walk.startMs, walk.endMs)}`;
      toggleBtn.append(chev, mkTaskEl(doc, 'span', 'imp-tasks-focus-title', titleText));

      const cues = mkTaskEl(doc, 'div', 'imp-tasks-asks-cues');
      if (hasActiveFilter && walk.matchedCount > 0) {
        cues.append(createBadgeEl(doc, `${walk.matchedCount} match`, 'info', 'soft'));
      }
      if (receiptMode) {
        cues.append(createBadgeEl(doc, `${walk.items.length} shipped`, 'ok', 'soft'));
      } else if (walk.runningCount > 0) {
        cues.append(createBadgeEl(doc, `${walk.runningCount} running`, 'accent', 'soft'));
      } else {
        cues.append(createBadgeEl(doc, `${walk.items.length} open`, 'neutral', 'soft'));
      }

      head.append(toggleBtn, cues);
      sec.append(head);

      if (isOpen) {
        const body = mkTaskEl(doc, 'div', 'imp-tasks-asks-body');
        if (walk.stops.length > 0) {
          const routeBar = mkTaskEl(doc, 'div', 'imp-tasks-asks-route');
          routeBar.dataset['part'] = 'asks-walk-route';
          walk.stops.forEach((st, sIdx) => {
            if (sIdx > 0) routeBar.append(mkTaskEl(doc, 'span', 'imp-tasks-asks-route-arrow', '\u2192'));
            routeBar.append(mkTaskEl(doc, 'span', 'imp-tasks-asks-stop', `${st.label} ${st.count}`));
          });
          body.append(routeBar);
        }
        const list = mkTaskEl(doc, 'div', 'imp-tasks-asks-list');
        for (const item of walk.items) {
          host.pushNav(`task:${item.task.id}`, []);
          list.append(renderAsksItemRow(item, receiptMode, false));
        }
        body.append(list);
        sec.append(body);
      }
      container.push(sec);
    });

    // 2. Shared conversation / feedback threads (true channel: null -> #main).
    if (part.threads.length > 0) {
      if (!receiptMode) {
        const thSecHead = mkTaskEl(doc, 'div', 'imp-tasks-asks-sec-head');
        thSecHead.dataset['part'] = 'asks-threads-head';
        thSecHead.append(
          mkTaskEl(doc, 'span', 'imp-tasks-section-label', 'Active threads'),
          mkTaskEl(doc, 'span', 'imp-tasks-ws-sub', `${part.threadsLeafCount} task${part.threadsLeafCount === 1 ? '' : 's'}`),
        );
        container.push(thSecHead);
      }

      for (const th of part.threads) {
        const gid = `${scopePrefix}${th.id}`;
        const isOpen = isGroupOpen(th.storeKey, gid, receiptMode || (hasActiveFilter && th.matchedCount > 0));
        const sec = mkTaskEl(doc, 'section', 'imp-tasks-asks-group imp-tasks-asks-thread');
        sec.dataset['part'] = 'asks-thread';
        sec.dataset['asksGroupId'] = gid;
        sec.dataset['channel'] = th.channel;
        sec.dataset['impStickySection'] = '1';

        const head = mkTaskEl(doc, 'div', 'imp-tasks-asks-head imp-section-sticky-head');
        head.dataset['impStickyHead'] = '1';
        head.dataset['impStickyCollapsed'] = isOpen ? 'false' : 'true';
        head.dataset['expanded'] = isOpen ? 'true' : 'false';
        const doToggle = (): void => toggleGroup(th.storeKey, gid, isOpen, head);
        head.addEventListener('click', (ev) => {
          if (host.isInteractiveDescendant(ev.target as Element | null, head)) return;
          doToggle();
        });

        const toggleBtn = mkTaskEl(doc, 'button', 'imp-tasks-asks-toggle');
        toggleBtn.setAttribute('aria-expanded', isOpen ? 'true' : 'false');
        toggleBtn.dataset['navKey'] = `ws:${gid}`;
        host.pushNav(`ws:${gid}`, []);
        toggleBtn.addEventListener('click', (ev) => {
          ev.stopPropagation();
          doToggle();
        });
        const chev = mkTaskEl(doc, 'span', 'imp-tasks-chevron', isOpen ? '\u25be' : '\u25b8');
        chev.setAttribute('aria-hidden', 'true');
        const tSpan = mkTaskEl(doc, 'span', 'imp-tasks-focus-title');
        setTaskInlineMarkdown(tSpan, th.title, { allowLinks: false });
        toggleBtn.append(chev, tSpan);

        const cues = mkTaskEl(doc, 'div', 'imp-tasks-asks-cues');
        cues.append(createRouteLink(
          doc,
          `#${th.channel}`,
          { view: 'chat', channel: th.channel, thread: th.threadId },
          (p) => host.navigateRoute(p),
          'asks-thread-channel',
          true,
        ));
        const countLabel = receiptMode ? `${th.items.length} shipped` : `${th.doneCount}/${th.totalCount}`;
        cues.append(mkTaskEl(doc, 'span', 'imp-tasks-rollup-stats', countLabel));
        if (!receiptMode) {
          cues.append(createBadgeEl(doc, th.statusSummary, th.statusTone, 'soft'));
        }

        head.append(toggleBtn, cues);
        sec.append(head);

        if (isOpen) {
          const list = mkTaskEl(doc, 'div', 'imp-tasks-asks-list');
          for (const item of th.items) {
            host.pushNav(`task:${item.task.id}`, []);
            list.append(renderAsksItemRow(item, receiptMode, false));
          }
          sec.append(list);
        }
        container.push(sec);
      }
    }

    // 3. Multi-child initiatives / containers.
    if (part.initiatives.length > 0) {
      if (!receiptMode) {
        const iniHead = mkTaskEl(doc, 'div', 'imp-tasks-asks-sec-head');
        iniHead.dataset['part'] = 'asks-initiatives-head';
        iniHead.append(
          mkTaskEl(doc, 'span', 'imp-tasks-section-label', 'Initiatives'),
          mkTaskEl(doc, 'span', 'imp-tasks-ws-sub', `${part.initiativesLeafCount} task${part.initiativesLeafCount === 1 ? '' : 's'}`),
        );
        container.push(iniHead);
      }

      for (const ini of part.initiatives) {
        const gid = `${scopePrefix}${ini.id}`;
        const isOpen = isGroupOpen(ini.storeKey, gid, receiptMode || (hasActiveFilter && ini.matchedCount > 0));
        const sec = mkTaskEl(doc, 'section', 'imp-tasks-asks-group imp-tasks-asks-initiative');
        sec.dataset['part'] = 'asks-initiative';
        sec.dataset['asksGroupId'] = gid;
        sec.dataset['impStickySection'] = '1';

        const head = mkTaskEl(doc, 'div', 'imp-tasks-asks-head imp-section-sticky-head');
        head.dataset['impStickyHead'] = '1';
        head.dataset['impStickyCollapsed'] = isOpen ? 'false' : 'true';
        head.dataset['expanded'] = isOpen ? 'true' : 'false';
        const doToggle = (): void => toggleGroup(ini.storeKey, gid, isOpen, head);
        head.addEventListener('click', (ev) => {
          if (host.isInteractiveDescendant(ev.target as Element | null, head)) return;
          doToggle();
        });

        const toggleBtn = mkTaskEl(doc, 'button', 'imp-tasks-asks-toggle');
        toggleBtn.setAttribute('aria-expanded', isOpen ? 'true' : 'false');
        toggleBtn.dataset['navKey'] = `ws:${gid}`;
        host.pushNav(`ws:${gid}`, []);
        toggleBtn.addEventListener('click', (ev) => {
          ev.stopPropagation();
          doToggle();
        });
        const chev = mkTaskEl(doc, 'span', 'imp-tasks-chevron', isOpen ? '\u25be' : '\u25b8');
        chev.setAttribute('aria-hidden', 'true');
        const tSpan = mkTaskEl(doc, 'span', 'imp-tasks-focus-title');
        setTaskInlineMarkdown(tSpan, ini.title, { allowLinks: false });
        toggleBtn.append(chev, tSpan);

        const cues = mkTaskEl(doc, 'div', 'imp-tasks-asks-cues');
        if (ini.originThreadId && ini.originChannel) {
          cues.append(createRouteLink(
            doc,
            `#${ini.originChannel}`,
            { view: 'chat', channel: ini.originChannel, thread: ini.originThreadId },
            (p) => host.navigateRoute(p),
            'asks-origin-link',
            true,
          ));
        }
        cues.append(mkTaskEl(
          doc,
          'span',
          'imp-tasks-rollup-stats',
          receiptMode ? `${ini.items.length} shipped` : `${ini.doneCount}/${ini.totalCount}`,
        ));

        head.append(toggleBtn, cues);
        sec.append(head);

        if (isOpen) {
          const list = mkTaskEl(doc, 'div', 'imp-tasks-asks-list');
          for (const item of ini.items) {
            host.pushNav(`task:${item.task.id}`, []);
            list.append(renderAsksItemRow(item, receiptMode, false));
          }
          sec.append(list);
        }
        container.push(sec);
      }
    }

    // 4. Solo asks (single-item feedback / thread / unlinked leaves).
    if (part.solo.length > 0) {
      const gid = `${scopePrefix}solo`;
      const defaultOpen = receiptMode
        || hasActiveFilter
        || (part.walks.length === 0 && part.threads.length === 0 && part.initiatives.length === 0)
        || part.solo.length <= 10;
      const isOpen = isGroupOpen('default', gid, defaultOpen);
      const sec = mkTaskEl(doc, 'section', 'imp-tasks-asks-group imp-tasks-asks-solo');
      sec.dataset['part'] = 'asks-solo';
      sec.dataset['asksGroupId'] = gid;
      sec.dataset['impStickySection'] = '1';

      const head = mkTaskEl(doc, 'div', 'imp-tasks-asks-head imp-section-sticky-head');
      head.dataset['impStickyHead'] = '1';
      head.dataset['impStickyCollapsed'] = isOpen ? 'false' : 'true';
      head.dataset['expanded'] = isOpen ? 'true' : 'false';
      const doToggle = (): void => toggleGroup('default', gid, isOpen, head);
      head.addEventListener('click', (ev) => {
        if (host.isInteractiveDescendant(ev.target as Element | null, head)) return;
        doToggle();
      });

      const toggleBtn = mkTaskEl(doc, 'button', 'imp-tasks-asks-toggle');
      toggleBtn.setAttribute('aria-expanded', isOpen ? 'true' : 'false');
      toggleBtn.dataset['navKey'] = `ws:${gid}`;
      host.pushNav(`ws:${gid}`, []);
      toggleBtn.addEventListener('click', (ev) => {
        ev.stopPropagation();
        doToggle();
      });
      const chev = mkTaskEl(doc, 'span', 'imp-tasks-chevron', isOpen ? '\u25be' : '\u25b8');
      chev.setAttribute('aria-hidden', 'true');
      toggleBtn.append(
        chev,
        mkTaskEl(doc, 'span', 'imp-tasks-focus-title', receiptMode ? 'Solo shipped asks' : 'Solo asks'),
      );

      const cues = mkTaskEl(doc, 'div', 'imp-tasks-asks-cues');
      cues.append(mkTaskEl(doc, 'span', 'imp-tasks-rollup-stats', `${part.solo.length}`));
      head.append(toggleBtn, cues);
      sec.append(head);

      if (isOpen) {
        const list = mkTaskEl(doc, 'div', 'imp-tasks-asks-list');
        const listKids: HTMLElement[] = [];
        const virtSolo = part.solo.length > TASKS_VIRTUAL_THRESHOLD;
        const soloSid = `e:asks:${gid}`;
        for (const item of part.solo) {
          host.pushNav(`task:${item.task.id}`, virtSolo ? [[soloSid, item.task.id]] : []);
        }
        host.appendMaybeVirtual(listKids, virtSolo, {
          id: soloSid,
          items: part.solo,
          keyFor: (it) => it.task.id,
          render: (it) => renderAsksItemRow(it, receiptMode, true),
          estimateSize: EST_MAP_TASK_ROW_PX,
        });
        list.append(...listKids);
        sec.append(list);
      }
      container.push(sec);
    }
  };

  const renderReceiptsSection = (): HTMLElement => {
    const recWrap = mkTaskEl(doc, 'section', 'imp-tasks-asks-receipts');
    recWrap.dataset['part'] = 'asks-receipts';
    recWrap.dataset['horizon'] = activeHorizon;
    const recHead = mkTaskEl(doc, 'div', 'imp-tasks-asks-sec-head');
    const heading = activeHorizon === '24h'
      ? 'What my asks shipped \u00b7 24h'
      : activeHorizon === '7d'
        ? 'Shipped asks \u00b7 7d'
        : 'All shipped asks';
    recHead.append(
      mkTaskEl(doc, 'span', 'imp-tasks-section-label', heading),
      mkTaskEl(doc, 'span', 'imp-tasks-ws-sub', `${asks.landedInWindowTotal} landed`),
    );
    recWrap.append(recHead);
    if (asks.landedInWindowTotal === 0) {
      const emptyNote = mkTaskEl(
        doc,
        'div',
        'imp-tasks-asks-receipts-empty',
        activeHorizon === '24h'
          ? 'No asks shipped in the last 24h.'
          : activeHorizon === '7d'
            ? 'No asks shipped in the last 7d.'
            : 'No completed asks yet.',
      );
      emptyNote.dataset['part'] = 'asks-receipts-empty';
      if (activeHorizon === '24h') {
        emptyNote.append(
          createBtnEl(doc, 'Show 7d', { variant: 'ghost', onClick: () => host.setHorizon('7d') }),
        );
      }
      recWrap.append(emptyNote);
    } else {
      const recKids: HTMLElement[] = [];
      renderPartition(asks.receipts, `rec:${activeHorizon}:`, true, recKids);
      recWrap.append(...recKids);
    }
    return recWrap;
  };

  // On `24h`, surface "What my asks shipped" first; on `7d`/`all`, show active asks then shipped receipts.
  if (asks.receiptMode && activeHorizon === '24h') {
    rootKids.push(renderReceiptsSection());
  }

  if (asks.openTotal > 0) {
    renderPartition({
      walks: asks.walks,
      threads: asks.threads,
      initiatives: asks.initiatives,
      solo: asks.solo,
      walksLeafCount: asks.walksLeafCount,
      threadsLeafCount: asks.threadsLeafCount,
      initiativesLeafCount: asks.initiativesLeafCount,
      soloLeafCount: asks.soloLeafCount,
      screenshotCount: asks.screenshotCount,
      totalLeaves: asks.coveredOpen,
    }, 'open:', false, rootKids);
  }

  if (asks.receiptMode && activeHorizon !== '24h') {
    rootKids.push(renderReceiptsSection());
  }

  if (activeHorizon === 'now' && proj.completedCount > 0) {
    const compBtn = mkTaskEl(
      doc,
      'button',
      'imp-tasks-explore-completed-foot',
      '\u25b8 Shipped receipts (24h)',
    );
    compBtn.title = `${proj.completedCount} completed workstream${proj.completedCount === 1 ? '' : 's'} all time`;
    compBtn.dataset['part'] = 'explore-completed-footer';
    compBtn.addEventListener('click', () => host.setHorizon('24h'));
    rootKids.push(compBtn);
  }

  return 'content';
}

function renderCompassNeighborRow(
  host: ExploreRenderHost,
  entry: CompassNeighborEntry,
  direction: 'up' | 'down' | 'child' | 'lineage',
): HTMLElement {
  const { doc } = host;
  const att = host.proj.attentions.get(entry.id) ?? null;
  const { glyph, tone } = dagStatusGlyph(entry.status, att);

  if (entry.supersededBy) {
    const row = mkTaskEl(doc, 'div', 'imp-tasks-compass-neighbor is-superseded');
    row.dataset['neighborId'] = entry.id;
    row.dataset['direction'] = direction;
    const btn = mkTaskEl(doc, 'button', 'imp-tasks-compass-neighbor-btn');
    btn.append(mkTaskEl(doc, 'span', 'imp-tasks-flow-row-id', `${glyph} ${entry.id}`));
    const tSpan = mkTaskEl(doc, 'span', 'imp-tasks-flow-row-title');
    setTaskInlineMarkdown(tSpan, entry.title, { allowLinks: false });
    btn.append(tSpan);
    btn.append(createBadgeEl(doc, `superseded by ${entry.supersededBy}`, 'neutral', 'outline'));
    btn.addEventListener('click', () => host.focusInExplore(entry.supersededBy!));
    row.append(btn);
    return row;
  }

  if (!entry.exists || entry.deleted) {
    const stub = mkTaskEl(doc, 'div', 'imp-tasks-compass-stub');
    stub.dataset['neighborId'] = entry.id;
    stub.dataset['part'] = 'compass-absent-stub';
    stub.textContent = entry.stub ?? (entry.deleted ? `Deleted (${entry.id})` : `Unavailable (${entry.id})`);
    return stub;
  }

  const row = mkTaskEl(doc, 'div', 'imp-tasks-compass-neighbor');
  row.dataset['neighborId'] = entry.id;
  row.dataset['direction'] = direction;
  row.dataset['tone'] = tone;
  if (entry.depth && entry.depth > 1) row.style.setProperty('--_compass-depth', String(Math.min(entry.depth - 1, 4)));

  const btn = mkTaskEl(doc, 'button', 'imp-tasks-compass-neighbor-btn');
  btn.dataset['taskId'] = entry.id;
  btn.dataset['navKey'] = `task:${entry.id}`;
  btn.append(mkTaskEl(doc, 'span', 'imp-tasks-flow-row-id', `${glyph} ${entry.id}`));
  const tSpan = mkTaskEl(doc, 'span', 'imp-tasks-flow-row-title');
  setTaskInlineMarkdown(tSpan, entry.title, { allowLinks: false });
  btn.append(tSpan);

  if (direction === 'up' && entry.codeUnlocked) {
    btn.append(createBadgeEl(doc, 'code-unlocked', 'info', 'outline'));
  } else if (direction === 'down') {
    if (entry.readyNext) {
      btn.append(createBadgeEl(doc, 'ready next', 'ok', 'soft'));
    } else if (entry.coBlockerIds && entry.coBlockerIds.length > 0) {
      const co = entry.coBlockerIds.length <= 2
        ? `+${entry.coBlockerIds.join(',')}`
        : `+${entry.coBlockerIds.length} deps`;
      btn.append(createBadgeEl(doc, co, 'warn', 'outline'));
    } else if (entry.viaId) {
      btn.append(createBadgeEl(doc, `via ${entry.viaId}`, 'neutral', 'outline'));
    }
  } else if (entry.status) {
    btn.append(createBadgeEl(doc, statusLabel(entry.status), statusTone(entry.status), 'soft'));
  }

  btn.addEventListener('click', () => host.focusInExplore(entry.id));
  row.append(btn);
  return row;
}

function renderTaskCompass(
  host: ExploreRenderHost,
  compass: TaskCompassProjection,
  activeLens: TasksExploreLens,
  rootKids: HTMLElement[],
): 'content' {
  const { doc, flowUiState } = host;
  const t = compass.task;

  const nav = mkTaskEl(doc, 'nav', 'imp-tasks-breadcrumbs imp-tasks-compass-crumbs');
  nav.setAttribute('aria-label', 'Task Compass navigation');
  const crumbLeft = mkTaskEl(doc, 'div', 'imp-tasks-compass-crumb-trail');
  const lensLabel = lensDisplayLabel(activeLens);
  const backBtn = mkTaskEl(doc, 'button', 'imp-tasks-crumb-btn', `\u2190 ${lensLabel}`);
  backBtn.dataset['action'] = 'compass-back';
  backBtn.addEventListener('click', () => host.clearFocus());
  crumbLeft.append(backBtn);

  if (compass.parentTask) {
    const pBtn = mkTaskEl(doc, 'button', 'imp-tasks-crumb-btn');
    setTaskInlineMarkdown(pBtn, compass.parentTask.title, { allowLinks: false });
    pBtn.addEventListener('click', () => host.focusInExplore(compass.parentTask!.id));
    crumbLeft.append(doc.createTextNode(' / '), pBtn);
  } else if (compass.territoryTitle && compass.territoryId && compass.territoryId !== t.id) {
    const terrEl = mkTaskEl(doc, 'span', 'imp-tasks-crumb-btn');
    setTaskInlineMarkdown(terrEl, compass.territoryTitle, { allowLinks: false });
    crumbLeft.append(doc.createTextNode(' / '), terrEl);
  }
  const curCrumb = mkTaskEl(doc, 'span', 'imp-tasks-crumb-btn is-current');
  setTaskInlineMarkdown(curCrumb, t.title, { allowLinks: false });
  crumbLeft.append(doc.createTextNode(' / '), curCrumb);

  const openDetBtn = mkTaskEl(doc, 'button', 'imp-tasks-crumb-btn imp-tasks-compass-open-detail', 'Open detail \u2192');
  openDetBtn.dataset['action'] = 'compass-open-detail';
  openDetBtn.addEventListener('click', () => host.openTaskDrawer(t.id, `task:${t.id}`));

  nav.append(crumbLeft, openDetBtn);
  rootKids.push(nav);

  const wrap = mkTaskEl(doc, 'div', 'imp-tasks-compass');
  wrap.dataset['part'] = 'task-compass';
  wrap.dataset['compassTaskId'] = t.id;

  const north = mkTaskEl(doc, 'section', 'imp-tasks-compass-section');
  north.dataset['part'] = 'compass-north';
  const northHead = mkTaskEl(doc, 'div', 'imp-tasks-compass-sec-head');
  northHead.append(mkTaskEl(doc, 'span', 'imp-tasks-section-label', 'Why \u00b7 Origin & Upstream'));
  const depSummary = `${compass.openPrereqs.length + compass.donePrereqs.length} dep${compass.openPrereqs.length + compass.donePrereqs.length === 1 ? '' : 's'}`;
  northHead.append(mkTaskEl(doc, 'span', 'imp-tasks-ws-sub', depSummary));
  north.append(northHead);

  const { primary: primaryOrigin } = partitionTaskOrigins(compass.origins, t.origin_message_id);
  const originView = primaryOrigin?.context_view ?? t.origin_context?.view ?? null;
  if (primaryOrigin || originView) {
    const origCard = mkTaskEl(doc, 'div', 'imp-tasks-compass-origin');
    origCard.dataset['part'] = 'compass-origin';
    const origBody = mkTaskEl(doc, 'div', 'imp-tasks-compass-origin-body');
    const origMeta = mkTaskEl(doc, 'div', 'imp-tasks-chip-row');
    if (primaryOrigin && primaryOrigin.exists && !primaryOrigin.deleted) {
      const ch = primaryOrigin.channel ?? 'main';
      origMeta.append(createRouteLink(
        doc,
        `#${ch}`,
        { view: 'chat', channel: ch, thread: primaryOrigin.thread_id ?? primaryOrigin.id },
        (p) => host.navigateRoute(p),
      ));
    }
    if (originView) {
      origMeta.append(createBadgeEl(doc, `/${originView}`, 'info', 'outline'));
    }
    if (origMeta.childNodes.length > 0) origBody.append(origMeta);

    if (primaryOrigin) {
      if (primaryOrigin.exists && !primaryOrigin.deleted) {
        const quote = primaryOrigin.title || primaryOrigin.text || '';
        if (quote) {
          const qEl = mkTaskEl(doc, 'div', 'imp-tasks-compass-origin-quote');
          setTaskInlineMarkdown(qEl, quote, { allowLinks: false });
          origBody.append(qEl);
        }
      } else {
        origBody.append(mkTaskEl(
          doc,
          'span',
          'imp-tasks-stub',
          primaryOrigin.stub || (primaryOrigin.deleted ? 'Origin message deleted' : 'Origin message unavailable'),
        ));
      }
    }
    origCard.append(origBody);
    const thumb = primaryOrigin?.exists && !primaryOrigin.deleted
      ? createSafeRasterThumbEl(doc, primaryOrigin.image_preview, { width: 96, height: 64 })
      : null;
    if (thumb) origCard.append(thumb);
    north.append(origCard);
  }

  for (const p of compass.openPrereqs) {
    host.pushNav(`task:${p.id}`, []);
    north.append(renderCompassNeighborRow(host, p, 'up'));
  }

  if (compass.donePrereqs.length === 1) {
    host.pushNav(`task:${compass.donePrereqs[0]!.id}`, []);
    north.append(renderCompassNeighborRow(host, compass.donePrereqs[0]!, 'up'));
  } else if (compass.donePrereqs.length > 1) {
    const doneOpen = flowUiState.compassDoneOpen.has(t.id);
    const dBtn = mkTaskEl(
      doc,
      'button',
      'imp-tasks-flow-done-toggle',
      `${compass.donePrereqs.length} completed prereqs ${doneOpen ? '\u25be' : '\u25b8'}`,
    );
    dBtn.setAttribute('aria-expanded', doneOpen ? 'true' : 'false');
    dBtn.addEventListener('click', () => {
      if (doneOpen) flowUiState.compassDoneOpen.delete(t.id);
      else flowUiState.compassDoneOpen.add(t.id);
      host.requestRender(true);
    });
    north.append(dBtn);
    if (doneOpen) {
      for (const p of compass.donePrereqs) {
        host.pushNav(`task:${p.id}`, []);
        north.append(renderCompassNeighborRow(host, p, 'up'));
      }
    }
  }
  wrap.append(north);

  const stemUp = mkTaskEl(
    doc,
    'div',
    'imp-tasks-compass-stem',
    compass.inCycle
      ? '| dependency cycle'
      : compass.openPrereqs.length === 0
        ? '| all prereqs done'
        : `| waiting on ${compass.openPrereqs.length} open prereq${compass.openPrereqs.length === 1 ? '' : 's'}`,
  );
  wrap.append(stemUp);

  const center = mkTaskEl(doc, 'article', 'imp-tasks-compass-center is-focused');
  center.dataset['part'] = 'compass-center';
  center.dataset['taskId'] = t.id;
  center.dataset['navKey'] = `task:${t.id}`;
  center.tabIndex = 0;
  host.pushNav(`task:${t.id}`, []);

  const cTop = mkTaskEl(doc, 'div', 'imp-tasks-compass-center-top');
  const cBadges = mkTaskEl(doc, 'div', 'imp-tasks-chip-row');
  const stateLabel = isSubmittedAwaitingPromote(t) ? 'Submitted \u00b7 Awaiting promote' : statusLabel(t.status);
  cBadges.append(
    createBadgeEl(doc, stateLabel, isSubmittedAwaitingPromote(t) ? 'info' : statusTone(t.status), 'soft'),
    createBadgeEl(doc, `P${t.priority}`, priorityTone(t.priority), 'outline'),
  );
  const areas = extractTaskAreas(t);
  if (areas[0]) cBadges.append(createBadgeEl(doc, areas[0], 'neutral', 'outline'));
  cTop.append(cBadges, mkTaskEl(doc, 'code', 'imp-tasks-id', t.id));
  center.append(cTop);

  const cTitle = mkTaskEl(doc, 'h3', 'imp-tasks-focus-title imp-tasks-compass-title');
  setTaskInlineMarkdown(cTitle, t.title, host.mdOpts);
  center.append(cTitle);

  if (t.summary) {
    const sumEl = mkTaskEl(doc, 'div', 'imp-tasks-card-sub');
    setTaskInlineMarkdown(sumEl, t.summary, host.mdOpts);
    center.append(sumEl);
  }

  if (compass.rootHold) {
    const hold = mkTaskEl(doc, 'div', 'imp-tasks-compass-hold');
    hold.dataset['part'] = 'compass-root-hold';
    hold.dataset['kind'] = compass.rootHold.kind;
    hold.append(
      mkTaskEl(doc, 'div', 'imp-tasks-compass-hold-label', compass.rootHold.label),
      mkTaskEl(doc, 'div', 'imp-tasks-compass-hold-detail', compass.rootHold.detail),
    );
    if (compass.rootHold.taskId && compass.rootHold.taskId !== t.id) {
      const jumpBtn = mkTaskEl(doc, 'button', 'imp-tasks-overlap-task-btn', `Focus ${compass.rootHold.taskId}`);
      jumpBtn.addEventListener('click', () => host.focusInExplore(compass.rootHold!.taskId!));
      hold.append(jumpBtn);
    }
    center.append(hold);
  }

  const metaParts: string[] = [];
  if (t.review) {
    const q = t.review.required_approvals > 1 ? ` (${t.review.approvals}/${t.review.required_approvals})` : '';
    metaParts.push(`Review r${t.review.round}${q}`);
  }
  const changeRef = t.change?.submitted_change ?? t.change?.pending_change ?? t.change?.promoted_rev ?? null;
  if (changeRef) metaParts.push(changeRef);
  if (t.active_form) metaParts.push(t.active_form);
  if (metaParts.length > 0) {
    const metaEl = mkTaskEl(doc, 'div', 'imp-tasks-ws-sub');
    setTaskInlineMarkdown(metaEl, metaParts.join(' \u00b7 '), { allowLinks: false });
    center.append(metaEl);
  }

  const actions = mkTaskEl(doc, 'div', 'imp-tasks-compass-actions');
  actions.dataset['part'] = 'compass-actions';
  const diffAvailable = !doc.querySelector?.('.imp-wb-views')
    || Boolean(doc.querySelector('[data-wb-view="diff"]:not([data-wb-disabled="true"])'));
  if (changeRef && diffAvailable) {
    actions.append(createBtnEl(doc, 'Open diff', {
      variant: 'secondary',
      action: 'open-diff',
      onClick: () => host.navigateRoute({ view: 'diff', change: changeRef, task: t.id }),
    }));
  }
  if (host.nudgeEnabled && !isTerminalStatus(t.status)) {
    const cooling = host.isNudgeCoolingDown(t.id);
    actions.append(createBtnEl(doc, cooling ? 'Pinged lead' : 'Ping lead', {
      variant: 'ghost',
      action: 'nudge',
      disabled: cooling,
      onClick: () => host.nudgeTask(t.id, t.storeId),
    }));
  }
  const threadId = resolveTaskDiscussionThreadId(t);
  if (threadId) {
    const primaryOriginThread = primaryOrigin && primaryOrigin.exists && !primaryOrigin.deleted
      ? (primaryOrigin.thread_id ?? primaryOrigin.id)
      : null;
    const serverOt = host.proj.originThreadsById.get(threadId);
    const threadChannel = primaryOrigin && primaryOrigin.exists && !primaryOrigin.deleted && threadId === primaryOriginThread
      ? (primaryOrigin.channel ?? 'main')
      : serverOt
        ? (serverOt.channel ?? 'main')
        : (t.channel ?? 'main');
    actions.append(createBtnEl(doc, 'Thread', {
      variant: 'ghost',
      action: 'open-thread',
      onClick: () => host.navigateRoute({ view: 'chat', channel: threadChannel, thread: threadId }),
    }));
  }
  actions.append(createBtnEl(doc, 'Open detail', {
    variant: 'outline',
    action: 'open-detail',
    onClick: () => host.openTaskDrawer(t.id, `task:${t.id}`),
  }));
  center.append(actions);
  wrap.append(center);

  const stemDown = mkTaskEl(
    doc,
    'div',
    'imp-tasks-compass-stem',
    compass.totalUnblocksCount > 0
      ? `| unlocks ${compass.totalUnblocksCount} open (${compass.directUnblocks.length} direct \u00b7 ${compass.transitiveUnblocks.length} transitive)`
      : '| 0 downstream dependents',
  );
  wrap.append(stemDown);

  if (compass.totalUnblocksCount > 0 || compass.childTasks.length > 0) {
    const south = mkTaskEl(doc, 'section', 'imp-tasks-compass-section');
    south.dataset['part'] = 'compass-south';
    for (const d of compass.directUnblocks) {
      host.pushNav(`task:${d.id}`, []);
      south.append(renderCompassNeighborRow(host, d, 'down'));
    }
    for (const tr of compass.transitiveUnblocks) {
      host.pushNav(`task:${tr.id}`, []);
      south.append(renderCompassNeighborRow(host, tr, 'down'));
    }
    if (compass.childTasks.length > 0) {
      const doneCh = compass.childTasks.filter((c) => c.status === 'done').length;
      south.append(mkTaskEl(doc, 'div', 'imp-tasks-section-label', `Subtasks (${doneCh}/${compass.childTasks.length} done)`));
      for (const ch of compass.childTasks) {
        host.pushNav(`task:${ch.id}`, []);
        south.append(renderCompassNeighborRow(host, ch, 'child'));
      }
    }
    wrap.append(south);
  }

  const hasNeighbors = compass.overlaps.length > 0
    || compass.relatesTo.length > 0
    || Boolean(compass.supersededBy)
    || compass.supersedes.length > 0;
  if (hasNeighbors) {
    const nbrSec = mkTaskEl(doc, 'section', 'imp-tasks-compass-section');
    nbrSec.dataset['part'] = 'compass-neighbors';
    nbrSec.append(mkTaskEl(doc, 'div', 'imp-tasks-section-label', 'Neighbors \u00b7 Same Files & Lineage'));

    if (compass.supersededBy) {
      const supRow = mkTaskEl(doc, 'div', 'imp-tasks-overlap-row');
      supRow.append(createBadgeEl(doc, 'superseded by', 'neutral', 'outline'));
      const b = mkTaskEl(doc, 'button', 'imp-tasks-overlap-task-btn', compass.supersededBy.id);
      b.title = compass.supersededBy.title;
      b.addEventListener('click', () => host.focusInExplore(compass.supersededBy!.id));
      supRow.append(b);
      nbrSec.append(supRow);
    }
    for (const old of compass.supersedes) {
      const supRow = mkTaskEl(doc, 'div', 'imp-tasks-overlap-row');
      supRow.append(createBadgeEl(doc, 'supersedes', 'ok', 'outline'));
      const b = mkTaskEl(doc, 'button', 'imp-tasks-overlap-task-btn', old.id);
      b.title = old.title;
      b.addEventListener('click', () => host.focusInExplore(old.id));
      supRow.append(b);
      nbrSec.append(supRow);
    }
    for (const ov of compass.overlaps) {
      const ovRow = mkTaskEl(doc, 'div', 'imp-tasks-overlap-row');
      ovRow.append(createBadgeEl(doc, 'overlap', 'warn', 'soft'));
      ovRow.append(mkTaskEl(doc, 'code', 'imp-tasks-overlap-path', ov.path));
      const idsWrap = mkTaskEl(doc, 'div', 'imp-tasks-overlap-tasks');
      for (const tid of ov.taskIds) {
        const b = mkTaskEl(doc, 'button', 'imp-tasks-overlap-task-btn', tid);
        b.dataset['taskId'] = tid;
        b.title = host.proj.byId.get(tid)?.title ?? tid;
        b.addEventListener('click', () => host.focusInExplore(tid));
        idsWrap.append(b);
      }
      ovRow.append(idsWrap);
      nbrSec.append(ovRow);
    }
    for (const rel of compass.relatesTo) {
      nbrSec.append(renderCompassNeighborRow(host, rel, 'lineage'));
    }
    wrap.append(nbrSec);
  }

  rootKids.push(wrap);
  return 'content';
}

let horizonSeq = 0;

/** Renders the lazy Explore view (Map territories, vertical Flow rail + domino sim, and Task Compass). */
export function renderExploreView(host: ExploreRenderHost): 'content' | 'empty' | 'empty_filtered' {
  ensureExploreComponents();
  const { doc, contentEl, proj, route, signal } = host;
  const activeLens = resolveExploreLens(route.lens);
  const activeHorizon = proj.horizon;
  const hasActiveFilter = proj.hasTaskFilter && hasNarrowingTaskFilter(route);
  const rootKids: HTMLElement[] = [];

  // 1. Single-row Lens (`Map | Flow | Asks`) + Horizon bar (persistent DOM so open <imp-popover> survives SSE).
  const bar = host.reuseShell('e:bar', 'div', (el) => {
    el.className = 'imp-tasks-explore-bar';
    el.dataset['part'] = 'explore-bar';
  });
  const lensTabs = host.reuseShell('e:lens-tabs', 'imp-tabs' as keyof HTMLElementTagNameMap, (el) => {
    const tabs = el as unknown as ImpTabs;
    tabs.className = 'imp-tasks-explore-lenses';
    tabs.dataset['part'] = 'explore-lenses';
    tabs.variant = 'pill';
    tabs.tabs = EXPLORE_LENS_TABS;
    tabs.addEventListener('imp-change', (ev) => {
      const detail = (ev as CustomEvent<TabsChangeDetail>).detail;
      if (detail?.value) {
        lensTabsCallbacks.get(el)?.setLens(resolveExploreLens(detail.value));
      }
    }, { signal });
  }) as unknown as ImpTabs;
  lensTabsCallbacks.set(lensTabs, { setLens: host.setLens });
  if (lensTabs.value !== activeLens) lensTabs.value = activeLens;

  const horizonWrap = host.reuseShell('e:horizon-wrap', 'div', (el) => {
    el.className = 'imp-tasks-explore-horizon-wrap';
    const id = `imp-tasks-horizon-btn-${++horizonSeq}`;
    const btn = mkTaskEl(doc, 'button', 'imp-tasks-horizon-btn');
    btn.id = id;
    btn.dataset['part'] = 'explore-horizon';
    btn.setAttribute('aria-label', 'Time horizon');
    const lbl = mkTaskEl(doc, 'span', 'imp-tasks-horizon-label', HORIZON_LABEL[activeHorizon]);
    const chev = mkTaskEl(doc, 'span', 'imp-tasks-horizon-caret');
    chev.setAttribute('aria-hidden', 'true');
    chev.append(renderIconSvg(doc, 'chevron-down', 12));
    btn.append(lbl, chev);

    const pop = doc.createElement('imp-popover') as ImpPopover;
    pop.className = 'imp-tasks-horizon-popover';
    pop.dataset['part'] = 'explore-horizon-popover';
    pop.setAttribute('aria-label', 'Select time horizon');
    pop.trigger = 'click';
    pop.placement = 'bottom-end';
    pop.anchor = btn;
    const list = mkTaskEl(doc, 'div', 'imp-tasks-horizon-list');
    list.setAttribute('role', 'radiogroup');
    list.setAttribute('aria-label', 'Explore horizon');
    for (const ch of EXPLORE_HORIZON_CHOICES) {
      const opt = mkTaskEl(doc, 'button', 'imp-tasks-horizon-opt');
      opt.setAttribute('role', 'radio');
      opt.dataset['horizon'] = ch.id;
      opt.append(
        mkTaskEl(doc, 'span', 'imp-tasks-horizon-opt-label', ch.label),
        mkTaskEl(doc, 'span', 'imp-tasks-horizon-opt-detail', ch.detail),
      );
      opt.addEventListener('click', (ev) => {
        ev.stopPropagation();
        pop.hide();
        horizonPopoverCallbacks.get(el)?.setHorizon(ch.id);
        btn.focus({ preventScroll: true });
      }, { signal });
      list.append(opt);
    }
    pop.addEventListener('keydown', (ev) => {
      if (ev.key === 'Tab') {
        pop.hide();
      }
    }, { signal });
    pop.append(list);
    el.append(btn, pop);
  });
  horizonPopoverCallbacks.set(horizonWrap, { setHorizon: host.setHorizon });
  const hLbl = horizonWrap.querySelector<HTMLElement>('.imp-tasks-horizon-label');
  const wantHLbl = HORIZON_LABEL[activeHorizon];
  if (hLbl && hLbl.textContent !== wantHLbl) hLbl.textContent = wantHLbl;
  for (const opt of horizonWrap.querySelectorAll<HTMLButtonElement>('.imp-tasks-horizon-opt')) {
    const sel = opt.dataset['horizon'] === activeHorizon;
    const want = sel ? 'true' : 'false';
    if (opt.getAttribute('aria-checked') !== want) opt.setAttribute('aria-checked', want);
    if (opt.classList.contains('is-active') !== sel) opt.classList.toggle('is-active', sel);
  }

  const barRight = host.reuseShell('e:bar-right', 'div', (el) => {
    el.className = 'imp-tasks-explore-bar-right';
  });
  const barRightKids: HTMLElement[] = [horizonWrap];
  if (hasActiveFilter) barRightKids.push(host.makeClearBtn());
  reconcileTaskElements(barRight, barRightKids);
  reconcileTaskElements(bar, [lensTabs, barRight]);
  rootKids.push(bar);

  // 2. Task Compass view when `focus=<task_id>` resolves to a task; missing-focus banner if absent.
  if (proj.missingFocus && !host.waitingMode) {
    const miss = mkTaskEl(doc, 'div', 'imp-tasks-banner is-info');
    miss.append(
      mkTaskEl(doc, 'span', '', `Focused item "${proj.missingFocus}" was not found.`),
      createBtnEl(doc, 'Clear focus', { variant: 'ghost', onClick: () => host.clearFocus() }),
    );
    rootKids.push(miss);
  } else if (proj.focusedTaskId) {
    const compass = projectTaskCompass(proj.focusedTaskId, [...proj.byId.values()], {
      wsByTaskId: proj.wsByTaskId,
      attentions: proj.attentions,
      promoteState: host.promoteState,
    });
    if (compass) {
      const state = renderTaskCompass(host, compass, activeLens, rootKids);
      reconcileTaskElements(contentEl, rootKids);
      return state;
    }
  } else if (proj.focusedWorkstreamId) {
    const fws = proj.workstreams.find((w) => w.id === proj.focusedWorkstreamId);
    if (fws) {
      const crumbs = mkTaskEl(doc, 'nav', 'imp-tasks-breadcrumbs');
      crumbs.setAttribute('aria-label', 'Explore focus');
      const allBtn = mkTaskEl(doc, 'button', 'imp-tasks-crumb-btn', lensDisplayLabel(activeLens));
      allBtn.addEventListener('click', () => host.clearFocus());
      const cur = mkTaskEl(doc, 'span', 'imp-tasks-crumb-btn is-current');
      setTaskInlineMarkdown(cur, cleanWorkstreamTitle(fws.title) ?? fws.id, { allowLinks: false });
      crumbs.append(allBtn, doc.createTextNode(' / '), cur);
      rootKids.push(crumbs);
    }
  }

  // 3. Flow & Asks lens branches.
  if (activeLens === 'flow') {
    const flowState = renderFlowLens(host, rootKids, hasActiveFilter);
    if (flowState === 'content') appendExploreLoadMore(host, rootKids);
    reconcileTaskElements(contentEl, rootKids);
    return flowState;
  }
  if (activeLens === 'asks') {
    const asksState = renderAsksLens(host, rootKids, hasActiveFilter);
    if (asksState === 'content') appendExploreLoadMore(host, rootKids);
    reconcileTaskElements(contentEl, rootKids);
    return asksState;
  }

  // 4. Map lens empty states (5-state contract: genuine empty vs filtered-empty vs completed-only).
  if (proj.workstreams.length === 0) {
    if (hasActiveFilter) {
      rootKids.push(host.makeStateCard(
        'No matching territories',
        'No territories or tasks match the active filter query.',
        host.makeClearBtn(),
      ));
      reconcileTaskElements(contentEl, rootKids);
      return 'empty_filtered';
    }
    if (!proj.includeCompleted && proj.completedCount > 0) {
      rootKids.push(host.makeStateCard(
        'No active work',
        `All ${proj.completedCount} workstream${proj.completedCount === 1 ? '' : 's'} are complete.`,
        createBtnEl(doc, `Show all (${proj.completedCount})`, {
          variant: 'secondary',
          onClick: () => host.setHorizon('all'),
        }),
      ));
    } else {
      rootKids.push(host.makeStateCard(
        'No workstreams yet',
        'Create a task to explore product territories and dependency chains.',
        createBtnEl(doc, '+ New Task', { variant: 'primary', onClick: () => host.openCreateDialog() }),
      ));
    }
    reconcileTaskElements(contentEl, rootKids);
    return 'empty';
  }

  // 5. Compact pulse line + exact N/N open-leaf coverage receipt.
  const pulseRow = host.reuseShell('e:pulse', 'div', (el) => {
    el.className = 'imp-tasks-explore-pulse';
    el.dataset['part'] = 'explore-pulse';
    el.append(
      mkTaskEl(doc, 'span', 'imp-tasks-explore-pulse-text'),
      mkTaskEl(doc, 'span', 'imp-tasks-explore-coverage'),
    );
  });
  const pulseTextEl = pulseRow.children[0] as HTMLElement;
  const covEl = pulseRow.children[1] as HTMLElement;
  const wantPulse = formatPulseSummary(proj.pulse, activeHorizon, hasActiveFilter);
  if (pulseTextEl.textContent !== wantPulse) pulseTextEl.textContent = wantPulse;
  const wantCov = `${proj.pulse.coveredOpen}/${proj.pulse.openTotal}`;
  if (covEl.textContent !== wantCov) covEl.textContent = wantCov;
  covEl.dataset['part'] = 'explore-coverage';
  covEl.title = `Open-leaf coverage: ${proj.pulse.coveredOpen} of ${proj.pulse.openTotal}`;
  rootKids.push(pulseRow);

  if (host.stageCounts && !hasActiveFilter) {
    const leafStrip = host.reuseShell('e:leaf-counts', 'div', (el) => {
      el.className = 'imp-tasks-leaf-counts';
      el.dataset['part'] = 'explore-leaf-counts';
      el.title = 'Canonical leaf-task counts (containers excluded)';
    });
    const wantLeaf = formatLeafCountsSummary(host.stageCounts, host.holdCounts);
    renderLeafCountsSummary(leafStrip, wantLeaf);
    rootKids.push(leafStrip);
  }

  // 6. Single deduplicated <imp-callout> promote gate banner with `Flow ->` + `Pipeline` CTAs.
  if (host.promoteState && shouldShowPromoteGateBanner(host.promoteState, proj.pulse.promoting)) {
    const info = describePromoteGateBanner(host.promoteState, proj.pulse.promoting);
    const callout = host.reuseShell('e:gate', 'imp-callout' as keyof HTMLElementTagNameMap, (el) => {
      el.className = 'imp-tasks-explore-gate';
      el.dataset['part'] = 'promote-gate-banner';
      const bodyEl = mkTaskEl(doc, 'span', 'imp-tasks-explore-gate-detail');
      bodyEl.dataset['gateBody'] = '1';
      const actionsEl = mkTaskEl(doc, 'div');
      actionsEl.dataset['slot'] = 'actions';
      const flowBtn = createBtnEl(doc, 'Flow \u2192', {
        variant: 'secondary',
        action: 'open-flow',
        onClick: () => gateCallbacks.get(el)?.openFlow(),
      });
      const pipeBtn = createBtnEl(doc, 'Pipeline', {
        variant: 'ghost',
        action: 'open-pipeline',
        onClick: () => gateCallbacks.get(el)?.openPipeline(),
      });
      actionsEl.append(flowBtn, pipeBtn);
      el.append(bodyEl, actionsEl);
    }) as unknown as ImpCallout;
    gateCallbacks.set(callout, {
      openPipeline: host.openPipeline,
      openFlow: () => host.setLens('flow'),
    });
    callout.tone = info.tone;
    callout.title = info.title;
    const bodyEl = callout.querySelector<HTMLElement>('[data-gate-body="1"]');
    if (bodyEl && bodyEl.textContent !== info.detail) bodyEl.textContent = info.detail;
    rootKids.push(callout);
  }

  // 7. Auto-expand matching territories under narrowing filters (bounded for DOM budget on 500+ tasks).
  const autoExpandedIds = new Set<string>();
  if (hasActiveFilter) {
    let budget = MAX_AUTO_EXPAND_NODES;
    for (const ws of proj.workstreams) {
      if (autoExpandedIds.size >= MAX_AUTO_EXPAND_TERRITORIES || budget <= 0) break;
      if (ws.task_ids.length <= budget) {
        autoExpandedIds.add(ws.id);
        budget -= Math.max(1, ws.task_ids.length);
      }
    }
  }

  const territoryById = new Map(proj.territories.map((t) => [t.id, t]));
  const openMembers = new Map<string, readonly TaskRow[]>();
  let openNodeCount = 0;
  for (const ws of proj.workstreams) {
    const wantOpen = proj.focusedWorkstreamId === ws.id
      || host.expandedWorkstreams.has(ws.id)
      || autoExpandedIds.has(ws.id);
    if (wantOpen) {
      const all = ws.task_ids.map((id) => proj.byId.get(id)).filter((t): t is TaskRow => t !== undefined);
      const withoutRoot = ws.kind === 'container' ? all.filter((t) => t.id !== ws.id) : all;
      const list = (withoutRoot.length > 0 ? withoutRoot : all).slice().sort((a, b) => {
        const da = a.status === 'done' ? 1 : 0;
        const db = b.status === 'done' ? 1 : 0;
        if (da !== db) return da - db;
        return a.priority - b.priority || a.id.localeCompare(b.id);
      });
      openMembers.set(ws.id, list);
      openNodeCount += list.length;
    }
  }

  const wsSid = 'e:ws';
  const virtWs = proj.workstreams.length > TASKS_VIRTUAL_THRESHOLD
    || (proj.workstreams.length > 1 && proj.workstreams.length + openNodeCount > TASKS_VIRTUAL_THRESHOLD);
  const virtListAll = proj.workstreams.length + openNodeCount > TASKS_VIRTUAL_THRESHOLD;

  for (const ws of proj.workstreams) {
    const wsPath: ExploreNavVirtPath = virtWs ? [[wsSid, ws.id]] : [];
    host.pushNav(`ws:${ws.id}`, wsPath);
    const list = openMembers.get(ws.id);
    if (!list) continue;
    const virtItems = virtListAll && list.length > TASKS_VIRTUAL_THRESHOLD;
    const lSid = `e:ml:${ws.id}`;
    for (const t of list) {
      host.pushNav(`task:${t.id}`, virtItems ? [...wsPath, [lSid, t.id]] : wsPath);
    }
  }

  // Non-nested territory head: real <button class="imp-tasks-ws-toggle"> sibling to .imp-tasks-ws-cues.
  const renderWsHead = (
    ws: WorkstreamView,
    terr: ExploreTerritory | undefined,
    isOpen: boolean,
    overlapOpen: boolean,
    toggleWs: () => void,
    toggleOverlap: () => void,
  ): HTMLElement => {
    const cbTask = ws.critical_blocker ? proj.byId.get(ws.critical_blocker.task_id) : undefined;
    const cbBlocker = cbTask?.status === 'blocked' ? host.resolveCardBlocker(cbTask) : null;
    const headCacheId = `wsh:${ws.id}`;
    const headKey: readonly unknown[] = [
      ws,
      terr?.openCount ?? 0,
      terr?.runningCount ?? 0,
      terr?.promotingCount ?? 0,
      terr?.mergingCount ?? 0,
      terr?.reviewCount ?? 0,
      terr?.queuedCount ?? 0,
      terr?.blockedCount ?? 0,
      terr?.landedInWindowCount ?? 0,
      terr?.matchedOpenCount ?? 0,
      terr?.overlapTaskCount ?? 0,
      activeHorizon,
      hasActiveFilter,
      isOpen,
      overlapOpen,
      cbBlocker?.summary ?? '',
    ];
    const cachedHead = host.getCachedHead(headCacheId, headKey);
    if (cachedHead) {
      host.headerHandlers.set(cachedHead, toggleWs);
      return cachedHead;
    }

    const head = mkTaskEl(doc, 'div', 'imp-tasks-ws-head imp-section-sticky-head');
    head.dataset['impStickyHead'] = '1';
    head.dataset['impStickyCollapsed'] = isOpen ? 'false' : 'true';
    head.dataset['expanded'] = isOpen ? 'true' : 'false';
    host.headerHandlers.set(head, toggleWs);
    head.addEventListener('click', (ev) => {
      if (host.isInteractiveDescendant(ev.target as Element | null, head)) return;
      host.headerHandlers.get(head)?.();
    });

    const toggleBtn = mkTaskEl(doc, 'button', 'imp-tasks-ws-toggle');
    toggleBtn.setAttribute('aria-expanded', isOpen ? 'true' : 'false');
    toggleBtn.dataset['navKey'] = `ws:${ws.id}`;
    toggleBtn.addEventListener('click', (ev) => {
      ev.stopPropagation();
      host.headerHandlers.get(head)?.();
    });

    const titleWrap = mkTaskEl(doc, 'span', 'imp-tasks-ws-title-wrap');
    const chev = mkTaskEl(doc, 'span', 'imp-tasks-chevron');
    chev.setAttribute('aria-hidden', 'true');
    chev.textContent = isOpen ? '\u25be' : '\u25b8';
    const titleSpan = mkTaskEl(doc, 'span', 'imp-tasks-focus-title');
    // `allowLinks: false` prevents nested `<a>` inside `<button>` while preserving inline markdown.
    setTaskInlineMarkdown(titleSpan, cleanWorkstreamTitle(ws.title) ?? ws.id, { allowLinks: false });
    titleWrap.append(chev, titleSpan);

    const subText = terr ? formatTerritorySub(terr) : `${ws.done_count}/${ws.total_count} done`;
    const subEl = mkTaskEl(doc, 'span', 'imp-tasks-ws-sub', subText);
    subEl.title = subText;
    toggleBtn.append(titleWrap);

    const progWrap = mkTaskEl(doc, 'div', 'imp-tasks-rollup-row');
    const barEl = mkTaskEl(doc, 'div', 'imp-tasks-seg-bar');
    const breakdown = formatSegBreakdown(ws);
    barEl.setAttribute('role', 'progressbar');
    barEl.setAttribute('aria-valuemin', '0');
    barEl.setAttribute('aria-valuemax', String(ws.total_count));
    barEl.setAttribute('aria-valuenow', String(ws.done_count));
    barEl.setAttribute('aria-label', breakdown);
    barEl.title = breakdown;
    if (ws.total_count > 0) {
      for (const st of SEG_STATUS_ORDER) {
        const cnt = ws.leaf_counts[st] ?? 0;
        if (cnt <= 0) continue;
        const seg = mkTaskEl(doc, 'span', 'imp-tasks-seg');
        seg.dataset['status'] = st;
        seg.style.setProperty('inline-size', `${Math.round((cnt / ws.total_count) * 1000) / 10}%`);
        barEl.append(seg);
      }
    }

    const stats = mkTaskEl(doc, 'span', 'imp-tasks-rollup-stats');
    if (ws.done_count > 0 || ws.completed) {
      const wsBlocked = ws.leaf_counts['blocked'] ?? 0;
      const doneLbl = `${ws.done_count}/${ws.total_count} done`;
      stats.textContent = doneLbl;
      if (wsBlocked > 0) stats.title = `${doneLbl} \u00b7 ${formatTasksBlocked(wsBlocked)}`;
    } else {
      const openN = terr ? terr.openCount : ws.total_count;
      stats.textContent = `${openN} open`;
    }
    progWrap.append(barEl, stats);

    const cues = mkTaskEl(doc, 'div', 'imp-tasks-ws-cues');
    if (hasActiveFilter && terr && terr.matchedOpenCount > 0) {
      cues.append(createBadgeEl(doc, `${terr.matchedOpenCount} match`, 'info', 'soft'));
    }
    if (activeHorizon !== 'now' && terr && terr.landedInWindowCount > 0) {
      cues.append(createBadgeEl(doc, `+${terr.landedInWindowCount} landed`, 'ok', 'soft'));
    }
    if (terr && terr.overlapTaskCount > 0) {
      const ovBtn = mkTaskEl(doc, 'button', 'imp-tasks-overlap-btn', `${terr.overlapTaskCount} overlap`);
      ovBtn.dataset['part'] = 'overlap-cue';
      ovBtn.setAttribute('aria-expanded', overlapOpen ? 'true' : 'false');
      ovBtn.title = `File scope overlap: ${terr.overlaps.map((o) => o.path).slice(0, 3).join(', ')}`;
      ovBtn.addEventListener('click', (ev) => {
        ev.stopPropagation();
        toggleOverlap();
      });
      cues.append(ovBtn);
    }
    if (ws.critical_blocker) {
      const cb = ws.critical_blocker;
      const tone = cb.attention_reason ? ATTENTION_BUCKET_META[cb.attention_reason].tone : 'danger';
      const cbBtn = mkTaskEl(doc, 'button', 'imp-tasks-blocker-btn');
      cbBtn.append(mkTaskEl(doc, 'span', 'imp-tasks-blocker-label', `${formatCriticalBlockerLabel(cb)} \u2197`));
      cbBtn.dataset['part'] = 'critical-blocker';
      cbBtn.dataset['tone'] = tone;
      cbBtn.dataset['blockerTaskId'] = cb.task_id;
      cbBtn.title = cbBlocker ? `${cb.task_id}: ${cbBlocker.summary}` : `${cb.task_id}: ${cb.title}`;
      cbBtn.setAttribute('aria-label', `Open blocker ${cb.task_id}`);
      cbBtn.addEventListener('click', (ev) => {
        ev.stopPropagation();
        host.openTaskDrawer(cb.task_id, `ws:${ws.id}`);
      });
      cues.append(cbBtn);
    }

    head.append(toggleBtn, subEl);
    if (cues.childNodes.length > 0) head.append(cues);
    head.append(progWrap);
    host.setCachedHead(headCacheId, headKey, head);
    return head;
  };

  const renderOverlapPanel = (terr: ExploreTerritory): HTMLElement => {
    const panel = mkTaskEl(doc, 'div', 'imp-tasks-overlap-panel');
    panel.dataset['part'] = 'overlap-panel';
    panel.append(mkTaskEl(doc, 'div', 'imp-tasks-section-label', 'Shared file scopes (no dependency edge)'));
    for (const ov of terr.overlaps) {
      const row = mkTaskEl(doc, 'div', 'imp-tasks-overlap-row');
      row.append(mkTaskEl(doc, 'code', 'imp-tasks-overlap-path', ov.path));
      const idsWrap = mkTaskEl(doc, 'div', 'imp-tasks-overlap-tasks');
      for (const tid of ov.taskIds) {
        const tBtn = mkTaskEl(doc, 'button', 'imp-tasks-overlap-task-btn', tid);
        tBtn.dataset['taskId'] = tid;
        tBtn.title = proj.byId.get(tid)?.title ?? tid;
        tBtn.addEventListener('click', (ev) => {
          ev.stopPropagation();
          host.focusInExplore(tid);
        });
        idsWrap.append(tBtn);
      }
      row.append(idsWrap);
      panel.append(row);
    }
    return panel;
  };

  const renderMapMemberRow = (t: TaskRow): HTMLElement => {
    const att = proj.attentions.get(t.id) ?? null;
    const { glyph, tone } = dagStatusGlyph(t.status, att);
    const matched = !proj.hasTaskFilter || proj.matchedTaskIds.has(t.id);
    const row = mkTaskEl(doc, 'div', 'imp-tasks-map-row');
    row.dataset['taskId'] = t.id;
    row.dataset['tone'] = tone;
    if (proj.hasTaskFilter && !matched) row.classList.add('is-dimmed');
    if (proj.focusedTaskId === t.id) row.classList.add('is-focused');

    const btn = mkTaskEl(doc, 'button', 'imp-tasks-map-row-main');
    btn.dataset['taskId'] = t.id;
    btn.dataset['navKey'] = `task:${t.id}`;
    const blk = t.status === 'blocked' ? host.resolveCardBlocker(t) : null;
    btn.title = blk
      ? `${t.id} \u00b7 ${statusLabel(t.status)} \u2014 ${t.title} (${blk.summary})`
      : `${t.id} \u00b7 ${statusLabel(t.status)} \u2014 ${t.title}`;
    btn.append(mkTaskEl(doc, 'span', 'imp-tasks-flow-row-id', t.status === 'done' ? `${t.id} ${glyph}` : `${glyph} ${t.id}`));
    const titleEl = mkTaskEl(doc, 'span', 'imp-tasks-flow-row-title');
    setTaskInlineMarkdown(titleEl, t.title, { allowLinks: false });
    btn.append(titleEl);
    btn.addEventListener('click', (ev) => {
      ev.stopPropagation();
      host.openTaskDrawer(t.id, `task:${t.id}`);
    });

    const trailing = mkTaskEl(doc, 'div', 'imp-tasks-map-row-cues');
    const sup = normalizeTaskRefId(t.superseded_by);
    const unres = unresolvedPrereqsOf(t, proj.byId);
    if (sup) {
      trailing.append(createBadgeEl(doc, `superseded by ${sup}`, 'neutral', 'outline'));
    } else if (unres.length > 0) {
      const firstP = unres[0]!;
      trailing.append(createBadgeEl(
        doc,
        unres.length === 1 ? `after ${firstP.id}` : `${unres.length} deps`,
        'warn',
        'outline',
      ));
    } else if (isSubmittedAwaitingPromote(t)) {
      trailing.append(createBadgeEl(doc, 'promoting', 'info', 'soft'));
    }

    const compassBtn = mkTaskEl(doc, 'button', 'imp-tasks-compass-jump-btn', 'Compass');
    compassBtn.dataset['action'] = 'focus-compass';
    compassBtn.setAttribute('aria-label', `Open Task Compass for ${t.id}`);
    compassBtn.title = `Open Task Compass for ${t.id}`;
    compassBtn.addEventListener('click', (ev) => {
      ev.stopPropagation();
      host.focusInExplore(t.id);
    });
    trailing.append(compassBtn);

    row.append(btn, trailing);
    return row;
  };

  const renderWorkstream = (ws: WorkstreamView): HTMLElement => {
    const isFocused = proj.focusedWorkstreamId === ws.id;
    const members = openMembers.get(ws.id);
    const isOpen = members !== undefined;
    const terr = territoryById.get(ws.id);
    const overlapOpen = Boolean(terr && terr.overlaps.length > 0 && host.openOverlapIds.has(ws.id));
    const sec = host.reuseShell(`e:ws:${ws.id}`, 'section', (el) => {
      el.dataset['workstreamId'] = ws.id;
      el.dataset['impStickySection'] = '1';
    });
    const wantCls = isFocused ? 'imp-tasks-workstream is-focused' : 'imp-tasks-workstream';
    if (sec.className !== wantCls) sec.className = wantCls;
    if (sec.dataset['workstreamKind'] !== ws.kind) sec.dataset['workstreamKind'] = ws.kind;
    if (terr && sec.dataset['surface'] !== terr.surfaceKey) sec.dataset['surface'] = terr.surfaceKey;

    const toggleWs = (): void => {
      if (isOpen) {
        const h = sec.querySelector<HTMLElement>(':scope > .imp-tasks-ws-head');
        if (h) host.stickyBoard.anchorCollapse(h);
        host.expandedWorkstreams.delete(ws.id);
        if (isFocused) {
          host.clearFocus();
          return;
        }
      } else {
        host.expandedWorkstreams.add(ws.id);
      }
      host.requestRender(true);
    };

    const toggleOverlap = (): void => {
      if (host.openOverlapIds.has(ws.id)) host.openOverlapIds.delete(ws.id);
      else host.openOverlapIds.add(ws.id);
      host.requestRender(true);
    };

    const secKids: HTMLElement[] = [renderWsHead(ws, terr, isOpen, overlapOpen, toggleWs, toggleOverlap)];
    if (overlapOpen && terr) {
      secKids.push(renderOverlapPanel(terr));
    }
    if (members) {
      const body = mkTaskEl(doc, 'div', 'imp-tasks-ws-body', undefined, 'territory-members');
      const bodyKids: HTMLElement[] = [];
      const rootTask = ws.kind === 'container' ? proj.byId.get(ws.id) : undefined;
      if (rootTask?.summary) {
        const sumEl = mkTaskEl(doc, 'div', 'imp-tasks-card-sub');
        setTaskInlineMarkdown(sumEl, rootTask.summary, host.mdOpts);
        bodyKids.push(sumEl);
      }

      const listEl = mkTaskEl(doc, 'div', 'imp-tasks-map-list');
      const listKids: HTMLElement[] = [];
      const virtItems = virtListAll && members.length > TASKS_VIRTUAL_THRESHOLD;
      host.appendMaybeVirtual(listKids, virtItems, {
        id: `e:ml:${ws.id}`,
        items: members,
        keyFor: (t) => t.id,
        render: renderMapMemberRow,
        estimateSize: EST_MAP_TASK_ROW_PX,
        ...(virtWs ? { parentSectionId: wsSid, parentItemKey: ws.id } : {}),
      });
      listEl.append(...listKids);
      bodyKids.push(listEl);

      const hasDeps = members.some((t) => t.depends_on.length > 0 || (t.unblocks?.length ?? 0) > 0);
      const hasOriginThread = ws.kind === 'thread' && ws.origin_thread;
      const originMap = new Map<string, TaskOriginEntry>();
      for (const m of members) {
        for (const o of m.origins) if (!originMap.has(o.id)) originMap.set(o.id, o);
      }
      if (rootTask || ws.active_agents.length > 0 || hasOriginThread || hasDeps || originMap.size > 0) {
        const foot = mkTaskEl(doc, 'div', 'imp-tasks-map-footer');
        if (rootTask) {
          foot.append(createBtnEl(doc, 'Inspect container', {
            variant: 'ghost',
            onClick: () => host.openTaskDrawer(rootTask.id, `ws:${ws.id}`),
          }));
        }
        if (hasDeps) {
          foot.append(createBtnEl(doc, 'View in Flow \u2192', {
            variant: 'ghost',
            onClick: () => host.setLens('flow'),
          }));
        }
        if (hasOriginThread && ws.origin_thread) {
          const ch = ws.origin_thread.channel ?? 'main';
          foot.append(createRouteLink(
            doc,
            `#${ch}`,
            { view: 'chat', channel: ch, thread: ws.origin_thread.id },
            (p) => host.navigateRoute(p),
          ));
        }
        for (const ag of ws.active_agents.slice(0, 4)) {
          foot.append(createTaskPrincipalBadge(doc, ag, host.mdOpts, 'info', 'outline'));
        }
        if (ws.active_agents.length > 4) {
          foot.append(createBadgeEl(doc, `+${ws.active_agents.length - 4}`, 'neutral', 'outline'));
        }
        for (const o of [...originMap.values()].slice(0, 2)) {
          if (o.exists && !o.deleted && (o.thread_id || o.channel !== undefined)) {
            const ch = o.channel ?? 'main';
            foot.append(createRouteLink(
              doc,
              `from #${ch}`,
              { view: 'chat', channel: ch, thread: o.thread_id ?? o.id },
              (p) => host.navigateRoute(p),
            ));
          }
        }
        if (foot.childNodes.length > 0) bodyKids.push(foot);
      }
      body.append(...bodyKids);
      secKids.push(body);
    }
    reconcileTaskElements(sec, secKids);
    return sec;
  };

  host.appendMaybeVirtual(rootKids, virtWs, {
    id: wsSid,
    items: proj.workstreams,
    keyFor: (ws) => ws.id,
    render: renderWorkstream,
    estimateSize: EST_WORKSTREAM_ROW_PX,
    gap: 'sm',
  });

  // 8. Honest `has_more` load-more pagination past 500 tasks.
  appendExploreLoadMore(host, rootKids);

  // 9. Compact segmented-bar legend.
  const legend = host.reuseShell('e:legend', 'div', (el) => {
    el.className = 'imp-tasks-explore-legend';
    el.dataset['part'] = 'explore-legend';
    const items: ReadonlyArray<readonly [string, string]> = [
      ['in_progress', 'running'],
      ['approved', 'promoting/merging'],
      ['in_review', 'in review'],
      ['todo', 'queued'],
      ['blocked', 'blocked'],
      ['done', 'done'],
    ];
    for (const [st, lbl] of items) {
      const item = mkTaskEl(doc, 'span', 'imp-tasks-legend-item');
      const dot = mkTaskEl(doc, 'span', 'imp-tasks-legend-dot');
      dot.dataset['status'] = st;
      dot.setAttribute('aria-hidden', 'true');
      item.append(dot, doc.createTextNode(lbl));
      el.append(item);
    }
    el.append(mkTaskEl(doc, 'span', 'imp-tasks-legend-hint', 'select a row to expand'));
  });
  rootKids.push(legend);

  // 10. Collapsed `Completed` footer on `Now`.
  if (activeHorizon === 'now' && proj.completedCount > 0) {
    const compBtn = mkTaskEl(
      doc,
      'button',
      'imp-tasks-explore-completed-foot',
      `\u25b8 Completed \u00b7 ${proj.completedCount}`,
    );
    compBtn.dataset['part'] = 'explore-completed-footer';
    compBtn.addEventListener('click', () => host.setHorizon('all'));
    rootKids.push(compBtn);
  }

  reconcileTaskElements(contentEl, rootKids);
  return 'content';
}
