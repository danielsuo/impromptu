// Pure, DOM-free 5-band CoS Cockpit projection and `cos/control` wire contracts.
// Zero cross-package imports; mirrors `packages/cos/src/{control,projection,reactions}.rs`.

import type { BadgeTone } from '@imp/components/badge';
import {
  type CanonicalDecisionData,
  isCanonicalDecisionStoreNode,
  isCosDraftLinkedDecision,
  projectCanonicalDecisionNode,
  projectLegacyDecisionNode,
} from '@imp/components/decision_card';
import { type ListeningPillModel, resolveListeningPill } from '@imp/components/listening_pill';
import {
  MISSING_VALUE,
  escapeApprovalText,
  formatCount,
  formatDuration,
  formatRelativeTime,
} from '@imp/core/format';
import type { JsonValue } from '@imp/core/idb';
import type { Commitment, Draft, LoopDef, LoopRun, TriggerDef } from './types.gen.d.ts';

export const COS_CONTROL_ENDPOINT = 'cos/control' as const;
export const COS_CONTROL_COMMAND = 'cos.control' as const;
export const COS_DEFAULT_SCOPE_ID = 'default' as const;
export const COS_MAX_OPEN_FLAGS_PER_SCOPE = 10;
export const COS_MAX_QUERY_LIMIT = 200;
export const COS_DEFAULT_QUERY_LIMIT = 100;

export const COS_NODE_KINDS = {
  inbox: 'inbox',
  draft: 'cos.draft',
  commitment: 'cos.commitment',
  loopRun: 'cos.loop_run',
  triggerDef: 'cos.trigger_def',
  loopDef: 'cos.loop_def',
  loopBinding: 'cos.loop_binding',
  artifact: 'artifact',
} as const;

export const COS_TAG_KB_PROPOSED = 'kb:proposed' as const;
export const COS_TAG_PREF_PROPOSAL = 'cos:preference_proposal' as const;

export type AttentionReason = 'decision' | 'review' | 'triage' | 'stalled';
export type LoopRunStatus =
  | 'ready'
  | 'running'
  | 'sleeping'
  | 'waiting_event'
  | 'paused_human'
  | 'paused'
  | 'circuit_open'
  | 'done';
export type CatalogStatus = 'available' | 'pending_approval' | 'provider_disabled' | 'retired';
export type CosTrustClass = Draft['hwm_trust_class'];
export type CosDoorWire = 'read' | 'two_way' | 'one_way';

export type CosControlAction =
  | 'pause_run'
  | 'resume_run'
  | 'cancel_run'
  | 'reset_breaker'
  | 'kick_run'
  | 'approve_draft'
  | 'reject_draft'
  | 'edit_draft'
  | 'pause_scope'
  | 'resume_scope';

const CONTROL_ACTIONS = new Set<string>([
  'pause_run',
  'resume_run',
  'cancel_run',
  'reset_breaker',
  'kick_run',
  'approve_draft',
  'reject_draft',
  'edit_draft',
  'pause_scope',
  'resume_scope',
]);

const RUN_STATUSES = new Set<string>([
  'ready',
  'running',
  'sleeping',
  'waiting_event',
  'paused_human',
  'paused',
  'circuit_open',
  'done',
]);

const CLOSED_INBOX = new Set<string>(['resolved', 'responded', 'cancelled', 'denied', 'dismissed', 'expired']);
const SHA256_RE = /^[0-9a-fA-F]{64}$/;
const MAX_SCOPE_ENVELOPE_LEN = 112;
const MAX_SCOPE_ENVELOPE_SEGMENTS = 16;
const SCOPE_ENVELOPE_SEG_RE = /^[a-z0-9._-]+$/;
const UPGRADE_BLOCK_REASONS = new Set<string>([
  'none',
  'initial_approval',
  'ring_sha_changed',
  'tool_widening',
  'manifest_widening',
]);

export type CosUpgradeBlockReason =
  | 'none'
  | 'initial_approval'
  | 'ring_sha_changed'
  | 'tool_widening'
  | 'manifest_widening';

export interface CosManifestUpgradeDiff {
  readonly providerPkg: string;
  readonly providerRing: LoopDef['provider_ring'];
  readonly previousSha256: string | null;
  readonly approvedSha256: string | null;
  readonly candidateSha256: string;
  readonly addedLoops: readonly string[];
  readonly removedLoops: readonly string[];
  readonly addedTriggers: readonly string[];
  readonly removedTriggers: readonly string[];
  readonly addedTools: readonly string[];
  readonly removedTools: readonly string[];
  readonly widenedEventKinds: readonly string[];
  readonly budgetRaised: boolean;
  readonly toolWidened: boolean;
  readonly requiresApproval: boolean;
  readonly reason: CosUpgradeBlockReason;
}

export interface CosRawNode {
  readonly id: string;
  readonly tags: readonly string[];
  readonly owner: string;
  readonly body: Readonly<Record<string, unknown>>;
  readonly version: number;
  readonly updated_at: number;
  readonly deleted?: boolean;
}

export interface CosRawSnapshot {
  readonly asOfSeq: number | null;
  readonly fetchedAtMs: number;
  readonly inbox: readonly CosRawNode[];
  readonly drafts: readonly CosRawNode[];
  readonly commitments: readonly CosRawNode[];
  readonly loopRuns: readonly CosRawNode[];
  readonly triggerDefs: readonly CosRawNode[];
  readonly loopDefs: readonly CosRawNode[];
  readonly loopBindings: readonly CosRawNode[];
  readonly proposals: readonly CosRawNode[];
  readonly policies: Readonly<Record<string, CosRawNode | null>>;
}

export interface CosUndoHint {
  readonly action: string;
  readonly label: string;
  readonly endpoint: string;
  readonly payload: Readonly<Record<string, unknown>>;
}

export interface CosProofReceipt {
  readonly op_id: string;
  readonly store_seq: number;
  readonly door: CosDoorWire;
  readonly actor: string;
  readonly touched_ids: readonly string[];
  readonly undo?: CosUndoHint;
}

export interface CosControlReq {
  readonly action: CosControlAction;
  readonly caller_principal: string;
  readonly provenance: 'directive';
  readonly run_id?: string;
  readonly draft_id?: string;
  readonly scope_id?: string;
  readonly expected_version?: number;
  readonly expected_payload_sha256?: string;
  readonly assignee_agent?: string;
  readonly reason?: string;
  readonly client_op_id?: string;
}

export interface CosControlResp {
  readonly ok: boolean;
  readonly action: string;
  readonly changed: boolean;
  readonly receipt: CosProofReceipt;
  readonly detail?: unknown;
}

export interface CosOptimisticOverlay {
  readonly runStatus: ReadonlyMap<string, LoopRunStatus>;
  readonly scopePaused: ReadonlyMap<string, boolean>;
  readonly hiddenDrafts: ReadonlySet<string>;
  readonly snoozedIds: ReadonlySet<string>;
}

export interface CosScopeStatus {
  readonly scopeId: string;
  readonly paused: boolean;
  readonly pauseReason: string | null;
  readonly policyVersion: number;
  readonly policyError: string | null;
}

export interface CosAttentionItem {
  readonly id: string;
  readonly version: number;
  readonly scopeId: string;
  readonly reason: AttentionReason;
  readonly title: string;
  readonly subtitle: string;
  readonly draftId: string | null;
  readonly loopRunId: string | null;
  readonly approverPrincipal: string | null;
  readonly forViewer: boolean;
  readonly updatedAt: number;
  readonly decision?: CanonicalDecisionData;
  readonly legacyDecision?: boolean;
  readonly channel?: string;
  readonly requestedBy?: string;
}

export interface CosProposalItem {
  readonly id: string;
  readonly version: number;
  readonly scopeId: string;
  readonly title: string;
  readonly summary: string;
  readonly category: string;
  readonly origin: string;
  readonly evidenceCount: number;
  readonly ownerPrincipal: string;
  readonly proposalSha256: string;
  readonly updatedMs: number;
}

export interface CosDraftItem {
  readonly id: string;
  readonly version: number;
  readonly scopeId: string;
  readonly loopRunId: string;
  readonly targetTool: string;
  readonly stagePolicy: Draft['stage_policy'];
  readonly approverPrincipal: string;
  readonly payloadSha256: string;
  readonly previewSummary: string;
  readonly payloadText: string;
  readonly payload: Readonly<Record<string, JsonValue>>;
  readonly trustClass: CosTrustClass;
  readonly sourceCompartments: readonly string[];
  readonly crossesScope: boolean;
  readonly canEdit: boolean;
  readonly expired: boolean;
  readonly expiresAtMs: number | null;
  readonly createdAtMs: number;
  readonly scopePaused: boolean;
}

export interface CosCommitmentItem {
  readonly id: string;
  readonly version: number;
  readonly scopeId: string;
  readonly title: string;
  readonly summary: string | null;
  readonly ownerPrincipal: string;
  readonly counterparty: string | null;
  readonly direction: 'you_owe' | 'owed_to_you';
  readonly dueAtMs: number | null;
  readonly overdue: boolean;
  readonly loopRunId: string | null;
  readonly sourceRef: string | null;
  readonly trustClass: Commitment['hwm_trust_class'];
}

export interface CosLoopRunItem {
  readonly id: string;
  readonly version: number;
  readonly scopeId: string;
  readonly status: LoopRunStatus;
  readonly loopDefId: string;
  readonly loopTitle: string;
  readonly currentStep: string;
  readonly stepIds: readonly string[];
  readonly iteration: number;
  readonly maxIterations: number | null;
  readonly tokensRemaining: number;
  readonly stepsRemaining: number;
  readonly pauseReason: string | null;
  readonly lastError: string | null;
  readonly subjectKey: string | null;
  readonly summary: string | null;
  readonly quietStreak: number;
  readonly trustClass: LoopRun['hwm_trust_class'];
  readonly scopePaused: boolean;
  readonly updatedAtMs: number;
}

export interface CosTriggerItem {
  readonly id: string;
  readonly version: number;
  readonly scopeId: string;
  readonly status: string;
  readonly triggerId: string;
  readonly title: string;
  readonly providerPkg: string;
  readonly providerRing: TriggerDef['provider_ring'];
  readonly providerSha256: string;
  readonly listenerKind: string;
  readonly cadenceLabel: string;
  readonly listening: boolean;
  readonly scopePaused: boolean;
}

export interface CosLoopDefItem {
  readonly id: string;
  readonly version: number;
  readonly scopeId: string;
  readonly status: string;
  readonly loopId: string;
  readonly title: string;
  readonly providerPkg: string;
  readonly providerRing: LoopDef['provider_ring'];
  readonly providerSha256: string;
  readonly maxIterations: number;
  readonly minCooldownMs: number;
  readonly stepIds: readonly string[];
  readonly enabledInScopes: number;
  readonly pendingUpgradeDiff: CosManifestUpgradeDiff | null;
}

export interface CosRoutineGroup {
  readonly providerPkg: string;
  readonly providerRing: string;
  readonly loops: readonly CosLoopDefItem[];
  readonly triggers: readonly CosTriggerItem[];
  readonly pendingUpgradeDiff: CosManifestUpgradeDiff | null;
}

export interface CosCockpitView {
  readonly asOfSeq: number | null;
  readonly fetchedAtMs: number;
  readonly scopes: readonly CosScopeStatus[];
  readonly activeScope: string | null;
  readonly showScopeBar: boolean;
  readonly waitingOnMe: readonly CosAttentionItem[];
  readonly needsAttention: readonly CosAttentionItem[];
  readonly proposals: readonly CosProposalItem[];
  readonly drafts: readonly CosDraftItem[];
  readonly commitments: readonly CosCommitmentItem[];
  readonly loopRuns: readonly CosLoopRunItem[];
  readonly triggers: readonly CosTriggerItem[];
  readonly routineGroups: readonly CosRoutineGroup[];
  readonly pendingUpgradeDiffs: readonly CosManifestUpgradeDiff[];
  readonly openFlagsCount: number;
  readonly maxOpenFlags: number;
  readonly listeningCount: number;
  readonly pausedTriggerCount: number;
  readonly listeningPill: ListeningPillModel;
  readonly hasAnyContent: boolean;
}

export interface CosProjectOptions {
  readonly nowMs: number;
  readonly scopeFilter?: string | null;
  readonly viewerPrincipal?: string | null;
  readonly offline?: boolean;
  readonly error?: boolean;
  readonly overlay?: CosOptimisticOverlay;
}

export const isRecord = (v: unknown): v is Record<string, unknown> =>
  Boolean(v) && typeof v === 'object' && !Array.isArray(v);

const str = (v: unknown): string => (typeof v === 'string' ? v.trim() : '');
const optStr = (v: unknown): string | null => {
  const s = str(v);
  return s.length > 0 ? s : null;
};
const num = (v: unknown, fallback = 0): number =>
  typeof v === 'number' && Number.isFinite(v) ? v : fallback;
const optNum = (v: unknown): number | null =>
  typeof v === 'number' && Number.isFinite(v) ? v : null;

export function emptySnapshot(fetchedAtMs = 0): CosRawSnapshot {
  return {
    asOfSeq: null,
    fetchedAtMs,
    inbox: [],
    drafts: [],
    commitments: [],
    loopRuns: [],
    triggerDefs: [],
    loopDefs: [],
    loopBindings: [],
    proposals: [],
    policies: {},
  };
}

export function emptyOverlay(): CosOptimisticOverlay {
  return {
    runStatus: new Map(),
    scopePaused: new Map(),
    hiddenDrafts: new Set(),
    snoozedIds: new Set(),
  };
}

export function cosScopePolicyNodeId(scopeId: string): string {
  return `policy:scope:${scopeId.trim()}:cos`;
}

/**
 * Returns `true` when `raw` matches the Store `scope_id:<id>` envelope tag
 * grammar (`1..=112` ASCII bytes, `1..=16` `/`-delimited lowercase `[a-z0-9._-]`
 * segments, no empty/`.`/`..` segments, no leading/trailing `-`).
 */
export function isValidScopeEnvelopeId(raw: string): boolean {
  if (raw.length === 0 || raw.length > MAX_SCOPE_ENVELOPE_LEN || raw !== raw.trim()) {
    return false;
  }
  const segments = raw.split('/');
  if (segments.length > MAX_SCOPE_ENVELOPE_SEGMENTS) return false;
  for (const seg of segments) {
    if (
      seg.length === 0 ||
      seg === '.' ||
      seg === '..' ||
      seg.startsWith('-') ||
      seg.endsWith('-') ||
      !SCOPE_ENVELOPE_SEG_RE.test(seg)
    ) {
      return false;
    }
  }
  return true;
}

function strList(v: unknown): string[] {
  if (!Array.isArray(v)) return [];
  const out: string[] = [];
  for (const item of v) {
    const s = str(item);
    if (s.length > 0) out.push(s);
  }
  return out;
}

/** Parses `body.pending_upgrade_diff` only for unapproved `pending_approval` catalog nodes. */
export function parsePendingUpgradeDiff(
  node: CosRawNode,
  status: string,
): CosManifestUpgradeDiff | null {
  if (status !== 'pending_approval') return null;
  const providerSha = str(node.body['provider_sha256']);
  if (!providerSha || str(node.body['approved_sha256']) === providerSha) return null;
  const raw = node.body['pending_upgrade_diff'];
  if (!isRecord(raw) || raw['requires_approval'] !== true) return null;
  const candidateSha256 = str(raw['candidate_sha256']);
  const providerPkg = str(raw['provider_pkg']);
  const rawReason = str(raw['reason']);
  if (!providerPkg || candidateSha256 !== providerSha || !UPGRADE_BLOCK_REASONS.has(rawReason)) {
    return null;
  }
  return {
    providerPkg,
    providerRing: parseRing(raw['provider_ring']),
    previousSha256: optStr(raw['previous_sha256']),
    approvedSha256: optStr(raw['approved_sha256']),
    candidateSha256,
    addedLoops: strList(raw['added_loops']),
    removedLoops: strList(raw['removed_loops']),
    addedTriggers: strList(raw['added_triggers']),
    removedTriggers: strList(raw['removed_triggers']),
    addedTools: strList(raw['added_tools']),
    removedTools: strList(raw['removed_tools']),
    widenedEventKinds: strList(raw['widened_event_kinds']),
    budgetRaised: raw['budget_raised'] === true,
    toolWidened: raw['tool_widened'] === true,
    requiresApproval: true,
    reason: rawReason as CosUpgradeBlockReason,
  };
}

/** Formats a compact, BiDi-neutralized summary of a blocked manifest upgrade diff. */
export function formatUpgradeDiffSummary(diff: CosManifestUpgradeDiff): string {
  const safeList = (items: readonly string[]): string =>
    items.map((x) => escapeApprovalText(x)).join(', ');
  const parts: string[] = [];
  const prev = diff.previousSha256 ? shortDigest(diff.previousSha256) : 'none';
  parts.push(`sha ${prev} -> ${shortDigest(diff.candidateSha256)}`);
  if (diff.addedTools.length > 0) parts.push(`+tools: ${safeList(diff.addedTools)}`);
  if (diff.removedTools.length > 0) parts.push(`-tools: ${safeList(diff.removedTools)}`);
  if (diff.addedLoops.length > 0) parts.push(`+loops: ${safeList(diff.addedLoops)}`);
  if (diff.removedLoops.length > 0) parts.push(`-loops: ${safeList(diff.removedLoops)}`);
  if (diff.addedTriggers.length > 0) parts.push(`+triggers: ${safeList(diff.addedTriggers)}`);
  if (diff.removedTriggers.length > 0) parts.push(`-triggers: ${safeList(diff.removedTriggers)}`);
  if (diff.widenedEventKinds.length > 0) {
    parts.push(`+events: ${safeList(diff.widenedEventKinds)}`);
  }
  if (diff.budgetRaised) parts.push('budget raised');
  if (parts.length === 1) parts.push(`reason: ${diff.reason}`);
  return parts.join(' · ');
}

/** Resolves a single canonical scope_id across `scope_id:`, `cos:scope:`, and `body.scope_id`. */
export function resolveNodeScope(node: CosRawNode): string | null {
  let found: string | null = null;
  const merge = (raw: string): boolean => {
    const clean = raw.trim();
    if (!clean) return false;
    if (found === null) {
      found = clean;
      return true;
    }
    return found === clean;
  };
  for (const tag of node.tags) {
    if (tag.startsWith('scope_id:')) {
      if (!merge(tag.slice('scope_id:'.length))) return null;
    } else if (tag.startsWith('cos:scope:')) {
      if (!merge(tag.slice('cos:scope:'.length))) return null;
    }
  }
  const bodyScope = node.body['scope_id'];
  if (bodyScope !== undefined && bodyScope !== null) {
    if (typeof bodyScope !== 'string' || !merge(bodyScope)) return null;
  }
  return found ?? COS_DEFAULT_SCOPE_ID;
}

/** Parses `policy:scope:<id>:cos` fail-closed (malformed policy counts as paused). */
export function parseScopePolicy(
  scopeId: string,
  node: CosRawNode | null | undefined,
  overridePaused?: boolean,
): CosScopeStatus {
  if (!node || node.deleted) {
    return {
      scopeId,
      paused: overridePaused ?? false,
      pauseReason: overridePaused ? 'manual_pause' : null,
      policyVersion: 0,
      policyError: null,
    };
  }
  const rawPaused = node.body['paused'];
  const rawScope = node.body['scope_id'];
  if (rawPaused !== undefined && typeof rawPaused !== 'boolean') {
    return {
      scopeId,
      paused: true,
      pauseReason: 'malformed_policy',
      policyVersion: node.version,
      policyError: 'Policy field "paused" must be a boolean.',
    };
  }
  if (rawScope !== undefined && rawScope !== null && rawScope !== scopeId) {
    return {
      scopeId,
      paused: true,
      pauseReason: 'malformed_policy',
      policyVersion: node.version,
      policyError: 'Policy scope_id does not match node scope.',
    };
  }
  const paused = overridePaused ?? Boolean(rawPaused);
  return {
    scopeId,
    paused,
    pauseReason: paused ? (optStr(node.body['pause_reason']) ?? 'scope_paused') : null,
    policyVersion: node.version,
    policyError: null,
  };
}

function statusOf(node: CosRawNode, fallback: string): string {
  for (const tag of node.tags) {
    const clean = tag.trim().toLowerCase();
    if (clean.startsWith('status:') && clean.length > 7) return clean.slice(7);
  }
  return optStr(node.body['status'])?.toLowerCase() ?? fallback;
}

function isSnoozed(node: CosRawNode, nowMs: number, overlay?: CosOptimisticOverlay): boolean {
  if (overlay?.snoozedIds.has(node.id)) return true;
  const until = optNum(node.body['snoozed_until_ms']);
  return until !== null && until > nowMs;
}

function parseReason(raw: string): AttentionReason {
  const low = raw.trim().toLowerCase();
  if (low === 'decision' || low === 'review' || low === 'stalled') return low;
  return 'triage';
}

function parseTrust(raw: unknown): CosTrustClass {
  const s = str(raw);
  if (
    s === 'trusted_system' ||
    s === 'verified_human' ||
    s === 'internal_tool' ||
    s === 'model_generated' ||
    s === 'untrusted_external'
  ) {
    return s;
  }
  return 'untrusted_external';
}

function parseRing(raw: unknown): LoopDef['provider_ring'] {
  const s = str(raw);
  if (s === 'ring1a' || s === 'ring1b' || s === 'ring2' || s === 'ring3a') return s;
  return 'ring3a';
}

export function formatPrincipal(raw: string | null | undefined): string {
  const s = str(raw);
  if (!s) return MISSING_VALUE;
  return s.replace(/^(?:human|agent|role):/i, '') || s;
}

export function shortDigest(sha: string): string {
  const s = str(sha);
  return s.length >= 12 ? s.slice(0, 12) : s || MISSING_VALUE;
}

export function formatDraftPayload(payload: Readonly<Record<string, unknown>>): string {
  try {
    // JSON.stringify already escapes newlines inside string values as `\\n`, so
    // escaping line-by-line preserves structural indentation while neutralizing
    // BiDi overrides and control characters.
    return JSON.stringify(payload, null, 2)
      .split('\n')
      .map((line) => escapeApprovalText(line))
      .join('\n');
  } catch {
    return escapeApprovalText(String(payload));
  }
}

export function formatDueLabel(dueAtMs: number | null, nowMs: number): string {
  if (dueAtMs === null) return 'No due date';
  return formatRelativeTime(dueAtMs, { now: nowMs });
}

export function formatBudgetLabel(tokens: number, steps: number): string {
  return `${formatCount(Math.max(0, Math.trunc(tokens)))} tok · ${formatCount(Math.max(0, Math.trunc(steps)))} steps`;
}

export function trustBadgeMeta(trust: CosTrustClass): { readonly label: string; readonly tone: BadgeTone } {
  switch (trust) {
    case 'untrusted_external':
      return { label: 'UntrustedExternal', tone: 'danger' };
    case 'model_generated':
      return { label: 'ModelGenerated', tone: 'warn' };
    case 'internal_tool':
      return { label: 'InternalTool', tone: 'neutral' };
    case 'verified_human':
      return { label: 'VerifiedHuman', tone: 'ok' };
    case 'trusted_system':
      return { label: 'TrustedSystem', tone: 'info' };
  }
}

export function runStatusMeta(status: LoopRunStatus): { readonly label: string; readonly tone: BadgeTone } {
  switch (status) {
    case 'running':
      return { label: 'Running', tone: 'ok' };
    case 'ready':
      return { label: 'Ready', tone: 'accent' };
    case 'waiting_event':
      return { label: 'Waiting', tone: 'info' };
    case 'sleeping':
      return { label: 'Sleeping', tone: 'neutral' };
    case 'paused_human':
      return { label: 'Needs sign-off', tone: 'warn' };
    case 'paused':
      return { label: 'Paused', tone: 'warn' };
    case 'circuit_open':
      return { label: 'Circuit open', tone: 'danger' };
    case 'done':
      return { label: 'Done', tone: 'neutral' };
  }
}

export function reasonTone(reason: AttentionReason): BadgeTone {
  if (reason === 'decision') return 'warn';
  if (reason === 'stalled') return 'danger';
  if (reason === 'review') return 'accent';
  return 'info';
}

export function catalogStatusTone(status: string): BadgeTone {
  if (status === 'available') return 'ok';
  if (status === 'pending_approval') return 'warn';
  return 'neutral';
}

export function isOneWayAction(action: CosControlAction): boolean {
  return action === 'approve_draft' || action === 'cancel_run';
}

export function isCosControlAction(v: unknown): v is CosControlAction {
  return typeof v === 'string' && CONTROL_ACTIONS.has(v);
}

/** Collects all distinct valid scopes visible across a raw snapshot's node lists. */
export function collectObservedScopes(snap: Omit<CosRawSnapshot, 'policies'>): readonly string[] {
  const scopes = new Set<string>();
  const groups = [
    snap.inbox,
    snap.drafts,
    snap.commitments,
    snap.loopRuns,
    snap.triggerDefs,
    snap.loopDefs,
    snap.loopBindings,
    snap.proposals,
  ];
  for (const list of groups) {
    for (const node of list) {
      if (node.deleted) continue;
      const sid = resolveNodeScope(node);
      if (sid) scopes.add(sid);
    }
  }
  return Array.from(scopes).sort();
}

function projectCosDecision(
  node: CosRawNode,
): { readonly decision: CanonicalDecisionData; readonly legacy: boolean } | null {
  if (isCosDraftLinkedDecision(node)) return null;
  if (isCanonicalDecisionStoreNode(node)) {
    const decision = projectCanonicalDecisionNode(node);
    return decision ? { decision, legacy: false } : null;
  }
  const legacy = projectLegacyDecisionNode(node);
  return legacy ? { decision: legacy, legacy: true } : null;
}

/** Projects a raw direct-Store snapshot into the 5 executive CoS Cockpit bands. */
export function projectCockpit(snap: CosRawSnapshot, opts: CosProjectOptions): CosCockpitView {
  const nowMs = opts.nowMs;
  const overlay = opts.overlay;
  const viewer = str(opts.viewerPrincipal).toLowerCase();
  const observed = collectObservedScopes(snap);
  const scopeSet = new Set(observed);
  for (const k of Object.keys(snap.policies)) {
    if (snap.policies[k] && !snap.policies[k]!.deleted) scopeSet.add(k);
  }
  const sortedScopes = Array.from(scopeSet).sort();
  const scopes: CosScopeStatus[] = sortedScopes.map((sid) =>
    parseScopePolicy(sid, snap.policies[sid], overlay?.scopePaused.get(sid)),
  );
  const pausedScopes = new Set(scopes.filter((s) => s.paused).map((s) => s.scopeId));
  const activeScope = optStr(opts.scopeFilter);
  const matches = (sid: string): boolean => activeScope === null || sid === activeScope;

  // Index linked inbox on_edit hints and build Band 1 (Attention & Brief).
  const draftCanEdit = new Map<string, boolean>();
  const seenAttention = new Set<string>();
  const waitingOnMe: CosAttentionItem[] = [];
  const needsAttention: CosAttentionItem[] = [];
  for (const node of snap.inbox) {
    if (node.deleted || seenAttention.has(node.id)) continue;
    const scopeId = resolveNodeScope(node);
    if (!scopeId) continue;
    const draftId = optStr(node.body['draft_id']);
    if (draftId) draftCanEdit.set(draftId, optStr(node.body['on_edit']) !== null);
    if (!matches(scopeId) || isSnoozed(node, nowMs, overlay)) continue;
    if (optNum(node.body['resolved_at_ms']) !== null) continue;
    if (draftId && overlay?.hiddenDrafts.has(draftId)) continue;
    const st = statusOf(node, 'pending');
    if (CLOSED_INBOX.has(st)) continue;
    seenAttention.add(node.id);
    const reason = parseReason(str(node.body['attention_reason']) || (draftId ? 'decision' : 'triage'));
    const title =
      optStr(node.body['title']) ??
      optStr(node.body['preview_summary']) ??
      optStr(node.body['summary']) ??
      node.id;
    const loopRunId = optStr(node.body['loop_run_id']);
    const targetTool = optStr(node.body['target_tool']);
    const subtitle = targetTool ?? loopRunId ?? scopeId;
    const approverPrincipal =
      optStr(node.body['approver_principal']) ?? optStr(node.body['assignee']);
    const forViewer =
      viewer && approverPrincipal
        ? approverPrincipal.toLowerCase() === viewer
        : reason === 'decision' || reason === 'review';
    const projDec = draftId ? null : projectCosDecision(node);
    const chTag = node.tags.find((t) => t.startsWith('channel:') && t.length > 8)?.slice(8);
    const channel = optStr(node.body['channel']) ?? chTag ?? undefined;
    const requestedBy = optStr(node.body['requested_by']) ?? optStr(node.body['principal']) ?? undefined;
    const item: CosAttentionItem = {
      id: node.id,
      version: node.version,
      scopeId,
      reason,
      title: projDec?.decision.headline ?? title,
      subtitle,
      draftId,
      loopRunId,
      approverPrincipal,
      forViewer,
      updatedAt: node.updated_at,
      ...(projDec ? { decision: projDec.decision, legacyDecision: projDec.legacy } : {}),
      ...(channel ? { channel } : {}),
      ...(requestedBy ? { requestedBy } : {}),
    };
    if (forViewer) waitingOnMe.push(item);
    else needsAttention.push(item);
  }
  const byNewest = (a: CosAttentionItem, b: CosAttentionItem) =>
    b.updatedAt - a.updatedAt || a.id.localeCompare(b.id);
  waitingOnMe.sort(byNewest);
  needsAttention.sort(byNewest);

  // Staged kb:proposed preference proposals (OD-4, read-only until owner endorses).
  const proposals: CosProposalItem[] = [];
  for (const node of snap.proposals) {
    if (node.deleted) continue;
    if (!node.tags.includes(COS_TAG_KB_PROPOSED)) continue;
    const scopeId = resolveNodeScope(node);
    if (!scopeId || !matches(scopeId)) continue;
    if (statusOf(node, 'proposed') !== 'proposed') continue;
    proposals.push({
      id: node.id,
      version: node.version,
      scopeId,
      title: optStr(node.body['title']) ?? node.id,
      summary: optStr(node.body['summary']) ?? 'Awaits explicit owner endorsement.',
      category: optStr(node.body['category']) ?? 'general',
      origin: optStr(node.body['origin']) ?? 'open_channel',
      evidenceCount: Math.max(1, Math.trunc(num(node.body['evidence_count'], 1))),
      ownerPrincipal: optStr(node.body['owner_principal']) ?? '',
      proposalSha256: str(node.body['proposal_sha256']),
      updatedMs: num(node.body['updated_ms'], node.updated_at),
    });
  }
  proposals.sort((a, b) => b.updatedMs - a.updatedMs || a.id.localeCompare(b.id));

  // Band 2: Staged Drafts & Approvals.
  const drafts: CosDraftItem[] = [];
  for (const node of snap.drafts) {
    if (node.deleted || overlay?.hiddenDrafts.has(node.id)) continue;
    const scopeId = resolveNodeScope(node);
    if (!scopeId || !matches(scopeId) || isSnoozed(node, nowMs, overlay)) continue;
    if (optStr(node.body['approval_decision']) !== null) continue;
    const payload = isRecord(node.body['payload'])
      ? (node.body['payload'] as Readonly<Record<string, JsonValue>>)
      : {};
    const expiresAtMs = optNum(node.body['expires_at_ms']);
    const ifc = isRecord(node.body['ifc_label']) ? node.body['ifc_label'] : null;
    const rawComps = ifc && Array.isArray(ifc['compartments']) ? ifc['compartments'] : [];
    const sourceCompartments = rawComps.map(str).filter(Boolean);
    const ownComp = `scope:${scopeId}`;
    const crossesScope = sourceCompartments.some((c) => c !== ownComp && c !== scopeId);
    const stagePolicy =
      str(node.body['stage_policy']) === 'auto_schema_bounded'
        ? 'auto_schema_bounded'
        : 'always_review';
    drafts.push({
      id: node.id,
      version: node.version,
      scopeId,
      loopRunId: str(node.body['loop_run_id']),
      targetTool: optStr(node.body['target_tool']) ?? 'unknown_tool',
      stagePolicy,
      approverPrincipal: str(node.body['approver_principal']),
      payloadSha256: str(node.body['payload_sha256']),
      previewSummary: optStr(node.body['preview_summary']) ?? node.id,
      payloadText: formatDraftPayload(payload),
      payload,
      trustClass: parseTrust(node.body['hwm_trust_class']),
      sourceCompartments,
      crossesScope,
      canEdit: draftCanEdit.get(node.id) ?? true,
      expired: expiresAtMs !== null && expiresAtMs <= nowMs,
      expiresAtMs,
      createdAtMs: num(node.body['created_at_ms'], node.updated_at),
      scopePaused: pausedScopes.has(scopeId),
    });
  }
  drafts.sort((a, b) => b.createdAtMs - a.createdAtMs || a.id.localeCompare(b.id));

  // Band 3: Commitments & Follow-ups.
  const commitments: CosCommitmentItem[] = [];
  for (const node of snap.commitments) {
    if (node.deleted) continue;
    const scopeId = resolveNodeScope(node);
    if (!scopeId || !matches(scopeId) || isSnoozed(node, nowMs, overlay)) continue;
    if (optNum(node.body['resolved_at_ms']) !== null) continue;
    const ownerPrincipal = str(node.body['owner_principal']);
    const dueAtMs = optNum(node.body['due_at_ms']);
    const direction =
      !viewer || ownerPrincipal.toLowerCase() === viewer ? 'you_owe' : 'owed_to_you';
    commitments.push({
      id: node.id,
      version: node.version,
      scopeId,
      title: optStr(node.body['title']) ?? node.id,
      summary: optStr(node.body['summary']),
      ownerPrincipal,
      counterparty: optStr(node.body['counterparty']),
      direction,
      dueAtMs,
      overdue: dueAtMs !== null && dueAtMs < nowMs,
      loopRunId: optStr(node.body['loop_run_id']),
      sourceRef: optStr(node.body['source_ref']),
      trustClass: parseTrust(node.body['hwm_trust_class']),
    });
  }
  commitments.sort(
    (a, b) =>
      (a.dueAtMs ?? Number.MAX_SAFE_INTEGER) - (b.dueAtMs ?? Number.MAX_SAFE_INTEGER) ||
      a.id.localeCompare(b.id),
  );

  // Index bindings and loop definitions for breadcrumbs + Band 5.
  const enabledCounts = new Map<string, number>();
  for (const node of snap.loopBindings) {
    if (node.deleted) continue;
    const scopeId = resolveNodeScope(node);
    if (!scopeId || !matches(scopeId)) continue;
    if (node.body['enabled'] !== true) continue;
    const defId = optStr(node.body['loop_def_id']);
    if (defId) enabledCounts.set(defId, (enabledCounts.get(defId) ?? 0) + 1);
  }

  const pendingDiffsByPkg = new Map<string, CosManifestUpgradeDiff>();
  const defById = new Map<string, CosLoopDefItem>();
  const loopDefs: CosLoopDefItem[] = [];
  for (const node of snap.loopDefs) {
    if (node.deleted) continue;
    const scopeId = resolveNodeScope(node);
    if (!scopeId) continue;
    const loopId = optStr(node.body['id']) ?? node.id;
    const status = statusOf(node, 'available');
    const pendingUpgradeDiff = parsePendingUpgradeDiff(node, status);
    const rawSteps = Array.isArray(node.body['steps']) ? node.body['steps'] : [];
    const stepIds = rawSteps
      .map((s) => (isRecord(s) ? str(s['id']) : ''))
      .filter(Boolean);
    const item: CosLoopDefItem = {
      id: node.id,
      version: node.version,
      scopeId,
      status,
      loopId,
      title: optStr(node.body['title']) ?? loopId,
      providerPkg: optStr(node.body['provider_pkg']) ?? 'unknown',
      providerRing: parseRing(node.body['provider_ring']),
      providerSha256: str(node.body['provider_sha256']),
      maxIterations: Math.max(0, Math.trunc(num(node.body['max_iterations'], 0))),
      minCooldownMs: Math.max(0, Math.trunc(num(node.body['min_cooldown_ms'], 0))),
      stepIds,
      enabledInScopes: enabledCounts.get(node.id) ?? 0,
      pendingUpgradeDiff,
    };
    defById.set(node.id, item);
    if (matches(scopeId)) {
      loopDefs.push(item);
      if (pendingUpgradeDiff && !pendingDiffsByPkg.has(pendingUpgradeDiff.providerPkg)) {
        pendingDiffsByPkg.set(pendingUpgradeDiff.providerPkg, pendingUpgradeDiff);
      }
    }
  }

  // Band 4: Active Loops & Listening Triggers.
  const loopRuns: CosLoopRunItem[] = [];
  for (const node of snap.loopRuns) {
    if (node.deleted) continue;
    const scopeId = resolveNodeScope(node);
    if (!scopeId || !matches(scopeId)) continue;
    const rawStatus = overlay?.runStatus.get(node.id) ?? statusOf(node, 'ready');
    if (!RUN_STATUSES.has(rawStatus) || rawStatus === 'done') continue;
    const status = rawStatus as LoopRunStatus;
    const loopDefId = str(node.body['loop_def_id']);
    const def = defById.get(loopDefId);
    const currentStep = optStr(node.body['current_step']) ?? MISSING_VALUE;
    const budget = isRecord(node.body['budget']) ? node.body['budget'] : {};
    const stepIds =
      def && def.stepIds.length > 0 ? def.stepIds : currentStep ? [currentStep] : [];
    loopRuns.push({
      id: node.id,
      version: node.version,
      scopeId,
      status,
      loopDefId,
      loopTitle: def?.title ?? (loopDefId.replace(/^cos:loop_def:/, '') || node.id),
      currentStep,
      stepIds,
      iteration: Math.max(1, Math.trunc(num(node.body['iteration'], 1))),
      maxIterations: def && def.maxIterations > 0 ? def.maxIterations : null,
      tokensRemaining: num(budget['tokens'], 0),
      stepsRemaining: num(budget['steps'], 0),
      pauseReason: optStr(node.body['pause_reason']),
      lastError: optStr(node.body['last_error']),
      subjectKey: optStr(node.body['subject_key']),
      summary: optStr(node.body['summary']),
      quietStreak: Math.max(0, Math.trunc(num(node.body['quiet_streak'], 0))),
      trustClass: parseTrust(node.body['hwm_trust_class']),
      scopePaused: pausedScopes.has(scopeId),
      updatedAtMs: num(node.body['updated_at_ms'], node.updated_at),
    });
  }
  loopRuns.sort((a, b) => b.updatedAtMs - a.updatedAtMs || a.id.localeCompare(b.id));

  const triggers: CosTriggerItem[] = [];
  let listeningCount = 0;
  let pausedTriggerCount = 0;
  for (const node of snap.triggerDefs) {
    if (node.deleted) continue;
    const scopeId = resolveNodeScope(node);
    if (!scopeId || !matches(scopeId)) continue;
    const status = statusOf(node, 'available');
    const trigDiff = parsePendingUpgradeDiff(node, status);
    if (trigDiff && !pendingDiffsByPkg.has(trigDiff.providerPkg)) {
      pendingDiffsByPkg.set(trigDiff.providerPkg, trigDiff);
    }
    const triggerId = optStr(node.body['id']) ?? node.id;
    const scopePaused = pausedScopes.has(scopeId);
    const available = status === 'available';
    const listening = available && !scopePaused;
    if (listening) listeningCount += 1;
    else if (available && scopePaused) pausedTriggerCount += 1;
    const schedule = optStr(node.body['schedule']);
    const everySecs = optNum(node.body['every_secs']);
    const coalesceMs = num(node.body['coalesce_window_ms'], 0);
    const cadenceLabel = schedule
      ? `cron ${schedule}`
      : everySecs !== null && everySecs > 0
        ? `every ${formatDuration(everySecs * 1000)}`
        : coalesceMs > 0
          ? `coalesce ${formatDuration(coalesceMs)}`
          : 'immediate';
    triggers.push({
      id: node.id,
      version: node.version,
      scopeId,
      status,
      triggerId,
      title: optStr(node.body['title']) ?? triggerId,
      providerPkg: optStr(node.body['provider_pkg']) ?? 'unknown',
      providerRing: parseRing(node.body['provider_ring']),
      providerSha256: str(node.body['provider_sha256']),
      listenerKind: optStr(node.body['listener_kind']) ?? 'signal',
      cadenceLabel,
      listening,
      scopePaused,
    });
  }
  triggers.sort((a, b) => a.providerPkg.localeCompare(b.providerPkg) || a.title.localeCompare(b.title));

  // Band 5: Routines & Cadence grouped by (provider_pkg, provider_ring).
  const groupMap = new Map<
    string,
    { providerPkg: string; providerRing: string; loops: CosLoopDefItem[]; triggers: CosTriggerItem[] }
  >();
  const ensureGroup = (providerPkg: string, providerRing: string) => {
    const key = `${providerPkg}\0${providerRing}`;
    let g = groupMap.get(key);
    if (!g) {
      g = { providerPkg, providerRing, loops: [], triggers: [] };
      groupMap.set(key, g);
    }
    return g;
  };
  for (const l of loopDefs) ensureGroup(l.providerPkg, l.providerRing).loops.push(l);
  for (const t of triggers) ensureGroup(t.providerPkg, t.providerRing).triggers.push(t);
  const routineGroups: CosRoutineGroup[] = Array.from(groupMap.values())
    .sort((a, b) => a.providerPkg.localeCompare(b.providerPkg) || a.providerRing.localeCompare(b.providerRing))
    .map((g) => ({
      providerPkg: g.providerPkg,
      providerRing: g.providerRing,
      loops: g.loops.sort((a, b) => a.title.localeCompare(b.title)),
      triggers: g.triggers.sort((a, b) => a.title.localeCompare(b.title)),
      pendingUpgradeDiff: pendingDiffsByPkg.get(g.providerPkg) ?? null,
    }));
  const pendingUpgradeDiffs = Array.from(pendingDiffsByPkg.values()).sort((a, b) =>
    a.providerPkg.localeCompare(b.providerPkg),
  );

  const relevantScopes = activeScope ? scopes.filter((s) => s.scopeId === activeScope) : scopes;
  const allRelevantPaused = relevantScopes.length > 0 && relevantScopes.every((s) => s.paused);
  const hasPolicyError = relevantScopes.some((s) => s.policyError !== null);
  const listeningPill = resolveListeningPill({
    count: listeningCount,
    pausedCount: pausedTriggerCount,
    paused: allRelevantPaused,
    offline: Boolean(opts.offline),
    error: Boolean(opts.error) || hasPolicyError,
    noun: 'trigger',
  });

  const openFlagsCount = waitingOnMe.length + needsAttention.length;
  const maxOpenFlags =
    COS_MAX_OPEN_FLAGS_PER_SCOPE * Math.max(1, activeScope ? 1 : relevantScopes.length);
  const hasAnyContent =
    openFlagsCount > 0 ||
    proposals.length > 0 ||
    drafts.length > 0 ||
    commitments.length > 0 ||
    loopRuns.length > 0 ||
    triggers.length > 0 ||
    loopDefs.length > 0;

  return {
    asOfSeq: snap.asOfSeq,
    fetchedAtMs: snap.fetchedAtMs,
    scopes,
    activeScope,
    showScopeBar: scopes.length > 1,
    waitingOnMe,
    needsAttention,
    proposals,
    drafts,
    commitments,
    loopRuns,
    triggers,
    routineGroups,
    pendingUpgradeDiffs,
    openFlagsCount,
    maxOpenFlags,
    listeningCount,
    pausedTriggerCount,
    listeningPill,
    hasAnyContent,
  };
}

/** Builds a validated `cos/control` request (enforcing `expected_payload_sha256` on `approve_draft`). */
export function buildCosControlReq(
  input: Omit<CosControlReq, 'provenance'>,
): CosControlReq {
  const caller = str(input.caller_principal);
  if (!caller.startsWith('human:') || caller.length <= 6) {
    throw new Error('cos/control requires a signed-in human:* principal.');
  }
  if (input.action === 'approve_draft') {
    const sha = str(input.expected_payload_sha256);
    if (!SHA256_RE.test(sha)) {
      throw new Error('approve_draft requires a 64-hex expected_payload_sha256.');
    }
    if (!str(input.draft_id)) {
      throw new Error('approve_draft requires draft_id.');
    }
  }
  const reason = optStr(input.reason);
  const runId = optStr(input.run_id);
  const draftId = optStr(input.draft_id);
  const scopeId = optStr(input.scope_id);
  const sha = optStr(input.expected_payload_sha256);
  const assignee = optStr(input.assignee_agent);
  const opId = optStr(input.client_op_id);
  return {
    action: input.action,
    caller_principal: caller,
    provenance: 'directive',
    ...(runId ? { run_id: runId } : {}),
    ...(draftId ? { draft_id: draftId } : {}),
    ...(scopeId ? { scope_id: scopeId } : {}),
    ...(typeof input.expected_version === 'number' && Number.isSafeInteger(input.expected_version)
      ? { expected_version: input.expected_version }
      : {}),
    ...(sha ? { expected_payload_sha256: sha } : {}),
    ...(assignee ? { assignee_agent: assignee } : {}),
    ...(reason ? { reason } : {}),
    ...(opId ? { client_op_id: opId } : {}),
  };
}

/** Strictly parses a `CosControlResp` with its `ProofReceipt` and optional `UndoHint`. */
export function parseCosControlResp(raw: unknown): CosControlResp {
  if (!isRecord(raw) || raw['ok'] !== true || !isRecord(raw['receipt'])) {
    throw new Error('Invalid cos/control response: missing ok or receipt.');
  }
  const r = raw['receipt'];
  const opId = str(r['op_id']);
  const storeSeq = r['store_seq'];
  const doorRaw = str(r['door']);
  const actor = str(r['actor']);
  if (!opId || typeof storeSeq !== 'number' || !Number.isFinite(storeSeq) || !actor) {
    throw new Error('Invalid cos/control ProofReceipt fields.');
  }
  const door: CosDoorWire =
    doorRaw === 'one_way' || doorRaw === 'read' ? doorRaw : 'two_way';
  const touched = Array.isArray(r['touched_ids']) ? r['touched_ids'].map(str).filter(Boolean) : [];
  let undo: CosUndoHint | undefined;
  if (isRecord(r['undo'])) {
    const u = r['undo'];
    const uAction = str(u['action']);
    const uLabel = str(u['label']);
    const uEndpoint = str(u['endpoint']);
    if (uAction && uLabel && uEndpoint === COS_CONTROL_ENDPOINT && isRecord(u['payload'])) {
      undo = { action: uAction, label: uLabel, endpoint: uEndpoint, payload: u['payload'] };
    }
  }
  return {
    ok: true,
    action: str(raw['action']),
    changed: Boolean(raw['changed']),
    receipt: {
      op_id: opId,
      store_seq: Math.trunc(storeSeq),
      door,
      actor,
      touched_ids: touched,
      ...(undo ? { undo } : {}),
    },
    ...(raw['detail'] !== undefined ? { detail: raw['detail'] } : {}),
  };
}

/** Converts a server-returned `UndoHint` into a validated two-way `CosControlReq` (never one-way). */
export function buildUndoControlReq(
  undo: CosUndoHint,
  callerPrincipal: string,
  clientOpId?: string,
): CosControlReq | null {
  if (undo.endpoint !== COS_CONTROL_ENDPOINT) return null;
  const action = undo.payload['action'] ?? undo.action;
  if (!isCosControlAction(action) || isOneWayAction(action)) return null;
  return buildCosControlReq({
    action,
    caller_principal: callerPrincipal,
    ...(optStr(undo.payload['run_id']) ? { run_id: str(undo.payload['run_id']) } : {}),
    ...(optStr(undo.payload['scope_id']) ? { scope_id: str(undo.payload['scope_id']) } : {}),
    ...(optStr(undo.payload['draft_id']) ? { draft_id: str(undo.payload['draft_id']) } : {}),
    ...(optStr(undo.payload['reason']) ? { reason: str(undo.payload['reason']) } : {}),
    ...(clientOpId ? { client_op_id: clientOpId } : {}),
  });
}
