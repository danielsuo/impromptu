import type { BadgeTone, ImpBadge } from '@imp/components/badge.js';
import type { ImpPopover } from '@imp/components/popover.js';
import type { ImpClient } from '@imp/core/host/client.js';
import { type ReadonlySignal, computed, effect, signal } from '@imp/core/reactive.js';
import type { EdgeRecord, JsonValue, NodeRecord } from '@imp/core/state.js';
import type { WidgetContext } from '@imp/core/widgets.js';
import { type AnyUiState, DIRECT_EDGE_SCAN_LIMIT, type SwarmSharedBus, hasFullEdges, isSideQuestionNode, navigateSwarm, queryNodes } from './bus.js';
import {
  type AgentLinkOptions,
  EDGE_DERIVED_FROM,
  type GraphMessage,
  type ProfileResolveContext,
  RAW_INTERNAL_ID_RE,
  bindButtonRole,
  normalizePrincipal,
  resolveWorkAssignee,
  setMentionText,
} from './graph.js';
import {
  type ActiveWaitNodeKind,
  type RolledWait,
  type ThreadWaitTarget,
  type WaitPillActionOptions,
  type WaitTargetView,
  bindFeedWaiting,
  bindThreadWaiting,
  parseWaitingOn,
  readNodeWaiting,
  resolveThreadWaitTarget,
} from './waiting.js';
import {
  DAG_EDGE_KINDS,
  NO_BLOCKER_REASON,
  type ProvenanceDetailApi,
  type TaskBlockerInfo,
  type TaskDepRef,
  cleanStr,
  clipText,
  countProvBuckets,
  formatBlockedPreviewNote,
  formatWorkMeta,
  getProvenanceDetailApi,
  indexUnresolvedDeps,
  isRec,
  makeBadge,
  makeIcon,
  mergeSeededWorkRef,
  mkEl,
  reconcileDomChildren,
  resolveProvWorkBlocker,
  safeHumanTitle,
  safeSnippet,
  setAttr,
  setCodeMentionTitle,
  setData,
  setHidden,
  setText,
  stripInlineMd,
  stripNodeRef,
} from './task_blocker.js';
import type { WorkReadSnapshot } from './provenance_detail.js';
import { registerProvenanceParsers } from './channel_mute.js';

let provDetailLoadP: Promise<ProvenanceDetailApi> | null = null;
function ensureProvenanceDetailApi(): Promise<ProvenanceDetailApi> {
  const ready = getProvenanceDetailApi();
  if (ready) return Promise.resolve(ready);
  return provDetailLoadP ?? (provDetailLoadP = import('./provenance_detail.js').then(
    (m) => getProvenanceDetailApi() ?? {
      createWorkDetailView: m.createWorkDetailView,
      loadWorkReadSnapshot: m.loadWorkReadSnapshot,
    },
    (err) => { provDetailLoadP = null; throw err; },
  ));
}

export type DerivedWorkKind = 'task' | 'goal';

export type ProvenanceBucket =
  | 'needs_decision'
  | 'blocked'
  | 'working'
  | 'in_review'
  | 'queued'
  | 'done';

export type ProvenanceTone = BadgeTone;

/** Compact summary of a task or goal linked to a message via `derived_from`. */
export interface DerivedWorkRef {
  readonly id: string;
  readonly kind: DerivedWorkKind;
  readonly title: string;
  readonly status: string;
  readonly activeForm?: string;
  readonly summary?: string;
  readonly assignee?: string;
  readonly threadId?: string;
  readonly channel?: string;
  readonly goalId?: string;
  readonly originTaskId?: string;
  readonly originMessageId?: string;
  readonly originThreadId?: string;
  readonly waitingOn?: readonly WaitTargetView[];
  readonly blocker?: TaskBlockerInfo;
  readonly updatedAt: number;
}

/** Compact back-link summary of an originating message referenced by a task or goal. */
export interface OriginMessageRef {
  readonly messageId: string;
  readonly threadId?: string;
  readonly author?: string;
  readonly channel?: string;
  readonly snippet?: string;
  readonly label?: string;
  readonly taskId?: string;
  readonly sideQuestion?: boolean;
  readonly primary: boolean;
  readonly deleted: boolean;
}

export interface DerivedStatusMeta {
  readonly bucket: ProvenanceBucket;
  readonly label: string;
  readonly tone: ProvenanceTone;
  readonly pulse: boolean;
  readonly active: boolean;
}

export interface ProvenanceRollup {
  readonly bucket: ProvenanceBucket;
  readonly tone: ProvenanceTone;
  readonly pulse: boolean;
  readonly active: boolean;
  readonly label: string;
  readonly detail: string;
  readonly ariaLabel: string;
  readonly tooltip: string;
  readonly primary: DerivedWorkRef;
  readonly items: readonly DerivedWorkRef[];
  readonly allItems: readonly DerivedWorkRef[];
  readonly counts: Readonly<Record<ProvenanceBucket, number>>;
}

export interface ProvenanceProjection {
  readonly byMessage: ReadonlyMap<string, readonly DerivedWorkRef[]>;
  readonly byThread: ReadonlyMap<string, readonly DerivedWorkRef[]>;
  readonly workById: ReadonlyMap<string, DerivedWorkRef>;
}

export interface ProvenanceNavTarget {
  readonly threadId: string;
  readonly channel?: string;
  readonly focusId?: string;
}

export interface ProjectDerivedWorkInput {
  readonly workNodes: readonly NodeRecord[];
  readonly edges: readonly EdgeRecord[];
  readonly messagesById?: ReadonlyMap<string, GraphMessage>;
  readonly repliesByRoot?: ReadonlyMap<string, readonly GraphMessage[]>;
  readonly seededByMessage?: ReadonlyMap<string, readonly DerivedWorkRef[]>;
  readonly scannedMessageIds?: ReadonlySet<string>;
}

export interface ResolveThreadOriginsInput {
  readonly rootId: string;
  readonly rootNode?: NodeRecord;
  readonly workNodes: readonly NodeRecord[];
  readonly edges: readonly EdgeRecord[];
  readonly messagesById: ReadonlyMap<string, GraphMessage>;
  readonly seededOrigins?: readonly OriginMessageRef[];
  readonly lookupNode?: (id: string) => NodeRecord | null | undefined;
  readonly messagesExhaustive?: boolean;
  readonly selfId?: string;
}

export interface ProvenanceControllerOptions {
  readonly host: HTMLElement;
  readonly signal: AbortSignal;
  readonly onNavigate: (target: ProvenanceNavTarget) => void;
  readonly onOpenTask?: ((taskId: string) => void) | undefined;
  readonly canOpenTask?: (() => boolean) | undefined;
  readonly onOpenDiff?: ((change: string, taskId: string) => void) | undefined;
  readonly onOpenProfile?: ((raw: string, kind?: 'human' | 'agent' | 'system') => void) | undefined;
  readonly onOpenAgent?: ((handle: string) => void) | undefined;
  readonly onOpenHuman?: ((handle: string) => void) | undefined;
  readonly getProfileContext?: (() => ProfileResolveContext | undefined) | undefined;
  readonly getCurrentThreadId?: () => string;
  readonly getWorkById?: () => ReadonlyMap<string, DerivedWorkRef>;
  readonly getWorkNode?: ((workId: string) => NodeRecord | null | undefined) | undefined;
  readonly getWorkEdges?: ((workId: string) => readonly EdgeRecord[]) | undefined;
  readonly loadWorkSnapshot?: ((workId: string, signal: AbortSignal) => Promise<WorkReadSnapshot | null> | null) | undefined;
  readonly getOriginsForWork?: (workId: string) => readonly OriginMessageRef[];
  readonly now?: (() => number) | undefined;
}

export interface ProvenanceController {
  applyRow(article: HTMLElement, messageId: string): boolean;
  sync(container: ParentNode, next: ReadonlyMap<string, readonly DerivedWorkRef[]>): boolean;
  resync(container: ParentNode): boolean;
  activateRollup(rollup: ProvenanceRollup, anchor: HTMLElement): void;
  openOrigins(origins: readonly OriginMessageRef[], anchor: HTMLElement, heading?: string): void;
  readonly linkOpts?: AgentLinkOptions;
  openOrigin(origin: OriginMessageRef): void;
  close(): boolean;
}

export interface ThreadProvenanceBar {
  readonly el: HTMLElement;
  update(items: readonly DerivedWorkRef[], origins: readonly OriginMessageRef[], sideQuestions?: readonly OriginMessageRef[]): boolean;
  clear(): boolean;
}

const freeze = Object.freeze;
const BUCKET_ORDER: readonly ProvenanceBucket[] = freeze([
  'needs_decision',
  'blocked',
  'working',
  'in_review',
  'queued',
  'done',
]);

const BUCKET_PHRASE: Readonly<Record<ProvenanceBucket, string>> = freeze({
  needs_decision: 'needs decision',
  blocked: 'blocked',
  working: 'working',
  in_review: 'in review',
  queued: 'queued',
  done: 'done',
});

const BUCKET_TONE: Readonly<Record<ProvenanceBucket, ProvenanceTone>> = freeze({
  needs_decision: 'warn',
  blocked: 'danger',
  working: 'accent',
  in_review: 'info',
  queued: 'neutral',
  done: 'ok',
});

const MAX_DETAIL_CHARS = 56;
const MAX_INLINE_ORIGIN_CHARS = 48;
const EDGE_STEP_OF = 'step_of';
const TAG_SUPERSEDED = 'superseded';
const EMPTY_WORK: readonly DerivedWorkRef[] = freeze([]);
const EMPTY_ORIGINS: readonly OriginMessageRef[] = freeze([]);
const EMPTY_MAP: ReadonlyMap<string, readonly DerivedWorkRef[]> = new Map();

const EMPTY_PROVENANCE: ProvenanceProjection = freeze({
  byMessage: EMPTY_MAP,
  byThread: EMPTY_MAP,
  workById: new Map<string, DerivedWorkRef>(),
});

const pillRollups = new WeakMap<HTMLElement, ProvenanceRollup>();
const pillHandlers = new WeakMap<HTMLElement, (rollup: ProvenanceRollup, anchor: HTMLElement) => void>();

const escapeAttr = (raw: string): string => raw.replace(/["\\]/g, '\\$&');

const tagVal = (tags: readonly string[], p: string): string =>
  tags.find((t) => t.startsWith(p))?.slice(p.length).trim() ?? '';

const STATUS_META = (
  bucket: ProvenanceBucket,
  label: string,
  tone: ProvenanceTone = BUCKET_TONE[bucket],
  active = bucket !== 'done',
): DerivedStatusMeta => ({ bucket, label, tone, pulse: bucket === 'working', active });

const M_DEC = STATUS_META('needs_decision', 'Needs decision');
const M_WORK = STATUS_META('working', 'Working');
const M_CAN = STATUS_META('done', 'Cancelled', 'neutral');
const M_DONE = STATUS_META('done', 'Done');
const STATUS_MAP: Readonly<Record<string, DerivedStatusMeta>> = {
  waiting_on_human: M_DEC, needs_decision: M_DEC,
  blocked: STATUS_META('blocked', 'Blocked'),
  in_progress: M_WORK, active: M_WORK,
  in_review: STATUS_META('in_review', 'In review'),
  approved: STATUS_META('in_review', 'Approved'),
  archived: STATUS_META('done', 'Archived', 'neutral'),
  cancelled: M_CAN, canceled: M_CAN,
  done: M_DONE, shipped: M_DONE, completed: M_DONE, closed: M_DONE, resolved: M_DONE,
};
const QUEUED_META = STATUS_META('queued', 'Queued');

function formatDerivedStatus(status: string): DerivedStatusMeta {
  const k = status.trim().toLowerCase();
  return Object.hasOwn(STATUS_MAP, k) ? STATUS_MAP[k]! : QUEUED_META;
}

const statusRank = (status: string): number => BUCKET_ORDER.indexOf(formatDerivedStatus(status).bucket);

export const isDerivedWorkActive = (item: Pick<DerivedWorkRef, 'status'>): boolean =>
  formatDerivedStatus(item.status).active;

function filterGoals(items: readonly DerivedWorkRef[], dropWrapped: boolean): readonly DerivedWorkRef[] {
  if (items.length <= 1) return items;
  const tasks = new Set<string>();
  const goals = new Set<string>();
  for (const it of items) {
    if (it.kind === 'task') {
      tasks.add(it.id);
      if (dropWrapped && it.goalId) goals.add(it.goalId);
    }
  }
  if (!tasks.size) return items;
  const out = items.filter((it) => it.kind !== 'goal'
    || formatDerivedStatus(it.status).bucket === 'needs_decision'
    || !(goals.has(it.id) || (it.originTaskId && tasks.has(it.originTaskId))));
  return out.length ? out : items;
}

export const effectiveDerivedWork = (items: readonly DerivedWorkRef[]): readonly DerivedWorkRef[] =>
  filterGoals(items, true);

const displayableDerivedWork = (items: readonly DerivedWorkRef[]): readonly DerivedWorkRef[] =>
  filterGoals(items, false);

export const hasActiveDerivedWork = (items: readonly DerivedWorkRef[] | null | undefined): boolean =>
  Boolean(items?.length && effectiveDerivedWork(items).some(isDerivedWorkActive));

export const isMessageWorking = (
  messageId: string,
  activityByThread?: ReadonlyMap<string, unknown> | null,
  derivedByThread?: ReadonlyMap<string, readonly DerivedWorkRef[]> | null,
): boolean => Boolean(activityByThread?.has(messageId)) || hasActiveDerivedWork(derivedByThread?.get(messageId));

function buildWorkRef(
  id: string,
  kind: DerivedWorkKind,
  rawStatus: string,
  b: Record<string, unknown>,
  fallbackChannel: string,
  upd: unknown,
  rawWaiting?: unknown,
  tags?: readonly string[],
  deps?: readonly TaskDepRef[],
): DerivedWorkRef | null {
  const status = (rawStatus || (kind === 'task' ? 'todo' : 'active')).toLowerCase();
  if (status === TAG_SUPERSEDED) return null;
  const rawGoal = stripNodeRef(b['goal_id'] ?? b['goalId']);
  const goalId = rawGoal && !/^(?:new|none)$/i.test(rawGoal) ? rawGoal : '';
  const channel = cleanStr(b['channel']) || fallbackChannel;
  const activeForm = cleanStr(b['active_form'] ?? b['activeForm']);
  const bucket = formatDerivedStatus(status).bucket;
  const waitingOn = parseWaitingOn(rawWaiting);
  const { summary, blocker } = resolveProvWorkBlocker(status, bucket, b, waitingOn, tags, deps);
  const rawWho = resolveWorkAssignee(b, status);
  const who = rawWho ? normalizePrincipal(rawWho).id : '';
  const assignee = who && !RAW_INTERNAL_ID_RE.test(who) ? who : '';
  const threadId = stripNodeRef(b['thread_id'] ?? b['threadId']);
  const originTaskId = stripNodeRef(b['origin_task_id'] ?? b['originTaskId']);
  const originMessageId = stripNodeRef(b['origin_message_id'] ?? b['originMessageId']);
  const originThreadId = stripNodeRef(b['origin_thread_id'] ?? b['originThreadId']);
  return freeze({
    id,
    kind,
    title: safeHumanTitle(cleanStr(b['title']) || id, kind),
    status,
    ...(activeForm ? { activeForm } : {}),
    ...(summary ? { summary } : {}),
    ...(blocker ? { blocker } : {}),
    ...(assignee ? { assignee } : {}),
    ...(threadId ? { threadId } : {}),
    ...(channel ? { channel } : {}),
    ...(goalId ? { goalId } : {}),
    ...(originTaskId ? { originTaskId } : {}),
    ...(originMessageId ? { originMessageId } : {}),
    ...(originThreadId ? { originThreadId } : {}),
    ...(waitingOn.length ? { waitingOn } : {}),
    updatedAt: typeof upd === 'number' && Number.isFinite(upd) ? upd : 0,
  });
}

export function summarizeWorkNode(node: NodeRecord, deps?: readonly TaskDepRef[]): DerivedWorkRef | null {
  if (node.deleted || node.tags.includes(TAG_SUPERSEDED)) return null;
  const isTask = node.tags.includes('task');
  if (!isTask && !node.tags.includes('goal')) return null;
  const b: Record<string, JsonValue> = isRec(node.body) ? (node.body as Record<string, JsonValue>) : {};
  if (cleanStr(b['superseded_by'])) return null;
  return buildWorkRef(
    node.id,
    isTask ? 'task' : 'goal',
    tagVal(node.tags, 'status:') || cleanStr(b['status']),
    b,
    tagVal(node.tags, 'channel:'),
    node.updated_at,
    readNodeWaiting(node),
    node.tags,
    deps,
  );
}

function parseDerivedWorkItem(raw: unknown): DerivedWorkRef | null {
  if (!isRec(raw)) return null;
  const id = cleanStr(raw['id']);
  const kind = cleanStr(raw['kind']);
  if (!id || (kind !== 'task' && kind !== 'goal')) return null;
  return buildWorkRef(id, kind, cleanStr(raw['status']), raw, '', raw['updated_at'] ?? raw['updatedAt'], raw['waiting_on']);
}

function mkOrigin(
  messageId: string,
  primary: boolean,
  deleted: boolean,
  threadId?: string,
  author?: string,
  channel?: string,
  snippet?: string,
): OriginMessageRef {
  return freeze({
    messageId,
    ...(threadId ? { threadId } : {}),
    ...(author ? { author } : {}),
    ...(channel ? { channel } : {}),
    ...(snippet ? { snippet } : {}),
    primary,
    deleted,
  });
}

export function parseDerivedGoalsMap(raw: unknown): ReadonlyMap<string, readonly DerivedWorkRef[]> {
  if (!isRec(raw)) return EMPTY_MAP;
  const out = new Map<string, readonly DerivedWorkRef[]>();
  for (const [mid, list] of Object.entries(raw)) {
    const id = mid.trim();
    if (!id || !Array.isArray(list)) continue;
    const parsed: DerivedWorkRef[] = [];
    for (const item of list) {
      const ref = parseDerivedWorkItem(item);
      if (ref) parsed.push(ref);
    }
    if (parsed.length) out.set(id, freeze(parsed));
  }
  return out.size ? out : EMPTY_MAP;
}

export function parseOriginMessages(raw: unknown): readonly OriginMessageRef[] {
  if (!Array.isArray(raw) || !raw.length) return EMPTY_ORIGINS;
  const out: OriginMessageRef[] = [];
  for (const it of raw) {
    if (!isRec(it)) continue;
    const mid = stripNodeRef(it['message_id'] ?? it['messageId']);
    if (!mid) continue;
    out.push(mkOrigin(
      mid,
      it['primary'] === true,
      it['deleted'] === true,
      stripNodeRef(it['thread_id'] ?? it['threadId']),
      cleanStr(it['author']),
      cleanStr(it['channel']),
      safeSnippet(cleanStr(it['snippet'])),
    ));
  }
  return out.length ? freeze(out) : EMPTY_ORIGINS;
}

function collectDerivedEdges(
  state: AnyUiState,
  messageNodes: readonly NodeRecord[],
  focusWorkIds: readonly string[] = [],
  getFallbackEdges?: () => readonly EdgeRecord[],
  liveEdges?: readonly EdgeRecord[],
): readonly EdgeRecord[] {
  const out: EdgeRecord[] = [];
  const seen = new Set<string>();
  const push = (list: readonly EdgeRecord[]): void => {
    for (const e of list) {
      if (e.kind !== EDGE_DERIVED_FROM && e.kind !== EDGE_STEP_OF && e.kind !== 'depends_on') continue;
      const k = `${e.src}\0${e.kind}\0${e.dst}`;
      if (!seen.has(k)) { seen.add(k); out.push(e); }
    }
  };
  if (getFallbackEdges) push(getFallbackEdges());
  if (liveEdges) push(liveEdges);
  if (hasFullEdges(state)) {
    const rd = (id: string, d: 'out' | 'in') => push(liveEdges ? state.edges(id, d, EDGE_DERIVED_FROM).peek() : state.edges(id, d, EDGE_DERIVED_FROM).value);
    if (messageNodes.length <= DIRECT_EDGE_SCAN_LIMIT) for (const n of messageNodes) rd(n.id, 'in');
    for (const wid of focusWorkIds) if (wid) rd(wid, 'out');
  }
  return out;
}

function sortWork(items: DerivedWorkRef[]): readonly DerivedWorkRef[] {
  items.sort((a, b) => statusRank(a.status) - statusRank(b.status) || a.id.localeCompare(b.id));
  return freeze(items);
}

function putBucket(map: Map<string, Map<string, DerivedWorkRef>>, id: string, item: DerivedWorkRef): void {
  if (!id) return;
  let b = map.get(id);
  if (!b) map.set(id, (b = new Map()));
  b.set(item.id, item);
}

/** Projects `derived_from` work per message and thread; live nodes override seeded snapshots. */
export function projectDerivedWork(input: ProjectDerivedWorkInput): ProvenanceProjection {
  const workById = new Map<string, DerivedWorkRef>();
  const deadIds = new Set<string>();
  const stepGoalsByTask = new Map<string, string[]>();
  const liveOriginsByWork = new Map<string, Set<string>>();

  for (const e of input.edges) {
    if (e.kind === EDGE_STEP_OF) {
      const gid = stripNodeRef(e.dst);
      if (!gid) continue;
      const list = stepGoalsByTask.get(e.src) ?? [];
      if (!list.includes(gid)) list.push(gid);
      stepGoalsByTask.set(e.src, list);
    } else if (e.kind === EDGE_DERIVED_FROM) {
      const mid = stripNodeRef(e.dst);
      if (!mid) continue;
      let set = liveOriginsByWork.get(e.src);
      if (!set) { set = new Set(); liveOriginsByWork.set(e.src, set); }
      set.add(mid);
    }
  }

  const depsById = indexUnresolvedDeps(input.workNodes, input.edges);
  for (const node of input.workNodes) {
    const summary = summarizeWorkNode(node, depsById.get(node.id));
    if (!summary) {
      if (node.deleted || node.tags.includes('task') || node.tags.includes('goal')) deadIds.add(node.id);
      continue;
    }
    const stepGoal = !summary.goalId ? stepGoalsByTask.get(summary.id)?.[0] : undefined;
    workById.set(summary.id, stepGoal ? freeze({ ...summary, goalId: stepGoal }) : summary);
  }

  const msgBuckets = new Map<string, Map<string, DerivedWorkRef>>();
  const addToMsg = (mid: string, item: DerivedWorkRef): void => putBucket(msgBuckets, mid, item);

  if (input.seededByMessage) {
    for (const [mid, list] of input.seededByMessage) {
      for (const seeded of list) {
        if (deadIds.has(seeded.id)) continue;
        const live = workById.get(seeded.id);
        if (live) {
          const liveOrigins = liveOriginsByWork.get(seeded.id);
          if (live.updatedAt > seeded.updatedAt && !live.originMessageId && !liveOrigins?.has(mid)) continue;
          const edgesHydrated = Boolean(live.originMessageId && liveOrigins?.has(live.originMessageId));
          if (
            live.updatedAt > seeded.updatedAt
            && !liveOrigins?.has(mid)
            && live.originMessageId !== mid
            && (seeded.originMessageId === mid || (edgesHydrated && input.scannedMessageIds?.has(mid)))
          ) {
            continue;
          }
          const merged = mergeSeededWorkRef(live, seeded);
          if (merged !== live) workById.set(seeded.id, merged);
          addToMsg(mid, merged);
        } else {
          workById.set(seeded.id, seeded);
          addToMsg(mid, seeded);
        }
      }
    }
  }

  for (const [wid, mids] of liveOriginsByWork) {
    if (deadIds.has(wid)) continue;
    const item = workById.get(wid);
    if (!item) continue;
    for (const mid of mids) addToMsg(mid, item);
  }

  for (const item of workById.values()) {
    if (item.originMessageId && !deadIds.has(item.id)) {
      addToMsg(item.originMessageId, item);
    }
  }

  const byMessage = new Map<string, readonly DerivedWorkRef[]>();
  const threadBuckets = new Map<string, Map<string, DerivedWorkRef>>();
  const addToThread = (tid: string, item: DerivedWorkRef): void => putBucket(threadBuckets, tid, item);

  for (const [mid, bucket] of msgBuckets) {
    const sorted = sortWork(Array.from(bucket.values()));
    byMessage.set(mid, sorted);
    const rootId = input.messagesById?.get(mid)?.rootId || mid;
    for (const item of sorted) addToThread(rootId, item);
  }

  if (input.repliesByRoot) {
    for (const [rootId, replies] of input.repliesByRoot) {
      for (const rep of replies) {
        const list = byMessage.get(rep.id);
        if (!list) continue;
        for (const item of list) addToThread(rootId, item);
      }
    }
  }

  for (const item of workById.values()) {
    if (item.originThreadId && !deadIds.has(item.id)) {
      addToThread(item.originThreadId, item);
    }
  }

  const byThread = new Map<string, readonly DerivedWorkRef[]>();
  for (const [tid, bucket] of threadBuckets) {
    byThread.set(tid, sortWork(Array.from(bucket.values())));
  }

  return { byMessage, byThread, workById };
}

function findThreadSubjectWorkId(
  rootId: string,
  rootNode: NodeRecord | undefined,
  workNodes: readonly NodeRecord[],
): string {
  const isWorkNode = (n: NodeRecord): boolean =>
    !n.deleted && (n.tags.includes('task') || n.tags.includes('goal'));
  if (rootNode && isWorkNode(rootNode)) return rootNode.id;
  const byId = new Map<string, NodeRecord>();
  for (const n of workNodes) if (isWorkNode(n)) byId.set(n.id, n);
  if (rootNode && isRec(rootNode.body)) {
    for (const key of ['node_id', 'nodeId', 'task_id', 'taskId', 'goal_id', 'goalId', 'about'] as const) {
      const ref = stripNodeRef(rootNode.body[key]);
      if (ref && ref !== rootNode.id && byId.has(ref)) return ref;
    }
  }
  return byId.has(rootId) ? rootId : '';
}

export function resolveThreadOrigins(input: ResolveThreadOriginsInput): readonly OriginMessageRef[] {
  const subjectId = findThreadSubjectWorkId(input.rootId, input.rootNode, input.workNodes);
  const work = subjectId ? input.workNodes.find((n) => n.id === subjectId && !n.deleted) : undefined;
  const seeded = input.seededOrigins ?? EMPTY_ORIGINS;
  if (!work) return seeded;

  const b = isRec(work.body) ? work.body : {};
  const primaryId = stripNodeRef(b['origin_message_id']);
  const primaryThread = stripNodeRef(b['origin_thread_id']);
  const outEdges = input.edges
    .filter((e) => e.kind === EDGE_DERIVED_FROM && e.src === work.id)
    .sort((a, c) => a.created_at - c.created_at || a.dst.localeCompare(c.dst));
  const seededById = new Map<string, OriginMessageRef>();
  for (const s of seeded) seededById.set(s.messageId, s);

  const ids: string[] = [];
  const seen = new Set<string>();
  const pushId = (id: string): void => {
    if (id && !seen.has(id)) { seen.add(id); ids.push(id); }
  };
  pushId(primaryId);
  for (const e of outEdges) pushId(stripNodeRef(e.dst));
  if (primaryId && !outEdges.some((e) => stripNodeRef(e.dst) === primaryId)) {
    for (const s of seeded) {
      if (!s.primary || s.messageId === primaryId) pushId(s.messageId);
    }
  }
  if (ids.length === 0) return EMPTY_ORIGINS;

  const effPrimary = primaryId || ids[0]!;
  const out: OriginMessageRef[] = [];
  for (const mid of ids) {
    const primary = mid === effPrimary;
    const storedTid = mid === primaryId && primaryThread ? primaryThread : undefined;
    const seed = seededById.get(mid);
    const liveMsg = input.messagesById.get(mid);
    if (liveMsg) {
      out.push(mkOrigin(
        mid, primary, false,
        storedTid ?? liveMsg.rootId ?? mid,
        liveMsg.author,
        liveMsg.channel || tagVal(liveMsg.tags, 'channel:') || seed?.channel,
        safeSnippet(liveMsg.body),
      ));
      continue;
    }
    const rawNode = input.lookupNode?.(mid);
    if (rawNode) {
      if (rawNode.deleted) {
        out.push(mkOrigin(mid, primary, true, storedTid));
      } else {
        const nb = isRec(rawNode.body) ? rawNode.body : {};
        const rawAuthor = cleanStr(nb['author']) || rawNode.owner;
        out.push(mkOrigin(
          mid, primary, false,
          storedTid || stripNodeRef(nb['thread_id'] ?? nb['reply_to']) || mid,
          rawAuthor ? normalizePrincipal(rawAuthor, input.selfId).id : '',
          cleanStr(nb['channel']) || tagVal(Array.isArray(rawNode.tags) ? rawNode.tags : [], 'channel:'),
          safeSnippet(cleanStr(nb['title'] ?? nb['body'] ?? nb['text'] ?? nb['prompt'])),
        ));
      }
      continue;
    }
    if (seed) {
      out.push(freeze({ ...seed, ...(storedTid && !seed.threadId ? { threadId: storedTid } : {}), primary }));
      continue;
    }
    const deleted = Boolean(input.messagesExhaustive);
    out.push(mkOrigin(mid, primary, deleted, storedTid || (deleted ? undefined : mid)));
  }
  return freeze(out);
}

const countBuckets = (items: readonly DerivedWorkRef[]) =>
  countProvBuckets(items.map((it) => formatDerivedStatus(it.status).bucket), BUCKET_ORDER, BUCKET_PHRASE, 'done');

export function formatProvenanceRollup(rawItems: readonly DerivedWorkRef[] | null | undefined): ProvenanceRollup | null {
  if (!rawItems?.length) return null;
  const items = effectiveDerivedWork(rawItems);
  const allItems = displayableDerivedWork(rawItems);
  if (!items.length) return null;

  const { counts, top, label } = countBuckets(items);
  const primary = items[0]!;
  const base = { primary, items, allItems, counts: freeze(counts) };
  if (items.length === 1) {
    const meta = formatDerivedStatus(primary.status);
    const title = stripInlineMd(safeHumanTitle(primary.title, primary.kind));
    const rawStep = meta.bucket === 'working'
      ? primary.activeForm
      : (meta.bucket === 'blocked' && primary.blocker && primary.blocker.summary !== NO_BLOCKER_REASON ? primary.blocker.summary : '');
    const step = rawStep ? safeSnippet(rawStep, MAX_DETAIL_CHARS) : '';
    const full = `${meta.label}: ${title}${step ? ` \u2014 ${safeSnippet(rawStep, 160)}` : ''}`;
    return freeze({ ...meta, detail: step || clipText(title, MAX_DETAIL_CHARS), ariaLabel: full, tooltip: full, ...base });
  }

  const summary = `Linked work: ${label}`;
  return freeze({
    ...STATUS_META(top, label, BUCKET_TONE[top], items.some(isDerivedWorkActive)),
    detail: '',
    ariaLabel: `${summary}. Show ${allItems.length} items`,
    tooltip: summary,
    ...base,
  });
}

export function formatOriginLabel(origin: OriginMessageRef): { readonly label: string; readonly detail: string; readonly ariaLabel: string } {
  const label = origin.label ?? (origin.primary ? 'Origin message' : 'Follow-up message');
  if (origin.deleted) {
    const missing = `${label} unavailable`;
    return { label: missing, detail: '', ariaLabel: missing };
  }
  const snip = safeSnippet(origin.snippet, MAX_INLINE_ORIGIN_CHARS);
  const who = origin.author ? normalizePrincipal(origin.author).id : '';
  return {
    label,
    detail: snip ? `\u201c${snip}\u201d` : (who ? `from @${who}` : ''),
    ariaLabel: `Open ${label.toLowerCase()}${snip ? `: ${safeSnippet(origin.snippet)}` : (who ? ` from @${who}` : '')}`,
  };
}

function createPillButton(doc: Document): HTMLElement {
  const btn = mkEl(doc, 'span', 'imp-control swarm-prov-pill imp-hit-slop');
  btn.dataset['part'] = 'provenance-pill';
  btn.setAttribute('aria-haspopup', 'dialog');
  btn.setAttribute('aria-expanded', 'false');
  const dot = mkEl(doc, 'span', 'swarm-prov-dot');
  dot.setAttribute('aria-hidden', 'true');
  const label = mkEl(doc, 'span', 'swarm-prov-label');
  const detail = mkEl(doc, 'span', 'swarm-prov-detail');
  detail.hidden = true;
  btn.append(dot, label, detail);
  bindButtonRole(btn, () => {
    const rollup = pillRollups.get(btn);
    if (rollup) pillHandlers.get(btn)?.(rollup, btn);
  }, true);
  return btn;
}

function patchPillButton(
  btn: HTMLElement,
  rollup: ProvenanceRollup,
  onActivate: (rollup: ProvenanceRollup, anchor: HTMLElement) => void,
  linkOpts?: AgentLinkOptions,
): boolean {
  pillRollups.set(btn, rollup);
  pillHandlers.set(btn, onActivate);
  const labelEl = btn.querySelector<HTMLElement>('.swarm-prov-label') ?? (btn.children[1] as HTMLElement | undefined);
  const detailEl = btn.querySelector<HTMLElement>('.swarm-prov-detail') ?? (btn.children[2] as HTMLElement | undefined);
  let c = false;
  c = setData(btn, 'bucket', rollup.bucket) || c;
  c = setData(btn, 'tone', rollup.tone) || c;
  c = setData(btn, 'pulse', rollup.pulse ? 'true' : '') || c;
  c = setData(btn, 'count', String(rollup.items.length)) || c;
  c = setData(btn, 'workId', rollup.items.length === 1 ? rollup.primary.id : '') || c;
  c = setAttr(btn, 'aria-label', rollup.ariaLabel) || c;
  c = setAttr(btn, 'title', rollup.tooltip) || c;
  if (labelEl) c = setText(labelEl, rollup.label) || c;
  if (detailEl) {
    c = setMentionText(detailEl, rollup.detail ? `\u00b7 ${rollup.detail}` : '', linkOpts) || c;
    c = setHidden(detailEl, !rollup.detail) || c;
  }
  return c;
}

export function applyEntryProvenance(
  article: HTMLElement,
  items: readonly DerivedWorkRef[] | null | undefined,
  onActivate: (rollup: ProvenanceRollup, anchor: HTMLElement) => void,
  linkOpts?: AgentLinkOptions,
): boolean {
  const rollup = article.dataset['status'] === 'failed' ? null : formatProvenanceRollup(items);
  const existing = article.querySelector<HTMLElement>(':scope > .swarm-entry-provenance');
  if (!rollup) {
    if (!existing) return setData(article, 'hasProvenance', '');
    const oldBtn = existing.firstElementChild as HTMLElement | null;
    if (oldBtn) pillRollups.delete(oldBtn);
    existing.remove();
    setData(article, 'hasProvenance', '');
    return true;
  }
  let slot = existing;
  let created = false;
  if (!slot) {
    slot = mkEl(article.ownerDocument, 'div', 'swarm-entry-provenance');
    slot.dataset['part'] = 'message-provenance';
    slot.appendChild(createPillButton(article.ownerDocument));
    const wait = article.querySelector<HTMLElement>(':scope > .swarm-entry-waiting');
    if (wait && article.insertBefore) article.insertBefore(slot, wait);
    else article.appendChild(slot);
    created = true;
  }
  const btn = (slot.querySelector<HTMLElement>('.swarm-prov-pill') ?? slot.firstElementChild) as HTMLElement;
  const patched = patchPillButton(btn, rollup, onActivate, linkOpts);
  const flagged = setData(article, 'hasProvenance', 'true');
  return created || patched || flagged;
}

function syncMountedProvenance(
  container: ParentNode,
  prev: ReadonlyMap<string, readonly DerivedWorkRef[]>,
  next: ReadonlyMap<string, readonly DerivedWorkRef[]>,
  onActivate: (rollup: ProvenanceRollup, anchor: HTMLElement) => void,
  linkOpts?: AgentLinkOptions,
): boolean {
  if (prev.size === 0 && next.size === 0) return false;
  let changed = false;
  const seen = new Set<string>();
  const visit = (id: string, items: readonly DerivedWorkRef[] | null): void => {
    if (seen.has(id)) return;
    seen.add(id);
    const article = container.querySelector<HTMLElement>(`article.swarm-entry[data-message-id="${escapeAttr(id)}"]`);
    if (article && applyEntryProvenance(article, items, onActivate, linkOpts)) changed = true;
  };
  for (const [id, items] of next) visit(id, items);
  for (const id of prev.keys()) if (!next.has(id)) visit(id, null);
  return changed;
}

interface WorkRowSlot {
  readonly row: HTMLElement;
  readonly badge: ImpBadge;
  readonly meta: HTMLElement;
  readonly title: HTMLElement;
  readonly sub: HTMLElement;
  item: DerivedWorkRef;
}

type WorkDetailInstance = ReturnType<ProvenanceDetailApi['createWorkDetailView']>;
interface ProvPopoverUi {
  pop: ImpPopover;
  bar: HTMLElement;
  box: HTMLElement;
  head: HTMLElement;
  sum: HTMLElement;
  note: HTMLElement;
  body: HTMLDivElement;
  closeBtn: HTMLButtonElement;
  detail: WorkDetailInstance | null;
}

export function createProvenanceController(opts: ProvenanceControllerOptions): ProvenanceController {
  const doc = opts.host.ownerDocument;
  let latest: ReadonlyMap<string, readonly DerivedWorkRef[]> = EMPTY_MAP;
  let ui: ProvPopoverUi | null = null;
  let stepsSec: HTMLElement | null = null;
  let stepsHead: HTMLElement | null = null;
  let originsSec: HTMLElement | null = null;
  let originsHead: HTMLElement | null = null;
  let originKey = '';
  let originNodes: HTMLElement[] = [];
  let openAnchor: HTMLElement | null = null;
  let isWork = false;
  let lastItems: readonly DerivedWorkRef[] = EMPTY_WORK;
  let pendingDetailId = '';
  const slots = new Map<string, WorkRowSlot>();

  const clearAnchor = (): void => {
    if (openAnchor?.getAttribute('aria-haspopup')) openAnchor.setAttribute('aria-expanded', 'false');
    openAnchor = null;
    isWork = false;
    lastItems = EMPTY_WORK;
    pendingDetailId = '';
    ui?.detail?.reset();
  };

  const close = (): boolean => {
    const was = Boolean(ui?.pop.open);
    if (ui) ui.pop.open = false;
    clearAnchor();
    return was;
  };
  const linkOpts: AgentLinkOptions = { ...opts, onBeforeNavigate: close };

  const attachDetail = (cur: ProvPopoverUi, api: ProvenanceDetailApi): WorkDetailInstance => {
    if (cur.detail) return cur.detail;
    const detail = api.createWorkDetailView<DerivedWorkRef>({
      doc,
      linkOpts,
      formatStatus: formatDerivedStatus,
      statusRank,
      summarizeNode: (n) => summarizeWorkNode(n),
      getBody: () => cur.body,
      getListRow: (id) => slots.get(id)?.row,
      getCloseBtn: () => cur.closeBtn,
      onRender: () => { if (isWork) patchWork(lastItems); },
      onOpenThread: (it) => {
        if (!it.threadId) return;
        close();
        opts.onNavigate({ threadId: it.threadId, channel: it.channel ?? '' });
      },
      onOpenTask: opts.onOpenTask ? (id) => { close(); opts.onOpenTask!(id); } : undefined,
      canOpenTask: opts.canOpenTask,
      onOpenDiff: opts.onOpenDiff ? (c, id) => { close(); opts.onOpenDiff!(c, id); } : undefined,
      getWorkById: opts.getWorkById,
      getWorkNode: opts.getWorkNode,
      getWorkEdges: opts.getWorkEdges,
      loadWorkSnapshot: opts.loadWorkSnapshot,
      now: opts.now,
    });
    detail.bindEscape(cur.pop, opts.signal);
    if (cur.bar.insertBefore) cur.bar.insertBefore(detail.back, cur.box);
    else cur.bar.appendChild(detail.back);
    cur.pop.appendChild(detail.foot);
    cur.detail = detail;
    return detail;
  };

  const ensure = () => {
    if (ui) return ui;
    const pop = doc.createElement('imp-popover') as ImpPopover;
    pop.className = 'swarm-prov-popover';
    pop.trigger = 'manual';
    pop.placement = 'bottom-start';
    pop.setAttribute('role', 'dialog');
    const bar = mkEl(doc, 'div', 'swarm-prov-pop-bar');
    const box = mkEl(doc, 'div');
    const head = mkEl(doc, 'div', 'swarm-prov-pop-head');
    const sum = mkEl(doc, 'div', 'swarm-prov-pop-meta');
    box.append(head, sum);
    const x = mkEl(doc, 'button');
    x.type = 'button';
    x.dataset['action'] = 'close-popover';
    x.setAttribute('aria-label', 'Close');
    x.appendChild(makeIcon(doc, 'x'));
    x.addEventListener('click', () => { close(); });
    const note = mkEl(doc, 'div', 'swarm-prov-pop-note');
    note.dataset['part'] = 'blocked-note';
    note.dataset['tone'] = 'danger';
    note.hidden = true;
    const body = mkEl(doc, 'div', 'swarm-prov-pop-body');
    bar.append(box, x);
    pop.append(bar, note, body);
    pop.addEventListener('imp-close', clearAnchor);
    opts.host.appendChild(pop);
    const cur: ProvPopoverUi = { pop, bar, box, head, sum, note, body, closeBtn: x, detail: null };
    ui = cur;
    const ready = getProvenanceDetailApi();
    if (ready) {
      attachDetail(cur, ready);
    } else if (!opts.signal.aborted) {
      void ensureProvenanceDetailApi().then((api) => {
        if (opts.signal.aborted || ui !== cur) return;
        const d = attachDetail(cur, api);
        const want = pendingDetailId;
        pendingDetailId = '';
        if (want && cur.pop.open && isWork) d.open(want, true);
      }, () => undefined);
    }
    return cur;
  };

  const openDetailRow = (id: string): void => {
    const cur = ensure();
    if (cur.detail) { cur.detail.open(id, true); return; }
    const ready = getProvenanceDetailApi();
    if (ready) { attachDetail(cur, ready).open(id, true); return; }
    pendingDetailId = id;
    if (!opts.signal.aborted) {
      void ensureProvenanceDetailApi().then((api) => {
        if (opts.signal.aborted || ui !== cur) return;
        const d = attachDetail(cur, api);
        const want = pendingDetailId;
        pendingDetailId = '';
        if (want && cur.pop.open && isWork) d.open(want, true);
      }, () => { if (pendingDetailId === id) pendingDetailId = ''; });
    }
  };

  const setHead = (title: string, sub = '', noteText = ''): void => {
    const { pop, head, sum, note } = ensure();
    setText(head, title);
    setText(sum, sub);
    setHidden(sum, !sub);
    setText(note, noteText);
    setHidden(note, !noteText);
    setAttr(pop, 'aria-label', sub ? `${title}: ${sub}` : title);
  };

  const show = (anchor: HTMLElement, work: boolean): void => {
    const { pop, body } = ensure();
    if (pop.open) pop.open = false;
    if (openAnchor && openAnchor !== anchor) clearAnchor();
    openAnchor = anchor;
    isWork = work;
    if (anchor.getAttribute('aria-haspopup')) anchor.setAttribute('aria-expanded', 'true');
    if (doc.activeElement !== anchor) anchor.focus?.({ preventScroll: true });
    pop.anchor = anchor;
    pop.open = true;
    body.scrollTop = 0;
  };

  const openOrigin = (o: OriginMessageRef): void => {
    if (o.deleted) return;
    close();
    if (o.taskId && opts.onOpenTask) { opts.onOpenTask(o.taskId); return; }
    opts.onNavigate({ threadId: o.threadId || o.messageId, channel: o.channel ?? '', ...(o.label ? {} : { focusId: o.messageId }) });
  };

  const makeOriginRow = (o: OriginMessageRef): HTMLElement => {
    const fmt = formatOriginLabel(o);
    if (o.deleted) {
      const n = mkEl(doc, 'div', 'swarm-prov-pop-sub');
      n.textContent = fmt.label;
      return n;
    }
    const title = mkEl(doc, 'span', 'swarm-prov-pop-title');
    setMentionText(title, fmt.label, linkOpts);
    const sub = fmt.detail ? mkEl(doc, 'span', 'swarm-prov-pop-sub') : null;
    if (sub) setMentionText(sub, fmt.detail, linkOpts);
    const row = mkEl(doc, 'div', 'swarm-prov-pop-item imp-control');
    row.dataset['action'] = 'open-origin';
    row.setAttribute('aria-label', fmt.ariaLabel);
    const top = mkEl(doc, 'span', 'swarm-prov-pop-row');
    top.append(makeIcon(doc, o.sideQuestion ? 'message-circle' : 'arrow-left'), title);
    row.appendChild(top);
    if (sub) row.appendChild(sub);
    bindButtonRole(row, () => openOrigin(o));
    return row;
  };

  const syncRow = (item: DerivedWorkRef, seen: Set<string>): HTMLElement => {
    const st = formatDerivedStatus(item.status);
    seen.add(item.id);
    let s = slots.get(item.id);
    if (!s) {
      const row = mkEl(doc, 'div', 'swarm-prov-pop-item imp-control');
      const top = mkEl(doc, 'span', 'swarm-prov-pop-row');
      const badge = makeBadge(doc, st.label, st.tone);
      const meta = mkEl(doc, 'span', 'swarm-prov-pop-meta');
      top.append(badge, meta, makeIcon(doc, 'chevron-right'));
      const title = mkEl(doc, 'span', 'swarm-prov-pop-title');
      const sub = mkEl(doc, 'span', 'swarm-prov-pop-sub');
      row.append(top, title, sub);
      const c: WorkRowSlot = { row, badge, meta, title, sub, item };
      bindButtonRole(row, () => { openDetailRow(c.item.id); });
      slots.set(item.id, (s = c));
    }
    s.item = item;
    setData(s.row, 'workId', item.id);
    setData(s.row, 'kind', item.kind);
    setAttr(s.badge, 'tone', st.tone);
    setText(s.badge, st.label);
    const blk = item.blocker;
    setData(s.row, 'blockerCategory', blk?.category ?? '');
    const mt = formatWorkMeta(item, blk);
    setMentionText(s.meta, mt, linkOpts);
    setHidden(s.meta, !mt);
    const raw = safeHumanTitle(item.title, item.kind);
    setCodeMentionTitle(s.title, raw, linkOpts);
    const sub = safeSnippet(blk ? blk.summary : (st.bucket === 'working' && item.activeForm ? item.activeForm : item.summary), 400);
    setMentionText(s.sub, sub, linkOpts);
    setHidden(s.sub, !sub);
    const full = [st.label, mt, stripInlineMd(raw), sub].filter(Boolean).join(' \u2014 ');
    setAttr(s.row, 'title', full);
    setAttr(s.row, 'aria-label', full);
    return s.row;
  };

  const patchWork = (items: readonly DerivedWorkRef[]): void => {
    lastItems = items;
    const { pop, body, detail } = ensure();
    const cur = opts.getCurrentThreadId?.() ?? '';
    const only = items.length === 1 ? items[0]! : null;
    const listTitle = only ? (only.kind === 'goal' ? 'Linked goal' : 'Linked task') : `Linked work (${items.length})`;
    const all = only?.kind === 'goal' ? opts.getWorkById?.() : undefined;
    const steps = only && all ? Array.from(all.values()).filter((w) => w.kind === 'task' && w.goalId === only.id) : [];
    const combined = steps.length ? [...items, ...steps] : items;
    const wasDetail = Boolean(detail?.isActive());
    if (wasDetail && detail) {
      const dv = detail.render(combined, listTitle, cur);
      if (dv) {
        setData(pop, 'view', 'detail');
        setHead(dv.title, dv.sub);
        reconcileDomChildren(body, dv.nodes);
        return;
      }
    }
    detail?.hideChrome();
    setData(pop, 'view', 'list');
    const seen = new Set<string>();
    const out = items.map((it) => syncRow(it, seen));
    if (steps.length) {
      stepsSec ??= mkEl(doc, 'section');
      setText((stepsHead ??= mkEl(doc, 'div', 'swarm-prov-pop-head')), `Steps (${steps.length})`);
      reconcileDomChildren(stepsSec, [stepsHead, ...sortWork(steps).map((w) => syncRow(w, seen))]);
      out.push(stepsSec);
    }
    setHead(listTitle, only ? '' : countBuckets(items).label, formatBlockedPreviewNote(combined));
    const origins = only ? (opts.getOriginsForWork?.(only.id) ?? EMPTY_ORIGINS) : EMPTY_ORIGINS;
    if (origins.length) {
      originsSec ??= mkEl(doc, 'section');
      setText(
        (originsHead ??= mkEl(doc, 'div', 'swarm-prov-pop-head')),
        origins.length === 1 ? 'Provenance' : `Origin messages (${origins.length})`,
      );
      const k = origins.map((o) => `${o.messageId}:${o.deleted}:${o.primary}:${o.snippet ?? ''}`).join('\0');
      if (k !== originKey) { originKey = k; originNodes = origins.map(makeOriginRow); }
      reconcileDomChildren(originsSec, [originsHead, ...originNodes]);
      out.push(originsSec);
    } else {
      originKey = '';
      originNodes = [];
    }
    for (const k of slots.keys()) if (!seen.has(k)) slots.delete(k);
    reconcileDomChildren(body, out);
    if (wasDetail && detail) body.scrollTop = detail.getListScroll();
  };

  const refresh = (): void => {
    if (!ui?.pop.open || !isWork || !openAnchor) return;
    const r = pillRollups.get(openAnchor);
    if (!r || openAnchor.hidden || openAnchor.isConnected === false) close();
    else patchWork(r.allItems);
  };

  const activateRollup = (rollup: ProvenanceRollup, anchor: HTMLElement): void => {
    const items = rollup.allItems;
    if (!items.length || (ui?.pop.open && openAnchor === anchor)) { close(); return; }
    ui?.detail?.reset();
    patchWork(items);
    show(anchor, true);
    lastItems = items;
  };

  const openOrigins = (origins: readonly OriginMessageRef[], anchor: HTMLElement, heading?: string): void => {
    if (!origins.length) return;
    if (ui?.pop.open && openAnchor === anchor) { close(); return; }
    const { pop, body, detail } = ensure();
    detail?.reset();
    setData(pop, 'view', 'origins');
    slots.clear();
    originKey = '';
    originNodes = [];
    setHead(heading ?? `Linked from (${origins.length})`);
    reconcileDomChildren(body, origins.map(makeOriginRow));
    show(anchor, false);
  };

  opts.signal.addEventListener('abort', () => {
    close();
    slots.clear();
    ui?.pop.remove();
    ui = null;
  }, { once: true });

  return {
    applyRow: (article, messageId) => applyEntryProvenance(article, latest.get(messageId) ?? null, activateRollup, linkOpts),
    sync(container, next) {
      const prev = latest;
      latest = next;
      const c = syncMountedProvenance(container, prev, next, activateRollup, linkOpts);
      refresh();
      return c;
    },
    resync(container) {
      const c = latest.size > 0 && syncMountedProvenance(container, latest, latest, activateRollup, linkOpts);
      refresh();
      return c;
    },
    activateRollup,
    openOrigins,
    openOrigin,
    close,
    linkOpts,
  };
}

export function createThreadProvenanceBar(
  doc: Document,
  ctrl: Pick<ProvenanceController, 'activateRollup' | 'openOrigin' | 'openOrigins' | 'linkOpts'>,
): ThreadProvenanceBar {
  const el = mkEl(doc, 'div', 'swarm-thread-provenance');
  el.dataset['part'] = 'thread-provenance';
  el.hidden = true;

  const workPill = createPillButton(doc);
  workPill.hidden = true;

  const originBtn = mkEl(doc, 'span', 'imp-control swarm-origin-link imp-hit-slop');
  originBtn.dataset['part'] = 'origin-link';
  originBtn.dataset['action'] = 'open-origin';
  originBtn.hidden = true;
  const originLabel = mkEl(doc, 'span', 'swarm-prov-label');
  const originDetail = mkEl(doc, 'span', 'swarm-prov-detail');
  originDetail.hidden = true;
  originBtn.append(makeIcon(doc, 'arrow-left'), originLabel, originDetail);

  const originDeleted = mkEl(doc, 'span', 'swarm-origin-missing');
  originDeleted.dataset['part'] = 'origin-missing';
  originDeleted.hidden = true;

  const moreBtn = mkEl(doc, 'button', 'swarm-origin-more');
  moreBtn.type = 'button';
  moreBtn.dataset['part'] = 'origin-more';
  moreBtn.setAttribute('aria-haspopup', 'dialog');
  moreBtn.hidden = true;

  const sideBtn = mkEl(doc, 'button', 'imp-control swarm-origin-link imp-hit-slop');
  sideBtn.type = 'button';
  sideBtn.dataset['part'] = 'side-questions';
  sideBtn.hidden = true;
  const sideLabel = mkEl(doc, 'span', 'swarm-prov-label');
  sideBtn.append(makeIcon(doc, 'message-circle'), sideLabel);

  let curPrimary: OriginMessageRef | null = null;
  let curOrigins: readonly OriginMessageRef[] = EMPTY_ORIGINS;
  let curSides: readonly OriginMessageRef[] = EMPTY_ORIGINS;

  bindButtonRole(originBtn, () => {
    if (curPrimary && !curPrimary.deleted) ctrl.openOrigin(curPrimary);
  });
  moreBtn.addEventListener('click', () => {
    if (curOrigins.length > 1) ctrl.openOrigins(curOrigins, moreBtn);
  });
  sideBtn.addEventListener('click', () => {
    if (curSides.length === 1) ctrl.openOrigin(curSides[0]!);
    else if (curSides.length > 1) ctrl.openOrigins(curSides, sideBtn, `Side questions (${curSides.length})`);
  });

  el.append(originBtn, originDeleted, moreBtn, workPill, sideBtn);

  const update = (items: readonly DerivedWorkRef[], origins: readonly OriginMessageRef[], sides: readonly OriginMessageRef[] = EMPTY_ORIGINS): boolean => {
    const rollup = formatProvenanceRollup(items);
    const primary = origins.find((o) => o.primary) ?? origins[0] ?? null;
    curPrimary = primary;
    curOrigins = origins;
    curSides = sides;
    let c = false;

    const live = Boolean(primary && !primary.deleted);
    const del = Boolean(primary?.deleted);
    if (primary) {
      const fmt = formatOriginLabel(primary);
      if (live) {
        c = setText(originLabel, fmt.label) || c;
        c = setMentionText(originDetail, fmt.detail ? `\u00b7 ${fmt.detail}` : '', ctrl.linkOpts) || c;
        c = setHidden(originDetail, !fmt.detail) || c;
        c = setAttr(originBtn, 'aria-label', fmt.ariaLabel) || c;
        c = setAttr(originBtn, 'title', fmt.ariaLabel) || c;
      } else {
        c = setText(originDeleted, fmt.label) || c;
      }
    }
    c = setHidden(originBtn, !live) || c;
    c = setHidden(originDeleted, !del) || c;

    const extra = origins.length - 1;
    if (extra > 0) {
      c = setText(moreBtn, `+${extra} more`) || c;
      c = setAttr(moreBtn, 'aria-label', `Also linked from ${extra} more message${extra === 1 ? '' : 's'}`) || c;
    }
    c = setHidden(moreBtn, extra <= 0) || c;

    if (rollup) c = patchPillButton(workPill, rollup, ctrl.activateRollup, ctrl.linkOpts) || c;
    c = setHidden(workPill, !rollup) || c;

    const sc = sides.length;
    if (sc > 0) {
      const txt = sc === 1 ? 'Side question' : `${sc} side questions`;
      const tip = sc === 1 ? formatOriginLabel(sides[0]!).ariaLabel : `Show ${txt}`;
      c = setText(sideLabel, txt) || c;
      c = setAttr(sideBtn, 'aria-label', tip) || c;
      c = setAttr(sideBtn, 'title', tip) || c;
      c = setAttr(sideBtn, 'aria-haspopup', sc > 1 ? 'dialog' : '') || c;
    }
    c = setHidden(sideBtn, sc === 0) || c;

    const hasProv = Boolean(rollup || primary || sc > 0);
    setData(el, 'hasProv', hasProv ? 'true' : '');
    setData(el, 'hasProvenance', hasProv ? 'true' : '');
    return setHidden(el, !hasProv && el.dataset['hasWaiting'] !== 'true') || c;
  };

  return {
    el,
    update,
    clear: () => update(EMPTY_WORK, EMPTY_ORIGINS),
  };
}

export interface ProvenanceHistorySlice {
  readonly nodes?: readonly NodeRecord[];
  readonly derivedGoals: ReadonlyMap<string, readonly DerivedWorkRef[]>;
  readonly threadOrigins: readonly OriginMessageRef[];
}

export interface PaneProvenanceOptions {
  readonly doc: Document;
  readonly host: HTMLElement;
  readonly feed: ParentNode;
  readonly ctx: Pick<WidgetContext, 'state' | 'dispatch' | 'signal' | 'owner'> & Partial<Pick<WidgetContext, 'chromeSummary'>>;
  readonly bus: SwarmSharedBus;
  readonly getThread: () => string;
  readonly getSelf: () => string;
  readonly getMsgs: () => ReadonlyMap<string, GraphMessage>;
  readonly onOpenProfile?: ((raw: string, kind?: 'human' | 'agent' | 'system') => void) | undefined;
  readonly onOpenAgent?: ((handle: string) => void) | undefined;
  readonly onOpenHuman?: ((handle: string) => void) | undefined;
  readonly getProfileContext?: (() => ProfileResolveContext | undefined) | undefined;
  readonly getEdges?: (() => readonly EdgeRecord[]) | undefined;
  readonly client?: ImpClient | undefined;
  readonly getStoreId?: (() => string) | undefined;
  readonly beforeNav?: (() => void) | undefined;
  readonly onActivateWait?: WaitPillActionOptions['onActivate'] | undefined;
  readonly getWaitActionLabel?: WaitPillActionOptions['getLabel'] | undefined;
}

type NodeItemsSig = ReadonlySignal<{ readonly items: readonly NodeRecord[] }>;

function mergeWork(tasks: readonly NodeRecord[], goals: readonly NodeRecord[]): readonly NodeRecord[] {
  return goals.length === 0 ? tasks : (tasks.length === 0 ? goals : [...tasks, ...goals]);
}

function collectWorkEdges(state: AnyUiState, id: string, fb?: () => readonly EdgeRecord[]): readonly EdgeRecord[] {
  const out: EdgeRecord[] = [];
  const add = (xs: readonly EdgeRecord[]): void => { for (const e of xs) if (DAG_EDGE_KINDS.has(e.kind)) out.push(e); };
  if (fb) add(fb());
  if (hasFullEdges(state)) { add(state.edges(id, 'out').value); add(state.edges(id, 'in').value); }
  return out;
}

const liveE = (o: Pick<PaneProvenanceOptions, 'client' | 'bus'>) => (o.client && o.bus.liveStreamActive.peek() ? o.bus.liveEdges.value : undefined);

function makePaneProvenance(opts: PaneProvenanceOptions) {
  const { doc, host, ctx, bus } = opts;
  const sig = ctx.signal;
  const goalQuery = opts.client && bus.liveStreamActive.peek() ? bus.liveGoals : queryNodes(ctx.state, undefined, sig, ['goal']);
  let taskQuery: NodeItemsSig | null = null;
  let latest: ProvenanceProjection = EMPTY_PROVENANCE;
  const getWorkNode = (id: string): NodeRecord | undefined =>
    (ctx.state.node?.(id).peek() as unknown as NodeRecord | undefined)
    ?? mergeWork(taskQuery?.peek().items ?? [], goalQuery.peek().items).find((n) => n.id === id);
  const canOpenTask = (): boolean => Boolean(doc.querySelector?.('button[data-slot-id="tasks"]:not([hidden]):not([disabled])'));
  const openTask = (task: string): void => {
    opts.beforeNav?.();
    void Promise.resolve(ctx.dispatch('workbench.navigate', { view: 'tasks', task })).catch(() => {});
  };
  const getWorkKind = (id: string): ActiveWaitNodeKind | undefined => {
    const wk = latest.workById.get(id)?.kind;
    if (wk === 'task' || wk === 'goal') return wk;
    const tags = getWorkNode(id)?.tags;
    if (!tags) return undefined;
    if (tags.some((t) => t.toLowerCase() === 'task')) return 'task';
    return tags.some((t) => t.toLowerCase() === 'goal') ? 'goal' : undefined;
  };
  const ctrl = createProvenanceController({
    host,
    signal: sig,
    getCurrentThreadId: opts.getThread,
    getWorkById: () => latest.workById,
    getWorkNode,
    getWorkEdges: (id) => collectWorkEdges(ctx.state, id, opts.getEdges),
    loadWorkSnapshot: opts.client ? (id, signal) => {
      const s = ctx.state.sync?.peek() as { phase?: string; authRequired?: boolean } | undefined;
      if (s?.phase === 'offline' || s?.authRequired) return null;
      const storeId = opts.getStoreId?.() || ctx.state.sync?.peek().storeId || '';
      const ready = getProvenanceDetailApi();
      const loadOpts = { storeId, signal, hasNode: (nid: string) => Boolean(getWorkNode(nid)) };
      return ready
        ? ready.loadWorkReadSnapshot(opts.client!, id, loadOpts)
        : ensureProvenanceDetailApi().then((api) => api.loadWorkReadSnapshot(opts.client!, id, loadOpts));
    } : undefined,
    canOpenTask,
    onOpenTask: openTask,
    onOpenDiff: (change, task) => {
      opts.beforeNav?.();
      void Promise.resolve(ctx.dispatch('workbench.navigate', { view: 'diff', change, task })).catch(() => {});
    },
    getOriginsForWork: (workId) => resolveThreadOrigins({
      rootId: workId,
      workNodes: mergeWork(taskQuery?.peek().items ?? [], goalQuery.peek().items),
      edges: collectDerivedEdges(ctx.state, [], [workId], opts.getEdges),
      messagesById: opts.getMsgs(),
      lookupNode: (id) => ctx.state.node?.(id).peek() as unknown as NodeRecord | undefined,
      selfId: opts.getSelf(),
    }),
    onNavigate: (t) => {
      opts.beforeNav?.();
      bus.threadOpenIntent.value = 'inspect';
      bus.restoreFocusTo.value = null;
      navigateSwarm(doc, bus, ctx, {
        view: 'chat',
        ...(t.channel !== undefined ? { channel: t.channel } : {}),
        thread: t.threadId,
        ...(t.focusId ? { focus: t.focusId } : {}),
      });
    },
    onOpenProfile: opts.onOpenProfile,
    onOpenAgent: opts.onOpenAgent,
    onOpenHuman: opts.onOpenHuman,
    getProfileContext: opts.getProfileContext,
  });
  return {
    ctrl,
    goalQuery,
    canOpenTask,
    openTask,
    getWorkKind,
    setTasks: (tq: NodeItemsSig) => { taskQuery = tq; },
    setLatest: (p: ProvenanceProjection) => { latest = p; },
  };
}

export function bindFeedProvenance(opts: PaneProvenanceOptions) {
  const { ctx, feed } = opts;
  const pane = makePaneProvenance(opts);
  const wait = bindFeedWaiting(opts, pane.ctrl.linkOpts, pane.goalQuery);
  const provRef = signal<ReadonlySignal<ProvenanceProjection> | null>(null);
  const byThread = (): ReadonlyMap<string, readonly DerivedWorkRef[]> => provRef.value?.value.byThread ?? EMPTY_MAP;
  return {
    applyRow: (a: HTMLElement, id: string) => { const c = pane.ctrl.applyRow(a, id); return wait.applyRow(a, id) || c; },
    resync: () => { const c = pane.ctrl.resync(feed); return wait.resync() || c; },
    close: pane.ctrl.close,
    byThread,
    waitingByThread: wait.byThread,
    start: (
      taskQuery: NodeItemsSig,
      msgQuery: NodeItemsSig,
      projection: ReadonlySignal<{
        readonly graph: {
          readonly messagesById: ReadonlyMap<string, GraphMessage>;
          readonly repliesByRoot: ReadonlyMap<string, readonly GraphMessage[]>;
        };
        readonly selfId?: string;
      }>,
      historyData: ReadonlySignal<ProvenanceHistorySlice>,
      onChange: () => void,
      preserveBottom?: (mutate: () => boolean) => boolean,
    ) => {
      pane.setTasks(taskQuery);
      const provSig = computed<ProvenanceProjection>(() => {
        const workNodes = mergeWork(taskQuery.value.items, pane.goalQuery.value.items);
        const { graph } = projection.value;
        const seeded = historyData.value.derivedGoals;
        if (workNodes.length === 0 && seeded.size === 0) return EMPTY_PROVENANCE;
        const liveMsgs = msgQuery.value.items;
        const se = liveE(opts), edges = collectDerivedEdges(ctx.state, liveMsgs, [], opts.getEdges, se);
        const scanned = !se && seeded.size > 0 && hasFullEdges(ctx.state) && liveMsgs.length <= DIRECT_EDGE_SCAN_LIMIT
          ? new Set(liveMsgs.map((n) => n.id))
          : undefined;
        return projectDerivedWork({
          workNodes,
          edges,
          messagesById: graph.messagesById,
          repliesByRoot: graph.repliesByRoot,
          ...(seeded.size > 0 ? { seededByMessage: seeded } : {}),
          ...(scanned ? { scannedMessageIds: scanned } : {}),
        });
      });
      provRef.value = provSig;
      effect(() => {
        const next = provSig.value;
        pane.setLatest(next);
        const run = (): boolean => pane.ctrl.sync(feed, next.byThread);
        if (preserveBottom ? preserveBottom(run) : run()) onChange();
      }, { signal: ctx.signal, owner: ctx.owner });
      wait.start(taskQuery, msgQuery, projection, historyData, provSig, onChange, preserveBottom);
      if (!ctx.signal.aborted && typeof opts.host?.appendChild === 'function') {
        const inboxQ = queryNodes(ctx.state, ['inbox', 'status:pending'], ctx.signal, undefined, { limit: 100 });
        let bound = false, loading = false;
        const wakeAc = new AbortController();
        ctx.signal.addEventListener('abort', () => wakeAc.abort(), { once: true });
        effect(() => {
          if (bound || loading || !inboxQ.value.items.length) return;
          loading = true;
          void import('./approval_bar.js').then((m) => {
            loading = false;
            if (ctx.signal.aborted || bound) return;
            bound = true;
            wakeAc.abort();
            void m.bindFeedApprovals({
              doc: opts.doc, host: opts.host, ctx, bus: opts.bus, inboxQuery: inboxQ, taskQuery,
              client: opts.client, getStoreId: opts.getStoreId, getThread: opts.getThread,
              getMsgs: opts.getMsgs, beforeNav: opts.beforeNav, onChange, preserveBottom,
            });
          }, () => { loading = false; });
        }, { signal: wakeAc.signal, owner: ctx.owner });
      }
    },
  };
}

registerProvenanceParsers({ parseDerivedGoalsMap, parseOriginMessages, bindFeedProvenance });

export interface ThreadProvenanceView {
  readonly open: boolean;
  readonly missing: boolean;
  readonly hydrating: boolean;
  readonly rootId: string;
  readonly replies: readonly { readonly id: string }[];
  readonly messagesById: ReadonlyMap<string, GraphMessage>;
  readonly selfId: string;
}

export interface ThreadProvenanceSource {
  readonly rootNode: NodeRecord | undefined;
  readonly msgNodes: readonly NodeRecord[];
  readonly completeness: string;
  readonly queryHasMore: boolean | undefined;
  readonly queryNextCursor: string | null | undefined;
}

export function bindThreadProvenance(opts: PaneProvenanceOptions) {
  const { ctx, feed } = opts;
  const pane = makePaneProvenance(opts);
  const bar = createThreadProvenanceBar(opts.doc, pane.ctrl);
  const wait = bindThreadWaiting(opts, pane.ctrl.linkOpts, pane.goalQuery, bar.el);
  const provSig = signal<ProvenanceProjection>(EMPTY_PROVENANCE);
  const clearAll = (): boolean => {
    pane.setLatest(EMPTY_PROVENANCE);
    if (provSig.peek() !== EMPTY_PROVENANCE) provSig.value = EMPTY_PROVENANCE;
    const c1 = bar.clear();
    return pane.ctrl.sync(feed, EMPTY_MAP) || c1;
  };
  return {
    bar: bar.el,
    applyRow: (a: HTMLElement, id: string) => { const c = pane.ctrl.applyRow(a, id); return wait.applyRow(a, id) || c; },
    resync: () => { const c = pane.ctrl.resync(feed); return wait.resync() || c; },
    close: pane.ctrl.close,
    clear: () => { pane.ctrl.close(); bar.clear(); wait.clear(); },
    canOpenTask: pane.canOpenTask,
    openTask: pane.openTask,
    resolveWaitTarget: (rw: Pick<RolledWait, 'sources'>, rowMessageId?: string): ThreadWaitTarget | null =>
      resolveThreadWaitTarget(rw, {
        rootId: opts.getThread(),
        messagesById: opts.getMsgs(),
        rowMessageId,
        getNodeKind: (id) => {
          const k = wait.getNodeKind(id);
          return k && k !== 'other' ? k : (pane.getWorkKind(id) ?? k);
        },
      }),
    start: (
      taskQuery: NodeItemsSig,
      viewModel: ReadonlySignal<ThreadProvenanceView>,
      source: ReadonlySignal<ThreadProvenanceSource | null>,
      historyData: ReadonlySignal<ProvenanceHistorySlice>,
      preserveBottom: (mutate: () => boolean) => void,
      onChange: () => void,
    ) => {
      pane.setTasks(taskQuery);
      effect(() => {
        const vm = viewModel.value;
        const src = source.value;
        if (!vm.open || vm.missing || !src || (vm.hydrating && !src.rootNode)) {
          if (clearAll()) onChange();
          return;
        }
        const workNodes = mergeWork(taskQuery.value.items, pane.goalQuery.value.items);
        const { derivedGoals: seeded, threadOrigins: seededOrigins } = historyData.value;
        const chOf = (b: Record<string, unknown>): string => { const oc = cleanStr(b['origin_channel']); return oc === 'main' ? '' : oc; };
        let bo: OriginMessageRef | null = null;
        if (src.rootNode && isSideQuestionNode(src.rootNode)) {
          const b = src.rootNode.body, pid = cleanStr(b['parent_id']), ch = chOf(b), isTask = Boolean(pid && b['parent_kind'] === 'task');
          bo = {
            messageId: pid, threadId: isTask ? (cleanStr(b['context_thread_id']) || pid) : pid, channel: ch,
            label: 'Started from', snippet: safeSnippet(cleanStr(b['parent_label'])) || (isTask ? 'task' : pid ? 'thread' : `> ${ch || 'main'}`),
            ...(isTask ? { taskId: pid } : {}), primary: true, deleted: false,
          };
        }
        const sideHits = src.msgNodes.filter((n) => isSideQuestionNode(n) && n.body['parent_id'] === vm.rootId);
        const sides: readonly OriginMessageRef[] = sideHits.length
          ? sideHits.sort((a, b) => (b.updated_at - a.updated_at) || (a.id < b.id ? -1 : a.id > b.id ? 1 : 0))
              .map((n) => ({ messageId: n.id, threadId: n.id, channel: chOf(n.body), label: 'Side question', snippet: cleanStr(n.body['title']), sideQuestion: true, primary: false, deleted: false }))
          : EMPTY_ORIGINS;
        if (workNodes.length === 0 && seeded.size === 0 && seededOrigins.length === 0 && !bo && !sides.length) {
          if (clearAll()) onChange();
          return;
        }
        const subjectId = findThreadSubjectWorkId(vm.rootId, src.rootNode, workNodes);
        const ids = new Set<string>([vm.rootId, ...vm.replies.map((r) => r.id)]);
        const msgNodes = src.msgNodes.filter((n) => ids.has(n.id));
        const edges = collectDerivedEdges(ctx.state, msgNodes, subjectId ? [subjectId] : [], opts.getEdges, liveE(opts));
        const proj = projectDerivedWork({
          workNodes,
          edges,
          messagesById: vm.messagesById,
          ...(seeded.size > 0 ? { seededByMessage: seeded } : {}),
          ...(hasFullEdges(ctx.state) && msgNodes.length <= DIRECT_EDGE_SCAN_LIMIT ? { scannedMessageIds: ids } : {}),
        });
        pane.setLatest(proj);
        provSig.value = proj;
        const threadItems = proj.byThread.get(vm.rootId) ?? EMPTY_WORK;
        const origins = resolveThreadOrigins({
          rootId: vm.rootId,
          ...(src.rootNode ? { rootNode: src.rootNode } : {}),
          workNodes,
          edges,
          messagesById: vm.messagesById,
          ...(seededOrigins.length > 0 ? { seededOrigins } : {}),
          lookupNode: (id) => ctx.state.node?.(id).value as unknown as NodeRecord | undefined,
          messagesExhaustive: src.completeness === 'complete' && !src.queryHasMore && src.queryNextCursor === null,
          selfId: vm.selfId,
        });
        const rootItems = proj.byMessage.get(vm.rootId);
        const same = Boolean(
          rootItems && rootItems.length === threadItems.length
          && rootItems.every((it, i) => it.id === threadItems[i]?.id),
        );
        const rowMap = new Map<string, readonly DerivedWorkRef[]>();
        for (const id of ids) {
          if (id === vm.rootId && same) continue;
          const list = proj.byMessage.get(id);
          if (list && list.length > 0) rowMap.set(id, list);
        }
        let changed = false;
        preserveBottom(() => {
          const wasHidden = bar.el.hidden;
          const bc = bar.update(threadItems, bo ? [bo, ...origins] : origins, sides);
          const rc = pane.ctrl.sync(feed, rowMap);
          changed = bc || rc;
          return (bc && (!wasHidden || !bar.el.hidden)) || rc;
        });
        if (changed) onChange();
      }, { signal: ctx.signal, owner: ctx.owner });
      wait.start(taskQuery, viewModel, source, historyData, provSig, preserveBottom, onChange);
    },
  };
}
