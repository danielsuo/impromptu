// Lazy shared Chat approval UX: sticky above-omnibox approval bar (swarm.feed + swarm.thread),
// persisted resolved/expired inline permission cards, command expand toggle, Brief badge sync,
// and adopted logical CSS. Excluded from index.js static closure (+0 B entry JS, +0 B cold CSS).

import { escapeApprovalText } from '@imp/core/format.js';
import type { ImpClient } from '@imp/core/host/client.js';
import { type ReadonlySignal, effect, signal, untrack } from '@imp/core/reactive.js';
import type { NodeRecord } from '@imp/core/state.js';
import type { WidgetContext } from '@imp/core/widgets.js';
import type { BadgeTone, ImpBadge } from '@imp/components/badge.js';
import '@imp/components/button.js';
import type { ButtonVariant, ImpButton } from '@imp/components/button.js';
import {
  type ImpDecisionCard,
  type PermissionRule,
  type PermissionScopePicker,
  type PermissionScopeSelection,
  type PermissionsUiProvider,
  getPermissionsUiProvider,
  isCosDraftLinkedDecision,
  isShellToolName,
  requestPermissionsUiProvider,
} from '@imp/components/decision_card.js';
import type { ImpIcon } from '@imp/components/icon.js';
import {
  adoptCssOnce,
  commitInboxDecisionRespond,
  emitDocEvent,
  inboxKindOf,
  isChatPermissionInbox,
  isCosTask,
  isFlywheelTask,
  pendingDecisionFocus,
} from './brief_sources.js';
import { type SwarmSharedBus, navigateSwarm } from './bus.js';
import { isSwarmAuthBlocked } from './channel_mute.js';
import type { GraphMessage } from './graph.js';
import { BRIEF_DECIDE_EVENT } from './mention_mask.js';
import type { StoreRawNode } from './swarm_aux.js';
import { cleanStr as str, isRec, makeIcon as mkIc, parseDetailTs, readTagValue as tagVal, setText, stripNodeRef as stripNode } from './task_blocker.js';
import type { ThreadPermissionPrompt, ThreadPromptAction, ThreadPromptTimer } from './thread_prompts.js';

type Rec = Readonly<Record<string, unknown>>;

export const APPROVAL_SYNC_EVENT = 'imp-tool-access-sync';
export const OPEN_DECISION_EVENT = 'imp:open-decision';
const BRIEF_BADGE_SOURCE = 'swarm.approvals';
const INACTIVE_PANE_SEL = '[hidden],[data-pane-inactive="true"],[data-detail-hidden="true"]';
const MAX_RESOLVED_CARDS = 10;
const CMD_EXPAND_CHARS = 160;
const CMD_EXPAND_LINES = 3;
const ALLOW_ONCE_IDS = new Set('allow_once allow approve approved'.split(' '));
const ALLOW_SESSION_IDS = new Set('allow_session always_allow'.split(' '));
const DENY_IDS = new Set('deny denied reject rejected decline declined'.split(' '));
const CANCEL_IDS = new Set('cancelled canceled dropped'.split(' '));
const TIMEOUT_RE = /\btim(?:ed[\s_-]?out|eout)\b/i;

/**
 * Logical-CSS floating-omnibox clearance (matching quota.css desktop floor), inline
 * pending/resolved permission cards, sticky above-omnibox approval bar, and 90s stall
 * banner rules, attached once per Document via `adoptedStyleSheets`.
 */
export const THREAD_PROMPTS_CSS = `@layer widgets{
.swarm-thread{--_th-rb:var(--imp-reserve-bottom,0px);--_th-gap:var(--imp-space-4);--_th-sgap:var(--imp-space-4);--_th-agap:var(--imp-space-1);
>imp-feed:not(:has(~ :is(.swarm-thread-activity,.swarm-thread-prompts):not([hidden]))){--imp-reserve-bottom:var(--_th-rb);.imp-feed-log{padding-block-end:calc(var(--_th-gap) + var(--_th-rb))}.imp-feed-scroll{scroll-padding-block-end:calc(var(--_th-sgap) + var(--_th-rb))}}
>imp-feed:has(~ .swarm-thread-prompts:not([hidden])){--imp-reserve-bottom:0px}
>.swarm-thread-activity{padding-block-end:calc(var(--_th-agap) + var(--_th-rb));&:has(~ .swarm-thread-prompts:not([hidden])){padding-block-end:var(--imp-space-1)}&[data-phase='waiting']{.swarm-activity-dot{background:var(--imp-warn)}.swarm-activity-label{color:var(--imp-warn)}}}
>.swarm-thread-prompts{position:relative;flex:none;display:flex;flex-direction:column;gap:var(--imp-space-1);inline-size:100%;min-inline-size:0;max-block-size:60%;box-sizing:border-box;padding:var(--imp-space-1) var(--imp-space-2) calc(var(--_th-agap) + var(--_th-rb));scroll-padding-block-end:calc(var(--_th-sgap) + var(--_th-rb));border-block-start:var(--imp-border-width) solid var(--imp-border-subtle);background:var(--imp-surface-1);overflow:clip auto;overscroll-behavior-y:contain;font-variant-numeric:tabular-nums lining-nums}}
.swarm-feed{>imp-feed:has(~ .swarm-feed-approvals:not([hidden])){--imp-reserve-bottom:0px}
>.swarm-feed-approvals{--_fd-rb:var(--imp-reserve-bottom,0px);--_fd-gap:var(--imp-space-1);position:relative;flex:none;display:flex;justify-content:center;inline-size:100%;min-inline-size:0;box-sizing:border-box;padding:var(--imp-space-1) var(--imp-space-2) calc(var(--_fd-gap) + var(--_fd-rb));border-block-start:var(--imp-border-width) solid var(--imp-border-subtle);background:var(--imp-surface-1);font-variant-numeric:tabular-nums lining-nums;>.swarm-approval-bar{inline-size:100%;max-inline-size:calc(760px - var(--imp-space-6))}}}
@media (width > 768px){.swarm-thread[data-in-shell='true']:not([data-omnibox-docked] *){--_th-rb:max(var(--imp-reserve-bottom,0px),var(--imp-space-16));--_th-gap:var(--imp-space-8);--_th-sgap:var(--imp-space-6);--_th-agap:var(--imp-space-3)}.swarm-feed:is([data-in-shell='true'],[data-widget='workbench.shell'] *):not([data-omnibox-docked] *)>.swarm-feed-approvals{--_fd-rb:max(var(--imp-reserve-bottom,0px),var(--imp-space-16));--_fd-gap:var(--imp-space-3)}}
.swarm-thread-inline-prompts{display:flex;flex-direction:column;gap:var(--imp-space-1);inline-size:100%;min-inline-size:0;margin-block-start:var(--imp-space-1);padding-inline:var(--imp-space-2);box-sizing:border-box;font-variant-numeric:tabular-nums lining-nums}
.stp-sr{position:absolute;inset-block-start:0;inset-inline-start:0;inline-size:1px;block-size:1px;overflow:hidden;white-space:nowrap;clip-path:inset(50%);pointer-events:none}
.swarm-thread-perm,.swarm-thread-perm-resolved,.swarm-thread-stall,.swarm-approval-bar{--_c:var(--imp-warn);flex:none;display:flex;flex-direction:column;gap:var(--imp-space-1);padding:var(--imp-space-2);border:var(--imp-border-width) solid color-mix(in oklab,var(--_c) 48%,var(--imp-border));border-inline-start:3px solid var(--_c);border-radius:var(--imp-radius-md);background:var(--imp-surface-2);color:var(--imp-fg);box-sizing:border-box;min-inline-size:0}
.swarm-thread-perm{&:focus-visible{outline:2px solid var(--imp-focus-ring);outline-offset:-2px}&[data-kind='approval']{border:var(--imp-border-width) solid var(--imp-border);border-radius:var(--imp-radius-lg);.stp-t{font-weight:var(--imp-fw-regular);color:var(--imp-fg-muted);>strong{font-weight:var(--imp-fw-semibold);color:var(--imp-fg)}}.stp-cmd{background:var(--imp-surface-1)}}&[data-kind='decision']{--_c:var(--imp-accent);.stp-cmd{font-family:var(--imp-font-sans);line-height:var(--imp-lh-control)}}}
.swarm-thread-perm-resolved{--_c:var(--imp-fg-muted);gap:var(--imp-space-0h);padding:var(--imp-space-1) var(--imp-space-2);border-color:var(--imp-border-subtle);border-inline-start-color:var(--_c);background:var(--imp-surface-1);&:is([data-state='allowed'],[data-state='allowed_session']){--_c:var(--imp-ok)}&[data-state='denied']{--_c:var(--imp-danger)}.stp-t{font-weight:var(--imp-fw-medium);color:var(--imp-fg-muted)}.stp-cmd{max-block-size:3rem;color:var(--imp-fg-muted)}}
.swarm-thread-stall{padding-block:var(--imp-space-1);&[data-state='cancelled']{--_c:var(--imp-fg-muted);border-color:var(--imp-border);border-inline-start-color:var(--_c)}}
.swarm-approval-bar{flex-direction:row;flex-wrap:wrap;align-items:center;gap:0 var(--imp-space-2);padding:var(--imp-space-1) var(--imp-space-2);border:var(--imp-border-width) solid var(--imp-border);&[data-kind='decision']{--_c:var(--imp-accent);.sab-cmd{font-family:var(--imp-font-sans);line-height:var(--imp-lh-control)}}}
.sab-main{display:flex;align-items:center;gap:var(--imp-space-1);flex:1 1 13rem;min-inline-size:0}
.sab-t{flex:1 1 auto;min-inline-size:0;font-size:var(--imp-fs-xs);font-weight:var(--imp-fw-semibold);line-height:var(--imp-lh-control);overflow-wrap:anywhere}
.sab-cmd{flex:1 1 100%;min-inline-size:0;margin:0;padding:var(--imp-space-1) var(--imp-space-2);border:var(--imp-border-width) solid var(--imp-border-subtle);border-radius:var(--imp-radius-sm);background:var(--imp-surface-3);font:var(--imp-fs-2xs)/var(--imp-lh-code) var(--imp-font-mono);white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
.sab-act{display:flex;flex-wrap:wrap;align-items:center;gap:var(--imp-space-1);flex:none;max-inline-size:100%;margin-inline-start:auto}
.sab-e{flex:1 1 100%}
.stp-hd,.stp-act{display:flex;align-items:center;gap:var(--imp-space-1);min-inline-size:0}
.stp-act{flex-wrap:wrap;row-gap:0;>imp-button{max-inline-size:100%;padding-inline:6px;white-space:normal;overflow-wrap:anywhere;text-align:start}}
.stp-ic{flex:none;color:var(--_c)}
.stp-t,.stp-st{flex:1 1 auto;min-inline-size:0;font-size:var(--imp-fs-xs);font-weight:var(--imp-fw-semibold);line-height:var(--imp-lh-control);overflow-wrap:anywhere}
.stp-st{font-weight:var(--imp-fw-medium)}
.stp-tm{flex:none;white-space:nowrap}
.stp-tm-txt{font-size:var(--imp-fs-2xs);line-height:var(--imp-lh-control);color:var(--imp-fg-muted);&[data-timer-mode='resuming']{color:var(--imp-accent)}&[data-tone='danger']{color:var(--imp-danger)}}
.stp-cmd{display:block;margin:0;padding:var(--imp-space-1) var(--imp-space-2);border:var(--imp-border-width) solid var(--imp-border-subtle);border-radius:var(--imp-radius-sm);background:var(--imp-surface-3);font:var(--imp-fs-xs)/var(--imp-lh-code) var(--imp-font-mono);white-space:pre-wrap;overflow-wrap:anywhere;max-block-size:6.5rem;overflow-y:auto;min-inline-size:0;&[data-expanded='true']{max-block-size:none}}
.stp-exp{align-self:flex-start}
.stp-m,.stp-e{margin:0;font-size:var(--imp-fs-2xs);line-height:var(--imp-lh-control);color:var(--imp-fg-muted);overflow-wrap:anywhere}
.stp-e{padding:var(--imp-space-1) var(--imp-space-2);border-radius:var(--imp-radius-sm);background:var(--imp-danger-soft);color:var(--imp-on-danger-soft)}
@media (any-pointer: coarse),(width <= 768px){:is(.swarm-approval-bar,.swarm-thread-perm) imp-button{min-block-size:44px;min-inline-size:44px}.sab-act{margin-inline-start:0}@media (forced-colors:none){@media (any-pointer:coarse){.swarm-thread-perm,.swarm-approval-bar{padding-block-end:0}}}}
}`;

const styledDocs = new WeakSet<Document>();
export const ensureThreadPromptsCss = (doc: Document): void => adoptCssOnce(doc, styledDocs, THREAD_PROMPTS_CSS);

const low = (v: unknown): string => str(v).toLowerCase();
const bare = (raw: string): string => raw.trim().replace(/^@+/, '').replace(/^agent:/i, '').toLowerCase();
const isFin = (v: unknown): v is number => typeof v === 'number' && Number.isFinite(v);

export const mkEl = <T extends HTMLElement>(doc: Document, tag: string, cls: string, part?: string, role?: string): T => {
  const e = doc.createElement(tag) as T;
  e.className = cls;
  if (part) e.dataset['part'] = part;
  if (role) e.setAttribute('role', role);
  return e;
};
export const mkBtn = (doc: Document, action: string, label: string, variant: ButtonVariant): ImpButton => {
  const b = Object.assign(doc.createElement('imp-button') as ImpButton, { size: 'sm' as const, variant, textContent: label });
  b.dataset['action'] = action;
  return b;
};
export const setBtnBusy = (b: ImpButton, dis: boolean, loading: boolean, label: string): void => {
  b.disabled = dis; b.loading = loading; setText(b, label);
};
export const RESUMING_LABEL = 'Resuming…';
export function fmtCompactSecs(secs: number, keepSecsUnder = 60): string {
  const s = Math.max(0, Math.floor(secs));
  if (s < keepSecsUnder) return `${s}s`;
  const m = Math.floor(s / 60), rem = s % 60;
  if (m < 60) return rem ? `${m}m ${rem}s` : `${m}m`;
  const h = Math.floor(m / 60), rm = m % 60;
  return rm ? `${h}h ${rm}m` : `${h}h`;
}

/** Formats the live/paused, countdown, or elapsed-wait badge for an inline permission prompt. */
export function formatPromptTimer(
  item: Pick<ThreadPermissionPrompt, 'deadlineMs' | 'createdMs' | 'resumable' | 'paused' | 'liveUntilMs'>,
  nowMs: number,
  busy = false,
): ThreadPromptTimer {
  if (item.resumable) {
    if (item.paused || (item.liveUntilMs != null && item.liveUntilMs <= nowMs)) {
      return busy
        ? { text: RESUMING_LABEL, mode: 'resuming', tone: 'accent' }
        : { text: 'paused', mode: 'paused', tone: 'neutral' };
    }
    return { text: 'live', mode: 'live', tone: 'neutral' };
  }
  if (item.deadlineMs !== null) {
    const remMs = item.deadlineMs - nowMs;
    if (remMs <= 0) return { text: 'Expiring…', mode: 'expired', tone: 'danger' };
    const remSec = Math.ceil(remMs / 1000);
    return { text: `${fmtCompactSecs(remSec)} left`, mode: 'countdown', tone: remSec <= 15 ? 'danger' : 'warn' };
  }
  return item.createdMs && item.createdMs > 0
    ? { text: `Waiting ${fmtCompactSecs((nowMs - item.createdMs) / 1000)}`, mode: 'elapsed', tone: 'warn' }
    : { text: 'Waiting for you', mode: 'waiting', tone: 'warn' };
}

export const applyTimerBadge = (el: HTMLElement, t: ThreadPromptTimer): void => {
  setText(el, t.text);
  if ('tone' in el) {
    const bd = el as ImpBadge;
    if (bd.tone !== t.tone) bd.tone = t.tone;
  } else if (el.dataset['tone'] !== t.tone) {
    el.dataset['tone'] = t.tone;
  }
  if (el.dataset['timerMode'] !== t.mode) el.dataset['timerMode'] = t.mode;
};

export const makePromptIcon = (doc: Document, name: 'shield-alert' | 'alert-triangle' | 'check-circle' | 'x-circle' | 'hourglass'): ImpIcon => {
  const ic = mkIc(doc, name);
  ic.className = 'stp-ic';
  return ic;
};

/**
 * Strips a redundant `-<runtime_id>` suffix (e.g. `lead-claude` -> `lead`) only when
 * `principal` or `requested_by` names that exact non-generic `agent:<prefix>`.
 */
export function displayAgentHandle(handle: string, body: Rec, meta: Rec | null): string {
  const rt = low(body['runtime_id'] ?? meta?.['runtime_id']);
  if (!rt || !handle.endsWith(`-${rt}`)) return handle;
  for (const k of ['principal', 'requested_by'] as const) {
    const raw = str(body[k]);
    if (!/^agent:/i.test(raw)) continue;
    const p = bare(raw);
    if (p && p !== 'agents' && handle === `${p}-${rt}`) return p;
  }
  return handle;
}

/** Builds compact card metadata, surfacing `input_preview.description` and dropping redundant tool/`exact:<cmd>` labels. */
export function buildPromptMeta(
  isPermission: boolean,
  _tool: string | null,
  scope: string,
  rawCmd: string,
  headline: string,
  body: Rec,
  payload: Rec | null,
  decContext?: string,
): string {
  const pv = isRec(payload?.['input_preview']) ? payload['input_preview'] : null;
  const reason = isPermission
    ? (str(payload?.['reason']) || str(body['reason']) || str(pv?.['description']))
    : (decContext || str(body['context']));
  const parts: string[] = [];
  if (isPermission) {
    const cmdTrim = rawCmd.trim();
    const firstTok = cmdTrim.split(/\s+/, 1)[0] ?? '';
    if (scope && scope !== rawCmd && scope !== firstTok && low(scope) !== 'workspace' && scope.replace(/^exact:/i, '').trim() !== cmdTrim) {
      parts.push(`Scope: ${escapeApprovalText(scope)}`);
    }
  }
  if (reason && reason !== rawCmd && reason !== headline) parts.push(escapeApprovalText(reason));
  return parts.join(' · ');
}

/** Inserts or removes a `Show more` / `Show less` toggle only when a command exceeds the compact preview. */
export function syncCommandExpand(
  doc: Document,
  card: HTMLElement,
  cmdEl: HTMLElement,
  command: string,
  sig: AbortSignal,
): void {
  const isLong = command.length > CMD_EXPAND_CHARS || command.split('\n').length > CMD_EXPAND_LINES;
  let btn = card.querySelector<ImpButton>(':scope > [data-action="toggle-command"]');
  if (!isLong) {
    btn?.remove();
    delete cmdEl.dataset['expanded'];
    return;
  }
  if (!btn) {
    btn = mkBtn(doc, 'toggle-command', 'Show more', 'ghost');
    btn.className = 'stp-exp';
    btn.setAttribute('aria-expanded', 'false');
    const ref = btn;
    btn.addEventListener('imp-action', () => {
      const next = cmdEl.dataset['expanded'] !== 'true';
      if (next) cmdEl.dataset['expanded'] = 'true';
      else delete cmdEl.dataset['expanded'];
      ref.setAttribute('aria-expanded', String(next));
      setText(ref, next ? 'Show less' : 'Show more');
    }, { signal: sig });
    cmdEl.after(btn);
  }
}

export type ResolvedApprovalState = 'allowed' | 'allowed_session' | 'denied' | 'expired' | 'cancelled';

export interface ResolvedApprovalOutcome {
  readonly state: ResolvedApprovalState;
  readonly label: string;
  readonly tone: BadgeTone;
  readonly icon: 'check-circle' | 'x-circle' | 'hourglass';
}

export interface ResolvedThreadApproval extends ResolvedApprovalOutcome {
  readonly id: string;
  readonly rootId: string;
  readonly agent: string;
  readonly command: string;
  readonly tool: string | null;
  readonly createdMs: number | null;
}

const OUTCOMES: Record<ResolvedApprovalState, ResolvedApprovalOutcome> = {
  allowed: { state: 'allowed', label: 'Allowed', tone: 'ok', icon: 'check-circle' },
  allowed_session: { state: 'allowed_session', label: 'Allowed for session', tone: 'ok', icon: 'check-circle' },
  denied: { state: 'denied', label: 'Denied', tone: 'danger', icon: 'x-circle' },
  expired: { state: 'expired', label: 'Expired', tone: 'neutral', icon: 'hourglass' },
  cancelled: { state: 'cancelled', label: 'Cancelled', tone: 'neutral', icon: 'x-circle' },
};

/** Maps a submitted permission action to its immediate optimistic resolved outcome. */
export function outcomeFromAction(action: Pick<ThreadPromptAction, 'actionAttr' | 'optionId'>): ResolvedApprovalOutcome {
  if (action.actionAttr === 'allow-session' || ALLOW_SESSION_IDS.has(low(action.optionId))) return OUTCOMES.allowed_session;
  if (action.actionAttr === 'deny' || DENY_IDS.has(low(action.optionId))) return OUTCOMES.denied;
  if (action.actionAttr === 'allow-once' || ALLOW_ONCE_IDS.has(low(action.optionId))) return OUTCOMES.allowed;
  return { state: 'allowed', label: 'Resolved', tone: 'neutral', icon: 'check-circle' };
}

/** Classifies a terminal inbox permission node into its display outcome, or `null` if still open. */
export function classifyResolvedApproval(body: Rec, tags: readonly string[]): ResolvedApprovalOutcome | null {
  const st = (str(body['status']) || tagVal(tags, 'status:')).toLowerCase();
  const ds = low(body['decision_status']);
  const closeReason = str(body['close_reason']);
  const isOpen = (st === 'pending' || st === 'open') && (!ds || ds === 'open' || ds === 'clarifying')
    && !tags.some((t) => /^status:(?:responded|approved|denied|resolved|cancelled|canceled|expired|dropped|consumed)$/i.test(t.trim()));
  if (isOpen) return null;
  if (body['timed_out'] === true || st === 'expired' || ds === 'expired' || TIMEOUT_RE.test(closeReason)) {
    return OUTCOMES.expired;
  }
  const rawDec = isRec(body['decision']) ? body['decision']['verdict'] : body['decision'];
  const chosen = low(body['chosen_option_id'] ?? body['option_id'] ?? rawDec ?? body['verdict']);
  if (ALLOW_SESSION_IDS.has(chosen)) return OUTCOMES.allowed_session;
  if (ALLOW_ONCE_IDS.has(chosen) || st === 'approved') return OUTCOMES.allowed;
  if (DENY_IDS.has(chosen) || st === 'denied') return OUTCOMES.denied;
  if (CANCEL_IDS.has(st) || CANCEL_IDS.has(ds)) return OUTCOMES.cancelled;
  if (st === 'responded' || st === 'resolved' || ds === 'answered' || ds === 'resolved') {
    return { state: 'allowed', label: 'Resolved', tone: 'neutral', icon: 'check-circle' };
  }
  return null;
}

const parseTs = (v: unknown): number | null => {
  const s = str(v), n = /^\d+(?:\.\d+)?$/.test(s) ? Number(s) : v, p = parseDetailTs(n);
  return p === null ? null : Math.trunc(isFin(n) && p < 1e11 ? p * 1000 : p);
};

/** Projects persisted resolved/expired permission approvals for `rootId`, merged with optimistic resolutions. */
export function matchResolvedThreadApprovals(input: {
  readonly nodes: readonly NodeRecord[];
  readonly rootId: string;
  readonly messagesById?: ReadonlyMap<string, Pick<GraphMessage, 'id' | 'rootId' | 'replyTo'>> | undefined;
  readonly optimistic?: ReadonlyMap<string, ResolvedThreadApproval> | undefined;
  readonly pendingIds?: ReadonlySet<string> | undefined;
  readonly extractCommand: (body: Rec, payload: Rec | null) => string;
}): ResolvedThreadApproval[] {
  const rootId = input.rootId.trim();
  if (!rootId) return [];
  const byId = new Map<string, ResolvedThreadApproval>();
  for (const [id, item] of input.optimistic ?? []) {
    if (item.rootId === rootId && !input.pendingIds?.has(id)) byId.set(id, item);
  }
  for (const n of input.nodes) {
    if (!n || n.deleted === true || !isRec(n.body) || !Array.isArray(n.tags) || !n.tags.includes('inbox')) continue;
    if (input.pendingIds?.has(n.id) || n.body['body_truncated'] === true) continue;
    const raw: StoreRawNode = {
      id: n.id, owner: typeof n.owner === 'string' ? n.owner : '', tags: n.tags, body: n.body,
      version: isFin(n.version) ? n.version : 0, updated_at: isFin(n.updated_at) ? n.updated_at : 0,
      outEdges: [], inEdges: [],
    };
    const b = raw.body, m = isRec(b['metadata']) ? b['metadata'] : null;
    const tr = stripNode(b['target_ref']);
    if (isCosDraftLinkedDecision(raw) || isCosTask(raw) || isFlywheelTask(raw)
      || raw.id.startsWith('inbox_decision_fw_') || tr.startsWith('flywheel_binding:')
      || tr.startsWith('lane:') || tr.startsWith('cos:')) continue;
    const ik = inboxKindOf(raw);
    const isToolReq = ik === 'tool_access_request' || ik === 'agent_permission';
    if (!isToolReq && !(ik === 'decision_request' && low(b['blocked_kind']) === 'tool_access_request')) continue;
    const th = stripNode(str(b['thread_id']) || str(b['origin_thread_id']) || str(m?.['thread_id']) || b['discussion_thread_id']);
    const om = stripNode(str(b['origin_message_id']) || m?.['message_id']);
    const msg = om ? input.messagesById?.get(om) : undefined;
    const linked = th ? th === rootId : Boolean(om && (om === rootId || (msg && (msg.rootId ?? msg.replyTo ?? msg.id) === rootId)));
    if (!linked || !isChatPermissionInbox(raw, ik === 'decision_request' ? 'decision' : 'approval', true, true)) continue;
    const outcome = classifyResolvedApproval(b, raw.tags);
    if (!outcome) continue;
    const actorRaw = str(b['agent_id']) || str(m?.['agent_id']) || str(b['requested_by']) || str(b['principal']) || raw.owner;
    const handle = displayAgentHandle(bare(actorRaw) || 'agent', b, m);
    const payload = isRec(b['payload']) ? b['payload'] : null;
    const tool = str(payload?.['tool_name']) || str(b['tool']) || str(b['tool_name']) || str(b['action']) || null;
    const rawCmd = input.extractCommand(b, payload) || tool || str(b['title']) || 'Permission request';
    const createdMs = parseTs(b['created_at_ms']) ?? parseTs(b['created_at']) ?? parseTs(b['updated_at_ms']) ?? parseTs(raw.updated_at);
    byId.set(raw.id, {
      ...outcome, id: raw.id, rootId, agent: escapeApprovalText(handle),
      command: escapeApprovalText(rawCmd), tool, createdMs,
    });
  }
  const out = [...byId.values()].sort((a, b) => (a.createdMs ?? 0) - (b.createdMs ?? 0) || a.id.localeCompare(b.id));
  return out.length > MAX_RESOLVED_CARDS ? out.slice(out.length - MAX_RESOLVED_CARDS) : out;
}

/** Reconciles compact resolved/expired `<imp-decision-card>` receipts inside `container` before `anchor`. */
export function syncResolvedApprovalCards(
  doc: Document,
  container: HTMLElement,
  mounted: Map<string, ImpDecisionCard>,
  items: readonly ResolvedThreadApproval[],
  anchor: Node | null,
): boolean {
  let changed = false;
  const keep = new Set(items.map((i) => i.id));
  for (const [id, el] of mounted) {
    if (!keep.has(id)) { el.remove(); mounted.delete(id); changed = true; }
  }
  let cursor: Node | null = anchor;
  for (let i = items.length - 1; i >= 0; i--) {
    const item = items[i]!;
    let card = mounted.get(item.id);
    if (!card) {
      card = mkEl<ImpDecisionCard>(doc, 'imp-decision-card', 'swarm-thread-perm-resolved', 'thread-permission-resolved', 'group');
      card.kind = 'approval';
      card.dataset['inboxId'] = item.id;
      card.setAttribute('aria-disabled', 'true');
      const hd = mkEl<HTMLDivElement>(doc, 'div', 'stp-hd');
      const ic = makePromptIcon(doc, item.icon);
      const t = mkEl<HTMLSpanElement>(doc, 'span', 'stp-t', 'thread-permission-resolved-title');
      const bd = Object.assign(mkEl<ImpBadge>(doc, 'imp-badge', 'stp-tm', 'thread-permission-status'), {
        variant: 'soft' as const, size: 'sm' as const, tone: item.tone,
      });
      hd.append(ic, t, bd);
      const cmd = mkEl<HTMLElement>(doc, 'code', 'stp-cmd', 'thread-permission-resolved-command');
      card.append(hd, cmd);
      mounted.set(item.id, card);
    }
    card.dataset['state'] = item.state;
    const title = `${item.agent} requested to run:`;
    card.setAttribute('aria-label', `${title} ${item.command} — ${item.label}`);
    const ic = card.querySelector<ImpIcon>('.stp-ic');
    if (ic && ic.name !== item.icon) ic.name = item.icon;
    const t = card.querySelector<HTMLElement>('[data-part="thread-permission-resolved-title"]');
    if (t) setText(t, title);
    const bd = card.querySelector<ImpBadge>('[data-part="thread-permission-status"]');
    if (bd) { setText(bd, item.label); if (bd.tone !== item.tone) bd.tone = item.tone; }
    const cmd = card.querySelector<HTMLElement>('[data-part="thread-permission-resolved-command"]');
    if (cmd) setText(cmd, item.command);
    if (card.parentElement !== container || card.nextSibling !== cursor) { container.insertBefore(card, cursor); changed = true; }
    cursor = card;
  }
  return changed;
}

export { isShellToolName };
export const formatApprovalTool = (tool: string | null): string => {
  const t = str(tool);
  if (!t) return 'tool';
  return isShellToolName(t) ? 'shell' : escapeApprovalText(t);
};
const formatBarTool = (tool: string | null): string => (str(tool) ? formatApprovalTool(tool) : 'a tool');

export interface ApprovalBarState {
  readonly prompt: ThreadPermissionPrompt | null;
  readonly scope: 'active' | 'other' | 'feed';
  readonly extraCount: number;
  readonly busyKey: string | null;
  readonly error: string;
  readonly timer: ThreadPromptTimer | null;
  readonly hidden?: boolean;
}

export interface ApprovalBarController {
  readonly el: HTMLElement;
  readonly visible: Set<string>;
  readonly canWatch: boolean;
  watch(root: HTMLElement | null, els: readonly HTMLElement[]): void;
  update(state: ApprovalBarState): boolean;
  updateTimer(timer: ThreadPromptTimer | null): void;
}

/** Creates the compact sticky above-omnibox pending-approval bar shared by `swarm.thread` and `swarm.feed`. */
export function createApprovalBar(doc: Document, opts: {
  readonly signal: AbortSignal;
  readonly onReview: (prompt: ThreadPermissionPrompt, scope: ApprovalBarState['scope']) => void;
  readonly onAction: (prompt: ThreadPermissionPrompt, action: ThreadPromptAction, opener: HTMLElement) => void;
  readonly onVis?: () => void;
}): ApprovalBarController {
  const el = mkEl<HTMLDivElement>(doc, 'div', 'swarm-approval-bar', 'approval-bar', 'region');
  el.setAttribute('aria-label', 'Pending permission approval');
  el.hidden = true;
  const main = mkEl<HTMLDivElement>(doc, 'div', 'sab-main');
  const title = mkEl<HTMLSpanElement>(doc, 'span', 'sab-t', 'approval-bar-title');
  const timerEl: ImpBadge = Object.assign(mkEl<ImpBadge>(doc, 'imp-badge', 'stp-tm', 'approval-bar-timer'), {
    variant: 'soft' as const, size: 'sm' as const, tone: 'warn' as BadgeTone,
  });
  const moreEl = Object.assign(mkEl<ImpBadge>(doc, 'imp-badge', 'stp-tm', 'approval-bar-more'), {
    variant: 'soft' as const, size: 'sm' as const, tone: 'neutral' as const, hidden: true,
  });
  const icon = makePromptIcon(doc, 'shield-alert');
  main.append(icon, title, timerEl, moreEl);
  const cmdEl = mkEl<HTMLElement>(doc, 'code', 'sab-cmd', 'approval-bar-command');
  cmdEl.hidden = true;
  const errEl = mkEl<HTMLParagraphElement>(doc, 'p', 'stp-e sab-e', undefined, 'alert');
  errEl.hidden = true;
  const actEl = mkEl<HTMLDivElement>(doc, 'div', 'sab-act');
  const reviewBtn = mkBtn(doc, 'review-approval', 'Review', 'secondary');
  const allowBtn = mkBtn(doc, 'bar-allow-once', 'Allow', 'primary');
  const denyBtn = mkBtn(doc, 'bar-deny', 'Deny', 'secondary');
  actEl.append(reviewBtn, allowBtn, denyBtn);
  el.append(main, cmdEl, actEl, errEl);

  let cur: ThreadPermissionPrompt | null = null;
  let curScope: ApprovalBarState['scope'] = 'active';
  let allowAct: ThreadPromptAction | null = null;
  let denyAct: ThreadPromptAction | null = null;
  const syncAllow = (): void => {
    allowBtn.hidden = !allowAct || (curScope === 'feed' && Boolean(cur?.multiline || (!cmdEl.hidden && cmdEl.scrollWidth > cmdEl.clientWidth)));
  };
  if (typeof ResizeObserver === 'function') {
    const ro = new ResizeObserver(syncAllow);
    ro.observe(cmdEl);
    opts.signal.addEventListener('abort', () => ro.disconnect(), { once: true });
  }
  const on = (b: ImpButton, fn: () => void) => b.addEventListener('imp-action', fn, { signal: opts.signal });
  on(reviewBtn, () => { if (cur) opts.onReview(cur, curScope); });
  on(allowBtn, () => { syncAllow(); if (cur && allowAct && !allowBtn.hidden) opts.onAction(cur, allowAct, allowBtn); });
  on(denyBtn, () => { if (cur && denyAct) opts.onAction(cur, denyAct, denyBtn); });

  const updateTimer = (t: ThreadPromptTimer | null): void => {
    timerEl.hidden = !t;
    if (t) applyTimerBadge(timerEl, t);
  };

  const visible = new Set<string>();
  const canWatch = typeof IntersectionObserver === 'function';
  let io: IntersectionObserver | null = null;
  let ioRoot: HTMLElement | null = null;
  const dropIo = (): void => { io?.disconnect(); io = ioRoot = null; visible.clear(); };
  opts.signal.addEventListener('abort', dropIo, { once: true });

  return {
    el,
    visible,
    canWatch,
    watch(root, els) {
      if (!root || !els.length || !canWatch) { if (io || visible.size) dropIo(); return; }
      if (ioRoot !== root) {
        io?.disconnect(); ioRoot = root;
        io = new IntersectionObserver((es) => {
          let ch = false;
          for (const e of es) {
            const t = e.target as HTMLElement;
            const id = t.dataset['inboxId'];
            const v = e.isIntersecting;
            if (!t.isConnected) { io?.unobserve(t); continue; }
            if (id && visible.has(id) !== v) { if (v) visible.add(id); else visible.delete(id); ch = true; }
          }
          if (ch) opts.onVis?.();
        }, { root, threshold: 0.1 });
      }
      const keep = new Set(els.map((e) => e.dataset['inboxId'] || ''));
      for (const id of visible) if (!keep.has(id)) visible.delete(id);
      for (const e of els) io!.observe(e);
    },
    updateTimer,
    update(st: ApprovalBarState): boolean {
      const wasHidden = Boolean(el.hidden);
      cur = st.prompt;
      curScope = st.scope;
      if (!cur) {
        allowAct = denyAct = null;
        el.hidden = true;
        delete el.dataset['inboxId'];
        delete el.dataset['kind'];
        return !wasHidden;
      }
      const isDec = cur.kind === 'decision';
      el.hidden = Boolean(st.hidden);
      el.dataset['inboxId'] = cur.id;
      el.dataset['scope'] = st.scope;
      el.dataset['kind'] = cur.kind;
      el.setAttribute('aria-label', isDec ? 'Pending decision' : 'Pending permission approval');
      const icName = isDec ? 'hourglass' : 'shield-alert';
      if (icon.name !== icName) icon.name = icName;
      const where = cur.channel ? `#${escapeApprovalText(cur.channel)}` : 'another thread';
      const text = isDec
        ? (st.scope === 'other' ? `@${cur.agent} needs a decision in ${where}` : `@${cur.agent} needs a decision`)
        : (st.scope === 'other' ? `@${cur.agent} needs permission in ${where}` : `@${cur.agent} needs permission to run ${formatBarTool(cur.tool)}`);
      setText(title, text);
      updateTimer(st.timer);
      moreEl.hidden = st.extraCount <= 0;
      if (st.extraCount > 0) setText(moreEl, `+${st.extraCount}`);
      const showCmd = st.scope === 'feed' && Boolean(cur.command);
      cmdEl.hidden = !showCmd;
      if (showCmd) { setText(cmdEl, cur.command); cmdEl.title = cur.command; }
      errEl.hidden = !st.error;
      setText(errEl, st.error);
      // Never offer blind 1-tap Allow/Deny for another thread, a plain decision, or a confirm-gated action.
      const canAct = st.scope !== 'other' && !isDec;
      allowAct = canAct ? (cur.actions.find((a) => a.actionAttr === 'allow-once' && !a.confirm) ?? null) : null;
      denyAct = canAct ? (cur.actions.find((a) => a.actionAttr === 'deny' && !a.confirm) ?? null) : null;
      syncAllow();
      denyBtn.hidden = !denyAct;
      const revVar = isDec ? 'primary' : 'secondary';
      if (reviewBtn.variant !== revVar) reviewBtn.variant = revVar;
      const busy = st.busyKey !== null;
      const pl = (a: ThreadPromptAction, lbl: string) => st.busyKey === a.key ? (st.timer?.mode === 'resuming' ? RESUMING_LABEL : a.pendingLabel) : lbl;
      reviewBtn.disabled = busy;
      if (allowAct) setBtnBusy(allowBtn, busy, st.busyKey === allowAct.key, pl(allowAct, st.scope === 'feed' ? 'Allow once' : 'Allow'));
      if (denyAct) setBtnBusy(denyBtn, busy, st.busyKey === denyAct.key, pl(denyAct, 'Deny'));
      return wasHidden !== el.hidden;
    },
  };
}

interface BadgeCoord {
  briefOwned: boolean;
  lastEmitted: number | null;
  lastStoreId: string;
  readonly sources: Map<object, { count: number; storeId: string; csCount: number }>;
  flush(): void;
}
const badgeCoords = new WeakMap<Document, BadgeCoord>();

function getBadgeCoord(doc: Document): BadgeCoord {
  const c = badgeCoords.get(doc);
  if (c) return c;
  const coord: BadgeCoord = {
    briefOwned: false,
    lastEmitted: null,
    lastStoreId: 'default',
    sources: new Map(),
    flush() {
      if (coord.briefOwned) return;
      let best = 0, cs = 0, sid = coord.lastStoreId;
      for (const s of coord.sources.values()) {
        sid = s.storeId || sid;
        if (s.count > best) best = s.count;
        if (s.csCount > cs) cs = s.csCount;
      }
      const next = best > 0 && best > cs ? best : null;
      if (next === coord.lastEmitted && (next === null || sid === coord.lastStoreId)) return;
      coord.lastEmitted = next;
      coord.lastStoreId = sid;
      emitDocEvent(doc, BRIEF_DECIDE_EVENT, { count: next, storeId: sid, source: BRIEF_BADGE_SOURCE });
    },
  };
  doc.addEventListener?.(BRIEF_DECIDE_EVENT, (ev) => {
    const d = (ev as CustomEvent<unknown>).detail;
    if (!isRec(d) || d['source'] === BRIEF_BADGE_SOURCE) return;
    if (d['count'] === null) {
      coord.briefOwned = false;
      coord.lastEmitted = null;
      if (d['wipe'] !== true) coord.flush();
    } else {
      coord.briefOwned = true;
      coord.lastEmitted = null;
    }
  });
  badgeCoords.set(doc, coord);
  return coord;
}

/** Publishes a live Brief nav-badge floor for pending Chat approvals without overriding an active Brief pane. */
export function syncBriefApprovalBadge(
  doc: Document,
  token: object,
  count: number,
  storeId: string,
  chromeSummary: WidgetContext['chromeSummary'] | undefined,
  sig: AbortSignal,
): void {
  if (sig.aborted) return;
  const coord = getBadgeCoord(doc);
  if (!coord.sources.has(token)) {
    sig.addEventListener('abort', () => { coord.sources.delete(token); coord.flush(); }, { once: true });
  }
  const rawCs = chromeSummary?.peek()?.extras?.['brief_decide'];
  const csCount = isFin(rawCs) && rawCs > 0 ? Math.floor(rawCs) : 0;
  coord.sources.set(token, { count: Math.max(0, Math.floor(count)), storeId: storeId.trim() || 'default', csCount });
  coord.flush();
}

/** Navigates to the originating Chat thread (or Brief for unbound prompts) and queues decision-card focus. */
export function openApprovalTarget(
  doc: Document,
  bus: SwarmSharedBus,
  ctx: Pick<WidgetContext, 'dispatch' | 'state'>,
  prompt: ThreadPermissionPrompt,
  storeId: string,
  beforeNav?: () => void,
): void {
  beforeNav?.();
  const sid = storeId.trim();
  const det = { decisionId: prompt.id, nodeId: prompt.threadId || prompt.id, ...(sid ? { storeId: sid } : {}) };
  pendingDecisionFocus(doc, sid || undefined, det);
  if (prompt.threadId) {
    bus.threadOpenIntent.value = 'inspect';
    bus.restoreFocusTo.value = null;
    navigateSwarm(doc, bus, ctx, {
      view: 'chat',
      ...(prompt.channel ? { channel: prompt.channel } : {}),
      thread: prompt.threadId,
    });
    emitDocEvent(doc, OPEN_DECISION_EVENT, det);
  } else {
    void Promise.resolve(ctx.dispatch('workbench.navigate', { view: 'brief', item: `decision:inbox:${prompt.id}` })).catch(() => {});
  }
}

const isThreadPaneVisible = (doc: Document): boolean => {
  const th = doc.querySelector<HTMLElement>('.swarm-thread');
  return Boolean(th && !th.hidden && !th.closest(INACTIVE_PANE_SEL));
};

/** Lazily mounts the sticky above-omnibox approval bar inside `swarm.feed` once pending inbox items appear. */
export async function bindFeedApprovals(opts: {
  readonly doc: Document;
  readonly host: HTMLElement;
  readonly ctx: Pick<WidgetContext, 'state' | 'dispatch' | 'signal' | 'owner'> & Partial<Pick<WidgetContext, 'chromeSummary'>>;
  readonly bus: SwarmSharedBus;
  readonly inboxQuery: ReadonlySignal<{ readonly items: readonly NodeRecord[] }>;
  readonly taskQuery: ReadonlySignal<{ readonly items: readonly NodeRecord[] }>;
  readonly client?: ImpClient | undefined;
  readonly getStoreId?: (() => string) | undefined;
  readonly getThread: () => string;
  readonly getMsgs: () => ReadonlyMap<string, GraphMessage>;
  readonly beforeNav?: (() => void) | undefined;
  readonly onChange: () => void;
  readonly preserveBottom?: ((mutate: () => boolean) => boolean) | undefined;
}): Promise<void> {
  const { doc, host, ctx, bus } = opts;
  const sig = ctx.signal;
  if (sig.aborted) return;
  const tp = await import('./thread_prompts.js');
  if (sig.aborted) return;
  ensureThreadPromptsCss(doc);

  const wrap = mkEl<HTMLElement>(doc, 'section', 'swarm-feed-approvals', 'feed-approvals');
  wrap.setAttribute('aria-label', 'Pending approvals and decisions');
  wrap.hidden = true;
  const readSid = (): string => untrack(() => opts.getStoreId?.().trim() || ctx.state.sync?.peek().storeId?.trim() || '');
  const resolved = new Map<string, number>();
  const pending = new Map<string, string>();
  const errors = new Map<string, string>();
  const rev = signal(0);
  const bump = (): void => { rev.value = rev.peek() + 1; };
  const badgeToken = {};
  let shown: ThreadPermissionPrompt | null = null;
  let tick: ReturnType<typeof setTimeout> | null = null;
  const clearTick = (): void => { if (tick !== null) { clearTimeout(tick); tick = null; } };
  const armTick = (): void => {
    clearTick();
    if (sig.aborted || doc.hidden || wrap.hidden || !shown) return;
    tick = setTimeout(() => {
      tick = null;
      if (sig.aborted || doc.hidden || wrap.hidden || !shown) return;
      bar.updateTimer(formatPromptTimer(shown, Date.now(), pending.has(shown.id)));
      armTick();
    }, 1000);
  };

  const bar = createApprovalBar(doc, {
    signal: sig,
    onReview: (p) => openApprovalTarget(doc, bus, ctx, p, readSid(), opts.beforeNav),
    onAction: (p, act) => {
      if (sig.aborted || pending.has(p.id) || act.confirm) return;
      const sid = readSid();
      pending.set(p.id, act.key);
      errors.delete(p.id);
      bump();
      void tp.respondThreadPrompt({ prompt: p, action: act, storeId: sid, client: opts.client, signal: sig }).then((res) => {
        if (sig.aborted) return;
        pending.delete(p.id);
        if (res.ok || res.alreadyTerminal) {
          resolved.set(p.id, Math.max(p.version, resolved.get(p.id) ?? 0));
          emitDocEvent(doc, APPROVAL_SYNC_EVENT, { kind: 'resolved', id: p.id, ...(sid ? { storeId: sid } : {}), source: 'swarm.feed' });
        } else {
          errors.set(p.id, res.error);
        }
        bump();
      });
    },
  });
  wrap.appendChild(bar.el);
  host.appendChild(wrap);
  sig.addEventListener('abort', () => { clearTick(); wrap.remove(); }, { once: true });
  doc.addEventListener?.('visibilitychange', () => { if (doc.hidden) clearTick(); else bump(); }, { signal: sig });
  doc.addEventListener?.(APPROVAL_SYNC_EVENT, (ev) => {
    const d = (ev as CustomEvent<unknown>).detail;
    if (!isRec(d) || str(d['source']) === 'swarm.feed') return;
    const k = str(d['kind']);
    if (k === 'pane') { bump(); return; }
    if (k !== 'resolved') return;
    const id = str(d['id']), ds = str(d['storeId']), sid = readSid();
    if (!id || (ds && sid && ds !== sid)) return;
    resolved.set(id, Math.max(shown?.id === id ? shown.version : 0, resolved.get(id) ?? 0));
    pending.delete(id); errors.delete(id);
    bump();
  }, { signal: sig });

  effect(() => {
    void rev.value;
    void bus.route.value;
    const sync = ctx.state.sync?.value;
    const items = opts.inboxQuery.value.items;
    const tasks = items.length ? opts.taskQuery.value.items : [];
    const sid = readSid();
    const all = isSwarmAuthBlocked(sync)
      ? []
      : tp.matchPendingChatApprovals({ nodes: items, tasks, messagesById: opts.getMsgs(), resolvedVersions: resolved });
    syncBriefApprovalBadge(doc, badgeToken, all.length, sid, ctx.chromeSummary, sig);
    if (all.some((p) => p.kind === 'approval')) requestPermissionsUiProvider(doc);
    const activeTh = opts.getThread().trim();
    const hideActive = Boolean(activeTh && isThreadPaneVisible(doc));
    const visible = hideActive ? all.filter((p) => p.threadId !== activeTh) : all;
    const first = visible[0] ?? null;
    shown = first;
    const mutate = (): boolean => {
      const wasHidden = wrap.hidden;
      wrap.hidden = !first;
      const ch = bar.update({
        prompt: first,
        scope: 'feed',
        extraCount: Math.max(0, visible.length - 1),
        busyKey: first ? (pending.get(first.id) ?? null) : null,
        error: first ? (errors.get(first.id) ?? '') : '',
        timer: first ? formatPromptTimer(first, Date.now(), pending.has(first.id)) : null,
      });
      return ch || wasHidden !== wrap.hidden;
    };
    if (opts.preserveBottom ? opts.preserveBottom(mutate) : mutate()) opts.onChange();
    armTick();
  }, { signal: sig, owner: ctx.owner });
}

// ---------------------------------------------------------------------------
// Thin consumer seam over `packages/permissions/ui` (`PermissionsUiProvider`)
// ---------------------------------------------------------------------------

/**
 * Reconciles a Decision Card's action row, delegating approval cards to the
 * registered `PermissionsUiProvider` (`packages/permissions/ui`) when enabled
 * and falling back to plain action buttons when disabled or still loading.
 */
export function syncPermissionCardActions(
  doc: Document,
  sig: AbortSignal,
  c: {
    readonly root: HTMLElement;
    readonly actionsEl: HTMLDivElement;
    picker: PermissionScopePicker | null;
    pickerProvider: PermissionsUiProvider | null;
    readonly buttons: Map<string, ImpButton>;
    actionsSig: string;
    prompt: ThreadPermissionPrompt;
  },
  busyKey: string | null,
  resuming: boolean,
  onSubmit: (p: ThreadPermissionPrompt, a: ThreadPromptAction, btn: ImpButton, scope?: PermissionScopeSelection) => void,
  onScopeChange: () => void,
): void {
  const p = c.prompt;
  const prov = p.kind === 'approval' ? getPermissionsUiProvider(doc) : null;
  if (p.kind === 'approval' && !prov) requestPermissionsUiProvider(doc);
  if (c.pickerProvider !== prov) {
    c.picker?.toggle.remove();
    c.picker?.panel.remove();
    c.picker = null;
    c.pickerProvider = prov;
    c.actionsSig = '';
  }
  if (prov) {
    if (!c.picker) {
      const picker = prov.createScopePicker(doc, sig, () => {
        onScopeChange();
        if (!picker.panel.hidden) c.root.scrollIntoView?.({ block: 'nearest' });
      });
      c.picker = picker;
      c.root.appendChild(picker.panel);
    }
    const host = c as typeof c & { readonly picker: PermissionScopePicker };
    prov.syncCardActions(doc, sig, host, busyKey, resuming, onSubmit);
    return;
  }
  const aSig = `0|${p.actions.map((a) => `${a.key}:${a.label}:${a.variant}:${a.actionAttr}`).join('|')}`;
  if (c.actionsSig !== aSig) {
    c.actionsSig = aSig;
    c.buttons.clear();
    c.actionsEl.replaceChildren(...p.actions.map((act) => {
      const btn = mkBtn(doc, act.actionAttr, act.label, act.variant);
      btn.dataset['optionId'] = act.optionId;
      if (act.title) btn.title = act.title;
      const key = act.key;
      btn.addEventListener('imp-action', () => {
        const cur = c.prompt.actions.find((x) => x.key === key);
        if (cur) onSubmit(c.prompt, cur, btn);
      }, { signal: sig });
      c.buttons.set(key, btn);
      return btn;
    }));
  }
  if (busyKey) c.root.dataset['pending'] = 'true';
  else delete c.root.dataset['pending'];
  for (const act of p.actions) {
    const btn = c.buttons.get(act.key);
    if (btn) setBtnBusy(btn, busyKey !== null, busyKey === act.key, busyKey === act.key ? (resuming ? RESUMING_LABEL : act.pendingLabel) : act.label);
  }
}

/** Reconciles the inline Decision Card icon and `<strong>agent</strong> · tool` / decision heading. */
export function syncPromptCardHeader(
  doc: Document,
  icon: ImpIcon,
  title: HTMLSpanElement,
  prompt: ThreadPermissionPrompt,
): void {
  const isAppr = prompt.kind === 'approval';
  icon.hidden = isAppr;
  const iconName = isAppr ? 'shield-alert' : 'hourglass';
  if (icon.name !== iconName) icon.name = iconName;
  if (!isAppr) setText(title, prompt.heading);
  else if (title.textContent !== prompt.heading || title.firstElementChild?.tagName !== 'STRONG') {
    const who = doc.createElement('strong');
    who.textContent = prompt.agent;
    title.replaceChildren(who, ` · ${formatApprovalTool(prompt.tool)}`);
  }
}

/** Builds a durable `PermissionRule` via the registered `PermissionsUiProvider`, failing closed when absent. */
export function resolvePermissionScopeRule(
  doc: Document,
  prompt: ThreadPermissionPrompt,
  scope: PermissionScopeSelection,
  nowMs: number,
  clientOpId: string,
): { readonly ok: true; readonly rule: PermissionRule | null; readonly permissions: PermissionsUiProvider }
  | { readonly ok: false; readonly error: string } {
  const permissions = getPermissionsUiProvider(doc);
  if (!permissions) return { ok: false, error: 'Permissions plugin unavailable; allow once instead.' };
  const built = permissions.buildRule(prompt, scope, nowMs, clientOpId);
  return built.ok ? { ok: true, rule: built.rule, permissions } : built;
}

/**
 * Atomically resolves a pending inbox permission prompt AND bundles a durable
 * `PermissionRule` prepared by `PermissionsUiProvider` in one `/api/v1/commit`.
 */
export async function commitPermissionRespondWithRule(opts: {
  readonly client: Pick<ImpClient, 'fetch'>;
  readonly path: string;
  readonly body: Record<string, unknown>;
  readonly rule: PermissionRule;
  readonly permissions?: PermissionsUiProvider | null | undefined;
  readonly doc?: Document | undefined;
  readonly clientOpId: string;
  readonly nowMs: number;
  readonly storeId?: string | undefined;
  readonly signal?: AbortSignal | undefined;
  readonly fetchFn?: typeof fetch | undefined;
}): Promise<Response> {
  const sd = await import('./swarm_direct.js');
  const prov = opts.permissions ?? getPermissionsUiProvider(opts.doc);
  if (!prov) return sd.jsonResp(503, { code: 'E_UNAVAILABLE', error: 'Permissions plugin unavailable; cannot save permission rule.' });
  const hasCfg = 'directStore' in opts.client && (opts.client as { directStore?: unknown }).directStore !== undefined;
  const ds = await sd.resolveSwarmDirectStore(opts.client, !hasCfg && opts.storeId ? { storeId: opts.storeId } : undefined, opts.fetchFn);
  if (!ds) return sd.jsonResp(503, { code: 'E_UNAVAILABLE', error: 'Direct Store unavailable; cannot save permission rule.' });
  const principal = ds.principal?.includes(':') ? ds.principal : `human:${ds.principal || 'owner'}`;
  if (!principal.startsWith('human:')) {
    return sd.jsonResp(403, { code: 'E_FORBIDDEN', error: 'Only a human principal may save permission rules.' });
  }
  const meta = await sd.opMetaFor(opts.clientOpId);
  const sig = opts.signal ?? new AbortController().signal;
  const io = {
    storeId: ds.storeId,
    principal,
    clientOpId: opts.clientOpId,
    tsMs: meta.tsMs,
    signal: sig,
    readNode: (id: string, rs: AbortSignal) => sd.v1ReadNode(opts.client, ds, id, rs, opts.fetchFn, null),
    commit: async (b: Record<string, unknown>, cs: AbortSignal) => {
      const prd = await sd.v1ReadNode(opts.client, ds, prov.rulesNodeId, cs, opts.fetchFn);
      if (!prd.resp.ok) return { resp: prd.resp, data: prd.data };
      const prep = prov.prepareRuleCommit({
        node: prd.node ? { version: prd.node.version, body: prd.node.body } : null,
        readData: prd.data,
        rule: opts.rule,
        principal,
        nowMs: opts.nowMs,
      });
      if (!prep.ok) {
        const data = { code: prep.code, error: prep.error };
        return { resp: sd.jsonResp(prep.status, data), data };
      }
      return sd.v1Post(opts.client, ds, 'commit', {
        ...b,
        preconditions: [...(Array.isArray(b['preconditions']) ? b['preconditions'] : []), prep.precondition],
        ops: [...(Array.isArray(b['ops']) ? b['ops'] : []), prep.op],
      }, cs, opts.fetchFn);
    },
  };
  return commitInboxDecisionRespond(io, opts.path, opts.body);
}
