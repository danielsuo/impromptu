// Bidirectional message <-> task/goal provenance projection and preserveDom UI.

import type { BadgeTone, ImpBadge } from '@imp/components/badge.js';
import type { IconName, ImpIcon } from '@imp/components/icon.js';
import type { ImpPopover } from '@imp/components/popover.js';
import type { ImpClient } from '@imp/core/client.js';
import { type ReadonlySignal, computed, effect, signal } from '@imp/core/reactive.js';
import type { EdgeRecord, JsonValue, NodeRecord } from '@imp/core/state.js';
import type { WidgetContext } from '@imp/core/widgets.js';
import {
  type AnyUiState,
  DIRECT_EDGE_SCAN_LIMIT,
  type SwarmSharedBus,
  hasFullEdges,
  navigateSwarm,
  queryNodes,
} from './bus.js';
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
  type WaitTargetView,
  bindFeedWaiting,
  bindThreadWaiting,
  parseWaitingOn,
  readNodeWaiting,
} from './waiting.js';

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
  readonly updatedAt: number;
}

/** Compact back-link summary of an originating message referenced by a task or goal. */
export interface OriginMessageRef {
  readonly messageId: string;
  readonly threadId?: string;
  readonly author?: string;
  readonly channel?: string;
  readonly snippet?: string;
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
  readonly onOpenProfile?: ((raw: string, kind?: 'human' | 'agent' | 'system') => void) | undefined;
  readonly onOpenAgent?: ((handle: string) => void) | undefined;
  readonly onOpenHuman?: ((handle: string) => void) | undefined;
  readonly getProfileContext?: (() => ProfileResolveContext | undefined) | undefined;
  readonly getCurrentThreadId?: () => string;
  readonly getWorkById?: () => ReadonlyMap<string, DerivedWorkRef>;
  readonly getOriginsForWork?: (workId: string) => readonly OriginMessageRef[];
}

export interface ProvenanceController {
  applyRow(article: HTMLElement, messageId: string): boolean;
  sync(container: ParentNode, next: ReadonlyMap<string, readonly DerivedWorkRef[]>): boolean;
  resync(container: ParentNode): boolean;
  activateRollup(rollup: ProvenanceRollup, anchor: HTMLElement): void;
  openOrigins(origins: readonly OriginMessageRef[], anchor: HTMLElement): void;
  readonly linkOpts?: AgentLinkOptions;
  openOrigin(origin: OriginMessageRef): void;
  close(): boolean;
}

export interface ThreadProvenanceBar {
  readonly el: HTMLElement;
  update(items: readonly DerivedWorkRef[], origins: readonly OriginMessageRef[]): boolean;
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
const MAX_SNIPPET_CHARS = 96;
const MAX_INLINE_ORIGIN_CHARS = 48;
const EDGE_STEP_OF = 'step_of';
const TAG_SUPERSEDED = 'superseded';
const EMPTY_WORK: readonly DerivedWorkRef[] = freeze([]);
const EMPTY_ORIGINS: readonly OriginMessageRef[] = freeze([]);
const EMPTY_MAP: ReadonlyMap<string, readonly DerivedWorkRef[]> = new Map();

export const EMPTY_PROVENANCE: ProvenanceProjection = freeze({
  byMessage: EMPTY_MAP,
  byThread: EMPTY_MAP,
  workById: new Map<string, DerivedWorkRef>(),
});

const pillRollups = new WeakMap<HTMLElement, ProvenanceRollup>();
const pillHandlers = new WeakMap<HTMLElement, (rollup: ProvenanceRollup, anchor: HTMLElement) => void>();

function isRec(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null && !Array.isArray(v);
}

function cleanStr(v: unknown): string {
  return typeof v === 'string' ? v.trim() : '';
}

function stripNodeRef(v: unknown): string {
  const s = cleanStr(v);
  return s.startsWith('node:') ? s.slice(5).trim() : s;
}

function clipText(raw: string, max: number): string {
  const collapsed = raw.replace(/\s+/g, ' ').trim();
  if (collapsed.length <= max) return collapsed;
  return `${collapsed.slice(0, max).trimEnd()}\u2026`;
}

function escapeAttr(raw: string): string {
  return raw.replace(/["\\]/g, '\\$&');
}

function stripInlineMd(raw: string): string {
  return raw.replace(/`([^`]+)`/g, '$1').replace(/\*\*|__|~~/g, '');
}

function safeHumanTitle(raw: string, kind: DerivedWorkKind): string {
  const t = raw.replace(/\s+/g, ' ').trim();
  if (!t || RAW_INTERNAL_ID_RE.test(t)) return kind === 'goal' ? 'Goal' : 'Task';
  return t;
}

function safeSnippet(raw: string | undefined, max = MAX_SNIPPET_CHARS): string {
  const trimmed = stripInlineMd(raw?.trim() ?? '');
  if (!trimmed || RAW_INTERNAL_ID_RE.test(trimmed)) return '';
  return clipText(trimmed, max);
}

function setText(el: HTMLElement, next: string): boolean {
  if (el.textContent === next) return false;
  el.textContent = next;
  return true;
}

function setAttr(el: HTMLElement, name: string, next: string): boolean {
  const cur = el.getAttribute(name) ?? '';
  if (cur === next) return false;
  if (next) el.setAttribute(name, next);
  else el.removeAttribute(name);
  return true;
}

function setData(el: HTMLElement, key: string, next: string): boolean {
  const cur = el.dataset[key] ?? '';
  if (cur === next) return false;
  if (next) el.dataset[key] = next;
  else delete el.dataset[key];
  return true;
}

function setHidden(el: HTMLElement, next: boolean): boolean {
  if (el.hidden === next) return false;
  el.hidden = next;
  return true;
}

function clearChildren(el: HTMLElement): void {
  while (el.firstChild) el.removeChild(el.firstChild);
}

function mkEl<K extends keyof HTMLElementTagNameMap>(doc: Document, tag: K, cls = ''): HTMLElementTagNameMap[K] {
  const el = doc.createElement(tag);
  if (cls) el.className = cls;
  return el;
}

function setFormattedTitle(el: HTMLElement, text: string, linkOpts?: AgentLinkOptions): void {
  if (el.dataset['raw'] === text) return;
  el.dataset['raw'] = text;
  clearChildren(el);
  el.textContent = '';
  const parts = text.split(/`([^`]+)`/);
  if (parts.length === 1) { setMentionText(el, parts[0]!.replace(/\*\*|__|~~/g, ''), linkOpts); return; }
  for (let i = 0; i < parts.length; i++) {
    const v = i % 2 ? parts[i]! : parts[i]!.replace(/\*\*|__|~~/g, '');
    if (!v) continue;
    const s = mkEl(el.ownerDocument, i % 2 ? 'code' : 'span');
    if (i % 2) s.textContent = v;
    else setMentionText(s, v, linkOpts);
    el.appendChild(s);
  }
}

function makeIcon(doc: Document, name: IconName): ImpIcon {
  const ic = doc.createElement('imp-icon') as ImpIcon;
  ic.setAttribute('name', name);
  ic.setAttribute('size', 'sm');
  ic.setAttribute('aria-hidden', 'true');
  return ic;
}

function makeBadge(doc: Document, label: string, tone: BadgeTone): ImpBadge {
  const b = doc.createElement('imp-badge') as ImpBadge;
  b.setAttribute('variant', 'soft');
  b.setAttribute('size', 'sm');
  b.setAttribute('dot', '');
  b.setAttribute('tone', tone);
  b.textContent = label;
  return b;
}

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

export function formatDerivedStatus(status: string): DerivedStatusMeta {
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

export function collectActiveDerivedIds(byKey: ReadonlyMap<string, readonly DerivedWorkRef[]>): ReadonlySet<string> {
  const out = new Set<string>();
  for (const [id, items] of byKey) if (hasActiveDerivedWork(items)) out.add(id);
  return out;
}

function buildWorkRef(
  id: string,
  kind: DerivedWorkKind,
  rawStatus: string,
  b: Record<string, unknown>,
  fallbackChannel: string,
  upd: unknown,
  rawWaiting?: unknown,
): DerivedWorkRef | null {
  const status = (rawStatus || (kind === 'task' ? 'todo' : 'active')).toLowerCase();
  if (status === TAG_SUPERSEDED) return null;
  const rawGoal = stripNodeRef(b['goal_id'] ?? b['goalId']);
  const goalId = rawGoal && !/^(?:new|none)$/i.test(rawGoal) ? rawGoal : '';
  const channel = cleanStr(b['channel']) || fallbackChannel;
  const activeForm = cleanStr(b['active_form'] ?? b['activeForm']);
  const bucket = formatDerivedStatus(status).bucket;
  const blocker = bucket === 'blocked' || bucket === 'needs_decision'
    ? cleanStr(b['blocked_reason']) || cleanStr(b['blocker']) || cleanStr(b['parked_reason']) || cleanStr(b['waiting_on'])
    : '';
  const summary = blocker || cleanStr(b['summary']);
  const rawWho = resolveWorkAssignee(b, status);
  const who = rawWho ? normalizePrincipal(rawWho).id : '';
  const assignee = who && !RAW_INTERNAL_ID_RE.test(who) ? who : '';
  const threadId = stripNodeRef(b['thread_id'] ?? b['threadId']);
  const originTaskId = stripNodeRef(b['origin_task_id'] ?? b['originTaskId']);
  const originMessageId = stripNodeRef(b['origin_message_id'] ?? b['originMessageId']);
  const originThreadId = stripNodeRef(b['origin_thread_id'] ?? b['originThreadId']);
  const waitingOn = parseWaitingOn(rawWaiting);
  return Object.freeze({
    id,
    kind,
    title: safeHumanTitle(cleanStr(b['title']) || id, kind),
    status,
    ...(activeForm ? { activeForm } : {}),
    ...(summary ? { summary } : {}),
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

export function summarizeWorkNode(node: NodeRecord): DerivedWorkRef | null {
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

export function collectDerivedEdges(
  state: AnyUiState,
  messageNodes: readonly NodeRecord[],
  focusWorkIds: readonly string[] = [],
  getFallbackEdges?: () => readonly EdgeRecord[],
): readonly EdgeRecord[] {
  const out: EdgeRecord[] = [];
  const seen = new Set<string>();
  const push = (list: readonly EdgeRecord[]): void => {
    for (const e of list) {
      if (e.kind !== EDGE_DERIVED_FROM && e.kind !== EDGE_STEP_OF) continue;
      const k = `${e.src}\0${e.kind}\0${e.dst}`;
      if (!seen.has(k)) { seen.add(k); out.push(e); }
    }
  };
  if (getFallbackEdges) push(getFallbackEdges());
  if (!hasFullEdges(state)) return out;
  if (messageNodes.length <= DIRECT_EDGE_SCAN_LIMIT) {
    for (const n of messageNodes) {
      push(state.edges(n.id, 'in', EDGE_DERIVED_FROM).value);
    }
  }
  for (const wid of focusWorkIds) {
    if (wid) push(state.edges(wid, 'out', EDGE_DERIVED_FROM).value);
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

  for (const node of input.workNodes) {
    const summary = summarizeWorkNode(node);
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
          const keepW = !live.waitingOn && seeded.waitingOn && live.updatedAt <= seeded.updatedAt;
          const keepG = !live.goalId && seeded.goalId;
          const merged = keepG || keepW
            ? freeze({ ...live, ...(keepG ? { goalId: seeded.goalId } : {}), ...(keepW ? { waitingOn: seeded.waitingOn } : {}) })
            : live;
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

export function findThreadSubjectWorkId(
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

function countBuckets(items: readonly DerivedWorkRef[]): {
  readonly counts: Record<ProvenanceBucket, number>;
  readonly top: ProvenanceBucket;
  readonly label: string;
} {
  const counts: Record<ProvenanceBucket, number> = {
    needs_decision: 0, blocked: 0, working: 0, in_review: 0, queued: 0, done: 0,
  };
  for (const it of items) counts[formatDerivedStatus(it.status).bucket] += 1;
  const parts: string[] = [];
  let top: ProvenanceBucket = 'done';
  for (const b of BUCKET_ORDER) {
    const n = counts[b];
    if (n <= 0) continue;
    if (parts.length === 0) top = b;
    parts.push(`${n} ${BUCKET_PHRASE[b]}`);
  }
  return { counts, top, label: parts.join(' \u00b7 ') };
}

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
    const step = meta.bucket === 'working' && primary.activeForm ? safeSnippet(primary.activeForm, MAX_DETAIL_CHARS) : '';
    const full = `${meta.label}: ${title}${step ? ` \u2014 ${safeSnippet(primary.activeForm, 160)}` : ''}`;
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
  const label = origin.primary ? 'Origin message' : 'Follow-up message';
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
  const btn = mkEl(doc, 'span', 'imp-control swarm-prov-pill');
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
    article.appendChild(slot);
    created = true;
  }
  const btn = (slot.querySelector<HTMLElement>('.swarm-prov-pill') ?? slot.firstElementChild) as HTMLElement;
  const patched = patchPillButton(btn, rollup, onActivate, linkOpts);
  const flagged = setData(article, 'hasProvenance', 'true');
  return created || patched || flagged;
}

export function syncMountedProvenance(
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

const HUMAN_WORK_ID_RE = /^(?:task|goal)-\d+$/i;

function reconcileChildren(parent: HTMLElement, desired: readonly HTMLElement[]): void {
  const keep = new Set(desired);
  for (const c of Array.from(parent.children) as HTMLElement[]) if (!keep.has(c)) c.remove();
  const active = parent.ownerDocument.activeElement;
  for (let i = 0; i < desired.length; i++) {
    const n = desired[i]!;
    const cur = parent.children[i];
    if (cur === n) continue;
    if (parent.insertBefore) parent.insertBefore(n, cur ?? null);
    else parent.appendChild(n);
    if (active === n) n.focus?.({ preventScroll: true });
  }
}

export function createProvenanceController(opts: ProvenanceControllerOptions): ProvenanceController {
  const doc = opts.host.ownerDocument;
  let latest: ReadonlyMap<string, readonly DerivedWorkRef[]> = EMPTY_MAP;
  let ui: { pop: ImpPopover; head: HTMLElement; sum: HTMLElement; body: HTMLDivElement } | null = null;
  let stepsHead: HTMLElement | null = null;
  let originsHead: HTMLElement | null = null;
  let originKey = '';
  let originNodes: HTMLElement[] = [];
  let openAnchor: HTMLElement | null = null;
  let isWork = false;
  const slots = new Map<string, WorkRowSlot>();

  const clearAnchor = (): void => {
    if (openAnchor?.getAttribute('aria-haspopup')) openAnchor.setAttribute('aria-expanded', 'false');
    openAnchor = null;
    isWork = false;
  };

  const close = (): boolean => {
    const was = Boolean(ui?.pop.open);
    if (ui) ui.pop.open = false;
    clearAnchor();
    return was;
  };
  const linkOpts: AgentLinkOptions = { ...opts, onBeforeNavigate: close };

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
    bar.append(box, x);
    const body = mkEl(doc, 'div', 'swarm-prov-pop-body');
    pop.append(bar, body);
    pop.addEventListener('imp-close', clearAnchor);
    opts.host.appendChild(pop);
    return (ui = { pop, head, sum, body });
  };

  const setHead = (title: string, sub = ''): void => {
    const { pop, head, sum } = ensure();
    setText(head, title);
    setText(sum, sub);
    setHidden(sum, !sub);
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
    opts.onNavigate({ threadId: o.threadId || o.messageId, channel: o.channel ?? '', focusId: o.messageId });
  };

  const makeOriginRow = (o: OriginMessageRef): HTMLElement => {
    const fmt = formatOriginLabel(o);
    if (o.deleted) {
      const n = mkEl(doc, 'div', 'swarm-prov-pop-muted');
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
    top.append(makeIcon(doc, 'arrow-left'), title);
    row.appendChild(top);
    if (sub) row.appendChild(sub);
    bindButtonRole(row, () => openOrigin(o));
    return row;
  };

  const syncRow = (item: DerivedWorkRef, curThread: string, seen: Set<string>): HTMLElement => {
    const st = formatDerivedStatus(item.status);
    const jump = Boolean(item.threadId && item.threadId !== curThread);
    const key = `${item.id}:${jump ? 1 : 0}`;
    seen.add(key);
    let s = slots.get(key);
    if (!s) {
      const row = mkEl(doc, 'div', 'swarm-prov-pop-item');
      const top = mkEl(doc, 'span', 'swarm-prov-pop-row');
      const badge = makeBadge(doc, st.label, st.tone);
      const meta = mkEl(doc, 'span', 'swarm-prov-pop-meta');
      top.append(badge, meta);
      const title = mkEl(doc, 'span', 'swarm-prov-pop-title');
      const sub = mkEl(doc, 'span', 'swarm-prov-pop-sub');
      row.append(top, title, sub);
      const c: WorkRowSlot = { row, badge, meta, title, sub, item };
      if (jump) {
        row.className = 'swarm-prov-pop-item imp-control';
        top.appendChild(makeIcon(doc, 'chevron-right'));
        bindButtonRole(row, () => {
          if (!c.item.threadId) return;
          close();
          opts.onNavigate({ threadId: c.item.threadId, channel: c.item.channel ?? '' });
        });
      }
      slots.set(key, (s = c));
    }
    s.item = item;
    setData(s.row, 'workId', item.id);
    setData(s.row, 'kind', item.kind);
    setAttr(s.badge, 'tone', st.tone);
    setText(s.badge, st.label);
    const id = HUMAN_WORK_ID_RE.test(item.id) ? item.id : (item.kind === 'goal' ? 'Goal' : '');
    const mt = [id, item.assignee ? `@${item.assignee}` : ''].filter(Boolean).join(' \u00b7 ');
    setMentionText(s.meta, mt, linkOpts);
    setHidden(s.meta, !mt);
    const raw = safeHumanTitle(item.title, item.kind);
    setFormattedTitle(s.title, raw, linkOpts);
    const sub = safeSnippet(st.bucket === 'working' && item.activeForm ? item.activeForm : item.summary, 400);
    setMentionText(s.sub, sub, linkOpts);
    setHidden(s.sub, !sub);
    const full = [st.label, mt, stripInlineMd(raw), sub].filter(Boolean).join(' \u2014 ');
    setAttr(s.row, 'title', full);
    if (jump) setAttr(s.row, 'aria-label', full);
    return s.row;
  };

  const patchWork = (items: readonly DerivedWorkRef[]): void => {
    const { body } = ensure();
    const cur = opts.getCurrentThreadId?.() ?? '';
    const only = items.length === 1 ? items[0]! : null;
    setHead(
      only ? (only.kind === 'goal' ? 'Linked goal' : 'Linked task') : `Linked work (${items.length})`,
      only ? '' : countBuckets(items).label,
    );
    const seen = new Set<string>();
    const out = items.map((it) => syncRow(it, cur, seen));
    const all = only?.kind === 'goal' ? opts.getWorkById?.() : undefined;
    if (only && all) {
      const steps = Array.from(all.values()).filter((w) => w.kind === 'task' && w.goalId === only.id);
      if (steps.length) {
        setText((stepsHead ??= mkEl(doc, 'div', 'swarm-prov-pop-head')), `Steps (${steps.length})`);
        out.push(stepsHead, ...sortWork(steps).map((w) => syncRow(w, cur, seen)));
      }
    }
    const origins = only ? (opts.getOriginsForWork?.(only.id) ?? EMPTY_ORIGINS) : EMPTY_ORIGINS;
    if (origins.length) {
      setText(
        (originsHead ??= mkEl(doc, 'div', 'swarm-prov-pop-head')),
        origins.length === 1 ? 'Provenance' : `Origin messages (${origins.length})`,
      );
      const k = origins.map((o) => `${o.messageId}:${o.deleted}:${o.primary}:${o.snippet ?? ''}`).join('\0');
      if (k !== originKey) { originKey = k; originNodes = origins.map(makeOriginRow); }
      out.push(originsHead, ...originNodes);
    } else {
      originKey = '';
      originNodes = [];
    }
    for (const k of slots.keys()) if (!seen.has(k)) slots.delete(k);
    reconcileChildren(body, out);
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
    patchWork(items);
    show(anchor, true);
  };

  const openOrigins = (origins: readonly OriginMessageRef[], anchor: HTMLElement): void => {
    if (!origins.length) return;
    if (ui?.pop.open && openAnchor === anchor) { close(); return; }
    slots.clear();
    originKey = '';
    originNodes = [];
    setHead(`Linked from (${origins.length})`);
    reconcileChildren(ensure().body, origins.map(makeOriginRow));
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

  const originBtn = mkEl(doc, 'span', 'imp-control swarm-origin-link');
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

  let curPrimary: OriginMessageRef | null = null;
  let curOrigins: readonly OriginMessageRef[] = EMPTY_ORIGINS;

  bindButtonRole(originBtn, () => {
    if (curPrimary && !curPrimary.deleted) ctrl.openOrigin(curPrimary);
  });
  moreBtn.addEventListener('click', () => {
    if (curOrigins.length > 1) ctrl.openOrigins(curOrigins, moreBtn);
  });

  el.append(originBtn, originDeleted, moreBtn, workPill);

  const update = (items: readonly DerivedWorkRef[], origins: readonly OriginMessageRef[]): boolean => {
    const rollup = formatProvenanceRollup(items);
    const primary = origins.find((o) => o.primary) ?? origins[0] ?? null;
    curPrimary = primary;
    curOrigins = origins;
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

    const hasProv = Boolean(rollup || primary);
    setData(el, 'hasProv', hasProv ? 'true' : '');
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
  readonly ctx: Pick<WidgetContext, 'state' | 'dispatch' | 'signal' | 'owner'>;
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
}

type NodeItemsSig = ReadonlySignal<{ readonly items: readonly NodeRecord[] }>;

function mergeWork(tasks: readonly NodeRecord[], goals: readonly NodeRecord[]): readonly NodeRecord[] {
  return goals.length === 0 ? tasks : (tasks.length === 0 ? goals : [...tasks, ...goals]);
}

function makePaneProvenance(opts: PaneProvenanceOptions) {
  const { doc, host, ctx, bus } = opts;
  const sig = ctx.signal;
  const goalQuery = queryNodes(ctx.state, undefined, sig, ['goal']);
  let taskQuery: NodeItemsSig | null = null;
  let latest: ProvenanceProjection = EMPTY_PROVENANCE;
  const ctrl = createProvenanceController({
    host,
    signal: sig,
    getCurrentThreadId: opts.getThread,
    getWorkById: () => latest.workById,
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
    ) => {
      pane.setTasks(taskQuery);
      const provSig = computed<ProvenanceProjection>(() => {
        const workNodes = mergeWork(taskQuery.value.items, pane.goalQuery.value.items);
        const { graph } = projection.value;
        const seeded = historyData.value.derivedGoals;
        if (workNodes.length === 0 && seeded.size === 0) return EMPTY_PROVENANCE;
        const liveMsgs = msgQuery.value.items;
        const edges = collectDerivedEdges(ctx.state, liveMsgs, [], opts.getEdges);
        const scanned = seeded.size > 0 && hasFullEdges(ctx.state) && liveMsgs.length <= DIRECT_EDGE_SCAN_LIMIT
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
        if (pane.ctrl.sync(feed, next.byThread)) onChange();
      }, { signal: ctx.signal, owner: ctx.owner });
      wait.start(taskQuery, msgQuery, projection, historyData, provSig, onChange);
    },
  };
}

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
        if (workNodes.length === 0 && seeded.size === 0 && seededOrigins.length === 0) {
          if (clearAll()) onChange();
          return;
        }
        const subjectId = findThreadSubjectWorkId(vm.rootId, src.rootNode, workNodes);
        const ids = new Set<string>([vm.rootId, ...vm.replies.map((r) => r.id)]);
        const msgNodes = src.msgNodes.filter((n) => ids.has(n.id));
        const edges = collectDerivedEdges(ctx.state, msgNodes, subjectId ? [subjectId] : [], opts.getEdges);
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
          if (bar.update(threadItems, origins)) changed = true;
          return wasHidden !== bar.el.hidden;
        });
        if (pane.ctrl.sync(feed, rowMap)) changed = true;
        if (changed) onChange();
      }, { signal: ctx.signal, owner: ctx.owner });
      wait.start(taskQuery, viewModel, source, historyData, provSig, preserveBottom, onChange);
    },
  };
}
