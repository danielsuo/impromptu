import { OneWay, TwoWay, propose } from '@imp/doors';
import type { AgentsHostAdapter, AmPaneState, BulkApiResponse } from './types';

export function agentKey(a: AgentSummary): string {
  return `${a.store_id || ''}:${a.id}`;
}

export async function runAgentAction(
  host: AgentsHostAdapter,
  amState: AmPaneState,
  k: string,
  flightTag: string,
  path: string,
  opts: ApiRequestOptions,
  okMsg: string,
  errFallback: string,
  onRefreshUi: () => void,
  onSuccess?: () => void,
): Promise<void> {
  amState.inFlight.set(k, flightTag);
  onRefreshUi();
  try {
    const door = TwoWay<void, ApiResponse<{ error?: string }>>({
      id: `agent.${flightTag}`,
      label: okMsg,
      capabilities: ['store.write'],
      run: () => host.api<{ error?: string }>(path, opts),
    });
    const outcome = await propose(door, undefined);
    if (!outcome.ok) return;
    const r = outcome.value;
    if (r.ok && onSuccess) onSuccess();
    host.toast(r.ok ? okMsg : r.data?.error || errFallback, r.ok ? 'ok' : 'err');
    if (r.ok && onSuccess) void host.refresh();
  } finally {
    amState.inFlight.delete(k);
    onRefreshUi();
  }
}

export async function confirmAndDeleteAgents(
  host: AgentsHostAdapter,
  targets: AgentSummary[],
  onConfirmed: () => Promise<void>,
): Promise<void> {
  if (!targets.length) return;
  const isSingle = targets.length === 1;
  const deleteDoor = OneWay<void, void>({
    id: isSingle ? 'agent.delete' : 'agent.bulk_delete',
    label: isSingle ? 'Delete agent' : `Delete (${targets.length})`,
    capabilities: ['store.write'],
    confirm: {
      id: 'amBulkDeleteModal',
      title: isSingle
        ? `Delete agent ${targets[0].id}?`
        : `Delete ${targets.length} selected ${targets.length === 1 ? 'agent' : 'agents'}?`,
      bannerTitle: isSingle ? 'Delete agent record' : `Delete ${targets.length} agent records`,
      summary: isSingle
        ? 'This will stop and delete the following agent record from its workspace:'
        : 'This will stop and delete the following agent records from their workspaces:',
      actionLabel: isSingle ? 'Delete agent' : `Delete (${targets.length})`,
      cancelLabel: 'Cancel',
      confirmAction: 'confirm-bulk-delete',
      cancelAction: 'cancel-bulk-delete',
      popupAttrs: { 'data-am-confirm-modal': '1' },
      tone: 'bad',
      capabilities: ['store.write'],
      details: targets.map((a) => [
        a.id,
        a.store_id ? `@${a.store_id}` : host.agentRole(a) || 'agent',
      ]),
    },
    run: onConfirmed,
  });
  await propose(deleteDoor, undefined);
}

export async function runBulkAgentAction(
  host: AgentsHostAdapter,
  amState: AmPaneState,
  action: 'set_model' | 'start' | 'stop' | 'delete',
  targets: AgentSummary[],
  model: string | undefined,
  onRefreshUi: () => void,
): Promise<void> {
  if (!targets.length) return;
  amState.bulkBusy = true;
  onRefreshUi();
  try {
    const reqBody: Record<string, unknown> = {
      action,
      targets: targets.map((a) => ({
        agent_id: a.id,
        ...(a.store_id ? { store_id: a.store_id } : {}),
      })),
    };
    if (model) reqBody.model = model;
    const bulkDoor = TwoWay<void, ApiResponse<BulkApiResponse>>({
      id: `agent.bulk.${action}`,
      label: `Bulk ${action}`,
      capabilities: ['store.write'],
      run: () => host.api<BulkApiResponse>('/api/agents/bulk', { body: reqBody }),
    });
    const outcome = await propose(bulkDoor, undefined);
    if (!outcome.ok) return;
    const r = outcome.value;
    if (r.ok && r.data) {
      const succ = Number(r.data.succeeded ?? 0);
      const tot = Number(r.data.total ?? targets.length);
      const fail = Number(r.data.failed ?? 0);
      if (action === 'delete') {
        for (const res of r.data.results || []) {
          if (res.ok && res.agent_id) {
            amState.selected.delete(`${res.store_id || ''}:${res.agent_id}`);
            for (const a of targets) {
              if (a.id === res.agent_id) amState.selected.delete(agentKey(a));
            }
          }
        }
      }
      const msg = `Bulk ${action}: ${succ}/${tot} succeeded${fail > 0 ? ` (${fail} failed)` : ''}`;
      amState.bulkResult = { ok: fail === 0, text: msg };
      host.toast(msg, fail === 0 ? 'ok' : 'warn');
      void host.refresh();
    } else {
      const msg = r.data?.error || `Bulk ${action} failed (HTTP ${r.status || 'network'})`;
      amState.bulkResult = { ok: false, text: msg };
      host.toast(msg, 'err');
    }
  } finally {
    amState.bulkBusy = false;
    onRefreshUi();
  }
}

export async function createWorkerAgent(
  host: AgentsHostAdapter,
  payload: Record<string, string>,
): Promise<ApiResponse<{ principal?: string; error?: string }>> {
  const createDoor = TwoWay<void, ApiResponse<{ principal?: string; error?: string }>>({
    id: 'agent.create_worker',
    label: 'Create worker agent',
    capabilities: ['store.write'],
    run: () => host.api<{ principal?: string; error?: string }>('/api/workers', { body: payload }),
  });
  const outcome = await propose(createDoor, undefined);
  if (!outcome.ok) return { ok: false, status: 0, data: { error: 'Action cancelled' } };
  return outcome.value;
}
