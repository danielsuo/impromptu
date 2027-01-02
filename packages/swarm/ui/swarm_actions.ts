// Lazy user actions on channels, agents, and role pools: each commits as the signed-in human, or asks
// the lead and waits for its answer, and responds 2xx only when the change happened.
import type { CommandCommitTransport } from '@imp/core/commands.js';
import type { ImpClient } from '@imp/core/host/client.js';
import type { JsonObject, TransportCommitResult } from '@imp/core/state.js';
import type { SwarmVerbIo } from './brief_sources.js';
import { MAIN_CHANNEL } from './channels.js';
import {
  type StoreRawNode,
  type SwarmResolvedDirectStore,
  dsIsRec,
  dsNumOf,
  dsStrArr,
  dsStrOf,
  v1Post,
  v1QueryNodes,
  v1TableQuery,
} from './swarm_direct.js';

export const HOST_CMD_ASSIGNEE = 'agent:lead';

export const auxJson = (status: number, body: unknown): Response =>
  new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } });

/** An `agent_command` addressed to the lead. */
export interface AgentCommandSpec {
  readonly op: string;
  readonly door: 'two_way' | 'one_way';
  readonly params: Record<string, unknown>;
  readonly timeoutMs?: number;
}

const NODE_STATUS = (n: StoreRawNode | null): string => n?.tags.find((t) => t.startsWith('status:'))?.slice(7) ?? '';

/**
 * Commits an `agent_command` for the lead and waits for its outcome. Responds 2xx only when the
 * command succeeded. A command nobody claimed is withdrawn, so it can't run after the failure was shown.
 */
export async function runAgentCommand(io: SwarmVerbIo, spec: AgentCommandSpec): Promise<Response> {
  let lastCommit: { readonly resp: Response; readonly data: Record<string, unknown> } | null = null;
  const tx: CommandCommitTransport = {
    async commit(req, cs): Promise<TransportCommitResult> {
      lastCommit = await io.commit({ preconditions: req.preconditions, ops: req.ops, client_op_id: req.clientOpId }, cs);
      return lastCommit.resp.ok
        ? { ok: true, headSeq: dsNumOf(lastCommit.data['head_seq'], 0) }
        : { ok: false, kind: 'backend', message: dsStrOf(lastCommit.data['error'], `HTTP ${lastCommit.resp.status}`), sent: true };
    },
  };
  const { dispatchCommand, awaitCommandResult } = await import('@imp/core/commands.js');
  const storeId = io.storeId || 'default';
  const sent = await dispatchCommand(tx, {
    storeId,
    op: spec.op,
    door: spec.door,
    params: spec.params as JsonObject,
    clientOpId: io.clientOpId,
    assignee: HOST_CMD_ASSIGNEE,
    ...(spec.door === 'one_way' ? { approval: { approvedBy: io.principal } } : {}),
  }, io.signal);
  const lc = lastCommit as { resp: Response; data: Record<string, unknown> } | null;
  if (!sent.commit.ok) return lc ? auxJson(lc.resp.status, lc.data) : auxJson(500, { ok: false, error: sent.commit.message });
  const headSeq = sent.commit.headSeq;
  try {
    const outcome = await awaitCommandResult({
      async read(_sid, q, rs) {
        const rd = await io.readNode(q.id, rs);
        const n = rd.node;
        return {
          kind: 'node',
          node: n ? { ...n, body: n.body as JsonObject, deleted: false } : null,
          asOfSeq: dsNumOf(rd.data['head_seq'], 0),
        };
      },
    }, storeId, sent.commandId, io.signal, { timeoutMs: spec.timeoutMs ?? 20_000, sinceSeq: headSeq });
    if (outcome.status === 'succeeded') {
      return auxJson(200, { ok: true, head_seq: headSeq, ...(dsIsRec(outcome.result) ? outcome.result : {}) });
    }
    const err = dsIsRec(outcome.error) ? outcome.error : {};
    const details = dsIsRec(err['details']) ? err['details'] : {};
    const code = dsStrOf(err['code']);
    const rawSt = dsNumOf(details['status'], dsNumOf(err['status'], 0));
    const status = rawSt >= 400 && rawSt < 600 ? rawSt
      : outcome.status === 'expired' ? 504 : code === 'E_APPROVAL_REQUIRED' ? 403 : code === 'E_UNKNOWN_OP' ? 501 : 400;
    return auxJson(status, {
      ok: false,
      error: dsStrOf(err['message'], dsStrOf(err['error'], `${spec.op} ${outcome.status}`)),
      ...(code ? { code } : {}),
    });
  } catch (err: unknown) {
    if (io.signal.aborted || (err as { code?: unknown } | null)?.code !== 'E_COMMAND_TIMEOUT') throw err;
    const cmd = (await io.readNode(sent.commandId, io.signal)).node;
    const withdrawn = cmd !== null && NODE_STATUS(cmd) === 'queued' && (await io.commit({
      preconditions: [{ NodeVersion: { id: cmd.id, expected: cmd.version } }],
      ops: [{ DeleteNode: { id: cmd.id } }],
      client_op_id: `${io.clientOpId}-withdraw`,
    }, io.signal)).resp.ok;
    return auxJson(504, {
      ok: false,
      code: 'E_COMMAND_TIMEOUT',
      error: withdrawn
        ? 'No lead agent picked this up, so nothing changed. Check that the lead is running.'
        : `Timed out waiting for ${spec.op}.`,
    });
  }
}

/** Runs `setup.models` on the lead and returns its outcome. */
export async function dispatchSetupModels(
  io: SwarmVerbIo,
  plugin: string,
  body: Record<string, unknown>,
  timeoutMs = 15_000,
): Promise<Response> {
  const name = plugin.trim();
  if (!name) return auxJson(400, { ok: false, error: 'Provider plugin name is required.' });
  return runAgentCommand(io, { op: 'setup.models', door: 'two_way', params: { ...body, plugin: name }, timeoutMs });
}

type DsClient = Pick<ImpClient, 'fetch'> & { readonly baseUrl?: string };

const CAS_ATTEMPTS = 4;

/**
 * Renames a user channel (`rename` set) or deletes it into `main`, moving its messages and tasks in the
 * same commit. Runs as the signed-in human: only a Store Owner may write `user_channel` nodes.
 * Agents own their subscriptions, so those stay on the old name: `previous_names` lets the wake router
 * keep honouring them.
 */
export async function commitChannelMove(
  client: DsClient,
  ds: SwarmResolvedDirectStore,
  io: SwarmVerbIo,
  id: string,
  rename?: { readonly name: string; readonly description?: string; readonly expectedVersion?: number },
): Promise<Response> {
  const fail = (status: number, error: string): Response => auxJson(status, { ok: false, error });
  const target = rename?.name ?? MAIN_CHANNEL;
  const oldTag = `channel:${id}`;
  const newTag = `channel:${target}`;
  if (rename && (target === MAIN_CHANNEL || !/^[a-z0-9](?:[a-z0-9_-]{0,62}[a-z0-9])?$/.test(target))) {
    return fail(400, `'${target}' is not a valid channel name.`);
  }
  for (let attempt = 1; ; attempt++) {
    const cur = await io.readNode(oldTag, io.signal);
    if (!cur.resp.ok) return auxJson(cur.resp.status, cur.data);
    const ch = cur.node;
    if (!ch) return fail(404, `Channel '#${id}' not found.`);
    if (!ch.tags.includes('user_channel')) return fail(403, `Channel '#${id}' is built in and can't be changed.`);
    if (rename?.expectedVersion !== undefined && rename.expectedVersion !== ch.version) {
      return fail(409, `Channel '#${id}' was changed by someone else. Reload and try again.`);
    }
    if (rename) {
      const clash = await io.readNode(newTag, io.signal);
      if (!clash.resp.ok) return auxJson(clash.resp.status, clash.data);
      if (clash.node) return fail(409, `channel '#${target}' already exists`);
    }

    const members = new Map<string, StoreRawNode>();
    let beforeTs: number | undefined;
    let beforeId: string | undefined;
    for (;;) {
      const pg = await v1QueryNodes(client, ds, [oldTag], io.signal, 200, undefined, {
        ...(beforeTs !== undefined ? { beforeTs } : {}),
        ...(beforeId ? { beforeId } : {}),
      });
      if (!pg.resp.ok) return auxJson(pg.resp.status, pg.data);
      for (const n of pg.nodes) if (!n.id.startsWith('channel:')) members.set(n.id, n);
      if (pg.exhausted || (pg.nextBeforeTs === beforeTs && pg.nextBeforeId === beforeId)) break;
      beforeTs = pg.nextBeforeTs;
      beforeId = pg.nextBeforeId;
    }
    const subs = await v1Post(client, ds, 'read', {
      op: 'read',
      read: { Edges: { src: null, dst: `node:${oldTag}`, kind: 'subscribes' } },
    }, io.signal);
    if (!subs.resp.ok) return auxJson(subs.resp.status, subs.data);
    const subResult = dsIsRec(subs.data['result']) ? subs.data['result']['Edges'] : null;
    const subscribers = (Array.isArray(subResult) ? subResult : []).filter(dsIsRec).map((e) => dsStrOf(e['src']));
    const mine = subscribers.includes(io.principal);

    const pre: Record<string, unknown>[] = [{ NodeVersion: { id: oldTag, expected: ch.version } }];
    const ops: Record<string, unknown>[] = [];
    let messages = 0;
    let tasks = 0;
    for (const n of members.values()) {
      if (n.tags.includes('task')) tasks++;
      else if (n.tags.includes('message') || n.tags.includes('post')) messages++;
      pre.push({ NodeVersion: { id: n.id, expected: n.version } });
      ops.push(
        { PatchNode: { id: n.id, patch: { channel: target, ...(typeof n.body['created_at'] === 'number' ? {} : { created_at: n.updated_at }) } } },
        { RemoveTags: { id: n.id, tags: [oldTag] } },
        { AddTags: { id: n.id, tags: [newTag] } },
      );
    }
    if (mine) {
      if (rename) ops.push({ PutEdge: { src: io.principal, dst: `node:${newTag}`, kind: 'subscribes' } });
      ops.push({ DeleteEdge: { src: io.principal, dst: `node:${oldTag}`, kind: 'subscribes' } });
    }
    const prevNames = (Array.isArray(ch.body['previous_names']) ? ch.body['previous_names'] : []).filter((p) => dsIsRec(p) && p['name'] !== target);
    const nextBody = {
      ...ch.body,
      name: target,
      label: target,
      description: rename?.description ?? dsStrOf(ch.body['description']),
      updated_at: io.tsMs,
      renamed_from: id,
      renamed_at: io.tsMs,
      previous_names: [...prevNames, { name: id, until_ms: io.tsMs }],
    };
    if (rename) {
      pre.push({ NodeVersion: { id: newTag, expected: 0 } });
      ops.unshift({ PutNode: { id: newTag, tags: [...ch.tags.filter((t) => t !== oldTag), newTag], body: nextBody } });
      // Carry the read position over, or the whole history would show as unread. Best effort: not worth failing a rename.
      const marks = await v1TableQuery(client, ds, 'ui_read_markers', io.signal, 200);
      const markerPk = (scope: string): string => `rm:${new TextEncoder().encode(io.principal).byteLength}:${io.principal}:${scope}`;
      const readSeq = marks.rows.find((m) => dsStrOf(m['id']) === markerPk(oldTag))?.['last_read_seq'];
      if (typeof readSeq === 'number') {
        ops.push({
          TablePut: {
            table: 'ui_read_markers',
            pk: { Text: markerPk(newTag) },
            values: { id: { Text: markerPk(newTag) }, principal: { Text: io.principal }, scope_key: { Text: newTag }, last_read_seq: { Int: readSeq } },
            silent: true,
          },
        });
      }
    }
    const subCount = subscribers.length;
    ops.push({ DeleteNode: { id: oldTag } }, {
      EmitEvent: rename
        ? { kind: 'channel.renamed', target: `node:${newTag}`, payload: { from: id, channel: target, description: nextBody.description, migrated_messages: messages, migrated_tasks: tasks, migrated_subscriptions: subCount } }
        : { kind: 'channel.deleted', target: `node:${oldTag}`, payload: { channel: id, moved_messages: messages, moved_tasks: tasks, removed_subscriptions: subCount } },
    });
    const { resp, data } = await io.commit({
      preconditions: pre,
      ops,
      client_op_id: attempt === 1 ? io.clientOpId : `${io.clientOpId}-${attempt}`,
    }, io.signal);
    // A member changed while we were reading: start over from fresh versions.
    if (resp.status === 409 && attempt < CAS_ATTEMPTS) continue;
    if (!resp.ok) return auxJson(resp.status, data);
    const seq = dsNumOf(data['head_seq'], 0);
    const common = { ok: true, seq, head_seq: seq };
    return auxJson(200, rename
      ? { ...common, previous_id: id, renamed: true, changed: true, migrated_messages: messages, migrated_tasks: tasks, migrated_subscriptions: subCount, channel: { ...nextBody, id: target, source: 'user', editable: true, version: 1 } }
      : { ...common, id, deleted: true, moved_messages: messages, moved_tasks: tasks, removed_subscriptions: subCount });
  }
}

export async function readActorNode(io: SwarmVerbIo, id: string) {
  const first = await io.readNode(`agent:${id}`, io.signal);
  if (!first.resp.ok || first.node) return first;
  return io.readNode(`actor:${id}`, io.signal);
}

/** Plans a CAS `DeleteNode` co-commit for deleting an agent, refusing supervisor-managed actors. */
async function planAgentDelete(
  io: SwarmVerbIo,
  target: string,
): Promise<
  | { readonly err: Response }
  | { readonly ops: Array<Record<string, unknown>>; readonly pre: Array<Record<string, unknown>> }
> {
  const id = target.trim().replace(/^agent:|^actor:/, '');
  if (!id) return { err: auxJson(400, { ok: false, error: 'Agent ID is required.' }) };
  const rd = await readActorNode(io, id);
  if (!rd.resp.ok) return { err: auxJson(rd.resp.status, rd.data) };
  if (!rd.node || !rd.node.tags.includes('actor')) return { err: auxJson(404, { ok: false, error: `Agent '@${id}' not found.` }) };
  const meta = dsIsRec(rd.node.body['meta']) ? rd.node.body['meta'] : null;
  if (meta && dsStrOf(meta['managed_by']).trim().toLowerCase() === 'agents') {
    const deploy = dsStrOf(meta['standing_deploy']).trim() || id;
    return {
      err: auxJson(403, {
        ok: false,
        code: 'E_MANAGED_AGENT',
        error: `Agent '@${id}' is managed by the agents supervisor; remove [deploy.${deploy}] in config.toml instead.`,
      }),
    };
  }
  return {
    ops: [{ DeleteNode: { id: rd.node.id } }],
    pre: [{ NodeVersion: { id: rd.node.id, expected: rd.node.version } }],
  };
}

const LIFECYCLE_CONFIRM_MS = 12_000;
const LIFECYCLE_POLL_MS = 250;

/**
 * Stops or resumes an agent as the signed-in human. Standing agents watch `meta.manually_stopped` on
 * their own node, so that write is the control. A per-task worker needs its supervisor to act, so it
 * only counts as done once the Store shows it.
 */
export async function commitAgentLifecycle(io: SwarmVerbIo, target: string, action: 'stop' | 'resume', reason: string): Promise<Response> {
  const id = target.trim().replace(/^agent:|^actor:/, '');
  const stopping = action === 'stop';
  const isStopped = (n: StoreRawNode): boolean => dsIsRec(n.body['meta']) && n.body['meta']['manually_stopped'] === true;
  for (let attempt = 1; ; attempt++) {
    const rd = await readActorNode(io, id);
    if (!rd.resp.ok) return auxJson(rd.resp.status, rd.data);
    const n = rd.node;
    if (!n || !n.tags.includes('actor')) return auxJson(404, { ok: false, error: `Agent '@${id}' not found.` });
    const ephemeral = n.tags.includes('ephemeral');
    const done = { ok: true, principal: id, action, ephemeral, stopped: stopping };
    if (isStopped(n) === stopping && (stopping || !ephemeral)) return auxJson(200, { ...done, already_in_state: true });
    const { resp, data } = await io.commit({
      preconditions: [{ NodeVersion: { id: n.id, expected: n.version } }],
      ops: [
        ...(ephemeral ? [] : [{ PatchNode: { id: n.id, patch: { meta: { manually_stopped: stopping || null } } } }]),
        {
          EmitEvent: {
            kind: stopping ? 'agent.stop' : 'agent.start',
            target: 'supervisor:lead',
            payload: stopping ? { principal: id, ...(reason ? { reason } : {}) } : { principal: id, resume: true },
          },
        },
      ],
      client_op_id: attempt === 1 ? io.clientOpId : `${io.clientOpId}-${attempt}`,
    }, io.signal);
    if (resp.status === 409 && attempt < CAS_ATTEMPTS) continue;
    if (!resp.ok) return auxJson(resp.status, data);
    const ok = { ...done, already_in_state: false, head_seq: dsNumOf(data['head_seq'], 0) };
    if (!ephemeral) return auxJson(200, ok);
    for (const until = Date.now() + LIFECYCLE_CONFIRM_MS; Date.now() < until && !io.signal.aborted;) {
      await new Promise((r) => setTimeout(r, LIFECYCLE_POLL_MS));
      const cur = await readActorNode(io, id);
      if (!cur.resp.ok) continue;
      if (cur.node ? isStopped(cur.node) === stopping && (stopping || !cur.node.tags.includes('offline')) : stopping) return auxJson(200, ok);
    }
    return auxJson(504, { ok: false, error: `The lead did not confirm that @${id} ${stopping ? 'stopped' : 'resumed'}.` });
  }
}

/** Deletes an agent's node as the signed-in human and tells the supervisor to end its process. */
export async function commitAgentDelete(io: SwarmVerbIo, target: string): Promise<Response> {
  const plan = await planAgentDelete(io, target);
  if ('err' in plan) return plan.err;
  const id = target.trim().replace(/^agent:|^actor:/, '');
  const { resp, data } = await io.commit({
    preconditions: plan.pre,
    ops: [...plan.ops, { EmitEvent: { kind: 'agent.delete', target: 'supervisor:lead', payload: { principal: id } } }],
    client_op_id: io.clientOpId,
  }, io.signal);
  return resp.ok ? auxJson(200, { ok: true, id, deleted: true, head_seq: dsNumOf(data['head_seq'], 0) }) : auxJson(resp.status, data);
}

const POOL_CONTROL_NODE = 'policy:swarm.pool.stopped';

/** Edits the role pool stop list the dispatcher reads (`RolePoolControlState`). */
async function commitPoolControl(
  io: SwarmVerbIo,
  role: string,
  edit: (stopped: Record<string, unknown>, deletedLegacy: Set<string>) => boolean,
  event?: Record<string, unknown>,
): Promise<{ readonly changed: boolean } | { readonly err: Response }> {
  for (let attempt = 1; ; attempt++) {
    const rd = await io.readNode(POOL_CONTROL_NODE, io.signal);
    if (!rd.resp.ok) return { err: auxJson(rd.resp.status, rd.data) };
    const b = rd.node?.body ?? {};
    const stopped = { ...(dsIsRec(b['stopped']) ? b['stopped'] : {}) };
    const legacy = new Set(dsStrArr(b['deleted_legacy']));
    if (!edit(stopped, legacy)) return { changed: false };
    const { resp, data } = await io.commit({
      preconditions: [{ NodeVersion: { id: POOL_CONTROL_NODE, expected: rd.node?.version ?? 0 } }],
      ops: [
        { PutNode: { id: POOL_CONTROL_NODE, tags: ['kind:policy'], body: { stopped, deleted_legacy: [...legacy].sort() } } },
        ...(event ? [{ EmitEvent: { kind: event['stopped'] ? 'role_pool.stopped' : 'role_pool.resumed', target: `role:${role}`, payload: event } }] : []),
      ],
      client_op_id: `${io.clientOpId}-pool${attempt}`,
    }, io.signal);
    if (resp.status === 409 && attempt < CAS_ATTEMPTS) continue;
    return resp.ok ? { changed: true } : { err: auxJson(resp.status, data) };
  }
}

/** Runs one role pool change. The lead edits its config file for `model` and `delete`. */
export async function commitRolePoolAction(
  io: SwarmVerbIo,
  rawRole: string,
  action: 'stop' | 'resume' | 'model' | 'delete',
  body: Record<string, unknown>,
): Promise<Response> {
  const role = rawRole.trim().toLowerCase();
  if (action === 'stop' || action === 'resume') {
    const stop = action === 'stop';
    const reason = dsStrOf(body['reason']).trim();
    const r = await commitPoolControl(io, role, (stopped) => {
      if (role in stopped === stop) return false;
      if (stop) stopped[role] = { ...(reason ? { reason } : {}), stopped_at_ms: io.tsMs, stopped_by: io.principal };
      else delete stopped[role];
      return true;
    }, { role, stopped: stop, reason: reason || null, updated_at_ms: io.tsMs });
    return 'err' in r ? r.err
      : auxJson(200, { ok: true, principal: `pool:${role}`, role, action, ephemeral: true, stopped: stop, already_in_state: !r.changed });
  }
  const resp = await runAgentCommand(io, {
    op: `role_pool.${action}`,
    door: action === 'delete' ? 'one_way' : 'two_way',
    params: { role, ...(action === 'model' ? { model: dsStrOf(body['model']).trim() } : {}) },
  });
  if (!resp.ok || action === 'model') return resp;
  const out = (await resp.json()) as Record<string, unknown>;
  const r = await commitPoolControl(io, role, (stopped, legacy) => {
    const was = role in stopped;
    const had = legacy.has(role);
    const hide = out['suppressed_legacy_default'] === true;
    delete stopped[role];
    if (hide) legacy.add(role); else legacy.delete(role);
    return was || had !== hide;
  });
  return 'err' in r ? r.err : auxJson(200, out);
}
