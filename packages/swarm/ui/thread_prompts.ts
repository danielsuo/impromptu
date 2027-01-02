// Lazy inline Chat Thread permission card, 90s turn-stall banner, and floating-omnibox
// bottom scroll clearance. Excluded from index.js static closure (+0 B entry JS, +0 B cold CSS).

import { mintClientOpId } from '@imp/core/dispatch.js';
import { escapeApprovalText } from '@imp/core/format.js';
import { type ImpClient, getDefaultImpClient } from '@imp/core/host/client.js';
import type { QueryResult } from '@imp/core/mount.js';
import { type ReadonlySignal, effect, signal } from '@imp/core/reactive.js';
import type { NodeRecord } from '@imp/core/state.js';
import type { WidgetContext } from '@imp/core/widgets.js';
import type { BadgeTone } from '@imp/components/badge.js';
import '@imp/components/button.js';
import type { ButtonVariant, ImpButton } from '@imp/components/button.js';
import { type ConfirmGateOptions, type ConfirmGateTone, confirmGate } from '@imp/components/confirm_gate.js';
import {
  type CanonicalDecisionData,
  type ImpDecisionCard,
  type PermissionRule,
  type PermissionScopePicker,
  type PermissionScopeSelection,
  type PermissionsUiProvider,
  buildCanonicalDecisionAction,
  isCosDraftLinkedDecision,
  observePermissionsUiProvider,
  projectCanonicalDecisionNode,
  projectLegacyDecisionNode,
} from '@imp/components/decision_card.js';
import type { ImpIcon } from '@imp/components/icon.js';
import type { ToastAction } from '@imp/components/toast.js';
import type { ActivityPreviewStore, OptimisticWake } from './activity_preview.js';
import {
  APPROVAL_SYNC_EVENT as THREAD_TOOL_ACCESS_SYNC_EVENT,
  OPEN_DECISION_EVENT,
  THREAD_PROMPTS_CSS,
  type ResolvedThreadApproval,
  applyTimerBadge,
  buildPromptMeta,
  commitPermissionRespondWithRule,
  createApprovalBar,
  displayAgentHandle,
  ensureThreadPromptsCss,
  fmtCompactSecs,
  formatApprovalTool,
  formatPromptTimer,
  makePromptIcon as makeIcon,
  matchResolvedThreadApprovals,
  syncPermissionCardActions,
  mkBtn,
  mkEl,
  openApprovalTarget,
  outcomeFromAction,
  resolvePermissionScopeRule,
  setBtnBusy,
  syncBriefApprovalBadge,
  syncCommandExpand,
  syncPromptCardHeader,
  syncResolvedApprovalCards,
} from './approval_bar.js';
import {
  cancelDecisionConfirm,
  chOf,
  emitDocEvent,
  inboxKindOf,
  isChatPermissionInbox,
  isCosTask,
  isFlywheelTask,
  isStandingLeadActor,
  pendingDecisionFocus,
  withStoreParam as withStore,
} from './brief_sources.js';
import { type AnyUiState, type SwarmSharedBus, enqueueSwarmMessage, queryNodes } from './bus.js';
import { isSwarmAuthBlocked, swarmFetch } from './channel_mute.js';
import type { GraphMessage } from './graph.js';
import { isAbortError } from './history_cache.js';
import type { ActiveTurnRef, ThreadActivity, ThreadWaiting } from './message_status.js';
import { isSwarmOutboxState } from './outbox.js';
import { cleanStr as str, isRec, parseDetailTs, readTagValue as tagVal, setText, stripNodeRef as stripNode } from './task_blocker.js';
import type { StoreRawNode } from './swarm_aux.js';

export { THREAD_PROMPTS_CSS, formatPromptTimer };

const DEFAULT_TURN_STALL_MS = 90_000;
const TURN_STALL_EVENT = 'imp-turn-stall';
const THREAD_INBOX_QUERY_LIMIT = 100;
const THREAD_HISTORY_QUERY_LIMIT = 25;

const JSON_CT = 'application/json';
const JSON_HEADERS = Object.freeze({ accept: JSON_CT, 'content-type': JSON_CT });
const TERMINAL_STATUSES = new Set('responded approved denied resolved cancelled canceled expired dropped consumed'.split(' '));
const CMD_PREVIEW_KEYS = 'command cmd CommandLine command_line commandLine script shell_command'.split(' ');
const TARGET_PREVIEW_KEYS = 'path file_path url target query'.split(' ');

export interface ThreadPromptConfirm {
  readonly title: string;
  readonly description: string;
  readonly confirmLabel: string;
  readonly tone: ConfirmGateTone;
  readonly reversibility: 'one-way' | 'two-way';
}

export interface ThreadPromptAction {
  readonly key: string;
  readonly actionAttr: string;
  readonly optionId: string;
  readonly label: string;
  readonly pendingLabel: string;
  readonly variant: ButtonVariant;
  readonly title?: string;
  readonly door?: 'one_way' | 'two_way';
  readonly confirm?: ThreadPromptConfirm;
  readonly body: Readonly<Record<string, unknown>>;
}

export interface ThreadPermissionPrompt {
  readonly id: string;
  readonly version: number;
  readonly kind: 'approval' | 'decision';
  readonly protocol: 'decision' | 'tool_access';
  readonly agent: string;
  readonly agentHandle: string;
  readonly sessionId: string | null;
  readonly turnId: string | null;
  readonly threadId?: string | null;
  readonly channel?: string | null;
  readonly workspace?: string | null;
  readonly tool: string | null;
  readonly command: string;
  readonly rawCommand?: string;
  readonly multiline?: boolean;
  readonly meta: string;
  readonly heading: string;
  readonly createdMs: number | null;
  readonly deadlineMs: number | null;
  readonly resumable?: boolean;
  readonly paused?: boolean;
  readonly liveUntilMs?: number | null;
  readonly matchReason: 'thread' | 'standing_lead';
  readonly actions: readonly ThreadPromptAction[];
}

export interface ThreadPromptTimer {
  readonly text: string;
  readonly mode: 'countdown' | 'expired' | 'elapsed' | 'waiting' | 'live' | 'paused' | 'resuming';
  readonly tone: BadgeTone;
}

export interface ThreadActivitySnapshot {
  readonly rootId: string;
  readonly activity: ThreadActivity | undefined;
  readonly turns: readonly ActiveTurnRef[] | undefined;
  readonly waiting: ThreadWaiting | undefined;
  readonly waitingByMessage: ReadonlyMap<string, ThreadWaiting>;
  readonly optimistic: readonly OptimisticWake[];
}

export interface TurnStallSignal {
  readonly threadId: string;
  readonly agentId: string;
  readonly sessionId: string | null;
  readonly turnId: string | null;
  readonly sinceMs: number;
  readonly receivedAtMs: number;
  readonly reason: string;
}

export interface ThreadTurnStall {
  readonly key: string;
  readonly actorId: string;
  readonly handle: string;
  readonly sessionId: string | null;
  readonly turnId: string | null;
  readonly lastProgressMs: number;
  readonly quietMs: number;
  readonly explicit: boolean;
  readonly reason: string;
}

export interface MatchThreadPromptsInput {
  readonly nodes: readonly NodeRecord[];
  readonly rootId: string;
  readonly threadChannel?: string | undefined;
  readonly messagesById?: ReadonlyMap<string, Pick<GraphMessage, 'id' | 'rootId' | 'replyTo'>> | undefined;
  readonly tasks?: readonly NodeRecord[] | undefined;
  readonly actors?: readonly NodeRecord[] | undefined;
  readonly activity?: ThreadActivitySnapshot | null | undefined;
  readonly resolvedVersions?: ReadonlyMap<string, number> | undefined;
}

export interface ResolveTurnStallInput {
  readonly rootId: string;
  readonly nowMs: number;
  readonly stallAfterMs?: number | undefined;
  readonly activity?: ThreadActivitySnapshot | null | undefined;
  readonly actors?: readonly NodeRecord[] | undefined;
  readonly replies?: readonly Pick<GraphMessage, 'author' | 'authorKind' | 'createdAt' | 'updatedAt'>[] | undefined;
  readonly getTraceUpdatedAt?: ((agentId: string) => { readonly updatedAt: number; readonly done: boolean } | undefined) | undefined;
  readonly observedProgressMs?: ReadonlyMap<string, number> | undefined;
  readonly stallSignal?: TurnStallSignal | null | undefined;
  readonly pendingPrompts?: readonly ThreadPermissionPrompt[] | undefined;
}

export interface ResolveTurnStallResult {
  readonly stall: ThreadTurnStall | null;
  readonly nextCheckMs: number | null;
}

export type PromptRespondOutcome =
  | { readonly ok: true; readonly status: number }
  | { readonly ok: false; readonly status: number; readonly alreadyTerminal: boolean; readonly error: string };

export type CancelTurnOutcome =
  | { readonly ok: true; readonly mode: 'turn_cancel' | 'stop' }
  | { readonly ok: false; readonly error: string };

export type RetryTurnOutcome =
  | { readonly ok: true }
  | { readonly ok: false; readonly error: string; readonly cancelledMode?: 'turn_cancel' | 'stop' | undefined };

export interface ThreadPromptsViewModel {
  readonly open: boolean;
  readonly missing: boolean;
  readonly hydrating: boolean;
  readonly rootId: string;
  readonly rootChannel: string;
  readonly selfId: string;
  readonly replies: readonly GraphMessage[];
  readonly messagesById: ReadonlyMap<string, GraphMessage>;
}

export interface BindThreadPromptsOptions {
  readonly doc: Document;
  readonly ctx: WidgetContext;
  readonly bus: SwarmSharedBus;
  readonly feed: HTMLElement;
  readonly client?: ImpClient | undefined;
  readonly fetchFn?: typeof fetch | undefined;
  readonly getStoreId: () => string;
  readonly now: () => number;
  readonly stallAfterMs?: number | undefined;
  readonly previewStore: ActivityPreviewStore;
  readonly actorsQuery: ReadonlySignal<QueryResult<NodeRecord>>;
  readonly taskQuery: ReadonlySignal<QueryResult<NodeRecord>>;
  readonly threadIdSig: ReadonlySignal<string>;
  readonly viewModel: ReadonlySignal<ThreadPromptsViewModel>;
  readonly preserveBottom: (mutate: () => boolean) => void;
  readonly onChange?: (() => void) | undefined;
  readonly confirm?: ((opts: ConfirmGateOptions) => Promise<boolean>) | undefined;
}

export interface ThreadPromptsController {
  readonly el: HTMLElement;
  setActivity(snapshot: ThreadActivitySnapshot | null): void;
  clear(): void;
}

type Rec = Readonly<Record<string, unknown>>;

const isArr = Array.isArray, trunc = Math.trunc, max = Math.max;
const isFin = (v: unknown): v is number => typeof v === 'number' && Number.isFinite(v);
const low = (v: unknown): string => str(v).toLowerCase();
const pick = (r: Rec | null | undefined, ...ks: string[]): string => {
  if (r) for (const k of ks) { const s = str(r[k]); if (s) return s; }
  return '';
};
const pickTs = (r: Rec | null | undefined, ...ks: string[]): number | null => {
  if (r) for (const k of ks) { const t = parseEpochMs(r[k]); if (t !== null) return t; }
  return null;
};
const bareHandle = (raw: string): string => raw.trim().replace(/^@+/, '').replace(/^agent:/i, '').toLowerCase();
const canonAgentId = (raw: string): string => {
  const s = raw.trim().replace(/^@+/, '');
  return !s ? 'agent:lead' : (s.includes(':') ? s : `agent:${s}`);
};
const errText = (err: unknown, aborted: boolean | undefined, fb: string): string =>
  isAbortError(err) || aborted ? 'Cancelled' : (err instanceof Error && err.message.trim()) || fb;

/** Normalizes an epoch-ms, epoch-second, or ISO-8601 timestamp into positive epoch ms. */
function parseEpochMs(raw: unknown): number | null {
  const s = str(raw);
  const v = /^\d+(?:\.\d+)?$/.test(s) ? Number(s) : raw;
  const p = parseDetailTs(v);
  return p === null ? null : trunc(isFin(v) && p < 1e11 ? p * 1000 : p);
}

/** Formats the visible inline turn-stall banner copy (keeps `< 120s` in seconds, e.g. `90s`). */
export function formatStallMessage(stall: Pick<ThreadTurnStall, 'handle' | 'quietMs'>): string {
  return `${escapeApprovalText(stall.handle)} has been quiet for ${fmtCompactSecs(stall.quietMs / 1000, 120)} — still waiting or stuck`;
}

/** Mirrors `decision_commit.ts` quorum/command-policy guard so single-tap never bypasses policy. */
export function hasQuorumOrCommandPolicy(body: Rec): boolean {
  const rule = low(body['rule']), q = body['quorum_count'] ?? body['required_approvals'];
  const cands = body['candidate_approvers'] ?? body['approvers'];
  return Boolean(
    pick(body, 'command_id', 'proposed_by', 'proposed_controller')
    || body['approval_policy'] != null
    || (rule && rule !== 'first')
    || (isFin(q) && q > 1)
    || (isArr(cands) && cands.length),
  );
}

function isUnresolvedInboxNode(body: Rec, tags: readonly string[]): boolean {
  if (tags.some((t) => { const l = t.toLowerCase(); return l.startsWith('status:') && TERMINAL_STATUSES.has(l.slice(7).trim()); })) return false;
  const st = (str(body['status']) || tagVal(tags, 'status:') || 'pending').toLowerCase(), ds = low(body['decision_status']);
  return (st === 'pending' || st === 'open') && (!ds || ds === 'open' || ds === 'clarifying');
}

function toStoreRaw(n: NodeRecord): StoreRawNode | null {
  if (!n || n.deleted === true || !isRec(n.body) || !isArr(n.tags)) return null;
  const e = n as unknown as { readonly outEdges?: StoreRawNode['outEdges']; readonly inEdges?: StoreRawNode['inEdges'] };
  return {
    id: n.id, owner: typeof n.owner === 'string' ? n.owner : '', tags: n.tags, body: n.body,
    version: isFin(n.version) ? n.version : 0, updated_at: isFin(n.updated_at) ? n.updated_at : 0,
    outEdges: isArr(e.outEdges) ? e.outEdges : [], inEdges: isArr(e.inEdges) ? e.inEdges : [],
  };
}

function isMessageInThread(
  msgId: string,
  rootId: string,
  messagesById?: ReadonlyMap<string, Pick<GraphMessage, 'id' | 'rootId' | 'replyTo'>>,
): boolean {
  if (!msgId || !rootId) return false;
  if (msgId === rootId) return true;
  const m = messagesById?.get(msgId);
  return Boolean(m && (m.rootId ?? m.replyTo ?? m.id) === rootId);
}

const readActorMeta = (a: NodeRecord): Rec | null =>
  a && a.deleted !== true && isRec(a.body) && isRec(a.body['meta']) ? a.body['meta'] : null;

const actorHandleOf = (a: NodeRecord): string =>
  bareHandle(pick(isRec(a.body) ? a.body : null, 'principal', 'handle') || a.id);

function actorActiveInThread(
  actor: NodeRecord,
  rootId: string,
  messagesById?: ReadonlyMap<string, Pick<GraphMessage, 'id' | 'rootId' | 'replyTo'>>,
): boolean {
  const m = readActorMeta(actor);
  if (!m) return false;
  const b = actor.body as Rec;
  if (m['active_turn'] !== true && low(b['status']) !== 'waiting_interaction' && low(m['active_phase']) !== 'waiting') return false;
  const at = stripNode(str(m['active_thread']));
  if (at) return at === rootId;
  const ns = isArr(m['active_nodes']) ? m['active_nodes'] : [];
  return [m['active_node'], ...ns].some((r) => isMessageInThread(stripNode(str(r)), rootId, messagesById));
}

type LeadThreadPresence = readonly [Set<string>, Set<string>, Set<string>, Set<string>];

function collectLeadPresence(
  rootId: string,
  actors: readonly NodeRecord[] | undefined,
  activity: ThreadActivitySnapshot | null | undefined,
  messagesById: ReadonlyMap<string, Pick<GraphMessage, 'id' | 'rootId' | 'replyTo'>> | undefined,
): LeadThreadPresence {
  const ah = new Set<string>(), as = new Set<string>(), os = new Set<string>(), oh = new Set<string>();
  const addLead = (raw: string): void => { if (isStandingLeadActor(raw)) ah.add(bareHandle(raw)); };
  if (activity?.rootId === rootId) {
    for (const a of activity.activity?.agents ?? []) addLead(a);
    for (const t of activity.turns ?? []) { addLead(t.handle); addLead(t.actorId); }
    if (activity.waiting) addLead(activity.waiting.agent);
    for (const [mid, w] of activity.waitingByMessage) if (isMessageInThread(mid, rootId, messagesById)) addLead(w.agent);
    for (const ow of activity.optimistic) if (ow.rootId === rootId) addLead(ow.handle);
  }
  for (const actor of actors ?? []) {
    const m = readActorMeta(actor);
    if (!m) continue;
    const h = actorHandleOf(actor), sid = str(m['session_id']), at = stripNode(str(m['active_thread']));
    if (actorActiveInThread(actor, rootId, messagesById)) {
      if (isStandingLeadActor(h)) { ah.add(h); if (sid) as.add(sid); }
    } else if (m['active_turn'] === true && at && at !== rootId) {
      if (sid) os.add(sid);
      if (isStandingLeadActor(h)) oh.add(h);
    } else if (sid && ah.has(h) && !at) as.add(sid);
  }
  return [ah, as, os, oh];
}

const joinStrList = (v: unknown): string =>
  isArr(v) ? v.map(str).filter(Boolean).join(' ') : str(v);

function extractCommandPreview(body: Rec, payload: Rec | null): string {
  const direct = joinStrList(body['command']);
  if (direct) return direct;
  const pv = payload?.['input_preview'];
  if (str(pv)) return str(pv);
  if (isRec(pv)) {
    for (const k of CMD_PREVIEW_KEYS) { const s = joinStrList(pv[k]); if (s) return s; }
    const prog = pick(pv, 'program', 'executable'), args = joinStrList(pv['args']);
    if (prog) return args ? `${prog} ${args}` : prog;
    const tgt = pick(pv, ...TARGET_PREVIEW_KEYS) || args;
    if (tgt) return tgt;
  }
  return pick(body, 'domain', 'target');
}

const PERM_SPECS: readonly (readonly [string, readonly string[], string, string, string, ButtonVariant, boolean])[] = [
  ['allow_once', ['allow_once', 'allow', 'approve'], 'allow-once', 'Allow', 'Allowing…', 'primary', true],
  ['allow_session', ['allow_session', 'always_allow'], 'allow-session', 'Allow session', 'Allowing…', 'secondary', false],
  ['deny', ['deny', 'reject', 'decline'], 'deny', 'Deny', 'Denying…', 'secondary', true],
];

function buildDecisionActions(dec: CanonicalDecisionData, version: number, isPermission: boolean, isCanon: boolean): ThreadPromptAction[] {
  const ver = version > 0 ? version : undefined;
  const pg = dec.policy_grant ?? null;
  const mk = (opt: CanonicalDecisionData['options'][number], actionAttr: string, label: string, pendingLabel: string, variant: ButtonVariant, gate: boolean): ThreadPromptAction => {
    const spec = buildCanonicalDecisionAction(dec, { kind: 'choose', option: opt }, ver);
    const title = str(opt.summary);
    const door = spec.door === 'one_way' ? 'one_way' : 'two_way';
    let confirm: ThreadPromptConfirm | undefined;
    if (gate && (door === 'one_way' || spec.confirm || (pg && pg.option_id === opt.id))) {
      const base = spec.confirm?.message || dec.context || 'Cannot be undone.';
      const hasPg = pg && (!pg.option_id || pg.option_id === opt.id);
      const extra = hasPg
        ? ` Origin: ${pg.origin_message_id}.${pg.reason ? ` Reason: ${pg.reason}` : ''}${spec.confirm ? '' : ` Task: ${pg.task_id}. Roots: ${pg.roots.join(', ')}.`}`
        : '';
      confirm = {
        title: spec.confirm?.title || `Confirm: ${opt.label || opt.id}`,
        description: `${base}${extra}`,
        confirmLabel: spec.confirm?.confirm_label || 'Confirm',
        tone: hasPg ? 'danger' : 'warn',
        reversibility: 'one-way',
      };
    }
    return { key: opt.id, actionAttr, optionId: opt.id, label, pendingLabel, variant, door, ...(title ? { title } : {}), ...(confirm ? { confirm } : {}), body: spec.body! };
  };
  if (isPermission && !pg) {
    const out: ThreadPromptAction[] = [];
    for (const [, ids, attr, label, pend, variant] of PERM_SPECS) {
      let hit: CanonicalDecisionData['options'][number] | undefined;
      for (const id of ids) if ((hit = dec.options.find((o) => o.id === id))) break;
      if (hit) out.push(mk(hit, attr, label, pend, variant, false));
    }
    if (out.length) return out;
  }
  const out = dec.options.slice(0, 6).map((opt, idx) => {
    const isDeny = PERM_SPECS[2]![1].includes(opt.id);
    const isRecOpt = dec.recommended_option_id ? opt.id === dec.recommended_option_id : idx === 0 && !isDeny;
    return mk(opt, `choose-${opt.id}`, escapeApprovalText(opt.label || opt.id), 'Sending…', isDeny ? 'danger' : (isRecOpt ? 'primary' : 'secondary'), true);
  });
  if (!isPermission && isCanon) {
    out.push({
      key: '\0cancel',
      actionAttr: 'cancel-decision',
      optionId: '',
      label: 'Cancel',
      pendingLabel: 'Cancelling…',
      variant: 'ghost',
      door: 'two_way',
      confirm: cancelDecisionConfirm(dec.headline),
      body: { action: 'cancel', reason: 'cancelled from chat', ...(ver !== undefined ? { expected_version: ver } : {}) },
    });
  }
  return out;
}

function buildToolAccessActions(body: Rec, version: number): ThreadPromptAction[] {
  const raw = isArr(body['choices']) ? body['choices'] : (isArr(body['options']) ? body['options'] : []);
  const choices = raw.map((e) => low(isRec(e) ? e['id'] : e)).filter(Boolean);
  const ver = version > 0 ? { expected_version: version } : {};
  const out: ThreadPromptAction[] = [];
  for (const [id, , actionAttr, label, pendingLabel, variant, fb] of PERM_SPECS) {
    if (choices.length ? choices.includes(id) : fb) {
      out.push({
        key: id, actionAttr, optionId: id, label, pendingLabel, variant,
        ...(id === 'allow_session' ? { title: 'Allow for the rest of this session.' } : {}),
        body: { decision: id, ...ver },
      });
    }
  }
  return out;
}

function extractDeadlineMs(body: Rec, createdMs: number | null): number | null {
  const ts = pickTs(body, 'deadline_ms', 'expires_at_ms', 'expires_at', 'timeout_at_ms', 'timeout_at');
  if (ts !== null) return ts;
  const t = body['timeout_ms'];
  return createdMs !== null && isFin(t) && t > 0 ? createdMs + trunc(t) : null;
}

export type DecisionFallbackRoute =
  | { readonly view: 'flywheel'; readonly focus: string }
  | { readonly view: 'tasks'; readonly task: string }
  | { readonly view: 'brief'; readonly item: string };

const isFwCh = (c: string): boolean => c === 'imp::flywheel' || c === 'flywheel';
const isFwRef = (id: string, tr: string, raw?: StoreRawNode): boolean =>
  id.startsWith('inbox_decision_fw_') || tr.startsWith('flywheel_binding:') || tr.startsWith('lane:') || Boolean(raw && isFlywheelTask(raw));
const readLinks = (b: Rec, m: Rec | null) => [
  stripNode(b['target_ref']),
  stripNode(str(b['task_id']) || m?.['task_id']),
  stripNode(pick(b, 'thread_id', 'origin_thread_id') || str(m?.['thread_id']) || b['discussion_thread_id']),
  stripNode(str(b['origin_message_id']) || m?.['message_id']),
] as const;

/** Returns an owning-view route when a linked decision is excluded from inline Chat rendering, else `null`. */
export function resolveDecisionFallbackRoute(
  decisionId: string,
  node?: NodeRecord | null,
  msgChannel?: string,
): DecisionFallbackRoute | null {
  const id = stripNode(decisionId);
  if (!id) return null;
  if (isFwRef(id, '') || isFwCh(low(msgChannel))) return { view: 'flywheel', focus: id };
  const raw = node ? toStoreRaw(node) : null;
  if (!raw) return null;
  const b = raw.body, m = isRec(b['metadata']) ? b['metadata'] : null;
  const [tr, taskId, th, msg] = readLinks(b, m), hasTh = Boolean(th || msg);
  if (isFwRef(id, tr, raw) || isFwCh(low(chOf(raw)))) return { view: 'flywheel', focus: id };
  const ik = inboxKindOf(raw);
  if (!hasQuorumOrCommandPolicy(b) && !isCosDraftLinkedDecision(raw) && !isCosTask(raw)
    && !tr.startsWith('cos:') && (!taskId || hasTh)
    && isChatPermissionInbox(raw, ik === 'decision_request' ? 'decision' : 'approval', hasTh, hasTh)) {
    return null;
  }
  return taskId ? { view: 'tasks', task: taskId } : { view: 'brief', item: `decision:inbox:${id}` };
}

const emitResolved = (doc: Document | undefined, id: string, storeId: string | undefined, source: string): void =>
  emitDocEvent(doc, THREAD_TOOL_ACCESS_SYNC_EVENT, { kind: 'resolved', id, ...(storeId ? { storeId } : {}), source });
const askConfirm = (spec: ThreadPromptConfirm, doc?: Document, signal?: AbortSignal, fn = confirmGate): Promise<boolean> =>
  fn({ ...spec, ...(signal ? { signal } : {}), ...(doc?.body ? { host: doc.body } : {}) });

/** Resolves the actionable `6s` toast button for a `409` `E_LINKED_DECISION_OPEN` wait clear. */
export function buildLinkedDecisionAction(o: {
  readonly det: { readonly decisionId: string; readonly nodeId: string; readonly storeId?: string };
  readonly doc?: Document | undefined;
  readonly signal?: AbortSignal | undefined;
  readonly alive: () => boolean;
  readonly confirm?: ((opts: ConfirmGateOptions) => Promise<boolean>) | undefined;
  readonly runCancel: () => Promise<boolean>;
  readonly node?: unknown;
  readonly channel?: string | undefined;
  readonly threadId?: string | undefined;
  readonly isThread?: boolean | undefined;
  readonly dispatch?: ((cmd: string, args: Record<string, unknown>) => unknown) | undefined;
  readonly openThread?: ((tid: string) => void) | undefined;
}): ToastAction {
  const { det, doc, signal: sig, dispatch: disp } = o;
  if (disp || o.openThread) {
    const rt = resolveDecisionFallbackRoute(det.decisionId, o.node as NodeRecord | null, o.channel);
    const nav = (a: Record<string, unknown>) => { void Promise.resolve(disp!('workbench.navigate', a)).catch(() => {}); };
    if (rt) {
      if (disp && doc?.querySelector?.(`button[data-slot-id="${rt.view}"]:not([hidden]):not([disabled])`)) {
        return { label: 'Open', onAction: () => nav(rt) };
      }
    } else if (!o.isThread && (!doc || pendingDecisionFocus(doc, det.storeId)?.decisionId === det.decisionId)) {
      const tid = o.threadId || det.nodeId;
      if (o.openThread) o.openThread(tid);
      else if (disp && tid) nav({ view: 'chat', thread: tid });
    }
  }
  const spec = cancelDecisionConfirm();
  return {
    label: spec.confirmLabel,
    onAction: async () => {
      if (!(await askConfirm(spec, doc, sig, o.confirm)) || !o.alive() || sig?.aborted || !(await o.runCancel()) || !doc) return;
      pendingDecisionFocus(doc, det.storeId, det.decisionId);
      emitResolved(doc, det.decisionId, det.storeId, 'swarm.waiting');
    },
  };
}

function matchPrompts(input: MatchThreadPromptsInput, anyThread: boolean): ThreadPermissionPrompt[] {
  const rootId = input.rootId.trim();
  if ((!anyThread && !rootId) || input.nodes.length === 0) return [];
  const threadCh = str(input.threadChannel).toLowerCase();
  const taskById = new Map<string, StoreRawNode>();
  for (const t of input.tasks ?? []) {
    const raw = toStoreRaw(t);
    if (raw) taskById.set(raw.id, raw);
  }
  let presence: LeadThreadPresence | null = null;
  const out: ThreadPermissionPrompt[] = [];

  for (const node of input.nodes) {
    const raw = toStoreRaw(node);
    if (!raw || !raw.tags.includes('inbox')) continue;
    const b = raw.body;
    if (b['body_truncated'] === true) continue;
    if (!isUnresolvedInboxNode(b, raw.tags)) continue;
    const resVer = input.resolvedVersions?.get(raw.id);
    if (resVer !== undefined && raw.version <= resVer) continue;
    if (hasQuorumOrCommandPolicy(b) || isCosDraftLinkedDecision(raw)) continue;

    const m = isRec(b['metadata']) ? b['metadata'] : null;
    const [tr, taskId, nodeThreadId, originMsgId] = readLinks(b, m);
    if (isFwRef(raw.id, tr, raw) || tr.startsWith('cos:') || isCosTask(raw)) continue;

    const ik = inboxKindOf(raw);
    const isDecReq = ik === 'decision_request';
    const isToolReq = ik === 'tool_access_request' || ik === 'agent_permission';
    if (!isDecReq && !isToolReq) continue;
    const isPermission = isToolReq || low(b['blocked_kind']) === 'tool_access_request';
    const hasExplicitThread = Boolean(nodeThreadId || str(b['origin_message_id']));
    if (anyThread && !isPermission && !hasExplicitThread) continue;

    const tm = nodeThreadId ? input.messagesById?.get(nodeThreadId) : undefined;
    const om = !nodeThreadId && originMsgId ? input.messagesById?.get(originMsgId) : undefined;
    const resolvedThreadId = (tm ? (tm.rootId ?? tm.replyTo ?? tm.id) : nodeThreadId)
      || (om ? (om.rootId ?? om.replyTo ?? om.id) : originMsgId)
      || null;
    const threadLinked = anyThread
      ? Boolean(resolvedThreadId)
      : (nodeThreadId ? isMessageInThread(nodeThreadId, rootId, input.messagesById) : Boolean(originMsgId && isMessageInThread(originMsgId, rootId, input.messagesById)));
    if (!anyThread && (nodeThreadId || originMsgId) && !threadLinked) continue;

    if (taskId) {
      if (!threadLinked) continue;
      const tn = taskById.get(taskId);
      if (tn) {
        const tThread = stripNode(pick(tn.body, 'origin_thread_id', 'thread_id'));
        if (isFlywheelTask(tn) || isCosTask(tn) || (!anyThread && tThread && tThread !== rootId)) continue;
      }
    }

    if (!isChatPermissionInbox(raw, isDecReq ? 'decision' : 'approval', threadLinked, threadLinked)) continue;

    const actorRaw = str(b['agent_id']) || str(m?.['agent_id']) || pick(b, 'requested_by', 'requester', 'principal') || raw.owner;
    const sessionId = str(b['session_id']) || str(m?.['session_id']) || null;
    const turnId = str(b['turn_id']) || str(m?.['turn_id']) || null;
    const rawHandle = bareHandle(actorRaw) || 'agent';
    const handle = displayAgentHandle(rawHandle, b, m);
    const ch = low(chOf(raw));

    if (!threadLinked) {
      if (!isPermission || taskId || !isStandingLeadActor(actorRaw)) continue;
      if (!anyThread) {
        if (ch && threadCh && ch !== threadCh) continue;
        const [ah, as, os, oh] = (presence ??= collectLeadPresence(rootId, input.actors, input.activity, input.messagesById));
        if (sessionId && os.has(sessionId)) continue;
        if (!(sessionId && as.has(sessionId)) && !ah.has(rawHandle) && !ah.has(handle) && !(ah.has('lead') && !oh.has(rawHandle))) continue;
      }
    }

    let actions: ThreadPromptAction[];
    let dec: CanonicalDecisionData | undefined;
    if (isDecReq) {
      const canon = projectCanonicalDecisionNode(raw);
      dec = canon ?? projectLegacyDecisionNode(raw);
      if (!dec) continue;
      actions = buildDecisionActions(dec, raw.version, isPermission, Boolean(canon));
    } else {
      actions = buildToolAccessActions(b, raw.version);
    }
    if (!actions.length) continue;

    const payload = isRec(b['payload']) ? b['payload'] : null;
    const tool = str(payload?.['tool_name']) || pick(b, 'tool', 'tool_name', 'action') || null;
    const scope = str(payload?.['scope']) || str(b['scope']);
    const headline = dec?.headline || pick(b, 'title', 'prompt') || tool || 'Permission request';
    const extracted = isPermission ? extractCommandPreview(b, payload) : '';
    const rawCmd = isPermission ? (extracted || tool || headline) : headline;
    const createdMs = pickTs(b, 'created_at_ms', 'created_at', 'updated_at_ms') ?? parseEpochMs(raw.updated_at);
    const safeAgent = escapeApprovalText(handle);
    const resumable = b['resumable'] === true;
    const workspace = str(m?.['workspace']) || str(b['workspace']) || str(payload?.['cwd']) || null;
    out.push({
      id: raw.id, version: raw.version,
      kind: isPermission ? 'approval' : 'decision',
      protocol: isDecReq ? 'decision' : 'tool_access',
      agent: safeAgent, agentHandle: handle, sessionId, turnId,
      threadId: resolvedThreadId, channel: ch || null,
      ...(workspace ? { workspace } : {}),
      tool,
      command: escapeApprovalText(rawCmd),
      ...(isPermission ? { rawCommand: extracted } : {}),
      ...(/[\r\n]/.test(rawCmd) ? { multiline: true } : {}),
      meta: buildPromptMeta(isPermission, tool, scope, rawCmd, headline, b, payload, dec?.context),
      heading: isPermission ? `${safeAgent} · ${formatApprovalTool(tool)}` : `${safeAgent} needs a decision:`,
      createdMs, deadlineMs: resumable ? null : extractDeadlineMs(b, createdMs),
      ...(resumable ? { resumable, paused: low(b['delivery_mode']) === 'paused', liveUntilMs: pickTs(b, 'live_until_ms') } : {}),
      matchReason: threadLinked ? 'thread' : 'standing_lead',
      actions,
    });
  }

  out.sort((a, b) => (a.createdMs ?? 0) - (b.createdMs ?? 0) || a.id.localeCompare(b.id));
  return out;
}

/**
 * Selects unresolved inline permission / decision prompts scoped to the open Chat thread:
 * (a) explicitly linked to `rootId`, or (b) unbound standing `lead`/`lead-*` permission
 * prompts (no `task_id`, no `thread_id`) while a matching standing lead is active/waiting here.
 */
export const matchThreadPermissionPrompts = (input: MatchThreadPromptsInput): ThreadPermissionPrompt[] =>
  matchPrompts(input, false);

/** Selects all unresolved Chat-eligible permission approvals and thread-linked decisions across threads for the feed bar and badges. */
export const matchPendingChatApprovals = (
  input: Pick<MatchThreadPromptsInput, 'nodes' | 'messagesById' | 'tasks' | 'resolvedVersions'>,
): ThreadPermissionPrompt[] => matchPrompts({ ...input, rootId: '' }, true);

/** Parses an `imp-turn-stall` CustomEvent detail into a normalized signal or clear marker. */
export function parseTurnStallEvent(
  detail: unknown,
  nowMs: number,
): { readonly clear: true; readonly threadId: string; readonly agentId: string } | { readonly clear: false; readonly signal: TurnStallSignal } | null {
  if (!isRec(detail)) return null;
  const threadId = stripNode(pick(detail, 'threadId', 'thread_id'));
  const agentId = pick(detail, 'agentId', 'agent_id', 'actorId', 'actor_id');
  if (!threadId && !agentId) return null;
  if (detail['stalled'] === false) return { clear: true, threadId, agentId };
  const quietRaw = detail['quietMs'] ?? detail['quiet_ms'];
  const quietMs = isFin(quietRaw) && quietRaw >= 0 ? trunc(quietRaw) : null;
  const sinceMs = pickTs(detail, 'lastProgressMs', 'last_progress_ms', 'sinceMs', 'since_ms')
    ?? max(1, nowMs - (quietMs ?? DEFAULT_TURN_STALL_MS));
  return {
    clear: false,
    signal: {
      threadId, agentId,
      sessionId: pick(detail, 'sessionId', 'session_id') || null,
      turnId: pick(detail, 'turnId', 'turn_id') || null,
      sinceMs, receivedAtMs: nowMs, reason: str(detail['reason']),
    },
  };
}

function readActorStallMeta(m: Rec | null) {
  const noProg = pickTs(m, 'no_progress_since_ms');
  const stalledAt = pickTs(m, 'active_turn_stalled_at_ms', 'stalled_at_ms', 'active_stall_ms') ?? noProg;
  const progressMs = pickTs(m, 'active_last_progress_ms', 'last_progress_ms', 'active_progress_ms');
  return {
    explicit: m?.['active_turn_stalled'] === true || m?.['turn_stalled'] === true || stalledAt !== null,
    sinceMs: noProg ?? progressMs ?? stalledAt,
    progressMs,
    reason: pick(m, 'active_stall_reason', 'stall_reason'),
  };
}

const NONE_STALL: ResolveTurnStallResult = { stall: null, nextCheckMs: null };

/**
 * Resolves the inline 90s no-progress / stall banner for the open thread, plus the next
 * timestamp at which an active turn crosses `stallAfterMs` (for a single `setTimeout`).
 */
export function resolveThreadTurnStall(input: ResolveTurnStallInput): ResolveTurnStallResult {
  const rootId = input.rootId.trim();
  if (!rootId) return NONE_STALL;
  const threshold = input.stallAfterMs && input.stallAfterMs > 0 ? input.stallAfterMs : DEFAULT_TURN_STALL_MS;
  const nowMs = input.nowMs;
  const actorByHandle = new Map<string, NodeRecord>();
  for (const a of input.actors ?? []) if (a && a.deleted !== true) actorByHandle.set(actorHandleOf(a), a);

  const t0 = input.activity?.rootId === rootId ? input.activity.turns?.[0] : undefined;
  let primary: { actorId: string; handle: string; turnStartedMs: number; actor: NodeRecord | undefined } | null = null;
  if (t0) {
    const h = bareHandle(t0.handle || t0.actorId) || 'agent';
    primary = { actorId: canonAgentId(t0.actorId || h), handle: h, turnStartedMs: t0.turnStartedMs > 0 ? t0.turnStartedMs : t0.startedMs, actor: actorByHandle.get(h) };
  } else {
    for (const a of input.actors ?? []) {
      const m = readActorMeta(a);
      if (!m || m['active_turn'] !== true || stripNode(m['active_thread']) !== rootId || !readActorStallMeta(m).explicit) continue;
      const h = actorHandleOf(a) || 'agent';
      primary = { actorId: canonAgentId(a.id || h), handle: h, turnStartedMs: pickTs(m, 'active_turn_started_ms', 'active_since_ms') ?? nowMs, actor: a };
      break;
    }
  }

  const mkRes = (
    key: string, actorId: string, handle: string, sessionId: string | null, turnId: string | null,
    lastProgressMs: number, explicit: boolean, reason: string,
  ): ResolveTurnStallResult => ({
    stall: { key, actorId, handle, sessionId, turnId, lastProgressMs, quietMs: max(0, nowMs - lastProgressMs), explicit, reason },
    nextCheckMs: null,
  });
  const ev = input.stallSignal;
  const evMatches = Boolean(
    ev && (!ev.threadId || ev.threadId === rootId)
      && (!primary || !ev.agentId || bareHandle(ev.agentId) === primary.handle),
  );
  if (!primary) {
    if (!ev || !evMatches || ev.threadId !== rootId) return NONE_STALL;
    const h = bareHandle(ev.agentId) || 'lead';
    const actor = actorByHandle.get(h);
    const m = actor ? readActorMeta(actor) : null;
    return mkRes(
      `${rootId}:${h}:${ev.turnId || ev.receivedAtMs}`,
      canonAgentId(ev.agentId || actor?.id || h), h,
      ev.sessionId || str(m?.['session_id']) || null,
      ev.turnId || pick(m, 'active_turn_id', 'turn_id') || null,
      ev.sinceMs, true, ev.reason,
    );
  }

  const m = primary.actor ? readActorMeta(primary.actor) : null;
  const sm = readActorStallMeta(m);
  const key = `${rootId}:${primary.handle}:${primary.turnStartedMs}`;
  let lastProgressMs = primary.turnStartedMs;
  if (sm.progressMs !== null) lastProgressMs = max(lastProgressMs, sm.progressMs);
  const tr = input.getTraceUpdatedAt?.(primary.handle) ?? input.getTraceUpdatedAt?.(primary.actorId);
  if (tr && !tr.done && tr.updatedAt >= primary.turnStartedMs - 2_000) lastProgressMs = max(lastProgressMs, tr.updatedAt);
  for (const r of input.replies ?? []) {
    if (r.authorKind === 'agent' && bareHandle(r.author) === primary.handle) {
      lastProgressMs = max(lastProgressMs, r.updatedAt || 0, r.createdAt || 0);
    }
  }
  const obs = input.observedProgressMs?.get(key);
  if (obs !== undefined) lastProgressMs = max(lastProgressMs, obs);

  const activeEv = ev && evMatches && lastProgressMs <= ev.receivedAtMs ? ev : null;
  const sessionId = activeEv?.sessionId
    || str(m?.['session_id'])
    || input.pendingPrompts?.find((p) => p.sessionId && p.agentHandle === primary!.handle)?.sessionId
    || null;
  const turnId = activeEv?.turnId || pick(m, 'active_turn_id', 'turn_id') || null;

  if (sm.explicit || activeEv) {
    const baseMs = activeEv
      ? (lastProgressMs > activeEv.sinceMs && lastProgressMs < activeEv.receivedAtMs ? lastProgressMs : activeEv.sinceMs)
      : (sm.sinceMs !== null ? max(sm.sinceMs, lastProgressMs) : lastProgressMs);
    return mkRes(key, primary.actorId, primary.handle, sessionId, turnId, baseMs, true, activeEv?.reason || sm.reason);
  }
  const ph = primary.handle;
  if (lastProgressMs <= 0 || input.pendingPrompts?.some((p) => p.agentHandle === ph || (ph === 'lead' && isStandingLeadActor(p.agentHandle)))) return NONE_STALL;
  if (nowMs - lastProgressMs >= threshold) {
    return mkRes(key, primary.actorId, primary.handle, sessionId, turnId, lastProgressMs, false, '');
  }
  return { stall: null, nextCheckMs: lastProgressMs + threshold };
}

async function readErrorBody(res: Response): Promise<{ readonly error: string; readonly statusField: string; readonly code: string }> {
  const d: unknown = await res.json().catch(() => null);
  const r = isRec(d) ? d : null;
  return { error: pick(r, 'error', 'message') || `Request failed (HTTP ${res.status})`, statusField: low(r?.['status']), code: str(r?.['code']) };
}

const resolveClient = (client?: Pick<ImpClient, 'fetch'>, fetchFn?: typeof fetch): Pick<ImpClient, 'fetch'> =>
  client ?? (fetchFn ? { fetch: fetchFn } : getDefaultImpClient());

const postJson = (
  cl: Pick<ImpClient, 'fetch'>,
  path: string,
  storeId: string,
  body: Rec,
  sig?: AbortSignal,
  fx?: typeof fetch,
): Promise<Response> => swarmFetch(cl, withStore(path, storeId), {
  method: 'POST', headers: JSON_HEADERS, body: JSON.stringify(body), ...(sig ? { signal: sig } : {}),
}, fx);

/** Dispatches `POST /api/inbox/{id}/respond` (or an atomic commit bundling a durable `PermissionRule`). */
export async function respondThreadPrompt(opts: {
  readonly prompt: Pick<ThreadPermissionPrompt, 'id' | 'resumable'>;
  readonly action: Pick<ThreadPromptAction, 'body'>;
  readonly rule?: PermissionRule | null | undefined;
  readonly permissions?: PermissionsUiProvider | null | undefined;
  readonly doc?: Document | undefined;
  readonly storeId?: string | undefined;
  readonly client?: Pick<ImpClient, 'fetch'> | undefined;
  readonly fetchFn?: typeof fetch | undefined;
  readonly signal?: AbortSignal | undefined;
  readonly nowMs?: number | undefined;
}): Promise<PromptRespondOutcome> {
  try {
    const cl = resolveClient(opts.client, opts.fetchFn);
    const url = `/api/inbox/${encodeURIComponent(opts.prompt.id)}/respond`;
    const nowMs = opts.nowMs ?? Date.now();
    const clientOpId = mintClientOpId(nowMs);
    const body: Record<string, unknown> = { ...opts.action.body, client_op_id: clientOpId };
    const maxRetry = opts.rule ? 2 : 1;
    for (let i = 0; ; i++) {
      const res = opts.rule
        ? await commitPermissionRespondWithRule({ client: cl, path: url, body, rule: opts.rule, permissions: opts.permissions, doc: opts.doc, clientOpId, nowMs, storeId: opts.storeId, signal: opts.signal, fetchFn: opts.fetchFn })
        : await postJson(cl, url, opts.storeId ?? '', body, opts.signal, opts.fetchFn);
      if (res.ok) return { ok: true, status: res.status };
      const { error, statusField, code } = await readErrorBody(res);
      if (i < maxRetry && res.status === 409 && code === 'E_CAS_CONFLICT') {
        if (opts.prompt.resumable && 'expected_version' in body) { delete body['expected_version']; continue; }
        if (opts.rule) continue;
      }
      return { ok: false, status: res.status, alreadyTerminal: res.status === 409 && (code === 'E_INVALID_STATE' || TERMINAL_STATUSES.has(statusField)), error };
    }
  } catch (err) {
    return { ok: false, status: 0, alreadyTerminal: false, error: errText(err, opts.signal?.aborted, 'Network error submitting response.') };
  }
}

/**
 * Cancels a stalled turn via Direct-Store `session.turn_cancel` (`assignee: 'agent:lead'`)
 * when a session ID is available, falling back to `POST /api/agents/{id}/stop`.
 */
export async function cancelStalledTurn(opts: {
  readonly stall: Pick<ThreadTurnStall, 'actorId' | 'handle' | 'sessionId' | 'turnId'>;
  readonly rootId: string;
  readonly channel?: string | undefined;
  readonly storeId?: string | undefined;
  readonly client?: Pick<ImpClient, 'fetch'> | undefined;
  readonly fetchFn?: typeof fetch | undefined;
  readonly doc?: Document | undefined;
  readonly signal?: AbortSignal | undefined;
  readonly nowMs?: number | undefined;
}): Promise<CancelTurnOutcome> {
  const cl = resolveClient(opts.client, opts.fetchFn);
  const storeId = (opts.storeId ?? '').trim();
  const clientOpId = mintClientOpId(opts.nowMs ?? Date.now());
  const sig = opts.signal ?? new AbortController().signal;
  try {
    const direct = await (await import('./swarm_aux.js')).tryDirectSessionTurnCancel({
      client: cl, fetchFn: opts.fetchFn, storeId, clientOpId,
      handle: opts.stall.handle || opts.stall.actorId,
      sessionId: opts.stall.sessionId, turnId: opts.stall.turnId,
      rootId: opts.rootId, channel: opts.channel, signal: sig,
    });
    if (direct) return direct;
    const res = await postJson(cl, `${(await import('./agent_lifecycle.js')).agentOrPoolApiPath(opts.stall.actorId)}/stop`, storeId, {
      reason: 'user_requested',
      ...(opts.stall.sessionId ? { session_id: opts.stall.sessionId } : {}),
      ...(opts.stall.turnId ? { turn_id: opts.stall.turnId } : {}),
      ...(opts.rootId ? { thread_id: opts.rootId } : {}),
      client_op_id: clientOpId,
    }, sig, opts.fetchFn);
    return res.ok ? { ok: true, mode: 'stop' } : { ok: false, error: (await readErrorBody(res)).error };
  } catch (err) {
    return { ok: false, error: errText(err, sig.aborted, 'Could not cancel turn.') };
  }
}

/** Cancels (if still active), resumes (if stopped), and posts a canonical retry nudge in the thread. */
export async function retryStalledTurn(opts: {
  readonly stall: Pick<ThreadTurnStall, 'actorId' | 'handle' | 'sessionId' | 'turnId'>;
  readonly rootId: string;
  readonly channel: string;
  readonly selfId?: string | undefined;
  readonly storeId?: string | undefined;
  readonly alreadyCancelledMode?: 'turn_cancel' | 'stop' | null | undefined;
  readonly state?: AnyUiState | undefined;
  readonly bus?: SwarmSharedBus | undefined;
  readonly client?: Pick<ImpClient, 'fetch'> | undefined;
  readonly fetchFn?: typeof fetch | undefined;
  readonly doc?: Document | undefined;
  readonly signal?: AbortSignal | undefined;
  readonly nowMs?: number | undefined;
}): Promise<RetryTurnOutcome> {
  const nowMs = opts.nowMs ?? Date.now();
  let mode = opts.alreadyCancelledMode ?? null;
  if (!mode) {
    const c = await cancelStalledTurn(opts);
    if (!c.ok) return c;
    mode = c.mode;
  }
  const cl = resolveClient(opts.client, opts.fetchFn);
  const storeId = (opts.storeId ?? '').trim();
  try {
    if (mode === 'stop') {
      const rRes = await postJson(cl, `${(await import('./agent_lifecycle.js')).agentOrPoolApiPath(opts.stall.actorId)}/resume`, storeId, { client_op_id: mintClientOpId(nowMs) }, opts.signal, opts.fetchFn);
      if (!rRes.ok) return { ok: false, error: (await readErrorBody(rRes)).error, cancelledMode: mode };
    }
    const text = `@${opts.stall.handle} please retry — the previous turn stalled.`;
    const channel = opts.channel.trim() || 'main';
    if (opts.state && opts.bus && (isSwarmOutboxState(opts.state) || typeof opts.state.mutate === 'function')) {
      const entry = await enqueueSwarmMessage(opts.state, opts.bus, {
        text, replyTo: opts.rootId, channel, sourceView: 'chat', ...(opts.selfId ? { author: opts.selfId } : {}), createdAt: nowMs,
      });
      return entry.status === 'failed'
        ? { ok: false, error: entry.error?.message || 'Could not send retry message.', cancelledMode: mode }
        : { ok: true };
    }
    const res = await postJson(cl, (await import('./swarm_direct.js')).SWARM_REPLY_PATH, storeId, {
      thread_id: opts.rootId, node_id: opts.rootId, channel, body: text, mentions: [opts.stall.actorId], client_op_id: mintClientOpId(nowMs),
    }, opts.signal, opts.fetchFn);
    return res.ok ? { ok: true } : { ok: false, error: (await readErrorBody(res)).error, cancelledMode: mode };
  } catch (err) {
    return { ok: false, error: errText(err, opts.signal?.aborted, 'Could not retry turn.'), cancelledMode: mode };
  }
}

interface MountedCard {
  readonly root: ImpDecisionCard;
  readonly icon: ImpIcon;
  readonly title: HTMLSpanElement;
  readonly timer: HTMLSpanElement;
  readonly cmd: HTMLElement;
  readonly meta: HTMLParagraphElement;
  readonly err: HTMLParagraphElement;
  readonly actionsEl: HTMLDivElement;
  picker: PermissionScopePicker | null;
  pickerProvider: PermissionsUiProvider | null;
  readonly buttons: Map<string, ImpButton>;
  actionsSig: string;
  prompt: ThreadPermissionPrompt;
}

/**
 * Binds the inline permission card stack + 90s turn-stall banner to a `swarm.thread` pane.
 * Opens the bounded `['inbox', 'status:pending']` query lazily only once a thread is open.
 */
export function bindThreadPrompts(opts: BindThreadPromptsOptions): ThreadPromptsController {
  const { doc, ctx, bus, feed, previewStore, now } = opts;
  const sig = ctx.signal;
  ensureThreadPromptsCss(doc);

  const el = mkEl<HTMLElement>(doc, 'section', 'swarm-thread-prompts', 'thread-prompts');
  el.setAttribute('aria-label', 'Thread approvals and turn status');
  el.hidden = true;
  const srEl = mkEl<HTMLSpanElement>(doc, 'span', 'stp-sr', undefined, 'status');
  srEl.setAttribute('aria-live', 'polite');
  // Keep the live region outside auto-hidden `.swarm-thread-prompts` so announcements fire when `el.hidden === true`.
  const mountSr = (): void => {
    const host = el.parentElement ?? feed.parentElement;
    if (host && srEl.parentElement !== host) host.appendChild(srEl);
  };
  mountSr();

  const stallEl = mkEl<HTMLDivElement>(doc, 'div', 'swarm-thread-stall', 'thread-stall-banner', 'region');
  stallEl.setAttribute('aria-label', 'Turn status');
  stallEl.hidden = true;
  const stallHead = mkEl<HTMLDivElement>(doc, 'div', 'stp-hd');
  const stallText = mkEl<HTMLSpanElement>(doc, 'span', 'stp-st', 'thread-stall-text');
  stallHead.append(makeIcon(doc, 'alert-triangle'), stallText);
  const stallErr = mkEl<HTMLParagraphElement>(doc, 'p', 'stp-e', undefined, 'alert');
  stallErr.hidden = true;
  const stallActions = mkEl<HTMLDivElement>(doc, 'div', 'stp-act');
  const cancelBtn = mkBtn(doc, 'cancel-turn', 'Cancel', 'secondary');
  const retryBtn = mkBtn(doc, 'retry-turn', 'Retry', 'primary');
  const dismissBtn = mkBtn(doc, 'dismiss-stall', 'Dismiss', 'ghost');
  dismissBtn.hidden = true;
  const inlineEl = mkEl<HTMLDivElement>(doc, 'div', 'swarm-thread-inline-prompts', 'thread-inline-prompts');
  inlineEl.setAttribute('aria-live', 'off');
  inlineEl.hidden = true;
  const bar = createApprovalBar(doc, {
    signal: sig,
    onReview: (p, scope) => {
      if (scope === 'active') {
        const c = cards.get(p.id);
        if (c) { c.root.scrollIntoView?.({ block: 'nearest' }); c.root.focus?.({ preventScroll: true }); }
      } else {
        openApprovalTarget(doc, bus, ctx, p, opts.getStoreId());
      }
    },
    onAction: (p, act, opener) => submitPromptAction(p, act, opener),
    onVis: () => bump(),
  });
  stallActions.append(cancelBtn, retryBtn, dismissBtn);
  stallEl.append(stallHead, stallErr, stallActions);
  el.append(bar.el, stallEl);

  const activitySig = signal<ThreadActivitySnapshot | null>(null);
  const uiRev = signal(0);
  const stallEventSig = signal<TurnStallSignal | null>(null);
  const bump = (): void => { uiRev.value = uiRev.peek() + 1; };
  observePermissionsUiProvider(doc, bump, sig);

  const cards = new Map<string, MountedCard>();
  const resolvedCards = new Map<string, ImpDecisionCard>();
  const optimisticResolved = new Map<string, ResolvedThreadApproval>();
  const resolvedVersions = new Map<string, number>();
  const pendingAction = new Map<string, string>();
  const promptErrors = new Map<string, string>();
  const observedTurnSig = new Map<string, string>();
  const observedProgressMs = new Map<string, number>();
  const dismissedStalls = new Set<string>();
  const cancelledStalls = new Map<string, { readonly stall: ThreadTurnStall; readonly mode: 'turn_cancel' | 'stop'; readonly rootId: string }>();
  const badgeToken = {};
  let stallPending: 'cancel' | 'retry' | null = null;
  let stallError = '';
  let activeStall: ThreadTurnStall | null = null;
  let activeStallCancelled: 'turn_cancel' | 'stop' | null = null;
  let activeBarPrompt: ThreadPermissionPrompt | null = null;
  let lastStallAnnounced = '';
  let lastPromptIds = '';
  let lastRootId = '';
  let inboxQuery: ReadonlySignal<QueryResult<NodeRecord>> | null = null;
  let threadInboxQuery: ReadonlySignal<QueryResult<NodeRecord>> | null = null;
  let threadInboxRoot = '';
  let threadInboxAc: AbortController | null = null;
  let tickTimer: ReturnType<typeof setTimeout> | null = null;
  let stallTimer: ReturnType<typeof setTimeout> | null = null;

  const clearTick = (): void => { if (tickTimer !== null) { clearTimeout(tickTimer); tickTimer = null; } };
  const clearStallTimer = (): void => { if (stallTimer !== null) { clearTimeout(stallTimer); stallTimer = null; } };
  const clearTimers = (): void => { clearTick(); clearStallTimer(); };
  const dropThreadQuery = (): void => { threadInboxAc?.abort(); threadInboxAc = null; threadInboxQuery = null; threadInboxRoot = ''; };
  const on = (t: EventTarget | undefined, ev: string, fn: (e: Event) => void): void => t?.addEventListener?.(ev, fn, { signal: sig });
  sig.addEventListener('abort', () => { clearTimers(); dropThreadQuery(); inlineEl.remove(); srEl.remove(); }, { once: true });

  const markResolved = (id: string, version: number): void => {
    resolvedVersions.set(id, max(version, resolvedVersions.get(id) ?? 0));
    if (resolvedVersions.size > 128) resolvedVersions.delete(resolvedVersions.keys().next().value!);
    pendingAction.delete(id);
    promptErrors.delete(id);
  };

  const applyCardTimer = (c: MountedCard, nowMs: number): void =>
    applyTimerBadge(c.timer, formatPromptTimer(c.prompt, nowMs, pendingAction.has(c.prompt.id)));

  const scheduleTick = (): void => {
    clearTick();
    if (sig.aborted || doc.hidden || (el.hidden && inlineEl.hidden)) return;
    const needTick = cards.size > 0 || activeBarPrompt !== null || (activeStall !== null && activeStallCancelled === null);
    if (!needTick) return;
    tickTimer = setTimeout(() => {
      tickTimer = null;
      if (sig.aborted || doc.hidden || (el.hidden && inlineEl.hidden)) return;
      const t = now();
      for (const c of cards.values()) applyCardTimer(c, t);
      if (activeBarPrompt) bar.updateTimer(formatPromptTimer(activeBarPrompt, t, pendingAction.has(activeBarPrompt.id)));
      if (activeStall && activeStallCancelled === null) {
        setText(stallText, formatStallMessage({ handle: activeStall.handle, quietMs: max(0, t - activeStall.lastProgressMs) }));
      }
      scheduleTick();
    }, 1000);
  };

  const scheduleStallCheck = (nextMs: number | null, nowMs: number): void => {
    clearStallTimer();
    if (nextMs === null || sig.aborted || doc.hidden) return;
    const delay = max(25, Math.min(60_000, nextMs - nowMs + 25));
    stallTimer = setTimeout(() => {
      stallTimer = null;
      if (!sig.aborted) bump();
    }, delay);
  };

  const confirming = new Set<string>();
  const isOffline = (): boolean => ctx.state.sync?.peek().phase === 'offline' || globalThis.navigator?.onLine === false;
  let pendingFocusId = pendingDecisionFocus(doc, opts.getStoreId())?.decisionId ?? '';
  const focusDecisionCard = (id: string): boolean => {
    const c = id ? cards.get(id) : undefined;
    if (!c || (inlineEl.hidden && el.hidden)) return false;
    pendingFocusId = '';
    pendingDecisionFocus(doc, opts.getStoreId(), id);
    c.root.scrollIntoView?.({ block: 'nearest' });
    c.root.focus?.({ preventScroll: true });
    return true;
  };

  const submitPromptAction = (prompt: ThreadPermissionPrompt, action: ThreadPromptAction, opener?: HTMLElement, scope?: PermissionScopeSelection): void => {
    if (sig.aborted || pendingAction.has(prompt.id) || confirming.has(prompt.id)) return;
    const storeId = opts.getStoreId(), ep = ctx.state.sync?.peek().storeEpoch, rid = opts.viewModel.peek().rootId;
    const send = (): void => {
      if (sig.aborted || pendingAction.has(prompt.id)) return;
      const ts = now();
      let rule: PermissionRule | null = null;
      let permissions: PermissionsUiProvider | null = null;
      if (scope && action.actionAttr === 'allow-once' && scope.when !== 'once') {
        const built = resolvePermissionScopeRule(doc, prompt, scope, ts, mintClientOpId(ts));
        if (!built.ok) { promptErrors.set(prompt.id, built.error); bump(); return; }
        rule = built.rule;
        permissions = built.permissions;
      }
      pendingAction.set(prompt.id, action.key);
      promptErrors.delete(prompt.id);
      bump();
      void respondThreadPrompt({
        prompt, action, rule, permissions, doc, storeId, client: opts.client, fetchFn: opts.fetchFn, signal: sig, nowMs: ts,
      }).then((res) => {
        if (sig.aborted) return;
        if (res.ok || res.alreadyTerminal) {
          if (res.ok && prompt.kind === 'approval' && rid) {
            optimisticResolved.set(prompt.id, {
              ...outcomeFromAction(action), id: prompt.id, rootId: rid,
              agent: prompt.agent, command: prompt.command, tool: prompt.tool, createdMs: prompt.createdMs,
            });
            if (optimisticResolved.size > 64) optimisticResolved.delete(optimisticResolved.keys().next().value!);
          }
          markResolved(prompt.id, prompt.version);
          emitResolved(doc, prompt.id, storeId, 'swarm.thread');
        } else {
          pendingAction.delete(prompt.id);
          promptErrors.set(prompt.id, res.error);
        }
        bump();
      });
    };
    if (!action.confirm) { send(); return; }
    const failOff = (): boolean => {
      if (!isOffline()) return false;
      promptErrors.set(prompt.id, action.door === 'one_way' ? 'Unavailable offline (E_OFFLINE_ONE_WAY).' : 'Unavailable offline.');
      bump();
      return true;
    };
    if (failOff()) return;
    confirming.add(prompt.id);
    const focusOp = (): void => { if (opener?.isConnected !== false && opener && doc.activeElement !== opener) opener.focus?.({ preventScroll: true }); };
    focusOp();
    void askConfirm(action.confirm, doc, sig, opts.confirm).then((ok) => {
      confirming.delete(prompt.id);
      if (sig.aborted || !ok || opts.getStoreId() !== storeId || ctx.state.sync?.peek().storeEpoch !== ep) {
        if (!sig.aborted) focusOp();
        return;
      }
      if (!failOff()) send();
    }, () => { confirming.delete(prompt.id); });
  };

  const syncCard = (prompt: ThreadPermissionPrompt, nowMs: number): MountedCard => {
    let c = cards.get(prompt.id);
    if (!c) {
      const root = mkEl<ImpDecisionCard>(doc, 'imp-decision-card', 'swarm-thread-perm', 'thread-permission-card', 'region');
      root.dataset['inboxId'] = prompt.id;
      root.dataset['decisionId'] = prompt.id;
      root.tabIndex = -1;
      const head = mkEl<HTMLDivElement>(doc, 'div', 'stp-hd');
      const icon = makeIcon(doc, 'shield-alert');
      const title = mkEl<HTMLSpanElement>(doc, 'span', 'stp-t', 'thread-permission-title');
      const timer = mkEl<HTMLSpanElement>(doc, 'span', 'stp-tm stp-tm-txt', 'thread-permission-timer');
      head.append(icon, title, timer);
      const cmd = mkEl<HTMLElement>(doc, 'code', 'stp-cmd', 'thread-permission-command');
      const meta = mkEl<HTMLParagraphElement>(doc, 'p', 'stp-m');
      const err = mkEl<HTMLParagraphElement>(doc, 'p', 'stp-e', undefined, 'alert');
      meta.hidden = err.hidden = true;
      const actionsEl = mkEl<HTMLDivElement>(doc, 'div', 'stp-act');
      root.append(head, cmd, meta, err, actionsEl);
      c = { root, icon, title, timer, cmd, meta, err, actionsEl, picker: null, pickerProvider: null, buttons: new Map(), actionsSig: '', prompt };
      cards.set(prompt.id, c);
    }
    c.prompt = prompt;
    c.root.kind = prompt.kind;
    c.root.dataset['kind'] = prompt.kind;
    c.root.dataset['match'] = prompt.matchReason;
    c.root.setAttribute('aria-label', `${prompt.heading} ${prompt.command}`);
    syncPromptCardHeader(doc, c.icon, c.title, prompt);
    setText(c.cmd, prompt.command);
    syncCommandExpand(doc, c.root, c.cmd, prompt.command, sig);
    const setOpt = (e: HTMLElement, t: string) => { e.hidden = !t; setText(e, t); };
    setOpt(c.meta, prompt.meta);
    setOpt(c.err, promptErrors.get(prompt.id) ?? '');
    applyCardTimer(c, nowMs);

    syncPermissionCardActions(doc, sig, c, pendingAction.get(prompt.id) ?? null, c.timer.dataset['timerMode'] === 'resuming', submitPromptAction, bump);
    return c;
  };

  const runStallAction = (kind: 'cancel' | 'retry'): void => {
    const st = activeStall;
    if (sig.aborted || !st || stallPending || (kind === 'cancel' && activeStallCancelled)) return;
    const vm = opts.viewModel.peek(), prevMode = activeStallCancelled;
    stallPending = kind;
    stallError = '';
    bump();
    const base = {
      stall: st, rootId: vm.rootId, channel: vm.rootChannel, storeId: opts.getStoreId(),
      client: opts.client, fetchFn: opts.fetchFn, doc, signal: sig, nowMs: now(),
    };
    const job: Promise<CancelTurnOutcome | RetryTurnOutcome> = kind === 'cancel'
      ? cancelStalledTurn(base)
      : retryStalledTurn({ ...base, selfId: vm.selfId, alreadyCancelledMode: prevMode, state: ctx.state, bus });
    void job.then((res) => {
      if (sig.aborted) return;
      const same = opts.viewModel.peek().rootId === vm.rootId;
      if (same) stallPending = null;
      if (res.ok) {
        if ('mode' in res) cancelledStalls.set(st.key, { stall: st, mode: res.mode, rootId: vm.rootId });
        else { cancelledStalls.delete(st.key); dismissedStalls.add(st.key); }
        const cur = stallEventSig.peek();
        if (cur && (cur.threadId === vm.rootId || (!cur.threadId && bareHandle(cur.agentId) === st.handle))) {
          stallEventSig.value = null;
        }
      } else {
        if ('cancelledMode' in res && res.cancelledMode) {
          cancelledStalls.set(st.key, { stall: st, mode: res.cancelledMode, rootId: vm.rootId });
        }
        if (same) stallError = res.error;
      }
      if (same) bump();
    });
  };
  on(cancelBtn, 'click', () => runStallAction('cancel'));
  on(retryBtn, 'click', () => runStallAction('retry'));
  on(dismissBtn, 'click', () => {
    const st = activeStall;
    if (!st || stallPending) return;
    cancelledStalls.delete(st.key);
    dismissedStalls.add(st.key);
    stallError = '';
    bump();
  });

  if (!sig.aborted) {
    const sameStore = (d: Rec): boolean => {
      const a = str(d['storeId']), b = opts.getStoreId().trim();
      return !a || !b || a === b;
    };
    const onDoc = (t: string, fn: (ev: Event) => void): void => on(doc, t, fn);
    onDoc('visibilitychange', () => {
      if (sig.aborted) return;
      if (doc.hidden) clearTimers();
      else if (opts.threadIdSig.peek()) bump();
    });
    onDoc(THREAD_TOOL_ACCESS_SYNC_EVENT, (ev) => {
      const d = (ev as CustomEvent<unknown>).detail;
      if (!isRec(d) || str(d['source']) === 'swarm.thread' || str(d['kind']) !== 'resolved' || !sameStore(d)) return;
      const id = str(d['id']), cur = id ? cards.get(id) : undefined;
      if (!id) return;
      markResolved(id, cur ? cur.prompt.version : (activeBarPrompt?.id === id ? activeBarPrompt.version : 0));
      if (cur || activeBarPrompt?.id === id) bump();
    });
    onDoc(OPEN_DECISION_EVENT, (ev) => {
      const d = (ev as CustomEvent<unknown>).detail;
      const id = !sig.aborted && isRec(d) && sameStore(d) ? str(d['decisionId']) : '';
      if (id) { pendingFocusId = id; focusDecisionCard(id); }
    });
    onDoc(TURN_STALL_EVENT, (ev) => {
      const parsed = parseTurnStallEvent((ev as CustomEvent<unknown>).detail, now());
      if (!parsed) return;
      if (parsed.clear) {
        const cur = stallEventSig.peek();
        if (cur && (!parsed.threadId || cur.threadId === parsed.threadId)
          && (!parsed.agentId || bareHandle(cur.agentId) === bareHandle(parsed.agentId))) {
          stallEventSig.value = null;
        }
        return;
      }
      stallEventSig.value = parsed.signal;
    });
  }

  const hideAll = (): void => {
    clearTimers();
    dropThreadQuery();
    bar.watch(null, []);
    activeStall = null;
    activeStallCancelled = null;
    activeBarPrompt = null;
    lastStallAnnounced = '';
    lastPromptIds = '';
    syncBriefApprovalBadge(doc, badgeToken, 0, opts.getStoreId(), ctx.chromeSummary, sig);
    if (el.hidden && inlineEl.hidden && cards.size === 0 && resolvedCards.size === 0 && stallEl.hidden && bar.el.hidden) return;
    opts.preserveBottom(() => {
      for (const c of cards.values()) c.root.remove();
      cards.clear();
      for (const r of resolvedCards.values()) r.remove();
      resolvedCards.clear();
      inlineEl.hidden = true;
      bar.update({ prompt: null, scope: 'active', extraCount: 0, busyKey: null, error: '', timer: null });
      stallEl.hidden = true;
      el.hidden = true;
      setText(srEl, '');
      return true;
    });
    opts.onChange?.();
  };

  effect(() => {
    void uiRev.value;
    mountSr();
    const tid = opts.threadIdSig.value;
    if (!tid) {
      lastRootId = '';
      hideAll();
      return;
    }
    const vm = opts.viewModel.value;
    if (!vm.open || vm.missing || !vm.rootId || (feed.hidden && vm.hydrating)) {
      hideAll();
      return;
    }
    if (vm.rootId !== lastRootId) {
      lastRootId = vm.rootId;
      stallError = '';
      stallPending = null;
      lastStallAnnounced = '';
      lastPromptIds = '';
      emitDocEvent(doc, THREAD_TOOL_ACCESS_SYNC_EVENT, { kind: 'pane', source: 'swarm.thread' });
    }
    if (!inboxQuery) {
      inboxQuery = queryNodes(ctx.state, ['inbox', 'status:pending'], sig, undefined, { limit: THREAD_INBOX_QUERY_LIMIT });
    }
    const rootTag = vm.rootId.trim().toLowerCase();
    if (threadInboxRoot !== rootTag) {
      dropThreadQuery();
      threadInboxRoot = rootTag;
      threadInboxAc = new AbortController();
      threadInboxQuery = queryNodes(ctx.state, ['inbox', `thread:${rootTag}`], threadInboxAc.signal, undefined, { limit: THREAD_HISTORY_QUERY_LIMIT });
    }
    const inboxNodes = inboxQuery.value.items;
    const threadInboxNodes = threadInboxQuery ? threadInboxQuery.value.items : [];
    const sync = ctx.state.sync?.value;
    const actors = opts.actorsQuery.value.items;
    const tasks = inboxNodes.length > 0 ? opts.taskQuery.value.items : [];
    const act = activitySig.value;
    const ev = stallEventSig.value;
    const nowMs = now();

    if (act && act.rootId === vm.rootId && act.turns && act.turns.length > 0) {
      void previewStore.version.value;
      const liveKeys = new Set<string>();
      for (const t of act.turns) {
        const h = bareHandle(t.handle || t.actorId) || 'agent';
        const started = t.turnStartedMs > 0 ? t.turnStartedMs : t.startedMs;
        const k = `${vm.rootId}:${h}:${started}`;
        liveKeys.add(k);
        const tSig = `${t.phase}\0${t.activeTool ?? ''}`;
        const prev = observedTurnSig.get(k);
        if (prev !== undefined && prev !== tSig) observedProgressMs.set(k, nowMs);
        observedTurnSig.set(k, tSig);
      }
      for (const [ck, entry] of cancelledStalls) {
        if (entry.rootId === vm.rootId && !liveKeys.has(ck)) cancelledStalls.delete(ck);
      }
      if (observedTurnSig.size > 64) {
        observedTurnSig.clear();
        observedProgressMs.clear();
      }
    }

    const prompts = matchThreadPermissionPrompts({
      nodes: inboxNodes,
      rootId: vm.rootId,
      threadChannel: vm.rootChannel,
      messagesById: vm.messagesById,
      tasks,
      actors,
      activity: act,
      resolvedVersions,
    });

    const stallRes = resolveThreadTurnStall({
      rootId: vm.rootId,
      nowMs,
      stallAfterMs: opts.stallAfterMs,
      activity: act,
      actors,
      replies: vm.replies,
      getTraceUpdatedAt: (id) => {
        const tr = previewStore.getTrace(id);
        return tr ? { updatedAt: tr.updatedAt, done: tr.done } : undefined;
      },
      observedProgressMs,
      stallSignal: ev,
      pendingPrompts: prompts,
    });

    let shownStall: ThreadTurnStall | null = null;
    let shownCancelled: 'turn_cancel' | 'stop' | null = null;
    if (stallRes.stall && !dismissedStalls.has(stallRes.stall.key)) {
      const cEntry = cancelledStalls.get(stallRes.stall.key);
      shownStall = stallRes.stall;
      shownCancelled = cEntry ? cEntry.mode : null;
    } else if (!act?.turns?.length) {
      for (const [k, entry] of cancelledStalls) {
        if (entry.rootId === vm.rootId && !dismissedStalls.has(k)) {
          shownStall = entry.stall;
          shownCancelled = entry.mode;
        }
      }
    }

    const authBlocked = isSwarmAuthBlocked(sync);
    const allApprovals = authBlocked || !inboxNodes.length
      ? []
      : matchPendingChatApprovals({ nodes: inboxNodes, messagesById: vm.messagesById, tasks, resolvedVersions });
    syncBriefApprovalBadge(doc, badgeToken, allApprovals.length, opts.getStoreId(), ctx.chromeSummary, sig);
    const activeApprovals = prompts;
    const activeIds = new Set(activeApprovals.map((p) => p.id));
    const otherApprovals = allApprovals.filter((p) => !activeIds.has(p.id));
    const logEl = feed.querySelector<HTMLElement>('.imp-feed-log');
    const scEl = feed.querySelector<HTMLElement>('.imp-feed-scroll');
    const nextIds = prompts.map((p) => p.id).join('\0');
    const prevIdSet = new Set(lastPromptIds ? lastPromptIds.split('\0') : []);
    const nearBottom = !scEl || (scEl.scrollHeight - scEl.clientHeight - scEl.scrollTop <= 160);
    // Seed newly arriving cards as visible when pinned near bottom to avoid a 1-frame sticky-bar
    // flash and scroll-shift (IntersectionObserver reconciles on the next frame if off-screen).
    if (logEl && scEl && nearBottom && bar.canWatch) {
      for (const p of activeApprovals) if (!prevIdSet.has(p.id)) bar.visible.add(p.id);
    }
    const unseen = logEl && scEl ? activeApprovals.filter((p) => !bar.visible.has(p.id)) : activeApprovals;
    const hideBar = !!(activeApprovals.length && !unseen.length && !otherApprovals.length);
    const barPrompt = unseen[0] ?? otherApprovals[0] ?? activeApprovals[0] ?? null;
    const barScope = barPrompt && activeIds.has(barPrompt.id) ? 'active' : 'other';
    const barExtra = max(0, unseen.length + otherApprovals.length - 1);
    const pendingIds = new Set(prompts.map((p) => p.id));
    const resolvedItems = matchResolvedThreadApprovals({
      nodes: threadInboxNodes, rootId: vm.rootId, messagesById: vm.messagesById,
      optimistic: optimisticResolved, pendingIds, extractCommand: extractCommandPreview,
    });

    const showInline = !!(prompts.length || resolvedItems.length);
    let newestCard: HTMLElement | null = null, layoutChanged = false;
    const shouldShow = !!((barPrompt && !hideBar) || shownStall || (showInline && !logEl));
    const wasHidden = el.hidden, wasInlineHidden = inlineEl.hidden, wasStallHidden = stallEl.hidden;

    opts.preserveBottom(() => {
      if (showInline) {
        if (logEl && inlineEl.parentElement !== logEl) { logEl.appendChild(inlineEl); layoutChanged = true; }
        else if (!logEl && inlineEl.parentElement !== el) { el.insertBefore(inlineEl, bar.el); layoutChanged = true; }
      }
      for (const [id, c] of cards) if (!pendingIds.has(id)) { c.root.remove(); cards.delete(id); layoutChanged = true; }
      const firstPending = inlineEl.querySelector('[data-part="thread-permission-card"]');
      if (syncResolvedApprovalCards(doc, inlineEl, resolvedCards, resolvedItems, firstPending)) layoutChanged = true;
      for (const p of prompts) {
        const c = syncCard(p, nowMs);
        if (c.root.parentElement !== inlineEl) { inlineEl.appendChild(c.root); layoutChanged = true; }
        if (!prevIdSet.has(p.id)) newestCard = c.root;
      }
      inlineEl.hidden = !showInline;
      if (bar.update({
        prompt: barPrompt, scope: barScope, extraCount: barExtra, hidden: hideBar,
        busyKey: barPrompt ? (pendingAction.get(barPrompt.id) ?? null) : null,
        error: barPrompt ? (promptErrors.get(barPrompt.id) ?? '') : '',
        timer: barPrompt ? formatPromptTimer(barPrompt, nowMs, pendingAction.has(barPrompt.id)) : null,
      })) layoutChanged = true;
      if (shownStall) {
        const isCancelled = shownCancelled !== null;
        stallEl.hidden = false;
        stallEl.dataset['state'] = isCancelled ? 'cancelled' : (stallPending ? 'pending' : 'stalled');
        stallEl.dataset['agent'] = shownStall.handle;
        const msg = isCancelled
          ? `${escapeApprovalText(shownStall.handle)}’s turn was cancelled.`
          : formatStallMessage(shownStall);
        setText(stallText, msg);
        stallErr.hidden = !stallError;
        setText(stallErr, stallError);
        cancelBtn.hidden = isCancelled;
        setBtnBusy(cancelBtn, stallPending !== null, stallPending === 'cancel', stallPending === 'cancel' ? 'Cancelling…' : 'Cancel');
        setBtnBusy(retryBtn, stallPending !== null, stallPending === 'retry', stallPending === 'retry' ? 'Retrying…' : 'Retry');
        dismissBtn.hidden = !isCancelled;
        dismissBtn.disabled = stallPending !== null;
        const annKey = `${shownStall.key}:${isCancelled ? 'c' : 's'}`;
        if (lastStallAnnounced !== annKey) {
          lastStallAnnounced = annKey;
          setText(srEl, msg);
        }
      } else {
        stallEl.hidden = true;
        stallErr.hidden = true;
        lastStallAnnounced = '';
      }
      if (newestCard && prompts.length > 0) {
        const latest = prompts[prompts.length - 1]!;
        setText(srEl, `${latest.heading} ${latest.command}`);
      }
      el.hidden = !shouldShow;
      if (wasHidden !== el.hidden || wasInlineHidden !== inlineEl.hidden || wasStallHidden !== stallEl.hidden) layoutChanged = true;
      return layoutChanged;
    });

    activeStall = shownStall;
    activeStallCancelled = shownCancelled;
    activeBarPrompt = barPrompt;
    lastPromptIds = nextIds;
    if (!(pendingFocusId && focusDecisionCard(pendingFocusId)) && newestCard && nearBottom) {
      (newestCard as HTMLElement).scrollIntoView?.({ block: 'nearest' });
    }
    bar.watch(logEl ? scEl : null, activeApprovals.map((p) => cards.get(p.id)!.root));
    scheduleStallCheck(shownStall ? null : stallRes.nextCheckMs, nowMs);
    scheduleTick();
    if (layoutChanged) opts.onChange?.();
  }, { signal: sig, owner: ctx.owner });

  return {
    el,
    setActivity(snapshot) {
      const prev = activitySig.peek();
      if (prev === null && snapshot === null) return;
      activitySig.value = snapshot;
    },
    clear() {
      if (activitySig.peek() !== null) activitySig.value = null;
      hideAll();
    },
  };
}
