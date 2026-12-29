// <imp-decision-card> — Shared lazy Light-DOM decision/triage card primitive and pure DOM helpers.

import { type DispatchProtocolVerbRequest, type ProtocolVerbBuilt, registerProtocolVerbBuilder } from '../core/commands';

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
  readonly requestedBy?: string;
  readonly draft?: string;
  readonly expectedVersion?: number | undefined;
  readonly actions?: readonly { readonly id: string; readonly body?: Readonly<Record<string, unknown>> }[];
  readonly detail?: Readonly<Record<string, unknown>>;
  readonly snoozeMenuId?: string;
  readonly signal?: AbortSignal;
  readonly formatTime?: (ms: number) => string;
  readonly onDraftChange?: (value: string) => void;
  readonly onAction?: (spec: DecisionActionSpec) => void | boolean | Promise<boolean>;
  readonly onChoose?: (option: CanonicalDecisionOption, note: string) => void | boolean | Promise<boolean>;
  readonly onAskQuestion?: (question: string) => void | boolean | Promise<boolean>;
  readonly onOtherDirection?: (text: string) => void | boolean | Promise<boolean>;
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

const NOTE_PLACEHOLDER = 'Add a note...';
const ASK_PLACEHOLDER = 'Ask a question (keeps options open)...';
const OTHER_PLACEHOLDER = 'Describe another direction...';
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

/** Builds a `POST /api/inbox/{id}/respond` action spec for `decide`, `ask_question`, or `other_direction`. */
export function buildCanonicalDecisionAction(
  decision: CanonicalDecisionData,
  intent:
    | { readonly kind: 'choose'; readonly option: CanonicalDecisionOption; readonly note?: string }
    | { readonly kind: 'ask_question'; readonly question: string }
    | { readonly kind: 'other_direction'; readonly text: string },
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
            confirm: {
              title: `Confirm: ${opt.label}`,
              message: opt.what_happens_next || opt.tradeoff || opt.summary || decision.context,
              confirm_label: 'Confirm',
            },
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
  return {
    id: 'other_direction',
    label: 'Other direction',
    door: 'two_way',
    method: 'POST',
    path,
    body: { action: 'decide', other_direction: intent.text.trim(), ...ver },
  };
}

/** Input Store node snapshot accepted by `buildCanonicalDecisionRespondCommit`. */
export interface CanonicalDecisionStoreNode {
  readonly id: string;
  readonly owner: string;
  readonly tags: readonly string[];
  readonly body: Readonly<Record<string, unknown>>;
  readonly version: number;
  readonly deleted?: boolean;
  readonly outEdges?: readonly { readonly kind: string; readonly dst: string }[];
}

export const PROTECTED_ROOT_APPROVALS_NODE_ID = 'policy:flywheel.protected_root_approvals' as const;

export interface PolicyGrantSpec {
  readonly task_id: string;
  readonly origin_message_id: string;
  readonly roots: readonly ('core' | 'imp')[];
  readonly reason?: string;
  readonly option_id?: string;
  readonly wait_target?: string;
}

export interface CanonicalDecisionRespondOptions {
  /** Snapshot of `policy:flywheel.protected_root_approvals` (`null` when absent). */
  readonly policyNode?: CanonicalDecisionStoreNode | null;
  /** Optional explicit typed grant (must match `body.metadata.policy_grant` if both exist). */
  readonly policyGrant?: PolicyGrantSpec;
  /** Optional linked Chat `message` snapshot; skipped when co-committing `policy_grant`. */
  readonly linkedMessage?: CanonicalDecisionStoreNode | null;
}

/** Result of building an atomic direct-store `decision:v1` respond commit. */
export type CanonicalDecisionRespondCommitResult =
  | {
      readonly ok: true;
      readonly changed: boolean;
      readonly nodeId: string;
      readonly version: number;
      readonly decisionStatus: 'clarifying' | 'answered' | 'cancelled';
      readonly inboxStatus: 'pending' | 'responded' | 'cancelled';
      readonly preconditions: readonly Readonly<Record<string, unknown>>[];
      readonly ops: readonly Readonly<Record<string, unknown>>[];
      readonly responseBody: Readonly<Record<string, unknown>>;
    }
  | {
      readonly ok: false;
      readonly status: 400 | 404 | 409;
      readonly code: string;
      readonly error: string;
    };

const isDcRec = (v: unknown): v is Record<string, unknown> =>
  typeof v === 'object' && v !== null && !Array.isArray(v);
const dcStr = (v: unknown): string => (typeof v === 'string' ? v.trim() : '');
const dcCanonActor = (raw: string, fallback = 'human:owner'): string => {
  const t = raw.trim();
  if (!t) return fallback;
  return t.includes(':') ? t : `human:${t}`;
};
const dcNormTag = (t: string): string => t.trim().toLowerCase();

/**
 * Parses a canonical decision respond route (`/api/inbox/{id}/respond`) using segment
 * matching so callers avoid introducing new retired-v1 `/api/*` TS string literals.
 */
export function parseCanonicalDecisionRespondPath(rawPath: string): string | null {
  const q = rawPath.indexOf('?');
  const path = (q >= 0 ? rawPath.slice(0, q) : rawPath).replace(/\/+$/, '');
  const segs = path.split('/').filter(Boolean);
  if (segs.length !== 4 || segs[0] !== 'api' || segs[1] !== 'inbox' || segs[3] !== 'respond') return null;
  try {
    const id = decodeURIComponent(segs[2] ?? '').trim();
    return id || null;
  } catch {
    return null;
  }
}

/** Returns `true` when `node` carries a canonical `decision:v1` packet (`inbox` + `decision_request` + `decision_packet`). */
export function isCanonicalDecisionStoreNode(node: CanonicalDecisionStoreNode | null | undefined): boolean {
  if (!node || node.deleted === true) return false;
  const tags = node.tags.map(dcNormTag);
  if (!tags.includes('inbox') || tags.some((t) => t === 'task' || t === 'goal' || t === 'knowledge')) return false;
  const b = node.body;
  if (dcStr(b['inbox_kind']).toLowerCase() !== 'decision_request') return false;
  if (!isDcRec(b['decision_packet'])) return false;
  const trig = isDcRec(b['metadata']) ? dcStr(b['metadata']['trigger']) : '';
  return trig !== 'host_session_open' && trig !== 'safety_decision_require_confirmation';
}

function hasQuorumOrCommandPolicyBody(body: Readonly<Record<string, unknown>>): boolean {
  if (dcStr(body['command_id'])) return true;
  if (body['approval_policy'] !== undefined && body['approval_policy'] !== null) return true;
  const rule = dcStr(body['rule']).toLowerCase();
  if (rule && rule !== 'first') return true;
  const q = body['quorum_count'] ?? body['required_approvals'];
  if (typeof q === 'number' && Number.isFinite(q) && q > 1) return true;
  const cands = body['candidate_approvers'] ?? body['approvers'];
  if (Array.isArray(cands) && cands.length > 0) return true;
  return Boolean(dcStr(body['proposed_by']) || dcStr(body['proposed_controller']));
}

/** Returns `true` when `node` is an `inbox` node linked to a `cos.draft` (must use `cos.control`). */
export function isCosDraftLinkedDecision(node: CanonicalDecisionStoreNode): boolean {
  const isDraftRef = (raw: unknown): boolean => dcStr(raw).replace(/^node:/, '').startsWith('cos:draft:');
  if (node.outEdges?.some((e) => e.kind === 'inbox_for' && isDraftRef(e.dst))) return true;
  const b = node.body, meta = isDcRec(b['metadata']) ? b['metadata'] : null;
  return isDraftRef(b['target_ref'])
    || isDraftRef(b['draft_id'])
    || isDraftRef(meta?.['draft_id'])
    || dcStr(meta?.['subject_kind']).toLowerCase() === 'cos.draft';
}

/** Returns `true` when a node's paired `dismissed_at_ms` / `dismissed_rev` fence is still active. */
export function isCanonicalNoticeDismissed(body: Readonly<Record<string, unknown>>, version: number): boolean {
  const at = body['dismissed_at_ms'], rev = body['dismissed_rev'];
  if (typeof at !== 'number' || !Number.isSafeInteger(at) || at <= 0) return false;
  if (typeof rev !== 'number' || !Number.isSafeInteger(rev) || rev < 1) return false;
  if (version > rev) return false;
  const stage = body['stage_entered_ms'];
  return !(typeof stage === 'number' && Number.isFinite(stage) && stage > at);
}

/** Returns active canonical `snoozed_until_ms` (`> nowMs`) or `null`. */
export function canonicalSnoozeUntilMs(body: Readonly<Record<string, unknown>>, nowMs: number): number | null {
  const pkt = isDcRec(body['decision_packet']) ? body['decision_packet'] : null;
  const a = typeof body['snoozed_until_ms'] === 'number' && Number.isFinite(body['snoozed_until_ms']) ? body['snoozed_until_ms'] : 0;
  const b = pkt && typeof pkt['snoozed_until_ms'] === 'number' && Number.isFinite(pkt['snoozed_until_ms']) ? pkt['snoozed_until_ms'] : 0;
  const m = Math.max(a, b);
  return m > nowMs ? m : null;
}

function appendLinkedMessageWaitCleanup(
  node: CanonicalDecisionStoreNode,
  msg: CanonicalDecisionStoreNode | null | undefined,
  actor: string,
  reason: string,
  pre: Record<string, unknown>[],
  ops: Record<string, unknown>[],
): void {
  if (!msg || msg.deleted === true || msg.id === node.id) return;
  if (dcStr(msg.body['decision_id']) !== node.id) return;
  const meta = isDcRec(node.body['metadata']) ? node.body['metadata'] : null;
  const linked = dcStr(meta?.['message_id']) === msg.id
    || Boolean(node.outEdges?.some((e) => e.kind === 'inbox_for' && e.dst.trim().replace(/^node:/, '') === msg.id));
  if (!linked) return;
  const isHumanWait = (t: string): boolean =>
    t.startsWith('waiting:human:') || t === 'waiting:role:human' || t === 'waiting:role:owner';
  const rmWaits = msg.tags.map(dcNormTag).filter(isHumanWait);
  const rmAttn = msg.tags.map(dcNormTag).filter((t) => t.startsWith('attention:') && t !== 'attention:stalled');
  const rmTags = [...new Set([...rmWaits, ...rmAttn])];
  if (!rmTags.length) return;
  pre.push({ NodeVersion: { id: msg.id, expected: msg.version } });
  ops.push({ RemoveTags: { id: msg.id, tags: rmTags } });
  for (const tag of rmWaits) {
    const target = tag.slice('waiting:'.length);
    const targetKind = target.split(':')[0] ?? 'human';
    ops.push({ DeleteEdge: { src: msg.id, dst: target, kind: 'awaits' } });
    ops.push({
      EmitEvent: {
        kind: 'wait.resolved',
        actor,
        target: msg.id,
        payload: { node_id: msg.id, tag, wait_target: target, target_kind: targetKind, resolved_by: actor, reason },
      },
    });
  }
}

function parsePolicyGrant(raw: unknown): PolicyGrantSpec | string {
  if (!isDcRec(raw)) return 'policy_grant must be an object';
  const taskId = dcStr(raw['task_id']), originId = dcStr(raw['origin_message_id']);
  if (!taskId || !originId) return 'policy_grant requires task_id and origin_message_id';
  const rawRoots = raw['roots'];
  if (!Array.isArray(rawRoots) || !rawRoots.length) return 'policy_grant requires non-empty roots';
  const roots: ('core' | 'imp')[] = [];
  for (const r of rawRoots) {
    if (r !== 'core' && r !== 'imp') return `invalid protected root '${String(r)}'`;
    if (roots.includes(r)) return `duplicate protected root '${r}'`;
    roots.push(r);
  }
  const reason = raw['reason'] == null ? undefined : dcStr(raw['reason']);
  if (reason && new TextEncoder().encode(reason).byteLength > 512) return 'policy_grant reason exceeds 512 bytes';
  const optionId = raw['option_id'] == null ? undefined : dcStr(raw['option_id']);
  const waitTarget = raw['wait_target'] == null ? undefined : dcStr(raw['wait_target']);
  return {
    task_id: taskId,
    origin_message_id: originId,
    roots,
    ...(reason ? { reason } : {}),
    ...(optionId ? { option_id: optionId } : {}),
    ...(waitTarget ? { wait_target: waitTarget } : {}),
  };
}

function canonicalDecisionTags(
  existingTags: readonly string[],
  inboxStatus: 'pending' | 'responded' | 'cancelled',
  attentionReason: string,
): string[] {
  const out: string[] = [];
  const seen = new Set<string>();
  const add = (raw: string): void => {
    const t = dcNormTag(raw);
    if (!t || seen.has(t)) return;
    seen.add(t);
    out.push(t);
  };
  for (const raw of existingTags) {
    const t = dcNormTag(raw);
    if (!t || t.startsWith('status:') || t.startsWith('attention:')) continue;
    add(t);
  }
  add('inbox');
  add('decision:v1');
  add(`status:${inboxStatus}`);
  if (inboxStatus === 'pending') add(`attention:${attentionReason || 'decision'}`);
  return out;
}

/**
 * Builds an atomic direct-store commit (`NodeVersion` + `PutNode` + `EmitEvent`s) matching
 * `packages/services/src/decision.rs` (`apply_decision_mutation`) and `inbox_guard.rs`.
 */
export function buildCanonicalDecisionRespondCommit(
  node: CanonicalDecisionStoreNode | null | undefined,
  payload: Readonly<Record<string, unknown>>,
  actorRaw: string,
  nowMs: number,
  opts?: CanonicalDecisionRespondOptions,
): CanonicalDecisionRespondCommitResult {
  const fail = (status: 400 | 404 | 409, code: string, error: string): CanonicalDecisionRespondCommitResult =>
    ({ ok: false, status, code, error });
  if (!node || node.deleted === true) {
    return fail(404, 'E_NOT_FOUND', 'Decision inbox item not found');
  }
  if (node.body['body_truncated'] === true) {
    return fail(409, 'E_BODY_TRUNCATED', `Refusing to update '${node.id}': inbox body was truncated`);
  }
  const expVer = payload['expected_version'];
  if (typeof expVer === 'number' && Number.isFinite(expVer) && Math.trunc(expVer) !== node.version) {
    return fail(409, 'E_CAS_CONFLICT', `Version mismatch on '${node.id}': expected ${Math.trunc(expVer)}, got ${node.version}`);
  }
  if (isCosDraftLinkedDecision(node)) {
    return fail(400, 'E_COS_DRAFT_BYPASS', `Decision '${node.id}' targets a cos.draft and must route through cos.control`);
  }
  if (hasQuorumOrCommandPolicyBody(node.body)) {
    return fail(400, 'E_VALIDATION', `Decision '${node.id}' uses a quorum/command approval policy and cannot be answered via decision:v1`);
  }
  if (!isCanonicalDecisionStoreNode(node)) {
    return fail(400, 'E_VALIDATION', `Inbox item '${node.id}' is not a canonical decision:v1 node`);
  }
  if (!Number.isFinite(nowMs) || nowMs <= 0) {
    return fail(400, 'E_VALIDATION', 'Decision timestamp must be positive');
  }
  const ts = Math.trunc(nowMs);
  const actor = dcCanonActor(actorRaw);
  const b = node.body;
  const pkt = b['decision_packet'] as Record<string, unknown>;
  const prevDecisionStatus = dcStr(b['decision_status']).toLowerCase();
  const prevInboxStatus = dcStr(b['status']).toLowerCase() || 'pending';
  if (prevInboxStatus !== 'pending' || (prevDecisionStatus !== 'open' && prevDecisionStatus !== 'clarifying')) {
    return fail(409, 'E_INVALID_STATE', `Decision '${node.id}' is already '${prevDecisionStatus || prevInboxStatus}'`);
  }

  const action = dcStr(payload['action']).toLowerCase() || 'decide';
  const attentionReason = dcStr(b['attention_reason']).toLowerCase() || 'decision';
  const reqByRaw = dcStr(b['requested_by']) || dcStr(b['principal']) || dcStr(node.owner);
  const handles: string[] = [`node:${node.id}`];
  if (reqByRaw) {
    const reqCanon = reqByRaw.includes(':') ? reqByRaw : `agent:${reqByRaw}`;
    if (!handles.includes(reqCanon)) handles.push(reqCanon);
  }
  const owner = dcStr(node.owner) || actor;
  const nextBody: Record<string, unknown> = { ...b, inbox_kind: 'decision_request', attention_reason: attentionReason };
  if (!dcStr(nextBody['blocked_kind'])) nextBody['blocked_kind'] = 'decision_request';
  const preconditions = [{ NodeVersion: { id: node.id, expected: node.version } }] as const;

  if (action === 'ask_question') {
    const question = dcStr(payload['question']);
    if (!question) return fail(400, 'E_VALIDATION', 'Clarifying question must not be empty');
    const qMsgId = dcStr(payload['question_message_id'] ?? payload['message_id']);
    const prevCl = Array.isArray(b['clarifications']) ? b['clarifications'].filter(isDcRec) : [];
    if (qMsgId && prevCl.some((c) => dcStr(c['question_message_id']) === qMsgId)) {
      return {
        ok: true,
        changed: false,
        nodeId: node.id,
        version: node.version,
        decisionStatus: 'clarifying',
        inboxStatus: 'pending',
        preconditions: [],
        ops: [],
        responseBody: { ok: true, id: node.id, status: 'pending', decision_status: 'clarifying', version: node.version, changed: false },
      };
    }
    const entry: Record<string, unknown> = {
      question,
      asked_by: actor,
      asked_at_ms: ts,
      ...(qMsgId ? { question_message_id: qMsgId } : {}),
    };
    nextBody['status'] = 'pending';
    nextBody['decision_status'] = 'clarifying';
    nextBody['clarifications'] = [...prevCl, entry];
    const nextTags = canonicalDecisionTags(node.tags, 'pending', attentionReason);
    const evPayload: Record<string, unknown> = {
      node_id: node.id,
      request_id: node.id,
      status: 'pending',
      prev_decision_status: prevDecisionStatus,
      decision_status: 'clarifying',
      actor,
      at_ms: ts,
      handles,
      clarification: entry,
    };
    return {
      ok: true,
      changed: true,
      nodeId: node.id,
      version: node.version + 1,
      decisionStatus: 'clarifying',
      inboxStatus: 'pending',
      preconditions,
      ops: [
        { PutNode: { id: node.id, tags: nextTags, owner, body: nextBody } },
        { EmitEvent: { kind: 'decision.clarifying', actor, target: node.id, payload: evPayload } },
      ],
      responseBody: { ok: true, id: node.id, status: 'pending', decision_status: 'clarifying', version: node.version + 1, changed: true },
    };
  }

  if (action === 'cancel') {
    const reason = dcStr(payload['reason']);
    nextBody['status'] = 'cancelled';
    nextBody['decision_status'] = 'cancelled';
    nextBody['closed_at_ms'] = ts;
    nextBody['closed_by'] = actor;
    if (reason) nextBody['close_reason'] = reason;
    delete nextBody['chosen_option_id'];
    const nextTags = canonicalDecisionTags(node.tags, 'cancelled', attentionReason);
    const cPre: Record<string, unknown>[] = [...preconditions];
    const cOps: Record<string, unknown>[] = [
      { PutNode: { id: node.id, tags: nextTags, owner, body: nextBody } },
      {
        EmitEvent: {
          kind: 'decision.closed',
          actor,
          target: node.id,
          payload: {
            node_id: node.id,
            request_id: node.id,
            status: 'cancelled',
            prev_decision_status: prevDecisionStatus,
            decision_status: 'cancelled',
            actor,
            at_ms: ts,
            handles,
            ...(reason ? { close_reason: reason } : {}),
          },
        },
      },
    ];
    appendLinkedMessageWaitCleanup(node, opts?.linkedMessage, actor, reason || 'decision cancelled', cPre, cOps);
    return {
      ok: true,
      changed: true,
      nodeId: node.id,
      version: node.version + 1,
      decisionStatus: 'cancelled',
      inboxStatus: 'cancelled',
      preconditions: cPre,
      ops: cOps,
      responseBody: { ok: true, id: node.id, status: 'cancelled', decision_status: 'cancelled', version: node.version + 1, changed: true },
    };
  }

  if (action !== 'decide') {
    return fail(400, 'E_VALIDATION', `Unsupported decision respond action '${action}'`);
  }

  const rawOptId = payload['option_id'];
  const rawOther = payload['other_direction'];
  let chosenOptionId: string | null = null;
  let chosenOption: Record<string, unknown> | null = null;
  let answerText: string | null = null;
  let legacyAnswer = '';
  let responseVal: Record<string, unknown>;
  if (rawOptId !== undefined && rawOptId !== null && String(rawOptId).trim() !== '') {
    const oid = dcStr(rawOptId);
    const rawOpts = Array.isArray(pkt['options']) ? pkt['options'] : [];
    const matched = rawOpts.find((o) => isDcRec(o) && dcStr(o['id']) === oid) as Record<string, unknown> | undefined;
    if (!matched) {
      return fail(400, 'E_VALIDATION', `Decision option_id '${oid}' does not match any option in decision_packet`);
    }
    const label = dcStr(matched['label']) || oid;
    const note = dcStr(payload['note']);
    chosenOptionId = oid;
    chosenOption = matched;
    answerText = note || null;
    legacyAnswer = label;
    responseVal = {
      option_id: oid,
      label,
      value: oid,
      text: label,
      ...(note ? { note } : {}),
    };
  } else if (rawOther !== undefined && rawOther !== null) {
    const text = dcStr(rawOther);
    if (!text) return fail(400, 'E_VALIDATION', 'other_direction must not be empty');
    chosenOptionId = null;
    answerText = text;
    legacyAnswer = text;
    responseVal = { other_direction: text, text, value: text };
  } else {
    return fail(400, 'E_VALIDATION', "Decision response requires 'option_id' or 'other_direction'");
  }

  nextBody['status'] = 'responded';
  nextBody['decision_status'] = 'answered';
  if (chosenOptionId !== null) nextBody['chosen_option_id'] = chosenOptionId;
  else delete nextBody['chosen_option_id'];
  if (answerText !== null) nextBody['answer_text'] = answerText;
  else delete nextBody['answer_text'];
  nextBody['answered_at_ms'] = ts;
  nextBody['answered_by'] = actor;
  nextBody['answer'] = legacyAnswer;
  nextBody['response'] = responseVal;
  nextBody['resolved_by'] = actor;
  nextBody['resolved_at'] = ts;

  const nextTags = canonicalDecisionTags(node.tags, 'responded', attentionReason);
  const answeredPayload: Record<string, unknown> = {
    node_id: node.id,
    request_id: node.id,
    status: 'responded',
    prev_decision_status: prevDecisionStatus,
    decision_status: 'answered',
    actor,
    at_ms: ts,
    handles,
    ...(chosenOptionId !== null ? { chosen_option_id: chosenOptionId } : {}),
    ...(answerText !== null ? { answer_text: answerText } : {}),
  };
  const resolvedPayload: Record<string, unknown> = {
    node_id: node.id,
    request_id: node.id,
    status: 'responded',
    decision_status: 'answered',
    cancelled: false,
    answer: legacyAnswer,
    response: responseVal,
    chosen_option_id: chosenOptionId,
    answer_text: answerText,
    resolved_by: actor,
    resolved_at: ts,
    handles,
  };
  const outPre: Record<string, unknown>[] = [...preconditions];
  const outOps: Record<string, unknown>[] = [
    { PutNode: { id: node.id, tags: nextTags, owner, body: nextBody } },
    { EmitEvent: { kind: 'decision.answered', actor, target: node.id, payload: answeredPayload } },
    { EmitEvent: { kind: 'decision.resolved', actor, target: node.id, payload: resolvedPayload } },
  ];
  const meta = isDcRec(b['metadata']) ? b['metadata'] : null;
  const embGrant = meta?.['policy_grant'] ?? chosenOption?.['policy_grant'];
  const rawGrant = embGrant ?? opts?.policyGrant;
  let hasPolicyGrant = false;
  if (rawGrant != null && chosenOptionId !== null) {
    const parsed = parsePolicyGrant(rawGrant);
    if (typeof parsed === 'string') return fail(400, 'E_VALIDATION', parsed);
    if (embGrant != null && opts?.policyGrant != null) {
      const exp = parsePolicyGrant(opts.policyGrant);
      if (typeof exp === 'string') return fail(400, 'E_VALIDATION', exp);
      if (JSON.stringify(exp) !== JSON.stringify(parsed)) {
        return fail(400, 'E_VALIDATION', 'explicit policy_grant does not match decision metadata.policy_grant');
      }
    }
    const applies = parsed.option_id
      ? parsed.option_id === chosenOptionId
      : (chosenOption?.['door'] === 'one_way' || chosenOption?.['policy_grant'] != null || opts?.policyGrant != null);
    if (applies) {
      if (chosenOption?.['door'] !== 'one_way') {
        return fail(400, 'E_VALIDATION', `policy_grant option '${chosenOptionId}' must carry door = 'one_way'`);
      }
      if (!actor.startsWith('human:')) {
        return fail(400, 'E_VALIDATION', 'policy_grant requires a direct human:* caller');
      }
      if (node.id === parsed.task_id || node.id === parsed.origin_message_id || node.id === PROTECTED_ROOT_APPROVALS_NODE_ID) {
        return fail(400, 'E_VALIDATION', 'policy_grant cannot share node id with task_id or origin_message_id');
      }
      if (opts && 'policyNode' in opts) {
        const pn = opts.policyNode && !opts.policyNode.deleted ? opts.policyNode : null;
        const prevGrants = pn && Array.isArray(pn.body['grants']) ? pn.body['grants'].filter(isDcRec) : [];
        const grant: Record<string, unknown> = {
          task_id: parsed.task_id,
          origin_message_id: parsed.origin_message_id,
          roots: [...parsed.roots],
          granted_by: actor,
          ...(parsed.reason ? { reason: parsed.reason } : {}),
          granted_at_ms: ts,
        };
        const nextGrants = [...prevGrants.filter((g) => dcStr(g['task_id']) !== parsed.task_id), grant];
        if (nextGrants.length > 256) return fail(400, 'E_VALIDATION', 'protected_root_approvals exceeds 256 grants');
        outPre.push({ NodeVersion: { id: PROTECTED_ROOT_APPROVALS_NODE_ID, expected: pn ? pn.version : 0 } });
        outOps.unshift({
          PutNode: {
            id: PROTECTED_ROOT_APPROVALS_NODE_ID,
            tags: ['kind:policy'],
            owner: pn ? (dcStr(pn.owner) || actor) : actor,
            body: { schema_version: 1, grants: nextGrants },
          },
        });
        hasPolicyGrant = true;
      } else {
        return fail(400, 'E_POLICY_NODE_REQUIRED', `policy_grant requires reading '${PROTECTED_ROOT_APPROVALS_NODE_ID}' for step-1 CAS co-commit`);
      }
    }
  }
  // Step 1 of policy_grant must never mutate task_id, origin_message_id, or msg_owner.
  if (!hasPolicyGrant) {
    appendLinkedMessageWaitCleanup(node, opts?.linkedMessage, actor, 'decision answered', outPre, outOps);
  }
  return {
    ok: true,
    changed: true,
    nodeId: node.id,
    version: node.version + 1,
    decisionStatus: 'answered',
    inboxStatus: 'responded',
    preconditions: outPre,
    ops: outOps,
    responseBody: {
      ok: true,
      id: node.id,
      status: 'responded',
      decision_status: 'answered',
      version: node.version + 1,
      answer: legacyAnswer,
      response: responseVal,
      changed: true,
    },
  };
}

/** Registers `decision.{resolve,clarify,cancel}` builders on `@imp/core/commands` (keeping `ui/core` free of `ui/components` imports). */
export function registerDecisionProtocolVerbs(): () => void {
  const mk = (action: 'decide' | 'ask_question' | 'cancel') =>
    async (req: DispatchProtocolVerbRequest): Promise<ProtocolVerbBuilt> => {
      const nd = req.node as CanonicalDecisionStoreNode | null | undefined;
      const payload: Record<string, unknown> = { ...(req.params ?? {}), action, expected_version: req.expected_rev };
      if (action === 'decide' && req.door !== 'one_way' && nd && isDcRec(nd.body)) {
        const oid = dcStr(payload['option_id']);
        const pkt = isDcRec(nd.body['decision_packet']) ? nd.body['decision_packet'] : null;
        const opts = pkt && Array.isArray(pkt['options']) ? pkt['options'] : [];
        const matched = oid ? opts.find((o) => isDcRec(o) && dcStr(o['id']) === oid) as Record<string, unknown> | undefined : undefined;
        if (matched && (matched['door'] === 'one_way' || matched['door'] === 'one-way')) {
          return { ok: false, status: 400, code: 'E_DOOR_MISMATCH', error: `Decision option '${oid}' requires door = 'one_way'` };
        }
      }
      const explicitActor = dcStr(req.actor ?? req.approvedBy);
      const ts = req.nowMs ?? Date.now();
      let r = buildCanonicalDecisionRespondCommit(nd, payload, explicitActor || 'human:owner', ts);
      if (action === 'decide' && !r.ok && r.code === 'E_POLICY_NODE_REQUIRED') {
        if (!explicitActor.startsWith('human:')) {
          return { ok: false, status: 403, code: 'E_FORBIDDEN', error: 'policy_grant requires an explicit human:* actor' };
        }
        const pn = req.readNode ? await req.readNode(PROTECTED_ROOT_APPROVALS_NODE_ID) : undefined;
        if (pn !== undefined) {
          r = buildCanonicalDecisionRespondCommit(nd, payload, explicitActor, ts, {
            policyNode: pn as CanonicalDecisionStoreNode | null,
          });
        }
      }
      return r.ok
        ? { ok: true, changed: r.changed, ops: r.ops as unknown as Extract<ProtocolVerbBuilt, { ok: true }>['ops'], preconditions: r.preconditions as unknown as NonNullable<Extract<ProtocolVerbBuilt, { ok: true }>['preconditions']> }
        : { ok: false, status: r.status, code: r.code, error: r.error };
    };
  const offs = [
    registerProtocolVerbBuilder('decision.resolve', mk('decide')),
    registerProtocolVerbBuilder('decision.clarify', mk('ask_question')),
    registerProtocolVerbBuilder('decision.cancel', mk('cancel')),
  ];
  return () => { for (const off of offs) off(); };
}
registerDecisionProtocolVerbs();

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

function mkLabeledPara(doc: Document, cls: string, part: string, key: string, text: string): HTMLElement {
  const p = el(doc, 'p', cls, part);
  const k = el(doc, 'span', 'imp-decision-card-key');
  k.textContent = key;
  p.append(k, doc.createTextNode(` ${text}`));
  return p;
}

function bindEv(target: EventTarget, type: string, fn: (ev: Event) => void, signal?: AbortSignal): void {
  if (typeof target.addEventListener !== 'function') return;
  target.addEventListener(type, fn, signal ? { signal } : undefined);
}

interface CanonicalCardState {
  decisionId: string;
  sig: string;
  opts: RenderCanonicalDecisionOptions;
  draft: string;
  composing: boolean;
  detailsOpen: boolean;
  input: HTMLInputElement | null;
  busyBtns: HTMLElement[];
  snoozeBtn: HTMLElement | null;
  pending: boolean;
}

const cardStates = new WeakMap<HTMLElement, CanonicalCardState>();

function syncCardBusy(st: CanonicalCardState): void {
  const dis = Boolean(st.opts.busy || st.pending);
  for (const b of st.busyBtns) setDisabled(b, dis);
}

function runCardSubmit(
  st: CanonicalCardState,
  res: void | boolean | Promise<boolean>,
  clearOnOk: boolean,
): void {
  const finish = (ok: boolean): void => {
    if (clearOnOk && ok) {
      st.draft = '';
      if (st.input) {
        st.input.value = '';
        st.input.placeholder = NOTE_PLACEHOLDER;
      }
      st.opts.onDraftChange?.('');
    }
  };
  if (res && typeof (res as Promise<boolean>).then === 'function') {
    st.pending = true;
    syncCardBusy(st);
    void (res as Promise<boolean>).then(
      (ok) => { st.pending = false; finish(ok === true); syncCardBusy(st); },
      () => { st.pending = false; syncCardBusy(st); },
    );
  } else if (res === true) {
    finish(true);
  }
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
    host.hidden = true;
    cardStates.delete(host);
    if (host.firstChild) host.replaceChildren();
    return false;
  }
  renderCanonicalDecisionCard(doc, raw, { ...opts, host });
  return true;
}

/**
 * Renders a full-context canonical `Decision` body (`headline`, `context`, `if_ignored`,
 * safe-URL `evidence[]` chips, collapsible `technical_details`, inline `Clarifying` Q&A thread,
 * untruncated typed `options[]` cards with primary highlight strictly on `recommended_option_id`,
 * and unified `Choose <Option>` / `Ask a question` / `Other direction` / `Ping lead` / `Snooze`
 * controls). Preserves note draft, `<details>` open state, and focus across unchanged re-renders.
 */
export function renderCanonicalDecisionCard(
  doc: Document,
  decision: CanonicalDecisionData,
  opts: RenderCanonicalDecisionOptions = {},
): HTMLElement {
  const onAct = opts.onAction;
  const expVer = opts.expectedVersion ?? (opts.actions ? readDecisionExpectedVersion(opts.actions, opts.detail) : undefined);
  const effOpts: RenderCanonicalDecisionOptions = onAct
    ? {
        ...opts,
        onChoose: opts.onChoose ?? ((option, note) =>
          onAct(buildCanonicalDecisionAction(decision, { kind: 'choose', option, note }, expVer))),
        onAskQuestion: opts.onAskQuestion ?? ((question) =>
          onAct(buildCanonicalDecisionAction(decision, { kind: 'ask_question', question }, expVer))),
        onOtherDirection: opts.onOtherDirection ?? ((text) =>
          onAct(buildCanonicalDecisionAction(decision, { kind: 'other_direction', text }, expVer))),
      }
    : opts;
  opts = effOpts;
  const box = opts.host ?? el(doc, 'div', 'imp-decision-card-body');
  if (!box.className) box.className = 'imp-decision-card-body';
  box.dataset['part'] = 'canonical-decision';
  box.dataset['decisionId'] = decision.decision_id;
  box.dataset['decisionStatus'] = decision.decision_status;
  box.hidden = false;

  let st = cardStates.get(box);
  const sameId = st?.decisionId === decision.decision_id;
  if (!st || !sameId) {
    st = {
      decisionId: decision.decision_id,
      sig: '',
      opts,
      draft: opts.draft ?? '',
      composing: false,
      detailsOpen: false,
      input: null,
      busyBtns: [],
      snoozeBtn: null,
      pending: false,
    };
    cardStates.set(box, st);
  } else {
    st.opts = opts;
    if (st.input) st.draft = st.input.value;
    else if (opts.draft !== undefined) st.draft = opts.draft;
  }

  const evidence = Array.isArray(decision.evidence) ? decision.evidence : [];
  const options = Array.isArray(decision.options) ? decision.options : [];
  const qa = Array.isArray(decision.clarifications) ? decision.clarifications : [];
  const sig = JSON.stringify([
    decision.decision_id,
    decision.decision_status,
    decision.headline,
    decision.context,
    decision.if_ignored ?? '',
    evidence,
    decision.technical_details ?? '',
    options,
    decision.recommended_option_id ?? '',
    decision.recommendation_rationale ?? '',
    qa,
    Boolean(opts.hideHeadline),
    opts.requestedBy ?? '',
    Boolean(opts.onChoose),
    Boolean(opts.onAskQuestion),
    Boolean(opts.onOtherDirection),
    Boolean(opts.onPingLead),
    Boolean(opts.onSnooze),
    opts.snoozeMenuId ?? '',
  ]);
  if (st.sig === sig && box.firstChild) {
    syncCardBusy(st);
    return box;
  }
  st.sig = sig;
  const cur = st;
  const wasFocused = Boolean(cur.input && doc.activeElement === cur.input);
  const nodes: HTMLElement[] = [];
  const busyBtns: HTMLElement[] = [];

  if (!opts.hideHeadline && decision.headline.trim()) {
    const h = el(doc, 'h3', 'imp-decision-card-headline', 'decision-headline');
    h.textContent = decision.headline.trim();
    nodes.push(h);
  }

  if (decision.decision_status === 'clarifying') {
    const banner = el(doc, 'div', 'imp-decision-card-clarifying', 'decision-clarifying-banner');
    banner.appendChild(mkDcBadge(doc, 'info', 'Clarifying'));
    const who = (opts.requestedBy ?? '').trim() || 'lead';
    const msg = el(doc, 'span', 'imp-decision-card-clarifying-text');
    msg.textContent = `Waiting for ${who}'s answer to your question. Options stay open below.`;
    banner.appendChild(msg);
    nodes.push(banner);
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
  if (options.length) {
    const optList = el(doc, 'div', 'imp-decision-card-options', 'decision-options');
    for (const opt of options) {
      const isRec = Boolean(recId && opt.id === recId);
      const isOneWay = opt.door === 'one_way';
      const card = el(doc, 'div', 'imp-decision-card-option', 'decision-option');
      card.dataset['optionId'] = opt.id;
      card.dataset['door'] = isOneWay ? 'one_way' : 'two_way';
      if (isRec) card.dataset['recommended'] = 'true';

      const head = el(doc, 'div', 'imp-decision-card-option-head');
      const lbl = el(doc, 'span', 'imp-decision-card-option-label', 'decision-option-label');
      lbl.textContent = opt.label;
      const badges = el(doc, 'span', 'imp-decision-card-option-badges');
      if (isRec) badges.appendChild(mkDcBadge(doc, 'ok', 'Recommended', 'decision-recommended-badge'));
      badges.appendChild(mkDcBadge(doc, isOneWay ? 'danger' : 'neutral', isOneWay ? 'One-way' : 'Two-way', 'decision-door-badge'));
      head.append(lbl, badges);
      card.appendChild(head);

      const sum = (opt.summary ?? '').trim();
      if (sum) {
        const sp = el(doc, 'p', 'imp-decision-card-option-text', 'decision-option-summary');
        sp.textContent = sum;
        card.appendChild(sp);
      }
      if (isRec && rationale) {
        card.appendChild(mkLabeledPara(doc, 'imp-decision-card-option-text', 'decision-rationale', 'Why recommended:', rationale));
      }
      const tr = (opt.tradeoff ?? '').trim();
      if (tr) {
        card.appendChild(mkLabeledPara(doc, 'imp-decision-card-option-text', 'decision-option-tradeoff', 'Trade-off:', tr));
      }
      const nxt = (opt.what_happens_next ?? '').trim();
      if (nxt) {
        card.appendChild(mkLabeledPara(doc, 'imp-decision-card-option-text', 'decision-option-next', 'Next:', nxt));
      }

      if (opts.onChoose) {
        const variant = isOneWay ? 'danger' : isRec ? 'primary' : 'secondary';
        const btn = mkDcBtn(doc, variant, 'choose-option', `Choose ${opt.label}`, 'imp-decision-card-option-btn');
        btn.dataset['optionId'] = opt.id;
        btn.dataset['door'] = isOneWay ? 'one_way' : 'two_way';
        btn.dataset['primary'] = isRec ? 'true' : 'false';
        bindEv(btn, 'imp-action', () => {
          if (cur.pending || cur.opts.busy || !cur.opts.onChoose) return;
          const note = (cur.input ? cur.input.value : cur.draft).trim();
          runCardSubmit(cur, cur.opts.onChoose(opt, note), true);
        }, opts.signal);
        busyBtns.push(btn);
        card.appendChild(btn);
      }
      optList.appendChild(card);
    }
    nodes.push(optList);
  }

  const hasInput = Boolean(opts.onChoose || opts.onAskQuestion || opts.onOtherDirection);
  const hasBar = Boolean(opts.onAskQuestion || opts.onOtherDirection || opts.onPingLead || opts.onSnooze);
  cur.snoozeBtn = null;
  if (hasInput || hasBar) {
    const comp = el(doc, 'div', 'imp-decision-card-composer', 'decision-composer');
    if (hasInput) {
      let inp = cur.input;
      if (!inp) {
        inp = el<HTMLInputElement>(doc, 'input', 'imp-decision-card-input', 'decision-note-input');
        inp.type = 'text';
        inp.placeholder = NOTE_PLACEHOLDER;
        inp.setAttribute('aria-label', 'Add a note, question, or other direction');
        bindEv(inp, 'input', () => {
          cur.draft = inp!.value;
          cur.opts.onDraftChange?.(cur.draft);
        }, opts.signal);
        bindEv(inp, 'compositionstart', () => { cur.composing = true; }, opts.signal);
        bindEv(inp, 'compositionend', () => { cur.composing = false; }, opts.signal);
        cur.input = inp;
      }
      if (inp.value !== cur.draft) inp.value = cur.draft;
      comp.appendChild(inp);
    } else {
      cur.input = null;
    }

    if (hasBar) {
      const bar = el(doc, 'div', 'imp-decision-card-compose-actions', 'decision-compose-actions');
      const submitText = (
        placeholder: string,
        cb: ((text: string) => void | boolean | Promise<boolean>) | undefined,
      ): void => {
        if (!cb || cur.pending || cur.opts.busy || cur.composing) return;
        const text = (cur.input ? cur.input.value : cur.draft).trim();
        if (!text) {
          if (cur.input) {
            cur.input.placeholder = placeholder;
            cur.input.focus?.({ preventScroll: true });
          }
          return;
        }
        runCardSubmit(cur, cb(text), true);
      };
      if (opts.onAskQuestion) {
        const ask = mkDcBtn(doc, 'secondary', 'ask-question', 'Ask a question');
        ask.title = 'Ask a clarifying question without clearing options';
        bindEv(ask, 'imp-action', () => submitText(ASK_PLACEHOLDER, cur.opts.onAskQuestion), opts.signal);
        busyBtns.push(ask);
        bar.appendChild(ask);
      }
      if (opts.onOtherDirection) {
        const other = mkDcBtn(doc, 'ghost', 'other-direction', 'Other direction');
        other.title = 'Send a freeform decision instead of the listed options';
        bindEv(other, 'imp-action', () => submitText(OTHER_PLACEHOLDER, cur.opts.onOtherDirection), opts.signal);
        busyBtns.push(other);
        bar.appendChild(other);
      }
      if (opts.onPingLead) {
        const ping = mkDcBtn(doc, 'ghost', 'ping-lead', 'Ping lead');
        bindEv(ping, 'imp-action', () => { cur.opts.onPingLead?.(); }, opts.signal);
        bar.appendChild(ping);
      }
      if (opts.onSnooze) {
        const snz = mkDcBtn(doc, 'ghost', 'snooze', 'Snooze');
        snz.setAttribute('aria-haspopup', 'menu');
        snz.setAttribute('aria-expanded', 'false');
        snz.setAttribute('aria-label', `Snooze ${decision.headline.trim() || 'decision'}`);
        if (opts.snoozeMenuId) snz.setAttribute('aria-controls', opts.snoozeMenuId);
        bindEv(snz, 'imp-action', () => { cur.opts.onSnooze?.(snz); }, opts.signal);
        cur.snoozeBtn = snz;
        bar.appendChild(snz);
      }
      comp.appendChild(bar);
    }
    nodes.push(comp);
  } else {
    cur.input = null;
  }

  cur.busyBtns = busyBtns;
  syncCardBusy(cur);
  box.replaceChildren(...nodes);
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

  connectedCallback(): void {
    for (const k of ['kind', 'selected'] as const) {
      if (Object.prototype.hasOwnProperty.call(this, k)) {
        const self = this as unknown as Record<string, unknown>;
        const val = self[k];
        delete self[k];
        self[k] = val;
      }
    }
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
