// Pure domain types, strict boundary parsers, validation, and classifiers for
// Store-backed Automations (specs/automations.md §§2–3, 5). Zero DOM imports.

import type { BadgeTone } from '@imp/components/badge';
import type { JsonObject, JsonValue } from '@imp/core/idb';
import type { AutomationsStoreDeltaEvent } from './index.js';

export const AUTOMATION_NODE_KIND = 'automation' as const;
export const AUTOMATION_RUN_NODE_KIND = 'automation_run' as const;
export const AUTOMATION_RUN_EDGE_KIND = 'automation.run' as const;
export const AUTOMATION_RUN_NOW_OP = 'automation.run_now' as const;
export const DEFAULT_TENANT_ID = 'default' as const;
export const DEFAULT_STORE_ID = 'default' as const;

export const DEFAULT_QUERY_LIMIT = 100;
export const MAX_QUERY_LIMIT = 200;
export const DEFAULT_RUNS_LIMIT = 50;
export const MAX_SNAPSHOT_BATCH = 64;

export const MAX_ID_BYTES = 128;
export const MAX_TITLE_CHARS = 160;
/** Maximum Unicode scalar length for `conversation` trigger hints (specs/automations.md §3.2). */
export const MAX_CONVERSATION_HINT_CHARS = 240;
export const MAX_DEPTH = 16;
export const DEFAULT_MAX_DEPTH = 2;
export const MIN_TIMEOUT_S = 1;
export const MAX_TIMEOUT_S = 3600;
export const DEFAULT_TIMEOUT_S = 60;
export const DEFAULT_COOLDOWN_S = 0;
export const DEFAULT_MAX_FIRES_PER_HOUR = 60;
export const DEFAULT_MAX_CONSECUTIVE_FAILURES = 3;
export const MAX_NEXT_CHECK_AFTER_S = 2_592_000;
export const MAX_TRACE_DEPTH = 16;
export const MAX_U32 = 0xffff_ffff;

export type CallableKind = 'program' | 'agent';
export type DoMode = 'program' | 'agent' | 'nested';
export type CallStatus = 'succeeded' | 'failed' | 'timed_out' | 'cancelled' | 'skipped';
export type WhenDecision = 'fired' | 'skipped' | 'skipped_self_run';
/** Closed discriminator of supported `AutomationSource` variants (specs/automations.md §3.2). */
export type SourceKind =
  | 'cron'
  | 'store_event'
  | 'git_commit'
  | 'webhook'
  | 'conversation'
  | 'manual';
export type AutomationNodeStatus = 'enabled' | 'paused' | 'deleted';
export type AutomationStatusFilter = 'all' | 'enabled' | 'paused';

export type CallErrorCode =
  | 'invalid_arguments'
  | 'depth_limit_exceeded'
  | 'capability_escalation'
  | 'budget_exceeded'
  | 'invalid_schema'
  | 'schema_validation_failed'
  | 'forbidden'
  | 'timeout'
  | 'cancelled'
  | 'invoker_unavailable'
  | 'execution_failed';

export const SOURCE_KINDS: readonly SourceKind[] = [
  'cron',
  'store_event',
  'git_commit',
  'webhook',
  'conversation',
  'manual',
];

const CALL_STATUS_SET = new Set<string>([
  'succeeded',
  'failed',
  'timed_out',
  'cancelled',
  'skipped',
]);

const WHEN_DECISION_SET = new Set<string>(['fired', 'skipped', 'skipped_self_run']);

const CALL_ERROR_CODE_SET = new Set<string>([
  'invalid_arguments',
  'depth_limit_exceeded',
  'capability_escalation',
  'budget_exceeded',
  'invalid_schema',
  'schema_validation_failed',
  'forbidden',
  'timeout',
  'cancelled',
  'invoker_unavailable',
  'execution_failed',
]);

const ID_RE = /^[A-Za-z0-9_.:-]{1,128}$/;
const TOOL_BAD_RE = /[\s\x00-\x1f\x7f]/;
const AGENT_INVOKE_RE = /\bagent\s*\.\s*invoke\s*\(/;
const NESTED_AGENT_TOOLS = new Set<string>(['callable.run_program', 'agent.invoke']);

const MONTH_NAMES: Readonly<Record<string, number>> = {
  jan: 1, feb: 2, mar: 3, apr: 4, may: 5, jun: 6,
  jul: 7, aug: 8, sep: 9, oct: 10, nov: 11, dec: 12,
};
const DOW_NAMES: Readonly<Record<string, number>> = {
  sun: 0, mon: 1, tue: 2, wed: 3, thu: 4, fri: 5, sat: 6,
};

export interface RawStoreNode {
  readonly id: string;
  readonly tags: readonly string[];
  readonly owner: string;
  readonly body: Readonly<Record<string, unknown>>;
  readonly version: number;
  readonly updated_at: number;
}

export interface RawStoreEdge {
  readonly src: string;
  readonly dst: string;
  readonly kind: string;
  readonly created_at: number;
}

export type AutomationSource =
  | { readonly kind: 'cron'; readonly expr: string; readonly tz?: string }
  | {
      readonly kind: 'store_event';
      readonly event_kind: string;
      readonly channel?: string;
      readonly topic?: string;
    }
  | {
      readonly kind: 'git_commit';
      readonly repo: string;
      readonly branch?: string;
      readonly path_glob?: string;
    }
  | { readonly kind: 'webhook'; readonly provider: string; readonly event?: string }
  | { readonly kind: 'conversation'; readonly hint?: string; readonly channel?: string }
  | { readonly kind: 'manual' };

interface CallableShared {
  readonly input?: JsonValue;
  readonly output_schema?: JsonValue;
  readonly allowed_tools: readonly string[];
  readonly timeout_s?: number;
  readonly budget?: JsonObject;
}

export interface ProgramSpec extends CallableShared {
  readonly kind: 'program';
  readonly code: string;
  readonly max_calls?: number;
}

export interface AgentSpec extends CallableShared {
  readonly kind: 'agent';
  readonly prompt: string;
  readonly model?: string;
  readonly effort?: string;
}

export type CallableSpec = ProgramSpec | AgentSpec;

export interface Guardrails {
  readonly ignore_self_runs: boolean;
  readonly one_shot: boolean;
  readonly cooldown_s: number;
  readonly max_fires_per_hour: number;
  readonly max_depth: number;
  readonly dedup_key?: string;
  readonly max_consecutive_failures: number;
}

export interface AutomationBody {
  readonly id: string;
  readonly title: string;
  readonly enabled: boolean;
  readonly source: AutomationSource;
  readonly when: CallableSpec;
  readonly do: CallableSpec;
  readonly guardrails: Guardrails;
  readonly allowed_tools: readonly string[];
  readonly timeout_s: number;
  readonly budget?: JsonObject;
  readonly next_check_at_ms?: number;
  readonly consecutive_failures: number;
  readonly created_at_ms: number;
  readonly updated_at_ms: number;
}

export interface AutomationRecord {
  readonly nodeId: string;
  readonly tenantId: string;
  readonly owner: string;
  readonly version: number;
  readonly tags: readonly string[];
  readonly updatedAt: number;
  readonly body: AutomationBody;
}

export interface WhenVerdict {
  readonly fire: boolean;
  readonly reason: string;
  readonly args?: JsonObject;
  readonly next_check_after_s?: number;
}

export interface CallError {
  readonly code: CallErrorCode | string;
  readonly message: string;
  readonly denied_tools: readonly string[];
}

export interface BudgetUsage {
  readonly tokens: number;
  readonly cost_micros: number;
  readonly steps: number;
  readonly agents: number;
  readonly repairs: number;
}

export interface CallTraceEntry {
  readonly run_id: string;
  readonly parent_run_id?: string;
  readonly trace_id: string;
  readonly origin_automation_id?: string;
  readonly kind: CallableKind;
  readonly remaining_depth: number;
  readonly status: CallStatus;
  readonly duration_ms: number;
  readonly error_code?: CallErrorCode | string;
  readonly children: readonly CallTraceEntry[];
  readonly truncated?: boolean;
}

export interface AutomationRunBody {
  readonly run_id: string;
  readonly automation_id: string;
  readonly trace_id: string;
  readonly source_kind: SourceKind | string;
  readonly trigger_payload?: JsonValue;
  readonly dedup_key?: string;
  readonly started_at_ms: number;
  readonly finished_at_ms: number;
  readonly duration_ms: number;
  readonly when_decision: WhenDecision;
  readonly when_verdict?: WhenVerdict;
  readonly when_error?: CallError;
  readonly do_status: CallStatus;
  readonly do_output?: JsonValue;
  readonly do_error?: CallError;
  readonly evidence_blobs: readonly string[];
  readonly usage: BudgetUsage;
  readonly children: readonly CallTraceEntry[];
  readonly disabled_after_run: boolean;
}

export interface AutomationRunRecord {
  readonly nodeId: string;
  readonly version: number;
  readonly tags: readonly string[];
  readonly updatedAt: number;
  readonly body: AutomationRunBody;
}

export interface AutomationDraft {
  id: string;
  title: string;
  enabled: boolean;
  sourceKind: SourceKind;
  cronExpr: string;
  cronTz: string;
  eventKind: string;
  eventChannel: string;
  eventTopic: string;
  gitRepo: string;
  gitBranch: string;
  gitPathGlob: string;
  webhookProvider: string;
  webhookEvent: string;
  conversationHint: string;
  conversationChannel: string;
  whenKind: CallableKind;
  whenCode: string;
  whenPrompt: string;
  whenModel: string;
  whenAllowedTools: string;
  doKind: CallableKind;
  doCode: string;
  doPrompt: string;
  doModel: string;
  doAllowedTools: string;
  allowedTools: string;
  timeoutS: string;
  ignoreSelfRuns: boolean;
  oneShot: boolean;
  cooldownS: string;
  maxFiresPerHour: string;
  maxDepth: string;
  maxConsecutiveFailures: string;
  dedupKey: string;
}

export interface AutomationValidationError {
  readonly field: string;
  readonly message: string;
}

export type AutomationBuildResult =
  | { readonly ok: true; readonly body: AutomationBody }
  | { readonly ok: false; readonly errors: readonly AutomationValidationError[] };

export interface AutomationCounts {
  readonly total: number;
  readonly enabled: number;
  readonly paused: number;
}

export function isRecord(v: unknown): v is Record<string, unknown> {
  return v !== null && typeof v === 'object' && !Array.isArray(v);
}

function asTrimmed(v: unknown): string {
  return typeof v === 'string' ? v.trim() : '';
}

function asNonNegInt(v: unknown): number | undefined {
  return typeof v === 'number' && Number.isSafeInteger(v) && v >= 0 ? v : undefined;
}

function asSafeInt(v: unknown): number | undefined {
  return typeof v === 'number' && Number.isSafeInteger(v) ? v : undefined;
}

function asSortedStringSet(v: unknown): string[] {
  if (!Array.isArray(v)) return [];
  const out = new Set<string>();
  for (const item of v) {
    if (typeof item === 'string') {
      const s = item.trim();
      if (s) out.add(s);
    }
  }
  return [...out].sort();
}

function utf8ByteLen(s: string): number {
  return new TextEncoder().encode(s).length;
}

export function isValidAutomationId(id: string): boolean {
  return ID_RE.test(id) && id !== '.' && id !== '..';
}

export function automationNodeId(id: string, tenantId: string = DEFAULT_TENANT_ID): string {
  return `${AUTOMATION_NODE_KIND}:${tenantId}:${id}`;
}

export function stripNodePrefix(handle: string): string {
  return handle.startsWith('node:') ? handle.slice(5) : handle;
}

export function projectAutomationTags(
  body: Pick<AutomationBody, 'source' | 'guardrails'>,
  tenantId: string,
  status: AutomationNodeStatus,
): string[] {
  const tags = [
    AUTOMATION_NODE_KIND,
    `tenant:${tenantId || DEFAULT_TENANT_ID}`,
    `source:${body.source.kind}`,
    `status:${status}`,
  ];
  if (body.guardrails.one_shot) tags.push('one_shot');
  return tags;
}

function parseSource(raw: unknown): AutomationSource | null {
  if (!isRecord(raw)) return null;
  const kind = raw['kind'];
  if (kind === 'cron') {
    const expr = asTrimmed(raw['expr']);
    if (!expr) return null;
    const tz = asTrimmed(raw['tz']);
    return tz ? { kind: 'cron', expr, tz } : { kind: 'cron', expr };
  }
  if (kind === 'store_event') {
    const eventKind = asTrimmed(raw['event_kind']);
    if (!eventKind) return null;
    const channel = asTrimmed(raw['channel']);
    const topic = asTrimmed(raw['topic']);
    return {
      kind: 'store_event',
      event_kind: eventKind,
      ...(channel ? { channel } : {}),
      ...(topic ? { topic } : {}),
    };
  }
  if (kind === 'git_commit') {
    const repo = asTrimmed(raw['repo']);
    if (!repo) return null;
    const branch = asTrimmed(raw['branch']);
    const pathGlob = asTrimmed(raw['path_glob']);
    return {
      kind: 'git_commit',
      repo,
      ...(branch ? { branch } : {}),
      ...(pathGlob ? { path_glob: pathGlob } : {}),
    };
  }
  if (kind === 'webhook') {
    const provider = asTrimmed(raw['provider']);
    if (!provider) return null;
    const event = asTrimmed(raw['event']);
    return event ? { kind: 'webhook', provider, event } : { kind: 'webhook', provider };
  }
  if (kind === 'conversation') {
    const hint = asTrimmed(raw['hint']);
    const channel = asTrimmed(raw['channel']);
    return {
      kind: 'conversation',
      ...(hint ? { hint } : {}),
      ...(channel ? { channel } : {}),
    };
  }
  if (kind === 'manual') return { kind: 'manual' };
  return null;
}

function parseCallable(raw: unknown): CallableSpec | null {
  if (!isRecord(raw)) return null;
  const kind = raw['kind'];
  const timeoutS = asNonNegInt(raw['timeout_s']);
  const shared: CallableShared = {
    allowed_tools: asSortedStringSet(raw['allowed_tools']),
    ...(raw['input'] !== undefined && raw['input'] !== null ? { input: raw['input'] as JsonValue } : {}),
    ...(raw['output_schema'] !== undefined && raw['output_schema'] !== null
      ? { output_schema: raw['output_schema'] as JsonValue }
      : {}),
    ...(timeoutS !== undefined && timeoutS >= MIN_TIMEOUT_S ? { timeout_s: timeoutS } : {}),
    ...(isRecord(raw['budget']) ? { budget: raw['budget'] as JsonObject } : {}),
  };
  if (kind === 'program') {
    const code = typeof raw['code'] === 'string' ? raw['code'] : '';
    if (!code.trim()) return null;
    const maxCalls = asNonNegInt(raw['max_calls']);
    return {
      kind: 'program',
      code,
      ...(maxCalls !== undefined && maxCalls >= 1 ? { max_calls: maxCalls } : {}),
      ...shared,
    };
  }
  if (kind === 'agent') {
    const prompt = typeof raw['prompt'] === 'string' ? raw['prompt'] : '';
    if (!prompt.trim()) return null;
    const model = asTrimmed(raw['model']);
    const effort = asTrimmed(raw['effort']);
    return {
      kind: 'agent',
      prompt,
      ...(model ? { model } : {}),
      ...(effort ? { effort } : {}),
      ...shared,
    };
  }
  return null;
}

function parseGuardrails(raw: unknown): Guardrails {
  const g = isRecord(raw) ? raw : {};
  const dedupKey = asTrimmed(g['dedup_key']);
  return {
    ignore_self_runs: typeof g['ignore_self_runs'] === 'boolean' ? g['ignore_self_runs'] : true,
    one_shot: g['one_shot'] === true,
    cooldown_s: asNonNegInt(g['cooldown_s']) ?? DEFAULT_COOLDOWN_S,
    max_fires_per_hour: asNonNegInt(g['max_fires_per_hour']) ?? DEFAULT_MAX_FIRES_PER_HOUR,
    max_depth: Math.min(MAX_DEPTH, asNonNegInt(g['max_depth']) ?? DEFAULT_MAX_DEPTH),
    ...(dedupKey ? { dedup_key: dedupKey } : {}),
    max_consecutive_failures:
      asNonNegInt(g['max_consecutive_failures']) ?? DEFAULT_MAX_CONSECUTIVE_FAILURES,
  };
}

function extractTenantId(node: RawStoreNode): string {
  for (const tag of node.tags) {
    if (tag.startsWith('tenant:')) {
      const t = tag.slice('tenant:'.length).trim();
      if (t) return t;
    }
  }
  if (node.id.startsWith('automation:')) {
    const rest = node.id.slice('automation:'.length);
    const sep = rest.indexOf(':');
    if (sep > 0) return rest.slice(0, sep);
  }
  return DEFAULT_TENANT_ID;
}

export function parseRawStoreNode(item: unknown): RawStoreNode | null {
  if (!isRecord(item)) return null;
  const nr = isRecord(item['node']) ? item['node'] : item;
  if (nr['deleted'] === true) return null;
  const id = asTrimmed(nr['id']);
  if (!id) return null;
  const tags = Array.isArray(nr['tags'])
    ? nr['tags'].filter((t): t is string => typeof t === 'string')
    : [];
  const version = asNonNegInt(nr['version']) ?? 1;
  const updatedAt =
    typeof nr['updated_at'] === 'number' && Number.isFinite(nr['updated_at'])
      ? nr['updated_at']
      : 0;
  return {
    id,
    tags,
    owner: asTrimmed(nr['owner']),
    body: isRecord(nr['body']) ? nr['body'] : {},
    version,
    updated_at: updatedAt,
  };
}

export function parseAutomationNode(node: RawStoreNode): AutomationRecord | null {
  if (node.tags.includes('status:deleted')) return null;
  if (node.tags.length > 0 && !node.tags.includes(AUTOMATION_NODE_KIND)) return null;
  const b = node.body;
  const id = asTrimmed(b['id']);
  const title = asTrimmed(b['title']);
  if (!id || !title) return null;
  if (typeof b['enabled'] !== 'boolean') return null;
  const source = parseSource(b['source']);
  const when = parseCallable(b['when']);
  const doSpec = parseCallable(b['do']);
  if (!source || !when || !doSpec) return null;
  const timeoutRaw = asNonNegInt(b['timeout_s']);
  const timeoutS =
    timeoutRaw !== undefined && timeoutRaw >= MIN_TIMEOUT_S && timeoutRaw <= MAX_TIMEOUT_S
      ? timeoutRaw
      : DEFAULT_TIMEOUT_S;
  const nextCheck = asSafeInt(b['next_check_at_ms']);
  const createdAt = asSafeInt(b['created_at_ms']) ?? node.updated_at;
  const updatedAt = asSafeInt(b['updated_at_ms']) ?? node.updated_at;
  return {
    nodeId: node.id,
    tenantId: extractTenantId(node),
    owner: node.owner,
    version: node.version,
    tags: node.tags,
    updatedAt: node.updated_at,
    body: {
      id,
      title,
      enabled: b['enabled'],
      source,
      when,
      do: doSpec,
      guardrails: parseGuardrails(b['guardrails']),
      allowed_tools: asSortedStringSet(b['allowed_tools']),
      timeout_s: timeoutS,
      ...(isRecord(b['budget']) ? { budget: b['budget'] as JsonObject } : {}),
      ...(nextCheck !== undefined ? { next_check_at_ms: nextCheck } : {}),
      consecutive_failures: asNonNegInt(b['consecutive_failures']) ?? 0,
      created_at_ms: createdAt,
      updated_at_ms: updatedAt,
    },
  };
}

function parseCallError(raw: unknown): CallError | undefined {
  if (!isRecord(raw)) return undefined;
  const code = asTrimmed(raw['code']);
  const message = asTrimmed(raw['message']);
  if (!code && !message) return undefined;
  return {
    code: CALL_ERROR_CODE_SET.has(code) ? (code as CallErrorCode) : code || 'execution_failed',
    message: message || code,
    denied_tools: asSortedStringSet(raw['denied_tools']),
  };
}

function parseWhenVerdict(raw: unknown): WhenVerdict | undefined {
  if (!isRecord(raw) || typeof raw['fire'] !== 'boolean') return undefined;
  const reason = asTrimmed(raw['reason']);
  const nextCheck = asNonNegInt(raw['next_check_after_s']);
  return {
    fire: raw['fire'],
    reason,
    ...(isRecord(raw['args']) ? { args: raw['args'] as JsonObject } : {}),
    ...(nextCheck !== undefined && nextCheck >= 1 ? { next_check_after_s: nextCheck } : {}),
  };
}

function parseUsage(raw: unknown): BudgetUsage {
  const u = isRecord(raw) ? raw : {};
  return {
    tokens: asNonNegInt(u['tokens']) ?? 0,
    cost_micros: asNonNegInt(u['cost_micros']) ?? 0,
    steps: asNonNegInt(u['steps']) ?? 0,
    agents: asNonNegInt(u['agents']) ?? 0,
    repairs: asNonNegInt(u['repairs']) ?? 0,
  };
}

function parseTraceEntry(
  raw: unknown,
  depth: number,
  ancestors: WeakSet<object>,
): CallTraceEntry | null {
  if (!isRecord(raw) || ancestors.has(raw)) return null;
  const runId = asTrimmed(raw['run_id']);
  const kind = raw['kind'];
  const status = raw['status'];
  if (!runId || (kind !== 'program' && kind !== 'agent')) return null;
  if (typeof status !== 'string' || !CALL_STATUS_SET.has(status)) return null;
  const parentRunId = asTrimmed(raw['parent_run_id']);
  const originId = asTrimmed(raw['origin_automation_id']);
  const errCode = asTrimmed(raw['error_code']);
  const rawChildren = Array.isArray(raw['children']) ? raw['children'] : [];
  let truncated = false;
  const children: CallTraceEntry[] = [];
  if (rawChildren.length > 0) {
    if (depth >= MAX_TRACE_DEPTH) {
      truncated = true;
    } else {
      ancestors.add(raw);
      for (const ch of rawChildren) {
        const parsed = parseTraceEntry(ch, depth + 1, ancestors);
        if (parsed) children.push(parsed);
        else if (isRecord(ch) && ancestors.has(ch)) truncated = true;
      }
      ancestors.delete(raw);
    }
  }
  return {
    run_id: runId,
    ...(parentRunId ? { parent_run_id: parentRunId } : {}),
    trace_id: asTrimmed(raw['trace_id']),
    ...(originId ? { origin_automation_id: originId } : {}),
    kind,
    remaining_depth: asNonNegInt(raw['remaining_depth']) ?? 0,
    status: status as CallStatus,
    duration_ms: asNonNegInt(raw['duration_ms']) ?? 0,
    ...(errCode ? { error_code: errCode } : {}),
    children,
    ...(truncated ? { truncated: true } : {}),
  };
}

export function parseAutomationRunNode(node: RawStoreNode): AutomationRunRecord | null {
  if (node.tags.length > 0 && !node.tags.includes(AUTOMATION_RUN_NODE_KIND)) return null;
  const b = node.body;
  const runId = asTrimmed(b['run_id']);
  const automationId = asTrimmed(b['automation_id']);
  const whenDecision = b['when_decision'];
  const doStatus = b['do_status'];
  if (!runId || !automationId) return null;
  if (typeof whenDecision !== 'string' || !WHEN_DECISION_SET.has(whenDecision)) return null;
  if (typeof doStatus !== 'string' || !CALL_STATUS_SET.has(doStatus)) return null;
  const startedAt = asSafeInt(b['started_at_ms']) ?? node.updated_at;
  const finishedAt = asSafeInt(b['finished_at_ms']) ?? startedAt;
  const durationMs = asNonNegInt(b['duration_ms']) ?? Math.max(0, finishedAt - startedAt);
  const whenVerdict = parseWhenVerdict(b['when_verdict']);
  const whenError = parseCallError(b['when_error']);
  const doError = parseCallError(b['do_error']);
  const dedupKey = asTrimmed(b['dedup_key']);
  const evidence = Array.isArray(b['evidence_blobs'])
    ? b['evidence_blobs'].filter((s): s is string => typeof s === 'string' && s.trim().length > 0)
    : [];
  const rawChildren = Array.isArray(b['children']) ? b['children'] : [];
  const ancestors = new WeakSet<object>();
  const children: CallTraceEntry[] = [];
  for (const ch of rawChildren) {
    const parsed = parseTraceEntry(ch, 1, ancestors);
    if (parsed) children.push(parsed);
  }
  return {
    nodeId: node.id,
    version: node.version,
    tags: node.tags,
    updatedAt: node.updated_at,
    body: {
      run_id: runId,
      automation_id: automationId,
      trace_id: asTrimmed(b['trace_id']),
      source_kind: asTrimmed(b['source_kind']) || 'manual',
      ...(b['trigger_payload'] !== undefined
        ? { trigger_payload: b['trigger_payload'] as JsonValue }
        : {}),
      ...(dedupKey ? { dedup_key: dedupKey } : {}),
      started_at_ms: startedAt,
      finished_at_ms: finishedAt,
      duration_ms: durationMs,
      when_decision: whenDecision as WhenDecision,
      ...(whenVerdict ? { when_verdict: whenVerdict } : {}),
      ...(whenError ? { when_error: whenError } : {}),
      do_status: doStatus as CallStatus,
      ...(b['do_output'] !== undefined && b['do_output'] !== null
        ? { do_output: b['do_output'] as JsonValue }
        : {}),
      ...(doError ? { do_error: doError } : {}),
      evidence_blobs: evidence,
      usage: parseUsage(b['usage']),
      children,
      disabled_after_run: b['disabled_after_run'] === true,
    },
  };
}

function serializeCallable(spec: CallableSpec): Record<string, unknown> {
  const out: Record<string, unknown> =
    spec.kind === 'program'
      ? {
          kind: 'program',
          code: spec.code,
          ...(spec.max_calls !== undefined ? { max_calls: spec.max_calls } : {}),
        }
      : {
          kind: 'agent',
          prompt: spec.prompt,
          ...(spec.model ? { model: spec.model } : {}),
          ...(spec.effort ? { effort: spec.effort } : {}),
        };
  if (spec.input !== undefined) out['input'] = spec.input;
  if (spec.output_schema !== undefined) out['output_schema'] = spec.output_schema;
  out['allowed_tools'] = [...spec.allowed_tools].sort();
  if (spec.timeout_s !== undefined) out['timeout_s'] = spec.timeout_s;
  if (spec.budget !== undefined) out['budget'] = spec.budget;
  return out;
}

function serializeSource(src: AutomationSource): Record<string, unknown> {
  switch (src.kind) {
    case 'cron':
      return src.tz ? { kind: 'cron', expr: src.expr, tz: src.tz } : { kind: 'cron', expr: src.expr };
    case 'store_event':
      return {
        kind: 'store_event',
        event_kind: src.event_kind,
        ...(src.channel ? { channel: src.channel } : {}),
        ...(src.topic ? { topic: src.topic } : {}),
      };
    case 'git_commit':
      return {
        kind: 'git_commit',
        repo: src.repo,
        ...(src.branch ? { branch: src.branch } : {}),
        ...(src.path_glob ? { path_glob: src.path_glob } : {}),
      };
    case 'webhook':
      return src.event
        ? { kind: 'webhook', provider: src.provider, event: src.event }
        : { kind: 'webhook', provider: src.provider };
    case 'conversation':
      return {
        kind: 'conversation',
        ...(src.hint ? { hint: src.hint } : {}),
        ...(src.channel ? { channel: src.channel } : {}),
      };
    case 'manual':
      return { kind: 'manual' };
  }
}

/** Emits strictly the `deny_unknown_fields` `Automation` body from specs/automations.md §3.1. */
export function serializeAutomationBody(body: AutomationBody): Record<string, unknown> {
  const g = body.guardrails;
  return {
    id: body.id,
    title: body.title,
    enabled: body.enabled,
    source: serializeSource(body.source),
    when: serializeCallable(body.when),
    do: serializeCallable(body.do),
    guardrails: {
      ignore_self_runs: g.ignore_self_runs,
      one_shot: g.one_shot,
      cooldown_s: g.cooldown_s,
      max_fires_per_hour: g.max_fires_per_hour,
      max_depth: g.max_depth,
      ...(g.dedup_key ? { dedup_key: g.dedup_key } : {}),
      max_consecutive_failures: g.max_consecutive_failures,
    },
    allowed_tools: [...body.allowed_tools].sort(),
    timeout_s: body.timeout_s,
    ...(body.budget !== undefined ? { budget: body.budget } : {}),
    ...(body.next_check_at_ms !== undefined ? { next_check_at_ms: body.next_check_at_ms } : {}),
    consecutive_failures: body.consecutive_failures,
    created_at_ms: body.created_at_ms,
    updated_at_ms: body.updated_at_ms,
  };
}

/** Produces a paused/resumed body; resuming clears `consecutive_failures` and `next_check_at_ms` (§5.1). */
export function withAutomationEnabled(
  body: AutomationBody,
  enabled: boolean,
  nowMs: number,
): AutomationBody {
  if (enabled) {
    const { next_check_at_ms: _cleared, ...rest } = body;
    return {
      ...rest,
      enabled: true,
      consecutive_failures: 0,
      updated_at_ms: nowMs,
    };
  }
  return {
    ...body,
    enabled: false,
    updated_at_ms: nowMs,
  };
}

export function buildAutomationDraft(existing?: AutomationRecord): AutomationDraft {
  if (!existing) {
    return {
      id: '',
      title: '',
      enabled: true,
      sourceKind: 'cron',
      cronExpr: '*/15 * * * *',
      cronTz: 'UTC',
      eventKind: '',
      eventChannel: '',
      eventTopic: '',
      gitRepo: '',
      gitBranch: '',
      gitPathGlob: '',
      webhookProvider: '',
      webhookEvent: '',
      conversationHint: '',
      conversationChannel: '',
      whenKind: 'program',
      whenCode: 'return { fire: true, reason: "Ready to run" };',
      whenPrompt: '',
      whenModel: '',
      whenAllowedTools: '',
      doKind: 'program',
      doCode: 'return { ok: true };',
      doPrompt: '',
      doModel: '',
      doAllowedTools: '',
      allowedTools: '',
      timeoutS: String(DEFAULT_TIMEOUT_S),
      ignoreSelfRuns: true,
      oneShot: false,
      cooldownS: String(DEFAULT_COOLDOWN_S),
      maxFiresPerHour: String(DEFAULT_MAX_FIRES_PER_HOUR),
      maxDepth: String(DEFAULT_MAX_DEPTH),
      maxConsecutiveFailures: String(DEFAULT_MAX_CONSECUTIVE_FAILURES),
      dedupKey: '',
    };
  }
  const b = existing.body;
  const s = b.source;
  return {
    id: b.id,
    title: b.title,
    enabled: b.enabled,
    sourceKind: s.kind,
    cronExpr: s.kind === 'cron' ? s.expr : '*/15 * * * *',
    cronTz: s.kind === 'cron' ? (s.tz ?? 'UTC') : 'UTC',
    eventKind: s.kind === 'store_event' ? s.event_kind : '',
    eventChannel: s.kind === 'store_event' ? (s.channel ?? '') : '',
    eventTopic: s.kind === 'store_event' ? (s.topic ?? '') : '',
    gitRepo: s.kind === 'git_commit' ? s.repo : '',
    gitBranch: s.kind === 'git_commit' ? (s.branch ?? '') : '',
    gitPathGlob: s.kind === 'git_commit' ? (s.path_glob ?? '') : '',
    webhookProvider: s.kind === 'webhook' ? s.provider : '',
    webhookEvent: s.kind === 'webhook' ? (s.event ?? '') : '',
    conversationHint: s.kind === 'conversation' ? (s.hint ?? '') : '',
    conversationChannel: s.kind === 'conversation' ? (s.channel ?? '') : '',
    whenKind: b.when.kind,
    whenCode: b.when.kind === 'program' ? b.when.code : '',
    whenPrompt: b.when.kind === 'agent' ? b.when.prompt : '',
    whenModel: b.when.kind === 'agent' ? (b.when.model ?? '') : '',
    whenAllowedTools: b.when.allowed_tools.join(', '),
    doKind: b.do.kind,
    doCode: b.do.kind === 'program' ? b.do.code : '',
    doPrompt: b.do.kind === 'agent' ? b.do.prompt : '',
    doModel: b.do.kind === 'agent' ? (b.do.model ?? '') : '',
    doAllowedTools: b.do.allowed_tools.join(', '),
    allowedTools: b.allowed_tools.join(', '),
    timeoutS: String(b.timeout_s),
    ignoreSelfRuns: b.guardrails.ignore_self_runs,
    oneShot: b.guardrails.one_shot,
    cooldownS: String(b.guardrails.cooldown_s),
    maxFiresPerHour: String(b.guardrails.max_fires_per_hour),
    maxDepth: String(b.guardrails.max_depth),
    maxConsecutiveFailures: String(b.guardrails.max_consecutive_failures),
    dedupKey: b.guardrails.dedup_key ?? '',
  };
}

function parseCronAtom(
  tok: string,
  min: number,
  max: number,
  names?: Readonly<Record<string, number>>,
): number | null {
  const lower = tok.toLowerCase();
  if (names && Object.prototype.hasOwnProperty.call(names, lower)) {
    const mapped = names[lower]!;
    return mapped >= min && mapped <= max ? mapped : null;
  }
  if (!/^\d+$/.test(tok)) return null;
  const n = Number(tok);
  return Number.isSafeInteger(n) && n >= min && n <= max ? n : null;
}

function validateCronField(
  raw: string,
  label: string,
  min: number,
  max: number,
  names?: Readonly<Record<string, number>>,
): string | null {
  if (!raw) return `Cron ${label} field is empty.`;
  for (const part of raw.split(',')) {
    if (!part) return `Invalid empty item in cron ${label} field.`;
    const slashParts = part.split('/');
    if (slashParts.length > 2) return `Invalid step "${part}" in cron ${label} field.`;
    const base = slashParts[0] ?? '';
    if (slashParts.length === 2) {
      const stepRaw = slashParts[1] ?? '';
      if (!/^\d+$/.test(stepRaw) || Number(stepRaw) < 1 || Number(stepRaw) > max) {
        return `Invalid step "${part}" in cron ${label} field.`;
      }
    }
    if (base === '*') continue;
    const dashParts = base.split('-');
    if (dashParts.length === 1) {
      if (parseCronAtom(base, min, max, names) === null) {
        return `Invalid cron ${label} value "${base}" (expected ${min}–${max}).`;
      }
    } else if (dashParts.length === 2) {
      const lo = parseCronAtom(dashParts[0] ?? '', min, max, names);
      const hi = parseCronAtom(dashParts[1] ?? '', min, max, names);
      if (lo === null || hi === null || lo > hi) {
        return `Invalid cron ${label} range "${base}" (expected ${min}–${max}).`;
      }
    } else {
      return `Invalid cron ${label} expression "${part}".`;
    }
  }
  return null;
}

export function validateCronExpr(expr: string): string | null {
  const trimmed = expr.trim();
  if (!trimmed) return 'Cron expression is required.';
  const parts = trimmed.split(/\s+/);
  if (parts.length !== 5) {
    return `Expected 5 cron fields (min hour dom month dow), got ${parts.length}.`;
  }
  return (
    validateCronField(parts[0]!, 'minute', 0, 59) ??
    validateCronField(parts[1]!, 'hour', 0, 23) ??
    validateCronField(parts[2]!, 'day-of-month', 1, 31) ??
    validateCronField(parts[3]!, 'month', 1, 12, MONTH_NAMES) ??
    validateCronField(parts[4]!, 'day-of-week', 0, 7, DOW_NAMES)
  );
}

/** Returns the canonical case-sensitive IANA time zone name (for `chrono_tz`), or `null` if invalid. */
export function canonicalizeIanaTimeZone(tz: string): string | null {
  const trimmed = tz.trim();
  if (!trimmed || /^[+-]/.test(trimmed)) return null;
  try {
    return new Intl.DateTimeFormat(undefined, { timeZone: trimmed }).resolvedOptions().timeZone;
  } catch {
    return null;
  }
}

export function isValidIanaTimeZone(tz: string): boolean {
  return canonicalizeIanaTimeZone(tz) !== null;
}

function parseIntField(
  raw: string,
  field: string,
  label: string,
  min: number,
  max: number,
  errors: AutomationValidationError[],
): number {
  const s = raw.trim();
  if (!/^\d+$/.test(s)) {
    errors.push({ field, message: `${label} must be a whole number (${min}–${max}).` });
    return min;
  }
  const n = Number(s);
  if (!Number.isSafeInteger(n) || n < min || n > max) {
    errors.push({ field, message: `${label} must be between ${min} and ${max}.` });
    return min;
  }
  return n;
}

function parseToolList(
  raw: string,
  field: string,
  label: string,
  errors: AutomationValidationError[],
): string[] {
  const trimmed = raw.trim();
  if (!trimmed) return [];
  const out = new Set<string>();
  for (const tok of trimmed.split(/[,\n]+/)) {
    const t = tok.trim();
    if (!t) continue;
    if (t === '*' || t.includes('*')) {
      errors.push({ field, message: `${label} cannot contain wildcard "${t}".` });
      continue;
    }
    if (TOOL_BAD_RE.test(t) || utf8ByteLen(t) > MAX_ID_BYTES) {
      errors.push({
        field,
        message: `${label} entry "${t}" must be 1–128 bytes with no spaces or control characters.`,
      });
      continue;
    }
    out.add(t);
  }
  return [...out].sort();
}

export function generateAutomationId(title: string, suffix?: string): string {
  const slug = title
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, '-')
    .replace(/^-+|-+$/g, '')
    .slice(0, 48);
  const rand =
    suffix ??
    (typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function'
      ? crypto.randomUUID().slice(0, 8)
      : Math.random().toString(36).slice(2, 10));
  const cleanRand = rand.replace(/[^A-Za-z0-9_-]/g, '').slice(0, 16) || '1';
  return `${slug || 'rule'}-${cleanRand}`;
}

function buildCallableFromDraft(
  kind: CallableKind,
  code: string,
  prompt: string,
  model: string,
  allowedTools: readonly string[],
  prev: CallableSpec | undefined,
): CallableSpec {
  const sameKind = prev && prev.kind === kind ? prev : undefined;
  const shared: CallableShared = {
    allowed_tools: allowedTools,
    ...(sameKind?.input !== undefined ? { input: sameKind.input } : {}),
    ...(sameKind?.output_schema !== undefined ? { output_schema: sameKind.output_schema } : {}),
    ...(sameKind?.timeout_s !== undefined ? { timeout_s: sameKind.timeout_s } : {}),
    ...(sameKind?.budget !== undefined ? { budget: sameKind.budget } : {}),
  };
  if (kind === 'program') {
    const prevProg = sameKind?.kind === 'program' ? sameKind : undefined;
    return {
      kind: 'program',
      code,
      ...(prevProg?.max_calls !== undefined ? { max_calls: prevProg.max_calls } : {}),
      ...shared,
    };
  }
  const prevAgent = sameKind?.kind === 'agent' ? sameKind : undefined;
  const trimmedModel = model.trim();
  return {
    kind: 'agent',
    prompt: prompt.trim(),
    ...(trimmedModel ? { model: trimmedModel } : {}),
    ...(prevAgent?.effort ? { effort: prevAgent.effort } : {}),
    ...shared,
  };
}

export function validateAndBuildAutomation(
  draft: AutomationDraft,
  opts: {
    readonly existing?: AutomationRecord;
    readonly nowMs: number;
    readonly idSuffix?: string;
  },
): AutomationBuildResult {
  const errors: AutomationValidationError[] = [];
  const title = draft.title.trim();
  if (!title) {
    errors.push({ field: 'title', message: 'Title is required.' });
  } else if ([...title].length > MAX_TITLE_CHARS) {
    errors.push({ field: 'title', message: `Title must be ${MAX_TITLE_CHARS} characters or fewer.` });
  }

  const id = opts.existing
    ? opts.existing.body.id
    : draft.id.trim() || generateAutomationId(title, opts.idSuffix);
  if (!isValidAutomationId(id)) {
    errors.push({
      field: 'id',
      message: 'ID must be 1–128 characters using letters, digits, _, ., :, or -.',
    });
  }

  let source: AutomationSource = { kind: 'manual' };
  switch (draft.sourceKind) {
    case 'cron': {
      const expr = draft.cronExpr.trim();
      const cronErr = validateCronExpr(expr);
      if (cronErr) errors.push({ field: 'cronExpr', message: cronErr });
      const tz = draft.cronTz.trim();
      const canonicalTz = tz ? canonicalizeIanaTimeZone(tz) : null;
      if (tz && !canonicalTz) {
        errors.push({ field: 'cronTz', message: `"${tz}" is not a valid IANA time zone.` });
      }
      source = canonicalTz ? { kind: 'cron', expr, tz: canonicalTz } : { kind: 'cron', expr };
      break;
    }
    case 'store_event': {
      const eventKind = draft.eventKind.trim();
      if (!eventKind) errors.push({ field: 'eventKind', message: 'Event kind is required.' });
      const channel = draft.eventChannel.trim();
      const topic = draft.eventTopic.trim();
      source = {
        kind: 'store_event',
        event_kind: eventKind,
        ...(channel ? { channel } : {}),
        ...(topic ? { topic } : {}),
      };
      break;
    }
    case 'git_commit': {
      const repo = draft.gitRepo.trim();
      if (!repo) errors.push({ field: 'gitRepo', message: 'Repository is required.' });
      const branch = draft.gitBranch.trim();
      const pathGlob = draft.gitPathGlob.trim();
      source = {
        kind: 'git_commit',
        repo,
        ...(branch ? { branch } : {}),
        ...(pathGlob ? { path_glob: pathGlob } : {}),
      };
      break;
    }
    case 'webhook': {
      const provider = draft.webhookProvider.trim();
      if (!provider) errors.push({ field: 'webhookProvider', message: 'Webhook provider is required.' });
      const event = draft.webhookEvent.trim();
      source = event ? { kind: 'webhook', provider, event } : { kind: 'webhook', provider };
      break;
    }
    case 'conversation': {
      const hint = draft.conversationHint.trim();
      if ([...hint].length > MAX_CONVERSATION_HINT_CHARS) {
        errors.push({
          field: 'conversationHint',
          message: `Trigger hint must be ${MAX_CONVERSATION_HINT_CHARS} characters or fewer.`,
        });
      }
      const channel = draft.conversationChannel.trim();
      if (channel && !channel.replace(/^(?:channel:|#)/, '').trim()) {
        errors.push({
          field: 'conversationChannel',
          message: 'Channel name is required after # or channel:.',
        });
      }
      source = {
        kind: 'conversation',
        ...(hint ? { hint } : {}),
        ...(channel ? { channel } : {}),
      };
      break;
    }
    case 'manual':
      source = { kind: 'manual' };
      break;
  }

  if (draft.whenKind === 'program' && !draft.whenCode.trim()) {
    errors.push({ field: 'whenBody', message: 'When program code is required.' });
  } else if (draft.whenKind === 'agent' && !draft.whenPrompt.trim()) {
    errors.push({ field: 'whenBody', message: 'When agent prompt is required.' });
  }

  if (draft.doKind === 'program' && !draft.doCode.trim()) {
    errors.push({ field: 'doBody', message: 'Do program code is required.' });
  } else if (draft.doKind === 'agent' && !draft.doPrompt.trim()) {
    errors.push({ field: 'doBody', message: 'Do agent prompt is required.' });
  }

  const rootTools = parseToolList(draft.allowedTools, 'allowedTools', 'Rule allowed tools', errors);
  const whenTools = parseToolList(
    draft.whenAllowedTools,
    'whenAllowedTools',
    'When allowed tools',
    errors,
  );
  const doTools = parseToolList(draft.doAllowedTools, 'doAllowedTools', 'Do allowed tools', errors);
  const rootSet = new Set(rootTools);
  const deniedWhen = whenTools.filter((t) => !rootSet.has(t));
  if (deniedWhen.length > 0) {
    errors.push({
      field: 'whenAllowedTools',
      message: `When tools must be listed in rule allowed tools (missing: ${deniedWhen.join(', ')}).`,
    });
  }
  const deniedDo = doTools.filter((t) => !rootSet.has(t));
  if (deniedDo.length > 0) {
    errors.push({
      field: 'doAllowedTools',
      message: `Do tools must be listed in rule allowed tools (missing: ${deniedDo.join(', ')}).`,
    });
  }

  const timeoutS = parseIntField(
    draft.timeoutS,
    'timeoutS',
    'Timeout (s)',
    MIN_TIMEOUT_S,
    MAX_TIMEOUT_S,
    errors,
  );
  const cooldownS = parseIntField(
    draft.cooldownS,
    'cooldownS',
    'Cooldown (s)',
    0,
    Number.MAX_SAFE_INTEGER,
    errors,
  );
  const maxFiresPerHour = parseIntField(
    draft.maxFiresPerHour,
    'maxFiresPerHour',
    'Max fires / hour',
    0,
    MAX_U32,
    errors,
  );
  const maxDepth = parseIntField(
    draft.maxDepth,
    'maxDepth',
    'Max depth',
    0,
    MAX_DEPTH,
    errors,
  );
  const maxConsecutiveFailures = parseIntField(
    draft.maxConsecutiveFailures,
    'maxConsecutiveFailures',
    'Max consecutive failures',
    0,
    MAX_U32,
    errors,
  );

  if (errors.length > 0) return { ok: false, errors };

  const prev = opts.existing?.body;
  const dedupKey = draft.dedupKey.trim();
  const resuming = prev !== undefined && !prev.enabled && draft.enabled;
  return {
    ok: true,
    body: {
      id,
      title,
      enabled: draft.enabled,
      source,
      when: buildCallableFromDraft(
        draft.whenKind,
        draft.whenCode,
        draft.whenPrompt,
        draft.whenModel,
        whenTools,
        prev?.when,
      ),
      do: buildCallableFromDraft(
        draft.doKind,
        draft.doCode,
        draft.doPrompt,
        draft.doModel,
        doTools,
        prev?.do,
      ),
      guardrails: {
        ignore_self_runs: draft.ignoreSelfRuns,
        one_shot: draft.oneShot,
        cooldown_s: cooldownS,
        max_fires_per_hour: maxFiresPerHour,
        max_depth: maxDepth,
        ...(dedupKey ? { dedup_key: dedupKey } : {}),
        max_consecutive_failures: maxConsecutiveFailures,
      },
      allowed_tools: rootTools,
      timeout_s: timeoutS,
      ...(prev?.budget !== undefined ? { budget: prev.budget } : {}),
      ...(!resuming && prev?.next_check_at_ms !== undefined
        ? { next_check_at_ms: prev.next_check_at_ms }
        : {}),
      consecutive_failures: resuming ? 0 : (prev?.consecutive_failures ?? 0),
      created_at_ms: prev?.created_at_ms ?? opts.nowMs,
      updated_at_ms: opts.nowMs,
    },
  };
}

export function sourceLabel(kind: SourceKind | string): string {
  switch (kind) {
    case 'cron':
      return 'cron';
    case 'store_event':
      return 'store_event';
    case 'git_commit':
      return 'git_commit';
    case 'webhook':
      return 'webhook';
    case 'conversation':
      return 'Conversation';
    case 'manual':
      return 'manual';
    default:
      return kind;
  }
}

/** Returns the badge tone used to distinguish in-conversation triggers from background sources. */
export function sourceTone(kind: SourceKind | string): BadgeTone {
  return kind === 'conversation' ? 'info' : 'neutral';
}

export function summarizeSource(source: AutomationSource): string {
  switch (source.kind) {
    case 'cron':
      return `${source.expr} · ${source.tz || 'UTC'}`;
    case 'store_event':
      return [source.event_kind, source.channel ? `#${source.channel}` : '', source.topic ?? '']
        .filter(Boolean)
        .join(' · ');
    case 'git_commit':
      return [source.repo, source.branch ?? '', source.path_glob ?? ''].filter(Boolean).join(' · ');
    case 'webhook':
      return source.event ? `${source.provider} · ${source.event}` : source.provider;
    case 'conversation': {
      const ch = source.channel
        ? `#${source.channel.replace(/^(?:channel:|#)/, '')}`
        : '';
      const parts = [source.hint ?? '', ch].filter(Boolean);
      return parts.length > 0 ? parts.join(' · ') : 'In-conversation trigger';
    }
    case 'manual':
      return 'Manual trigger only';
  }
}

export function classifyWhenMode(spec: CallableSpec): {
  readonly kind: CallableKind;
  readonly label: 'Program' | 'Agent';
  readonly tone: BadgeTone;
} {
  return spec.kind === 'agent'
    ? { kind: 'agent', label: 'Agent', tone: 'info' }
    : { kind: 'program', label: 'Program', tone: 'neutral' };
}

export function classifyDoMode(
  spec: CallableSpec,
  hasNestedTrace = false,
): {
  readonly mode: DoMode;
  readonly label: 'Program' | 'Agent' | 'Nested';
  readonly tone: BadgeTone;
} {
  const staticNested =
    spec.kind === 'program'
      ? AGENT_INVOKE_RE.test(spec.code)
      : spec.allowed_tools.some((t) => NESTED_AGENT_TOOLS.has(t));
  if (staticNested || hasNestedTrace) {
    return { mode: 'nested', label: 'Nested', tone: 'accent' };
  }
  return spec.kind === 'agent'
    ? { mode: 'agent', label: 'Agent', tone: 'info' }
    : { mode: 'program', label: 'Program', tone: 'neutral' };
}

export function whenDecisionMeta(decision: WhenDecision): {
  readonly label: string;
  readonly tone: BadgeTone;
} {
  switch (decision) {
    case 'fired':
      return { label: 'Fired', tone: 'ok' };
    case 'skipped':
      return { label: 'Skipped', tone: 'neutral' };
    case 'skipped_self_run':
      return { label: 'Self-run skipped', tone: 'neutral' };
  }
}

export function callStatusMeta(status: CallStatus): {
  readonly label: string;
  readonly tone: BadgeTone;
} {
  switch (status) {
    case 'succeeded':
      return { label: 'Succeeded', tone: 'ok' };
    case 'failed':
      return { label: 'Failed', tone: 'danger' };
    case 'timed_out':
      return { label: 'Timed out', tone: 'warn' };
    case 'cancelled':
      return { label: 'Cancelled', tone: 'warn' };
    case 'skipped':
      return { label: 'Skipped', tone: 'neutral' };
  }
}

export function runVerdictSummary(run: AutomationRunRecord): {
  readonly label: string;
  readonly tone: BadgeTone;
} {
  const b = run.body;
  if (b.when_error) return { label: 'When error', tone: 'danger' };
  if (b.when_decision === 'skipped_self_run') return { label: 'Self-skipped', tone: 'neutral' };
  if (b.when_decision === 'skipped') return { label: 'Skipped', tone: 'neutral' };
  if (b.do_status === 'succeeded') return { label: 'Fired', tone: 'ok' };
  return callStatusMeta(b.do_status);
}

export function sortAutomations(items: readonly AutomationRecord[]): AutomationRecord[] {
  return [...items].sort((a, b) => {
    if (a.body.updated_at_ms !== b.body.updated_at_ms) {
      return b.body.updated_at_ms - a.body.updated_at_ms;
    }
    return a.body.title.localeCompare(b.body.title);
  });
}

export function sortRunsNewestFirst(runs: readonly AutomationRunRecord[]): AutomationRunRecord[] {
  return [...runs].sort((a, b) => {
    const ta = a.body.finished_at_ms || a.body.started_at_ms;
    const tb = b.body.finished_at_ms || b.body.started_at_ms;
    if (ta !== tb) return tb - ta;
    if (a.body.started_at_ms !== b.body.started_at_ms) {
      return b.body.started_at_ms - a.body.started_at_ms;
    }
    return b.body.run_id.localeCompare(a.body.run_id);
  });
}

export function latestRunsByAutomation(
  runs: readonly AutomationRunRecord[],
): Map<string, AutomationRunRecord> {
  const out = new Map<string, AutomationRunRecord>();
  for (const run of sortRunsNewestFirst(runs)) {
    if (!out.has(run.body.automation_id)) {
      out.set(run.body.automation_id, run);
    }
  }
  return out;
}

export function countAutomations(items: readonly AutomationRecord[]): AutomationCounts {
  let enabled = 0;
  for (const item of items) {
    if (item.body.enabled) enabled += 1;
  }
  return { total: items.length, enabled, paused: items.length - enabled };
}

export function filterAutomations(
  items: readonly AutomationRecord[],
  filter: { readonly status: AutomationStatusFilter; readonly query: string },
): AutomationRecord[] {
  const q = filter.query.trim().toLowerCase();
  return items.filter((item) => {
    if (filter.status === 'enabled' && !item.body.enabled) return false;
    if (filter.status === 'paused' && item.body.enabled) return false;
    if (!q) return true;
    const b = item.body;
    const hay = [
      b.title,
      b.id,
      b.source.kind,
      summarizeSource(b.source),
      b.when.kind,
      classifyDoMode(b.do).mode,
      b.guardrails.one_shot ? 'one-shot one_shot' : '',
    ]
      .join(' ')
      .toLowerCase();
    return hay.includes(q);
  });
}

function isAutomationNodeId(id: string): boolean {
  const clean = stripNodePrefix(id);
  return clean.startsWith('automation:') || clean.startsWith('automation_run:');
}

function hasAutomationTag(tags: readonly unknown[]): boolean {
  return tags.some((t) => t === AUTOMATION_NODE_KIND || t === AUTOMATION_RUN_NODE_KIND);
}

/** Returns true when a Workbench `subscribeStoreDelta` event touches automations or runs. */
export function isAutomationDeltaRelevant(ev: AutomationsStoreDeltaEvent): boolean {
  if (ev.kind === 'resync') return true;
  for (const op of ev.ops) {
    if (op.kind === 'put_node') {
      if (isAutomationNodeId(op.node.id) || hasAutomationTag(op.node.tags)) return true;
    } else if (op.kind === 'delete_node' || op.kind === 'patch_node') {
      if (isAutomationNodeId(op.id)) return true;
    } else if (op.kind === 'set_tags') {
      if (isAutomationNodeId(op.id) || hasAutomationTag(op.tags)) return true;
    } else if (op.kind === 'put_edge') {
      if (op.edge.kind === AUTOMATION_RUN_EDGE_KIND || isAutomationNodeId(op.edge.src)) return true;
    } else if (op.kind === 'delete_edge') {
      if (op.edgeKind === AUTOMATION_RUN_EDGE_KIND || isAutomationNodeId(op.src)) return true;
    } else if (op.kind === 'emit_event') {
      if (
        isAutomationNodeId(op.target) ||
        op.eventKind.startsWith('automation.') ||
        op.eventKind === 'cron.automation_alert'
      ) {
        return true;
      }
    }
  }
  return false;
}

/** Returns true when a raw `/api/v1/events` `store_event` JSON payload touches automations or runs. */
export function isAutomationStoreEventRelevant(raw: unknown): boolean {
  if (!isRecord(raw)) return false;
  const kind = asTrimmed(raw['kind']);
  const target = asTrimmed(raw['target']);
  if (kind.startsWith('automation.') || kind === 'cron.automation_alert') return true;
  if (target && isAutomationNodeId(target)) return true;
  const payload = isRecord(raw['payload']) ? raw['payload'] : null;
  if (!payload) return false;
  const pid = asTrimmed(payload['id']);
  if (pid && isAutomationNodeId(pid)) return true;
  if (Array.isArray(payload['tags']) && hasAutomationTag(payload['tags'])) return true;
  if (isRecord(payload['node'])) {
    const n = payload['node'];
    if (isAutomationNodeId(asTrimmed(n['id']))) return true;
    if (Array.isArray(n['tags']) && hasAutomationTag(n['tags'])) return true;
  }
  if (kind.startsWith('edge.')) {
    if (payload['kind'] === AUTOMATION_RUN_EDGE_KIND) return true;
    if (isAutomationNodeId(asTrimmed(payload['src']))) return true;
  }
  return false;
}

export function formatJsonPreview(value: JsonValue): string {
  if (typeof value === 'string') return value;
  try {
    return JSON.stringify(value, null, 2);
  } catch {
    return String(value);
  }
}

export function hasNonDefaultAdvanced(draft: AutomationDraft): boolean {
  return (
    draft.allowedTools.trim().length > 0 ||
    draft.whenAllowedTools.trim().length > 0 ||
    draft.doAllowedTools.trim().length > 0 ||
    draft.dedupKey.trim().length > 0 ||
    draft.timeoutS.trim() !== String(DEFAULT_TIMEOUT_S) ||
    draft.maxConsecutiveFailures.trim() !== String(DEFAULT_MAX_CONSECUTIVE_FAILURES)
  );
}
