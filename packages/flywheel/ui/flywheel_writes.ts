// Lazy Flywheel changes that only touch the Store, committed by the signed-in human. They mirror
// `packages/flywheel/src/{triage,health_findings,control}.rs`: the lead can't make them on a human's
// behalf, because its Store session may only write as `agent:lead`.

type Rec = Record<string, unknown>;

export interface FwWriteNode {
  readonly id: string;
  readonly tags: readonly string[];
  readonly body: Rec;
  readonly version: number;
}

export interface FwWriteIo {
  readonly principal: string;
  readonly nowMs: number;
  readonly clientOpId: string;
  /** Resolves `null` for a missing node; throws {@link FwWriteError} when the read fails. */
  readNode(id: string): Promise<FwWriteNode | null>;
  queryNodes(tags: readonly string[]): Promise<readonly FwWriteNode[]>;
  /** `opSuffix` tells apart the commits of an action that makes several. */
  commit(preconditions: readonly Rec[], ops: readonly Rec[], opSuffix?: string): Promise<FwWriteResult>;
}

export interface FwWriteResult {
  readonly status: number;
  readonly data: Rec;
}

export class FwWriteError extends Error {
  readonly status: number;
  readonly data: Rec;
  constructor(status: number, code: string, message: string, data: Rec = {}) {
    super(message);
    this.status = status;
    this.data = { ok: false, code, error: message, ...data };
  }
}

const DAY_MS = 86_400_000;
const INTAKE_PENDING = 'awaiting executor intake to create a linked task';
const isRec = (v: unknown): v is Rec => typeof v === 'object' && v !== null && !Array.isArray(v);
const str = (v: unknown): string => (typeof v === 'string' ? v.trim() : '');
const int = (v: unknown): number => (typeof v === 'number' && Number.isFinite(v) ? v : 0);
const list = (v: unknown): unknown[] => (Array.isArray(v) ? v : []);
const bad = (m: string): FwWriteError => new FwWriteError(400, 'E_INVALID_PARAMS', m);
const conflict = (m: string): FwWriteError => new FwWriteError(409, 'E_CONFLICT', m);
const nodeVersion = (id: string, expected: number): Rec => ({ NodeVersion: { id, expected } });
const emit = (kind: string, target: string, payload: Rec): Rec => ({ EmitEvent: { kind, target, payload } });

async function sha256Hex(text: string): Promise<string> {
  const subtle = globalThis.crypto?.subtle;
  if (!subtle) throw new FwWriteError(400, 'E_INSECURE_CONTEXT', 'This change needs a secure (https or localhost) connection.');
  const digest = await subtle.digest('SHA-256', new TextEncoder().encode(text));
  return [...new Uint8Array(digest)].map((b) => b.toString(16).padStart(2, '0')).join('');
}

/** `true` for a full `FlywheelBinding`, the shape the server writes and reads back. */
const isFullBinding = (body: Rec): boolean => isRec(body['triage_state']) && str(body['revision_fingerprint']) !== '';

const phaseOf = (b: Rec): string => str(b['execution_phase']) || 'awaiting_triage';
const isTerminal = (b: Rec): boolean => phaseOf(b) === 'landed' || phaseOf(b) === 'cancelled';
const stateOf = (b: Rec): string => (isRec(b['triage_state']) ? str(b['triage_state']['state']) : '') || 'pending';

/** Mirrors `FlywheelBinding::normalize_intake_state` and `node_tags`. */
function bindingPut(id: string, body: Rec): Rec {
  const meta: Rec = { ...(isRec(body['metadata']) ? body['metadata'] : {}) };
  const ts = body['triage_state'] as Rec;
  const state = stateOf(body);
  const phase = phaseOf(body);
  if (!str(body['execution_id'])) delete body['execution_id'];
  const queued = state === 'accepted' && !isTerminal(body) && !body['execution_id'];
  if (queued) body['intake_error'] = str(body['intake_error']) || str(meta['intake_error']) || INTAKE_PENDING;
  else {
    delete body['intake_error'];
    delete meta['intake_error'];
  }
  if (state === 'deferred' && !isTerminal(body) && int(ts['until_ms']) > 0) body['snoozed_until_ms'] = ts['until_ms'];
  else delete body['snoozed_until_ms'];
  // Display fields from an older app version would contradict `triage_state`.
  for (const k of ['status', 'verdict', 'deferred_until_ms', 'until_ms']) delete body[k];
  body['metadata'] = meta;
  const triage = isTerminal(body) && (state === 'pending' || state === 'deferred' || (state === 'accepted' && !body['execution_id']))
    ? 'resolved'
    : queued ? 'queued_for_intake' : state;
  const exec = str(body['executor_name']);
  return {
    PutNode: {
      id,
      tags: [
        'flywheel_binding',
        `source:${str(body['source_name'])}`,
        `triage:${triage}`,
        `phase:${phase}`,
        ...(exec ? [`executor:${exec}`] : []),
        ...(body['pending_oss_commit'] === true ? ['pending_oss_commit'] : []),
      ],
      body,
    },
  };
}

/** Closes the open questions Flywheel asked about `bindingId`, which this triage answers. */
async function closeDecisions(io: FwWriteIo, bindingId: string, reason: string): Promise<{ pre: Rec[]; ops: Rec[] }> {
  const pre: Rec[] = [];
  const ops: Rec[] = [];
  const tag = `fw_target:${(await sha256Hex(bindingId)).slice(0, 16)}`;
  for (const n of await io.queryNodes([tag, 'inbox', 'decision:v1', 'status:pending'])) {
    const prev = str(n.body['decision_status']).toLowerCase();
    if (n.body['target_ref'] !== bindingId || str(n.body['status']) !== 'pending' || (prev !== 'open' && prev !== 'clarifying')) continue;
    pre.push(nodeVersion(n.id, n.version));
    ops.push(
      {
        PutNode: {
          id: n.id,
          tags: [...n.tags.filter((t) => !t.startsWith('status:') && !t.startsWith('attention:')), 'status:cancelled'],
          body: { ...n.body, status: 'cancelled', decision_status: 'cancelled', close_reason: reason, closed_at_ms: io.nowMs, closed_by: io.principal },
        },
      },
      emit('decision.closed', n.id, {
        node_id: n.id, request_id: n.id, status: 'cancelled', prev_decision_status: prev, decision_status: 'cancelled',
        close_reason: reason, actor: io.principal, at_ms: io.nowMs, handles: [`node:${n.id}`],
      }),
    );
  }
  return { pre, ops };
}

/** Applies a validated triage action to a copy of `src`; `null` when it is already in that state. */
function applyTriage(io: FwWriteIo, src: Rec, action: string, q: Rec): Rec | null {
  const b: Rec = { ...src, metadata: { ...(isRec(src['metadata']) ? src['metadata'] : {}) } };
  const meta = b['metadata'] as Rec;
  const rev = str(b['revision_fingerprint']);
  const reason = str(q['reason']);
  const why = reason ? { reason } : {};
  const prio = q['priority'];
  let untilMs: number | undefined;
  if (prio !== undefined && (action !== 'accept' || !Number.isInteger(prio) || int(prio) < 0 || int(prio) > 4)) {
    throw bad('priority must be 0 to 4, and only applies when accepting.');
  }
  if (action === 'accept') {
    const ts = b['triage_state'] as Rec;
    if (isTerminal(b) && (stateOf(b) === 'pending' || stateOf(b) === 'deferred')) throw conflict(`This finding is already ${phaseOf(b)}.`);
    if (stateOf(b) === 'accepted' && ts['accepted_revision'] === rev && !meta['missing_execution_id'] && (prio === undefined || b['priority'] === prio)) return null;
    if (prio !== undefined) b['priority'] = meta['priority'] = prio;
    if (phaseOf(b) === 'cancelled') {
      b['execution_phase'] = 'awaiting_triage';
      delete b['last_reported_phase'];
      delete b['execution_id'];
    }
    delete meta['missing_execution_id'];
    delete b['intake_error'];
    b['triage_state'] = { state: 'accepted', accepted_by: io.principal, accepted_at: io.nowMs, accepted_revision: rev };
  } else if (action === 'reject') {
    b['triage_state'] = { state: 'rejected', rejected_by: io.principal, rejected_at: io.nowMs, rejected_revision: rev, ...why };
    if (!isTerminal(b)) b['execution_phase'] = 'cancelled';
  } else if (action === 'defer') {
    const raw = q['until_ms'] ?? q['snoozed_until_ms'];
    if (raw !== undefined && raw !== null) {
      untilMs = int(raw);
      if (untilMs <= 0 || untilMs > io.nowMs + 365 * DAY_MS) throw bad('The snooze must end within the next year.');
    }
    b['triage_state'] = {
      state: 'deferred', deferred_by: io.principal, deferred_at: io.nowMs, deferred_revision: rev,
      ...(untilMs !== undefined ? { until_ms: untilMs } : {}), ...why,
    };
  } else if (action === 'reopen') {
    if (stateOf(b) === 'pending' && !isTerminal(b)) return null;
    const autoResolved = meta['health_resolved'] === true || meta['feature_map_resolved'] === true;
    if (phaseOf(b) === 'landed' && !autoResolved) throw conflict('This finding has already landed and can\'t be reopened.');
    if (stateOf(b) === 'accepted' && str(b['execution_id'])) {
      throw conflict(`Work on this finding has started (${str(b['execution_id'])}). Cancel that first, then reopen.`);
    }
    b['triage_state'] = { state: 'pending', ...(reason ? { re_triage_reason: reason } : {}) };
    b['execution_phase'] = 'awaiting_triage';
    b['landed_reported'] = false;
    for (const k of ['execution_id', 'execution_url', 'intake_error', 'last_reported_phase']) delete b[k];
    for (const k of ['health_resolved', 'feature_map_resolved', 'auto_resolve_reason', 'resolved_at_ms', 'resolved_rev', 'resolved_by_trigger', 'intake_error', 'missing_execution_id']) delete meta[k];
  } else throw bad(`Unknown triage action '${action}'.`);
  const exec = str(b['executor_name']);
  const note = str(q['note']) || reason;
  b['triage_audit'] = [...list(b['triage_audit']), {
    action, actor: io.principal, at_ms: io.nowMs, revision: rev,
    ...(exec && action !== 'reopen' ? { executor: exec } : {}), ...(note ? { note } : {}), ...(untilMs !== undefined ? { until_ms: untilMs } : {}),
  }];
  b['updated_at_ms'] = io.nowMs;
  return b;
}

const unchanged = (): FwWriteResult => ({ status: 200, data: { ok: true, head_seq: 0, changed: false } });

const triageEvent = (io: FwWriteIo, id: string, action: string, b: Rec, q: Rec, extra: Rec = {}): Rec =>
  emit('trace.flywheel_triage', id, {
    action, door: 'two_way', actor: io.principal, source_name: b['source_name'], source_item_id: b['source_item_id'],
    revision_fingerprint: b['revision_fingerprint'], executor: b['executor_name'] ?? null, priority: b['priority'] ?? null,
    reason: str(q['reason']) || null, op_id: io.clientOpId, ...extra,
  });

/** Accepts, defers, rejects or reopens a full binding. */
export async function writeTriage(io: FwWriteIo, node: FwWriteNode, action: string, q: Rec): Promise<FwWriteResult> {
  const rev = str(node.body['revision_fingerprint']);
  const expected = str(q['expected_revision']);
  if (!expected && (action === 'accept' || action === 'reopen')) throw bad(`To ${action} a finding, say which revision you reviewed.`);
  if (expected && expected !== rev) {
    throw new FwWriteError(409, 'E_CONFLICT', `Revision mismatch [current_revision=${rev}]`, { current_revision: rev });
  }
  const next = applyTriage(io, node.body, action, q);
  if (!next) return unchanged();
  const closed = await closeDecisions(io, node.id, action === 'reopen' ? 'superseded by reopened triage binding' : `triage binding ${{ accept: 'accepted', reject: 'rejected', defer: 'deferred' }[action] ?? action}`);
  return io.commit(
    [nodeVersion(node.id, node.version), ...closed.pre],
    [bindingPut(node.id, next), triageEvent(io, node.id, action, next, q), ...closed.ops],
  );
}

const SEVERITY: Readonly<Record<string, number>> = { info: 1, warning: 2, error: 3 };

function pathLabel(path: string): string {
  if (path === 'store.db' || path.endsWith('/store.db')) return 'Store';
  if (!path.startsWith('store.db:')) return path;
  const scope = path.slice(9).trim();
  if (scope === 'models+usage_events') return 'Store · models & usage';
  if (scope === 'tasks+usage_events') return 'Store · tasks & usage';
  return scope ? `Store · ${scope.replaceAll('+', ' & ').replaceAll('_', ' ')}` : 'Store';
}

/** Mirrors `build_findings_source_item`, so a later health run finds the same binding again. */
async function findingsBinding(io: FwWriteIo, snapId: string, snap: Rec, gate: string, vs: readonly Rec[], fps: readonly string[]): Promise<Rec> {
  const suite = str(snap['suite_id']);
  const first = vs[0]!;
  const occ = Math.max(1, ...vs.map((v) => int(v['occurrence'])));
  const sev = vs.map((v) => str(v['severity'])).reduce((a, s) => ((SEVERITY[s] ?? 0) >= (SEVERITY[a] ?? 0) ? s : a));
  const hash = (await sha256Hex(['flywheel_health_findings:v1', suite, gate, ...fps].join('\0'))).slice(0, 16);
  const source = `health:${suite}`;
  const itemId = `${suite}:finding:${hash}:occ-${occ}`;
  const rule = gate || 'finding';
  const paths = [...new Set(vs.map((v) => str(v['path'])).filter(Boolean))].sort();
  const loc = pathLabel(str(first['path']));
  const line = typeof first['line'] === 'number' ? first['line'] : null;
  const inStore = paths.every((p) => p.includes('.db:'));
  const span = paths.length === 0 ? '' : ` ${paths.length === 1 ? 'in 1' : `across ${paths.length}`} ${inStore ? 'source' : 'file'}${paths.length === 1 ? '' : 's'}`;
  const title = vs.length === 1
    ? `[health:${suite}/${rule}] ${str(first['summary'])}${loc ? ` (${loc}${line !== null ? `:${line}` : ''})` : ''}`
    : `[health:${suite}/${rule}] ${vs.length} error findings${span}: ${str(first['summary'])}`;
  const bullets = vs.slice(0, 32).flatMap((v) => {
    const p = str(v['path']);
    const at = p ? ` \`${p}${typeof v['line'] === 'number' ? `:${v['line']}` : ''}\` —` : '';
    return [`-${at} ${str(v['summary'])} (\`${v['fingerprint'] as string}\`)`, ...(str(v['detail']) ? [`  Detail: ${str(v['detail'])}`] : [])];
  });
  const body = `Suite: \`${suite}\` (${str(snap['kind'])})\nGate: \`${rule}\`\nSeverity: \`${sev}\`\nFindings: \`${vs.length}\` (occurrence #${occ})\n\n${bullets.join('\n')}`;
  const rev = (await sha256Hex(['health_findings_rev:v1', itemId, title, body].join('\0'))).slice(0, 24);
  const priority = 4 - (SEVERITY[sev] ?? 2);
  return {
    binding_id: `flywheel_binding:${(await sha256Hex(`${source}\n${itemId}`)).slice(0, 24)}`,
    source_name: source,
    source_item_id: itemId,
    dedup_key: `health:${suite}:finding:${hash}`,
    item_kind: { custom: 'health_finding' },
    author: source,
    trusted_author: true,
    title,
    body,
    labels: ['health', `suite:${suite}`, `gate:${rule}`, `severity:${sev}`],
    ...(paths.length ? { file_scopes: paths.slice(0, 32) } : {}),
    priority,
    revision_fingerprint: `sha256:${rev}`,
    ...(str(snap['last_revision']) ? { head_sha: snap['last_revision'] } : {}),
    snapshot_id: snapId,
    triage_state: { state: 'pending' },
    execution_phase: 'awaiting_triage',
    progress_comment_key: `fw-progress:${source}:${itemId}`,
    landed_reported: false,
    pending_oss_commit: false,
    metadata: {
      health_suite_id: suite, health_kind: str(snap['kind']), gate_id: rule, rule_id: rule, finding_count: vs.length,
      fingerprint: first['fingerprint'], fingerprints: [...fps], occurrence: occ, severity: sev, path: str(first['path']),
      detail: vs.length === 1 && str(first['detail']) ? str(first['detail']) : null, line, materialized_from_findings: true,
    },
    created_at_ms: io.nowMs,
    updated_at_ms: io.nowMs,
  };
}

/** Accepts, defers or rejects open health findings, creating the binding they don't have yet. */
export async function writeHealthFindings(io: FwWriteIo, q: Rec, isExternal: (body: Rec) => boolean): Promise<FwWriteResult | 'external'> {
  const suite = str(q['suite_id']);
  const action = str(q['action']);
  const fps = [...new Set(list(q['fingerprints']).map(str).filter(Boolean))].sort();
  if (!suite || fps.length === 0 || fps.length > 256) throw bad('Choose between 1 and 256 findings from one health check.');
  if (action !== 'accept' && action !== 'defer' && action !== 'reject') throw bad(`Unknown action '${action}' for a health finding.`);
  if (str(q['executor'])) return 'external';
  const until = q['until_ms'];
  if (until !== undefined && (action !== 'defer' || int(until) <= io.nowMs)) throw bad('The snooze must end in the future, and only applies when deferring.');
  const snapId = `flywheel_health_snapshot:${suite}`;
  const snap = await io.readNode(snapId);
  if (!snap || !snap.tags.includes('flywheel_health_snapshot')) throw new FwWriteError(404, 'E_NOT_FOUND', `No results found for health check '${suite}'.`);
  if (typeof q['expected_version'] === 'number' && q['expected_version'] !== snap.version) throw conflict('This health check has newer results. Refresh and try again.');
  const wantGate = str(q['gate_id']).toLowerCase();
  const open = list(snap.body['open_violations']).filter(isRec);
  const matched = fps.map((fp) => {
    const v = open.find((o) => o['fingerprint'] === fp && (!wantGate || str(o['gate_id']).toLowerCase() === wantGate));
    if (!v) throw new FwWriteError(404, 'E_NOT_FOUND', 'That finding is no longer open. Refresh to see the current ones.');
    return v;
  });
  const gates = new Set(matched.map((v) => str(v['gate_id'])).filter(Boolean));
  const gate = gates.size === 1 ? [...gates][0]! : gates.size === 0 ? wantGate : '';

  const coversExactly = (b: Rec, id: string): boolean => {
    const openFps = new Set(open.map((v) => v['fingerprint']));
    const covered = new Set<unknown>(open.filter((v) => str(v['binding_id']) === id).map((v) => v['fingerprint']));
    for (const fp of list(isRec(b['metadata']) ? b['metadata']['fingerprints'] : null)) if (openFps.has(fp)) covered.add(fp);
    return covered.size === fps.length && fps.every((fp) => covered.has(fp));
  };
  const isTombstone = (b: Rec): boolean => isTerminal(b) && isRec(b['metadata']) && str(b['metadata']['deduped_into']) !== '';
  const linked = new Set(matched.map((v) => str(v['binding_id'])).filter(Boolean));
  const allShareOne = linked.size === 1 && matched.every((v) => str(v['binding_id']));
  let existing: FwWriteNode | null = null;
  for (const id of linked) {
    const n = await io.readNode(id);
    if (!n || !isFullBinding(n.body)) continue;
    if (allShareOne && coversExactly(n.body, id)) existing = n;
    else if (!isTerminal(n.body) && stateOf(n.body) !== 'rejected' && !(isRec(n.body['metadata']) && n.body['metadata']['health_resolved'] === true)) {
      throw conflict('Some of these findings are already being handled together with others. Open that item to triage it.');
    }
  }
  const fresh = await findingsBinding(io, snapId, snap.body, gate, matched, fps);
  const freshId = fresh['binding_id'] as string;
  let replaces = 0;
  if (!existing || isTombstone(existing.body)) {
    const same = await io.readNode(freshId);
    if (same && !isTombstone(same.body)) existing = same;
    else {
      const live = (await io.queryNodes(['flywheel_binding', `source:${str(fresh['source_name'])}`]))
        .filter((n) => isFullBinding(n.body) && !isTerminal(n.body) && stateOf(n.body) !== 'rejected');
      existing = live.find((n) => n.body['dedup_key'] === fresh['dedup_key'])
        ?? live.find((n) => gate !== '' && n.body['dedup_key'] === `health:${suite}:rule:${gate}` && coversExactly(n.body, n.id))
        ?? null;
      replaces = same?.version ?? 0;
    }
  }
  const src = existing?.body ?? fresh;
  if (isExternal(src)) return 'external';
  if (existing && phaseOf(src) === 'landed' && (src['metadata'] as Rec | undefined)?.['health_resolved'] !== true) throw conflict('This finding has already landed.');
  const id = existing?.id ?? freshId;
  const isLinked = matched.every((v) => v['binding_id'] === id);
  // Accepting again is only a no-op when every finding already points at this binding.
  const next = applyTriage(io, src, action, q) ?? (isLinked ? null : { ...src, updated_at_ms: io.nowMs });
  if (!next) return unchanged();
  const pre = [nodeVersion(snapId, snap.version), nodeVersion(id, existing?.version ?? replaces)];
  const ops: Rec[] = [bindingPut(id, next)];
  if (!isLinked) {
    const chosen = new Set(matched);
    ops.push({
      PutNode: {
        id: snapId,
        tags: snap.tags,
        body: { ...snap.body, open_violations: list(snap.body['open_violations']).map((v) => (isRec(v) && chosen.has(v) ? { ...v, binding_id: id } : v)) },
      },
    });
  }
  ops.push(triageEvent(io, id, action, next, q, { suite_id: suite, gate_id: gate, fingerprints: fps, created: !existing, until_ms: until ?? null }));
  const closed = await closeDecisions(io, id, `health finding ${action}`);
  return io.commit([...pre, ...closed.pre], [...ops, ...closed.ops]);
}

const TRAINS = { submit: 'state:store:flywheel.merge_train.state', promote: 'state:store:flywheel.promote_train.state' } as const;

async function writeTrain(io: FwWriteIo, action: string, q: Rec): Promise<FwWriteResult> {
  const lane = str(q['lane']);
  if (lane !== 'submit' && lane !== 'promote' && lane !== 'both') throw bad('Choose which lane: submit, promote or both.');
  const reason = str(q['reason']);
  const pre: Rec[] = [];
  const ops: Rec[] = [];
  for (const l of (['submit', 'promote'] as const).filter((x) => lane === 'both' || lane === x)) {
    const node = await io.readNode(TRAINS[l]);
    const version = node?.version ?? 0;
    if (typeof q['expected_version'] === 'number' && (lane === 'both' || q['expected_version'] !== version)) throw conflict(`The ${l} lane changed. Refresh and try again.`);
    const st: Rec = { ...(node?.body ?? {}) };
    if (action === 'kick_train') {
      if (st['paused'] === true) throw new FwWriteError(409, 'lane_paused', `The ${l} lane is paused. Resume it first.`);
      if (l === 'submit') delete st['backoff_until_ms'];
      st['kick_requested_at_ms'] = Math.max(io.nowMs, int(st['kick_requested_at_ms']) + 1);
    } else {
      for (const k of ['paused', 'pause_reason', 'paused_by', 'paused_at_ms']) delete st[k];
      if (action === 'pause_train') Object.assign(st, { paused: true, paused_by: io.principal, paused_at_ms: io.nowMs, ...(reason ? { pause_reason: reason } : {}) });
    }
    st['control_seq'] = int(st['control_seq']) + 1;
    st['updated_at_ms'] = io.nowMs;
    pre.push(nodeVersion(TRAINS[l], version));
    ops.push({ PutNode: { id: TRAINS[l], tags: ['state', 'flywheel'], body: st } });
  }
  ops.push(emit('trace.flywheel_control', `flywheel:train:${lane}`, { action, lane, door: 'two_way', actor: io.principal, reason: reason || null, op_id: io.clientOpId }));
  return io.commit(pre, ops);
}

async function writeBreakerReset(io: FwWriteIo, q: Rec): Promise<FwWriteResult> {
  if (q['confirmed'] !== true) throw bad('Resetting the circuit breaker needs confirmation.');
  const id = 'policy:swarm.task_dispatch.pause';
  const version = (await io.readNode(id))?.version ?? 0;
  if (typeof q['expected_version'] === 'number' && q['expected_version'] !== version) throw conflict('Dispatch changed. Refresh and try again.');
  const reason = str(q['reason']);
  const at = { actor: io.principal, reason: reason || null, paused: false, reset_circuit: true };
  return io.commit([nodeVersion(id, version)], [
    {
      PutNode: {
        id,
        tags: ['kind:policy'],
        body: {
          paused: false, updated_by: io.principal, updated_at_ms: io.nowMs, resumed_by: io.principal, resumed_at_ms: io.nowMs,
          reset_circuit: true, reset_by: io.principal, ...(reason ? { reason } : {}),
        },
      },
    },
    emit('task_dispatch.resume', id, { action: 'reset_breaker', ...at, at_ms: io.nowMs }),
    emit('trace.flywheel_control', id, { action: 'reset_breaker', door: 'one_way', ...at, op_id: io.clientOpId }),
  ]);
}

const PARK_KEYS = [
  'parked', 'circuit_open', 'circuit_opened_at_ms', 'parked_stage', 'parked_reason', 'consecutive_failures',
  'submit_consecutive_failures', 'submit_next_retry_at_ms', 'canary_failures', 'next_canary_retry_at_ms',
  'last_dispatch_deferred', 'last_canary_deferred', 'dispatch_attempts', 'needs_redispatch', 'stopped',
];
const PARK_TAGS = new Set(['parked', 'circuit-open', 'stopped', 'user_stopped']);
const DONE = new Set(['done', 'archived', 'resolved', 'cancelled', 'canceled', 'landed', 'merged', 'superseded', 'wontfix', 'duplicate']);

/** Mirrors `build_unpark_task_mutation`. `ledger` is the dispatcher's own record of the task, if any. */
function unparkTask(io: FwWriteIo, n: FwWriteNode, ledger: Rec, reason: string): Rec {
  const b: Rec = { ...n.body };
  const status = (n.tags.find((t) => t.startsWith('status:'))?.slice(7) ?? str(b['status'])).toLowerCase() || 'todo';
  if (DONE.has(status) || DONE.has(str(b['status']).toLowerCase())) throw conflict(`This task is already ${status}.`);
  const hold = b['external_hold'];
  if (isRec(hold) && str(hold['target']) && str(hold['reason'])) throw conflict('This task is on hold for something outside Impromptu. Clear the hold first.');
  const parkedKind = str(b['blocked_kind']).toLowerCase() === 'parked';
  const isParked = n.tags.some((t) => PARK_TAGS.has(t.toLowerCase())) || b['parked'] === true || b['circuit_open'] === true || b['stopped'] === true
    || str(b['parked_reason']) !== '' || str(b['parked_stage']) !== '' || parkedKind || ledger['parked'] === true;
  if (!isParked) throw conflict('This task is not parked.');
  const stage = str(b['parked_stage']);
  const next = status === 'approved' || (int(b['submitted_cl']) > 0 && (!stage || stage.toLowerCase() === 'canary'))
    ? 'approved' : status === 'in_review' ? 'in_review' : 'todo';
  const last = {
    prev_status: status, parked_stage: stage || null, parked_reason: str(b['parked_reason']) || null,
    circuit_open: b['circuit_open'] === true || n.tags.includes('circuit-open'), unpark_by: io.principal, unpark_at_ms: io.nowMs, reason: reason || null,
  };
  for (const k of PARK_KEYS) delete b[k];
  if (parkedKind) {
    delete b['blocked_kind'];
    delete b['blocked_reason'];
  }
  // Both must exceed what the dispatcher last saw, or it ignores the unpark.
  const epoch = Math.max(int(b['unpark_epoch']), int(ledger['last_unpark_epoch'])) + 1;
  const reset = Math.max(io.nowMs, int(b['circuit_reset_at_ms']) + 1, int(ledger['consumed_circuit_reset_ms']) + 1);
  Object.assign(b, {
    status: next, unpark_epoch: epoch, unpark_at_ms: io.nowMs, unpark_by: io.principal, circuit_reset_at_ms: reset, last_unpark: last, updated_at_ms: io.nowMs,
  });
  return {
    PutNode: { id: n.id, tags: [...n.tags.filter((t) => !t.startsWith('status:') && !PARK_TAGS.has(t.toLowerCase())), `status:${next}`], body: b },
  };
}

async function writeUnpark(io: FwWriteIo, q: Rec): Promise<FwWriteResult> {
  const ids = [...new Set((q['action'] === 'unpark_task' ? [q['task_id']] : list(q['task_ids'])).map(str).filter(Boolean))];
  if (ids.length === 0 || ids.length > 100) throw bad('Choose between 1 and 100 tasks to unpark.');
  if (ids.length > 3 && q['confirmed'] !== true) throw bad(`Unparking ${ids.length} tasks at once needs confirmation.`);
  // The dispatcher keeps its record as the lead; older ones were kept as the Store.
  const ledgers = (await Promise.all(['agent:lead', 'store'].map((o) => io.readNode(`state:${o}:swarm.task_dispatch.state`))))
    .map((n) => (isRec(n?.body['tasks']) ? n.body['tasks'] : {}));
  const failed: FwWriteError[] = [];
  let last: FwWriteResult | null = null;
  for (const [i, id] of ids.entries()) {
    try {
      const n = await io.readNode(id);
      if (!n || !n.tags.includes('task')) throw new FwWriteError(404, 'E_NOT_FOUND', `Task '${id}' not found.`);
      if (ids.length === 1 && typeof q['expected_version'] === 'number' && q['expected_version'] !== n.version) throw conflict('This task changed. Refresh and try again.');
      const recs = ledgers.map((l) => l[id]).filter(isRec);
      const max = (k: string): number => Math.max(0, ...recs.map((r) => int(r[k])));
      const ledger = {
        parked: recs.some((r) => r['parked'] === true), last_unpark_epoch: max('last_unpark_epoch'), consumed_circuit_reset_ms: max('consumed_circuit_reset_ms'),
      };
      const r = await io.commit([nodeVersion(id, n.version)], [unparkTask(io, n, ledger, str(q['reason']))], i ? `-${i}` : '');
      if (r.status >= 300) throw new FwWriteError(r.status, str(r.data['code']) || 'E_COMMIT', str(r.data['error']) || `HTTP ${r.status}`);
      last = r;
    } catch (err: unknown) {
      if (!(err instanceof FwWriteError)) throw err;
      failed.push(err);
    }
  }
  const first = failed[0];
  if (!first) return last!;
  if (!last) throw first;
  throw new FwWriteError(409, 'E_PARTIAL', `Unparked ${ids.length - failed.length} of ${ids.length} tasks. First problem: ${first.message}`);
}

/**
 * Commits a control action, or resolves `null` for one that needs more than the Store: overriding a blocked
 * revision, re-parking, syncing dependencies, and archiving a health check (only the server knows its config).
 */
export async function writeControl(io: FwWriteIo, q: Rec): Promise<FwWriteResult | null> {
  const action = str(q['action']);
  if (str(q['reason']).length > 512) throw bad('The reason can be at most 512 characters.');
  if (action === 'pause_train' || action === 'resume_train' || action === 'kick_train') {
    return q['override_culprit_rev'] === undefined ? writeTrain(io, action, q) : null;
  }
  if (action === 'unpark_task' || action === 'unpark_all') return writeUnpark(io, q);
  return action === 'reset_breaker' && q['unpark_canary_tasks'] !== true ? writeBreakerReset(io, q) : null;
}
