// Pure (What, Where, When) permission rule model, formatting, and CAS-guarded
// `policy:tool_access.rules` document helpers for `packages/permissions/ui`.

import { escapeApprovalText } from '@imp/core/format.js';
import {
  type AgentPermissionPolicyId,
  type PermissionActionMatcher,
  type PermissionRule,
  type PermissionRuleCommitInput,
  type PermissionRuleCommitResult,
  type PermissionRuleLifetime,
  type PermissionRulesApi,
  type PermissionRulesSnapshot,
  type PermissionRulesStoreIo,
  type PermissionScopeMatcher,
  type PermissionScopeOption,
  type PermissionScopePrompt,
  type PermissionScopeSelection,
  type PermissionWhatKey,
  type PermissionWhenKey,
  type PermissionWhereKey,
  type SavedPermissionRule,
  KNOWN_SHELL_TOOL_NAMES,
  isShellToolName,
} from '@imp/components/decision_commit.js';

export { KNOWN_SHELL_TOOL_NAMES, isShellToolName };
export type {
  AgentPermissionPolicyId,
  PermissionActionMatcher,
  PermissionRule,
  PermissionRuleCommitInput,
  PermissionRuleCommitResult,
  PermissionRuleLifetime,
  PermissionRulesApi,
  PermissionRulesSnapshot,
  PermissionRulesStoreIo,
  PermissionScopeMatcher,
  PermissionScopeOption,
  PermissionScopePrompt,
  PermissionScopeSelection,
  PermissionWhatKey,
  PermissionWhenKey,
  PermissionWhereKey,
  SavedPermissionRule,
};

type Rec = Readonly<Record<string, unknown>>;

export const PERMISSION_RULES_NODE_ID = 'policy:tool_access.rules';
export const PERMISSION_RULES_TAGS = Object.freeze(['kind:policy', 'policy:permission_rules'] as const);
export const PERMISSION_RULES_SCHEMA_VERSION = 1;
export const MAX_PERMISSION_RULES = 256;
export const DEFAULT_PERMISSION_POLICY: AgentPermissionPolicyId = 'auto_allow_read_only';
export const PERMISSION_POLICY_OPTIONS: readonly {
  readonly value: AgentPermissionPolicyId;
  readonly label: string;
}[] = Object.freeze([
  { value: 'always_ask', label: 'Always ask' },
  { value: 'auto_allow_read_only', label: 'Read-only' },
  { value: 'auto_allow_in_workspace', label: 'In workspace' },
  { value: 'auto_allow_all', label: 'Turbo (all)' },
]);

const PERMISSION_POLICY_SET: ReadonlySet<string> = new Set(PERMISSION_POLICY_OPTIONS.map((o) => o.value));
const MAX_RULE_CMD_BYTES = 4096;
const ONE_HOUR_MS = 3_600_000;
const CTRL_RE = /[\u0000-\u001f\u007f]/;
const SIMPLE_PREFIX_RE = /^[A-Za-z0-9_./+][A-Za-z0-9_./+-]{0,127}$/;

const isRec = (v: unknown): v is Record<string, unknown> =>
  typeof v === 'object' && v !== null && !Array.isArray(v);
const isFin = (v: unknown): v is number => typeof v === 'number' && Number.isFinite(v);
const str = (v: unknown): string => (typeof v === 'string' ? v.trim() : '');
const stripNodeRef = (v: unknown): string => str(v).replace(/^node:/i, '').trim();
const utf8Len = (s: string): number => new TextEncoder().encode(s).length;

/** Returns `true` when `v` is one of the four canonical `AgentPermissionPolicy` wire IDs. */
export const isPermissionPolicyId = (v: unknown): v is AgentPermissionPolicyId =>
  typeof v === 'string' && PERMISSION_POLICY_SET.has(v);

const cleanWs = (raw: string | null | undefined): string => {
  const t = str(raw);
  if (!t.startsWith('/') || utf8Len(t) > MAX_RULE_CMD_BYTES || CTRL_RE.test(t) || t.includes('[REDACTED')) return '';
  const out: string[] = [];
  for (const seg of t.split('/')) {
    if (!seg || seg === '.') continue;
    if (seg === '..') {
      if (!out.length) return '';
      out.pop();
    } else {
      out.push(seg);
    }
  }
  return out.length ? `/${out.join('/')}` : '';
};

const cleanCh = (raw: string | null | undefined): string => {
  const t = str(raw).replace(/^#+/, '').trim().toLowerCase();
  return t && utf8Len(t) <= 128 && !CTRL_RE.test(t) ? t : '';
};

const cleanScopeId = (raw: string | null | undefined): string => {
  const t = stripNodeRef(raw);
  return t && utf8Len(t) <= 256 && !CTRL_RE.test(t) ? t : '';
};

const cmdOf = (p: PermissionScopePrompt): string => (p.rawCommand ?? p.command).trim();

/** Matches `classify_shell_permission` (all known shell tools + `acp_tool`, `tool === cmd`, `Run <cmd>`). */
export const isShellPrompt = (p: PermissionScopePrompt): boolean => {
  const t = str(p.tool);
  const tl = t.toLowerCase();
  if (isShellToolName(tl) || tl === 'acp_tool') return true;
  const cmd = cmdOf(p);
  return Boolean(cmd && (t === cmd || (t.startsWith('Run ') && t.slice(4).trim() === cmd)));
};

const shellPrefixOf = (p: PermissionScopePrompt): string => {
  if (!isShellPrompt(p)) return '';
  const tok = cmdOf(p).split(/\s+/, 1)[0] ?? '';
  return SIMPLE_PREFIX_RE.test(tok) && !tok.includes('..') && !tok.includes('[REDACTED') ? tok : '';
};

const wsLabel = (ws: string): string => {
  const seg = ws.split('/').filter(Boolean).pop() || ws;
  return escapeApprovalText(seg);
};

/** Computes the 3 flat `What / Where / When` option rows for a permission prompt. */
export function buildPermissionScopeOptions(p: PermissionScopePrompt): {
  readonly what: readonly PermissionScopeOption<PermissionWhatKey>[];
  readonly where: readonly PermissionScopeOption<PermissionWhereKey>[];
  readonly when: readonly PermissionScopeOption<PermissionWhenKey>[];
} {
  const pfx = shellPrefixOf(p);
  const what: PermissionScopeOption<PermissionWhatKey>[] = [
    { key: 'exact', label: isShellPrompt(p) ? 'this cmd' : 'this tool' },
    ...(pfx
      ? [{ key: 'prefix' as const, label: `${escapeApprovalText(pfx)} *`, title: 'Single read-only or in-workspace commands only' }]
      : []),
    { key: 'read', label: 'read' },
    { key: 'two_way', label: 'two-way' },
    { key: 'all', label: 'all' },
  ];
  const ws = cleanWs(p.workspace);
  const ch = cleanCh(p.channel);
  const th = cleanScopeId(p.threadId);
  const sid = cleanScopeId(p.sessionId);
  const where: PermissionScopeOption<PermissionWhereKey>[] = [
    ...(ws ? [{ key: 'workspace' as const, label: wsLabel(ws), title: ws }] : []),
    ...(ch ? [{ key: 'channel' as const, label: `#${escapeApprovalText(ch)}` }] : []),
    ...(th ? [{ key: 'thread' as const, label: 'this thread' }] : []),
    { key: 'everywhere', label: 'everywhere' },
  ];
  const when: PermissionScopeOption<PermissionWhenKey>[] = [
    { key: 'once', label: 'once' },
    { key: '1h', label: '1h' },
    ...(sid ? [{ key: 'session' as const, label: 'session' }] : []),
    { key: 'always', label: 'always' },
  ];
  return { what, where, when };
}

/** Builds a validated durable `PermissionRule` when `sel.when !== 'once'`, or `null` for `once`. */
export function buildPermissionRule(
  p: PermissionScopePrompt,
  sel: PermissionScopeSelection,
  nowMs: number,
  clientOpId: string,
  createdBy = 'human:owner',
): { readonly ok: true; readonly rule: PermissionRule | null } | { readonly ok: false; readonly error: string } {
  if (sel.when === 'once') return { ok: true, rule: null };
  let what: PermissionActionMatcher;
  if (sel.what === 'exact') {
    if (isShellPrompt(p)) {
      const cmd = cmdOf(p);
      if (!cmd || utf8Len(cmd) > MAX_RULE_CMD_BYTES || cmd.includes('[REDACTED')) {
        return { ok: false, error: 'Cannot save an exact rule for a missing, redacted, or oversized command; pick a broader scope or allow once.' };
      }
      what = { kind: 'shell_exact', value: cmd };
    } else {
      const tool = str(p.tool);
      if (!tool || utf8Len(tool) > 256 || CTRL_RE.test(tool)) {
        return { ok: false, error: 'Cannot save a tool rule without a valid tool name.' };
      }
      what = { kind: 'tool', value: tool };
    }
  } else if (sel.what === 'prefix') {
    const pfx = shellPrefixOf(p);
    if (!pfx) return { ok: false, error: 'Cannot derive a safe command prefix for this request.' };
    what = { kind: 'shell_prefix', value: pfx };
  } else if (sel.what === 'read') {
    what = { kind: 'class', value: 'read' };
  } else if (sel.what === 'two_way') {
    what = { kind: 'class', value: 'two_way' };
  } else {
    what = { kind: 'any' };
  }

  const where: PermissionScopeMatcher[] = [];
  if (sel.where === 'workspace') {
    const ws = cleanWs(p.workspace);
    if (!ws) return { ok: false, error: 'Workspace path is unavailable for this rule.' };
    where.push({ kind: 'workspace', value: ws });
  } else if (sel.where === 'channel') {
    const ch = cleanCh(p.channel);
    if (!ch) return { ok: false, error: 'Channel scope is unavailable for this rule.' };
    where.push({ kind: 'channel', value: ch });
  } else if (sel.where === 'thread') {
    const th = cleanScopeId(p.threadId);
    if (!th) return { ok: false, error: 'Thread scope is unavailable for this rule.' };
    where.push({ kind: 'thread', value: th });
  }

  let when: PermissionRuleLifetime;
  if (sel.when === '1h') {
    when = { kind: 'until', value: Math.trunc(nowMs) + ONE_HOUR_MS };
  } else if (sel.when === 'session') {
    const sid = cleanScopeId(p.sessionId);
    if (!sid) return { ok: false, error: 'Session scope is unavailable for this rule.' };
    when = { kind: 'session', value: sid };
  } else {
    when = { kind: 'always' };
  }

  const slug = clientOpId.replace(/[^A-Za-z0-9._:-]/g, '').slice(0, 96) || Math.trunc(nowMs).toString(36);
  return {
    ok: true,
    rule: {
      id: `rule-${slug}`,
      effect: 'allow',
      what: [what],
      where,
      when,
      created_at_ms: Math.trunc(nowMs),
      created_by: createdBy,
    },
  };
}

const kvSig = (x: unknown): string =>
  isRec(x) ? `${str(x['kind'])}:${JSON.stringify(x['value'] ?? null)}` : JSON.stringify(x);
const listSig = (x: unknown): string => (Array.isArray(x) ? x.map(kvSig).join(',') : '');
const ruleSig = (r: Rec): string => {
  const w = isRec(r['when']) ? r['when'] : {};
  const wk = w['kind'] === 'until' ? 'until' : kvSig(w);
  return `${str(r['effect'])}|${listSig(r['what'])}|${listSig(r['where'])}|${wk}`;
};

const isExpiredRule = (r: Rec, nowMs: number): boolean => {
  const w = isRec(r['when']) ? r['when'] : null;
  return w?.['kind'] === 'until' && isFin(w['value']) && nowMs >= w['value'];
};

const unwrapReadNode = (result: unknown): Rec | null => {
  const wrap = isRec(result) && isRec(result['Node']) ? result['Node'] : null;
  return wrap && isRec(wrap['node']) ? wrap['node'] : wrap;
};

/**
 * Validates the current `policy:tool_access.rules` read response, dedups/appends
 * `rule` (evicting expired `until` rules when exceeding `MAX_PERMISSION_RULES`),
 * and returns the CAS `NodeVersion` precondition + `PutNode` op.
 */
export function preparePermissionRuleCommit(input: PermissionRuleCommitInput): PermissionRuleCommitResult {
  if (!input.principal.startsWith('human:')) {
    return { ok: false, status: 403, code: 'E_FORBIDDEN', error: 'Only a human principal may save permission rules.' };
  }
  const rawNr = unwrapReadNode(input.readData['result']);
  const expected = input.node ? input.node.version : (isFin(rawNr?.['version']) ? rawNr['version'] : 0);
  let defaultPolicy: AgentPermissionPolicyId | undefined;
  let existing: Rec[] = [];
  if (input.node) {
    const pb = input.node.body;
    const dp = pb['default_policy'];
    if (
      input.readData['body_truncated'] === true
      || pb['body_truncated'] === true
      || pb['schema_version'] !== PERMISSION_RULES_SCHEMA_VERSION
      || !Array.isArray(pb['rules'])
      || !pb['rules'].every(isRec)
      || (dp !== undefined && dp !== null && !isPermissionPolicyId(dp))
    ) {
      return { ok: false, status: 409, code: 'E_INVALID_POLICY', error: 'Saved permission rules node is malformed; cannot append rule.' };
    }
    if (isPermissionPolicyId(dp)) defaultPolicy = dp;
    existing = pb['rules'].slice();
  }
  const saved: PermissionRule = { ...input.rule, created_by: input.principal };
  const savedSig = ruleSig(saved as unknown as Rec);
  const idx = existing.findIndex((r) => r['id'] === saved.id || ruleSig(r) === savedSig);
  let rules = existing.slice();
  if (idx >= 0) rules[idx] = saved as unknown as Rec;
  else rules.push(saved as unknown as Rec);
  if (rules.length > MAX_PERMISSION_RULES) {
    rules = rules.filter((r) => !isExpiredRule(r, input.nowMs));
    if (rules.length > MAX_PERMISSION_RULES) {
      return {
        ok: false,
        status: 400,
        code: 'E_LIMIT',
        error: `Permission rule limit (${MAX_PERMISSION_RULES}) reached; revoke an existing rule first.`,
      };
    }
  }
  const nextDoc: Record<string, unknown> = {
    schema_version: PERMISSION_RULES_SCHEMA_VERSION,
    ...(defaultPolicy ? { default_policy: defaultPolicy } : {}),
    rules,
  };
  return {
    ok: true,
    precondition: { NodeVersion: { id: PERMISSION_RULES_NODE_ID, expected } },
    op: { PutNode: { id: PERMISSION_RULES_NODE_ID, tags: [...PERMISSION_RULES_TAGS], body: nextDoc } },
  };
}

function fmtPermRemaining(remMs: number): string {
  const s = Math.max(1, Math.ceil(remMs / 1000));
  if (s < 60) return `${s}s left`;
  const m = Math.ceil(s / 60);
  if (m < 60) return `${m}m left`;
  const h = Math.floor(m / 60);
  const rm = m % 60;
  if (h < 48) return rm ? `${h}h ${rm}m left` : `${h}h left`;
  return `${Math.ceil(h / 24)}d left`;
}

/** Formats a saved `PermissionRule` into calm flat `What · Where · When` labels. */
export function formatPermissionRuleRow(
  rule: SavedPermissionRule,
  nowMs: number,
): {
  readonly what: string;
  readonly where: string;
  readonly when: string;
  readonly expired: boolean;
  readonly summary: string;
  readonly title: string;
} {
  const whatParts = rule.what.length === 0
    ? ['all']
    : rule.what.map((m) => {
        const k = String(m['kind'] ?? '');
        const v = String(m['value'] ?? '');
        if (k === 'any') return 'all';
        if (k === 'class') return v === 'two_way' ? 'two-way' : (v === 'one_way' ? 'one-way' : 'read');
        if (k === 'shell_prefix') return `${v} *`;
        return v || k;
      });
  const what = `${rule.effect === 'deny' ? 'deny ' : ''}${whatParts.join(', ')}`;
  const whereTitles: string[] = [];
  const whereParts = rule.where.length === 0
    ? ['everywhere']
    : rule.where.map((s) => {
        const k = String(s['kind'] ?? '');
        const v = String(s['value'] ?? '');
        if (k === 'workspace') {
          whereTitles.push(v);
          return v.split('/').filter(Boolean).pop() || v;
        }
        if (k === 'path_prefix') {
          whereTitles.push(v);
          return v;
        }
        if (k === 'channel') return `#${v.replace(/^#+/, '')}`;
        if (k === 'thread') {
          whereTitles.push(v);
          return `thread ${v.slice(0, 12)}`;
        }
        return v || k;
      });
  const where = whereParts.join(' + ');
  const wk = String(rule.when['kind'] ?? '');
  let when = 'always';
  let expired = false;
  if (wk === 'session') {
    when = 'session';
  } else if (wk === 'until') {
    const exp = isFin(rule.when['value']) ? rule.when['value'] : 0;
    if (nowMs >= exp) {
      expired = true;
      when = 'expired';
    } else {
      when = fmtPermRemaining(exp - nowMs);
    }
  }
  const summary = `${what} · ${where} · ${when}`;
  return { what, where, when, expired, summary, title: whereTitles.length ? `${summary} (${whereTitles.join(', ')})` : summary };
}

/** Strictly parses a `/api/v1/read` `Node` response for `policy:tool_access.rules`. */
export function parsePermissionRulesNode(result: unknown, bodyTruncated = false): PermissionRulesSnapshot {
  const nr = unwrapReadNode(result);
  if (!nr || typeof nr['id'] !== 'string') return { version: 0, defaultPolicy: null, rules: [] };
  const version = isFin(nr['version']) ? nr['version'] : 0;
  if (nr['deleted'] === true) return { version, defaultPolicy: null, rules: [] };
  const body = nr['body'];
  if (bodyTruncated || (isRec(body) && body['body_truncated'] === true)) {
    throw new Error('Saved permission rules node is truncated.');
  }
  if (!isRec(body) || body['schema_version'] !== PERMISSION_RULES_SCHEMA_VERSION || !Array.isArray(body['rules'])) {
    throw new Error('Saved permission rules node is malformed.');
  }
  const dp = body['default_policy'];
  if (dp !== undefined && dp !== null && !isPermissionPolicyId(dp)) {
    throw new Error('Saved permission rules node has an unknown default policy.');
  }
  const rules: SavedPermissionRule[] = [];
  for (const r of body['rules']) {
    if (
      !isRec(r)
      || typeof r['id'] !== 'string'
      || (r['effect'] !== 'allow' && r['effect'] !== 'deny')
      || !Array.isArray(r['what'])
      || !Array.isArray(r['where'])
      || !isRec(r['when'])
    ) {
      throw new Error('Saved permission rules node contains a malformed rule.');
    }
    rules.push(r as unknown as SavedPermissionRule);
  }
  return { version, defaultPolicy: isPermissionPolicyId(dp) ? dp : null, rules };
}

/** Wraps a minimal Direct-Store `{ readNode, commit }` adapter into a {@link PermissionRulesApi}. */
export function createPermissionRulesApi(io: PermissionRulesStoreIo): PermissionRulesApi {
  return {
    async load(signal) {
      const { result, bodyTruncated } = await io.readNode(PERMISSION_RULES_NODE_ID, signal);
      return parsePermissionRulesNode(result, Boolean(bodyTruncated));
    },
    async save(expectedVersion, next, signal) {
      const body: Record<string, unknown> = {
        schema_version: PERMISSION_RULES_SCHEMA_VERSION,
        ...(next.defaultPolicy ? { default_policy: next.defaultPolicy } : {}),
        rules: next.rules,
      };
      const res = await io.commit(
        {
          preconditions: [{ NodeVersion: { id: PERMISSION_RULES_NODE_ID, expected: expectedVersion } }],
          ops: [{ PutNode: { id: PERMISSION_RULES_NODE_ID, tags: [...PERMISSION_RULES_TAGS], body } }],
        },
        signal,
      );
      if (res.ok) return { ok: true, version: expectedVersion + 1 };
      const code = isRec(res.data) && typeof res.data['code'] === 'string' ? res.data['code'] : '';
      const error = isRec(res.data) && typeof res.data['error'] === 'string' && res.data['error'].trim()
        ? res.data['error'].trim()
        : `Could not update permission rules (${res.status}).`;
      return { ok: false, conflict: res.status === 409 && code === 'E_CAS_CONFLICT', error };
    },
  };
}
