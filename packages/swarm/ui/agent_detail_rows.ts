// Structured incremental-disclosure projections, plugin-gated canonical routing, and keyed
// in-place `<imp-row data-disclosure>` rendering for Agent, Human, and Role-Pool Detail views.

import type { BadgeTone, ImpBadge } from '@imp/components/badge.js';
import type { IconName, ImpIcon } from '@imp/components/icon.js';
import type { ImpRow } from '@imp/components/row.js';
import {
  type DisclosureAction,
  type DisclosureBodyHandle,
  type DisclosureCheckItem,
  type DisclosureField,
  type DisclosureState,
  type RowDisclosureHandle,
  attachRowDisclosure,
  createDisclosureBody,
  createDisclosureState,
  reconcileDisclosureChildren,
} from '@imp/components/row_helpers.js';
import type { ImpStack } from '@imp/components/stack.js';
import { formatDate, formatDuration, formatRelativeTime } from '@imp/core/format.js';
import { untrack } from '@imp/core/reactive.js';
import type { EdgeRecord, NodeRecord } from '@imp/core/state.js';
import type { WidgetContext } from '@imp/core/widgets.js';

import type { AgentActivityItem, AgentDetailModel, AgentNavTarget, AgentWorkItem } from './agent_detail.js';
import { type SwarmSharedBus, navigateSwarm } from './bus.js';
import {
  type AgentActiveThread,
  type AgentLinkOptions,
  type AgentState,
  type ClassifiedAgent,
  type GraphMessage,
  type RolePoolSnapshot,
  type RolePoolsSnapshot,
  cleanPreviewText,
  normalizePrincipal,
  resolveWorkAssignee,
  shortMessageId,
  stripAgentPrincipal,
  visibleAboutRefs,
} from './graph.js';
import {
  changeRef,
  leadPara,
  makeIcon as makeIconEl,
  setFormattedTitle,
  setText,
} from './provenance_detail.js';
import {
  type ParsedSteps,
  type SubtaskRollup,
  type TaskBlockerInfo,
  type TaskDepRef,
  WORK_STATUS_LABELS as STATUS_LABELS,
  type WorkSubItem,
  cleanDetailProse,
  cleanStr,
  cleanStrList,
  indexSubtaskRollups,
  isRec,
  isWorkId,
  makeWorkTarget,
  normChannelParam,
  parseDetailTs,
  parseTaskSteps,
  rawWorkStatus,
  readEmbeddedRollup,
  readNodeChannel,
  readTagValue,
  resolveNodeBlocker,
  stripNodeRef,
} from './task_blocker.js';
import { agentProfileHref, normalizeUserHandle, resolveProfileTarget } from './tokens.js';

export { indexSubtaskRollups, isWorkId, makeWorkTarget, parseDetailTs, parseTaskSteps, readNodeChannel, readTagValue };
export type { ParsedSteps, SubtaskRollup };

/** Live availability of destination views (evaluated from Workbench nav slots, zero cross-plugin imports). */
export interface AgentNavCaps {
  readonly tasks: boolean;
  readonly chat: boolean;
  readonly agents: boolean;
}

/** Resolved canonical destination ready for `<a href>` and `workbench.navigate`. */
export type ResolvedAgentRoute =
  | { readonly kind: 'task'; readonly taskId: string; readonly href: string }
  | { readonly kind: 'chat'; readonly channel?: string; readonly threadId: string; readonly focusId: string; readonly href: string }
  | { readonly kind: 'agent'; readonly agentId: string; readonly href: string }
  | { readonly kind: 'human'; readonly humanId: string; readonly href: string };

/** Key/value metadata row inside an expanded disclosure drawer. */
export interface AgentDetailField {
  readonly key: string;
  readonly label: string;
  readonly value: string;
  readonly mono?: boolean;
  readonly target?: AgentNavTarget | null;
  readonly mentions?: boolean;
}

/** Checklist step entry inside an expanded task disclosure drawer. */
export type AgentDetailStep = DisclosureCheckItem;

/** Linked or plain subtask/dependency item inside an expanded disclosure drawer. */
export type AgentDetailSubItem = WorkSubItem;

/** Explicit navigation link chip rendered at the bottom of an expanded disclosure drawer. */
export interface AgentDetailAction {
  readonly key: string;
  readonly label: string;
  readonly icon: IconName;
  readonly target: AgentNavTarget;
}

/** Structured inline detail projected for one `Working on` or `Recent activity` row. */
export interface AgentRowDetail {
  readonly banner?: { readonly tone: 'warn' | 'danger' | 'info' | 'neutral'; readonly text: string };
  readonly body?: string;
  readonly fields: readonly AgentDetailField[];
  readonly stepsLabel?: string;
  readonly steps?: readonly AgentDetailStep[];
  readonly subtasksLabel?: string;
  readonly subtasks?: readonly AgentDetailSubItem[];
  readonly actions?: readonly AgentDetailAction[];
  readonly elapsedSinceMs?: number | null;
  readonly timestampMs?: number | null;
  readonly timestampLabel?: string;
}

const readMsgChannel = (msg: GraphMessage): string =>
  cleanStr(msg.channel) || readTagValue(msg.tags, 'channel:');

const readChange = (v: unknown): string =>
  changeRef(v) || (isRec(v) ? changeRef(v['label'] ?? v['id'] ?? v['ref']) : '');

/** Builds a canonical chat navigation target for a `GraphMessage`. */
export function makeMessageTarget(msg: GraphMessage, alwaysChannel = false): AgentNavTarget {
  const rawCh = readMsgChannel(msg);
  const chPatch = alwaysChannel || rawCh ? { channel: rawCh ? normChannelParam(rawCh) : '' } : {};
  if (msg.rootId) return { threadId: msg.rootId, focusId: msg.id, ...chPatch };
  if (msg.replyCount > 0) return { threadId: msg.id, focusId: msg.id, ...chPatch };
  return { focusId: msg.id, ...chPatch };
}

/** Reads live Workbench view availability from enabled nav slot buttons (zero cross-plugin imports). */
export function readWorkbenchNavCaps(doc: Document): AgentNavCaps {
  const qs = typeof doc.querySelector === 'function' ? doc.querySelector.bind(doc) : null;
  if (!qs) return { tasks: false, chat: true, agents: true };
  const hasSlot = (sel: string): boolean => Boolean(qs(sel));
  const tasks = hasSlot('button[data-slot-id="tasks"]:not([hidden]):not([disabled])');
  const hasNav = hasSlot('[data-widget="workbench.nav"]');
  if (!hasNav) return { tasks, chat: true, agents: true };
  return {
    tasks,
    chat: hasSlot('button[data-slot-id="chat"]:not([hidden]):not([disabled])'),
    agents: hasSlot(
      'button[data-slot-id="agents"]:not([hidden]):not([disabled]), '
      + 'button[data-slot-id="swarm.agents_pet"]:not([hidden]):not([disabled])',
    ),
  };
}

/** Observes Workbench nav slot changes so late-mounted or toggled plugins refresh row targets. */
export function watchWorkbenchNavCaps(
  doc: Document,
  sig: AbortSignal,
  readCaps: () => AgentNavCaps,
  onChange: () => void,
): void {
  if (sig.aborted || typeof MutationObserver !== 'function' || typeof doc.querySelector !== 'function') return;
  const nav = doc.querySelector('[data-widget="workbench.nav"]');
  if (!nav) return;
  const keyOf = (c: AgentNavCaps): string => `${c.tasks ? 1 : 0}${c.chat ? 1 : 0}${c.agents ? 1 : 0}`;
  let prev = keyOf(readCaps());
  const obs = new MutationObserver(() => {
    if (sig.aborted) return;
    const next = keyOf(readCaps());
    if (next !== prev) { prev = next; onChange(); }
  });
  obs.observe(nav, { childList: true, subtree: true, attributes: true, attributeFilter: ['hidden', 'disabled', 'data-slot-id'] });
  sig.addEventListener('abort', () => obs.disconnect(), { once: true });
}

function buildChatHref(channel: string | undefined, threadId: string, focusId: string): string {
  const sp = new URLSearchParams();
  const ch = channel ? normChannelParam(channel) : '';
  if (ch) sp.set('channel', ch);
  if (threadId) sp.set('thread', threadId);
  if (focusId && focusId !== threadId) sp.set('focus', focusId);
  const q = sp.toString();
  return q ? `/?${q}` : '/?view=chat';
}

/** Resolves an `AgentNavTarget` to a live canonical route, or `null` when unlinked or disabled. */
export function resolveAgentRoute(
  target: AgentNavTarget | null | undefined,
  caps: AgentNavCaps,
): ResolvedAgentRoute | null {
  if (!target) return null;
  if (target.agentId) {
    const id = stripAgentPrincipal(target.agentId);
    if (id && caps.agents) return { kind: 'agent', agentId: id, href: agentProfileHref(id) };
  }
  if (target.humanId) {
    const id = normalizeUserHandle(target.humanId);
    if (id && caps.agents) return { kind: 'human', humanId: id, href: `/?view=agents&human=${encodeURIComponent(id)}` };
  }
  if (target.taskId && caps.tasks) {
    const taskId = stripNodeRef(target.taskId);
    if (taskId) return { kind: 'task', taskId, href: `/?view=tasks&task=${encodeURIComponent(taskId)}` };
  }
  const threadId = stripNodeRef(target.threadId);
  const focusId = stripNodeRef(target.focusId);
  const hasChannel = target.channel !== undefined;
  if (caps.chat && (threadId || focusId || hasChannel)) {
    const channel = hasChannel ? normChannelParam(target.channel!) : undefined;
    return {
      kind: 'chat',
      ...(channel !== undefined ? { channel } : {}),
      threadId,
      focusId,
      href: buildChatHref(channel, threadId, focusId),
    };
  }
  return null;
}

/** Dispatches a resolved `AgentNavTarget` via Workbench's canonical `workbench.navigate` command. */
export function openAgentNavTarget(
  doc: Document,
  bus: SwarmSharedBus,
  ctx: Pick<WidgetContext, 'dispatch' | 'state'>,
  target: AgentNavTarget,
  hooks: {
    readonly onOpenAgent: (id: string) => void;
    readonly onOpenHuman: (id: string) => void;
    readonly caps?: AgentNavCaps;
  },
): boolean {
  const route = resolveAgentRoute(target, hooks.caps ?? readWorkbenchNavCaps(doc));
  if (!route) return false;
  if (route.kind === 'agent') { hooks.onOpenAgent(route.agentId); return true; }
  if (route.kind === 'human') { hooks.onOpenHuman(route.humanId); return true; }
  if (route.kind === 'task') {
    const pushLocal = (): void => {
      const win = doc.defaultView;
      if (!win) return;
      try {
        const cur = `${win.location.pathname}${win.location.search}${win.location.hash}`;
        if (cur !== route.href) win.history.pushState({ swarmTask: route.taskId }, '', route.href);
        bus.syncFromLocation(win);
      } catch { /* opaque/non-history environment */ }
    };
    void Promise.resolve(untrack(() => ctx.dispatch('workbench.navigate', {
      view: 'tasks', task: route.taskId, agent: '', human: '', focus: '',
    }))).then((res) => {
      if (!res || (!res.ok && res.code === 'E_NOT_FOUND')) pushLocal();
    }).catch(pushLocal);
    return true;
  }
  navigateSwarm(doc, bus, ctx, {
    view: 'chat',
    ...(route.channel !== undefined ? { channel: route.channel } : {}),
    thread: route.threadId,
    focus: route.focusId,
    agent: '',
    human: '',
    q: '',
  });
  return true;
}

function pushChatFields(fields: AgentDetailField[], channel: string, threadId: string, focusId = '', snippet = ''): void {
  const chPatch = channel ? { channel: normChannelParam(channel) } : {};
  if (channel) fields.push({ key: 'channel', label: 'Channel', value: `#${channel}`, target: { channel: normChannelParam(channel) } });
  if (threadId) {
    fields.push({
      key: 'thread',
      label: 'Thread',
      value: snippet ? `#${shortMessageId(threadId)} · ${snippet}` : `#${shortMessageId(threadId)}`,
      ...(snippet ? {} : { mono: true }),
      target: { threadId, ...(focusId ? { focusId } : {}), ...chPatch },
    });
  }
}

function principalTarget(raw: string, selfId?: string): { readonly label: string; readonly target: AgentNavTarget | null } | null {
  const s = cleanStr(raw);
  if (!s) return null;
  const norm = normalizePrincipal(s, selfId);
  if (norm.kind === 'agent' && norm.id) {
    const id = stripAgentPrincipal(norm.id);
    return id ? { label: `@${id}`, target: { agentId: id } } : null;
  }
  if (norm.kind === 'human' && norm.id) {
    const id = normalizeUserHandle(norm.id);
    return id ? { label: `@${id}`, target: { humanId: id } } : null;
  }
  return null;
}

function pushChatActions(actions: AgentDetailAction[], threadId: string, channel: string, focusId = '', threadLabel = 'Open thread'): void {
  const chPatch = channel ? { channel: normChannelParam(channel) } : {};
  if (threadId) {
    actions.push({
      key: `thread:${threadId}`,
      label: threadLabel,
      icon: 'message-circle',
      target: { threadId, ...(focusId ? { focusId } : {}), ...chPatch },
    });
  } else if (focusId) {
    actions.push({
      key: `msg:${focusId}`,
      label: 'Open message',
      icon: 'message-circle',
      target: { focusId, ...chPatch },
    });
  }
  if (channel) {
    actions.push({
      key: `ch:${channel}`,
      label: `#${channel}`,
      icon: 'inbox',
      target: { channel: normChannelParam(channel) },
    });
  }
}

/** Builds structured incremental-disclosure detail for a task or goal node, or `undefined` when sparse. */
export function buildWorkDetail(opts: {
  readonly node: NodeRecord;
  readonly status: string;
  readonly title: string;
  readonly subtitle: string;
  readonly blocker: TaskBlockerInfo | null;
  readonly deps?: readonly TaskDepRef[];
  readonly steps?: ParsedSteps;
  readonly rollup?: SubtaskRollup | null;
  readonly viewerKey?: string;
  readonly selfId?: string;
  readonly updatedAt: number;
}): AgentRowDetail | undefined {
  const { node, status, title, subtitle, blocker, deps, updatedAt } = opts;
  const b = node.body;
  const isGoal = !node.tags.includes('task') && node.tags.includes('goal');
  const rawSt = rawWorkStatus(node);
  const steps = opts.steps ?? parseTaskSteps(b['steps']);
  const rollup = opts.rollup ?? readEmbeddedRollup(b);
  const priRaw = b['priority'];
  const priTag = readTagValue(node.tags, 'priority:');
  const priNum = typeof priRaw === 'number' && Number.isInteger(priRaw) && priRaw >= 0 && priRaw <= 9
    ? priRaw
    : (/^[0-9]$/.test(priTag) ? Number(priTag) : null);
  const priority = priNum !== null ? `P${priNum}` : '';
  const summaryRaw = cleanStr(b['summary']) || leadPara(cleanStr(b['description']));
  const body = summaryRaw ? cleanDetailProse(summaryRaw) : '';
  const showBody = body && body !== title ? body : '';
  const activeForm = cleanStr(b['active_form'] ?? b['activeForm']);
  const pending = readChange(b['pending_change']);
  const submitted = readChange(b['submitted_change']);
  const channel = readNodeChannel(node);
  const threadId = stripNodeRef(b['thread_id'] ?? b['threadId']);
  const originThread = stripNodeRef(b['origin_thread_id'] ?? b['originThreadId']);
  const originMsg = stripNodeRef(b['origin_message_id'] ?? b['originMessageId']);
  const primaryThread = threadId || originThread;
  const parentId = stripNodeRef(b['parent_id']) || stripNodeRef(b['goal_id']);
  const validParent = parentId && parentId !== node.id && !/^(?:new|none)$/i.test(parentId) ? parentId : '';

  const rawAssignee = resolveWorkAssignee(b, status, { preferReviewer: false }) || cleanStr(b['owner']);
  const assignee = principalTarget(rawAssignee, opts.selfId);
  const showAssignee = assignee && (!opts.viewerKey || assignee.label.slice(1).toLowerCase() !== opts.viewerKey)
    ? assignee
    : null;
  const reviewerLabels: string[] = [];
  for (const r of cleanStrList(b['reviewers'])) {
    const p = principalTarget(r, opts.selfId);
    if (p && !reviewerLabels.includes(p.label)) reviewerLabels.push(p.label);
  }

  let banner: AgentRowDetail['banner'];
  if (blocker) {
    const rawReason = cleanStr(b['blocked_reason']) || cleanStr(b['parked_reason']);
    const text = rawReason && rawReason.length > blocker.summary.length ? rawReason : blocker.summary;
    const tone = blocker.category === 'failure' ? 'danger'
      : (blocker.category === 'dependency' ? 'info' : (blocker.category === 'parked' ? 'neutral' : 'warn'));
    banner = { tone, text: cleanDetailProse(text) };
  }

  const hasExtra = Boolean(
    banner || showBody || priority || (activeForm && activeForm !== subtitle)
    || steps.total > 0 || pending || submitted || rollup || (deps && deps.length > 0)
    || showAssignee || reviewerLabels.length > 0 || channel || primaryThread || originMsg
    || validParent || (rawSt !== status && rawSt !== 'completed' && rawSt !== 'closed'),
  );
  if (!hasExtra) return undefined;

  const fields: AgentDetailField[] = [
    { key: 'id', label: isGoal ? 'Goal' : 'Task', value: node.id, mono: true, target: { taskId: node.id } },
    { key: 'status', label: 'Status', value: STATUS_LABELS[rawSt] ?? STATUS_LABELS[status] ?? status },
  ];
  if (priority) fields.push({ key: 'priority', label: 'Priority', value: priority });
  if (activeForm) fields.push({ key: 'active', label: 'Active step', value: activeForm, mentions: true });
  else if (steps.current) fields.push({ key: 'active', label: 'Active step', value: steps.current, mentions: true });
  if (submitted) fields.push({ key: 'submitted', label: 'Submitted change', value: submitted, mono: true });
  if (pending && pending !== submitted) fields.push({ key: 'pending', label: 'Pending change', value: pending, mono: true });
  if (rollup) fields.push({ key: 'rollup', label: 'Subtasks', value: rollup.summary });
  if (deps && deps.length > 0) {
    const depText = deps.map((d) => (d.title ? `${d.id} (${d.title})` : d.id)).join(', ');
    fields.push({
      key: 'deps',
      label: 'Blocked by',
      value: depText,
      ...(deps.length === 1 ? { target: { taskId: deps[0]!.id } } : { mentions: true }),
    });
  }
  if (validParent) fields.push({ key: 'parent', label: 'Parent', value: validParent, mono: true, target: { taskId: validParent } });
  if (showAssignee) fields.push({ key: 'assignee', label: 'Assignee', value: showAssignee.label, target: showAssignee.target });
  if (reviewerLabels.length > 0) fields.push({ key: 'reviewers', label: 'Reviewers', value: reviewerLabels.join(', '), mentions: true });
  pushChatFields(fields, channel, primaryThread);

  const actions: AgentDetailAction[] = [
    { key: 'task', label: isGoal ? 'Open goal' : 'Open task', icon: isGoal ? 'target' : 'check-circle', target: { taskId: node.id } },
  ];
  pushChatActions(actions, primaryThread, channel, !primaryThread ? originMsg : '');
  if (originThread && threadId && originThread !== threadId) {
    actions.push({
      key: `origin:${originThread}`,
      label: 'Origin thread',
      icon: 'link',
      target: { threadId: originThread, ...(originMsg ? { focusId: originMsg } : {}) },
    });
  }
  if (showAssignee?.target) {
    actions.push({ key: 'assignee', label: showAssignee.label, icon: showAssignee.target.humanId ? 'user' : 'bot', target: showAssignee.target });
  }

  return {
    ...(banner ? { banner } : {}),
    ...(showBody ? { body: showBody } : {}),
    fields,
    ...(steps.items.length > 0 ? { stepsLabel: `Checklist (${steps.done}/${steps.total})`, steps: steps.items } : {}),
    ...(rollup && rollup.items.length > 0 ? { subtasksLabel: `Subtasks (${rollup.total})`, subtasks: rollup.items } : {}),
    actions,
    ...(updatedAt > 0 ? { timestampMs: updatedAt, timestampLabel: 'Updated' } : {}),
  };
}

/** Scoped actor metadata used to resolve live-row targets and incremental disclosure. */
export interface LiveActorContext {
  readonly scopeTaskId: string;
  readonly originThreadId: string;
  readonly channel: string;
  readonly activePhase: string;
  readonly activeSinceMs: number | null;
  readonly lastTurnStatus: string;
  readonly lastTurnSummary: string;
  readonly parentAgentId: string;
  readonly round: number;
  readonly attempt: number;
}

/** Extracts live turn/scope metadata from a raw actor `NodeRecord`. */
export function readLiveActorContext(node: NodeRecord | null, workingOnRef: string): LiveActorContext {
  const b = node && isRec(node.body) ? node.body : null;
  const m = b && isRec(b['meta']) ? b['meta'] : null;
  const pick = (k: string): unknown => b?.[k] ?? m?.[k];
  const scopeKind = cleanStr(pick('scope_kind')).toLowerCase();
  const scopeId = stripNodeRef(pick('scope_id'));
  const ephemTag = node ? readTagValue(node.tags, 'ephemeral_for:') : '';
  const workCand = stripNodeRef(workingOnRef);
  const scopeTaskId = [
    stripNodeRef(pick('task_id')),
    stripNodeRef(pick('goal_id')),
    (scopeKind === 'task' || scopeKind === 'goal') ? scopeId : '',
    stripNodeRef(pick('ephemeral_for')),
    stripNodeRef(ephemTag),
    workCand,
  ].find(isWorkId) ?? '';
  const originThreadId = stripNodeRef(pick('origin_thread_id') ?? pick('origin_thread'));
  const channel = cleanStr(pick('channel')) || (node ? readTagValue(node.tags, 'channel:') : '');
  const activeSinceMs = parseDetailTs(pick('active_turn_started_ms') ?? pick('active_since_ms'));
  const rawRound = pick('round');
  const rawAttempt = pick('attempt');
  return {
    scopeTaskId,
    originThreadId,
    channel,
    activePhase: cleanStr(pick('active_phase')),
    activeSinceMs,
    lastTurnStatus: cleanStr(pick('last_turn_status')),
    lastTurnSummary: cleanDetailProse(cleanStr(pick('last_turn_summary'))),
    parentAgentId: stripAgentPrincipal(cleanStr(pick('parent_agent_id'))),
    round: typeof rawRound === 'number' && Number.isFinite(rawRound) ? Math.floor(rawRound) : 1,
    attempt: typeof rawAttempt === 'number' && Number.isFinite(rawAttempt) ? Math.floor(rawAttempt) : 1,
  };
}

/** Builds structured disclosure detail for a live turn/progress row, or `undefined` when sparse. */
export function buildLiveDetail(opts: {
  readonly title: string;
  readonly subtitle: string;
  readonly activeTurn: boolean;
  readonly activeTool: string;
  readonly activeForm: string;
  readonly workingOnRef: string;
  readonly targetTitle?: string;
  readonly targetIsGoal?: boolean;
  readonly threadId: string;
  readonly focusId?: string;
  readonly streamingBody?: string;
  readonly timestampMs: number | null;
  readonly ctx: LiveActorContext;
}): AgentRowDetail | undefined {
  const { ctx, activeTurn, activeTool, activeForm, workingOnRef, threadId, focusId = '' } = opts;
  const streamText = opts.streamingBody ? cleanDetailProse(opts.streamingBody) : '';
  const body = streamText && streamText !== opts.title ? streamText : (ctx.lastTurnSummary || '');
  const taskId = ctx.scopeTaskId;
  const targetLabel = taskId
    ? (opts.targetTitle && opts.targetTitle !== taskId ? `${taskId} · ${opts.targetTitle}` : taskId)
    : workingOnRef;
  const targetNav = taskId
    ? makeWorkTarget(taskId, threadId, ctx.channel, focusId)
    : (threadId || focusId ? { ...(threadId ? { threadId } : {}), ...(focusId ? { focusId } : {}), ...(ctx.channel ? { channel: normChannelParam(ctx.channel) } : {}) } : null);
  const elapsedSinceMs = activeTurn && ctx.activeSinceMs ? ctx.activeSinceMs : null;
  const runNote = [ctx.round > 1 ? `round ${ctx.round}` : '', ctx.attempt > 1 ? `attempt ${ctx.attempt}` : ''].filter(Boolean).join(' · ');

  const hasExtra = Boolean(
    body || activeTool || ctx.activePhase || elapsedSinceMs || ctx.lastTurnStatus
    || (activeForm && activeForm !== opts.title && activeForm !== opts.subtitle)
    || (targetLabel && (opts.targetTitle || (targetLabel !== opts.title && `Working on ${targetLabel}` !== opts.title)))
    || threadId || focusId || ctx.channel || ctx.parentAgentId || runNote,
  );
  if (!hasExtra) return undefined;

  const fields: AgentDetailField[] = [];
  const turnVal = activeTurn
    ? (ctx.activePhase ? `In progress (${ctx.activePhase})` : 'In progress')
    : (ctx.lastTurnStatus ? `Last turn ${ctx.lastTurnStatus}` : '');
  if (turnVal) fields.push({ key: 'turn', label: 'Turn', value: turnVal });
  if (activeTool) fields.push({ key: 'tool', label: 'Tool', value: activeTool, mono: true });
  if (activeForm) fields.push({ key: 'activity', label: 'Activity', value: activeForm, mentions: true });
  if (targetLabel) fields.push({ key: 'target', label: 'Target', value: targetLabel, ...(targetNav ? { target: targetNav } : {}) });
  if (runNote) fields.push({ key: 'run', label: 'Run', value: runNote });
  pushChatFields(fields, ctx.channel, threadId, focusId);
  if (ctx.parentAgentId) {
    fields.push({ key: 'parent', label: 'Parent', value: `@${ctx.parentAgentId}`, target: { agentId: ctx.parentAgentId } });
  }

  const actions: AgentDetailAction[] = [];
  if (taskId) {
    actions.push({
      key: 'task',
      label: opts.targetIsGoal ? 'Open goal' : 'Open task',
      icon: opts.targetIsGoal ? 'target' : 'check-circle',
      target: { taskId },
    });
  }
  pushChatActions(actions, threadId, ctx.channel, focusId);
  if (ctx.parentAgentId) {
    actions.push({ key: 'parent', label: `@${ctx.parentAgentId}`, icon: 'bot', target: { agentId: ctx.parentAgentId } });
  }

  return {
    ...(body ? { body } : {}),
    fields,
    actions,
    ...(elapsedSinceMs ? { elapsedSinceMs } : {}),
    ...(opts.timestampMs && opts.timestampMs > 0
      ? { timestampMs: opts.timestampMs, timestampLabel: activeTurn ? 'Started' : 'Last turn' }
      : {}),
  };
}

/** Projects the optional live activity row and fallback `live-work` row for `projectAgentDetail`. */
export function buildAgentLiveRows(opts: {
  readonly state: AgentState;
  readonly activeTurn: boolean;
  readonly activeTool: string;
  readonly activeForm: string;
  readonly workingOnRef: string;
  readonly activeThreadId: string;
  readonly activeMessageId: string;
  readonly lastThreadId?: string;
  readonly lastMessageId?: string;
  readonly activeThread: AgentActiveThread | null;
  readonly streamingMsg: GraphMessage | null;
  readonly scopeTask?: { readonly isGoal?: boolean; readonly title: string; readonly threadId: string; readonly channel: string };
  readonly lastTurnMs: number | null;
  readonly lastActiveMs: number | null;
  readonly hasWork: boolean;
  readonly ctx: LiveActorContext;
}): { readonly liveActivity: AgentActivityItem | null; readonly liveWork: AgentWorkItem | null } {
  const { state, activeTurn, activeTool, activeForm, workingOnRef, activeThread, streamingMsg, scopeTask, ctx } = opts;
  const ch = scopeTask?.channel || ctx.channel;
  const chPatch = ch ? { channel: normChannelParam(ch) } : {};
  const fbThread = opts.activeThreadId || ctx.originThreadId || scopeTask?.threadId || '';
  const workTarget = makeWorkTarget(ctx.scopeTaskId, fbThread, ch);
  const liveTarget: AgentNavTarget | null = activeThread
    ? { ...activeThread.target, ...(fbThread && activeThread.target.threadId === fbThread ? chPatch : {}) }
    : (opts.activeThreadId
      ? { threadId: opts.activeThreadId, ...chPatch }
      : (opts.activeMessageId
        ? { focusId: opts.activeMessageId, ...chPatch }
        : (workTarget
          ?? (opts.lastThreadId ? { threadId: opts.lastThreadId } : null)
          ?? (opts.lastMessageId ? { focusId: opts.lastMessageId } : null))));
  const liveThreadId = activeThread?.target.threadId || fbThread || (!workTarget ? (opts.lastThreadId ?? '') : '');
  const liveFocusId = activeThread?.target.focusId || (!liveThreadId ? (opts.activeMessageId || (!workTarget ? (opts.lastMessageId ?? '') : '')) : '');
  const mkDetail = (title: string, subtitle: string, tsMs: number | null, msg?: GraphMessage) => {
    const detCh = (msg ? readMsgChannel(msg) : '') || ch;
    return buildLiveDetail({
      title, subtitle, activeTurn, activeTool, activeForm, workingOnRef,
      ...(scopeTask ? { targetTitle: scopeTask.title, ...(scopeTask.isGoal ? { targetIsGoal: true } : {}) } : {}),
      threadId: msg ? (msg.rootId || (msg.replyCount > 0 ? msg.id : '') || liveThreadId) : liveThreadId,
      focusId: msg ? msg.id : liveFocusId,
      ...(msg ? { streamingBody: msg.body } : {}),
      timestampMs: tsMs, ctx: detCh !== ctx.channel ? { ...ctx, channel: detCh } : ctx,
    });
  };
  let liveActivity: AgentActivityItem | null = null;
  const running = state === 'working' && (activeTurn || Boolean(activeTool) || Boolean(activeForm) || Boolean(workingOnRef));
  if (streamingMsg) {
    const title = cleanPreviewText(streamingMsg.body, 140) || 'Streaming response…';
    const subtitle = activeTool ? `Running ${activeTool}` : 'Turn in progress';
    const tsMs = streamingMsg.updatedAt > 0 ? streamingMsg.updatedAt : opts.lastTurnMs;
    const detail = mkDetail(title, subtitle, tsMs, streamingMsg);
    liveActivity = {
      key: 'live', kind: 'live', title, subtitle, badgeLabel: 'Live', badgeTone: 'ok',
      badgeDot: true, icon: 'terminal', timestampMs: tsMs, target: makeMessageTarget(streamingMsg),
      ...(detail ? { detail } : {}),
    };
  } else if (running) {
    const title = activeTool
      ? `Running ${activeTool}`
      : (activeForm || (workingOnRef ? `Working on ${workingOnRef}` : 'Turn in progress'));
    const subtitle = activeTool && activeForm ? activeForm
      : (activeForm && activeTurn ? 'Turn in progress'
        : (!activeTurn && ctx.lastTurnSummary ? cleanPreviewText(ctx.lastTurnSummary, 120)
          : (scopeTask && scopeTask.title !== workingOnRef ? scopeTask.title : '')));
    const tsMs = opts.lastTurnMs ?? opts.lastActiveMs;
    const detail = mkDetail(title, subtitle, tsMs);
    liveActivity = {
      key: 'live', kind: 'live', title, subtitle, badgeLabel: 'Live', badgeTone: 'ok',
      badgeDot: true, icon: 'terminal', timestampMs: tsMs, target: liveTarget,
      ...(detail ? { detail } : {}),
    };
  }
  let liveWork: AgentWorkItem | null = null;
  if (!opts.hasWork && state === 'working' && (activeForm || workingOnRef)) {
    const title = activeForm || workingOnRef;
    const subtitle = activeTool ? `Running ${activeTool}` : (activeForm && workingOnRef ? workingOnRef : '');
    const detail = mkDetail(title, subtitle, opts.lastActiveMs);
    liveWork = {
      key: 'live-work', kind: 'live-work', taskId: ctx.scopeTaskId || null, title, subtitle,
      status: 'working', badgeLabel: 'Active', badgeTone: 'ok', icon: 'terminal',
      updatedAt: opts.lastActiveMs ?? 0, target: workTarget ?? liveTarget,
      ...(detail ? { detail } : {}),
    };
  }
  return { liveActivity, liveWork };
}

/** Builds structured disclosure detail for an authored message row, or `undefined` when sparse. */
export function buildMessageDetail(
  msg: GraphMessage,
  previewTitle: string,
  messagesById: ReadonlyMap<string, GraphMessage>,
): AgentRowDetail | undefined {
  const body = cleanDetailProse(msg.body);
  const channel = readMsgChannel(msg);
  const threadId = msg.rootId || (msg.replyCount > 0 ? msg.id : '');
  const rootMsg = msg.rootId ? messagesById.get(msg.rootId) : undefined;
  const aboutTasks = visibleAboutRefs(msg).filter(isWorkId);
  const hasMentions = msg.mentions.length > 0 || body.includes('@');
  const hasAtt = msg.attachments.length > 0;
  const hasExtra = Boolean(
    (body && body !== previewTitle) || channel || threadId || msg.replyCount > 0
    || hasAtt || hasMentions || aboutTasks.length > 0,
  );
  if (!hasExtra) return undefined;

  const fields: AgentDetailField[] = [];
  pushChatFields(fields, channel, threadId, msg.id, rootMsg ? cleanPreviewText(rootMsg.body, 80) : '');
  if (msg.replyCount > 0) {
    fields.push({ key: 'replies', label: 'Replies', value: `${msg.replyCount} ${msg.replyCount === 1 ? 'reply' : 'replies'}` });
  }
  if (hasAtt) {
    const names = msg.attachments.map((a) => cleanStr(a.name)).filter(Boolean);
    fields.push({
      key: 'attachments',
      label: 'Attachments',
      value: names.length > 0 ? names.join(', ') : `${msg.attachments.length} file${msg.attachments.length === 1 ? '' : 's'}`,
    });
  }
  if (aboutTasks.length > 0) {
    fields.push({
      key: 'about',
      label: 'Related',
      value: aboutTasks.join(', '),
      ...(aboutTasks.length === 1 ? { target: { taskId: aboutTasks[0]! } } : {}),
    });
  }

  const actions: AgentDetailAction[] = [];
  pushChatActions(actions, threadId, channel, msg.id);
  for (const tid of aboutTasks.slice(0, 2)) {
    actions.push({ key: `task:${tid}`, label: tid, icon: 'check-circle', target: { taskId: tid } });
  }
  for (const m of msg.mentions.slice(0, 2)) {
    const pt = resolveProfileTarget(m);
    const key = pt ? `m:${pt.kind}:${pt.id}` : '';
    if (pt && !actions.some((a) => a.key === key)) {
      actions.push({
        key,
        label: `@${pt.id}`,
        icon: pt.kind === 'human' ? 'user' : 'bot',
        target: pt.kind === 'human' ? { humanId: pt.id } : { agentId: pt.id },
      });
    }
  }

  return {
    ...(body ? { body } : {}),
    fields,
    actions,
    ...(msg.createdAt > 0 ? { timestampMs: msg.createdAt, timestampLabel: 'Sent' } : {}),
  };
}

/** Builds structured disclosure detail for a review verdict row, or `undefined` when sparse. */
export function buildReviewDetail(opts: {
  readonly verdictLabel: string;
  readonly comment: string;
  readonly defectClass?: string;
  readonly taskId: string;
  readonly taskTitle?: string;
  readonly threadId: string;
  readonly focusId?: string;
  readonly channel?: string;
  readonly timestampMs: number | null;
}): AgentRowDetail | undefined {
  const body = cleanDetailProse(opts.comment);
  const defect = cleanStr(opts.defectClass);
  const channel = cleanStr(opts.channel);
  const { taskId, threadId, focusId = '' } = opts;
  if (!body && !defect && !taskId && !threadId && !channel) return undefined;

  const fields: AgentDetailField[] = [
    { key: 'verdict', label: 'Verdict', value: opts.verdictLabel },
  ];
  if (defect) fields.push({ key: 'defect', label: 'Defect class', value: defect.replace(/_/g, ' ') });
  if (taskId) {
    fields.push({
      key: 'task',
      label: 'Task',
      value: opts.taskTitle && opts.taskTitle !== taskId ? `${taskId} · ${opts.taskTitle}` : taskId,
      target: makeWorkTarget(taskId, threadId, channel),
    });
  }
  pushChatFields(fields, channel, threadId, focusId);
  const actions: AgentDetailAction[] = [];
  if (taskId) actions.push({ key: 'task', label: 'Open task', icon: 'check-circle', target: { taskId } });
  pushChatActions(actions, threadId, channel, focusId);
  return {
    ...(body ? { body } : {}),
    fields,
    actions,
    ...(opts.timestampMs && opts.timestampMs > 0 ? { timestampMs: opts.timestampMs, timestampLabel: 'Reviewed' } : {}),
  };
}

/** Enriches a projected `projectHumanDetail` model with canonical `taskId` targets and disclosure details. */
export function enrichHumanDetail(
  model: AgentDetailModel,
  workNodes: readonly NodeRecord[],
  edges: readonly EdgeRecord[],
  depsById: ReadonlyMap<string, readonly TaskDepRef[]>,
  messagesById: ReadonlyMap<string, GraphMessage>,
  selfId?: string,
): AgentDetailModel {
  if (model.kind !== 'ready') return model;
  const byId = new Map<string, NodeRecord>();
  for (const n of workNodes) if (!n.deleted && !byId.has(n.id)) byId.set(n.id, n);
  const rollups = indexSubtaskRollups(workNodes, edges);
  const workingOn: AgentWorkItem[] = model.workingOn.map((w) => {
    const node = w.taskId ? byId.get(w.taskId) : undefined;
    if (!node) return w;
    const prev = w.target;
    const th = prev?.threadId && prev.threadId !== node.id ? prev.threadId : '';
    const target: AgentNavTarget = {
      taskId: node.id,
      ...(th ? { threadId: th } : {}),
      ...(prev?.focusId ? { focusId: prev.focusId } : {}),
      ...(prev?.channel !== undefined && (th || prev.focusId) ? { channel: prev.channel } : {}),
    };
    const deps = depsById.get(node.id);
    const detail = buildWorkDetail({
      node,
      status: w.status,
      title: w.title,
      subtitle: w.subtitle,
      blocker: resolveNodeBlocker(node, deps, w.status),
      ...(deps ? { deps } : {}),
      rollup: rollups.get(node.id) ?? null,
      viewerKey: model.id.toLowerCase(),
      ...(selfId ? { selfId } : {}),
      updatedAt: w.updatedAt,
    });
    return { ...w, target, ...(detail ? { detail } : {}) };
  });
  const activity: AgentActivityItem[] = model.activity.map((a) => {
    if (!a.key.startsWith('msg:')) return a;
    const msg = messagesById.get(a.key.slice(4));
    if (!msg) return a;
    const detail = buildMessageDetail(msg, a.title, messagesById);
    return detail ? { ...a, detail } : a;
  });
  return { ...model, workingOn, activity };
}

/** Enriches a projected `projectRolePoolDetail` model with agent/task targets and disclosure details. */
export function enrichPoolDetail(
  model: AgentDetailModel,
  pool: RolePoolSnapshot,
  snapshot: RolePoolsSnapshot,
  activeAgents: readonly ClassifiedAgent[],
): AgentDetailModel {
  const byId = new Map(activeAgents.map((a) => [a.id, a]));
  const workingOn: AgentWorkItem[] = model.workingOn.map((w) => {
    const ag = w.key.startsWith('pool-instance:') ? byId.get(w.key.slice(14)) : undefined;
    if (!ag) return w;
    const fields: AgentDetailField[] = [
      { key: 'agent', label: 'Agent', value: `@${ag.id}`, target: { agentId: ag.id } },
      { key: 'state', label: 'State', value: ag.stateLabel },
    ];
    if (ag.model) fields.push({ key: 'model', label: 'Model', value: ag.model, mono: true });
    if (ag.activeForm) fields.push({ key: 'activity', label: 'Activity', value: ag.activeForm, mentions: true });
    const taskId = isWorkId(ag.workingOn) ? ag.workingOn.trim() : '';
    if (ag.workingOn) {
      fields.push({ key: 'target', label: 'Target', value: ag.workingOn, ...(taskId ? { target: { taskId } } : {}) });
    }
    const actions: AgentDetailAction[] = [
      { key: 'agent', label: `Open @${ag.id}`, icon: 'bot', target: { agentId: ag.id } },
    ];
    if (taskId) actions.push({ key: 'task', label: 'Open task', icon: 'check-circle', target: { taskId } });
    pushChatActions(actions, ag.activeThreadId ?? '', '', ag.activeMessageId ?? '');
    return {
      ...w,
      target: { agentId: ag.id, ...(w.target ?? {}) },
      detail: {
        fields,
        actions,
        ...(ag.lastActiveMs && ag.lastActiveMs > 0 ? { timestampMs: ag.lastActiveMs, timestampLabel: 'Last active' } : {}),
      },
    };
  });
  const lr = pool.latestRun;
  const activity: AgentActivityItem[] = model.activity.map((a) => {
    if (a.key === 'pool-circuit') {
      const reason = cleanStr(pool.pauseReason || snapshot.pauseReason);
      if (!reason && !snapshot.pausedAtMs) return a;
      return {
        ...a,
        detail: {
          ...(reason ? { banner: { tone: 'warn', text: reason } } : {}),
          fields: [{ key: 'source', label: 'Source', value: snapshot.pausedByExternalOverride ? 'External override' : 'Circuit breaker' }],
          ...(snapshot.pausedAtMs ? { timestampMs: snapshot.pausedAtMs, timestampLabel: 'Paused' } : {}),
        },
      };
    }
    if (!lr || !a.key.startsWith('pool-run:')) return a;
    const taskId = lr.scopeKind === 'task' && lr.scopeId ? lr.scopeId : '';
    const traceId = (pool.traceId || lr.traceId).trim();
    const fields: AgentDetailField[] = [{ key: 'outcome', label: 'Outcome', value: a.badgeLabel }];
    if (lr.scopeId) {
      fields.push({
        key: 'scope',
        label: lr.scopeKind === 'task' ? 'Task' : 'Thread',
        value: lr.scopeTitle && lr.scopeTitle !== lr.scopeId ? `${lr.scopeId} · ${lr.scopeTitle}` : lr.scopeId,
        target: taskId ? makeWorkTarget(taskId, lr.threadId) : { threadId: lr.threadId || lr.scopeId },
      });
    }
    if (lr.principal) fields.push({ key: 'agent', label: 'Agent', value: `@${lr.principal}`, target: { agentId: lr.principal } });
    if (lr.model) fields.push({ key: 'model', label: 'Model', value: lr.model, mono: true });
    fields.push({
      key: 'run',
      label: 'Run',
      value: [`round ${lr.round}`, `attempt ${lr.attempt}`, lr.resumed ? 'resumed' : ''].filter(Boolean).join(' · '),
    });
    if (lr.startedAtMs && lr.finishedAtMs && lr.finishedAtMs >= lr.startedAtMs) {
      fields.push({ key: 'duration', label: 'Duration', value: formatDuration(lr.finishedAtMs - lr.startedAtMs, { maxDecimals: 0 }) });
    }
    if (traceId) fields.push({ key: 'trace', label: 'Trace', value: traceId, mono: true });
    const actions: AgentDetailAction[] = [];
    if (taskId) actions.push({ key: 'task', label: 'Open task', icon: 'check-circle', target: { taskId } });
    pushChatActions(actions, lr.threadId, '');
    if (lr.principal) actions.push({ key: 'agent', label: `@${lr.principal}`, icon: 'bot', target: { agentId: lr.principal } });
    const body = cleanDetailProse(lr.summary);
    return {
      ...a,
      target: makeWorkTarget(taskId, lr.threadId),
      detail: {
        ...(body ? { body } : {}),
        fields,
        actions,
        ...(a.timestampMs ? { timestampMs: a.timestampMs, timestampLabel: lr.finishedAtMs ? 'Finished' : 'Started' } : {}),
      },
    };
  });
  return { ...model, workingOn, activity };
}

/** Per-row render input consumed by `AgentRowList.update`. */
export interface AgentRowSpec {
  readonly key: string;
  readonly kind: string;
  readonly taskId?: string | null;
  readonly title: string;
  readonly subtitle: string;
  readonly icon: IconName;
  readonly badgeLabel: string;
  readonly badgeTone: BadgeTone;
  readonly badgeDot: boolean;
  readonly timeText: string;
  readonly timeTitle: string;
  readonly target: AgentNavTarget | null;
  readonly detail?: AgentRowDetail | undefined;
}

/** Keyed disclosure-row list controller preserving DOM, focus, selection, and expanded state across SSE. */
export interface AgentRowList {
  readonly expanded: DisclosureState;
  update(specs: readonly AgentRowSpec[], nowMs: number, caps: AgentNavCaps): void;
  reset(scope?: string): void;
}

interface RowSlot {
  readonly el: ImpRow;
  readonly disc: RowDisclosureHandle;
  readonly iconEl: ImpIcon;
  readonly badgeEl: ImpBadge;
  readonly timeEl: HTMLSpanElement;
  bodyView: DisclosureBodyHandle<AgentNavTarget> | null;
  sig: string;
  spec: AgentRowSpec;
  target: AgentNavTarget | null;
}

function formatElapsed(sinceMs: number, nowMs: number): string {
  const diff = nowMs - sinceMs;
  if (!Number.isFinite(diff) || diff < 0) return '';
  return diff < 1_000 ? '<1s' : formatDuration(Math.floor(diff / 1_000) * 1_000, { maxDecimals: 0 });
}

function hasRenderableDetail(d: AgentRowDetail | undefined, caps: AgentNavCaps): boolean {
  if (!d) return false;
  if (d.banner || d.body || d.fields.length > 0 || d.elapsedSinceMs || d.timestampMs) return true;
  if ((d.steps?.length ?? 0) > 0 || (d.subtasks?.length ?? 0) > 0) return true;
  return Boolean(d.actions?.some((a) => resolveAgentRoute(a.target, caps) !== null));
}

function syncRowTooltips(rowEl: HTMLElement, title: string, subtitle: string): void {
  for (const [part, text] of [['title', title], ['subtitle', subtitle]] as const) {
    const span = rowEl.querySelector<HTMLElement>(`[data-part="${part}"]`);
    if (span && span.title !== text) span.title = text;
  }
}

/** Creates a keyed incremental-disclosure row list bound to one `.swarm-agent-panel` container. */
export function createAgentRowList(
  doc: Document,
  container: HTMLElement,
  sig: AbortSignal,
  opts: {
    readonly linkOpts: AgentLinkOptions;
    readonly onOpenTarget: (target: AgentNavTarget) => void;
    readonly idPrefix: string;
  },
): AgentRowList {
  const slots = new Map<string, RowSlot>();
  const expanded = createDisclosureState();
  let lastNowMs = Date.now();
  let lastCaps: AgentNavCaps = { tasks: false, chat: true, agents: true };

  const renderRichText = (el: HTMLElement, text: string): void => {
    if (!el.ownerDocument || !lastCaps.agents) {
      delete el.dataset['raw'];
      if (el.children.length > 0) el.replaceChildren();
      setText(el, text.replace(/\*\*|__|~~/g, ''));
      return;
    }
    const refs = lastCaps.tasks
      ? {
          resolve: (id: string) => `/?view=tasks&task=${encodeURIComponent(id)}`,
          onInspect: (id: string) => opts.onOpenTarget({ taskId: id }),
        }
      : undefined;
    setFormattedTitle(el, text, opts.linkOpts, refs);
  };

  const renderDetail = (slot: RowSlot, d: AgentRowDetail, nowMs: number, caps: AgentNavCaps): void => {
    slot.bodyView ??= createDisclosureBody<AgentNavTarget>(doc, slot.disc.body, {
      signal: sig, onNavigate: opts.onOpenTarget, renderRichText,
    });
    const richKey = `${caps.agents ? 1 : 0}${caps.tasks ? 1 : 0}`;
    const fields: DisclosureField<AgentNavTarget>[] = d.fields.map((f) => {
      const route = resolveAgentRoute(f.target, caps);
      return {
        key: f.key, label: f.label, value: f.value,
        ...(f.mono ? { mono: true } : {}),
        ...(route ? { href: route.href, target: f.target ?? null } : {}),
        ...(f.mentions ? { rich: true, richKey } : {}),
      };
    });
    if (d.elapsedSinceMs) {
      const el = formatElapsed(d.elapsedSinceMs, nowMs);
      if (el) fields.push({ key: 'elapsed', label: 'Elapsed', value: el });
    }
    if (d.timestampMs && d.timestampMs > 0) {
      fields.push({
        key: 'timestamp',
        label: d.timestampLabel || 'Time',
        value: `${formatDate(d.timestampMs)} (${formatRelativeTime(d.timestampMs, { now: nowMs, style: 'short' })})`,
      });
    }
    const actions: DisclosureAction<AgentNavTarget>[] = [];
    for (const act of d.actions ?? []) {
      const route = resolveAgentRoute(act.target, caps);
      if (route) {
        actions.push({
          key: act.key, label: act.label, icon: act.icon, href: route.href,
          target: act.target, action: `detail-${act.key.split(':')[0]}`,
        });
      }
    }
    slot.bodyView.update({
      ...(d.banner ? { banner: d.banner } : {}),
      ...(d.body ? { prose: d.body } : {}),
      fields,
      ...(d.stepsLabel ? { checklistLabel: d.stepsLabel } : {}),
      ...(d.steps ? { checklist: d.steps } : {}),
      ...(d.subtasksLabel ? { itemsLabel: d.subtasksLabel } : {}),
      ...(d.subtasks ? {
        items: d.subtasks.map((s) => {
          const route = resolveAgentRoute(s.target, caps);
          return {
            key: s.key, label: s.label,
            ...(s.meta ? { meta: s.meta } : {}),
            ...(route ? { href: route.href, target: s.target ?? null } : {}),
          };
        }),
      } : {}),
      actions,
    });
  };

  const syncSlotDisclosure = (slot: RowSlot, nowMs: number, caps: AgentNavCaps): boolean => {
    const sp = slot.spec;
    const route = resolveAgentRoute(sp.target, caps);
    const expandable = hasRenderableDetail(sp.detail, caps);
    const isOpen = expandable && expanded.isOpen(sp.key);
    if (!expandable && expanded.isOpen(sp.key)) expanded.set(sp.key, false);
    if (isOpen && sp.detail) renderDetail(slot, sp.detail, nowMs, caps);
    const openLabel = `Open ${[sp.title, sp.badgeLabel, sp.subtitle, sp.timeText].filter(Boolean).join(', ')}`;
    slot.disc.sync({
      label: sp.title,
      expandable,
      expanded: isOpen,
      href: route?.href ?? null,
      openLabel,
    });
    return expandable;
  };

  const update = (specs: readonly AgentRowSpec[], nowMs: number, caps: AgentNavCaps): void => {
    lastNowMs = nowMs;
    lastCaps = caps;
    const wanted = new Set<string>();
    const desired: HTMLElement[] = [];
    for (const sp of specs) {
      wanted.add(sp.key);
      const route = resolveAgentRoute(sp.target, caps);
      const nextSig = `${sp.kind}\0${sp.taskId ?? ''}\0${sp.target?.threadId ?? ''}\0${sp.title}\0${sp.subtitle}\0${sp.icon}\0${sp.badgeLabel}\0${sp.badgeTone}\0${sp.badgeDot ? 1 : 0}\0${sp.timeText}\0${route?.href ?? ''}`;
      let slot = slots.get(sp.key);
      if (!slot) {
        const el = doc.createElement('imp-row') as ImpRow;
        el.dataset['key'] = sp.key;
        const iconEl = makeIconEl(doc, sp.icon);
        iconEl.dataset['slot'] = 'leading';
        const trail = doc.createElement('imp-stack') as ImpStack;
        trail.direction = 'row';
        trail.gap = '2';
        trail.align = 'center';
        trail.dataset['slot'] = 'trailing';
        const badgeEl = doc.createElement('imp-badge') as ImpBadge;
        badgeEl.size = 'sm';
        const timeEl = doc.createElement('span');
        timeEl.className = 'swarm-agent-num';
        trail.append(badgeEl, timeEl);
        el.append(iconEl, trail);
        let created!: RowSlot;
        const disc = attachRowDisclosure(el, {
          doc,
          signal: sig,
          idPrefix: opts.idPrefix,
          onToggle: (nextOpen) => {
            expanded.set(created.spec.key, nextOpen);
            syncSlotDisclosure(created, lastNowMs, lastCaps);
          },
          onOpen: () => {
            if (created.target) opts.onOpenTarget(created.target);
          },
        });
        created = { el, disc, iconEl, badgeEl, timeEl, bodyView: null, sig: '', spec: sp, target: sp.target };
        slots.set(sp.key, created);
        slot = created;
      }
      slot.spec = sp;
      slot.target = route ? sp.target : null;
      if (slot.sig !== nextSig) {
        slot.sig = nextSig;
        slot.el.dataset['kind'] = sp.kind;
        if (sp.taskId) slot.el.dataset['taskId'] = sp.taskId;
        else delete slot.el.dataset['taskId'];
        if (sp.target?.threadId) slot.el.dataset['threadId'] = sp.target.threadId;
        else delete slot.el.dataset['threadId'];
        slot.el.title = sp.title;
        slot.el.subtitle = sp.subtitle;
        slot.iconEl.name = sp.icon;
        slot.badgeEl.hidden = !sp.badgeLabel;
        if (sp.badgeLabel) {
          slot.badgeEl.variant = sp.badgeDot ? 'dot' : 'soft';
          slot.badgeEl.tone = sp.badgeTone;
          slot.badgeEl.textContent = sp.badgeLabel;
        }
        slot.timeEl.hidden = !sp.timeText;
        slot.timeEl.textContent = sp.timeText;
        slot.timeEl.title = sp.timeTitle;
      }
      syncSlotDisclosure(slot, nowMs, caps);
      desired.push(slot.el);
    }
    for (const [k, slot] of slots) {
      if (!wanted.has(k)) {
        slot.disc.dispose();
        slots.delete(k);
      }
    }
    expanded.prune(wanted);
    reconcileDisclosureChildren(container, desired, doc);
    for (const sp of specs) {
      const slot = slots.get(sp.key)!;
      slot.disc.ensureOrder();
      syncRowTooltips(slot.el, sp.title, sp.subtitle);
    }
  };

  const reset = (scope?: string): void => {
    for (const slot of slots.values()) slot.disc.dispose();
    slots.clear();
    expanded.reset();
    if (scope !== undefined) expanded.reset(scope);
    container.replaceChildren();
  };

  return { expanded, update, reset };
}

const ROSTER_ROW_ACT =
  '[data-action="agent-menu"],[data-action="open-model-quota"],[data-action="jump-agent-chat"],[data-action="change-agent-model"]';

/** Callbacks dispatched by the single delegated listener set on `swarm.agents`'s `<imp-list>`. */
export interface RosterRowActionHandlers {
  readonly onMenu: (key: string, btn: HTMLElement) => void;
  readonly onQuota: (model: string) => void;
  readonly onJumpChat: (key: string) => void;
  readonly onModelChange: (key: string, sel: HTMLElement, ev: Event) => void;
}

/**
 * Binds one delegated listener set on `list` before connect so row controls intercept
 * `pointerdown`/`dblclick`/`keydown`/`click`/`imp-action`/`imp-change` prior to `<imp-list>`'s
 * own listeners, leaving `pointerup`/`pointermove`/`pointercancel` free for `attachPress`.
 */
export function bindRosterRowActions(
  list: HTMLElement,
  signal: AbortSignal,
  handlers: RosterRowActionHandlers,
): void {
  const hitAct = (ev: Event): HTMLElement | null =>
    (ev.target as Element | null)?.closest?.(ROSTER_ROW_ACT) ?? null;
  const keyFor = (el: Element): string | undefined =>
    el.closest<HTMLElement>('[data-key]')?.dataset['key'];
  list.addEventListener('pointerdown', (ev) => {
    const a = hitAct(ev)?.dataset['action'];
    if (a === 'agent-menu' || a === 'open-model-quota') ev.stopImmediatePropagation();
  }, { passive: true, signal });
  list.addEventListener('dblclick', (ev) => {
    if (hitAct(ev)) ev.stopImmediatePropagation();
  }, { signal });
  list.addEventListener('keydown', (ev) => {
    const h = hitAct(ev);
    if (!h) return;
    const a = h.dataset['action'];
    const k = ev.key;
    if (a === 'change-agent-model') {
      const open = Boolean((h as HTMLElement & { open?: boolean }).open);
      if (k === 'ArrowDown' || k === 'ArrowUp' || k === 'Enter' || k === ' ' || (k === 'Escape' && open)) {
        ev.stopImmediatePropagation();
      }
    } else if (
      a === 'agent-menu'
      && (k === 'ArrowDown' || k === 'ArrowUp')
      && !ev.defaultPrevented
      && !ev.isComposing
      && !ev.altKey && !ev.ctrlKey && !ev.metaKey && !ev.shiftKey
      && h.getAttribute('aria-expanded') !== 'true'
      && !h.hasAttribute('disabled')
      && h.getAttribute('aria-disabled') !== 'true'
    ) {
      ev.preventDefault();
      ev.stopImmediatePropagation();
      const key = keyFor(h);
      if (key) handlers.onMenu(key, h);
    } else if (k === 'Enter' || k === ' ') {
      ev.stopImmediatePropagation();
      if (a === 'jump-agent-chat' && ev.target === h) {
        ev.preventDefault();
        const key = keyFor(h);
        if (key) handlers.onJumpChat(key);
      }
    }
  }, { signal });
  list.addEventListener('click', (ev) => {
    const h = hitAct(ev);
    if (!h) return;
    ev.stopImmediatePropagation();
    const a = h.dataset['action'];
    if (a === 'open-model-quota') {
      const m = h.dataset['model'];
      if (m) handlers.onQuota(m);
      return;
    }
    const key = keyFor(h);
    if (!key) return;
    if (a === 'jump-agent-chat') handlers.onJumpChat(key);
  }, { signal });
  list.addEventListener('imp-action', (ev) => {
    const h = hitAct(ev);
    if (h?.dataset['action'] !== 'agent-menu' || ev.target !== h) return;
    ev.stopImmediatePropagation();
    const key = keyFor(h);
    if (key) handlers.onMenu(key, h);
  }, { signal });
  list.addEventListener('imp-change', (ev) => {
    const h = hitAct(ev);
    if (h?.dataset['action'] !== 'change-agent-model') return;
    ev.stopImmediatePropagation();
    const key = keyFor(h);
    if (key) handlers.onModelChange(key, h, ev);
  }, { signal });
}
