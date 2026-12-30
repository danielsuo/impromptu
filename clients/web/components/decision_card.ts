// <imp-decision-card> — Shared lazy Light-DOM decision/triage card primitive and pure DOM helpers.

import { isElementInert, isElementVisible } from '../core/focus';
import {
  PROTECTED_ROOT_APPROVALS_NODE_ID,
  type PolicyGrantSpec,
  deriveDecisionDiscussionThreadId,
  parsePolicyGrant,
} from './decision_commit';
import {
  type DictationTargetRegistration,
  OMNIBOX_SEND_ICON,
  attachSendFocusGuard,
  isImeComposing,
  makeIcon,
  registerDictationTarget,
  settleComposerFocusAfterSend,
  syncSendActionButton,
} from './omnibox_helpers';

export const IMP_DECISION_CARD_TAG = 'imp-decision-card' as const;

export type DecisionLineLabel =
  | 'From:'
  | 'Why:'
  | 'Decide:'
  | 'Fix:'
  | 'Options:'
  | 'Recommended:'
  | 'Trade-off:';

export interface DecisionLineOptions {
  readonly formatText?: (cleanText: string) => string;
  readonly labelClass?: string;
}

export interface DecisionPacketRow {
  readonly label: string;
  readonly text: string;
  readonly part?: string;
  readonly slot?: string;
  readonly primary?: boolean;
  readonly exactDedup?: boolean;
  readonly valueClass?: string;
}

export interface DecisionPacketData {
  readonly title?: string;
  readonly origin?: string;
  readonly why?: string;
  readonly question?: string;
  readonly fix?: string;
  readonly options?: string;
  readonly recommendation?: string;
  readonly downsides?: string;
  readonly rows?: readonly DecisionPacketRow[];
}

export interface RenderDecisionPacketOptions {
  readonly host?: HTMLElement;
  readonly part?: string;
  readonly embedded?: boolean;
  readonly layout?: 'inline' | 'stacked';
  readonly plainText?: boolean;
  readonly formatText?: (cleanText: string) => string;
  readonly renderValue?: (slot: string, hostEl: HTMLElement, text: string) => void;
  readonly labels?: {
    readonly origin?: string;
    readonly why?: string;
    readonly question?: string;
    readonly fix?: string;
    readonly options?: string;
    readonly recommendation?: string;
    readonly downsides?: string;
  };
}

const BaseEl = (typeof HTMLElement !== 'undefined' ? HTMLElement : class {}) as typeof HTMLElement;

export function normalizeDecisionText(raw: string): string {
  return raw.toLowerCase().replace(/\s+/g, ' ').trim();
}

export function isDuplicateDecisionText(candidate: string, shown: string, exact = false): boolean {
  const c = normalizeDecisionText(candidate);
  const s = normalizeDecisionText(shown);
  return Boolean(c && s && (exact ? c === s : (c === s || s.includes(c))));
}

function clearLine(el: HTMLElement): false {
  el.hidden = true;
  el.removeAttribute('title');
  delete el.dataset['lineSig'];
  if (el.firstChild) el.replaceChildren();
  return false;
}

/**
 * Updates a labeled or unlabeled decision-card line in place with `dataset.lineSig`
 * no-op DOM stability, `textContent`-only safety, and clean empty-state hiding.
 */
export function setDecisionLine(
  doc: Document,
  el: HTMLElement,
  label: string | null | undefined,
  text: string,
  opts: DecisionLineOptions = {},
): boolean {
  const clean = text.trim();
  if (!clean) return clearLine(el);
  const safe = (opts.formatText ? opts.formatText(clean) : clean).trim();
  if (!safe) return clearLine(el);
  el.hidden = false;
  el.title = safe;
  const lbl = label?.trim() ?? '';
  if (!lbl) {
    delete el.dataset['lineSig'];
    if (el.childNodes.length === 1 && el.firstChild?.nodeType === 3 && el.firstChild.nodeValue === safe) {
      return true;
    }
    el.textContent = safe;
    return true;
  }
  const keyClass = opts.labelClass?.trim() || 'imp-decision-card-key';
  const sig = `${lbl}\0${keyClass}\0${safe}`;
  if (el.dataset['lineSig'] === sig) return true;
  el.dataset['lineSig'] = sig;
  const keyEl = doc.createElement('span');
  keyEl.className = keyClass;
  keyEl.textContent = lbl;
  const textEl = doc.createElement('span');
  textEl.className = 'imp-decision-card-text';
  textEl.textContent = safe;
  el.replaceChildren(keyEl, doc.createTextNode(' '), textEl);
  return true;
}

/**
 * Renders a deduplicated decision/triage packet (`From`, `Why`, `Decide`/`Fix`,
 * `Options`, `Recommended`, `Trade-off`) in inline or stacked layout with optional
 * caller-provided rich-text value rendering and zero I/O.
 */
export function renderDecisionPacket(
  doc: Document,
  data: DecisionPacketData,
  opts: RenderDecisionPacketOptions = {},
): HTMLElement {
  const box = opts.host ?? doc.createElement('div');
  if (!opts.host) box.className = 'imp-decision-card-packet';
  const part = opts.part ?? 'decision-packet';
  if (part && !box.dataset['part']) box.dataset['part'] = part;
  if (opts.embedded) box.dataset['embedded'] = 'true';
  else delete box.dataset['embedded'];
  const layout = opts.layout ?? 'inline';
  if (layout === 'stacked') box.dataset['layout'] = 'stacked';
  else delete box.dataset['layout'];

  const fmt = (raw: string | undefined): string => {
    const clean = (raw ?? '').trim();
    if (!clean) return '';
    return (opts.formatText ? opts.formatText(clean) : clean).trim();
  };
  const titleText = fmt(data.title);
  const shown: string[] = titleText ? [titleText] : [];

  const candidates: DecisionPacketRow[] = [];
  if (data.rows) {
    for (const r of data.rows) candidates.push(r);
  } else {
    const lbls = opts.labels ?? {};
    const hasQ = Boolean(fmt(data.question));
    const hasFix = Boolean(fmt(data.fix));
    if (data.origin) {
      candidates.push({ label: lbls.origin ?? 'From:', text: data.origin, part: 'packet-origin', slot: 'decision:origin' });
    }
    if (data.why) {
      candidates.push({ label: lbls.why ?? 'Why:', text: data.why, part: 'packet-why', slot: 'decision:why' });
    }
    if (hasQ && data.question) {
      candidates.push({ label: lbls.question ?? 'Decide:', text: data.question, part: 'packet-question', slot: 'decision:question', primary: true });
    }
    if (hasFix && data.fix) {
      candidates.push({ label: lbls.fix ?? 'Fix:', text: data.fix, part: 'packet-fix', slot: 'decision:fix', primary: !hasQ, exactDedup: true });
    }
    if (data.options) {
      candidates.push({ label: lbls.options ?? 'Options:', text: data.options, part: 'packet-options', slot: 'decision:options', exactDedup: true });
    }
    if (data.recommendation) {
      candidates.push({
        label: lbls.recommendation ?? 'Recommended:',
        text: data.recommendation,
        part: 'packet-recommendation',
        slot: 'decision:rec',
        primary: !hasQ && !hasFix,
        exactDedup: true,
      });
    }
    if (data.downsides) {
      candidates.push({ label: lbls.downsides ?? 'Trade-off:', text: data.downsides, part: 'packet-tradeoff', slot: 'decision:tradeoff' });
    }
  }

  const children: HTMLElement[] = [];
  for (const row of candidates) {
    const valText = fmt(row.text);
    if (!valText) continue;
    if (shown.some((prev) => isDuplicateDecisionText(valText, prev, Boolean(row.exactDedup)))) continue;
    shown.push(valText);

    if (layout === 'stacked') {
      const wrap = doc.createElement('div');
      wrap.className = 'imp-decision-card-packet-row';
      if (row.part) wrap.dataset['part'] = row.part;
      const keyEl = doc.createElement('div');
      keyEl.className = 'imp-decision-card-key';
      keyEl.textContent = row.label;
      const valEl = doc.createElement('div');
      valEl.className = row.valueClass ? `imp-decision-card-value ${row.valueClass}` : 'imp-decision-card-value';
      if (row.primary) valEl.dataset['emphasis'] = 'primary';
      if (!opts.plainText && opts.renderValue) {
        opts.renderValue(row.slot ?? row.part ?? row.label, valEl, valText);
      } else {
        valEl.textContent = valText;
      }
      wrap.append(keyEl, valEl);
      children.push(wrap);
    } else {
      const p = doc.createElement('p');
      p.className = 'imp-decision-card-packet-line';
      if (row.part) p.dataset['part'] = row.part;
      if (row.primary) p.dataset['emphasis'] = 'primary';
      if (!opts.plainText && opts.renderValue) {
        if (row.label.trim()) {
          const keyEl = doc.createElement('span');
          keyEl.className = 'imp-decision-card-key';
          keyEl.textContent = row.label.trim();
          p.append(keyEl, doc.createTextNode(' '));
        }
        const valEl = doc.createElement('span');
        valEl.className = row.valueClass ? `imp-decision-card-value ${row.valueClass}` : 'imp-decision-card-value';
        opts.renderValue(row.slot ?? row.part ?? row.label, valEl, valText);
        p.append(valEl);
      } else {
        setDecisionLine(doc, p, row.label, valText);
      }
      children.push(p);
    }
  }

  box.replaceChildren(...children);
  if (opts.host) box.hidden = children.length === 0;
  return box;
}

export type CanonicalDecisionStatus =
  | 'open'
  | 'clarifying'
  | 'answered'
  | 'resolved'
  | 'superseded'
  | 'cancelled';

export type DecisionEvidenceKind = 'diff' | 'log' | 'link' | 'error' | 'thread';
export type DecisionOptionDoor = 'two_way' | 'one_way';

export interface CanonicalDecisionEvidence {
  readonly label: string;
  readonly kind: DecisionEvidenceKind;
  readonly url?: string;
  readonly snippet?: string;
}

export interface CanonicalDecisionOption {
  readonly id: string;
  readonly label: string;
  readonly summary?: string;
  readonly tradeoff?: string;
  readonly what_happens_next?: string;
  readonly door: DecisionOptionDoor;
}

export interface CanonicalDecisionClarification {
  readonly question: string;
  readonly asked_by: string;
  readonly asked_at_ms: number;
  readonly question_message_id?: string;
  readonly answer?: string;
  readonly answered_by?: string;
  readonly answered_at_ms?: number;
  readonly answer_message_id?: string;
}

export interface CanonicalDecisionData {
  readonly decision_id: string;
  readonly decision_status: CanonicalDecisionStatus;
  readonly headline: string;
  readonly context: string;
  readonly if_ignored?: string;
  readonly evidence: readonly CanonicalDecisionEvidence[];
  readonly technical_details?: string;
  readonly options: readonly CanonicalDecisionOption[];
  readonly recommended_option_id?: string;
  readonly recommendation_rationale?: string;
  readonly clarifications: readonly CanonicalDecisionClarification[];
  readonly snoozed_until_ms?: number;
  readonly discussion_thread_id?: string;
  readonly chosen_option_id?: string;
  readonly chosen_option_label?: string;
  readonly answer_text?: string;
  readonly close_reason?: string;
  readonly policy_grant?: PolicyGrantSpec;
}

export interface DecisionSnoozePreset {
  readonly id: '1h' | '4h' | 'tomorrow' | '1w';
  readonly label: string;
  readonly untilMs: number;
}

export interface DecisionActionSpec {
  readonly id: string;
  readonly label: string;
  readonly door: DecisionOptionDoor;
  readonly method: 'POST';
  readonly path: string;
  readonly body: Readonly<Record<string, unknown>>;
  readonly resolves?: boolean;
  readonly confirm?: { readonly title: string; readonly message: string; readonly confirm_label: string };
}

export interface RenderCanonicalDecisionOptions {
  readonly host?: HTMLElement;
  readonly hideHeadline?: boolean;
  readonly busy?: boolean;
  readonly legacy?: boolean;
  readonly channel?: string | undefined;
  readonly requestedBy?: string;
  readonly draft?: string;
  readonly expectedVersion?: number | undefined;
  readonly actions?: readonly { readonly id: string; readonly body?: Readonly<Record<string, unknown>> }[];
  readonly detail?: Readonly<Record<string, unknown>>;
  readonly snoozeMenuId?: string;
  readonly snoozeLabel?: string;
  readonly signal?: AbortSignal;
  readonly formatTime?: (ms: number) => string;
  readonly onDraftChange?: (value: string) => void;
  readonly onAction?: (spec: DecisionActionSpec, onDone?: (json: unknown) => void) => void | boolean | Promise<boolean>;
  readonly onChoose?: (option: CanonicalDecisionOption, note: string) => void | boolean | Promise<boolean>;
  readonly onAskQuestion?: (question: string) => void | boolean | Promise<boolean>;
  readonly onOtherDirection?: (text: string) => void | boolean | Promise<boolean>;
  readonly onDiscuss?: (message?: string) => void | boolean | Promise<boolean>;
  readonly onOpenThread?: ((threadId: string, channel?: string) => void) | undefined;
  readonly onPingLead?: () => void;
  readonly onSnooze?: (anchor: HTMLElement) => void;
}

export interface AnsweredDecisionLinks {
  readonly task_id?: string;
  readonly thread_id?: string;
  readonly inbox_id?: string;
  readonly channel?: string;
}

export interface AnsweredDecisionData {
  readonly id: string;
  readonly decision_status: CanonicalDecisionStatus;
  readonly headline: string;
  readonly requested_by?: string;
  readonly chosen_option_id?: string;
  readonly chosen_option_label?: string;
  readonly answer_text?: string;
  readonly answered_at_ms: number;
  readonly answered_by?: string;
  readonly agent_waiting_sla_exceeded: boolean;
  readonly route: string;
  readonly links: AnsweredDecisionLinks;
}

export interface AnsweredPingState {
  readonly label: string;
  readonly disabled: boolean;
}

export interface RenderAnsweredStripOptions {
  readonly host?: HTMLElement;
  readonly signal?: AbortSignal;
  readonly formatTime?: (ms: number) => string;
  readonly formatTitleTime?: (ms: number) => string;
  readonly pingState?: (item: AnsweredDecisionData, action: DecisionActionSpec) => AnsweredPingState | null | undefined;
  readonly onPingLead?: (item: AnsweredDecisionData, action: DecisionActionSpec) => void;
  readonly onOpen?: (item: AnsweredDecisionData) => void;
}

const EVIDENCE_KIND_LABEL: Readonly<Record<DecisionEvidenceKind, string>> = Object.freeze({
  diff: 'Diff',
  log: 'Log',
  link: 'Link',
  error: 'Error',
  thread: 'Thread',
});

const DISCUSS_PLACEHOLDER = 'Something else or discuss\u2026';
const RESOLVE_PLACEHOLDER = 'Custom reply to decide\u2026';
const OTHER_PLACEHOLDER = 'Something else\u2026';
const ASK_PLACEHOLDER = 'Ask a question\u2026';
const HOUR_MS = 3_600_000;

/** Returns the single shared Snooze preset menu (`1h` / `4h` / `Tomorrow 9 AM` / `1 week`). */
export function buildDecisionSnoozePresets(nowMs: number): readonly DecisionSnoozePreset[] {
  const d = new Date(nowMs);
  d.setDate(d.getDate() + 1);
  d.setHours(9, 0, 0, 0);
  if (d.getTime() <= nowMs + 4 * HOUR_MS) {
    d.setDate(d.getDate() + 1);
    d.setHours(9, 0, 0, 0);
  }
  return [
    { id: '1h', label: '1h', untilMs: nowMs + HOUR_MS },
    { id: '4h', label: '4h', untilMs: nowMs + 4 * HOUR_MS },
    { id: 'tomorrow', label: 'Tomorrow 9 AM', untilMs: d.getTime() },
    { id: '1w', label: '1 week', untilMs: nowMs + 168 * HOUR_MS },
  ];
}

export interface DecisionMenuLike extends HTMLElement {
  open: boolean;
  anchor: HTMLElement | string | null;
  placement: string;
  trigger: string;
  items: readonly unknown[];
  show(anchor: HTMLElement): void;
  hide(): void;
}

/** Creates a manual `<imp-menu>` configured for the shared decision snooze/options popover. */
export function createDecisionSnoozeMenu<T extends DecisionMenuLike = DecisionMenuLike>(
  doc: Document,
  part: string,
  signal: AbortSignal,
  aria = 'Snooze item',
): T {
  const m = el<T>(doc, 'imp-menu', '', part);
  m.placement = 'bottom-end';
  m.trigger = 'manual';
  m.setAttribute('aria-label', aria);
  m.addEventListener('imp-close', () => { m.anchor = null; }, { signal });
  return m;
}

/** Wires ARIA menu-trigger attributes on a button controlling `menu`. */
export function armDecisionMenuButton(btn: HTMLElement, menu: { readonly id: string }): void {
  btn.setAttribute('aria-haspopup', 'menu');
  btn.setAttribute('aria-expanded', 'false');
  if (menu.id) btn.setAttribute('aria-controls', menu.id);
}

/** Toggles the canonical `1h / 4h / Tomorrow 9 AM / 1 week` snooze menu on `anchor`. */
export function toggleDecisionSnoozeMenu(
  menu: DecisionMenuLike,
  anchor: HTMLElement,
  nowMs: number,
  onSnooze: (untilMs: number, label: string) => void,
): void {
  if (menu.open && menu.anchor === anchor) { menu.hide(); return; }
  menu.items = buildDecisionSnoozePresets(nowMs).map((p) => ({
    id: p.id,
    label: p.label,
    onSelect: () => { menu.hide(); onSnooze(p.untilMs, p.label); },
  }));
  menu.show(anchor);
}

/** Canonical icon name for a decision/brief action slot. */
export function resolveDecisionActionIcon(
  mode: string,
  dataAction: string,
  a?: { readonly id?: string; readonly door?: string },
): 'message-circle' | 'hourglass' | 'check-circle' | 'sliders' | 'arrow-right' | 'refresh-cw' | 'send' | 'play' | 'x' | 'check' {
  const id = a?.id ?? '';
  if (mode === 'reply') return 'message-circle';
  if (mode === 'snooze' || mode === 'snooze-tomorrow') return 'hourglass';
  if (dataAction === 'clear-wait' || id === 'clear_wait') return 'check-circle';
  if (dataAction === 'open-options') return 'sliders';
  if (mode === 'open-detail' || a?.door === 'read' || id === 'open') return 'arrow-right';
  return /^(?:retry|re_?run|kick_train|reset_breaker)$/.test(id) ? 'refresh-cw'
    : id === 'nudge' ? 'send'
    : id === 'run' || id === 'resume_train' || id === 'resume_dispatch' ? 'play'
    : id === 'reject' || id === 'deny' ? 'x' : 'check';
}

/** Validates a canonical decision evidence URL for safe `<a href>` rendering (no `javascript:`, `data:`, `//`, `/\`). */
export function sanitizeDecisionEvidenceUrl(raw: string | undefined): { readonly href: string; readonly external: boolean } | null {
  const trimmed = (raw ?? '').trim();
  if (!trimmed || /[\u0000-\u001f\u007f]/.test(trimmed)) return null;
  const lower = trimmed.toLowerCase();
  if (lower.startsWith('https://') || lower.startsWith('http://')) {
    return { href: trimmed, external: true };
  }
  const compact = lower.replace(/\s+/g, '');
  if (
    (compact.startsWith('/') && !compact.startsWith('//') && !compact.startsWith('/\\'))
    || compact.startsWith('?')
    || compact.startsWith('#')
  ) {
    return { href: trimmed, external: false };
  }
  return null;
}

/** Runtime guard checking whether an unknown payload is a canonical `BriefDecision` object. */
export function isCanonicalDecision(raw: unknown): raw is CanonicalDecisionData {
  if (typeof raw !== 'object' || raw === null || Array.isArray(raw)) return false;
  const r = raw as Record<string, unknown>;
  return typeof r['decision_id'] === 'string' && r['decision_id'].trim().length > 0
    && typeof r['decision_status'] === 'string'
    && typeof r['headline'] === 'string'
    && typeof r['context'] === 'string'
    && Array.isArray(r['options']);
}

/** Extracts the canonical decision inbox node's `expected_version` from actions or detail metadata. */
export function readDecisionExpectedVersion(
  actions: readonly { readonly id: string; readonly body?: Readonly<Record<string, unknown>> }[],
  detail?: Readonly<Record<string, unknown>>,
): number | undefined {
  for (const a of actions) {
    if (a.id === 'ask_question' || a.id.startsWith('option:')) {
      const v = a.body?.['expected_version'];
      if (typeof v === 'number' && Number.isInteger(v) && v >= 0) return v;
    }
  }
  const inb = detail?.['inbox'];
  if (typeof inb === 'object' && inb !== null && !Array.isArray(inb)) {
    const v = (inb as Record<string, unknown>)['version'];
    if (typeof v === 'number' && Number.isInteger(v) && v >= 0) return v;
  }
  return undefined;
}

function policyGrantApplies(g: PolicyGrantSpec, opt: CanonicalDecisionOption): boolean {
  return opt.door === 'one_way' && (!g.option_id || g.option_id === dcStr(opt.id));
}

function matchingPolicyGrant(
  decision: CanonicalDecisionData,
  opt: CanonicalDecisionOption,
): PolicyGrantSpec | null {
  if (opt.door !== 'one_way' || decision.policy_grant == null) return null;
  const parsed = parsePolicyGrant(decision.policy_grant);
  return typeof parsed !== 'string' && policyGrantApplies(parsed, opt) ? parsed : null;
}

function formatPolicyGrantDisclosure(g: PolicyGrantSpec): string {
  const roots = g.roots.join(', ');
  const noun = g.roots.length === 1 ? 'root' : 'roots';
  return `Grants protected ${noun} ${roots} for ${g.task_id} in ${PROTECTED_ROOT_APPROVALS_NODE_ID}.`;
}

/** Builds a `POST /api/inbox/{id}/respond` action spec for `decide`, `ask_question`, `other_direction`, or `start_discussion`. */
export function buildCanonicalDecisionAction(
  decision: CanonicalDecisionData,
  intent:
    | { readonly kind: 'choose'; readonly option: CanonicalDecisionOption; readonly note?: string }
    | { readonly kind: 'ask_question'; readonly question: string }
    | { readonly kind: 'other_direction'; readonly text: string }
    | { readonly kind: 'start_discussion'; readonly channel?: string; readonly message?: string; readonly clientOpId?: string },
  expectedVersion?: number,
): DecisionActionSpec {
  const path = `/api/inbox/${encodeURIComponent(decision.decision_id)}/respond`;
  const ver = expectedVersion !== undefined ? { expected_version: expectedVersion } : {};
  if (intent.kind === 'choose') {
    const opt = intent.option;
    const note = (intent.note ?? '').trim();
    const label = `Choose ${opt.label}`;
    return {
      id: `choose:${opt.id}`,
      label,
      door: opt.door === 'one_way' ? 'one_way' : 'two_way',
      method: 'POST',
      path,
      body: { action: 'decide', option_id: opt.id, ...(note ? { note } : {}), ...ver },
      ...(opt.door === 'one_way'
        ? {
            confirm: (() => {
              const base = opt.what_happens_next || opt.tradeoff || opt.summary || decision.context;
              const grant = matchingPolicyGrant(decision, opt);
              const message = grant
                ? (base.trim() ? `${formatPolicyGrantDisclosure(grant)} ${base.trim()}` : formatPolicyGrantDisclosure(grant))
                : base;
              return {
                title: `Confirm: ${opt.label}`,
                message,
                confirm_label: 'Confirm',
              };
            })(),
          }
        : {}),
    };
  }
  if (intent.kind === 'ask_question') {
    return {
      id: 'ask_question',
      label: 'Ask a question',
      door: 'two_way',
      method: 'POST',
      path,
      body: { action: 'ask_question', question: intent.question.trim(), ...ver },
      resolves: false,
    };
  }
  if (intent.kind === 'start_discussion') {
    const ch = dcStr(intent.channel);
    const msg = dcStr(intent.message);
    const op = dcStr(intent.clientOpId);
    return {
      id: 'start_discussion',
      label: 'Discuss',
      door: 'two_way',
      method: 'POST',
      path,
      body: { action: 'start_discussion', ...(ch ? { channel: ch } : {}), ...(msg ? { message: msg } : {}), ...(op ? { client_op_id: op } : {}), ...ver },
      resolves: false,
    };
  }
  return {
    id: 'other_direction',
    label: 'Something else\u2026',
    door: 'two_way',
    method: 'POST',
    path,
    body: { action: 'decide', other_direction: intent.text.trim(), ...ver },
  };
}

const dcStr = (v: unknown): string => (typeof v === 'string' ? v.trim() : '');

export * from './decision_commit';

/** Builds a non-resolving `Ping lead` POST spec for an `AnsweredDecisionData` row. */
export function buildAnsweredPingAction(item: AnsweredDecisionData): DecisionActionSpec {
  const tid = item.links.task_id?.trim();
  if (tid) {
    return {
      id: 'nudge',
      label: 'Ping lead',
      door: 'two_way',
      method: 'POST',
      path: `/api/tasks/${encodeURIComponent(tid)}/nudge`,
      body: {},
      resolves: false,
    };
  }
  const th = item.links.thread_id?.trim();
  const ch = item.links.channel?.trim();
  return {
    id: 'nudge',
    label: 'Ping lead',
    door: 'two_way',
    method: 'POST',
    path: '/api/reply',
    body: {
      body: `@lead Following up on answered decision: ${item.headline}`,
      ...(th ? { thread_id: th } : {}),
      ...(ch ? { channel: ch } : (!th ? { channel: 'main' } : {})),
      node_id: item.id,
      source_view: 'brief',
    },
    resolves: false,
  };
}

function el<T extends HTMLElement = HTMLElement>(doc: Document, tag: string, cls: string, part?: string): T {
  const n = doc.createElement(tag) as T;
  if (cls) n.className = cls;
  if (part) n.dataset['part'] = part;
  return n;
}

function setDisabled(node: HTMLElement, disabled: boolean): void {
  if (disabled) node.setAttribute('disabled', '');
  else node.removeAttribute('disabled');
}

function mkDcBadge(doc: Document, tone: string, text: string, part?: string): HTMLElement {
  const b = el(doc, 'imp-badge', 'imp-decision-card-badge', part);
  b.setAttribute('size', 'sm');
  b.setAttribute('tone', tone);
  b.textContent = text;
  return b;
}

function mkDcBtn(doc: Document, variant: string, action: string, label: string, cls = ''): HTMLElement {
  const b = el(doc, 'imp-button', cls);
  b.setAttribute('size', 'sm');
  b.setAttribute('variant', variant);
  b.dataset['action'] = action;
  b.textContent = label;
  return b;
}

function mkLabeledPara(
  doc: Document,
  cls: string,
  part: string,
  key: string,
  text: string,
  tag: 'p' | 'span' = 'p',
): HTMLElement {
  const p = el(doc, tag, cls, part);
  const k = el(doc, 'span', 'imp-decision-card-key');
  k.textContent = key;
  p.append(k, doc.createTextNode(` ${text}`));
  return p;
}

function bindEv(target: EventTarget, type: string, fn: (ev: Event) => void, signal?: AbortSignal): void {
  if (typeof target.addEventListener !== 'function') return;
  target.addEventListener(type, fn, signal ? { signal } : undefined);
}

type ComposerMode = 'discuss' | 'other' | 'ask';

function resolveComposerMode(
  opts: RenderCanonicalDecisionOptions,
  isOpen: boolean,
  discTid: string,
): ComposerMode | null {
  if (!isOpen) return null;
  if (!discTid && opts.onDiscuss) return 'discuss';
  if (opts.onOtherDirection) return 'other';
  if (opts.onAskQuestion) return 'ask';
  return null;
}

function composerPlaceholder(mode: ComposerMode, discTid: string): string {
  if (mode === 'discuss') return DISCUSS_PLACEHOLDER;
  if (mode === 'ask') return ASK_PLACEHOLDER;
  return discTid ? RESOLVE_PLACEHOLDER : OTHER_PLACEHOLDER;
}

interface CanonicalCardState {
  doc: Document;
  decisionId: string;
  sig: string;
  opts: RenderCanonicalDecisionOptions;
  isOpen: boolean;
  discTid: string;
  draft: string;
  composing: boolean;
  detailsOpen: boolean;
  otherErr: string;
  input: HTMLInputElement | null;
  compRoot: HTMLElement | null;
  compBar: HTMLElement | null;
  compMeta: HTMLElement | null;
  otherErrEl: HTMLElement | null;
  sendBtn: HTMLButtonElement | null;
  compAc: AbortController | null;
  dictReg: DictationTargetRegistration | null;
  detached: boolean;
  busyBtns: HTMLElement[];
  snoozeBtn: HTMLElement | null;
  pending: boolean;
}

const cardStates = new WeakMap<HTMLElement, CanonicalCardState>();

function disposeCardComposer(st: CanonicalCardState): void {
  st.dictReg?.dispose();
  st.dictReg = null;
  st.compAc?.abort();
  st.compAc = null;
}

function syncCardMeta(st: CanonicalCardState): void {
  const meta = st.compMeta;
  if (!meta) return;
  let allHidden = true;
  for (const child of Array.from(meta.children)) {
    if (!(child as HTMLElement).hidden) { allHidden = false; break; }
  }
  meta.hidden = allHidden;
}

function setCardErr(st: CanonicalCardState, msg: string): void {
  st.otherErr = msg;
  if (st.otherErrEl) { st.otherErrEl.textContent = msg; st.otherErrEl.hidden = !msg; }
  if (st.input) { if (msg) st.input.setAttribute('aria-invalid', 'true'); else st.input.removeAttribute('aria-invalid'); }
  syncCardMeta(st);
}

function syncCardDictation(st: CanonicalCardState): void {
  const want = Boolean(
    st.compRoot && st.sendBtn && st.input && st.compAc
    && !st.compAc.signal.aborted && !st.opts.signal?.aborted
    && !st.opts.busy && !st.detached,
  );
  if (!want) {
    if (st.dictReg) { st.dictReg.dispose(); st.dictReg = null; }
    return;
  }
  if (st.dictReg) return;
  st.dictReg = registerDictationTarget(
    st.doc,
    {
      root: st.compRoot!,
      insertBefore: st.sendBtn!,
      statusContainer: st.compMeta,
      inputs: [st.input!],
    },
    st.compAc!.signal,
  );
}

function stopCardDictationOnSend(st: CanonicalCardState): void {
  if (!st.compRoot || typeof CustomEvent !== 'function') return;
  st.compRoot.dispatchEvent(new CustomEvent('imp-before-submit', { bubbles: false }));
}

function syncCardSend(st: CanonicalCardState): void {
  if (!st.sendBtn) return;
  const dis = Boolean(st.opts.busy || st.pending);
  const text = (st.input ? st.input.value : st.draft).trim();
  const busy = String(st.pending);
  st.sendBtn.setAttribute('aria-busy', busy);
  st.sendBtn.dataset['busy'] = busy;
  if (st.compBar) st.compBar.setAttribute('aria-busy', busy);
  syncSendActionButton(st.sendBtn, dis || !text);
}

function syncCardBusy(st: CanonicalCardState): void {
  const dis = Boolean(st.opts.busy || st.pending);
  for (const b of st.busyBtns) setDisabled(b, dis);
  if (st.input) setDisabled(st.input, dis);
  syncCardSend(st);
  syncCardDictation(st);
}

function restoreSubmitTriggerFocus(trigger: HTMLElement | null | undefined): void {
  if (!trigger || !trigger.isConnected) return;
  const doc = trigger.ownerDocument;
  if (!doc) return;
  const ae = doc.activeElement;
  if (ae && ae !== doc.body && ae !== doc.documentElement) return;
  if ((trigger as HTMLButtonElement).disabled || trigger.hasAttribute('disabled')) return;
  if (isElementInert(trigger) || !isElementVisible(trigger)) return;
  trigger.focus?.({ preventScroll: true });
}

function runCardSubmit(
  st: CanonicalCardState,
  res: void | boolean | Promise<boolean>,
  clearOnOk: boolean,
  keepFocus?: boolean,
  trigger?: HTMLElement | null,
): void {
  const finish = (ok: boolean, asyncSettled: boolean): void => {
    if (clearOnOk && ok) {
      st.draft = '';
      if (st.input) st.input.value = '';
      setCardErr(st, '');
      st.opts.onDraftChange?.('');
    }
    syncCardBusy(st);
    if (clearOnOk && ok && keepFocus !== undefined) {
      settleComposerFocusAfterSend(st.input, st.sendBtn, keepFocus);
    } else if (asyncSettled && !ok) {
      restoreSubmitTriggerFocus(trigger);
    }
  };
  if (res && typeof (res as Promise<boolean>).then === 'function') {
    st.pending = true;
    syncCardBusy(st);
    void (res as Promise<boolean>).then(
      (ok) => { st.pending = false; finish(ok === true, true); },
      () => { st.pending = false; syncCardBusy(st); restoreSubmitTriggerFocus(trigger); },
    );
  } else if (res === true) {
    finish(true, false);
  }
}

function submitCardText(st: CanonicalCardState, keepFocus: boolean, trigger?: HTMLElement | null): void {
  if (st.pending || st.opts.busy || st.composing) return;
  const mode = resolveComposerMode(st.opts, st.isOpen, st.discTid);
  if (!mode) return;
  let text = (st.input ? st.input.value : st.draft).trim();
  if (!text) {
    setCardErr(st, mode === 'ask' ? 'Enter a question before sending.' : 'Enter a response before sending.');
    st.input?.focus?.({ preventScroll: true });
    return;
  }
  stopCardDictationOnSend(st);
  text = (st.input ? st.input.value : st.draft).trim();
  if (!text) return;
  setCardErr(st, '');
  const ae = st.doc.activeElement as HTMLElement | null;
  const trig = trigger ?? (ae && (ae === st.input || ae === st.sendBtn) ? ae : null);
  const res = mode === 'discuss'
    ? st.opts.onDiscuss?.(text)
    : mode === 'other'
      ? st.opts.onOtherDirection?.(text)
      : st.opts.onAskQuestion?.(text);
  runCardSubmit(st, res, true, mode === 'discuss' ? false : keepFocus, trig);
}

/**
 * Renders a canonical `Decision` into `host` when `raw` passes `isCanonicalDecision`,
 * or hides and clears `host` for legacy pre-canonical rows. Returns `true` when rendered.
 */
export function syncCanonicalDecisionHost(
  doc: Document,
  host: HTMLElement,
  raw: unknown,
  opts: Omit<RenderCanonicalDecisionOptions, 'host'> = {},
): boolean {
  if (!isCanonicalDecision(raw)) {
    const prev = cardStates.get(host);
    if (prev) disposeCardComposer(prev);
    host.hidden = true;
    delete host.dataset['dockSnooze'];
    cardStates.delete(host);
    if (host.firstChild) host.replaceChildren();
    return false;
  }
  renderCanonicalDecisionCard(doc, raw, { ...opts, host });
  return true;
}

/**
 * Renders a compact canonical `Decision` body (`headline` + header-tucked `Snooze`/`Ping lead`,
 * `context`, `if_ignored`, safe-URL `evidence[]` chips, collapsible `technical_details`, inline
 * `Clarifying` Q&A thread, a hairline-divided stack of untruncated 1-click `options[]` rows with
 * accent highlight strictly on `recommended_option_id`, and a single inline composer bar sharing
 * the Omnibox dictation mic & send helpers). Preserves draft, `<details>` open state, and focus
 * across unchanged re-renders.
 */
export function renderCanonicalDecisionCard(
  doc: Document,
  decision: CanonicalDecisionData,
  opts: RenderCanonicalDecisionOptions = {},
): HTMLElement {
  const onAct = opts.onAction;
  const expVer = opts.expectedVersion ?? (opts.actions ? readDecisionExpectedVersion(opts.actions, opts.detail) : undefined);
  const inbDet = opts.detail?.['inbox'];
  const isLegacy = opts.legacy ?? (typeof inbDet === 'object' && inbDet !== null && (inbDet as Record<string, unknown>)['legacy_decision'] === true);
  const baseCh = dcStr(opts.channel);
  const openTh = opts.onOpenThread;
  const abortSig = opts.signal;
  const effOpts: RenderCanonicalDecisionOptions = onAct
    ? {
        ...opts,
        onChoose: opts.onChoose ?? ((option, note) =>
          onAct(buildCanonicalDecisionAction(decision, { kind: 'choose', option, note }, expVer))),
        ...(!isLegacy && !opts.onAskQuestion
          ? { onAskQuestion: (question: string) => onAct(buildCanonicalDecisionAction(decision, { kind: 'ask_question', question }, expVer)) }
          : {}),
        ...((!isLegacy || decision.options.length === 0) && !opts.onOtherDirection
          ? { onOtherDirection: (text: string) => onAct(buildCanonicalDecisionAction(decision, { kind: 'other_direction', text }, expVer)) }
          : {}),
        ...(openTh && !opts.onDiscuss
          ? {
              onDiscuss: async (message?: string): Promise<boolean> => {
                const detTid = deriveDecisionDiscussionThreadId(decision.decision_id);
                const msg = dcStr(message);
                let resTid = detTid, resCh = baseCh;
                const sp = buildCanonicalDecisionAction(
                  decision,
                  { kind: 'start_discussion', ...(baseCh ? { channel: baseCh } : {}), ...(msg ? { message: msg } : {}), clientOpId: `disc-${detTid}` },
                  expVer,
                );
                const ok = await onAct(sp, (json) => {
                  if (typeof json !== 'object' || json === null) return;
                  const r = json as Record<string, unknown>;
                  const t = dcStr(r['discussion_thread_id']) || dcStr(r['thread_id']);
                  const c = dcStr(r['channel']);
                  if (t) resTid = t;
                  if (c) resCh = c;
                });
                if (ok !== false && !abortSig?.aborted) openTh(resTid, resCh || undefined);
                return ok !== false;
              },
            }
          : {}),
      }
    : opts;
  opts = effOpts;
  const box = opts.host ?? el(doc, 'div', 'imp-decision-card-body');
  if (!box.className) box.className = 'imp-decision-card-body';
  const stName = decision.decision_status;
  const isOpen = stName === 'open' || stName === 'clarifying';
  const discTid = dcStr(decision.discussion_thread_id);
  const isDisc = isOpen && Boolean(discTid);
  const chosenId = dcStr(decision.chosen_option_id);
  const chosenLbl = dcStr(decision.chosen_option_label);
  const ansText = dcStr(decision.answer_text);
  const closeReason = dcStr(decision.close_reason);
  box.dataset['part'] = 'canonical-decision';
  box.dataset['decisionId'] = decision.decision_id;
  box.dataset['decisionStatus'] = stName;
  if (isDisc) box.dataset['discussing'] = 'true'; else delete box.dataset['discussing'];
  box.hidden = false;

  let st = cardStates.get(box);
  const sameId = st?.decisionId === decision.decision_id;
  if (!st || !sameId) {
    if (st) disposeCardComposer(st);
    st = {
      doc,
      decisionId: decision.decision_id,
      sig: '',
      opts,
      isOpen,
      discTid,
      draft: opts.draft ?? '',
      composing: false,
      detailsOpen: false,
      otherErr: '',
      input: null,
      compRoot: null,
      compBar: null,
      compMeta: null,
      otherErrEl: null,
      sendBtn: null,
      compAc: null,
      dictReg: null,
      detached: false,
      busyBtns: [],
      snoozeBtn: null,
      pending: false,
    };
    cardStates.set(box, st);
  } else {
    st.doc = doc;
    st.opts = opts;
    st.isOpen = isOpen;
    st.discTid = discTid;
    if (st.input) st.draft = st.input.value;
    else if (opts.draft !== undefined) st.draft = opts.draft;
  }

  const evidence = Array.isArray(decision.evidence) ? decision.evidence : [];
  const options = Array.isArray(decision.options) ? decision.options : [];
  const qa = Array.isArray(decision.clarifications) ? decision.clarifications : [];
  const parsedPg = decision.policy_grant != null ? parsePolicyGrant(decision.policy_grant) : null;
  const policyGrant = parsedPg && typeof parsedPg !== 'string' ? parsedPg : null;
  const sig = JSON.stringify([
    decision.decision_id,
    stName,
    discTid,
    chosenId,
    chosenLbl,
    ansText,
    closeReason,
    decision.headline,
    decision.context,
    decision.if_ignored ?? '',
    evidence,
    decision.technical_details ?? '',
    options,
    decision.recommended_option_id ?? '',
    decision.recommendation_rationale ?? '',
    policyGrant,
    qa,
    Boolean(opts.hideHeadline),
    opts.requestedBy ?? '',
    Boolean(opts.onChoose),
    Boolean(opts.onAskQuestion),
    Boolean(opts.onOtherDirection),
    Boolean(opts.onDiscuss),
    Boolean(opts.onOpenThread),
    Boolean(opts.onPingLead),
    Boolean(opts.onSnooze),
    opts.snoozeMenuId ?? '',
    opts.snoozeLabel ?? '',
  ]);
  if (st.sig === sig && box.firstChild) {
    syncCardBusy(st);
    return box;
  }
  st.sig = sig;
  const cur = st;
  disposeCardComposer(cur);
  cur.snoozeBtn = cur.compRoot = cur.compBar = cur.compMeta = cur.otherErrEl = cur.sendBtn = null;
  const wasFocused = Boolean(cur.input && doc.activeElement === cur.input);
  const nodes: HTMLElement[] = [];
  const busyBtns: HTMLElement[] = [];
  const mkBanner = (part: string, tone: string, badge: string, text: string): HTMLElement => {
    const bn = el(doc, 'div', 'imp-decision-card-clarifying', part);
    if (tone !== 'info') bn.dataset['tone'] = tone;
    const msg = el(doc, 'span', 'imp-decision-card-clarifying-text');
    msg.textContent = text;
    bn.append(mkDcBadge(doc, tone, badge), msg);
    return bn;
  };
  const mkOpenThBtn = (variant: string): HTMLElement => {
    const b = mkDcBtn(doc, variant, 'open-discussion-thread', 'Open thread \u2192', 'imp-decision-card-thread-btn');
    b.dataset['threadId'] = discTid;
    bindEv(b, 'imp-action', () => { cur.opts.onOpenThread?.(discTid, dcStr(cur.opts.channel) || undefined); }, opts.signal);
    return b;
  };

  const headlineText = decision.headline.trim();
  const hasHead = !opts.hideHeadline && Boolean(headlineText);
  const hasHeadActs = isOpen && Boolean(opts.onPingLead || opts.onSnooze);
  const snzLbl = dcStr(opts.snoozeLabel) || 'Snooze';
  const dockSnooze = !hasHead && isOpen && Boolean(opts.onSnooze) && !opts.onPingLead && snzLbl === 'Snooze';
  if (dockSnooze) box.dataset['dockSnooze'] = 'true'; else delete box.dataset['dockSnooze'];

  let headActs: HTMLElement | null = null;
  if (hasHeadActs) {
    headActs = el(doc, 'div', 'imp-decision-card-head-actions', 'decision-head-actions');
    if (opts.onPingLead) {
      const ping = mkDcBtn(doc, 'ghost', 'ping-lead', 'Ping lead', 'imp-decision-card-head-btn');
      bindEv(ping, 'imp-action', () => { cur.opts.onPingLead?.(); }, opts.signal);
      headActs.appendChild(ping);
    }
    if (opts.onSnooze) {
      const snz = mkDcBtn(doc, 'ghost', 'snooze', snzLbl, 'imp-decision-card-head-btn');
      if (opts.snoozeMenuId) {
        snz.setAttribute('aria-haspopup', 'menu');
        snz.setAttribute('aria-expanded', 'false');
        snz.setAttribute('aria-controls', opts.snoozeMenuId);
      }
      snz.setAttribute('aria-label', `${snzLbl} ${headlineText || 'decision'}`);
      bindEv(snz, 'imp-action', () => { cur.opts.onSnooze?.(snz); }, opts.signal);
      cur.snoozeBtn = snz;
      headActs.appendChild(snz);
    }
  }

  if (hasHead) {
    const h = el(doc, 'h3', 'imp-decision-card-headline', 'decision-headline');
    h.textContent = headlineText;
    if (headActs) {
      const headRow = el(doc, 'div', 'imp-decision-card-head', 'decision-head');
      headRow.append(h, headActs);
      nodes.push(headRow);
    } else {
      nodes.push(h);
    }
  } else if (headActs) {
    nodes.push(headActs);
  }

  if (!isOpen) {
    const isAns = stName === 'answered' || stName === 'resolved';
    const badge = stName === 'resolved' ? 'Resolved' : stName === 'answered' ? 'Answered' : stName === 'superseded' ? 'Superseded' : 'Cancelled';
    const optLbl = chosenLbl || (chosenId ? options.find((o) => o.id === chosenId)?.label ?? chosenId : '');
    const body = isAns
      ? (optLbl ? (ansText && !isDuplicateDecisionText(ansText, optLbl, true) ? `${optLbl} \u2014 \u201c${ansText}\u201d` : optLbl) : (ansText ? `\u201c${ansText}\u201d` : 'Decision recorded.'))
      : (closeReason || 'Closed without action.');
    const bn = mkBanner('decision-resolved-banner', isAns ? 'ok' : 'neutral', badge, body);
    if (discTid && opts.onOpenThread) bn.appendChild(mkOpenThBtn('ghost'));
    nodes.push(bn);
  } else {
    if (isDisc) {
      const bn = mkBanner('decision-discussing-banner', 'info', 'Discussing', 'Thread open');
      if (opts.onOpenThread) bn.appendChild(mkOpenThBtn('ghost'));
      nodes.push(bn);
    }
    if (stName === 'clarifying' && (!isDisc || qa.some((c) => !dcStr(c.answer)))) {
      const who = dcStr(opts.requestedBy) || 'lead';
      nodes.push(mkBanner('decision-clarifying-banner', 'info', 'Clarifying', `Waiting for ${who}'s answer.`));
    }
  }

  const ctxText = decision.context.trim();
  if (ctxText) {
    const p = el(doc, 'p', 'imp-decision-card-context', 'decision-context');
    p.textContent = ctxText;
    nodes.push(p);
  }

  const ifIgn = (decision.if_ignored ?? '').trim();
  if (ifIgn) {
    nodes.push(mkLabeledPara(doc, 'imp-decision-card-callout', 'decision-if-ignored', 'If you do nothing:', ifIgn));
  }

  if (evidence.length) {
    const evRow = el(doc, 'div', 'imp-decision-card-evidence', 'decision-evidence');
    for (const ev of evidence) {
      const lbl = (ev.label ?? '').trim();
      if (!lbl) continue;
      const safe = sanitizeDecisionEvidenceUrl(ev.url);
      const chip = safe
        ? el<HTMLAnchorElement>(doc, 'a', 'imp-decision-card-evidence-chip', 'decision-evidence-chip')
        : el<HTMLSpanElement>(doc, 'span', 'imp-decision-card-evidence-chip', 'decision-evidence-chip');
      chip.dataset['evidenceKind'] = ev.kind;
      if (safe) {
        chip.setAttribute('href', safe.href);
        if (safe.external) {
          chip.setAttribute('target', '_blank');
          chip.setAttribute('rel', 'noopener noreferrer');
        }
      }
      const kindEl = el(doc, 'span', 'imp-decision-card-evidence-kind');
      kindEl.textContent = typeof ev.kind === 'string'
        && Object.prototype.hasOwnProperty.call(EVIDENCE_KIND_LABEL, ev.kind)
        ? (EVIDENCE_KIND_LABEL as Readonly<Record<string, string>>)[ev.kind]!
        : 'Link';
      const lblEl = el(doc, 'span', 'imp-decision-card-evidence-label');
      lblEl.textContent = lbl;
      chip.append(kindEl, lblEl);
      const snip = (ev.snippet ?? '').trim();
      if (snip) {
        chip.title = snip;
        const snEl = el(doc, 'span', 'imp-decision-card-evidence-snippet', 'decision-evidence-snippet');
        snEl.textContent = snip;
        chip.appendChild(snEl);
      }
      evRow.appendChild(chip);
    }
    if (evRow.firstChild) nodes.push(evRow);
  }

  const tech = (decision.technical_details ?? '').trim();
  if (tech) {
    const det = el<HTMLDetailsElement>(doc, 'details', 'imp-decision-card-details', 'decision-technical-details');
    if (cur.detailsOpen) det.open = true;
    const sum = el(doc, 'summary', 'imp-decision-card-details-summary');
    sum.textContent = 'Technical details';
    const pre = el(doc, 'pre', 'imp-decision-card-details-pre');
    pre.textContent = tech;
    det.append(sum, pre);
    bindEv(det, 'toggle', () => { cur.detailsOpen = Boolean(det.open); }, opts.signal);
    nodes.push(det);
  }

  if (qa.length) {
    const qaBox = el(doc, 'div', 'imp-decision-card-qa', 'decision-clarifications');
    const qaHead = el(doc, 'div', 'imp-decision-card-qa-head');
    qaHead.textContent = `Clarifying Q&A (${qa.length})`;
    qaBox.appendChild(qaHead);
    const fmt = (ms: number | undefined): string =>
      typeof ms === 'number' && ms > 0 && opts.formatTime ? opts.formatTime(ms) : '';
    for (const entry of qa) {
      const row = el(doc, 'div', 'imp-decision-card-qa-item', 'decision-qa-item');
      const qMeta = [entry.asked_by?.trim(), fmt(entry.asked_at_ms)].filter(Boolean).join(' \u00b7 ');
      const qEl = mkLabeledPara(doc, 'imp-decision-card-qa-q', 'decision-qa-question', 'Q:', entry.question);
      if (qMeta) {
        const m = el(doc, 'span', 'imp-decision-card-qa-meta');
        m.textContent = ` (${qMeta})`;
        qEl.appendChild(m);
      }
      row.appendChild(qEl);
      const ans = (entry.answer ?? '').trim();
      if (ans) {
        const aMeta = [entry.answered_by?.trim(), fmt(entry.answered_at_ms)].filter(Boolean).join(' \u00b7 ');
        const aEl = mkLabeledPara(doc, 'imp-decision-card-qa-a', 'decision-qa-answer', 'A:', ans);
        if (aMeta) {
          const m = el(doc, 'span', 'imp-decision-card-qa-meta');
          m.textContent = ` (${aMeta})`;
          aEl.appendChild(m);
        }
        row.appendChild(aEl);
      } else {
        const wait = el(doc, 'div', 'imp-decision-card-qa-pending', 'decision-qa-pending');
        wait.textContent = 'Awaiting answer';
        row.appendChild(wait);
      }
      qaBox.appendChild(row);
    }
    nodes.push(qaBox);
  }

  const recId = (decision.recommended_option_id ?? '').trim();
  const rationale = (decision.recommendation_rationale ?? '').trim();
  const canChoose = isOpen && Boolean(opts.onChoose);
  if (options.length) {
    const optList = el(doc, 'div', 'imp-decision-card-options', 'decision-options');
    for (const opt of options) {
      const isRec = Boolean(recId && opt.id === recId);
      const isOneWay = opt.door === 'one_way';
      const optGrant = policyGrant && policyGrantApplies(policyGrant, opt) ? policyGrant : null;
      const row = canChoose
        ? el<HTMLButtonElement>(doc, 'button', 'imp-decision-card-option', 'decision-option')
        : el(doc, 'div', 'imp-decision-card-option', 'decision-option');
      row.dataset['optionId'] = opt.id;
      row.dataset['door'] = isOneWay ? 'one_way' : 'two_way';
      if (isRec) row.dataset['recommended'] = 'true';
      if (!isOpen && chosenId && opt.id === chosenId) row.dataset['chosen'] = 'true';

      const content = el(doc, 'span', 'imp-decision-card-option-content');
      const head = el(doc, 'span', 'imp-decision-card-option-head');
      const lbl = el(doc, 'span', 'imp-decision-card-option-label', 'decision-option-label');
      lbl.textContent = opt.label;
      head.appendChild(lbl);
      if (isRec || isOneWay) {
        const badges = el(doc, 'span', 'imp-decision-card-option-badges');
        if (isRec) badges.appendChild(mkDcBadge(doc, 'accent', 'Recommended', 'decision-recommended-badge'));
        if (isOneWay) badges.appendChild(mkDcBadge(doc, 'danger', 'One-way', 'decision-door-badge'));
        if (optGrant) {
          const gb = mkDcBadge(
            doc,
            'warn',
            `Grants ${optGrant.roots.join(', ')} for ${optGrant.task_id}`,
            'decision-policy-grant-badge',
          );
          gb.className = 'imp-decision-card-badge imp-decision-card-grant-badge';
          gb.title = formatPolicyGrantDisclosure(optGrant);
          gb.setAttribute('dir', 'auto');
          badges.appendChild(gb);
        }
        head.appendChild(badges);
      }
      content.appendChild(head);

      const sum = (opt.summary ?? '').trim();
      if (sum) {
        const sp = el(doc, 'span', 'imp-decision-card-option-text', 'decision-option-summary');
        sp.textContent = sum;
        content.appendChild(sp);
      }
      if (isRec && rationale) {
        content.appendChild(mkLabeledPara(doc, 'imp-decision-card-option-text', 'decision-rationale', 'Why:', rationale, 'span'));
      }
      const tr = (opt.tradeoff ?? '').trim();
      if (tr) {
        content.appendChild(mkLabeledPara(doc, 'imp-decision-card-option-text', 'decision-option-tradeoff', 'Trade-off:', tr, 'span'));
      }
      const nxt = (opt.what_happens_next ?? '').trim();
      if (nxt) {
        content.appendChild(mkLabeledPara(doc, 'imp-decision-card-option-text', 'decision-option-next', 'Next:', nxt, 'span'));
      }
      row.appendChild(content);

      if (canChoose) {
        const btn = row as HTMLButtonElement;
        btn.type = 'button';
        btn.dataset['action'] = 'choose-option';
        btn.dataset['primary'] = isRec ? 'true' : 'false';
        const chev = makeIcon(doc, 'chevron-right', 'sm');
        chev.className = 'imp-decision-card-option-chevron';
        chev.setAttribute('aria-hidden', 'true');
        btn.appendChild(chev);
        bindEv(btn, 'click', () => {
          if (cur.pending || cur.opts.busy || !cur.opts.onChoose) return;
          stopCardDictationOnSend(cur);
          const note = (cur.input ? cur.input.value : cur.draft).trim();
          runCardSubmit(cur, cur.opts.onChoose(opt, note), true, undefined, btn);
        }, opts.signal);
        busyBtns.push(btn);
      }
      optList.appendChild(row);
    }
    nodes.push(optList);
  }

  const compMode = resolveComposerMode(opts, isOpen, discTid);
  if (compMode) {
    const compAc = new AbortController();
    if (opts.signal) {
      if (opts.signal.aborted) compAc.abort();
      else opts.signal.addEventListener('abort', () => compAc.abort(), { once: true, signal: compAc.signal });
    }
    const comp = el(doc, 'div', 'imp-decision-card-composer', 'decision-composer');
    comp.dataset['mode'] = compMode;
    const bar = el(doc, 'div', 'imp-decision-card-composer-bar', 'decision-composer-bar');
    const ph = composerPlaceholder(compMode, discTid);
    let inp = cur.input;
    if (!inp) {
      inp = el<HTMLInputElement>(doc, 'input', 'imp-decision-card-input', 'decision-note-input');
      inp.type = 'text';
      inp.setAttribute('enterkeyhint', 'send');
      bindEv(inp, 'input', () => {
        cur.draft = inp!.value;
        if (cur.otherErr && cur.draft.trim()) setCardErr(cur, '');
        syncCardSend(cur);
        cur.opts.onDraftChange?.(cur.draft);
      }, opts.signal);
      bindEv(inp, 'keydown', (ev) => {
        const ke = ev as KeyboardEvent;
        if (ke.key === 'Escape' && !isImeComposing(ke, cur.composing)) {
          ke.preventDefault?.();
          ke.stopPropagation?.();
          if (cur.dictReg?.cancelActive()) return;
          setCardErr(cur, '');
          inp!.blur?.();
        } else if (ke.key === 'Enter' && !isImeComposing(ke, cur.composing)) {
          ke.preventDefault?.();
          submitCardText(cur, true, inp);
        }
      }, opts.signal);
      bindEv(inp, 'compositionstart', () => { cur.composing = true; }, opts.signal);
      bindEv(inp, 'compositionend', () => { cur.composing = false; syncCardSend(cur); }, opts.signal);
      cur.input = inp;
    }
    inp.placeholder = ph;
    inp.setAttribute('aria-label', ph.replace(/\u2026$/, ''));
    if (inp.value !== cur.draft) inp.value = cur.draft;

    const send = el<HTMLButtonElement>(doc, 'button', 'imp-decision-card-send', 'send');
    send.type = 'button';
    send.dataset['action'] = 'submit-other';
    send.setAttribute('aria-label', 'Send');
    send.title = compMode === 'discuss'
      ? 'Send to start a discussion thread'
      : compMode === 'ask'
        ? 'Send question'
        : 'Send custom decision';
    const spin = el(doc, 'span', 'imp-decision-card-spinner');
    spin.setAttribute('aria-hidden', 'true');
    send.append(makeIcon(doc, OMNIBOX_SEND_ICON, 'md'), spin);
    bar.append(inp, send);

    const takeFocus = attachSendFocusGuard(send, () => cur.input, compAc.signal);
    bindEv(send, 'click', (ev) => {
      const keep = takeFocus() && (ev as MouseEvent).detail !== 0;
      submitCardText(cur, keep, keep ? cur.input : send);
    }, compAc.signal);

    const meta = el(doc, 'div', 'imp-decision-card-composer-meta', 'decision-composer-meta');
    meta.hidden = true;
    const errEl = el(doc, 'p', 'imp-decision-card-error', 'decision-other-error');
    errEl.setAttribute('role', 'alert');
    errEl.hidden = true;
    meta.appendChild(errEl);

    cur.compAc = compAc;
    cur.compRoot = comp;
    cur.compBar = bar;
    cur.compMeta = meta;
    cur.otherErrEl = errEl;
    cur.sendBtn = send;
    setCardErr(cur, cur.otherErr);
    comp.append(bar, meta);
    nodes.push(comp);
  } else {
    cur.input = null;
  }

  cur.busyBtns = busyBtns;
  box.replaceChildren(...nodes);
  syncCardBusy(cur);
  if (wasFocused && cur.input) cur.input.focus?.({ preventScroll: true });
  return box;
}

/** Formats the chosen option / freeform answer label for an `AnsweredDecisionData` row. */
export function formatAnsweredChoice(item: AnsweredDecisionData): string {
  const lbl = (item.chosen_option_label ?? '').trim();
  const txt = (item.answer_text ?? '').trim();
  if (lbl && txt && !isDuplicateDecisionText(txt, lbl, true)) return `${lbl} \u2014 ${txt}`;
  return lbl || txt || (item.chosen_option_id ?? '').trim() || 'Answered';
}

/**
 * Renders the calm `Answered · waiting on agent` strip (hidden when empty), showing the chosen
 * option/answer, timestamp, and a subtle `Still waiting on lead · Ping lead` indicator when
 * `agent_waiting_sla_exceeded` is `true`.
 */
export function renderAnsweredDecisionStrip(
  doc: Document,
  items: readonly AnsweredDecisionData[],
  opts: RenderAnsweredStripOptions = {},
): HTMLElement {
  const host = opts.host ?? el(doc, 'section', 'imp-decision-card-answered-strip');
  if (!host.className) host.className = 'imp-decision-card-answered-strip';
  host.dataset['part'] = 'answered-strip';
  host.setAttribute('aria-label', 'Answered decisions waiting on agent');
  if (!items.length) {
    host.hidden = true;
    delete host.dataset['stripSig'];
    if (host.firstChild) host.replaceChildren();
    return host;
  }
  const rowsMeta = items.map((it) => {
    const ts = opts.formatTime ? opts.formatTime(it.answered_at_ms) : '';
    const act = it.agent_waiting_sla_exceeded ? buildAnsweredPingAction(it) : null;
    const ps = act ? opts.pingState?.(it, act) : null;
    return { ts, act, ps };
  });
  const sig = JSON.stringify([
    items.map((it, i) => [
      it.id, it.headline, it.requested_by ?? '', it.chosen_option_id ?? '',
      it.chosen_option_label ?? '', it.answer_text ?? '', it.answered_at_ms,
      it.agent_waiting_sla_exceeded, rowsMeta[i]!.ts, rowsMeta[i]!.ps?.label ?? '',
      Boolean(rowsMeta[i]!.ps?.disabled),
    ]),
    Boolean(opts.onPingLead),
    Boolean(opts.onOpen),
  ]);
  host.hidden = false;
  if (host.dataset['stripSig'] === sig && host.firstChild) return host;
  host.dataset['stripSig'] = sig;

  const head = el(doc, 'div', 'imp-decision-card-answered-head', 'answered-heading');
  head.textContent = `Answered \u00b7 waiting on agent (${items.length})`;
  const list = el(doc, 'div', 'imp-decision-card-answered-list', 'answered-list');

  items.forEach((it, i) => {
    const rm = rowsMeta[i]!;
    const row = el(doc, 'div', 'imp-decision-card-answered-item', 'answered-item');
    row.dataset['decisionId'] = it.id;
    row.dataset['slaExceeded'] = it.agent_waiting_sla_exceeded ? 'true' : 'false';

    const info = el(doc, 'div', 'imp-decision-card-answered-info');
    if (opts.onOpen) {
      const btn = el<HTMLButtonElement>(doc, 'button', 'imp-decision-card-answered-headline', 'answered-headline');
      btn.type = 'button';
      btn.textContent = it.headline;
      bindEv(btn, 'click', () => opts.onOpen?.(it), opts.signal);
      info.appendChild(btn);
    } else {
      const h = el(doc, 'span', 'imp-decision-card-answered-headline', 'answered-headline');
      h.textContent = it.headline;
      info.appendChild(h);
    }

    const choice = el(doc, 'span', 'imp-decision-card-answered-choice', 'answered-choice');
    choice.textContent = formatAnsweredChoice(it);
    info.appendChild(choice);

    const metaParts = [
      ...(rm.ts ? [rm.ts] : []),
      ...(it.requested_by?.trim() ? [`waiting on ${it.requested_by.trim()}`] : []),
    ];
    if (metaParts.length) {
      const meta = el(doc, 'span', 'imp-decision-card-answered-meta', 'answered-meta');
      meta.textContent = metaParts.join(' \u00b7 ');
      if (opts.formatTitleTime) meta.title = opts.formatTitleTime(it.answered_at_ms);
      info.appendChild(meta);
    }
    row.appendChild(info);

    if (it.agent_waiting_sla_exceeded) {
      const sla = el(doc, 'div', 'imp-decision-card-answered-sla', 'answered-sla');
      const txt = el(doc, 'span', 'imp-decision-card-answered-sla-text');
      txt.textContent = opts.onPingLead
        ? 'Still waiting on lead \u00b7'
        : 'Still waiting on lead \u00b7 Ping lead';
      sla.appendChild(txt);
      if (opts.onPingLead) {
        const pingLbl = rm.ps?.label || 'Ping lead';
        const ping = mkDcBtn(doc, 'ghost', 'ping-lead', pingLbl, 'imp-decision-card-answered-ping');
        ping.dataset['decisionId'] = it.id;
        ping.setAttribute('aria-label', `${pingLbl}: ${it.headline}`);
        setDisabled(ping, Boolean(rm.ps?.disabled));
        bindEv(ping, 'imp-action', () => { if (!rm.ps?.disabled && rm.act) opts.onPingLead?.(it, rm.act); }, opts.signal);
        sla.appendChild(ping);
      }
      row.appendChild(sla);
    }
    list.appendChild(row);
  });

  host.replaceChildren(head, list);
  return host;
}

export class ImpDecisionCard extends BaseEl {
  static readonly observedAttributes = ['kind', 'selected'] as const;

  get kind(): string {
    return this.getAttribute('kind') ?? this.dataset['kind'] ?? '';
  }
  set kind(v: string) {
    const clean = (v ?? '').trim();
    if (clean) this.setAttribute('kind', clean);
    else this.removeAttribute('kind');
  }

  get selected(): boolean {
    return this.hasAttribute('selected') || this.dataset['selected'] === 'true';
  }
  set selected(v: boolean) {
    this.toggleAttribute('selected', Boolean(v));
  }

  private _syncDetached(detached: boolean): void {
    const hosts = this.querySelectorAll<HTMLElement>('[data-part="canonical-decision"]');
    for (const h of Array.from(hosts)) {
      const st = cardStates.get(h);
      if (st && st.detached !== detached) {
        st.detached = detached;
        syncCardDictation(st);
      }
    }
  }

  connectedCallback(): void {
    for (const k of ['kind', 'selected'] as const) {
      if (Object.prototype.hasOwnProperty.call(this, k)) {
        const self = this as unknown as Record<string, unknown>;
        const val = self[k];
        delete self[k];
        self[k] = val;
      }
    }
    this._syncDetached(false);
  }
  disconnectedCallback(): void {
    this._syncDetached(true);
  }
  connectedMoveCallback(): void { /* moveBefore() safe */ }
}

export function defineDecisionCard(): typeof ImpDecisionCard {
  if (typeof customElements !== 'undefined' && !customElements.get(IMP_DECISION_CARD_TAG)) {
    customElements.define(IMP_DECISION_CARD_TAG, ImpDecisionCard);
  }
  return ImpDecisionCard;
}
defineDecisionCard();
