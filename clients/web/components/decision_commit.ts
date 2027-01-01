// Pure, DOM-free direct-Store commit builder & discussion-thread contract for `<imp-decision-card>`.
// Mirrors `packages/services/src/decision.rs` (zero I/O, zero DOM, re-exported by `decision_card.ts`).

import { type DispatchProtocolVerbRequest, type ProtocolVerbBuilt, registerProtocolVerbBuilder } from '../core/commands';
import type { ButtonVariant, ImpButton } from './button';
import type { CanonicalDecisionData, CanonicalDecisionOption, DecisionOptionDoor } from './decision_card';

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
  /** When true, also accepts legacy pre-packet `decision_request` nodes for `start_discussion` and `decide`. */
  readonly allowLegacy?: boolean;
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
      readonly door: DecisionOptionDoor;
      readonly hasPolicyGrant: boolean;
      readonly discussionThreadId?: string;
      readonly channel?: string;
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

function isDecisionReqNode(node: CanonicalDecisionStoreNode | null | undefined): node is CanonicalDecisionStoreNode {
  if (!node || node.deleted === true) return false;
  const tags = node.tags.map(dcNormTag);
  if (!tags.includes('inbox') || tags.some((t) => t === 'task' || t === 'goal' || t === 'knowledge')) return false;
  const b = node.body;
  if (dcStr(b['inbox_kind']).toLowerCase() !== 'decision_request') return false;
  const trig = isDcRec(b['metadata']) ? dcStr(b['metadata']['trigger']) : '';
  return trig !== 'host_session_open' && trig !== 'safety_decision_require_confirmation';
}

/** Returns `true` when `node` carries a canonical `decision:v1` packet (`inbox` + `decision_request` + `decision_packet`). */
export function isCanonicalDecisionStoreNode(node: CanonicalDecisionStoreNode | null | undefined): boolean {
  return isDecisionReqNode(node) && isDcRec(node.body['decision_packet']);
}

/** Returns `true` for a legacy pre-packet `decision_request` inbox node eligible for `Discuss` / `decide`. */
export function isLegacyDecisionStoreNode(node: CanonicalDecisionStoreNode | null | undefined): boolean {
  return isDecisionReqNode(node) && !isDcRec(node.body['decision_packet'])
    && !isCosDraftLinkedDecision(node) && !hasQuorumOrCommandPolicyBody(node.body);
}

/** Derives the deterministic discussion root `message` ID (mirrors `derive_decision_discussion_thread_id`). */
export function deriveDecisionDiscussionThreadId(decisionId: string): string {
  let h1 = 0x811c9dc5, h2 = 0x9e3779b9;
  for (const b of new TextEncoder().encode(decisionId.trim())) {
    h1 = Math.imul(h1 ^ b, 0x01000193) >>> 0;
    h2 = Math.imul(h2 ^ b, 0x85ebca6b) >>> 0;
  }
  const hx = (n: number): string => n.toString(16).padStart(8, '0');
  return `msg-discuss-${hx(h1)}${hx(h2)}`;
}

/** Formats the seeded Markdown root message for a decision discussion thread (mirrors Rust when `initialMessage` is omitted). */
export function formatDecisionDiscussionSeed(
  headline: string,
  context: string,
  options: readonly Pick<CanonicalDecisionOption, 'id' | 'label' | 'summary' | 'tradeoff'>[],
  recommendedOptionId?: string,
  initialMessage?: string,
): string {
  const parts = [`**Decision:** ${headline.trim()}`];
  const ctx = context.trim();
  if (ctx) parts.push(ctx);
  if (options.length) {
    const rec = dcStr(recommendedOptionId);
    const lines = ['**Options:**'];
    for (const o of options) {
      const s = dcStr(o.summary), t = dcStr(o.tradeoff);
      lines.push(`- **${o.label.trim()}**${rec && o.id === rec ? ' *(Recommended)*' : ''}${s ? ` \u2014 ${s}` : ''}${t ? ` (Trade-off: ${t})` : ''}`);
    }
    parts.push(lines.join('\n'));
  }
  const msg = dcStr(initialMessage);
  if (msg) parts.push(`**Reply:** ${msg}`);
  return parts.join('\n\n');
}

const dcParseCh = (raw: string): string | null => {
  const s = raw.trim().replace(/^(?:channel:|#)/, '').trim().toLowerCase().replace(/\s+/g, '-').replace(/^-+|-+$/g, '');
  if (!s) return 'main';
  return s.length <= 64 && /^(?:imp::)?[a-z0-9._-]+$/.test(s) ? s : null;
};

const dcNormCh = (raw: string, node: CanonicalDecisionStoreNode): string | null => {
  if (raw) return dcParseCh(raw);
  const bc = dcStr(node.body['channel']);
  if (bc) { const p = dcParseCh(bc); if (p) return p; }
  for (const t of node.tags) {
    const nt = dcNormTag(t);
    if (nt.startsWith('channel:')) { const p = dcParseCh(nt.slice(8)); if (p) return p; }
  }
  return 'main';
};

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

/** Projects a canonical `decision_packet` Store node into `CanonicalDecisionData` (shared by Brief & CoS). */
export function projectCanonicalDecisionNode(
  node: CanonicalDecisionStoreNode,
  snoozedUntilMs = 0,
): CanonicalDecisionData | undefined {
  if (isCosDraftLinkedDecision(node)) return undefined;
  const b = node.body, pkt = isDcRec(b['decision_packet']) ? b['decision_packet'] : null;
  if (!pkt) return undefined;
  const headline = dcStr(pkt['headline']) || dcStr(pkt['question']) || dcStr(b['title']) || dcStr(b['prompt']);
  if (!headline) return undefined;
  const ds = dcStr(b['decision_status']).toLowerCase() === 'clarifying' ? 'clarifying' : 'open';
  const rawOpts = Array.isArray(pkt['options']) ? pkt['options'] : [];
  const options: CanonicalDecisionOption[] = [];
  for (let i = 0; i < rawOpts.length; i += 1) {
    const o = rawOpts[i];
    if (typeof o === 'string' && o.trim()) { options.push({ id: `opt-${i}`, label: o.trim(), door: 'two_way' }); continue; }
    if (!isDcRec(o)) continue;
    const label = dcStr(o['label']), id = dcStr(o['id']) || `opt-${i}`;
    if (!label || !id) continue;
    const sum = dcStr(o['summary']), tr = dcStr(o['tradeoff']), nx = dcStr(o['what_happens_next']);
    options.push({
      id,
      label,
      ...(sum ? { summary: sum } : {}),
      ...(tr ? { tradeoff: tr } : {}),
      ...(nx ? { what_happens_next: nx } : {}),
      door: o['door'] === 'one_way' ? 'one_way' : 'two_way',
    });
  }
  const ev = Array.isArray(pkt['evidence']) ? pkt['evidence'].filter(isDcRec) as unknown as CanonicalDecisionData['evidence'] : [];
  const clRaw = Array.isArray(b['clarifications']) ? b['clarifications'] : (Array.isArray(pkt['clarifications']) ? pkt['clarifications'] : []);
  const clarifications = clRaw.filter(isDcRec) as unknown as CanonicalDecisionData['clarifications'];
  const ifIgn = dcStr(pkt['if_ignored']);
  const tech = dcStr(pkt['technical_details']);
  const recId = dcStr(pkt['recommended_option_id']);
  const recRat = dcStr(pkt['recommendation_rationale']);
  const discTid = dcStr(b['discussion_thread_id']);
  const meta = isDcRec(b['metadata']) ? b['metadata'] : null;
  const rawGrant = meta?.['policy_grant'];
  const parsedGrant = rawGrant != null ? parsePolicyGrant(rawGrant) : null;
  const policyGrant = parsedGrant && typeof parsedGrant !== 'string' ? parsedGrant : undefined;
  return {
    decision_id: node.id,
    decision_status: ds,
    headline,
    context: dcStr(pkt['context']) || dcStr(pkt['why_blocked']) || dcStr(b['context']),
    ...(ifIgn ? { if_ignored: ifIgn } : {}),
    evidence: ev,
    ...(tech ? { technical_details: tech } : {}),
    options,
    ...(recId ? { recommended_option_id: recId } : {}),
    ...(recRat ? { recommendation_rationale: recRat } : {}),
    clarifications,
    ...(snoozedUntilMs > 0 ? { snoozed_until_ms: snoozedUntilMs } : {}),
    ...(discTid ? { discussion_thread_id: discTid } : {}),
    ...(policyGrant ? { policy_grant: policyGrant } : {}),
  };
}

/** Projects a non-draft, non-quorum legacy `decision_request` (including 0-option) into `CanonicalDecisionData`. */
export function projectLegacyDecisionNode(
  node: CanonicalDecisionStoreNode,
  snoozedUntilMs = 0,
): CanonicalDecisionData | undefined {
  if (!isLegacyDecisionStoreNode(node) || isCosDraftLinkedDecision(node)) return undefined;
  const b = node.body;
  const headline = dcStr(b['title']) || dcStr(b['prompt']) || dcStr(b['question']) || dcStr(node.id);
  if (!headline) return undefined;
  const rawOpts = Array.isArray(b['options']) ? b['options'] : (Array.isArray(b['choices']) ? b['choices'] : []);
  const options: CanonicalDecisionOption[] = rawOpts
    .filter((o): o is string => typeof o === 'string')
    .map((o) => o.trim())
    .filter(Boolean)
    .map((label) => ({ id: label, label, door: 'two_way' as const }));
  const discTid = dcStr(b['discussion_thread_id']);
  return {
    decision_id: node.id,
    decision_status: 'open',
    headline,
    context: dcStr(b['context']) || dcStr(b['reason']) || dcStr(b['summary']),
    evidence: [],
    options,
    clarifications: [],
    ...(snoozedUntilMs > 0 ? { snoozed_until_ms: snoozedUntilMs } : {}),
    ...(discTid ? { discussion_thread_id: discTid } : {}),
  };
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

export function parsePolicyGrant(raw: unknown): PolicyGrantSpec | string {
  if (!isDcRec(raw)) return 'policy_grant must be an object';
  const taskId = dcStr(raw['task_id']), originId = dcStr(raw['origin_message_id']);
  if (!taskId || !originId) return 'policy_grant requires task_id and origin_message_id';
  const rawRoots = raw['roots'];
  if (!Array.isArray(rawRoots) || !rawRoots.length) return 'policy_grant requires non-empty roots';
  const roots: ('core' | 'imp')[] = [];
  for (const r of rawRoots) {
    if (r !== 'core' && r !== 'imp') {
      return `invalid protected root '${typeof r === 'string' ? r : typeof r}'`;
    }
    if (roots.includes(r)) return `duplicate protected root '${r}'`;
    roots.push(r);
  }
  const reasonRaw = raw['reason'], optIdRaw = raw['option_id'], wtRaw = raw['wait_target'];
  if (reasonRaw != null && typeof reasonRaw !== 'string') return 'policy_grant reason must be a string';
  if (optIdRaw != null && typeof optIdRaw !== 'string') return 'policy_grant option_id must be a string';
  if (wtRaw != null && typeof wtRaw !== 'string') return 'policy_grant wait_target must be a string';
  const reason = reasonRaw == null ? undefined : dcStr(reasonRaw);
  if (reason && new TextEncoder().encode(reason).byteLength > 512) return 'policy_grant reason exceeds 512 bytes';
  const optionId = optIdRaw == null ? undefined : dcStr(optIdRaw);
  if (optIdRaw != null && !optionId) return 'policy_grant option_id must not be empty';
  const waitTarget = wtRaw == null ? undefined : dcStr(wtRaw);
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
  withMarker = true,
): string[] {
  const seen = new Set<string>();
  const add = (raw: string): void => { const t = dcNormTag(raw); if (t) seen.add(t); };
  for (const raw of existingTags) {
    const t = dcNormTag(raw);
    if (t && !t.startsWith('status:') && !t.startsWith('attention:')) seen.add(t);
  }
  add('inbox');
  if (withMarker) add('decision:v1');
  add(`status:${inboxStatus}`);
  if (inboxStatus === 'pending') add(`attention:${attentionReason || 'decision'}`);
  return [...seen];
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
  if (isCosDraftLinkedDecision(node)) {
    return fail(400, 'E_COS_DRAFT_BYPASS', `Decision '${node.id}' targets a cos.draft and must route through cos.control`);
  }
  if (hasQuorumOrCommandPolicyBody(node.body)) {
    return fail(400, 'E_VALIDATION', `Decision '${node.id}' uses a quorum/command approval policy and cannot be answered via decision:v1`);
  }
  const isCanon = isCanonicalDecisionStoreNode(node);
  const isLegacy = !isCanon && opts?.allowLegacy === true && isDecisionReqNode(node);
  if (!isCanon && !isLegacy) {
    return fail(400, 'E_VALIDATION', `Inbox item '${node.id}' is not a canonical decision:v1 node`);
  }
  if (!Number.isFinite(nowMs) || nowMs <= 0) {
    return fail(400, 'E_VALIDATION', 'Decision timestamp must be positive');
  }
  const opId = dcStr(payload['client_op_id']);
  if (opId && (opId === '.' || opId === '..' || !/^[A-Za-z0-9._:-]{1,128}$/.test(opId))) {
    return fail(400, 'E_VALIDATION', 'Invalid client_op_id');
  }
  const ts = Math.trunc(nowMs);
  const actor = dcCanonActor(actorRaw);
  const b = node.body;
  const pkt = isCanon ? (b['decision_packet'] as Record<string, unknown>) : null;
  const prevDecisionStatus = dcStr(b['decision_status']).toLowerCase();
  const prevInboxStatus = dcStr(b['status']).toLowerCase() || 'pending';
  const action = dcStr(payload['action']).toLowerCase() || 'decide';
  const existingDisc = dcStr(b['discussion_thread_id']);
  const noopRes = (
    decisionStatus: 'clarifying' | 'answered' | 'cancelled',
    inboxStatus: 'pending' | 'responded' | 'cancelled',
    extra: Record<string, unknown> = {},
    disc?: { readonly discussionThreadId: string; readonly channel: string },
    door: DecisionOptionDoor = 'two_way',
    hasPolicyGrant = false,
  ): CanonicalDecisionRespondCommitResult => ({
    ok: true, changed: false, nodeId: node.id, version: node.version, decisionStatus, inboxStatus,
    door, hasPolicyGrant,
    ...(disc ?? {}), preconditions: [], ops: [],
    responseBody: { ok: true, id: node.id, status: prevInboxStatus, ...(isCanon ? { decision_status: prevDecisionStatus || decisionStatus } : {}), version: node.version, changed: false, ...extra },
  });
  if (action === 'start_discussion' && existingDisc) {
    const ch = dcNormCh(dcStr(payload['channel']), node) ?? 'main';
    const ib = prevInboxStatus === 'responded' || prevInboxStatus === 'cancelled' ? prevInboxStatus : 'pending';
    const ds = ib === 'responded' ? 'answered' : ib === 'cancelled' ? 'cancelled' : 'clarifying';
    return noopRes(ds, ib, { discussion_thread_id: existingDisc, thread_id: existingDisc, channel: ch }, { discussionThreadId: existingDisc, channel: ch });
  }
  if (
    action === 'decide' && opId && prevInboxStatus === 'responded'
    && (!isCanon || prevDecisionStatus === 'answered' || prevDecisionStatus === 'resolved')
    && dcStr(b['resolution_client_op_id']) === opId
  ) {
    const reqOpt = dcStr(payload['option_id']), reqOther = dcStr(payload['other_direction']), reqNote = dcStr(payload['note']);
    const same = reqOpt
      ? (isCanon ? dcStr(b['chosen_option_id']) === reqOpt && dcStr(b['answer_text']) === reqNote : dcStr(b['answer']) === reqOpt)
      : (!dcStr(b['chosen_option_id']) && dcStr(isCanon ? b['answer_text'] : b['answer']) === reqOther);
    if (!same) return fail(409, 'E_IDEMPOTENCY_CONFLICT', `client_op_id '${opId}' was already used for a different resolution on '${node.id}'`);
    const replayOpt = isCanon && reqOpt && Array.isArray(pkt?.['options'])
      ? pkt!['options'].find((o) => isDcRec(o) && dcStr(o['id']) === reqOpt) as Record<string, unknown> | undefined
      : undefined;
    const replayDoor: DecisionOptionDoor =
      replayOpt?.['door'] === 'one_way' || replayOpt?.['door'] === 'one-way' ? 'one_way' : 'two_way';
    let replayGrant = false;
    if (replayOpt?.['door'] === 'one_way' && reqOpt) {
      const rMeta = isDcRec(b['metadata']) ? b['metadata'] : null;
      const rRaw = rMeta?.['policy_grant'] ?? replayOpt?.['policy_grant'] ?? opts?.policyGrant;
      const rParsed = rRaw != null ? parsePolicyGrant(rRaw) : null;
      if (rParsed && typeof rParsed !== 'string') {
        replayGrant = !rParsed.option_id || rParsed.option_id === reqOpt;
      }
    }
    return noopRes('answered', 'responded', { answer: b['answer'], response: b['response'], ...(existingDisc ? { discussion_thread_id: existingDisc } : {}) }, undefined, replayDoor, replayGrant);
  }
  const expVer = payload['expected_version'];
  if (typeof expVer === 'number' && Number.isFinite(expVer) && Math.trunc(expVer) !== node.version) {
    return fail(409, 'E_CAS_CONFLICT', `Version mismatch on '${node.id}': expected ${Math.trunc(expVer)}, got ${node.version}`);
  }
  if (prevInboxStatus !== 'pending' || (isCanon && prevDecisionStatus !== 'open' && prevDecisionStatus !== 'clarifying')) {
    return fail(409, 'E_INVALID_STATE', `Decision '${node.id}' is already '${prevDecisionStatus || prevInboxStatus}'`);
  }
  if (isLegacy && action !== 'start_discussion' && action !== 'decide') {
    return fail(400, 'E_VALIDATION', `Unsupported legacy decision action '${action}'`);
  }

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
  const evBase = { node_id: node.id, request_id: node.id, actor, at_ms: ts, handles };
  const opField = opId ? { client_op_id: opId } : {};

  if (action === 'start_discussion') {
    const ch = dcNormCh(dcStr(payload['channel']), node);
    if (!ch) return fail(400, 'E_VALIDATION', `Invalid discussion channel '${dcStr(payload['channel'])}'`);
    const tid = deriveDecisionDiscussionThreadId(node.id);
    const rawOpts: unknown[] = pkt
      ? (Array.isArray(pkt['options']) ? pkt['options'] : [])
      : (Array.isArray(b['options']) ? b['options'] : (Array.isArray(b['choices']) ? b['choices'] : []));
    const seedOpts = rawOpts.flatMap((o, i) => {
      if (typeof o === 'string' && o.trim()) return [{ id: `opt_${i}`, label: o.trim() }];
      if (isDcRec(o) && dcStr(o['label'])) return [{ id: dcStr(o['id']) || `opt_${i}`, label: dcStr(o['label']), summary: dcStr(o['summary']), tradeoff: dcStr(o['tradeoff']) }];
      return [];
    });
    const initMsg = dcStr(payload['message']);
    const seed = formatDecisionDiscussionSeed(
      dcStr(pkt?.['headline']) || dcStr(b['title']) || dcStr(b['prompt']) || dcStr(b['question']) || node.id,
      dcStr(pkt?.['context']) || dcStr(b['context']) || dcStr(b['reason']) || dcStr(b['summary']),
      seedOpts,
      dcStr(pkt?.['recommended_option_id']),
      initMsg,
    );
    nextBody['status'] = 'pending';
    nextBody['discussion_thread_id'] = tid;
    if (isCanon) nextBody['decision_status'] = 'clarifying';
    const nextTags = canonicalDecisionTags(node.tags, 'pending', attentionReason, isCanon);
    const dOps: Record<string, unknown>[] = [{ PutNode: { id: node.id, tags: nextTags, owner, body: nextBody } }];
    if (isCanon) {
      dOps.push({
        EmitEvent: {
          kind: 'decision.clarifying', actor, target: node.id,
          payload: { ...evBase, status: 'pending', prev_decision_status: prevDecisionStatus, decision_status: 'clarifying', discussion_thread_id: tid, discussion_started: true, channel: ch },
        },
      });
    }
    dOps.push(
      { PutNode: { id: tid, tags: ch === 'main' ? ['message'] : ['message', `channel:${ch}`], owner: actor, body: { body: seed, text: seed, author: actor, channel: ch, created_at: ts, ...opField } } },
      { PutEdge: { src: tid, dst: `node:${node.id}`, kind: 'about' } },
      { EmitEvent: { kind: 'decision.discussion_started', actor, target: node.id, payload: { ...evBase, discussion_thread_id: tid, channel: ch, ...(initMsg ? { message: initMsg } : {}), ...opField } } },
      { EmitEvent: { kind: 'message', actor, target: tid, payload: { message_id: tid, channel: ch, ...opField } } },
    );
    return {
      ok: true, changed: true, nodeId: node.id, version: node.version + 1,
      decisionStatus: 'clarifying', inboxStatus: 'pending', door: 'two_way', hasPolicyGrant: false,
      discussionThreadId: tid, channel: ch,
      preconditions: [...preconditions, { NodeVersion: { id: tid, expected: 0 } }],
      ops: dOps,
      responseBody: { ok: true, id: node.id, status: 'pending', ...(isCanon ? { decision_status: 'clarifying' } : {}), version: node.version + 1, discussion_thread_id: tid, thread_id: tid, channel: ch, changed: true },
    };
  }

  if (action === 'ask_question') {
    const question = dcStr(payload['question']);
    if (!question) return fail(400, 'E_VALIDATION', 'Clarifying question must not be empty');
    const qMsgId = dcStr(payload['question_message_id'] ?? payload['message_id']);
    const prevCl = Array.isArray(b['clarifications']) ? b['clarifications'].filter(isDcRec) : [];
    if (qMsgId && prevCl.some((c) => dcStr(c['question_message_id']) === qMsgId)) {
      return noopRes('clarifying', 'pending', { status: 'pending', decision_status: 'clarifying' });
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
      ...evBase,
      status: 'pending',
      prev_decision_status: prevDecisionStatus,
      decision_status: 'clarifying',
      ...(existingDisc ? { discussion_thread_id: existingDisc } : {}),
      clarification: entry,
    };
    return {
      ok: true,
      changed: true,
      nodeId: node.id,
      version: node.version + 1,
      decisionStatus: 'clarifying',
      inboxStatus: 'pending',
      door: 'two_way',
      hasPolicyGrant: false,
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
            ...evBase,
            status: 'cancelled',
            prev_decision_status: prevDecisionStatus,
            decision_status: 'cancelled',
            ...(reason ? { close_reason: reason } : {}),
            ...(existingDisc ? { discussion_thread_id: existingDisc } : {}),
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
      door: 'two_way',
      hasPolicyGrant: false,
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
  if (isLegacy) {
    const allowed = (Array.isArray(b['options']) ? b['options'] : Array.isArray(b['choices']) ? b['choices'] : [])
      .filter((x): x is string => typeof x === 'string').map((x) => x.trim()).filter(Boolean);
    const ans = dcStr(rawOptId) || dcStr(rawOther);
    if (!ans) return fail(400, 'E_VALIDATION', 'other_direction must not be empty');
    if (allowed.length && !allowed.includes(ans)) {
      return fail(400, 'E_VALIDATION', `Decision answer '${ans}' is not one of allowed options`);
    }
    legacyAnswer = ans;
    responseVal = { text: ans, value: ans };
    nextBody['status'] = 'responded';
    nextBody['answer'] = ans;
    nextBody['response'] = responseVal;
    nextBody['resolved_by'] = actor;
    nextBody['resolved_at'] = ts;
    if (opId) nextBody['resolution_client_op_id'] = opId;
    const nextTags = canonicalDecisionTags(node.tags, 'responded', attentionReason, false);
    const lPre: Record<string, unknown>[] = [...preconditions];
    const lOps: Record<string, unknown>[] = [
      { PutNode: { id: node.id, tags: nextTags, owner, body: nextBody } },
      { EmitEvent: { kind: 'decision.resolved', actor, target: node.id, payload: { node_id: node.id, request_id: node.id, status: 'responded', cancelled: false, answer: ans, response: responseVal, resolved_by: actor, resolved_at: ts, handles } } },
    ];
    appendLinkedMessageWaitCleanup(node, opts?.linkedMessage, actor, 'decision answered', lPre, lOps);
    return {
      ok: true, changed: true, nodeId: node.id, version: node.version + 1, decisionStatus: 'answered', inboxStatus: 'responded',
      door: 'two_way', hasPolicyGrant: false,
      preconditions: lPre, ops: lOps,
      responseBody: { ok: true, id: node.id, status: 'responded', version: node.version + 1, answer: ans, response: responseVal, ...(existingDisc ? { discussion_thread_id: existingDisc } : {}), changed: true },
    };
  }
  if (rawOptId !== undefined && rawOptId !== null && String(rawOptId).trim() !== '') {
    const oid = dcStr(rawOptId);
    const rawOpts = Array.isArray(pkt!['options']) ? pkt!['options'] : [];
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
  if (opId) nextBody['resolution_client_op_id'] = opId;
  nextBody['answered_at_ms'] = ts;
  nextBody['answered_by'] = actor;
  nextBody['answer'] = legacyAnswer;
  nextBody['response'] = responseVal;
  nextBody['resolved_by'] = actor;
  nextBody['resolved_at'] = ts;

  const nextTags = canonicalDecisionTags(node.tags, 'responded', attentionReason);
  const answeredPayload: Record<string, unknown> = {
    ...evBase,
    status: 'responded',
    prev_decision_status: prevDecisionStatus,
    decision_status: 'answered',
    ...(chosenOptionId !== null ? { chosen_option_id: chosenOptionId } : {}),
    ...(answerText !== null ? { answer_text: answerText } : {}),
    ...(existingDisc ? { discussion_thread_id: existingDisc } : {}),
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
      if (opts && 'policyNode' in opts && opts.policyNode !== undefined) {
        const pn = opts.policyNode && !opts.policyNode.deleted ? opts.policyNode : null;
        let prevGrants: Record<string, unknown>[] = [];
        if (pn) {
          if (!isDcRec(pn.body)) {
            return fail(400, 'E_VALIDATION', `Refusing to update '${PROTECTED_ROOT_APPROVALS_NODE_ID}': policy body must be an object`);
          }
          if (pn.body['body_truncated'] === true) {
            return fail(409, 'E_BODY_TRUNCATED', `Refusing to update '${PROTECTED_ROOT_APPROVALS_NODE_ID}': policy body was truncated`);
          }
          if (pn.body['schema_version'] !== undefined && pn.body['schema_version'] !== 1) {
            return fail(400, 'E_VALIDATION', `Refusing to update '${PROTECTED_ROOT_APPROVALS_NODE_ID}': unsupported schema_version (expected 1)`);
          }
          const rawGrants = pn.body['grants'];
          if (rawGrants !== undefined) {
            if (!Array.isArray(rawGrants) || !rawGrants.every(isDcRec)) {
              return fail(400, 'E_VALIDATION', `Refusing to update '${PROTECTED_ROOT_APPROVALS_NODE_ID}': grants must be an array of objects`);
            }
            prevGrants = rawGrants;
          }
        }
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
  const door: DecisionOptionDoor =
    chosenOption?.['door'] === 'one_way' || chosenOption?.['door'] === 'one-way' ? 'one_way' : 'two_way';
  return {
    ok: true,
    changed: true,
    nodeId: node.id,
    version: node.version + 1,
    decisionStatus: 'answered',
    inboxStatus: 'responded',
    door,
    hasPolicyGrant,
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
      ...(existingDisc ? { discussion_thread_id: existingDisc } : {}),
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

// ---------------------------------------------------------------------------
// Document-scoped Permissions UI provider contract (zero cross-plugin imports)
// ---------------------------------------------------------------------------

/**
 * Canonical lowercase shell-execution tool identifiers and titles.
 * Kept in exact parity with `KNOWN_SHELL_TOOL_NAMES` in
 * `packages/permissions/src/policy.rs` (verified by unit tests).
 */
export const KNOWN_SHELL_TOOL_NAMES: readonly string[] = Object.freeze([
  'bash',
  'sh',
  'zsh',
  'shell',
  'run_shell',
  'run_command',
  'run_shell_command',
  'execute_command',
  'execute',
  'exec_command',
  'command_execution',
  'shell_command',
  'terminal',
  'run command',
  'run shell command',
  'execute command',
]);

const KNOWN_SHELL_TOOL_SET: ReadonlySet<string> = new Set(KNOWN_SHELL_TOOL_NAMES);

/** Returns `true` when `tool` is a recognized shell-execution tool identifier or title. */
export const isShellToolName = (tool: string | null | undefined): boolean =>
  typeof tool === 'string' && KNOWN_SHELL_TOOL_SET.has(tool.trim().toLowerCase());

/** Document event dispatched when a host surface wants the `permissions` UI plugin loaded on demand. */
export const PERMISSIONS_UI_REQUEST_EVENT = 'imp:request-permissions-ui' as const;

export type AgentPermissionPolicyId =
  | 'always_ask'
  | 'auto_allow_read_only'
  | 'auto_allow_in_workspace'
  | 'auto_allow_all';

export type PermissionActionMatcher =
  | { readonly kind: 'tool'; readonly value: string }
  | { readonly kind: 'shell_exact'; readonly value: string }
  | { readonly kind: 'shell_prefix'; readonly value: string }
  | { readonly kind: 'class'; readonly value: 'read' | 'two_way' | 'one_way' }
  | { readonly kind: 'any' };

export type PermissionScopeMatcher =
  | { readonly kind: 'path_prefix'; readonly value: string }
  | { readonly kind: 'workspace'; readonly value: string }
  | { readonly kind: 'channel'; readonly value: string }
  | { readonly kind: 'thread'; readonly value: string };

export type PermissionRuleLifetime =
  | { readonly kind: 'session'; readonly value: string }
  | { readonly kind: 'until'; readonly value: number }
  | { readonly kind: 'always' };

export interface PermissionRule {
  readonly id: string;
  readonly effect: 'allow' | 'deny';
  readonly what: readonly PermissionActionMatcher[];
  readonly where: readonly PermissionScopeMatcher[];
  readonly when: PermissionRuleLifetime;
  readonly created_at_ms: number;
  readonly created_by: string;
}

export type PermissionWhatKey = 'exact' | 'prefix' | 'read' | 'two_way' | 'all';
export type PermissionWhereKey = 'workspace' | 'channel' | 'thread' | 'everywhere';
export type PermissionWhenKey = 'once' | '1h' | 'session' | 'always';

export interface PermissionScopeSelection {
  readonly what: PermissionWhatKey;
  readonly where: PermissionWhereKey;
  readonly when: PermissionWhenKey;
}

export interface PermissionScopeOption<K extends string> {
  readonly key: K;
  readonly label: string;
  readonly title?: string;
}

export interface PermissionScopePrompt {
  readonly tool: string | null;
  readonly command: string;
  readonly rawCommand?: string | undefined;
  readonly workspace?: string | null | undefined;
  readonly channel?: string | null | undefined;
  readonly threadId?: string | null | undefined;
  readonly sessionId: string | null;
}

export interface PermissionScopePicker {
  readonly toggle: HTMLButtonElement;
  readonly panel: HTMLDivElement;
  sync(prompt: PermissionScopePrompt, disabled: boolean): void;
  selection(): PermissionScopeSelection;
  willSave(): boolean;
  setVisible(visible: boolean): void;
}

export interface PermissionCardActionLike {
  readonly key: string;
  readonly label: string;
  readonly pendingLabel: string;
  readonly variant: ButtonVariant;
  readonly actionAttr: string;
  readonly optionId: string;
  readonly title?: string | undefined;
  readonly confirm?: unknown;
}

export interface PermissionCardPromptLike<A extends PermissionCardActionLike = PermissionCardActionLike>
  extends PermissionScopePrompt {
  readonly kind: 'approval' | 'decision';
  readonly actions: readonly A[];
}

export interface PermissionCardActionsHost<
  A extends PermissionCardActionLike = PermissionCardActionLike,
  P extends PermissionCardPromptLike<A> = PermissionCardPromptLike<A>,
> {
  readonly root: HTMLElement;
  readonly actionsEl: HTMLDivElement;
  readonly picker: PermissionScopePicker;
  readonly buttons: Map<string, ImpButton>;
  actionsSig: string;
  prompt: P;
}

export interface PermissionRuleCommitInput {
  readonly node: { readonly version: number; readonly body: Readonly<Record<string, unknown>> } | null;
  readonly readData: Readonly<Record<string, unknown>>;
  readonly rule: PermissionRule;
  readonly principal: string;
  readonly nowMs: number;
}

export type PermissionRuleCommitResult =
  | {
      readonly ok: true;
      readonly precondition: Readonly<Record<string, unknown>>;
      readonly op: Readonly<Record<string, unknown>>;
    }
  | {
      readonly ok: false;
      readonly status: number;
      readonly code: string;
      readonly error: string;
    };

export interface SavedPermissionRule {
  readonly id: string;
  readonly effect: 'allow' | 'deny';
  readonly what: readonly Readonly<Record<string, unknown>>[];
  readonly where: readonly Readonly<Record<string, unknown>>[];
  readonly when: Readonly<Record<string, unknown>>;
  readonly created_at_ms: number;
  readonly created_by: string;
}

export interface PermissionRulesSnapshot {
  readonly version: number;
  readonly defaultPolicy: AgentPermissionPolicyId | null;
  readonly rules: readonly SavedPermissionRule[];
}

export interface PermissionRulesApi {
  load(signal?: AbortSignal): Promise<PermissionRulesSnapshot>;
  save(
    expectedVersion: number,
    next: { readonly defaultPolicy: AgentPermissionPolicyId | null; readonly rules: readonly SavedPermissionRule[] },
    signal?: AbortSignal,
  ): Promise<{ readonly ok: true; readonly version?: number } | { readonly ok: false; readonly conflict?: boolean; readonly error: string }>;
}

export interface PermissionRulesStoreIo {
  readNode(
    id: string,
    signal?: AbortSignal,
  ): Promise<{ readonly result: unknown; readonly bodyTruncated?: boolean | undefined }>;
  commit(
    payload: {
      readonly preconditions: readonly Readonly<Record<string, unknown>>[];
      readonly ops: readonly Readonly<Record<string, unknown>>[];
    },
    signal?: AbortSignal,
  ): Promise<{ readonly ok: boolean; readonly status: number; readonly data: unknown }>;
}

export interface PermissionsSettingsPanelOptions {
  readonly api: PermissionRulesApi;
  readonly now: () => number;
  readonly getConfiguredPolicy: () => unknown;
  readonly onCues: (cues: { readonly status?: string }) => void;
  readonly onLayout: () => void;
  readonly signal: AbortSignal;
}

export interface PermissionsSettingsPanelHandle {
  sync(open: boolean): void;
  refresh(): Promise<void>;
  reset(): void;
  markDirtyOnError(): void;
  dispose(): void;
}

export interface PermissionsUiProvider {
  readonly rulesNodeId: string;
  createScopePicker(doc: Document, signal: AbortSignal, onChange: () => void): PermissionScopePicker;
  syncCardActions<A extends PermissionCardActionLike, P extends PermissionCardPromptLike<A>>(
    doc: Document,
    signal: AbortSignal,
    host: PermissionCardActionsHost<A, P>,
    busyKey: string | null,
    resuming: boolean,
    onSubmit: (prompt: P, action: A, btn: ImpButton, scope?: PermissionScopeSelection) => void,
  ): void;
  buildRule(
    prompt: PermissionScopePrompt,
    sel: PermissionScopeSelection,
    nowMs: number,
    clientOpId: string,
    createdBy?: string,
  ): { readonly ok: true; readonly rule: PermissionRule | null } | { readonly ok: false; readonly error: string };
  prepareRuleCommit(input: PermissionRuleCommitInput): PermissionRuleCommitResult;
  createRulesApi(io: PermissionRulesStoreIo): PermissionRulesApi;
  mountSettingsPanel(panel: HTMLElement, opts: PermissionsSettingsPanelOptions): PermissionsSettingsPanelHandle;
}

type PermUiListener = (provider: PermissionsUiProvider | null) => void;
interface PermUiSlot {
  provider: PermissionsUiProvider | null;
  readonly listeners: Set<PermUiListener>;
}

const permUiSlots = new WeakMap<object, PermUiSlot>();
const permUiSlot = (doc: object): PermUiSlot => {
  let s = permUiSlots.get(doc);
  if (!s) {
    s = { provider: null, listeners: new Set() };
    permUiSlots.set(doc, s);
  }
  return s;
};
const notifyPermUi = (s: PermUiSlot): void => {
  for (const fn of Array.from(s.listeners)) fn(s.provider);
};

/** Registers the active {@link PermissionsUiProvider} for `doc` until disposed or `signal` aborts. */
export function registerPermissionsUiProvider(
  doc: object,
  provider: PermissionsUiProvider,
  signal?: AbortSignal,
): () => void {
  if (signal?.aborted) return () => {};
  const s = permUiSlot(doc);
  s.provider = provider;
  notifyPermUi(s);
  const dispose = (): void => {
    if (s.provider !== provider) return;
    s.provider = null;
    notifyPermUi(s);
  };
  signal?.addEventListener('abort', dispose, { once: true });
  return dispose;
}

/** Returns the currently registered {@link PermissionsUiProvider} for `doc`, or `null`. */
export const getPermissionsUiProvider = (doc: object | null | undefined): PermissionsUiProvider | null =>
  doc ? (permUiSlots.get(doc)?.provider ?? null) : null;

/** Subscribes to {@link PermissionsUiProvider} registration/disposal changes on `doc`. */
export function observePermissionsUiProvider(
  doc: object,
  onChange: PermUiListener,
  signal?: AbortSignal,
): () => void {
  if (signal?.aborted) return () => {};
  const s = permUiSlot(doc);
  s.listeners.add(onChange);
  const dispose = (): void => { s.listeners.delete(onChange); };
  signal?.addEventListener('abort', dispose, { once: true });
  return dispose;
}

/** Requests on-demand loading of the `permissions` UI plugin when none is registered on `doc`. */
export function requestPermissionsUiProvider(doc: EventTarget | null | undefined): void {
  if (!doc || getPermissionsUiProvider(doc) || typeof doc.dispatchEvent !== 'function') return;
  if (typeof CustomEvent === 'function') doc.dispatchEvent(new CustomEvent(PERMISSIONS_UI_REQUEST_EVENT));
}
