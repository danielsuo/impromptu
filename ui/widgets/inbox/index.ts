/**
 * `@imp` Input Prompts Inbox Feature Slice (`ui/widgets/inbox/`) — pure ES2022 module.
 * Owns the collapsible Input Prompts drawer, dockable `input-prompt` widget, and
 * `input_schema`-driven structured forms + `/api/blobs` media attachment uploader.
 */

import {createInboxController} from './inbox_pane';
import type {
  InboxBlockedPromptRequest,
  InboxHostAdapter,
  InboxPaneApi,
} from './types';

export {createInboxController} from './inbox_pane';
export {
  buildPromptForm,
  type SchemaFormHandle,
  type SchemaFormReadout,
} from './schema_form';
export {ensureInboxPaneStyles} from './styles';
export type {
  BlockedKind,
  InboxBlockedPromptRequest,
  InboxHostAdapter,
  InboxItem,
  InboxKind,
  InboxKindCounts,
  InboxListResponse,
  InboxOpenOptions,
  InboxPaneApi,
  InboxUploadedMedia,
} from './types';

/**
 * Registers the dockable `input-prompt` widget and returns the `InboxPaneApi` controller.
 * @param {!InboxHostAdapter} host Shell host adapter.
 * @return {!InboxPaneApi} Inbox pane controller API.
 */
export function registerInboxFeature(host: InboxHostAdapter): InboxPaneApi {
  const {api, mountInto} = createInboxController(host);

  window.addEventListener('imp:ui-prompt', (ev: Event) => {
    const detail = (ev as CustomEvent<InboxBlockedPromptRequest | undefined>)
      .detail;
    void api.promptBlocked(detail ?? {});
  });

  host.registerWidget({
    kind: 'input-prompt',
    title: 'Inbox',
    splitMenu: true,
    preserveDom: true,
    render: (body) => {
      if (body.dataset.inboxMounted === '1') {
        void api.refresh();
        return;
      }
      body.dataset.inboxMounted = '1';
      mountInto(body, 'inline');
      void api.refresh();
    },
  });

  return api;
}
