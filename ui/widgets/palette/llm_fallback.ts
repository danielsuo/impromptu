import type { PaletteHostAdapter } from './types';

function formatUiContextLine(ctx: CommandFallbackContext): string {
  const ui = ctx.uiContext;
  const parts: string[] = [];
  if (ui.selectedAgent) parts.push(`agent=${ui.selectedAgent}`);
  if (ui.selectedModel) parts.push(`model=${ui.selectedModel}`);
  if (ui.windowTitle || ui.windowId) {
    parts.push(`window=${ui.windowTitle || ui.windowId}`);
  }
  if (ui.paneKind || ui.paneId) {
    parts.push(`pane=${ui.paneKind || ui.paneId}`);
  }
  if (ui.selectedNodeId) parts.push(`node=${ui.selectedNodeId}`);
  if (ui.selectedProjectId) parts.push(`project=${ui.selectedProjectId}`);
  return parts.join(', ');
}

const OMNI_SLACK_CHANNEL = 'omni';
const NON_CHANNEL_TAGS = new Set(['replies_to', 'parent']);

function hasValidNode(st: StoreState, nodeId?: string): string | undefined {
  if (!nodeId || !Array.isArray(st.nodes)) return undefined;
  const hit = st.nodes.find((n) => n.id === nodeId && !n.deleted);
  return hit ? hit.id : undefined;
}

/** Registers the default agent-ask LLM fallback handler on `ImpCommandPaletteCore`. */
export function registerDefaultLlmFallback(
  host: PaletteHostAdapter,
  core: ImpCommandPaletteCore,
): void {
  async function dispatchLlmFallback(
    ctx: CommandFallbackContext,
  ): Promise<CommandFallbackResult> {
    const st = ctx.commandCtx.state;
    if (!Array.isArray(st.agents) || st.agents.length === 0) {
      host.toast('No active agent in this workspace — open Agents to start one.', 'warn');
      return {
        ok: false,
        target: ctx.target,
        note: 'No active agent in this workspace — open Agents to start one.',
      };
    }
    const ctxLine = formatUiContextLine(ctx);
    const body = ctxLine ? `${ctx.prompt}\n\n[ui_context: ${ctxLine}]` : ctx.prompt;
    const selectedId = hasValidNode(st, ctx.uiContext.selectedNodeId);
    const existingTag = selectedId
      ? (Array.isArray(st.node_tags) ? st.node_tags : []).find((nt) => {
          if (!nt || nt.node_id !== selectedId) return false;
          const norm = String(nt.tag || '').trim().replace(/^#+/, '').toLowerCase();
          return Boolean(norm) && !NON_CHANNEL_TAGS.has(norm) && !norm.startsWith('read:');
        })
      : undefined;
    const existingChannel = existingTag
      ? String(existingTag.tag || '').trim().replace(/^#+/, '').toLowerCase()
      : undefined;
    const payload: Record<string, unknown> = {
      body,
      to: [ctx.target],
    };
    // Preserve in-thread replies when invoked from an existing Slack channel thread;
    // otherwise post as a root thread in #omni (non-Slack node context stays in [ui_context: ...]).
    if (selectedId && existingChannel) payload.node_id = selectedId;

    const res = await host.api<{
      ok?: boolean;
      error?: string;
      message?: { id?: string };
      conversation_message?: { id?: string };
      node?: { id?: string };
    }>('/api/reply', { body: payload, skipStateRefresh: true });

    if (!res.ok) {
      host.toast(res.data?.error || 'Failed to send prompt to agent', 'err');
      return { ok: false, target: ctx.target, note: res.data?.error };
    }

    const messageId = res.data?.conversation_message?.id || res.data?.message?.id || res.data?.node?.id;
    let channelName = existingChannel;
    if (!existingChannel && messageId) {
      const tagRes = await host.api<{ ok?: boolean }>('/api/tags/apply', {
        body: { node_id: messageId, add: [OMNI_SLACK_CHANNEL] },
        skipStateRefresh: true,
      });
      if (tagRes.ok) channelName = OMNI_SLACK_CHANNEL;
    }
    host.toast(channelName ? `Asked ${ctx.target} in #${channelName}` : `Asked ${ctx.target}`, 'ok');
    await host.refresh();
    return { ok: true, target: ctx.target, messageId };
  }

  core.setDefaultFallback(dispatchLlmFallback);
}
