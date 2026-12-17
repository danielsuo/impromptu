import {stripRawNodeId} from '@imp/components';

import type {BarDomHelpers} from './shared';
import type {BarHostAdapter} from './types';

/** Registers split/inspect/jump toolbar and body decorators for core panes. */
export function registerBarDecorators(
  host: BarHostAdapter,
  helpers: BarDomHelpers,
): void {
  const reg = host.registerDecorator;
  if (typeof reg !== 'function') return;

  function nodeDisplayLabel(nodeId: string): string {
    const nodes = host.getState()?.nodes || [];
    const hit = nodes.find((n) => n.id === nodeId);
    const body = hit?.body && typeof hit.body === 'object' ? (hit.body as Record<string, unknown>) : null;
    const rawTitle = typeof body?.title === 'string' && body.title.trim() ? body.title : hit?.title;
    if (rawTitle) {
      const t = stripRawNodeId(String(rawTitle));
      if (t) return t.length > 26 ? `${t.slice(0, 24)}…` : t;
    }
    return stripRawNodeId(nodeId) || 'Detail';
  }

  reg({
    kind: 'node-detail',
    id: 'floating-node-detail-actions',
    priority: 30,
    toolbarItems: (pane: TmuxPane, ctx: WidgetMountContext) => {
      const nodeId = typeof pane.spec?.node_id === 'string' ? pane.spec.node_id : '';
      if (!nodeId || pane.id === 'popup-inner' || Boolean(ctx.closePopup)) return [];
      return [
        helpers.mkIconBtn(
          'Thread',
          'chat',
          {
            'data-action': 'open-thread-pane',
            title: 'Split companion conversation pane in active window',
          },
          () =>
            void ctx.runCmd({
              cmd: 'split-window',
              target: pane.id,
              dir: 'horizontal',
              ratio: 0.45,
              pane_kind: 'conversation',
              pane_title: `Thread: ${nodeDisplayLabel(nodeId)}`,
              pane_spec: { node_id: nodeId },
            }),
        ),
        helpers.mkIconBtn(
          'Inspect',
          'external',
          {
            'data-action': 'inspect-popup',
            title: 'Open detail in slide-over drawer',
          },
          (ev: MouseEvent) =>
            void host.popup(
              'node-detail',
              nodeDisplayLabel(nodeId),
              { node_id: nodeId },
              {
                mode: 'drawer',
                focusTrigger: ev.currentTarget instanceof HTMLElement ? ev.currentTarget : null,
              },
            ),
        ),
      ];
    },
  });

  reg({
    kind: 'agent-detail',
    id: 'floating-agent-detail-actions',
    priority: 30,
    toolbarItems: (pane: TmuxPane, ctx: WidgetMountContext) => {
      const agentId = typeof pane.spec?.agent_id === 'string' ? pane.spec.agent_id : '';
      if (!agentId || pane.id === 'popup-inner' || Boolean(ctx.closePopup)) return [];
      return [
        helpers.mkIconBtn(
          'Thread',
          'chat',
          {
            'data-action': 'open-thread-pane',
            title: 'Split companion conversation pane in active window',
          },
          () =>
            void ctx.runCmd({
              cmd: 'split-window',
              target: pane.id,
              dir: 'horizontal',
              ratio: 0.45,
              pane_kind: 'conversation',
              pane_title: `Thread: @${agentId}`,
              pane_spec: { agent_id: agentId },
            }),
        ),
        helpers.mkIconBtn(
          'Inspect',
          'external',
          {
            'data-action': 'inspect-popup',
            title: 'Open agent detail in slide-over drawer',
          },
          (ev: MouseEvent) =>
            void host.popup(
              'agent-detail',
              `@${agentId}`,
              { agent_id: agentId },
              {
                mode: 'drawer',
                focusTrigger: ev.currentTarget instanceof HTMLElement ? ev.currentTarget : null,
              },
            ),
        ),
      ];
    },
  });

  reg({
    kind: 'nodes',
    id: 'floating-nodes-actions',
    priority: 30,
    toolbarItems: (pane: TmuxPane, ctx: WidgetMountContext) => {
      if (pane.id === 'popup-inner' || Boolean(ctx.closePopup)) return [];
      return [
        helpers.mkIconBtn(
          '+ Detail',
          'split',
          {
            'data-action': 'open-detail-pane',
            title: 'Split Node Detail pane in active window',
          },
          () =>
            void ctx.runCmd({
              cmd: 'split-window',
              target: pane.id,
              dir: 'horizontal',
              ratio: 0.45,
              pane_kind: 'node-detail',
              pane_title: 'Node Detail',
            }),
        ),
      ];
    },
  });

  reg({
    kind: 'edges',
    id: 'floating-edges-jump',
    priority: 30,
    afterBody: (body: HTMLElement, pane: TmuxPane, ctx: WidgetMountContext) => {
      body.dataset.widget = 'edges';
      const edges = host.getState()?.edges || [];
      const rows = body.querySelectorAll<HTMLElement>('.imp-stream-line');
      rows.forEach((row) => {
        let src = row.dataset.edgeSrc || '';
        let dst = row.dataset.edgeDst || '';
        if (!src || !dst) {
          const txt = row.textContent || '';
          const arrowIdx = txt.indexOf('→');
          if (arrowIdx < 0) return;
          const left = txt.slice(0, arrowIdx).trim().split(/\s+/).pop() || '';
          const right = txt.slice(arrowIdx + 1).trim().split(/\s+/)[0] || '';
          const matched = edges.find((e) => e.src === left && e.dst === right);
          src = matched?.src || left;
          dst = matched?.dst || right;
        }
        if (!src && !dst) return;
        row.classList.add('w-edge-row');
        row.dataset.edgeSrc = src;
        row.dataset.edgeDst = dst;
        row.title = `Jump to ${src} → ${dst}`;
        row.onclick = (e: MouseEvent) => {
          const target = e.target as HTMLElement | null;
          if (target && target.closest('button, input, form, .imp-pill')) return;
          const payload: Record<string, unknown> = {
            window: ctx.win.id,
            pane: pane.id,
            edge_label: `${src} → ${dst}`,
          };
          if (src.startsWith('agent:')) {
            payload.agent_id = src.slice(6);
          } else if (src) {
            payload.node_id = src;
          }
          if (dst.startsWith('agent:')) {
            payload.agent_id = dst.slice(6);
          } else if (!payload.node_id && dst) {
            payload.node_id = dst.startsWith('node:') ? dst.slice(5) : dst;
          }
          void ctx.emit('pane.select', payload, 10);
        };
      });
    },
  });
}
