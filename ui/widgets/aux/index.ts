/**
 * `@imp` Aux Artifacts Feature Slice (`ui/widgets/aux/`) — pure ES2022 module.
 * Owns the collapsible right-hand Aux Pane drawer, dockable `aux-pane` widget,
 * and safe versioned artifact/blob renderers.
 */

import {createAuxController} from './aux_pane';
import type {AuxHostAdapter, AuxPaneApi} from './types';

export {createAuxController} from './aux_pane';
export {renderArtifactContent, renderSafeMarkdown} from './renderers';
export {ensureAuxPaneStyles} from './styles';
export type {
  AuxArtifactDetail,
  AuxArtifactFormat,
  AuxArtifactHeader,
  AuxArtifactKind,
  AuxArtifactVersionMeta,
  AuxHostAdapter,
  AuxPaneApi,
} from './types';

/**
 * Registers the dockable `aux-pane` widget and returns the `AuxPaneApi` controller.
 * @param {!AuxHostAdapter} host Shell host adapter.
 * @return {!AuxPaneApi} Aux pane controller API.
 */
export function registerAuxFeature(host: AuxHostAdapter): AuxPaneApi {
  const {api, mountInto} = createAuxController(host);

  host.registerWidget({
    kind: 'aux-pane',
    title: 'Aux Artifacts',
    splitMenu: true,
    preserveDom: true,
    render: (body) => {
      if (body.dataset.auxMounted === '1') {
        void api.refresh();
        return;
      }
      body.dataset.auxMounted = '1';
      mountInto(body, 'inline');
      void api.refresh();
    },
  });

  return api;
}
