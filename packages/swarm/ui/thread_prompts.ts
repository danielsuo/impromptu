// Lazy inline Chat Thread permission card, 90s turn-stall banner, and floating-omnibox
// bottom scroll clearance. Excluded from index.js static closure (+0 B entry JS, +0 B cold CSS).

import { type CommandSpec, mintClientOpId } from '@imp/core/dispatch.js';
import { escapeApprovalText } from '@imp/core/format.js';
import { type ImpClient, getDefaultImpClient } from '@imp/core/host/client.js';
import type { QueryResult } from '@imp/core/mount.js';
import { type ReadonlySignal, effect, signal } from '@imp/core/reactive.js';
import type { NodeRecord } from '@imp/core/state.js';
import type { WidgetContext } from '@imp/core/widgets.js';
import { type BadgeTone, type ImpBadge, defineBadge } from '@imp/components/badge.js';
import { type ButtonVariant, type ImpButton, defineButton } from '@imp/components/button.js';
import {
  type CanonicalDecisionData,
  type ImpDecisionCard,
  buildCanonicalDecisionAction,
  defineDecisionCard,
  isCosDraftLinkedDecision,
  projectCanonicalDecisionNode,
  projectLegacyDecisionNode,
} from '@imp/components/decision_card.js';
import { type ImpIcon, defineIcon } from '@imp/components/icon.js';
import type { ActivityPreviewStore, OptimisticWake } from './activity_preview.js';
import {
  isChatPermissionInbox,
  isCosTask,
  isFlywheelTask,
  isStandingLeadActor,
} from './brief_sources.js';
import { type AnyUiState, type SwarmSharedBus, enqueueSwarmMessage, queryNodes } from './bus.js';
import { swarmFetch } from './channel_mute.js';
import type { GraphMessage } from './graph.js';
import { isAbortError } from './history_cache.js';
import type { ActiveTurnRef, ThreadActivity, ThreadWaiting } from './message_status.js';
import { isSwarmOutboxState } from './outbox.js';
import type { StoreRawNode } from './swarm_aux.js';

export const DEFAULT_TURN_STALL_MS = 90_000 as const;
export const TURN_STALL_EVENT = 'imp-turn-stall' as const;
export const THREAD_TOOL_ACCESS_SYNC_EVENT = 'imp-tool-access-sync' as const;
export const THREAD_INBOX_QUERY_LIMIT = 100 as const;

const URGENT_COUNTDOWN_SECS = 15;
const TRACE_SKEW_MS = 2_000;
const MAX_TIMER_DELAY_MS = 60_000;
const MAX_PLAIN_DECISION_OPTIONS = 4;
const MAX_RESOLVED_CACHE = 128;
const EPOCH_SEC_CUTOFF = 1e11;
const JSON_HEADERS = Object.freeze({
  accept: 'application/json',
  'content-type': 'application/json',
});
const TERMINAL_STATUSES = new Set([
  'responded', 'approved', 'denied', 'resolved', 'cancelled', 'canceled', 'expired', 'dropped', 'consumed',
]);
const CMD_PREVIEW_KEYS = [
  'command', 'cmd', 'CommandLine', 'command_line', 'commandLine', 'script', 'shell_command',
] as const;
const TARGET_PREVIEW_KEYS = ['path', 'file_path', 'url', 'target', 'query'] as const;

/**
 * Logical-CSS floating-omnibox clearance (matching quota.css desktop floor) plus
 * inline permission card and 90s stall banner rules, attached once per Document
 * via `adoptedStyleSheets` so cold CSS stays unchanged.
 */
export const THREAD_PROMPTS_CSS = `@layer widgets{
.swarm-thread{--_th-rb:var(--imp-reserve-bottom,0px);--_th-gap:var(--imp-space-4);--_th-sgap:var(--imp-space-4);--_th-agap:var(--imp-space-2);
>imp-feed:not(:has(~ :is(.swarm-thread-activity,.swarm-thread-prompts):not([hidden]))){--imp-reserve-bottom:var(--_th-rb);.imp-feed-log{padding-block-end:calc(var(--_th-gap) + var(--_th-rb))}.imp-feed-scroll{scroll-padding-block-end:calc(var(--_th-sgap) + var(--_th-rb))}}
>imp-feed:has(~ .swarm-thread-prompts:not([hidden])){--imp-reserve-bottom:0px}
>.swarm-thread-activity{padding-block-end:calc(var(--_th-agap) + var(--_th-rb));&:has(~ .swarm-thread-prompts:not([hidden])){padding-block-end:var(--imp-space-2)}}
>.swarm-thread-prompts{position:relative;flex:none;display:flex;flex-direction:column;gap:var(--imp-space-2);inline-size:100%;min-inline-size:0;max-block-size:60%;box-sizing:border-box;padding:var(--imp-space-2) var(--imp-space-3) calc(var(--_th-gap) + var(--_th-rb));scroll-padding-block-end:calc(var(--_th-sgap) + var(--_th-rb));border-block-start:var(--imp-border-width) solid var(--imp-border-subtle);background:var(--imp-surface-1);overflow:clip auto;overscroll-behavior-y:contain;font-variant-numeric:tabular-nums lining-nums;&[hidden],& [hidden]{display:none}}}
@media (width > 768px){.swarm-thread[data-in-shell='true']:not([data-omnibox-docked] *){--_th-rb:max(var(--imp-reserve-bottom,0px),var(--imp-space-16));--_th-gap:var(--imp-space-8);--_th-sgap:var(--imp-space-6);--_th-agap:var(--imp-space-8)}}
.swarm-thread-prompts-sr{position:absolute;inline-size:1px;block-size:1px;overflow:hidden;white-space:nowrap;clip-path:inset(50%)}
.swarm-thread-perm,.swarm-thread-stall{--_c:var(--imp-warn);flex:none;display:flex;flex-direction:column;gap:var(--imp-space-2);padding:var(--imp-space-3);border:var(--imp-border-width) solid color-mix(in oklab,var(--_c) 48%,var(--imp-border));border-inline-start:3px solid var(--_c);border-radius:var(--imp-radius-md);background:var(--imp-surface-2);color:var(--imp-fg);box-sizing:border-box;min-inline-size:0}
.swarm-thread-perm[data-kind='decision']{--_c:var(--imp-accent);.swarm-thread-perm-cmd{font-family:var(--imp-font-sans);line-height:var(--imp-lh-control)}}
.swarm-thread-stall{padding-block:var(--imp-space-2);&[data-state='cancelled']{--_c:var(--imp-fg-muted);border-color:var(--imp-border);border-inline-start-color:var(--_c)}}
.swarm-thread-perm-head,.swarm-thread-perm-actions{display:flex;align-items:center;gap:var(--imp-space-2);min-inline-size:0}
.swarm-thread-perm-actions{flex-wrap:wrap}
.swarm-thread-perm-icon{flex:none;color:var(--_c)}
.swarm-thread-perm-title,.swarm-thread-stall-text{flex:1 1 auto;min-inline-size:0;font-size:var(--imp-fs-xs);font-weight:var(--imp-fw-semibold);line-height:var(--imp-lh-control);overflow-wrap:anywhere}
.swarm-thread-stall-text{font-weight:var(--imp-fw-medium)}
.swarm-thread-perm-timer{flex:none;white-space:nowrap}
.swarm-thread-perm-cmd{display:block;margin:0;padding:calc(var(--imp-space-1) + var(--imp-space-0h)) var(--imp-space-2);border:var(--imp-border-width) solid var(--imp-border-subtle);border-radius:var(--imp-radius-sm);background:var(--imp-surface-3);font:var(--imp-fs-xs)/var(--imp-lh-code) var(--imp-font-mono);white-space:pre-wrap;overflow-wrap:anywhere;max-block-size:6.5rem;overflow-y:auto;min-inline-size:0}
.swarm-thread-perm-meta,.swarm-thread-perm-err{margin:0;font-size:var(--imp-fs-2xs);line-height:var(--imp-lh-control);color:var(--imp-fg-muted);overflow-wrap:anywhere}
.swarm-thread-perm-err{padding:var(--imp-space-1) var(--imp-space-2);border-radius:var(--imp-radius-sm);background:var(--imp-danger-soft);color:var(--imp-on-danger-soft)}
}`;

const styledDocs = new WeakSet<Document>();

/** Attaches `THREAD_PROMPTS_CSS` once per Document via `adoptedStyleSheets`. */
export function ensureThreadPromptsCss(doc: Document): void {
  if (styledDocs.has(doc)) return;
  const C = doc.defaultView?.CSSStyleSheet ?? (typeof CSSStyleSheet === 'function' ? CSSStyleSheet : null);
  if (!C || !Array.isArray(doc.adoptedStyleSheets)) return;
  try {
    const sheet = new C();
    sheet.replaceSync(THREAD_PROMPTS_CSS);
    doc.adoptedStyleSheets = [...doc.adoptedStyleSheets, sheet];
    styledDocs.add(doc);
  } catch { /* non-browser DOM shim */ }
}

/** Creates the thread "Loading replies…" tail note and attaches thread clearance CSS before mount. */
export function createRepliesTailEl(doc: Document): HTMLDivElement {
  ensureThreadPromptsCss(doc);
  const el = mkEl<HTMLDivElement>(doc, 'div', 'swarm-history-offline', 'thread-loading-replies');
  el.setAttribute('aria-live', 'polite');
  el.style.cssText = 'font-size:var(--imp-fs-xs);color:var(--imp-fg-muted);padding:var(--imp-space-1) var(--imp-space-3)';
  el.textContent = 'Loading replies…';
  el.hidden = true;
  return el;
}

/** Builds the `swarm.thread.close` widget command spec. */
export function buildThreadCloseCommand(closeThread: (restoreFocus?: boolean) => string): CommandSpec {
  return {
    id: 'swarm.thread.close',
    title: 'Close reply thread',
    description: 'Closes the active reply thread and restores focus to the originating message.',
    category: 'Chat',
    icon: 'x-circle',
    door: 'two-way',
    capabilities: ['ui.navigate'],
    argsSchema: {
      type: 'object',
      additionalProperties: false,
      properties: { restoreFocus: { type: 'boolean' } },
    },
    run: (args) => ({ closed: closeThread(args['restoreFocus'] !== false) }),
  };
}

export interface ThreadPromptAction {
  readonly key: string;
  readonly actionAttr: string;
  readonly optionId: string;
  readonly label: string;
  readonly pendingLabel: string;
  readonly variant: ButtonVariant;
  readonly title?: string;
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
  readonly tool: string | null;
  readonly command: string;
  readonly meta: string;
  readonly heading: string;
  readonly createdMs: number | null;
  readonly deadlineMs: number | null;
  readonly matchReason: 'thread' | 'standing_lead';
  readonly actions: readonly ThreadPromptAction[];
}

export interface ThreadPromptTimer {
  readonly text: string;
  readonly mode: 'countdown' | 'expired' | 'elapsed' | 'waiting';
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
}

export interface ThreadPromptsController {
  readonly el: HTMLElement;
  setActivity(snapshot: ThreadActivitySnapshot | null): void;
  clear(): void;
}

type Rec = Readonly<Record<string, unknown>>;

const isFin = (v: unknown): v is number => typeof v === 'number' && Number.isFinite(v);
const isRec = (v: unknown): v is Record<string, unknown> =>
  typeof v === 'object' && v !== null && !Array.isArray(v);
const str = (v: unknown): string => (typeof v === 'string' ? v.trim() : '');
const pick = (r: Rec | null | undefined, ...ks: string[]): string => {
  if (r) for (const k of ks) { const s = str(r[k]); if (s) return s; }
  return '';
};
const pickTs = (r: Rec | null | undefined, ...ks: string[]): number | null => {
  if (r) for (const k of ks) { const t = parseEpochMs(r[k]); if (t !== null) return t; }
  return null;
};
const tagVal = (tags: readonly string[], pre: string): string =>
  str(tags.find((t) => t.startsWith(pre))?.slice(pre.length));
const stripNode = (v: string): string => v.replace(/^node:/, '').trim();
const bareHandle = (raw: string): string => raw.trim().replace(/^@+/, '').replace(/^agent:/i, '').toLowerCase();
const canonAgentId = (raw: string): string => {
  const s = raw.trim().replace(/^@+/, '');
  return !s ? 'agent:lead' : (s.includes(':') ? s : `agent:${s}`);
};
const errText = (err: unknown, aborted: boolean | undefined, fb: string): string =>
  isAbortError(err) || aborted ? 'Cancelled' : (err instanceof Error && err.message.trim()) || fb;
const withStore = (path: string, storeId: string): string => {
  const s = storeId.trim();
  return !s || s === 'default' ? path : `${path}${path.includes('?') ? '&' : '?'}store_id=${encodeURIComponent(s)}`;
};

/** Normalizes an epoch-ms, epoch-second, or ISO-8601 timestamp into positive epoch ms. */
export function parseEpochMs(raw: unknown): number | null {
  if (typeof raw === 'number' && Number.isFinite(raw) && raw > 0) {
    return Math.trunc(raw < EPOCH_SEC_CUTOFF ? raw * 1000 : raw);
  }
  if (typeof raw === 'string') {
    const s = raw.trim();
    if (!s) return null;
    if (/^\d+(?:\.\d+)?$/.test(s)) return parseEpochMs(Number(s));
    const parsed = Date.parse(s);
    if (Number.isFinite(parsed) && parsed > 0) return Math.trunc(parsed);
  }
  return null;
}

function fmtCompactSecs(secs: number, keepSecsUnder = 60): string {
  const s = Math.max(0, Math.floor(secs));
  if (s < keepSecsUnder) return `${s}s`;
  const m = Math.floor(s / 60);
  const rem = s % 60;
  if (m < 60) return rem > 0 ? `${m}m ${rem}s` : `${m}m`;
  const h = Math.floor(m / 60);
  const rm = m % 60;
  return rm > 0 ? `${h}h ${rm}m` : `${h}h`;
}

/** Formats the live countdown or elapsed-wait badge for an inline permission prompt. */
export function formatPromptTimer(
  item: Pick<ThreadPermissionPrompt, 'deadlineMs' | 'createdMs'>,
  nowMs: number,
): ThreadPromptTimer {
  if (item.deadlineMs !== null) {
    const remMs = item.deadlineMs - nowMs;
    if (remMs <= 0) return { text: 'Expiring…', mode: 'expired', tone: 'danger' };
    const remSec = Math.ceil(remMs / 1000);
    return {
      text: `${fmtCompactSecs(remSec)} left`,
      mode: 'countdown',
      tone: remSec <= URGENT_COUNTDOWN_SECS ? 'danger' : 'warn',
    };
  }
  if (item.createdMs !== null && item.createdMs > 0) {
    const elSec = Math.max(0, Math.floor((nowMs - item.createdMs) / 1000));
    return { text: `Waiting ${fmtCompactSecs(elSec)}`, mode: 'elapsed', tone: 'warn' };
  }
  return { text: 'Waiting for you', mode: 'waiting', tone: 'warn' };
}

/** Formats the visible inline turn-stall banner copy (keeps `< 120s` in seconds, e.g. `90s`). */
export function formatStallMessage(stall: Pick<ThreadTurnStall, 'handle' | 'quietMs'>): string {
  const secs = Math.max(0, Math.floor(stall.quietMs / 1000));
  return `${escapeApprovalText(stall.handle)} has been quiet for ${fmtCompactSecs(secs, 120)} — still waiting or stuck`;
}

/** Mirrors `decision_commit.ts` quorum/command-policy guard so single-tap never bypasses policy. */
export function hasQuorumOrCommandPolicy(body: Rec): boolean {
  if (str(body['command_id'])) return true;
  if (body['approval_policy'] !== undefined && body['approval_policy'] !== null) return true;
  const rule = str(body['rule']).toLowerCase();
  if (rule && rule !== 'first') return true;
  const q = body['quorum_count'] ?? body['required_approvals'];
  if (typeof q === 'number' && Number.isFinite(q) && q > 1) return true;
  const cands = body['candidate_approvers'] ?? body['approvers'];
  if (Array.isArray(cands) && cands.length > 0) return true;
  return Boolean(str(body['proposed_by']) || str(body['proposed_controller']));
}

const readInboxKind = (body: Rec, tags: readonly string[]): string =>
  (str(body['inbox_kind']) || tagVal(tags, 'inbox_kind:') || str(body['kind'])).toLowerCase();
const readNodeStatus = (body: Rec, tags: readonly string[]): string =>
  (str(body['status']) || tagVal(tags, 'status:') || 'pending').toLowerCase();
const readNodeChannel = (body: Rec, tags: readonly string[]): string =>
  str(body['channel']) || tagVal(tags, 'channel:');

function isUnresolvedInboxNode(body: Rec, tags: readonly string[]): boolean {
  if (tags.some((t) => { const l = t.toLowerCase(); return l.startsWith('status:') && TERMINAL_STATUSES.has(l.slice(7).trim()); })) return false;
  const st = readNodeStatus(body, tags), ds = str(body['decision_status']).toLowerCase();
  return (st === 'pending' || st === 'open') && (!ds || ds === 'open' || ds === 'clarifying');
}

function toStoreRaw(n: NodeRecord): StoreRawNode | null {
  if (!n || n.deleted === true || !isRec(n.body) || !Array.isArray(n.tags)) return null;
  const extra = n as unknown as { readonly outEdges?: StoreRawNode['outEdges']; readonly inEdges?: StoreRawNode['inEdges'] };
  return {
    id: n.id,
    owner: typeof n.owner === 'string' ? n.owner : '',
    tags: n.tags,
    body: n.body,
    version: typeof n.version === 'number' && Number.isFinite(n.version) ? n.version : 0,
    updated_at: typeof n.updated_at === 'number' && Number.isFinite(n.updated_at) ? n.updated_at : 0,
    outEdges: Array.isArray(extra.outEdges) ? extra.outEdges : [],
    inEdges: Array.isArray(extra.inEdges) ? extra.inEdges : [],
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
  if (!m) return false;
  return (m.rootId ?? m.replyTo ?? m.id) === rootId;
}

function readActorMeta(actor: NodeRecord): Rec | null {
  if (!actor || actor.deleted === true || !isRec(actor.body)) return null;
  return isRec(actor.body['meta']) ? actor.body['meta'] : null;
}

function actorHandleOf(actor: NodeRecord): string {
  const b = isRec(actor.body) ? actor.body : null;
  return bareHandle(str(b?.['principal']) || str(b?.['handle']) || actor.id);
}

function actorActiveInThread(
  actor: NodeRecord,
  rootId: string,
  messagesById?: ReadonlyMap<string, Pick<GraphMessage, 'id' | 'rootId' | 'replyTo'>>,
): boolean {
  const b = isRec(actor.body) ? actor.body : null;
  const m = readActorMeta(actor);
  if (!b || !m) return false;
  const active = m['active_turn'] === true
    || str(b['status']).toLowerCase() === 'waiting_interaction'
    || str(m['active_phase']).toLowerCase() === 'waiting';
  if (!active) return false;
  const at = stripNode(str(m['active_thread']));
  if (at) return at === rootId;
  const an = stripNode(str(m['active_node']));
  if (an && isMessageInThread(an, rootId, messagesById)) return true;
  if (Array.isArray(m['active_nodes'])) {
    for (const raw of m['active_nodes']) {
      if (isMessageInThread(stripNode(str(raw)), rootId, messagesById)) return true;
    }
  }
  return false;
}

interface LeadThreadPresence {
  readonly activeHandles: ReadonlySet<string>;
  readonly activeSessions: ReadonlySet<string>;
  readonly otherThreadSessions: ReadonlySet<string>;
  readonly otherThreadHandles: ReadonlySet<string>;
}

function collectLeadPresence(
  rootId: string,
  actors: readonly NodeRecord[] | undefined,
  activity: ThreadActivitySnapshot | null | undefined,
  messagesById: ReadonlyMap<string, Pick<GraphMessage, 'id' | 'rootId' | 'replyTo'>> | undefined,
): LeadThreadPresence {
  const activeHandles = new Set<string>();
  const activeSessions = new Set<string>();
  const otherThreadSessions = new Set<string>();
  const otherThreadHandles = new Set<string>();
  const addLead = (raw: string): void => {
    if (isStandingLeadActor(raw)) activeHandles.add(bareHandle(raw));
  };
  if (activity && activity.rootId === rootId) {
    for (const a of activity.activity?.agents ?? []) addLead(a);
    for (const t of activity.turns ?? []) { addLead(t.handle); addLead(t.actorId); }
    if (activity.waiting) addLead(activity.waiting.agent);
    for (const [mid, w] of activity.waitingByMessage) {
      if (isMessageInThread(mid, rootId, messagesById)) addLead(w.agent);
    }
    for (const ow of activity.optimistic) {
      if (ow.rootId === rootId) addLead(ow.handle);
    }
  }
  for (const actor of actors ?? []) {
    const m = readActorMeta(actor);
    if (!m) continue;
    const h = actorHandleOf(actor);
    const sid = str(m['session_id']);
    const at = stripNode(str(m['active_thread']));
    if (actorActiveInThread(actor, rootId, messagesById)) {
      if (isStandingLeadActor(h)) {
        activeHandles.add(h);
        if (sid) activeSessions.add(sid);
      }
    } else if (m['active_turn'] === true && at && at !== rootId) {
      if (sid) otherThreadSessions.add(sid);
      if (isStandingLeadActor(h)) otherThreadHandles.add(h);
    } else if (sid && activeHandles.has(h) && !at) {
      activeSessions.add(sid);
    }
  }
  return { activeHandles, activeSessions, otherThreadSessions, otherThreadHandles };
}

function joinStrList(v: unknown): string {
  if (typeof v === 'string') return v.trim();
  if (!Array.isArray(v)) return '';
  const parts = v.filter((x): x is string => typeof x === 'string').map((x) => x.trim()).filter(Boolean);
  return parts.join(' ');
}

function extractCommandPreview(body: Rec, payload: Rec | null): string {
  const direct = joinStrList(body['command']);
  if (direct) return direct;
  const pv = payload?.['input_preview'];
  if (typeof pv === 'string' && pv.trim()) return pv.trim();
  if (isRec(pv)) {
    for (const k of CMD_PREVIEW_KEYS) {
      const s = joinStrList(pv[k]);
      if (s) return s;
    }
    const prog = str(pv['program']) || str(pv['executable']);
    const args = joinStrList(pv['args']);
    if (prog) return args ? `${prog} ${args}` : prog;
    for (const k of TARGET_PREVIEW_KEYS) {
      const s = str(pv[k]);
      if (s) return s;
    }
    if (args) return args;
  }
  return str(body['domain']) || str(body['target']);
}

const PERM_SPECS: readonly (readonly [string, readonly string[], string, string, string, ButtonVariant, boolean])[] = [
  ['allow_once', ['allow_once', 'allow', 'approve'], 'allow-once', 'Allow once', 'Allowing…', 'primary', true],
  ['allow_session', ['allow_session', 'always_allow'], 'allow-session', 'Allow session', 'Allowing…', 'secondary', false],
  ['deny', ['deny', 'reject', 'decline'], 'deny', 'Deny', 'Denying…', 'danger', true],
];

function buildDecisionActions(dec: CanonicalDecisionData, version: number, isPermission: boolean): ThreadPromptAction[] {
  const ver = version > 0 ? version : undefined;
  const mk = (opt: CanonicalDecisionData['options'][number], actionAttr: string, label: string, pendingLabel: string, variant: ButtonVariant): ThreadPromptAction => {
    const spec = buildCanonicalDecisionAction(dec, { kind: 'choose', option: opt }, ver);
    const title = str(opt.summary);
    return { key: opt.id, actionAttr, optionId: opt.id, label, pendingLabel, variant, ...(title ? { title } : {}), body: spec.body! };
  };
  if (isPermission) {
    const out: ThreadPromptAction[] = [];
    for (const [, ids, attr, label, pend, variant] of PERM_SPECS) {
      let hit: CanonicalDecisionData['options'][number] | undefined;
      for (const id of ids) if ((hit = dec.options.find((o) => o.id === id))) break;
      if (hit) out.push(mk(hit, attr, label, pend, variant));
    }
    if (out.length) return out;
  }
  return dec.options.slice(0, MAX_PLAIN_DECISION_OPTIONS).map((opt, idx) => {
    const isDeny = PERM_SPECS[2]![1].includes(opt.id);
    const isRecOpt = dec.recommended_option_id ? opt.id === dec.recommended_option_id : idx === 0 && !isDeny;
    return mk(opt, `choose-${opt.id}`, escapeApprovalText(opt.label || opt.id), 'Sending…', isDeny ? 'danger' : (isRecOpt ? 'primary' : 'secondary'));
  });
}

function readChoiceIds(body: Rec): string[] {
  const raw = Array.isArray(body['choices']) ? body['choices'] : (Array.isArray(body['options']) ? body['options'] : []);
  const out: string[] = [];
  for (const e of raw) {
    const id = typeof e === 'string' ? e.trim() : (isRec(e) ? str(e['id']) : '');
    if (id) out.push(id.toLowerCase());
  }
  return out;
}

function buildToolAccessActions(body: Rec, version: number): ThreadPromptAction[] {
  const choices = readChoiceIds(body);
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
  return createdMs !== null && isFin(t) && t > 0 ? createdMs + Math.trunc(t) : null;
}

/**
 * Selects unresolved inline permission / decision prompts scoped to the open Chat thread:
 * (a) explicitly linked to `rootId`, or (b) unbound standing `lead`/`lead-*` permission
 * prompts (no `task_id`, no `thread_id`) while a matching standing lead is active/waiting here.
 */
export function matchThreadPermissionPrompts(input: MatchThreadPromptsInput): ThreadPermissionPrompt[] {
  const rootId = input.rootId.trim();
  if (!rootId || input.nodes.length === 0) return [];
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
    const targetRef = stripNode(str(b['target_ref']));
    const bindingId = stripNode(str(m?.['binding_id']) || str(b['binding_id']));
    if (bindingId || raw.id.startsWith('inbox_decision_fw_') || targetRef.startsWith('flywheel_binding:')
      || targetRef.startsWith('lane:') || targetRef.startsWith('cos:')
      || str(b['draft_id']) || str(b['loop_run_id'])) {
      continue;
    }

    const ik = readInboxKind(b, raw.tags);
    const bk = str(b['blocked_kind']).toLowerCase();
    const isDecReq = ik === 'decision_request';
    const isToolReq = ik === 'tool_access_request' || ik === 'agent_permission';
    if (!isDecReq && !isToolReq) continue;
    const isPermission = isToolReq || bk === 'tool_access_request';

    const taskId = stripNode(str(b['task_id']) || str(m?.['task_id']));
    const nodeThreadId = stripNode(
      str(b['thread_id']) || str(b['origin_thread_id']) || str(m?.['thread_id']) || str(b['discussion_thread_id']),
    );
    const originMsgId = stripNode(str(b['origin_message_id']) || str(m?.['message_id']));
    const threadLinked = nodeThreadId
      ? nodeThreadId === rootId
      : Boolean(originMsgId && isMessageInThread(originMsgId, rootId, input.messagesById));
    if ((nodeThreadId && nodeThreadId !== rootId) || (!nodeThreadId && originMsgId && !threadLinked)) continue;

    if (taskId) {
      if (!threadLinked) continue;
      const tn = taskById.get(taskId);
      if (tn) {
        if (isFlywheelTask(tn) || isCosTask(tn)) continue;
        const tThread = stripNode(str(tn.body['origin_thread_id']) || str(tn.body['thread_id']));
        if (tThread && tThread !== rootId) continue;
      }
    }

    const kindForGate = isDecReq ? 'decision' : 'approval';
    if (!isChatPermissionInbox(raw, kindForGate, Boolean(taskId) || threadLinked, threadLinked)) continue;

    const actorRaw = str(b['agent_id']) || str(m?.['agent_id']) || str(b['requested_by'])
      || str(b['requester']) || str(b['principal']) || raw.owner;
    const sessionId = str(b['session_id']) || str(m?.['session_id']) || null;
    const turnId = str(b['turn_id']) || str(m?.['turn_id']) || null;
    const handle = bareHandle(actorRaw) || 'agent';

    let matchReason: 'thread' | 'standing_lead';
    if (threadLinked) {
      matchReason = 'thread';
    } else {
      if (!isPermission || taskId || nodeThreadId || originMsgId) continue;
      if (!isStandingLeadActor(actorRaw)) continue;
      const ch = readNodeChannel(b, raw.tags).toLowerCase();
      if (ch && threadCh && ch !== threadCh) continue;
      presence ??= collectLeadPresence(rootId, input.actors, input.activity, input.messagesById);
      if (sessionId && presence.otherThreadSessions.has(sessionId)) continue;
      const sessMatch = Boolean(sessionId && presence.activeSessions.has(sessionId));
      const exactMatch = presence.activeHandles.has(handle);
      const leadAliasMatch = presence.activeHandles.has('lead') && !presence.otherThreadHandles.has(handle);
      if (!sessMatch && !exactMatch && !leadAliasMatch) continue;
      matchReason = 'standing_lead';
    }

    let actions: ThreadPromptAction[];
    let dec: CanonicalDecisionData | undefined;
    if (isDecReq) {
      dec = projectCanonicalDecisionNode(raw) ?? projectLegacyDecisionNode(raw);
      if (!dec) continue;
      actions = buildDecisionActions(dec, raw.version, isPermission);
    } else {
      actions = buildToolAccessActions(b, raw.version);
    }
    if (actions.length === 0) continue;

    const payload = isRec(b['payload']) ? b['payload'] : null;
    const tool = str(payload?.['tool_name']) || str(b['tool']) || str(b['tool_name']) || str(b['action']) || null;
    const scope = str(payload?.['scope']) || str(b['scope']);
    const headline = dec?.headline || str(b['title']) || str(b['prompt']) || tool || 'Permission request';
    const rawCmd = isPermission ? (extractCommandPreview(b, payload) || tool || headline) : headline;
    const reason = isPermission ? (str(payload?.['reason']) || str(b['reason'])) : (dec?.context || str(b['context']));
    const metaParts: string[] = [];
    if (isPermission && tool && tool !== rawCmd) metaParts.push(`Tool: ${escapeApprovalText(tool)}`);
    if (isPermission && scope && scope !== rawCmd) metaParts.push(`Scope: ${escapeApprovalText(scope)}`);
    if (reason && reason !== rawCmd && reason !== headline) metaParts.push(escapeApprovalText(reason));

    const createdMs = pickTs(b, 'created_at_ms', 'created_at', 'updated_at_ms') ?? parseEpochMs(raw.updated_at);
    const deadlineMs = extractDeadlineMs(b, createdMs);
    const safeAgent = escapeApprovalText(handle);
    out.push({
      id: raw.id,
      version: raw.version,
      kind: isPermission ? 'approval' : 'decision',
      protocol: isDecReq ? 'decision' : 'tool_access',
      agent: safeAgent,
      agentHandle: handle,
      sessionId,
      turnId,
      tool,
      command: escapeApprovalText(rawCmd),
      meta: metaParts.join(' · '),
      heading: isPermission ? `${safeAgent} wants to run:` : `${safeAgent} needs a decision:`,
      createdMs,
      deadlineMs,
      matchReason,
      actions,
    });
  }

  out.sort((a, b) => (a.createdMs ?? 0) - (b.createdMs ?? 0) || a.id.localeCompare(b.id));
  return out;
}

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
  const quietMs = isFin(quietRaw) && quietRaw >= 0 ? Math.trunc(quietRaw) : null;
  const sinceMs = pickTs(detail, 'lastProgressMs', 'last_progress_ms', 'sinceMs', 'since_ms')
    ?? Math.max(1, nowMs - (quietMs ?? DEFAULT_TURN_STALL_MS));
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

/**
 * Resolves the inline 90s no-progress / stall banner for the open thread, plus the next
 * timestamp at which an active turn crosses `stallAfterMs` (for a single `setTimeout`).
 */
export function resolveThreadTurnStall(input: ResolveTurnStallInput): ResolveTurnStallResult {
  const rootId = input.rootId.trim();
  if (!rootId) return { stall: null, nextCheckMs: null };
  const threshold = input.stallAfterMs !== undefined && input.stallAfterMs > 0 ? input.stallAfterMs : DEFAULT_TURN_STALL_MS;
  const nowMs = input.nowMs;
  const actorByHandle = new Map<string, NodeRecord>();
  for (const a of input.actors ?? []) {
    if (a && a.deleted !== true) actorByHandle.set(actorHandleOf(a), a);
  }
  const hasPromptFor = (handle: string): boolean =>
    Boolean(input.pendingPrompts?.some((p) => p.agentHandle === handle || (handle === 'lead' && isStandingLeadActor(p.agentHandle))));

  const turns = input.activity && input.activity.rootId === rootId ? (input.activity.turns ?? []) : [];
  let primary: { actorId: string; handle: string; turnStartedMs: number; actor: NodeRecord | undefined } | null = null;
  if (turns.length > 0) {
    const t = turns[0]!;
    const h = bareHandle(t.handle || t.actorId) || 'agent';
    primary = {
      actorId: canonAgentId(t.actorId || h),
      handle: h,
      turnStartedMs: t.turnStartedMs > 0 ? t.turnStartedMs : t.startedMs,
      actor: actorByHandle.get(h),
    };
  } else {
    for (const a of input.actors ?? []) {
      const m = readActorMeta(a);
      if (!m || m['active_turn'] !== true || stripNode(str(m['active_thread'])) !== rootId) continue;
      const sm = readActorStallMeta(m);
      if (!sm.explicit) continue;
      const h = actorHandleOf(a) || 'agent';
      primary = {
        actorId: canonAgentId(a.id || h),
        handle: h,
        turnStartedMs: parseEpochMs(m['active_turn_started_ms']) ?? parseEpochMs(m['active_since_ms']) ?? nowMs,
        actor: a,
      };
      break;
    }
  }

  const mkRes = (
    key: string, actorId: string, handle: string, sessionId: string | null, turnId: string | null,
    lastProgressMs: number, explicit: boolean, reason: string,
  ): ResolveTurnStallResult => ({
    stall: { key, actorId, handle, sessionId, turnId, lastProgressMs, quietMs: Math.max(0, nowMs - lastProgressMs), explicit, reason },
    nextCheckMs: null,
  });
  const ev = input.stallSignal;
  const evMatches = Boolean(
    ev && (!ev.threadId || ev.threadId === rootId)
      && (!primary || !ev.agentId || bareHandle(ev.agentId) === primary.handle),
  );
  if (!primary) {
    if (!ev || !evMatches || ev.threadId !== rootId) return { stall: null, nextCheckMs: null };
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
  if (sm.progressMs !== null && sm.progressMs >= primary.turnStartedMs) lastProgressMs = Math.max(lastProgressMs, sm.progressMs);
  const tr = input.getTraceUpdatedAt?.(primary.handle) ?? input.getTraceUpdatedAt?.(primary.actorId);
  if (tr && !tr.done && tr.updatedAt >= primary.turnStartedMs - TRACE_SKEW_MS) lastProgressMs = Math.max(lastProgressMs, tr.updatedAt);
  for (const r of input.replies ?? []) {
    if (r.authorKind !== 'agent' || bareHandle(r.author) !== primary.handle) continue;
    const ts = Math.max(r.updatedAt || 0, r.createdAt || 0);
    if (ts >= primary.turnStartedMs) lastProgressMs = Math.max(lastProgressMs, ts);
  }
  const obs = input.observedProgressMs?.get(key);
  if (obs !== undefined && obs >= primary.turnStartedMs) lastProgressMs = Math.max(lastProgressMs, obs);

  const activeEv = ev && evMatches && lastProgressMs <= ev.receivedAtMs ? ev : null;
  const sessionId = activeEv?.sessionId
    || str(m?.['session_id'])
    || input.pendingPrompts?.find((p) => p.sessionId && p.agentHandle === primary!.handle)?.sessionId
    || null;
  const turnId = activeEv?.turnId || pick(m, 'active_turn_id', 'turn_id') || null;

  if (sm.explicit || activeEv) {
    const baseMs = activeEv
      ? (lastProgressMs > activeEv.sinceMs && lastProgressMs < activeEv.receivedAtMs ? lastProgressMs : activeEv.sinceMs)
      : (sm.sinceMs !== null && sm.sinceMs >= primary.turnStartedMs ? Math.max(sm.sinceMs, lastProgressMs) : lastProgressMs);
    return mkRes(key, primary.actorId, primary.handle, sessionId, turnId, baseMs, true, activeEv?.reason || sm.reason);
  }
  if (lastProgressMs <= 0 || hasPromptFor(primary.handle)) return { stall: null, nextCheckMs: null };
  if (nowMs - lastProgressMs >= threshold) {
    return mkRes(key, primary.actorId, primary.handle, sessionId, turnId, lastProgressMs, false, '');
  }
  return { stall: null, nextCheckMs: lastProgressMs + threshold };
}

async function readErrorBody(res: Response): Promise<{ readonly error: string; readonly statusField: string }> {
  const d: unknown = await res.json().catch(() => null);
  const r = isRec(d) ? d : null;
  return { error: pick(r, 'error', 'message') || `Request failed (HTTP ${res.status})`, statusField: str(r?.['status']).toLowerCase() };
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

function looksDirectStore(client: Pick<ImpClient, 'fetch'>, doc?: Document): boolean {
  const r = client as unknown as Rec;
  if (r['directStore'] === false) return false;
  if (r['directStore'] || r['mode'] === 'direct' || (typeof r['baseUrl'] === 'string' && r['baseUrl'].includes('/stores/'))) return true;
  return Boolean(doc?.querySelector?.('meta[name="imp-static-shell"][content="1"]'))
    && !doc?.querySelector?.('meta[name="imp-instance-id"]')?.getAttribute('content')?.trim();
}

/** Dispatches `POST /api/inbox/{id}/respond` for an inline permission or decision prompt action. */
export async function respondThreadPrompt(opts: {
  readonly prompt: Pick<ThreadPermissionPrompt, 'id'>;
  readonly action: Pick<ThreadPromptAction, 'body'>;
  readonly storeId?: string | undefined;
  readonly client?: Pick<ImpClient, 'fetch'> | undefined;
  readonly fetchFn?: typeof fetch | undefined;
  readonly signal?: AbortSignal | undefined;
  readonly nowMs?: number | undefined;
}): Promise<PromptRespondOutcome> {
  try {
    const res = await postJson(
      resolveClient(opts.client, opts.fetchFn),
      `/api/inbox/${encodeURIComponent(opts.prompt.id)}/respond`,
      opts.storeId ?? '',
      { ...opts.action.body, client_op_id: mintClientOpId(opts.nowMs ?? Date.now()) },
      opts.signal,
      opts.fetchFn,
    );
    if (res.ok) return { ok: true, status: res.status };
    const { error, statusField } = await readErrorBody(res);
    return { ok: false, status: res.status, alreadyTerminal: res.status === 409 && TERMINAL_STATUSES.has(statusField), error };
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
    if (looksDirectStore(cl, opts.doc)) {
      const direct = await (await import('./swarm_aux.js')).tryDirectSessionTurnCancel({
        client: cl, fetchFn: opts.fetchFn, storeId, clientOpId,
        handle: opts.stall.handle || opts.stall.actorId,
        sessionId: opts.stall.sessionId, turnId: opts.stall.turnId,
        rootId: opts.rootId, channel: opts.channel, signal: sig,
      });
      if (direct) return direct;
    }
    const { agentOrPoolApiPath } = await import('./agent_lifecycle.js');
    const res = await postJson(cl, `${agentOrPoolApiPath(opts.stall.actorId)}/stop`, storeId, {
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
      const { agentOrPoolApiPath } = await import('./agent_lifecycle.js');
      const rRes = await postJson(cl, `${agentOrPoolApiPath(opts.stall.actorId)}/resume`, storeId, { client_op_id: mintClientOpId(nowMs) }, opts.signal, opts.fetchFn);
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
    const { SWARM_REPLY_PATH } = await import('./swarm_direct.js');
    const res = await postJson(cl, SWARM_REPLY_PATH, storeId, {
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
  readonly timer: ImpBadge;
  readonly cmd: HTMLElement;
  readonly meta: HTMLParagraphElement;
  readonly err: HTMLParagraphElement;
  readonly actionsEl: HTMLDivElement;
  readonly buttons: Map<string, ImpButton>;
  actionsSig: string;
  prompt: ThreadPermissionPrompt;
}

const setText = (el: Node, text: string): void => { if (el.textContent !== text) el.textContent = text; };
const mkEl = <T extends HTMLElement>(doc: Document, tag: string, cls: string, part?: string, role?: string): T => {
  const e = doc.createElement(tag) as T;
  e.className = cls;
  if (part) e.dataset['part'] = part;
  if (role) e.setAttribute('role', role);
  return e;
};
const mkBtn = (doc: Document, action: string, label: string, variant: ButtonVariant): ImpButton => {
  const b = Object.assign(doc.createElement('imp-button') as ImpButton, { size: 'sm' as const, variant, textContent: label });
  b.dataset['action'] = action;
  return b;
};
const setBtnBusy = (b: ImpButton, dis: boolean, loading: boolean, label: string): void => {
  b.disabled = dis; b.loading = loading; setText(b, label);
};
const makeIcon = (doc: Document, name: string): ImpIcon => {
  const ic = Object.assign(mkEl<ImpIcon>(doc, 'imp-icon', 'swarm-thread-perm-icon'), { name, size: 'sm' as const });
  ic.setAttribute('aria-hidden', 'true');
  return ic;
};

/**
 * Binds the inline permission card stack + 90s turn-stall banner to a `swarm.thread` pane.
 * Opens the bounded `['inbox', 'status:pending']` query lazily only once a thread is open.
 */
export function bindThreadPrompts(opts: BindThreadPromptsOptions): ThreadPromptsController {
  const { doc, ctx, bus, feed, previewStore, now } = opts;
  const sig = ctx.signal;
  ensureThreadPromptsCss(doc);
  defineBadge(); defineButton(); defineDecisionCard(); defineIcon();

  const el = mkEl<HTMLElement>(doc, 'section', 'swarm-thread-prompts', 'thread-prompts');
  el.setAttribute('aria-label', 'Thread approvals and turn status');
  el.hidden = true;
  const srEl = mkEl<HTMLSpanElement>(doc, 'span', 'swarm-thread-prompts-sr', undefined, 'status');
  srEl.setAttribute('aria-live', 'polite');

  const stallEl = mkEl<HTMLDivElement>(doc, 'div', 'swarm-thread-stall', 'thread-stall-banner', 'region');
  stallEl.setAttribute('aria-label', 'Turn status');
  stallEl.hidden = true;
  const stallHead = mkEl<HTMLDivElement>(doc, 'div', 'swarm-thread-perm-head');
  const stallText = mkEl<HTMLSpanElement>(doc, 'span', 'swarm-thread-stall-text', 'thread-stall-text');
  stallHead.append(makeIcon(doc, 'alert-triangle'), stallText);
  const stallErr = mkEl<HTMLParagraphElement>(doc, 'p', 'swarm-thread-perm-err', undefined, 'alert');
  stallErr.hidden = true;
  const stallActions = mkEl<HTMLDivElement>(doc, 'div', 'swarm-thread-perm-actions');
  const cancelBtn = mkBtn(doc, 'cancel-turn', 'Cancel', 'secondary');
  const retryBtn = mkBtn(doc, 'retry-turn', 'Retry', 'primary');
  const dismissBtn = mkBtn(doc, 'dismiss-stall', 'Dismiss', 'ghost');
  dismissBtn.hidden = true;
  stallActions.append(cancelBtn, retryBtn, dismissBtn);
  stallEl.append(stallHead, stallErr, stallActions);
  el.append(srEl, stallEl);

  const activitySig = signal<ThreadActivitySnapshot | null>(null);
  const uiRev = signal(0);
  const stallEventSig = signal<TurnStallSignal | null>(null);
  const bump = (): void => { uiRev.value = uiRev.peek() + 1; };

  const cards = new Map<string, MountedCard>();
  const resolvedVersions = new Map<string, number>();
  const pendingAction = new Map<string, string>();
  const promptErrors = new Map<string, string>();
  const observedTurnSig = new Map<string, string>();
  const observedProgressMs = new Map<string, number>();
  const dismissedStalls = new Set<string>();
  const cancelledStalls = new Map<string, { readonly stall: ThreadTurnStall; readonly mode: 'turn_cancel' | 'stop'; readonly rootId: string }>();
  let stallPending: 'cancel' | 'retry' | null = null;
  let stallError = '';
  let activeStall: ThreadTurnStall | null = null;
  let activeStallCancelled: 'turn_cancel' | 'stop' | null = null;
  let lastStallAnnounced = '';
  let lastPromptIds = '';
  let lastRootId = '';
  let inboxQuery: ReadonlySignal<QueryResult<NodeRecord>> | null = null;
  let tickTimer: ReturnType<typeof setTimeout> | null = null;
  let stallTimer: ReturnType<typeof setTimeout> | null = null;

  const clearTick = (): void => { if (tickTimer !== null) { clearTimeout(tickTimer); tickTimer = null; } };
  const clearStallTimer = (): void => { if (stallTimer !== null) { clearTimeout(stallTimer); stallTimer = null; } };
  const clearTimers = (): void => { clearTick(); clearStallTimer(); };
  sig.addEventListener('abort', clearTimers, { once: true });

  const markResolved = (id: string, version: number): void => {
    resolvedVersions.set(id, Math.max(version, resolvedVersions.get(id) ?? 0));
    if (resolvedVersions.size > MAX_RESOLVED_CACHE) {
      const oldest = resolvedVersions.keys().next().value;
      if (oldest !== undefined) resolvedVersions.delete(oldest);
    }
    pendingAction.delete(id);
    promptErrors.delete(id);
  };

  const applyCardTimer = (c: MountedCard, nowMs: number): void => {
    const t = formatPromptTimer(c.prompt, nowMs);
    setText(c.timer, t.text);
    if (c.timer.tone !== t.tone) c.timer.tone = t.tone;
    if (c.timer.dataset['timerMode'] !== t.mode) c.timer.dataset['timerMode'] = t.mode;
  };

  const scheduleTick = (): void => {
    clearTick();
    if (sig.aborted || doc.hidden || el.hidden) return;
    const needTick = cards.size > 0 || (activeStall !== null && activeStallCancelled === null);
    if (!needTick) return;
    tickTimer = setTimeout(() => {
      tickTimer = null;
      if (sig.aborted || doc.hidden || el.hidden) return;
      const t = now();
      for (const c of cards.values()) applyCardTimer(c, t);
      if (activeStall && activeStallCancelled === null) {
        setText(stallText, formatStallMessage({ handle: activeStall.handle, quietMs: Math.max(0, t - activeStall.lastProgressMs) }));
      }
      scheduleTick();
    }, 1000);
  };

  const scheduleStallCheck = (nextMs: number | null, nowMs: number): void => {
    clearStallTimer();
    if (nextMs === null || sig.aborted || doc.hidden) return;
    const delay = Math.max(25, Math.min(MAX_TIMER_DELAY_MS, nextMs - nowMs + 25));
    stallTimer = setTimeout(() => {
      stallTimer = null;
      if (!sig.aborted) bump();
    }, delay);
  };

  const submitPromptAction = (prompt: ThreadPermissionPrompt, action: ThreadPromptAction): void => {
    if (sig.aborted || pendingAction.has(prompt.id)) return;
    pendingAction.set(prompt.id, action.key);
    promptErrors.delete(prompt.id);
    bump();
    const storeId = opts.getStoreId();
    void respondThreadPrompt({
      prompt,
      action,
      storeId,
      client: opts.client,
      fetchFn: opts.fetchFn,
      signal: sig,
      nowMs: now(),
    }).then((res) => {
      if (sig.aborted) return;
      if (res.ok || res.alreadyTerminal) {
        markResolved(prompt.id, prompt.version);
        doc.dispatchEvent?.(new CustomEvent(THREAD_TOOL_ACCESS_SYNC_EVENT, {
          detail: { kind: 'resolved', id: prompt.id, ...(storeId ? { storeId } : {}), source: 'swarm.thread' },
        }));
      } else {
        pendingAction.delete(prompt.id);
        promptErrors.set(prompt.id, res.error);
      }
      bump();
    });
  };

  const syncCard = (prompt: ThreadPermissionPrompt, nowMs: number): MountedCard => {
    let c = cards.get(prompt.id);
    if (!c) {
      const root = mkEl<ImpDecisionCard>(doc, 'imp-decision-card', 'swarm-thread-perm', 'thread-permission-card', 'region');
      root.dataset['inboxId'] = prompt.id;
      const head = mkEl<HTMLDivElement>(doc, 'div', 'swarm-thread-perm-head');
      const icon = makeIcon(doc, 'shield-alert');
      const title = mkEl<HTMLSpanElement>(doc, 'span', 'swarm-thread-perm-title', 'thread-permission-title');
      const timer = Object.assign(mkEl<ImpBadge>(doc, 'imp-badge', 'swarm-thread-perm-timer', 'thread-permission-timer'), {
        variant: 'soft' as const, size: 'sm' as const, tone: 'warn' as const,
      });
      head.append(icon, title, timer);
      const cmd = mkEl<HTMLElement>(doc, 'code', 'swarm-thread-perm-cmd', 'thread-permission-command');
      const meta = mkEl<HTMLParagraphElement>(doc, 'p', 'swarm-thread-perm-meta');
      const err = mkEl<HTMLParagraphElement>(doc, 'p', 'swarm-thread-perm-err', undefined, 'alert');
      meta.hidden = err.hidden = true;
      const actionsEl = mkEl<HTMLDivElement>(doc, 'div', 'swarm-thread-perm-actions');
      root.append(head, cmd, meta, err, actionsEl);
      c = { root, icon, title, timer, cmd, meta, err, actionsEl, buttons: new Map(), actionsSig: '', prompt };
      cards.set(prompt.id, c);
    }
    c.prompt = prompt;
    c.root.kind = prompt.kind;
    c.root.dataset['kind'] = prompt.kind;
    c.root.dataset['match'] = prompt.matchReason;
    c.root.setAttribute('aria-label', `${prompt.heading} ${prompt.command}`);
    const iconName = prompt.kind === 'approval' ? 'shield-alert' : 'hourglass';
    if (c.icon.name !== iconName) c.icon.name = iconName;
    setText(c.title, prompt.heading);
    setText(c.cmd, prompt.command);
    c.meta.hidden = !prompt.meta;
    setText(c.meta, prompt.meta);
    const errMsg = promptErrors.get(prompt.id) ?? '';
    c.err.hidden = !errMsg;
    setText(c.err, errMsg);
    applyCardTimer(c, nowMs);

    const aSig = prompt.actions.map((a) => `${a.key}:${a.label}:${a.variant}:${a.actionAttr}`).join('|');
    if (c.actionsSig !== aSig) {
      c.actionsSig = aSig;
      c.buttons.clear();
      const nodes: ImpButton[] = [];
      for (const act of prompt.actions) {
        const btn = mkBtn(doc, act.actionAttr, act.label, act.variant);
        btn.dataset['optionId'] = act.optionId;
        if (act.title) btn.title = act.title;
        const key = act.key, ref = c;
        btn.addEventListener('click', () => {
          const cur = ref.prompt.actions.find((x) => x.key === key);
          if (cur) submitPromptAction(ref.prompt, cur);
        }, { signal: sig });
        c.buttons.set(key, btn);
        nodes.push(btn);
      }
      c.actionsEl.replaceChildren(...nodes);
    }
    const busyKey = pendingAction.get(prompt.id) ?? null;
    if (busyKey) c.root.dataset['pending'] = 'true';
    else delete c.root.dataset['pending'];
    for (const act of prompt.actions) {
      const btn = c.buttons.get(act.key);
      if (btn) setBtnBusy(btn, busyKey !== null, busyKey === act.key, busyKey === act.key ? act.pendingLabel : act.label);
    }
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
  cancelBtn.addEventListener('click', () => runStallAction('cancel'), { signal: sig });
  retryBtn.addEventListener('click', () => runStallAction('retry'), { signal: sig });

  dismissBtn.addEventListener('click', () => {
    const st = activeStall;
    if (!st || stallPending) return;
    cancelledStalls.delete(st.key);
    dismissedStalls.add(st.key);
    stallError = '';
    bump();
  }, { signal: sig });

  if (!sig.aborted) {
    doc.addEventListener?.('visibilitychange', () => {
      if (sig.aborted) return;
      if (doc.hidden) clearTimers();
      else if (opts.threadIdSig.peek()) bump();
    }, { signal: sig });

    doc.addEventListener?.(THREAD_TOOL_ACCESS_SYNC_EVENT, (ev) => {
      const d = (ev as CustomEvent<unknown>).detail;
      if (!isRec(d) || str(d['source']) === 'swarm.thread' || str(d['kind']) !== 'resolved') return;
      const id = str(d['id']);
      if (!id) return;
      const evStore = str(d['storeId']);
      const curStore = opts.getStoreId().trim();
      if (evStore && curStore && evStore !== curStore) return;
      const cur = cards.get(id);
      markResolved(id, cur ? cur.prompt.version : 0);
      if (cur) bump();
    }, { signal: sig });

    doc.addEventListener?.(TURN_STALL_EVENT, (ev) => {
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
    }, { signal: sig });
  }

  const hideAll = (): void => {
    clearTimers();
    activeStall = null;
    activeStallCancelled = null;
    lastStallAnnounced = '';
    lastPromptIds = '';
    if (el.hidden && cards.size === 0 && stallEl.hidden) return;
    opts.preserveBottom(() => {
      for (const c of cards.values()) c.root.remove();
      cards.clear();
      stallEl.hidden = true;
      el.hidden = true;
      setText(srEl, '');
      return true;
    });
    opts.onChange?.();
  };

  effect(() => {
    void uiRev.value;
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
    }
    if (!inboxQuery) {
      inboxQuery = queryNodes(ctx.state, ['inbox', 'status:pending'], sig, undefined, { limit: THREAD_INBOX_QUERY_LIMIT });
    }
    const inboxNodes = inboxQuery.value.items;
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

    const nextIds = prompts.map((p) => p.id).join('\0');
    const prevIdSet = new Set(lastPromptIds ? lastPromptIds.split('\0') : []);
    let newestCard: HTMLElement | null = null;
    let layoutChanged = false;
    const shouldShow = prompts.length > 0 || shownStall !== null;
    const wasHidden = el.hidden;
    const wasStallHidden = stallEl.hidden;

    opts.preserveBottom(() => {
      const keep = new Set(prompts.map((p) => p.id));
      for (const [id, c] of cards) {
        if (!keep.has(id)) {
          c.root.remove();
          cards.delete(id);
          layoutChanged = true;
        }
      }
      for (const p of prompts) {
        const isNew = !prevIdSet.has(p.id);
        const c = syncCard(p, nowMs);
        if (c.root.parentElement !== el) {
          el.insertBefore(c.root, stallEl);
          layoutChanged = true;
        }
        if (isNew) newestCard = c.root;
      }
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
      if (wasHidden !== el.hidden || wasStallHidden !== stallEl.hidden) layoutChanged = true;
      return layoutChanged;
    });

    activeStall = shownStall;
    activeStallCancelled = shownCancelled;
    lastPromptIds = nextIds;
    if (newestCard) {
      (newestCard as HTMLElement).scrollIntoView?.({ block: 'nearest' });
    }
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
